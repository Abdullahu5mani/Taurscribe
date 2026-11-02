use crate::utils::strip_whitelisted_sound_captions;
use rubato::{Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction}; // Import tools for resampling audio (changing sample rate)
use std::borrow::Cow;
use std::ffi::c_void; // Import raw pointer types for interacting with C code
use std::os::raw::c_char; // Import C-style character types
use whisper_rs::{
    print_system_info, set_log_callback, FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters,
}; // Import the Whisper AI library functions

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

/// Language passed to the decoder, from Settings → Models → Spoken language.
fn decode_language(model_id: Option<&str>) -> Option<String> {
    decode_language_with(model_id, language_setting().as_deref())
}

/// English-only models (`*.en`) are always told the speech is English. For
/// multilingual models `setting` is a Whisper code ("de"), "system" (the OS
/// language, detecting only when Whisper doesn't know it), or "auto"/unset:
/// detect on every chunk. Unset means detect so existing installs keep the
/// behaviour they had: someone who picked a multilingual model to dictate
/// Spanish on an English computer must not suddenly get English output.
fn decode_language_with(model_id: Option<&str>, setting: Option<&str>) -> Option<String> {
    if model_id.is_some_and(|id| id.contains(".en")) {
        return Some("en".into());
    }
    match setting.map(str::trim) {
        Some("system") => system_language().map(str::to_string),
        Some(code) if !code.is_empty() && code != "auto" => whisper_language_of_locale(code),
        _ => None,
    }
}

/// The `whisper_language` value the frontend saves in settings.json.
fn language_setting() -> Option<String> {
    crate::mcp_server::read_settings()?
        .get("whisper_language")?
        .as_str()
        .map(str::to_string)
}

/// The system language as a Whisper language code, looked up once.
fn system_language() -> Option<&'static str> {
    static LANGUAGE: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *LANGUAGE.get_or_init(|| {
        let code = whisper_language_of_locale(&system_locale()?)?;
        Some(Box::leak(code.into_boxed_str()))
    })
}

/// "de-DE" / "pt_BR.UTF-8" / "zh-Hans-CN" → "de" / "pt" / "zh", if Whisper knows it.
fn whisper_language_of_locale(locale: &str) -> Option<String> {
    let code = locale.split(['-', '_', '.', '@']).next()?.trim().to_ascii_lowercase();
    if code.is_empty() || !code.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    whisper_rs::get_lang_id(&code)?;
    Some(code)
}

/// The user's preferred language/locale name from the OS.
#[cfg(target_os = "macos")]
fn system_locale() -> Option<String> {
    use core_foundation::array::{CFArray, CFArrayRef};
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFLocaleCopyPreferredLanguages() -> CFArrayRef;
    }
    let languages = unsafe { CFLocaleCopyPreferredLanguages() };
    if languages.is_null() {
        return None;
    }
    let languages: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(languages) };
    let first = languages.get(0).map(|s| s.to_string());
    first
}

#[cfg(windows)]
fn system_locale() -> Option<String> {
    use windows::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    (len > 1).then(|| String::from_utf16_lossy(&buf[..len as usize - 1]))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn system_locale() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty())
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

fn warn_whisper_backend_mismatch(info: &str, backend: &GpuBackend) {
    if matches!(backend, GpuBackend::Cpu) {
        return;
    }
    let has_gpu_flag = info.contains("CUDA = 1")
        || info.contains("CUDA=1")
        || info.contains("CUDA : ARCHS")
        || info.contains("CUDA: ARCHS")
        || info.contains("VULKAN = 1")
        || info.contains("METAL = 1")
        || info.contains("COREML = 1");
    if !has_gpu_flag {
        log::info!(
            "[WHISPER] ⚠ Declared backend is {} but system info shows no CUDA/VULKAN/METAL/COREML = 1 — confirm GPU use with nvidia-smi / Task Manager during transcription.",
            backend
        );
    }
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
            resampler: None,
            snapshot: std::sync::Arc::new(std::sync::Mutex::new(WhisperStatus {
                model: None,
                backend: GpuBackend::Cpu.to_string(),
            })),
        }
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

    /// Helper: Find the folder where models are stored (AppData/Local/Taurscribe/models)
    fn get_models_dir() -> Result<std::path::PathBuf, String> {
        crate::utils::get_models_dir()
    }

    /// List all the models found in the models folder
    pub fn list_available_models() -> Result<Vec<ModelInfo>, String> {
        let models_dir = Self::get_models_dir()?; // Find the directory
        let mut models = Vec::new(); // List to hold our findings

        // Read all files in that directory
        let entries = std::fs::read_dir(&models_dir).map_err(|e| format!("Failed to read models directory: {}", e))?;

        for entry in entries {
            let entry = entry.map_err(|e| format!("Failed to read entry: {}", e))?;
            let path = entry.path();

            if path.is_file() {
                // Get the filename (e.g. "ggml-tiny.bin")
                if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
                    // Filter: Must start with ggml-, end with .bin, and NOT be silero (VAD)
                    if file_name.starts_with("ggml-") && file_name.ends_with(".bin") && !file_name.contains("silero") {
                        // Calculate file size in MB
                        let size_bytes = path.metadata().map(|m| m.len()).unwrap_or(0);
                        let size_mb = size_bytes as f32 / (1024.0 * 1024.0);

                        // Extract the "ID" from the filename
                        // e.g. "ggml-tiny.en.bin" -> "tiny.en"
                        let id = file_name
                            .trim_start_matches("ggml-")
                            .trim_end_matches(".bin")
                            .to_string();

                        // Create a formatted nice name
                        let display_name = Self::format_model_name(&id);

                        // Check whether a matching CoreML encoder bundle is present.
                        // Convention: ggml-{stem}-encoder.mlmodelc  (directory)
                        // Strip any quantization suffix (e.g. "-q5_1", "-q5_0", "-q4_0")
                        // so that "small.en-q5_1" looks for "ggml-small.en-encoder.mlmodelc",
                        // not the non-existent "ggml-small.en-q5_1-encoder.mlmodelc".
                        let base_id = if let Some(pos) = id.find("-q") { &id[..pos] } else { &id };
                        let encoder_dir_name = format!("ggml-{}-encoder.mlmodelc", base_id);
                        let has_coreml = models_dir.join(&encoder_dir_name).is_dir();

                        // Add to our list
                        models.push(ModelInfo {
                            id,
                            display_name,
                            file_name: file_name.to_string(),
                            size_mb,
                            has_coreml,
                        });
                    }
                }
            }
        }

        // Sort the list by size (smallest models first)
        models.sort_by(|a, b| a.size_mb.total_cmp(&b.size_mb));

        Ok(models)
    }

    /// Helper: Turn a kryptic ID like "tiny.en-q5_1" into "Tiny English (Q5_1)"
    fn format_model_name(id: &str) -> String {
        // 1. Determine size. Unknown files keep their raw ID: a language suffix
        // alone (" Multilingual") would not tell the user which file it is.
        let size = if id.contains("tiny") {
            "Tiny"
        } else if id.contains("base") {
            "Base"
        } else if id.contains("small") {
            "Small"
        } else if id.contains("medium") {
            "Medium"
        } else if id.contains("large-v3-turbo") {
            "Large V3 Turbo"
        } else if id.contains("large-v3") {
            "Large V3"
        } else if id.contains("large-v2") {
            "Large V2"
        } else if id.contains("large-v1") {
            "Large V1"
        } else if id.contains("large") {
            "Large"
        } else {
            return id.to_string();
        };
        let mut name = size.to_string();

        // 2. Determine Language
        if id.contains(".en") {
            name.push_str(" English");
        } else {
            name.push_str(" Multilingual");
        }

        // 3. Determine Quality/Compression (Quantization)
        if id.contains("q5_0") {
            name.push_str(" (Q5_0)");
        } else if id.contains("q5_1") {
            name.push_str(" (Q5_1)");
        } else if id.contains("q8_0") {
            name.push_str(" (Q8_0)");
        }

        name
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
        &self.device_key
    }

    /// Wipe the "memory" of the conversation (clear context)
    /// Used when starting a completely new recording session
    pub fn clear_context(&mut self) {
        self.last_transcript.clear();
        log::info!("[INFO] Context cleared - starting fresh");
    }

    /// Unload the model to free memory
    pub fn unload(&mut self) {
        crate::memory::with_platform_pool(|| {
            if self.context.is_some() {
                log::info!("[INFO] Unloading Whisper model...");
                let resampler_buffer_len = self.resampler.as_ref().map(|(_, size, _)| *size).unwrap_or(0);
                crate::memory::maybe_log_process_memory_with_sizes(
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
                crate::memory::trim_process_memory();
                crate::memory::maybe_log_process_memory_with_sizes(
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
        crate::memory::with_platform_pool(|| {
            // Disable noisy C++ logs
            unsafe {
                // We explicitely define result type to satisfy the E0308 error.
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                let callback: unsafe extern "C" fn(u32, *const c_char, *mut c_void) = null_log_callback;

                #[cfg(target_os = "windows")]
                let callback: unsafe extern "C" fn(i32, *const c_char, *mut c_void) = null_log_callback;

                set_log_callback(Some(callback), std::ptr::null_mut());
            }

            // Find the folder
            let models_dir = Self::get_models_dir()?;

            // Pick the model: Use argument if provided, or find a fallback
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
            let file_name = format!("ggml-{}.bin", target_model);
            let absolute_path = models_dir.join(&file_name);

            // Verify file exists
            if !absolute_path.exists() {
                return Err(format!(
                    "The Whisper model file '{}' isn't downloaded. Download a speech model in Settings → Models.",
                    file_name
                ));
            }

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
            let target = if crate::gpu::whisper_gpu_compiled() {
                crate::gpu::Target::resolve(force_cpu)
            } else {
                crate::gpu::Target::Cpu
            };
            let (ctx, backend) = if target == crate::gpu::Target::Cpu {
                self.try_cpu(&absolute_path)?
            } else {
                let (ctx, backend) = self
                    .try_gpu(&absolute_path, target.whisper_gpu_index())
                    .or_else(|_| self.try_cpu(&absolute_path))?;
                // A build with two GPU backends reports both in its system info;
                // the chosen device says which one runs.
                let backend = match (&target, &backend) {
                    (_, GpuBackend::Cpu) => backend,
                    (crate::gpu::Target::Gpu(id), _) if id.starts_with("vulkan:") => GpuBackend::Vulkan,
                    (crate::gpu::Target::Gpu(id), _) if id.starts_with("cuda:") => GpuBackend::Cuda,
                    _ => backend,
                };
                (ctx, backend)
            };
            self.device_key = target.key();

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

    /// Fallback when `print_system_info()` lacks CUDA/METAL/VULKAN/COREML = 1 tokens.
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
        } else if self.is_cuda_available() {
            GpuBackend::Cuda
        } else {
            GpuBackend::Cpu
        }
    }

    /// Check for NVIDIA drivers
    fn is_cuda_available(&self) -> bool {
        let mut cmd = std::process::Command::new("nvidia-smi");

        // Windows: Hide console window to prevent flashing
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW flag
        }

        cmd.output()
            .map(|output| output.status.success()) // True if command ran successfully
            .unwrap_or(false) // False if command failed/not found
    }

    /// Helper: Fallback to slow CPU mode
    fn try_cpu(&self, model_path: &std::path::Path) -> Result<(WhisperContext, GpuBackend), String> {
        log::info!("[GPU] Falling back to CPU...");

        // whisper-rs `Default` sets `use_gpu` from `cfg!(feature = "_gpu")`, so on CUDA/Vulkan
        // builds the default is `true` — we must force CPU explicitly.
        let mut params = WhisperContextParameters::default();
        params.use_gpu(false);
        params.flash_attn(false);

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

    /// 🎤 Real-Time Transcription Function
    /// Takes a small chunk of audio (e.g. 6 seconds) and transcribes it
    pub fn transcribe_chunk(
        &mut self,
        samples: &[f32],        // Raw audio numbers
        input_sample_rate: u32, // e.g. 48000 Hz
    ) -> Result<String, String> {
        crate::memory::with_platform_pool(|| {
            crate::memory::maybe_log_process_memory_with_sizes(
                "whisper before transcribe_chunk",
                &[
                    ("input_samples", samples.len()),
                    ("input_audio_bytes", std::mem::size_of_val(samples)),
                    ("context_chars", self.last_transcript.len()),
                ],
            );
            // Get access to the loaded brain
            let ctx = self.context.as_mut().ok_or("Whisper context not initialized")?;

            // 🔧 STEP 1: Resample Audio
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
            crate::memory::maybe_log_process_memory_with_sizes(
                "whisper after resample",
                &[
                    ("input_samples", samples.len()),
                    ("resampled_samples", audio_data.len()),
                    ("resampled_audio_bytes", audio_data.len() * std::mem::size_of::<f32>()),
                    ("context_chars", self.last_transcript.len()),
                ],
            );

            // 🧠 STEP 2: Create a state for this specific transcription task
            let mut state = ctx
                .create_state()
                .map_err(|e| format!("Failed to create state: {:?}", e))?;

            // ⚙️ STEP 3: Configure Transcription Parameters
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

            // 🧠 STEP 4: Context / Prompting
            // We feed the PREVIOUS text as a "prompt" to the AI.
            // This helps it understand context (e.g. if previous sentence was "The", next is likely "cat")
            if !self.last_transcript.is_empty() {
                params.set_initial_prompt(&self.last_transcript);
            }

            // Start timing the performance
            let start = std::time::Instant::now();

            // 🚀 STEP 5: Run the AI!
            state
                .full(params, audio_data.as_ref())
                .map_err(|e| format!("Transcription failed: {:?}", e))?;

            // 📝 STEP 6: Extract the text from the result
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

            // Update our "memory" so next chunk uses this text as context
            // NOTE: We accumulate text throughout the whole recording session
            if !final_text.is_empty() {
                if !self.last_transcript.is_empty() {
                    self.last_transcript.push(' '); // Add a space
                }
                self.last_transcript.push_str(&final_text);
                retain_prompt_tail(&mut self.last_transcript);
            }

            // Print performance stats
            let duration = start.elapsed();
            let audio_duration_sec = audio_data.len() as f32 / 16000.0;
            let speedup = audio_duration_sec / duration.as_secs_f32();

            log::info!(
                "[PERF] Processed {:.2}s audio in {:.0}ms | Speed: {:.1}x",
                audio_duration_sec,
                duration.as_millis(),
                speedup
            );
            crate::memory::maybe_log_process_memory_with_sizes(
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
        crate::memory::with_platform_pool(|| {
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
            unsafe extern "C" fn abort(user_data: *mut std::ffi::c_void) -> bool {
                // The caller's Arc outlives this synchronous full() call.
                unsafe { &*(user_data as *const std::sync::atomic::AtomicBool) }
                    .load(std::sync::atomic::Ordering::Relaxed)
            }
            unsafe {
                params.set_abort_callback(Some(abort));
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
    ) -> Result<crate::meeting_transcript::TimedTranscript, String> {
        self.transcribe_audio_data_timed_cancellable(audio_data, initial_prompt, None)
    }
    pub fn transcribe_audio_data_timed_cancellable(
        &mut self,
        audio_data: &[f32],
        initial_prompt: Option<&str>,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<crate::meeting_transcript::TimedTranscript, String> {
        self.transcribe_full(audio_data, initial_prompt, cancel, Decoding::Accurate)
    }

    /// Like `transcribe_audio_data_timed_cancellable`, decoding with `decoding`.
    pub fn transcribe_full(
        &mut self,
        audio_data: &[f32],
        initial_prompt: Option<&str>,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        decoding: Decoding,
    ) -> Result<crate::meeting_transcript::TimedTranscript, String> {
        crate::memory::with_platform_pool(|| {
            if let Some(cancel) = cancel.as_ref() {
                crate::meeting_job::check(cancel)?;
            }

            let ctx = self.context.as_mut().ok_or("Whisper context not initialized")?;

            log::info!(
                "[PROCESSING] Transcribing {} samples ({}s)...",
                audio_data.len(),
                audio_data.len() as f32 / 16000.0
            );
            let start = std::time::Instant::now();

            // Create state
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
                unsafe extern "C" fn abort(user_data: *mut std::ffi::c_void) -> bool {
                    // The owning Arc remains alive until the synchronous full() call returns.
                    unsafe { &*(user_data as *const std::sync::atomic::AtomicBool) }
                        .load(std::sync::atomic::Ordering::Relaxed)
                }
                // The pinned whisper-rs safe wrapper casts a boxed trait object to
                // the closure type. Pass a stable AtomicBool directly instead.
                unsafe {
                    params.set_abort_callback(Some(abort));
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
                    log::info!("[WHISPER] initial_prompt: \"{}\"", crate::log_file::spoken(prompt));
                }
            }

            // Run
            state
                .full(params, audio_data)
                .map_err(|e| format!("Transcription failed: {:?}", e))?;
            if let Some(cancel) = cancel.as_ref() {
                crate::meeting_job::check(cancel)?;
            }

            // Extract
            let num_segments = state.full_n_segments();
            let mut transcript = String::new();
            let mut units = Vec::new();
            for i in 0..num_segments {
                if let Some(segment) = state.get_segment(i) {
                    units.push(crate::meeting_transcript::TimedText {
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

            let mut result = crate::meeting_transcript::TimedTranscript {
                text: strip_whitelisted_sound_captions(transcript.trim()),
                units,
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

        let mono = crate::audio_decode::decode_audio_mono_16k(std::path::Path::new(file_path))?;
        Ok(mono)
    }
}

#[cfg(test)]
mod tests {
    use super::WhisperManager;

    #[test]
    fn model_names_describe_size_language_and_quantization() {
        assert_eq!(WhisperManager::format_model_name("tiny.en-q5_1"), "Tiny English (Q5_1)");
        assert_eq!(WhisperManager::format_model_name("base"), "Base Multilingual");
        assert_eq!(
            WhisperManager::format_model_name("medium.en-q5_0"),
            "Medium English (Q5_0)"
        );
        assert_eq!(
            WhisperManager::format_model_name("large-v3-turbo-q8_0"),
            "Large V3 Turbo Multilingual (Q8_0)"
        );
        assert_eq!(WhisperManager::format_model_name("large-v3"), "Large V3 Multilingual");
        assert_eq!(WhisperManager::format_model_name("large-v2"), "Large V2 Multilingual");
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
        // Not a Whisper language: the model detects it instead.
        assert_eq!(lang("C.UTF-8"), None);
        assert_eq!(lang("POSIX"), None);
        assert_eq!(lang(""), None);
    }

    #[test]
    fn unknown_model_files_keep_their_id() {
        assert_eq!(WhisperManager::format_model_name("custom-finetune"), "custom-finetune");
        assert_eq!(WhisperManager::format_model_name(""), "");
    }
}

// Whisper consumes a small prompt window; retaining an entire meeting wastes
// memory and repeatedly tokenizes text that cannot enter that window.
fn retain_prompt_tail(text: &mut String) {
    const MAX_BYTES: usize = 1024;
    if text.len() <= MAX_BYTES {
        return;
    }
    let mut start = text.len() - MAX_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    if let Some(space) = text[start..].find(char::is_whitespace) {
        start += space + text[start + space..].chars().next().unwrap().len_utf8();
    }
    text.drain(..start);
}

#[cfg(test)]
mod bounded_context_tests {
    #[test]
    fn long_multilingual_meeting_keeps_only_recent_decoder_context() {
        let mut text = "日本語の発言 hello ".repeat(10000);
        text.push_str("the final commitment");
        super::retain_prompt_tail(&mut text);
        assert!(text.len() <= 1024);
        assert!(text.ends_with("the final commitment"));
    }
}
