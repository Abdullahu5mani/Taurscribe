//! Reads a browser's visible call pages without enabling browser scripting. What
//! the pages say is judged in `meeting_pages.rs`.
//! An unreadable or localized page remains unknown; only explicit preview/end
//! controls suppress the audio detector's result.

use super::platforms::page_key;
use accessibility_sys::{
    kAXErrorSuccess, AXUIElementCopyAttributeValue, AXUIElementCreateApplication, AXUIElementRef,
    AXUIElementSetAttributeValue, AXUIElementSetMessagingTimeout,
};
use core_foundation::{
    array::CFArray,
    base::{CFType, TCFType},
    boolean::CFBoolean,
    string::CFString,
    url::CFURL,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        LazyLock, Mutex,
    },
    time::{Duration, Instant},
};

#[cfg(test)]
pub(super) use super::pages::seed_rooms;
pub(super) use super::pages::{active_call, forget, recording_tabs, state, visible_calls};
use super::pages::{read_page, Observed, Page};

fn attribute(element: &CFType, name: &str) -> Option<CFType> {
    let key = CFString::new(name);
    let mut value = std::ptr::null();
    // CopyAttributeValue returns an owned CF object. CFType releases it on drop;
    // downcasts below check its runtime type before reading strings/arrays/URLs.
    unsafe {
        let err = AXUIElementCopyAttributeValue(
            element.as_CFTypeRef() as AXUIElementRef,
            key.as_concrete_TypeRef(),
            &mut value,
        );
        if err != kAXErrorSuccess || value.is_null() {
            return None;
        }
        Some(CFType::wrap_under_create_rule(value))
    }
}

fn string_attribute(element: &CFType, name: &str) -> Option<String> {
    attribute(element, name)?.downcast::<CFString>().map(|s| s.to_string())
}

// ---------------------------------------------------------------------------
// Page accessibility of other apps
//
// Chromium and Electron build no web tree until a client turns their page
// accessibility on, and the flag stays on for the rest of the browser's life:
// it builds accessibility trees for every page (CPU, memory), and
// AXEnhancedUserInterface also upsets window managers. This module is the one
// owner of those flags. Both readers go through it: `observe` below, and the
// meeting-record detector, whose URL lookup calls `detector_hook` instead of
// setting the flag itself. Only flags that were off are turned on, and every
// one of them is turned back off: after RESTORE_AFTER_IDLE without a reader,
// on quit (`restore_all`), and after a crash at the next launch, from the
// state file (`recover_after_crash`).

/// Chromium and Electron's own switch: web content only, no window-manager
/// side effects.
const MANUAL: &str = "AXManualAccessibility";
/// What VoiceOver sets. Gecko reads only this one; WebKit needs neither.
const ENHANCED: &str = "AXEnhancedUserInterface";
/// Either one being on means the browser's pages are already readable.
const ACCESSIBILITY_KEYS: [&str; 2] = [MANUAL, ENHANCED];
/// How long after the last reader the browser's settings are put back.
const RESTORE_AFTER_IDLE: Duration = Duration::from_secs(10);
/// How long a browser gets to build its tree before a missing web area means
/// the lighter flag isn't enough.
const ESCALATE_AFTER: Duration = Duration::from_secs(3);
/// AX messaging timeout for setting and restoring flags.
const FLAG_TIMEOUT: f32 = 0.25;

/// Browser engine, by what it needs before its pages are readable.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Engine {
    /// Safari: WebKit builds its tree when a client asks.
    WebKit,
    /// Firefox: only AXEnhancedUserInterface turns accessibility on.
    Gecko,
    /// Chrome, Edge, Brave, Arc, Vivaldi and Electron apps.
    Chromium,
}

/// The engine of the app at `path`, by its outermost `.app` bundle.
fn engine_for_path(path: &str) -> Engine {
    let path = path.to_lowercase();
    let app = path.split('/').find(|c| c.ends_with(".app")).unwrap_or_default();
    if app.starts_with("safari") {
        Engine::WebKit
    } else if app.starts_with("firefox") {
        Engine::Gecko
    } else {
        Engine::Chromium
    }
}

/// The flags tried first. Chromium gets AXEnhancedUserInterface only if the
/// lighter flag leaves its windows without a web area (see `escalate`).
fn first_keys(engine: Engine) -> &'static [&'static str] {
    match engine {
        Engine::WebKit => &[],
        Engine::Gecko => &[ENHANCED],
        Engine::Chromium => &[MANUAL],
    }
}

/// Which of `wanted` to turn on, and whether someone else (VoiceOver, another
/// tool, the user) already has page accessibility on: then nothing is set.
fn keys_to_turn_on(wanted: &[&'static str], mut is_on: impl FnMut(&str) -> Option<bool>) -> (Vec<&'static str>, bool) {
    if ACCESSIBILITY_KEYS.into_iter().any(|key| is_on(key) == Some(true)) {
        return (Vec::new(), true);
    }
    (wanted.to_vec(), false)
}

/// A browser being read, the flags this module turned on in it, and when it
/// was last needed. `changed` is `None` while the initial AX IPC is in flight
/// so `ENABLED` is never held across IPC.
struct EnabledEntry {
    last_used: Instant,
    since: Instant,
    changed: Option<Vec<&'static str>>,
    /// No escalation: someone else's flag was already on, or it was done.
    settled: bool,
    /// The restore watcher is turning its flags off. The entry stays until
    /// they are: a scan in between would read the flag as someone else's,
    /// leave it, and lose the page once it went off.
    restoring: bool,
}
type EnabledKeys = HashMap<u32, EnabledEntry>;
static ENABLED: LazyLock<Mutex<EnabledKeys>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Set once leftovers from a crashed run are restored: nothing is turned on
/// before, so a recovered flag can't be mistaken for someone else's.
static READY: AtomicBool = AtomicBool::new(false);
/// Set on quit: nothing is turned on after `restore_all`.
static CLOSED: AtomicBool = AtomicBool::new(false);
/// Serializes state-file writes so an older snapshot never lands last.
static PERSIST: Mutex<()> = Mutex::new(());

fn ax_app(pid: u32, timeout: f32) -> Option<CFType> {
    let raw = unsafe { AXUIElementCreateApplication(pid as i32) };
    if raw.is_null() {
        return None;
    }
    unsafe { AXUIElementSetMessagingTimeout(raw, timeout) };
    Some(unsafe { CFType::wrap_under_create_rule(raw as _) })
}

fn read_flag(app: &CFType, key: &str) -> Option<bool> {
    attribute(app, key)
        .and_then(|v| v.downcast::<CFBoolean>())
        .map(bool::from)
}

fn set_flag(app: &CFType, key: &str, on: bool) {
    let value = if on {
        CFBoolean::true_value()
    } else {
        CFBoolean::false_value()
    };
    unsafe {
        AXUIElementSetAttributeValue(
            app.as_CFTypeRef() as AXUIElementRef,
            CFString::new(key).as_concrete_TypeRef(),
            value.as_CFTypeRef(),
        );
    }
}

fn app_path(pid: u32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

/// When `pid` started, in microseconds since the epoch: a pid plus this names
/// one process, not whatever reuses the pid later.
fn process_started(pid: u32) -> Option<u64> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let n = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (n == size).then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

/// Starts the owner: restores what a crashed run left on, then lets the
/// detector ask for page accessibility. Off the caller's thread: restoring
/// talks to the browsers, which may hang. Not in unit tests: they must not
/// touch the user's browsers.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("browser-ax-recover".into()).spawn(|| {
            recover_after_crash();
            meeting_record::meetings::set_page_accessibility_hook(Some(detector_hook));
            READY.store(true, Ordering::SeqCst);
        });
    });
}

/// meeting-record calls this before reading a browser's tree for its URL.
extern "C" fn detector_hook(pid: i32) {
    if pid <= 0 {
        return;
    }
    // A panic must not unwind into Swift.
    let _ = std::panic::catch_unwind(|| {
        if let Some(app) = ax_app(pid as u32, FLAG_TIMEOUT) {
            enable_accessibility(pid as u32, &app);
            // The detector reads the URL right after this; an escalation
            // here shows in its next scan.
            escalate(pid as u32, &app, || probe_web_area(&app));
        }
    });
}

/// Turns the browser's page accessibility on while its tabs are being read.
fn enable_accessibility(pid: u32, app: &CFType) {
    if !READY.load(Ordering::SeqCst) || CLOSED.load(Ordering::SeqCst) {
        return;
    }
    enable_accessibility_with(
        &ENABLED,
        pid,
        || first_keys(app_path(pid).map_or(Engine::Chromium, |p| engine_for_path(&p))),
        |key| read_flag(app, key),
        |key, on| set_flag(app, key, on),
        persist,
        spawn_restore_thread,
    );
    // Quit landed while this was turning flags on: put them back too.
    if CLOSED.load(Ordering::SeqCst) {
        restore_all();
    }
}

fn enable_accessibility_with(
    enabled: &Mutex<EnabledKeys>,
    pid: u32,
    wanted: impl FnOnce() -> &'static [&'static str],
    is_enabled: impl FnMut(&str) -> Option<bool>,
    mut set_enabled: impl FnMut(&str, bool),
    persist: impl FnOnce(),
    spawn_restore: impl FnOnce(u32),
) {
    {
        let Ok(mut map) = enabled.lock() else { return };
        if let Some(entry) = map.get_mut(&pid) {
            // Being restored: the next scan after that turns them on afresh.
            if !entry.restoring {
                entry.last_used = Instant::now();
            }
            return;
        }
        map.insert(
            pid,
            EnabledEntry {
                last_used: Instant::now(),
                since: Instant::now(),
                changed: None,
                settled: false,
                restoring: false,
            },
        );
    }
    struct Cleanup<'a>(&'a Mutex<EnabledKeys>, u32, bool);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            if !self.2 {
                if let Ok(mut map) = self.0.lock() {
                    map.remove(&self.1);
                }
            }
        }
    }
    let mut cleanup = Cleanup(enabled, pid, false);
    let (changed, foreign) = keys_to_turn_on(wanted(), is_enabled);
    {
        let Ok(mut map) = enabled.lock() else { return };
        let Some(entry) = map.get_mut(&pid) else { return };
        entry.last_used = Instant::now();
        entry.since = Instant::now();
        entry.changed = Some(changed.clone());
        entry.settled = foreign;
    }
    cleanup.2 = true;
    // Recorded before it is set, so a crash in between still restores it.
    if !changed.is_empty() {
        persist();
    }
    for &key in &changed {
        set_enabled(key, true);
    }
    spawn_restore(pid);
}

/// Whether the lighter flag has had long enough to show a web area, and the
/// question hasn't been settled yet.
fn may_escalate(entry: &EnabledEntry, now: Instant) -> bool {
    !entry.settled
        && !entry.restoring
        && entry
            .changed
            .as_ref()
            .is_some_and(|changed| !changed.contains(&ENHANCED))
        && now.saturating_duration_since(entry.since) >= ESCALATE_AFTER
}

/// The element at `index` of an AX array, retained so it outlives the array
/// (traversal keeps children after their parent's array is dropped).
/// `CFArray::get` checks only the index: a NULL element is skipped here, as
/// retaining it (CFRetain(NULL)) would crash.
fn ax_child(array: &CFArray, index: isize) -> Option<CFType> {
    let ptr = *array.get(index)?;
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { CFType::wrap_under_get_rule(ptr as _) })
}

/// What a walk of a browser's windows found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WebAreaProbe {
    /// A web area: the flags set are enough.
    Found,
    /// Windows, and a complete walk found no web area: they aren't.
    Missing,
    /// No windows, or the walk ran out of time or nodes: ask again later.
    Unknown,
}

/// Bounded walk for an `AXWebArea`, for the detector's hook. Runs at most
/// once per browser that needs deciding (see `may_escalate`).
fn probe_web_area(app: &CFType) -> WebAreaProbe {
    let deadline = Instant::now() + Duration::from_millis(300);
    let mut queue = vec![(app.clone(), 0)];
    let (mut saw_window, mut visited) = (false, 0);
    while let Some((element, depth)) = queue.pop() {
        visited += 1;
        if visited > 600 || Instant::now() >= deadline {
            return WebAreaProbe::Unknown;
        }
        saw_window |= depth == 1;
        if depth > 0 && string_attribute(&element, "AXRole").as_deref() == Some("AXWebArea") {
            return WebAreaProbe::Found;
        }
        if depth >= 30 {
            continue;
        }
        let name = if depth == 0 { "AXWindows" } else { "AXChildren" };
        if let Some(array) = attribute(&element, name).and_then(|v| v.downcast::<CFArray>()) {
            for index in (0..array.len()).rev() {
                if let Some(child) = ax_child(&array, index) {
                    queue.push((child, depth + 1));
                }
            }
        }
    }
    if saw_window {
        WebAreaProbe::Missing
    } else {
        WebAreaProbe::Unknown
    }
}

/// Shared by `observe` and the detector's hook: once the lighter flag has had
/// ESCALATE_AFTER, `probe` decides it. A web area settles the browser; windows
/// without one turn AXEnhancedUserInterface on too (if off), once per browser,
/// recorded and restored like the first flag. The probe runs only while
/// undecided, so the hook walks a browser's tree once at most.
fn escalate(pid: u32, app: &CFType, probe: impl FnOnce() -> WebAreaProbe) {
    if !READY.load(Ordering::SeqCst) || CLOSED.load(Ordering::SeqCst) {
        return;
    }
    if escalate_with(
        &ENABLED,
        pid,
        Instant::now(),
        probe,
        |key| read_flag(app, key),
        |key, on| set_flag(app, key, on),
        persist,
    ) {
        log::info!("[MEETING] pid {pid}: no web area with {MANUAL}; turned {ENHANCED} on until idle");
        // Quit (`restore_all`) may have taken this browser's flags while
        // ENHANCED was being set: turn it back off rather than leave it on.
        if CLOSED.load(Ordering::SeqCst) {
            set_flag(app, ENHANCED, false);
            persist();
        }
    }
}

fn escalate_with(
    enabled: &Mutex<EnabledKeys>,
    pid: u32,
    now: Instant,
    probe: impl FnOnce() -> WebAreaProbe,
    mut is_enabled: impl FnMut(&str) -> Option<bool>,
    mut set_enabled: impl FnMut(&str, bool),
    persist: impl FnOnce(),
) -> bool {
    {
        let Ok(mut map) = enabled.lock() else { return false };
        let Some(entry) = map.get_mut(&pid).filter(|entry| may_escalate(entry, now)) else {
            return false;
        };
        // In use: the restore watcher must not take the entry while this probes.
        entry.last_used = now;
    }
    let found = probe();
    if found == WebAreaProbe::Unknown {
        return false;
    }
    {
        let Ok(mut map) = enabled.lock() else { return false };
        let Some(entry) = map.get_mut(&pid) else { return false };
        // Another caller decided while this one probed.
        if !may_escalate(entry, now) {
            return false;
        }
        entry.settled = true;
    }
    if found == WebAreaProbe::Found || is_enabled(ENHANCED) == Some(true) {
        return false;
    }
    {
        let Ok(mut map) = enabled.lock() else { return false };
        let Some(entry) = map.get_mut(&pid).filter(|entry| !entry.restoring) else {
            return false;
        };
        let Some(changed) = entry.changed.as_mut() else {
            return false;
        };
        changed.push(ENHANCED);
        entry.last_used = now;
    }
    persist();
    set_enabled(ENHANCED, true);
    // Restored meanwhile (its watcher took the entry before this flag was
    // on): turn it back off, nobody else will.
    let restored = match enabled.lock() {
        Ok(map) => map.get(&pid).is_none_or(|entry| entry.restoring),
        Err(_) => true,
    };
    if restored {
        set_enabled(ENHANCED, false);
        return false;
    }
    true
}

/// Whether the restore watcher for this pid is done waiting: the entry is
/// gone, or settled and unread for RESTORE_AFTER_IDLE.
fn restore_due(entry: Option<&EnabledEntry>, now: Instant) -> bool {
    entry.is_none_or(|entry| {
        entry.changed.is_some() && now.saturating_duration_since(entry.last_used) >= RESTORE_AFTER_IDLE
    })
}

fn spawn_restore_thread(pid: u32) {
    let _ = std::thread::Builder::new()
        .name("meet-ax-restore".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            let changed = {
                let Ok(mut enabled) = ENABLED.lock() else { return };
                if !restore_due(enabled.get(&pid), Instant::now()) {
                    continue;
                }
                // Marked, not removed, until the flags are off (see `restoring`).
                match enabled.get_mut(&pid) {
                    Some(entry) => match entry.changed.clone() {
                        Some(changed) => {
                            entry.restoring = true;
                            changed
                        }
                        None => return,
                    },
                    None => return,
                }
            };
            let any = !changed.is_empty();
            if any {
                if let Some(app) = ax_app(pid, FLAG_TIMEOUT) {
                    for key in changed {
                        set_flag(&app, key, false);
                    }
                }
            }
            if let Ok(mut enabled) = ENABLED.lock() {
                if enabled.get(&pid).is_some_and(|entry| entry.restoring) {
                    enabled.remove(&pid);
                }
            }
            if any {
                persist();
            }
            return;
        });
}

/// Removes and returns every settled entry's changed flags.
fn take_all(map: &mut EnabledKeys) -> Vec<(u32, Vec<&'static str>)> {
    let pids: Vec<u32> = map
        .iter()
        .filter(|(_, e)| e.changed.is_some())
        .map(|(&pid, _)| pid)
        .collect();
    pids.into_iter()
        .filter_map(|pid| map.remove(&pid)?.changed.map(|changed| (pid, changed)))
        .filter(|(_, changed)| !changed.is_empty())
        .collect()
}

/// On quit: turn off every flag this run turned on, and stop turning any on.
pub(super) fn restore_all() {
    CLOSED.store(true, Ordering::SeqCst);
    let taken = {
        let Ok(mut map) = ENABLED.lock() else { return };
        take_all(&mut map)
    };
    if taken.is_empty() {
        return;
    }
    for (pid, keys) in taken {
        if let Some(app) = ax_app(pid, FLAG_TIMEOUT) {
            for key in keys {
                set_flag(&app, key, false);
            }
        }
    }
    persist();
}

/// What the state file holds per browser: enough to find the same process at
/// the next launch.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
struct Record {
    pid: u32,
    started: u64,
    keys: Vec<String>,
}

fn state_path() -> Option<PathBuf> {
    Some(
        crate::app::test_profile::data_dir()
            .ok()?
            .join("browser-accessibility.json"),
    )
}

fn records_of(entries: &[(u32, Vec<&'static str>)], started: impl Fn(u32) -> Option<u64>) -> Vec<Record> {
    entries
        .iter()
        .filter(|(_, keys)| !keys.is_empty())
        .filter_map(|(pid, keys)| {
            Some(Record {
                pid: *pid,
                started: started(*pid)?,
                keys: keys.iter().map(|k| k.to_string()).collect(),
            })
        })
        .collect()
}

/// Writes which flags are on now. Called before a flag is turned on and after
/// one is turned off.
fn persist() {
    let Ok(_write) = PERSIST.lock() else { return };
    let entries: Vec<(u32, Vec<&'static str>)> = {
        let Ok(map) = ENABLED.lock() else { return };
        map.iter()
            .filter_map(|(&pid, e)| Some((pid, e.changed.clone()?)))
            .collect()
    };
    let Some(path) = state_path() else { return };
    if let Err(e) = write_records(&path, &records_of(&entries, process_started)) {
        log::warn!("[MEETING] Could not save browser accessibility state: {e}");
    }
}

fn write_records(path: &Path, records: &[Record]) -> std::io::Result<()> {
    if records.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(records).map_err(std::io::Error::other)?)?;
    std::fs::rename(tmp, path)
}

/// The flags to turn back off after a crash: those of records whose process
/// is still the same one (same pid and start time), never this process.
/// Unknown keys in the file are ignored.
fn leftovers(
    records: Vec<Record>,
    started: impl Fn(u32) -> Option<u64>,
    own_pid: u32,
) -> Vec<(u32, Vec<&'static str>)> {
    records
        .into_iter()
        .filter(|r| r.pid != own_pid && started(r.pid) == Some(r.started))
        .map(|r| {
            let keys = ACCESSIBILITY_KEYS
                .into_iter()
                .filter(|known| r.keys.iter().any(|k| k == known))
                .collect::<Vec<_>>();
            (r.pid, keys)
        })
        .filter(|(_, keys)| !keys.is_empty())
        .collect()
}

/// A previous run that crashed or was killed left these flags on.
fn recover_after_crash() {
    let Some(path) = state_path() else { return };
    let Ok(_write) = PERSIST.lock() else { return };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let records: Vec<Record> = serde_json::from_str(&text).unwrap_or_default();
    for (pid, keys) in leftovers(records, process_started, std::process::id()) {
        log::info!("[MEETING] Restoring {keys:?} left on in pid {pid} by a previous run");
        if let Some(app) = ax_app(pid, FLAG_TIMEOUT) {
            for key in keys {
                set_flag(&app, key, false);
            }
        }
    }
    let _ = std::fs::remove_file(&path);
}

pub(super) fn observe(pid: u32) -> Observed {
    let mut seen = Observed::default();
    let Some(app) = ax_app(pid, 0.1) else {
        return seen;
    };
    enable_accessibility(pid, &app);
    // Whether the lighter flag was enough (see `escalate`).
    let (mut saw_window, mut saw_web_area, mut complete) = (false, false, true);
    let deadline = Instant::now() + Duration::from_millis(800);
    let mut queue = vec![(app.clone(), None::<String>, 0)];
    let mut pages: HashMap<String, Page> = HashMap::new();
    let mut visited = 0;
    while let Some((element, mut room, depth)) = queue.pop() {
        visited += 1;
        if visited > 2000 || Instant::now() >= deadline {
            complete = false;
            break;
        }
        saw_window |= depth == 1;
        if depth > 60 {
            continue;
        }
        let role = string_attribute(&element, "AXRole").unwrap_or_default();
        if role == "AXWebArea" {
            saw_web_area = true;
            let url = attribute(&element, "AXURL").and_then(|v| {
                v.downcast::<CFURL>()
                    .map(|u| u.get_string().to_string())
                    .or_else(|| v.downcast::<CFString>().map(|s| s.to_string()))
            });
            match (url.as_deref().and_then(page_key), url) {
                (Some(key), Some(url)) => {
                    let page = pages.entry(key.clone()).or_default();
                    if page.url.is_empty() {
                        page.url = url;
                        page.title = string_attribute(&element, "AXTitle").unwrap_or_default();
                    }
                    room = Some(key);
                }
                // Teams draws parts of a call in frames with addresses of their own.
                _ if room.as_deref().is_some_and(|room| room.starts_with("teams:")) => {}
                // Other pages and their potentially similar buttons are irrelevant.
                _ => continue,
            }
        }
        if role == "AXStaticText" {
            if let Some(url) = &room {
                if let Some(text) = string_attribute(&element, "AXValue").filter(|s| !s.is_empty() && s.len() < 300) {
                    pages.entry(url.clone()).or_default().texts.push(text);
                }
            }
        }
        if role == "AXButton" {
            if let Some(url) = &room {
                for name in ["AXTitle", "AXDescription"] {
                    if let Some(label) = string_attribute(&element, name).filter(|s| !s.is_empty()) {
                        pages.entry(url.clone()).or_default().labels.push(label);
                    }
                }
            }
        }
        // The tab strip, outside every page: a tab's label says it is recording.
        if role == "AXRadioButton" && room.is_none() {
            seen.note_tab(
                ["AXTitle", "AXDescription"].map(|name| string_attribute(&element, name).unwrap_or_default()),
            );
            continue;
        }
        for name in [if depth == 0 { "AXWindows" } else { "AXChildren" }] {
            if let Some(array) = attribute(&element, name).and_then(|v| v.downcast::<CFArray>()) {
                for index in (0..array.len()).rev() {
                    let Some(child) = ax_child(&array, index) else {
                        continue;
                    };
                    queue.push((child, room.clone(), depth + 1));
                }
            }
        }
    }
    escalate(pid, &app, || match (saw_web_area, saw_window && complete) {
        (true, _) => WebAreaProbe::Found,
        (false, true) => WebAreaProbe::Missing,
        (false, false) => WebAreaProbe::Unknown,
    });
    seen.rooms = pages.into_iter().map(|(id, page)| read_page(pid, id, page)).collect();
    seen
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn enabling_one_browser_does_not_hold_the_lock_across_ax_ipc() {
        use std::sync::{Arc, Barrier};
        let enabled = Arc::new(Mutex::new(EnabledKeys::new()));
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        let t_enabled = enabled.clone();
        let t_entered = entered.clone();
        let t_release = release.clone();
        let slow = std::thread::spawn(move || {
            enable_accessibility_with(
                &t_enabled,
                101,
                || first_keys(Engine::Chromium),
                |key| {
                    if key == ACCESSIBILITY_KEYS[0] {
                        t_entered.wait();
                        t_release.wait();
                    }
                    Some(false)
                },
                |_, _| {},
                || {},
                |_| {},
            );
        });

        entered.wait();

        let mut second_set = Vec::new();
        let mut restored_pid = None;
        let persisted = std::cell::Cell::new(0);
        enable_accessibility_with(
            &enabled,
            202,
            || first_keys(Engine::Gecko),
            |_| {
                assert!(enabled.try_lock().is_ok(), "ENABLED must not be held during AX read");
                Some(false)
            },
            |key, on| {
                assert!(enabled.try_lock().is_ok(), "ENABLED must not be held during AX set");
                assert_eq!(persisted.get(), 1, "a flag is recorded before it is set");
                second_set.push((key.to_string(), on));
            },
            || persisted.set(persisted.get() + 1),
            |pid| restored_pid = Some(pid),
        );
        assert_eq!(second_set, vec![(ENHANCED.to_string(), true)]);
        assert_eq!(restored_pid, Some(202));

        // A concurrent call for the in-flight pid neither blocks nor repeats AX IPC.
        enable_accessibility_with(
            &enabled,
            101,
            || panic!("in-flight pid should not pick flags again"),
            |_| panic!("in-flight pid should not re-run AX read"),
            |_, _| panic!("in-flight pid should not re-run AX write"),
            || panic!("in-flight pid should not persist"),
            |_| panic!("in-flight pid should not spawn a second restore thread"),
        );

        release.wait();
        slow.join().unwrap();

        let map = enabled.lock().unwrap();
        assert_eq!(map[&101].changed.as_deref(), Some(&[MANUAL][..]));
        assert_eq!(map[&202].changed.as_deref(), Some(&[ENHANCED][..]));
    }

    #[test]
    fn chromium_gets_the_lighter_flag_and_safari_none() {
        assert_eq!(
            engine_for_path("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            Engine::Chromium
        );
        assert_eq!(
            engine_for_path("/Applications/Arc.app/Contents/MacOS/Arc"),
            Engine::Chromium
        );
        assert_eq!(
            engine_for_path("/Applications/Safari.app/Contents/MacOS/Safari"),
            Engine::WebKit
        );
        assert_eq!(
            engine_for_path("/Applications/Safari Technology Preview.app/Contents/MacOS/Safari Technology Preview"),
            Engine::WebKit
        );
        assert_eq!(
            engine_for_path("/Applications/Firefox.app/Contents/MacOS/firefox"),
            Engine::Gecko
        );
        // Only the outermost bundle counts, not one nested inside it.
        assert_eq!(
            engine_for_path("/Applications/Slack.app/Contents/Frameworks/Safari Helper.app/x"),
            Engine::Chromium
        );
        assert_eq!(first_keys(Engine::Chromium), &[MANUAL]);
        assert_eq!(first_keys(Engine::Gecko), &[ENHANCED]);
        assert!(first_keys(Engine::WebKit).is_empty());
    }

    #[test]
    fn a_flag_someone_else_turned_on_is_never_touched() {
        // VoiceOver's AXEnhancedUserInterface already makes pages readable.
        assert_eq!(keys_to_turn_on(&[MANUAL], |key| Some(key == ENHANCED)), (vec![], true));
        assert_eq!(keys_to_turn_on(&[MANUAL], |key| Some(key == MANUAL)), (vec![], true));
        // Unreadable (unsupported) counts as off.
        assert_eq!(keys_to_turn_on(&[MANUAL], |_| None), (vec![MANUAL], false));
        assert_eq!(keys_to_turn_on(&[], |_| Some(false)), (vec![], false));

        let enabled = Mutex::new(EnabledKeys::new());
        enable_accessibility_with(
            &enabled,
            7,
            || first_keys(Engine::Chromium),
            |key| Some(key == MANUAL),
            |_, _| panic!("nothing is set when the browser is already readable"),
            || panic!("nothing to record"),
            |_| {},
        );
        let entry = &enabled.lock().unwrap()[&7];
        assert_eq!(entry.changed.as_deref(), Some(&[][..]));
        assert!(entry.settled, "no escalation over someone else's flag");
    }

    fn entry(changed: Option<Vec<&'static str>>, settled: bool, at: Instant) -> EnabledEntry {
        EnabledEntry {
            last_used: at,
            since: at,
            changed,
            settled,
            restoring: false,
        }
    }

    #[test]
    fn escalation_adds_enhanced_once_and_only_after_the_grace_period() {
        let t0 = Instant::now();
        let later = t0 + ESCALATE_AFTER;
        assert!(!may_escalate(&entry(Some(vec![MANUAL]), false, t0), t0));
        assert!(may_escalate(&entry(Some(vec![MANUAL]), false, t0), later));
        // Safari starts with nothing turned on; it escalates too if it needs to.
        assert!(may_escalate(&entry(Some(vec![]), false, t0), later));
        assert!(!may_escalate(&entry(Some(vec![MANUAL]), true, t0), later));
        assert!(!may_escalate(&entry(Some(vec![ENHANCED]), false, t0), later));
        assert!(!may_escalate(&entry(None, false, t0), later));

        let enabled = Mutex::new(EnabledKeys::new());
        enabled.lock().unwrap().insert(9, entry(Some(vec![MANUAL]), false, t0));
        let mut set = Vec::new();
        let persisted = std::cell::Cell::new(false);
        assert!(escalate_with(
            &enabled,
            9,
            later,
            || WebAreaProbe::Missing,
            |_| Some(false),
            |k, on| {
                assert!(persisted.get(), "recorded before it is set");
                set.push((k.to_string(), on));
            },
            || persisted.set(true),
        ));
        assert_eq!(set, vec![(ENHANCED.to_string(), true)]);
        assert_eq!(
            enabled.lock().unwrap()[&9].changed.as_deref(),
            Some(&[MANUAL, ENHANCED][..])
        );
        // Once only.
        assert!(!escalate_with(
            &enabled,
            9,
            later,
            || panic!("decided"),
            |_| panic!(),
            |_, _| panic!(),
            || panic!()
        ));

        // Already on (someone else's): marked done, nothing recorded or set.
        enabled.lock().unwrap().insert(10, entry(Some(vec![MANUAL]), false, t0));
        assert!(!escalate_with(
            &enabled,
            10,
            later,
            || WebAreaProbe::Missing,
            |_| Some(true),
            |_, _| panic!(),
            || panic!()
        ));
        assert_eq!(enabled.lock().unwrap()[&10].changed.as_deref(), Some(&[MANUAL][..]));
        assert!(enabled.lock().unwrap()[&10].settled);
    }

    #[test]
    fn the_detector_hook_probes_once_after_the_grace_period_and_escalates_on_a_missing_web_area() {
        let t0 = Instant::now();
        let later = t0 + ESCALATE_AFTER;
        let enabled = Mutex::new(EnabledKeys::new());
        enabled.lock().unwrap().insert(1, entry(Some(vec![MANUAL]), false, t0));

        // Within the grace period the tree is not walked at all.
        assert!(!escalate_with(
            &enabled,
            1,
            t0,
            || panic!("too early to probe"),
            |_| panic!(),
            |_, _| panic!(),
            || panic!()
        ));
        // No windows, or a truncated walk: undecided, asked again next scan.
        assert!(!escalate_with(
            &enabled,
            1,
            later,
            || WebAreaProbe::Unknown,
            |_| panic!(),
            |_, _| panic!(),
            || panic!()
        ));
        assert!(!enabled.lock().unwrap()[&1].settled);
        // A web area: the light flag is enough; settled, never probed again.
        assert!(!escalate_with(
            &enabled,
            1,
            later,
            || WebAreaProbe::Found,
            |_| panic!(),
            |_, _| panic!(),
            || panic!()
        ));
        assert!(enabled.lock().unwrap()[&1].settled);
        assert_eq!(enabled.lock().unwrap()[&1].changed.as_deref(), Some(&[MANUAL][..]));
        assert!(!escalate_with(
            &enabled,
            1,
            later,
            || panic!("settled"),
            |_| panic!(),
            |_, _| panic!(),
            || panic!()
        ));

        // Windows without a web area: escalated, recorded, then set.
        enabled.lock().unwrap().insert(2, entry(Some(vec![MANUAL]), false, t0));
        let order = std::cell::RefCell::new(Vec::new());
        assert!(escalate_with(
            &enabled,
            2,
            later,
            || WebAreaProbe::Missing,
            |_| Some(false),
            |k, on| order.borrow_mut().push(format!("set {k} {on}")),
            || order.borrow_mut().push("persist".into()),
        ));
        assert_eq!(
            *order.borrow(),
            vec!["persist".to_string(), format!("set {ENHANCED} true")]
        );
        assert_eq!(
            enabled.lock().unwrap()[&2].changed.as_deref(),
            Some(&[MANUAL, ENHANCED][..])
        );
        // Restore (idle or quit) then turns both off.
        let mut map = std::mem::take(&mut *enabled.lock().unwrap());
        let mut taken = take_all(&mut map);
        taken.sort();
        assert_eq!(taken, vec![(1, vec![MANUAL]), (2, vec![MANUAL, ENHANCED])]);
    }

    #[test]
    fn restore_waits_for_idle_and_quit_takes_every_settled_browser() {
        let t0 = Instant::now();
        assert!(restore_due(None, t0));
        assert!(!restore_due(Some(&entry(Some(vec![MANUAL]), false, t0)), t0));
        assert!(restore_due(
            Some(&entry(Some(vec![MANUAL]), false, t0)),
            t0 + RESTORE_AFTER_IDLE
        ));
        // In flight: its enabler owns it until the flags are known.
        assert!(!restore_due(Some(&entry(None, false, t0)), t0 + RESTORE_AFTER_IDLE));

        let mut map = EnabledKeys::new();
        map.insert(1, entry(Some(vec![MANUAL]), false, t0));
        map.insert(2, entry(Some(vec![]), true, t0));
        map.insert(3, entry(None, false, t0));
        map.insert(4, entry(Some(vec![MANUAL, ENHANCED]), true, t0));
        let mut taken = take_all(&mut map);
        taken.sort();
        assert_eq!(taken, vec![(1, vec![MANUAL]), (4, vec![MANUAL, ENHANCED])]);
        // Only the in-flight entry is left; nothing else would be restored twice.
        assert_eq!(map.keys().copied().collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn crash_leftovers_are_restored_only_in_the_same_process() {
        let started = |pid: u32| match pid {
            10 => Some(1_000),
            11 => Some(2_000),
            12 => Some(3_000),
            _ => None,
        };
        let record = |pid, started, keys: &[&str]| Record {
            pid,
            started,
            keys: keys.iter().map(|k| k.to_string()).collect(),
        };
        let records = vec![
            record(10, 1_000, &[MANUAL]),
            // Pid reused by another process.
            record(11, 1_500, &[MANUAL]),
            // Process gone.
            record(13, 4_000, &[ENHANCED]),
            // Unknown keys from a tampered file are never written.
            record(12, 3_000, &["AXSomethingElse", ENHANCED]),
            // This process.
            record(99, 5_000, &[MANUAL]),
        ];
        let own = |pid: u32| if pid == 99 { Some(5_000) } else { started(pid) };
        assert_eq!(
            leftovers(records, own, 99),
            vec![(10, vec![MANUAL]), (12, vec![ENHANCED])]
        );
        assert!(leftovers(vec![record(12, 3_000, &["AXSomethingElse"])], started, 99).is_empty());

        // Only flags this run turned on are recorded; a pid that is gone is dropped.
        let entries = vec![(10, vec![MANUAL]), (11, vec![]), (13, vec![ENHANCED])];
        assert_eq!(records_of(&entries, started), vec![record(10, 1_000, &[MANUAL])]);
    }

    #[test]
    fn state_file_round_trips_and_is_removed_when_nothing_is_on() {
        let dir = std::env::temp_dir().join(format!("taurscribe-ax-state-{}", std::process::id()));
        let path = dir.join("browser-accessibility.json");
        let records = vec![Record {
            pid: 10,
            started: 1_000,
            keys: vec![MANUAL.into()],
        }];
        write_records(&path, &records).unwrap();
        let read: Vec<Record> = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(read, records);
        write_records(&path, &[]).unwrap();
        assert!(!path.exists());
        write_records(&path, &[]).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// E-11: while the restore watcher turns a browser's flags off, a scan
    /// neither re-reads them (it would take the flag as someone else's and
    /// stay blind once it went off) nor escalates.
    #[test]
    fn a_browser_being_restored_is_left_alone_until_its_flags_are_off() {
        let t0 = Instant::now();
        let enabled = Mutex::new(EnabledKeys::new());
        let mut restoring = entry(Some(vec![MANUAL]), false, t0);
        restoring.restoring = true;
        enabled.lock().unwrap().insert(5, restoring);
        enable_accessibility_with(
            &enabled,
            5,
            || panic!("no flags picked while restoring"),
            |_| panic!("no AX read while restoring"),
            |_, _| panic!("no AX write while restoring"),
            || panic!("nothing to record"),
            |_| panic!("no second restore watcher"),
        );
        let later = t0 + ESCALATE_AFTER;
        assert!(!may_escalate(&enabled.lock().unwrap()[&5], later));
        assert!(!escalate_with(
            &enabled,
            5,
            later,
            || panic!("not probed"),
            |_| panic!(),
            |_, _| panic!(),
            || panic!()
        ));
        assert!(enabled.lock().unwrap()[&5].restoring);
        // Once the watcher has removed it, the next scan turns the flag on afresh.
        enabled.lock().unwrap().remove(&5);
        let mut set = Vec::new();
        enable_accessibility_with(
            &enabled,
            5,
            || first_keys(Engine::Chromium),
            |_| Some(false),
            |key, on| set.push((key.to_string(), on)),
            || {},
            |_| {},
        );
        assert_eq!(set, vec![(MANUAL.to_string(), true)]);
    }

    /// E-11: escalating counts as use (the watcher waits), and a flag set just
    /// as the watcher took the entry is turned back off, never left on.
    #[test]
    fn escalation_keeps_the_entry_alive_and_undoes_a_flag_set_after_a_restore() {
        let t0 = Instant::now();
        let later = t0 + RESTORE_AFTER_IDLE;
        let enabled = Mutex::new(EnabledKeys::new());
        enabled.lock().unwrap().insert(8, entry(Some(vec![MANUAL]), false, t0));
        assert!(restore_due(enabled.lock().unwrap().get(&8), later), "idle since t0");
        assert!(escalate_with(
            &enabled,
            8,
            later,
            || WebAreaProbe::Missing,
            |_| Some(false),
            |_, _| {},
            || {}
        ));
        assert!(!restore_due(enabled.lock().unwrap().get(&8), later), "just used");
        assert!(restore_due(enabled.lock().unwrap().get(&8), later + RESTORE_AFTER_IDLE));

        // The watcher marks the entry while ENHANCED is being set.
        enabled.lock().unwrap().insert(9, entry(Some(vec![MANUAL]), false, t0));
        let set = std::cell::RefCell::new(Vec::new());
        let escalated = escalate_with(
            &enabled,
            9,
            later,
            || WebAreaProbe::Missing,
            |_| Some(false),
            |key, on| {
                set.borrow_mut().push((key.to_string(), on));
                if on {
                    enabled.lock().unwrap().get_mut(&9).unwrap().restoring = true;
                }
            },
            || {},
        );
        assert!(!escalated);
        assert_eq!(
            *set.borrow(),
            vec![(ENHANCED.to_string(), true), (ENHANCED.to_string(), false)]
        );
        // Same when the entry is already gone (removed by the watcher or quit).
        enabled.lock().unwrap().insert(10, entry(Some(vec![MANUAL]), false, t0));
        let set = std::cell::RefCell::new(Vec::new());
        assert!(!escalate_with(
            &enabled,
            10,
            later,
            || WebAreaProbe::Missing,
            |_| Some(false),
            |key, on| {
                set.borrow_mut().push((key.to_string(), on));
                if on {
                    enabled.lock().unwrap().remove(&10);
                }
            },
            || {},
        ));
        assert_eq!(
            *set.borrow(),
            vec![(ENHANCED.to_string(), true), (ENHANCED.to_string(), false)]
        );
    }

    /// B-05: a NULL element in an AX array is skipped, not retained.
    #[test]
    fn a_null_ax_array_element_is_skipped_not_retained() {
        use std::ffi::c_void;
        #[link(name = "CoreFoundation", kind = "framework")]
        extern "C" {
            fn CFArrayCreate(
                allocator: *const c_void,
                values: *const *const c_void,
                num_values: isize,
                callbacks: *const c_void,
            ) -> *const c_void;
        }
        let window = CFString::new("AXWindow");
        let values: [*const c_void; 2] = [std::ptr::null(), window.as_CFTypeRef()];
        // No callbacks: the array neither retains nor checks its values.
        let raw = unsafe { CFArrayCreate(std::ptr::null(), values.as_ptr(), 2, std::ptr::null()) };
        assert!(!raw.is_null());
        let array: CFArray = unsafe { CFArray::wrap_under_create_rule(raw as _) };
        assert!(
            array.get(0).is_some_and(|p| p.is_null()),
            "CFArray::get hands back the NULL"
        );
        assert!(ax_child(&array, 0).is_none());
        let child = ax_child(&array, 1).expect("a real element is kept");
        assert_eq!(
            child.downcast::<CFString>().map(|s| s.to_string()).as_deref(),
            Some("AXWindow")
        );
        assert!(ax_child(&array, 2).is_none(), "past the end");
    }

    #[test]
    fn this_process_start_time_is_stable() {
        let own = process_started(std::process::id());
        assert!(own.is_some());
        assert_eq!(own, process_started(std::process::id()));
    }
}
