import { expect, test } from "bun:test";
import { localDateTimeToIso, speakerList, toLocalDateTimeInput, transcriptPreviewSummary } from "../../../src/meetings/transcriptImport";

test("datetime-local values round-trip through local time", () => {
  const date = new Date(2026, 11, 3, 9, 5);
  expect(toLocalDateTimeInput(date)).toBe("2026-12-03T09:05");
  expect(localDateTimeToIso("2026-12-03T09:05")).toBe(date.toISOString());
  expect(localDateTimeToIso("")).toBeNull();
  expect(localDateTimeToIso("not a date")).toBeNull();
});

test("the preview line counts speakers, turns and length", () => {
  const preview = { format: "WebVTT captions", speakers: ["Ann", "Ben", "Cy", "Di"], turns: 132, words: 900, duration_ms: 32 * 60_000, file_name: null, started_at: null };
  expect(transcriptPreviewSummary(preview)).toBe("WebVTT captions · 4 speakers, 132 turns detected · about 32 min");
  expect(transcriptPreviewSummary({ ...preview, speakers: ["Ann"], turns: 1, duration_ms: 20_000 })).toBe("WebVTT captions · 1 speaker, 1 turn detected · under a minute");
  expect(transcriptPreviewSummary({ ...preview, duration_ms: 95 * 60_000 })).toContain("about 1 h 35 min");
});

test("long speaker lists are shortened", () => {
  expect(speakerList(["Ann", "Ben"])).toBe("Ann, Ben");
  expect(speakerList(["A", "B", "C", "D", "E", "F"])).toBe("A, B, C, D and 2 more");
});
