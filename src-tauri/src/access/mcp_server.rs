//! Read-only MCP (Model Context Protocol) server over stdio: lets an LLM app
//! (Claude Desktop, Claude Code, Cursor, LM Studio, …) search and read
//! Taurscribe's dictations, file transcripts, meetings and Speaker Vault names.
//!
//! Started as `taurscribe mcp` by the LLM app, not by the user. It opens the
//! database read-only and never writes. It only answers while "LLM access" is on
//! in Settings → App (`mcp_enabled` in settings.json); otherwise every tool call
//! explains how to turn it on.
//!
//! Protocol: JSON-RPC 2.0, one message per line on stdin/stdout
//! (MCP stdio transport). Implements initialize, ping, tools/list, tools/call.

use std::io::{BufRead, Write};

use rusqlite::{params_from_iter, Connection, OpenFlags};
use serde_json::{json, Value};

const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_LIMIT: i64 = 20;
const MAX_LIMIT: i64 = 100;

/// settings.json key the Settings toggle writes.
pub const ENABLED_KEY: &str = "mcp_enabled";

/// Longest JSON-RPC message read from stdin. Tool calls are tiny; a longer
/// line is skipped instead of growing memory without limit.
pub(crate) const MAX_LINE_BYTES: usize = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LineRead {
    Eof,
    /// `buf` holds the line, without its newline.
    Line,
    /// The line was longer than the limit; it was read past and dropped.
    TooLong,
}

/// Reads one `\n`-terminated line into `buf`, keeping at most `max` bytes.
pub(crate) fn read_bounded_line(input: &mut impl BufRead, buf: &mut Vec<u8>, max: usize) -> std::io::Result<LineRead> {
    buf.clear();
    let mut too_long = false;
    let mut any = false;
    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            return Ok(if !any {
                LineRead::Eof
            } else if too_long {
                LineRead::TooLong
            } else {
                LineRead::Line
            });
        }
        any = true;
        let (part, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(at) => (&chunk[..at], Some(at + 1)),
            None => (chunk, None),
        };
        if !too_long {
            if buf.len() + part.len() > max {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(part);
            }
        }
        let used = done.unwrap_or(chunk.len());
        input.consume(used);
        if done.is_some() {
            return Ok(if too_long { LineRead::TooLong } else { LineRead::Line });
        }
    }
}

/// Runs the server until stdin closes.
pub fn run() {
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut out = std::io::stdout();
    let mut buf = Vec::new();
    loop {
        match read_bounded_line(&mut input, &mut buf, MAX_LINE_BYTES) {
            Ok(LineRead::Eof) | Err(_) => break,
            Ok(LineRead::TooLong) => {
                let reply = error(Value::Null, -32700, "message too large");
                let _ = writeln!(out, "{reply}");
                let _ = out.flush();
                continue;
            }
            Ok(LineRead::Line) => {}
        }
        let line = String::from_utf8_lossy(&buf);
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(&msg, enabled),
            Err(e) => Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(r) = reply {
            let _ = writeln!(out, "{r}");
            let _ = out.flush();
        }
    }
}

/// `enabled` reads Settings → LLM access; nothing is read while it is off.
fn handle(msg: &Value, enabled: impl Fn() -> bool) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    // Notifications (no id) get no reply.
    let id = id?;
    Some(match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = PROTOCOL_VERSIONS
                .iter()
                .find(|v| **v == asked)
                .copied()
                .unwrap_or(PROTOCOL_VERSIONS[0]);
            ok(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "taurscribe", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "Taurscribe transcripts on this computer (read-only). Use `search` to find \
                        dictations, file transcripts and meetings by words, `list_meetings` / `list_transcripts` \
                        to browse by date, then `get_meeting` / `get_transcript` for full text. During a call, \
                        `get_live_meeting` returns what has been said so far. Dates are ISO (YYYY-MM-DD) in UTC.",
                }),
            )
        }
        "ping" => ok(id, json!({})),
        "tools/list" => ok(id, json!({ "tools": tool_list() })),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let result = if !enabled() {
                Err(
                    "LLM access to Taurscribe is turned off. Turn on Settings → App → LLM access (MCP) in \
                     Taurscribe, then try again."
                        .to_string(),
                )
            } else if name == "get_live_meeting" {
                // Asks the running app; needs no database (there may be none yet).
                live_meeting_tool(&args)
            } else {
                open_db().and_then(|db| call_tool(&db, name, &args))
            };
            match result {
                Ok(text) => ok(id, json!({ "content": [{ "type": "text", "text": text }] })),
                Err(e) => ok(
                    id,
                    json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
                ),
            }
        }
        _ => error(id, -32601, &format!("method not found: {method}")),
    })
}

fn ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

pub use crate::app::settings_file::{
    parse_settings, protect_settings, read_settings, settings_path, strip_settings_bom,
};

fn enabled() -> bool {
    read_settings()
        .and_then(|v| v.get(ENABLED_KEY).and_then(Value::as_bool))
        .unwrap_or(false)
}

fn open_db() -> Result<Connection, String> {
    let path = crate::library::storage::app_data_root()?.join("transcript_history.db");
    if !path.exists() {
        return Err("No Taurscribe transcripts yet.".into());
    }
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("could not open the Taurscribe database: {e}"))?;
    // Wait for the app's writes rather than failing with "database is locked".
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| format!("could not open the Taurscribe database: {e}"))?;
    crate::library::db::fold_case_in_search(&conn)?;
    Ok(conn)
}

/// Runs one tool for the `taurscribe` CLI. The CLI is the user's own terminal,
/// so it isn't gated on the "Let LLM apps read my transcripts" setting.
pub fn run_tool(name: &str, args: &Value) -> Result<String, String> {
    if name == "get_live_meeting" {
        return live_meeting_tool(args);
    }
    call_tool(&open_db()?, name, args)
}

/// `get_live_meeting`: what the running app has transcribed so far.
fn live_meeting_tool(args: &Value) -> Result<String, String> {
    let since_ms = args
        .get("since_seconds")
        .and_then(Value::as_f64)
        .map(|s| (s.max(0.0) * 1000.0) as u64);
    Ok(match crate::access::cli::live_meeting()? {
        None => "Taurscribe isn't running, so there is no live meeting.".into(),
        Some(v) => format_live_meeting(&v, since_ms),
    })
}

/// The newest dictation as (id, text), for `taurscribe stop --print`. File
/// transcripts are left out: one finishing meanwhile isn't the dictation.
pub fn latest_transcript() -> Option<(i64, String)> {
    open_db()
        .ok()?
        .query_row(
            &format!(
                "SELECT id, transcript FROM transcriptions WHERE {KIND_SQL} = 'dictation' ORDER BY id DESC LIMIT 1"
            ),
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()
}

// ── tools ───────────────────────────────────────────────────────────────────

fn tool_list() -> Value {
    let date =
        |what: &str| json!({ "type": "string", "description": format!("{what} date, YYYY-MM-DD (UTC), inclusive") });
    let limit =
        json!({ "type": "integer", "description": format!("Max results (default {DEFAULT_LIMIT}, max {MAX_LIMIT})") });
    let read_only = json!({ "readOnlyHint": true, "openWorldHint": false });
    json!([
        {
            "name": "search",
            "description": "Find dictations, file transcripts and meetings containing words. Returns ids, dates and \
                matching snippets; use get_meeting / get_transcript for the full text.",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string", "description": "Words to find (all must appear, any case)" },
                "kind": { "type": "string", "enum": ["dictation", "file", "meeting"], "description": "Only this kind" },
                "from": date("Earliest"), "to": date("Latest"), "limit": limit.clone(),
            }, "required": ["query"] },
            "annotations": read_only.clone(),
        },
        {
            "name": "list_meetings",
            "description": "Recorded meetings, newest first: id, title, app, date, length, who spoke.",
            "inputSchema": { "type": "object", "properties": {
                "from": date("Earliest"), "to": date("Latest"),
                "person": { "type": "string", "description": "Only meetings where this speaker name appears" },
                "limit": limit.clone(),
            } },
            "annotations": read_only.clone(),
        },
        {
            "name": "get_meeting",
            "description": "One meeting in full: title, date, app, summary, action items and the speaker-labelled \
                transcript with times. 'You' is the person using Taurscribe.",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "integer", "description": "Meeting id from search or list_meetings" },
            }, "required": ["id"] },
            "annotations": read_only.clone(),
        },
        {
            "name": "list_transcripts",
            "description": "Dictations (spoken into the mic) and file transcripts (imported audio), newest first.",
            "inputSchema": { "type": "object", "properties": {
                "kind": { "type": "string", "enum": ["dictation", "file"] },
                "from": date("Earliest"), "to": date("Latest"), "limit": limit.clone(),
            } },
            "annotations": read_only.clone(),
        },
        {
            "name": "get_transcript",
            "description": "One dictation or file transcript in full.",
            "inputSchema": { "type": "object", "properties": {
                "id": { "type": "integer", "description": "Transcript id from search or list_transcripts" },
            }, "required": ["id"] },
            "annotations": read_only.clone(),
        },
        {
            "name": "list_people",
            "description": "People in the Speaker Vault (named callers recognised by voice across meetings), with \
                how many meetings each was in and the latest ones.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only.clone(),
        },
        {
            "name": "get_live_meeting",
            "description": "The meeting being recorded right now: what has been said so far, with times from the \
                start of the recording. The live text is not split by speaker yet (that happens when the call ends) \
                and may have small mistakes. Pass `since_seconds` to get only what was said after that point.",
            "inputSchema": { "type": "object", "properties": {
                "since_seconds": { "type": "number", "description": "Only text after this many seconds into the recording" },
            } },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
    ])
}

fn call_tool(db: &Connection, name: &str, args: &Value) -> Result<String, String> {
    let s = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let limit = args
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(DEFAULT_LIMIT)
        .clamp(1, MAX_LIMIT);
    let id = || {
        args.get("id")
            .and_then(Value::as_i64)
            .ok_or("`id` is required".to_string())
    };
    match name {
        "search" => search(
            db,
            &s("query").ok_or("`query` is required")?,
            s("kind").as_deref(),
            s("from"),
            s("to"),
            limit,
        ),
        "list_meetings" => list_meetings(db, s("from"), s("to"), s("person"), limit),
        "get_meeting" => get_meeting(db, id()?),
        "list_transcripts" => list_transcripts(db, s("kind").as_deref(), s("from"), s("to"), limit),
        "get_transcript" => get_transcript(db, id()?),
        "list_people" => list_people(db),
        "get_live_meeting" => live_meeting_tool(args),
        _ => Err(format!("unknown tool: {name}")),
    }
}

/// The live meeting as text: a header line, then one line per piece.
fn format_live_meeting(v: &Value, since_ms: Option<u64>) -> String {
    let live = &v["live"];
    if live["active"].as_bool() != Some(true) {
        return "No meeting is being recorded right now. Finished meetings are in `list_meetings`.".into();
    }
    let clock = |ms: u64| clock(ms as i64);
    let what = match (v["app"].as_str(), v["title"].as_str()) {
        (Some(app), Some(title)) => format!(" ({app}: {title})"),
        (Some(app), None) => format!(" ({app})"),
        _ => String::new(),
    };
    let mut out = format!(
        "Meeting in progress{what}, {} recorded.",
        clock(live["position_ms"].as_u64().unwrap_or(0))
    );
    if live["paused"].as_bool() == Some(true) {
        out += " Live transcription is paused, so recent speech is not here yet; the full transcript is made when the call ends.";
    }
    if let (Some(done), Some(total)) = (live["catch_up_done_ms"].as_u64(), live["catch_up_total_ms"].as_u64()) {
        out += &format!(
            " Catching up on {} of skipped audio ({} done).",
            clock(total),
            clock(done)
        );
    }
    let mut lines = 0;
    for piece in live["pieces"].as_array().into_iter().flatten() {
        let (start, end) = (
            piece["start_ms"].as_u64().unwrap_or(0),
            piece["end_ms"].as_u64().unwrap_or(0),
        );
        let text = piece["text"].as_str().unwrap_or("").trim();
        if text.is_empty() || since_ms.is_some_and(|since| end <= since) {
            continue;
        }
        out += &format!("\n[{}] {text}", clock(start));
        lines += 1;
    }
    if lines == 0 {
        out += if since_ms.is_some() {
            "\nNothing new since then."
        } else {
            "\nNothing transcribed yet."
        };
    }
    out
}

/// `created_at` bounds for ISO dates ("to" includes that whole day).
fn date_bounds(from: &Option<String>, to: &Option<String>) -> (String, String) {
    (
        from.clone().unwrap_or_default(),
        to.as_ref()
            .map(|t| format!("{t}\u{10FFFF}"))
            .unwrap_or_else(|| "\u{10FFFF}".into()),
    )
}

/// Dictations are recorded from the mic; anything else came from a file.
/// Derived rather than read from the `kind` column: the server opens the DB
/// read-only and may meet one the app has not migrated yet.
const KIND_SQL: &str = crate::library::commands::history::KIND_FROM_SOURCE_SQL;

fn like_all(column: &str, words: usize) -> String {
    (0..words)
        .map(|_| format!("{column} LIKE ? ESCAPE '\\'"))
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn like_arg(word: &str) -> String {
    format!("%{}%", like_literal(word))
}

fn like_literal(text: &str) -> String {
    text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// The first `n` characters of `s` (all of it when shorter). Timestamps are
/// cut by character, not byte: a row with a non-ASCII date must not panic.
pub(crate) fn prefix_chars(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(at, _)| &s[..at])
}

/// ~160 characters around the first match.
pub(crate) fn snippet(text: &str, word: &str) -> String {
    // Listing rows: just the start, without copying the whole text three ways.
    if word.is_empty() {
        let mut chars = text.chars();
        let mut s: String = chars.by_ref().take(100).collect();
        if chars.next().is_some() {
            s.push('…');
        }
        return s.replace('\n', " ");
    }
    let chars: Vec<char> = text.chars().collect();
    // Lowercasing can change the length ("İ" becomes two chars), so remember
    // which original character each lowercased character came from.
    let mut lower = String::with_capacity(text.len());
    let mut origin = Vec::with_capacity(text.len());
    for (i, c) in chars.iter().enumerate() {
        for l in c.to_lowercase() {
            lower.push(l);
            origin.push(i);
        }
    }
    let at = lower
        .find(&word.to_lowercase())
        .and_then(|b| origin.get(lower[..b].chars().count()).copied())
        .unwrap_or(0);
    let start = at.saturating_sub(60);
    let end = (at + 100).min(chars.len());
    let mut s: String = chars[start..end].iter().collect();
    if start > 0 {
        s.insert(0, '…');
    }
    if end < chars.len() {
        s.push('…');
    }
    s.replace('\n', " ")
}

fn search(
    db: &Connection,
    query: &str,
    kind: Option<&str>,
    from: Option<String>,
    to: Option<String>,
    limit: i64,
) -> Result<String, String> {
    let words: Vec<&str> = query.split_whitespace().collect();
    let (lo, hi) = date_bounds(&from, &to);
    let mut out = Vec::new();

    if kind != Some("meeting") {
        let sql = format!(
            "SELECT id, created_at, {KIND_SQL} AS kind, transcript, audio_source FROM transcriptions \
             WHERE {} AND created_at >= ? AND created_at <= ? {} ORDER BY created_at DESC, id DESC LIMIT ?",
            like_all("transcript", words.len()),
            match kind {
                Some("dictation") => format!("AND {KIND_SQL} = 'dictation'"),
                Some("file") => format!("AND {KIND_SQL} = 'file'"),
                _ => String::new(),
            },
        );
        let mut args: Vec<rusqlite::types::Value> = words.iter().map(|w| like_arg(w).into()).collect();
        args.extend([lo.clone().into(), hi.clone().into(), limit.into()]);
        let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params_from_iter(args), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for (id, at, k, text, src) in rows.filter_map(Result::ok) {
            let from_file = if k == "file" {
                format!(" · {}", src.unwrap_or_default())
            } else {
                String::new()
            };
            let line = format!(
                "- {k} #{id} · {} UTC{from_file}\n  {}",
                prefix_chars(&at, 16),
                snippet(&text, words[0])
            );
            out.push((at, line));
        }
    }

    if kind.is_none() || kind == Some("meeting") {
        // A meeting matches when all words appear in its title or transcript.
        let hay = "(title || ' ' || transcript_raw)";
        let sql = format!(
            "SELECT id, created_at, title, platform, transcript_raw FROM meetings \
             WHERE {} AND created_at >= ? AND created_at <= ? ORDER BY created_at DESC, id DESC LIMIT ?",
            like_all(hay, words.len())
        );
        let mut args: Vec<rusqlite::types::Value> = words.iter().map(|w| like_arg(w).into()).collect();
        args.extend([lo.into(), hi.into(), limit.into()]);
        let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params_from_iter(args), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for (id, at, title, platform, text) in rows.filter_map(Result::ok) {
            let line = format!(
                "- meeting #{id} · {} UTC · {title} ({platform})\n  {}",
                prefix_chars(&at, 16),
                snippet(&text, words[0])
            );
            out.push((at, line));
        }
    }

    // Each kind was limited on its own: keep the newest `limit` of both.
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.truncate(limit.max(0) as usize);
    let out: Vec<String> = out.into_iter().map(|(_, line)| line).collect();
    Ok(if out.is_empty() {
        format!("Nothing matched “{query}”.")
    } else {
        format!("{} result(s) for “{query}”:\n{}", out.len(), out.join("\n"))
    })
}

fn list_meetings(
    db: &Connection,
    from: Option<String>,
    to: Option<String>,
    person: Option<String>,
    limit: i64,
) -> Result<String, String> {
    let (lo, hi) = date_bounds(&from, &to);
    let person_sql = if person.is_some() {
        // LIKE without wildcards: equal, capitals aside in every alphabet.
        "AND id IN (SELECT meeting_id FROM meeting_turns WHERE speaker_name LIKE ? ESCAPE '\\')"
    } else {
        ""
    };
    let sql = format!(
        "SELECT id, created_at, title, platform, app_name, duration_ms FROM meetings \
         WHERE created_at >= ? AND created_at <= ? {person_sql} ORDER BY created_at DESC, id DESC LIMIT ?"
    );
    let mut args: Vec<rusqlite::types::Value> = vec![lo.into(), hi.into()];
    if let Some(p) = &person {
        args.push(like_literal(p).into());
    }
    args.push(limit.into());
    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let rows: Vec<(i64, String, String, String, String, i64)> = stmt
        .query_map(params_from_iter(args), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    if rows.is_empty() {
        return Ok("No meetings found.".into());
    }
    let mut out = vec![format!("{} meeting(s):", rows.len())];
    for (id, at, title, platform, app, ms) in rows {
        out.push(format!(
            "- #{id} · {} UTC · {title} · {platform} in {app} · {} · speakers: {}",
            prefix_chars(&at, 16),
            clock(ms),
            speakers(db, id).join(", ")
        ));
    }
    Ok(out.join("\n"))
}

fn speakers(db: &Connection, meeting_id: i64) -> Vec<String> {
    db.prepare(
        "SELECT speaker_name FROM meeting_turns WHERE meeting_id = ? AND speaker_id != 'background' \
         GROUP BY speaker_name ORDER BY MIN(start_ms)",
    )
    .and_then(|mut s| {
        s.query_map([meeting_id], |r| r.get::<_, String>(0))
            .map(|rows| rows.filter_map(Result::ok).collect())
    })
    .unwrap_or_default()
}

fn clock(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn get_meeting(db: &Connection, id: i64) -> Result<String, String> {
    let (at, title, platform, app, url, ms, summary, actions): (String, String, String, String, String, i64, Option<String>, Option<String>) = db
        .query_row(
            "SELECT created_at, title, platform, app_name, url, duration_ms, summary, action_items FROM meetings WHERE id = ?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
        )
        .map_err(|_| format!("No meeting #{id}."))?;
    let mut out = vec![
        format!("# {title}"),
        format!(
            "Meeting #{id} · {} UTC · {platform} in {app} · {}",
            prefix_chars(&at, 16),
            clock(ms)
        ),
    ];
    if !url.is_empty() {
        out.push(format!("Link: {url}"));
    }
    out.push(format!("Speakers: {}", speakers(db, id).join(", ")));
    let points: Vec<String> = summary.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if !points.is_empty() {
        out.push("\n## Summary".into());
        out.extend(points.iter().map(|p| format!("- {p}")));
    }
    let items: Vec<Value> = actions.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if !items.is_empty() {
        out.push("\n## Action items".into());
        for a in items {
            let task = a.get("task").and_then(Value::as_str).unwrap_or("");
            let who = a
                .get("assignee")
                .and_then(Value::as_str)
                .filter(|w| !w.is_empty())
                .map(|w| format!(" ({w})"))
                .unwrap_or_default();
            let done = a.get("status").and_then(Value::as_str) == Some("done");
            out.push(format!("- [{}] {task}{who}", if done { "x" } else { " " }));
        }
    }
    out.push("\n## Transcript".into());
    let mut stmt = db
        .prepare("SELECT start_ms, speaker_name, text FROM meeting_turns WHERE meeting_id = ? ORDER BY start_ms")
        .map_err(|e| e.to_string())?;
    let turns: Vec<(i64, String, String)> = stmt
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .filter(|t: &(i64, String, String)| !t.2.trim().is_empty())
        .collect();
    if turns.is_empty() {
        let raw: String = db
            .query_row("SELECT transcript_raw FROM meetings WHERE id = ?", [id], |r| r.get(0))
            .unwrap_or_default();
        out.push(raw);
    } else {
        out.extend(
            turns
                .into_iter()
                .map(|(t, who, text)| format!("[{}] {who}: {}", clock(t), text.trim())),
        );
    }
    Ok(out.join("\n"))
}

fn list_transcripts(
    db: &Connection,
    kind: Option<&str>,
    from: Option<String>,
    to: Option<String>,
    limit: i64,
) -> Result<String, String> {
    let (lo, hi) = date_bounds(&from, &to);
    let kind_sql = match kind {
        Some("dictation") => format!("AND {KIND_SQL} = 'dictation'"),
        Some("file") => format!("AND {KIND_SQL} = 'file'"),
        _ => String::new(),
    };
    let sql = format!(
        "SELECT id, created_at, {KIND_SQL}, audio_source, engine, transcript FROM transcriptions \
         WHERE created_at >= ? AND created_at <= ? {kind_sql} ORDER BY created_at DESC, id DESC LIMIT ?"
    );
    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let rows: Vec<(i64, String, String, Option<String>, String, String)> = stmt
        .query_map(rusqlite::params![lo, hi, limit], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    if rows.is_empty() {
        return Ok("No transcripts found.".into());
    }
    let mut out = vec![format!("{} transcript(s):", rows.len())];
    for (id, at, k, src, engine, text) in rows {
        let file = if k == "file" {
            format!(" · {}", src.unwrap_or_default())
        } else {
            String::new()
        };
        out.push(format!(
            "- {k} #{id} · {} UTC{file} · {engine}\n  {}",
            prefix_chars(&at, 16),
            snippet(&text, "")
        ));
    }
    Ok(out.join("\n"))
}

fn get_transcript(db: &Connection, id: i64) -> Result<String, String> {
    let (at, kind, src, engine, model, ms, text): (String, String, Option<String>, String, Option<String>, Option<i64>, String) = db
        .query_row(
            &format!("SELECT created_at, {KIND_SQL}, audio_source, engine, model_id, duration_ms, transcript FROM transcriptions WHERE id = ?"),
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .map_err(|_| format!("No transcript #{id}."))?;
    let source = if kind == "file" {
        format!("from file {}", src.unwrap_or_default())
    } else {
        "dictated into the microphone".into()
    };
    let length = ms.map(|m| format!(" · {}", clock(m))).unwrap_or_default();
    Ok(format!(
        "Transcript #{id} · {} UTC · {source}{length} · {engine}{}\n\n{}",
        prefix_chars(&at, 16),
        model.map(|m| format!(" ({m})")).unwrap_or_default(),
        text.trim()
    ))
}

fn list_people(db: &Connection) -> Result<String, String> {
    let mut stmt = db
        .prepare("SELECT id, name, meeting_count, last_seen FROM speaker_vault ORDER BY last_seen DESC")
        .map_err(|e| e.to_string())?;
    let people: Vec<(String, String, i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    if people.is_empty() {
        return Ok("The Speaker Vault is empty (people are added when you name a speaker in a meeting).".into());
    }
    let mut out = vec![format!("{} people:", people.len())];
    for (pid, name, count, seen) in people {
        let recent: Vec<String> = db
            .prepare(
                "SELECT m.id, m.title FROM meetings m WHERE m.id IN \
                 (SELECT meeting_id FROM meeting_turns WHERE speaker_id = ?) ORDER BY m.created_at DESC, m.id DESC LIMIT 3",
            )
            .and_then(|mut s| {
                s.query_map([&pid], |r| {
                    Ok(format!("#{} {}", r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })
                .map(|rows| rows.filter_map(Result::ok).collect())
            })
            .unwrap_or_default();
        out.push(format!(
            "- {name} · {count} meeting(s) · last seen {}{}",
            prefix_chars(&seen, 10),
            if recent.is_empty() {
                String::new()
            } else {
                format!(" · recent: {}", recent.join("; "))
            }
        ));
    }
    Ok(out.join("\n"))
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_byte_order_mark_is_removed_from_settings() {
        let dir = std::env::temp_dir().join(format!("ts-bom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, b"\xEF\xBB\xBF{\"active_engine\": \"granite\"}").unwrap();
        assert!(strip_bom(&path).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"active_engine\": \"granite\"}");
        // Already clean, or missing: left alone.
        assert!(!strip_bom(&path).unwrap());
        assert!(!strip_bom(&dir.join("missing.json")).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
    use super::*;
    use crate::app::settings_file::strip_bom;

    fn db() -> Connection {
        let c = crate::app::test_support::meetings_db();
        c.execute_batch(
            "CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, created_at TEXT, transcript TEXT, engine TEXT,
               duration_ms INTEGER, grammar_llm_used INTEGER, processing_time_ms INTEGER, model_id TEXT, audio_source TEXT);
             INSERT INTO transcriptions VALUES (1,'2026-09-20T10:00:00+00:00','Remember to email the budget to Sarah','qwen3',4000,0,0,NULL,'microphone');
             INSERT INTO transcriptions VALUES (2,'2026-09-21T10:00:00+00:00','Lecture about budget planning','whisper',60000,0,0,NULL,'lecture.mp3');
             INSERT INTO meetings (id, session_id, title, platform, app_name, url, created_at, duration_ms, transcript_raw, category, speaker_count)
               VALUES (7,'s','Budget sync','meet','Google Chrome','','2026-09-22T09:00:00+00:00',600000,'We agreed the budget is final',
               'general',2);
             INSERT INTO meeting_turns (meeting_id, speaker_id, speaker_name, start_ms, end_ms, channel, text)
               VALUES (7,'speaker_you','You',0,3000,0,'Is the budget final?'),(7,'person_1','Sarah',3500,6000,1,'Yes, the budget is final.');
             INSERT INTO speaker_vault (id, name, created_at, last_seen) VALUES ('person_1','Sarah','','2026-09-22');",
        )
        .unwrap();
        c
    }

    #[test]
    fn finished_action_items_are_shown_as_done() {
        let d = db();
        d.execute(
            "UPDATE meetings SET action_items=?1 WHERE id=7",
            [r#"[{"id":"a","task":"Send budget","assignee":"You","status":"done"},{"id":"b","task":"Book room","assignee":"","status":"todo"}]"#],
        )
        .unwrap();
        let text = get_meeting(&d, 7).unwrap();
        assert!(text.contains("- [x] Send budget (You)"), "{text}");
        assert!(text.contains("- [ ] Book room"), "{text}");
    }

    #[test]
    fn listed_times_say_they_are_utc() {
        let d = db();
        for text in [
            list_transcripts(&d, None, None, None, 20).unwrap(),
            list_meetings(&d, None, None, None, 20).unwrap(),
            search(&d, "budget", None, None, None, 20).unwrap(),
        ] {
            assert!(text.contains("2026-09-2"), "{text}");
            assert!(text.contains("UTC"), "{text}");
        }
    }

    #[test]
    fn search_finds_every_kind_and_filters() {
        let d = db();
        let all = search(&d, "budget", None, None, None, 20).unwrap();
        assert!(
            all.contains("dictation #1") && all.contains("file #2") && all.contains("meeting #7"),
            "{all}"
        );
        let files = search(&d, "budget", Some("file"), None, None, 20).unwrap();
        assert!(
            files.contains("file #2") && !files.contains("dictation #1") && !files.contains("meeting"),
            "{files}"
        );
        let dated = search(
            &d,
            "budget",
            None,
            Some("2026-09-21".into()),
            Some("2026-09-21".into()),
            20,
        )
        .unwrap();
        assert!(
            dated.contains("file #2") && !dated.contains("#1 ") && !dated.contains("meeting"),
            "{dated}"
        );
        assert!(search(&d, "budget sarah", None, None, None, 20)
            .unwrap()
            .contains("dictation #1"));
        assert!(search(&d, "100%", None, None, None, 20).unwrap().starts_with("Nothing"));
    }

    #[test]
    fn search_limit_counts_every_kind_and_keeps_the_newest() {
        let d = db();
        let two = search(&d, "budget", None, None, None, 2).unwrap();
        assert!(two.starts_with("2 result(s)"), "{two}");
        assert!(
            two.contains("meeting #7") && two.contains("file #2") && !two.contains("dictation #1"),
            "{two}"
        );
        assert!(two.find("meeting #7") < two.find("file #2"), "newest first: {two}");
    }

    #[test]
    fn settings_saved_with_a_byte_order_mark_still_parse() {
        // The MCP server runs in its own process: the app's startup strip may never have run.
        let on = parse_settings("\u{feff}{\"mcp_enabled\": true}");
        assert_eq!(on.and_then(|v| v.get(ENABLED_KEY).and_then(Value::as_bool)), Some(true));
        assert!(parse_settings("{\"mcp_enabled\": false}").is_some());
        assert!(parse_settings("not json").is_none());
    }

    #[test]
    fn meeting_reads_as_a_labelled_transcript() {
        let d = db();
        let m = get_meeting(&d, 7).unwrap();
        assert!(
            m.contains("# Budget sync") && m.contains("[0:03] Sarah: Yes, the budget is final."),
            "{m}"
        );
        assert!(list_meetings(&d, None, None, Some("sarah".into()), 20)
            .unwrap()
            .contains("#7"));
        assert!(list_people(&d).unwrap().contains("Sarah · 0 meeting(s)"));
    }

    #[test]
    fn background_noise_is_not_listed_as_a_speaker() {
        let d = db();
        d.execute(
            "INSERT INTO meeting_turns (meeting_id, speaker_id, speaker_name, start_ms, end_ms, channel, text)
               VALUES (7,'background','Background',7000,8000,1,'(keyboard)')",
            [],
        )
        .unwrap();
        assert_eq!(speakers(&d, 7), ["You", "Sarah"]);
        // Its line stays in the transcript.
        assert!(get_meeting(&d, 7).unwrap().contains("(keyboard)"));
    }

    #[test]
    fn a_person_filter_ignores_capitals_in_every_alphabet() {
        let d = db();
        crate::library::db::fold_case_in_search(&d).unwrap();
        d.execute(
            "UPDATE meeting_turns SET speaker_name='Émile' WHERE speaker_id='person_1'",
            [],
        )
        .unwrap();
        let found = list_meetings(&d, None, None, Some("émile".into()), 20).unwrap();
        assert!(found.contains("#7"), "{found}");
        let none = list_meetings(&d, None, None, Some("émil".into()), 20).unwrap();
        assert_eq!(none, "No meetings found.");
    }

    #[test]
    fn snippet_centres_on_the_match() {
        let text = format!("{}needle{}", "a".repeat(200), "b".repeat(200));
        let s = snippet(&text, "NEEDLE");
        assert!(s.starts_with('…') && s.ends_with('…'));
        assert!(s.contains("needle"));
        assert_eq!(s.chars().count(), 160 + 2);
        assert_eq!(snippet("short text", "missing"), "short text");
        assert_eq!(snippet("line one\nline two", ""), "line one line two");
    }

    #[test]
    fn snippet_survives_text_whose_lowercase_is_longer() {
        // "İ" lowercases to two chars; the match index used to overshoot the
        // original text and panic slicing chars[start..end].
        let text = format!("{}x", "İ".repeat(200));
        let s = snippet(&text, "x");
        assert!(s.ends_with('x'), "{s}");
        let s = snippet(&format!("{}budget{}", "İ".repeat(100), "z".repeat(10)), "budget");
        assert!(s.contains("budget"), "{s}");
    }

    #[test]
    fn like_arguments_escape_wildcards() {
        assert_eq!(like_arg("100%"), "%100\\%%");
        assert_eq!(like_arg("a_b"), "%a\\_b%");
        assert_eq!(like_arg("c:\\x"), "%c:\\\\x%");
        assert_eq!(like_all("t", 2), "t LIKE ? ESCAPE '\\' AND t LIKE ? ESCAPE '\\'");
    }

    #[test]
    fn clock_formats_minutes_and_hours() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(65_000), "1:05");
        assert_eq!(clock(3_725_000), "1:02:05");
    }

    #[test]
    fn date_bounds_include_the_whole_last_day() {
        let (lo, hi) = date_bounds(&Some("2026-09-01".into()), &Some("2026-09-02".into()));
        assert_eq!(lo, "2026-09-01");
        assert!("2026-09-02T23:59:59+00:00" < hi.as_str());
        assert!("2026-09-03T00:00:00+00:00" > hi.as_str());
        let (lo, hi) = date_bounds(&None, &None);
        assert_eq!(lo, "");
        assert!("9999-12-31" < hi.as_str());
    }

    #[test]
    fn the_live_meeting_reads_as_timed_lines_and_says_when_there_is_none() {
        let idle = json!({ "live": { "active": false, "pieces": [] } });
        assert!(format_live_meeting(&idle, None).starts_with("No meeting is being recorded"));
        let live = json!({
            "app": "Zoom", "title": "Weekly sync",
            "live": { "active": true, "paused": false, "position_ms": 125_000, "pieces": [
                { "start_ms": 1_000, "end_ms": 4_000, "text": "Hi everyone.", "catch_up": false },
                { "start_ms": 62_000, "end_ms": 70_000, "text": " Let's look at the budget. ", "catch_up": false },
            ] },
        });
        assert_eq!(
            format_live_meeting(&live, None),
            "Meeting in progress (Zoom: Weekly sync), 2:05 recorded.\n[0:01] Hi everyone.\n[1:02] Let's look at the budget."
        );
        assert!(format_live_meeting(&live, Some(10_000)).ends_with("[1:02] Let's look at the budget."));
        assert!(!format_live_meeting(&live, Some(10_000)).contains("Hi everyone"));
        assert!(format_live_meeting(&live, Some(80_000)).ends_with("Nothing new since then."));
    }

    #[test]
    fn tool_calls_validate_arguments() {
        let d = db();
        assert!(call_tool(&d, "search", &json!({})).is_err());
        assert!(call_tool(&d, "get_meeting", &json!({})).is_err());
        assert!(call_tool(&d, "nope", &json!({})).is_err());
        assert!(call_tool(&d, "get_transcript", &json!({"id": 999}))
            .unwrap_err()
            .contains("No transcript #999"));
        let t = call_tool(&d, "get_transcript", &json!({"id": 2})).unwrap();
        assert!(
            t.contains("from file lecture.mp3") && t.contains("Lecture about budget planning"),
            "{t}"
        );
        // Limits are clamped rather than rejected.
        assert!(call_tool(&d, "list_transcripts", &json!({"limit": -5}))
            .unwrap()
            .starts_with("1 transcript(s)"));
    }

    /// A database file from the October 23 build, opened the way `open_db` opens it.
    fn read_only_old_db() -> (std::path::PathBuf, Connection) {
        let dir = std::env::temp_dir().join(format!("taurscribe-mcp-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("transcript_history.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(include_str!("../../tests/fixtures/db/history-2026-10-23.sql"))
            .unwrap();
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        (dir, conn)
    }

    #[test]
    fn every_tool_reads_an_unmigrated_database_without_writing() {
        let (dir, d) = read_only_old_db();
        let path = dir.join("transcript_history.db");
        let before = std::fs::read(&path).unwrap();
        let calls = [
            ("search", json!({"query": "budget"})),
            ("list_meetings", json!({})),
            ("get_meeting", json!({"id": 1})),
            ("list_transcripts", json!({})),
            ("list_transcripts", json!({"kind": "file"})),
            ("get_transcript", json!({"id": 3})),
            ("list_people", json!({})),
        ];
        let mut out = Vec::new();
        for (name, args) in calls {
            out.push(call_tool(&d, name, &args).unwrap_or_else(|e| panic!("{name}: {e}")));
        }
        assert!(
            out[0].contains("meeting #1") && out[0].contains("dictation #2"),
            "{}",
            out[0]
        );
        assert!(out[2].contains("[0:04] You: I will send it today."), "{}", out[2]);
        // The kind column is empty in this database: it is derived from the source.
        assert!(
            out[4].starts_with("1 transcript(s)") && out[4].contains("#3"),
            "{}",
            out[4]
        );
        assert!(out[6].contains("Sam · 1 meeting(s)"), "{}", out[6]);
        // A read-only connection cannot change anything, and nothing did.
        assert!(d.execute("DELETE FROM meetings", []).is_err());
        drop(d);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn items_saved_at_the_same_moment_keep_a_stable_newest_first_order() {
        let d = db();
        d.execute_batch(
            "INSERT INTO meetings (id, session_id, title, platform, app_name, url, created_at, duration_ms, transcript_raw, category, speaker_count) VALUES
               (8,'s8','Twin A','zoom','zoom.us','','2026-09-25T09:00:00+00:00',1000,'twin','general',1),
               (9,'s9','Twin B','zoom','zoom.us','','2026-09-25T09:00:00+00:00',1000,'twin','general',1);
             INSERT INTO transcriptions VALUES (3,'2026-09-25T09:00:00+00:00','twin note','qwen3',1,0,0,NULL,'microphone');
             INSERT INTO transcriptions VALUES (4,'2026-09-25T09:00:00+00:00','twin note','qwen3',1,0,0,NULL,'microphone');",
        )
        .unwrap();
        let order = |text: &str, marks: &[&str]| -> Vec<usize> {
            marks
                .iter()
                .map(|m| text.find(m).unwrap_or_else(|| panic!("{m} not in {text}")))
                .collect()
        };
        for _ in 0..3 {
            let meetings = list_meetings(&d, None, None, None, 20).unwrap();
            let at = order(&meetings, &["#9 ", "#8 ", "#7 "]);
            assert!(at[0] < at[1] && at[1] < at[2], "{meetings}");
            let notes = list_transcripts(&d, None, None, None, 20).unwrap();
            let at = order(&notes, &["#4 ", "#3 "]);
            assert!(at[0] < at[1], "{notes}");
            let found = search(&d, "twin", None, None, None, 20).unwrap();
            let at = order(&found, &["meeting #9", "meeting #8"]);
            assert!(at[0] < at[1], "{found}");
        }
        // A limit cuts the same tie the same way every time.
        let one = list_meetings(&d, None, None, None, 1).unwrap();
        assert!(one.contains("#9 ") && !one.contains("#8 "), "{one}");
    }

    #[test]
    fn protocol_basics() {
        let init = handle(
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
            || false,
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}), || false).is_none());
        let tools = handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}), || false).unwrap();
        assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 7);
    }

    #[test]
    fn nothing_is_read_while_llm_access_is_off() {
        for tool in ["search", "list_meetings", "get_meeting", "get_live_meeting"] {
            let call = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":tool,"arguments":{"query":"budget","id":7}}});
            let reply = handle(&call, || false).unwrap();
            assert_eq!(reply["result"]["isError"], true, "{reply}");
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("turned off"), "{text}");
        }
    }
}
