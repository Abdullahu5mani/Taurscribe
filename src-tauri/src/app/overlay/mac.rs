//! A small frosted capsule at the bottom of the screen: a leading status
//! glyph (pulsing dot, spinner or SF Symbol), a live waveform or a status
//! label, and a trailing timer. Built from AppKit views and Core Animation
//! layers inside a non-activating NSPanel, so it floats over fullscreen apps
//! without taking focus.
use super::OverlayStatePayload;
use crate::app::lock::Recover;
use objc2::msg_send;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::AppHandle;

const W: f64 = 212.0;
const H: f64 = 40.0;
const BAR_COUNT: usize = 15;
const BAR_W: f64 = 3.0;
const BAR_GAP: f64 = 3.0;
const BAR_MIN: f64 = 3.0;
const BAR_MAX: f64 = 22.0;
const LEAD_X: f64 = 14.0;
const BODY_X: f64 = 40.0;
const TIME_W: f64 = 52.0;
const BOTTOM_OFFSET: f64 = 88.0;
const ATTACK: f32 = 0.9;
const DECAY: f32 = 0.75;

// NSStatusWindowLevel floats above normal windows; with FullScreenAuxiliary
// the panel also shows on fullscreen Spaces.
const STATUS_WINDOW_LEVEL: i64 = 25;
const CAN_JOIN_ALL_SPACES: u64 = 1 << 0;
const STATIONARY: u64 = 1 << 4;
const IGNORES_CYCLE: u64 = 1 << 6;
const FULL_SCREEN_AUXILIARY: u64 = 1 << 8;
/// macOS 13+: may join other apps' full-screen Spaces. Apple's header:
/// "should commonly be used for floating windows and system overlays".
const CAN_JOIN_ALL_APPLICATIONS: u64 = 1 << 18;
/// On every Space, other apps' full-screen ones included; untouched by
/// Mission Control and window cycling.
const BEHAVIOR: u64 =
    CAN_JOIN_ALL_SPACES | CAN_JOIN_ALL_APPLICATIONS | STATIONARY | IGNORES_CYCLE | FULL_SCREEN_AUXILIARY;

/// AppKit objects, stored as raw pointers and only touched on the main thread.
struct Ui {
    /// The capsule and everything in it; moved into each new window.
    effect: usize,
    dot: usize,
    spinner: usize,
    icon: usize,
    label: usize,
    profile: usize,
    time: usize,
    bar_box: usize,
    bars: [usize; BAR_COUNT],
    /// "Earlier clips still transcribing": a mini spinner and a count.
    queue_spinner: usize,
    queue_label: usize,
}

static UI: OnceLock<Ui> = OnceLock::new();
/// The window the capsule is in now. A fresh one is made for each
/// dictation (see `replace_panel`), so it lives apart from `UI`.
static PANEL: AtomicUsize = AtomicUsize::new(0);

/// The current window, on the main thread.
fn panel() -> Option<&'static AnyObject> {
    let ptr = PANEL.load(Ordering::SeqCst);
    (ptr != 0).then(|| unsafe { obj(ptr) })
}
/// Bumped on every show/hide so a delayed orderOut can't hide a newer session.
static SHOW_GEN: AtomicU64 = AtomicU64::new(0);

/// Raises `counter` and returns the value this call set: every caller gets
/// its own generation, however many race.
pub(crate) fn next_generation(counter: &AtomicU64) -> u64 {
    counter.fetch_add(1, Ordering::SeqCst) + 1
}
static LAST_TIME_SECS: AtomicUsize = AtomicUsize::new(usize::MAX);

struct State {
    phase: String,
    profile: Option<String>,
    queued: u32,
    waiting: u32,
    started: Instant,
    paused_total: Duration,
    pause_started: Option<Instant>,
    levels: [f32; BAR_COUNT],
    /// The microphone is open but has sent no sound yet.
    mic_waiting: Option<super::MicSilence>,
    /// The recording just moved to another microphone: say so until then.
    mic_switched_until: Option<Instant>,
    /// The paste put the user's previous clipboard back.
    clipboard_restored: bool,
    /// What to say about memory (low_memory.rs `Notice`).
    low_memory: Option<&'static str>,
    /// Not said while recording yet: the next recording shows it for a moment.
    low_memory_news: bool,
    /// In place of the waveform until then.
    low_memory_until: Option<Instant>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(State {
            phase: String::new(),
            profile: None,
            queued: 0,
            waiting: 0,
            started: Instant::now(),
            paused_total: Duration::ZERO,
            pause_started: None,
            levels: [0.0; BAR_COUNT],
            mic_waiting: None,
            mic_switched_until: None,
            clipboard_restored: false,
            low_memory: None,
            low_memory_news: false,
            low_memory_until: None,
        })
    })
}

pub fn init(app: &AppHandle) {
    let _ = app.run_on_main_thread(create_panel);
}

pub fn show(app: &AppHandle) {
    // Counted here, not when the main thread gets to it: a hide waiting
    // to order the panel out must see this show even while the main
    // thread is busy starting the recording.
    // One atomic step: a separate load could pick up a concurrent hide's
    // generation, and the check below would then re-show a hidden panel.
    let gen = next_generation(&SHOW_GEN);
    let _ = app.run_on_main_thread(show_panel);
    // Checked shortly after: should it still land on a Space you aren't
    // looking at, it gets one more new window. Then what macOS made of it
    // goes in the log.
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        let _ = app.run_on_main_thread(move || {
            if SHOW_GEN.load(Ordering::SeqCst) == gen && !panel_on_active_space() {
                log_panel("on another Space; showing it again");
                unsafe {
                    let Some(old) = panel() else { return };
                    let frame: NSRect = msg_send![old, frame];
                    replace_panel();
                    if let Some(panel) = panel() {
                        let _: () = msg_send![panel, setFrame: frame, display: true];
                        let _: () = msg_send![panel, setAlphaValue: 1.0_f64];
                        let _: () = msg_send![panel, orderFrontRegardless];
                    }
                }
            }
        });
        std::thread::sleep(Duration::from_millis(250));
        let _ = app.run_on_main_thread(|| log_panel("shown"));
    });
}

pub fn hide(app: &AppHandle) {
    let gen = next_generation(&SHOW_GEN);
    let _ = app.run_on_main_thread(fade_out);
    // Order the panel out once the fade has finished, unless it was shown
    // again. Checked again on the main thread, where a show queued
    // meanwhile has already run.
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(220));
        if SHOW_GEN.load(Ordering::SeqCst) == gen {
            let _ = app.run_on_main_thread(move || {
                if SHOW_GEN.load(Ordering::SeqCst) == gen {
                    order_out();
                }
            });
        }
    });
}

fn panel_on_active_space() -> bool {
    let Some(panel) = panel() else { return true };
    unsafe { msg_send![panel, isOnActiveSpace] }
}

/// A borderless, non-activating panel: never takes focus from the app
/// being dictated into, and stays up when Taurscribe is inactive.
unsafe fn new_panel() -> *mut AnyObject {
    let panel: *mut AnyObject = msg_send![class("NSPanel"), alloc];
    let style: u64 = 1 << 7; // NonactivatingPanel | Borderless
    let panel: *mut AnyObject = msg_send![
        panel,
        initWithContentRect: rect(-2000.0, -2000.0, W, H),
        styleMask: style,
        backing: 2_u64,
        defer: false
    ];
    // Released by `replace_panel`, not by closing.
    let _: () = msg_send![panel, setReleasedWhenClosed: false];
    let _: () = msg_send![panel, setFloatingPanel: true];
    let _: () = msg_send![panel, setBecomesKeyOnlyIfNeeded: true];
    let _: () = msg_send![panel, setHidesOnDeactivate: false];
    let _: () = msg_send![panel, setLevel: STATUS_WINDOW_LEVEL];
    let _: () = msg_send![panel, setCollectionBehavior: BEHAVIOR];
    let _: () = msg_send![panel, setOpaque: false];
    let _: () = msg_send![panel, setBackgroundColor: rgba(0.0, 0.0, 0.0, 0.0)];
    let _: () = msg_send![panel, setIgnoresMouseEvents: true];
    let _: () = msg_send![panel, setHasShadow: false];
    // Hiding Taurscribe (⌘H, "Hide Others") hides every window it owns,
    // this panel too, unless told otherwise; it must still show while you
    // dictate into another app.
    let _: () = msg_send![panel, setCanHide: false];
    let _: () = msg_send![panel, setAlphaValue: 0.0_f64];
    let dark = NSString::from_str("NSAppearanceNameDarkAqua");
    let appearance: *mut AnyObject = msg_send![class("NSAppearance"), appearanceNamed: &*dark];
    let _: () = msg_send![panel, setAppearance: appearance];
    panel
}

/// Moves the capsule into a new window and drops the old one.
///
/// One long-lived window, made at launch on the desktop, kept being placed
/// on the desktop's Space while another app was full screen: it reported
/// itself visible, but on a Space you weren't looking at (Jump Desktop
/// full screen on a MacBook Air, two shows in three). VoiceInk, a dictation
/// app with the same kind of panel, found a reused panel "swallowing" later
/// shows the same way and makes a new one for each; so does this.
unsafe fn replace_panel() {
    let Some(ui) = UI.get() else { return };
    let fresh = new_panel();
    let old = PANEL.swap(fresh as usize, Ordering::SeqCst);
    if old != 0 {
        let old = obj(old);
        let _: () = msg_send![old, orderOut: std::ptr::null::<AnyObject>()];
        // Hand the capsule over: a view lives in one window at a time.
        let spare = new_view("NSView", rect(0.0, 0.0, W, H));
        let _: () = msg_send![old, setContentView: spare];
        let _: () = msg_send![spare, release];
        let _: () = msg_send![old, close];
        // After this turn of the run loop: an animation may still hold it.
        let _: *mut AnyObject = msg_send![old, autorelease];
    }
    let _: () = msg_send![fresh, setContentView: obj(ui.effect)];
}

/// One log line on the panel's state as macOS sees it.
fn log_panel(when: &str) {
    let Some(panel) = panel() else {
        log::warn!("[OVERLAY] {when}: the panel was never created");
        return;
    };
    unsafe {
        let visible: bool = msg_send![panel, isVisible];
        let alpha: f64 = msg_send![panel, alphaValue];
        let on_space: bool = msg_send![panel, isOnActiveSpace];
        let occlusion: u64 = msg_send![panel, occlusionState];
        let app: *mut AnyObject = msg_send![class("NSApplication"), sharedApplication];
        let app_hidden: bool = msg_send![app, isHidden];
        let frame: NSRect = msg_send![panel, frame];
        let level = if visible && on_space && occlusion & 2 != 0 {
            "info"
        } else {
            "warn"
        };
        let line = format!(
            "[OVERLAY] {when}: visible={visible} alpha={alpha:.2} on_active_space={on_space} drawn={} app_hidden={app_hidden} at=({:.0},{:.0})",
            occlusion & 2 != 0,
            frame.origin.x,
            frame.origin.y
        );
        if level == "info" {
            log::info!("{line}");
        } else {
            log::warn!("{line}");
        }
    }
}

pub fn set_state(app: &AppHandle, payload: OverlayStatePayload) {
    {
        let mut st = state().lock_or_recover();
        let prev = std::mem::take(&mut st.phase);
        let now = Instant::now();
        match payload.phase.as_str() {
            "recording" if prev == "paused" => {
                if let Some(p) = st.pause_started.take() {
                    st.paused_total += now - p;
                }
            }
            "recording" if prev != "recording" => {
                st.started = now;
                st.paused_total = Duration::ZERO;
                st.pause_started = None;
                st.levels = [0.0; BAR_COUNT];
                LAST_TIME_SECS.store(usize::MAX, Ordering::Relaxed);
            }
            "paused" if prev != "paused" => st.pause_started = Some(now),
            _ => {}
        }
        st.phase = payload.phase.clone();
        st.profile = payload.profile;
        st.queued = payload.queued.unwrap_or(0);
        st.waiting = payload.waiting.unwrap_or(0);
        st.clipboard_restored = payload.clipboard_restored.unwrap_or(false);
    }
    say_low_memory_news(app);
    let _ = app.run_on_main_thread(apply_phase);
}

pub fn set_mic_waiting(app: &AppHandle, waiting: Option<super::MicSilence>) {
    {
        let mut st = state().lock_or_recover();
        if st.mic_waiting == waiting {
            return;
        }
        st.mic_waiting = waiting;
    }
    let _ = app.run_on_main_thread(apply_phase);
}

pub fn set_low_memory(app: &AppHandle, short: Option<&'static str>) {
    {
        let mut st = state().lock_or_recover();
        st.low_memory = short;
        st.low_memory_news = short.is_some();
        st.low_memory_until = None;
    }
    say_low_memory_news(app);
    let _ = app.run_on_main_thread(apply_phase);
}

/// Starts the moment in which a recording shows news about memory.
fn say_low_memory_news(app: &AppHandle) {
    {
        let mut st = state().lock_or_recover();
        if !st.low_memory_news || st.phase != "recording" {
            return;
        }
        st.low_memory_news = false;
        st.low_memory_until = Some(Instant::now() + LOW_MEMORY_FOR);
    }
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(LOW_MEMORY_FOR);
        let _ = app.run_on_main_thread(apply_phase);
    });
}

/// Says "Switched mic" in place of the waveform for a moment.
pub fn mic_switched(app: &AppHandle) {
    state().lock_or_recover().mic_switched_until = Some(Instant::now() + MIC_SWITCHED_FOR);
    let _ = app.run_on_main_thread(apply_phase);
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(MIC_SWITCHED_FOR);
        let _ = app.run_on_main_thread(apply_phase);
    });
}

/// Feed one microphone level (0..1, about 20 per second) into the waveform.
pub fn push_level(app: &AppHandle, level: f32) {
    {
        let mut st = state().lock_or_recover();
        if st.phase != "recording" {
            return;
        }
        // New samples enter at the centre and travel outwards.
        let prev = st.levels;
        let mid = BAR_COUNT / 2;
        let mut next = prev;
        for i in 0..BAR_COUNT {
            next[i] = if i == mid {
                let target = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
                let alpha = if target > prev[mid] { ATTACK } else { DECAY };
                prev[mid] + alpha * (target - prev[mid])
            } else if i < mid {
                prev[i + 1]
            } else {
                prev[i - 1]
            };
        }
        st.levels = next;
    }
    let _ = app.run_on_main_thread(refresh_live);
}

unsafe fn class(name: &str) -> &'static AnyClass {
    let c = std::ffi::CString::new(name).unwrap();
    AnyClass::get(&c).unwrap_or_else(|| panic!("missing class {name}"))
}

unsafe fn obj(ptr: usize) -> &'static AnyObject {
    &*(ptr as *const AnyObject)
}

unsafe fn rgba(r: f64, g: f64, b: f64, a: f64) -> *mut AnyObject {
    msg_send![class("NSColor"), colorWithSRGBRed: r, green: g, blue: b, alpha: a]
}

unsafe fn cg(color: *mut AnyObject) -> *mut AnyObject {
    msg_send![color, CGColor]
}

unsafe fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

unsafe fn new_view(cls: &str, frame: NSRect) -> *mut AnyObject {
    let v: *mut AnyObject = msg_send![class(cls), alloc];
    msg_send![v, initWithFrame: frame]
}

unsafe fn new_label(frame: NSRect, font: *mut AnyObject, color: *mut AnyObject, align: i64) -> *mut AnyObject {
    let tf = new_view("NSTextField", frame);
    let _: () = msg_send![tf, setEditable: false];
    let _: () = msg_send![tf, setSelectable: false];
    let _: () = msg_send![tf, setBordered: false];
    let _: () = msg_send![tf, setDrawsBackground: false];
    let _: () = msg_send![tf, setAlignment: align];
    let _: () = msg_send![tf, setFont: font];
    let _: () = msg_send![tf, setTextColor: color];
    let cell: *mut AnyObject = msg_send![tf, cell];
    let _: () = msg_send![cell, setLineBreakMode: 4_i64]; // truncate tail
    tf
}

unsafe fn set_hidden(ptr: usize, hidden: bool) {
    let _: () = msg_send![obj(ptr), setHidden: hidden];
}

unsafe fn set_text(ptr: usize, text: &str) {
    let s = NSString::from_str(text);
    let _: () = msg_send![obj(ptr), setStringValue: &*s];
}

unsafe fn set_symbol(ptr: usize, name: &str, color: *mut AnyObject) {
    let n = NSString::from_str(name);
    let img: *mut AnyObject = msg_send![
        class("NSImage"),
        imageWithSystemSymbolName: &*n,
        accessibilityDescription: std::ptr::null::<AnyObject>()
    ];
    if img.is_null() {
        return;
    }
    let cfg: *mut AnyObject = msg_send![
        class("NSImageSymbolConfiguration"),
        configurationWithPointSize: 14.0_f64,
        weight: 0.3_f64
    ];
    let img: *mut AnyObject = msg_send![img, imageWithSymbolConfiguration: cfg];
    let _: () = msg_send![obj(ptr), setImage: img];
    let _: () = msg_send![obj(ptr), setContentTintColor: color];
}

fn create_panel() {
    if UI.get().is_some() {
        return;
    }
    unsafe {
        // Frosted capsule (HUD material) with a dark tint and a hairline edge.
        let effect = new_view("NSVisualEffectView", rect(0.0, 0.0, W, H));
        let _: () = msg_send![effect, setMaterial: 13_i64]; // HUDWindow
        let _: () = msg_send![effect, setBlendingMode: 0_i64]; // behind window
        let _: () = msg_send![effect, setState: 1_i64]; // active
        let _: () = msg_send![effect, setWantsLayer: true];
        let layer: *mut AnyObject = msg_send![effect, layer];
        let _: () = msg_send![layer, setCornerRadius: H / 2.0];
        let _: () = msg_send![layer, setMasksToBounds: true];
        let _: () = msg_send![layer, setBorderWidth: 0.5_f64];
        let _: () = msg_send![layer, setBorderColor: cg(rgba(1.0, 1.0, 1.0, 0.14))];

        let tint = new_view("NSView", rect(0.0, 0.0, W, H));
        let _: () = msg_send![tint, setWantsLayer: true];
        let tl: *mut AnyObject = msg_send![tint, layer];
        let _: () = msg_send![tl, setBackgroundColor: cg(rgba(0.04, 0.035, 0.03, 0.55))];
        let _: () = msg_send![effect, addSubview: tint];

        // Leading slot: recording dot (a layer), spinner, or SF Symbol.
        let lead = new_view("NSView", rect(LEAD_X, (H - 16.0) / 2.0, 16.0, 16.0));
        let _: () = msg_send![lead, setWantsLayer: true];
        let _: () = msg_send![effect, addSubview: lead];
        let lead_layer: *mut AnyObject = msg_send![lead, layer];
        let dot: *mut AnyObject = msg_send![class("CALayer"), layer];
        let _: *mut AnyObject = msg_send![dot, retain];
        let _: () = msg_send![dot, setFrame: rect(4.0, 4.0, 8.0, 8.0)];
        let _: () = msg_send![dot, setCornerRadius: 4.0_f64];
        let _: () = msg_send![dot, setBackgroundColor: cg(rgba(1.0, 0.27, 0.23, 1.0))];
        let _: () = msg_send![lead_layer, addSublayer: dot];

        let spinner = new_view("NSProgressIndicator", rect(LEAD_X, (H - 16.0) / 2.0, 16.0, 16.0));
        let _: () = msg_send![spinner, setStyle: 1_u64]; // spinning
        let _: () = msg_send![spinner, setControlSize: 1_u64]; // small
        let _: () = msg_send![spinner, setDisplayedWhenStopped: false];
        let _: () = msg_send![effect, addSubview: spinner];

        let icon = new_view("NSImageView", rect(LEAD_X - 1.0, (H - 18.0) / 2.0, 18.0, 18.0));
        let _: () = msg_send![icon, setImageScaling: 3_u64]; // proportionally up or down
        let _: () = msg_send![effect, addSubview: icon];

        // Body: the waveform while live, a label otherwise.
        let box_w = BAR_COUNT as f64 * BAR_W + (BAR_COUNT - 1) as f64 * BAR_GAP;
        let bar_box = new_view("NSView", rect(BODY_X, 0.0, box_w, H));
        let _: () = msg_send![bar_box, setWantsLayer: true];
        let _: () = msg_send![effect, addSubview: bar_box];
        let box_layer: *mut AnyObject = msg_send![bar_box, layer];
        let mut bars = [0usize; BAR_COUNT];
        for (i, slot) in bars.iter_mut().enumerate() {
            let bar: *mut AnyObject = msg_send![class("CALayer"), layer];
            let _: *mut AnyObject = msg_send![bar, retain];
            let x = i as f64 * (BAR_W + BAR_GAP);
            let _: () = msg_send![bar, setFrame: rect(x, (H - BAR_MIN) / 2.0, BAR_W, BAR_MIN)];
            let _: () = msg_send![bar, setCornerRadius: BAR_W / 2.0];
            let _: () = msg_send![bar, setBackgroundColor: cg(rgba(1.0, 1.0, 1.0, 0.9))];
            let _: () = msg_send![box_layer, addSublayer: bar];
            *slot = bar as usize;
        }

        let body_font: *mut AnyObject = msg_send![class("NSFont"), systemFontOfSize: BODY_FONT_SIZE, weight: 0.23_f64];
        let label = new_label(
            rect(BODY_X - 2.0, (H - 18.0) / 2.0, BODY_LABEL_W, 18.0),
            body_font,
            rgba(1.0, 1.0, 1.0, 0.92),
            0, // left
        );
        let _: () = msg_send![effect, addSubview: label];

        let time_font: *mut AnyObject =
            msg_send![class("NSFont"), monospacedDigitSystemFontOfSize: 12.0_f64, weight: 0.23_f64];
        let time = new_label(
            rect(W - TIME_W - 14.0, (H - 17.0) / 2.0, TIME_W, 17.0),
            time_font,
            rgba(1.0, 1.0, 1.0, 0.62),
            1, // right
        );
        let _: () = msg_send![effect, addSubview: time];

        let small_font: *mut AnyObject = msg_send![class("NSFont"), systemFontOfSize: 9.0_f64];
        let profile = new_label(
            rect(BODY_X, 1.0, W - BODY_X - 14.0, 12.0),
            small_font,
            rgba(1.0, 1.0, 1.0, 0.75),
            0,
        );
        let _: () = msg_send![effect, addSubview: profile];

        // Queue badge, between the waveform and the timer.
        let queue_x = BODY_X + box_w + 6.0;
        let queue_spinner = new_view("NSProgressIndicator", rect(queue_x, (H - 10.0) / 2.0, 10.0, 10.0));
        let _: () = msg_send![queue_spinner, setStyle: 1_u64]; // spinning
        let _: () = msg_send![queue_spinner, setControlSize: 2_u64]; // mini
        let _: () = msg_send![queue_spinner, setDisplayedWhenStopped: false];
        let _: () = msg_send![effect, addSubview: queue_spinner];
        let queue_font: *mut AnyObject =
            msg_send![class("NSFont"), monospacedDigitSystemFontOfSize: 11.0_f64, weight: 0.23_f64];
        let queue_label = new_label(
            rect(queue_x + 12.0, (H - 15.0) / 2.0, 16.0, 15.0),
            queue_font,
            rgba(1.0, 1.0, 1.0, 0.62),
            0,
        );
        let _: () = msg_send![queue_label, setHidden: true];
        let _: () = msg_send![effect, addSubview: queue_label];
        let _ = UI.set(Ui {
            effect: effect as usize,
            dot: dot as usize,
            spinner: spinner as usize,
            icon: icon as usize,
            label: label as usize,
            profile: profile as usize,
            time: time as usize,
            bar_box: bar_box as usize,
            bars,
            queue_spinner: queue_spinner as usize,
            queue_label: queue_label as usize,
        });
        replace_panel();
    }
}

// NSScreen.mainScreen can belong to Taurscribe rather than the paste target.
// AX uses Quartz coordinates, while AppKit uses a bottom-left origin.
unsafe fn destination_screen_frame() -> NSRect {
    let screens: *mut AnyObject = msg_send![class("NSScreen"), screens];
    let count: usize = msg_send![screens, count];
    if count == 0 {
        return rect(0.0, 0.0, 1440.0, 900.0);
    }
    let primary: *mut AnyObject = msg_send![screens, objectAtIndex: 0_usize];
    let primary_frame: NSRect = msg_send![primary, frame];
    let target = crate::dictation::context::focused_window_bounds()
        .map(|(x, y, w, h)| rect(x, primary_frame.origin.y + primary_frame.size.height - y - h, w, h));
    let mouse: NSPoint = msg_send![class("NSEvent"), mouseLocation];
    let mut frames = Vec::with_capacity(count);
    for i in 0..count {
        let screen: *mut AnyObject = msg_send![screens, objectAtIndex: i];
        let frame: NSRect = msg_send![screen, frame];
        frames.push(frame);
    }
    let bounds: Vec<_> = frames
        .iter()
        .map(|f| (f.origin.x, f.origin.y, f.size.width, f.size.height))
        .collect();
    let target = target.map(|f| (f.origin.x, f.origin.y, f.size.width, f.size.height));
    frames[super::destination_screen(&bounds, target, (mouse.x, mouse.y))]
}

fn show_panel() {
    let Some(current) = panel() else {
        log::warn!("[OVERLAY] show: the panel was never created");
        return;
    };
    unsafe {
        let frame = destination_screen_frame();
        let x = frame.origin.x + (frame.size.width - W) / 2.0;
        let y = frame.origin.y + BOTTOM_OFFSET;
        let visible: bool = msg_send![current, isVisible];
        let alpha: f64 = msg_send![current, alphaValue];
        if !visible || alpha < 0.01 {
            // A new window for each dictation, made while the Space you're
            // on is in front (see `replace_panel`).
            replace_panel();
            let Some(panel) = panel() else { return };
            // Rise in from slightly below while fading in.
            let _: () = msg_send![panel, setFrame: rect(x, y - 8.0, W, H), display: false];
            let _: () = msg_send![panel, setAlphaValue: 0.0_f64];
            let _: () = msg_send![panel, orderFrontRegardless];
            let _: () = msg_send![class("NSAnimationContext"), beginGrouping];
            let ctx: *mut AnyObject = msg_send![class("NSAnimationContext"), currentContext];
            let _: () = msg_send![ctx, setDuration: 0.22_f64];
            let animator: *mut AnyObject = msg_send![panel, animator];
            let _: () = msg_send![animator, setFrame: rect(x, y, W, H), display: true];
            let _: () = msg_send![animator, setAlphaValue: 1.0_f64];
            let _: () = msg_send![class("NSAnimationContext"), endGrouping];
        } else {
            let _: () = msg_send![current, setFrame: rect(x, y, W, H), display: true];
            let _: () = msg_send![current, setAlphaValue: 1.0_f64];
            let _: () = msg_send![current, orderFrontRegardless];
        }
    }
    apply_phase();
}

fn fade_out() {
    let Some(ui) = UI.get() else { return };
    unsafe {
        let _: () = msg_send![class("NSAnimationContext"), beginGrouping];
        let ctx: *mut AnyObject = msg_send![class("NSAnimationContext"), currentContext];
        let _: () = msg_send![ctx, setDuration: 0.18_f64];
        if let Some(panel) = panel() {
            let animator: *mut AnyObject = msg_send![panel, animator];
            let _: () = msg_send![animator, setAlphaValue: 0.0_f64];
        }
        let _: () = msg_send![class("NSAnimationContext"), endGrouping];
        let _: () = msg_send![obj(ui.spinner), stopAnimation: std::ptr::null::<AnyObject>()];
        let _: () = msg_send![obj(ui.queue_spinner), stopAnimation: std::ptr::null::<AnyObject>()];
    }
}

fn order_out() {
    let Some(ui) = UI.get() else { return };
    unsafe {
        if let Some(panel) = panel() {
            let _: () = msg_send![panel, orderOut: std::ptr::null::<AnyObject>()];
        }
        // Start blank next time: the panel fades in as soon as a dictation
        // starts, before its state arrives, and showed the last one's check.
        for view in [
            ui.dot,
            ui.icon,
            ui.label,
            ui.profile,
            ui.time,
            ui.bar_box,
            ui.queue_label,
        ] {
            set_hidden(view, true);
        }
    }
}

fn elapsed(st: &State) -> Duration {
    let pause = st.pause_started.map(|p| p.elapsed()).unwrap_or_default();
    st.started.elapsed().saturating_sub(st.paused_total + pause)
}

fn format_elapsed(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

/// The paste-failed wording (as the web overlay, OverlayApp.tsx) is too
/// wide for the body label at 13 pt: that phase uses 12 pt and the room
/// the hidden timer leaves (fits with a few points to spare, measured).
const BODY_FONT_SIZE: f64 = 13.0;
const COMPACT_FONT_SIZE: f64 = 12.0;
const BODY_LABEL_W: f64 = W - BODY_X - 14.0;
const WIDE_LABEL_W: f64 = W - BODY_X - 4.0;
const PASTE_FAILED_LABEL: &str = "Not pasted · see Taurscribe";

/// Font size and width of the body label for `phase`, or for a memory notice.
fn label_fit(phase: &str, notice: bool) -> (f64, f64) {
    if notice || matches!(phase, "paste_failed" | "transcription_failed") {
        (COMPACT_FONT_SIZE, WIDE_LABEL_W)
    } else {
        (BODY_FONT_SIZE, BODY_LABEL_W)
    }
}

type Rgb = (f64, f64, f64);
/// A phase's label and optional glyph (SF Symbol name and colour).
type PhaseLook = (&'static str, Option<(&'static str, Rgb)>);

/// Label, leading glyph (SF Symbol name and colour) for non-live phases.
/// As the web overlay's (OverlayApp.tsx).
fn mic_silence_label(silence: super::MicSilence) -> &'static str {
    use super::MicSilence::*;
    match silence {
        Connecting => "Connecting mic…",
        NoSound => "No sound from mic",
        Asking => "Allow the mic",
        NotAllowed => "Mic not allowed",
        Reopen => "Reopen Taurscribe",
    }
}
const MIC_SWITCHED_LABEL: &str = "Switched mic";
const MIC_SWITCHED_FOR: Duration = Duration::from_millis(1500);
/// As the web overlay's (OverlayApp.tsx).
const LOW_MEMORY_FOR: Duration = Duration::from_millis(2500);
fn low_memory_label(short: &str) -> &'static str {
    match short {
        "graphics" => "Low VRAM · slower",
        "memory_smaller" => "Low memory · small model",
        "graphics_smaller" => "Low VRAM · small model",
        "full" => "Memory full · close apps",
        "returned" => "Back to your model",
        _ => "Low memory · slower",
    }
}
/// Replaces "Pasted" once the paste has put the user's clipboard back.
const CLIPBOARD_RESTORED_LABEL: &str = "Clipboard restored";

fn phase_look(phase: &str) -> Option<PhaseLook> {
    const GREEN: (f64, f64, f64) = (0.25, 0.83, 0.55);
    const AMBER: (f64, f64, f64) = (1.0, 0.72, 0.3);
    const GREY: (f64, f64, f64) = (0.62, 0.62, 0.64);
    Some(match phase {
        "transcribing" => ("Transcribing…", None),
        "correcting" => ("Polishing…", None),
        "model_loading" => ("Loading model…", None),
        "done" => ("Pasted", Some(("checkmark.circle.fill", GREEN))),
        "cancelled" => ("Discarded", Some(("xmark.circle.fill", GREY))),
        "too_short" => ("Too short", Some(("exclamationmark.circle.fill", AMBER))),
        "nothing_heard" => ("Nothing heard", Some(("waveform.slash", AMBER))),
        "transcription_failed" => ("Failed · audio saved", Some(("exclamationmark.circle.fill", AMBER))),
        "paste_failed" => (PASTE_FAILED_LABEL, Some(("exclamationmark.circle.fill", AMBER))),
        "no_model" => ("No model loaded", Some(("exclamationmark.circle.fill", AMBER))),
        "start_failed" => ("Couldn't start", Some(("exclamationmark.circle.fill", AMBER))),
        _ => return None,
    })
}

fn apply_phase() {
    let Some(ui) = UI.get() else { return };
    let (phase, profile, queued, waiting, mic_waiting, mic_switched, clipboard_restored, low_memory, low_memory_new) = {
        let st = state().lock_or_recover();
        (
            st.phase.clone(),
            st.profile.clone(),
            st.queued,
            st.waiting,
            st.mic_waiting,
            st.mic_switched_until.is_some_and(|until| Instant::now() < until),
            st.clipboard_restored,
            st.low_memory,
            st.low_memory_until.is_some_and(|until| Instant::now() < until),
        )
    };
    if phase.is_empty() || phase == "hidden" {
        return;
    }
    let live = phase == "recording" || phase == "paused";
    let silence = mic_waiting.filter(|_| phase == "recording" && !mic_switched);
    let connecting = silence.is_some();
    let low_label = low_memory
        .filter(|notice| match phase.as_str() {
            "recording" => low_memory_new && !connecting && !mic_switched,
            "transcribing" | "model_loading" => *notice != "returned",
            "transcription_failed" | "no_model" | "start_failed" => *notice == "full",
            _ => false,
        })
        .map(low_memory_label);
    unsafe {
        let dot = obj(ui.dot);
        let _: () = msg_send![class("CATransaction"), begin];
        let _: () = msg_send![class("CATransaction"), setDisableActions: true];
        let _: () = msg_send![dot, setHidden: phase != "recording" || connecting];
        let _: () = msg_send![class("CATransaction"), commit];
        let key = NSString::from_str("pulse");
        if phase == "recording" {
            let path = NSString::from_str("opacity");
            let anim: *mut AnyObject = msg_send![class("CABasicAnimation"), animationWithKeyPath: &*path];
            let from: *mut AnyObject = msg_send![class("NSNumber"), numberWithDouble: 0.4_f64];
            let to: *mut AnyObject = msg_send![class("NSNumber"), numberWithDouble: 1.0_f64];
            let _: () = msg_send![anim, setFromValue: from];
            let _: () = msg_send![anim, setToValue: to];
            let _: () = msg_send![anim, setDuration: 0.85_f64];
            let _: () = msg_send![anim, setAutoreverses: true];
            let _: () = msg_send![anim, setRepeatCount: f32::INFINITY];
            let ease = NSString::from_str("easeInEaseOut");
            let tf: *mut AnyObject = msg_send![class("CAMediaTimingFunction"), functionWithName: &*ease];
            let _: () = msg_send![anim, setTimingFunction: tf];
            let _: () = msg_send![dot, addAnimation: anim, forKey: &*key];
        } else {
            let _: () = msg_send![dot, removeAnimationForKey: &*key];
        }

        set_text(ui.profile, profile.as_deref().unwrap_or(""));
        set_hidden(ui.profile, profile.is_none());
        set_hidden(
            ui.bar_box,
            !live || connecting || (phase == "recording" && (mic_switched || low_label.is_some())),
        );
        // The timer shows only while recording: "Pasted" carries no latency.
        // A memory notice needs its room, and the queue's, for a moment.
        let notice = low_label.is_some();
        set_hidden(ui.time, !live || notice);
        let (size, width) = label_fit(&phase, notice);
        let font: *mut AnyObject = msg_send![class("NSFont"), systemFontOfSize: size, weight: 0.23_f64];
        let label = obj(ui.label);
        let _: () = msg_send![label, setFont: font];
        let _: () = msg_send![label, setFrame: rect(BODY_X - 2.0, (H - 18.0) / 2.0, width, 18.0)];

        // While the next clip records, earlier ones show their count, with
        // a spinner while any is still transcribing (the rest only wait to
        // paste); once it stops, the label counts all.
        let show_queue = live && queued > 0 && !notice;
        set_hidden(ui.queue_label, !show_queue);
        set_text(ui.queue_label, &queued.to_string());
        let queue_spinner = obj(ui.queue_spinner);
        if show_queue && waiting < queued {
            let _: () = msg_send![queue_spinner, startAnimation: std::ptr::null::<AnyObject>()];
        } else {
            let _: () = msg_send![queue_spinner, stopAnimation: std::ptr::null::<AnyObject>()];
        }

        // The spinner takes the dot's place while the mic connects.
        let processing = silence == Some(super::MicSilence::Connecting)
            || matches!(phase.as_str(), "transcribing" | "correcting" | "model_loading");
        let spinner = obj(ui.spinner);
        if processing {
            let _: () = msg_send![spinner, startAnimation: std::ptr::null::<AnyObject>()];
        } else {
            let _: () = msg_send![spinner, stopAnimation: std::ptr::null::<AnyObject>()];
        }

        if phase == "paused" {
            set_symbol(ui.icon, "pause.fill", rgba(1.0, 0.72, 0.3, 1.0));
            set_hidden(ui.icon, false);
            set_hidden(ui.label, true);
        } else if let Some(silence) = silence {
            // No glyph while the spinner is in its place.
            if silence != super::MicSilence::Connecting {
                set_symbol(ui.icon, "exclamationmark.circle.fill", rgba(1.0, 0.72, 0.3, 1.0));
            }
            set_hidden(ui.icon, silence == super::MicSilence::Connecting);
            set_text(ui.label, mic_silence_label(silence));
            set_hidden(ui.label, false);
        } else if phase == "recording" && mic_switched {
            set_hidden(ui.icon, true);
            set_text(ui.label, MIC_SWITCHED_LABEL);
            set_hidden(ui.label, false);
        } else if let (true, Some(text)) = (live, low_label) {
            set_hidden(ui.icon, true);
            set_text(ui.label, text);
            set_hidden(ui.label, false);
        } else if live {
            set_hidden(ui.icon, true);
            set_hidden(ui.label, true);
        } else if let Some((text, glyph)) = phase_look(&phase) {
            if let Some(text) = low_label {
                set_text(ui.label, text);
            } else if phase == "transcribing" && queued > 0 {
                set_text(ui.label, &format!("Transcribing {} clips…", queued + 1));
            } else if phase == "done" && clipboard_restored {
                set_text(ui.label, CLIPBOARD_RESTORED_LABEL);
            } else {
                set_text(ui.label, text);
            }
            set_hidden(ui.label, false);
            match glyph {
                Some((name, (r, g, b))) => {
                    set_symbol(ui.icon, name, rgba(r, g, b, 1.0));
                    set_hidden(ui.icon, false);
                }
                None => set_hidden(ui.icon, true),
            }
        }
    }
    if live {
        LAST_TIME_SECS.store(usize::MAX, Ordering::Relaxed);
        refresh_live();
    }
}

/// Redraw the bars and the timer. Bars ease between levels over one frame
/// interval so the motion reads as continuous.
fn refresh_live() {
    let Some(ui) = UI.get() else { return };
    let (levels, elapsed, phase) = {
        let st = state().lock_or_recover();
        (st.levels, elapsed(&st), st.phase.clone())
    };
    let paused = phase == "paused";
    unsafe {
        let _: () = msg_send![class("CATransaction"), begin];
        let _: () = msg_send![class("CATransaction"), setAnimationDuration: 0.09_f64];
        for (i, &bar) in ui.bars.iter().enumerate() {
            let level = if paused { 0.0 } else { levels[i] as f64 };
            let h = BAR_MIN + (BAR_MAX - BAR_MIN) * level;
            let x = i as f64 * (BAR_W + BAR_GAP);
            let layer = obj(bar);
            let _: () = msg_send![layer, setFrame: rect(x, (H - h) / 2.0, BAR_W, h)];
            let _: () = msg_send![layer, setOpacity: if paused { 0.3_f32 } else { 0.55 + 0.45 * level as f32 }];
        }
        let _: () = msg_send![class("CATransaction"), commit];

        let secs = elapsed.as_secs() as usize;
        if LAST_TIME_SECS.swap(secs, Ordering::Relaxed) != secs {
            set_text(ui.time, &format_elapsed(elapsed));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{format_elapsed, label_fit, phase_look, H, W};
    use std::time::Duration;

    #[test]
    fn the_capsule_stays_212_by_40() {
        assert_eq!((W, H), (212.0, 40.0));
    }

    #[test]
    fn the_timer_keeps_its_format() {
        // The paste latency is no longer shown ("Pasted" only, as the web overlay).
        assert_eq!(format_elapsed(Duration::from_secs(0)), "0:00");
        assert_eq!(format_elapsed(Duration::from_secs(65)), "1:05");
    }

    /// Every finished phase's label fits its label at the font it is drawn
    /// in, measured with AppKit (NSTextField adds about 2 pt a side).
    #[test]
    fn finished_labels_fit_the_capsule() {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;
        use objc2_foundation::{NSSize, NSString};
        objc2::rc::autoreleasepool(|_| unsafe {
            let attribute = NSString::from_str("NSFont");
            for phase in [
                "done",
                "cancelled",
                "too_short",
                "nothing_heard",
                "transcription_failed",
                "paste_failed",
                "no_model",
                "start_failed",
            ] {
                let text = phase_look(phase).unwrap().0;
                let (size, width) = label_fit(phase, false);
                let font: *mut AnyObject = msg_send![super::class("NSFont"), systemFontOfSize: size, weight: 0.23_f64];
                let attrs: *mut AnyObject =
                    msg_send![super::class("NSDictionary"), dictionaryWithObject: font, forKey: &*attribute];
                let string = NSString::from_str(text);
                let measured: NSSize = msg_send![&*string, sizeWithAttributes: attrs];
                assert!(
                    measured.width + 4.0 <= width,
                    "{phase}: '{text}' is {:.1} pt in a {width} pt label",
                    measured.width
                );
            }
        });
    }

    #[test]
    fn memory_notices_fit_the_capsule() {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;
        use objc2_foundation::{NSSize, NSString};
        objc2::rc::autoreleasepool(|_| unsafe {
            let attribute = NSString::from_str("NSFont");
            let (size, width) = label_fit("recording", true);
            let font: *mut AnyObject = msg_send![super::class("NSFont"), systemFontOfSize: size, weight: 0.23_f64];
            let attrs: *mut AnyObject =
                msg_send![super::class("NSDictionary"), dictionaryWithObject: font, forKey: &*attribute];
            for notice in [
                "memory",
                "graphics",
                "memory_smaller",
                "graphics_smaller",
                "full",
                "returned",
            ] {
                let text = super::low_memory_label(notice);
                let measured: NSSize = msg_send![&*NSString::from_str(text), sizeWithAttributes: attrs];
                assert!(
                    measured.width + 4.0 <= width,
                    "{notice}: '{text}' is {:.1} pt in a {width} pt label",
                    measured.width
                );
            }
        });
    }

    #[test]
    fn finished_phases_name_paste_miss_and_failure() {
        assert_eq!(phase_look("done").unwrap().0, "Pasted");
        assert_eq!(phase_look("nothing_heard").unwrap().0, "Nothing heard");
        assert_eq!(phase_look("paste_failed").unwrap().0, "Not pasted · see Taurscribe");
        assert_eq!(phase_look("start_failed").unwrap().0, "Couldn't start");
        assert_eq!(phase_look("cancelled").unwrap().0, "Discarded");
        assert!(phase_look("recording").is_none());
        assert!(phase_look("paused").is_none());
    }
}
