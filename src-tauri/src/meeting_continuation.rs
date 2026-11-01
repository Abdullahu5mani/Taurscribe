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

use crate::meeting_detector::MeetingInfo;

/// Minutes after a recording ends in which recording the same call continues it
/// (0 = never). Settings → Meetings.
static WINDOW_MINUTES: AtomicU64 = AtomicU64::new(10);
static CLAIMED_MEETING: std::sync::Mutex<Option<i64>> = std::sync::Mutex::new(None);

// A stopped recording keeps its continuation pin while it processes. A later
// recording owns its own pin and cannot have it cleared by an older job.
static PROCESSING_CLAIMS: std::sync::Mutex<Vec<i64>> = std::sync::Mutex::new(Vec::new());
pub struct ProcessingClaim(Option<i64>);
pub fn detach_recording_claim() -> ProcessingClaim {
    let mut active = CLAIMED_MEETING.lock().unwrap_or_else(|e| e.into_inner());
    let claim = active.take();
    if let Some(id) = claim {
        PROCESSING_CLAIMS.lock().unwrap_or_else(|e| e.into_inner()).push(id);
    }
    ProcessingClaim(claim)
}
impl Drop for ProcessingClaim {
    fn drop(&mut self) {
        if let Some(id) = self.0 {
            let mut claims = PROCESSING_CLAIMS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(index) = claims.iter().position(|value| *value == id) {
                claims.remove(index);
            }
        }
        cleanup_expired();
    }
}
fn is_claimed(id: i64) -> bool {
    CLAIMED_MEETING.lock().ok().is_some_and(|claim| *claim == Some(id))
        || PROCESSING_CLAIMS.lock().ok().is_some_and(|claims| claims.contains(&id))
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
    if title.is_empty()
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
    let d = crate::commands::meetings::get_meetings_dir().ok()?.join("continuation");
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
    if let Some(p) = load() {
        let _ = std::fs::remove_file(&p.wav);
    }
    if let Some(f) = state_file() {
        let _ = std::fs::remove_file(f);
    }
}

/// Forgets the kept recording if it belongs to `meeting_id` (the meeting was deleted).
pub fn forget_meeting(meeting_id: i64) {
    if load().is_some_and(|p| p.meeting_id == meeting_id) {
        discard();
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

/// Pin the previous WAV as soon as a matching recording starts. It must not be
/// expired while the new recording is still in progress.
pub fn claim_for_recording(call_key: &str) {
    if window_minutes() == 0 {
        return;
    }
    if let Some(p) = load() {
        if p.call_key == call_key && now().saturating_sub(p.ended_at) <= window_minutes() * 60 && p.wav.exists() {
            if let Ok(mut claim) = CLAIMED_MEETING.lock() {
                *claim = Some(p.meeting_id);
            }
        }
    }
}

pub fn release_recording_claim() {
    if let Ok(mut claim) = CLAIMED_MEETING.lock() {
        *claim = None;
    }
    cleanup_expired();
}

/// The kept recording, if `call_key` names the same call and the recording that
/// is ending now started within the window after it ended.
pub fn take_match(call_key: &str, recording_ms: u64) -> Option<Pending> {
    let minutes = window_minutes();
    if minutes == 0 {
        return None;
    }
    let p = load()?;
    let started_at = now().saturating_sub(recording_ms / 1000);
    let gap = started_at.saturating_sub(p.ended_at);
    let claimed = is_claimed(p.meeting_id);
    (p.call_key == call_key && (claimed || gap <= minutes * 60) && p.wav.exists()).then_some(p)
}

/// Keeps `wav` (the full stereo recording of meeting `meeting_id`) so a restart
/// of the same call can continue it. Replaces any older kept recording.
pub fn remember(meeting_id: i64, call_key: &str, wav: &Path, duration_ms: u64) {
    if window_minutes() == 0 {
        return;
    }
    let Some(d) = dir() else { return };
    let dest = d.join(format!("meeting_{meeting_id}.wav"));
    let old = load();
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
    let p = Pending {
        meeting_id,
        call_key: call_key.to_string(),
        wav: dest,
        ended_at: now(),
        duration_ms,
    };
    if let (Some(f), Ok(json)) = (state_file(), serde_json::to_string(&p)) {
        let _ = std::fs::write(f, json);
    }
    // Delete it when the window closes, even if nothing else happens.
    let window = Duration::from_secs(window_minutes() * 60 + 5);
    std::thread::spawn(move || {
        std::thread::sleep(window);
        cleanup_expired();
    });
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
    crate::audio::ensure_wav_fits(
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
/// already recognised them from the vault. `first_part_ms` is where part 1 ends.
pub fn carry_names(
    turns: &mut [crate::diarization::DiarizedTurn],
    old: &[crate::commands::meetings::StoredTurn],
    first_part_ms: u64,
) {
    use std::collections::HashMap;
    let named = |name: &str| !(name.starts_with("Speaker ") || name == "Remote Participant" || name == "You");
    // Overlap (ms) between each new caller id and each old named caller id, in part 1.
    let mut overlap: HashMap<(String, String), u64> = HashMap::new();
    for t in turns.iter().filter(|t| t.channel == 1 && t.start_ms < first_part_ms) {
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
    for ((new_id, old_id), _) in pairs {
        if used_new.contains(&new_id) || used_old.contains(&old_id) {
            continue;
        }
        // Already a vault person in this run: the voice match wins.
        if !new_id.starts_with("speaker_remote_") {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diarization::DiarizedTurn;

    #[test]
    fn active_continuation_survives_original_window() {
        let p = Pending {
            meeting_id: 1,
            call_key: "meet|chrome|abc".into(),
            wav: PathBuf::from("/nonexistent/taurscribe-test.wav"),
            ended_at: 100,
            duration_ms: 1_000,
        };
        assert!(!should_discard(&p, true, 1_000, 10));
        assert!(should_discard(&p, false, 1_000, 10));
    }

    fn info(url: &str, title: &str) -> MeetingInfo {
        MeetingInfo {
            pid: 1,
            app_name: "Google Chrome".into(),
            title: title.into(),
            url: url.into(),
            platform: "meet".into(),
            confidence: 90,
            should_record: true,
            is_using_mic: true,
            is_playing_audio: true,
        }
    }

    #[test]
    fn same_call_by_link_then_title() {
        let a = call_key(Some(&info("https://meet.google.com/abc-defg-hij", "Standup"))).unwrap();
        let b = call_key(Some(&info("https://meet.google.com/abc-defg-hij", "Standup (2)"))).unwrap();
        assert_eq!(a, b, "the link identifies the call; the title can change");
        assert_ne!(
            a,
            call_key(Some(&info("https://meet.google.com/xyz", "Standup"))).unwrap()
        );
        assert!(call_key(Some(&info("", ""))).is_none());
        assert!(call_key(None).is_none());
    }

    #[test]
    fn opaque_room_ids_keep_their_case() {
        let mut first = info("https://teams.microsoft.com/l/meetup-join/19%3Ameeting_AbCd", "Meeting");
        first.platform = "teams".into();
        let mut second = first.clone();
        second.url = first.url.replace("AbCd", "aBcD");
        assert_ne!(call_key(Some(&first)), call_key(Some(&second)));
        second.url = first
            .url
            .replace("https://teams.microsoft.com", "HTTPS://TEAMS.MICROSOFT.COM");
        assert_eq!(call_key(Some(&first)), call_key(Some(&second)));
    }

    #[test]
    fn generic_titles_and_app_entry_urls_do_not_identify_a_call() {
        for title in ["Zoom Meeting", "Meeting", "Call", "Microsoft Teams"] {
            assert_eq!(call_key(Some(&info("", title))), None);
        }
        let mut teams = info("https://teams.microsoft.com/v2/", "Team chat");
        teams.platform = "teams".into();
        assert_eq!(call_key(Some(&teams)), None);
        let first = info("", "Design review");
        let mut second = first.clone();
        second.pid += 1;
        assert_ne!(call_key(Some(&first)), call_key(Some(&second)));
        assert_eq!(call_key(Some(&first)), call_key(Some(&first)));
    }

    #[test]
    fn joins_with_a_gap() {
        let d = std::env::temp_dir().join(format!("ts_join_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 1000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        for (name, v, n) in [("a.wav", 0.5f32, 300), ("b.wav", -0.5, 200)] {
            let mut w = hound::WavWriter::create(d.join(name), spec).unwrap();
            for _ in 0..n * 2 {
                w.write_sample(v).unwrap();
            }
            w.finalize().unwrap();
        }
        join_wavs(&d.join("a.wav"), &d.join("b.wav"), &d.join("ab.wav")).unwrap();
        let r = hound::WavReader::open(d.join("ab.wav")).unwrap();
        assert_eq!(r.duration(), 300 + 1000 + 200);
        let samples = r.into_samples::<f32>().collect::<Result<Vec<_>, _>>().unwrap();
        assert!(samples[..600].iter().all(|&s| s == 0.5));
        assert!(samples[600..2600].iter().all(|&s| s == 0.0));
        assert!(samples[2600..].iter().all(|&s| s == -0.5));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn continuation_preserves_integer_pcm_channels_and_source_files_exactly() {
        let d = std::env::temp_dir().join(format!("ts_join_pcm_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for bits in [16, 24, 32] {
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 8000,
                bits_per_sample: bits,
                sample_format: hound::SampleFormat::Int,
            };
            let a = d.join(format!("a-{bits}.wav"));
            let b = d.join(format!("b-{bits}.wav"));
            let out = d.join(format!("out-{bits}.wav"));
            let first = [1i32, -2, 300, -400, 32767, -32768];
            let second = [-900i32, 1000, -1500, 2000];
            for (path, values) in [(&a, first.as_slice()), (&b, second.as_slice())] {
                let mut w = hound::WavWriter::create(path, spec).unwrap();
                for &sample in values {
                    w.write_sample(sample).unwrap();
                }
                w.finalize().unwrap();
            }
            let original_a = std::fs::read(&a).unwrap();
            let original_b = std::fs::read(&b).unwrap();
            join_wavs(&a, &b, &out).unwrap();
            let mut reader = hound::WavReader::open(out).unwrap();
            assert_eq!(reader.spec(), spec);
            let samples = reader.samples::<i32>().collect::<Result<Vec<_>, _>>().unwrap();
            assert_eq!(&samples[..first.len()], &first);
            let gap = (8000.0 * GAP_SECONDS) as usize * 2;
            assert!(samples[first.len()..first.len() + gap].iter().all(|&s| s == 0));
            assert_eq!(&samples[first.len() + gap..], &second);
            assert_eq!(std::fs::read(a).unwrap(), original_a);
            assert_eq!(std::fs::read(b).unwrap(), original_b);
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn mismatched_continuations_preserve_existing_output_and_both_inputs() {
        let d = std::env::temp_dir().join(format!("ts_join_mismatch_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let a = d.join("a.wav");
        let b = d.join("b.wav");
        let out = d.join("out.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        for mismatch in [
            hound::WavSpec { channels: 1, ..spec },
            hound::WavSpec {
                sample_rate: 16000,
                ..spec
            },
            hound::WavSpec {
                bits_per_sample: 24,
                ..spec
            },
        ] {
            for (path, format) in [(&a, spec), (&b, mismatch)] {
                let mut w = hound::WavWriter::create(path, format).unwrap();
                for _ in 0..format.channels {
                    w.write_sample(100i32).unwrap();
                }
                w.finalize().unwrap();
            }
            std::fs::write(&out, b"existing playback").unwrap();
            let original_a = std::fs::read(&a).unwrap();
            let original_b = std::fs::read(&b).unwrap();
            assert!(join_wavs(&a, &b, &out).unwrap_err().contains("recordings differ"));
            assert_eq!(std::fs::read(&out).unwrap(), b"existing playback");
            assert_eq!(std::fs::read(&a).unwrap(), original_a);
            assert_eq!(std::fs::read(&b).unwrap(), original_b);
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_float_first_part_joins_a_16_bit_second_part_converted() {
        let d = std::env::temp_dir().join(format!("ts_join_mixed_{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&d).unwrap();
        let float = hound::WavSpec {
            channels: 2,
            sample_rate: 8000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let pcm = crate::commands::recording::recording_spec(2, 8000);
        let (a, b, out) = (d.join("a.wav"), d.join("b.wav"), d.join("out.wav"));
        let mut w = hound::WavWriter::create(&a, float).unwrap();
        for v in [0.5f32, -0.5, 1.5, -1.0] {
            w.write_sample(v).unwrap();
        }
        w.finalize().unwrap();
        let mut w = hound::WavWriter::create(&b, pcm).unwrap();
        for v in [100i16, -100] {
            w.write_sample(v).unwrap();
        }
        w.finalize().unwrap();
        join_wavs(&a, &b, &out).unwrap();
        let mut reader = hound::WavReader::open(&out).unwrap();
        assert_eq!(reader.spec(), pcm);
        let samples = reader.samples::<i16>().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(&samples[..4], &[16384, -16384, 32767, -32767]);
        assert_eq!(&samples[samples.len() - 2..], &[100, -100]);
        // The other way round is not a recording this app makes.
        assert!(join_wavs(&b, &a, &out).unwrap_err().contains("recordings differ"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn names_carry_over_by_overlap() {
        let t = |id: &str, name: &str, s: u64, e: u64| DiarizedTurn {
            speaker_id: id.into(),
            speaker_name: name.into(),
            start_ms: s,
            end_ms: e,
            channel: 1,
            text: String::new(),
            snippet_path: None,
            candidate_snippets: vec![],
            current_snippet_idx: 0,
        };
        let old: Vec<crate::commands::meetings::StoredTurn> = vec![
            ("person_bob".into(), "Bob".into(), 0, 5000, 1, None, None),
            ("speaker_remote_2".into(), "Speaker 2".into(), 5000, 9000, 1, None, None),
        ];
        let mut turns = vec![
            t("speaker_remote_1", "Speaker 1", 0, 5000),
            t("speaker_remote_2", "Speaker 2", 5000, 9000),
            t("speaker_remote_1", "Speaker 1", 12000, 15000),
        ];
        carry_names(&mut turns, &old, 10_000);
        assert_eq!(turns[0].speaker_name, "Bob");
        assert_eq!(turns[2].speaker_id, "person_bob", "Bob's later turns follow");
        assert_eq!(turns[1].speaker_name, "Speaker 2", "unnamed speakers are left alone");
    }

    #[test]
    fn equal_overlaps_pick_the_same_name_every_time() {
        let t = |id: &str, s: u64, e: u64| DiarizedTurn {
            speaker_id: id.into(),
            speaker_name: "Speaker 1".into(),
            start_ms: s,
            end_ms: e,
            channel: 1,
            text: String::new(),
            snippet_path: None,
            candidate_snippets: vec![],
            current_snippet_idx: 0,
        };
        // The new caller overlaps Ann and Bob by exactly the same amount.
        let old: Vec<crate::commands::meetings::StoredTurn> = vec![
            ("person_bob".into(), "Bob".into(), 1000, 2000, 1, None, None),
            ("person_ann".into(), "Ann".into(), 0, 1000, 1, None, None),
        ];
        // Each run builds fresh HashMaps with new random seeds; the result
        // used to follow their iteration order.
        for _ in 0..50 {
            let mut turns = vec![t("speaker_remote_1", 0, 2000)];
            carry_names(&mut turns, &old, 5_000);
            assert_eq!(turns[0].speaker_name, "Ann");
            assert_eq!(turns[0].speaker_id, "person_ann");
        }
    }
}

#[cfg(test)]
mod relocated_continuation_tests {
    use super::*;
    #[test]
    fn relocated_metadata_resolves_the_kept_wav_in_its_current_directory() {
        let root = std::env::temp_dir().join(format!("taurscribe-relocated-{:016x}", rand::random::<u64>()));
        let directory = root.join("new/continuation");
        std::fs::create_dir_all(&directory).unwrap();
        let pending = Pending {
            meeting_id: 42,
            call_key: "call".into(),
            wav: root.join("old/continuation/meeting_42.wav"),
            ended_at: now(),
            duration_ms: 1000,
        };
        std::fs::write(directory.join("pending.json"), serde_json::to_vec(&pending).unwrap()).unwrap();
        std::fs::write(directory.join("meeting_42.wav"), b"retained stereo recording").unwrap();
        let relocated = load_in(&directory).unwrap();
        assert_eq!(relocated.wav, directory.join("meeting_42.wav"));
        assert!(!should_discard(&relocated, false, now(), 10));
        std::fs::remove_dir_all(root).unwrap();
    }
}
