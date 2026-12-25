use crate::app::lock::Recover as _;
use crate::AudioState;
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use tauri::{AppHandle, Emitter, Manager};

#[cfg(target_os = "macos")]
mod browser_activity;

#[cfg(target_os = "windows")]
#[path = "meeting_detector/browser_activity_windows.rs"]
mod browser_activity;

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod pages;

mod platforms;

mod scan;

pub use platforms::classify_meeting_url;
pub(crate) use platforms::google_meet_room_id;
pub(crate) use platforms::is_untitled_call_name;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use platforms::linux_process_platform;
use platforms::{call_name, is_browser, is_call_link, room_key, untitled_call_name};
pub(crate) use platforms::{display_name, waits_for_others};
#[cfg(any(target_os = "macos", target_os = "windows", test))]
use platforms::{is_audio_utility, is_catalogued_app, is_remote_desktop};
#[cfg(target_os = "macos")]
use platforms::{scriptable_browser, TabScript};

/// What a browser tab's own call controls say about a Meet, Zoom or Teams page.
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

/// The call services whose pages in a browser are read for their controls.
fn reads_controls(platform: &str) -> bool {
    matches!(platform, "meet" | "zoom" | "teams")
}

fn browser_call_state(pid: u32, app_name: &str, url: &str, platform: &str) -> BrowserCall {
    // Call controls are read over Accessibility on macOS and UI Automation on
    // Windows, which every browser exposes (an unreadable page stays unknown).
    #[cfg(target_os = "macos")]
    let readable = scriptable_browser(app_name).is_some() || app_name.to_lowercase().starts_with("firefox");
    #[cfg(target_os = "windows")]
    let readable = is_browser(app_name);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if readable && reads_controls(platform) {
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
    if is_service_page(info) && call != BrowserCall::Live {
        info.should_record = false;
    }
    if reads_controls(&info.platform) && classify_meeting_url(&info.url) == Some(info.platform.as_str()) {
        match call {
            BrowserCall::Live => {
                info.confidence = info.confidence.max(90);
                info.should_record = true;
                if info.title.trim().is_empty() {
                    info.title = call_name(&info.platform).unwrap_or("Call").into();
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

/// A call service's page in a browser that is no call's address: Meet's home
/// page, `meet.google.com/new`, a Zoom sign-in. Open beside whatever does use
/// the microphone, it was recorded as a call.
fn is_service_page(info: &MeetingInfo) -> bool {
    is_browser(&info.app_name)
        && reads_controls(&info.platform)
        && !info.url.trim().is_empty()
        && classify_meeting_url(&info.url).is_none()
}

/// A browser call on a site that isn't a known call service. Any page that
/// turns on the microphone while the browser plays sound looks like a call
/// (voice search, a camera test, an extension), and the tab in front names it,
/// so a YouTube video became a "call". It is offered, never auto-recorded.
/// A known call app or page that is only playing sound: no microphone, and
/// no in-call controls confirming a call. A notification ping in Zoom, Teams,
/// Slack or Webex, or an idle Teams/Slack/Meet tab in front while the browser
/// plays a video, scored 70–75 and auto-recorded (audit F11). It is offered,
/// never auto-recorded. A muted call whose Leave button was read stays automatic.
fn is_listen_only_call(info: &MeetingInfo, live_controls: bool) -> bool {
    !info.is_using_mic && !live_controls
}

fn is_unknown_site_browser_call(info: &MeetingInfo) -> bool {
    is_browser(&info.app_name) && is_generic(&info.platform)
}

/// A platform that names no call service.
fn is_generic(platform: &str) -> bool {
    matches!(platform, "browser" | "other" | "unknown" | "")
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
    crate::access::control_server::is_test_mode() && (info.pid == 99999 || info.platform == "local_lab")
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

/// A browser's own question in front of a call's page ("This site is trying to
/// open Microsoft Teams."), which is not the call's name.
fn is_browser_question(title: &str) -> bool {
    let title = title.trim().to_lowercase();
    title.starts_with("this site is trying to open") || title.starts_with("open ") && title.ends_with("?")
}

/// Whether two reports of a browser show the same call's page.
fn same_page(a: &MeetingInfo, b: &MeetingInfo) -> bool {
    let path = |url: &str| {
        let page = url.split(['?', '#']).next().unwrap_or_default();
        page.trim_end_matches('/').to_ascii_lowercase()
    };
    a.platform == b.platform
        && match (room_key(&a.url), room_key(&b.url)) {
            (Some(a), Some(b)) => a == b,
            _ => a.url.is_empty() || b.url.is_empty() || path(&a.url) == path(&b.url),
        }
}

/// Whether `page`, a different page of the known call's browser, is a call by
/// itself: a meeting's address, or (on another service) a tab Chrome says is
/// recording or a page with the call's own buttons. A Teams chat or a Discord
/// text channel is none of these.
fn is_own_call(known: &MeetingInfo, page: &MeetingInfo) -> bool {
    page.should_record
        && (is_call_link(&page.url)
            || (page.platform != known.platform
                && (page.title.to_lowercase().contains("microphone recording")
                    || browser_call_state(page.pid, &page.app_name, &page.url, &page.platform) == BrowserCall::Live)))
}

/// Whether `page`, now reported for the known call's process, is what that call
/// is now. Only a browser shows other pages while a call goes on.
fn replaces_call(known: &MeetingInfo, page: &MeetingInfo) -> bool {
    is_generic(&known.platform)
        || (!is_generic(&page.platform)
            && (!is_browser(&known.app_name) || same_page(known, page) || is_own_call(known, page)))
}

/// Whether a pre-join page, or one on an ignored site, shows that the known call
/// is over. In a browser only the call's own page does: the next meeting's
/// "Ready to join?" page, or an ignored site beside it, says nothing about it.
/// Leaving without that page releases the mic, and the reaper ends the call.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn ends_call(known: &MeetingInfo, page: &MeetingInfo, ignored: bool) -> bool {
    if !is_browser(&known.app_name) {
        return true;
    }
    if ignored {
        let site = crate::meetings::meeting_ignore::site_of;
        return is_generic(&known.platform) && (known.url.is_empty() || site(&known.url) == site(&page.url));
    }
    match room_key(&known.url) {
        Some(room) => room_key(&page.url) == Some(room),
        // A Teams call on the web has no room in its address, only its page.
        None => known.platform == "teams" && page.platform == "teams" && same_page(known, page),
    }
}

/// Whether a web call the scan no longer lists is known to be over: its own
/// page now offers to join. The page's preview holds the microphone again, so
/// that alone kept a reloaded call recording in the lobby.
fn is_back_in_lobby(call: &MeetingInfo) -> bool {
    browser_call_state(call.pid, &call.app_name, &call.url, &call.platform) == BrowserCall::Lobby
}

/// A call the detector already knows keeps its name, link and platform when its
/// browser next reports a page that is neither that call nor another one: a site
/// that is no call service, a chat beside the call, the next meeting still
/// loading. Closing other tabs can hide the call's tab from a scan, and a
/// changed identity reads as a different call: the recording would stop.
fn keep_call_identity(known: &MeetingInfo, mut update: MeetingInfo) -> MeetingInfo {
    if known.pid == update.pid && !replaces_call(known, &update) {
        log::info!(
            "[MEETING] Kept '{}' ({}) for {} (pid: {}): it was seen as a {} call '{}'",
            crate::app::log_file::spoken(&known.title),
            known.platform,
            known.app_name,
            known.pid,
            update.platform,
            crate::app::log_file::spoken(&update.title)
        );
        update.platform = known.platform.clone();
        update.title = known.title.clone();
        update.url = known.url.clone();
        update.app_name = known.app_name.clone();
        // Whether to record it is what was known of the call, not of this page.
        update.should_record = known.should_record;
        update.confidence = known.confidence;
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
    // The watcher and the reaper can publish at once, each drawing the call it
    // read: after drawing, check the cache still has that call on top, so the
    // last drawing is never an older one.
    let mut shown = top_meeting(&cache.lock_or_recover());
    for _ in 0..3 {
        sync_detector_tray(app, shown.as_ref());
        let now = top_meeting(&cache.lock_or_recover());
        if same_call(now.as_ref(), shown.as_ref()) {
            break;
        }
        shown = now;
    }
    for item in news {
        match item {
            CallNews::Detected(m) => {
                let _ = app.emit(crate::app::events::MEETING_DETECTED, &m);
                crate::meetings::call_alert::call_detected(app, &m);
            }
            CallNews::Changed(m) => {
                let _ = app.emit(crate::app::events::MEETING_CHANGED, &m);
            }
            CallNews::Ended(m) => {
                let _ = app.emit(crate::app::events::MEETING_ENDED, &m);
            }
        }
    }
}

/// Whether the tray would draw `a` and `b` the same.
fn same_call(a: Option<&MeetingInfo>, b: Option<&MeetingInfo>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.pid == b.pid && a.platform == b.platform && a.app_name == b.app_name && a.should_record == b.should_record
        }
        _ => false,
    }
}

/// Removes and returns the cached calls of a process: empty when it had none,
/// so a call is only reported ended once. Called with the cache locked.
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
    if !removed.is_empty() {
        note_ended(pid, std::time::Instant::now());
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        browser_activity::forget(pid);
    }
    removed
}

/// Processes whose call ended lately, and when. A scan that began before a
/// call ended can still list it; it must not bring the call back.
static RECENTLY_ENDED: Mutex<Vec<(u32, std::time::Instant)>> = Mutex::new(Vec::new());

/// How long an ending is remembered: far longer than one scan takes.
const ENDED_MEMORY: std::time::Duration = std::time::Duration::from_secs(60);

fn note_ended(pid: u32, at: std::time::Instant) {
    let mut ended = RECENTLY_ENDED.lock_or_recover();
    ended.retain(|(p, t)| *p != pid && at.saturating_duration_since(*t) < ENDED_MEMORY);
    ended.push((pid, at));
}

/// The processes whose call ended at or after `since`.
fn ended_since(since: std::time::Instant) -> std::collections::HashSet<u32> {
    RECENTLY_ENDED
        .lock_or_recover()
        .iter()
        .filter(|(_, t)| *t >= since)
        .map(|(p, _)| *p)
        .collect()
}

/// Drops from a scan the calls that ended after it began (`ended`), unless the
/// cache has the process again (the watcher saw a new call start).
fn drop_ended_during_scan(
    scanned: &mut Vec<MeetingInfo>,
    cache: &[MeetingInfo],
    ended: &std::collections::HashSet<u32>,
) {
    scanned.retain(|s| !ended.contains(&s.pid) || cache.iter().any(|c| c.pid == s.pid));
}

pub fn sync_detector_tray(app: &AppHandle, meeting: Option<&MeetingInfo>) {
    if let Some(state) = app.try_state::<AudioState>() {
        let is_recording = state.recording_handle.lock().map(|h| h.is_some()).unwrap_or(false);
        let loaded = state.model_loaded.load(Ordering::Relaxed);
        let paused = state.recording_paused.load(Ordering::Relaxed);
        let app_state = if is_recording && paused {
            crate::app::types::AppState::Paused
        } else {
            crate::app::types::AppState::Recording
        };

        crate::meetings::meeting_ignore::set_tray_call(meeting);
        let plat = meeting.map(|m| m.platform.as_str());
        let pid = meeting.map(|m| m.pid);
        let proc = meeting.map(|m| m.app_name.as_str());
        // Off the main thread (the watcher's or the reaper's).
        crate::app::tray::warm_meeting_icon(proc, pid);

        if is_recording {
            let _ = crate::app::tray::update_tray_icon_with_meeting(app, app_state, plat, proc, pid);
        } else {
            // Only the call changes: processing, a download or a model load
            // the tray shows keeps showing.
            let _ = crate::app::tray::set_status_meeting(app, plat, proc, pid);
        }
        let meeting_info = plat.zip(pid);
        crate::app::tray::update_tray_menu(app, loaded, meeting_info, is_recording);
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
    // Counts of calls the watcher ended meanwhile: a new call in the same
    // process must start from zero misses.
    missed_scans.retain(|pid, _| cache.iter().any(|c| c.pid == *pid));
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
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        browser_activity::forget(cached.pid);
        false
    });
    let (adopted, promoted) = adopt(cache, scanned);
    Reconciled {
        closed,
        adopted,
        promoted,
    }
}

/// Adds the live calls of a scan the cache lacks, and promotes an offered call
/// whose page now shows in-call controls. Returns (adopted, promoted).
fn adopt(cache: &mut Vec<MeetingInfo>, scanned: &[MeetingInfo]) -> (Vec<MeetingInfo>, Vec<MeetingInfo>) {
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
            // Never the reverse, so a flicker can't cancel a recording's start,
            // and not from a chat the same browser happens to show.
            Some(c) if s.should_record && !c.should_record && replaces_call(c, s) => {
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
    (adopted, promoted)
}

/// What one reconciliation changed in the cache of calls.
struct Reconciled {
    closed: Vec<MeetingInfo>,
    adopted: Vec<MeetingInfo>,
    promoted: Vec<MeetingInfo>,
}

/// Runs one reconciliation pass from its blocking scan and mic-check tasks.
/// A task failure (panic or cancellation) is logged and skipped so it is never
/// mistaken for an empty desktop or a browser dropping the microphone.
/// `scan_started` is when the scan began, `previous_scan_started` when the
/// last pass's did; `live` says detection is still on (a pass finishing after
/// it was turned off changes nothing).
async fn reconcile_pass<E1, E2, FScan, FMic>(
    cache: &Mutex<Vec<MeetingInfo>>,
    scan_fut: FScan,
    mic_fut: impl FnOnce(Vec<MeetingInfo>) -> FMic,
    missed_scans: &mut std::collections::HashMap<u32, u32>,
    scan_started: std::time::Instant,
    previous_scan_started: Option<std::time::Instant>,
    live: impl Fn() -> bool,
) -> Option<Reconciled>
where
    E1: std::fmt::Display,
    E2: std::fmt::Display,
    FScan: std::future::Future<Output = Result<Vec<MeetingInfo>, E1>>,
    FMic: std::future::Future<Output = Result<std::collections::HashSet<u32>, E2>>,
{
    let mut scanned = match scan_fut.await {
        Ok(scanned) => scanned,
        Err(error) => {
            log::warn!("[MEETING REAPER] Reconciliation scan failed; skipping pass: {error}");
            return None;
        }
    };
    scanned.retain(|m| !crate::meetings::meeting_ignore::is_ignored(m));
    // Web calls the scan lost sight of: kept while their browser still
    // has the mic (see web_call_outlives_scan).
    let unseen_web_calls: Vec<MeetingInfo> = cache
        .lock_or_recover()
        .iter()
        .filter(|cached| !still_scanned(&scanned, cached) && web_call_outlives_scan(cached))
        .cloned()
        .collect();
    let mic_held = if unseen_web_calls.is_empty() {
        std::collections::HashSet::new()
    } else {
        match mic_fut(unseen_web_calls).await {
            Ok(held) => held,
            Err(error) => {
                log::warn!("[MEETING REAPER] Microphone check failed; skipping pass: {error}");
                return None;
            }
        }
    };
    let mut cache = cache.lock_or_recover();
    // Checked under the cache's lock: stopping empties the cache after
    // turning detection off, so nothing added here can outlive a stop.
    if !live() {
        return None;
    }
    drop_ended_during_scan(&mut scanned, &cache, &ended_since(scan_started));
    // A call the watcher ended since the last pass leaves no misses behind:
    // a new call in the same process (same browser) starts from zero.
    if let Some(previous) = previous_scan_started {
        for pid in ended_since(previous) {
            missed_scans.remove(&pid);
        }
    }
    Some(reconcile(&mut cache, &scanned, &mic_held, missed_scans))
}

/// Removes the cached calls on sites the user ignores and returns them.
/// Test fixtures stay.
fn take_ignored(cache: &mut Vec<MeetingInfo>) -> Vec<MeetingInfo> {
    let mut dropped = Vec::new();
    cache.retain(|m| {
        if is_test_fixture(m) || !crate::meetings::meeting_ignore::is_ignored(m) {
            return true;
        }
        log::info!(
            "[MEETING ENDED] On a site you ignore: {} - '{}' (pid: {})",
            m.app_name,
            crate::app::log_file::spoken(&m.title),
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

/// On quit: turn off the browser accessibility flags detection turned on.
pub(crate) fn restore_browser_accessibility() {
    #[cfg(target_os = "macos")]
    browser_activity::restore_all();
}

pub struct MeetingDetectorManager {
    explicit_scan_count: Arc<std::sync::atomic::AtomicU64>,
    active_meetings: Arc<Mutex<Vec<MeetingInfo>>>,
    watcher_handle: Arc<Mutex<Option<scan::platform_impl::WatcherHandle>>>,
    is_watching: Arc<AtomicBool>,
    /// Bumped by every start and stop; a reaper loop runs only while it holds
    /// the latest value (see `ReaperTicket`).
    reaper_generation: Arc<std::sync::atomic::AtomicU64>,
    /// Held through a whole start or stop, so a stop can't land while a start
    /// is still setting up its watcher (which would then run on, unowned).
    lifecycle: Mutex<()>,
    /// For telling the tray and windows about calls an explicit scan finds.
    app: Mutex<Option<AppHandle>>,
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
        // Owns the page-accessibility flags turned on in browsers: restores
        // what a crashed run left on, then serves meeting-record's requests.
        #[cfg(all(target_os = "macos", not(test)))]
        browser_activity::install();
        Self {
            explicit_scan_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            active_meetings: Arc::new(Mutex::new(Vec::new())),
            watcher_handle: Arc::new(Mutex::new(None)),
            is_watching: Arc::new(AtomicBool::new(false)),
            reaper_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            lifecycle: Mutex::new(()),
            app: Mutex::new(None),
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
        let started = std::time::Instant::now();
        let mut detected = scan::platform_impl::scan_meetings_probing(&cached_call_apps(&self.active_meetings));
        detected.retain(|m| !crate::meetings::meeting_ignore::is_ignored(m));
        // Merged into the cache, not replacing it: a call this one scan
        // misses (its tab hidden for a moment) is ended by the watcher or the
        // reaper's repeated misses, with an event, never silently here.
        let (adopted, promoted, mut result) = {
            let mut cache = self.active_meetings.lock_or_recover();
            if self.is_watching.load(Ordering::SeqCst) {
                drop_ended_during_scan(&mut detected, &cache, &ended_since(started));
                let (adopted, promoted) = adopt(&mut cache, &detected);
                (adopted, promoted, cache.clone())
            } else {
                (Vec::new(), Vec::new(), cache.clone())
            }
        };
        let news: Vec<CallNews> = promoted
            .into_iter()
            .map(CallNews::Changed)
            .chain(adopted.into_iter().map(CallNews::Detected))
            .collect();
        let app = self.app.lock_or_recover().clone();
        if let Some(app) = app {
            publish(&app, &self.active_meetings, news);
        }
        prioritize_meetings(&mut result);
        result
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
        // Only macOS and Windows can tell a call from an app that is merely
        // open (get_status reports `supported: false` elsewhere). The Linux
        // fallback lists process names only, so a reaper there would report
        // every idle chat app as a call and start recordings.
        if !cfg!(any(target_os = "macos", target_os = "windows")) {
            log::info!("[INFO] Meeting detection is not supported on this platform; the watcher stays off");
            return Ok(());
        }
        let _lifecycle = self.lifecycle.lock_or_recover();
        if self.is_watching.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        *self.app.lock_or_recover() = Some(app_handle.clone());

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
            let mut previous_scan_started = None;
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
                            crate::app::log_file::spoken(&dead.title)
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
                let scan_started = std::time::Instant::now();
                let previous = previous_scan_started.replace(scan_started);
                let Some(Reconciled {
                    closed: closed_meetings,
                    adopted: adopted_meetings,
                    promoted: promoted_meetings,
                }) = reconcile_pass(
                    &active_cache_reaper,
                    tauri::async_runtime::spawn_blocking(move || scan::platform_impl::scan_meetings_probing(&probe)),
                    |unseen_web_calls| {
                        tauri::async_runtime::spawn_blocking(move || {
                            unseen_web_calls
                                .into_iter()
                                .filter(|call| scan::platform_impl::app_holds_mic(call.pid) && !is_back_in_lobby(call))
                                .map(|call| call.pid)
                                .collect::<std::collections::HashSet<u32>>()
                        })
                    },
                    &mut missed_scans,
                    scan_started,
                    previous,
                    || ticket.live(),
                )
                .await
                else {
                    continue;
                };

                let mut news = Vec::new();
                for promoted in promoted_meetings {
                    log::info!(
                        "[MEETING REAPER] Call confirmed (in-call controls): {} - '{}' (pid: {})",
                        promoted.app_name,
                        crate::app::log_file::spoken(&promoted.title),
                        promoted.pid
                    );
                    news.push(CallNews::Changed(promoted));
                }

                for adopted in adopted_meetings {
                    log::info!(
                        "[MEETING REAPER] Adopted live call missed by watcher: {} - '{}' (pid: {})",
                        adopted.app_name,
                        crate::app::log_file::spoken(&adopted.title),
                        adopted.pid
                    );
                    news.push(CallNews::Detected(adopted));
                }

                for closed in closed_meetings {
                    log::info!(
                        "[MEETING REAPER] Call closed (unscanned): {} - '{}' (pid: {})",
                        closed.app_name,
                        crate::app::log_file::spoken(&closed.title),
                        closed.pid
                    );
                    news.push(CallNews::Ended(closed));
                }
                if !ticket.live() {
                    break;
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
        publish(
            app,
            &self.active_meetings,
            dropped.into_iter().map(CallNews::Ended).collect(),
        );
    }

    /// Stop the background watcher. The calls it was following end.
    pub fn stop_watching(&self, app: &AppHandle) {
        let ended = self.stop();
        if ended.is_empty() {
            return;
        }
        publish(
            app,
            &self.active_meetings,
            ended.into_iter().map(CallNews::Ended).collect(),
        );
    }

    /// Stops the watcher and the reaper and returns the calls taken out of
    /// the cache: with nothing left to notice them ending, they would
    /// otherwise stay on the banner and the tray for good. Test fixtures stay.
    fn stop(&self) -> Vec<MeetingInfo> {
        let _lifecycle = self.lifecycle.lock_or_recover();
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
        let _ = app_handle.emit(crate::app::events::MEETING_DETECTED, &info);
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
            let _ = app_handle.emit(crate::app::events::MEETING_ENDED, &m);
        }
    }
}

#[cfg(test)]
mod tests;
