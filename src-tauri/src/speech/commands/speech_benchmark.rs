//! "Test the models on this computer" (setup and Settings › Models): load each
//! downloaded speech model in a child process, time a dictation and a minute of
//! audio, and report the numbers the frontend's recommendations use
//! (src/models/speechBenchmarkResults.ts). The app's own loaded model is left alone.

use crate::app::error::{AppError, AppResult};
use crate::app::lock::Recover as _;
use crate::app::state::AudioState;
use crate::app::types::{ASREngine, CommandResult};
use crate::meetings::commands::meeting_import::engine_for_model;
use crate::speech::gpu;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tauri::{Emitter, State};

/// What the JFK clip says (taurscribe-runtime/samples/jfk.wav).
const JFK_TRANSCRIPT: &str =
    "And so my fellow Americans, ask not what your country can do for you, ask what you can do for your country.";
const DICTATION_RUNS: usize = 3;
/// The meeting-speed sample: the clip repeated, with this much silence between, to about a minute.
const LONG_SECONDS: f32 = 60.0;
const GAP_SECONDS: f32 = 0.5;
/// A model that takes longer than this in the child is reported as failed.
const MODEL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

static RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SpeechBenchResult {
    pub model_id: String,
    pub engine: ASREngine,
    pub backend: String,
    pub load_ms: u64,
    /// Median of the timed runs on the 11 s clip, after one warm-up.
    pub dictation_ms: u64,
    /// Audio seconds per processing second on about a minute of speech.
    pub realtime_factor: f32,
    /// Word error rate of the 11 s result; a sanity check, not a quality score.
    pub wer: f32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SpeechJob {
    model_id: String,
    device: String,
    force_cpu: bool,
}

struct ClearRunning;
impl Drop for ClearRunning {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}

/// Lowercase words without punctuation; "don't" stays one word.
fn normalize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .chars()
        .filter(|c| *c != '\'' && *c != '’')
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

fn wer(reference: &str, hypothesis: &str) -> f32 {
    crate::speech::librispeech_wer::word_error_rate(&normalize(reference), &normalize(hypothesis)) as f32
}

/// The clip, then silence and the clip again, until about a minute.
fn long_audio(clip: &[f32]) -> Vec<f32> {
    let gap = vec![0.0; (GAP_SECONDS * 16_000.0) as usize];
    let mut audio = clip.to_vec();
    while (audio.len() as f32) < LONG_SECONDS * 16_000.0 - clip.len() as f32 / 2.0 {
        audio.extend_from_slice(&gap);
        audio.extend_from_slice(clip);
    }
    audio
}

fn failed(model_id: &str, error: impl Into<String>) -> SpeechBenchResult {
    SpeechBenchResult {
        model_id: model_id.to_string(),
        engine: engine_for_model(Some(model_id), ASREngine::Whisper),
        backend: String::new(),
        load_ms: 0,
        dictation_ms: 0,
        realtime_factor: 0.0,
        wer: 1.0,
        error: Some(error.into()),
    }
}

enum Loaded {
    Whisper(crate::speech::whisper::WhisperManager),
    Gguf(crate::speech::gguf_asr::GgufAsrManager),
}

impl Loaded {
    fn load(engine: ASREngine, model_id: &str, force_cpu: bool) -> AppResult<Self> {
        Ok(match engine {
            ASREngine::Whisper => {
                let mut whisper = crate::speech::whisper::WhisperManager::new();
                whisper.initialize(Some(model_id), force_cpu)?;
                Loaded::Whisper(whisper)
            }
            ASREngine::Granite | ASREngine::Cohere => {
                let mut gguf = if engine == ASREngine::Granite {
                    crate::speech::gguf_asr::GgufAsrManager::granite()
                } else {
                    crate::speech::gguf_asr::GgufAsrManager::cohere()
                };
                gguf.initialize(Some(model_id), force_cpu)?;
                Loaded::Gguf(gguf)
            }
        })
    }

    fn backend(&self) -> String {
        match self {
            Loaded::Whisper(w) => w.get_backend().to_string(),
            Loaded::Gguf(g) => g.get_status().backend,
        }
    }

    /// As dictation runs it: a fresh context, then the transcript clean-up.
    fn transcribe(&mut self, audio: &[f32]) -> AppResult<String> {
        let text = match self {
            Loaded::Whisper(w) => {
                w.clear_context();
                w.transcribe_chunk(audio, 16_000)?
            }
            Loaded::Gguf(g) => g.transcribe_audio_data(audio, None)?,
        };
        Ok(crate::app::utils::clean_transcript(&text))
    }
}

/// Loads `model_id` on the default device and times it. Runs in the child.
fn measure(model_id: &str, force_cpu: bool, stage: &mut dyn FnMut(&str)) -> SpeechBenchResult {
    let engine = engine_for_model(Some(model_id), ASREngine::Whisper);
    let mut run = || -> AppResult<SpeechBenchResult> {
        let clip = super::benchmark::test_clip()?;
        stage("loading");
        let started = Instant::now();
        let mut model = Loaded::load(engine, model_id, force_cpu)?;
        let load_ms = started.elapsed().as_millis() as u64;
        model.transcribe(&clip)?; // Warm-up.
        stage("dictation");
        let mut times = Vec::new();
        let mut text = String::new();
        for _ in 0..DICTATION_RUNS {
            let started = Instant::now();
            text = model.transcribe(&clip)?;
            times.push(started.elapsed().as_secs_f32() * 1000.0);
        }
        stage("long");
        let long = long_audio(&clip);
        let started = Instant::now();
        model.transcribe(&long)?;
        let seconds = started.elapsed().as_secs_f32().max(0.001);
        Ok(SpeechBenchResult {
            model_id: model_id.to_string(),
            engine,
            backend: model.backend(),
            load_ms,
            dictation_ms: super::benchmark::median(times.into_iter()).round() as u64,
            realtime_factor: long.len() as f32 / 16_000.0 / seconds,
            wer: wer(JFK_TRANSCRIPT, &text),
            error: None,
        })
    };
    run().unwrap_or_else(|e| failed(model_id, e))
}

/// Private child entry point (`--_speech-benchmark-worker`): one model per child,
/// so its memory is freed when it exits and a native crash fails only that model.
pub fn run_speech_benchmark_worker(args: &[String]) -> AppResult<()> {
    if args.len() != 3 {
        return Err("Invalid speech benchmark worker arguments".into());
    }
    let job: SpeechJob = serde_json::from_slice(&std::fs::read(&args[0])?)?;
    gpu::set_preferred_device(&job.device);
    let progress = std::path::PathBuf::from(&args[2]);
    let result = measure(&job.model_id, job.force_cpu, &mut |stage| {
        let _ = std::fs::write(&progress, stage);
    });
    std::fs::write(&args[1], serde_json::to_vec(&result)?).map_err(AppError::from)
}

/// The Settings › Models "GPU / CPU" choice, as the app loads models with it.
fn force_cpu_setting() -> bool {
    crate::app::settings_file::read_settings()
        .and_then(|v| v.get("asr_backend")?.as_str().map(|s| s == "cpu"))
        .unwrap_or(false)
}

fn emit(app: &tauri::AppHandle, model_id: &str, stage: &str, index: usize, total: usize, error: Option<&str>) {
    let _ = app.emit(
        crate::app::events::SPEECH_BENCHMARK_PROGRESS,
        serde_json::json!({"model_id": model_id, "stage": stage, "index": index, "total": total, "error": error}),
    );
}

/// Tests each model in turn, each in its own child process. A model that fails
/// gets an error and the rest still run.
#[tauri::command]
pub async fn benchmark_speech_models(
    state: State<'_, AudioState>,
    app: tauri::AppHandle,
    model_ids: Vec<String>,
) -> AppResult<CommandResult<Vec<SpeechBenchResult>>> {
    let mut ids: Vec<String> = Vec::new();
    for id in model_ids {
        if !id.trim().is_empty() && !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        return Ok(CommandResult::err("no_models", "Download a speech model first"));
    }
    if state.recording_handle.lock_or_recover().is_some() {
        return Ok(CommandResult::err("already_recording", "Stop recording first"));
    }
    if !crate::meetings::meeting_job::idle() {
        return Ok(CommandResult::err("busy", "Wait for the meeting to finish processing"));
    }
    if crate::files::commands::file_transcription::file_job_active() {
        return Ok(CommandResult::err("busy", "Wait for the file transcription to finish"));
    }
    if RUNNING.swap(true, Ordering::AcqRel) {
        return Ok(CommandResult::err("busy", "The model test is already running"));
    }
    let running = ClearRunning;
    let device = gpu::preferred_device();
    let force_cpu = force_cpu_setting();
    let results = tauri::async_runtime::spawn_blocking(move || -> AppResult<Vec<SpeechBenchResult>> {
        let _running = running;
        let exe = std::env::current_exe()?;
        let total = ids.len();
        let mut results = Vec::new();
        for (index, model_id) in ids.iter().enumerate() {
            let job = SpeechJob {
                model_id: model_id.clone(),
                device: device.clone(),
                force_cpu,
            };
            let result = super::benchmark::run_in_child::<_, SpeechBenchResult>(
                "--_speech-benchmark-worker",
                &job,
                &exe,
                MODEL_TIMEOUT,
                None,
                &mut |stage| emit(&app, model_id, stage, index, total, None),
            )
            .unwrap_or_else(|e| failed(model_id, e));
            match &result.error {
                None => emit(&app, model_id, "done", index, total, None),
                Some(error) => emit(&app, model_id, "failed", index, total, Some(error)),
            }
            results.push(result);
        }
        Ok(results)
    })
    .await??;
    Ok(CommandResult::ok(results))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wer_ignores_case_and_punctuation() {
        assert_eq!(
            normalize("Ask not what your country can do — for YOU!"),
            ["ask", "not", "what", "your", "country", "can", "do", "for", "you"]
        );
        assert_eq!(normalize("Don't stop, it’s fine."), ["dont", "stop", "its", "fine"]);
        assert_eq!(
            wer(
                JFK_TRANSCRIPT,
                "and so, my fellow Americans: ask not what your country can do for you; ask what you can do for your country"
            ),
            0.0
        );
        // 22 words; one wrong, one missing.
        let one_each =
            "And so my fellow Americans ask not what your country can do for me ask what you can do for country";
        assert!((wer(JFK_TRANSCRIPT, one_each) - 2.0 / 22.0).abs() < 1e-6);
        assert_eq!(wer(JFK_TRANSCRIPT, ""), 1.0);
    }

    #[test]
    fn long_sample_is_about_a_minute_of_repeated_speech() {
        let clip = super::super::benchmark::test_clip().unwrap();
        let long = long_audio(&clip);
        let seconds = long.len() as f32 / 16_000.0;
        assert!((54.0..=66.0).contains(&seconds), "{seconds}");
        assert_eq!(&long[..clip.len()], &clip[..]);
        let gap = (GAP_SECONDS * 16_000.0) as usize;
        assert!(long[clip.len()..clip.len() + gap].iter().all(|s| *s == 0.0));
    }

    #[test]
    fn a_failed_model_reports_its_engine_and_error() {
        let result = failed("granite-speech-5", "No room");
        assert_eq!(result.engine, ASREngine::Granite);
        assert_eq!(result.error.as_deref(), Some("No room"));
        assert_eq!(failed("cohere-transcribe-2.0-nano", "x").engine, ASREngine::Cohere);
        assert_eq!(failed("whisper-large-v3-turbo", "x").engine, ASREngine::Whisper);
    }

    #[cfg(unix)]
    #[test]
    fn a_crashed_child_is_an_error_not_a_crash() {
        let job = SpeechJob {
            model_id: "granite-speech-5".into(),
            device: "auto".into(),
            force_cpu: true,
        };
        let error = super::super::benchmark::run_in_child::<_, SpeechBenchResult>(
            "--_speech-benchmark-worker",
            &job,
            std::path::Path::new("/usr/bin/false"),
            MODEL_TIMEOUT,
            None,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(error.contains("app is still running"), "{error}");
        let log = std::path::PathBuf::from(error.split("Details: ").nth(1).unwrap());
        std::fs::remove_dir_all(log.parent().unwrap()).unwrap();
    }

    /// Times the real Nano model in this process (the child's own code path).
    #[cfg(unix)]
    #[test]
    #[ignore = "needs Cohere Transcribe 2 Nano on the external SSD"]
    fn nano_on_this_computer() {
        let source = std::path::Path::new("/Volumes/ExternalSSD/TaurscribeData/models/cohere-transcribe-2.0-nano");
        assert!(source.exists(), "{} is missing", source.display());
        // Unit tests use their own data folder: point its models at the SSD copy.
        let models = crate::app::utils::get_models_dir().unwrap();
        let link = models.join("cohere-transcribe-2.0-nano");
        if !link.exists() {
            std::os::unix::fs::symlink(source, &link).unwrap();
        }
        let mut stages = Vec::new();
        let result = measure("cohere-transcribe-2.0-nano", false, &mut |s| stages.push(s.to_string()));
        println!("SPEECH_BENCHMARK {result:?}");
        assert_eq!(result.error, None);
        assert_eq!(stages, ["loading", "dictation", "long"]);
        assert_eq!(result.engine, ASREngine::Cohere);
        assert!(!result.backend.is_empty());
        assert!(result.load_ms > 0 && result.load_ms < 120_000, "{}", result.load_ms);
        assert!(
            result.dictation_ms > 0 && result.dictation_ms < 11_000,
            "{}",
            result.dictation_ms
        );
        assert!(
            result.realtime_factor > 1.0 && result.realtime_factor < 2_000.0,
            "{}",
            result.realtime_factor
        );
        assert!(result.wer <= 0.25, "{}", result.wer);
    }

    /// Loads and times every Whisper size Settings offers, both builds of each,
    /// from the folder TAURSCRIBE_TEST_MODELS names. Skips the ones not there.
    #[cfg(unix)]
    #[test]
    #[ignore = "needs Whisper files in the folder TAURSCRIBE_TEST_MODELS names"]
    fn whisper_sizes_on_this_computer() {
        let source = std::path::PathBuf::from(std::env::var("TAURSCRIBE_TEST_MODELS").expect("TAURSCRIBE_TEST_MODELS"));
        let models = crate::app::utils::get_models_dir().unwrap();
        for entry in std::fs::read_dir(&source).unwrap().flatten() {
            let name = entry.file_name();
            let text = name.to_string_lossy();
            if text.starts_with("ggml-") && !text.ends_with(".zip") && !models.join(&name).exists() {
                std::os::unix::fs::symlink(entry.path(), models.join(&name)).unwrap();
            }
        }
        let mut ran = 0;
        let mut wrong = Vec::new();
        for size in ["base", "small", "large-v3-turbo", "large-v3"] {
            let light = if size.starts_with("large") { "q5_0" } else { "q5_1" };
            for list_id in [size.to_string(), format!("{size}-{light}")] {
                if !source.join(format!("ggml-{list_id}.bin")).exists() {
                    continue;
                }
                let result = measure(&format!("whisper-{list_id}"), false, &mut |_| {});
                println!("SPEECH_BENCHMARK {result:?}");
                if result.error.is_some() || result.engine != ASREngine::Whisper || result.wer > 0.25 {
                    wrong.push(list_id);
                }
                ran += 1;
            }
        }
        assert!(wrong.is_empty(), "wrong or failed: {wrong:?}");
        assert!(ran > 0, "no Whisper files in {}", source.display());
    }
}
