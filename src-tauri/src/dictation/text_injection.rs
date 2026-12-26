//! Paste into the focused app.
//!
//! macOS matches a lowercased bundle id by `starts_with`. Windows matches the
//! executable file name exactly. Unknown macOS apps are inserted with
//! Accessibility; unknown Windows apps are pasted. Linux walks the tier slice.

mod clipboard;

#[cfg(target_os = "windows")]
mod elevation;

mod linux;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInjectionBackend {
    UInput,
    Ydotool,
    Wtype,
    RemoteDesktopPortal,
    Enigo,
}

#[cfg(test)]
pub(crate) use linux::uinput_abi_sizes;
pub use linux::{is_wayland_session, select_text_injection_backend};

#[cfg(target_os = "windows")]
pub(crate) use clipboard::foreground_executable;
pub(crate) use clipboard::restore_pending_clipboard;
pub(crate) use clipboard::{restore_pending as clipboard_restore_pending, take_restored as take_clipboard_restored};

pub static CLIPBOARD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Puts `text` on the system clipboard for a Copy button. The WebView's own
/// clipboard can refuse ("NotAllowedError"), so copies go through here.
#[tauri::command]
pub async fn copy_text_to_clipboard(text: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || copy_text(text))
        .await
        .map_err(|e| e.to_string())?
}

/// Copies `text` because the user asked for it (a Copy button, the tray), so a
/// recent paste neither replaces it with the older clipboard nor takes it for
/// the transcript a remote desktop sent back.
pub(crate) fn copy_text(text: String) -> Result<(), String> {
    // Don't write in the middle of a paste's save/set/restore.
    let _guard = CLIPBOARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Linux keeps one handle open: dropping it would stop serving the copy.
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    with_persistent_clipboard(|clipboard| clipboard.set_text(text)).map_err(|e| match e {
        Init(e) => format!("The clipboard isn't available: {e}"),
        Op(e) => format!("Couldn't put the text on the clipboard: {e}"),
    })?;
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    arboard::Clipboard::new()
        .map_err(|e| format!("The clipboard isn't available: {e}"))?
        .set_text(text)
        .map_err(|e| format!("Couldn't put the text on the clipboard: {e}"))?;
    clipboard::user_copied();
    Ok(())
}

/// Why a [`with_persistent_clipboard`] call failed: opening the handle, or the
/// operation itself.
#[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PersistentClipboardError<E> {
    Init(E),
    Op(E),
}
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use PersistentClipboardError::{Init, Op};

/// Returns the value in `slot`, creating it with `init` the first time. A
/// failed `init` leaves `slot` empty so the next call tries again.
#[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
pub(crate) fn reuse_or_init<T, E>(slot: &mut Option<T>, init: impl FnOnce() -> Result<T, E>) -> Result<&mut T, E> {
    match slot {
        Some(value) => Ok(value),
        None => Ok(slot.insert(init()?)),
    }
}

/// Linux: one arboard handle for the life of the app. On X11 (and Wayland)
/// the clipboard is served by the app that set it, and arboard stops serving
/// it when its last handle is dropped. A handle per write made the transcript
/// vanish before Ctrl+V, and the restored clipboard right after the restore,
/// whenever no clipboard manager was running. Call with `CLIPBOARD_LOCK` held.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn with_persistent_clipboard<R>(
    f: impl FnOnce(&mut arboard::Clipboard) -> Result<R, arboard::Error>,
) -> Result<R, PersistentClipboardError<arboard::Error>> {
    let mut slot = PERSISTENT_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    let clipboard = reuse_or_init(&mut slot, arboard::Clipboard::new).map_err(Init)?;
    f(clipboard).map_err(Op)
}

/// Exit: drops the persistent handle (arboard then offers its content to a
/// clipboard manager). Call with `CLIPBOARD_LOCK` held.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn release_persistent_clipboard() {
    PERSISTENT_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).take();
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
static PERSISTENT_CLIPBOARD: std::sync::Mutex<Option<arboard::Clipboard>> = std::sync::Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PastePlan {
    Insert,
    Paste,
    PasteAndWait,
}

#[derive(Clone, Copy)]
struct AppPaste {
    prefix: &'static str,
    plan: PastePlan,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    nudge_clipboard: bool,
}

/// `PasteAndWait` rows are listed before `Paste` rows. The first match wins.
const APP_PASTE: &[AppPaste] = &[
    AppPaste {
        prefix: "com.p5sys.jump.",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.microsoft.rdc.",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.apple.screensharing",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.edovia.screens",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.realvnc.vncviewer",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.2x.client.mac",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.lemonmojo.royaltsx",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.citrix.receiver",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.vmware.horizon",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.teamviewer.teamviewer",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.philandro.anydesk",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.carriez.rustdesk",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "tv.parsec.www",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.splashtop.",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "jumpdesktop.exe",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: true,
    },
    AppPaste {
        prefix: "jumpclient.exe",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: true,
    },
    AppPaste {
        prefix: "jumpdesktopviewer.exe",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: true,
    },
    AppPaste {
        prefix: "mstsc.exe",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "msrdc.exe",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "windowsapp.exe",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "rustdesk.exe",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "anydesk.exe",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "teamviewer.exe",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "vncviewer.exe",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "parsecd.exe",
        plan: PastePlan::PasteAndWait,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.google.chrome",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "org.mozilla.firefox",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.apple.safari",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "company.thebrowser.browser",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.brave.browser",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.operasoftware.opera",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.vivaldi.vivaldi",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.microsoft.edgemac",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "org.chromium.chromium",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "app.zen-browser",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.kagi.kagimacos",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.naver.whale",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.apple.terminal",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.googlecode.iterm2",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.github.wez.wezterm",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "org.alacritty",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "net.kovidgoyal.kitty",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.microsoft.vscode",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.tinyspeck.slackmacgap",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.hnc.discord",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "notion.id",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "md.obsidian",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "net.whatsapp.whatsapp",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.evernote.evernote",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "abnerworks.typora",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.todesktop",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.github.atom",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "org.zotero.zotero",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.superhuman",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.goodnotesapp",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.sublimetext",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.apple.mail",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.apple.mobilesms",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "us.zoom.xos",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.raycast.macos",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "net.shinyfrog.bear",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.ulyssesapp.mac",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.apple.notes",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.apple.iwork.pages",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.microsoft.word",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.microsoft.excel",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.microsoft.outlook",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    // Taurscribe itself: its web view accepts an Accessibility insert and shows nothing.
    AppPaste {
        prefix: "taurscribe",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.ideasoncanvas",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
    AppPaste {
        prefix: "com.adobe.indesign",
        plan: PastePlan::Paste,
        nudge_clipboard: false,
    },
];

fn macos_row(bundle_id: &str) -> AppPaste {
    let bid = bundle_id.to_lowercase();
    APP_PASTE
        .iter()
        .copied()
        .find(|row| !row.prefix.ends_with(".exe") && bid.starts_with(row.prefix))
        .unwrap_or(AppPaste {
            prefix: "",
            plan: PastePlan::Insert,
            nudge_clipboard: false,
        })
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn windows_row(path: &str) -> AppPaste {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path).to_ascii_lowercase();
    APP_PASTE
        .iter()
        .copied()
        .find(|row| row.prefix.ends_with(".exe") && name == row.prefix)
        .unwrap_or(AppPaste {
            prefix: "",
            plan: PastePlan::Paste,
            nudge_clipboard: false,
        })
}

/// Whether the window in front shows another computer (Jump, Remote Desktop…),
/// which gets the keys pressed here.
#[cfg(target_os = "windows")]
pub(crate) fn remote_viewer_in_front() -> bool {
    is_remote_viewer(&foreground_executable().unwrap_or_default())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn is_remote_viewer(path: &str) -> bool {
    windows_row(path).plan == PastePlan::PasteAndWait
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn windows_timing(path: &str) -> clipboard::PasteTiming {
    if is_remote_viewer(path) {
        clipboard::PasteTiming::REMOTE
    } else {
        clipboard::PasteTiming {
            restore_ms: 800,
            ..clipboard::PasteTiming::LOCAL
        }
    }
}

#[cfg(test)]
fn should_prefer_clipboard_paste(bid: &str) -> bool {
    macos_row(bid).plan == PastePlan::Paste
}

/// Jump Desktop's Mac viewer, measured to need a far shorter clipboard hold
/// than other remote desktop clients (see `PasteTiming::JUMP_MAC`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn is_jump_viewer(bid: &str) -> bool {
    bid.to_lowercase().starts_with("com.p5sys.jump.")
}

#[cfg(test)]
fn is_remote_desktop_client(bid: &str) -> bool {
    macos_row(bid).plan == PastePlan::PasteAndWait
}

use tauri::AppHandle;

/// Inserts `text` into the focused app. `on_pasted` runs once the text has
/// been sent, before the clipboard is restored.
pub(crate) fn insert_text(app: &AppHandle, text: &str, on_pasted: &dyn Fn()) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return insert_macos(app, text, on_pasted);
    #[cfg(target_os = "windows")]
    return insert_windows(text, on_pasted);
    #[cfg(target_os = "linux")]
    {
        let _ = (app, on_pasted);
        return linux::insert(text);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    clipboard::paste_clipboard(
        text,
        clipboard::PasteTiming::LOCAL,
        false,
        Some(on_pasted),
        &clipboard::simulate_enigo_ctrl_v,
    )
}

#[cfg(target_os = "macos")]
fn insert_macos(app: &AppHandle, text: &str, on_pasted: &dyn Fn()) -> Result<(), String> {
    // Secure Input blocks CGEventPost for every app. Report it before any paste.
    if is_secure_input_active() {
        log::warn!("[INSERT] Secure input is active — aborting keyboard injection");
        return Err("secure_input".to_string());
    }
    let front = frontmost_bundle_id();
    if let Some(bid) = front.as_deref() {
        log::info!("[INSERT] Frontmost app bundle ID: {}", bid);
    }
    let row = macos_row(front.as_deref().unwrap_or(""));
    match row.plan {
        PastePlan::PasteAndWait => {
            log::info!("[INSERT] Remote desktop client detected — pasting through the remote session");
            let timing = if front.as_deref().is_some_and(is_jump_viewer) {
                clipboard::PasteTiming::JUMP_MAC
            } else {
                clipboard::PasteTiming::REMOTE
            };
            clipboard::paste_macos(app, text, timing, on_pasted)
        }
        PastePlan::Paste => {
            log::info!("[INSERT] Browser/web app detected — using clipboard+Cmd+V directly");
            clipboard::paste_macos(app, text, clipboard::PasteTiming::LOCAL, on_pasted)
        }
        PastePlan::Insert => insert_with_accessibility(app, text, on_pasted),
    }
}

#[cfg(target_os = "macos")]
fn insert_with_accessibility(app: &AppHandle, text: &str, on_pasted: &dyn Fn()) -> Result<(), String> {
    // After the hotkey is released, the OS needs a moment to settle focus
    // back on the target app's text field. Without this delay,
    // AXFocusedUIElement often returns null or a stale element.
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
    clipboard::paste_macos(app, text, clipboard::PasteTiming::LOCAL, on_pasted)
}

#[cfg(target_os = "windows")]
fn insert_windows(text: &str, on_pasted: &dyn Fn()) -> Result<(), String> {
    let front = foreground_executable().unwrap_or_default();
    clipboard::paste_clipboard(
        text,
        windows_timing(&front),
        windows_row(&front).nudge_clipboard,
        Some(on_pasted),
        &clipboard::simulate_windows_ctrl_v,
    )
}

/// The frontmost app's bundle id. Runs on Tokio blocking workers, which have
/// no autorelease pool of their own: the NSRunningApplication and NSString it
/// gets back are drained here instead of piling up on the worker.
#[cfg(target_os = "macos")]
pub(crate) fn frontmost_bundle_id() -> Option<String> {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use std::ffi::CStr;
    objc2::rc::autoreleasepool(|_| unsafe {
        let workspace: *mut AnyObject = msg_send![AnyClass::get(c"NSWorkspace")?, sharedWorkspace];
        let app: *mut AnyObject = msg_send![workspace.as_ref()?, frontmostApplication];
        let bundle_id: *mut AnyObject = msg_send![app.as_ref()?, bundleIdentifier];
        let utf8: *const std::ffi::c_char = msg_send![bundle_id.as_ref()?, UTF8String];
        // The bytes belong to the pool: copy them out before it drains.
        (!utf8.is_null()).then(|| CStr::from_ptr(utf8).to_string_lossy().into_owned())
    })
}

/// The frontmost app's process id (see `frontmost_bundle_id` for the pool).
#[cfg(target_os = "macos")]
fn frontmost_pid() -> Option<i32> {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    objc2::rc::autoreleasepool(|_| unsafe {
        let workspace: *mut AnyObject = msg_send![AnyClass::get(c"NSWorkspace")?, sharedWorkspace];
        let app: *mut AnyObject = msg_send![workspace.as_ref()?, frontmostApplication];
        Some(msg_send![app.as_ref()?, processIdentifier])
    })
}

/// macOS only: Insert text at the cursor via the Accessibility API.
/// Uses kAXSelectedTextAttribute — replaces the current selection or
/// inserts at the caret if nothing is selected. Avoids clipboard entirely.
/// Requires Accessibility permission in System Settings → Privacy & Security.
#[cfg(target_os = "macos")]
fn ax_insert(text: &str) -> bool {
    use accessibility_sys::{
        kAXErrorSuccess, AXUIElementCopyAttributeValue, AXUIElementCreateSystemWide, AXUIElementSetAttributeValue,
        AXUIElementSetMessagingTimeout,
    };
    use core_foundation::{
        base::{CFRelease, CFTypeRef, TCFType},
        string::CFString,
    };

    const AX_MESSAGING_TIMEOUT_SECS: f32 = 0.15;
    unsafe {
        let system = AXUIElementCreateSystemWide();
        if system.is_null() {
            return false;
        }
        AXUIElementSetMessagingTimeout(system, AX_MESSAGING_TIMEOUT_SECS);

        let cf_focused_attr = CFString::new("AXFocusedUIElement");
        let mut focused: CFTypeRef = std::ptr::null();
        let err = AXUIElementCopyAttributeValue(system, cf_focused_attr.as_CFTypeRef() as *const _, &mut focused);

        CFRelease(system as CFTypeRef);

        if err != kAXErrorSuccess || focused.is_null() {
            return false;
        }
        // An app can answer AXFocusedUIElement with any CF type; treating a
        // non-element as an AXUIElementRef would read the wrong object.
        if !is_ax_element(focused) {
            CFRelease(focused);
            return false;
        }

        let focused_el = focused as *mut std::ffi::c_void as accessibility_sys::AXUIElementRef;
        AXUIElementSetMessagingTimeout(focused_el, AX_MESSAGING_TIMEOUT_SECS);

        let cf_text = CFString::new(text);
        let cf_selected_attr = CFString::new("AXSelectedText");
        let err = AXUIElementSetAttributeValue(
            focused_el,
            cf_selected_attr.as_CFTypeRef() as *const _,
            cf_text.as_CFTypeRef(),
        );

        CFRelease(focused);

        err == kAXErrorSuccess
    }
}

/// True when `value` is a non-null AXUIElement.
#[cfg(target_os = "macos")]
pub(crate) fn is_ax_element(value: core_foundation::base::CFTypeRef) -> bool {
    use accessibility_sys::AXUIElementGetTypeID;
    use core_foundation::base::CFGetTypeID;
    !value.is_null() && unsafe { CFGetTypeID(value) == AXUIElementGetTypeID() }
}

/// macOS: Returns true when any process has activated Secure Input, which a
/// password field (or Terminal "Secure Keyboard Entry") does while it has
/// focus. While active, CGEventPost keyboard injection is silently blocked
/// system-wide by the OS kernel; there is no way to paste into any app.
/// We check before attempting so we can return a real error code rather than
/// silently succeeding with no text inserted. Asks the system itself: the
/// IOHIDSystem "HIDSecureEventInputIsActive" property read here before is no
/// longer published, so a password field was never noticed.
#[cfg(target_os = "macos")]
fn is_secure_input_active() -> bool {
    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn IsSecureEventInputEnabled() -> u8;
    }
    unsafe { IsSecureEventInputEnabled() != 0 }
}

#[cfg(test)]
mod paste_plan_tests {
    use super::{is_remote_desktop_client, should_prefer_clipboard_paste, windows_row, PastePlan};

    /// Our own window is a web view: it answers "inserted" to Accessibility and
    /// shows nothing, so a dictation into it (setup's last page) was lost.
    #[test]
    fn dictating_into_taurscribes_own_window_pastes() {
        let config: serde_json::Value = serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        let own = config["identifier"].as_str().unwrap();
        assert!(should_prefer_clipboard_paste(own), "{own}");
    }

    #[test]
    fn remote_desktop_clients_are_recognised_by_bundle_id() {
        for bid in [
            "com.p5sys.jump.mac.viewer",
            "com.p5sys.jump.mac.viewer.setapp",
            "com.microsoft.rdc.macos",
            "com.apple.ScreenSharing",
            "com.realvnc.vncviewer",
            "com.edovia.screens.mac",
            "com.teamviewer.TeamViewer",
        ] {
            assert!(is_remote_desktop_client(bid), "{bid}");
        }
        for bid in [
            "com.apple.Terminal",
            "com.google.Chrome",
            "com.microsoft.VSCode",
            "com.microsoft.Word",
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

    #[test]
    fn chrome_editors_chat_and_word_paste_from_the_clipboard() {
        for bid in [
            "com.google.Chrome",
            "com.microsoft.VSCode",
            "com.tinyspeck.slackmacgap",
            "us.zoom.xos",
            "com.microsoft.Word",
        ] {
            assert!(should_prefer_clipboard_paste(bid), "{bid}");
        }
        assert!(!should_prefer_clipboard_paste("com.taurscribe.scratchpad"));
    }

    #[test]
    fn jump_and_microsoft_remote_desktop_wait_on_the_longer_clipboard_delay() {
        for bid in [
            "com.p5sys.jump.",
            "com.p5sys.jump.mac.viewer",
            "com.microsoft.rdc.",
            "com.microsoft.rdc.macos",
        ] {
            assert!(is_remote_desktop_client(bid), "{bid}");
        }
        assert!(!is_remote_desktop_client("com.google.Chrome"));
        let remote = super::clipboard::PasteTiming::REMOTE;
        let local = super::clipboard::PasteTiming::LOCAL;
        assert_eq!(remote.settle_ms, 800);
        assert_eq!(remote.restore_ms, 2_500);
        assert!(remote.modifier_chord);
        assert!(remote.settle_ms > local.settle_ms);
        assert!(remote.restore_ms > local.restore_ms);
    }

    #[test]
    fn jump_on_the_mac_restores_the_clipboard_sooner_than_other_remote_clients() {
        let jump = super::clipboard::PasteTiming::JUMP_MAC;
        let remote = super::clipboard::PasteTiming::REMOTE;
        assert_eq!(jump.restore_ms, 600);
        assert_eq!(jump.settle_ms, remote.settle_ms);
        assert!(jump.modifier_chord && jump.remote_client);
        assert!(super::is_jump_viewer("com.p5sys.jump.mac.viewer.web"));
        assert!(super::is_jump_viewer("com.p5sys.jump.mac.viewer"));
        for other in [
            "com.microsoft.rdc.macos",
            "com.apple.ScreenSharing",
            "com.p5sys.jumpconnect",
        ] {
            assert!(!super::is_jump_viewer(other), "{other}");
        }
    }

    #[test]
    fn the_restored_clipboard_is_sent_to_the_remote_computer_only_through_jump_in_front() {
        use super::clipboard::sends_restored_clipboard;
        assert!(sends_restored_clipboard(true, true, true));
        assert!(!sends_restored_clipboard(false, true, true), "not Jump");
        assert!(!sends_restored_clipboard(true, false, true), "newer content was copied");
        assert!(
            !sends_restored_clipboard(true, true, false),
            "the user switched windows"
        );
    }

    /// Pasting into Jump gave the old clipboard, or nothing: it was pasted on
    /// the ordinary timing, before Jump had sent the transcript across.
    #[test]
    fn pasting_into_jump_waits_for_the_remote_computer_and_other_apps_do_not() {
        for jump in ["JumpClient.exe", r"C:\Program Files\Jump Desktop\JumpDesktop.exe"] {
            let timing = super::windows_timing(jump);
            assert_eq!((timing.settle_ms, timing.restore_ms), (800, 2_500), "{jump}");
            assert!(timing.remote_client, "{jump}: Jump must see the transcript");
            assert!(
                windows_row(jump).nudge_clipboard,
                "{jump}: gets the old clipboard back too"
            );
        }
        let notepad = super::windows_timing("notepad.exe");
        assert_eq!((notepad.settle_ms, notepad.restore_ms), (50, 800));
        assert!(!notepad.remote_client && !windows_row("notepad.exe").nudge_clipboard);
    }

    #[test]
    fn a_transcript_replaced_before_the_keystroke_is_written_again() {
        use super::clipboard::keep_transcript;
        let run = |answers: &[bool]| {
            let mut answers = answers.iter().copied();
            let mut writes = 0;
            let kept = keep_transcript(
                || answers.next().unwrap(),
                || {
                    writes += 1;
                    Ok(())
                },
            );
            (kept.unwrap(), writes)
        };
        assert_eq!(run(&[true]), (true, 0));
        assert_eq!(run(&[false, true]), (true, 1));
        assert_eq!(run(&[false, false, true]), (true, 2));
        assert_eq!(run(&[false, false, false]), (false, 2));
        assert!(keep_transcript(|| false, || Err("busy".into())).is_err());
    }

    #[test]
    fn jump_viewer_uses_remote_timing_but_connect_host_and_local_apps_do_not() {
        for name in [
            r"C:\Program Files\Jump Desktop\JumpDesktop.exe",
            "JUMPCLIENT.EXE",
            "mstsc.exe",
            "msrdc.exe",
            r"C:\Program Files\WindowsApps\MicrosoftCorporationII.Windows365\WindowsApp.exe",
            "vncviewer.exe",
            "rustdesk.exe",
            "AnyDesk.exe",
            "TeamViewer.exe",
            "parsecd.exe",
        ] {
            assert_eq!(windows_row(name).plan, PastePlan::PasteAndWait, "{name}");
        }
        for name in [
            "JumpConnect.exe",
            "notepad.exe",
            "chrome.exe",
            r"C:\jumpdesktop.exe\editor.exe",
        ] {
            assert_eq!(windows_row(name).plan, PastePlan::Paste, "{name}");
        }
    }

    #[test]
    fn only_the_jump_viewer_needs_its_window_reactivated_to_send_the_clipboard() {
        for name in [
            r"C:\Program Files\Phase Five Systems\Jump Desktop\JumpClient.exe",
            "JumpDesktop.exe",
        ] {
            let row = windows_row(name);
            assert_eq!(row.plan, PastePlan::PasteAndWait, "{name}");
            assert!(row.nudge_clipboard, "{name}");
        }
        for name in ["JumpConnect.exe", "mstsc.exe", "msrdc.exe", "notepad.exe"] {
            assert!(!windows_row(name).nudge_clipboard, "{name}");
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod secure_input_tests {
    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn EnableSecureEventInput() -> i32;
        fn DisableSecureEventInput() -> i32;
    }

    #[test]
    #[ignore = "Turns on this Mac's Secure Input for a moment, as a password field does."]
    fn a_password_field_is_noticed() {
        assert!(!super::is_secure_input_active(), "something else has Secure Input on");
        unsafe { EnableSecureEventInput() };
        let noticed = super::is_secure_input_active();
        unsafe { DisableSecureEventInput() };
        assert!(noticed);
        assert!(!super::is_secure_input_active());
    }
}
