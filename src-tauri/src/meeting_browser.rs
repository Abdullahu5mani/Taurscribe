//! Read Meet and Zoom's visible call controls without enabling browser scripting.
//! An unreadable or localized page remains unknown; only explicit preview/end
//! controls suppress the audio detector's result.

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
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone)]
struct Room {
    url: String,
    title: String,
    state: Option<bool>,
}
type Rooms = HashMap<String, Room>;
static CACHE: LazyLock<Mutex<HashMap<u32, (Instant, Rooms)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn state(pid: u32, url: &str) -> Option<bool> {
    let room = room_key(url)?;
    observations(pid).get(&room).and_then(|room| room.state)
}

pub(super) fn room_key(url: &str) -> Option<String> {
    if let Some(room) = super::google_meet_room_id(url) {
        return Some(room);
    }
    if super::classify_meeting_url(url) != Some("zoom") {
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

/// Confirmed visible membership also covers muted calls with no audio activity.
pub(super) fn visible_calls(pid: u32) -> Vec<(String, String)> {
    observations(pid)
        .into_values()
        .filter(|r| r.state == Some(true))
        .map(|r| (r.title, r.url))
        .collect()
}

/// Prefer actual in-call controls without requiring AppleScript Automation.
pub(super) fn active_call(pid: u32, source_url: &str, source_title: &str) -> Option<(String, String)> {
    active_call_in(&observations(pid), source_url, source_title)
}

fn active_call_in(rooms: &Rooms, source_url: &str, source_title: &str) -> Option<(String, String)> {
    let source_room = room_key(source_url);
    let mut active: Vec<_> = rooms.iter().filter(|(_, room)| room.state == Some(true)).collect();
    active.sort_by_key(|(id, _)| {
        (
            !(source_room.as_ref() == Some(*id) || source_title.contains(id.as_str())),
            *id,
        )
    });
    active.first().map(|(_, room)| (room.title.clone(), room.url.clone()))
}

fn observations(pid: u32) -> Rooms {
    if let Ok(cache) = CACHE.lock() {
        if let Some((at, rooms)) = cache.get(&pid) {
            if at.elapsed() < Duration::from_secs(1) {
                return rooms.clone();
            }
        }
    }
    let rooms = observe(pid);
    if let Ok(mut cache) = CACHE.lock() {
        cache.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(30));
        cache.insert(pid, (Instant::now(), rooms.clone()));
    }
    rooms
}

/// Words a participant sees while the host hasn't let them in yet. Zoom's web
/// waiting room also carries its in-call toolbar (Leave, Participants), so the
/// buttons alone would start a recording there. Not "waiting room": a host sees
/// that in the participants pane during the call.
const WAITING_TO_BE_ADMITTED: [&str; 5] = [
    "will let you in soon",        // Zoom: "Please wait, the meeting host will let you in soon."
    "we've let them know you're here", // Zoom, once the host has joined
    "should let you in soon",      // Teams: "Someone in the meeting should let you in soon"
    "asking to be let in",         // Meet
    "waiting for the host to start", // Zoom, before the host arrives
];

/// The page's call state: waiting to be admitted wins over in-call buttons.
fn page_state(platform: &str, labels: &[String], texts: &[String]) -> Option<bool> {
    let waiting = texts.iter().any(|text| {
        let text = text.to_lowercase().replace('’', "'");
        WAITING_TO_BE_ADMITTED.iter().any(|phrase| text.contains(phrase))
    });
    if waiting {
        return Some(false);
    }
    controls_state(platform, labels)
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

/// Attributes that make Chromium-based (AXManualAccessibility) and other
/// (AXEnhancedUserInterface) browsers expose their page contents.
const ACCESSIBILITY_KEYS: [&str; 2] = ["AXManualAccessibility", "AXEnhancedUserInterface"];
/// How long after the last observation the browser's settings are put back.
const RESTORE_AFTER_IDLE: Duration = Duration::from_secs(10);

/// Browsers whose accessibility attributes this module turned on, the keys it
/// changed, and when they were last needed.
type EnabledKeys = HashMap<u32, (Instant, Vec<&'static str>)>;
static ENABLED: LazyLock<Mutex<EnabledKeys>> = LazyLock::new(|| Mutex::new(HashMap::new()));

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

/// Turns the browser's page accessibility on while Meet tabs are being read.
/// Left on, it makes the browser build accessibility trees for every page for
/// the rest of its life (CPU, memory) and AXEnhancedUserInterface upsets window
/// managers; so only attributes that were off are turned on, and a watcher
/// turns them back off once nothing has observed this browser for a while.
fn enable_accessibility(pid: u32, app: &CFType) {
    let Ok(mut enabled) = ENABLED.lock() else { return };
    if let Some((last_used, _)) = enabled.get_mut(&pid) {
        *last_used = Instant::now();
        return;
    }
    let changed: Vec<&'static str> = ACCESSIBILITY_KEYS
        .into_iter()
        .filter(|key| {
            let on = attribute(app, key)
                .and_then(|v| v.downcast::<CFBoolean>())
                .map(bool::from);
            on != Some(true)
        })
        .collect();
    for key in &changed {
        set_flag(app, key, true);
    }
    enabled.insert(pid, (Instant::now(), changed));
    drop(enabled);
    let _ = std::thread::Builder::new()
        .name("meet-ax-restore".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            let Ok(mut enabled) = ENABLED.lock() else { return };
            let idle = enabled
                .get(&pid)
                .is_none_or(|(last_used, _)| last_used.elapsed() >= RESTORE_AFTER_IDLE);
            if !idle {
                continue;
            }
            let Some((_, changed)) = enabled.remove(&pid) else {
                return;
            };
            drop(enabled);
            let raw = unsafe { AXUIElementCreateApplication(pid as i32) };
            if raw.is_null() {
                return;
            }
            let app = unsafe { CFType::wrap_under_create_rule(raw as _) };
            for key in changed {
                set_flag(&app, key, false);
            }
            return;
        });
}

fn observe(pid: u32) -> Rooms {
    let mut rooms = HashMap::new();
    let app = unsafe {
        let raw = AXUIElementCreateApplication(pid as i32);
        if raw.is_null() {
            return rooms;
        }
        AXUIElementSetMessagingTimeout(raw, 0.1);
        CFType::wrap_under_create_rule(raw as _)
    };
    enable_accessibility(pid, &app);
    let deadline = Instant::now() + Duration::from_millis(800);
    let mut queue = vec![(app, None::<String>, 0)];
    let mut buttons: HashMap<String, Vec<String>> = HashMap::new();
    let mut texts: HashMap<String, Vec<String>> = HashMap::new();
    let mut pages: HashMap<String, (String, String)> = HashMap::new();
    let mut visited = 0;
    while let Some((element, mut room, depth)) = queue.pop() {
        visited += 1;
        if visited > 2000 || Instant::now() >= deadline {
            break;
        }
        if depth > 60 {
            continue;
        }
        let role = string_attribute(&element, "AXRole").unwrap_or_default();
        if role == "AXWebArea" {
            let url = attribute(&element, "AXURL").and_then(|v| {
                v.downcast::<CFURL>()
                    .map(|u| u.get_string().to_string())
                    .or_else(|| v.downcast::<CFString>().map(|s| s.to_string()))
            });
            room = url.as_deref().and_then(room_key);
            // Other pages and their potentially similar buttons are irrelevant.
            if room.is_none() {
                continue;
            }
            pages.insert(
                room.clone().unwrap(),
                (string_attribute(&element, "AXTitle").unwrap_or_default(), url.unwrap()),
            );
        }
        if role == "AXStaticText" {
            if let Some(url) = &room {
                if let Some(text) = string_attribute(&element, "AXValue").filter(|s| !s.is_empty() && s.len() < 300) {
                    texts.entry(url.clone()).or_default().push(text);
                }
            }
        }
        if role == "AXButton" {
            if let Some(url) = &room {
                for name in ["AXTitle", "AXDescription"] {
                    if let Some(label) = string_attribute(&element, name).filter(|s| !s.is_empty()) {
                        buttons.entry(url.clone()).or_default().push(label);
                    }
                }
            }
        }
        for name in [if depth == 0 { "AXWindows" } else { "AXChildren" }] {
            if let Some(array) = attribute(&element, name).and_then(|v| v.downcast::<CFArray>()) {
                for index in (0..array.len()).rev() {
                    let Some(child) = array.get(index) else {
                        continue;
                    };
                    // The array owns its children; retain each until traversal
                    // finishes, even after the array itself is dropped.
                    let child = unsafe { CFType::wrap_under_get_rule(*child as _) };
                    queue.push((child, room.clone(), depth + 1));
                }
            }
        }
    }
    for (id, (title, url)) in pages {
        let labels = buttons.get(&id).map(Vec::as_slice).unwrap_or_default();
        let page_texts = texts.get(&id).map(Vec::as_slice).unwrap_or_default();
        let state = super::classify_meeting_url(&url).and_then(|platform| page_state(platform, labels, page_texts));
        rooms.insert(id, Room { title, url, state });
    }
    rooms
}

#[cfg(test)]
mod tests {
    use super::*;
    fn labels(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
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
        let waiting = labels(&["Host has joined. We’ve let them know you’re here.", "Please wait, the meeting host will let you in soon."]);
        assert_eq!(page_state("zoom", &toolbar, &waiting), Some(false));
        assert_eq!(page_state("zoom", &toolbar, &labels(&["Please wait, the meeting host will let you in soon."])), Some(false));
        assert_eq!(page_state("teams", &labels(&["Leave call"]), &labels(&["Someone in the meeting should let you in soon"])), Some(false));
        assert_eq!(page_state("meet", &labels(&["Leave call"]), &labels(&["Asking to be let in…"])), Some(false));
        // Admitted: the same buttons, and the host's own "Waiting room" pane text, are a call.
        assert_eq!(page_state("zoom", &toolbar, &labels(&["Waiting room (1)", "Admit"])), Some(true));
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
}
