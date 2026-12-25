/// The rounded-rectangle region for a capsule window `width` x `height`
/// pixels: `CreateRoundRectRgn`'s exclusive right/bottom edges and an ellipse
/// as tall as the window, so both ends are fully round.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn pill_region(width: u32, height: u32) -> Option<(i32, i32, i32)> {
    if width == 0 || height == 0 {
        return None;
    }
    let (w, h) = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
    Some((w + 1, h + 1, h.min(w)))
}

/// WebView2 browser flags for every Taurscribe window on Windows. WebView2 runs
/// one browser process per app, so all windows must pass the same flags (a
/// window with different ones fails to create). Must match
/// `additionalBrowserArgs` in tauri.windows.conf.json.
/// - The first two are wry's defaults, which setting any flags replaces.
/// - `--disable-gpu`: the UI is plain CSS, and the GPU process alone held
///   ~110-230 MB at idle on a laptop. Software drawing can lose the overlay's
///   transparent corners, so the overlay window is clipped to its shape.
/// - `--renderer-process-limit=1`: the main window and the overlay share one
///   renderer process instead of two.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub const WEBVIEW2_BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required --disable-gpu --renderer-process-limit=1";

#[cfg(target_os = "windows")]
pub(super) mod webview {
    use super::super::OverlayStatePayload;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tauri::{AppHandle, Emitter, Manager};

    /// Bumped by every show, so a hide that is still waiting can tell it was overtaken.
    static SHOW_GEN: AtomicU64 = AtomicU64::new(0);

    /// Creates the overlay here, not in tauri.windows.conf.json: a window from
    /// the config got the default "Tauri App" title and could take focus, and
    /// Windows then drew a title bar on it whenever it activated it.
    pub fn init(app: &AppHandle) {
        if app.get_webview_window("overlay").is_some() {
            return;
        }
        let result =
            tauri::WebviewWindowBuilder::new(app, "overlay", tauri::WebviewUrl::App("index.html#overlay".into()))
                .title("Taurscribe recording")
                .inner_size(236.0, 44.0)
                .resizable(false)
                .decorations(false)
                .transparent(true)
                .shadow(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .focused(false)
                .focusable(false)
                .visible(false)
                .additional_browser_args(super::WEBVIEW2_BROWSER_ARGS)
                .build();
        if let Err(error) = result {
            log::warn!("[OVERLAY] Could not create Windows overlay: {error}");
        }
    }

    pub fn show(app: &AppHandle) {
        let generation = SHOW_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        log::info!("[OVERLAY] show #{generation}");
        if let Some(overlay) = app.get_webview_window("overlay") {
            let monitor = active_monitor(app).or_else(|| overlay.primary_monitor().ok().flatten());

            if let Some(m) = monitor {
                if let Ok(osize) = overlay.outer_size() {
                    let msize = m.size();
                    let mpos = m.position();
                    let x = mpos.x + ((msize.width as i32 - osize.width as i32) / 2);
                    let bottom_margin = (120.0 * m.scale_factor()) as i32;
                    let y = mpos.y + msize.height as i32 - osize.height as i32 - bottom_margin;
                    let _ = overlay.set_position(tauri::PhysicalPosition::new(x, y));
                }
            }
            clip_to_pill(&overlay);
            let _ = overlay.set_always_on_top(true);
            let _ = overlay.set_ignore_cursor_events(false);
            // On the UI thread, like the hide below: the two ShowWindow calls
            // then run in the order they were asked for.
            let window = overlay.clone();
            if let Err(error) = app.run_on_main_thread(move || show_without_focus(&window)) {
                log::warn!("[OVERLAY] Could not show Windows overlay: {error}");
            }
        }
    }

    /// Shows the capsule without taking focus from the app the user is in.
    /// Tauri's `show()` uses `ShowWindow(SW_SHOW)`, which activates the window
    /// even though it was built unfocusable: typing went to the capsule and a
    /// full-screen game minimized. Tauri still counts the window as hidden,
    /// so its `hide()` would do nothing (it skips flags that haven't
    /// changed); `hide_window` hides it the same raw way.
    fn show_without_focus(overlay: &tauri::WebviewWindow) {
        use std::ffi::c_void;
        #[link(name = "user32")]
        extern "system" {
            fn ShowWindow(window: *mut c_void, command: i32) -> i32;
            fn SetWindowPos(
                window: *mut c_void,
                after: *mut c_void,
                x: i32,
                y: i32,
                cx: i32,
                cy: i32,
                flags: u32,
            ) -> i32;
        }
        const SW_SHOWNOACTIVATE: i32 = 4;
        const HWND_TOPMOST: isize = -1;
        const SWP_NOSIZE: u32 = 0x0001;
        const SWP_NOMOVE: u32 = 0x0002;
        const SWP_NOACTIVATE: u32 = 0x0010;
        const SWP_SHOWWINDOW: u32 = 0x0040;
        let hwnd = match overlay.hwnd() {
            Ok(hwnd) => hwnd.0 as *mut c_void,
            Err(error) => {
                log::warn!("[OVERLAY] Could not show Windows overlay: {error}");
                return;
            }
        };
        // SAFETY: plain user32 calls on our own window handle.
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(
                hwnd,
                HWND_TOPMOST as *mut c_void,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    /// Hides the capsule with `ShowWindow`, the counterpart of
    /// `show_without_focus`. Tauri's `hide()` did nothing here, as it believed
    /// the window was already hidden: the blank capsule stayed on screen and a
    /// click on its spot raised it as an empty box with a title bar.
    fn hide_window(overlay: &tauri::WebviewWindow) {
        use std::ffi::c_void;
        #[link(name = "user32")]
        extern "system" {
            fn ShowWindow(window: *mut c_void, command: i32) -> i32;
        }
        const SW_HIDE: i32 = 0;
        match overlay.hwnd() {
            // SAFETY: a plain user32 call on our own window handle.
            Ok(hwnd) => unsafe {
                ShowWindow(hwnd.0 as *mut c_void, SW_HIDE);
            },
            Err(error) => log::warn!("[OVERLAY] Could not hide Windows overlay: {error}"),
        }
    }

    /// Cuts the window itself to the capsule's shape. With GPU drawing off
    /// (see `WEBVIEW2_BROWSER_ARGS`) WebView2 can't make the corners
    /// see-through on every machine, so they showed as dark squares; a window
    /// region hides them however the page is drawn, at no memory cost. Redone
    /// on every show because moving to a monitor with another scale resizes it.
    fn clip_to_pill(overlay: &tauri::WebviewWindow) {
        use std::ffi::c_void;
        #[link(name = "gdi32")]
        extern "system" {
            fn CreateRoundRectRgn(x1: i32, y1: i32, x2: i32, y2: i32, w: i32, h: i32) -> *mut c_void;
            fn DeleteObject(object: *mut c_void) -> i32;
        }
        #[link(name = "user32")]
        extern "system" {
            fn SetWindowRgn(window: *mut c_void, region: *mut c_void, redraw: i32) -> i32;
        }
        let (Ok(size), Ok(hwnd)) = (overlay.outer_size(), overlay.hwnd()) else {
            return;
        };
        let Some((w, h, round)) = super::pill_region(size.width, size.height) else {
            return;
        };
        // SAFETY: plain GDI/user32 calls on our own window. On success the
        // system owns the region; on failure it is ours to delete.
        unsafe {
            let region = CreateRoundRectRgn(0, 0, w, h, round, round);
            if region.is_null() {
                return;
            }
            if SetWindowRgn(hwnd.0 as *mut c_void, region, 1) == 0 {
                DeleteObject(region);
            }
        }
    }

    /// Blanks the capsule, then hides it once that has been drawn. WebView2
    /// shows a hidden window's last frame when it reappears, so hiding it at
    /// once flashed the previous dictation's "Pasted" check on the next one.
    pub fn hide(app: &AppHandle) {
        let Some(overlay) = app.get_webview_window("overlay") else {
            return;
        };
        let blank = OverlayStatePayload {
            phase: "hidden".into(),
            text: None,
            ms: None,
            engine: None,
            profile: None,
            queued: None,
            waiting: None,
            words: None,
            clipboard_restored: None,
        };
        let _ = overlay.emit(crate::app::events::OVERLAY_STATE, blank);
        let shown = SHOW_GEN.load(Ordering::SeqCst);
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            // The check and the hide run together on the UI thread, where
            // show's ShowWindow runs too: a show that bumps SHOW_GEN after the
            // check can no longer be undone by this stale hide.
            let ui = app.clone();
            let queued = app.run_on_main_thread(move || {
                // A dictation that started meanwhile keeps the overlay up.
                let now = SHOW_GEN.load(Ordering::SeqCst);
                if now != shown {
                    log::info!("[OVERLAY] hide after show #{shown} skipped: show #{now} came after it");
                    return;
                }
                if let Some(overlay) = ui.get_webview_window("overlay") {
                    hide_window(&overlay);
                    log::info!("[OVERLAY] hidden after show #{shown}");
                }
            });
            if let Err(error) = queued {
                log::warn!("[OVERLAY] Could not hide Windows overlay: {error}");
            }
        });
    }

    pub fn set_state(app: &AppHandle, payload: OverlayStatePayload) {
        // "hidden" means nothing should be on screen, so make sure nothing is:
        // a hide that a show overtook would otherwise leave a blank window up.
        if payload.phase == "hidden" {
            hide(app);
            return;
        }
        if let Some(overlay) = app.get_webview_window("overlay") {
            let _ = overlay.emit(crate::app::events::OVERLAY_STATE, payload);
        }
    }

    /// Returns the monitor containing the foreground window (the app the user
    /// was typing in when they triggered the hotkey). Falls back to the cursor
    /// position, then to None.
    pub fn active_monitor(app: &AppHandle) -> Option<tauri::Monitor> {
        foreground_monitor(app).or_else(|| cursor_monitor(app))
    }

    /// GetForegroundWindow → MonitorFromWindow → match against Tauri monitors.
    /// This is more accurate than cursor position: the cursor may be parked on
    /// a second screen while the user types on the primary.
    fn foreground_monitor(app: &AppHandle) -> Option<tauri::Monitor> {
        use std::ffi::c_void;

        #[repr(C)]
        struct RECT {
            left: i32,
            top: i32,
            right: i32,
            bottom: i32,
        }

        #[repr(C)]
        struct MONITORINFO {
            cb_size: u32,
            rc_monitor: RECT,
            rc_work: RECT,
            dw_flags: u32,
        }

        extern "system" {
            fn GetForegroundWindow() -> *mut c_void;
            fn MonitorFromWindow(hwnd: *mut c_void, flags: u32) -> *mut c_void;
            fn GetMonitorInfoW(hmonitor: *mut c_void, lpmi: *mut MONITORINFO) -> i32;
        }

        const MONITOR_DEFAULTTONEAREST: u32 = 2;

        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return None;
            }

            let hmonitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if hmonitor.is_null() {
                return None;
            }

            let mut info = MONITORINFO {
                cb_size: std::mem::size_of::<MONITORINFO>() as u32,
                rc_monitor: RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
                rc_work: RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
                dw_flags: 0,
            };
            if GetMonitorInfoW(hmonitor, &mut info) == 0 {
                return None;
            }

            // Match by top-left origin — Tauri uses the same coordinate space
            let ml = info.rc_monitor.left;
            let mt = info.rc_monitor.top;
            app.available_monitors().ok()?.into_iter().find(|m| {
                let pos = m.position();
                pos.x == ml && pos.y == mt
            })
        }
    }

    /// Cursor-position fallback (used when GetForegroundWindow returns null).
    fn cursor_monitor(app: &AppHandle) -> Option<tauri::Monitor> {
        #[repr(C)]
        struct POINT {
            x: i32,
            y: i32,
        }
        extern "system" {
            fn GetCursorPos(lp: *mut POINT) -> i32;
        }
        let mut pt = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut pt) } == 0 {
            return None;
        }
        let (cx, cy) = (pt.x, pt.y);
        app.available_monitors().ok()?.into_iter().find(|m| {
            let pos = m.position();
            let size = m.size();
            cx >= pos.x && cx < pos.x + size.width as i32 && cy >= pos.y && cy < pos.y + size.height as i32
        })
    }
}

#[cfg(test)]
mod tests {
    /// WebView2 refuses to create a window whose flags differ from the ones the
    /// app's browser process started with, so the config and the code must agree.
    #[test]
    fn the_pill_region_covers_the_window_with_round_ends() {
        assert_eq!(super::pill_region(236, 44), Some((237, 45, 44)));
        assert_eq!(super::pill_region(354, 66), Some((355, 67, 66))); // 150% scale
        assert_eq!(super::pill_region(20, 44), Some((21, 45, 20)));
        assert_eq!(super::pill_region(0, 44), None);
    }

    #[test]
    fn every_windows_webview_uses_the_same_browser_flags() {
        let config: serde_json::Value = serde_json::from_str(include_str!("../../../tauri.windows.conf.json")).unwrap();
        let windows = config["app"]["windows"].as_array().unwrap();
        assert!(!windows.is_empty());
        for window in windows {
            assert_eq!(
                window["additionalBrowserArgs"].as_str(),
                Some(super::WEBVIEW2_BROWSER_ARGS),
                "window {}",
                window["label"]
            );
        }
        assert!(super::WEBVIEW2_BROWSER_ARGS.contains("--disable-gpu"));
    }
}
