import { expect, test } from "bun:test";
import { SetupChecklist, setupProgress } from "../../src/components/SetupChecklist";

const nodes = (x: any): any[] => !x || typeof x !== "object" ? [] : Array.isArray(x) ? x.flatMap(nodes) : [x, ...nodes(x.props?.children)];
const base = { mic: "granted" as const, micBusy: false, micError: "", shortcutMissing: true, pastingMissing: false, permissionBusy: null, askedPermissions: [] as any[] };
const render = (state: any, calls: string[] = []) => nodes(SetupChecklist({ state, onMic: () => calls.push("mic"), onMicSettings: () => calls.push("settings"), onMicRecheck: () => calls.push("recheck"),
  onAllow: k => calls.push(k), onRestart: () => calls.push("restart"), onDismiss: () => calls.push("dismiss") }));
const by = (tree: any[], id: string) => tree.find(n => n.props?.["data-testid"] === id);

test("progress counts microphone, shortcut and pasting", () => {
  expect(setupProgress(base)).toEqual({ done: 2, total: 3, complete: false });
  expect(setupProgress({ ...base, shortcutMissing: false }).complete).toBe(true);
  expect(setupProgress({ ...base, mic: "undetermined" }).done).toBe(1);
});

test("each missing step has its one fix, done steps have none", () => {
  const calls: string[] = [];
  const tree = render(base, calls);
  expect(by(tree, "grant-mic-permission-btn")).toBeUndefined();
  expect(by(tree, "enable-accessibility-btn")).toBeUndefined();
  by(tree, "enable-input-monitoring-btn").props.onClick();
  expect(calls).toEqual(["input_monitoring"]);
  expect(by(tree, "restart-app-btn")).toBeUndefined();
});

test("a denied microphone goes to Settings; restart appears after asking for the shortcut", () => {
  const calls: string[] = [];
  const tree = render({ ...base, mic: "denied", askedPermissions: ["input_monitoring"] }, calls);
  by(tree, "open-mic-settings-btn").props.onClick();
  by(tree, "restart-app-btn").props.onClick();
  expect(calls).toEqual(["settings", "restart"]);
});

test('the checklist shares no class names with the first-run wizard', () => {
    // The wizard's .setup-step is absolutely positioned; reusing it stacked every row on one line.
    const fs = require('fs');
    const path = require('path');
    const root = path.join(import.meta.dir, '../../src');
    const tsx = fs.readFileSync(path.join(root, 'components/SetupChecklist.tsx'), 'utf8');
    const wizardCss = fs.readFileSync(path.join(root, 'components/SetupWizard.css'), 'utf8');
    const used = new Set<string>();
    for (const m of tsx.matchAll(/className=(?:"([^"]+)"|\{`([^`]+)`\})/g)) for (const c of (m[1] ?? m[2]).split(/\s+/)) if (/^[a-z][\w-]*$/.test(c)) used.add(c);
    const wizard = new Set([...wizardCss.matchAll(/\.([a-z][\w-]*)/g)].map((m) => m[1]));
    expect([...used].filter((c) => wizard.has(c))).toEqual([]);
});
