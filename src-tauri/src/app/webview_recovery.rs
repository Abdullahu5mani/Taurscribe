//! Windows: brings the windows back when WebView2, Microsoft's process that
//! draws them, dies (out of memory, a graphics driver reset, an update of it).
//!
//! Without this the window stayed dead until Taurscribe was restarted, and the
//! shortcut with it: dictation goes through the page. Recording, models and
//! file jobs run in this process and carry on meanwhile.
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

/// The dead windows are being replaced: none are open for a moment, which must
/// not end the app.
static REBUILDING: AtomicBool = AtomicBool::new(false);
/// The window was hidden (in the tray) when it died: its new page must not show it.
static KEEP_HIDDEN: AtomicBool = AtomicBool::new(false);

/// More failures than this within `WINDOW` and the windows are left alone: a
/// broken WebView2 would otherwise be restarted for ever.
const MOST: usize = 4;
const WINDOW: Duration = Duration::from_secs(600);

pub fn rebuilding() -> bool {
    REBUILDING.load(Ordering::SeqCst)
}

/// The page's first "show the window" is to be skipped.
pub fn keep_hidden() {
    KEEP_HIDDEN.store(true, Ordering::SeqCst);
}

/// Whether the page's first "show the window" is to be skipped (once).
pub fn take_keep_hidden() -> bool {
    KEEP_HIDDEN.swap(false, Ordering::SeqCst)
}

/// Whether another recovery may run now; counts it if so.
fn may_recover(past: &mut Vec<Instant>, now: Instant) -> bool {
    past.retain(|at| now.duration_since(*at) < WINDOW);
    if past.len() >= MOST {
        return false;
    }
    past.push(now);
    true
}

/// Watches a window's WebView2 processes.
pub fn watch(window: &tauri::WebviewWindow) {
    use webview2_com::{Microsoft::Web::WebView2::Win32::*, ProcessFailedEventHandler};
    let (app, label) = (window.app_handle().clone(), window.label().to_string());
    let watched = window.with_webview(move |webview| {
        let handler = ProcessFailedEventHandler::create(Box::new(move |_, args| {
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            if let Some(args) = args {
                // SAFETY: called by WebView2 on its own thread with a live object.
                unsafe { args.ProcessFailedKind(&mut kind)? };
            }
            log::warn!("[WINDOW] WebView2 process failed in \"{label}\" (kind {})", kind.0);
            // It restarts its other processes (graphics, audio …) itself.
            if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
            {
                rebuild(&app);
            }
            Ok(())
        }));
        let mut token = 0;
        // SAFETY: on the window's own thread, as WebView2 requires.
        let result = unsafe {
            webview
                .controller()
                .CoreWebView2()
                .and_then(|core| core.add_ProcessFailed(&handler, &mut token))
        };
        if let Err(error) = result {
            log::warn!("[WINDOW] Can't watch WebView2: {error}");
        }
    });
    if let Err(error) = watched {
        log::warn!("[WINDOW] Can't watch WebView2: {error}");
    }
}

/// Replaces both windows. Every window reports the same failure; the first wins.
fn rebuild(app: &AppHandle) {
    static PAST: std::sync::Mutex<Vec<Instant>> = std::sync::Mutex::new(Vec::new());
    if REBUILDING.swap(true, Ordering::SeqCst) {
        return;
    }
    if !may_recover(&mut PAST.lock().unwrap_or_else(|e| e.into_inner()), Instant::now()) {
        log::error!("[WINDOW] WebView2 keeps failing; leaving the window. Restart Taurscribe to try again");
        REBUILDING.store(false, Ordering::SeqCst);
        return;
    }
    let app = app.clone();
    // Not inside WebView2's own callback, and not on the thread that has to
    // process the windows closing.
    std::thread::spawn(move || {
        let visible = app
            .get_webview_window("main")
            .is_some_and(|w| w.is_visible().unwrap_or(true));
        KEEP_HIDDEN.store(!visible, Ordering::SeqCst);
        crate::access::cli_server::ui_gone();
        for label in ["overlay", "main"] {
            if let Some(window) = app.get_webview_window(label) {
                let _ = window.destroy();
            }
        }
        let gone = |app: &AppHandle| app.get_webview_window("main").is_none();
        wait_until(Duration::from_secs(10), || gone(&app));
        let (done, built) = std::sync::mpsc::channel();
        let ui = app.clone();
        let _ = app.run_on_main_thread(move || {
            let _ = done.send(open_main(&ui));
            crate::app::overlay::init(&ui);
        });
        match built.recv_timeout(Duration::from_secs(30)) {
            Ok(Ok(())) => log::info!("[WINDOW] Opened a new window after WebView2 failed"),
            Ok(Err(error)) => log::error!("[WINDOW] Couldn't open a new window: {error}"),
            Err(_) => log::error!("[WINDOW] The new window didn't open in time"),
        }
        REBUILDING.store(false, Ordering::SeqCst);
        // The new page doesn't know about a recording that kept running.
        if wait_until(Duration::from_secs(60), crate::access::cli_server::ui_listening) {
            crate::dictation::commands::recording::announce_running_recording(&app);
        }
    });
}

fn open_main(app: &AppHandle) -> tauri::Result<()> {
    let config = app.config().app.windows.iter().find(|w| w.label == "main").cloned();
    let Some(config) = config else { return Ok(()) };
    let window = tauri::WebviewWindowBuilder::from_config(app, &config)?.build()?;
    crate::fit_window_to_screen(&window, true);
    watch(&window);
    Ok(())
}

fn wait_until(limit: Duration, ready: impl Fn() -> bool) -> bool {
    let begin = Instant::now();
    while begin.elapsed() < limit {
        if ready() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    ready()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_webview_that_keeps_failing_is_left_alone_until_later() {
        let (mut past, start) = (Vec::new(), Instant::now());
        for _ in 0..MOST {
            assert!(may_recover(&mut past, start));
        }
        assert!(!may_recover(&mut past, start + Duration::from_secs(1)));
        assert!(may_recover(&mut past, start + WINDOW + Duration::from_secs(1)));
    }

    #[test]
    fn a_hidden_window_stays_hidden_only_for_its_first_page() {
        KEEP_HIDDEN.store(true, Ordering::SeqCst);
        assert!(take_keep_hidden());
        assert!(!take_keep_hidden());
    }
}
