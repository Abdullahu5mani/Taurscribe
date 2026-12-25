//! Model unloading, auto-unload and MCP setup commands.
use crate::app::lock::Recover as _;
use crate::app::state::AudioState;
use crate::app::types::{AppState, CommandResult};
use tauri::Emitter;

async fn unload_model_with<F>(state: &AudioState, unload: F) -> Result<CommandResult<String>, String>
where
    F: FnOnce(AudioState) -> Result<Vec<&'static str>, String> + Send + 'static,
{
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

    let state = state.clone();
    let unloaded = tauri::async_runtime::spawn_blocking(move || unload(state))
        .await
        .map_err(|e| format!("unload_current_model task failed: {e}"))??;

    if unloaded.is_empty() {
        Ok(CommandResult::ok("none".to_string()))
    } else {
        Ok(CommandResult::ok(unloaded.join(",")))
    }
}

/// Frees VRAM by unloading every ASR engine that still holds weights (Whisper / Granite /
/// Cohere). Does not depend on `active_engine`, which can disagree with actual load state.
/// Returns a comma-separated list of unloaded engines, or `"none"` if nothing was loaded.
#[tauri::command]
pub async fn unload_current_model(
    state: tauri::State<'_, AudioState>,
    app: tauri::AppHandle,
) -> Result<CommandResult<String>, String> {
    let app_for_unload = app.clone();
    let result = unload_model_with(state.inner(), move |state| {
        crate::app::memory::log_process_memory("unload_current_model start");
        // Unloaded on purpose: a load refused for memory isn't retried after this.
        crate::app::low_memory::clear_deferred_load();
        let unloaded = state.unload_all_loaded_asr()?;
        state
            .last_activity_timestamp
            .store(0, std::sync::atomic::Ordering::Relaxed);
        crate::app::memory::trim_process_memory();
        crate::app::memory::log_process_memory("unload_current_model after trim");
        crate::app::tray::reconcile_model_loaded_tray(&app_for_unload, &state);
        let _ = crate::app::tray::update_tray_icon(&app_for_unload, AppState::Ready);
        Ok(unloaded)
    })
    .await?;

    if result.ok {
        let _ = app.emit(crate::app::events::MODEL_UNLOADED, ());
    }
    Ok(result)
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

#[cfg(test)]
mod unload_async_tests {
    use super::*;
    use crate::speech::gguf_asr::GgufAsrManager;
    use crate::speech::vad::VADManager;
    use crate::speech::whisper::WhisperManager;
    use std::sync::atomic::Ordering;

    fn test_state() -> AudioState {
        AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new(),
            GgufAsrManager::cohere(),
        )
    }

    #[tokio::test]
    async fn unload_runs_off_the_async_worker_so_concurrent_polls_stay_prompt() {
        let state = test_state();
        let async_thread = std::thread::current().id();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let unload = unload_model_with(&state, move |_state| {
            let worker_thread = std::thread::current().id();
            let _ = entered_tx.send(worker_thread);
            release_rx.recv().expect("release unload worker");
            Ok(vec!["whisper", "granite"])
        });

        let state_for_poll = state.clone();
        let concurrent_poll = async move {
            let worker_thread = entered_rx.await.expect("unload entered blocking pool");
            assert_ne!(
                worker_thread, async_thread,
                "heavy model unload must run on the blocking pool, not the async worker thread"
            );
            // Runs on the same single-threaded runtime while the unload closure is blocked.
            assert!(!state_for_poll.any_asr_loaded());
            release_tx.send(()).expect("unblock unload worker");
        };

        let (result, ()) = tokio::join!(unload, concurrent_poll);
        let result = result.expect("unload succeeds");
        assert!(result.ok);
        assert_eq!(result.data.as_deref(), Some("whisper,granite"));
    }

    #[tokio::test]
    async fn unload_rejects_busy_states_without_spawning_blocking_work() {
        let state = test_state();

        state.engine_loading.store(true, Ordering::Relaxed);
        let res = unload_model_with(&state, |_| panic!("must not unload while loading"))
            .await
            .unwrap();
        assert!(!res.ok);
        assert_eq!(res.error.as_ref().map(|e| e.code.as_str()), Some("engine_loading"));
        state.engine_loading.store(false, Ordering::Relaxed);

        let _op = state.begin_model_operation().unwrap();
        let res = unload_model_with(&state, |_| panic!("must not unload while model busy"))
            .await
            .unwrap();
        assert!(!res.ok);
        assert_eq!(res.error.as_ref().map(|e| e.code.as_str()), Some("model_busy"));
        drop(_op);

        let res = unload_model_with(&state, |_| Ok(vec![])).await.unwrap();
        assert!(res.ok);
        assert_eq!(res.data.as_deref(), Some("none"));
    }
}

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
