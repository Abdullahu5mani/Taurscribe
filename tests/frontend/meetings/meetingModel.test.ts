import { describe, expect, it, test } from "bun:test";
import { defaultFinalModel, defaultLiveModel, isSmallModel, liveModelFor, meetingLiveChoice, meetingModelFor, recommendedMeetingModel, speechModelChoices } from "../../../src/meetings/meetingModel";

const whisper = [
  { id: "tiny.en-q5_1", display_name: "Whisper Tiny", size_mb: 31 },
  { id: "small.en-q5_1", display_name: "Whisper Small", size_mb: 181 },
];
const granite = [{ id: "granite-speech-5-nc", display_name: "Granite Speech 5", size_mb: 600 }];
const cohere2 = [
  { id: "cohere-transcribe-2.0-nano", display_name: "Cohere Transcribe 2 Nano", size_mb: 528 },
  { id: "cohere-transcribe-2.0", display_name: "Cohere Transcribe 2", size_mb: 2350 },
];
const largeWhisper = [...whisper, { id: "large-v3-turbo", display_name: "Whisper Large V3 Turbo", size_mb: 1600 }];

describe("meeting transcription model", () => {
  it("the live transcript defaults to Cohere Nano, or to a Granite already here without it", () => {
    const all = speechModelChoices(whisper, granite, cohere2);
    expect(defaultLiveModel(all)).toBe("cohere-transcribe-2.0-nano");
    expect(defaultLiveModel(speechModelChoices(whisper, granite, []))).toBe("granite-speech-5-nc");
    expect(defaultLiveModel(speechModelChoices(whisper, [], [cohere2[1]]))).toBeNull();
    // Someone who chose Granite keeps it.
    expect(liveModelFor(all, "granite-speech-5-nc")).toBe("granite-speech-5-nc");
    expect(liveModelFor(all, "cohere-transcribe-2.0-nano")).toBe("cohere-transcribe-2.0-nano");
    // A saved live model that was deleted falls back to the default.
    expect(liveModelFor(all, "large-v3")).toBe("cohere-transcribe-2.0-nano");
    expect(meetingLiveChoice("small.en-q5_1", whisper, granite, cohere2)).toEqual({ engine: "whisper", id: "small.en-q5_1" });
    expect(meetingLiveChoice(null, whisper, [], [])).toBeNull();
  });

  it("the final transcript defaults to Cohere 2B, then Nano, then Granite, then keeping the live one", () => {
    expect(defaultFinalModel(speechModelChoices(whisper, granite, cohere2))).toBe("cohere-transcribe-2.0");
    expect(defaultFinalModel(speechModelChoices(whisper, granite, [cohere2[0]]))).toBe("cohere-transcribe-2.0-nano");
    expect(defaultFinalModel(speechModelChoices(whisper, granite, []))).toBe("granite-speech-5-nc");
    expect(defaultFinalModel(speechModelChoices(largeWhisper, [], []))).toBeNull();
  });

  it("lists Cohere Transcribe first, then Granite and Whisper, each engine largest first", () => {
    expect(speechModelChoices(whisper, granite, cohere2).map(c => c.id))
      .toEqual(["cohere-transcribe-2.0", "cohere-transcribe-2.0-nano", "granite-speech-5-nc", "small.en-q5_1", "tiny.en-q5_1"]);
  });

  it("recommends Cohere Transcribe 2 when it's downloaded, then Nano, over Granite", () => {
    expect(recommendedMeetingModel(speechModelChoices(whisper, granite, cohere2), "tiny.en-q5_1")).toBe("cohere-transcribe-2.0");
    expect(recommendedMeetingModel(speechModelChoices(whisper, granite, [cohere2[0]]), "small.en-q5_1")).toBe("cohere-transcribe-2.0-nano");
  });

  it("recommends Granite over a tiny dictation model", () => {
    expect(recommendedMeetingModel(speechModelChoices(whisper, granite, []), "tiny.en-q5_1")).toBe("granite-speech-5-nc");
  });

  it("keeps a capable dictation model when neither Cohere nor Granite is downloaded", () => {
    expect(recommendedMeetingModel(speechModelChoices(largeWhisper, [], []), "small.en-q5_1")).toBe("small.en-q5_1");
  });

  it("replaces a small dictation model with the largest download", () => {
    expect(recommendedMeetingModel(speechModelChoices(largeWhisper, [], []), "tiny.en-q5_1")).toBe("large-v3-turbo");
    expect(recommendedMeetingModel([], "tiny.en-q5_1")).toBe("tiny.en-q5_1");
  });

  it("honours a saved pick only while it is still downloaded", () => {
    const choices = speechModelChoices(whisper, granite, []);
    expect(meetingModelFor(choices, "small.en-q5_1", "tiny.en-q5_1")).toBe("small.en-q5_1");
    expect(meetingModelFor(choices, "large-v3", "tiny.en-q5_1")).toBe("granite-speech-5-nc");
    // Imports have no live transcript to keep: "live" uses the default.
    expect(meetingModelFor(speechModelChoices(whisper, granite, cohere2), "live", "tiny.en-q5_1")).toBe("cohere-transcribe-2.0");
  });

  it("treats tiny and base Whisper as small", () => {
    expect(isSmallModel("tiny.en-q5_1")).toBe(true);
    expect(isSmallModel("base.en")).toBe(true);
    expect(isSmallModel("granite-speech-5-nc")).toBe(false);
  });
});

test("meetings prefer the Apache Granite build over the non-commercial one", () => {
    const both = [
        { id: "granite-speech-5-nc", display_name: "Granite Speech 5 (non-commercial)", size_mb: 948 },
        { id: "granite-speech-5", display_name: "Granite Speech 5", size_mb: 948 },
    ];
    expect(recommendedMeetingModel(speechModelChoices([], both, []), null)).toBe("granite-speech-5");
});

test("recommended and default models prefer granite-speech-5, then granite-speech-5-nc, then any Granite", () => {
    const apache = { id: "granite-speech-5", display_name: "Granite Speech 5", size_mb: 100 };
    const nc = { id: "granite-speech-5-nc", display_name: "Granite Speech 5 NC", size_mb: 900 };
    const other = { id: "granite-tdt-0.6b-v2", display_name: "Granite TDT", size_mb: 2000 };
    const choices = (granite: typeof apache[]) => speechModelChoices([], granite, []);
    expect(recommendedMeetingModel(choices([other, nc, apache]), "tiny.en")).toBe("granite-speech-5");
    expect(defaultLiveModel(choices([other, nc, apache]))).toBe("granite-speech-5");
    expect(recommendedMeetingModel(choices([other, nc]), "tiny.en")).toBe("granite-speech-5-nc");
    expect(defaultLiveModel(choices([other, nc]))).toBe("granite-speech-5-nc");
    expect(recommendedMeetingModel(choices([other]), "tiny.en")).toBe("granite-tdt-0.6b-v2");
    expect(defaultLiveModel(choices([other]))).toBe("granite-tdt-0.6b-v2");
});

test("Cohere Transcribe models are offered for meetings, before Granite", () => {
    const choices = speechModelChoices([], [{ id: "granite-speech-5", display_name: "Granite", size_mb: 948 }], [cohere2[0]]);
    expect(choices.map(c => [c.id, c.engine])).toEqual([["cohere-transcribe-2.0-nano", "cohere2"], ["granite-speech-5", "granite"]]);
});
