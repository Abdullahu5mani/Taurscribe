use crate::error::{AppError, AppResult};
use serde::Deserialize;
use std::path::Path;

use super::query::{get_meeting_detail, MeetingDetailRecord};

/// The notes file the client asks for. Markdown is the default, including
/// `markdown` and any other value the client already sends.
#[derive(Debug, Clone, Copy)]
pub enum NotesFormat {
    Markdown,
    Text,
    Json,
}

impl NotesFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Text => "text",
            Self::Markdown => "markdown",
        }
    }
}

impl<'de> Deserialize<'de> for NotesFormat {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(match value.to_lowercase().as_str() {
            "json" => Self::Json,
            "txt" | "text" => Self::Text,
            _ => Self::Markdown,
        })
    }
}

#[tauri::command]
pub async fn export_meeting_notes(meeting_id: i64, format: NotesFormat) -> AppResult<String> {
    let detail = get_meeting_detail(meeting_id).await?;
    render_meeting_notes(&detail, format.as_str())
}

/// Writes a meeting's notes to `path`, the file chosen in the Save dialog.
/// (The webview cannot download a generated file itself on macOS.)
#[tauri::command]
pub async fn save_meeting_notes(meeting_id: i64, format: NotesFormat, path: String) -> AppResult<()> {
    let detail = get_meeting_detail(meeting_id).await?;
    let notes = render_meeting_notes(&detail, format.as_str())?;
    write_notes(Path::new(&path), &notes)
}

pub(crate) fn write_notes(path: &Path, notes: &str) -> AppResult<()> {
    std::fs::write(path, notes)
        .map_err(|e| format!("Couldn't write {}: {}", path.display(), e))
        .map_err(AppError::from)
}

/// " (@name)" for an action item's assignee, nothing when it has none.
fn assignee_suffix(assignee: &str, markdown: bool) -> String {
    match assignee.trim() {
        "" => String::new(),
        name if markdown => format!(" — *Assignee: @{name}*"),
        name => format!(" (@{name})"),
    }
}

/// A meeting's notes as JSON, plain text or Markdown (the default).
pub(crate) fn render_meeting_notes(detail: &MeetingDetailRecord, format: &str) -> AppResult<String> {
    let stamp = |ms: u64| format!("{:02}:{:02}", ms / 60000, (ms % 60000) / 1000);
    match format.to_lowercase().as_str() {
        "json" => serde_json::to_string_pretty(detail).map_err(AppError::from),
        "txt" | "text" => {
            let mut out = format!(
                "TITLE: {}\nCATEGORY: {}\nDATE: {}\n\n",
                detail.title, detail.category, detail.created_at
            );
            out.push_str("SUMMARY:\n");
            for s in &detail.summary {
                out.push_str(&format!("• {}\n", s));
            }
            out.push_str("\nACTION ITEMS:\n");
            for a in &detail.action_items {
                out.push_str(&format!(
                    "[{}] {}{}\n",
                    if a.status == "done" { "X" } else { " " },
                    a.task,
                    assignee_suffix(&a.assignee, false)
                ));
            }
            out.push_str("\nTRANSCRIPT:\n");
            for t in &detail.turns {
                out.push_str(&format!("[{}] {}: {}\n", stamp(t.start_ms), t.speaker_name, t.text));
            }
            Ok(out)
        }
        _ => {
            let mut md = format!(
                "# {}\n\n**Category**: `{}` • **Date**: {}\n\n",
                detail.title, detail.category, detail.created_at
            );
            md.push_str("## 📋 Executive Summary\n\n");
            for s in &detail.summary {
                md.push_str(&format!("- {}\n", s));
            }
            md.push_str("\n## ✅ Action Items\n\n");
            for a in &detail.action_items {
                md.push_str(&format!(
                    "- [{}] **{}**{}\n",
                    if a.status == "done" { "x" } else { " " },
                    a.task,
                    assignee_suffix(&a.assignee, true)
                ));
            }
            md.push_str("\n## 🎙️ Diarized Transcript\n\n");
            for t in &detail.turns {
                md.push_str(&format!("**{} {}**: {}\n\n", stamp(t.start_ms), t.speaker_name, t.text));
            }
            Ok(md)
        }
    }
}
