import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

let granted = { accessibility: false, input_monitoring: false }, calls: { cmd: string; args: any }[] = [];
const store = new Map<string, string>();
(globalThis as any).sessionStorage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => { store.set(k, v); } };
const g = globalThis as any;
g.window ??= {};
g.window.addEventListener ??= () => {};
g.window.removeEventListener ??= () => {};
const core = { ...await import("@tauri-apps/api/core") };
mock.module("@tauri-apps/api/core", () => ({ ...core, invoke: async (cmd: string, args: any) => {
  calls.push({ cmd, args });
  if (cmd === "check_accessibility_permission") return granted.accessibility;
  if (cmd === "check_input_monitoring_permission") return granted.input_monitoring;
  if (cmd === "reset_macos_permission") return granted[args.kind as "accessibility"];
} }));
const { useMacPermissions } = await import("../../../src/settings/useMacPermissions");
beforeEach(() => { granted = { accessibility: false, input_monitoring: false }; calls = []; store.clear(); });

test("the banner shows only for what is still missing", async () => {
  granted.input_monitoring = true;
  const v = renderHook(() => useMacPermissions(true)); await v.settle();
  expect(v.handle.current).toMatchObject({ visible: true, accessibilityMissing: true, inputMonitoringMissing: false });
  granted.accessibility = true;
  await v.handle.current.refresh(); await v.settle();
  expect(v.handle.current.visible).toBe(false);
});

test("never shown off macOS", async () => {
  const v = renderHook(() => useMacPermissions(false)); await v.settle();
  expect(v.handle.current.visible).toBe(false);
  expect(calls.some(c => c.cmd.startsWith("check_"))).toBe(false);
});

test("allow clears the stale grant for that permission and remembers it asked", async () => {
  const v = renderHook(() => useMacPermissions(true)); await v.settle();
  granted.accessibility = true;
  await v.handle.current.allow("accessibility"); await v.settle();
  expect(calls.find(c => c.cmd === "reset_macos_permission")?.args).toEqual({ kind: "accessibility" });
  expect(v.handle.current).toMatchObject({ accessibilityMissing: false, inputMonitoringMissing: true, asked: ["accessibility"] });
});

test("dismissing stays dismissed when the window regains focus", async () => {
  const v = renderHook(() => useMacPermissions(true)); await v.settle();
  v.handle.current.dismiss(); await v.settle();
  await v.handle.current.refresh(); await v.settle();
  expect(v.handle.current.visible).toBe(false);
  const again = renderHook(() => useMacPermissions(true)); await again.settle();
  expect(again.handle.current.visible).toBe(false);
});

// Audit F26: the 2 s check kept running for the whole launch once dismissed.
test("dismissed, it stops asking macOS every 2 seconds", async () => {
  const v = renderHook(() => useMacPermissions(true)); await v.settle();
  v.handle.current.dismiss(); await v.settle();
  const before = calls.filter(c => c.cmd.startsWith("check_")).length;
  await new Promise(r => setTimeout(r, 2300)); await v.settle();
  expect(calls.filter(c => c.cmd.startsWith("check_")).length).toBe(before);
  v.unmount();
});
