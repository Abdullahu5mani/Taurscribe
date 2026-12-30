//! Diagnostics for slow model loads.
//!
//! A load that normally takes ~1.5 s sometimes takes 20 s on Windows, and
//! the plain "ready in" line can't say why. While a load runs, a [`LoadTrace`]
//! samples this process (CPU time, bytes read, page faults, working set) and
//! the system's free memory twice a second, and stamps transcribe.cpp/ggml's
//! own messages with the time since the load started. Every load ends with a
//! one-line summary; a slow one also logs the samples, so the log shows
//! whether the time went to computing, reading the file, paging, or waiting
//! (for the GPU or a lock).
//!
//! Native messages outside a traced load stay hidden (ggml is chatty), except
//! warnings and errors.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::app::low_memory::{Notice, Shortage};

/// Loads slower than this log every sample, not just the summary.
const SLOW: Duration = Duration::from_secs(4);
const SAMPLE_EVERY: Duration = Duration::from_millis(500);
/// A load short of memory is said on the overlay once it has run this long.
const SAY_SHORTAGE_AFTER: Duration = Duration::from_secs(2);
/// Native lines kept per load (ggml can print hundreds).
const MAX_NATIVE_LINES: usize = 120;

/// Start of the traced load in progress, for stamping native messages.
static ACTIVE: Mutex<Option<Instant>> = Mutex::new(None);
static NATIVE_LINES: AtomicUsize = AtomicUsize::new(0);

/// What this process has used so far.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProcessSample {
    pub user_s: f64,
    pub kernel_s: f64,
    /// Bytes read through file and device I/O (Windows only).
    pub read_bytes: Option<u64>,
    pub page_faults: u64,
    pub working_set: u64,
}

#[cfg(windows)]
pub fn sample_process() -> Option<ProcessSample> {
    use std::ffi::c_void;
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_ops: u64,
        write_ops: u64,
        other_ops: u64,
        read_bytes: u64,
        write_bytes: u64,
        other_bytes: u64,
    }
    #[repr(C)]
    #[derive(Default)]
    struct MemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_non_paged: usize,
        quota_non_paged: usize,
        pagefile: usize,
        peak_pagefile: usize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessTimes(
            process: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn GetProcessIoCounters(process: *mut c_void, counters: *mut IoCounters) -> i32;
    }
    #[link(name = "psapi")]
    extern "system" {
        fn GetProcessMemoryInfo(process: *mut c_void, counters: *mut MemoryCounters, cb: u32) -> i32;
    }
    let secs = |t: &FileTime| ((u64::from(t.high) << 32) | u64::from(t.low)) as f64 / 1e7;
    // SAFETY: plain out-parameter calls on this process's pseudo-handle with
    // correctly sized, zeroed structs.
    unsafe {
        let me = GetCurrentProcess();
        let (mut c, mut e, mut k, mut u) = Default::default();
        if GetProcessTimes(me, &mut c, &mut e, &mut k, &mut u) == 0 {
            return None;
        }
        let mut io = IoCounters::default();
        let read_bytes = (GetProcessIoCounters(me, &mut io) != 0).then_some(io.read_bytes);
        let mut mem = MemoryCounters {
            cb: std::mem::size_of::<MemoryCounters>() as u32,
            ..Default::default()
        };
        let have_mem = GetProcessMemoryInfo(me, &mut mem, mem.cb) != 0;
        Some(ProcessSample {
            user_s: secs(&u),
            kernel_s: secs(&k),
            read_bytes,
            page_faults: if have_mem { u64::from(mem.page_fault_count) } else { 0 },
            working_set: if have_mem { mem.working_set as u64 } else { 0 },
        })
    }
}

#[cfg(unix)]
pub fn sample_process() -> Option<ProcessSample> {
    // SAFETY: getrusage fills the zeroed struct for this process.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) != 0 {
            return None;
        }
        usage
    };
    let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    Some(ProcessSample {
        user_s: secs(usage.ru_utime),
        kernel_s: secs(usage.ru_stime),
        read_bytes: None,
        page_faults: (usage.ru_majflt + usage.ru_minflt) as u64,
        working_set: crate::app::memory::process_memory_stats().working_set_bytes,
    })
}

#[cfg(not(any(windows, unix)))]
pub fn sample_process() -> Option<ProcessSample> {
    None
}

struct Tick {
    at: Duration,
    process: ProcessSample,
    free: Option<u64>,
}

fn mb(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / 1_048_576.0)
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
}

/// One sample line: time since the load began and what changed since the last one.
fn tick_line(prev: &ProcessSample, t: &Tick) -> String {
    let p = &t.process;
    let mut line = format!(
        "+{:.1}s cpu +{:.2}s (kernel +{:.2}s)",
        t.at.as_secs_f64(),
        (p.user_s + p.kernel_s) - (prev.user_s + prev.kernel_s),
        p.kernel_s - prev.kernel_s,
    );
    if let (Some(now), Some(before)) = (p.read_bytes, prev.read_bytes) {
        line.push_str(&format!(", read +{}", mb(now.saturating_sub(before))));
    }
    line.push_str(&format!(
        ", faults +{}, working set {}",
        p.page_faults.saturating_sub(prev.page_faults),
        mb(p.working_set)
    ));
    if let Some(free) = t.free {
        line.push_str(&format!(", free RAM {}", gb(free)));
    }
    line
}

/// Where a load's time went, from its first and last samples.
fn verdict(wall: Duration, first: &ProcessSample, last: &ProcessSample, min_free: Option<u64>) -> &'static str {
    let cpu = (last.user_s + last.kernel_s) - (first.user_s + first.kernel_s);
    let kernel = last.kernel_s - first.kernel_s;
    let faults = last.page_faults.saturating_sub(first.page_faults);
    let wall = wall.as_secs_f64().max(0.001);
    if min_free.is_some_and(|f| f < 700 * 1_048_576) && faults > 200_000 {
        "memory was nearly full and the process paged heavily"
    } else if cpu / wall > 0.6 && kernel > cpu * 0.5 {
        "busy in the kernel (paging, file system or driver work)"
    } else if cpu / wall > 0.6 {
        "busy computing on the CPU"
    } else {
        "mostly waiting, not computing (the GPU, the disk, or a lock)"
    }
}

/// Samples the process while a model loads. Ends with [`LoadTrace::finish`]
/// (or on drop, as a failed load).
pub struct LoadTrace {
    label: String,
    started: Instant,
    first: ProcessSample,
    stop: Arc<AtomicBool>,
    sampler: Option<std::thread::JoinHandle<Vec<Tick>>>,
    short_of: Arc<Mutex<Option<Shortage>>>,
}

impl LoadTrace {
    /// Starts tracing a load and logs what it starts from.
    pub fn begin(label: &str, file_bytes: Option<u64>) -> Self {
        let started = Instant::now();
        let first = sample_process().unwrap_or_default();
        let mem = crate::app::low_memory::read();
        let mut context = format!("[LOAD] {label}: starting");
        if let Some(bytes) = file_bytes {
            context.push_str(&format!(", file {}", mb(bytes)));
        }
        if let Some(m) = mem {
            context.push_str(&format!(", free RAM {} of {}", gb(m.available), gb(m.total)));
            if let Some(commit) = m.commit_available {
                context.push_str(&format!(", commit room {}", gb(commit)));
            }
        }
        context.push_str(&format!(", process working set {}", mb(first.working_set)));
        log::info!("{context}");

        *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = Some(started);
        NATIVE_LINES.store(0, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let short_of = Arc::new(Mutex::new(None));
        let short = short_of.clone();
        let sampler = std::thread::Builder::new()
            .name("load-trace".into())
            .spawn(move || {
                let mut ticks = Vec::new();
                while !flag.load(Ordering::Relaxed) {
                    std::thread::sleep(SAMPLE_EVERY);
                    if started.elapsed() >= SAY_SHORTAGE_AFTER && !flag.load(Ordering::Relaxed) {
                        if let Some(short) = short.lock().unwrap_or_else(|e| e.into_inner()).take() {
                            crate::app::low_memory::show_notice(Some(Notice::Slow(short)));
                        }
                    }
                    if let Some(process) = sample_process() {
                        let free = crate::app::low_memory::read().map(|m| m.available);
                        ticks.push(Tick {
                            at: started.elapsed(),
                            process,
                            free,
                        });
                    }
                }
                ticks
            })
            .ok();
        Self {
            label: label.to_string(),
            started,
            first,
            stop,
            sampler,
            short_of,
        }
    }

    /// What this load is short of, to say on the overlay if it turns out slow.
    pub(crate) fn short_of(&self, short: Option<Shortage>) {
        *self.short_of.lock().unwrap_or_else(|e| e.into_inner()) = short;
    }

    /// Ends the trace: a summary always, every sample when the load was slow.
    pub fn finish(mut self, ok: bool) {
        self.end(ok);
    }

    fn end(&mut self, ok: bool) {
        let Some(sampler) = self.sampler.take() else { return };
        *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.stop.store(true, Ordering::Relaxed);
        let wall = self.started.elapsed();
        let mut ticks = sampler.join().unwrap_or_default();
        if let Some(process) = sample_process() {
            let free = crate::app::low_memory::read().map(|m| m.available);
            ticks.push(Tick {
                at: wall,
                process,
                free,
            });
        }
        let last = ticks.last().map(|t| t.process).unwrap_or(self.first);
        let frees: Vec<u64> = ticks.iter().filter_map(|t| t.free).collect();
        let (min_free, max_free) = (frees.iter().min().copied(), frees.iter().max().copied());
        let cpu = (last.user_s + last.kernel_s) - (self.first.user_s + self.first.kernel_s);
        let mut summary = format!(
            "[LOAD] {}: {} in {:.2}s; process cpu {:.2}s (kernel {:.2}s)",
            self.label,
            if ok { "loaded" } else { "failed" },
            wall.as_secs_f64(),
            cpu,
            last.kernel_s - self.first.kernel_s,
        );
        if let (Some(a), Some(b)) = (self.first.read_bytes, last.read_bytes) {
            summary.push_str(&format!(", read {}", mb(b.saturating_sub(a))));
        }
        summary.push_str(&format!(
            ", {} page faults",
            last.page_faults.saturating_sub(self.first.page_faults)
        ));
        if let (Some(lo), Some(hi)) = (min_free, max_free) {
            summary.push_str(&format!(", free RAM {}–{}", gb(lo), gb(hi)));
        }
        if wall >= SLOW {
            summary.push_str(&format!(" — slow: {}", verdict(wall, &self.first, &last, min_free)));
            log::warn!("{summary}");
            let mut prev = self.first;
            for t in &ticks {
                log::warn!("[LOAD]   {}", tick_line(&prev, t));
                prev = t.process;
            }
        } else {
            log::info!("{summary}");
        }
    }
}

impl Drop for LoadTrace {
    fn drop(&mut self) {
        self.end(false);
    }
}

/// Reads a model file once in large chunks so the native loader finds it in
/// Windows' file cache.
///
/// whisper.cpp and transcribe.cpp read weights through MSVC's `std::ifstream`,
/// which turns each tensor read into many small disk reads. With the file
/// cached that costs ~1 s; uncached (after a reboot, or a game pushed it out
/// of memory) the same reads ran at ~45 MB/s and a 900 MB model took 16–23 s
/// to load on an RTX 4070 laptop. One sequential pass at full disk speed
/// (0.36 s there) makes the loader's reads come from memory: 2.3 s in all.
/// Elsewhere the C++ libraries read in large blocks, so this does nothing.
pub fn warm_file_cache(path: &std::path::Path) {
    if !cfg!(windows) {
        return;
    }
    use std::io::Read;
    let started = Instant::now();
    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    let mut buf = vec![0u8; 8 << 20];
    let mut total = 0u64;
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => total += n as u64,
            Err(e) => {
                log::warn!("[LOAD] Couldn't pre-read {}: {e}", path.display());
                return;
            }
        }
    }
    let secs = started.elapsed().as_secs_f64();
    log::info!(
        "[LOAD] Pre-read {} in {:.2}s ({:.0} MB/s)",
        mb(total),
        secs,
        total as f64 / 1_048_576.0 / secs.max(0.001)
    );
}

/// How a transcribe.cpp/ggml message is logged: with the time into the
/// current load, or not at all (an info line outside a traced load).
pub fn native_line(level: log::Level, text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let active = *ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    match active {
        Some(started) => {
            if NATIVE_LINES.fetch_add(1, Ordering::Relaxed) >= MAX_NATIVE_LINES && level > log::Level::Warn {
                return None;
            }
            Some(format!("[NATIVE +{}ms] {text}", started.elapsed().as_millis()))
        }
        None if level <= log::Level::Warn => Some(format!("[NATIVE] {text}")),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(user: f64, kernel: f64, faults: u64) -> ProcessSample {
        ProcessSample {
            user_s: user,
            kernel_s: kernel,
            read_bytes: Some(0),
            page_faults: faults,
            working_set: 0,
        }
    }

    #[test]
    fn a_slow_load_says_where_the_time_went() {
        let wall = Duration::from_secs(20);
        assert!(verdict(wall, &s(1.0, 1.0, 0), &s(1.5, 1.5, 1_000), Some(6 << 30)).contains("waiting"));
        assert!(verdict(wall, &s(0.0, 0.0, 0), &s(18.0, 1.0, 1_000), Some(6 << 30)).contains("computing"));
        assert!(verdict(wall, &s(0.0, 0.0, 0), &s(4.0, 12.0, 1_000), Some(6 << 30)).contains("kernel"));
        assert!(verdict(wall, &s(0.0, 0.0, 0), &s(1.0, 1.0, 500_000), Some(300 << 20)).contains("paged"));
    }

    #[test]
    fn native_info_shows_only_during_a_load() {
        *ACTIVE.lock().unwrap() = None;
        assert_eq!(
            native_line(log::Level::Info, "ggml_cuda_init: found 1 CUDA devices"),
            None
        );
        assert!(native_line(log::Level::Warn, "low VRAM")
            .unwrap()
            .starts_with("[NATIVE] "));
        *ACTIVE.lock().unwrap() = Some(Instant::now());
        NATIVE_LINES.store(0, Ordering::Relaxed);
        assert!(native_line(log::Level::Info, "using accel backend: CUDA0")
            .unwrap()
            .starts_with("[NATIVE +"));
        *ACTIVE.lock().unwrap() = None;
    }

    #[test]
    fn this_process_can_be_sampled() {
        let a = sample_process().expect("sample");
        let mut x = 0u64;
        for i in 0..2_000_000u64 {
            x = x.wrapping_mul(31).wrapping_add(i);
        }
        std::hint::black_box(x);
        let b = sample_process().expect("sample");
        assert!(b.user_s + b.kernel_s >= a.user_s + a.kernel_s);
        assert!(tick_line(
            &a,
            &Tick {
                at: Duration::from_millis(500),
                process: b,
                free: Some(1 << 30)
            }
        )
        .starts_with("+0.5s cpu +"));
    }
}
