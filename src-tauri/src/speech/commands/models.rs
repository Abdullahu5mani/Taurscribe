use crate::app::lock::Recover as _;
use crate::app::state::AudioState;
use crate::app::tray;
use crate::app::types::{ASREngine, CommandResult};
use crate::speech::gguf_asr::{self, GgufModelInfo, GgufStatus, COHERE_MODELS, GRANITE_MODELS};
use crate::speech::whisper;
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
    let model_id = crate::speech::commands::model_registry::whisper_list_id(&model_id).unwrap_or(model_id);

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

    let model_operation = state.begin_exclusive_model_operation()?;

    // 2. Atomically claim the loading slot — bail if another load is already in flight.
    //    The guard clears it however the load ends (error, panic, dropped future).
    let Ok(loading) = crate::app::state::EngineLoadingGuard::acquire(&state) else {
        return Ok(CommandResult::err(
            "engine_loading",
            "A model is already loading — please wait",
        ));
    };

    // A dictation for this same model may start while it loads (see
    // `AudioState::join_model_load`); it hears the outcome below.
    let progress = model_operation.announce_load(ASREngine::Whisper, Some(&model_id));
    // The tray says "Loading…" until the load ends (`update_tray_model_item`).
    crate::app::tray::refresh(&app);

    log::info!(
        "[INFO] Switching to Whisper model: {}{}",
        model_id,
        if force_cpu { " [CPU-only]" } else { "" }
    );
    crate::app::memory::log_process_memory("switch_model command start");

    let gguf_arcs: Vec<_> = [ASREngine::Granite, ASREngine::Cohere]
        .into_iter()
        .filter_map(|engine| state.gguf_manager(engine).map(|m| (engine, m)))
        .collect();
    let whisper_arc = state.whisper.clone();
    let active_engine_arc = state.active_engine.clone();
    let mid = model_id.clone();

    let (worker_state, worker_app) = ((*state).clone(), app.clone());

    tauri::async_runtime::spawn_blocking(move || {
        // The worker owns the exclusive model operation and the loading flag,
        // and reports the outcome itself: a command future dropped mid-load
        // can't open the gate (or leave engine_loading set) while this thread
        // is still swapping engines.
        let model_operation = model_operation;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            // Resolve before locking: GPU detection can shell out.
            let target_key = crate::speech::gpu::Target::resolve(force_cpu).key();
            // 3. Check what is currently loaded (each lock taken and released alone).
            let active = *active_engine_arc.lock_or_recover();
            let gguf_loaded: Vec<_> = gguf_arcs
                .iter()
                .filter(|(_, m)| m.lock_or_recover().get_status().loaded)
                .collect();

            // Held from here through initialize(), like a load beside a recording:
            // a dictation that joins queues behind it on this lock. Order: Whisper,
            // then the GGUF engines (the same as spawn_background_model_load).
            let mut whisper = whisper_arc.lock_or_recover();
            let whisper_current = whisper.get_current_model().cloned();
            let same_device = whisper.device_key() == target_key;
            if let Some(progress) = &progress {
                progress.holds_engine(&mid);
            }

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
            let res = whisper.initialize(Some(&mid), force_cpu);
            drop(whisper);
            if res.is_ok() {
                *active_engine_arc.lock_or_recover() = ASREngine::Whisper;
            }
            res
        }))
        .map_err(|_| "switch_model task failed: the model load panicked".to_string());
        drop(loading);
        let (state, app) = (worker_state, worker_app);
        let load_error = load_error(&result);

        let response = match result {
            Ok(Ok(msg)) => {
                mark_asr_loaded(&state);
                tray::update_tray_model_item(&app, true);
                crate::app::memory::log_process_memory("switch_model command success");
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
                crate::app::memory::log_process_memory("switch_model command error");
                Ok(CommandResult::err(code, e))
            }
            Err(join_err) => {
                tray::reconcile_model_loaded_tray(&app, &state);
                crate::app::memory::log_process_memory("switch_model command join_error");
                Ok(CommandResult::err("model_load_failed", join_err))
            }
        };
        // Held until the outcome is recorded, so nothing unloads the model before
        // it is marked loaded.
        if model_operation.finish_load() {
            let model = state.whisper_snapshot().model.or(Some(model_id));
            emit_joined_load_result(&app, model, load_error);
        }
        response
    })
    .await
    .unwrap_or_else(|e| {
        Ok(CommandResult::err(
            "model_load_failed",
            format!("switch_model task failed: {e}"),
        ))
    })
}

/// Async with the scan on a worker: a sync command runs on the UI thread, and
/// the models folder can sit on a slow external drive (audit F22).
#[tauri::command]
pub async fn list_granite_models() -> Result<Vec<GgufModelInfo>, String> {
    tauri::async_runtime::spawn_blocking(|| gguf_asr::list_available(GRANITE_MODELS))
        .await
        .map_err(|e| e.to_string())?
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
pub async fn list_cohere2_models() -> Result<Vec<GgufModelInfo>, String> {
    tauri::async_runtime::spawn_blocking(|| gguf_asr::list_available(COHERE_MODELS))
        .await
        .map_err(|e| e.to_string())?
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

/// Tells a dictation that started during this load how it went, the way a
/// load beside a recording does (`recording-model-loading`).
fn emit_joined_load_result(app: &tauri::AppHandle, model_id: Option<String>, error: Option<String>) {
    use tauri::Emitter as _;
    let _ = app.emit(
        crate::app::events::RECORDING_MODEL_LOADING,
        serde_json::json!({ "loading": false, "model_id": model_id, "error": error }),
    );
}

fn load_error(result: &Result<Result<String, String>, String>) -> Option<String> {
    match result {
        Ok(Ok(_)) => None,
        Ok(Err(error)) | Err(error) => Some(error.clone()),
    }
}

/// A speech model just finished loading: mark it loaded and restart the
/// inactivity clock, so the auto-unload watchdog (lib.rs) counts from now
/// instead of from an earlier engine's last use, or never (a cleared clock).
fn mark_asr_loaded(state: &AudioState) {
    state.model_loaded.store(true, Ordering::Relaxed);
    state.touch_activity();
    crate::app::low_memory::clear_deferred_load();
}

/// Nothing dictated for this long before the chosen model is loaded again.
const RETURN_AFTER_IDLE: u64 = 60;

/// Goes back to the chosen model once the memory it needs is free again
/// (gguf_asr.rs ran a smaller one meanwhile). Called every 30 s; does nothing
/// while the app is in use.
pub(crate) fn return_to_chosen_model(app: &tauri::AppHandle) {
    use tauri::Manager as _;
    let state = app.state::<AudioState>();
    let engine = *state.active_engine.lock_or_recover();
    let Some(manager) = state.gguf_manager(engine) else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let idle = now.saturating_sub(state.last_activity_timestamp.load(Ordering::Relaxed)) >= RETURN_AFTER_IDLE
        && state.recording_handle.lock_or_recover().is_none()
        && state.manual_model_unload_available();
    let wanted = || match manager.try_lock() {
        Ok(manager) => manager.can_return_to_chosen(),
        Err(_) => false,
    };
    if !idle || !wanted() {
        return;
    }
    let Ok(operation) = state.begin_exclusive_model_operation() else {
        return;
    };
    let Ok(loading) = crate::app::state::EngineLoadingGuard::acquire(&state) else {
        return;
    };
    // A dictation that starts now joins this load (see `init_gguf`).
    let model = state.gguf_snapshot(engine).and_then(|s| s.model_id);
    let progress = operation.announce_load(engine, model.as_deref());
    tray::refresh(app);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut manager = manager.lock_or_recover();
        if let (Some(progress), Some(id)) = (&progress, model.as_deref()) {
            progress.holds_engine(id);
        }
        log::info!("[MEMORY] Enough memory is free again: going back to the chosen speech model");
        manager.return_to_chosen()
    }))
    .map_err(|_| "The model load panicked".to_string());
    drop(loading);
    let error = load_error(&result);
    match &error {
        // The activity clock stays: nobody used the model, so idle unload still counts from the last dictation.
        None => state.model_loaded.store(true, Ordering::Relaxed),
        Some(error) => log::warn!("[MEMORY] Could not go back to the chosen speech model: {error}"),
    }
    tray::reconcile_model_loaded_tray(app, &state);
    if operation.finish_load() {
        emit_joined_load_result(app, model, error);
    }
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
    let model_operation = state.begin_exclusive_model_operation()?;
    // Cleared however the load ends (error, panic, dropped future).
    let Ok(loading) = crate::app::state::EngineLoadingGuard::acquire(&state) else {
        return Ok(CommandResult::err(
            "engine_loading",
            "A model is already loading — please wait",
        ));
    };
    // A dictation for this same model may start while it loads (see
    // `AudioState::join_model_load`); it hears the outcome below.
    let progress = model_operation.announce_load(engine, model_id.as_deref());
    // The tray says "Loading…" until the load ends (`update_tray_model_item`).
    crate::app::tray::refresh(&app);
    let requested_id = model_id.clone();
    let target = state.gguf_manager(engine).expect("GGUF engine");
    let others: Vec<_> = [ASREngine::Granite, ASREngine::Cohere]
        .into_iter()
        .filter(|e| *e != engine)
        .filter_map(|e| state.gguf_manager(e))
        .collect();
    let whisper = state.whisper.clone();
    let active = state.active_engine.clone();
    let force_cpu = !use_gpu.unwrap_or(true);
    let (worker_state, worker_app) = ((*state).clone(), app.clone());
    tauri::async_runtime::spawn_blocking(move || {
        // The worker owns the exclusive model operation and the loading flag,
        // and reports the outcome itself (see switch_model).
        let model_operation = model_operation;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            // Resolve before locking: GPU detection can shell out. Read the
            // active engine first too: never wait on it with an engine held.
            let target_key = crate::speech::gpu::Target::resolve(force_cpu).key();
            let active_now = *active.lock_or_recover();
            // Held from the check through initialize(), like a load beside a
            // recording: a dictation that joins queues behind it on this lock.
            // Order: target, then Whisper, then the other GGUF engine (the same
            // as spawn_background_model_load).
            let mut manager = target.lock_or_recover();
            let status = manager.get_status();
            let same_model = model_id.is_none() || status.model_id.as_deref() == model_id.as_deref();
            let same_device = manager.device_key() == target_key;
            if status.loaded && same_model && same_device && active_now == engine {
                if let (Some(progress), Some(id)) = (&progress, status.model_id.as_deref()) {
                    progress.holds_engine(id);
                }
                return Ok("Already loaded".to_string());
            }
            // A model that isn't on disk must not cost the engine that works.
            let resolved = manager.resolve_model(model_id.as_deref())?;
            if let Some(progress) = &progress {
                progress.holds_engine(resolved.0.id);
            }
            whisper.lock_or_recover().unload();
            for other in &others {
                other.lock_or_recover().unload();
            }
            let message = manager.initialize(model_id.as_deref(), force_cpu)?;
            drop(manager);
            *active.lock_or_recover() = engine;
            Ok::<_, String>(message)
        }))
        .map_err(|_| "The model load panicked".to_string());
        drop(loading);
        let (state, app) = (worker_state, worker_app);
        let load_error = load_error(&result);
        let response = match result {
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
        };
        if model_operation.finish_load() {
            let model = state.gguf_snapshot(engine).and_then(|s| s.model_id).or(requested_id);
            emit_joined_load_result(&app, model, load_error);
        }
        response
    })
    .await
    .unwrap_or_else(|e| Ok(CommandResult::err("model_load_failed", e.to_string())))
}

#[cfg(test)]
mod model_switch_tests {
    use super::*;
    use crate::speech::commands::model_registry::whisper_list_id;
    use crate::speech::whisper::WhisperManager;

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
        assert_eq!(
            whisper_list_id("whisper-large-v3-turbo-q5_0").as_deref(),
            Some("large-v3-turbo-q5_0")
        );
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
        assert!(
            err.contains("ggml-base.en.bin") && err.contains("isn't downloaded"),
            "{err}"
        );
        std::fs::remove_dir_all(&dir).unwrap();

        let src = include_str!("models.rs");
        let from = src.find("pub async fn switch_model(").unwrap();
        let body = &src[from..from + src[from..].find("pub fn list_granite_models").unwrap()];
        let check = body
            .find("WhisperManager::model_file(")
            .expect("file check in switch_model");
        let unload = body
            .find("manager.lock_or_recover().unload()")
            .expect("GGUF unload in switch_model");
        assert!(check < unload, "the file is checked before other engines are unloaded");
    }

    /// `init_gguf` resolves the target model on disk before it unloads the
    /// other engines, so a missing model leaves the working one loaded.
    #[test]
    fn a_missing_gguf_model_is_reported_before_anything_is_unloaded() {
        let src = include_str!("models.rs");
        let from = src.find("async fn init_gguf(").unwrap();
        let body = &src[from..from + src[from..].find("mod model_switch_tests").unwrap()];
        let check = body.find("manager.resolve_model(").expect("model check in init_gguf");
        let unload = body
            .find("whisper.lock_or_recover().unload()")
            .expect("Whisper unload in init_gguf");
        assert!(
            check < unload,
            "the model is resolved before other engines are unloaded"
        );
    }

    /// Every successful speech-model load restarts the auto-unload clock.
    #[test]
    fn a_finished_load_restarts_the_inactivity_clock() {
        let state = AudioState::new(
            WhisperManager::new(),
            crate::speech::gguf_asr::GgufAsrManager::granite(),
            crate::speech::vad::VADManager::new(),
            crate::speech::gguf_asr::GgufAsrManager::cohere(),
        );
        assert_eq!(state.last_activity_timestamp.load(Ordering::Relaxed), 0);
        mark_asr_loaded(&state);
        assert!(state.model_loaded.load(Ordering::Relaxed));
        assert!(state.last_activity_timestamp.load(Ordering::Relaxed) > 0);

        let src = include_str!("models.rs");
        let from = src.find("pub async fn switch_model(").unwrap();
        let body = &src[from..from + src[from..].find("pub fn list_granite_models").unwrap()];
        assert!(
            body.contains("mark_asr_loaded(&state)"),
            "switch_model marks the load like init_gguf"
        );
    }
}
