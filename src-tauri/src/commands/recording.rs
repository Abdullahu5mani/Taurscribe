use crate::lock::Recover as _;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::bounded;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    Arc, Mutex,
};
use tauri::{AppHandle, Emitter, State};

use crate::audio::{CaptureLoss, CaptureMode, RecordingHandle, SendStream, TailFlush};
use crate::audio_preprocess;
use crate::denoise::Denoiser;
use crate::state::AudioState;
use crate::types::{ASREngine, CommandResult};
use crate::utils::{clean_transcript, get_recordings_dir, strip_whitelisted_sound_captions};

/// Granite's final pass transcribes the saved recording in one go up to this
/// length, and in overlapping windows beyond it.
const FINAL_PASS_FULL_MAX_SAMPLES: usize = 16_000 * 240; // 4 minutes
const FINAL_PASS_CHUNK_SAMPLES: usize = 16_000 * 180; // 3 minutes
const FINAL_PASS_OVERLAP_SAMPLES: usize = 16_000 * 2;

/// Live chunk length for each engine: Qwen3 needs longer context per decode.
/// Granite and Parakeet cut at pauses instead (`live_chunks`); for them this
/// is the longest piece, which bounds the buffer.
fn live_chunk_samples(engine: ASREngine, sample_rate: u32) -> usize {
    match engine {
        ASREngine::Qwen3 => (sample_rate * 15) as usize,
        ASREngine::Whisper => (sample_rate * 6) as usize,
        ASREngine::Granite | ASREngine::Parakeet => crate::live_chunks::MAX_PIECE_SECS * sample_rate as usize,
    }
}

/// Whether live text cuts at pauses (`live_chunks`) rather than every
/// `live_chunk_samples`.
fn cuts_at_pauses(engine: ASREngine) -> bool {
    matches!(engine, ASREngine::Granite | ASREngine::Parakeet)
}

/// Name shown in logs and on live transcription chunks.
fn engine_label(engine: ASREngine) -> &'static str {
    engine.label()
}

fn pop_audio_chunk(buffer: &mut VecDeque<f32>, chunk_size: usize, scratch: &mut Vec<f32>) {
    scratch.clear();
    if scratch.capacity() < chunk_size {
        scratch.reserve(chunk_size - scratch.capacity());
    }
    scratch.extend(buffer.drain(..chunk_size));
}

fn discard_audio_front(buffer: &mut VecDeque<f32>, samples: usize) {
    let drop_samples = samples.min(buffer.len());
    buffer.drain(..drop_samples).for_each(drop);
}

fn dictation_recording_has_speech(path: &str) -> Result<bool, String> {
    let (audio, rate) = crate::audio_decode::decode_audio_mono_f32(Path::new(path))?;
    crate::dictation_speech::has_speech(&audio, rate)
}

fn load_recording_for_final_pass(path: &str) -> Result<Vec<f32>, String> {
    let mut mono = crate::audio_decode::decode_audio_mono_16k(Path::new(path))?;

    // Give the model a clean trailing boundary without asking VAD to remove
    // anything.
    mono.extend(std::iter::repeat_n(0.0_f32, 16000 * 400 / 1000));
    audio_preprocess::preprocess_assembled_speech_16k(&mut mono);

    if mono.is_empty() {
        Err("Saved recording contained no audio samples".to_string())
    } else {
        Ok(mono)
    }
}

/// Only the punctuation Whisper glues to a chunk edge; not '+' or '#', so
/// "C++" and "C#" are not the same word.
fn is_edge_punctuation(c: char) -> bool {
    matches!(c, ',' | '.' | '!' | '?' | ';' | ':' | '"' | '\'' | '(' | ')')
}

fn normalize_merge_word(word: &str) -> String {
    word.trim_matches(is_edge_punctuation)
        .chars()
        .flat_map(|c| c.to_lowercase())
        .collect()
}

pub(super) fn append_transcript_with_word_overlap(base: &mut String, next: &str) {
    let next = next.trim();
    if next.is_empty() {
        return;
    }
    if base.trim().is_empty() {
        base.push_str(next);
        return;
    }

    let base_words: Vec<&str> = base.split_whitespace().collect();
    let next_words: Vec<&str> = next.split_whitespace().collect();
    let (base_cut, next_skip, overlap) = seam_overlap(&base_words, &next_words);

    if overlap > 0 {
        // Prefer the later window's punctuation at the seam: it heard the
        // continuation, whereas the first window may have invented a full stop.
        // Keep the earlier window's word itself: when it is the later window's
        // first word, that window capitalized it as a sentence start.
        let base_end = base_words.len() - base_cut;
        let ours = base_words[base_end - 1].trim_end_matches(is_edge_punctuation);
        let theirs = next_words[next_skip + overlap - 1];
        let seam_word = format!(
            "{ours}{}",
            &theirs[theirs.trim_end_matches(is_edge_punctuation).len()..]
        );
        *base = base_words[..base_end - 1]
            .iter()
            .copied()
            .chain(std::iter::once(seam_word.as_str()))
            .collect::<Vec<_>>()
            .join(" ");
    }
    let remainder = next_words[next_skip + overlap..].join(" ");
    if !remainder.is_empty() {
        if !base.is_empty() && !base.ends_with(char::is_whitespace) {
            base.push(' ');
        }
        base.push_str(&remainder);
    }
}

/// Where two windows' transcripts overlap: (words to drop from the end of
/// `base`, words to skip at the start of `next`, overlapping words). Windows
/// overlap by a couple of seconds, and the word a window starts or ends inside
/// comes out as a fragment ("orrow" for "tomorrow"), so an exact tail/head match
/// fails and the overlap was written twice. A fragment at either edge may be
/// skipped; then at least two words must match, so a single repeated word
/// ("no" … "no") is not mistaken for overlap.
fn seam_overlap(base: &[&str], next: &[&str]) -> (usize, usize, usize) {
    let matches = |base_end: usize, next_start: usize, n: usize| {
        base[base_end - n..base_end]
            .iter()
            .zip(&next[next_start..next_start + n])
            .all(|(a, b)| normalize_merge_word(a) == normalize_merge_word(b))
    };
    let mut best = (0, 0, 0);
    for base_cut in 0..=1usize.min(base.len()) {
        for next_skip in 0..=2usize.min(next.len()) {
            let base_end = base.len() - base_cut;
            let max = base_end.min(next.len() - next_skip).min(12);
            let min = if base_cut + next_skip > 0 { 2 } else { 1 };
            if let Some(n) = (min..=max).rev().find(|&n| matches(base_end, next_skip, n)) {
                // Longest overlap wins; on a tie, the fewest skipped words.
                if n > best.2 {
                    best = (base_cut, next_skip, n);
                }
            }
        }
    }
    best
}

/// Transcribes a whole saved recording (Granite's final pass), in overlapping
/// windows when it is long, merging the words the windows share.
fn transcribe_final_pass(
    manager: &Arc<std::sync::Mutex<crate::gguf_asr::GgufAsrManager>>,
    audio: Vec<f32>,
    engine: ASREngine,
    cancel: Option<&Arc<std::sync::atomic::AtomicBool>>,
) -> Result<String, String> {
    transcribe_final_pass_chunks(&audio, engine, cancel.map(Arc::as_ref), |chunk| {
        // Locked per chunk: a meeting lets a dictation in between chunks.
        let _turn = meeting_turn(cancel)?;
        let mut manager = manager.lock().map_err(|_| "ASR lock poisoned".to_string())?;
        match cancel {
            Some(cancel) => manager.transcribe_chunk_cancellable(chunk, 16000, cancel),
            None => manager.transcribe_chunk(chunk, 16000, None),
        }
    })
}

/// A meeting's next chunk waits while a dictation records or finishes, so a
/// meeting transcribed in the background never keeps the speech model from
/// it. Only a meeting's pass has a cancel flag; a dictation's never waits.
fn meeting_turn(
    cancel: Option<&Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Option<crate::asr_priority::Background>, String> {
    match cancel {
        Some(cancel) => crate::asr_priority::shared()
            .meeting_chunk(|| crate::meeting_job::check(cancel))
            .map(Some),
        None => Ok(None),
    }
}

/// Whisper's final pass over a saved recording: the speech VAD finds, through
/// the higher-accuracy decoder.
fn whisper_final_pass(
    whisper_arc: &Arc<std::sync::Mutex<crate::whisper::WhisperManager>>,
    vad_arc: &Arc<std::sync::Mutex<crate::vad::VADManager>>,
    path: &str,
    prompt: Option<&str>,
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    decoding: crate::whisper::Decoding,
) -> Result<String, String> {
    let reading = meeting_turn(cancel.as_ref())?;
    let whisper = whisper_arc.lock_or_recover();
    let mut audio_data = whisper.load_audio(path)?;

    // Pad 400ms of silence so trailing words aren't clipped by VAD or Whisper
    audio_data.extend(std::iter::repeat_n(0.0_f32, 16000 * 400 / 1000));

    // Universal preprocess on the saved 16 kHz WAV (same chain as file speech assembly).
    audio_preprocess::preprocess_assembled_speech_16k(&mut audio_data);

    log::info!("[PROCESSING] Applying VAD filtering for Whisper...");
    let mut vad = vad_arc.lock_or_recover();
    // For short recordings (< 4s, likely a single word or phrase), use a
    // more permissive VAD threshold and wider padding so short utterances
    // aren't accidentally filtered out.
    let audio_duration_s = audio_data.len() as f32 / 16000.0;
    let (vad_padding, vad_threshold) = if audio_duration_s < 4.0 {
        log::info!(
            "[VAD] Short recording ({:.1}s) — using permissive threshold",
            audio_duration_s
        );
        (800_usize, 0.2_f32)
    } else {
        (500_usize, 0.35_f32)
    };
    let finding_speech = std::time::Instant::now();
    let timestamps =
        vad.get_speech_timestamps_hysteresis(&audio_data, vad_padding, vad_threshold, vad_threshold * 0.5)?;
    log::info!(
        "[TIMING] Whisper speech detection {}ms",
        finding_speech.elapsed().as_millis()
    );

    let clean = if timestamps.is_empty() {
        log::info!("[VAD] No speech segments found, passing full audio to Whisper as fallback");
        audio_data
    } else {
        let mut clean = Vec::new();
        for (start, end) in timestamps {
            let s = (start * 16000.0) as usize;
            let e = (end * 16000.0) as usize;
            clean.extend_from_slice(&audio_data[s.min(audio_data.len())..e.min(audio_data.len())]);
        }
        // Do not retain both the original meeting and its speech-only copy
        // while the decoder allocates its own working buffers.
        drop(audio_data);
        clean
    };

    // Release locks before transcription to avoid deadlock
    drop(whisper);
    drop(vad);
    drop(reading);

    transcribe_final_pass_chunks(&clean, ASREngine::Whisper, cancel.as_deref(), |chunk| {
        let _turn = meeting_turn(cancel.as_ref())?;
        let mut whisper = whisper_arc.lock_or_recover();
        whisper
            .transcribe_full(chunk, prompt, cancel.clone(), decoding)
            .map(|result| result.text)
    })
}

fn transcribe_final_pass_chunks(
    audio: &[f32],
    engine: ASREngine,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut transcribe: impl FnMut(&[f32]) -> Result<String, String>,
) -> Result<String, String> {
    let chunk_samples = if engine == ASREngine::Qwen3 {
        16_000 * 30
    } else {
        FINAL_PASS_CHUNK_SAMPLES
    };
    let full_max = if engine == ASREngine::Qwen3 {
        chunk_samples
    } else {
        FINAL_PASS_FULL_MAX_SAMPLES
    };
    if let Some(cancel) = cancel {
        crate::meeting_job::check(cancel)?;
    }
    if audio.len() <= full_max {
        let text = transcribe(audio)?;
        if let Some(cancel) = cancel {
            crate::meeting_job::check(cancel)?;
        }
        return Ok(text);
    }

    let mut merged = String::new();
    for (start, end) in overlapping_audio_ranges(audio.len(), chunk_samples) {
        if let Some(cancel) = cancel {
            crate::meeting_job::check(cancel)?;
        }
        let text = transcribe(&audio[start..end])?;
        append_transcript_with_word_overlap(&mut merged, &text);
    }
    if let Some(cancel) = cancel {
        crate::meeting_job::check(cancel)?;
    }
    Ok(merged)
}

pub(super) fn overlapping_audio_ranges(length: usize, chunk_samples: usize) -> Vec<(usize, usize)> {
    assert!(chunk_samples > FINAL_PASS_OVERLAP_SAMPLES);
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < length {
        let end = (start + chunk_samples).min(length);
        ranges.push((start, end));
        if end == length {
            break;
        }
        start = end - FINAL_PASS_OVERLAP_SAMPLES;
    }
    ranges
}

/// Tells the UI whether a recording is running. Recordings can be started or
/// stopped outside the UI (control server, tray), and the UI's own flag would
/// otherwise go stale and keep showing RECORDING.
fn emit_recording_state(app: &AppHandle, state: &AudioState) {
    let is_recording = state.recording_handle.lock().map(|h| h.is_some()).unwrap_or(false);
    let _ = app.emit(
        crate::events::RECORDING_STATE,
        serde_json::json!({
            "is_recording": is_recording,
            "is_dual_channel": is_recording && state.last_recording_is_dual_channel.load(Ordering::SeqCst),
            "is_in_person": is_recording && state.last_recording_is_in_person.load(Ordering::SeqCst),
        }),
    );
}

/// COMMAND: START RECORDING
/// This initializes the microphone, files, and processing threads.
///
/// macOS fix: Made async with spawn_blocking because Tauri 2 dispatches
/// synchronous `#[tauri::command]` handlers on the main (AppKit) thread.
/// cpal device enumeration and stream creation block that thread, freezing
/// the entire window. Async commands run on the tokio runtime instead.
// Each argument is a field of the IPC call from the frontend.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn start_recording(
    app_handle: AppHandle,
    state: State<'_, AudioState>,
    denoise: Option<bool>,
    audio_source: Option<String>,
    model_id: Option<String>,
    use_gpu: Option<bool>,
    engine: Option<String>,
    background_load: Option<bool>,
    profile_vocabulary: Option<Vec<String>>,
    speakers: Option<usize>,
) -> Result<CommandResult<String>, String> {
    super::meeting_import::validate_speaker_hint(speakers)?;
    // Drafting a meeting's action items holds the recorder and the models for
    // minutes after a meeting; pressing the hotkey then failed to start.
    let _ = tauri::async_runtime::spawn_blocking(|| {
        super::meeting_actions::yield_to_recording(std::time::Duration::from_secs(10))
    })
    .await;
    let _recording_transition = Arc::new(state.begin_recording_session_transition()?);
    let _model_operation = Arc::new(state.begin_model_operation()?);
    // Guard: reject if already recording (e.g. spam hotkey)
    if state.recording_handle.lock_or_recover().is_some() {
        return Ok(CommandResult::err("already_recording", "Already recording"));
    }
    let mut file_priority = crate::asr_priority::shared().foreground();

    // Only a call or in-person session is a meeting recording (the UI starts
    // meetings that way); a dictation during a call stays a dictation.
    let mode = capture_mode(&state, audio_source.as_deref());
    if mode != CaptureMode::Dictation {
        file_priority.mark_meeting();
    }
    if mode != CaptureMode::Dictation {
        let missing = crate::commands::model_registry::missing_meeting_speaker_models();
        if !missing.is_empty() {
            return Ok(CommandResult::err(
                "meeting_models_missing",
                crate::commands::model_registry::meeting_models_missing_message(&missing),
            ));
        }
    }
    let vocabulary = profile_vocabulary.unwrap_or_default();
    if vocabulary.len() > 200 || vocabulary.iter().any(|word| word.len() > 480) {
        return Ok(CommandResult::err("invalid_profile", "Profile vocabulary is too large"));
    }
    *state.session_vocabulary.lock_or_recover() = if mode == CaptureMode::Dictation {
        vocabulary
    } else {
        Vec::new()
    };

    // Only a call belongs to a detected meeting app.
    let meeting_at_start = if mode == CaptureMode::Call {
        state.meeting_detector.get_status().active_meetings.into_iter().next()
    } else {
        None
    };
    if let Some(key) = crate::meeting_continuation::call_key(meeting_at_start.as_ref()) {
        crate::meeting_continuation::claim_for_recording(&key);
    }
    // Auto-record on Discord or Slack keeps the call only if someone else talks (meeting_wait.rs).
    crate::meeting_wait::begin(
        meeting_at_start.as_ref().map(|m| m.platform.as_str()),
        mode == CaptureMode::Call,
    );
    crate::meeting_wait::emit(&app_handle);
    *state.recording_meeting.lock_or_recover() = meeting_at_start;

    // Clone the whole state — every field is Arc<…> so this is just ref-count bumps.
    let state = (*state).clone();
    let app_for_event = app_handle.clone();
    let state_for_event = state.clone();
    let worker_operation = _model_operation.clone();
    let worker_transition = _recording_transition.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _operation = worker_operation.clone();
        let _transition = worker_transition;
        let worker_state = state.clone();
        let result = (|| {
            let target_engine = engine
                .as_deref()
                .and_then(parse_engine)
                .unwrap_or(*state.active_engine.lock_or_recover());
            if let Some(id) = model_id.as_deref() {
                if state.final_pass_active() && model_is_unloaded(&state, target_engine, id)? {
                    return Err(
                        "Use an already loaded speech model while the previous meeting is being transcribed".into(),
                    );
                }
                let cpu = !use_gpu.unwrap_or(true);
                if background_load.unwrap_or(false) && model_is_unloaded(&state, target_engine, id)? {
                    // Start listening now and load the model beside the recording:
                    // the live transcriber waits on the model's lock, the audio is
                    // already being written, and the final pass uses the whole file.
                    *state.active_engine.lock_or_recover() = target_engine;
                    spawn_background_model_load(
                        &app_handle,
                        &state,
                        target_engine,
                        id.to_string(),
                        cpu,
                        worker_operation.clone(),
                    )?;
                } else if model_is_unloaded(&state, target_engine, id)? {
                    // Capture otherwise starts at once: the live transcriber
                    // waits on the model's lock for a running file or meeting
                    // chunk. A load here would hold the start for it.
                    file_priority.wait_for_file_chunk();
                    match target_engine {
                        ASREngine::Whisper => {
                            let mut model = state.whisper.lock_or_recover();
                            if recording_model_needs_load(id, model.get_current_model().map(String::as_str)) {
                                model.initialize(Some(id), cpu)?;
                            }
                        }
                        engine => {
                            let manager = state.gguf_manager(engine).unwrap();
                            let mut model = manager.lock_or_recover();
                            let status = model.get_status();
                            if recording_model_needs_load(
                                id,
                                status.loaded.then_some(status.model_id.as_deref()).flatten(),
                            ) {
                                model.initialize(Some(id), cpu)?;
                            }
                        }
                    }
                    if engine.is_some() {
                        *state.active_engine.lock_or_recover() = target_engine;
                    }
                }
            }
            if engine.is_some() {
                *state.active_engine.lock_or_recover() = target_engine;
            }
            start_recording_blocking(app_handle.clone(), state.clone(), denoise, audio_source, speakers)
        })();
        if result.is_ok() {
            *worker_state.recording_file_priority.lock_or_recover() = Some(file_priority);
        } else {
            crate::meeting_continuation::release_recording_claim();
            *worker_state.recording_meeting.lock_or_recover() = None;
        }
        emit_recording_state(&app_handle, &worker_state);
        result
    })
    .await;
    if !matches!(&result, Ok(Ok(_))) {
        crate::meeting_continuation::release_recording_claim();
        *state_for_event.recording_meeting.lock_or_recover() = None;
    }
    result
        .map(|result| match result {
            Ok(message) => {
                emit_recording_state(&app_for_event, &state_for_event);
                if crate::audio_dual_channel::capture_diagnostics().is_some_and(|d| d.active && d.fell_back_to_system) {
                    let _ = app_for_event.emit(crate::events::MEETING_AUDIO_STATUS, serde_json::json!({
                        "status": "fallback", "message": "Using all system audio because meeting-only capture failed. Other apps' sounds may also be recorded."
                    }));
                }
                CommandResult::ok(message)
            }
            Err(message) => {
                let lower = message.to_lowercase();
                let code = if lower.contains("microphone permission denied") {
                    "mic_permission_denied"
                } else if lower.contains("system audio permission") || lower.contains("system audio recording permission") {
                    "system_audio_permission_denied"
                } else if lower.contains("audio capture is unsupported") {
                    "meeting_capture_unsupported"
                } else if lower.contains("no input device found")
                    || lower.contains("no microphone found")
                {
                    "no_input_device"
                } else if lower.contains("already recording") {
                    "already_recording"
                } else {
                    "recording_start_failed"
                };
                CommandResult::err(code, message)
            }
        })
        .map_err(|e| format!("start_recording task failed: {}", e))
}

fn parse_engine(name: &str) -> Option<ASREngine> {
    match name.to_ascii_lowercase().as_str() {
        "whisper" => Some(ASREngine::Whisper),
        "granite" => Some(ASREngine::Granite),
        "qwen3" => Some(ASREngine::Qwen3),
        "parakeet" => Some(ASREngine::Parakeet),
        _ => None,
    }
}

/// True when `model_id` is not the model loaded for `engine`. Reads the status
/// snapshots, so it never waits on a load that is already running.
fn model_is_unloaded(state: &AudioState, engine: ASREngine, model_id: &str) -> Result<bool, String> {
    let loaded = match engine {
        ASREngine::Whisper => state.whisper_snapshot().model,
        other => state
            .gguf_snapshot(other)
            .and_then(|s| if s.loaded { s.model_id } else { None }),
    };
    Ok(recording_model_needs_load(model_id, loaded.as_deref()))
}

/// Whether starting a recording with `requested` must load it. Unlike a queued
/// file job (which must not silently run on a different model), a dictation
/// asks for the model the UI has selected: if another model of the same engine
/// is loaded (a CLI import swapped it, say), load the selected one.
fn recording_model_needs_load(requested: &str, loaded: Option<&str>) -> bool {
    loaded != Some(requested)
}

/// Loads `model_id` for `engine` on its own thread while a recording is already
/// capturing. Returns once the thread owns the engine's lock, so the live
/// transcriber (started right after) queues behind the load instead of finding
/// an empty model. The UI hears `recording-model-loading` when it is done or
/// has failed.
fn spawn_background_model_load(
    app: &AppHandle,
    state: &AudioState,
    engine: ASREngine,
    model_id: String,
    force_cpu: bool,
    hold: Arc<crate::state::ModelOperationGuard>,
) -> Result<(), String> {
    if state
        .engine_loading
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Err("A model is already loading — please wait".into());
    }
    let (locked_tx, locked_rx) = std::sync::mpsc::channel::<()>();
    let (app, state) = (app.clone(), state.clone());
    let _ = app.emit(
        crate::events::RECORDING_MODEL_LOADING,
        serde_json::json!({ "loading": true, "model_id": model_id }),
    );
    std::thread::Builder::new()
        .name("model-load-during-recording".into())
        .spawn(move || {
            let _hold = hold; // no exclusive model operation may start meanwhile
            let result: Result<String, String> = (|| {
                log::info!("[INFO] Loading {engine:?} model '{model_id}' while recording");
                match engine {
                    ASREngine::Whisper => {
                        let mut whisper = state.whisper.lock().map_err(|e| e.to_string())?;
                        let _ = locked_tx.send(());
                        for other in [ASREngine::Granite, ASREngine::Qwen3, ASREngine::Parakeet] {
                            if let Some(m) = state.gguf_manager(other) {
                                m.lock().map_err(|e| e.to_string())?.unload();
                            }
                        }
                        whisper.initialize(Some(&model_id), force_cpu)
                    }
                    gguf => {
                        let target = state.gguf_manager(gguf).ok_or("unknown engine")?;
                        let mut target = target.lock().map_err(|e| e.to_string())?;
                        let _ = locked_tx.send(());
                        state.whisper.lock().map_err(|e| e.to_string())?.unload();
                        for other in [ASREngine::Granite, ASREngine::Qwen3, ASREngine::Parakeet]
                            .into_iter()
                            .filter(|e| *e != gguf)
                        {
                            if let Some(m) = state.gguf_manager(other) {
                                m.lock().map_err(|e| e.to_string())?.unload();
                            }
                        }
                        target.initialize(Some(&model_id), force_cpu)
                    }
                }
            })();
            let _ = locked_tx.send(()); // never leave the starter waiting
            state.engine_loading.store(false, Ordering::Relaxed);
            match result {
                Ok(_) => {
                    state.model_loaded.store(true, Ordering::Relaxed);
                    state.touch_activity();
                    crate::tray::update_tray_model_item(&app, true);
                    let _ = app.emit(
                        crate::events::RECORDING_MODEL_LOADING,
                        serde_json::json!({ "loading": false, "model_id": model_id }),
                    );
                }
                Err(error) => {
                    log::error!("[ERROR] Model load during recording failed: {error}");
                    crate::tray::reconcile_model_loaded_tray(&app, &state);
                    let _ = app.emit(
                        crate::events::RECORDING_MODEL_LOADING,
                        serde_json::json!({ "loading": false, "model_id": model_id, "error": error }),
                    );
                }
            }
        })
        .map_err(|e| format!("could not start the model loader: {e}"))?;
    locked_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .map_err(|_| "The model loader did not start".to_string())
}

/// A microphone stream to open: the device and the configuration (with its
/// native sample format) picked by `select_input_device`.
pub(crate) struct MicConfig {
    pub(crate) device: cpal::Device,
    pub(crate) config: cpal::StreamConfig,
    pub(crate) sample_format: cpal::SampleFormat,
}

/// Picks the microphone: the one chosen in Settings, else (Linux with
/// PipeWire/Pulse) the virtual PCM, else the system default; then its default
/// configuration, or the first supported one in a sample format we convert.
pub(crate) fn select_input_device(app_handle: &AppHandle, state: &AudioState) -> Result<MicConfig, String> {
    let host = cpal::default_host();
    let preferred = state.selected_input_device.lock_or_recover().clone();

    let mut device_opt = None;
    let mut fallback_triggered = false;

    if let Some(ref name) = preferred {
        device_opt = host
            .input_devices()
            .ok()
            .and_then(|mut iter| iter.find(|d| d.name().ok().as_deref() == Some(name.as_str())));

        if device_opt.is_none() {
            log::info!(
                "[WARNING] Preferred input device '{}' not found, falling back to default",
                name
            );
            fallback_triggered = true;
        }
    }

    #[cfg(target_os = "linux")]
    {
        // On Linux, detect if PipeWire / PulseAudio is active
        let is_pipewire = std::env::var("PIPEWIRE_REMOTE").is_ok()
            || std::env::var("XDG_RUNTIME_DIR")
                .map(|p| {
                    std::path::Path::new(&p).join("pipewire-0").exists()
                        || std::path::Path::new(&p).join("pulse/native").exists()
                })
                .unwrap_or(false);

        // If no preferred device, or if preferred device is a raw hardware "hw:X,Y" PCM while PipeWire is active,
        // prioritize the virtual ALSA/PipeWire PCM ("default" or "pipewire") to eliminate EBUSY device lock contention.
        let prefer_virtual = device_opt.is_none()
            || (is_pipewire
                && preferred
                    .as_deref()
                    .map(|s| s.starts_with("hw:") || s.contains("hw:"))
                    .unwrap_or(false));

        if prefer_virtual {
            if let Ok(devices) = host.input_devices() {
                let dev_list: Vec<_> = devices.collect();
                if let Some(d) = dev_list.into_iter().find(|d| {
                    if let Ok(name) = d.name() {
                        name == "default" || name.to_lowercase().contains("pipewire") || name == "pulse"
                    } else {
                        false
                    }
                }) {
                    log::info!("[INFO] Linux PipeWire audio: Selected virtual PCM '{}' to eliminate EBUSY device lock contention", d.name().unwrap_or_default());
                    device_opt = Some(d);
                }
            }
        }
    }

    if device_opt.is_none() {
        device_opt = host.default_input_device();
    }

    let device = device_opt.ok_or("No input device found. Check that a microphone is connected.")?;
    let device_name = device.name().unwrap_or_else(|_| "Unknown Device".to_string());

    log::info!("[INFO] Using input device: {}", device_name);

    if fallback_triggered {
        let _ = app_handle.emit(crate::events::AUDIO_FALLBACK, device_name);
    }

    let supported = device
        .default_input_config()
        .or_else(|e| {
            log::info!(
                "[WARNING] default_input_config failed: {}, falling back to iterating supported configs",
                e
            );
            device
                .supported_input_configs()
                .map_err(|_err| cpal::DefaultStreamConfigError::DeviceNotAvailable)?
                .find(|c| crate::audio::is_supported_input_format(c.sample_format()))
                .map(|c| c.with_max_sample_rate())
                .ok_or(cpal::DefaultStreamConfigError::StreamTypeNotSupported)
        })
        .map_err(|e| {
            // macOS: permission denial often surfaces as a vague
            // CoreAudio error during config or stream creation.
            let msg = e.to_string();
            if msg.contains("permission") || msg.contains("denied") || msg.contains("not supported") {
                "Microphone permission denied. Grant access in System Settings → Privacy & Security → Microphone."
                    .to_string()
            } else {
                format!("Failed to get audio config: {}", msg)
            }
        })?;
    // Keep the device's sample format: the stream is opened in it (see
    // build_input_stream_f32), since many mics only deliver integers.
    let sample_format = supported.sample_format();
    let cfg: cpal::StreamConfig = supported.into();

    Ok(MicConfig {
        device,
        config: cfg,
        sample_format,
    })
}

/// VAD-gated transcription — shared logic for Whisper, Granite and Qwen3.
/// Both managers expose the same `transcribe_chunk(&[f32], u32) -> Result<String, _>` API,
/// so the entire accumulate → normalize → VAD-check → transcribe → emit pipeline
/// lives here once instead of being copy-pasted per engine.
///
/// Returns the transcript text if speech was detected and transcription succeeded,
/// or `None` when the chunk was silence or the transcription was empty.
#[allow(clippy::too_many_arguments)]
fn vad_gated_transcribe(
    chunk: &mut Vec<f32>,
    sample_rate: u32,
    vad: &std::sync::Arc<std::sync::Mutex<crate::vad::VADManager>>,
    transcribe: &mut impl FnMut(&[f32], u32) -> Result<String, String>,
    method: &str,
    emoji: &str,
    app: &AppHandle,
    session_transcript: &std::sync::Arc<std::sync::Mutex<String>>,
    user_denoise: bool,
    denoiser_arc: &Arc<Mutex<Option<Denoiser>>>,
) -> bool {
    // Check original capture before level assistance can amplify room noise.
    match crate::dictation_speech::has_speech(chunk, sample_rate) {
        Ok(true) => {}
        Ok(false) => return false,
        Err(error) => {
            log::warn!("[VAD] Preview speech check failed: {error}");
            return false;
        }
    }
    let mut denoise_guard = denoiser_arc.lock_or_recover();
    let pcm16 = audio_preprocess::preprocess_live_transcribe_chunk(
        chunk.as_slice(),
        sample_rate,
        user_denoise,
        denoise_guard.as_mut(),
    );
    drop(denoise_guard);

    if pcm16.is_empty() {
        return false;
    }

    // Retain the existing energy gate after the neural speech admission check.
    // This manager measures energy, not semantic speech probability.
    let is_speech = vad.lock_or_recover().max_speech_prob(&pcm16, usize::MAX);

    if is_speech > 0.25 {
        log::info!(
            "[PROCESSING] {} Speech ({:.0}%) - {} transcribing {:.2}s chunk...",
            emoji,
            is_speech * 100.0,
            method,
            pcm16.len() as f32 / 16000.0,
        );
        let start = std::time::Instant::now();
        match transcribe(&pcm16, 16000) {
            Ok(text) if !text.trim().is_empty() => {
                let text = if matches!(method, "Whisper") {
                    strip_whitelisted_sound_captions(&text)
                } else {
                    text
                };
                if text.trim().is_empty() {
                    return false;
                }
                let elapsed = start.elapsed().as_millis() as u32;
                log::info!(
                    "[TRANSCRIPT] {} \"{}\" (took {}ms)",
                    emoji,
                    crate::log_file::spoken(text.trim()),
                    elapsed
                );
                let _ = app.emit(
                    crate::events::TRANSCRIPTION_CHUNK,
                    crate::types::TranscriptionChunk {
                        text: text.clone(),
                        processing_time_ms: elapsed,
                        method: method.to_string(),
                    },
                );
                {
                    let mut st = session_transcript.lock_or_recover();
                    if !st.is_empty() {
                        st.push(' ');
                    }
                    st.push_str(text.trim());
                }
                true
            }
            Ok(_) => false,
            Err(e) => {
                log::error!("[ERROR] {} transcription error: {}", method, e);
                false
            }
        }
    } else {
        log::info!(
            "[VAD] 🔇 Silence ({:.0}%) - Skipping {} chunk",
            (1.0 - is_speech) * 100.0,
            method,
        );
        false
    }
}

/// Recordings are 16-bit: half the size of 32-bit float, so a meeting file
/// holds twice as long and every later read is half the work. Microphones
/// rarely reach 16 bits of real dynamic range, and the speech models work at
/// that precision anyway. Imports and other files keep their own format.
pub(crate) fn recording_spec(channels: u16, sample_rate: u32) -> hound::WavSpec {
    hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    }
}

/// A captured sample as 16-bit PCM; anything past full scale is clipped.
fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16
}

/// Writes captured samples until Stop (then drains what was already queued),
/// stopping at `capacity` samples so the WAV header never wraps. Returns true
/// when the file filled up. `checkpoint` keeps the header current as it goes.
fn write_until_stopped<W: std::io::Write + std::io::Seek>(
    writer: &mut hound::WavWriter<W>,
    file_rx: &crossbeam_channel::Receiver<Vec<f32>>,
    stop: &AtomicBool,
    capacity: u64,
    written: &mut u64,
    write_err: impl Fn(hound::Error) -> String,
    checkpoint: &mut impl FnMut(&mut hound::WavWriter<W>, u64) -> Result<(), String>,
) -> Result<bool, String> {
    // One block per captured buffer, as 16-bit samples (see `recording_spec`).
    let write = |writer: &mut hound::WavWriter<W>, samples: Vec<f32>, written: &mut u64| -> Result<bool, String> {
        let room = usize::try_from(capacity.saturating_sub(*written)).unwrap_or(usize::MAX);
        let n = samples.len().min(room);
        let mut block = writer.get_i16_writer(n as u32);
        for &sample in &samples[..n] {
            block.write_sample(to_i16(sample));
        }
        block.flush().map_err(&write_err)?;
        *written += n as u64;
        Ok(n < samples.len())
    };
    let mut full = false;
    loop {
        match file_rx.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(samples) => {
                if write(writer, samples, written)? {
                    full = true;
                    break;
                }
                checkpoint(writer, *written)?;
                // macOS fix: CoreAudio may keep the audio callback alive
                // briefly after Stream::drop() when called from a non-main
                // thread, so the channel stays open and we never hit the
                // Timeout branch. Check the stop signal here too.
                if stop.load(Ordering::Relaxed) {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    // Drain samples already captured before the stop signal.
    while !full {
        let Ok(samples) = file_rx.try_recv() else { break };
        if write(writer, samples, written)? {
            full = true;
            break;
        }
    }
    checkpoint(writer, *written)?;
    Ok(full)
}

/// Thread 1: writes every captured frame to the session WAV until `stop` is set
/// and the channel is drained. A write failure is stored in `failure`, emitted
/// as `recording-write-error`, and returned from the thread.
fn spawn_writer_thread(
    app: AppHandle,
    path: std::path::PathBuf,
    writer: hound::WavWriter<std::io::BufWriter<std::fs::File>>,
    file_rx: crossbeam_channel::Receiver<Vec<f32>>,
    stop: Arc<AtomicBool>,
    failure: Arc<Mutex<Option<String>>>,
) -> std::thread::JoinHandle<Result<(), String>> {
    std::thread::spawn(move || -> Result<(), String> {
        let mut writer = writer;
        let write_err = |e: hound::Error| format!("Could not write recording {}: {e}", path.display());
        // Stop at the WAV size limit with a valid header instead of letting the
        // length wrap (which loses all but the last part of a long recording).
        let spec = writer.spec();
        let capacity = crate::audio::wav_sample_capacity(&spec);
        let mut written = 0u64;
        let mut checkpointed = 0u64;
        let mut full = false;
        let mut checkpoint =
            |writer: &mut hound::WavWriter<std::io::BufWriter<std::fs::File>>, written: u64| -> Result<(), String> {
                if !crate::recording_recovery::should_checkpoint(
                    spec.channels,
                    spec.sample_rate,
                    written.saturating_sub(checkpointed),
                ) {
                    return Ok(());
                }
                // A quit before Stop would otherwise leave the audio on disk with a
                // header that says the file is empty.
                writer
                    .flush()
                    .map_err(|e| format!("Could not checkpoint recording {}: {e}", path.display()))?;
                checkpointed = written;
                Ok(())
            };
        let result = (|| -> Result<(), String> {
            full = write_until_stopped(
                &mut writer,
                &file_rx,
                &stop,
                capacity,
                &mut written,
                write_err,
                &mut checkpoint,
            )?;
            writer
                .finalize()
                .map_err(|e| format!("Could not finalize recording {}: {e}", path.display()))
        })();
        if full && result.is_ok() {
            // The file is complete up to the limit. Ask the UI to stop (which
            // processes what was saved) and discard anything still arriving.
            let message = format!(
                "Recording reached the longest a single recording can be ({}). It was stopped and everything up to this point is saved.",
                crate::audio::wav_capacity_label(&spec)
            );
            log::warn!("[WARN] {message}");
            let _ = app.emit(crate::events::RECORDING_LENGTH_LIMIT, message);
            while !stop.load(Ordering::Relaxed) {
                match file_rx.recv_timeout(std::time::Duration::from_millis(50)) {
                    Ok(_) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        match &result {
            Ok(()) => log::info!("WAV file saved."),
            Err(message) => {
                log::error!("[ERROR] {message}");
                *failure.lock_or_recover() = Some(message.clone());
                let _ = app.emit(crate::events::RECORDING_WRITE_ERROR, message);
            }
        }
        result
    })
}

/// Thread 2, the live transcriber: cuts the captured audio into chunks, runs
/// each through preprocessing + VAD + the active engine, and emits the text.
struct LiveTranscriber {
    app: AppHandle,
    active_engine: ASREngine,
    sample_rate: u32,
    whisper: Arc<Mutex<crate::whisper::WhisperManager>>,
    /// Granite / Qwen3 manager (None for Whisper).
    gguf: Option<Arc<Mutex<crate::gguf_asr::GgufAsrManager>>>,
    vad: Arc<Mutex<crate::vad::VADManager>>,
    session_transcript: Arc<Mutex<String>>,
    denoise: bool,
    denoiser: Arc<Mutex<Option<Denoiser>>>,
    capture_loss: Arc<CaptureLoss>,
    /// Callbacks and samples the capture side dropped because this thread was behind.
    dropped_callbacks: Arc<AtomicU64>,
    dropped_samples: Arc<AtomicU64>,
    final_passes: Arc<std::sync::atomic::AtomicUsize>,
    /// Leave the audio not yet transcribed at Stop for the final pass (dictations).
    defer_tail: bool,
    /// Settings → "Keep GPU ready while recording" (see `gpu_ready`).
    keep_gpu_ready: bool,
    /// A meeting: report pieces to `meeting_live`, which can pause this.
    meeting: bool,
}

impl LiveTranscriber {
    fn spawn(
        self,
        whisper_rx: crossbeam_channel::Receiver<Vec<f32>>,
        stop: Arc<AtomicBool>,
    ) -> std::thread::JoinHandle<Option<TailFlush>> {
        std::thread::spawn(move || self.run(whisper_rx, stop))
    }

    /// VAD-gated transcription of one chunk on the active engine, appended to `transcript`.
    fn transcribe_gated(
        &self,
        chunk: &mut Vec<f32>,
        buffered_samples: usize,
        context: &str,
        transcript: &Arc<Mutex<String>>,
    ) {
        let source_frames = chunk.len() as u64;
        if let Some(gguf) = &self.gguf {
            let mut manager = gguf.lock_or_recover();
            let mut transcribe = |c: &[f32], sr| {
                let result = manager.transcribe_chunk(c, sr, None);
                if result.is_err() {
                    self.capture_loss
                        .preview_frames
                        .fetch_add(source_frames, Ordering::Relaxed);
                }
                result
            };
            vad_gated_transcribe(
                chunk,
                self.sample_rate,
                &self.vad,
                &mut transcribe,
                engine_label(self.active_engine),
                "🔊",
                &self.app,
                transcript,
                self.denoise,
                &self.denoiser,
            );
        } else {
            crate::memory::maybe_log_process_memory_with_sizes(
                context,
                &[
                    ("buffer_len_samples", buffered_samples),
                    ("chunk_samples", chunk.len()),
                    ("chunk_audio_bytes", chunk.len() * std::mem::size_of::<f32>()),
                ],
            );
            let mut wm = self.whisper.lock_or_recover();
            let mut transcribe = |c: &[f32], sr| wm.transcribe_chunk(c, sr).map_err(|e| e.to_string());
            vad_gated_transcribe(
                chunk,
                self.sample_rate,
                &self.vad,
                &mut transcribe,
                "Whisper",
                "🎙️",
                &self.app,
                transcript,
                self.denoise,
                &self.denoiser,
            );
        }
    }

    /// A short word may be quieter than the energy gate. The bundled speech
    /// classifier still has to find speech before Whisper can decode the tail.
    fn transcribe_whisper_tail(&self, tail: &[f32], transcript: &Arc<Mutex<String>>) {
        if !crate::dictation_speech::has_speech(tail, self.sample_rate).unwrap_or(false) {
            return;
        }
        let mut dg = self.denoiser.lock_or_recover();
        let pcm16 =
            audio_preprocess::preprocess_live_transcribe_chunk(tail, self.sample_rate, self.denoise, dg.as_mut());
        drop(dg);
        let mut wm = self.whisper.lock_or_recover();
        if let Ok(text) = wm.transcribe_chunk(&pcm16, 16000) {
            let text = strip_whitelisted_sound_captions(&text);
            if !text.trim().is_empty() {
                log::info!("[TRANSCRIPT] 🎙️ (Tail) \"{}\"", crate::log_file::spoken(text.trim()));
                let _ = self.app.emit(
                    crate::events::TRANSCRIPTION_CHUNK,
                    crate::types::TranscriptionChunk {
                        text: text.clone(),
                        processing_time_ms: 0,
                        method: "Whisper".to_string(),
                    },
                );
                let mut st = transcript.lock_or_recover();
                if !st.is_empty() {
                    st.push(' ');
                }
                st.push_str(text.trim());
            }
        }
    }

    /// With "Keep GPU ready" on, runs the engine briefly over silence once the
    /// GPU has idled, so the transcription after Stop runs at full speed.
    fn keep_gpu_ready(&self, keep: &mut crate::gpu_ready::KeepReady, stop: &Arc<AtomicBool>) {
        if !self.keep_gpu_ready || !keep.due() || stop.load(Ordering::Relaxed) {
            return;
        }
        // Never wait for the model: it may be loading, or finishing a chunk.
        if let Some(gguf) = &self.gguf {
            let Ok(mut manager) = gguf.try_lock() else { return };
            if manager.on_gpu() {
                keep.run(|seconds| manager.keep_ready(seconds, stop));
            }
        } else {
            let Ok(mut whisper) = self.whisper.try_lock() else {
                return;
            };
            if *whisper.get_backend() != crate::whisper::GpuBackend::Cpu {
                keep.run(|seconds| whisper.keep_ready(seconds, stop));
            }
        }
    }

    fn run(self, whisper_rx: crossbeam_channel::Receiver<Vec<f32>>, stop: Arc<AtomicBool>) -> Option<TailFlush> {
        // Apply P-core affinity, elevated priority, and disable EcoQoS on Windows hybrid CPUs
        crate::platform_tuning::apply_thread_performance_affinity();

        let sample_rate = self.sample_rate;
        let mut buffer: VecDeque<f32> = VecDeque::new();
        let chunk_size = live_chunk_samples(self.active_engine, sample_rate);
        let max_buffer_size = chunk_size * 2;
        // Pre-allocated scratch buffer reused each iteration to avoid per-chunk Vec allocation
        let mut chunk = Vec::with_capacity(chunk_size);
        log::info!(
            "[INFO] Runtime Transcriber thread started (Engine: {:?})",
            self.active_engine
        );
        let mut keep = crate::gpu_ready::KeepReady::default();
        // Audio received since the last look for a pause (`live_chunks`).
        let mut new_audio = 0usize;
        // Samples received so far: the buffer always ends here, so a piece
        // starts at `received - buffer.len()` (for `meeting_live` times).
        let mut received = 0u64;
        let to_ms = |samples: u64| samples * 1000 / u64::from(sample_rate.max(1));

        while !stop.load(Ordering::Relaxed) {
            let samples = match whisper_rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(s) => s,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    self.keep_gpu_ready(&mut keep, &stop);
                    continue;
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            };

            let before = received;
            received += samples.len() as u64;
            if self.meeting {
                crate::meeting_live::set_position(to_ms(received));
                // Paused to save power: skip it, noting where for the catch-up.
                if crate::meeting_live::is_paused() {
                    crate::meeting_live::note_skipped_from(to_ms(before - buffer.len() as u64));
                    buffer.clear();
                    new_audio = 0;
                    continue;
                }
            }
            // Pause only the live preview while earlier recordings own inference.
            // The independent writer keeps every frame, and preview resumes once idle.
            if self.final_passes.load(Ordering::Acquire) > 0 {
                buffer.clear();
                continue;
            }
            new_audio += samples.len();
            buffer.extend(samples);
            loop {
                if buffer.len() > max_buffer_size {
                    log::info!("[WARNING] Buffer full, dropping old audio to catch up");
                    self.capture_loss
                        .preview_frames
                        .fetch_add(chunk_size as u64, Ordering::Relaxed);
                    discard_audio_front(&mut buffer, chunk_size);
                }
                let end = if cuts_at_pauses(self.active_engine) {
                    // Look for a pause after each 100 ms of new audio, not on every callback.
                    if new_audio < sample_rate as usize / 10 {
                        break;
                    }
                    match crate::live_chunks::piece_end(buffer.make_contiguous(), sample_rate) {
                        Some(end) => end,
                        None => {
                            new_audio = 0;
                            break;
                        }
                    }
                } else if buffer.len() >= chunk_size {
                    chunk_size
                } else {
                    break;
                };
                let end = end.min(buffer.len());
                let piece_start = received - buffer.len() as u64;
                pop_audio_chunk(&mut buffer, end, &mut chunk);
                let text_before = self.session_transcript.lock_or_recover().len();
                self.transcribe_gated(
                    &mut chunk,
                    buffer.len(),
                    "recording whisper live chunk start",
                    &self.session_transcript,
                );
                if self.meeting {
                    let text = self
                        .session_transcript
                        .lock_or_recover()
                        .get(text_before..)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    crate::meeting_live::add_piece(
                        &self.app,
                        crate::meeting_live::LivePiece {
                            start_ms: to_ms(piece_start),
                            end_ms: to_ms(piece_start + end as u64),
                            text,
                            catch_up: false,
                        },
                    );
                }
                keep.worked();
            }
            self.keep_gpu_ready(&mut keep, &stop);
        }

        if self.keep_gpu_ready && self.gguf.is_none() {
            // Whisper kept a decoder state for keep-ready runs; free it now,
            // unless another dictation's final pass has the model (never wait).
            if let Ok(mut whisper) = self.whisper.try_lock() {
                whisper.end_keep_ready();
            }
        }
        // Never wait on a previous meeting just to close this microphone.
        if self.final_passes.load(Ordering::Acquire) > 0 {
            return None;
        }
        // Drain any remaining samples from the channel into the buffer
        while let Ok(samples) = whisper_rx.try_recv() {
            buffer.extend(samples);
        }

        let dropped_callbacks = self.dropped_callbacks.load(Ordering::Relaxed);
        if dropped_callbacks > 0 {
            let dropped_samples = self.dropped_samples.load(Ordering::Relaxed);
            log::info!(
                "[AUDIO_DROP] Transcriber queue dropped {} callback(s), {} sample(s) total",
                dropped_callbacks,
                dropped_samples
            );
        }

        if self.defer_tail {
            // A dictation's final pass transcribes the whole recording, so the
            // preview's unfinished tail is needed only if that pass can't run.
            log::info!("[INFO] Transcriber thread finished; tail left to the final pass");
            return Some(Box::new(move |transcript: &Arc<Mutex<String>>| {
                self.flush_tail(buffer, chunk, transcript)
            }));
        }
        self.flush_tail(buffer, chunk, &self.session_transcript);
        log::info!("[INFO] Transcriber thread finished");
        None
    }

    /// Transcribes the audio the live preview hadn't reached when recording
    /// stopped, appending it to `transcript`.
    fn flush_tail(&self, mut buffer: VecDeque<f32>, mut chunk: Vec<f32>, transcript: &Arc<Mutex<String>>) {
        log::info!("[INFO] Recording stopped, processing remaining audio...");
        let sample_rate = self.sample_rate;
        let chunk_size = live_chunk_samples(self.active_engine, sample_rate);

        // Pad 400ms of silence so trailing words aren't clipped by the
        // transcription engine. This is better than keeping the mic open
        // longer because it adds zero background noise.
        let silence_samples = (sample_rate as usize) * 400 / 1000;
        buffer.extend(std::iter::repeat_n(0.0_f32, silence_samples));

        // Flush full-sized chunks from the tail buffer, at the live chunk size.
        while buffer.len() >= chunk_size {
            pop_audio_chunk(&mut buffer, chunk_size, &mut chunk);
            self.transcribe_gated(
                &mut chunk,
                buffer.len(),
                "recording whisper final flush chunk",
                transcript,
            );
        }

        // Flush the sub-chunk tail (< chunk_size but > 0.1s)
        // Short tails use neural speech admission instead of the less sensitive
        // energy gate, preserving quiet words without decoding empty tails.
        if !buffer.is_empty() && buffer.len() as f32 / sample_rate as f32 > 0.1 {
            let mut tail: Vec<f32> = buffer.drain(..).collect();
            let tail_secs = tail.len() as f32 / sample_rate as f32;
            if self.active_engine == ASREngine::Whisper && tail_secs < 3.0 {
                log::info!(
                    "[PROCESSING] 🎙️ Short tail ({:.2}s) — checking speech before Whisper",
                    tail_secs
                );
                self.transcribe_whisper_tail(&tail, transcript);
            } else {
                self.transcribe_gated(&mut tail, 0, "recording whisper tail", transcript);
            }
        }
    }
}

/// Thread 3: emits the mic level every 50 ms. The capture callback only stores
/// the level (as f32 bits); emitting from the callback fails on Windows, where
/// the WASAPI callback runs on a COM apartment thread.
fn spawn_level_thread(
    app: AppHandle,
    audio_level: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            // Parked rather than asleep, so Stop can wake it instead of waiting out the 50 ms.
            std::thread::park_timeout(std::time::Duration::from_millis(50));
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let level = f32::from_bits(audio_level.swap(0, Ordering::Relaxed));
            let _ = app.emit(crate::events::AUDIO_LEVEL, level);
            crate::overlay::push_level(&app, level);
        }
    })
}

/// Where the capture side sends audio, and the counters it updates.
struct CaptureSinks {
    capture_loss: Arc<CaptureLoss>,
    file_tx: crossbeam_channel::Sender<Vec<f32>>,
    whisper_tx: crossbeam_channel::Sender<Vec<f32>>,
    audio_level: Arc<AtomicU32>,
    dropped_callbacks: Arc<AtomicU64>,
    dropped_samples: Arc<AtomicU64>,
    /// Set at Stop: the stream may take a while to close, and audio after this
    /// point belongs to no recording.
    stop: Arc<AtomicBool>,
}

fn permission_aware_stream_error(msg: String, what: &str) -> String {
    if msg.contains("permission") || msg.contains("denied") {
        "Microphone permission denied. Grant access in System Settings → Privacy & Security → Microphone.".to_string()
    } else {
        format!("Failed to {} audio stream: {}", what, msg)
    }
}

/// Turns a block's RMS into the 0..1 level the waveform draws. Levels are in
/// decibels above the room's noise floor, so the bars rest flat while nobody
/// speaks: on a square-root scale a quiet room (RMS ~0.002) drew a third of
/// full height and the bars never settled.
struct LevelMeter {
    /// The background noise level, in dBFS: follows quieter blocks at once and
    /// creeps up slowly, so speech never raises it but a noisier room does.
    floor_db: f32,
}

impl Default for LevelMeter {
    fn default() -> Self {
        LevelMeter { floor_db: -50.0 }
    }
}

impl LevelMeter {
    /// Speech must clear the floor by this much to move the bars.
    const GATE_DB: f32 = 8.0;
    /// Decibels above the gate that fill the bars.
    const RANGE_DB: f32 = 30.0;
    /// How fast the floor rises (1 dB/s regardless of callback size): the gaps between words pull it back down long before speech
    /// could lift it.
    const FLOOR_RISE_DB: f32 = 1.0;

    fn level(&mut self, rms: f32, elapsed_secs: f32) -> f32 {
        let db = 20.0 * rms.max(1e-6).log10();
        self.floor_db = if db < self.floor_db {
            db
        } else {
            (self.floor_db + Self::FLOOR_RISE_DB * elapsed_secs).min(db)
        };
        // Never treat speech-loud audio as the floor, however long it lasts.
        self.floor_db = self.floor_db.clamp(-65.0, -35.0);
        ((db - (self.floor_db + Self::GATE_DB).max(-48.0)) / Self::RANGE_DB).clamp(0.0, 1.0)
    }
}

/// Opens and starts the microphone stream. The callback never blocks: it
/// `try_send`s raw audio to the WAV writer and a mono mix to the transcriber.
fn start_mic_stream(app_handle: &AppHandle, mic: MicConfig, sinks: CaptureSinks) -> Result<cpal::Stream, String> {
    let channels = mic.config.channels as usize;
    let sample_rate = mic.config.sample_rate.0 as f32;
    let CaptureSinks {
        capture_loss,
        file_tx,
        whisper_tx,
        audio_level,
        dropped_callbacks,
        dropped_samples,
        stop,
    } = sinks;
    let mut level_meter = LevelMeter::default();
    let app_for_error = app_handle.clone();
    let app_for_capture = app_handle.clone();
    let stream = crate::audio::build_input_stream_f32(
        &mic.device,
        &mic.config,
        mic.sample_format,
        move |data: &[f32]| {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            // File writer always gets raw (unprocessed) audio
            if capture_loss.send_file(&file_tx, data.to_vec(), channels) {
                let _ = app_for_capture.emit(crate::events::RECORDING_AUDIO_DROPPED, "The disk fell behind and a moment of audio was lost. Recording continues; the recording will be kept.");
            }

            let mono_data: Vec<f32> = if channels > 1 {
                data.chunks(channels)
                    .map(|chunk| chunk.iter().sum::<f32>() / channels as f32)
                    .collect()
            } else {
                data.to_vec()
            };

            // RNNoise + universal chain run in the transcriber thread (48 kHz → 16 kHz order).

            // Keep short syllables even when several callbacks arrive between
            // display frames. The emitter drains this peak every 50 ms.
            if !mono_data.is_empty() {
                let rms = (mono_data.iter().map(|&s| s * s).sum::<f32>() / mono_data.len() as f32).sqrt();
                let level = level_meter.level(rms, mono_data.len() as f32 / sample_rate);
                audio_level.fetch_max(level.to_bits(), Ordering::Relaxed);
            }

            let mono_len = mono_data.len();
            if whisper_tx.try_send(mono_data).is_err() {
                capture_loss.preview_frames.fetch_add(mono_len as u64, Ordering::Relaxed);
                let dropped = dropped_callbacks.fetch_add(1, Ordering::Relaxed) + 1;
                dropped_samples.fetch_add(mono_len as u64, Ordering::Relaxed);
                if dropped == 1 || dropped % 100 == 0 {
                    log::warn!(
                        "[AUDIO_DROP] Transcriber queue dropped {} callback(s); latest={} samples",
                        dropped, mono_len
                    );
                }
            }
        },
        move |err| {
            log::error!("[ERROR] Audio input stream error: {}", err);
            let _ = app_for_error.emit(
                crate::events::AUDIO_DISCONNECTED,
                serde_json::json!({
                    "code": "audio_device_disconnected",
                    "message": err.to_string(),
                }),
            );
        },
    )
    .map_err(|e| permission_aware_stream_error(e.to_string(), "open"))?;

    stream
        .play()
        .map_err(|e| permission_aware_stream_error(e.to_string(), "start"))?;
    Ok(stream)
}

/// Starts two-channel meeting capture (mic + the detected meeting app's audio,
/// or all system audio if there is no meeting or its process tap fails).
fn start_meeting_capture(
    app_handle: &AppHandle,
    state: &AudioState,
    file_tx: crossbeam_channel::Sender<Vec<f32>>,
    whisper_tx: crossbeam_channel::Sender<Vec<f32>>,
    capture_loss: Arc<CaptureLoss>,
) -> Result<crate::audio_dual_channel::DualChannelCaptureHandle, String> {
    use crate::audio_dual_channel::DualChannelTarget;
    let dual_stop = Arc::new(AtomicBool::new(false));

    // Tap only the detected meeting's app, so other apps' sound (notifications,
    // music, anything else playing) stays out of the callers channel. Without a
    // detected meeting (or for the simulator's synthetic pid) fall back to the
    // whole system mix.
    let meeting_pid = state
        .recording_meeting
        .lock_or_recover()
        .as_ref()
        .map(|m| m.pid)
        .filter(|pid| *pid > 0 && *pid != 99999);
    let target = meeting_pid
        .map(DualChannelTarget::Process)
        .unwrap_or(DualChannelTarget::System);
    log::info!("[INFO] Dual-channel callers track: {:?}", target);
    // The microphone chosen in Settings (None = system default).
    let meeting_mic = state.selected_input_device.lock_or_recover().clone();

    match crate::audio_dual_channel::start_dual_channel_capture(
        target,
        file_tx.clone(),
        whisper_tx.clone(),
        app_handle.clone(),
        dual_stop.clone(),
        meeting_mic.clone(),
        capture_loss.clone(),
    ) {
        Ok(handle) => Ok(handle),
        Err(e) if target != DualChannelTarget::System => {
            log::warn!(
                "[WARN] Meeting-process capture failed ({}); falling back to system audio",
                e
            );
            let handle = crate::audio_dual_channel::start_dual_channel_capture(
                DualChannelTarget::System,
                file_tx,
                whisper_tx,
                app_handle.clone(),
                dual_stop,
                meeting_mic,
                capture_loss,
            )?;
            crate::audio_dual_channel::mark_system_fallback();
            Ok(handle)
        }
        Err(e) => Err(e),
    }
}

/// Starts `engine`'s context fresh for a new recording. A model loading beside
/// the recording (`spawn_background_model_load`) holds its engine until it is
/// ready; waiting for it would open the microphone only after the load, while
/// the user is already talking. A freshly loaded model has no context to clear.
/// The same goes for the previous dictation's final pass: its engine is busy
/// until it ends, and that final pass reads its own WAV, not the live context.
fn reset_engine_context(state: &AudioState, engine: ASREngine) {
    fn unless_loading<T>(engine: &Mutex<T>, loading: bool) -> Option<std::sync::MutexGuard<'_, T>> {
        match engine.try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::WouldBlock) if loading => None,
            Err(_) => Some(engine.lock_or_recover()),
        }
    }
    let loading = state.engine_loading.load(Ordering::Acquire) || state.final_pass_active();
    match engine {
        ASREngine::Whisper => {
            if let Some(mut whisper) = unless_loading(&state.whisper, loading) {
                whisper.clear_context();
            }
        }
        other => {
            let manager = state.gguf_manager(other).expect("GGUF engine");
            if let Some(mut gguf) = unless_loading(&manager, loading) {
                gguf.clear_context();
            };
        }
    }
}

/// Resets per-session state (engine context, VAD, transcript, denoiser) and
/// creates the session WAV. Returns its path and writer.
fn prepare_session(
    state: &AudioState,
    is_meeting: bool,
    in_person: bool,
    channels: u16,
    sample_rate: u32,
) -> Result<(std::path::PathBuf, hound::WavWriter<std::io::BufWriter<std::fs::File>>), String> {
    let recordings_dir = get_recordings_dir()?;
    let prefix = if is_meeting { "meeting" } else { "recording" };
    let filename = format!(
        "{}_{}_{:016x}.wav",
        prefix,
        chrono::Utc::now().timestamp_millis(),
        rand::random::<u64>()
    );
    let path = recordings_dir.join(&filename);

    log::info!("[INFO] Saving recording to: {}", path.display());

    // Copied out: holding active_engine while waiting on an engine would block
    // the status commands the UI polls on the macOS main thread.
    let engine = *state.active_engine.lock_or_recover();
    reset_engine_context(state, engine);
    // A final pass still running may hold the VAD; the live gate then starts
    // from its state, which only steers the preview, not the final text.
    if state.final_pass_active() {
        if let Ok(mut vad) = state.vad.try_lock() {
            vad.reset_state();
        }
    } else {
        state.vad.lock_or_recover().reset_state();
    }

    state.session_transcript.lock_or_recover().clear();

    let spec = recording_spec(channels, sample_rate);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| format!("Could not create recording {}: {e}", path.display()))?;
    let writer = hound::WavWriter::new(std::io::BufWriter::new(file), spec)
        .map_err(|e| format!("Could not initialize recording {}: {e}", path.display()))?;
    *state.last_recording_path.lock_or_recover() = Some(path.to_string_lossy().into_owned());
    if is_meeting {
        let kind = if in_person { "in_person" } else { "call" };
        if let Err(error) = crate::recording_recovery::mark_recording_kind(&path, kind) {
            let _ = std::fs::remove_file(&path);
            *state.last_recording_path.lock_or_recover() = None;
            return Err(error);
        }
    }
    Ok((path, writer))
}

/// Joins the workers from a capture that never started and deletes the file.
/// Dropping the join handles instead would leave the writer running after the
/// file was removed, so it could recreate an empty recording.
fn release_failed_start(
    path: &std::path::Path,
    level_stop: &AtomicBool,
    file_tx: crossbeam_channel::Sender<Vec<f32>>,
    whisper_tx: crossbeam_channel::Sender<Vec<f32>>,
    writer_thread: std::thread::JoinHandle<Result<(), String>>,
    transcriber_thread: std::thread::JoinHandle<Option<TailFlush>>,
    level_thread: std::thread::JoinHandle<()>,
) {
    level_stop.store(true, Ordering::Relaxed);
    drop(file_tx);
    drop(whisper_tx);
    let _ = writer_thread.join();
    let _ = transcriber_thread.join();
    let _ = level_thread.join();
    crate::recording_recovery::discard_recording_files(path);
}

/// The blocking core of start_recording, run inside spawn_blocking: pick the
/// input, prepare the session, start the writer / transcriber / level threads,
/// then start the capture (mic stream or two-channel meeting capture).
fn start_recording_blocking(
    app_handle: AppHandle,
    state: AudioState,
    denoise: Option<bool>,
    audio_source: Option<String>,
    speakers: Option<usize>,
) -> Result<String, String> {
    let mode = capture_mode(&state, audio_source.as_deref());
    // The count only means something for a room recording.
    let speakers = speakers.filter(|_| mode == CaptureMode::InPerson);
    let is_dual_channel = mode.is_dual_channel();
    if is_dual_channel {
        super::permissions::require_meeting_permissions()?;
    }
    // RNNoise is tuned for a voice close to the mic; in a room it strips the
    // quieter voices of people further away.
    let denoise_enabled = denoise.unwrap_or(true) && mode != CaptureMode::InPerson;
    state.recording_paused.store(false, Ordering::Relaxed);

    #[cfg(target_os = "linux")]
    if is_dual_channel {
        return Err("Dual-channel meeting audio capture is not supported on Linux".into());
    }

    state
        .last_recording_is_dual_channel
        .store(is_dual_channel, Ordering::SeqCst);
    state
        .last_recording_is_in_person
        .store(mode == CaptureMode::InPerson, Ordering::SeqCst);

    // The last recording's microphone may still be closing in the background.
    wait_for_stream_close();
    // 1. Input: stereo 48 kHz for meetings, else the selected microphone.
    let (mic, channels, sample_rate) = if is_dual_channel {
        log::info!("[INFO] Dual-Channel System Loopback & Mic Recorder selected (stereo 48 kHz)");
        (None, 2u16, 48000u32)
    } else {
        let mic = select_input_device(&app_handle, &state)?;
        let (c, r) = (mic.config.channels, mic.config.sample_rate.0);
        (Some(mic), c, r)
    };

    // 2. Session WAV and per-session state.
    let (path, writer) = prepare_session(
        &state,
        mode.is_meeting(),
        mode == CaptureMode::InPerson,
        channels,
        sample_rate,
    )?;

    // 3. Channels. Bounded so a slow writer or transcriber cannot grow memory
    // without limit; the capture side uses try_send and never blocks.
    //
    // A slow encode pass (Qwen3 on a 15-second chunk, Whisper on CPU) can take several
    // seconds. At 48 kHz / 1024-sample callbacks (~21.3 ms each) a 32-message bound fills
    // in ~683 ms and then try_send silently drops audio — the "whole last sentence
    // disappeared" symptom. 512 messages ≈ 10.9 s of headroom.
    let (file_tx, file_rx) = bounded::<Vec<f32>>(256); // ~5.5s headroom at 48kHz/1024
    let (whisper_tx, whisper_rx) = bounded::<Vec<f32>>(512);
    let capture_loss = Arc::new(CaptureLoss::default());
    let dropped_callbacks = Arc::new(AtomicU64::new(0));
    let dropped_samples = Arc::new(AtomicU64::new(0));
    let audio_level = Arc::new(AtomicU32::new(0));
    let level_stop = Arc::new(AtomicBool::new(false));

    // 4. Worker threads.
    let writer_failure = Arc::new(Mutex::new(None::<String>));
    let writer_thread = spawn_writer_thread(
        app_handle.clone(),
        path.clone(),
        writer,
        file_rx,
        level_stop.clone(),
        writer_failure.clone(),
    );
    let active_engine = *state.active_engine.lock_or_recover();
    let transcriber_thread = LiveTranscriber {
        app: app_handle.clone(),
        active_engine,
        sample_rate,
        whisper: state.whisper.clone(),
        gguf: state.gguf_manager(active_engine),
        vad: state.vad.clone(),
        session_transcript: state.session_transcript.clone(),
        denoise: denoise_enabled,
        capture_loss: capture_loss.clone(),
        // Owned by this session's transcriber, so it still denoises the audio it
        // drains after Stop, and RNNoise state never leaks into the next session.
        denoiser: Arc::new(Mutex::new(denoise_enabled.then(|| {
            log::info!("[INFO] RNNoise denoiser enabled for this session");
            Denoiser::new()
        }))),
        dropped_callbacks: dropped_callbacks.clone(),
        dropped_samples: dropped_samples.clone(),
        final_passes: state.final_passes.clone(),
        defer_tail: !mode.is_meeting(),
        // Only a dictation waits on its transcription at Stop; a meeting can
        // run for hours, and its processing happens in the background anyway.
        keep_gpu_ready: !mode.is_meeting() && crate::gpu_ready::enabled(),
        meeting: mode.is_meeting(),
    }
    .spawn(whisper_rx, level_stop.clone());
    if mode.is_meeting() {
        crate::meeting_live::begin(&app_handle, path.clone());
    }
    let level_thread = spawn_level_thread(app_handle.clone(), audio_level.clone(), level_stop.clone());

    // 5. Capture. On failure stop the level thread too (the writer and
    // transcriber exit on their own once the senders are dropped).
    let capture = match mic {
        None => start_meeting_capture(
            &app_handle,
            &state,
            file_tx.clone(),
            whisper_tx.clone(),
            capture_loss.clone(),
        )
        .map(|handle| {
            log::info!("[INFO] Dual-channel recording started: {}", path.display());
            (None, Some(handle))
        }),
        Some(mic) => {
            let sinks = CaptureSinks {
                capture_loss: capture_loss.clone(),
                file_tx: file_tx.clone(),
                whisper_tx: whisper_tx.clone(),
                audio_level,
                dropped_callbacks,
                dropped_samples,
                stop: level_stop.clone(),
            };
            start_mic_stream(&app_handle, mic, sinks).map(|s| (Some(SendStream(s)), None))
        }
    };
    let (stream, dual) = match capture {
        Ok(c) => c,
        Err(e) => {
            release_failed_start(
                &path,
                &level_stop,
                file_tx,
                whisper_tx,
                writer_thread,
                transcriber_thread,
                level_thread,
            );
            *state.last_recording_path.lock_or_recover() = None;
            return Err(e);
        }
    };

    *state.recording_handle.lock_or_recover() = Some(RecordingHandle {
        capture_loss,
        stream,
        file_tx,
        whisper_tx,
        writer_thread,
        transcriber_thread,
        level_stop,
        level_thread,
        mode,
        speakers,
        dual_channel_stop: dual.as_ref().map(|d| d.stop_signal.clone()),
        dual_channel_thread: dual.map(|d| d.capture_thread),
    });
    // The writer can fail before capture is registered (e.g. a full disk).
    if let Some(message) = writer_failure.lock_or_recover().clone() {
        if let Some(handle) = state.recording_handle.lock_or_recover().take() {
            let _ = teardown_recording(handle, 0);
        }
        return Err(message);
    }

    Ok(format!("Recording started: {}", path.display()))
}

/// The meeting a stopped recording belongs to: the one detected when it started,
/// even if the call has since ended or another call is now detected. A meeting
/// recording started before any call was detected takes the call detected now.
/// Only two-channel recordings are meetings; a microphone dictation made during
/// a call is not (the UI pastes it and keeps it in dictation history).
fn meeting_for_saving<M>(at_start: Option<M>, at_stop: Option<M>, is_dual_channel: bool) -> Option<M> {
    if is_dual_channel {
        at_start.or(at_stop)
    } else {
        None
    }
}

/// The capture mode a recording starts in: the UI's `audio_source`, else the
/// saved source mode.
fn capture_mode(state: &AudioState, audio_source: Option<&str>) -> CaptureMode {
    match audio_source {
        Some(source) => CaptureMode::from_source(source),
        None => CaptureMode::from_source(state.audio_source_mode.lock_or_recover().as_str()),
    }
}

/// Prints how far into a stop a step finished, so a slow stop shows which step
/// took the time (`[TIMING] stop +120ms microphone closed`).
fn log_stop_step(started: std::time::Instant, step: &str) {
    log::info!("[TIMING] stop +{}ms {step}", started.elapsed().as_millis());
}

/// The previous recording's microphone stream, still closing. Closing one can
/// take ~200 ms (WASAPI), so Stop doesn't wait for it; the next recording does.
static CLOSING_STREAM: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

/// Closes a recording's microphone stream on its own thread.
fn close_stream_in_background(stream: SendStream) {
    let closing = std::thread::spawn(move || {
        use cpal::traits::StreamTrait;
        let started = std::time::Instant::now();
        let _ = stream.0.pause();
        drop(stream);
        log::info!(
            "[TIMING] microphone stream closed in {}ms",
            started.elapsed().as_millis()
        );
    });
    let previous = CLOSING_STREAM.lock_or_recover().replace(closing);
    if let Some(previous) = previous {
        let _ = previous.join();
    }
}

/// Waits for the last recording's microphone stream to finish closing, so a new
/// recording never opens a device the old stream still holds.
fn wait_for_stream_close() {
    let closing = CLOSING_STREAM.lock_or_recover().take();
    if let Some(closing) = closing {
        let _ = closing.join();
    }
}

/// Stops a recording whose dictation text nobody will read (a cancel, a failed
/// start). Ok means the WAV holds everything captured.
fn teardown_recording(recording: RecordingHandle, tail_capture_ms: u64) -> Result<(), String> {
    close_recording(recording, tail_capture_ms).0
}

/// Stops a recording: the WAV is finished, while a dictation's live-preview
/// tail comes back untranscribed (its final pass reads the whole WAV).
fn close_recording(recording: RecordingHandle, tail_capture_ms: u64) -> (Result<(), String>, Option<TailFlush>) {
    let RecordingHandle {
        capture_loss,
        stream,
        file_tx,
        whisper_tx,
        writer_thread,
        transcriber_thread,
        level_stop,
        level_thread,
        mode: _,
        speakers: _,
        dual_channel_stop,
        dual_channel_thread,
    } = recording;

    if tail_capture_ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(tail_capture_ms));
    }

    if let Some(stream) = stream {
        close_stream_in_background(stream);
    }
    if let Some(dc_stop) = dual_channel_stop {
        dc_stop.store(true, Ordering::Relaxed);
    }
    let mut capture_error = None;
    // A call recording's capture thread sends its last audio as it exits.
    if let Some(thread) = dual_channel_thread {
        if let Err(e) = thread.join() {
            capture_error = Some(format!("Dual-channel capture thread panicked: {e:?}"));
        }
    }
    // Only now is everything captured queued: audio after this point belongs to
    // no recording. The microphone callback stops forwarding, and the writer and
    // live transcriber finish what they have. The closing stream still holds
    // senders, so wake both workers rather than leave them to their 50 ms poll.
    level_stop.store(true, Ordering::Relaxed);
    let _ = file_tx.try_send(Vec::new());
    let _ = whisper_tx.try_send(Vec::new());
    drop(file_tx);
    drop(whisper_tx);
    level_thread.thread().unpark();

    log::info!("[INFO] Waiting for worker threads to finish...");
    let joining = std::time::Instant::now();
    let writer_result = writer_thread
        .join()
        .map_err(|e| format!("Recording writer panicked: {e:?}"));
    let writer_ms = joining.elapsed().as_millis();
    let tail = match transcriber_thread.join() {
        Ok(tail) => tail,
        Err(e) => {
            capture_loss.preview_failed.store(true, Ordering::Relaxed);
            log::error!("[ERROR] Transcriber thread panicked: {:?}", e);
            None
        }
    };
    if let Err(e) = level_thread.join() {
        log::error!("[ERROR] Level thread panicked: {:?}", e);
    }
    log::info!(
        "[TIMING] teardown: writer {writer_ms}ms, live preview {}ms more",
        joining.elapsed().as_millis() - writer_ms
    );
    log::info!("[INFO] Worker threads finished.");
    let saved = match (writer_result, capture_error) {
        (Ok(Ok(())), None) => Ok(()),
        (Ok(Ok(())), Some(error)) => Err(error),
        (Ok(Err(error)), _) | (Err(error), _) => Err(error),
    };
    (saved, tail)
}

#[tauri::command]
pub fn pause_recording(state: State<'_, AudioState>) -> Result<CommandResult<String>, String> {
    let guard = state.recording_handle.lock_or_recover();
    let Some(handle) = guard.as_ref() else {
        return Ok(CommandResult::err("not_recording", "Not recording"));
    };
    // A meeting recording has no single stream to pause (its capture thread
    // keeps both tracks running), so say so instead of pretending.
    let Some(ref stream) = handle.stream else {
        return Ok(CommandResult::err(
            "pause_unsupported",
            "Call recordings can't be paused",
        ));
    };
    stream
        .0
        .pause()
        .map_err(|e| format!("Failed to pause recording: {}", e))?;
    state.recording_paused.store(true, Ordering::Relaxed);
    Ok(CommandResult::ok("Recording paused".to_string()))
}

#[tauri::command]
pub fn resume_recording(state: State<'_, AudioState>) -> Result<CommandResult<String>, String> {
    let guard = state.recording_handle.lock_or_recover();
    let Some(handle) = guard.as_ref() else {
        return Ok(CommandResult::err("not_recording", "Not recording"));
    };

    let Some(ref stream) = handle.stream else {
        return Ok(CommandResult::err(
            "pause_unsupported",
            "Call recordings can't be paused",
        ));
    };
    stream
        .0
        .play()
        .map_err(|e| format!("Failed to resume recording: {e}"))?;
    state.recording_paused.store(false, Ordering::Relaxed);
    Ok(CommandResult::ok("Recording resumed".to_string()))
}

#[tauri::command]
pub async fn cancel_recording(state: State<'_, AudioState>, app: AppHandle) -> Result<CommandResult<()>, String> {
    let _recording_transition = Arc::new(state.begin_recording_session_transition()?);
    let _model_operation = Arc::new(state.begin_model_operation()?);
    state.recording_paused.store(false, Ordering::Relaxed);

    let Some(recording) = state.recording_handle.lock_or_recover().take() else {
        return Ok(CommandResult::err("not_recording", "Not recording"));
    };
    let file_priority = state.recording_file_priority.lock_or_recover().take();
    emit_recording_state(&app, &state);
    let last_recording_path = state.last_recording_path.lock_or_recover().clone();
    let session_transcript = state.session_transcript.clone();
    *state.recording_meeting.lock_or_recover() = None;

    let worker_operation = _model_operation.clone();
    let worker_transition = _recording_transition.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _operation = worker_operation;
        let _transition = worker_transition;
        let _file_priority = file_priority;
        let teardown_result = teardown_recording(recording, 0);
        crate::meeting_continuation::release_recording_claim();
        session_transcript.lock_or_recover().clear();
        if let Some(path) = last_recording_path {
            crate::recording_recovery::discard_recording_files(std::path::Path::new(&path));
        }
        teardown_result?;
        Ok::<CommandResult<()>, String>(CommandResult::ok(()))
    })
    .await;
    crate::meeting_continuation::release_recording_claim();
    result.map_err(|e| format!("cancel_recording task failed: {}", e))?
}

/// COMMAND: Insert text into the focused application.
/// macOS:         AXUIElement (kAXSelectedTextAttribute) — inserts at cursor, no clipboard touch
///                → fallback: clipboard + Cmd+V
/// Windows/Linux: clipboard save → set text → Ctrl+V → restore clipboard
/// Returns Err with a short error code on failure so the frontend can show
/// a "couldn't paste" indicator without silently dropping the transcript.
#[tauri::command]
pub async fn type_text(app: AppHandle, text: String) -> Result<CommandResult<()>, String> {
    if text.trim().is_empty() || text.trim() == "[silence]" {
        return Ok(CommandResult::ok(()));
    }
    let text_to_type = text.trim().to_string();
    // Answer as soon as the paste keystroke is out: the clipboard restore that
    // follows takes 300 ms (2.5 s for remote desktops), and the overlay should
    // say "Pasted" when the text lands, not when the clipboard is tidied up.
    let (pasted_tx, mut pasted_rx) = tokio::sync::oneshot::channel::<()>();
    let pasted_tx = std::sync::Mutex::new(Some(pasted_tx));
    let mut task = tauri::async_runtime::spawn_blocking(move || {
        let on_pasted = || {
            if let Some(tx) = pasted_tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(());
            }
        };
        crate::text_injection::insert_text(&app, &text_to_type, &on_pasted)
    });
    let finished = tokio::select! {
        signal = &mut pasted_rx => match signal {
            Ok(()) => return Ok(CommandResult::ok(())),
            Err(_) => (&mut task).await,
        },
        finished = &mut task => finished,
    };
    finished
        .map(|result| match result {
            Ok(()) => CommandResult::ok(()),
            Err(message) => {
                let code = match message.as_str() {
                    "secure_input" => "paste_blocked_secure_input",
                    "console" => "paste_blocked_console",
                    _ => "paste_failed",
                };
                CommandResult::err(code, message)
            }
        })
        .map_err(|e| format!("thread_panic:{e:?}"))
}

/// Builds the per-turn transcriber for meeting diarization from the loaded engine.
/// Each turn is transcribed on its own, without the streaming context of the live
/// session, so earlier speech cannot bias it. Names the app already knows (see
/// `known_names`) are Whisper's hint, and each turn's text spells them right.
pub(crate) fn meeting_turn_transcriber<'a>(
    active_engine: ASREngine,
    whisper_arc: &'a Arc<std::sync::Mutex<crate::whisper::WhisperManager>>,
    gguf: Option<&'a Arc<std::sync::Mutex<crate::gguf_asr::GgufAsrManager>>>,
) -> Option<crate::diarization::BoxedTurnTranscriber<'a>> {
    let known = crate::known_names::KnownNames::load();
    if !known.is_empty() {
        log::info!("[MEETING] Listening for {} known names", known.names.len());
    }
    let prompt = known.prompt();
    let mut inner = meeting_turn_transcriber_with(active_engine, whisper_arc, gguf, prompt);
    Some(Box::new(move |samples: &[f32], rate: u32| {
        inner(samples, rate).map(|text| known.correct(&text))
    }))
}

fn meeting_turn_transcriber_with<'a>(
    active_engine: ASREngine,
    whisper_arc: &'a Arc<std::sync::Mutex<crate::whisper::WhisperManager>>,
    gguf: Option<&'a Arc<std::sync::Mutex<crate::gguf_asr::GgufAsrManager>>>,
    prompt: Option<String>,
) -> crate::diarization::BoxedTurnTranscriber<'a> {
    Box::new(move |samples: &[f32], rate: u32| {
        let prompt = prompt.as_deref();
        crate::meeting_job::check_current()?;
        let audio = audio_preprocess::resample_mono_to_16k(samples, rate)?;
        if let Some(cancel) = crate::meeting_job::current_cancel() {
            let _turn = meeting_turn(Some(&cancel))?;
            let text = match active_engine {
                ASREngine::Whisper => {
                    whisper_arc
                        .lock()
                        .map_err(|e| e.to_string())?
                        .transcribe_audio_data_timed_cancellable(&audio, prompt, Some(cancel))?
                        .text
                }
                _ => gguf
                    .ok_or("Meeting's ASR engine is unavailable")?
                    .lock()
                    .map_err(|e| e.to_string())?
                    .transcribe_chunk_cancellable(&audio, 16000, &cancel)?,
            };
            crate::meeting_job::check_current()?;
            return Ok(clean_transcript(&text));
        }
        let _turn = crate::asr_priority::shared().meeting_chunk(crate::meeting_job::check_current)?;
        let text = match active_engine {
            ASREngine::Whisper => whisper_arc
                .lock()
                .map_err(|e| e.to_string())?
                .transcribe_audio_data(&audio, prompt)?,
            ASREngine::Granite | ASREngine::Qwen3 | ASREngine::Parakeet => gguf
                .ok_or("Meeting's ASR engine is unavailable")?
                .lock()
                .map_err(|e| e.to_string())?
                .transcribe_chunk(&audio, 16000, None)?,
        };
        Ok(clean_transcript(&text))
    })
}

/// The model the user picked in Settings → Meetings for transcribing meetings
/// (None = automatic). Applied by the frontend at startup.
static MEETING_MODEL: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub(crate) fn meeting_model_setting() -> Option<String> {
    MEETING_MODEL.lock().ok().and_then(|m| m.clone())
}

#[tauri::command]
pub fn get_meeting_transcription_model() -> Option<String> {
    meeting_model_setting()
}

#[tauri::command]
pub fn set_meeting_transcription_model(model_id: Option<String>) {
    let model_id = model_id.map(|id| id.trim().to_string()).filter(|id| !id.is_empty());
    if let Ok(mut current) = MEETING_MODEL.lock() {
        *current = model_id;
    }
}

/// The Granite model a meeting is transcribed with instead of a small Whisper
/// model (tiny or base): those suit live dictation but garble a whole meeting.
/// None keeps the active model (already Granite/Qwen3, a larger Whisper, or no
/// Granite installed).
pub(crate) fn meeting_model_upgrade(
    engine: ASREngine,
    model: Option<&str>,
    granite_installed: &[String],
) -> Option<String> {
    if engine != ASREngine::Whisper {
        return None;
    }
    let small = model.is_none_or(|id| {
        let id = id.to_lowercase();
        id.contains("tiny") || id.contains("base")
    });
    if !small {
        return None;
    }
    granite_installed
        .iter()
        .find(|id| id.as_str() == "granite-speech-5")
        .or_else(|| granite_installed.iter().find(|id| id.as_str() == "granite-speech-5-nc"))
        .or_else(|| granite_installed.first())
        .cloned()
}

/// The engine and model a meeting's final pass runs on when it differs from
/// the live preview's: the user's choice while it is still downloaded,
/// otherwise the automatic Granite upgrade for a small Whisper preview.
pub(crate) fn meeting_model_for(
    engine: ASREngine,
    model: Option<&str>,
    chosen: Option<&str>,
    installed: &[String],
    granite_installed: &[String],
) -> Option<(ASREngine, String)> {
    if let Some(id) = chosen.filter(|id| installed.iter().any(|m| m == id)) {
        let chosen_engine = super::meeting_import::engine_for_model(Some(id), engine);
        return (chosen_engine != engine || model != Some(id)).then(|| (chosen_engine, id.to_string()));
    }
    meeting_model_upgrade(engine, model, granite_installed).map(|id| (ASREngine::Granite, id))
}

/// Length of a WAV in milliseconds (None when unreadable).
fn wav_duration(path: &std::path::Path) -> Option<u64> {
    hound::WavReader::open(path)
        .ok()
        .map(|r| r.duration() as u64 * 1000 / r.spec().sample_rate.max(1) as u64)
}

/// Length of a WAV in milliseconds (0 when unreadable).
fn wav_duration_ms(path: &std::path::Path) -> u64 {
    wav_duration(path).unwrap_or(0)
}

/// Shortest dictation that is kept: anything shorter is usually an accidental
/// tap of the hotkey.
pub(crate) const MIN_DICTATION_MS: u64 = 300;

/// The Meetings platform of an in-person meeting, as the list's filter shows it.
pub const IN_PERSON_PLATFORM: &str = "In person";

/// Whether a recording is a dictation or a meeting. Decided when it starts (a
/// call or in-person recording is a meeting), never guessed afterwards.
#[derive(serde::Serialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum RecordingKind {
    Dictation,
    Meeting,
}

/// Where a dictation's transcript was stored.
#[derive(serde::Serialize, Debug, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HistoryOutcome {
    /// History row `id`; the UI updates it with its final text.
    Saved { id: i64 },
    /// Saving failed; the recording is kept at `recording_path`.
    NotSaved {
        error: String,
        recording_path: Option<String>,
    },
    /// Nothing to save here: a meeting (saved in Meetings), a recording that
    /// was too short, or one with no speech.
    Skipped,
}

/// Everything the UI needs from a stopped recording.
#[derive(serde::Serialize, Debug)]
pub struct RecordingOutcome {
    pub warnings: Vec<String>,
    pub recording_path: Option<String>,
    pub transcript: String,
    pub kind: RecordingKind,
    pub meeting_id: Option<i64>,
    /// Length of the audio captured, from the samples written: it excludes the
    /// processing after Stop and includes the short tail captured after it.
    pub duration_ms: Option<u64>,
    /// A dictation shorter than MIN_DICTATION_MS: not saved, and not pasted.
    pub too_short: bool,
    pub history: HistoryOutcome,
}

fn engine_id(engine: ASREngine) -> &'static str {
    engine.id()
}

fn save_recording_warnings(path: &str, warnings: &[String]) -> Result<(), String> {
    use std::io::Write;
    let target = Path::new(path).with_extension("warnings.json");
    let temporary = target.with_extension(format!("tmp-{}", rand::random::<u64>()));
    let result = (|| {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "recording_path": path, "warnings": warnings,
        }))
        .map_err(|e| e.to_string())?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(&temporary, &target).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// What a stop needs to store its result.
struct Finishing<'a> {
    warnings: Vec<String>,
    kind: RecordingKind,
    mode: CaptureMode,
    speakers: Option<usize>,
    meeting_info: Option<crate::meeting_detector::MeetingInfo>,
    path: Option<&'a str>,
    active_engine: ASREngine,
    whisper_arc: &'a Arc<std::sync::Mutex<crate::whisper::WhisperManager>>,
    gguf: Option<&'a Arc<std::sync::Mutex<crate::gguf_asr::GgufAsrManager>>>,
    model_id: Option<String>,
    duration_ms: Option<u64>,
    started: std::time::Instant,
}

impl Finishing<'_> {
    /// Stores the result (a meeting in Meetings, a dictation in history) and
    /// only then deletes the temporary recording. A dictation that could not
    /// be stored keeps its recording, as does one whose final pass failed
    /// (`keep_recording`).
    fn conclude(self, transcript: String, keep_recording: bool) -> Result<RecordingOutcome, String> {
        let path = self.path;
        self.conclude_with(
            transcript,
            keep_recording,
            |text, engine, duration, processing, model| {
                super::history::record_dictation_with_audio(text, engine, duration, processing, model, path)
                    .map_err(String::from)
            },
        )
    }

    /// `conclude`, with the history store passed in (tests use a fake one).
    fn conclude_with(
        mut self,
        transcript: String,
        keep_recording: bool,
        save_dictation: impl FnOnce(&str, &str, Option<i64>, Option<i64>, Option<&str>) -> Result<i64, String>,
    ) -> Result<RecordingOutcome, String> {
        if !self.warnings.is_empty() {
            if let Some(path) = self.path {
                if let Err(error) = save_recording_warnings(path, &self.warnings) {
                    self.warnings
                        .push(format!("Could not store recording diagnostics: {error}"));
                }
            }
        }
        let too_short = self.kind == RecordingKind::Dictation && self.duration_ms.is_some_and(|d| d < MIN_DICTATION_MS);
        let (meeting_id, history) = match self.kind {
            RecordingKind::Meeting => {
                let id = process_and_save_meeting(RecordedMeeting {
                    in_person: self.mode == CaptureMode::InPerson,
                    speakers: self.speakers,
                    recording_path: self.path,
                    final_text: &transcript,
                    meeting_info: self.meeting_info,
                    active_engine: self.active_engine,
                    whisper_arc: self.whisper_arc,
                    gguf: self.gguf,
                    transcription_model: self.model_id.as_deref(),
                })?;
                (id, HistoryOutcome::Skipped)
            }
            RecordingKind::Dictation if too_short || transcript.trim().is_empty() => (None, HistoryOutcome::Skipped),
            RecordingKind::Dictation => {
                match save_dictation(
                    &transcript,
                    engine_id(self.active_engine),
                    self.duration_ms.map(|d| d as i64),
                    Some(self.started.elapsed().as_millis() as i64),
                    self.model_id.as_deref(),
                ) {
                    Ok(id) => (None, HistoryOutcome::Saved { id }),
                    Err(error) => {
                        log::warn!("[HISTORY] Could not save the dictation; keeping its recording: {error}");
                        let recording_path = self.path.map(str::to_string);
                        (None, HistoryOutcome::NotSaved { error, recording_path })
                    }
                }
            }
        };
        let keep = !self.warnings.is_empty()
            || matches!(history, HistoryOutcome::NotSaved { .. })
            || (keep_recording && self.kind == RecordingKind::Dictation);
        if !keep {
            if let Some(path) = self.path {
                let _ = std::fs::remove_file(path);
            }
        }
        Ok(RecordingOutcome {
            warnings: self.warnings,
            recording_path: if keep { self.path.map(str::to_string) } else { None },
            transcript,
            kind: self.kind,
            meeting_id,
            duration_ms: self.duration_ms,
            too_short,
            history,
        })
    }
}

// Until the database owns this copy, the original capture remains the one
// recovery file. Failed/cancelled processing must not orphan another full WAV.
struct UncommittedMeetingAudio(Option<std::path::PathBuf>);

impl Drop for UncommittedMeetingAudio {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// A stopped call recording and what to transcribe it with.
struct RecordedMeeting<'a> {
    in_person: bool,
    /// The number of people the user said were in the room.
    speakers: Option<usize>,
    recording_path: Option<&'a str>,
    /// The live preview's text, used when the final pass can't run.
    final_text: &'a str,
    /// None for a dual-channel recording with no detected meeting: it is saved
    /// under the "Direct Audio" label.
    meeting_info: Option<crate::meeting_detector::MeetingInfo>,
    active_engine: ASREngine,
    whisper_arc: &'a Arc<Mutex<crate::whisper::WhisperManager>>,
    gguf: Option<&'a Arc<Mutex<crate::gguf_asr::GgufAsrManager>>>,
    transcription_model: Option<&'a str>,
}

fn process_and_save_meeting(meeting: RecordedMeeting) -> Result<Option<i64>, String> {
    let meetings_dir = crate::commands::meetings::get_meetings_dir()?;
    let conn = crate::commands::meetings::open_connection()?;
    process_meeting_at(&meetings_dir, &conn, meeting)
}

fn process_meeting_at(
    meetings_dir: &Path,
    conn: &rusqlite::Connection,
    meeting: RecordedMeeting,
) -> Result<Option<i64>, String> {
    let RecordedMeeting {
        in_person,
        speakers,
        recording_path: last_recording_path,
        final_text,
        meeting_info,
        active_engine,
        whisper_arc,
        gguf,
        transcription_model,
    } = meeting;
    crate::meeting_job::check_current()?;
    let src_path_str = last_recording_path.ok_or("Meeting recording path is missing")?;
    let src_path = std::path::Path::new(src_path_str);
    if !src_path.exists() {
        return Err(format!("Meeting recording is missing: {}", src_path.display()));
    }

    let meeting_timestamp = chrono::Utc::now().timestamp_millis();
    let dest_filename = format!("meeting_{}_{:032x}.wav", meeting_timestamp, rand::random::<u128>());
    let dest_path = meetings_dir.join("audio").join(dest_filename);
    let mut uncommitted_audio = UncommittedMeetingAudio(Some(dest_path.clone()));

    // Recording the same call again soon after stopping continues that meeting:
    // join the kept recording and this one, and re-process the whole call.
    let call_key = crate::meeting_continuation::call_key(meeting_info.as_ref());
    let src_ms = wav_duration_ms(src_path);
    let mut continued = None;
    if let Some(p) = call_key
        .as_deref()
        .and_then(|k| crate::meeting_continuation::take_match(k, src_ms))
    {
        match crate::meeting_continuation::join_wavs(&p.wav, src_path, &dest_path) {
            Ok(()) => {
                log::info!(
                    "[MEETING] Continuing meeting #{} ({} ms + {} ms)",
                    p.meeting_id,
                    p.duration_ms,
                    src_ms
                );
                continued = Some(p);
            }
            Err(e) => log::warn!(
                "[WARN] Could not continue meeting #{}: {e}; saving a new one",
                p.meeting_id
            ),
        }
    }
    if continued.is_none() {
        if let Err(e) = std::fs::copy(src_path, &dest_path) {
            return Err(format!(
                "Failed to preserve meeting audio to {}: {}",
                dest_path.display(),
                e
            ));
        }
    }

    let snippets_dir = meetings_dir.join("snippets");
    let mut turn_transcriber = meeting_turn_transcriber(active_engine, whisper_arc, gguf);
    let per_turn = turn_transcriber.is_some();
    let mut turns = crate::diarization::diarize_meeting_recording_with_hint(
        &dest_path,
        final_text,
        &snippets_dir,
        meeting_timestamp,
        turn_transcriber
            .as_mut()
            .map(|t| t.as_mut() as crate::diarization::TurnTranscriber<'_>),
        in_person,
        speakers.filter(|_| in_person),
    )
    .map_err(|e| {
        format!(
            "Meeting processing is incomplete ({e}); stereo recording retained at {}",
            src_path.display()
        )
    })?;
    // With per-turn transcription the turns are the complete record (the live
    // transcript can have gaps where its queue overflowed), so save their text.
    let turns_text = turns
        .iter()
        .map(|t| t.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    // A continued meeting: names from the first part carry over, and without
    // per-turn text the transcripts of both parts are joined.
    let joined_text;
    let final_text: &str = match &continued {
        Some(p) => {
            crate::meeting_continuation::carry_names(
                &mut turns,
                &crate::commands::meetings::stored_turns(conn, p.meeting_id),
                p.duration_ms,
            );
            let old_text: String = conn
                .query_row(
                    "SELECT transcript_raw FROM meetings WHERE id = ?1",
                    [p.meeting_id],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            joined_text = if per_turn && !turns_text.is_empty() {
                turns_text.clone()
            } else {
                format!("{} {}", old_text.trim(), final_text.trim()).trim().to_string()
            };
            &joined_text
        }
        None if per_turn && !turns_text.is_empty() => &turns_text,
        None => final_text,
    };
    let duration_ms = if let Ok(reader) = hound::WavReader::open(&dest_path) {
        let spec = reader.spec();
        let total_samples = reader.duration();
        ((total_samples as f64 / spec.sample_rate as f64) * 1000.0) as i64
    } else {
        turns.last().map(|t| t.end_ms as i64).unwrap_or(1000)
    };

    // The raw recording was last written as the call ended; the copy was made just now.
    let started_at = crate::commands::meetings::recording_started(src_path, duration_ms);
    let started: chrono::DateTime<chrono::Local> = started_at.into();
    let (title, platform, app_name, url) = if let Some(info) = meeting_info {
        let title =
            crate::meeting_summary::saved_meeting_title(&info.title, &info.platform, &info.app_name, &turns, started);
        (title, info.platform, info.app_name, info.url)
    } else if in_person {
        (
            format!("In-person meeting on {}", started.format("%b %-d, %Y")),
            IN_PERSON_PLATFORM.to_string(),
            "Taurscribe".to_string(),
            String::new(),
        )
    } else {
        (
            format!("Meeting on {}", started.format("%b %-d, %Y")),
            "Direct Audio".to_string(),
            "Taurscribe".to_string(),
            String::new(),
        )
    };

    if let Some(cancel) = crate::meeting_job::current_cancel() {
        crate::meeting_job::finish(&cancel)?;
    }
    let saved = match &continued {
        Some(p) => crate::commands::meetings::replace_meeting_content(
            conn,
            p.meeting_id,
            duration_ms,
            Some(&dest_path.to_string_lossy()),
            final_text,
            &turns,
        )
        .map(|()| p.meeting_id),
        None => crate::commands::meetings::insert_meeting(
            conn,
            &crate::commands::meetings::NewMeeting {
                title: &title,
                platform: &platform,
                app_name: &app_name,
                url: &url,
                duration_ms,
                audio_path: Some(&dest_path.to_string_lossy()),
                transcript_raw: final_text,
                turns: &turns,
                started_at: Some(started_at),
                ..Default::default()
            },
        ),
    };
    match saved {
        Ok(id) => {
            uncommitted_audio.0 = None;
            crate::recording_recovery::clear_recording_open(src_path);
            crate::commands::meetings::save_transcription_model(conn, id, transcription_model)?;
            // Keep the full stereo recording for a while so recording this call
            // again continues this meeting (before the WAV is swapped for playback).
            if let Some(key) = call_key.as_deref() {
                crate::meeting_continuation::remember(id, key, &dest_path, duration_ms.max(0) as u64);
            }
            // The meeting points at the WAV until the compressed copy is fully
            // written and the path update succeeds.
            if let Err(e) = crate::commands::meetings::convert_meeting_audio(conn, id, &dest_path) {
                log::warn!("[WARN] Keeping raw meeting WAV for playback: {}", e);
            }
            log::info!(
                "[MEETING] Successfully persisted meeting #{}: '{}' (duration: {}ms, {} turns)",
                id,
                title,
                duration_ms,
                turns.len()
            );
            Ok(Some(id))
        }
        Err(e) => Err(format!(
            "Could not save meeting; recording retained at {}: {}",
            src_path.display(),
            e
        )),
    }
}

/// macOS fix: Extracted the heavy blocking core of stop_recording into a
/// separate function so it can be dispatched via spawn_blocking. This keeps
/// the macOS AppKit main thread free during thread joins, VAD processing,
/// and Whisper inference which would otherwise freeze the window.
fn session_vocabulary(state: &AudioState) -> (Vec<String>, bool) {
    let (mut words, bias) = crate::context::load_custom_vocabulary_from_settings();
    words.extend(
        state
            .session_vocabulary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned(),
    );
    words.sort();
    words.dedup();
    (words, bias)
}

struct RecordedMeetingProcessing {
    queued: Option<crate::meeting_job::QueuedMeetingJob>,
    active: Option<crate::meeting_job::MeetingJob>,
    payload: serde_json::Value,
}
impl RecordedMeetingProcessing {
    fn start(&mut self, app: &AppHandle) -> Result<(), String> {
        super::meeting_import::remember_queued_recording(self.payload.clone());
        let _ = app.emit(crate::events::MEETING_PROCESSING_QUEUED, self.payload.clone());
        self.active = Some(self.queued.take().ok_or("Meeting job already started")?.wait()?);
        super::meeting_import::remember_meeting_processing(self.payload.clone());
        let _ = app.emit(crate::events::MEETING_PROCESSING_STARTED, self.payload.clone());
        Ok(())
    }
}

/// What `stop_recording_blocking` finishes: the closed capture and everything
/// needed to transcribe, save and (for a meeting) process it.
struct StopRequest {
    recording: crate::audio::RecordingHandle,
    active_engine: ASREngine,
    session_transcript: Arc<std::sync::Mutex<String>>,
    last_recording_path: Option<String>,
    whisper_arc: Arc<std::sync::Mutex<crate::whisper::WhisperManager>>,
    gguf: Option<Arc<std::sync::Mutex<crate::gguf_asr::GgufAsrManager>>>,
    vad_arc: Arc<std::sync::Mutex<crate::vad::VADManager>>,
    kind: RecordingKind,
    meeting_info: Option<crate::meeting_detector::MeetingInfo>,
    model_id: Option<String>,
    started: std::time::Instant,
    app: AppHandle,
    vocabulary: (Vec<String>, bool),
}

fn stop_recording_blocking(
    request: StopRequest,
    (transition, final_passes): (
        &mut Option<crate::state::RecordingTransitionGuard>,
        &Arc<std::sync::atomic::AtomicUsize>,
    ),
    meeting_processing: &mut Option<RecordedMeetingProcessing>,
) -> Result<RecordingOutcome, String> {
    let StopRequest {
        recording,
        active_engine,
        session_transcript,
        last_recording_path,
        whisper_arc,
        gguf,
        vad_arc,
        kind,
        meeting_info,
        model_id,
        started,
        app,
        vocabulary,
    } = request;
    // Brief tail capture for OS audio scheduling; silence padding in the
    // transcriber thread handles the actual word-boundary safety margin.
    let capture_loss = recording.capture_loss.clone();
    let mode = recording.mode;
    let speakers = recording.speakers;
    log_stop_step(started, "stop accepted");
    let (teardown, mut tail) = close_recording(recording, 80);
    log_stop_step(started, "microphone closed");
    if mode.is_meeting() {
        crate::meeting_live::end(&app);
    }
    // Auto-record on Discord waited for someone else to talk and nobody did:
    // there is nothing to keep (meeting_wait.rs).
    let nobody_joined = crate::meeting_wait::finish();
    crate::meeting_wait::emit(&app);
    if nobody_joined && mode.is_meeting() {
        log::info!("[MEETING] Nobody else talked on the call; nothing saved");
        if let Some(path) = last_recording_path.as_deref() {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(format!("{path}.open"));
        }
        return Ok(RecordingOutcome {
            warnings: vec!["Nobody else talked on the call, so nothing was saved.".into()],
            recording_path: None,
            transcript: String::new(),
            kind,
            meeting_id: None,
            duration_ms: None,
            too_short: false,
            history: HistoryOutcome::Skipped,
        });
    }
    // The microphone is closed and the live transcriber has stopped: a
    // dictation's remaining work only reads its own WAV and text, so the next
    // dictation may start while it finishes.
    let session_transcript = Arc::new(std::sync::Mutex::new(session_transcript.lock_or_recover().clone()));
    // Live text stands in for the final pass only when that pass can't run; it
    // then needs the tail the preview hadn't reached.
    let mut complete_live_text = || {
        if let Some(flush) = tail.take() {
            flush(&session_transcript);
        }
    };
    let _final_pass = transition.take().map(|t| t.into_final_pass(final_passes));
    if let Some(processing) = meeting_processing {
        processing.start(&app)?;
    }
    let mut finishing = Finishing {
        warnings: capture_loss.warnings(),
        kind,
        mode,
        speakers,
        meeting_info,
        path: last_recording_path.as_deref(),
        active_engine,
        whisper_arc: &whisper_arc,
        gguf: gguf.as_ref(),
        model_id,
        duration_ms: last_recording_path
            .as_deref()
            .and_then(|p| wav_duration(std::path::Path::new(p))),
        started,
    };
    if let Err(write_error) = teardown {
        finishing.warnings.push(write_error.clone());
        // The WAV is incomplete (e.g. a full disk), but the live transcriber
        // already has the text: keep it rather than losing the dictation.
        complete_live_text();
        let live = session_transcript.lock_or_recover().clone();
        if live.trim().is_empty() {
            return Err(write_error);
        }
        log::error!("[ERROR] {write_error}; using the live transcript");
        let (custom_vocab, _) = vocabulary.clone();
        let text = crate::context::apply_custom_vocabulary_casing(&clean_transcript(&live), &custom_vocab);
        // A meeting is saved from the partial WAV where possible. Its text lives
        // only in the meeting, so a failed save is an error (the WAV is kept),
        // never reported as saved.
        return finishing
            .conclude(text, true)
            .map_err(|e| format!("{write_error}; the meeting could not be saved: {e}"));
    }

    // Every dictation engine must admit speech from the original saved capture.
    // In particular, Granite/Qwen's final pass and Whisper's no-segment fallback
    // must never turn a quiet recording into a guessed phrase or reuse live text.
    if kind == RecordingKind::Dictation {
        if let Some(path) = last_recording_path.as_deref() {
            if !dictation_recording_has_speech(path)? {
                log::info!("[DICTATION] No sustained speech; skipping inference, history and paste");
                return finishing.conclude(String::new(), false);
            }
            log_stop_step(started, "speech check");
        }
    }

    // Ensure final inference pass runs on P-cores with elevated priority on Windows
    crate::platform_tuning::apply_thread_performance_affinity();

    // Final dictation text must not inherit word cuts from the live preview.
    // Qwen3's fixed 15 s preview chunks can split a word even without queue loss.
    if matches!(active_engine, ASREngine::Granite | ASREngine::Parakeet)
        || (active_engine == ASREngine::Qwen3 && kind == RecordingKind::Dictation)
    {
        match (gguf.as_ref(), last_recording_path.as_ref()) {
            (Some(granite), Some(path)) => {
                let cancel = if kind == RecordingKind::Meeting {
                    crate::meeting_job::current_cancel()
                } else {
                    None
                };
                if let Some(cancel) = &cancel {
                    crate::meeting_job::check(cancel)?;
                }
                match load_recording_for_final_pass(path)
                    .inspect(|_| log_stop_step(started, "recording read"))
                    .and_then(|audio| transcribe_final_pass(granite, audio, active_engine, cancel.as_ref()))
                {
                    Ok(raw_text) => {
                        log_stop_step(started, "final transcription");
                        let cleaned = clean_transcript(&raw_text);
                        let (custom_vocab, _) = vocabulary.clone();
                        let final_text = crate::context::apply_custom_vocabulary_casing(&cleaned, &custom_vocab);
                        log::info!(
                            "[FINAL_TRANSCRIPT] ({} final)\n{}",
                            engine_label(active_engine),
                            crate::log_file::spoken(&final_text)
                        );
                        let outcome = finishing.conclude(final_text, false);
                        log_stop_step(started, "saved to history");
                        return outcome;
                    }
                    Err(e) => {
                        if let Some(cancel) = &cancel {
                            crate::meeting_job::check(cancel)?;
                        }
                        finishing
                            .warnings
                            .push(format!("Final transcription failed; live text may be incomplete: {e}"));
                        log::error!("[ERROR] Final pass failed; using the live transcript: {e}");
                    }
                }
            }
            _ => {
                finishing.warnings.push("Final transcription could not run because the saved recording or model is unavailable; live text may be incomplete.".into());
                log::error!("[ERROR] Final pass skipped: no saved recording or model");
            }
        }
    }

    // Engines that transcribe while recording (their tail is flushed into the
    // session transcript at teardown) need no final pass. The final pass below is
    // Whisper's: running it for Qwen3 failed with "Whisper context not initialized".
    if matches!(
        active_engine,
        ASREngine::Granite | ASREngine::Qwen3 | ASREngine::Parakeet
    ) {
        complete_live_text();
        let engine_name = engine_label(active_engine);
        log::info!(
            "[PROCESSING] Skipping final pass ({} streaming is sufficient)",
            engine_name
        );
        let transcript = session_transcript.lock_or_recover().clone();
        let (custom_vocab, _) = vocabulary.clone();
        let final_text = if transcript.trim().is_empty() {
            String::new()
        } else {
            let cleaned = clean_transcript(&transcript);
            crate::context::apply_custom_vocabulary_casing(&cleaned, &custom_vocab)
        };
        log::info!("[FINAL_TRANSCRIPT] (Raw)\n{}", crate::log_file::spoken(&final_text));
        return finishing.conclude(final_text, false);
    }

    if let Some(path) = last_recording_path.as_deref() {
        log::info!(
            "[PROCESSING] Running final high-quality transcription with VAD on: {}",
            path
        );

        // Build dynamic decoder prompt combining user custom vocabulary and active window context
        let (custom_vocab, context_bias_enabled) = vocabulary.clone();
        // The window title needs the Accessibility API on macOS, which must be
        // called on the main thread; this runs on a worker thread.
        let active_window = if context_bias_enabled {
            crate::context::active_window_title(&app)
        } else {
            None
        };
        let prompt = crate::context::build_dynamic_prompt(&custom_vocab, active_window.as_deref());
        if let Some(ref p) = prompt {
            log::info!("[CONTEXT] Dynamic decoder prompt ({} chars): \"{}\"", p.len(), p);
        }

        let cancel = if kind == RecordingKind::Meeting {
            crate::meeting_job::current_cancel()
        } else {
            None
        };
        // A dictation decodes one greedy path, as macOS always has: beam search
        // gave the same text on the speech fixtures and was ~120 ms slower on a
        // laptop GPU. Meetings keep beam search.
        let decoding = if kind == RecordingKind::Dictation {
            crate::whisper::Decoding::Fast
        } else {
            crate::whisper::Decoding::Accurate
        };
        let result = whisper_final_pass(&whisper_arc, &vad_arc, path, prompt.as_deref(), cancel, decoding);

        match result {
            Ok(raw_text) => {
                log::info!("[FINAL_TRANSCRIPT] (Raw)\n{}", crate::log_file::spoken(&raw_text));
                let cleaned = clean_transcript(&raw_text);
                let final_text = crate::context::apply_custom_vocabulary_casing(&cleaned, &custom_vocab);
                finishing.conclude(final_text, false)
            }
            Err(e) => {
                if kind == RecordingKind::Meeting {
                    crate::meeting_job::check_current()?;
                }
                finishing
                    .warnings
                    .push(format!("Final transcription failed; live text may be incomplete: {e}"));
                log::error!("[ERROR] Final transcription failed: {}", e);
                complete_live_text();
                let live = session_transcript.lock_or_recover().clone();
                if live.trim().is_empty() {
                    return Err(format!("Final transcription failed: {e}; recording retained at {path}"));
                }
                let fallback = clean_transcript(&live);
                let (custom_vocab, _) = vocabulary.clone();
                let fallback = crate::context::apply_custom_vocabulary_casing(&fallback, &custom_vocab);
                // The final pass failed: a dictation keeps its audio.
                finishing.conclude(fallback, true)
            }
        }
    } else {
        Err("The recording file is missing".to_string())
    }
}

fn meeting_finished_payload(outcome: &Result<RecordingOutcome, String>) -> serde_json::Value {
    match outcome {
        Ok(outcome) => {
            let warning = if outcome.warnings.is_empty() {
                None
            } else if outcome.meeting_id.is_none() && outcome.recording_path.is_none() {
                // Nothing was kept on purpose (nobody else talked): say why, plainly.
                Some(outcome.warnings.join(" "))
            } else {
                let recovery = outcome
                    .recording_path
                    .as_ref()
                    .map(|path| format!(" Recording retained at {path}."))
                    .unwrap_or_default();
                Some(format!(
                    "Meeting saved with incomplete audio: {}{recovery}",
                    outcome.warnings.join(" ")
                ))
            };
            serde_json::json!({ "meeting_id": outcome.meeting_id, "error": warning })
        }
        Err(message) => serde_json::json!({ "meeting_id": null, "error": message }),
    }
}

/// COMMAND: STOP RECORDING
///
/// On macOS this must be async because Tauri 2 runs synchronous commands on the
/// main (AppKit) thread — blocking it with thread joins + Whisper inference
/// freezes the entire window. Async commands are dispatched to the tokio runtime
/// instead, keeping the UI responsive.
///
/// On Windows/Linux synchronous commands already run on a thread pool so the
/// original blocking behaviour is fine, but async is harmless there too.
#[tauri::command]
pub async fn stop_recording(
    state: State<'_, AudioState>,
    app: AppHandle,
) -> Result<CommandResult<RecordingOutcome>, String> {
    let started = std::time::Instant::now();
    let recording_transition = state.begin_recording_session_transition()?;
    let final_passes = state.final_passes.clone();
    let model_operation = Arc::new(state.begin_model_operation()?);
    // --- Quick state access (non-blocking, just mutex snapshots) ---
    state.recording_paused.store(false, Ordering::Relaxed);

    let Some(recording) = state.recording_handle.lock_or_recover().take() else {
        return Ok(CommandResult::err("not_recording", "Not recording"));
    };
    let file_priority = state.recording_file_priority.lock_or_recover().take();
    let continuation_claim = crate::meeting_continuation::detach_recording_claim();
    emit_recording_state(&app, &state);

    let active_engine = *state.active_engine.lock_or_recover();
    let session_transcript = state.session_transcript.clone();
    let last_recording_path = state.last_recording_path.lock_or_recover().clone();
    let whisper_arc = state.whisper.clone();
    let gguf = state.gguf_manager(active_engine);
    let vad_arc = state.vad.clone();

    let mode = recording.mode;
    let active_meeting = meeting_for_saving(
        state.recording_meeting.lock_or_recover().take(),
        state.meeting_detector.get_status().active_meetings.into_iter().next(),
        mode.is_dual_channel(),
    );
    // A call recording is a meeting recording even when no meeting app was
    // detected: it is saved to the meetings area (as "Direct Audio") instead of
    // being treated as dictation. So is an in-person one (as "In person").
    let kind = if mode.is_meeting() {
        RecordingKind::Meeting
    } else {
        RecordingKind::Dictation
    };
    let is_meeting = kind == RecordingKind::Meeting;
    let model_id = match active_engine {
        ASREngine::Whisper => state.whisper_snapshot().model,
        other => state.gguf_snapshot(other).and_then(|s| s.model_id),
    };
    // A meeting is transcribed again in full once it ends. When live preview
    // ran on a small Whisper model and Granite is installed, that pass uses
    // Granite; the preview's model keeps serving dictation.
    // The user can pick the meeting model in Settings → Meetings.
    let meeting_upgrade = if is_meeting {
        let gguf_ids = |engine: ASREngine| -> Vec<String> {
            state
                .gguf_manager(engine)
                .and_then(|g| g.try_lock().ok().and_then(|g| g.list_available_models().ok()))
                .map(|models| models.into_iter().map(|m| m.id).collect())
                .unwrap_or_default()
        };
        let granite_installed = gguf_ids(ASREngine::Granite);
        let chosen = meeting_model_setting();
        let installed: Vec<String> = if chosen.is_some() {
            let mut all = granite_installed.clone();
            all.extend(gguf_ids(ASREngine::Qwen3));
            all.extend(gguf_ids(ASREngine::Parakeet));
            all.extend(
                crate::whisper::WhisperManager::list_available_models()
                    .map(|m| m.into_iter().map(|m| m.id).collect::<Vec<_>>())
                    .unwrap_or_default(),
            );
            all
        } else {
            Vec::new()
        };
        meeting_model_for(
            active_engine,
            model_id.as_deref(),
            chosen.as_deref(),
            &installed,
            &granite_installed,
        )
    } else {
        None
    };
    let (active_engine, gguf, model_id) = match &meeting_upgrade {
        Some((engine, id)) => (*engine, state.gguf_manager(*engine), Some(id.clone())),
        None => (active_engine, gguf, model_id),
    };
    let meeting_engine = meeting_upgrade.as_ref().map(|(engine, _)| *engine);
    let preview_engine = *state.active_engine.lock_or_recover();
    let preview_gguf = state.gguf_manager(preview_engine);
    let preview_model = match preview_engine {
        ASREngine::Whisper => state.whisper_snapshot().model,
        other => state.gguf_snapshot(other).and_then(|s| s.model_id),
    };

    let mut meeting_processing = None;
    // Transcription + diarization can take a while; let the meetings view show it.
    if is_meeting {
        let mut payload = match active_meeting.as_ref() {
            Some(m) => {
                serde_json::json!({ "title": m.title, "platform": m.platform, "app_name": m.app_name })
            }
            None if mode == CaptureMode::InPerson => {
                serde_json::json!({ "title": "In-person meeting", "platform": IN_PERSON_PLATFORM, "app_name": "Taurscribe" })
            }
            None => {
                serde_json::json!({ "title": "Direct Audio recording", "platform": "Direct Audio", "app_name": "Taurscribe" })
            }
        };
        let queued = crate::meeting_job::QueuedMeetingJob::enqueue();
        payload["job_id"] = serde_json::json!(queued.id);
        meeting_processing = Some(RecordedMeetingProcessing {
            queued: Some(queued),
            active: None,
            payload,
        });
    }

    // --- Heavy work: dispatched off the main thread via spawn_blocking so the
    //     macOS AppKit event loop stays responsive (thread joins, VAD, Whisper). ---
    let app_for_final = app.clone();
    let vocabulary = session_vocabulary(&state);
    let worker_operation = model_operation.clone();
    let task = crate::memory::spawn_inference_worker(move || {
        let _operation = worker_operation;
        let _continuation_claim = continuation_claim;
        // Capture teardown hands over to a background final-pass guard for both modes.
        let mut transition = Some(recording_transition);
        // A stopped meeting is background work now: its transcription waits
        // for dictations (asr_priority::meeting_chunk), so it must not also
        // hold the reservation of a live recording.
        let _file_priority = file_priority.filter(|_| meeting_processing.is_none());
        let mut meeting_processing = meeting_processing;
        let processing_id = meeting_processing
            .as_ref()
            .and_then(|p| p.payload["job_id"].as_str())
            .map(str::to_owned);
        let bookmark_path = last_recording_path.clone();
        // Load the meeting's model; if it can't load, the preview's model does the pass.
        let restore_whisper = whisper_arc.clone();
        let restore_gguf = preview_gguf.clone();
        let restore_model = preview_model.clone();
        let mut swapped_preview_model = false;
        let (active_engine, gguf, model_id) = match &meeting_upgrade {
            Some((engine, id)) => {
                match super::meeting_import::load_import_engine(*engine, &whisper_arc, gguf.as_ref(), Some(id), false) {
                    Ok(()) => {
                        // Same engine as the preview, so the preview's model was replaced.
                        swapped_preview_model = *engine == preview_engine;
                        (active_engine, gguf, model_id)
                    }
                    Err(error) => {
                        log::warn!(
                            "[MEETING] Could not load {id} for the meeting; using {}: {error}",
                            preview_model.as_deref().unwrap_or("the active model")
                        );
                        (preview_engine, preview_gguf, preview_model)
                    }
                }
            }
            None => (active_engine, gguf, model_id),
        };
        let mut result = stop_recording_blocking(
            StopRequest {
                recording,
                active_engine,
                session_transcript,
                last_recording_path,
                whisper_arc,
                gguf,
                vad_arc,
                kind,
                meeting_info: active_meeting,
                model_id,
                started,
                app: app_for_final.clone(),
                vocabulary,
            },
            (&mut transition, &final_passes),
            &mut meeting_processing,
        );
        if let (Ok(outcome), Some(path)) = (&mut result, bookmark_path.as_deref()) {
            if let Some(id) = outcome.meeting_id {
                if let Err(error) = super::meetings::open_connection().and_then(|conn| {
                    super::library::attach_recording_bookmarks(&conn, path, id, outcome.duration_ms.unwrap_or(0) as i64)
                }) {
                    log::warn!("[BOOKMARKS] Could not attach recording marks: {error}");
                    outcome.warnings.push(format!(
                        "The meeting was saved, but its bookmarks could not be attached: {error}"
                    ));
                }
            }
        }
        // Publish from the worker even when its command future was cancelled.
        if is_meeting {
            let id = processing_id.as_deref().unwrap_or_default();
            super::meeting_import::finish_recorded_meeting_processing(id, result.as_ref().err().map(String::as_str));
            let mut finished = meeting_finished_payload(&result);
            finished["job_id"] = serde_json::json!(id);
            let _ = app_for_final.emit(crate::events::MEETING_PROCESSING_FINISHED, finished);
            if let Ok(outcome) = &result {
                if let Some(meeting_id) = outcome.meeting_id {
                    let _ = app_for_final.emit(
                        crate::events::MEETING_PROCESSING_COMPLETE,
                        serde_json::json!({
                            "meeting_id": meeting_id, "transcript": outcome.transcript,
                        }),
                    );
                }
            }
        }
        // Put the dictation model back once the meeting is saved.
        if swapped_preview_model {
            if let Err(error) = super::meeting_import::load_import_engine(
                preview_engine,
                &restore_whisper,
                restore_gguf.as_ref(),
                restore_model.as_deref(),
                false,
            ) {
                log::warn!("[MEETING] Could not reload the dictation model: {error}");
            }
        }
        result
    })
    .await;
    let outcome = task.unwrap_or_else(|e| Err(format!("stop_recording task failed: {}", e)));
    log_stop_step(started, "returned to the app");

    state.touch_activity();
    drop(model_operation);
    // An engine loaded only for this meeting's pass isn't kept in memory beside
    // the dictation model, unless dictation now uses that engine itself.
    if let Some(engine) = meeting_engine.filter(|engine| *engine != *state.active_engine.lock_or_recover()) {
        match engine {
            ASREngine::Whisper => {
                if let Ok(mut whisper) = state.whisper.lock() {
                    whisper.unload();
                }
            }
            other => {
                if let Some(Ok(mut gguf)) = state.gguf_manager(other).as_ref().map(|g| g.lock()) {
                    gguf.unload();
                }
            }
        }
        crate::tray::reconcile_model_loaded_tray(&app, &state);
    }

    // If configured to unload immediately after each transcription, free VRAM
    // now, unless the next dictation is already recording with it.
    if state.auto_unload_seconds.load(Ordering::Relaxed) == 1 && state.recording_handle.lock_or_recover().is_none() {
        if let Ok(unloaded) = state.unload_all_loaded_asr() {
            if !unloaded.is_empty() {
                crate::memory::trim_process_memory();
                crate::tray::reconcile_model_loaded_tray(&app, &state);
                let _ = app.emit(crate::events::MODEL_UNLOADED, ());
                let _ = app.emit(
                    crate::events::MODEL_AUTO_UNLOADED,
                    serde_json::json!({
                        "timeout_seconds": 1,
                        "unloaded_engines": unloaded,
                    }),
                );
                let _ = crate::tray::update_tray_icon(&app, crate::types::AppState::Ready);
            }
        }
    }

    match outcome {
        Ok(outcome) => Ok(CommandResult::ok(outcome)),
        Err(message) => Ok(CommandResult::err("recording_stop_failed", message)),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod final_pass_cancellation_tests;

#[cfg(test)]
mod recording_model_tests;

#[cfg(test)]
mod native_final_pass_tests;

#[cfg(test)]
mod dictation_silence_tests;

#[cfg(test)]
mod dictation_latency_probe;

#[cfg(test)]
mod meeting_yield_tests;

#[cfg(test)]
mod writer_limit_tests;
