//! Accuracy test: file drag-and-drop transcription path.
//!
//! Exercises file preprocessing and installed engines over a JSONL manifest.
//! This diagnostic calls engine managers directly; the native UI harness covers
//! `files/commands/file_transcription.rs` scheduling, progress and persistence.
//!
//!   decode → mono mix → resample 16kHz → trim edges
//!     → assemble_speech_audio (energy VAD) → preprocess_assembled_speech_16k
//!     → chunked engine call → clean_transcript → WER
//!
//! Usage:
//!   TAURSCRIBE_EVAL_MANIFEST=src-tauri/manifest.jsonl \
//!     cargo test file_drop_accuracy -- --ignored --nocapture
//!
//! Skip (CI / no models): TAURSCRIBE_ASR_SMOKE_SKIP=1
//!
//! Stale manifest paths: set `TAURSCRIBE_LIBRISPEECH_AUDIO_ROOT` to LibriSpeech `test-clean`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use taurscribe_lib::audio::audio_decode;
use taurscribe_lib::audio::audio_preprocess;
use taurscribe_lib::speech::gguf_asr::GgufAsrManager;
use taurscribe_lib::speech::librispeech_wer;
use taurscribe_lib::speech::vad::assemble_speech_audio;
use taurscribe_lib::speech::whisper::WhisperManager;

#[path = "support/eval_common.rs"]
mod eval_common;
use eval_common::{load_manifest, print_wer_summary, transcribe_granite_chunked, transcribe_whisper_chunked, wer};

// ── File preprocessing ────────────────────────────────────────────────────────

fn prepare_file_audio(path: &Path) -> Result<Vec<f32>, String> {
    let (mut mono, sample_rate) = audio_decode::decode_audio_mono_f32(path)?;

    // Resample to 16 kHz
    if sample_rate != 16000 {
        let resampled = audio_preprocess::resample_mono_to_16k(&mono, sample_rate)?;
        drop(mono);
        mono = resampled;
    }

    // Trim long edge silence
    audio_preprocess::trim_file_buffer_edges_16k(&mut mono);
    if mono.is_empty() {
        return Err("buffer empty after edge trim".into());
    }

    let cancel = Arc::new(AtomicBool::new(false));
    let mut speech = assemble_speech_audio(&mono, Some(&cancel))?;

    if speech.is_empty() {
        return Err("VAD found no speech".into());
    }

    // Universal preprocess on speech-only buffer
    audio_preprocess::preprocess_assembled_speech_16k(&mut speech);
    if speech.is_empty() {
        return Err("buffer empty after preprocess".into());
    }

    Ok(speech)
}

// ── Test ──────────────────────────────────────────────────────────────────────

#[test]
#[ignore = "Needs TAURSCRIBE_EVAL_MANIFEST + at least one engine installed. Run with --ignored --nocapture."]
fn file_drop_accuracy() {
    if std::env::var("TAURSCRIBE_ASR_SMOKE_SKIP").as_deref() == Ok("1") {
        eprintln!("SKIP file_drop_accuracy (TAURSCRIBE_ASR_SMOKE_SKIP=1)");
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
                        let pcm = match prepare_file_audio(&flac) {
                            Ok(p) => p,
                            Err(e) => {
                                panic!("[whisper] {} audio error: {e}", row.utt_id);
                            }
                        };
                        let hyp = match transcribe_whisper_chunked(&mut w, &pcm) {
                            Ok(t) => t,
                            Err(e) => {
                                panic!("[whisper] {} transcribe error: {e}", row.utt_id);
                            }
                        };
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
                        let pcm = match prepare_file_audio(&flac) {
                            Ok(p) => p,
                            Err(e) => {
                                panic!("[granite] {} audio error: {e}", row.utt_id);
                            }
                        };
                        let hyp = match transcribe_granite_chunked(&mut p, &pcm) {
                            Ok(t) => t,
                            Err(e) => {
                                panic!("[granite] {} transcribe error: {e}", row.utt_id);
                            }
                        };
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
    print_wer_summary("file_drop_accuracy", &results, rows.len());
}
