import { expect, test } from "bun:test";
import {
    recommend, usable, COHERE_2B, COHERE_NANO, DICTATION_MAX_MS, FINAL_MIN_REALTIME, LIVE_MIN_REALTIME, MAX_WER,
    type SpeechBenchResult,
} from "../../../src/models/speechBenchmarkResults";

// Which model "Test the models on this computer" suggests for dictation, live
// meeting text and the final meeting pass, from the measured numbers.
const r = (model_id: string, dictation_ms: number, realtime_factor: number, more: Partial<SpeechBenchResult> = {}): SpeechBenchResult => ({
    model_id,
    engine: model_id.startsWith("granite") ? "granite" : model_id.startsWith("cohere") ? "cohere2" : "whisper",
    backend: "MTL0", load_ms: 1500, dictation_ms, realtime_factor, wer: 0, error: null, ...more,
});
const ids = (recs: ReturnType<typeof recommend>) => [recs.dictation?.modelId, recs.live?.modelId, recs.final?.modelId];

test("the thresholds are the documented ones", () => {
    expect([MAX_WER, DICTATION_MAX_MS, LIVE_MIN_REALTIME, FINAL_MIN_REALTIME]).toEqual([0.25, 1000, 10, 4]);
});

test("a fast Mac: 2B for dictation and the final pass, Granite live", () => {
    const recs = recommend([r("granite-speech-5", 80, 137), r(COHERE_NANO, 110, 85), r(COHERE_2B, 350, 32)]);
    expect(ids(recs)).toEqual([COHERE_2B, "granite-speech-5", COHERE_2B]);
    expect(recs.dictation?.reason).toBe("Most accurate that answers in under a second here (0.3 s)");
    expect(recs.live?.reason).toBe("Keeps up with a call easily here (137× real time)");
    expect(recs.final?.reason).toBe("Redoes an hour-long meeting in about 2 min here (32× real time)");
});

test("a slow CPU-only machine: Granite answers in time, Nano redoes meetings, the 2B is too slow", () => {
    const recs = recommend([r(COHERE_2B, 3800, 3), r(COHERE_NANO, 1200, 9), r("granite-speech-5-nc", 700, 14)]);
    expect(ids(recs)).toEqual(["granite-speech-5-nc", "granite-speech-5-nc", COHERE_NANO]);
    expect(recs.final?.reason).toContain("about 7 min");

    // Without Granite, nothing answers within a second or keeps up live.
    const slow = recommend([r(COHERE_2B, 3800, 3), r(COHERE_NANO, 1200, 9)]);
    expect(ids(slow)).toEqual([COHERE_NANO, COHERE_NANO, COHERE_NANO]);
    expect(slow.dictation?.reason).toBe("None answered in under a second here; this was quickest (1.2 s)");
    expect(slow.live?.reason).toBe("None reached 10× real time here; this was fastest (9.0× real time)");

    // Nothing at 4× keeps the live transcript.
    const slower = recommend([r(COHERE_2B, 5000, 2), r(COHERE_NANO, 2000, 3.5)]);
    expect(slower.final).toEqual({ modelId: "live", reason: "No model ran at 4× real time here, so the live transcript is kept" });
});

test("failed models and wrong transcripts are left out", () => {
    const results = [
        r(COHERE_2B, 0, 0, { error: "Not enough memory" }),
        r(COHERE_NANO, 100, 85, { wer: 0.4 }),
        r("granite-speech-5", 90, 120, { wer: 0.05 }),
    ];
    expect(usable(results).map(x => x.model_id)).toEqual(["granite-speech-5"]);
    expect(ids(recommend(results))).toEqual(["granite-speech-5", "granite-speech-5", "granite-speech-5"]);
    expect(recommend([r(COHERE_2B, 0, 0, { error: "crashed" })])).toEqual({ dictation: null, live: null, final: null });
    expect(recommend([])).toEqual({ dictation: null, live: null, final: null });
});

test("only Whisper downloaded: largest first, and only a large model redoes meetings", () => {
    const results = [r("whisper-base-en", 100, 200), r("whisper-large-v3-turbo", 400, 30), r("whisper-large-v3", 1500, 6)];
    expect(ids(recommend(results))).toEqual(["whisper-large-v3-turbo", "whisper-large-v3-turbo", "whisper-large-v3"]);
    // No large model: a base model is fine live but not for the final pass.
    expect(ids(recommend([r("whisper-base-en", 100, 200)]))).toEqual(["whisper-base-en", "whisper-base-en", "live"]);
});
