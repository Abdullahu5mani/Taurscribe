import { describe, expect, it, test } from "bun:test";
import { isSmallModel, meetingModelFor, recommendedMeetingModel, speechModelChoices } from "../../src/utils/meetingModel";

const whisper = [
  { id: "tiny.en-q5_1", display_name: "Whisper Tiny", size_mb: 31 },
  { id: "small.en-q5_1", display_name: "Whisper Small", size_mb: 181 },
];
const granite = [{ id: "granite-speech-5-nc", display_name: "Granite Speech 5", size_mb: 600 }];
const qwen3 = [{ id: "qwen3-asr-1.7b", display_name: "Qwen3 ASR 1.7B", size_mb: 1800 }];

describe("meeting transcription model", () => {
  it("lists Granite first, then each engine largest first", () => {
    expect(speechModelChoices(whisper, granite, qwen3).map(c => c.id))
      .toEqual(["granite-speech-5-nc", "qwen3-asr-1.7b", "small.en-q5_1", "tiny.en-q5_1"]);
  });

  it("recommends Granite over a tiny dictation model", () => {
    expect(recommendedMeetingModel(speechModelChoices(whisper, granite, []), "tiny.en-q5_1")).toBe("granite-speech-5-nc");
  });

  it("keeps a capable dictation model when Granite isn't downloaded", () => {
    expect(recommendedMeetingModel(speechModelChoices(whisper, [], qwen3), "small.en-q5_1")).toBe("small.en-q5_1");
  });

  it("replaces a small dictation model with the largest download", () => {
    expect(recommendedMeetingModel(speechModelChoices(whisper, [], qwen3), "tiny.en-q5_1")).toBe("qwen3-asr-1.7b");
    expect(recommendedMeetingModel([], "tiny.en-q5_1")).toBe("tiny.en-q5_1");
  });

  it("honours a saved pick only while it is still downloaded", () => {
    const choices = speechModelChoices(whisper, granite, []);
    expect(meetingModelFor(choices, "small.en-q5_1", "tiny.en-q5_1")).toBe("small.en-q5_1");
    expect(meetingModelFor(choices, "large-v3", "tiny.en-q5_1")).toBe("granite-speech-5-nc");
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

test("Parakeet models are offered for meetings, after Granite", () => {
    const parakeet = [{ id: "parakeet-tdt-0.6b-v3", display_name: "Parakeet TDT 0.6B v3", size_mb: 740 }];
    const choices = speechModelChoices([], [{ id: "granite-speech-5", display_name: "Granite", size_mb: 948 }], [], parakeet);
    expect(choices.map(c => [c.id, c.engine])).toEqual([["granite-speech-5", "granite"], ["parakeet-tdt-0.6b-v3", "parakeet"]]);
});
