/**
 * What a correction made in a dictation's review may teach the app, and which
 * of the user's own words a finished dictation used.
 *
 * A remembered correction becomes a whole-word replacement for every later
 * dictation, so it must never be an everyday word: "there" → "their" would
 * rewrite every correct "there" too. The correct spelling also joins the
 * vocabulary (the hint Whisper models listen for) only when it holds a word
 * that is not everyday English, such as a name or an acronym.
 */

/** Everyday English words: never learned as a replacement on their own. */
const COMMON = new Set(`
a about above across act actually add after again against ago agree ah ahead air all allow almost alone along already also although always am among an and another answer any anybody anyone anything anyway anyways are area aren't around as ask asked at away
back bad be became because become been before began begin behind being believe below best better between big bit book both bring brought build business but buy by
call called came can can't cannot car care case cause certain certainly change check child children city class clear close cold come comes coming company could couldn't country course cut
day days dead deal did didn't different do does doesn't doing don't done door down during
each early easy eat either else end enough even ever every everyone everything example eye eyes
face fact family far feel felt few find fine first five follow food for form found four free friend friends from front full fun
game gave get gets getting girl give given go goes going gone good got great group grow guess guy guys
had hadn't half hand happen happened hard has hasn't have haven't having he he'd he'll he's head hear heard help her here here's hers herself hey hi high him himself his hold home hope hour hours house how however huh
i i'd i'll i'm i've idea if important in inside instead interest into is isn't it it'd it'll it's its itself
job just keep kept kid kids kind knew know known
large last late later least leave left less let let's life light like line list little live long look looked looking lot lots love low
made make makes making man many matter may maybe me mean means meet men might mind mine minute minutes miss money month more morning most mother move much must my myself
name near need needs never new next nice night no nobody none nor not nothing now number
of off often oh ok okay old on once one only open or order other others our ours out over own
part people per perhaps person place plan play please point possible power pretty probably problem problems pull put
question quick quickly quite
rather read ready real really reason right room run
said same saw say saying says school second see seem seemed seems seen self send sense set several shall she she'd she'll she's should shouldn't show side since small so some somebody someone something sometimes soon sorry sort sound start started state still stop story such sure
take taken talk talked talking team tell than thank thanks that that's the their theirs them themselves then there there's these they they'd they'll they're they've thing things think thinking this those though thought three through time times to today together told too took top toward towards tried true try trying turn two
under understand until up upon us use used using usually
very want wanted wants was wasn't watch way ways we we'd we'll we're we've week weeks well went were weren't what what's whatever when where where's whether which while who who's whole whom whose why will with within without won't word words work worked working world would wouldn't write wrong
yeah year years yes yet you you'd you'll you're you've young your yours yourself
`.trim().split(/\s+/));

/** Words too short or too common to be a phrase's only distinctive part. */
const FILLER = new Set(`a an and are as at be but by for from in is it of on or so that the this to was with`.split(" "));

const MAX_WORDS = 5;

export type Learnable =
    | { ok: true; vocabulary: string | null }
    | { ok: false; reason: string };

const words = (text: string) =>
    text.trim().toLowerCase().replace(/[“”"]/g, "").split(/\s+/)
        .map(w => w.replace(/^[^\p{L}\p{N}']+|[^\p{L}\p{N}']+$/gu, "").replace(/’/g, "'"))
        .filter(Boolean);

export const isCommonWord = (word: string) => COMMON.has(words(word)[0] ?? "");

/**
 * Whether `heard → correct` is safe to apply to every later dictation, and the
 * term (if any) to add to the vocabulary: only when the correct spelling holds
 * a capitalised or digit-bearing word that is not everyday English.
 */
export function checkLearnable(heard: string, correct: string): Learnable {
    const from = words(heard), to = words(correct);
    if (!from.length || !to.length) return { ok: false, reason: "Both spellings are needed." };
    if (heard.trim() === correct.trim()) return { ok: false, reason: "The corrected spelling must be different." };
    if (from.length > MAX_WORDS || to.length > MAX_WORDS) {
        return { ok: false, reason: "That is a rewrite rather than a misheard word, so it is not saved as a rule." };
    }
    if (from.every(w => /^\p{N}+$/u.test(w))) {
        return { ok: false, reason: "Numbers are not saved as a rule." };
    }
    const everyday = from.length === 1 ? COMMON.has(from[0]) : from.every(w => FILLER.has(w));
    if (everyday) {
        return {
            ok: false,
            reason: `“${heard.trim()}” is an everyday word, so it is not saved as a rule: that would change every “${heard.trim()}” you dictate.`,
        };
    }
    // Names, acronyms, brands and product codes: a capital letter or a digit in
    // a word that is not everyday English. A lowercase fix ("downloads") is a
    // replacement only; the vocabulary is for terms a model would not expect.
    const distinctive = correct.trim().split(/\s+/).some(raw => {
        const w = words(raw)[0];
        return !!w && !COMMON.has(w) && !/^\p{N}+$/u.test(w) && /[\p{Lu}\p{N}]/u.test(raw);
    });
    return { ok: true, vocabulary: distinctive ? correct.trim() : null };
}

const escapeRegex = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const containsWholeWord = (text: string, term: string) => {
    const t = term.trim();
    return !!t && new RegExp(`(?<![\\p{L}\\p{N}_])${escapeRegex(t)}(?![\\p{L}\\p{N}_])`, "iu").test(text);
};

/**
 * The user's words a dictation used: each replacement that fired on the raw
 * text (by its corrected spelling) and each vocabulary term in the final text.
 * Unique, in that order, at most `limit`.
 */
export function wordsUsed(
    raw: string,
    final: string,
    dictionary: { soundsLike: string; correct: string }[],
    vocabulary: string[],
    limit = 4,
): string[] {
    const seen = new Set<string>(), out: string[] = [];
    const add = (w: string) => {
        const key = w.trim().toLowerCase();
        if (!key || seen.has(key) || out.length >= limit) return;
        seen.add(key); out.push(w.trim());
    };
    for (const entry of dictionary) {
        if (containsWholeWord(raw, entry.soundsLike) && containsWholeWord(final, entry.correct)) add(entry.correct);
    }
    for (const term of vocabulary) if (containsWholeWord(final, term)) add(term);
    return out;
}
