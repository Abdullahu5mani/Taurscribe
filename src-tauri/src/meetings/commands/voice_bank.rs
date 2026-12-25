//! Voice bank: several voiceprints per Speaker Vault person instead of one
//! blurred average, and the user's yes / no answers about who is who.
//!
//! * Every voice sample the user confirms (a meeting speaker named as the
//!   person, a "Find more samples" suggestion added, an "Is this Dana?" yes)
//!   is kept as its own voiceprint in `speaker_voiceprints`.
//! * A person matches a new speaker by their CLOSEST voiceprint, so a laptop
//!   mic, a phone and a room each get their own reference.
//! * "Not them" answers are kept in `speaker_rejections`: that speaker is never
//!   suggested for the person again, and a later speaker who sounds more like a
//!   rejected sample than like the person is not labelled as them.
//!
//! Candidates come from the voice files the diarizer writes for each meeting
//! speaker (their speech back to back, from the full-quality recording), so a
//! suggestion is one speaker in one past meeting.

use super::meetings::{average_embedding, open_connection, speaker_model_installed};
use crate::app::error::{AppError, AppResult};
use crate::meetings::speaker_embedding::{cosine_similarity, VaultSpeakerEmbedding};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::Path;

/// Below this a "Find more samples" candidate is not worth listening to.
pub const SUGGEST_FLOOR: f32 = 0.40;
/// Below this "Is this Dana?" is not asked after a meeting.
pub const ASK_FLOOR: f32 = 0.45;

pub(crate) fn ensure_voice_bank_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS speaker_voiceprints (
            id              INTEGER PRIMARY KEY AUTOINCREMENT,
            person_id       TEXT NOT NULL,
            embedding_json  TEXT NOT NULL,
            clip_path       TEXT,
            meeting_id      INTEGER,
            created_at      TEXT NOT NULL
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_voiceprints_person_clip
            ON speaker_voiceprints(person_id, clip_path);
        CREATE INDEX IF NOT EXISTS idx_voiceprints_person
            ON speaker_voiceprints(person_id);

        CREATE TABLE IF NOT EXISTS speaker_rejections (
            person_id       TEXT NOT NULL,
            meeting_id      INTEGER NOT NULL,
            speaker_id      TEXT NOT NULL,
            embedding_json  TEXT,
            created_at      TEXT NOT NULL,
            PRIMARY KEY (person_id, meeting_id, speaker_id)
        );

        -- Voiceprints of meeting speakers' voice files, computed once.
        CREATE TABLE IF NOT EXISTS voice_file_prints (
            path            TEXT PRIMARY KEY,
            embedding_json  TEXT NOT NULL
        );

        -- People enrolled before the voice bank: their averaged voiceprint
        -- becomes their first sample.
        INSERT OR IGNORE INTO speaker_voiceprints (person_id, embedding_json, clip_path, created_at)
            SELECT v.id, v.embedding_json, v.snippet_path, v.created_at FROM speaker_vault v
            WHERE v.embedding_json IS NOT NULL AND v.embedding_json != ''
              AND NOT EXISTS (SELECT 1 FROM speaker_voiceprints p WHERE p.person_id = v.id);
        "#,
    )
    .map_err(|e| format!("Failed to initialize the voice bank: {e}"))
    .map_err(AppError::from)
}

fn parse(json: &str) -> Option<Vec<f32>> {
    serde_json::from_str::<Vec<f32>>(json).ok().filter(|e| !e.is_empty())
}

/// Keeps one more voiceprint for a person (a clip already kept is ignored).
pub(crate) fn add_voiceprint(
    conn: &Connection,
    person_id: &str,
    embedding: &[f32],
    clip: Option<&str>,
    meeting_id: Option<i64>,
) -> AppResult<()> {
    let json = serde_json::to_string(embedding)?;
    conn.execute(
        "INSERT OR IGNORE INTO speaker_voiceprints (person_id, embedding_json, clip_path, meeting_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![person_id, json, clip, meeting_id, Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

/// Every voiceprint of every person (one entry per sample), for matching.
pub(crate) fn load_voiceprints(conn: &Connection) -> Vec<VaultSpeakerEmbedding> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT p.person_id, v.name, p.embedding_json, p.clip_path FROM speaker_voiceprints p JOIN speaker_vault v ON v.id = p.person_id",
    ) else {
        return Vec::new();
    };
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    });
    let Ok(rows) = rows else { return Vec::new() };
    rows.flatten()
        .filter_map(|(id, name, json, clip)| {
            parse(&json).map(|embedding| VaultSpeakerEmbedding {
                speaker_id: id,
                display_name: name,
                embedding,
                snippet_path: clip,
            })
        })
        .collect()
}

/// Rejected samples per person: (person id, voiceprint).
pub(crate) fn load_rejections(conn: &Connection) -> Vec<(String, Vec<f32>)> {
    let Ok(mut stmt) =
        conn.prepare("SELECT person_id, embedding_json FROM speaker_rejections WHERE embedding_json IS NOT NULL")
    else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))) else {
        return Vec::new();
    };
    rows.flatten()
        .filter_map(|(p, json)| parse(&json).map(|e| (p, e)))
        .collect()
}

/// How many of a person's closest samples are averaged into their match
/// score. With few samples the closest one decides (a laptop and a phone
/// sample are both "them", so they must not be averaged together); with more,
/// one odd sample (a wrong add, crosstalk) can't produce a match on its own.
pub fn samples_averaged(sample_count: usize) -> usize {
    match sample_count {
        0..=3 => 1,
        4..=7 => 2,
        _ => 3,
    }
}

/// Mean of the `samples_averaged` highest similarities.
fn person_score(mut sims: Vec<f32>) -> f32 {
    sims.sort_by(|a, b| b.total_cmp(a));
    let k = samples_averaged(sims.len()).min(sims.len()).max(1);
    sims.iter().take(k).sum::<f32>() / k as f32
}

/// How alike `embedding` is to each person: the average similarity of their
/// closest samples (see [`samples_averaged`]). People whose rejected samples
/// are at least as close are left out. Best first.
pub fn rank_people(
    embedding: &[f32],
    prints: &[VaultSpeakerEmbedding],
    rejected: &[(String, Vec<f32>)],
) -> Vec<(String, String, f32)> {
    let mut people: Vec<(String, String, Vec<f32>)> = Vec::new();
    for p in prints {
        let sim = cosine_similarity(embedding, &p.embedding);
        match people.iter_mut().find(|(id, _, _)| *id == p.speaker_id) {
            Some(entry) => entry.2.push(sim),
            None => people.push((p.speaker_id.clone(), p.display_name.clone(), vec![sim])),
        }
    }
    let mut best: Vec<(String, String, f32)> = people
        .into_iter()
        .map(|(id, name, sims)| (id, name, person_score(sims)))
        .collect();
    best.retain(|(id, _, sim)| {
        !rejected
            .iter()
            .any(|(person, rej)| person == id && cosine_similarity(embedding, rej) >= *sim)
    });
    best.sort_by(|a, b| b.2.total_cmp(&a.2));
    best
}

/// The person `embedding` belongs to, when their closest voiceprint reaches `threshold`.
pub fn best_person(
    embedding: &[f32],
    prints: &[VaultSpeakerEmbedding],
    rejected: &[(String, Vec<f32>)],
    threshold: f32,
) -> Option<(String, String, f32)> {
    rank_people(embedding, prints, rejected)
        .into_iter()
        .next()
        .filter(|(_, _, sim)| *sim >= threshold)
}

/// The voiceprint of a meeting speaker's voice file, computed once and cached.
fn voice_file_print(conn: &Connection, voice_file: &Path) -> Option<Vec<f32>> {
    let neural = || {
        crate::meetings::speaker_embedding::get_speaker_engine()
            .lock()
            .is_ok_and(|e| e.uses_neural_model())
    };
    voice_file_print_with(
        conn,
        voice_file,
        neural,
        crate::meetings::speaker_embedding::embedding_from_wav,
    )
}

/// `voice_file_print`, given whether the speaker model is installed and how to
/// compute a print. Without the model there is no print: the acoustic fallback
/// can't tell people apart, and cached it would stand in for the real print
/// even after the model is installed.
fn voice_file_print_with(
    conn: &Connection,
    voice_file: &Path,
    neural: impl Fn() -> bool,
    compute: impl FnOnce(&str) -> Option<Vec<f32>>,
) -> Option<Vec<f32>> {
    let key = voice_file.to_string_lossy().to_string();
    if let Some(json) = conn
        .query_row(
            "SELECT embedding_json FROM voice_file_prints WHERE path = ?1",
            params![key],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
    {
        return parse(&json);
    }
    if !voice_file.exists() || !neural() {
        return None;
    }
    let emb = compute(&key)?;
    // The model can be deleted while the print is computed.
    if !neural() {
        return None;
    }
    if let Ok(json) = serde_json::to_string(&emb) {
        let _ = conn.execute(
            "INSERT OR REPLACE INTO voice_file_prints (path, embedding_json) VALUES (?1, ?2)",
            params![key, json],
        );
    }
    Some(emb)
}

/// One meeting speaker not linked to anyone in the vault.
struct MeetingSpeaker {
    meeting_id: i64,
    meeting_title: String,
    created_at: String,
    speaker_id: String,
    speaker_name: String,
    clip: Option<String>,
    speech_ms: i64,
    preview: String,
}

/// Unnamed speakers (not you, not a vault person) in `meeting` or in every meeting.
fn unnamed_speakers(conn: &Connection, meeting: Option<i64>) -> AppResult<Vec<MeetingSpeaker>> {
    let mut stmt = conn.prepare(
        r#"
            SELECT t.meeting_id, m.title, m.created_at, t.speaker_id, t.speaker_name,
                   MAX(t.snippet_path), SUM(t.end_ms - t.start_ms),
                   (SELECT text FROM meeting_turns x WHERE x.meeting_id = t.meeting_id AND x.speaker_id = t.speaker_id
                      ORDER BY (x.end_ms - x.start_ms) DESC LIMIT 1)
            FROM meeting_turns t JOIN meetings m ON m.id = t.meeting_id
            WHERE t.channel = 1 AND t.speaker_id NOT IN ('speaker_you', 'background')
              AND t.speaker_id NOT IN (SELECT id FROM speaker_vault)
              AND (?1 IS NULL OR t.meeting_id = ?1)
            GROUP BY t.meeting_id, t.speaker_id
            ORDER BY m.created_at DESC
            "#,
    )?;
    let rows = stmt.query_map(params![meeting], |r| {
        Ok(MeetingSpeaker {
            meeting_id: r.get(0)?,
            meeting_title: r.get(1)?,
            created_at: r.get(2)?,
            speaker_id: r.get(3)?,
            speaker_name: r.get(4)?,
            clip: r.get(5)?,
            speech_ms: r.get(6)?,
            preview: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
        })
    })?;
    Ok(rows.flatten().collect())
}

fn rejected(conn: &Connection, person_id: &str, meeting_id: i64, speaker_id: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM speaker_rejections WHERE person_id = ?1 AND meeting_id = ?2 AND speaker_id = ?3",
        params![person_id, meeting_id, speaker_id],
        |_| Ok(()),
    )
    .is_ok()
}

/// Whether a voice match may give this speaker the person's name: they have
/// none yet, or it is already theirs. A name typed since a suggestion was made
/// wins over the suggestion.
fn may_take_name(speaker_name: &str, person_name: &str) -> bool {
    super::meetings::is_unnamed_speaker(speaker_name)
        || speaker_name.trim().to_lowercase() == person_name.trim().to_lowercase()
}

/// The loosest match that relabels saved meetings. Settings can go lower for
/// new meetings, where the user sees the names as the meeting is reviewed;
/// saved meetings change unattended, so a looser match there would quietly
/// rename people in meetings nobody is looking at. Settings says so.
pub(crate) const SAVED_MEETING_MIN_THRESHOLD: f32 = 0.65;

/// Revisit saved, still-unnamed speakers after a person is learned. Predictions
/// never become training samples: only explicit confirmations train the vault.
pub(crate) fn label_known_speakers_in(conn: &Connection, meeting: Option<i64>) -> AppResult<usize> {
    let prints = load_voiceprints(conn);
    if prints.is_empty() {
        return Ok(0);
    }
    let rejections = load_rejections(conn);
    let threshold = crate::meetings::speaker_embedding::match_threshold().max(SAVED_MEETING_MIN_THRESHOLD);
    let mut matches = Vec::new();
    for s in unnamed_speakers(conn, meeting)? {
        let generic = super::meetings::is_numbered_label(&s.speaker_name);
        if !generic || s.speech_ms < 2000 || s.speaker_id.starts_with("manual_") {
            continue;
        }
        // A manually merged group may contain more than one voice. Preserve it.
        let merged: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM meeting_speaker_merges WHERE meeting_id=?1 AND (from_speaker_id=?2 OR into_speaker_id=?2))",
            params![s.meeting_id, s.speaker_id], |r| r.get(0))?;
        if merged {
            continue;
        }
        let Some(clip) = s.clip.as_deref() else { continue };
        let Some(embedding) = voice_file_print(conn, &crate::meetings::diarization::voice_sample_path(clip)) else {
            continue;
        };
        let ranked = rank_people(&embedding, &prints, &rejections);
        let Some((person, _, score)) = ranked.first() else {
            continue;
        };
        if *score < threshold
            || ranked.get(1).is_some_and(|other| score - other.2 < 0.08)
            || rejected(conn, person, s.meeting_id, &s.speaker_id)
        {
            continue;
        }
        matches.push((s, person.clone(), *score));
    }
    // Two callers in one meeting are two people (as when it was first saved):
    // the closest voice gets the name, unless the person is there already.
    matches.sort_by(|a, b| b.2.total_cmp(&a.2));
    let mut taken = std::collections::HashSet::new();
    let tx = conn.unchecked_transaction()?;
    let mut updated = 0;
    for (s, person, _) in matches {
        if !taken.insert((s.meeting_id, person.clone())) {
            continue;
        }
        let name: String = tx.query_row("SELECT name FROM speaker_vault WHERE id=?1", [&person], |r| r.get(0))?;
        let present: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM meeting_turns WHERE meeting_id=?1 AND speaker_id=?2)",
            params![s.meeting_id, person],
            |r| r.get(0),
        )?;
        if present {
            continue;
        }
        let notes = super::meetings::SpeakerNotes::read(&tx, s.meeting_id)?;
        let changed = tx.execute("UPDATE meeting_turns SET speaker_id=?1, speaker_name=?2 WHERE meeting_id=?3 AND speaker_id=?4 AND speaker_name=?5",
            params![person, name, s.meeting_id, s.speaker_id, s.speaker_name])?;
        if changed > 0 {
            tx.execute(
                "UPDATE speaker_vault SET meeting_count=meeting_count+1 WHERE id=?1",
                [&person],
            )?;
            super::meetings::recount_speakers(&tx, s.meeting_id)?;
            notes.follow(&tx)?;
            updated += 1;
        }
    }
    tx.commit()?;
    Ok(updated)
}

fn require_speaker_model() -> AppResult<()> {
    if speaker_model_installed() {
        Ok(())
    } else {
        Err("The voice bank needs the Meeting speakers download (Settings → Models).".into())
    }
}

/// A past-meeting speaker who may be the person: listen, then add or reject.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct VoiceSampleSuggestion {
    pub meeting_id: i64,
    pub meeting_title: String,
    pub created_at: String,
    pub speaker_id: String,
    pub speaker_name: String,
    /// A 3 s clip to play, when one exists.
    pub clip_path: Option<String>,
    pub speech_ms: i64,
    /// Their longest line in that meeting.
    pub preview: String,
    pub similarity: f32,
}

pub(crate) fn find_voice_samples_in(
    conn: &Connection,
    person_id: &str,
    limit: usize,
) -> AppResult<Vec<VoiceSampleSuggestion>> {
    let prints: Vec<VaultSpeakerEmbedding> = load_voiceprints(conn)
        .into_iter()
        .filter(|p| p.speaker_id == person_id)
        .collect();
    if prints.is_empty() {
        return Err("This person has no voice sample yet.".into());
    }
    let own_rejections: Vec<(String, Vec<f32>)> = load_rejections(conn)
        .into_iter()
        .filter(|(p, _)| p == person_id)
        .collect();
    let person: String = conn
        .query_row("SELECT name FROM speaker_vault WHERE id=?1", [person_id], |r| r.get(0))
        .optional()?
        .unwrap_or_default();
    let mut out = Vec::new();
    for s in unnamed_speakers(conn, None)? {
        if !may_take_name(&s.speaker_name, &person) || rejected(conn, person_id, s.meeting_id, &s.speaker_id) {
            continue;
        }
        let Some(clip) = s.clip.as_deref() else { continue };
        let Some(emb) = voice_file_print(conn, &crate::meetings::diarization::voice_sample_path(clip)) else {
            continue;
        };
        let Some((_, _, similarity)) = rank_people(&emb, &prints, &own_rejections).into_iter().next() else {
            continue;
        };
        if similarity < SUGGEST_FLOOR {
            continue;
        }
        out.push(VoiceSampleSuggestion {
            meeting_id: s.meeting_id,
            meeting_title: s.meeting_title,
            created_at: s.created_at,
            speaker_id: s.speaker_id,
            speaker_name: s.speaker_name,
            clip_path: Path::new(clip).exists().then(|| clip.to_string()),
            speech_ms: s.speech_ms,
            preview: s.preview.chars().take(160).collect(),
            similarity,
        });
    }
    out.sort_by(|a, b| b.similarity.total_cmp(&a.similarity));
    out.truncate(limit);
    Ok(out)
}

/// Links a meeting speaker to a vault person: their turns get the person's
/// name, and their voice becomes one more voiceprint of the person.
pub(crate) fn accept_voice_sample_in(
    conn: &Connection,
    person_id: &str,
    meeting_id: i64,
    speaker_id: &str,
) -> AppResult<()> {
    if conn.is_autocommit() {
        let tx = conn.unchecked_transaction()?;
        accept_voice_sample_in(&tx, person_id, meeting_id, speaker_id)?;
        return tx.commit().map_err(AppError::from);
    }
    let name: String = conn
        .query_row(
            "SELECT name FROM speaker_vault WHERE id = ?1",
            params![person_id],
            |r| r.get(0),
        )
        .map_err(|_| "That person is no longer in the Speaker Vault.".to_string())?;
    let current: Option<String> = conn
        .query_row(
            "SELECT speaker_name FROM meeting_turns WHERE meeting_id = ?1 AND speaker_id = ?2 LIMIT 1",
            params![meeting_id, speaker_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(current) = current.filter(|c| !may_take_name(c, &name)) {
        return Err(format!("That speaker is already named {current}, so nothing was changed.").into());
    }
    let notes = super::meetings::SpeakerNotes::read(conn, meeting_id)?;
    let already_present: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM meeting_turns WHERE meeting_id=?1 AND speaker_id=?2)",
        params![meeting_id, person_id],
        |r| r.get(0),
    )?;
    let clip: Option<String> = conn
        .query_row(
            "SELECT MAX(snippet_path) FROM meeting_turns WHERE meeting_id = ?1 AND speaker_id = ?2",
            params![meeting_id, speaker_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let changed = conn
        .execute(
            "UPDATE meeting_turns SET speaker_id = ?1, speaker_name = ?2 WHERE meeting_id = ?3 AND speaker_id = ?4",
            params![person_id, name, meeting_id, speaker_id],
        )
        .map_err(|e| format!("Couldn't label the speaker: {e}"))?;
    if changed == 0 {
        return Err("That speaker is no longer in the meeting.".into());
    }
    conn.execute(
        "DELETE FROM speaker_rejections WHERE person_id = ?1 AND meeting_id = ?2 AND speaker_id = ?3",
        params![person_id, meeting_id, speaker_id],
    )?;
    if let Some(emb) = clip
        .as_deref()
        .and_then(|c| voice_file_print(conn, &crate::meetings::diarization::voice_sample_path(c)))
    {
        add_voiceprint(conn, person_id, &emb, clip.as_deref(), Some(meeting_id))?;
        refresh_average(conn, person_id)?;
    }
    conn.execute(
        "UPDATE speaker_vault SET meeting_count = meeting_count + ?3, last_seen = ?2 WHERE id = ?1",
        params![person_id, Utc::now().to_rfc3339(), i64::from(!already_present)],
    )?;
    super::meetings::recount_speakers(conn, meeting_id)?;
    notes.follow(conn)?;
    Ok(())
}

pub(crate) fn reject_voice_sample_in(
    conn: &Connection,
    person_id: &str,
    meeting_id: i64,
    speaker_id: &str,
) -> AppResult<()> {
    let clip: Option<String> = conn
        .query_row(
            "SELECT MAX(snippet_path) FROM meeting_turns WHERE meeting_id = ?1 AND speaker_id = ?2",
            params![meeting_id, speaker_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let emb_json = clip
        .as_deref()
        .and_then(|c| voice_file_print(conn, &crate::meetings::diarization::voice_sample_path(c)))
        .and_then(|e| serde_json::to_string(&e).ok());
    conn.execute(
        "INSERT OR REPLACE INTO speaker_rejections (person_id, meeting_id, speaker_id, embedding_json, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![person_id, meeting_id, speaker_id, emb_json, Utc::now().to_rfc3339()],
    )
    .map_err(|e| format!("Couldn't save the answer: {e}"))?;
    Ok(())
}

/// This meeting's `person_id` turned out to be someone else: the voice isn't
/// offered as them again, and what they learned from this meeting goes.
pub(crate) fn forget_wrong_match(conn: &Connection, person_id: &str, meeting_id: i64) -> AppResult<()> {
    reject_voice_sample_in(conn, person_id, meeting_id, person_id)?;
    conn.execute(
        "DELETE FROM speaker_voiceprints WHERE person_id=?1 AND meeting_id=?2",
        params![person_id, meeting_id],
    )?;
    refresh_average(conn, person_id)?;
    conn.execute(
        "UPDATE speaker_vault SET meeting_count=MAX(meeting_count-1,0) WHERE id=?1",
        [person_id],
    )?;
    Ok(())
}

/// Keeps `speaker_vault.embedding_json` (the person's overall voiceprint) and
/// `sample_count` in step with their samples.
fn refresh_average(conn: &Connection, person_id: &str) -> AppResult<()> {
    let prints: Vec<Vec<f32>> = load_voiceprints(conn)
        .into_iter()
        .filter(|p| p.speaker_id == person_id)
        .map(|p| p.embedding)
        .collect();
    let mut mean: Vec<f32> = Vec::new();
    for (n, e) in prints.iter().enumerate() {
        mean = average_embedding(&mean, n as i64, e);
    }
    let json = (!mean.is_empty()).then(|| serde_json::to_string(&mean).unwrap_or_default());
    conn.execute(
        "UPDATE speaker_vault SET embedding_json = COALESCE(?2, embedding_json), sample_count = ?3 WHERE id = ?1",
        params![person_id, json, prints.len() as i64],
    )?;
    Ok(())
}

/// One stored voice sample of a person.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Voiceprint {
    pub id: i64,
    pub clip_path: Option<String>,
    pub meeting_id: Option<i64>,
    pub meeting_title: Option<String>,
    pub created_at: String,
}

pub(crate) fn list_voiceprints_in(conn: &Connection, person_id: &str) -> AppResult<Vec<Voiceprint>> {
    let mut stmt = conn.prepare(
        r#"
            SELECT p.id, p.clip_path, p.meeting_id, m.title, p.created_at
            FROM speaker_voiceprints p LEFT JOIN meetings m ON m.id = p.meeting_id
            WHERE p.person_id = ?1 ORDER BY p.created_at DESC, p.id DESC
            "#,
    )?;
    let rows = stmt.query_map(params![person_id], |r| {
        let clip: Option<String> = r.get(1)?;
        Ok(Voiceprint {
            id: r.get(0)?,
            clip_path: clip.filter(|c| Path::new(c).exists()),
            meeting_id: r.get(2)?,
            meeting_title: r.get(3)?,
            created_at: r.get(4)?,
        })
    })?;
    Ok(rows.flatten().collect())
}

pub(crate) fn delete_voiceprint_in(conn: &Connection, person_id: &str, voiceprint_id: i64) -> AppResult<()> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM speaker_voiceprints WHERE person_id = ?1",
        params![person_id],
        |r| r.get(0),
    )?;
    if count <= 1 {
        return Err("This is their only voice sample. Delete the person instead.".into());
    }
    let removed = conn.execute(
        "DELETE FROM speaker_voiceprints WHERE id = ?1 AND person_id = ?2",
        params![voiceprint_id, person_id],
    )?;
    if removed == 0 {
        return Err("That voice sample is already gone.".into());
    }
    refresh_average(conn, person_id)
}

/// Removes everything the voice bank holds about a person.
pub(crate) fn forget_person_in(conn: &Connection, person_id: &str) {
    let _ = conn.execute(
        "DELETE FROM speaker_voiceprints WHERE person_id = ?1",
        params![person_id],
    );
    let _ = conn.execute(
        "DELETE FROM speaker_rejections WHERE person_id = ?1",
        params![person_id],
    );
}

/// "Is this Dana?" after a meeting: an unnamed speaker whose voice is close to
/// a vault person, but not close enough to be labelled automatically.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SpeakerNameSuggestion {
    pub speaker_id: String,
    pub speaker_name: String,
    pub person_id: String,
    pub person_name: String,
    pub similarity: f32,
    pub clip_path: Option<String>,
}

pub(crate) fn suggest_speaker_names_in(conn: &Connection, meeting_id: i64) -> AppResult<Vec<SpeakerNameSuggestion>> {
    let prints = load_voiceprints(conn);
    if prints.is_empty() {
        return Ok(Vec::new());
    }
    let rejections = load_rejections(conn);
    let mut out: Vec<SpeakerNameSuggestion> = Vec::new();
    for s in unnamed_speakers(conn, Some(meeting_id))? {
        let Some(clip) = s.clip.as_deref() else { continue };
        let Some(emb) = voice_file_print(conn, &crate::meetings::diarization::voice_sample_path(clip)) else {
            continue;
        };
        let candidate = rank_people(&emb, &prints, &rejections)
            .into_iter()
            .find(|(person, name, _)| {
                may_take_name(&s.speaker_name, name) && !rejected(conn, person, meeting_id, &s.speaker_id)
            });
        if let Some((person_id, person_name, similarity)) = candidate {
            if similarity >= ASK_FLOOR {
                out.push(SpeakerNameSuggestion {
                    speaker_id: s.speaker_id,
                    speaker_name: s.speaker_name,
                    person_id,
                    person_name,
                    similarity,
                    clip_path: Path::new(clip).exists().then(|| clip.to_string()),
                });
            }
        }
    }
    // One question per person: the speaker who sounds most like them.
    out.sort_by(|a, b| b.similarity.total_cmp(&a.similarity));
    let mut asked = std::collections::HashSet::new();
    out.retain(|s| asked.insert(s.person_id.clone()));
    Ok(out)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce(&Connection) -> AppResult<T> + Send + 'static) -> AppResult<T> {
    tauri::async_runtime::spawn_blocking(move || f(&open_connection()?))
        .await
        .map_err(|e| format!("Task failed: {e}"))?
}

pub(crate) mod samples;

#[cfg(test)]
pub(crate) use samples::generate_meeting_sample_in;
pub use samples::{
    add_vault_voice_sample, discard_generated_voice_sample, generate_meeting_speaker_preview,
    generate_vault_voice_sample,
};

#[cfg(test)]
use samples::{add_vault_sample_in, generate_vault_sample_in};

#[tauri::command]
pub async fn find_voice_samples(person_id: String, limit: Option<usize>) -> AppResult<Vec<VoiceSampleSuggestion>> {
    require_speaker_model()?;
    blocking(move |c| find_voice_samples_in(c, &person_id, limit.unwrap_or(10).clamp(1, 100))).await
}

#[tauri::command]
pub async fn accept_voice_sample(person_id: String, meeting_id: i64, speaker_id: String) -> AppResult<()> {
    require_speaker_model()?;
    blocking(move |c| {
        accept_voice_sample_in(c, &person_id, meeting_id, &speaker_id)?;
        // This meeting now, so the answer shows at once; every other meeting
        // after. That pass analyses a clip per unnamed speaker in the whole
        // library (hundreds after a big import) and kept the button stuck.
        if let Err(error) = label_known_speakers_in(c, Some(meeting_id)) {
            log::warn!("Could not refresh this meeting's speaker identities: {error}");
        }
        Ok(())
    })
    .await?;
    relabel_all_meetings_in_background();
    Ok(())
}

/// Matches every meeting's unnamed speakers against the voice library on a
/// background thread. Requests while a pass runs fold into one more pass.
pub(crate) fn relabel_all_meetings_in_background() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    static AGAIN: AtomicBool = AtomicBool::new(false);
    AGAIN.store(true, Ordering::Release);
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("speaker-relabel".into())
        .spawn(|| loop {
            while AGAIN.swap(false, Ordering::AcqRel) {
                match open_connection().and_then(|c| label_known_speakers_in(&c, None)) {
                    Ok(n) if n > 0 => log::info!("[VOICE] Named {n} more speakers across meetings"),
                    Ok(_) => {}
                    Err(error) => log::warn!("Could not refresh saved speaker identities: {error}"),
                }
            }
            RUNNING.store(false, Ordering::Release);
            // A request that arrived after the last check, before RUNNING cleared.
            if !AGAIN.load(Ordering::Acquire) || RUNNING.swap(true, Ordering::AcqRel) {
                break;
            }
        });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::Release);
    }
}

#[tauri::command]
pub async fn reject_voice_sample(person_id: String, meeting_id: i64, speaker_id: String) -> AppResult<()> {
    blocking(move |c| reject_voice_sample_in(c, &person_id, meeting_id, &speaker_id)).await
}

#[tauri::command]
pub async fn list_voiceprints(person_id: String) -> AppResult<Vec<Voiceprint>> {
    blocking(move |c| list_voiceprints_in(c, &person_id)).await
}

#[tauri::command]
pub async fn delete_voiceprint(person_id: String, voiceprint_id: i64) -> AppResult<()> {
    blocking(move |c| delete_voiceprint_in(c, &person_id, voiceprint_id)).await
}

#[tauri::command]
pub async fn suggest_speaker_names(meeting_id: i64) -> AppResult<Vec<SpeakerNameSuggestion>> {
    if !speaker_model_installed() {
        return Ok(Vec::new());
    }
    blocking(move |c| suggest_speaker_names_in(c, meeting_id)).await
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod generated_sample_tests;
