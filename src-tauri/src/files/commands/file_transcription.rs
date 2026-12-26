//! File drag-and-drop transcription (Whisper / Granite 5 / Cohere).

use crate::app::lock::Recover as _;
use crate::app::state::AudioState;
use crate::app::types::ASREngine;
use crate::app::utils::clean_transcript;
use crate::speech::lanes;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter, State};

/// Audio and video files the app can read (the same list as `MEDIA_EXTS` in src/shared/mediaFiles.ts).
const MEDIA_EXTS: [&str; 11] = [
    "wav", "mp3", "m4a", "aac", "flac", "ogg", "opus", "webm", "mkv", "mp4", "mov",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileProgressStatus {
    #[serde(rename = "loading model")]
    LoadingModel,
    #[serde(rename = "decoding")]
    Decoding,
    #[serde(rename = "resampling")]
    Resampling,
    #[serde(rename = "detecting speech")]
    DetectingSpeech,
    #[serde(rename = "transcribing")]
    Transcribing,
    #[serde(rename = "finalizing")]
    Finalizing,
    #[serde(rename = "done")]
    Done,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "cancelled")]
    Cancelled,
    #[serde(rename = "paused")]
    Paused,
    #[serde(rename = "paused by user")]
    PausedByUser,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct FileTranscriptionProgress {
    pub path: String,
    pub job_id: Option<String>,
    pub percent: u8,
    pub status: FileProgressStatus,
    pub error: Option<String>,
    pub steps_started: Vec<String>,
    pub steps_completed: Vec<String>,
    pub model_id: Option<String>,
    pub backend: Option<String>,
    /// Completed speech chunks only; excludes loading, decoding, and VAD.
    pub transcribed_audio_ms: Option<u64>,
    pub transcription_time_ms: Option<u64>,
}

#[derive(Serialize)]
pub struct FileTranscriptionResult {
    pub transcript: String,
    /// Duration of the original audio file in milliseconds.
    pub audio_duration_ms: i64,
    /// Wall-clock time taken to transcribe in milliseconds.
    pub processing_time_ms: i64,
}

// ── Cancellation (same pattern as model downloads) ───────────────────────────

struct FileJobState {
    flag: Arc<AtomicBool>,
    job_id: Option<String>,
    /// Highest percent sent so far: each window of a long file restarts its
    /// own steps, and the bar must not move backwards.
    last_percent: u8,
    timing: FileTiming,
    steps_started: Vec<String>,
    steps_completed: Vec<String>,
    model_id: Option<String>,
    backend: Option<String>,
}

#[derive(Default)]
struct FileTiming {
    speech_samples: u64,
    inference_time: std::time::Duration,
}

impl FileTiming {
    fn record(&mut self, samples: usize, elapsed: std::time::Duration) {
        self.speech_samples += samples as u64;
        self.inference_time += elapsed;
    }

    fn snapshot(&self) -> (Option<u64>, Option<u64>) {
        if self.speech_samples == 0 {
            return (None, None);
        }
        (
            Some(self.speech_samples * 1000 / 16000),
            Some(self.inference_time.as_millis().max(1) as u64),
        )
    }
}

static FILE_TRANSCRIBE_CANCEL: OnceLock<Mutex<HashMap<String, FileJobState>>> = OnceLock::new();

fn cancel_flags() -> &'static Mutex<HashMap<String, FileJobState>> {
    FILE_TRANSCRIBE_CANCEL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// True while any file (from the UI or the CLI) is being transcribed.
pub(crate) fn file_job_active() -> bool {
    !cancel_flags().lock_or_recover().is_empty()
}

fn register_cancel_flag(path: &str, job_id: Option<String>) -> Result<Arc<AtomicBool>, String> {
    let flag = Arc::new(AtomicBool::new(false));
    let mut jobs = cancel_flags().lock_or_recover();
    if jobs.contains_key(path) {
        return Err("This file is already being transcribed".into());
    }
    jobs.insert(
        path.to_string(),
        FileJobState {
            flag: Arc::clone(&flag),
            job_id,
            last_percent: 0,
            timing: FileTiming::default(),
            steps_started: Vec::new(),
            steps_completed: Vec::new(),
            model_id: None,
            backend: None,
        },
    );
    Ok(flag)
}

#[cfg(test)]
fn unregister_cancel_flag(path: &str) {
    cancel_flags().lock_or_recover().remove(path);
}

/// UI requests name a particular run, so a delayed cancellation cannot stop a
/// successor reading the same file. Path-only callers retain their CLI behavior.
#[tauri::command]
pub async fn cancel_file_transcription(path: String, job_id: Option<String>) -> Result<(), String> {
    if let Some(job) = cancel_flags().lock_or_recover().get(&path) {
        if job_id.is_some() && job_id != job.job_id {
            log::info!("[FILE_TRANSCRIBE] Ignoring cancel for superseded job {:?}", job_id);
            return Ok(());
        }
        job.flag.store(true, Ordering::Relaxed);
        log::info!("[FILE_TRANSCRIBE] Cancel requested for {}", path);
    }
    Ok(())
}

/// Longest a file job waits for a busy engine before giving up.
const FILE_SLOT_WAIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Takes the speech engine, waiting while something else has it: a file that
/// waited for a recording starts as the recording stops, while its last words
/// are still being transcribed on the same engine.
fn lock_engine<'a, T>(
    engine: &'a Mutex<T>,
    name: &str,
    cancel: &AtomicBool,
) -> Result<std::sync::MutexGuard<'a, T>, String> {
    let deadline = std::time::Instant::now() + FILE_SLOT_WAIT;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Transcription cancelled".into());
        }
        match engine.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if std::time::Instant::now() >= deadline => {
                return Err(format!(
                    "{name} is still busy with another transcription; try this file again"
                ));
            }
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
}

/// Takes the model gate and the recording-transition gate together, retrying
/// while either is busy. Nothing is held between attempts, so a waiting file job
/// never blocks the recording, load or import it is waiting for.
///
/// A `separate` job has its own model on another device (lanes.rs), so it
/// doesn't wait for a recording to finish.
async fn wait_for_file_slot(
    state: &AudioState,
    cancel: &AtomicBool,
    separate: bool,
) -> Result<
    (
        crate::app::state::ModelOperationGuard,
        Option<crate::app::state::RecordingTransitionGuard>,
    ),
    String,
> {
    let deadline = std::time::Instant::now() + FILE_SLOT_WAIT;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Transcription cancelled".into());
        }
        let attempt = state.begin_model_operation().and_then(|operation| {
            if state.engine_loading.load(Ordering::Acquire) {
                return Err(
                    "ASR model is still loading; wait until the engine is ready before transcribing a file".to_string(),
                );
            }
            let transition = (!separate).then(|| state.begin_recording_transition()).transpose()?;
            Ok((operation, transition))
        });
        match attempt {
            Ok(slot) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Transcription cancelled".into());
                }
                return Ok(slot);
            }
            Err(error) if std::time::Instant::now() >= deadline => return Err(error),
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
}

/// A reserved file job: its cancel flag, registration, turn and gates.
struct FileReservation {
    cancel: Arc<AtomicBool>,
    registration: FileJobRegistration,
    turn: FileTurn,
    operation: crate::app::state::ModelOperationGuard,
    transition: Option<crate::app::state::RecordingTransitionGuard>,
}

async fn reserve_file_job(
    state: &AudioState,
    path: &str,
    job_id: Option<String>,
    separate: bool,
) -> Result<FileReservation, String> {
    let cancel = register_cancel_flag(path, job_id)?;
    let registration = FileJobRegistration {
        path: path.into(),
        flag: cancel.clone(),
    };
    // The turn first, holding nothing: the model gate only once it's this file's go.
    let turn = wait_for_file_turn(&cancel, FILE_SLOT_WAIT).await?;
    let (operation, transition) = wait_for_file_slot(state, &cancel, separate).await?;
    Ok(FileReservation {
        cancel,
        registration,
        turn,
        operation,
        transition,
    })
}

/// Transcribe an audio file using the currently active ASR engine.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn transcribe_file(
    app: AppHandle,
    state: State<'_, AudioState>,
    path: String,
    expected_engine: Option<String>,
    expected_model_id: Option<String>,
    job_id: Option<String>,
    defer_auto_unload: Option<bool>,
    use_gpu: Option<bool>,
) -> Result<FileTranscriptionResult, String> {
    if crate::library::storage::move_in_progress() {
        return Err("A storage folder is being moved (Settings → Storage); try again when the move finishes".into());
    }

    // Said now, not after the wait below: that can be a whole meeting.
    let checked = std::path::PathBuf::from(&path);
    tauri::async_runtime::spawn_blocking(move || crate::audio::audio_decode::check_readable(&checked))
        .await
        .map_err(|e| format!("Could not check the file: {e}"))??;

    // New file requests wait behind a recording that is starting or stopping
    // (including a meeting's final pass), a model load or a meeting import,
    // instead of failing: the Files queue advances the moment one job ends, so
    // failing here would fail every remaining queued file at once. Per-chunk
    // priority then protects the live recording on the shared engine.
    let separate = tauri::async_runtime::spawn_blocking(|| lanes::is_separate(lanes::Job::Files))
        .await
        .map_err(|e| e.to_string())?;
    let FileReservation {
        cancel,
        registration,
        turn,
        operation: model_operation,
        transition,
    } = reserve_file_job(&state, &path, job_id, separate).await?;
    let model_operation = Arc::new(model_operation);
    drop(transition);
    let whisper = state.whisper.clone();
    let active_engine = *state.active_engine.lock_or_recover();
    let actual_engine = active_engine.id();
    if expected_engine
        .as_deref()
        .is_some_and(|expected| expected != actual_engine)
    {
        return Err("The active engine changed after this file was queued. Re-run it with the desired model.".into());
    }
    let path_for_task = path.clone();
    let app_for_task = app.clone();
    let state_for_task = (*state).clone();

    // A detached blocking job still owns its model gate and registration.
    let worker_operation = model_operation.clone();
    let res = crate::app::memory::spawn_inference_worker(move || {
        let _registration = registration;
        let _operation = worker_operation;
        // Held for the whole job; waiting jobs can still be cancelled.
        let _turn = turn;
        let model_id = expected_model_id
            .clone()
            .or_else(|| lanes::main_model(&state_for_task, active_engine));
        let lane = separate
            .then(|| {
                emit_progress(&app_for_task, &path_for_task, 0, FileProgressStatus::LoadingModel, None);
                lanes::open(lanes::Job::Files, active_engine, model_id.as_deref())
            })
            .flatten();
        let main = FileEngines {
            whisper,
            gguf: state_for_task.gguf_manager(active_engine),
            lane: None,
        };
        let engines = match lane {
            Some(lane) => FileEngines {
                whisper: lane.whisper(),
                gguf: lane.gguf(active_engine),
                lane: Some((lane, Box::new(main))),
            },
            None => main,
        };
        let result = transcribe_file_blocking(
            &app_for_task,
            &path_for_task,
            active_engine,
            engines,
            cancel,
            expected_model_id.as_deref(),
            !use_gpu.unwrap_or(true),
        );
        crate::app::tray::reconcile_model_loaded_tray(&app_for_task, &state_for_task);
        result
    })
    .await
    .map_err(|e| format!("transcribe_file task failed: {}", e))
    .and_then(|r| r);

    state.touch_activity();
    drop(model_operation);

    if !defer_auto_unload.unwrap_or(false) {
        maybe_unload_after_file_batch(&app, &state);
    }

    res
}

/// What a re-transcription saved.
#[derive(Debug, Clone, Serialize)]
pub struct Retranscription {
    pub transcript: String,
    pub engine: String,
    pub model_id: String,
    pub processing_time_ms: i64,
}

/// Transcribes a History entry's recording again with the loaded model (the
/// same one or another the user switched to) and saves the result as the
/// entry's text. A dictation whose transcription failed is retried this way.
#[tauri::command]
pub async fn retranscribe_transcript_history(
    app: AppHandle,
    state: State<'_, AudioState>,
    id: i64,
) -> Result<Retranscription, String> {
    let path = tauri::async_runtime::spawn_blocking(move || {
        crate::library::commands::history::history_audio(&crate::library::commands::history::ensure_history_db()?, id)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(String::from)?;
    if !Path::new(&path).exists() {
        return Err("This entry's recording is no longer on disk, so it can't be transcribed again.".into());
    }
    let engine = *state.active_engine.lock_or_recover();
    let model_id = match engine {
        // The snapshot, not the engine lock: a running transcription held
        // that lock and stalled this async worker behind it (audit F22).
        ASREngine::Whisper => state.whisper_snapshot().model,
        other => state
            .gguf_snapshot(other)
            .and_then(|s| if s.loaded { s.model_id } else { None }),
    }
    .ok_or("Load a speech model first (Load Model), then re-transcribe.")?;
    let result = transcribe_file(
        app,
        state,
        path,
        Some(engine.id().to_string()),
        Some(model_id.clone()),
        None,
        None,
        None,
    )
    .await?;
    if result.transcript.trim().is_empty() {
        return Err("No speech was recognized in this recording. The entry was left unchanged.".into());
    }
    let saved = Retranscription {
        transcript: result.transcript,
        engine: engine.id().to_string(),
        model_id,
        processing_time_ms: result.processing_time_ms,
    };
    let row = saved.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::library::commands::history::replace_with_retranscription(
            &crate::library::commands::history::ensure_history_db()?,
            id,
            &row.transcript,
            &row.engine,
            Some(&row.model_id),
            row.processing_time_ms,
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(String::from)?;
    crate::library::meeting_sync::request_sync();
    Ok(saved)
}

pub(crate) fn maybe_unload_after_file_batch(app: &AppHandle, state: &AudioState) {
    if state.auto_unload_seconds.load(Ordering::Relaxed) != 1 {
        return;
    }
    if let Ok(unloaded) = state.unload_all_loaded_asr() {
        if !unloaded.is_empty() {
            crate::app::memory::trim_process_memory();
            crate::app::tray::reconcile_model_loaded_tray(app, state);
            let _ = app.emit(crate::app::events::MODEL_UNLOADED, ());
            let _ = app.emit(
                crate::app::events::MODEL_AUTO_UNLOADED,
                serde_json::json!({
                    "timeout_seconds": 1,
                    "unloaded_engines": unloaded,
                }),
            );
            let _ = crate::app::tray::update_tray_icon(app, crate::app::types::AppState::Ready);
        }
    }
}

#[tauri::command]
pub async fn finish_file_transcription_batch(app: AppHandle, state: State<'_, AudioState>) -> Result<(), String> {
    let state = (*state).clone();
    tauri::async_runtime::spawn_blocking(move || maybe_unload_after_file_batch(&app, &state))
        .await
        .map_err(|e| format!("finish_file_transcription_batch task failed: {e}"))
}

fn emit_progress(app: &AppHandle, path: &str, percent: u8, status: FileProgressStatus, error: Option<String>) {
    let (job_id, percent, timing, steps_started, steps_completed, model_id, backend) =
        match cancel_flags().lock_or_recover().get_mut(path) {
            Some(job) => {
                let percent = if !matches!(
                    status,
                    FileProgressStatus::Cancelled | FileProgressStatus::Error | FileProgressStatus::Done
                ) {
                    percent.max(job.last_percent)
                } else {
                    percent
                };
                job.last_percent = percent;
                let step = match status {
                    FileProgressStatus::LoadingModel => Some("model"),
                    FileProgressStatus::Decoding => Some("open"),
                    FileProgressStatus::Resampling => Some("convert"),
                    FileProgressStatus::DetectingSpeech => Some("speech"),
                    FileProgressStatus::Transcribing => Some("recognize"),
                    FileProgressStatus::Finalizing => Some("finalize"),
                    _ => None,
                };
                if let Some(step) = step {
                    push_step(&mut job.steps_started, step);
                }
                if status == FileProgressStatus::Resampling {
                    push_step(&mut job.steps_completed, "open");
                }
                if status == FileProgressStatus::Finalizing || status == FileProgressStatus::Done {
                    for step in ["open", "convert", "speech", "recognize"] {
                        push_step(&mut job.steps_completed, step);
                    }
                }
                if status == FileProgressStatus::Done {
                    push_step(&mut job.steps_completed, "finalize");
                }
                (
                    job.job_id.clone(),
                    percent,
                    job.timing.snapshot(),
                    job.steps_started.clone(),
                    job.steps_completed.clone(),
                    job.model_id.clone(),
                    job.backend.clone(),
                )
            }
            None => (None, percent, (None, None), Vec::new(), Vec::new(), None, None),
        };
    let _ = app.emit(
        crate::app::events::FILE_TRANSCRIPTION_PROGRESS,
        FileTranscriptionProgress {
            path: path.to_string(),
            job_id,
            percent,
            status,
            error,
            steps_started,
            steps_completed,
            model_id,
            backend,
            transcribed_audio_ms: timing.0,
            transcription_time_ms: timing.1,
        },
    );
}

fn push_step(steps: &mut Vec<String>, step: &str) {
    if !steps.iter().any(|existing| existing == step) {
        steps.push(step.into());
    }
}
fn report_model(path: &str, id: Option<String>, backend: String) {
    if let Some(job) = cancel_flags().lock_or_recover().get_mut(path) {
        job.model_id = id;
        job.backend = Some(backend);
        push_step(&mut job.steps_completed, "model");
    }
}

fn record_chunk_timing(app: &AppHandle, path: &str, samples: usize, elapsed: std::time::Duration) {
    let percent = {
        let mut jobs = cancel_flags().lock_or_recover();
        let Some(job) = jobs.get_mut(path) else { return };
        job.timing.record(samples, elapsed);
        job.last_percent
    };
    emit_progress(app, path, percent, FileProgressStatus::Transcribing, None);
}

fn wait_for_background(
    app: &AppHandle,
    path: &str,
    whisper: &Arc<Mutex<crate::speech::whisper::WhisperManager>>,
    cancel: &Arc<AtomicBool>,
) -> Result<crate::speech::asr_priority::Background, String> {
    // Says why it waits ("paused" for a recording, "paused by user" for
    // Pause all), again whenever the reason changes.
    let mut reported: Option<bool> = None;
    let priority = lanes::priority_of(whisper);
    priority.background(|| {
        ensure_not_cancelled(app, path, cancel)?;
        let by_user = priority.user_paused();
        if reported != Some(by_user) {
            emit_progress(
                app,
                path,
                0,
                if by_user {
                    FileProgressStatus::PausedByUser
                } else {
                    FileProgressStatus::Paused
                },
                None,
            );
            reported = Some(by_user);
        }
        Ok(())
    })
}

/// "Pause all" / "Resume" in Files. The file being transcribed stops after
/// its current section; queued files wait. Dictation keeps working.
#[tauri::command]
pub fn set_file_transcription_paused(app: AppHandle, paused: bool) {
    crate::speech::asr_priority::shared().set_user_paused(paused);
    let _ = app.emit(crate::app::events::FILE_TRANSCRIPTION_PAUSED, paused);
}

#[tauri::command]
pub fn get_file_transcription_paused() -> bool {
    crate::speech::asr_priority::shared().user_paused()
}

/// Writes a transcript to a `.txt` or `.md` file the user chose in a save dialog.
#[tauri::command]
pub async fn export_file_transcript(path: String, text: String) -> Result<(), String> {
    let target = std::path::PathBuf::from(&path);
    let ext = target
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();
    if !["txt", "md"].contains(&ext.as_str()) {
        return Err("Export as a .txt or .md file".into());
    }
    tauri::async_runtime::spawn_blocking(move || std::fs::write(&target, text))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Could not write {path}: {e}"))
}

/// Shows a transcribed file's source audio in Finder / Explorer. Async so a
/// slow or sleeping drive doesn't stall the main thread.
#[tauri::command]
pub async fn reveal_file_source(app: AppHandle, path: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let file = std::path::Path::new(&path);
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();
    if !MEDIA_EXTS.contains(&ext.as_str()) {
        return Err("Only audio files can be shown".into());
    }
    let owned = file.to_path_buf();
    if !tauri::async_runtime::spawn_blocking(move || owned.is_file())
        .await
        .map_err(|e| e.to_string())?
    {
        return Err("The original file was moved or deleted".into());
    }
    app.opener()
        .reveal_item_in_dir(file)
        .map_err(|e| format!("Could not show the file: {e}"))
}

/// One file job uses the engines at a time. A token rather than a mutex guard:
/// the turn is taken before the job's model gate (audit F13: a queued file
/// held the gate for up to 30 minutes while it waited, refusing every model
/// switch and unload), then moves to the job's worker thread.
static FILE_JOB_BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
pub(crate) struct FileTurn(());

/// Tests that take the global file turn run one at a time.
#[cfg(test)]
pub(crate) static TURN_TESTS: Mutex<()> = Mutex::new(());

impl Drop for FileTurn {
    fn drop(&mut self) {
        FILE_JOB_BUSY.store(false, Ordering::Release);
    }
}

fn try_take_file_turn() -> Option<FileTurn> {
    FILE_JOB_BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .ok()
        .map(|_| FileTurn(()))
}

const TURN_TIMEOUT_MESSAGE: &str =
    "Timed out waiting for another file transcription to finish; try again when it completes";

/// Waits until no other file job is transcribing, checking for cancellation and
/// failing closed after `timeout` so a stuck holder cannot stall queued jobs forever.
#[cfg(test)]
fn wait_for_file_turn_with_timeout<C>(timeout: std::time::Duration, mut check_cancelled: C) -> Result<FileTurn, String>
where
    C: FnMut() -> Result<(), String>,
{
    let deadline = std::time::Instant::now() + timeout;
    loop {
        check_cancelled()?;
        if let Some(turn) = try_take_file_turn() {
            check_cancelled()?;
            return Ok(turn);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(TURN_TIMEOUT_MESSAGE.into());
        }
        std::thread::sleep(
            deadline
                .saturating_duration_since(now)
                .min(std::time::Duration::from_millis(100)),
        );
    }
}

/// The same wait for a queued request, holding nothing else meanwhile.
async fn wait_for_file_turn(cancel: &AtomicBool, timeout: std::time::Duration) -> Result<FileTurn, String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Transcription cancelled".into());
        }
        if let Some(turn) = try_take_file_turn() {
            return Ok(turn);
        }
        if std::time::Instant::now() >= deadline {
            return Err(TURN_TIMEOUT_MESSAGE.into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

fn ensure_not_cancelled(app: &AppHandle, path: &str, cancel: &Arc<AtomicBool>) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        emit_progress(
            app,
            path,
            0,
            FileProgressStatus::Cancelled,
            Some("Cancelled by user".to_string()),
        );
        Err("Transcription cancelled".to_string())
    } else {
        Ok(())
    }
}

pub(crate) fn file_model_needs_load(expected: Option<&str>, loaded: Option<&str>) -> Result<bool, String> {
    if let (Some(expected), Some(loaded)) = (expected, loaded) {
        if expected != loaded {
            return Err(
                "The loaded model changed after this file was queued. Re-run it with the desired model.".into(),
            );
        }
    }
    Ok(loaded.is_none())
}

/// The speech engines a file can be transcribed with; `active_engine` picks one.
struct FileEngines {
    whisper: Arc<Mutex<crate::speech::whisper::WhisperManager>>,
    /// The GGUF engine's manager when `active_engine` is not Whisper.
    gguf: Option<Arc<Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
    /// The other device these are on (lanes.rs), and dictation's models to go
    /// back to when RAM runs low.
    lane: Option<(Arc<lanes::LaneUse>, Box<FileEngines>)>,
}

impl FileEngines {
    /// Between windows: back to dictation's models when RAM is low and they
    /// have this file's model loaded.
    fn leave_lane_if_low(&mut self, engine: ASREngine, model_id: Option<&str>) {
        if !self.lane.as_ref().is_some_and(|(lane, _)| lane.should_leave()) {
            return;
        }
        let Some((lane, main)) = self.lane.take() else { return };
        if model_id.is_some() && main.loaded_model(engine).as_deref() == model_id {
            log::warn!("[LANES] Memory is low; the file continues on dictation's model");
            *self = *main;
            drop(lane);
            lanes::unload_idle(std::time::Duration::ZERO);
        } else {
            self.lane = Some((lane, main));
        }
    }

    fn loaded_model(&self, engine: ASREngine) -> Option<String> {
        match engine {
            ASREngine::Whisper => self.whisper.lock_or_recover().get_current_model().cloned(),
            _ => self.gguf.as_ref()?.lock_or_recover().get_status().model_id,
        }
    }

    fn gguf(&self, engine: ASREngine) -> Result<&Arc<Mutex<crate::speech::gguf_asr::GgufAsrManager>>, String> {
        self.gguf
            .as_ref()
            .ok_or_else(|| format!("{} engine is unavailable", engine.label()))
    }
}

fn transcribe_file_blocking(
    app: &AppHandle,
    path: &str,
    active_engine: ASREngine,
    mut engines: FileEngines,
    cancel: Arc<AtomicBool>,
    expected_model_id: Option<&str>,
    force_cpu: bool,
) -> Result<FileTranscriptionResult, String> {
    let transcribe_start = std::time::Instant::now();
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();

    if !MEDIA_EXTS.contains(&ext.as_str()) {
        return Err(format!(
            "Unsupported format: .{ext}. Supported: {}",
            MEDIA_EXTS.join(", ").to_uppercase()
        ));
    }

    ensure_not_cancelled(app, path, &cancel)?;

    // One file job uses the engines at a time (the caller holds its
    // `FileTurn`): the windows below take the engine with try_lock, so a
    // second job running alongside would fail with "busy".

    // Validate and reload under the same model lock, on the blocking worker.
    // An unloaded selected model is normal after auto-unload; a different
    // resident model still means the queued selection is stale.
    {
        let whisper = &engines.whisper;
        let _priority = wait_for_background(app, path, whisper, &cancel)?;
        match active_engine {
            ASREngine::Whisper => {
                let mut model = whisper.lock().map_err(|e| e.to_string())?;
                if file_model_needs_load(expected_model_id, model.get_current_model().map(String::as_str))? {
                    emit_progress(app, path, 0, FileProgressStatus::LoadingModel, None);
                    model.initialize(expected_model_id, force_cpu)?;
                }
                report_model(
                    path,
                    model.get_current_model().cloned(),
                    model.get_backend().to_string(),
                );
            }
            ASREngine::Granite | ASREngine::Cohere => {
                let manager = engines.gguf(active_engine)?;
                let mut model = manager.lock().map_err(|e| e.to_string())?;
                if file_model_needs_load(expected_model_id, model.get_status().model_id.as_deref())? {
                    emit_progress(app, path, 0, FileProgressStatus::LoadingModel, None);
                    model.initialize(expected_model_id, force_cpu)?;
                }
                let status = model.get_status();
                report_model(path, status.model_id, status.backend);
            }
        }
    }
    ensure_not_cancelled(app, path, &cancel)?;

    emit_progress(app, path, 5, FileProgressStatus::Decoding, None);

    // Process bounded windows so decoding a long file does not exhaust memory.
    let mut parts = Vec::<String>::new();
    let mut conversion_reported = false;
    let model_id = engines.loaded_model(active_engine);
    let (decoded_frames, sample_rate) = stream_file_windows(
        Path::new(path),
        16_000 * 120,
        || {
            ensure_not_cancelled(app, path, &cancel)?;
            if !conversion_reported {
                emit_progress(app, path, 5, FileProgressStatus::Resampling, None);
                conversion_reported = true;
            }
            Ok(())
        },
        |window, decoded_so_far, expected_frames| {
            ensure_not_cancelled(app, path, &cancel)?;
            engines.leave_lane_if_low(active_engine, model_id.as_deref());
            let text = transcribe_file_window(app, path, active_engine, &engines, &cancel, window)?;
            if !text.trim().is_empty() {
                parts.push(text);
            }
            if let Some(total) = expected_frames.filter(|total| *total > 0) {
                let percent = (53.0 + decoded_so_far as f64 / total as f64 * 42.0).min(95.0) as u8;
                emit_progress(app, path, percent, FileProgressStatus::Transcribing, None);
            }
            Ok(())
        },
    )?;
    if sample_rate == 0 {
        return Err("File has invalid sample rate".into());
    }
    ensure_not_cancelled(app, path, &cancel)?;
    let audio_duration_ms = (decoded_frames as f64 / sample_rate as f64 * 1000.0) as i64;
    let text = parts.join(" ");
    emit_progress(app, path, 95, FileProgressStatus::Finalizing, None);

    let (custom_vocab, _) = crate::dictation::context::load_custom_vocabulary_from_settings();
    let cleaned = clean_transcript(&text);
    let final_text = crate::dictation::context::apply_custom_vocabulary_casing(&cleaned, &custom_vocab);
    let processing_time_ms = transcribe_start.elapsed().as_millis() as i64;

    emit_progress(app, path, 100, FileProgressStatus::Done, None);

    Ok(FileTranscriptionResult {
        transcript: final_text,
        audio_duration_ms,
        processing_time_ms,
    })
}

mod windows;
use windows::{stream_file_windows, transcribe_file_window};

#[cfg(test)]
use windows::{prepare_file_window_edges, quiet_cut};

#[cfg(test)]
mod vm_feature_tests;

struct FileJobRegistration {
    path: String,
    flag: Arc<AtomicBool>,
}

impl Drop for FileJobRegistration {
    fn drop(&mut self) {
        let mut jobs = cancel_flags().lock_or_recover();
        if jobs
            .get(&self.path)
            .is_some_and(|job| Arc::ptr_eq(&job.flag, &self.flag))
        {
            jobs.remove(&self.path);
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod turn_wait_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn file_turn_wait_times_out_when_held_and_honors_cancellation() {
        let _serial = TURN_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _turn = try_take_file_turn().expect("free at the start");
            locked_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        locked_rx.recv().unwrap();

        let timeout_err = wait_for_file_turn_with_timeout(Duration::from_millis(50), || Ok(())).unwrap_err();
        assert!(
            timeout_err.contains("Timed out"),
            "expected timeout error, got: {timeout_err}"
        );

        let checks = std::cell::Cell::new(0usize);
        let started = std::time::Instant::now();
        let cancel_err = wait_for_file_turn_with_timeout(Duration::from_secs(30), || {
            let n = checks.get();
            checks.set(n + 1);
            if n >= 1 {
                Err("Transcription cancelled".into())
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(cancel_err, "Transcription cancelled");
        assert!(started.elapsed() < Duration::from_secs(1));

        release_tx.send(()).unwrap();
        holder.join().unwrap();

        let turn = wait_for_file_turn_with_timeout(Duration::from_secs(1), || Ok(())).unwrap();
        drop(turn);
    }
}
