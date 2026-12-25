//! Interactive Windows-only regression probe. Uses its own temporary editor,
//! restores the clipboard if no other app changed it, and never types into a foreign window.
// The app's own modules, at the paths they have in the app.
#[cfg(target_os = "windows")]
#[path = "../src/app"]
mod app {
    // The app's event names; this probe sends only the overlay's.
    #[allow(dead_code)]
    pub mod events;
    pub mod overlay;
}
#[cfg(target_os = "windows")]
#[path = "../src/dictation"]
mod dictation {
    pub mod text_injection;
}
#[cfg(target_os = "windows")]
use app::overlay;
#[cfg(target_os = "windows")]
use dictation::text_injection;
#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!("This probe requires an interactive Windows desktop.");
}

#[cfg(target_os = "windows")]
fn main() {
    use std::{
        ffi::c_void,
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::{Duration, Instant},
    };
    use tauri::Manager;
    #[repr(C)]
    struct Msg {
        window: *mut c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        x: i32,
        y: i32,
        private: u32,
    }
    #[link(name = "user32")]
    extern "system" {
        fn CreateWindowExW(
            ex: u32,
            class: *const u16,
            title: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            instance: *mut c_void,
            param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(window: *mut c_void) -> i32;
        fn SetForegroundWindow(window: *mut c_void) -> i32;
        fn GetForegroundWindow() -> *mut c_void;
        fn SetFocus(window: *mut c_void) -> *mut c_void;
        fn SendMessageW(window: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn GetWindowTextW(window: *mut c_void, text: *mut u16, max: i32) -> i32;
        fn PeekMessageW(msg: *mut Msg, window: *mut c_void, min: u32, max: u32, remove: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
    }
    static READY: AtomicBool = AtomicBool::new(false);
    #[tauri::command]
    fn get_overlay_state() -> Option<overlay::OverlayStatePayload> {
        READY.store(true, Ordering::SeqCst);
        overlay::current_state()
    }
    let report = std::env::args().nth(1).expect("Pass the JSON report path");
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let editor = unsafe {
        CreateWindowExW(
            0x80,
            wide("EDIT").as_ptr(),
            wide("Taurscribe temporary paste check").as_ptr(),
            0x10cf0044,
            40,
            40,
            520,
            160,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if editor.is_null() {
        std::fs::write(report, r#"{"error":"Could not create scratch editor in this session"}"#).unwrap();
        std::process::exit(1);
    }
    unsafe {
        SetForegroundWindow(editor);
        SetFocus(editor);
        SendMessageW(editor, 0xb1, 0, -1);
    }
    let focused = unsafe { GetForegroundWindow() } == editor;
    if !focused {
        unsafe {
            DestroyWindow(editor);
        }
        std::fs::write(
            report,
            r#"{"error":"Interactive desktop foreground unavailable; no input was sent"}"#,
        )
        .unwrap();
        std::process::exit(1);
    }
    let mut clipboard = arboard::Clipboard::new().unwrap();
    let previous = clipboard.get_text().ok();
    let image = if previous.is_none() {
        clipboard.get_image().ok().map(|image| arboard::ImageData {
            width: image.width,
            height: image.height,
            bytes: std::borrow::Cow::Owned(image.bytes.into_owned()),
        })
    } else {
        None
    };
    let marker = "Taurscribe Windows paste check — café ✓";
    clipboard.set_text(marker).unwrap();
    let revision = text_injection::clipboard_revision();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(text_injection::simulate_windows_ctrl_v());
    });
    let start = Instant::now();
    let mut sent = None;
    while start.elapsed() < Duration::from_secs(4) {
        unsafe {
            let mut msg: Msg = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, 1) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if sent.is_none() {
            sent = rx.try_recv().ok();
        }
        if sent.is_some() && start.elapsed() > Duration::from_millis(300) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut text = [0u16; 1024];
    let n = unsafe { GetWindowTextW(editor, text.as_mut_ptr(), text.len() as i32) };
    let paste_ok = sent.as_ref().is_some_and(|result| result.is_ok())
        && String::from_utf16_lossy(&text[..n.max(0) as usize]) == marker;
    if text_injection::clipboard_revision() == revision {
        if let Some(text) = previous {
            let _ = clipboard.set_text(text);
        } else if let Some(image) = image {
            let _ = clipboard.set_image(image);
        } else {
            let _ = clipboard.clear();
        }
    }
    drop(clipboard);
    let target = editor as usize;
    let mut context = tauri::generate_context!();
    // The scratch editor is the only main window; an app main window would steal focus.
    context.config_mut().app.windows.clear();
    let app=tauri::Builder::default().invoke_handler(tauri::generate_handler![get_overlay_state]).setup(move|app|{
        overlay::init(app.handle());
        overlay::set_state(app.handle(),overlay::OverlayStatePayload {phase:"recording".into(),text:None,ms:None,engine:None,profile:Some("Windows check".into()),queued:None,waiting:None,words:None});
        overlay::show(app.handle());
        let handle=app.handle().clone();let report=report.clone();
        std::thread::spawn(move||{
            std::thread::sleep(Duration::from_secs(6));let worker=handle.clone();
            let _=handle.run_on_main_thread(move||{
                let window=worker.get_webview_window("overlay");
                let visible=window.as_ref().and_then(|w|w.is_visible().ok()).unwrap_or(false);
                let overlay_focused=window.as_ref().and_then(|w|w.is_focused().ok()).unwrap_or(false);
                let ready=READY.load(Ordering::SeqCst);let retained=unsafe{GetForegroundWindow()} as usize==target;
                let result=serde_json::json!({"paste_ok":paste_ok,"key_result":format!("{sent:?}"),"overlay_created":window.is_some(),"overlay_visible":visible,"overlay_page_ready":ready,"overlay_focused":overlay_focused,"editor_kept_focus":retained});
                std::fs::write(report,serde_json::to_string_pretty(&result).unwrap()).unwrap();
                unsafe{DestroyWindow(target as *mut c_void);}
                worker.exit(if paste_ok&&visible&&ready&&!overlay_focused&&retained{0}else{1});
            });
        });Ok(())
    }).build(context).expect("Could not start Windows overlay probe");
    app.run(|_, _| {});
}
