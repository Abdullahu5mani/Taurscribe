import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
import { toLocalDateTimeInput } from "../../../src/meetings/transcriptImport";

const calls: { cmd: string; args: any }[] = [];
let picker: string | null = null;
let importResult: () => Promise<number>;
const preview = (overrides: object = {}) => ({ format: "WebVTT captions", speakers: ["Ann", "Ben"], turns: 12, words: 300, duration_ms: 600_000, file_name: null, started_at: null, ...overrides });
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string, args: any) => {
  calls.push({ cmd, args });
  if (cmd === "preview_meeting_transcript") {
    if (args.path) return preview({ file_name: "Team call", started_at: "2026-12-01T15:00:00Z" });
    if (args.text.includes("nothing")) throw "No transcript text was found.";
    return preview({ format: "Speaker-labelled lines" });
  }
  if (cmd === "import_meeting_transcript") return importResult();
  throw new Error(cmd);
} }));
const realDialog = { ...(await import("@tauri-apps/plugin-dialog")) };
mock.module("@tauri-apps/plugin-dialog", () => ({ ...realDialog, open: async () => picker }));
const { MeetingTranscriptImport } = await import("../../../src/meetings/MeetingTranscriptImport");
const nodes = (root: any): any[] => root == null || typeof root !== "object" ? [] : Array.isArray(root) ? root.flatMap(nodes) : [root, ...nodes(root.props?.children)];
const byTest = (root: any, id: string) => nodes(root).find(n => n.props?.["data-testid"] === id);
const content = (root: any): string => root == null || typeof root === "boolean" ? "" : typeof root !== "object" ? String(root) : Array.isArray(root) ? root.map(content).join(" ") : content(root.props?.children);
const sleep = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

const fixture = () => {
  const completed: number[] = [];
  const view = renderHook(() => MeetingTranscriptImport({ onComplete: id => completed.push(id) }));
  return { ...view, completed, find: (id: string) => byTest(view.handle.current, id) };
};
beforeEach(() => { calls.length = 0; picker = "/exports/Team call.vtt"; importResult = async () => 51; });

test("a chosen file fills the title and date, previews, and imports by path", async () => {
  const view = fixture(); await view.settle();
  view.find("meeting-transcript-import-open").props.onClick(); await view.settle();
  expect(view.find("meeting-transcript-import-submit").props.disabled).toBe(true);
  await view.find("meeting-transcript-import-browse").props.onClick(); await view.settle();
  expect(view.find("meeting-transcript-import-title-input").props.value).toBe("Team call");
  expect(view.find("meeting-transcript-import-when").props.value).toBe(toLocalDateTimeInput(new Date("2026-12-01T15:00:00Z")));
  expect(content(view.find("meeting-transcript-import-preview"))).toContain("2 speakers, 12 turns detected");
  expect(view.find("meeting-transcript-import-text")).toBeUndefined();
  await view.find("meeting-transcript-import-submit").props.onClick(); await view.settle();
  const args = calls.find(c => c.cmd === "import_meeting_transcript")!.args;
  expect(args).toMatchObject({ text: null, path: "/exports/Team call.vtt", title: "Team call", startedAt: "2026-12-01T15:00:00.000Z" });
  expect(view.completed).toEqual([51]);
  expect(view.find("meeting-transcript-import-modal")).toBeUndefined();
});

test("pasted text is previewed after typing pauses; a typed title is kept", async () => {
  const view = fixture(); await view.settle();
  view.find("meeting-transcript-import-open").props.onClick(); await view.settle();
  view.find("meeting-transcript-import-title-input").props.onChange({ target: { value: "Standup" } }); await view.settle();
  view.find("meeting-transcript-import-text").props.onChange({ target: { value: "Ann: hi\nBen: hello" } }); await view.settle();
  expect(calls.some(c => c.cmd === "preview_meeting_transcript")).toBe(false);
  await sleep(350); await view.settle();
  expect(content(view.find("meeting-transcript-import-preview"))).toContain("Speaker-labelled lines");
  await view.find("meeting-transcript-import-submit").props.onClick(); await view.settle();
  expect(calls.find(c => c.cmd === "import_meeting_transcript")!.args).toMatchObject({ text: "Ann: hi\nBen: hello", path: null, title: "Standup" });
});

test("unreadable text and failed imports show their errors in the dialog", async () => {
  const view = fixture(); await view.settle();
  view.find("meeting-transcript-import-open").props.onClick(); await view.settle();
  view.find("meeting-transcript-import-text").props.onChange({ target: { value: "nothing" } }); await view.settle();
  await sleep(350); await view.settle();
  expect(content(view.find("meeting-transcript-import-preview"))).toContain("No transcript text");
  expect(view.find("meeting-transcript-import-submit").props.disabled).toBe(true);

  view.find("meeting-transcript-import-text").props.onChange({ target: { value: "Ann: hi\nBen: hello" } }); await view.settle();
  await sleep(350); await view.settle();
  importResult = async () => { throw "Wait for the storage folder move to finish"; };
  await view.find("meeting-transcript-import-submit").props.onClick(); await view.settle();
  expect(content(view.find("meeting-transcript-import-error"))).toContain("storage folder move");
  expect(view.find("meeting-transcript-import-modal")).toBeDefined();
  expect(view.completed).toEqual([]);
});

test("reopening keeps the chosen file's own date, and pasting text instead is filed under now", async () => {
  const view = fixture(); await view.settle();
  const fileDate = toLocalDateTimeInput(new Date("2026-12-01T15:00:00Z"));
  view.find("meeting-transcript-import-open").props.onClick(); await view.settle();
  await view.find("meeting-transcript-import-browse").props.onClick(); await view.settle();
  view.find("meeting-transcript-import-cancel").props.onClick(); await view.settle();
  view.find("meeting-transcript-import-open").props.onClick(); await view.settle();
  expect(view.find("meeting-transcript-import-when").props.value).toBe(fileDate);
  await view.find("meeting-transcript-import-submit").props.onClick(); await view.settle();
  expect(calls.find(c => c.cmd === "import_meeting_transcript")!.args.startedAt).toBe("2026-12-01T15:00:00.000Z");

  view.find("meeting-transcript-import-open").props.onClick(); await view.settle();
  await view.find("meeting-transcript-import-browse").props.onClick(); await view.settle();
  view.find("meeting-transcript-paste-instead").props.onClick(); await view.settle();
  view.find("meeting-transcript-import-text").props.onChange({ target: { value: "Ann: hi\nBen: hello" } }); await view.settle();
  await sleep(350); await view.settle();
  const now = toLocalDateTimeInput(new Date());
  expect(view.find("meeting-transcript-import-when").props.value.slice(0, 13)).toBe(now.slice(0, 13));
});
