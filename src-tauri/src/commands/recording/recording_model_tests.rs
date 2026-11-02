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
        crate::whisper::WhisperManager::new(),
        crate::gguf_asr::GgufAsrManager::granite(),
        crate::vad::VADManager::new().unwrap(),
        crate::gguf_asr::GgufAsrManager::qwen3(),
    );
    for engine in [
        ASREngine::Whisper,
        ASREngine::Granite,
        ASREngine::Qwen3,
        ASREngine::Parakeet,
    ] {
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
                    ASREngine::Qwen3 => _gguf = Some(state.qwen3.lock().unwrap()),
                    ASREngine::Parakeet => _gguf = Some(state.parakeet.lock().unwrap()),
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
    crate::recording_recovery::mark_recording_open(&path).unwrap();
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
    assert!(!crate::recording_recovery::open_marker(&path).exists());
    assert!(level_stop.load(Ordering::Relaxed));
    let _ = std::fs::remove_dir_all(&dir);
}
