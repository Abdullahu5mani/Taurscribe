//! Live-call scan and watcher. The platform pools, AppleScript tab lookup,
//! other-app discovery, and the microphone check live here. Admission is one
//! function; the manager reconciles what this module reports.

// ── macOS & Windows Implementation ──────────────────────────────────────────

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) mod platform_impl {
    use super::super::*;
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
        let (browser, kind) = super::super::scriptable_browser(app_name)?;
        if let Some((title, url)) = super::super::browser_activity::active_call(pid, detected_url, detected_title) {
            let platform = super::super::classify_meeting_url(&url)?.to_string();
            return Some((title, url, platform, browser.into()));
        }
        let title_of = match kind {
            super::super::TabScript::Chromium => "title",
            super::super::TabScript::Safari => "name",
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
                let platform = super::super::classify_meeting_url(url.trim())?;
                Some((title.trim().to_string(), url.trim().to_string(), platform.to_string()))
            })
            .collect();
        // A preview tab can precede a live call in the tab order. Prefer a page
        // with actual call controls before an unknown or pre-join page.
        candidates.sort_by_key(|(_, url, platform)| {
            let room = super::super::google_meet_room_id(url);
            let matches_source =
                url == detected_url || room.as_deref().is_some_and(|room| detected_title.contains(room));
            if matches!(platform.as_str(), "meet" | "zoom") {
                match super::super::browser_activity::state(pid, url) {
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
    ///
    /// A script can block for as long as the browser doesn't answer: after an
    /// update macOS asks again whether Taurscribe may control the browser, and
    /// the Apple Event waits on that prompt. A detector waiting with it froze
    /// the whole app (2026-12-07), so callers give up after `SCRIPT_WAIT` and,
    /// while one script is stuck, new ones are skipped rather than queued.
    #[cfg(all(target_os = "macos", test))]
    pub(in crate::meeting_detector) fn run_applescript(source: &str) -> Option<String> {
        run_applescript_answered(source).flatten()
    }

    /// `None` when the script was skipped (another is stuck) or didn't answer
    /// in time; `Some(None)` when it answered with an error. Only an answer is
    /// worth caching: a skip says nothing about the browser.
    #[cfg(target_os = "macos")]
    fn run_applescript_answered(source: &str) -> Option<Option<String>> {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        const SCRIPT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
        static BUSY: AtomicBool = AtomicBool::new(false);
        type Job = (String, mpsc::Sender<Option<String>>);
        static RUNNER: std::sync::LazyLock<Mutex<Option<mpsc::Sender<Job>>>> = std::sync::LazyLock::new(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            let spawned = std::thread::Builder::new().name("applescript".into()).spawn(move || {
                for (source, reply) in rx {
                    let _ = reply.send(execute_applescript(&source));
                    BUSY.store(false, Ordering::SeqCst);
                }
            });
            Mutex::new(spawned.ok().map(|_| tx))
        });
        if BUSY.swap(true, Ordering::SeqCst) {
            return None;
        }
        let (reply, result) = mpsc::channel();
        let sent = RUNNER.lock().ok().and_then(|runner| runner.as_ref()?.send((source.to_string(), reply)).ok());
        if sent.is_none() {
            BUSY.store(false, Ordering::SeqCst);
            return Some(None);
        }
        match result.recv_timeout(SCRIPT_WAIT) {
            Ok(text) => Some(text),
            Err(_) => {
                log::warn!("[MEETING] A browser script hasn't answered in {}s; skipping it (is a permission prompt open?)", SCRIPT_WAIT.as_secs());
                None
            }
        }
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
        // Skipped or unanswered (a stuck script, a pending permission prompt):
        // not cached, so the next scan asks again instead of missing a call for 20 s.
        let listing = run_applescript_answered(script)?;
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

    #[cfg(test)]
    pub fn scan_meetings() -> Vec<MeetingInfo> {
        scan_meetings_probing(&[])
    }

    /// One scan. `cached_apps` are the apps of the calls already known: their
    /// browsers' call pages are read even without the mic (a muted call).
    pub fn scan_meetings_probing(cached_apps: &[String]) -> Vec<MeetingInfo> {
        // Reconciliation runs every 1.25 seconds on reusable Rust workers.
        // NSWorkspace's runningApplications creates autoreleased AppKit
        // objects; without a per-scan pool they accumulate until worker exit.
        // Only owned Rust values may leave this scope.
        crate::memory::with_platform_pool(|| scan_meetings_in_pool(cached_apps))
    }


    struct Admission {
        info: MeetingInfo,
        state: BrowserCall,
        lobby: bool,
        idle: bool,
        weak: bool,
    }

    /// Shared by the scan and the watcher: name the call, apply browser
    /// controls, and say whether it is a lobby, idle chat audio, or too weak
    /// to list. The scan still appends other-app and confirmed browser calls
    /// afterwards. The watcher still owns ignore, pre-join removal, and the
    /// ended-but-mic-held keep.
    fn admit(meeting: &meeting_record::Meeting) -> Admission {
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
        let lobby = apply_browser_call_state(&mut info, state);
        if is_unidentified_browser_call(&info) {
            info.should_record = false;
        }
        let idle = is_idle_chat_audio(&info);
        let weak = !info.should_record && info.confidence < 70 && !info.is_using_mic && !info.is_playing_audio;
        Admission {
            info,
            state,
            lobby,
            idle,
            weak,
        }
    }

    fn scan_meetings_in_pool(cached_apps: &[String]) -> Vec<MeetingInfo> {
        let detected = meetings::scan();
        let mut results = Vec::new();

        for m in &detected {
            let heard = admit(m);
            // An empty title is not a call the scan lists. The watcher does not
            // use that extra check: a started event can still carry one.
            if heard.lobby || heard.info.title.trim().is_empty() || heard.idle || heard.weak {
                continue;
            }
            results.push(heard.info);
        }

        results.extend(other_app_calls(&detected));
        #[cfg(not(target_os = "macos"))]
        let _ = cached_apps;
        #[cfg(target_os = "macos")]
        for call in confirmed_browser_calls(cached_apps) {
            // Keep an audio-service PID and measured audio flags when the audio
            // detector already found this room. Otherwise the browser PID lets
            // process capture resolve its owning app when audio starts later.
            if let Some(existing) = results.iter_mut().find(|m| {
                m.app_name == call.app_name
                    && m.platform == call.platform
                    && super::super::browser_activity::room_key(&m.url) == super::super::browser_activity::room_key(&call.url)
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
    fn confirmed_browser_calls(cached_apps: &[String]) -> Vec<MeetingInfo> {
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
            let Some((browser, _)) = super::super::scriptable_browser(name) else {
                continue;
            };
            // Helpers are audio candidates, not owners of the browser AX tree.
            if !name.eq_ignore_ascii_case(browser) {
                continue;
            }
            // Reading the page turns the browser's accessibility on, which is
            // only turned off after 10 s unread: reading every browser on
            // every scan kept it on for good. Only a browser in a call can
            // have one to confirm.
            if !super::super::probes_browser(browser, cached_apps, || app_holds_mic(pid.as_u32())) {
                continue;
            }
            for (title, url) in super::super::browser_activity::visible_calls(pid.as_u32()) {
                let Some(platform) = super::super::classify_meeting_url(&url) else {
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
            if p.pid == std::process::id() || super::super::is_catalogued_app(&p.name, &p.bundle_id) {
                continue;
            }
            let Some((app, exe)) = app_of(p.pid) else { continue };
            if own_app.as_ref() == Some(&app) || known_apps.contains(&app) {
                continue;
            }
            let Some(name) = super::super::other_call_app_name(&p.name, &app, &exe) else {
                continue;
            };
            if super::super::is_audio_utility(&name, &p.bundle_id) || super::super::is_remote_desktop(&name, &p.bundle_id) {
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
            if now.duration_since(since) < super::super::OTHER_APP_CALL_MIN {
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
            let heard = admit(meeting);
            let Admission { info, state, lobby, idle, weak } = heard;
            let ignored = crate::meeting_ignore::is_ignored(&info);
            // The cache is only locked to change it: telling the tray and the
            // window happens after (see `publish`).
            let news = match event {
                MeetingEvent::Started => {
                    if ignored {
                        log::info!(
                            "[MEETING] Not a call: {} - '{}' is on a site you ignore",
                            info.app_name,
                            info.title
                        );
                        return;
                    }
                    if lobby || idle || weak {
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
                    let mut cache = cache_clone.lock_or_recover();
                    let info = if let Some(existing) = cache.iter_mut().find(|m| m.pid == info.pid) {
                        *existing = keep_call_identity(existing, info);
                        existing.clone()
                    } else {
                        cache.push(info.clone());
                        info
                    };
                    vec![CallNews::Detected(info)]
                }
                MeetingEvent::Updated => {
                    let mut cache = cache_clone.lock_or_recover();
                    if lobby || ignored {
                        // If window transitioned to pre-join or lobby (or to a
                        // site the user ignores), the active call has ended
                        let Some(pos) = cache.iter().position(|m| m.pid == info.pid) else {
                            return;
                        };
                        let removed = cache.remove(pos);
                        log::info!(
                            "[MEETING ENDED] {}: {} - '{}'",
                            if ignored { "Now on a site you ignore" } else { "Transitioned to lobby/pre-join" },
                            removed.app_name,
                            removed.title
                        );
                        vec![CallNews::Ended(removed)]
                    } else if let Some(existing) = cache.iter_mut().find(|m| m.pid == info.pid) {
                        *existing = keep_call_identity(existing, info);
                        vec![CallNews::Changed(existing.clone())]
                    } else if (info.should_record || info.confidence >= 70) && !idle {
                        cache.push(info.clone());
                        vec![CallNews::Detected(info)]
                    } else {
                        return;
                    }
                }
                MeetingEvent::Ended => {
                    // Ended MUST never be suppressed by pre-join filter! A web
                    // call whose browser still has the mic is only out of sight;
                    // the reaper ends it once the browser lets the mic go.
                    let cached_web_call = cache_clone
                        .lock_or_recover()
                        .iter()
                        .find(|m| m.pid == info.pid)
                        .filter(|m| web_call_outlives_scan(m))
                        .cloned();
                    // Not under the cache's lock: this lists processes.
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
                    // A call that was never listed (a lobby, an ignored site) or
                    // that the reaper already ended is not ended again.
                    let removed = take_pid(&mut cache_clone.lock_or_recover(), info.pid);
                    if removed.is_empty() {
                        return;
                    }
                    log::info!(
                        "[MEETING ENDED] Ended: {} - '{}' (pid: {})",
                        info.app_name,
                        info.title,
                        info.pid
                    );
                    removed.into_iter().map(CallNews::Ended).collect()
                }
            };
            publish(&app_handle_clone, &cache_clone, news);
        })
        .map_err(|e| format!("Failed to start meeting watcher: {}", e))?;

        Ok(WatcherHandle {
            _watcher: Some(watcher),
        })
    }
}

// ── Linux Fallback Implementation ───────────────────────────────────────────

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(super) mod platform_impl {
    use super::super::*;

    pub fn app_holds_mic(_pid: u32) -> bool {
        false
    }

    #[cfg(test)]
    pub fn scan_meetings() -> Vec<MeetingInfo> {
        scan_meetings_probing(&[])
    }

    pub fn scan_meetings_probing(_cached_apps: &[String]) -> Vec<MeetingInfo> {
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
            let name = process.name().to_string_lossy();
            let platform = super::super::linux_process_platform(&name);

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
