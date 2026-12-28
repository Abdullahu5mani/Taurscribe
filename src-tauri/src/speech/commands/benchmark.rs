//! Settings → Models speed test: compare a genuinely unloaded model with a
//! resident model on the same speech clip, optionally including FlowScribe.

use crate::app::error::{AppError, AppResult};
use crate::app::lock::Recover as _;
use crate::app::state::AudioState;
use crate::app::types::{ASREngine, CommandResult};
use crate::dictation::llm::{FlowRequest, LLMEngine};
use crate::speech::gpu;
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Instant;
use tauri::{Emitter, State};

const ROUNDS: usize = 3;
/// How long the GPU idles before an "after idle" run: longer than the ~2 s a
/// GPU takes to drop to power-saving clocks, as while someone dictates.
const IDLE_GAP: std::time::Duration = std::time::Duration::from_secs(4);
type Shared<T> = Arc<Mutex<T>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeedTrial {
    pub load_s: f32,
    pub transcribe_s: f32,
    pub flowscribe_load_s: f32,
    pub flowscribe_s: f32,
    pub total_s: f32,
    pub transcript: String,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeedPair {
    pub unloaded: SpeedTrial,
    pub loaded: SpeedTrial,
    /// Transcription after the GPU idled `IDLE_GAP` (0 on the CPU).
    #[serde(default)]
    pub after_idle_s: f32,
    /// Transcription after `IDLE_GAP` with "Keep GPU ready" running (0 on the CPU).
    #[serde(default)]
    pub kept_ready_s: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceSpeed {
    pub device_id: String,
    pub name: String,
    pub backend: String,
    pub load_s: f32,
    pub transcribe_s: f32,
    pub unloaded_total_s: f32,
    pub loaded_total_s: f32,
    pub flowscribe_load_s: f32,
    pub flowscribe_s: f32,
    pub flowscribe_device_id: Option<String>,
    pub realtime: f32,
    /// Average transcription after the GPU idled, as after someone talks (0: not measured).
    #[serde(default)]
    pub after_idle_s: f32,
    /// Average transcription with "Keep GPU ready" on (0: not measured).
    #[serde(default)]
    pub kept_ready_s: f32,
    pub trials: Vec<SpeedPair>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeedReport {
    pub engine: ASREngine,
    pub model: String,
    pub clip_seconds: f32,
    pub rounds: usize,
    pub include_flowscribe: bool,
    pub results: Vec<DeviceSpeed>,
    /// RAM a second model could use, with dictation's model loaded again.
    pub free_ram_mb: Option<u64>,
    pub restore_error: Option<String>,
}

/// A public-domain speech fixture, not a synthetic tone. Its actual transcript
/// also drives FlowScribe, so clean-up timing reflects the full speech pipeline.
pub(crate) fn test_clip() -> AppResult<Vec<f32>> {
    let wav = include_bytes!("../../../../taurscribe-runtime/samples/jfk.wav");
    let mut reader = hound::WavReader::new(std::io::Cursor::new(wav.as_slice()))?;
    let spec = reader.spec();
    if spec.sample_rate != 16_000 || spec.channels != 1 || spec.bits_per_sample != 16 {
        return Err("Speed test fixture must be 16 kHz mono PCM16".into());
    }
    let mut clip = reader
        .samples::<i16>()
        .map(|s| s.map(|n| n as f32 / 32768.0))
        .collect::<Result<Vec<_>, _>>()?;
    // The importer uses this same speech assembly/preprocessing chain.
    clip = crate::speech::vad::assemble_speech_audio(&clip, None)?;
    crate::audio::audio_preprocess::preprocess_assembled_speech_16k(&mut clip);
    Ok(clip)
}

struct RestoreDevice(String);
impl Drop for RestoreDevice {
    fn drop(&mut self) {
        gpu::set_preferred_device(&self.0);
    }
}
struct ClearLoading(Arc<AtomicBool>);
impl Drop for ClearLoading {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(crate) fn median(values: impl Iterator<Item = f32>) -> f32 {
    let mut values: Vec<_> = values.collect();
    values.sort_by(f32::total_cmp);
    if values.is_empty() {
        return 0.0;
    }
    let i = values.len() / 2;
    if values.len() % 2 == 1 {
        values[i]
    } else {
        (values[i - 1] + values[i]) / 2.0
    }
}

fn mean(values: impl Iterator<Item = f32>) -> f32 {
    let values: Vec<_> = values.collect();
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f32>() / values.len() as f32
    }
}

fn keep_ready(
    engine: ASREngine,
    whisper: &Shared<crate::speech::whisper::WhisperManager>,
    gguf: Option<&Shared<crate::speech::gguf_asr::GgufAsrManager>>,
    seconds: f32,
) -> AppResult<()> {
    let never = Arc::new(AtomicBool::new(false));
    match engine {
        ASREngine::Whisper => Ok(whisper.lock()?.keep_ready(seconds, &never)?),
        _ => Ok(gguf.ok_or("No such engine")?.lock()?.keep_ready(seconds, &never)?),
    }
}

/// Times the clip after the GPU idled, then after the same wait with the GPU
/// kept ready, as a dictation's final pass would run with the setting off and on.
fn time_idle_and_ready(
    engine: ASREngine,
    whisper: &Shared<crate::speech::whisper::WhisperManager>,
    gguf: Option<&Shared<crate::speech::gguf_asr::GgufAsrManager>>,
    clip: &[f32],
) -> AppResult<(f32, f32)> {
    std::thread::sleep(IDLE_GAP);
    let started = Instant::now();
    transcribe(engine, whisper, gguf, clip)?;
    let after_idle = started.elapsed().as_secs_f32();
    crate::speech::gpu_ready::KeepReady::default().hold(IDLE_GAP, |seconds| {
        keep_ready(engine, whisper, gguf, seconds).map_err(String::from)
    });
    let started = Instant::now();
    transcribe(engine, whisper, gguf, clip)?;
    Ok((after_idle, started.elapsed().as_secs_f32()))
}

fn load_asr(
    engine: ASREngine,
    whisper: &Shared<crate::speech::whisper::WhisperManager>,
    gguf: Option<&Shared<crate::speech::gguf_asr::GgufAsrManager>>,
    model: &str,
    device: &str,
) -> AppResult<()> {
    gpu::set_preferred_device(device);
    match engine {
        ASREngine::Whisper => {
            whisper.lock()?.initialize(Some(model), device == gpu::CPU_DEVICE)?;
        }
        _ => {
            let mut gguf = gguf.ok_or("No such engine")?.lock()?;
            gguf.initialize(Some(model), device == gpu::CPU_DEVICE)?;
            // The processor's speed must not be shown as the card's.
            if gguf.gpu_refused() {
                gguf.unload();
                return Err("The graphics card refused the model".into());
            }
        }
    }
    Ok(())
}

fn unload_asr(
    whisper: &Shared<crate::speech::whisper::WhisperManager>,
    gguf: Option<&Shared<crate::speech::gguf_asr::GgufAsrManager>>,
) -> AppResult<()> {
    whisper.lock()?.unload();
    if let Some(gguf) = gguf {
        gguf.lock()?.unload();
    }
    crate::app::memory::trim_process_memory();
    Ok(())
}

fn transcribe(
    engine: ASREngine,
    whisper: &Shared<crate::speech::whisper::WhisperManager>,
    gguf: Option<&Shared<crate::speech::gguf_asr::GgufAsrManager>>,
    clip: &[f32],
) -> AppResult<String> {
    let text = match engine {
        ASREngine::Whisper => {
            let mut w = whisper.lock()?;
            w.clear_context();
            w.transcribe_chunk(clip, 16_000)?
        }
        _ => gguf
            .ok_or("No such engine")?
            .lock()?
            .transcribe_audio_data(clip, None)?,
    };
    let text = crate::app::utils::clean_transcript(&text);
    if text.trim().is_empty() {
        return Err("The speech model returned no text for the test clip".into());
    }
    Ok(text)
}

fn time_speech(
    engine: ASREngine,
    whisper: &Shared<crate::speech::whisper::WhisperManager>,
    gguf: Option<&Shared<crate::speech::gguf_asr::GgufAsrManager>>,
    clip: &[f32],
    flow: &mut Option<LLMEngine>,
    request: &FlowRequest,
) -> AppResult<SpeedTrial> {
    let total = Instant::now();
    let started = Instant::now();
    let text = transcribe(engine, whisper, gguf, clip)?;
    let transcribe_s = started.elapsed().as_secs_f32();
    let started = Instant::now();
    let output = if let Some(flow) = flow {
        flow.clean_transcript(&text, request)?
    } else {
        text.clone()
    };
    let flowscribe_s = if flow.is_some() {
        started.elapsed().as_secs_f32()
    } else {
        0.0
    };
    Ok(SpeedTrial {
        load_s: 0.0,
        transcribe_s,
        flowscribe_load_s: 0.0,
        flowscribe_s,
        total_s: total.elapsed().as_secs_f32(),
        transcript: text,
        output,
    })
}

/// Every cold trial drops both test models, then loads and transcribes. Its
/// partner immediately transcribes again with both models resident. OS disk
/// caches are left alone. Restore the user's model/device even on test errors.
#[tauri::command]
pub async fn benchmark_compute_devices(
    state: State<'_, AudioState>,
    app: tauri::AppHandle,
    include_flowscribe: Option<bool>,
    flowscribe_device_id: Option<String>,
    flowscribe_use_gpu: Option<bool>,
    style: Option<String>,
    device_ids: Option<Vec<String>>,
) -> AppResult<CommandResult<SpeedReport>> {
    let include_flow = include_flowscribe.unwrap_or(false);
    if include_flow && crate::dictation::llm::installed_model().is_none() {
        return Ok(CommandResult::err(
            "model_missing",
            "Download FlowScribe from Models before including it in the speed test",
        ));
    }
    let available = gpu::compute_devices();
    if let Some(ids) = &device_ids {
        if ids.is_empty()
            || ids
                .iter()
                .any(|id| !available.iter().any(|device| device.usable && &device.id == id))
        {
            return Ok(CommandResult::err(
                "invalid_device",
                "Choose at least one available compute device",
            ));
        }
    }
    let devices: Vec<_> = available
        .into_iter()
        .filter(|device| device.usable && device_ids.as_ref().is_none_or(|ids| ids.contains(&device.id)))
        .collect();
    let worker_app = app.clone();
    let vocab = crate::dictation::context::load_custom_vocabulary_from_settings().0;
    let ran = while_models_are_free(&state, &app, move |engine, model| {
        let clip_seconds = 11.0; // Original WAV duration; VAD removes silence.
        let request = FlowRequest {
            engine: engine.flowscribe_tag().into(),
            level: crate::dictation::llm::level_for_style(style.as_deref()).into(),
            app: "generic".into(),
            vocab,
            prev: None,
        };
        let mut results = Vec::new();
        for (i, d) in devices.iter().enumerate() {
            let job = BenchmarkJob {
                engine,
                model: model.clone(),
                id: d.id.clone(),
                name: d.name.clone(),
                backend: d.backend.clone(),
                include_flow,
                flowscribe_device_id: flowscribe_device_id.clone(),
                flowscribe_use_gpu,
                request: request.clone(),
            };
            let measured = isolated_trial(&job, |round| {
                let _ = worker_app.emit(
                    crate::app::events::COMPUTE_BENCHMARK_PROGRESS,
                    serde_json::json!({"index":i,"total":devices.len(),"device":d.name,"round":round,"rounds":ROUNDS}),
                );
            });
            results.push(measured.unwrap_or_else(|error| failed_device(&job, error)));
        }
        Ok(SpeedReport {
            engine,
            model,
            clip_seconds,
            rounds: ROUNDS,
            include_flowscribe: include_flow,
            results,
            free_ram_mb: None,
            restore_error: None,
        })
    })
    .await?;
    Ok(match (ran.data, ran.error) {
        (Some((mut report, restore_error)), _) => {
            report.free_ram_mb = crate::app::low_memory::free_for_models_mb();
            report.restore_error = restore_error;
            CommandResult::ok(report)
        }
        (None, Some(error)) => CommandResult::err(&error.code, &error.message),
        (None, None) => CommandResult::err("failed", "The speed test failed"),
    })
}

/// Runs `test` with the app's own models unloaded, so it has the memory to
/// itself, then loads them again on their devices, even when the test fails.
/// Gives `test` the engine and model in use; returns what couldn't be restored too.
pub(crate) async fn while_models_are_free<T: Serialize + Send + 'static>(
    state: &AudioState,
    app: &tauri::AppHandle,
    test: impl FnOnce(ASREngine, String) -> AppResult<T> + Send + 'static,
) -> AppResult<CommandResult<(T, Option<String>)>> {
    if state.recording_handle.lock_or_recover().is_some() {
        return Ok(CommandResult::err("already_recording", "Stop recording first"));
    }
    if crate::files::commands::file_transcription::file_job_active() {
        return Ok(CommandResult::err("busy", "Wait for the file transcription to finish"));
    }
    let operation = state.begin_exclusive_model_operation()?;
    if state
        .engine_loading
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Ok(CommandResult::err(
            "engine_loading",
            "A model is already loading — please wait",
        ));
    }
    let loading = ClearLoading(state.engine_loading.clone());
    let engine = *state.active_engine.lock_or_recover();
    let model = match engine {
        ASREngine::Whisper => state.whisper_snapshot().model,
        other => state.gguf_snapshot(other).filter(|s| s.loaded).and_then(|s| s.model_id),
    };
    let Some(model) = model else {
        return Ok(CommandResult::err("model_missing", "Load a speech model first"));
    };
    let state = state.clone();
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || -> AppResult<_> {
        // Cancellation of the IPC caller must not release model exclusivity
        // while this native worker is still unloading/loading/inferencing.
        let _operation = operation;
        let _loading = loading;
        let _restore = RestoreDevice(gpu::preferred_device());
        let whisper = &state.whisper;
        let gguf = state.gguf_manager(engine);
        let loaded_on = match &gguf {
            None => whisper.lock()?.device_key().to_string(),
            Some(g) => g.lock()?.device_key().to_string(),
        };
        crate::speech::lanes::unload_idle(std::time::Duration::ZERO);
        unload_asr(whisper, gguf.as_ref())?;
        let original_flow = state.llm.lock()?.take();
        let flow_loaded_on = original_flow.as_ref().map(|f| f.device_key().to_string());
        drop(original_flow); // Do not keep an extra GPU copy during measurements.
        let result = test(engine, model.clone());
        let mut restore_errors = Vec::new();
        if let Err(e) = load_asr(engine, whisper, gguf.as_ref(), &model, &loaded_on) {
            restore_errors.push(format!("Speech model: {e}"));
        }
        if let Some(device) = flow_loaded_on {
            match LLMEngine::new_on(device != gpu::CPU_DEVICE, Some(&device)) {
                Ok(flow) => *state.llm.lock()? = Some(flow),
                Err(e) => restore_errors.push(format!("FlowScribe: {e}")),
            }
        }
        crate::app::tray::reconcile_model_loaded_tray(&app, &state);
        let restore_error = (!restore_errors.is_empty()).then(|| restore_errors.join("; "));
        Ok(CommandResult::ok((result?, restore_error)))
    })
    .await?
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BenchmarkJob {
    engine: ASREngine,
    model: String,
    id: String,
    name: String,
    backend: String,
    include_flow: bool,
    flowscribe_device_id: Option<String>,
    flowscribe_use_gpu: Option<bool>,
    request: FlowRequest,
}

fn worker_trials(d: &BenchmarkJob, progress_path: &std::path::Path) -> DeviceSpeed {
    let engine = d.engine;
    let model = &d.model;
    let include_flow = d.include_flow;
    let flowscribe_device_id = &d.flowscribe_device_id;
    let flowscribe_use_gpu = d.flowscribe_use_gpu;
    let request = &d.request;
    let whisper = Arc::new(Mutex::new(crate::speech::whisper::WhisperManager::new()));
    let gguf = match engine {
        ASREngine::Granite => Some(Arc::new(Mutex::new(crate::speech::gguf_asr::GgufAsrManager::granite()))),
        ASREngine::Cohere => Some(Arc::new(Mutex::new(crate::speech::gguf_asr::GgufAsrManager::cohere()))),
        _ => None,
    };
    let whisper = &whisper;
    let clip = match test_clip() {
        Ok(clip) => clip,
        Err(error) => return failed_device(d, error),
    };
    let clip_seconds = 11.0;
    let mut pairs = Vec::new();
    let mut actual_flow_device = None;
    let mut error = None;
    for round in 0..ROUNDS {
        let _ = std::fs::write(progress_path, (round + 1).to_string());
        let pair = (|| -> AppResult<SpeedPair> {
            unload_asr(whisper, gguf.as_ref())?;
            let total = Instant::now();
            let started = Instant::now();
            load_asr(engine, whisper, gguf.as_ref(), model, &d.id)?;
            let load_s = started.elapsed().as_secs_f32();
            let started = Instant::now();
            let flow_device = flowscribe_device_id
                .as_deref()
                .filter(|id| *id != "same")
                .unwrap_or(&d.id);
            let mut flow = if include_flow {
                Some(LLMEngine::new_on(
                    flowscribe_use_gpu.unwrap_or(true) && flow_device != gpu::CPU_DEVICE,
                    Some(flow_device),
                )?)
            } else {
                None
            };
            let flow_load_s = if include_flow {
                started.elapsed().as_secs_f32()
            } else {
                0.0
            };
            actual_flow_device = flow.as_ref().map(|f| f.device_key().to_string());
            let mut cold = time_speech(engine, whisper, gguf.as_ref(), &clip, &mut flow, request)?;
            cold.load_s = load_s;
            cold.flowscribe_load_s = flow_load_s;
            cold.total_s = total.elapsed().as_secs_f32();
            let warm = time_speech(engine, whisper, gguf.as_ref(), &clip, &mut flow, request)?;
            // The setting only applies to GPUs.
            let (after_idle_s, kept_ready_s) = if d.id == gpu::CPU_DEVICE {
                (0.0, 0.0)
            } else {
                time_idle_and_ready(engine, whisper, gguf.as_ref(), &clip)?
            };
            // The local FlowScribe engine is dropped before the next round.
            Ok(SpeedPair {
                unloaded: cold,
                loaded: warm,
                after_idle_s,
                kept_ready_s,
            })
        })();
        match pair {
            Ok(pair) => pairs.push(pair),
            Err(e) => {
                error = Some(String::from(e));
                break;
            }
        }
    }
    let loaded_total_s = median(pairs.iter().map(|p| p.loaded.total_s));
    DeviceSpeed {
        device_id: d.id.clone(),
        name: d.name.clone(),
        backend: d.backend.clone(),
        load_s: median(pairs.iter().map(|p| p.unloaded.load_s)),
        transcribe_s: median(pairs.iter().map(|p| p.loaded.transcribe_s)),
        unloaded_total_s: median(pairs.iter().map(|p| p.unloaded.total_s)),
        loaded_total_s,
        flowscribe_load_s: median(pairs.iter().map(|p| p.unloaded.flowscribe_load_s)),
        flowscribe_s: median(pairs.iter().map(|p| p.loaded.flowscribe_s)),
        flowscribe_device_id: actual_flow_device,
        realtime: if loaded_total_s > 0.0 {
            clip_seconds / loaded_total_s
        } else {
            0.0
        },
        after_idle_s: mean(pairs.iter().map(|p| p.after_idle_s)),
        kept_ready_s: mean(pairs.iter().map(|p| p.kept_ready_s)),
        trials: pairs,
        error,
    }
}

fn failed_device(d: &BenchmarkJob, error: impl Into<String>) -> DeviceSpeed {
    let error: String = error.into();
    DeviceSpeed {
        device_id: d.id.clone(),
        name: d.name.clone(),
        backend: d.backend.clone(),
        load_s: 0.0,
        transcribe_s: 0.0,
        unloaded_total_s: 0.0,
        loaded_total_s: 0.0,
        flowscribe_load_s: 0.0,
        flowscribe_s: 0.0,
        flowscribe_device_id: None,
        realtime: 0.0,
        after_idle_s: 0.0,
        kept_ready_s: 0.0,
        trials: vec![],
        error: Some(error),
    }
}

/// Private child entry point. No GUI, single-instance lock, or shared parent model state.
pub fn run_benchmark_worker(args: &[String]) -> AppResult<()> {
    if args.len() != 3 {
        return Err("Invalid benchmark worker arguments".into());
    }
    let job: BenchmarkJob = serde_json::from_slice(&std::fs::read(&args[0])?)?;
    let result = worker_trials(&job, std::path::Path::new(&args[2]));
    std::fs::write(&args[1], serde_json::to_vec(&result)?).map_err(AppError::from)
}

fn isolated_trial(job: &BenchmarkJob, mut progress: impl FnMut(usize)) -> AppResult<DeviceSpeed> {
    isolated_trial_with(job, &std::env::current_exe()?, &mut progress)
}

fn isolated_trial_with(
    job: &BenchmarkJob,
    executable: &std::path::Path,
    progress: &mut impl FnMut(usize),
) -> AppResult<DeviceSpeed> {
    run_in_child(
        "--_benchmark-worker",
        job,
        executable,
        std::time::Duration::from_secs(20 * 60),
        None,
        &mut |text| {
            if let Ok(round) = text.parse::<usize>() {
                progress(round);
            }
        },
    )
}

/// Runs `job` in a child copy of the app, started with `flag` (see main.rs), and
/// reads back its result. A native crash or a stuck model ends only the child.
/// The child writes its progress as text to a file; `progress` hears each change.
/// Setting `stop` ends it early with a "cancelled" error.
pub(crate) fn run_in_child<J: Serialize, R: serde::de::DeserializeOwned>(
    flag: &str,
    job: &J,
    executable: &std::path::Path,
    timeout: std::time::Duration,
    stop: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&str),
) -> AppResult<R> {
    use std::process::{Command, Stdio};
    let root = crate::library::storage::app_data_root()?.join("benchmark-runs");
    std::fs::create_dir_all(&root)?;
    let key = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    );
    let dir = root.join(key);
    std::fs::create_dir(&dir)?;
    let request = dir.join("request.json");
    let result = dir.join("result.json");
    let progress_file = dir.join("progress.txt");
    let log = dir.join("native.log");
    std::fs::write(&request, serde_json::to_vec(job)?)?;
    let mut command = Command::new(executable);
    command
        .arg(flag)
        .arg(&request)
        .arg(&result)
        .arg(&progress_file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log)?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("Could not start benchmark worker: {e}"))?;
    let started = Instant::now();
    let mut last = String::new();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
        }
        if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&dir);
            return Err("cancelled".into());
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&request);
            return Err(format!(
                "Speed test timed out; the app is still running. Details: {}",
                log.display()
            )
            .into());
        }
        if let Ok(text) = std::fs::read_to_string(&progress_file) {
            let text = text.trim();
            if !text.is_empty() && text != last {
                last = text.to_string();
                progress(text);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    let _ = std::fs::remove_file(&request); // Do not retain custom vocabulary in crash diagnostics.
    if !status.success() {
        return Err(format!(
            "The native speed-test worker stopped ({status}); the app is still running. Details: {}",
            log.display()
        )
        .into());
    }
    let report = serde_json::from_slice(&std::fs::read(&result).map_err(|e| format!("No benchmark result: {e}"))?)?;
    let _ = std::fs::remove_dir_all(dir);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn child_native_failure_returns_error_without_terminating_parent() {
        let job = BenchmarkJob {
            engine: ASREngine::Granite,
            model: "granite-speech-5-nc".into(),
            id: "cpu".into(),
            name: "CPU".into(),
            backend: "CPU".into(),
            include_flow: true,
            flowscribe_device_id: None,
            flowscribe_use_gpu: Some(false),
            request: FlowRequest {
                engine: "granite".into(),
                level: "clean".into(),
                app: "general".into(),
                vocab: vec!["private-test-token".into()],
                prev: None,
            },
        };
        let error = isolated_trial_with(&job, std::path::Path::new("/usr/bin/false"), &mut |_| {}).unwrap_err();
        assert!(error.contains("app is still running"));
        let log = std::path::PathBuf::from(error.split("Details: ").nth(1).unwrap());
        let dir = log.parent().unwrap();
        assert!(
            !dir.join("request.json").exists(),
            "failed workers must not retain vocabulary"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn benchmark_uses_real_nonempty_bounded_speech() {
        let clip = test_clip().unwrap();
        assert!(!clip.is_empty() && clip.len() <= 11 * 16_000);
        assert_eq!(clip, test_clip().unwrap());
        assert!(clip.iter().any(|s| s.abs() > 0.1));
    }
    #[cfg(unix)]
    #[test]
    fn stopping_a_test_ends_its_worker_at_once() {
        use std::os::unix::fs::PermissionsExt;
        let worker = std::env::temp_dir().join(format!("taurscribe-worker-{}.sh", std::process::id()));
        // Writes its own pid as the progress, then works "forever".
        std::fs::write(&worker, "#!/bin/sh\necho $$ > \"$4\"\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (stop, mut pid) = (AtomicBool::new(false), String::new());
        let began = Instant::now();
        let error = run_in_child::<_, ()>(
            "--_test",
            &(),
            &worker,
            std::time::Duration::from_secs(30),
            Some(&stop),
            &mut |text| {
                pid = text.to_string();
                stop.store(true, Ordering::Release);
            },
        )
        .unwrap_err();
        let _ = std::fs::remove_file(&worker);
        assert_eq!(error.to_string(), "cancelled");
        assert!(began.elapsed().as_secs() < 20);
        let alive = std::process::Command::new("kill").args(["-0", &pid]).status().unwrap();
        assert!(!alive.success(), "worker {pid} is still running");
    }
    #[test]
    fn typical_time_uses_all_runs_instead_of_the_fastest_outlier() {
        assert_eq!(median([0.5, 9.0, 0.7].into_iter()), 0.7);
        assert_eq!(median([0.5, 0.7].into_iter()), 0.6);
    }
    #[test]
    fn cancelled_worker_clears_loading_only_when_its_guard_is_dropped() {
        let flag = Arc::new(AtomicBool::new(true));
        let guard = ClearLoading(flag.clone());
        assert!(flag.load(Ordering::Acquire));
        drop(guard);
        assert!(!flag.load(Ordering::Acquire));
    }
}
