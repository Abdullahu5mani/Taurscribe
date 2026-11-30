//! Model unloading, auto-unload and MCP setup commands.
use crate::lock::Recover as _;
use crate::state::AudioState;
use crate::types::{AppState, CommandResult};
use tauri::Emitter;

/// Frees VRAM by unloading every ASR engine that still holds weights (Whisper / Granite /
/// Cohere). Does not depend on `active_engine`, which can disagree with actual load state.
/// Returns a comma-separated list of unloaded engines, or `"none"` if nothing was loaded.
#[tauri::command]
pub async fn unload_current_model(
    state: tauri::State<'_, AudioState>,
    app: tauri::AppHandle,
) -> Result<CommandResult<String>, String> {
    use std::sync::atomic::Ordering;

    // Refuse to unload while a model is actively loading to avoid corrupting engine state.
    if state.engine_loading.load(Ordering::Relaxed) {
        return Ok(CommandResult::err(
            "engine_loading",
            "A model is currently loading — please wait for it to finish",
        ));
    }
    if state.recording_handle.lock_or_recover().is_some() {
        return Ok(CommandResult::err(
            "already_recording",
            "Stop recording before unloading the model",
        ));
    }

    if !state.manual_model_unload_available() {
        return Ok(CommandResult::err(
            "model_busy",
            "Wait until recording and transcription finish before unloading speech models",
        ));
    }
    crate::memory::log_process_memory("unload_current_model start");
    // Unloaded on purpose: a load refused for memory isn't retried after this.
    crate::low_memory::clear_deferred_load();
    let unloaded = state.unload_all_loaded_asr()?;
    state.last_activity_timestamp.store(0, Ordering::Relaxed);
    crate::memory::trim_process_memory();
    crate::memory::log_process_memory("unload_current_model after trim");
    crate::tray::reconcile_model_loaded_tray(&app, &state);
    let _ = app.emit(crate::events::MODEL_UNLOADED, ());
    let _ = crate::tray::update_tray_icon(&app, AppState::Ready);

    if unloaded.is_empty() {
        Ok(CommandResult::ok("none".to_string()))
    } else {
        Ok(CommandResult::ok(unloaded.join(",")))
    }
}

/// Status payload returned to frontend for auto-unload monitoring and countdowns.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AutoUnloadStatus {
    pub timeout_seconds: u64,
    pub remaining_seconds: Option<u64>,
    pub is_loaded: bool,
    pub last_activity_epoch: u64,
}

#[tauri::command]
pub fn set_auto_unload_timeout(state: tauri::State<'_, AudioState>, seconds: u64) -> Result<(), String> {
    state
        .auto_unload_seconds
        .store(seconds, std::sync::atomic::Ordering::Relaxed);
    state.touch_activity();
    Ok(())
}

#[tauri::command]
pub fn get_auto_unload_status(state: tauri::State<'_, AudioState>) -> AutoUnloadStatus {
    use std::sync::atomic::Ordering;
    let timeout_seconds = state.auto_unload_seconds.load(Ordering::Relaxed);
    let last = state.last_activity_timestamp.load(Ordering::Relaxed);
    let is_loaded = state.model_loaded.load(Ordering::Relaxed);

    let remaining_seconds = if is_loaded && timeout_seconds > 1 && last > 0 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let elapsed = now.saturating_sub(last);
        Some(timeout_seconds.saturating_sub(elapsed))
    } else {
        None
    };

    AutoUnloadStatus {
        timeout_seconds,
        remaining_seconds,
        is_loaded,
        last_activity_epoch: last,
    }
}

#[cfg(test)]
mod auto_unload_tests;

/// What an LLM app needs to start Taurscribe's MCP server: this executable plus
/// the `mcp` argument.
#[derive(serde::Serialize)]
pub struct McpSetup {
    pub command: String,
    pub args: Vec<String>,
}

#[tauri::command]
pub fn get_mcp_setup() -> Result<McpSetup, String> {
    let exe = std::env::current_exe().map_err(|e| format!("could not find the Taurscribe executable: {e}"))?;
    Ok(McpSetup {
        command: exe.to_string_lossy().into_owned(),
        args: vec!["mcp".into()],
    })
}
