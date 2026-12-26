//! Local endpoint for the `taurscribe` command-line tool (see `cli.rs`).
//!
//! Security model:
//! 1. **Bind** — `127.0.0.1` on a random port, never an external interface.
//! 2. **Token** — a fresh random token per app launch, written with the port to
//!    `cli-endpoint.json` in the app data dir (owner-only on Unix). Every request
//!    must carry it, so only processes that can read the user's app data can connect.
//! 3. **Surface** — status, dictation start/stop (the same events the hotkey emits,
//!    so the frontend's guards still apply) and file transcription. Nothing else.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::app::state::AudioState;
use crate::app::types::ASREngine;

/// One request per connection: a single JSON line.
#[derive(Deserialize)]
pub struct CliRequest {
    pub token: String,
    pub cmd: String,
    #[serde(default)]
    pub args: Value,
}

/// One reply per request: a single JSON line.
#[derive(Serialize, Deserialize)]
pub struct CliResponse {
    pub ok: bool,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub error: Option<String>,
}

/// Where the running app advertises its port and token.
#[derive(Serialize, Deserialize)]
pub struct Endpoint {
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

/// Same folder as settings.json (Tauri's app data dir for the `taurscribe` identifier).
pub fn endpoint_path() -> Option<PathBuf> {
    Some(crate::app::test_profile::settings_dir().ok()?.join("cli-endpoint.json"))
}

const MAX_REQUEST_BYTES: u64 = 64 * 1024;

/// Set once the frontend has registered its hotkey listeners; before that a
/// dictation event from the CLI would be emitted to nobody.
static UI_LISTENING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The frontend is loading a model or finishing the last dictation (transcript,
/// clean-up, paste), when it ignores a dictation start. True until the
/// frontend first reports it.
static UI_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

#[tauri::command]
pub fn cli_ui_ready(app: tauri::AppHandle) {
    UI_LISTENING.store(true, std::sync::atomic::Ordering::Relaxed);
    // The same moment the shortcut starts working: the tray stops saying "Starting".
    crate::app::tray::mark_shortcut_ready(&app);
}

/// The page died and a new one is loading: hold events until it listens.
#[cfg(target_os = "windows")]
pub fn ui_gone() {
    UI_BUSY.store(true, std::sync::atomic::Ordering::Relaxed);
    UI_LISTENING.store(false, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(target_os = "windows")]
pub fn ui_listening() -> bool {
    UI_LISTENING.load(std::sync::atomic::Ordering::Relaxed)
}

#[tauri::command]
pub fn cli_ui_busy(busy: bool) {
    UI_BUSY.store(busy, std::sync::atomic::Ordering::Relaxed);
}

/// The UI can take a dictation event right now. A recording starting or
/// stopping counts as busy too: it covers the moment between a stop and the
/// frontend reporting that it is processing the transcript.
fn ui_ready(state: &AudioState) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    dictate_allowed(
        false,
        UI_LISTENING.load(Relaxed),
        UI_BUSY.load(Relaxed),
        state.recording_session_transition_active(),
    )
}

/// Whether `taurscribe dictate` may send its event. Ending the current
/// recording only needs the UI listening (and no start/stop half done): the
/// UI is "busy" while it finishes the previous dictation, and a second one
/// recording meanwhile must still be stoppable, as with the hotkey.
pub(crate) fn dictate_allowed(ends_recording: bool, listening: bool, busy: bool, transition: bool) -> bool {
    listening && !transition && (ends_recording || !busy)
}

#[tauri::command]
pub fn cli_install_status() -> crate::access::cli::InstallStatus {
    crate::access::cli::install_status()
}

#[tauri::command]
pub async fn install_cli() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(crate::access::cli::install)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn uninstall_cli() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(crate::access::cli::uninstall)
        .await
        .map_err(|e| e.to_string())?
}

fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn write_endpoint(ep: &Endpoint) -> Result<(), String> {
    let path = endpoint_path().ok_or("no data directory")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string(ep).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| e.to_string())?;
        // An older file may predate the 0600 mode; tighten it either way.
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        f.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    std::fs::write(&path, body).map_err(|e| e.to_string())?;
    Ok(())
}

/// Removes the endpoint file if it still belongs to this process.
pub fn remove_endpoint() {
    let Some(path) = endpoint_path() else { return };
    let mine = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<Endpoint>(&s).ok())
        .is_some_and(|ep| ep.pid == std::process::id());
    if mine {
        let _ = std::fs::remove_file(path);
    }
}

pub fn spawn_cli_server(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", 0)).await {
            Ok(l) => l,
            Err(e) => {
                log::warn!("[CLI] Could not open the command-line endpoint: {e}");
                return;
            }
        };
        let port = match listener.local_addr() {
            Ok(a) => a.port(),
            Err(e) => {
                log::warn!("[CLI] Could not read the endpoint address: {e}");
                return;
            }
        };
        let token = new_token();
        if let Err(e) = write_endpoint(&Endpoint {
            port,
            token: token.clone(),
            pid: std::process::id(),
        }) {
            log::warn!("[CLI] Could not write the endpoint file: {e}");
            return;
        }
        log::info!("[CLI] Command-line endpoint on 127.0.0.1:{port}");
        loop {
            let sock = match listener.accept().await {
                Ok((sock, _)) => sock,
                Err(e) => {
                    // Usually out of file handles: retrying at once would
                    // spin this worker at full CPU.
                    log::debug!("[CLI] Accept failed: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    continue;
                }
            };
            let app = app.clone();
            let token = token.clone();
            tauri::async_runtime::spawn(async move {
                let (rd, mut wr) = sock.into_split();
                let mut line = String::new();
                let mut reader = BufReader::new(tokio::io::AsyncReadExt::take(rd, MAX_REQUEST_BYTES));
                let reply = match read_request_line(&mut reader, &mut line, REQUEST_TIMEOUT).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => match serde_json::from_str::<CliRequest>(&line) {
                        Ok(req)
                            if crate::access::control_server::constant_time_eq(
                                req.token.as_bytes(),
                                token.as_bytes(),
                            ) =>
                        {
                            // A disconnect may be observed after the worker has
                            // exited and another client has started the same path.
                            let job_id = format!("cli-{:032x}", rand::random::<u128>());
                            let work = handle(&app, &req.cmd, &req.args, &job_id);
                            tokio::pin!(work);
                            let mut rd = reader.into_inner().into_inner();
                            // Polling the job first registers its cancel flag before a
                            // closed connection is noticed.
                            tokio::select! {
                                biased;
                                reply = &mut work => reply,
                                () = client_gone(&mut rd) => {
                                    abandon(&app, &req, &job_id, work).await;
                                    return;
                                }
                            }
                        }
                        Ok(_) => Err("invalid token".to_string()),
                        Err(e) => Err(format!("bad request: {e}")),
                    },
                };
                let resp = match reply {
                    Ok(data) => CliResponse {
                        ok: true,
                        data,
                        error: None,
                    },
                    Err(e) => CliResponse {
                        ok: false,
                        data: Value::Null,
                        error: Some(e),
                    },
                };
                if let Ok(mut s) = serde_json::to_string(&resp) {
                    s.push('\n');
                    let _ = wr.write_all(s.as_bytes()).await;
                }
            });
        }
    });
}

/// How long a client gets to send its request line; an idle connection is
/// dropped instead of holding a task and a socket forever.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// `read_line` that gives up with `TimedOut` after `timeout`.
async fn read_request_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    line: &mut String,
    timeout: std::time::Duration,
) -> std::io::Result<usize> {
    tokio::time::timeout(timeout, reader.read_line(line))
        .await
        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
}

/// Resolves when the CLI closes its end (it exited, e.g. on Ctrl-C).
async fn client_gone(rd: &mut tokio::net::tcp::OwnedReadHalf) {
    let mut buf = [0u8; 64];
    while let Ok(n) = tokio::io::AsyncReadExt::read(rd, &mut buf).await {
        if n == 0 {
            return;
        }
    }
}

/// The CLI went away mid-request: cancel its file job instead of transcribing
/// for nobody (and holding up the next job and dictation), then finish the
/// batch it was part of so "unload after each use" still unloads.
async fn abandon(
    app: &AppHandle,
    req: &CliRequest,
    job_id: &str,
    work: std::pin::Pin<&mut impl std::future::Future<Output = Result<Value, String>>>,
) {
    if req.cmd == "import-meeting" {
        let _ =
            crate::meetings::commands::meeting_import::cancel_meeting_processing(app.clone(), Some(job_id.to_string()));
        let _ = work.await;
        return;
    }
    if req.cmd != "transcribe" {
        let _ = work.await;
        return;
    }
    if let Some(path) = req.args.get("path").and_then(Value::as_str) {
        let _ = crate::files::commands::file_transcription::cancel_file_transcription(
            path.to_string(),
            Some(job_id.to_string()),
        )
        .await;
    }
    let _ = work.await;
    // Unloading takes the engine locks and frees GBs: not on an async worker.
    let app = app.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || {
        crate::files::commands::file_transcription::maybe_unload_after_file_batch(&app, &app.state::<AudioState>());
    })
    .await;
}

fn engine_name(e: &ASREngine) -> &'static str {
    e.id()
}

fn is_recording(state: &AudioState) -> bool {
    state.recording_handle.lock().map(|h| h.is_some()).unwrap_or(false)
}

fn status(app: &AppHandle) -> Value {
    use std::sync::atomic::Ordering;
    let state = app.state::<AudioState>();
    let engine = state.active_engine.lock().map(|e| *e).unwrap_or(ASREngine::Whisper);
    let (model, backend) = match engine {
        ASREngine::Whisper => {
            let w = state.whisper_snapshot();
            (w.model, w.backend)
        }
        other => match state.gguf_snapshot(other) {
            Some(g) if g.loaded => (g.model_id, g.backend),
            Some(g) => (None, g.backend),
            None => (None, String::new()),
        },
    };
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "microphone_permission": crate::app::commands::permissions::check_microphone_permission_blocking(),
        "pid": std::process::id(),
        "recording": is_recording(&state),
        // A meeting recording, call or in person (saved to Meetings, not dictation history).
        "meeting": is_recording(&state)
            && (state.last_recording_is_dual_channel.load(Ordering::SeqCst)
                || state.last_recording_is_in_person.load(Ordering::SeqCst)),
        "paused": state.recording_paused.load(Ordering::Relaxed),
        "engine": engine_name(&engine),
        "model": model,
        "backend": if backend.is_empty() { Value::Null } else { Value::String(backend) },
        "engine_loading": state.engine_loading.load(Ordering::Relaxed),
        "ui_ready": ui_ready(&state),
    })
}

/// One value from the frontend's settings.json.
fn setting(key: &str) -> Option<Value> {
    crate::app::settings_file::read_settings().and_then(|mut v| v.get_mut(key).map(Value::take))
}

/// The Settings → Models "GPU / CPU" choice, as the frontend passes it to file jobs.
fn use_gpu_setting() -> bool {
    setting("asr_backend")
        .and_then(|v| v.as_str().map(|s| s != "cpu"))
        .unwrap_or(true)
}

/// The model a CLI file job should use: the one loaded now, else the one
/// selected in Settings. Without one, a job after auto-unload would load a
/// default model instead of the user's.
fn cli_model(state: &AudioState, engine: ASREngine) -> Option<String> {
    let loaded = match engine {
        ASREngine::Whisper => state.whisper_snapshot().model,
        other => state.gguf_snapshot(other).filter(|s| s.loaded).and_then(|s| s.model_id),
    };
    let key = engine.model_setting();
    loaded.or_else(|| {
        setting(key)?
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

async fn handle(app: &AppHandle, cmd: &str, args: &Value, job_id: &str) -> Result<Value, String> {
    match cmd {
        "status" => Ok(status(app)),
        // What the meeting being recorded has said so far (`taurscribe mcp`).
        "live-meeting" => {
            let meeting = app
                .state::<AudioState>()
                .recording_meeting
                .lock()
                .ok()
                .and_then(|m| m.clone());
            Ok(json!({
                "live": crate::meetings::meeting_live::snapshot(),
                "app": meeting.as_ref().map(|m| m.app_name.clone()),
                "title": meeting.as_ref().map(|m| m.title.clone()).filter(|t| !t.is_empty()),
            }))
        }
        "meeting-processing" => {
            crate::meetings::commands::meeting_import::get_meeting_import_status().map(|status| json!(status))
        }
        "stop-meeting" => crate::meetings::commands::meeting_import::cancel_meeting_processing(app.clone(), None)
            .map(|cancelled| json!({"cancelled":cancelled})),
        "import-meeting" => {
            let paths: Vec<String> = serde_json::from_value(args.get("paths").cloned().ok_or("paths required")?)
                .map_err(|e| e.to_string())?;
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .ok_or("title required")?
                .to_string();
            let state = app.state::<AudioState>();
            let engine = *state.active_engine.lock().map_err(|e| e.to_string())?;
            let model = args
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| cli_model(&state, engine));
            let expected = args.get("speakers").and_then(Value::as_u64).map(|n| n as usize);
            let begin = std::time::Instant::now();
            let id = crate::meetings::commands::meeting_import::import_meeting_recordings(
                app.clone(),
                state,
                paths,
                title,
                expected,
                model,
                Some(
                    args.get("use_gpu")
                        .and_then(Value::as_bool)
                        .unwrap_or_else(use_gpu_setting),
                ),
                Some(job_id.to_string()),
            )
            .await?;
            let detail = crate::meetings::commands::meetings::get_meeting_detail(id).await?;
            Ok(
                json!({"meeting_id":id,"title":detail.title,"duration_ms":detail.duration_ms,"processing_ms":begin.elapsed().as_millis(),"speaker_count":detail.speaker_count,"transcription_model":detail.transcription_model,"word_count":detail.transcript_raw.split_whitespace().count(),"transcript":detail.transcript_raw}),
            )
        }
        "benchmark" => {
            let result = crate::speech::commands::benchmark::benchmark_compute_devices(
                app.state::<AudioState>(),
                app.clone(),
                None,
                None,
                None,
                None,
                None,
            )
            .await?;
            match (result.data, result.error) {
                (Some(report), _) => serde_json::to_value(report).map_err(|e| e.to_string()),
                (None, Some(e)) => Err(e.message),
                (None, None) => Err("the speed test failed".into()),
            }
        }
        "dictate" => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or("toggle");
            let recording = is_recording(&app.state::<AudioState>());
            let ends_recording = recording && matches!(action, "stop" | "toggle");
            let ready = if ends_recording {
                use std::sync::atomic::Ordering::Relaxed;
                dictate_allowed(
                    true,
                    UI_LISTENING.load(Relaxed),
                    UI_BUSY.load(Relaxed),
                    app.state::<AudioState>().recording_session_transition_active(),
                )
            } else {
                ui_ready(&app.state::<AudioState>())
            };
            if !ready {
                return Err("Taurscribe is busy (starting, loading a model, or finishing the last dictation); try again in a moment".into());
            }
            let event = match action {
                "start" if recording => return Err("already recording".into()),
                "stop" if !recording => return Err("not recording".into()),
                "start" => crate::app::events::HOTKEY_START_RECORDING,
                "stop" => crate::app::events::HOTKEY_STOP_RECORDING,
                "toggle" => crate::app::events::HOTKEY_TOGGLE_RECORDING,
                other => return Err(format!("unknown dictate action: {other}")),
            };
            // Marked as the CLI's: an explicit `stop` / `toggle` also ends a meeting
            // recording, which the global hotkey doesn't.
            app.emit(event, json!({ "source": "cli" })).map_err(|e| e.to_string())?;
            Ok(json!({ "sent": event, "was_recording": recording }))
        }
        "transcribe" => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or("`path` is required")?
                .to_string();
            if !std::path::Path::new(&path).is_file() {
                return Err(format!("no such file: {path}"));
            }
            let state = app.state::<AudioState>();
            let engine = state.active_engine.lock().map(|e| *e).unwrap_or(ASREngine::Whisper);
            let model = cli_model(&state, engine);
            // More files follow in this CLI batch: don't auto-unload in between.
            let defer_unload = args.get("defer_unload").and_then(Value::as_bool).unwrap_or(false);
            let res = crate::files::commands::file_transcription::transcribe_file(
                app.clone(),
                state,
                path,
                Some(engine_name(&engine).to_string()),
                model,
                Some(job_id.to_string()),
                Some(defer_unload),
                Some(use_gpu_setting()),
            )
            .await?;
            serde_json::to_value(res).map_err(|e| e.to_string())
        }
        other => Err(format!("unknown command: {other}")),
    }
}

#[cfg(test)]
mod request_timeout_tests {
    use super::read_request_line;
    use std::time::Duration;
    use tokio::io::{AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn an_idle_client_times_out_and_a_prompt_one_is_read() {
        let (_idle_client, server) = tokio::io::duplex(64);
        let mut line = String::new();
        let err = read_request_line(&mut BufReader::new(server), &mut line, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);

        let (mut client, server) = tokio::io::duplex(64);
        client.write_all(b"{}\n").await.unwrap();
        let n = read_request_line(&mut BufReader::new(server), &mut line, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!((n, line.as_str()), (3, "{}\n"));
    }
}
