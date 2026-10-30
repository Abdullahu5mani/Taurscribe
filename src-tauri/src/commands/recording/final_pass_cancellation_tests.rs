use super::*;
use std::sync::atomic::AtomicBool;
#[test]
fn stopping_final_pass_prevents_every_later_chunk_and_the_short_result() {
    for seconds in [10, 600] {
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let result =
            transcribe_final_pass_chunks(&vec![0.; 16000 * seconds], ASREngine::Granite, Some(&cancel), |_| {
                calls += 1;
                cancel.store(true, Ordering::Relaxed);
                Ok("some words".into())
            });
        assert_eq!(calls, 1);
        assert_eq!(result.unwrap_err(), crate::meeting_job::STOPPED);
    }
    let cancel = AtomicBool::new(true);
    assert!(
        transcribe_final_pass_chunks(&[0.; 16], ASREngine::Granite, Some(&cancel), |_| panic!(
            "cancelled job reached native inference"
        ))
        .is_err()
    );
}
#[test]
fn ordinary_final_pass_keeps_all_chunks_and_overlap_merging() {
    let mut calls = 0;
    let text = transcribe_final_pass_chunks(&vec![0.; 16000 * 600], ASREngine::Granite, None, |_| {
        calls += 1;
        Ok(format!("chunk{calls}"))
    })
    .unwrap();
    assert_eq!(calls, 4);
    assert_eq!(text, "chunk1 chunk2 chunk3 chunk4");
}
