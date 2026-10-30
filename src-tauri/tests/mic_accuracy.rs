//! Accuracy test: live microphone recording path.
//!
//! Simulates the recording thread from `commands/recording.rs` without cpal or Tauri.
//! Each audio file is decoded at its native sample rate and fed through the exact same
//! chunk-accumulation and preprocessing loop the app uses during a live recording:
//!
//! Whisper (6s chunks + VAD gate):
//!   native-rate mono → 6s chunks → preprocess_live_transcribe_chunk
//!     → vad.is_speech() > 0.35 gate → transcribe_chunk
//!
//! Granite:
//!   Granite Speech 5/EOU streaming variants use the model's native live chunk size
//!     (560 ms / 160 ms respectively); CTC/TDT stay on buffered 4 s windows.
//!   All paths use preprocess_live_transcribe_chunk and pad short buffers enough
//!   to give the selected model at least one decode step.
//!
//! Usage:
//!   TAURSCRIBE_EVAL_MANIFEST=src-tauri/manifest.jsonl \
//!     cargo test mic_accuracy -- --ignored --nocapture
//!
//! Skip (CI / no models): TAURSCRIBE_ASR_SMOKE_SKIP=1
//!
//! If manifest FLAC paths are stale, set `TAURSCRIBE_LIBRISPEECH_AUDIO_ROOT` to your
//! LibriSpeech `test-clean` directory (same as `librispeech_eval --audio-root`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use taurscribe_lib::audio_decode;
use taurscribe_lib::audio_preprocess;
use taurscribe_lib::gguf_asr::GgufAsrManager;
use taurscribe_lib::librispeech_wer;
use taurscribe_lib::vad::VADManager;
use taurscribe_lib::whisper::WhisperManager;

// ── Manifest ──────────────────────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct ManifestRow {
    utt_id: String,
    flac_path: String,
    ref_text: String,
}

fn load_manifest(path: &str) -> Vec<ManifestRow> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("Cannot read manifest {path}: {e}"));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("Bad manifest line: {e}\n{l}")))
        .collect()
}

// ── Audio loading (native rate, like the cpal callback) ───────────────────────

/// Decode file to mono at its native sample rate — simulates cpal mic input.
/// The recording thread receives native-rate stereo and converts to mono;
/// `preprocess_live_transcribe_chunk` then handles the resample to 16 kHz.
fn load_native_mono(path: &Path) -> Result<(Vec<f32>, u32), String> {
    audio_decode::decode_audio_mono_f32(path)
}

// ── Mic simulation helpers ────────────────────────────────────────────────────

/// Whisper live path: 6s chunks, VAD-gated, no clean_transcript.
/// Mirrors `vad_gated_transcribe` inside `start_recording_blocking`.
fn mic_sim_whisper<F>(
    samples: &[f32],
    sample_rate: u32,
    vad: &Arc<Mutex<VADManager>>,
    mut transcribe: F,
) -> Result<String, String>
where
    F: FnMut(&[f32]) -> Result<String, String>,
{
    const VAD_THRESHOLD: f32 = 0.25;
    // Short-tail threshold in 16kHz samples (3 seconds)
    const SHORT_TAIL_SAMPLES_16K: usize = 16000 * 3;

    let chunk_size = (sample_rate as usize) * 6;
    let mut parts: Vec<String> = Vec::new();

    let chunks: Vec<&[f32]> = samples.chunks(chunk_size).collect();
    let total = chunks.len();

    for (i, chunk) in chunks.iter().enumerate() {
        let pcm16 = audio_preprocess::preprocess_live_transcribe_chunk(chunk, sample_rate, false, None);
        if pcm16.is_empty() {
            continue;
        }

        let is_tail = i == total - 1;
        let bypass_vad = is_tail && pcm16.len() < SHORT_TAIL_SAMPLES_16K;

        let should_transcribe = if bypass_vad {
            true
        } else {
            // Mirror recording.rs: scan full chunk, use peak prob.
            let prob = vad
                .lock()
                .map_err(|e| format!("VAD lock: {e}"))?
                .max_speech_prob(&pcm16, usize::MAX);
            prob > VAD_THRESHOLD
        };

        if should_transcribe {
            let t = transcribe(&pcm16)?;
            if !t.trim().is_empty() {
                parts.push(t.trim().to_string());
            }
        }
    }

    Ok(parts.join(" "))
}

#[derive(Clone, Copy)]
struct GraniteMicConfig {
    feed_secs: f32,
    min_samples_16k: usize,
}

fn granite_mic_config(model_type: Option<&str>) -> GraniteMicConfig {
    match model_type {
        Some("Granite Speech 5") | Some("Granite Speech 5 Streaming") => GraniteMicConfig {
            feed_secs: 8_960.0 / 16_000.0,
            min_samples_16k: 8_960,
        },
        Some("EOU") => GraniteMicConfig {
            feed_secs: 2_560.0 / 16_000.0,
            min_samples_16k: 2_560,
        },
        _ => GraniteMicConfig {
            feed_secs: 4.0,
            min_samples_16k: 16_000 * 4,
        },
    }
}

/// Granite live path: feed the selected model at its native streaming cadence.
/// Mirrors `granite_preprocess_for_transcribe` + accumulation loop.
fn mic_sim_granite(
    samples: &[f32],
    sample_rate: u32,
    p: &mut GgufAsrManager,
    config: GraniteMicConfig,
) -> Result<String, String> {
    let chunk_size = ((sample_rate as f32) * config.feed_secs).round() as usize;
    let mut parts: Vec<String> = Vec::new();

    for chunk in samples.chunks(chunk_size) {
        let mut pcm16 = audio_preprocess::preprocess_live_transcribe_chunk(chunk, sample_rate, false, None);
        if pcm16.is_empty() {
            continue;
        }
        if pcm16.len() < config.min_samples_16k {
            pcm16.resize(config.min_samples_16k, 0.0);
        }
        let t = p.transcribe_chunk(&pcm16, 16000, None)?;
        if !t.trim().is_empty() {
            parts.push(t.trim().to_string());
        }
    }

    Ok(parts.join(" "))
}

// ── Stats helpers ─────────────────────────────────────────────────────────────

fn median(mut xs: Vec<f64>) -> f64 {
    if xs.is_empty() {
        return f64::NAN;
    }
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = xs.len() / 2;
    if xs.len() % 2 == 1 {
        xs[mid]
    } else {
        (xs[mid - 1] + xs[mid]) / 2.0
    }
}

fn wer(ref_text: &str, hyp: &str) -> f64 {
    let r = librispeech_wer::normalize_for_wer(ref_text);
    let h = librispeech_wer::normalize_for_wer(hyp);
    librispeech_wer::word_error_rate(&r, &h)
}

// ── Test ──────────────────────────────────────────────────────────────────────

#[test]
#[ignore = "Needs TAURSCRIBE_EVAL_MANIFEST + at least one engine installed. Run with --ignored --nocapture."]
fn mic_accuracy() {
    if std::env::var("TAURSCRIBE_ASR_SMOKE_SKIP").as_deref() == Ok("1") {
        eprintln!("SKIP mic_accuracy (TAURSCRIBE_ASR_SMOKE_SKIP=1)");
        return;
    }

    let manifest_path =
        std::env::var("TAURSCRIBE_EVAL_MANIFEST").expect("Set TAURSCRIBE_EVAL_MANIFEST to a .jsonl manifest path");
    let rows = load_manifest(&manifest_path);
    assert!(!rows.is_empty(), "manifest is empty");
    assert!(
        rows.iter().all(|row| !row.ref_text.trim().is_empty()),
        "reference text is empty"
    );

    let audio_root: Option<std::path::PathBuf> =
        std::env::var("TAURSCRIBE_LIBRISPEECH_AUDIO_ROOT").ok().map(Into::into);

    // One VAD per engine run; reset_state() called before each utterance
    let vad = Arc::new(Mutex::new(VADManager::new().expect("VADManager::new failed")));

    let mut results: HashMap<&str, Vec<f64>> = HashMap::new();

    // ── Whisper ───────────────────────────────────────────────────────────────
    match WhisperManager::list_available_models() {
        Ok(models) if !models.is_empty() => {
            let mut w = WhisperManager::new();
            match w.initialize(Some(&models[0].id), true) {
                Ok(_) => {
                    let wers = results.entry("whisper").or_default();
                    for row in &rows {
                        let flac = librispeech_wer::resolve_librispeech_flac(
                            &row.flac_path,
                            &row.utt_id,
                            audio_root.as_deref(),
                        );
                        let (samples, rate) = match load_native_mono(&flac) {
                            Ok(v) => v,
                            Err(e) => {
                                panic!("[whisper] {} audio error: {e}", row.utt_id);
                            }
                        };
                        // Reset LSTM state — simulates start of a fresh recording
                        if let Ok(mut v) = vad.lock() {
                            v.reset_state();
                        }

                        let vad_ref = Arc::clone(&vad);
                        let hyp = mic_sim_whisper(&samples, rate, &vad_ref, |pcm| w.transcribe_chunk(pcm, 16000))
                            .unwrap_or_else(|e| panic!("[whisper] {} transcribe error: {e}", row.utt_id));
                        assert!(
                            !hyp.trim().is_empty(),
                            "[whisper] {} produced no transcript",
                            row.utt_id
                        );
                        let w_val = wer(&row.ref_text, &hyp);
                        let snippet: String = hyp.chars().take(80).collect();
                        eprintln!(
                            "[whisper] {} | wer={:.3} | ref: {} | hyp: {}",
                            row.utt_id, w_val, row.ref_text, snippet
                        );
                        wers.push(w_val);
                    }
                }
                Err(e) => panic!("Installed Whisper model failed to initialize: {e}"),
            }
            w.unload();
        }
        Ok(_) => eprintln!("[SKIP] Whisper: no models installed"),
        Err(e) => panic!("Whisper list_models: {e}"),
    }

    // ── Granite ──────────────────────────────────────────────────────────────
    match GgufAsrManager::granite().list_available_models() {
        Ok(models) if !models.is_empty() => {
            let mut p = GgufAsrManager::granite();
            match p.initialize(None, true) {
                Ok(_) => {
                    let config = granite_mic_config(None);
                    let wers = results.entry("granite").or_default();
                    for row in &rows {
                        let flac = librispeech_wer::resolve_librispeech_flac(
                            &row.flac_path,
                            &row.utt_id,
                            audio_root.as_deref(),
                        );
                        let (samples, rate) = match load_native_mono(&flac) {
                            Ok(v) => v,
                            Err(e) => {
                                panic!("[granite] {} audio error: {e}", row.utt_id);
                            }
                        };
                        let hyp = mic_sim_granite(&samples, rate, &mut p, config)
                            .unwrap_or_else(|e| panic!("[granite] {} transcribe error: {e}", row.utt_id));
                        assert!(
                            !hyp.trim().is_empty(),
                            "[granite] {} produced no transcript",
                            row.utt_id
                        );
                        let w_val = wer(&row.ref_text, &hyp);
                        let snippet: String = hyp.chars().take(80).collect();
                        eprintln!(
                            "[granite] {} | wer={:.3} | ref: {} | hyp: {}",
                            row.utt_id, w_val, row.ref_text, snippet
                        );
                        wers.push(w_val);
                    }
                }
                Err(e) => panic!("Installed Granite model failed to initialize: {e}"),
            }
            p.unload();
        }
        Ok(_) => eprintln!("[SKIP] Granite: no models installed"),
        Err(e) => panic!("Granite list_models: {e}"),
    }

    // ── Summary ───────────────────────────────────────────────────────────────
    eprintln!("\n=== mic_accuracy summary ===");
    if results.is_empty() {
        panic!("No engines produced results. Install at least one model or set TAURSCRIBE_ASR_SMOKE_SKIP=1 for an intentional skip.");
    }
    for (engine, wers) in &results {
        assert_eq!(wers.len(), rows.len(), "{engine}: every fixture must be evaluated");
        assert!(wers.iter().all(|wer| wer.is_finite()), "{engine}: invalid WER");
        let mean = wers.iter().sum::<f64>() / wers.len() as f64;
        let med = median(wers.clone());
        eprintln!(
            "[SUMMARY] {engine}: mean_wer={mean:.4} median_wer={med:.4} n={}",
            wers.len()
        );
    }
}
