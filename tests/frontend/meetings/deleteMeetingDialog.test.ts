import { expect, test } from "bun:test";
import { renderHook } from "../hookHarness";
import { DeleteMeetingDialog } from "../../../src/meetings/DeleteMeetingDialog";
import { resetSyncDevices, updateSyncDevices } from "../../../src/settings/syncDevices";

const nodes = (root: any): any[] => root == null || typeof root !== "object" ? [] : Array.isArray(root) ? root.flatMap(nodes) : [root, ...nodes(root.props?.children)];
const textOf = (root: any): string => root == null || typeof root === "boolean" ? "" : typeof root !== "object" ? String(root) : Array.isArray(root) ? root.map(textOf).join("") : textOf(root.props?.children);
const byTest = (root: any, id: string) => nodes(root).find(n => n.props?.["data-testid"] === id);

const render = (over: Partial<Parameters<typeof DeleteMeetingDialog>[0]> = {}) => {
  const events: string[] = [];
  const view = renderHook(() => DeleteMeetingDialog({
    title: "Pricing review", createdAt: "2026-11-12T22:17:00Z", durationMs: 18 * 60_000, busy: false, error: "",
    onConfirm: () => events.push("confirm"), onCancel: () => events.push("cancel"), ...over,
  }));
  return { view, events };
};

test("names the meeting and says what is lost, with Cancel focused", async () => {
  const { view, events } = render();
  await view.settle();
  const root = view.handle.current;
  expect(textOf(byTest(root, "meetings-delete-dialog-name"))).toBe("Pricing review");
  expect(textOf(root)).toContain("18");
  expect(textOf(root)).toContain("can't be undone");
  expect(byTest(root, "meetings-delete-cancel-btn").props["data-autofocus"]).toBe(true);
  byTest(root, "meetings-delete-confirm-btn").props.onClick();
  byTest(root, "meetings-delete-cancel-btn").props.onClick();
  expect(events).toEqual(["confirm", "cancel"]);
  view.unmount();
});

test("while deleting both buttons wait; a failure is shown", async () => {
  const { view } = render({ busy: true, error: "database is locked" });
  await view.settle();
  const root = view.handle.current;
  expect(byTest(root, "meetings-delete-confirm-btn").props.disabled).toBe(true);
  expect(byTest(root, "meetings-delete-cancel-btn").props.disabled).toBe(true);
  expect(textOf(byTest(root, "meetings-delete-confirm-btn"))).toBe("Deleting…");
  expect(textOf(byTest(root, "meetings-delete-dialog-error"))).toContain("database is locked");
  view.unmount();
});

test("a press outside cancels; one inside does not", async () => {
  const { view, events } = render();
  await view.settle();
  const root = view.handle.current;
  const backdrop = byTest(root, "meetings-delete-dialog-backdrop");
  backdrop.props.onMouseDown({ target: byTest(root, "meetings-delete-dialog"), currentTarget: backdrop });
  expect(events).toEqual([]);
  backdrop.props.onMouseDown({ target: backdrop, currentTarget: backdrop });
  expect(events).toEqual(["cancel"]);
  view.unmount();
});

test("a meeting with no title is called Untitled meeting", async () => {
  const { view } = render({ title: "" });
  await view.settle();
  expect(textOf(byTest(view.handle.current, "meetings-delete-dialog-name"))).toBe("Untitled meeting");
  view.unmount();
});

test("while syncing is on it says the other computers lose the meeting too, and only then", async () => {
  resetSyncDevices();
  try {
    const { view } = render();
    await view.settle();
    expect(textOf(view.handle.current)).not.toContain("synced computers");
    updateSyncDevices({ folder: "/sync", device_id: "dev-desk", devices: [] });
    await view.settle();
    expect(textOf(view.handle.current)).toContain("It is also deleted from your other synced computers.");
    expect(textOf(view.handle.current)).toContain("can't be undone");
    updateSyncDevices({ folder: null });
    await view.settle();
    expect(textOf(view.handle.current)).not.toContain("synced computers");
    view.unmount();
  } finally { resetSyncDevices(); }
});
