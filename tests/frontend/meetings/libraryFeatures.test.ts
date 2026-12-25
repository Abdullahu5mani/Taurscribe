import { describe, expect, test } from "bun:test";
import {
  transcriptDiff,
  correctionSuggestion,
} from "../../../src/dictation/transcriptDiff";
import {
  matchAppProfile,
  validateProfiles,
  type AppProfile,
} from "../../../src/dictation/appProfiles";
const profile = (patch: Partial<AppProfile> = {}): AppProfile => ({
  id: "one",
  name: "Work",
  pattern: "Mail",
  enabled: true,
  style: "Clean",
  vocabulary: ["Taurscribe"],
  ...patch,
});
describe("transcript review", () => {
  test("a deleted phrase remains visible and both originals reconstruct exactly", () => {
    const before = "Buy apples, oranges, spinach and carrots.\nThanks!",
      after = "Buy apples.\nThanks!";
    const diff = transcriptDiff(before, after);
    expect(
      diff
        .filter((d) => d.kind !== "added")
        .map((d) => d.text)
        .join(""),
    ).toBe(before);
    expect(
      diff
        .filter((d) => d.kind !== "removed")
        .map((d) => d.text)
        .join(""),
    ).toBe(after);
    expect(
      diff
        .filter((d) => d.kind === "removed")
        .map((d) => d.text)
        .join(""),
    ).toContain("spinach");
  });
  test("bounded diff preserves long transcripts, emoji and whitespace", () => {
    for (const [a, b] of [
      ["α 👩🏽‍💻\n hi", "α 👩🏽‍💻  hello"],
      ["a ".repeat(1000), "b ".repeat(1000)],
      ["", "new"],
      ["old", ""],
    ]) {
      const d = transcriptDiff(a, b);
      expect(
        d
          .filter((p) => p.kind !== "added")
          .map((p) => p.text)
          .join(""),
      ).toBe(a);
      expect(
        d
          .filter((p) => p.kind !== "removed")
          .map((p) => p.text)
          .join(""),
      ).toBe(b);
    }
  });
  test("spelling suggestions include capitalization and reject absent replacements", () => {
    expect(correctionSuggestion("open tori now", "open Tauri now")).toEqual({
      soundsLike: "tori",
      correct: "Tauri",
    });
    expect(correctionSuggestion("use taurscribe", "use Taurscribe")).toEqual({
      soundsLike: "taurscribe",
      correct: "Taurscribe",
    });
    expect(correctionSuggestion("words", "")).toBeNull();
    expect(correctionSuggestion("same", "same")).toBeNull();
  });
});
describe("app profiles", () => {
  test("most specific enabled match wins without mutating saved order", () => {
    const p = [
      profile(),
      profile({ id: "two", pattern: "Mail — Project", name: "Project" }),
      profile({ id: "off", pattern: "Mail — Project launch", enabled: false }),
    ];
    expect(matchAppProfile(p, "MAIL — PROJECT launch")?.id).toBe("two");
    expect(p[0].id).toBe("one");
    expect(matchAppProfile(p, "")).toBeNull();
    expect(matchAppProfile(p, "Terminal")).toBeNull();
  });
  test("validation trims fields, deduplicates vocabulary and rejects invalid saved data", () => {
    expect(
      validateProfiles([
        profile({ name: " Work ", vocabulary: [" Word ", "word", ""] }),
      ])[0],
    ).toMatchObject({ name: "Work", vocabulary: ["word"] });
    for (const invalid of [
      null,
      {},
      [profile(), profile()],
      [profile({ pattern: "" })],
      [profile({ style: "unknown" as any })],
      [profile({ vocabulary: ["x".repeat(121)] })],
    ])
      expect(() => validateProfiles(invalid)).toThrow();
  });
});
