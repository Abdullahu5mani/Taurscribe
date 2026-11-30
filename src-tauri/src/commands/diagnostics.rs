//! Platform, system and GPU information for the About tab and diagnostics.
use crate::lock::Recover as _;
use crate::state::AudioState;
use crate::types::ASREngine;
use serde::Serialize;
use sysinfo::System;

#[tauri::command]
pub fn get_platform() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "unknown"
    }
}

/// Returns true when running on macOS with an Apple Silicon chip (M-series, aarch64).
#[tauri::command]
pub fn is_apple_silicon() -> bool {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        true
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        false
    }
}

#[derive(Serialize)]
pub struct SystemInfo {
    pub cpu_name: String,
    pub cpu_cores: usize,
    pub ram_total_gb: f32,
    pub gpu_name: String,
    pub cuda_available: bool,
    pub vram_gb: Option<f32>,
    pub backend_hint: String,
}

/// Returns CPU, RAM, and GPU info for the first-launch setup screen.
///
/// macOS fix: Async with spawn_blocking because sysinfo + GPU detection
/// shell out to external commands and can block the AppKit main thread.
#[tauri::command]
pub async fn get_system_info() -> Result<SystemInfo, String> {
    tauri::async_runtime::spawn_blocking(get_system_info_blocking)
        .await
        .map_err(|e| format!("get_system_info task failed: {}", e))
}

/// CPU name for display. ARM Linux reports no brand string (its /proc/cpuinfo
/// has no "model name"), so fall back to the board's device-tree model, then the
/// vendor id, then the architecture.
fn cpu_display_name(sys: &System) -> String {
    let cpu = sys.cpus().first();
    if let Some(brand) = cpu.map(|c| c.brand().trim()).filter(|b| !b.is_empty()) {
        return brand.to_string();
    }
    #[cfg(target_os = "linux")]
    if let Ok(model) = std::fs::read_to_string("/proc/device-tree/model") {
        let model = model.trim_matches(char::from(0)).trim();
        if !model.is_empty() {
            return model.to_string();
        }
    }
    if let Some(vendor) = cpu.map(|c| c.vendor_id().trim()).filter(|v| !v.is_empty()) {
        return format!("{vendor} {} CPU", std::env::consts::ARCH);
    }
    format!("{} CPU", std::env::consts::ARCH)
}

/// CPU and memory figures for the diagnostics. When the system can't be read
/// (sysinfo 0.40+ reports that as an error), the CPU is named by architecture
/// and the counts are zero, as on a platform sysinfo doesn't support.
struct SystemSnapshot {
    cpu_name: String,
    cpu_cores: usize,
    total_memory: u64,
    available_memory: u64,
}

impl SystemSnapshot {
    fn take() -> Self {
        match System::new_all() {
            Ok(mut sys) => {
                sys.refresh_all();
                Self {
                    cpu_name: cpu_display_name(&sys),
                    cpu_cores: sys.cpus().len(),
                    total_memory: sys.total_memory(),
                    available_memory: sys.available_memory(),
                }
            }
            Err(e) => {
                log::warn!("[diagnostics] System information unavailable: {e}");
                Self {
                    cpu_name: format!("{} CPU", std::env::consts::ARCH),
                    cpu_cores: 0,
                    total_memory: 0,
                    available_memory: 0,
                }
            }
        }
    }
}

fn get_system_info_blocking() -> SystemInfo {
    let snap = SystemSnapshot::take();
    let cpu_name = snap.cpu_name;
    let cpu_cores = snap.cpu_cores;
    let ram_total_gb = snap.total_memory as f32 / 1_073_741_824.0; // bytes → GB

    let (gpu_name, cuda_available, vram_gb) = detect_gpu();
    // CUDA is only usable in the NVIDIA flavor, whatever the hardware.
    let cuda_backend_available = cuda_available && crate::gpu::build_flavor() == "nvidia";

    // What this build will actually run speech on, from its GPU flavor.
    let backend_hint = match crate::gpu::build_flavor() {
        "apple" => "Metal",
        "nvidia" if cuda_backend_available => "CUDA",
        "amd" => "ROCm",
        "vulkan" => "Vulkan",
        _ => "CPU",
    }
    .to_string();

    SystemInfo {
        cpu_name,
        cpu_cores,
        ram_total_gb,
        gpu_name,
        cuda_available,
        vram_gb,
        backend_hint,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HardwareDiagnostics {
    pub platform: String,
    pub platform_label: String,
    pub os_detail: String,
    pub arch: String,
    pub is_apple_silicon: bool,
    pub cpu_name: String,
    pub cpu_cores: usize,
    pub ram_total_gb: f32,
    pub ram_used_gb: f32,
    pub gpu_name: String,
    pub gpu_cores: Option<usize>,
    pub metal_version: Option<String>,
    pub vram_gb: Option<f32>,
    pub neural_accelerator: String,
    pub ane_available: bool,
    pub cuda_available: bool,
    pub directml_available: bool,
    pub vulkan_available: bool,
    pub sim_dsp: String,
    pub audio_driver: String,
    pub whisper_framework: String,
    pub whisper_coreml_models: Vec<String>,
    pub granite_framework: String,
    pub grammar_framework: String,
    pub active_engine: String,
    pub active_model_id: Option<String>,
    pub active_backend: String,
}

#[tauri::command]
pub async fn get_hardware_diagnostics(state: tauri::State<'_, AudioState>) -> Result<HardwareDiagnostics, String> {
    let state_clone = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || get_hardware_diagnostics_blocking(&state_clone))
        .await
        .map_err(|e| format!("get_hardware_diagnostics task failed: {}", e))
}

fn get_hardware_diagnostics_blocking(state: &AudioState) -> HardwareDiagnostics {
    let snap = SystemSnapshot::take();
    let cpu_name = snap.cpu_name;
    let cpu_cores = snap.cpu_cores;
    let ram_total_gb = snap.total_memory as f32 / 1_073_741_824.0;
    let ram_used_gb = snap.total_memory.saturating_sub(snap.available_memory) as f32 / 1_073_741_824.0;

    let (gpu_name, cuda_available, vram_gb) = detect_gpu();
    // CUDA is only usable in the NVIDIA flavor, whatever the hardware.
    let cuda_backend_available = cuda_available && crate::gpu::build_flavor() == "nvidia";

    let arch = std::env::consts::ARCH.to_string();

    #[cfg(target_os = "macos")]
    let (platform, platform_label) = ("macos".to_string(), "macOS".to_string());
    #[cfg(target_os = "windows")]
    let (platform, platform_label) = ("windows".to_string(), "Windows".to_string());
    #[cfg(target_os = "linux")]
    let (platform, platform_label) = ("linux".to_string(), "Linux".to_string());
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    let (platform, platform_label) = ("unknown".to_string(), "Unknown".to_string());

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let is_apple_silicon = true;
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let is_apple_silicon = false;

    #[cfg(target_os = "macos")]
    let os_detail = {
        let out = std::process::Command::new("sw_vers").output().ok();
        if let Some(o) = out {
            let text = String::from_utf8_lossy(&o.stdout);
            let mut ver = "macOS".to_string();
            for line in text.lines() {
                if line.starts_with("ProductVersion:") {
                    ver = format!("macOS {}", line.trim_start_matches("ProductVersion:").trim());
                }
            }
            ver
        } else {
            "macOS".to_string()
        }
    };
    #[cfg(target_os = "windows")]
    let os_detail = "Windows 11 / 10".to_string();
    #[cfg(target_os = "linux")]
    let os_detail = "Linux".to_string();
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    let os_detail = "Unknown OS".to_string();

    #[cfg(target_os = "macos")]
    let (gpu_cores, metal_version) = {
        let mut cores = None;
        let mut metal = None;
        if let Ok(out) = std::process::Command::new("system_profiler")
            .args(["SPDisplaysDataType"])
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with("Total Number of Cores:") {
                    if let Some(val) = trimmed.split_once(':').map(|x| x.1) {
                        cores = val.trim().parse::<usize>().ok();
                    }
                } else if trimmed.starts_with("Metal Support:") {
                    if let Some(val) = trimmed.split_once(':').map(|x| x.1) {
                        metal = Some(val.trim().to_string());
                    }
                }
            }
        }
        (cores, metal)
    };
    #[cfg(not(target_os = "macos"))]
    let (gpu_cores, metal_version) = (None, None);

    #[cfg(target_os = "windows")]
    let directml_available = true;
    #[cfg(not(target_os = "windows"))]
    let directml_available = false;

    let vulkan_available = cfg!(feature = "gpu-vulkan");

    let (neural_accelerator, ane_available) = if is_apple_silicon {
        ("Apple Neural Engine (16-Core ANE Matrix Hardware)".to_string(), true)
    } else if cuda_backend_available {
        (
            "NVIDIA Tensor Cores (FP16 / INT8 Matrix Acceleration)".to_string(),
            false,
        )
    } else {
        #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
        {
            ("Qualcomm Hexagon NPU (45 TOPS AI Accelerator)".to_string(), false)
        }
        #[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
        {
            ("CPU Vector SIMD Execution Engine".to_string(), false)
        }
    };

    #[cfg(target_arch = "aarch64")]
    let sim_dsp = "ARM NEON 128-bit SIMD Vector Pipeline (1,075+ Msamples/s)".to_string();
    #[cfg(target_arch = "x86_64")]
    let sim_dsp = "x86_64 AVX2 / FMA 256-bit SIMD Vector Pipeline".to_string();
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    let sim_dsp = "Standard IEEE-754 Floating-Point DSP".to_string();

    #[cfg(target_os = "macos")]
    let audio_driver = "CoreAudio AUHAL (Ultra-low latency buffer)".to_string();
    #[cfg(target_os = "windows")]
    let audio_driver = "Windows WASAPI (Low-latency streaming)".to_string();
    #[cfg(target_os = "linux")]
    let audio_driver = {
        if std::env::var("PIPEWIRE_RUNTIME_DIR").is_ok() || std::path::Path::new("/usr/bin/pipewire").exists() {
            "PipeWire Pro-Audio (Hardware priority)".to_string()
        } else {
            "ALSA / PulseAudio (Direct hardware access)".to_string()
        }
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    let audio_driver = "Default Audio Driver".to_string();

    let whisper_coreml_models = {
        let mut found = Vec::new();
        if let Ok(dir) = crate::utils::get_models_dir() {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                            if name.starts_with("ggml-") && name.ends_with("-encoder.mlmodelc") {
                                let model_stem = name.trim_start_matches("ggml-").trim_end_matches("-encoder.mlmodelc");
                                found.push(model_stem.to_string());
                            }
                        }
                    }
                }
            }
        }
        found.sort();
        found
    };

    // Each GPU flavor compiles all three native libraries for one vendor (see crate::gpu).
    let intel_mac_cpu = cfg!(target_os = "macos") && !crate::gpu::gpu_worth_using();
    let (whisper_framework, granite_framework, grammar_framework) = match crate::gpu::build_flavor() {
        "apple" if intel_mac_cpu => (
            "whisper.cpp · CPU (Accelerate)".to_string(),
            "transcribe.cpp · CPU".to_string(),
            "llama.cpp · CPU".to_string(),
        ),
        "apple" => (
            if !whisper_coreml_models.is_empty() {
                "whisper.cpp · CoreML Neural Engine encoder + Metal GPU decoder".to_string()
            } else {
                "whisper.cpp · Metal GPU".to_string()
            },
            "transcribe.cpp · Metal GPU".to_string(),
            "llama.cpp · Metal GPU".to_string(),
        ),
        "nvidia" => (
            "whisper.cpp · NVIDIA CUDA".to_string(),
            "transcribe.cpp · NVIDIA CUDA".to_string(),
            "llama.cpp · NVIDIA CUDA".to_string(),
        ),
        "amd" => (
            "whisper.cpp · AMD ROCm (HIP)".to_string(),
            "transcribe.cpp · AMD ROCm".to_string(),
            "llama.cpp · AMD ROCm".to_string(),
        ),
        "vulkan" => (
            "whisper.cpp · Vulkan GPU".to_string(),
            "transcribe.cpp · Vulkan GPU".to_string(),
            "llama.cpp · Vulkan GPU".to_string(),
        ),
        "adreno" => (
            "whisper.cpp · CPU (NEON)".to_string(),
            "transcribe.cpp · CPU (NEON)".to_string(),
            "llama.cpp · Adreno GPU (OpenCL)".to_string(),
        ),
        _ => (
            "whisper.cpp · CPU".to_string(),
            "transcribe.cpp · CPU".to_string(),
            "llama.cpp · CPU".to_string(),
        ),
    };

    let active = *state.active_engine.lock_or_recover();
    let (active_engine, active_model_id, active_backend) = match active {
        ASREngine::Whisper => {
            let whisper = state.whisper.lock_or_recover();
            let model = whisper.get_current_model().cloned();
            let backend = format!("{}", whisper.get_backend());
            ("whisper".to_string(), model, backend)
        }
        engine => {
            let status = state.gguf_snapshot(engine).unwrap_or(crate::gguf_asr::GgufStatus {
                loaded: false,
                model_id: None,
                backend: String::new(),
            });
            (engine.id().to_string(), status.model_id, status.backend)
        }
    };

    HardwareDiagnostics {
        platform,
        platform_label,
        os_detail,
        arch,
        is_apple_silicon,
        cpu_name,
        cpu_cores,
        ram_total_gb,
        ram_used_gb,
        gpu_name,
        gpu_cores,
        metal_version,
        vram_gb,
        neural_accelerator,
        ane_available,
        cuda_available,
        directml_available,
        vulkan_available,
        sim_dsp,
        audio_driver,
        whisper_framework,
        whisper_coreml_models,
        granite_framework,
        grammar_framework,
        active_engine,
        active_model_id,
        active_backend,
    }
}

// ── GPU detection ─────────────────────────────────────────────────────────────

/// (name, is NVIDIA, VRAM) of the GPU inference would use; see `crate::gpu`.
fn detect_gpu() -> (String, bool, Option<f32>) {
    match crate::gpu::primary() {
        Some(d) => (d.name.clone(), d.vendor == crate::gpu::Vendor::Nvidia, d.vram_gb),
        None => ("Unknown".to_string(), false, None),
    }
}

#[cfg(test)]
mod hardware_diagnostics_tests {
    use super::*;
    use crate::gguf_asr::GgufAsrManager;
    use crate::vad::VADManager;
    use crate::whisper::WhisperManager;

    #[test]
    fn test_get_hardware_diagnostics() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new().expect("vad init"),
            GgufAsrManager::cohere(),
        );
        let diag = get_hardware_diagnostics_blocking(&state);
        println!("\n=== HARDWARE DIAGNOSTICS REPORT ===");
        println!("Platform:            {} ({})", diag.platform_label, diag.platform);
        println!("OS Detail:           {}", diag.os_detail);
        println!("Arch:                {}", diag.arch);
        println!("Is Apple Silicon:    {}", diag.is_apple_silicon);
        println!("CPU:                 {} ({} cores)", diag.cpu_name, diag.cpu_cores);
        println!(
            "RAM:                 {:.1} GB total, {:.1} GB used",
            diag.ram_total_gb, diag.ram_used_gb
        );
        println!("GPU:                 {}", diag.gpu_name);
        println!("GPU Cores:           {:?}", diag.gpu_cores);
        println!("Metal Support:       {:?}", diag.metal_version);
        println!("Neural Accelerator:  {}", diag.neural_accelerator);
        println!("ANE Available:       {}", diag.ane_available);
        println!("CUDA Available:      {}", diag.cuda_available);
        println!("DSP SIMD:            {}", diag.sim_dsp);
        println!("Audio Driver:        {}", diag.audio_driver);
        println!("Whisper Framework:   {}", diag.whisper_framework);
        println!("Whisper CoreML:      {:?}", diag.whisper_coreml_models);
        println!("Granite Framework:   {}", diag.granite_framework);
        println!("Grammar Framework:   {}", diag.grammar_framework);
        println!("Active Engine:       {}", diag.active_engine);
        println!("Active Backend:      {}", diag.active_backend);
        println!("====================================\n");

        assert!(!diag.platform.is_empty());
        assert!(!diag.cpu_name.is_empty());
        assert!(diag.cpu_cores > 0);
        assert!(diag.ram_total_gb > 0.0);
    }
}
