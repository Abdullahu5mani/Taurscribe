//! llama.cpp's own list of devices.
//!
//! Two copies of ggml live in this process: the speech engines' (linked into
//! the app) and llama.cpp's (its shared libraries). Calls the app makes to
//! `ggml_backend_dev_*` go to the first, and a device from one copy handed to
//! the other crashes the first time it is used, because their operation
//! numbers differ. So the functions are looked up in llama.cpp's libraries,
//! and a GPU is chosen by its position in the list llama.cpp builds itself;
//! no device ever passes between the two.
use llama_cpp_sys_2::{ggml_backend_dev_props, ggml_backend_dev_t, ggml_backend_reg_t};
use std::ffi::{c_char, c_void, CStr};

/// A GPU as llama.cpp sees it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LlamaGpu {
    pub description: String,
    pub backend: String,
    pub integrated: bool,
    /// The PCI address, when known: one card can appear under two backends.
    pub device_id: Option<String>,
}

struct Ggml {
    count: unsafe extern "C" fn() -> usize,
    get: unsafe extern "C" fn(usize) -> ggml_backend_dev_t,
    props: unsafe extern "C" fn(ggml_backend_dev_t, *mut ggml_backend_dev_props),
    backend: unsafe extern "C" fn(ggml_backend_dev_t) -> ggml_backend_reg_t,
    backend_name: unsafe extern "C" fn(ggml_backend_reg_t) -> *const c_char,
}

/// `name` in llama.cpp's libraries, never the app's own copy.
#[cfg(unix)]
fn symbol(name: &CStr) -> Option<*mut c_void> {
    // SAFETY: a plain lookup. RTLD_NEXT skips the image this code is in, which
    // is the one that holds the speech engines' ggml.
    let found = unsafe { libc::dlsym(libc::RTLD_NEXT, name.as_ptr()) };
    (!found.is_null()).then_some(found)
}

#[cfg(windows)]
fn symbol(name: &CStr) -> Option<*mut c_void> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleA(name: *const c_char) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    [c"ggml.dll", c"ggml-base.dll"].iter().find_map(|library| {
        // SAFETY: both take C strings, and a library that isn't loaded gives null.
        unsafe {
            let module = GetModuleHandleA(library.as_ptr());
            if module.is_null() {
                return None;
            }
            let found = GetProcAddress(module, name.as_ptr());
            (!found.is_null()).then_some(found)
        }
    })
}

fn ggml() -> Option<Ggml> {
    // SAFETY: each symbol is the ggml function of that name, with the
    // signature llama-cpp-sys-2 declares for it.
    unsafe {
        Some(Ggml {
            count: std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> usize>(symbol(
                c"ggml_backend_dev_count",
            )?),
            get: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(usize) -> ggml_backend_dev_t>(symbol(
                c"ggml_backend_dev_get",
            )?),
            props: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(ggml_backend_dev_t, *mut ggml_backend_dev_props),
            >(symbol(c"ggml_backend_dev_get_props")?),
            backend: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(ggml_backend_dev_t) -> ggml_backend_reg_t>(
                symbol(c"ggml_backend_dev_backend_reg")?,
            ),
            backend_name: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(ggml_backend_reg_t) -> *const c_char>(
                symbol(c"ggml_backend_reg_name")?,
            ),
        })
    }
}

fn string(text: *const c_char) -> Option<String> {
    // SAFETY: ggml's names are null or static C strings.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned())
}

/// Every GPU in llama.cpp's registry, in its order.
fn all() -> Vec<LlamaGpu> {
    // The backends register themselves when llama.cpp starts.
    let _backend = crate::dictation::llm::shared_backend();
    let Some(ggml) = ggml() else {
        log::warn!("[GPU] llama.cpp's device list isn't available");
        return Vec::new();
    };
    // SAFETY: indexes are below the count, and `props` is filled in before it is read.
    unsafe {
        (0..(ggml.count)())
            .filter_map(|i| {
                let device = (ggml.get)(i);
                let mut props: ggml_backend_dev_props = std::mem::zeroed();
                (ggml.props)(device, &raw mut props);
                let integrated = match props.type_ {
                    llama_cpp_sys_2::GGML_BACKEND_DEVICE_TYPE_GPU => false,
                    llama_cpp_sys_2::GGML_BACKEND_DEVICE_TYPE_IGPU => true,
                    _ => return None,
                };
                Some(LlamaGpu {
                    description: string(props.description).unwrap_or_default(),
                    backend: string((ggml.backend_name)((ggml.backend)(device))).unwrap_or_default(),
                    integrated,
                    device_id: string(props.device_id),
                })
            })
            .collect()
    }
}

/// The GPUs a model can be put on, in the order `main_gpu` counts them: as
/// `llama_prepare_model_devices` picks them, one entry per card, and the
/// integrated ones only on a computer without a discrete GPU.
fn selectable(gpus: Vec<LlamaGpu>) -> Vec<LlamaGpu> {
    let (integrated, discrete): (Vec<_>, Vec<_>) = gpus.into_iter().partition(|gpu| gpu.integrated);
    let mut kept: Vec<LlamaGpu> = Vec::new();
    for gpu in discrete {
        if gpu.device_id.is_none() || !kept.iter().any(|k| k.device_id == gpu.device_id) {
            kept.push(gpu);
        }
    }
    if kept.is_empty() {
        let first = integrated.first().map(|gpu| gpu.backend.clone());
        kept.extend(
            integrated
                .into_iter()
                .filter(|gpu| Some(&gpu.backend) == first.as_ref()),
        );
    }
    kept
}

/// What `LlamaModelParams::with_main_gpu` chooses from, in its order.
pub(crate) fn gpus() -> Vec<LlamaGpu> {
    selectable(all())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(description: &str, backend: &str, integrated: bool, device_id: Option<&str>) -> LlamaGpu {
        LlamaGpu {
            description: description.into(),
            backend: backend.into(),
            integrated,
            device_id: device_id.map(Into::into),
        }
    }
    fn names(gpus: Vec<LlamaGpu>) -> Vec<String> {
        selectable(gpus)
            .into_iter()
            .map(|g| format!("{}:{}", g.backend, g.description))
            .collect()
    }

    #[test]
    fn gpus_are_counted_as_llama_cpp_counts_them() {
        // One card under two backends counts once; the integrated GPU not at all.
        assert_eq!(
            names(vec![
                gpu("RTX 4070", "CUDA", false, Some("0000:01:00.0")),
                gpu("Radeon 780M", "Vulkan", true, Some("0000:65:00.0")),
                gpu("RTX 4070", "Vulkan", false, Some("0000:01:00.0")),
                gpu("RTX 3060", "Vulkan", false, None),
                gpu("RTX 3060", "Vulkan", false, None),
            ]),
            ["CUDA:RTX 4070", "Vulkan:RTX 3060", "Vulkan:RTX 3060"]
        );
        // Without a discrete GPU, the integrated ones of the first backend.
        assert_eq!(
            names(vec![
                gpu("Radeon 780M", "Vulkan", true, None),
                gpu("Radeon 780M", "OpenCL", true, None),
            ]),
            ["Vulkan:Radeon 780M"]
        );
        assert!(names(vec![]).is_empty());
    }

    /// The speech engines' ggml answers to the same names. Handing one of its
    /// devices to llama.cpp crashed FlowScribe on the GPU.
    #[test]
    fn the_functions_come_from_llama_cpps_ggml() {
        let ours = llama_cpp_sys_2::ggml_backend_dev_count as *const () as usize;
        let theirs = symbol(c"ggml_backend_dev_count").expect("llama.cpp's ggml is loaded") as usize;
        assert_ne!(ours, theirs, "that is the app's own copy");
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        assert!(
            gpus().iter().any(|g| g.backend.eq_ignore_ascii_case("mtl")),
            "{:?}",
            gpus()
        );
    }
}
