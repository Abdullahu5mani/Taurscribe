import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
if (!globalThis.window) (globalThis as any).window = { addEventListener() {}, removeEventListener() {} };

// A stand-in for HTMLAudioElement: records what was played, from where.
const played: { url: string; at: number }[] = [];
class FakeAudio {
  currentTime = 0; volume = 1; src: string;
  onloadedmetadata: (() => void) | null = null; ontimeupdate: (() => void) | null = null;
  onended: (() => void) | null = null; onerror: (() => void) | null = null; onpause: any = null; onplay: any = null;
  constructor(src: string) { this.src = src; }
  load() { this.onloadedmetadata?.(); }
  play() { played.push({ url: this.src, at: this.currentTime }); return Promise.resolve(); }
  pause() {}
}
(globalThis as any).Audio = FakeAudio;

const core = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...core, invoke: async (cmd: string) => {
  if (cmd === "suggest_speaker_names") return [{ speaker_id: "s2", speaker_name: "Speaker 2", person_id: "p", person_name: "Dana", similarity: 0.82, clip_path: null }];
  if (cmd === "list_speaker_vault") return [{ id: "p", name: "Dana" }, { id: "q", name: "Sam" }];
  throw new Error(cmd);
} }));
const { SpeakerNamingDialog, sampleTurns, clipRange, isPlaceholderName } = await import("../../../src/meetings/SpeakerNamingDialog");
const nodes = (x: any): any[] => !x || typeof x !== "object" ? [] : Array.isArray(x) ? x.flatMap(nodes) : [x, ...nodes(x.props?.children)];
const by = (v: any, id: string) => nodes(v.handle.current).find(n => n.props?.["data-testid"] === id);
const text = (n: any): string => typeof n === "string" || typeof n === "number" ? String(n) : !n || typeof n !== "object" ? "" : Array.isArray(n) ? n.map(text).join("") : text(n.props?.children);

const turns = [
  { speaker_id: "s2", speaker_name: "Speaker 2", start_ms: 1000, end_ms: 1400, text: "Hi" },
  { speaker_id: "s2", speaker_name: "Speaker 2", start_ms: 5000, end_ms: 9500, text: "Let's ship the beta on Friday after the review" },
  { speaker_id: "s2", speaker_name: "Speaker 2", start_ms: 20000, end_ms: 23000, text: "Sounds good to me" },
  { speaker_id: "s3", speaker_name: "Speaker 3", start_ms: 30000, end_ms: 34000, text: "I can take the docs" },
];
let renamed: [string, string][] = [], filed: string[] = [], closed = 0;
const props = () => ({
  meetingId: 9, speakers: [{ speaker_id: "s2", name: "Speaker 2" }, { speaker_id: "s3", name: "Speaker 3" }], turns,
  audioUrl: "asset://meeting.webm", knownNames: ["Speaker 2", "Alex", "You"],
  onRename: async (id: string, name: string) => { renamed.push([id, name]); },
  onBackground: async (id: string) => { filed.push(id); },
  onClose: () => { closed++; },
});
beforeEach(() => { played.length = 0; renamed = []; filed = []; closed = 0; });

test("placeholder names are the ones that need naming", () => {
  for (const name of ["Speaker 2", "speaker3", "Unknown", "Remote participant", ""]) expect(isPlaceholderName(name)).toBe(true);
  for (const name of ["Dana", "You", "Speaker of the House"]) expect(isPlaceholderName(name)).toBe(false);
});

test("samples prefer a few seconds of real speech, and clips stay short", () => {
  expect(sampleTurns(turns, "s2").map(t => t.start_ms)).toEqual([5000, 20000, 1000]);
  expect(clipRange({ speaker_id: "s2", speaker_name: "", start_ms: 5000, end_ms: 30000 })).toEqual([4850, 11850]);
});

test("each speaker's sample plays from the meeting audio as it comes up", async () => {
  const v = renderHook(() => SpeakerNamingDialog(props())); await v.settle();
  expect(played).toEqual([{ url: "asset://meeting.webm", at: 4.85 }]);
  expect(text(by(v, "speaker-naming-dialog"))).toContain("Let's ship the beta");
  by(v, "speaker-naming-another").props.onClick(); await v.settle();
  expect(played.at(-1)).toEqual({ url: "asset://meeting.webm", at: 19.85 });
});

test("naming saves and moves to the next speaker; the last closes", async () => {
  const v = renderHook(() => SpeakerNamingDialog(props())); await v.settle();
  expect(by(v, "speaker-naming-guess")).toBeDefined(); // the vault thinks it's Dana
  by(v, "speaker-naming-guess").props.onClick(); await v.settle();
  by(v, "speaker-naming-save").props.onClick(); await v.settle();
  expect(renamed).toEqual([["s2", "Dana"]]);
  expect(text(by(v, "speaker-naming-dialog"))).toContain("Speaker 3 · 2 of 2");
  by(v, "speaker-naming-name").props.onChange({ target: { value: "Sam" } }); await v.settle();
  by(v, "speaker-naming-save").props.onClick(); await v.settle();
  expect(renamed).toEqual([["s2", "Dana"], ["s3", "Sam"]]);
  expect(closed).toBe(1);
});

test("background / not our team files the voice away; skip changes nothing", async () => {
  const v = renderHook(() => SpeakerNamingDialog(props())); await v.settle();
  by(v, "speaker-naming-background").props.onClick(); await v.settle();
  expect(filed).toEqual(["s2"]);
  by(v, "speaker-naming-skip").props.onClick(); await v.settle();
  expect(renamed).toEqual([]); expect(closed).toBe(1);
});

test("known names come from the vault and the meeting, without placeholders or You", async () => {
  const v = renderHook(() => SpeakerNamingDialog(props())); await v.settle();
  const options = nodes(v.handle.current).filter(n => n.type === "option").map(n => n.props.value);
  expect(options).toEqual(["Alex", "Dana", "Sam"]);
});

test("a failed save keeps the speaker and shows why", async () => {
  const v = renderHook(() => SpeakerNamingDialog({ ...props(), onRename: async () => { throw new Error("Speakers are still being updated"); } })); await v.settle();
  by(v, "speaker-naming-name").props.onChange({ target: { value: "Dana" } }); await v.settle();
  by(v, "speaker-naming-save").props.onClick(); await v.settle();
  expect(text(by(v, "speaker-naming-dialog"))).toContain("Speakers are still being updated");
  expect(text(by(v, "speaker-naming-dialog"))).toContain("1 of 2");
});

test("people already named in the meeting are one click away, and picking one merges", async () => {
  const merged: [string, string][] = [];
  const view = renderHook(() => SpeakerNamingDialog({ ...props(),
    people: [{ speaker_id: "you", name: "You" }, { speaker_id: "s1", name: "Grace" }, { speaker_id: "s2", name: "Speaker 2" }, { speaker_id: "background", name: "Background" }],
    onMerge: async (from: string, into: string) => { merged.push([from, into]); } }));
  await view.settle();
  // Only real people are offered: not the placeholder itself, not background.
  expect(by(view, "speaker-naming-merge-s1")).toBeTruthy();
  expect(by(view, "speaker-naming-merge-you")).toBeTruthy();
  expect(by(view, "speaker-naming-merge-background")).toBeFalsy();
  by(view, "speaker-naming-merge-s1").props.onClick(); await view.settle();
  expect(merged).toEqual([["s2", "s1"]]);
  // Typing a name that's already in the meeting merges too.
  by(view, "speaker-naming-name").props.onChange({ target: { value: "grace" } }); await view.settle();
  expect(text(by(view, "speaker-naming-save"))).toBe("Merge with Grace");
  by(view, "speaker-naming-save").props.onClick(); await view.settle();
  expect(merged).toEqual([["s2", "s1"], ["s3", "s1"]]);
  expect(renamed).toEqual([]);
  view.unmount();
});

test("a name given in the dialog is offered for the next speaker", async () => {
  const merged: [string, string][] = [];
  const view = renderHook(() => SpeakerNamingDialog({ ...props(), people: [], onMerge: async (from: string, into: string) => { merged.push([from, into]); } }));
  await view.settle();
  by(view, "speaker-naming-name").props.onChange({ target: { value: "Abdullah" } }); await view.settle();
  by(view, "speaker-naming-save").props.onClick(); await view.settle();
  expect(renamed).toEqual([["s2", "Abdullah"]]);
  by(view, "speaker-naming-merge-s2").props.onClick(); await view.settle();
  expect(merged).toEqual([["s3", "s2"]]);
  view.unmount();
});
