//! Reading a meeting transcript made elsewhere (Otter.ai, Zoom, Teams, Google
//! Meet, or pasted text) into speaker turns, so it can be saved as a meeting
//! with no audio. The format is guessed from the text: WebVTT and SRT
//! captions, speaker-and-time headings (Otter), timestamped chat lines,
//! `Name: text` lines, and plain paragraphs as a last resort.
use crate::diarization::DiarizedTurn;
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

/// A transcript read into turns, in file order.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedTranscript {
    pub turns: Vec<DiarizedTurn>,
    /// The end of the last turn.
    pub duration_ms: u64,
    pub format: TranscriptFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptFormat {
    WebVtt,
    Srt,
    /// Otter-style: a "Name  0:05" heading, then what they said.
    Headings,
    /// One line per message with a time: "[00:01:02] Name: text".
    Timestamped,
    /// "Name: text" lines without times.
    SpeakerLines,
    Plain,
}

impl TranscriptFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::WebVtt => "WebVTT captions",
            Self::Srt => "SRT subtitles",
            Self::Headings => "Speaker headings with times",
            Self::Timestamped => "Timestamped lines",
            Self::SpeakerLines => "Speaker-labelled lines",
            Self::Plain => "Plain text",
        }
    }
}

/// Who an unnamed passage is credited to.
const UNNAMED_SPEAKER: &str = "Speaker 1";
/// Speaking rate used to give untimed turns a plausible length (150 words a minute).
const MS_PER_WORD: u64 = 400;
const MIN_TURN_MS: u64 = 1_000;
/// Times this late are a clock time ("10:15:32"), not an offset into the
/// meeting, so the meeting is moved to start at zero.
const REBASE_AFTER_MS: u64 = 5 * 60 * 1000;
/// Caption cues of one speaker merge into one turn unless a pause this long
/// separates them or the turn already runs this long.
const MERGE_GAP_MS: u64 = 10_000;
const MERGE_SPAN_MS: u64 = 90_000;
/// Untimed text before the first speaker label is a title or date heading
/// (Otter puts one there) when it is this short, and is left out.
const PREAMBLE_LINES: usize = 6;

/// "1:02:03", "00:01:02.500", "0:05", "00:00:01,000", "0:0:0.0".
const TIME: &str = r"(?:\d{1,3}:)?\d{1,2}:\d{1,2}(?:[.,]\d{1,3})?";

static CUE_TIMING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^\s*({TIME})\s*-->\s*({TIME})")).expect("cue timing regex"));
/// "[00:01:02] Name: text", "00:01:02 - Name: text"
static TIME_NAME_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"^[\[(]?({TIME})[\])]?\s*(?:[-–—|]\s*)?([^:\[\]()]{{1,60}}?)\s*:\s*(.*)$")).expect("timed line regex")
});
/// "Name (00:01:02): text", "Name [0:05]: text"
static NAME_TIME_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"^([^:\[\]()]{{1,60}}?)\s*[\[(]({TIME})[\])]\s*:\s*(.*)$")).expect("named timed line regex")
});
/// "[00:01:02] text" (brackets required: "10:30 we met" is just text)
static TIME_TEXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^[\[(]({TIME})[\])]\s*(.+)$")).expect("bracketed time regex"));
/// "Name  0:05", "[Name] 10:15:32", "Name (0:05)", "Name - 0:05", or a bare "0:05".
static HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"^(?:\[?([^:\[\]()\d\s][^:\[\]()]{{0,59}}?)\]?\s*(?:[-–—|]\s*)?)?[\[(]?({TIME})[\])]?$")).expect("heading regex")
});
/// "Name: text", or "Name:" alone as a heading.
static NAME_TEXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([^:]{1,40}?)\s*:(?:\s+(.*))?$").expect("name line regex"));
static VOICE_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<v(?:\.[^\s>]*)?\s+([^>]+)>").expect("voice tag regex"));
static ANY_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").expect("tag regex"));

/// Labels that start a line like a speaker would but are not people.
const NOT_NAMES: &[&str] = &[
    "note", "notes", "agenda", "action", "action items", "actions", "summary", "date", "time",
    "title", "subject", "topic", "attendees", "participants", "location", "todo", "to do",
    "meeting", "decision", "decisions", "next steps", "keywords", "speakers", "duration", "http",
    "https", "re", "fwd", "ps", "p.s", "warning", "error", "update", "question", "answer",
    "discussion", "background", "overview", "minutes", "context", "goals", "risks", "questions",
    "follow-ups", "follow ups", "outcome", "outcomes", "status", "description", "details",
];

/// Reads a transcript in any of the supported formats. Errors when it holds no text.
pub fn parse_transcript(text: &str) -> Result<ParsedTranscript, String> {
    let text = normalize(text);
    let (segments, format) = if text.trim_start().starts_with("WEBVTT") || text.lines().any(|line| CUE_TIMING.is_match(line)) {
        let first = text.lines().find_map(|line| CUE_TIMING.captures(line));
        let vtt = text.trim_start().starts_with("WEBVTT") || first.is_some_and(|c| !c[1].contains(','));
        (merge_cues(parse_cues(&text)), if vtt { TranscriptFormat::WebVtt } else { TranscriptFormat::Srt })
    } else {
        parse_lines(&text)
    };
    let turns = finish(segments);
    if turns.is_empty() {
        return Err("No transcript text was found. Paste the transcript or choose a .txt, .vtt or .srt file.".into());
    }
    let duration_ms = turns.iter().map(|t| t.end_ms).max().unwrap_or(0);
    Ok(ParsedTranscript { turns, duration_ms, format })
}

/// Distinct speaker names in order of first appearance.
pub fn speaker_names(turns: &[DiarizedTurn]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for turn in turns {
        if !names.contains(&turn.speaker_name) {
            names.push(turn.speaker_name.clone());
        }
    }
    names
}

fn normalize(text: &str) -> String {
    text.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n")
}

/// One passage before speaker ids and missing times are filled in.
#[derive(Debug, Default, Clone)]
struct Segment {
    speaker: Option<String>,
    start: Option<u64>,
    end: Option<u64>,
    text: String,
    /// Came from a speaker label rather than loose text.
    labelled: bool,
    lines: usize,
}

impl Segment {
    fn push_text(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        self.text.push_str(line);
        self.lines += 1;
    }
}

fn parse_time(value: &str) -> Option<u64> {
    let (clock, fraction) = match value.find(['.', ',']) {
        Some(i) => (&value[..i], &value[i + 1..]),
        None => (value, ""),
    };
    let mut total = 0u64;
    for part in clock.split(':') {
        total = total * 60 + part.parse::<u64>().ok()?;
    }
    // ".5" is half a second, not five milliseconds.
    let ms = if fraction.is_empty() { 0 } else { format!("{fraction:0<3}")[..3].parse::<u64>().ok()? };
    Some(total * 1000 + ms)
}

/// A speaker label: a few words with a letter in them, not a sentence or a link.
fn looks_like_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty()
        && name.chars().count() <= 40
        && name.split_whitespace().count() <= 4
        && name.chars().any(char::is_alphabetic)
        && !name.contains("://")
        && !name.to_lowercase().starts_with("www.")
        && !name.contains(['?', '!', ',', ';', '"', '<', '>', '{', '}', '=', '/', '\\', '*', '#'])
}

fn clean_name(name: &str) -> String {
    name.trim().trim_start_matches(['-', '>', ' ']).trim().to_string()
}

// ---------------------------------------------------------------- captions

fn decode_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// WebVTT and SRT: blocks separated by blank lines, each with a timing line.
/// Blocks without one (the WEBVTT header, NOTE, STYLE, REGION) are skipped.
fn parse_cues(text: &str) -> Vec<Segment> {
    let blocks: Vec<Vec<&str>> = text
        .split("\n\n")
        .map(|block| block.lines().filter(|l| !l.trim().is_empty()).collect::<Vec<_>>())
        .filter(|block| !block.is_empty())
        .collect();
    let mut cues: Vec<(u64, u64, Vec<(Option<String>, String)>)> = Vec::new();
    for block in &blocks {
        if block[0].trim_start().starts_with("NOTE") {
            continue;
        }
        let Some(at) = block.iter().position(|line| CUE_TIMING.is_match(line)) else { continue };
        let timing = CUE_TIMING.captures(block[at]).expect("matched above");
        let (Some(start), Some(end)) = (parse_time(&timing[1]), parse_time(&timing[2])) else { continue };
        // A voice tag names the speaker of its line and the lines after it.
        let mut voice: Option<String> = None;
        let lines = block[at + 1..]
            .iter()
            .filter_map(|line| {
                if let Some(tag) = VOICE_TAG.captures(line) {
                    voice = Some(clean_name(&decode_entities(&tag[1])));
                }
                let plain = decode_entities(&ANY_TAG.replace_all(line, "")).trim().to_string();
                (!plain.is_empty()).then(|| (voice.clone(), plain))
            })
            .collect::<Vec<_>>();
        if !lines.is_empty() {
            cues.push((start, end, lines));
        }
    }
    // Without voice tags, Zoom and Meet write "Name: text" into the cue.
    let labels = cues.iter().flat_map(|(_, _, lines)| lines).filter(|(voice, _)| voice.is_none());
    let accepted = accepted_names(labels.map(|(_, line)| line.as_str()));
    let mut segments = Vec::new();
    for (start, end, lines) in cues {
        // Lines of one cue from different speakers split its time by words.
        let mut parts: Vec<Segment> = Vec::new();
        for (voice, line) in lines {
            let (speaker, text) = match voice {
                Some(voice) => (Some(voice), line),
                None => match split_name(&line).filter(|(name, _)| accepted.contains(&name.to_lowercase())) {
                    Some((name, rest)) => (Some(name), rest),
                    None => (parts.last().and_then(|p| p.speaker.clone()), line),
                },
            };
            match parts.last_mut() {
                Some(last) if last.speaker == speaker => last.push_text(&text),
                _ => {
                    let mut part = Segment { speaker, labelled: true, ..Default::default() };
                    part.push_text(&text);
                    parts.push(part);
                }
            }
        }
        let words: u64 = parts.iter().map(|p| word_count(&p.text).max(1)).sum();
        let span = end.saturating_sub(start);
        let mut at = start;
        let count = parts.len();
        for (index, mut part) in parts.into_iter().enumerate() {
            let until = if index + 1 == count { end } else { at + span * word_count(&part.text).max(1) / words };
            part.start = Some(at);
            part.end = Some(until.max(at));
            at = until;
            segments.push(part);
        }
    }
    segments
}

/// Joins consecutive caption cues of one speaker into a turn.
fn merge_cues(segments: Vec<Segment>) -> Vec<Segment> {
    let mut merged: Vec<Segment> = Vec::new();
    for segment in segments {
        if let Some(last) = merged.last_mut() {
            let (last_start, last_end) = (last.start.unwrap_or(0), last.end.unwrap_or(0));
            let start = segment.start.unwrap_or(0);
            if last.speaker == segment.speaker
                && start.saturating_sub(last_end) <= MERGE_GAP_MS
                && last_end.saturating_sub(last_start) < MERGE_SPAN_MS
            {
                last.push_text(&segment.text);
                last.end = segment.end.max(last.end);
                continue;
            }
        }
        merged.push(segment);
    }
    merged
}

// ------------------------------------------------------------- plain lines

#[derive(Debug)]
enum Line {
    Blank,
    /// A label on its own line: the text follows on the next lines.
    Heading { speaker: Option<String>, time: Option<u64> },
    /// A label and what was said, on one line.
    Said { speaker: Option<String>, time: Option<u64>, text: String },
    Text(String),
}

/// "Name: text" split into its parts when the name looks like one.
fn split_name(line: &str) -> Option<(String, String)> {
    let caps = NAME_TEXT.captures(line.trim())?;
    let name = clean_name(&caps[1]);
    (looks_like_name(&name) && !caps[1].trim().is_empty())
        .then(|| (name, caps.get(2).map_or("", |m| m.as_str()).trim().to_string()))
}

/// Names from untimed "Name: text" lines that are speakers: ones used at
/// least twice, or several different ones when such lines are most of the
/// text or head their passages ("Alice:" alone on a line). Labels like
/// "Note:" or "Agenda:" never count.
fn accepted_names<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut labelled = 0usize;
    let mut headings = 0usize;
    let mut total = 0usize;
    for line in lines {
        total += 1;
        if let Some((name, rest)) = split_name(line) {
            let key = name.to_lowercase();
            if NOT_NAMES.contains(&key.as_str()) {
                continue;
            }
            labelled += 1;
            headings += usize::from(rest.is_empty());
            *counts.entry(key).or_default() += 1;
        }
    }
    let many = counts.len() >= 2 && (labelled * 2 >= total || headings >= 2);
    counts.into_iter().filter(|(_, n)| *n >= 2 || many).map(|(name, _)| name).collect()
}

/// Classifies each line, keeping labels only when the text as a whole shows
/// they are speaker labels (one stray "See you at 10:30" is just text).
fn classify(text: &str) -> Vec<Line> {
    let raw: Vec<&str> = text.lines().map(str::trim).collect();
    let timed = |line: &str| -> Option<Line> {
        if let Some(c) = TIME_NAME_TEXT.captures(line).filter(|c| looks_like_name(&c[2])) {
            return Some(Line::Said { speaker: Some(clean_name(&c[2])), time: parse_time(&c[1]), text: c[3].trim().into() });
        }
        if let Some(c) = NAME_TIME_TEXT.captures(line).filter(|c| looks_like_name(&c[1])) {
            return Some(Line::Said { speaker: Some(clean_name(&c[1])), time: parse_time(&c[2]), text: c[3].trim().into() });
        }
        if let Some(c) = HEADING.captures(line) {
            let speaker = c.get(1).map(|m| clean_name(m.as_str())).filter(|n| !n.is_empty());
            if speaker.as_deref().is_none_or(looks_like_name) {
                return Some(Line::Heading { speaker, time: parse_time(&c[2]) });
            }
        }
        if let Some(c) = TIME_TEXT.captures(line) {
            return Some(Line::Said { speaker: None, time: parse_time(&c[1]), text: c[2].trim().into() });
        }
        None
    };
    let timed_lines: Vec<Option<Line>> = raw.iter().map(|line| if line.is_empty() { None } else { timed(line) }).collect();
    let trust_times = timed_lines.iter().filter(|l| l.is_some()).count() >= 2;
    let untimed = raw.iter().zip(&timed_lines).filter(|(l, t)| !l.is_empty() && !(trust_times && t.is_some()));
    let names = accepted_names(untimed.map(|(line, _)| *line));
    raw.iter()
        .zip(timed_lines)
        .map(|(line, timed)| {
            if line.is_empty() {
                return Line::Blank;
            }
            // A time alone on its line is a heading even when it's the only one.
            if let Some(timed) = timed.filter(|t| trust_times || matches!(t, Line::Heading { speaker: None, .. })) {
                return timed;
            }
            match split_name(line).filter(|(name, _)| names.contains(&name.to_lowercase())) {
                Some((name, rest)) if rest.is_empty() => Line::Heading { speaker: Some(name), time: None },
                Some((name, rest)) => Line::Said { speaker: Some(name), time: None, text: rest },
                None => Line::Text(line.to_string()),
            }
        })
        .collect()
}

/// Every format without caption timings: headings, timestamped and labelled
/// lines, and plain paragraphs.
fn parse_lines(text: &str) -> (Vec<Segment>, TranscriptFormat) {
    let lines = classify(text);
    let headings = lines.iter().filter(|l| matches!(l, Line::Heading { time: Some(_), .. })).count();
    let timed = lines.iter().filter(|l| matches!(l, Line::Said { time: Some(_), .. })).count();
    let named = lines.iter().filter(|l| matches!(l, Line::Said { speaker: Some(_), .. } | Line::Heading { speaker: Some(_), .. })).count();
    let format = if headings + timed == 0 {
        if named > 0 { TranscriptFormat::SpeakerLines } else { TranscriptFormat::Plain }
    } else if headings >= timed {
        TranscriptFormat::Headings
    } else {
        TranscriptFormat::Timestamped
    };

    let mut segments: Vec<Segment> = Vec::new();
    let mut open: Option<Segment> = None;
    // A time on its own line (Google Meet writes one every few minutes) dates
    // the next passage when that passage has no time of its own.
    let close = |open: &mut Option<Segment>, segments: &mut Vec<Segment>| -> Option<u64> {
        let segment = open.take()?;
        if segment.text.is_empty() {
            return segment.start;
        }
        segments.push(segment);
        None
    };
    let mut anchor: Option<u64> = None;
    for line in lines {
        match line {
            Line::Blank => {
                // A paragraph break ends loose text; a labelled turn runs until the next label.
                if open.as_ref().is_some_and(|s| !s.labelled) {
                    anchor = close(&mut open, &mut segments).or(anchor);
                }
            }
            Line::Heading { speaker, time } => {
                anchor = close(&mut open, &mut segments).or(anchor);
                // A bare time heads loose text: paragraph breaks still split it.
                let labelled = speaker.is_some();
                open = Some(Segment { speaker, start: time.or(anchor.take()), labelled, ..Default::default() });
            }
            Line::Said { speaker, time, text } => {
                anchor = close(&mut open, &mut segments).or(anchor);
                let mut segment = Segment { speaker, start: time.or(anchor.take()), labelled: true, ..Default::default() };
                segment.push_text(&text);
                open = Some(segment);
            }
            Line::Text(text) => {
                if is_footer(&text) {
                    continue;
                }
                open.get_or_insert_with(|| Segment { start: anchor.take(), ..Default::default() }).push_text(&text);
            }
        }
    }
    close(&mut open, &mut segments);

    // A short untitled block before the first label is a heading (title, date).
    if let Some(first) = segments.iter().position(|s| s.labelled) {
        let preamble: usize = segments[..first].iter().map(|s| s.lines).sum();
        if first > 0 && preamble <= PREAMBLE_LINES {
            segments.drain(..first);
        }
    }
    (segments, format)
}

/// Otter's "Transcribed by https://otter.ai" line.
fn is_footer(line: &str) -> bool {
    let lower = line.to_lowercase();
    lower.starts_with("transcribed by") && lower.contains("otter.ai")
}

fn word_count(text: &str) -> u64 {
    text.split_whitespace().count() as u64
}

fn spoken_ms(text: &str) -> u64 {
    (word_count(text) * MS_PER_WORD).max(MIN_TURN_MS)
}

// ------------------------------------------------------------------ turns

/// Gives every passage a speaker id and times. A passage without a time
/// starts when the one before ends; one without an end runs until the next
/// timed passage, or as long as its words take to say.
fn finish(segments: Vec<Segment>) -> Vec<DiarizedTurn> {
    let segments: Vec<Segment> = segments.into_iter().filter(|s| !s.text.trim().is_empty()).collect();
    let offset = segments.iter().filter_map(|s| s.start).min().filter(|&first| first >= REBASE_AFTER_MS).unwrap_or(0);
    let starts: Vec<Option<u64>> = segments.iter().map(|s| s.start.map(|t| t - offset)).collect();
    let mut ids: HashMap<String, (String, String)> = HashMap::new();
    let mut turns: Vec<DiarizedTurn> = Vec::with_capacity(segments.len());
    let mut previous_end = 0u64;
    for (index, segment) in segments.iter().enumerate() {
        let start = starts[index].unwrap_or(previous_end);
        let spoken = spoken_ms(&segment.text);
        let next_start = starts[index + 1..].iter().flatten().next().copied().filter(|&next| next > start);
        let end = match segment.end.map(|t| t.saturating_sub(offset)) {
            Some(end) if end > start => end,
            _ => match (next_start, starts[index]) {
                // Timed headings (Otter) run until the next one, unless
                // a long silence follows a few words.
                (Some(next), Some(_)) => next.min(start + spoken * 2 + 5_000),
                (Some(next), None) => (start + spoken).min(next.max(start + MIN_TURN_MS)),
                (None, _) => start + spoken,
            },
        };
        let name = segment.speaker.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| UNNAMED_SPEAKER.to_string());
        let next_id = format!("imported_{}", ids.len() + 1);
        let (speaker_id, speaker_name) = ids.entry(name.to_lowercase()).or_insert_with(|| (next_id, name)).clone();
        turns.push(DiarizedTurn {
            speaker_id,
            speaker_name,
            start_ms: start,
            end_ms: end,
            channel: 1,
            text: segment.text.trim().to_string(),
            snippet_path: None,
            candidate_snippets: Vec::new(),
            current_snippet_idx: 0,
        });
        previous_end = previous_end.max(end);
    }
    turns
}

#[cfg(test)]
#[path = "transcript_import_tests.rs"]
mod tests;
