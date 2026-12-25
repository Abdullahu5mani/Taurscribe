//! Transcribes moments where two people talk at once, each as their own line.
//!
//! The diarizer reports overlapping speech, but turns are tidied so each moment
//! belongs to one speaker (`neural_diarizer::tidy_turns`), and the second voice's
//! words are lost or mixed into the first speaker's text. [`add_overlap_lines`]:
//!
//! 1. maps the diarizer's raw (untidied) segments onto the meeting's final
//!    speakers by shared talk time, and finds two-speaker overlaps in them;
//! 2. separates only those regions (plus a little context) with the bundled
//!    separator (`voice_separation`);
//! 3. gives each separated stream to one of the two speakers by comparing its
//!    voiceprint with voiceprints taken from that speaker's non-overlapped turns;
//! 4. transcribes each stream and puts it in the transcript as that speaker's
//!    own short turn: the speaker who held the moment keeps their separated
//!    words in place of that stretch of their turn (the rest of the turn is
//!    transcribed again around it), and the other speaker gets a turn of their
//!    own, starting where they started talking.
//!
//! On AMI's 16 test meetings this took word errors inside detected overlaps
//! from 84.7% to 52.9% with the speaker required to be right
//! (`training/separation/score_ami_overlap.py`). A region is left as it was when
//! the voiceprints do not tell the streams apart, when a third speaker's turn
//! touches it, when a speaker has too little clean speech for a voiceprint, or
//! when a speaker whose turn would be cut gets no line back. Words are never
//! dropped to make the speakers tidier. The recording itself is never changed.
use crate::meetings::diarization::DiarizedTurn;
use crate::meetings::neural_diarizer::SpeakerTurn;
use crate::meetings::speaker_embedding::cosine_similarity;

/// Overlaps shorter than this are left alone (backchannels, turn hand-offs).
pub const MIN_OVERLAP_MS: u64 = 600;
/// Context separated on each side of an overlap, to help the separator.
const CONTEXT_MS: u64 = 1_000;
/// Speech kept on each side of an overlap when transcribing a separated stream.
/// The context beyond it is already in the meeting transcript.
const ASR_PAD_MS: u64 = 250;
/// Shortest input given to the recognizer (shorter spans are padded with silence).
const MIN_ASR_MS: u64 = 400;
/// Overlaps closer than this are handled as one region.
const MERGE_GAP_MS: u64 = 300;
/// Minimum clean speech (outside overlaps) to build a speaker's voiceprint.
const MIN_VOICEPRINT_MS: u64 = 3_000;
/// Most audio used per voiceprint.
const MAX_VOICEPRINT_MS: u64 = 20_000;
/// Required lead of the chosen stream-to-speaker assignment over the swapped one
/// (sum of two cosine similarities).
pub const MIN_ASSIGNMENT_MARGIN: f32 = 0.15;
/// A separated stream this much quieter than the mixture (dB, over the span that
/// is transcribed) holds no speech; the recognizer would invent words for it
/// ("thank you"). On AMI, -20 dB dropped those without losing real words.
pub const SILENT_STREAM_DB: f32 = -20.0;
/// Pieces of a turn shorter than this, left next to an overlap, are shorter
/// than any spoken word and are not transcribed again.
const MIN_PIECE_MS: u64 = 100;

/// Time (ms) when two different speakers talk at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlapRegion {
    pub start_ms: u64,
    pub end_ms: u64,
    /// The two speakers, lower id first.
    pub speakers: [usize; 2],
}

/// One speaker's words in an overlap, from a separated stream.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlapLine {
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker: usize,
    pub text: String,
    /// Cosine similarity between the stream and the speaker's voiceprint.
    pub similarity: f32,
    /// Loudness of the stream relative to the mixture over the transcribed
    /// span, in dB (see [`SILENT_STREAM_DB`]).
    pub level_db: f32,
}

/// Two-speaker overlaps in raw diarizer segments, merged and filtered by length.
/// Regions where three or more speakers overlap are skipped: the separator only
/// splits two voices.
pub fn find_overlaps(raw: &[SpeakerTurn]) -> Vec<OverlapRegion> {
    find_overlaps_min(raw, MIN_OVERLAP_MS)
}

/// [`find_overlaps`] keeping overlaps of at least `min_ms` (for measuring
/// other minimums; the app uses [`MIN_OVERLAP_MS`]).
pub fn find_overlaps_min(raw: &[SpeakerTurn], min_ms: u64) -> Vec<OverlapRegion> {
    // Sweep over segment boundaries, tracking who is talking.
    let mut events: Vec<(u64, bool, usize)> = Vec::new();
    for turn in raw.iter().filter(|t| t.end_ms > t.start_ms) {
        events.push((turn.start_ms, true, turn.speaker));
        events.push((turn.end_ms, false, turn.speaker));
    }
    // Ends before starts at the same time, so touching segments do not overlap.
    events.sort_by_key(|&(time, is_start, speaker)| (time, is_start, speaker));
    let mut active: std::collections::BTreeMap<usize, usize> = Default::default();
    let mut regions: Vec<OverlapRegion> = Vec::new();
    let mut previous_time = 0u64;
    for (time, is_start, speaker) in events {
        if time > previous_time && active.len() == 2 {
            let mut ids = active.keys().copied();
            let speakers = [ids.next().unwrap(), ids.next().unwrap()];
            match regions.last_mut() {
                Some(last) if last.speakers == speakers && previous_time <= last.end_ms + MERGE_GAP_MS => {
                    last.end_ms = time
                }
                _ => regions.push(OverlapRegion {
                    start_ms: previous_time,
                    end_ms: time,
                    speakers,
                }),
            }
        }
        if is_start {
            *active.entry(speaker).or_default() += 1;
        } else if let Some(count) = active.get_mut(&speaker) {
            *count -= 1;
            if *count == 0 {
                active.remove(&speaker);
            }
        }
        previous_time = time;
    }
    regions.retain(|r| r.end_ms - r.start_ms >= min_ms);
    regions
}

fn ms_to_sample(ms: u64, len: usize) -> usize {
    ((ms as usize).saturating_mul(16)).min(len)
}

/// Audio of `speaker` outside every overlap, up to [`MAX_VOICEPRINT_MS`].
/// `None` when there is less than [`MIN_VOICEPRINT_MS`] of it.
pub fn clean_speech(
    pcm: &[f32],
    turns: &[SpeakerTurn],
    overlaps: &[OverlapRegion],
    speaker: usize,
) -> Option<Vec<f32>> {
    let mut audio = Vec::new();
    let limit = ms_to_sample(MAX_VOICEPRINT_MS, usize::MAX);
    for turn in turns.iter().filter(|t| t.speaker == speaker) {
        // Cut the overlaps out of the turn.
        let mut pieces = vec![(turn.start_ms, turn.end_ms)];
        for overlap in overlaps {
            pieces = pieces
                .into_iter()
                .flat_map(|(a, b)| {
                    let (s, e) = (
                        overlap.start_ms.saturating_sub(CONTEXT_MS / 4),
                        overlap.end_ms + CONTEXT_MS / 4,
                    );
                    if e <= a || s >= b {
                        vec![(a, b)]
                    } else {
                        vec![(a, s.max(a)), (e.min(b), b)]
                    }
                })
                .filter(|(a, b)| b > a)
                .collect();
        }
        for (a, b) in pieces {
            let (a, b) = (ms_to_sample(a, pcm.len()), ms_to_sample(b, pcm.len()));
            audio.extend_from_slice(&pcm[a..b]);
            if audio.len() >= limit {
                audio.truncate(limit);
                return Some(audio);
            }
        }
    }
    (audio.len() >= ms_to_sample(MIN_VOICEPRINT_MS, usize::MAX)).then_some(audio)
}

/// Which stream is which speaker: `Some(true)` keeps the order (stream 0 is
/// `speakers[0]`), `Some(false)` swaps it, `None` when it is not clear.
/// `similarity[s][k]` is stream `s` against speaker `k`'s voiceprint.
pub fn assign_streams(similarity: [[f32; 2]; 2]) -> Option<bool> {
    let keep = similarity[0][0] + similarity[1][1];
    let swap = similarity[0][1] + similarity[1][0];
    if !(keep.is_finite() && swap.is_finite()) || (keep - swap).abs() < MIN_ASSIGNMENT_MARGIN {
        return None;
    }
    Some(keep > swap)
}

/// Splits 16 kHz audio into two voices (see `voice_separation::Separator`).
pub type Separate<'a> = &'a mut dyn FnMut(&[f32]) -> Result<[Vec<f32>; 2], String>;
/// Returns a voiceprint for 16 kHz audio, if one can be made.
pub type Embed<'a> = &'a mut dyn FnMut(&[f32]) -> Option<Vec<f32>>;
/// Transcribes 16 kHz audio with the meeting's speech model.
pub type Transcribe<'a> = &'a mut dyn FnMut(&[f32]) -> Result<String, String>;

fn rms(audio: &[f32]) -> f32 {
    (audio.iter().map(|v| v * v).sum::<f32>() / audio.len().max(1) as f32).sqrt()
}

/// Separate, assign and transcribe one overlap. `voiceprints` are the two
/// speakers' voiceprints (same order as `region.speakers`).
pub fn transcribe_overlap(
    pcm: &[f32],
    region: &OverlapRegion,
    separate: Separate,
    voiceprints: [&[f32]; 2],
    embed: Embed,
    transcribe: Transcribe,
) -> Result<Option<[OverlapLine; 2]>, String> {
    let start = ms_to_sample(region.start_ms.saturating_sub(CONTEXT_MS), pcm.len());
    let end = ms_to_sample(region.end_ms + CONTEXT_MS, pcm.len());
    if end <= start {
        return Ok(None);
    }
    let streams = separate(&pcm[start..end])?;
    // Voiceprints from the overlap itself (plus context), where both talk.
    let mut similarity = [[0.0f32; 2]; 2];
    for (s, stream) in streams.iter().enumerate() {
        let Some(print) = embed(stream) else { return Ok(None) };
        for (k, reference) in voiceprints.iter().enumerate() {
            similarity[s][k] = cosine_similarity(&print, reference);
        }
    }
    let Some(keep) = assign_streams(similarity) else {
        return Ok(None);
    };
    let order = if keep { [0, 1] } else { [1, 0] };
    let (from, to) = asr_span(region, start, end - start);
    let mixture = rms(&pcm[start + from..start + to]).max(1e-9);
    let mut lines = Vec::with_capacity(2);
    for (k, &s) in order.iter().enumerate() {
        let level_db = 20.0 * (rms(&streams[s][from..to]).max(1e-9) / mixture).log10();
        let mut audio = streams[s][from..to].to_vec();
        audio.resize(audio.len().max(ms_to_sample(MIN_ASR_MS, usize::MAX)), 0.0);
        let text = transcribe(&audio)?.trim().to_string();
        lines.push(OverlapLine {
            start_ms: region.start_ms,
            end_ms: region.end_ms,
            speaker: region.speakers[k],
            text,
            similarity: similarity[s][k],
            level_db,
        });
    }
    let second = lines.pop().unwrap();
    let first = lines.pop().unwrap();
    Ok(Some([first, second]))
}

/// Samples of a separated stream (which starts at sample `stream_start` of the
/// meeting and is `stream_len` long) to transcribe: the overlap plus
/// [`ASR_PAD_MS`] each side, so context words are not transcribed twice.
fn asr_span(region: &OverlapRegion, stream_start: usize, stream_len: usize) -> (usize, usize) {
    let from = ms_to_sample(region.start_ms.saturating_sub(ASR_PAD_MS), usize::MAX).saturating_sub(stream_start);
    let to = ms_to_sample(region.end_ms + ASR_PAD_MS, usize::MAX).saturating_sub(stream_start);
    (from.min(stream_len), to.min(stream_len))
}

/// Raw diarizer segments relabelled with the meeting's final speakers: each raw
/// speaker becomes the final speaker it shares the most talk time with (the
/// final turns went through tidying, voiceprint splits and merges, and naming).
/// Raw speakers sharing no time with any final turn are dropped.
pub fn map_to_final(raw: &[SpeakerTurn], final_turns: &[SpeakerTurn]) -> Vec<SpeakerTurn> {
    let mut shared: std::collections::BTreeMap<(usize, usize), u64> = Default::default();
    for r in raw {
        for f in final_turns {
            let both = r.end_ms.min(f.end_ms).saturating_sub(r.start_ms.max(f.start_ms));
            if both > 0 {
                *shared.entry((r.speaker, f.speaker)).or_default() += both;
            }
        }
    }
    let mut best: std::collections::BTreeMap<usize, (u64, usize)> = Default::default();
    for (&(raw_speaker, final_speaker), &ms) in &shared {
        let entry = best.entry(raw_speaker).or_insert((0, final_speaker));
        if ms > entry.0 {
            *entry = (ms, final_speaker);
        }
    }
    raw.iter()
        .filter_map(|r| best.get(&r.speaker).map(|&(_, speaker)| SpeakerTurn { speaker, ..*r }))
        .collect()
}

/// What [`add_overlap_lines`] did, for the log.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OverlapReport {
    /// Two-speaker overlaps found.
    pub regions: usize,
    /// Overlaps whose separated lines replaced the transcript there.
    pub used: usize,
    /// Separated lines added (silent streams are dropped).
    pub lines: usize,
}

/// The tools [`add_overlap_lines`] needs: the separator, the voiceprint model
/// and the meeting's speech model, all on 16 kHz audio.
pub struct OverlapTools<'a> {
    pub separate: Separate<'a>,
    pub embed: Embed<'a>,
    pub transcribe: Transcribe<'a>,
}

/// Rewrites a meeting's turns so two-speaker overlaps read as each speaker's
/// own line (see the module docs). `pcm` is the meeting's 16 kHz audio, the
/// same audio the turns and `raw` (the diarizer's untidied segments) describe.
/// Turns not touching a used overlap are returned unchanged.
pub fn add_overlap_lines(
    turns: Vec<DiarizedTurn>,
    pcm: &[f32],
    raw: &[SpeakerTurn],
    tools: &mut OverlapTools,
) -> Result<(Vec<DiarizedTurn>, OverlapReport), String> {
    // Final speakers, numbered by first appearance.
    let mut ids: Vec<&str> = Vec::new();
    for t in &turns {
        if !ids.contains(&t.speaker_id.as_str()) {
            ids.push(&t.speaker_id);
        }
    }
    let final_turns: Vec<SpeakerTurn> = turns
        .iter()
        .map(|t| SpeakerTurn {
            start_ms: t.start_ms,
            end_ms: t.end_ms,
            speaker: ids.iter().position(|id| *id == t.speaker_id).unwrap(),
        })
        .collect();
    let overlaps = find_overlaps(&map_to_final(raw, &final_turns));
    let mut report = OverlapReport {
        regions: overlaps.len(),
        ..Default::default()
    };
    let audio_ms = pcm.len() as u64 / 16;
    let mut prints: std::collections::HashMap<usize, Option<Vec<f32>>> = Default::default();
    // (span start, span end, the region, its lines kept)
    let mut used: Vec<(u64, u64, OverlapRegion, Vec<OverlapLine>)> = Vec::new();
    for region in &overlaps {
        crate::meetings::meeting_job::check_current()?;
        let (span_start, span_end) = (
            region.start_ms.saturating_sub(ASR_PAD_MS),
            (region.end_ms + ASR_PAD_MS).min(audio_ms),
        );
        if used.last().is_some_and(|last| span_start < last.1) {
            continue;
        }
        // Only the two speakers may hold the stretch being replaced.
        let touching = final_turns
            .iter()
            .filter(|t| t.start_ms < span_end && t.end_ms > span_start);
        let mut any = false;
        let mut only_these = true;
        for t in touching {
            any = true;
            only_these &= region.speakers.contains(&t.speaker);
        }
        if !any || !only_these {
            continue;
        }
        let mut voiceprints = Vec::with_capacity(2);
        for speaker in region.speakers {
            let print = prints.entry(speaker).or_insert_with(|| {
                clean_speech(pcm, &final_turns, &overlaps, speaker).and_then(|audio| (tools.embed)(&audio))
            });
            voiceprints.extend(print.clone());
        }
        if voiceprints.len() < 2 {
            continue;
        }
        let Some(lines) = transcribe_overlap(
            pcm,
            region,
            &mut *tools.separate,
            [&voiceprints[0], &voiceprints[1]],
            &mut *tools.embed,
            &mut *tools.transcribe,
        )?
        else {
            continue;
        };
        let audible = |l: &OverlapLine| l.level_db >= SILENT_STREAM_DB;
        // Sound the recognizer makes nothing of is lost words, not silence.
        if lines.iter().any(|l| audible(l) && l.text.is_empty()) {
            continue;
        }
        let kept: Vec<OverlapLine> = lines.into_iter().filter(|l| audible(l)).collect();
        // The stretch is cut out of every turn in it, so each of those speakers
        // needs a line to put back.
        let everyone_has_a_line = final_turns
            .iter()
            .filter(|t| t.start_ms < span_end && t.end_ms > span_start)
            .all(|t| kept.iter().any(|l| l.speaker == t.speaker));
        if !everyone_has_a_line {
            continue;
        }
        used.push((span_start, span_end, *region, kept));
    }
    if used.is_empty() {
        return Ok((turns, report));
    }

    let mut out: Vec<DiarizedTurn> = Vec::with_capacity(turns.len() + used.len() * 3);
    for turn in &turns {
        let cuts: Vec<(u64, u64)> = used
            .iter()
            .filter(|u| u.0 < turn.end_ms && u.1 > turn.start_ms)
            .map(|u| (u.0, u.1))
            .collect();
        if cuts.is_empty() {
            out.push(turn.clone());
            continue;
        }
        // The rest of the turn, around the replaced stretches, from the recording.
        let mut from = turn.start_ms;
        let mut pieces = Vec::new();
        for (s, e) in cuts.iter().copied().chain([(turn.end_ms, turn.end_ms)]) {
            if s > from {
                pieces.push((from, s.min(turn.end_ms)));
            }
            from = from.max(e);
        }
        for (s, e) in pieces.into_iter().filter(|(s, e)| e - s >= MIN_PIECE_MS) {
            crate::meetings::meeting_job::check_current()?;
            // Prepared as the whole turn was: a quiet speaker brought up, and a
            // brief reply padded with silence to the recognizer's minimum.
            let piece = &pcm[ms_to_sample(s, pcm.len())..ms_to_sample(e, pcm.len())];
            let mut audio = crate::audio::audio_preprocess::balance_turn_level(piece);
            audio.resize(audio.len().max(ms_to_sample(MIN_ASR_MS, usize::MAX)), 0.0);
            let text = (tools.transcribe)(&audio)?;
            // Given mostly silence, the recognizer says "you" or "thank you".
            let invented = e - s < MIN_ASR_MS
                && crate::meetings::diarization::is_stock_phrase(&text)
                && crate::audio::denoise::sustained_voice_ms(piece, 16_000).is_ok_and(|ms| ms == 0);
            if !text.trim().is_empty() && !invented {
                out.push(DiarizedTurn {
                    start_ms: s,
                    end_ms: e,
                    text: text.trim().to_string(),
                    ..turn.clone()
                });
            }
        }
    }
    for (span_start, span_end, region, lines) in &used {
        // The speaker who held the moment first, then the one who joined.
        let owner = final_turns
            .iter()
            .filter(|t| region.speakers.contains(&t.speaker))
            .max_by_key(|t| {
                t.end_ms
                    .min(region.end_ms)
                    .saturating_sub(t.start_ms.max(region.start_ms))
            })
            .map(|t| t.speaker);
        let mut lines = lines.clone();
        lines.sort_by_key(|l| Some(l.speaker) != owner);
        for line in lines {
            let template = turns
                .iter()
                .zip(&final_turns)
                .find(|(_, f)| f.speaker == line.speaker)
                .map(|(t, _)| t);
            let Some(template) = template else { continue };
            let start_ms = if Some(line.speaker) == owner {
                *span_start
            } else {
                region.start_ms.max(*span_start)
            };
            out.push(DiarizedTurn {
                start_ms,
                end_ms: *span_end,
                text: line.text,
                ..template.clone()
            });
            report.lines += 1;
        }
        report.used += 1;
    }
    out.sort_by_key(|t| t.start_ms);
    Ok((out, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(start_ms: u64, end_ms: u64, speaker: usize) -> SpeakerTurn {
        SpeakerTurn {
            start_ms,
            end_ms,
            speaker,
        }
    }

    #[test]
    fn finds_two_speaker_overlaps_and_ignores_short_ones() {
        let raw = [t(0, 5_000, 0), t(4_000, 9_000, 1), t(8_800, 12_000, 0)];
        // 4.0-5.0 s is long enough; 8.8-9.0 s is a hand-off.
        assert_eq!(
            find_overlaps(&raw),
            vec![OverlapRegion {
                start_ms: 4_000,
                end_ms: 5_000,
                speakers: [0, 1]
            }]
        );
        assert!(
            find_overlaps(&[t(0, 1_000, 0), t(1_000, 2_000, 1)]).is_empty(),
            "touching is not overlapping"
        );
    }

    #[test]
    fn overlaps_are_merged_per_pair_and_three_way_talk_is_skipped() {
        // Speaker 1 overlaps speaker 0 twice with a short gap: one region.
        let raw = [t(0, 10_000, 0), t(2_000, 3_000, 1), t(3_200, 4_000, 1)];
        assert_eq!(
            find_overlaps(&raw),
            vec![OverlapRegion {
                start_ms: 2_000,
                end_ms: 4_000,
                speakers: [0, 1]
            }]
        );
        // Three at once, then two: only the two-speaker part counts.
        let raw = [t(0, 6_000, 2), t(1_000, 6_000, 0), t(1_000, 3_000, 1)];
        assert_eq!(
            find_overlaps(&raw),
            vec![OverlapRegion {
                start_ms: 3_000,
                end_ms: 6_000,
                speakers: [0, 2]
            }]
        );
        // Same speaker in two segments is not an overlap.
        assert!(find_overlaps(&[t(0, 5_000, 3), t(1_000, 4_000, 3)]).is_empty());
    }

    #[test]
    fn only_the_overlap_and_a_short_pad_are_transcribed() {
        let region = OverlapRegion {
            start_ms: 10_000,
            end_ms: 11_000,
            speakers: [0, 1],
        };
        // The stream starts 1 s before the overlap (the separation context).
        let start = 16 * 9_000;
        assert_eq!(asr_span(&region, start, 16 * 3_000), (16 * 750, 16 * 2_250));
        // Near the start of the meeting the context is shorter.
        let early = OverlapRegion {
            start_ms: 100,
            end_ms: 900,
            speakers: [0, 1],
        };
        assert_eq!(asr_span(&early, 0, 16 * 1_900), (0, 16 * 1_150));
        // Never past the end of the stream.
        assert_eq!(asr_span(&region, start, 16 * 1_500), (16 * 750, 16 * 1_500));
    }

    #[test]
    fn assignment_needs_a_clear_margin() {
        assert_eq!(assign_streams([[0.8, 0.2], [0.1, 0.7]]), Some(true));
        assert_eq!(assign_streams([[0.2, 0.8], [0.7, 0.1]]), Some(false));
        assert_eq!(assign_streams([[0.50, 0.45], [0.48, 0.50]]), None);
        assert_eq!(assign_streams([[f32::NAN, 0.0], [0.0, 1.0]]), None);
    }

    #[test]
    fn clean_speech_excludes_overlaps_and_needs_enough_audio() {
        let pcm: Vec<f32> = (0..16 * 20_000).map(|i| i as f32).collect();
        let turns = [t(0, 6_000, 0), t(5_000, 7_000, 1)];
        let overlaps = find_overlaps(&turns);
        let audio = clean_speech(&pcm, &turns, &overlaps, 0).unwrap();
        // 0-4.75 s: the overlap at 5-6 s and 250 ms before it are removed.
        assert_eq!(audio.len(), 16 * 4_750);
        assert_eq!(audio.last().copied(), Some((16 * 4_750 - 1) as f32));
        // Speaker 1 has only 0.75 s of clean speech.
        assert!(clean_speech(&pcm, &turns, &overlaps, 1).is_none());
    }

    fn turn(speaker: &str, start_ms: u64, end_ms: u64, text: &str) -> DiarizedTurn {
        DiarizedTurn {
            speaker_id: speaker.into(),
            speaker_name: speaker.to_uppercase(),
            start_ms,
            end_ms,
            channel: 1,
            text: text.into(),
            snippet_path: Some(format!("{speaker}.wav")),
            candidate_snippets: Vec::new(),
            current_snippet_idx: 0,
        }
    }

    /// 15 s meeting: "a" talks 0-10 s (level 0.1), "b" says something 4-6 s
    /// over it (mixture 0.4) and talks alone 10-15 s (0.3).
    fn meeting() -> (Vec<f32>, Vec<DiarizedTurn>, Vec<SpeakerTurn>) {
        let mut pcm = vec![0.1f32; 16 * 15_000];
        pcm[16 * 4_000..16 * 6_000].fill(0.4);
        pcm[16 * 10_000..].fill(0.3);
        let turns = vec![
            turn("a", 0, 10_000, "mixed words"),
            turn("b", 10_000, 15_000, "b alone"),
        ];
        // The raw diarizer numbers its slots differently from the final turns.
        let raw = vec![t(0, 10_000, 7), t(4_000, 6_000, 3), t(10_000, 15_000, 3)];
        (pcm, turns, raw)
    }

    fn mean(audio: &[f32]) -> f32 {
        audio.iter().sum::<f32>() / audio.len().max(1) as f32
    }

    /// Voiceprints: level 0.05-0.2 is "a"; louder, or near silence, is "b".
    fn embed(audio: &[f32]) -> Option<Vec<f32>> {
        let level = mean(audio);
        Some(if (0.05..0.2).contains(&level) {
            vec![1.0, 0.0]
        } else {
            vec![0.0, 1.0]
        })
    }

    fn run(
        pcm: &[f32],
        turns: Vec<DiarizedTurn>,
        raw: &[SpeakerTurn],
        streams: [f32; 2],
    ) -> (Vec<DiarizedTurn>, OverlapReport) {
        let mut separate = |audio: &[f32]| -> Result<[Vec<f32>; 2], String> {
            Ok([vec![streams[0]; audio.len()], vec![streams[1]; audio.len()]])
        };
        let mut embed = embed;
        // The recognizer "says" the level of what it hears (silence-padded tails ignored).
        let mut transcribe = |audio: &[f32]| -> Result<String, String> {
            let voiced: Vec<f32> = audio.iter().copied().filter(|v| *v != 0.0).collect();
            Ok(format!("level {:.2}", mean(&voiced)))
        };
        let mut tools = OverlapTools {
            separate: &mut separate,
            embed: &mut embed,
            transcribe: &mut transcribe,
        };
        add_overlap_lines(turns, pcm, raw, &mut tools).unwrap()
    }

    #[test]
    fn raw_speakers_map_to_final_speakers_by_talk_time() {
        let raw = [
            t(0, 10_000, 7),
            t(4_000, 6_000, 3),
            t(10_000, 15_000, 3),
            t(20_000, 21_000, 9),
        ];
        let fin = [t(0, 10_000, 0), t(10_000, 15_000, 1)];
        // Slot 3 is mostly final speaker 1; slot 9 never meets a final turn.
        assert_eq!(
            map_to_final(&raw, &fin),
            vec![t(0, 10_000, 0), t(4_000, 6_000, 1), t(10_000, 15_000, 1)]
        );
    }

    #[test]
    fn an_overlap_becomes_each_speakers_own_line() {
        let (pcm, turns, raw) = meeting();
        let (out, report) = run(&pcm, turns, &raw, [0.11, 0.31]);
        assert_eq!(
            report,
            OverlapReport {
                regions: 1,
                used: 1,
                lines: 2
            }
        );
        let got: Vec<(&str, u64, u64, &str)> = out
            .iter()
            .map(|t| (t.speaker_id.as_str(), t.start_ms, t.end_ms, t.text.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                // "a" before the overlap, transcribed again from the recording.
                ("a", 0, 3_750, "level 0.10"),
                // The overlap: "a" keeps their separated words, "b" gets their own line.
                ("a", 3_750, 6_250, "level 0.11"),
                ("b", 4_000, 6_250, "level 0.31"),
                ("a", 6_250, 10_000, "level 0.10"),
                // Untouched turns keep their text.
                ("b", 10_000, 15_000, "b alone"),
            ]
        );
        // A new line keeps its speaker's name and clip.
        assert_eq!(
            (out[2].speaker_name.as_str(), out[2].snippet_path.as_deref()),
            ("B", Some("b.wav"))
        );
    }

    #[test]
    fn a_silent_stream_adds_no_line() {
        let (pcm, turns, raw) = meeting();
        // Stream 1 is ~52 dB below the mixture: the recognizer would invent words.
        let (out, report) = run(&pcm, turns, &raw, [0.11, 0.001]);
        assert_eq!((report.used, report.lines), (1, 1));
        assert!(out.iter().all(|t| t.speaker_id == "a" || t.text == "b alone"));
    }

    /// A quiet far speaker (one "word" per second, told apart by level) and a
    /// loud close one who comes in at 8 s. The separator is perfect and the
    /// recognizer writes what it hears.
    #[test]
    fn the_quieter_speakers_words_survive_an_overlap() {
        const RATE_MS: usize = 16;
        let len = 16_000 * RATE_MS;
        let (mut a, mut b) = (vec![0.0f32; len], vec![0.0f32; len]);
        for (i, sample) in a.iter_mut().enumerate().take(10_000 * RATE_MS) {
            *sample = 0.020 + 0.001 * (i / (1000 * RATE_MS)) as f32;
        }
        for v in &mut b[8_000 * RATE_MS..] {
            *v = 0.4;
        }
        let pcm: Vec<f32> = a.iter().zip(&b).map(|(x, y)| x + y).collect();
        let hear = |audio: &[f32]| -> String {
            let mut counts = std::collections::BTreeMap::<String, usize>::new();
            for &v in audio.iter().filter(|v| **v != 0.0) {
                let (a_level, b_heard) = if v >= 0.41 {
                    (Some(v - 0.4), true)
                } else if v > 0.1 {
                    (None, true)
                } else {
                    (Some(v), false)
                };
                if let Some(level) = a_level {
                    *counts
                        .entry(format!("a{}", ((level - 0.020) / 0.001).round() as i64))
                        .or_default() += 1;
                }
                if b_heard {
                    *counts.entry("b".into()).or_default() += 1;
                }
            }
            counts
                .into_iter()
                .filter(|(_, n)| *n >= 100 * RATE_MS)
                .map(|(w, _)| w)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let turns = vec![
            turn("a", 0, 10_000, "a0 a1 a2 a3 a4 a5 a6 a7 a8 a9"),
            turn("b", 10_000, 16_000, "b"),
        ];
        let raw = [t(0, 10_000, 0), t(8_000, 16_000, 1)];
        let base = pcm.as_ptr() as usize;
        let mut separate = |audio: &[f32]| -> Result<[Vec<f32>; 2], String> {
            let from = (audio.as_ptr() as usize - base) / std::mem::size_of::<f32>();
            Ok([
                a[from..from + audio.len()].to_vec(),
                b[from..from + audio.len()].to_vec(),
            ])
        };
        let mut embed = |audio: &[f32]| -> Option<Vec<f32>> {
            let loud = audio.iter().filter(|v| **v > 0.1).count();
            let quiet = audio.iter().filter(|v| **v > 0.0 && **v <= 0.1).count();
            Some(if quiet > loud { vec![1.0, 0.0] } else { vec![0.0, 1.0] })
        };
        let mut transcribe = |audio: &[f32]| -> Result<String, String> { Ok(hear(audio)) };
        let mut tools = OverlapTools {
            separate: &mut separate,
            embed: &mut embed,
            transcribe: &mut transcribe,
        };
        let (out, report) = add_overlap_lines(turns, &pcm, &raw, &mut tools).unwrap();
        let said: Vec<&str> = out
            .iter()
            .filter(|t| t.speaker_id == "a")
            .flat_map(|t| t.text.split_whitespace())
            .collect();
        let missing: Vec<String> = (0..10)
            .map(|n| format!("a{n}"))
            .filter(|w| !said.contains(&w.as_str()))
            .collect();
        assert!(missing.is_empty(), "{missing:?} are gone ({report:?}): {said:?}");
    }

    /// The recognizer gets nothing out of one separated stream: whoever it
    /// belongs to, the meeting keeps the words it had.
    #[test]
    fn a_stream_that_transcribes_empty_leaves_the_turns_alone() {
        let (pcm, turns, raw) = meeting();
        // 0.11 is the stream of "a", who holds the turn; 0.31 is "b", who joins.
        for silent_on in [0.11f32, 0.31] {
            let mut separate = |audio: &[f32]| -> Result<[Vec<f32>; 2], String> {
                Ok([vec![0.11; audio.len()], vec![0.31; audio.len()]])
            };
            let mut embed = embed;
            let mut transcribe = |audio: &[f32]| -> Result<String, String> {
                let voiced: Vec<f32> = audio.iter().copied().filter(|v| *v != 0.0).collect();
                Ok(if (mean(&voiced) - silent_on).abs() < 0.001 {
                    String::new()
                } else {
                    format!("level {:.2}", mean(&voiced))
                })
            };
            let mut tools = OverlapTools {
                separate: &mut separate,
                embed: &mut embed,
                transcribe: &mut transcribe,
            };
            let (out, report) = add_overlap_lines(turns.clone(), &pcm, &raw, &mut tools).unwrap();
            assert_eq!(report.used, 0, "{silent_on}");
            assert_eq!(
                out.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
                ["mixed words", "b alone"],
                "{silent_on}"
            );
        }
    }

    /// "b" answers over the end of "a"'s turn and goes on a moment longer:
    /// what is left of their turn after the overlap is 350 ms.
    #[test]
    fn the_end_of_a_short_reply_after_an_overlap_is_kept() {
        let mut pcm = vec![0.1f32; 16 * 16_000];
        pcm[16 * 8_000..16 * 10_000].fill(0.4);
        pcm[16 * 10_000..].fill(0.3);
        pcm[16 * 10_300..16 * 10_600].fill(0.29); // "sure"
        pcm[16 * 10_600..16 * 12_000].fill(0.0);
        let turns = vec![
            turn("a", 0, 10_000, "mixed words"),
            turn("b", 10_000, 10_600, "yes sure"),
            turn("b", 12_000, 16_000, "b alone"),
        ];
        let raw = [t(0, 10_000, 7), t(8_000, 10_600, 3), t(12_000, 16_000, 3)];
        let mut separate =
            |audio: &[f32]| -> Result<[Vec<f32>; 2], String> { Ok([vec![0.11; audio.len()], vec![0.31; audio.len()]]) };
        let mut embed = embed;
        let mut transcribe = |audio: &[f32]| -> Result<String, String> {
            assert!(audio.len() >= 16 * 400, "shorter than the recognizer takes");
            let voiced: Vec<f32> = audio.iter().copied().filter(|v| *v != 0.0).collect();
            // The piece is brought up in level like the turn it came from, so
            // "sure" is told apart by being the steady, short one.
            let short = voiced.len() <= 16 * 350;
            Ok(if short {
                "sure".into()
            } else {
                format!("level{:.1}", mean(&voiced))
            })
        };
        let mut tools = OverlapTools {
            separate: &mut separate,
            embed: &mut embed,
            transcribe: &mut transcribe,
        };
        let (out, report) = add_overlap_lines(turns, &pcm, &raw, &mut tools).unwrap();
        let shown: Vec<(&str, u64, u64, &str)> = out
            .iter()
            .map(|t| (t.speaker_id.as_str(), t.start_ms, t.end_ms, t.text.as_str()))
            .collect();
        assert_eq!(report.used, 1, "{shown:?}");
        assert!(shown.contains(&("b", 10_250, 10_600, "sure")), "{shown:?}");
    }

    /// Padding a few hundred milliseconds of silence invites "you" and "thank
    /// you" from the recognizer.
    #[test]
    fn a_silent_remainder_beside_an_overlap_adds_no_words() {
        let (mut pcm, mut turns, mut raw) = meeting();
        // "a" stops at 6.55 s: 300 ms of silence are left after the overlap.
        pcm[16 * 6_250..16 * 10_000].fill(0.0);
        turns[0].end_ms = 6_550;
        raw[0].end_ms = 6_550;
        let mut separate =
            |audio: &[f32]| -> Result<[Vec<f32>; 2], String> { Ok([vec![0.11; audio.len()], vec![0.31; audio.len()]]) };
        let mut embed = embed;
        let mut transcribe = |audio: &[f32]| -> Result<String, String> {
            let voiced: Vec<f32> = audio.iter().copied().filter(|v| *v != 0.0).collect();
            Ok(if voiced.is_empty() {
                "you".into()
            } else {
                "words".into()
            })
        };
        let mut tools = OverlapTools {
            separate: &mut separate,
            embed: &mut embed,
            transcribe: &mut transcribe,
        };
        let (out, report) = add_overlap_lines(turns, &pcm, &raw, &mut tools).unwrap();
        assert_eq!(report.used, 1);
        assert!(
            out.iter().all(|t| t.text != "you"),
            "{:?}",
            out.iter().map(|t| &t.text).collect::<Vec<_>>()
        );
    }

    #[test]
    fn unclear_streams_or_a_third_speaker_leave_the_turns_alone() {
        let (pcm, turns, raw) = meeting();
        // Both streams sound like "a": the voiceprints cannot tell them apart.
        let (out, report) = run(&pcm, turns.clone(), &raw, [0.11, 0.12]);
        assert_eq!((report.regions, report.used), (1, 0));
        assert_eq!(
            out.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            vec!["mixed words", "b alone"]
        );
        // A third speaker's turn inside the stretch that would be replaced.
        let mut turns = turns;
        turns.insert(1, turn("c", 5_000, 5_500, "c"));
        turns[0].end_ms = 5_000;
        turns.insert(2, turn("a", 5_500, 10_000, "more"));
        let (out, report) = run(&pcm, turns.clone(), &raw, [0.11, 0.31]);
        assert_eq!(report.used, 0);
        assert_eq!(out.len(), turns.len());
    }
}
