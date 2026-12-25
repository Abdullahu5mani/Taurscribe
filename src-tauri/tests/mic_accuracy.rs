//! Accuracy test: live microphone recording path.
//!
//! Simulates the recording thread from `dictation/commands/recording.rs` without cpal or Tauri.
//! Each audio file is decoded at its native sample rate and fed through the exact same
//! chunk-accumulation and preprocessing loop the app uses during a live recording:
//!
//! Whisper (6s chunks + VAD gate):
//!   native-rate mono → 6s chunks → preprocess_live_transcribe_chunk
//!     → vad.max_speech_prob() > 0.25 gate (bypassed on < 3s tail) → transcribe_chunk
//!
//! Granite (pause-based live chunks + VAD gate):
//!   native-rate mono → 100ms polls of `live_chunks::piece_end`
//!     (`MIN_PIECE_SECS = 3`, `MAX_PIECE_SECS = 20`) + 400ms trailing-silence tail flush
//!     → preprocess_live_transcribe_chunk → vad.max_speech_prob() > 0.25 gate
//!     → transcribe_chunk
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

use taurscribe_lib::audio::audio_decode;
use taurscribe_lib::audio::audio_preprocess;
use taurscribe_lib::speech::gguf_asr::GgufAsrManager;
use taurscribe_lib::speech::librispeech_wer;
use taurscribe_lib::speech::live_chunks;
use taurscribe_lib::speech::vad::VADManager;
use taurscribe_lib::speech::whisper::WhisperManager;

#[path = "support/eval_common.rs"]
mod eval_common;
use eval_common::{load_manifest, print_wer_summary, wer};

// ── Audio loading (native rate, like the cpal callback) ───────────────────────

/// Decode file to mono at its native sample rate — simulates cpal mic input.
/// The recording thread receives native-rate stereo and converts to mono;
/// `preprocess_live_transcribe_chunk` then handles the resample to 16 kHz.
fn load_native_mono(path: &Path) -> Result<(Vec<f32>, u32), String> {
    audio_decode::decode_audio_mono_f32(path)
}

// ── Mic simulation helpers ────────────────────────────────────────────────────

const VAD_THRESHOLD: f32 = 0.25;
// Short-tail threshold in 16kHz samples (3 seconds)
const SHORT_TAIL_SAMPLES_16K: usize = 16_000 * 3;

/// Shared preprocessing + energy VAD gate mirroring `vad_gated_transcribe` in
/// `dictation/commands/recording.rs` (the crate-private RNNoise speech-admission pre-check
/// is omitted here).
fn vad_gated_transcribe<F>(
    chunk: &[f32],
    sample_rate: u32,
    vad: &Arc<Mutex<VADManager>>,
    bypass_short_tail: bool,
    transcribe: &mut F,
) -> Result<Option<String>, String>
where
    F: FnMut(&[f32]) -> Result<String, String>,
{
    let pcm16 = audio_preprocess::preprocess_live_transcribe_chunk(chunk, sample_rate, false, None);
    if pcm16.is_empty() {
        return Ok(None);
    }

    let should_transcribe = if bypass_short_tail && pcm16.len() < SHORT_TAIL_SAMPLES_16K {
        true
    } else {
        // Mirror recording.rs: scan full chunk, use peak prob.
        let prob = vad
            .lock()
            .map_err(|e| format!("VAD lock: {e}"))?
            .max_speech_prob(&pcm16, usize::MAX);
        prob > VAD_THRESHOLD
    };

    if !should_transcribe {
        return Ok(None);
    }

    let text = transcribe(&pcm16)?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

/// Whisper live path: 6s chunks, VAD-gated, no clean_transcript.
/// Mirrors `LiveTranscriber` for `ASREngine::Whisper`.
fn mic_sim_whisper<F>(
    samples: &[f32],
    sample_rate: u32,
    vad: &Arc<Mutex<VADManager>>,
    mut transcribe: F,
) -> Result<String, String>
where
    F: FnMut(&[f32]) -> Result<String, String>,
{
    let chunk_size = (sample_rate as usize) * 6;
    let mut parts: Vec<String> = Vec::new();

    let chunks: Vec<&[f32]> = samples.chunks(chunk_size).collect();
    let total = chunks.len();

    for (i, chunk) in chunks.iter().enumerate() {
        let is_tail = i == total - 1;
        if let Some(t) = vad_gated_transcribe(chunk, sample_rate, vad, is_tail, &mut transcribe)? {
            parts.push(t);
        }
    }

    Ok(parts.join(" "))
}

/// Granite/Cohere live path: pause-based chunking via `live_chunks::piece_end`
/// (`MIN_PIECE_SECS = 3`, `MAX_PIECE_SECS = 20`) polled every 100 ms of new
/// audio, followed by `flush_tail` (+400 ms trailing silence, full
/// `MAX_PIECE_SECS` pieces, then remaining tail `> 0.1 s`), with every piece
/// routed through `vad_gated_transcribe`.
///
/// Mirrors `LiveTranscriber::run` + `LiveTranscriber::flush_tail` in
/// `dictation/commands/recording.rs`. Returns `(transcript, piece_lengths_secs)`.
fn mic_sim_pause_chunked<F>(
    samples: &[f32],
    sample_rate: u32,
    vad: &Arc<Mutex<VADManager>>,
    mut transcribe: F,
) -> Result<(String, Vec<f32>), String>
where
    F: FnMut(&[f32]) -> Result<String, String>,
{
    let max_chunk = live_chunks::MAX_PIECE_SECS * sample_rate as usize;
    let poll_step = (sample_rate as usize / 10).max(1);
    let mut buffer: Vec<f32> = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    let mut piece_secs: Vec<f32> = Vec::new();

    let mut emit_piece = |piece: &[f32]| -> Result<(), String> {
        piece_secs.push(piece.len() as f32 / sample_rate as f32);
        if let Some(t) = vad_gated_transcribe(piece, sample_rate, vad, false, &mut transcribe)? {
            parts.push(t);
        }
        Ok(())
    };

    for block in samples.chunks(poll_step) {
        buffer.extend_from_slice(block);
        while let Some(end) = live_chunks::piece_end(&buffer, sample_rate) {
            let end = end.min(buffer.len());
            if end == 0 {
                break;
            }
            let piece: Vec<f32> = buffer.drain(..end).collect();
            emit_piece(&piece)?;
        }
    }

    // Mirror `LiveTranscriber::flush_tail`: pad 400 ms of trailing silence so
    // final words are not clipped, then flush full max-length pieces and any
    // remaining tail longer than 0.1 s.
    let silence_samples = (sample_rate as usize) * 400 / 1000;
    buffer.extend(std::iter::repeat_n(0.0_f32, silence_samples));

    while buffer.len() >= max_chunk {
        let piece: Vec<f32> = buffer.drain(..max_chunk).collect();
        emit_piece(&piece)?;
    }

    if !buffer.is_empty() && buffer.len() as f32 / sample_rate as f32 > 0.1 {
        emit_piece(&buffer)?;
    }

    Ok((parts.join(" "), piece_secs))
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
    let vad = Arc::new(Mutex::new(VADManager::new()));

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

                        let hyp = mic_sim_whisper(&samples, rate, &vad, |pcm| w.transcribe_chunk(pcm, 16000))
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
                        if let Ok(mut v) = vad.lock() {
                            v.reset_state();
                        }

                        let (hyp, piece_secs) =
                            mic_sim_pause_chunked(&samples, rate, &vad, |pcm| p.transcribe_chunk(pcm, 16000, None))
                                .unwrap_or_else(|e| panic!("[granite] {} transcribe error: {e}", row.utt_id));
                        assert!(
                            !hyp.trim().is_empty(),
                            "[granite] {} produced no transcript",
                            row.utt_id
                        );
                        let w_val = wer(&row.ref_text, &hyp);
                        let snippet: String = hyp.chars().take(80).collect();
                        let pieces_fmt: Vec<String> = piece_secs.iter().map(|s| format!("{s:.2}s")).collect();
                        eprintln!(
                            "[granite] {} | wer={:.3} | pieces=[{}] | ref: {} | hyp: {}",
                            row.utt_id,
                            w_val,
                            pieces_fmt.join(", "),
                            row.ref_text,
                            snippet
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
    print_wer_summary("mic_accuracy", &results, rows.len());
}

#[test]
fn pause_chunked_sim_cuts_at_pauses_caps_at_max_and_gates_silence() {
    let vad = Arc::new(Mutex::new(VADManager::new()));
    let speech = |secs: f32| -> Vec<f32> {
        (0..(secs * 16_000.0) as usize)
            .map(|i| ((i % 40) as f32 - 20.0) / 80.0)
            .collect()
    };

    // 4 s speech + 0.5 s pause + 2 s speech: first cut lands inside the pause,
    // remainder flushes with 400 ms trailing silence.
    let mut paused = speech(4.0);
    paused.extend(std::iter::repeat_n(0.0_f32, 8_000));
    paused.extend(speech(2.0));
    let (hyp, pieces) = mic_sim_pause_chunked(&paused, 16_000, &vad, |_| Ok("ok".into())).unwrap();
    assert_eq!(hyp, "ok ok");
    assert_eq!(pieces.len(), 2, "expected 2 pieces, got {pieces:?}");
    assert!(
        (4.0..=4.5).contains(&pieces[0]),
        "first piece should cut inside the pause, got {:.2}s",
        pieces[0]
    );
    assert!(pieces[1] > 2.0, "tail piece should carry remaining speech: {pieces:?}");

    // 22 s continuous speech without a pause: first cut capped at MAX_PIECE_SECS (20 s).
    let continuous = speech(22.0);
    let (hyp, pieces) = mic_sim_pause_chunked(&continuous, 16_000, &vad, |_| Ok("seg".into())).unwrap();
    assert_eq!(hyp, "seg seg");
    assert_eq!(pieces.len(), 2, "expected 2 pieces, got {pieces:?}");
    assert!(
        (19.0..=live_chunks::MAX_PIECE_SECS as f32).contains(&pieces[0]),
        "continuous speech should cut near MAX_PIECE_SECS, got {:.2}s",
        pieces[0]
    );

    // Pure silence is gated out by VAD before transcription runs.
    let silence = vec![0.0_f32; 16_000 * 5];
    let mut calls = 0usize;
    let (hyp, _) = mic_sim_pause_chunked(&silence, 16_000, &vad, |_| {
        calls += 1;
        Ok("hallucination".into())
    })
    .unwrap();
    assert_eq!(calls, 0);
    assert!(hyp.is_empty());
}
