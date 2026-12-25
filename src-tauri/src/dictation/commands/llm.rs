use crate::app::lock::Recover as _;
use crate::app::state::AudioState;
use crate::dictation::llm::LLMEngine;
use tauri::State;

/// Returns true if the FlowScribe model file exists and can be loaded.
#[tauri::command]
pub async fn check_grammar_llm_available() -> bool {
    // Off the UI thread: it looks on disk (audit F22).
    tauri::async_runtime::spawn_blocking(|| crate::dictation::llm::installed_model().is_some())
        .await
        .unwrap_or(false)
}

#[tauri::command]
pub async fn init_llm(
    state: State<'_, AudioState>,
    use_gpu: bool,
    device_id: Option<String>,
) -> Result<String, String> {
    log::info!("[COMMAND] init_llm requested. use_gpu: {}", use_gpu);

    // One load at a time: a second request waits for the first, then finds it
    // loaded, instead of loading another ~1.5 GB copy and dropping one.
    static LOADING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _loading = LOADING.lock().await;
    // Atomically participate in the same lifecycle gate as model relocation.
    // Checking models_moving alone has a check-then-load race.
    let _model_operation = state.begin_model_operation()?;
    // FlowScribe isn't under the ASR model gate; don't open its weights in a
    // models folder that is being moved.
    if crate::speech::commands::downloader::models_moving() {
        return Err("The models folder is being moved; FlowScribe loads once the move finishes".into());
    }

    let llm_handle = state.llm.clone();
    // The worker owns both guards through publication. Cancelling the command
    // cannot allow a relocation or second load while native loading continues.
    tauri::async_runtime::spawn_blocking(move || {
        let _loading = _loading;
        let _model_operation = _model_operation;
        let mut llm = llm_handle.lock().map_err(|e| e.to_string())?;
        if llm.is_some() {
            return Ok("LLM already initialized".to_string());
        }
        let engine =
            LLMEngine::new_on(use_gpu, device_id.as_deref()).map_err(|e| format!("Failed to load LLM: {e}"))?;
        *llm = Some(engine);
        log::info!("[SUCCESS] Grammar LLM initialized!");
        Ok("Grammar LLM initialized successfully".to_string())
    })
    .await
    .map_err(|e| format!("JoinError: {e}"))?
}

/// Clean up a transcript with FlowScribe.
#[tauri::command]
pub async fn correct_text(
    app: tauri::AppHandle,
    state: State<'_, AudioState>,
    text: String,
    style: Option<String>,
    vocabulary: Option<Vec<String>>,
    app_context: Option<String>,
) -> Result<String, String> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Ok(String::new());
    }
    log::info!("[LLM] correct_text request received. Input length: {}", text.len());
    let llm_handle = state.llm.clone();
    let _model_operation = state.begin_model_operation()?;
    // v3 context: which recognizer produced the text, the clean-up level, the
    // app being typed into (still frontmost at this point) and the dictionary.
    let engine_tag = state.active_engine.lock_or_recover().flowscribe_tag();
    // The Accessibility lookup waits for the main thread (see
    // context::on_main_thread), so do it on the blocking pool, not a Tokio worker.
    let app_category = if let Some(context) = app_context {
        crate::dictation::context::app_category_for(&context)
    } else {
        tauri::async_runtime::spawn_blocking(move || crate::dictation::context::active_app_category(&app))
            .await
            .unwrap_or("generic")
    };
    let mut vocab = crate::dictation::context::load_custom_vocabulary_from_settings().0;
    let extra = vocabulary.unwrap_or_default();
    if extra.len() > 200 || extra.iter().any(|word| word.len() > 480) {
        return Err("Profile vocabulary is too large".into());
    }
    vocab.extend(extra);
    let request = crate::dictation::llm::FlowRequest {
        engine: engine_tag.to_string(),
        level: crate::dictation::llm::level_for_style(style.as_deref()).to_string(),
        app: app_category.to_string(),
        vocab,
        prev: None,
    };

    let output = tauri::async_runtime::spawn_blocking(move || {
        let _model_operation = _model_operation;
        let mut llm_guard = llm_handle.lock().map_err(|e| e.to_string())?;
        if let Some(engine) = llm_guard.as_mut() {
            log::info!(
                "[LLM] Cleaning transcript (engine={}, level={}, app={}, vocab={})",
                request.engine,
                request.level,
                request.app,
                request.vocab.len()
            );
            match engine.clean_transcript(&text, &request) {
                Ok(formatted) => {
                    log::info!("[LLM] Correction finished. Output length: {}", formatted.len());
                    Ok(formatted)
                }
                // The caller keeps its own text and says that this step failed.
                Err(e) => {
                    log::warn!("[LLM] Correction failed: {}", e);
                    Err(e.to_string())
                }
            }
        } else {
            Err("LLM not initialized. Download FlowScribe from the Models tab.".to_string())
        }
    })
    .await
    .map_err(|e| format!("Join Error: {}", e))??;

    Ok(output)
}

#[tauri::command]
pub async fn unload_llm(state: State<'_, AudioState>) -> Result<String, String> {
    let operation = state.begin_model_operation()?;
    let handle = state.llm.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = operation;
        let engine = handle.lock().map_err(|e| e.to_string())?.take();
        let loaded = engine.is_some();
        drop(engine);
        crate::app::memory::trim_process_memory();
        Ok(if loaded {
            "LLM unloaded successfully"
        } else {
            "LLM was not loaded"
        }
        .to_string())
    })
    .await
    .map_err(|e| format!("LLM unload task failed: {e}"))?
}
