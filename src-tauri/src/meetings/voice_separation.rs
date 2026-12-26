//! Two-voice separation for overlapping speech, bundled with the app.
//!
//! The model is SEAL-small (Hu, Lin, Hung, Lee, arXiv:2610.07047; MIT, 590K
//! parameters, trained on the noisy, reverberant EchoSet at 16 kHz). It was
//! chosen over TIGER and the previous SepFormer for the lowest word error rate
//! on overlapped speech (see `training/separation/README.md`). Only its separator
//! core is in the ONNX file: it takes the mixture's STFT (real and imaginary
//! parts) for one 4 s window and returns the two sources' STFTs. The STFT,
//! inverse STFT and windowing are done here, in Rust.
//!
//! Long audio is processed in 4 s windows that overlap by 1 s. A separator
//! does not promise which output is which voice, so each window's outputs are
//! put in the order that best matches the previous window over the overlap
//! before cross-fading them together.
//!
//! The separated audio is a listening aid and an input to the overlap-aware
//! meeting path, which rewrites the transcript of those moments (see
//! `overlap_separation`). It never replaces the original recording and never
//! enrolls an inferred identity automatically.
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::path::Path;
use std::sync::Arc;

/// Prefix of the cache key for separated previews.
pub const MODEL_ID: &str = "duet";
static MODEL: &[u8] = include_bytes!("../../models/duet.onnx");
/// Size of the bundled model, for the UI.
pub const MODEL_BYTES: usize = MODEL.len();

pub const SAMPLE_RATE: usize = 16_000;
const N_FFT: usize = 512;
const HOP: usize = 256;
const BINS: usize = N_FFT / 2 + 1;
/// Frames per model window; the ONNX graph has a fixed shape.
const FRAMES: usize = 251;
/// Samples per model window (`(FRAMES - 1) * HOP` = 4 s).
pub const WINDOW: usize = (FRAMES - 1) * HOP;
/// Overlap between consecutive windows, used to align and cross-fade them.
const OVERLAP: usize = SAMPLE_RATE;
/// Longest preview the listening aid accepts.
const PREVIEW_LIMIT: usize = SAMPLE_RATE * 15;
/// Whether the bundled model takes any number of frames (else exactly [`FRAMES`]).
const MODEL_DYNAMIC: bool = true;
/// Longest audio a variable-length model separates in one pass (one window, so
/// short clips are not zero-padded); longer audio is separated in windows and
/// stitched. One pass over 8-15 s clips was measured worse than stitching.
const ONE_PASS_LIMIT: usize = WINDOW;

/// The loaded separator. Create once and reuse; loading takes a few ms.
pub struct Separator {
    session: ort::session::Session,
    stft: Stft,
    dynamic: bool,
}

impl Separator {
    pub fn new() -> Result<Self, String> {
        Self::from_bytes(MODEL, MODEL_DYNAMIC)
    }

    /// A separator from another export of the model, for evaluation.
    /// `dynamic`: the export takes any number of frames.
    pub fn from_file(path: &Path, dynamic: bool) -> Result<Self, String> {
        Self::from_bytes(&std::fs::read(path).map_err(|e| e.to_string())?, dynamic)
    }

    fn from_bytes(model: &[u8], dynamic: bool) -> Result<Self, String> {
        let session = crate::speech::ort_session::session_builder()?
            .with_intra_threads(4)
            .map_err(|e| e.to_string())?
            .commit_from_memory(model)
            .map_err(|e| format!("Voice separation model could not load: {e}"))?;
        Ok(Self {
            session,
            stft: Stft::new(),
            dynamic,
        })
    }

    /// Separate 16 kHz mono audio of any length into two voices, each as long as
    /// the input. Output levels are raw model output (see [`match_preview_gain`]).
    pub fn separate(&mut self, pcm: &[f32]) -> Result<[Vec<f32>; 2], String> {
        let Self { session, stft, dynamic } = self;
        if *dynamic && !pcm.is_empty() && pcm.len() <= ONE_PASS_LIMIT {
            return run_window(session, stft, pcm);
        }
        separate_windows(pcm, |window| run_window(session, stft, window))
    }
}

/// Run audio through the model in one pass: exactly `WINDOW` samples for the
/// fixed-shape model, any length for a variable-length one.
fn run_window(session: &mut ort::session::Session, stft: &Stft, window: &[f32]) -> Result<[Vec<f32>; 2], String> {
    let frames = 1 + window.len() / HOP;
    let spec = stft.forward(window);
    let input = ort::value::Value::from_array((vec![1usize, 2, frames, BINS], spec)).map_err(|e| e.to_string())?;
    let outputs = session
        .run(ort::inputs![input])
        .map_err(|e| format!("Voice separation failed: {e}"))?;
    let (_, value) = outputs.iter().next().ok_or("No separated audio returned")?;
    let (shape, data) = value.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    let expected = [1i64, 2, 2, frames as i64, BINS as i64];
    if shape.len() != expected.len() || shape.iter().zip(expected).any(|(a, b)| *a != b) {
        return Err("Unexpected voice-separation output shape".into());
    }
    if data.iter().any(|value| !value.is_finite()) {
        return Err("The separator produced invalid audio; the original is unchanged".into());
    }
    let per_source = 2 * BINS * frames;
    Ok([
        stft.inverse(&data[..per_source], window.len()),
        stft.inverse(&data[per_source..2 * per_source], window.len()),
    ])
}

/// Window plan: start of each `WINDOW`-long window. The last window is moved
/// back so it ends at the end of the audio (no zero padding) when the audio is
/// at least one window long.
fn window_starts(len: usize) -> Vec<usize> {
    if len <= WINDOW {
        return vec![0];
    }
    let step = WINDOW - OVERLAP;
    let mut starts: Vec<usize> = (0..)
        .map(|i| i * step)
        .take_while(|start| start + WINDOW < len)
        .collect();
    starts.push(len - WINDOW);
    starts
}

/// Separate any length of audio with a fixed-window separator: plan windows,
/// keep the speaker order consistent across windows and cross-fade overlaps.
fn separate_windows(
    pcm: &[f32],
    mut separate_window: impl FnMut(&[f32]) -> Result<[Vec<f32>; 2], String>,
) -> Result<[Vec<f32>; 2], String> {
    if pcm.is_empty() {
        return Err("No audio to separate".into());
    }
    let len = pcm.len();
    let mut out = [vec![0.0f32; len], vec![0.0f32; len]];
    let mut weight = vec![0.0f32; len];
    let mut previous_end = 0usize;
    let mut padded = vec![0.0f32; WINDOW];
    for start in window_starts(len) {
        let end = (start + WINDOW).min(len);
        padded.fill(0.0);
        padded[..end - start].copy_from_slice(&pcm[start..end]);
        let [mut a, mut b] = separate_window(&padded)?;
        a.truncate(end - start);
        b.truncate(end - start);
        let overlap = previous_end.saturating_sub(start);
        if overlap > 0 {
            // Keep the order that agrees best with what is already written.
            let dot = |source: &[f32], estimate: &[f32]| -> f32 {
                source[..overlap]
                    .iter()
                    .zip(&estimate[start..start + overlap])
                    .map(|(x, y)| x * y)
                    .sum()
            };
            let keep = dot(&a, &out[0]) + dot(&b, &out[1]);
            let swap = dot(&b, &out[0]) + dot(&a, &out[1]);
            if swap > keep {
                std::mem::swap(&mut a, &mut b);
            }
        }
        let fade_out = if end < len { OVERLAP.min(end - start) } else { 0 };
        for i in 0..end - start {
            let mut w = 1.0f32;
            if i < overlap {
                w *= (i as f32 + 0.5) / overlap as f32;
            }
            if fade_out > 0 && i >= end - start - fade_out {
                w *= (end - start - i) as f32 / fade_out as f32;
            }
            out[0][start + i] += a[i] * w;
            out[1][start + i] += b[i] * w;
            weight[start + i] += w;
        }
        previous_end = end;
    }
    for source in &mut out {
        for (sample, w) in source.iter_mut().zip(&weight) {
            *sample /= w.max(1e-6);
        }
    }
    Ok(out)
}

/// SI-SNR-trained separators do not promise playback-calibrated amplitude.
/// Apply one common gain so the louder stream peaks like the input (at most
/// 0.95); clipping each stream separately would change relative levels.
pub fn match_preview_gain(sources: &mut [Vec<f32>; 2], input: &[f32]) {
    let output_peak = sources
        .iter()
        .flatten()
        .map(|sample| sample.abs())
        .fold(0.0f32, f32::max);
    let target_peak = input.iter().map(|sample| sample.abs()).fold(0.0f32, f32::max).min(0.95);
    if output_peak > 0.0 {
        let gain = (target_peak / output_peak).min(1.0);
        for sample in sources.iter_mut().flatten() {
            *sample *= gain;
        }
    }
}

/// Separate a short listening-aid preview (at most 15 s) with a fresh separator.
pub fn separate_pcm(pcm: &[f32]) -> Result<[Vec<f32>; 2], String> {
    if pcm.is_empty() || pcm.len() > PREVIEW_LIMIT {
        return Err("Choose a voice preview of at most 15 seconds".into());
    }
    let mut sources = Separator::new()?.separate(pcm)?;
    match_preview_gain(&mut sources, pcm);
    Ok(sources)
}

/// STFT matching `torch.stft(n_fft=512, hop=256, hann (periodic), center=True,
/// pad_mode="reflect")` and its inverse (`torch.istft` with the same settings).
/// Spectra are frame-major: `[re/im][frame][bin]`.
struct Stft {
    window: Vec<f32>,
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
}

impl Stft {
    fn new() -> Self {
        let window = (0..N_FFT)
            .map(|n| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / N_FFT as f64).cos()) as f32)
            .collect();
        let mut planner = FftPlanner::new();
        Self {
            window,
            forward: planner.plan_fft_forward(N_FFT),
            inverse: planner.plan_fft_inverse(N_FFT),
        }
    }

    /// Returns `[2 (re, im), FRAMES, BINS]`, row-major, for a `WINDOW`-sample input.
    fn forward(&self, signal: &[f32]) -> Vec<f32> {
        let pad = N_FFT / 2;
        let len = signal.len() as isize;
        let reflect = |i: isize| -> f32 {
            let mut i = i - pad as isize;
            if i < 0 {
                i = -i;
            }
            if i >= len {
                i = 2 * (len - 1) - i;
            }
            signal[i.clamp(0, len - 1) as usize]
        };
        let frames = 1 + signal.len() / HOP;
        let mut out = vec![0.0f32; 2 * BINS * frames];
        let mut buffer = vec![Complex::new(0.0f32, 0.0); N_FFT];
        for t in 0..frames {
            for (n, value) in buffer.iter_mut().enumerate() {
                *value = Complex::new(reflect((t * HOP + n) as isize) * self.window[n], 0.0);
            }
            self.forward.process(&mut buffer);
            for f in 0..BINS {
                out[t * BINS + f] = buffer[f].re;
                out[frames * BINS + t * BINS + f] = buffer[f].im;
            }
        }
        out
    }

    /// Inverse of [`Stft::forward`] for `[2, FRAMES, BINS]` input; returns `length` samples.
    fn inverse(&self, spec: &[f32], length: usize) -> Vec<f32> {
        let frames = spec.len() / (2 * BINS);
        let total = N_FFT + HOP * (frames - 1);
        let mut signal = vec![0.0f32; total];
        let mut norm = vec![0.0f32; total];
        let mut buffer = vec![Complex::new(0.0f32, 0.0); N_FFT];
        for t in 0..frames {
            for f in 0..BINS {
                buffer[f] = Complex::new(spec[t * BINS + f], spec[frames * BINS + t * BINS + f]);
            }
            // Hermitian symmetry; DC and Nyquist bins are real.
            buffer[0].im = 0.0;
            buffer[N_FFT / 2].im = 0.0;
            for f in 1..N_FFT / 2 {
                buffer[N_FFT - f] = buffer[f].conj();
            }
            self.inverse.process(&mut buffer);
            for n in 0..N_FFT {
                let w = self.window[n];
                signal[t * HOP + n] += buffer[n].re / N_FFT as f32 * w;
                norm[t * HOP + n] += w * w;
            }
        }
        let pad = N_FFT / 2;
        (0..length)
            .map(|i| {
                let j = i + pad;
                if j < total && norm[j] > 1e-8 {
                    signal[j] / norm[j]
                } else {
                    0.0
                }
            })
            .collect()
    }
}

#[tauri::command]
pub async fn separate_meeting_sample(path: String) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        static SEPARATION: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _operation = SEPARATION
            .try_lock()
            .map_err(|_| "Voice separation is already running")?;
        // Read app-managed clips only; do not accept arbitrary large uploads.
        let root = crate::meetings::commands::meetings::get_meetings_dir()?;
        let file = Path::new(&path);
        let canonical = file.canonicalize().map_err(|e| e.to_string())?;
        let allowed = [root.join("snippets"), root.join("voicebank")]
            .iter()
            .filter_map(|dir| dir.canonicalize().ok())
            .any(|dir| canonical.starts_with(dir));
        if !allowed {
            return Err("Select a meeting voice preview before isolating voices".into());
        }
        if std::fs::metadata(&canonical).map_err(|e| e.to_string())?.len() > 16 * 1024 * 1024 {
            return Err("Voice preview is too large".into());
        }
        let (pcm, rate) = crate::audio::audio_decode::decode_audio_mono_f32(&canonical)?;
        let pcm = crate::audio::audio_preprocess::resample_mono_to_16k(&pcm, rate)?;
        let sources = separate_pcm(&pcm)?;
        let dir = root.join("voicebank");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(MODEL_ID.as_bytes());
        hash.update(MODEL_BYTES.to_le_bytes());
        for sample in &pcm {
            hash.update(sample.to_le_bytes());
        }
        let key = hex::encode(hash.finalize());
        let mut written = Vec::new();
        for (index, source) in sources.iter().enumerate() {
            let destination = dir.join(format!("sample-separated-{key}-{index}.wav"));
            let result = (|| {
                let spec = hound::WavSpec {
                    channels: 1,
                    sample_rate: 16000,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                };
                let mut writer = hound::WavWriter::create(&destination, spec).map_err(|e| e.to_string())?;
                for sample in source {
                    writer.write_sample(*sample).map_err(|e| e.to_string())?;
                }
                writer.finalize().map_err(|e| e.to_string())
            })();
            if let Err(error) = result {
                let _ = std::fs::remove_file(&destination);
                for path in &written {
                    let _ = std::fs::remove_file(path);
                }
                return Err(error);
            }
            written.push(destination.to_string_lossy().into_owned());
        }
        Ok(written)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn si_sdr(estimated: &[f32], reference: &[f32]) -> f32 {
        let dot = estimated.iter().zip(reference).map(|(a, b)| a * b).sum::<f32>();
        let ref_energy = reference.iter().map(|v| v * v).sum::<f32>().max(1e-12);
        let scale = dot / ref_energy;
        let signal = scale * scale * ref_energy;
        let noise = estimated
            .iter()
            .zip(reference)
            .map(|(a, b)| (a - scale * b).powi(2))
            .sum::<f32>();
        10.0 * (signal.max(1e-12) / noise.max(1e-12)).log10()
    }

    fn noise(len: usize, seed: u32) -> Vec<f32> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect()
    }

    #[test]
    fn invalid_or_unbounded_preview_is_rejected_before_model_loading() {
        assert!(separate_pcm(&[]).unwrap_err().contains("15 seconds"));
        assert!(separate_pcm(&vec![0.0; SAMPLE_RATE * 16])
            .unwrap_err()
            .contains("15 seconds"));
    }

    #[test]
    fn stft_round_trip_reconstructs_the_window() {
        let stft = Stft::new();
        let signal = noise(WINDOW, 7);
        let spec = stft.forward(&signal);
        assert_eq!(spec.len(), 2 * BINS * FRAMES);
        let back = stft.inverse(&spec, WINDOW);
        let worst = signal
            .iter()
            .zip(&back)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < 1e-4, "round-trip error {worst}");
    }

    #[test]
    fn stft_matches_a_direct_dft_bin() {
        // One frame in the middle, one bin, checked against a direct DFT.
        let stft = Stft::new();
        let signal = noise(WINDOW, 3);
        let spec = stft.forward(&signal);
        let (t, f) = (125usize, 37usize);
        let start = t * HOP - N_FFT / 2;
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for n in 0..N_FFT {
            let x = (signal[start + n] * stft.window[n]) as f64;
            let angle = -2.0 * std::f64::consts::PI * (f * n) as f64 / N_FFT as f64;
            re += x * angle.cos();
            im += x * angle.sin();
        }
        assert!((spec[t * BINS + f] as f64 - re).abs() < 1e-3);
        assert!((spec[FRAMES * BINS + t * BINS + f] as f64 - im).abs() < 1e-3);
    }

    #[test]
    fn window_plan_covers_the_audio_with_overlap() {
        assert_eq!(window_starts(10), vec![0]);
        assert_eq!(window_starts(WINDOW), vec![0]);
        for len in [WINDOW + 1, 2 * WINDOW, 10 * SAMPLE_RATE + 123, 60 * SAMPLE_RATE] {
            let starts = window_starts(len);
            assert_eq!(starts[0], 0);
            assert_eq!(*starts.last().unwrap() + WINDOW, len);
            for pair in starts.windows(2) {
                assert!(
                    pair[1] > pair[0] && pair[1] + OVERLAP <= pair[0] + WINDOW,
                    "{pair:?} leaves no overlap"
                );
            }
        }
    }

    #[test]
    fn windows_are_reordered_to_keep_each_voice_on_one_stream() {
        // A fake separator that returns the true sources, swapping their order
        // on every other window, as a real separator may.
        let len = 12 * SAMPLE_RATE + 777;
        let a = noise(len, 1);
        let b: Vec<f32> = noise(len, 2).iter().map(|v| v * 0.5).collect();
        let mixture: Vec<f32> = a.iter().zip(&b).map(|(x, y)| x + y).collect();
        let starts = window_starts(len);
        let mut call = 0usize;
        let out = separate_windows(&mixture, |window| {
            let start = starts[call];
            let end = (start + WINDOW).min(len);
            let mut first = a[start..end].to_vec();
            let mut second = b[start..end].to_vec();
            first.resize(WINDOW, 0.0);
            second.resize(WINDOW, 0.0);
            assert_eq!(window.len(), WINDOW);
            call += 1;
            Ok(if call.is_multiple_of(2) {
                [second, first]
            } else {
                [first, second]
            })
        })
        .unwrap();
        assert_eq!(call, starts.len());
        assert_eq!(out[0].len(), len);
        assert!(si_sdr(&out[0], &a) > 40.0 && si_sdr(&out[1], &b) > 40.0);
    }

    #[test]
    fn preview_gain_is_common_and_never_amplifies() {
        let mut sources = [vec![2.0, -1.0], vec![0.5, 0.25]];
        match_preview_gain(&mut sources, &[0.5, -0.4]);
        assert_eq!(sources, [vec![0.5, -0.25], vec![0.125, 0.0625]]);
        let mut quiet = [vec![0.1], vec![0.05]];
        match_preview_gain(&mut quiet, &[0.9]);
        assert_eq!(quiet, [vec![0.1], vec![0.05]]);
    }

    #[test]
    fn bundled_model_separates_two_voices_from_the_fixtures() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples");
        let load = |name: &str| {
            let (pcm, rate) = crate::audio::audio_decode::decode_audio_mono_f32(&root.join(name)).unwrap();
            crate::audio::audio_preprocess::resample_mono_to_16k(&pcm, rate).unwrap()
        };
        let a = load("jfk.wav");
        let b = load("otherjack.wav");
        let length = a.len().min(b.len()).min(SAMPLE_RATE * 10);
        let (a, b) = (&a[..length], &b[..length]);
        let mixture: Vec<f32> = a.iter().zip(b).map(|(a, b)| a * 0.5 + b * 0.5).collect();
        let start = std::time::Instant::now();
        let sources = Separator::new().unwrap().separate(&mixture).unwrap();
        let elapsed = start.elapsed().as_secs_f32();
        for source in &sources {
            assert_eq!(source.len(), length);
            assert!(source.iter().all(|v| v.is_finite()));
        }
        let direct = (si_sdr(&sources[0], a) + si_sdr(&sources[1], b)) / 2.0;
        let swapped = (si_sdr(&sources[1], a) + si_sdr(&sources[0], b)) / 2.0;
        let baseline = (si_sdr(&mixture, a) + si_sdr(&mixture, b)) / 2.0;
        let improvement = direct.max(swapped) - baseline;
        println!(
            "NATIVE_SEPARATION improvement_db={improvement} seconds={} elapsed={elapsed}",
            length as f32 / 16000.0
        );
        assert!(
            improvement > 6.0,
            "separation did not improve the two-voice fixture: {improvement} dB"
        );
    }
}
