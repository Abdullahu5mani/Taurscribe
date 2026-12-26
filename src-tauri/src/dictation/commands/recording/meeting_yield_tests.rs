use super::capture_plan::meeting_turn;
use super::*;
use std::sync::atomic::AtomicBool;

#[test]
fn a_meeting_pass_lets_a_dictation_in_between_chunks() {
    let audio = vec![0.0f32; FINAL_PASS_FULL_MAX_SAMPLES + FINAL_PASS_CHUNK_SAMPLES];
    let cancel = Arc::new(AtomicBool::new(false));
    let (chunk_tx, chunk_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let meeting = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            transcribe_final_pass_chunks(&audio, Some(&cancel), |_| {
                let _turn = meeting_turn(crate::speech::asr_priority::shared(), Some(&cancel))?;
                chunk_tx.send(()).unwrap();
                go_rx.recv().unwrap();
                Ok("words".into())
            })
        })
    };
    chunk_rx.recv().unwrap();
    // A dictation starts while the meeting's first chunk runs.
    let dictation = crate::speech::asr_priority::shared().foreground();
    go_tx.send(()).unwrap();
    assert!(
        chunk_rx.recv_timeout(std::time::Duration::from_millis(150)).is_err(),
        "the meeting took its next chunk while a dictation was running"
    );
    drop(dictation);
    chunk_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the meeting resumes after the dictation");
    for _ in 0..8 {
        let _ = go_tx.send(());
    }
    while chunk_rx.recv_timeout(std::time::Duration::from_millis(200)).is_ok() {
        let _ = go_tx.send(());
    }
    assert!(meeting.join().unwrap().is_ok());

    // Cancelling still works while the meeting waits for a dictation.
    let dictation = crate::speech::asr_priority::shared().foreground();
    let cancel = Arc::new(AtomicBool::new(false));
    let waiting = {
        let cancel = cancel.clone();
        std::thread::spawn(move || meeting_turn(crate::speech::asr_priority::shared(), Some(&cancel)).map(|_| ()))
    };
    std::thread::sleep(std::time::Duration::from_millis(80));
    cancel.store(true, Ordering::Relaxed);
    assert!(waiting.join().unwrap().is_err());
    drop(dictation);
}
