use super::*;
use std::time::{Duration, Instant};

/// Times a dictation's finishing step (speech check, reading the recording,
/// final pass) for each model, after each idle gap: a GPU that has idled
/// while someone talks runs the first inference slower.
///
/// TAURSCRIBE_LATENCY_MODELS=granite-speech-5-nc,qwen3-asr-0.6b,whisper:small.en-q5_1
/// TAURSCRIBE_LATENCY_GAPS=6000,0 (ms idle before each finish)
/// TAURSCRIBE_LATENCY_WARMUP=1 starts a warm-up inference as Stop arrives
/// TAURSCRIBE_LATENCY_WHISPER_FAST=1 decodes Whisper greedily, as on macOS
/// TAURSCRIBE_LATENCY_KEEPWARM_MS=250 keeps the GPU ready while idle, a run that often
/// TAURSCRIBE_LATENCY_KEEPWARM_TARGET_MS=60 of GPU time per keep-ready run
/// TAURSCRIBE_LATENCY_WAV=clip.wav (default: the public JFK fixture)
#[test]
#[ignore = "Requires installed models named in TAURSCRIBE_LATENCY_MODELS"]
fn dictation_finish_latency() {
    let models = std::env::var("TAURSCRIBE_LATENCY_MODELS").expect("Set TAURSCRIBE_LATENCY_MODELS");
    let gaps: Vec<u64> = std::env::var("TAURSCRIBE_LATENCY_GAPS")
        .unwrap_or_else(|_| "6000,0,6000,0".into())
        .split(',')
        .map(|g| g.trim().parse().unwrap())
        .collect();
    let warmup = std::env::var("TAURSCRIBE_LATENCY_WARMUP").is_ok_and(|v| v == "1");
    let keep_warm: Option<u64> = std::env::var("TAURSCRIBE_LATENCY_KEEPWARM_MS")
        .ok()
        .map(|v| v.parse().unwrap());
    let keep_target_ms: u64 = std::env::var("TAURSCRIBE_LATENCY_KEEPWARM_TARGET_MS")
        .map(|v| v.parse().unwrap())
        .unwrap_or(60);
    let whisper_decoding = if std::env::var("TAURSCRIBE_LATENCY_WHISPER_FAST").is_ok_and(|v| v == "1") {
        crate::whisper::Decoding::Fast
    } else {
        crate::whisper::Decoding::Accurate
    };
    let clip = std::env::var("TAURSCRIBE_LATENCY_WAV")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav"));
    let path = clip.to_str().unwrap().to_string();
    let vad = Arc::new(std::sync::Mutex::new(crate::vad::VADManager::new().unwrap()));
    for model in models.split(',').map(str::trim) {
        // Whisper models are named by file stem: whisper:base.en-q5_1 is ggml-base.en-q5_1.bin.
        let engine = if model.starts_with("whisper:") {
            ASREngine::Whisper
        } else if model.starts_with("qwen3") {
            ASREngine::Qwen3
        } else if model.starts_with("parakeet") {
            ASREngine::Parakeet
        } else {
            ASREngine::Granite
        };
        let loading = Instant::now();
        let whisper = Arc::new(std::sync::Mutex::new(crate::whisper::WhisperManager::new()));
        let gguf = (engine != ASREngine::Whisper).then(|| {
            let mut manager = match engine {
                ASREngine::Qwen3 => crate::gguf_asr::GgufAsrManager::qwen3(),
                ASREngine::Parakeet => crate::gguf_asr::GgufAsrManager::parakeet(),
                _ => crate::gguf_asr::GgufAsrManager::granite(),
            };
            manager.initialize(Some(model), false).unwrap();
            Arc::new(std::sync::Mutex::new(manager))
        });
        if engine == ASREngine::Whisper {
            whisper
                .lock_or_recover()
                .initialize(model.strip_prefix("whisper:"), false)
                .unwrap();
        }
        println!("LATENCY model={model} load_ms={}", loading.elapsed().as_millis());
        let epoch_ms = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        };
        for gap in &gaps {
            let gap_start = epoch_ms();
            match keep_warm.filter(|_| *gap > 0) {
                Some(every) => {
                    // The app's keep-ready pacing, with this interval and run target.
                    let mut keep = crate::gpu_ready::KeepReady::tuned(
                        Duration::from_millis(every),
                        Duration::from_millis(keep_target_ms),
                    );
                    let runs = keep.hold(Duration::from_millis(*gap), |seconds| {
                        let started = Instant::now();
                        let never = Arc::new(std::sync::atomic::AtomicBool::new(false));
                        let result = match &gguf {
                            Some(g) => g.lock_or_recover().keep_ready(seconds, &never),
                            None => whisper.lock_or_recover().keep_ready(seconds, &never),
                        };
                        println!(
                            "KEEPRUN seconds={seconds:.1} ms={} result={result:?}",
                            started.elapsed().as_millis()
                        );
                        result
                    });
                    println!("KEEPWARM model={model} every_ms={every} target_ms={keep_target_ms} runs={runs} from={gap_start} to={}", epoch_ms());
                }
                None => {
                    std::thread::sleep(Duration::from_millis(*gap));
                    println!("IDLE model={model} from={gap_start} to={}", epoch_ms());
                }
            }
            let stop = Instant::now();
            let warming = warmup.then(|| {
                let (whisper, gguf) = (whisper.clone(), gguf.clone());
                std::thread::spawn(move || {
                    let silence = vec![0.0_f32; 16_000];
                    match gguf {
                        Some(g) => {
                            let _ = g.lock_or_recover().transcribe_chunk(&silence, 16_000, None);
                        }
                        None => {
                            let _ = whisper.lock_or_recover().transcribe_chunk(&silence, 16_000);
                        }
                    }
                })
            });
            if warmup {
                std::thread::sleep(Duration::from_millis(90));
            }
            let finishing = Instant::now();
            assert!(dictation_recording_has_speech(&path).unwrap());
            let check_ms = finishing.elapsed().as_millis();
            let text = match &gguf {
                Some(g) => {
                    transcribe_final_pass(g, load_recording_for_final_pass(&path).unwrap(), engine, None).unwrap()
                }
                None => whisper_final_pass(&whisper, &vad, &path, None, None, whisper_decoding).unwrap(),
            };
            if let Some(w) = warming {
                w.join().unwrap();
            }
            println!(
                "LATENCY model={model} idle_ms={gap} keep_warm={keep_warm:?} warmup={warmup} whisper={whisper_decoding:?} stop_to_text_ms={} finish_ms={} check_ms={check_ms} words={} text={text:?}",
                stop.elapsed().as_millis(), finishing.elapsed().as_millis(), text.split_whitespace().count()
            );
        }
    }
}
