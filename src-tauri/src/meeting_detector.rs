//! Meeting Detection Module for Taurscribe
//!
//! Provides automated, bot-free detection of live meetings (Zoom, Microsoft Teams,
//! Google Meet, Cisco Webex, Slack Huddle, Discord, etc.) across native desktop
//! applications and web browsers.
//!
//! On macOS and Windows, utilizes `meeting-record` to inspect OS-level CoreAudio
//! and WASAPI audio activity (microphone in use + sound playing) alongside window
//! titles and URLs. On Linux, provides process-based fallback inspection.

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

/// How a browser's tabs are listed over AppleScript.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TabScript {
    /// Chrome and the browsers built on it: a tab has `title` and `URL`.
    Chromium,
    /// Safari: a tab has `name` and `URL`.
    Safari,
}

/// The AppleScript application name of a browser whose tabs can be listed, from
/// the app (or helper) process name. Longer names come first so Chrome Beta is
/// not taken for Chrome.
#[cfg(target_os = "macos")]
fn scriptable_browser(app_name: &str) -> Option<(&'static str, TabScript)> {
    const BROWSERS: &[(&str, &str, TabScript)] = &[
        ("google chrome canary", "Google Chrome Canary", TabScript::Chromium),
        ("google chrome beta", "Google Chrome Beta", TabScript::Chromium),
        ("google chrome dev", "Google Chrome Dev", TabScript::Chromium),
        ("google chrome", "Google Chrome", TabScript::Chromium),
        ("microsoft edge", "Microsoft Edge", TabScript::Chromium),
        ("brave browser", "Brave Browser", TabScript::Chromium),
        ("vivaldi", "Vivaldi", TabScript::Chromium),
        ("arc", "Arc", TabScript::Chromium),
        ("safari", "Safari", TabScript::Safari),
    ];
    let name = app_name.trim().to_lowercase();
    BROWSERS.iter().find_map(|(prefix, app, kind)| {
        // "Arc" must not match "Archive Utility": the prefix ends at a word.
        let rest = name.strip_prefix(prefix)?;
        (rest.is_empty() || rest.starts_with(' ')).then_some((*app, *kind))
    })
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

/// Stable room identity across Meet's invitation URL and its newer in-call URL.
pub(super) fn google_meet_room_id(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let rest = lower.split_once("://").map(|(_, r)| r).unwrap_or(&lower);
    let (host, path) = rest.split_once('/')?;
    if host.split(':').next()? != "meet.google.com" {
        return None;
    }
    let path = path.split(['?', '#']).next()?.trim_matches('/');
    let code = path.strip_prefix("meet/").unwrap_or(path);
    let parts: Vec<_> = code.split('-').collect();
    (parts.len() == 3
        && [3, 4, 3]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_lowercase())))
    .then(|| code.to_string())
}

/// Maps a browser tab URL to the platform id of a live call, or `None` when the
/// tab is not a call (landing pages, chat views on other hosts, etc.).
pub fn classify_meeting_url(url: &str) -> Option<&'static str> {
    let url = url.to_lowercase();
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(&url);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or(host);
    let path = format!("/{}", path);

    // Meet redirects invitation /<code> URLs to /meet/<code> during a call.
    if host == "meet.google.com" {
        return google_meet_room_id(&url).map(|_| "meet");
    }
    // Teams work (teams.microsoft.com) and personal (teams.live.com). The v2 web
    // app keeps calls inside the same /v2/ single-page app, so the host is the signal.
    if host == "teams.microsoft.com" || host == "teams.live.com" || host.ends_with(".teams.microsoft.com") {
        return Some("teams");
    }
    // Zoom web client: /wc/<id>/..., /j/<id> (join), and app.zoom.us/wc.
    if host == "zoom.us" || host.ends_with(".zoom.us") {
        return (path.starts_with("/wc/") || path.starts_with("/j/") || path.starts_with("/s/")).then_some("zoom");
    }
    // Webex: personal rooms (/meet/...), the web meeting client (/wbxmjs/, /webappng/),
    // and web.webex.com meetings (/meeting/..., not the /meetings list).
    if host == "webex.com" || host.ends_with(".webex.com") {
        let first_segment = path.trim_start_matches('/').split(['/', '?', '#']).next().unwrap_or("");
        let in_call = path.starts_with("/meet/")
            || path.contains("/wbxmjs/")
            || path.contains("/webappng/")
            || (host == "web.webex.com" && first_segment == "meeting");
        return in_call.then_some("webex");
    }
    None
}

/// A name for a call in a known meeting app that has no window title. A Slack
/// huddle's audio runs in a helper process with no window, so its title is
/// always empty; without a name the periodic scan dropped it and the reaper
/// ended a call that was still going. Browsers have none: an untitled browser
/// process is not a call.
fn untitled_call_name(platform: &str, app_name: &str) -> Option<&'static str> {
    if is_browser(app_name) {
        return None;
    }
    Some(match platform {
        "slack" => "Slack huddle",
        "zoom" => "Zoom meeting",
        "teams" => "Microsoft Teams call",
        "webex" => "Webex meeting",
        "discord" => "Discord call",
        _ => return None,
    })
}

/// Discord plays sound outside calls (notification pings, voice messages,
/// videos and streams in channels), and that alone scores as a call. In a
/// voice channel it holds the microphone, so without the mic it is no call.
/// Applies to the app and to discord.com in a browser.
fn is_idle_chat_audio(info: &MeetingInfo) -> bool {
    info.platform == "discord" && !info.is_using_mic
}

/// Whether an app or process name is a web browser a call could run in.
fn is_browser(app_name: &str) -> bool {
    let name = app_name.trim().to_lowercase();
    name == "arc"
        || name.starts_with("arc ")
        || [
            "chrome",
            "chromium",
            "safari",
            "firefox",
            "edge",
            "brave",
            "opera",
            "vivaldi",
            "orion",
            "zen browser",
        ]
        .iter()
        .any(|browser| name.contains(browser))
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

/// Apps meeting-record classifies itself (conferencing clients and browsers), by
/// macOS bundle id or Windows executable name. Their mic use is the crate's to
/// judge; WebKit covers Safari's and our own web view's helper processes.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn is_catalogued_app(name: &str, bundle_id: &str) -> bool {
    const BUNDLES: &[&str] = &[
        "us.zoom.",
        "com.microsoft.teams",
        "com.cisco.webex",
        "com.webex.meetingmanager",
        "com.tinyspeck.slackmacgap",
        "com.hnc.discord",
        "com.google.chrome",
        "com.apple.safari",
        "com.microsoft.edgemac",
        "org.mozilla.firefox",
        "company.thebrowser.browser",
        "com.brave.browser",
        "com.vivaldi.vivaldi",
        "com.apple.webkit",
    ];
    const EXES: &[&str] = &[
        "zoom.exe",
        "cpthost.exe",
        "teams.exe",
        "ms-teams.exe",
        "msteams.exe",
        "webexmta.exe",
        "webex.exe",
        "atmgr.exe",
        "slack.exe",
        "discord.exe",
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "arc.exe",
        "vivaldi.exe",
        "opera.exe",
        "msedgewebview2.exe",
    ];
    let bundle = bundle_id.to_lowercase();
    let exe = name.to_lowercase();
    (!bundle.is_empty() && BUNDLES.iter().any(|b| bundle.starts_with(b))) || EXES.contains(&exe.as_str())
}

/// Audio utilities: volume mixers, virtual devices and routers. They keep an
/// audio tap (which the OS reports as microphone use) open while playing other
/// apps' sound, so they look exactly like a call to the "other apps" heuristic.
/// Matched on the app's display name or bundle id, case-insensitively.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn is_audio_utility(app_name: &str, bundle_id: &str) -> bool {
    const NAMES: &[&str] = &[
        "finetune",
        "soundsource",
        "audio hijack",
        "loopback",
        "background music",
        "eqmac",
        "boom 3d",
        "blackhole",
        "soundflower",
        "ishowu audio",
        "sound control",
        "volume mixer",
        "voicemeeter",
        "equalizer apo",
        "obs",
        "krisp",
        "airfoil",
        "audio midi setup",
    ];
    const BUNDLES: &[&str] = &[
        "com.rogueamoeba.",
        "com.finetuneapp.",
        "com.nickzman.",
        "com.bearisdriving.",
        "com.eqmac",
        "com.existential.",
        "com.globaldelight.",
        "com.krisp.",
        "com.obsproject.",
        "com.apple.audio.",
    ];
    let name = app_name.to_lowercase();
    let bundle = bundle_id.to_lowercase();
    NAMES.iter().any(|n| name == *n || name.starts_with(&format!("{n} ")))
        || BUNDLES.iter().any(|b| bundle.starts_with(b))
}

/// Remote-desktop sessions. They hold a microphone and play the other
/// computer's audio for the whole connection, which is the same signal the
/// "other apps" heuristic uses for a call. Matched on the app's display name,
/// Windows executable stem, or bundle id, case-insensitively.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn is_remote_desktop(app_name: &str, bundle_id: &str) -> bool {
    const NAMES: &[&str] = &["jump desktop", "jump desktop connect", "jumpconnect"];
    const BUNDLES: &[&str] = &["com.p5sys.jump."];
    let name = app_name.to_lowercase();
    let bundle = bundle_id.to_lowercase();
    NAMES.contains(&name.as_str()) || BUNDLES.iter().any(|b| bundle.starts_with(b))
}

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

// ── macOS & Windows Implementation ──────────────────────────────────────────

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod platform_impl {
    use super::*;
    use meeting_record::{meetings, MeetingEvent};

    /// meeting-record attributes a browser's audio to a helper process and often
    /// cannot read a title or URL for it. Prefer a Meet page with confirmed live
    /// controls over Accessibility; otherwise resolve tabs over AppleScript.
    #[cfg(target_os = "macos")]
    fn resolve_browser_tab_info(
        app_name: &str,
        pid: u32,
        detected_title: &str,
        detected_url: &str,
    ) -> Option<(String, String, String, String)> {
        let (browser, kind) = super::scriptable_browser(app_name)?;
        if let Some((title, url)) = super::browser_activity::active_call(pid, detected_url, detected_title) {
            let platform = super::classify_meeting_url(&url)?.to_string();
            return Some((title, url, platform, browser.into()));
        }
        let title_of = match kind {
            super::TabScript::Chromium => "title",
            super::TabScript::Safari => "name",
        };
        // `tell application` would launch a browser that is not running; this
        // one is, since it is the process doing the call's audio.
        let script = format!(
            r#"
        tell application "{browser}"
            set out to ""
            try
                repeat with w in windows
                    repeat with t in tabs of w
                        try
                            set out to out & ({title_of} of t) & "|||" & (URL of t) & linefeed
                        end try
                    end repeat
                end repeat
            end try
            return out
        end tell
        "#
        );
        let listing = tab_listing(browser, &script)?;
        let mut candidates: Vec<_> = listing
            .lines()
            .filter_map(|line| {
                let (title, url) = line.split_once("|||")?;
                let platform = super::classify_meeting_url(url.trim())?;
                Some((title.trim().to_string(), url.trim().to_string(), platform.to_string()))
            })
            .collect();
        // A preview tab can precede a live call in the tab order. Prefer a page
        // with actual call controls before an unknown or pre-join page.
        candidates.sort_by_key(|(_, url, platform)| {
            let room = super::google_meet_room_id(url);
            let matches_source =
                url == detected_url || room.as_deref().is_some_and(|room| detected_title.contains(room));
            if matches!(platform.as_str(), "meet" | "zoom") {
                match super::browser_activity::state(pid, url) {
                    Some(true) => 0,
                    _ if matches_source => 1,
                    None => 2,
                    Some(false) => 3,
                }
            } else if matches_source {
                1
            } else {
                2
            }
        });
        candidates
            .into_iter()
            .next()
            .map(|(title, url, platform)| (title, url, platform, browser.to_string()))
    }

    /// Runs an AppleScript inside Taurscribe and returns its text result.
    /// An `osascript` child counted as a launch to macOS and flashed an icon in
    /// the Dock on every listing; an in-process script has no process of its
    /// own. AppleScript serves one script at a time per thread, so every script
    /// runs on one dedicated thread, in order.
    #[cfg(target_os = "macos")]
    pub(super) fn run_applescript(source: &str) -> Option<String> {
        use std::sync::mpsc;
        type Job = (String, mpsc::Sender<Option<String>>);
        static RUNNER: std::sync::LazyLock<Mutex<Option<mpsc::Sender<Job>>>> = std::sync::LazyLock::new(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            let spawned = std::thread::Builder::new().name("applescript".into()).spawn(move || {
                for (source, reply) in rx {
                    let _ = reply.send(execute_applescript(&source));
                }
            });
            Mutex::new(spawned.ok().map(|_| tx))
        });
        let (reply, result) = mpsc::channel();
        RUNNER.lock().ok()?.as_ref()?.send((source.to_string(), reply)).ok()?;
        result.recv().ok()?
    }

    #[cfg(target_os = "macos")]
    fn execute_applescript(source: &str) -> Option<String> {
        use objc2::{
            msg_send,
            rc::{autoreleasepool, Retained},
            runtime::AnyObject,
            AnyThread,
        };
        use objc2_foundation::{NSAppleEventDescriptor, NSAppleScript, NSDictionary, NSString};
        autoreleasepool(|_| {
            let script = NSAppleScript::initWithSource(NSAppleScript::alloc(), &NSString::from_str(source))?;
            let mut error: Option<Retained<NSDictionary<NSString, AnyObject>>> = None;
            // Not the generated binding: it assumes a result, and a failed
            // script (Automation not allowed, browser busy) returns nil.
            let result: Option<Retained<NSAppleEventDescriptor>> =
                unsafe { msg_send![&script, executeAndReturnError: Some(&mut error)] };
            if let Some(error) = error {
                log::warn!("[MEETING] Tab listing script failed: {error:?}");
                return None;
            }
            Some(result?.stringValue().map(|s| s.to_string()).unwrap_or_default())
        })
    }

    /// How long a browser's tab list is reused. Each listing talks to the
    /// browser over Apple Events, and the detector scans every 1.25 s.
    #[cfg(target_os = "macos")]
    const TAB_LISTING_TTL: std::time::Duration = std::time::Duration::from_secs(20);

    #[cfg(target_os = "macos")]
    type TabListings = std::collections::HashMap<String, (std::time::Instant, Option<String>)>;
    #[cfg(target_os = "macos")]
    static TAB_LISTINGS: std::sync::LazyLock<Mutex<TabListings>> =
        std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

    /// The browser's tabs as AppleScript lists them, at most once per
    /// `TAB_LISTING_TTL` per browser. A failed listing (Automation not allowed)
    /// is remembered too, so it isn't retried on every scan.
    #[cfg(target_os = "macos")]
    fn tab_listing(browser: &str, script: &str) -> Option<String> {
        if let Some((at, listing)) = TAB_LISTINGS.lock().ok()?.get(browser) {
            if at.elapsed() < TAB_LISTING_TTL {
                return listing.clone();
            }
        }
        let listing = run_applescript(script);
        if let Ok(mut cache) = TAB_LISTINGS.lock() {
            cache.insert(browser.to_string(), (std::time::Instant::now(), listing.clone()));
        }
        listing
    }

    /// A detected meeting's title, URL, platform and app name. On macOS a
    /// browser call takes them from its tab, which the audio detector cannot see.
    fn meeting_names(
        title: &str,
        url: &str,
        platform: &str,
        app_name: &str,
        pid: u32,
    ) -> (String, String, String, String) {
        #[cfg(target_os = "macos")]
        if title.trim().is_empty() || matches!(platform, "browser" | "other" | "meet") {
            if let Some(tab) = resolve_browser_tab_info(app_name, pid, title, url) {
                return tab;
            }
        }
        let _ = pid;
        (
            title.to_string(),
            url.to_string(),
            platform.to_string(),
            app_name.to_string(),
        )
    }

    pub fn scan_meetings() -> Vec<MeetingInfo> {
        // Reconciliation runs every 1.25 seconds on reusable Rust workers.
        // NSWorkspace's runningApplications creates autoreleased AppKit
        // objects; without a per-scan pool they accumulate until worker exit.
        // Only owned Rust values may leave this scope.
        crate::memory::with_platform_pool(scan_meetings_in_pool)
    }

    fn scan_meetings_in_pool() -> Vec<MeetingInfo> {
        let detected = meetings::scan();
        let mut results = Vec::new();

        for m in &detected {
            let (title, url, platform, app_name) =
                meeting_names(&m.title, &m.url, m.platform.as_str(), &m.app_name, m.pid);

            let state = browser_call_state(m.pid, &app_name, &url, &platform);
            let mut info = MeetingInfo {
                pid: m.pid,
                app_name,
                title,
                url,
                platform,
                confidence: m.confidence,
                should_record: m.should_record,
                is_using_mic: m.is_using_mic,
                is_playing_audio: m.is_playing_audio,
            };
            if info.title.trim().is_empty() {
                if let Some(name) = untitled_call_name(&info.platform, &info.app_name) {
                    info.title = name.into();
                }
            }
            if apply_browser_call_state(&mut info, state) || info.title.trim().is_empty() || is_idle_chat_audio(&info) {
                continue;
            }
            if !info.should_record && info.confidence < 70 && !info.is_using_mic && !info.is_playing_audio {
                continue;
            }
            results.push(info);
        }

        results.extend(other_app_calls(&detected));
        #[cfg(target_os = "macos")]
        for call in confirmed_browser_calls() {
            // Keep an audio-service PID and measured audio flags when the audio
            // detector already found this room. Otherwise the browser PID lets
            // process capture resolve its owning app when audio starts later.
            if let Some(existing) = results.iter_mut().find(|m| {
                m.app_name == call.app_name
                    && m.platform == call.platform
                    && super::browser_activity::room_key(&m.url) == super::browser_activity::room_key(&call.url)
            }) {
                existing.confidence = existing.confidence.max(call.confidence);
                existing.should_record = true;
            } else {
                results.push(call);
            }
        }
        results
    }

    /// Audio-only discovery misses a connected browser call with its mic off
    /// and no incoming speech. Explicit Leave + participant controls establish
    /// membership independently; previews and landing pages never qualify.
    #[cfg(target_os = "macos")]
    fn confirmed_browser_calls() -> Vec<MeetingInfo> {
        // Names only: this runs every reconciliation tick.
        let Ok(mut sys) = sysinfo::System::new() else {
            return Vec::new();
        };
        sys.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::All,
            true,
            sysinfo::ProcessRefreshKind::nothing(),
        );
        let mut calls = Vec::new();
        for (pid, process) in sys.processes() {
            let Some(name) = process.name().to_str() else { continue };
            let Some((browser, _)) = super::scriptable_browser(name) else {
                continue;
            };
            // Helpers are audio candidates, not owners of the browser AX tree.
            if !name.eq_ignore_ascii_case(browser) {
                continue;
            }
            for (title, url) in super::browser_activity::visible_calls(pid.as_u32()) {
                let Some(platform) = super::classify_meeting_url(&url) else {
                    continue;
                };
                calls.push(MeetingInfo {
                    pid: pid.as_u32(),
                    app_name: browser.into(),
                    title,
                    url,
                    platform: platform.into(),
                    confidence: 90,
                    should_record: true,
                    is_using_mic: false,
                    is_playing_audio: false,
                });
            }
        }
        calls
    }

    /// First time each app outside meeting-record's catalogue was seen holding
    /// the mic while playing audio, by app path.
    static OTHER_APP_SEEN: std::sync::LazyLock<
        Mutex<std::collections::HashMap<std::path::PathBuf, std::time::Instant>>,
    > = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

    /// Calls in apps meeting-record does not know (Signal, WhatsApp, FaceTime, a
    /// niche video app): any app that keeps the microphone open while playing
    /// audio for OTHER_APP_CALL_MIN. These are offered, never auto-recorded
    /// (`should_record` is false), since a DAW or a voice tool can look the same.
    fn other_app_calls(known: &[meeting_record::Meeting]) -> Vec<MeetingInfo> {
        use crate::audio_dual_channel::app_bundle_path;
        use std::collections::HashMap;
        use std::path::PathBuf;

        let Ok(mut sys) = sysinfo::System::new() else {
            return Vec::new();
        };
        let mut app_of = |pid: u32| -> Option<(PathBuf, PathBuf)> {
            let spid = sysinfo::Pid::from_u32(pid);
            sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[spid]), true);
            let exe = sys.process(spid)?.exe()?.to_path_buf();
            Some((app_bundle_path(&exe), exe))
        };
        let own_app = std::env::current_exe().ok().map(|e| app_bundle_path(&e));
        // The crate's own detections, including ones filtered out above as a
        // lobby or pre-join page: those must not come back as a generic call.
        let known_apps: Vec<PathBuf> = known.iter().filter_map(|m| app_of(m.pid).map(|(app, _)| app)).collect();

        // (pid, name, using mic, playing audio) per app.
        let mut apps: HashMap<PathBuf, (u32, String, bool, bool)> = HashMap::new();
        for p in meeting_record::meetings::audio_processes() {
            if p.pid == std::process::id() || super::is_catalogued_app(&p.name, &p.bundle_id) {
                continue;
            }
            let Some((app, exe)) = app_of(p.pid) else { continue };
            if own_app.as_ref() == Some(&app) || known_apps.contains(&app) {
                continue;
            }
            let Some(name) = super::other_call_app_name(&p.name, &app, &exe) else {
                continue;
            };
            if super::is_audio_utility(&name, &p.bundle_id) || super::is_remote_desktop(&name, &p.bundle_id) {
                continue;
            }
            let entry = apps.entry(app).or_insert((p.pid, name, false, false));
            entry.2 |= p.is_using_mic;
            entry.3 |= p.is_playing_audio;
        }

        let now = std::time::Instant::now();
        let mut seen = OTHER_APP_SEEN.lock_or_recover();
        seen.retain(|app, _| apps.get(app).is_some_and(|a| a.2 && a.3));
        let mut calls = Vec::new();
        for (app, (pid, name, mic, playing)) in apps {
            if !(mic && playing) {
                continue;
            }
            let since = *seen.entry(app).or_insert(now);
            if now.duration_since(since) < super::OTHER_APP_CALL_MIN {
                continue;
            }
            calls.push(MeetingInfo {
                pid,
                app_name: name.clone(),
                title: String::new(),
                url: String::new(),
                // The app's own name: what the banner, tray and saved meeting show.
                platform: name,
                confidence: 70,
                should_record: false,
                is_using_mic: true,
                is_playing_audio: true,
            });
        }
        calls
    }

    /// Whether the app that runs `pid`, or any of its helper processes, has
    /// the microphone open. Browsers capture in a helper, not the main process.
    pub fn app_holds_mic(pid: u32) -> bool {
        use crate::audio_dual_channel::app_bundle_path;
        let using_mic: Vec<u32> = meetings::audio_processes()
            .iter()
            .filter(|p| p.is_using_mic)
            .map(|p| p.pid)
            .collect();
        if using_mic.is_empty() {
            return false;
        }
        // Only this app and the processes recording, with just their executable path.
        let pids: Vec<sysinfo::Pid> = std::iter::once(pid)
            .chain(using_mic.iter().copied())
            .map(sysinfo::Pid::from_u32)
            .collect();
        let Ok(mut sys) = sysinfo::System::new() else {
            return false;
        };
        sys.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&pids),
            true,
            sysinfo::ProcessRefreshKind::nothing().with_exe(sysinfo::UpdateKind::OnlyIfNotSet),
        );
        let app_of = |pid: u32| {
            sys.process(sysinfo::Pid::from_u32(pid))
                .and_then(|p| p.exe())
                .map(app_bundle_path)
        };
        let Some(app) = app_of(pid) else { return false };
        using_mic.iter().any(|&p| app_of(p).as_ref() == Some(&app))
    }

    /// Background watcher guard handle
    pub struct WatcherHandle {
        _watcher: Option<meeting_record::Watcher>,
    }

    pub fn start_watcher(
        app_handle: AppHandle,
        active_cache: Arc<Mutex<Vec<MeetingInfo>>>,
    ) -> Result<WatcherHandle, String> {
        let app_handle_clone = app_handle.clone();
        let cache_clone = active_cache.clone();

        let watcher = meetings::watch(move |event, meeting| {
            let (title, url, platform, app_name) = meeting_names(
                &meeting.title,
                &meeting.url,
                meeting.platform.as_str(),
                &meeting.app_name,
                meeting.pid,
            );

            let state = browser_call_state(meeting.pid, &app_name, &url, &platform);
            let mut info = MeetingInfo {
                pid: meeting.pid,
                app_name,
                title,
                url,
                platform,
                confidence: meeting.confidence,
                should_record: meeting.should_record,
                is_using_mic: meeting.is_using_mic,
                is_playing_audio: meeting.is_playing_audio,
            };
            if info.title.trim().is_empty() {
                if let Some(name) = untitled_call_name(&info.platform, &info.app_name) {
                    info.title = name.into();
                }
            }

            let is_prejoin = apply_browser_call_state(&mut info, state);
            let mut cache = cache_clone.lock_or_recover();
            match event {
                MeetingEvent::Started => {
                    if is_prejoin || is_idle_chat_audio(&info) {
                        return;
                    }
                    if !info.should_record && info.confidence < 70 && !info.is_using_mic && !info.is_playing_audio {
                        return;
                    }
                    log::info!(
                        "[MEETING DETECTED] Started: {} - '{}' (pid: {}, confidence: {}%, controls: {}, auto-record: {})",
                        info.app_name,
                        info.title,
                        info.pid,
                        info.confidence,
                        state.label(),
                        info.should_record
                    );
                    if let Some(existing) = cache.iter_mut().find(|m| m.pid == info.pid) {
                        *existing = info.clone();
                    } else {
                        cache.push(info.clone());
                    }
                    let active_top = top_meeting(&cache);
                    sync_detector_tray(&app_handle_clone, active_top.as_ref());
                    let _ = app_handle_clone.emit(crate::events::MEETING_DETECTED, &info);
                }
                MeetingEvent::Updated => {
                    if is_prejoin {
                        // If window transitioned to pre-join or lobby, the active call has ended
                        if let Some(pos) = cache.iter().position(|m| m.pid == info.pid) {
                            let removed = cache.remove(pos);
                            log::info!(
                                "[MEETING ENDED] Transitioned to lobby/pre-join: {} - '{}'",
                                removed.app_name,
                                removed.title
                            );
                            let active_top = top_meeting(&cache);
                            sync_detector_tray(&app_handle_clone, active_top.as_ref());
                            let _ = app_handle_clone.emit(crate::events::MEETING_ENDED, &removed);
                        }
                        return;
                    }

                    if let Some(existing) = cache.iter_mut().find(|m| m.pid == info.pid) {
                        *existing = info.clone();
                        let active_top = top_meeting(&cache);
                        sync_detector_tray(&app_handle_clone, active_top.as_ref());
                        let _ = app_handle_clone.emit(crate::events::MEETING_CHANGED, &info);
                    } else if (info.should_record || info.confidence >= 70) && !is_idle_chat_audio(&info) {
                        cache.push(info.clone());
                        let active_top = top_meeting(&cache);
                        sync_detector_tray(&app_handle_clone, active_top.as_ref());
                        let _ = app_handle_clone.emit(crate::events::MEETING_DETECTED, &info);
                    }
                }
                MeetingEvent::Ended => {
                    // Ended MUST never be suppressed by pre-join filter! A web
                    // call whose browser still has the mic is only out of sight;
                    // the reaper ends it once the browser lets the mic go.
                    let cached_web_call = cache
                        .iter()
                        .find(|m| m.pid == info.pid)
                        .filter(|m| web_call_outlives_scan(m))
                        .cloned();
                    if let Some(call) = cached_web_call {
                        if app_holds_mic(call.pid) {
                            log::info!(
                                "[MEETING] {} reported '{}' ended, but it still has the mic; keeping the call",
                                call.app_name,
                                call.title
                            );
                            return;
                        }
                    }
                    log::info!(
                        "[MEETING ENDED] Ended: {} - '{}' (pid: {})",
                        info.app_name,
                        info.title,
                        info.pid
                    );
                    cache.retain(|m| m.pid != info.pid);
                    let active_top = top_meeting(&cache);
                    sync_detector_tray(&app_handle_clone, active_top.as_ref());
                    let _ = app_handle_clone.emit(crate::events::MEETING_ENDED, &info);
                }
            }
        })
        .map_err(|e| format!("Failed to start meeting watcher: {}", e))?;

        Ok(WatcherHandle {
            _watcher: Some(watcher),
        })
    }
}

/// Helper function to synchronously reflect active meeting state into the system tray icon & menu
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

        let plat = meeting.map(|m| m.platform.as_str());
        let pid = meeting.map(|m| m.pid);
        let proc = meeting.map(|m| m.app_name.as_str());

        let _ = crate::tray::update_tray_icon_with_meeting(app, app_state, plat, proc, pid);
        let meeting_info = plat.zip(pid);
        crate::tray::update_tray_menu(app, loaded, meeting_info, is_recording);
    }
}

// ── Linux Fallback Implementation ───────────────────────────────────────────

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform_impl {
    use super::*;

    pub fn app_holds_mic(_pid: u32) -> bool {
        false
    }

    pub fn scan_meetings() -> Vec<MeetingInfo> {
        let mut results = Vec::new();
        // Process names only: `new_all` also gathered CPU, memory, disks,
        // networks and sensors on every reconciliation tick.
        let Ok(mut sys) = sysinfo::System::new() else {
            return Vec::new();
        };
        sys.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::All,
            true,
            sysinfo::ProcessRefreshKind::nothing(),
        );

        for (pid, process) in sys.processes() {
            let name = process.name().to_string_lossy().to_lowercase();
            let platform = if name.contains("zoom") {
                Some(("Zoom", "zoom"))
            } else if name.contains("teams") {
                Some(("Microsoft Teams", "teams"))
            } else if name.contains("slack") {
                Some(("Slack", "slack"))
            } else if name.contains("discord") {
                Some(("Discord", "discord"))
            } else if name.contains("webex") {
                Some(("Cisco Webex", "webex"))
            } else {
                None
            };

            if let Some((app_name, platform_str)) = platform {
                results.push(MeetingInfo {
                    pid: pid.as_u32(),
                    app_name: app_name.to_string(),
                    title: "".to_string(),
                    url: "".to_string(),
                    platform: platform_str.to_string(),
                    confidence: 50,
                    should_record: true,
                    is_using_mic: true,
                    is_playing_audio: true,
                });
            }
        }

        results
    }

    pub struct WatcherHandle;

    pub fn start_watcher(
        _app_handle: AppHandle,
        _active_cache: Arc<Mutex<Vec<MeetingInfo>>>,
    ) -> Result<WatcherHandle, String> {
        Ok(WatcherHandle)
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

/// Whether a reconciliation scan still sees a cached meeting.
/// One reconciliation of the cached meetings with a scan. A cached meeting
/// missing from `REAPER_MISSES_BEFORE_END` scans in a row is closed, unless
/// its app still holds the mic (`mic_held`) or it is a test fixture; a live
/// call the scan sees but the cache lacks is adopted (the watcher only reports
/// transitions, so a pruned call would otherwise never come back). Returns
/// (closed, adopted).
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
    watcher_handle: Arc<Mutex<Option<platform_impl::WatcherHandle>>>,
    is_watching: Arc<AtomicBool>,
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
        }
    }

    /// Perform a synchronous scan of running audio processes and windows.
    pub fn scan(&self) -> Vec<MeetingInfo> {
        self.explicit_scan_count.fetch_add(1, Ordering::Relaxed);
        let detected = platform_impl::scan_meetings();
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

    /// Start the background watcher to emit meeting events to the frontend.
    pub fn start_watching(&self, app_handle: AppHandle) -> Result<(), String> {
        if self.is_watching.load(Ordering::SeqCst) {
            return Ok(());
        }

        let handle = platform_impl::start_watcher(app_handle.clone(), self.active_meetings.clone())?;
        *self.watcher_handle.lock_or_recover() = Some(handle);
        self.is_watching.store(true, Ordering::SeqCst);
        log::info!("[INFO] Meeting detection background watcher active");

        // Spawn periodic background liveness reaper and scan reconciler
        let is_watching_reaper = self.is_watching.clone();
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
            while is_watching_reaper.load(Ordering::SeqCst) {
                tokio::time::sleep(RECONCILE_INTERVAL).await;
                if !is_watching_reaper.load(Ordering::SeqCst) {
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
                let mut dead_meetings = Vec::new();
                {
                    let cache = active_cache_reaper.lock_or_recover();
                    for m in cache.iter() {
                        if m.pid > 0 && m.pid != 99999 && sys.process(sysinfo::Pid::from_u32(m.pid)).is_none() {
                            dead_meetings.push(m.clone());
                        }
                    }
                }

                let mut changed = false;
                if !dead_meetings.is_empty() {
                    let mut cache = active_cache_reaper.lock_or_recover();
                    for dead in dead_meetings {
                        log::info!(
                            "[MEETING REAPER] Process PID {} exited, pruning meeting: {} - '{}'",
                            dead.pid,
                            dead.app_name,
                            dead.title
                        );
                        cache.retain(|m| m.pid != dead.pid);
                        let _ = app_handle_reaper.emit(crate::events::MEETING_ENDED, &dead);
                        changed = true;
                    }
                }

                // 2. Periodic reconciliation with real OS scan. It can walk a
                // browser's accessibility tree and run osascript, so it runs on a
                // blocking thread rather than an async-runtime worker.
                let scanned = tauri::async_runtime::spawn_blocking(platform_impl::scan_meetings)
                    .await
                    .unwrap_or_default();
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
                            .filter(|pid| platform_impl::app_holds_mic(*pid))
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

                for promoted in promoted_meetings {
                    log::info!(
                        "[MEETING REAPER] Call confirmed (in-call controls): {} - '{}' (pid: {})",
                        promoted.app_name,
                        promoted.title,
                        promoted.pid
                    );
                    let _ = app_handle_reaper.emit(crate::events::MEETING_CHANGED, &promoted);
                    changed = true;
                }

                for adopted in adopted_meetings {
                    log::info!(
                        "[MEETING REAPER] Adopted live call missed by watcher: {} - '{}' (pid: {})",
                        adopted.app_name,
                        adopted.title,
                        adopted.pid
                    );
                    let _ = app_handle_reaper.emit(crate::events::MEETING_DETECTED, &adopted);
                    changed = true;
                }

                for closed in closed_meetings {
                    log::info!(
                        "[MEETING REAPER] Call closed (unscanned): {} - '{}' (pid: {})",
                        closed.app_name,
                        closed.title,
                        closed.pid
                    );
                    let _ = app_handle_reaper.emit(crate::events::MEETING_ENDED, &closed);
                    changed = true;
                }

                if changed {
                    let cache = active_cache_reaper.lock_or_recover();
                    let active_top = top_meeting(&cache);
                    sync_detector_tray(&app_handle_reaper, active_top.as_ref());
                }
            }
        });

        Ok(())
    }

    /// Stop the background watcher.
    pub fn stop_watching(&self) {
        *self.watcher_handle.lock_or_recover() = None;
        self.is_watching.store(false, Ordering::SeqCst);
        log::info!("[INFO] Meeting detection background watcher stopped");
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
        let mut cache = self.active_meetings.lock_or_recover();
        if let Some(existing) = cache.iter_mut().find(|m| m.pid == info.pid) {
            *existing = info.clone();
        } else {
            cache.push(info.clone());
        }
        sync_detector_tray(app_handle, Some(&info));
        let _ = app_handle.emit(crate::events::MEETING_DETECTED, &info);
    }

    /// Clears simulated meetings for testing and emits `meeting-ended`
    pub fn clear_test_meetings(&self, app_handle: &AppHandle) {
        let mut cache = self.active_meetings.lock_or_recover();
        let ended: Vec<_> = cache.iter().filter(|m| is_test_fixture(m)).cloned().collect();
        cache.retain(|m| !is_test_fixture(m));
        sync_detector_tray(app_handle, top_meeting(&cache).as_ref());
        for m in ended {
            let _ = app_handle.emit(crate::events::MEETING_ENDED, &m);
        }
    }
}

#[cfg(test)]
mod tests {
    /// Exercise the actual scanner repeatedly on one long-lived worker, as the
    /// reaper does. Requires a desktop session with an audio-active browser to
    /// cover meeting-record's NSWorkspace enumeration.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "native desktop memory stress test; run with --ignored --nocapture"]
    fn repeated_meeting_scans_release_temporary_appkit_objects() {
        std::thread::spawn(|| {
            for _ in 0..30 {
                super::platform_impl::scan_meetings();
            }
            crate::memory::trim_process_memory();
            let start = crate::memory::process_memory_stats().working_set_bytes;
            for _ in 0..1000 {
                super::platform_impl::scan_meetings();
            }
            crate::memory::trim_process_memory();
            let end = crate::memory::process_memory_stats().working_set_bytes;
            eprintln!("meeting scan footprint: start={start}, end={end}");
            assert!(
                end <= start + 8 * 1024 * 1024,
                "temporary AppKit objects accumulated across scans: {start} -> {end}"
            );
        })
        .join()
        .expect("scan worker panicked");
    }

    #[test]
    fn a_known_meeting_precedes_an_unrelated_audio_bridge() {
        // The tray's pick agrees with the sorted order, whatever the cache order.
        {
            let bridge = super::MeetingInfo {
                pid: 1,
                app_name: "Unknown Voice App".into(),
                title: "".into(),
                url: "".into(),
                platform: "other".into(),
                confidence: 90,
                should_record: false,
                is_using_mic: true,
                is_playing_audio: true,
            };
            let call = super::MeetingInfo {
                pid: 2,
                platform: "meet".into(),
                should_record: true,
                confidence: 80,
                ..bridge.clone()
            };
            assert_eq!(super::top_meeting(&[bridge, call]).map(|m| m.pid), Some(2));
        }
        let bridge = super::MeetingInfo {
            pid: 1,
            app_name: "Unknown Voice App".into(),
            title: "".into(),
            url: "".into(),
            platform: "other".into(),
            confidence: 90,
            should_record: false,
            is_using_mic: true,
            is_playing_audio: true,
        };
        let call = super::MeetingInfo {
            pid: 2,
            platform: "meet".into(),
            should_record: true,
            confidence: 80,
            ..bridge.clone()
        };
        let mut meetings = vec![bridge, call];
        super::prioritize_meetings(&mut meetings);
        assert_eq!(meetings[0].pid, 2);
    }
    use super::*;
    use std::path::Path;

    #[test]
    fn catalogued_apps_are_left_to_meeting_record() {
        assert!(is_catalogued_app("Google Chrome Helper", "com.google.Chrome.helper"));
        assert!(is_catalogued_app("zoom.us", "us.zoom.xos"));
        assert!(is_catalogued_app("com.apple.WebKit.GPU", "com.apple.WebKit.GPU"));
        assert!(is_catalogued_app("ms-teams.exe", ""));
        assert!(is_catalogued_app("Chrome.exe", ""));
        assert!(!is_catalogued_app(
            "Signal Helper (Renderer)",
            "org.whispersystems.signal-desktop.helper.Renderer"
        ));
        assert!(!is_catalogued_app("WhatsApp.exe", ""));
    }

    #[test]
    fn other_apps_are_named_after_their_bundle_or_executable() {
        let signal = Path::new("/Applications/Signal.app");
        let helper =
            Path::new("/Applications/Signal.app/Contents/Frameworks/Signal Helper.app/Contents/MacOS/Signal Helper");
        assert_eq!(
            other_call_app_name("Signal Helper", signal, helper).as_deref(),
            Some("Signal")
        );
        let facetime = Path::new("/usr/libexec/avconferenced");
        assert_eq!(
            other_call_app_name("avconferenced", facetime, facetime).as_deref(),
            Some("FaceTime")
        );
        // OS daemons and bare executables on macOS are not apps the user runs.
        let daemon = Path::new("/System/Library/PrivateFrameworks/CoreSpeech.framework/corespeechd");
        assert_eq!(other_call_app_name("corespeechd", daemon, daemon), None);
    }

    #[test]
    fn volume_mixers_and_audio_routers_are_not_calls() {
        assert!(is_audio_utility("FineTune", "com.finetuneapp.FineTune"));
        assert!(is_audio_utility("FineTune", ""));
        assert!(is_audio_utility("SoundSource", "com.rogueamoeba.soundsource"));
        assert!(is_audio_utility("Audio Hijack", ""));
        assert!(is_audio_utility("BlackHole 2ch", ""));
        assert!(!is_audio_utility("Signal", "org.whispersystems.signal-desktop"));
        assert!(!is_audio_utility("WhatsApp", "net.whatsapp.WhatsApp"));
        assert!(!is_audio_utility("FaceTime", "com.apple.FaceTime"));
        // A name that merely starts with a utility's letters is not that utility.
        assert!(!is_audio_utility("Finetuned Calls", ""));
    }

    #[test]
    fn remote_desktop_sessions_are_not_calls() {
        assert!(is_remote_desktop("Jump Desktop Connect", "com.p5sys.jump.connect"));
        assert!(is_remote_desktop("Jump Desktop", "com.p5sys.jump.mac.client"));
        assert!(is_remote_desktop("JumpConnect", ""));
        assert!(is_remote_desktop("renamed", "com.p5sys.jump.connect"));
        assert!(!is_remote_desktop("Signal", "org.whispersystems.signal-desktop"));
        assert!(!is_remote_desktop("WhatsApp", ""));
        assert!(!is_remote_desktop("FaceTime", "com.apple.FaceTime"));
        assert!(!is_remote_desktop("Jump Desktop Notes", ""));
    }

    #[cfg(windows)]
    #[test]
    fn windows_system_processes_are_not_offered() {
        let whatsapp = Path::new(r"C:\Program Files\WindowsApps\WhatsApp\WhatsApp.exe");
        assert_eq!(
            other_call_app_name("WhatsApp.exe", whatsapp, whatsapp).as_deref(),
            Some("WhatsApp")
        );
        let svchost = Path::new(r"C:\Windows\System32\svchost.exe");
        assert_eq!(other_call_app_name("svchost.exe", svchost, svchost), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn applescript_runs_in_process() {
        // Runs as this process (no osascript): `current application` is us.
        let me = super::platform_impl::run_applescript(
            r#"use framework "Foundation"
return (current application's NSProcessInfo's processInfo()'s processIdentifier()) as text"#,
        );
        assert_eq!(me.as_deref(), Some(std::process::id().to_string().as_str()));
        assert_eq!(
            super::platform_impl::run_applescript(r#"return "a|||b" & linefeed & (2 + 3)"#).as_deref(),
            Some("a|||b\n5")
        );
        // A script error is reported as no listing, not a panic.
        assert_eq!(super::platform_impl::run_applescript(r#"error "denied""#), None);
        assert_eq!(super::platform_impl::run_applescript("this is not applescript"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn browsers_are_matched_by_name_for_tab_listing() {
        assert_eq!(
            scriptable_browser("Google Chrome"),
            Some(("Google Chrome", TabScript::Chromium))
        );
        assert_eq!(
            scriptable_browser("Google Chrome Helper (Renderer)"),
            Some(("Google Chrome", TabScript::Chromium))
        );
        assert_eq!(
            scriptable_browser("Google Chrome Beta"),
            Some(("Google Chrome Beta", TabScript::Chromium))
        );
        assert_eq!(scriptable_browser("Arc"), Some(("Arc", TabScript::Chromium)));
        assert_eq!(
            scriptable_browser("Microsoft Edge"),
            Some(("Microsoft Edge", TabScript::Chromium))
        );
        assert_eq!(
            scriptable_browser("Brave Browser"),
            Some(("Brave Browser", TabScript::Chromium))
        );
        assert_eq!(scriptable_browser("Safari"), Some(("Safari", TabScript::Safari)));
        assert_eq!(scriptable_browser("Archive Utility"), None);
        assert_eq!(scriptable_browser("firefox"), None);
        assert_eq!(scriptable_browser("zoom.us"), None);
    }

    #[test]
    fn a_web_call_outlives_a_lost_tab_but_apps_and_offers_do_not() {
        let call = |app: &str, platform: &str, url: &str, should_record: bool| MeetingInfo {
            pid: 1,
            app_name: app.into(),
            title: "Meet".into(),
            url: url.into(),
            platform: platform.into(),
            confidence: 90,
            should_record,
            is_using_mic: true,
            is_playing_audio: false,
        };
        assert!(web_call_outlives_scan(&call(
            "Google Chrome",
            "meet",
            "https://meet.google.com/meet/abc-defg-hij",
            true
        )));
        assert!(web_call_outlives_scan(&call(
            "Google Chrome Helper",
            "browser",
            "https://meet.google.com/abc-defg-hij",
            true
        )));
        assert!(web_call_outlives_scan(&call("Arc", "zoom", "", true)));
        assert!(web_call_outlives_scan(&call("msedge.exe", "teams", "", true)));
        // Native apps are judged by meeting-record; offered calls aren't recordings.
        assert!(!web_call_outlives_scan(&call("zoom.us", "zoom", "", true)));
        assert!(!web_call_outlives_scan(&call(
            "Google Chrome",
            "meet",
            "https://meet.google.com/abc-defg-hij",
            false
        )));
        assert!(!web_call_outlives_scan(&call(
            "Google Chrome",
            "browser",
            "https://example.com/",
            true
        )));
        assert!(!is_browser("Starcraft"));
    }

    fn meeting(pid: u32, app: &str, platform: &str, confidence: i32) -> MeetingInfo {
        MeetingInfo {
            pid,
            app_name: app.into(),
            title: format!("{app} call"),
            url: String::new(),
            platform: platform.into(),
            confidence,
            should_record: confidence >= 70,
            is_using_mic: true,
            is_playing_audio: true,
        }
    }

    #[test]
    fn a_meeting_ends_only_after_it_is_missing_from_consecutive_scans() {
        let mut cache = vec![meeting(10, "Slack Helper", "slack", 95)];
        let mut missed = std::collections::HashMap::new();
        let none = std::collections::HashSet::new();
        for _ in 1..REAPER_MISSES_BEFORE_END {
            let closed = reconcile(&mut cache, &[], &none, &mut missed).closed;
            assert!(
                closed.is_empty() && cache.len() == 1,
                "one missed scan is not an ending"
            );
        }
        let closed = reconcile(&mut cache, &[], &none, &mut missed).closed;
        assert_eq!(closed.len(), 1);
        assert!(cache.is_empty() && missed.is_empty());
    }

    #[test]
    fn being_seen_again_resets_the_missed_count() {
        let call = meeting(10, "zoom.us", "zoom", 95);
        let mut cache = vec![call.clone()];
        let mut missed = std::collections::HashMap::new();
        let none = std::collections::HashSet::new();
        reconcile(&mut cache, &[], &none, &mut missed);
        reconcile(&mut cache, &[call], &none, &mut missed);
        assert!(missed.is_empty());
        let closed = reconcile(&mut cache, &[], &none, &mut missed).closed;
        assert!(closed.is_empty(), "the count restarted after the call was seen");
    }

    #[test]
    fn a_web_call_whose_browser_holds_the_mic_survives_missed_scans() {
        let mut cache = vec![meeting(20, "Google Chrome", "meet", 90)];
        let mut missed = std::collections::HashMap::new();
        let held = std::collections::HashSet::from([20]);
        for _ in 0..5 {
            let closed = reconcile(&mut cache, &[], &held, &mut missed).closed;
            assert!(closed.is_empty());
        }
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn a_live_call_the_cache_lacks_is_adopted_but_a_weak_or_known_one_is_not() {
        let mut cache = vec![meeting(30, "zoom.us", "zoom", 95)];
        let mut missed = std::collections::HashMap::new();
        let none = std::collections::HashSet::new();
        let scanned = [
            meeting(30, "zoom.us", "zoom", 95),       // already cached
            meeting(31, "Slack Helper", "slack", 95), // live, new
            meeting(32, "Signal", "other", 40),       // offered only
        ];
        let Reconciled { closed, adopted, .. } = reconcile(&mut cache, &scanned, &none, &mut missed);
        assert!(closed.is_empty());
        assert_eq!(adopted.iter().map(|m| m.pid).collect::<Vec<_>>(), [31]);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn test_fixtures_are_never_reaped() {
        let mut fixture = meeting(99999, "Taurscribe Test", "meet", 95);
        fixture.app_name = "Taurscribe Test".into();
        let mut cache = vec![fixture];
        let mut missed = std::collections::HashMap::new();
        let none = std::collections::HashSet::new();
        let keep = is_test_fixture(&cache[0]);
        for _ in 0..5 {
            reconcile(&mut cache, &[], &none, &mut missed);
        }
        assert_eq!(cache.len(), usize::from(keep));
    }

    #[test]
    fn untitled_calls_in_meeting_apps_get_a_name_but_browsers_do_not() {
        // A Slack huddle's audio runs in a helper with no window title.
        assert_eq!(untitled_call_name("slack", "Slack Helper"), Some("Slack huddle"));
        assert_eq!(untitled_call_name("zoom", "zoom.us"), Some("Zoom meeting"));
        assert_eq!(
            untitled_call_name("teams", "Microsoft Teams"),
            Some("Microsoft Teams call")
        );
        assert_eq!(untitled_call_name("meet", "Google Chrome"), None);
        assert_eq!(untitled_call_name("browser", "Google Chrome Helper"), None);
        assert_eq!(untitled_call_name("slack", "Google Chrome"), None);
        assert_eq!(untitled_call_name("other", "Signal"), None);
        // A name is not a lobby: the call stays recordable.
        assert!(!is_prejoin_window_title("Slack huddle"));
    }

    #[test]
    fn webex_and_discord_calls_without_a_title_get_a_name_too() {
        assert_eq!(
            untitled_call_name("webex", "Cisco Webex Meetings"),
            Some("Webex meeting")
        );
        assert_eq!(untitled_call_name("discord", "Discord"), Some("Discord call"));
        // discord.com in a browser is not named: a browser process alone is no call.
        assert_eq!(untitled_call_name("discord", "Firefox"), None);
        assert_eq!(untitled_call_name("webex", "Arc"), None);
    }

    #[test]
    fn a_call_is_the_same_call_when_its_app_restarts_its_audio_process() {
        // A Slack huddle's helper process is replaced mid-call: same app, same
        // platform, new pid. It must neither end the call nor add a second one.
        let mut cache = vec![meeting(10, "Slack Helper", "slack", 95)];
        let mut missed = std::collections::HashMap::new();
        let none = std::collections::HashSet::new();
        let restarted = [meeting(11, "Slack Helper", "slack", 95)];
        for _ in 0..REAPER_MISSES_BEFORE_END + 1 {
            let r = reconcile(&mut cache, &restarted, &none, &mut missed);
            assert!(r.closed.is_empty() && r.adopted.is_empty() && r.promoted.is_empty());
        }
        assert_eq!(cache.len(), 1);
        // A call on the same platform in another app is another call.
        let other = [restarted[0].clone(), meeting(12, "Google Chrome", "slack", 95)];
        let r = reconcile(&mut cache, &other, &none, &mut missed);
        assert_eq!(r.adopted.iter().map(|m| m.pid).collect::<Vec<_>>(), [12]);
        // Without a platform, the app name alone does not make it the same call.
        let mut unknown = vec![meeting(20, "Signal", "", 95)];
        let lost = [meeting(21, "Signal", "", 95)];
        for _ in 1..REAPER_MISSES_BEFORE_END {
            reconcile(&mut unknown, &lost, &none, &mut missed);
        }
        let r = reconcile(&mut unknown, &lost, &none, &mut missed);
        assert_eq!(r.closed.iter().map(|m| m.pid).collect::<Vec<_>>(), [20]);
    }

    #[test]
    fn discord_playing_sound_without_the_mic_is_no_call() {
        let mut discord = meeting(40, "Discord", "discord", 70);
        discord.is_using_mic = false;
        assert!(is_idle_chat_audio(&discord), "a ping or a video in a channel");
        discord.is_using_mic = true;
        assert!(!is_idle_chat_audio(&discord), "in a voice channel");
        let mut web = meeting(41, "Google Chrome", "discord", 75);
        web.is_using_mic = false;
        assert!(is_idle_chat_audio(&web), "discord.com in a browser");
        // Other meeting apps keep their score: a Zoom or Meet call with the
        // mic muted is still a call.
        let mut zoom = meeting(42, "zoom.us", "zoom", 70);
        zoom.is_using_mic = false;
        assert!(!is_idle_chat_audio(&zoom));
    }

    #[test]
    fn test_is_prejoin_window_title() {
        assert!(is_prejoin_window_title("Zoom Waiting Room"));
        assert!(is_prejoin_window_title(
            "Please wait, the meeting host will let you in soon - Waiting Room"
        ));
        assert!(is_prejoin_window_title("Choose ONE Meeting Option"));
        assert!(is_prejoin_window_title("joining..."));
        assert!(is_prejoin_window_title("Joining Meeting"));
        assert!(is_prejoin_window_title("Preview Audio & Video"));
        assert!(is_prejoin_window_title("Meeting join | Taurscribe native Teams test"));
        assert!(is_prejoin_window_title("Meeting join"));

        // Live calls should NOT be filtered
        assert!(!is_prejoin_window_title("Weekly Team Standup (Zoom Meeting)"));
        assert!(!is_prejoin_window_title("Google Meet - Design Sync"));
        assert!(!is_prejoin_window_title("Microsoft Teams | Engineering Review"));
        assert!(!is_prejoin_window_title(
            "Taurscribe native Teams test | Microsoft Teams"
        ));
    }

    #[test]
    fn test_classify_meeting_url() {
        assert_eq!(
            classify_meeting_url("https://meet.google.com/msp-enhn-zci"),
            Some("meet")
        );
        assert_eq!(
            classify_meeting_url("https://meet.google.com/msp-enhn-zci?authuser=0"),
            Some("meet")
        );
        assert_eq!(classify_meeting_url("https://meet.google.com/home"), None);
        assert_eq!(classify_meeting_url("https://meet.google.com/landing"), None);
        assert_eq!(classify_meeting_url("https://teams.live.com/v2/"), Some("teams"));
        assert_eq!(
            classify_meeting_url("https://teams.live.com/meet/9343424118326?p=abc"),
            Some("teams")
        );
        assert_eq!(classify_meeting_url("https://teams.microsoft.com/v2/"), Some("teams"));
        assert_eq!(
            classify_meeting_url("https://app.zoom.us/wc/81234567890/join"),
            Some("zoom")
        );
        assert_eq!(
            classify_meeting_url("https://us05web.zoom.us/j/81234567890?pwd=x"),
            Some("zoom")
        );
        assert_eq!(classify_meeting_url("https://zoom.us/profile"), None);
        assert_eq!(classify_meeting_url("https://acme.webex.com/meet/jdoe"), Some("webex"));
        assert_eq!(
            classify_meeting_url("https://acme.webex.com/wbxmjs/joinservice/sites/acme/meeting"),
            Some("webex")
        );
        assert_eq!(classify_meeting_url("https://web.webex.com/sign-in"), None);
        assert_eq!(classify_meeting_url("https://www.youtube.com/watch?v=x"), None);
        assert_eq!(classify_meeting_url(""), None);
    }

    #[test]
    fn new_meet_route_is_recognized_without_accepting_home_or_invalid_rooms() {
        assert_eq!(
            classify_meeting_url("https://meet.google.com/meet/abc-defg-hij?authuser=1"),
            Some("meet")
        );
        assert_eq!(
            classify_meeting_url("https://meet.google.com/meet/abc-defg-hij?authuser=1&hs=122"),
            Some("meet")
        );
        for url in [
            "https://meet.google.com/meet",
            "https://meet.google.com/meet/",
            "https://meet.google.com/meet/home",
            "https://meet.google.com/meet/ab-defg-hij",
            "https://meet.google.com.evil.com/meet/abc-defg-hij",
        ] {
            assert_eq!(classify_meeting_url(url), None, "{url}");
        }
    }

    #[test]
    fn meet_room_identity_survives_redirects_accounts_and_query_changes() {
        assert_eq!(
            google_meet_room_id("https://meet.google.com/abc-defg-hij?hs=224"),
            google_meet_room_id("https://meet.google.com/meet/abc-defg-hij?authuser=1&hs=122#fragment")
        );
        assert_eq!(
            google_meet_room_id("https://meet.google.com/meet/abc-defg-hij/other"),
            None
        );
    }

    #[test]
    fn verified_live_controls_promote_a_mic_only_browser_but_lobbies_never_do() {
        let candidate = MeetingInfo {
            pid: 123,
            app_name: "Google Chrome".into(),
            title: "Meet".into(),
            url: "https://meet.google.com/meet/abc-defg-hij?authuser=1".into(),
            platform: "meet".into(),
            confidence: 65,
            should_record: false,
            is_using_mic: true,
            is_playing_audio: false,
        };
        let mut live = candidate.clone();
        assert!(!apply_browser_call_state(&mut live, BrowserCall::Live));
        assert!(live.should_record && live.confidence >= 70);
        let mut lobby = candidate.clone();
        lobby.confidence = 100;
        lobby.should_record = true;
        assert!(apply_browser_call_state(&mut lobby, BrowserCall::Lobby));
        let mut unknown = candidate.clone();
        unknown.title = "Meet - Planning".into();
        assert!(!apply_browser_call_state(&mut unknown, BrowserCall::Unknown));
        assert_eq!(unknown.confidence, 65);
        assert!(!unknown.should_record);
        // Another OS or browser, where controls are not read, keeps its score.
        let mut not_read = candidate.clone();
        not_read.title = "Meet - Planning".into();
        not_read.should_record = true;
        assert!(!apply_browser_call_state(&mut not_read, BrowserCall::NotRead));
        assert!(not_read.should_record);
        let mut no_title = candidate;
        no_title.title.clear();
        assert!(!apply_browser_call_state(&mut no_title, BrowserCall::Live));
        assert!(!no_title.title.is_empty());
    }

    #[test]
    fn a_meet_pre_join_page_with_unread_controls_is_offered_not_auto_recorded() {
        // Meet's pre-join page holds the mic for its preview and is titled with
        // the meeting's name, so the audio detector scores it as a call.
        let mut prejoin = MeetingInfo {
            pid: 2123,
            app_name: "Google Chrome".into(),
            title: "Meet - Weekly planning".into(),
            url: "https://meet.google.com/abc-defg-hij".into(),
            platform: "meet".into(),
            confidence: 95,
            should_record: true,
            is_using_mic: true,
            is_playing_audio: false,
        };
        assert!(!apply_browser_call_state(&mut prejoin, BrowserCall::Unknown));
        assert!(!prejoin.should_record, "unconfirmed pages must not auto-record");
        assert!(prejoin.confidence >= 70, "still offered with a Record button");

        // Joining shows the Leave button; reconciliation promotes the cached
        // offer so auto-record can start.
        let mut cache = vec![prejoin.clone()];
        let mut joined = prejoin.clone();
        assert!(!apply_browser_call_state(&mut joined, BrowserCall::Live));
        let mut missed = std::collections::HashMap::new();
        let none = std::collections::HashSet::new();
        let r = reconcile(&mut cache, std::slice::from_ref(&joined), &none, &mut missed);
        assert_eq!(r.promoted.len(), 1);
        assert!(r.adopted.is_empty() && r.closed.is_empty());
        assert!(cache[0].should_record);

        // A later unconfirmed read never demotes it.
        let r = reconcile(&mut cache, &[prejoin], &none, &mut missed);
        assert!(r.promoted.is_empty());
        assert!(cache[0].should_record);
    }

    #[test]
    fn meeting_urls_ignore_lookalike_hosts_and_bad_codes() {
        assert_eq!(
            classify_meeting_url("https://meet.google.com.evil.com/abc-defg-hij"),
            None
        );
        assert_eq!(classify_meeting_url("https://notzoom.us/j/123"), None);
        assert_eq!(
            classify_meeting_url("https://teams.microsoft.com.example.org/v2/"),
            None
        );
        assert_eq!(classify_meeting_url("https://meet.google.com/ab-defg-hij"), None);
        assert_eq!(classify_meeting_url("https://meet.google.com/ab1-defg-hij"), None);
        assert_eq!(classify_meeting_url("https://meet.google.com/abc-defg-hij-klm"), None);
    }

    #[test]
    fn meeting_urls_tolerate_case_ports_and_missing_scheme() {
        assert_eq!(
            classify_meeting_url("HTTPS://MEET.GOOGLE.COM/ABC-DEFG-HIJ"),
            Some("meet")
        );
        assert_eq!(classify_meeting_url("meet.google.com/abc-defg-hij"), Some("meet"));
        assert_eq!(classify_meeting_url("https://zoom.us:443/j/123"), Some("zoom"));
        assert_eq!(
            classify_meeting_url("https://meet.google.com/abc-defg-hij#frag"),
            Some("meet")
        );
        assert_eq!(classify_meeting_url("https://web.webex.com/meeting/abc"), Some("webex"));
        assert_eq!(classify_meeting_url("https://acme.webex.com/"), None);
    }

    #[test]
    fn the_webex_meetings_list_is_not_a_call() {
        assert_eq!(classify_meeting_url("https://web.webex.com/meetings"), None);
        assert_eq!(classify_meeting_url("https://web.webex.com/meetings/upcoming"), None);
        assert_eq!(
            classify_meeting_url("https://web.webex.com/meeting/abc?launchApp=true"),
            Some("webex")
        );
    }

    #[test]
    fn prejoin_titles_match_whole_title_for_bare_app_names() {
        assert!(is_prejoin_window_title("Google Meet"));
        assert!(is_prejoin_window_title("  meet".trim()));
        assert!(!is_prejoin_window_title("Meet with Sam"));
        assert!(!is_prejoin_window_title(""));
    }

    proptest::proptest! {
        #[test]
        fn classify_meeting_url_does_not_panic(url in "\\PC{0,300}") {
            let _ = classify_meeting_url(&url);
        }

        #[test]
        fn the_webex_meetings_list_is_never_a_call(
            rest in "[A-Za-z0-9/_?#.-]{0,40}",
        ) {
            let url = format!("https://web.webex.com/meetings{rest}");
            proptest::prop_assert!(classify_meeting_url(&url).is_none(), "{}", url);
        }
    }

    #[test]
    fn test_meeting_detector_scan() {
        let manager = MeetingDetectorManager::new();
        let status = manager.get_status();
        assert_eq!(status.supported, cfg!(any(target_os = "macos", target_os = "windows")));

        // Calling scan should not crash and should return a valid slice
        let meetings = manager.scan();
        println!("Scan returned {} active meetings:", meetings.len());
        for (i, m) in meetings.iter().enumerate() {
            println!(
                "  [{}] app='{}', platform='{}', title='{}', url='{}', pid={}, confidence={}%, should_record={}, is_using_mic={}, is_playing_audio={}",
                i + 1, m.app_name, m.platform, m.title, m.url, m.pid, m.confidence, m.should_record, m.is_using_mic, m.is_playing_audio
            );
        }
    }
}
