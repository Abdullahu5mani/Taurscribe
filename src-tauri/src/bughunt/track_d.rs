#![allow(unused_imports, dead_code)]
//! Track D bughunt tests: local servers, CLI install, updater, IPC guards,
//! entitlements/capabilities, and newly discovered Track D bugs.
//!
//! Each test asserts the CORRECT expected behavior and therefore FAILS while
//! the corresponding bug is present.

use std::path::{Path, PathBuf};

/// Strip `#[cfg(test)]` tail so structural checks inspect only production code.
fn prod_source(src: &'static str) -> &'static str {
    src.find("#[cfg(test)]").map_or(src, |idx| &src[..idx])
}

/// Extract a slice between `start_marker` and `end_marker` (if found).
fn section<'a>(src: &'a str, start_marker: &str, end_marker: &str) -> &'a str {
    let start = src
        .find(start_marker)
        .unwrap_or_else(|| panic!("missing marker `{start_marker}`"));
    let rest = &src[start..];
    match rest.find(end_marker) {
        Some(end) => &rest[..end],
        None => rest,
    }
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "taurscribe-bughunt-{prefix}-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).expect("create unique temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Temporarily moves files out of the way and restores them on Drop.
struct FileStashGuard {
    moved: Vec<(PathBuf, PathBuf)>,
    stash_dir: PathBuf,
}

impl FileStashGuard {
    fn new(prefix: &str) -> Self {
        let stash_dir = std::env::temp_dir().join(format!(
            "taurscribe-stash-{prefix}-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&stash_dir).expect("create stash dir");
        Self {
            moved: Vec::new(),
            stash_dir,
        }
    }

    fn hide(&mut self, path: &Path) {
        if path.exists() {
            let name = format!(
                "f{}_{}",
                self.moved.len(),
                path.file_name().unwrap_or_default().to_string_lossy()
            );
            let dst = self.stash_dir.join(name);
            if std::fs::rename(path, &dst).is_ok() {
                self.moved.push((path.to_path_buf(), dst));
            }
        }
    }
}

impl Drop for FileStashGuard {
    fn drop(&mut self) {
        for (orig, stashed) in self.moved.drain(..).rev() {
            let _ = std::fs::rename(&stashed, &orig);
        }
        let _ = std::fs::remove_dir_all(&self.stash_dir);
    }
}

// ── D-01† (P2, Windows config) ──────────────────────────────────────────────

#[test]
fn d01_capabilities_default_excludes_overlay() {
    let raw = include_str!("../../capabilities/default.json");
    let cap: serde_json::Value = serde_json::from_str(raw).expect("valid default.json");
    let windows: Vec<&str> = cap["windows"]
        .as_array()
        .expect("windows array")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        !windows.contains(&"overlay") && windows == vec!["main"],
        "D-01: capabilities/default.json grants full main permissions to windows={windows:?}; expected [\"main\"] only"
    );
}

/// The overlay gets its own minimal capability, and it covers everything the
/// overlay page actually uses (read from its sources, so a new overlay API
/// call can't silently break it or quietly need main's permissions back).
#[test]
fn d01_overlay_capability_is_minimal_and_covers_the_overlay_page() {
    let raw = include_str!("../../capabilities/overlay.json");
    let cap: serde_json::Value = serde_json::from_str(raw).expect("valid overlay.json");
    let list = |key: &str| -> Vec<String> {
        cap[key]
            .as_array()
            .unwrap_or_else(|| panic!("{key} array"))
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    };
    assert_eq!(list("windows"), ["overlay"]);
    let permissions = list("permissions");
    assert_eq!(permissions, ["core:event:allow-listen", "core:event:allow-unlisten"]);
    for broad in [
        "core:default",
        "opener:",
        "store:",
        "autostart:",
        "dialog:",
        "core:window:",
        "core:event:allow-emit",
    ] {
        assert!(
            !permissions.iter().any(|p| p.starts_with(broad)),
            "overlay must not get {broad}"
        );
    }

    // The overlay page and the hooks it imports: only `listen` and the one
    // app command.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src");
    let mut uses_tauri = Vec::new();
    for file in ["OverlayApp.tsx", "dictation/useAudioWaveform.ts"] {
        let text = std::fs::read_to_string(root.join(file)).expect("overlay source");
        for line in text.lines().filter(|l| l.contains("@tauri-apps/")) {
            uses_tauri.push(line.trim().to_string());
        }
        for (at, _) in text.match_indices("invoke") {
            let call = &text[at..text.len().min(at + 80)];
            if let Some(name) = call.split('"').nth(1).filter(|_| call.contains("(\"")) {
                assert_eq!(
                    name, "get_overlay_state",
                    "{file} invokes {name}: give the overlay capability what it needs"
                );
            }
        }
    }
    for import in &uses_tauri {
        assert!(
            import == "import { listen } from \"@tauri-apps/api/event\";"
                || import == "import { invoke } from \"@tauri-apps/api/core\";",
            "overlay imports {import}: check overlay.json still covers it"
        );
    }
}

// ── D-02 (P1) ───────────────────────────────────────────────────────────────

#[test]
fn d02_type_text_requires_main_window_token_and_size_cap() {
    let src = prod_source(super::RECORDING_SOURCE);
    let body = section(src, "pub async fn type_text(", "\n#[tauri::command]");
    let has_window_guard = body.contains("WebviewWindow") && body.contains("\"main\"");
    let has_token_gate = body.contains("token") || body.contains("paste_token") || body.contains("dictation_token");
    let has_size_cap = body.contains("MAX_") || body.contains(".len() >");
    assert!(
        has_window_guard && has_token_gate && has_size_cap,
        "D-02: type_text is missing IPC restrictions (window_guard={has_window_guard}, token_gate={has_token_gate}, size_cap={has_size_cap})"
    );
}

/// Behaviour: the guard type_text runs refuses other windows and oversized
/// text without using up a grant, and needs a live grant from a finished
/// dictation; grants are one-time, expire, and a wrong token gets nothing.
#[test]
fn d02_behaviour_type_text_guard_and_one_time_paste_grants() {
    use crate::dictation::commands::recording::{
        mint_paste_grant_in, redeem_paste_grant_in, type_text_refusal, MAX_PASTE_GRANTS, PASTE_GRANT_TTL,
    };
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    let now = Instant::now();
    let mut grants = VecDeque::new();

    // No dictation finished: refused.
    assert!(type_text_refusal(true, false, || redeem_paste_grant_in(&mut grants, None, now)).is_some());

    let token = mint_paste_grant_in(&mut grants, now);
    // The overlay window, and oversized text, are refused before the grant is touched.
    assert!(type_text_refusal(false, false, || panic!("must not redeem for the overlay")).is_some());
    assert!(type_text_refusal(true, true, || panic!("must not redeem oversized text")).is_some());
    assert_eq!(grants.len(), 1);

    // A wrong token gets nothing; the right one works once.
    assert!(!redeem_paste_grant_in(&mut grants, Some("not-a-token"), now));
    assert!(type_text_refusal(true, false, || redeem_paste_grant_in(&mut grants, Some(&token), now)).is_none());
    assert!(
        !redeem_paste_grant_in(&mut grants, Some(&token), now),
        "a grant is one-time"
    );

    // Callers without a token use the oldest live grant, once each.
    mint_paste_grant_in(&mut grants, now);
    mint_paste_grant_in(&mut grants, now);
    assert!(redeem_paste_grant_in(&mut grants, None, now));
    assert!(redeem_paste_grant_in(&mut grants, None, now));
    assert!(!redeem_paste_grant_in(&mut grants, None, now));

    // Expired grants can't be used.
    let old = mint_paste_grant_in(&mut grants, now);
    let later = now + PASTE_GRANT_TTL + Duration::from_secs(1);
    assert!(!redeem_paste_grant_in(&mut grants, Some(&old), later));
    assert!(grants.is_empty(), "expired grants are dropped");

    // Bounded.
    for _ in 0..MAX_PASTE_GRANTS * 2 {
        mint_paste_grant_in(&mut grants, now);
    }
    assert_eq!(grants.len(), MAX_PASTE_GRANTS);
}

/// Behaviour: stop_recording hands the UI a token for a dictation with text,
/// and the outcome serializes it (absent otherwise, so older UIs see no change).
#[test]
fn d02_recording_outcome_carries_paste_token_only_when_set() {
    use crate::dictation::commands::recording::MAX_TYPE_TEXT_BYTES;
    let src = prod_source(super::RECORDING_SOURCE);
    let body = section(src, "pub async fn type_text(", "\n#[tauri::command]");
    assert!(body.contains("window.label() == \"main\"") && body.contains("text.len() > MAX_TYPE_TEXT_BYTES"));
    const { assert!(MAX_TYPE_TEXT_BYTES >= 64 * 1024, "a long dictation must still fit") };
    let stop = section(src, "pub async fn stop_recording(", "fn release_models_after_stop(");
    assert!(stop.contains("outcome.paste_token = Some(mint_paste_grant())"));
    let dictation_src = prod_source(include_str!("../meetings/meeting_dictation.rs"));
    assert!(
        section(
            dictation_src,
            "pub async fn stop_meeting_dictation(",
            "pub fn cancel_meeting_dictation("
        )
        .contains("mint_paste_grant()"),
        "meeting dictations paste through type_text too"
    );
}

// ── D-03 (P1) ───────────────────────────────────────────────────────────────

#[test]
fn d03_save_meeting_notes_rejects_disallowed_and_mismatched_extensions() {
    let _lock = crate::app::test_profile::app_db_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let conn = crate::meetings::commands::meetings::open_connection().expect("open test meetings db");
    let meeting_id = crate::meetings::commands::meetings::insert_meeting(
        &conn,
        &crate::meetings::commands::meetings::NewMeeting {
            title: "D03 Extension Audit",
            platform: "meet",
            app_name: "Chrome",
            transcript_raw: "sample transcript line",
            ..Default::default()
        },
    )
    .expect("insert test meeting");

    let tmp = TempDirGuard::new("d03");
    let cases = [
        ("evil.sh", crate::meetings::commands::meetings::NotesFormat::Markdown),
        ("evil.plist", crate::meetings::commands::meetings::NotesFormat::Markdown),
        ("no_extension", crate::meetings::commands::meetings::NotesFormat::Text),
        (
            "mismatched.json",
            crate::meetings::commands::meetings::NotesFormat::Markdown,
        ),
    ];

    let mut violations = Vec::new();
    for (filename, format) in cases {
        let target = tmp.path().join(filename);
        let res = tauri::async_runtime::block_on(crate::meetings::commands::meetings::save_meeting_notes(
            meeting_id,
            format,
            target.to_string_lossy().into_owned(),
        ));
        if res.is_ok() || target.exists() {
            violations.push(format!("{filename} (ok={}, exists={})", res.is_ok(), target.exists()));
        }
    }

    let _ = crate::meetings::commands::meetings::delete_meeting_internal(&conn, meeting_id);

    let notes_src = prod_source(include_str!("../meetings/commands/meetings/notes.rs"));
    let save_body = section(
        notes_src,
        "pub async fn save_meeting_notes(",
        "pub(crate) fn write_notes(",
    );
    let uses_spawn_blocking = save_body.contains("spawn_blocking");

    assert!(
        violations.is_empty() && uses_spawn_blocking,
        "D-03: save_meeting_notes allowed arbitrary/mismatched paths ({violations:?}) or ran blocking write without spawn_blocking (uses_spawn_blocking={uses_spawn_blocking})"
    );
}

/// Behaviour: the extension check accepts each format's own extensions (any
/// case) and nothing else; a matching path still saves the notes.
#[test]
fn d03_behaviour_notes_path_check_allows_only_the_formats_extension() {
    use crate::meetings::commands::meetings::check_notes_path;
    use crate::meetings::commands::meetings::NotesFormat::{Json, Markdown, Text};
    let ok = |p: &str, f| check_notes_path(Path::new(p), f).is_ok();
    assert!(ok("/tmp/a.md", Markdown) && ok("/tmp/a.MARKDOWN", Markdown) && ok("/tmp/a.txt", Text));
    assert!(ok("/tmp/a.Json", Json));
    for (p, f) in [
        ("/tmp/a.txt", Markdown),
        ("/tmp/a.md", Json),
        ("/tmp/.zshenv", Text),
        ("/tmp/run.command", Markdown),
        ("/tmp/a.md.sh", Markdown),
        ("/tmp/LaunchAgent.plist", Json),
        ("/tmp/noext", Markdown),
    ] {
        assert!(!ok(p, f), "{p} must be refused");
    }

    let _lock = crate::app::test_profile::app_db_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let conn = crate::meetings::commands::meetings::open_connection().expect("open test meetings db");
    let meeting_id = crate::meetings::commands::meetings::insert_meeting(
        &conn,
        &crate::meetings::commands::meetings::NewMeeting {
            title: "D03 Allowed Save",
            platform: "meet",
            app_name: "Chrome",
            transcript_raw: "sample transcript line",
            ..Default::default()
        },
    )
    .expect("insert test meeting");
    let tmp = TempDirGuard::new("d03ok");
    let target = tmp.path().join("notes.md");
    let res = tauri::async_runtime::block_on(crate::meetings::commands::meetings::save_meeting_notes(
        meeting_id,
        Markdown,
        target.to_string_lossy().into_owned(),
    ));
    let _ = crate::meetings::commands::meetings::delete_meeting_internal(&conn, meeting_id);
    assert!(res.is_ok(), "{res:?}");
    assert!(std::fs::read_to_string(&target)
        .unwrap()
        .starts_with("# D03 Allowed Save"));
}

// ── D-04 (P1) ───────────────────────────────────────────────────────────────

#[test]
fn d04_updater_exit_cleanup_request_restart_and_spawn_blocking() {
    let updater_src = prod_source(include_str!("../app/updater.rs"));
    let lib_src = include_str!("../lib.rs");

    let install_cmd_async = updater_src.contains("pub async fn install_update(");
    let install_body = section(updater_src, "pub fn install_and_restart(", "pub fn start(");
    let uses_request_restart = updater_src.contains("request_restart()") && !install_body.contains("app.restart()");
    let offloads_install = updater_src.contains("spawn_blocking");

    let updater_plugin_line = section(
        lib_src,
        "tauri_plugin_updater::Builder::new()",
        ".plugin(tauri_plugin_store",
    );
    let runs_windows_exit_cleanup =
        updater_plugin_line.contains("on_before_exit") || updater_src.contains("release_outside_resources()");

    assert!(
        install_cmd_async && uses_request_restart && offloads_install && runs_windows_exit_cleanup,
        "D-04: updater bypasses exit cleanup / blocks main+Tokio threads (install_cmd_async={install_cmd_async}, uses_request_restart={uses_request_restart}, offloads_install={offloads_install}, runs_windows_exit_cleanup={runs_windows_exit_cleanup})"
    );
}

/// Stricter shape check (an install needs a real updater and app, so no
/// behaviour test is possible here): the updater's Windows pre-exit hook runs
/// the same cleanup as RunEvent::Exit, nothing restarts with `restart()`, and
/// every `install(` call in async code is inside `spawn_blocking`.
#[test]
fn d04_updater_install_hook_runs_app_exit_cleanup_and_never_blocks_async_workers() {
    let updater_src = prod_source(include_str!("../app/updater.rs"));
    let builder = section(updater_src, "fn updater(", "pub async fn check_and_fetch(");
    let hook = &builder[builder.find("on_before_exit(").expect("pre-exit hook set")..];
    assert!(hook.contains("crate::release_outside_resources()") && hook.contains("crate::cleanup_before_exit("));
    assert!(
        !updater_src.contains(".restart()"),
        "restart() skips RunEvent::Exit on the main thread"
    );
    // Swapping a running Mac app silences its microphone: only the restart and
    // the exit handler may install.
    {
        let (start, end) = ("async fn check_inner(", "pub fn install_and_restart(");
        assert!(
            !section(updater_src, start, end).contains(".install("),
            "installed while running"
        );
        assert_eq!(updater_src.matches(".install(&bytes)").count(), 2);
        let exit = section(include_str!("../lib.rs"), "tauri::RunEvent::Exit =>", "_ => {}");
        assert!(exit.contains("app::updater::install_on_exit()"));
        let body = section(updater_src, start, end);
        for (at, _) in body.match_indices(".install(&bytes)") {
            let before = &body[..at];
            let opened = before.rfind("spawn_blocking(").expect("install inside spawn_blocking");
            assert!(
                !before[opened..].contains(".await"),
                "{start}: install must run inside the blocking closure"
            );
        }
    }
    let cmd = section(updater_src, "pub async fn install_update(", "#[cfg(test)]");
    assert!(cmd.contains("spawn_blocking(move || install_and_restart(&app))"));
}

// ── D-05 (P1, Rust PENDING concurrency race; UI tested live in track_d.test.tsx) ──

#[test]
fn d05_updater_claims_pending_exclusively_before_install() {
    let updater_src = prod_source(include_str!("../app/updater.rs"));
    let restart_body = section(updater_src, "pub fn install_and_restart(", "pub fn start(");
    let idle_body = section(updater_src, "pub fn install_on_exit(", "#[tauri::command]");

    let restart_keeps_pending_ref = restart_body.contains("pending.as_ref()");
    let idle_keeps_pending_ref = idle_body.contains("pending.as_ref()");
    let has_installing_guard = updater_src.contains("INSTALLING");

    assert!(
        (!restart_keeps_pending_ref && !idle_keeps_pending_ref) || has_installing_guard,
        "D-05: install_and_restart and install_on_exit both borrow PENDING via as_ref() without an exclusive take() or INSTALLING guard (restart_as_ref={restart_keeps_pending_ref}, idle_as_ref={idle_keeps_pending_ref}, installing_guard={has_installing_guard})"
    );
}

/// Behaviour: the install claim is exclusive (of many threads racing, exactly
/// one gets it), and dropping it, also by a panic, frees it.
#[test]
fn d05_behaviour_install_claim_is_exclusive_and_released_on_drop_or_panic() {
    use crate::app::updater::InstallClaim;
    use std::sync::{Arc, Barrier};

    let start = Arc::new(Barrier::new(8));
    let release = Arc::new(Barrier::new(8));
    let winners: usize = (0..8)
        .map(|_| {
            let (start, release) = (start.clone(), release.clone());
            std::thread::spawn(move || {
                start.wait();
                let claim = InstallClaim::try_acquire();
                let won = claim.is_some() as usize;
                release.wait(); // everyone tried while the winner still holds it
                drop(claim);
                won
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|h| h.join().unwrap())
        .sum();
    assert_eq!(winners, 1, "exactly one caller may install a download");

    let unwound = std::panic::catch_unwind(|| {
        let _claim = InstallClaim::try_acquire().expect("free after the race");
        panic!("install panicked");
    });
    assert!(unwound.is_err());
    assert!(
        InstallClaim::try_acquire().is_some(),
        "a panicking install must not wedge later installs"
    );
}

// ── D-06 (P1) ───────────────────────────────────────────────────────────────

#[test]
fn d06_updater_busy_reason_guards_file_jobs_meeting_queue_and_storage_moves() {
    // Live verification of the queue blind spot: enqueuing a recorded meeting makes
    // meeting_job::idle() false while IMPORT_STATUS does not report running == true.
    let queued = crate::meetings::meeting_job::QueuedMeetingJob::enqueue();
    let queue_not_idle = !crate::meetings::meeting_job::idle();
    drop(queued);
    assert!(queue_not_idle, "QueuedMeetingJob should mark meeting_job non-idle");

    let updater_src = prod_source(include_str!("../app/updater.rs"));
    let busy_body = section(updater_src, "pub fn busy_reason(", "fn auto_install_enabled(");

    let checks_file_job = busy_body.contains("file_job_active()");
    let checks_meeting_queue =
        busy_body.contains("meeting_job::idle()") || busy_body.contains("recorded_jobs_waiting()");
    let checks_storage_move = busy_body.contains("move_in_progress()");

    assert!(
        checks_file_job && checks_meeting_queue && checks_storage_move,
        "D-06: updater::busy_reason misses active work (file_job_active={checks_file_job}, meeting_queue={checks_meeting_queue}, move_in_progress={checks_storage_move})"
    );
}

/// Behaviour: each kind of active work blocks an install with its own
/// message (a storage move is named as such, not as a transcription), and
/// nothing running means no reason.
#[test]
fn d06_behaviour_busy_message_covers_every_kind_of_work() {
    use crate::app::updater::{busy_message, BusyWork};
    assert_eq!(busy_message(BusyWork::default()), None);
    let only = |f: fn(&mut BusyWork)| {
        let mut w = BusyWork::default();
        f(&mut w);
        busy_message(w)
    };
    assert_eq!(only(|w| w.recording = true), Some("Taurscribe is recording"));
    assert_eq!(
        only(|w| w.transcribing_recording = true),
        Some("A recording is still being transcribed")
    );
    assert_eq!(
        only(|w| w.transcribing_file = true),
        Some("A file is being transcribed")
    );
    assert_eq!(only(|w| w.meeting_work = true), Some("A meeting is still processing"));
    // A move holds the recording transition too; it must still say "moving".
    let moving = BusyWork {
        moving_storage: true,
        transcribing_recording: true,
        ..Default::default()
    };
    assert_eq!(busy_message(moving), Some("Taurscribe is moving its data folder"));
}

// ── D-07† (P1, Windows) ─────────────────────────────────────────────────────

#[test]
fn d07_windows_cli_install_uses_isolated_bin_shim_and_guards_path_chars() {
    let src = prod_source(include_str!("../access/cli/cli_install.rs"));
    let install_body = section(src, "pub fn install()", "pub fn uninstall()");
    let win_body = section(install_body, "#[cfg(windows)]", "#[cfg(not(any(");

    let uses_shim = win_body.contains(".cmd") || win_body.contains("bin");
    // The guard may be inline or in `check_path_entry`, which the Windows
    // block must then call (and which must refuse both ';' and '%').
    let helper_guards = src.find("fn check_path_entry(").is_some_and(|at| {
        let helper = section(&src[at..], "fn check_path_entry(", "\n}\n");
        helper.contains("';'") && helper.contains("'%'")
    });
    let guards_special_chars = win_body.contains("';'")
        || win_body.contains("'%'")
        || win_body.contains("\";\"")
        || (helper_guards && win_body.contains("check_path_entry("));

    assert!(
        uses_shim && guards_special_chars,
        "D-07: Windows cli_install adds exe.parent() (with uninstall.exe and DLLs) directly to PATH without a bin/.cmd shim or ';'/'%' validation (uses_shim={uses_shim}, guards_special_chars={guards_special_chars})"
    );
}

/// Behaviour (pure Windows PATH logic, runs everywhere): only the shim
/// folder goes on PATH, the old app-folder entry is taken off, other entries
/// (with %VARS%) are kept exactly, quoted / trailing-slash entries match, and
/// ';' '%' '"' are refused.
#[test]
fn d07_behaviour_windows_path_update_uses_shim_folder_and_guards_special_chars() {
    use crate::access::cli::cli_install::{
        check_path_entry, same_dir, updated_path, windows_shim_text, SHIM_DIR, SHIM_NAME,
    };
    let app = r"C:\Users\a\AppData\Local\Taurscribe";
    let bin = format!(r"{app}\{SHIM_DIR}");
    assert_eq!(SHIM_NAME, "taurscribe.cmd");

    let current = format!(r"%USERPROFILE%\bin;C:\Tools;{app}\;");
    let updated = updated_path(&current, Some(&bin), &[app]).expect("changes");
    assert_eq!(updated, format!(r"%USERPROFILE%\bin;C:\Tools;{bin}"));
    assert_eq!(
        updated_path(&updated, Some(&bin), &[app]),
        None,
        "already installed: unchanged"
    );
    let removed = updated_path(&updated, None, &[&bin, app]).expect("uninstall changes it");
    assert_eq!(removed, r"%USERPROFILE%\bin;C:\Tools");
    assert_eq!(updated_path(r"C:\Tools", None, &[&bin, app]), None, "nothing to remove");

    assert!(same_dir(&format!("\"{bin}\\\""), &bin));
    assert!(same_dir(&format!("  {}  ", bin.to_uppercase()), &bin));
    assert!(!same_dir(r"C:\Users\a\AppData\Local\Taurscribe2", app));

    assert!(check_path_entry(&bin).is_ok());
    for bad in [r"C:\a;b\Taurscribe", r"C:\%TEMP%\Taurscribe", "C:\\a\"b"] {
        assert!(check_path_entry(bad).is_err(), "{bad}");
    }

    assert_eq!(
        windows_shim_text("Taurscribe.exe"),
        "@\"%~dp0..\\Taurscribe.exe\" %*\r\n"
    );
}

// ── D-08 (P1) ───────────────────────────────────────────────────────────────

#[test]
fn d08_cli_install_and_launch_use_absolute_paths_sfn_and_symlink_guard() {
    let install_src = prod_source(include_str!("../access/cli/cli_install.rs"));
    let cli_src = prod_source(include_str!("../access/cli.rs"));

    let abs_osascript = !install_src.contains("Command::new(\"osascript\")");
    let abs_open = !cli_src.contains("Command::new(\"open\")");
    let uses_sfn = !install_src.contains("ln -sf ");
    let checks_symlink = install_src.contains("symlink_metadata") || install_src.contains("is_symlink()");
    let guards_newlines =
        install_src.contains("'\\n'") || install_src.contains("'\\r'") || install_src.contains("is_control()");

    assert!(
        abs_osascript && abs_open && uses_sfn && checks_symlink && guards_newlines,
        "D-08: cli_install/cli PATH hijack, ln -sf, regular-file overwrite, or control-char bug (abs_osascript={abs_osascript}, abs_open={abs_open}, uses_sfn={uses_sfn}, checks_symlink={checks_symlink}, guards_newlines={guards_newlines})"
    );
}

/// Behaviour (Unix): the link-slot check replaces only symlinks (including a
/// symlink to a folder) and refuses a real file or folder; a path with a
/// control character is refused; sh_quote round-trips through /bin/sh.
#[cfg(unix)]
#[test]
fn d08_behaviour_link_slot_control_chars_and_shell_quoting() {
    use crate::access::cli::cli_install::{check_link_slot, refuse_control_chars, sh_quote};
    let tmp = TempDirGuard::new("d08");
    let dir = tmp.path();
    assert!(check_link_slot(&dir.join("absent")).is_ok());
    std::fs::write(dir.join("target"), b"x").unwrap();
    std::os::unix::fs::symlink(dir.join("target"), dir.join("link")).unwrap();
    assert!(check_link_slot(&dir.join("link")).is_ok(), "a symlink is replaced");
    std::fs::create_dir(dir.join("folder")).unwrap();
    std::os::unix::fs::symlink(dir.join("folder"), dir.join("link-to-folder")).unwrap();
    assert!(
        check_link_slot(&dir.join("link-to-folder")).is_ok(),
        "a link to a folder is replaced, not entered"
    );
    std::fs::write(dir.join("regular"), b"#!/bin/sh\n").unwrap();
    assert!(
        check_link_slot(&dir.join("regular")).is_err(),
        "a real file is never overwritten"
    );
    assert!(
        check_link_slot(&dir.join("folder")).is_err(),
        "a real folder is refused"
    );

    assert!(refuse_control_chars("/Applications/Taurscribe.app/Contents/MacOS/taurscribe").is_ok());
    for bad in ["/Apps/a\nb", "/Apps/a\rb", "/Apps/a\0b", "/Apps/a\tb"] {
        assert!(refuse_control_chars(bad).is_err(), "{bad:?}");
    }

    for raw in [
        "/Applications/Taurscribe.app",
        "/tmp/it's here",
        "/tmp/$(touch nope)`x` \"q\" \\ ;&|",
    ] {
        let quoted = sh_quote(raw);
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf %s {quoted}"))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            raw,
            "sh_quote must round-trip {raw:?}"
        );
    }
}

// ── D-09 (P2) ───────────────────────────────────────────────────────────────

#[test]
fn d09_updater_endpoint_env_override_requires_debug_assertions() {
    let updater_src = prod_source(include_str!("../app/updater.rs"));
    let fn_body = section(updater_src, "fn updater(", "pub async fn check_and_fetch(");

    assert!(
        fn_body.contains("debug_assertions"),
        "D-09: updater() honors TAURSCRIBE_UPDATE_ENDPOINT in release builds without a debug_assertions gate"
    );
}

/// Behaviour: the endpoint override is ignored in release builds and used in
/// debug ones.
#[test]
fn d09_behaviour_endpoint_override_only_in_debug_builds() {
    use crate::app::updater::endpoint_override;
    let url = Some("http://127.0.0.1:9/latest.json".to_string());
    assert_eq!(
        endpoint_override(false, url.clone()),
        None,
        "release builds must ignore the variable"
    );
    assert_eq!(endpoint_override(true, url.clone()), url);
    assert_eq!(endpoint_override(true, None), None);
    assert_eq!(endpoint_override(true, Some("  ".into())), None);
}

// ── D-10† (P2, Linux/Windows) ───────────────────────────────────────────────

#[test]
fn d10_updater_handles_target_not_found_and_gates_linux_and_portable() {
    let updater_src = prod_source(include_str!("../app/updater.rs"));
    let check_body = section(updater_src, "async fn check_inner(", "pub fn install_and_restart(");
    let start_body = section(updater_src, "pub fn start(", "pub fn install_on_exit(");

    let handles_target_not_found = check_body.contains("TargetNotFound");
    let gates_linux = start_body.contains("target_os = \"linux\"")
        || start_body.contains("target_os = \"macos\"")
        || updater_src.contains("updates_supported");
    let gates_portable = updater_src.contains("uninstall.exe") || updater_src.contains("portable");

    assert!(
        handles_target_not_found && gates_linux && gates_portable,
        "D-10: updater lacks Linux/portable gating or TargetNotFound handling (handles_target_not_found={handles_target_not_found}, gates_linux={gates_linux}, gates_portable={gates_portable})"
    );
}

/// Behaviour: updates run on macOS and installed Windows copies only; a
/// Windows folder without `uninstall.exe` (portable zip) is not updated.
#[test]
fn d10_behaviour_updates_supported_only_where_an_update_can_install() {
    use crate::app::updater::{is_portable_windows_install, updates_supported_for};
    let installed = TempDirGuard::new("d10-installed");
    std::fs::write(installed.path().join("uninstall.exe"), b"MZ").unwrap();
    let portable = TempDirGuard::new("d10-portable");
    std::fs::write(portable.path().join("taurscribe.exe"), b"MZ").unwrap();
    // A folder named uninstall.exe isn't the uninstaller.
    let odd = TempDirGuard::new("d10-odd");
    std::fs::create_dir(odd.path().join("uninstall.exe")).unwrap();

    assert!(!is_portable_windows_install(installed.path()));
    assert!(is_portable_windows_install(portable.path()));
    assert!(is_portable_windows_install(odd.path()));
    assert!(updates_supported_for("windows", Some(installed.path())));
    assert!(!updates_supported_for("windows", Some(portable.path())));
    assert!(!updates_supported_for("windows", None));
    assert!(updates_supported_for("macos", None));
    assert!(!updates_supported_for("linux", Some(installed.path())));
}

// ── D-11 (P2) ───────────────────────────────────────────────────────────────

#[test]
fn d11_updater_releases_pending_guards_running_and_uses_indeterminate_progress() {
    let updater_src = prod_source(include_str!("../app/updater.rs"));
    let check_body = section(updater_src, "async fn check_inner(", "pub fn install_and_restart(");
    let idle_body = section(updater_src, "pub fn install_on_exit(", "#[tauri::command]");

    let has_running_drop_guard = updater_src.contains("impl Drop for");
    let initial_percent_indeterminate = !check_body.contains("percent: Some(0)");
    let restart_body = section(updater_src, "pub fn install_and_restart(", "pub fn start(");
    let clears_pending_after_restart = restart_body.contains(".take()");
    let clears_pending_after_exit_install = idle_body.contains(".take()") || idle_body.contains("= None");

    assert!(
        has_running_drop_guard
            && initial_percent_indeterminate
            && clears_pending_after_restart
            && clears_pending_after_exit_install,
        "D-11: updater pins PENDING RAM, lacks RUNNING Drop guard, or sticks at 0% (running_drop={has_running_drop_guard}, indeterminate_percent={initial_percent_indeterminate}, skips_pending_installed={clears_pending_after_restart}, clears_pending_idle={clears_pending_after_exit_install})"
    );
}

/// Behaviour: a check that panics frees the "check running" flag, so later
/// checks still run; a second check while one runs is refused.
#[test]
fn d11_behaviour_check_running_flag_is_released_on_panic() {
    use crate::app::updater::CheckRunning;
    let unwound = std::panic::catch_unwind(|| {
        let _running = CheckRunning::try_start().expect("no check running");
        assert!(CheckRunning::try_start().is_none(), "one check at a time");
        panic!("check panicked");
    });
    assert!(unwound.is_err());
    assert!(
        CheckRunning::try_start().is_some(),
        "a panicked check must not wedge update checks"
    );
}

// ── D-12 (P2) ───────────────────────────────────────────────────────────────

#[test]
fn d12_cli_server_offloads_abandon_unload_and_allows_stop_when_ui_busy() {
    let src = prod_source(include_str!("../access/cli_server.rs"));
    let abandon_body = section(src, "async fn abandon(", "fn engine_name(");
    let dictate_body = section(src, "\"dictate\" => {", "\"transcribe\" => {");

    let offloads_unload = abandon_body.contains("spawn_blocking");
    // In current buggy code, `if !ui_ready(` runs unconditionally BEFORE reading `action`
    // and checking whether action == "stop".
    let ui_ready_pos = dictate_body.find("ui_ready(");
    let action_pos = dictate_body.find("let action");
    let stop_bypasses_ui_busy = match (ui_ready_pos, action_pos) {
        (Some(u), Some(a)) => a < u,
        (None, Some(_)) => true,
        _ => false,
    };

    assert!(
        offloads_unload && stop_bypasses_ui_busy,
        "D-12: cli_server runs abandon unload on Tokio worker or blocks 'stop' during UI_BUSY (offloads_unload={offloads_unload}, stop_bypasses_ui_busy={stop_bypasses_ui_busy})"
    );
}

/// Behaviour: `dictate stop` / `toggle` that ends a recording goes through
/// while the UI is busy finishing the previous dictation; starting one doesn't;
/// nothing goes through before the UI listens or mid start/stop.
#[test]
fn d12_behaviour_dictate_stop_allowed_while_ui_busy() {
    use crate::access::cli_server::dictate_allowed;
    assert!(
        dictate_allowed(true, true, true, false),
        "stop while the UI finishes dictation #1"
    );
    assert!(
        !dictate_allowed(false, true, true, false),
        "a new start waits for the UI"
    );
    assert!(dictate_allowed(false, true, false, false));
    for ends in [true, false] {
        assert!(!dictate_allowed(ends, false, false, false), "UI not listening yet");
        assert!(!dictate_allowed(ends, true, false, true), "a start/stop is half done");
    }
}

// ── D-13 (P2) ───────────────────────────────────────────────────────────────

#[test]
fn d13_mcp_get_live_meeting_works_without_database() {
    let _lock = crate::app::test_profile::app_db_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = crate::library::storage::app_data_root().expect("test app_data_root");
    let mut stash = FileStashGuard::new("d13");
    for name in [
        "transcript_history.db",
        "transcript_history.db-wal",
        "transcript_history.db-shm",
    ] {
        stash.hide(&root.join(name));
    }
    if let Some(ep) = crate::access::cli_server::endpoint_path() {
        stash.hide(&ep);
    }

    let res = crate::access::mcp_server::run_tool("get_live_meeting", &serde_json::json!({}));
    assert!(
        res.is_ok(),
        "D-13: get_live_meeting should not fail when transcript_history.db does not exist yet; got {res:?}"
    );
}

#[test]
fn d13_mcp_bounded_stdin_and_snippet_empty_fast_path() {
    let src = prod_source(include_str!("../access/mcp_server.rs"));
    let run_body = section(src, "pub fn run()", "fn handle(");
    let handle_body = section(src, "fn handle(", "fn ok(");
    let snippet_body = section(src, "fn snippet(", "fn search(");

    let bounded_stdin = !run_body.contains("stdin.lock().lines()");
    let live_before_db = handle_body.contains("\"get_live_meeting\"");
    let snippet_fast_path = snippet_body.contains("word.is_empty()");

    assert!(
        bounded_stdin && live_before_db && snippet_fast_path,
        "D-13: mcp_server stdin/dispatch/snippet issues (bounded_stdin={bounded_stdin}, live_before_db={live_before_db}, snippet_fast_path={snippet_fast_path})"
    );
}

/// Behaviour: the bounded reader returns normal lines, drops an oversized
/// line without keeping it, carries on with the next line, and reports EOF
/// (including a last line with no newline).
#[test]
fn d13_behaviour_bounded_stdin_lines_and_snippet_fast_path() {
    use crate::access::mcp_server::{read_bounded_line, snippet, LineRead};
    let huge = "x".repeat(5000);
    let input = format!("{{\"a\":1}}\n{huge}\n\nlast");
    let mut reader = std::io::BufReader::with_capacity(64, input.as_bytes());
    let mut buf = Vec::new();
    let mut seen = Vec::new();
    loop {
        let got = read_bounded_line(&mut reader, &mut buf, 1024).unwrap();
        if got == LineRead::Eof {
            break;
        }
        assert!(buf.len() <= 1024, "never keeps more than the limit");
        seen.push((got, String::from_utf8_lossy(&buf).into_owned()));
    }
    assert_eq!(
        seen,
        vec![
            (LineRead::Line, "{\"a\":1}".to_string()),
            (LineRead::TooLong, String::new()),
            (LineRead::Line, String::new()),
            (LineRead::Line, "last".to_string()),
        ]
    );

    // Empty-word snippet: the first 100 characters, … when there is more,
    // newlines flattened, non-ASCII kept whole.
    let text = format!("é\n{}", "a".repeat(10_000_000));
    let s = snippet(&text, "");
    assert_eq!(s.chars().count(), 101);
    assert!(s.starts_with("é a") && s.ends_with('…'));
    assert_eq!(snippet("short\ntext", ""), "short text");
    // A real word still centres on the match.
    assert!(snippet(&format!("{}needle{}", "b".repeat(300), "c".repeat(300)), "NEEDLE").contains("needle"));
}

// ── D-14 (P2) ───────────────────────────────────────────────────────────────

#[test]
fn d14_control_server_offloads_blocking_scan_and_feed_meeting() {
    let src = prod_source(include_str!("../access/control_server.rs"));
    let scan_body = section(src, "async fn scan_handler(", "async fn meetings_handler(");
    let feed_body = section(
        src,
        "async fn feed_meeting_handler(",
        "async fn cycle_turn_snippet_handler(",
    );

    let scan_offloaded = scan_body.contains("spawn_blocking");
    let feed_offloaded = feed_body.contains("spawn_blocking");

    assert!(
        scan_offloaded && feed_offloaded,
        "D-14: control_server executes blocking work directly on Tokio workers (scan_offloaded={scan_offloaded}, feed_offloaded={feed_offloaded})"
    );
}

// ── D-15 (P2) ───────────────────────────────────────────────────────────────

#[test]
fn d15_macos_release_entitlements_omits_disable_library_validation() {
    let conf: serde_json::Value =
        serde_json::from_str(include_str!("../../tauri.conf.json")).expect("valid tauri.conf.json");
    let configured_plist = conf["bundle"]["macOS"]["entitlements"].as_str().unwrap_or_default();
    let plist = include_str!("../../Entitlements.plist");
    let release_yml = include_str!("../../../.github/workflows/release.yml");

    let plist_disables_validation = plist.contains("com.apple.security.cs.disable-library-validation");
    let release_overrides_entitlements =
        release_yml.contains("Entitlements.release.plist") || release_yml.contains("disable-library-validation");

    assert!(
        configured_plist != "Entitlements.plist" || !plist_disables_validation || release_overrides_entitlements,
        "D-15: signed/notarized macOS release builds inherit Entitlements.plist with com.apple.security.cs.disable-library-validation = true"
    );
}

// ── NEW BUG D-N3 (P1/P2): UTF-8 byte-index panic in mcp_server.rs ───────────

#[test]
fn dn3_mcp_server_does_not_panic_on_non_ascii_timestamps() {
    let _lock = crate::app::test_profile::app_db_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let conn = crate::meetings::commands::meetings::open_connection().expect("open test meetings db");

    // "2026年09月22日 10:00":
    //   bytes 0..4="2026", 4..7="年", 7..9="09", 9..12="月" (byte 10 mid-char!),
    //   12..14="22", 14..17="日" (byte 16 mid-char!), 17..23=" 10:00".
    let meeting_id = crate::meetings::commands::meetings::insert_meeting(
        &conn,
        &crate::meetings::commands::meetings::NewMeeting {
            title: "DN3 Non-ASCII Timestamp",
            platform: "meet",
            app_name: "Chrome",
            transcript_raw: "utf8 timestamp check",
            ..Default::default()
        },
    )
    .expect("insert meeting");
    conn.execute(
        "UPDATE meetings SET created_at = '2026年09月22日 10:00' WHERE id = ?1",
        rusqlite::params![meeting_id],
    )
    .expect("set non-ascii created_at");

    let person_id = format!("bughunt_dn3_{:016x}", rand::random::<u64>());
    conn.execute(
        "INSERT INTO speaker_vault (id, name, created_at, last_seen) VALUES (?1, 'DN3 Person', '2026-09-22', '2026年09月22日')",
        rusqlite::params![&person_id],
    )
    .expect("insert non-ascii last_seen speaker");

    let meetings_outcome =
        std::panic::catch_unwind(|| crate::access::mcp_server::run_tool("list_meetings", &serde_json::json!({})));
    let people_outcome =
        std::panic::catch_unwind(|| crate::access::mcp_server::run_tool("list_people", &serde_json::json!({})));

    // Always clean up rows before asserting so the shared test DB stays pristine.
    let _ = conn.execute("DELETE FROM speaker_vault WHERE id = ?1", rusqlite::params![&person_id]);
    let _ = crate::meetings::commands::meetings::delete_meeting_internal(&conn, meeting_id);

    assert!(
        matches!(meetings_outcome, Ok(Ok(_))) && matches!(people_outcome, Ok(Ok(_))),
        "D-N3: mcp_server panicked on non-ASCII UTF-8 timestamps (list_meetings_ok={}, list_people_ok={})",
        meetings_outcome.is_ok(),
        people_outcome.is_ok()
    );
}

/// Behaviour: the char-safe prefix every timestamp now goes through.
#[test]
fn dn3_behaviour_prefix_chars_cuts_on_character_boundaries() {
    use crate::access::mcp_server::prefix_chars;
    assert_eq!(prefix_chars("2026-09-22 10:00:00", 16), "2026-09-22 10:00");
    // 17 characters; byte 16 falls inside 日 and byte 10 inside 月.
    assert_eq!(prefix_chars("2026年09月22日 10:00", 16), "2026年09月22日 10:0");
    assert_eq!(prefix_chars("2026年09月22日", 10), "2026年09月22");
    assert_eq!(prefix_chars("2026年09月22日 10:00", 7), "2026年09");
    assert_eq!(prefix_chars("", 16), "");
    assert_eq!(prefix_chars("short", 16), "short");
}

// ── NEW BUG D-N4 (P2): cli::meeting_files scrambles explicit --combine order ─

#[test]
fn dn4_cli_meeting_files_preserves_explicit_combine_argument_order() {
    let src = prod_source(include_str!("../access/cli.rs"));
    let body = section(src, "fn meeting_files(", "struct ImportProgress");

    assert!(
        !body.contains("files.sort();"),
        "D-N4: cli::meeting_files unconditionally runs `files.sort()`, scrambling explicit CLI argument order for `import-meeting <files>... --combine`"
    );
}

/// Behaviour: explicit files keep the order typed (part_9 before part_10),
/// a folder adds its recordings sorted, and a file named twice (or also found
/// in a folder) appears once, at its first place.
#[test]
fn dn4_behaviour_meeting_files_keeps_argument_order_and_dedups() {
    let tmp = TempDirGuard::new("dn4");
    let dir = tmp.path();
    for name in ["part_9.wav", "part_10.wav", "opening.wav", "notes.txt"] {
        std::fs::write(dir.join(name), b"").unwrap();
    }
    let folder = dir.join("folder");
    std::fs::create_dir(&folder).unwrap();
    for name in ["b.wav", "a.wav"] {
        std::fs::write(folder.join(name), b"").unwrap();
    }
    let arg = |p: &Path| p.to_string_lossy().into_owned();
    let got = crate::access::cli::meeting_files(&[
        arg(&dir.join("part_9.wav")),
        arg(&dir.join("part_10.wav")),
        arg(&folder),
        arg(&dir.join("opening.wav")),
        arg(&dir.join("part_9.wav")),
        arg(&folder.join("a.wav")),
    ])
    .unwrap();
    let names: Vec<String> = got
        .iter()
        .map(|p| {
            p.strip_prefix(std::path::absolute(dir).unwrap())
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert_eq!(
        names,
        [
            "part_9.wav",
            "part_10.wav",
            "folder/a.wav",
            "folder/b.wav",
            "opening.wav"
        ]
    );
}
