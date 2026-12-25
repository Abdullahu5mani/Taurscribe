//! Merging a backup database into this computer's database and rewriting
//! recording paths to this computer's meetings folder.
use super::{columns, count, table_exists, RestoreReport, PATH_COLUMNS};
use crate::app::error::AppResult;
use rusqlite::{params_from_iter, types::Value, Connection};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// A path inside the backup's meetings folder, moved under this computer's.
/// Paths elsewhere (a file you transcribed, say) are left as they are.
fn rehome(value: &str, old_root: &str, new_root: &Path) -> Option<String> {
    // `E:\` or `/Volumes/Audio/`: a trailing separator ends the root, it
    // isn't part of it. A bare "/" stays as it is.
    let trimmed = old_root.trim_end_matches(['/', '\\']);
    let old_root = if trimmed.is_empty() { old_root } else { trimmed };
    let rest = value.strip_prefix(old_root)?;
    if !(rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\')) {
        return None;
    }
    let mut out = new_root.to_path_buf();
    for part in rest.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".") {
        // A backup is a file someone may have edited: `..` would climb out
        // of the meetings folder, and a drive ("C:") or other prefix would
        // replace it, so such a path is left as it was.
        let mut parts = Path::new(part).components();
        let plain = matches!(parts.next(), Some(std::path::Component::Normal(_))) && parts.next().is_none();
        if !plain || part.contains(':') {
            return None;
        }
        out.push(part);
    }
    Some(out.to_string_lossy().into_owned())
}

/// Rewrites one stored value: a path, or a JSON list of paths.
pub(super) fn rehome_value(value: &str, old_root: &str, new_root: &Path) -> AppResult<Option<String>> {
    if old_root.is_empty() || old_root == new_root.to_string_lossy() {
        return Ok(None);
    }
    if value.trim_start().starts_with('[') {
        let Ok(list) = serde_json::from_str::<Vec<String>>(value) else {
            return rehome_merge_turns(value, old_root, new_root);
        };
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
        return if changed {
            Ok(Some(serde_json::to_string(&list)?))
        } else {
            Ok(None)
        };
    }
    Ok(rehome(value, old_root, new_root))
}

/// A speaker-merge undo record (`turns_json`) with each `turn_id` changed to
/// the id that turn got here; None when one isn't in `turn_map` or it's unreadable.
fn remap_merge_turn_ids(json: &str, turn_map: &HashMap<i64, i64>) -> Option<String> {
    let mut turns = serde_json::from_str::<Vec<serde_json::Value>>(json).ok()?;
    for turn in &mut turns {
        let old = turn.get("turn_id")?.as_i64()?;
        turn["turn_id"] = (*turn_map.get(&old)?).into();
    }
    serde_json::to_string(&turns).ok()
}

/// A speaker-merge undo record: turns whose `snippet_path` is a path and whose
/// `candidate_snippets` is a JSON list of paths encoded as a string.
fn rehome_merge_turns(value: &str, old_root: &str, new_root: &Path) -> AppResult<Option<String>> {
    let Ok(mut turns) = serde_json::from_str::<Vec<serde_json::Value>>(value) else {
        return Ok(None);
    };
    let mut changed = false;
    for turn in turns.iter_mut().filter(|t| t.is_object()) {
        if let Some(path) = turn
            .get("snippet_path")
            .and_then(|v| v.as_str())
            .and_then(|p| rehome(p, old_root, new_root))
        {
            turn["snippet_path"] = path.into();
            changed = true;
        }
        let list = turn
            .get("candidate_snippets")
            .and_then(|v| v.as_str())
            .filter(|l| serde_json::from_str::<Vec<String>>(l).is_ok())
            .map(str::to_owned);
        if let Some(next) = match list {
            Some(list) => rehome_value(&list, old_root, new_root)?,
            None => None,
        } {
            turn["candidate_snippets"] = next.into();
            changed = true;
        }
    }
    if changed {
        Ok(Some(serde_json::to_string(&turns)?))
    } else {
        Ok(None)
    }
}

/// Points every stored path in `conn` at this computer's meetings folder.
pub(super) fn rehome_all(conn: &Connection, old_root: &str, new_root: &Path) -> AppResult<()> {
    for (table, column) in PATH_COLUMNS {
        if !columns(conn, table)?.iter().any(|c| c == column) {
            continue;
        }
        let rows: Vec<(i64, String)> = conn
            .prepare(&format!(
                "SELECT rowid, {column} FROM {table} WHERE {column} IS NOT NULL"
            ))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (rowid, value) in rows {
            if let Some(new) = rehome_value(&value, old_root, new_root)? {
                conn.execute(
                    &format!("UPDATE {table} SET {column}=?1 WHERE rowid=?2"),
                    rusqlite::params![new, rowid],
                )?;
            }
        }
    }
    Ok(())
}

/// Copies rows for one table from `src` into `dst`, caching column intersection,
/// path-column indices, and SQL once per table instead of introspecting per row.
struct TableCopier {
    active: bool,
    cols: Vec<String>,
    names: Vec<String>,
    path_indices: Vec<usize>,
    select_prefix: String,
    insert_sql: String,
}

impl TableCopier {
    fn new(src: &Connection, dst: &Connection, table: &str, skip: &[&str], extra_set_cols: &[&str]) -> AppResult<Self> {
        let dst_cols: HashSet<String> = columns(dst, table)?.into_iter().collect();
        if dst_cols.is_empty() || !table_exists(src, table)? {
            return Ok(Self {
                active: false,
                cols: Vec::new(),
                names: Vec::new(),
                path_indices: Vec::new(),
                select_prefix: String::new(),
                insert_sql: String::new(),
            });
        }
        let cols: Vec<String> = columns(src, table)?
            .into_iter()
            .filter(|c| dst_cols.contains(c) && !skip.contains(&c.as_str()))
            .collect();
        let mut names = cols.clone();
        for &c in extra_set_cols {
            if !names.iter().any(|n| n == c) && dst_cols.contains(c) {
                names.push(c.to_string());
            }
        }
        let path_indices = cols
            .iter()
            .enumerate()
            .filter(|(_, c)| PATH_COLUMNS.iter().any(|(t, col)| *t == table && *col == c.as_str()))
            .map(|(i, _)| i)
            .collect();
        let select_prefix = format!(
            "SELECT rowid{} FROM \"{table}\"",
            cols.iter().map(|c| format!(", \"{c}\"")).collect::<String>()
        );
        let insert_sql = format!(
            "INSERT OR IGNORE INTO \"{table}\" ({}) VALUES ({})",
            names.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(","),
            vec!["?"; names.len()].join(",")
        );
        Ok(Self {
            active: !names.is_empty(),
            cols,
            names,
            path_indices,
            select_prefix,
            insert_sql,
        })
    }

    fn col_index(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }

    fn copy_where(
        &self,
        src: &Connection,
        dst: &Connection,
        filter: Option<&str>,
        params: &[Value],
        set: &[(&str, Value)],
        rehome_from: (&str, &Path),
    ) -> AppResult<Vec<(i64, i64)>> {
        self.copy_where_mapped(src, dst, filter, params, rehome_from, |values| {
            for (c, v) in set {
                if let Some(i) = self.col_index(c) {
                    values[i] = v.clone();
                }
            }
            true
        })
    }

    fn copy_where_mapped(
        &self,
        src: &Connection,
        dst: &Connection,
        filter: Option<&str>,
        params: &[Value],
        rehome_from: (&str, &Path),
        mut transform: impl FnMut(&mut Vec<Value>) -> bool,
    ) -> AppResult<Vec<(i64, i64)>> {
        if !self.active {
            return Ok(Vec::new());
        }
        let select = match filter {
            Some(f) => format!("{} WHERE {f}", self.select_prefix),
            None => self.select_prefix.clone(),
        };
        let mut stmt = src.prepare_cached(&select)?;
        let rows: Vec<(i64, Vec<Value>)> = stmt
            .query_map(params_from_iter(params.iter()), |r| {
                let mut values = Vec::with_capacity(self.names.len());
                for i in 0..self.cols.len() {
                    values.push(r.get::<_, Value>(i + 1)?);
                }
                values.resize(self.names.len(), Value::Null);
                Ok((r.get(0)?, values))
            })?
            .collect::<Result<_, _>>()?;
        let mut insert_stmt = dst.prepare_cached(&self.insert_sql)?;
        let mut added = Vec::new();
        for (old, mut values) in rows {
            for &i in &self.path_indices {
                if let Value::Text(ref t) = values[i] {
                    if let Some(new) = rehome_value(t, rehome_from.0, rehome_from.1)? {
                        values[i] = Value::Text(new);
                    }
                }
            }
            if !transform(&mut values) {
                continue;
            }
            if insert_stmt.execute(params_from_iter(values.iter()))? > 0 {
                added.push((old, dst.last_insert_rowid()));
            }
        }
        Ok(added)
    }
}

fn texts(conn: &Connection, sql: &str) -> AppResult<HashSet<String>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// A dictation's id, time, text, sync id and job id: what tells copies apart.
type DictationKey = (i64, String, String, Option<String>, Option<String>);

/// Adds what the backup has and this computer doesn't.
pub(super) fn merge(src: &Connection, dst: &Connection, old_root: &str, new_root: &Path) -> AppResult<RestoreReport> {
    // Immediate: the merge reads what's here and then writes, so it takes the
    // write lock up front rather than failing at the end.
    let tx = rusqlite::Transaction::new_unchecked(dst, rusqlite::TransactionBehavior::Immediate)?;
    let dst: &Connection = &tx;
    let re = (old_root, new_root);
    let mut report = RestoreReport::default();

    // Meetings, by their session id, with everything that hangs off them.
    let have: HashSet<String> = texts(dst, "SELECT session_id FROM meetings")?;
    let mut meeting_map: HashMap<i64, i64> = HashMap::new();
    let incoming: Vec<(i64, String)> = src
        .prepare("SELECT id, session_id FROM meetings ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;

    let meetings_copier = TableCopier::new(src, dst, "meetings", &["id"], &[])?;
    let turns_copier = TableCopier::new(src, dst, "meeting_turns", &["id"], &["meeting_id"])?;
    let words_copier = TableCopier::new(src, dst, "meeting_word_timings", &[], &["turn_id"])?;
    let bookmarks_copier = TableCopier::new(src, dst, "meeting_bookmarks", &[], &["meeting_id"])?;
    let tags_copier = TableCopier::new(src, dst, "meeting_tags", &[], &["meeting_id"])?;
    let merges_copier = TableCopier::new(src, dst, "meeting_speaker_merges", &["id"], &["meeting_id"])?;

    for (old, session) in incoming {
        if have.contains(&session) {
            report.meetings_skipped += 1;
            continue;
        }
        let added = meetings_copier.copy_where(src, dst, Some("id=?1"), &[Value::Integer(old)], &[], re)?;
        let Some(&(_, new)) = added.first() else { continue };
        meeting_map.insert(old, new);
        report.meeting_ids.push(new);
        report.meetings_added += 1;
        let m = Value::Integer(new);
        let old_param = [Value::Integer(old)];
        let mut turn_map: HashMap<i64, i64> = HashMap::new();
        for (old_turn, new_turn) in turns_copier.copy_where(
            src,
            dst,
            Some("meeting_id=?1"),
            &old_param,
            &[("meeting_id", m.clone())],
            re,
        )? {
            words_copier.copy_where(
                src,
                dst,
                Some("turn_id=?1"),
                &[Value::Integer(old_turn)],
                &[("turn_id", Value::Integer(new_turn))],
                re,
            )?;
            turn_map.insert(old_turn, new_turn);
        }
        bookmarks_copier.copy_where(
            src,
            dst,
            Some("meeting_id=?1"),
            &old_param,
            &[("meeting_id", m.clone())],
            re,
        )?;
        tags_copier.copy_where(
            src,
            dst,
            Some("meeting_id=?1"),
            &old_param,
            &[("meeting_id", m.clone())],
            re,
        )?;
        // Undo records name turns by id, and the turns just got new ids here.
        let merge_meeting_col = merges_copier.col_index("meeting_id");
        let merge_turns_col = merges_copier.col_index("turns_json");
        merges_copier.copy_where_mapped(src, dst, Some("meeting_id=?1"), &old_param, re, |values| {
            if let Some(i) = merge_meeting_col {
                values[i] = m.clone();
            }
            let Some(i) = merge_turns_col else { return true };
            let Value::Text(json) = &values[i] else { return true };
            match remap_merge_turn_ids(json, &turn_map) {
                Some(remapped) => {
                    values[i] = Value::Text(remapped);
                    true
                }
                // A turn it names isn't in the backup: the undo can't be done right, so it's left out.
                None => false,
            }
        })?;
    }

    // Speakers, by name: someone already here keeps their own voiceprints.
    if table_exists(src, "speaker_vault")? {
        // Lower-cased here: SQLite's `lower` only knows A to Z.
        let names: HashSet<String> = texts(dst, "SELECT name FROM speaker_vault")?
            .iter()
            .map(|name| name.trim().to_lowercase())
            .collect();
        let people: Vec<(String, String)> = src
            .prepare("SELECT id, name FROM speaker_vault")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let vault_copier = TableCopier::new(src, dst, "speaker_vault", &[], &[])?;
        let voiceprints_copier = TableCopier::new(src, dst, "speaker_voiceprints", &["id"], &["meeting_id"])?;
        let rejections_copier = TableCopier::new(src, dst, "speaker_rejections", &[], &["meeting_id"])?;
        let vp_meeting_col = voiceprints_copier.col_index("meeting_id");
        let rej_meeting_col = rejections_copier.col_index("meeting_id");

        for (id, name) in people {
            if names.contains(&name.trim().to_lowercase()) {
                continue;
            }
            let id_param = [Value::Text(id)];
            if vault_copier
                .copy_where(src, dst, Some("id=?1"), &id_param, &[], re)?
                .is_empty()
            {
                continue;
            }
            report.speakers_added += 1;
            voiceprints_copier.copy_where_mapped(src, dst, Some("person_id=?1"), &id_param, re, |values| {
                if let Some(col) = vp_meeting_col {
                    values[col] = match values[col] {
                        Value::Integer(m) => meeting_map.get(&m).map_or(Value::Null, |&new_m| Value::Integer(new_m)),
                        _ => Value::Null,
                    };
                }
                true
            })?;
            if let Some(meeting_col) = rej_meeting_col {
                rejections_copier.copy_where_mapped(src, dst, Some("person_id=?1"), &id_param, re, |values| {
                    match values[meeting_col] {
                        Value::Integer(old_m) => match meeting_map.get(&old_m) {
                            Some(&new_m) => {
                                values[meeting_col] = Value::Integer(new_m);
                                true
                            }
                            None => false,
                        },
                        _ => false,
                    }
                })?;
            }
        }
        if count(dst, "my_voice")? == 0 {
            TableCopier::new(src, dst, "my_voice", &["id"], &[])?.copy_where(src, dst, None, &[], &[], re)?;
        }
        TableCopier::new(src, dst, "voice_file_prints", &[], &[])?.copy_where(src, dst, None, &[], &[], re)?;
    }

    // Dictations, by their sync id, else their time and text.
    let sync_ids = texts(dst, "SELECT sync_id FROM transcriptions WHERE sync_id IS NOT NULL")?;
    let job_ids = texts(dst, "SELECT job_id FROM transcriptions WHERE job_id IS NOT NULL")?;
    let same: HashSet<(String, String)> = dst
        .prepare("SELECT created_at, transcript FROM transcriptions")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let src_trans_cols = columns(src, "transcriptions")?;
    let has_sync = src_trans_cols.iter().any(|c| c == "sync_id");
    let has_job = src_trans_cols.iter().any(|c| c == "job_id");
    let dictations: Vec<DictationKey> = src
        .prepare(&format!(
            "SELECT id, created_at, transcript, {}, {} FROM transcriptions ORDER BY id",
            if has_sync { "sync_id" } else { "NULL" },
            if has_job { "job_id" } else { "NULL" }
        ))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<Result<_, _>>()?;
    let trans_copier = TableCopier::new(src, dst, "transcriptions", &["id"], &[])?;
    for (id, at, text, sync_id, job_id) in dictations {
        let dup = sync_id.as_ref().is_some_and(|s| sync_ids.contains(s))
            || job_id.as_ref().is_some_and(|j| job_ids.contains(j))
            || same.contains(&(at, text));
        // A sync id names a file in the sync folder: one this app didn't make
        // is dropped, and the entry gets a fresh one when it next syncs.
        let bad_sync_id: &[(&str, Value)] = if sync_id
            .as_deref()
            .is_some_and(|s| !crate::library::meeting_sync::is_sync_id(s))
        {
            &[("sync_id", Value::Null)]
        } else {
            &[]
        };
        if dup
            || trans_copier
                .copy_where(src, dst, Some("id=?1"), &[Value::Integer(id)], bad_sync_id, re)?
                .is_empty()
        {
            report.dictations_skipped += 1;
        } else {
            report.dictations_added += 1;
        }
    }

    // The computers' names, so where each came from still reads right.
    crate::library::meeting_sync::merge_device_rows(src, dst)?;
    tx.commit()?;
    Ok(report)
}
