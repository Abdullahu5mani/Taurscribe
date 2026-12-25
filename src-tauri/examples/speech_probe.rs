//! Runs a speech model and the speaker model through the app's own loaders, on
//! a chosen device, with timings and memory.
//!
//! usage: cargo run --example speech_probe -- <whisper|granite|cohere|speakers> <model-id|-> <auto|cpu|device-id> <audio>...
//!
//! Models come from the app's folder; TAURSCRIBE_TEST_PROFILE picks another one.
//! One JSON line for the load, then one per file.
use std::path::Path;
use std::time::Instant;
use taurscribe_lib::audio::audio_decode;
use taurscribe_lib::audio::audio_preprocess;
use taurscribe_lib::meetings::neural_diarizer;
use taurscribe_lib::speech::gguf_asr;
use taurscribe_lib::speech::gpu;
use taurscribe_lib::speech::whisper;

fn memory_mb() -> u64 {
    let pid = sysinfo::get_current_pid().unwrap();
    let mut system = sysinfo::System::new().unwrap();
    let _ = system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).map_or(0, |p| p.memory() / 1_000_000)
}

fn load_16k(path: &str) -> Vec<f32> {
    let (samples, rate) = audio_decode::decode_audio_mono_f32(Path::new(path)).unwrap();
    if rate == 16_000 {
        return samples;
    }
    audio_preprocess::resample_mono_to_16k(&samples, rate).unwrap()
}

type Transcribe = Box<dyn FnMut(&[f32]) -> Result<String, String>>;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [engine, model, device, files @ ..] = args.as_slice() else {
        panic!("usage: speech_probe <whisper|granite|cohere|speakers> <model-id|-> <auto|cpu|device-id> <audio>...");
    };
    gpu::set_preferred_device(device);
    let devices: Vec<_> = gpu::compute_devices().into_iter().map(|d| d.id).collect();
    let started = Instant::now();
    let (loaded, on, mut run): (String, String, Transcribe) = match engine.as_str() {
        "whisper" => {
            let mut manager = whisper::WhisperManager::new();
            let loaded = manager.initialize(Some(model), false).unwrap();
            let on = manager.device_key().to_string();
            (
                loaded,
                on,
                Box::new(move |pcm| manager.transcribe_audio_data(pcm, None)),
            )
        }
        "granite" | "cohere" => {
            let mut manager = if engine == "granite" {
                gguf_asr::GgufAsrManager::granite()
            } else {
                gguf_asr::GgufAsrManager::cohere()
            };
            let loaded = manager.initialize(Some(model), false).unwrap();
            let on = manager.device_key().to_string();
            (
                loaded,
                on,
                Box::new(move |pcm| manager.transcribe_audio_data(pcm, None)),
            )
        }
        "speakers" => {
            let run = |pcm: &[f32]| {
                let (turns, _) = neural_diarizer::diarize_16k_with_raw(pcm)?;
                let speakers: std::collections::BTreeSet<_> = turns.iter().map(|t| t.speaker).collect();
                Ok(format!("{} turns, {} speakers", turns.len(), speakers.len()))
            };
            ("per file".into(), device.clone(), Box::new(run))
        }
        other => panic!("unknown engine {other}"),
    };
    println!(
        "{}",
        serde_json::json!({"engine": engine, "model": model, "asked": device, "on": on, "loaded": loaded,
            "flavor": gpu::build_flavor(), "devices": devices, "load_ms": started.elapsed().as_millis(), "mb": memory_mb()})
    );
    for file in files {
        let pcm = load_16k(file);
        let seconds = pcm.len() as f64 / 16_000.0;
        // The second run is the one a user meets once the model is warm.
        for pass in ["first", "warm"] {
            let started = Instant::now();
            let text = run(&pcm);
            let took = started.elapsed().as_secs_f64();
            println!(
                "{}",
                serde_json::json!({"file": Path::new(file).file_name().unwrap().to_string_lossy(), "pass": pass,
                    "audio_s": seconds, "ms": (took * 1e3) as u64, "speed": seconds / took, "text": text, "mb": memory_mb()})
            );
        }
    }
}
