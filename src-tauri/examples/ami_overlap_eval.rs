//! Runs the overlap-aware meeting path on one meeting recording and writes
//! everything needed to score it against per-speaker references (for example
//! AMI's word-level transcripts) with `scripts/separation/score_ami_overlap.py`:
//! the diarizer's raw segments and tidy turns, and for each detected two-speaker
//! overlap, what today's pipeline gets (ASR on the mixture, given to the speaker
//! who owns that moment after tidying) and what each separated, voiceprint-
//! assigned stream says, with its loudness relative to the mixture so a silence
//! gate can be tuned offline. Nothing in the app is changed or written.
//!
//! usage: cargo run --release --example ami_overlap_eval -- \
//!          <audio> <granite.gguf> <campplus.onnx> <out.jsonl>
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use taurscribe_lib::neural_diarizer::SpeakerTurn;
use taurscribe_lib::overlap_separation::{clean_speech, find_overlaps, transcribe_overlap, OverlapRegion};
use taurscribe_lib::speaker_embedding::SpeakerEmbeddingEngine;

/// Same span the separated streams are transcribed over (overlap ± 250 ms).
const ASR_PAD_MS: u64 = 250;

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

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (pcm, rate) = taurscribe_lib::audio_decode::decode_audio_mono_f32(Path::new(&a[1])).unwrap();
    let pcm = taurscribe_lib::audio_preprocess::resample_mono_to_16k(&pcm, rate).unwrap();
    let mut out = std::io::BufWriter::new(std::fs::File::create(&a[4]).unwrap());
    let started = std::time::Instant::now();
    let (turns, raw) = taurscribe_lib::neural_diarizer::diarize_16k_with_raw(&pcm).unwrap();
    let diarize_s = started.elapsed().as_secs_f64();
    let overlaps = find_overlaps(&raw);
    writeln!(
        out,
        "{}",
        json!({"kind": "meeting", "audio_s": pcm.len() as f64 / 16_000.0, "diarize_s": diarize_s,
               "turns": turns_json(&turns), "raw": turns_json(&raw), "regions": overlaps.len()})
    )
    .unwrap();
    let mut asr = taurscribe_lib::gguf_asr::GgufAsr::load(Path::new(&a[2])).unwrap();
    let mut engine = SpeakerEmbeddingEngine::new();
    engine.set_model_path(PathBuf::from(&a[3]));
    let mut separator = taurscribe_lib::voice_separation::Separator::new().unwrap();
    let mut prints = std::collections::HashMap::new();
    let (mut mixture_s, mut path_s) = (0.0f64, 0.0f64);
    for region in &overlaps {
        let s = (region.start_ms.saturating_sub(ASR_PAD_MS) as usize * 16).min(pcm.len());
        let e = ((region.end_ms + ASR_PAD_MS) as usize * 16).min(pcm.len());
        let t0 = std::time::Instant::now();
        let mixture = asr.transcribe(&pcm[s..e]).unwrap_or_default();
        mixture_s += t0.elapsed().as_secs_f64();
        let mixture_rms = rms(&pcm[s..e]);
        let mut record = json!({"kind": "region", "start_ms": region.start_ms, "end_ms": region.end_ms,
            "speakers": region.speakers, "owner": owner(&turns, region), "mixture": mixture.trim()});
        let mut voiceprints = Vec::new();
        for speaker in region.speakers {
            let print = prints.entry(speaker).or_insert_with(|| {
                clean_speech(&pcm, &raw, &overlaps, speaker)
                    .and_then(|audio| engine.compute_embedding(&audio, 16_000).ok())
            });
            voiceprints.extend(print.clone());
        }
        if voiceprints.len() < 2 {
            record["skipped"] = json!("no_voiceprint");
        } else {
            let mut levels = Vec::new();
            let t1 = std::time::Instant::now();
            let result = transcribe_overlap(
                &pcm,
                region,
                &mut |audio| separator.separate(audio),
                [&voiceprints[0], &voiceprints[1]],
                &mut |audio| engine.compute_embedding(audio, 16_000).ok(),
                &mut |audio| {
                    levels.push(20.0 * (rms(audio).max(1e-9) / mixture_rms.max(1e-9)).log10());
                    asr.transcribe(audio)
                },
            );
            path_s += t1.elapsed().as_secs_f64();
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
        }
        writeln!(out, "{record}").unwrap();
    }
    writeln!(out, "{}", json!({"kind": "done", "mixture_asr_s": mixture_s, "overlap_path_s": path_s, "total_s": started.elapsed().as_secs_f64()}))
        .unwrap();
}
