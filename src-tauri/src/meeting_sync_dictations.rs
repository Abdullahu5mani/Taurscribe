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

pub(super) fn read_local(conn: &Connection, only: Option<&str>, me: &str) -> AppResult<BTreeMap<String, (i64, DictationDoc)>> {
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
    Ok(rows.collect::<Result<_, _>>()?)
}

fn write(root: &Path, sync_id: &str, doc: &DictationDoc, device: &str) -> AppResult<String> {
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

fn is_sync_id(id: &str) -> bool {
    id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit())
}

fn read_folder(root: &Path, problems: &mut Vec<String>) -> BTreeMap<String, RemoteDoc<DictationBundle>> {
    let mut out = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(root.join("dictations")) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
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
            // Only names this module writes: a 32-hex id. Conflict copies don't match.
            if !is_sync_id(id) {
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
    out
}

fn save(conn: &Connection, sync_id: &str, local: &str, remote: &str) -> AppResult<()> {
    conn.execute(
        "INSERT INTO dictation_sync_state(sync_id,local_hash,remote_hash) VALUES(?1,?2,?3)
         ON CONFLICT(sync_id) DO UPDATE SET local_hash=?2, remote_hash=?3",
        params![sync_id, local, remote],
    )?;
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

    fn keep_remote_conflict(&self, id: &str, remote: &Self::Remote) -> AppResult<()> {
        keep_conflict_file(self.root, &format!("dictation-{id}"), &hash(&remote.dictation)?, remote)
    }

    fn keep_local_conflict(&self, id: &str, local: &Self::Local) -> AppResult<()> {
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

    fn remove_local(&self, conn: &Connection, id: &str, local: &Self::Local) -> AppResult<i64> {
        // The normal delete, so the dictation's review recording goes too.
        let audio = self.recordings.join("audio");
        crate::commands::history::delete_history_entry(conn, local.0, || Ok(audio))?;
        in_transaction(conn, |tx| forget(tx, id))?;
        Ok(local.0)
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
    let remote = read_folder(root, &mut report.problems);
    let mut collection = DictationsSync {
        root,
        recordings,
        me,
        report,
    };
    reconcile(conn, &mut collection, &local, &remote, &state);
    Ok(())
}
