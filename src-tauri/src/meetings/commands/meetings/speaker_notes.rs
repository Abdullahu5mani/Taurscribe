//! A meeting's summary and action items name speakers, so they follow the
//! transcript when its speakers are renamed, merged or separated again.

use super::persist::spoken_turns;
use crate::app::error::AppResult;
use crate::meetings::meeting_summary::{extract_summary_metadata, ActionItem};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A label the app made up ("Speaker 2"), which nobody writes by chance.
pub(crate) fn is_numbered_label(name: &str) -> bool {
    name == "Remote Participant"
        || name
            .strip_prefix("Speaker ")
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// Nobody has named this speaker yet.
pub(crate) fn is_unnamed_speaker(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    matches!(name.as_str(), "" | "unknown" | "remote" | "remote participant")
        || name.strip_prefix("speaker").is_some_and(|n| {
            let n = n.trim_start();
            !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())
        })
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
enum Field {
    Assignee,
    Task,
    Speaker,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct ActionChange {
    id: String,
    field: Field,
    before: String,
    after: String,
}

/// What a merge did to the notes, kept with it so undo can put them back.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct NotesChange {
    /// (line as it was, line after)
    #[serde(default)]
    summary: Vec<(String, String)>,
    #[serde(default)]
    actions: Vec<ActionChange>,
}

impl NotesChange {
    pub(crate) fn is_empty(&self) -> bool {
        self.summary.is_empty() && self.actions.is_empty()
    }

    /// Keeps the record matching the notes after someone in it is renamed.
    pub(crate) fn rename(&mut self, old: &str, new: &str) {
        let map = HashMap::from([(old.to_string(), new.to_string())]);
        for (before, after) in &mut self.summary {
            *before = relabel(before, &map);
            *after = relabel(after, &map);
        }
        for change in &mut self.actions {
            for value in [&mut change.before, &mut change.after] {
                *value = if change.field == Field::Task {
                    relabel(value, &map)
                } else {
                    map.get(value.as_str()).unwrap_or(value).clone()
                };
            }
        }
    }
}

/// Replaces speaker labels where a line starts with one ("Bob: …"), and
/// anywhere for numbered labels. One pass, so two speakers can trade names.
fn relabel(line: &str, map: &HashMap<String, String>) -> String {
    let mut labels: Vec<&String> = map.keys().filter(|l| !l.is_empty()).collect();
    labels.sort_by_key(|l| std::cmp::Reverse(l.len()));
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    let mut previous: Option<char> = None;
    while let Some(next) = line[at..].chars().next() {
        let rest = &line[at..];
        let found = labels.iter().find(|label| {
            rest.strip_prefix(label.as_str()).is_some_and(|after| {
                (at == 0 && after.starts_with(':'))
                    || (is_numbered_label(label)
                        && !previous.is_some_and(char::is_alphanumeric)
                        && !after.starts_with(char::is_alphanumeric))
            })
        });
        match found {
            Some(label) => {
                out.push_str(&map[label.as_str()]);
                at += label.len();
                previous = label.chars().next_back();
            }
            None => {
                out.push(next);
                at += next.len_utf8();
                previous = Some(next);
            }
        }
    }
    out
}

/// Turn id to speaker name, background noise left out.
fn labels(conn: &Connection, meeting_id: i64) -> AppResult<HashMap<i64, String>> {
    let mut stmt =
        conn.prepare("SELECT id, speaker_name FROM meeting_turns WHERE meeting_id=?1 AND speaker_id != 'background'")?;
    let rows = stmt.query_map(params![meeting_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn read_notes(conn: &Connection, meeting_id: i64) -> AppResult<(Vec<String>, Vec<ActionItem>)> {
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT summary, action_items FROM meetings WHERE id=?1",
            params![meeting_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (summary, actions) = row.unwrap_or_default();
    // Notes that can't be read are left exactly as they are.
    Ok((
        summary.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
        actions.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
    ))
}

fn write_summary(conn: &Connection, meeting_id: i64, summary: &[String]) -> AppResult<()> {
    conn.execute(
        "UPDATE meetings SET summary=?1 WHERE id=?2",
        params![serde_json::to_string(summary)?, meeting_id],
    )?;
    Ok(())
}

fn write_actions(conn: &Connection, meeting_id: i64, actions: &[ActionItem]) -> AppResult<()> {
    conn.execute(
        "UPDATE meetings SET action_items=?1 WHERE id=?2",
        params![serde_json::to_string(actions)?, meeting_id],
    )?;
    Ok(())
}

/// The summary the app would make from the transcript as it stands.
fn generated_summary(conn: &Connection, meeting_id: i64) -> AppResult<Option<Vec<String>>> {
    let turns = spoken_turns(conn, meeting_id)?;
    Ok((!turns.is_empty()).then(|| extract_summary_metadata(&turns, "").summary))
}

/// A meeting's speakers before a change to them.
pub(crate) struct SpeakerNotes {
    meeting_id: i64,
    names: HashMap<i64, String>,
    /// Nobody has rewritten the summary: it can simply be made again.
    generated: bool,
}

impl SpeakerNotes {
    /// Call before changing who the meeting's lines belong to.
    pub(crate) fn read(conn: &Connection, meeting_id: i64) -> AppResult<Self> {
        let summary = read_notes(conn, meeting_id)?.0;
        Ok(Self {
            meeting_id,
            names: labels(conn, meeting_id)?,
            generated: generated_summary(conn, meeting_id)?.is_some_and(|made| made == summary),
        })
    }

    /// Call instead of `follow` when the lines themselves were replaced: their
    /// ids say nothing, so only the app's own summary can come along.
    pub(crate) fn remake_summary(&self, conn: &Connection) -> AppResult<()> {
        if self.generated {
            if let Some(made) = generated_summary(conn, self.meeting_id)? {
                write_summary(conn, self.meeting_id, &made)?;
            }
        }
        Ok(())
    }

    /// Call after the change. A label is replaced only when every line that
    /// had it now has the same other one.
    pub(crate) fn follow(self, conn: &Connection) -> AppResult<NotesChange> {
        let now = labels(conn, self.meeting_id)?;
        let mut change = NotesChange::default();
        if now == self.names {
            return Ok(change);
        }
        let mut moved: HashMap<&str, Option<&str>> = HashMap::new();
        for (turn, old) in &self.names {
            let new = now.get(turn).map(String::as_str);
            moved
                .entry(old)
                .and_modify(|seen| {
                    if *seen != new {
                        *seen = None;
                    }
                })
                .or_insert(new);
        }
        let map: HashMap<String, String> = moved
            .into_iter()
            .filter_map(|(old, new)| Some((old.to_string(), new?.to_string())))
            .filter(|(old, new)| old != new)
            .collect();
        let (summary, mut actions) = read_notes(conn, self.meeting_id)?;

        if self.generated {
            self.remake_summary(conn)?;
        } else {
            let renamed: Vec<String> = summary.iter().map(|line| relabel(line, &map)).collect();
            change.summary = summary
                .iter()
                .zip(&renamed)
                .filter(|(before, after)| before != after)
                .map(|(before, after)| (before.clone(), after.clone()))
                .collect();
            if !change.summary.is_empty() {
                write_summary(conn, self.meeting_id, &renamed)?;
            }
        }

        // "You" is how your own tasks are found, so it stays as the assignee.
        let person = |name: &str| {
            let wanted = name.trim().to_lowercase();
            map.iter()
                .find(|(old, _)| old.to_lowercase() == wanted)
                .map(|(_, new)| new.clone())
        };
        for item in &mut actions {
            let id = item.id.clone();
            let mut set = |field: Field, value: &mut String, new: String| {
                if *value != new {
                    change.actions.push(ActionChange {
                        id: id.clone(),
                        field,
                        before: std::mem::replace(value, new.clone()),
                        after: new,
                    });
                }
            };
            if !item.assignee.trim().eq_ignore_ascii_case("you") {
                if let Some(new) = person(&item.assignee) {
                    set(Field::Assignee, &mut item.assignee, new);
                }
            }
            // A task is a sentence: a person's name in it may mean anyone.
            let task = relabel(&item.task, &map);
            set(Field::Task, &mut item.task, task);
            if let Some(speaker) = item.evidence.as_mut().and_then(|e| e.speaker.as_mut()) {
                if let Some(new) = person(speaker) {
                    set(Field::Speaker, speaker, new);
                }
            }
        }
        if !change.actions.is_empty() {
            write_actions(conn, self.meeting_id, &actions)?;
        }
        Ok(change)
    }

    /// Call instead of `follow` after undoing a merge: puts back what the merge
    /// changed, leaving anything edited since.
    pub(crate) fn undo(self, conn: &Connection, change: &NotesChange) -> AppResult<()> {
        let (mut summary, mut actions) = read_notes(conn, self.meeting_id)?;
        if self.generated {
            self.remake_summary(conn)?;
        } else if !change.summary.is_empty() {
            for line in &mut summary {
                if let Some((before, _)) = change.summary.iter().find(|(_, after)| after == line) {
                    *line = before.clone();
                }
            }
            write_summary(conn, self.meeting_id, &summary)?;
        }
        for undone in &change.actions {
            for item in actions.iter_mut().filter(|a| a.id == undone.id) {
                let value = match undone.field {
                    Field::Assignee => Some(&mut item.assignee),
                    Field::Task => Some(&mut item.task),
                    Field::Speaker => item.evidence.as_mut().and_then(|e| e.speaker.as_mut()),
                };
                if let Some(value) = value.filter(|v| **v == undone.after) {
                    *value = undone.before.clone();
                }
            }
        }
        if !change.actions.is_empty() {
            write_actions(conn, self.meeting_id, &actions)?;
        }
        Ok(())
    }
}
