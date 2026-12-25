use super::*;

#[test]
fn a_different_model_of_the_same_engine_is_replaced_not_an_error() {
    assert!(recording_model_needs_load(
        "whisper-large-v3-turbo",
        Some("whisper-small-en")
    ));
    assert!(recording_model_needs_load("whisper-large-v3-turbo", None));
    assert!(!recording_model_needs_load(
        "whisper-large-v3-turbo",
        Some("whisper-large-v3-turbo")
    ));
}

#[test]
fn a_recording_starts_while_its_model_is_still_loading() {
    let state = AudioState::new(
        crate::speech::whisper::WhisperManager::new(),
        crate::speech::gguf_asr::GgufAsrManager::granite(),
        crate::speech::vad::VADManager::new(),
        crate::speech::gguf_asr::GgufAsrManager::cohere(),
    );
    for engine in [ASREngine::Whisper, ASREngine::Granite, ASREngine::Cohere] {
        *state.active_engine.lock().unwrap() = engine;
        // What spawn_background_model_load does: hold the engine through initialize().
        state.engine_loading.store(true, Ordering::Release);
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let loader = {
            let state = state.clone();
            std::thread::spawn(move || {
                let _whisper;
                let _gguf;
                match engine {
                    ASREngine::Whisper => _whisper = Some(state.whisper.lock().unwrap()),
                    ASREngine::Granite => _gguf = Some(state.granite.lock().unwrap()),
                    ASREngine::Cohere => _gguf = Some(state.cohere.lock().unwrap()),
                }
                locked_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            })
        };
        locked_rx.recv().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let starter = {
            let state = state.clone();
            std::thread::spawn(move || {
                reset_engine_context(&state, engine);
                done_tx.send(()).unwrap();
            })
        };
        done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap_or_else(|_| panic!("{engine:?}: the recording waited for the model load"));
        // The UI's status polls read the active engine meanwhile.
        assert!(state.active_engine.try_lock().is_ok(), "{engine:?}");
        release_tx.send(()).unwrap();
        loader.join().unwrap();
        starter.join().unwrap();
        state.engine_loading.store(false, Ordering::Release);
    }
}

#[test]
fn a_failed_meeting_start_removes_the_partial_file_and_waits_for_the_writer() {
    let dir = std::env::temp_dir().join(format!("taurscribe-failed-start-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("meeting_failed.wav");
    std::fs::write(&path, b"partial").unwrap();
    crate::library::recording_recovery::mark_recording_open(&path).unwrap();
    let (file_tx, file_rx) = crossbeam_channel::unbounded::<Vec<f32>>();
    let (whisper_tx, whisper_rx) = crossbeam_channel::unbounded::<Vec<f32>>();
    let started = Arc::new(AtomicBool::new(false));
    let flag = started.clone();
    let writer = std::thread::spawn(move || {
        flag.store(true, Ordering::Relaxed);
        while file_rx.recv().is_ok() {}
        Ok(())
    });
    let transcriber = std::thread::spawn(move || {
        while whisper_rx.recv().is_ok() {}
        None
    });
    let level_stop = Arc::new(AtomicBool::new(false));
    let stop = level_stop.clone();
    let level = std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
    while !started.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    release_failed_start(&path, &level_stop, file_tx, whisper_tx, writer, transcriber, level);
    assert!(!path.exists());
    assert!(!crate::library::recording_recovery::open_marker(&path).exists());
    assert!(level_stop.load(Ordering::Relaxed));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_a_recording_naming_its_engine_and_model_may_share_a_load() {
    // Meetings too: a call that started while the launch model loaded was not recorded.
    assert_eq!(
        joinable_load_request(Some("granite"), Some("granite-speech-5")),
        Some((ASREngine::Granite, "granite-speech-5".to_string()))
    );
    // Whisper catalog ids are matched as the list ids loads use.
    assert_eq!(
        joinable_load_request(Some("whisper"), Some("whisper-tiny-en")),
        Some((ASREngine::Whisper, "tiny.en".to_string()))
    );
    assert_eq!(joinable_load_request(None, Some("g")), None);
    assert_eq!(joinable_load_request(Some("granite"), None), None);
    assert_eq!(joinable_load_request(Some("granite"), Some("  ")), None);
}

/// A dictation that joined a load starts capture without loading anything:
/// the loader holds the engine's lock, so starting the session must not wait
/// on it, and the transcriber's first chunk queues behind the load.
#[test]
fn a_joined_dictation_starts_while_the_loader_holds_the_engine() {
    let state = AudioState::new(
        crate::speech::whisper::WhisperManager::new(),
        crate::speech::gguf_asr::GgufAsrManager::granite(),
        crate::speech::vad::VADManager::new(),
        crate::speech::gguf_asr::GgufAsrManager::cohere(),
    );
    let loading = state.begin_exclusive_model_operation().unwrap();
    state.engine_loading.store(true, Ordering::Release);
    let progress = loading.announce_load(ASREngine::Granite, Some("granite-a")).unwrap();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let loader = {
        let state = state.clone();
        std::thread::spawn(move || {
            let _engine = state.granite.lock().unwrap();
            progress.holds_engine("granite-a");
            locked_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        })
    };
    locked_rx.recv().unwrap();
    let joined = state
        .join_model_load(ASREngine::Granite, "granite-a", std::time::Duration::from_secs(2))
        .unwrap();
    assert!(matches!(joined, crate::app::state::ModelLoadJoin::Joined(_)));
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let starter = {
        let state = state.clone();
        std::thread::spawn(move || {
            reset_engine_context(&state, ASREngine::Granite);
            done_tx.send(()).unwrap();
        })
    };
    done_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the session started without waiting for the load");
    // The live transcriber can't reach the engine until the loader is done.
    assert!(state.granite.try_lock().is_err());
    release_tx.send(()).unwrap();
    loader.join().unwrap();
    starter.join().unwrap();
    state.engine_loading.store(false, Ordering::Release);
    assert!(loading.finish_load());
    drop(joined);
    assert!(state.begin_exclusive_model_operation().is_ok());
}

#[test]
fn a_dictation_may_load_into_an_empty_engine_while_a_meeting_processes() {
    // Audit F3: any unloaded dictation model was refused during processing.
    let state = AudioState::new(
        crate::speech::whisper::WhisperManager::new(),
        crate::speech::gguf_asr::GgufAsrManager::granite(),
        crate::speech::vad::VADManager::new(),
        crate::speech::gguf_asr::GgufAsrManager::cohere(),
    );
    // Nothing in Granite: loading it takes no model from the meeting.
    assert!(!load_would_replace_a_model(
        &state,
        ASREngine::Granite,
        "granite-speech-5"
    ));
    // The meeting's Cohere model is in Cohere: a dictation asking for another
    // Cohere model would replace it, so that is still refused.
    *state.cohere_status.lock().unwrap() = crate::speech::gguf_asr::GgufStatus {
        loaded: true,
        model_id: Some("cohere-transcribe-2.0".into()),
        backend: "test".into(),
    };
    assert!(load_would_replace_a_model(
        &state,
        ASREngine::Cohere,
        "cohere-transcribe-2.0-nano"
    ));
    assert!(!load_would_replace_a_model(
        &state,
        ASREngine::Cohere,
        "cohere-transcribe-2.0"
    ));
}

#[test]
fn a_call_is_recorded_while_another_model_transcribes_the_last_one() {
    assert!(may_start_beside_final_pass(true, true).is_ok());
    assert!(may_start_beside_final_pass(true, false).is_err());
    assert!(may_start_beside_final_pass(false, false).is_ok());
}

/// cpal reports a Mac microphone being unplugged only for a device from its
/// list, which is never equal to what `default_input_device` returns.
#[cfg(target_os = "macos")]
#[test]
fn the_default_microphone_is_opened_as_one_that_reports_being_unplugged() {
    let host = cpal::default_host();
    let Some(default) = host.default_input_device() else {
        return;
    };
    let inner = |device: &cpal::Device| match device.as_inner() {
        cpal::platform::DeviceInner::CoreAudio(device) => device.clone(),
    };
    let listed = |device: &cpal::Device| host.devices().unwrap().any(|d| inner(&d) == inner(device));
    let name = default.name().unwrap();
    let same_name = host
        .devices()
        .unwrap()
        .filter(|d| d.name().is_ok_and(|n| n == name) && d.default_input_config().is_ok())
        .count();
    assert!(!listed(&default));
    let started = std::time::Instant::now();
    let opened = noticing_unplug(&host, default);
    println!("found in {} ms", started.elapsed().as_millis());
    assert_eq!(opened.name().unwrap(), name);
    assert_eq!(listed(&opened), same_name == 1);
}
