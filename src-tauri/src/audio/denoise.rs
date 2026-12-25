use nnnoiseless::DenoiseState;

/// RNNoise requires exactly 480 samples per frame at 48 kHz.
const FRAME_SIZE: usize = 480;

/// Real-time noise suppressor wrapping RNNoise (nnnoiseless).
///
/// RNNoise is stateful — its internal GRU carries context between frames,
/// so a fresh `Denoiser` must be created for each recording session.
pub struct Denoiser {
    state: Box<DenoiseState<'static>>,
    /// Leftover samples from the previous `process` call that didn't fill a full frame.
    remainder: Vec<f32>,
}

impl Denoiser {
    pub fn new() -> Self {
        Self {
            state: DenoiseState::new(),
            remainder: Vec::with_capacity(FRAME_SIZE),
        }
    }

    /// Denoise an arbitrarily-sized chunk of mono f32 audio at 48 kHz.
    ///
    /// Buffers leftover samples between calls so callers don't need to worry
    /// about frame alignment. Returns all complete denoised frames; any
    /// trailing sub-frame samples are kept for the next call.
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let total = self.remainder.len() + input.len();
        let full_frames = total / FRAME_SIZE;
        let mut output = Vec::with_capacity(full_frames * FRAME_SIZE);

        let mut src: &[f32] = input;

        let mut out_frame = [0.0f32; FRAME_SIZE];

        // If we have leftover samples from last time, complete the first frame.
        if !self.remainder.is_empty() {
            let need = FRAME_SIZE - self.remainder.len();
            if src.len() >= need {
                self.remainder.extend_from_slice(&src[..need]);
                src = &src[need..];

                process_normalized_frame(&mut self.state, &mut out_frame, &self.remainder);
                output.extend_from_slice(&out_frame);
                self.remainder.clear();
            } else {
                self.remainder.extend_from_slice(src);
                return output;
            }
        }

        // Process as many full frames as possible from the remaining input.
        while src.len() >= FRAME_SIZE {
            process_normalized_frame(&mut self.state, &mut out_frame, &src[..FRAME_SIZE]);
            output.extend_from_slice(&out_frame);
            src = &src[FRAME_SIZE..];
        }

        // Stash any leftover sub-frame samples for next call.
        if !src.is_empty() {
            self.remainder.extend_from_slice(src);
        }

        output
    }

    /// Denoise the leftover short of a frame. Zero-padding the frame is how
    /// RNNoise finishes a stream; only the real samples are returned.
    pub fn flush(&mut self) -> Vec<f32> {
        if self.remainder.is_empty() {
            return Vec::new();
        }
        let kept = self.remainder.len();
        self.remainder.resize(FRAME_SIZE, 0.0);
        let mut out_frame = [0.0f32; FRAME_SIZE];
        process_normalized_frame(&mut self.state, &mut out_frame, &self.remainder);
        self.remainder.clear();
        out_frame[..kept].to_vec()
    }
}

/// How sure RNNoise is that each 10 ms of `samples` is a voice, 0 to 1.
/// RNNoise is trained to tell speech from noise, so key clicks, mouse clicks
/// and desk knocks score low where loudness alone counts them as speech.
pub fn voice_activity(samples: &[f32], sample_rate: u32) -> Result<Vec<f32>, String> {
    let audio = if sample_rate == 48_000 {
        std::borrow::Cow::Borrowed(samples)
    } else {
        std::borrow::Cow::Owned(crate::audio::audio_preprocess::resample_mono_ratio(
            samples,
            sample_rate,
            48_000,
        )?)
    };
    let mut state = DenoiseState::new();
    let mut output = [0.0; FRAME_SIZE];
    let mut scaled = [0.0; FRAME_SIZE];
    Ok(audio
        .chunks_exact(FRAME_SIZE)
        .map(|frame| {
            for (dst, sample) in scaled.iter_mut().zip(frame) {
                *dst = sample * 32768.0;
            }
            state.process_frame(&mut output, &scaled)
        })
        .collect())
}

/// Frames RNNoise must call a voice in a row to count: a key click can score
/// high for up to ~50 ms, a spoken word holds for longer.
const SUSTAINED_FRAMES: usize = 8;

/// Milliseconds of `samples` RNNoise hears as a voice held for at least 80 ms.
/// Typing, clicks and knocks score near zero; a spoken sentence scores most of
/// its length.
pub fn sustained_voice_ms(samples: &[f32], sample_rate: u32) -> Result<u64, String> {
    let mut total = 0;
    let mut run = 0;
    for p in voice_activity(samples, sample_rate)?.into_iter().chain([0.0]) {
        if p >= 0.5 {
            run += 1;
        } else {
            if run >= SUSTAINED_FRAMES {
                total += run;
            }
            run = 0;
        }
    }
    Ok(total as u64 * 10)
}

/// nnnoiseless accepts float samples in the i16 amplitude range. Keep the
/// application's normalized PCM contract on both sides of that API boundary.
fn process_normalized_frame(state: &mut DenoiseState<'_>, output: &mut [f32; FRAME_SIZE], input: &[f32]) {
    let mut scaled = [0.0; FRAME_SIZE];
    for (dst, sample) in scaled.iter_mut().zip(input) {
        *dst = *sample * 32768.0;
    }
    state.process_frame(output, &scaled);
    for sample in output {
        *sample /= 32768.0;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn jfk_16k() -> Vec<f32> {
        let mut reader = hound::WavReader::new(std::io::Cursor::new(
            include_bytes!("../../../taurscribe-runtime/samples/jfk.wav").as_slice(),
        ))
        .unwrap();
        reader.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect()
    }

    /// Typing at 16 kHz: each key a sharp click (a few kHz, decaying in ~8 ms)
    /// and a duller thud as it bottoms out, 5 to 9 keys a second, over a
    /// quiet room.
    pub(crate) fn typing_16k(seconds: f32, seed: u64) -> Vec<f32> {
        let rate = 16_000.0;
        let len = (seconds * rate) as usize;
        let mut state = seed | 1;
        let mut rand = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % 10_000) as f32 / 10_000.0
        };
        let mut pcm: Vec<f32> = (0..len).map(|_| (rand() - 0.5) * 0.002).collect();
        let mut at = 0usize;
        while at < len {
            let gain = 0.15 + rand() * 0.35;
            let (click, thud) = (2_000.0 + rand() * 3_000.0, 150.0 + rand() * 250.0);
            for i in 0..(0.04 * rate) as usize {
                let t = i as f32 / rate;
                let Some(sample) = pcm.get_mut(at + i) else { break };
                let noise = rand() - 0.5;
                *sample += gain
                    * ((-t / 0.008).exp() * ((std::f32::consts::TAU * click * t).sin() * 0.6 + noise * 0.4)
                        + 0.5 * (-t / 0.02).exp() * (std::f32::consts::TAU * thud * t).sin());
            }
            at += ((0.11 + rand() * 0.09) * rate) as usize;
        }
        pcm
    }

    #[test]
    fn rnnoise_hears_a_held_voice_in_speech_but_not_in_typing() {
        let speech = jfk_16k();
        let spoken = sustained_voice_ms(&speech, 16_000).unwrap();
        assert!(spoken >= 3_000, "JFK sample: only {spoken} ms voiced");
        for seed in [1, 7, 42, 99, 1234] {
            let typed = sustained_voice_ms(&typing_16k(8.0, seed), 16_000).unwrap();
            assert!(typed < 100, "typing seed {seed}: {typed} ms voiced");
        }
        // Talking while typing still counts as talking.
        let mut both = typing_16k(11.0, 5);
        for (out, s) in both.iter_mut().zip(&speech) {
            *out += s;
        }
        assert!(sustained_voice_ms(&both, 16_000).unwrap() >= 2_000);
    }

    #[test]
    fn normalized_speech_matches_rnnoise_pcm_contract_across_chunk_boundaries() {
        let mut reader = hound::WavReader::new(std::io::Cursor::new(
            include_bytes!("../../../taurscribe-runtime/samples/jfk.wav").as_slice(),
        ))
        .unwrap();
        let speech: Vec<f32> = reader
            .samples::<i16>()
            .map(|sample| sample.unwrap() as f32 / 32768.0)
            .collect();
        let speech = crate::audio::audio_preprocess::resample_mono_ratio(&speech, 16000, 48000).unwrap();
        let mut reference = DenoiseState::new();
        let mut expected = Vec::new();
        let mut frame = [0.0; FRAME_SIZE];
        for chunk in speech.chunks_exact(FRAME_SIZE) {
            let pcm: Vec<_> = chunk.iter().map(|sample| sample * 32768.0).collect();
            reference.process_frame(&mut frame, &pcm);
            expected.extend(frame.iter().map(|sample| sample / 32768.0));
        }
        let mut actual = Vec::new();
        let mut denoiser = Denoiser::new();
        for chunk in speech.chunks(713) {
            actual.extend(denoiser.process(chunk));
        }
        assert_eq!(actual, expected);
        assert!(actual.iter().all(|sample| sample.is_finite()));
        let energy: f64 = actual.iter().map(|sample| (*sample as f64).powi(2)).sum();
        let original: f64 = speech.iter().map(|sample| (*sample as f64).powi(2)).sum();
        assert!(energy > original * 0.05, "speech must not collapse to near silence");
    }

    #[test]
    fn the_last_partial_frame_is_not_discarded() {
        let mut denoiser = Denoiser::new();
        assert_eq!(denoiser.process(&[0.2; 500]).len(), 480);
        assert_eq!(denoiser.flush().len(), 20);
        assert!(denoiser.flush().is_empty());
    }
}
