use crate::app::lock::Recover as _;
// One folder per feature; see each folder's mod.rs.
pub mod access;
pub mod app;
pub mod audio;
pub mod dictation;
pub mod files;
pub mod library;
pub mod meetings;
pub mod speech;

pub use audio::commands::devices::sort_audio_devices_by_priority;

// Imports
use app::state::AudioState;
use speech::gguf_asr::GgufAsrManager;
use speech::vad::VADManager;
use speech::whisper::WhisperManager;
use tauri::Manager;

/// A boolean from settings.json (written by the frontend's store), if set.
fn saved_setting(key: &str) -> Option<bool> {
    app::settings_file::read_settings()?.get(key)?.as_bool()
}

/// The window opens at its configured 780×730, or where and how big it was
/// left (the window-state plugin). Where the screen has less room
/// (a 1366×768 laptop, or 1440p at 200% scaling, both ~720 px tall above the
/// taskbar) its bottom would sit under the taskbar, so shrink it to fit.
/// Also run when the window changes screens: a size saved on a big display
/// (a 1920-wide remote-desktop screen) overflowed a MacBook Air's own screen
/// once the remote session ended. A maximized or full-screen window is left
/// alone: it is sized by the system, and its frame can overhang the work area.
/// `opening` also moves a window that fits but hangs over an edge (Windows
/// places a first window at a cascading offset), never one being dragged.
fn fit_window_to_screen(window: &tauri::WebviewWindow, opening: bool) {
    if window.is_fullscreen().unwrap_or(false) || is_maximized(window) {
        return;
    }
    let (Ok(Some(monitor)), Ok(outer), Ok(inner), Ok(pos)) = (
        window.current_monitor(),
        window.outer_size(),
        window.inner_size(),
        window.outer_position(),
    ) else {
        return;
    };
    let area = monitor.work_area();
    let (width, height) = fitted_size((outer.width, outer.height), (area.size.width, area.size.height));
    let resized = (width, height) != (outer.width, outer.height);
    if !resized && !opening {
        return;
    }
    // Saturating: a frame wider than the space left (a tiny screen) or an
    // inner size briefly larger than the outer one must not underflow.
    let frame = (
        outer.width.saturating_sub(inner.width),
        outer.height.saturating_sub(inner.height),
    );
    let (x, y) = fitted_position((pos.x, pos.y), (width, height), area);
    // AppKit resizes from the bottom left and Tauri does it a moment later, so
    // a separate move ends up too low, with the bottom behind the Dock.
    #[cfg(target_os = "macos")]
    if resized {
        if let (Ok(scale), Ok(ns_window)) = (window.scale_factor(), window.ns_window()) {
            // SAFETY: the window is alive, and this runs on the main thread
            // (app setup and window events).
            let ns_window = unsafe { &*ns_window.cast::<objc2_app_kit::NSWindow>() };
            let mut rect = ns_window.frame();
            let top = rect.origin.y + rect.size.height - f64::from(y - pos.y) / scale;
            rect.origin.x += f64::from(x - pos.x) / scale;
            rect.size = objc2_foundation::NSSize::new(f64::from(width) / scale, f64::from(height) / scale);
            rect.origin.y = top - rect.size.height;
            ns_window.setFrame_display(rect, true);
        }
        return;
    }
    if resized {
        let _ = window.set_size(tauri::PhysicalSize::new(
            width.saturating_sub(frame.0).max(1),
            height.saturating_sub(frame.1).max(1),
        ));
    }
    if (x, y) != (pos.x, pos.y) {
        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

/// Asks Windows itself: Tauri's own flag changes only after the move that
/// maximizing sends, and shrinking the window during it froze the app.
#[cfg(target_os = "windows")]
fn is_maximized(window: &tauri::WebviewWindow) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn IsZoomed(window: *mut std::ffi::c_void) -> i32;
    }
    window.hwnd().is_ok_and(|hwnd| unsafe { IsZoomed(hwnd.0) } != 0)
}

#[cfg(not(target_os = "windows"))]
fn is_maximized(window: &tauri::WebviewWindow) -> bool {
    window.is_maximized().unwrap_or(false)
}

/// `position` moved so a window of `size` (no bigger than `area`) is inside it.
fn fitted_position(position: (i32, i32), size: (u32, u32), area: &tauri::PhysicalRect<i32, u32>) -> (i32, i32) {
    let max = (
        area.position.x + (area.size.width - size.0) as i32,
        area.position.y + (area.size.height - size.1) as i32,
    );
    (
        position.0.clamp(area.position.x, max.0),
        position.1.clamp(area.position.y, max.1),
    )
}

/// `window` shrunk on each side that doesn't fit in `area` (both physical px).
fn fitted_size(window: (u32, u32), area: (u32, u32)) -> (u32, u32) {
    (window.0.min(area.0), window.1.min(area.1))
}

fn focus_main_window(app_handle: &tauri::AppHandle) {
    if app::commands::window::reveal_main_window(app_handle).is_some() {
        return;
    }
    // On Windows/Linux the overlay is a webview window too.
    if let Some(window) = app_handle.webview_windows().values().next() {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Things that outlive the process unless released: the `taurscribe` CLI's
/// endpoint file, and the Syncthing helper, a separate process that keeps
/// files in the data folder open (a factory reset must delete them). Every
/// exit runs this, including the factory reset's own exit on Windows.
pub(crate) fn release_outside_resources() {
    access::cli_server::remove_endpoint();
    library::sync_setup::stop();
    meetings::meeting_detector::restore_browser_accessibility();
}

pub(crate) fn cleanup_before_exit(app_handle: &tauri::AppHandle) {
    // Explicitly drop ggml/Metal resources BEFORE exit() runs C++ static
    // destructors. Without this, ggml_metal_device's unique_ptr destructor
    // races with a background dispatch queue that may still be initializing
    // Metal resource sets, causing ggml_abort → SIGABRT on quit.
    // An engine stays locked for a whole transcription or load, so waiting
    // for it would freeze the main thread on quit: cancel what can be
    // cancelled, unload the idle engines and leave busy ones to the OS.
    log::info!("[EXIT] App exiting — cleaning up AI engine resources...");
    crate::dictation::text_injection::restore_pending_clipboard();
    let _ = crate::meetings::meeting_job::cancel(None);
    if let Some(state) = app_handle.try_state::<AudioState>() {
        let wait = std::time::Duration::from_millis(250);
        match lock_within(&state.whisper, wait) {
            Some(mut whisper) => whisper.unload(),
            None => log::warn!("[EXIT] Whisper is busy; skipping its unload"),
        }
        match lock_within(&state.granite, wait) {
            Some(mut granite) => granite.unload(),
            None => log::warn!("[EXIT] Granite is busy; skipping its unload"),
        }
        match lock_within(&state.cohere, wait) {
            Some(mut cohere) => cohere.unload(),
            None => log::warn!("[EXIT] Cohere is busy; skipping its unload"),
        }
        match lock_within(&state.llm, wait) {
            Some(mut llm) => *llm = None,
            None => log::warn!("[EXIT] The LLM is busy; skipping its unload"),
        }
    }
    // Restore system audio if the app exits mid-recording (no-op otherwise)
    let _ = audio::system_audio::unmute();
    log::info!("[EXIT] Cleanup complete");
    #[cfg(unix)]
    skip_static_destructors_on_exit();
}

/// Ends the process at the start of `exit()`'s own cleanup. An engine that was
/// busy above still holds its model, and ggml's Metal static destructors abort
/// then: macOS showed "Taurscribe quit unexpectedly" after an ordinary quit.
/// The last hook registered runs first, so this comes before theirs. Not
/// `_exit` right here: a restart starts the new process after this returns.
#[cfg(unix)]
fn skip_static_destructors_on_exit() {
    extern "C" fn leave() {
        // SAFETY: flushes C's own buffers, then ends the process.
        unsafe {
            libc::fflush(std::ptr::null_mut());
            libc::_exit(0);
        }
    }
    // SAFETY: `leave` is a plain C function that stays loaded.
    unsafe { libc::atexit(leave) };
}

#[cfg(all(test, unix))]
mod exit_tests {
    /// Runs this test binary again for one test, as a process that quits.
    fn quitting_child(test: &str) -> std::process::Output {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--include-ignored", "--nocapture"])
            .env("TAURSCRIBE_QUIT_CHILD", "1")
            .output()
            .unwrap()
    }
    fn is_child() -> bool {
        std::env::var_os("TAURSCRIBE_QUIT_CHILD").is_some()
    }

    #[test]
    fn quitting_does_not_run_the_engines_static_destructors() {
        if is_child() {
            extern "C" fn as_ggml_does() {
                std::process::abort();
            }
            // SAFETY: a plain C function, as above.
            unsafe { libc::atexit(as_ggml_does) };
            super::skip_static_destructors_on_exit();
            std::process::exit(0);
        }
        let out = quitting_child("exit_tests::quitting_does_not_run_the_engines_static_destructors");
        assert!(out.status.success(), "{:?}", out.status);
    }

    #[test]
    #[ignore = "Requires TAURSCRIBE_TEST_MODELS, a models folder with Granite; loads it on the GPU."]
    fn quitting_with_a_model_loaded_is_clean() {
        if is_child() {
            let models = std::env::var_os("TAURSCRIBE_TEST_MODELS").expect("TAURSCRIBE_TEST_MODELS is set");
            let folder = crate::library::storage::default_dir(crate::library::storage::Area::Models).unwrap();
            std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
            let _ = std::fs::remove_file(&folder);
            std::os::unix::fs::symlink(models, &folder).unwrap();
            let mut engine = crate::speech::gguf_asr::GgufAsrManager::granite();
            let loaded = engine.initialize(Some("granite-speech-5-nc"), false);
            std::fs::remove_file(&folder).unwrap(); // the link, not the models
            loaded.unwrap();
            println!("model loaded");
            // Still loaded at exit, as when it is busy transcribing.
            std::mem::forget(engine);
            // Without the hook this aborts: run it so to see the test fail.
            if std::env::var_os("TAURSCRIBE_TEST_NO_EXIT_HOOK").is_none() {
                super::skip_static_destructors_on_exit();
            }
            std::process::exit(0);
        }
        let out = quitting_child("exit_tests::quitting_with_a_model_loaded_is_clean");
        assert!(String::from_utf8_lossy(&out.stdout).contains("model loaded"), "{out:?}");
        assert!(out.status.success(), "{:?}", out.status);
    }
}

/// `lock` once it is free, waiting at most `wait`; None while another thread
/// keeps holding it.
fn lock_within<T>(lock: &std::sync::Mutex<T>, wait: std::time::Duration) -> Option<std::sync::MutexGuard<'_, T>> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        match lock.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(std::sync::TryLockError::WouldBlock) => return None,
        }
    }
}

/// MAIN ENTRY POINT
/// This is where the app starts!
#[cfg_attr(mobile, tauri::mobile_entry_point)]
/// When `run` began, for the `[STARTUP]` timing lines.
static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Logs how long after launch a startup step finished.
pub(crate) fn startup_step(step: &str) {
    let started = STARTED.get_or_init(std::time::Instant::now);
    log::info!("[STARTUP] {step} at {} ms", started.elapsed().as_millis());
}

pub fn run() {
    STARTED.get_or_init(std::time::Instant::now);
    app::log_file::init_logger();
    // transcribe.cpp/ggml messages go through our logger (load_trace stamps
    // them during a model load and hides the chatty ones otherwise). Must run
    // before any model exists.
    transcribe_cpp::init_logging();
    // A "Replace" restore swaps its files in before anything opens them.
    library::backup::apply_pending_restore();
    // Set the identifier before creating plugins: Store.load("settings.json")
    // and the single-instance lock then belong to this disposable profile too.
    let mut context = tauri::generate_context!();
    if let Some(identifier) = app::test_profile::identifier().expect("invalid test profile") {
        context.config_mut().identifier = identifier;
    }
    let reset = library::commands::reset::perform_pending_factory_reset_on_startup();
    // After the reset, which would otherwise delete the open log.
    app::log_file::start();
    // Before anything uses CUDA; the worker processes inherit the result.
    speech::gpu::hide_old_nvidia_cards();
    match reset {
        Ok(true) => log::info!("[RESET] Factory reset completed"),
        Ok(false) => {}
        Err(e) => log::warn!("[RESET] Pending factory reset did not finish: {}", e),
    }
    // Roll back an interrupted move before any worker can read or convert audio
    // using the paths still recorded in its journal.
    library::storage::recover_interrupted_move();
    startup_step("data folder checked");

    // Launched by Task Scheduler (or anything else that starts it low), model
    // loads crawled; put the process back at normal priority first.
    app::platform_tuning::restore_normal_process_priority();

    match speech::ort_session::initialize_low_ram_ort_environment() {
        Ok(true) => log::info!("[INFO] ONNX Runtime low-RAM environment configured"),
        Ok(false) => log::info!("[INFO] ONNX Runtime environment already configured"),
        Err(e) => log::warn!("[WARN] Failed to configure ONNX Runtime environment: {}", e),
    }
    startup_step("ONNX Runtime configured");

    // 1. Create Whisper manager only. The model itself loads lazily on first use.
    log::info!("[INFO] Initializing Whisper transcription engine manager...");
    let whisper = WhisperManager::new();
    log::info!("[INFO] Whisper startup load disabled; model will load on demand");

    // 2. Initialize VAD
    log::info!("[INFO] Initializing Voice Activity Detection...");
    let vad = VADManager::new();
    log::info!("[SUCCESS] VAD initialized successfully");

    // 3. Granite Speech 5 and Cohere Transcribe 2 managers (models load on demand).
    let granite = GgufAsrManager::granite().for_dictation();
    let cohere = GgufAsrManager::cohere().for_dictation();

    // 4. Build the Tauri App
    #[allow(unused_mut)]
    let mut app = tauri::Builder::default()
        // Windows: by default a focused window takes raw keyboard input, and
        // Windows then skips this process's own keyboard hook. The dictation
        // shortcut was dead whenever Taurscribe itself was in front.
        .device_event_filter(tauri::DeviceEventFilter::Always)
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            // This callback is called when a second instance tries to launch.
            // Instead of allowing it, we bring the existing window to the front.
            log::info!("[INFO] Second instance detected - focusing existing window");

            focus_main_window(app);
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--autostart"]),
        ))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        // Reopen the main window where it was left, at the size it was left.
        // Not its visibility: the app decides whether it opens shown or in
        // the menu bar. Not the dictation overlay, which places itself.
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::SIZE
                        | tauri_plugin_window_state::StateFlags::POSITION
                        | tauri_plugin_window_state::StateFlags::MAXIMIZED,
                )
                .with_denylist(&["overlay"])
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_store::Builder::default().build())
        .manage(AudioState::new(whisper, granite, vad, cohere))
        .setup(setup_app)
        .on_window_event(handle_window_event)
        .invoke_handler(tauri::generate_handler![
            app::updater::get_update_status,
            app::updater::check_for_update,
            app::updater::install_update,
            meetings::commands::align::get_align_status,
            meetings::commands::align::set_align_enabled,
            meetings::commands::align::cancel_align_word_timing,
            meetings::commands::align::refine_meeting_word_timing,
            speech::commands::benchmark::benchmark_compute_devices,
            speech::commands::speech_benchmark::benchmark_speech_models,
            speech::commands::rehearsal::rehearse_chips,
            speech::commands::rehearsal::stop_chip_rehearsal,
            audio::commands::devices::list_input_devices,
            audio::commands::devices::get_active_input_device,
            audio::commands::devices::mute_system_audio,
            audio::commands::devices::unmute_system_audio,
            app::commands::diagnostics::get_system_info,
            app::commands::diagnostics::get_hardware_diagnostics,
            app::commands::diagnostics::get_platform,
            app::commands::diagnostics::is_apple_silicon,
            speech::commands::downloader::download_model,
            speech::commands::downloader::staging::cancel_download,
            speech::commands::downloader::get_download_status,
            speech::commands::downloader::delete_model,
            files::commands::file_transcription::transcribe_file,
            files::commands::file_transcription::retranscribe_transcript_history,
            files::commands::file_transcription::finish_file_transcription_batch,
            files::commands::file_transcription::cancel_file_transcription,
            files::commands::file_transcription::set_file_transcription_paused,
            files::commands::file_transcription::get_file_transcription_paused,
            files::commands::file_transcription::reveal_file_source,
            files::commands::file_transcription::export_file_transcript,
            library::commands::history::save_transcript_history,
            library::commands::history::rename_file_transcript,
            library::commands::history::update_transcript_history,
            library::commands::history::revise_transcript_history,
            library::commands::history::get_transcript_history,
            library::commands::history::set_transcript_profile,
            library::commands::history::set_transcript_archived,
            library::commands::history::list_transcript_history,
            library::commands::history::delete_transcript_history,
            library::commands::library::search_library,
            library::commands::library::add_recording_bookmark,
            library::commands::library::add_meeting_bookmark,
            library::commands::library::list_meeting_bookmarks,
            library::commands::library::delete_meeting_bookmark,
            library::commands::library::export_meeting_excerpt,
            library::commands::library::export_meeting_clip_audio,
            library::commands::library::meeting_clip_audio,
            library::commands::library::save_meeting_clip_video,
            library::meeting_sync::runtime::get_meeting_sync,
            library::meeting_sync::runtime::set_meeting_sync,
            library::meeting_sync::runtime::sync_meetings_now,
            library::meeting_sync::runtime::rename_sync_device,
            library::meeting_sync::runtime::set_sync_device_color,
            library::backup::backup_estimate,
            library::backup::backup_create,
            library::backup::backup_inspect,
            library::backup::backup_restore,
            meetings::meeting_live::get_meeting_live_transcript,
            meetings::meeting_live::get_meeting_live_draft,
            meetings::meeting_live::set_meeting_live_paused,
            meetings::meeting_live::set_meeting_live_default,
            meetings::meeting_dictation::start_meeting_dictation,
            meetings::meeting_dictation::stop_meeting_dictation,
            meetings::meeting_dictation::cancel_meeting_dictation,
            library::sync_setup::sync_setup_enable,
            library::sync_setup::sync_setup_disable,
            library::sync_setup::sync_setup_status,
            library::sync_setup::sync_setup_pair,
            library::sync_setup::sync_setup_accept,
            library::sync_setup::sync_setup_ignore,
            library::sync_setup::sync_setup_reconnect,
            library::sync_setup::sync_setup_refresh,
            dictation::commands::llm::check_grammar_llm_available,
            dictation::commands::llm::init_llm,
            dictation::commands::llm::unload_llm,
            dictation::commands::llm::correct_text,
            meetings::commands::meeting_actions::get_meeting_action_model_status,
            meetings::commands::meeting_actions::generate_meeting_action_items,
            meetings::commands::meeting_actions::suggest_meeting_title,
            meetings::commands::meeting_actions::list_my_action_items,
            meetings::commands::meeting_actions::summarize_meeting,
            meetings::commands::meeting_actions::save_meeting_summary,
            meetings::commands::meeting_actions::set_action_item_status,
            meetings::commands::meeting_actions::cancel_meeting_action_generation,
            meetings::commands::meeting_actions::save_meeting_action_items,
            meetings::commands::meeting_import::inspect_meeting_recordings,
            meetings::commands::meeting_import::import_meeting_recordings,
            meetings::commands::meeting_import::get_meeting_import_status,
            meetings::commands::meeting_import::cancel_meeting_processing,
            meetings::commands::meeting_import::reseparate_meeting_speakers,
            meetings::commands::meeting_transcript_import::preview_meeting_transcript,
            meetings::commands::meeting_transcript_import::import_meeting_transcript,
            meetings::commands::meeting_trim::trim_meeting,
            audio::ui_sounds::play_ui_sound,
            meetings::commands::meeting_import::reprocess_meeting,
            meetings::commands::meeting_video::get_meeting_video_sources,
            meetings::commands::meetings::move_meeting_to_files,
            meetings::commands::meetings::scan_active_meetings,
            meetings::commands::meetings::get_meeting_detection_status,
            meetings::commands::meetings::start_meeting_detection,
            meetings::commands::meetings::stop_meeting_detection,
            meetings::commands::meetings::set_audio_source_mode,
            meetings::commands::meetings::get_audio_source_mode,
            meetings::commands::meetings::set_auto_record_meetings,
            meetings::commands::meetings::get_auto_record_meetings,
            meetings::commands::meetings::set_ignored_meeting_sites,
            meetings::commands::meetings::get_speaker_match_threshold,
            meetings::commands::meetings::set_speaker_match_threshold,
            meetings::commands::meetings::get_meeting_continue_minutes,
            meetings::commands::meetings::set_meeting_continue_minutes,
            meetings::commands::meetings::list_meetings,
            meetings::commands::meetings::check_duplicate_meetings,
            meetings::commands::meetings::get_meeting_tags,
            meetings::commands::meetings::set_meeting_tags,
            meetings::commands::meetings::get_meeting_platform_counts,
            meetings::commands::meetings::get_meeting_detail,
            meetings::commands::meetings::update_meeting,
            meetings::commands::meetings::update_meeting_title,
            meetings::commands::meetings::set_meeting_archived,
            meetings::commands::meetings::save_meeting_review,
            meetings::commands::meetings::delete_meeting,
            meetings::commands::meetings::rename_speaker,
            meetings::commands::meetings::assign_meeting_turns,
            meetings::commands::meetings::merge_meeting_speakers,
            meetings::commands::meetings::undo_meeting_speaker_merge,
            meetings::commands::meetings::rename_vault_speaker,
            meetings::commands::meetings::list_speaker_vault,
            meetings::commands::meetings::delete_speaker_from_vault,
            meetings::commands::meetings::cycle_speaker_turn_snippet,
            meetings::commands::meetings::cycle_vault_speaker_snippet,
            meetings::commands::meetings::export_meeting_notes,
            meetings::commands::meetings::save_meeting_notes,
            app::commands::misc::unload_current_model,
            app::commands::misc::set_auto_unload_timeout,
            app::commands::misc::get_auto_unload_status,
            app::commands::misc::get_mcp_setup,
            speech::commands::model_registry::get_model_page_urls,
            speech::commands::models::list_models,
            speech::commands::models::get_current_model,
            speech::commands::models::switch_model,
            speech::commands::models::list_granite_models,
            speech::commands::models::init_granite,
            speech::commands::models::get_granite_status,
            speech::commands::models::list_cohere2_models,
            speech::commands::models::init_cohere2,
            speech::commands::models::get_cohere2_status,
            meetings::commands::my_voice::get_my_voice,
            meetings::commands::my_voice::record_my_voice,
            meetings::commands::my_voice::stop_my_voice,
            meetings::commands::my_voice::delete_my_voice,
            app::commands::permissions::check_microphone_permission,
            app::commands::permissions::request_microphone_permission,
            app::commands::permissions::check_meeting_permissions,
            app::commands::permissions::request_system_audio_permission,
            app::commands::permissions::open_system_audio_settings,
            app::commands::permissions::retry_meeting_audio_capture,
            app::commands::permissions::check_accessibility_permission,
            app::commands::permissions::check_input_monitoring_permission,
            app::commands::permissions::reset_macos_permission,
            app::commands::permissions::open_accessibility_settings,
            app::commands::permissions::open_input_monitoring_settings,
            app::commands::permissions::open_microphone_settings,
            dictation::commands::recording::start_recording,
            dictation::commands::recording::stop_recording,
            dictation::commands::recording::clipboard_restore_pending,
            dictation::commands::recording::type_text,
            dictation::commands::recording::pause_recording,
            dictation::commands::recording::resume_recording,
            dictation::commands::recording::cancel_recording,
            dictation::commands::recording::get_meeting_transcription_model,
            dictation::commands::recording::set_meeting_transcription_model,
            library::commands::reset::factory_reset_app_data,
            library::commands::reset::take_factory_reset_completed,
            library::commands::reset::take_factory_reset_failure,
            app::commands::settings::set_tray_icon_visible,
            app::commands::settings::get_backend_info,
            app::commands::settings::get_engine_selection_state,
            app::commands::settings::select_idle_asr_engine,
            app::commands::settings::set_tray_state,
            app::commands::settings::get_hotkey,
            app::commands::settings::set_hotkey,
            app::commands::settings::set_hotkey_suppressed,
            app::commands::settings::set_input_device,
            app::commands::settings::set_close_behavior,
            meetings::commands::voice_bank::samples::generate_vault_voice_sample,
            meetings::commands::voice_bank::samples::generate_meeting_speaker_preview,
            meetings::commands::voice_bank::samples::discard_generated_voice_sample,
            meetings::commands::voice_bank::samples::add_vault_voice_sample,
            meetings::commands::voice_bank::find_voice_samples,
            meetings::commands::voice_bank::accept_voice_sample,
            meetings::commands::voice_bank::reject_voice_sample,
            meetings::commands::voice_bank::list_voiceprints,
            meetings::commands::voice_bank::delete_voiceprint,
            meetings::commands::voice_bank::suggest_speaker_names,
            app::commands::window::show_main_window,
            app::commands::window::show_overlay,
            app::commands::window::get_overlay_state,
            app::commands::window::hide_overlay,
            app::commands::window::set_overlay_state,
            app::commands::window::open_app_folder,
            app::commands::window::relaunch_app,
            library::storage::get_storage_locations,
            library::storage::usage::get_storage_breakdown,
            library::storage::set_storage_location,
            library::storage::speed::measure_storage_speed,
            library::storage::open_storage_location,
            access::cli_server::cli_ui_ready,
            access::cli_server::cli_ui_busy,
            speech::gpu::get_gpu_report,
            speech::gpu::set_compute_device,
            access::cli_server::cli_install_status,
            access::cli_server::install_cli,
            access::cli_server::uninstall_cli,
            meetings::voice_separation::separate_meeting_sample,
            meetings::meeting_wait::request_meeting_wait_for_others,
            dictation::text_injection::copy_text_to_clipboard,
            meetings::meeting_wait::get_meeting_waiting,
            crate::dictation::context::get_active_context_preview,
        ])
        .build(context)
        .expect("error while building tauri application");
    app.run(|app_handle, event| {
        match event {
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => {
                // macOS: clicking the Dock icon when all windows are hidden should
                // show the main window.
                focus_main_window(app_handle);
            }
            // No window is open for a moment while dead ones are replaced.
            #[cfg(target_os = "windows")]
            tauri::RunEvent::ExitRequested { code: None, api, .. } if app::webview_recovery::rebuilding() => {
                api.prevent_exit();
            }
            tauri::RunEvent::Exit => {
                release_outside_resources();
                cleanup_before_exit(app_handle);
                app::updater::install_on_exit();
            }
            _ => {}
        }
    });
}

/// Everything that runs once the app object exists: maintenance, tray,
/// hotkeys, detector, local servers and the auto-unload watchdog.
fn setup_app(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    // Clean up any partial model files left over from a previous download
    // that was interrupted by a crash or force-quit.
    speech::commands::downloader::scan_and_clean_stale_downloads();
    startup_step("models folder scanned");

    app::own_file::remember();
    // Background update checks (release builds; see updater.rs).
    app::updater::start(app.handle());

    // If the app crashed mid-recording while it had system audio muted,
    // restore it now. Audio the user muted themselves is left alone.
    // Off the setup thread: a hung CoreAudio or pactl call must not block launch.
    std::thread::spawn(|| {
        if let Err(e) = audio::system_audio::unmute() {
            log::warn!("[WARN] Restoring system audio on startup failed: {}", e);
        }
    });

    start_meeting_maintenance();
    // After an update, settle the system-audio check now rather than as a meeting starts.
    app::commands::permissions::recheck_system_audio_after_update(app.handle().clone());

    // Log CPU SIMD features for quantized inference dispatch
    app::cpu_features::log_simd_capabilities();

    // Initialise the native overlay (macOS: creates NSPanel; others: no-op)
    app::overlay::init(app.handle());
    #[cfg(debug_assertions)]
    app::overlay::debug_demo(app.handle());

    if let Some(window) = app.get_webview_window("main") {
        fit_window_to_screen(&window, true);
        #[cfg(target_os = "windows")]
        app::webview_recovery::watch(&window);
    }

    setup_tray_and_window(app)?;
    start_background_services(app);
    start_auto_unload_watchdog(app.handle().clone());
    app::low_memory::start_watcher(app.handle().clone());
    #[cfg(target_os = "windows")]
    speech::card_recovery::start(app.handle().clone());
    library::meeting_sync::start_background_sync(app.handle().clone());
    library::sync_setup::resume_at_launch(app.handle().clone());

    Ok(())
}

/// Converts and repairs older meetings' audio and cleans up leftovers, on a
/// background thread so startup does not wait for it.
fn start_meeting_maintenance() {
    // Older meetings kept their raw WAV; convert them to small playback
    // copies in the background (can take a while for long recordings).
    std::thread::spawn(|| {
        meetings::commands::align::remove_stale_work();
        // Keeps a recordings folder move out until this is done.
        let _recordings = library::storage::hold_recordings_folder();
        match library::recording_recovery::recover_from_app_dirs() {
            Ok(n) if n > 0 => log::info!("[INFO] Recovered {n} meeting recording(s) interrupted by a quit"),
            Err(e) => log::warn!("[WARN] Could not recover interrupted meeting recordings: {e}"),
            _ => {}
        }
        if let Ok(conn) = meetings::commands::meetings::open_connection() {
            let n = meetings::commands::meetings::compress_legacy_meeting_audio(&conn);
            if n > 0 {
                log::info!("[INFO] Compressed {} older meeting recording(s) for playback", n);
            }
            // New meetings are saved in stereo, so once every older copy has
            // been checked this never needs to read them all again.
            let stereo_marker = meetings::commands::meetings::migration_done_marker("stereo-playback-v1");
            if !stereo_marker.as_deref().is_some_and(std::path::Path::exists) {
                if let Some(n) = meetings::commands::meetings::upgrade_mono_meeting_playback(&conn) {
                    if n > 0 {
                        log::info!("[INFO] Made {} meeting playback cop(ies) stereo", n);
                    }
                    if let Some(marker) = stereo_marker {
                        let _ = marker.parent().map(std::fs::create_dir_all);
                        let _ = std::fs::write(&marker, b"done\n");
                    }
                }
            }
            // Never while an import (started during the work above) is running.
            if let (Ok(dir), None) = (
                meetings::commands::meetings::get_meetings_dir(),
                meetings::meeting_job::current_cancel(),
            ) {
                let freed = meetings::commands::meetings::remove_orphaned_import_audio(
                    &conn,
                    &dir.join("audio"),
                    std::time::Duration::from_secs(600),
                );
                if freed > 0 {
                    log::info!(
                        "[INFO] Removed {:.1} GB of unused import working copies",
                        freed as f64 / 1e9
                    );
                }
            }
            // A recorded call's working copy is left behind when the app quits
            // while the call is still processing. Only when no meeting job is
            // running or waiting, and only copies a day old that no meeting uses.
            if let (Ok(dir), true) = (
                meetings::commands::meetings::get_meetings_dir(),
                meetings::meeting_job::idle(),
            ) {
                let freed = meetings::commands::meetings::remove_orphaned_meeting_audio(
                    &conn,
                    &dir.join("audio"),
                    std::time::Duration::from_secs(24 * 60 * 60),
                );
                if freed > 0 {
                    log::info!(
                        "[INFO] Removed {:.1} GB of recorded-call working copies left by an interrupted save",
                        freed as f64 / 1e9
                    );
                }
            }
            let n = meetings::commands::meetings::redate_meetings_from_file_names(&conn);
            if n > 0 {
                log::info!("[INFO] Dated {} imported meeting(s) from their file names", n);
            }
        }
        remove_retired_models();
    });
}

/// Deletes downloads of models the app now bundles: the 29 MB SepFormer voice
/// separator (replaced by the built-in Duet), Desert Ant Align's models and
/// helper, and the 95 MB wav2vec2 word aligner (both replaced by the built-in
/// Tick).
fn remove_retired_models() {
    let mut dirs = Vec::new();
    if let Ok(models) = app::utils::get_models_dir() {
        dirs.push(models.join("voice-separation"));
        dirs.push(models.join("word-aligner"));
    }
    if let Ok(root) = library::storage::app_data_root() {
        dirs.push(root.join("align").join("models"));
        dirs.push(root.join("align").join("runtime"));
    }
    for dir in dirs.into_iter().filter(|d| d.is_dir()) {
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => log::info!("[INFO] Removed retired model files at {}", dir.display()),
            Err(e) => log::warn!("[WARN] Could not remove retired model files at {}: {e}", dir.display()),
        }
    }
}

/// The tray icon and the main window's first appearance.
fn setup_tray_and_window(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    // Reopened by itself from the tray: stay there.
    #[cfg(target_os = "windows")]
    if speech::card_recovery::take_reopened() {
        app::webview_recovery::keep_hidden();
        app::commands::window::MAIN_WINDOW_REQUESTED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    // Setup System Tray
    // The window starts invisible; the frontend shows it once loaded unless
    // "start hidden" is on. If the frontend never gets that far (a crash
    // or script error), show it anyway so the app is never stuck unseen.
    if !launches_hidden(
        saved_setting("start_hidden"),
        saved_setting("show_tray_icon"),
        cfg!(target_os = "macos"),
    ) {
        let handle = app.handle().clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(15));
            if !app::commands::window::MAIN_WINDOW_REQUESTED.load(std::sync::atomic::Ordering::Relaxed) {
                log::warn!("[WARN] Frontend never showed the window; showing it now");
                focus_main_window(&handle);
            }
        });
    }

    app::tray::setup_tray(app)?;
    startup_step("tray ready");
    if saved_setting("show_tray_icon") == Some(false) {
        app::commands::window::TRAY_ICON_SHOWN.store(false, std::sync::atomic::Ordering::Relaxed);
        if let Some(tray) = app.tray_by_id("main-tray") {
            let _ = tray.set_visible(false);
        }
    }

    // Sync initial model state with tray menu item (no model loaded at startup).
    use std::sync::atomic::Ordering;
    app.state::<AudioState>().model_loaded.store(false, Ordering::Relaxed);
    app::tray::update_tray_model_item(app.handle(), false);
    Ok(())
}

/// Hotkeys, the models folder watcher, meeting detection and the local servers.
fn start_background_services(app: &mut tauri::App) {
    // Start Hotkey Listener in Background Thread
    // Clone the hotkey_config Arc so the listener reacts to config changes immediately.
    let hotkey_config = app.state::<AudioState>().hotkey_config.clone();
    let hotkey_suppressed = app.state::<AudioState>().hotkey_suppressed.clone();
    let app_handle = app.handle().clone();
    std::thread::spawn(move || {
        dictation::hotkeys::start_hotkey_listener(app_handle, hotkey_config, hotkey_suppressed);
    });

    log::info!("[INFO] Global hotkey listener started (configurable hotkey)");

    // Start File Watcher for Models Directory
    let watcher_handle = app.handle().clone();
    if let Err(e) = app::watcher::start_models_watcher(watcher_handle) {
        log::warn!("[WARN] Failed to start models watcher: {}", e);
    }

    app::settings_file::strip_settings_bom();
    app::settings_file::protect_settings();
    speech::gpu::load_preferred_device();
    // Detect GPUs once off the main thread, so the first model load doesn't
    // run the shell-out probes while it holds an engine lock.
    std::thread::spawn(|| {
        speech::gpu::devices();
    });
    library::storage::allow_recordings_in_asset_scope(app.handle());

    // A kept recording for continuing a meeting outlives its window if the
    // app quit meanwhile; drop it now.
    meetings::meeting_continuation::cleanup_expired();

    // Start Automated Meeting Detection Watcher, unless the user turned it
    // off: started anyway, it would list (and announce) a call in progress
    // before the window gets to stop it.
    // On its own thread: it asks the system's audio service, and while that is
    // frozen the window would never open.
    if meetings::meeting_detector::detection_enabled(app::settings_file::read_settings().as_ref()) {
        let meeting_handle = app.handle().clone();
        std::thread::spawn(move || {
            let state = meeting_handle.state::<AudioState>();
            if let Err(e) = state.meeting_detector.start_watching(meeting_handle.clone()) {
                log::warn!("[WARN] Failed to start meeting detector: {}", e);
            }
        });
    } else {
        log::info!("[INFO] Meeting detection is off in settings");
    }

    // Start In-Process Test Control Server (Localhost simulation & test harness)
    access::control_server::spawn_control_server(app.handle().clone());

    // Local endpoint for the `taurscribe` command-line tool.
    access::cli_server::spawn_cli_server(app.handle().clone());
    startup_step("detector and local servers started");
}

/// Unloads speech models after the chosen idle time.
fn start_auto_unload_watchdog(auto_unload_handle: tauri::AppHandle) {
    std::thread::spawn(move || {
        let mut ticks: u64 = 0;
        // Activity stamp the free heap was last handed back for; cleared when
        // the window is shown so the next hide releases again.
        let mut heap_released_at: Option<u64> = None;
        // Minute checks the window has been hidden for in a row. The page takes
        // its views down a minute after the hide, so wait for that first.
        let mut hidden_checks: u32 = 0;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            ticks += 1;
            let state = auto_unload_handle.state::<AudioState>();
            crate::app::memory::reclaim_idle(&state);
            // Closed to the tray and quiet: give freed heap pages back once,
            // with the model still loaded (macOS keeps them charged otherwise).
            if ticks.is_multiple_of(12) {
                let hidden = auto_unload_handle
                    .get_webview_window("main")
                    .is_some_and(|w| !w.is_visible().unwrap_or(true));
                hidden_checks = if hidden { hidden_checks.saturating_add(1) } else { 0 };
                if !hidden {
                    heap_released_at = None;
                } else {
                    let busy = state.engine_loading.load(std::sync::atomic::Ordering::Relaxed)
                        || state.recording_handle.lock_or_recover().is_some();
                    let last = state.last_activity_timestamp.load(std::sync::atomic::Ordering::Relaxed);
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    if crate::app::memory::should_release_hidden_heap(
                        hidden_checks >= 3,
                        busy,
                        last,
                        now,
                        heap_released_at,
                    ) {
                        crate::app::memory::release_free_heap();
                        #[cfg(target_os = "macos")]
                        app::commands::window::collect_hidden_page_garbage(&auto_unload_handle);
                        heap_released_at = Some(last);
                        log::info!("[MEMORY] Window hidden and idle: returned free heap pages");
                    }
                }
            }
            // A load refused for lack of memory is tried again once there's
            // room (checked every 30 s), so the next dictation doesn't pay for
            // the whole load. The window runs it, as the tray's Load Model does.
            if ticks.is_multiple_of(6)
                && !state.model_loaded.load(std::sync::atomic::Ordering::Relaxed)
                && !state.engine_loading.load(std::sync::atomic::Ordering::Relaxed)
                && state.recording_handle.lock_or_recover().is_none()
                // A file job, import or enrollment would refuse the load as busy,
                // and the refused load would then never be retried.
                && state.manual_model_unload_available()
                && crate::app::low_memory::take_deferred_load_if_room()
            {
                use tauri::Emitter;
                log::info!("[MEMORY] Enough memory is free now: loading the speech model that was refused");
                let _ = auto_unload_handle.emit(crate::app::events::TRAY_LOAD_MODEL, ());
            }
            // A smaller model stood in while memory was low: go back when there's room.
            if ticks.is_multiple_of(6) {
                crate::speech::commands::models::return_to_chosen_model(&auto_unload_handle);
            }
            speech::lanes::unload_idle(speech::lanes::IDLE_UNLOAD);
            let timeout = state.auto_unload_seconds.load(std::sync::atomic::Ordering::Relaxed);
            // 0 = never, 1 = immediate (handled synchronously on transcription finish)
            if timeout <= 1 {
                continue;
            }

            // Only check if an ASR model is loaded
            if !state.model_loaded.load(std::sync::atomic::Ordering::Relaxed) {
                continue;
            }

            // Guard: Do not unload if recording or engine is actively loading
            if state.engine_loading.load(std::sync::atomic::Ordering::Relaxed)
                || state.recording_handle.lock_or_recover().is_some()
            {
                continue;
            }

            let last = state.last_activity_timestamp.load(std::sync::atomic::Ordering::Relaxed);
            if last == 0 {
                continue;
            }

            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();

            // A meeting being transcribed (or any model operation) holds the
            // models: the unload would be refused, so don't announce one every
            // 5 s for the length of the job (77 times on the MacBook Air).
            if now.saturating_sub(last) >= timeout && state.manual_model_unload_available() {
                log::info!(
                    "[AUTO-UNLOAD] Inactivity timeout reached ({}s). Unloading models to free VRAM...",
                    timeout
                );
                if let Ok(unloaded) = state.unload_all_loaded_asr() {
                    if !unloaded.is_empty() {
                        state
                            .last_activity_timestamp
                            .store(0, std::sync::atomic::Ordering::Relaxed);
                        crate::app::memory::trim_process_memory();
                        crate::app::tray::reconcile_model_loaded_tray(&auto_unload_handle, &state);
                        use tauri::Emitter;
                        let _ = auto_unload_handle.emit(crate::app::events::MODEL_UNLOADED, ());
                        let _ = auto_unload_handle.emit(
                            crate::app::events::MODEL_AUTO_UNLOADED,
                            serde_json::json!({
                                "timeout_seconds": timeout,
                                "unloaded_engines": unloaded,
                            }),
                        );
                        let _ =
                            crate::app::tray::update_tray_icon(&auto_unload_handle, crate::app::types::AppState::Ready);
                        log::info!("[AUTO-UNLOAD] Successfully freed VRAM for: {:?}", unloaded);
                    }
                }
            }
        }
    });
}

/// Closing the main window either hides it to the tray or quits, as set.
fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    // The screen may have changed under the window (a display unplugged, a
    // remote-desktop session ended): fit it again. Only acts when it's too big.
    if window.label() == "main"
        && matches!(
            event,
            tauri::WindowEvent::Moved(_)
                | tauri::WindowEvent::ScaleFactorChanged { .. }
                | tauri::WindowEvent::Focused(true)
        )
    {
        if let Some(main) = window.app_handle().get_webview_window("main") {
            fit_window_to_screen(&main, false);
        }
    }
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        // Check the user's preferred close behavior (persisted in settings.json
        // and applied to AudioState at startup via set_close_behavior command).
        // "tray" (default) → hide to system tray, keep process alive.
        // "quit"           → exit the process immediately.
        let behavior = *window
            .app_handle()
            .state::<AudioState>()
            .close_behavior
            .lock_or_recover();
        let tray_shown = app::commands::window::TRAY_ICON_SHOWN.load(std::sync::atomic::Ordering::Relaxed);
        match close_action(window.label(), behavior, tray_shown, cfg!(target_os = "macos")) {
            CloseAction::Keep => {
                // The dictation overlay (a webview window on Windows/Linux)
                // shows and hides itself; closing it would break later
                // dictations, and it must never quit or hide the app.
                api.prevent_close();
            }
            CloseAction::Quit => {
                log::info!("[INFO] Window close → quit (close_behavior=quit)");
                window.app_handle().exit(0);
            }
            CloseAction::Minimize => {
                // No tray icon and no Dock: a hidden window would have no
                // way back, so keep its taskbar button.
                api.prevent_close();
                let _ = window.minimize();
                log::info!("[INFO] Window close → minimise (no tray icon to return from)");
            }
            CloseAction::HideToTray => {
                let _ = window.hide();
                api.prevent_close();
                // Tell the frontend the window is now hidden.
                use tauri::Emitter;
                let _ = window.emit(crate::app::events::WINDOW_HIDDEN, ());
                log::info!("[INFO] Window close → hide to tray (close_behavior=tray)");
            }
        }
    }
}

/// What a window's close button does.
#[derive(Debug, PartialEq, Eq)]
enum CloseAction {
    /// Not the main window: leave it open and the app as it is.
    Keep,
    Quit,
    HideToTray,
    Minimize,
}

/// Only the main window's close follows the close-button setting. Hiding it
/// needs a way back: the tray icon, or on macOS the Dock icon, which stays
/// whenever the app runs.
fn close_action(
    label: &str,
    behavior: crate::app::types::CloseBehavior,
    tray_shown: bool,
    has_dock: bool,
) -> CloseAction {
    if label != "main" {
        return CloseAction::Keep;
    }
    match behavior {
        crate::app::types::CloseBehavior::Quit => CloseAction::Quit,
        crate::app::types::CloseBehavior::Tray if tray_shown || has_dock => CloseAction::HideToTray,
        crate::app::types::CloseBehavior::Tray => CloseAction::Minimize,
    }
}

/// Whether the app launches without showing its window. "Start hidden" is
/// honoured only when there is a way back to the window: the tray icon, or
/// on macOS the Dock icon.
fn launches_hidden(start_hidden: Option<bool>, show_tray_icon: Option<bool>, has_dock: bool) -> bool {
    start_hidden == Some(true) && (show_tray_icon != Some(false) || has_dock)
}

#[cfg(test)]
mod window_fit_tests {
    use super::{fitted_position, fitted_size};

    #[test]
    fn the_window_shrinks_only_where_the_screen_is_smaller() {
        // 780×730 logical at 200% on 2560×1440 with a 48 px taskbar.
        assert_eq!(fitted_size((1560, 1460), (2560, 1344)), (1560, 1344));
        // A roomy screen leaves it alone.
        assert_eq!(fitted_size((780, 730), (1920, 1040)), (780, 730));
        // A narrow and short one shrinks both ways.
        assert_eq!(fitted_size((780, 730), (700, 600)), (700, 600));
    }

    #[test]
    fn a_window_that_fits_but_hangs_under_the_taskbar_moves_up() {
        // Windows opened the first window here on a 1280×800 screen, with
        // setup's Continue button under the 48 px taskbar.
        let area = tauri::PhysicalRect {
            position: (0, 0).into(),
            size: (1280, 752).into(),
        };
        assert_eq!(fitted_position((112, 62), (780, 730), &area), (112, 22));
        assert_eq!(fitted_position((112, 10), (780, 730), &area), (112, 10));
        assert_eq!(fitted_position((-300, 900), (780, 730), &area), (0, 22));
    }
}

#[cfg(test)]
mod window_close_tests {
    use super::{close_action, launches_hidden, CloseAction};
    use crate::app::types::CloseBehavior::{Quit, Tray};

    #[test]
    fn only_the_main_windows_close_follows_the_close_setting() {
        // The Windows/Linux dictation overlay is a webview window too.
        for behavior in [Tray, Quit] {
            assert_eq!(close_action("overlay", behavior, true, false), CloseAction::Keep);
        }
        assert_eq!(close_action("main", Quit, true, false), CloseAction::Quit);
        assert_eq!(close_action("main", Tray, true, false), CloseAction::HideToTray);
    }

    #[test]
    fn without_a_tray_icon_or_dock_closing_never_hides_the_window() {
        // Windows/Linux, tray icon off: hidden would mean unreachable.
        assert_eq!(close_action("main", Tray, false, false), CloseAction::Minimize);
        // macOS keeps its Dock icon while the menu-bar icon is off.
        assert_eq!(close_action("main", Tray, false, true), CloseAction::HideToTray);
    }

    #[test]
    fn start_hidden_needs_a_way_back_to_the_window() {
        assert!(launches_hidden(Some(true), None, false));
        assert!(launches_hidden(Some(true), Some(true), false));
        assert!(
            !launches_hidden(Some(true), Some(false), false),
            "no tray icon, no Dock"
        );
        assert!(
            launches_hidden(Some(true), Some(false), true),
            "macOS: the Dock icon stays"
        );
        assert!(!launches_hidden(None, None, true));
        assert!(!launches_hidden(Some(false), None, false));
    }
}

#[cfg(test)]
mod exit_lock_tests {
    use super::lock_within;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn a_busy_engine_is_skipped_after_the_bounded_wait() {
        let engine = Arc::new(Mutex::new(0));
        let held = engine.lock().unwrap();
        let started = Instant::now();
        assert!(lock_within(&engine, Duration::from_millis(50)).is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(held);
        assert!(lock_within(&engine, Duration::from_millis(50)).is_some());
    }

    #[test]
    fn a_poisoned_engine_lock_is_still_taken() {
        let engine = Arc::new(Mutex::new(0));
        let poisoner = engine.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock().unwrap();
            panic!("poison");
        })
        .join();
        assert!(lock_within(&engine, Duration::ZERO).is_some());
    }
}

#[cfg(test)]
mod bughunt;
