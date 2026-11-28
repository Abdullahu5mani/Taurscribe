import { expect, test } from "bun:test";
import { renderHook } from "./hookHarness";
import { DeleteMeetingDialog } from "../../src/components/DeleteMeetingDialog";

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
  expect(byTest(root, "meetings-delete-cancel-btn").props.autoFocus).toBe(true);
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

test("Escape and a press outside cancel; Escape while deleting does not", async () => {
  const keys = new Set<(event: any) => void>();
  const previous = (globalThis as any).window;
  (globalThis as any).window = {
    addEventListener(type: string, fn: (event: any) => void) { if (type === "keydown") keys.add(fn); },
    removeEventListener(_type: string, fn: (event: any) => void) { keys.delete(fn); },
  };
  const press = (key: string) => {
    const event = { key, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
    for (const fn of keys) fn(event);
    return event;
  };
  try {
    const { view, events } = render();
    await view.settle();
    const root = view.handle.current;
    const backdrop = byTest(root, "meetings-delete-dialog-backdrop");
    backdrop.props.onMouseDown({ target: byTest(root, "meetings-delete-dialog"), currentTarget: backdrop });
    expect(events).toEqual([]);
    backdrop.props.onMouseDown({ target: backdrop, currentTarget: backdrop });
    expect(events).toEqual(["cancel"]);
    const escape = press("Escape");
    expect(escape.defaultPrevented).toBe(true);
    expect(events).toEqual(["cancel", "cancel"]);
    view.unmount();

    const busy = render({ busy: true });
    await busy.view.settle();
    press("Escape");
    expect(busy.events).toEqual([]);
    busy.view.unmount();
  } finally {
    (globalThis as any).window = previous;
  }
});

test("a meeting with no title is called Untitled meeting", async () => {
  const { view } = render({ title: "" });
  await view.settle();
  expect(textOf(byTest(view.handle.current, "meetings-delete-dialog-name"))).toBe("Untitled meeting");
  view.unmount();
});
