//! Starting a dictation or a meeting: the model, the session and the capture.

use super::*;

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
    crate::meetings::commands::meeting_import::validate_speaker_hint(speakers)?;
    // Drafting a meeting's action items holds the recorder and the models for
    // minutes after a meeting; pressing the hotkey then failed to start.
    let nuextract = tauri::async_runtime::spawn_blocking(|| {
        crate::meetings::commands::meeting_actions::yield_to_recording(std::time::Duration::from_secs(10))
    })
    .await;
    if matches!(
        nuextract,
        Ok(crate::meetings::commands::meeting_actions::Yield::StillRunning)
    ) {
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
                    Ok(crate::app::state::ModelLoadJoin::Joined(operation)) => (operation, true),
                    Ok(crate::app::state::ModelLoadJoin::Idle(operation)) => (operation, false),
                    Err(message) => return Ok(CommandResult::err("engine_loading", message)),
                }
            }
            None => return Err(busy),
        },
    };
    let _model_operation = Arc::new(model_operation);
    // Guard: reject if already recording (e.g. spam hotkey)
    if state.recording_handle.lock_or_recover().is_some() {
        crate::meetings::meeting_wait::clear_request();
        return Ok(CommandResult::err("already_recording", "Already recording"));
    }
    let mut file_priority = crate::speech::asr_priority::shared().foreground();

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
                    crate::app::events::RECORDING_MODEL_LOADING,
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
            crate::meetings::meeting_continuation::release_recording_claim();
            *worker_state.recording_meeting.lock_or_recover() = None;
        }
        emit_recording_state(&app_handle, &worker_state);
        result
    })
    .await;
    if !matches!(&result, Ok(Ok(_))) {
        crate::meetings::meeting_continuation::release_recording_claim();
        *state_for_event.recording_meeting.lock_or_recover() = None;
        release_meeting_start(&app_for_event, plan.is_meeting());
    }
    result
        .map(|result| match result {
            Ok(message) => {
                emit_recording_state(&app_for_event, &state_for_event);
                if crate::audio::audio_dual_channel::capture_diagnostics().is_some_and(|d| d.active && d.fell_back_to_system) {
                    let _ = app_for_event.emit(crate::app::events::MEETING_AUDIO_STATUS, serde_json::json!({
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
pub(super) const JOIN_LOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The engine and model a recording may share an in-flight load of: only one
/// that names both. A meeting shares it like a dictation does: a call that
/// starts while the launch model loads must be recorded from its first second.
pub(super) fn joinable_load_request(engine: Option<&str>, model_id: Option<&str>) -> Option<(ASREngine, String)> {
    let engine = parse_engine(engine?)?;
    let id = model_id?.trim();
    if id.is_empty() {
        return None;
    }
    // Settings name Whisper models by catalog id; loads use the list id.
    let id = match engine {
        ASREngine::Whisper => {
            crate::speech::commands::model_registry::whisper_list_id(id).unwrap_or_else(|| id.to_string())
        }
        _ => id.to_string(),
    };
    Some((engine, id))
}

pub(super) fn command_for_start_error(message: String) -> CommandResult<String> {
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

pub(super) fn parse_engine(name: &str) -> Option<ASREngine> {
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
pub(super) fn model_is_unloaded(state: &AudioState, engine: ASREngine, model_id: &str) -> Result<bool, String> {
    Ok(recording_model_needs_load(
        model_id,
        loaded_model(state, engine).as_deref(),
    ))
}

/// The model loaded in `engine`, from the status snapshots (never the engine lock).
pub(super) fn loaded_model(state: &AudioState, engine: ASREngine) -> Option<String> {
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
pub(super) fn load_would_replace_a_model(state: &AudioState, engine: ASREngine, model_id: &str) -> bool {
    loaded_model(state, engine).is_some_and(|loaded| loaded != model_id)
}

/// Whether a recording may start while an earlier meeting is transcribed with
/// another model of its engine. A dictation is refused and can be said again;
/// a call can't, so it records with that model for its live text.
pub(super) fn may_start_beside_final_pass(model_in_use: bool, is_meeting: bool) -> Result<(), String> {
    if model_in_use && !is_meeting {
        return Err("Use an already loaded speech model while the previous meeting is being transcribed".into());
    }
    Ok(())
}

/// Whether starting a recording with `requested` must load it. Unlike a queued
/// file job (which must not silently run on a different model), a dictation
/// asks for the model the UI has selected: if another model of the same engine
/// is loaded (a CLI import swapped it, say), load the selected one.
pub(super) fn recording_model_needs_load(requested: &str, loaded: Option<&str>) -> bool {
    loaded != Some(requested)
}

/// Loads `model_id` for `engine` on its own thread while a recording is already
/// capturing. Returns once the thread owns the engine's lock, so the live
/// transcriber (started right after) queues behind the load instead of finding
/// an empty model. The UI hears `recording-model-loading` when it is done or
/// has failed.
pub(super) fn spawn_background_model_load(
    app: &AppHandle,
    state: &AudioState,
    engine: ASREngine,
    model_id: String,
    force_cpu: bool,
    hold: Arc<crate::app::state::ModelOperationGuard>,
) -> Result<(), String> {
    let loading_guard = crate::app::state::EngineLoadingGuard::acquire(state)?;
    let (locked_tx, locked_rx) = std::sync::mpsc::channel::<()>();
    let (app, state) = (app.clone(), state.clone());
    let _ = app.emit(
        crate::app::events::RECORDING_MODEL_LOADING,
        serde_json::json!({ "loading": true, "model_id": model_id }),
    );
    std::thread::Builder::new()
        .name("model-load-during-recording".into())
        .spawn(move || {
            let _hold = hold; // no exclusive model operation may start meanwhile
            let loading_guard = loading_guard;
            let mut gpu_refused = false;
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
                        let message = target.initialize(Some(&model_id), force_cpu)?;
                        gpu_refused = target.gpu_refused();
                        Ok(message)
                    }
                }
            })();
            let _ = locked_tx.send(()); // never leave the starter waiting
            drop(loading_guard);
            match result {
                Ok(_) => {
                    state.model_loaded.store(true, Ordering::Relaxed);
                    state.touch_activity();
                    crate::app::tray::update_tray_model_item(&app, true);
                    let _ = app.emit(
                        crate::app::events::RECORDING_MODEL_LOADING,
                        serde_json::json!({ "loading": false, "model_id": model_id, "gpu_refused": gpu_refused,
                            "reopens": gpu_refused && crate::speech::card_recovery::will_reopen() }),
                    );
                }
                Err(error) => {
                    log::error!("[ERROR] Model load during recording failed: {error}");
                    crate::app::tray::reconcile_model_loaded_tray(&app, &state);
                    let _ = app.emit(
                        crate::app::events::RECORDING_MODEL_LOADING,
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
        && crate::meetings::meeting_job::idle()
        && !crate::files::commands::file_transcription::file_job_active()
        && state.active_model_operations() <= 1
}

/// Starts two-channel meeting capture (mic + the detected meeting app's audio,
/// or all system audio if there is no meeting or its process tap fails).
pub(super) fn start_meeting_capture(
    app_handle: &AppHandle,
    state: &AudioState,
    file_tx: crossbeam_channel::Sender<Vec<f32>>,
    whisper_tx: crossbeam_channel::Sender<Vec<f32>>,
    capture_loss: Arc<CaptureLoss>,
) -> Result<crate::audio::audio_dual_channel::DualChannelCaptureHandle, String> {
    use crate::audio::audio_dual_channel::DualChannelTarget;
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

    match crate::audio::audio_dual_channel::start_dual_channel_capture(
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
            let handle = crate::audio::audio_dual_channel::start_dual_channel_capture(
                DualChannelTarget::System,
                file_tx,
                whisper_tx,
                app_handle.clone(),
                dual_stop,
                meeting_mic,
                capture_loss,
            )?;
            crate::audio::audio_dual_channel::mark_system_fallback();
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
pub(super) fn reset_engine_context(state: &AudioState, engine: ASREngine) {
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
pub(super) fn prepare_session(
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
        if let Err(error) = crate::library::recording_recovery::mark_recording_kind(&path, kind) {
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
pub(super) fn release_failed_start(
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
    crate::library::recording_recovery::discard_recording_files(path);
}

/// Undoes a meeting's start for a recording that ends without a stop (a
/// cancel or a failed start): the live transcript, a meeting dictation, and
/// the wait-for-others request and state.
pub(super) fn release_meeting_start(app: &AppHandle, meeting: bool) {
    if meeting {
        crate::meetings::meeting_live::end(app);
    }
    crate::meetings::meeting_wait::clear_request();
    let _ = crate::meetings::meeting_wait::finish();
    crate::meetings::meeting_wait::emit(app);
}

/// The blocking core of start_recording, run inside spawn_blocking: pick the
/// input, prepare the session, start the writer / transcriber / level threads,
/// then start the capture (mic stream or two-channel meeting capture).
pub(super) fn start_recording_blocking(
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
        crate::library::recording_recovery::note_recorded_call(
            &path,
            &crate::library::recording_recovery::RecordedCall {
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
    let transcriber = LiveTranscriber {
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
        lane: Arc::default(),
    };
    transcriber.open_own_lane(&state, &level_stop);
    let transcriber_thread = transcriber.spawn(whisper_rx, level_stop.clone());
    if setup.meeting_preview {
        crate::meetings::meeting_live::begin(&app_handle, path.clone());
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
            let signal = Arc::new(crate::audio::mic_rescue::Signal::default());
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
        crate::library::recording_recovery::discard_recording_files(&path);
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
pub(super) fn capture_mode(state: &AudioState, audio_source: Option<&str>) -> CaptureMode {
    match audio_source {
        Some(source) => CaptureMode::from_source(source),
        None => CaptureMode::from_source(state.audio_source_mode.lock_or_recover().as_str()),
    }
}
