//! Trimming a saved meeting: keep one stretch of the recording and drop the
//! rest, for a recording left running after the meeting ended (or started
//! early). The recording, the transcript's times, bookmarks and action items
//! move together; the untrimmed recording is kept aside, not deleted.
use crate::app::error::{AppError, AppResult};
use crate::meetings::meeting_summary::ActionItem;
use crate::meetings::recording_import::RecordingSource;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// A trimmed meeting keeps at least this much.
const MIN_KEEP_MS: i64 = 1_000;

#[derive(Debug, Serialize, PartialEq)]
pub struct TrimReport {
    pub duration_ms: i64,
    pub removed_ms: i64,
    pub removed_turns: usize,
    /// Where the untrimmed recording was kept.
    pub original_kept: Option<String>,
}

/// The stretch to keep, checked against the meeting's length.
pub(crate) fn keep_range(start_ms: i64, end_ms: i64, duration_ms: i64) -> AppResult<(i64, i64)> {
    let start = start_ms.max(0);
    let end = end_ms.min(duration_ms);
    if end - start < MIN_KEEP_MS {
        return Err("Keep at least a second of the meeting".into());
    }
    if start == 0 && end >= duration_ms {
        return Err("Nothing to trim: that's the whole meeting".into());
    }
    Ok((start, end))
}

/// Turns, bookmarks and action items for the kept stretch, moved to start at
/// zero. Returns how many turns were dropped.
pub(crate) fn trim_rows(conn: &Connection, meeting_id: i64, start: i64, end: i64) -> AppResult<usize> {
    let turns: Vec<(i64, i64, i64)> = {
        let mut stmt = conn.prepare("SELECT id,start_ms,end_ms FROM meeting_turns WHERE meeting_id=?1")?;
        let rows = stmt.query_map(params![meeting_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let mut removed = 0;
    for (id, s, e) in turns {
        // A turn mostly outside the kept stretch goes; one that crosses an
        // edge keeps its words, cut to the edge.
        let overlap = e.min(end) - s.max(start);
        if overlap <= 0 || overlap * 2 < (e - s).max(1) {
            conn.execute("DELETE FROM meeting_turns WHERE id=?1", params![id])?;
            removed += 1;
        } else {
            conn.execute(
                "UPDATE meeting_turns SET start_ms=?2, end_ms=?3 WHERE id=?1",
                params![id, s.max(start) - start, e.min(end) - start],
            )?;
        }
    }
    // Word timings belong to the old recording; they're worked out again.
    conn.execute(
        "DELETE FROM meeting_word_timings WHERE turn_id IN (SELECT id FROM meeting_turns WHERE meeting_id=?1)",
        params![meeting_id],
    )?;
    // Undoing an earlier speaker merge would bring back the old times.
    conn.execute(
        "DELETE FROM meeting_speaker_merges WHERE meeting_id=?1",
        params![meeting_id],
    )?;
    conn.execute(
        "DELETE FROM meeting_bookmarks WHERE meeting_id=?1 AND (at_ms<?2 OR at_ms>?3)",
        params![meeting_id, start, end],
    )?;
    conn.execute(
        "UPDATE meeting_bookmarks SET at_ms=at_ms-?2 WHERE meeting_id=?1",
        params![meeting_id, start],
    )?;

    // The original files aren't trimmed; the video follows the audio by where
    // each file starts on the meeting's timeline.
    let sources: Option<String> = conn.query_row(
        "SELECT recording_sources FROM meetings WHERE id=?1",
        params![meeting_id],
        |r| r.get(0),
    )?;
    if let Some(mut sources) = sources.and_then(|s| serde_json::from_str::<Vec<RecordingSource>>(&s).ok()) {
        for source in &mut sources {
            source.offset_ms -= start;
        }
        conn.execute(
            "UPDATE meetings SET recording_sources=?2 WHERE id=?1",
            params![meeting_id, serde_json::to_string(&sources).map_err(|e| e.to_string())?],
        )?;
    }

    let actions: Option<String> = conn.query_row(
        "SELECT action_items FROM meetings WHERE id=?1",
        params![meeting_id],
        |r| r.get(0),
    )?;
    if let Some(mut items) = actions.and_then(|a| serde_json::from_str::<Vec<ActionItem>>(&a).ok()) {
        for item in &mut items {
            if let Some(e) = &mut item.evidence {
                let at = e.start_ms as i64;
                let kept: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM meeting_turns WHERE id=?1 AND meeting_id=?2)",
                    params![e.turn_id, meeting_id],
                    |r| r.get(0),
                )?;
                e.start_ms = (at - start).clamp(0, end - start) as u64;
                // The quoted passage was trimmed away: the task stays, flagged.
                if !kept || at < start || at > end {
                    e.needs_review = true;
                }
            }
        }
        conn.execute(
            "UPDATE meetings SET action_items=?2 WHERE id=?1",
            params![meeting_id, serde_json::to_string(&items).map_err(|e| e.to_string())?],
        )?;
    }

    let transcript: Vec<String> = {
        let mut stmt =
            conn.prepare("SELECT text FROM meeting_turns WHERE meeting_id=?1 AND trim(text)!='' ORDER BY start_ms,id")?;
        let rows = stmt.query_map(params![meeting_id], |r| r.get::<_, String>(0))?;
        rows.collect::<Result<_, _>>()?
    };
    conn.execute(
        "UPDATE meetings SET transcript_raw=?2, duration_ms=?3 WHERE id=?1",
        params![meeting_id, transcript.join(" "), end - start],
    )?;
    super::meetings::recount_speakers(conn, meeting_id)?;
    Ok(removed)
}

/// The working file for `samples` kept samples: full precision while that fits
/// in a WAV (4 GB, about 3 hours of stereo), 16-bit for a longer meeting.
fn trim_spec(channels: u16, sample_rate: u32, samples: u64) -> Result<hound::WavSpec, String> {
    let float = hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    if crate::audio::mic_stream::ensure_wav_fits(&float, samples, "").is_ok() {
        return Ok(float);
    }
    let int = hound::WavSpec {
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
        ..float
    };
    crate::audio::mic_stream::ensure_wav_fits(&int, samples, "The part you're keeping")?;
    Ok(int)
}

/// Writes the kept stretch of `audio` as a new playback recording in `dir`.
fn trim_audio(audio: &Path, dir: &Path, start: i64, end: i64) -> AppResult<PathBuf> {
    let (samples, rate, channels) = crate::audio::audio_decode::decode_audio_interleaved_strict(audio)?;
    if channels == 0 || channels > u16::MAX as u32 || rate == 0 {
        return Err("The meeting's recording has no usable audio".into());
    }
    let frames = samples.len() / channels as usize;
    let at = |ms: i64| ((ms as u128 * rate as u128 / 1000) as usize).min(frames);
    let (from, to) = (at(start), at(end));
    if to <= from {
        return Err("That part of the recording is empty".into());
    }
    let kept = &samples[from * channels as usize..to * channels as usize];
    std::fs::create_dir_all(dir)?;
    let wav = dir.join(format!(
        "trimmed_{}_{:016x}.wav",
        chrono::Utc::now().timestamp_millis(),
        rand::random::<u64>()
    ));
    let spec = trim_spec(channels as u16, rate, kept.len() as u64)?;
    let written = (|| -> Result<(), String> {
        let mut writer = hound::WavWriter::create(&wav, spec).map_err(|e| e.to_string())?;
        for &sample in kept {
            match spec.sample_format {
                hound::SampleFormat::Float => writer.write_sample(sample),
                hound::SampleFormat::Int => writer.write_sample((sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16),
            }
            .map_err(|e| e.to_string())?;
        }
        writer.finalize().map_err(|e| e.to_string())
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&wav);
        return Err(AppError::from(format!("Couldn't write the trimmed recording: {error}")));
    }
    // A processed meeting's recording is its playback copy (the only WebM a
    // meeting has): it was levelled when it was made.
    let playback = audio.extension().is_some_and(|e| e.eq_ignore_ascii_case("webm"));
    Ok(if playback {
        crate::meetings::meeting_audio::keep_levelled_playback_copy(&wav)
    } else {
        crate::meetings::meeting_audio::keep_playback_copy(&wav)
    })
}

/// Trims one meeting. The new recording is written first and the database
/// changed in one transaction, so a failure leaves the meeting as it was.
pub(crate) fn trim_in(
    conn: &Connection,
    audio_dir: &Path,
    meeting_id: i64,
    start_ms: i64,
    end_ms: i64,
) -> AppResult<TrimReport> {
    let (audio, duration): (Option<String>, i64) = conn
        .query_row(
            "SELECT audio_path, duration_ms FROM meetings WHERE id=?1",
            params![meeting_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| AppError::from("That meeting no longer exists"))?;
    let (start, end) = keep_range(start_ms, end_ms, duration)?;
    let audio = audio
        .filter(|p| Path::new(p).is_file())
        .ok_or("This meeting's recording is missing, so it can't be trimmed")?;
    let trimmed = trim_audio(Path::new(&audio), audio_dir, start, end)?;

    let tx = conn.unchecked_transaction()?;
    let clips = crate::meetings::commands::meetings::meeting_clips(&tx, meeting_id)?;
    let result = (|| {
        let removed = trim_rows(&tx, meeting_id, start, end)?;
        crate::meetings::commands::meetings::remember_trimmed_original(&tx, meeting_id, &audio)?;
        tx.execute(
            "UPDATE meetings SET audio_path=?2 WHERE id=?1",
            params![meeting_id, trimmed.to_string_lossy()],
        )?;
        Ok::<_, AppError>(removed)
    })();
    let removed_turns = match result.and_then(|removed| tx.commit().map(|()| removed).map_err(AppError::from)) {
        Ok(removed) => removed,
        Err(error) => {
            let _ = std::fs::remove_file(&trimmed);
            return Err(error);
        }
    };

    // Voice samples of the people who only spoke in what was cut.
    crate::meetings::commands::meetings::remove_unused_clips(conn, &clips);
    // The untrimmed recording is set aside, not deleted.
    let aside = audio_dir.join("before-trim");
    let original_kept = Path::new(&audio).file_name().and_then(|name| {
        std::fs::create_dir_all(&aside).ok()?;
        let target = aside.join(name);
        std::fs::rename(&audio, &target).ok()?;
        Some(target.to_string_lossy().into_owned())
    });
    Ok(TrimReport {
        duration_ms: end - start,
        removed_ms: duration - (end - start),
        removed_turns,
        original_kept,
    })
}

#[tauri::command]
pub async fn trim_meeting(meeting_id: i64, start_ms: i64, end_ms: i64) -> AppResult<TrimReport> {
    if crate::library::storage::move_in_progress() {
        return Err("Wait for the storage folder move to finish".into());
    }
    let job = crate::meetings::meeting_job::MeetingJob::begin(None)?;
    let report = tauri::async_runtime::spawn_blocking(move || {
        let _job = job;
        // Held for the whole trim: a recordings move starting meanwhile would
        // copy the folder before the trimmed recording is written into it.
        let _recordings = crate::library::storage::hold_recordings_folder();
        let conn = super::meetings::open_connection()?;
        let dir = super::meetings::get_meetings_dir()?.join("audio");
        let report = trim_in(&conn, &dir, meeting_id, start_ms, end_ms)?;
        // The stereo copy kept for continuing this call is the untrimmed
        // recording. Joining onto it would bring the cut audio back and time
        // the carried-over names against the wrong recording.
        crate::meetings::meeting_continuation::forget_meeting(meeting_id);
        Ok::<_, AppError>(report)
    })
    .await
    .map_err(|e| format!("Trim failed: {e}"))??;
    crate::library::meeting_sync::request_sync();
    Ok(report)
}

#[cfg(test)]
mod tests;
