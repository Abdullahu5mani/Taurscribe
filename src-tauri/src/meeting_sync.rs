//! Sync folder: the user's meetings on every computer they use.
//!
//! Taurscribe never puts its live database in a synced folder (folder-sync
//! tools copy SQLite mid-write and corrupt it). Instead each meeting is
//! written to a folder the user picks as a self-contained bundle,
//! `<folder>/meetings/<session id>/meeting.json` plus its recording, and
//! each computer reads in the bundles it doesn't have. A separate tool
//! (Syncthing, Nextcloud, …) moves the folder between computers.
//!
//! Every computer keeps its own database and a small table of what it last
//! synced: a fingerprint of the meeting as this database had it
//! (`local_hash`) and of the bundle (`remote_hash`). A sync pass compares
//! both against now, so it notices edits and deletions on either side without
//! hooking every place the app changes a meeting:
//!
//! - only this computer changed it: write the bundle;
//! - only the bundle changed: take it in;
//! - both changed: this computer's edit is the most recent one (passes run
//!   every minute), so it wins; the other version is kept under `conflicts/`;
//! - a meeting deleted here becomes a `deleted.json` marker, so the other
//!   computers remove it too and it doesn't come back; an edit made after a
//!   deletion brings it back.
//!
//! When two computers wrote the same file before seeing each other's, the sync
//! tool keeps one and renames the other. That conflict copy is moved to
//! `conflicts/` too. Files a sync tool hasn't finished and anything else it
//! didn't write are ignored.
use crate::error::{AppError, AppResult};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Bumped when the bundle layout changes incompatibly; newer bundles are left alone.
const SCHEMA_VERSION: u32 = 1;

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Tombstone {
    schema_version: u32,
    session_id: String,
    deleted_at: String,
    device: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The bundle folder's name: the session id when it's a safe file name.
fn bundle_dir_name(session_id: &str) -> String {
    let safe = !session_id.is_empty()
        && session_id.len() <= 120
        && !session_id.starts_with('.')
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if safe {
        session_id.to_string()
    } else {
        format!("m-{}", &hex(&Sha256::digest(session_id.as_bytes()))[..32])
    }
}

// ── Settings ─────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct SyncConfig {
    pub folder: Option<String>,
    /// Copy recordings into the folder and take them from it. Off syncs
    /// transcripts only.
    #[serde(default = "yes")]
    pub include_audio: bool,
}

fn yes() -> bool {
    true
}

fn config_path() -> Result<PathBuf, String> {
    Ok(crate::storage::app_data_root()?.join("sync.json"))
}

pub fn load_config() -> SyncConfig {
    config_path()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(SyncConfig {
            folder: None,
            include_audio: true,
        })
}

fn save_config(config: &SyncConfig) -> AppResult<()> {
    let path = config_path()?;
    write_atomic(&path, &serde_json::to_vec_pretty(config)?)
}

/// Saves `value` under `conflicts/` so the version that lost isn't gone.
/// `content` fingerprints the kept version: when a copy of it is already
/// there (a pass that failed after saving it is retried every minute),
/// nothing new is written.
fn keep_conflict_file<T: Serialize>(root: &Path, name: &str, content: &str, value: &T) -> AppResult<()> {
    let dir = root.join("conflicts");
    let key = &content[..content.len().min(16)];
    if conflict_already_kept(&dir, name, key) {
        return Ok(());
    }
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let bytes = serde_json::to_vec_pretty(value)?;
    write_atomic(&dir.join(format!("{name}-{stamp}-{key}.json")), &bytes)
}

/// True when `dir` has `<name>-<stamp>-<key>.json`.
fn conflict_already_kept(dir: &Path, name: &str, key: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let suffix = format!("-{key}.json");
    entries.flatten().any(|entry| {
        let file = entry.file_name().to_string_lossy().into_owned();
        file.strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('-'))
            .and_then(|rest| rest.strip_suffix(&suffix))
            .is_some_and(|stamp| stamp.len() == 15 && stamp.as_bytes()[8] == b'-')
    })
}

/// True for the name a sync tool gives the losing side of `<stem><ext>`:
/// `.sync-conflict-…` (Syncthing), ` (… conflicted copy …)` (Nextcloud,
/// Dropbox), `-<computer>` (OneDrive), ` (1)` (Google Drive).
fn is_conflict_copy(name: &str, stem: &str, ext: &str) -> bool {
    name.strip_prefix(stem)
        .and_then(|rest| rest.strip_suffix(ext))
        .is_some_and(|mark| mark.starts_with(['.', ' ', '(', '-', '_']))
}

/// Moves a conflict copy, as it is, to `conflicts/<name>-<stamp>-<key>.json`.
/// `content` fingerprints it: a copy of a version already kept there is
/// dropped. True when this kept something new.
fn keep_conflict_copy(root: &Path, name: &str, copy: &Path, content: &str) -> AppResult<bool> {
    let dir = root.join("conflicts");
    let key = &content[..content.len().min(16)];
    if conflict_already_kept(&dir, name, key) {
        std::fs::remove_file(copy)?;
        return Ok(false);
    }
    std::fs::create_dir_all(&dir)?;
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    std::fs::rename(copy, dir.join(format!("{name}-{stamp}-{key}.json")))?;
    Ok(true)
}

/// Writes through a temporary file and renames it into place, so a sync tool
/// never picks up half a file.
fn write_atomic(path: &Path, bytes: &[u8]) -> AppResult<()> {
    let dir = path.parent().ok_or("Invalid sync path")?;
    if !dir.as_os_str().is_empty() {
        std::fs::create_dir_all(dir)?;
    }
    crate::storage::write_atomic(path, bytes).map_err(AppError::from)
}

// ── Reconciliation ───────────────────────────────────────────────────────────

/// What a pass did, for the status line and the meetings list.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct PassReport {
    pub exported: usize,
    pub imported: usize,
    pub updated: usize,
    pub removed: usize,
    pub conflicts: usize,
    /// Meetings that changed here, so open views reload them.
    pub changed_ids: Vec<i64>,
    pub removed_ids: Vec<i64>,
    pub problems: Vec<String>,
    pub dictations_sent: usize,
    pub dictations_received: usize,
    pub dictations_removed: usize,
    /// Dictations added, changed or removed here, so the history reloads.
    pub changed_dictations: bool,
}

enum RemoteDoc<T> {
    Here(T),
    Gone,
    /// Unreadable, mismatched, or from a newer schema: leave untouched.
    Skip,
}

fn in_transaction<T>(conn: &Connection, body: impl FnOnce(&Connection) -> AppResult<T>) -> AppResult<T> {
    // Immediate: bodies read the current row before writing it, and a deferred
    // transaction can't take the write lock once another writer has committed.
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let value = body(&tx)?;
    tx.commit()?;
    Ok(value)
}

trait SyncCollection {
    type Local;
    type Remote;
    type Cursor;
    type Prepared;

    const LABEL: &'static str;

    fn local_fp(&self, local: &Self::Local) -> AppResult<String>;
    /// The fingerprint of the item as the database has it now; empty when it's gone.
    fn current_local_fp(&self, conn: &Connection, id: &str) -> AppResult<String>;
    fn remote_fp(&self, remote: &Self::Remote) -> AppResult<String>;
    fn stored_local<'a>(&self, cursor: &'a Self::Cursor) -> &'a str;
    fn stored_remote<'a>(&self, cursor: &'a Self::Cursor) -> &'a str;
    fn same_content(&self, local: &Self::Local, remote: &Self::Remote, local_fp: &str, remote_fp: &str) -> bool;

    fn write_out(
        &self,
        id: &str,
        local: &Self::Local,
        remote: Option<&Self::Remote>,
        cached: Option<&Self::Cursor>,
    ) -> AppResult<Self::Cursor>;
    fn save_cursor(&self, tx: &Connection, id: &str, cursor: &Self::Cursor) -> AppResult<()>;
    fn forget_cursor(&self, tx: &Connection, id: &str) -> AppResult<()>;
    fn write_tombstone(&self, id: &str, remote: Option<&Self::Remote>) -> AppResult<()>;

    fn adopt_matching(
        &self,
        conn: &Connection,
        id: &str,
        local: &Self::Local,
        remote: &Self::Remote,
        local_fp: &str,
        remote_fp: &str,
    ) -> AppResult<()>;

    fn prepare(
        &self,
        id: &str,
        remote: &Self::Remote,
        local: Option<&Self::Local>,
        cached: Option<&Self::Cursor>,
    ) -> AppResult<Self::Prepared>;
    fn apply(
        &self,
        tx: &Connection,
        id: &str,
        remote: &Self::Remote,
        local: Option<&Self::Local>,
        prepared: &Self::Prepared,
    ) -> AppResult<(i64, Self::Cursor)>;
    fn cleanup(&self, _prepared: &Self::Prepared) {}
    /// Undoes `prepare` for an import that was skipped.
    fn discard(&self, _prepared: &Self::Prepared, _local: Option<&Self::Local>) {}

    /// False when the folder's version can't be kept whole yet (its recording
    /// is still arriving): nothing may be written over it this pass.
    fn keep_remote_conflict(
        &self,
        id: &str,
        remote: &Self::Remote,
        local: &Self::Local,
        cached: &Self::Cursor,
    ) -> AppResult<bool>;
    /// Before this computer's edit is written over a folder version it has
    /// already read. False: something there would be lost; wait for the next pass.
    fn may_write_over(&self, _remote: &Self::Remote, _local: &Self::Local, _cached: &Self::Cursor) -> AppResult<bool> {
        Ok(true)
    }
    fn keep_local_conflict(&self, id: &str, local: &Self::Local) -> AppResult<()>;
    /// Deletes the item and its cursor in one transaction, unless its
    /// fingerprint is no longer `local_fp` (edited since the pass read it):
    /// then nothing is removed and `None` comes back.
    fn remove_local(&self, conn: &Connection, id: &str, local: &Self::Local, local_fp: &str) -> AppResult<Option<i64>>;

    fn on_quiet(
        &mut self,
        _conn: &Connection,
        _id: &str,
        _local: &Self::Local,
        _remote: &Self::Remote,
        _cursor: &Self::Cursor,
    ) -> AppResult<()> {
        Ok(())
    }

    fn on_exported(&mut self);
    fn on_imported(&mut self, row: i64, had_local: bool);
    fn on_removed(&mut self, row: i64);
    fn on_conflict(&mut self);
    fn on_problem(&mut self, problem: String);
}

/// Takes the folder's version in, unless the item changed here since the pass
/// read it (`local_fp`, empty for none): then the next pass sees the edit.
fn import_into<C: SyncCollection>(
    conn: &Connection,
    col: &mut C,
    id: &str,
    doc: &C::Remote,
    item: Option<&C::Local>,
    cached: Option<&C::Cursor>,
    local_fp: &str,
) -> AppResult<()> {
    let prepared = col.prepare(id, doc, item, cached)?;
    let row = in_transaction(conn, |tx| {
        if col.current_local_fp(tx, id)? != local_fp {
            return Ok(None);
        }
        let (row, saved) = col.apply(tx, id, doc, item, &prepared)?;
        col.save_cursor(tx, id, &saved)?;
        Ok(Some(row))
    });
    match row {
        Ok(Some(row)) => {
            col.cleanup(&prepared);
            col.on_imported(row, item.is_some());
        }
        Ok(None) => {
            log::info!("[SYNC] {}{id} changed during the pass; it syncs next time", C::LABEL);
            col.discard(&prepared, item);
        }
        Err(e) => {
            col.discard(&prepared, item);
            return Err(e);
        }
    }
    Ok(())
}

/// Removes the item for a deletion made elsewhere, unless it changed here
/// since the pass read it: then the edit brings it back on the next pass.
fn remove_unchanged<C: SyncCollection>(
    conn: &Connection,
    col: &mut C,
    id: &str,
    item: &C::Local,
    local_fp: &str,
) -> AppResult<()> {
    // The check and the delete share one transaction, so an edit can't
    // commit between them and be deleted with the item.
    match col.remove_local(conn, id, item, local_fp)? {
        Some(row) => col.on_removed(row),
        None => log::info!("[SYNC] {}{id} changed during the pass; it syncs next time", C::LABEL),
    }
    Ok(())
}

/// The five-way match meetings and dictations share. The folder write happens
/// before the transaction; the row (including archived) and the sync-state row
/// commit together.
fn reconcile<C: SyncCollection>(
    conn: &Connection,
    col: &mut C,
    local: &BTreeMap<String, C::Local>,
    remote: &BTreeMap<String, RemoteDoc<C::Remote>>,
    state: &HashMap<String, C::Cursor>,
) {
    let ids: BTreeSet<String> = local.keys().chain(remote.keys()).chain(state.keys()).cloned().collect();
    for id in ids {
        let outcome = (|| -> AppResult<()> {
            let have = local.get(&id);
            let folder = remote.get(&id);
            let cursor = state.get(&id);
            match (have, folder) {
                (_, Some(RemoteDoc::Skip)) => {}
                (Some(item), None) => {
                    let saved = col.write_out(&id, item, None, cursor)?;
                    in_transaction(conn, |tx| col.save_cursor(tx, &id, &saved))?;
                    col.on_exported();
                }
                (Some(item), Some(RemoteDoc::Here(doc))) => {
                    let lh = col.local_fp(item)?;
                    let rh = col.remote_fp(doc)?;
                    match cursor {
                        None => {
                            if col.same_content(item, doc, &lh, &rh) {
                                col.adopt_matching(conn, &id, item, doc, &lh, &rh)?;
                            } else {
                                // Nothing says which side is newer (a new folder, or
                                // a restored database): the folder's version comes in
                                // and this one is kept under conflicts/. Without a
                                // cursor the import never removes this computer's
                                // recording (see `stage_meeting`).
                                col.keep_local_conflict(&id, item)?;
                                col.on_conflict();
                                import_into(conn, col, &id, doc, Some(item), None, &lh)?;
                            }
                        }
                        Some(saved) => {
                            let local_changed = lh != col.stored_local(saved);
                            let remote_changed = rh != col.stored_remote(saved);
                            match (local_changed, remote_changed) {
                                (true, true) => {
                                    if !col.keep_remote_conflict(&id, doc, item, saved)? {
                                        log::info!(
                                            "[SYNC] {}{id}: waiting for the folder's version to arrive whole",
                                            C::LABEL
                                        );
                                        return Ok(());
                                    }
                                    col.on_conflict();
                                    let next = col.write_out(&id, item, Some(doc), Some(saved))?;
                                    in_transaction(conn, |tx| col.save_cursor(tx, &id, &next))?;
                                    col.on_exported();
                                }
                                (true, false) => {
                                    if !col.may_write_over(doc, item, saved)? {
                                        log::info!(
                                            "[SYNC] {}{id}: waiting for the folder's version to arrive whole",
                                            C::LABEL
                                        );
                                        return Ok(());
                                    }
                                    let next = col.write_out(&id, item, Some(doc), Some(saved))?;
                                    in_transaction(conn, |tx| col.save_cursor(tx, &id, &next))?;
                                    col.on_exported();
                                }
                                (false, true) => {
                                    import_into(conn, col, &id, doc, Some(item), Some(saved), &lh)?;
                                }
                                (false, false) => {
                                    col.on_quiet(conn, &id, item, doc, saved)?;
                                }
                            }
                        }
                    }
                }
                (Some(item), Some(RemoteDoc::Gone)) => {
                    let lh = col.local_fp(item)?;
                    match cursor {
                        Some(saved) if lh == col.stored_local(saved) => {
                            remove_unchanged(conn, col, &id, item, &lh)?;
                        }
                        _ => {
                            let saved = col.write_out(&id, item, None, cursor)?;
                            in_transaction(conn, |tx| col.save_cursor(tx, &id, &saved))?;
                            col.on_exported();
                        }
                    }
                }
                (None, Some(RemoteDoc::Here(doc))) => {
                    let rh = col.remote_fp(doc)?;
                    match cursor {
                        Some(saved) if rh == col.stored_remote(saved) => {
                            col.write_tombstone(&id, Some(doc))?;
                            in_transaction(conn, |tx| col.forget_cursor(tx, &id))?;
                        }
                        _ => {
                            import_into(conn, col, &id, doc, None, cursor, "")?;
                        }
                    }
                }
                (None, Some(RemoteDoc::Gone)) => {
                    if cursor.is_some() {
                        in_transaction(conn, |tx| col.forget_cursor(tx, &id))?;
                    }
                }
                (None, None) => {
                    if cursor.is_some() {
                        col.write_tombstone(&id, None)?;
                        in_transaction(conn, |tx| col.forget_cursor(tx, &id))?;
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = outcome {
            col.on_problem(format!("{}{id}: {e}", C::LABEL));
        }
    }
}

/// One sync pass over `root`. Safe to repeat: with nothing changed it writes nothing.
pub fn sync_pass(conn: &Connection, root: &Path, include_audio: bool, recordings: &Path) -> AppResult<PassReport> {
    sync_pass_as(conn, root, include_audio, recordings, &this_device())
}

fn sync_pass_as(
    conn: &Connection,
    root: &Path,
    include_audio: bool,
    recordings: &Path,
    me: &DeviceInfo,
) -> AppResult<PassReport> {
    if !root.is_dir() {
        return Err(format!("The sync folder {} isn't available.", root.display()).into());
    }
    let mut report = PassReport::default();
    devices::sync_devices(conn, root, me, &mut report.problems)?;
    meetings::sync_meetings(conn, root, include_audio, recordings, me, &mut report)?;
    dictations::sync_dictations(conn, root, recordings, me, &mut report)?;
    Ok(report)
}

// ── Folder switch journal ────────────────────────────────────────────────────

/// Written before a folder switch clears sync state, and removed once
/// sync.json names the new folder. The next start or sync pass finishes the
/// switch if this file is still here. State is cleared only while it exists.
#[derive(Serialize, Deserialize)]
struct PendingSyncFolder {
    folder: Option<String>,
    include_audio: bool,
}

fn pending_sync_folder_path() -> AppResult<PathBuf> {
    Ok(crate::storage::app_data_root()?.join("sync-folder-pending.json"))
}

fn has_pending_sync_folder() -> bool {
    pending_sync_folder_path().is_ok_and(|p| p.is_file())
}

fn switch_sync_folder(conn: &Connection, folder: Option<String>, include_audio: bool) -> AppResult<()> {
    let pending = PendingSyncFolder { folder, include_audio };
    let path = pending_sync_folder_path()?;
    write_atomic(&path, &serde_json::to_vec(&pending)?)?;
    finish_pending_sync_folder(conn)
}

fn finish_pending_sync_folder(conn: &Connection) -> AppResult<()> {
    let path = pending_sync_folder_path()?;
    if !path.is_file() {
        return Ok(());
    }
    let pending: PendingSyncFolder = serde_json::from_slice(&std::fs::read(&path)?)?;
    let config = SyncConfig {
        folder: pending.folder,
        include_audio: pending.include_audio,
    };
    // Already saved to this folder: a pass may have run or include_audio may
    // have changed since. Don't wipe cursors or revert include_audio.
    let current = load_config().folder;
    if current != config.folder {
        in_transaction(conn, |tx| {
            // The cursors here are the folder passes ran against until now.
            if let Some(current) = &current {
                set_cursor_folder(tx, current)?;
            }
            // Turning syncing off, or back on for the folder the cursors are
            // for, keeps them: without them every meeting that differs would
            // be taken from the folder and meetings deleted here meanwhile
            // would come back. Only a different folder starts fresh.
            if let Some(next) = &config.folder {
                if cursor_folder(tx)?.as_deref() != Some(next.as_str()) {
                    clear_sync_cursors(tx)?;
                    set_cursor_folder(tx, next)?;
                }
            }
            Ok(())
        })?;
        save_config(&config)?;
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Finishes a folder switch the app was stopped in the middle of.
pub fn recover_pending_sync_folder() {
    let result = (|| -> AppResult<()> {
        if !has_pending_sync_folder() {
            return Ok(());
        }
        finish_pending_sync_folder(&crate::commands::meetings::open_connection()?)
    })();
    if let Err(e) = result {
        log::warn!("[SYNC] Could not finish switching sync folders: {e}");
    }
}

// ── Snapshot & backup helpers ────────────────────────────────────────────────

fn columns_of(conn: &Connection, table: &str) -> AppResult<Vec<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn table_present(conn: &Connection, table: &str) -> AppResult<bool> {
    match conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
        [table],
        |_| Ok(()),
    ) {
        Ok(()) => Ok(true),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// The computers table, including the color column added after the first version.
pub(super) fn ensure_sync_devices(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sync_devices (
            id       TEXT PRIMARY KEY,
            name     TEXT NOT NULL,
            platform TEXT NOT NULL
        );",
    )?;
    match conn.execute("ALTER TABLE sync_devices ADD COLUMN color TEXT", []) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().to_lowercase().contains("duplicate column") => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Names rows made on this computer and drops this computer's sync cursors,
/// so a copy of the database can be opened somewhere else.
pub fn prepare_snapshot(conn: &Connection) -> AppResult<()> {
    let me = this_device();
    for table in ["meetings", "transcriptions"] {
        if columns_of(conn, table)?.iter().any(|c| c == "origin_device") {
            conn.execute(
                &format!("UPDATE {table} SET origin_device=?1 WHERE origin_device IS NULL OR origin_device=''"),
                [&me.id],
            )?;
        }
    }
    ensure_sync_devices(conn)?;
    conn.execute(
        "INSERT OR IGNORE INTO sync_devices(id,name,platform) VALUES(?1,?2,?3)",
        [&me.id, &me.name, &me.platform],
    )?;
    clear_sync_cursors(conn)
}

/// The folder the sync cursors in this database belong to, if recorded.
fn cursor_folder(conn: &Connection) -> AppResult<Option<String>> {
    if !table_present(conn, "sync_cursor_folder")? {
        return Ok(None);
    }
    match conn.query_row("SELECT folder FROM sync_cursor_folder WHERE id=1", [], |r| r.get(0)) {
        Ok(folder) => Ok(Some(folder)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn set_cursor_folder(conn: &Connection, folder: &str) -> AppResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sync_cursor_folder (
            id     INTEGER PRIMARY KEY CHECK (id = 1),
            folder TEXT NOT NULL
        );",
    )?;
    conn.execute(
        "INSERT INTO sync_cursor_folder(id,folder) VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET folder=?1",
        [folder],
    )?;
    Ok(())
}

/// Forgets which folder this database was syncing with.
pub fn clear_sync_cursors(conn: &Connection) -> AppResult<()> {
    for table in ["meeting_sync_state", "dictation_sync_state", "sync_cursor_folder"] {
        if table_present(conn, table)? {
            conn.execute(&format!("DELETE FROM {table}"), [])?;
        }
    }
    Ok(())
}

/// Copies computer names the destination doesn't already have. A missing table
/// leaves the destination as it was.
pub fn merge_device_rows(src: &Connection, dst: &Connection) -> AppResult<()> {
    if !table_present(src, "sync_devices")? {
        return Ok(());
    }
    ensure_sync_devices(dst)?;
    let src_cols = columns_of(src, "sync_devices")?;
    let dst_cols = columns_of(dst, "sync_devices")?;
    let cols: Vec<&str> = ["id", "name", "platform", "color"]
        .into_iter()
        .filter(|c| src_cols.iter().any(|s| s == c) && dst_cols.iter().any(|s| s == c))
        .collect();
    if !cols.contains(&"id") {
        return Ok(());
    }
    let select = format!("SELECT {} FROM sync_devices", cols.join(","));
    let insert = format!(
        "INSERT OR IGNORE INTO sync_devices ({}) VALUES ({})",
        cols.join(","),
        vec!["?"; cols.len()].join(",")
    );
    let mut stmt = src.prepare(&select)?;
    let rows = stmt.query_map([], |row| {
        (0..cols.len())
            .map(|i| row.get::<_, rusqlite::types::Value>(i))
            .collect::<Result<Vec<_>, _>>()
    })?;
    for values in rows {
        dst.execute(&insert, rusqlite::params_from_iter(values?))?;
    }
    Ok(())
}

/// What an add-restore changed, in the same shape a sync pass reports.
pub fn restore_synced(meeting_ids: Vec<i64>, dictations_added: usize) -> PassReport {
    PassReport {
        changed_ids: meeting_ids,
        dictations_received: dictations_added,
        changed_dictations: dictations_added > 0,
        ..Default::default()
    }
}

#[path = "meeting_sync_runtime.rs"]
pub(crate) mod runtime;
pub use runtime::{
    get_meeting_sync, rename_sync_device, request_sync, set_meeting_sync, set_sync_device_color, start_background_sync,
    sync_meetings_now, use_folder, SyncStatus,
};

#[path = "meeting_sync_meetings.rs"]
mod meetings;
#[cfg(test)]
use meetings::{local_doc_for_hash, read_local, sync_meetings_from};
pub use meetings::{AudioRef, BookmarkDoc, Bundle, MeetingDoc, TurnDoc, WordsDoc};

#[path = "meeting_sync_devices.rs"]
mod devices;
#[path = "meeting_sync_dictations.rs"]
mod dictations;
pub use devices::{this_device, DeviceInfo};
pub(crate) use dictations::is_sync_id;

#[cfg(test)]
#[path = "meeting_sync_tests.rs"]
mod tests;
