//! What a browser's call pages say: in the call, before or after it, or
//! unknown. Each system reads the pages its own way (`meeting_browser.rs` over
//! macOS Accessibility, `meeting_browser_windows.rs` over UI Automation) and
//! both are judged here. An unreadable or localized page remains unknown; only
//! explicit preview/end controls suppress the audio detector's result.

use super::platforms::page_key;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(super) struct Room {
    url: String,
    title: String,
    state: Option<bool>,
}
type Rooms = HashMap<String, Room>;

/// What one read of a browser's windows found.
#[derive(Clone, Default)]
pub(super) struct Observed {
    /// The visible call pages, by `page_key`.
    pub(super) rooms: Rooms,
    /// Titles of the tabs the browser marks as recording the microphone,
    /// visible or not. Empty when it marks none (or in another language).
    recording: Vec<String>,
}

impl Observed {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    /// Notes a tab of the tab strip, by the names it goes by.
    pub(super) fn note_tab(&mut self, names: impl IntoIterator<Item = String>) {
        if let Some(title) = names.into_iter().find_map(|name| recording_tab_title(&name)) {
            self.recording.push(title);
        }
    }
}

/// A call page as read: its address, title, buttons and lines of text.
#[derive(Default)]
pub(super) struct Page {
    pub(super) url: String,
    pub(super) title: String,
    pub(super) labels: Vec<String>,
    pub(super) texts: Vec<String>,
}

/// Judges a page just read.
pub(super) fn read_page(pid: u32, id: String, page: Page) -> (String, Room) {
    let Page {
        url,
        title,
        labels,
        texts,
    } = page;
    let state = super::classify_meeting_url(&url)
        .and_then(|platform| room_state((pid, &id), platform, &labels, &texts, Instant::now()));
    (id, Room { url, title, state })
}

/// The page title in a tab's label that says the tab uses the microphone:
/// Chromium's "Meet - abc - Microphone recording", "… - Camera and microphone
/// recording". `None` for any other tab.
fn recording_tab_title(label: &str) -> Option<String> {
    let lower = label.to_ascii_lowercase();
    let end = lower.rfind("microphone recording")?;
    let title = &label[..end];
    let title = title.rfind(" - ").map_or("", |dash| &title[..dash]).trim();
    (!title.is_empty()).then(|| title.to_string())
}

/// The titles of the tabs using the microphone, visible or not.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn recording_tabs(pid: u32) -> Vec<String> {
    observations(pid).recording
}

static CACHE: LazyLock<Mutex<HashMap<u32, (Instant, Observed)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn state(pid: u32, url: &str) -> Option<bool> {
    let room = page_key(url)?;
    observations(pid).rooms.get(&room).and_then(|room| room.state)
}

/// Stands in for what `observe` reads from a browser's windows: (URL, page
/// title, what its controls say).
#[cfg(test)]
pub(super) fn seed_rooms(pid: u32, pages: &[(&str, &str, Option<bool>)]) {
    let rooms = pages
        .iter()
        .filter_map(|&(url, title, state)| {
            let room = Room {
                url: url.into(),
                title: title.into(),
                state,
            };
            Some((page_key(url)?, room))
        })
        .collect();
    let recording = Vec::new();
    // Not re-read from the (absent) browser however slowly the test runs.
    let fresh = Instant::now() + Duration::from_secs(600);
    CACHE
        .lock()
        .unwrap()
        .insert(pid, (fresh, Observed { rooms, recording }));
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// Confirmed visible membership also covers muted calls with no audio activity.
pub(super) fn visible_calls(pid: u32) -> Vec<(String, String)> {
    observations(pid)
        .rooms
        .into_values()
        .filter(|r| r.state == Some(true))
        .map(|r| (r.title, r.url))
        .collect()
}

/// Prefer actual in-call controls without requiring AppleScript Automation.
pub(super) fn active_call(pid: u32, source_url: &str, source_title: &str) -> Option<(String, String)> {
    active_call_in(&observations(pid).rooms, source_url, source_title)
}

fn active_call_in(rooms: &Rooms, source_url: &str, source_title: &str) -> Option<(String, String)> {
    let source_room = page_key(source_url);
    let mut active: Vec<_> = rooms.iter().filter(|(_, room)| room.state == Some(true)).collect();
    active.sort_by_key(|(id, _)| {
        (
            !(source_room.as_ref() == Some(*id) || source_title.contains(id.as_str())),
            *id,
        )
    });
    active.first().map(|(_, room)| (room.title.clone(), room.url.clone()))
}

fn observations(pid: u32) -> Observed {
    if let Ok(cache) = CACHE.lock() {
        if let Some((at, seen)) = cache.get(&pid) {
            if at.elapsed() < Duration::from_secs(1) {
                return seen.clone();
            }
        }
    }
    let seen = super::browser_activity::observe(pid);
    if let Ok(mut cache) = CACHE.lock() {
        cache.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(30));
        cache.insert(pid, (Instant::now(), seen.clone()));
    }
    seen
}

/// Whether a line of the page is the service telling this participant to wait.
/// The whole line is compared, so a chat message about waiting isn't one. Not
/// "waiting room": a host sees that in the participants pane during the call.
fn says_waiting(text: &str) -> bool {
    let text = text.trim().to_lowercase().replace('’', "'");
    let text = text.trim_end_matches(['.', '…', '!']);
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| text.starts_with(p));
    // Zoom: "Please wait, the meeting host will let you in soon."
    (text.ends_with("will let you in soon") && starts(&["please wait", "the meeting host", "the host"]))
        // Zoom, once the host has joined
        || (text.ends_with("we've let them know you're here") && starts(&["host has joined", "we've let them know"]))
        // Teams: "Someone in the meeting should let you in soon"
        || (text.ends_with("should let you in soon") && starts(&["someone"]))
        // Teams: "We've let people in the meeting know you're waiting"
        || (text.ends_with("know you're waiting") && starts(&["we've let", "when the meeting starts, we'll let"]))
        // Meet
        || starts(&["asking to be let in"])
        // Meet, whose waiting page already shows "Leave call":
        // "Please wait until a meeting host brings you into the call"
        || (text.ends_with("brings you into the call") && starts(&["please wait until"]))
        // Zoom, before the host arrives
        || text.strip_prefix("waiting for the host to start").is_some_and(|rest| {
            matches!(rest, " the meeting" | " this meeting" | " the webinar" | " this webinar")
        })
}

/// The page's call state: waiting to be admitted wins over in-call buttons,
/// since Zoom's web waiting room also carries its in-call toolbar (Leave,
/// Participants), which alone would start a recording there.
fn page_state(platform: &str, labels: &[String], texts: &[String]) -> Option<bool> {
    if texts.iter().any(|text| says_waiting(text)) {
        return Some(false);
    }
    controls_state(platform, labels)
}

/// When each browser was first read as inside a room, by (pid, room).
static ENTERED: LazyLock<Mutex<HashMap<(u32, String), Instant>>> = LazyLock::new(Default::default);
/// A page still loading can show its toolbar before its waiting message.
const SETTLED: Duration = Duration::from_secs(5);

/// `page_state`, except in a room the browser has been inside for a while:
/// there only the controls decide, as words about waiting are somebody's
/// message. The page offering to join again forgets the room.
fn room_state(key: (u32, &str), platform: &str, labels: &[String], texts: &[String], now: Instant) -> Option<bool> {
    let key = (key.0, key.1.to_string());
    let mut entered = ENTERED.lock().unwrap_or_else(|e| e.into_inner());
    let settled = entered
        .get(&key)
        .is_some_and(|&since| now.duration_since(since) >= SETTLED);
    let state = if settled {
        controls_state(platform, labels)
    } else {
        page_state(platform, labels, texts)
    };
    match state {
        Some(true) => {
            entered.entry(key).or_insert(now);
        }
        Some(false) => {
            entered.remove(&key);
        }
        None => {}
    }
    state
}

/// The browser's call ended: its next visit to a room starts from the page.
pub(super) fn forget(pid: u32) {
    ENTERED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(p, _), _| *p != pid);
}

fn controls_state(platform: &str, labels: &[String]) -> Option<bool> {
    if platform == "zoom" {
        let labels: Vec<_> = labels.iter().map(|s| s.trim().to_lowercase()).collect();
        if labels.iter().any(|s| s == "leave")
            && labels
                .iter()
                .any(|s| s == "participants" || s.starts_with("open the participants list pane"))
        {
            return Some(true);
        }
        return labels
            .iter()
            .any(|s| matches!(s.as_str(), "join" | "rejoin"))
            .then_some(false);
    }
    if platform == "teams" {
        return teams_controls_state(labels);
    }
    if labels.iter().any(|s| s.to_lowercase().starts_with("leave call")) {
        return Some(true);
    }
    labels
        .iter()
        .any(|s| {
            matches!(
                s.trim().to_lowercase().as_str(),
                "join now" | "join now without camera" | "ask to join" | "rejoin" | "return to home screen"
            )
        })
        .then_some(false)
}

/// Teams on the web. "Leave (⌘+Shift+H)" next to another of the call's own
/// buttons is a call: "Leave" alone also answers "Leave this chat?". Its chats
/// and calendar show neither, and stay unknown.
fn teams_controls_state(labels: &[String]) -> Option<bool> {
    let labels: Vec<_> = labels.iter().map(|s| s.trim().to_lowercase()).collect();
    let any = |test: &dyn Fn(&str) -> bool| labels.iter().any(|s| test(s));
    let leave = any(&|s| s == "leave" || s.starts_with("leave (") || s.starts_with("leave call"));
    let in_call = any(&|s| {
        [
            "mute",
            "unmute",
            "raise",
            "react",
            "share",
            "people",
            "turn camera",
            "hang up",
        ]
        .iter()
        .any(|word| s.starts_with(word))
    });
    if leave && in_call || any(&|s| s.starts_with("leave call")) {
        return Some(true);
    }
    any(&|s| {
        matches!(
            s,
            "join now" | "rejoin" | "continue without audio or video" | "rejoin meeting" | "rejoin call"
        )
    })
    .then_some(false)
}

#[cfg(test)]
mod tests {
    use super::super::platforms::room_key;
    use super::*;
    fn labels(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }
    #[test]
    fn a_chat_message_about_waiting_leaves_you_in_the_call() {
        let toolbar = labels(&["Leave", "Participants", "Chat"]);
        for message in [
            "Ana: are we still waiting for the host to start the demo?",
            "waiting for the host to start",
            "I think the host will let you in soon",
            "Someone said asking to be let in is broken",
            "we've let them know you're here, thanks",
        ] {
            assert_eq!(
                page_state("zoom", &toolbar, &labels(&[message])),
                Some(true),
                "{message}"
            );
        }
    }
    #[test]
    fn once_in_a_call_only_its_controls_take_you_out() {
        let key = (4_000_201, "zoom:1234567890");
        let toolbar = labels(&["Leave", "Participants"]);
        let waiting = labels(&["Waiting for the host to start the meeting."]);
        let start = Instant::now();
        let read = |labels: &[String], texts: &[String], seconds: u64| {
            room_state(key, "zoom", labels, texts, start + Duration::from_secs(seconds))
        };
        // A waiting room whose toolbar loaded before its message.
        assert_eq!(read(&toolbar, &[], 0), Some(true));
        assert_eq!(read(&toolbar, &waiting, 1), Some(false), "still in the waiting room");
        // In the call: the same words are then a chat message.
        assert_eq!(read(&toolbar, &[], 10), Some(true));
        assert_eq!(read(&toolbar, &waiting, 20), Some(true));
        assert_eq!(read(&[], &waiting, 21), None, "toolbar hidden");
        // Left, and back in the waiting room.
        assert_eq!(read(&labels(&["Rejoin"]), &[], 30), Some(false));
        assert_eq!(read(&toolbar, &waiting, 40), Some(false));
        // A call that ended otherwise is forgotten too.
        assert_eq!(read(&toolbar, &[], 50), Some(true));
        forget(key.0);
        assert_eq!(read(&toolbar, &waiting, 60), Some(false));
    }
    #[test]
    fn confirmed_new_route_is_resolved_without_automation_and_lobby_tabs_are_ignored() {
        let mut rooms = Rooms::new();
        rooms.insert(
            "abc-defg-hij".into(),
            Room {
                url: "https://meet.google.com/meet/abc-defg-hij?authuser=1".into(),
                title: "Meet - Planning".into(),
                state: Some(true),
            },
        );
        rooms.insert(
            "zzz-zzzz-zzz".into(),
            Room {
                url: "https://meet.google.com/meet/zzz-zzzz-zzz".into(),
                title: "Ready to join?".into(),
                state: Some(false),
            },
        );
        let result = active_call_in(&rooms, "https://meet.google.com/abc-defg-hij?hs=224", "").unwrap();
        assert_eq!(result.0, "Meet - Planning");
        assert!(result.1.contains("/meet/abc-defg-hij"));
        rooms.get_mut("abc-defg-hij").unwrap().state = None;
        assert!(active_call_in(&rooms, "", "").is_none());
    }
    #[test]
    fn a_waiting_room_is_not_a_call_even_with_in_call_buttons() {
        // Zoom's web waiting room, as seen on 2026-12-07: the toolbar is there.
        let toolbar = labels(&["Leave", "Participants", "Exit"]);
        let waiting = labels(&[
            "Host has joined. We’ve let them know you’re here.",
            "Please wait, the meeting host will let you in soon.",
        ]);
        assert_eq!(page_state("zoom", &toolbar, &waiting), Some(false));
        assert_eq!(
            page_state(
                "zoom",
                &toolbar,
                &labels(&["Please wait, the meeting host will let you in soon."])
            ),
            Some(false)
        );
        assert_eq!(
            page_state(
                "teams",
                &labels(&["Leave call"]),
                &labels(&["Someone in the meeting should let you in soon"])
            ),
            Some(false)
        );
        assert_eq!(
            page_state("meet", &labels(&["Leave call"]), &labels(&["Asking to be let in…"])),
            Some(false)
        );
        // Admitted: the same buttons, and the host's own "Waiting room" pane text, are a call.
        assert_eq!(
            page_state("zoom", &toolbar, &labels(&["Waiting room (1)", "Admit"])),
            Some(true)
        );
        assert_eq!(page_state("zoom", &toolbar, &[]), Some(true));
    }

    #[test]
    fn preview_and_left_pages_are_not_calls() {
        for button in [
            "Join now",
            "Join now without camera",
            "Ask to join",
            "Rejoin",
            "Return to home screen",
        ] {
            assert_eq!(
                controls_state("meet", &labels(&[button, "Turn off microphone"])),
                Some(false)
            );
        }
    }
    #[test]
    fn a_live_call_with_an_admission_dialog_stays_live() {
        assert_eq!(
            controls_state("meet", &labels(&["Leave call", "Ask to join"])),
            Some(true)
        );
    }
    #[test]
    fn missing_or_localized_controls_remain_unknown() {
        assert_eq!(controls_state("meet", &[]), None);
        assert_eq!(
            controls_state("meet", &labels(&["Quitter l’appel", "Microphone"])),
            None
        );
    }
    #[test]
    fn zoom_membership_requires_live_controls_on_a_numeric_meeting_page() {
        let joined = labels(&[
            "Audio",
            "Video",
            "open the participants list pane,[1] particpants",
            "Leave",
        ]);
        assert_eq!(controls_state("zoom", &joined), Some(true));
        assert_eq!(
            controls_state("zoom", &labels(&["Mute", "Stop Video", "Join"])),
            Some(false)
        );
        assert_eq!(controls_state("zoom", &labels(&["Leave"])), None);
        assert_eq!(
            room_key("https://app.zoom.us/wc/96474901954/join?from=pwa"),
            Some("zoom:96474901954".into())
        );
        assert_eq!(
            room_key("https://zoom.us/j/96474901954?pwd=fixture"),
            Some("zoom:96474901954".into())
        );
        for url in [
            "https://zoom.us/test",
            "https://app.zoom.us/wc/home",
            "https://notzoom.us/wc/96474901954/join",
        ] {
            assert_eq!(room_key(url), None);
        }
    }

    #[test]
    fn meets_page_after_asking_to_join_is_still_waiting() {
        // As seen on 2026-12-22: the waiting page already shows "Leave call".
        assert_eq!(
            page_state(
                "meet",
                &labels(&["Leave call", "Turn off microphone"]),
                &labels(&["Please wait until a meeting host brings you into the call"])
            ),
            Some(false)
        );
    }

    #[test]
    fn teams_on_the_web_is_a_call_only_between_joining_and_leaving() {
        let toolbar = labels(&["Chat", "People", "Raise", "Mute mic", "Share", "Leave (⌘+Shift+H)"]);
        assert_eq!(page_state("teams", &toolbar, &[]), Some(true));
        for page in [
            labels(&["Join now", "Cancel", "Computer audio"]),
            labels(&["Continue without audio or video"]),
            labels(&["Rejoin", "Dismiss"]),
        ] {
            assert_eq!(page_state("teams", &page, &[]), Some(false), "{page:?}");
        }
        // Its chats and calendar say nothing, not even while leaving a chat.
        assert_eq!(page_state("teams", &labels(&["New chat", "Search", "Join"]), &[]), None);
        assert_eq!(page_state("teams", &labels(&["Leave", "Cancel"]), &[]), None);
        assert_eq!(
            page_state(
                "teams",
                &toolbar,
                &labels(&["We've let people in the meeting know you're waiting"])
            ),
            Some(false)
        );
    }

    #[test]
    fn a_tab_using_the_microphone_is_known_by_its_label() {
        let title = |label: &str| recording_tab_title(label);
        assert_eq!(
            title("Meet - abc-defg-hij - Microphone recording").as_deref(),
            Some("Meet - abc-defg-hij")
        );
        assert_eq!(
            title("Zoom Meeting - Camera and microphone recording - Part of group Work").as_deref(),
            Some("Zoom Meeting")
        );
        assert_eq!(title("Lo-fi beats - Audio playing"), None);
        assert_eq!(title("Login with Google - Zoom"), None);
    }
}
