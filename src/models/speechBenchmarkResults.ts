import type { EngineId } from "../shared/types/engine";
import { KEEP_LIVE_TRANSCRIPT } from "../meetings/meetingModel";

/** One model's numbers from `benchmark_speech_models` (speech_benchmark.rs). */
export interface SpeechBenchResult {
    model_id: string;
    engine: EngineId;
    backend: string;
    load_ms: number;
    /** Median time to transcribe the 11 s clip, after a warm-up. */
    dictation_ms: number;
    /** Seconds of audio per second of work, on about a minute of speech. */
    realtime_factor: number;
    /** Word error rate on the clip: a sanity check, not a quality score. */
    wer: number;
    error: string | null;
}

/** settings.json key for the last test, shown again in Settings › Models. */
export const SPEECH_BENCHMARK_KEY = "speech_benchmark";
export interface SavedSpeechBenchmark {
    /** ISO date and time the test finished. */
    date: string;
    results: SpeechBenchResult[];
}

/** `speech-benchmark-progress` (events.rs). */
export interface SpeechBenchProgress {
    model_id: string;
    stage: "loading" | "dictation" | "long" | "done" | "failed";
    index: number;
    total: number;
    error?: string | null;
}

/** A result above this word error rate on the clip is treated as broken. */
export const MAX_WER = 0.25;
/** Dictation should answer within this after you stop talking. */
export const DICTATION_MAX_MS = 1000;
/** Live text must keep well ahead of the call. */
export const LIVE_MIN_REALTIME = 10;
/** The final pass finishes an hour-long meeting within 15 minutes. */
export const FINAL_MIN_REALTIME = 4;

export const COHERE_2B = "cohere-transcribe-2.0";
export const COHERE_NANO = "cohere-transcribe-2.0-nano";
export const GRANITE_IDS = ["granite-speech-5", "granite-speech-5-nc"];

/** Whisper models, largest first: large before medium and so on, the full
 *  model before its turbo or quantized versions. */
function whisperRank(id: string): number {
    const tier = ["large", "medium", "small", "base", "tiny"].findIndex(t => id.includes(t));
    const lighter = /turbo|-q\d/.test(id) ? 1 : 0;
    return (tier < 0 ? 5 : tier) * 2 + lighter;
}
const whispers = (results: SpeechBenchResult[], largeOnly = false) =>
    results.filter(r => r.engine === "whisper" && (!largeOnly || r.model_id.includes("large")))
        .sort((a, b) => whisperRank(a.model_id) - whisperRank(b.model_id));

/** `results` in the order of `ids`, then the Whisper models given. */
function preferred(results: SpeechBenchResult[], ids: string[], whisper: SpeechBenchResult[]): SpeechBenchResult[] {
    const named = ids.flatMap(id => results.filter(r => r.model_id === id));
    return [...named, ...whisper];
}

/** Results that count: no error, and the clip came out right. */
export const usable = (results: SpeechBenchResult[]) => results.filter(r => !r.error && r.wer <= MAX_WER);

export interface Recommendation {
    /** A model id, or `"live"` for the final pass to keep the live transcript. */
    modelId: string;
    reason: string;
}
export interface Recommendations {
    dictation: Recommendation | null;
    live: Recommendation | null;
    final: Recommendation | null;
}

const seconds = (ms: number) => `${(ms / 1000).toFixed(1)} s`;
const times = (rtf: number) => `${rtf >= 10 ? Math.round(rtf) : rtf.toFixed(1)}× real time`;

/** One model each for dictation, live meeting text and the final meeting pass,
 *  from this computer's test. Null where no model passed the test. */
export function recommend(all: SpeechBenchResult[]): Recommendations {
    const results = usable(all);
    if (results.length === 0) return { dictation: null, live: null, final: null };

    // Dictation: the most accurate on short speech that still answers within a second.
    const dictationOrder = preferred(results, [COHERE_2B, COHERE_NANO, ...GRANITE_IDS], whispers(results));
    const quick = dictationOrder.find(r => r.dictation_ms <= DICTATION_MAX_MS);
    const quickest = [...results].sort((a, b) => a.dictation_ms - b.dictation_ms)[0];
    const dictation = quick
        ? { modelId: quick.model_id, reason: `Most accurate that answers in under a second here (${seconds(quick.dictation_ms)})` }
        : { modelId: quickest.model_id, reason: `None answered in under a second here; this was quickest (${seconds(quickest.dictation_ms)})` };

    // Live meeting text: Granite keeps up anywhere, then the others.
    const liveOrder = preferred(results, [...GRANITE_IDS, COHERE_NANO, COHERE_2B], whispers(results));
    const keepsUp = liveOrder.find(r => r.realtime_factor >= LIVE_MIN_REALTIME);
    const fastest = [...results].sort((a, b) => b.realtime_factor - a.realtime_factor)[0];
    const live = keepsUp
        ? { modelId: keepsUp.model_id, reason: `Keeps up with a call easily here (${times(keepsUp.realtime_factor)})` }
        : { modelId: fastest.model_id, reason: `None reached ${LIVE_MIN_REALTIME}× real time here; this was fastest (${times(fastest.realtime_factor)})` };

    // Final meeting pass: the most careful model that finishes in reasonable time.
    const finalOrder = preferred(results, [COHERE_2B, COHERE_NANO, ...GRANITE_IDS], whispers(results, true));
    const careful = finalOrder.find(r => r.realtime_factor >= FINAL_MIN_REALTIME);
    const final = careful
        ? { modelId: careful.model_id, reason: `Redoes an hour-long meeting in about ${Math.max(1, Math.round(60 / careful.realtime_factor))} min here (${times(careful.realtime_factor)})` }
        : { modelId: KEEP_LIVE_TRANSCRIPT, reason: `No model ran at ${FINAL_MIN_REALTIME}× real time here, so the live transcript is kept` };

    return { dictation, live, final };
}
