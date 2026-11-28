use crate::lock::Recover as _;
use crate::AudioState;
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use tauri::{AppHandle, Emitter, Manager};

#[cfg(target_os = "macos")]
#[path = "meeting_browser.rs"]
mod browser_activity;

#[path = "meeting_platforms.rs"]
mod platforms;

#[path = "meeting_scan.rs"]
mod scan;

pub use platforms::classify_meeting_url;
pub(super) use platforms::google_meet_room_id;
pub(crate) use platforms::{display_name, waits_for_others};
use platforms::{is_browser, untitled_call_name};
#[cfg(target_os = "macos")]
use platforms::{scriptable_browser, TabScript};
#[cfg(any(target_os = "macos", target_os = "windows", test))]
use platforms::{is_audio_utility, is_catalogued_app, is_remote_desktop};
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use platforms::linux_process_platform;


/// What a browser tab's own call controls say about a Meet or Zoom page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BrowserCall {
    /// Not a page whose controls are read (another platform, browser or OS).
    NotRead,
    /// Read, but neither the in-call nor the pre-join controls were found yet
    /// (page still loading, accessibility tree not built, localized labels).
    Unknown,
    /// Leave-call controls: the user is in the call.
    Live,
    /// Join controls: a pre-join or left-call page.
    Lobby,
}

impl BrowserCall {
    fn label(self) -> &'static str {
        match self {
            BrowserCall::NotRead => "not read",
            BrowserCall::Unknown => "unconfirmed",
            BrowserCall::Live => "in call",
            BrowserCall::Lobby => "pre-join",
        }
    }
}

fn browser_call_state(pid: u32, app_name: &str, url: &str, platform: &str) -> BrowserCall {
    // Call controls are read over Accessibility, which every macOS browser
    // exposes (an unreadable page stays unknown and suppresses nothing).
    #[cfg(target_os = "macos")]
    if matches!(platform, "meet" | "zoom")
        && (scriptable_browser(app_name).is_some() || app_name.to_lowercase().starts_with("firefox"))
    {
        return match browser_activity::state(pid, url) {
            Some(true) => BrowserCall::Live,
            Some(false) => BrowserCall::Lobby,
            None => BrowserCall::Unknown,
        };
    }
    let _ = (pid, app_name, url, platform);
    BrowserCall::NotRead
}

/// Explicit live controls outrank an incomplete audio-only browser score, and
/// explicit lobbies are excluded. A page whose controls were read but not
/// recognised is only offered, never auto-recorded: Meet's pre-join page holds
/// the mic for its preview and has the meeting's name in its title, so without
/// the Leave button it looks exactly like the call.
fn apply_browser_call_state(info: &mut MeetingInfo, call: BrowserCall) -> bool {
    if matches!(info.platform.as_str(), "meet" | "zoom")
        && classify_meeting_url(&info.url) == Some(info.platform.as_str())
    {
        match call {
            BrowserCall::Live => {
                info.confidence = info.confidence.max(90);
                info.should_record = true;
                if info.title.trim().is_empty() {
                    info.title = if info.platform == "zoom" { "Zoom" } else { "Google Meet" }.into();
                }
                return false;
            }
            BrowserCall::Lobby => return true,
            BrowserCall::Unknown => info.should_record = false,
            BrowserCall::NotRead => {}
        }
    }
    is_prejoin_window_title(&info.title)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingInfo {
    pub pid: u32,
    pub app_name: String,
    pub title: String,
    pub url: String,
    pub platform: String,
    pub confidence: i32,
    pub should_record: bool,
    pub is_using_mic: bool,
    pub is_playing_audio: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingDetectionStatus {
    pub is_watching: bool,
    pub supported: bool,
    pub active_meetings: Vec<MeetingInfo>,
}

/// settings.json key: whether calls are detected (default on). Written by the
/// frontend (Settings → Meetings).
pub const DETECTION_KEY: &str = "meeting_detection_enabled";

/// Whether settings.json leaves call detection on.
pub fn detection_enabled(settings: Option<&serde_json::Value>) -> bool {
    settings.and_then(|v| v.get(DETECTION_KEY)?.as_bool()).unwrap_or(true)
}

fn is_test_fixture(info: &MeetingInfo) -> bool {
    crate::control_server::is_test_mode() && (info.pid == 99999 || info.platform == "local_lab")
}

/// Suppresses false alarms when a meeting app is merely in a pre-join lobby or
/// device check dialog (e.g. testing the microphone before entering the call).
pub fn is_prejoin_window_title(title: &str) -> bool {
    let lower = title.to_lowercase();
    lower.contains("waiting room")
        || lower.contains("choose one meeting option")
        || lower == "joining..."
        || lower.starts_with("joining ")
        || lower.contains("pre-meeting")
        || lower.contains("preview audio")
        || lower.contains("ready to join?")
        || lower.contains("choose your audio")
        || lower.contains("join conversation")
        || lower.contains("meeting lobby")
        || lower == "meeting join"
        || lower.starts_with("meeting join |")
        || lower == "google meet"
        || lower == "meet"
}

/// A call the detector already knows keeps its name, link and platform when the
/// same process is next reported as a generic browser call. Closing other tabs
/// can hide the call's tab from a scan, and a changed platform reads as a
/// different call: the recording would stop and start again.
fn keep_call_identity(known: &MeetingInfo, mut update: MeetingInfo) -> MeetingInfo {
    let generic = |p: &str| matches!(p, "browser" | "other" | "unknown" | "");
    if known.pid == update.pid && generic(&update.platform) && !generic(&known.platform) {
        log::info!(
            "[MEETING] Kept '{}' ({}) for {} (pid: {}): it was seen as a {} call '{}'",
            known.title, known.platform, known.app_name, known.pid, update.platform, update.title
        );
        update.platform = known.platform.clone();
        update.title = known.title.clone();
        update.url = known.url.clone();
    }
    update
}

/// Discord plays sound outside calls (notification pings, voice messages,
/// videos and streams in channels), and that alone scores as a call. In a
/// voice channel it holds the microphone, so without the mic it is no call.
/// Applies to the app and to discord.com in a browser.
fn is_idle_chat_audio(info: &MeetingInfo) -> bool {
    info.platform == "discord" && !info.is_using_mic
}

/// Whether a browser's call pages are worth reading: it is the app of a call
/// already known (a muted call keeps going without the mic), or it holds the
/// microphone now (checked last; it lists processes).
#[cfg(any(target_os = "macos", test))]
fn probes_browser(browser: &str, cached_apps: &[String], holds_mic: impl FnOnce() -> bool) -> bool {
    cached_apps.iter().any(|app| app == browser) || holds_mic()
}

/// A call in a browser whose tab can't be seen for a moment (another tab or
/// window in front, the window minimised, an audio router such as FineTune
/// replaying the browser's sound) is still live while that browser keeps the
/// microphone open: leaving a Meet, Zoom, Teams or Webex web call releases it.
/// Explicit lobby and "you left" pages still end the call at once.
fn web_call_outlives_scan(m: &MeetingInfo) -> bool {
    m.should_record
        && is_browser(&m.app_name)
        && (matches!(m.platform.as_str(), "meet" | "zoom" | "teams" | "webex")
            || classify_meeting_url(&m.url).is_some())
}

/// How long an app outside the catalogue must hold the mic while playing audio
/// before it is offered as a call. Skips a voice tool's brief capture or an
/// app's microphone check.
#[cfg(any(target_os = "macos", target_os = "windows"))]
const OTHER_APP_CALL_MIN: std::time::Duration = std::time::Duration::from_secs(5);

/// The name to show for a call in an app outside the catalogue, or `None` when
/// the process is part of the OS rather than an app the user runs: on macOS
/// only `.app` bundles count (FaceTime and phone calls run in `avconferenced`),
/// on Windows anything outside the Windows directory.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn other_call_app_name(process_name: &str, app: &std::path::Path, exe: &std::path::Path) -> Option<String> {
    let stem = |p: &std::path::Path| {
        p.file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
    };
    if process_name == "avconferenced" {
        return Some("FaceTime".to_string());
    }
    if app.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")) {
        return stem(app);
    }
    if exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
        let windir = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
        let lower = |p: &std::path::Path| p.to_string_lossy().to_lowercase();
        if lower(exe).starts_with(&lower(&windir)) {
            return None;
        }
        return stem(exe);
    }
    None
}

/// A change to the cached calls, for the tray and the windows.
enum CallNews {
    Detected(MeetingInfo),
    Changed(MeetingInfo),
    Ended(MeetingInfo),
}

/// Tells the tray and the windows about changes to the cached calls. Called
/// with the cache unlocked: tray updates and the window checks behind a call
/// notification wait for the main thread, and the main thread can itself be
/// waiting for the cache (the tray menu, a settings command), which would
/// leave both stuck.
fn publish(app: &AppHandle, cache: &Mutex<Vec<MeetingInfo>>, news: Vec<CallNews>) {
    if news.is_empty() {
        return;
    }
    let top = top_meeting(&cache.lock_or_recover());
    sync_detector_tray(app, top.as_ref());
    for item in news {
        match item {
            CallNews::Detected(m) => {
                let _ = app.emit(crate::events::MEETING_DETECTED, &m);
                crate::call_alert::call_detected(app, &m);
            }
            CallNews::Changed(m) => {
                let _ = app.emit(crate::events::MEETING_CHANGED, &m);
            }
            CallNews::Ended(m) => {
                let _ = app.emit(crate::events::MEETING_ENDED, &m);
            }
        }
    }
}

/// Removes and returns the cached calls of a process: empty when it had none,
/// so a call is only reported ended once.
fn take_pid(cache: &mut Vec<MeetingInfo>, pid: u32) -> Vec<MeetingInfo> {
    let mut removed = Vec::new();
    cache.retain(|m| {
        if m.pid == pid {
            removed.push(m.clone());
            false
        } else {
            true
        }
    });
    removed
}

pub fn sync_detector_tray(app: &AppHandle, meeting: Option<&MeetingInfo>) {
    if let Some(state) = app.try_state::<AudioState>() {
        let is_recording = state.recording_handle.lock().map(|h| h.is_some()).unwrap_or(false);
        let loaded = state.model_loaded.load(Ordering::Relaxed);
        let paused = state.recording_paused.load(Ordering::Relaxed);
        let app_state = if is_recording && paused {
            crate::types::AppState::Paused
        } else if is_recording {
            crate::types::AppState::Recording
        } else {
            crate::types::AppState::Ready
        };

        crate::meeting_ignore::set_tray_call(meeting);
        let plat = meeting.map(|m| m.platform.as_str());
        let pid = meeting.map(|m| m.pid);
        let proc = meeting.map(|m| m.app_name.as_str());

        let _ = crate::tray::update_tray_icon_with_meeting(app, app_state, plat, proc, pid);
        let meeting_info = plat.zip(pid);
        crate::tray::update_tray_menu(app, loaded, meeting_info, is_recording);
    }
}

// ── Public Manager ──────────────────────────────────────────────────────────

/// How often the reconciliation scan runs. It also finds a browser call going
/// live after its lobby (no audio change for the watcher to react to), so it
/// sets how soon auto-record starts; and with `REAPER_MISSES_BEFORE_END`, how
/// soon a call the watcher missed ending is reported: both within ~5 s.
const RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1250);

/// Reconciliation scans (`RECONCILE_INTERVAL` apart) a cached meeting must be
/// missing from before it is reported as ended.
const REAPER_MISSES_BEFORE_END: u32 = 2;

/// The meeting the tray shows: the one `prioritize_meetings` puts first. The
/// cache itself stays in detection order, so its first entry can be an unknown
/// app holding the mic while a real call is also running.
fn top_meeting(meetings: &[MeetingInfo]) -> Option<MeetingInfo> {
    meetings.iter().min_by_key(|m| meeting_priority(m)).cloned()
}

/// Closes a call after two misses, adopts a newly live scan, and promotes an offered call whose page now shows in-call controls.
fn reconcile(
    cache: &mut Vec<MeetingInfo>,
    scanned: &[MeetingInfo],
    mic_held: &std::collections::HashSet<u32>,
    missed_scans: &mut std::collections::HashMap<u32, u32>,
) -> Reconciled {
    let mut closed = Vec::new();
    cache.retain(|cached| {
        if still_scanned(scanned, cached) || mic_held.contains(&cached.pid) || is_test_fixture(cached) {
            missed_scans.remove(&cached.pid);
            return true;
        }
        let misses = missed_scans.entry(cached.pid).or_insert(0);
        *misses += 1;
        if *misses < REAPER_MISSES_BEFORE_END {
            return true;
        }
        missed_scans.remove(&cached.pid);
        closed.push(cached.clone());
        false
    });
    let mut adopted = Vec::new();
    let mut promoted = Vec::new();
    for s in scanned {
        let live = s.should_record || s.confidence >= 70;
        let known = cache
            .iter_mut()
            .find(|c| c.pid == s.pid || (c.app_name == s.app_name && c.platform == s.platform));
        match known {
            // An offered call whose page now shows its in-call controls (the
            // user joined from the pre-join page): it can be auto-recorded now.
            // Never the reverse, so a flicker can't cancel a recording's start.
            Some(c) if s.should_record && !c.should_record => {
                *c = s.clone();
                promoted.push(s.clone());
            }
            Some(_) => {}
            None if live => {
                cache.push(s.clone());
                adopted.push(s.clone());
            }
            None => {}
        }
    }
    Reconciled {
        closed,
        adopted,
        promoted,
    }
}

/// What one reconciliation changed in the cache of calls.
struct Reconciled {
    closed: Vec<MeetingInfo>,
    adopted: Vec<MeetingInfo>,
    promoted: Vec<MeetingInfo>,
}

/// Removes the cached calls on sites the user ignores and returns them.
/// Test fixtures stay.
fn take_ignored(cache: &mut Vec<MeetingInfo>) -> Vec<MeetingInfo> {
    let mut dropped = Vec::new();
    cache.retain(|m| {
        if is_test_fixture(m) || !crate::meeting_ignore::is_ignored(m) {
            return true;
        }
        log::info!(
            "[MEETING ENDED] On a site you ignore: {} - '{}' (pid: {})",
            m.app_name,
            m.title,
            m.pid
        );
        dropped.push(m.clone());
        false
    });
    dropped
}

fn still_scanned(scanned: &[MeetingInfo], cached: &MeetingInfo) -> bool {
    scanned.iter().any(|s| {
        s.pid == cached.pid
            || (s.app_name == cached.app_name && s.platform == cached.platform && !cached.platform.is_empty())
    })
}

fn meeting_priority(m: &MeetingInfo) -> (bool, std::cmp::Reverse<i32>) {
    (!m.should_record, std::cmp::Reverse(m.confidence))
}

fn prioritize_meetings(meetings: &mut [MeetingInfo]) {
    // A known call takes precedence over an unknown app that merely holds a
    // microphone and plays audio.
    meetings.sort_by_key(meeting_priority);
}

pub struct MeetingDetectorManager {
    explicit_scan_count: Arc<std::sync::atomic::AtomicU64>,
    active_meetings: Arc<Mutex<Vec<MeetingInfo>>>,
    watcher_handle: Arc<Mutex<Option<scan::platform_impl::WatcherHandle>>>,
    is_watching: Arc<AtomicBool>,
    /// Bumped by every start and stop; a reaper loop runs only while it holds
    /// the latest value (see `ReaperTicket`).
    reaper_generation: Arc<std::sync::atomic::AtomicU64>,
}

/// A reconciliation loop's claim to keep running. It lapses when detection
/// stops or another loop starts, so stopping and starting again within one
/// sleep can't leave two loops reconciling (and ending calls) side by side.
struct ReaperTicket {
    watching: Arc<AtomicBool>,
    generation: Arc<std::sync::atomic::AtomicU64>,
    mine: u64,
}

impl ReaperTicket {
    fn live(&self) -> bool {
        self.watching.load(Ordering::SeqCst) && self.generation.load(Ordering::SeqCst) == self.mine
    }
}

/// The apps of the cached calls: their browsers' call pages are read even
/// when they don't hold the mic (a muted call).
fn cached_call_apps(cache: &Mutex<Vec<MeetingInfo>>) -> Vec<String> {
    cache.lock_or_recover().iter().map(|m| m.app_name.clone()).collect()
}

impl Default for MeetingDetectorManager {
    fn default() -> Self {
        Self::new()
    }
}

impl MeetingDetectorManager {
    pub fn new() -> Self {
        Self {
            explicit_scan_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            active_meetings: Arc::new(Mutex::new(Vec::new())),
            watcher_handle: Arc::new(Mutex::new(None)),
            is_watching: Arc::new(AtomicBool::new(false)),
            reaper_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    /// Perform a synchronous scan of running audio processes and windows.
    pub fn scan(&self) -> Vec<MeetingInfo> {
        self.explicit_scan_count.fetch_add(1, Ordering::Relaxed);
        // With detection off nothing would ever end a call put in the cache
        // here (no watcher, no reaper): it would stay on the banner and the
        // tray for good. Report what is cached instead (test fixtures).
        if !self.is_watching.load(Ordering::SeqCst) {
            let mut cache = self.active_meetings.lock_or_recover().clone();
            prioritize_meetings(&mut cache);
            return cache;
        }
        let mut detected = scan::platform_impl::scan_meetings_probing(&cached_call_apps(&self.active_meetings));
        detected.retain(|m| !crate::meeting_ignore::is_ignored(m));
        let mut cache = self.active_meetings.lock_or_recover();
        let test_meetings: Vec<_> = cache.iter().filter(|m| is_test_fixture(m)).cloned().collect();
        *cache = detected.clone();
        for tm in test_meetings {
            if !cache.iter().any(|m| m.pid == tm.pid) {
                cache.push(tm.clone());
            }
        }
        prioritize_meetings(&mut cache);
        cache.clone()
    }

    fn reaper_ticket(&self) -> ReaperTicket {
        let mine = self.reaper_generation.fetch_add(1, Ordering::SeqCst) + 1;
        ReaperTicket {
            watching: self.is_watching.clone(),
            generation: self.reaper_generation.clone(),
            mine,
        }
    }

    /// Start the background watcher to emit meeting events to the frontend.
    pub fn start_watching(&self, app_handle: AppHandle) -> Result<(), String> {
        // Claimed up front so two concurrent starts can't both go ahead.
        if self.is_watching.swap(true, Ordering::SeqCst) {
            return Ok(());
        }

        let handle = match scan::platform_impl::start_watcher(app_handle.clone(), self.active_meetings.clone()) {
            Ok(handle) => handle,
            Err(e) => {
                self.is_watching.store(false, Ordering::SeqCst);
                return Err(e);
            }
        };
        *self.watcher_handle.lock_or_recover() = Some(handle);
        log::info!("[INFO] Meeting detection background watcher active");

        // Spawn periodic background liveness reaper and scan reconciler
        let ticket = self.reaper_ticket();
        let active_cache_reaper = self.active_meetings.clone();
        let app_handle_reaper = app_handle.clone();

        tauri::async_runtime::spawn(async move {
            let Ok(mut sys) = sysinfo::System::new() else {
                log::warn!("[meeting-detector] Process list unavailable; call reconciliation is off");
                return;
            };
            // Consecutive reconciliation scans each cached meeting has been missing
            // from. A single scan can come back empty while windows change focus
            // (e.g. another browser window opening), so one miss is not an ending.
            let mut missed_scans: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
            while ticket.live() {
                tokio::time::sleep(RECONCILE_INTERVAL).await;
                if !ticket.live() {
                    break;
                }

                // 1. Check process liveness: only the cached meetings' processes.
                let cached_pids: Vec<sysinfo::Pid> = active_cache_reaper
                    .lock_or_recover()
                    .iter()
                    .filter(|m| m.pid > 0 && m.pid != 99999)
                    .map(|m| sysinfo::Pid::from_u32(m.pid))
                    .collect();
                if !cached_pids.is_empty() {
                    sys.refresh_processes_specifics(
                        sysinfo::ProcessesToUpdate::Some(&cached_pids),
                        true,
                        sysinfo::ProcessRefreshKind::nothing(),
                    );
                }
                let dead_pids: Vec<u32> = active_cache_reaper
                    .lock_or_recover()
                    .iter()
                    .filter(|m| m.pid > 0 && m.pid != 99999 && sys.process(sysinfo::Pid::from_u32(m.pid)).is_none())
                    .map(|m| m.pid)
                    .collect();

                let mut news = Vec::new();
                if !dead_pids.is_empty() {
                    let mut cache = active_cache_reaper.lock_or_recover();
                    // Only calls still cached: the watcher may have ended one meanwhile.
                    for dead in dead_pids.into_iter().flat_map(|pid| take_pid(&mut cache, pid)) {
                        log::info!(
                            "[MEETING REAPER] Process PID {} exited, pruning meeting: {} - '{}'",
                            dead.pid,
                            dead.app_name,
                            dead.title
                        );
                        news.push(CallNews::Ended(dead));
                    }
                }
                // A call on a site ignored since it was detected (or before the
                // list was read) ends now, even though its browser keeps the mic.
                let dropped = take_ignored(&mut active_cache_reaper.lock_or_recover());
                news.extend(dropped.into_iter().map(CallNews::Ended));
                publish(&app_handle_reaper, &active_cache_reaper, news);

                // 2. Periodic reconciliation with real OS scan. It can walk a
                // browser's accessibility tree and run osascript, so it runs on a
                // blocking thread rather than an async-runtime worker.
                let probe = cached_call_apps(&active_cache_reaper);
                let mut scanned =
                    tauri::async_runtime::spawn_blocking(move || scan::platform_impl::scan_meetings_probing(&probe))
                        .await
                        .unwrap_or_default();
                scanned.retain(|m| !crate::meeting_ignore::is_ignored(m));
                // Web calls the scan lost sight of: kept while their browser still
                // has the mic (see web_call_outlives_scan).
                let unseen_web_calls: Vec<u32> = active_cache_reaper
                    .lock_or_recover()
                    .iter()
                    .filter(|cached| !still_scanned(&scanned, cached) && web_call_outlives_scan(cached))
                    .map(|cached| cached.pid)
                    .collect();
                let mic_held: std::collections::HashSet<u32> = if unseen_web_calls.is_empty() {
                    Default::default()
                } else {
                    tauri::async_runtime::spawn_blocking(move || {
                        unseen_web_calls
                            .into_iter()
                            .filter(|pid| scan::platform_impl::app_holds_mic(*pid))
                            .collect()
                    })
                    .await
                    .unwrap_or_default()
                };
                let Reconciled {
                    closed: closed_meetings,
                    adopted: adopted_meetings,
                    promoted: promoted_meetings,
                } = {
                    let mut cache = active_cache_reaper.lock_or_recover();
                    reconcile(&mut cache, &scanned, &mic_held, &mut missed_scans)
                };

                let mut news = Vec::new();
                for promoted in promoted_meetings {
                    log::info!(
                        "[MEETING REAPER] Call confirmed (in-call controls): {} - '{}' (pid: {})",
                        promoted.app_name,
                        promoted.title,
                        promoted.pid
                    );
                    news.push(CallNews::Changed(promoted));
                }

                for adopted in adopted_meetings {
                    log::info!(
                        "[MEETING REAPER] Adopted live call missed by watcher: {} - '{}' (pid: {})",
                        adopted.app_name,
                        adopted.title,
                        adopted.pid
                    );
                    news.push(CallNews::Detected(adopted));
                }

                for closed in closed_meetings {
                    log::info!(
                        "[MEETING REAPER] Call closed (unscanned): {} - '{}' (pid: {})",
                        closed.app_name,
                        closed.title,
                        closed.pid
                    );
                    news.push(CallNews::Ended(closed));
                }
                publish(&app_handle_reaper, &active_cache_reaper, news);
            }
        });

        Ok(())
    }

    /// Ends the calls on sites the user now ignores (a recording of one then
    /// stops like any recording whose call ended).
    pub fn end_ignored_calls(&self, app: &AppHandle) {
        let dropped = take_ignored(&mut self.active_meetings.lock_or_recover());
        publish(app, &self.active_meetings, dropped.into_iter().map(CallNews::Ended).collect());
    }

    /// Stop the background watcher. The calls it was following end.
    pub fn stop_watching(&self, app: &AppHandle) {
        let ended = self.stop();
        if ended.is_empty() {
            return;
        }
        publish(app, &self.active_meetings, ended.into_iter().map(CallNews::Ended).collect());
    }

    /// Stops the watcher and the reaper and returns the calls taken out of
    /// the cache: with nothing left to notice them ending, they would
    /// otherwise stay on the banner and the tray for good. Test fixtures stay.
    fn stop(&self) -> Vec<MeetingInfo> {
        *self.watcher_handle.lock_or_recover() = None;
        self.is_watching.store(false, Ordering::SeqCst);
        self.reaper_generation.fetch_add(1, Ordering::SeqCst);
        log::info!("[INFO] Meeting detection background watcher stopped");
        let mut ended = Vec::new();
        self.active_meetings.lock_or_recover().retain(|m| {
            if is_test_fixture(m) {
                return true;
            }
            ended.push(m.clone());
            false
        });
        ended
    }

    pub fn get_status(&self) -> MeetingDetectionStatus {
        let mut cache = self.active_meetings.lock_or_recover().clone();
        prioritize_meetings(&mut cache);
        MeetingDetectionStatus {
            is_watching: self.is_watching.load(Ordering::SeqCst),
            supported: cfg!(any(target_os = "macos", target_os = "windows")),
            active_meetings: cache,
        }
    }

    /// Passive diagnostics: only direct, explicitly requested scans are counted.
    pub fn explicit_scan_count(&self) -> u64 {
        self.explicit_scan_count.load(Ordering::Relaxed)
    }

    /// Injects a simulated meeting for testing and emits `meeting-detected`
    pub fn inject_test_meeting(&self, app_handle: &AppHandle, info: MeetingInfo) {
        {
            let mut cache = self.active_meetings.lock_or_recover();
            if let Some(existing) = cache.iter_mut().find(|m| m.pid == info.pid) {
                *existing = info.clone();
            } else {
                cache.push(info.clone());
            }
        }
        sync_detector_tray(app_handle, Some(&info));
        let _ = app_handle.emit(crate::events::MEETING_DETECTED, &info);
    }

    /// Clears simulated meetings for testing and emits `meeting-ended`
    pub fn clear_test_meetings(&self, app_handle: &AppHandle) {
        let (ended, top) = {
            let mut cache = self.active_meetings.lock_or_recover();
            let ended: Vec<_> = cache.iter().filter(|m| is_test_fixture(m)).cloned().collect();
            cache.retain(|m| !is_test_fixture(m));
            (ended, top_meeting(&cache))
        };
        sync_detector_tray(app_handle, top.as_ref());
        for m in ended {
            let _ = app_handle.emit(crate::events::MEETING_ENDED, &m);
        }
    }
}

#[cfg(test)]
mod tests;
