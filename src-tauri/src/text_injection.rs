//! Paste into the focused app.
//!
//! macOS matches a lowercased bundle id by `starts_with`. Windows matches the
//! executable file name exactly. Unknown macOS apps are inserted with
//! Accessibility; unknown Windows apps are pasted. Linux walks the tier slice.

#[path = "text_injection_clipboard.rs"]
mod clipboard;

#[path = "text_injection_linux.rs"]
mod linux;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInjectionBackend {
    UInput,
    Ydotool,
    Wtype,
    RemoteDesktopPortal,
    Enigo,
}

pub use linux::{is_wayland_session, select_text_injection_backend};

#[cfg(target_os = "windows")]
pub(crate) use clipboard::foreground_executable;
pub(crate) use clipboard::restore_pending_clipboard;

pub static CLIPBOARD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Puts `text` on the system clipboard for a Copy button. The WebView's own
/// clipboard can refuse ("NotAllowedError"), so copies go through here.
#[tauri::command]
pub async fn copy_text_to_clipboard(text: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        // Don't write in the middle of a paste's save/set/restore.
        let _guard = CLIPBOARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("The clipboard isn't available: {e}"))?;
        clipboard
            .set_text(text)
            .map_err(|e| format!("Couldn't put the text on the clipboard: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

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
    nudge_clipboard: bool,
}

/// `PasteAndWait` rows are listed before `Paste` rows. The first match wins.
const APP_PASTE: &[AppPaste] = &[
    AppPaste { prefix: "com.p5sys.jump.", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.microsoft.rdc.", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.apple.screensharing", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.edovia.screens", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.realvnc.vncviewer", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.2x.client.mac", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.lemonmojo.royaltsx", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.citrix.receiver", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.vmware.horizon", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.teamviewer.teamviewer", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.philandro.anydesk", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.carriez.rustdesk", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "tv.parsec.www", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.splashtop.", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "jumpdesktop.exe", plan: PastePlan::PasteAndWait, nudge_clipboard: true },
    AppPaste { prefix: "jumpclient.exe", plan: PastePlan::PasteAndWait, nudge_clipboard: true },
    AppPaste { prefix: "jumpdesktopviewer.exe", plan: PastePlan::PasteAndWait, nudge_clipboard: true },
    AppPaste { prefix: "mstsc.exe", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "msrdc.exe", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "windowsapp.exe", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "rustdesk.exe", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "anydesk.exe", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "teamviewer.exe", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "vncviewer.exe", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "parsecd.exe", plan: PastePlan::PasteAndWait, nudge_clipboard: false },
    AppPaste { prefix: "com.google.chrome", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "org.mozilla.firefox", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.apple.safari", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "company.thebrowser.browser", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.brave.browser", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.operasoftware.opera", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.vivaldi.vivaldi", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.microsoft.edgemac", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "org.chromium.chromium", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "app.zen-browser", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.kagi.kagimacos", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.naver.whale", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.apple.terminal", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.googlecode.iterm2", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.github.wez.wezterm", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "org.alacritty", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "net.kovidgoyal.kitty", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.microsoft.vscode", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.tinyspeck.slackmacgap", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.hnc.discord", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "notion.id", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "md.obsidian", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "net.whatsapp.whatsapp", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.evernote.evernote", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "abnerworks.typora", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.todesktop", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.github.atom", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "org.zotero.zotero", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.superhuman", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.goodnotesapp", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.sublimetext", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.apple.mail", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.apple.mobilesms", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "us.zoom.xos", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.raycast.macos", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "net.shinyfrog.bear", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.ulyssesapp.mac", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.apple.notes", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.apple.iwork.pages", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.microsoft.word", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.microsoft.excel", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.microsoft.outlook", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.ideasoncanvas", plan: PastePlan::Paste, nudge_clipboard: false },
    AppPaste { prefix: "com.adobe.indesign", plan: PastePlan::Paste, nudge_clipboard: false },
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

fn should_prefer_clipboard_paste(bid: &str) -> bool {
    macos_row(bid).plan == PastePlan::Paste
}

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
            clipboard::paste_macos(app, text, clipboard::PasteTiming::REMOTE, on_pasted)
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
    let row = windows_row(&front);
    let timing = if row.plan == PastePlan::PasteAndWait {
        clipboard::PasteTiming::REMOTE
    } else {
        clipboard::PasteTiming {
            restore_ms: 800,
            ..clipboard::PasteTiming::LOCAL
        }
    };
    clipboard::paste_clipboard(
        text,
        timing,
        row.nudge_clipboard,
        Some(on_pasted),
        &clipboard::simulate_windows_ctrl_v,
    )
}

#[cfg(target_os = "macos")]
fn frontmost_bundle_id() -> Option<String> {
    use std::ffi::{c_void, CStr};
    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const std::ffi::c_char) -> *mut c_void;
        fn sel_registerName(name: *const std::ffi::c_char) -> *mut c_void;
        fn objc_msgSend(receiver: *mut c_void, sel: *mut c_void) -> *mut c_void;
    }
    unsafe {
        let ws_cls = objc_getClass(c"NSWorkspace".as_ptr());
        if ws_cls.is_null() {
            return None;
        }
        let ws = objc_msgSend(ws_cls, sel_registerName(c"sharedWorkspace".as_ptr()));
        if ws.is_null() {
            return None;
        }
        let app = objc_msgSend(ws, sel_registerName(c"frontmostApplication".as_ptr()));
        if app.is_null() {
            return None;
        }
        let bundle_id = objc_msgSend(app, sel_registerName(c"bundleIdentifier".as_ptr()));
        if bundle_id.is_null() {
            return None;
        }
        let cstr_ptr = objc_msgSend(bundle_id, sel_registerName(c"UTF8String".as_ptr())) as *const std::ffi::c_char;
        if cstr_ptr.is_null() {
            return None;
        }
        Some(CStr::from_ptr(cstr_ptr).to_string_lossy().into_owned())
    }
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

#[cfg(test)]
mod paste_plan_tests {
    use super::{is_remote_desktop_client, should_prefer_clipboard_paste, windows_row, PastePlan};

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
        for bid in ["com.google.Chrome", "com.apple.Terminal", "com.microsoft.VSCode", "com.apple.mail"] {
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
