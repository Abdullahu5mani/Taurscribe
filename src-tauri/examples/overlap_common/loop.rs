//! One overlap loop for the AMI JSONL scorer and the stdout meeting probe.
//! JSONL keeps AMI's pad, owner, rel_db, and timing footer. Stdout keeps the
//! probe's per-region print and the used/skipped line. `SEPARATOR_ONNX` is
//! only read on the JSONL path.
// Shared across overlap/separation examples; each binary uses a subset of helpers.
#![allow(dead_code)]
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::json;
use taurscribe_lib::meetings::neural_diarizer::SpeakerTurn;
use taurscribe_lib::meetings::overlap_separation::{
    clean_speech, find_overlaps, find_overlaps_min, transcribe_overlap, OverlapRegion, MIN_OVERLAP_MS,
};
use taurscribe_lib::meetings::speaker_embedding::SpeakerEmbeddingEngine;

/// Same span the AMI path transcribes the mixture over (overlap ± 250 ms).
const ASR_PAD_MS: u64 = 250;

enum Mode {
    Jsonl { out: PathBuf },
    Stdout { max_minutes: f64 },
}

fn rms(audio: &[f32]) -> f32 {
    (audio.iter().map(|v| v * v).sum::<f32>() / audio.len().max(1) as f32).sqrt()
}

fn turns_json(turns: &[SpeakerTurn]) -> serde_json::Value {
    turns.iter().map(|t| json!([t.start_ms, t.end_ms, t.speaker])).collect()
}

/// Speaker that owns the most of `region` after tidying (today's transcript).
fn owner(turns: &[SpeakerTurn], region: &OverlapRegion) -> Option<usize> {
    let mut best = (0u64, None);
    for t in turns {
        let shared = t
            .end_ms
            .min(region.end_ms)
            .saturating_sub(t.start_ms.max(region.start_ms));
        if shared > best.0 {
            best = (shared, Some(t.speaker));
        }
    }
    best.1
}

fn mixture_span(region: &OverlapRegion, len: usize, padded: bool) -> (usize, usize) {
    if padded {
        let s = (region.start_ms.saturating_sub(ASR_PAD_MS) as usize * 16).min(len);
        let e = ((region.end_ms + ASR_PAD_MS) as usize * 16).min(len);
        (s, e)
    } else {
        (
            (region.start_ms as usize * 16).min(len),
            (region.end_ms as usize * 16).min(len),
        )
    }
}

pub fn load_separator() -> taurscribe_lib::meetings::voice_separation::Separator {
    match std::env::var("SEPARATOR_ONNX") {
        // Another export of the separator (SEPARATOR_DYNAMIC=1: any length), for comparisons.
        Ok(path) => taurscribe_lib::meetings::voice_separation::Separator::from_file(
            Path::new(&path),
            std::env::var("SEPARATOR_DYNAMIC").as_deref() == Ok("1"),
        )
        .unwrap(),
        Err(_) => taurscribe_lib::meetings::voice_separation::Separator::new().unwrap(),
    }
}

fn run(audio: &Path, granite: &Path, campplus: &Path, mode: Mode) {
    let jsonl = matches!(mode, Mode::Jsonl { .. });
    let (pcm, rate) = taurscribe_lib::audio::audio_decode::decode_audio_mono_f32(audio).unwrap();
    let mut pcm = taurscribe_lib::audio::audio_preprocess::resample_mono_to_16k(&pcm, rate).unwrap();
    if let Mode::Stdout { max_minutes } = &mode {
        pcm.truncate((max_minutes * 60.0 * 16_000.0) as usize);
    }
    let started = std::time::Instant::now();
    let (turns, raw) = taurscribe_lib::meetings::neural_diarizer::diarize_16k_with_raw(&pcm).unwrap();
    let diarize_s = started.elapsed().as_secs_f64();
    let min_ms = if jsonl {
        std::env::var("OVERLAP_MIN_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(MIN_OVERLAP_MS)
    } else {
        MIN_OVERLAP_MS
    };
    let overlaps = if jsonl {
        find_overlaps_min(&raw, min_ms)
    } else {
        find_overlaps(&raw)
    };
    let mut out = if let Mode::Jsonl { out } = &mode {
        Some(std::io::BufWriter::new(std::fs::File::create(out).unwrap()))
    } else {
        None
    };
    if let Some(out) = out.as_mut() {
        writeln!(
            out,
            "{}",
            json!({"kind": "meeting", "audio_s": pcm.len() as f64 / 16_000.0, "diarize_s": diarize_s,
                   "turns": turns_json(&turns), "raw": turns_json(&raw), "regions": overlaps.len(), "min_overlap_ms": min_ms})
        )
        .unwrap();
    } else {
        let overlap_ms: u64 = overlaps.iter().map(|o| o.end_ms - o.start_ms).sum();
        println!(
            "PROBE audio_s={:.0} tidy_turns={} raw_segments={} overlaps={} overlap_s={:.1}",
            pcm.len() as f64 / 16_000.0,
            turns.len(),
            raw.len(),
            overlaps.len(),
            overlap_ms as f64 / 1000.0
        );
    }
    let mut asr = taurscribe_lib::speech::gguf_asr::GgufAsr::load(granite).unwrap();
    let mut engine = SpeakerEmbeddingEngine::new();
    engine.set_model_path(PathBuf::from(campplus));
    let mut separator = if jsonl {
        load_separator()
    } else {
        taurscribe_lib::meetings::voice_separation::Separator::new().unwrap()
    };
    let mut prints = std::collections::HashMap::new();
    let (mut mixture_s, mut path_s) = (0.0f64, 0.0f64);
    let (mut used, mut skipped, mut no_print, mut separate_s) = (0u64, 0u64, 0u64, 0.0f64);
    for region in &overlaps {
        let mut voiceprints = Vec::new();
        for speaker in region.speakers {
            let print = prints.entry(speaker).or_insert_with(|| {
                clean_speech(&pcm, &raw, &overlaps, speaker)
                    .and_then(|audio| engine.compute_embedding(&audio, 16_000).ok())
            });
            voiceprints.extend(print.clone());
        }
        if !jsonl && voiceprints.len() < 2 {
            no_print += 1;
            continue;
        }
        let (s, e) = mixture_span(region, pcm.len(), jsonl);
        let t0 = std::time::Instant::now();
        let mixture = asr.transcribe(&pcm[s..e]).unwrap_or_default();
        if jsonl {
            mixture_s += t0.elapsed().as_secs_f64();
        }
        if jsonl && voiceprints.len() < 2 {
            let record = json!({"kind": "region", "start_ms": region.start_ms, "end_ms": region.end_ms,
                "speakers": region.speakers, "owner": owner(&turns, region), "mixture": mixture.trim(),
                "skipped": "no_voiceprint"});
            writeln!(out.as_mut().unwrap(), "{record}").unwrap();
            continue;
        }
        let mixture_rms = rms(&pcm[s..e]);
        let mut levels = Vec::new();
        let t1 = std::time::Instant::now();
        let result = transcribe_overlap(
            &pcm,
            region,
            &mut |audio| separator.separate(audio),
            [&voiceprints[0], &voiceprints[1]],
            &mut |audio| engine.compute_embedding(audio, 16_000).ok(),
            &mut |audio| {
                if jsonl {
                    levels.push(20.0 * (rms(audio).max(1e-9) / mixture_rms.max(1e-9)).log10());
                }
                asr.transcribe(audio)
            },
        );
        let elapsed = t1.elapsed().as_secs_f64();
        if jsonl {
            path_s += elapsed;
            let mut record = json!({"kind": "region", "start_ms": region.start_ms, "end_ms": region.end_ms,
                "speakers": region.speakers, "owner": owner(&turns, region), "mixture": mixture.trim()});
            match result {
                Ok(Some(lines)) => {
                    record["lines"] = lines
                        .iter()
                        .zip(&levels)
                        .map(|(l, db)| json!({"speaker": l.speaker, "text": l.text, "similarity": l.similarity, "rel_db": db}))
                        .collect();
                }
                Ok(None) => record["skipped"] = json!("unclear"),
                Err(err) => record["skipped"] = json!(format!("error: {err}")),
            }
            writeln!(out.as_mut().unwrap(), "{record}").unwrap();
        } else {
            separate_s += elapsed;
            let result = result.unwrap();
            println!(
                "\n[{:.1}-{:.1} s] speakers {:?}\n  mixture: {mixture}",
                region.start_ms as f64 / 1000.0,
                region.end_ms as f64 / 1000.0,
                region.speakers
            );
            match result {
                Some(lines) => {
                    used += 1;
                    for line in lines {
                        println!("  speaker {} (sim {:.2}): {}", line.speaker, line.similarity, line.text);
                    }
                }
                None => {
                    skipped += 1;
                    println!("  (skipped: voiceprints do not separate the streams clearly)");
                }
            }
        }
    }
    if let Some(out) = out.as_mut() {
        writeln!(
            out,
            "{}",
            json!({"kind": "done", "mixture_asr_s": mixture_s, "overlap_path_s": path_s, "total_s": started.elapsed().as_secs_f64()})
        )
        .unwrap();
    } else {
        println!("\nPROBE used={used} skipped_unclear={skipped} skipped_no_voiceprint={no_print} separate_and_asr_s={separate_s:.1}");
    }
}

pub fn run_jsonl(audio: &str, granite: &str, campplus: &str, out: &str) {
    run(
        Path::new(audio),
        Path::new(granite),
        Path::new(campplus),
        Mode::Jsonl {
            out: PathBuf::from(out),
        },
    );
}

pub fn run_stdout(audio: &str, granite: &str, campplus: &str, max_minutes: f64) {
    run(
        Path::new(audio),
        Path::new(granite),
        Path::new(campplus),
        Mode::Stdout { max_minutes },
    );
}
