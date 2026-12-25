import { expect, test } from "bun:test";
import { clipFileName, clipPage, clipPathHeader, layoutClipLines, wordSpoken, wordsStarted } from "../../../src/meetings/clipVideo";

const words = [
  { text: "We", start_ms: 1000, end_ms: 1200 },
  { text: "ship", start_ms: 1200, end_ms: 1500 },
  { text: "Friday.", start_ms: 1800, end_ms: 2300 },
];

test("words count as spoken once they start, and the current one ends in a pause", () => {
  expect(wordsStarted(words, 999)).toBe(0);
  expect(wordsStarted(words, 1000)).toBe(1);
  expect(wordSpoken(words, 1300)).toBe(1);
  // The pause between "ship" and "Friday.": nothing is being said, both stay spoken.
  expect(wordSpoken(words, 1600)).toBe(-1);
  expect(wordsStarted(words, 1600)).toBe(2);
  expect(wordSpoken(words, 2400)).toBe(-1);
  expect(wordsStarted(words, 2400)).toBe(3);
});

test("lines wrap at the width and pages follow the latest word", () => {
  // Every character is 10 px wide; a line holds 100 px.
  const lines = layoutClipLines(["aaaa", "bbbb", "cc", "dddddddddddd", "e"], t => t.length * 10, 100);
  expect(lines).toEqual([[0, 1], [2], [3], [4]]);
  expect(clipPage(lines, 0, 2)).toBe(0);
  expect(clipPage(lines, 3, 2)).toBe(0);
  expect(clipPage(lines, 4, 2)).toBe(1);
  expect(clipPage(lines, 5, 2)).toBe(1);
});

test("clip filenames are safe and say who and when", () => {
  expect(clipFileName("Sam", 62_400, "mp4")).toBe("Sam at 1-02.mp4");
  expect(clipFileName("A/B: \"C\"", 3_725_000, "wav")).toBe("AB C at 1-02-05.wav");
  expect(clipFileName("  ", 0, "mp4")).toBe("Passage at 0-00.mp4");
});

test("the save path survives the ASCII-only header", () => {
  const hex = clipPathHeader("/Users/sam/Café/Sam — 1.mp4");
  expect(hex).toMatch(/^[0-9a-f]+$/);
  const bytes = new Uint8Array(hex.match(/../g)!.map(h => parseInt(h, 16)));
  expect(new TextDecoder().decode(bytes)).toBe("/Users/sam/Café/Sam — 1.mp4");
});
