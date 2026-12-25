//! A system notification when a call starts and the Taurscribe window isn't in
//! front. The call banner lives in the main window, so with the app in the
//! menu bar (or behind other windows) a call would otherwise go unnoticed.
//!
//! Turned off with Settings → Meetings → "Notify me when a call starts"
//! (settings.json [`CALL_ALERTS_KEY`], on by default).

use crate::app::state::AudioState;
use crate::meetings::meeting_detector::MeetingInfo;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

/// settings.json key: notify when a call starts (default on).
pub const CALL_ALERTS_KEY: &str = "meeting_call_alerts";

/// A call seen again within this time (the reaper re-adopting it, a page
/// reload) isn't announced twice.
const QUIET_AFTER: Duration = Duration::from_secs(10 * 60);

/// When each call (by [`alert_key`]) was last announced.
static LAST_ALERT: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

fn enabled() -> bool {
    crate::app::settings_file::read_settings()
        .and_then(|v| v.get(CALL_ALERTS_KEY)?.as_bool())
        .unwrap_or(true)
}

/// Whether the user can already see the call banner.
fn window_in_front(app: &AppHandle) -> bool {
    app.get_webview_window("main").is_some_and(|w| {
        w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false) && w.is_focused().unwrap_or(false)
    })
}

/// What the call is on: a recognised service, else the website, else the app.
pub fn call_place(info: &MeetingInfo) -> String {
    if let Some(name) = crate::meetings::meeting_detector::display_name(&info.platform) {
        return name.to_string();
    }
    if let Some(site) = crate::meetings::meeting_ignore::site_of(&info.url) {
        return site;
    }
    let app = info.app_name.trim();
    if app.is_empty() {
        "an app".to_string()
    } else {
        app.to_string()
    }
}

/// The notification's title and text. `auto_record` is whether auto-record
/// is on and free to start; like the banner, it only records a call the
/// detector is sure of (`should_record`), never one it merely offers.
pub fn message(info: &MeetingInfo, auto_record: bool) -> (String, String) {
    let title = format!("Call on {}", call_place(info));
    let where_icon = if cfg!(target_os = "macos") { "menu bar" } else { "tray" };
    let body = if auto_record && info.should_record {
        "Taurscribe will record it automatically.".to_string()
    } else {
        format!("To record it, choose Record in the Taurscribe {where_icon} icon.")
    };
    (title, body)
}

/// What identifies a call for announcing it. A call with a room (the Meet
/// code, or its web address without query or fragment) is known by it: one
/// browser process carries every call in that browser, and its audio process
/// can change mid-call. A call without one (a desktop app, Teams' web app,
/// which keeps every call on one address) is known by its process.
fn alert_key(info: &MeetingInfo) -> String {
    let platform = info.platform.to_lowercase();
    if let Some(room) = crate::meetings::meeting_detector::google_meet_room_id(&info.url) {
        return format!("meet|{room}");
    }
    let place = info
        .url
        .trim()
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/')
        .to_lowercase();
    let teams_app = platform == "teams" && !place.contains("/meetup-join/") && !place.contains("/meet/");
    if !place.is_empty() && !teams_app {
        return format!("{platform}|{place}");
    }
    format!("{platform}|pid:{}", info.pid)
}

/// Whether this call is announced, given when calls were last announced
/// (records it when it is).
fn first_alert(map: &mut HashMap<String, Instant>, info: &MeetingInfo, now: Instant) -> bool {
    map.retain(|_, at| now.duration_since(*at) < QUIET_AFTER);
    let key = alert_key(info);
    if map.contains_key(&key) {
        return false;
    }
    map.insert(key, now);
    true
}

/// Announce a newly detected call, unless the window is in front, alerts
/// are off, or this call was announced recently.
pub fn call_detected(app: &AppHandle, info: &MeetingInfo) {
    if !enabled() || window_in_front(app) {
        return;
    }
    {
        let mut last = LAST_ALERT.lock().unwrap_or_else(|e| e.into_inner());
        let map = last.get_or_insert_with(HashMap::new);
        if !first_alert(map, info, Instant::now()) {
            return;
        }
    }
    // Auto-record doesn't start while something is already being recorded.
    let auto_record = app.try_state::<AudioState>().is_some_and(|s| {
        s.auto_record_meetings.load(Ordering::SeqCst) && s.recording_handle.lock().map(|h| h.is_none()).unwrap_or(false)
    });
    let (title, body) = message(info, auto_record);
    match app.notification().builder().title(&title).body(&body).show() {
        Ok(()) => log::info!("[MEETING] Notified: {title}"),
        Err(e) => log::warn!("[MEETING] Couldn't show the call notification: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(platform: &str, url: &str, app: &str) -> MeetingInfo {
        MeetingInfo {
            pid: 7,
            app_name: app.into(),
            title: String::new(),
            url: url.into(),
            platform: platform.into(),
            confidence: 95,
            should_record: true,
            is_using_mic: true,
            is_playing_audio: false,
        }
    }

    #[test]
    fn a_call_is_named_by_service_then_site_then_app() {
        assert_eq!(
            call_place(&call("meet", "https://meet.google.com/abc", "Google Chrome")),
            "Google Meet"
        );
        assert_eq!(call_place(&call("zoom", "", "zoom.us")), "Zoom");
        assert_eq!(
            call_place(&call("browser", "https://www.chatgpt.com/c/1", "Google Chrome")),
            "chatgpt.com"
        );
        assert_eq!(call_place(&call("other", "", "Signal")), "Signal");
        assert_eq!(call_place(&call("", "", "")), "an app");
    }

    #[test]
    fn catalogued_services_keep_their_alert_names() {
        assert_eq!(call_place(&call("teams", "", "Microsoft Teams")), "Teams");
        assert_eq!(call_place(&call("slack", "", "Slack Helper")), "Slack");
        assert_eq!(call_place(&call("webex", "", "Cisco Webex Meetings")), "Webex");
        assert_eq!(call_place(&call("discord", "", "Discord")), "Discord");
        assert_eq!(call_place(&call("facetime", "", "FaceTime")), "FaceTime");
    }

    #[test]
    fn the_text_says_what_will_happen() {
        let c = call("zoom", "", "zoom.us");
        let (title, auto) = message(&c, true);
        assert_eq!(title, "Call on Zoom");
        assert!(auto.contains("automatically"));
        let (_, manual) = message(&c, false);
        assert!(manual.contains("Record"));
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    fn meet(pid: u32, url: &str) -> MeetingInfo {
        MeetingInfo {
            pid,
            app_name: "Google Chrome".into(),
            title: "Meet".into(),
            url: url.into(),
            platform: "meet".into(),
            confidence: 95,
            should_record: true,
            is_using_mic: true,
            is_playing_audio: true,
        }
    }

    #[test]
    fn an_offered_call_is_not_promised_auto_record() {
        let signal = MeetingInfo {
            pid: 9,
            app_name: "Signal".into(),
            title: String::new(),
            url: String::new(),
            platform: "Signal".into(),
            confidence: 70,
            should_record: false,
            is_using_mic: true,
            is_playing_audio: true,
        };
        let (_, body) = message(&signal, true);
        assert!(
            !body.contains("automatically"),
            "offered call told it will be auto-recorded: {body}"
        );
    }

    #[test]
    fn a_new_call_in_the_same_process_is_announced() {
        let mut map = HashMap::new();
        let t0 = Instant::now();
        assert!(first_alert(
            &mut map,
            &meet(7, "https://meet.google.com/abc-defg-hij"),
            t0
        ));
        let next = meet(7, "https://meet.google.com/xyz-abcd-efg");
        assert!(
            first_alert(&mut map, &next, t0 + Duration::from_secs(180)),
            "a different call in the same browser process was not announced"
        );
    }

    #[test]
    fn the_same_call_under_another_pid_is_announced_once() {
        let mut map = HashMap::new();
        let t0 = Instant::now();
        assert!(first_alert(
            &mut map,
            &meet(7, "https://meet.google.com/abc-defg-hij"),
            t0
        ));
        assert!(
            !first_alert(
                &mut map,
                &meet(8, "https://meet.google.com/abc-defg-hij"),
                t0 + Duration::from_secs(5)
            ),
            "the same Meet room was announced again under a new pid"
        );
    }

    #[test]
    fn a_call_without_a_room_is_known_by_its_process() {
        let mut map = HashMap::new();
        let t0 = Instant::now();
        let zoom = |pid| MeetingInfo {
            app_name: "zoom.us".into(),
            platform: "zoom".into(),
            url: String::new(),
            ..meet(pid, "")
        };
        assert!(first_alert(&mut map, &zoom(3), t0));
        assert!(!first_alert(&mut map, &zoom(3), t0 + Duration::from_secs(5)));
        assert!(first_alert(&mut map, &zoom(4), t0 + Duration::from_secs(5)));
        // Teams' web app: one address for every call.
        let teams = |pid| MeetingInfo {
            platform: "teams".into(),
            ..meet(pid, "https://teams.microsoft.com/v2/")
        };
        assert!(first_alert(&mut map, &teams(5), t0));
        assert!(first_alert(&mut map, &teams(6), t0));
    }
}
