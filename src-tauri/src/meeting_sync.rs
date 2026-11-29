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
use std::time::Duration;

/// Bumped when the bundle layout changes incompatibly; newer bundles are left alone.
const SCHEMA_VERSION: u32 = 1;
const MEETING_FILE: &str = "meeting.json";
const DELETED_FILE: &str = "deleted.json";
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
    /// Left out while false, so meetings that were never archived keep the
    /// fingerprint they had before archiving existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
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

fn fingerprint(doc: &MeetingDoc) -> AppResult<String> {
    Ok(hex(&Sha256::digest(serde_json::to_vec(doc)?)))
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
fn keep_conflict_file<T: Serialize>(root: &Path, name: &str, value: &T) -> AppResult<()> {
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let bytes = serde_json::to_vec_pretty(value)?;
    write_atomic(&root.join("conflicts").join(format!("{name}-{stamp}.json")), &bytes)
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
                summary,action_items,category,speaker_count,reviewed,transcription_model,parts,origin_device,archived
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
                archived: r.get::<_, i64>(18)? != 0,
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

/// Audio copied before the database transaction. `retire` is removed only after that transaction commits.
struct StagedMeeting {
    audio_path: Option<PathBuf>,
    state: State,
    retire: Option<PathBuf>,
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
            local_hash: fingerprint(&local_doc_for_hash(&local.doc))?,
            remote_hash: fingerprint(&bundle.meeting)?,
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
    fn keep_conflict(&self, bundle: &Bundle) -> AppResult<()> {
        keep_conflict_file(self.root, &bundle_dir_name(&bundle.session_id), bundle)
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

    /// Copies the bundle's recording (or keeps this computer's) before any database write.
    fn stage_meeting(&self, dir: &Path, bundle: &Bundle, existing: Option<&Local>) -> StagedMeeting {
        let doc = &bundle.meeting;
        // Keep a recording this computer already has when it's the same one.
        let same_audio = existing.and_then(|l| {
            let path = l.audio_path.as_ref()?;
            let (audio, key) = local_audio_ref(path, None)?;
            (Some(&audio) == doc.audio.as_ref()).then(|| (path.clone(), key, audio.sha256))
        });
        let (audio_path, state) = match same_audio {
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
        let retire = match (existing.and_then(|l| l.audio_path.clone()), &audio_path) {
            (Some(old), Some(new)) if &old != new => Some(old),
            _ => None,
        };
        StagedMeeting { audio_path, state, retire }
    }

    /// Replaces this meeting from `bundle` on the open transaction. Does not commit.
    fn replace_meeting(
        &self,
        tx: &Connection,
        bundle: &Bundle,
        existing: Option<&Local>,
        staged: &StagedMeeting,
    ) -> AppResult<i64> {
        let doc = &bundle.meeting;
        let audio_text = staged.audio_path.as_ref().map(|p| p.to_string_lossy().into_owned());
        let id = match existing {
            Some(local) => {
                tx.execute(
                    "UPDATE meetings SET title=?2,platform=?3,app_name=?4,url=?5,created_at=?6,duration_ms=?7,
                     audio_path=?8,transcript_raw=?9,summary=?10,action_items=?11,category=?12,speaker_count=?13,
                     reviewed=?14,transcription_model=?15,parts=?16,origin_device=?17,archived=?18 WHERE id=?1",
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
                        doc.origin_device,
                        doc.archived as i64
                    ],
                )?;
                // Undo history and clip choices refer to the turns being replaced.
                tx.execute("DELETE FROM meeting_speaker_merges WHERE meeting_id=?1", [local.id])?;
                local.id
            }
            None => {
                tx.execute(
                    "INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,
                     transcript_raw,summary,action_items,category,speaker_count,reviewed,transcription_model,parts,origin_device,archived)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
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
                        doc.origin_device,
                        doc.archived as i64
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
        let words_key = staged.audio_path.as_deref().and_then(super_audio_key);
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
        Ok(id)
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

struct FolderMeeting {
    dir: PathBuf,
    bundle: Bundle,
}

#[derive(Clone, Copy)]
enum Join {
    Meeting,
    Dictation,
}

enum RemoteDoc<T> {
    Here(T),
    Gone,
}

enum Quiet {
    Nothing,
    TakeRemote,
    WriteLocal,
}

enum Notice {
    Exported,
    Imported(i64),
    Updated(i64),
    Received(i64),
    Touched(i64),
    Removed(i64),
    Conflict,
}

enum Word {
    Notice(Notice),
    Problem(String),
}

fn in_transaction<T>(conn: &Connection, body: impl FnOnce(&Connection) -> AppResult<T>) -> AppResult<T> {
    let tx = conn.unchecked_transaction()?;
    let value = body(&*tx)?;
    tx.commit()?;
    Ok(value)
}

/// The five-way match meetings and dictations share. The folder write happens
/// before the transaction; the row (including archived) and the sync-state row
/// commit together.
#[allow(clippy::too_many_arguments)]
fn reconcile<L, R, S, P>(
    conn: &Connection,
    local: &BTreeMap<String, L>,
    remote: &BTreeMap<String, RemoteDoc<R>>,
    state: &HashMap<String, S>,
    join: Join,
    mut local_fp: impl FnMut(&L) -> AppResult<String>,
    mut remote_fp: impl FnMut(&R) -> AppResult<String>,
    stored_local: impl Fn(&S) -> &str,
    stored_remote: impl Fn(&S) -> &str,
    mut same: impl FnMut(&L, &R) -> bool,
    mut write_out: impl FnMut(&str, &L, Option<&R>, Option<&S>) -> AppResult<S>,
    mut save: impl FnMut(&Connection, &str, &S) -> AppResult<()>,
    mut forget: impl FnMut(&Connection, &str) -> AppResult<()>,
    mut tombstone: impl FnMut(&str, Option<&R>) -> AppResult<()>,
    mut prepare: impl FnMut(&str, &R, Option<&L>) -> AppResult<P>,
    mut apply: impl FnMut(&Connection, &str, &R, Option<&L>, &P) -> AppResult<(i64, S)>,
    mut cleanup: impl FnMut(&P),
    mut conflict_remote: impl FnMut(&str, &R) -> AppResult<()>,
    mut conflict_local: impl FnMut(&str, &L) -> AppResult<()>,
    mut remove_local: impl FnMut(&Connection, &str, &L) -> AppResult<i64>,
    mut on_quiet: impl FnMut(&str, &L, &R, Option<&S>) -> AppResult<Quiet>,
    mut pair: impl FnMut(&str, &str) -> S,
    mut tell: impl FnMut(Word),
    label: &str,
) {
    macro_rules! import_doc {
        ($id:expr, $doc:expr, $item:expr, $quiet:expr) => {{
            let item = $item;
            let prepared = prepare($id, $doc, item)?;
            let (row, _) = in_transaction(conn, |tx| {
                let (row, saved) = apply(tx, $id, $doc, item, &prepared)?;
                save(tx, $id, &saved)?;
                Ok((row, saved))
            })?;
            cleanup(&prepared);
            let had_local = item.is_some();
            tell(Word::Notice(match (join, $quiet, had_local) {
                (Join::Dictation, _, _) => Notice::Received(row),
                (Join::Meeting, true, _) => Notice::Touched(row),
                (Join::Meeting, false, true) => Notice::Updated(row),
                (Join::Meeting, false, false) => Notice::Imported(row),
            }));
        }};
    }

    let ids: BTreeSet<String> = local.keys().chain(remote.keys()).chain(state.keys()).cloned().collect();
    for id in ids {
        let outcome = (|| -> AppResult<()> {
            let have = local.get(&id);
            let folder = remote.get(&id);
            let cursor = state.get(&id);
            match (have, folder) {
                (Some(item), None) => {
                    let saved = write_out(&id, item, None, cursor)?;
                    in_transaction(conn, |tx| save(tx, &id, &saved))?;
                    tell(Word::Notice(Notice::Exported));
                }
                (Some(item), Some(RemoteDoc::Here(doc))) => {
                    let lh = local_fp(item)?;
                    let rh = remote_fp(doc)?;
                    let (local_changed, remote_changed) = match cursor {
                        Some(saved) => (lh != stored_local(saved), rh != stored_remote(saved)),
                        None => match join {
                            Join::Meeting => (false, true),
                            Join::Dictation => (false, lh != rh),
                        },
                    };
                    if remote_changed && !local_changed && matches!(join, Join::Meeting) {
                        if cursor.is_none() && same(item, doc) {
                            let saved = write_out(&id, item, Some(doc), cursor)?;
                            in_transaction(conn, |tx| save(tx, &id, &saved))?;
                            return Ok(());
                        }
                        if cursor.is_none() {
                            conflict_local(&id, item)?;
                            tell(Word::Notice(Notice::Conflict));
                        }
                        import_doc!(&id, doc, Some(item), false);
                    } else if local_changed {
                        if remote_changed {
                            conflict_remote(&id, doc)?;
                            tell(Word::Notice(Notice::Conflict));
                        }
                        let saved = write_out(&id, item, Some(doc), cursor)?;
                        in_transaction(conn, |tx| save(tx, &id, &saved))?;
                        tell(Word::Notice(Notice::Exported));
                    } else if remote_changed {
                        import_doc!(&id, doc, Some(item), false);
                    } else if cursor.is_none() && matches!(join, Join::Dictation) {
                        let saved = pair(&lh, &rh);
                        in_transaction(conn, |tx| save(tx, &id, &saved))?;
                    } else {
                        match on_quiet(&id, item, doc, cursor)? {
                            Quiet::Nothing => {}
                            Quiet::TakeRemote => {
                                import_doc!(&id, doc, Some(item), true);
                            }
                            Quiet::WriteLocal => {
                                let saved = write_out(&id, item, Some(doc), cursor)?;
                                in_transaction(conn, |tx| save(tx, &id, &saved))?;
                            }
                        }
                    }
                }
                (Some(item), Some(RemoteDoc::Gone)) => {
                    let lh = local_fp(item)?;
                    match cursor {
                        Some(saved) if lh == stored_local(saved) => {
                            let row = remove_local(conn, &id, item)?;
                            tell(Word::Notice(Notice::Removed(row)));
                        }
                        _ => {
                            let saved = write_out(&id, item, None, cursor)?;
                            in_transaction(conn, |tx| save(tx, &id, &saved))?;
                            tell(Word::Notice(Notice::Exported));
                        }
                    }
                }
                (None, Some(RemoteDoc::Here(doc))) => {
                    let rh = remote_fp(doc)?;
                    match cursor {
                        Some(saved) if rh == stored_remote(saved) => {
                            tombstone(&id, Some(doc))?;
                            in_transaction(conn, |tx| forget(tx, &id))?;
                        }
                        _ => {
                            import_doc!(&id, doc, None, false);
                        }
                    }
                }
                (None, Some(RemoteDoc::Gone)) => {
                    if cursor.is_some() {
                        in_transaction(conn, |tx| forget(tx, &id))?;
                    }
                }
                (None, None) => {
                    if cursor.is_some() {
                        tombstone(&id, None)?;
                        in_transaction(conn, |tx| forget(tx, &id))?;
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = outcome {
            tell(Word::Problem(format!("{label}{id}: {e}")));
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
    let state = load_state(conn)?;
    let local = read_local(conn, None, &me.id)?;
    let remote = read_folder(root, &mut report.problems);
    let remote_docs = remote
        .into_iter()
        .map(|(id, (dir, kind))| {
            (
                id,
                match kind {
                    Remote::Meeting(bundle) => RemoteDoc::Here(FolderMeeting { dir, bundle: *bundle }),
                    Remote::Deleted => RemoteDoc::Gone,
                },
            )
        })
        .collect();
    let pass = &pass;
    let me = me;
    reconcile(
        conn,
        &local,
        &remote_docs,
        &state,
        Join::Meeting,
        |item| fingerprint(&local_doc_for_hash(&item.doc)),
        |doc| fingerprint(&doc.bundle.meeting),
        |saved| saved.local_hash.as_str(),
        |saved| saved.remote_hash.as_str(),
        |item, doc| local_doc_for_hash(&item.doc) == local_doc_for_hash(&doc.bundle.meeting),
        move |id, item, remote, cached| pass.write_bundle(id, item, cached, remote.map(|r| &r.bundle)),
        |tx, id, saved| save_state(tx, id, saved),
        |tx, id| forget_state(tx, id),
        move |id, remote| pass.write_tombstone(id, remote.map(|r| r.dir.as_path())),
        move |_id, doc, local| Ok(pass.stage_meeting(&doc.dir, &doc.bundle, local)),
        move |tx, id, doc, local, staged| {
            let row = pass.replace_meeting(tx, &doc.bundle, local, staged)?;
            let mut saved = staged.state.clone();
            saved.local_hash = local_hash_of(tx, id, &me.id)?;
            saved.remote_hash = fingerprint(&doc.bundle.meeting)?;
            Ok((row, saved))
        },
        |staged| {
            if let Some(old) = &staged.retire {
                let _ = std::fs::remove_file(old);
            }
        },
        move |_id, doc| pass.keep_conflict(&doc.bundle),
        move |id, item| {
            pass.keep_conflict(&Bundle {
                schema_version: SCHEMA_VERSION,
                session_id: id.to_string(),
                updated_at: chrono::Utc::now().to_rfc3339(),
                device: pass.device.clone(),
                meeting: item.doc.clone(),
            })
        },
        |conn, id, item| {
            crate::commands::meetings::delete_meeting_internal(conn, item.id)?;
            in_transaction(conn, |tx| forget_state(tx, id))?;
            Ok(item.id)
        },
        move |_id, item, doc, cursor| {
            let Some(cursor) = cursor else {
                return Ok(Quiet::Nothing);
            };
            if doc
                .bundle
                .meeting
                .audio
                .as_ref()
                .is_some_and(|a| cursor.audio_sha.as_deref() != Some(a.sha256.as_str()))
                && pass.bundle_audio(&doc.dir, &doc.bundle).is_some()
            {
                return Ok(Quiet::TakeRemote);
            }
            if pass.include_audio
                && item.audio_path.as_deref().is_some_and(|path| {
                    !fresh_wav(path) && file_key(path) != cursor.audio_key.clone()
                })
            {
                return Ok(Quiet::WriteLocal);
            }
            Ok(Quiet::Nothing)
        },
        |local_hash, remote_hash| State {
            local_hash: local_hash.to_string(),
            remote_hash: remote_hash.to_string(),
            audio_key: None,
            audio_sha: None,
        },
        |word| match word {
            Word::Problem(problem) => report.problems.push(problem),
            Word::Notice(Notice::Exported) => report.exported += 1,
            Word::Notice(Notice::Imported(id)) => {
                report.imported += 1;
                report.changed_ids.push(id);
            }
            Word::Notice(Notice::Updated(id)) => {
                report.updated += 1;
                report.changed_ids.push(id);
            }
            Word::Notice(Notice::Touched(id)) => report.changed_ids.push(id),
            Word::Notice(Notice::Removed(id)) => {
                report.removed += 1;
                report.removed_ids.push(id);
            }
            Word::Notice(Notice::Conflict) => report.conflicts += 1,
            Word::Notice(Notice::Received(_)) => {}
        },
        "",
    );
    dictations::sync_dictations(conn, root, me, &mut report)?;
    Ok(report)
}

fn local_hash_of(conn: &Connection, session_id: &str, me: &str) -> AppResult<String> {
    let local = read_local(conn, Some(session_id), me)?;
    match local.get(session_id) {
        Some(l) => fingerprint(&local_doc_for_hash(&l.doc)),
        None => Ok(String::new()),
    }
}

/// Written before a folder switch clears sync state, and removed once
/// sync.json names the new folder. The next start finishes the switch
/// if this file is still here. State is cleared only while it exists.
#[derive(Serialize, Deserialize)]
struct PendingSyncFolder {
    folder: Option<String>,
    include_audio: bool,
}

fn pending_sync_folder_path() -> AppResult<PathBuf> {
    Ok(crate::storage::app_data_root()?.join("sync-folder-pending.json"))
}

fn switch_sync_folder(conn: &Connection, folder: Option<String>, include_audio: bool) -> AppResult<()> {
    let pending = PendingSyncFolder { folder, include_audio };
    let path = pending_sync_folder_path()?;
    write_atomic(&path, &serde_json::to_vec(&pending).map_err(|e| e.to_string())?)?;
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
    // Already saved: a pass may have run. Don't wipe the hashes it wrote.
    if load_config() != config {
        clear_state(conn)?;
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
        let path = pending_sync_folder_path()?;
        if !path.is_file() {
            return Ok(());
        }
        finish_pending_sync_folder(&crate::commands::meetings::open_connection()?)
    })();
    if let Err(e) = result {
        log::warn!("[SYNC] Could not finish switching sync folders: {e}");
    }
}

fn columns_of(conn: &Connection, table: &str) -> Vec<String> {
    conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))
        .and_then(|mut stmt| {
            stmt.query_map([], |r| r.get::<_, String>(1))
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default()
}

fn table_present(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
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
        if columns_of(conn, table).iter().any(|c| c == "origin_device") {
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

/// Forgets which folder this database was syncing with.
pub fn clear_sync_cursors(conn: &Connection) -> AppResult<()> {
    for table in ["meeting_sync_state", "dictation_sync_state"] {
        if table_present(conn, table) {
            conn.execute(&format!("DELETE FROM {table}"), [])?;
        }
    }
    Ok(())
}

/// Copies computer names the destination doesn't already have. A missing
/// table, or a column list that can't be read, leaves the destination as it was.
pub fn merge_device_rows(src: &Connection, dst: &Connection) -> AppResult<()> {
    if !table_present(src, "sync_devices") {
        return Ok(());
    }
    ensure_sync_devices(dst)?;
    let src_cols = columns_of(src, "sync_devices");
    let dst_cols = columns_of(dst, "sync_devices");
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
    get_meeting_sync, rename_sync_device, request_sync, set_meeting_sync, set_sync_device_color,
    start_background_sync, sync_meetings_now, use_folder, SyncStatus,
};

#[path = "meeting_sync_devices.rs"]
mod devices;
#[path = "meeting_sync_dictations.rs"]
mod dictations;
pub use devices::{this_device, DeviceInfo};

#[cfg(test)]
#[path = "meeting_sync_tests.rs"]
mod tests;
