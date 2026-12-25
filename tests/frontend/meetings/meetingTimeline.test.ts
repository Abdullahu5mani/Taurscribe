import { expect, test } from "bun:test";
import { conversationBlocks, spokenAt, speakerCountHint, wordAt } from "../../../src/meetings/meetingTimeline";
const turn = (id: string, start: number, end: number, text = id) => ({ speaker_id: id, speaker_name: id, start_ms: start, end_ms: end, channel: 1, text });
test("display joins adjacent turns without mutating originals or inventing speech in gaps", () => {
  const source = [turn("a",0,1000), turn("a",1500,2000), turn("b",2000,3000), turn("a",3000,4000)];
  const blocks = conversationBlocks(source);
  expect(blocks.length).toBe(3); expect(source.length).toBe(4); expect(source[0].end_ms).toBe(1000);
  expect(blocks[0].text).toBe("a a"); expect(spokenAt(blocks[0].intervals,1.25)).toBe(false);
  expect(spokenAt(blocks[0].intervals,1.5)).toBe(true); expect(spokenAt(blocks[0].intervals,2)).toBe(false);
});
test("overlapping speakers both highlight, including fractional scrub positions", () => {
  const blocks = conversationBlocks([turn("a",0,2000),turn("b",1000,3000)]);
  expect(blocks.filter(b=>spokenAt(b.intervals,1.001)).length).toBe(2);
  expect(blocks.filter(b=>spokenAt(b.intervals,3)).length).toBe(0);
});

test("wordAt is the word with start_ms <= ms < end_ms, otherwise -1", () => {
  const words = [
    { text: "one", start_ms: 0, end_ms: 100 },
    { text: "two", start_ms: 200, end_ms: 400 },
    { text: "three", start_ms: 400, end_ms: 500 },
  ];
  expect(wordAt(words, 0)).toBe(0);
  expect(wordAt(words, 99)).toBe(0);
  expect(wordAt(words, 100)).toBe(-1);
  expect(wordAt(words, 199)).toBe(-1);
  expect(wordAt(words, 200)).toBe(1);
  expect(wordAt(words, 399)).toBe(1);
  expect(wordAt(words, 400)).toBe(2);
  expect(wordAt(words, 499)).toBe(2);
  expect(wordAt(words, 500)).toBe(-1);
  expect(wordAt([], 250)).toBe(-1);
});

test("speaker count is optional but rejects invalid or fractional counts", () => {
  expect(speakerCountHint("")).toBeNull(); expect(speakerCountHint("4")).toBe(4);
  for (const bad of ["0","33","2.5","unknown"]) expect(() => speakerCountHint(bad)).toThrow("1–32");
});
