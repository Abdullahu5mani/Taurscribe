// TURN_TESTS runs these one at a time, each on its own runtime.
#![allow(clippy::await_holding_lock)]

use super::*;
use crate::audio::audio_preprocess;

fn idle_state() -> AudioState {
    AudioState::new(
        crate::speech::whisper::WhisperManager::new(),
        crate::speech::gguf_asr::GgufAsrManager::granite(),
        crate::speech::vad::VADManager::new(),
        crate::speech::gguf_asr::GgufAsrManager::cohere(),
    )
}

#[tokio::test]
async fn cancel_waiting_file_exits_before_the_busy_model_is_released() {
    let _serial = TURN_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let state = idle_state();
    let busy = state.begin_exclusive_model_operation().unwrap();
    let path = format!("/tmp/waiting-file-{}", rand::random::<u64>());
    let worker = {
        let state = state.clone();
        let path = path.clone();
        tokio::spawn(async move { reserve_file_job(&state, &path, Some("waiting".into()), false).await })
    };
    tokio::task::yield_now().await;
    assert!(cancel_flags().lock().unwrap().contains_key(&path));
    assert!(reserve_file_job(&state, &path, Some("duplicate".into()), false)
        .await
        .is_err());
    cancel_file_transcription(path.clone(), Some("waiting".into()))
        .await
        .unwrap();
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), worker)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(ref error) if error == "Transcription cancelled"));
    assert!(!cancel_flags().lock().unwrap().contains_key(&path));
    drop(busy);
    drop(
        reserve_file_job(&state, &path, Some("retry".into()), false)
            .await
            .unwrap(),
    );
    assert!(!cancel_flags().lock().unwrap().contains_key(&path));
}

#[tokio::test]
async fn abandoned_waiting_request_releases_its_registration() {
    let _serial = TURN_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let state = idle_state();
    let _busy = state.begin_exclusive_model_operation().unwrap();
    let path = format!("/tmp/abandoned-file-{}", rand::random::<u64>());
    let worker = {
        let state = state.clone();
        let path = path.clone();
        tokio::spawn(async move { reserve_file_job(&state, &path, None, false).await })
    };
    tokio::task::yield_now().await;
    assert!(cancel_flags().lock().unwrap().contains_key(&path));
    worker.abort();
    assert!(matches!(worker.await, Err(error) if error.is_cancelled()));
    assert!(!cancel_flags().lock().unwrap().contains_key(&path));
}

#[test]
fn obsolete_registration_cannot_remove_a_successor() {
    let path = format!("/tmp/registration-owner-{}", rand::random::<u64>());
    let first = register_cancel_flag(&path, None).unwrap();
    let old = FileJobRegistration {
        path: path.clone(),
        flag: first,
    };
    unregister_cancel_flag(&path);
    let flag = register_cancel_flag(&path, Some("new".into())).unwrap();
    let current = FileJobRegistration {
        path: path.clone(),
        flag: flag.clone(),
    };
    drop(old);
    assert!(Arc::ptr_eq(&cancel_flags().lock().unwrap()[&path].flag, &flag));
    drop(current);
    assert!(!cancel_flags().lock().unwrap().contains_key(&path));
}

#[test]
fn speech_speed_accumulates_chunks_and_resets_for_each_job() {
    let mut timing = FileTiming::default();
    assert_eq!(timing.snapshot(), (None, None));
    timing.record(16000 * 60, std::time::Duration::from_millis(4000));
    timing.record(16000 * 30, std::time::Duration::from_millis(5000));
    assert_eq!(timing.snapshot(), (Some(90000), Some(9000)));
    assert_eq!(FileTiming::default().snapshot(), (None, None));
    let mut fast = FileTiming::default();
    fast.record(16000, std::time::Duration::from_micros(50));
    assert_eq!(fast.snapshot(), (Some(1000), Some(1)));
}

#[test]
fn detached_file_worker_releases_its_registration() {
    let path = format!("/tmp/file-registration-{}", rand::random::<u64>());
    let flag = register_cancel_flag(&path, None).unwrap();
    let registration = FileJobRegistration {
        path: path.clone(),
        flag,
    };
    let (release, wait) = std::sync::mpsc::channel();
    let (done, finished) = std::sync::mpsc::channel();
    let worker = tauri::async_runtime::spawn_blocking(move || {
        let registration = registration;
        wait.recv().unwrap();
        drop(registration);
        done.send(()).unwrap();
    });
    drop(worker);
    assert!(register_cancel_flag(&path, None).is_err());
    release.send(()).unwrap();
    finished.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(register_cancel_flag(&path, None).is_ok());
    unregister_cancel_flag(&path);
}

#[test]
fn dc_biased_speech_survives_file_edge_and_energy_gates() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
    let (audio, rate) = crate::audio::audio_decode::decode_audio_mono_f32(&path).unwrap();
    let speech = audio_preprocess::resample_mono_to_16k(&audio, rate).unwrap();
    let mut clean = vec![0.0; 16_000];
    clean.extend(speech);
    clean.extend(vec![0.0; 16_000]);
    let mut biased: Vec<f32> = clean.iter().map(|s| s + 0.05).collect();
    prepare_file_window_edges(&mut clean);
    prepare_file_window_edges(&mut biased);
    let clean = crate::speech::vad::assemble_speech_audio(&clean, None).unwrap();
    let biased = crate::speech::vad::assemble_speech_audio(&biased, None).unwrap();
    assert!(clean.len() > 80_000, "fixture must retain several seconds of speech");
    assert_eq!(clean.len(), biased.len(), "DC bias must not truncate speech");
    assert!(clean.iter().zip(&biased).all(|(a, b)| (a - b).abs() < 0.0001));
}

#[test]
fn same_path_jobs_cannot_replace_each_others_progress_identity() {
    let path = format!("/tmp/taurscribe-file-job-{}", rand::random::<u64>());
    let first = register_cancel_flag(&path, Some("first".into())).unwrap();
    assert!(register_cancel_flag(&path, Some("second".into())).is_err());
    assert_eq!(
        cancel_flags().lock().unwrap().get(&path).unwrap().job_id.as_deref(),
        Some("first")
    );
    unregister_cancel_flag(&path);

    let second = register_cancel_flag(&path, Some("second".into())).unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(
        cancel_flags().lock().unwrap().get(&path).unwrap().job_id.as_deref(),
        Some("second")
    );
    unregister_cancel_flag(&path);
}

#[tokio::test]
async fn delayed_cancellation_cannot_stop_a_successor_at_the_same_path() {
    let path = format!("/tmp/taurscribe-cancel-{}", rand::random::<u64>());
    let first = register_cancel_flag(&path, Some("first".into())).unwrap();
    unregister_cancel_flag(&path);
    let second = register_cancel_flag(&path, Some("second".into())).unwrap();
    cancel_file_transcription(path.clone(), Some("first".into()))
        .await
        .unwrap();
    let successor_cancelled = second.load(Ordering::Relaxed);
    cancel_file_transcription(path.clone(), Some("second".into()))
        .await
        .unwrap();
    let matching_cancelled = second.load(Ordering::Relaxed);
    unregister_cancel_flag(&path);
    assert!(!first.load(Ordering::Relaxed));
    assert!(!successor_cancelled, "a stale request must not cancel a newer run");
    assert!(matching_cancelled, "the matching run must still be cancellable");
}

#[tokio::test]
async fn path_only_cli_cancellation_still_cancels_a_file_job() {
    let path = format!("/tmp/taurscribe-cli-cancel-{}", rand::random::<u64>());
    let flag = register_cancel_flag(&path, None).unwrap();
    cancel_file_transcription(path.clone(), None).await.unwrap();
    unregister_cancel_flag(&path);
    assert!(flag.load(Ordering::Relaxed));
}

#[test]
fn ipc_lock_file_cancel_before_first_window() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
    let mut windows = 0usize;
    let error = stream_file_windows(
        &path,
        16_000 * 30,
        || Err("Transcription cancelled".into()),
        |_, _, _| {
            windows += 1;
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(error, "Transcription cancelled");
    assert_eq!(windows, 0);
}

#[tokio::test]
async fn a_file_waiting_for_its_turn_does_not_hold_the_model_gate() {
    let _serial = TURN_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    // Audit F13: a queued file took the model gate first, then waited up to
    // 30 minutes for the running file, refusing every model switch meanwhile.
    let state = idle_state();
    let running = try_take_file_turn().expect("no file running at the start");
    let path = format!("/tmp/queued-file-{}", rand::random::<u64>());
    let queued = {
        let state = state.clone();
        let path = path.clone();
        tokio::spawn(async move { reserve_file_job(&state, &path, Some("queued".into()), false).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    let switch = state.begin_exclusive_model_operation();
    assert!(
        switch.is_ok(),
        "a model switch must get in while a file only waits its turn"
    );
    drop(switch);
    drop(running);
    let reserved = tokio::time::timeout(std::time::Duration::from_secs(2), queued)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    drop(reserved);
}

#[test]
fn a_waiting_file_takes_the_engine_once_the_recording_lets_go() {
    let engine = std::sync::Arc::new(Mutex::new(7));
    let go = AtomicBool::new(false);
    let held = engine.clone();
    let (locked, ready) = std::sync::mpsc::channel();
    let recording = std::thread::spawn(move || {
        let _guard = held.lock().unwrap();
        locked.send(()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
    });
    ready.recv().unwrap();
    assert_eq!(*lock_engine(&engine, "Whisper", &go).unwrap(), 7);
    recording.join().unwrap();

    // Cancelling ends the wait.
    let _busy = engine.lock().unwrap();
    let cancelled = AtomicBool::new(true);
    assert_eq!(
        lock_engine(&engine, "Whisper", &cancelled).unwrap_err(),
        "Transcription cancelled"
    );
}

/// A file on another device than dictation starts while an earlier recording is
/// still being transcribed; one sharing dictation's model waits.
#[tokio::test]
async fn a_file_on_its_own_device_does_not_wait_for_a_recording() {
    let _serial = TURN_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let state = idle_state();
    let _finishing = state
        .begin_recording_transition()
        .unwrap()
        .into_final_pass(&state.final_passes);
    let path = format!("/tmp/own-device-{}", rand::random::<u64>());
    let wait = std::time::Duration::from_millis(400);
    drop(
        tokio::time::timeout(wait, reserve_file_job(&state, &path, None, true))
            .await
            .expect("it waited")
            .unwrap(),
    );
    assert!(tokio::time::timeout(wait, reserve_file_job(&state, &path, None, false))
        .await
        .is_err());
}
