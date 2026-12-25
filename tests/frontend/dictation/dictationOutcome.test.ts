import { beforeEach, expect, mock, test } from "bun:test";
import type { RecordingOutcome } from "../../../src/shared/types/session";
import type { SaveTranscriptHistoryArgs } from "../../../src/shared/types/transcript";

const calls: [string, Record<string, unknown>][] = [];
let failing = new Set<string>();
const core = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...core, invoke: async (cmd: string, args: Record<string, unknown>) => {
  calls.push([cmd, args]);
  if (failing.has(cmd)) throw new Error(`${cmd} failed`);
  return null;
} }));
const { afterTextNotice, pasteFailure, preview, storeFinalText } = await import("../../../src/dictation/dictationOutcome");

const outcome = (history: RecordingOutcome["history"]): RecordingOutcome => ({
  warnings: [], recording_path: null, transcript: "raw text", kind: "dictation", meeting_id: null,
  duration_ms: 1200, too_short: false, history,
});
const final = (history: RecordingOutcome["history"], profileName?: string) => ({
  outcome: outcome(history), text: "Final text.", grammarApplied: true, processingTimeMs: 300,
  durationMs: 1200, engine: "granite", modelId: "granite-speech-5", profileName,
});

beforeEach(() => { calls.length = 0; failing = new Set(); });

test("a row the backend saved gets the final text and the profile label", async () => {
  const result = await storeFinalText(final({ status: "saved", id: 7 }, "Slack"));
  expect(result).toEqual({ error: null, title: "Final edits not saved to history", saved: true });
  expect(calls.map(([cmd]) => cmd)).toEqual(["update_transcript_history", "set_transcript_profile"]);
  expect(calls[0][1]).toMatchObject({ id: 7, transcript: "Final text.", grammarLlmUsed: true });
});

test("a failed update keeps the recognized text and says the edits were lost", async () => {
  failing.add("update_transcript_history");
  failing.add("set_transcript_profile");
  const result = await storeFinalText(final({ status: "saved", id: 7 }, "Slack"));
  expect(result.saved).toBe(true);
  // The first problem is the one reported.
  expect(result.error).toContain("final edits could not be stored");
  expect(result.title).toBe("Final edits not saved to history");
});

test("a missing profile label alone gets its own title", async () => {
  failing.add("set_transcript_profile");
  const result = await storeFinalText(final({ status: "saved", id: 7 }, "Slack"));
  expect(result.title).toBe("Profile label not saved");
});

test("a row the backend could not save is saved once more, and a second failure names the kept recording", async () => {
  const ok = await storeFinalText(final({ status: "not_saved", error: "disk full", recording_path: "/r.wav" }));
  expect(ok).toMatchObject({ error: null, saved: true });
  expect(calls[0]).toEqual(["save_transcript_history", expect.objectContaining({ originalTranscript: "raw text", audioSource: "microphone" })]);
  failing.add("save_transcript_history");
  const failed = await storeFinalText(final({ status: "not_saved", error: "disk full", recording_path: "/r.wav" }));
  expect(failed.saved).toBe(false);
  expect(failed.error).toBe("It couldn't be saved to history (disk full). The recording is kept at /r.wav.");
});

test("a history retry sends the same save_transcript_history fields", async () => {
  await storeFinalText(final({ status: "not_saved", error: "disk full", recording_path: "/r.wav" }));
  const savedArgs = {
    transcript: "Final text.",
    originalTranscript: "raw text",
    engine: "granite",
    durationMs: 1200,
    grammarLlmUsed: true,
    processingTimeMs: 300,
    modelId: "granite-speech-5",
    audioSource: "microphone",
  } satisfies SaveTranscriptHistoryArgs;
  expect(calls[0]).toEqual(["save_transcript_history", savedArgs]);
  expect(calls).toHaveLength(1);
});

test("skipped history writes nothing", async () => {
  expect((await storeFinalText(final({ status: "skipped" }))).saved).toBe(false);
  expect(calls).toEqual([]);
});

test("notices: history problems first, then capture, then grammar", () => {
  const capture = { level: "warning" as const, code: "recording_incomplete", title: "Recording needs attention", message: "Audio dropped.", sticky: true };
  const grammar = { level: "warning" as const, code: "unknown", title: "Grammar correction failed", message: "Grammar failed.", sticky: true };
  const lost = { error: "Not saved.", title: "Transcript not saved to history", saved: false };
  const fine = { error: null, title: "", saved: true };
  expect(afterTextNotice(lost, capture, grammar)?.message).toBe("Not saved. Audio dropped. Grammar failed.");
  expect(afterTextNotice(fine, capture, grammar)).toMatchObject({ code: "recording_incomplete", message: "Audio dropped. Grammar failed." });
  expect(afterTextNotice(fine, null, grammar)).toBe(grammar);
  expect(afterTextNotice(fine, null, null)).toBeNull();
});

test("paste failures are worded by cause", () => {
  expect(pasteFailure("secure_input_enabled").code).toBe("paste_blocked_secure_input");
  expect(pasteFailure("console_window").code).toBe("paste_blocked_console");
  expect(pasteFailure("elevated")).toEqual({ message: "Couldn't paste — that app is running as administrator, so copy the text from here", code: "paste_blocked_elevated" });
  expect(pasteFailure("whatever")).toEqual({ message: "Couldn't paste — transcript is shown above", code: "paste_failed" });
  expect(preview("x".repeat(61))).toBe(`${"x".repeat(60)}…`);
  expect(preview("short")).toBe("short");
});
