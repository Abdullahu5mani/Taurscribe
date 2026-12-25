use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct ProcessMemoryStats {
    pub working_set_bytes: u64,
    pub private_bytes: Option<u64>,
    pub virtual_bytes: Option<u64>,
    pub peak_working_set_bytes: Option<u64>,
    pub source: String,
}

impl ProcessMemoryStats {
    /// The legacy field name is kept for report compatibility; Darwin reports
    /// physical footprint, including charged compressed memory, rather than RSS.
    pub fn memory_metric_name(&self) -> &'static str {
        match self.source.as_str() {
            "darwin_task_vm_info" => "physical_footprint",
            "windows_psapi" => "working_set",
            "sysinfo" => "resident_memory",
            _ => "unavailable_memory",
        }
    }
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn format_size_value(value: usize) -> String {
    if value >= 1024 * 1024 {
        format!("{:.2} MiB", value as f64 / (1024.0 * 1024.0))
    } else if value >= 1024 {
        format!("{:.1} KiB", value as f64 / 1024.0)
    } else {
        format!("{value} B")
    }
}

pub fn memory_logging_enabled() -> bool {
    matches!(
        std::env::var("TAURSCRIBE_LOG_MEMORY").ok().as_deref(),
        Some("1") | Some("true") | Some("TRUE") | Some("True")
    )
}

pub fn log_process_memory(label: &str) {
    let stats = process_memory_stats();
    print_process_memory_line(label, &stats, &[]);
}

fn print_process_memory_line(label: &str, stats: &ProcessMemoryStats, sizes: &[(&str, usize)]) {
    let private_mb = stats.private_bytes.map(mb);
    let virtual_mb = stats.virtual_bytes.map(mb);
    let peak_mb = stats.peak_working_set_bytes.map(mb);
    let extra = if sizes.is_empty() {
        String::new()
    } else {
        let joined = sizes
            .iter()
            .map(|(name, value)| format!("{name}={} ({})", value, format_size_value(*value)))
            .collect::<Vec<_>>()
            .join(" | ");
        format!(" | {joined}")
    };
    log::info!(
        "[MEMORY] {} | {}={:.1} MiB | private={} | virtual={} | peak_ws={} | source={}{}",
        label,
        stats.memory_metric_name(),
        mb(stats.working_set_bytes),
        private_mb
            .map(|v| format!("{v:.1} MB"))
            .unwrap_or_else(|| "n/a".to_string()),
        virtual_mb
            .map(|v| format!("{v:.1} MB"))
            .unwrap_or_else(|| "n/a".to_string()),
        peak_mb
            .map(|v| format!("{v:.1} MB"))
            .unwrap_or_else(|| "n/a".to_string()),
        stats.source,
        extra
    );
}

pub fn log_process_memory_with_sizes(label: &str, sizes: &[(&str, usize)]) {
    let stats = process_memory_stats();
    print_process_memory_line(label, &stats, sizes);
}

pub fn maybe_log_process_memory_with_sizes(label: &str, sizes: &[(&str, usize)]) {
    if memory_logging_enabled() {
        log_process_memory_with_sizes(label, sizes);
    }
}

pub fn trim_process_memory() {
    #[cfg(target_os = "windows")]
    {
        unsafe {
            #[link(name = "psapi")]
            extern "system" {
                fn EmptyWorkingSet(h_process: *mut std::ffi::c_void) -> i32;
            }
            #[link(name = "kernel32")]
            extern "system" {
                fn GetCurrentProcess() -> *mut std::ffi::c_void;
            }

            let handle = GetCurrentProcess();
            let result = EmptyWorkingSet(handle);
            if result == 0 {
                log::warn!("[MEMORY] EmptyWorkingSet failed");
            }
        }
    }

    release_free_heap();
}

/// Gives the heap's free pages back to the system (macOS, Linux). Unlike
/// `trim_process_memory` on Windows it never pages out memory in use, so it is
/// safe while a model is loaded: the next dictation pays nothing for it.
pub fn release_free_heap() {
    #[cfg(target_os = "linux")]
    {
        unsafe {
            #[link(name = "c")]
            extern "C" {
                fn malloc_trim(pad: usize) -> i32;
            }
            let _ = malloc_trim(0);
        }
    }

    #[cfg(target_os = "macos")]
    {
        unsafe {
            #[link(name = "c")]
            extern "C" {
                fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
            }
            let _ = malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }
}

/// Whether the watchdog should hand free heap back now: the window is hidden,
/// nothing has happened for a minute, and nothing new has happened since the
/// last release (`released_at` holds the activity stamp it was done for).
pub(crate) fn should_release_hidden_heap(
    hidden: bool,
    busy: bool,
    last_activity: u64,
    now: u64,
    released_at: Option<u64>,
) -> bool {
    hidden && !busy && now.saturating_sub(last_activity) >= 60 && released_at != Some(last_activity)
}

pub fn process_memory_stats() -> ProcessMemoryStats {
    #[cfg(target_os = "windows")]
    {
        if let Some(stats) = windows_process_memory_stats() {
            return stats;
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(stats) = darwin_process_memory_stats() {
            return stats;
        }
    }
    sysinfo_process_memory_stats()
}

#[cfg(target_os = "macos")]
fn darwin_process_memory_stats() -> Option<ProcessMemoryStats> {
    #[repr(C)]
    struct TaskVmInfo {
        virtual_size: u64,
        region_count: i32,
        page_size: i32,
        resident_size: u64,
        resident_size_peak: u64,
        device: u64,
        device_peak: u64,
        internal: u64,
        internal_peak: u64,
        external: u64,
        external_peak: u64,
        reusable: u64,
        reusable_peak: u64,
        purgeable_volatile_pmap: u64,
        purgeable_volatile_resident: u64,
        purgeable_volatile_virtual: u64,
        compressed: u64,
        compressed_peak: u64,
        compressed_lifetime: u64,
        phys_footprint: u64,
    }
    unsafe {
        let mut info: TaskVmInfo = std::mem::zeroed();
        let mut count = (std::mem::size_of::<TaskVmInfo>() / std::mem::size_of::<i32>()) as u32;
        extern "C" {
            fn mach_task_self() -> u32;
            fn task_info(
                target_task: u32,
                flavor: u32,
                task_info_out: *mut TaskVmInfo,
                task_info_out_cnt: *mut u32,
            ) -> i32;
        }
        // TASK_VM_INFO = 22
        if task_info(mach_task_self(), 22, &mut info, &mut count) == 0 {
            Some(ProcessMemoryStats {
                working_set_bytes: info.phys_footprint,
                private_bytes: Some(info.internal),
                virtual_bytes: Some(info.virtual_size),
                peak_working_set_bytes: Some(info.resident_size_peak),
                source: "darwin_task_vm_info".to_string(),
            })
        } else {
            None
        }
    }
}

fn sysinfo_process_memory_stats() -> ProcessMemoryStats {
    let pid = match sysinfo::get_current_pid() {
        Ok(pid) => pid,
        Err(_) => {
            return ProcessMemoryStats {
                working_set_bytes: 0,
                private_bytes: None,
                virtual_bytes: None,
                peak_working_set_bytes: None,
                source: "unavailable".to_string(),
            }
        }
    };
    // Only this process's memory, not every process on the machine.
    let Ok(mut system) = sysinfo::System::new() else {
        return ProcessMemoryStats {
            working_set_bytes: 0,
            private_bytes: None,
            virtual_bytes: None,
            peak_working_set_bytes: None,
            source: "unavailable".to_string(),
        };
    };
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[pid]),
        true,
        sysinfo::ProcessRefreshKind::nothing().with_memory(),
    );

    let Some(process) = system.process(pid) else {
        return ProcessMemoryStats {
            working_set_bytes: 0,
            private_bytes: None,
            virtual_bytes: None,
            peak_working_set_bytes: None,
            source: "unavailable".to_string(),
        };
    };

    ProcessMemoryStats {
        working_set_bytes: process.memory(),
        private_bytes: None,
        virtual_bytes: Some(process.virtual_memory()),
        peak_working_set_bytes: None,
        source: "sysinfo".to_string(),
    }
}

#[cfg(target_os = "windows")]
fn windows_process_memory_stats() -> Option<ProcessMemoryStats> {
    #[repr(C)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }

    unsafe {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
        }
        #[link(name = "psapi")]
        extern "system" {
            fn GetProcessMemoryInfo(
                process: *mut std::ffi::c_void,
                counters: *mut ProcessMemoryCountersEx,
                cb: u32,
            ) -> i32;
        }

        let handle = GetCurrentProcess();

        let mut counters = ProcessMemoryCountersEx {
            cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
            private_usage: 0,
        };

        if GetProcessMemoryInfo(handle, &mut counters, counters.cb) == 0 {
            return None;
        }

        Some(ProcessMemoryStats {
            working_set_bytes: counters.working_set_size as u64,
            private_bytes: Some(counters.private_usage as u64),
            virtual_bytes: Some(counters.pagefile_usage as u64),
            peak_working_set_bytes: Some(counters.peak_working_set_size as u64),
            source: "windows_psapi".to_string(),
        })
    }
}

/// Rust workers do not have AppKit's run-loop autorelease pool. Drain temporary
/// Objective-C/Metal objects after each inference, including error paths.
pub(crate) fn with_platform_pool<T>(work: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "macos")]
    {
        objc2::rc::autoreleasepool(|_| work())
    }
    #[cfg(not(target_os = "macos"))]
    {
        work()
    }
}

/// Finish native inference on a disposable thread. Accelerate/Metal retain
/// thread-local scratch memory; shared Tokio workers can otherwise keep it
/// alive while servicing unrelated periodic tasks long after model unload.
pub(crate) fn spawn_inference_worker<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> tauri::async_runtime::JoinHandle<T> {
    tauri::async_runtime::spawn_blocking(move || {
        let worker = std::thread::Builder::new()
            .name("inference".into())
            .spawn(move || {
                crate::app::platform_tuning::keep_background_inference_at_speed();
                with_platform_pool(work)
            })
            .expect("create inference worker");
        match worker.join() {
            Ok(value) => value,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

// Some native allocators finish retiring buffers after inference returns. The
// existing idle watchdog makes two later reclamation attempts, then stops.
static IDLE_RECLAIMS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub(crate) fn request_idle_reclaim() {
    IDLE_RECLAIMS.store(2, std::sync::atomic::Ordering::Release);
}
pub(crate) fn reclaim_idle(state: &crate::app::state::AudioState) {
    use std::sync::atomic::Ordering;
    // Checked without taking the model gate: holding it, even briefly, made
    // a Load, delete or move started right after an unload fail as busy. The
    // trim is safe alongside anything, and the speaker session is only
    // released when its lock is free.
    if IDLE_RECLAIMS.load(Ordering::Acquire) == 0
        || state.any_asr_loaded()
        || state.engine_loading.load(Ordering::Acquire)
        || !state.manual_model_unload_available()
    {
        return;
    }
    if IDLE_RECLAIMS
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
        .is_ok()
    {
        with_platform_pool(crate::meetings::speaker_embedding::release_speaker_session_if_idle);
        trim_process_memory();
    }
}

/// Configure the GUI process before native inference initializes. Modern Darwin
/// can leave freed large buffers charged to the process via deferred reclaim.
/// libmalloc reads this option before main, so changing it in-place is too late.
/// An exec preserves the PID, arguments and launch environment, without creating
/// a second application instance. Explicit allocator overrides are respected.
pub fn prepare_app_allocator() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if std::env::var_os("MallocLargeCache").is_none() {
        use std::os::unix::process::CommandExt;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let error = std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .env("MallocLargeCache", "0")
            .exec();
        return Err(format!("Could not restart with memory-efficient allocation: {error}"));
    }
    Ok(())
}

#[cfg(test)]
mod hidden_heap_tests {
    use super::should_release_hidden_heap as release;

    #[test]
    fn releases_once_per_quiet_spell_while_hidden() {
        assert!(!release(false, false, 0, 1_000, None), "window shown");
        assert!(!release(true, true, 0, 1_000, None), "recording or loading");
        assert!(!release(true, false, 990, 1_000, None), "used in the last minute");
        assert!(release(true, false, 900, 1_000, None));
        assert!(
            !release(true, false, 900, 2_000, Some(900)),
            "already done for this spell"
        );
        assert!(release(true, false, 1_500, 2_000, Some(900)), "a dictation since");
    }
}

#[cfg(test)]
mod worker_memory_tests {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    struct ThreadScratch(Arc<AtomicBool>);
    impl Drop for ThreadScratch {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    thread_local! { static SCRATCH: std::cell::RefCell<Option<ThreadScratch>> = const { std::cell::RefCell::new(None) }; }
    #[tokio::test]
    async fn inference_completion_waits_until_native_thread_scratch_has_been_destroyed() {
        let released = Arc::new(AtomicBool::new(false));
        let signal = released.clone();
        let result = super::spawn_inference_worker(move || {
            SCRATCH.with(|s| *s.borrow_mut() = Some(ThreadScratch(signal)));
            42
        })
        .await
        .unwrap();
        assert_eq!(result, 42);
        assert!(released.load(Ordering::Acquire));
    }

    /// Idle reclaim waits while any audio or model work is running and never
    /// takes the model gate itself.
    #[test]
    fn idle_reclaim_skips_busy_work_and_leaves_the_gate_free() {
        let state = crate::app::state::AudioState::new(
            crate::speech::whisper::WhisperManager::new(),
            crate::speech::gguf_asr::GgufAsrManager::granite(),
            crate::speech::vad::VADManager::new(),
            crate::speech::gguf_asr::GgufAsrManager::cohere(),
        );
        super::request_idle_reclaim();
        let busy = state.begin_model_operation().unwrap();
        super::reclaim_idle(&state);
        assert_eq!(super::IDLE_RECLAIMS.load(Ordering::Acquire), 2);
        drop(busy);
        super::reclaim_idle(&state);
        assert!(state.begin_exclusive_model_operation().is_ok());
    }
}
