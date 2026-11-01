use super::write_until_stopped;
use std::sync::atomic::AtomicBool;

fn writer(path: &std::path::Path) -> hound::WavWriter<std::io::BufWriter<std::fs::File>> {
    hound::WavWriter::create(path, super::recording_spec(1, 8_000)).unwrap()
}

fn run(capacity: u64, batches: Vec<Vec<f32>>) -> (bool, u64, Vec<f32>) {
    let path = std::env::temp_dir().join(format!("taurscribe-writer-{:032x}.wav", rand::random::<u128>()));
    let mut wav = writer(&path);
    let (tx, rx) = crossbeam_channel::unbounded();
    for batch in batches {
        tx.send(batch).unwrap();
    }
    let stop = AtomicBool::new(true);
    let mut written = 0;
    let mut checkpoints = 0;
    let full = write_until_stopped(
        &mut wav,
        &rx,
        &stop,
        capacity,
        &mut written,
        |e| e.to_string(),
        &mut |_, _| {
            checkpoints += 1;
            Ok(())
        },
    )
    .unwrap();
    assert!(checkpoints >= 1, "the header is checkpointed before finalizing");
    wav.finalize().unwrap();
    let samples = hound::WavReader::open(&path)
        .unwrap()
        .samples::<i16>()
        .map(|s| s.unwrap() as f32 / i16::MAX as f32)
        .collect();
    let _ = std::fs::remove_file(&path);
    (full, written, samples)
}

#[test]
fn a_recording_stops_at_the_file_limit_and_keeps_a_valid_file_up_to_it() {
    let batch: Vec<f32> = (0..6).map(|i| i as f32 / 10.0).collect();
    let (full, written, samples) = run(10, vec![batch.clone(), batch.clone(), batch]);
    assert!(full);
    assert_eq!(written, 10);
    assert_eq!(samples.len(), 10, "the header matches what was written");
    for (got, want) in samples[6..].iter().zip([0.0, 0.1, 0.2, 0.3]) {
        assert!((got - want).abs() < 1e-4, "{got} vs {want}");
    }
}

#[test]
fn below_the_limit_everything_queued_before_stop_is_written() {
    let (full, written, samples) = run(1_000, vec![vec![0.5; 100], vec![-0.5; 50]]);
    assert!(!full);
    assert_eq!((written, samples.len()), (150, 150));
}

#[test]
fn samples_past_full_scale_are_clipped_not_wrapped() {
    let (_, _, samples) = run(10, vec![vec![1.5, -1.5, 1.0, -1.0, 0.0]]);
    assert_eq!(samples, vec![1.0, -1.0, 1.0, -1.0, 0.0]);
}
