//! Joining two transcripts that overlap, without repeating words.

/// Only the punctuation Whisper glues to a chunk edge; not '+' or '#', so
/// "C++" and "C#" are not the same word.
pub(super) fn is_edge_punctuation(c: char) -> bool {
    matches!(c, ',' | '.' | '!' | '?' | ';' | ':' | '"' | '\'' | '(' | ')')
}

pub(super) fn normalize_merge_word(word: &str) -> String {
    word.trim_matches(is_edge_punctuation)
        .chars()
        .flat_map(|c| c.to_lowercase())
        .collect()
}

pub(crate) fn append_transcript_with_word_overlap(base: &mut String, next: &str) {
    let next = next.trim();
    if next.is_empty() {
        return;
    }
    if base.trim().is_empty() {
        base.push_str(next);
        return;
    }

    let base_words: Vec<&str> = base.split_whitespace().collect();
    let next_words: Vec<&str> = next.split_whitespace().collect();
    let (base_cut, next_skip, overlap) = seam_overlap(&base_words, &next_words);

    if overlap == 0 && base.trim_end().ends_with(is_unspaced) && next.starts_with(is_unspaced) {
        append_unspaced(base, next);
        return;
    }
    if overlap > 0 {
        // Prefer the later window's punctuation at the seam: it heard the
        // continuation, whereas the first window may have invented a full stop.
        // Keep the earlier window's word itself: when it is the later window's
        // first word, that window capitalized it as a sentence start.
        let base_end = base_words.len() - base_cut;
        let ours = base_words[base_end - 1].trim_end_matches(is_edge_punctuation);
        let theirs = next_words[next_skip + overlap - 1];
        let seam_word = format!(
            "{ours}{}",
            &theirs[theirs.trim_end_matches(is_edge_punctuation).len()..]
        );
        *base = base_words[..base_end - 1]
            .iter()
            .copied()
            .chain(std::iter::once(seam_word.as_str()))
            .collect::<Vec<_>>()
            .join(" ");
    }
    let remainder = next_words[next_skip + overlap..].join(" ");
    if !remainder.is_empty() {
        if !base.is_empty() && !base.ends_with(char::is_whitespace) {
            base.push(' ');
        }
        base.push_str(&remainder);
    }
}

/// A character of a script written without spaces between words (Chinese,
/// Japanese, Thai, Lao, Khmer, Burmese), its punctuation included.
pub(super) fn is_unspaced(c: char) -> bool {
    matches!(u32::from(c),
        0x0E00..=0x0EFF | 0x1000..=0x109F | 0x1780..=0x17FF | 0x3000..=0x30FF | 0x31F0..=0x31FF
        | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF01..=0xFF9F | 0x20000..=0x3FFFF)
}

/// Joins two windows written without spaces: there are no words to compare, so
/// the characters are, and nothing goes between them. The windows share a
/// couple of seconds, up to about 40 characters. As in `seam_overlap`, a piece
/// of a character's word may be cut off at either edge, and then more has to match.
pub(super) fn append_unspaced(base: &mut String, next: &str) {
    const LONGEST: usize = 40;
    // Letters only: (where it ends in `base`, where it starts in `next`).
    let letters =
        |text: &str| -> Vec<(usize, char)> { text.char_indices().filter(|(_, c)| c.is_alphanumeric()).collect() };
    let (ours, theirs) = (letters(base), letters(next));
    let same = |base_end: usize, next_start: usize, n: usize| {
        ours[base_end - n..base_end]
            .iter()
            .zip(&theirs[next_start..next_start + n])
            .all(|(a, b)| a.1 == b.1)
    };
    let mut best = (0, 0, 0);
    for base_cut in 0..=2usize.min(ours.len()) {
        for next_skip in 0..=2usize.min(theirs.len()) {
            let base_end = ours.len() - base_cut;
            let max = base_end.min(theirs.len() - next_skip).min(LONGEST);
            let min = if base_cut + next_skip > 0 { 4 } else { 2 };
            if let Some(n) = (min..=max).rev().find(|&n| same(base_end, next_skip, n)) {
                if n > best.2 {
                    best = (base_cut, next_skip, n);
                }
            }
        }
    }
    let (base_cut, next_skip, overlap) = best;
    if overlap == 0 {
        base.truncate(base.trim_end().len());
        base.push_str(next);
        return;
    }
    // The shared part is taken from the later window: its punctuation heard
    // what comes after.
    base.truncate(ours[ours.len() - base_cut - overlap].0);
    base.push_str(&next[theirs[next_skip].0..]);
}

/// Where two windows' transcripts overlap: (words to drop from the end of
/// `base`, words to skip at the start of `next`, overlapping words). Windows
/// overlap by a couple of seconds, and the word a window starts or ends inside
/// comes out as a fragment ("orrow" for "tomorrow"), so an exact tail/head match
/// fails and the overlap was written twice. A fragment at either edge may be
/// skipped; then at least two words must match, so a single repeated word
/// ("no" … "no") is not mistaken for overlap.
pub(super) fn seam_overlap(base: &[&str], next: &[&str]) -> (usize, usize, usize) {
    let matches = |base_end: usize, next_start: usize, n: usize| {
        base[base_end - n..base_end]
            .iter()
            .zip(&next[next_start..next_start + n])
            .all(|(a, b)| normalize_merge_word(a) == normalize_merge_word(b))
    };
    let mut best = (0, 0, 0);
    for base_cut in 0..=1usize.min(base.len()) {
        for next_skip in 0..=2usize.min(next.len()) {
            let base_end = base.len() - base_cut;
            let max = base_end.min(next.len() - next_skip).min(12);
            let min = if base_cut + next_skip > 0 { 2 } else { 1 };
            if let Some(n) = (min..=max).rev().find(|&n| matches(base_end, next_skip, n)) {
                // Longest overlap wins; on a tie, the fewest skipped words.
                if n > best.2 {
                    best = (base_cut, next_skip, n);
                }
            }
        }
    }
    best
}
