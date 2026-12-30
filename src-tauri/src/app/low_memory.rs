//! Fallbacks for a computer that is nearly out of memory.
//!
//! When other programs hold almost all of the RAM, loading a model or even
//! drawing the window makes the system page to disk for minutes and the app
//! looks frozen. Two guards turn that into a clear message instead:
//! - `ensure_room_for_model` refuses a model load that can't fit, with an
//!   error that says how much memory is free and what to close.
//! - `start_watcher` checks memory in the background and, while memory is
//!   very low, says so at the top of the tray menu and in its tooltip (no
//!   popup: a low spell during a game shouldn't interrupt it). The notice
//!   goes away by itself when memory recovers.
//!
//! macOS compresses memory and reports little "available" memory on a
//! healthy system, so there both guards only log.
use std::time::{Duration, Instant};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
/// Room left for the rest of the app (and the system) after a model loads.
const HEADROOM: u64 = 512 * MIB;
/// A GPU load streams weights through host memory; it doesn't keep them all there.
const GPU_HOST_SHARE_CAP: u64 = GIB;
/// The watcher warns below this much available RAM...
const LOW_AVAILABLE: u64 = 700 * MIB;
/// ...or (Windows) this much memory left to commit, where allocations start failing.
const LOW_COMMIT: u64 = GIB;
const CHECK_EVERY: Duration = Duration::from_secs(15);
/// Readings in a row that must be low before warning (skips brief spikes).
const LOW_READINGS: u32 = 2;
/// How often the notice's numbers are refreshed while memory stays low.
const UPDATE_NOTICE_EVERY: Duration = Duration::from_secs(60);

/// The tray menu's low-memory lines while memory is low, else `None`.
static NOTICE: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// Whether the watcher's last reading was low.
static LOW_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn is_low_now() -> bool {
    LOW_NOW.load(std::sync::atomic::Ordering::Relaxed)
}

/// Lines for the top of the tray menu while memory is low.
pub fn tray_notice() -> Option<Vec<String>> {
    NOTICE.lock().ok()?.clone()
}

/// A short line for the tray tooltip while memory is low.
pub fn tooltip_notice() -> Option<String> {
    NOTICE
        .lock()
        .ok()?
        .as_ref()?
        .first()
        .map(|l| l.trim_start_matches("⚠︎ ").to_string())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SystemMemory {
    pub total: u64,
    /// RAM that can be handed out without paging (free + reclaimable cache).
    pub available: u64,
    /// Windows: memory left before the commit limit (RAM + page file).
    pub commit_available: Option<u64>,
}

impl SystemMemory {
    /// The smallest of available RAM and commit headroom.
    fn usable(&self) -> u64 {
        self.commit_available.map_or(self.available, |c| c.min(self.available))
    }

    fn is_low(&self) -> bool {
        self.available < LOW_AVAILABLE || self.commit_available.is_some_and(|c| c < LOW_COMMIT)
    }
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / GIB as f64)
}

/// Current system memory, or None when it can't be read.
pub fn read() -> Option<SystemMemory> {
    #[cfg(target_os = "windows")]
    {
        windows_memory()
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut sys = sysinfo::System::new().ok()?;
        sys.refresh_memory();
        let total = sys.total_memory();
        (total > 0).then(|| SystemMemory {
            total,
            available: sys.available_memory(),
            commit_available: None,
        })
    }
}

#[cfg(target_os = "windows")]
fn windows_memory() -> Option<SystemMemory> {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    // SAFETY: `status` is a correctly sized MEMORYSTATUSEX with `length` set.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 || status.total_phys == 0 {
        return None;
    }
    Some(SystemMemory {
        total: status.total_phys,
        available: status.avail_phys,
        // "Page file" here is the commit limit: RAM plus page files.
        commit_available: Some(status.avail_page_file),
    })
}

/// RAM a model load needs: the file on the processor or integrated graphics
/// (`on_gpu` false), part of it on a card with its own memory.
fn needed_for(file_bytes: u64, on_gpu: bool) -> u64 {
    let resident = if on_gpu {
        file_bytes.min(GPU_HOST_SHARE_CAP)
    } else {
        file_bytes
    };
    resident + HEADROOM
}

/// The error to show when `mem` can't fit a model of `file_bytes`, else None.
fn room_error(name: &str, file_bytes: u64, on_gpu: bool, mem: SystemMemory) -> Option<String> {
    let needed = needed_for(file_bytes, on_gpu);
    let usable = mem.usable();
    (usable < needed).then(|| {
        format!(
            "Not enough free memory to load {name}: {} free of {}, and it needs about {}. \
             Close other programs that use a lot of memory, or choose a smaller model, then try again.",
            gb(usable),
            gb(mem.total),
            gb(needed),
        )
    })
}

/// RAM another model could use now, beside everything already running.
pub fn free_for_models_mb() -> Option<u64> {
    read().map(|mem| mem.usable().saturating_sub(HEADROOM) / MIB)
}

/// Refuses a model load that won't fit in memory, so it fails with a clear
/// error instead of paging the computer to a standstill.
pub fn ensure_room_for_model(name: &str, path: &std::path::Path, on_gpu: bool) -> Result<(), String> {
    ensure_room_for_model_freeing(name, path, on_gpu, 0)
}

/// `ensure_room_for_model`, checked while a model of `freed_bytes` is still
/// loaded and will be unloaded first: a refused load then keeps that model.
pub fn ensure_room_for_model_freeing(
    name: &str,
    path: &std::path::Path,
    on_gpu: bool,
    freed_bytes: u64,
) -> Result<(), String> {
    let Ok(file_bytes) = std::fs::metadata(path).map(|m| m.len()) else {
        return Ok(());
    };
    let Some(mem) = read() else {
        return Ok(());
    };
    match room_error(name, file_bytes.saturating_sub(freed_bytes), on_gpu, mem) {
        None => Ok(()),
        Some(message) if cfg!(target_os = "macos") => {
            log::warn!("[MEMORY] {message} (loading anyway; macOS compresses memory)");
            Ok(())
        }
        Some(message) => {
            log::warn!("[MEMORY] Refused to load {name}: {message}");
            if let Ok(mut deferred) = DEFERRED.lock() {
                *deferred = Some(Deferred { file_bytes, on_gpu });
            }
            Err(message)
        }
    }
}

/// Refuses a load beside dictation's model that a graphics card can't hold.
/// Windows would swap the card's memory instead, slowing dictation too.
pub(crate) fn ensure_room_on_card(
    name: &str,
    path: &std::path::Path,
    target: &crate::speech::gpu::Target,
    freed_bytes: u64,
) -> Result<(), String> {
    let (Ok(file), Some((free, total))) = (std::fs::metadata(path), target.card_memory()) else {
        return Ok(());
    };
    card_error(name, file.len(), free + freed_bytes, total).map_or(Ok(()), Err)
}

fn card_error(name: &str, file_bytes: u64, free: u64, total: u64) -> Option<String> {
    let needed = file_bytes + HEADROOM;
    (free < needed).then(|| {
        format!(
            "Not enough free graphics memory to load {name}: {} free of {}, and it needs about {}.",
            gb(free),
            gb(total),
            gb(needed)
        )
    })
}

/// A speech model load refused for lack of memory (another program was using
/// it, e.g. a game at launch). Without a retry the next dictation pays the
/// whole load after the user has started speaking.
#[derive(Clone, Copy)]
struct Deferred {
    file_bytes: u64,
    on_gpu: bool,
}

static DEFERRED: std::sync::Mutex<Option<Deferred>> = std::sync::Mutex::new(None);

/// Forgets a refused load: a model loaded, or the user unloaded on purpose.
pub fn clear_deferred_load() {
    if let Ok(mut deferred) = DEFERRED.lock() {
        *deferred = None;
    }
}

/// Whether a refused load now fits; takes it if so (it's retried once).
pub fn take_deferred_load_if_room() -> bool {
    let Ok(mut deferred) = DEFERRED.lock() else {
        return false;
    };
    let Some(pending) = *deferred else {
        return false;
    };
    let fits = read().is_some_and(|mem| room_error("", pending.file_bytes, pending.on_gpu, mem).is_none());
    if fits {
        *deferred = None;
    }
    fits
}

/// The programs using the most memory, for the warning text, and how much
/// memory all the programs Taurscribe can inspect use together. Programs run
/// as administrator (or by another user) can't be read and are left out.
fn largest_programs(count: usize) -> (Vec<(String, u64)>, u64) {
    let Ok(mut sys) = sysinfo::System::new() else {
        return (Vec::new(), 0);
    };
    sys.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        sysinfo::ProcessRefreshKind::nothing().with_memory(),
    );
    // Add up processes by name (a browser or Python runs many).
    let mut by_name: std::collections::HashMap<String, u64> = Default::default();
    for process in sys.processes().values() {
        let name = process.name().to_string_lossy().trim_end_matches(".exe").to_string();
        *by_name.entry(name).or_default() += process.memory();
    }
    let seen = by_name.values().sum();
    let mut programs: Vec<_> = by_name.into_iter().collect();
    programs.sort_by_key(|p| std::cmp::Reverse(p.1));
    programs.truncate(count);
    (programs, seen)
}

/// The tray menu lines for a low spell. `seen` is the memory of every
/// program Taurscribe could inspect.
fn notice_lines(mem: SystemMemory, programs: &[(String, u64)], seen: u64) -> Vec<String> {
    let mut lines = vec![format!("⚠︎ Memory low: {} free of {}", gb(mem.usable()), gb(mem.total))];
    if !programs.is_empty() {
        let list: Vec<String> = programs
            .iter()
            .map(|(name, bytes)| format!("{name} ({})", gb(*bytes)))
            .collect();
        lines.push(format!("Using the most: {}", list.join(", ")));
    }
    // Most of the used memory is in programs that can't be inspected (run as
    // administrator, or by another user): the list above would mislead.
    let used = mem.total.saturating_sub(mem.available);
    if seen < used / 2 {
        lines.push(format!(
            "{} used by programs Task Manager can show",
            gb(used.saturating_sub(seen))
        ));
    }
    lines.push("Taurscribe may be slow until memory frees up".to_string());
    lines
}

fn set_notice(app: &tauri::AppHandle, lines: Option<Vec<String>>) {
    if let Ok(mut n) = NOTICE.lock() {
        if *n == lines {
            return;
        }
        *n = lines;
    }
    crate::app::tray::refresh(app);
}

/// What a model load is short of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shortage {
    Memory,
    Graphics,
}

/// What the dictation overlay says about memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// Work is slow because this is short.
    Slow(Shortage),
    /// A smaller model runs because this is short.
    Smaller(Shortage),
    /// The model was refused: it doesn't fit.
    Full,
    /// The chosen model is back after a smaller one.
    Returned,
}

impl Notice {
    fn as_wire(self) -> &'static str {
        match self {
            Self::Slow(Shortage::Memory) => "memory",
            Self::Slow(Shortage::Graphics) => "graphics",
            Self::Smaller(Shortage::Memory) => "memory_smaller",
            Self::Smaller(Shortage::Graphics) => "graphics_smaller",
            Self::Full => "full",
            Self::Returned => "returned",
        }
    }
}

static APP: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();
/// The notice from loading models, and the one the overlay has now.
static NOTICES: std::sync::Mutex<(Option<Notice>, Option<Notice>)> = std::sync::Mutex::new((None, None));

/// The model's own notice first; without one, whether the computer is low.
fn overlay_notice(model: Option<Notice>, low_now: bool) -> Option<Notice> {
    match model {
        None | Some(Notice::Returned) if low_now => Some(Notice::Slow(Shortage::Memory)),
        model => model,
    }
}

/// What loading a model of `file_bytes` is short of. `card` is the graphics
/// card's (free, total) memory, `strained` macOS's own word that memory is short.
fn shortage(
    file_bytes: u64,
    mem: Option<SystemMemory>,
    strained: Option<bool>,
    card: Option<(u64, u64)>,
) -> Option<Shortage> {
    if card.is_some_and(|(free, _)| free < file_bytes.saturating_add(HEADROOM)) {
        return Some(Shortage::Graphics);
    }
    let short = strained.unwrap_or_else(|| mem.is_some_and(|m| m.usable() < file_bytes.saturating_add(GIB)));
    short.then_some(Shortage::Memory)
}

// A test's stand-in for the computer's memory: what is short, with the
// smaller-model setting on.
#[cfg(test)]
thread_local! {
    pub(crate) static PRETEND: std::cell::Cell<Option<Option<Shortage>>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn shortage_for(file_bytes: u64, card: Option<(u64, u64)>) -> Option<Shortage> {
    #[cfg(test)]
    if let Some(short) = PRETEND.get() {
        return short;
    }
    shortage(file_bytes, read(), memory_strained(), card)
}

/// Settings key (settings.json): use a smaller speech model while memory is low.
const SMALLER_MODEL_SETTING: &str = "smaller_model_when_low";

pub(crate) fn smaller_model_enabled() -> bool {
    #[cfg(test)]
    if PRETEND.get().is_some() {
        return true;
    }
    crate::app::settings_file::read_settings()
        .and_then(|v| v.get(SMALLER_MODEL_SETTING).and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

/// macOS keeps little memory "available" when healthy, so ask how it copes.
fn memory_strained() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        let mut level: libc::c_int = 0;
        let mut size = std::mem::size_of::<libc::c_int>();
        // SAFETY: a read-only sysctl that writes one int into `level`.
        let result = unsafe {
            libc::sysctlbyname(
                c"kern.memorystatus_vm_pressure_level".as_ptr(),
                (&mut level as *mut libc::c_int).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        // 1 is normal, 2 a warning, 4 critical.
        Some(result == 0 && level >= 2)
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// Sets what the dictation overlay says about the speech model and memory.
pub(crate) fn show_notice(model: Option<Notice>) {
    let mut notices = NOTICES.lock().unwrap_or_else(|e| e.into_inner());
    notices.0 = model;
    let now = overlay_notice(model, is_low_now());
    if notices.1 == now {
        return;
    }
    notices.1 = now;
    let wire = now.map(Notice::as_wire);
    log::info!("[MEMORY] Overlay notice: {}", wire.unwrap_or("none"));
    // Sent with the lock held, so two changes arrive in order.
    if let Some(app) = APP.get() {
        crate::app::overlay::set_low_memory(app, wire);
    }
}

/// The computer became low on memory or recovered: say so if nothing else is said.
fn refresh_notice() {
    let model = NOTICES.lock().unwrap_or_else(|e| e.into_inner()).0;
    show_notice(model);
}

/// Watches system memory and shows the tray notice while it stays low.
pub fn start_watcher(app: tauri::AppHandle) {
    let _ = APP.set(app.clone());
    if cfg!(target_os = "macos") {
        return;
    }
    std::thread::Builder::new()
        .name("low-memory-watcher".into())
        .spawn(move || {
            let mut low_readings = 0u32;
            let mut updated_at: Option<Instant> = None;
            loop {
                if let Some(mem) = read() {
                    if LOW_NOW.swap(mem.is_low(), std::sync::atomic::Ordering::Relaxed) != mem.is_low() {
                        refresh_notice();
                    }
                    if mem.is_low() {
                        crate::speech::lanes::unload_idle(Duration::ZERO);
                        low_readings += 1;
                    } else {
                        if updated_at.is_some() {
                            log::info!(
                                "[MEMORY] Memory recovered: {} free of {}",
                                gb(mem.usable()),
                                gb(mem.total)
                            );
                            updated_at = None;
                            set_notice(&app, None);
                        }
                        low_readings = 0;
                    }
                    let due = updated_at.is_none_or(|t| t.elapsed() >= UPDATE_NOTICE_EVERY);
                    if low_readings >= LOW_READINGS && due {
                        let (programs, seen) = largest_programs(3);
                        let lines = notice_lines(mem, &programs, seen);
                        if updated_at.is_none() {
                            log::warn!("[MEMORY] Low memory: {}", lines.join(" | "));
                        }
                        updated_at = Some(Instant::now());
                        set_notice(&app, Some(lines));
                    }
                }
                std::thread::sleep(CHECK_EVERY);
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_graphics_card_refuses_a_second_model() {
        // 8 GB card with a game open: 1.5 GB free.
        assert!(card_error("Cohere 2B", 2_352 * MIB, 1_536 * MIB, 8 * GIB).is_some());
        // The same card idle, and the small model beside the game.
        assert!(card_error("Cohere 2B", 2_352 * MIB, 7 * GIB, 8 * GIB).is_none());
        assert!(card_error("Nano", 528 * MIB, 1_536 * MIB, 8 * GIB).is_none());
    }

    #[test]
    fn the_overlay_puts_the_models_news_before_the_computers() {
        use Notice::*;
        assert_eq!(overlay_notice(None, false), None);
        assert_eq!(overlay_notice(None, true), Some(Slow(Shortage::Memory)));
        let smaller = Some(Smaller(Shortage::Memory));
        assert_eq!(overlay_notice(smaller, true), smaller);
        assert_eq!(overlay_notice(Some(Returned), false), Some(Returned));
        assert_eq!(overlay_notice(Some(Returned), true), Some(Slow(Shortage::Memory)));
    }

    #[test]
    fn a_load_says_which_memory_is_short() {
        let model = 2_243 * MIB;
        let mem = |available| {
            Some(SystemMemory {
                total: 15 * GIB,
                available,
                commit_available: Some(14 * GIB),
            })
        };
        let card = Some((7 * GIB, 8 * GIB));
        // The laptop load that took 51 s, then its usual 4 to 8 s ones.
        assert_eq!(shortage(model, mem(2_765 * MIB), None, card), Some(Shortage::Memory));
        assert_eq!(shortage(model, mem(4 * GIB), None, card), None);
        // A game holds the card.
        assert_eq!(
            shortage(model, mem(8 * GIB), None, Some((GIB, 8 * GIB))),
            Some(Shortage::Graphics)
        );
        // macOS: its own reading decides, not the little it calls available.
        assert_eq!(shortage(model, mem(GIB), Some(false), None), None);
        assert_eq!(shortage(model, mem(GIB), Some(true), None), Some(Shortage::Memory));
        assert_eq!(shortage(model, None, None, None), None);
    }

    #[test]
    fn integrated_graphics_need_the_whole_model_in_ram() {
        let mem = SystemMemory {
            total: 8 * GIB,
            available: 2 * GIB,
            commit_available: None,
        };
        // On its own card a 2.3 GB model streams through; in RAM it can't fit.
        assert!(room_error("m", 2_352 * MIB, true, mem).is_none());
        assert!(room_error("m", 2_352 * MIB, false, mem).is_some());
    }

    #[test]
    fn a_refused_load_is_retried_once_when_it_fits_and_not_after_an_unload() {
        let set = |file_bytes| {
            *DEFERRED.lock().unwrap() = Some(Deferred {
                file_bytes,
                on_gpu: false,
            })
        };
        // Nothing refused: nothing to retry.
        clear_deferred_load();
        assert!(!take_deferred_load_if_room());
        // Far bigger than any machine's memory: kept for later.
        set(u64::MAX / 4);
        assert!(!take_deferred_load_if_room());
        assert!(DEFERRED.lock().unwrap().is_some());
        // Fits now: retried, once.
        set(1);
        assert!(take_deferred_load_if_room());
        assert!(!take_deferred_load_if_room());
        // Unloaded on purpose: forgotten.
        set(1);
        clear_deferred_load();
        assert!(!take_deferred_load_if_room());
    }

    fn mem(available_gb: f64, commit_gb: Option<f64>) -> SystemMemory {
        let b = |g: f64| (g * GIB as f64) as u64;
        SystemMemory {
            total: b(15.3),
            available: b(available_gb),
            commit_available: commit_gb.map(b),
        }
    }

    #[test]
    fn a_model_that_fits_loads() {
        assert_eq!(room_error("Granite", 900 * MIB, true, mem(4.0, Some(6.0))), None);
        assert_eq!(room_error("Whisper", 1500 * MIB, false, mem(4.0, None)), None);
    }

    #[test]
    fn a_nearly_full_computer_refuses_with_the_numbers() {
        // The laptop that froze: 0.3 GB free, 0.9 GB left to commit.
        let error = room_error("Granite Speech", 900 * MIB, true, mem(0.31, Some(0.87))).unwrap();
        assert!(error.contains("Granite Speech"), "{error}");
        assert!(error.contains("0.3 GB free of 15.3 GB"), "{error}");
        assert!(error.contains("1.4 GB"), "{error}");
    }

    #[test]
    fn little_commit_room_refuses_even_with_free_ram() {
        assert!(room_error("Whisper", 500 * MIB, false, mem(3.0, Some(0.6))).is_some());
    }

    #[test]
    fn gpu_loads_need_less_host_memory_than_cpu_loads() {
        let big = 3 * GIB;
        assert!(room_error("Big", big, true, mem(2.0, None)).is_none());
        assert!(room_error("Big", big, false, mem(2.0, None)).is_some());
    }

    #[test]
    fn low_means_little_ram_or_little_commit_room() {
        assert!(mem(0.5, None).is_low());
        assert!(mem(3.0, Some(0.8)).is_low());
        assert!(!mem(3.0, Some(4.0)).is_low());
    }

    #[test]
    fn the_notice_names_the_largest_programs() {
        let text = notice_lines(
            mem(0.3, Some(0.9)),
            &[("python".into(), 9 * GIB), ("Code".into(), GIB)],
            14 * GIB,
        )
        .join("\n");
        assert!(text.starts_with("⚠︎ Memory low: 0.3 GB free of 15.3 GB"), "{text}");
        assert!(text.contains("python (9.0 GB), Code (1.0 GB)"), "{text}");
        assert!(!text.contains("Task Manager"), "{text}");
    }

    #[test]
    fn the_notice_says_when_it_cannot_see_the_programs_using_memory() {
        // The laptop: training run as administrator held 13 GB the app couldn't read.
        let text = notice_lines(mem(0.4, Some(1.8)), &[("msedgewebview2".into(), GIB / 5)], GIB).join("\n");
        assert!(
            text.contains("13.9 GB used by programs Task Manager can show"),
            "{text}"
        );
    }

    #[test]
    fn reads_this_computers_memory() {
        let m = read().expect("memory readable");
        assert!(m.total > 0 && m.available <= m.total);
    }
}
