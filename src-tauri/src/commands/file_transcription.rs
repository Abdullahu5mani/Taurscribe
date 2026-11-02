//! File drag-and-drop transcription (Whisper / Granite 5 / Qwen3).
//!
//! **Speaker diarization (planned):** VAD segments are concatenated into one mono buffer
//! before ASR, so speakers cannot be labeled yet. A future pipeline should keep
//! time-aligned regions, run diarization (embeddings + clustering or a dedicated model),
//! transcribe per speaker segment, and return labels (e.g. `Speaker 1:` / timestamps) in
//! [`FileTranscriptionResult`].

use crate::audio_preprocess;
use crate::lock::Recover as _;
use crate::state::AudioState;
use crate::types::ASREngine;
use crate::utils::clean_transcript;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter, State};

#[derive(Clone, Serialize, Deserialize)]
pub struct FileTranscriptionProgress {
    pub path: String,
    pub job_id: Option<String>,
    pub percent: u8,
    pub status: String, // "decoding" | "transcribing" | "done" | "error" | "cancelled"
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

/// Takes the model gate and the recording-transition gate together, retrying
/// while either is busy. Nothing is held between attempts, so a waiting file job
/// never blocks the recording, load or import it is waiting for.
async fn wait_for_file_slot(
    state: &AudioState,
    cancel: &AtomicBool,
) -> Result<
    (
        crate::state::ModelOperationGuard,
        crate::state::RecordingTransitionGuard,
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
            let transition = state.begin_recording_transition()?;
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

async fn reserve_file_job(
    state: &AudioState,
    path: &str,
    job_id: Option<String>,
) -> Result<
    (
        Arc<AtomicBool>,
        FileJobRegistration,
        crate::state::ModelOperationGuard,
        crate::state::RecordingTransitionGuard,
    ),
    String,
> {
    let cancel = register_cancel_flag(path, job_id)?;
    let registration = FileJobRegistration {
        path: path.into(),
        flag: cancel.clone(),
    };
    let (operation, transition) = wait_for_file_slot(state, &cancel).await?;
    Ok((cancel, registration, operation, transition))
}

/// Transcribe an audio file using the currently active ASR engine.
///
/// macOS: wrapped in spawn_blocking because speech inference
/// is synchronous and would block the AppKit main thread in Tauri 2.
// Each argument is a field of the IPC call from the frontend.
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
    if crate::storage::move_in_progress() {
        return Err("A storage folder is being moved (Settings → Storage); try again when the move finishes".into());
    }

    // New file requests wait behind a recording that is starting or stopping
    // (including a meeting's final pass), a model load or a meeting import,
    // instead of failing: the Files queue advances the moment one job ends, so
    // failing here would fail every remaining queued file at once. Per-chunk
    // priority then protects the live recording on the shared engine.
    let (cancel, registration, model_operation, transition) = reserve_file_job(&state, &path, job_id).await?;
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
    let res = crate::memory::spawn_inference_worker(move || {
        let _registration = registration;
        let _operation = worker_operation;
        let result = transcribe_file_blocking(
            &app_for_task,
            &path_for_task,
            active_engine,
            FileEngines {
                whisper,
                gguf: state_for_task.gguf_manager(active_engine),
            },
            cancel,
            expected_model_id.as_deref(),
            !use_gpu.unwrap_or(true),
        );
        crate::tray::reconcile_model_loaded_tray(&app_for_task, &state_for_task);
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

pub(crate) fn maybe_unload_after_file_batch(app: &AppHandle, state: &AudioState) {
    if state.auto_unload_seconds.load(Ordering::Relaxed) != 1 {
        return;
    }
    if let Ok(unloaded) = state.unload_all_loaded_asr() {
        if !unloaded.is_empty() {
            crate::memory::trim_process_memory();
            crate::tray::reconcile_model_loaded_tray(app, state);
            let _ = app.emit(crate::events::MODEL_UNLOADED, ());
            let _ = app.emit(
                crate::events::MODEL_AUTO_UNLOADED,
                serde_json::json!({
                    "timeout_seconds": 1,
                    "unloaded_engines": unloaded,
                }),
            );
            let _ = crate::tray::update_tray_icon(app, crate::types::AppState::Ready);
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

fn emit_progress(app: &AppHandle, path: &str, percent: u8, status: &str, error: Option<String>) {
    let (job_id, percent, timing, steps_started, steps_completed, model_id, backend) =
        match cancel_flags().lock_or_recover().get_mut(path) {
            Some(job) => {
                let percent = if !matches!(status, "cancelled" | "error" | "done") {
                    percent.max(job.last_percent)
                } else {
                    percent
                };
                job.last_percent = percent;
                let step = match status {
                    "loading model" => Some("model"),
                    "decoding" => Some("open"),
                    "resampling" => Some("convert"),
                    "detecting speech" => Some("speech"),
                    "transcribing" => Some("recognize"),
                    "finalizing" => Some("finalize"),
                    _ => None,
                };
                if let Some(step) = step {
                    push_step(&mut job.steps_started, step);
                }
                if status == "resampling" {
                    push_step(&mut job.steps_completed, "open");
                }
                if status == "finalizing" || status == "done" {
                    for step in ["open", "convert", "speech", "recognize"] {
                        push_step(&mut job.steps_completed, step);
                    }
                }
                if status == "done" {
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
        crate::events::FILE_TRANSCRIPTION_PROGRESS,
        FileTranscriptionProgress {
            path: path.to_string(),
            job_id,
            percent,
            status: status.to_string(),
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
    emit_progress(app, path, percent, "transcribing", None);
}

fn wait_for_background(
    app: &AppHandle,
    path: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<crate::asr_priority::Background, String> {
    // Says why it waits ("paused" for a recording, "paused by user" for
    // Pause all), again whenever the reason changes.
    let mut reported: Option<bool> = None;
    let priority = crate::asr_priority::shared();
    priority.background(|| {
        ensure_not_cancelled(app, path, cancel)?;
        let by_user = priority.user_paused();
        if reported != Some(by_user) {
            emit_progress(app, path, 0, if by_user { "paused by user" } else { "paused" }, None);
            reported = Some(by_user);
        }
        Ok(())
    })
}

/// "Pause all" / "Resume" in Files. The file being transcribed stops after
/// its current section; queued files wait. Dictation keeps working.
#[tauri::command]
pub fn set_file_transcription_paused(app: AppHandle, paused: bool) {
    crate::asr_priority::shared().set_user_paused(paused);
    let _ = app.emit(crate::events::FILE_TRANSCRIPTION_PAUSED, paused);
}

#[tauri::command]
pub fn get_file_transcription_paused() -> bool {
    crate::asr_priority::shared().user_paused()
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

/// Shows a transcribed file's source audio in Finder / Explorer.
#[tauri::command]
pub fn reveal_file_source(app: AppHandle, path: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let file = std::path::Path::new(&path);
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();
    // Files' sources plus the formats meeting recordings are kept in.
    if ![
        "wav", "mp3", "m4a", "aac", "flac", "ogg", "opus", "webm", "mkv", "mp4", "mov",
    ]
    .contains(&ext.as_str())
    {
        return Err("Only audio files can be shown".into());
    }
    if !file.is_file() {
        return Err("The original file was moved or deleted".into());
    }
    app.opener()
        .reveal_item_in_dir(file)
        .map_err(|e| format!("Could not show the file: {e}"))
}

static FILE_JOB_TURN: Mutex<()> = Mutex::new(());

/// Waits until no other file job is transcribing, checking for cancellation.
fn wait_for_file_turn(
    app: &AppHandle,
    path: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<std::sync::MutexGuard<'static, ()>, String> {
    loop {
        match FILE_JOB_TURN.try_lock() {
            Ok(turn) => return Ok(turn),
            Err(std::sync::TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                ensure_not_cancelled(app, path, cancel)?;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
}

fn ensure_not_cancelled(app: &AppHandle, path: &str, cancel: &Arc<AtomicBool>) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        emit_progress(app, path, 0, "cancelled", Some("Cancelled by user".to_string()));
        Err("Transcription cancelled".to_string())
    } else {
        Ok(())
    }
}

pub(super) fn file_model_needs_load(expected: Option<&str>, loaded: Option<&str>) -> Result<bool, String> {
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
    whisper: Arc<Mutex<crate::whisper::WhisperManager>>,
    /// The GGUF engine's manager when `active_engine` is not Whisper.
    gguf: Option<Arc<Mutex<crate::gguf_asr::GgufAsrManager>>>,
}

impl FileEngines {
    fn gguf(&self, engine: ASREngine) -> Result<&Arc<Mutex<crate::gguf_asr::GgufAsrManager>>, String> {
        self.gguf
            .as_ref()
            .ok_or_else(|| format!("{} engine is unavailable", engine.label()))
    }
}

fn transcribe_file_blocking(
    app: &AppHandle,
    path: &str,
    active_engine: ASREngine,
    engines: FileEngines,
    cancel: Arc<AtomicBool>,
    expected_model_id: Option<&str>,
    force_cpu: bool,
) -> Result<FileTranscriptionResult, String> {
    let whisper = &engines.whisper;
    let transcribe_start = std::time::Instant::now();
    // Validate extension
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();

    let supported = ["wav", "mp3", "m4a", "aac", "flac", "ogg", "mp4", "mov"];
    if !supported.contains(&ext.as_str()) {
        return Err(format!(
            "Unsupported format: .{ext}. Supported: WAV, MP3, M4A, FLAC, OGG"
        ));
    }

    ensure_not_cancelled(app, path, &cancel)?;

    // One file job uses the engines at a time: the windows below take the
    // engine with try_lock, so a second job running alongside (the CLI next to
    // the Files panel, or several CLI calls) would fail with "busy". Held for
    // the whole job; waiting jobs can still be cancelled.
    let _turn = wait_for_file_turn(app, path, &cancel)?;

    // Validate and reload under the same model lock, on the blocking worker.
    // An unloaded selected model is normal after auto-unload; a different
    // resident model still means the queued selection is stale.
    {
        let _priority = wait_for_background(app, path, &cancel)?;
        match active_engine {
            ASREngine::Whisper => {
                let mut model = whisper.lock().map_err(|e| e.to_string())?;
                if file_model_needs_load(expected_model_id, model.get_current_model().map(String::as_str))? {
                    emit_progress(app, path, 0, "loading model", None);
                    model.initialize(expected_model_id, force_cpu)?;
                }
                report_model(
                    path,
                    model.get_current_model().cloned(),
                    model.get_backend().to_string(),
                );
            }
            ASREngine::Granite | ASREngine::Qwen3 | ASREngine::Parakeet => {
                let manager = engines.gguf(active_engine)?;
                let mut model = manager.lock().map_err(|e| e.to_string())?;
                if file_model_needs_load(expected_model_id, model.get_status().model_id.as_deref())? {
                    emit_progress(app, path, 0, "loading model", None);
                    model.initialize(expected_model_id, force_cpu)?;
                }
                let status = model.get_status();
                report_model(path, status.model_id, status.backend);
            }
        }
    }
    ensure_not_cancelled(app, path, &cancel)?;

    emit_progress(app, path, 5, "decoding", None);

    // Decode and transcribe bounded source windows. Keeping a whole imported
    // file (and then a second resampled/speech copy) can exhaust memory.
    let mut parts = Vec::<String>::new();
    let mut conversion_reported = false;
    let (decoded_frames, sample_rate) = stream_file_windows(
        Path::new(path),
        16_000 * 120,
        || {
            ensure_not_cancelled(app, path, &cancel)?;
            if !conversion_reported {
                emit_progress(app, path, 5, "resampling", None);
                conversion_reported = true;
            }
            Ok(())
        },
        |window, decoded_so_far, expected_frames| {
            ensure_not_cancelled(app, path, &cancel)?;
            let text = transcribe_file_window(app, path, active_engine, &engines, &cancel, window)?;
            if !text.trim().is_empty() {
                parts.push(text);
            }
            if let Some(total) = expected_frames.filter(|total| *total > 0) {
                let percent = (53.0 + decoded_so_far as f64 / total as f64 * 42.0).min(95.0) as u8;
                emit_progress(app, path, percent, "transcribing", None);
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
    emit_progress(app, path, 95, "finalizing", None);

    let (custom_vocab, _) = crate::context::load_custom_vocabulary_from_settings();
    let cleaned = clean_transcript(&text);
    let final_text = crate::context::apply_custom_vocabulary_casing(&cleaned, &custom_vocab);
    let processing_time_ms = transcribe_start.elapsed().as_millis() as i64;

    emit_progress(app, path, 100, "done", None);

    Ok(FileTranscriptionResult {
        transcript: final_text,
        audio_duration_ms,
        processing_time_ms,
    })
}

/// Where to end a window: the quietest 20 ms frame in its last eighth, so the
/// cut falls in a pause rather than through a word.
fn quiet_cut(window: &[f32]) -> usize {
    const FRAME: usize = 320; // 20 ms at 16 kHz
    let search = window.len() / 8;
    if search < FRAME {
        return window.len();
    }
    let mut best = (f32::INFINITY, window.len());
    let mut at = window.len() - search;
    while at + FRAME <= window.len() {
        let energy: f32 = window[at..at + FRAME].iter().map(|s| s * s).sum();
        if energy < best.0 {
            best = (energy, at + FRAME / 2);
        }
        at += FRAME;
    }
    best.1
}

/// Keep only one resampled ASR window while decoding, including a final short
/// window. Windows end at a quiet point (see `quiet_cut`), so they are up to
/// `window_samples` long. The callback receives source-frame progress for the UI.
fn stream_file_windows<F, C>(
    path: &Path,
    window_samples: usize,
    mut check_cancelled: C,
    mut on_window: F,
) -> Result<(u64, u32), String>
where
    F: FnMut(Vec<f32>, u64, Option<u64>) -> Result<(), String>,
    C: FnMut() -> Result<(), String>,
{
    if window_samples == 0 {
        return Err("Audio window must not be empty".into());
    }
    let mut pending = Vec::<f32>::new();
    let mut resampler: Option<audio_preprocess::StreamingResampler> = None;
    let (frames, rate) = crate::audio_decode::decode_audio_mono_stream(
        path,
        |samples, source_rate, decoded_so_far, expected_frames| {
            check_cancelled()?;
            if resampler.is_none() {
                resampler = Some(audio_preprocess::StreamingResampler::new(source_rate)?);
            }
            pending.extend_from_slice(&resampler.as_mut().unwrap().push(samples)?);
            while pending.len() >= window_samples {
                check_cancelled()?;
                let cut = quiet_cut(&pending[..window_samples]);
                on_window(pending.drain(..cut).collect(), decoded_so_far, expected_frames)?;
            }
            Ok(())
        },
    )?;
    if let Some(mut resampler) = resampler {
        pending.extend_from_slice(&resampler.finish()?);
    }
    if !pending.is_empty() {
        check_cancelled()?;
        on_window(pending, frames, Some(frames))?;
    }
    Ok((frames, rate))
}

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

fn prepare_file_window_edges(mono: &mut Vec<f32>) {
    // DC bias raises the adaptive RMS floor; correct it before either gate.
    audio_preprocess::remove_dc(mono);
    audio_preprocess::trim_file_buffer_edges_16k(mono);
}

fn transcribe_file_window(
    app: &AppHandle,
    path: &str,
    active_engine: ASREngine,
    engines: &FileEngines,
    cancel: &Arc<AtomicBool>,
    mut mono: Vec<f32>,
) -> Result<String, String> {
    let whisper = &engines.whisper;
    emit_progress(app, path, 20, "detecting speech", None);
    prepare_file_window_edges(&mut mono);

    ensure_not_cancelled(app, path, cancel)?;

    emit_progress(app, path, 30, "detecting speech", None);

    // ── Energy VAD: only feed detected speech to ASR (file drop) ───────────────
    // Adaptive RMS thresholding finds speech regions; silent gaps are dropped.
    let mono_samples = mono.len();
    let mut speech_audio = crate::vad::assemble_speech_audio(&mono, Some(cancel)).map_err(|e| {
        if e == "Transcription cancelled" {
            emit_progress(app, path, 0, "cancelled", Some("Cancelled by user".to_string()));
        }
        e
    })?;
    drop(mono);

    // Universal chain on speech-only buffer (HPF / RNNoise if noisy / level assist / clamp).
    audio_preprocess::preprocess_assembled_speech_16k(&mut speech_audio);

    if speech_audio.is_empty() {
        log::info!(
            "[FILE_TRANSCRIBE] No speech detected after VAD — skipping ASR ({}s audio)",
            mono_samples as f32 / 16000.0
        );
        return Ok(String::new());
    }

    log::info!(
        "[FILE_TRANSCRIBE] Assembled {:.1}s of speech from {:.1}s of audio ({} silence dropped)",
        speech_audio.len() as f32 / 16000.0,
        mono_samples as f32 / 16000.0,
        if mono_samples > speech_audio.len() {
            format!("{:.1}s", (mono_samples - speech_audio.len()) as f32 / 16000.0)
        } else {
            "none".to_string()
        }
    );

    emit_progress(app, path, 50, "transcribing", None);

    let (custom_vocab, context_bias_enabled) = crate::context::load_custom_vocabulary_from_settings();
    emit_progress(app, path, 51, "transcribing", None);
    // File jobs run on a worker thread. On macOS, active-window context uses
    // the Accessibility API and must not be queried from this thread. Custom
    // vocabulary remains safe and still provides the intended decoder bias.
    let dynamic_prompt = crate::context::build_dynamic_prompt(&custom_vocab, None);
    if context_bias_enabled {
        log::info!("[FILE_TRANSCRIBE] Active-window context bias skipped for worker-thread file transcription");
    }
    emit_progress(app, path, 52, "transcribing", None);

    let text = match active_engine {
        // Whisper: chunked so the user can cancel between segments (long files).
        ASREngine::Whisper => {
            const WHISPER_CHUNK_SAMPLES: usize = 16000 * 180; // 3 minutes
            let total_w = (speech_audio.len() + WHISPER_CHUNK_SAMPLES - 1).max(1) / WHISPER_CHUNK_SAMPLES;
            let mut parts: Vec<String> = Vec::new();

            for (i, raw_chunk) in speech_audio.chunks(WHISPER_CHUNK_SAMPLES).enumerate() {
                ensure_not_cancelled(app, path, cancel)?;

                let percent = 50 + ((i as f32 / total_w as f32) * 45.0) as u8;
                emit_progress(app, path, percent, "transcribing", None);

                crate::memory::maybe_log_process_memory_with_sizes(
                    "file transcription whisper chunk",
                    &[
                        ("chunk_index", i + 1),
                        ("total_chunks", total_w),
                        ("chunk_samples", raw_chunk.len()),
                        ("chunk_audio_bytes", std::mem::size_of_val(raw_chunk)),
                    ],
                );
                let _priority = wait_for_background(app, path, cancel)?;
                let mut w = whisper
                    .try_lock()
                    .map_err(|_| "Whisper engine is busy loading or processing another request".to_string())?;
                emit_progress(app, path, 53, "transcribing", None);
                let started = std::time::Instant::now();
                let t = w.transcribe_audio_data(raw_chunk, dynamic_prompt.as_deref())?;
                let elapsed = started.elapsed();
                drop(w);
                ensure_not_cancelled(app, path, cancel)?;
                record_chunk_timing(app, path, raw_chunk.len(), elapsed);
                if !t.trim().is_empty() {
                    parts.push(t.trim().to_string());
                }
            }

            parts.join(" ")
        }

        // Chunk-based engines use bounded windows so cancellation stays responsive.
        ASREngine::Granite | ASREngine::Qwen3 | ASREngine::Parakeet => {
            // transcribe.cpp checks a cancel only between runs (Qwen3) or between
            // its internal windows (Granite and Parakeet, much faster), so these
            // windows bound how long a cancel can take.
            const GRANITE_CHUNK_SAMPLES: usize = 16000 * 60;
            const QWEN3_CHUNK_SAMPLES: usize = 16000 * 30;
            let chunk_samples = if matches!(active_engine, ASREngine::Qwen3) {
                QWEN3_CHUNK_SAMPLES
            } else {
                GRANITE_CHUNK_SAMPLES
            };
            let ranges = super::recording::overlapping_audio_ranges(speech_audio.len(), chunk_samples);
            let total_chunks = ranges.len().max(1);
            let mut merged = String::new();

            for (i, (start, end)) in ranges.into_iter().enumerate() {
                let raw_chunk = &speech_audio[start..end];
                ensure_not_cancelled(app, path, cancel)?;

                let percent = 50 + ((i as f32 / total_chunks as f32) * 45.0) as u8;
                emit_progress(app, path, percent, "transcribing", None);

                crate::memory::maybe_log_process_memory_with_sizes(
                    "file transcription chunk",
                    &[
                        ("chunk_index", i + 1),
                        ("total_chunks", total_chunks),
                        ("chunk_samples", raw_chunk.len()),
                        ("chunk_audio_bytes", std::mem::size_of_val(raw_chunk)),
                    ],
                );

                let _priority = wait_for_background(app, path, cancel)?;
                emit_progress(app, path, percent, "transcribing", None);
                let started = std::time::Instant::now();
                let t = {
                    let mut model = engines.gguf(active_engine)?.try_lock().map_err(|_| {
                        format!(
                            "{} engine is busy loading or processing another request",
                            active_engine.label()
                        )
                    })?;
                    model.transcribe_chunk_cancellable(raw_chunk, 16000, cancel)
                };
                let elapsed = started.elapsed();
                // A cancel that aborted the run mid-chunk reports "cancelled" like
                // one caught between chunks.
                let t = match t {
                    Err(e) if cancel.load(Ordering::Relaxed) => {
                        ensure_not_cancelled(app, path, cancel)?;
                        return Err(e);
                    }
                    other => other?,
                };
                // A cancel that arrived during the run still wins: discard the chunk
                // rather than finishing the file.
                ensure_not_cancelled(app, path, cancel)?;

                record_chunk_timing(app, path, raw_chunk.len(), elapsed);

                super::recording::append_transcript_with_word_overlap(&mut merged, &t);
            }

            merged
        }
    };

    Ok(text)
}

#[cfg(test)]
mod tests;
