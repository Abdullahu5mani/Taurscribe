// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--_diarization-worker") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if let Err(error) = taurscribe_lib::neural_diarizer::run_worker(&args) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    // Internal: restores system audio if the app that muted it dies. No Tauri,
    // window, tray, allocator setup or models; not listed in the CLI help.
    if std::env::args().nth(1).as_deref() == Some(taurscribe_lib::system_audio::WATCHDOG_FLAG) {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if let Err(error) = taurscribe_lib::system_audio::run_restore_watchdog(&args) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--_benchmark-worker") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if let Err(error) = taurscribe_lib::commands::benchmark::run_benchmark_worker(&args) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--_speech-benchmark-worker") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if let Err(error) = taurscribe_lib::commands::speech_benchmark::run_speech_benchmark_worker(&args) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    // `taurscribe mcp`: read-only transcript server for LLM apps (stdio), no window.
    if std::env::args().nth(1).as_deref() == Some("mcp") {
        taurscribe_lib::mcp_server::run();
        return;
    }
    // `taurscribe <command>`: the command-line tool (start, stop, transcribe, history …).
    // The app itself only gets flags (`--autostart`), so any other word is a
    // mistyped command: report it instead of opening the app.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args
        .first()
        .is_some_and(|a| taurscribe_lib::cli::is_cli_command(a) || !a.starts_with('-'))
    {
        std::process::exit(taurscribe_lib::cli::run(args));
    }
    if let Err(error) = taurscribe_lib::memory::prepare_app_allocator() {
        eprintln!("[MEMORY] {error}");
    }
    taurscribe_lib::run()
}
