//! The app's log file. Everything the app prints goes to stdout/stderr, which
//! nothing reads when it is opened from Finder or the Start menu. When neither
//! is a terminal, both are pointed at `<app data>/logs/taurscribe.log` so a
//! problem on someone's machine leaves something to look at.
//!
//! The previous launch's log is kept as `taurscribe.previous.log`. A log that
//! grows past `MAX_BYTES` while the app runs becomes the previous log and the
//! current one starts over, so the two never take more than about 40 MB.
//!
//! What was said never goes in the file: `spoken()` shows only its length when
//! output is going to the log.
use std::borrow::Cow;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const FILE: &str = "taurscribe.log";
const PREVIOUS: &str = "taurscribe.previous.log";
const MAX_BYTES: u64 = 20 * 1024 * 1024;

static TO_FILE: AtomicBool = AtomicBool::new(false);

/// The log file, written to directly by the logger. Pointing stdout/stderr at
/// it (`redirect`) also brings native libraries' output, but on Windows an app
/// started from Explorer at sign-in wrote nothing through them; the logger's
/// own lines must not depend on that.
static DIRECT: std::sync::OnceLock<std::sync::Mutex<std::fs::File>> = std::sync::OnceLock::new();

/// One line into the log file, or to stdout/stderr when there is none.
fn write_line(line: std::fmt::Arguments<'_>, error: bool) {
    if let Some(file) = DIRECT.get() {
        use std::io::Write;
        let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(file, "{line}");
        return;
    }
    if error {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}

/// The app's logger: `log::info!` and below go to stdout, warnings and errors
/// to stderr (both the log file once `start` has run). Messages keep their
/// `[AREA]` prefix. `TAURSCRIBE_LOG` sets the level: error, warn, info
/// (default), debug, trace or off.
struct Logger;

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        if record.target().starts_with("transcribe_cpp") {
            if let Some(line) = crate::speech::load_trace::native_line(record.level(), &record.args().to_string()) {
                write_line(format_args!("{line}"), record.level() <= log::Level::Warn);
            }
            return;
        }
        write_line(
            *record.args(),
            matches!(record.level(), log::Level::Error | log::Level::Warn),
        );
    }

    fn flush(&self) {}
}

fn level_from(setting: Option<&str>) -> log::LevelFilter {
    match setting.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("off") => log::LevelFilter::Off,
        Some("error") => log::LevelFilter::Error,
        Some("warn") => log::LevelFilter::Warn,
        Some("debug") => log::LevelFilter::Debug,
        Some("trace") => log::LevelFilter::Trace,
        _ => log::LevelFilter::Info,
    }
}

/// Installs the logger once; later calls do nothing.
pub fn init_logger() {
    static LOGGER: Logger = Logger;
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(level_from(std::env::var("TAURSCRIBE_LOG").ok().as_deref()));
    }
}

pub fn dir() -> Result<PathBuf, String> {
    Ok(crate::library::storage::app_data_root()?.join("logs"))
}

/// Spoken text for a log line: itself in a terminal, only its size in the file.
pub fn spoken(text: &str) -> Cow<'_, str> {
    if TO_FILE.load(Ordering::Relaxed) {
        Cow::Owned(format!("<{} characters>", text.chars().count()))
    } else {
        Cow::Borrowed(text)
    }
}

/// Moves this launch's predecessor aside and opens a fresh log.
fn open_fresh(dir: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    let current = dir.join(FILE);
    if current.exists() {
        let previous = dir.join(PREVIOUS);
        let _ = std::fs::remove_file(&previous);
        std::fs::rename(&current, &previous)?;
    }
    std::fs::OpenOptions::new().create(true).append(true).open(current)
}

/// Copies a log past `max` to the previous log and empties it. Writes keep
/// going to its end, as the file is open for appending.
fn roll_over_if_large(log: &std::fs::File, dir: &Path, max: u64) -> bool {
    if log.metadata().map(|m| m.len()).unwrap_or(0) <= max {
        return false;
    }
    // Emptied through a second handle: Windows refuses to truncate through an
    // append-only one. The log's own handle keeps appending at the new end.
    std::fs::copy(dir.join(FILE), dir.join(PREVIOUS)).is_ok()
        && std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join(FILE))
            .and_then(|f| f.set_len(0))
            .is_ok()
}

/// Starts writing to the log file unless the app was started from a terminal.
/// Call once, early, after a pending factory reset has run.
pub fn start() {
    if std::io::stdout().is_terminal() || std::io::stderr().is_terminal() {
        return;
    }
    let file = match dir().and_then(|dir| open_fresh(&dir).map_err(|e| e.to_string())) {
        Ok(file) => file,
        Err(_) => return,
    };
    let watched = file.try_clone().ok();
    let direct = file
        .try_clone()
        .ok()
        .map(|f| DIRECT.set(std::sync::Mutex::new(f)).is_ok())
        .unwrap_or(false);
    // Native libraries (ggml, WebView2) still print; send that to the file too.
    let redirected = redirect(file);
    if direct || redirected {
        TO_FILE.store(true, Ordering::Relaxed);
        if let (Some(watched), Ok(dir)) = (watched, dir()) {
            std::thread::Builder::new()
                .name("log-size".into())
                .spawn(move || loop {
                    std::thread::sleep(std::time::Duration::from_secs(300));
                    if roll_over_if_large(&watched, &dir, MAX_BYTES) {
                        log::info!(
                            "[LOG] The log reached {} MB; the earlier part is in {PREVIOUS}",
                            MAX_BYTES / 1024 / 1024
                        );
                    }
                })
                .ok();
        }
        // The file's header line, written whatever level TAURSCRIBE_LOG sets.
        write_line(
            format_args!(
                "[LOG] Taurscribe {} started {} ({} {})",
                env!("CARGO_PKG_VERSION"),
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S %z"),
                std::env::consts::OS,
                std::env::consts::ARCH,
            ),
            false,
        );
    }
}

#[cfg(unix)]
fn redirect(file: std::fs::File) -> bool {
    use std::os::fd::IntoRawFd;
    let fd = file.into_raw_fd();
    // Both point at the same open file; native libraries' output comes too.
    let ok = unsafe { libc::dup2(fd, libc::STDOUT_FILENO) >= 0 && libc::dup2(fd, libc::STDERR_FILENO) >= 0 };
    // Started with fd 1 or 2 closed, the log file itself got that number:
    // closing it would close stdout/stderr again, and the next file or socket
    // opened would receive native libraries' prints.
    if fd != libc::STDOUT_FILENO && fd != libc::STDERR_FILENO {
        unsafe { libc::close(fd) };
    }
    ok
}

#[cfg(windows)]
fn redirect(file: std::fs::File) -> bool {
    use std::os::windows::io::IntoRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    // Rust's println! looks the handle up on every write. The handle stays
    // open for the life of the process.
    let handle = HANDLE(file.into_raw_handle());
    unsafe { SetStdHandle(STD_OUTPUT_HANDLE, handle).is_ok() && SetStdHandle(STD_ERROR_HANDLE, handle).is_ok() }
}

#[cfg(not(any(unix, windows)))]
fn redirect(_file: std::fs::File) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_launch_keeps_the_previous_log_and_starts_fresh() {
        let dir = std::env::temp_dir().join(format!("ts_log_rotation_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        use std::io::Write;
        writeln!(open_fresh(&dir).unwrap(), "first launch").unwrap();
        writeln!(open_fresh(&dir).unwrap(), "second launch").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "second launch\n");
        assert_eq!(std::fs::read_to_string(dir.join(PREVIOUS)).unwrap(), "first launch\n");
        writeln!(open_fresh(&dir).unwrap(), "third launch").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(PREVIOUS)).unwrap(), "second launch\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_large_log_becomes_the_previous_one_and_keeps_being_written() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("ts_log_rollover_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut log = open_fresh(&dir).unwrap();
        writeln!(log, "0123456789").unwrap();
        assert!(!roll_over_if_large(&log, &dir, 100));
        assert!(roll_over_if_large(&log, &dir, 5));
        writeln!(log, "after").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "after\n");
        assert_eq!(std::fs::read_to_string(dir.join(PREVIOUS)).unwrap(), "0123456789\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeated_roll_overs_never_keep_more_than_two_logs() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("ts_log_bounded_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // A previous launch's log, then a long run that rolls over several times.
        writeln!(open_fresh(&dir).unwrap(), "last launch").unwrap();
        let mut log = open_fresh(&dir).unwrap();
        let max = 64;
        for round in 0..5 {
            for _ in 0..10 {
                writeln!(log, "round {round} line").unwrap();
            }
            assert!(roll_over_if_large(&log, &dir, max));
            let size = |name: &str| std::fs::metadata(dir.join(name)).map(|m| m.len()).unwrap_or(0);
            assert!(size(FILE) <= max, "current log is emptied");
            // The previous log holds only the last round, not every earlier one.
            let previous = std::fs::read_to_string(dir.join(PREVIOUS)).unwrap();
            assert!(previous.starts_with(&format!("round {round} ")), "{previous}");
            assert!(!previous.contains("last launch"));
        }
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(files.len(), 2);
        // The real limit: two files of at most MAX_BYTES each, about 40 MB.
        assert_eq!(2 * MAX_BYTES, 40 * 1024 * 1024);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spoken_text_is_only_measured_in_the_file() {
        assert_eq!(spoken("hello there"), "hello there");
        TO_FILE.store(true, Ordering::Relaxed);
        assert_eq!(spoken("hello there"), "<11 characters>");
        TO_FILE.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod level_tests {
    use super::level_from;

    #[test]
    fn the_log_level_comes_from_a_word_and_defaults_to_info() {
        assert_eq!(level_from(None), log::LevelFilter::Info);
        assert_eq!(level_from(Some(" Debug ")), log::LevelFilter::Debug);
        assert_eq!(level_from(Some("off")), log::LevelFilter::Off);
        assert_eq!(level_from(Some("warn")), log::LevelFilter::Warn);
        assert_eq!(level_from(Some("nonsense")), log::LevelFilter::Info);
    }
}
