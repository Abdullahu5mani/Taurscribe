//! Recording commands and the engine behind them, shared by dictation and
//! meetings. This file holds the parts used everywhere; each step has its own.

use crate::app::lock::Recover as _;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::bounded;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    Arc, Mutex,
};
use tauri::{AppHandle, Emitter, State};

use crate::app::state::AudioState;
use crate::app::types::{ASREngine, CommandResult};
use crate::app::utils::{clean_transcript, get_recordings_dir, strip_whitelisted_sound_captions};
use crate::audio::audio_preprocess;
use crate::audio::denoise::Denoiser;
use crate::audio::mic_stream::{CaptureLoss, CaptureMode, MicStream, RecordingHandle, TailFlush};

pub(crate) mod capture_plan;
mod final_pass;
mod live_transcriber;
mod microphone;
mod paste;
mod start;
mod stop;
mod teardown;
mod transcript_merge;
mod writer;

pub(crate) use final_pass::*;
use live_transcriber::*;
pub(crate) use microphone::*;
pub use paste::*;
pub use start::*;
pub use stop::*;
use teardown::*;
pub(crate) use transcript_merge::*;
pub(crate) use writer::*;

pub(crate) use capture_plan::meeting_turn_transcriber;
pub use capture_plan::IN_PERSON_PLATFORM;

/// Name shown in logs and on live transcription chunks.
fn engine_label(engine: ASREngine) -> &'static str {
    engine.label()
}

/// Tells the UI whether a recording is running. Recordings can be started or
/// stopped outside the UI (control server, tray), and the UI's own flag would
/// otherwise go stale and keep showing RECORDING.
fn emit_recording_state(app: &AppHandle, state: &AudioState) {
    let is_recording = state.recording_handle.lock().map(|h| h.is_some()).unwrap_or(false);
    let _ = app.emit(
        crate::app::events::RECORDING_STATE,
        serde_json::json!({
            "is_recording": is_recording,
            "is_dual_channel": is_recording && state.last_recording_is_dual_channel.load(Ordering::SeqCst),
            "is_in_person": is_recording && state.last_recording_is_in_person.load(Ordering::SeqCst),
        }),
    );
}

/// Tells a page that has just loaded about a recording that is already running.
#[cfg(target_os = "windows")]
pub(crate) fn announce_running_recording(app: &AppHandle) {
    use tauri::Manager;
    let state = app.state::<AudioState>();
    if state.recording_handle.lock().is_ok_and(|h| h.is_some()) {
        emit_recording_state(app, &state);
    }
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
        crate::meetings::meeting_continuation::release_recording_claim();
        session_transcript.lock_or_recover().clear();
        if let Some(path) = last_recording_path {
            crate::library::recording_recovery::discard_recording_files(std::path::Path::new(&path));
        }
        teardown_result?;
        Ok::<CommandResult<()>, String>(CommandResult::ok(()))
    })
    .await;
    crate::meetings::meeting_continuation::release_recording_claim();
    result.map_err(|e| format!("cancel_recording task failed: {}", e))?
}

#[tauri::command]
pub fn get_meeting_transcription_model() -> Option<String> {
    capture_plan::meeting_model_setting()
}

#[tauri::command]
pub fn set_meeting_transcription_model(model_id: Option<String>) {
    capture_plan::set_meeting_model(model_id);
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
mod meeting_save_regression_tests;

#[cfg(test)]
mod mic_wait_tests;
