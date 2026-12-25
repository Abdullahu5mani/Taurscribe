import { expect, test } from "bun:test";
import { ImportBatchList, shortImportStage } from "../../../src/meetings/ImportBatchList";
import type { ImportItem } from "../../../src/meetings/importBatch";

const nodes = (root: any): any[] => root == null || typeof root !== "object" ? [] : Array.isArray(root) ? root.flatMap(nodes) : [root, ...nodes(root.props?.children)];
const items: ImportItem[] = [
  { title: "Standup", files: 1, status: "done", meetingId: 7 },
  { title: "Planning", files: 1, status: "processing" },
  { title: "Retro", files: 1, status: "waiting" },
];
const row = (percent: number | null, stage?: string) => {
  const tree = ImportBatchList({ items, percent, stage, onOpen: () => {} });
  const li = nodes(tree).filter(n => n.type === "li")[1];
  const status = nodes(li).find(n => n.props?.className === "import-batch-status");
  const bar = nodes(li).find(n => typeof n.props?.className === "string" && n.props.className.startsWith("import-batch-bar"));
  return { status: [status.props.children].flat().join(""), bar: bar?.props.className as string | undefined };
};

test("a transcribing row shows its percentage", () => {
  expect(row(42, "Transcribing")).toEqual({ status: "42%", bar: "import-batch-bar" });
});

test("after transcription the row names its step over a moving bar, not a frozen 100%", () => {
  expect(row(100, "Finishing speaker labeling and aligning the transcript")).toEqual({ status: "Finding speakers…", bar: "import-batch-bar import-batch-bar--busy" });
  expect(row(100, "Saving the meeting and preparing playback").status).toBe("Saving…");
  expect(row(100, "Something new").status).toBe("Finishing…");
});

test("before transcription starts the row says what it is preparing", () => {
  expect(row(null, "Decoding the original recording").status).toBe("Reading audio…");
  expect(row(null, undefined)).toEqual({ status: "Processing", bar: undefined });
});

test("stage names map to short labels", () => {
  expect(shortImportStage("Reducing microphone echo using the caller channel")).toBe("Cleaning audio…");
  expect(shortImportStage("Loading the selected speech model")).toBe("Loading model…");
  expect(shortImportStage("Stopping meeting processing…")).toBe("Stopping…");
  expect(shortImportStage("")).toBeNull();
});
