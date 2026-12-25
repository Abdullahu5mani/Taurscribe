//! Meeting bundles in the sync folder: `<folder>/meetings/<session id>/meeting.json`
//! plus its recording, reconciled against the local meetings tables.
use super::*;
use std::time::Duration;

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

fn fingerprint(doc: &MeetingDoc) -> AppResult<String> {
    Ok(hex(&Sha256::digest(serde_json::to_vec(doc)?)))
}

/// The local fingerprint leaves out the recording reference: whether this
/// computer has the file is not an edit.
pub(super) fn local_doc_for_hash(doc: &MeetingDoc) -> MeetingDoc {
    MeetingDoc {
        audio: None,
        ..doc.clone()
    }
}

// ── Audio files ──────────────────────────────────────────────────────────────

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

/// `audio.<ext>`, the only recording name a bundle may use: nothing that
/// could reach outside its folder (a Windows `C:` prefix, an NTFS `:stream`).
fn valid_audio_name(name: &str) -> bool {
    name.strip_prefix("audio.")
        .is_some_and(|ext| (1..=5).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// A path in the sync folder that is a link, which could point anywhere.
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// A meeting's folder must be a real folder, not a link to somewhere else.
fn check_bundle_dir(dir: &Path) -> AppResult<()> {
    if is_link(dir) {
        return Err(format!("{} is a link; left alone", dir.display()).into());
    }
    Ok(())
}

fn remove_stale_audio(dir: &Path, keep: Option<&AudioRef>) {
    if is_link(dir) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Never a sync tool's conflict copy: it may be the only copy of a recording.
        if valid_audio_name(&name) && keep.is_none_or(|a| a.file != name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// How far a meeting's start moved between two versions of it: positive when
/// the start was trimmed off. None when nothing tells.
pub(super) fn start_shift(old: &MeetingDoc, new: &MeetingDoc) -> Option<i64> {
    // A bookmark keeps its id and only a trim moves it, so it says exactly.
    let marked = new.bookmarks.iter().find_map(|mark| {
        let before = old.bookmarks.iter().find(|b| b.id == mark.id)?;
        Some(before.at_ms - mark.at_ms)
    });
    if marked.is_some() {
        return marked;
    }
    // Otherwise the lines that are still whole (one cut at an edge got shorter):
    // the move most of them agree on, among those the change of length allows.
    let cut = old.duration_ms - new.duration_ms;
    if cut == 0 {
        return None;
    }
    let possible = cut.min(0)..=cut.max(0);
    let mut votes: BTreeMap<i64, usize> = BTreeMap::new();
    for turn in &new.turns {
        for before in &old.turns {
            let by = before.start_ms - turn.start_ms;
            if before.text == turn.text
                && before.channel == turn.channel
                && before.end_ms - before.start_ms == turn.end_ms - turn.start_ms
                && possible.contains(&by)
            {
                *votes.entry(by).or_default() += 1;
            }
        }
    }
    let most = *votes.values().max()?;
    let mut leaders = votes.into_iter().filter(|(_, n)| *n == most).map(|(by, _)| by);
    leaders.next().filter(|_| leaders.next().is_none())
}

/// Imported videos aren't trimmed or synced: the player finds its place in them
/// by where each starts on this meeting's timeline, so that moves with the start.
fn shift_sources(conn: &Connection, meeting_id: i64, by: i64) -> AppResult<()> {
    let stored: Option<String> = conn.query_row(
        "SELECT recording_sources FROM meetings WHERE id=?1",
        [meeting_id],
        |r| r.get(0),
    )?;
    let Some(mut sources) =
        stored.and_then(|s| serde_json::from_str::<Vec<crate::meetings::recording_import::RecordingSource>>(&s).ok())
    else {
        return Ok(());
    };
    for source in &mut sources {
        source.offset_ms -= by;
    }
    conn.execute(
        "UPDATE meetings SET recording_sources=?2 WHERE id=?1",
        params![meeting_id, serde_json::to_string(&sources)?],
    )?;
    Ok(())
}

/// The key Align stored word timings under for this recording.
fn super_audio_key(path: &Path) -> Option<String> {
    crate::meetings::commands::align::audio_key(&path.to_string_lossy()).ok()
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

/// The folder's recording is one this computer hasn't taken yet.
fn audio_not_taken(bundle: &Bundle, cached: &State) -> bool {
    bundle
        .meeting
        .audio
        .as_ref()
        .is_some_and(|a| cached.audio_sha.as_deref() != Some(a.sha256.as_str()))
}

/// Whether the folder's recording stays when this computer writes its edit: the
/// folder's version is the one already read here, its recording isn't here yet,
/// and this computer's own recording (`local`) hasn't changed since.
fn keeps_folder_audio(local: &AudioRef, previous: Option<&Bundle>, cached: Option<&State>) -> AppResult<bool> {
    let (Some(previous), Some(cached)) = (previous, cached) else {
        return Ok(false);
    };
    Ok(audio_not_taken(previous, cached)
        && cached.audio_sha.as_deref() == Some(local.sha256.as_str())
        && fingerprint(&previous.meeting)? == cached.remote_hash)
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

// ── Reading this computer's meetings ─────────────────────────────────────────

pub(super) struct Local {
    id: i64,
    pub(super) doc: MeetingDoc,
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
pub(super) fn read_local(conn: &Connection, only: Option<&str>, me: &str) -> AppResult<BTreeMap<String, Local>> {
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

fn local_hash_of(conn: &Connection, session_id: &str, me: &str) -> AppResult<String> {
    let local = read_local(conn, Some(session_id), me)?;
    match local.get(session_id) {
        Some(l) => fingerprint(&local_doc_for_hash(&l.doc)),
        None => Ok(String::new()),
    }
}

// ── Reading the folder ───────────────────────────────────────────────────────

struct FolderMeeting {
    dir: PathBuf,
    bundle: Bundle,
}

struct FolderScan {
    docs: BTreeMap<String, RemoteDoc<FolderMeeting>>,
    skipped_dirs: BTreeSet<String>,
    /// Folders with neither meeting.json nor deleted.json: a sync tool is
    /// usually between removing one and delivering the other (a deletion
    /// arrives as two files). Synced meetings there wait for the next pass
    /// instead of being written back as if never deleted.
    incomplete_dirs: BTreeSet<String>,
    /// Meetings whose losing version was moved to `conflicts/` just now.
    conflicts: usize,
}

/// The extension when `name` is a sync tool's conflict copy of a bundle's recording.
fn audio_conflict_copy(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    let known = ["webm", "wav", "ogg", "opus", "m4a", "mp3", "mp4", "flac"].contains(&ext);
    (known && is_conflict_copy(stem, "audio", "")).then_some(ext)
}

/// Moves the conflict copies a sync tool left in a bundle to `conflicts/`.
/// `current` is the version that won (none for a deleted meeting). True when
/// something it doesn't have was kept.
fn keep_bundle_conflicts(
    root: &Path,
    dir: &Path,
    session_id: &str,
    current: Option<&MeetingDoc>,
    problems: &mut Vec<String>,
) -> bool {
    let name = bundle_dir_name(session_id);
    let mut lost = false;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let file = entry.file_name().to_string_lossy().into_owned();
        let kept = (|| -> AppResult<bool> {
            if is_conflict_copy(&file, "meeting", ".json") {
                // Anything that isn't a whole version of this meeting stays where it is.
                let Some(copy) = std::fs::read(entry.path())
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Bundle>(&b).ok())
                    .filter(|c| c.schema_version <= SCHEMA_VERSION && c.session_id == session_id)
                else {
                    return Ok(false);
                };
                let content = fingerprint(&copy.meeting)?;
                let new = keep_conflict_copy(root, &name, &entry.path(), &content)?;
                let differs = match current {
                    Some(doc) => fingerprint(doc)? != content,
                    None => true,
                };
                return Ok(new && differs);
            }
            let Some(ext) = audio_conflict_copy(&file) else {
                return Ok(false);
            };
            let sha = sha256_file(&entry.path())?;
            let dest = root
                .join("conflicts")
                .join(format!("{name}-{}.{ext}", &sha[..sha.len().min(16)]));
            if dest.exists() {
                std::fs::remove_file(entry.path())?;
                return Ok(false);
            }
            std::fs::create_dir_all(root.join("conflicts"))?;
            std::fs::rename(entry.path(), dest)?;
            Ok(current
                .and_then(|doc| doc.audio.as_ref())
                .is_none_or(|a| a.sha256 != sha))
        })();
        match kept {
            Ok(kept) => lost |= kept,
            Err(e) => problems.push(format!("{name}/{file}: couldn't move it to conflicts ({e})")),
        }
    }
    lost
}

/// Every bundle in the folder. Unreadable or newer-schema ones are reported and
/// marked `Skip` so known items are neither overwritten nor tombstoned.
fn read_folder(root: &Path, problems: &mut Vec<String>) -> FolderScan {
    let mut docs = BTreeMap::new();
    let mut skipped_dirs = BTreeSet::new();
    let mut incomplete_dirs = BTreeSet::new();
    let mut conflicts = 0;
    let Ok(entries) = std::fs::read_dir(root.join("meetings")) else {
        return FolderScan {
            docs,
            skipped_dirs,
            incomplete_dirs,
            conflicts,
        };
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        // Links are never followed: they could point outside the sync folder.
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_symlink() {
            problems.push(format!("{name}: a link, not a folder; left alone"));
            skipped_dirs.insert(name);
            continue;
        }
        if !kind.is_dir() {
            continue;
        }
        let meeting = dir.join(MEETING_FILE);
        let deleted = dir.join(DELETED_FILE);
        if is_link(&meeting) || is_link(&deleted) {
            problems.push(format!("{name}: its meeting files are links; left alone"));
            skipped_dirs.insert(name);
        } else if meeting.is_file() {
            match std::fs::read(&meeting)
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<Bundle>(&b).map_err(|e| e.to_string()))
            {
                Ok(bundle) if bundle.schema_version > SCHEMA_VERSION => {
                    problems.push(format!("{name}: made by a newer Taurscribe; update to sync it"));
                    if bundle_dir_name(&bundle.session_id) == name {
                        docs.insert(bundle.session_id, RemoteDoc::Skip);
                    }
                    skipped_dirs.insert(name);
                }
                Ok(bundle) if bundle_dir_name(&bundle.session_id) != name => {
                    problems.push(format!("{name}: its meeting.json belongs to another folder"));
                    skipped_dirs.insert(name);
                }
                Ok(bundle) => {
                    if keep_bundle_conflicts(root, &dir, &bundle.session_id, Some(&bundle.meeting), problems) {
                        conflicts += 1;
                    }
                    docs.insert(
                        bundle.session_id.clone(),
                        RemoteDoc::Here(FolderMeeting { dir, bundle }),
                    );
                }
                // Often a sync still in progress; the next pass tries again.
                Err(e) => {
                    problems.push(format!("{name}: couldn't read meeting.json ({e})"));
                    skipped_dirs.insert(name);
                }
            }
        } else if deleted.is_file() {
            match std::fs::read(&deleted)
                .ok()
                .and_then(|b| serde_json::from_slice::<Tombstone>(&b).ok())
            {
                Some(t) if bundle_dir_name(&t.session_id) == name => {
                    if keep_bundle_conflicts(root, &dir, &t.session_id, None, problems) {
                        conflicts += 1;
                    }
                    docs.insert(t.session_id, RemoteDoc::Gone);
                }
                _ => {
                    skipped_dirs.insert(name);
                }
            }
        } else {
            incomplete_dirs.insert(name);
        }
    }
    FolderScan {
        docs,
        skipped_dirs,
        incomplete_dirs,
        conflicts,
    }
}

// ── Writing & applying ───────────────────────────────────────────────────────

/// Audio copied before the database transaction. `retire` is removed only after that transaction commits.
struct StagedMeeting {
    audio_path: Option<PathBuf>,
    state: State,
    retire: Option<PathBuf>,
}

struct Pass<'a> {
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
        check_bundle_dir(&dir)?;
        let mut doc = local.doc.clone();
        let mut audio_key = None;
        let mut audio_sha = None;
        match local
            .audio_path
            .as_deref()
            .filter(|p| self.include_audio && !fresh_wav(p))
            .and_then(|p| local_audio_ref(p, cached).map(|r| (p, r)))
        {
            // This computer has read the folder's version but not its (newer)
            // recording, which is still arriving. Only the other edits go out;
            // the recording is attached once it is here (`on_quiet`).
            Some((_, (audio, key))) if keeps_folder_audio(&audio, previous, cached)? => {
                audio_key = Some(key);
                audio_sha = Some(audio.sha256);
                doc.audio = previous.and_then(|b| b.meeting.audio.clone());
            }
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
        write_atomic(&dir.join(MEETING_FILE), &serde_json::to_vec_pretty(&bundle)?)?;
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
        check_bundle_dir(&dir)?;
        let tombstone = Tombstone {
            schema_version: SCHEMA_VERSION,
            session_id: session_id.to_string(),
            deleted_at: chrono::Utc::now().to_rfc3339(),
            device: self.device.clone(),
        };
        write_atomic(&dir.join(DELETED_FILE), &serde_json::to_vec_pretty(&tombstone)?)?;
        let _ = std::fs::remove_file(dir.join(MEETING_FILE));
        remove_stale_audio(&dir, None);
        Ok(())
    }

    /// Keeps the version that lost a conflict, so nothing is silently gone.
    fn keep_conflict(&self, bundle: &Bundle) -> AppResult<()> {
        let content = fingerprint(&bundle.meeting)?;
        keep_conflict_file(self.root, &bundle_dir_name(&bundle.session_id), &content, bundle)
    }

    /// The bundle's recording, when it's fully there. A sync tool may still be
    /// copying it; then the meeting comes in without it and gets it later.
    fn bundle_audio(&self, dir: &Path, bundle: &Bundle) -> Option<PathBuf> {
        let audio = bundle.meeting.audio.as_ref().filter(|_| self.include_audio)?;
        if !valid_audio_name(&audio.file) || is_link(dir) {
            return None;
        }
        let path = dir.join(&audio.file);
        // Not followed through a link: only a real file in the bundle counts.
        let meta = std::fs::symlink_metadata(&path).ok()?;
        (meta.file_type().is_file() && meta.len() == audio.size).then_some(path)
    }

    /// Copies the bundle's recording into this computer's recordings folder.
    /// Returns `Ok(None)` when the file isn't ready yet (missing, wrong size,
    /// or checksum mismatch); returns `Err` if copying into recordings fails.
    fn take_audio(&self, dir: &Path, bundle: &Bundle) -> AppResult<Option<(PathBuf, State)>> {
        let Some(source) = self.bundle_audio(dir, bundle) else {
            return Ok(None);
        };
        let Some(audio) = bundle.meeting.audio.as_ref() else {
            return Ok(None);
        };
        let Ok(actual_sha) = sha256_file(&source) else {
            return Ok(None);
        };
        if actual_sha != audio.sha256 {
            return Ok(None);
        }
        let ext = audio.file.rsplit('.').next().unwrap_or("audio");
        let sha_tag = &actual_sha[..actual_sha.len().min(12)];
        let target = self.recordings.join("audio").join(format!(
            "synced_{}_{sha_tag}.{ext}",
            bundle_dir_name(&bundle.session_id)
        ));
        copy_atomic(&source, &target)?;
        let key = file_key(&target);
        Ok(Some((
            target,
            State {
                local_hash: String::new(),
                remote_hash: String::new(),
                audio_key: key,
                audio_sha: Some(audio.sha256.clone()),
            },
        )))
    }

    /// Copies the bundle's recording (or keeps this computer's) before any database write.
    fn stage_meeting(
        &self,
        dir: &Path,
        bundle: &Bundle,
        existing: Option<&Local>,
        cached: Option<&State>,
    ) -> AppResult<StagedMeeting> {
        let doc = &bundle.meeting;
        // Keep a recording this computer already has when it's the same one.
        let same_audio = existing.and_then(|l| {
            let path = l.audio_path.as_ref()?;
            let (audio, key) = local_audio_ref(path, cached)?;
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
            None => match self.take_audio(dir, bundle)? {
                Some((path, state)) => (Some(path), state),
                // Keep this computer's recording until the bundle's has arrived.
                None => {
                    let kept = existing.and_then(|l| l.audio_path.clone());
                    let fingerprint = kept.as_deref().and_then(|p| local_audio_ref(p, cached));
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
        // Without a cursor nothing says the folder's version is the newer one,
        // so this computer's recording stays (unreferenced) instead of going.
        let retire = match (existing.and_then(|l| l.audio_path.clone()), &audio_path) {
            (Some(old), Some(new)) if &old != new && cached.is_some() => Some(old),
            _ => None,
        };
        Ok(StagedMeeting {
            audio_path,
            state,
            retire,
        })
    }

    /// Attaches newly arrived audio to an unchanged meeting without disturbing
    /// turns, tags, bookmarks, or speaker-merge undo history.
    fn attach_audio(&self, tx: &Connection, meeting_id: i64, doc: &MeetingDoc, audio_path: &Path) -> AppResult<()> {
        let audio_text = audio_path.to_string_lossy().into_owned();
        tx.execute(
            "UPDATE meetings SET audio_path=?2 WHERE id=?1",
            params![meeting_id, audio_text],
        )?;
        tx.execute(
            "DELETE FROM meeting_word_timings WHERE turn_id IN (SELECT id FROM meeting_turns WHERE meeting_id=?1)",
            [meeting_id],
        )?;
        if let Some(key) = super_audio_key(audio_path) {
            let turn_ids: Vec<i64> = {
                let mut stmt = tx.prepare("SELECT id FROM meeting_turns WHERE meeting_id=?1 ORDER BY start_ms,id")?;
                let ids = stmt
                    .query_map([meeting_id], |r| r.get(0))?
                    .collect::<Result<Vec<i64>, _>>()?;
                ids
            };
            if turn_ids.len() == doc.turns.len() {
                for (turn_id, turn) in turn_ids.into_iter().zip(&doc.turns) {
                    if let Some(words) = &turn.words {
                        tx.execute(
                            "INSERT OR REPLACE INTO meeting_word_timings(turn_id,text,start_ms,end_ms,audio_key,language,words)
                             VALUES(?1,?2,?3,?4,?5,?6,?7)",
                            params![
                                turn_id,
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
            }
        }
        Ok(())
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
                        // Only a web link; see web_link_or_empty.
                        crate::meetings::commands::meetings::web_link_or_empty(&doc.url),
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
                if let Some(by) = start_shift(&local.doc, doc).filter(|by| *by != 0) {
                    shift_sources(tx, local.id, by)?;
                }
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
                        // Only a web link; see web_link_or_empty.
                        crate::meetings::commands::meetings::web_link_or_empty(&doc.url),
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
        // Word timing refined here stays on the lines that didn't change: a
        // computer without the recording sends them back with none.
        let mut refined: HashMap<(String, i64, i64, String), WordsDoc> = HashMap::new();
        {
            let mut stmt = tx.prepare(
                "SELECT a.text,a.start_ms,a.end_ms,a.audio_key,a.language,a.words
                 FROM meeting_turns t JOIN meeting_word_timings a ON a.turn_id=t.id WHERE t.meeting_id=?1",
            )?;
            let rows = stmt.query_map([id], |r| {
                Ok((
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?),
                    WordsDoc {
                        language: r.get(4)?,
                        words: r.get(5)?,
                    },
                ))
            })?;
            for row in rows {
                let (line, words) = row?;
                refined.insert(line, words);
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
            let words = words_key.as_ref().and_then(|key| {
                let line = (turn.text.clone(), turn.start_ms, turn.end_ms, key.clone());
                Some((turn.words.as_ref().or_else(|| refined.get(&line))?, key))
            });
            if let Some((words, key)) = words {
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

struct MeetingsSync<'a> {
    pass: Pass<'a>,
    me: &'a DeviceInfo,
    report: &'a mut PassReport,
}

impl MeetingsSync<'_> {
    /// Copies the folder's recording into conflicts/ when this computer is
    /// about to write a different one over it. False when they differ but the
    /// folder's recording hasn't fully arrived, so it can't be kept yet.
    fn keep_remote_audio(&self, remote: &FolderMeeting, local: &Local, cached: Option<&State>) -> AppResult<bool> {
        let Some(remote_audio) = remote.bundle.meeting.audio.as_ref() else {
            return Ok(true);
        };
        let local_sha = local
            .audio_path
            .as_deref()
            .filter(|p| self.pass.include_audio && !fresh_wav(p))
            .and_then(|p| local_audio_ref(p, cached))
            .map(|(a, _)| a.sha256);
        if !local_sha.as_deref().is_some_and(|sha| sha != remote_audio.sha256) {
            return Ok(true);
        }
        let Some(source) = self.pass.bundle_audio(&remote.dir, &remote.bundle) else {
            return Ok(false);
        };
        let name = bundle_dir_name(&remote.bundle.session_id);
        let key = &remote_audio.sha256[..remote_audio.sha256.len().min(16)];
        let ext = remote_audio.file.rsplit('.').next().unwrap_or("audio");
        let dest = self.pass.root.join("conflicts").join(format!("{name}-{key}.{ext}"));
        if !dest.exists() {
            // The size can match while the old bytes are still there.
            if !sha256_file(&source).is_ok_and(|sha| sha == remote_audio.sha256) {
                return Ok(false);
            }
            copy_atomic(&source, &dest)?;
        }
        Ok(true)
    }
}

impl SyncCollection for MeetingsSync<'_> {
    type Local = Local;
    type Remote = FolderMeeting;
    type Cursor = State;
    type Prepared = StagedMeeting;

    const LABEL: &'static str = "";

    fn local_fp(&self, local: &Self::Local) -> AppResult<String> {
        fingerprint(&local_doc_for_hash(&local.doc))
    }

    fn remote_fp(&self, remote: &Self::Remote) -> AppResult<String> {
        fingerprint(&remote.bundle.meeting)
    }

    fn current_local_fp(&self, conn: &Connection, id: &str) -> AppResult<String> {
        local_hash_of(conn, id, &self.me.id)
    }

    fn stored_local<'a>(&self, cursor: &'a Self::Cursor) -> &'a str {
        cursor.local_hash.as_str()
    }

    fn stored_remote<'a>(&self, cursor: &'a Self::Cursor) -> &'a str {
        cursor.remote_hash.as_str()
    }

    fn same_content(&self, local: &Self::Local, remote: &Self::Remote, _local_fp: &str, _remote_fp: &str) -> bool {
        local_doc_for_hash(&local.doc) == local_doc_for_hash(&remote.bundle.meeting)
    }

    fn write_out(
        &self,
        id: &str,
        local: &Self::Local,
        remote: Option<&Self::Remote>,
        cached: Option<&Self::Cursor>,
    ) -> AppResult<Self::Cursor> {
        self.pass.write_bundle(id, local, cached, remote.map(|r| &r.bundle))
    }

    fn save_cursor(&self, tx: &Connection, id: &str, cursor: &Self::Cursor) -> AppResult<()> {
        save_state(tx, id, cursor)
    }

    fn forget_cursor(&self, tx: &Connection, id: &str) -> AppResult<()> {
        forget_state(tx, id)
    }

    fn write_tombstone(&self, id: &str, remote: Option<&Self::Remote>) -> AppResult<()> {
        self.pass.write_tombstone(id, remote.map(|r| r.dir.as_path()))
    }

    fn adopt_matching(
        &self,
        conn: &Connection,
        id: &str,
        local: &Self::Local,
        remote: &Self::Remote,
        _local_fp: &str,
        _remote_fp: &str,
    ) -> AppResult<()> {
        // Same meeting, but the folder may hold a different recording than
        // this computer's: writing ours over it would lose that one, so it's
        // kept under conflicts/ first (and the bundle waits until it's all there).
        if !self.keep_remote_audio(remote, local, None)? {
            log::info!("[SYNC] {id}: waiting for the folder's recording before adopting it");
            return Ok(());
        }
        let saved = self.pass.write_bundle(id, local, None, Some(&remote.bundle))?;
        in_transaction(conn, |tx| save_state(tx, id, &saved))
    }

    fn prepare(
        &self,
        _id: &str,
        remote: &Self::Remote,
        local: Option<&Self::Local>,
        cached: Option<&Self::Cursor>,
    ) -> AppResult<Self::Prepared> {
        self.pass.stage_meeting(&remote.dir, &remote.bundle, local, cached)
    }

    fn apply(
        &self,
        tx: &Connection,
        id: &str,
        remote: &Self::Remote,
        local: Option<&Self::Local>,
        prepared: &Self::Prepared,
    ) -> AppResult<(i64, Self::Cursor)> {
        let row = self.pass.replace_meeting(tx, &remote.bundle, local, prepared)?;
        let mut saved = prepared.state.clone();
        saved.local_hash = local_hash_of(tx, id, &self.me.id)?;
        saved.remote_hash = fingerprint(&remote.bundle.meeting)?;
        Ok((row, saved))
    }

    fn cleanup(&self, prepared: &Self::Prepared) {
        if let Some(old) = &prepared.retire {
            crate::meetings::commands::meetings::remove_owned_file(std::path::Path::new(old));
        }
    }

    fn discard(&self, prepared: &Self::Prepared, local: Option<&Self::Local>) {
        // Only a copy made for this import; never the recording the meeting uses.
        if let Some(copied) = prepared
            .audio_path
            .as_ref()
            .filter(|p| local.and_then(|l| l.audio_path.as_ref()) != Some(*p))
        {
            let _ = std::fs::remove_file(copied);
        }
    }

    fn keep_remote_conflict(
        &self,
        _id: &str,
        remote: &Self::Remote,
        local: &Self::Local,
        cached: &Self::Cursor,
    ) -> AppResult<bool> {
        // A recording this computer already had isn't worth waiting for.
        if !self.keep_remote_audio(remote, local, Some(cached))? && audio_not_taken(&remote.bundle, cached) {
            return Ok(false);
        }
        self.pass.keep_conflict(&remote.bundle)?;
        Ok(true)
    }

    fn may_write_over(&self, remote: &Self::Remote, local: &Self::Local, cached: &Self::Cursor) -> AppResult<bool> {
        if !audio_not_taken(&remote.bundle, cached) {
            return Ok(true);
        }
        // Unchanged here: `write_bundle` leaves the folder's recording in place.
        let local_audio = local
            .audio_path
            .as_deref()
            .and_then(|p| local_audio_ref(p, Some(cached)));
        if local_audio.is_none_or(|(a, _)| cached.audio_sha.as_deref() == Some(a.sha256.as_str())) {
            return Ok(true);
        }
        self.keep_remote_audio(remote, local, Some(cached))
    }

    fn keep_local_conflict(&self, id: &str, local: &Self::Local) -> AppResult<()> {
        self.pass.keep_conflict(&Bundle {
            schema_version: SCHEMA_VERSION,
            session_id: id.to_string(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            device: self.pass.device.clone(),
            meeting: local.doc.clone(),
        })
    }

    fn remove_local(&self, conn: &Connection, id: &str, local: &Self::Local, local_fp: &str) -> AppResult<Option<i64>> {
        let removed = crate::meetings::commands::meetings::delete_meeting_internal_if(conn, local.id, |tx| {
            if local_hash_of(tx, id, &self.me.id)? != local_fp {
                return Ok(false);
            }
            forget_state(tx, id)?;
            Ok(true)
        })?;
        Ok(removed.then_some(local.id))
    }

    fn on_quiet(
        &mut self,
        conn: &Connection,
        id: &str,
        local: &Self::Local,
        remote: &Self::Remote,
        cursor: &Self::Cursor,
    ) -> AppResult<()> {
        if remote
            .bundle
            .meeting
            .audio
            .as_ref()
            .is_some_and(|a| cursor.audio_sha.as_deref() != Some(a.sha256.as_str()))
            && self.pass.bundle_audio(&remote.dir, &remote.bundle).is_some()
        {
            if let Some((audio_path, mut audio_state)) = self.pass.take_audio(&remote.dir, &remote.bundle)? {
                let retire = local.audio_path.as_ref().filter(|old| *old != &audio_path).cloned();
                let attached = in_transaction(conn, |tx| {
                    // Edited here since the pass read it: attaching now would
                    // fold that edit into the cursor and it would never go out.
                    if local_hash_of(tx, id, &self.me.id)? != cursor.local_hash {
                        return Ok(false);
                    }
                    self.pass
                        .attach_audio(tx, local.id, &remote.bundle.meeting, &audio_path)?;
                    audio_state.local_hash = local_hash_of(tx, id, &self.me.id)?;
                    audio_state.remote_hash = cursor.remote_hash.clone();
                    save_state(tx, id, &audio_state)?;
                    Ok(true)
                });
                let discard_copy = || {
                    if local.audio_path.as_ref() != Some(&audio_path) {
                        let _ = std::fs::remove_file(&audio_path);
                    }
                };
                match attached {
                    Ok(true) => {}
                    Ok(false) => {
                        log::info!("[SYNC] {id} changed during the pass; its recording comes in next time");
                        discard_copy();
                        return Ok(());
                    }
                    Err(e) => {
                        discard_copy();
                        return Err(e);
                    }
                }
                if let Some(old) = retire {
                    crate::meetings::commands::meetings::remove_owned_file(std::path::Path::new(&old));
                }
                self.report.changed_ids.push(local.id);
            }
            return Ok(());
        }
        if self.pass.include_audio
            && local
                .audio_path
                .as_deref()
                .is_some_and(|path| !fresh_wav(path) && file_key(path) != cursor.audio_key)
        {
            let saved = self.pass.write_bundle(id, local, Some(cursor), Some(&remote.bundle))?;
            in_transaction(conn, |tx| save_state(tx, id, &saved))?;
        }
        Ok(())
    }

    fn on_exported(&mut self) {
        self.report.exported += 1;
    }

    fn on_imported(&mut self, row: i64, had_local: bool) {
        if had_local {
            self.report.updated += 1;
        } else {
            self.report.imported += 1;
        }
        self.report.changed_ids.push(row);
    }

    fn on_removed(&mut self, row: i64) {
        self.report.removed += 1;
        self.report.removed_ids.push(row);
    }

    fn on_conflict(&mut self) {
        self.report.conflicts += 1;
    }

    fn on_problem(&mut self, problem: String) {
        self.report.problems.push(problem);
    }
}

/// One pass over meetings; adds what it did to `report`.
pub(super) fn sync_meetings(
    conn: &Connection,
    root: &Path,
    include_audio: bool,
    recordings: &Path,
    me: &DeviceInfo,
    report: &mut PassReport,
) -> AppResult<()> {
    let local = read_local(conn, None, &me.id)?;
    sync_meetings_from(conn, root, include_audio, recordings, me, report, local)
}

/// A pass over meetings from `local`, this computer's meetings as read when
/// the pass began (tests hand in an older read).
pub(super) fn sync_meetings_from(
    conn: &Connection,
    root: &Path,
    include_audio: bool,
    recordings: &Path,
    me: &DeviceInfo,
    report: &mut PassReport,
    local: BTreeMap<String, Local>,
) -> AppResult<()> {
    ensure_state_schema(conn)?;
    std::fs::create_dir_all(root.join("meetings"))?;
    let state = load_state(conn)?;
    let mut scan = read_folder(root, &mut report.problems);
    report.conflicts += scan.conflicts;
    if !scan.skipped_dirs.is_empty() {
        for id in local.keys().chain(state.keys()) {
            if scan.skipped_dirs.contains(&bundle_dir_name(id)) {
                scan.docs.insert(id.clone(), RemoteDoc::Skip);
            }
        }
    }
    // Only meetings synced before: a new one here is still written out.
    for id in state.keys() {
        if scan.incomplete_dirs.contains(&bundle_dir_name(id)) {
            scan.docs.entry(id.clone()).or_insert(RemoteDoc::Skip);
        }
    }
    let mut collection = MeetingsSync {
        pass: Pass {
            root,
            include_audio,
            device: me.name.clone(),
            recordings: recordings.to_path_buf(),
        },
        me,
        report,
    };
    reconcile(conn, &mut collection, &local, &scan.docs, &state);
    Ok(())
}
