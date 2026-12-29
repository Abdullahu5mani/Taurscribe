//! Clipboard save/restore and the paste keystroke.
#[cfg(target_os = "macos")]
use tauri::AppHandle;

mod snapshot;

#[derive(Clone, Copy)]
pub(super) struct PasteTiming {
    pub(super) settle_ms: u64,
    /// After the keystroke, before the previous clipboard comes back.
    pub(super) restore_ms: u64,
    /// Post the modifier as its own key down/up around V (macOS only).
    /// Remote clients forward keys as scancodes, so Command has to be a real
    /// key press: a V event merely flagged with Command arrives as a plain "v".
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) modifier_chord: bool,
    /// The target is a remote desktop client: it reads the clipboard as a
    /// clipboard monitor, so the transcript isn't hidden from monitors.
    pub(super) remote_client: bool,
}

impl PasteTiming {
    pub(super) const LOCAL: Self = Self {
        settle_ms: 50,
        restore_ms: 300,
        modifier_chord: false,
        remote_client: false,
    };
    /// Remote desktop clients poll the pasteboard and send its contents to the
    /// remote machine on their own schedule, and the remote app fetches the
    /// data only when it pastes, over the network. Wait for the sync before
    /// the keystroke and keep the text on the clipboard well past it.
    pub(super) const REMOTE: Self = Self {
        settle_ms: 800,
        restore_ms: 2500,
        modifier_chord: true,
        remote_client: true,
    };
    /// Jump Desktop's Mac viewer copies the clipboard to the remote computer
    /// whole, before the keystroke arrives (measured Air to Mac mini: on the
    /// remote 0.78 s after the write, the restored text 0.14 s after the
    /// restore). The paste on the remote reads its own copy, so only the
    /// keystroke's trip needs covering; 2.5 s left the transcript pasting
    /// again and again on the remote for about 3 s.
    pub(super) const JUMP_MAC: Self = Self {
        restore_ms: 600,
        ..Self::REMOTE
    };
}

/// Whether the restored clipboard must be sent to the remote computer as well.
/// Jump's Windows viewer sends the clipboard only when its window gains focus,
/// so after the paste the remote computer kept the transcript, and every later
/// paste there gave it again. With another window in front there is nothing to
/// do: going back to the viewer gives it focus.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))] // used on Windows and in tests
pub(super) fn sends_restored_clipboard(nudge_clipboard: bool, restored: bool, viewer_in_front: bool) -> bool {
    nudge_clipboard && restored && viewer_in_front
}

/// Whether a paste is waiting to put the user's clipboard back, and whether
/// the last one did. The overlay says "Clipboard restored" once it has.
static RESTORE_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static RESTORED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A paste has written the transcript and still owes the user's clipboard.
pub(crate) fn restore_pending() -> bool {
    RESTORE_PENDING.load(std::sync::atomic::Ordering::SeqCst)
}

/// Whether the last paste put the user's clipboard back; reading clears it.
pub(crate) fn take_restored() -> bool {
    RESTORED.swap(false, std::sync::atomic::Ordering::SeqCst)
}

fn clipboard_lock() -> std::sync::MutexGuard<'static, ()> {
    super::CLIPBOARD_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The user copied something from Taurscribe: a paste's restore and its watch
/// for the transcript coming back must leave it. Call with the clipboard lock held.
pub(super) fn user_copied() {
    snapshot::forget_pending();
    snapshot::stop_echo_watch();
}

/// Pastes run one at a time, so a second paste saves the user's clipboard
/// rather than the first paste's transcript.
static PASTE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Owns `target` and runs `restore` on it once: when `finish` is called, or
/// when it is dropped (an early return or `?`), unless `keep` said not to.
pub(crate) struct RestoreOnDrop<C> {
    target: C,
    restore: Option<Restore<C>>,
}

type Restore<C> = Box<dyn FnOnce(&mut C)>;

impl<C> RestoreOnDrop<C> {
    pub(crate) fn new(target: C, restore: impl FnOnce(&mut C) + 'static) -> Self {
        Self {
            target,
            restore: Some(Box::new(restore)),
        }
    }

    /// Restores now.
    pub(crate) fn finish(mut self) {
        if let Some(restore) = self.restore.take() {
            restore(&mut self.target);
        }
    }

    /// Leaves the target as it is (someone else's newer content is on it).
    #[cfg(test)]
    pub(crate) fn keep(mut self) {
        self.restore = None;
    }
}

impl<C> std::ops::Deref for RestoreOnDrop<C> {
    type Target = C;
    fn deref(&self) -> &C {
        &self.target
    }
}

impl<C> std::ops::DerefMut for RestoreOnDrop<C> {
    fn deref_mut(&mut self) -> &mut C {
        &mut self.target
    }
}

impl<C> Drop for RestoreOnDrop<C> {
    fn drop(&mut self) {
        if let Some(restore) = self.restore.take() {
            restore(&mut self.target);
        }
    }
}

/// One clipboard paste: save what was there, write the transcript, run
/// `keystroke`, then put the previous clipboard back unless a newer one arrived.
pub(super) fn paste_clipboard(
    text: &str,
    timing: PasteTiming,
    nudge_clipboard: bool,
    on_pasted: Option<&dyn Fn()>,
    keystroke: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    #[cfg(not(target_os = "windows"))]
    let _ = nudge_clipboard;

    let _paste = PASTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Classic cmd.exe ("ConsoleWindowClass") does not process Ctrl+V from
    // synthetic SendInput. Detect it before the clipboard is touched.
    #[cfg(target_os = "windows")]
    if let Some(reason) = get_foreground_window_issue() {
        return Err(reason);
    }

    #[cfg(target_os = "windows")]
    wait_for_windows_modifiers()?;

    // CLIPBOARD_LOCK covers only clipboard reads and writes, not the sleeps
    // and the keystroke, so a Copy isn't stuck behind a slow paste.
    let writing = clipboard_lock();
    let clipboard = match arboard::Clipboard::new() {
        Ok(c) => c,
        Err(e) => {
            log::warn!("[INSERT] Clipboard init failed: {}", e);
            return Err(format!("clipboard_init:{e}"));
        }
    };
    // Saves every format on the clipboard, then writes the transcript marked
    // so clipboard managers and the clipboard history skip it.
    if let Err(e) = snapshot::write_transcript(text, timing.remote_client) {
        log::warn!("[INSERT] Failed to set clipboard: {}", e);
        return Err(format!("clipboard_set:{e}"));
    }
    // From here every return, the `?` on the paste keystroke included, puts
    // the previous clipboard back (unless something newer was copied). The
    // arboard handle stays open until then: on X11 it serves the transcript.
    RESTORED.store(false, std::sync::atomic::Ordering::SeqCst);
    RESTORE_PENDING.store(true, std::sync::atomic::Ordering::SeqCst);
    let clipboard = RestoreOnDrop::new(clipboard, |_: &mut arboard::Clipboard| {
        let _guard = clipboard_lock();
        let restored = snapshot::restore_pending();
        RESTORED.store(restored, std::sync::atomic::Ordering::SeqCst);
        RESTORE_PENDING.store(false, std::sync::atomic::Ordering::SeqCst);
    });
    drop(writing);

    #[cfg(target_os = "windows")]
    log::info!(
        "[INSERT] Pasting into {} (settle {} ms, restore {} ms{})",
        foreground_executable()
            .unwrap_or_default()
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("unknown app"),
        timing.settle_ms,
        timing.restore_ms,
        if nudge_clipboard { ", Jump clipboard nudge" } else { "" }
    );

    let settle = || {
        // Jump's viewer sends the clipboard only when its window gains focus;
        // the wait (remote timing) covers the trip to the remote computer.
        #[cfg(target_os = "windows")]
        if nudge_clipboard {
            nudge_viewer_clipboard_sync();
        }
        // Give the pasteboard server (pbs) time to propagate the write to other
        // processes. 10 ms was too tight for heavy apps (Word, Excel, Outlook)
        // that validate the pasteboard change count before reading on Cmd+V.
        std::thread::sleep(std::time::Duration::from_millis(timing.settle_ms));
    };
    settle();

    // Another app, or the remote session's clipboard sync, may have replaced
    // the transcript meanwhile. Put it back; what replaced it is then what the
    // restore brings back.
    #[cfg(target_os = "windows")]
    if !keep_transcript(
        || {
            let _guard = clipboard_lock();
            snapshot::holds_transcript()
        },
        || {
            log::info!("[INSERT] The clipboard changed before Ctrl+V; writing the transcript again");
            let written = {
                let _guard = clipboard_lock();
                snapshot::write_transcript(text, timing.remote_client)
            };
            written.map(|()| settle())
        },
    )? {
        log::warn!("[INSERT] The clipboard kept changing before Ctrl+V");
        snapshot::forget_pending();
        return Err(
            "Another application changed the clipboard before paste. Your transcript is kept in Taurscribe.".into(),
        );
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let target = PasteTarget::in_front();
    keystroke()?;

    if let Some(on_pasted) = on_pasted {
        on_pasted();
    }
    // 150 ms was too short for heavy apps (Word, LibreOffice) that process
    // paste asynchronously through their own undo/format pipeline.
    wait_to_restore(timing);
    // A frozen app has not read the clipboard yet: restoring now would paste
    // the user's old text there instead of the transcript.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if target.was_frozen() {
        wait_to_restore(timing);
    }
    // Jump clipboard sync or a user's new Copy takes precedence over restoring stale data.
    clipboard.finish();
    #[cfg(target_os = "windows")]
    if sends_restored_clipboard(
        nudge_clipboard,
        RESTORED.load(std::sync::atomic::Ordering::SeqCst),
        PasteTarget::in_front().0 == target.0,
    ) {
        // Taking focus away releases held keys on the remote computer, so let
        // a shortcut being typed there finish first. Keys held longer are the
        // next dictation's hotkey, whose own paste sends the clipboard.
        if wait_for_windows_modifiers().is_ok() {
            nudge_viewer_clipboard_sync();
            log::info!("[INSERT] Sent the previous clipboard to the remote computer too");
        }
    }
    Ok(())
}

/// The time the app in front gets to read the transcript. A remote computer may
/// send the transcript back on top of what the user copies meanwhile, so a
/// remote paste keeps track of that copy.
fn wait_to_restore(timing: PasteTiming) {
    let wait = std::time::Duration::from_millis(timing.restore_ms);
    if !timing.remote_client {
        return std::thread::sleep(wait);
    }
    let until = std::time::Instant::now() + wait;
    while std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(50));
        let _guard = clipboard_lock();
        snapshot::follow_user_copy();
    }
}

/// Whether the transcript is on the clipboard for the keystroke, writing it
/// again (at most twice) when something replaced it.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))] // used on Windows and in tests
pub(super) fn keep_transcript(
    mut holds: impl FnMut() -> bool,
    mut write_again: impl FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    for _ in 0..2 {
        if holds() {
            return Ok(true);
        }
        write_again()?;
    }
    Ok(holds())
}

/// Puts back the clipboard a paste in progress saved. Exit cleanup calls it so
/// quitting during the restore wait doesn't leave the transcript behind.
pub(crate) fn restore_pending_clipboard() {
    let _guard = clipboard_lock();
    snapshot::restore_pending();
    RESTORE_PENDING.store(false, std::sync::atomic::Ordering::SeqCst);
    // Linux: drop the app's clipboard handle so arboard hands what we serve
    // to a running clipboard manager before the process goes.
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    super::release_persistent_clipboard();
}

#[cfg(target_os = "macos")]
pub(super) fn paste_macos(
    app: &AppHandle,
    text: &str,
    timing: PasteTiming,
    on_pasted: &dyn Fn(),
) -> Result<(), String> {
    let paste_key = crate::dictation::context::on_main_thread(app, command_v_key_code).unwrap_or(ANSI_V_KEY_CODE);
    let keystroke = move || {
        if timing.modifier_chord {
            simulate_cmd_v_chord(paste_key)
        } else {
            simulate_cmd_v_cgevent(paste_key)
        }
    };
    paste_clipboard(text, timing, false, Some(on_pasted), &keystroke)
}

/// The app a paste goes to: a process on macOS, a window on Windows.
#[cfg(any(target_os = "macos", target_os = "windows"))]
struct PasteTarget(isize);

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl PasteTarget {
    /// How long a frozen app may keep the user's own clipboard waiting.
    const LIMIT_SECS: u32 = 10;

    /// Waits until the app handles events again. Returns whether it had to
    /// wait: the paste keystroke is then still in the app's queue.
    fn was_frozen(&self) -> bool {
        let asked = std::time::Instant::now();
        self.wait_for_answer();
        let waited = asked.elapsed();
        let frozen = waited >= std::time::Duration::from_millis(50);
        if frozen {
            log::info!("[INSERT] The app in front took {} ms to respond", waited.as_millis());
        }
        frozen
    }

    #[cfg(target_os = "macos")]
    fn in_front() -> Self {
        Self(super::frontmost_pid().unwrap_or(0) as isize)
    }

    #[cfg(target_os = "macos")]
    fn wait_for_answer(&self) {
        use accessibility_sys::{
            AXUIElementCopyAttributeValue, AXUIElementCreateApplication, AXUIElementSetMessagingTimeout,
        };
        use core_foundation::{
            base::{CFRelease, CFTypeRef, TCFType},
            string::CFString,
        };
        if self.0 <= 0 {
            return;
        }
        let role = CFString::new("AXRole");
        // Apps answer accessibility questions on their main thread.
        unsafe {
            let app = AXUIElementCreateApplication(self.0 as i32);
            if app.is_null() {
                return;
            }
            AXUIElementSetMessagingTimeout(app, Self::LIMIT_SECS as f32);
            let mut value: CFTypeRef = std::ptr::null();
            AXUIElementCopyAttributeValue(app, role.as_CFTypeRef() as *const _, &mut value);
            if !value.is_null() {
                CFRelease(value);
            }
            CFRelease(app as CFTypeRef);
        }
    }

    #[cfg(target_os = "windows")]
    fn in_front() -> Self {
        #[link(name = "user32")]
        extern "system" {
            fn GetForegroundWindow() -> *mut std::ffi::c_void;
        }
        Self(unsafe { GetForegroundWindow() } as isize)
    }

    #[cfg(target_os = "windows")]
    fn wait_for_answer(&self) {
        use std::ffi::c_void;
        #[link(name = "user32")]
        extern "system" {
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
        const WM_NULL: u32 = 0;
        const SMTO_NORMAL: u32 = 0;
        let mut result = 0;
        unsafe {
            SendMessageTimeoutW(
                self.0 as _,
                WM_NULL,
                0,
                0,
                SMTO_NORMAL,
                Self::LIMIT_SECS * 1000,
                &mut result,
            )
        };
    }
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

/// Presses Ctrl+V, or Shift+Insert, in the window in front.
#[cfg(target_os = "windows")]
pub(crate) fn simulate_windows_paste(shift_insert: bool) -> Result<(), String> {
    use enigo::{Direction, Enigo, Key, Keyboard, Settings};
    let (modifier, key) = if shift_insert {
        (Key::LShift, Key::Insert)
    } else {
        (Key::LControl, ctrl_v_key())
    };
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
    keyboard.key(modifier, Direction::Press).map_err(|e| {
        format!("Windows rejected the paste shortcut: {e}. The target may be running as administrator.")
    })?;
    std::thread::sleep(std::time::Duration::from_millis(20));
    let paste = keyboard.key(key, Direction::Press);
    std::thread::sleep(std::time::Duration::from_millis(60));
    // Always release both keys, including when an earlier SendInput fails.
    let release_key = keyboard.key(key, Direction::Release);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let release = keyboard.key(modifier, Direction::Release);
    paste.map_err(|e| format!("Windows rejected paste: {e}. The target may be running as administrator."))?;
    release_key.map_err(|e| format!("Windows could not release the paste key: {e}"))?;
    release.map_err(|e| format!("Windows could not release the paste shortcut: {e}"))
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
pub(super) fn simulate_enigo_ctrl_v() -> Result<(), String> {
    use enigo::{Direction, Enigo, Key, Keyboard, Settings};
    let mut enigo = match Enigo::new(&Settings::default()) {
        Ok(e) => e,
        Err(e) => {
            log::warn!("[INSERT] Enigo init failed: {:?}", e);
            return Err(format!("enigo_init:{e:?}"));
        }
    };
    enigo
        .key(Key::Control, Direction::Press)
        .map_err(|e| format!("enigo_ctrl_press:{e:?}"))?;
    std::thread::sleep(std::time::Duration::from_millis(20));
    let paste = enigo.key(ctrl_v_key(), Direction::Press);
    // Always release both keys, including when an earlier press fails.
    let release_v = enigo.key(ctrl_v_key(), Direction::Release);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let release_ctrl = enigo.key(Key::Control, Direction::Release);
    paste.map_err(|e| format!("enigo_v_press:{e:?}"))?;
    release_v.map_err(|e| format!("enigo_v_release:{e:?}"))?;
    release_ctrl.map_err(|e| format!("enigo_ctrl_release:{e:?}"))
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
        if super::elevation::refuses_our_keys(hwnd) {
            return Some("elevated".to_string());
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
mod restore_on_drop_tests {
    use super::RestoreOnDrop;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A stand-in clipboard: the restore writes "previous" and logs it.
    fn guard(log: &Rc<RefCell<Vec<&'static str>>>) -> RestoreOnDrop<&'static str> {
        let log = log.clone();
        RestoreOnDrop::new("transcript", move |c: &mut &'static str| {
            *c = "previous";
            log.borrow_mut().push(c);
        })
    }

    #[test]
    fn the_previous_clipboard_comes_back_when_the_paste_fails() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let keystroke = || -> Result<(), String> { Err("paste keystroke failed".into()) };
        let paste = || -> Result<(), String> {
            let clipboard = guard(&log);
            assert_eq!(*clipboard, "transcript");
            keystroke()?;
            clipboard.finish();
            Ok(())
        };
        assert!(paste().is_err());
        assert_eq!(*log.borrow(), ["previous"]);
    }

    #[test]
    fn finish_restores_once_and_keep_leaves_newer_content() {
        let log = Rc::new(RefCell::new(Vec::new()));
        guard(&log).finish();
        assert_eq!(
            *log.borrow(),
            ["previous"],
            "finish restores; the drop after it doesn't again"
        );
        guard(&log).keep();
        assert_eq!(*log.borrow(), ["previous"], "keep never restores");
    }
}
