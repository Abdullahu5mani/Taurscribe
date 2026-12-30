use crate::app::utils::strip_whitelisted_sound_captions;

pub(crate) mod speech_engine;

mod models;

use models::{decode_language, retain_prompt_tail};
#[cfg(test)]
use models::{decode_language_with, system_language, whisper_language_of_locale};
use rubato::{Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction}; // Import tools for resampling audio (changing sample rate)
use speech_engine::SpeechEngine;
use std::borrow::Cow;
use std::ffi::c_void; // Import raw pointer types for interacting with C code
use std::os::raw::c_char; // Import C-style character types
use whisper_rs::{
    print_system_info, set_log_callback, FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters,
}; // Import the Whisper AI library functions

/// whisper-rs's pinned safe wrapper casts a boxed trait object to the closure
/// type. Pass a stable AtomicBool directly instead. The caller's Arc outlives
/// the synchronous `full()` call.
unsafe extern "C" fn aborted(user_data: *mut std::ffi::c_void) -> bool {
    unsafe { &*(user_data as *const std::sync::atomic::AtomicBool) }.load(std::sync::atomic::Ordering::Relaxed)
}

/// whisper.cpp exposes GGML capability flags. Older builds used `CUDA = 1`; newer builds
/// often use `CUDA : ARCHS = …` when the CUDA backend is compiled in and active.
fn infer_whisper_backend_from_system_info(info: &str) -> Option<GpuBackend> {
    if info.contains("CUDA = 1") || info.contains("CUDA=1") {
        return Some(GpuBackend::Cuda);
    }
    if info.contains("CUDA : ARCHS") || info.contains("CUDA: ARCHS") {
        return Some(GpuBackend::Cuda);
    }
    // HIP builds reuse ggml's CUDA backend under the name "ROCm".
    if info.contains("ROCm :") || info.contains("ROCM = 1") || info.contains("HIP = 1") {
        return Some(GpuBackend::Rocm);
    }
    if info.contains("COREML = 1") {
        return Some(GpuBackend::CoreML);
    }
    if info.contains("METAL = 1") || info.contains("MTL :") {
        return Some(GpuBackend::Metal);
    }
    if info.contains("VULKAN = 1") || info.contains("Vulkan :") {
        return Some(GpuBackend::Vulkan);
    }
    None
}

fn log_whisper_system_report(context: &str, info: &str) {
    log::info!(
        "[WHISPER] GGML / whisper.cpp system info — {} (verify GPU flags below)",
        context
    );
    for line in info.lines() {
        let t = line.trim();
        if !t.is_empty() {
            log::info!("[WHISPER]   {}", t);
        }
    }
}

fn system_info_has_gpu_backend(info: &str) -> bool {
    infer_whisper_backend_from_system_info(info).is_some_and(|b| b != GpuBackend::Cpu)
}

fn warn_whisper_backend_mismatch(info: &str, backend: &GpuBackend) -> bool {
    if matches!(backend, GpuBackend::Cpu) || system_info_has_gpu_backend(info) {
        return false;
    }
    log::info!(
        "[WHISPER] ⚠ Declared backend is {} but system info shows no compiled GPU backend flag — confirm GPU use with nvidia-smi / Task Manager during transcription.",
        backend
    );
    true
}

// Note: We don't embed the model in the binary because it's too big (hundreds of MBs)
// const MODEL_BYTES: &[u8] = ...;

/// GPU Backend type
/// Determines which hardware is powering the AI
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuBackend {
    Cuda,   // NVIDIA GPUs (Very Fast)
    Rocm,   // AMD GPUs via HIP (gpu-amd builds)
    CoreML, // macOS Apple Silicon / Neural Engine
    Metal,  // macOS Apple Silicon / Metal GPU
    Vulkan, // AMD/Intel/Other GPUs (Fast)
    Cpu,    // Processor (Slow fallback)
}

// Allow printing the backend name nicely (e.g. "CUDA" instead of "Cuda")
impl std::fmt::Display for GpuBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GpuBackend::Cuda => write!(f, "CUDA"),
            GpuBackend::Rocm => write!(f, "ROCm"),
            GpuBackend::CoreML => write!(f, "CoreML"),
            GpuBackend::Metal => write!(f, "Metal"),
            GpuBackend::Vulkan => write!(f, "Vulkan"),
            GpuBackend::Cpu => write!(f, "CPU"),
        }
    }
}

/// Information about a Whisper Model
/// Used to display options in the UI
#[derive(Debug, Clone, serde::Serialize)] // Serialize lets us send this to JavaScript
pub struct ModelInfo {
    pub id: String,           // Unique ID, e.g., "tiny.en-q5_1"
    pub display_name: String, // Pretty name, e.g., "Tiny English (Q5_1)"
    pub file_name: String,    // Proper filename, e.g., "ggml-tiny.en-q5_1.bin"
    pub size_mb: f32,         // How big it is in Megabytes
    pub has_coreml: bool,     // Whether a matching CoreML encoder (.mlmodelc) is present
}

/// The Manager that controls the Whisper AI
/// How a full transcription decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decoding {
    /// Beam search (greedy on macOS, where Core ML can hang in beam search).
    Accurate,
    /// One greedy path, as the live preview decodes.
    Fast,
}

pub struct WhisperManager {
    context: Option<WhisperContext>, // The loaded AI brain (can be None if not loaded yet)
    /// Decoder state reused by `keep_ready` while a recording lasts, so each
    /// run doesn't allocate (and free) the model's caches again.
    ready_state: Option<whisper_rs::WhisperState>,
    last_transcript: String,       // Memorizes what was said previously (context)
    backend: GpuBackend,           // Current hardware being used (CPU/GPU)
    current_model: Option<String>, // Name of the currently loaded model
    device_key: String,            // gpu::Target key the model was loaded for
    pinned: Option<String>,        // the one device to load on; None follows the setting
    resampler: Option<(u32, usize, Box<SincFixedIn<f32>>)>, // (Sample Rate, Chunk Size, Resampler)
    /// Copy of (model, backend) kept up to date by `initialize` / `unload`, so the
    /// UI can read it without waiting on this manager's lock.
    snapshot: std::sync::Arc<std::sync::Mutex<WhisperStatus>>,
}

/// What is loaded, readable while a transcription holds the manager's lock.
#[derive(Debug, Clone, PartialEq)]
pub struct WhisperStatus {
    pub model: Option<String>,
    pub backend: String,
}

// Suppress noisy C++ logs from whisper.cpp.
//
// The log-level integer type varies by platform because whisper.cpp's
// ggml_log_callback is defined against different system headers:
//
//   macOS   → u32  (Apple SDK / Objective-C headers use `unsigned int`)
//   Windows → i32  (MSVC / MinGW headers use `int`)
//   Linux   → i32  (glibc headers use `int`)
//
// Each branch compiles only on its target OS, giving the linker an exact
// type match for the fn-pointer passed to set_log_callback().

#[cfg(target_os = "macos")]
unsafe extern "C" fn null_log_callback(_level: u32, _text: *const c_char, _user_data: *mut c_void) {
    // Do nothing — suppress all whisper.cpp / ggml log output.
}

#[cfg(target_os = "windows")]
unsafe extern "C" fn null_log_callback(_level: i32, _text: *const c_char, _user_data: *mut c_void) {
    // Do nothing — suppress all whisper.cpp / ggml log output.
}

#[cfg(target_os = "linux")]
unsafe extern "C" fn null_log_callback(_level: u32, _text: *const c_char, _user_data: *mut c_void) {
    // Do nothing — suppress all whisper.cpp / ggml log output.
}

impl Default for WhisperManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a model's Neural Engine encoder writes nonsense. Large V3's does:
/// only commas, for the full and the 5-bit weights, where Metal gets the same
/// clip right. `base_id` is the list id without its "-q5_0".
fn encoder_is_broken(base_id: &str) -> bool {
    base_id == "large-v3"
}

/// The path whisper.cpp opens a model by. It looks for the encoder beside that
/// path whenever it makes a state, so a model whose encoder is broken is opened
/// through a link in a folder without one.
struct OpenPath {
    path: std::path::PathBuf,
    link_dir: Option<std::path::PathBuf>,
}

impl OpenPath {
    fn new(model_path: &std::path::Path) -> Result<Self, String> {
        let plain = Self {
            path: model_path.to_path_buf(),
            link_dir: None,
        };
        #[cfg(target_os = "macos")]
        {
            let stem = model_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let id = stem.trim_start_matches("ggml-");
            let base_id = id.split("-q").next().unwrap_or(id);
            let encoder = model_path.with_file_name(format!("ggml-{base_id}-encoder.mlmodelc"));
            if encoder_is_broken(base_id) && encoder.is_dir() {
                static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let dir = std::env::temp_dir().join(format!(
                    "taurscribe-whisper-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ));
                let link = dir.join(model_path.file_name().unwrap_or_default());
                std::fs::create_dir_all(&dir)
                    .and_then(|()| std::os::unix::fs::symlink(model_path, &link))
                    .map_err(|e| format!("Could not open {} without its encoder: {e}", model_path.display()))?;
                log::info!("[INFO] Skipping {}: it does not work", encoder.display());
                return Ok(Self {
                    path: link,
                    link_dir: Some(dir),
                });
            }
        }
        Ok(plain)
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for OpenPath {
    // The weights are read by the time the context exists; only the name is kept.
    fn drop(&mut self) {
        if let Some(dir) = &self.link_dir {
            let _ = std::fs::remove_file(&self.path);
            let _ = std::fs::remove_dir(dir);
        }
    }
}

impl WhisperManager {
    /// Create a new Whisper Manager (Constructor)
    pub fn new() -> Self {
        Self {
            context: None, // Start with no model loaded
            ready_state: None,
            last_transcript: String::new(), // Start with empty memory
            backend: GpuBackend::Cpu,       // Assume CPU until we prove otherwise
            current_model: None,            // No model selected yet
            device_key: String::new(),
            pinned: None,
            resampler: None,
            snapshot: std::sync::Arc::new(std::sync::Mutex::new(WhisperStatus {
                model: None,
                backend: GpuBackend::Cpu.to_string(),
            })),
        }
    }

    /// Always load on `device`, whatever dictation's device is (lanes.rs).
    pub(crate) fn pin_to(&mut self, device: &str) {
        self.pinned = Some(device.to_string());
    }

    /// Where the next load goes.
    pub(crate) fn target(&self, force_cpu: bool) -> crate::speech::gpu::Target {
        crate::speech::gpu::Target::resolve_for(force_cpu, self.pinned.as_deref())
    }

    /// Shared, always-current status; readable while the manager is locked.
    pub fn status_handle(&self) -> std::sync::Arc<std::sync::Mutex<WhisperStatus>> {
        self.snapshot.clone()
    }

    fn publish_status(&self) {
        let status = WhisperStatus {
            model: self.current_model.clone(),
            backend: self.backend.to_string(),
        };
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = status;
    }

    /// Get the name of the currently loaded model
    pub fn get_current_model(&self) -> Option<&String> {
        self.current_model.as_ref()
    }

    pub fn is_loaded(&self) -> bool {
        self.context.is_some()
    }

    /// Get which GPU backend we are using
    pub fn get_backend(&self) -> &GpuBackend {
        &self.backend
    }

    /// The `gpu::Target` key the loaded model was loaded for.
    pub fn device_key(&self) -> &str {
        SpeechEngine::device_key(self)
    }

    /// Wipe the memory of the conversation. Used when a recording session starts.
    pub fn clear_context(&mut self) {
        SpeechEngine::clear_context(self)
    }

    /// Unload the model to free memory
    pub fn unload(&mut self) {
        SpeechEngine::unload(self)
    }

    fn release_model(&mut self) {
        crate::app::memory::with_platform_pool(|| {
            if self.context.is_some() {
                log::info!("[INFO] Unloading Whisper model...");
                let resampler_buffer_len = self.resampler.as_ref().map(|(_, size, _)| *size).unwrap_or(0);
                crate::app::memory::maybe_log_process_memory_with_sizes(
                    "whisper before unload",
                    &[
                        ("last_transcript_chars", self.last_transcript.len()),
                        ("resampler_input_samples", resampler_buffer_len),
                    ],
                );
                self.ready_state = None;
                self.context = None;
                self.current_model = None;
                self.backend = GpuBackend::Cpu;
                self.publish_status();
                // Also clear resampler to save a bit more
                self.resampler = None;
                self.last_transcript = String::new();
                crate::app::memory::trim_process_memory();
                crate::app::memory::maybe_log_process_memory_with_sizes(
                    "whisper after unload",
                    &[("last_transcript_chars", self.last_transcript.len())],
                );
                log::info!("[SUCCESS] Whisper model unloaded");
            }
        })
    }

    /// Initialize (Load) the Whisper Brain
    /// This loads the model file from disk into memory (and GPU)
    pub fn initialize(&mut self, model_id: Option<&str>, force_cpu: bool) -> Result<String, String> {
        SpeechEngine::initialize(self, model_id, force_cpu)
    }

    fn load_model(&mut self, model_id: Option<&str>, force_cpu: bool) -> Result<String, String> {
        crate::app::memory::with_platform_pool(|| {
            unsafe {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                let callback: unsafe extern "C" fn(u32, *const c_char, *mut c_void) = null_log_callback;

                #[cfg(target_os = "windows")]
                let callback: unsafe extern "C" fn(i32, *const c_char, *mut c_void) = null_log_callback;

                set_log_callback(Some(callback), std::ptr::null_mut());
            }

            let models_dir = Self::get_models_dir()?;

            let target_model = match model_id {
                Some(id) => id.to_string(),
                None => {
                    let default_id = "tiny.en-q5_1";
                    if models_dir.join(format!("ggml-{}.bin", default_id)).exists() {
                        default_id.to_string()
                    } else {
                        // Fallback: Try to find ANY available model
                        log::info!(
                            "[INFO] Default model '{}' not found. Checking for other models...",
                            default_id
                        );
                        match Self::list_available_models() {
                            Ok(models) if !models.is_empty() => {
                                // Use the first one (smallest usually, due to sorting)
                                let fallback = models.first().unwrap().id.clone();
                                log::info!("[INFO] Auto-selecting fallback model: '{}'", fallback);
                                fallback
                            }
                            _ => {
                                log::info!("[WARN] No models found. Initialization will likely fail.");
                                default_id.to_string()
                            }
                        }
                    }
                }
            };
            // The current model is reported by its list id, whichever form was asked for.
            let target_model =
                crate::speech::commands::model_registry::whisper_list_id(&target_model).unwrap_or(target_model);
            let absolute_path = Self::model_file_in(&models_dir, &target_model)?;

            // Drop any existing context first so GPU/CPU reload does not briefly hold two models in VRAM.
            if self.context.is_some() {
                self.unload();
            }

            log::info!(
                "[INFO] Loading Whisper model from disk: '{}'{}",
                absolute_path.display(),
                if force_cpu { " [CPU-only mode]" } else { "" }
            );

            // Try to load with GPU acceleration first (unless force_cpu). If that fails, fallback to CPU.
            // A build without a whisper GPU backend (the CPU flavor) must not attempt
            // a GPU context: it succeeds on the CPU and is then mislabeled.
            let requested = self.target(force_cpu);
            let target = if crate::speech::gpu::whisper_gpu_compiled() {
                requested.clone()
            } else {
                crate::speech::gpu::Target::Cpu
            };
            let mut loaded_on = target.clone();
            crate::app::low_memory::ensure_room_for_model(
                &format!("Whisper {target_model}"),
                &absolute_path,
                target.has_own_memory(),
            )?;
            if self.pinned.is_some() {
                crate::app::low_memory::ensure_room_on_card(
                    &format!("Whisper {target_model}"),
                    &absolute_path,
                    &target,
                    0,
                )?;
            }
            crate::speech::load_trace::warm_file_cache(&absolute_path);
            let (ctx, backend) = if target == crate::speech::gpu::Target::Cpu {
                self.try_cpu(&absolute_path)?
            } else {
                let (ctx, backend) = self.try_gpu(&absolute_path, target.whisper_gpu_index()).or_else(|_| {
                    loaded_on = crate::speech::gpu::Target::Cpu;
                    self.try_cpu(&absolute_path)
                })?;
                // A build with two GPU backends reports both in its system info;
                // the chosen device says which one runs.
                let backend = match (&target, &backend) {
                    (_, GpuBackend::Cpu) => backend,
                    (crate::speech::gpu::Target::Gpu(id), _) if id.starts_with("vulkan:") => GpuBackend::Vulkan,
                    (crate::speech::gpu::Target::Gpu(id), _) if id.starts_with("cuda:") => GpuBackend::Cuda,
                    _ => backend,
                };
                (ctx, backend)
            };
            self.device_key = stored_device_key(crate::speech::gpu::whisper_gpu_compiled(), &requested, &loaded_on);

            // Save the loaded state
            self.ready_state = None;
            self.context = Some(ctx);
            self.backend = backend.clone();
            self.current_model = Some(target_model.to_string());
            self.publish_status();

            let backend_msg = format!("Backend: {}", backend);
            log::info!("[INFO] {}", backend_msg);
            log::info!(
                "[WHISPER] Resolved compute backend: {} (see GGML system info above when applicable)",
                backend
            );
            log::info!("[INFO] Model loaded: {}", target_model);

            log::info!("[INFO] Warming up {} compute backend...", backend);
            log::info!("[DEBUG] Creating warmup audio buffer...");
            let warmup_audio = vec![0.0_f32; 16000]; // Create 1 second of silence
            log::info!("[DEBUG] Starting transcribe_chunk for warmup...");
            match self.transcribe_chunk(&warmup_audio, 16000) {
                Ok(_) => log::info!("[INFO] {} warm-up complete", backend),
                Err(e) => log::info!("[WARN] Warm-up failed (not critical): {}", e),
            }
            // A new model starts with no context: neither the warm-up's text nor an
            // earlier session's. A recording that started while this model loaded
            // relies on it (see recording.rs reset_engine_context).
            self.last_transcript.clear();
            log::info!("[DEBUG] Initialization sequence finished.");

            Ok(backend_msg)
        })
    }

    /// Helper: Try to initialize with GPU settings
    fn try_gpu(&self, model_path: &std::path::Path, gpu_device: i32) -> Result<(WhisperContext, GpuBackend), String> {
        log::info!("[GPU] Attempting GPU acceleration on GPU #{gpu_device}...");

        // Configure Whisper to use GPU
        let mut params = WhisperContextParameters::default();
        params.use_gpu(true);
        params.gpu_device(gpu_device);
        params.flash_attn(true); // Flash Attention: fused QK^T·V kernel — faster + less VRAM on CUDA/Metal

        // Attempt load
        let opened = OpenPath::new(model_path)?;
        let model_path = opened.path();
        let model_path_text = model_path
            .to_str()
            .ok_or_else(|| format!("The model path {} cannot be read as text", model_path.display()))?;
        match WhisperContext::new_with_params(model_path_text, params) {
            Ok(ctx) => {
                let info = print_system_info();
                log_whisper_system_report("after GPU context creation (use_gpu=true)", info);
                let mut backend =
                    infer_whisper_backend_from_system_info(info).unwrap_or_else(|| self.detect_gpu_backend());
                // If whisper.cpp was built with CoreML, it may report COREML = 1,
                // but CoreML is only active if the matching {stem}-encoder.mlmodelc directory exists.
                if matches!(backend, GpuBackend::CoreML) {
                    let base_name = model_path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .trim_start_matches("ggml-");
                    let base_id = if let Some(pos) = base_name.find("-q") {
                        &base_name[..pos]
                    } else {
                        base_name
                    };
                    let encoder_dir = model_path.with_file_name(format!("ggml-{}-encoder.mlmodelc", base_id));
                    if !encoder_dir.is_dir() {
                        backend = GpuBackend::Metal;
                    }
                }
                warn_whisper_backend_mismatch(info, &backend);
                log::info!(
                    "[SUCCESS] ✓ Whisper loaded with GPU offload — inferred backend: {} (from GGML flags where available)",
                    backend
                );
                Ok((ctx, backend))
            }
            Err(e) => {
                log::info!("[GPU] ✗ GPU failed: {:?}", e);
                Err(format!("GPU failed: {:?}", e))
            }
        }
    }

    /// Fallback when `print_system_info()` lacks compiled GPU backend tokens.
    fn detect_gpu_backend(&self) -> GpuBackend {
        // The flavor fixes which GPU backend whisper.cpp was compiled with.
        if cfg!(target_os = "macos") {
            GpuBackend::Metal
        } else if cfg!(feature = "gpu-nvidia") {
            GpuBackend::Cuda
        } else if cfg!(feature = "gpu-amd") {
            GpuBackend::Rocm
        } else if cfg!(feature = "gpu-vulkan") {
            GpuBackend::Vulkan
        } else {
            GpuBackend::Cpu
        }
    }

    /// Helper: Fallback to slow CPU mode
    fn try_cpu(&self, model_path: &std::path::Path) -> Result<(WhisperContext, GpuBackend), String> {
        log::info!("[GPU] Falling back to CPU...");

        // whisper-rs `Default` sets `use_gpu` from `cfg!(feature = "_gpu")`, so on CUDA/Vulkan
        // builds the default is `true` — we must force CPU explicitly.
        let mut params = WhisperContextParameters::default();
        params.use_gpu(false);
        params.flash_attn(false);

        let opened = OpenPath::new(model_path)?;
        let model_path = opened.path();
        let model_path_text = model_path
            .to_str()
            .ok_or_else(|| format!("The model path {} cannot be read as text", model_path.display()))?;
        match WhisperContext::new_with_params(model_path_text, params) {
            Ok(ctx) => {
                let info = print_system_info();
                log_whisper_system_report("after CPU context creation (use_gpu=false)", info);
                log::info!("[SUCCESS] ✓ Whisper CPU backend loaded (no GPU offload)");
                Ok((ctx, GpuBackend::Cpu))
            }
            Err(e) => Err(format!("Failed to load model: {:?}", e)),
        }
    }

    /// Takes a small chunk of audio (e.g. 6 seconds) and transcribes it.
    pub fn transcribe_chunk(&mut self, samples: &[f32], input_sample_rate: u32) -> Result<String, String> {
        SpeechEngine::transcribe(self, samples, input_sample_rate, None, None)
    }

    fn transcribe_live(&mut self, samples: &[f32], input_sample_rate: u32) -> Result<String, String> {
        crate::app::memory::with_platform_pool(|| {
            crate::app::memory::maybe_log_process_memory_with_sizes(
                "whisper before transcribe_chunk",
                &[
                    ("input_samples", samples.len()),
                    ("input_audio_bytes", std::mem::size_of_val(samples)),
                    ("context_chars", self.last_transcript.len()),
                ],
            );
            let ctx = self.context.as_mut().ok_or("Whisper context not initialized")?;

            let audio_data: Cow<[f32]> = if input_sample_rate != 16000 {
                // Check if we need to (re)create the resampler
                let needs_new = match &self.resampler {
                    Some((rate, size, _)) => *rate != input_sample_rate || *size != samples.len(),
                    None => true,
                };

                if needs_new {
                    // sinc_len 64 + oversampling 32 are more than sufficient for 16kHz
                    // speech and are ~5x faster than the audiophile-grade 256/128 defaults.
                    let params = SincInterpolationParameters {
                        sinc_len: 64,
                        f_cutoff: 0.95,
                        interpolation: SincInterpolationType::Linear,
                        window: WindowFunction::BlackmanHarris2,
                        oversampling_factor: 32,
                    };
                    let resampler =
                        SincFixedIn::<f32>::new(16000_f64 / input_sample_rate as f64, 2.0, params, samples.len(), 1)
                            .map_err(|e| format!("Failed to create resampler: {:?}", e))?;
                    self.resampler = Some((input_sample_rate, samples.len(), Box::new(resampler)));
                }

                let (_, _, resampler) = self.resampler.as_mut().unwrap();
                let waves_in = vec![samples.to_vec()];
                let mut waves_out = resampler
                    .process(&waves_in, None)
                    .map_err(|e| format!("Resampling failed: {:?}", e))?;
                Cow::Owned(waves_out.swap_remove(0))
            } else {
                Cow::Borrowed(samples)
            };
            crate::app::memory::maybe_log_process_memory_with_sizes(
                "whisper after resample",
                &[
                    ("input_samples", samples.len()),
                    ("resampled_samples", audio_data.len()),
                    ("resampled_audio_bytes", audio_data.len() * std::mem::size_of::<f32>()),
                    ("context_chars", self.last_transcript.len()),
                ],
            );

            let mut state = ctx
                .create_state()
                .map_err(|e| format!("Failed to create state: {:?}", e))?;

            // (declared first: `params` borrows it)
            let language = decode_language(self.current_model.as_deref());
            // "Greedy" strategy picks the most likely word immediately (fastest)
            let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });

            // Dynamically pick thread count: half the logical cores (min 4, max 8)
            // so audio capture threads aren't starved during live chunked transcription.
            let n_threads = (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) / 2).clamp(4, 8) as i32;
            params.set_n_threads(n_threads);
            params.set_translate(false);
            params.set_language(language.as_deref());
            params.set_print_special(false);
            params.set_print_progress(false);
            params.set_print_realtime(false);
            params.set_print_timestamps(false);
            // OpenAI Whisper: suppress_non_speech_tokens — masks tokenizer “event” tokens
            // (music, applause, …) during decoding. See whisper/tokenizer.py in upstream Whisper.
            params.set_suppress_nst(true);

            // ── Speed optimizations for live chunked transcription ──────────────
            // Dynamic audio context: whisper's encoder attention is O(n²) in frame
            // count. Shrinking audio_ctx to match actual audio length (rounded up to
            // the nearest multiple of 64) halves encoder time for typical 4–8s chunks
            // without truncating any audio — we never set it smaller than the content.
            let n_mel_frames = audio_data.len() / 160; // whisper hop_length = 160 samples
            let audio_ctx = if n_mel_frames < 1500 {
                (n_mel_frames.div_ceil(64) * 64).max(64) as i32
            } else {
                0 // full context for unusually long chunks
            };
            params.set_audio_ctx(audio_ctx);

            params.set_no_timestamps(true); // skip timestamp token generation entirely
            params.set_single_segment(true); // one chunk = one segment; no split overhead
            params.set_max_tokens(128); // cap decoder to prevent hallucination loops on noise
            params.set_temperature_inc(0.0); // disable fallback retries — VAD already filters silence

            if !self.last_transcript.is_empty() {
                params.set_initial_prompt(&self.last_transcript);
            }

            let start = std::time::Instant::now();

            state
                .full(params, audio_data.as_ref())
                .map_err(|e| format!("Transcription failed: {:?}", e))?;

            let num_segments = state.full_n_segments();
            let mut transcript = String::new();
            for i in 0..num_segments {
                if let Some(segment) = state.get_segment(i) {
                    transcript.push_str(&segment.to_string());
                }
            }

            // Strip caption tags before context prompt — raw "(music)" in initial_prompt
            // strongly biases the next chunk toward the same hallucination.
            let final_text = strip_whitelisted_sound_captions(transcript.trim());

            if !final_text.is_empty() {
                if !self.last_transcript.is_empty() {
                    self.last_transcript.push(' '); // Add a space
                }
                self.last_transcript.push_str(&final_text);
                retain_prompt_tail(&mut self.last_transcript);
            }

            let duration = start.elapsed();
            let audio_duration_sec = audio_data.len() as f32 / 16000.0;
            let speedup = audio_duration_sec / duration.as_secs_f32();

            log::info!(
                "[PERF] Processed {:.2}s audio in {:.0}ms | Speed: {:.1}x",
                audio_duration_sec,
                duration.as_millis(),
                speedup
            );
            crate::app::memory::maybe_log_process_memory_with_sizes(
                "whisper after transcribe_chunk",
                &[
                    ("resampled_samples", audio_data.len()),
                    ("segments", num_segments as usize),
                    ("final_text_chars", final_text.len()),
                    ("session_context_chars", self.last_transcript.len()),
                ],
            );

            Ok(final_text)
        })
    }

    /// Runs the model over `seconds` of silence and discards the result, so a
    /// GPU that would otherwise idle while someone talks stays at full speed.
    /// The live preview's context is left alone. Setting `cancel` (Stop) ends
    /// the run early.
    pub fn keep_ready(
        &mut self,
        seconds: f32,
        cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<(), String> {
        SpeechEngine::keep_ready(self, seconds, cancel)
    }

    fn warm_ready(
        &mut self,
        seconds: f32,
        cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<(), String> {
        crate::app::memory::with_platform_pool(|| {
            let ctx = self.context.as_mut().ok_or("Whisper context not initialized")?;
            if self.ready_state.is_none() {
                self.ready_state = Some(
                    ctx.create_state()
                        .map_err(|e| format!("Failed to create state: {:?}", e))?,
                );
            }
            let state = self.ready_state.as_mut().expect("created above");
            let samples = (16_000.0 * seconds.clamp(1.0, 30.0)) as usize;
            let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
            params.set_n_threads(
                std::thread::available_parallelism()
                    .map(|n| n.get().clamp(1, 4) as i32)
                    .unwrap_or(4),
            );
            params.set_print_special(false);
            params.set_print_progress(false);
            params.set_print_realtime(false);
            params.set_print_timestamps(false);
            // The encoder over just this audio, as the live preview runs it, and
            // a single decoder step: enough work to hold the GPU's clocks.
            params.set_audio_ctx(((samples / 160).div_ceil(64) * 64).clamp(64, 1500) as i32);
            params.set_no_context(true);
            params.set_single_segment(true);
            params.set_no_timestamps(true);
            params.set_max_tokens(1);
            params.set_temperature_inc(0.0);
            unsafe {
                params.set_abort_callback(Some(aborted));
                params.set_abort_callback_user_data(std::sync::Arc::as_ptr(cancel) as *mut std::ffi::c_void);
            }
            state
                .full(params, &vec![0.0_f32; samples])
                .map_err(|e| format!("Keep-ready run failed: {:?}", e))?;
            Ok(())
        })
    }

    /// Frees the state `keep_ready` kept for this recording.
    pub fn end_keep_ready(&mut self) {
        self.ready_state = None;
    }

    /// Optimized: Transcribe raw audio data that is ALREADY loaded
    /// Used when we filter audio with VAD and don't want to re-read from disk.
    ///
    /// `initial_prompt` — optional text injected before decoding to bias Whisper
    /// toward the vocabulary of the active application (e.g. the window title).
    pub fn transcribe_audio_data(
        &mut self,
        audio_data: &[f32],
        initial_prompt: Option<&str>,
    ) -> Result<String, String> {
        self.transcribe_audio_data_timed(audio_data, initial_prompt)
            .map(|out| out.text)
    }

    pub fn transcribe_audio_data_timed(
        &mut self,
        audio_data: &[f32],
        initial_prompt: Option<&str>,
    ) -> Result<crate::meetings::meeting_transcript::TimedTranscript, String> {
        self.transcribe_audio_data_timed_cancellable(audio_data, initial_prompt, None)
    }
    pub fn transcribe_audio_data_timed_cancellable(
        &mut self,
        audio_data: &[f32],
        initial_prompt: Option<&str>,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<crate::meetings::meeting_transcript::TimedTranscript, String> {
        self.transcribe_full(audio_data, initial_prompt, cancel, Decoding::Accurate)
    }

    /// Like `transcribe_audio_data_timed_cancellable`, decoding with `decoding`.
    pub fn transcribe_full(
        &mut self,
        audio_data: &[f32],
        initial_prompt: Option<&str>,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        decoding: Decoding,
    ) -> Result<crate::meetings::meeting_transcript::TimedTranscript, String> {
        if decoding == Decoding::Accurate {
            return SpeechEngine::transcribe_timed(self, audio_data, initial_prompt, cancel.as_ref());
        }
        self.transcribe_accurate(audio_data, initial_prompt, cancel, decoding)
    }

    fn transcribe_accurate(
        &mut self,
        audio_data: &[f32],
        initial_prompt: Option<&str>,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        decoding: Decoding,
    ) -> Result<crate::meetings::meeting_transcript::TimedTranscript, String> {
        crate::app::memory::with_platform_pool(|| {
            if let Some(cancel) = cancel.as_ref() {
                crate::meetings::meeting_job::check(cancel)?;
            }

            let ctx = self.context.as_mut().ok_or("Whisper context not initialized")?;

            log::info!(
                "[PROCESSING] Transcribing {} samples ({}s)...",
                audio_data.len(),
                audio_data.len() as f32 / 16000.0
            );
            let start = std::time::Instant::now();

            let mut state = ctx
                .create_state()
                .map_err(|e| format!("Failed to create state: {:?}", e))?;
            let state_ms = start.elapsed().as_millis();

            // Declared before `params`, which borrows it.
            let language = decode_language(self.current_model.as_deref());

            // CoreML file decoding can hang in the BeamSearch path on macOS even
            // though the same context works with the live Greedy decoder. Keep the
            // higher-accuracy BeamSearch path on other platforms.
            let beam = decoding == Decoding::Accurate && !cfg!(target_os = "macos");
            let mut params = if beam {
                FullParams::new(SamplingStrategy::BeamSearch {
                    beam_size: 5,
                    patience: -1.0,
                })
            } else {
                FullParams::new(SamplingStrategy::Greedy { best_of: 1 })
            };
            // Cap at 8 threads — memory-bandwidth saturation means no benefit beyond that.
            let n_threads = std::thread::available_parallelism()
                .map(|n| n.get().min(8) as i32)
                .unwrap_or(8);
            params.set_n_threads(n_threads);
            params.set_translate(false);
            params.set_language(language.as_deref());
            params.set_print_special(false);
            params.set_print_progress(false);
            params.set_print_realtime(false);
            params.set_print_timestamps(false);
            params.set_token_timestamps(false);
            if let Some(flag) = cancel.as_ref() {
                unsafe {
                    params.set_abort_callback(Some(aborted));
                    params.set_abort_callback_user_data(std::sync::Arc::as_ptr(flag) as *mut std::ffi::c_void);
                }
            }

            // Timestamps are never shown, but whisper.cpp needs them to move through
            // audio longer than one 30 s window: without them it can stop a window
            // early after a pause and jump to the next, dropping the speech between.
            params.set_no_timestamps(false);
            params.set_max_tokens(256); // reasonable cap for a full recording pass
            params.set_suppress_nst(true);

            // Inject active-app context as initial prompt so Whisper favours
            // domain-relevant vocabulary (e.g. code identifiers, document titles).
            if let Some(prompt) = initial_prompt {
                if !prompt.trim().is_empty() {
                    params.set_initial_prompt(prompt);
                    log::info!("[WHISPER] initial_prompt: \"{}\"", crate::app::log_file::spoken(prompt));
                }
            }

            state
                .full(params, audio_data)
                .map_err(|e| format!("Transcription failed: {:?}", e))?;
            if let Some(cancel) = cancel.as_ref() {
                crate::meetings::meeting_job::check(cancel)?;
            }

            let num_segments = state.full_n_segments();
            let mut transcript = String::new();
            let mut units = Vec::new();
            for i in 0..num_segments {
                if let Some(segment) = state.get_segment(i) {
                    units.push(crate::meetings::meeting_transcript::TimedText {
                        start_ms: segment.start_timestamp().max(0) as u64 * 10,
                        end_ms: segment.end_timestamp().max(0) as u64 * 10,
                        text: segment.to_string(),
                    });
                    transcript.push_str(&segment.to_string());
                    transcript.push(' ');
                }
            }

            let duration = start.elapsed();
            let audio_duration = audio_data.len() as f32 / 16000.0;
            let speedup = audio_duration / duration.as_secs_f32();

            log::info!(
                "[PERF] Transcribed sequence in {:.0}ms (state {state_ms}ms) | Speed: {:.1}x",
                duration.as_millis(),
                speedup
            );

            let mut result = crate::meetings::meeting_transcript::TimedTranscript {
                text: strip_whitelisted_sound_captions(transcript.trim()),
                units: timed_units(units, audio_data.len() as u64 / 16),
            };
            if !result.covers_text() {
                result.units.clear();
            }
            Ok(result)
        })
    }

    /// Helper: Load and prepare a WAV file for VAD/Whisper
    /// Handles reading, mono conversion, and resampling in one go
    pub fn load_audio(&self, file_path: &str) -> Result<Vec<f32>, String> {
        log::info!("[I/O] Loading audio file: {}", file_path);

        let mono = crate::audio::audio_decode::decode_audio_mono_16k(std::path::Path::new(file_path))?;
        Ok(mono)
    }
}

impl SpeechEngine for WhisperManager {
    fn initialize(&mut self, model_id: Option<&str>, force_cpu: bool) -> Result<String, String> {
        self.load_model(model_id, force_cpu)
    }

    fn unload(&mut self) {
        self.release_model()
    }

    fn device_key(&self) -> &str {
        &self.device_key
    }

    fn clear_context(&mut self) {
        self.last_transcript.clear();
        log::info!("[INFO] Context cleared - starting fresh");
    }

    fn keep_ready(
        &mut self,
        seconds: f32,
        cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<(), String> {
        self.warm_ready(seconds, cancel)
    }

    fn transcribe(
        &mut self,
        pcm: &[f32],
        rate: u32,
        prompt: Option<&str>,
        cancel: Option<&std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<String, String> {
        let _ = (prompt, cancel);
        self.transcribe_live(pcm, rate)
    }

    fn transcribe_timed(
        &mut self,
        pcm: &[f32],
        prompt: Option<&str>,
        cancel: Option<&std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<crate::meetings::meeting_transcript::TimedTranscript, String> {
        self.transcribe_accurate(pcm, prompt, cancel.cloned(), Decoding::Accurate)
    }
}

/// Whisper's segments as the timed units of a clip `clip_ms` long. Its times
/// are guesses that can run past the audio, collapse or step back, and words
/// are only reused, and missed speech only kept, while every unit sits inside
/// the clip after the one before it. A segment left with no time of its own
/// keeps its words with a neighbour.
fn timed_units(
    segments: Vec<crate::meetings::meeting_transcript::TimedText>,
    clip_ms: u64,
) -> Vec<crate::meetings::meeting_transcript::TimedText> {
    let mut units: Vec<crate::meetings::meeting_transcript::TimedText> = Vec::new();
    let mut untimed = String::new();
    for mut unit in segments {
        // Captions are stripped from the text, so from its units too.
        unit.text = strip_whitelisted_sound_captions(&unit.text);
        if unit.text.is_empty() {
            continue;
        }
        let earliest = units.last().map_or(0, |u| u.end_ms);
        unit.start_ms = unit.start_ms.max(earliest).min(clip_ms);
        unit.end_ms = unit.end_ms.min(clip_ms);
        if unit.end_ms > unit.start_ms {
            if !untimed.is_empty() {
                unit.text = format!("{} {}", std::mem::take(&mut untimed), unit.text);
            }
            units.push(unit);
            continue;
        }
        let words = match units.last_mut() {
            Some(last) => &mut last.text,
            None => &mut untimed,
        };
        if !words.is_empty() {
            words.push(' ');
        }
        words.push_str(&unit.text);
    }
    units
}

/// The device key kept with a loaded model. Callers reload when it differs
/// from `Target::resolve(force_cpu).key()`. A build without a Whisper GPU runs
/// every request on the CPU, so it keeps the request's key (else each
/// same-model request reloaded); a GPU load that fell back to the CPU keeps
/// the CPU's key, so the next GPU request tries the GPU again.
fn stored_device_key(
    gpu_compiled: bool,
    requested: &crate::speech::gpu::Target,
    loaded_on: &crate::speech::gpu::Target,
) -> String {
    if gpu_compiled {
        loaded_on.key()
    } else {
        requested.key()
    }
}

#[cfg(test)]
mod tests {
    fn unit(start_ms: u64, end_ms: u64, text: &str) -> crate::meetings::meeting_transcript::TimedText {
        crate::meetings::meeting_transcript::TimedText {
            start_ms,
            end_ms,
            text: text.into(),
        }
    }

    /// The timed units of a clip must still cover its text once chunks are
    /// appended, whatever times the model guessed.
    #[test]
    fn segment_times_stay_inside_their_clip_and_keep_every_word() {
        use crate::meetings::meeting_transcript::TimedTranscript;
        for segments in [
            // Ends past the audio.
            vec![unit(0, 9_000, " First."), unit(22_000, 30_920, " Later.")],
            // No length at all, at the start, in the middle and past the end.
            vec![
                unit(0, 0, " Well."),
                unit(0, 9_000, " First."),
                unit(9_000, 9_000, " Um."),
                unit(22_000, 30_000, " Later."),
                unit(30_900, 31_500, " Bye."),
            ],
            // Steps back over the one before.
            vec![
                unit(0, 9_000, " First."),
                unit(8_000, 12_000, " Later."),
                unit(11_000, 11_500, " Again."),
            ],
            // A sound caption, which the clip's text leaves out.
            vec![
                unit(0, 9_000, " First."),
                unit(9_000, 12_000, " [Music]"),
                unit(12_000, 13_000, " Later."),
            ],
        ] {
            let text = segments.iter().map(|s| s.text.trim()).collect::<Vec<_>>().join(" ");
            let text = crate::app::utils::strip_whitelisted_sound_captions(&text);
            let units = super::timed_units(segments, 30_900);
            assert!(units.iter().all(|u| u.end_ms <= 30_900), "{units:?}");
            let clip = TimedTranscript {
                text: text.clone(),
                units,
            };
            let mut whole = TimedTranscript::default();
            whole.append(clip.clone(), 0);
            whole.append(
                TimedTranscript {
                    text: "Next.".into(),
                    units: vec![unit(0, 4_000, " Next.")],
                },
                30_900,
            );
            assert!(clip.covers_text() && whole.covers_text(), "{text}: {:?}", clip.units);
        }
    }

    /// Times that are already sound are passed on as they are.
    #[test]
    fn sound_segment_times_are_unchanged() {
        let segments = vec![unit(0, 9_000, " First."), unit(9_500, 30_900, " Later.")];
        let out = super::timed_units(segments, 30_900);
        let got: Vec<_> = out.iter().map(|u| (u.start_ms, u.end_ms, u.text.as_str())).collect();
        assert_eq!(got, [(0, 9_000, "First."), (9_500, 30_900, "Later.")]);
    }

    #[test]
    fn spoken_language_setting_picks_the_decoder_language() {
        use super::{decode_language_with as lang, system_language};
        let system = system_language().map(str::to_string);
        // English-only models are English whatever the setting says.
        assert_eq!(lang(Some("tiny.en-q5_1"), Some("de")).as_deref(), Some("en"));
        assert_eq!(lang(Some("medium.en"), None).as_deref(), Some("en"));
        // Multilingual models: unset / "auto" → detect; "system" → OS language; a code → that code.
        assert_eq!(lang(Some("large-v3-turbo-q5_0"), None), None);
        assert_eq!(lang(Some("base-q5_1"), Some("system")), system);
        assert_eq!(lang(Some("base-q5_1"), Some("auto")), None);
        assert_eq!(lang(Some("large-v3-turbo"), Some("en")).as_deref(), Some("en"));
        assert_eq!(lang(Some("small"), Some("de")).as_deref(), Some("de"));
        // A value Whisper doesn't know falls back to detection rather than a bad token.
        assert_eq!(lang(Some("small"), Some("klingon")), None);
    }

    #[test]
    fn locales_map_to_whisper_languages() {
        use super::whisper_language_of_locale as lang;
        assert_eq!(lang("en-US").as_deref(), Some("en"));
        assert_eq!(lang("de_DE.UTF-8").as_deref(), Some("de"));
        assert_eq!(lang("zh-Hans-CN").as_deref(), Some("zh"));
        assert_eq!(lang("fr").as_deref(), Some("fr"));
        assert_eq!(lang("pt_BR.UTF-8").as_deref(), Some("pt"));
        // Not a Whisper language: the model detects it instead.
        assert_eq!(lang("C.UTF-8"), None);
        assert_eq!(lang("POSIX"), None);
        assert_eq!(lang(""), None);
    }

    #[test]
    fn system_info_gpu_backend_detection_and_mismatch_warning_agree() {
        use super::{
            infer_whisper_backend_from_system_info, system_info_has_gpu_backend, warn_whisper_backend_mismatch,
            GpuBackend,
        };
        for (info, expected) in [
            ("ROCm : gfx1100", GpuBackend::Rocm),
            ("ROCM = 1", GpuBackend::Rocm),
            ("HIP = 1", GpuBackend::Rocm),
            ("MTL : Apple M3", GpuBackend::Metal),
            ("Vulkan : Radeon", GpuBackend::Vulkan),
            ("CUDA = 1", GpuBackend::Cuda),
            ("CUDA : ARCHS = 890", GpuBackend::Cuda),
            ("COREML = 1", GpuBackend::CoreML),
        ] {
            assert_eq!(infer_whisper_backend_from_system_info(info), Some(expected.clone()));
            assert!(system_info_has_gpu_backend(info));
            assert!(!warn_whisper_backend_mismatch(info, &expected));
        }

        assert_eq!(infer_whisper_backend_from_system_info("AVX2 = 1 | NEON = 0"), None);
        assert!(!system_info_has_gpu_backend("AVX2 = 1 | NEON = 0"));
        assert!(warn_whisper_backend_mismatch(
            "AVX2 = 1 | NEON = 0",
            &GpuBackend::Vulkan
        ));
        assert!(!warn_whisper_backend_mismatch("AVX2 = 1 | NEON = 0", &GpuBackend::Cpu));
    }

    #[test]
    fn stored_device_key_matches_what_the_next_request_compares() {
        use super::stored_device_key;
        use crate::speech::gpu::Target;
        // CPU-only build: the same request must not reload.
        assert_eq!(
            stored_device_key(false, &Target::Auto, &Target::Cpu),
            Target::Auto.key()
        );
        // GPU build that fell back to the CPU: labelled CPU, so a GPU request retries.
        assert_eq!(stored_device_key(true, &Target::Auto, &Target::Cpu), Target::Cpu.key());
        assert_ne!(stored_device_key(true, &Target::Auto, &Target::Cpu), Target::Auto.key());
        // GPU build on the GPU.
        assert_eq!(
            stored_device_key(true, &Target::Auto, &Target::Auto),
            Target::Auto.key()
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod open_path_tests {
    use super::OpenPath;

    #[test]
    fn large_v3_is_opened_away_from_its_broken_encoder_and_others_are_not() {
        let dir = std::env::temp_dir().join(format!("taurscribe-open-path-{}", std::process::id()));
        for id in ["large-v3", "large-v3-turbo"] {
            std::fs::create_dir_all(dir.join(format!("ggml-{id}-encoder.mlmodelc"))).unwrap();
        }
        for id in ["large-v3", "large-v3-q5_0", "large-v3-turbo"] {
            let model = dir.join(format!("ggml-{id}.bin"));
            std::fs::write(&model, id).unwrap();
            let opened = OpenPath::new(&model).unwrap();
            let path = opened.path().to_path_buf();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), id);
            if id == "large-v3-turbo" {
                assert_eq!(path, model);
                continue;
            }
            assert!(!path.with_file_name("ggml-large-v3-encoder.mlmodelc").exists());
            drop(opened);
            assert!(!path.parent().unwrap().exists(), "the link is removed");
            assert!(model.exists(), "the model itself is kept");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
