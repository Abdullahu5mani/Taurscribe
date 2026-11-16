//! Multi-tier text injection and clipboard pasting across Linux (Wayland/X11), macOS, and Windows.
//!
//! On Linux under Wayland (GNOME, KDE Plasma, Sway, Hyprland), client isolation prevents
//! synthetic keystrokes via XTest/Enigo from reaching foreign application surfaces.
//! This module implements a prioritized 4-tier paste strategy:
//! 1. Direct Kernel `/dev/uinput` Virtual Keyboard (instantaneous, compositor-agnostic)
//! 2. `ydotool` / `ydotoold` CLI automation daemon
//! 3. `wtype` for wlroots-based compositors
//! 4. `enigo` synthetic Ctrl+V fallback (for X11 and legacy sessions)
//!
//! [`TextInjectionBackend::RemoteDesktopPortal`] is reported by
//! [`select_text_injection_backend`] only; pasting never goes through the portal.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInjectionBackend {
    UInput,
    Ydotool,
    Wtype,
    RemoteDesktopPortal,
    Enigo,
}

/// Evaluates available system facilities to select the optimal text injection backend.
pub fn select_text_injection_backend(
    session_type: Option<&str>,
    has_uinput: bool,
    has_ydotool: bool,
    has_wtype: bool,
    has_portal: bool,
) -> Result<TextInjectionBackend, String> {
    let is_wayland = session_type.map(|s| s.eq_ignore_ascii_case("wayland")).unwrap_or(false);

    if is_wayland {
        if has_uinput {
            Ok(TextInjectionBackend::UInput)
        } else if has_ydotool {
            Ok(TextInjectionBackend::Ydotool)
        } else if has_wtype {
            Ok(TextInjectionBackend::Wtype)
        } else if has_portal {
            Ok(TextInjectionBackend::RemoteDesktopPortal)
        } else {
            Err("No Wayland-compatible text injection backend available".into())
        }
    } else {
        // X11 or fallback
        Ok(TextInjectionBackend::Enigo)
    }
}

/// Detects whether the current runtime environment is a Wayland session.
pub fn is_wayland_session() -> bool {
    if let Ok(disp) = std::env::var("WAYLAND_DISPLAY") {
        if !disp.trim().is_empty() {
            return true;
        }
    }
    if let Ok(sess) = std::env::var("XDG_SESSION_TYPE") {
        if sess.eq_ignore_ascii_case("wayland") {
            return true;
        }
    }
    false
}

pub static CLIPBOARD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Puts `text` on the system clipboard for a Copy button. The WebView's own
/// clipboard can refuse ("NotAllowedError"), so copies go through here.
#[tauri::command]
pub async fn copy_text_to_clipboard(text: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("The clipboard isn't available: {e}"))?;
        clipboard
            .set_text(text)
            .map_err(|e| format!("Couldn't put the text on the clipboard: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// What was on the clipboard before a paste, put back after it.
enum SavedClipboard {
    Text(String),
    Image(arboard::ImageData<'static>),
    Nothing,
}

impl SavedClipboard {
    fn take(clipboard: &mut arboard::Clipboard) -> Self {
        if let Ok(t) = clipboard.get_text() {
            SavedClipboard::Text(t)
        } else if let Ok(img) = clipboard.get_image() {
            SavedClipboard::Image(arboard::ImageData {
                width: img.width,
                height: img.height,
                bytes: std::borrow::Cow::Owned(img.bytes.into_owned()),
            })
        } else {
            SavedClipboard::Nothing
        }
    }

    fn restore(self, clipboard: &mut arboard::Clipboard) {
        match self {
            SavedClipboard::Text(t) => {
                let _ = clipboard.set_text(t);
            }
            SavedClipboard::Image(img) => {
                let _ = clipboard.set_image(img);
            }
            SavedClipboard::Nothing => {}
        }
    }
}

/// How long the Linux paste leaves the transcript on the clipboard: heavy apps
/// (LibreOffice) read it asynchronously, as on Windows, which waits as long.
const LINUX_RESTORE_MS: u64 = 800;

/// Main entry point for cross-platform text injection.
/// Places `text` onto the system clipboard, simulates the appropriate paste shortcut
/// (Cmd+V on macOS, Ctrl+V on Windows/Linux via the optimal backend), and restores previous clipboard.
pub fn inject_text_or_paste(text: &str) -> Result<TextInjectionBackend, String> {
    let _guard = CLIPBOARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    if text.is_empty() {
        return Ok(TextInjectionBackend::Enigo);
    }

    let mut clipboard = match arboard::Clipboard::new() {
        Ok(c) => c,
        Err(e) => {
            log::warn!("[INSERT] Clipboard init failed: {}", e);
            return Err(format!("clipboard_init:{e}"));
        }
    };

    let previous = SavedClipboard::take(&mut clipboard);

    if let Err(e) = clipboard.set_text(text) {
        log::warn!("[INSERT] Failed to set clipboard: {}", e);
        return Err(format!("clipboard_set:{e}"));
    }

    // Allow clipboard data to settle in the clipboard manager / server
    std::thread::sleep(std::time::Duration::from_millis(50));

    let backend = perform_paste_keystroke()?;

    // Allow target application to process paste asynchronously before restoring
    std::thread::sleep(std::time::Duration::from_millis(LINUX_RESTORE_MS));
    previous.restore(&mut clipboard);

    Ok(backend)
}

#[cfg(target_os = "macos")]
fn perform_paste_keystroke() -> Result<TextInjectionBackend, String> {
    simulate_macos_cmd_v()?;
    Ok(TextInjectionBackend::Enigo)
}

#[cfg(target_os = "windows")]
fn perform_paste_keystroke() -> Result<TextInjectionBackend, String> {
    simulate_windows_ctrl_v()?;
    Ok(TextInjectionBackend::Enigo)
}

#[cfg(target_os = "linux")]
fn perform_paste_keystroke() -> Result<TextInjectionBackend, String> {
    if is_wayland_session() {
        // Multi-tier strategy:
        // Tier 1: /dev/uinput
        if let Ok(()) = try_uinput_ctrl_v() {
            log::info!("[INSERT] Wayland text injection via /dev/uinput succeeded");
            return Ok(TextInjectionBackend::UInput);
        }

        // Tier 2: ydotool
        if let Ok(()) = try_ydotool_ctrl_v() {
            log::info!("[INSERT] Wayland text injection via ydotool succeeded");
            return Ok(TextInjectionBackend::Ydotool);
        }

        // Tier 3: wtype
        if let Ok(()) = try_wtype_ctrl_v() {
            log::info!("[INSERT] Wayland text injection via wtype succeeded");
            return Ok(TextInjectionBackend::Wtype);
        }

        // No RemoteDesktop portal tier: sending a key through it needs a started
        // session (SelectDevices + Start, which asks the user), not one-shot calls.

        // Tier 4: fallback to enigo
        log::warn!("[INSERT] Wayland injection tiers exhausted, attempting Enigo fallback");
        simulate_enigo_ctrl_v()?;
        Ok(TextInjectionBackend::Enigo)
    } else {
        simulate_enigo_ctrl_v()?;
        Ok(TextInjectionBackend::Enigo)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn perform_paste_keystroke() -> Result<TextInjectionBackend, String> {
    simulate_enigo_ctrl_v()?;
    Ok(TextInjectionBackend::Enigo)
}

#[cfg(target_os = "macos")]
fn simulate_macos_cmd_v() -> Result<(), String> {
    use core_graphics::event::{CGEvent, CGEventFlags, CGKeyCode};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
        .map_err(|_| "cgevent_source_failed".to_string())?;

    const KEY_V: CGKeyCode = 9;

    let key_down = CGEvent::new_keyboard_event(source.clone(), KEY_V, true)
        .map_err(|_| "cgevent_create_down_failed".to_string())?;
    key_down.set_flags(CGEventFlags::CGEventFlagCommand);

    let key_up =
        CGEvent::new_keyboard_event(source, KEY_V, false).map_err(|_| "cgevent_create_up_failed".to_string())?;
    key_up.set_flags(CGEventFlags::CGEventFlagCommand);

    key_down.post(core_graphics::event::CGEventTapLocation::HID);
    std::thread::sleep(std::time::Duration::from_millis(20));
    key_up.post(core_graphics::event::CGEventTapLocation::HID);

    Ok(())
}

/// A viewer needs clipboard propagation time; the Jump Connect host service does not.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))] // used on Windows and in tests
pub(crate) fn is_remote_desktop_executable(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path).to_ascii_lowercase();
    matches!(
        name.as_str(),
        "jumpdesktop.exe"
            | "jumpclient.exe"
            | "jumpdesktopviewer.exe"
            | "mstsc.exe"
            | "msrdc.exe"
            | "windowsapp.exe"
            | "rustdesk.exe"
            | "anydesk.exe"
            | "teamviewer.exe"
            | "vncviewer.exe"
            | "parsecd.exe"
    )
}

/// Jump Desktop's Windows viewer sends the clipboard to the remote computer only
/// when its window becomes active, not when the clipboard changes while it is
/// already in front. A paste typed into it then uses the remote's old clipboard.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))] // used on Windows and in tests
pub(crate) fn is_jump_viewer_executable(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path).to_ascii_lowercase();
    matches!(
        name.as_str(),
        "jumpdesktop.exe" | "jumpclient.exe" | "jumpdesktopviewer.exe"
    )
}

#[cfg(target_os = "windows")]
pub(crate) fn foreground_executable() -> Option<String> {
    use std::ffi::c_void;
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(window: *mut c_void, pid: *mut u32) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(process: *mut c_void, flags: u32, name: *mut u16, length: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        if pid == 0 {
            return None;
        }
        let process = OpenProcess(0x1000, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut name = [0u16; 1024];
        let mut length = name.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, name.as_mut_ptr(), &mut length);
        CloseHandle(process);
        (ok != 0).then(|| String::from_utf16_lossy(&name[..length as usize]))
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn foreground_is_remote_desktop() -> bool {
    foreground_executable().is_some_and(|path| is_remote_desktop_executable(&path))
}

/// Makes Jump's viewer send the clipboard to the remote computer by telling its
/// focused window it lost and regained keyboard focus, as when the user clicks
/// back into it. Nothing moves on screen: Windows refuses to let a background
/// app like Taurscribe switch the foreground window and back. Measured on a
/// Windows-to-Mac session: the text reached the Mac about 0.3 s later.
#[cfg(target_os = "windows")]
pub(crate) fn nudge_viewer_clipboard_sync() {
    use std::ffi::c_void;
    #[repr(C)]
    struct Rect {
        l: i32,
        t: i32,
        r: i32,
        b: i32,
    }
    #[repr(C)]
    struct GuiThreadInfo {
        size: u32,
        flags: u32,
        active: *mut c_void,
        focus: *mut c_void,
        capture: *mut c_void,
        menu_owner: *mut c_void,
        move_size: *mut c_void,
        caret: *mut c_void,
        caret_rect: Rect,
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(window: *mut c_void, pid: *mut u32) -> u32;
        fn GetGUIThreadInfo(thread: u32, info: *mut GuiThreadInfo) -> i32;
        fn SendMessageTimeoutW(
            window: *mut c_void,
            msg: u32,
            wparam: usize,
            lparam: isize,
            flags: u32,
            timeout: u32,
            result: *mut usize,
        ) -> isize;
    }
    const WM_SETFOCUS: u32 = 0x0007;
    const WM_KILLFOCUS: u32 = 0x0008;
    const SMTO_ABORTIFHUNG: u32 = 0x0002;
    unsafe {
        let top = GetForegroundWindow();
        if top.is_null() {
            return;
        }
        let mut info = GuiThreadInfo {
            size: std::mem::size_of::<GuiThreadInfo>() as u32,
            flags: 0,
            active: std::ptr::null_mut(),
            focus: std::ptr::null_mut(),
            capture: std::ptr::null_mut(),
            menu_owner: std::ptr::null_mut(),
            move_size: std::ptr::null_mut(),
            caret: std::ptr::null_mut(),
            caret_rect: Rect { l: 0, t: 0, r: 0, b: 0 },
        };
        let focused = if GetGUIThreadInfo(GetWindowThreadProcessId(top, std::ptr::null_mut()), &mut info) != 0
            && !info.focus.is_null()
        {
            info.focus
        } else {
            top
        };
        let mut result = 0usize;
        SendMessageTimeoutW(focused, WM_KILLFOCUS, 0, 0, SMTO_ABORTIFHUNG, 500, &mut result);
        SendMessageTimeoutW(focused, WM_SETFOCUS, 0, 0, SMTO_ABORTIFHUNG, 500, &mut result);
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn clipboard_revision() -> u32 {
    #[link(name = "user32")]
    extern "system" {
        fn GetClipboardSequenceNumber() -> u32;
    }
    unsafe { GetClipboardSequenceNumber() }
}

/// Remote hotkey modifiers may still be down when a short transcription finishes.
/// Wait for release rather than turning Ctrl+V into Ctrl+Alt+V or Win+V.
#[cfg(target_os = "windows")]
pub(crate) fn wait_for_windows_modifiers() -> Result<(), String> {
    #[link(name = "user32")]
    extern "system" {
        fn GetAsyncKeyState(key: i32) -> i16;
    }
    let began = std::time::Instant::now();
    loop {
        if [0x10, 0x11, 0x12, 0x5b, 0x5c]
            .iter()
            .all(|&key| unsafe { GetAsyncKeyState(key) >= 0 })
        {
            return Ok(());
        }
        if began.elapsed() >= std::time::Duration::from_millis(1500) {
            return Err(
                "Release Ctrl, Alt, Shift and Windows keys before pasting. Your transcript is kept in Taurscribe."
                    .into(),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn simulate_windows_ctrl_v() -> Result<(), String> {
    use enigo::{Direction, Enigo, Key, Keyboard, Settings};
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> *mut std::ffi::c_void;
    }
    let target = unsafe { GetForegroundWindow() };
    if target.is_null() {
        return Err("No active Windows text window. Your transcript is kept in Taurscribe.".into());
    }
    wait_for_windows_modifiers()?;
    if unsafe { GetForegroundWindow() } != target {
        return Err("The active window changed before paste. Your transcript is kept in Taurscribe.".into());
    }
    let mut keyboard =
        Enigo::new(&Settings::default()).map_err(|e| format!("Windows keyboard initialization failed: {e:?}"))?;
    // Jump's Windows-to-Mac profile converts left Ctrl specifically to Command.
    // Explicit sides and separate key transitions also work with remote keyboard hooks.
    keyboard
        .key(Key::LControl, Direction::Press)
        .map_err(|e| format!("Windows rejected Ctrl: {e}. The target may be running as administrator."))?;
    std::thread::sleep(std::time::Duration::from_millis(20));
    let paste = keyboard.key(ctrl_v_key(), Direction::Press);
    std::thread::sleep(std::time::Duration::from_millis(60));
    // Always release both keys, including when an earlier SendInput fails.
    let release_v = keyboard.key(ctrl_v_key(), Direction::Release);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let release = keyboard.key(Key::LControl, Direction::Release);
    paste.map_err(|e| format!("Windows rejected paste: {e}. The target may be running as administrator."))?;
    release_v.map_err(|e| format!("Windows could not release V: {e}"))?;
    release.map_err(|e| format!("Windows could not release Ctrl: {e}"))
}

/// The V of Ctrl+V. Windows matches shortcuts by virtual key, and enigo sends
/// `Key::Unicode('v')` as typed text when the target window's keyboard layout
/// has no Latin v (Russian, Greek, Hebrew, Arabic, Thai…): a "v" instead of a
/// paste. X11 matches the keysym, which `Key::Unicode` sends.
pub(crate) fn ctrl_v_key() -> enigo::Key {
    #[cfg(target_os = "windows")]
    {
        enigo::Key::Other(0x56) // VK_V
    }
    #[cfg(not(target_os = "windows"))]
    {
        enigo::Key::Unicode('v')
    }
}

/// macOS: the ANSI "V" key, Command-V on QWERTY-family layouts.
#[cfg(target_os = "macos")]
pub(crate) const ANSI_V_KEY_CODE: u16 = 9;

/// macOS: the key that types "v" with Command in the current keyboard layout.
/// Cmd+V is posted as a key code, and under the Dvorak layout the ANSI "V" key
/// types "k": the paste became Cmd+K. Call on the main thread: HIToolbox
/// asserts there for the current input source on some macOS versions.
#[cfg(target_os = "macos")]
pub(crate) fn command_v_key_code() -> u16 {
    let source = unsafe { tis::TISCopyCurrentKeyboardLayoutInputSource() };
    if source.is_null() {
        return ANSI_V_KEY_CODE;
    }
    let key = key_typing_v_with_command(source);
    unsafe { core_foundation::base::CFRelease(source) };
    key.unwrap_or(ANSI_V_KEY_CODE)
}

/// The key code `source` (a keyboard layout) maps to "v" when Command is held.
#[cfg(target_os = "macos")]
fn key_typing_v_with_command(source: *const std::ffi::c_void) -> Option<u16> {
    use core_foundation::base::TCFType;
    const COMMAND: u32 = 1; // (cmdKey >> 8) & 0xFF
    const KEY_DOWN: u16 = 0; // kUCKeyActionDown
    const NO_DEAD_KEYS: u32 = 1; // kUCKeyTranslateNoDeadKeysMask
    unsafe {
        let data = tis::TISGetInputSourceProperty(source, tis::kTISPropertyUnicodeKeyLayoutData);
        if data.is_null() {
            return None;
        }
        let data = core_foundation::data::CFData::wrap_under_get_rule(data as _);
        let layout = data.bytes().as_ptr() as *const std::ffi::c_void;
        let types_v = |key: u16| {
            let (mut dead_keys, mut length, mut chars) = (0u32, 0usize, [0u16; 4]);
            tis::UCKeyTranslate(
                layout,
                key,
                KEY_DOWN,
                COMMAND,
                tis::LMGetKbdType() as u32,
                NO_DEAD_KEYS,
                &mut dead_keys,
                chars.len(),
                &mut length,
                chars.as_mut_ptr(),
            ) == 0
                && chars[..length] == ['v' as u16]
        };
        std::iter::once(ANSI_V_KEY_CODE).chain(0..128).find(|&key| types_v(key))
    }
}

#[cfg(target_os = "macos")]
mod tis {
    use std::ffi::c_void;
    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        pub fn TISCopyCurrentKeyboardLayoutInputSource() -> *const c_void;
        pub fn TISGetInputSourceProperty(source: *const c_void, key: *const c_void) -> *const c_void;
        pub static kTISPropertyUnicodeKeyLayoutData: *const c_void;
        pub fn UCKeyTranslate(
            layout: *const c_void,
            virtual_key_code: u16,
            key_action: u16,
            modifier_key_state: u32,
            keyboard_type: u32,
            key_translate_options: u32,
            dead_key_state: *mut u32,
            max_string_length: usize,
            actual_string_length: *mut usize,
            unicode_string: *mut u16,
        ) -> i32;
        pub fn LMGetKbdType() -> u8;
    }
}

#[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))] // Linux and other systems
fn simulate_enigo_ctrl_v() -> Result<(), String> {
    use enigo::{Direction, Enigo, Key, Keyboard, Settings};
    let mut enigo = match Enigo::new(&Settings::default()) {
        Ok(e) => e,
        Err(e) => {
            log::warn!("[INSERT] Enigo init failed: {:?}", e);
            return Err(format!("enigo_init:{e:?}"));
        }
    };
    let _ = enigo.key(Key::Control, Direction::Press);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let _ = enigo.key(ctrl_v_key(), Direction::Click);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let _ = enigo.key(Key::Control, Direction::Release);
    Ok(())
}

#[cfg(target_os = "linux")]
fn try_uinput_ctrl_v() -> Result<(), String> {
    use std::fs::OpenOptions;
    use std::os::fd::AsRawFd;

    let file = OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .map_err(|e| format!("uinput open failed: {e}"))?;

    let fd = file.as_raw_fd();

    const UI_SET_EVBIT: std::ffi::c_ulong = 0x40045564;
    const UI_SET_KEYBIT: std::ffi::c_ulong = 0x40045565;
    const UI_DEV_SETUP: std::ffi::c_ulong = 0x405c5503;
    const UI_DEV_CREATE: std::ffi::c_ulong = 0x5501;
    const UI_DEV_DESTROY: std::ffi::c_ulong = 0x5502;

    const EV_SYN: u16 = 0x00;
    const SYN_REPORT: u16 = 0x00;
    const EV_KEY: u16 = 0x01;
    const KEY_LEFTCTRL: u16 = 29;
    const KEY_V: u16 = 47;
    const BUS_USB: u16 = 0x03;

    #[repr(C)]
    struct InputId {
        bustype: u16,
        vendor: u16,
        product: u16,
        version: u16,
    }

    #[repr(C)]
    struct UinputSetup {
        id: InputId,
        name: [std::ffi::c_char; 80],
        ff_effects_max: u32,
    }

    #[repr(C)]
    struct Timeval {
        tv_sec: i64,
        tv_usec: i64,
    }

    #[repr(C)]
    struct InputEvent {
        time: Timeval,
        type_: u16,
        code: u16,
        value: i32,
    }

    extern "C" {
        fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int;
        fn write(fd: std::ffi::c_int, buf: *const std::ffi::c_void, count: usize) -> isize;
    }

    unsafe {
        if ioctl(fd, UI_SET_EVBIT, EV_KEY as std::ffi::c_int) < 0 {
            return Err("ioctl UI_SET_EVBIT EV_KEY failed".into());
        }
        if ioctl(fd, UI_SET_EVBIT, EV_SYN as std::ffi::c_int) < 0 {
            return Err("ioctl UI_SET_EVBIT EV_SYN failed".into());
        }
        if ioctl(fd, UI_SET_KEYBIT, KEY_LEFTCTRL as std::ffi::c_int) < 0 {
            return Err("ioctl UI_SET_KEYBIT KEY_LEFTCTRL failed".into());
        }
        if ioctl(fd, UI_SET_KEYBIT, KEY_V as std::ffi::c_int) < 0 {
            return Err("ioctl UI_SET_KEYBIT KEY_V failed".into());
        }

        let mut usetup: UinputSetup = std::mem::zeroed();
        usetup.id.bustype = BUS_USB;
        usetup.id.vendor = 0x1234;
        usetup.id.product = 0x5678;
        let dev_name = b"Taurscribe Virtual Keyboard\0";
        for (i, &b) in dev_name.iter().enumerate() {
            if i < 80 {
                usetup.name[i] = b as std::ffi::c_char;
            }
        }

        if ioctl(fd, UI_DEV_SETUP, &usetup) < 0 {
            #[repr(C)]
            struct UinputUserDev {
                name: [std::ffi::c_char; 80],
                id: InputId,
                ff_effects_max: u32,
                effects_max: [i32; 64],
            }
            let mut udev: UinputUserDev = std::mem::zeroed();
            udev.id = usetup.id;
            for (i, &b) in dev_name.iter().enumerate() {
                if i < 80 {
                    udev.name[i] = b as std::ffi::c_char;
                }
            }
            let ptr = &udev as *const _ as *const std::ffi::c_void;
            let sz = std::mem::size_of::<UinputUserDev>();
            if write(fd, ptr, sz) <= 0 {
                return Err("uinput write user_dev failed".into());
            }
        }

        if ioctl(fd, UI_DEV_CREATE) < 0 {
            return Err("ioctl UI_DEV_CREATE failed".into());
        }

        let emit = |type_: u16, code: u16, value: i32| -> Result<(), String> {
            let mut ev: InputEvent = std::mem::zeroed();
            ev.type_ = type_;
            ev.code = code;
            ev.value = value;
            let ptr = &ev as *const _ as *const std::ffi::c_void;
            let sz = std::mem::size_of::<InputEvent>();
            let written = write(fd, ptr, sz);
            if written != sz as isize {
                return Err("uinput write event failed".into());
            }
            Ok(())
        };

        std::thread::sleep(std::time::Duration::from_millis(50));

        emit(EV_KEY, KEY_LEFTCTRL, 1)?;
        emit(EV_SYN, SYN_REPORT, 0)?;
        std::thread::sleep(std::time::Duration::from_millis(20));

        emit(EV_KEY, KEY_V, 1)?;
        emit(EV_SYN, SYN_REPORT, 0)?;
        std::thread::sleep(std::time::Duration::from_millis(20));

        emit(EV_KEY, KEY_V, 0)?;
        emit(EV_SYN, SYN_REPORT, 0)?;
        std::thread::sleep(std::time::Duration::from_millis(20));

        emit(EV_KEY, KEY_LEFTCTRL, 0)?;
        emit(EV_SYN, SYN_REPORT, 0)?;

        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = ioctl(fd, UI_DEV_DESTROY);
    }

    Ok(())
}

#[cfg(target_os = "linux")]
fn try_ydotool_ctrl_v() -> Result<(), String> {
    let status = std::process::Command::new("ydotool")
        .args(["key", "29:1", "47:1", "47:0", "29:0"])
        .status()
        .map_err(|e| format!("ydotool spawn error: {e}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("ydotool exited with code: {:?}", status.code()))
    }
}

#[cfg(target_os = "linux")]
fn try_wtype_ctrl_v() -> Result<(), String> {
    let status = std::process::Command::new("wtype")
        .args(["-M", "ctrl", "-k", "v", "-m", "ctrl"])
        .status()
        .map_err(|e| format!("wtype spawn error: {e}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("wtype exited with code: {:?}", status.code()))
    }
}

// ── Inserting a dictation into the focused app ─────────────────────────────
// The clipboard paste, accessibility insert and synthetic paste-key paths
// that `type_text` uses (moved here from commands/recording.rs).

use tauri::AppHandle;

/// Inserts `text` into the focused app. `on_pasted` runs once the text has
/// been sent, before the clipboard is restored.
pub(crate) fn insert_text(app: &AppHandle, text: &str, on_pasted: &dyn Fn()) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        // Bail early if the OS has locked keyboard injection (e.g. a password
        // field has focus). CGEventPost silently does nothing while this lock
        // is held — detecting it lets us surface a real error to the user.
        if is_secure_input_active() {
            log::warn!("[INSERT] Secure input is active — aborting keyboard injection");
            return Err("secure_input".to_string());
        }

        let front = frontmost_bundle_id();
        if let Some(bid) = front.as_deref() {
            log::info!("[INSERT] Frontmost app bundle ID: {}", bid);
            if is_remote_desktop_client(bid) {
                log::info!("[INSERT] Remote desktop client detected — pasting through the remote session");
                return clipboard_paste_timed(app, text, PasteTiming::REMOTE, on_pasted);
            }
            if should_prefer_clipboard_paste(bid) {
                log::info!("[INSERT] Browser/web app detected — using clipboard+Cmd+V directly");
                return clipboard_paste(app, text, on_pasted);
            }
        }

        // macOS fix: After the hotkey is released, the OS needs a moment to
        // settle focus back to the target app's text field. Without this
        // delay, AXFocusedUIElement often returns null or a stale element.
        std::thread::sleep(std::time::Duration::from_millis(50));

        for attempt in 0..3 {
            if ax_insert(text) {
                log::info!("[INSERT] AXUIElement succeeded (attempt {})", attempt + 1);
                return Ok(());
            }
            if attempt < 2 {
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
        }
        log::warn!("[INSERT] AXUIElement failed after 3 attempts, falling back to clipboard+Cmd+V");
    }
    clipboard_paste(app, text, on_pasted)
}

/// The bundle identifier of the frontmost application, if it has one.
#[cfg(target_os = "macos")]
fn frontmost_bundle_id() -> Option<String> {
    use std::ffi::{c_void, CStr};

    type MsgSendFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;

    extern "C" {
        fn objc_getClass(name: *const std::ffi::c_char) -> *mut c_void;
        fn sel_registerName(name: *const std::ffi::c_char) -> *mut c_void;
    }

    // Obtain objc_msgSend via dlsym to avoid clashing extern declarations
    // with the different signature in misc.rs.
    unsafe {
        let msg_send: MsgSendFn = {
            extern "C" {
                fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
            }
            const RTLD_DEFAULT: *mut c_void = std::ptr::null_mut::<c_void>().wrapping_sub(2);
            let sym = dlsym(RTLD_DEFAULT, c"objc_msgSend".as_ptr());
            if sym.is_null() {
                return None;
            }
            std::mem::transmute(sym)
        };

        let ws_cls = objc_getClass(c"NSWorkspace".as_ptr());
        if ws_cls.is_null() {
            return None;
        }
        let shared_sel = sel_registerName(c"sharedWorkspace".as_ptr());
        let ws = msg_send(ws_cls, shared_sel);
        if ws.is_null() {
            return None;
        }

        let front_sel = sel_registerName(c"frontmostApplication".as_ptr());
        let app = msg_send(ws, front_sel);
        if app.is_null() {
            return None;
        }

        let bundle_sel = sel_registerName(c"bundleIdentifier".as_ptr());
        let bundle_id = msg_send(app, bundle_sel);
        if bundle_id.is_null() {
            return None;
        }

        let utf8_sel = sel_registerName(c"UTF8String".as_ptr());
        let cstr_ptr = msg_send(bundle_id, utf8_sel) as *const std::ffi::c_char;
        if cstr_ptr.is_null() {
            return None;
        }

        Some(CStr::from_ptr(cstr_ptr).to_string_lossy().into_owned())
    }
}

/// Returns true when the frontmost application is a browser, terminal, or Electron
/// app whose text fields don't expose AXSelectedText. In these apps ax_insert()
/// always fails, wasting ~260ms on retries before falling back to clipboard paste.
/// Skip straight to Cmd+V for speed and reliability.
#[cfg(target_os = "macos")]
fn should_prefer_clipboard_paste(bid: &str) -> bool {
    let bid_lower = bid.to_lowercase();
    const PREFER_CLIPBOARD_BUNDLES: &[&str] = &[
        // ── Browsers (web content does not expose AXSelectedText) ───────
        "com.google.chrome",
        "org.mozilla.firefox",
        "com.apple.safari",
        "company.thebrowser.browser", // Arc
        "com.brave.browser",
        "com.operasoftware.opera",
        "com.vivaldi.vivaldi",
        "com.microsoft.edgemac", // Edge
        "org.chromium.chromium",
        "app.zen-browser",    // Zen
        "com.kagi.kagimacos", // Orion
        "com.naver.whale",    // Whale
        // Google Meet has no standalone macOS app — covered by browsers above
        // ── Terminals (AXSelectedText write is unsupported) ──────────────
        "com.apple.terminal",
        "com.googlecode.iterm2",
        "com.github.wez.wezterm",
        "org.alacritty",
        "net.kovidgoyal.kitty",
        // ── Electron / web-rendered apps ─────────────────────────────────
        "com.microsoft.vscode",      // VS Code
        "com.tinyspeck.slackmacgap", // Slack
        "com.hnc.discord",           // Discord
        "notion.id",                 // Notion
        "md.obsidian",               // Obsidian
        "net.whatsapp.whatsapp",     // WhatsApp
        "com.evernote.evernote",     // Evernote
        "abnerworks.typora",         // Typora
        "com.todesktop",             // Cursor + other ToDesktop Electron apps
        "com.github.atom",           // Atom
        "org.zotero.zotero",         // Zotero
        "com.superhuman",            // Superhuman
        "com.goodnotesapp",          // GoodNotes
        // ── Custom rendering engines ──────────────────────────────────────
        "com.sublimetext", // Sublime Text (Skia renderer, no AX text)
        // ── Communication & productivity ──────────────────────────────────
        "com.apple.mail",      // Apple Mail
        "com.apple.mobilesms", // Apple Messages
        "us.zoom.xos",         // Zoom
        "com.raycast.macos",   // Raycast
        // ── Writing & note-taking apps ────────────────────────────────────
        "net.shinyfrog.bear",    // Bear
        "com.ulyssesapp.mac",    // Ulysses
        "com.apple.notes",       // Apple Notes
        "com.apple.iwork.pages", // Apple Pages
        // ── Microsoft Office ──────────────────────────────────────────────
        "com.microsoft.word",    // Word
        "com.microsoft.excel",   // Excel
        "com.microsoft.outlook", // Outlook
        // ── Other productivity ────────────────────────────────────────────
        "com.ideasoncanvas",  // MindNode
        "com.adobe.indesign", // Adobe InDesign
    ];

    PREFER_CLIPBOARD_BUNDLES.iter().any(|b| bid_lower.starts_with(b))
}

/// Returns true when the frontmost application is a remote desktop client
/// (Jump Desktop, Windows App/RDP, Screen Sharing, VNC…). Their window is a
/// picture of another machine: AX can't reach its text fields, and a paste
/// lands there only once the client has synced the clipboard to the remote.
#[cfg(target_os = "macos")]
fn is_remote_desktop_client(bid: &str) -> bool {
    const REMOTE_DESKTOP_BUNDLES: &[&str] = &[
        "com.p5sys.jump.",           // Jump Desktop (viewer, Setapp build)
        "com.microsoft.rdc.",        // Windows App / Microsoft Remote Desktop
        "com.apple.screensharing",   // Screen Sharing
        "com.edovia.screens",        // Screens
        "com.realvnc.vncviewer",     // RealVNC Viewer
        "com.2x.client.mac",         // Parallels Client
        "com.lemonmojo.royaltsx",    // Royal TSX
        "com.citrix.receiver",       // Citrix Workspace
        "com.vmware.horizon",        // Omnissa/VMware Horizon
        "com.teamviewer.teamviewer", // TeamViewer
        "com.philandro.anydesk",     // AnyDesk
        "com.carriez.rustdesk",      // RustDesk
        "tv.parsec.www",             // Parsec
        "com.splashtop.",            // Splashtop
    ];
    let bid_lower = bid.to_lowercase();
    REMOTE_DESKTOP_BUNDLES.iter().any(|b| bid_lower.starts_with(b))
}

/// How long a clipboard paste waits around the paste keystroke.
#[cfg(not(target_os = "linux"))]
#[derive(Clone, Copy)]
struct PasteTiming {
    /// After writing the clipboard, before the keystroke.
    settle_ms: u64,
    /// After the keystroke, before the previous clipboard comes back.
    restore_ms: u64,
    /// Post the modifier as its own key down/up around V (macOS only).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    modifier_chord: bool,
}

#[cfg(not(target_os = "linux"))]
impl PasteTiming {
    const LOCAL: PasteTiming = PasteTiming {
        settle_ms: 50,
        restore_ms: 300,
        modifier_chord: false,
    };
    /// Remote desktop clients poll the pasteboard and send its contents to the
    /// remote machine on their own schedule, and the remote app fetches the
    /// data only when it pastes, over the network. Wait for the sync before
    /// the keystroke and keep the text on the clipboard well past it.
    /// Clients forward keys as scancodes, so the Command key goes as a real
    /// key press: a V event merely flagged with Command arrives as a plain "v".
    const REMOTE: PasteTiming = PasteTiming {
        settle_ms: 800,
        restore_ms: 2500,
        modifier_chord: true,
    };
}

/// Injects transcription text into the active window.
/// On Linux, executes the multi-tier Wayland/X11 injection strategy.
/// On macOS/Windows, delegates to the platform-specific clipboard paste routine.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // Linux only
pub fn inject_transcription(text: &str) -> Result<crate::text_injection::TextInjectionBackend, String> {
    crate::text_injection::inject_text_or_paste(text)
}

/// Linux: insert through the Wayland/X11 text-injection chain.
#[cfg(target_os = "linux")]
fn clipboard_paste(_app: &AppHandle, text: &str, _on_pasted: &dyn Fn()) -> Result<(), String> {
    let backend = inject_transcription(text)?;
    log::info!("[INSERT] Linux text injection succeeded using backend {:?}", backend);
    Ok(())
}

/// Clipboard + simulated paste keystroke (Cmd+V on macOS, Ctrl+V elsewhere).
/// Saves and restores the previous clipboard content.
#[cfg(not(target_os = "linux"))]
fn clipboard_paste(app: &AppHandle, text: &str, on_pasted: &dyn Fn()) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let timing = if crate::text_injection::foreground_is_remote_desktop() {
        PasteTiming::REMOTE
    } else {
        PasteTiming {
            restore_ms: 800,
            ..PasteTiming::LOCAL
        }
    };
    #[cfg(not(target_os = "windows"))]
    let timing = PasteTiming::LOCAL;
    clipboard_paste_timed(app, text, timing, on_pasted)
}

#[cfg(not(target_os = "linux"))]
fn clipboard_paste_timed(app: &AppHandle, text: &str, timing: PasteTiming, on_pasted: &dyn Fn()) -> Result<(), String> {
    // The key that types "v" with Command in the user's layout (under Dvorak
    // the ANSI V key types "k"). TIS is asked on the main thread.
    #[cfg(target_os = "macos")]
    let paste_key = crate::context::on_main_thread(app, crate::text_injection::command_v_key_code)
        .unwrap_or(crate::text_injection::ANSI_V_KEY_CODE);
    #[cfg(not(target_os = "macos"))]
    let _ = app;

    let _guard = crate::text_injection::CLIPBOARD_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    use arboard::Clipboard;

    // Windows: classic cmd.exe console windows use a different paste path
    // (right-click context menu or Win+V). They do not process Ctrl+V from
    // synthetic SendInput events, so detect them before touching the clipboard.
    #[cfg(target_os = "windows")]
    if let Some(reason) = get_foreground_window_issue() {
        return Err(reason);
    }

    #[cfg(target_os = "windows")]
    crate::text_injection::wait_for_windows_modifiers()?;

    let mut clipboard = match Clipboard::new() {
        Ok(c) => c,
        Err(e) => {
            log::warn!("[INSERT] Clipboard init failed: {}", e);
            return Err(format!("clipboard_init:{e}"));
        }
    };

    let previous = crate::text_injection::SavedClipboard::take(&mut clipboard);

    if let Err(e) = clipboard.set_text(text) {
        log::warn!("[INSERT] Failed to set clipboard: {}", e);
        return Err(format!("clipboard_set:{e}"));
    }

    #[cfg(target_os = "windows")]
    let written_revision = crate::text_injection::clipboard_revision();

    // Jump's viewer sends the clipboard only when its window gains focus; the
    // wait below (remote timing) covers the trip to the remote computer.
    #[cfg(target_os = "windows")]
    if crate::text_injection::foreground_executable()
        .is_some_and(|path| crate::text_injection::is_jump_viewer_executable(&path))
    {
        crate::text_injection::nudge_viewer_clipboard_sync();
    }

    // Give the pasteboard server (pbs) time to propagate the write to other
    // processes. 10 ms was too tight for heavy apps (Word, Excel, Outlook)
    // that validate the pasteboard change count before reading on Cmd+V.
    std::thread::sleep(std::time::Duration::from_millis(timing.settle_ms));

    #[cfg(target_os = "macos")]
    if timing.modifier_chord {
        simulate_cmd_v_chord(paste_key)?;
    } else {
        // macOS fix: Use CGEvent directly instead of enigo. Enigo internally
        // calls TSMGetInputSourceProperty (via HIToolbox) which asserts it
        // runs on the main dispatch queue. Since type_text spawns a
        // std::thread (background thread), that assertion fails with
        // EXC_BREAKPOINT (SIGTRAP), crashing the app. CGEvent's
        // CGEventPost works safely from any thread.
        simulate_cmd_v_cgevent(paste_key)?;
    }

    #[cfg(target_os = "windows")]
    {
        if clipboard.get_text().map(|value| value != text).unwrap_or(true) {
            return Err(
                "Another application changed the clipboard before paste. Your transcript is kept in Taurscribe.".into(),
            );
        }
        crate::text_injection::simulate_windows_ctrl_v()?;
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        use enigo::{Direction, Enigo, Key, Keyboard, Settings};
        let mut enigo = match Enigo::new(&Settings::default()) {
            Ok(e) => e,
            Err(e) => {
                log::warn!("[INSERT] Enigo init failed: {:?}", e);
                return Err(format!("enigo_init:{e:?}"));
            }
        };
        // Small gap between modifier down and V so the target app's message
        // pump sees them as distinct WM_KEYDOWN events. Zero-gap synthetic
        // sequences can be coalesced or dropped by apps like Word/LibreOffice.
        let _ = enigo.key(Key::Control, Direction::Press);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = enigo.key(crate::text_injection::ctrl_v_key(), Direction::Click);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = enigo.key(Key::Control, Direction::Release);
    }

    // Wait for the target app to finish reading the clipboard before restoring.
    // 150 ms was too short for heavy apps (Word, LibreOffice) that process
    // paste asynchronously through their own undo/format pipeline.
    on_pasted();
    std::thread::sleep(std::time::Duration::from_millis(timing.restore_ms));
    #[cfg(target_os = "windows")]
    if crate::text_injection::clipboard_revision() != written_revision {
        // Jump clipboard sync or a user's new Copy takes precedence over restoring stale data.
        return Ok(());
    }
    previous.restore(&mut clipboard);
    Ok(())
}

/// macOS fix: Simulate Cmd+V using CGEvent instead of enigo.
/// Enigo's key simulation calls HIToolbox TSMGetInputSourceProperty which
/// requires the main dispatch queue and crashes from background threads.
/// CGEvent's CGEventPost has no such restriction and is thread-safe.
#[cfg(target_os = "macos")]
fn simulate_cmd_v_cgevent(key_v: core_graphics::event::CGKeyCode) -> Result<(), String> {
    use core_graphics::event::{CGEvent, CGEventFlags};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).map_err(|_| {
        log::warn!("[INSERT] CGEventSource creation failed");
        "cgevent_source".to_string()
    })?;

    let key_down = CGEvent::new_keyboard_event(source.clone(), key_v, true).map_err(|_| {
        log::warn!("[INSERT] Failed to create CGEvent for Cmd+V");
        "cgevent_create".to_string()
    })?;
    let key_up = CGEvent::new_keyboard_event(source, key_v, false).map_err(|_| "cgevent_create".to_string())?;

    key_down.set_flags(CGEventFlags::CGEventFlagCommand);
    key_up.set_flags(CGEventFlags::CGEventFlagCommand);
    // AnnotatedSession delivers the event after the window server has
    // assigned it a target process and annotated it with process/window
    // info. This is the level at which Carbon HIToolbox (used by Word,
    // Excel, Outlook) intercepts keyboard shortcuts — posting at HID
    // bypasses that layer and those apps silently ignore the event.
    key_down.post(core_graphics::event::CGEventTapLocation::AnnotatedSession);
    key_up.post(core_graphics::event::CGEventTapLocation::AnnotatedSession);
    Ok(())
}

/// Cmd+V as a person types it: Command down, V down, V up, Command up, with
/// gaps between. Remote desktop clients track the modifier from its own key
/// events and send each key to the remote machine as a scancode.
#[cfg(target_os = "macos")]
fn simulate_cmd_v_chord(key_v: core_graphics::event::CGKeyCode) -> Result<(), String> {
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    const KEY_COMMAND: core_graphics::event::CGKeyCode = 0x37;

    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).map_err(|_| "cgevent_source".to_string())?;
    let key = |code, down, flags| -> Result<(), String> {
        let event =
            CGEvent::new_keyboard_event(source.clone(), code, down).map_err(|_| "cgevent_create".to_string())?;
        event.set_flags(flags);
        event.post(CGEventTapLocation::AnnotatedSession);
        std::thread::sleep(std::time::Duration::from_millis(30));
        Ok(())
    };
    key(KEY_COMMAND, true, CGEventFlags::CGEventFlagCommand)?;
    key(key_v, true, CGEventFlags::CGEventFlagCommand)?;
    key(key_v, false, CGEventFlags::CGEventFlagCommand)?;
    key(KEY_COMMAND, false, CGEventFlags::CGEventFlagNull)
}

/// macOS only: Insert text at the cursor via the Accessibility API.
/// Uses kAXSelectedTextAttribute — replaces the current selection or
/// inserts at the caret if nothing is selected. Avoids clipboard entirely.
/// Requires Accessibility permission in System Settings → Privacy & Security.
#[cfg(target_os = "macos")]
fn ax_insert(text: &str) -> bool {
    use accessibility_sys::{
        kAXErrorSuccess, AXUIElementCopyAttributeValue, AXUIElementCreateSystemWide, AXUIElementSetAttributeValue,
    };
    use core_foundation::{
        base::{CFRelease, CFTypeRef, TCFType},
        string::CFString,
    };

    unsafe {
        let system = AXUIElementCreateSystemWide();
        if system.is_null() {
            return false;
        }

        let cf_focused_attr = CFString::new("AXFocusedUIElement");
        let mut focused: CFTypeRef = std::ptr::null();
        let err = AXUIElementCopyAttributeValue(system, cf_focused_attr.as_CFTypeRef() as *const _, &mut focused);

        // Release the system-wide element — we no longer need it
        CFRelease(system as CFTypeRef);

        if err != kAXErrorSuccess || focused.is_null() {
            return false;
        }

        let cf_text = CFString::new(text);
        let cf_selected_attr = CFString::new("AXSelectedText");
        let err = AXUIElementSetAttributeValue(
            focused as *mut std::ffi::c_void as accessibility_sys::AXUIElementRef,
            cf_selected_attr.as_CFTypeRef() as *const _,
            cf_text.as_CFTypeRef(),
        );

        CFRelease(focused);

        err == kAXErrorSuccess
    }
}

/// macOS: Returns true when any process has activated Secure Input — an IOKit
/// flag set when a password field (or Terminal "Secure Keyboard Entry") has
/// focus. While active, CGEventPost keyboard injection is silently blocked
/// system-wide by the OS kernel; there is no way to paste into any app.
/// We check before attempting so we can return a real error code rather than
/// silently succeeding with no text inserted.
#[cfg(target_os = "macos")]
fn is_secure_input_active() -> bool {
    use core_foundation::base::{CFRelease, CFTypeRef, TCFType};
    use core_foundation::string::CFString;
    use std::ffi::c_void;

    type IOService = u32;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOServiceMatching(name: *const std::ffi::c_char) -> *mut c_void;
        // IOServiceGetMatchingService takes ownership of (and releases) `matching`.
        fn IOServiceGetMatchingService(masterPort: u32, matching: *mut c_void) -> IOService;
        fn IORegistryEntryCreateCFProperty(
            entry: IOService,
            key: CFTypeRef,
            allocator: *const c_void,
            options: u32,
        ) -> CFTypeRef;
        fn IOObjectRelease(object: IOService) -> i32;
    }

    extern "C" {
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFBooleanGetTypeID() -> usize;
        fn CFBooleanGetValue(boolean: CFTypeRef) -> bool;
    }

    unsafe {
        let matching = IOServiceMatching(c"IOHIDSystem".as_ptr());
        if matching.is_null() {
            return false;
        }
        // kIOMasterPortDefault = 0; matching ref is consumed by this call.
        let service = IOServiceGetMatchingService(0, matching);
        if service == 0 {
            return false;
        }
        let key = CFString::new("HIDSecureEventInputIsActive");
        let prop = IORegistryEntryCreateCFProperty(service, key.as_CFTypeRef(), std::ptr::null(), 0);
        IOObjectRelease(service);
        if prop.is_null() {
            return false;
        }
        let result = CFGetTypeID(prop) == CFBooleanGetTypeID() && CFBooleanGetValue(prop);
        CFRelease(prop);
        result
    }
}

/// Windows: checks the foreground window's class name before attempting paste.
/// Classic cmd.exe uses "ConsoleWindowClass" and does not process Ctrl+V from
/// synthetic SendInput — it expects right-click → Paste or Win+V. Windows
/// Terminal ("CASCADIA_HOSTING_WINDOW_CLASS") does handle Ctrl+V correctly.
#[cfg(target_os = "windows")]
fn get_foreground_window_issue() -> Option<String> {
    unsafe {
        extern "system" {
            fn GetForegroundWindow() -> *mut std::ffi::c_void;
            fn GetClassNameW(hWnd: *mut std::ffi::c_void, lpClassName: *mut u16, nMaxCount: i32) -> i32;
        }

        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }

        let mut class_buf = [0u16; 256];
        let len = GetClassNameW(hwnd, class_buf.as_mut_ptr(), 256);
        if len <= 0 {
            return None;
        }

        let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
        if class_name == "ConsoleWindowClass" {
            return Some("console".to_string());
        }

        None
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::*;
    use core_foundation::{array::CFArray, base::TCFType, dictionary::CFDictionary, string::CFString};

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn TISCreateInputSourceList(properties: *const std::ffi::c_void, include_all: bool) -> *const std::ffi::c_void;
        static kTISPropertyInputSourceID: *const std::ffi::c_void;
    }

    /// Cmd+V under a layout other than the current one.
    fn command_v_in(layout_id: &str) -> Option<u16> {
        unsafe {
            let key = CFString::wrap_under_get_rule(kTISPropertyInputSourceID as _);
            let filter = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), CFString::new(layout_id).as_CFType())]);
            let list = TISCreateInputSourceList(filter.as_concrete_TypeRef() as _, true);
            if list.is_null() {
                return None;
            }
            let list: CFArray<*const std::ffi::c_void> = CFArray::wrap_under_create_rule(list as _);
            let source = *list.get(0)?;
            key_typing_v_with_command(source)
        }
    }

    #[test]
    fn command_v_follows_the_keyboard_layout() {
        // Dvorak types "k" on the ANSI V key; its "v" is the ANSI "." key.
        assert_eq!(command_v_in("com.apple.keylayout.Dvorak"), Some(47));
        for layout in [
            "com.apple.keylayout.US",
            "com.apple.keylayout.DVORAK-QWERTYCMD",
            "com.apple.keylayout.Russian",
        ] {
            assert_eq!(command_v_in(layout), Some(ANSI_V_KEY_CODE), "{layout}");
        }
    }

    #[test]
    fn remote_desktop_clients_are_recognised_by_bundle_id() {
        for bid in [
            "com.p5sys.jump.mac.viewer",        // Jump Desktop
            "com.p5sys.jump.mac.viewer.setapp", // Jump Desktop (Setapp)
            "com.microsoft.rdc.macos",          // Windows App / Microsoft Remote Desktop
            "com.apple.ScreenSharing",          // Screen Sharing (mixed case)
            "com.realvnc.vncviewer",            // RealVNC Viewer
            "com.edovia.screens.mac",           // Screens
            "com.teamviewer.TeamViewer",        // TeamViewer
        ] {
            assert!(is_remote_desktop_client(bid), "{bid}");
        }
        for bid in [
            "com.apple.Terminal",
            "com.google.Chrome",
            "com.microsoft.VSCode",
            "com.microsoft.Word",
            // Jump's own connect helper on this Mac, not a viewer of another one.
            "com.p5sys.jumpconnect",
            "",
        ] {
            assert!(!is_remote_desktop_client(bid), "{bid}");
        }
    }

    #[test]
    fn browsers_and_terminals_paste_through_the_clipboard_but_native_text_views_do_not() {
        for bid in [
            "com.google.Chrome",
            "com.apple.Terminal",
            "com.microsoft.VSCode",
            "com.apple.mail",
        ] {
            assert!(should_prefer_clipboard_paste(bid), "{bid}");
        }
        for bid in ["com.apple.TextEdit", "com.apple.finder", "com.p5sys.jump.mac.viewer"] {
            assert!(!should_prefer_clipboard_paste(bid), "{bid}");
        }
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    /// Ctrl+V must be the V virtual key: as `Key::Unicode('v')` it typed a "v"
    /// under keyboard layouts that have no Latin v (no key maps to it).
    #[test]
    fn ctrl_v_is_the_v_virtual_key_whatever_the_layout() {
        assert!(matches!(super::ctrl_v_key(), enigo::Key::Other(0x56)));
    }
}

#[cfg(test)]
mod remote_viewer_tests {
    #[test]
    fn jump_viewer_uses_remote_timing_but_connect_host_and_local_apps_do_not() {
        for name in [
            r"C:\Program Files\Jump Desktop\JumpDesktop.exe",
            "JUMPCLIENT.EXE",
            "mstsc.exe",
            "msrdc.exe",
            // Windows App (the RDP client that replaced Remote Desktop) and VNC.
            r"C:\Program Files\WindowsApps\MicrosoftCorporationII.Windows365\WindowsApp.exe",
            "vncviewer.exe",
            "rustdesk.exe",
            "AnyDesk.exe",
            "TeamViewer.exe",
            "parsecd.exe",
        ] {
            assert!(super::is_remote_desktop_executable(name), "{name}");
        }
        for name in [
            "JumpConnect.exe",
            "notepad.exe",
            "chrome.exe",
            r"C:\jumpdesktop.exe\editor.exe",
        ] {
            assert!(!super::is_remote_desktop_executable(name), "{name}");
        }
    }

    #[test]
    fn only_the_jump_viewer_needs_its_window_reactivated_to_send_the_clipboard() {
        for name in [
            r"C:\Program Files\Phase Five Systems\Jump Desktop\JumpClient.exe",
            "JumpDesktop.exe",
        ] {
            assert!(super::is_jump_viewer_executable(name), "{name}");
        }
        for name in ["JumpConnect.exe", "mstsc.exe", "msrdc.exe", "notepad.exe"] {
            assert!(!super::is_jump_viewer_executable(name), "{name}");
        }
    }
}

#[cfg(test)]
mod backend_selection_tests {
    use super::{select_text_injection_backend, TextInjectionBackend};

    #[test]
    fn wayland_prefers_uinput_then_ydotool_then_wtype_then_the_portal() {
        for uinput in [false, true] {
            for ydotool in [false, true] {
                for wtype in [false, true] {
                    for portal in [false, true] {
                        let chosen = select_text_injection_backend(Some("wayland"), uinput, ydotool, wtype, portal);
                        let expected = if uinput {
                            Some(TextInjectionBackend::UInput)
                        } else if ydotool {
                            Some(TextInjectionBackend::Ydotool)
                        } else if wtype {
                            Some(TextInjectionBackend::Wtype)
                        } else if portal {
                            Some(TextInjectionBackend::RemoteDesktopPortal)
                        } else {
                            None
                        };
                        assert_eq!(
                            chosen.ok(),
                            expected,
                            "uinput={uinput} ydotool={ydotool} wtype={wtype} portal={portal}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn x11_and_unknown_sessions_paste_with_enigo_whatever_tools_exist() {
        assert_eq!(
            select_text_injection_backend(Some("x11"), true, true, true, true),
            Ok(TextInjectionBackend::Enigo)
        );
        assert_eq!(
            select_text_injection_backend(None, true, true, true, true),
            Ok(TextInjectionBackend::Enigo)
        );
    }
}
