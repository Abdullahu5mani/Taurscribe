use super::*;
use crate::meetings::diarization::DiarizedTurn;

fn you(start_ms: u64, end_ms: u64, text: &str) -> DiarizedTurn {
    DiarizedTurn {
        speaker_id: "you".into(),
        speaker_name: "You".into(),
        start_ms,
        end_ms,
        channel: 0,
        text: text.into(),
        snippet_path: None,
        candidate_snippets: Vec::new(),
        current_snippet_idx: 0,
    }
}

fn silent_wav(path: &Path, ms: u32) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for _ in 0..(16 * ms * 2) {
        w.write_sample(0i16).unwrap();
    }
    w.finalize().unwrap();
}

struct Fixture {
    root: std::path::PathBuf,
    audio_dir: std::path::PathBuf,
    part2: std::path::PathBuf,
    joined: std::path::PathBuf,
    conn: rusqlite::Connection,
    pending: crate::meetings::meeting_continuation::Pending,
}

/// Meeting #id holding a 60 s part 1, a 30 s part 2 capture, and their
/// joined recording (60 s + 1 s gap + 30 s).
fn fixture(label: &str) -> Fixture {
    let root = std::env::temp_dir().join(format!("taurscribe-{label}-{:016x}", rand::random::<u64>()));
    let audio_dir = root.join("audio");
    std::fs::create_dir_all(&audio_dir).unwrap();
    let part2 = root.join("capture.wav");
    silent_wav(&part2, 30_000);
    let joined = audio_dir.join("joined.wav");
    silent_wav(&joined, 91_000);
    let conn = crate::app::test_support::meetings_db();
    let id = crate::meetings::commands::meetings::insert_meeting(
        &conn,
        &crate::meetings::commands::meetings::NewMeeting {
            title: "Standup",
            platform: "meet",
            app_name: "Chrome",
            url: "https://meet.google.com/abc",
            duration_ms: 60_000,
            audio_path: Some(&root.join("part1.webm").to_string_lossy()),
            transcript_raw: "part one",
            turns: &[you(0, 60_000, "part one")],
            ..Default::default()
        },
    )
    .unwrap();
    let pending = crate::meetings::meeting_continuation::Pending {
        meeting_id: id,
        call_key: "meet|chrome|https://meet.google.com/abc".into(),
        wav: root.join("continuation/meeting.wav"),
        ended_at: 0,
        duration_ms: 60_000,
    };
    Fixture {
        root,
        audio_dir,
        part2,
        joined,
        conn,
        pending,
    }
}

fn save(f: &Fixture, per_turn: bool) -> Result<super::capture_plan::SavedRecording, String> {
    let turns = [you(0, 60_000, "part one"), you(61_000, 91_000, "part two")];
    super::capture_plan::save_continued_meeting(
        &f.conn,
        &f.audio_dir,
        &f.pending,
        &f.joined,
        91_000,
        "part one part two",
        &turns,
        &f.part2,
        "live part two",
        per_turn,
        crate::meetings::commands::meetings::NewMeeting {
            title: "Standup",
            platform: "meet",
            app_name: "Chrome",
            url: "https://meet.google.com/abc",
            ..Default::default()
        },
    )
}

#[test]
fn a_continuation_replaces_the_meeting_it_continues() {
    let f = fixture("continued-save");
    let saved = save(&f, true).unwrap();
    let (duration, audio): (i64, String) = f
        .conn
        .query_row(
            "SELECT duration_ms, audio_path FROM meetings WHERE id=?1",
            [saved.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let _ = std::fs::remove_dir_all(&f.root);
    assert_eq!(saved.id, f.pending.meeting_id);
    assert_eq!(saved.audio, f.joined);
    assert_eq!((duration, audio), (91_000, f.joined.to_string_lossy().into_owned()));
}

/// The continued meeting was deleted while part 2 processed: part 2 is
/// saved alone with its own audio, turns and text instead of being lost.
#[test]
fn continuing_a_deleted_meeting_still_saves_the_new_recording() {
    let f = fixture("deleted-continuation");
    f.conn
        .execute("DELETE FROM meeting_turns WHERE meeting_id=?1", [f.pending.meeting_id])
        .unwrap();
    f.conn
        .execute("DELETE FROM meetings WHERE id=?1", [f.pending.meeting_id])
        .unwrap();
    let saved = save(&f, true).unwrap();
    let row: (i64, String, String) = f
        .conn
        .query_row(
            "SELECT duration_ms, audio_path, transcript_raw FROM meetings WHERE id=?1",
            [saved.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let turns = crate::meetings::commands::meetings::stored_turns(&f.conn, saved.id).unwrap();
    let audio_exists = saved.audio.exists();
    let in_audio_dir = saved.audio.parent() == Some(f.audio_dir.as_path());
    let deleted_still_there: i64 = f
        .conn
        .query_row(
            "SELECT COUNT(*) FROM meetings WHERE id=?1",
            [f.pending.meeting_id],
            |r| r.get(0),
        )
        .unwrap();
    let meeting_count: i64 = f
        .conn
        .query_row("SELECT COUNT(*) FROM meetings", [], |r| r.get(0))
        .unwrap();
    let identity: (String, String, String, String) = f
        .conn
        .query_row(
            "SELECT title, platform, app_name, url FROM meetings WHERE id=?1",
            [saved.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    let turn_text: String = f
        .conn
        .query_row("SELECT text FROM meeting_turns WHERE meeting_id=?1", [saved.id], |r| {
            r.get(0)
        })
        .unwrap();
    let own_audio = std::fs::read(&saved.audio).unwrap();
    let part2_audio = std::fs::read(&f.part2).unwrap();
    // Without per-turn text, the recording's own live text is used.
    f.conn.execute("DELETE FROM meetings", []).unwrap();
    let live = save(&f, false).unwrap();
    let live_text: String = f
        .conn
        .query_row("SELECT transcript_raw FROM meetings WHERE id=?1", [live.id], |r| {
            r.get(0)
        })
        .unwrap();
    let _ = std::fs::remove_dir_all(&f.root);
    assert_ne!(saved.id, f.pending.meeting_id);
    assert!(audio_exists && in_audio_dir, "part 2's own audio copy is missing");
    assert_ne!(saved.audio, f.joined);
    assert_eq!(
        row,
        (
            30_000,
            saved.audio.to_string_lossy().into_owned(),
            "part two".to_string()
        )
    );
    assert_eq!(turns.len(), 1);
    assert_eq!((turns[0].2, turns[0].3), (0, 30_000));
    assert_eq!(deleted_still_there, 0);
    assert_eq!(meeting_count, 1);
    assert_eq!(
        identity,
        (
            "Standup".to_string(),
            "meet".to_string(),
            "Chrome".to_string(),
            "https://meet.google.com/abc".to_string(),
        )
    );
    assert_eq!(turn_text, "part two");
    assert_eq!(own_audio, part2_audio);
    assert_eq!(live_text, "live part two");
}

#[test]
fn the_meeting_model_stays_loaded_while_another_meeting_needs_it() {
    // Live preview on Whisper, meeting pass on Granite.
    assert_eq!(
        meeting_engine_to_unload(Some(ASREngine::Granite), ASREngine::Whisper, true),
        Some(ASREngine::Granite)
    );
    // Another stopped meeting is queued or processing: keep it.
    assert_eq!(
        meeting_engine_to_unload(Some(ASREngine::Granite), ASREngine::Whisper, false),
        None
    );
    // Dictation uses that engine itself, or no engine was swapped in.
    assert_eq!(
        meeting_engine_to_unload(Some(ASREngine::Granite), ASREngine::Granite, true),
        None
    );
    assert_eq!(meeting_engine_to_unload(None, ASREngine::Whisper, true), None);
}

#[test]
fn a_saved_meetings_capture_is_not_kept_for_its_warnings() {
    // Saved meeting with capture warnings: the meeting owns a copy.
    assert!(!keeps_capture(RecordingKind::Meeting, true, true, false, false));
    // Not saved (no id): the capture stays as the only copy.
    assert!(keeps_capture(RecordingKind::Meeting, true, false, false, false));
    // Dictation rules are unchanged.
    assert!(keeps_capture(RecordingKind::Dictation, true, false, false, false));
    assert!(keeps_capture(RecordingKind::Dictation, false, false, true, false));
    assert!(keeps_capture(RecordingKind::Dictation, false, false, false, true));
    assert!(!keeps_capture(RecordingKind::Dictation, false, false, false, false));
}
