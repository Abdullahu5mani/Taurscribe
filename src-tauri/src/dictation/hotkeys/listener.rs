use crate::app::lock::RecoverRw as _;
use crate::app::types::{HotkeyBinding, RecordingMode};
use rdev::{listen, Event, EventType, Key};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, RwLock,
};

const MAX_HOTKEY_KEYS: usize = 2;

/// What a key event asks the frontend to do.
#[derive(Debug, PartialEq)]
enum HotkeyAction {
    Start,
    Stop,
    Toggle,
}

/// Which combo keys are down, and what the combo already did.
struct BookmarkCombo {
    keys: std::collections::HashSet<Key>,
    fired: bool,
    /// As `ComboState::is_down`.
    is_down: fn(&str) -> Option<bool>,
}
impl Default for BookmarkCombo {
    fn default() -> Self {
        Self {
            keys: Default::default(),
            fired: false,
            is_down: if cfg!(test) { |_| None } else { key_physically_down },
        }
    }
}
impl BookmarkCombo {
    fn on_event(&mut self, event: &EventType, suppressed: bool) -> bool {
        match event {
            EventType::KeyPress(key) if !suppressed => {
                self.keys.insert(*key);
                // A missed release would leave the key "held", and the combo's
                // other keys alone would fire it: re-check the earlier keys.
                let is_down = self.is_down;
                self.keys.retain(|k| {
                    let code = if *k == Key::KeyB { Some("KeyB") } else { key_to_code(k) };
                    k == key || code.and_then(is_down) != Some(false)
                });
            }
            EventType::KeyRelease(key) => {
                self.keys.remove(key);
            }
            _ => {}
        }
        if suppressed {
            self.keys.clear();
            self.fired = false;
            return false;
        }
        let down = self.keys.contains(&Key::KeyB)
            && (self.keys.contains(&Key::ControlLeft) || self.keys.contains(&Key::ControlRight))
            && (self.keys.contains(&Key::ShiftLeft) || self.keys.contains(&Key::ShiftRight));
        let fire = down && !self.fired;
        self.fired = down;
        fire
    }
}

struct ComboState {
    held: Vec<&'static str>,
    /// Prevents keyboard auto-repeat from firing the action multiple times per physical press.
    triggered: bool,
    recording_active: bool,
    /// Asks the OS whether a key is really down (None: can't tell). Tests use
    /// their own, since their key events are not real keyboard state.
    is_down: fn(&str) -> Option<bool>,
}

impl Default for ComboState {
    fn default() -> Self {
        Self {
            held: Vec::new(),
            triggered: false,
            recording_active: false,
            is_down: if cfg!(test) { |_| None } else { key_physically_down },
        }
    }
}

/// Whether the key is physically down right now, asked of the OS. None where
/// the OS can't tell (Linux, CapsLock whose state is a toggle).
///
/// A key release the listener never sees (screen lock, a password field's
/// Secure Input, focus moving to a privileged window) would otherwise leave the
/// key "held" forever, and pressing the combo's other key alone would fire it.
#[cfg(target_os = "macos")]
fn key_physically_down(code: &str) -> Option<bool> {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGEventSourceKeyState(state_id: i32, key: u16) -> bool;
    }
    const HID_SYSTEM_STATE: i32 = 1;
    let keycode: u16 = match code {
        "ControlLeft" => 0x3B,
        "ControlRight" => 0x3E,
        "MetaLeft" => 0x37,
        "MetaRight" => 0x36,
        "ShiftLeft" => 0x38,
        "ShiftRight" => 0x3C,
        "AltLeft" => 0x3A,
        "AltRight" => 0x3D,
        "Tab" => 0x30,
        "Escape" => 0x35,
        "KeyB" => 0x0B,
        "F1" => 0x7A,
        "F2" => 0x78,
        "F3" => 0x63,
        "F4" => 0x76,
        "F5" => 0x60,
        "F6" => 0x61,
        "F7" => 0x62,
        "F8" => 0x64,
        "F9" => 0x65,
        "F10" => 0x6D,
        "F11" => 0x67,
        "F12" => 0x6F,
        _ => return None,
    };
    Some(unsafe { CGEventSourceKeyState(HID_SYSTEM_STATE, keycode) })
}

#[cfg(target_os = "windows")]
fn key_physically_down(code: &str) -> Option<bool> {
    extern "system" {
        fn GetAsyncKeyState(vkey: i32) -> i16;
    }
    let vk: i32 = match code {
        "ControlLeft" => 0xA2,
        "ControlRight" => 0xA3,
        "MetaLeft" => 0x5B,
        "MetaRight" => 0x5C,
        "ShiftLeft" => 0xA0,
        "ShiftRight" => 0xA1,
        "AltLeft" => 0xA4,
        "AltRight" => 0xA5,
        "Tab" => 0x09,
        "Escape" => 0x1B,
        "KeyB" => 0x42,
        f if f.starts_with('F') => match f[1..].parse::<i32>() {
            Ok(n @ 1..=12) => 0x6F + n,
            _ => return None,
        },
        _ => return None,
    };
    Some(unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 != 0)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn key_physically_down(_code: &str) -> Option<bool> {
    None
}

impl ComboState {
    fn on_event(&mut self, event: &EventType, config: &HotkeyBinding, suppressed: bool) -> Option<HotkeyAction> {
        if config.keys.len() != MAX_HOTKEY_KEYS {
            return None;
        }
        // A Mac says Caps Lock went down when its light turns on and up when it
        // turns off, one event for each whole tap. Taken as down and up, every
        // other tap did nothing and the key counted as held in between, so the
        // combo's other key alone fired the hotkey.
        if cfg!(target_os = "macos") {
            if let EventType::KeyPress(Key::CapsLock) | EventType::KeyRelease(Key::CapsLock) = event {
                let action = self.on_key_event(&EventType::KeyPress(Key::CapsLock), config, suppressed);
                self.held.retain(|k| *k != "CapsLock");
                self.triggered = false;
                return action;
            }
        }
        self.on_key_event(event, config, suppressed)
    }

    fn on_key_event(&mut self, event: &EventType, config: &HotkeyBinding, suppressed: bool) -> Option<HotkeyAction> {
        match event {
            // Settings suppresses the hotkey while it is open. Releases still
            // count: the hotkey opens Settings when no model is installed, so its
            // keys come up while suppressed, and a key left "held" would let the
            // other key alone fire the combo later.
            EventType::KeyPress(_) if suppressed => None,
            EventType::KeyPress(key) => {
                let code = key_to_code(key)?;
                if config.keys.iter().any(|k| k == code) && !self.held.contains(&code) {
                    self.held.push(code);
                }
                // Drop keys whose release was missed (screen lock, a password
                // field's Secure Input). The key of this event is trusted as is;
                // only earlier ones are re-checked.
                let is_down = self.is_down;
                let before = self.held.len();
                self.held.retain(|h| *h == code || is_down(h) != Some(false));
                if self.held.len() < before {
                    // A missed release is a release: without this the combo stays
                    // "triggered" (the next press does nothing) and a hold-to-talk
                    // recording runs on until the keys are pressed and let go again.
                    self.triggered = false;
                    if config.mode == RecordingMode::Hold && self.recording_active {
                        self.recording_active = false;
                        return Some(HotkeyAction::Stop);
                    }
                }
                let all_held = config.keys.iter().all(|k| self.held.iter().any(|h| k == h));
                if !all_held || self.triggered {
                    return None;
                }
                self.triggered = true;
                match config.mode {
                    RecordingMode::Hold if !self.recording_active => {
                        self.recording_active = true;
                        Some(HotkeyAction::Start)
                    }
                    RecordingMode::Hold => None,
                    // React resolves this against the actual recording lifecycle.
                    // A speculative native flag diverges after a failed start or
                    // when recording is stopped from the UI.
                    RecordingMode::Toggle => Some(HotkeyAction::Toggle),
                }
            }
            EventType::KeyRelease(key) => {
                let code = key_to_code(key)?;
                self.held.retain(|k| *k != code);
                if !config.keys.iter().any(|k| k == code) {
                    return None;
                }
                // Reset so the next physical key press can trigger the combo again.
                self.triggered = false;
                // Hold mode: releasing any combo key stops recording.
                // Toggle mode: key releases have no effect on recording state.
                if config.mode == RecordingMode::Hold && self.recording_active {
                    self.recording_active = false;
                    return Some(HotkeyAction::Stop);
                }
                None
            }
            _ => None,
        }
    }
}

/// Whether a key press drops the dictation into a recorded call: Escape, while
/// one is on, unless Escape is part of the hotkey.
fn cancels_dictation(event: &EventType, config: &HotkeyBinding, dictating: bool) -> bool {
    dictating && matches!(event, EventType::KeyPress(Key::Escape)) && !config.keys.iter().any(|key| key == "Escape")
}

/// Whether a hotkey event must be followed by a press of a key that does
/// nothing. Windows takes Alt (or the Windows key) pressed and let go with no
/// other key in between as "open the menu", and Ctrl counts as none: after a
/// dictation the window's menu had the keyboard, and Ctrl+V pasted nothing.
#[cfg(any(target_os = "windows", test))]
fn masks_menu_key(event: &EventType, config: &HotkeyBinding, combo_was_down: bool, combo_is_down: bool) -> bool {
    let opens_menu = |code: &str| matches!(code, "AltLeft" | "AltRight" | "MetaLeft" | "MetaRight");
    let (EventType::KeyPress(key) | EventType::KeyRelease(key)) = event else {
        return false;
    };
    let ours = key_to_code(key).is_some_and(|code| config.keys.iter().any(|k| k == code));
    ours && (combo_was_down || combo_is_down) && config.keys.iter().any(|k| opens_menu(k))
}

/// Clicks the do-nothing key once Windows has the menu key down; returns
/// whether it did. The listener hears a key before the window in front does,
/// so clicking straight away could land before Alt and not count as "in between".
///
/// Never while a remote desktop viewer is in front: it passes the key on, and
/// the computer at the other end may type something for it.
#[cfg(any(target_os = "windows", test))]
fn click_mask_after_menu_key(
    remote_viewer_in_front: impl Fn() -> bool,
    mut menu_key_is_down: impl FnMut() -> bool,
    mut wait_ms: impl FnMut(u64),
    click: impl FnOnce(),
) -> bool {
    const LIMIT_MS: u32 = 50;
    for _ in 0..LIMIT_MS {
        if menu_key_is_down() {
            // A held key repeats: let the repeat we were called for through too.
            wait_ms(5);
            if remote_viewer_in_front() {
                return false;
            }
            click();
            return true;
        }
        wait_ms(1);
    }
    false // Already let go: too late to help.
}

/// Presses and releases virtual key 0xE8, which no keyboard or program uses,
/// unless a remote desktop viewer is in front.
/// Off the listener's thread: Windows drops a keyboard hook that is slow.
#[cfg(target_os = "windows")]
fn press_mask_key() {
    use std::sync::{mpsc, LazyLock, Mutex};
    static PRESSER: LazyLock<Mutex<mpsc::Sender<()>>> = LazyLock::new(|| {
        let (tx, rx) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            use enigo::{Direction, Enigo, Key, Keyboard, Settings};
            let Ok(mut keyboard) = Enigo::new(&Settings::default()) else {
                log::warn!("[HOTKEY] No keyboard access: Alt may open the window's menu");
                return;
            };
            #[link(name = "user32")]
            extern "system" {
                fn GetAsyncKeyState(key: i32) -> i16;
            }
            // Left Alt, right Alt, left and right Windows key.
            let menu_key_is_down = || {
                [0xA4, 0xA5, 0x5B, 0x5C]
                    .iter()
                    .any(|k| unsafe { GetAsyncKeyState(*k) } < 0)
            };
            for () in rx {
                click_mask_after_menu_key(
                    crate::dictation::text_injection::remote_viewer_in_front,
                    menu_key_is_down,
                    |ms| std::thread::sleep(std::time::Duration::from_millis(ms)),
                    || {
                        let _ = keyboard.key(Key::Other(0xE8), Direction::Click);
                    },
                );
            }
        });
        Mutex::new(tx)
    });
    let _ = PRESSER.lock().unwrap_or_else(|e| e.into_inner()).send(());
}

/// Map an rdev Key to a stable string code matching browser KeyboardEvent.code names.
fn key_to_code(key: &Key) -> Option<&'static str> {
    match key {
        Key::ControlLeft => Some("ControlLeft"),
        Key::ControlRight => Some("ControlRight"),
        Key::MetaLeft => Some("MetaLeft"),
        Key::MetaRight => Some("MetaRight"),
        Key::ShiftLeft => Some("ShiftLeft"),
        Key::ShiftRight => Some("ShiftRight"),
        Key::Alt => Some("AltLeft"),
        Key::AltGr => Some("AltRight"),
        Key::CapsLock => Some("CapsLock"),
        Key::Tab => Some("Tab"),
        Key::Escape => Some("Escape"),
        Key::F1 => Some("F1"),
        Key::F2 => Some("F2"),
        Key::F3 => Some("F3"),
        Key::F4 => Some("F4"),
        Key::F5 => Some("F5"),
        Key::F6 => Some("F6"),
        Key::F7 => Some("F7"),
        Key::F8 => Some("F8"),
        Key::F9 => Some("F9"),
        Key::F10 => Some("F10"),
        Key::F11 => Some("F11"),
        Key::F12 => Some("F12"),
        _ => None,
    }
}

/// Start the global keyboard listener. Reads hotkey_config on every event so
/// changes take effect immediately without restarting the thread.
pub fn start_hotkey_listener(
    app_handle: tauri::AppHandle,
    hotkey_config: Arc<RwLock<HotkeyBinding>>,
    hotkey_suppressed: Arc<AtomicBool>,
) {
    use tauri::Emitter;

    // macOS fix: Check Accessibility (Input Monitoring) permission on launch.
    // rdev uses CGEventTap under the hood, which silently receives zero events
    // if the app is not trusted. Without this check the hotkey listener starts
    // but never fires, with no error message. If permission is missing we emit
    // an "accessibility-missing" event so the React frontend can show a banner
    // telling the user to grant permission in System Settings.
    #[cfg(target_os = "macos")]
    {
        // Silent check — do NOT prompt every launch. The setup UI handles
        // prompting and deep-links to System Settings when needed.
        let accessibility_trusted = macos_accessibility_trusted(false);
        let input_monitoring_trusted = macos_input_monitoring_trusted();
        crate::app::tray::mark_shortcut_blocked(!accessibility_trusted || !input_monitoring_trusted);
        if !accessibility_trusted || !input_monitoring_trusted {
            log::warn!(
                "[WARN] Hotkey permissions missing — accessibility: {}, input monitoring: {}",
                accessibility_trusted,
                input_monitoring_trusted
            );
            log::warn!(
                "[WARN] Grant Taurscribe access in System Settings → Privacy & Security → Accessibility and Input Monitoring."
            );
            let _ = app_handle.emit(crate::app::events::ACCESSIBILITY_MISSING, ());
            // Listening now would make macOS ask about keystrokes the moment the
            // app first opens, before setup has said why. It could not hear any
            // yet, and Taurscribe has to be reopened after they are allowed.
            if !accessibility_trusted && !input_monitoring_trusted {
                return;
            }
        } else {
            log::info!("[INFO] Hotkey permissions granted");
        }
    }

    let mut combo = ComboState::default();
    let mut bookmark = BookmarkCombo::default();
    let app_c = app_handle.clone();
    let config_c = hotkey_config.clone();
    let suppressed_c = hotkey_suppressed.clone();

    let callback = move |event: Event| {
        if bookmark.on_event(&event.event_type, suppressed_c.load(Ordering::SeqCst)) {
            let _ = app_c.emit(crate::app::events::HOTKEY_BOOKMARK, ());
        }
        #[cfg(target_os = "windows")]
        let was_down = combo.triggered;
        let action = {
            let config = config_c.read_or_recover();
            combo.on_event(&event.event_type, &config, suppressed_c.load(Ordering::SeqCst))
        };
        #[cfg(target_os = "windows")]
        if masks_menu_key(
            &event.event_type,
            &config_c.read_or_recover(),
            was_down,
            combo.triggered,
        ) {
            press_mask_key();
        }
        if cancels_dictation(
            &event.event_type,
            &config_c.read_or_recover(),
            crate::meetings::meeting_dictation::is_on(),
        ) {
            log::info!("[HOTKEY] Escape — dropping the dictation");
            let _ = app_c.emit(crate::app::events::HOTKEY_CANCEL_DICTATION, ());
        }
        match action {
            Some(HotkeyAction::Start) => {
                log::info!("[HOTKEY] Hold — starting recording");
                let _ = app_c.emit(crate::app::events::HOTKEY_START_RECORDING, ());
            }
            Some(HotkeyAction::Stop) => {
                log::info!("[HOTKEY] Hold — stopping recording");
                let _ = app_c.emit(crate::app::events::HOTKEY_STOP_RECORDING, ());
            }
            Some(HotkeyAction::Toggle) => {
                let _ = app_c.emit(crate::app::events::HOTKEY_TOGGLE_RECORDING, ());
            }
            None => {}
        }
    };

    if let Err(e) = listen(callback) {
        log::error!("[ERROR] Hotkey listener error: {:?}", e);
    }
}

/// macOS fix: Check whether this process has Accessibility / Input Monitoring trust.
/// Uses the private AXIsProcessTrustedWithOptions API. When `prompt` is true,
/// macOS shows the system permission dialog if the user hasn't decided yet.
/// This is required because rdev's CGEventTap silently fails without it.
#[cfg(target_os = "macos")]
fn macos_accessibility_trusted(prompt: bool) -> bool {
    use core_foundation::base::TCFType;
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::CFString;

    extern "C" {
        fn AXIsProcessTrustedWithOptions(options: core_foundation::base::CFTypeRef) -> bool;
    }

    let key = CFString::new("AXTrustedCheckOptionPrompt");
    let value = if prompt {
        CFBoolean::true_value()
    } else {
        CFBoolean::false_value()
    };
    let options = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), value.as_CFType())]);

    unsafe { AXIsProcessTrustedWithOptions(options.as_CFTypeRef()) }
}

#[cfg(target_os = "macos")]
fn macos_input_monitoring_trusted() -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGPreflightListenEventAccess() -> bool;
    }

    unsafe { CGPreflightListenEventAccess() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(mode: RecordingMode) -> HotkeyBinding {
        HotkeyBinding {
            keys: vec!["ControlLeft".into(), "AltLeft".into()],
            mode,
        }
    }
    fn press(s: &mut ComboState, c: &HotkeyBinding, key: Key, suppressed: bool) -> Option<HotkeyAction> {
        s.on_event(&EventType::KeyPress(key), c, suppressed)
    }
    fn release(s: &mut ComboState, c: &HotkeyBinding, key: Key, suppressed: bool) -> Option<HotkeyAction> {
        s.on_event(&EventType::KeyRelease(key), c, suppressed)
    }

    #[test]
    fn the_do_nothing_key_waits_for_alt_to_reach_windows() {
        use std::cell::{Cell, RefCell};
        // Alt arrives 3 ms after the listener heard it.
        let (now, order) = (Cell::new(0), RefCell::new(Vec::new()));
        let clicked = click_mask_after_menu_key(
            || false,
            || {
                let down = now.get() >= 3;
                if down && order.borrow().is_empty() {
                    order.borrow_mut().push("alt");
                }
                down
            },
            |ms| now.set(now.get() + ms),
            || order.borrow_mut().push("mask"),
        );
        assert!(clicked);
        assert_eq!(*order.borrow(), ["alt", "mask"]);

        // Alt was already let go: nothing to click, and it gives up.
        now.set(0);
        assert!(!click_mask_after_menu_key(
            || false,
            || false,
            |ms| now.set(now.get() + ms),
            || panic!("clicked with no menu key down"),
        ));
        assert!(now.get() <= 50);
    }

    /// Dictating into Jump typed an "@" at the other end: the do-nothing key
    /// went across, and that computer made a character of it.
    #[test]
    fn the_do_nothing_key_is_never_sent_to_another_computer() {
        use crate::dictation::text_injection::is_remote_viewer;
        let pressed_in = |front: &str| {
            let mut pressed = false;
            click_mask_after_menu_key(|| is_remote_viewer(front), || true, |_| {}, || pressed = true);
            pressed
        };
        for viewer in ["JumpClient.exe", "JumpDesktop.exe", "mstsc.exe", "AnyDesk.exe"] {
            assert!(!pressed_in(viewer), "{viewer}");
        }
        // Everywhere else it still keeps Alt from opening the window's menu.
        for local in ["notepad.exe", "chrome.exe", ""] {
            assert!(pressed_in(local), "{local}");
        }
    }

    #[test]
    fn escape_drops_a_dictation_only_while_one_is_on() {
        let c = binding(RecordingMode::Hold);
        let escape = EventType::KeyPress(Key::Escape);
        assert!(cancels_dictation(&escape, &c, true));
        assert!(!cancels_dictation(&escape, &c, false));
        assert!(!cancels_dictation(&EventType::KeyRelease(Key::Escape), &c, true));
        assert!(!cancels_dictation(&EventType::KeyPress(Key::Tab), &c, true));
        let with_escape = HotkeyBinding {
            keys: vec!["ControlLeft".into(), "Escape".into()],
            mode: RecordingMode::Hold,
        };
        assert!(!cancels_dictation(&escape, &with_escape, true));
    }

    #[test]
    fn a_hotkey_with_alt_never_reads_as_alt_alone() {
        let c = binding(RecordingMode::Hold);
        let (alt, ctrl) = (Key::Alt, Key::ControlLeft);
        // The keys complete the hotkey, then the first of them comes up.
        assert!(masks_menu_key(&EventType::KeyPress(alt), &c, false, true));
        assert!(masks_menu_key(&EventType::KeyRelease(ctrl), &c, true, false));
        // Ctrl or Alt used for anything else is left alone.
        assert!(!masks_menu_key(&EventType::KeyPress(alt), &c, false, false));
        assert!(!masks_menu_key(&EventType::KeyPress(Key::KeyB), &c, true, true));
        let without_alt = HotkeyBinding {
            keys: vec!["ControlLeft".into(), "ShiftLeft".into()],
            mode: RecordingMode::Hold,
        };
        assert!(!masks_menu_key(&EventType::KeyPress(ctrl), &without_alt, false, true));
    }

    #[test]
    fn combo_fires_once_per_press_and_hold_stops_on_release() {
        let c = binding(RecordingMode::Hold);
        let mut s = ComboState::default();
        assert_eq!(press(&mut s, &c, Key::ControlLeft, false), None);
        assert_eq!(press(&mut s, &c, Key::Alt, false), Some(HotkeyAction::Start));
        // Auto-repeat.
        assert_eq!(press(&mut s, &c, Key::Alt, false), None);
        assert_eq!(release(&mut s, &c, Key::Alt, false), Some(HotkeyAction::Stop));
        assert_eq!(release(&mut s, &c, Key::ControlLeft, false), None);
        // Settings is open: the hotkey does nothing.
        assert_eq!(press(&mut s, &c, Key::ControlLeft, true), None);
        assert_eq!(press(&mut s, &c, Key::Alt, true), None);
    }

    #[test]
    fn a_key_whose_release_was_missed_does_not_complete_the_combo() {
        let c = binding(RecordingMode::Toggle);
        // The OS says Control is up: its release was never delivered.
        let mut s = ComboState {
            is_down: |code| Some(code != "ControlLeft"),
            ..ComboState::default()
        };
        press(&mut s, &c, Key::ControlLeft, false);
        // Screen locked; Control came up without an event. Option alone now:
        assert_eq!(press(&mut s, &c, Key::Alt, false), None);
        release(&mut s, &c, Key::Alt, false);
        // Pressing both for real still works.
        s.is_down = |_| Some(true);
        press(&mut s, &c, Key::ControlLeft, false);
        assert_eq!(press(&mut s, &c, Key::Alt, false), Some(HotkeyAction::Toggle));
    }

    #[test]
    fn keys_released_while_settings_is_open_are_not_left_held() {
        for mode in [RecordingMode::Toggle, RecordingMode::Hold] {
            let c = binding(mode);
            let mut s = ComboState::default();
            press(&mut s, &c, Key::ControlLeft, false);
            assert!(press(&mut s, &c, Key::Alt, false).is_some());
            // With no model installed the hotkey opens Settings, which suppresses
            // the hotkey before the keys come up.
            release(&mut s, &c, Key::ControlLeft, true);
            release(&mut s, &c, Key::Alt, true);
            // Settings closed. Ctrl on its own (Ctrl+C, Ctrl+V) must not record.
            for _ in 0..3 {
                assert_eq!(press(&mut s, &c, Key::ControlLeft, false), None, "{mode:?}");
                release(&mut s, &c, Key::ControlLeft, false);
            }
            press(&mut s, &c, Key::ControlLeft, false);
            assert!(
                press(&mut s, &c, Key::Alt, false).is_some(),
                "{mode:?}: the combo still works"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn caps_lock_in_a_hotkey_does_not_stay_held() {
        // A Mac reports Caps Lock as pressed when its light turns on, and as
        // released only when a second press turns it off.
        let c = HotkeyBinding {
            keys: vec!["ControlLeft".into(), "CapsLock".into()],
            mode: RecordingMode::Toggle,
        };
        let mut s = ComboState {
            is_down: |code| (code != "CapsLock").then_some(true),
            ..ComboState::default()
        };
        press(&mut s, &c, Key::ControlLeft, false);
        assert_eq!(press(&mut s, &c, Key::CapsLock, false), Some(HotkeyAction::Toggle));
        release(&mut s, &c, Key::ControlLeft, false);
        // Control alone, with the Caps Lock light still on.
        assert_eq!(press(&mut s, &c, Key::ControlLeft, false), None);
    }

    #[test]
    fn only_a_two_key_combo_fires_and_toggle_release_does_not_stop() {
        let mut s = ComboState::default();
        let one = HotkeyBinding {
            keys: vec!["ControlLeft".into()],
            mode: RecordingMode::Hold,
        };
        assert_eq!(press(&mut s, &one, Key::ControlLeft, false), None);

        let three = HotkeyBinding {
            keys: vec!["ControlLeft".into(), "AltLeft".into(), "ShiftLeft".into()],
            mode: RecordingMode::Hold,
        };
        assert_eq!(press(&mut s, &three, Key::ControlLeft, false), None);
        assert_eq!(press(&mut s, &three, Key::Alt, false), None);

        let toggle = binding(RecordingMode::Toggle);
        let mut s = ComboState::default();
        press(&mut s, &toggle, Key::ControlLeft, false);
        assert_eq!(press(&mut s, &toggle, Key::Alt, false), Some(HotkeyAction::Toggle));
        assert_eq!(release(&mut s, &toggle, Key::Alt, false), None);
        assert_eq!(release(&mut s, &toggle, Key::ControlLeft, false), None);
    }
}

#[cfg(test)]
mod bookmark_tests {
    use super::*;
    #[test]
    fn bookmark_shortcut_fires_once_per_press_and_respects_suppression() {
        let mut c = BookmarkCombo::default();
        assert!(!c.on_event(&EventType::KeyPress(Key::ControlLeft), false));
        assert!(!c.on_event(&EventType::KeyPress(Key::ShiftRight), false));
        assert!(c.on_event(&EventType::KeyPress(Key::KeyB), false));
        assert!(!c.on_event(&EventType::KeyPress(Key::KeyB), false));
        c.on_event(&EventType::KeyRelease(Key::KeyB), false);
        assert!(c.on_event(&EventType::KeyPress(Key::KeyB), false));
        assert!(!c.on_event(&EventType::KeyPress(Key::KeyB), true));
        assert!(!c.on_event(&EventType::KeyPress(Key::KeyB), false));
    }

    #[test]
    fn bookmark_fires_with_the_right_side_modifiers() {
        let mut c = BookmarkCombo::default();
        assert!(!c.on_event(&EventType::KeyPress(Key::ControlRight), false));
        assert!(!c.on_event(&EventType::KeyPress(Key::ShiftRight), false));
        assert!(c.on_event(&EventType::KeyPress(Key::KeyB), false));
        assert!(!c.on_event(&EventType::KeyPress(Key::KeyB), false));
    }

    #[test]
    fn a_missed_release_does_not_let_ctrl_alone_fire_a_bookmark() {
        let mut c = BookmarkCombo {
            is_down: |code| Some(code == "ControlLeft"),
            ..Default::default()
        };
        // Shift and B went down; their releases were never seen.
        c.on_event(&EventType::KeyPress(Key::ShiftLeft), false);
        c.on_event(&EventType::KeyPress(Key::KeyB), false);
        assert!(!c.on_event(&EventType::KeyPress(Key::ControlLeft), false));
    }
}

#[cfg(test)]
mod missed_release_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    // What the OS reports for every key: down (true) or up (false).
    // One flag per test: tests run in parallel.
    static KEYS_DOWN: AtomicBool = AtomicBool::new(true);
    fn os_state(_code: &str) -> Option<bool> {
        Some(KEYS_DOWN.load(Ordering::SeqCst))
    }
    static HOLD_KEYS_DOWN: AtomicBool = AtomicBool::new(true);
    fn hold_os_state(_code: &str) -> Option<bool> {
        Some(HOLD_KEYS_DOWN.load(Ordering::SeqCst))
    }
    fn binding(mode: RecordingMode) -> HotkeyBinding {
        HotkeyBinding {
            keys: vec!["ControlLeft".into(), "AltLeft".into()],
            mode,
        }
    }
    fn press(s: &mut ComboState, c: &HotkeyBinding, key: Key) -> Option<HotkeyAction> {
        s.on_event(&EventType::KeyPress(key), c, false)
    }

    #[test]
    fn toggle_press_after_a_missed_release_still_toggles() {
        let c = binding(RecordingMode::Toggle);
        let mut s = ComboState {
            is_down: os_state,
            ..ComboState::default()
        };
        KEYS_DOWN.store(true, Ordering::SeqCst);
        press(&mut s, &c, Key::ControlLeft);
        assert_eq!(press(&mut s, &c, Key::Alt), Some(HotkeyAction::Toggle));
        // Screen locked / secure input: both keys came up without events.
        KEYS_DOWN.store(false, Ordering::SeqCst);
        // Next real press of the combo.
        press(&mut s, &c, Key::ControlLeft); // Alt is dropped as stale here
        KEYS_DOWN.store(true, Ordering::SeqCst);
        assert_eq!(
            press(&mut s, &c, Key::Alt),
            Some(HotkeyAction::Toggle),
            "the first full press after a missed release must toggle"
        );
    }

    #[test]
    fn hold_recording_stops_once_its_keys_are_known_to_be_up() {
        let c = binding(RecordingMode::Hold);
        let mut s = ComboState {
            is_down: hold_os_state,
            ..ComboState::default()
        };
        HOLD_KEYS_DOWN.store(true, Ordering::SeqCst);
        press(&mut s, &c, Key::ControlLeft);
        assert_eq!(press(&mut s, &c, Key::Alt), Some(HotkeyAction::Start));
        // Released while the listener couldn't see it.
        HOLD_KEYS_DOWN.store(false, Ordering::SeqCst);
        // Any later combo-key press re-checks the held keys and finds Alt up.
        let action = press(&mut s, &c, Key::ControlLeft);
        assert_eq!(
            action,
            Some(HotkeyAction::Stop),
            "dropping a stale held key must end the hold recording"
        );
        // Control is still held; pressing Alt again starts the next dictation.
        HOLD_KEYS_DOWN.store(true, Ordering::SeqCst);
        assert_eq!(press(&mut s, &c, Key::Alt), Some(HotkeyAction::Start));
    }
}
