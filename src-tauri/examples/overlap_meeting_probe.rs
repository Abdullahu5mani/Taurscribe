//! Runs the overlap-aware meeting path (`overlap_separation`) on a recording
//! and prints, for each two-speaker overlap, what the meeting transcript gets
//! today (ASR on the mixture) and what each separated, voiceprint-assigned
//! stream says. Nothing is written; this is for judging the automatic path on
//! real meetings, which have no word-level references for overlaps.
//!
//! usage: cargo run --release --example overlap_meeting_probe -- \
//!          <audio> <granite.gguf> <campplus.onnx> [max_minutes]
use std::path::{Path, PathBuf};
use taurscribe_lib::overlap_separation::{clean_speech, find_overlaps, transcribe_overlap};
use taurscribe_lib::speaker_embedding::SpeakerEmbeddingEngine;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let minutes: f64 = a.get(4).map(|m| m.parse().unwrap()).unwrap_or(10.0);
    let (pcm, rate) = taurscribe_lib::audio_decode::decode_audio_mono_f32(Path::new(&a[1])).unwrap();
    let mut pcm = taurscribe_lib::audio_preprocess::resample_mono_to_16k(&pcm, rate).unwrap();
    pcm.truncate((minutes * 60.0 * 16_000.0) as usize);
    let (turns, raw) = taurscribe_lib::neural_diarizer::diarize_16k_with_raw(&pcm).unwrap();
    let overlaps = find_overlaps(&raw);
    let overlap_ms: u64 = overlaps.iter().map(|o| o.end_ms - o.start_ms).sum();
    println!(
        "PROBE audio_s={:.0} tidy_turns={} raw_segments={} overlaps={} overlap_s={:.1}",
        pcm.len() as f64 / 16_000.0,
        turns.len(),
        raw.len(),
        overlaps.len(),
        overlap_ms as f64 / 1000.0
    );
    let mut asr = taurscribe_lib::gguf_asr::GgufAsr::load(Path::new(&a[2])).unwrap();
    let mut engine = SpeakerEmbeddingEngine::new();
    engine.set_model_path(PathBuf::from(&a[3]));
    let mut separator = taurscribe_lib::voice_separation::Separator::new().unwrap();
    let mut prints = std::collections::HashMap::new();
    let (mut used, mut skipped, mut no_print, mut separate_s) = (0, 0, 0, 0.0f64);
    for region in &overlaps {
        let mut voiceprints = Vec::new();
        for speaker in region.speakers {
            let print = prints.entry(speaker).or_insert_with(|| {
                clean_speech(&pcm, &raw, &overlaps, speaker)
                    .and_then(|audio| engine.compute_embedding(&audio, 16_000).ok())
            });
            voiceprints.extend(print.clone());
        }
        if voiceprints.len() < 2 {
            no_print += 1;
            continue;
        }
        let (s, e) = (
            (region.start_ms as usize * 16).min(pcm.len()),
            (region.end_ms as usize * 16).min(pcm.len()),
        );
        let mixture = asr.transcribe(&pcm[s..e]).unwrap_or_default();
        let start = std::time::Instant::now();
        let result = transcribe_overlap(
            &pcm,
            region,
            &mut |audio| separator.separate(audio),
            [&voiceprints[0], &voiceprints[1]],
            &mut |audio| engine.compute_embedding(audio, 16_000).ok(),
            &mut |audio| asr.transcribe(audio),
        )
        .unwrap();
        separate_s += start.elapsed().as_secs_f64();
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
    println!("\nPROBE used={used} skipped_unclear={skipped} skipped_no_voiceprint={no_print} separate_and_asr_s={separate_s:.1}");
}
