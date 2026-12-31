/// Platform-aware overlay module.
///
/// macOS  → native non-activating NSPanel (objc2): a frosted capsule with a live
///          waveform, timer and status glyphs. It floats at the status window
///          level so it shows over fullscreen app Spaces.
///
/// Windows → Tauri WebView window "overlay" + emitted "overlay-state" events.
/// Linux    → no overlay window.
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

#[cfg(target_os = "macos")]
mod mac;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use mac::next_generation;

mod windows;

#[cfg(target_os = "windows")]
pub use windows::WEBVIEW2_BROWSER_ARGS;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverlayStatePayload {
    pub phase: String,
    pub text: Option<String>,
    pub ms: Option<u64>,
    pub engine: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    /// Earlier dictations not yet pasted behind this one.
    #[serde(default)]
    pub queued: Option<u32>,
    /// Of `queued`, those already transcribed and only waiting to paste.
    #[serde(default)]
    pub waiting: Option<u32>,
    /// The user's replacements and vocabulary terms a pasted dictation used.
    #[serde(default)]
    pub words: Option<Vec<String>>,
    /// The paste has put the user's previous clipboard back.
    #[serde(default)]
    pub clipboard_restored: Option<bool>,
}

/// The last paste put the user's clipboard back. Kept until the next
/// dictation starts, so a "done" that arrives after the restore shows it too.
static CLIPBOARD_RESTORED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Called once a paste has put the user's previous clipboard back: the
/// "Pasted" overlay changes to "Clipboard restored".
pub fn clipboard_restored(app: &AppHandle) {
    CLIPBOARD_RESTORED.store(true, std::sync::atomic::Ordering::SeqCst);
    let done = current_state().filter(|state| state.phase == "done");
    if let Some(state) = done {
        set_state(app, state);
    }
}

// Events can precede WebView readiness; the listener hydrates this snapshot after registering.
static LAST_STATE: std::sync::Mutex<Option<OverlayStatePayload>> = std::sync::Mutex::new(None);
pub fn current_state() -> Option<OverlayStatePayload> {
    LAST_STATE.lock().ok().and_then(|state| state.clone())
}

/// AppKit-space bounds; prefer the largest part of the focused window even
/// when the pointer is parked on another screen.
#[cfg(any(target_os = "macos", test))]
fn destination_screen(
    screens: &[(f64, f64, f64, f64)],
    window: Option<(f64, f64, f64, f64)>,
    mouse: (f64, f64),
) -> usize {
    let mut selected = 0;
    let mut best = -1.0_f64;
    for (i, &(x, y, w, h)) in screens.iter().enumerate() {
        let score = if let Some((wx, wy, ww, wh)) = window {
            ((wx + ww).min(x + w) - wx.max(x)).max(0.0) * ((wy + wh).min(y + h) - wy.max(y)).max(0.0)
        } else if mouse.0 >= x && mouse.0 < x + w && mouse.1 >= y && mouse.1 < y + h {
            1.0
        } else {
            0.0
        };
        if score > best {
            selected = i;
            best = score;
        }
    }
    selected
}

/// Initialise the native overlay. Call once from `setup` on every platform.
/// Windows creates its non-activating WebView; Linux has no overlay.
pub fn init(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    mac::init(app);
    #[cfg(target_os = "windows")]
    windows::webview::init(app);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = app; // suppress unused-variable warning
}

/// Show the overlay and position it at the bottom-centre of the active screen.
pub fn show(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    mac::show(app);
    #[cfg(target_os = "windows")]
    windows::webview::show(app);
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let _ = app;
}

/// Hide the overlay.
pub fn hide(app: &AppHandle) {
    if let Ok(mut current) = LAST_STATE.lock() {
        *current = None;
    }
    #[cfg(target_os = "macos")]
    mac::hide(app);
    #[cfg(target_os = "windows")]
    windows::webview::hide(app);
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let _ = app;
}

/// Update the overlay state (phase + optional latency).
/// macOS   → updates NSTextField and egui context directly.
/// Windows → emits "overlay-state" to the "overlay" WebView window.
/// Linux   → no-op.
pub fn set_state(app: &AppHandle, mut payload: OverlayStatePayload) {
    use std::sync::atomic::Ordering;
    match payload.phase.as_str() {
        "done" => payload.clipboard_restored = Some(CLIPBOARD_RESTORED.load(Ordering::SeqCst)),
        "recording" | "paused" | "transcribing" | "correcting" => {
            CLIPBOARD_RESTORED.store(false, Ordering::SeqCst);
            payload.clipboard_restored = None;
        }
        _ => {}
    }
    if let Ok(mut current) = LAST_STATE.lock() {
        *current = Some(payload.clone());
    }
    #[cfg(target_os = "macos")]
    mac::set_state(app, payload);
    #[cfg(target_os = "windows")]
    windows::webview::set_state(app, payload);
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let _ = (app, payload);
}

/// Why the microphone is open but silent, shown in place of the waveform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MicSilence {
    /// Usually a Bluetooth headset switching into call mode.
    Connecting,
    /// Still nothing after a few seconds.
    NoSound,
    /// macOS is asking the user to allow the microphone.
    Asking,
    /// The user has the microphone switched off for Taurscribe.
    NotAllowed,
    /// The app's file was replaced while it ran (see own_file.rs).
    Reopen,
}

/// Says why the microphone is silent; None once it isn't.
pub fn set_mic_waiting(app: &AppHandle, silence: Option<MicSilence>) {
    let _ = app.emit(crate::app::events::MIC_WAITING, silence);
    #[cfg(target_os = "macos")]
    mac::set_mic_waiting(app, silence);
}

/// Says that the recording moved from a silent microphone to `to`.
pub fn mic_switched(app: &AppHandle, from: &str, to: &str) {
    let _ = app.emit(
        crate::app::events::MIC_SWITCHED,
        serde_json::json!({ "from": from, "to": to }),
    );
    #[cfg(target_os = "macos")]
    mac::mic_switched(app);
}

/// What the overlay says about memory (low_memory.rs `Notice`); None says nothing.
pub fn set_low_memory(app: &AppHandle, notice: Option<&'static str>) {
    let _ = app.emit(crate::app::events::LOW_MEMORY, notice);
    #[cfg(target_os = "macos")]
    mac::set_low_memory(app, notice);
}

/// Feed a microphone level (0..1) to the overlay waveform. The Windows WebView
/// listens to the "audio-level" event itself, so this only drives macOS.
pub fn push_level(app: &AppHandle, level: f32) {
    #[cfg(target_os = "macos")]
    mac::push_level(app, level);
    #[cfg(not(target_os = "macos"))]
    let _ = (app, level);
}

/// Dev builds only: when the file `$TMPDIR/taurscribe-overlay-demo` exists at
/// launch, cycle the overlay through every phase once (for design checks).
#[cfg(debug_assertions)]
pub fn debug_demo(app: &AppHandle) {
    let flag = std::env::temp_dir().join("taurscribe-overlay-demo");
    if !flag.exists() {
        return;
    }
    let _ = std::fs::remove_file(&flag);
    let app = app.clone();
    std::thread::spawn(move || {
        let step = |phase: &str, ms: Option<u64>, secs: u64| {
            set_state(
                &app,
                OverlayStatePayload {
                    phase: phase.into(),
                    text: None,
                    ms,
                    engine: None,
                    profile: None,
                    queued: (phase == "recording").then_some(1),
                    waiting: None,
                    words: None,
                    clipboard_restored: None,
                },
            );
            show(&app);
            if phase == "recording" {
                for i in 0..secs * 20 {
                    let t = i as f32 / 20.0;
                    let level = ((t * 3.1).sin().abs() * 0.7 + (t * 7.3).sin().abs() * 0.3).min(1.0);
                    push_level(&app, level);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            } else {
                std::thread::sleep(std::time::Duration::from_secs(secs));
            }
        };
        std::thread::sleep(std::time::Duration::from_secs(4));
        step("recording", None, 6);
        step("paused", None, 3);
        step("transcribing", None, 3);
        step("done", Some(820), 3);
        step("nothing_heard", None, 3);
        step("paste_failed", None, 3);
        hide(&app);
    });
}

#[cfg(test)]
mod monitor_tests {
    #[test]
    fn focused_paste_window_wins_over_a_pointer_on_another_monitor() {
        let screens = [(0.0, 0.0, 2560.0, 1600.0), (-1920.0, 0.0, 1920.0, 1080.0)];
        assert_eq!(
            super::destination_screen(&screens, Some((0.0, 0.0, 2560.0, 1600.0)), (-500.0, 500.0)),
            0
        );
        assert_eq!(
            super::destination_screen(&screens, Some((-1800.0, 100.0, 1600.0, 900.0)), (500.0, 500.0)),
            1
        );
        assert_eq!(super::destination_screen(&screens, None, (-500.0, 500.0)), 1);
        let vertical = [(0.0, 0.0, 2560.0, 1600.0), (0.0, 1600.0, 1920.0, 1080.0)];
        assert_eq!(
            super::destination_screen(&vertical, Some((100.0, 1700.0, 1500.0, 800.0)), (100.0, 100.0)),
            1
        );
    }
}
