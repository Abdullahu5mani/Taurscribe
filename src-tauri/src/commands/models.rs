use crate::gguf_asr::{self, GgufModelInfo, GgufStatus, COHERE_MODELS, GRANITE_MODELS};
use crate::lock::Recover as _;
use crate::state::AudioState;
use crate::tray;
use crate::types::{ASREngine, CommandResult};
use crate::whisper;
use std::sync::atomic::Ordering;
use tauri::State;

/// List all available AI models found in the models folder
#[tauri::command]
pub async fn list_models() -> Result<Vec<whisper::ModelInfo>, String> {
    tauri::async_runtime::spawn_blocking(whisper::WhisperManager::list_available_models)
        .await
        .map_err(|e| format!("list_models task failed: {e}"))?
}

/// Ask which model is currently loaded (from the status snapshot, so it never
/// waits for a transcription that holds the Whisper lock).
#[tauri::command]
pub async fn get_current_model(state: State<'_, AudioState>) -> Result<Option<String>, String> {
    Ok(state.whisper_snapshot().model)
}

/// Command to swap the AI model (e.g. from Tiny to Large)
///
/// macOS fix: Made async with spawn_blocking because loading/unloading heavy
/// ML models blocks for seconds. Tauri 2 runs sync commands on the macOS
/// AppKit main thread, which would freeze the entire window.
#[tauri::command]
pub async fn switch_model(
    state: State<'_, AudioState>,
    app: tauri::AppHandle,
    model_id: String,
    use_gpu: Option<bool>,
) -> Result<CommandResult<String>, String> {
    let force_cpu = !use_gpu.unwrap_or(true);
    // Settings and setup name models by catalog id ("whisper-tiny-en"); the
    // loader and the rest of the app use the list id ("tiny.en").
    let model_id = crate::commands::model_registry::whisper_list_id(&model_id).unwrap_or(model_id);

    // 1. Safety check: don't switch models while recording.
    {
        let handle = state.recording_handle.lock_or_recover();
        if handle.is_some() {
            return Ok(CommandResult::err(
                "already_recording",
                "Cannot switch models while recording",
            ));
        }
    }

    // A missing file must fail here, before the engine in use is unloaded below.
    if let Err(error) = whisper::WhisperManager::model_file(&model_id) {
        return Ok(CommandResult::err("model_missing", error));
    }

    let _model_operation = state.begin_exclusive_model_operation()?;

    // 2. Atomically claim the loading slot — bail if another load is already in flight.
    if state
        .engine_loading
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Ok(CommandResult::err(
            "engine_loading",
            "A model is already loading — please wait",
        ));
    }

    log::info!(
        "[INFO] Switching to Whisper model: {}{}",
        model_id,
        if force_cpu { " [CPU-only]" } else { "" }
    );
    crate::memory::log_process_memory("switch_model command start");

    let gguf_arcs: Vec<_> = [ASREngine::Granite, ASREngine::Cohere]
        .into_iter()
        .filter_map(|engine| state.gguf_manager(engine).map(|m| (engine, m)))
        .collect();
    let whisper_arc = state.whisper.clone();
    let active_engine_arc = state.active_engine.clone();
    let mid = model_id.clone();

    let result = tauri::async_runtime::spawn_blocking(move || {
        // 3. Check what is currently loaded.
        let whisper_current = whisper_arc.lock_or_recover().get_current_model().cloned();
        let gguf_loaded: Vec<_> = gguf_arcs
            .iter()
            .filter(|(_, m)| m.lock_or_recover().get_status().loaded)
            .collect();
        let active = *active_engine_arc.lock_or_recover();

        let same_device = whisper_arc.lock_or_recover().device_key() == crate::gpu::Target::resolve(force_cpu).key();

        // 4. Skip only if same model, same engine, and same device (a device change must reload).
        if whisper_current.as_deref() == Some(mid.as_str())
            && active == ASREngine::Whisper
            && gguf_loaded.is_empty()
            && same_device
        {
            log::info!("[INFO] Whisper model '{}' is already loaded — skipping reload", mid);
            return Ok("Already loaded".to_string());
        }

        // 5. Unload any competing engines before loading.
        for (engine, manager) in gguf_loaded {
            log::info!("[INFO] Unloading {} before switching to Whisper", engine.label());
            manager.lock_or_recover().unload();
        }

        // 6. Load the requested Whisper model.
        let mut whisper = whisper_arc.lock_or_recover();
        let res = whisper.initialize(Some(&mid), force_cpu);
        if res.is_ok() {
            *active_engine_arc.lock_or_recover() = ASREngine::Whisper;
        }
        res
    })
    .await
    .map_err(|e| format!("switch_model task failed: {}", e));
    state.engine_loading.store(false, Ordering::Relaxed);

    match result {
        Ok(Ok(msg)) => {
            mark_asr_loaded(&state);
            tray::update_tray_model_item(&app, true);
            crate::memory::log_process_memory("switch_model command success");
            Ok(CommandResult::ok(msg))
        }
        Ok(Err(e)) => {
            tray::reconcile_model_loaded_tray(&app, &state);
            let code = if e.to_lowercase().contains("no models")
                || e.to_lowercase().contains("not found")
                || e.to_lowercase().contains("missing")
            {
                "model_missing"
            } else {
                "model_load_failed"
            };
            crate::memory::log_process_memory("switch_model command error");
            Ok(CommandResult::err(code, e))
        }
        Err(join_err) => {
            tray::reconcile_model_loaded_tray(&app, &state);
            crate::memory::log_process_memory("switch_model command join_error");
            Ok(CommandResult::err("model_load_failed", join_err))
        }
    }
}

#[tauri::command]
pub fn list_granite_models() -> Result<Vec<GgufModelInfo>, String> {
    gguf_asr::list_available(GRANITE_MODELS)
}

#[tauri::command]
pub fn get_granite_status(state: State<AudioState>) -> Result<GgufStatus, String> {
    // Sync command (main thread on macOS): read the snapshot, never the engine lock.
    Ok(state.gguf_snapshot(ASREngine::Granite).expect("GGUF engine"))
}

#[tauri::command]
pub async fn init_granite(
    state: State<'_, AudioState>,
    app: tauri::AppHandle,
    model_id: Option<String>,
    use_gpu: Option<bool>,
) -> Result<CommandResult<String>, String> {
    init_gguf(state, app, ASREngine::Granite, model_id, use_gpu).await
}

#[tauri::command]
pub fn list_cohere2_models() -> Result<Vec<GgufModelInfo>, String> {
    gguf_asr::list_available(COHERE_MODELS)
}

#[tauri::command]
pub fn get_cohere2_status(state: State<AudioState>) -> Result<GgufStatus, String> {
    Ok(state.gguf_snapshot(ASREngine::Cohere).expect("GGUF engine"))
}

#[tauri::command]
pub async fn init_cohere2(
    state: State<'_, AudioState>,
    app: tauri::AppHandle,
    model_id: Option<String>,
    use_gpu: Option<bool>,
) -> Result<CommandResult<String>, String> {
    init_gguf(state, app, ASREngine::Cohere, model_id, use_gpu).await
}

/// A speech model just finished loading: mark it loaded and restart the
/// inactivity clock, so the auto-unload watchdog (lib.rs) counts from now
/// instead of from an earlier engine's last use, or never (a cleared clock).
fn mark_asr_loaded(state: &AudioState) {
    state.model_loaded.store(true, Ordering::Relaxed);
    state.touch_activity();
    crate::low_memory::clear_deferred_load();
}

/// Loads a Granite or Cohere model (unloading every other engine first) and
/// makes that engine active. Runs on a blocking thread: loading takes seconds
/// and would otherwise freeze the macOS main thread.
async fn init_gguf(
    state: State<'_, AudioState>,
    app: tauri::AppHandle,
    engine: ASREngine,
    model_id: Option<String>,
    use_gpu: Option<bool>,
) -> Result<CommandResult<String>, String> {
    if state.recording_handle.lock_or_recover().is_some() {
        return Ok(CommandResult::err(
            "already_recording",
            "Cannot switch models while recording",
        ));
    }
    let _model_operation = state.begin_exclusive_model_operation()?;
    if state
        .engine_loading
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Ok(CommandResult::err(
            "engine_loading",
            "A model is already loading — please wait",
        ));
    }
    let target = state.gguf_manager(engine).expect("GGUF engine");
    let others: Vec<_> = [ASREngine::Granite, ASREngine::Cohere]
        .into_iter()
        .filter(|e| *e != engine)
        .filter_map(|e| state.gguf_manager(e))
        .collect();
    let whisper = state.whisper.clone();
    let active = state.active_engine.clone();
    let force_cpu = !use_gpu.unwrap_or(true);
    let result = tauri::async_runtime::spawn_blocking(move || {
        {
            let manager = target.lock().map_err(|e| e.to_string())?;
            let status = manager.get_status();
            let same_model = model_id.is_none() || status.model_id.as_deref() == model_id.as_deref();
            let same_device = manager.device_key() == crate::gpu::Target::resolve(force_cpu).key();
            drop(manager);
            if status.loaded && same_model && same_device && *active.lock_or_recover() == engine {
                return Ok("Already loaded".to_string());
            }
        }
        whisper.lock().map_err(|e| e.to_string())?.unload();
        for other in &others {
            other.lock().map_err(|e| e.to_string())?.unload();
        }
        let message = target
            .lock()
            .map_err(|e| e.to_string())?
            .initialize(model_id.as_deref(), force_cpu)?;
        *active.lock().map_err(|e| e.to_string())? = engine;
        Ok::<_, String>(message)
    })
    .await
    .map_err(|e| e.to_string());
    state.engine_loading.store(false, Ordering::Relaxed);
    match result {
        Ok(Ok(message)) => {
            mark_asr_loaded(&state);
            tray::update_tray_model_item(&app, true);
            Ok(CommandResult::ok(message))
        }
        Ok(Err(error)) => {
            tray::reconcile_model_loaded_tray(&app, &state);
            let code = if error.contains("not downloaded") || error.contains("No ") {
                "model_missing"
            } else if error.starts_with("Not enough free memory") {
                "not_enough_memory"
            } else {
                "model_load_failed"
            };
            Ok(CommandResult::err(code, error))
        }
        Err(error) => {
            tray::reconcile_model_loaded_tray(&app, &state);
            Ok(CommandResult::err("model_load_failed", error))
        }
    }
}

#[cfg(test)]
mod model_switch_tests {
    use super::*;
    use crate::commands::model_registry::whisper_list_id;
    use crate::whisper::WhisperManager;

    fn temp_models_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("taurscribe-switch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Settings and setup name Whisper models by catalog id; the loader must
    /// find the same weights file as for the list id.
    #[test]
    fn catalog_and_list_ids_resolve_to_the_same_whisper_file() {
        assert_eq!(whisper_list_id("whisper-tiny-en").as_deref(), Some("tiny.en"));
        assert_eq!(whisper_list_id("whisper-tiny-en-q5_1").as_deref(), Some("tiny.en-q5_1"));
        assert_eq!(whisper_list_id("whisper-large-v3-turbo-q5_0").as_deref(), Some("large-v3-turbo-q5_0"));
        assert_eq!(whisper_list_id("tiny.en"), None);
        assert_eq!(whisper_list_id("cohere-transcribe-2.0-nano"), None);
        assert_eq!(whisper_list_id("whisper-tiny-en-coreml"), None);

        let dir = temp_models_dir("resolve");
        std::fs::write(dir.join("ggml-tiny.en.bin"), b"").unwrap();
        let by_catalog = WhisperManager::model_file_in(&dir, "whisper-tiny-en").unwrap();
        let by_list = WhisperManager::model_file_in(&dir, "tiny.en").unwrap();
        assert_eq!(by_catalog, dir.join("ggml-tiny.en.bin"));
        assert_eq!(by_catalog, by_list);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `switch_model` checks the file with `model_file` before it unloads the
    /// engine in use, so a missing model fails without side effects.
    #[test]
    fn a_missing_whisper_model_is_reported_before_anything_is_unloaded() {
        let dir = temp_models_dir("missing");
        let err = WhisperManager::model_file_in(&dir, "whisper-base-en").unwrap_err();
        assert!(err.contains("ggml-base.en.bin") && err.contains("isn't downloaded"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();

        let src = include_str!("models.rs");
        let from = src.find("pub async fn switch_model(").unwrap();
        let body = &src[from..from + src[from..].find("pub fn list_granite_models").unwrap()];
        let check = body.find("WhisperManager::model_file(").expect("file check in switch_model");
        let unload = body.find("manager.lock_or_recover().unload()").expect("GGUF unload in switch_model");
        assert!(check < unload, "the file is checked before other engines are unloaded");
    }

    /// Every successful speech-model load restarts the auto-unload clock.
    #[test]
    fn a_finished_load_restarts_the_inactivity_clock() {
        let state = AudioState::new(
            WhisperManager::new(),
            crate::gguf_asr::GgufAsrManager::granite(),
            crate::vad::VADManager::new().unwrap(),
            crate::gguf_asr::GgufAsrManager::cohere(),
        );
        assert_eq!(state.last_activity_timestamp.load(Ordering::Relaxed), 0);
        mark_asr_loaded(&state);
        assert!(state.model_loaded.load(Ordering::Relaxed));
        assert!(state.last_activity_timestamp.load(Ordering::Relaxed) > 0);

        let src = include_str!("models.rs");
        let from = src.find("pub async fn switch_model(").unwrap();
        let body = &src[from..from + src[from..].find("pub fn list_granite_models").unwrap()];
        assert!(body.contains("mark_asr_loaded(&state)"), "switch_model marks the load like init_gguf");
    }
}
