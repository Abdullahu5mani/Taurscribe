//! Word-boundary accuracy of the bundled refiner and the wav2vec2 aligner on the
//! same simulated turns (written by `scripts/aligner/evaluate.py --manifest`).
//! usage: aligner_eval <turns.jsonl> [--no-wav2vec2]
//! Prints a JSON summary: mean / median absolute error and the share within
//! 20/50/100 ms of the MFA reference, for the proportional estimates, the
//! refiner and wav2vec2, plus the time each took.
use serde::Deserialize;
use std::io::{BufRead, Read, Seek, SeekFrom};

#[derive(Deserialize)]
struct Turn {
    audio: String,
    offset: u64,
    samples: u64,
    start: f64,
    end: f64,
    words: Vec<String>,
    #[serde(rename = "ref")]
    reference: Vec<(f64, f64)>,
}

fn estimates(words: &[String], start_ms: u64, end_ms: u64) -> Vec<(u64, u64)> {
    // Same as `seeds()` in commands/align.rs.
    let weight: usize = words.iter().map(|w| w.chars().count() + 1).sum();
    let span = (end_ms - start_ms) as f64;
    let mut at = start_ms as f64;
    words
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let e = if i + 1 == words.len() {
                end_ms as f64
            } else {
                at + span * (w.chars().count() + 1) as f64 / weight as f64
            };
            let r = (at.round() as u64, e.round() as u64);
            at = e;
            r
        })
        .collect()
}

fn summary(errs: &mut [f64]) -> serde_json::Value {
    errs.sort_by(f64::total_cmp);
    let n = errs.len().max(1) as f64;
    let within = |ms: f64| (errs.iter().filter(|&&e| e <= ms).count() as f64 / n * 1000.0).round() / 1000.0;
    serde_json::json!({
        "n": errs.len(),
        "mean_ms": (errs.iter().sum::<f64>() / n * 10.0).round() / 10.0,
        "median_ms": errs.get(errs.len() / 2).copied().unwrap_or(0.0),
        "within_20ms": within(20.0), "within_50ms": within(50.0), "within_100ms": within(100.0),
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let use_w2v = !args.iter().any(|a| a == "--no-wav2vec2");
    let mut refiner = taurscribe_lib::tick::Refiner::load().unwrap();
    let mut w2v =
        use_w2v.then(|| taurscribe_lib::word_align::WordAligner::load().expect("wav2vec2 word-aligner model"));
    let (mut e_est, mut e_ref, mut e_w2v, mut e_w2v_est) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut t_ref, mut t_w2v) = (0f64, 0f64);
    let (mut turns, mut w2v_failed, mut refined_words, mut words_total) = (0, 0, 0, 0);
    let mut files = std::collections::HashMap::new();
    for line in std::io::BufReader::new(std::fs::File::open(&args[1]).unwrap()).lines() {
        let t: Turn = serde_json::from_str(&line.unwrap()).unwrap();
        let file = files
            .entry(t.audio.clone())
            .or_insert_with(|| std::fs::File::open(&t.audio).unwrap());
        let mut bytes = vec![0u8; t.samples as usize * 2];
        file.seek(SeekFrom::Start(t.offset * 2)).unwrap();
        file.read_exact(&mut bytes).unwrap();
        let pcm: Vec<f32> = bytes
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .collect();
        // Turn edges in whole milliseconds, as the app stores them.
        let (s, e) = ((t.start * 1000.0).round() as u64, (t.end * 1000.0).round() as u64);
        let words: Vec<&str> = t.words.iter().map(String::as_str).collect();
        let est = estimates(&t.words, s, e);
        let err = |got: &[(u64, u64)], into: &mut Vec<f64>| {
            for ((gs, ge), (rs, re)) in got.iter().zip(&t.reference) {
                into.push((*gs as f64 - rs * 1000.0).abs());
                into.push((*ge as f64 - re * 1000.0).abs());
            }
        };
        err(&est, &mut e_est);
        let clock = std::time::Instant::now();
        let refined = refiner.refine_turn(&mut pcm.as_slice(), s, e, &words).unwrap();
        t_ref += clock.elapsed().as_secs_f64();
        let got: Vec<(u64, u64)> = match &refined {
            Some(ws) => {
                refined_words += ws.iter().filter(|w| w.refined).count();
                ws.iter().map(|w| (w.start_ms, w.end_ms)).collect()
            }
            None => est.clone(),
        };
        words_total += words.len();
        err(&got, &mut e_ref);
        if let Some(w2v) = w2v.as_mut() {
            let a = ((s * 16) as usize).min(pcm.len());
            let b = ((e * 16) as usize).min(pcm.len());
            let clock = std::time::Instant::now();
            let aligned = w2v.align(&pcm[a..b], &t.words.join(" "));
            t_w2v += clock.elapsed().as_secs_f64();
            let got: Vec<(u64, u64)> = match aligned {
                Some(ws) if ws.len() == words.len() => ws.iter().map(|w| (s + w.start_ms, s + w.end_ms)).collect(),
                _ => {
                    w2v_failed += 1;
                    est.clone()
                }
            };
            err(&got, &mut e_w2v);
            err(&est, &mut e_w2v_est);
        }
        turns += 1;
    }
    let mut out = serde_json::json!({
        "manifest": args[1], "turns": turns,
        "estimate": summary(&mut e_est),
        "refiner": summary(&mut e_ref),
        "refiner_seconds": (t_ref * 10.0).round() / 10.0,
        "refined_word_share": (refined_words as f64 / words_total.max(1) as f64 * 1000.0).round() / 1000.0,
        "model_bytes": taurscribe_lib::tick::MODEL_BYTES,
    });
    if use_w2v {
        out["wav2vec2"] = summary(&mut e_w2v);
        out["wav2vec2_seconds"] = serde_json::json!((t_w2v * 10.0).round() / 10.0);
        out["wav2vec2_failed_turns_kept_estimates"] = serde_json::json!(w2v_failed);
    }
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}
