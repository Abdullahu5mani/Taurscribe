//! What the tray icon shows: one icon per app state, a hover tooltip with the
//! details, and short-lived states (done, nothing heard, errors) that return to
//! idle on their own.
//!
//! Icons live in icons/tray/ (scripts/make_tray_icons.swift):
//!   macOS          mac-<id>.png   SF Symbols; monochrome ones are template images
//!                                 (macOS tints them for light/dark menu bars)
//!   Windows/Linux  win-<id>-dark.png / -light.png (monochrome), win-<id>.png
//!                  (coloured); Material Symbols Rounded. Windows picks the variant
//!                  from the taskbar theme; Linux panels are assumed dark.
//! A detected call shows the meeting app's own icon (macOS) or a camera (elsewhere)
//! with a coloured dot.

use crate::app::lock::Recover as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::image::Image;
use tauri::{AppHandle, Manager};

use crate::app::state::AudioState;
use crate::app::types::AppState;

/// Status dot drawn on a meeting icon.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Dot {
    /// In a call, not recording.
    Green,
    /// Recording the call.
    Red,
    /// Recording, but the app's own audio could not be isolated (all system audio);
    /// also on the everyday icon while memory is low.
    Orange,
    /// Recording paused.
    Paused,
}

#[derive(Clone, Default)]
struct Meeting {
    platform: String,
    process: Option<String>,
    pid: Option<u32>,
}

struct Status {
    /// What the tray shows.
    state: AppState,
    /// The lasting state under a short-lived one (recording, processing,
    /// idle): what the tray goes back to when the short-lived one expires.
    base: AppState,
    meeting: Option<Meeting>,
    detail: Option<String>,
    /// A short-lived state holds the icon until then; `Ready` requests wait.
    hold_until: Option<Instant>,
    generation: u64,
    recording_since: Option<chrono::DateTime<chrono::Local>>,
}

impl Status {
    const fn new() -> Self {
        Status {
            state: AppState::Ready,
            base: AppState::Ready,
            meeting: None,
            detail: None,
            hold_until: None,
            generation: 0,
            recording_since: None,
        }
    }

    /// Takes a state request. A short-lived state shows over the lasting one;
    /// a lasting one becomes the base, and shows at once unless it is `Ready`
    /// under a short-lived state still showing. False when the shown state
    /// stays as it was.
    fn request(&mut self, state: AppState, detail: Option<String>, now: Instant) -> bool {
        if hold_for(state).is_some() {
            // A dictation's outcome ends its processing: don't go back to it.
            // A discard ends the recording itself.
            let discarded = state == AppState::Cancelled && is_recording_state(self.base);
            if discarded
                || matches!(
                    self.base,
                    AppState::Processing | AppState::ProcessingSpeech | AppState::Grammar
                )
            {
                self.base = AppState::Ready;
            }
        } else {
            self.base = state;
            if state == AppState::Ready && self.hold_until.is_some_and(|t| now < t) {
                self.recording_since = self.since();
                return false;
            }
        }
        self.state = state;
        self.detail = detail;
        self.hold_until = hold_for(state).map(|d| now + d);
        self.recording_since = self.since();
        self.generation += 1;
        true
    }

    /// A short-lived state expired: back to the base, or to the recording
    /// when one is running (`recording` = Some(paused)).
    fn settle(&mut self, recording: Option<bool>) {
        self.state = settled_state(self.base, recording);
        self.base = self.state;
        self.detail = None;
        self.hold_until = None;
        self.recording_since = self.since();
        self.generation += 1;
    }

    fn since(&self) -> Option<chrono::DateTime<chrono::Local>> {
        (is_recording_state(self.state) || is_recording_state(self.base))
            .then(|| self.recording_since.unwrap_or_else(chrono::Local::now))
    }
}

fn is_recording_state(state: AppState) -> bool {
    matches!(state, AppState::Recording | AppState::Paused)
}

/// What the tray shows once a short-lived state expires. The recording's real
/// state wins: the base can lag behind it.
fn settled_state(base: AppState, recording: Option<bool>) -> AppState {
    match recording {
        Some(true) => AppState::Paused,
        Some(false) => AppState::Recording,
        None if is_recording_state(base) => AppState::Ready,
        None => base,
    }
}

/// Whether a recording is running, and if so whether it is paused. Reads the
/// recording itself; never called with `STATUS` held.
fn recording_now(app: &AppHandle) -> Option<bool> {
    let state = app.try_state::<AudioState>()?;
    let running = state.recording_handle.lock().map(|h| h.is_some()).unwrap_or(false);
    running.then(|| state.recording_paused.load(Ordering::Relaxed))
}

static STATUS: Mutex<Status> = Mutex::new(Status::new());

/// How long a short-lived state stays before the tray returns to idle.
fn hold_for(state: AppState) -> Option<Duration> {
    match state {
        AppState::Done | AppState::NothingHeard | AppState::Cancelled => Some(Duration::from_millis(2500)),
        AppState::PasteFailed | AppState::Error | AppState::MicBlocked => Some(Duration::from_secs(8)),
        _ => None,
    }
}

/// The line shown at the top of the tray menu while an error-like state is up.
pub fn menu_status_line() -> Option<String> {
    let s = STATUS.lock().ok()?;
    let d = s.detail.clone()?;
    match s.state {
        AppState::PasteFailed | AppState::Error | AppState::MicBlocked | AppState::NothingHeard => {
            Some(format!("⚠︎ {d}"))
        }
        _ => None,
    }
}

/// Whether the tray stands for a recording (running or paused), also while a
/// short-lived state shows over it.
pub fn is_recording() -> bool {
    STATUS
        .lock()
        .is_ok_and(|s| is_recording_state(s.state) || is_recording_state(s.base))
}

/// Current call as (platform, process, pid).
pub fn current_meeting_full() -> Option<(String, Option<String>, Option<u32>)> {
    let s = STATUS.lock().ok()?;
    s.meeting
        .as_ref()
        .map(|m| (m.platform.clone(), m.process.clone(), m.pid))
}

fn meeting_of(platform: Option<&str>, process: Option<&str>, pid: Option<u32>) -> Option<Meeting> {
    platform.map(|p| Meeting {
        platform: p.to_string(),
        process: process.map(str::to_string),
        pid,
    })
}

/// Sets the tray to `state`. `detail` is shown in the tooltip (and, for errors,
/// at the top of the menu). A `Ready` request while a short-lived state is
/// showing only updates the meeting; the state returns to idle when it expires.
pub fn set(
    app: &AppHandle,
    state: AppState,
    platform: Option<&str>,
    process: Option<&str>,
    pid: Option<u32>,
    detail: Option<String>,
) -> Result<(), String> {
    set_with(app, state, Some(meeting_of(platform, process, pid)), detail)
}

/// Sets the tray to `state`, keeping whatever call it shows. The call is not
/// read and written back: that could bring back a call ended meanwhile.
pub fn set_keeping_meeting(app: &AppHandle, state: AppState) -> Result<(), String> {
    set_with(app, state, None, None)
}

/// Changes only the call the tray shows; the state (processing, downloading,
/// an error…) stays.
pub fn set_meeting(
    app: &AppHandle,
    platform: Option<&str>,
    process: Option<&str>,
    pid: Option<u32>,
) -> Result<(), String> {
    STATUS.lock().map_err(|e| e.to_string())?.meeting = meeting_of(platform, process, pid);
    render(app)
}

/// `meeting`: None keeps the current call, Some(call or none) replaces it.
fn set_with(
    app: &AppHandle,
    state: AppState,
    meeting: Option<Option<Meeting>>,
    detail: Option<String>,
) -> Result<(), String> {
    let generation = {
        let mut s = STATUS.lock().map_err(|e| e.to_string())?;
        if let Some(meeting) = meeting {
            s.meeting = meeting;
        }
        if !s.request(state, detail, Instant::now()) {
            return Ok(());
        }
        s.generation
    };
    render(app)?;
    if let Some(d) = hold_for(state) {
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(d);
            // Read before taking STATUS: the recording has its own lock.
            let recording = recording_now(&app);
            let meeting = {
                let mut s = match STATUS.lock() {
                    Ok(s) => s,
                    Err(_) => return,
                };
                if s.generation != generation {
                    return; // something else happened meanwhile
                }
                s.settle(recording);
                s.meeting.clone()
            };
            let _ = render(&app);
            let loaded = app.state::<AudioState>().model_loaded.load(Ordering::Relaxed);
            let info = meeting.as_ref().map(|m| (m.platform.as_str(), m.pid.unwrap_or(0)));
            super::icons::update_tray_menu(&app, loaded, info, recording.is_some());
        });
    }
    Ok(())
}

/// Redraws icon + tooltip from the stored status (e.g. after a model load).
pub fn render(app: &AppHandle) -> Result<(), String> {
    let (state, base, meeting, detail, since) = {
        let s = STATUS.lock().map_err(|e| e.to_string())?;
        (s.state, s.base, s.meeting.clone(), s.detail.clone(), s.recording_since)
    };
    let meeting = meeting.filter(|_| shows_meeting(state, records_call(app)));
    // Before the tray lookup: the badge shows even with the tray icon turned off.
    set_app_badge(app, app_badge(state, base), false);
    let (icon, template) = icon_for(app, state, meeting.as_ref());
    let tooltip = tooltip_for(app, state, meeting.as_ref(), detail.as_deref(), since);
    let Some(tray) = app.tray_by_id("main-tray") else {
        return Ok(());
    };
    tray.set_icon(Some(icon))
        .map_err(|e| format!("Failed to set tray icon: {e}"))?;
    #[cfg(target_os = "macos")]
    {
        tray.set_icon_as_template(template)
            .map_err(|e| format!("Failed to set icon as template: {e}"))?;
        // Icon only; an empty title clears any old text (set_title(None) leaves it).
        let _ = tray.set_title(Some(""));
    }
    let _ = template;
    let tooltip = match crate::app::low_memory::tooltip_notice() {
        Some(low) => format!("{tooltip}\n{low}"),
        None => tooltip,
    };
    tray.set_tooltip(Some(format!("Taurscribe — {tooltip}")))
        .map_err(|e| format!("Failed to set tooltip: {e}"))?;
    if changed_since_last_log(state, &tooltip) {
        log::info!("[TRAY] {:?}: {}", state, tooltip.replace('\n', " | "));
    }
    Ok(())
}

/// Whether the recording in progress (or the last one) is of a call.
pub(super) fn records_call(app: &AppHandle) -> bool {
    app.try_state::<crate::app::state::AudioState>().is_some_and(|state| {
        state
            .last_recording_is_dual_channel
            .load(std::sync::atomic::Ordering::SeqCst)
    })
}

/// A dictation while a call is open but not recorded is only a dictation.
fn shows_meeting(state: AppState, records_call: bool) -> bool {
    records_call || !matches!(state, AppState::Recording | AppState::Paused)
}

/// The tray is redrawn for many reasons with nothing new to say: an unload
/// redrew it three times, and a missing permission was logged on every
/// redraw (audit F25). A line goes to the log only when what it shows changes.
static LAST_LOGGED: Mutex<Option<(AppState, String)>> = Mutex::new(None);

fn changed_since_last_log(state: AppState, tooltip: &str) -> bool {
    let mut last = LAST_LOGGED.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_ref().is_some_and(|(s, t)| *s == state && t == tooltip) {
        return false;
    }
    *last = Some((state, tooltip.to_string()));
    true
}

// ── app badge ───────────────────────────────────────────────────────────────

/// The app badge for what the tray shows over `base`: a recording keeps its
/// badge while an error or other short-lived state shows over it.
fn app_badge(state: AppState, base: AppState) -> Option<Dot> {
    recording_badge(state).or(recording_badge(base))
}

/// The badge on the app's own icon: red while recording, orange while paused.
fn recording_badge(state: AppState) -> Option<Dot> {
    match state {
        AppState::Recording => Some(Dot::Red),
        AppState::Paused => Some(Dot::Paused),
        _ => None,
    }
}

/// The badge last put on the app icon (`None` inside = no badge).
static APP_BADGE: Mutex<Option<Option<Dot>>> = Mutex::new(None);

/// Puts the badge back after the main window reappears: Windows drops a
/// taskbar button's overlay icon when the window hides.
pub fn refresh_app_badge(app: &AppHandle) {
    let (state, base) = STATUS
        .lock()
        .map(|s| (s.state, s.base))
        .unwrap_or((AppState::Ready, AppState::Ready));
    set_app_badge(app, app_badge(state, base), true);
}

/// Marks the app's own icon while recording: a "REC" badge on the macOS Dock
/// icon, a red dot on the Windows taskbar button (orange with bars while
/// paused). Only redrawn when it changes, unless `force`.
fn set_app_badge(app: &AppHandle, badge: Option<Dot>, force: bool) {
    {
        let Ok(mut last) = APP_BADGE.lock() else {
            return;
        };
        if !force && *last == Some(badge) {
            return;
        }
        *last = Some(badge);
    }
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    #[cfg(target_os = "macos")]
    {
        let label = badge.map(|dot| if dot == Dot::Paused { "Paused" } else { "REC" }.to_string());
        if let Err(e) = window.set_badge_label(label) {
            log::warn!("[TRAY] Could not set the Dock badge: {e}");
        }
    }
    #[cfg(target_os = "windows")]
    {
        let icon = badge.map(|dot| {
            const SIZE: u32 = 32;
            let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];
            fill_dot(
                &mut rgba,
                SIZE,
                SIZE,
                SIZE as f32 / 2.0,
                SIZE as f32 / 2.0,
                SIZE as f32 / 2.0 - 0.5,
                dot,
            );
            Image::new_owned(rgba, SIZE, SIZE)
        });
        if let Err(e) = window.set_overlay_icon(icon) {
            log::warn!("[TRAY] Could not set the taskbar badge: {e}");
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = (window, badge);
}

// ── icons ───────────────────────────────────────────────────────────────────

/// The dictation shortcut reaches the app: the window's listeners are up.
/// Until then a press does nothing, so the tray says "Starting".
static SHORTCUT_READY: AtomicBool = AtomicBool::new(false);
/// macOS hasn't given the permissions the shortcut needs (Accessibility,
/// Input Monitoring): it won't work however long you wait.
static SHORTCUT_BLOCKED: AtomicBool = AtomicBool::new(false);

/// The window can now take the shortcut: the tray turns from "Starting" to
/// what the model state says (loading, ready).
pub fn mark_shortcut_ready(app: &AppHandle) {
    if !SHORTCUT_READY.swap(true, Ordering::Relaxed) {
        log::info!("[TRAY] The shortcut is ready");
        super::refresh(app);
    }
}

/// Says the shortcut lacks macOS permissions (checked at launch).
#[cfg(target_os = "macos")]
pub fn mark_shortcut_blocked(blocked: bool) {
    SHORTCUT_BLOCKED.store(blocked, Ordering::Relaxed);
}

/// What the idle state means right now. "starting" until the shortcut works,
/// "loading-model" while a model loads; then whether one is loaded.
fn idle_kind(app: &AppHandle) -> &'static str {
    if !SHORTCUT_READY.load(Ordering::Relaxed) {
        return "starting";
    }
    match app.try_state::<AudioState>() {
        Some(s) if s.engine_loading.load(Ordering::Relaxed) => "loading-model",
        Some(s) if s.model_loaded.load(Ordering::Relaxed) => "ready",
        Some(s) if s.active_engine_has_downloaded_model() => "model-unloaded",
        Some(_) => "no-model",
        None => "ready",
    }
}

fn icon_id(app: &AppHandle, state: AppState) -> &'static str {
    match state {
        AppState::Ready => match idle_kind(app) {
            "starting" => "loading-model",
            kind => kind,
        },
        AppState::Recording => "dictating",
        AppState::Paused => "paused",
        AppState::Processing | AppState::ProcessingSpeech => "processing-speech",
        AppState::ProcessingMeeting => "processing-meeting",
        AppState::ProcessingFile => "processing-file",
        AppState::LoadingModel => "loading-model",
        AppState::Downloading => "downloading",
        AppState::Grammar => "grammar",
        AppState::Done => "done",
        AppState::NothingHeard => "nothing-heard",
        AppState::PasteFailed => "paste-failed",
        AppState::Error => "error",
        AppState::MicBlocked => "mic-blocked",
        AppState::Cancelled => "cancelled",
    }
}

fn icon_for(app: &AppHandle, state: AppState, meeting: Option<&Meeting>) -> (Image<'static>, bool) {
    if let Some(m) = meeting {
        let dot = match state {
            AppState::Ready => Some(Dot::Green),
            AppState::Recording if system_audio_fallback() => Some(Dot::Orange),
            AppState::Recording => Some(Dot::Red),
            AppState::Paused => Some(Dot::Paused),
            _ => None,
        };
        if let Some(dot) = dot {
            return meeting_icon(m, dot);
        }
    }
    let (icon, template) = status_icon(icon_id(app, state));
    // Memory is low (Windows): an orange dot on the everyday icons. States
    // with their own coloured icon (recording, done, errors) keep it.
    if shows_low_memory_dot(state) && crate::app::low_memory::tray_notice().is_some() {
        return (with_dot(icon, Dot::Orange), false);
    }
    (icon, template)
}

/// States whose icon gets the low-memory dot.
fn shows_low_memory_dot(state: AppState) -> bool {
    !matches!(
        state,
        AppState::Recording
            | AppState::Paused
            | AppState::Done
            | AppState::NothingHeard
            | AppState::PasteFailed
            | AppState::Error
            | AppState::MicBlocked
    )
}

/// `base` with a status dot, drawn in colour (not as a template image).
fn with_dot(base: Image<'static>, dot: Dot) -> Image<'static> {
    let (w, h) = (base.width(), base.height());
    let mut rgba = base.rgba().to_vec();
    #[cfg(target_os = "macos")]
    for px in rgba.chunks_mut(4) {
        // macOS monochrome icons are black templates; once in colour they're
        // drawn grey so they read on both light and dark menu bars.
        if px[3] > 0 {
            px[0] = 142;
            px[1] = 142;
            px[2] = 147;
        }
    }
    draw_dot(&mut rgba, w, h, dot);
    Image::new_owned(rgba, w, h)
}

#[cfg(target_os = "macos")]
macro_rules! mac_icons {
    ($id:expr; $($name:literal),*) => {
        png(match $id { $($name => &include_bytes!(concat!("../../../icons/tray/mac-", $name, ".png"))[..],)* _ => &include_bytes!("../../../icons/tray/mac-ready.png")[..] })
    };
}

/// Decodes a bundled icon PNG (all are generated, so decoding cannot fail).
fn png(bytes: &[u8]) -> Image<'static> {
    Image::from_bytes(bytes).expect("bundled tray icon").to_owned()
}

/// Coloured icons keep their colour; everything else is monochrome.
#[cfg(target_os = "macos")]
const COLOURED: [&str; 7] = [
    "dictating",
    "paused",
    "done",
    "nothing-heard",
    "paste-failed",
    "error",
    "mic-blocked",
];

#[cfg(target_os = "macos")]
fn status_icon(id: &str) -> (Image<'static>, bool) {
    let img = mac_icons!(id; "ready", "model-unloaded", "no-model", "downloading", "loading-model", "dictating",
        "paused", "processing-speech", "grammar", "done", "nothing-heard", "paste-failed", "error",
        "mic-blocked", "processing-meeting", "processing-file", "cancelled", "call");
    (img, !COLOURED.contains(&id))
}

#[cfg(not(target_os = "macos"))]
macro_rules! win_icons {
    ($id:expr, $light:expr; coloured: $($c:literal),*; mono: $($m:literal),*) => {
        match $id {
            $($c => png(&include_bytes!(concat!("../../../icons/tray/win-", $c, ".png"))[..]),)*
            $($m => if $light { png(&include_bytes!(concat!("../../../icons/tray/win-", $m, "-light.png"))[..]) }
                    else { png(&include_bytes!(concat!("../../../icons/tray/win-", $m, "-dark.png"))[..]) },)*
            _ => png(&include_bytes!("../../../icons/tray/win-ready-dark.png")[..]),
        }
    };
}

#[cfg(not(target_os = "macos"))]
fn status_icon(id: &str) -> (Image<'static>, bool) {
    let img = win_icons!(id, light_taskbar();
        coloured: "dictating", "paused", "done", "nothing-heard", "paste-failed", "error", "mic-blocked";
        mono: "ready", "model-unloaded", "no-model", "downloading", "loading-model", "processing-speech",
              "grammar", "processing-meeting", "processing-file", "cancelled", "call");
    (img, false)
}

fn meeting_icon(m: &Meeting, dot: Dot) -> (Image<'static>, bool) {
    #[cfg(target_os = "macos")]
    if let Some(img) = super::app_icon::meeting_app_icon(m.process.as_deref(), m.pid, dot) {
        return (img, false);
    }
    let _ = m;
    // Generic camera with the dot (non-template so the dot keeps its colour).
    (with_dot(status_icon("call").0, dot), false)
}

/// A status dot with a white ring in the bottom-right corner.
pub fn draw_dot(rgba: &mut [u8], w: u32, h: u32, dot: Dot) {
    let radius = w as f32 * 0.22;
    fill_dot(
        rgba,
        w,
        h,
        w as f32 - radius - 0.5,
        h as f32 - radius - 0.5,
        radius,
        dot,
    );
}

/// A status dot with a white ring, centred at (`cx`, `cy`).
fn fill_dot(rgba: &mut [u8], w: u32, h: u32, cx: f32, cy: f32, radius: f32, dot: Dot) {
    let (r, g, b) = match dot {
        Dot::Green => (48u8, 209u8, 88u8),
        Dot::Red => (255, 59, 48),
        Dot::Orange | Dot::Paused => (255, 149, 0),
    };
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            let d = (fx * fx + fy * fy).sqrt();
            let px = ((y * w + x) * 4) as usize;
            if d <= radius - 2.5 {
                // Pause: two white bars inside the dot.
                let bar = dot == Dot::Paused
                    && fy.abs() <= radius * 0.42
                    && (fx.abs() >= radius * 0.14 && fx.abs() <= radius * 0.40);
                let c = if bar { [255, 255, 255, 255] } else { [r, g, b, 255] };
                rgba[px..px + 4].copy_from_slice(&c);
            } else if d <= radius {
                rgba[px..px + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
}

fn system_audio_fallback() -> bool {
    crate::audio::audio_dual_channel::capture_diagnostics()
        .map(|d| d.active && (d.fell_back_to_system || !d.target.starts_with("Process")))
        .unwrap_or(false)
}

/// Windows: whether the taskbar uses the light theme (then icons are drawn
/// black). The tray is drawn on the main thread, so this only reads a cached
/// answer; `reg.exe` runs on a thread of its own when the answer is old.
#[cfg(target_os = "windows")]
fn light_taskbar() -> bool {
    use std::sync::atomic::AtomicBool;
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    static REFRESHING: AtomicBool = AtomicBool::new(false);
    let cached = CACHE.lock().ok().and_then(|c| *c);
    let fresh = cached.is_some_and(|(t, _)| t.elapsed() < Duration::from_secs(10));
    if !fresh && !REFRESHING.swap(true, Ordering::SeqCst) {
        std::thread::spawn(|| {
            let light = read_light_taskbar();
            if let Ok(mut c) = CACHE.lock() {
                *c = Some((Instant::now(), light));
            }
            REFRESHING.store(false, Ordering::SeqCst);
        });
    }
    cached.is_some_and(|(_, light)| light)
}

#[cfg(target_os = "windows")]
fn read_light_taskbar() -> bool {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "SystemUsesLightTheme",
        ])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim_end().ends_with("0x1"))
        .unwrap_or(false)
}

/// Starts reading the taskbar theme at startup, so the first icons drawn
/// already match it.
pub(super) fn warm_up() {
    #[cfg(target_os = "windows")]
    let _ = light_taskbar();
}

/// Linux panels are dark on most desktops.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn light_taskbar() -> bool {
    false
}

// ── tooltip ─────────────────────────────────────────────────────────────────

pub(super) fn platform_display_name(p: &str) -> &str {
    match p.to_lowercase().as_str() {
        "meet" => "Meet",
        "zoom" => "Zoom",
        "teams" => "Teams",
        "slack" => "Slack",
        "discord" => "Discord",
        "webex" => "Webex",
        _ => p,
    }
}

fn engine_name(app: &AppHandle) -> &'static str {
    // A load names the engine it loads: the active one only changes once it's done.
    match app
        .try_state::<AudioState>()
        .map(|s| s.loading_engine().unwrap_or_else(|| *s.active_engine.lock_or_recover()))
    {
        Some(crate::app::types::ASREngine::Whisper) => "Whisper",
        Some(crate::app::types::ASREngine::Granite) => "Granite Speech 5",
        Some(crate::app::types::ASREngine::Cohere) => "Cohere Transcribe",
        None => "the speech model",
    }
}

pub(super) fn idle_tooltip(app: &AppHandle) -> String {
    idle_text(
        idle_kind(app),
        SHORTCUT_BLOCKED.load(Ordering::Relaxed),
        &shortcut_label(app),
        engine_name(app),
    )
}

/// A missing permission no longer hides that the app is starting or loading
/// a model (audit F25): it's said after that.
fn idle_text(kind: &str, blocked: bool, shortcut: &str, engine: &str) -> String {
    const BLOCKED: &str = "The shortcut needs permission\nAllow Taurscribe in System Settings → Privacy & Security → Accessibility and Input Monitoring";
    match kind {
        "starting" | "loading-model" => {
            let busy = if kind == "starting" {
                "Starting… the shortcut isn't ready yet".to_string()
            } else {
                format!("Loading {engine}… almost ready")
            };
            if blocked {
                format!("{busy}\n{BLOCKED}")
            } else {
                busy
            }
        }
        _ if blocked => BLOCKED.to_string(),
        "ready" => format!("Ready · press {shortcut} to dictate"),
        "model-unloaded" => {
            format!("Ready · press {shortcut} to dictate\nThe model loads when you start (or choose Load Model)")
        }
        _ => "No speech model downloaded (open Settings → Models)".to_string(),
    }
}

/// The line at the top of the tray menu saying whether the shortcut works.
pub fn menu_ready_line(app: &AppHandle) -> String {
    let shortcut = shortcut_label(app);
    match idle_kind(app) {
        _ if SHORTCUT_BLOCKED.load(Ordering::Relaxed) => "⚠︎ The shortcut needs permission".to_string(),
        "starting" => "Starting… the shortcut isn't ready yet".to_string(),
        "loading-model" => format!("Loading {}…", engine_name(app)),
        "ready" | "model-unloaded" => format!("✓ Ready · press {shortcut} to dictate"),
        _ => "No speech model downloaded".to_string(),
    }
}

/// The dictation shortcut as people name it: "Control + Option" on a Mac,
/// "Ctrl + Win" on Windows.
fn shortcut_label(app: &AppHandle) -> String {
    let keys = app
        .try_state::<AudioState>()
        .and_then(|s| s.hotkey_config.read().ok().map(|c| c.keys.clone()))
        .unwrap_or_default();
    if keys.is_empty() {
        return "your shortcut".to_string();
    }
    keys.iter().map(|k| key_label(k)).collect::<Vec<_>>().join(" + ")
}

fn key_label(key: &str) -> String {
    let base = key.trim_end_matches("Left").trim_end_matches("Right");
    let mac = cfg!(target_os = "macos");
    match base {
        "Control" => if mac { "Control" } else { "Ctrl" }.to_string(),
        "Alt" | "AltGr" => if mac { "Option" } else { "Alt" }.to_string(),
        "Meta" => if mac { "Command" } else { "Win" }.to_string(),
        "Shift" => "Shift".to_string(),
        "Return" => "Enter".to_string(),
        _ => base
            .strip_prefix("Key")
            .or_else(|| base.strip_prefix("Num"))
            .filter(|rest| !rest.is_empty())
            .unwrap_or(base)
            .to_string(),
    }
}

fn app_label(m: &Meeting) -> String {
    #[cfg(target_os = "macos")]
    if let Some(name) = super::app_icon::app_display_name(m.process.as_deref(), m.pid) {
        return name;
    }
    m.process.clone().unwrap_or_else(|| "the meeting app".to_string())
}

fn tooltip_for(
    app: &AppHandle,
    state: AppState,
    meeting: Option<&Meeting>,
    detail: Option<&str>,
    since: Option<chrono::DateTime<chrono::Local>>,
) -> String {
    let started = since.map(|t| t.format("%H:%M").to_string()).unwrap_or_default();
    let engine = engine_name(app);
    match (state, meeting) {
        (AppState::Recording | AppState::Paused, Some(m)) => {
            let plat = platform_display_name(&m.platform);
            let label = app_label(m);
            let source = if system_audio_fallback() {
                "all system audio (the app's own audio could not be isolated)".to_string()
            } else {
                format!("{label}'s audio")
            };
            let verb = if state == AppState::Paused {
                "Paused recording"
            } else {
                "Recording"
            };
            let load = crate::meetings::meeting_load::tray_note()
                .map(|note| format!("\n{note}"))
                .unwrap_or_default();
            format!("{verb} {plat} call ({label})\nYour microphone + {source}\nTranscribing with {engine} · since {started}{load}")
        }
        // The call's details can be gone for a moment, as when its process restarts.
        (AppState::Recording, None) if records_call(app) => {
            format!(
                "Recording a call\nYour microphone + the call's audio\nTranscribing with {engine} · since {started}"
            )
        }
        (AppState::Recording, None) => {
            format!("Recording dictation from your microphone\nTranscribing with {engine} · since {started}")
        }
        (AppState::Paused, None) if records_call(app) => format!("Call recording paused · started {started}"),
        (AppState::Paused, None) => format!("Dictation paused · started {started}"),
        (AppState::Ready, Some(m)) => {
            let plat = platform_display_name(&m.platform);
            format!(
                "In a {plat} call ({})\nNot recording · choose “Record {plat} Call” in this menu",
                app_label(m)
            )
        }
        (AppState::Ready, None) => idle_tooltip(app),
        (AppState::Processing | AppState::ProcessingSpeech, _) => format!("Processing spoken audio with {engine}"),
        (AppState::ProcessingMeeting, _) => {
            format!("Processing meeting audio: transcribing with {engine} and separating speakers")
        }
        (AppState::ProcessingFile, _) => format!(
            "Processing file audio with {engine}{}",
            detail.map(|d| format!("\n{d}")).unwrap_or_default()
        ),
        (AppState::LoadingModel, _) => format!("Loading {engine}"),
        (AppState::Downloading, _) => detail
            .map(|d| format!("Downloading {d}"))
            .unwrap_or_else(|| "Downloading a model".to_string()),
        (AppState::Grammar, _) => "Correcting grammar (FlowScribe)".to_string(),
        (AppState::Done, _) => detail
            .map(|d| format!("Done · {d}"))
            .unwrap_or_else(|| "Done — transcript pasted".to_string()),
        (AppState::NothingHeard, _) => detail
            .unwrap_or("Nothing heard — no speech in the recording")
            .to_string(),
        (AppState::PasteFailed, _) => detail
            .map(|d| format!("{d}\nThe transcript is in Taurscribe"))
            .unwrap_or_else(|| "Couldn't paste — the transcript is in Taurscribe".to_string()),
        (AppState::Error, _) => detail
            .map(|d| format!("Error: {d}"))
            .unwrap_or_else(|| "Something went wrong — open Taurscribe".to_string()),
        (AppState::MicBlocked, _) => {
            format!(
                "Microphone access is blocked\nAllow Taurscribe in {}",
                crate::app::commands::permissions::MICROPHONE_SETTINGS
            )
        }
        (AppState::Cancelled, _) => "Recording discarded".to_string(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_unchanged_tray_is_logged_once() {
        assert!(super::changed_since_last_log(AppState::Ready, "F25 test line"));
        assert!(!super::changed_since_last_log(AppState::Ready, "F25 test line"));
        assert!(super::changed_since_last_log(AppState::Ready, "F25 test line 2"));
    }

    #[test]
    fn a_missing_permission_does_not_hide_a_model_load() {
        let loading = super::idle_text("loading-model", true, "Ctrl", "Granite Speech 5");
        assert!(loading.starts_with("Loading Granite Speech 5"), "{loading}");
        assert!(loading.contains("needs permission"));
        assert!(super::idle_text("starting", true, "Ctrl", "x").starts_with("Starting"));
        assert!(super::idle_text("ready", true, "Ctrl", "x").starts_with("The shortcut needs permission"));
        assert_eq!(
            super::idle_text("ready", false, "Ctrl", "x"),
            "Ready · press Ctrl to dictate"
        );
    }

    use super::*;

    #[test]
    fn discarding_a_recording_takes_the_recording_badge_away_at_once() {
        let now = Instant::now();
        for state in [AppState::Recording, AppState::Paused] {
            let mut status = Status::new();
            status.request(state, None, now);
            status.request(AppState::Cancelled, None, now);
            assert_eq!(app_badge(status.state, status.base), None);
            assert!(!is_recording_state(status.base));
            assert!(status.since().is_none());
        }
        // Another outcome during a recording leaves it recording.
        let mut status = Status::new();
        status.request(AppState::Recording, None, now);
        status.request(AppState::PasteFailed, None, now);
        assert!(is_recording_state(status.base));
    }

    #[test]
    fn shortcut_keys_get_the_names_people_know() {
        let mac = cfg!(target_os = "macos");
        assert_eq!(key_label("ControlLeft"), if mac { "Control" } else { "Ctrl" });
        assert_eq!(key_label("AltRight"), if mac { "Option" } else { "Alt" });
        assert_eq!(key_label("MetaLeft"), if mac { "Command" } else { "Win" });
        assert_eq!(key_label("ShiftLeft"), "Shift");
        assert_eq!(key_label("KeyD"), "D");
        assert_eq!(key_label("Num5"), "5");
        assert_eq!(key_label("Space"), "Space");
        assert_eq!(key_label("F9"), "F9");
    }

    #[test]
    fn the_low_memory_dot_leaves_coloured_states_alone() {
        assert!(shows_low_memory_dot(AppState::Ready));
        assert!(shows_low_memory_dot(AppState::LoadingModel));
        assert!(shows_low_memory_dot(AppState::ProcessingSpeech));
        for s in [
            AppState::Recording,
            AppState::Paused,
            AppState::Done,
            AppState::Error,
            AppState::PasteFailed,
        ] {
            assert!(!shows_low_memory_dot(s), "{s:?}");
        }
    }

    #[test]
    fn dot_is_drawn_bottom_right() {
        let px = 44u32;
        let mut rgba = vec![0u8; (px * px * 4) as usize];
        draw_dot(&mut rgba, px, px, Dot::Red);
        let at = |x: u32, y: u32| rgba[((y * px + x) * 4) as usize..((y * px + x) * 4 + 4) as usize].to_vec();
        assert_eq!(at(px - 10, px - 10), vec![255, 59, 48, 255]);
        assert_eq!(at(4, 4), vec![0, 0, 0, 0]);
    }

    #[test]
    fn the_paused_badge_is_an_orange_dot_with_white_pause_bars() {
        let px = 44u32;
        let dot = |d: Dot| {
            let mut rgba = vec![0u8; (px * px * 4) as usize];
            draw_dot(&mut rgba, px, px, d);
            rgba
        };
        let (paused, orange) = (dot(Dot::Paused), dot(Dot::Orange));
        let whites = |rgba: &[u8]| rgba.chunks(4).filter(|p| p == &[255, 255, 255, 255]).count();
        // Same colour and ring, plus two white bars inside.
        assert!(whites(&paused) > whites(&orange));
        assert!(paused.chunks(4).any(|p| p == [255, 149, 0, 255]));
        // Only the bottom-right corner is touched.
        assert!(paused[..(px * px * 2) as usize].iter().all(|&b| b == 0));
    }

    #[test]
    fn only_a_running_or_paused_recording_badges_the_app_icon() {
        assert_eq!(recording_badge(AppState::Recording), Some(Dot::Red));
        assert_eq!(recording_badge(AppState::Paused), Some(Dot::Paused));
        for s in [
            AppState::Ready,
            AppState::ProcessingSpeech,
            AppState::Done,
            AppState::Error,
        ] {
            assert_eq!(recording_badge(s), None, "{s:?}");
        }
    }

    #[test]
    fn a_centred_badge_dot_fills_the_middle_and_leaves_the_corners_clear() {
        let mut rgba = vec![0u8; 32 * 32 * 4];
        fill_dot(&mut rgba, 32, 32, 16.0, 16.0, 15.5, Dot::Red);
        let px = |x: usize, y: usize| &rgba[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4];
        assert_eq!(px(16, 16), &[255, 59, 48, 255]);
        assert_eq!(px(16, 1), &[255, 255, 255, 255]); // the white ring
        assert_eq!(px(0, 0), &[0, 0, 0, 0]);
    }

    #[test]
    fn an_error_during_a_recording_goes_back_to_the_recording() {
        let now = Instant::now();
        let mut s = Status::new();
        assert!(s.request(AppState::Recording, None, now));
        let since = s.recording_since;
        assert!(since.is_some());
        assert!(s.request(AppState::Error, Some("mic glitch".into()), now));
        assert_eq!((s.state, s.base), (AppState::Error, AppState::Recording));
        // The badge and the recording's start time stay under the error.
        assert_eq!(app_badge(s.state, s.base), Some(Dot::Red));
        assert_eq!(s.recording_since, since);
        s.settle(Some(false));
        assert_eq!(s.state, AppState::Recording);
        assert_eq!(s.recording_since, since);
        assert!(s.detail.is_none());
    }

    #[test]
    fn an_expiring_state_follows_the_real_recording() {
        let now = Instant::now();
        let mut s = Status::new();
        s.request(AppState::Recording, None, now);
        s.request(AppState::Error, None, now);
        s.settle(None);
        assert_eq!(s.state, AppState::Ready, "the recording ended meanwhile");
        assert!(s.recording_since.is_none());

        let mut s = Status::new();
        s.request(AppState::Done, None, now);
        s.settle(Some(true));
        assert_eq!(s.state, AppState::Paused, "a recording started meanwhile");
    }

    #[test]
    fn a_ready_request_under_a_short_lived_state_waits_for_it() {
        let now = Instant::now();
        let mut s = Status::new();
        s.request(AppState::Recording, None, now);
        s.request(AppState::Error, None, now);
        assert!(!s.request(AppState::Ready, None, now));
        assert_eq!((s.state, s.base), (AppState::Error, AppState::Ready));
        assert_eq!(app_badge(s.state, s.base), None);
        s.settle(None);
        assert_eq!(s.state, AppState::Ready);
        // Once it has expired, Ready shows at once.
        s.request(AppState::Error, None, now);
        assert!(s.request(AppState::Ready, None, now + Duration::from_secs(60)));
        assert_eq!(s.state, AppState::Ready);
    }

    #[test]
    fn a_short_lived_state_goes_back_to_lasting_work_but_not_to_a_finished_dictation() {
        let now = Instant::now();
        let mut s = Status::new();
        s.request(AppState::ProcessingMeeting, None, now);
        s.request(AppState::Error, None, now);
        s.settle(None);
        assert_eq!(s.state, AppState::ProcessingMeeting);

        let mut s = Status::new();
        s.request(AppState::ProcessingSpeech, None, now);
        s.request(AppState::Done, None, now);
        s.settle(None);
        assert_eq!(s.state, AppState::Ready);
    }

    #[test]
    fn a_dictation_beside_an_open_call_is_not_called_a_call_recording() {
        assert!(!super::shows_meeting(AppState::Recording, false));
        assert!(!super::shows_meeting(AppState::Paused, false));
        assert!(super::shows_meeting(AppState::Recording, true));
        assert!(super::shows_meeting(AppState::Ready, false));
    }

    #[test]
    fn short_lived_states_expire() {
        assert!(hold_for(AppState::Done).is_some());
        assert!(hold_for(AppState::Error).unwrap() > hold_for(AppState::Done).unwrap());
        assert!(hold_for(AppState::Recording).is_none());
    }
}
