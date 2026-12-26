//! Which GPUs this machine has, which GPU build of Taurscribe this is, and which
//! build would be fastest here.
//!
//! Every inference library is compiled for one vendor per build ("flavor"), so
//! each GPU gets its native stack instead of a lowest-common-denominator one:
//!
//! | flavor   | whisper.cpp | transcribe.cpp | llama.cpp | who gets it                     |
//! |----------|-------------|----------------|-----------|---------------------------------|
//! | apple    | Metal (+CoreML encoder) | Metal | Metal | every Mac                      |
//! | vulkan   | Vulkan      | Vulkan         | Vulkan    | every Windows and Linux x64 PC  |
//! | adreno   | CPU         | CPU            | OpenCL    | Snapdragon (Windows / Linux)    |
//! | cpu      | CPU         | CPU            | CPU       | no usable GPU                   |
//! | nvidia   | CUDA        | CUDA           | CUDA      | own builds only                 |
//! | amd      | HIP (ROCm)  | ROCm           | ROCm      | own builds only, Linux          |
//!
//! Why AMD on Windows gets Vulkan: whisper-rs cannot build HIP on Windows, and
//! whisper.cpp and transcribe.cpp link ggml statically into one binary, so they
//! must share a backend. AMD's own Vulkan driver is the fastest path both have
//! there, without shipping ~1 GB of rocBLAS. Intel is Vulkan for the same reason:
//! only whisper.cpp has SYCL.
//!
//! NVIDIA gets Vulkan too. CUDA was faster on an RTX 5070 (an 11 s dictation:
//! Whisper turbo 0.15 s against 0.35, the others within 0.04 s), but the one
//! installer is far smaller without cuBLAS (490 MB). `gpu-nvidia` and `gpu-amd` still build. With
//! `gpu-nvidia,gpu-vulkan` both are choices in Settings → Models (`compute_devices`)
//! and CUDA is the default ("auto": ggml lists it first).
//!
//! ONNX Runtime (CAM++ voiceprints) uses CoreML on Apple Silicon; elsewhere its
//! tiny model runs on the CPU (DirectML fails it for many input lengths).

use crate::app::lock::RecoverRw as _;
use serde::Serialize;

#[cfg(all(feature = "gpu-amd", windows))]
compile_error!("gpu-amd is Linux-only (whisper-rs cannot build HIP on Windows); build AMD on Windows with gpu-vulkan");
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Apple,
    Qualcomm,
    Other,
}

#[derive(Debug, Clone, Serialize)]
pub struct GpuDevice {
    pub name: String,
    pub vendor: Vendor,
    /// A separate card (or Apple Silicon's GPU), as opposed to a weak integrated one.
    pub discrete: bool,
    pub vram_gb: Option<f32>,
}

/// The GPU flavor this binary was built as.
pub const fn build_flavor() -> &'static str {
    if cfg!(target_os = "macos") {
        "apple"
    } else if cfg!(feature = "gpu-nvidia") {
        "nvidia"
    } else if cfg!(feature = "gpu-amd") {
        "amd"
    } else if cfg!(feature = "gpu-vulkan") {
        "vulkan"
    } else if cfg!(feature = "gpu-adreno") {
        "adreno"
    } else {
        "cpu"
    }
}

/// True when this build's whisper.cpp has a GPU backend.
pub const fn whisper_gpu_compiled() -> bool {
    cfg!(target_os = "macos") || cfg!(any(feature = "gpu-nvidia", feature = "gpu-amd", feature = "gpu-vulkan"))
}

/// Human-readable name of a flavor, for the UI.
pub fn flavor_label(flavor: &str) -> &'static str {
    match flavor {
        "apple" => "Apple (Metal)",
        "nvidia" => "NVIDIA (CUDA)",
        "amd" => "AMD (ROCm)",
        "vulkan" => "Vulkan (NVIDIA, AMD and Intel)",
        "adreno" => "Snapdragon (OpenCL)",
        _ => "CPU",
    }
}

fn vendor_from_name(name: &str) -> Vendor {
    let n = name.to_lowercase();
    if n.contains("nvidia") || n.contains("geforce") || n.contains("quadro") || n.contains("rtx") || n.contains("tesla")
    {
        Vendor::Nvidia
    } else if n.contains("amd") || n.contains("radeon") || n.contains("ati ") || n.starts_with("ati") {
        Vendor::Amd
    } else if n.contains("intel") || n.contains("arc ") || n.contains("iris") || n.contains("uhd graphics") {
        Vendor::Intel
    } else if n.contains("apple") {
        Vendor::Apple
    } else if n.contains("qualcomm") || n.contains("adreno") || n.contains("snapdragon") {
        Vendor::Qualcomm
    } else {
        Vendor::Other
    }
}

/// Intel graphics are integrated except the Arc cards, whose names carry an
/// A- or B-series model ("Arc(TM) A770", "Arc B580"). Integrated Arc is just
/// "Arc(TM) Graphics" or a V-series part like "Arc 140V".
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn intel_is_discrete(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("arc")
        && n.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| {
            let b = t.as_bytes();
            b.len() == 4 && (b[0] == b'a' || b[0] == b'b') && b[1..].iter().all(u8::is_ascii_digit)
        })
}

/// All GPUs, detected once per process (detection shells out on some platforms).
pub fn devices() -> &'static [GpuDevice] {
    static DEVICES: OnceLock<Vec<GpuDevice>> = OnceLock::new();
    DEVICES.get_or_init(detect)
}

/// The GPU inference should run on: the strongest discrete one, else any.
pub fn primary() -> Option<&'static GpuDevice> {
    let rank = |d: &GpuDevice| {
        let v = match d.vendor {
            Vendor::Nvidia => 5,
            Vendor::Apple => 5,
            Vendor::Amd => 4,
            Vendor::Intel => 3,
            Vendor::Qualcomm => 2,
            Vendor::Other => 1,
        };
        (d.discrete as u8, v, (d.vram_gb.unwrap_or(0.0) * 10.0) as i64)
    };
    devices().iter().max_by_key(|d| rank(d))
}

/// The released build for this machine.
pub fn recommended_flavor() -> &'static str {
    if cfg!(target_os = "macos") {
        return "apple";
    }
    let Some(gpu) = primary() else { return "cpu" };
    let arm = cfg!(target_arch = "aarch64");
    match gpu.vendor {
        // The one x64 build runs every card on Vulkan: a little slower than CUDA, without its 500 MB.
        Vendor::Nvidia | Vendor::Amd | Vendor::Intel if !arm => "vulkan",
        Vendor::Qualcomm => "adreno",
        Vendor::Other if !arm && gpu.discrete => "vulkan",
        _ => "cpu",
    }
}

/// Whether another build would be faster than this one. The NVIDIA build with
/// Vulkan in it already runs AMD and Intel graphics.
fn better_build(flavor: &str, has_vulkan: bool, recommended: &str) -> bool {
    let covered = recommended == flavor || (recommended == "vulkan" && has_vulkan);
    !covered && recommended != "cpu"
}

/// False when engines should not try the GPU: the GPU would be slower than the
/// CPU (an Intel Mac with only integrated graphics), or this build's GPU isn't
/// in the machine (a CUDA build on a PC without NVIDIA). ggml would fall back
/// to the CPU anyway, but the app would report the GPU backend as active.
pub fn gpu_worth_using() -> bool {
    // Nothing to probe where the answer can't depend on the hardware (Apple
    // Silicon always has its GPU; a CPU build has no GPU backend): detection
    // shells out, and this runs while an engine lock is held.
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) || build_flavor() == "cpu" {
        return true;
    }
    worth_using(build_flavor(), devices())
}

fn worth_using(flavor: &str, devs: &[GpuDevice]) -> bool {
    // The one Windows / Linux x64 build has CUDA and Vulkan: a PC without an
    // NVIDIA card still runs on its AMD or Intel graphics.
    worth_using_with(flavor, cfg!(feature = "gpu-vulkan"), devs)
}

fn worth_using_with(flavor: &str, has_vulkan: bool, devs: &[GpuDevice]) -> bool {
    if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        return devs.iter().any(|d| d.discrete);
    }
    // Detection found nothing at all: trust the build rather than a failed probe.
    if devs.is_empty() {
        return true;
    }
    let has = |v: Vendor| devs.iter().any(|d| d.vendor == v);
    // Any real GPU has a Vulkan driver; an unknown integrated adapter is
    // usually a VM's display device.
    let vulkan = || devs.iter().any(|d| d.vendor != Vendor::Other || d.discrete);
    match flavor {
        "nvidia" => has(Vendor::Nvidia) || (has_vulkan && vulkan()),
        "amd" => has(Vendor::Amd),
        "adreno" => has(Vendor::Qualcomm),
        "vulkan" => vulkan(),
        _ => true,
    }
}

// ── detection ────────────────────────────────────────────────────────────────

fn detect() -> Vec<GpuDevice> {
    let mut out = platform_devices();
    // nvidia-smi knows the VRAM, which the OS listings often don't.
    if let Some(smi) = nvidia_smi() {
        merge_nvidia_smi(&mut out, smi);
    }
    out
}

/// Gives each nvidia-smi row's VRAM to the listed NVIDIA GPU of that name, then
/// the other rows to the remaining ones in order (lspci names never match
/// nvidia-smi's). Rows beyond the listed NVIDIA GPUs are GPUs the OS missed.
fn merge_nvidia_smi(out: &mut Vec<GpuDevice>, smi: Vec<(String, f32)>) {
    let rows = smi.len();
    let open = |d: &GpuDevice| d.vendor == Vendor::Nvidia && d.vram_gb.is_none();
    let mut unmatched = Vec::new();
    for (name, vram) in smi {
        match out.iter().position(|d| open(d) && d.name == name) {
            Some(at) => out[at].vram_gb = Some(vram),
            None => unmatched.push((name, vram)),
        }
    }
    for (name, vram) in unmatched {
        if let Some(at) = out.iter().position(open) {
            out[at].vram_gb = Some(vram);
        } else if out.iter().filter(|d| d.vendor == Vendor::Nvidia).count() < rows {
            out.push(GpuDevice {
                name,
                vendor: Vendor::Nvidia,
                discrete: true,
                vram_gb: Some(vram),
            });
        }
    }
}

fn quiet(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

fn nvidia_smi() -> Option<Vec<(String, f32)>> {
    let out = quiet(
        std::process::Command::new("nvidia-smi")
            .args(["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"]),
    )
    .output()
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let list: Vec<(String, f32)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let (name, mb) = l.split_once(',')?;
            Some((name.trim().to_string(), mb.trim().parse::<f32>().ok()? / 1024.0))
        })
        .collect();
    (!list.is_empty()).then_some(list)
}

#[cfg(target_os = "macos")]
fn platform_devices() -> Vec<GpuDevice> {
    let Ok(out) = std::process::Command::new("system_profiler")
        .args(["SPDisplaysDataType", "-json"])
        .output()
    else {
        return Vec::new();
    };
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    v["SPDisplaysDataType"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|g| {
            let name = g["sppci_model"].as_str().unwrap_or("GPU").to_string();
            let vendor = if cfg!(target_arch = "aarch64") {
                Vendor::Apple
            } else {
                vendor_from_name(&name)
            };
            // Apple Silicon's GPU counts as "discrete": it is the fast path there.
            let discrete = cfg!(target_arch = "aarch64")
                || g["sppci_bus"].as_str() == Some("spdisplays_pcie_device")
                || vendor == Vendor::Amd;
            let vram_gb = g["spdisplays_vram"]
                .as_str()
                .or(g["_spdisplays_vram"].as_str())
                .and_then(parse_vram_gb);
            GpuDevice {
                name,
                vendor,
                discrete,
                vram_gb,
            }
        })
        .collect()
}

/// system_profiler gives "1536 MB" for some GPUs and "8 GB" for others.
#[cfg(any(target_os = "macos", test))]
fn parse_vram_gb(text: &str) -> Option<f32> {
    let mut parts = text.split_whitespace();
    let value = parts.next()?.parse::<f32>().ok()?;
    match parts.next() {
        Some(unit) if unit.eq_ignore_ascii_case("GB") => Some(value),
        _ => Some(value / 1024.0),
    }
}

#[cfg(windows)]
fn platform_devices() -> Vec<GpuDevice> {
    // wmic is gone from recent Windows 11 builds; CIM works everywhere.
    let Ok(out) = quiet(std::process::Command::new("powershell").args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "Get-CimInstance Win32_VideoController | Select-Object Name,AdapterCompatibility | ConvertTo-Json -Compress",
    ]))
    .output() else {
        return Vec::new();
    };
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let items = match v {
        serde_json::Value::Array(a) => a,
        serde_json::Value::Object(_) => vec![v],
        _ => Vec::new(),
    };
    items
        .iter()
        .filter_map(|g| {
            let name = g["Name"].as_str()?.trim().to_string();
            if name.to_lowercase().contains("basic display") || name.to_lowercase().contains("remote") {
                return None;
            }
            let vendor = match vendor_from_name(&name) {
                Vendor::Other => vendor_from_name(g["AdapterCompatibility"].as_str().unwrap_or("")),
                v => v,
            };
            let discrete = match vendor {
                Vendor::Nvidia => true,
                // "AMD Radeon(TM) Graphics" / "Radeon 780M" are APUs; cards carry an RX/Pro model.
                Vendor::Amd => {
                    let n = name.to_lowercase();
                    n.contains(" rx ") || n.contains("rx ") || n.contains("pro w") || n.contains("radeon vii")
                }
                Vendor::Intel => intel_is_discrete(&name),
                _ => false,
            };
            Some(GpuDevice {
                name,
                vendor,
                discrete,
                vram_gb: None,
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn platform_devices() -> Vec<GpuDevice> {
    // PCI vendor ids from sysfs; names from lspci when it is installed.
    let names: Vec<String> = std::process::Command::new("lspci")
        .output()
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| {
                    let l = l.to_lowercase();
                    l.contains("vga") || l.contains("3d controller") || l.contains("display controller")
                })
                .filter_map(|l| l.splitn(3, ':').nth(2).map(|s| s.trim().to_string()))
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/sys/class/drm") else {
        return out;
    };
    let mut seen = std::collections::HashSet::new();
    for e in dir.flatten() {
        let fname = e.file_name().to_string_lossy().to_string();
        if !fname.starts_with("card") || fname.contains('-') {
            continue;
        }
        let dev = e.path().join("device");
        let Ok(canon) = std::fs::canonicalize(&dev) else {
            continue;
        };
        if !seen.insert(canon) {
            continue;
        }
        let id = std::fs::read_to_string(dev.join("vendor")).unwrap_or_default();
        let vendor = match id.trim() {
            "0x10de" => Vendor::Nvidia,
            "0x1002" => Vendor::Amd,
            "0x8086" => Vendor::Intel,
            "0x5143" => Vendor::Qualcomm,
            _ => Vendor::Other,
        };
        let name = names
            .iter()
            .find(|n| vendor_from_name(n) == vendor)
            .cloned()
            .unwrap_or_else(|| format!("{vendor:?} GPU"));
        // amdgpu reports dedicated VRAM; APUs only have a small carve-out.
        let vram_gb = std::fs::read_to_string(dev.join("mem_info_vram_total"))
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .map(|b| (b / 1_073_741_824.0) as f32);
        let discrete = match vendor {
            Vendor::Nvidia => true,
            Vendor::Amd => vram_gb.is_some_and(|g| g >= 2.0),
            Vendor::Intel => intel_is_discrete(&name),
            _ => false,
        };
        out.push(GpuDevice {
            name,
            vendor,
            discrete,
            vram_gb,
        });
    }
    out
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn platform_devices() -> Vec<GpuDevice> {
    Vec::new()
}

// ── device choice ────────────────────────────────────────────────────────────
//
// whisper.cpp and transcribe.cpp share one statically linked ggml, so one
// device registry serves both. A device is named "<backend>:<description>"
// (e.g. "vulkan:AMD Radeon(TM) Graphics"): registry indices are not stable
// across runs, names are. llama.cpp has its own registry (DLLs); it is matched
// by the same name.

/// A device the speech engines can run on, or an NPU they can't use yet.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ComputeDevice {
    /// "auto", "cpu", or "<backend>:<description>"; what Settings stores.
    pub id: String,
    pub name: String,
    /// "CUDA", "Vulkan", "Metal", "ROCm", "CPU" or "NPU".
    pub backend: String,
    /// "gpu", "igpu", "cpu" or "npu".
    pub kind: &'static str,
    pub memory_gb: Option<f32>,
    /// False for hardware no engine in this build can run on.
    pub usable: bool,
    pub note: Option<String>,
}

pub const AUTO_DEVICE: &str = "auto";
pub const CPU_DEVICE: &str = "cpu";
/// Settings key of the chosen device.
pub const DEVICE_SETTING: &str = "compute_device";

fn backend_label(kind: &str) -> String {
    match kind {
        "cuda" => "CUDA".into(),
        "vulkan" => "Vulkan".into(),
        "metal" => "Metal".into(),
        "rocm" => "ROCm".into(),
        "sycl" => "SYCL".into(),
        other => other.to_uppercase(),
    }
}

fn device_id(kind: &str, description: &str) -> String {
    format!("{}:{}", kind.to_lowercase(), description.trim())
}

/// GPUs in ggml's registry, in registry order (whisper.cpp's `gpu_device`
/// counts in this order).
fn registry_gpus() -> Vec<transcribe_cpp::Device> {
    use transcribe_cpp::DeviceType;
    transcribe_cpp::devices()
        .into_iter()
        .filter(|d| matches!(d.device_type, DeviceType::Gpu | DeviceType::Igpu))
        .collect()
}

/// GPUs best first: separate cards before integrated ones, otherwise in
/// registry order. The first is what "auto" runs on. ggml's Vulkan backend
/// lists integrated GPUs too, in the driver's order, which can put an APU
/// ahead of the Radeon card in the same PC.
fn ranked_gpus() -> Vec<transcribe_cpp::Device> {
    let mut gpus = registry_gpus();
    gpus.sort_by_key(|d| {
        let integrated = d.device_type == transcribe_cpp::DeviceType::Igpu;
        (integrated, d.kind.eq_ignore_ascii_case("vulkan"))
    });
    gpus
}

/// Lets the app run on a PC with no Vulkan driver. vulkan-1.dll is loaded only
/// when first called, and calling it when it's missing would end the app, so
/// ggml is told to leave Vulkan alone. Runs before anything uses ggml.
pub fn skip_missing_vulkan() {
    #[cfg(all(windows, target_env = "msvc", feature = "gpu-vulkan"))]
    {
        extern "C" {
            // ggml reads the C runtime's copy of the environment, which
            // `std::env::set_var` doesn't change.
            fn _putenv_s(name: *const std::ffi::c_char, value: *const std::ffi::c_char) -> i32;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn LoadLibraryExW(name: *const u16, file: *mut std::ffi::c_void, flags: u32) -> *mut std::ffi::c_void;
        }
        const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
        let name: Vec<u16> = "vulkan-1.dll\0".encode_utf16().collect();
        // SAFETY: both strings are NUL-terminated and outlive the calls.
        unsafe {
            if LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32).is_null() {
                _putenv_s(c"GGML_DISABLE_VULKAN".as_ptr(), c"1".as_ptr());
            }
        }
    }
}

/// The oldest NVIDIA generation this build has CUDA code for (61 = GTX 10
/// series), from `CMAKE_CUDA_ARCHITECTURES` (build.rs). None: ggml's own list.
fn oldest_cuda_card() -> Option<u32> {
    option_env!("TAURSCRIBE_CUDA_FLOOR")?.parse().ok()
}

/// Keeps CUDA off cards older than this build has code for: ggml ends the app
/// at the first load there ("no kernel image is available"), so it would crash
/// at every start. A hidden card still runs through Vulkan. Runs before
/// anything uses CUDA, which reads the variable once.
pub fn hide_old_nvidia_cards() {
    if !cfg!(feature = "gpu-nvidia") || std::env::var_os("CUDA_VISIBLE_DEVICES").is_some() {
        return;
    }
    let Some(floor) = oldest_cuda_card() else { return };
    #[cfg(any(windows, target_os = "linux"))]
    if let Some(visible) = nvml::cards().and_then(|cards| cuda_cards_to_use(&cards, floor)) {
        log::warn!(
            "[GPU] An NVIDIA card here is older than this build's CUDA code ({floor}); it runs on Vulkan instead"
        );
        std::env::set_var("CUDA_VISIBLE_DEVICES", visible);
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = floor;
}

/// `CUDA_VISIBLE_DEVICES` leaving out cards below `floor`, given each card's
/// (uuid, generation). None when every card is new enough.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn cuda_cards_to_use(cards: &[(String, u32)], floor: u32) -> Option<String> {
    let new: Vec<&str> = cards
        .iter()
        .filter(|(_, generation)| *generation >= floor)
        .map(|(uuid, _)| uuid.as_str())
        .collect();
    match new.len() {
        n if n == cards.len() => None,
        0 => Some("-1".into()),
        _ => Some(new.join(",")),
    }
}

/// NVIDIA's management library, part of the driver. Unlike CUDA it can be asked
/// about a card without fixing which cards CUDA may use.
#[cfg(any(windows, target_os = "linux"))]
mod nvml {
    use std::ffi::{c_char, c_int, c_uint, c_void, CStr};

    type Card = *mut c_void;

    /// Every NVIDIA card as (uuid, CUDA generation, e.g. 89). None without a driver.
    pub fn cards() -> Option<Vec<(String, u32)>> {
        // SAFETY: NVIDIA's documented C signatures; every pointer outlives its call.
        unsafe {
            #[cfg(windows)]
            let lib: libloading::Library =
                libloading::os::windows::Library::load_with_flags("nvml.dll", 0x800 /* System32 only */)
                    .ok()?
                    .into();
            #[cfg(not(windows))]
            let lib = libloading::Library::new("libnvidia-ml.so.1").ok()?;
            let init = lib.get::<unsafe extern "C" fn() -> c_int>(b"nvmlInit_v2\0").ok()?;
            let shutdown = lib.get::<unsafe extern "C" fn() -> c_int>(b"nvmlShutdown\0").ok()?;
            let count = lib
                .get::<unsafe extern "C" fn(*mut c_uint) -> c_int>(b"nvmlDeviceGetCount_v2\0")
                .ok()?;
            let card_at = lib
                .get::<unsafe extern "C" fn(c_uint, *mut Card) -> c_int>(b"nvmlDeviceGetHandleByIndex_v2\0")
                .ok()?;
            let uuid_of = lib
                .get::<unsafe extern "C" fn(Card, *mut c_char, c_uint) -> c_int>(b"nvmlDeviceGetUUID\0")
                .ok()?;
            let generation_of = lib
                .get::<unsafe extern "C" fn(Card, *mut c_int, *mut c_int) -> c_int>(
                    b"nvmlDeviceGetCudaComputeCapability\0",
                )
                .ok()?;
            if init() != 0 {
                return None;
            }
            let read = || {
                let mut total = 0;
                if count(&mut total) != 0 {
                    return None;
                }
                (0..total)
                    .map(|i| {
                        let (mut card, mut major, mut minor) = (std::ptr::null_mut(), 0, 0);
                        let mut uuid = [0 as c_char; 96];
                        let ok = card_at(i, &mut card) == 0
                            && uuid_of(card, uuid.as_mut_ptr(), uuid.len() as c_uint) == 0
                            && generation_of(card, &mut major, &mut minor) == 0;
                        ok.then(|| {
                            let uuid = CStr::from_ptr(uuid.as_ptr()).to_string_lossy().into_owned();
                            (uuid, (major * 10 + minor) as u32)
                        })
                    })
                    .collect::<Option<Vec<_>>>()
            };
            let cards = read();
            shutdown();
            cards
        }
    }
}

#[cfg(test)]
mod old_nvidia_tests {
    use super::cuda_cards_to_use;

    #[test]
    fn cards_older_than_the_build_are_kept_from_cuda() {
        let card = |uuid: &str, generation| (uuid.to_string(), generation);
        let gtx_980 = card("GPU-old", 52);
        let rtx_4070 = card("GPU-new", 89);
        assert_eq!(cuda_cards_to_use(std::slice::from_ref(&rtx_4070), 61), None);
        assert_eq!(cuda_cards_to_use(&[card("GPU-1080", 61)], 61), None);
        assert_eq!(
            cuda_cards_to_use(std::slice::from_ref(&gtx_980), 61).as_deref(),
            Some("-1")
        );
        assert_eq!(cuda_cards_to_use(&[gtx_980, rtx_4070], 61).as_deref(), Some("GPU-new"));
        assert_eq!(cuda_cards_to_use(&[], 61), None);
    }

    /// On a PC with an NVIDIA driver, what NVIDIA reports makes sense.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn nvml_reads_each_cards_generation() {
        for (uuid, generation) in super::nvml::cards().unwrap_or_default() {
            assert!(uuid.starts_with("GPU-"), "{uuid}");
            assert!((20..400).contains(&generation), "{generation}");
        }
    }
}

/// Every device the user can pick: GPUs best first, then the CPU, then NPUs.
pub fn compute_devices() -> Vec<ComputeDevice> {
    let mut out: Vec<ComputeDevice> = if gpu_worth_using() {
        ranked_gpus()
            .into_iter()
            .map(|d| ComputeDevice {
                id: device_id(&d.kind, &d.description),
                name: d.description.trim().to_string(),
                backend: backend_label(&d.kind),
                kind: if d.device_type == transcribe_cpp::DeviceType::Igpu {
                    "igpu"
                } else {
                    "gpu"
                },
                memory_gb: (d.memory_total > 0).then(|| d.memory_total as f32 / 1_073_741_824.0),
                usable: true,
                note: None,
            })
            .collect()
    } else {
        Vec::new()
    };
    out.push(ComputeDevice {
        id: CPU_DEVICE.into(),
        name: "CPU".into(),
        backend: "CPU".into(),
        kind: "cpu",
        memory_gb: None,
        usable: true,
        note: None,
    });
    out.extend(npus().into_iter().map(|name| ComputeDevice {
        id: format!("npu:{name}"),
        name,
        backend: "NPU".into(),
        kind: "npu",
        memory_gb: None,
        usable: false,
        note: Some(NPU_NOTE.into()),
    }));
    out
}

const NPU_NOTE: &str = "Whisper, Granite, Cohere and FlowScribe run on ggml, which has no backend for this NPU yet";

/// The saved choice: "auto", "cpu" or a device id.
static PREFERRED: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

pub fn preferred_device() -> String {
    PREFERRED
        .read_or_recover()
        .clone()
        .unwrap_or_else(|| AUTO_DEVICE.into())
}

pub fn set_preferred_device(id: &str) {
    *PREFERRED.write_or_recover() = Some(id.to_string());
}

/// Reads the saved choice from settings.json; called once at startup.
pub fn load_preferred_device() {
    let saved =
        crate::app::settings_file::read_settings().and_then(|v| v.get(DEVICE_SETTING)?.as_str().map(str::to_string));
    if let Some(id) = saved {
        set_preferred_device(&id);
    }
}

/// What an engine should load on. `force_cpu` is the engine's own GPU/CPU
/// switch (file jobs and the LLM pass it); otherwise the saved device applies.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Cpu,
    /// The best GPU (ggml's first).
    Auto,
    Gpu(String),
}

impl Target {
    pub fn resolve(force_cpu: bool) -> Self {
        Self::resolve_for(force_cpu, None)
    }

    /// Resolve one model's device without changing the speech device preference.
    pub fn resolve_for(force_cpu: bool, device_id: Option<&str>) -> Self {
        if force_cpu || !gpu_worth_using() {
            return Target::Cpu;
        }
        Self::from_id(device_id.unwrap_or(&preferred_device()))
    }

    fn from_id(id: &str) -> Self {
        match id {
            CPU_DEVICE => Target::Cpu,
            AUTO_DEVICE | "" => Target::Auto,
            other => Target::Gpu(other.to_string()),
        }
    }

    /// The id stored with a loaded model, so a reload is skipped only when
    /// the device would not change.
    pub fn key(&self) -> String {
        match self {
            Target::Cpu => CPU_DEVICE.into(),
            Target::Auto => AUTO_DEVICE.into(),
            Target::Gpu(id) => id.clone(),
        }
    }

    pub fn effective_key(&self) -> String {
        self.gpu_id().unwrap_or_else(|| CPU_DEVICE.into())
    }

    /// The id of the GPU this target runs on: the chosen one if present,
    /// else the best one. None on the CPU or without a GPU.
    fn gpu_id(&self) -> Option<String> {
        let best = || ranked_gpus().first().map(|d| device_id(&d.kind, &d.description));
        match self {
            Target::Cpu => None,
            Target::Auto => best(),
            Target::Gpu(id) => {
                let present: Vec<String> = registry_gpus()
                    .iter()
                    .map(|d| device_id(&d.kind, &d.description))
                    .collect();
                present_or_same_card(id, &present).or_else(|| {
                    // An eGPU unplugged or a driver gone since it was chosen.
                    log::info!("[GPU] Chosen device '{id}' not found; using the best GPU");
                    best()
                })
            }
        }
    }

    /// The registry device to load transcribe.cpp models on.
    pub fn transcribe_device(&self) -> Option<transcribe_cpp::Device> {
        let id = self.gpu_id()?;
        registry_gpus()
            .into_iter()
            .find(|d| device_id(&d.kind, &d.description) == id)
    }

    /// whisper.cpp's `gpu_device`: the position among GPUs in the registry.
    pub fn whisper_gpu_index(&self) -> i32 {
        let Some(id) = self.gpu_id() else { return 0 };
        registry_gpus()
            .iter()
            .position(|d| device_id(&d.kind, &d.description) == id)
            .map_or(0, |i| i as i32)
    }

    /// (free, total) memory of this GPU now, if it has its own (a separate card).
    pub fn card_memory(&self) -> Option<(u64, u64)> {
        let device = self.transcribe_device()?;
        (device.device_type == transcribe_cpp::DeviceType::Gpu && device.memory_total > 0)
            .then_some((device.memory_free, device.memory_total))
    }

    /// Whether models here stay out of the computer's RAM. The processor and
    /// integrated graphics both keep them in it.
    pub fn has_own_memory(&self) -> bool {
        *self != Target::Cpu
            && self
                .transcribe_device()
                .is_none_or(|d| d.device_type != transcribe_cpp::DeviceType::Igpu)
    }

    /// llama.cpp's `main_gpu` for this device, if llama.cpp can use it.
    pub fn llama_main_gpu(&self) -> Option<i32> {
        let id = self.gpu_id()?;
        let devices: Vec<(usize, String)> = crate::speech::llama_devices::gpus()
            .into_iter()
            .enumerate()
            .map(|(i, d)| (i, device_id(&llama_backend_kind(&d.backend), &d.description)))
            .collect();
        match_llama_device(&id, &devices).and_then(|i| i32::try_from(i).ok())
    }
}

/// The chosen device, or the same card through another driver: one chosen as
/// CUDA in an earlier version is offered as Vulkan now.
fn present_or_same_card(id: &str, present: &[String]) -> Option<String> {
    let card = |id: &str| id.split_once(':').map_or(id, |(_, name)| name).to_string();
    present
        .iter()
        .find(|p| *p == id)
        .or_else(|| present.iter().find(|p| card(p) == card(id)))
        .cloned()
}

/// llama.cpp names some backends differently from transcribe.cpp ("MTL" for
/// Metal, "HIP" for ROCm); map them to transcribe.cpp's kind so ids compare.
fn llama_backend_kind(backend: &str) -> String {
    match backend.to_lowercase().as_str() {
        "mtl" => "metal".into(),
        "hip" => "rocm".into(),
        other => other.into(),
    }
}

/// Index of the llama.cpp device whose id (`<kind>:<description>`) is `id`.
/// Falls back to the description alone when exactly one device has it, so a
/// backend named differently in a future llama.cpp still matches.
fn match_llama_device(id: &str, devices: &[(usize, String)]) -> Option<usize> {
    if let Some((index, _)) = devices.iter().find(|(_, d)| d == id) {
        return Some(*index);
    }
    let description = id.split_once(':').map_or(id, |(_, d)| d);
    let mut same_name = devices
        .iter()
        .filter(|(_, d)| d.split_once(':').map_or(d.as_str(), |(_, x)| x) == description);
    match (same_name.next(), same_name.next()) {
        (Some((index, _)), None) => Some(*index),
        _ => None,
    }
}

#[cfg(test)]
mod llama_device_tests {
    use super::*;

    #[test]
    fn llama_backend_names_match_transcribe_ids() {
        // On Apple Silicon llama.cpp reports "MTL"; transcribe.cpp "metal".
        let devices = vec![(0, device_id(&llama_backend_kind("MTL"), "Apple M4"))];
        assert_eq!(match_llama_device("metal:Apple M4", &devices), Some(0));
        let devices = vec![(1, device_id(&llama_backend_kind("HIP"), "Radeon RX 7900"))];
        assert_eq!(match_llama_device("rocm:Radeon RX 7900", &devices), Some(1));
    }

    #[test]
    fn description_fallback_needs_a_unique_match() {
        let devices = vec![(0, "newname:GPU A".to_string()), (1, "cuda:GPU B".to_string())];
        assert_eq!(match_llama_device("vulkan:GPU A", &devices), Some(0));
        let twins = vec![(0, "x:Same".to_string()), (1, "y:Same".to_string())];
        assert_eq!(match_llama_device("vulkan:Same", &twins), None);
    }
}

// NPUs, from the OS. None of the engines can use them; they are listed so the
// choice is visible rather than silently missing. (Apple's Neural Engine is not
// listed: Core ML already uses it for the Whisper encoder when the .mlmodelc
// companion is downloaded.)
#[cfg(windows)]
fn npus() -> Vec<String> {
    let Ok(out) = quiet(std::process::Command::new("powershell").args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "Get-PnpDevice -Class ComputeAccelerator -PresentOnly -ErrorAction SilentlyContinue | Select-Object -ExpandProperty FriendlyName",
    ]))
    .output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(target_os = "linux")]
fn npus() -> Vec<String> {
    // amdxdna (AMD Ryzen AI), intel_vpu (Intel AI Boost), qaic …
    let Ok(dir) = std::fs::read_dir("/sys/class/accel") else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| {
            let driver = std::fs::read_link(e.path().join("device/driver")).ok()?;
            let driver = driver.file_name()?.to_string_lossy().to_string();
            Some(match driver.as_str() {
                "amdxdna" => "AMD Ryzen AI NPU".to_string(),
                "intel_vpu" => "Intel AI Boost NPU".to_string(),
                other => format!("NPU ({other})"),
            })
        })
        .collect()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn npus() -> Vec<String> {
    Vec::new()
}

// ── Tauri command ────────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct GpuReport {
    pub devices: Vec<GpuDevice>,
    pub primary: Option<GpuDevice>,
    pub build_flavor: &'static str,
    pub build_label: &'static str,
    pub recommended_flavor: &'static str,
    pub recommended_label: &'static str,
    /// True when another build would be faster on this machine.
    pub better_build_available: bool,
    /// Devices to choose from (see `compute_devices`).
    pub compute_devices: Vec<ComputeDevice>,
    /// The saved choice: "auto", "cpu" or a device id.
    pub preferred_device: String,
}

pub fn report() -> GpuReport {
    let rec = recommended_flavor();
    GpuReport {
        devices: devices().to_vec(),
        primary: primary().cloned(),
        build_flavor: build_flavor(),
        build_label: flavor_label(build_flavor()),
        recommended_flavor: rec,
        recommended_label: flavor_label(rec),
        better_build_available: better_build(build_flavor(), cfg!(feature = "gpu-vulkan"), rec),
        compute_devices: compute_devices(),
        preferred_device: preferred_device(),
    }
}

/// Saves the device choice for the next model load (the frontend reloads the
/// model and persists the setting itself).
#[tauri::command]
pub fn set_compute_device(id: String) {
    log::info!("[GPU] Compute device set to '{id}'");
    set_preferred_device(&id);
}

#[tauri::command]
pub async fn get_gpu_report() -> Result<GpuReport, String> {
    tauri::async_runtime::spawn_blocking(report)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(vendor: Vendor, discrete: bool) -> GpuDevice {
        GpuDevice {
            name: String::new(),
            vendor,
            discrete,
            vram_gb: None,
        }
    }

    #[test]
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    fn gpu_only_used_when_the_builds_vendor_is_present() {
        let vm = [dev(Vendor::Other, false)];
        assert!(!worth_using("nvidia", &vm));
        assert!(!worth_using("amd", &vm));
        assert!(!worth_using("vulkan", &vm));
        assert!(worth_using("cpu", &vm));
        assert!(worth_using(
            "nvidia",
            &[dev(Vendor::Intel, false), dev(Vendor::Nvidia, true)]
        ));
        assert!(!worth_using_with("nvidia", false, &[dev(Vendor::Amd, true)]));
        // The combined build uses AMD or Intel graphics through Vulkan.
        assert!(worth_using_with("nvidia", true, &[dev(Vendor::Amd, true)]));
        assert!(worth_using_with("nvidia", true, &[dev(Vendor::Intel, false)]));
        assert!(!worth_using_with("nvidia", true, &vm));
        assert!(worth_using("vulkan", &[dev(Vendor::Intel, false)]));
        assert!(worth_using("adreno", &[dev(Vendor::Qualcomm, false)]));
        // A failed probe must not switch the GPU off.
        assert!(worth_using("nvidia", &[]));
    }

    #[test]
    fn vendors_from_names() {
        assert_eq!(vendor_from_name("NVIDIA GeForce RTX 4070"), Vendor::Nvidia);
        assert_eq!(vendor_from_name("AMD Radeon RX 7800 XT"), Vendor::Amd);
        assert_eq!(vendor_from_name("Intel(R) Arc(TM) A770 Graphics"), Vendor::Intel);
        assert_eq!(vendor_from_name("Intel(R) UHD Graphics 630"), Vendor::Intel);
        assert_eq!(vendor_from_name("Qualcomm(R) Adreno(TM) X1-85 GPU"), Vendor::Qualcomm);
        assert_eq!(vendor_from_name("Apple M4"), Vendor::Apple);
    }

    #[test]
    fn mac_vram_is_read_in_megabytes_or_gigabytes() {
        assert_eq!(parse_vram_gb("1536 MB"), Some(1.5));
        assert_eq!(parse_vram_gb("8 GB"), Some(8.0));
        assert_eq!(parse_vram_gb("4 gb"), Some(4.0));
        assert_eq!(parse_vram_gb("unknown"), None);
    }

    proptest::proptest! {
        #[test]
        fn gigabytes_are_not_scaled_as_megabytes(gb in 1u32..256) {
            let text = format!("{gb} GB");
            proptest::prop_assert_eq!(parse_vram_gb(&text), Some(gb as f32));
            let mb_text = format!("{} MB", gb * 1024);
            proptest::prop_assert_eq!(parse_vram_gb(&mb_text), Some(gb as f32));
        }
    }

    #[test]
    fn every_nvidia_gpu_gets_its_own_vram() {
        let nvidia = |name: &str| GpuDevice {
            name: name.into(),
            vendor: Vendor::Nvidia,
            discrete: true,
            vram_gb: None,
        };
        let vram = |out: &[GpuDevice]| out.iter().map(|d| (d.name.clone(), d.vram_gb)).collect::<Vec<_>>();
        let smi = |rows: &[(&str, f32)]| rows.iter().map(|(n, v)| (n.to_string(), *v)).collect::<Vec<_>>();

        // Windows: the same names, but nvidia-smi lists the cards in another order.
        let mut out = vec![
            dev(Vendor::Intel, false),
            nvidia("NVIDIA GeForce RTX 4090"),
            nvidia("NVIDIA GeForce RTX 3060"),
        ];
        merge_nvidia_smi(
            &mut out,
            smi(&[("NVIDIA GeForce RTX 3060", 12.0), ("NVIDIA GeForce RTX 4090", 24.0)]),
        );
        assert_eq!(
            vram(&out),
            vec![
                (String::new(), None),
                ("NVIDIA GeForce RTX 4090".into(), Some(24.0)),
                ("NVIDIA GeForce RTX 3060".into(), Some(12.0))
            ]
        );

        // Linux: lspci names never match nvidia-smi's, so rows go in order.
        let mut out = vec![
            nvidia("NVIDIA Corporation GA102 [GeForce RTX 3090]"),
            nvidia("NVIDIA Corporation GA102 [GeForce RTX 3090]"),
        ];
        merge_nvidia_smi(
            &mut out,
            smi(&[("NVIDIA GeForce RTX 3090", 24.0), ("NVIDIA GeForce RTX 3090", 24.0)]),
        );
        assert_eq!(
            out.iter().map(|d| d.vram_gb).collect::<Vec<_>>(),
            vec![Some(24.0), Some(24.0)]
        );

        // The OS listing found none of them.
        let mut out = Vec::new();
        merge_nvidia_smi(&mut out, smi(&[("NVIDIA A100", 80.0), ("NVIDIA A100", 80.0)]));
        assert_eq!(
            vram(&out),
            vec![("NVIDIA A100".into(), Some(80.0)), ("NVIDIA A100".into(), Some(80.0))]
        );

        // One card: its row lands on it whatever either tool calls it.
        let mut out = vec![nvidia("NVIDIA Corporation GA106 [GeForce RTX 3060]")];
        merge_nvidia_smi(&mut out, smi(&[("NVIDIA GeForce RTX 3060", 12.0)]));
        assert_eq!(out.iter().map(|d| d.vram_gb).collect::<Vec<_>>(), vec![Some(12.0)]);
    }

    #[test]
    fn intel_arc_cards_are_discrete() {
        assert!(intel_is_discrete("Intel(R) Arc(TM) A770 Graphics"));
        assert!(intel_is_discrete("Intel(R) Arc(TM) B580 Graphics"));
        assert!(!intel_is_discrete("Intel(R) UHD Graphics 630"));
        assert!(!intel_is_discrete("Intel(R) Iris(R) Xe Graphics"));
    }

    #[test]
    fn the_one_installer_never_sends_anyone_to_another_build() {
        for recommended in ["nvidia", "vulkan", "cpu"] {
            assert!(!better_build("nvidia", true, recommended), "{recommended}");
        }
        assert!(
            better_build("nvidia", false, "vulkan"),
            "a CUDA-only build on a Radeon PC"
        );
        assert!(better_build("cpu", false, "vulkan"));
        for recommended in ["vulkan", "cpu"] {
            assert!(!better_build("vulkan", true, recommended), "{recommended}");
        }
        assert!(!better_build("cpu", false, "cpu"));
    }

    #[test]
    fn device_choice_maps_to_targets() {
        assert_eq!(Target::from_id("auto"), Target::Auto);
        assert_eq!(Target::from_id(""), Target::Auto);
        assert_eq!(Target::from_id("cpu"), Target::Cpu);
        assert_eq!(
            Target::from_id("vulkan:AMD Radeon(TM) Graphics"),
            Target::Gpu("vulkan:AMD Radeon(TM) Graphics".into())
        );
        assert_eq!(Target::Gpu("cuda:X".into()).key(), "cuda:X");
        assert_eq!(
            device_id("Vulkan", " NVIDIA GeForce RTX 5070 "),
            "vulkan:NVIDIA GeForce RTX 5070"
        );
        // A device that isn't present falls back to the best GPU, as Auto does.
        let missing = Target::Gpu("cuda:no such card".into());
        assert_eq!(missing.whisper_gpu_index(), Target::Auto.whisper_gpu_index());
        assert_eq!(missing.transcribe_device(), Target::Auto.transcribe_device());
        assert!(Target::Cpu.transcribe_device().is_none());
    }

    #[test]
    fn a_card_chosen_as_cuda_is_still_that_card_in_a_vulkan_build() {
        let present = [
            "vulkan:AMD Radeon 780M".to_string(),
            "vulkan:NVIDIA RTX 4070".to_string(),
        ];
        assert_eq!(
            present_or_same_card("cuda:NVIDIA RTX 4070", &present).as_deref(),
            Some("vulkan:NVIDIA RTX 4070")
        );
        assert_eq!(present_or_same_card(&present[0], &present), Some(present[0].clone()));
        assert_eq!(present_or_same_card("cuda:NVIDIA RTX 3060", &present), None);
    }

    #[test]
    fn the_cpu_is_always_a_choice() {
        let devices = compute_devices();
        assert!(devices.iter().any(|d| d.id == CPU_DEVICE && d.usable));
        assert!(devices.iter().filter(|d| d.kind == "npu").all(|d| !d.usable));
    }

    #[test]
    fn only_released_builds_are_recommended() {
        assert!(["apple", "vulkan", "adreno", "cpu"].contains(&recommended_flavor()));
    }

    #[test]
    fn this_build_has_a_flavor() {
        assert!(["apple", "nvidia", "amd", "vulkan", "adreno", "cpu"].contains(&build_flavor()));
    }
}
