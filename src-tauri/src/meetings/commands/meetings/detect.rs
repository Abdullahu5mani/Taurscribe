use crate::app::error::{AppError, AppResult};
use crate::app::lock::Recover as _;
use crate::app::state::AudioState;
use crate::app::types::CallAudioSource;
use crate::meetings::meeting_detector::{MeetingDetectionStatus, MeetingInfo};
use serde::Deserialize;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, State};

/// The call-audio choice. Unknown names stay the microphone, matching
/// `CallAudioSource::parse` (`dual` and `system` included).
#[derive(Debug, Clone, Copy)]
pub struct AudioSourceMode(CallAudioSource);

impl<'de> Deserialize<'de> for AudioSourceMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self(CallAudioSource::parse(&value)))
    }
}

// ── Meeting Detector Wrapper Commands ───────────────────────────────────────

#[tauri::command]
pub async fn scan_active_meetings(state: State<'_, AudioState>) -> AppResult<Vec<MeetingInfo>> {
    // Scanning blocks (browser accessibility walk, osascript): keep it off the
    // async runtime's workers.
    let detector = state.meeting_detector.clone();
    tauri::async_runtime::spawn_blocking(move || detector.scan())
        .await
        .map_err(|e| format!("scan_active_meetings task failed: {e}"))
        .map_err(AppError::from)
}

#[tauri::command]
pub async fn get_meeting_detection_status(state: State<'_, AudioState>) -> AppResult<MeetingDetectionStatus> {
    Ok(state.meeting_detector.get_status())
}

#[tauri::command]
pub async fn start_meeting_detection(app: AppHandle, state: State<'_, AudioState>) -> AppResult<()> {
    state.meeting_detector.start_watching(app).map_err(AppError::from)
}

#[tauri::command]
pub async fn stop_meeting_detection(app: AppHandle, state: State<'_, AudioState>) -> AppResult<()> {
    state.meeting_detector.stop_watching(&app);
    Ok(())
}

#[tauri::command]
pub async fn set_audio_source_mode(mode: AudioSourceMode, state: State<'_, AudioState>) -> AppResult<()> {
    let source = mode.0;
    *state.audio_source_mode.lock_or_recover() = source;
    log::info!("[INFO] Audio source mode set to: {}", source.as_str());
    Ok(())
}

#[tauri::command]
pub async fn get_audio_source_mode(state: State<'_, AudioState>) -> AppResult<String> {
    Ok(state.audio_source_mode.lock_or_recover().as_str().to_string())
}

#[tauri::command]
pub async fn set_auto_record_meetings(enabled: bool, app: AppHandle, state: State<'_, AudioState>) -> AppResult<()> {
    if state.auto_record_meetings.swap(enabled, Ordering::SeqCst) != enabled {
        let _ = app.emit(crate::app::events::AUTO_RECORD_MEETINGS_CHANGED, enabled);
    }
    log::info!("[INFO] Auto-record meetings set to: {}", enabled);
    Ok(())
}

/// Replaces the websites whose mic use is never a call (settings.json's
/// `meeting_ignored_sites`, saved by the frontend) and ends any detected call
/// on one of them. Returns the list as stored (lowercase hosts, no repeats).
/// Async so it never runs on the main thread: ending a call updates the tray,
/// which waits for the main thread.
#[tauri::command]
pub async fn set_ignored_meeting_sites(
    sites: Vec<String>,
    app: AppHandle,
    state: State<'_, AudioState>,
) -> AppResult<Vec<String>> {
    let saved = crate::meetings::meeting_ignore::set(&sites);
    log::info!(
        "[INFO] Ignored meeting sites: {}",
        if saved.is_empty() {
            "none".to_string()
        } else {
            saved.join(", ")
        }
    );
    state.meeting_detector.end_ignored_calls(&app);
    Ok(saved)
}

#[tauri::command]
pub async fn get_auto_record_meetings(state: State<'_, AudioState>) -> AppResult<bool> {
    Ok(state.auto_record_meetings.load(Ordering::SeqCst))
}

/// Minutes after stopping in which recording the same call again continues the
/// meeting (0 = always save a new meeting).
#[tauri::command]
pub fn get_meeting_continue_minutes() -> u64 {
    crate::meetings::meeting_continuation::window_minutes()
}

#[tauri::command]
pub fn set_meeting_continue_minutes(minutes: u64) -> u64 {
    crate::meetings::meeting_continuation::set_window_minutes(minutes)
}

/// Cosine threshold for recognising Speaker Vault people in new meetings.
#[tauri::command]
pub fn get_speaker_match_threshold() -> f32 {
    crate::meetings::speaker_embedding::match_threshold()
}

/// Returns the threshold actually applied (clamped).
#[tauri::command]
pub fn set_speaker_match_threshold(value: f32) -> f32 {
    crate::meetings::speaker_embedding::set_match_threshold(value)
}
