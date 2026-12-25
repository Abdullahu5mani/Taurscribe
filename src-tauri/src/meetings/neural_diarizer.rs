//! Neural speaker diarization for the call channel: NVIDIA Nemotron-3
//! Diarization (Streaming Sortformer v3, 100M params, up to 8 speakers).
//! Apple Silicon runs the MLX port (`nemotron_diar_mlx`, BF16); every other
//! platform runs the unquantized F16 GGUF through transcribe.cpp on the best
//! compiled-in device (CUDA / Vulkan / Metal / CPU).
//!
//! It answers "who spoke when" within one recording; speakers are numbered in
//! order of first appearance. Cross-meeting identity stays with CAM++ voiceprints.
//! Without the model the heuristic clusterer in `diarization` is used instead.

use crate::speech::commands::model_registry::{DIARIZATION_MODEL_DIR, DIARIZATION_MODEL_FILE};
use std::path::PathBuf;

/// Where Settings → Models downloads the diarization model.
pub fn model_path() -> Option<PathBuf> {
    let p = crate::app::utils::get_models_dir()
        .ok()?
        .join(DIARIZATION_MODEL_DIR)
        .join(DIARIZATION_MODEL_FILE);
    p.exists().then_some(p)
}

/// One speaker turn in milliseconds; `speaker` is 0-based, in arrival order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SpeakerTurn {
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker: usize,
}

/// Turns shorter than this are dropped (a cough or a word's tail).
const MIN_TURN_MS: u64 = 240;
/// Same-speaker turns closer than this are joined into one.
const JOIN_GAP_MS: u64 = 1_000;

/// Tidy (or refined) turns and the model's raw segments, which keep overlaps.
pub type TurnsAndRaw = (Vec<SpeakerTurn>, Vec<SpeakerTurn>);

/// Diarizes 16 kHz mono PCM and returns tidy turns plus the model's raw
/// segments, which keep overlapping speech (`tidy_turns_with_order` gives each
/// moment to one speaker). Loads the model for this call only, so its memory
/// is released afterwards (meetings are diarized once, after recording). Raw
/// segments use the same speaker numbers as the turns; a speaker heard only in
/// fragments that tidying dropped gets a number after the turns' speakers.
pub fn diarize_16k_with_raw(pcm: &[f32]) -> Result<TurnsAndRaw, String> {
    crate::meetings::meeting_job::check_current()?;
    let path = model_path().ok_or("diarization model not installed")?;
    let t = std::time::Instant::now();
    let (raw, backend) = neural_worker::run_model(&path, pcm)?;
    crate::meetings::meeting_job::check_current()?;
    let (turns, order) = tidy_turns_with_order(raw.clone());
    let raw = renumber_raw(raw, &order);
    log::info!(
        "[DIARIZE] Nemotron-3 on {backend}: {:.1}s of audio in {:.2}s, {} turns, {} speakers",
        pcm.len() as f64 / 16_000.0,
        t.elapsed().as_secs_f64(),
        turns.len(),
        count_speakers(&turns)
    );
    Ok((turns, raw))
}

/// Diarizes, then checks the speakers against voiceprints
/// (`diarization::refine_with_voiceprints`; `split` for room recordings), and
/// returns the refined turns plus the model's raw segments (as
/// [`diarize_16k_with_raw`] numbers them). Raw segments keep overlapping speech
/// for `overlap_separation`. Their speakers are not the refined turns' speakers;
/// `overlap_separation::map_to_final` relates the two.
///
/// On Apple Silicon both run in the one-shot worker process. The voiceprint
/// pass runs thousands of small CAM++ inferences, and macOS kept their freed
/// memory charged to the app: ~2 GB more after one 25-minute meeting, held for
/// as long as the app ran. A worker's memory goes back when it exits.
pub fn diarize_and_refine_16k_with_raw(
    pcm: &[f32],
    split: bool,
    expected: Option<usize>,
) -> Result<TurnsAndRaw, String> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        if exe
            .file_stem()
            .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("taurscribe"))
        {
            crate::meetings::meeting_job::check_current()?;
            let path = model_path().ok_or("diarization model not installed")?;
            let t = std::time::Instant::now();
            let (turns, raw, backend) = neural_worker::isolated_diarization(
                &path,
                pcm,
                &exe,
                Some(neural_worker::refine_arg(split, expected)),
            )?;
            crate::meetings::meeting_job::check_current()?;
            log::info!(
                "[DIARIZE] Nemotron-3 + voiceprints on {backend} (worker): {:.1}s of audio in {:.2}s, {} turns, {} speakers",
                pcm.len() as f64 / 16_000.0, t.elapsed().as_secs_f64(), turns.len(), count_speakers(&turns)
            );
            return Ok((turns, raw));
        }
    }
    let (turns, raw) = diarize_16k_with_raw(pcm)?;
    let turns = if turns.is_empty() {
        turns
    } else {
        crate::meetings::diarization::refine_with_voiceprints(turns, pcm, split, expected)
    };
    Ok((turns, raw))
}

/// Makes the model's 10 ms-resolution segments usable as transcription turns:
/// sorted, no overlap (overlapped speech goes to whoever was talking first),
/// same-speaker neighbours joined, fragments dropped, speakers renumbered 0..n
/// in order of first appearance. Also returns the model speaker id behind each
/// new number (`order[new] == old`).
pub fn tidy_turns_with_order(mut turns: Vec<SpeakerTurn>) -> (Vec<SpeakerTurn>, Vec<usize>) {
    turns.sort_by_key(|t| (t.start_ms, t.end_ms));
    let mut out: Vec<SpeakerTurn> = Vec::new();
    for mut t in turns {
        if let Some(last) = out.last_mut() {
            if t.speaker == last.speaker && t.start_ms <= last.end_ms + JOIN_GAP_MS {
                last.end_ms = last.end_ms.max(t.end_ms);
                continue;
            }
            if t.start_ms < last.end_ms {
                t.start_ms = last.end_ms;
            }
        }
        if t.end_ms > t.start_ms {
            out.push(t);
        }
    }
    out.retain(|t| t.end_ms - t.start_ms >= MIN_TURN_MS);

    // Join again: dropping a fragment can leave same-speaker neighbours.
    let mut joined: Vec<SpeakerTurn> = Vec::new();
    for t in out {
        match joined.last_mut() {
            Some(last) if last.speaker == t.speaker && t.start_ms <= last.end_ms + JOIN_GAP_MS => {
                last.end_ms = last.end_ms.max(t.end_ms)
            }
            _ => joined.push(t),
        }
    }

    let mut order: Vec<usize> = Vec::new();
    for t in &joined {
        if !order.contains(&t.speaker) {
            order.push(t.speaker);
        }
    }
    for t in &mut joined {
        t.speaker = order.iter().position(|&s| s == t.speaker).unwrap();
    }
    (joined, order)
}

/// Raw segments renumbered like the tidy turns (`order` from
/// [`tidy_turns_with_order`]), so an overlap's speakers are the turns' speakers.
/// Speakers missing from `order` get the next numbers, by first appearance.
fn renumber_raw(mut raw: Vec<SpeakerTurn>, order: &[usize]) -> Vec<SpeakerTurn> {
    raw.sort_by_key(|t| (t.start_ms, t.end_ms));
    let mut order = order.to_vec();
    for t in &mut raw {
        t.speaker = match order.iter().position(|&s| s == t.speaker) {
            Some(i) => i,
            None => {
                order.push(t.speaker);
                order.len() - 1
            }
        };
    }
    raw
}

// ── voiceprint check (in-person meetings) ────────────────────────────────────
//
// On one microphone the separator can hear two similar voices as one person
// (two women with similar pitch, say). The speaker recognition model (CAM++)
// tells them apart far more reliably: on test meetings the same voice scored
// 0.69-0.91 against itself and similar different voices 0.42-0.53. So each
// speaker's turns are cut at their pauses, voiceprinted, and a speaker whose
// pieces form two clearly different voices is split in two.

/// Pieces at least this long get a voiceprint that can start a new voice.
const VOICEPRINT_PIECE_MS: u64 = 2_000;
/// Shorter pieces at least this long are matched to a voice by voiceprint
/// (too short to trust for finding voices, enough to pick between two);
/// even shorter ones follow a neighbour.
const MATCH_PIECE_MS: u64 = 800;
/// A short piece's voiceprint decides only when its best voice beats the
/// next by this much (short voiceprints are noisy).
const MATCH_MARGIN: f32 = 0.15;
/// Pieces whose average voiceprint similarity is at least this are one voice.
/// Below the vault's match threshold (0.60): splitting one person in two is
/// worse than leaving two similar voices together.
const SAME_VOICE_SIMILARITY: f32 = 0.55;
/// A split-off voice needs this much speech to count as another person.
const MIN_SPLIT_SPEECH_MS: u64 = 4_000;
/// Silence that separates two pieces inside a turn.
const PIECE_PAUSE_MS: u64 = 280;

/// The speech pieces of `turn`, cut where it pauses for PIECE_PAUSE_MS.
fn pause_pieces(pcm: &[f32], turn: &SpeakerTurn) -> Vec<(u64, u64)> {
    const FRAME_MS: u64 = 20;
    let at = |ms: u64| ((ms * 16) as usize).min(pcm.len());
    let (a, b) = (at(turn.start_ms), at(turn.end_ms));
    let frame = (FRAME_MS * 16) as usize;
    if b <= a || b - a < frame * 2 {
        return vec![(turn.start_ms, turn.end_ms)];
    }
    let rms: Vec<f32> = pcm[a..b]
        .chunks(frame)
        .map(|f| (f.iter().map(|s| s * s).sum::<f32>() / f.len() as f32).sqrt())
        .collect();
    let mut sorted = rms.clone();
    sorted.sort_by(f32::total_cmp);
    let floor = sorted[sorted.len() / 10];
    let loud = sorted[sorted.len() * 9 / 10];
    // A turn that is mostly speech has no silence at its 10th percentile, so
    // the threshold never goes above half the speech level.
    let threshold = (floor * 3.0).max(loud * 0.12).min(loud * 0.5);
    let pause_frames = (PIECE_PAUSE_MS / FRAME_MS) as usize;

    let mut pieces = Vec::new();
    let (mut start, mut quiet) = (None::<usize>, 0usize);
    for (i, &r) in rms.iter().enumerate() {
        if r >= threshold {
            start.get_or_insert(i);
            quiet = 0;
        } else if let Some(s) = start {
            quiet += 1;
            if quiet >= pause_frames {
                pieces.push((s, i + 1 - quiet));
                start = None;
                quiet = 0;
            }
        }
    }
    if let Some(s) = start {
        pieces.push((s, rms.len() - quiet));
    }
    let to_ms = |f: usize| turn.start_ms + f as u64 * FRAME_MS;
    let pieces: Vec<(u64, u64)> = pieces
        .into_iter()
        .filter(|(s, e)| e > s)
        .map(|(s, e)| (to_ms(s), to_ms(e).min(turn.end_ms)))
        .collect();
    if pieces.is_empty() {
        vec![(turn.start_ms, turn.end_ms)]
    } else {
        pieces
    }
}

/// Average-linkage clustering: groups of item indices whose average pairwise
/// similarity stays at or above `threshold`.
fn group_by_similarity(sim: &[Vec<f32>], threshold: f32) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = (0..sim.len()).map(|i| vec![i]).collect();
    loop {
        let mut best: Option<(usize, usize, f32)> = None;
        for i in 0..groups.len() {
            for j in i + 1..groups.len() {
                let total: f32 = groups[i]
                    .iter()
                    .flat_map(|&a| groups[j].iter().map(move |&b| (a, b)))
                    .map(|(a, b)| sim[a][b])
                    .sum();
                let avg = total / (groups[i].len() * groups[j].len()) as f32;
                if avg >= threshold && best.is_none_or(|(_, _, s)| avg > s) {
                    best = Some((i, j, avg));
                }
            }
        }
        let Some((i, j, _)) = best else { return groups };
        let merged = groups.remove(j);
        groups[i].extend(merged);
    }
}

/// Splits speakers whose turns hold two clearly different voices (see above).
/// `voiceprint` returns the speaker embedding of 16 kHz audio, or None.
pub fn split_mixed_speakers(
    turns: Vec<SpeakerTurn>,
    pcm: &[f32],
    voiceprint: &mut dyn FnMut(&[f32]) -> Option<Vec<f32>>,
) -> Vec<SpeakerTurn> {
    // Every piece, with the index of the turn it was cut from.
    let (mut pieces, turn_of): (Vec<SpeakerTurn>, Vec<usize>) = turns
        .iter()
        .enumerate()
        .flat_map(|(n, t)| {
            pause_pieces(pcm, t).into_iter().map(move |(s, e)| {
                (
                    SpeakerTurn {
                        start_ms: s,
                        end_ms: e,
                        speaker: t.speaker,
                    },
                    n,
                )
            })
        })
        .unzip();
    let mut next_speaker = count_speakers(&turns);
    let mut changed = false;
    for speaker in 0..count_speakers(&turns) {
        let mine: Vec<usize> = (0..pieces.len()).filter(|&i| pieces[i].speaker == speaker).collect();
        let printed: Vec<(usize, Vec<f32>)> = mine
            .iter()
            .filter(|&&i| pieces[i].end_ms - pieces[i].start_ms >= VOICEPRINT_PIECE_MS)
            .filter_map(|&i| {
                let p = &pieces[i];
                let audio = &pcm[(p.start_ms * 16) as usize..((p.end_ms * 16) as usize).min(pcm.len())];
                voiceprint(audio).filter(|e| !e.is_empty()).map(|e| (i, e))
            })
            .collect();
        if printed.len() < 2 {
            continue;
        }
        let sim: Vec<Vec<f32>> = printed
            .iter()
            .map(|(_, a)| {
                printed
                    .iter()
                    .map(|(_, b)| crate::meetings::speaker_embedding::cosine_similarity(a, b))
                    .collect()
            })
            .collect();
        let speech = |g: &[usize]| {
            g.iter()
                .map(|&k| pieces[printed[k].0].end_ms - pieces[printed[k].0].start_ms)
                .sum::<u64>()
        };
        let mut groups = group_by_similarity(&sim, SAME_VOICE_SIMILARITY);
        groups.sort_by_key(|g| std::cmp::Reverse(speech(g)));
        // Small leftovers are not another person: they join the closest voice.
        let (mut big, mut small) = (Vec::new(), Vec::new());
        for (n, g) in groups.into_iter().enumerate() {
            if n == 0 || speech(&g) >= MIN_SPLIT_SPEECH_MS {
                big.push(g)
            } else {
                small.push(g)
            }
        }
        if big.len() < 2 {
            continue;
        }
        let mut groups = big;
        for g in small {
            let avg = |h: &Vec<usize>| {
                g.iter()
                    .flat_map(|&a| h.iter().map(move |&b| (a, b)))
                    .map(|(a, b)| sim[a][b])
                    .sum::<f32>()
                    / (g.len() * h.len()) as f32
            };
            let target = (0..groups.len())
                .max_by(|&x, &y| avg(&groups[x]).total_cmp(&avg(&groups[y])))
                .unwrap();
            groups[target].extend(g);
        }
        // Each voice's pieces get its speaker. A shorter piece takes, in order:
        // a clear voiceprint match; the one voice of the rest of its own
        // turn (a sentence cut at a comma); the closest printed piece in time.
        let mut voice_of: Vec<(usize, u64, u64, usize)> = Vec::new(); // (turn, start, end, speaker)
        for (n, g) in groups.iter().enumerate() {
            let id = if n == 0 { speaker } else { next_speaker + n - 1 };
            for &k in g {
                let i = printed[k].0;
                pieces[i].speaker = id;
                voice_of.push((turn_of[i], pieces[i].start_ms, pieces[i].end_ms, id));
            }
        }
        let centroids: Vec<Vec<f32>> = groups
            .iter()
            .map(|g| {
                let mut c = vec![0.0; printed[g[0]].1.len()];
                for &k in g {
                    c.iter_mut().zip(&printed[k].1).for_each(|(a, b)| *a += b);
                }
                c
            })
            .collect();
        for &i in &mine {
            if printed.iter().any(|(j, _)| *j == i) {
                continue;
            }
            let p = pieces[i];
            let own: std::collections::BTreeSet<usize> =
                voice_of.iter().filter(|v| v.0 == turn_of[i]).map(|v| v.3).collect();
            if p.end_ms - p.start_ms >= MATCH_PIECE_MS {
                let audio = &pcm[(p.start_ms * 16) as usize..((p.end_ms * 16) as usize).min(pcm.len())];
                if let Some(e) = voiceprint(audio).filter(|e| !e.is_empty()) {
                    let mut sims: Vec<(f32, usize)> = centroids
                        .iter()
                        .enumerate()
                        .map(|(n, c)| (crate::meetings::speaker_embedding::cosine_similarity(&e, c), n))
                        .collect();
                    sims.sort_by(|a, b| b.0.total_cmp(&a.0));
                    if sims.len() < 2 || sims[0].0 - sims[1].0 >= MATCH_MARGIN {
                        let best = sims[0].1;
                        pieces[i].speaker = if best == 0 { speaker } else { next_speaker + best - 1 };
                        continue;
                    }
                }
            }
            if own.len() == 1 {
                pieces[i].speaker = *own.first().unwrap();
                continue;
            }
            let gap = |&(_, s, e, _): &(usize, u64, u64, usize)| {
                if e <= p.start_ms {
                    p.start_ms - e
                } else {
                    s.saturating_sub(p.end_ms)
                }
            };
            if let Some(&(_, _, _, id)) = voice_of.iter().min_by_key(|v| (v.0 != turn_of[i], gap(v))) {
                pieces[i].speaker = id;
            }
        }
        log::info!(
            "[DIARIZE] Voiceprints split speaker {} into {} voices",
            speaker + 1,
            groups.len()
        );
        next_speaker += groups.len() - 1;
        changed = true;
    }
    if !changed {
        return turns;
    }
    // The pieces only say who is speaking. Each turn keeps all of its time, so
    // quiet speech between them is still transcribed.
    let mut pieces = pieces.into_iter().zip(turn_of).peekable();
    let mut out = Vec::new();
    for (n, turn) in turns.iter().enumerate() {
        let own = std::iter::from_fn(|| pieces.next_if(|(_, of)| *of == n).map(|(p, _)| p));
        out.extend(share_turn(turn, own));
    }
    tidy_turns_with_order(out).0
}

/// Divides `turn` among the voices of its `pieces`, in order: it changes hands
/// midway through the pause between two voices.
fn share_turn(turn: &SpeakerTurn, pieces: impl Iterator<Item = SpeakerTurn>) -> Vec<SpeakerTurn> {
    let mut parts: Vec<SpeakerTurn> = Vec::new();
    for piece in pieces {
        match parts.last_mut() {
            Some(last) if last.speaker == piece.speaker => last.end_ms = piece.end_ms,
            Some(last) => {
                let cut = (last.end_ms + piece.start_ms) / 2;
                last.end_ms = cut;
                parts.push(SpeakerTurn { start_ms: cut, ..piece });
            }
            None => parts.push(SpeakerTurn {
                start_ms: turn.start_ms,
                ..piece
            }),
        }
    }
    if let Some(last) = parts.last_mut() {
        last.end_ms = turn.end_ms;
    }
    // A part too short to stand as a turn would be dropped as a fragment: its
    // time goes to the neighbour.
    let mut kept: Vec<SpeakerTurn> = Vec::new();
    for part in parts {
        match kept.last_mut() {
            Some(last) if part.end_ms - part.start_ms < MIN_TURN_MS => last.end_ms = part.end_ms,
            Some(last) if last.end_ms - last.start_ms < MIN_TURN_MS => {
                *last = SpeakerTurn {
                    start_ms: last.start_ms,
                    ..part
                }
            }
            _ => kept.push(part),
        }
    }
    kept
}

fn count_speakers(turns: &[SpeakerTurn]) -> usize {
    turns.iter().map(|t| t.speaker + 1).max().unwrap_or(0)
}

mod neural_worker;

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
pub(crate) use neural_worker::diarize_and_refine_with_worker;
#[cfg(test)]
use neural_worker::parse_refine_arg;
pub use neural_worker::run_worker;
#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
use neural_worker::{isolated_diarization, read_pcm, write_pcm, BLOCK_SAMPLES};

#[cfg(test)]
mod tests;
