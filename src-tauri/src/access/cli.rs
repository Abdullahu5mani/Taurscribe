//! The `taurscribe` command-line tool.
//!
//! Dictation and file transcription go to the running app through the local
//! endpoint in `cli_server.rs` (the app is started if needed). History commands
//! read the transcript database directly, so they work while the app is closed.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::access::cli_server::{endpoint_path, CliResponse, Endpoint};

const HELP: &str = "\
taurscribe — speech-to-text from the command line

Usage: taurscribe <command> [options]

Dictation (uses the running app; starts it if needed):
  start                    start dictating, like pressing the hotkey
  stop [--print]           stop; the text is pasted as usual. --print also
                           waits for the transcript and prints it
  toggle                   start or stop

Files:
  transcribe <file>... [--json]
                           transcribe audio files with the active engine

Meetings:
  import-meeting <file|directory>... [--model ID] [--speakers N] [--json]
                           import each recording as a separate meeting
  import-meeting <file>... --combine --title Meeting-name
                           join recordings into one meeting
  stop-meeting             stop meeting processing and its pending batch
  meeting-processing --json
                           current stage and available draft

Status:
  status [--json]          is the app running, recording, which model is loaded
  benchmark [--json]       time the loaded model on each GPU and the CPU

History (reads your transcripts; works with the app closed):
  history [--limit N] [--kind dictation|file|meeting]
  search <words>... [--limit N] [--kind dictation|file|meeting]
  show <id>                one dictation or file transcript
  meeting <id>             one meeting, with speaker labels

Setup:
  install-cli              put `taurscribe` on your PATH
  uninstall-cli            remove it again
  mcp                      run the read-only MCP server for LLM apps (stdio)
  help, --version
";

const EXIT_ERROR: i32 = 1;
const EXIT_USAGE: i32 = 2;
const EXIT_NOT_RUNNING: i32 = 3;

/// True when `taurscribe <arg>` should run the CLI instead of opening the app.
pub fn is_cli_command(arg: &str) -> bool {
    matches!(
        arg,
        "start"
            | "stop"
            | "toggle"
            | "transcribe"
            | "status"
            | "benchmark"
            | "history"
            | "search"
            | "show"
            | "meeting"
            | "import-meeting"
            | "stop-meeting"
            | "meeting-processing"
            | "install-cli"
            | "uninstall-cli"
            | "help"
            | "--help"
            | "-h"
            | "--version"
            | "-V"
    )
}

/// Runs a CLI command and returns the process exit code.
pub fn run(args: Vec<String>) -> i32 {
    attach_console();
    let (cmd, rest) = match args.split_first() {
        Some((c, r)) => (c.as_str(), r.to_vec()),
        None => ("help", Vec::new()),
    };
    let o = Opts::parse(&rest);
    let result = match cmd {
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(())
        }
        "--version" | "-V" => {
            println!("taurscribe {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "status" => cmd_status(&o),
        "benchmark" => cmd_benchmark(&o),
        "start" | "stop" | "toggle" => cmd_dictate(cmd, &o),
        "transcribe" => cmd_transcribe(&o),
        "import-meeting" => cmd_import_meeting(&o),
        "stop-meeting" | "meeting-processing" => o.check().and_then(|()| {
            if !o.pos.is_empty() || o.print || o.limit.is_some() || o.kind.is_some() {
                return Err(Fail::Usage("this command takes only --json".into()));
            }
            let result = request(cmd, Value::Null, Some(Duration::from_secs(10)))?;
            if o.json {
                println!("{result}");
            } else {
                println!(
                    "{}",
                    if cmd == "stop-meeting" {
                        if result["cancelled"] == true {
                            "Stopping meeting processing…".into()
                        } else {
                            "No cancellable meeting is processing".into()
                        }
                    } else {
                        result.to_string()
                    }
                );
            }
            Ok(())
        }),
        "history" => cmd_history(&o),
        "search" => cmd_search(&o),
        "show" => cmd_show("get_transcript", &o),
        "meeting" => cmd_show("get_meeting", &o),
        "install-cli" | "uninstall-cli" => o.check_bare().and_then(|()| {
            let r = if cmd == "install-cli" { install() } else { uninstall() };
            r.map(|m| println!("{m}")).map_err(Fail::Other)
        }),
        other => Err(Fail::Usage(format!("unknown command: {other}"))),
    };
    match result {
        Ok(()) => 0,
        Err(Fail::Usage(m)) => {
            eprintln!("taurscribe: {m}\nRun `taurscribe help` for the list of commands.");
            EXIT_USAGE
        }
        Err(Fail::NotRunning) => {
            eprintln!("taurscribe: the app isn't running. Open Taurscribe, or run `taurscribe start` to launch it.");
            EXIT_NOT_RUNNING
        }
        Err(Fail::Other(m)) => {
            eprintln!("taurscribe: {m}");
            EXIT_ERROR
        }
    }
}

enum Fail {
    Usage(String),
    NotRunning,
    Other(String),
}

impl From<String> for Fail {
    fn from(s: String) -> Self {
        Fail::Other(s)
    }
}

/// Positional arguments plus the few flags the commands take.
struct Opts {
    pos: Vec<String>,
    json: bool,
    print: bool,
    limit: Option<i64>,
    kind: Option<String>,
    bad: Option<String>,
    model: Option<String>,
    speakers: Option<usize>,
    title: Option<String>,
    combine: bool,
    cpu: bool,
}

impl Opts {
    fn parse(args: &[String]) -> Self {
        let mut o = Opts {
            pos: Vec::new(),
            json: false,
            print: false,
            limit: None,
            kind: None,
            bad: None,
            model: None,
            speakers: None,
            title: None,
            combine: false,
            cpu: false,
        };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--json" => o.json = true,
                "--print" => o.print = true,
                "--combine" => o.combine = true,
                "--cpu" => o.cpu = true,
                "--model" => match it.next() {
                    Some(value) => o.model = Some(value.clone()),
                    None => o.bad = Some("--model needs an ID".into()),
                },
                "--title" => match it.next() {
                    Some(value) => o.title = Some(value.clone()),
                    None => o.bad = Some("--title needs a name".into()),
                },
                "--speakers" => match it
                    .next()
                    .and_then(|value| value.parse::<usize>().ok())
                    .filter(|n| (1..=32).contains(n))
                {
                    Some(n) => o.speakers = Some(n),
                    None => o.bad = Some("--speakers needs a number from 1 to 32".into()),
                },
                "--limit" | "-n" => match it.next().and_then(|v| v.parse().ok()) {
                    Some(n) => o.limit = Some(n),
                    None => o.bad = Some("--limit needs a number".into()),
                },
                "--kind" => match it.next().map(String::as_str) {
                    Some(k @ ("dictation" | "file" | "meeting")) => o.kind = Some(k.into()),
                    _ => o.bad = Some("--kind must be dictation, file or meeting".into()),
                },
                "--" => o.pos.extend(it.by_ref().cloned()),
                f if f.starts_with("--") => o.bad = Some(format!("unknown option: {f}")),
                _ => o.pos.push(a.clone()),
            }
        }
        o
    }
    /// For commands that take no arguments at all.
    fn check_bare(&self) -> Result<(), Fail> {
        self.check()?;
        if self.json || self.print || self.limit.is_some() || self.kind.is_some() || !self.pos.is_empty() {
            return Err(Fail::Usage("this command takes no arguments".into()));
        }
        Ok(())
    }
    fn check(&self) -> Result<(), Fail> {
        if self.model.is_some() || self.speakers.is_some() || self.title.is_some() || self.combine || self.cpu {
            return Err(Fail::Usage("meeting options require import-meeting".into()));
        }
        match &self.bad {
            Some(m) => Err(Fail::Usage(m.clone())),
            None => Ok(()),
        }
    }
}

// ── talking to the app ──────────────────────────────────────────────────────

fn read_endpoint() -> Option<Endpoint> {
    let s = std::fs::read_to_string(endpoint_path()?).ok()?;
    serde_json::from_str(&s).ok()
}

/// Sends one request. `Err(NotRunning)` when nothing answers on the advertised port.
fn request(cmd: &str, args: Value, timeout: Option<Duration>) -> Result<Value, Fail> {
    let ep = read_endpoint().ok_or(Fail::NotRunning)?;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], ep.port));
    let mut sock = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|_| Fail::NotRunning)?;
    sock.set_read_timeout(timeout).map_err(|e| e.to_string())?;
    let line = json!({ "token": ep.token, "cmd": cmd, "args": args }).to_string() + "\n";
    sock.write_all(line.as_bytes()).map_err(|_| Fail::NotRunning)?;
    let mut reply = String::new();
    BufReader::new(sock)
        .read_line(&mut reply)
        .map_err(|e| format!("no reply from Taurscribe: {e}"))?;
    // Another program on a reused port won't speak this protocol.
    let resp: CliResponse = serde_json::from_str(&reply).map_err(|_| Fail::NotRunning)?;
    if resp.ok {
        Ok(resp.data)
    } else {
        Err(Fail::Other(resp.error.unwrap_or_else(|| "request failed".into())))
    }
}

/// The live meeting from the running app, or `None` when the app isn't running.
pub(crate) fn live_meeting() -> Result<Option<Value>, String> {
    match request("live-meeting", Value::Null, Some(Duration::from_secs(5))) {
        Ok(v) => Ok(Some(v)),
        Err(Fail::NotRunning) => Ok(None),
        Err(Fail::Usage(m) | Fail::Other(m)) => Err(m),
    }
}

/// The status, or `None` when the app isn't running.
fn try_status() -> Result<Option<Value>, Fail> {
    match request("status", Value::Null, Some(Duration::from_secs(10))) {
        Ok(v) => Ok(Some(v)),
        Err(Fail::NotRunning) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Starts the app if needed and waits until its UI can receive dictation events
/// (listeners registered, and not loading a model or finishing a dictation).
fn ensure_running() -> Result<(), Fail> {
    if let Some(st) = try_status()? {
        if st["ui_ready"].as_bool() == Some(true) {
            return Ok(());
        }
    } else {
        eprintln!("Starting Taurscribe…");
        launch_app()?;
    }
    // Includes loading the model at startup, which takes a while for large ones.
    let deadline = Instant::now() + Duration::from_secs(180);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(400));
        if let Some(st) = try_status()? {
            if st["ui_ready"].as_bool() == Some(true) {
                return Ok(());
            }
        }
    }
    Err(Fail::Other("Taurscribe was not ready within 3 minutes".into()))
}

/// The real executable, with any `install-cli` symlink resolved.
fn app_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("could not find the Taurscribe executable: {e}"))?;
    // Windows has no install-cli symlink to resolve, and canonicalize there gives
    // a \\?\C:\… path, which would end up in the user's PATH.
    if cfg!(windows) {
        return Ok(exe);
    }
    Ok(std::fs::canonicalize(&exe).unwrap_or(exe))
}

/// Windows hands a new process every inheritable handle, whatever its own
/// output is set to. The app would keep the pipe a script reads this command
/// through, and the script would wait until the app quits.
#[cfg(windows)]
fn keep_our_output_from_children() {
    use windows::Win32::Foundation::{SetHandleInformation, HANDLE_FLAGS, HANDLE_FLAG_INHERIT};
    use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            if let Ok(handle) = GetStdHandle(which) {
                let _ = SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            }
        }
    }
}

fn launch_app() -> Result<(), String> {
    let exe = app_exe()?;
    // macOS: go through LaunchServices so the app gets its normal bundle context.
    #[cfg(target_os = "macos")]
    if let Some(bundle) = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")) {
        // By full path: a writable directory early in PATH can't swap it.
        let ok = std::process::Command::new("/usr/bin/open")
            .arg("-a")
            .arg(bundle)
            .status()
            .map_err(|e| e.to_string())?
            .success();
        return if ok {
            Ok(())
        } else {
            Err("`open` could not start Taurscribe".into())
        };
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Its own process group, so Ctrl+C (or a hangup) aimed at this command in
    // the terminal doesn't also kill the app it just started.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(DETACHED_PROCESS);
        keep_our_output_from_children();
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start Taurscribe: {e}"))
}

// ── commands ────────────────────────────────────────────────────────────────

fn cmd_benchmark(o: &Opts) -> Result<(), Fail> {
    o.check()?;
    if try_status()?.is_none() {
        return Err(Fail::NotRunning);
    }
    if !o.json {
        eprintln!("Comparing unloaded and loaded models on each device (11 s of speech, three pairs each)…");
    }
    // Loading a large model on each device can take minutes.
    let report = request("benchmark", Value::Null, Some(Duration::from_secs(1800)))?;
    if o.json {
        println!("{report}");
        return Ok(());
    }
    println!(
        "{} · {}",
        report["engine"].as_str().unwrap_or("?"),
        report["model"].as_str().unwrap_or("?")
    );
    for r in report["results"].as_array().into_iter().flatten() {
        let device = format!(
            "{} ({})",
            r["name"].as_str().unwrap_or("?"),
            r["backend"].as_str().unwrap_or("?")
        );
        match r["error"].as_str() {
            Some(e) => println!("  {device:<44} failed: {e}"),
            None => println!(
                "  {device:<44} {:>6.1}x real time  (unloaded {:.2}s, loaded {:.2}s; speech load {:.2}s)",
                r["realtime"].as_f64().unwrap_or(0.0),
                r["unloaded_total_s"].as_f64().unwrap_or(0.0),
                r["loaded_total_s"].as_f64().unwrap_or(0.0),
                r["load_s"].as_f64().unwrap_or(0.0)
            ),
        }
    }
    if let Some(error) = report["restore_error"].as_str() {
        return Err(Fail::Other(format!(
            "Speed test finished, but restoring the model failed: {error}"
        )));
    }
    Ok(())
}

fn cmd_status(o: &Opts) -> Result<(), Fail> {
    o.check()?;
    let Some(st) = try_status()? else {
        if o.json {
            println!("{}", json!({ "running": false }));
            return Ok(());
        }
        return Err(Fail::NotRunning);
    };
    if o.json {
        let mut st = st;
        st["running"] = json!(true);
        println!("{st}");
        return Ok(());
    }
    let s = |k: &str| st[k].as_str().unwrap_or("").to_string();
    println!("Taurscribe {} · running (pid {})", s("version"), st["pid"]);
    let rec = if st["recording"].as_bool() == Some(true) {
        if st["paused"].as_bool() == Some(true) {
            "paused"
        } else {
            "yes"
        }
    } else {
        "no"
    };
    println!("Recording: {rec}");
    let model = match st["model"].as_str() {
        Some(m) => format!("{m} ({})", st["backend"].as_str().unwrap_or("?")),
        None if st["engine_loading"].as_bool() == Some(true) => "loading…".into(),
        None => "not loaded (loads on first use)".into(),
    };
    println!("Engine: {} · model: {model}", s("engine"));
    Ok(())
}

fn cmd_dictate(cmd: &str, o: &Opts) -> Result<(), Fail> {
    o.check()?;
    if o.print && cmd != "stop" {
        return Err(Fail::Usage("--print only works with `stop`".into()));
    }
    // Stopping never launches the app: there is nothing to stop.
    let meeting = if cmd == "stop" {
        try_status()?.ok_or(Fail::NotRunning)?["meeting"].as_bool() == Some(true)
    } else {
        ensure_running()?;
        false
    };
    let before = if o.print {
        crate::access::mcp_server::latest_transcript().map(|(id, _)| id)
    } else {
        None
    };
    let r = request("dictate", json!({ "action": cmd }), Some(Duration::from_secs(10)))?;
    let started = r["was_recording"].as_bool() != Some(true);
    wait_for_recording(started)?;
    match cmd {
        "start" => eprintln!("Recording. Run `taurscribe stop` to finish."),
        "toggle" if started => eprintln!("Recording. Run `taurscribe toggle` again to finish."),
        _ => eprintln!("Stopped. Transcribing…"),
    }
    if o.print && meeting {
        // Meetings go to Meetings, not to the dictation history --print reads.
        eprintln!("This was a meeting recording: it is saved in Meetings (see `taurscribe history --kind meeting`).");
        return Ok(());
    }
    if o.print {
        // The app saves the recognized text as it stops; the UI then replaces it
        // with its final text (dictionary, grammar correction, snippets) and
        // pastes. Read the entry once the UI is done with it.
        let nothing =
            || Fail::Other("no transcript was saved (the recording may have been too short, or silent)".into());
        let deadline = Instant::now() + Duration::from_secs(180);
        let mut done_without_text = 0;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(300));
            let ui_done = try_status()?.is_none_or(|s| s["ui_ready"].as_bool() == Some(true));
            let latest =
                crate::access::mcp_server::latest_transcript().filter(|(id, _)| before.is_none_or(|b| *id > b));
            match (latest, ui_done) {
                (Some((_, text)), true) => {
                    println!("{text}");
                    return Ok(());
                }
                // Finished with nothing saved; seen twice to be sure it is over.
                (None, true) => {
                    done_without_text += 1;
                    if done_without_text >= 2 {
                        return Err(nothing());
                    }
                }
                _ => done_without_text = 0,
            }
        }
        return Err(nothing());
    }
    Ok(())
}

/// Waits until the app reports `recording == want`. The app can ignore a
/// dictation event (the last transcript is still processing, no model is
/// installed), so the emitted event alone doesn't mean it happened. A model
/// load before the recording starts extends the wait, and a start gets longer
/// because the first one can wait on the microphone permission prompt.
fn wait_for_recording(want: bool) -> Result<(), Fail> {
    let give_up = Instant::now() + Duration::from_secs(180);
    let patience = Duration::from_secs(if want { 30 } else { 10 });
    let mut last_busy = Instant::now();
    while Instant::now() < give_up && last_busy.elapsed() < patience {
        let st = try_status()?.ok_or(Fail::NotRunning)?;
        if st["recording"].as_bool() == Some(want) {
            return Ok(());
        }
        if st["engine_loading"].as_bool() == Some(true) {
            last_busy = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(Fail::Other(if want {
        "Taurscribe did not start recording (check the app: a model may be missing, or the last dictation is still being transcribed)".into()
    } else {
        "Taurscribe did not stop recording".into()
    }))
}

/// The recordings named by `inputs`, in the order given: a file argument
/// stays where it was typed (`--combine` joins them in that order), a folder
/// contributes its recordings sorted by name. Each file appears once.
pub(crate) fn meeting_files(inputs: &[String]) -> Result<Vec<PathBuf>, String> {
    fn visit(path: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
        if path.is_dir() {
            let mut entries = Vec::new();
            for entry in std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
                let entry = entry.map_err(|e| e.to_string())?;
                if !entry.file_type().map_err(|e| e.to_string())?.is_symlink() {
                    entries.push(entry.path());
                }
            }
            entries.sort();
            for entry in entries {
                visit(&entry, files)?;
            }
        } else if path.is_file() {
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if crate::meetings::recording_import::EXTENSIONS.contains(&ext.as_str()) {
                files.push(std::path::absolute(path).map_err(|e| e.to_string())?);
            }
        } else {
            return Err(format!("no such path: {}", path.display()));
        }
        Ok(())
    }
    let mut found = Vec::new();
    for input in inputs {
        visit(Path::new(input), &mut found)?;
    }
    let mut seen = std::collections::HashSet::new();
    let files: Vec<PathBuf> = found.into_iter().filter(|f| seen.insert(f.clone())).collect();
    if files.is_empty() {
        return Err("No supported meeting recordings found".into());
    }
    Ok(files)
}
/// Prints the running import's stage and transcription percentage to stderr
/// while one meeting imports, so a long batch shows where each meeting is.
/// Polls the app's own status; stdout (and `--json`) is unchanged.
struct ImportProgress {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ImportProgress {
    fn watch(prefix: String) -> Self {
        use std::sync::atomic::Ordering;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut last = String::new();
            while !flag.load(Ordering::Relaxed) {
                for _ in 0..20 {
                    if flag.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                let Ok(status) = request("meeting-processing", json!({}), Some(Duration::from_secs(5))) else {
                    continue;
                };
                if let Some(line) = import_progress_line(&status) {
                    if line != last {
                        eprintln!("  {prefix} {line}");
                        last = line;
                    }
                }
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for ImportProgress {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// "Transcribing audio — 40%" from the app's import status; the percentage is
/// rounded down to tens so a long meeting prints a handful of lines, not hundreds.
fn import_progress_line(status: &Value) -> Option<String> {
    if !status["running"].as_bool().unwrap_or(false) {
        return None;
    }
    let stage = status["stage"].as_str().unwrap_or("Preparing").trim();
    let preview = &status["preview"];
    let (done, total) = (
        preview["completed_ms"].as_u64().unwrap_or(0),
        preview["total_ms"].as_u64().unwrap_or(0),
    );
    Some(if total > 0 && stage.starts_with("Transcribing") {
        format!("{stage} — {}%", (done.min(total) * 100 / total) / 10 * 10)
    } else {
        stage.to_string()
    })
}

fn cmd_import_meeting(o: &Opts) -> Result<(), Fail> {
    if let Some(bad) = o.bad.as_ref() {
        return Err(Fail::Usage(bad.clone()));
    }
    if o.pos.is_empty() || o.print || o.limit.is_some() || o.kind.is_some() {
        return Err(Fail::Usage(
            "import-meeting needs recording files or a directory".into(),
        ));
    }
    let files = meeting_files(&o.pos)?;
    if o.title.is_some() && !o.combine && files.len() > 1 {
        return Err(Fail::Usage("--title requires one recording or --combine".into()));
    }
    ensure_running()?;
    let jobs: Vec<Vec<PathBuf>> = if o.combine {
        vec![files]
    } else {
        files.into_iter().map(|file| vec![file]).collect()
    };
    let mut failed = 0;
    for (index, paths) in jobs.iter().enumerate() {
        let title = o
            .title
            .clone()
            .unwrap_or_else(|| paths[0].file_stem().unwrap_or_default().to_string_lossy().into_owned());
        eprintln!("Importing meeting {}/{}: {title}…", index + 1, jobs.len());
        let begin = Instant::now();
        let watcher = ImportProgress::watch(format!("[{}/{}]", index + 1, jobs.len()));
        let outcome = request(
            "import-meeting",
            json!({"paths":paths,"title":title,"model":o.model,"speakers":o.speakers,"use_gpu":if o.cpu{Some(false)}else{None}}),
            None,
        );
        drop(watcher);
        match outcome {
            Ok(result) => {
                if o.json {
                    println!("{result}");
                } else {
                    println!(
                        "Saved meeting {}: {} ({:.1}s)",
                        result["meeting_id"],
                        title,
                        begin.elapsed().as_secs_f64()
                    );
                }
            }
            Err(Fail::Other(error)) => {
                if o.json {
                    println!(
                        "{}",
                        json!({"title":title,"error":error,"processing_ms":begin.elapsed().as_millis()})
                    );
                }
                eprintln!("taurscribe: {title}: {error}");
                if error.contains(crate::meetings::meeting_job::STOPPED) {
                    return Err(Fail::Other(format!(
                        "{}; remaining meetings were not started",
                        crate::meetings::meeting_job::STOPPED
                    )));
                }
                failed += 1;
            }
            Err(error) => return Err(error),
        }
    }
    if failed > 0 {
        return Err(Fail::Other(format!(
            "{failed} of {} meeting imports failed",
            jobs.len()
        )));
    }
    Ok(())
}

fn cmd_transcribe(o: &Opts) -> Result<(), Fail> {
    o.check()?;
    if o.pos.is_empty() {
        return Err(Fail::Usage("transcribe needs at least one audio file".into()));
    }
    // `absolute`, not `canonicalize`: on Windows the latter gives \\?\C:\… paths,
    // which then show up in the output instead of the names that were passed.
    let files: Vec<PathBuf> = o
        .pos
        .iter()
        .map(|f| match std::path::absolute(f) {
            Ok(p) if p.is_file() => Ok(p),
            _ => Err(Fail::Other(format!("no such file: {f}"))),
        })
        .collect::<Result<_, _>>()?;
    ensure_running()?;
    let many = files.len() > 1;
    let mut failed = 0;
    for (i, f) in files.iter().enumerate() {
        let shown = f.display().to_string();
        // Keep the model loaded between files even with "unload after each use";
        // the last file unloads it.
        let defer = i + 1 < files.len();
        eprintln!("Transcribing {shown}…");
        // An app started just now may still be loading its model.
        let load_deadline = Instant::now() + Duration::from_secs(180);
        let reply = loop {
            match request("transcribe", json!({ "path": shown, "defer_unload": defer }), None) {
                Err(Fail::Other(e))
                    if e.starts_with("ASR model is still loading") && Instant::now() < load_deadline =>
                {
                    std::thread::sleep(Duration::from_millis(500));
                }
                other => break other,
            }
        };
        match reply {
            Ok(r) => {
                if o.json {
                    let mut r = r;
                    r["file"] = json!(shown);
                    println!("{r}");
                } else {
                    if many {
                        println!("== {shown}");
                    }
                    println!("{}", r["transcript"].as_str().unwrap_or("").trim());
                }
            }
            Err(Fail::Other(e)) if many => {
                eprintln!("taurscribe: {shown}: {e}");
                failed += 1;
            }
            Err(e) => return Err(e),
        }
    }
    if failed > 0 {
        return Err(Fail::Other(format!("{failed} of {} file(s) failed", files.len())));
    }
    Ok(())
}

fn tool_args(o: &Opts) -> Value {
    let mut a = json!({});
    if let Some(n) = o.limit {
        a["limit"] = json!(n);
    }
    if let Some(k) = &o.kind {
        a["kind"] = json!(k);
    }
    a
}

fn cmd_history(o: &Opts) -> Result<(), Fail> {
    o.check()?;
    let tool = if o.kind.as_deref() == Some("meeting") {
        "list_meetings"
    } else {
        "list_transcripts"
    };
    println!("{}", crate::access::mcp_server::run_tool(tool, &tool_args(o))?);
    Ok(())
}

fn cmd_search(o: &Opts) -> Result<(), Fail> {
    o.check()?;
    if o.pos.is_empty() {
        return Err(Fail::Usage("search needs at least one word".into()));
    }
    let mut a = tool_args(o);
    a["query"] = json!(o.pos.join(" "));
    println!("{}", crate::access::mcp_server::run_tool("search", &a)?);
    Ok(())
}

fn cmd_show(tool: &str, o: &Opts) -> Result<(), Fail> {
    o.check()?;
    let id: i64 = o
        .pos
        .first()
        .and_then(|s| s.trim_start_matches('#').parse().ok())
        .ok_or_else(|| Fail::Usage("give the id, e.g. `taurscribe show 42`".into()))?;
    println!("{}", crate::access::mcp_server::run_tool(tool, &json!({ "id": id }))?);
    Ok(())
}

pub(crate) mod cli_install;
pub use cli_install::{install, install_status, uninstall, InstallStatus};

/// Release builds on Windows are GUI-subsystem programs with no console, so
/// output would vanish. Attach to the terminal that started us instead.
fn attach_console() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn an_app_started_from_a_script_does_not_hold_its_output_open() {
        use windows::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};
        use windows::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
        super::keep_our_output_from_children();
        let mut flags = 0u32;
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE).unwrap();
            if GetHandleInformation(handle, &mut flags).is_ok() {
                assert_eq!(flags & HANDLE_FLAG_INHERIT.0, 0);
            }
        }
    }

    #[test]
    fn import_progress_lines_show_stage_and_rounded_percent() {
        use serde_json::json;
        assert_eq!(super::import_progress_line(&json!({"running":false,"stage":"x"})), None);
        assert_eq!(
            super::import_progress_line(&json!({"running":true,"stage":"Converting and joining recordings"}))
                .as_deref(),
            Some("Converting and joining recordings")
        );
        let line = super::import_progress_line(
            &json!({"running":true,"stage":"Transcribing audio — text appears as it is ready","preview":{"completed_ms":47_000,"total_ms":100_000}}),
        );
        assert_eq!(
            line.as_deref(),
            Some("Transcribing audio — text appears as it is ready — 40%")
        );
        let done = super::import_progress_line(
            &json!({"running":true,"stage":"Transcribing audio","preview":{"completed_ms":120_000,"total_ms":100_000}}),
        );
        assert_eq!(done.as_deref(), Some("Transcribing audio — 100%"));
    }

    use super::*;

    fn opts(a: &[&str]) -> Opts {
        Opts::parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn only_known_subcommands_run_the_cli() {
        for c in [
            "start",
            "stop",
            "toggle",
            "transcribe",
            "status",
            "benchmark",
            "history",
            "search",
            "show",
            "meeting",
            "import-meeting",
            "stop-meeting",
            "meeting-processing",
            "install-cli",
            "help",
            "--version",
        ] {
            assert!(is_cli_command(c), "{c}");
        }
        // Anything else (no args, macOS -psn_ args, stray paths) still opens the app.
        for c in ["", "-psn_0_12345", "/tmp/a.wav", "mcp", "Start"] {
            assert!(!is_cli_command(c), "{c}");
        }
    }

    #[test]
    fn parses_flags_and_positionals() {
        let o = opts(&["budget", "q3", "--limit", "5", "--kind", "meeting", "--json"]);
        assert_eq!(o.pos, ["budget", "q3"]);
        assert_eq!(o.limit, Some(5));
        assert_eq!(o.kind.as_deref(), Some("meeting"));
        assert!(o.json && !o.print && o.check().is_ok());
    }

    #[test]
    fn rejects_bad_flags() {
        assert!(opts(&["--limit", "x"]).check().is_err());
        assert!(opts(&["--kind", "podcast"]).check().is_err());
        assert!(opts(&["--help"]).check().is_err());
        assert!(opts(&["extra"]).check_bare().is_err());
        assert!(opts(&[]).check_bare().is_ok());
    }

    #[test]
    fn imports_more_than_100_recordings_recursively_without_duplicates() {
        let dir = std::env::temp_dir().join(format!("meeting-cli-test-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let nested = dir.join("nested");
        std::fs::create_dir(&nested).unwrap();
        for index in 0..105 {
            std::fs::write(nested.join(format!("{index}.flac")), b"fixture").unwrap();
        }
        std::fs::write(nested.join("notes.txt"), b"not audio").unwrap();
        let root = dir.to_string_lossy().into_owned();
        assert_eq!(meeting_files(&[root.clone(), root]).unwrap().len(), 105);
        std::fs::remove_dir_all(dir).unwrap();
        let o = opts(&[
            "--model",
            "granite-speech-5-nc",
            "--speakers",
            "2",
            "--cpu",
            "--json",
            "input.wav",
        ]);
        assert_eq!(o.model.as_deref(), Some("granite-speech-5-nc"));
        assert_eq!(o.speakers, Some(2));
        assert!(o.cpu && o.json);
    }

    #[test]
    fn double_dash_keeps_dash_names_as_files() {
        let o = opts(&["--", "--weird.wav", "-x.m4a"]);
        assert_eq!(o.pos, ["--weird.wav", "-x.m4a"]);
        assert!(o.check().is_ok());
    }
}
