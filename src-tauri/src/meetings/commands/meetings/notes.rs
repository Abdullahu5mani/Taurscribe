use crate::app::error::{AppError, AppResult};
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

    /// File extensions a file of this format may be saved under.
    fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Json => &["json"],
            Self::Text => &["txt"],
            Self::Markdown => &["md", "markdown"],
        }
    }
}

/// Refuses a save path whose extension isn't this format's: the path comes
/// from the webview, and notes must never land in a script, plist or a file
/// with no extension (`~/.zshenv`, a LaunchAgent, a Startup script).
pub(crate) fn check_notes_path(path: &Path, format: NotesFormat) -> AppResult<()> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();
    if format.extensions().contains(&ext.as_str()) {
        Ok(())
    } else {
        Err(AppError::from(format!(
            "Save {} notes as a .{} file",
            format.as_str(),
            format.extensions()[0]
        )))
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
    notes_of(meeting_id, format).await
}

async fn notes_of(meeting_id: i64, format: NotesFormat) -> AppResult<String> {
    let detail = get_meeting_detail(meeting_id).await?;
    render_notes_for_owner(
        detail,
        format.as_str(),
        crate::app::settings_file::read_settings().as_ref(),
    )
}

/// The notes with the names the screen shows: meetings store "You", and Settings
/// may say what to call you instead.
pub(crate) fn render_notes_for_owner(
    mut detail: MeetingDetailRecord,
    format: &str,
    settings: Option<&serde_json::Value>,
) -> AppResult<String> {
    let name = settings.and_then(|s| s.get("your_name")?.as_str()).map(str::trim);
    if let Some(name) = name.filter(|n| !n.is_empty()) {
        let speakers = detail.turns.iter_mut().map(|t| &mut t.speaker_name);
        for who in speakers.chain(detail.action_items.iter_mut().map(|a| &mut a.assignee)) {
            if who.trim().eq_ignore_ascii_case("you") {
                *who = name.to_string();
            }
        }
    }
    render_meeting_notes(&detail, format)
}

/// Writes a meeting's notes to `path`, the file chosen in the Save dialog.
/// (The webview cannot download a generated file itself on macOS.)
#[tauri::command]
pub async fn save_meeting_notes(meeting_id: i64, format: NotesFormat, path: String) -> AppResult<()> {
    let target = std::path::PathBuf::from(path);
    check_notes_path(&target, format)?;
    let notes = notes_of(meeting_id, format).await?;
    // File I/O off the async workers: a slow or sleeping drive mustn't stall them.
    tauri::async_runtime::spawn_blocking(move || write_notes(&target, &notes))
        .await
        .map_err(|e| AppError::from(e.to_string()))?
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

/// A stored UTC timestamp as the date and time on this computer's clock.
pub(crate) fn local_date(created_at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(created_at).map_or_else(
        |_| created_at.to_string(),
        |at| at.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string(),
    )
}

/// A meeting's notes as JSON, plain text or Markdown (the default).
pub(crate) fn render_meeting_notes(detail: &MeetingDetailRecord, format: &str) -> AppResult<String> {
    let stamp = |ms: u64| format!("{:02}:{:02}", ms / 60000, (ms % 60000) / 1000);
    match format.to_lowercase().as_str() {
        "json" => serde_json::to_string_pretty(detail).map_err(AppError::from),
        "txt" | "text" => {
            let mut out = format!(
                "TITLE: {}\nCATEGORY: {}\nDATE: {}\n\n",
                detail.title,
                detail.category,
                local_date(&detail.created_at)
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
                detail.title,
                detail.category,
                local_date(&detail.created_at)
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
