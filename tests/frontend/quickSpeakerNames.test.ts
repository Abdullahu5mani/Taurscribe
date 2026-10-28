import { expect, mock, test } from "bun:test";
import { renderHook } from "./hookHarness";

const core = { ...await import("@tauri-apps/api/core") };
mock.module("@tauri-apps/api/core", () => ({ ...core, invoke: async (cmd: string) => {
  if (cmd === "suggest_speaker_names") return [{ speaker_id: "s2", speaker_name: "Speaker 2", person_id: "p1", person_name: "Dana", similarity: 0.81, clip_path: null }];
} }));
const { QuickSpeakerNames } = await import("../../src/components/QuickSpeakerNames");
const nodes = (x: any): any[] => !x || typeof x !== "object" ? [] : Array.isArray(x) ? x.flatMap(nodes) : [x, ...nodes(x.props?.children)];
const by = (v: any, id: string) => nodes(v.handle.current).find(n => n.props?.["data-testid"] === id);
const speakers = [
  { speaker_id: "s1", name: "Speaker 1", sample: "Let's ship Friday", start_ms: 0 },
  { speaker_id: "s2", name: "Speaker 2", sample: "I'll check pricing", start_ms: 9000 },
];

test("names several speakers at once, with the vault's guess and a Me shortcut", async () => {
  let saved: any[] = [];
  const v = renderHook(() => QuickSpeakerNames({ meetingId: 80, speakers, onSave: async names => { saved = names; } })); await v.settle();
  expect(by(v, "quick-speaker-save").props.disabled).toBe(true);
  by(v, "quick-speaker-guess-s2").props.onClick(); await v.settle();
  expect(by(v, "quick-speaker-name-s2").props.value).toBe("Dana");
  by(v, "quick-speaker-me-s1").props.onClick(); await v.settle();
  expect(by(v, "quick-speaker-me-s2")).toBeUndefined();
  await by(v, "quick-speaker-save").props.onClick(); await v.settle();
  expect(saved).toEqual([{ speakerId: "s1", name: "You" }, { speakerId: "s2", name: "Dana" }]);
});

test("saving some names is allowed and failures are shown", async () => {
  const v = renderHook(() => QuickSpeakerNames({ meetingId: 80, speakers, onSave: async () => { throw new Error("Database busy"); } })); await v.settle();
  by(v, "quick-speaker-name-s1").props.onChange({ target: { value: "Sam" } }); await v.settle();
  expect(by(v, "quick-speaker-save").props.children).toBe("Save 1 of 2");
  await by(v, "quick-speaker-save").props.onClick(); await v.settle();
  expect(nodes(v.handle.current).some(n => n.props?.role === "alert" && String(n.props.children).includes("Database busy"))).toBe(true);
});
