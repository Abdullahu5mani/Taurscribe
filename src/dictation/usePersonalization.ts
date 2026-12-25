import { useState, useEffect, useRef, useCallback } from "react";
import { Store } from "@tauri-apps/plugin-store";
import { checkLearnable } from "./learnedWords";
import { settingsStore } from "../settings/store";
import { log } from "../shared/log";

// ── Types ────────────────────────────────────────────────────────────────────

export interface DictEntry {
    id: string;
    soundsLike: string;
    correct: string;
    /** Set when the entry was learned from an edited dictation. */
    learned?: {
        at: string;
        /** The vocabulary term this correction added, removed with it. */
        vocabulary?: string;
    };
}

/** What remembering a correction did. */
export interface RememberResult {
    /** The term added to the vocabulary, or null when none was. */
    vocabulary: string | null;
}

export interface SnippetEntry {
    id: string;
    trigger: string;
    expansion: string;
}

// ── Helpers ──────────────────────────────────────────────────────────────────

/** Escape special regex chars so user-entered text doesn't break patterns */
function escapeRegex(str: string): string {
    return str.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

let _idCounter = 0;
export function genId(): string {
    return `${Date.now()}_${++_idCounter}`;
}

// ── Core replacement functions ───────────────────────────────────────────────

/** Scripts written without spaces between words, so a term needs no edge there. */
const UNSPACED = "[\\p{scx=Han}\\p{scx=Hiragana}\\p{scx=Katakana}\\p{scx=Thai}\\p{scx=Lao}\\p{scx=Khmer}\\p{scx=Myanmar}]";
/** A character that carries a word on. Vowel signs and other marks belong to their word. */
const IN_WORD = `(?!${UNSPACED})[\\p{L}\\p{M}\\p{N}_\\p{Join_Control}]`;
/** What follows the apostrophe in "don't", "we're", "I've"; a possessive "s" is not one. */
const CONTRACTION = "t|re|ve|ll|m|d";
/** Korean attaches particles and endings to a word; anything else makes a longer word. */
const KOREAN_ENDING = "(?:은|는|이|가|을|를|의|에|에서|에게|께|께서|한테|로|으로|와|과|랑|이랑|하고|도|만|뿐|부터|까지|처럼|같이|보다|마다|조차|마저|밖에|나|이나|라도|이라도|요|야|아|님|씨|들|입니다|입니까|예요|이에요|이야|인데|이고|이며|라|이라|라고|이라고|라는|이라는|였|이었|어요|네|이네|지|이지|죠|이죠)";

/**
 * A whole-word pattern for user text (use with the "u" flag). `\b` is
 * ASCII-only and needs a word character on the inside, so it never matched
 * "café" or triggers like "/sig".
 */
function wholeWord(term: string): string {
    const before = new RegExp(`^${UNSPACED}`, "u").test(term) ? ""
        : `(?<!${IN_WORD})(?<!\\p{L}['’](?=(?:${CONTRACTION}|s)(?!${IN_WORD})))`;
    const after = new RegExp(`${UNSPACED}$`, "u").test(term) ? ""
        : `(?:(?!${IN_WORD})|(?=${KOREAN_ENDING}{1,4}(?!${IN_WORD})))(?!['’](?:${CONTRACTION})(?!${IN_WORD}))`;
    // Never split a letter from the mark written on it.
    return `${before}${escapeRegex(term)}${after}(?!\\p{M})`;
}

/**
 * Apply custom dictionary substitutions (case-insensitive, whole-word).
 * Runs early in the pipeline to fix proper nouns before grammar correction.
 */
export function applyDictionary(text: string, dict: DictEntry[]): string {
    return replaceWholeWords(text, dict.map(entry => [entry.soundsLike, entry.correct]));
}

/**
 * Replaces every whole-word, case-insensitive occurrence of each term in ONE
 * pass over the original text. Applying entries one after another let a
 * replacement be rewritten again: "jon"→"John" followed by "john"→"Jonathan"
 * turned "jon" into "Jonathan", and a snippet whose expansion contained another
 * trigger was expanded twice. Longer terms win where terms overlap; for a
 * repeated term the first entry wins.
 */
function replaceWholeWords(text: string, pairs: [string, string][]): string {
    const replacements = new Map<string, string>();
    const terms: string[] = [];
    for (const [rawTerm, replacement] of pairs) {
        const term = rawTerm.trim();
        if (!term || !replacement.trim()) continue;
        const key = term.toLowerCase();
        if (replacements.has(key)) continue;
        replacements.set(key, replacement);
        terms.push(term);
    }
    if (!terms.length) return text;
    terms.sort((a, b) => b.length - a.length);
    const pattern = new RegExp(terms.map(wholeWord).join("|"), "giu");
    // A replacer function inserts the text as-is ("$&" or "$$" in a string would be expanded).
    return text.replace(pattern, match => {
        const direct = replacements.get(match.toLowerCase());
        if (direct !== undefined) return direct;
        // Case folding that changes length (e.g. "ß"): find the term that matches.
        const term = terms.find(t => new RegExp(`^${escapeRegex(t)}$`, "iu").test(match));
        return term !== undefined ? replacements.get(term.toLowerCase()) ?? match : match;
    });
}

/**
 * Expand text snippets (case-insensitive, whole-word).
 * Runs last in the pipeline so the LLM doesn't mangle expanded text.
 */
export function applySnippets(text: string, snippets: SnippetEntry[]): string {
    return replaceWholeWords(text, snippets.map(snippet => [snippet.trigger, snippet.expansion]));
}

// ── Vocabulary Presets ────────────────────────────────────────────────────────

export const VOCAB_PRESETS = {
    developer: [
        "Taurscribe", "TypeScript", "JavaScript", "Rust", "GitHub", "API",
        "GraphQL", "async", "await", "useCallback", "useEffect", "Docker",
        "Kubernetes", "PostgreSQL", "TailwindCSS"
    ],
    medical: [
        "hypertension", "tachycardia", "myocardial", "infarction", "dyspnea",
        "erythema", "acetaminophen", "ibuprofen", "amoxicillin", "metformin",
        "lisinopril", "hypoglycemia", "electrocardiogram"
    ],
    legal: [
        "affidavit", "indemnification", "jurisdiction", "force majeure", "subpoena",
        "plaintiff", "defendant", "liability", "arbitration", "confidentiality",
        "intellectual property", "severability"
    ]
} as const;

// ── Hook ─────────────────────────────────────────────────────────────────────

/**
 * Manages custom dictionary entries, text snippets, and custom vocabulary jargon injection.
 * Persisted to settings.json and restored on startup.
 *
 * Persisted keys:
 *   custom_dictionary    DictEntry[]
 *   snippets             SnippetEntry[]
 *   custom_vocabulary    string[]
 *   context_bias_enabled boolean
 */
export function usePersonalization() {
    const [dictionary, setDictionaryState] = useState<DictEntry[]>([]);
    const [snippets, setSnippetsState] = useState<SnippetEntry[]>([]);
    const [customVocabulary, setCustomVocabularyState] = useState<string[]>([]);
    const [contextBiasEnabled, setContextBiasEnabledState] = useState<boolean>(true);
    const [loaded, setLoaded] = useState(false);
    const [loadError, setLoadError] = useState<string | null>(null);
    const [reload, setReload] = useState(0);
    const loadFailedRef = useRef(false);
    const retryLoad = useCallback(() => setReload(value => value + 1), []);

    // Refs for use in the recording pipeline (avoids stale closure issues)
    const dictionaryRef = useRef<DictEntry[]>(dictionary);
    const snippetsRef = useRef<SnippetEntry[]>(snippets);
    const vocabularyRef = useRef<string[]>([]);

    useEffect(() => { dictionaryRef.current = dictionary; }, [dictionary]);
    useEffect(() => { snippetsRef.current = snippets; }, [snippets]);

    type Values = {
        custom_dictionary: DictEntry[];
        snippets: SnippetEntry[];
        custom_vocabulary: string[];
        context_bias_enabled: boolean;
    };
    type Key = keyof Values;
    type Edit = (values: Values) => Values;
    const valuesRef = useRef<Values>({ custom_dictionary: [], snippets: [], custom_vocabulary: [], context_bias_enabled: true });
    const pendingRef = useRef<{ key: Key; edit: Edit }[]>([]);
    const readyRef = useRef(false);
    const storeRef = useRef<Store | null>(null);
    const writesRef = useRef<Promise<void>>(Promise.resolve());

    const display = useCallback((values: Values) => {
        valuesRef.current = values;
        dictionaryRef.current = values.custom_dictionary;
        snippetsRef.current = values.snippets;
        vocabularyRef.current = values.custom_vocabulary;
        setDictionaryState(values.custom_dictionary);
        setSnippetsState(values.snippets);
        setCustomVocabularyState(values.custom_vocabulary);
        setContextBiasEnabledState(values.context_bias_enabled);
    }, []);
    const persist = useCallback((key: Key, value: Values[Key]) => {
        const store = storeRef.current;
        if (!store) return;
        // Serialize writes so a slower earlier save cannot replace a later edit.
        const write = writesRef.current.then(async () => {
            await store.set(key, value);
            await store.save();
        });
        writesRef.current = write.catch(log.error);
        return write;
    }, []);
    const mutate = useCallback(<K extends Key,>(key: K, update: (value: Values[K]) => Values[K]) => {
        const edit: Edit = values => ({ ...values, [key]: update(values[key]) });
        const next = edit(valuesRef.current);
        display(next);
        if (!readyRef.current) {
            pendingRef.current.push({ key, edit });
            if (loadFailedRef.current) {
                loadFailedRef.current = false;
                retryLoad();
            }
        }
        else persist(key, next[key]);
    }, [display, persist, retryLoad]);

    useEffect(() => {
        let disposed = false;
        loadFailedRef.current = false;
        readyRef.current = false;
        setLoaded(false);
        settingsStore().then(async store => {
            const [savedDict, savedSnippets, savedVocab, savedBias] = await Promise.all([
                store.get<DictEntry[]>("custom_dictionary"), store.get<SnippetEntry[]>("snippets"),
                store.get<string[]>("custom_vocabulary"), store.get<boolean>("context_bias_enabled"),
            ]);
            if (disposed) return;
            storeRef.current = store;
            let values: Values = {
                custom_dictionary: Array.isArray(savedDict) ? savedDict : [],
                snippets: Array.isArray(savedSnippets) ? savedSnippets : [],
                custom_vocabulary: Array.isArray(savedVocab) ? savedVocab : [],
                context_bias_enabled: savedBias == null ? true : Boolean(savedBias),
            };
            // Replay user actions over the saved state, including edits made
            // while get() was pending. Never replace saved entries with [] + edit.
            const pending = pendingRef.current;
            for (const { edit } of pending) values = edit(values);
            pendingRef.current = [];
            readyRef.current = true;
            display(values);
            for (const key of new Set(pending.map(edit => edit.key))) persist(key, values[key]);
            setLoaded(true);
            setLoadError(null);
        }).catch(err => {
            if (!disposed) {
                log.error("Failed to load personalization settings:", err);
                loadFailedRef.current = true;
                setLoadError(`Could not load saved dictionary settings: ${String(err)}. Changes are not saved yet; retry before closing the app.`);
            }
        });
        return () => { disposed = true; };
    }, [display, persist, reload]);

    const addDictEntry = useCallback((entry: Omit<DictEntry, "id">) => {
        const item = { ...entry, id: genId() };
        mutate("custom_dictionary", prev => [...prev, item]);
    }, [mutate]);
    const updateDictEntry = useCallback((id: string, updates: Partial<Omit<DictEntry, "id">>) => {
        mutate("custom_dictionary", prev => prev.map(e => e.id === id ? { ...e, ...updates } : e));
    }, [mutate]);
    const removeDictEntry = useCallback((id: string) => {
        mutate("custom_dictionary", prev => prev.filter(e => e.id !== id));
    }, [mutate]);
    const addSnippet = useCallback((entry: Omit<SnippetEntry, "id">) => {
        const item = { ...entry, id: genId() };
        mutate("snippets", prev => [...prev, item]);
    }, [mutate]);
    const updateSnippet = useCallback((id: string, updates: Partial<Omit<SnippetEntry, "id">>) => {
        mutate("snippets", prev => prev.map(e => e.id === id ? { ...e, ...updates } : e));
    }, [mutate]);
    const removeSnippet = useCallback((id: string) => {
        mutate("snippets", prev => prev.filter(e => e.id !== id));
    }, [mutate]);
    const addVocabWord = useCallback((rawWord: string) => {
        const word = rawWord.trim();
        if (word) mutate("custom_vocabulary", prev => prev.some(w => w.toLowerCase() === word.toLowerCase()) ? prev : [...prev, word]);
    }, [mutate]);
    const removeVocabWord = useCallback((word: string) => {
        mutate("custom_vocabulary", prev => prev.filter(w => w !== word));
    }, [mutate]);
    const addVocabPreset = useCallback((category: keyof typeof VOCAB_PRESETS) => {
        mutate("custom_vocabulary", prev => {
            const existing = new Set(prev.map(w => w.toLowerCase()));
            return [...prev, ...(VOCAB_PRESETS[category] || []).filter(w => !existing.has(w.toLowerCase()))];
        });
    }, [mutate]);
    const clearVocab = useCallback(() => mutate("custom_vocabulary", () => []), [mutate]);
    const setContextBiasEnabled = useCallback((enabled: boolean) => mutate("context_bias_enabled", () => enabled), [mutate]);

    /**
     * Learns a correction from an edited dictation: a replacement for later
     * dictations and, when the spelling holds a name or other uncommon word,
     * a vocabulary term. Everyday words are refused (see checkLearnable).
     */
    const rememberCorrection = useCallback(async (entry: Omit<DictEntry, "id" | "learned">): Promise<RememberResult> => {
        if (!readyRef.current) throw new Error("Dictionary is still loading. Try again in a moment.");
        const soundsLike = entry.soundsLike.trim(), correct = entry.correct.trim();
        if (!soundsLike || !correct || soundsLike.length > 120 || correct.length > 120)
            throw new Error("Use a spelling or phrase of 1–120 characters in each field.");
        if (soundsLike === correct)
            throw new Error("The corrected spelling must be different.");
        const check = checkLearnable(soundsLike, correct);
        if (!check.ok) throw new Error(check.reason);
        const current = valuesRef.current;
        const vocabulary = check.vocabulary;
        const vocabAdded = !!vocabulary && !current.custom_vocabulary.some(w => w.toLocaleLowerCase() === vocabulary.toLocaleLowerCase());
        const learned = { at: new Date().toISOString(), ...(vocabAdded ? { vocabulary: vocabulary! } : {}) };
        const existing = current.custom_dictionary.find(e => e.soundsLike.toLocaleLowerCase() === soundsLike.toLocaleLowerCase());
        const dictionary = existing
            ? current.custom_dictionary.map(e => e.id === existing.id
                // Keep the term an earlier learning added, so forgetting removes it.
                ? { ...e, correct, learned: { ...learned, vocabulary: learned.vocabulary ?? e.learned?.vocabulary } }
                : e)
            : [...current.custom_dictionary, { id: genId(), soundsLike, correct, learned }];
        const custom_vocabulary = vocabAdded ? [...current.custom_vocabulary, vocabulary!] : current.custom_vocabulary;
        display({ ...current, custom_dictionary: dictionary, custom_vocabulary });
        await persist("custom_dictionary", dictionary);
        if (vocabAdded) await persist("custom_vocabulary", custom_vocabulary);
        return { vocabulary: vocabulary ?? null };
    }, [display, persist]);

    /** Removes a learned correction and the vocabulary term it added. */
    const forgetLearned = useCallback((id: string) => {
        const entry = valuesRef.current.custom_dictionary.find(e => e.id === id);
        if (!entry) return;
        removeDictEntry(id);
        const term = entry.learned?.vocabulary;
        const stillUsed = valuesRef.current.custom_dictionary.some(e => e.learned?.vocabulary === term);
        if (term && !stillUsed) mutate("custom_vocabulary", prev => prev.filter(w => w !== term));
    }, [mutate, removeDictEntry]);

    return {
        // Dictionary
        dictionary,
        dictionaryRef,
        rememberCorrection,
        forgetLearned,
        addDictEntry,
        updateDictEntry,
        removeDictEntry,

        // Snippets
        snippets,
        snippetsRef,
        addSnippet,
        updateSnippet,
        removeSnippet,

        // Custom Vocabulary & Context Jargon Injection
        customVocabulary,
        vocabularyRef,
        contextBiasEnabled,
        addVocabWord,
        removeVocabWord,
        addVocabPreset,
        clearVocab,
        setContextBiasEnabled,

        loaded,
        loadError,
        retryLoad,
    };
}

