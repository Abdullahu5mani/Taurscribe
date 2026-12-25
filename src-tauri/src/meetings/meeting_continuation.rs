//! Continuing a meeting: if the user stops recording a call and starts recording
//! the same call again within a few minutes, the second recording is appended to
//! the first meeting instead of saving a second one.
//!
//! Saved meetings keep only a mono playback copy, but speaker separation needs the
//! two channels (mic = you, other = the call). So after a meeting from a known call
//! is saved, its stereo WAV is kept in `meetings/continuation/` until the window
//! closes, then deleted. Only the most recent meeting is kept.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::meetings::meeting_detector::MeetingInfo;

/// Minutes after a recording ends in which recording the same call continues it
/// (0 = never). Settings → Meetings.
static WINDOW_MINUTES: AtomicU64 = AtomicU64::new(10);
/// A recording of a known call that is still capturing or still waiting to be
/// processed. It pins the kept recording it may continue, so that recording is
/// not expired underneath it. The pin can be set when the recording starts, or
/// later, when an earlier part of the same call finishes processing while this
/// one is already running (`remember`).
struct InFlight {
    token: u64,
    call_key: String,
    /// Unix seconds when the recording started.
    started_at: u64,
    claimed: Option<i64>,
}
static IN_FLIGHT: std::sync::Mutex<Vec<InFlight>> = std::sync::Mutex::new(Vec::new());
/// The capturing recording's entry in `IN_FLIGHT`.
static LIVE_TOKEN: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn in_flight() -> std::sync::MutexGuard<'static, Vec<InFlight>> {
    IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner())
}

fn forget_in_flight(token: u64) {
    in_flight().retain(|entry| entry.token != token);
}

/// A stopped recording keeps its entry (and any pin) while it processes. A later
/// recording owns its own entry and cannot have it cleared by an older job.
pub struct ProcessingClaim(Option<u64>);
pub fn detach_recording_claim() -> ProcessingClaim {
    ProcessingClaim(LIVE_TOKEN.lock().unwrap_or_else(|e| e.into_inner()).take())
}
impl Drop for ProcessingClaim {
    fn drop(&mut self) {
        if let Some(token) = self.0 {
            forget_in_flight(token);
        }
        cleanup_expired();
    }
}
fn is_claimed(id: i64) -> bool {
    in_flight().iter().any(|entry| entry.claimed == Some(id))
}

/// Pins `meeting_id` for in-flight recordings of `call_key` that started after
/// it ended (`ended_at`) and within the window: they began while it was still
/// being processed, before there was anything to claim.
fn claim_for_later_recordings(meeting_id: i64, call_key: &str, ended_at: u64, minutes: u64) {
    for entry in in_flight().iter_mut() {
        if entry.call_key == call_key && entry.started_at >= ended_at && entry.started_at - ended_at <= minutes * 60 {
            entry.claimed = Some(meeting_id);
        }
    }
}

/// Silence between the joined recordings (helps speaker separation see the seam).
const GAP_SECONDS: f32 = 1.0;

pub fn window_minutes() -> u64 {
    WINDOW_MINUTES.load(Ordering::Relaxed)
}

pub fn set_window_minutes(minutes: u64) -> u64 {
    let m = minutes.min(120);
    WINDOW_MINUTES.store(m, Ordering::Relaxed);
    if m == 0 {
        discard();
    }
    m
}

/// The recording that can still be continued.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Pending {
    pub meeting_id: i64,
    pub call_key: String,
    pub wav: PathBuf,
    /// Unix seconds when the recording ended.
    pub ended_at: u64,
    /// Length of the kept recording, so names from it can be carried over.
    pub duration_ms: u64,
}

/// Identifies "the same call": the app plus its meeting link, or its window title
/// when there is no link. None for recordings without a detected call.
pub fn call_key(info: Option<&MeetingInfo>) -> Option<String> {
    let m = info?;
    let platform = m.platform.to_lowercase();
    let app = m.app_name.to_lowercase();
    let url = m.url.trim();
    if !url.is_empty() {
        // URL paths and opaque room identifiers can be case-sensitive. Normalize
        // only the scheme and authority; different rooms must never be appended.
        let place = if let Some((scheme, rest)) = url.split_once("://") {
            let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            format!(
                "{}://{}{}",
                scheme.to_lowercase(),
                rest[..split].to_lowercase(),
                &rest[split..]
            )
        } else {
            url.to_string()
        };
        // Teams' /v2/ entry point identifies the application, not a call.
        if platform == "teams" && !url.contains("/meetup-join/") && !url.contains("/meet/") {
            return None;
        }
        return Some(format!("{platform}|{app}|{place}"));
    }
    let title = m.title.trim();
    // Generic window titles cannot distinguish consecutive calls in one process.
    // Nor can the name the detector gives a call without one ("Slack huddle").
    if title.is_empty()
        || crate::meetings::meeting_detector::is_untitled_call_name(title)
        || matches!(
            title.to_lowercase().as_str(),
            "meeting" | "call" | "zoom" | "zoom meeting" | "microsoft teams" | "teams" | "google meet" | "meet"
        )
    {
        return None;
    }
    Some(format!("{platform}|{app}|{}|{title}", m.pid))
}

fn dir() -> Option<PathBuf> {
    let d = crate::meetings::commands::meetings::get_meetings_dir()
        .ok()?
        .join("continuation");
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

fn state_file() -> Option<PathBuf> {
    dir().map(|d| d.join("pending.json"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load() -> Option<Pending> {
    load_in(&dir()?)
}

fn load_in(directory: &Path) -> Option<Pending> {
    let mut pending: Pending =
        serde_json::from_str(&std::fs::read_to_string(directory.join("pending.json")).ok()?).ok()?;
    // The metadata is copied with this directory during a storage move. Resolve
    // its owned WAV against the current location, not an obsolete absolute root.
    if pending.wav.parent()?.file_name()? == "continuation" {
        pending.wav = directory.join(pending.wav.file_name()?);
    }
    Some(pending)
}

/// Deletes the kept recording.
pub fn discard() {
    if let Some(d) = dir() {
        discard_in(&d);
    }
}

fn discard_in(directory: &Path) {
    if let Some(p) = load_in(directory) {
        let _ = std::fs::remove_file(&p.wav);
    }
    let _ = std::fs::remove_file(directory.join("pending.json"));
}

/// Forgets the kept recording if it belongs to `meeting_id`: the meeting was
/// deleted, or its audio changed (trimmed) so the kept copy no longer matches it.
pub fn forget_meeting(meeting_id: i64) {
    if let Some(d) = dir() {
        forget_meeting_in(&d, meeting_id);
    }
}

fn forget_meeting_in(directory: &Path, meeting_id: i64) {
    if load_in(directory).is_some_and(|p| p.meeting_id == meeting_id) {
        discard_in(directory);
    }
}

/// Deletes the kept recording once its window has closed (or it is unusable).
pub fn cleanup_expired() {
    if let Some(p) = load() {
        let claimed = is_claimed(p.meeting_id);
        if should_discard(&p, claimed, now(), window_minutes()) {
            discard();
        }
    }
}

fn should_discard(p: &Pending, claimed: bool, current_time: u64, minutes: u64) -> bool {
    !claimed && (current_time.saturating_sub(p.ended_at) > minutes * 60 || !p.wav.exists())
}

/// A recording of `call_key` is starting. Pin the previous WAV now if it
/// matches: it must not be expired while the new recording is in progress. The
/// recording is also registered, so an earlier part still being processed can
/// pin itself to it when it is saved.
pub fn claim_for_recording(call_key: &str) {
    let minutes = window_minutes();
    if minutes == 0 {
        return;
    }
    let started_at = now();
    let claimed = load()
        .filter(|p| p.call_key == call_key && started_at.saturating_sub(p.ended_at) <= minutes * 60 && p.wav.exists())
        .map(|p| p.meeting_id);
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    let previous = LIVE_TOKEN.lock().unwrap_or_else(|e| e.into_inner()).replace(token);
    let mut entries = in_flight();
    if let Some(previous) = previous {
        entries.retain(|entry| entry.token != previous);
    }
    entries.push(InFlight {
        token,
        call_key: call_key.to_string(),
        started_at,
        claimed,
    });
}

/// The recording did not start or was cancelled: nothing will continue.
pub fn release_recording_claim() {
    if let Some(token) = LIVE_TOKEN.lock().unwrap_or_else(|e| e.into_inner()).take() {
        forget_in_flight(token);
    }
    cleanup_expired();
}

/// The kept recording, if `call_key` names the same call and the recording
/// that ended at `recording_ended_at` (unix seconds) started within the window
/// after it ended. Measured from the recordings themselves, not from now: the
/// job may have waited in the processing queue.
pub fn take_match(call_key: &str, recording_ms: u64, recording_ended_at: u64) -> Option<Pending> {
    let minutes = window_minutes();
    if minutes == 0 {
        return None;
    }
    let p = load()?;
    let started_at = recording_ended_at.saturating_sub(recording_ms / 1000);
    let claimed = is_claimed(p.meeting_id);
    continues(&p, call_key, started_at, claimed, minutes).then_some(p)
}

/// Whether a recording of `call_key` that began at `started_at` goes on from `p`.
fn continues(p: &Pending, call_key: &str, started_at: u64, claimed: bool, minutes: u64) -> bool {
    let gap = started_at.saturating_sub(p.ended_at);
    p.call_key == call_key && (claimed || gap <= minutes * 60) && p.wav.exists()
}

/// When `path` was last written, in unix seconds: for a capture, when the
/// recording ended. Now if it can't be read.
pub fn ended_at_of(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or_else(now)
}

/// Keeps `wav` (the full stereo recording of meeting `meeting_id`) so a restart
/// of the same call can continue it. Replaces any older kept recording.
/// `ended_at` is when the recording ended (unix seconds); the window runs from
/// then, not from when processing finished.
pub fn remember(meeting_id: i64, call_key: &str, wav: &Path, duration_ms: u64, ended_at: u64) {
    let minutes = window_minutes();
    if minutes == 0 {
        return;
    }
    let Some(d) = dir() else { return };
    let dest = d.join(format!("meeting_{meeting_id}.wav"));
    let old = load();
    let old_claimed = old.as_ref().is_some_and(|o| is_claimed(o.meeting_id));
    if !may_replace(old.as_ref(), meeting_id, old_claimed) {
        log::info!(
            "[MEETING] Not keeping meeting {meeting_id} for continuing: a rejoin has claimed the kept recording"
        );
        return;
    }
    // A hard link costs nothing; the caller then deletes its own name for the file.
    if dest != wav {
        let _ = std::fs::remove_file(&dest); // an older version of the same meeting
    }
    let kept = dest == wav || std::fs::hard_link(wav, &dest).is_ok() || std::fs::copy(wav, &dest).is_ok();
    if !kept {
        return;
    }
    if let Some(o) = old.filter(|o| o.wav != dest) {
        let _ = std::fs::remove_file(o.wav);
    }
    // A recording of this call that began while this one was processing had
    // nothing to claim when it started; pin this one for it now.
    claim_for_later_recordings(meeting_id, call_key, ended_at, minutes);
    let p = Pending {
        meeting_id,
        call_key: call_key.to_string(),
        wav: dest,
        ended_at,
        duration_ms,
    };
    if let (Some(f), Ok(json)) = (state_file(), serde_json::to_string(&p)) {
        let _ = std::fs::write(f, json);
    }
    // Delete it when the window closes, even if nothing else happens.
    let window = Duration::from_secs((ended_at + minutes * 60 + 5).saturating_sub(now()));
    std::thread::spawn(move || {
        std::thread::sleep(window);
        cleanup_expired();
    });
}

/// Whether meeting `meeting_id` may replace the kept recording `old`. Only one
/// is kept, and one a rejoin in progress has claimed must stay for it.
fn may_replace(old: Option<&Pending>, meeting_id: i64, old_claimed: bool) -> bool {
    match old {
        Some(o) => o.meeting_id == meeting_id || !old_claimed,
        None => true,
    }
}

/// Writes `first` + `GAP_SECONDS` of silence + `second` to `out`, in
/// `second`'s format. Both must have the same channels and rate; a first part
/// recorded before recordings became 16-bit is converted.
pub fn join_wavs(first: &Path, second: &Path, out: &Path) -> Result<(), String> {
    let a = hound::WavReader::open(first).map_err(|e| format!("{}: {e}", first.display()))?;
    let b = hound::WavReader::open(second).map_err(|e| format!("{}: {e}", second.display()))?;
    let spec = b.spec();
    // The one difference allowed: a float first part (recorded before
    // recordings became 16-bit) joined to an integer second part.
    let a_spec = a.spec();
    let converts = a_spec.sample_format == hound::SampleFormat::Float
        && spec.sample_format == hound::SampleFormat::Int
        && a_spec.channels == spec.channels
        && a_spec.sample_rate == spec.sample_rate;
    if a_spec != spec && !converts {
        return Err(format!("recordings differ ({:?} vs {:?})", a_spec, spec));
    }
    let gap = (spec.sample_rate as f32 * GAP_SECONDS) as usize * spec.channels as usize;
    // Both parts must fit one WAV; otherwise the caller saves a separate meeting
    // rather than writing a joined file whose length wraps.
    crate::audio::mic_stream::ensure_wav_fits(
        &spec,
        a.len() as u64 + gap as u64 + b.len() as u64,
        "The continued meeting",
    )?;
    let mut w = hound::WavWriter::create(out, spec).map_err(|e| e.to_string())?;
    let put = |w: &mut hound::WavWriter<_>, value: Sample| -> Result<(), String> {
        match (spec.sample_format, value) {
            (hound::SampleFormat::Float, Sample::Float(v)) => w.write_sample(v),
            (hound::SampleFormat::Int, Sample::Int(v)) => w.write_sample(v),
            // Never reached: an integer first part has the output's own format.
            (hound::SampleFormat::Float, Sample::Int(v)) => w.write_sample(v as f32 / full_scale(&a_spec)),
            (hound::SampleFormat::Int, Sample::Float(v)) => {
                let max = full_scale(&spec);
                w.write_sample((v.clamp(-1.0, 1.0) * (max - 1.0)).round() as i32)
            }
        }
        .map_err(|e| e.to_string())
    };
    for value in samples(a)? {
        put(&mut w, value?)?;
    }
    let silence = if spec.sample_format == hound::SampleFormat::Float {
        Sample::Float(0.0)
    } else {
        Sample::Int(0)
    };
    for _ in 0..gap {
        put(&mut w, silence)?;
    }
    for value in samples(b)? {
        // `b` is always in the output format.
        put(&mut w, value?)?;
    }
    w.finalize().map_err(|e| e.to_string())
}

#[derive(Clone, Copy)]
enum Sample {
    Float(f32),
    Int(i32),
}

/// The value of a full-scale sample in an integer format (32768 for 16-bit).
fn full_scale(spec: &hound::WavSpec) -> f32 {
    (1i64 << (spec.bits_per_sample.max(1) - 1)) as f32
}

fn samples(
    reader: hound::WavReader<std::io::BufReader<std::fs::File>>,
) -> Result<Box<dyn Iterator<Item = Result<Sample, String>>>, String> {
    Ok(match reader.spec().sample_format {
        hound::SampleFormat::Float => Box::new(
            reader
                .into_samples::<f32>()
                .map(|s| s.map(Sample::Float).map_err(|e| e.to_string())),
        ),
        hound::SampleFormat::Int => Box::new(
            reader
                .into_samples::<i32>()
                .map(|s| s.map(Sample::Int).map_err(|e| e.to_string())),
        ),
    })
}

/// Carries names from the first recording onto the re-separated whole: a caller
/// whose speech in the first part overlaps most with a speaker the user had named
/// (or one the vault recognised) takes that name and id, unless the new run
/// already recognised them from the vault. At least half of what they said there
/// must have been under the name, so that one line the user moved doesn't rename
/// everything a caller said. `first_part_ms` is where part 1 ends.
pub fn carry_names(
    turns: &mut [crate::meetings::diarization::DiarizedTurn],
    old: &[crate::meetings::commands::meetings::StoredTurn],
    first_part_ms: u64,
) {
    use std::collections::HashMap;
    let named = |name: &str| !(name.starts_with("Speaker ") || name == "Remote Participant" || name == "You");
    // Overlap (ms) between each new caller id and each old named caller id, in part 1.
    let mut overlap: HashMap<(String, String), u64> = HashMap::new();
    // How long each new caller spoke in part 1.
    let mut spoke: HashMap<String, u64> = HashMap::new();
    for t in turns.iter().filter(|t| t.channel == 1 && t.start_ms < first_part_ms) {
        *spoke.entry(t.speaker_id.clone()).or_default() += t.end_ms.min(first_part_ms).saturating_sub(t.start_ms);
        for (oid, oname, os, oe, och, _, _) in old.iter() {
            if *och != 1 || !named(oname) {
                continue;
            }
            let (s, e) = (t.start_ms.max(*os as u64), t.end_ms.min(*oe as u64));
            if e > s {
                *overlap.entry((t.speaker_id.clone(), oid.clone())).or_default() += e - s;
            }
        }
    }
    // Best old speaker for each new one, most overlap first; each old speaker used once.
    let mut pairs: Vec<((String, String), u64)> = overlap.into_iter().collect();
    // Ties broken by id so the result does not depend on HashMap order.
    pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut used_new = std::collections::HashSet::new();
    let mut used_old = std::collections::HashSet::new();
    let mut rename: HashMap<String, (String, String)> = HashMap::new();
    for ((new_id, old_id), shared) in pairs {
        if used_new.contains(&new_id) || used_old.contains(&old_id) {
            continue;
        }
        // Already a vault person in this run: the voice match wins. Both are
        // settled, so nobody else in this run can take that old name.
        if !new_id.starts_with("speaker_remote_") {
            used_new.insert(new_id);
            used_old.insert(old_id);
            continue;
        }
        if shared * 2 < spoke.get(&new_id).copied().unwrap_or(0) {
            continue;
        }
        let name = old
            .iter()
            .find(|o| o.0 == old_id)
            .map(|o| o.1.clone())
            .unwrap_or_default();
        used_new.insert(new_id.clone());
        used_old.insert(old_id.clone());
        // Vault people keep their id; a per-meeting label ("speaker_remote_N") is
        // not reused, since the new run may give it to someone else.
        let id = if old_id.starts_with("speaker_remote_") {
            new_id.clone()
        } else {
            old_id
        };
        rename.insert(new_id, (id, name));
    }
    for t in turns.iter_mut() {
        if let Some((id, name)) = rename.get(&t.speaker_id) {
            t.speaker_id = id.clone();
            t.speaker_name = name.clone();
        }
    }
}

/// The second recording's turns alone, timed from its own start: used to save
/// it as a meeting of its own when the meeting it continued was deleted while
/// it processed. `first_part_ms` is where part 1 ends in the joined recording.
pub fn second_part_turns(
    turns: &[crate::meetings::diarization::DiarizedTurn],
    first_part_ms: u64,
) -> Vec<crate::meetings::diarization::DiarizedTurn> {
    let offset = first_part_ms + (GAP_SECONDS * 1000.0) as u64;
    turns
        .iter()
        .filter(|t| t.end_ms > offset)
        .map(|t| {
            let mut t = t.clone();
            t.start_ms = t.start_ms.max(offset) - offset;
            t.end_ms -= offset;
            t
        })
        .collect()
}

#[cfg(test)]
mod tests;
