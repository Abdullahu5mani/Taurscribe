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

use crate::audio::{CaptureLoss, CaptureMode, MicStream, RecordingHandle, TailFlush};
use crate::audio_preprocess;
use crate::denoise::Denoiser;
use crate::state::AudioState;
use crate::types::{ASREngine, CommandResult};
use crate::utils::{clean_transcript, get_recordings_dir, strip_whitelisted_sound_captions};

#[path = "../capture_plan.rs"]
pub(crate) mod capture_plan;

pub(crate) use capture_plan::meeting_turn_transcriber;
pub use capture_plan::IN_PERSON_PLATFORM;

/// The GGUF final pass transcribes the saved recording in one go up to this
/// length, and in overlapping windows beyond it.
const FINAL_PASS_FULL_MAX_SAMPLES: usize = 16_000 * 240; // 4 minutes
const FINAL_PASS_CHUNK_SAMPLES: usize = 16_000 * 180; // 3 minutes
const FINAL_PASS_OVERLAP_SAMPLES: usize = 16_000 * 2;

/// Live chunk length for each engine. Granite and Cohere cut at pauses instead
/// (`live_chunks`); for them this is the longest piece, which bounds the buffer.
fn live_chunk_samples(engine: ASREngine, sample_rate: u32) -> usize {
    match engine {
        ASREngine::Whisper => (sample_rate * 6) as usize,
        ASREngine::Granite | ASREngine::Cohere => crate::live_chunks::MAX_PIECE_SECS * sample_rate as usize,
    }
}

/// Whether live text cuts at pauses (`live_chunks`) rather than every
/// `live_chunk_samples`.
fn cuts_at_pauses(engine: ASREngine) -> bool {
    matches!(engine, ASREngine::Granite | ASREngine::Cohere)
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

    if overlap == 0 && base.trim_end().ends_with(is_unspaced) && next.starts_with(is_unspaced) {
        append_unspaced(base, next);
        return;
    }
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

/// A character of a script written without spaces between words (Chinese,
/// Japanese, Thai, Lao, Khmer, Burmese), its punctuation included.
fn is_unspaced(c: char) -> bool {
    matches!(u32::from(c),
        0x0E00..=0x0EFF | 0x1000..=0x109F | 0x1780..=0x17FF | 0x3000..=0x30FF | 0x31F0..=0x31FF
        | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF01..=0xFF9F | 0x20000..=0x3FFFF)
}

/// Joins two windows written without spaces: there are no words to compare, so
/// the characters are, and nothing goes between them. The windows share a
/// couple of seconds, up to about 40 characters. As in `seam_overlap`, a piece
/// of a character's word may be cut off at either edge, and then more has to match.
fn append_unspaced(base: &mut String, next: &str) {
    const LONGEST: usize = 40;
    // Letters only: (where it ends in `base`, where it starts in `next`).
    let letters =
        |text: &str| -> Vec<(usize, char)> { text.char_indices().filter(|(_, c)| c.is_alphanumeric()).collect() };
    let (ours, theirs) = (letters(base), letters(next));
    let same = |base_end: usize, next_start: usize, n: usize| {
        ours[base_end - n..base_end]
            .iter()
            .zip(&theirs[next_start..next_start + n])
            .all(|(a, b)| a.1 == b.1)
    };
    let mut best = (0, 0, 0);
    for base_cut in 0..=2usize.min(ours.len()) {
        for next_skip in 0..=2usize.min(theirs.len()) {
            let base_end = ours.len() - base_cut;
            let max = base_end.min(theirs.len() - next_skip).min(LONGEST);
            let min = if base_cut + next_skip > 0 { 4 } else { 2 };
            if let Some(n) = (min..=max).rev().find(|&n| same(base_end, next_skip, n)) {
                if n > best.2 {
                    best = (base_cut, next_skip, n);
                }
            }
        }
    }
    let (base_cut, next_skip, overlap) = best;
    if overlap == 0 {
        base.truncate(base.trim_end().len());
        base.push_str(next);
        return;
    }
    // The shared part is taken from the later window: its punctuation heard
    // what comes after.
    base.truncate(ours[ours.len() - base_cut - overlap].0);
    base.push_str(&next[theirs[next_skip].0..]);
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

/// Transcribes a whole saved recording (Granite's and Cohere's final pass), in overlapping
/// windows when it is long, merging the words the windows share.
fn transcribe_final_pass(
    manager: &Arc<std::sync::Mutex<crate::gguf_asr::GgufAsrManager>>,
    audio: Vec<f32>,
    cancel: Option<&Arc<std::sync::atomic::AtomicBool>>,
) -> Result<String, String> {
    transcribe_final_pass_chunks(&audio, cancel.map(Arc::as_ref), |chunk| {
        // Locked per chunk: a meeting lets a dictation in between chunks.
        let _turn = capture_plan::meeting_turn(cancel)?;
        let mut manager = manager.lock().map_err(|_| "ASR lock poisoned".to_string())?;
        match cancel {
            Some(cancel) => manager.transcribe_chunk_cancellable(chunk, 16000, cancel),
            None => manager.transcribe_chunk(chunk, 16000, None),
        }
    })
}

/// The stretches of a saved recording that Whisper's final pass reads.
fn final_pass_speech(
    vad_arc: &Arc<std::sync::Mutex<crate::vad::VADManager>>,
    audio: &[f32],
    padding_ms: usize,
    threshold: f32,
) -> Result<Vec<(f32, f32)>, String> {
    vad_arc
        .lock_or_recover()
        .get_dictation_speech_timestamps(audio, padding_ms, threshold, threshold * 0.5)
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
    whisper_final_pass_with(
        whisper_arc,
        cancel.as_ref(),
        || {
            log::info!("[I/O] Loading audio file: {}", path);
            crate::audio_decode::decode_audio_mono_16k(Path::new(path))
        },
        |audio_data, padding, threshold| final_pass_speech(vad_arc, audio_data, padding, threshold),
        |whisper, chunk| {
            whisper
                .transcribe_full(chunk, prompt, cancel.clone(), decoding)
                .map(|result| result.text)
        },
    )
}

fn whisper_final_pass_with<W>(
    whisper_arc: &Arc<std::sync::Mutex<W>>,
    cancel: Option<&Arc<std::sync::atomic::AtomicBool>>,
    load_audio: impl FnOnce() -> Result<Vec<f32>, String>,
    find_speech: impl FnOnce(&[f32], usize, f32) -> Result<Vec<(f32, f32)>, String>,
    mut transcribe_chunk: impl FnMut(&mut W, &[f32]) -> Result<String, String>,
) -> Result<String, String> {
    if let Some(cancel) = cancel {
        crate::meeting_job::check(cancel.as_ref())?;
    }
    let mut audio_data = load_audio()?;

    // Pad 400ms of silence so trailing words aren't clipped by VAD or Whisper
    audio_data.extend(std::iter::repeat_n(0.0_f32, 16000 * 400 / 1000));

    // Universal preprocess on the saved 16 kHz WAV (same chain as file speech assembly).
    audio_preprocess::preprocess_assembled_speech_16k(&mut audio_data);

    log::info!("[PROCESSING] Applying VAD filtering for Whisper...");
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
    let timestamps = find_speech(&audio_data, vad_padding, vad_threshold)?;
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

    transcribe_final_pass_chunks(&clean, cancel.map(Arc::as_ref), |chunk| {
        let _turn = capture_plan::meeting_turn(cancel)?;
        let mut whisper = whisper_arc.lock_or_recover();
        transcribe_chunk(&mut whisper, chunk)
    })
}

fn transcribe_final_pass_chunks(
    audio: &[f32],
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut transcribe: impl FnMut(&[f32]) -> Result<String, String>,
) -> Result<String, String> {
    if let Some(cancel) = cancel {
        crate::meeting_job::check(cancel)?;
    }
    if audio.len() <= FINAL_PASS_FULL_MAX_SAMPLES {
        let text = transcribe(audio)?;
        if let Some(cancel) = cancel {
            crate::meeting_job::check(cancel)?;
        }
        return Ok(text);
    }

    let mut merged = String::new();
    for (start, end) in overlapping_audio_ranges(audio.len(), FINAL_PASS_CHUNK_SAMPLES) {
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
    let nuextract = tauri::async_runtime::spawn_blocking(|| {
        super::meeting_actions::yield_to_recording(std::time::Duration::from_secs(10))
    })
    .await;
    if matches!(nuextract, Ok(super::meeting_actions::Yield::StillRunning)) {
        return Ok(CommandResult::err(
            "action_items_busy",
            "Action items are still stopping; try again in a moment",
        ));
    }
    let _recording_transition = Arc::new(state.begin_recording_session_transition()?);
    // Resolved once and kept on the session. Stop asks this plan; it does not match the mode again.
    let mode = capture_mode(&state, audio_source.as_deref());
    let (model_operation, joined_load) = match state.begin_model_operation() {
        Ok(operation) => (operation, false),
        // A model is loading (the one restored at launch, say). A recording
        // that wants that same model shares the load and starts capturing now.
        Err(busy) => match joinable_load_request(engine.as_deref(), model_id.as_deref()) {
            Some((target_engine, id)) => {
                let join_state = (*state).clone();
                let joined = tauri::async_runtime::spawn_blocking(move || {
                    join_state.join_model_load(target_engine, &id, JOIN_LOAD_WAIT)
                })
                .await
                .map_err(|e| format!("Could not start the recording: {e}"))?;
                match joined {
                    Ok(crate::state::ModelLoadJoin::Joined(operation)) => (operation, true),
                    Ok(crate::state::ModelLoadJoin::Idle(operation)) => (operation, false),
                    Err(message) => return Ok(CommandResult::err("engine_loading", message)),
                }
            }
            None => return Err(busy),
        },
    };
    let _model_operation = Arc::new(model_operation);
    // Guard: reject if already recording (e.g. spam hotkey)
    if state.recording_handle.lock_or_recover().is_some() {
        crate::meeting_wait::clear_request();
        return Ok(CommandResult::err("already_recording", "Already recording"));
    }
    let mut file_priority = crate::asr_priority::shared().foreground();

    let plan = capture_plan::CapturePlan::resolve(mode, denoise, speakers);
    // A call's permission check asks macOS, which can wait.
    let admit_state = (*state).clone();
    let admit_app = app_handle.clone();
    let (file_priority, admitted) = tauri::async_runtime::spawn_blocking(move || {
        let admitted = plan.admit(
            &mut file_priority,
            &admit_state,
            &admit_app,
            profile_vocabulary.unwrap_or_default(),
        );
        (file_priority, admitted)
    })
    .await
    .map_err(|e| format!("Could not admit the recording: {e}"))?;
    if let Err(error) = admitted {
        release_meeting_start(&app_handle, plan.is_meeting());
        return Ok(match error {
            capture_plan::AdmitError::Rejected(result) => result,
            capture_plan::AdmitError::Failed(message) => command_for_start_error(message),
        });
    }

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
            if joined_load {
                // The model is loading under the load this recording joined:
                // its loader holds the engine's lock until the model is ready,
                // so the live transcriber queues behind it. Nothing loads here.
                *state.active_engine.lock_or_recover() = target_engine;
                let _ = app_handle.emit(
                    crate::events::RECORDING_MODEL_LOADING,
                    serde_json::json!({ "loading": true, "model_id": model_id }),
                );
            } else if let Some(id) = model_id.as_deref() {
                let model_in_use = state.final_pass_active() && load_would_replace_a_model(&state, target_engine, id);
                may_start_beside_final_pass(model_in_use, plan.is_meeting())?;
                let cpu = !use_gpu.unwrap_or(true);
                if model_in_use {
                    // A call can't wait or be said again: record it, with its live
                    // text from the model the earlier meeting is using. Its final
                    // transcript is made with its own model either way.
                    log::info!("[RECORDING] The previous meeting is using another model; live text uses it too");
                    *state.active_engine.lock_or_recover() = target_engine;
                } else if background_load.unwrap_or(false) && model_is_unloaded(&state, target_engine, id)? {
                    // Start listening now and load the model beside the recording:
                    // the live transcriber waits on the model's lock, the audio is
                    // already being written, and the final pass uses the whole file.
                    *state.active_engine.lock_or_recover() = target_engine;
                    // The loader reports back once it holds the model's lock; a
                    // running file chunk holds that lock for longer than the
                    // loader's start is given. New chunks already wait for us.
                    // Bounded: listening starts regardless (audit F6).
                    if !file_priority.wait_for_file_chunk_for(START_CHUNK_WAIT) {
                        log::info!("[RECORDING] A background chunk is still running; listening anyway");
                    }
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
            start_recording_blocking(app_handle.clone(), state.clone(), plan)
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
        release_meeting_start(&app_for_event, plan.is_meeting());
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
            Err(message) => command_for_start_error(message),
        })
        .map_err(|e| format!("start_recording task failed: {}", e))
}

/// How long a recording waits for a load that has not taken its engine's lock yet.
const JOIN_LOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The engine and model a recording may share an in-flight load of: only one
/// that names both. A meeting shares it like a dictation does: a call that
/// starts while the launch model loads must be recorded from its first second.
fn joinable_load_request(engine: Option<&str>, model_id: Option<&str>) -> Option<(ASREngine, String)> {
    let engine = parse_engine(engine?)?;
    let id = model_id?.trim();
    if id.is_empty() {
        return None;
    }
    // Settings name Whisper models by catalog id; loads use the list id.
    let id = match engine {
        ASREngine::Whisper => super::model_registry::whisper_list_id(id).unwrap_or_else(|| id.to_string()),
        _ => id.to_string(),
    };
    Some((engine, id))
}

fn command_for_start_error(message: String) -> CommandResult<String> {
    let lower = message.to_lowercase();
    let code = if lower.contains("microphone permission denied") {
        "mic_permission_denied"
    } else if lower.contains("system audio permission") || lower.contains("system audio recording permission") {
        "system_audio_permission_denied"
    } else if lower.contains("audio capture is unsupported") {
        "meeting_capture_unsupported"
    } else if lower.contains("no input device found") || lower.contains("no microphone found") {
        "no_input_device"
    } else if lower.contains("already recording") {
        "already_recording"
    } else {
        "recording_start_failed"
    };
    CommandResult::err(code, message)
}

fn parse_engine(name: &str) -> Option<ASREngine> {
    match name.to_ascii_lowercase().as_str() {
        "whisper" => Some(ASREngine::Whisper),
        "granite" => Some(ASREngine::Granite),
        // Qwen3-ASR and Parakeet were replaced by Cohere.
        "cohere2" | "qwen3" | "parakeet" => Some(ASREngine::Cohere),
        _ => None,
    }
}

/// True when `model_id` is not the model loaded for `engine`. Reads the status
/// snapshots, so it never waits on a load that is already running.
fn model_is_unloaded(state: &AudioState, engine: ASREngine, model_id: &str) -> Result<bool, String> {
    Ok(recording_model_needs_load(
        model_id,
        loaded_model(state, engine).as_deref(),
    ))
}

/// The model loaded in `engine`, from the status snapshots (never the engine lock).
fn loaded_model(state: &AudioState, engine: ASREngine) -> Option<String> {
    match engine {
        ASREngine::Whisper => state.whisper_snapshot().model,
        other => state
            .gguf_snapshot(other)
            .and_then(|s| if s.loaded { s.model_id } else { None }),
    }
}

/// While a stopped recording's final pass runs, a dictation may load its
/// model into an empty engine, but not replace another model there, which
/// that pass may be using. Refusing every load (audit F3) refused dictation
/// for the whole of a meeting's processing whenever its model was unloaded.
fn load_would_replace_a_model(state: &AudioState, engine: ASREngine, model_id: &str) -> bool {
    loaded_model(state, engine).is_some_and(|loaded| loaded != model_id)
}

/// Whether a recording may start while an earlier meeting is transcribed with
/// another model of its engine. A dictation is refused and can be said again;
/// a call can't, so it records with that model for its live text.
fn may_start_beside_final_pass(model_in_use: bool, is_meeting: bool) -> Result<(), String> {
    if model_in_use && !is_meeting {
        return Err("Use an already loaded speech model while the previous meeting is being transcribed".into());
    }
    Ok(())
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
    let loading_guard = crate::state::EngineLoadingGuard::acquire(state)?;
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
            let loading_guard = loading_guard;
            let result: Result<String, String> = (|| {
                log::info!("[INFO] Loading {engine:?} model '{model_id}' while recording");
                let unload_others = background_load_may_unload_other_engines(&state);
                match engine {
                    ASREngine::Whisper => {
                        let mut whisper = state.whisper.lock().map_err(|e| e.to_string())?;
                        let _ = locked_tx.send(());
                        if unload_others {
                            for other in [ASREngine::Granite, ASREngine::Cohere] {
                                if let Some(m) = state.gguf_manager(other) {
                                    m.lock().map_err(|e| e.to_string())?.unload();
                                }
                            }
                        }
                        whisper.initialize(Some(&model_id), force_cpu)
                    }
                    gguf => {
                        let target = state.gguf_manager(gguf).ok_or("unknown engine")?;
                        let mut target = target.lock().map_err(|e| e.to_string())?;
                        let _ = locked_tx.send(());
                        if unload_others {
                            state.whisper.lock().map_err(|e| e.to_string())?.unload();
                            for other in [ASREngine::Granite, ASREngine::Cohere]
                                .into_iter()
                                .filter(|e| *e != gguf)
                            {
                                if let Some(m) = state.gguf_manager(other) {
                                    m.lock().map_err(|e| e.to_string())?.unload();
                                }
                            }
                        }
                        target.initialize(Some(&model_id), force_cpu)
                    }
                }
            })();
            let _ = locked_tx.send(()); // never leave the starter waiting
            drop(loading_guard);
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
    // The live transcriber should find the loader holding the model; if a
    // background chunk still has the engine, record anyway: the audio is
    // kept, and the final pass reads the whole file once the model is in.
    if locked_rx.recv_timeout(std::time::Duration::from_secs(10)).is_err() {
        log::warn!("[RECORDING] The model loader is still waiting for the engine; recording anyway");
    }
    Ok(())
}

/// Other ASR engines may be unloaded during a background dictation load only
/// when no meeting final pass, meeting job, file job, or second shared model
/// operation can be using them.
pub(crate) fn background_load_may_unload_other_engines(state: &AudioState) -> bool {
    !state.final_pass_active()
        && crate::meeting_job::idle()
        && !crate::commands::file_transcription::file_job_active()
        && state.active_model_operations() <= 1
}

/// How long a start waits for a running background chunk before opening the microphone.
const START_CHUNK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// A microphone stream to open: the device and the configuration (with its
/// native sample format) picked by `select_input_device`.
pub(crate) struct MicConfig {
    pub(crate) device: cpal::Device,
    pub(crate) config: cpal::StreamConfig,
    pub(crate) sample_format: cpal::SampleFormat,
}

/// The same microphone, but one whose stream reports being unplugged. On a Mac
/// cpal watches for that only on a device taken from the list, never on "the
/// default input": a recording on it went on in silence with nobody told.
fn noticing_unplug(host: &cpal::Host, default: cpal::Device) -> cpal::Device {
    if !cfg!(target_os = "macos") {
        return default;
    }
    let (Ok(name), Ok(devices)) = (default.name(), host.devices()) else {
        return default;
    };
    let mut same = devices.filter(|d| d.name().is_ok_and(|n| n == name) && d.default_input_config().is_ok());
    match (same.next(), same.next()) {
        (Some(listed), None) => listed,
        // Two microphones share the name: only the system knows which is meant.
        _ => default,
    }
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

    // A Bluetooth default (AirPods) takes about a second to start and drops
    // its playback to call quality, so unless it was picked, use the built-in mic.
    if device_opt.is_none() {
        if let Some(name) = crate::mic_transport::built_in_instead_of_bluetooth() {
            device_opt = host
                .input_devices()
                .ok()
                .and_then(|mut iter| iter.find(|d| d.name().ok().as_deref() == Some(name.as_str())));
            if device_opt.is_some() {
                log::info!("[INFO] The default microphone is Bluetooth; using {name} instead (pick the headset in Settings to use it)");
            }
        }
    }

    if device_opt.is_none() {
        device_opt = host.default_input_device().map(|device| noticing_unplug(&host, device));
    }

    let mut device = device_opt.ok_or("No input device found. Check that a microphone is connected.")?;
    let mut device_name = device.name().unwrap_or_else(|_| "Unknown Device".to_string());
    // It gave nothing moments ago and another one was hearing the user.
    if let Some(working) = crate::mic_rescue::instead_of(&device_name) {
        let found = host
            .input_devices()
            .ok()
            .and_then(|mut iter| iter.find(|d| d.name().ok().as_deref() == Some(working.as_str())));
        if let Some(found) = found {
            log::info!("[MIC] '{device_name}' was silent last time; starting on '{working}'");
            device = found;
            device_name = working;
        }
    }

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
                microphone_denied()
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

/// VAD-gated transcription — shared logic for Whisper, Granite and Cohere.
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
            "[PROCESSING] Speech ({:.0}%) - {} transcribing {:.2}s chunk...",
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
                    "[TRANSCRIPT] \"{}\" (took {}ms)",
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
            "[VAD] Silence ({:.0}%) - Skipping {} chunk",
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
        // Cut on a whole frame, or a full stereo file can't be read back.
        let channels = usize::from(writer.spec().channels.max(1));
        let n = samples.len().min(room / channels * channels);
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
    /// Granite / Cohere manager (None for Whisper).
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
            // Lock the engine only for decode, not for the speech gate,
            // denoise and VAD (same as the final pass).
            let mut transcribe = |c: &[f32], sr| {
                let result = gguf.lock_or_recover().transcribe_chunk(c, sr, None);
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
            let mut transcribe = |c: &[f32], sr| {
                self.whisper
                    .lock_or_recover()
                    .transcribe_chunk(c, sr)
                    .map_err(|e| e.to_string())
            };
            vad_gated_transcribe(
                chunk,
                self.sample_rate,
                &self.vad,
                &mut transcribe,
                "Whisper",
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
        match crate::dictation_speech::has_speech(tail, self.sample_rate) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                log::warn!("[VAD] Preview speech check failed: {error}");
                return;
            }
        }
        let mut dg = self.denoiser.lock_or_recover();
        let pcm16 =
            audio_preprocess::preprocess_live_transcribe_chunk(tail, self.sample_rate, self.denoise, dg.as_mut());
        drop(dg);
        let mut wm = self.whisper.lock_or_recover();
        if let Ok(text) = wm.transcribe_chunk(&pcm16, 16000) {
            let text = strip_whitelisted_sound_captions(&text);
            if !text.trim().is_empty() {
                log::info!("[TRANSCRIPT] (Tail) \"{}\"", crate::log_file::spoken(text.trim()));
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
        // A meeting's preview skipped audio while another final pass ran.
        let mut skipped_for_final_pass = false;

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
                // The load watcher reads the thermal state and ends its pauses (once a second).
                crate::meeting_load::tick(&self.app);
                // Paused to save power: skip it, noting where for the catch-up.
                if crate::meeting_live::is_paused() {
                    crate::meeting_live::note_skipped_from(to_ms(before - buffer.len() as u64));
                    // The user's resume catches up on this gap too.
                    skipped_for_final_pass = false;
                    buffer.clear();
                    new_audio = 0;
                    continue;
                }
            }
            // Pause only the live preview while earlier recordings own inference.
            // The independent writer keeps every frame, and preview resumes once idle.
            if self.final_passes.load(Ordering::Acquire) > 0 {
                if self.meeting && !skipped_for_final_pass {
                    crate::meeting_live::note_skipped_from(to_ms(before - buffer.len() as u64));
                    skipped_for_final_pass = true;
                }
                buffer.clear();
                continue;
            }
            if std::mem::take(&mut skipped_for_final_pass) {
                // Resuming is what transcribes a skipped stretch of a meeting.
                crate::meeting_live::catch_up_skipped(&self.app);
            }
            new_audio += samples.len();
            buffer.extend(samples);
            loop {
                if buffer.len() > max_buffer_size {
                    log::info!("[WARNING] Buffer full, dropping old audio to catch up");
                    if self.meeting {
                        crate::meeting_load::dropped(&self.app);
                    }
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
                let piece_started = std::time::Instant::now();
                self.transcribe_gated(
                    &mut chunk,
                    buffer.len(),
                    "recording whisper live chunk start",
                    &self.session_transcript,
                );
                if self.meeting {
                    // Silence is skipped in milliseconds; only real work says how loaded we are.
                    let took = piece_started.elapsed();
                    if took >= std::time::Duration::from_millis(50) {
                        crate::meeting_load::piece(&self.app, end as f32 / sample_rate.max(1) as f32, took);
                    }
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
                    "[PROCESSING] Short tail ({:.2}s) — checking speech before Whisper",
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
    heard: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut mic = MicWait::new(std::time::Instant::now());
        while !stop.load(Ordering::Relaxed) {
            // Parked rather than asleep, so Stop can wake it instead of waiting out the 50 ms.
            std::thread::park_timeout(std::time::Duration::from_millis(50));
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if let Some(waiting) = mic.update(heard.load(Ordering::Relaxed), std::time::Instant::now()) {
                crate::overlay::set_mic_waiting(&app, waiting);
            }
            let level = f32::from_bits(audio_level.swap(0, Ordering::Relaxed));
            let _ = app.emit(crate::events::AUDIO_LEVEL, level);
            crate::overlay::push_level(&app, level);
        }
        if mic.shown {
            crate::overlay::set_mic_waiting(&app, false);
        }
    })
}

/// Shows "Connecting mic…" while an opened microphone stays silent. A
/// Bluetooth headset switching into call mode sends nothing for about a
/// second; a working mic sends at least its noise floor at once.
struct MicWait {
    opened: std::time::Instant,
    heard: bool,
    shown: bool,
}

impl MicWait {
    /// Silence shorter than this isn't worth a label.
    const GRACE: std::time::Duration = std::time::Duration::from_millis(250);

    fn new(opened: std::time::Instant) -> Self {
        Self {
            opened,
            heard: false,
            shown: false,
        }
    }

    /// The new "waiting" state to show, when it changes.
    fn update(&mut self, heard: bool, now: std::time::Instant) -> Option<bool> {
        if self.heard {
            return None;
        }
        if heard {
            self.heard = true;
            log::info!(
                "[TIMING] first sound from the microphone after {} ms",
                (now - self.opened).as_millis()
            );
            return std::mem::take(&mut self.shown).then_some(false);
        }
        if !self.shown && now - self.opened >= Self::GRACE {
            self.shown = true;
            return Some(true);
        }
        None
    }
}

/// Where the capture side sends audio, and the counters it updates.
#[derive(Clone)]
struct CaptureSinks {
    capture_loss: Arc<CaptureLoss>,
    file_tx: crossbeam_channel::Sender<Vec<f32>>,
    whisper_tx: crossbeam_channel::Sender<Vec<f32>>,
    audio_level: Arc<AtomicU32>,
    /// Set by the first callback that carries any sound.
    heard: Arc<AtomicBool>,
    /// What the microphone in use has given lately.
    signal: Arc<crate::mic_rescue::Signal>,
    dropped_callbacks: Arc<AtomicU64>,
    dropped_samples: Arc<AtomicU64>,
    /// Set at Stop: the stream may take a while to close, and audio after this
    /// point belongs to no recording.
    stop: Arc<AtomicBool>,
}

/// Takes in one microphone's audio (interleaved, in the recording's format).
/// Never blocks: it `try_send`s raw audio to the WAV writer and a mono mix to
/// the transcriber.
struct Intake {
    app: AppHandle,
    sinks: CaptureSinks,
    channels: usize,
    sample_rate: f32,
    level_meter: LevelMeter,
    /// Set once another microphone took over: what this one still sends is dropped.
    replaced: Arc<AtomicBool>,
}

impl Intake {
    fn new(app: AppHandle, sinks: CaptureSinks, channels: usize, sample_rate: u32) -> Self {
        Self {
            app,
            sinks,
            channels: channels.max(1),
            sample_rate: sample_rate as f32,
            level_meter: LevelMeter::default(),
            replaced: Arc::default(),
        }
    }

    /// Mono audio from a microphone that took over a recording with more channels.
    fn take_mono(&mut self, mono: &[f32]) {
        if self.channels == 1 {
            return self.take(mono);
        }
        let interleaved: Vec<f32> = mono
            .iter()
            .flat_map(|&s| std::iter::repeat_n(s, self.channels))
            .collect();
        self.take(&interleaved);
    }

    fn take(&mut self, data: &[f32]) {
        if self.sinks.stop.load(Ordering::Relaxed) || self.replaced.load(Ordering::Relaxed) {
            return;
        }
        // File writer always gets raw (unprocessed) audio
        if self
            .sinks
            .capture_loss
            .send_file(&self.sinks.file_tx, data.to_vec(), self.channels)
        {
            let _ = self.app.emit(
                crate::events::RECORDING_AUDIO_DROPPED,
                "The disk fell behind and a moment of audio was lost. Recording continues; the recording will be kept.",
            );
        }

        let mono_data: Vec<f32> = if self.channels > 1 {
            data.chunks(self.channels)
                .map(|chunk| chunk.iter().sum::<f32>() / self.channels as f32)
                .collect()
        } else {
            data.to_vec()
        };

        // RNNoise + universal chain run in the transcriber thread (48 kHz → 16 kHz order).

        // Keep short syllables even when several callbacks arrive between
        // display frames. The emitter drains this peak every 50 ms.
        if !self.sinks.heard.load(Ordering::Relaxed) && mono_data.iter().any(|s| s.abs() > 1e-6) {
            self.sinks.heard.store(true, Ordering::Relaxed);
        }
        if !mono_data.is_empty() {
            let rms = (mono_data.iter().map(|&s| s * s).sum::<f32>() / mono_data.len() as f32).sqrt();
            let level = self.level_meter.level(rms, mono_data.len() as f32 / self.sample_rate);
            self.sinks.audio_level.fetch_max(level.to_bits(), Ordering::Relaxed);
            self.sinks.signal.observe(&mono_data, level, self.sample_rate);
        }

        let mono_len = mono_data.len();
        if self.sinks.whisper_tx.try_send(mono_data).is_err() {
            self.sinks
                .capture_loss
                .preview_frames
                .fetch_add(mono_len as u64, Ordering::Relaxed);
            let dropped = self.sinks.dropped_callbacks.fetch_add(1, Ordering::Relaxed) + 1;
            self.sinks.dropped_samples.fetch_add(mono_len as u64, Ordering::Relaxed);
            if dropped == 1 || dropped % 100 == 0 {
                log::warn!(
                    "[AUDIO_DROP] Transcriber queue dropped {} callback(s); latest={} samples",
                    dropped,
                    mono_len
                );
            }
        }
    }
}

fn microphone_denied() -> String {
    format!(
        "Microphone permission denied. Grant access in {}.",
        crate::commands::permissions::MICROPHONE_SETTINGS
    )
}

fn permission_aware_stream_error(msg: String, what: &str) -> String {
    if msg.contains("permission") || msg.contains("denied") {
        microphone_denied()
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

/// Opens and starts the microphone stream.
fn start_mic_stream(app_handle: &AppHandle, mic: MicConfig, mut intake: Intake) -> Result<cpal::Stream, String> {
    let app_for_error = app_handle.clone();
    let replaced = intake.replaced.clone();
    let stream = crate::audio::build_input_stream_f32(
        &mic.device,
        &mic.config,
        mic.sample_format,
        move |data: &[f32]| {
            intake.take(data);
        },
        move |err| {
            log::error!("[ERROR] Audio input stream error: {}", err);
            if replaced.load(Ordering::Relaxed) {
                return;
            }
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

/// Watches a recording's microphone and, while it gives nothing, moves the
/// recording to the one that hears the user (see `mic_rescue`).
struct MicRescue {
    app: AppHandle,
    state: AudioState,
    microphone: String,
    replaced: Arc<AtomicBool>,
    sinks: CaptureSinks,
    channels: usize,
    sample_rate: u32,
    dictation: bool,
}

impl MicRescue {
    fn watch(mut self) {
        use crate::mic_rescue::{Scan, Watch};
        let mut watch = Watch::new(&self.microphone, self.dictation);
        let mut scan: Option<Scan> = None;
        let mut gave_up = false;
        // The sinks hold senders the writer waits on: gone within one tick of Stop.
        while !self.sinks.stop.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if self.state.recording_paused.load(Ordering::Relaxed) {
                self.sinks.signal.restart();
                scan = None;
                continue;
            }
            let Some(need) = watch.need(&self.sinks.signal) else {
                scan = None;
                gave_up = false;
                continue;
            };
            if gave_up {
                continue;
            }
            let current = scan.get_or_insert_with(|| {
                log::info!(
                    "[MIC] '{}' gives nothing; listening on the other microphones",
                    self.microphone
                );
                Scan::start(&self.microphone, self.sample_rate)
            });
            if watch.wants_bluetooth(need, current.age()) {
                current.add_bluetooth();
            }
            let Some(chosen) = current.poll(need) else {
                if current.age() > Scan::GIVE_UP {
                    log::info!("[MIC] No other microphone hears anyone either");
                    (scan, gave_up) = (None, true);
                }
                continue;
            };
            scan = None;
            if !self.switch_to(chosen) {
                return;
            }
            watch = Watch::new(&self.microphone, self.dictation);
        }
    }

    /// Hands the recording to `chosen`. False when it has already ended.
    fn switch_to(&mut self, chosen: crate::mic_rescue::Chosen) -> bool {
        let name = chosen.name().to_string();
        let old = {
            let mut handle = self.state.recording_handle.lock_or_recover();
            let Some(recording) = handle
                .as_mut()
                .filter(|recording| Arc::ptr_eq(&recording.level_stop, &self.sinks.stop))
            else {
                return false;
            };
            self.replaced.store(true, Ordering::Relaxed);
            self.sinks.signal.restart();
            let mut intake = Intake::new(self.app.clone(), self.sinks.clone(), self.channels, self.sample_rate);
            self.replaced = intake.replaced.clone();
            recording
                .stream
                .replace(chosen.record_into(move |mono| intake.take_mono(mono)))
        };
        if let Some(old) = old {
            // A dead device can take long to close: nothing waits for it.
            std::thread::spawn(move || drop(old));
        }
        let from = std::mem::replace(&mut self.microphone, name);
        log::info!("[MIC] '{from}' was silent; now recording from '{}'", self.microphone);
        crate::mic_rescue::remember(&from, &self.microphone);
        crate::overlay::mic_switched(&self.app, &from, &self.microphone);
        true
    }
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
    recovery_marker: Option<&str>,
    channels: u16,
    sample_rate: u32,
) -> Result<(std::path::PathBuf, hound::WavWriter<std::io::BufWriter<std::fs::File>>), String> {
    let recordings_dir = get_recordings_dir()?;
    let prefix = if recovery_marker.is_some() {
        "meeting"
    } else {
        "recording"
    };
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
    if let Some(kind) = recovery_marker {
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

/// Undoes a meeting's start for a recording that ends without a stop (a
/// cancel or a failed start): the live transcript, a meeting dictation, and
/// the wait-for-others request and state.
fn release_meeting_start(app: &AppHandle, meeting: bool) {
    if meeting {
        crate::meeting_live::end(app);
    }
    crate::meeting_wait::clear_request();
    let _ = crate::meeting_wait::finish();
    crate::meeting_wait::emit(app);
}

/// The blocking core of start_recording, run inside spawn_blocking: pick the
/// input, prepare the session, start the writer / transcriber / level threads,
/// then start the capture (mic stream or two-channel meeting capture).
fn start_recording_blocking(
    app_handle: AppHandle,
    state: AudioState,
    plan: capture_plan::CapturePlan,
) -> Result<String, String> {
    let setup = plan.capture();
    state.recording_paused.store(false, Ordering::Relaxed);

    state
        .last_recording_is_dual_channel
        .store(setup.dual_channel, Ordering::SeqCst);
    state
        .last_recording_is_in_person
        .store(setup.in_person, Ordering::SeqCst);

    // The last recording's microphone may still be closing in the background.
    wait_for_stream_close();
    // 1. Input: stereo 48 kHz for a call, else the selected microphone.
    // The plan chooses call versus microphone. The dual-channel module still
    // owns the tap, the fallback, and the restart backoff.
    let (mic, channels, sample_rate) = match setup.route {
        capture_plan::CaptureRoute::Call { channels, sample_rate } => {
            log::info!("[INFO] Dual-Channel System Loopback & Mic Recorder selected (stereo 48 kHz)");
            (None, channels, sample_rate)
        }
        capture_plan::CaptureRoute::Microphone => {
            let mic = select_input_device(&app_handle, &state)?;
            let (channels, sample_rate) = (mic.config.channels, mic.config.sample_rate.0);
            (Some(mic), channels, sample_rate)
        }
    };

    // 2. Session WAV and per-session state.
    let (path, writer) = prepare_session(&state, setup.recovery_marker, channels, sample_rate)?;
    let recorded_call = state.recording_meeting.lock_or_recover().clone();
    if let Some(call) = recorded_call.filter(|_| setup.dual_channel) {
        crate::recording_recovery::note_recorded_call(
            &path,
            &crate::recording_recovery::RecordedCall {
                platform: call.platform,
                app_name: call.app_name,
                title: call.title,
            },
        );
    }

    // 3. Channels. Bounded so a slow writer or transcriber cannot grow memory
    // without limit; the capture side uses try_send and never blocks.
    //
    // A slow encode pass (a long live chunk, Whisper on CPU) can take several
    // seconds. At 48 kHz / 1024-sample callbacks (~21.3 ms each) a 32-message bound fills
    // in ~683 ms and then try_send silently drops audio — the "whole last sentence
    // disappeared" symptom. 512 messages ≈ 10.9 s of headroom.
    let (file_tx, file_rx) = bounded::<Vec<f32>>(256); // ~5.5s headroom at 48kHz/1024
    let (whisper_tx, whisper_rx) = bounded::<Vec<f32>>(512);
    let capture_loss = Arc::new(CaptureLoss::default());
    let dropped_callbacks = Arc::new(AtomicU64::new(0));
    let dropped_samples = Arc::new(AtomicU64::new(0));
    let audio_level = Arc::new(AtomicU32::new(0));
    // A call recording has no single mic to wait for.
    let heard = Arc::new(AtomicBool::new(mic.is_none()));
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
        denoise: setup.denoise,
        capture_loss: capture_loss.clone(),
        // Owned by this session's transcriber, so it still denoises the audio it
        // drains after Stop, and RNNoise state never leaks into the next session.
        denoiser: Arc::new(Mutex::new(setup.denoise.then(|| {
            log::info!("[INFO] RNNoise denoiser enabled for this session");
            Denoiser::new()
        }))),
        dropped_callbacks: dropped_callbacks.clone(),
        dropped_samples: dropped_samples.clone(),
        final_passes: state.final_passes.clone(),
        defer_tail: setup.defer_tail,
        // Only a dictation waits on its transcription at Stop; a meeting can
        // run for hours, and its processing happens in the background anyway.
        keep_gpu_ready: setup.keep_gpu_ready,
        meeting: setup.meeting_preview,
    }
    .spawn(whisper_rx, level_stop.clone());
    if setup.meeting_preview {
        crate::meeting_live::begin(&app_handle, path.clone());
    }
    let level_thread = spawn_level_thread(
        app_handle.clone(),
        audio_level.clone(),
        heard.clone(),
        level_stop.clone(),
    );

    // 5. Capture. On failure stop the level thread too (the writer and
    // transcriber exit on their own once the senders are dropped).
    let mut rescue = None;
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
            use cpal::traits::DeviceTrait as _;
            let signal = Arc::new(crate::mic_rescue::Signal::default());
            let sinks = CaptureSinks {
                capture_loss: capture_loss.clone(),
                file_tx: file_tx.clone(),
                whisper_tx: whisper_tx.clone(),
                audio_level,
                heard,
                signal: signal.clone(),
                dropped_callbacks,
                dropped_samples,
                stop: level_stop.clone(),
            };
            let intake = Intake::new(app_handle.clone(), sinks.clone(), channels as usize, sample_rate);
            rescue = Some(MicRescue {
                app: app_handle.clone(),
                state: state.clone(),
                microphone: mic.device.name().unwrap_or_default(),
                replaced: intake.replaced.clone(),
                sinks,
                channels: channels as usize,
                sample_rate,
                dictation: plan.mode() == CaptureMode::Dictation,
            });
            let app = app_handle.clone();
            MicStream::open(move || start_mic_stream(&app, mic, intake)).map(|s| (Some(s), None))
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
        mode: plan.mode(),
        speakers: plan.speakers(),
        dual_channel_stop: dual.as_ref().map(|d| d.stop_signal.clone()),
        dual_channel_thread: dual.map(|d| d.capture_thread),
    });
    // The writer can fail before capture is registered (e.g. a full disk).
    // Locks released before the teardown: it waits for the capture threads,
    // and a lock in an `if let` condition stays held for the whole block.
    let writer_failed = writer_failure.lock_or_recover().clone();
    if let Some(message) = writer_failed {
        let handle = state.recording_handle.lock_or_recover().take();
        if let Some(handle) = handle {
            let _ = teardown_recording(handle, 0);
        }
        // As for a capture that never started: no WAV, no recovery entry.
        crate::recording_recovery::discard_recording_files(&path);
        *state.last_recording_path.lock_or_recover() = None;
        return Err(message);
    }

    if let Some(rescue) = rescue {
        std::thread::spawn(move || rescue.watch());
    }
    plan.retain_for_session();
    Ok(format!("Recording started: {}", path.display()))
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
fn close_stream_in_background(stream: MicStream) {
    let closing = std::thread::spawn(move || {
        let started = std::time::Instant::now();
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

/// Async, with the stream call on a blocking worker: a sync command runs on
/// the macOS main thread, and pausing or resuming a CoreAudio stream is an
/// IPC to the audio server (slow on Bluetooth headsets) that froze the window.
#[tauri::command]
pub async fn pause_recording(state: State<'_, AudioState>) -> Result<CommandResult<String>, String> {
    let state = (*state).clone();
    tauri::async_runtime::spawn_blocking(move || set_recording_paused(&state, true))
        .await
        .map_err(|e| format!("pause_recording task failed: {e}"))?
}

#[tauri::command]
pub async fn resume_recording(state: State<'_, AudioState>) -> Result<CommandResult<String>, String> {
    let state = (*state).clone();
    tauri::async_runtime::spawn_blocking(move || set_recording_paused(&state, false))
        .await
        .map_err(|e| format!("resume_recording task failed: {e}"))?
}

/// Pauses or resumes the recording's microphone stream.
pub(crate) fn set_recording_paused(state: &AudioState, paused: bool) -> Result<CommandResult<String>, String> {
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
        .set_paused(paused)
        .map_err(|e| format!("Failed to {} recording: {e}", if paused { "pause" } else { "resume" }))?;
    state.recording_paused.store(paused, Ordering::Relaxed);
    Ok(CommandResult::ok(
        if paused {
            "Recording paused"
        } else {
            "Recording resumed"
        }
        .to_string(),
    ))
}

#[tauri::command]
pub async fn cancel_recording(state: State<'_, AudioState>, app: AppHandle) -> Result<CommandResult<()>, String> {
    let _recording_transition = Arc::new(state.begin_recording_session_transition()?);
    let _model_operation = Arc::new(state.begin_recording_end_operation()?);
    state.recording_paused.store(false, Ordering::Relaxed);

    let Some(recording) = state.recording_handle.lock_or_recover().take() else {
        return Ok(CommandResult::err("not_recording", "Not recording"));
    };
    let meeting =
        capture_plan::CapturePlan::take_session().map_or(recording.mode.is_meeting(), |plan| plan.is_meeting());
    let file_priority = state.recording_file_priority.lock_or_recover().take();
    emit_recording_state(&app, &state);
    let last_recording_path = state.last_recording_path.lock_or_recover().clone();
    let session_transcript = state.session_transcript.clone();
    *state.recording_meeting.lock_or_recover() = None;

    let worker_operation = _model_operation.clone();
    let worker_transition = _recording_transition.clone();
    let worker_app = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _operation = worker_operation;
        let _transition = worker_transition;
        let _file_priority = file_priority;
        let teardown_result = teardown_recording(recording, 0);
        release_meeting_start(&worker_app, meeting);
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

/// Largest text `type_text` pastes. A long dictation is tens of KB; anything
/// near this is not a dictation.
pub(crate) const MAX_TYPE_TEXT_BYTES: usize = 512 * 1024;
/// How long a finished dictation's paste grant stays usable (it waits behind
/// earlier pastes and the text cleanup first).
pub(crate) const PASTE_GRANT_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// Grants kept at most; older ones are dropped first.
pub(crate) const MAX_PASTE_GRANTS: usize = 32;

/// One-time paste grants, one per finished dictation that has text: a paste
/// keystroke into whatever app is in front is only sent for a dictation that
/// just finished, not whenever a page script asks.
static PASTE_GRANTS: Mutex<VecDeque<(String, std::time::Instant)>> = Mutex::new(VecDeque::new());

/// Adds a grant to `grants` and returns its token.
pub(crate) fn mint_paste_grant_in(
    grants: &mut VecDeque<(String, std::time::Instant)>,
    now: std::time::Instant,
) -> String {
    let token = format!("{:032x}", rand::random::<u128>());
    grants.push_back((token.clone(), now));
    while grants.len() > MAX_PASTE_GRANTS {
        grants.pop_front();
    }
    token
}

/// Uses up a live grant: the one named by `token`, or (callers that don't
/// pass one yet) the oldest. False when there is none.
pub(crate) fn redeem_paste_grant_in(
    grants: &mut VecDeque<(String, std::time::Instant)>,
    token: Option<&str>,
    now: std::time::Instant,
) -> bool {
    grants.retain(|(_, minted)| now.saturating_duration_since(*minted) < PASTE_GRANT_TTL);
    match token {
        Some(token) => match grants.iter().position(|(grant, _)| grant == token) {
            Some(index) => grants.remove(index).is_some(),
            None => false,
        },
        None => grants.pop_front().is_some(),
    }
}

/// A grant for one paste of a dictation that just finished.
pub(crate) fn mint_paste_grant() -> String {
    mint_paste_grant_in(&mut PASTE_GRANTS.lock_or_recover(), std::time::Instant::now())
}

/// Why `type_text` refuses a request (error code, message), or None to go
/// ahead. `redeem` runs last, so a refused request never uses up a grant.
pub(crate) fn type_text_refusal(
    from_main_window: bool,
    too_long: bool,
    redeem: impl FnOnce() -> bool,
) -> Option<(&'static str, &'static str)> {
    if !from_main_window {
        return Some(("paste_refused", "Only the main window can paste"));
    }
    if too_long {
        return Some(("paste_refused", "The text is too long to paste"));
    }
    if !redeem() {
        return Some(("paste_refused", "No finished dictation is waiting to be pasted"));
    }
    None
}

/// COMMAND: Insert text into the focused application.
/// macOS:         AXUIElement (kAXSelectedTextAttribute) — inserts at cursor, no clipboard touch
///                → fallback: clipboard + Cmd+V
/// Windows/Linux: clipboard save → set text → Ctrl+V → restore clipboard
/// Returns Err with a short error code on failure so the frontend can show
/// a "couldn't paste" indicator without silently dropping the transcript.
///
/// Only the main window may call it, with at most `MAX_TYPE_TEXT_BYTES`, and
/// each call uses up one paste grant from a finished dictation (`paste_token`
/// from `stop_recording`, or the oldest grant when the caller passes none).
/// With `only_into` (`target_window` from `stop_recording`) it types only while
/// that window is still in front: a call that started meanwhile gets nothing.
#[tauri::command]
pub async fn type_text(
    window: tauri::WebviewWindow,
    app: AppHandle,
    text: String,
    paste_token: Option<String>,
    only_into: Option<String>,
) -> Result<CommandResult<()>, String> {
    if text.trim().is_empty() || text.trim() == "[silence]" {
        return Ok(CommandResult::ok(()));
    }
    // The overlay (or any other window) can't paste, nor send a novel.
    let from_main_window = window.label() == "main";
    let too_long = text.len() > MAX_TYPE_TEXT_BYTES;
    if let Some((code, message)) = type_text_refusal(from_main_window, too_long, || {
        redeem_paste_grant_in(
            &mut PASTE_GRANTS.lock_or_recover(),
            paste_token.as_deref(),
            std::time::Instant::now(),
        )
    }) {
        log::warn!("[INSERT] Paste refused ({code}): {message}");
        return Ok(CommandResult::err(code, message));
    }
    let text_to_type = text.trim().to_string();
    // Answer as soon as the paste keystroke is out: the clipboard restore that
    // follows takes 300 ms (2.5 s for remote desktops), and the overlay should
    // say "Pasted" when the text lands, not when the clipboard is tidied up.
    let (pasted_tx, mut pasted_rx) = tokio::sync::oneshot::channel::<()>();
    let pasted_tx = std::sync::Mutex::new(Some(pasted_tx));
    let mut task = tauri::async_runtime::spawn_blocking(move || {
        if only_into.is_some_and(|window| crate::context::front_window_key(&app).as_ref() != Some(&window)) {
            return Err("window_changed".into());
        }
        let on_pasted = || {
            if let Some(tx) = pasted_tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(());
            }
        };
        let result = crate::text_injection::insert_text(&app, &text_to_type, &on_pasted);
        if crate::text_injection::take_clipboard_restored() {
            crate::overlay::clipboard_restored(&app);
        }
        result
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
                    "elevated" => "paste_blocked_elevated",
                    "window_changed" => "paste_window_changed",
                    _ => "paste_failed",
                };
                // The frontend's own notice isn't in the log file; this is
                // what explains a failed paste afterwards.
                #[cfg(target_os = "windows")]
                let target = crate::text_injection::foreground_executable()
                    .map(|path| path.rsplit(['\\', '/']).next().unwrap_or_default().to_string())
                    .unwrap_or_else(|| "unknown app".into());
                #[cfg(not(target_os = "windows"))]
                let target = "the app in front";
                log::warn!("[INSERT] Paste into {target} failed ({code}): {message}");
                CommandResult::err(code, message)
            }
        })
        .map_err(|e| format!("thread_panic:{e:?}"))
}

/// Whether a paste is still holding the transcript on the clipboard; the
/// overlay stays up until the user's clipboard is back.
#[tauri::command]
pub fn clipboard_restore_pending() -> bool {
    crate::text_injection::clipboard_restore_pending()
}

#[tauri::command]
pub fn get_meeting_transcription_model() -> Option<String> {
    capture_plan::meeting_model_setting()
}

#[tauri::command]
pub fn set_meeting_transcription_model(model_id: Option<String>) {
    capture_plan::set_meeting_model(model_id);
}

/// Length of a WAV in milliseconds (None when unreadable).
fn wav_duration(path: &std::path::Path) -> Option<u64> {
    hound::WavReader::open(path)
        .ok()
        .map(|r| r.duration() as u64 * 1000 / r.spec().sample_rate.max(1) as u64)
}

/// The engine a finished meeting's pass loaded that should now be unloaded:
/// none while dictation uses it, or while another meeting job is running or
/// waiting (`meeting_jobs_idle` false), since that job needs it next.
fn meeting_engine_to_unload(
    meeting_engine: Option<ASREngine>,
    dictation_engine: ASREngine,
    meeting_jobs_idle: bool,
) -> Option<ASREngine> {
    meeting_engine.filter(|engine| *engine != dictation_engine && meeting_jobs_idle)
}

/// Whether a stopped recording's capture file stays on disk. A saved meeting
/// has its own copy of the audio, so its capture goes even when there were
/// warnings (they are still reported); otherwise warnings or a dictation that
/// could not be saved keep it for the user.
fn keeps_capture(
    kind: RecordingKind,
    has_warnings: bool,
    meeting_saved: bool,
    history_not_saved: bool,
    keep_recording: bool,
) -> bool {
    if kind == RecordingKind::Meeting && meeting_saved {
        return false;
    }
    has_warnings || history_not_saved || (keep_recording && kind == RecordingKind::Dictation)
}

/// Length of a WAV in milliseconds (0 when unreadable).
fn wav_duration_ms(path: &std::path::Path) -> u64 {
    wav_duration(path).unwrap_or(0)
}

/// Shortest dictation that is kept: anything shorter is usually an accidental
/// tap of the hotkey.
pub(crate) const MIN_DICTATION_MS: u64 = 300;

/// A dictation with nothing to transcribe: a tap too short to keep, or no
/// speech. Never a meeting. The length is checked first: a tap released before
/// a slow microphone sent anything leaves an empty file that can't be decoded.
fn nothing_to_transcribe(finish: capture_plan::Finish, path: &str, duration_ms: Option<u64>) -> Result<bool, String> {
    if !finish.is_meeting() && duration_ms.is_some_and(|ms| ms < MIN_DICTATION_MS) {
        return Ok(true);
    }
    finish.dictation_lacks_speech(path)
}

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
    /// One-time grant for `type_text` to paste this dictation's text. Only
    /// set for a dictation with text to paste.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paste_token: Option<String>,
    /// The window that was in front when this dictation stopped, for
    /// `type_text`'s `only_into`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_window: Option<String>,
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
    finish: capture_plan::Finish,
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
                let id = self.finish.save(capture_plan::RecordedMeeting {
                    in_person: self.finish.is_in_person(),
                    speakers: self.finish.speakers(),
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
            // Nothing heard is skipped; a transcription that failed (empty text
            // with warnings) is kept with its audio so it can be re-transcribed.
            RecordingKind::Dictation if too_short || (transcript.trim().is_empty() && self.warnings.is_empty()) => {
                (None, HistoryOutcome::Skipped)
            }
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
        let keep = keeps_capture(
            self.kind,
            !self.warnings.is_empty(),
            meeting_id.is_some(),
            matches!(history, HistoryOutcome::NotSaved { .. }),
            keep_recording,
        );
        if !keep {
            if let Some(path) = self.path {
                let _ = std::fs::remove_file(path);
                // The diagnostics written beside it describe a file now gone;
                // the warnings themselves are in the outcome and the log.
                if self.kind == RecordingKind::Meeting {
                    let _ = std::fs::remove_file(Path::new(path).with_extension("warnings.json"));
                }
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
            paste_token: None,
            target_window: None,
        })
    }
}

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
    finish: capture_plan::Finish,
    meeting_info: Option<crate::meeting_detector::MeetingInfo>,
    model_id: Option<String>,
    started: std::time::Instant,
    app: AppHandle,
    vocabulary: (Vec<String>, bool),
    /// A meeting's final model, loaded once the microphone is closed and the
    /// recording transition is released. Loading it first (5 s for Cohere on
    /// a MacBook Air) kept the microphone open and refused the dictation
    /// pressed right after the call ended.
    prepare_engine: Option<PrepareEngine>,
}

/// The engine, its manager and model id that a stop's final pass uses.
type PreparedEngine = (
    ASREngine,
    Option<Arc<std::sync::Mutex<crate::gguf_asr::GgufAsrManager>>>,
    Option<String>,
);
type PrepareEngine = Box<dyn FnOnce() -> PreparedEngine + Send>;

/// macOS fix: Extracted the heavy blocking core of stop_recording into a
/// separate function so it can be dispatched via spawn_blocking. This keeps
/// the macOS AppKit main thread free during thread joins, VAD processing,
/// and Whisper inference which would otherwise freeze the window.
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
        finish,
        meeting_info,
        model_id,
        started,
        app,
        vocabulary,
        prepare_engine,
    } = request;
    // Brief tail capture for OS audio scheduling; silence padding in the
    // transcriber thread handles the actual word-boundary safety margin.
    let capture_loss = recording.capture_loss.clone();
    log_stop_step(started, "stop accepted");
    let (teardown, mut tail) = close_recording(recording, 80);
    log_stop_step(started, "microphone closed");
    if finish.is_meeting() {
        crate::meeting_live::end(&app);
    }
    // Auto-record on Discord waited for someone else to talk and nobody did:
    // there is nothing to keep (meeting_wait.rs).
    let nobody_joined = crate::meeting_wait::finish();
    crate::meeting_wait::emit(&app);
    if finish.discard_abandoned_call(nobody_joined, last_recording_path.as_deref()) {
        log::info!("[MEETING] Nobody else talked on the call; nothing saved");
        return Ok(RecordingOutcome {
            warnings: vec!["Nobody else talked on the call, so nothing was saved.".into()],
            recording_path: None,
            transcript: String::new(),
            kind,
            meeting_id: None,
            duration_ms: None,
            too_short: false,
            history: HistoryOutcome::Skipped,
            paste_token: None,
            target_window: None,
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
    // A meeting waits for its turn before its model loads: an earlier meeting
    // (or an import) still processing keeps the engine it is using.
    if let Some(processing) = meeting_processing {
        processing.start(&app)?;
    }
    // The next recording may start from here, so the meeting's model loads now.
    let (active_engine, gguf, model_id) = match prepare_engine {
        Some(prepare) => {
            let prepared = prepare();
            log_stop_step(started, "meeting model ready");
            prepared
        }
        None => (active_engine, gguf, model_id),
    };
    let mut finishing = Finishing {
        warnings: capture_loss.warnings(),
        kind,
        finish,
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
    // In particular, Granite/Cohere's final pass and Whisper's no-segment fallback
    // must never turn a quiet recording into a guessed phrase or reuse live text.
    if let Some(path) = last_recording_path.as_deref() {
        if nothing_to_transcribe(finish, path, finishing.duration_ms)? {
            log::info!("[DICTATION] Too short or no sustained speech; skipping inference, history and paste");
            return finishing.conclude(String::new(), false);
        }
        if !finish.is_meeting() {
            log_stop_step(started, "speech check");
        }
    }

    // Ensure final inference pass runs on P-cores with elevated priority on Windows
    crate::platform_tuning::apply_thread_performance_affinity();

    // A meeting is transcribed turn by turn when it is saved (diarization in
    // `process_meeting_at`), which threw away a whole-file pass made here.
    // Its live transcript goes along only as the fallback for a recording
    // where no turn gets text. With no live text at all (the live transcript
    // was paused throughout) the whole-file pass still runs, as that fallback;
    // its failing no longer stops the meeting being saved.
    if finish.is_meeting() {
        complete_live_text();
        let live = session_transcript.lock_or_recover().clone();
        let (custom_vocab, _) = vocabulary.clone();
        let mut fallback = live;
        if fallback.trim().is_empty() {
            if let Some(path) = last_recording_path.as_deref() {
                match meeting_whole_file_text(
                    active_engine,
                    &whisper_arc,
                    gguf.as_ref(),
                    &vad_arc,
                    path,
                    &custom_vocab,
                    finish,
                ) {
                    Ok(text) => {
                        log_stop_step(started, "whole-file fallback transcription");
                        fallback = text;
                    }
                    Err(e) => {
                        crate::meeting_job::check_current()?;
                        log::warn!("[MEETING] No live transcript and the whole-file pass failed; saving from the speaker turns: {e}");
                    }
                }
            }
        }
        let final_text = if fallback.trim().is_empty() {
            String::new()
        } else {
            crate::context::apply_custom_vocabulary_casing(&clean_transcript(&fallback), &custom_vocab)
        };
        log::info!(
            "[FINAL_TRANSCRIPT] (meeting fallback)\n{}",
            crate::log_file::spoken(&final_text)
        );
        return finishing.conclude(final_text, false);
    }

    // Final dictation text must not inherit word cuts from the live preview.
    // Fixed-length preview chunks can split a word even without queue loss.
    if finish.runs_whole_file_pass(active_engine) {
        match (gguf.as_ref(), last_recording_path.as_ref()) {
            (Some(granite), Some(path)) => {
                let cancel = finish.final_pass_cancel();
                if let Some(cancel) = &cancel {
                    crate::meeting_job::check(cancel)?;
                }
                match load_recording_for_final_pass(path)
                    .inspect(|_| log_stop_step(started, "recording read"))
                    .and_then(|audio| transcribe_final_pass(granite, audio, cancel.as_ref()))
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
    // Whisper's: running it for a GGUF engine fails with "Whisper context not initialized".
    if finish.live_transcript_is_enough(active_engine) {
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
            log::info!(
                "[CONTEXT] Dynamic decoder prompt ({} chars): \"{}\"",
                p.len(),
                crate::log_file::spoken(p)
            );
        }

        let cancel = finish.final_pass_cancel();
        // A dictation decodes one greedy path, as macOS always has: beam search
        // gave the same text on the speech fixtures and was ~120 ms slower on a
        // laptop GPU. Meetings keep beam search.
        let decoding = finish.whisper_decoding();
        let result = whisper_final_pass(&whisper_arc, &vad_arc, path, prompt.as_deref(), cancel, decoding);

        match result {
            Ok(raw_text) => {
                log::info!("[FINAL_TRANSCRIPT] (Raw)\n{}", crate::log_file::spoken(&raw_text));
                let cleaned = clean_transcript(&raw_text);
                let final_text = crate::context::apply_custom_vocabulary_casing(&cleaned, &custom_vocab);
                finishing.conclude(final_text, false)
            }
            Err(e) => {
                if finish.is_meeting() {
                    crate::meeting_job::check_current()?;
                }
                finishing
                    .warnings
                    .push(format!("Final transcription failed; live text may be incomplete: {e}"));
                log::error!("[ERROR] Final transcription failed: {}", e);
                complete_live_text();
                // With no live text either, the dictation is saved with its audio
                // and no text: History offers to transcribe it again.
                let live = session_transcript.lock_or_recover().clone();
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

/// A meeting's whole recording as one transcript, for a meeting with no live
/// text (see `stop_recording_blocking`). Cancelled with the meeting's job.
fn meeting_whole_file_text(
    engine: ASREngine,
    whisper_arc: &Arc<std::sync::Mutex<crate::whisper::WhisperManager>>,
    gguf: Option<&Arc<std::sync::Mutex<crate::gguf_asr::GgufAsrManager>>>,
    vad_arc: &Arc<std::sync::Mutex<crate::vad::VADManager>>,
    path: &str,
    custom_vocab: &[String],
    finish: capture_plan::Finish,
) -> Result<String, String> {
    let cancel = finish.final_pass_cancel();
    match (engine, gguf) {
        (ASREngine::Whisper, _) => {
            let prompt = crate::context::build_dynamic_prompt(custom_vocab, None);
            whisper_final_pass(
                whisper_arc,
                vad_arc,
                path,
                prompt.as_deref(),
                cancel,
                finish.whisper_decoding(),
            )
        }
        (_, Some(gguf)) => {
            let audio = load_recording_for_final_pass(path)?;
            transcribe_final_pass(gguf, audio, cancel.as_ref())
        }
        (_, None) => Err("The meeting's speech model is unavailable".into()),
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
    reason: Option<String>,
) -> Result<CommandResult<RecordingOutcome>, String> {
    let started = std::time::Instant::now();
    if let Some(reason) = reason.as_deref().filter(|r| !r.trim().is_empty()) {
        log::info!("[RECORDING] Stopping by itself: {reason}");
    }
    let recording_transition = state.begin_recording_session_transition()?;
    let final_passes = state.final_passes.clone();
    let model_operation = Arc::new(state.begin_recording_end_operation()?);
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

    let plan = capture_plan::CapturePlan::take_session()
        .unwrap_or_else(|| capture_plan::CapturePlan::resolve(recording.mode, None, recording.speakers));
    let finish = plan.finish();
    let active_meeting = finish.meeting_for_saving(
        state.recording_meeting.lock_or_recover().take(),
        state.meeting_detector.get_status().active_meetings.into_iter().next(),
    );
    // A call recording is a meeting recording even when no meeting app was
    // detected: it is saved to the meetings area (as "Direct Audio") instead of
    // being treated as dictation. So is an in-person one (as "In person").
    let kind = if finish.is_meeting() {
        RecordingKind::Meeting
    } else {
        RecordingKind::Dictation
    };
    let is_meeting = kind == RecordingKind::Meeting;
    // Off the async worker: on macOS this waits for the main thread.
    let target_window = (!is_meeting).then(|| {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || crate::context::front_window_key(&app))
    });
    let model_id = match active_engine {
        ASREngine::Whisper => state.whisper_snapshot().model,
        other => state.gguf_snapshot(other).and_then(|s| s.model_id),
    };
    // A meeting is transcribed again in full once it ends, with the final model
    // from Settings → Meetings (Cohere Transcribe 2 by default). With none,
    // a small Whisper preview is still redone with Granite. The preview's
    // model keeps serving dictation. "Keep live transcript" means no other
    // model at all, not even that automatic Granite upgrade.
    let meeting_setting = capture_plan::meeting_model_setting();
    let keep_live_model = meeting_setting.as_deref() == Some(capture_plan::KEEP_LIVE_TRANSCRIPT);
    let meeting_upgrade = if is_meeting && !keep_live_model {
        // Read from disk, not the managers: the live preview can still hold
        // an engine's lock here, and a busy lock read as "nothing installed".
        let gguf_ids = |models: &[crate::gguf_asr::GgufModelSpec]| -> Vec<String> {
            crate::gguf_asr::list_available(models)
                .map(|models| models.into_iter().map(|m| m.id).collect())
                .unwrap_or_default()
        };
        let granite_installed = gguf_ids(crate::gguf_asr::GRANITE_MODELS);
        let cohere_installed = gguf_ids(crate::gguf_asr::COHERE_MODELS);
        let defaults_installed: Vec<String> = cohere_installed.iter().chain(&granite_installed).cloned().collect();
        let chosen = capture_plan::final_model_choice(meeting_setting.as_deref(), &defaults_installed);
        let installed: Vec<String> = if chosen.is_some() {
            let mut all = granite_installed.clone();
            all.extend(cohere_installed);
            all.extend(
                crate::whisper::WhisperManager::list_available_models()
                    .map(|m| m.into_iter().map(|m| m.id).collect::<Vec<_>>())
                    .unwrap_or_default(),
            );
            all
        } else {
            Vec::new()
        };
        capture_plan::CapturePlan::meeting_model_for(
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
        let mut payload = finish.processing_identity(active_meeting.as_ref());
        let queued = crate::meeting_job::QueuedMeetingJob::enqueue();
        payload["job_id"] = serde_json::json!(queued.id);
        crate::meeting_live::assign_job(&queued.id);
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
    // Moved, not cloned: the worker drops the last hold before its unload.
    let worker_operation = model_operation;
    let worker_state = (*state).clone();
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
        let unprocessed_title = active_meeting.as_ref().map(|meeting| meeting.title.clone());
        // Load the meeting's model; if it can't load, the preview's model does the pass.
        let restore_whisper = whisper_arc.clone();
        let prepare_engine: Option<PrepareEngine> = meeting_upgrade.clone().map(|(engine, id)| {
            let (whisper_arc, gguf) = (whisper_arc.clone(), gguf.clone());
            let model_id = model_id.clone();
            let (preview_gguf, preview_model) = (preview_gguf.clone(), preview_model.clone());
            Box::new(move || {
                // Runs once this meeting owns its turn. The device the dictation
                // model runs on (the user's GPU setting) applies to this load too.
                let force_cpu = loaded_on_cpu(preview_engine, &whisper_arc, preview_gguf.as_ref());
                // Same engine as the preview: its model is replaced until the
                // last meeting job out puts it back.
                if engine == preview_engine {
                    remember_dictation_model(preview_engine, preview_model.clone(), force_cpu);
                }
                match super::meeting_import::load_import_engine(
                    engine,
                    &whisper_arc,
                    gguf.as_ref(),
                    Some(&id),
                    force_cpu,
                ) {
                    Ok(()) => (active_engine, gguf, model_id),
                    Err(error) => {
                        log::warn!(
                            "[MEETING] Could not load {id} for the meeting; using {}: {error}",
                            preview_model.as_deref().unwrap_or("the active model")
                        );
                        // A failed load on the preview's engine may have unloaded
                        // the preview's model: load it again for the pass.
                        if let Err(error) = super::meeting_import::load_import_engine(
                            preview_engine,
                            &whisper_arc,
                            preview_gguf.as_ref(),
                            preview_model.as_deref(),
                            force_cpu,
                        ) {
                            log::warn!("[MEETING] Could not reload the dictation model: {error}");
                        }
                        (preview_engine, preview_gguf, preview_model)
                    }
                }
            }) as PrepareEngine
        });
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
                finish,
                meeting_info: active_meeting,
                model_id,
                started,
                app: app_for_final.clone(),
                vocabulary,
                prepare_engine,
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
        // Processing was stopped or failed: put the recording in the library now.
        // It used to come back only when the app next started.
        let kept_as = match (&result, bookmark_path.as_deref()) {
            (Err(_), Some(path)) if is_meeting => {
                crate::recording_recovery::keep_unprocessed(std::path::Path::new(path), unprocessed_title.as_deref())
            }
            _ => None,
        };
        // Publish from the worker even when its command future was cancelled.
        if is_meeting {
            let id = processing_id.as_deref().unwrap_or_default();
            super::meeting_import::finish_recorded_meeting_processing(id, result.as_ref().err().map(String::as_str));
            let mut finished = meeting_finished_payload(&result);
            finished["job_id"] = serde_json::json!(id);
            finished["kept_recording_id"] = serde_json::json!(kept_as);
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
        // Put the dictation model back once the meeting is saved, unless another
        // stopped meeting is waiting to process: it loaded (or kept) the meeting
        // model already, and restoring now would swap it out from under that
        // job. The last job out restores, whether or not it swapped itself (a
        // chained meeting finds the meeting model already loaded).
        if let Some(processing) = meeting_processing.as_mut() {
            // Never got its turn (cancelled while waiting): leave the queue first.
            drop(processing.queued.take());
        }
        let owns_turn = meeting_processing.as_ref().is_some_and(|p| p.active.is_some()) || crate::meeting_job::idle();
        if is_meeting && owns_turn {
            if let Some((engine, model, force_cpu)) = take_dictation_model_to_restore() {
                if let Err(error) = super::meeting_import::load_import_engine(
                    engine,
                    &restore_whisper,
                    worker_state.gguf_manager(engine).as_ref(),
                    model.as_deref(),
                    force_cpu,
                ) {
                    log::warn!("[MEETING] Could not reload the dictation model: {error}");
                }
            }
        }
        // The unload waits for no model operation, transition or meeting job
        // to be active, so this stop lets go of its own first.
        drop((_operation, transition, meeting_processing));
        release_models_after_stop(&worker_state, &app_for_final, meeting_engine);
        result
    })
    .await;
    let outcome = task.unwrap_or_else(|e| Err(format!("stop_recording task failed: {}", e)));
    log_stop_step(started, "returned to the app");

    match outcome {
        Ok(mut outcome) => {
            // A dictation with text is what the UI pastes next: allow one paste.
            if outcome.kind == RecordingKind::Dictation && !outcome.too_short && !outcome.transcript.trim().is_empty() {
                outcome.paste_token = Some(mint_paste_grant());
                if let Some(window) = target_window {
                    outcome.target_window = window.await.ok().flatten();
                }
            }
            Ok(CommandResult::ok(outcome))
        }
        Err(message) => Ok(CommandResult::err("recording_stop_failed", message)),
    }
}

/// The dictation model (engine, model, on the CPU) a meeting's model replaced
/// on the same engine. Shared, not per stop: a second meeting stopped while
/// the first processes finds the meeting model already loaded, and it is the
/// last of them that puts the dictation model back.
static DICTATION_MODEL_TO_RESTORE: std::sync::Mutex<Option<(ASREngine, Option<String>, bool)>> =
    std::sync::Mutex::new(None);

/// Notes the dictation model a meeting is about to replace. The first note
/// stands: a later meeting's "preview" may already be the meeting model.
pub(crate) fn remember_dictation_model(engine: ASREngine, model: Option<String>, force_cpu: bool) {
    DICTATION_MODEL_TO_RESTORE
        .lock_or_recover()
        .get_or_insert((engine, model, force_cpu));
}

/// The dictation model to put back, once no other stopped meeting waits to process.
pub(crate) fn take_dictation_model_to_restore() -> Option<(ASREngine, Option<String>, bool)> {
    if crate::meeting_job::recorded_jobs_waiting() {
        return None;
    }
    DICTATION_MODEL_TO_RESTORE.lock_or_recover().take()
}

/// Whether `engine`'s loaded model runs on the CPU (the user turned the GPU off).
fn loaded_on_cpu(
    engine: ASREngine,
    whisper: &Arc<std::sync::Mutex<crate::whisper::WhisperManager>>,
    gguf: Option<&Arc<std::sync::Mutex<crate::gguf_asr::GgufAsrManager>>>,
) -> bool {
    match engine {
        ASREngine::Whisper => whisper.lock_or_recover().device_key() == crate::gpu::CPU_DEVICE,
        _ => gguf.is_some_and(|g| g.lock_or_recover().device_key() == crate::gpu::CPU_DEVICE),
    }
}

/// After a stop: unload what only this meeting needed, and everything when set
/// to unload right after each transcription. Runs on the stop's worker, so a
/// cancelled command (the control-server client went away) still does it.
fn release_models_after_stop(state: &AudioState, app: &AppHandle, meeting_engine: Option<ASREngine>) {
    state.touch_activity();
    // An engine loaded only for this meeting's pass isn't kept in memory beside
    // the dictation model, unless dictation now uses that engine itself or
    // another meeting is still processing or waiting (the last one unloads).
    // Read the engine first: a lock taken inside an `if let` condition stays
    // held for the whole block, and the tray update below locks it again
    // (this hung the app on the MacBook Air).
    let dictation_engine = *state.active_engine.lock_or_recover();
    if let Some(engine) = meeting_engine_to_unload(meeting_engine, dictation_engine, crate::meeting_job::idle()) {
        if state.unload_engine_if_idle(engine) {
            crate::tray::reconcile_model_loaded_tray(app, state);
        } else {
            log::info!("[MEETING] Kept {engine:?} loaded: a recording or model operation started meanwhile");
        }
    }

    // If configured to unload immediately after each transcription, free VRAM
    // now, unless the next dictation is already recording with it or another
    // meeting is still processing or waiting for it.
    if state.auto_unload_seconds.load(Ordering::Relaxed) == 1
        && state.recording_handle.lock_or_recover().is_none()
        && crate::meeting_job::idle()
    {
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

#[cfg(test)]
mod capture_pipeline_tests;

#[cfg(test)]
mod meeting_save_regression_tests {
    use super::*;
    use crate::diarization::DiarizedTurn;

    fn you(start_ms: u64, end_ms: u64, text: &str) -> DiarizedTurn {
        DiarizedTurn {
            speaker_id: "you".into(),
            speaker_name: "You".into(),
            start_ms,
            end_ms,
            channel: 0,
            text: text.into(),
            snippet_path: None,
            candidate_snippets: Vec::new(),
            current_snippet_idx: 0,
        }
    }

    fn silent_wav(path: &Path, ms: u32) {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        for _ in 0..(16 * ms * 2) {
            w.write_sample(0i16).unwrap();
        }
        w.finalize().unwrap();
    }

    struct Fixture {
        root: std::path::PathBuf,
        audio_dir: std::path::PathBuf,
        part2: std::path::PathBuf,
        joined: std::path::PathBuf,
        conn: rusqlite::Connection,
        pending: crate::meeting_continuation::Pending,
    }

    /// Meeting #id holding a 60 s part 1, a 30 s part 2 capture, and their
    /// joined recording (60 s + 1 s gap + 30 s).
    fn fixture(label: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("taurscribe-{label}-{:016x}", rand::random::<u64>()));
        let audio_dir = root.join("audio");
        std::fs::create_dir_all(&audio_dir).unwrap();
        let part2 = root.join("capture.wav");
        silent_wav(&part2, 30_000);
        let joined = audio_dir.join("joined.wav");
        silent_wav(&joined, 91_000);
        let conn = crate::test_support::meetings_db();
        let id = crate::commands::meetings::insert_meeting(
            &conn,
            &crate::commands::meetings::NewMeeting {
                title: "Standup",
                platform: "meet",
                app_name: "Chrome",
                url: "https://meet.google.com/abc",
                duration_ms: 60_000,
                audio_path: Some(&root.join("part1.webm").to_string_lossy()),
                transcript_raw: "part one",
                turns: &[you(0, 60_000, "part one")],
                ..Default::default()
            },
        )
        .unwrap();
        let pending = crate::meeting_continuation::Pending {
            meeting_id: id,
            call_key: "meet|chrome|https://meet.google.com/abc".into(),
            wav: root.join("continuation/meeting.wav"),
            ended_at: 0,
            duration_ms: 60_000,
        };
        Fixture {
            root,
            audio_dir,
            part2,
            joined,
            conn,
            pending,
        }
    }

    fn save(f: &Fixture, per_turn: bool) -> Result<super::capture_plan::SavedRecording, String> {
        let turns = [you(0, 60_000, "part one"), you(61_000, 91_000, "part two")];
        super::capture_plan::save_continued_meeting(
            &f.conn,
            &f.audio_dir,
            &f.pending,
            &f.joined,
            91_000,
            "part one part two",
            &turns,
            &f.part2,
            "live part two",
            per_turn,
            crate::commands::meetings::NewMeeting {
                title: "Standup",
                platform: "meet",
                app_name: "Chrome",
                url: "https://meet.google.com/abc",
                ..Default::default()
            },
        )
    }

    #[test]
    fn a_continuation_replaces_the_meeting_it_continues() {
        let f = fixture("continued-save");
        let saved = save(&f, true).unwrap();
        let (duration, audio): (i64, String) = f
            .conn
            .query_row(
                "SELECT duration_ms, audio_path FROM meetings WHERE id=?1",
                [saved.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let _ = std::fs::remove_dir_all(&f.root);
        assert_eq!(saved.id, f.pending.meeting_id);
        assert_eq!(saved.audio, f.joined);
        assert_eq!((duration, audio), (91_000, f.joined.to_string_lossy().into_owned()));
    }

    /// The continued meeting was deleted while part 2 processed: part 2 is
    /// saved alone with its own audio, turns and text instead of being lost.
    #[test]
    fn continuing_a_deleted_meeting_still_saves_the_new_recording() {
        let f = fixture("deleted-continuation");
        f.conn
            .execute("DELETE FROM meeting_turns WHERE meeting_id=?1", [f.pending.meeting_id])
            .unwrap();
        f.conn
            .execute("DELETE FROM meetings WHERE id=?1", [f.pending.meeting_id])
            .unwrap();
        let saved = save(&f, true).unwrap();
        let row: (i64, String, String) = f
            .conn
            .query_row(
                "SELECT duration_ms, audio_path, transcript_raw FROM meetings WHERE id=?1",
                [saved.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        let turns = crate::commands::meetings::stored_turns(&f.conn, saved.id).unwrap();
        let audio_exists = saved.audio.exists();
        let in_audio_dir = saved.audio.parent() == Some(f.audio_dir.as_path());
        let deleted_still_there: i64 = f
            .conn
            .query_row(
                "SELECT COUNT(*) FROM meetings WHERE id=?1",
                [f.pending.meeting_id],
                |r| r.get(0),
            )
            .unwrap();
        let meeting_count: i64 = f
            .conn
            .query_row("SELECT COUNT(*) FROM meetings", [], |r| r.get(0))
            .unwrap();
        let identity: (String, String, String, String) = f
            .conn
            .query_row(
                "SELECT title, platform, app_name, url FROM meetings WHERE id=?1",
                [saved.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        let turn_text: String = f
            .conn
            .query_row("SELECT text FROM meeting_turns WHERE meeting_id=?1", [saved.id], |r| {
                r.get(0)
            })
            .unwrap();
        let own_audio = std::fs::read(&saved.audio).unwrap();
        let part2_audio = std::fs::read(&f.part2).unwrap();
        // Without per-turn text, the recording's own live text is used.
        f.conn.execute("DELETE FROM meetings", []).unwrap();
        let live = save(&f, false).unwrap();
        let live_text: String = f
            .conn
            .query_row("SELECT transcript_raw FROM meetings WHERE id=?1", [live.id], |r| {
                r.get(0)
            })
            .unwrap();
        let _ = std::fs::remove_dir_all(&f.root);
        assert_ne!(saved.id, f.pending.meeting_id);
        assert!(audio_exists && in_audio_dir, "part 2's own audio copy is missing");
        assert_ne!(saved.audio, f.joined);
        assert_eq!(
            row,
            (
                30_000,
                saved.audio.to_string_lossy().into_owned(),
                "part two".to_string()
            )
        );
        assert_eq!(turns.len(), 1);
        assert_eq!((turns[0].2, turns[0].3), (0, 30_000));
        assert_eq!(deleted_still_there, 0);
        assert_eq!(meeting_count, 1);
        assert_eq!(
            identity,
            (
                "Standup".to_string(),
                "meet".to_string(),
                "Chrome".to_string(),
                "https://meet.google.com/abc".to_string(),
            )
        );
        assert_eq!(turn_text, "part two");
        assert_eq!(own_audio, part2_audio);
        assert_eq!(live_text, "live part two");
    }

    #[test]
    fn the_meeting_model_stays_loaded_while_another_meeting_needs_it() {
        // Live preview on Whisper, meeting pass on Granite.
        assert_eq!(
            meeting_engine_to_unload(Some(ASREngine::Granite), ASREngine::Whisper, true),
            Some(ASREngine::Granite)
        );
        // Another stopped meeting is queued or processing: keep it.
        assert_eq!(
            meeting_engine_to_unload(Some(ASREngine::Granite), ASREngine::Whisper, false),
            None
        );
        // Dictation uses that engine itself, or no engine was swapped in.
        assert_eq!(
            meeting_engine_to_unload(Some(ASREngine::Granite), ASREngine::Granite, true),
            None
        );
        assert_eq!(meeting_engine_to_unload(None, ASREngine::Whisper, true), None);
    }

    #[test]
    fn a_saved_meetings_capture_is_not_kept_for_its_warnings() {
        // Saved meeting with capture warnings: the meeting owns a copy.
        assert!(!keeps_capture(RecordingKind::Meeting, true, true, false, false));
        // Not saved (no id): the capture stays as the only copy.
        assert!(keeps_capture(RecordingKind::Meeting, true, false, false, false));
        // Dictation rules are unchanged.
        assert!(keeps_capture(RecordingKind::Dictation, true, false, false, false));
        assert!(keeps_capture(RecordingKind::Dictation, false, false, true, false));
        assert!(keeps_capture(RecordingKind::Dictation, false, false, false, true));
        assert!(!keeps_capture(RecordingKind::Dictation, false, false, false, false));
    }
}

#[cfg(test)]
mod mic_wait_tests {
    use super::MicWait;
    use std::time::{Duration, Instant};

    #[test]
    fn a_mic_that_sends_sound_at_once_never_says_connecting() {
        let opened = Instant::now();
        let mut mic = MicWait::new(opened);
        assert_eq!(mic.update(true, opened + Duration::from_millis(30)), None);
        assert_eq!(
            mic.update(false, opened + Duration::from_secs(2)),
            None,
            "later silence is just silence"
        );
    }

    #[test]
    fn a_silent_mic_says_connecting_until_its_first_sound() {
        let opened = Instant::now();
        let mut mic = MicWait::new(opened);
        assert_eq!(
            mic.update(false, opened + Duration::from_millis(100)),
            None,
            "a short gap shows nothing"
        );
        assert_eq!(mic.update(false, opened + Duration::from_millis(300)), Some(true));
        assert_eq!(
            mic.update(false, opened + Duration::from_millis(600)),
            None,
            "said once"
        );
        assert_eq!(mic.update(true, opened + Duration::from_millis(1100)), Some(false));
        assert!(!mic.shown);
        assert_eq!(mic.update(false, opened + Duration::from_secs(3)), None);
    }
}
