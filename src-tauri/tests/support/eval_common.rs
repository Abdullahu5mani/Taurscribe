// Shared by accuracy test binaries and eval tools; each uses only some helpers.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;

use taurscribe_lib::app::utils::clean_transcript;
use taurscribe_lib::speech::gguf_asr::GgufAsrManager;
use taurscribe_lib::speech::librispeech_wer;
use taurscribe_lib::speech::whisper::WhisperManager;

#[derive(Debug, serde::Deserialize)]
pub struct ManifestRow {
    pub utt_id: String,
    pub flac_path: String,
    pub ref_text: String,
}

pub fn load_manifest(path: &str) -> Vec<ManifestRow> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("Cannot read manifest {path}: {e}"));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("Bad manifest line: {e}\n{l}")))
        .collect()
}

pub fn try_load_manifest(path: &Path) -> Result<Vec<ManifestRow>, Box<dyn std::error::Error>> {
    let text = std::fs::read_to_string(path)?;
    let mut rows = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        rows.push(serde_json::from_str(line)?);
    }
    Ok(rows)
}

// Same chunk sizes as transcribe_file_blocking.
pub const WHISPER_CHUNK_SAMPLES: usize = 16000 * 180; // 3 minutes
pub const STREAM_CHUNK_SAMPLES: usize = 16000 * 15; // 15 seconds

pub fn transcribe_whisper_chunked(w: &mut WhisperManager, pcm: &[f32]) -> Result<String, String> {
    let mut parts: Vec<String> = Vec::new();
    for chunk in pcm.chunks(WHISPER_CHUNK_SAMPLES) {
        let t = w.transcribe_audio_data(chunk, None)?;
        if !t.trim().is_empty() {
            parts.push(t.trim().to_string());
        }
    }
    Ok(clean_transcript(&parts.join(" ")))
}

pub fn transcribe_granite_chunked(p: &mut GgufAsrManager, pcm: &[f32]) -> Result<String, String> {
    let mut parts: Vec<String> = Vec::new();
    for chunk in pcm.chunks(STREAM_CHUNK_SAMPLES) {
        let t = p.transcribe_chunk(chunk, 16000, None)?;
        if !t.trim().is_empty() {
            parts.push(t.trim().to_string());
        }
    }
    Ok(clean_transcript(&parts.join(" ")))
}

pub fn median(mut xs: Vec<f64>) -> f64 {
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

pub fn wer(ref_text: &str, hyp: &str) -> f64 {
    let r = librispeech_wer::normalize_for_wer(ref_text);
    let h = librispeech_wer::normalize_for_wer(hyp);
    librispeech_wer::word_error_rate(&r, &h)
}

pub fn print_wer_summary(label: &str, results: &HashMap<&str, Vec<f64>>, expected_len: usize) {
    eprintln!("\n=== {label} summary ===");
    if results.is_empty() {
        panic!("No engines produced results. Install at least one model or set TAURSCRIBE_ASR_SMOKE_SKIP=1 for an intentional skip.");
    }
    for (engine, wers) in results {
        assert_eq!(wers.len(), expected_len, "{engine}: every fixture must be evaluated");
        assert!(wers.iter().all(|wer| wer.is_finite()), "{engine}: invalid WER");
        let mean = wers.iter().sum::<f64>() / wers.len() as f64;
        let med = median(wers.clone());
        eprintln!(
            "[SUMMARY] {engine}: mean_wer={mean:.4} median_wer={med:.4} n={}",
            wers.len()
        );
    }
}
