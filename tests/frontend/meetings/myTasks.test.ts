import { expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

let calls: { cmd: string; args: any }[] = [];
const item = (id: string, status: string, start_ms?: number) => ({ id, task: `Task ${id}`, assignee: "You", status,
  evidence: start_ms == null ? undefined : { model: "m", turn_id: 1, start_ms, quote: "q", deadline: "Friday", kind: "requested", needs_review: false, speaker: "Speaker 2" } });
const core = { ...await import("@tauri-apps/api/core") };
mock.module("@tauri-apps/api/core", () => ({ ...core, invoke: async (cmd: string, args: any) => {
  calls.push({ cmd, args });
  if (cmd === "list_my_action_items") return [
    { meeting_id: 4, meeting_title: "Pricing call", meeting_created_at: "2026-10-19T09:43:30Z", item: item("a", "todo", 65000) },
    { meeting_id: 2, meeting_title: "Standup", meeting_created_at: "2026-10-01T09:00:00Z", item: item("b", "done") },
  ];
} }));
const { MyTasks } = await import("../../../src/meetings/MyTasks");
const nodes = (x: any): any[] => !x || typeof x !== "object" ? [] : Array.isArray(x) ? x.flatMap(nodes) : [x, ...nodes(x.props?.children)];
const by = (v: any, id: string) => nodes(v.handle.current).find(n => n.props?.["data-testid"] === id);

test("open tasks first, done hidden until asked, and each opens at its moment", async () => {
  let opened: any = null;
  const v = renderHook(() => MyTasks({ onOpen: (id, ms) => { opened = [id, ms]; }, onClose: () => {} })); await v.settle();
  expect(by(v, "my-task-4-a")).toBeDefined();
  expect(by(v, "my-task-2-b")).toBeUndefined();
  by(v, "my-tasks-show-done").props.onClick(); await v.settle();
  expect(by(v, "my-task-2-b")).toBeDefined();
  by(v, "my-task-open-4-a").props.onClick();
  expect(opened).toEqual([4, 65000]);
});

test("ticking a task saves only that task", async () => {
  calls = [];
  const v = renderHook(() => MyTasks({ onOpen: () => {}, onClose: () => {} })); await v.settle();
  await by(v, "my-task-check-4-a").props.onChange(); await v.settle();
  expect(calls.find(c => c.cmd === "set_action_item_status")?.args).toEqual({ meetingId: 4, itemId: "a", status: "done" });
  expect(by(v, "my-task-4-a")).toBeUndefined();
});

test("a click anywhere on a task row opens its meeting, but not a click on its checkbox", async () => {
  let opened: any = null;
  const v = renderHook(() => MyTasks({ onOpen: (id, ms) => { opened = [id, ms]; }, onClose: () => {} })); await v.settle();
  const at = (tag: string) => ({ target: { closest: (sel: string) => sel.split(",").some(s => s.trim() === tag) ? {} : null } });
  by(v, "my-task-4-a").props.onClick(at("p"));
  expect(opened).toEqual([4, 65000]);
  opened = null;
  by(v, "my-task-4-a").props.onClick(at("input"));
  expect(opened).toBeNull();
});
