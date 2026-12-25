// Shared by several test binaries; each uses only some of these helpers.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// Resolves `jfk.wav`: checks `JFK_WAV` env, then repo and fixture fallback paths.
pub fn resolve_jfk_wav() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("JFK_WAV") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for rel in [
        "../taurscribe-runtime/samples/jfk.wav",
        "tests/fixtures/jfk.wav",
        "../jfk.wav",
    ] {
        let p = manifest.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn load_wav_mono_f32(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let mut reader = hound::WavReader::open(path).map_err(|e| e.to_string())?;
    let spec = reader.spec();
    let rate = spec.sample_rate;
    let ch = spec.channels.max(1) as usize;

    let mono: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => {
            let interleaved: Vec<f32> = reader
                .samples::<f32>()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            if ch <= 1 {
                interleaved
            } else {
                interleaved
                    .chunks(ch)
                    .map(|fr| fr.iter().sum::<f32>() / ch as f32)
                    .collect()
            }
        }
        hound::SampleFormat::Int => {
            if spec.bits_per_sample != 16 {
                return Err(format!(
                    "test helper supports only 16-bit int WAV, got {} bits",
                    spec.bits_per_sample
                ));
            }
            let interleaved: Vec<i16> = reader
                .samples::<i16>()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            let g = 1.0 / 32768.0;
            if ch <= 1 {
                interleaved.iter().map(|&x| x as f32 * g).collect()
            } else {
                interleaved
                    .chunks(ch)
                    .map(|fr| fr.iter().map(|&x| x as f32).sum::<f32>() / ch as f32 * g)
                    .collect()
            }
        }
    };

    Ok((mono, rate))
}

/// Loads `jfk.wav` and runs the full pre-processing chain (resample -> trim -> preprocess).
pub fn jfk_pcm16_preprocessed_for_asr() -> Result<(PathBuf, Vec<f32>), String> {
    let path = resolve_jfk_wav().ok_or("jfk.wav not found (tests/fixtures/jfk.wav, ../jfk.wav, or JFK_WAV)")?;
    let (mono, rate) = load_wav_mono_f32(&path)?;
    if mono.is_empty() {
        return Err("jfk.wav has no samples".into());
    }
    let mut pcm16 = taurscribe_lib::audio::audio_preprocess::resample_mono_to_16k(&mono, rate)?;
    taurscribe_lib::audio::audio_preprocess::trim_file_buffer_edges_16k(&mut pcm16);
    if pcm16.is_empty() {
        return Err("edge trim emptied jfk buffer".into());
    }
    taurscribe_lib::audio::audio_preprocess::preprocess_assembled_speech_16k(&mut pcm16);
    if pcm16.is_empty() {
        return Err("preprocess emptied jfk buffer".into());
    }
    Ok((path, pcm16))
}
