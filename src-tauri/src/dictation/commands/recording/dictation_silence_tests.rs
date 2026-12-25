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

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
}

/// What Whisper is handed for a dictation of `audio` (16 kHz), through the
/// final pass's own speech detection.
fn given_to_whisper(audio: &[f32]) -> Vec<f32> {
    let vad = Arc::new(std::sync::Mutex::new(crate::speech::vad::VADManager::new()));
    let sent: Arc<std::sync::Mutex<Vec<f32>>> = Default::default();
    whisper_final_pass_with(
        &sent,
        None,
        || Ok(audio.to_vec()),
        |audio, padding, threshold| final_pass_speech(&vad, audio, padding, threshold),
        |sent: &mut Vec<f32>, chunk| {
            sent.extend_from_slice(chunk);
            Ok(String::new())
        },
    )
    .unwrap();
    let out = sent.lock().unwrap().clone();
    out
}

#[test]
fn a_sentence_said_much_more_quietly_than_the_rest_reaches_whisper() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
    let pcm = crate::audio::audio_decode::decode_audio_mono_f32(&path).unwrap().0;
    let gain = 0.1 / rms(&pcm);
    // The first eight seconds at a normal level, the last sentence quieter.
    let split = 16_000 * 8;
    for db in [-20.0f32, -23.0, -26.0] {
        let soft = gain * 10f32.powf(db / 20.0);
        let mut audio: Vec<f32> = pcm[..split].iter().map(|s| (s * gain).clamp(-1.0, 1.0)).collect();
        audio.extend(pcm[split..].iter().map(|s| (s * soft).clamp(-1.0, 1.0)));
        assert!(crate::dictation::dictation_speech::has_speech(&audio[split..], 16_000).unwrap());
        let sent = given_to_whisper(&audio);
        let kept = sent.len().saturating_sub(split) as f32 / (audio.len() - split) as f32;
        assert!(
            kept > 0.6,
            "{db} dB: only {:.0}% of the quiet sentence reaches Whisper",
            kept * 100.0
        );
    }
}

#[test]
fn long_silences_in_a_dictation_are_still_cut() {
    let tone = |amp: f32, secs: usize| -> Vec<f32> {
        (0..16_000 * secs)
            .map(|i| amp * (i as f32 * 220.0 * std::f32::consts::TAU / 16_000.0).sin())
            .collect()
    };
    let mut audio = tone(0.3, 3);
    audio.extend(tone(0.001, 10));
    audio.extend(tone(0.3, 3));
    let sent = given_to_whisper(&audio);
    assert!(
        (16_000 * 6..16_000 * 8).contains(&sent.len()),
        "{:.1} s of {:.1} s handed over",
        sent.len() as f32 / 16_000.0,
        audio.len() as f32 / 16_000.0
    );
}

/// What the writer thread leaves when Stop comes before the microphone has
/// delivered anything (a Bluetooth headset sends nothing for about a second).
#[test]
fn a_tap_released_before_the_microphone_sent_anything_is_too_short() {
    let path = std::env::temp_dir().join(format!("taurscribe-tap-{:032x}.wav", rand::random::<u128>()));
    let spec = recording_spec(1, 48_000);
    hound::WavWriter::create(&path, spec).unwrap().finalize().unwrap();
    let finish = capture_plan::CapturePlan::resolve(CaptureMode::Dictation, None, None).finish();
    let duration = wav_duration(&path);
    assert_eq!(duration, Some(0));
    let nothing = nothing_to_transcribe(finish, path.to_str().unwrap(), duration);
    assert_eq!(nothing, Ok(true));
    let whisper = Arc::new(std::sync::Mutex::new(crate::speech::whisper::WhisperManager::new()));
    let outcome = Finishing {
        warnings: Vec::new(),
        kind: RecordingKind::Dictation,
        finish,
        meeting_info: None,
        path: path.to_str(),
        active_engine: ASREngine::Whisper,
        whisper_arc: &whisper,
        gguf: None,
        model_id: None,
        duration_ms: duration,
        started: std::time::Instant::now(),
    }
    .conclude_with(String::new(), false, |_, _, _, _, _| panic!("a tap is not saved"))
    .unwrap();
    assert!(outcome.too_short);
    assert_eq!(outcome.history, HistoryOutcome::Skipped);
    assert!(!path.exists(), "the empty file is not left behind");
}
