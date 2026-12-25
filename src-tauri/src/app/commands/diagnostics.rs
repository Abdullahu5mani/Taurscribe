//! Platform, system and GPU information for the About tab and diagnostics.
use crate::app::lock::Recover as _;
use crate::app::state::AudioState;
use crate::app::types::ASREngine;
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

const BYTES_PER_GIB: f32 = 1_073_741_824.0;

/// CPU, memory, and GPU figures shared by the system-info and diagnostics builders.
/// When the system can't be read (sysinfo 0.40+ reports that as an error), the CPU
/// is named by architecture and the counts are zero, as on a platform sysinfo
/// doesn't support.
struct SystemSnapshot {
    cpu_name: String,
    cpu_cores: usize,
    ram_total_gb: f32,
    ram_used_gb: f32,
    gpu_name: String,
    cuda_available: bool,
    cuda_backend_available: bool,
    vram_gb: Option<f32>,
}

impl SystemSnapshot {
    fn take() -> Self {
        let (cpu_name, cpu_cores, total_memory, available_memory) = match System::new_all() {
            Ok(mut sys) => {
                sys.refresh_all();
                (
                    cpu_display_name(&sys),
                    sys.cpus().len(),
                    sys.total_memory(),
                    sys.available_memory(),
                )
            }
            Err(e) => {
                log::warn!("[diagnostics] System information unavailable: {e}");
                (format!("{} CPU", std::env::consts::ARCH), 0, 0, 0)
            }
        };
        let (gpu_name, cuda_available, vram_gb) = detect_gpu();
        // CUDA is only usable in the NVIDIA flavor, whatever the hardware.
        let cuda_backend_available = cuda_available && crate::speech::gpu::build_flavor() == "nvidia";
        Self {
            cpu_name,
            cpu_cores,
            ram_total_gb: total_memory as f32 / BYTES_PER_GIB,
            ram_used_gb: total_memory.saturating_sub(available_memory) as f32 / BYTES_PER_GIB,
            gpu_name,
            cuda_available,
            cuda_backend_available,
            vram_gb,
        }
    }
}

fn get_system_info_blocking() -> SystemInfo {
    let snap = SystemSnapshot::take();

    // What this build will actually run speech on, from its GPU flavor.
    let backend_hint = match crate::speech::gpu::build_flavor() {
        "apple" => "Metal",
        "nvidia" if snap.cuda_backend_available => "CUDA",
        "amd" => "ROCm",
        "vulkan" => "Vulkan",
        _ => "CPU",
    }
    .to_string();

    SystemInfo {
        cpu_name: snap.cpu_name,
        cpu_cores: snap.cpu_cores,
        ram_total_gb: snap.ram_total_gb,
        gpu_name: snap.gpu_name,
        cuda_available: snap.cuda_available,
        vram_gb: snap.vram_gb,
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
    } else if snap.cuda_backend_available {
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
        if let Ok(dir) = crate::app::utils::get_models_dir() {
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

    // Each GPU flavor compiles all three native libraries for one vendor (see crate::speech::gpu).
    let intel_mac_cpu = cfg!(target_os = "macos") && !crate::speech::gpu::gpu_worth_using();
    let (whisper_framework, granite_framework, grammar_framework) = match crate::speech::gpu::build_flavor() {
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
            let status = state.whisper_snapshot();
            ("whisper".to_string(), status.model, status.backend)
        }
        engine => {
            let status = state
                .gguf_snapshot(engine)
                .unwrap_or(crate::speech::gguf_asr::GgufStatus {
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
        cpu_name: snap.cpu_name,
        cpu_cores: snap.cpu_cores,
        ram_total_gb: snap.ram_total_gb,
        ram_used_gb: snap.ram_used_gb,
        gpu_name: snap.gpu_name,
        gpu_cores,
        metal_version,
        vram_gb: snap.vram_gb,
        neural_accelerator,
        ane_available,
        cuda_available: snap.cuda_available,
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

/// (name, is NVIDIA, VRAM) of the GPU inference would use; see `crate::speech::gpu`.
fn detect_gpu() -> (String, bool, Option<f32>) {
    match crate::speech::gpu::primary() {
        Some(d) => (
            d.name.clone(),
            d.vendor == crate::speech::gpu::Vendor::Nvidia,
            d.vram_gb,
        ),
        None => ("Unknown".to_string(), false, None),
    }
}

#[cfg(test)]
mod hardware_diagnostics_tests {
    use super::*;
    use crate::speech::gguf_asr::GgufAsrManager;
    use crate::speech::vad::VADManager;
    use crate::speech::whisper::WhisperManager;

    #[test]
    fn test_get_hardware_diagnostics() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new(),
            GgufAsrManager::cohere(),
        );
        let diag = get_hardware_diagnostics_blocking(&state);

        assert_eq!(diag.platform, get_platform());
        assert_eq!(diag.is_apple_silicon, is_apple_silicon());
        assert_eq!(diag.arch, std::env::consts::ARCH);
        assert!(!diag.cpu_name.is_empty());
        assert!(diag.cpu_cores > 0);
        assert!(diag.ram_total_gb > 0.0);
        assert!(!diag.active_engine.is_empty());
    }

    #[test]
    fn hardware_diagnostics_does_not_block_on_busy_whisper_engine() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new(),
            GgufAsrManager::cohere(),
        );
        *state.active_engine.lock().unwrap() = ASREngine::Whisper;
        let expected = state.whisper_snapshot();

        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = {
            let state = state.clone();
            std::thread::spawn(move || {
                let _whisper = state.whisper.lock().unwrap();
                locked_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            })
        };
        locked_rx.recv().unwrap();

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let state_for_diag = state.clone();
        std::thread::spawn(move || {
            let _ = done_tx.send(get_hardware_diagnostics_blocking(&state_for_diag));
        });

        let diag = done_rx
            .recv_timeout(std::time::Duration::from_secs(15))
            .expect("get_hardware_diagnostics_blocking blocked on the Whisper mutex");

        release_tx.send(()).unwrap();
        holder.join().unwrap();

        assert_eq!(diag.active_engine, "whisper");
        assert_eq!(diag.active_model_id, expected.model);
        assert_eq!(diag.active_backend, expected.backend);
    }
}
