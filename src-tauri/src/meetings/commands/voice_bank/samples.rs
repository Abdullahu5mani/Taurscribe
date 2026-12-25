use super::{blocking, refresh_average, speaker_model_installed};
use crate::app::error::{AppError, AppResult};
use chrono::Utc;
use rusqlite::{params, Connection};
use std::path::Path;

fn sample_operations() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    &LOCK
}

/// Produce a genuinely new clip from a confirmed person's retained meeting
/// speech. It is only enrolled after the user listens and confirms the identity.
#[tauri::command]
pub async fn generate_vault_voice_sample(person_id: String, excluded_paths: Option<Vec<String>>) -> AppResult<String> {
    blocking(move |conn| {
        let _samples = sample_operations().lock()?;
        generate_vault_sample_excluding(
            conn,
            &person_id,
            &super::super::meetings::get_meetings_dir()?.join("voicebank"),
            &excluded_paths.unwrap_or_default(),
        )
    })
    .await
}

#[cfg(test)]
pub(crate) fn generate_vault_sample_in(conn: &Connection, person_id: &str, dir: &Path) -> AppResult<String> {
    generate_vault_sample_excluding(conn, person_id, dir, &[])
}
const MAX_EXCLUDED_PREVIEWS: usize = 32;

fn ensure_preview_limit(excluded: &[String]) -> AppResult<()> {
    if excluded.len() > MAX_EXCLUDED_PREVIEWS {
        return Err("Close some previews before generating more".into());
    }
    Ok(())
}

fn generate_vault_sample_excluding(
    conn: &Connection,
    person_id: &str,
    dir: &Path,
    excluded: &[String],
) -> AppResult<String> {
    ensure_preview_limit(excluded)?;
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM speaker_vault WHERE id=?1)",
        params![person_id],
        |r| r.get(0),
    )?;
    if !exists {
        return Err("This person is no longer in the vault".into());
    }
    let paths: Vec<String> = {
        let mut stmt = conn.prepare("SELECT DISTINCT snippet_path FROM meeting_turns WHERE speaker_id=?1 AND snippet_path IS NOT NULL ORDER BY meeting_id DESC")?;
        let rows = stmt.query_map(params![person_id], |r| r.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    generate_sample_from_paths(conn, person_id, paths, dir, excluded)
}

fn generate_sample_from_paths(
    conn: &Connection,
    person_id: &str,
    paths: Vec<String>,
    dir: &Path,
    excluded: &[String],
) -> AppResult<String> {
    std::fs::create_dir_all(dir)?;
    for path in paths {
        let voice = crate::meetings::diarization::voice_sample_path(&path);
        if !voice.exists() {
            continue;
        }
        let (samples, rate) = match crate::audio::audio_decode::decode_audio_mono_f32(&voice) {
            Ok(audio) => audio,
            Err(_) => continue,
        };
        let pcm = crate::audio::audio_preprocess::resample_mono_to_16k(&samples, rate)?;
        if let Some(clip) = sample_from_pcm(conn, person_id, &pcm, dir, excluded, 16000 * 5)? {
            return Ok(clip);
        }
    }
    Err("No new retained speech is available for this person. Use Find more to confirm them in another meeting, or add a recording of just their voice.".into())
}

fn sample_from_pcm(
    conn: &Connection,
    person_id: &str,
    pcm: &[f32],
    dir: &Path,
    excluded: &[String],
    minimum_samples: usize,
) -> AppResult<Option<String>> {
    std::fs::create_dir_all(dir)?;
    for chunk in pcm.chunks(16000 * 15) {
        if chunk.len() < minimum_samples {
            continue;
        }
        let mut hasher = sha2::Sha256::new();
        use sha2::Digest;
        hasher.update(person_id.as_bytes());
        for sample in chunk {
            hasher.update(sample.to_le_bytes());
        }
        let name = format!("sample-{}.wav", hex::encode(hasher.finalize()));
        let clip = dir.join(name).to_string_lossy().to_string();
        let enrolled: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM speaker_voiceprints WHERE person_id=?1 AND clip_path=?2)",
            params![person_id, clip],
            |r| r.get(0),
        )?;
        if enrolled || excluded.contains(&clip) {
            continue;
        }
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&clip, spec)?;
        for &sample in chunk {
            writer.write_sample(sample)?;
        }
        writer.finalize()?;
        return Ok(Some(clip));
    }
    Ok(None)
}

pub(crate) fn generate_meeting_sample_in(
    conn: &Connection,
    meeting_id: i64,
    speaker_id: &str,
    dir: &Path,
    excluded: &[String],
) -> AppResult<String> {
    ensure_preview_limit(excluded)?;
    let paths: Vec<String> = {
        let mut stmt = conn.prepare("SELECT DISTINCT snippet_path FROM meeting_turns WHERE meeting_id=?1 AND speaker_id=?2 AND snippet_path IS NOT NULL ORDER BY start_ms")?;
        let rows = stmt.query_map(params![meeting_id, speaker_id], |r| r.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    let identity = format!("meeting-{meeting_id}-{speaker_id}");
    if paths
        .iter()
        .any(|p| crate::meetings::diarization::voice_sample_path(p).exists())
    {
        return generate_sample_from_paths(conn, &identity, paths, dir, excluded);
    }
    // A manual correction invalidates old group clips. Reconstruct only this
    // person's corrected intervals from the retained recording on demand.
    let audio: Option<String> = conn.query_row("SELECT audio_path FROM meetings WHERE id=?1", [meeting_id], |r| {
        r.get(0)
    })?;
    let audio = audio.ok_or("No retained recording is available for this meeting")?;
    let mut stmt = conn.prepare(
        "SELECT start_ms,end_ms FROM meeting_turns WHERE meeting_id=?1 AND speaker_id=?2 ORDER BY start_ms,end_ms",
    )?;
    let ranges = stmt
        .query_map(params![meeting_id, speaker_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if ranges.is_empty() {
        return Err("This speaker is no longer in the meeting".into());
    }
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (start, end) in ranges {
        let (start, end) = (start.max(0) as u64, end.max(0) as u64);
        if end <= start {
            continue;
        }
        if let Some(last) = merged.last_mut().filter(|last| start <= last.1) {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    // Decode packets and retain only enough selected speech to offer a new
    // preview. A multi-hour recording must not become several full PCM buffers.
    // Decoding stops as soon as the speech is collected (or the speaker's last
    // interval has passed) instead of running to the end of a long recording.
    const ENOUGH: &str = "\u{0}preview-speech-collected";
    let mut speech = Vec::new();
    let mut offset = 0usize;
    let mut next = 0usize;
    let mut seen_rate = None;
    let decoded = crate::audio::audio_decode::decode_audio_mono_stream_strict(Path::new(&audio), |part, rate, _, _| {
        seen_rate = Some(rate);
        let packet_end = offset.saturating_add(part.len());
        let cap = rate as usize * 15 * (excluded.len() + 1);
        if next >= merged.len() || speech.len() >= cap {
            return Err(ENOUGH.into());
        }
        while next < merged.len() && speech.len() < cap {
            let (start, end) = merged[next];
            let frame = |ms: u64| (ms as u128 * rate as u128 / 1000).min(usize::MAX as u128) as usize;
            let (start, end) = (frame(start), frame(end));
            if start >= packet_end {
                break;
            }
            let from = start.max(offset);
            let to = end.min(packet_end).min(from.saturating_add(cap - speech.len()));
            if to > from {
                speech.extend_from_slice(&part[from - offset..to - offset]);
            }
            if end <= packet_end {
                next += 1;
            } else {
                break;
            }
        }
        offset = packet_end;
        Ok(())
    });
    let rate = match decoded {
        Ok((_, rate)) => rate,
        Err(error) if error.contains(ENOUGH) => seen_rate.ok_or("Recording has no audio")?,
        Err(error) => return Err(error.into()),
    };
    let pcm = crate::audio::audio_preprocess::resample_mono_to_16k(&speech, rate)?;
    // Listening previews can be shorter than the five seconds required for
    // enrolling a voiceprint. Enrollment keeps its separate speech-length check.
    sample_from_pcm(conn, &identity, &pcm, dir, excluded, 1)?
        .ok_or_else(|| "No new retained speech is available for this speaker".into())
}

/// A listening preview from another retained section of this meeting speaker.
/// This does not add a person or voiceprint to the vault.
#[tauri::command]
pub async fn generate_meeting_speaker_preview(
    meeting_id: i64,
    speaker_id: String,
    excluded_paths: Option<Vec<String>>,
) -> AppResult<String> {
    blocking(move |conn| {
        let _samples = sample_operations().lock()?;
        generate_meeting_sample_in(
            conn,
            meeting_id,
            &speaker_id,
            &super::super::meetings::get_meetings_dir()?.join("voicebank"),
            &excluded_paths.unwrap_or_default(),
        )
    })
    .await
}

/// Delete only an unconfirmed generated preview, never an enrolled voiceprint
/// or a file chosen by the user outside the app's derived-clip folder.
#[tauri::command]
pub async fn discard_generated_voice_sample(path: String) -> AppResult<()> {
    blocking(move |conn| {
        let _samples = sample_operations().lock()?;
        let dir = super::super::meetings::get_meetings_dir()?.join("voicebank");
        let file = Path::new(&path);
        if file.parent() != Some(dir.as_path())
            || !file
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("sample-"))
        {
            return Err("This is not a generated sample preview".into());
        }
        let enrolled: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM speaker_voiceprints WHERE clip_path=?1)",
            params![path],
            |r| r.get(0),
        )?;
        if !enrolled && file.exists() {
            std::fs::remove_file(file)?;
        }
        Ok(())
    })
    .await
}

/// Explicit confirmation enrolls the audio itself, not merely its preview path.
#[tauri::command]
pub async fn add_vault_voice_sample(person_id: String, path: String) -> AppResult<()> {
    blocking(move |conn| {
        let _samples = sample_operations().lock()?;
        if !speaker_model_installed() {
            return Err("Download Meeting speakers in Settings → Models first".into());
        }
        add_vault_sample_in(
            conn,
            &person_id,
            &path,
            &super::super::meetings::get_meetings_dir()?.join("voicebank"),
            &mut |pcm| {
                let mut engine = crate::meetings::speaker_embedding::get_speaker_engine().lock()?;
                if !engine.uses_neural_model() {
                    return Err("Speaker recognition model is unavailable".into());
                }
                engine.compute_embedding(pcm, 16000).map_err(AppError::from)
            },
        )
    })
    .await
}

pub(crate) fn add_vault_sample_in(
    conn: &Connection,
    person_id: &str,
    path: &str,
    dir: &Path,
    compute: &mut dyn FnMut(&[f32]) -> AppResult<Vec<f32>>,
) -> AppResult<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM speaker_vault WHERE id=?1)",
        params![person_id],
        |r| r.get(0),
    )?;
    if !exists {
        return Err("This person is no longer in the vault".into());
    }
    // Streaming bounds prevent an accidental full meeting upload allocating
    // an unbounded buffer. A voice reference needs one isolated short clip.
    let mut samples = Vec::new();
    let (_, rate) =
        crate::audio::audio_decode::decode_audio_mono_stream_strict(Path::new(&path), |part, rate, _, _| {
            if samples.len() + part.len() > rate as usize * 60 {
                return Err("Choose a clip of 5–60 seconds containing only this person".into());
            }
            samples.extend_from_slice(part);
            Ok(())
        })?;
    let speech = crate::meetings::diarization::detect_channel_speech_segments(&samples, rate, 0, 0.015);
    let samples: Vec<f32> = speech
        .iter()
        .flat_map(|s| {
            samples[s.start_sample.min(samples.len())..s.end_sample.min(samples.len())]
                .iter()
                .copied()
        })
        .collect();
    if samples.len() < rate as usize * 5 {
        return Err("At least 5 seconds of clear speech from this person are needed".into());
    }
    let pcm = crate::audio::audio_preprocess::resample_mono_to_16k(&samples, rate)?;
    let emb = compute(&pcm)?;
    if emb.is_empty() || emb.iter().any(|v| !v.is_finite()) {
        return Err("Could not extract a usable voiceprint".into());
    }
    use sha2::Digest;
    let mut hash = sha2::Sha256::new();
    hash.update(person_id.as_bytes());
    for sample in &pcm {
        hash.update(sample.to_le_bytes());
    }
    std::fs::create_dir_all(dir)?;
    let is_generated = Path::new(&path).parent() == Some(dir)
        && Path::new(&path)
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("sample-"));
    let clip = if is_generated {
        path.to_string()
    } else {
        dir.join(format!("voice-{}.wav", hex::encode(hash.finalize())))
            .to_string_lossy()
            .to_string()
    };
    if !Path::new(&clip).exists() {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&clip, spec)?;
        for &sample in &pcm {
            writer.write_sample(sample)?;
        }
        writer.finalize()?;
    }
    let tx = conn.unchecked_transaction()?;
    let still_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM speaker_vault WHERE id=?1)",
        params![person_id],
        |r| r.get(0),
    )?;
    if !still_exists {
        return Err("This person was removed while the sample was processing".into());
    }
    tx.execute("INSERT OR IGNORE INTO speaker_voiceprints(person_id, embedding_json, clip_path, created_at) VALUES(?1,?2,?3,?4)", params![person_id, serde_json::to_string(&emb)?,clip,Utc::now().to_rfc3339()])?;
    refresh_average(&tx, person_id)?;
    tx.commit()?;
    Ok(())
}
