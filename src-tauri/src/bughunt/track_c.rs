#![allow(unused_imports, dead_code)]

use crate::app::lock::Recover as _;
use crate::app::test_profile::app_db_lock;
use crate::audio::audio_decode::{
    decode_audio_interleaved_strict, decode_audio_mono_stream_strict, write_audio_excerpt,
};
use crate::library::backup::{apply_pending_restore, inspect as backup_inspect, restore as backup_restore, Manifest};
use crate::library::db::open_app_db;
use crate::library::storage::{app_data_root, resolve_dir, Area};
use crate::meetings::commands::meeting_transcript_import::{preview_meeting_transcript, read_transcript_file};
use crate::meetings::commands::meetings::{merge_speakers_internal, open_connection, undo_merge_internal};
use crate::meetings::recording_import::inspect as recording_inspect;
use crate::meetings::transcript_import::parse_transcript;
use crate::speech::gguf_asr::gguf_in;
use rusqlite::Connection;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Unique temporary directory under `std::env::temp_dir()` cleaned up on drop.
struct TempDir {
    path: PathBuf,
    #[cfg(unix)]
    restore_mode: Vec<PathBuf>,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("taurscribe-bughunt-c-{tag}-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self {
            path,
            #[cfg(unix)]
            restore_mode: Vec::new(),
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(unix)]
    fn make_readonly_dir(&mut self, dir: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).expect("chmod 0555");
        self.restore_mode.push(dir.to_path_buf());
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in &self.restore_mode {
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
            }
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Removes a file on drop (used to ensure `app_data_root()/restore-journal.json` is cleaned up).
struct RemoveFileGuard(PathBuf);
impl Drop for RemoveFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn reset_live_tables(conn: &Connection) {
    for sql in [
        "DELETE FROM meeting_word_timings",
        "DELETE FROM meeting_turns",
        "DELETE FROM meeting_tags",
        "DELETE FROM meeting_bookmarks",
        "DELETE FROM meeting_speaker_merges",
        "DELETE FROM meetings",
        "DELETE FROM speaker_voiceprints",
        "DELETE FROM speaker_rejections",
        "DELETE FROM speaker_vault",
        "DELETE FROM voice_file_prints",
        "DELETE FROM transcriptions",
        "DELETE FROM meeting_sync_state",
        "DELETE FROM dictation_sync_state",
    ] {
        let _ = conn.execute(sql, []);
    }
}

fn write_wav_16k_mono(path: &Path, num_samples: usize) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).expect("create wav");
    for i in 0..num_samples {
        let sample = ((i as f32 * 0.05).sin() * 8_000.0) as i16;
        writer.write_sample(sample).expect("write wav sample");
    }
    writer.finalize().expect("finalize wav");
}

fn pack_backup_zip(zip_path: &Path, manifest: &Manifest, src_db: &Path) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(zip_path).expect("create zip"));
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("manifest.json", opts).expect("start manifest");
    zip.write_all(&serde_json::to_vec_pretty(manifest).expect("serialize manifest"))
        .expect("write manifest");
    zip.start_file("data/transcript_history.db", opts).expect("start db");
    zip.write_all(&std::fs::read(src_db).expect("read src db"))
        .expect("write db");
    zip.finish().expect("finish zip").sync_all().expect("sync zip");
}

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = ((8 + payload.len()) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn build_minimal_m4a(mdhd_timescale: u32, mdhd_duration: u64) -> Vec<u8> {
    let identity_matrix: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
    let mut matrix_bytes = Vec::with_capacity(36);
    for v in identity_matrix {
        matrix_bytes.extend_from_slice(&v.to_be_bytes());
    }

    let mut ftyp = Vec::new();
    ftyp.extend_from_slice(b"M4A ");
    ftyp.extend_from_slice(&0u32.to_be_bytes());
    ftyp.extend_from_slice(b"M4A mp42isom");

    let mut mvhd = Vec::new();
    mvhd.extend_from_slice(&[0u8; 4]); // version 0 + flags
    mvhd.extend_from_slice(&0u32.to_be_bytes()); // creation
    mvhd.extend_from_slice(&0u32.to_be_bytes()); // modification
    mvhd.extend_from_slice(&1000u32.to_be_bytes()); // timescale
    mvhd.extend_from_slice(&1000u32.to_be_bytes()); // duration
    mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate
    mvhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume
    mvhd.extend_from_slice(&[0u8; 10]); // reserved
    mvhd.extend_from_slice(&matrix_bytes);
    mvhd.extend_from_slice(&[0u8; 24]); // pre_defined
    mvhd.extend_from_slice(&2u32.to_be_bytes()); // next_track_id

    let mut tkhd = Vec::new();
    tkhd.extend_from_slice(&[0, 0, 0, 3]); // version 0, flags=3
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // creation
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // modification
    tkhd.extend_from_slice(&1u32.to_be_bytes()); // track_id
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // reserved
    tkhd.extend_from_slice(&1000u32.to_be_bytes()); // duration
    tkhd.extend_from_slice(&[0u8; 8]); // reserved
    tkhd.extend_from_slice(&0u16.to_be_bytes()); // layer
    tkhd.extend_from_slice(&0u16.to_be_bytes()); // alt_group
    tkhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume
    tkhd.extend_from_slice(&0u16.to_be_bytes()); // reserved
    tkhd.extend_from_slice(&matrix_bytes);
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // width
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // height

    // mdhd version 1 (64-bit duration)
    let mut mdhd = Vec::new();
    mdhd.extend_from_slice(&[1, 0, 0, 0]); // version 1, flags 0
    mdhd.extend_from_slice(&0u64.to_be_bytes()); // creation
    mdhd.extend_from_slice(&0u64.to_be_bytes()); // modification
    mdhd.extend_from_slice(&mdhd_timescale.to_be_bytes());
    mdhd.extend_from_slice(&mdhd_duration.to_be_bytes());
    mdhd.extend_from_slice(&0x55C4u16.to_be_bytes()); // language
    mdhd.extend_from_slice(&0u16.to_be_bytes()); // pre_defined

    let mut hdlr = Vec::new();
    hdlr.extend_from_slice(&[0u8; 8]); // v/f + pre_defined
    hdlr.extend_from_slice(b"soun");
    hdlr.extend_from_slice(&[0u8; 12]); // reserved
    hdlr.push(0); // name NUL

    let smhd = [0u8; 8];

    // AudioSampleEntry 'sowt' (16-bit signed LE PCM)
    let mut sowt = Vec::new();
    sowt.extend_from_slice(&[0u8; 6]); // reserved
    sowt.extend_from_slice(&1u16.to_be_bytes()); // data_ref_index
    sowt.extend_from_slice(&[0u8; 8]); // version/revision/vendor
    sowt.extend_from_slice(&1u16.to_be_bytes()); // channels
    sowt.extend_from_slice(&16u16.to_be_bytes()); // sample_size
    sowt.extend_from_slice(&[0u8; 4]); // compression_id + packet_size
    sowt.extend_from_slice(&(16_000u32 << 16).to_be_bytes()); // sample_rate 16.16 fixed

    let mut stsd = Vec::new();
    stsd.extend_from_slice(&[0u8; 4]); // v/f
    stsd.extend_from_slice(&1u32.to_be_bytes()); // entry_count
    stsd.extend_from_slice(&mp4_box(b"sowt", &sowt));

    let empty_table = [0u8; 8];
    let stsz = [0u8; 12];

    let mut stbl = Vec::new();
    stbl.extend_from_slice(&mp4_box(b"stsd", &stsd));
    stbl.extend_from_slice(&mp4_box(b"stts", &empty_table));
    stbl.extend_from_slice(&mp4_box(b"stsc", &empty_table));
    stbl.extend_from_slice(&mp4_box(b"stsz", &stsz));
    stbl.extend_from_slice(&mp4_box(b"stco", &empty_table));

    let mut url_box = Vec::new();
    url_box.extend_from_slice(&[0, 0, 0, 1]); // flags = 1 (self-contained)
    let mut dref = Vec::new();
    dref.extend_from_slice(&[0u8; 4]); // v/f
    dref.extend_from_slice(&1u32.to_be_bytes()); // entry_count
    dref.extend_from_slice(&mp4_box(b"url ", &url_box));
    let dinf = mp4_box(b"dinf", &mp4_box(b"dref", &dref));

    let mut minf = Vec::new();
    minf.extend_from_slice(&mp4_box(b"smhd", &smhd));
    minf.extend_from_slice(&dinf);
    minf.extend_from_slice(&mp4_box(b"stbl", &stbl));

    let mut mdia = Vec::new();
    mdia.extend_from_slice(&mp4_box(b"mdhd", &mdhd));
    mdia.extend_from_slice(&mp4_box(b"hdlr", &hdlr));
    mdia.extend_from_slice(&mp4_box(b"minf", &minf));

    let mut trak = Vec::new();
    trak.extend_from_slice(&mp4_box(b"tkhd", &tkhd));
    trak.extend_from_slice(&mp4_box(b"mdia", &mdia));

    let mut moov = Vec::new();
    moov.extend_from_slice(&mp4_box(b"mvhd", &mvhd));
    moov.extend_from_slice(&mp4_box(b"trak", &trak));

    let mut out = Vec::new();
    out.extend_from_slice(&mp4_box(b"ftyp", &ftyp));
    out.extend_from_slice(&mp4_box(b"moov", &moov));
    out.extend_from_slice(&mp4_box(b"mdat", &[]));
    out
}

/// Patches the 64-bit uncompressed size in the ZIP64 extra field (tag 0x0001)
/// of both the Local File Header and Central Directory Header for `entry_name`.
fn patch_zip64_uncompressed_size(buf: &mut [u8], entry_name: &str, fake_size: u64) -> usize {
    let name_bytes = entry_name.as_bytes();
    let mut patched = 0usize;
    let mut i = 0usize;
    while i + 30 <= buf.len() {
        if &buf[i..i + 4] == b"PK\x03\x04" {
            let fname_len = u16::from_le_bytes([buf[i + 26], buf[i + 27]]) as usize;
            let extra_len = u16::from_le_bytes([buf[i + 28], buf[i + 29]]) as usize;
            let fname_start = i + 30;
            let extra_start = fname_start + fname_len;
            if extra_start + extra_len <= buf.len() && &buf[fname_start..extra_start] == name_bytes {
                let mut e = extra_start;
                while e + 4 <= extra_start + extra_len {
                    let tag = u16::from_le_bytes([buf[e], buf[e + 1]]);
                    let flen = u16::from_le_bytes([buf[e + 2], buf[e + 3]]) as usize;
                    if tag == 0x0001 && flen >= 8 && e + 4 + 8 <= extra_start + extra_len {
                        buf[i + 22..i + 26].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                        buf[e + 4..e + 12].copy_from_slice(&fake_size.to_le_bytes());
                        patched += 1;
                    }
                    e += 4 + flen;
                }
            }
        } else if i + 46 <= buf.len() && &buf[i..i + 4] == b"PK\x01\x02" {
            let fname_len = u16::from_le_bytes([buf[i + 28], buf[i + 29]]) as usize;
            let extra_len = u16::from_le_bytes([buf[i + 30], buf[i + 31]]) as usize;
            let fname_start = i + 46;
            let extra_start = fname_start + fname_len;
            if extra_start + extra_len <= buf.len() && &buf[fname_start..extra_start] == name_bytes {
                let mut e = extra_start;
                while e + 4 <= extra_start + extra_len {
                    let tag = u16::from_le_bytes([buf[e], buf[e + 1]]);
                    let flen = u16::from_le_bytes([buf[e + 2], buf[e + 3]]) as usize;
                    if tag == 0x0001 && flen >= 8 && e + 4 + 8 <= extra_start + extra_len {
                        buf[i + 24..i + 28].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                        buf[e + 4..e + 12].copy_from_slice(&fake_size.to_le_bytes());
                        patched += 1;
                    }
                    e += 4 + flen;
                }
            }
        }
        i += 1;
    }
    patched
}

// ============================================================================
// ASSIGNED P1 FINDINGS
// ============================================================================

/// C-01 (P1): `transcript_import::parse_time` panics on UTF-8 char boundary when
/// Unicode decimal digits match `\d` in `TIME`.
#[test]
fn c01_parse_time_handles_unicode_digits_without_panic() {
    for input in [
        "00:00:01.\u{0661}\u{0662} --> 00:00:02.000\nHello\n",
        "00:00:01.\u{FF11} --> 00:00:02.000\nHello\n",
        "[00:00:01.\u{0661}\u{0662}] Alice: Hi\n[00:00:02.000] Bob: Hello\n",
    ] {
        let _ = parse_transcript(input);
    }
}

/// C-02 (P1): `backup::inspect` must reject oversized `manifest.json` entries
/// (Deflate bomb / RAM OOM) without unbounded allocation. Uses a modest 3 MiB
/// padded manifest (compresses to ~3 KiB) to prove rejection without OOMing.
#[test]
fn c02_backup_inspect_rejects_oversized_manifest() {
    let dir = TempDir::new("c02");
    let zip_path = dir.path().join("oversized-manifest.taurscribe");

    let manifest_json = serde_json::to_string(&Manifest {
        format: 1,
        ..Default::default()
    })
    .unwrap();
    // 3 MiB of leading spaces + valid Manifest JSON (well above any 1 MiB limit, ~3 KiB deflated).
    let mut padded = " ".repeat(3 * 1024 * 1024);
    padded.push_str(&manifest_json);

    let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("manifest.json", opts).unwrap();
    zip.write_all(padded.as_bytes()).unwrap();
    zip.start_file("data/transcript_history.db", opts).unwrap();
    zip.write_all(b"placeholder").unwrap();
    zip.finish().unwrap().sync_all().unwrap();

    let res = backup_inspect(&zip_path);
    assert!(
        res.is_err(),
        "backup::inspect must reject a 3 MiB manifest.json instead of allocating unboundedly (got Ok: {res:?})"
    );
}

/// C-03 Path A (P1): After `finish_restore_with` rolls back a failed `staged_db -> live_db`
/// rename, `restore-journal.json` must be cleared so the next startup does NOT replay the
/// failed backup over newly recorded data.
#[cfg(unix)]
#[test]
fn c03_replace_restore_rollback_clears_stale_journal() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = app_db_lock().lock_or_recover();
    let mut dir = TempDir::new("c03a");
    let live_dir = dir.path().join("live");
    let pending = dir.path().join("pending_ro");
    let aside = dir.path().join("aside");
    std::fs::create_dir_all(&live_dir).unwrap();
    std::fs::create_dir_all(&pending).unwrap();

    let live_db = live_dir.join("transcript_history.db");
    let staged_db = pending.join("transcript_history.db");
    std::fs::write(&live_db, b"original db").unwrap();
    std::fs::write(&staged_db, b"stale failed backup").unwrap();

    // Make pending dir read-only so moving live_db -> aside and rolling back aside -> live_db
    // both succeed, while moving staged_db -> live_db fails with EACCES.
    dir.make_readonly_dir(&pending);

    let app_root = app_data_root().unwrap();
    std::fs::create_dir_all(&app_root).unwrap();
    let journal_path = app_root.join("restore-journal.json");
    let _clean_journal = RemoveFileGuard(journal_path.clone());

    let journal_json = serde_json::json!({
        "aside": aside,
        "live_db": live_db,
        "staged_db": staged_db,
        "live_settings": null,
        "staged_settings": null,
        "staged_recordings": null,
        "recordings": "",
        "pending": pending,
    });
    std::fs::write(&journal_path, serde_json::to_vec(&journal_json).unwrap()).unwrap();

    // Startup 1: swap fails, rollback restores original db.
    apply_pending_restore();
    assert_eq!(
        std::fs::read(&live_db).unwrap(),
        b"original db",
        "rollback must restore original live_db"
    );

    // Transient permission issue clears; user records new meetings in live_db.
    std::fs::set_permissions(&pending, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(&live_db, b"brand new meetings after rollback").unwrap();

    // Startup 2: stale failed restore must NOT replay over the newer live_db.
    apply_pending_restore();
    assert!(
        !journal_path.exists(),
        "restore-journal.json must be cleared after a successful rollback"
    );
    assert_eq!(
        std::fs::read(&live_db).unwrap(),
        b"brand new meetings after rollback",
        "stale failed backup must never overwrite newer live_db on next launch"
    );
}

/// C-03 Path B (P1): If moving `-wal` to `aside/` fails after `live_db` was already
/// moved to `aside/`, `live_db` must be rolled back instead of booting with a blank DB.
#[test]
fn c03_replace_restore_rolls_back_db_when_sidecar_move_fails() {
    let _guard = app_db_lock().lock_or_recover();
    let dir = TempDir::new("c03b");
    let live_dir = dir.path().join("live");
    let pending = dir.path().join("pending");
    let aside = dir.path().join("aside");
    std::fs::create_dir_all(&live_dir).unwrap();
    std::fs::create_dir_all(&pending).unwrap();
    // Place a non-empty directory at aside/transcript_history.db-wal so renaming
    // live_db -> aside/transcript_history.db succeeds, then renaming the -wal file fails.
    std::fs::create_dir_all(aside.join("transcript_history.db-wal")).unwrap();
    std::fs::write(aside.join("transcript_history.db-wal").join("blocker"), b"x").unwrap();

    let live_db = live_dir.join("transcript_history.db");
    let live_wal = live_dir.join("transcript_history.db-wal");
    let staged_db = pending.join("transcript_history.db");
    std::fs::write(&live_db, b"original db").unwrap();
    std::fs::write(&live_wal, b"original wal").unwrap();
    std::fs::write(&staged_db, b"staged db").unwrap();

    let app_root = app_data_root().unwrap();
    std::fs::create_dir_all(&app_root).unwrap();
    let journal_path = app_root.join("restore-journal.json");
    let _clean_journal = RemoveFileGuard(journal_path.clone());

    let journal_json = serde_json::json!({
        "aside": aside,
        "live_db": live_db,
        "staged_db": staged_db,
        "live_settings": null,
        "staged_settings": null,
        "staged_recordings": null,
        "recordings": "",
        "pending": pending,
    });
    std::fs::write(&journal_path, serde_json::to_vec(&journal_json).unwrap()).unwrap();

    apply_pending_restore();

    assert!(
        live_db.is_file(),
        "live_db must be rolled back from aside/ when moving -wal sidecar fails"
    );
    assert_eq!(std::fs::read(&live_db).unwrap(), b"original db");
}

/// C-04 (P1): `backup_merge::merge` must remap `turn_id` values inside
/// `meeting_speaker_merges.turns_json` so undoing a speaker merge reverts the
/// exact merged turn and never corrupts a different turn whose new ID collides.
#[test]
fn c04_backup_merge_remaps_speaker_merge_turn_ids_for_undo() {
    let _guard = app_db_lock().lock_or_recover();
    let dir = TempDir::new("c04");

    // Seed destination DB with 2 existing turns (IDs 1, 2) so imported turns get IDs 3, 4, 5.
    let dst = open_connection().unwrap();
    reset_live_tables(&dst);
    dst.execute(
        "INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category)
         VALUES('dst-offset','Existing','zoom','Zoom','','2026-11-01T10:00:00Z',60000,'existing','work')",
        [],
    )
    .unwrap();
    let existing_id = dst.last_insert_rowid();
    for (idx, txt) in [(0i64, "dst turn 1"), (1000, "dst turn 2")] {
        dst.execute(
            "INSERT INTO meeting_turns(meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text)
             VALUES(?1,'spk_x','Other',?2,?3,1,?4)",
            rusqlite::params![existing_id, idx, idx + 500, txt],
        )
        .unwrap();
    }
    drop(dst);

    // Build source backup DB with turns 1 (Carol), 2 (Bob), 3 (Alice), then merge Alice -> Bob.
    // `turns_json` records turn_id = 3. After merging into dst, turn ID 3 belongs to Carol,
    // while Alice's turn gets ID 5!
    let src_path = dir.path().join("src.db");
    let src = open_app_db(&src_path).unwrap();
    src.execute(
        "INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category)
         VALUES('src-merged','Backup meeting','zoom','Zoom','','2026-11-20T10:00:00Z',60000,'hi','work')",
        [],
    )
    .unwrap();
    let src_m = src.last_insert_rowid();
    for (sid, name, start, txt) in [
        ("spk_c", "Carol", 0i64, "carol line"),
        ("spk_b", "Bob", 1000, "bob line"),
        ("spk_a", "Alice", 2000, "alice line"),
    ] {
        src.execute(
            "INSERT INTO meeting_turns(meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text)
             VALUES(?1,?2,?3,?4,?5,1,?6)",
            rusqlite::params![src_m, sid, name, start, start + 500, txt],
        )
        .unwrap();
    }
    merge_speakers_internal(&src, src_m, "spk_a", "spk_b").unwrap();

    let packed = dir.path().join("packed.db");
    src.execute("VACUUM INTO ?1", [packed.to_string_lossy()]).unwrap();
    drop(src);

    let zip_path = dir.path().join("c04.taurscribe");
    pack_backup_zip(
        &zip_path,
        &Manifest {
            format: 1,
            recordings_dir: "/old/meetings".into(),
            ..Default::default()
        },
        &packed,
    );

    let report = backup_restore(&zip_path, false, &|_, _| {}).unwrap();
    assert_eq!(report.meetings_added, 1);
    let new_m = report.meeting_ids[0];

    let dst = open_connection().unwrap();
    let merge_id: i64 = dst
        .query_row(
            "SELECT id FROM meeting_speaker_merges WHERE meeting_id = ?1",
            [new_m],
            |r| r.get(0),
        )
        .unwrap();

    undo_merge_internal(&dst, new_m, merge_id).unwrap();

    let alice_turn: (String, String) = dst
        .query_row(
            "SELECT speaker_id, speaker_name FROM meeting_turns WHERE meeting_id = ?1 AND text = 'alice line'",
            [new_m],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let carol_turn: (String, String) = dst
        .query_row(
            "SELECT speaker_id, speaker_name FROM meeting_turns WHERE meeting_id = ?1 AND text = 'carol line'",
            [new_m],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();

    reset_live_tables(&dst);
    assert_eq!(
        alice_turn,
        ("spk_a".into(), "Alice".into()),
        "undoing speaker merge on restored meeting must revert Alice's turn"
    );
    assert_eq!(
        carol_turn,
        ("spk_c".into(), "Carol".into()),
        "undoing speaker merge must not corrupt an unrelated turn whose new ID collided with the old turn_id"
    );
}

/// C-05 (P1): `downloader::verify::update_store_at` must write `verified.json`
/// atomically (`write_atomic`) instead of non-atomic `std::fs::write` so concurrent
/// `read_store` polls cannot observe truncated JSON and wipe CoreML receipts.
/// (Structural check because `verify` is private to `downloader.rs`.)
#[test]
fn c05_verified_store_uses_atomic_write() {
    let src = include_str!("../speech/commands/downloader/verify.rs");
    let start = src
        .find("fn update_store_at(")
        .expect("update_store_at function must exist");
    let end = src[start..].find("\n}").expect("end of update_store_at") + start;
    let body = &src[start..end];
    assert!(
        body.contains("write_atomic") && !body.contains("std::fs::write("),
        "update_store_at must use crate::storage::write_atomic instead of truncate-in-place std::fs::write:\n{body}"
    );
}

/// C-10 (P1): `gguf_asr::gguf_in` must ignore macOS AppleDouble `._*.gguf` metadata
/// files and `.gguf` directories so installed Granite/Cohere models on external drives
/// are not hidden.
#[test]
fn c10_gguf_in_ignores_appledouble_dotfiles_and_directories() {
    let dir = TempDir::new("c10");
    let model = dir.path().join("cohere-transcribe-2.0-nano-Q8_0.gguf");
    std::fs::write(&model, b"real gguf weights").unwrap();
    std::fs::write(
        dir.path().join("._cohere-transcribe-2.0-nano-Q8_0.gguf"),
        b"appledouble",
    )
    .unwrap();
    std::fs::create_dir(dir.path().join("folder.gguf")).unwrap();

    assert_eq!(
        gguf_in(dir.path()),
        Some(model),
        "gguf_in must ignore ._*.gguf AppleDouble files and directories"
    );
}

// ============================================================================
// ASSIGNED P2 FINDINGS
// ============================================================================

/// C-06 (P2): `recording_import::inspect` must not panic on `u64` overflow in
/// `time.seconds * 1000` (or `denom == 0` in `TimeBase::calc_time`) on crafted headers.
#[test]
fn c06_recording_import_inspect_handles_extreme_n_frames_and_zero_timebase() {
    let dir = TempDir::new("c06");

    // 1. Crafted M4A with mdhd v1 timescale = 1 and duration = 0x0100_0000_0000_0000:
    //    base.calc_time(frames) returns seconds = 72_057_594_037_927_936, so
    //    `time.seconds * 1000` overflows u64 (panics in debug, wraps in release).
    let extreme_path = dir.path().join("extreme.m4a");
    std::fs::write(&extreme_path, build_minimal_m4a(1, 0x0100_0000_0000_0000)).unwrap();
    let res = recording_inspect(&extreme_path);
    if let Ok(source) = res {
        assert!(
            source.duration_ms >= 1_000_000_000_000,
            "duration_ms must saturate or error rather than wrap: {}",
            source.duration_ms
        );
    }

    // 2. Crafted M4A with mdhd timescale = 0 (zero-denom TimeBase): must not panic.
    let zero_tb_path = dir.path().join("zero_tb.m4a");
    std::fs::write(&zero_tb_path, build_minimal_m4a(0, 1000)).unwrap();
    let _ = recording_inspect(&zero_tb_path);
}

/// C-07 (P2): `audio_decode::decode_audio_interleaved_strict` must reject an MP3
/// whose frames switch channel count mid-stream (mono -> stereo).
#[test]
fn c07_audio_decode_rejects_midstream_channel_change() {
    let dir = TempDir::new("c07");

    // MPEG-1 Layer III, 128 kbps, 44100 Hz, no CRC, no padding -> 417 bytes per frame.
    let mut mono_frame = vec![0u8; 417];
    mono_frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0xC0]); // mode = 3 (mono)

    let mut stereo_frame = vec![0u8; 417];
    stereo_frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]); // mode = 0 (stereo)

    // Sanity-check that our synthetic mono and stereo frames are valid MP3 frames
    // that Symphonia probes and decodes cleanly on their own.
    let mono_path = dir.path().join("mono_only.mp3");
    let mut mono_only = Vec::with_capacity(417 * 8);
    for _ in 0..8 {
        mono_only.extend_from_slice(&mono_frame);
    }
    std::fs::write(&mono_path, &mono_only).unwrap();
    let (mono_samples, mono_sr, mono_ch) =
        decode_audio_interleaved_strict(&mono_path).expect("synthetic mono MP3 must decode cleanly");
    assert_eq!((mono_sr, mono_ch), (44_100, 1));
    assert!(
        mono_samples.len() >= 1152 * 4,
        "mono decoded {} samples",
        mono_samples.len()
    );

    let stereo_path = dir.path().join("stereo_only.mp3");
    let mut stereo_only = Vec::with_capacity(417 * 8);
    for _ in 0..8 {
        stereo_only.extend_from_slice(&stereo_frame);
    }
    std::fs::write(&stereo_path, &stereo_only).unwrap();
    let (stereo_samples, stereo_sr, stereo_ch) =
        decode_audio_interleaved_strict(&stereo_path).expect("synthetic stereo MP3 must decode cleanly");
    assert_eq!((stereo_sr, stereo_ch), (44_100, 2));
    assert!(
        stereo_samples.len() >= 1152 * 2 * 4,
        "stereo decoded {} samples",
        stereo_samples.len()
    );

    // Concatenate 8 mono frames (passes initial probe cleanly) + 8 stereo frames.
    let mp3_path = dir.path().join("mixed_channels.mp3");
    let mut mp3 = Vec::with_capacity(417 * 16);
    mp3.extend_from_slice(&mono_only);
    mp3.extend_from_slice(&stereo_only);
    std::fs::write(&mp3_path, &mp3).unwrap();

    let res = decode_audio_interleaved_strict(&mp3_path);
    assert!(
        res.is_err(),
        "decode_audio_interleaved_strict must reject mid-stream mono->stereo channel change, got Ok({:?} samples, sr={}, ch={})",
        res.as_ref().map(|r| r.0.len()),
        res.as_ref().map(|r| r.1).unwrap_or(0),
        res.as_ref().map(|r| r.2).unwrap_or(0),
    );
}

/// C-07 sub-claim (P2): `audio_decode::decode_audio_packets` must reject `spec.rate == 0`.
#[test]
fn c07_audio_decode_rejects_zero_sample_rate() {
    let dir = TempDir::new("c07-rate0");
    let wav_path = dir.path().join("zero_rate.wav");
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + 32).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // 1 channel
    wav.extend_from_slice(&0u32.to_le_bytes()); // sample_rate = 0
    wav.extend_from_slice(&0u32.to_le_bytes()); // byte_rate = 0
    wav.extend_from_slice(&2u16.to_le_bytes()); // block_align = 2
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits_per_sample = 16
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&32u32.to_le_bytes());
    wav.extend_from_slice(&[0u8; 32]);
    std::fs::write(&wav_path, &wav).unwrap();

    let res = decode_audio_interleaved_strict(&wav_path);
    assert!(
        res.is_err(),
        "decode_audio_interleaved_strict must reject a WAV with sample_rate == 0, got Ok({:?})",
        res.as_ref().map(|r| (r.0.len(), r.1, r.2))
    );
}

/// C-08 (P2): `transcript_import::parse_cues` must split VTT/SRT blocks on
/// whitespace-only blank lines (`"\n \n"`, `"\n\t\n"`) so NOTE blocks do not swallow
/// subsequent cues and consecutive cues do not merge timestamp lines into spoken text.
#[test]
fn c08_transcript_import_splits_cues_on_whitespace_blank_lines() {
    let vtt = "WEBVTT\n \nNOTE generated by tool\n \n00:00:01.000 --> 00:00:02.000\n<v Alice>Hello there.\n\t\n00:00:03.000 --> 00:00:04.000\n<v Bob>General Kenobi.\n";
    let parsed = parse_transcript(vtt).expect("WebVTT with whitespace-only blank lines must parse");
    assert_eq!(parsed.turns.len(), 2, "expected 2 cues, got {:?}", parsed.turns);
    assert_eq!(parsed.turns[0].speaker_name, "Alice");
    assert_eq!(parsed.turns[0].text, "Hello there.");
    assert_eq!(parsed.turns[1].speaker_name, "Bob");
    assert_eq!(parsed.turns[1].text, "General Kenobi.");
    assert!(
        parsed.turns.iter().all(|t| !t.text.contains("-->")),
        "timestamp lines must not leak into spoken text: {:?}",
        parsed.turns
    );
}

/// C-09 (P2): `read_transcript_file` must reject non-regular files (char devices / FIFOs)
/// via `is_file()`, and `preview_meeting_transcript` must enforce `MAX_FILE_BYTES` (20 MiB)
/// on pasted text.
#[test]
fn c09_transcript_import_rejects_non_regular_file_and_oversized_paste() {
    #[cfg(unix)]
    {
        let dev_null = read_transcript_file(Path::new("/dev/null"));
        assert!(
            dev_null.is_err(),
            "read_transcript_file must reject non-regular special file /dev/null, got {dev_null:?}"
        );
    }

    let oversized = "a".repeat(20 * 1024 * 1024 + 64);
    let preview = tauri::async_runtime::block_on(preview_meeting_transcript(Some(oversized), None));
    assert!(
        preview.is_err(),
        "preview_meeting_transcript must reject pasted text exceeding 20 MiB, got {preview:?}"
    );
}

/// C-11 Part 1 (P2): `backup_merge::rehome` must succeed when `manifest.recordings_dir`
/// has a trailing `/` or `\`.
#[test]
fn c11_backup_rehome_handles_trailing_slash_roots() {
    let _guard = app_db_lock().lock_or_recover();
    let dir = TempDir::new("c11-slash");
    let recordings = resolve_dir(Area::Recordings).unwrap();

    let live = open_connection().unwrap();
    reset_live_tables(&live);
    drop(live);

    for (idx, old_root, audio_path, session) in [
        (
            1,
            "/Volumes/Audio/",
            "/Volumes/Audio/audio/clip1.webm",
            "c11-unix-slash",
        ),
        (2, r"E:\", r"E:\audio\clip2.webm", "c11-win-slash"),
    ] {
        let src_path = dir.path().join(format!("src{idx}.db"));
        let src = open_app_db(&src_path).unwrap();
        src.execute(
            "INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,transcript_raw,category)
             VALUES(?1,'Trailing slash','zoom','Zoom','','2026-11-20T10:00:00Z',60000,?2,'hi','work')",
            rusqlite::params![session, audio_path],
        )
        .unwrap();
        let packed = dir.path().join(format!("packed{idx}.db"));
        src.execute("VACUUM INTO ?1", [packed.to_string_lossy()]).unwrap();
        drop(src);

        let zip_path = dir.path().join(format!("c11-{idx}.taurscribe"));
        pack_backup_zip(
            &zip_path,
            &Manifest {
                format: 1,
                recordings_dir: old_root.into(),
                ..Default::default()
            },
            &packed,
        );
        backup_restore(&zip_path, false, &|_, _| {}).unwrap();
    }

    let live = open_connection().unwrap();
    let p1: String = live
        .query_row(
            "SELECT audio_path FROM meetings WHERE session_id='c11-unix-slash'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let p2: String = live
        .query_row(
            "SELECT audio_path FROM meetings WHERE session_id='c11-win-slash'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    reset_live_tables(&live);

    assert_eq!(
        p1,
        recordings.join("audio").join("clip1.webm").to_string_lossy(),
        "trailing '/' old_root must rehome recording paths"
    );
    assert_eq!(
        p2,
        recordings.join("audio").join("clip2.webm").to_string_lossy(),
        "trailing '\\' old_root must rehome recording paths"
    );
}

/// C-11 Part 2 (P2): `backup_merge::rehome` must reject Windows drive-prefix segments
/// like `/old/meetings/C:/Windows/win.ini` instead of rehoming them under `new_root`.
#[test]
fn c11_backup_rehome_rejects_drive_prefix_segment() {
    let _guard = app_db_lock().lock_or_recover();
    let dir = TempDir::new("c11-drive");
    let recordings = resolve_dir(Area::Recordings).unwrap();

    let live = open_connection().unwrap();
    reset_live_tables(&live);
    drop(live);

    let crafted = "/old/meetings/C:/Windows/win.ini";
    let src_path = dir.path().join("src.db");
    let src = open_app_db(&src_path).unwrap();
    src.execute(
        "INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,transcript_raw,category)
         VALUES('c11-drive','Drive prefix','zoom','Zoom','','2026-11-20T10:00:00Z',60000,?1,'hi','work')",
        [crafted],
    )
    .unwrap();
    let packed = dir.path().join("packed.db");
    src.execute("VACUUM INTO ?1", [packed.to_string_lossy()]).unwrap();
    drop(src);

    let zip_path = dir.path().join("c11-drive.taurscribe");
    pack_backup_zip(
        &zip_path,
        &Manifest {
            format: 1,
            recordings_dir: "/old/meetings".into(),
            ..Default::default()
        },
        &packed,
    );
    backup_restore(&zip_path, false, &|_, _| {}).unwrap();

    let live = open_connection().unwrap();
    let stored: String = live
        .query_row(
            "SELECT audio_path FROM meetings WHERE session_id='c11-drive'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    reset_live_tables(&live);

    assert_eq!(
        stored,
        crafted,
        "rehome must return None (leave untouched) for paths containing a Windows drive prefix segment, not rewrite to {stored} under {}",
        recordings.display()
    );
}

/// C-12 (P2): `downloader::staging::publish_staged_files` rollback loop must attempt
/// to restore every previously moved file instead of aborting early with `?` on the first
/// restore error. (Structural check because `publish_staged_files` is `pub(super)`.)
#[test]
fn c12_publish_staged_files_rollback_continues_past_restore_error() {
    let src = include_str!("../speech/commands/downloader/staging.rs");
    let start = src
        .find("for (target, previous) in installed.into_iter().rev()")
        .expect("rollback loop must exist");
    let end = src[start..].find("if result.is_ok()").expect("end of rollback block") + start;
    let rollback = &src[start..end];
    assert!(
        !rollback.contains(")?;"),
        "rollback loop in publish_staged_files must collect errors and continue restoring remaining files instead of early-returning with `?`:\n{rollback}"
    );
}

/// C-13 (P2): `downloader::delete_model` must tolerate OS metadata files (`.DS_Store`,
/// `Thumbs.db`) causing `DirectoryNotEmpty` on `remove_dir(&base_dir)` so `verified.json`
/// cleanup and `delete-done` always run. (Structural check because `delete_model` needs `AppHandle`.)
#[test]
fn c13_delete_model_tolerates_os_metadata_in_subdirectory() {
    let src = include_str!("../speech/commands/downloader.rs");
    let start = src
        .find("if config.subdirectory.is_some() && base_dir.exists()")
        .expect("subdirectory cleanup in delete_model");
    let end = src[start..]
        .find("update_verified_store")
        .expect("update_verified_store after subdir cleanup")
        + start;
    let snippet = &src[start..end];
    assert!(
        snippet.contains("DirectoryNotEmpty") || snippet.contains(".DS_Store") || !snippet.contains("remove_dir(&base_dir).map_err"),
        "delete_model must handle DirectoryNotEmpty / OS metadata files in base_dir before update_verified_store:\n{snippet}"
    );
}

// ============================================================================
// NEW BUGS DISCOVERED BY TRACK C
// ============================================================================

/// C-N1 (P2, NEW): `audio_decode::write_audio_excerpt` creates `destination` on the first
/// packet before checking time overflow or audio bounds, and never removes `destination`
/// when returning `Err`, leaving a partial/empty WAV file on disk that also blocks retries
/// due to `create_new(true)`.
#[test]
fn cn1_write_audio_excerpt_cleans_up_destination_on_error() {
    let dir = TempDir::new("cn1");
    let src = dir.path().join("one_sec.wav");
    write_wav_16k_mono(&src, 16_000);

    // Case 1: excerpt extends beyond available audio (0..5000ms on a 1000ms file).
    let dest_past_eof = dir.path().join("past_eof.wav");
    let err = write_audio_excerpt(&src, &dest_past_eof, 0, 5_000);
    assert!(err.is_err(), "excerpt past EOF must fail");
    assert!(
        !dest_past_eof.exists(),
        "write_audio_excerpt must remove partial WAV file when returning Err (past EOF)"
    );

    // Case 2: excerpt start_ms/end_ms overflows u64 multiplication by sample rate.
    let dest_overflow = dir.path().join("overflow.wav");
    let err = write_audio_excerpt(&src, &dest_overflow, u64::MAX - 10, u64::MAX);
    assert!(err.is_err(), "overflowing excerpt timestamps must fail");
    assert!(
        !dest_overflow.exists(),
        "write_audio_excerpt must remove empty WAV file when returning Err (time overflow)"
    );
}

/// C-N2 (P1, NEW): `backup_archive::stage_recordings` sums untrusted ZIP64 entry sizes
/// with unchecked `.sum::<u64>()` (and `done += size`) before validating entry paths,
/// panicking on `u64` overflow in debug/test builds (and wrapping `total` to 0 in release)
/// on a <2 KiB crafted `.taurscribe` archive.
#[test]
fn cn2_backup_stage_recordings_handles_zip64_size_sum_overflow() {
    let _guard = app_db_lock().lock_or_recover();
    let dir = TempDir::new("cn2");

    let live = open_connection().unwrap();
    reset_live_tables(&live);
    drop(live);

    let src_path = dir.path().join("empty.db");
    let src = open_app_db(&src_path).unwrap();
    let packed = dir.path().join("packed.db");
    src.execute("VACUUM INTO ?1", [packed.to_string_lossy()]).unwrap();
    drop(src);

    let zip_path = dir.path().join("zip64-overflow.taurscribe");
    {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        let deflated = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let manifest = Manifest {
            format: 1,
            includes_audio: true,
            recordings_dir: "/old/meetings".into(),
            ..Default::default()
        };
        zip.start_file("manifest.json", deflated).unwrap();
        zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        zip.start_file("data/transcript_history.db", deflated).unwrap();
        zip.write_all(&std::fs::read(&packed).unwrap()).unwrap();

        // Two tiny Stored ZIP64 entries whose paths will be skipped by `safe_relative`,
        // so they are never decompressed — only their header `size()` is summed at line 269.
        let z64 = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .large_file(true);
        zip.start_file("recordings/../a", z64).unwrap();
        zip.start_file("recordings/../b", z64).unwrap();
        zip.finish().unwrap().sync_all().unwrap();
    }

    let fake_size = (u64::MAX / 2) + 100;
    let mut raw = std::fs::read(&zip_path).unwrap();
    let p1 = patch_zip64_uncompressed_size(&mut raw, "recordings/../a", fake_size);
    let p2 = patch_zip64_uncompressed_size(&mut raw, "recordings/../b", fake_size);
    assert!(
        p1 >= 2 && p2 >= 2,
        "expected LFH+CD ZIP64 fields to patch (got {p1}, {p2})"
    );
    std::fs::write(&zip_path, &raw).unwrap();

    // Sanity check that zip::ZipArchive reads the crafted ZIP64 sizes before restore runs.
    {
        let mut z = zip::ZipArchive::new(std::fs::File::open(&zip_path).unwrap()).unwrap();
        assert_eq!(z.by_name("recordings/../a").unwrap().size(), fake_size);
        assert_eq!(z.by_name("recordings/../b").unwrap().size(), fake_size);
    }

    // Must handle crafted ZIP64 sizes cleanly (saturating/checked arithmetic or error), never panic.
    let _ = backup_restore(&zip_path, false, &|_, _| {});
}

/// C-N3 (P2, NEW): `backup.rs` `PATH_COLUMNS` omits `("voice_file_prints", "path")`
/// (unlike `storage_move.rs:534`), leaving restored voice-bank cache entries pointing at
/// the source computer's recordings folder after Add/Replace restore.
#[test]
fn cn3_backup_restore_rehomes_voice_file_prints_paths() {
    let _guard = app_db_lock().lock_or_recover();
    let dir = TempDir::new("cn3");
    let recordings = resolve_dir(Area::Recordings).unwrap();

    let live = open_connection().unwrap();
    reset_live_tables(&live);
    drop(live);

    let src_path = dir.path().join("src.db");
    let src = open_app_db(&src_path).unwrap();
    src.execute(
        "INSERT INTO speaker_vault(id,name,created_at,sample_count,last_seen,features_json)
         VALUES('p-cn3','Dana','2026-11-01',1,'2026-11-01','[]')",
        [],
    )
    .unwrap();
    src.execute(
        "INSERT INTO voice_file_prints(path, embedding_json)
         VALUES('/old/meetings/snippets/voice_dana.wav', '[0.1, 0.2, 0.3]')",
        [],
    )
    .unwrap();
    let packed = dir.path().join("packed.db");
    src.execute("VACUUM INTO ?1", [packed.to_string_lossy()]).unwrap();
    drop(src);

    let zip_path = dir.path().join("cn3.taurscribe");
    pack_backup_zip(
        &zip_path,
        &Manifest {
            format: 1,
            includes_voices: true,
            recordings_dir: "/old/meetings".into(),
            ..Default::default()
        },
        &packed,
    );

    backup_restore(&zip_path, false, &|_, _| {}).unwrap();

    let live = open_connection().unwrap();
    let stored_path: String = live
        .query_row("SELECT path FROM voice_file_prints LIMIT 1", [], |r| r.get(0))
        .unwrap();
    reset_live_tables(&live);

    let expected = recordings
        .join("snippets")
        .join("voice_dana.wav")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        stored_path, expected,
        "voice_file_prints.path must be rehomed to this computer's recordings folder during backup restore"
    );
}

/// C-N4 (P1, NEW): `audio_decode::decode_audio_packets` strict WAV truncation check
/// inspects `path.extension() == "wav"` instead of the probed container/codec, so
/// strict decoding silently accepts a 50%-truncated WAV file when saved with a non-`.wav`
/// extension (e.g. `.m4a` or no extension) and returns half the audio as complete.
#[test]
fn cn4_strict_decode_rejects_truncated_wav_regardless_of_extension() {
    let dir = TempDir::new("cn4");
    let full_wav = dir.path().join("full.wav");
    write_wav_16k_mono(&full_wav, 16_000);
    let bytes = std::fs::read(&full_wav).unwrap();
    // Truncate in half: header still declares 16,000 frames, body only holds ~8,000.
    let truncated_bytes = &bytes[..bytes.len() / 2];

    for name in ["truncated_wav_renamed.m4a", "truncated_wav_noext"] {
        let path = dir.path().join(name);
        std::fs::write(&path, truncated_bytes).unwrap();

        let interleaved = decode_audio_interleaved_strict(&path);
        assert!(
            interleaved.is_err(),
            "decode_audio_interleaved_strict must reject truncated WAV even when named {name}, got Ok({} samples)",
            interleaved.as_ref().map(|r| r.0.len()).unwrap_or(0)
        );

        let streamed = decode_audio_mono_stream_strict(&path, |_, _, _, _| Ok(()));
        assert!(
            streamed.is_err(),
            "decode_audio_mono_stream_strict must reject truncated WAV even when named {name}, got Ok({streamed:?})"
        );
    }
}
