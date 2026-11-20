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
//! Files a sync tool hasn't finished, conflict copies and anything else it
//! didn't write are ignored.
use crate::error::{AppError, AppResult};
use crate::lock::Recover as _;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter};

/// Bumped when the bundle layout changes incompatibly; newer bundles are left alone.
const SCHEMA_VERSION: u32 = 1;
const MEETING_FILE: &str = "meeting.json";
const DELETED_FILE: &str = "deleted.json";
/// How often the folder is checked when nothing asks sooner.
const INTERVAL: Duration = Duration::from_secs(60);

// ── Bundle format ────────────────────────────────────────────────────────────

/// What `meeting.json` holds. `meeting` is the part that's compared; the rest
/// says who wrote it and when.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Bundle {
    pub schema_version: u32,
    pub session_id: String,
    pub updated_at: String,
    pub device: String,
    pub meeting: MeetingDoc,
}

/// A meeting as every computer can store it: no file paths, database ids or
/// undo history, which only mean something on the computer that has them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MeetingDoc {
    pub title: String,
    pub platform: String,
    pub app_name: String,
    pub url: String,
    pub created_at: String,
    pub duration_ms: i64,
    pub transcript_raw: String,
    pub summary: Option<String>,
    pub action_items: Option<String>,
    pub category: String,
    pub speaker_count: i64,
    pub reviewed: bool,
    pub transcription_model: Option<String>,
    pub parts: i64,
    pub tags: Vec<String>,
    pub turns: Vec<TurnDoc>,
    pub bookmarks: Vec<BookmarkDoc>,
    pub audio: Option<AudioRef>,
    /// The computer that recorded it (see `devices`).
    #[serde(default)]
    pub origin_device: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TurnDoc {
    pub speaker_id: String,
    pub speaker_name: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub channel: i64,
    pub text: String,
    /// Align's word timings, when this computer has them for the recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<WordsDoc>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WordsDoc {
    pub language: String,
    /// The JSON Align stored, kept as text so it round-trips exactly.
    pub words: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BookmarkDoc {
    pub id: String,
    pub at_ms: i64,
    pub label: String,
    pub created_at: String,
}

/// The recording beside `meeting.json`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AudioRef {
    pub file: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Tombstone {
    schema_version: u32,
    session_id: String,
    deleted_at: String,
    device: String,
}

fn fingerprint(doc: &MeetingDoc) -> String {
    hex(&Sha256::digest(serde_json::to_vec(doc).unwrap_or_default()))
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
    write_atomic(&path, &serde_json::to_vec_pretty(config).map_err(|e| e.to_string())?)
}

/// Saves `value` under `conflicts/` so the version that lost isn't gone.
fn keep_conflict_file<T: Serialize>(root: &Path, name: &str, value: &T) {
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    if let Ok(bytes) = serde_json::to_vec_pretty(value) {
        let _ = write_atomic(&root.join("conflicts").join(format!("{name}-{stamp}.json")), &bytes);
    }
}

// ── Files ────────────────────────────────────────────────────────────────────

/// Writes through a hidden temporary file and renames it into place, so a
/// sync tool never picks up half a file.
fn write_atomic(path: &Path, bytes: &[u8]) -> AppResult<()> {
    let dir = path.parent().ok_or("Invalid sync path")?;
    std::fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".taurscribe-{:016x}.tmp", rand::random::<u64>()));
    let result = std::fs::write(&temp, bytes).and_then(|()| std::fs::rename(&temp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    Ok(result?)
}

fn copy_atomic(from: &Path, to: &Path) -> AppResult<()> {
    let dir = to.parent().ok_or("Invalid sync path")?;
    std::fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".taurscribe-{:016x}.tmp", rand::random::<u64>()));
    let result = std::fs::copy(from, &temp).and_then(|_| std::fs::rename(&temp, to));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map(|_| ()).map_err(AppError::from)
}

/// A meeting's raw WAV is replaced by a small WebM copy right after it's
/// saved; wait for that instead of copying about a gigabyte an hour.
fn fresh_wav(path: &Path) -> bool {
    let is_wav = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("wav"));
    is_wav
        && std::fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(600))
}

fn sha256_file(path: &Path) -> AppResult<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// Size and modified time: changes when the file does, cheap to read.
fn file_key(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{}:{}:{modified}", path.display(), meta.len()))
}

// ── Sync state ───────────────────────────────────────────────────────────────

fn ensure_state_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meeting_sync_state (
            session_id  TEXT PRIMARY KEY,
            local_hash  TEXT NOT NULL,
            remote_hash TEXT NOT NULL,
            audio_key   TEXT,
            audio_sha   TEXT,
            synced_at   TEXT NOT NULL
        );",
    )?;
    Ok(())
}

#[derive(Clone, Debug)]
struct State {
    local_hash: String,
    remote_hash: String,
    audio_key: Option<String>,
    audio_sha: Option<String>,
}

fn load_state(conn: &Connection) -> AppResult<HashMap<String, State>> {
    let mut stmt =
        conn.prepare("SELECT session_id,local_hash,remote_hash,audio_key,audio_sha FROM meeting_sync_state")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            State {
                local_hash: r.get(1)?,
                remote_hash: r.get(2)?,
                audio_key: r.get(3)?,
                audio_sha: r.get(4)?,
            },
        ))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn save_state(conn: &Connection, session_id: &str, state: &State) -> AppResult<()> {
    conn.execute(
        "INSERT INTO meeting_sync_state(session_id,local_hash,remote_hash,audio_key,audio_sha,synced_at)
         VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(session_id) DO UPDATE SET local_hash=?2,remote_hash=?3,audio_key=?4,audio_sha=?5,synced_at=?6",
        params![
            session_id,
            state.local_hash,
            state.remote_hash,
            state.audio_key,
            state.audio_sha,
            chrono::Utc::now().to_rfc3339()
        ],
    )?;
    Ok(())
}

fn forget_state(conn: &Connection, session_id: &str) -> AppResult<()> {
    conn.execute("DELETE FROM meeting_sync_state WHERE session_id=?1", [session_id])?;
    Ok(())
}

/// Starting over with another folder: nothing synced there yet.
fn clear_state(conn: &Connection) -> AppResult<()> {
    ensure_state_schema(conn)?;
    conn.execute("DELETE FROM meeting_sync_state", [])?;
    Ok(())
}

// ── Reading this computer's meetings ─────────────────────────────────────────

struct Local {
    id: i64,
    doc: MeetingDoc,
    audio_path: Option<PathBuf>,
}

/// The audio fingerprint for `path`, reusing the cached one while the file is unchanged.
fn local_audio_ref(path: &Path, cached: Option<&State>) -> Option<(AudioRef, String)> {
    let key = file_key(path)?;
    let size = std::fs::metadata(path).ok()?.len();
    let sha = match cached
        .filter(|s| s.audio_key.as_deref() == Some(&key))
        .and_then(|s| s.audio_sha.clone())
    {
        Some(sha) => sha,
        None => sha256_file(path).ok()?,
    };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()) && e.len() <= 5)
        .unwrap_or_else(|| "audio".into());
    Some((
        AudioRef {
            file: format!("audio.{ext}"),
            size,
            sha256: sha,
        },
        key,
    ))
}

/// This computer's meetings by session id; `only` reads just one.
fn read_local(conn: &Connection, only: Option<&str>, me: &str) -> AppResult<BTreeMap<String, Local>> {
    let mut out = BTreeMap::new();
    let mut stmt = conn.prepare(
        "SELECT id,session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,transcript_raw,
                summary,action_items,category,speaker_count,reviewed,transcription_model,parts,origin_device
         FROM meetings WHERE ?1 IS NULL OR session_id=?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([only], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(8)?,
            MeetingDoc {
                title: r.get(2)?,
                platform: r.get(3)?,
                app_name: r.get(4)?,
                url: r.get(5)?,
                created_at: r.get(6)?,
                duration_ms: r.get(7)?,
                transcript_raw: r.get(9)?,
                summary: r.get(10)?,
                action_items: r.get(11)?,
                category: r.get(12)?,
                speaker_count: r.get(13)?,
                reviewed: r.get::<_, i64>(14)? != 0,
                transcription_model: r.get(15)?,
                parts: r.get::<_, Option<i64>>(16)?.unwrap_or(1),
                tags: Vec::new(),
                turns: Vec::new(),
                bookmarks: Vec::new(),
                audio: None,
                // Made before devices were tracked, or here: this computer.
                origin_device: Some(r.get::<_, Option<String>>(17)?.unwrap_or_else(|| me.to_string())),
            },
        ))
    })?;
    let rows: Vec<_> = rows.collect::<Result<_, _>>()?;
    let mut tags_stmt = conn.prepare("SELECT tag FROM meeting_tags WHERE meeting_id=?1 ORDER BY tag")?;
    let mut turns_stmt = conn.prepare(
        "SELECT id,speaker_id,speaker_name,start_ms,end_ms,channel,text FROM meeting_turns
         WHERE meeting_id=?1 ORDER BY start_ms,id",
    )?;
    let mut marks_stmt =
        conn.prepare("SELECT id,at_ms,label,created_at FROM meeting_bookmarks WHERE meeting_id=?1 ORDER BY at_ms,id")?;
    let mut words_stmt = conn.prepare(
        "SELECT t.id,a.language,a.words FROM meeting_turns t JOIN meeting_word_timings a ON a.turn_id=t.id
         WHERE t.meeting_id=?1 AND a.text=t.text AND a.start_ms=t.start_ms AND a.end_ms=t.end_ms AND a.audio_key=?2",
    )?;
    for (id, session_id, audio_path, mut doc) in rows {
        doc.tags = tags_stmt.query_map([id], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let audio_path = audio_path.map(PathBuf::from).filter(|p| p.is_file());
        let words: HashMap<i64, WordsDoc> = match audio_path.as_ref().and_then(|p| super_audio_key(p)) {
            Some(key) => words_stmt
                .query_map(params![id, key], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        WordsDoc {
                            language: r.get(1)?,
                            words: r.get(2)?,
                        },
                    ))
                })?
                .collect::<Result<_, _>>()?,
            None => HashMap::new(),
        };
        doc.turns = turns_stmt
            .query_map([id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    TurnDoc {
                        speaker_id: r.get(1)?,
                        speaker_name: r.get(2)?,
                        start_ms: r.get(3)?,
                        end_ms: r.get(4)?,
                        channel: r.get(5)?,
                        text: r.get(6)?,
                        words: None,
                    },
                ))
            })?
            .map(|row| {
                row.map(|(turn_id, mut turn)| {
                    turn.words = words.get(&turn_id).cloned();
                    turn
                })
            })
            .collect::<Result<_, _>>()?;
        doc.bookmarks = marks_stmt
            .query_map([id], |r| {
                Ok(BookmarkDoc {
                    id: r.get(0)?,
                    at_ms: r.get(1)?,
                    label: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        out.insert(session_id, Local { id, doc, audio_path });
    }
    Ok(out)
}

/// The key Align stored word timings under for this recording.
fn super_audio_key(path: &Path) -> Option<String> {
    crate::commands::align::audio_key(&path.to_string_lossy()).ok()
}

// ── Reading the folder ───────────────────────────────────────────────────────

enum Remote {
    Meeting(Box<Bundle>),
    Deleted,
}

/// Every bundle in the folder. Unreadable ones are reported, not fatal.
fn read_folder(root: &Path, problems: &mut Vec<String>) -> BTreeMap<String, (PathBuf, Remote)> {
    let mut out = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(root.join("meetings")) else {
        return out;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !dir.is_dir() || name.starts_with('.') {
            continue;
        }
        let meeting = dir.join(MEETING_FILE);
        let deleted = dir.join(DELETED_FILE);
        if meeting.is_file() {
            match std::fs::read(&meeting)
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<Bundle>(&b).map_err(|e| e.to_string()))
            {
                Ok(bundle) if bundle.schema_version > SCHEMA_VERSION => {
                    problems.push(format!("{name}: made by a newer Taurscribe; update to sync it"))
                }
                Ok(bundle) if bundle_dir_name(&bundle.session_id) != name => {
                    problems.push(format!("{name}: its meeting.json belongs to another folder"))
                }
                Ok(bundle) => {
                    out.insert(bundle.session_id.clone(), (dir, Remote::Meeting(Box::new(bundle))));
                }
                // Often a sync still in progress; the next pass tries again.
                Err(e) => problems.push(format!("{name}: couldn't read meeting.json ({e})")),
            }
        } else if deleted.is_file() {
            if let Some(t) = std::fs::read(&deleted)
                .ok()
                .and_then(|b| serde_json::from_slice::<Tombstone>(&b).ok())
            {
                if bundle_dir_name(&t.session_id) == name {
                    out.insert(t.session_id, (dir, Remote::Deleted));
                }
            }
        }
    }
    out
}

// ── Writing ──────────────────────────────────────────────────────────────────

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

struct Pass<'a> {
    conn: &'a Connection,
    root: &'a Path,
    include_audio: bool,
    device: String,
    recordings: PathBuf,
}

impl Pass<'_> {
    fn write_bundle(
        &self,
        session_id: &str,
        local: &Local,
        cached: Option<&State>,
        previous: Option<&Bundle>,
    ) -> AppResult<State> {
        let dir = self.root.join("meetings").join(bundle_dir_name(session_id));
        let mut doc = local.doc.clone();
        let mut audio_key = None;
        let mut audio_sha = None;
        match local
            .audio_path
            .as_deref()
            .filter(|p| self.include_audio && !fresh_wav(p))
            .and_then(|p| local_audio_ref(p, cached).map(|r| (p, r)))
        {
            Some((path, (audio, key))) => {
                let target = dir.join(&audio.file);
                let current = previous.and_then(|b| b.meeting.audio.as_ref());
                if current != Some(&audio) || !target.is_file() {
                    copy_atomic(path, &target)?;
                }
                audio_key = Some(key);
                audio_sha = Some(audio.sha256.clone());
                doc.audio = Some(audio);
            }
            // No recording here (or recordings aren't synced): keep the one
            // another computer put in the folder.
            None => doc.audio = previous.and_then(|b| b.meeting.audio.clone()),
        }
        let bundle = Bundle {
            schema_version: SCHEMA_VERSION,
            session_id: session_id.to_string(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            device: self.device.clone(),
            meeting: doc,
        };
        write_atomic(
            &dir.join(MEETING_FILE),
            &serde_json::to_vec_pretty(&bundle).map_err(|e| e.to_string())?,
        )?;
        let _ = std::fs::remove_file(dir.join(DELETED_FILE));
        remove_stale_audio(&dir, bundle.meeting.audio.as_ref());
        Ok(State {
            local_hash: fingerprint(&local_doc_for_hash(&local.doc)),
            remote_hash: fingerprint(&bundle.meeting),
            audio_key,
            audio_sha,
        })
    }

    fn write_tombstone(&self, session_id: &str, dir: Option<&Path>) -> AppResult<()> {
        let dir = dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.root.join("meetings").join(bundle_dir_name(session_id)));
        let tombstone = Tombstone {
            schema_version: SCHEMA_VERSION,
            session_id: session_id.to_string(),
            deleted_at: chrono::Utc::now().to_rfc3339(),
            device: self.device.clone(),
        };
        write_atomic(
            &dir.join(DELETED_FILE),
            &serde_json::to_vec_pretty(&tombstone).map_err(|e| e.to_string())?,
        )?;
        let _ = std::fs::remove_file(dir.join(MEETING_FILE));
        remove_stale_audio(&dir, None);
        Ok(())
    }

    /// Keeps the version that lost a conflict, so nothing is silently gone.
    fn keep_conflict(&self, bundle: &Bundle) {
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
        let path = self
            .root
            .join("conflicts")
            .join(format!("{}-{stamp}.json", bundle_dir_name(&bundle.session_id)));
        if let Ok(bytes) = serde_json::to_vec_pretty(bundle) {
            let _ = write_atomic(&path, &bytes);
        }
    }

    /// The bundle's recording, when it's fully there. A sync tool may still be
    /// copying it; then the meeting comes in without it and gets it later.
    fn bundle_audio(&self, dir: &Path, bundle: &Bundle) -> Option<PathBuf> {
        let audio = bundle.meeting.audio.as_ref().filter(|_| self.include_audio)?;
        if audio.file.contains(['/', '\\']) || audio.file.starts_with('.') {
            return None;
        }
        let path = dir.join(&audio.file);
        (std::fs::metadata(&path).ok()?.len() == audio.size).then_some(path)
    }

    /// Copies the bundle's recording into this computer's recordings folder.
    fn take_audio(&self, dir: &Path, bundle: &Bundle) -> Option<(PathBuf, State)> {
        let source = self.bundle_audio(dir, bundle)?;
        let audio = bundle.meeting.audio.as_ref()?;
        if sha256_file(&source).ok()? != audio.sha256 {
            return None;
        }
        let ext = audio.file.rsplit('.').next().unwrap_or("audio");
        let target = self
            .recordings
            .join("audio")
            .join(format!("synced_{}.{ext}", bundle_dir_name(&bundle.session_id)));
        copy_atomic(&source, &target).ok()?;
        let key = file_key(&target);
        Some((
            target,
            State {
                local_hash: String::new(),
                remote_hash: String::new(),
                audio_key: key,
                audio_sha: Some(audio.sha256.clone()),
            },
        ))
    }

    /// Adds the bundle's meeting, or replaces this computer's copy with it.
    fn apply(&self, dir: &Path, bundle: &Bundle, existing: Option<&Local>) -> AppResult<(i64, State)> {
        let doc = &bundle.meeting;
        // Keep a recording this computer already has when it's the same one.
        let same_audio = existing.and_then(|l| {
            let path = l.audio_path.as_ref()?;
            let (audio, key) = local_audio_ref(path, None)?;
            (Some(&audio) == doc.audio.as_ref()).then(|| (path.clone(), key, audio.sha256))
        });
        let (audio_path, mut state) = match same_audio {
            Some((path, key, sha)) => (
                Some(path),
                State {
                    local_hash: String::new(),
                    remote_hash: String::new(),
                    audio_key: Some(key),
                    audio_sha: Some(sha),
                },
            ),
            None => match self.take_audio(dir, bundle) {
                Some((path, state)) => (Some(path), state),
                // Keep this computer's recording until the bundle's has arrived.
                None => {
                    let kept = existing.and_then(|l| l.audio_path.clone());
                    let fingerprint = kept.as_deref().and_then(|p| local_audio_ref(p, None));
                    (
                        kept,
                        State {
                            local_hash: String::new(),
                            remote_hash: String::new(),
                            audio_key: fingerprint.as_ref().map(|(_, k)| k.clone()),
                            audio_sha: fingerprint.map(|(a, _)| a.sha256),
                        },
                    )
                }
            },
        };
        let audio_text = audio_path.as_ref().map(|p| p.to_string_lossy().into_owned());
        let tx = self.conn.unchecked_transaction()?;
        let id = match existing {
            Some(local) => {
                tx.execute(
                    "UPDATE meetings SET title=?2,platform=?3,app_name=?4,url=?5,created_at=?6,duration_ms=?7,
                     audio_path=?8,transcript_raw=?9,summary=?10,action_items=?11,category=?12,speaker_count=?13,
                     reviewed=?14,transcription_model=?15,parts=?16,origin_device=?17 WHERE id=?1",
                    params![
                        local.id,
                        doc.title,
                        doc.platform,
                        doc.app_name,
                        doc.url,
                        doc.created_at,
                        doc.duration_ms,
                        audio_text,
                        doc.transcript_raw,
                        doc.summary,
                        doc.action_items,
                        doc.category,
                        doc.speaker_count,
                        doc.reviewed as i64,
                        doc.transcription_model,
                        doc.parts,
                        doc.origin_device
                    ],
                )?;
                // Undo history and clip choices refer to the turns being replaced.
                tx.execute("DELETE FROM meeting_speaker_merges WHERE meeting_id=?1", [local.id])?;
                local.id
            }
            None => {
                tx.execute(
                    "INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,
                     transcript_raw,summary,action_items,category,speaker_count,reviewed,transcription_model,parts,origin_device)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
                    params![
                        bundle.session_id,
                        doc.title,
                        doc.platform,
                        doc.app_name,
                        doc.url,
                        doc.created_at,
                        doc.duration_ms,
                        audio_text,
                        doc.transcript_raw,
                        doc.summary,
                        doc.action_items,
                        doc.category,
                        doc.speaker_count,
                        doc.reviewed as i64,
                        doc.transcription_model,
                        doc.parts,
                        doc.origin_device
                    ],
                )?;
                tx.last_insert_rowid()
            }
        };
        // Speakers' playback clips stay on the turns that keep their speaker.
        let mut clips: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
        {
            let mut stmt = tx.prepare(
                "SELECT speaker_id,snippet_path,candidate_snippets FROM meeting_turns WHERE meeting_id=?1 AND snippet_path IS NOT NULL",
            )?;
            for row in stmt.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)))? {
                let (speaker, snippet, candidates) = row?;
                clips.entry(speaker).or_insert((snippet, candidates));
            }
        }
        tx.execute(
            "DELETE FROM meeting_word_timings WHERE turn_id IN (SELECT id FROM meeting_turns WHERE meeting_id=?1)",
            [id],
        )?;
        tx.execute("DELETE FROM meeting_turns WHERE meeting_id=?1", [id])?;
        tx.execute("DELETE FROM meeting_tags WHERE meeting_id=?1", [id])?;
        tx.execute("DELETE FROM meeting_bookmarks WHERE meeting_id=?1", [id])?;
        let words_key = audio_path.as_deref().and_then(super_audio_key);
        for turn in &doc.turns {
            let (snippet, candidates) = clips.get(&turn.speaker_id).cloned().unwrap_or((None, None));
            tx.execute(
                "INSERT INTO meeting_turns(meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text,snippet_path,candidate_snippets)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![id, turn.speaker_id, turn.speaker_name, turn.start_ms, turn.end_ms, turn.channel, turn.text, snippet, candidates],
            )?;
            if let (Some(words), Some(key)) = (&turn.words, &words_key) {
                tx.execute(
                    "INSERT OR REPLACE INTO meeting_word_timings(turn_id,text,start_ms,end_ms,audio_key,language,words)
                     VALUES(?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        tx.last_insert_rowid(),
                        turn.text,
                        turn.start_ms,
                        turn.end_ms,
                        key,
                        words.language,
                        words.words
                    ],
                )?;
            }
        }
        for tag in &doc.tags {
            tx.execute(
                "INSERT OR IGNORE INTO meeting_tags(meeting_id,tag) VALUES(?1,?2)",
                params![id, tag],
            )?;
        }
        for mark in &doc.bookmarks {
            tx.execute(
                "INSERT OR REPLACE INTO meeting_bookmarks(id,meeting_id,recording_path,at_ms,label,created_at)
                 VALUES(?1,?2,NULL,?3,?4,?5)",
                params![mark.id, id, mark.at_ms, mark.label, mark.created_at],
            )?;
        }
        tx.commit()?;
        // A replaced recording this computer had is no longer used.
        if let (Some(old), Some(new)) = (existing.and_then(|l| l.audio_path.as_ref()), audio_path.as_ref()) {
            if old != new {
                let _ = std::fs::remove_file(old);
            }
        }
        state.remote_hash = fingerprint(doc);
        Ok((id, state))
    }
}

/// The local fingerprint leaves out the recording reference: whether this
/// computer has the file is not an edit.
fn local_doc_for_hash(doc: &MeetingDoc) -> MeetingDoc {
    MeetingDoc {
        audio: None,
        ..doc.clone()
    }
}

fn remove_stale_audio(dir: &Path, keep: Option<&AudioRef>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("audio.") && keep.is_none_or(|a| a.file != name) {
            let _ = std::fs::remove_file(entry.path());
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
    ensure_state_schema(conn)?;
    std::fs::create_dir_all(root.join("meetings"))?;
    let pass = Pass {
        conn,
        root,
        include_audio,
        device: me.name.clone(),
        recordings: recordings.to_path_buf(),
    };
    let mut report = PassReport::default();
    devices::sync_devices(conn, root, me, &mut report.problems)?;
    let mut state = load_state(conn)?;
    let local = read_local(conn, None, &me.id)?;
    let remote = read_folder(root, &mut report.problems);
    let ids: BTreeSet<String> = local.keys().chain(remote.keys()).chain(state.keys()).cloned().collect();
    for sid in ids {
        let outcome = (|| -> AppResult<()> {
            let l = local.get(&sid);
            let r = remote.get(&sid);
            let s = state.get(&sid).cloned();
            match (l, r) {
                (Some(l), None) => {
                    let st = pass.write_bundle(&sid, l, s.as_ref(), None)?;
                    save_state(conn, &sid, &st)?;
                    report.exported += 1;
                }
                (Some(l), Some((dir, Remote::Meeting(b)))) => {
                    let lh = fingerprint(&local_doc_for_hash(&l.doc));
                    let bh = fingerprint(&b.meeting);
                    let (local_changed, remote_changed) = match &s {
                        Some(s) => (lh != s.local_hash, bh != s.remote_hash),
                        // Never synced from here: the folder's copy is the shared one.
                        None => (false, true),
                    };
                    if remote_changed && !local_changed {
                        if s.is_none() && local_doc_for_hash(&b.meeting) == local_doc_for_hash(&l.doc) {
                            let st = pass.write_bundle(&sid, l, None, Some(b))?;
                            save_state(conn, &sid, &st)?;
                            return Ok(());
                        }
                        if s.is_none() {
                            // Both had it before syncing here: keep this computer's version too.
                            pass.keep_conflict(&Bundle {
                                schema_version: SCHEMA_VERSION,
                                session_id: sid.clone(),
                                updated_at: chrono::Utc::now().to_rfc3339(),
                                device: pass.device.clone(),
                                meeting: l.doc.clone(),
                            });
                            report.conflicts += 1;
                        }
                        let (id, mut st) = pass.apply(dir, b, Some(l))?;
                        st.local_hash = local_hash_of(conn, &sid, &me.id)?;
                        save_state(conn, &sid, &st)?;
                        report.updated += 1;
                        report.changed_ids.push(id);
                    } else if local_changed {
                        if remote_changed {
                            pass.keep_conflict(b);
                            report.conflicts += 1;
                        }
                        let st = pass.write_bundle(&sid, l, s.as_ref(), Some(b))?;
                        save_state(conn, &sid, &st)?;
                        report.exported += 1;
                    } else if b
                        .meeting
                        .audio
                        .as_ref()
                        .is_some_and(|a| s.as_ref().and_then(|s| s.audio_sha.as_deref()) != Some(a.sha256.as_str()))
                        && pass.bundle_audio(dir, b).is_some()
                    {
                        // The recording finished syncing after the meeting came in.
                        let (id, mut st) = pass.apply(dir, b, Some(l))?;
                        st.local_hash = local_hash_of(conn, &sid, &me.id)?;
                        save_state(conn, &sid, &st)?;
                        report.changed_ids.push(id);
                    } else if pass.include_audio
                        && l.audio_path.as_deref().is_some_and(|p| {
                            !fresh_wav(p) && file_key(p) != s.as_ref().and_then(|s| s.audio_key.clone())
                        })
                    {
                        // This computer's recording is new to the folder: recordings
                        // were turned on, or a WAV was swapped for its small copy.
                        let st = pass.write_bundle(&sid, l, s.as_ref(), Some(b))?;
                        save_state(conn, &sid, &st)?;
                    }
                }
                (Some(l), Some((dir, Remote::Deleted))) => {
                    let lh = fingerprint(&local_doc_for_hash(&l.doc));
                    match &s {
                        Some(s) if lh == s.local_hash => {
                            crate::commands::meetings::delete_meeting_internal(conn, l.id)?;
                            forget_state(conn, &sid)?;
                            report.removed += 1;
                            report.removed_ids.push(l.id);
                        }
                        // Edited here after it was deleted elsewhere (or never synced
                        // from here): keep it, and bring it back for everyone.
                        _ => {
                            let st = pass.write_bundle(&sid, l, s.as_ref(), None)?;
                            let _ = dir;
                            save_state(conn, &sid, &st)?;
                            report.exported += 1;
                        }
                    }
                }
                (None, Some((dir, Remote::Meeting(b)))) => match &s {
                    // Deleted here since the last pass, unless edited elsewhere since.
                    Some(s) if fingerprint(&b.meeting) == s.remote_hash => {
                        pass.write_tombstone(&sid, Some(dir))?;
                        forget_state(conn, &sid)?;
                    }
                    _ => {
                        let (id, mut st) = pass.apply(dir, b, None)?;
                        st.local_hash = local_hash_of(conn, &sid, &me.id)?;
                        save_state(conn, &sid, &st)?;
                        report.imported += 1;
                        report.changed_ids.push(id);
                    }
                },
                (None, Some((_, Remote::Deleted))) => {
                    if s.is_some() {
                        forget_state(conn, &sid)?;
                    }
                }
                (None, None) => {
                    // Synced before, deleted here, and its bundle is gone too.
                    if s.is_some() {
                        pass.write_tombstone(&sid, None)?;
                        forget_state(conn, &sid)?;
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = outcome {
            report.problems.push(format!("{sid}: {e}"));
        }
        state.remove(&sid);
    }
    dictations::sync_dictations(conn, root, me, &mut report)?;
    Ok(report)
}

fn local_hash_of(conn: &Connection, session_id: &str, me: &str) -> AppResult<String> {
    let local = read_local(conn, Some(session_id), me)?;
    Ok(local
        .get(session_id)
        .map(|l| fingerprint(&local_doc_for_hash(&l.doc)))
        .unwrap_or_default())
}

// ── Background syncing and commands ──────────────────────────────────────────

#[derive(Serialize, Clone, Debug, Default)]
pub struct SyncStatus {
    pub folder: Option<String>,
    pub include_audio: bool,
    pub running: bool,
    pub last_sync: Option<String>,
    pub last_error: Option<String>,
    pub last_report: Option<PassReport>,
    /// This computer's name and id.
    pub device: String,
    pub device_id: String,
    /// Every computer sharing the folder, this one first.
    pub devices: Vec<DeviceInfo>,
}

struct Runtime {
    status: Mutex<SyncStatus>,
    wake: Mutex<bool>,
    signal: Condvar,
    /// One pass at a time.
    pass_lock: Mutex<()>,
}

fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        let config = load_config();
        Runtime {
            status: Mutex::new(SyncStatus {
                folder: config.folder,
                include_audio: config.include_audio,
                device: this_device().name,
                device_id: this_device().id,
                ..Default::default()
            }),
            wake: Mutex::new(false),
            signal: Condvar::new(),
            pass_lock: Mutex::new(()),
        }
    })
}

fn status() -> SyncStatus {
    with_devices(runtime().status.lock_or_recover().clone())
}

/// Adds the computers known here (names may have changed since).
fn with_devices(mut s: SyncStatus) -> SyncStatus {
    if let Ok(conn) = crate::commands::meetings::open_connection() {
        if let Ok(devices) = devices::known_devices(&conn, &this_device()) {
            s.devices = devices;
        }
    }
    s
}

/// Asks the background loop for a pass now.
pub fn request_sync() {
    let rt = runtime();
    *rt.wake.lock_or_recover() = true;
    rt.signal.notify_all();
}

fn run_pass(app: Option<&AppHandle>) -> SyncStatus {
    let rt = runtime();
    let _one = rt.pass_lock.lock_or_recover();
    let config = load_config();
    let Some(folder) = config.folder.clone() else {
        return status();
    };
    {
        let mut s = rt.status.lock_or_recover();
        s.running = true;
        s.folder = config.folder.clone();
        s.include_audio = config.include_audio;
    }
    if let Some(app) = app {
        let _ = app.emit(crate::events::MEETING_SYNC_STATUS, status());
    }
    let result = crate::commands::meetings::open_connection().and_then(|conn| {
        let recordings = crate::commands::meetings::get_meetings_dir()?;
        sync_pass(&conn, Path::new(&folder), config.include_audio, &recordings)
    });
    let snapshot = {
        let mut s = rt.status.lock_or_recover();
        s.running = false;
        match result {
            Ok(report) => {
                if report.exported
                    + report.imported
                    + report.updated
                    + report.removed
                    + report.dictations_sent
                    + report.dictations_received
                    + report.dictations_removed
                    > 0
                {
                    log::info!(
                        "[SYNC] wrote {}, added {}, updated {}, removed {}, conflicts {}",
                        report.exported,
                        report.imported,
                        report.updated,
                        report.removed,
                        report.conflicts
                    );
                }
                if let Some(app) = app.filter(|_| {
                    !report.changed_ids.is_empty() || !report.removed_ids.is_empty() || report.changed_dictations
                }) {
                    let _ = app.emit(crate::events::MEETINGS_SYNCED, &report);
                }
                s.last_sync = Some(chrono::Utc::now().to_rfc3339());
                s.last_error = None;
                s.last_report = Some(report);
            }
            Err(e) => {
                log::warn!("[SYNC] {e}");
                s.last_error = Some(e.to_string());
            }
        }
        s.clone()
    };
    let snapshot = with_devices(snapshot);
    if let Some(app) = app {
        let _ = app.emit(crate::events::MEETING_SYNC_STATUS, &snapshot);
    }
    snapshot
}

/// Syncs once a minute, and whenever [`request_sync`] asks, while a folder is set.
pub fn start_background_sync(app: AppHandle) {
    use tauri::Listener;
    // A meeting just finished saving: send it now rather than within the minute.
    app.listen(crate::events::MEETING_PROCESSING_COMPLETE, |_| request_sync());
    std::thread::spawn(move || {
        // Let startup settle before the first pass.
        std::thread::sleep(Duration::from_secs(5));
        loop {
            if load_config().folder.is_some() {
                run_pass(Some(&app));
            }
            let rt = runtime();
            let mut woke = rt.wake.lock_or_recover();
            if !*woke {
                woke = rt
                    .signal
                    .wait_timeout(woke, INTERVAL)
                    .map(|(g, _)| g)
                    .unwrap_or_else(|e| e.into_inner().0);
            }
            *woke = false;
        }
    });
}

#[tauri::command]
pub fn get_meeting_sync() -> SyncStatus {
    status()
}

/// Sets (or, with no folder, turns off) the sync folder. A new folder starts
/// fresh: this computer's meetings are written to it and its meetings come in.
#[tauri::command]
pub async fn set_meeting_sync(folder: Option<String>, include_audio: bool) -> AppResult<SyncStatus> {
    tauri::async_runtime::spawn_blocking(move || {
        let folder = folder.map(|f| f.trim().to_string()).filter(|f| !f.is_empty());
        if let Some(f) = &folder {
            let path = Path::new(f);
            if !path.is_absolute() || !path.is_dir() {
                return Err(AppError::from("Choose an existing folder to sync with."));
            }
            let data = crate::storage::app_data_root()?;
            if path.starts_with(&data) || data.starts_with(path) {
                return Err("Choose a folder outside Taurscribe's own data folder.".into());
            }
            let probe = path.join(format!(".taurscribe-write-test-{:08x}", rand::random::<u32>()));
            std::fs::write(&probe, b"ok").map_err(|e| format!("Taurscribe can't write to that folder: {e}"))?;
            let _ = std::fs::remove_file(probe);
        }
        let rt = runtime();
        let _one = rt.pass_lock.lock_or_recover();
        let previous = load_config();
        if previous.folder != folder {
            clear_state(&crate::commands::meetings::open_connection()?)?;
        }
        let config = SyncConfig {
            folder: folder.clone(),
            include_audio,
        };
        save_config(&config)?;
        let mut s = rt.status.lock_or_recover();
        s.folder = folder;
        s.include_audio = include_audio;
        if previous.folder != s.folder {
            s.last_sync = None;
            s.last_error = None;
            s.last_report = None;
        }
        Ok(s.clone())
    })
    .await?
    .inspect(|_| request_sync())
}

/// Renames a computer (this one or another) for every computer sharing the folder.
#[tauri::command]
pub async fn rename_sync_device(id: String, name: String) -> AppResult<SyncStatus> {
    tauri::async_runtime::spawn_blocking(move || {
        let folder = load_config().folder.ok_or("Turn on syncing to name computers.")?;
        devices::rename_device(
            &crate::commands::meetings::open_connection()?,
            Path::new(&folder),
            &id,
            &name,
            &this_device(),
        )?;
        Ok::<_, AppError>(status())
    })
    .await?
}

/// Gives a computer a color for every computer sharing the folder, so you can
/// tell where something was made at a glance; `None` uses the automatic one.
#[tauri::command]
pub async fn set_sync_device_color(id: String, color: Option<String>) -> AppResult<SyncStatus> {
    tauri::async_runtime::spawn_blocking(move || {
        let folder = load_config()
            .folder
            .ok_or("Turn on syncing to give computers colors.")?;
        devices::color_device(
            &crate::commands::meetings::open_connection()?,
            Path::new(&folder),
            &id,
            color.as_deref(),
            &this_device(),
        )?;
        Ok::<_, AppError>(status())
    })
    .await?
}

/// Points syncing at `folder` (one-click setup's shared folder), keeping the
/// recordings choice. A different folder starts fresh, as with the picker.
pub fn use_folder(folder: &Path) -> AppResult<()> {
    let rt = runtime();
    let _one = rt.pass_lock.lock_or_recover();
    let previous = load_config();
    let folder = Some(folder.to_string_lossy().into_owned());
    if previous.folder != folder {
        clear_state(&crate::commands::meetings::open_connection()?)?;
    }
    save_config(&SyncConfig {
        folder: folder.clone(),
        include_audio: previous.include_audio,
    })?;
    rt.status.lock_or_recover().folder = folder;
    drop(_one);
    request_sync();
    Ok(())
}

#[tauri::command]
pub async fn sync_meetings_now(app: AppHandle) -> AppResult<SyncStatus> {
    Ok(tauri::async_runtime::spawn_blocking(move || run_pass(Some(&app))).await?)
}

#[path = "meeting_sync_devices.rs"]
mod devices;
#[path = "meeting_sync_dictations.rs"]
mod dictations;
pub use devices::{this_device, DeviceInfo};

#[cfg(test)]
#[path = "meeting_sync_tests.rs"]
mod tests;
