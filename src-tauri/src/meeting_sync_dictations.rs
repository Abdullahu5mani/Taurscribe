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

fn hash(doc: &DictationDoc) -> String {
    hex(&Sha256::digest(serde_json::to_vec(doc).unwrap_or_default()))
}

const COLUMNS: &str =
    "id,sync_id,created_at,transcript,engine,duration_ms,grammar_llm_used,processing_time_ms,model_id,
    audio_source,kind,import_method,original_transcript,cleaned_transcript,profile_name,display_name,origin_device";

fn read_local(conn: &Connection, only: Option<&str>, me: &str) -> AppResult<BTreeMap<String, (i64, DictationDoc)>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM transcriptions WHERE ?1 IS NULL OR sync_id=?1"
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
    Ok(hash(doc))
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

fn apply(conn: &Connection, sync_id: &str, doc: &DictationDoc, existing: Option<i64>) -> AppResult<i64> {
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
        doc.origin_device
    ];
    match existing {
        Some(id) => {
            conn.execute(
                &format!(
                    "UPDATE transcriptions SET created_at=?2,transcript=?3,engine=?4,duration_ms=?5,grammar_llm_used=?6,
                     processing_time_ms=?7,model_id=?8,audio_source=?9,kind=?10,import_method=?11,original_transcript=?12,
                     cleaned_transcript=?13,profile_name=?14,display_name=?15,origin_device=?16 WHERE sync_id=?1 AND id={id}"
                ),
                values,
            )?;
            Ok(id)
        }
        None => {
            conn.execute(
                "INSERT INTO transcriptions(sync_id,created_at,transcript,engine,duration_ms,grammar_llm_used,processing_time_ms,
                 model_id,audio_source,kind,import_method,original_transcript,cleaned_transcript,profile_name,display_name,origin_device)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
                values,
            )?;
            Ok(conn.last_insert_rowid())
        }
    }
}

enum Remote {
    Entry(Box<DictationBundle>),
    Deleted,
}

fn read_folder(root: &Path, problems: &mut Vec<String>) -> BTreeMap<String, Remote> {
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
            if let Some(t) = std::fs::read(entry.path())
                .ok()
                .and_then(|b| serde_json::from_slice::<Tombstone>(&b).ok())
                .filter(|t| t.session_id == id)
            {
                out.entry(t.session_id).or_insert(Remote::Deleted);
            }
        } else if let Some(id) = name.strip_suffix(".json") {
            // Only names this module writes: a 32-hex id. Conflict copies don't match.
            if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
                continue;
            }
            match std::fs::read(entry.path())
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<DictationBundle>(&b).map_err(|e| e.to_string()))
            {
                Ok(b) if b.schema_version > SCHEMA_VERSION => {
                    problems.push(format!("dictations/{name}: made by a newer Taurscribe"))
                }
                Ok(b) if b.sync_id == id => {
                    out.insert(b.sync_id.clone(), Remote::Entry(Box::new(b)));
                }
                Ok(_) => problems.push(format!("dictations/{name}: belongs to another entry")),
                Err(e) => problems.push(format!("dictations/{name}: couldn't read it ({e})")),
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
    Ok(read_local(conn, Some(sync_id), me)?
        .get(sync_id)
        .map(|(_, d)| hash(d))
        .unwrap_or_default())
}

/// One pass over the dictations; adds what it did to `report`.
pub(super) fn sync_dictations(
    conn: &Connection,
    root: &Path,
    me: &DeviceInfo,
    report: &mut PassReport,
) -> AppResult<()> {
    ensure_schema(conn)?;
    let mut state: HashMap<String, (String, String)> = {
        let mut stmt = conn.prepare("SELECT sync_id,local_hash,remote_hash FROM dictation_sync_state")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?))))?;
        rows.collect::<Result<_, _>>()?
    };
    let local = read_local(conn, None, &me.id)?;
    let remote = read_folder(root, &mut report.problems);
    let ids: BTreeSet<String> = local.keys().chain(remote.keys()).chain(state.keys()).cloned().collect();
    for sid in ids {
        let s = state.remove(&sid);
        let outcome = (|| -> AppResult<()> {
            match (local.get(&sid), remote.get(&sid)) {
                (Some((_, doc)), None) => {
                    let h = write(root, &sid, doc, &me.name)?;
                    save(conn, &sid, &h, &h)?;
                    report.dictations_sent += 1;
                }
                (Some((id, doc)), Some(Remote::Entry(b))) => {
                    let (lh, bh) = (hash(doc), hash(&b.dictation));
                    let (local_changed, remote_changed) = match &s {
                        Some((l, r)) => (lh != *l, bh != *r),
                        None => (false, lh != bh),
                    };
                    if local_changed {
                        if remote_changed {
                            keep_conflict_file(root, &format!("dictation-{sid}"), &b);
                            report.conflicts += 1;
                        }
                        let h = write(root, &sid, doc, &me.name)?;
                        save(conn, &sid, &h, &h)?;
                        report.dictations_sent += 1;
                    } else if remote_changed {
                        apply(conn, &sid, &b.dictation, Some(*id))?;
                        save(conn, &sid, &local_hash(conn, &sid, &me.id)?, &bh)?;
                        report.dictations_received += 1;
                        report.changed_dictations = true;
                    } else if s.is_none() {
                        save(conn, &sid, &lh, &bh)?;
                    }
                }
                (Some((id, doc)), Some(Remote::Deleted)) => match &s {
                    Some((l, _)) if hash(doc) == *l => {
                        conn.execute("DELETE FROM transcriptions WHERE id=?1", [id])?;
                        forget(conn, &sid)?;
                        report.dictations_removed += 1;
                        report.changed_dictations = true;
                    }
                    _ => {
                        let h = write(root, &sid, doc, &me.name)?;
                        save(conn, &sid, &h, &h)?;
                        report.dictations_sent += 1;
                    }
                },
                (None, Some(Remote::Entry(b))) => match &s {
                    Some((_, r)) if hash(&b.dictation) == *r => {
                        tombstone(root, &sid, &me.name)?;
                        forget(conn, &sid)?;
                    }
                    _ => {
                        apply(conn, &sid, &b.dictation, None)?;
                        save(conn, &sid, &local_hash(conn, &sid, &me.id)?, &hash(&b.dictation))?;
                        report.dictations_received += 1;
                        report.changed_dictations = true;
                    }
                },
                (None, Some(Remote::Deleted)) => forget(conn, &sid)?,
                (None, None) => {
                    tombstone(root, &sid, &me.name)?;
                    forget(conn, &sid)?;
                }
            }
            Ok(())
        })();
        if let Err(e) = outcome {
            report.problems.push(format!("dictation {sid}: {e}"));
        }
    }
    Ok(())
}
