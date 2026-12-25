import { expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
import { looksLikeFileName } from "../../../src/meetings/meetingNames";

let calls: { cmd: string; args: any }[] = [];
let renamedSince: Record<number, string> = {};
const core = { ...await import("@tauri-apps/api/core") };
mock.module("@tauri-apps/api/core", () => ({ ...core, invoke: async (cmd: string, args: any) => {
  calls.push({ cmd, args });
  if (cmd === "suggest_meeting_title") {
    if (args.meetingId === 2) throw new Error("no transcript");
    return `Name for ${args.meetingId}`;
  }
  if (cmd === "get_meeting_detail") return { title: renamedSince[args.meetingId] };
} }));
const { BulkNameSuggestions } = await import("../../../src/meetings/BulkNameSuggestions");
const nodes = (x: any): any[] => !x || typeof x !== "object" ? [] : Array.isArray(x) ? x.flatMap(nodes) : [x, ...nodes(x.props?.children)];
const by = (v: any, id: string) => nodes(v.handle.current).find(n => n.props?.["data-testid"] === id);

test("file-name titles are spotted, real names are not", () => {
  for (const t of ["80-2026-10-19-09-43-30", "20260914_110230", "Recording 12.m4a", "New Recording 3", "", "call_1730918400123"]) expect(looksLikeFileName(t)).toBe(true);
  for (const t of ["Processor and credit union launch timeline", "Weekly sync", "Q3 2026 planning", "Zoom"]) expect(looksLikeFileName(t)).toBe(false);
});

test("names are suggested one meeting at a time and only applied when chosen", async () => {
  calls = [];
  let renamed = 0;
  const v = renderHook(() => BulkNameSuggestions({ meetings: [{ id: 1, title: "70-2026" }, { id: 2, title: "71-2026" }, { id: 3, title: "72-2026" }], onRenamed: () => { renamed++; }, onOpen: () => {}, onClose: () => {} }));
  for (let i = 0; i < 6; i++) await v.settle();
  expect(calls.filter(c => c.cmd === "suggest_meeting_title").map(c => c.args.meetingId)).toEqual([1, 2, 3]);
  expect(calls.some(c => c.cmd === "update_meeting_title")).toBe(false);
  expect(by(v, "bulk-name-2").props.className).toContain("failed");
  await by(v, "bulk-name-use-all").props.onClick(); for (let i = 0; i < 4; i++) await v.settle();
  expect(calls.filter(c => c.cmd === "update_meeting_title").map(c => c.args)).toEqual([{ meetingId: 1, title: "Name for 1" }, { meetingId: 3, title: "Name for 3" }]);
  expect(renamed).toBe(2);
});

test("a title you typed while names were being suggested is kept", async () => {
  calls = [];
  renamedSince = {};
  const v = renderHook(() => BulkNameSuggestions({ meetings: [{ id: 1, title: "70-2026" }, { id: 3, title: "72-2026" }], onRenamed: () => {}, onOpen: () => {}, onClose: () => {} }));
  for (let i = 0; i < 6; i++) await v.settle();
  renamedSince = { 3: "Q3 planning with Dana" };
  by(v, "bulk-name-use-all").props.onClick(); for (let i = 0; i < 6; i++) await v.settle();
  expect(calls.filter(c => c.cmd === "update_meeting_title").map(c => c.args)).toEqual([{ meetingId: 1, title: "Name for 1" }]);
  expect(JSON.stringify(by(v, "bulk-name-3"))).toContain("Q3 planning with Dana");
  expect(JSON.stringify(by(v, "bulk-name-3"))).toContain("Kept your title");
  expect(by(v, "bulk-name-use-3")).toBeUndefined();
  renamedSince = {};
});
