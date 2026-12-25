//! Websites the user told Taurscribe never to treat as a call.
//!
//! A browser tab holding the microphone is the only sign of a call on a site
//! the detector doesn't know, so dictating into ChatGPT looks like one. The
//! user ignores such a site from the call banner, the tray or a saved
//! meeting's menu; the list lives in settings.json under
//! [`IGNORED_SITES_KEY`] (written by the frontend, pushed here on change).

use crate::meetings::meeting_detector::MeetingInfo;
use std::sync::{Mutex, RwLock};

/// settings.json key: the ignored sites, as hosts ("chatgpt.com").
pub const IGNORED_SITES_KEY: &str = "meeting_ignored_sites";

/// `None` until first read from settings.json (the detector can start before
/// the frontend pushes the list).
static SITES: RwLock<Option<Vec<String>>> = RwLock::new(None);

/// The site of the call the tray menu shows, as (pid, site).
static TRAY_SITE: Mutex<Option<(u32, String)>> = Mutex::new(None);

/// The site a web page belongs to: its host, lowercase, without `www.` or a
/// port. `None` for anything but an http(s) address.
pub fn site_of(url: &str) -> Option<String> {
    let url = url.trim();
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = match host.rsplit_once(':') {
        Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    };
    let host = host.trim_end_matches('.');
    let host = host.strip_prefix("www.").unwrap_or(host);
    let valid = !host.is_empty()
        && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        && !host.starts_with('.')
        && !host.contains("..");
    valid.then(|| host.to_string())
}

/// A site as the user may type it ("ChatGPT.com", "https://chatgpt.com/c/1").
pub fn normalize(site: &str) -> Option<String> {
    let site = site.trim();
    if site.contains("://") {
        site_of(site)
    } else {
        site_of(&format!("https://{site}"))
    }
}

/// Whether `url` is on one of `sites` (or a subdomain of one).
pub fn url_on(sites: &[String], url: &str) -> bool {
    let Some(host) = site_of(url) else {
        return false;
    };
    sites
        .iter()
        .any(|s| host == *s || host.strip_suffix(s.as_str()).is_some_and(|p| p.ends_with('.')))
}

fn from_settings() -> Vec<String> {
    crate::app::settings_file::read_settings()
        .and_then(|v| {
            v.get(IGNORED_SITES_KEY)?.as_array().map(|list| {
                list.iter()
                    .filter_map(|s| s.as_str().and_then(normalize))
                    .collect::<Vec<_>>()
            })
        })
        .unwrap_or_default()
}

pub fn sites() -> Vec<String> {
    if let Some(list) = SITES.read().ok().and_then(|s| s.clone()) {
        return list;
    }
    let list = from_settings();
    if let Ok(mut s) = SITES.write() {
        s.get_or_insert_with(|| list.clone());
    }
    list
}

/// Replaces the ignored sites; returns them normalised and without repeats.
pub fn set(list: &[String]) -> Vec<String> {
    let mut clean: Vec<String> = Vec::new();
    for site in list.iter().filter_map(|s| normalize(s)) {
        if !clean.contains(&site) {
            clean.push(site);
        }
    }
    if let Ok(mut s) = SITES.write() {
        *s = Some(clean.clone());
    }
    clean
}

/// Whether a detected call is on an ignored site.
pub fn is_ignored(info: &MeetingInfo) -> bool {
    let list = sites();
    !list.is_empty() && url_on(&list, &info.url)
}

/// Remembers the site of the call the tray shows (None when it has none, or
/// is a recognised call service such as Meet, which is never offered).
pub fn set_tray_call(meeting: Option<&MeetingInfo>) {
    if let Ok(mut t) = TRAY_SITE.lock() {
        *t = meeting
            .filter(|m| matches!(m.platform.as_str(), "browser" | "other" | "unknown" | ""))
            .and_then(|m| site_of(&m.url).map(|site| (m.pid, site)));
    }
}

/// The site of the tray's call with this pid, for its "Never record" item.
pub fn tray_site(pid: u32) -> Option<String> {
    TRAY_SITE
        .lock()
        .ok()?
        .as_ref()
        .filter(|(p, _)| *p == pid)
        .map(|(_, site)| site.clone())
}

/// The site of the call the tray shows, whatever its pid.
pub fn tray_call_site() -> Option<String> {
    TRAY_SITE.lock().ok()?.as_ref().map(|(_, site)| site.clone())
}

/// Held by tests that change the ignored sites (they are process-wide).
#[cfg(test)]
pub static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_is_the_bare_lowercase_host() {
        assert_eq!(site_of("https://chatgpt.com/").as_deref(), Some("chatgpt.com"));
        assert_eq!(
            site_of("https://WWW.ChatGPT.com:443/c/abc?x=1").as_deref(),
            Some("chatgpt.com")
        );
        assert_eq!(site_of("http://user@claude.ai#frag").as_deref(), Some("claude.ai"));
        assert_eq!(
            site_of("https://gemini.google.com/app").as_deref(),
            Some("gemini.google.com")
        );
        assert_eq!(site_of(""), None);
        assert_eq!(site_of("zoommtg://zoom.us/join"), None);
        assert_eq!(site_of("file:///Users/me/a.html"), None);
        assert_eq!(site_of("https:///nohost"), None);
    }

    #[test]
    fn typed_sites_are_normalised() {
        assert_eq!(normalize(" ChatGPT.com ").as_deref(), Some("chatgpt.com"));
        assert_eq!(normalize("https://chatgpt.com/c/123").as_deref(), Some("chatgpt.com"));
        assert_eq!(normalize("www.claude.ai/new").as_deref(), Some("claude.ai"));
        assert_eq!(normalize("not a site"), None);
    }

    #[test]
    fn subdomains_match_but_lookalikes_do_not() {
        let sites = vec!["chatgpt.com".to_string()];
        assert!(url_on(&sites, "https://chatgpt.com/"));
        assert!(url_on(&sites, "https://voice.chatgpt.com/x"));
        assert!(!url_on(&sites, "https://notchatgpt.com/"));
        assert!(!url_on(&sites, "https://chatgpt.com.evil.io/"));
        assert!(!url_on(&sites, ""));
        assert!(!url_on(&[], "https://chatgpt.com/"));
    }

    #[test]
    fn setting_the_list_drops_repeats_and_junk() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = set(&[
            "chatgpt.com".into(),
            "https://www.chatgpt.com/".into(),
            "??".into(),
            "claude.ai".into(),
        ]);
        assert_eq!(saved, vec!["chatgpt.com".to_string(), "claude.ai".to_string()]);
        let meeting = |url: &str| MeetingInfo {
            pid: 1,
            app_name: "Google Chrome".into(),
            title: "ChatGPT - Microphone recording".into(),
            url: url.into(),
            platform: "browser".into(),
            confidence: 95,
            should_record: false,
            is_using_mic: true,
            is_playing_audio: false,
        };
        assert!(is_ignored(&meeting("https://chatgpt.com/")));
        assert!(!is_ignored(&meeting("https://meet.google.com/abc-defg-hij")));
        set(&[]);
        assert!(!is_ignored(&meeting("https://chatgpt.com/")));
    }
}
