//! Spelling people's names right in meeting transcripts.
//!
//! Speech models spell an unfamiliar name the way it sounds ("Priyanca",
//! "Abdul la"). The app already knows many of the names a meeting is likely to
//! contain: the people in the Speaker Vault, names the user gave speakers in
//! earlier meetings, and the custom vocabulary. Those are passed to Whisper as
//! a hint before it transcribes a turn, and afterwards a word that sounds like
//! one of them and is spelled almost the same way is given its spelling. That
//! second step works for every model, including the CTC ones (Granite) that
//! can't take a text hint.
//!
//! Everyday words are never changed, so a name like "Will" or "Mark" doesn't
//! rewrite "will" or "mark".
use rusqlite::Connection;
use std::collections::HashSet;
use std::sync::OnceLock;

/// The most names gathered for one meeting.
const MAX_NAMES: usize = 200;
/// A name part shorter than this is too easy to confuse with ordinary words.
const MIN_LEN: usize = 4;

/// Placeholders the app itself gives speakers; never names.
const PLACEHOLDER_WORDS: &[&str] = &[
    "speaker",
    "speakers",
    "participant",
    "remote",
    "unknown",
    "guest",
    "caller",
    "callers",
    "host",
    "person",
    "voice",
    "everyone",
];

/// Everyday English words (the list the dictation review uses for the same
/// purpose, read from its source so there is one list).
fn common_words() -> &'static HashSet<String> {
    static WORDS: OnceLock<HashSet<String>> = OnceLock::new();
    WORDS.get_or_init(|| {
        const SOURCE: &str = include_str!("../../../src/dictation/learnedWords.ts");
        let start = SOURCE
            .find("const COMMON = new Set(`")
            .map(|i| i + "const COMMON = new Set(`".len());
        let list = start
            .and_then(|s| SOURCE[s..].find('`').map(|e| &SOURCE[s..s + e]))
            .unwrap_or("");
        list.split_whitespace().map(str::to_string).collect()
    })
}

fn is_common(word: &str) -> bool {
    common_words().contains(word)
}

/// English words (lowercase, sorted), from `scripts/make_english_words.sh`.
fn english_words() -> &'static [String] {
    static WORDS: OnceLock<Vec<String>> = OnceLock::new();
    WORDS.get_or_init(|| {
        use std::io::Read;
        const GZ: &[u8] = include_bytes!("../../resources/english_words.txt.gz");
        let mut text = String::new();
        if flate2::read::GzDecoder::new(GZ).read_to_string(&mut text).is_err() {
            log::warn!("[NAMES] Couldn't read the English word list");
            return Vec::new();
        }
        let mut words: Vec<String> = text.lines().map(str::to_string).collect();
        words.sort_unstable();
        words
    })
}

/// Whether `word` (lowercase) is an English word, or one with an ending
/// ("graces", "mining"), so it's never turned into a name.
fn is_english(word: &str) -> bool {
    let word = word.trim_end_matches("'s");
    let known =
        |w: &str| w.len() >= 3 && (is_common(w) || english_words().binary_search_by(|e| e.as_str().cmp(w)).is_ok());
    known(word)
        || ["s", "es", "ed", "d", "ing", "er", "ers", "ly", "ies"]
            .iter()
            .filter_map(|end| word.strip_suffix(end))
            .any(|stem| known(stem) || known(&format!("{stem}e")) || known(&format!("{stem}y")))
}

/// The names worth listening for, most relevant first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KnownNames {
    /// Whole names as the user wrote them ("Priyanka Shah").
    pub names: Vec<String>,
    /// Whether the user allows hinting the speech model (Settings → Text).
    pub hint_enabled: bool,
}

impl KnownNames {
    /// From the user's database and settings; empty when either is unavailable.
    pub fn load() -> Self {
        let (vocabulary, hint_enabled) = crate::dictation::context::load_custom_vocabulary_from_settings();
        let stored = crate::meetings::commands::meetings::open_connection()
            .map(|conn| stored_names(&conn))
            .unwrap_or_default();
        Self::from_parts(stored, vocabulary, hint_enabled)
    }

    pub fn from_parts(stored: Vec<String>, vocabulary: Vec<String>, hint_enabled: bool) -> Self {
        let mut seen = HashSet::new();
        let names = stored
            .into_iter()
            .chain(vocabulary)
            .map(|n| n.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|n| is_real_name(n))
            .filter(|n| seen.insert(n.to_lowercase()))
            .take(MAX_NAMES)
            .collect();
        Self { names, hint_enabled }
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// The hint Whisper is given before it transcribes a turn.
    pub fn prompt(&self) -> Option<String> {
        if !self.hint_enabled {
            return None;
        }
        crate::dictation::context::build_dynamic_prompt(&self.names, None)
    }

    /// `text` with near-miss spellings of the known names corrected.
    pub fn correct(&self, text: &str) -> String {
        correct_names(text, &self.names)
    }
}

/// Speaker Vault names (most recently heard first), then names the user gave
/// speakers in their recent meetings.
pub fn stored_names(conn: &Connection) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if let Ok(mut stmt) = conn.prepare("SELECT name FROM speaker_vault ORDER BY last_seen DESC, sample_count DESC") {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            names.extend(rows.flatten());
        }
    }
    if let Ok(mut stmt) = conn.prepare(
        "SELECT t.speaker_name FROM meeting_turns t JOIN meetings m ON m.id = t.meeting_id \
         WHERE t.speaker_id != 'background' GROUP BY t.speaker_name ORDER BY MAX(m.created_at) DESC LIMIT 400",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            names.extend(rows.flatten());
        }
    }
    names
}

/// Whether `name` is a person's name the user gave, rather than a placeholder
/// such as "Speaker 2", "You" or "Remote Participant".
fn is_real_name(name: &str) -> bool {
    let parts: Vec<String> = name.split_whitespace().map(|w| w.to_lowercase()).collect();
    if parts.is_empty() || parts.len() > 4 {
        return false;
    }
    if parts.iter().any(|p| PLACEHOLDER_WORDS.contains(&p.as_str())) {
        return false;
    }
    // At least one part long enough and unusual enough to be worth correcting.
    parts.iter().any(|p| {
        let letters = letters(p);
        letters.chars().count() >= MIN_LEN && !is_common(&letters)
    })
}

/// Lowercase letters and apostrophes only.
fn letters(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_alphabetic() || *c == '\'')
        .flat_map(char::to_lowercase)
        .collect()
}

/// A rough sound-alike key (in the spirit of Metaphone): letters that sound
/// the same map together, vowels after the first letter drop out.
pub(crate) fn sound_key(word: &str) -> String {
    let w: Vec<char> = word
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let at = |i: usize| w.get(i).copied().unwrap_or(' ');
    let vowel = |c: char| "aeiouy".contains(c);
    let mut out = String::new();
    let mut i = 0;
    // Silent first letters.
    if matches!(
        (at(0), at(1)),
        ('k', 'n') | ('g', 'n') | ('p', 'n') | ('w', 'r') | ('p', 's')
    ) {
        i = 1;
    }
    while i < w.len() {
        let c = w[i];
        let next = at(i + 1);
        let (code, skip) = match c {
            _ if vowel(c) => (if i == 0 { Some('a') } else { None }, 1),
            'p' if next == 'h' => (Some('f'), 2),
            't' if next == 'h' => (Some('0'), 2),
            's' if next == 'h' => (Some('x'), 2),
            's' if next == 'c' && at(i + 2) == 'h' => (Some('s'), 2),
            'c' if next == 'h' => (Some('x'), 2),
            'c' if next == 'k' => (Some('k'), 2),
            'c' if matches!(next, 'e' | 'i' | 'y') => (Some('s'), 1),
            'c' | 'q' | 'k' => (Some('k'), 1),
            'g' if next == 'h' => (if i == 0 { Some('k') } else { None }, 2),
            'g' if matches!(next, 'e' | 'i' | 'y') => (Some('j'), 1),
            'g' => (Some('k'), 1),
            'd' if next == 'j' || (next == 'g' && matches!(at(i + 2), 'e' | 'i' | 'y')) => (Some('j'), 2),
            'd' | 't' => (Some('t'), 1),
            'b' | 'p' => (Some('p'), 1),
            'f' | 'v' => (Some('f'), 1),
            'z' | 's' => (Some('s'), 1),
            'x' => (Some('s'), 1),
            'h' | 'w' => (if i == 0 && vowel(next) { Some(c) } else { None }, 1),
            other => (Some(other), 1),
        };
        if let Some(code) = code {
            if !out.ends_with(code) {
                out.push(code);
            }
        }
        i += skip;
    }
    out
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            // prev: diagonal; row[j]: left (this row); row[j + 1]: above.
            let next = (prev + cost).min(row[j + 1] + 1).min(row[j] + 1);
            prev = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

/// One spelling to listen for: a part of a known name.
struct Target {
    spelling: String,
    lower: String,
    key: String,
}

fn targets(names: &[String]) -> Vec<Target> {
    let mut seen = HashSet::new();
    names
        .iter()
        .flat_map(|n| n.split_whitespace())
        .map(|part| part.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
        .filter(|part| {
            let lower = letters(part);
            lower.chars().count() >= MIN_LEN
                && part.chars().all(|c| c.is_alphabetic() || c == '\'' || c == '-')
                && !is_common(&lower)
                && seen.insert(lower)
        })
        .map(|spelling| Target {
            lower: letters(&spelling),
            key: sound_key(&spelling),
            spelling,
        })
        .collect()
}

/// How closely `heard` matches `target`: Some(distance) when it sounds the
/// same and is spelled almost the same way.
fn closeness(heard: &str, target: &Target) -> Option<f32> {
    if heard.chars().count() < 3 || target.key.is_empty() {
        return None;
    }
    // The name with an ending ("graces", "Grace's" is handled apart) is a
    // word of its own, not a misspelling.
    if let Some(rest) = heard.strip_prefix(target.lower.as_str()) {
        if ["s", "es", "ed", "ing", "er", "ers", "y"].contains(&rest) {
            return None;
        }
    }
    let (heard_len, target_len) = (heard.chars().count(), target.lower.chars().count());
    let longest = heard_len.max(target_len) as f32;
    let distance = edit_distance(heard, &target.lower) as f32 / longest;
    let key = sound_key(heard);
    if key == target.key {
        return (distance <= 0.34).then_some(distance);
    }
    // A longer name heard with its first consonant swapped for one that sounds
    // alike ("Cilipan" for "Theleepan": th, s and f are easily confused).
    // The rest of its sound must match, so this is scored after any exact
    // sound match.
    let similar_length = heard_len * 4 >= target_len * 3 && target_len * 4 >= heard_len * 3;
    (target.key.chars().count() >= 4 && similar_length && one_confusable_apart(&key, &target.key))
        .then_some(1.0 + distance)
}

/// Whether two sound keys differ only in their first sound, by sounds that
/// are easily heard as each other. Only the first: later in a word the same
/// swap turns ordinary words into names ("market" into "Marcus").
fn one_confusable_apart(a: &str, b: &str) -> bool {
    const ALIKE: &str = "0sft";
    let (mut a, mut b) = (a.chars(), b.chars());
    match (a.next(), b.next()) {
        (Some(x), Some(y)) => x != y && ALIKE.contains(x) && ALIKE.contains(y) && a.eq(b),
        _ => false,
    }
}

/// The best target for `heard`, unless two match equally well.
fn best<'t>(heard: &str, targets: &'t [Target]) -> Option<(&'t Target, f32)> {
    let mut found: Option<(&Target, f32)> = None;
    let mut tied = false;
    for t in targets {
        if let Some(d) = closeness(heard, t) {
            match found {
                Some((_, best)) if (d - best).abs() < f32::EPSILON => tied = true,
                Some((_, best)) if d > best => {}
                _ => {
                    found = Some((t, d));
                    tied = false;
                }
            }
        }
    }
    found.filter(|_| !tied)
}

/// A word in the text: byte range and its letters.
struct Word {
    start: usize,
    end: usize,
    lower: String,
    /// Holds a digit ("4chan", "B2B"): never a name.
    digits: bool,
}

fn split_words(text: &str) -> Vec<Word> {
    let mut words = Vec::new();
    let mut start = None;
    let is_part = |c: char| c.is_alphanumeric() || c == '\'' || c == '’';
    for (i, c) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        match (start, is_part(c)) {
            (None, true) => start = Some(i),
            (Some(s), false) => {
                words.push(Word {
                    start: s,
                    end: i,
                    lower: letters(&text[s..i].replace('’', "'")),
                    digits: text[s..i].chars().any(|c| c.is_numeric()),
                });
                start = None;
            }
            _ => {}
        }
    }
    words
}

/// The word without a possessive ending, and the ending.
fn possessive(lower: &str) -> (&str, &str) {
    match lower.strip_suffix("'s") {
        Some(stem) => (stem, "'s"),
        None => (lower, ""),
    }
}

/// Whether the words around the possible names are mostly not English, so
/// that English word lists can't tell which of them are ordinary words.
fn mostly_not_english(text: &str, words: &[Word], targets: &[Target]) -> bool {
    let (mut english, mut other) = (0, 0);
    for word in words {
        let stem = possessive(&word.lower).0;
        if word.digits
            || stem.chars().count() < 2
            || ["uh", "um", "er", "eh", "mm", "hm"].contains(&stem)
            || written_as_name(text, word)
            || targets.iter().any(|t| closeness(stem, t).is_some())
        {
            continue;
        }
        if is_common(&word.lower) || is_english(&word.lower) {
            english += 1;
        } else {
            other += 1;
        }
    }
    other > english
}

/// Capitalised other than for starting a sentence.
fn written_as_name(text: &str, word: &Word) -> bool {
    text[word.start..].starts_with(char::is_uppercase)
        && !text[..word.start]
            .trim_end()
            .chars()
            .next_back()
            .is_none_or(|c| ".?!…¿¡:\"“".contains(c))
}

/// `text` with words (or two words heard as one name) that sound like a known
/// name, and are spelled almost the same way, given the name's spelling. In
/// another language only words written as names are changed.
pub fn correct_names(text: &str, names: &[String]) -> String {
    let targets = targets(names);
    if targets.is_empty() || text.trim().is_empty() {
        return text.to_string();
    }
    let words = split_words(text);
    let foreign = mostly_not_english(text, &words, &targets);
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut i = 0;
    while i < words.len() {
        let word = &words[i];
        let (stem, ending) = possessive(&word.lower);
        let spelled_right = |w: &str| targets.iter().any(|t| t.lower == w);
        // Real words, and words already spelled like a name, stay.
        let fixable = |w: &Word| {
            !w.digits
                && !spelled_right(possessive(&w.lower).0)
                && !is_english(&w.lower)
                && (!foreign || written_as_name(text, w))
        };
        // Two words heard for one name ("Abdul la" for "Abdullah"): only when
        // they're next to each other and the pair fits clearly better.
        if let Some(next) = words.get(i + 1) {
            let gap = &text[word.end..next.start];
            let (next_stem, next_ending) = possessive(&next.lower);
            let joined = format!("{}{}", word.lower, next_stem);
            if gap == " "
                && fixable(word)
                && !is_common(&word.lower)
                && !next.digits
                && !spelled_right(next_stem)
                && !is_common(next_stem)
                && !is_english(next_stem)
                && joined.chars().count() >= 5
            {
                if let Some((t, d)) = best(&joined, &targets) {
                    if d <= 0.2 && t.lower.chars().count() >= 5 {
                        out.push_str(&text[last..word.start]);
                        out.push_str(&t.spelling);
                        out.push_str(next_ending);
                        last = next.end;
                        i += 2;
                        continue;
                    }
                }
            }
        }
        if fixable(word) {
            if let Some((t, _)) = best(stem, &targets) {
                out.push_str(&text[last..word.start]);
                out.push_str(&t.spelling);
                out.push_str(ending);
                last = word.end;
            }
        }
        i += 1;
    }
    out.push_str(&text[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_common_word_list_is_read_from_the_frontend() {
        assert!(common_words().len() > 300);
        assert!(is_common("will") && is_common("there") && !is_common("priyanka"));
    }

    #[test]
    fn near_miss_spellings_take_the_known_name() {
        let known = names(&["Priyanka Shah", "Abdullah", "Siddharth"]);
        assert_eq!(
            correct_names("Thanks, Priyanca. Abdulla will send it to Sidharth.", &known),
            "Thanks, Priyanka. Abdullah will send it to Siddharth."
        );
    }

    #[test]
    fn a_name_heard_as_two_words_is_joined() {
        let known = names(&["Abdullah"]);
        assert_eq!(correct_names("ask abdul la about it", &known), "ask Abdullah about it");
    }

    #[test]
    fn a_possessive_is_kept_and_a_right_spelling_is_left_alone() {
        let known = names(&["Priyanka"]);
        assert_eq!(
            correct_names("that was priyanca's idea", &known),
            "that was Priyanka's idea"
        );
        assert_eq!(correct_names("priyanka said", &known), "priyanka said");
    }

    #[test]
    fn everyday_words_and_other_words_are_left_alone() {
        let known = names(&["Mark Will", "Karan", "Dana"]);
        let text = "I will mark the data and the plan, Karran.";
        // "will" is an everyday word, "mark" is already spelled like the name
        // and "data" sounds different; "Karran" sounds like "Karan" and is one
        // letter off.
        assert_eq!(correct_names(text, &known), "I will mark the data and the plan, Karan.");
        // English words that sound like a name stay ("Karen" is a name too).
        let known = names(&["Marcus", "Ryan", "Chase", "Carter", "Mason", "Karan"]);
        assert_eq!(
            correct_names("the market ran, choose a quarter, my son, Karen", &known),
            "the market ran, choose a quarter, my son, Karen"
        );
        assert_eq!(correct_names("4chan", &names(&["Chen"])), "4chan");
    }

    #[test]
    fn placeholders_are_not_names() {
        let known = KnownNames::from_parts(
            names(&["Speaker 2", "You", "Remote Participant", "Priyanka", "Bob"]),
            names(&["Kubernetes", "priyanka"]),
            true,
        );
        assert_eq!(known.names, names(&["Priyanka", "Kubernetes"]));
        assert_eq!(known.prompt().as_deref(), Some("Priyanka, Kubernetes"));
        assert_eq!(
            KnownNames::from_parts(names(&["Priyanka"]), vec![], false).prompt(),
            None
        );
    }

    #[test]
    fn a_swapped_th_s_or_f_sound_still_finds_a_long_name() {
        let known = names(&["Theleepan"]);
        assert_eq!(correct_names("thanks cilipan", &known), "thanks Theleepan");
        // Too different in length, or in more than one sound: left alone.
        assert_eq!(correct_names("philip and telephone", &known), "philip and telephone");
    }

    #[test]
    fn a_name_with_an_ending_is_a_word_of_its_own() {
        let known = names(&["Grace"]);
        assert_eq!(
            correct_names("it graces the page, Gracie", &known),
            "it graces the page, Grace"
        );
    }

    #[test]
    fn two_equally_close_names_change_nothing() {
        let known = names(&["Maria", "Marie"]);
        // "Mari" is one letter from both: ambiguous, so it stays.
        assert_eq!(correct_names("ask mari", &known), "ask mari");
    }

    #[test]
    fn background_noise_is_not_a_name_to_listen_for() {
        let conn = crate::app::test_support::meetings_db();
        conn.execute_batch(
            "INSERT INTO meetings (id, session_id, title, platform, app_name, url, created_at, duration_ms, transcript_raw, category)
               VALUES (1,'s','Sync','zoom','Zoom','','2026-10-01T10:00:00Z',9000,'x','General');
             INSERT INTO meeting_turns (meeting_id, speaker_id, speaker_name, start_ms, end_ms, channel, text)
               VALUES (1,'person_1','Priyanka',0,3000,1,'Hello'),(1,'background','Background',3500,6000,1,'(keys)');",
        )
        .unwrap();
        assert_eq!(stored_names(&conn), ["Priyanka"]);
    }

    #[test]
    fn words_of_another_language_are_not_turned_into_names() {
        let known = names(&["Marco Ruiz", "Ana Garcia", "Priyanka"]);
        for said in [
            "La nueva marca sale en marzo.",
            "La verdad es que tiene gracia.",
            "Marca la diferencia, por favor.",
            "Creo que tiene gracia",
        ] {
            assert_eq!(correct_names(said, &known), said);
        }
        // A name written as a name is still spelled right there.
        assert_eq!(
            correct_names("Muchas gracias por todo, Priyanca.", &known),
            "Muchas gracias por todo, Priyanka."
        );
        // Short or lowercase English is still corrected.
        assert_eq!(correct_names("thanks priyanca", &known), "thanks Priyanka");
        assert_eq!(correct_names("priyanca joined", &known), "Priyanka joined");
        assert_eq!(correct_names("Priyanca?", &known), "Priyanka?");
    }

    #[test]
    fn sound_keys_group_spellings() {
        assert_eq!(sound_key("Priyanka"), sound_key("Priyanca"));
        assert_eq!(sound_key("Philip"), sound_key("Filip"));
        assert_eq!(sound_key("Katherine"), sound_key("Catherine"));
        assert_ne!(sound_key("Dana"), sound_key("data"));
    }
}
