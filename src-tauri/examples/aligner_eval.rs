//! Word-boundary accuracy of the bundled refiner (Tick) on simulated turns
//! (written by `training/aligner/evaluate.py --manifest`).
//! usage: aligner_eval <turns.jsonl> [--no-rescue] [--seeds-only] [--dump words.jsonl]
//! Prints a JSON summary: mean / median absolute error and the share within
//! 20/50/100 ms of the MFA reference, for the proportional estimates and the
//! refiner, plus the time it took; per group too when turns carry a `group`.
//! `--dump` writes every word's reference, estimate and result as JSON lines.
use serde::Deserialize;
use std::io::{BufRead, Read, Seek, SeekFrom};

#[derive(Deserialize)]
struct Turn {
    #[serde(default)]
    id: String,
    audio: String,
    offset: u64,
    samples: u64,
    start: f64,
    end: f64,
    words: Vec<String>,
    #[serde(rename = "ref")]
    reference: Vec<(f64, f64)>,
    /// Optional label (e.g. turn length and overlap); errors are also summarised per group.
    #[serde(default)]
    group: String,
}

/// Errors of each method on one group of turns.
#[derive(Default)]
struct Errors {
    turns: usize,
    estimate: Vec<f64>,
    refiner: Vec<f64>,
}

impl Errors {
    fn json(&mut self) -> serde_json::Value {
        serde_json::json!({
            "turns": self.turns,
            "estimate": summary(&mut self.estimate),
            "refiner": summary(&mut self.refiner),
        })
    }
}

/// Millisecond spans from the app's `seeds()`. The proportional formula stays there.
fn seed_spans(words: &[String], start_ms: u64, end_ms: u64) -> Vec<(u64, u64)> {
    let turn = taurscribe_lib::meetings::commands::align::InputTurn {
        id: 0,
        text: words.join(" "),
        start: start_ms,
        end: end_ms,
    };
    taurscribe_lib::meetings::commands::align::seeds(&turn)
        .words
        .iter()
        .map(|word| ((word.start * 1000.0).round() as u64, (word.end * 1000.0).round() as u64))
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
    // `--seeds-only` compares the app's seeds and does not load the refiner.
    let seeds_only = args.iter().any(|a| a == "--seeds-only");
    let mut refiner = if seeds_only {
        None
    } else {
        let mut loaded = taurscribe_lib::speech::tick::Refiner::load().unwrap();
        if args.iter().any(|a| a == "--no-rescue") {
            loaded = loaded.without_rescue();
        }
        Some(loaded)
    };
    let (mut e_est, mut e_ref) = (Vec::new(), Vec::new());
    let mut t_ref = 0f64;
    let (mut turns, mut refined_words, mut words_total) = (0, 0, 0);
    let mut files = std::collections::HashMap::new();
    let mut dump = args
        .iter()
        .position(|a| a == "--dump")
        .map(|i| std::io::BufWriter::new(std::fs::File::create(&args[i + 1]).unwrap()));
    let mut groups: std::collections::BTreeMap<String, Errors> = Default::default();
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
        let est = seed_spans(&t.words, s, e);
        let group = groups.entry(t.group.clone()).or_default();
        group.turns += 1;
        let err = |got: &[(u64, u64)], into: &mut Vec<f64>| {
            for ((gs, ge), (rs, re)) in got.iter().zip(&t.reference) {
                into.push((*gs as f64 - rs * 1000.0).abs());
                into.push((*ge as f64 - re * 1000.0).abs());
            }
        };
        err(&est, &mut e_est);
        err(&est, &mut group.estimate);
        let refined = if let Some(refiner) = refiner.as_mut() {
            let clock = std::time::Instant::now();
            let refined = refiner.refine_turn(&mut pcm.as_slice(), s, e, &words).unwrap();
            t_ref += clock.elapsed().as_secs_f64();
            refined
        } else {
            None
        };
        let got: Vec<(u64, u64)> = match &refined {
            Some(ws) => {
                refined_words += ws.iter().filter(|w| w.refined).count();
                ws.iter().map(|w| (w.start_ms, w.end_ms)).collect()
            }
            None => est.clone(),
        };
        words_total += words.len();
        err(&got, &mut e_ref);
        err(&got, &mut group.refiner);
        if let Some(f) = dump.as_mut() {
            use std::io::Write;
            for (i, w) in t.words.iter().enumerate() {
                let r = t.reference[i];
                let seen = refined.as_ref().is_some_and(|ws| ws[i].refined);
                writeln!(
                    f,
                    "{}",
                    serde_json::json!({"turn": t.id, "group": t.group, "i": i, "n": t.words.len(),
                    "word": w, "ref": [(r.0 * 1000.0).round(), (r.1 * 1000.0).round()], "est": [est[i].0, est[i].1],
                    "tick": [got[i].0, got[i].1], "seen": seen, "turn_ms": [s, e]})
                )
                .unwrap();
            }
        }
        turns += 1;
    }
    let mut out = serde_json::json!({
        "manifest": args[1], "turns": turns,
        "estimate": summary(&mut e_est),
        "refiner": summary(&mut e_ref),
        "refiner_seconds": (t_ref * 10.0).round() / 10.0,
        "refined_word_share": (refined_words as f64 / words_total.max(1) as f64 * 1000.0).round() / 1000.0,
        "model_bytes": taurscribe_lib::speech::tick::MODEL_BYTES,
    });
    if groups.len() > 1 || !groups.contains_key("") {
        let by_group: serde_json::Map<String, serde_json::Value> =
            groups.iter_mut().map(|(name, g)| (name.clone(), g.json())).collect();
        out["by_group"] = serde_json::Value::Object(by_group);
    }
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}
