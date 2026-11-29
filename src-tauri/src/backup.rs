//! Backing up the whole app to one file, and restoring it.
//!
//! A backup (`.taurscribe`) is a zip holding:
//! - `manifest.json`: when, from which computer, and what's inside;
//! - `data/transcript_history.db`: a consistent snapshot of the database
//!   (meetings, transcripts, notes, dictations, and optionally speaker
//!   profiles), with each row's computer filled in so it still says where it
//!   was made after it moves;
//! - `settings/settings.json`: the app's settings;
//! - `recordings/…`: the meetings folder's audio and speaker clips, if chosen.
//!
//! Models aren't included (they download again), and neither is anything that
//! belongs to one computer: its id, storage folders or sync folder.
//!
//! Restoring either adds what's missing here (meetings by their session id,
//! dictations by their sync id or text and time, speakers by name), or
//! replaces this computer's data and settings with the backup's. Replacing
//! first saves a backup of the current data and settings, and swaps the files
//! in when the app restarts, before anything has the database open.
use crate::error::{AppError, AppResult};
use rusqlite::{params_from_iter, types::Value, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use tauri::{AppHandle, Emitter, Manager};

/// Bumped only for changes an older app couldn't read.
const FORMAT: u32 = 1;
const MANIFEST: &str = "manifest.json";
const DB_ENTRY: &str = "data/transcript_history.db";
const SETTINGS_ENTRY: &str = "settings/settings.json";
const RECORDINGS: &str = "recordings/";
pub const EXTENSION: &str = "taurscribe";

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Manifest {
    pub format: u32,
    pub app_version: String,
    pub created_at: String,
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    /// The meetings folder on the computer that made it, so paths can be
    /// pointed at this computer's.
    pub recordings_dir: String,
    pub includes_audio: bool,
    pub includes_voices: bool,
    pub includes_settings: bool,
    pub meetings: u64,
    pub dictations: u64,
    pub speakers: u64,
    pub audio_files: u64,
    pub audio_bytes: u64,
    #[serde(default)]
    pub oldest: Option<String>,
    #[serde(default)]
    pub newest: Option<String>,
}

/// What a backup would hold, for the choices before making one.
#[derive(Serialize, Debug)]
pub struct Estimate {
    pub meetings: u64,
    pub dictations: u64,
    pub speakers: u64,
    pub audio_files: u64,
    pub audio_bytes: u64,
    pub data_bytes: u64,
}

#[derive(Serialize, Debug, Default, PartialEq)]
pub struct RestoreReport {
    pub meetings_added: u64,
    pub meetings_skipped: u64,
    pub dictations_added: u64,
    pub dictations_skipped: u64,
    pub speakers_added: u64,
    pub files_copied: u64,
    /// Replacing: where the data and settings from before were saved.
    pub safety_backup: Option<String>,
    /// Replacing: the app restarts to swap the files in.
    pub restart: bool,
    /// Adding: the meetings that are new here, so lists can show them arrive.
    pub meeting_ids: Vec<i64>,
}

#[derive(Serialize, Clone)]
struct Progress {
    done: u64,
    total: u64,
}

/// Columns holding files in the meetings folder: plain paths, or JSON lists of them.
const PATH_COLUMNS: [(&str, &str); 8] = [
    ("meetings", "audio_path"),
    ("meeting_turns", "snippet_path"),
    ("meeting_turns", "candidate_snippets"),
    ("meeting_bookmarks", "recording_path"),
    ("speaker_vault", "snippet_path"),
    ("speaker_vault", "candidate_snippets"),
    ("speaker_voiceprints", "clip_path"),
    ("transcriptions", "review_audio_path"),
];

/// Speaker profiles and voiceprints: left out unless asked for.
const VOICE_TABLES: [&str; 5] = [
    "speaker_vault",
    "speaker_voiceprints",
    "speaker_rejections",
    "my_voice",
    "voice_file_prints",
];

fn db_path() -> AppResult<PathBuf> {
    Ok(crate::storage::app_data_root()?.join("transcript_history.db"))
}

fn settings_path() -> AppResult<PathBuf> {
    Ok(crate::test_profile::settings_dir()?.join("settings.json"))
}

fn recordings_dir() -> AppResult<PathBuf> {
    Ok(crate::storage::current_dir(crate::storage::Area::Recordings)?)
}

fn scratch_dir(what: &str) -> AppResult<PathBuf> {
    let dir = crate::storage::app_data_root()?
        .join("temp")
        .join(format!("{what}-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn pending_dir() -> AppResult<PathBuf> {
    Ok(crate::storage::app_data_root()?.join("restore-pending"))
}

fn safety_dir() -> AppResult<PathBuf> {
    Ok(crate::storage::app_data_root()?.join("backups"))
}

fn stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H.%M.%S").to_string()
}

/// Every file in the meetings folder worth keeping, with its path inside it
/// (`/`-separated). Unfinished recordings waiting to be continued are left out.
fn recording_files(root: &Path) -> Vec<(String, PathBuf, u64)> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf, u64)>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || (rel.is_empty() && name == "continuation") {
                continue;
            }
            let path = entry.path();
            let child = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            match entry.file_type() {
                Ok(t) if t.is_dir() => walk(&path, &child, out),
                Ok(t) if t.is_file() => {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    out.push((child, path, size));
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(root, "", &mut out);
    out.sort();
    out
}

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

fn count(conn: &Connection, table: &str) -> u64 {
    if !table_exists(conn, table) {
        return 0;
    }
    conn.query_row(&format!("SELECT count(*) FROM \"{table}\""), [], |r| r.get::<_, i64>(0))
        .map(|n| n as u64)
        .unwrap_or(0)
}

fn columns(conn: &Connection, table: &str) -> Vec<String> {
    conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))
        .and_then(|mut s| {
            s.query_map([], |r| r.get::<_, String>(1))
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default()
}

/// What a backup made now would hold.
pub fn estimate() -> AppResult<Estimate> {
    let conn = crate::commands::meetings::open_connection()?;
    let files = recording_files(&recordings_dir()?);
    let db = db_path()?;
    let data_bytes = ["", "-wal"]
        .iter()
        .filter_map(|s| std::fs::metadata(format!("{}{s}", db.display())).ok())
        .map(|m| m.len())
        .sum();
    Ok(Estimate {
        meetings: count(&conn, "meetings"),
        dictations: count(&conn, "transcriptions"),
        speakers: count(&conn, "speaker_vault"),
        audio_files: files.len() as u64,
        audio_bytes: files.iter().map(|f| f.2).sum(),
        data_bytes,
    })
}

/// A consistent copy of the database at `dst`, ready to travel.
fn snapshot(dst: &Path, include_voices: bool) -> AppResult<Manifest> {
    let conn = crate::commands::meetings::open_connection()?;
    conn.execute("VACUUM INTO ?1", [dst.to_string_lossy()])?;
    drop(conn);
    let snap = Connection::open(dst)?;
    let me = crate::meeting_sync::this_device();
    crate::meeting_sync::prepare_snapshot(&snap)?;
    if !include_voices {
        for table in VOICE_TABLES {
            if table_exists(&snap, table) {
                snap.execute(&format!("DELETE FROM {table}"), [])?;
            }
        }
    }
    let range: (Option<String>, Option<String>) = snap
        .query_row(
            "SELECT min(c), max(c) FROM (SELECT created_at c FROM meetings UNION ALL SELECT created_at FROM transcriptions)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or((None, None));
    let manifest = Manifest {
        format: FORMAT,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        device_name: snap
            .query_row("SELECT name FROM sync_devices WHERE id=?1", [&me.id], |r| r.get(0))
            .unwrap_or(me.name.clone()),
        device_id: me.id,
        platform: me.platform,
        recordings_dir: recordings_dir()?.to_string_lossy().into_owned(),
        includes_voices: include_voices,
        meetings: count(&snap, "meetings"),
        dictations: count(&snap, "transcriptions"),
        speakers: count(&snap, "speaker_vault"),
        oldest: range.0,
        newest: range.1,
        ..Default::default()
    };
    snap.execute_batch("VACUUM")?;
    Ok(manifest)
}

/// Writes a backup to `path`: written beside it first, so a failure never
/// leaves half a backup under the real name.
pub fn create(
    path: &Path,
    include_audio: bool,
    include_voices: bool,
    progress: &dyn Fn(u64, u64),
) -> AppResult<Manifest> {
    let work = scratch_dir("backup")?;
    let result = (|| -> AppResult<Manifest> {
        let snap = work.join("transcript_history.db");
        let mut manifest = snapshot(&snap, include_voices)?;
        let files = if include_audio {
            recording_files(&recordings_dir()?)
        } else {
            Vec::new()
        };
        let settings = settings_path().ok().filter(|p| p.is_file());
        manifest.includes_audio = include_audio;
        manifest.includes_settings = settings.is_some();
        manifest.audio_files = files.len() as u64;
        manifest.audio_bytes = files.iter().map(|f| f.2).sum();
        let total = manifest.audio_bytes + std::fs::metadata(&snap).map(|m| m.len()).unwrap_or(0);

        let partial = path.with_extension(format!("{EXTENSION}.partial"));
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&partial)?);
        let packed = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file(MANIFEST, packed)?;
        zip.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
        let mut done = 0u64;
        let db_bytes = std::fs::metadata(&snap)?.len();
        zip.start_file(DB_ENTRY, packed.large_file(db_bytes >= u32::MAX as u64))?;
        std::io::copy(&mut std::fs::File::open(&snap)?, &mut zip)?;
        done += db_bytes;
        progress(done, total);
        if let Some(settings) = settings {
            zip.start_file(SETTINGS_ENTRY, packed)?;
            std::io::copy(&mut std::fs::File::open(settings)?, &mut zip)?;
        }
        for (rel, file, size) in &files {
            // Audio is compressed already; storing it is as small and much faster.
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .large_file(*size >= u32::MAX as u64);
            zip.start_file(format!("{RECORDINGS}{rel}"), opts)?;
            let Ok(mut f) = std::fs::File::open(file) else { continue };
            std::io::copy(&mut f, &mut zip)?;
            done += size;
            progress(done, total);
        }
        zip.finish()?.sync_all()?;
        std::fs::rename(&partial, path)?;
        Ok(manifest)
    })();
    let _ = std::fs::remove_dir_all(&work);
    if result.is_err() {
        let _ = std::fs::remove_file(path.with_extension(format!("{EXTENSION}.partial")));
    }
    result
}

/// What's in a backup, without opening the rest of it.
pub fn inspect(path: &Path) -> AppResult<Manifest> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?)
        .map_err(|_| AppError::from("That file isn't a Taurscribe backup."))?;
    let mut text = String::new();
    zip.by_name(MANIFEST)
        .map_err(|_| AppError::from("That file isn't a Taurscribe backup."))?
        .read_to_string(&mut text)?;
    let manifest: Manifest =
        serde_json::from_str(&text).map_err(|_| AppError::from("That backup's description is damaged."))?;
    if manifest.format > FORMAT {
        return Err("This backup was made by a newer version of Taurscribe. Update the app, then restore it.".into());
    }
    if zip.by_name(DB_ENTRY).is_err() {
        return Err("That backup is missing its data.".into());
    }
    Ok(manifest)
}

/// A path inside the backup's meetings folder, moved under this computer's.
/// Paths elsewhere (a file you transcribed, say) are left as they are.
fn rehome(value: &str, old_root: &str, new_root: &Path) -> Option<String> {
    let rest = value.strip_prefix(old_root)?;
    if !(rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\')) {
        return None;
    }
    let mut out = new_root.to_path_buf();
    for part in rest.split(['/', '\\']).filter(|p| !p.is_empty()) {
        out.push(part);
    }
    Some(out.to_string_lossy().into_owned())
}

/// Rewrites one stored value: a path, or a JSON list of paths.
fn rehome_value(value: &str, old_root: &str, new_root: &Path) -> Option<String> {
    if old_root.is_empty() || old_root == new_root.to_string_lossy() {
        return None;
    }
    if value.trim_start().starts_with('[') {
        let list: Vec<String> = serde_json::from_str(value).ok()?;
        let mut changed = false;
        let list: Vec<String> = list
            .into_iter()
            .map(|p| match rehome(&p, old_root, new_root) {
                Some(n) => {
                    changed = true;
                    n
                }
                None => p,
            })
            .collect();
        return changed.then(|| serde_json::to_string(&list).unwrap_or_default());
    }
    rehome(value, old_root, new_root)
}

/// Points every stored path in `conn` at this computer's meetings folder.
fn rehome_all(conn: &Connection, old_root: &str, new_root: &Path) -> AppResult<()> {
    for (table, column) in PATH_COLUMNS {
        if !columns(conn, table).iter().any(|c| c == column) {
            continue;
        }
        let rows: Vec<(i64, String)> = conn
            .prepare(&format!(
                "SELECT rowid, {column} FROM {table} WHERE {column} IS NOT NULL"
            ))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .flatten()
            .collect();
        for (rowid, value) in rows {
            if let Some(new) = rehome_value(&value, old_root, new_root) {
                conn.execute(
                    &format!("UPDATE {table} SET {column}=?1 WHERE rowid=?2"),
                    rusqlite::params![new, rowid],
                )?;
            }
        }
    }
    Ok(())
}

/// A file's place inside the meetings folder, refusing anything that would
/// land outside it.
fn safe_relative(rel: &str) -> Option<PathBuf> {
    let path = Path::new(rel);
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(p) => out.push(p),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Copies the backup's recordings into `dest`, skipping a file that is already
/// in the live meetings folder. Nothing is published there yet.
fn stage_recordings(
    zip: &mut zip::ZipArchive<std::fs::File>,
    dest: &Path,
    live: &Path,
    progress: &dyn Fn(u64, u64),
) -> AppResult<u64> {
    let names: Vec<(usize, String, u64)> = (0..zip.len())
        .filter_map(|i| {
            let f = zip.by_index(i).ok()?;
            let rel = f.name().ok()?.strip_prefix(RECORDINGS)?.to_string();
            (!f.is_dir()).then_some((i, rel, f.size()))
        })
        .collect();
    let total: u64 = names.iter().map(|n| n.2).sum();
    let mut done = 0;
    let mut copied = 0;
    for (i, rel, size) in names {
        done += size;
        let Some(rel) = safe_relative(&rel) else { continue };
        if live.join(&rel).exists() {
            continue;
        }
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let partial = target.with_extension("restoring");
        let mut out = std::fs::File::create(&partial)?;
        std::io::copy(&mut zip.by_index(i)?, &mut out)?;
        out.sync_all()?;
        std::fs::rename(&partial, &target)?;
        copied += 1;
        progress(done, total);
    }
    Ok(copied)
}

/// Puts staged recordings into the live meetings folder. A file already there is left alone.
fn publish_recordings(staged: &Path, live: &Path) -> AppResult<()> {
    fn walk(dir: &Path, rel: &Path, live: &Path) -> AppResult<()> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            let child = rel.join(&name);
            if path.is_dir() {
                walk(&path, &child, live)?;
            } else if path.is_file() {
                let target = live.join(&child);
                if target.exists() {
                    continue;
                }
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let partial = target.with_extension("restoring");
                let mut out = std::fs::File::create(&partial)?;
                std::io::copy(&mut std::fs::File::open(&path)?, &mut out)?;
                out.sync_all()?;
                std::fs::rename(&partial, &target)?;
            }
        }
        Ok(())
    }
    if staged.is_dir() {
        walk(staged, Path::new(""), live)?;
    }
    Ok(())
}

/// Copies rows matching `filter` from `src` into `dst`, using the columns both
/// databases have. `skip` leaves columns out (a new id is made here); `set`
/// replaces values; paths move to this computer's meetings folder. Returns
/// (old rowid, new rowid) for each row added.
#[allow(clippy::too_many_arguments)]
fn copy_rows(
    src: &Connection,
    dst: &Connection,
    table: &str,
    filter: &str,
    filter_value: Value,
    skip: &[&str],
    set: &[(&str, Value)],
    rehome_from: (&str, &Path),
) -> AppResult<Vec<(i64, i64)>> {
    let dst_cols: HashSet<String> = columns(dst, table).into_iter().collect();
    if dst_cols.is_empty() || !table_exists(src, table) {
        return Ok(Vec::new());
    }
    let cols: Vec<String> = columns(src, table)
        .into_iter()
        .filter(|c| dst_cols.contains(c) && !skip.contains(&c.as_str()))
        .collect();
    let mut names = cols.clone();
    for (c, _) in set {
        if !names.iter().any(|n| n == c) && dst_cols.contains(*c) {
            names.push(c.to_string());
        }
    }
    let select = format!(
        "SELECT rowid{} FROM \"{table}\" WHERE {filter}",
        cols.iter().map(|c| format!(", \"{c}\"")).collect::<String>()
    );
    let insert = format!(
        "INSERT OR IGNORE INTO \"{table}\" ({}) VALUES ({})",
        names.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(","),
        vec!["?"; names.len()].join(",")
    );
    let paths: HashSet<&str> = PATH_COLUMNS
        .iter()
        .filter(|(t, _)| *t == table)
        .map(|(_, c)| *c)
        .collect();
    let mut stmt = src.prepare(&select)?;
    let rows: Vec<(i64, Vec<Value>)> = stmt
        .query_map([filter_value], |r| {
            let mut values = Vec::with_capacity(cols.len());
            for i in 0..cols.len() {
                values.push(r.get::<_, Value>(i + 1)?);
            }
            Ok((r.get(0)?, values))
        })?
        .collect::<Result<_, _>>()?;
    let mut added = Vec::new();
    for (old, mut values) in rows {
        for (i, c) in cols.iter().enumerate() {
            if let (true, Value::Text(t)) = (paths.contains(c.as_str()), &values[i]) {
                if let Some(new) = rehome_value(t, rehome_from.0, rehome_from.1) {
                    values[i] = Value::Text(new);
                }
            }
        }
        for (c, v) in set {
            if let Some(i) = names.iter().position(|n| n == c) {
                if i < values.len() {
                    values[i] = v.clone();
                } else {
                    values.push(v.clone());
                }
            }
        }
        if dst.execute(&insert, params_from_iter(values.iter()))? > 0 {
            added.push((old, dst.last_insert_rowid()));
        }
    }
    Ok(added)
}

fn texts(conn: &Connection, sql: &str) -> HashSet<String> {
    conn.prepare(sql)
        .and_then(|mut s| {
            s.query_map([], |r| r.get::<_, String>(0))
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default()
}

/// A dictation's id, time, text, sync id and job id: what tells copies apart.
type DictationKey = (i64, String, String, Option<String>, Option<String>);

/// Adds what the backup has and this computer doesn't.
fn merge(src: &Connection, dst: &Connection, old_root: &str, new_root: &Path) -> AppResult<RestoreReport> {
    let tx = dst.unchecked_transaction()?;
    let dst: &Connection = &tx;
    let re = (old_root, new_root);
    let mut report = RestoreReport::default();

    // Meetings, by their session id, with everything that hangs off them.
    let have: HashSet<String> = texts(dst, "SELECT session_id FROM meetings");
    let mut meeting_map: HashMap<i64, i64> = HashMap::new();
    let incoming: Vec<(i64, String)> = src
        .prepare("SELECT id, session_id FROM meetings ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .flatten()
        .collect();
    for (old, session) in incoming {
        if have.contains(&session) {
            report.meetings_skipped += 1;
            continue;
        }
        let added = copy_rows(src, dst, "meetings", "id=?1", Value::Integer(old), &["id"], &[], re)?;
        let Some(&(_, new)) = added.first() else { continue };
        meeting_map.insert(old, new);
        report.meeting_ids.push(new);
        report.meetings_added += 1;
        let m = Value::Integer(new);
        for (old_turn, new_turn) in copy_rows(
            src,
            dst,
            "meeting_turns",
            "meeting_id=?1",
            Value::Integer(old),
            &["id"],
            &[("meeting_id", m.clone())],
            re,
        )? {
            copy_rows(
                src,
                dst,
                "meeting_word_timings",
                "turn_id=?1",
                Value::Integer(old_turn),
                &[],
                &[("turn_id", Value::Integer(new_turn))],
                re,
            )?;
        }
        copy_rows(
            src,
            dst,
            "meeting_bookmarks",
            "meeting_id=?1",
            Value::Integer(old),
            &[],
            &[("meeting_id", m.clone())],
            re,
        )?;
        copy_rows(
            src,
            dst,
            "meeting_tags",
            "meeting_id=?1",
            Value::Integer(old),
            &[],
            &[("meeting_id", m.clone())],
            re,
        )?;
        copy_rows(
            src,
            dst,
            "meeting_speaker_merges",
            "meeting_id=?1",
            Value::Integer(old),
            &["id"],
            &[("meeting_id", m)],
            re,
        )?;
    }

    // Speakers, by name: someone already here keeps their own voiceprints.
    if table_exists(src, "speaker_vault") {
        let names: HashSet<String> = texts(dst, "SELECT lower(trim(name)) FROM speaker_vault");
        let people: Vec<(String, String)> = src
            .prepare("SELECT id, name FROM speaker_vault")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .flatten()
            .collect();
        for (id, name) in people {
            if names.contains(&name.trim().to_lowercase()) {
                continue;
            }
            if copy_rows(
                src,
                dst,
                "speaker_vault",
                "id=?1",
                Value::Text(id.clone()),
                &[],
                &[],
                re,
            )?
            .is_empty()
            {
                continue;
            }
            report.speakers_added += 1;
            let prints: Vec<(i64, Option<i64>)> = src
                .prepare("SELECT id, meeting_id FROM speaker_voiceprints WHERE person_id=?1")
                .and_then(|mut s| {
                    s.query_map([&id], |r| Ok((r.get(0)?, r.get(1)?)))
                        .map(|it| it.flatten().collect())
                })
                .unwrap_or_default();
            for (print, meeting) in prints {
                let meeting = meeting
                    .and_then(|m| meeting_map.get(&m))
                    .map_or(Value::Null, |m| Value::Integer(*m));
                copy_rows(
                    src,
                    dst,
                    "speaker_voiceprints",
                    "id=?1",
                    Value::Integer(print),
                    &["id"],
                    &[("meeting_id", meeting)],
                    re,
                )?;
            }
            for (old, new) in &meeting_map {
                copy_rows(
                    src,
                    dst,
                    "speaker_rejections",
                    &format!("person_id='{}' AND meeting_id=?1", id.replace('\'', "''")),
                    Value::Integer(*old),
                    &[],
                    &[("meeting_id", Value::Integer(*new))],
                    re,
                )?;
            }
        }
        if count(dst, "my_voice") == 0 {
            copy_rows(src, dst, "my_voice", "1=?1", Value::Integer(1), &["id"], &[], re)?;
        }
        copy_rows(src, dst, "voice_file_prints", "1=?1", Value::Integer(1), &[], &[], re)?;
    }

    // Dictations, by their sync id, else their time and text.
    let sync_ids = texts(dst, "SELECT sync_id FROM transcriptions WHERE sync_id IS NOT NULL");
    let job_ids = texts(dst, "SELECT job_id FROM transcriptions WHERE job_id IS NOT NULL");
    let same: HashSet<(String, String)> = dst
        .prepare("SELECT created_at, transcript FROM transcriptions")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .flatten()
        .collect();
    let has_sync = columns(src, "transcriptions").iter().any(|c| c == "sync_id");
    let has_job = columns(src, "transcriptions").iter().any(|c| c == "job_id");
    let dictations: Vec<DictationKey> = src
        .prepare(&format!(
            "SELECT id, created_at, transcript, {}, {} FROM transcriptions ORDER BY id",
            if has_sync { "sync_id" } else { "NULL" },
            if has_job { "job_id" } else { "NULL" }
        ))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .flatten()
        .collect();
    for (id, at, text, sync_id, job_id) in dictations {
        let dup = sync_id.as_ref().is_some_and(|s| sync_ids.contains(s))
            || job_id.as_ref().is_some_and(|j| job_ids.contains(j))
            || same.contains(&(at, text));
        if dup
            || copy_rows(
                src,
                dst,
                "transcriptions",
                "id=?1",
                Value::Integer(id),
                &["id"],
                &[],
                re,
            )?
            .is_empty()
        {
            report.dictations_skipped += 1;
        } else {
            report.dictations_added += 1;
        }
    }

    // The computers' names, so where each came from still reads right.
    crate::meeting_sync::merge_device_rows(src, dst)?;
    tx.commit()?;
    Ok(report)
}

/// Restores `path`: "add" (keep everything here, add what's missing) or
/// "replace" (this computer's data and settings become the backup's, after
/// the app restarts).
pub fn restore(path: &Path, replace: bool, progress: &dyn Fn(u64, u64)) -> AppResult<RestoreReport> {
    let manifest = inspect(path)?;
    let work = scratch_dir("restore")?;
    let mut abandon_pending = false;
    let result = (|| -> AppResult<RestoreReport> {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?)?;
        let incoming = work.join("transcript_history.db");
        std::io::copy(&mut zip.by_name(DB_ENTRY)?, &mut std::fs::File::create(&incoming)?)?;
        let root = crate::storage::resolve_dir(crate::storage::Area::Recordings)?;
        let mut report = RestoreReport::default();
        let staged_audio = work.join("recordings");
        if !replace && manifest.includes_audio {
            report.files_copied = stage_recordings(&mut zip, &staged_audio, &root, progress)?;
        }
        if replace {
            let safety = safety_dir()?;
            std::fs::create_dir_all(&safety)?;
            let saved = safety.join(format!("Before restoring {}.{EXTENSION}", stamp()));
            create(&saved, false, true, &|_, _| {})?;
            report.safety_backup = Some(saved.to_string_lossy().into_owned());
        }
        // Brings an older backup's tables up to this version.
        let src = crate::db::open_app_db(&incoming)?;
        if replace {
            rehome_all(&src, &manifest.recordings_dir, &root)?;
            crate::meeting_sync::clear_sync_cursors(&src)?;
            let pending = pending_dir()?;
            let _ = std::fs::remove_dir_all(&pending);
            std::fs::create_dir_all(&pending)?;
            abandon_pending = true;
            if manifest.includes_audio {
                report.files_copied = stage_recordings(&mut zip, &pending.join("recordings"), &root, progress)?;
            }
            src.execute(
                "VACUUM INTO ?1",
                [pending.join("transcript_history.db").to_string_lossy()],
            )?;
            if let Ok(mut f) = zip.by_name(SETTINGS_ENTRY) {
                std::io::copy(&mut f, &mut std::fs::File::create(pending.join("settings.json"))?)?;
            }
            report.meetings_added = manifest.meetings;
            report.dictations_added = manifest.dictations;
            report.speakers_added = manifest.speakers;
            report.restart = true;
        } else {
            let dst = crate::commands::meetings::open_connection()?;
            let merged = merge(&src, &dst, &manifest.recordings_dir, &root)?;
            if manifest.includes_audio {
                publish_recordings(&staged_audio, &root)?;
            }
            report = RestoreReport {
                files_copied: report.files_copied,
                ..merged
            };
        }
        Ok(report)
    })();
    let _ = std::fs::remove_dir_all(&work);
    if result.is_err() && abandon_pending {
        if let Ok(pending) = pending_dir() {
            let _ = std::fs::remove_dir_all(pending);
        }
    }
    result
}

/// Written before the first rename of a replace, and removed once the live
/// database and settings are in place. The next start finishes or undoes from it.
#[derive(Serialize, Deserialize)]
struct RestoreJournal {
    aside: PathBuf,
    live_db: PathBuf,
    staged_db: PathBuf,
    live_settings: Option<PathBuf>,
    staged_settings: Option<PathBuf>,
    staged_recordings: Option<PathBuf>,
    recordings: PathBuf,
    pending: PathBuf,
}

fn restore_journal_path() -> AppResult<PathBuf> {
    Ok(crate::storage::app_data_root()?.join("restore-journal.json"))
}

fn write_restore_journal(path: &Path, journal: &RestoreJournal) -> AppResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(journal)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn remove_restore_file(path: &Path) -> AppResult<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn finish_restore(journal: &RestoreJournal) -> AppResult<()> {
    std::fs::create_dir_all(&journal.aside)?;
    if journal.staged_db.is_file() {
        for suffix in ["", "-wal", "-shm"] {
            let from = PathBuf::from(format!("{}{suffix}", journal.live_db.display()));
            if from.exists() {
                std::fs::rename(&from, journal.aside.join(format!("transcript_history.db{suffix}")))?;
            }
        }
        std::fs::rename(&journal.staged_db, &journal.live_db)?;
    } else if !journal.live_db.exists() {
        // The live database was set aside and the staged one never landed.
        let saved = journal.aside.join("transcript_history.db");
        if !saved.is_file() {
            return Err("The backup restore stopped before the database was in place.".into());
        }
        std::fs::rename(&saved, &journal.live_db)?;
        for suffix in ["-wal", "-shm"] {
            let from = journal.aside.join(format!("transcript_history.db{suffix}"));
            if from.exists() {
                let to = PathBuf::from(format!("{}{suffix}", journal.live_db.display()));
                std::fs::rename(&from, &to)?;
            }
        }
        return clear_restore_staging(journal);
    }
    if let (Some(staged), Some(live)) = (&journal.staged_settings, &journal.live_settings) {
        if staged.is_file() {
            if live.exists() {
                std::fs::rename(live, journal.aside.join("settings.json"))?;
            }
            if let Some(parent) = live.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(staged, live)?;
        }
    }
    if let Some(staged) = &journal.staged_recordings {
        publish_recordings(staged, &journal.recordings)?;
    }
    clear_restore_staging(journal)
}

fn clear_restore_staging(journal: &RestoreJournal) -> AppResult<()> {
    match std::fs::remove_dir_all(&journal.pending) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    remove_restore_file(&restore_journal_path()?)
}

/// At startup, before anything opens the database: swaps in a backup that
/// "Replace" staged. What it replaces is kept under `backups/`.
pub fn apply_pending_restore() {
    let journal_path = restore_journal_path().ok();
    let pending = pending_dir().ok();
    let have_journal = journal_path.as_ref().is_some_and(|p| p.is_file());
    let have_pending = pending.as_ref().is_some_and(|p| p.join("transcript_history.db").is_file());
    if !have_journal && !have_pending {
        return;
    }
    let result = (|| -> AppResult<()> {
        if have_journal {
            let path = journal_path.as_ref().unwrap();
            let journal: RestoreJournal = serde_json::from_slice(&std::fs::read(path)?)?;
            return finish_restore(&journal);
        }
        let pending = pending.unwrap();
        let settings = pending.join("settings.json");
        let staged_settings = settings.is_file().then_some(settings);
        let recordings_staged = pending.join("recordings");
        let staged_recordings = recordings_staged.is_dir().then_some(recordings_staged);
        let journal = RestoreJournal {
            aside: safety_dir()?.join(format!("Replaced {}", stamp())),
            live_db: db_path()?,
            staged_db: pending.join("transcript_history.db"),
            live_settings: staged_settings.as_ref().map(|_| settings_path()).transpose()?,
            staged_settings,
            staged_recordings: staged_recordings.clone(),
            recordings: if staged_recordings.is_some() {
                crate::storage::resolve_dir(crate::storage::Area::Recordings)?
            } else {
                PathBuf::new()
            },
            pending,
        };
        write_restore_journal(journal_path.as_ref().unwrap(), &journal)?;
        finish_restore(&journal)
    })();
    match result {
        Ok(()) => log::info!("[BACKUP] Restored a backup; the replaced data is in backups/"),
        Err(e) => log::error!("[BACKUP] Could not finish restoring a backup: {e}"),
    }
}

fn emit_progress(app: &AppHandle) -> impl Fn(u64, u64) + '_ {
    let last = std::sync::Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(1));
    move |done, total| {
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        if last.elapsed().as_millis() >= 150 || done >= total {
            *last = std::time::Instant::now();
            let _ = app.emit(crate::events::BACKUP_PROGRESS, Progress { done, total });
        }
    }
}

fn recording_now(app: &AppHandle) -> bool {
    app.try_state::<crate::state::AudioState>()
        .is_some_and(|s| s.recording_handle.lock().map(|h| h.is_some()).unwrap_or(false))
}

#[tauri::command]
pub async fn backup_estimate() -> AppResult<Estimate> {
    tauri::async_runtime::spawn_blocking(estimate).await?
}

/// Saves a backup to `path` (from the save dialog).
#[tauri::command]
pub async fn backup_create(
    app: AppHandle,
    path: String,
    include_audio: bool,
    include_voices: bool,
) -> AppResult<Manifest> {
    tauri::async_runtime::spawn_blocking(move || {
        create(Path::new(&path), include_audio, include_voices, &emit_progress(&app))
    })
    .await?
}

#[tauri::command]
pub async fn backup_inspect(path: String) -> AppResult<Manifest> {
    tauri::async_runtime::spawn_blocking(move || inspect(Path::new(&path))).await?
}

/// Restores a backup. `mode` is "add" or "replace"; replacing restarts the app.
#[tauri::command]
pub async fn backup_restore(app: AppHandle, path: String, mode: String) -> AppResult<RestoreReport> {
    let replace = match mode.as_str() {
        "add" => false,
        "replace" => true,
        _ => return Err("Choose whether to add the backup or replace what's here.".into()),
    };
    if recording_now(&app) {
        return Err("Stop recording first, then restore.".into());
    }
    let handle = app.clone();
    let report =
        tauri::async_runtime::spawn_blocking(move || restore(Path::new(&path), replace, &emit_progress(&handle)))
            .await??;
    if report.restart {
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1200));
            app.restart();
        });
    } else {
        // Lists reload and show what arrived; new meetings go to the sync folder.
        let _ = app.emit(
            crate::events::MEETINGS_SYNCED,
            crate::meeting_sync::restore_synced(report.meeting_ids.clone(), report.dictations_added as usize),
        );
        crate::meeting_sync::request_sync();
    }
    Ok(report)
}

#[cfg(test)]
#[path = "backup_tests.rs"]
mod tests;
