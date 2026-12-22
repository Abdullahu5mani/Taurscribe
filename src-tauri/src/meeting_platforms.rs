//! One row per conferencing service or browser. URL classification, the
//! meeting-record catalogue, browser recognition, alert names, untitled-call
//! names, and the Discord/Slack wait all read this table.
//!
//! Audio utilities and remote-desktop apps stay off the table. A mixer or a
//! remote desktop holds a microphone and plays audio the same way a call does,
//! so those rows are exclusion lists.

/// How a browser's tabs are listed over AppleScript.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TabScript {
    /// Chrome and the browsers built on it: a tab has `title` and `URL`.
    Chromium,
    /// Safari: a tab has `name` and `URL`.
    Safari,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy)]
struct Script {
    /// Lowercase process-name prefix. The longest match wins, so Chrome Beta
    /// is not taken for Chrome.
    prefix: &'static str,
    /// AppleScript application name.
    app: &'static str,
    kind: TabScript,
}

#[derive(Clone, Copy)]
enum UrlRule {
    Meet,
    Teams,
    Zoom,
    Webex,
}

struct Platform {
    id: &'static str,
    /// Name shown on an alert and in a saved title. Empty on a browser row.
    display: &'static str,
    /// App name the Linux process scan reports. Empty when that scan ignores it.
    #[allow(dead_code)]
    linux_app: &'static str,
    /// Substring of a Linux process name. Empty when that scan ignores it.
    #[allow(dead_code)]
    process: &'static str,
    url: Option<UrlRule>,
    bundles: &'static [&'static str],
    exes: &'static [&'static str],
    browser: bool,
    /// Process-name tokens for [`is_browser`].
    names: &'static [&'static str],
    /// Exact name, or that name followed by a space. A substring would take
    /// Archive Utility for Arc.
    name_word: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    scripts: &'static [Script],
    untitled: Option<&'static str>,
    waits: bool,
}

const NONE: &[&str] = &[];
const NO_SCRIPT: &[Script] = &[];

const CHROME_SCRIPTS: &[Script] = &[
    Script {
        prefix: "google chrome canary",
        app: "Google Chrome Canary",
        kind: TabScript::Chromium,
    },
    Script {
        prefix: "google chrome beta",
        app: "Google Chrome Beta",
        kind: TabScript::Chromium,
    },
    Script {
        prefix: "google chrome dev",
        app: "Google Chrome Dev",
        kind: TabScript::Chromium,
    },
    Script {
        prefix: "google chrome",
        app: "Google Chrome",
        kind: TabScript::Chromium,
    },
];
const EDGE_SCRIPTS: &[Script] = &[Script {
    prefix: "microsoft edge",
    app: "Microsoft Edge",
    kind: TabScript::Chromium,
}];
const BRAVE_SCRIPTS: &[Script] = &[Script {
    prefix: "brave browser",
    app: "Brave Browser",
    kind: TabScript::Chromium,
}];
const VIVALDI_SCRIPTS: &[Script] = &[Script {
    prefix: "vivaldi",
    app: "Vivaldi",
    kind: TabScript::Chromium,
}];
const ARC_SCRIPTS: &[Script] = &[Script {
    prefix: "arc",
    app: "Arc",
    kind: TabScript::Chromium,
}];
const SAFARI_SCRIPTS: &[Script] = &[Script {
    prefix: "safari",
    app: "Safari",
    kind: TabScript::Safari,
}];

// Linux process order is this order: zoom, then teams, slack, discord, webex.
const PLATFORMS: &[Platform] = &[
    Platform {
        id: "zoom",
        display: "Zoom",
        linux_app: "Zoom",
        process: "zoom",
        url: Some(UrlRule::Zoom),
        bundles: &["us.zoom."],
        exes: &["zoom.exe", "cpthost.exe"],
        browser: false,
        names: NONE,
        name_word: false,
        scripts: NO_SCRIPT,
        untitled: Some("Zoom meeting"),
        waits: false,
    },
    Platform {
        id: "teams",
        display: "Teams",
        linux_app: "Microsoft Teams",
        process: "teams",
        url: Some(UrlRule::Teams),
        bundles: &["com.microsoft.teams"],
        exes: &["teams.exe", "ms-teams.exe", "msteams.exe"],
        browser: false,
        names: NONE,
        name_word: false,
        scripts: NO_SCRIPT,
        untitled: Some("Microsoft Teams call"),
        waits: false,
    },
    Platform {
        id: "slack",
        display: "Slack",
        linux_app: "Slack",
        process: "slack",
        url: None,
        bundles: &["com.tinyspeck.slackmacgap"],
        exes: &["slack.exe"],
        browser: false,
        names: NONE,
        name_word: false,
        scripts: NO_SCRIPT,
        untitled: Some("Slack huddle"),
        waits: true,
    },
    Platform {
        id: "discord",
        display: "Discord",
        linux_app: "Discord",
        process: "discord",
        url: None,
        bundles: &["com.hnc.discord"],
        exes: &["discord.exe"],
        browser: false,
        names: NONE,
        name_word: false,
        scripts: NO_SCRIPT,
        untitled: Some("Discord call"),
        waits: true,
    },
    Platform {
        id: "webex",
        display: "Webex",
        linux_app: "Cisco Webex",
        process: "webex",
        url: Some(UrlRule::Webex),
        bundles: &["com.cisco.webex", "com.webex.meetingmanager"],
        exes: &["webexmta.exe", "webex.exe", "atmgr.exe"],
        browser: false,
        names: NONE,
        name_word: false,
        scripts: NO_SCRIPT,
        untitled: Some("Webex meeting"),
        waits: false,
    },
    Platform {
        id: "meet",
        display: "Google Meet",
        linux_app: "",
        process: "",
        url: Some(UrlRule::Meet),
        bundles: NONE,
        exes: NONE,
        browser: false,
        names: NONE,
        name_word: false,
        scripts: NO_SCRIPT,
        untitled: None,
        waits: false,
    },
    Platform {
        id: "facetime",
        display: "FaceTime",
        linux_app: "",
        process: "",
        url: None,
        bundles: NONE,
        exes: NONE,
        browser: false,
        names: NONE,
        name_word: false,
        scripts: NO_SCRIPT,
        untitled: None,
        waits: false,
    },
    Platform {
        id: "chrome",
        display: "",
        linux_app: "",
        process: "",
        url: None,
        bundles: &["com.google.chrome"],
        exes: &["chrome.exe"],
        browser: true,
        names: &["chrome", "chromium"],
        name_word: false,
        scripts: CHROME_SCRIPTS,
        untitled: None,
        waits: false,
    },
    Platform {
        id: "safari",
        display: "",
        linux_app: "",
        process: "",
        url: None,
        bundles: &["com.apple.safari", "com.apple.webkit"],
        exes: NONE,
        browser: true,
        names: &["safari"],
        name_word: false,
        scripts: SAFARI_SCRIPTS,
        untitled: None,
        waits: false,
    },
    Platform {
        id: "edge",
        display: "",
        linux_app: "",
        process: "",
        url: None,
        bundles: &["com.microsoft.edgemac"],
        exes: &["msedge.exe", "msedgewebview2.exe"],
        browser: true,
        names: &["edge"],
        name_word: false,
        scripts: EDGE_SCRIPTS,
        untitled: None,
        waits: false,
    },
    Platform {
        id: "firefox",
        display: "",
        linux_app: "",
        process: "",
        url: None,
        bundles: &["org.mozilla.firefox"],
        exes: &["firefox.exe"],
        browser: true,
        names: &["firefox"],
        name_word: false,
        scripts: NO_SCRIPT,
        untitled: None,
        waits: false,
    },
    Platform {
        id: "arc",
        display: "",
        linux_app: "",
        process: "",
        url: None,
        bundles: &["company.thebrowser.browser"],
        exes: &["arc.exe"],
        browser: true,
        names: &["arc"],
        name_word: true,
        scripts: ARC_SCRIPTS,
        untitled: None,
        waits: false,
    },
    Platform {
        id: "brave",
        display: "",
        linux_app: "",
        process: "",
        url: None,
        bundles: &["com.brave.browser"],
        exes: &["brave.exe"],
        browser: true,
        names: &["brave"],
        name_word: false,
        scripts: BRAVE_SCRIPTS,
        untitled: None,
        waits: false,
    },
    Platform {
        id: "vivaldi",
        display: "",
        linux_app: "",
        process: "",
        url: None,
        bundles: &["com.vivaldi.vivaldi"],
        exes: &["vivaldi.exe"],
        browser: true,
        names: &["vivaldi"],
        name_word: false,
        scripts: VIVALDI_SCRIPTS,
        untitled: None,
        waits: false,
    },
    Platform {
        id: "opera",
        display: "",
        linux_app: "",
        process: "",
        url: None,
        bundles: NONE,
        exes: &["opera.exe"],
        browser: true,
        names: &["opera"],
        name_word: false,
        scripts: NO_SCRIPT,
        untitled: None,
        waits: false,
    },
    Platform {
        id: "orion",
        display: "",
        linux_app: "",
        process: "",
        url: None,
        bundles: NONE,
        exes: NONE,
        browser: true,
        names: &["orion"],
        name_word: false,
        scripts: NO_SCRIPT,
        untitled: None,
        waits: false,
    },
    Platform {
        id: "zen",
        display: "",
        linux_app: "",
        process: "",
        url: None,
        bundles: NONE,
        exes: NONE,
        browser: true,
        names: &["zen browser"],
        name_word: false,
        scripts: NO_SCRIPT,
        untitled: None,
        waits: false,
    },
];

/// Stable room identity across Meet's invitation URL and its newer in-call URL.
pub(crate) fn google_meet_room_id(url: &str) -> Option<String> {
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

/// The meeting a Meet or Zoom web address belongs to.
pub(crate) fn room_key(url: &str) -> Option<String> {
    if let Some(room) = google_meet_room_id(url) {
        return Some(room);
    }
    if classify_meeting_url(url) != Some("zoom") {
        return None;
    }
    let path = url.split_once("://")?.1.split_once('/')?.1;
    let mut segments = path.split(['/', '?', '#']);
    if !matches!(segments.next()?, "wc" | "j" | "s") {
        return None;
    }
    let id = segments.next()?;
    ((9..=11).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit())).then(|| format!("zoom:{id}"))
}

/// The page whose controls an address stands for. Teams on the web is one app
/// at one site (its calls have no address of their own), so all of its open
/// pages are read as one.
pub(crate) fn page_key(url: &str) -> Option<String> {
    room_key(url).or_else(|| (classify_meeting_url(url) == Some("teams")).then(|| "teams:web".to_string()))
}

/// Whether an address is a call itself, not only a call service's page: a Meet,
/// Zoom or Webex address names a meeting, a Teams one only when it is a
/// meeting's link, and a Discord channel's never says.
pub(crate) fn is_call_link(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    match classify_meeting_url(url) {
        Some("teams") => ["/meetup-join/", "/meet/", "meetingjoin=true", "/light-meetings/"]
            .iter()
            .any(|part| lower.contains(part)),
        Some(_) => true,
        None => lower.contains("app.slack.com/huddle"),
    }
}

/// Maps a browser tab URL to the platform id of a live call, or `None` when the
/// tab is not a call (landing pages, chat views on other hosts, etc.).
pub fn classify_meeting_url(url: &str) -> Option<&'static str> {
    let url = url.to_lowercase();
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(&url);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or(host);
    let path = format!("/{}", path);
    PLATFORMS.iter().find_map(|platform| {
        let rule = platform.url?;
        matches_url(rule, host, &path, &url).then_some(platform.id)
    })
}

fn matches_url(rule: UrlRule, host: &str, path: &str, url: &str) -> bool {
    match rule {
        // Meet redirects invitation /<code> URLs to /meet/<code> during a call.
        UrlRule::Meet => host == "meet.google.com" && google_meet_room_id(url).is_some(),
        // Teams work (teams.microsoft.com) and personal (teams.live.com). The v2
        // web app keeps calls inside the same /v2/ single-page app, so the host
        // is the signal.
        UrlRule::Teams => {
            matches!(host, "teams.microsoft.com" | "teams.live.com" | "teams.cloud.microsoft")
                || host.ends_with(".teams.microsoft.com")
        }
        // Zoom web client: /wc/<id>/..., /j/<id> (join), and app.zoom.us/wc.
        UrlRule::Zoom => {
            (host == "zoom.us" || host.ends_with(".zoom.us"))
                && (path.starts_with("/wc/") || path.starts_with("/j/") || path.starts_with("/s/"))
        }
        // Webex: personal rooms (/meet/...), the web meeting client (/wbxmjs/,
        // /webappng/), and web.webex.com meetings (/meeting/..., not the
        // /meetings list).
        UrlRule::Webex => {
            if !(host == "webex.com" || host.ends_with(".webex.com")) {
                return false;
            }
            let first_segment = path.trim_start_matches('/').split(['/', '?', '#']).next().unwrap_or("");
            path.starts_with("/meet/")
                || path.contains("/wbxmjs/")
                || path.contains("/webappng/")
                || (host == "web.webex.com" && first_segment == "meeting")
        }
    }
}

/// Alert and saved-title name of a platform id.
pub(crate) fn display_name(platform: &str) -> Option<&'static str> {
    PLATFORMS
        .iter()
        .find_map(|p| (!p.browser && !p.display.is_empty() && p.id.eq_ignore_ascii_case(platform)).then_some(p.display))
}

/// Platforms where joining alone looks like a call.
pub(crate) fn waits_for_others(platform: &str) -> bool {
    PLATFORMS.iter().any(|p| p.waits && p.id.eq_ignore_ascii_case(platform))
}

/// A name for a call in a known meeting app that has no window title. A Slack
/// huddle's audio runs in a helper process with no window, so its title is
/// always empty; without a name the periodic scan dropped it and the reaper
/// ended a call that was still going. Browsers have none: an untitled browser
/// process is not a call.
/// Whether `title` is a name `untitled_call_name` gives, not a call's own title.
pub(crate) fn is_untitled_call_name(title: &str) -> bool {
    PLATFORMS
        .iter()
        .filter_map(|p| p.untitled)
        .any(|name| name.eq_ignore_ascii_case(title.trim()))
}

pub(crate) fn untitled_call_name(platform: &str, app_name: &str) -> Option<&'static str> {
    if is_browser(app_name) {
        return None;
    }
    PLATFORMS.iter().find(|p| p.id == platform).and_then(|p| p.untitled)
}

/// The name for a call whose page gives none of its own.
pub(crate) fn call_name(platform: &str) -> Option<&'static str> {
    let platform = PLATFORMS.iter().find(|p| !p.browser && p.id == platform)?;
    platform.untitled.or(Some(platform.display))
}

/// Whether an app or process name is a web browser a call could run in.
pub(crate) fn is_browser(app_name: &str) -> bool {
    let name = app_name.trim().to_lowercase();
    // Windows names the process ("arc.exe"): "arc" must match it as a word.
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    PLATFORMS.iter().filter(|p| p.browser).any(|p| {
        p.names.iter().any(|token| {
            if p.name_word {
                name == *token || name.starts_with(&format!("{token} "))
            } else {
                name.contains(token)
            }
        })
    })
}

/// The AppleScript application name of a browser whose tabs can be listed, from
/// the app (or helper) process name. Longer names come first so Chrome Beta is
/// not taken for Chrome.
#[cfg(target_os = "macos")]
pub(crate) fn scriptable_browser(app_name: &str) -> Option<(&'static str, TabScript)> {
    let name = app_name.trim().to_lowercase();
    let mut best: Option<&Script> = None;
    for platform in PLATFORMS {
        for script in platform.scripts {
            let Some(rest) = name.strip_prefix(script.prefix) else {
                continue;
            };
            if !(rest.is_empty() || rest.starts_with(' ')) {
                continue;
            }
            if best.is_none_or(|found| script.prefix.len() > found.prefix.len()) {
                best = Some(script);
            }
        }
    }
    best.map(|script| (script.app, script.kind))
}

/// Linux process-name fallback: `(app name, platform id)`.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn linux_process_platform(name: &str) -> Option<(&'static str, &'static str)> {
    let name = name.to_lowercase();
    PLATFORMS
        .iter()
        .find(|p| !p.process.is_empty() && name.contains(p.process))
        .map(|p| (p.linux_app, p.id))
}

/// Apps meeting-record classifies itself (conferencing clients and browsers), by
/// macOS bundle id or Windows executable name. Their mic use is the crate's to
/// judge; WebKit covers Safari's and our own web view's helper processes.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) fn is_catalogued_app(name: &str, bundle_id: &str) -> bool {
    let bundle = bundle_id.to_lowercase();
    let exe = name.to_lowercase();
    PLATFORMS.iter().any(|p| {
        (!bundle.is_empty() && p.bundles.iter().any(|prefix| bundle.starts_with(prefix)))
            || p.exes.iter().any(|candidate| exe == *candidate)
    })
}

/// Audio utilities: volume mixers, virtual devices and routers. They keep an
/// audio tap (which the OS reports as microphone use) open while playing other
/// apps' sound, so they look exactly like a call to the "other apps" heuristic.
/// Matched on the app's display name or bundle id, case-insensitively.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) fn is_audio_utility(app_name: &str, bundle_id: &str) -> bool {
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
pub(crate) fn is_remote_desktop(app_name: &str, bundle_id: &str) -> bool {
    const NAMES: &[&str] = &["jump desktop", "jump desktop connect", "jumpconnect"];
    const BUNDLES: &[&str] = &["com.p5sys.jump."];
    let name = app_name.to_lowercase();
    let bundle = bundle_id.to_lowercase();
    NAMES.contains(&name.as_str()) || BUNDLES.iter().any(|b| bundle.starts_with(b))
}
