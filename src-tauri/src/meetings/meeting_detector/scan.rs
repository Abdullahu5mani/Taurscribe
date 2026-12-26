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
        detected_platform: &str,
    ) -> Option<(String, String, String, String)> {
        let (browser, kind) = super::super::scriptable_browser(app_name)?;
        if let Some((title, url)) = super::super::browser_activity::active_call(pid, detected_url, detected_title) {
            let platform = super::super::classify_meeting_url(&url)?.to_string();
            return Some((title, url, platform, browser.into()));
        }
        // The browser's own word on which tabs use the microphone, if it says.
        let recording = super::super::browser_activity::recording_tabs(pid);
        // Otherwise a site in front that is not a call page's address is what
        // has the microphone: a tab merely open elsewhere must not lend it its
        // name. (Meet's and Zoom's own landing pages can sit in front of their
        // call.) Some browsers give only what the address bar shows, without a
        // scheme.
        if recording.is_empty()
            && !matches!(detected_platform, "meet" | "zoom")
            && crate::meetings::meeting_ignore::normalize(detected_url).is_some_and(|site| site.contains('.'))
            && super::super::classify_meeting_url(detected_url).is_none()
        {
            return None;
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
        // No listing (Automation not allowed) still leaves the page in front.
        let listing = tab_listing(browser, &script).unwrap_or_default();
        let front = Tab {
            title: detected_title.trim().into(),
            url: detected_url.trim().into(),
            platform: detected_platform.into(),
        };
        let tab = call_tab(&listing, front, &recording, |url| {
            super::super::browser_activity::state(pid, url)
        })?;
        Some((tab.title, tab.url, tab.platform, browser.to_string()))
    }

    #[cfg(any(target_os = "macos", test))]
    #[derive(Clone, Debug, PartialEq)]
    pub(in crate::meetings::meeting_detector) struct Tab {
        pub title: String,
        pub url: String,
        pub platform: String,
    }

    /// The tab a browser's call is in: of the `listing` (a "title|||address"
    /// line per tab) and the page in `front`, the one to name it after.
    /// `recording`: titles of the tabs the browser says use the microphone;
    /// when it names any, the call is in one of them. `state` is what a page's
    /// own controls say (`None` when it can't be read, as in a background tab).
    #[cfg(any(target_os = "macos", test))]
    pub(in crate::meetings::meeting_detector) fn call_tab(
        listing: &str,
        front: Tab,
        recording: &[String],
        state: impl Fn(&str) -> Option<bool>,
    ) -> Option<Tab> {
        let mut candidates: Vec<Tab> = listing
            .lines()
            .filter_map(|line| {
                let (title, url) = line.split_once("|||")?;
                let platform = super::super::classify_meeting_url(url.trim())?;
                Some(Tab {
                    title: title.trim().into(),
                    url: url.trim().into(),
                    platform: platform.into(),
                })
            })
            .collect();
        // The listing is reused for a while, so a page opened since is not in it.
        if let Some(platform) = super::super::classify_meeting_url(&front.url) {
            if !candidates.iter().any(|tab| tab.url == front.url) {
                let platform = platform.into();
                candidates.push(Tab {
                    platform,
                    ..front.clone()
                });
            }
        }
        let is_front = |tab: &Tab| {
            tab.url == front.url
                || super::super::google_meet_room_id(&tab.url).is_some_and(|room| front.title.contains(&room))
        };
        // The service the page in front belongs to, if it is one's.
        let service = super::super::classify_meeting_url(&front.url)
            .or_else(|| (!super::super::is_generic(&front.platform)).then_some(front.platform.as_str()));
        candidates.retain(|tab| {
            if !recording.is_empty() {
                // A tab's own title can be cut or a moment old in either place.
                return !tab.title.is_empty()
                    && recording
                        .iter()
                        .any(|title| title.starts_with(&tab.title) || tab.title.starts_with(title.as_str()));
            }
            // With a call service in front, a tab of another service that is
            // merely open says nothing: a Teams chat gave its name to a new
            // Meet page, and was recorded.
            is_front(tab) || state(&tab.url) == Some(true) || service.is_none_or(|service| service == tab.platform)
        });
        // A preview tab can precede a live call in the tab order. Prefer a page
        // with actual call controls before an unknown or pre-join page.
        candidates.sort_by_key(|tab| match state(&tab.url) {
            Some(true) => 0,
            _ if is_front(tab) => 1,
            None => 2,
            Some(false) => 3,
        });
        candidates.into_iter().next()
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
    pub(in crate::meetings::meeting_detector) fn run_applescript(source: &str) -> Option<String> {
        match run_applescript_answered(source) {
            ScriptReply::Answered(text) => text,
            ScriptReply::Busy | ScriptReply::TimedOut => None,
        }
    }

    /// How one script went. Only an answer is worth caching: a skip says
    /// nothing about the browser. Returned to the caller, not kept in a shared
    /// flag, so a concurrent listing of another browser can't take this one's
    /// timeout (and back off the wrong browser).
    #[derive(Debug, Clone, PartialEq, Eq)]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) enum ScriptReply {
        /// The script ran: its text, or `None` when it answered with an error.
        Answered(Option<String>),
        /// Skipped because another script is stuck.
        Busy,
        /// Didn't answer within `SCRIPT_WAIT`.
        TimedOut,
    }

    #[cfg(target_os = "macos")]
    fn run_applescript_answered(source: &str) -> ScriptReply {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        const SCRIPT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
        static BUSY: AtomicBool = AtomicBool::new(false);
        type Job = (String, mpsc::Sender<Option<String>>);
        static RUNNER: std::sync::LazyLock<Mutex<Option<mpsc::Sender<Job>>>> = std::sync::LazyLock::new(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            let spawned = std::thread::Builder::new().name("applescript".into()).spawn(move || {
                for (source, reply) in rx {
                    let text = execute_applescript(&source);
                    // Before the reply: its caller may run the next script at once.
                    BUSY.store(false, Ordering::SeqCst);
                    let _ = reply.send(text);
                }
            });
            Mutex::new(spawned.ok().map(|_| tx))
        });
        if BUSY.swap(true, Ordering::SeqCst) {
            return ScriptReply::Busy;
        }
        let (reply, result) = mpsc::channel();
        let sent = RUNNER
            .lock()
            .ok()
            .and_then(|runner| runner.as_ref()?.send((source.to_string(), reply)).ok());
        if sent.is_none() {
            BUSY.store(false, Ordering::SeqCst);
            return ScriptReply::Answered(None);
        }
        match result.recv_timeout(SCRIPT_WAIT) {
            Ok(text) => ScriptReply::Answered(text),
            Err(_) => {
                log::warn!(
                    "[MEETING] A browser script hasn't answered in {}s; skipping it (is a permission prompt open?)",
                    SCRIPT_WAIT.as_secs()
                );
                ScriptReply::TimedOut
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
    /// A listing that failed (Automation not allowed) is tried again this rarely.
    #[cfg(target_os = "macos")]
    const FAILED_LISTING_TTL: std::time::Duration = std::time::Duration::from_secs(120);

    /// After a browser's script times out it isn't asked again for a while:
    /// each try stalled the call scan 5 s and logged a warning, every few
    /// seconds for as long as the browser was stuck (audit F24). 30 s, then
    /// twice as long each time, up to 5 minutes; an answer clears it.
    #[derive(Default)]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) struct Backoff {
        until: Option<std::time::Instant>,
        last: Option<std::time::Duration>,
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    impl Backoff {
        const FIRST: std::time::Duration = std::time::Duration::from_secs(30);
        const MAX: std::time::Duration = std::time::Duration::from_secs(300);

        pub(super) fn waiting(&self, now: std::time::Instant) -> bool {
            self.until.is_some_and(|until| now < until)
        }
        pub(super) fn timed_out(&mut self, now: std::time::Instant) {
            let next = self.last.map_or(Self::FIRST, |d| (d * 2).min(Self::MAX));
            self.last = Some(next);
            self.until = Some(now + next);
        }
        pub(super) fn answered(&mut self) {
            *self = Self::default();
        }
        /// Only this browser's own reply moves its backoff: a timeout backs
        /// it off, an answer clears it, a skip (another script stuck) does neither.
        pub(super) fn note(&mut self, reply: &ScriptReply, now: std::time::Instant) {
            match reply {
                ScriptReply::TimedOut => self.timed_out(now),
                ScriptReply::Answered(_) => self.answered(),
                ScriptReply::Busy => {}
            }
        }
    }

    #[cfg(target_os = "macos")]
    static BACKOFFS: std::sync::LazyLock<Mutex<std::collections::HashMap<String, Backoff>>> =
        std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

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
            let ttl = if listing.is_some() {
                TAB_LISTING_TTL
            } else {
                FAILED_LISTING_TTL
            };
            if at.elapsed() < ttl {
                return listing.clone();
            }
        }
        let now = std::time::Instant::now();
        if BACKOFFS.lock().ok()?.get(browser).is_some_and(|b| b.waiting(now)) {
            return None;
        }
        let reply = run_applescript_answered(script);
        if let Ok(mut backoffs) = BACKOFFS.lock() {
            match &reply {
                ScriptReply::TimedOut => backoffs.entry(browser.to_string()).or_default().note(&reply, now),
                _ => {
                    if let Some(b) = backoffs.get_mut(browser) {
                        b.note(&reply, now);
                    }
                }
            }
        }
        // Skipped (another script is stuck) or timed out: not cached, so the next scan asks again.
        let ScriptReply::Answered(listing) = reply else {
            return None;
        };
        if let Ok(mut cache) = TAB_LISTINGS.lock() {
            cache.insert(browser.to_string(), (std::time::Instant::now(), listing.clone()));
        }
        listing
    }

    /// Stands in for a browser's answer, so a test never talks to one.
    #[cfg(all(target_os = "macos", test))]
    pub(in crate::meetings::meeting_detector) fn seed_tab_listing(browser: &str, listing: &str) {
        let answer = (std::time::Instant::now(), Some(listing.to_string()));
        TAB_LISTINGS.lock().unwrap().insert(browser.to_string(), answer);
    }

    /// A detected meeting's title, URL, platform and app name. A browser call
    /// takes them from its page, which the audio detector cannot see.
    fn meeting_names(meeting: &meeting_record::Meeting) -> (String, String, String, String) {
        let (title, url, app_name) = (&meeting.title, &meeting.url, &meeting.app_name);
        let platform = meeting.platform.as_str();
        #[cfg(target_os = "macos")]
        if title.trim().is_empty() || is_browser(app_name) || matches!(platform, "browser" | "other" | "meet") {
            if let Some(tab) = resolve_browser_tab_info(app_name, meeting.pid, title, url, platform) {
                return tab;
            }
        }
        // Windows gives the address of the page in front, but not whose it is.
        #[cfg(target_os = "windows")]
        if is_browser(app_name) && meeting.is_using_mic {
            use super::super::{browser_activity, classify_meeting_url};
            if let Some((title, url)) = browser_activity::active_call(meeting.pid, url, title) {
                if let Some(platform) = classify_meeting_url(&url) {
                    return (title, url, platform.into(), app_name.clone());
                }
            }
            if let Some(platform) = classify_meeting_url(url) {
                return (title.clone(), url.clone(), platform.into(), app_name.clone());
            }
        }
        (title.clone(), url.clone(), platform.into(), app_name.clone())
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
        crate::app::memory::with_platform_pool(|| scan_meetings_in_pool(cached_apps))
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
        let (title, url, platform, app_name) = meeting_names(meeting);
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
        if is_browser(&info.app_name) && is_browser_question(&info.title) {
            info.title = call_name(&info.platform).unwrap_or_default().into();
        }
        if info.title.trim().is_empty() {
            if let Some(name) = untitled_call_name(&info.platform, &info.app_name) {
                info.title = name.into();
            }
        }
        let lobby = apply_browser_call_state(&mut info, state);
        if is_unknown_site_browser_call(&info) || is_listen_only_call(&info, state == BrowserCall::Live) {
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
                    && super::super::room_key(&m.url) == super::super::room_key(&call.url)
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
        use crate::audio::audio_dual_channel::app_bundle_path;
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
            if super::super::is_audio_utility(&name, &p.bundle_id)
                || super::super::is_remote_desktop(&name, &p.bundle_id)
            {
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
        use crate::audio::audio_dual_channel::app_bundle_path;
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
            let news = watcher_report(&cache_clone, event, meeting, app_holds_mic);
            publish(&app_handle_clone, &cache_clone, news);
        })
        .map_err(|e| format!("Failed to start meeting watcher: {}", e))?;

        Ok(WatcherHandle {
            _watcher: Some(watcher),
        })
    }

    /// What one of the watcher's reports changes in the cache of calls.
    /// `holds_mic` asks whether an app still has the microphone. The cache is
    /// only locked to change it: telling the tray and the window happens after
    /// (see `publish`).
    pub(in crate::meetings::meeting_detector) fn watcher_report(
        cached: &Mutex<Vec<MeetingInfo>>,
        event: MeetingEvent,
        meeting: &meeting_record::Meeting,
        holds_mic: impl FnOnce(u32) -> bool,
    ) -> Vec<CallNews> {
        let heard = admit(meeting);
        let Admission {
            info,
            state,
            lobby,
            idle,
            weak,
        } = heard;
        let ignored = crate::meetings::meeting_ignore::is_ignored(&info);
        match event {
            MeetingEvent::Started => {
                if ignored {
                    log::info!(
                        "[MEETING] Not a call: {} - '{}' is on a site you ignore",
                        info.app_name,
                        crate::app::log_file::spoken(&info.title)
                    );
                    return Vec::new();
                }
                if lobby || idle || weak {
                    return Vec::new();
                }
                log::info!(
                    "[MEETING DETECTED] Started: {} - '{}' (pid: {}, confidence: {}%, controls: {}, auto-record: {})",
                    info.app_name,
                    crate::app::log_file::spoken(&info.title),
                    info.pid,
                    info.confidence,
                    state.label(),
                    info.should_record
                );
                let mut cache = cached.lock_or_recover();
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
                let mut cache = cached.lock_or_recover();
                if lobby || ignored {
                    // The call's page showing pre-join or lobby controls (or
                    // a site the user ignores) means it has ended. take_pid
                    // records the ending, so a scan already in flight cannot
                    // bring the call back.
                    let over = cache.iter().any(|m| m.pid == info.pid && ends_call(m, &info, ignored));
                    let removed = if over {
                        take_pid(&mut cache, info.pid)
                    } else {
                        Vec::new()
                    };
                    if removed.is_empty() {
                        return Vec::new();
                    }
                    for ended in &removed {
                        log::info!(
                            "[MEETING ENDED] {}: {} - '{}'",
                            if ignored {
                                "Now on a site you ignore"
                            } else {
                                "Transitioned to lobby/pre-join"
                            },
                            ended.app_name,
                            crate::app::log_file::spoken(&ended.title)
                        );
                    }
                    removed.into_iter().map(CallNews::Ended).collect()
                } else if let Some(existing) = cache.iter_mut().find(|m| m.pid == info.pid) {
                    *existing = keep_call_identity(existing, info);
                    vec![CallNews::Changed(existing.clone())]
                } else if (info.should_record || info.confidence >= 70) && !idle {
                    cache.push(info.clone());
                    vec![CallNews::Detected(info)]
                } else {
                    Vec::new()
                }
            }
            MeetingEvent::Ended => {
                // Ended MUST never be suppressed by pre-join filter! A web
                // call whose browser still has the mic is only out of sight;
                // the reaper ends it once the browser lets the mic go.
                let cached_web_call = cached
                    .lock_or_recover()
                    .iter()
                    .find(|m| m.pid == info.pid)
                    .filter(|m| web_call_outlives_scan(m))
                    .cloned();
                // Not under the cache's lock: this lists processes.
                if let Some(call) = cached_web_call {
                    if holds_mic(call.pid) && !is_back_in_lobby(&call) {
                        log::info!(
                            "[MEETING] {} reported '{}' ended, but it still has the mic; keeping the call",
                            call.app_name,
                            crate::app::log_file::spoken(&call.title)
                        );
                        return Vec::new();
                    }
                }
                // A call that was never listed (a lobby, an ignored site) or
                // that the reaper already ended is not ended again.
                let removed = take_pid(&mut cached.lock_or_recover(), info.pid);
                if removed.is_empty() {
                    return Vec::new();
                }
                log::info!(
                    "[MEETING ENDED] Ended: {} - '{}' (pid: {})",
                    info.app_name,
                    crate::app::log_file::spoken(&info.title),
                    info.pid
                );
                removed.into_iter().map(CallNews::Ended).collect()
            }
        }
    }

    #[cfg(test)]
    mod backoff_tests {
        use super::Backoff;
        use std::time::{Duration, Instant};

        #[test]
        fn a_stuck_browser_is_left_alone_longer_each_time_until_it_answers() {
            let (mut b, t) = (Backoff::default(), Instant::now());
            assert!(!b.waiting(t));
            b.timed_out(t);
            assert!(b.waiting(t + Duration::from_secs(29)));
            assert!(!b.waiting(t + Duration::from_secs(31)));
            b.timed_out(t + Duration::from_secs(31));
            assert!(b.waiting(t + Duration::from_secs(90)), "60 s the second time");
            for _ in 0..10 {
                b.timed_out(t);
            }
            assert!(!b.waiting(t + Duration::from_secs(301)), "never more than 5 minutes");
            b.answered();
            assert!(!b.waiting(t));
        }

        /// E-12: a browser skipped because another browser's script is stuck
        /// is not backed off; only its own timeout does that.
        #[test]
        fn a_skipped_listing_never_backs_off_a_browser() {
            use super::ScriptReply;
            let t = Instant::now();
            let (mut stuck, mut healthy) = (Backoff::default(), Backoff::default());
            stuck.note(&ScriptReply::TimedOut, t);
            healthy.note(&ScriptReply::Busy, t);
            assert!(stuck.waiting(t + Duration::from_secs(1)));
            assert!(!healthy.waiting(t + Duration::from_secs(1)));
            healthy.note(&ScriptReply::TimedOut, t);
            healthy.note(&ScriptReply::Busy, t);
            assert!(
                healthy.waiting(t + Duration::from_secs(1)),
                "a skip doesn't clear a backoff either"
            );
            healthy.note(&ScriptReply::Answered(None), t);
            assert!(!healthy.waiting(t + Duration::from_secs(1)));
        }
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

        // A running process is all this can see: it is not a call, so it is
        // never auto-recorded and claims no microphone or audio.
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
                    should_record: false,
                    is_using_mic: false,
                    is_playing_audio: false,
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
