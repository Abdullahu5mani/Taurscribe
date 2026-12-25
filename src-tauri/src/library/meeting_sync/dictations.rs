//! Dictations and file transcripts in the sync folder: one small file each,
//! `<folder>/dictations/<sync id>.json`, text only. Same rules as meetings
//! (see the parent module): the side that changed wins, both changed keeps
//! this computer's and saves the other under `conflicts/`, and a deletion
//! leaves `<sync id>.deleted.json` behind.
use super::*;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DictationDoc {
    pub created_at: String,
    pub transcript: String,
    pub engine: String,
    pub duration_ms: Option<i64>,
    pub grammar_llm_used: bool,
    pub processing_time_ms: Option<i64>,
    pub model_id: Option<String>,
    pub audio_source: Option<String>,
    pub kind: Option<String>,
    pub import_method: Option<String>,
    pub original_transcript: Option<String>,
    pub cleaned_transcript: Option<String>,
    pub profile_name: Option<String>,
    pub display_name: Option<String>,
    pub origin_device: Option<String>,
    /// Left out while false, so entries that were never archived keep the
    /// hash they had before archiving existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DictationBundle {
    pub schema_version: u32,
    pub sync_id: String,
    pub updated_at: String,
    pub device: String,
    pub dictation: DictationDoc,
}

fn ensure_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS dictation_sync_state (
            sync_id     TEXT PRIMARY KEY,
            local_hash  TEXT NOT NULL,
            remote_hash TEXT NOT NULL
        );",
    )?;
    // When an entry's file was first found gone with no deletion marker.
    crate::meetings::commands::meetings::add_column(
        conn,
        "ALTER TABLE dictation_sync_state ADD COLUMN missing_since INTEGER",
    )?;
    // Every entry gets an id that's the same on every computer.
    conn.execute(
        "UPDATE transcriptions SET sync_id = lower(hex(randomblob(16))) WHERE sync_id IS NULL",
        [],
    )?;
    Ok(())
}

fn hash(doc: &DictationDoc) -> AppResult<String> {
    Ok(hex(&Sha256::digest(serde_json::to_vec(doc)?)))
}

const COLUMNS: &str =
    "id,sync_id,created_at,transcript,engine,duration_ms,grammar_llm_used,processing_time_ms,model_id,
    audio_source,kind,import_method,original_transcript,cleaned_transcript,profile_name,display_name,origin_device,archived";

pub(super) fn read_local(
    conn: &Connection,
    only: Option<&str>,
    me: &str,
) -> AppResult<BTreeMap<String, (i64, DictationDoc)>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM transcriptions WHERE sync_id IS NOT NULL AND (?1 IS NULL OR sync_id=?1)"
    ))?;
    let rows = stmt.query_map([only], |r| {
        Ok((
            r.get::<_, String>(1)?,
            (
                r.get::<_, i64>(0)?,
                DictationDoc {
                    created_at: r.get(2)?,
                    transcript: r.get(3)?,
                    engine: r.get(4)?,
                    duration_ms: r.get(5)?,
                    grammar_llm_used: r.get::<_, i64>(6)? != 0,
                    processing_time_ms: r.get(7)?,
                    model_id: r.get(8)?,
                    audio_source: r.get(9)?,
                    kind: r.get(10)?,
                    import_method: r.get(11)?,
                    original_transcript: r.get(12)?,
                    cleaned_transcript: r.get(13)?,
                    profile_name: r.get(14)?,
                    display_name: r.get(15)?,
                    origin_device: Some(r.get::<_, Option<String>>(16)?.unwrap_or_else(|| me.to_string())),
                    archived: r.get::<_, i64>(17)? != 0,
                },
            ),
        ))
    })?;
    let rows: BTreeMap<String, (i64, DictationDoc)> = rows.collect::<Result<_, _>>()?;
    // An id that can't name a file here (say, from a crafted backup) isn't synced.
    Ok(rows
        .into_iter()
        .filter(|(sync_id, (id, _))| {
            let ok = is_sync_id(sync_id);
            if !ok {
                log::warn!("[SYNC] Transcript #{id} has an unusable sync id; it isn't synced");
            }
            ok
        })
        .collect())
}

/// File names come from the sync id, so only one this module makes may name a file.
fn check_sync_id(sync_id: &str) -> AppResult<()> {
    if is_sync_id(sync_id) {
        Ok(())
    } else {
        Err(format!("{sync_id:?} isn't a sync id").into())
    }
}

fn write(root: &Path, sync_id: &str, doc: &DictationDoc, device: &str) -> AppResult<String> {
    check_sync_id(sync_id)?;
    let bundle = DictationBundle {
        schema_version: SCHEMA_VERSION,
        sync_id: sync_id.to_string(),
        updated_at: chrono::Utc::now().to_rfc3339(),
        device: device.to_string(),
        dictation: doc.clone(),
    };
    let dir = root.join("dictations");
    write_atomic(
        &dir.join(format!("{sync_id}.json")),
        &serde_json::to_vec_pretty(&bundle).map_err(|e| e.to_string())?,
    )?;
    let _ = std::fs::remove_file(dir.join(format!("{sync_id}.deleted.json")));
    hash(doc)
}

fn tombstone(root: &Path, sync_id: &str, device: &str) -> AppResult<()> {
    check_sync_id(sync_id)?;
    let dir = root.join("dictations");
    let t = Tombstone {
        schema_version: SCHEMA_VERSION,
        session_id: sync_id.to_string(),
        deleted_at: chrono::Utc::now().to_rfc3339(),
        device: device.to_string(),
    };
    write_atomic(
        &dir.join(format!("{sync_id}.deleted.json")),
        &serde_json::to_vec_pretty(&t).map_err(|e| e.to_string())?,
    )?;
    let _ = std::fs::remove_file(dir.join(format!("{sync_id}.json")));
    Ok(())
}

fn apply_row(conn: &Connection, sync_id: &str, doc: &DictationDoc, existing: Option<i64>) -> AppResult<i64> {
    let values = params![
        sync_id,
        doc.created_at,
        doc.transcript,
        doc.engine,
        doc.duration_ms,
        doc.grammar_llm_used as i64,
        doc.processing_time_ms,
        doc.model_id,
        doc.audio_source,
        doc.kind,
        doc.import_method,
        doc.original_transcript,
        doc.cleaned_transcript,
        doc.profile_name,
        doc.display_name,
        doc.origin_device,
        doc.archived as i64
    ];
    match existing {
        Some(id) => {
            conn.execute(
                &format!(
                    "UPDATE transcriptions SET created_at=?2,transcript=?3,engine=?4,duration_ms=?5,grammar_llm_used=?6,
                     processing_time_ms=?7,model_id=?8,audio_source=?9,kind=?10,import_method=?11,original_transcript=?12,
                     cleaned_transcript=?13,profile_name=?14,display_name=?15,origin_device=?16,archived=?17
                     WHERE sync_id=?1 AND id={id}"
                ),
                values,
            )?;
            Ok(id)
        }
        None => {
            conn.execute(
                "INSERT INTO transcriptions(sync_id,created_at,transcript,engine,duration_ms,grammar_llm_used,processing_time_ms,
                 model_id,audio_source,kind,import_method,original_transcript,cleaned_transcript,profile_name,display_name,origin_device,archived)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
                values,
            )?;
            Ok(conn.last_insert_rowid())
        }
    }
}

pub(crate) fn is_sync_id(id: &str) -> bool {
    id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit())
}

/// The entry a sync tool's temporary file is for: Syncthing writes
/// `.syncthing.<name>.tmp` (`~syncthing~<name>.tmp` on Windows) and renames it
/// into place when it has all of it.
fn in_flight_id(name: &str) -> Option<&str> {
    let inner = name
        .strip_prefix(".syncthing.")
        .or_else(|| name.strip_prefix("~syncthing~"))?
        .strip_suffix(".tmp")?;
    let id = inner
        .strip_suffix(".deleted.json")
        .or_else(|| inner.strip_suffix(".json"))?;
    is_sync_id(id).then_some(id)
}

/// Moves a sync tool's conflict copy of an entry to `conflicts/`. `current` is
/// the version that won (none for a deleted entry). True when something it
/// doesn't have was kept.
fn keep_copy(root: &Path, sync_id: &str, path: &Path, current: Option<&DictationDoc>) -> AppResult<bool> {
    // Anything that isn't a whole version of this entry stays where it is.
    let Some(copy) = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<DictationBundle>(&b).ok())
        .filter(|c| c.schema_version <= SCHEMA_VERSION && c.sync_id == sync_id)
    else {
        return Ok(false);
    };
    let content = hash(&copy.dictation)?;
    let new = keep_conflict_copy(root, &format!("dictation-{sync_id}"), path, &content)?;
    let differs = match current {
        Some(doc) => hash(doc)? != content,
        None => true,
    };
    Ok(new && differs)
}

fn read_folder(
    root: &Path,
    problems: &mut Vec<String>,
    conflicts: &mut usize,
) -> BTreeMap<String, RemoteDoc<DictationBundle>> {
    let mut out = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(root.join("dictations")) else {
        return out;
    };
    let mut copies = Vec::new();
    // Entries a sync tool is still writing (a deletion arrives as two files):
    // left alone until it has finished, so a removed entry isn't written back.
    let mut in_flight = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(id) = in_flight_id(&name) {
            in_flight.push(id.to_string());
            continue;
        }
        if name.starts_with('.') {
            continue;
        }
        // A link could point anywhere outside the folder: never followed.
        let is_link = entry.file_type().map_or(true, |t| !t.is_file());
        if is_link {
            if let Some(id) = name
                .strip_suffix(".deleted.json")
                .or_else(|| name.strip_suffix(".json"))
                .filter(|id| is_sync_id(id))
            {
                problems.push(format!("dictations/{name}: not a regular file; left alone"));
                out.insert(id.to_string(), RemoteDoc::Skip);
            }
            continue;
        }
        if let Some(id) = name.strip_suffix(".deleted.json") {
            match std::fs::read(entry.path())
                .ok()
                .and_then(|b| serde_json::from_slice::<Tombstone>(&b).ok())
            {
                Some(t) if t.session_id == id => {
                    out.entry(t.session_id).or_insert(RemoteDoc::Gone);
                }
                _ if is_sync_id(id) => {
                    out.entry(id.to_string()).or_insert(RemoteDoc::Skip);
                }
                _ => {}
            }
        } else if let Some(id) = name.strip_suffix(".json") {
            // Only names this module writes: a 32-hex id.
            if !is_sync_id(id) {
                if let Some(owner) = name
                    .get(..32)
                    .filter(|o| is_sync_id(o) && is_conflict_copy(&name, o, ".json"))
                {
                    copies.push((owner.to_string(), entry.path()));
                }
                continue;
            }
            match std::fs::read(entry.path())
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<DictationBundle>(&b).map_err(|e| e.to_string()))
            {
                Ok(b) if b.schema_version > SCHEMA_VERSION => {
                    problems.push(format!("dictations/{name}: made by a newer Taurscribe"));
                    out.insert(id.to_string(), RemoteDoc::Skip);
                }
                Ok(b) if b.sync_id == id => {
                    out.insert(b.sync_id.clone(), RemoteDoc::Here(b));
                }
                Ok(_) => {
                    problems.push(format!("dictations/{name}: belongs to another entry"));
                    out.insert(id.to_string(), RemoteDoc::Skip);
                }
                Err(e) => {
                    problems.push(format!("dictations/{name}: couldn't read it ({e})"));
                    out.insert(id.to_string(), RemoteDoc::Skip);
                }
            }
        }
    }
    for id in in_flight {
        out.insert(id, RemoteDoc::Skip);
    }
    // Only once the entry itself is whole: until then the sync tool isn't done.
    for (id, path) in copies {
        let current = match out.get(&id) {
            Some(RemoteDoc::Here(bundle)) => Some(&bundle.dictation),
            Some(RemoteDoc::Gone) => None,
            _ => continue,
        };
        match keep_copy(root, &id, &path, current) {
            Ok(true) => *conflicts += 1,
            Ok(false) => {}
            Err(e) => problems.push(format!("dictations: couldn't move a conflict copy ({e})")),
        }
    }
    out
}

fn save(conn: &Connection, sync_id: &str, local: &str, remote: &str) -> AppResult<()> {
    conn.execute(
        "INSERT INTO dictation_sync_state(sync_id,local_hash,remote_hash) VALUES(?1,?2,?3)
         ON CONFLICT(sync_id) DO UPDATE SET local_hash=?2, remote_hash=?3, missing_since=NULL",
        params![sync_id, local, remote],
    )?;
    Ok(())
}

/// How long a synced entry's file may be gone, with no deletion marker, before
/// it is written back.
const MARKER_WAIT_SECS: i64 = 10 * 60;

/// A sync tool may remove an entry's file before it delivers the deletion
/// marker. Until the marker has had time to arrive, the entry is left alone.
fn await_markers(
    conn: &Connection,
    local: &BTreeMap<String, (i64, DictationDoc)>,
    state: &HashMap<String, (String, String)>,
    remote: &mut BTreeMap<String, RemoteDoc<DictationBundle>>,
    now: i64,
) -> AppResult<()> {
    let waiting: HashMap<String, i64> = {
        let mut stmt =
            conn.prepare("SELECT sync_id,missing_since FROM dictation_sync_state WHERE missing_since IS NOT NULL")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let mark = |id: &str, since: Option<i64>| {
        conn.execute(
            "UPDATE dictation_sync_state SET missing_since=?2 WHERE sync_id=?1",
            params![id, since],
        )
    };
    for (id, (synced, _)) in state {
        if remote.contains_key(id) {
            if waiting.contains_key(id) {
                mark(id, None)?;
            }
            continue;
        }
        // Edited here since (an edit outlives a deletion) or deleted here too:
        // nothing to wait for.
        let Some((_, doc)) = local.get(id) else { continue };
        if hash(doc)? != *synced {
            continue;
        }
        let since = match waiting.get(id) {
            Some(&since) => since,
            None => {
                mark(id, Some(now))?;
                now
            }
        };
        if now - since < MARKER_WAIT_SECS {
            remote.insert(id.clone(), RemoteDoc::Skip);
        }
    }
    Ok(())
}

fn forget(conn: &Connection, sync_id: &str) -> AppResult<()> {
    conn.execute("DELETE FROM dictation_sync_state WHERE sync_id=?1", [sync_id])?;
    Ok(())
}

fn local_hash(conn: &Connection, sync_id: &str, me: &str) -> AppResult<String> {
    match read_local(conn, Some(sync_id), me)?.get(sync_id) {
        Some((_, doc)) => hash(doc),
        None => Ok(String::new()),
    }
}

struct DictationsSync<'a> {
    root: &'a Path,
    recordings: &'a Path,
    me: &'a DeviceInfo,
    report: &'a mut PassReport,
}

impl SyncCollection for DictationsSync<'_> {
    type Local = (i64, DictationDoc);
    type Remote = DictationBundle;
    type Cursor = (String, String);
    type Prepared = ();

    const LABEL: &'static str = "dictation ";

    fn local_fp(&self, local: &Self::Local) -> AppResult<String> {
        hash(&local.1)
    }

    fn remote_fp(&self, remote: &Self::Remote) -> AppResult<String> {
        hash(&remote.dictation)
    }

    fn current_local_fp(&self, conn: &Connection, id: &str) -> AppResult<String> {
        local_hash(conn, id, &self.me.id)
    }

    fn stored_local<'a>(&self, cursor: &'a Self::Cursor) -> &'a str {
        cursor.0.as_str()
    }

    fn stored_remote<'a>(&self, cursor: &'a Self::Cursor) -> &'a str {
        cursor.1.as_str()
    }

    fn same_content(&self, local: &Self::Local, remote: &Self::Remote, _local_fp: &str, _remote_fp: &str) -> bool {
        local.1 == remote.dictation
    }

    fn write_out(
        &self,
        id: &str,
        local: &Self::Local,
        _remote: Option<&Self::Remote>,
        _cached: Option<&Self::Cursor>,
    ) -> AppResult<Self::Cursor> {
        let h = write(self.root, id, &local.1, &self.me.name)?;
        Ok((h.clone(), h))
    }

    fn save_cursor(&self, tx: &Connection, id: &str, cursor: &Self::Cursor) -> AppResult<()> {
        save(tx, id, &cursor.0, &cursor.1)
    }

    fn forget_cursor(&self, tx: &Connection, id: &str) -> AppResult<()> {
        forget(tx, id)
    }

    fn write_tombstone(&self, id: &str, _remote: Option<&Self::Remote>) -> AppResult<()> {
        tombstone(self.root, id, &self.me.name)
    }

    fn adopt_matching(
        &self,
        conn: &Connection,
        id: &str,
        _local: &Self::Local,
        _remote: &Self::Remote,
        local_fp: &str,
        remote_fp: &str,
    ) -> AppResult<()> {
        in_transaction(conn, |tx| save(tx, id, local_fp, remote_fp))
    }

    fn prepare(
        &self,
        _id: &str,
        _remote: &Self::Remote,
        _local: Option<&Self::Local>,
        _cached: Option<&Self::Cursor>,
    ) -> AppResult<Self::Prepared> {
        Ok(())
    }

    fn apply(
        &self,
        tx: &Connection,
        id: &str,
        remote: &Self::Remote,
        local: Option<&Self::Local>,
        _prepared: &Self::Prepared,
    ) -> AppResult<(i64, Self::Cursor)> {
        let row = apply_row(tx, id, &remote.dictation, local.map(|item| item.0))?;
        let saved_local = local_hash(tx, id, &self.me.id)?;
        let saved_remote = hash(&remote.dictation)?;
        Ok((row, (saved_local, saved_remote)))
    }

    fn keep_remote_conflict(
        &self,
        id: &str,
        remote: &Self::Remote,
        _local: &Self::Local,
        _cached: &Self::Cursor,
    ) -> AppResult<bool> {
        check_sync_id(id)?;
        keep_conflict_file(self.root, &format!("dictation-{id}"), &hash(&remote.dictation)?, remote)?;
        Ok(true)
    }

    fn keep_local_conflict(&self, id: &str, local: &Self::Local) -> AppResult<()> {
        check_sync_id(id)?;
        keep_conflict_file(
            self.root,
            &format!("dictation-{id}"),
            &hash(&local.1)?,
            &DictationBundle {
                schema_version: SCHEMA_VERSION,
                sync_id: id.to_string(),
                updated_at: chrono::Utc::now().to_rfc3339(),
                device: self.me.name.clone(),
                dictation: local.1.clone(),
            },
        )
    }

    fn remove_local(&self, conn: &Connection, id: &str, local: &Self::Local, local_fp: &str) -> AppResult<Option<i64>> {
        // The normal delete, so the dictation's review recording goes too.
        let audio = self.recordings.join("audio");
        let removed = crate::library::commands::history::delete_history_entry_if(
            conn,
            local.0,
            || Ok(audio),
            |tx| {
                if local_hash(tx, id, &self.me.id)? != local_fp {
                    return Ok(false);
                }
                forget(tx, id)?;
                Ok(true)
            },
        )?;
        Ok(removed.then_some(local.0))
    }

    fn on_exported(&mut self) {
        self.report.dictations_sent += 1;
    }

    fn on_imported(&mut self, _row: i64, _had_local: bool) {
        self.report.dictations_received += 1;
        self.report.changed_dictations = true;
    }

    fn on_removed(&mut self, _row: i64) {
        self.report.dictations_removed += 1;
        self.report.changed_dictations = true;
    }

    fn on_conflict(&mut self) {
        self.report.conflicts += 1;
    }

    fn on_problem(&mut self, problem: String) {
        self.report.problems.push(problem);
    }
}

/// One pass over the dictations; adds what it did to `report`.
pub(super) fn sync_dictations(
    conn: &Connection,
    root: &Path,
    recordings: &Path,
    me: &DeviceInfo,
    report: &mut PassReport,
) -> AppResult<()> {
    ensure_schema(conn)?;
    let state: HashMap<String, (String, String)> = {
        let mut stmt = conn.prepare("SELECT sync_id,local_hash,remote_hash FROM dictation_sync_state")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?))))?;
        rows.collect::<Result<_, _>>()?
    };
    let local = read_local(conn, None, &me.id)?;
    let mut remote = read_folder(root, &mut report.problems, &mut report.conflicts);
    await_markers(conn, &local, &state, &mut remote, chrono::Utc::now().timestamp())?;
    let mut collection = DictationsSync {
        root,
        recordings,
        me,
        report,
    };
    reconcile(conn, &mut collection, &local, &remote, &state);
    Ok(())
}
