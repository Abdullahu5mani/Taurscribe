use super::*;
#[test]
fn saved_quiet_recordings_are_rejected_before_any_final_engine_runs() {
    let path = std::env::temp_dir().join(format!("taurscribe-silence-{:032x}.wav", rand::random::<u128>()));
    for rate in [16000, 48000] {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..rate * 12 {
            writer.write_sample(0_i16).unwrap();
        }
        writer.finalize().unwrap();
        let plan = capture_plan::CapturePlan::resolve(CaptureMode::Dictation, None, None);
        assert!(plan.finish().dictation_lacks_speech(path.to_str().unwrap()).unwrap());
    }
    std::fs::remove_file(path).unwrap();
}
