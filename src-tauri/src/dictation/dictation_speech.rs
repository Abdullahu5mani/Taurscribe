//! Speech admission for dictation. Uses RNNoise's bundled speech classifier,
//! independently of the user's optional noise-suppression setting.
use nnnoiseless::DenoiseState;

#[derive(Debug, Default)]
struct Evidence {
    peak: f32,
    longest_run: usize,
}
impl Evidence {
    // 120 ms: the shortest spoken words measured 140 ms, while key clicks and
    // clothing rustle measured 50 ms or less.
    const SPEECH: usize = 12;
    fn speech(&self) -> bool {
        self.longest_run >= Self::SPEECH
    }
}

/// Reads until `enough` unbroken 10 ms frames of speech, or the end.
fn evidence(audio: &[f32], sample_rate: u32, enough: usize) -> Result<Evidence, String> {
    if sample_rate == 0 {
        return Err("Invalid recording sample rate".into());
    }
    let mut state = DenoiseState::new();
    let mut output = [0.0; 480];
    let mut frame = [0.0; 480];
    let mut result = Evidence::default();
    let mut run = 0;
    // A stationary mains hum can fool the classifier during startup. Require
    // some energy above 300 Hz as well as its speech confidence. This ratio is
    // independent of microphone gain; quiet words keep their higher harmonics.
    let alpha = 48_000.0 / (48_000.0 + std::f32::consts::TAU * 300.0);
    let (mut previous, mut high1, mut high2) = (0.0, 0.0, 0.0);
    // Bound working memory to one second and preserve classifier state across it.
    for chunk in audio.chunks(sample_rate as usize) {
        let pcm = if sample_rate == 48_000 {
            std::borrow::Cow::Borrowed(chunk)
        } else {
            std::borrow::Cow::Owned(crate::audio::audio_preprocess::resample_mono_ratio(
                chunk,
                sample_rate,
                48_000,
            )?)
        };
        for input in pcm.chunks(480) {
            frame.fill(0.0);
            for (dst, &sample) in frame.iter_mut().zip(input) {
                *dst = if sample.is_finite() {
                    sample.clamp(-1.0, 1.0) * 32768.0
                } else {
                    0.0
                };
            }
            let (mut total_power, mut speech_band_power) = (0.0, 0.0);
            for &sample in &frame {
                let first = alpha * (high1 + sample - previous);
                high2 = alpha * (high2 + first - high1);
                high1 = first;
                previous = sample;
                total_power += sample * sample;
                speech_band_power += high2 * high2;
            }
            let probability = state.process_frame(&mut output, &frame);
            result.peak = result.peak.max(probability);
            let speech_band = total_power > 0.0 && speech_band_power >= total_power * 0.03;
            run = if probability >= 0.5 && speech_band { run + 1 } else { 0 };
            result.longest_run = result.longest_run.max(run);
            if result.longest_run >= enough {
                return Ok(result);
            }
        }
    }
    Ok(result)
}

/// The longest unbroken speech in `audio`, in 10 ms frames, counted up to `enough`.
pub(crate) fn longest_speech(audio: &[f32], sample_rate: u32, enough: usize) -> Result<usize, String> {
    Ok(evidence(audio, sample_rate, enough)?.longest_run)
}

pub(crate) fn has_speech(audio: &[f32], sample_rate: u32) -> Result<bool, String> {
    let result = evidence(audio, sample_rate, Evidence::SPEECH)?;
    log::info!(
        "[DICTATION_VAD] peak={:.3}, sustained_speech={}ms",
        result.peak,
        result.longest_run * 10
    );
    Ok(result.speech())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn jfk() -> Vec<f32> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
        crate::audio::audio_decode::decode_audio_mono_f32(&path).unwrap().0
    }
    fn noise(seconds: usize, amplitude: f32) -> Vec<f32> {
        let mut seed = 12345_u32;
        (0..seconds * 16000)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                ((seed >> 8) as f32 / 16777216.0 * 2.0 - 1.0) * amplitude
            })
            .collect()
    }
    #[test]
    #[ignore = "requires installed Whisper/Granite models and generated thank-you fixture"]
    fn real_model_silence_probe() {
        let mut whisper = crate::speech::whisper::WhisperManager::new();
        whisper.initialize(Some("base.en-q5_1"), true).unwrap();
        for seconds in [1, 2, 12] {
            let pcm = vec![0.0; seconds * 16000];
            let text = whisper.transcribe_chunk(&pcm, 16000).unwrap();
            println!("UNGATED_WHISPER silence={seconds}s transcript={text:?}");
        }
        drop(whisper);
        let mut granite = crate::speech::gguf_asr::GgufAsrManager::granite();
        granite.initialize(Some("granite-speech-5-nc"), true).unwrap();
        for seconds in [1, 2, 12] {
            let pcm = vec![0.0; seconds * 16000];
            let text = granite.transcribe_chunk(&pcm, 16000, None).unwrap();
            println!("UNGATED_GRANITE silence={seconds}s transcript={text:?}");
        }
        if let Ok(path) = std::env::var("TAURSCRIBE_SPEECH_FIXTURE") {
            let (pcm, rate) = crate::audio::audio_decode::decode_audio_mono_f32(std::path::Path::new(&path)).unwrap();
            for gain in [1.0, 0.1, 0.02] {
                let input: Vec<_> = pcm.iter().map(|s| s * gain).collect();
                let e = evidence(&input, rate, Evidence::SPEECH).unwrap();
                println!("THANK_YOU gain={gain} speech evidence: {e:?}");
                assert!(e.speech());
            }
            let input = crate::audio::audio_preprocess::resample_mono_to_16k(&pcm, rate).unwrap();
            let text = granite.transcribe_chunk(&input, 16000, None).unwrap();
            println!("ACTUAL_THANK_YOU transcript={text:?}");
            assert!(text.to_lowercase().contains("thank"));
        }
    }
    #[test]
    fn short_quiet_words_survive_the_tail_gate() {
        let pcm = jfk();
        let word = &pcm[16000 * 3 / 10..16000 * 8 / 10];
        for gain in [1.0, 0.1, 0.02] {
            let mut input: Vec<_> = word.iter().map(|s| s * gain).collect();
            input.extend(std::iter::repeat_n(0.0, 16000 * 400 / 1000));
            let e = evidence(&input, 16000, Evidence::SPEECH).unwrap();
            println!("SHORT_WORD gain={gain}: {e:?}");
            assert!(e.speech());
        }
    }
    #[test]
    fn rejects_silence_noise_and_clicks_but_preserves_quiet_speech() {
        let pcm = jfk();
        for gain in [1.0, 0.1, 0.02] {
            let input: Vec<_> = pcm.iter().map(|s| s * gain).collect();
            let e = evidence(&input, 16000, Evidence::SPEECH).unwrap();
            println!("JFK gain={gain}: {e:?}");
            assert!(e.speech());
        }
        for seconds in [1, 2, 12] {
            let e = evidence(&vec![0.; seconds * 16000], 16000, Evidence::SPEECH).unwrap();
            println!("silence seconds={seconds}: {e:?}");
            assert!(!e.speech());
        }
        for amplitude in [0.0003, 0.003, 0.02] {
            let e = evidence(&noise(12, amplitude), 16000, Evidence::SPEECH).unwrap();
            println!("noise amplitude={amplitude}: {e:?}");
            assert!(!e.speech());
        }
        for frequency in [60.0, 120.0] {
            let hum: Vec<_> = (0..16000 * 12)
                .map(|i| (i as f32 * frequency * std::f32::consts::TAU / 16000.0).sin() * 0.03)
                .collect();
            let e = evidence(&hum, 16000, Evidence::SPEECH).unwrap();
            println!("HUM {frequency}Hz: {e:?}");
            assert!(!e.speech());
        }
        let mut click = vec![0.0; 16000 * 12];
        click[3000..3048].fill(0.8);
        let e = evidence(&click, 16000, Evidence::SPEECH).unwrap();
        println!("click: {e:?}");
        assert!(!e.speech());
    }
    /// Eight seconds of typing: a key click (a short decaying noise burst)
    /// every 90-250 ms over quiet room noise. Nothing here is speech, so the
    /// dictation ends as "Nothing heard" instead of transcribing the clicks.
    #[test]
    fn a_burst_of_typing_is_not_speech() {
        for rate in [16_000_u32, 48_000] {
            let mut pcm = noise(8, 0.0005);
            if rate == 48_000 {
                pcm = crate::audio::audio_preprocess::resample_mono_ratio(&pcm, 16_000, 48_000).unwrap();
            }
            let mut seed = 777_u32;
            let mut rand = || {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 8) as f32 / 16777216.0
            };
            let mut at = rate as usize / 10;
            while at + rate as usize / 50 < pcm.len() {
                // 20 ms click, decaying from up to 0.6.
                let len = rate as usize / 50;
                let peak = 0.2 + rand() * 0.4;
                for i in 0..len {
                    let decay = (-(i as f32) / (len as f32 / 5.0)).exp();
                    pcm[at + i] += (rand() * 2.0 - 1.0) * peak * decay;
                }
                at += (rate as f32 * (0.09 + rand() * 0.16)) as usize;
            }
            let e = evidence(&pcm, rate, Evidence::SPEECH).unwrap();
            println!("typing at {rate} Hz: {e:?}");
            assert!(!e.speech(), "{rate} Hz: {e:?}");
            assert!(!has_speech(&pcm, rate).unwrap());
        }
    }
    #[test]
    fn speech_is_found_at_48_khz_and_a_zero_sample_rate_is_an_error() {
        let pcm = crate::audio::audio_preprocess::resample_mono_ratio(&jfk(), 16_000, 48_000).unwrap();
        assert!(has_speech(&pcm, 48_000).unwrap());
        assert!(has_speech(&[0.0; 160], 0).is_err());
        assert!(!has_speech(&[], 16_000).unwrap());
    }
}
