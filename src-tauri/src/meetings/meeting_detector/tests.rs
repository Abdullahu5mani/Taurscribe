/// Exercise the actual scanner repeatedly on one long-lived worker, as the
/// reaper does. Requires a desktop session with an audio-active browser to
/// cover meeting-record's NSWorkspace enumeration.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "native desktop memory stress test; run with --ignored --nocapture"]
fn repeated_meeting_scans_release_temporary_appkit_objects() {
    std::thread::spawn(|| {
        for _ in 0..30 {
            super::scan::platform_impl::scan_meetings();
        }
        crate::app::memory::trim_process_memory();
        let start = crate::app::memory::process_memory_stats().working_set_bytes;
        for _ in 0..1000 {
            super::scan::platform_impl::scan_meetings();
        }
        crate::app::memory::trim_process_memory();
        let end = crate::app::memory::process_memory_stats().working_set_bytes;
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
fn slack_webex_and_discord_stay_catalogued_apps() {
    assert!(is_catalogued_app("Slack Helper", "com.tinyspeck.slackmacgap"));
    assert!(is_catalogued_app("slack.exe", ""));
    assert!(is_catalogued_app("Cisco Webex Meetings", "com.cisco.webexmeetings"));
    assert!(is_catalogued_app("webexmta.exe", ""));
    assert!(is_catalogued_app("Discord", "com.hnc.discord"));
    assert!(is_catalogued_app("discord.exe", ""));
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

/// The script tests share one script thread, which skips while busy.
#[cfg(target_os = "macos")]
static SCRIPT_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "macos")]
#[test]
fn applescript_runs_in_process() {
    let _serial = SCRIPT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    // Runs as this process (no osascript): `current application` is us.
    let me = super::scan::platform_impl::run_applescript(
        r#"use framework "Foundation"
return (current application's NSProcessInfo's processInfo()'s processIdentifier()) as text"#,
    );
    assert_eq!(me.as_deref(), Some(std::process::id().to_string().as_str()));
    assert_eq!(
        super::scan::platform_impl::run_applescript(r#"return "a|||b" & linefeed & (2 + 3)"#).as_deref(),
        Some("a|||b\n5")
    );
    // A script error is reported as no listing, not a panic.
    assert_eq!(super::scan::platform_impl::run_applescript(r#"error "denied""#), None);
    assert_eq!(
        super::scan::platform_impl::run_applescript("this is not applescript"),
        None
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_script_that_never_answers_is_abandoned_and_does_not_queue_others() {
    use super::scan::platform_impl::run_applescript;
    let _serial = SCRIPT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    // Stands in for an Apple Event waiting on a permission prompt.
    let begin = std::time::Instant::now();
    assert_eq!(run_applescript("delay 8\nreturn \"late\""), None);
    let waited = begin.elapsed();
    assert!(
        waited >= std::time::Duration::from_secs(4) && waited < std::time::Duration::from_secs(7),
        "{waited:?}"
    );
    // Still stuck: skipped at once instead of waiting behind it.
    let begin = std::time::Instant::now();
    assert_eq!(run_applescript(r#"return "next""#), None);
    assert!(begin.elapsed() < std::time::Duration::from_millis(100));
    // Once it finishes, scripts run again.
    std::thread::sleep(std::time::Duration::from_secs(4));
    assert_eq!(run_applescript(r#"return "next""#).as_deref(), Some("next"));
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
fn a_known_call_keeps_its_name_when_its_tab_is_hidden_for_a_scan() {
    let call = |platform: &str, title: &str, url: &str| MeetingInfo {
        pid: 7,
        app_name: "Google Chrome".into(),
        title: title.into(),
        url: url.into(),
        platform: platform.into(),
        confidence: 90,
        should_record: true,
        is_using_mic: true,
        is_playing_audio: false,
    };
    let meet = call("meet", "Meet - Weekly sync", "https://meet.google.com/abc-defg-hij");
    // Closing tabs made the same process look like a generic browser call.
    let kept = keep_call_identity(&meet, call("browser", "Google Chrome", ""));
    assert_eq!(
        (kept.platform.as_str(), kept.title.as_str()),
        ("meet", "Meet - Weekly sync")
    );
    assert_eq!(kept.url, meet.url);
    // A real change of call, or another process, is taken as it comes.
    let zoom = keep_call_identity(&meet, call("zoom", "Zoom Meeting", "https://zoom.us/j/1"));
    assert_eq!(zoom.platform, "zoom");
    let other = keep_call_identity(
        &meet,
        MeetingInfo {
            pid: 8,
            ..call("browser", "Chrome", "")
        },
    );
    assert_eq!(other.platform, "browser");
    // A generic call never borrows from another generic one.
    let generic = keep_call_identity(&call("browser", "A", ""), call("browser", "B", ""));
    assert_eq!(generic.title, "B");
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
fn a_call_on_an_ignored_site_is_dropped_but_others_and_fixtures_stay() {
    let _guard = crate::meetings::meeting_ignore::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::meetings::meeting_ignore::set(&["chatgpt.com".to_string()]);
    let mut chat = meeting(10, "Google Chrome", "browser", 95);
    chat.url = "https://chatgpt.com/".into();
    let mut meet = meeting(11, "Google Chrome", "meet", 95);
    meet.url = "https://meet.google.com/abc-defg-hij".into();
    let mut fixture = meeting(99999, "Google Chrome", "browser", 95);
    fixture.url = "https://chatgpt.com/".into();
    let mut cache = vec![chat, meet, fixture];
    let fixture_kept = is_test_fixture(&cache[2]);
    let dropped = take_ignored(&mut cache);
    crate::meetings::meeting_ignore::set(&[]);
    let expected: Vec<u32> = if fixture_kept { vec![10] } else { vec![10, 99999] };
    assert_eq!(dropped.iter().map(|m| m.pid).collect::<Vec<_>>(), expected);
    assert!(cache.iter().any(|m| m.pid == 11));
    assert_eq!(cache.iter().any(|m| m.pid == 99999), fixture_kept);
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
fn a_scan_admitted_call_is_still_that_call_to_the_reaper() {
    // A Slack helper has no window title. The scan names the huddle, and a
    // later scan of the replacement helper is still that call.
    let mut slack = meeting(10, "Slack Helper", "slack", 95);
    slack.title.clear();
    assert!(slack.title.trim().is_empty());
    slack.title = untitled_call_name(&slack.platform, &slack.app_name)
        .expect("untitled slack helper")
        .into();
    assert_eq!(slack.title, "Slack huddle");
    assert!(still_scanned(&[slack.clone()], &slack));
    let restarted = MeetingInfo {
        pid: 11,
        ..slack.clone()
    };
    assert!(still_scanned(std::slice::from_ref(&restarted), &slack));
    assert!(!web_call_outlives_scan(&slack));
    let zoom = MeetingInfo {
        platform: "zoom".into(),
        ..restarted
    };
    assert!(!still_scanned(&[zoom], &slack));

    // A Meet tab the scan admits is that same call, and it outlives a scan
    // that lost the tab while the browser still holds the mic.
    let mut meet = meeting(20, "Google Chrome", "meet", 90);
    meet.url = "https://meet.google.com/abc-defg-hij".into();
    assert!(still_scanned(std::slice::from_ref(&meet), &meet));
    assert!(web_call_outlives_scan(&meet));
    assert!(!still_scanned(&[], &meet));

    // Idle Discord is not a browser call the mic rule keeps.
    let mut discord = meeting(40, "Google Chrome", "discord", 75);
    discord.is_using_mic = false;
    discord.url = "https://discord.com/channels/1/2".into();
    assert!(is_idle_chat_audio(&discord));
    assert!(!web_call_outlives_scan(&discord));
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
fn a_browser_call_on_a_site_that_isnt_a_call_service_is_never_auto_recorded() {
    // Dec 13 on the MacBook Air: a Chrome tab turned on the mic, and no
    // address or title could be read.
    for app in ["Google Chrome", "Google Chrome Helper (Aperitif)", "Safari"] {
        let mut unnamed = meeting(50, app, "browser", 95);
        unnamed.title.clear();
        assert!(is_unknown_site_browser_call(&unnamed), "{app}");
    }
    // Dec 15 on the Air: Chrome held the mic for a few seconds while a
    // YouTube video played, and the call was named after the video.
    let mut video = meeting(51, "Google Chrome", "browser", 95);
    video.title = "Canada's New 'North Star' Foreign Policy Explained - YouTube - Google Chrome - Abdullah".into();
    video.url = "https://www.youtube.com/watch?v=abc".into();
    assert!(is_unknown_site_browser_call(&video), "a video site is no call service");
    let mut other_site = meeting(52, "Google Chrome", "browser", 95);
    other_site.url = "https://whereby.com/team".into();
    assert!(is_unknown_site_browser_call(&other_site), "offered, not auto-recorded");
    for platform in ["meet", "teams", "zoom", "webex"] {
        let mut call = meeting(53, "Google Chrome", platform, 95);
        call.title.clear();
        assert!(!is_unknown_site_browser_call(&call), "{platform} is a known service");
    }
    let mut zoom_app = meeting(54, "zoom.us", "other", 95);
    zoom_app.title.clear();
    assert!(!is_unknown_site_browser_call(&zoom_app), "not a browser");
}

#[test]
fn windows_process_names_are_browsers_too() {
    // Audit F10: "arc.exe" missed the word match for Arc, so the YouTube fix didn't apply.
    for app in ["arc.exe", "Arc.exe", "Arc", "chrome.exe", "msedge.exe", "firefox.exe"] {
        assert!(is_browser(app), "{app}");
    }
    assert!(!is_browser("archive.exe"));
    let mut arc = meeting(70, "arc.exe", "browser", 95);
    arc.url = "https://www.youtube.com/watch?v=x".into();
    assert!(is_unknown_site_browser_call(&arc));
}

#[test]
fn a_call_app_only_playing_sound_is_offered_not_auto_recorded() {
    // Audit F11: a Zoom ping or an idle Teams tab beside a playing video.
    for (app, platform) in [
        ("zoom.us", "zoom"),
        ("Microsoft Teams", "teams"),
        ("Google Chrome", "teams"),
        ("Slack", "slack"),
    ] {
        let mut ping = meeting(60, app, platform, 75);
        ping.is_using_mic = false;
        ping.is_playing_audio = true;
        assert!(is_listen_only_call(&ping, false), "{app}");
    }
    // In the call with the mic on: automatic as before.
    let mut call = meeting(61, "zoom.us", "zoom", 95);
    call.is_using_mic = true;
    assert!(!is_listen_only_call(&call, false));
    // Muted in a Meet call whose Leave button was read: still automatic.
    let mut muted = meeting(62, "Google Chrome", "meet", 90);
    muted.is_using_mic = false;
    assert!(!is_listen_only_call(&muted, true));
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
fn slack_and_discord_pages_are_not_browser_calls() {
    assert_eq!(classify_meeting_url("https://app.slack.com/huddle/T012/C012"), None);
    assert_eq!(classify_meeting_url("https://app.slack.com/client/T012/C012"), None);
    assert_eq!(classify_meeting_url("https://discord.com/channels/1/2"), None);
    assert!(is_prejoin_window_title("Join conversation"));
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
fn failed_reconcile_tasks_skip_the_pass_instead_of_ending_live_calls() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut meet = meeting(20, "Google Chrome", "meet", 90);
    meet.url = "https://meet.google.com/abc-defg-hij".into();
    let cache = Mutex::new(vec![meet]);
    let mut missed = std::collections::HashMap::new();

    rt.block_on(async {
        // A panicked scan task must not count as a miss or end the cached call.
        for _ in 0..=REAPER_MISSES_BEFORE_END {
            let mut mic_checked = false;
            let res = reconcile_pass(
                &cache,
                tokio::task::spawn_blocking(|| -> Vec<MeetingInfo> { panic!("scan panic") }),
                |_| {
                    mic_checked = true;
                    async { Ok::<std::collections::HashSet<u32>, &str>(Default::default()) }
                },
                &mut missed,
                std::time::Instant::now(),
                None,
                || true,
            )
            .await;
            assert!(res.is_none());
            assert!(!mic_checked);
            assert_eq!(cache.lock_or_recover().len(), 1);
            assert!(missed.is_empty());
        }

        // A panicked mic-check task must not look like the browser dropped the mic.
        for _ in 0..=REAPER_MISSES_BEFORE_END {
            let res = reconcile_pass(
                &cache,
                async { Ok::<Vec<MeetingInfo>, &str>(Vec::new()) },
                |_| tokio::task::spawn_blocking(|| -> std::collections::HashSet<u32> { panic!("mic panic") }),
                &mut missed,
                std::time::Instant::now(),
                None,
                || true,
            )
            .await;
            assert!(res.is_none());
            assert_eq!(cache.lock_or_recover().len(), 1);
            assert!(missed.is_empty());
        }

        // A genuine empty scan with no mic still closes the call after REAPER_MISSES_BEFORE_END misses.
        for _ in 1..REAPER_MISSES_BEFORE_END {
            let res = reconcile_pass(
                &cache,
                async { Ok::<Vec<MeetingInfo>, &str>(Vec::new()) },
                |_| async { Ok::<std::collections::HashSet<u32>, &str>(Default::default()) },
                &mut missed,
                std::time::Instant::now(),
                None,
                || true,
            )
            .await
            .unwrap();
            assert!(res.closed.is_empty());
            assert_eq!(cache.lock_or_recover().len(), 1);
        }
        let res = reconcile_pass(
            &cache,
            async { Ok::<Vec<MeetingInfo>, &str>(Vec::new()) },
            |_| async { Ok::<std::collections::HashSet<u32>, &str>(Default::default()) },
            &mut missed,
            std::time::Instant::now(),
            None,
            || true,
        )
        .await
        .unwrap();
        assert_eq!(res.closed.iter().map(|m| m.pid).collect::<Vec<_>>(), vec![20]);
        assert!(cache.lock_or_recover().is_empty());
        assert!(missed.is_empty());
    });
}

#[test]
fn test_meeting_detector_scan() {
    let manager = MeetingDetectorManager::new();
    let status = manager.get_status();
    assert_eq!(status.supported, cfg!(any(target_os = "macos", target_os = "windows")));

    let meetings = manager.scan();
    assert!(meetings.is_empty());
}

#[test]
fn a_new_call_in_the_same_process_starts_with_no_misses() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let none = std::collections::HashSet::new();
    let mut missed = std::collections::HashMap::new();
    let call = meeting(4_200_030, "Google Chrome", "meet", 95);
    // A call the watcher ended before the next pass leaves no count behind.
    let mut cache = vec![call.clone()];
    reconcile(&mut cache, &[], &none, &mut missed);
    cache.clear();
    reconcile(&mut cache, &[], &none, &mut missed);
    assert!(missed.is_empty());
    // Ended and replaced by a new call in the same browser between passes.
    let cache = Mutex::new(vec![call.clone()]);
    let empty_pass = |missed: &mut std::collections::HashMap<u32, u32>, previous| {
        rt.block_on(reconcile_pass(
            &cache,
            async { Ok::<Vec<MeetingInfo>, &str>(Vec::new()) },
            |_| async { Ok::<std::collections::HashSet<u32>, &str>(Default::default()) },
            missed,
            std::time::Instant::now(),
            previous,
            || true,
        ))
        .unwrap()
    };
    let first = std::time::Instant::now();
    empty_pass(&mut missed, None);
    assert_eq!(missed.get(&call.pid), Some(&1));
    assert_eq!(take_pid(&mut cache.lock_or_recover(), call.pid).len(), 1);
    cache.lock_or_recover().push(call.clone());
    let closed = empty_pass(&mut missed, Some(first)).closed;
    assert!(closed.is_empty(), "one missed scan ended the new call");
    assert_eq!(cache.lock_or_recover().len(), 1);
}

#[test]
fn a_pass_finishing_after_detection_stopped_adds_nothing() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let cache = Mutex::new(Vec::new());
    let mut missed = std::collections::HashMap::new();
    let res = rt.block_on(reconcile_pass(
        &cache,
        async { Ok::<Vec<MeetingInfo>, &str>(vec![meeting(31, "zoom.us", "zoom", 95)]) },
        |_| async { Ok::<std::collections::HashSet<u32>, &str>(Default::default()) },
        &mut missed,
        std::time::Instant::now(),
        None,
        || false,
    ));
    assert!(res.is_none());
    assert!(cache.lock_or_recover().is_empty());
}

#[test]
fn a_scan_begun_before_a_call_ended_does_not_bring_it_back() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let call = meeting(4_200_032, "zoom.us", "zoom", 95);
    let cache = Mutex::new(vec![call.clone()]);
    let mut missed = std::collections::HashMap::new();
    let scan_started = std::time::Instant::now();
    // The watcher ends the call while the scan is still running.
    assert_eq!(take_pid(&mut cache.lock_or_recover(), call.pid).len(), 1);
    let res = rt
        .block_on(reconcile_pass(
            &cache,
            async { Ok::<Vec<MeetingInfo>, &str>(vec![call.clone()]) },
            |_| async { Ok::<std::collections::HashSet<u32>, &str>(Default::default()) },
            &mut missed,
            scan_started,
            None,
            || true,
        ))
        .unwrap();
    assert!(res.adopted.is_empty(), "a ghost of the ended call was adopted");
    assert!(cache.lock_or_recover().is_empty());
    // A scan begun after the ending can find a new call there.
    std::thread::sleep(std::time::Duration::from_millis(2));
    let res = rt
        .block_on(reconcile_pass(
            &cache,
            async { Ok::<Vec<MeetingInfo>, &str>(vec![call.clone()]) },
            |_| async { Ok::<std::collections::HashSet<u32>, &str>(Default::default()) },
            &mut missed,
            std::time::Instant::now(),
            None,
            || true,
        ))
        .unwrap();
    assert_eq!(res.adopted.len(), 1);
}

#[test]
fn a_scan_adds_calls_without_dropping_the_ones_it_missed() {
    let mut cache = vec![meeting(33, "Google Chrome", "meet", 95)];
    let (adopted, promoted) = adopt(
        &mut cache,
        &[meeting(34, "zoom.us", "zoom", 95), meeting(35, "Music", "other", 10)],
    );
    assert_eq!(adopted.iter().map(|m| m.pid).collect::<Vec<_>>(), vec![34]);
    assert!(promoted.is_empty());
    assert_eq!(cache.iter().map(|m| m.pid).collect::<Vec<_>>(), vec![33, 34]);
}

#[test]
fn the_tray_redraws_only_for_a_different_call() {
    let a = meeting(36, "zoom.us", "zoom", 95);
    let mut offered = a.clone();
    offered.should_record = false;
    assert!(same_call(None, None));
    assert!(same_call(Some(&a), Some(&a.clone())));
    assert!(!same_call(Some(&a), None));
    assert!(!same_call(Some(&a), Some(&offered)));
    assert!(!same_call(Some(&a), Some(&meeting(37, "zoom.us", "zoom", 95))));
}

mod lifecycle_tests {
    use super::super::*;

    fn zoom(pid: u32) -> MeetingInfo {
        MeetingInfo {
            pid,
            app_name: "zoom.us".into(),
            title: "Zoom meeting".into(),
            url: String::new(),
            platform: "zoom".into(),
            confidence: 95,
            should_record: true,
            is_using_mic: true,
            is_playing_audio: true,
        }
    }

    #[test]
    fn stopping_detection_ends_the_cached_calls() {
        let manager = MeetingDetectorManager::new();
        manager.active_meetings.lock_or_recover().push(zoom(4321));
        let ended = manager.stop();
        assert_eq!(ended.iter().map(|m| m.pid).collect::<Vec<_>>(), vec![4321]);
        let status = manager.get_status();
        assert!(!status.is_watching);
        assert!(
            status.active_meetings.is_empty(),
            "detection is off but {} call(s) are still reported active",
            status.active_meetings.len()
        );
    }

    #[test]
    fn a_scan_with_detection_off_does_not_fill_the_cache() {
        let manager = MeetingDetectorManager::new();
        assert!(manager.scan().is_empty());
        assert!(manager.get_status().active_meetings.is_empty());
        assert_eq!(manager.explicit_scan_count(), 1);
    }

    #[test]
    fn a_restart_retires_the_earlier_reconciliation_loop() {
        let manager = MeetingDetectorManager::new();
        manager.is_watching.store(true, Ordering::SeqCst);
        let first = manager.reaper_ticket();
        assert!(first.live());
        // Stop and start again within one reconciliation sleep.
        let _ = manager.stop();
        manager.is_watching.store(true, Ordering::SeqCst);
        let second = manager.reaper_ticket();
        assert!(!first.live(), "the earlier loop would keep running beside the new one");
        assert!(second.live());
        let _ = manager.stop();
        assert!(!second.live());
    }

    #[test]
    fn a_call_is_taken_out_of_the_cache_once() {
        let mut cache = vec![zoom(1), zoom(2)];
        assert_eq!(take_pid(&mut cache, 1).len(), 1);
        assert!(take_pid(&mut cache, 1).is_empty(), "a second ending of the same call");
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn detection_follows_the_saved_setting() {
        assert!(detection_enabled(None));
        assert!(detection_enabled(Some(&serde_json::json!({}))));
        assert!(detection_enabled(Some(&serde_json::json!({ DETECTION_KEY: true }))));
        assert!(!detection_enabled(Some(&serde_json::json!({ DETECTION_KEY: false }))));
    }

    #[test]
    fn only_browsers_in_a_call_have_their_pages_read() {
        let cached = vec!["Google Chrome".to_string()];
        assert!(!probes_browser("Safari", &cached, || false));
        assert!(probes_browser("Safari", &cached, || true));
        // A known call's browser is read without listing processes.
        assert!(probes_browser("Google Chrome", &cached, || panic!(
            "mic checked for a known call"
        )));
    }
}

#[test]
fn a_scan_does_not_turn_an_offered_call_into_a_chat_tab() {
    let tab = |platform: &str, url: &str, should_record: bool| MeetingInfo {
        url: url.into(),
        should_record,
        ..meeting(4_000_100, "Google Chrome", platform, 90)
    };
    let mut offered = vec![tab("meet", "https://meet.google.com/abc-defg-hij", false)];
    let mut missed = std::collections::HashMap::new();
    let none = std::collections::HashSet::new();
    let chat = [tab("teams", "https://teams.microsoft.com/v2/", true)];
    let r = reconcile(&mut offered, &chat, &none, &mut missed);
    assert!(r.promoted.is_empty() && r.adopted.is_empty() && r.closed.is_empty());
    assert_eq!(offered[0].platform, "meet");
    // The offered page itself showing its in-call controls is still promoted.
    let joined = [tab("meet", "https://meet.google.com/abc-defg-hij", true)];
    let r = reconcile(&mut offered, &joined, &none, &mut missed);
    assert_eq!(r.promoted.len(), 1);
    assert!(offered[0].should_record);
}

/// Reports as the watcher sends them, through the real admission and cache rules.
#[cfg(target_os = "macos")]
mod watcher_tests {
    use super::super::*;
    use meeting_record::{Meeting, MeetingEvent, Platform};

    const MEET: &str = "https://meet.google.com/abc-defg-hij";
    const NEXT_MEET: &str = "https://meet.google.com/xyz-abcd-efg";
    const ZOOM: &str = "https://app.zoom.us/wc/1234567890/start";
    const TEAMS_CHAT: &str = "https://teams.microsoft.com/v2/";
    const VOICE: &str = "https://discord.com/channels/11/22";

    fn cached(pid: u32, app: &str, platform: &str, url: &str) -> Mutex<Vec<MeetingInfo>> {
        Mutex::new(vec![MeetingInfo {
            pid,
            app_name: app.into(),
            title: "The call".into(),
            url: url.into(),
            platform: platform.into(),
            confidence: 90,
            should_record: true,
            is_using_mic: true,
            is_playing_audio: true,
        }])
    }

    /// What a browser reports with the microphone on.
    fn heard(pid: u32, app: &str, platform: Platform, title: &str, url: &str) -> Meeting {
        Meeting {
            platform,
            pid,
            app_name: app.into(),
            title: title.into(),
            url: url.into(),
            is_using_mic: true,
            is_playing_audio: true,
            confidence: 90,
            should_record: true,
        }
    }

    fn report(cache: &Mutex<Vec<MeetingInfo>>, event: MeetingEvent, meeting: Meeting) {
        scan::platform_impl::watcher_report(cache, event, &meeting, |_| true);
    }

    fn updated(cache: &Mutex<Vec<MeetingInfo>>, meeting: Meeting) {
        report(cache, MeetingEvent::Updated, meeting);
    }

    /// (platform, url) of the one cached call, or None.
    fn now(cache: &Mutex<Vec<MeetingInfo>>) -> Option<(String, String)> {
        let cache = cache.lock_or_recover();
        assert!(cache.len() <= 1, "{cache:?}");
        cache.first().map(|m| (m.platform.clone(), m.url.clone()))
    }

    fn call(platform: &str, url: &str) -> Option<(String, String)> {
        Some((platform.into(), url.into()))
    }

    /// Holds the ignored-sites list at `sites` for one test.
    fn ignoring(sites: &[&str]) -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::meetings::meeting_ignore::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let sites: Vec<String> = sites.iter().map(|s| s.to_string()).collect();
        crate::meetings::meeting_ignore::set(&sites);
        guard
    }

    #[test]
    fn a_chat_tab_brought_to_the_front_leaves_the_call_alone() {
        let _sites = ignoring(&[]);
        let pid = 4_000_101;
        for (platform, url) in [("meet", MEET), ("zoom", ZOOM)] {
            let cache = cached(pid, "Google Chrome", platform, url);
            updated(
                &cache,
                heard(
                    pid,
                    "Google Chrome",
                    Platform::Teams,
                    "Chat | Microsoft Teams - Google Chrome",
                    TEAMS_CHAT,
                ),
            );
            assert_eq!(now(&cache), call(platform, url), "a Teams chat took over");
            updated(
                &cache,
                heard(
                    pid,
                    "Google Chrome",
                    Platform::Discord,
                    "#general | Rust - Discord - Google Chrome",
                    VOICE,
                ),
            );
            assert_eq!(now(&cache), call(platform, url), "a Discord channel took over");
            assert!(cache.lock_or_recover()[0].should_record);
        }
    }

    #[test]
    fn browsing_chats_during_a_web_call_does_not_make_it_another_call() {
        let _sites = ignoring(&[]);
        let pid = 4_000_102;
        // In a Discord voice channel the tab keeps recording while a text
        // channel is read.
        let cache = cached(pid, "Google Chrome", "discord", VOICE);
        updated(
            &cache,
            heard(
                pid,
                "Google Chrome",
                Platform::Discord,
                "#chat | Rust - Discord - Camera and microphone recording - Google Chrome",
                "https://discord.com/channels/11/33",
            ),
        );
        assert_eq!(now(&cache), call("discord", VOICE));
        let joined = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_a/0";
        let cache = cached(pid, "Google Chrome", "teams", joined);
        updated(
            &cache,
            heard(
                pid,
                "Google Chrome",
                Platform::Teams,
                "Chat | Microsoft Teams - Google Chrome",
                TEAMS_CHAT,
            ),
        );
        assert_eq!(now(&cache), call("teams", joined));
    }

    #[test]
    fn another_page_does_not_change_whether_the_call_is_recorded() {
        let _sites = ignoring(&[]);
        let pid = 4_000_110;
        for recorded in [true, false] {
            let cache = cached(pid, "Google Chrome", "meet", MEET);
            cache.lock_or_recover()[0].should_record = recorded;
            updated(
                &cache,
                heard(
                    pid,
                    "Google Chrome",
                    Platform::Teams,
                    "Chat | Microsoft Teams - Google Chrome",
                    TEAMS_CHAT,
                ),
            );
            assert_eq!(cache.lock_or_recover()[0].should_record, recorded);
        }
    }

    #[test]
    fn switching_to_another_call_is_followed() {
        let _sites = ignoring(&[]);
        let pid = 4_000_103;
        // A Teams web call: its page has the call's buttons.
        browser_activity::seed_rooms(pid, &[(TEAMS_CHAT, "Meeting with Ana | Microsoft Teams", Some(true))]);
        let cache = cached(pid, "Google Chrome", "meet", MEET);
        updated(
            &cache,
            heard(
                pid,
                "Google Chrome",
                Platform::Teams,
                "Meeting with Ana | Microsoft Teams - Camera and microphone recording - Google Chrome",
                TEAMS_CHAT,
            ),
        );
        assert_eq!(now(&cache), call("teams", TEAMS_CHAT));
        // A meeting's own link says so without the title.
        let joined = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_b/0";
        browser_activity::seed_rooms(pid, &[(joined, "Microsoft Teams", Some(true))]);
        let cache = cached(pid, "Safari", "meet", MEET);
        updated(&cache, heard(pid, "Safari", Platform::Teams, "Microsoft Teams", joined));
        assert_eq!(now(&cache), call("teams", joined));
        // Zoom and Meet pages say it with their in-call controls.
        browser_activity::seed_rooms(
            pid,
            &[(ZOOM, "Zoom", Some(true)), (NEXT_MEET, "Meet - 1:1", Some(true))],
        );
        let cache = cached(pid, "Google Chrome", "meet", MEET);
        updated(
            &cache,
            heard(pid, "Google Chrome", Platform::Zoom, "Zoom Meeting", ZOOM),
        );
        assert_eq!(now(&cache), call("zoom", ZOOM));
        browser_activity::seed_rooms(pid, &[(NEXT_MEET, "Meet - 1:1", Some(true))]);
        let cache = cached(pid, "Firefox", "meet", MEET);
        updated(&cache, heard(pid, "Firefox", Platform::Meet, "Meet - 1:1", NEXT_MEET));
        assert_eq!(now(&cache), call("meet", NEXT_MEET));
    }

    #[test]
    fn opening_the_next_meetings_page_keeps_the_call_you_are_in() {
        let _sites = ignoring(&[]);
        let pid = 4_000_104;
        let zoom_lobby = "https://app.zoom.us/wc/9876543210/join";
        browser_activity::seed_rooms(
            pid,
            &[(NEXT_MEET, "Meet", Some(false)), (zoom_lobby, "Zoom", Some(false))],
        );
        let cache = cached(pid, "Firefox", "meet", MEET);
        updated(
            &cache,
            heard(pid, "Firefox", Platform::Meet, "Meet – xyz-abcd-efg", NEXT_MEET),
        );
        assert_eq!(now(&cache), call("meet", MEET), "the next meeting's preview");
        updated(&cache, heard(pid, "Firefox", Platform::Zoom, "Zoom", zoom_lobby));
        assert_eq!(now(&cache), call("meet", MEET), "a Zoom join page");
        updated(
            &cache,
            heard(
                pid,
                "Firefox",
                Platform::Meet,
                "Google Meet",
                "https://meet.google.com/",
            ),
        );
        assert_eq!(now(&cache), call("meet", MEET), "the Meet home page");
    }

    #[test]
    fn a_page_still_loading_for_the_next_meeting_does_not_replace_the_call() {
        let _sites = ignoring(&[]);
        let pid = 4_000_105;
        // Neither preview nor in-call controls found yet.
        browser_activity::seed_rooms(pid, &[(NEXT_MEET, "Meet", None)]);
        let cache = cached(pid, "Firefox", "meet", MEET);
        updated(
            &cache,
            heard(pid, "Firefox", Platform::Meet, "Meet – xyz-abcd-efg", NEXT_MEET),
        );
        assert_eq!(now(&cache), call("meet", MEET));
    }

    #[test]
    fn the_calls_own_page_asking_to_rejoin_still_ends_it() {
        let _sites = ignoring(&[]);
        let pid = 4_000_106;
        browser_activity::seed_rooms(pid, &[(MEET, "Meet", Some(false))]);
        let cache = cached(pid, "Firefox", "meet", MEET);
        updated(
            &cache,
            heard(pid, "Firefox", Platform::Meet, "Meet – abc-defg-hij", MEET),
        );
        assert_eq!(now(&cache), None);
        // A desktop app has one window: its waiting room is the end of the call.
        let cache = cached(pid, "zoom.us", "zoom", "");
        updated(&cache, heard(pid, "zoom.us", Platform::Zoom, "Waiting Room", ""));
        assert_eq!(now(&cache), None);
    }

    #[test]
    fn an_ignored_site_in_front_ends_only_a_call_on_that_site() {
        let _sites = ignoring(&["chatgpt.com"]);
        let pid = 4_000_107;
        let chat = "https://chatgpt.com/";
        let cache = cached(pid, "Firefox", "meet", MEET);
        updated(&cache, heard(pid, "Firefox", Platform::Browser, "ChatGPT", chat));
        assert_eq!(now(&cache), call("meet", MEET));
        let cache = cached(pid, "Firefox", "browser", chat);
        updated(&cache, heard(pid, "Firefox", Platform::Browser, "ChatGPT", chat));
        assert_eq!(now(&cache), None);
        crate::meetings::meeting_ignore::set(&[]);
    }

    #[test]
    fn another_site_using_the_microphone_is_not_named_after_an_open_teams_tab() {
        let _sites = ignoring(&["chatgpt.com"]);
        let pid = 4_000_108;
        scan::platform_impl::seed_tab_listing(
            "Google Chrome",
            "ChatGPT|||https://chatgpt.com/\nChat | Microsoft Teams|||https://teams.microsoft.com/v2/\n",
        );
        let voice = || {
            heard(
                pid,
                "Google Chrome",
                Platform::Browser,
                "ChatGPT - Camera and microphone recording - Google Chrome",
                "https://chatgpt.com/",
            )
        };
        let cache = Mutex::new(Vec::new());
        report(&cache, MeetingEvent::Started, voice());
        assert_eq!(now(&cache), None, "an ignored site was recorded as a Teams call");
        // Not ignored: offered under its own name, not recorded.
        crate::meetings::meeting_ignore::set(&[]);
        report(&cache, MeetingEvent::Started, voice());
        assert_eq!(now(&cache), call("browser", "https://chatgpt.com/"));
        assert!(!cache.lock_or_recover()[0].should_record);
    }

    #[test]
    fn a_call_tab_is_still_found_when_the_front_window_gives_no_address() {
        let _sites = ignoring(&[]);
        let pid = 4_000_109;
        let joined = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_c/0";
        scan::platform_impl::seed_tab_listing("Google Chrome", &format!("Weekly | Microsoft Teams|||{joined}\n"));
        let cache = Mutex::new(Vec::new());
        report(
            &cache,
            MeetingEvent::Started,
            heard(pid, "Google Chrome", Platform::Browser, "", ""),
        );
        assert_eq!(now(&cache), call("teams", joined));
    }
}

#[test]
fn only_a_meetings_own_address_is_a_call_link() {
    for url in [
        "https://meet.google.com/abc-defg-hij",
        "https://app.zoom.us/wc/1234567890/start",
        "https://teams.microsoft.com/l/meetup-join/19%3ameeting_a/0",
        "https://teams.live.com/meet/9312345678?p=x",
        "https://teams.microsoft.com/v2/?meetingjoin=true",
        "https://acme.webex.com/meet/ana",
        "https://app.slack.com/huddle/T1/C2",
    ] {
        assert!(is_call_link(url), "{url}");
    }
    for url in [
        "https://teams.microsoft.com/v2/",
        "https://teams.microsoft.com/_#/conversations/19:abc",
        "https://discord.com/channels/11/22",
        "https://meet.google.com/",
        "https://app.slack.com/client/T1/C2",
        "https://chatgpt.com/",
        "",
    ] {
        assert!(!is_call_link(url), "{url}");
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod choosing_a_browsers_call {
    use super::super::scan::platform_impl::{call_tab, Tab};

    const CHAT: &str = "(1) Chat | Work | Microsoft Teams|||https://teams.live.com/v2/";
    const MEET: &str = "Meet - abc-defg-hij|||https://meet.google.com/abc-defg-hij";

    fn front(title: &str, url: &str, platform: &str) -> Tab {
        Tab {
            title: title.into(),
            url: url.into(),
            platform: platform.into(),
        }
    }

    #[test]
    fn an_idle_chat_tab_never_names_a_meet_page() {
        // The new page, before and after Meet gives it an address, with a tab
        // listing from before it was opened.
        let new = front("Google Meet", "https://meet.google.com/new", "meet");
        assert_eq!(call_tab(CHAT, new, &[], |_| None), None);
        let lobby = front("Meet - abc-defg-hij", "https://meet.google.com/abc-defg-hij", "meet");
        let in_lobby = |url: &str| url.contains("meet.google.com").then_some(false);
        assert_eq!(call_tab(CHAT, lobby.clone(), &[], in_lobby), Some(lobby));
        // With no service in front, the only call page open is still the call.
        let nothing = front("", "", "browser");
        assert_eq!(call_tab(CHAT, nothing, &[], |_| None).unwrap().platform, "teams");
    }

    #[test]
    fn the_tab_the_browser_says_is_recording_is_the_call() {
        let listing = format!("{CHAT}\nLogin with Google - Zoom|||https://zoom.us/google_oauth_signin\n{MEET}");
        let recording = ["Meet - abc-defg-hij".to_string()];
        for page in [
            front(
                "Login with Google - Zoom",
                "https://zoom.us/google_oauth_signin",
                "browser",
            ),
            front(
                "(1) Chat | Work | Microsoft Teams",
                "https://teams.live.com/v2/",
                "teams",
            ),
        ] {
            let tab = call_tab(&listing, page, &recording, |_| None).unwrap();
            assert_eq!(
                (tab.title.as_str(), tab.platform.as_str()),
                ("Meet - abc-defg-hij", "meet")
            );
        }
        // Something else in the browser is recording: no open call page is it.
        let recorder = ["Voice recorder".to_string()];
        assert_eq!(call_tab(&listing, front("", "", "browser"), &recorder, |_| None), None);
    }
}

#[test]
fn a_call_services_own_pages_are_not_calls() {
    for (platform, url) in [
        ("meet", "https://meet.google.com/new"),
        ("meet", "https://meet.google.com/"),
        ("zoom", "https://zoom.us/google_oauth_signin"),
    ] {
        let mut page = meeting(4_200_060, "Google Chrome", platform, 100);
        page.url = url.into();
        page.title = "Some page".into();
        page.should_record = true;
        apply_browser_call_state(&mut page, BrowserCall::NotRead);
        assert!(!page.should_record, "{url}");
    }
    // The apps themselves have no address.
    let mut app = meeting(4_200_061, "zoom.us", "zoom", 95);
    app.should_record = true;
    apply_browser_call_state(&mut app, BrowserCall::NotRead);
    assert!(app.should_record);
}

#[test]
fn a_teams_page_is_recorded_only_with_its_call_controls() {
    let page = || {
        let mut m = meeting(4_200_062, "Microsoft Edge", "teams", 100);
        m.url = "https://teams.live.com/light-meetings/launch?p=1".into();
        m.title = "Microsoft Teams meeting | Microsoft Teams".into();
        m.should_record = true;
        m
    };
    let mut joining = page();
    assert!(apply_browser_call_state(&mut joining, BrowserCall::Lobby));
    let mut unread = page();
    assert!(!apply_browser_call_state(&mut unread, BrowserCall::Unknown));
    assert!(!unread.should_record);
    let mut live = page();
    assert!(!apply_browser_call_state(&mut live, BrowserCall::Live));
    assert!(live.should_record);
    // Left: the page offers to rejoin, at the same address.
    assert!(ends_call(&live, &joining, false));
}

/// Reloading a call's page lands in its lobby, whose preview holds the mic.
#[cfg(target_os = "macos")]
#[test]
fn a_call_whose_page_went_back_to_the_lobby_is_over() {
    let (url, pid) = ("https://meet.google.com/abc-defg-hij", 4_200_063);
    let mut call = meeting(pid, "Google Chrome", "meet", 95);
    call.url = url.into();
    browser_activity::seed_rooms(pid, &[(url, "Meet", Some(false))]);
    assert!(is_back_in_lobby(&call));
    for state in [Some(true), None] {
        browser_activity::seed_rooms(pid, &[(url, "Meet", state)]);
        assert!(!is_back_in_lobby(&call), "{state:?}");
    }
    // The next meeting's lobby in front says nothing about this call.
    browser_activity::seed_rooms(pid, &[("https://meet.google.com/zzz-zzzz-zzz", "Meet", Some(false))]);
    assert!(!is_back_in_lobby(&call));
}

#[test]
fn a_browsers_question_is_not_a_calls_name() {
    assert!(is_browser_question("This site is trying to open Microsoft Teams."));
    assert!(is_browser_question("Open Microsoft Teams?"));
    assert!(!is_browser_question("Open house planning"));
    assert_eq!(call_name("teams"), Some("Microsoft Teams call"));
    assert_eq!(call_name("meet"), Some("Google Meet"));
}
