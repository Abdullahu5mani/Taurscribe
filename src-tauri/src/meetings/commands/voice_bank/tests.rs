use super::*;

fn db() -> Connection {
    crate::app::test_support::meetings_db()
}
fn json(v: &[f32]) -> String {
    serde_json::to_string(v).unwrap()
}
fn person(conn: &Connection, id: &str, name: &str, print: &[f32]) {
    conn.execute(
        "INSERT INTO speaker_vault (id, name, created_at, sample_count, last_seen, embedding_json) VALUES (?1, ?2, '2026-10-01', 1, '2026-10-01', ?3)",
        params![id, name, json(print)],
    ).unwrap();
    ensure_voice_bank_schema(conn).unwrap(); // seeds their first voiceprint
}
fn meeting(conn: &Connection, id: i64, title: &str) {
    conn.execute(
        "INSERT INTO meetings (id, session_id, title, platform, app_name, url, created_at, duration_ms, transcript_raw, category) VALUES (?1, ?2, ?3, 'meet', '', '', ?4, 60000, '', 'General')",
        params![id, format!("s{id}"), title, format!("2026-10-0{id}T12:00:00Z")],
    ).unwrap();
}
/// A meeting speaker with a voice file whose voiceprint is `print` (cached,
/// so no speaker model is needed).
fn speaker(conn: &Connection, meeting_id: i64, speaker_id: &str, channel: i64, print: &[f32], text: &str) {
    let clip = format!("/clips/snippet_{meeting_id}_{speaker_id}.wav");
    conn.execute(
        "INSERT INTO meeting_turns (meeting_id, speaker_id, speaker_name, start_ms, end_ms, channel, text, snippet_path) VALUES (?1, ?2, ?3, 0, 4000, ?4, ?5, ?6)",
        params![meeting_id, speaker_id, speaker_id.replace("speaker_remote_", "Speaker "), channel, text, clip],
    ).unwrap();
    let voice = crate::meetings::diarization::voice_sample_path(&clip);
    conn.execute(
        "INSERT OR REPLACE INTO voice_file_prints (path, embedding_json) VALUES (?1, ?2)",
        params![voice.to_string_lossy(), json(print)],
    )
    .unwrap();
}
fn prints_of(conn: &Connection, id: &str) -> usize {
    load_voiceprints(conn).iter().filter(|p| p.speaker_id == id).count()
}

const DANA: [f32; 4] = [1.0, 0.0, 0.0, 0.0];
const DANA_PHONE: [f32; 4] = [0.0, 0.0, 1.0, 0.0];
const SAM: [f32; 4] = [0.0, 1.0, 0.0, 0.0];

#[test]
fn saved_speakers_in_other_meetings_inherit_confirmed_people_without_training_on_predictions() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    person(&conn, "p_sam", "Sam", &SAM);
    for id in [1, 2] {
        meeting(&conn, id, "Call");
        // Speaker numbers are intentionally reversed between meetings.
        speaker(
            &conn,
            id,
            if id == 1 {
                "speaker_remote_1"
            } else {
                "speaker_remote_2"
            },
            1,
            &DANA,
            "Hello",
        );
        speaker(
            &conn,
            id,
            if id == 1 {
                "speaker_remote_2"
            } else {
                "speaker_remote_1"
            },
            1,
            &SAM,
            "Hi",
        );
    }
    assert_eq!(label_known_speakers_in(&conn, None).unwrap(), 4);
    for id in [1, 2] {
        let names: i64 = conn.query_row("SELECT count(*) FROM meeting_turns WHERE meeting_id=?1 AND ((speaker_id='p_dana' AND speaker_name='Dana') OR (speaker_id='p_sam' AND speaker_name='Sam'))", [id], |r| r.get(0)).unwrap();
        assert_eq!(names, 2);
    }
    assert_eq!(prints_of(&conn, "p_dana"), 1);
    assert_eq!(label_known_speakers_in(&conn, None).unwrap(), 0);
    let appearances: i64 = conn
        .query_row("SELECT meeting_count FROM speaker_vault WHERE id='p_dana'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(appearances, 2);
}

#[test]
fn saved_speaker_matching_preserves_manual_names_rejections_and_uncertain_people() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    meeting(&conn, 1, "Call");
    speaker(&conn, 1, "speaker_remote_1", 1, &DANA, "Hello");
    speaker(&conn, 1, "speaker_remote_2", 1, &DANA, "Hello");
    speaker(&conn, 1, "speaker_you", 0, &DANA, "Me");
    conn.execute(
        "UPDATE meeting_turns SET speaker_name='Explicit alias' WHERE speaker_id='speaker_remote_1'",
        [],
    )
    .unwrap();
    reject_voice_sample_in(&conn, "p_dana", 1, "speaker_remote_2").unwrap();
    assert_eq!(label_known_speakers_in(&conn, None).unwrap(), 0);
    // Equally close people are ambiguous even when both exceed the threshold.
    conn.execute("DELETE FROM speaker_rejections", []).unwrap();
    person(&conn, "p_twin", "Other person", &DANA);
    meeting(&conn, 2, "Next call");
    speaker(&conn, 2, "speaker_remote_1", 1, &DANA, "Hello");
    assert_eq!(label_known_speakers_in(&conn, Some(2)).unwrap(), 0);
}

#[test]
fn saved_meetings_are_relabelled_only_at_0_65_or_closer_even_if_new_meetings_match_looser() {
    // cos(angle) to Dana's voiceprint: 0.62 passes the default live
    // threshold (0.60) but not the saved-meeting floor; 0.70 passes both.
    let at = |cos: f32| [cos, (1.0 - cos * cos).sqrt(), 0.0, 0.0];
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    meeting(&conn, 1, "Call");
    speaker(&conn, 1, "speaker_remote_1", 1, &at(0.62), "Close but not close enough");
    meeting(&conn, 2, "Call");
    speaker(&conn, 2, "speaker_remote_1", 1, &at(0.70), "Clearly Dana");
    assert_eq!(label_known_speakers_in(&conn, None).unwrap(), 1);
    let name = |m: i64| -> String {
        conn.query_row("SELECT speaker_name FROM meeting_turns WHERE meeting_id=?1", [m], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert_eq!(name(1), "Speaker 1");
    assert_eq!(name(2), "Dana");
}

#[test]
fn short_or_manual_speakers_in_saved_meetings_are_left_alone() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    meeting(&conn, 1, "Call");
    speaker(&conn, 1, "speaker_remote_1", 1, &DANA, "Hi");
    // Under two seconds of speech is too little to go on.
    conn.execute(
        "UPDATE meeting_turns SET end_ms=1500 WHERE speaker_id='speaker_remote_1'",
        [],
    )
    .unwrap();
    speaker(&conn, 1, "manual_1", 1, &DANA, "Assigned by hand");
    conn.execute(
        "UPDATE meeting_turns SET speaker_name='Speaker 3' WHERE speaker_id='manual_1'",
        [],
    )
    .unwrap();
    assert_eq!(label_known_speakers_in(&conn, None).unwrap(), 0);
}

#[test]
fn people_enrolled_before_the_voice_bank_get_their_voiceprint_as_a_first_sample() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    assert_eq!(prints_of(&conn, "p_dana"), 1);
    ensure_voice_bank_schema(&conn).unwrap();
    assert_eq!(prints_of(&conn, "p_dana"), 1, "seeding happens once");
}

#[test]
fn a_person_matches_by_their_closest_sample_not_a_blurred_average() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    add_voiceprint(&conn, "p_dana", &DANA_PHONE, Some("/clips/phone.wav"), None).unwrap();
    let prints = load_voiceprints(&conn);
    // Her phone voice matches her exactly; the average of laptop + phone would score ~0.71.
    let (id, _, sim) = best_person(&DANA_PHONE, &prints, &[], 0.6).unwrap();
    assert_eq!(id, "p_dana");
    assert!((sim - 1.0).abs() < 1e-5);
    assert!(best_person(&SAM, &prints, &[], 0.6).is_none());
}

#[test]
fn with_many_samples_one_odd_sample_cannot_match_a_stranger_alone() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    for (i, v) in [[0.98, 0.0, 0.2, 0.0], [0.97, 0.0, 0.0, 0.24], [0.96, 0.0, 0.14, 0.24]]
        .iter()
        .enumerate()
    {
        add_voiceprint(&conn, "p_dana", v, Some(&format!("/clips/d{i}.wav")), None).unwrap();
    }
    // A wrongly added sample that is really Sam.
    add_voiceprint(&conn, "p_dana", &SAM, Some("/clips/oops.wav"), None).unwrap();
    let prints = load_voiceprints(&conn);
    assert_eq!(samples_averaged(5), 2);
    assert!(
        best_person(&SAM, &prints, &[], 0.6).is_none(),
        "the odd sample alone scores ~0.5 with two averaged"
    );
    let (id, _, sim) = best_person(&[0.99, 0.05, 0.1, 0.0], &prints, &[], 0.6).unwrap();
    assert_eq!(id, "p_dana");
    assert!(sim > 0.95, "Dana still matches strongly: {sim}");
}

#[test]
fn averaging_grows_with_the_number_of_samples() {
    assert_eq!(
        (
            samples_averaged(1),
            samples_averaged(3),
            samples_averaged(4),
            samples_averaged(7),
            samples_averaged(8),
            samples_averaged(500)
        ),
        (1, 1, 2, 2, 3, 3)
    );
    assert_eq!(
        person_score(vec![0.2, 0.9, 0.5]),
        0.9,
        "few samples: the closest decides"
    );
    assert!((person_score(vec![0.9, 0.1, 0.8, 0.2, 0.0]) - 0.85).abs() < 1e-6);
}

#[test]
fn a_rejected_sound_alike_is_not_labelled_as_the_person() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    let prints = load_voiceprints(&conn);
    let sound_alike = [0.9, 0.3, 0.0, 0.0];
    assert!(best_person(&sound_alike, &prints, &[], 0.6).is_some());
    let rejected = vec![("p_dana".to_string(), vec![0.88, 0.32, 0.0, 0.0])];
    assert!(
        best_person(&sound_alike, &prints, &rejected, 0.6).is_none(),
        "closer to the rejected sample than to Dana"
    );
    assert!(
        best_person(&DANA, &prints, &rejected, 0.6).is_some(),
        "Dana herself still matches"
    );
}

#[test]
fn find_more_samples_lists_unnamed_speakers_closest_first() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    person(&conn, "p_sam", "Sam", &SAM);
    meeting(&conn, 1, "Standup");
    meeting(&conn, 2, "Planning");
    speaker(&conn, 1, "speaker_remote_1", 1, &[0.8, 0.6, 0.0, 0.0], "Morning all"); // 0.80
    speaker(
        &conn,
        2,
        "speaker_remote_2",
        1,
        &[0.95, 0.31, 0.0, 0.0],
        "Budget is fine",
    ); // ~0.95
    speaker(&conn, 2, "speaker_remote_3", 1, &[0.1, 0.99, 0.0, 0.0], "Nope"); // ~0.10, under the floor
    speaker(&conn, 2, "speaker_you", 0, &DANA, "Me"); // the user
    speaker(&conn, 1, "p_sam", 1, &DANA, "Already Sam"); // already a vault person
    let found = find_voice_samples_in(&conn, "p_dana", 10).unwrap();
    let keys: Vec<_> = found.iter().map(|f| (f.meeting_id, f.speaker_id.as_str())).collect();
    assert_eq!(keys, [(2, "speaker_remote_2"), (1, "speaker_remote_1")]);
    assert_eq!(found[0].meeting_title, "Planning");
    assert_eq!(found[0].preview, "Budget is fine");
    assert!(found[0].similarity > found[1].similarity);
    assert_eq!(find_voice_samples_in(&conn, "p_dana", 1).unwrap().len(), 1, "limit");
}

#[test]
fn accepting_two_groups_counts_one_person_and_one_meeting() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    meeting(&conn, 2, "Planning");
    speaker(&conn, 2, "speaker_remote_1", 1, &DANA_PHONE, "First speech");
    speaker(&conn, 2, "speaker_remote_2", 1, &DANA_PHONE, "Second speech");
    accept_voice_sample_in(&conn, "p_dana", 2, "speaker_remote_1").unwrap();
    accept_voice_sample_in(&conn, "p_dana", 2, "speaker_remote_2").unwrap();
    let (speakers, meetings): (i64, i64) = conn
        .query_row(
            "SELECT m.speaker_count,v.meeting_count FROM meetings m,speaker_vault v WHERE m.id=2 AND v.id='p_dana'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((speakers, meetings), (1, 1));
}

#[test]
fn failed_sample_acceptance_rolls_back_labels_samples_and_counts() {
    for trigger in [
        "CREATE TRIGGER reject_sample BEFORE INSERT ON speaker_voiceprints BEGIN SELECT RAISE(ABORT,'blocked'); END;",
        "CREATE TRIGGER reject_count BEFORE UPDATE ON speaker_vault BEGIN SELECT RAISE(ABORT,'blocked'); END;",
    ] {
        let conn = db();
        person(&conn, "p_dana", "Dana", &DANA);
        meeting(&conn, 2, "Planning");
        speaker(&conn, 2, "remote", 1, &DANA_PHONE, "Budget speech");
        let before_prints = prints_of(&conn, "p_dana");
        conn.execute_batch(trigger).unwrap();
        assert!(accept_voice_sample_in(&conn, "p_dana", 2, "remote").is_err());
        let id: String = conn
            .query_row("SELECT speaker_id FROM meeting_turns WHERE meeting_id=2", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(id, "remote");
        assert_eq!(prints_of(&conn, "p_dana"), before_prints);
        let count: i64 = conn
            .query_row("SELECT meeting_count FROM speaker_vault WHERE id='p_dana'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
    }
}

#[test]
fn adding_a_sample_labels_that_speaker_and_keeps_another_voiceprint() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    meeting(&conn, 2, "Planning");
    speaker(
        &conn,
        2,
        "speaker_remote_2",
        1,
        &[0.95, 0.31, 0.0, 0.0],
        "Budget is fine",
    );
    accept_voice_sample_in(&conn, "p_dana", 2, "speaker_remote_2").unwrap();

    let (id, name): (String, String) = conn
        .query_row(
            "SELECT speaker_id, speaker_name FROM meeting_turns WHERE meeting_id = 2",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((id.as_str(), name.as_str()), ("p_dana", "Dana"));
    assert_eq!(prints_of(&conn, "p_dana"), 2);
    let (samples, meetings): (i64, i64) = conn
        .query_row(
            "SELECT sample_count, meeting_count FROM speaker_vault WHERE id = 'p_dana'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((samples, meetings), (2, 1));
    assert!(
        find_voice_samples_in(&conn, "p_dana", 10).unwrap().is_empty(),
        "no longer a suggestion"
    );
    assert!(accept_voice_sample_in(&conn, "p_dana", 2, "speaker_remote_2")
        .unwrap_err()
        .contains("no longer in the meeting"));
    assert!(accept_voice_sample_in(&conn, "p_gone", 2, "speaker_remote_9")
        .unwrap_err()
        .contains("no longer in the Speaker Vault"));
}

#[test]
fn not_them_is_remembered() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    meeting(&conn, 1, "Standup");
    speaker(&conn, 1, "speaker_remote_1", 1, &[0.8, 0.6, 0.0, 0.0], "Morning all");
    assert_eq!(find_voice_samples_in(&conn, "p_dana", 10).unwrap().len(), 1);
    reject_voice_sample_in(&conn, "p_dana", 1, "speaker_remote_1").unwrap();
    assert!(find_voice_samples_in(&conn, "p_dana", 10).unwrap().is_empty());
    assert!(
        suggest_speaker_names_in(&conn, 1).unwrap().is_empty(),
        "not asked again after the meeting either"
    );
    assert_eq!(
        load_rejections(&conn).len(),
        1,
        "kept with its voiceprint for later matching"
    );
}

#[test]
fn after_a_meeting_each_person_is_asked_about_one_close_speaker() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    person(&conn, "p_sam", "Sam", &SAM);
    meeting(&conn, 3, "Review");
    speaker(&conn, 3, "speaker_remote_1", 1, &[0.7, 0.71, 0.0, 0.0], "a"); // ~0.70 Dana, ~0.71 Sam
    speaker(&conn, 3, "speaker_remote_2", 1, &[0.9, 0.0, 0.43, 0.0], "b"); // ~0.90 Dana
    speaker(&conn, 3, "speaker_remote_3", 1, &[0.0, 0.0, 0.0, 1.0], "c"); // nobody
    let asks = suggest_speaker_names_in(&conn, 3).unwrap();
    let pairs: Vec<_> = asks
        .iter()
        .map(|a| (a.speaker_id.as_str(), a.person_name.as_str()))
        .collect();
    assert_eq!(pairs, [("speaker_remote_2", "Dana"), ("speaker_remote_1", "Sam")]);
}

#[test]
fn samples_can_be_removed_but_never_the_last_one() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    add_voiceprint(&conn, "p_dana", &DANA_PHONE, Some("/clips/phone.wav"), Some(4)).unwrap();
    let list = list_voiceprints_in(&conn, "p_dana").unwrap();
    assert_eq!(list.len(), 2);
    let phone = list.iter().find(|v| v.meeting_id == Some(4)).unwrap().id;
    delete_voiceprint_in(&conn, "p_dana", phone).unwrap();
    let avg: String = conn
        .query_row(
            "SELECT embedding_json FROM speaker_vault WHERE id = 'p_dana'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        cosine_similarity(&parse(&avg).unwrap(), &DANA) > 0.999,
        "overall voiceprint recomputed"
    );
    let last = list_voiceprints_in(&conn, "p_dana").unwrap()[0].id;
    assert!(delete_voiceprint_in(&conn, "p_dana", last)
        .unwrap_err()
        .contains("only voice sample"));
}

#[test]
fn forgetting_a_person_removes_their_samples_and_answers() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    meeting(&conn, 1, "Standup");
    speaker(&conn, 1, "speaker_remote_1", 1, &SAM, "x");
    reject_voice_sample_in(&conn, "p_dana", 1, "speaker_remote_1").unwrap();
    forget_person_in(&conn, "p_dana");
    assert_eq!(prints_of(&conn, "p_dana"), 0);
    assert!(load_rejections(&conn).is_empty());
}

fn person_row(conn: &Connection, id: &str) -> (String, i64, i64, String, String) {
    conn.query_row(
        "SELECT name, sample_count, meeting_count, last_seen, embedding_json FROM speaker_vault WHERE id=?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    )
    .unwrap()
}

#[test]
fn ipc_lock_accept_updates_that_person_reject_does_not() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    person(&conn, "p_sam", "Sam", &SAM);
    meeting(&conn, 1, "Planning");
    speaker(&conn, 1, "speaker_remote_1", 1, &DANA_PHONE, "Budget is fine");
    speaker(&conn, 1, "speaker_remote_2", 1, &SAM, "Different person");
    let dana_before = person_row(&conn, "p_dana");
    let sam_before = person_row(&conn, "p_sam");

    reject_voice_sample_in(&conn, "p_dana", 1, "speaker_remote_1").unwrap();
    assert_eq!(person_row(&conn, "p_dana"), dana_before);
    assert_eq!(person_row(&conn, "p_sam"), sam_before);
    let speakers: Vec<(String, String)> = conn
        .prepare("SELECT speaker_id, speaker_name FROM meeting_turns WHERE meeting_id=1 ORDER BY speaker_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        speakers,
        vec![
            ("speaker_remote_1".into(), "Speaker 1".into()),
            ("speaker_remote_2".into(), "Speaker 2".into()),
        ]
    );
    let rejections: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM speaker_rejections WHERE person_id='p_dana'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rejections, 1);

    accept_voice_sample_in(&conn, "p_dana", 1, "speaker_remote_1").unwrap();
    let dana_after = person_row(&conn, "p_dana");
    assert_eq!(dana_after.0, "Dana");
    assert_eq!(dana_after.1, dana_before.1 + 1);
    assert_eq!(dana_after.2, dana_before.2 + 1);
    assert_ne!(dana_after.3, dana_before.3);
    assert_eq!(person_row(&conn, "p_sam"), sam_before);
    let labelled: (String, String) = conn
        .query_row(
            "SELECT speaker_id, speaker_name FROM meeting_turns WHERE meeting_id=1 AND text='Budget is fine'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((labelled.0.as_str(), labelled.1.as_str()), ("p_dana", "Dana"));
    let other: String = conn
        .query_row(
            "SELECT speaker_id FROM meeting_turns WHERE meeting_id=1 AND text='Different person'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(other, "speaker_remote_2");
}

#[test]
fn without_the_speaker_model_no_voiceprint_is_made_or_cached() {
    let conn = db();
    let dir = std::env::temp_dir().join(format!("taurscribe-voice-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("speaker.wav");
    std::fs::write(&file, b"audio").unwrap();
    let cached = |conn: &Connection| -> i64 {
        conn.query_row("SELECT COUNT(*) FROM voice_file_prints", [], |r| r.get(0))
            .unwrap()
    };
    let mut computed = false;
    let print = voice_file_print_with(
        &conn,
        &file,
        || false,
        |_| {
            computed = true;
            Some(vec![1.0, 0.0])
        },
    );
    assert!(print.is_none() && !computed, "a fallback print was made");
    assert_eq!(cached(&conn), 0);
    // Installed later: the real print is made and kept.
    let print = voice_file_print_with(&conn, &file, || true, |_| Some(vec![0.6, 0.8]));
    assert_eq!(print, Some(vec![0.6, 0.8]));
    assert_eq!(cached(&conn), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn two_callers_kept_apart_are_never_both_given_one_person() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    let near = [0.7, 0.714, 0.0, 0.0];
    let id_of = |meeting: i64, text: &str| -> String {
        conn.query_row(
            "SELECT speaker_id FROM meeting_turns WHERE meeting_id=?1 AND text=?2",
            params![meeting, text],
            |r| r.get(0),
        )
        .unwrap()
    };
    // Dana is in the meeting already: the other voice is someone else.
    meeting(&conn, 1, "Call");
    speaker(&conn, 1, "p_dana", 1, &DANA, "I'm Dana");
    speaker(&conn, 1, "speaker_remote_2", 1, &near, "I'm not");
    assert_eq!(label_known_speakers_in(&conn, Some(1)).unwrap(), 0);
    assert_eq!(id_of(1, "I'm not"), "speaker_remote_2");
    // Two unnamed voices both sound like her: only the closest one is.
    meeting(&conn, 2, "Next call");
    speaker(&conn, 2, "speaker_remote_1", 1, &near, "Close");
    speaker(&conn, 2, "speaker_remote_2", 1, &DANA, "Closest");
    assert_eq!(label_known_speakers_in(&conn, Some(2)).unwrap(), 1);
    assert_eq!(id_of(2, "Closest"), "p_dana");
    assert_eq!(id_of(2, "Close"), "speaker_remote_1");
}

#[test]
fn an_old_suggestion_does_not_overwrite_a_name_given_since() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    meeting(&conn, 1, "Call");
    speaker(&conn, 1, "speaker_remote_2", 1, &[0.8, 0.6, 0.0, 0.0], "Morning.");
    // Named "for this meeting only" while the "Is this Dana?" card was up.
    crate::meetings::commands::meetings::rename_speaker_internal(&conn, 1, "speaker_remote_2", "Bob", false).unwrap();
    assert!(suggest_speaker_names_in(&conn, 1).unwrap().is_empty());
    assert!(find_voice_samples_in(&conn, "p_dana", 10).unwrap().is_empty());
    let answered = accept_voice_sample_in(&conn, "p_dana", 1, "speaker_remote_2");
    assert!(answered.unwrap_err().contains("already named Bob"));
    let name: String = conn
        .query_row("SELECT speaker_name FROM meeting_turns WHERE meeting_id=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!((name.as_str(), prints_of(&conn, "p_dana")), ("Bob", 1));
}

#[test]
fn a_speaker_already_called_by_the_persons_name_can_still_be_added() {
    let conn = db();
    person(&conn, "p_dana", "Dana", &DANA);
    meeting(&conn, 1, "Call");
    speaker(&conn, 1, "speaker_remote_2", 1, &[0.8, 0.6, 0.0, 0.0], "Morning.");
    conn.execute("UPDATE meeting_turns SET speaker_name='dana'", [])
        .unwrap();
    assert_eq!(find_voice_samples_in(&conn, "p_dana", 10).unwrap().len(), 1);
    assert_eq!(suggest_speaker_names_in(&conn, 1).unwrap().len(), 1);
    accept_voice_sample_in(&conn, "p_dana", 1, "speaker_remote_2").unwrap();
    assert_eq!(prints_of(&conn, "p_dana"), 2);
}
