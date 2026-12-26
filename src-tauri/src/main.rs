// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// The speech libraries are compiled for AVX2 and their start-up code can run
// before `main`, so the processor check has to come before that: the C runtime
// calls the .CRT$XC? entries in alphabetical order, and theirs are in $XCU.
#[cfg(all(windows, target_env = "msvc", target_arch = "x86_64"))]
#[used]
#[link_section = ".CRT$XCB"]
static CHECK_PROCESSOR: extern "C" fn() = taurscribe_lib::app::cpu_features::stop_if_too_old;

fn main() {
    #[cfg(target_arch = "x86_64")]
    taurscribe_lib::app::cpu_features::stop_if_too_old();
    taurscribe_lib::speech::gpu::skip_missing_vulkan();
    // Worker processes return before the app's own startup does this (audit F23).
    taurscribe_lib::app::platform_tuning::restore_normal_process_priority();
    if std::env::args().nth(1).as_deref() == Some("--_diarization-worker") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if let Err(error) = taurscribe_lib::meetings::neural_diarizer::run_worker(&args) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    // Internal: restores system audio if the app that muted it dies. No Tauri,
    // window, tray, allocator setup or models; not listed in the CLI help.
    if std::env::args().nth(1).as_deref() == Some(taurscribe_lib::audio::system_audio::WATCHDOG_FLAG) {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if let Err(error) = taurscribe_lib::audio::system_audio::run_restore_watchdog(&args) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    // Internal: asks macOS for a permission from a process it has not refused yet.
    #[cfg(target_os = "macos")]
    if std::env::args().nth(1).as_deref() == Some(taurscribe_lib::app::commands::permissions::ASK_FLAG) {
        taurscribe_lib::app::commands::permissions::run_ask();
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--_benchmark-worker") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if let Err(error) = taurscribe_lib::speech::commands::benchmark::run_benchmark_worker(&args) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--_rehearsal-worker") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if let Err(error) = taurscribe_lib::speech::commands::rehearsal::run_rehearsal_worker(&args) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--_speech-benchmark-worker") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if let Err(error) = taurscribe_lib::speech::commands::speech_benchmark::run_speech_benchmark_worker(&args) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    // `taurscribe mcp`: read-only transcript server for LLM apps (stdio), no window.
    if std::env::args().nth(1).as_deref() == Some("mcp") {
        taurscribe_lib::access::mcp_server::run();
        return;
    }
    // `taurscribe <command>`: the command-line tool (start, stop, transcribe, history …).
    // The app itself only gets flags (`--autostart`), so any other word is a
    // mistyped command: report it instead of opening the app.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args
        .first()
        .is_some_and(|a| taurscribe_lib::access::cli::is_cli_command(a) || !a.starts_with('-'))
    {
        std::process::exit(taurscribe_lib::access::cli::run(args));
    }
    if let Err(error) = taurscribe_lib::app::memory::prepare_app_allocator() {
        eprintln!("[MEMORY] {error}");
    }
    taurscribe_lib::run()
}
