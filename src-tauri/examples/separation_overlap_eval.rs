//! Evaluates the bundled separator end to end in Rust on a 2-speaker mix set
//! made by `make_mixes.py` (dirs with mix.wav, s1.wav, s2.wav, meta.json):
//! real-time factor, no-mean SI-SDR (`si_sdr_no_mean`, not Python's mean-centered
//! SI-SDRi), and whether CAM++ voiceprints from each
//! speaker's other LibriSpeech utterances give each stream to the right speaker
//! (the `overlap_separation` assignment rule). Writes est1/est2.wav per mix.
//!
//! usage: cargo run --release --example separation_overlap_eval -- \
//!          <mix_set_dir> <librispeech_test_clean_dir> <campplus.onnx> <out_dir>
use std::path::{Path, PathBuf};
use taurscribe_lib::overlap_separation::assign_streams;
use taurscribe_lib::speaker_embedding::{cosine_similarity, SpeakerEmbeddingEngine};

fn read(path: &Path) -> Vec<f32> {
    let (pcm, rate) = taurscribe_lib::audio_decode::decode_audio_mono_f32(path).unwrap();
    taurscribe_lib::audio_preprocess::resample_mono_to_16k(&pcm, rate).unwrap()
}

/// Scale-invariant SDR with no mean removal. Python `si_sdri_mean_centered`
/// subtracts the mean first; these numbers are not that SI-SDRi.
fn si_sdr_no_mean(estimated: &[f32], reference: &[f32]) -> f32 {
    let dot: f32 = estimated.iter().zip(reference).map(|(a, b)| a * b).sum();
    let energy: f32 = reference.iter().map(|v| v * v).sum::<f32>().max(1e-12);
    let scale = dot / energy;
    let noise: f32 = estimated
        .iter()
        .zip(reference)
        .map(|(a, b)| (a - scale * b).powi(2))
        .sum();
    10.0 * ((scale * scale * energy).max(1e-12) / noise.max(1e-12)).log10()
}

/// Up to 20 s of a speaker's utterances whose transcript is not `exclude`.
fn speaker_audio(libri: &Path, speaker: &str, exclude: &[&str]) -> Vec<f32> {
    let mut audio = Vec::new();
    let mut chapters: Vec<PathBuf> = std::fs::read_dir(libri.join(speaker))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    chapters.sort();
    for chapter in chapters {
        let name = chapter.file_name().unwrap().to_string_lossy().into_owned();
        let trans = std::fs::read_to_string(chapter.join(format!("{speaker}-{name}.trans.txt"))).unwrap();
        for line in trans.lines() {
            let (id, text) = line.split_once(' ').unwrap();
            if exclude.contains(&text) {
                continue;
            }
            audio.extend(read(&chapter.join(format!("{id}.flac"))));
            if audio.len() >= 16_000 * 20 {
                return audio;
            }
        }
    }
    audio
}

fn write(path: &Path, pcm: &[f32]) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for sample in pcm {
        writer.write_sample(*sample).unwrap();
    }
    writer.finalize().unwrap();
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (set, libri, campplus, out) = (
        Path::new(&a[1]),
        Path::new(&a[2]),
        PathBuf::from(&a[3]),
        Path::new(&a[4]),
    );
    let mut separator = match std::env::var("SEPARATOR_ONNX") {
        // Another export of the separator (SEPARATOR_DYNAMIC=1: any length), for comparisons.
        Ok(path) => taurscribe_lib::voice_separation::Separator::from_file(
            Path::new(&path),
            std::env::var("SEPARATOR_DYNAMIC").as_deref() == Ok("1"),
        )
        .unwrap(),
        Err(_) => taurscribe_lib::voice_separation::Separator::new().unwrap(),
    };
    let mut engine = SpeakerEmbeddingEngine::new();
    engine.set_model_path(campplus);
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(set)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    let (mut audio_s, mut compute_s, mut gains) = (0.0f64, 0.0f64, Vec::new());
    let (mut right, mut wrong, mut skipped) = (0, 0, 0);
    for dir in dirs {
        let meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("meta.json")).unwrap()).unwrap();
        let (mix, s1, s2) = (
            read(&dir.join("mix.wav")),
            read(&dir.join("s1.wav")),
            read(&dir.join("s2.wav")),
        );
        let start = std::time::Instant::now();
        let mut est = separator.separate(&mix).unwrap();
        compute_s += start.elapsed().as_secs_f64();
        audio_s += mix.len() as f64 / 16_000.0;
        let keep = si_sdr_no_mean(&est[0], &s1) + si_sdr_no_mean(&est[1], &s2);
        let swap = si_sdr_no_mean(&est[1], &s1) + si_sdr_no_mean(&est[0], &s2);
        let base = si_sdr_no_mean(&mix, &s1) + si_sdr_no_mean(&mix, &s2);
        gains.push((keep.max(swap) - base) / 2.0);
        let oracle_keep = keep >= swap;
        // Voiceprints of the two speakers from their other utterances.
        let refs = [meta["ref1"].as_str().unwrap(), meta["ref2"].as_str().unwrap()];
        let prints: Vec<Vec<f32>> = ["spk1", "spk2"]
            .iter()
            .map(|k| {
                engine
                    .compute_embedding(&speaker_audio(libri, meta[k].as_str().unwrap(), &refs), 16_000)
                    .unwrap()
            })
            .collect();
        let streams: Vec<Vec<f32>> = est
            .iter()
            .map(|s| engine.compute_embedding(s, 16_000).unwrap())
            .collect();
        let similarity = [
            [
                cosine_similarity(&streams[0], &prints[0]),
                cosine_similarity(&streams[0], &prints[1]),
            ],
            [
                cosine_similarity(&streams[1], &prints[0]),
                cosine_similarity(&streams[1], &prints[1]),
            ],
        ];
        match assign_streams(similarity) {
            Some(k) if k == oracle_keep => right += 1,
            Some(_) => wrong += 1,
            None => skipped += 1,
        }
        taurscribe_lib::voice_separation::match_preview_gain(&mut est, &mix);
        let target = out.join(dir.file_name().unwrap());
        std::fs::create_dir_all(&target).unwrap();
        write(&target.join("est1.wav"), &est[0]);
        write(&target.join("est2.wav"), &est[1]);
    }
    let mean = gains.iter().sum::<f32>() / gains.len() as f32;
    println!(
        "SEPARATION_EVAL mixes={} si_sdr_no_mean_db={mean:.2} rtf={:.3} assign_right={right} assign_wrong={wrong} assign_skipped={skipped}",
        gains.len(),
        compute_s / audio_s
    );
}
