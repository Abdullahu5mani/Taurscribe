import { afterAll, expect, mock, test, jest } from "bun:test";
import { renderHook } from "../hookHarness";

const g = globalThis as any;
// Another file may have left a window without timers. These look the timer up on
// each call, so fake timers reach the window too.
const oldWindow = g.window;
g.window = {
    addEventListener() {}, removeEventListener() {}, ...oldWindow,
    setTimeout: (...a: any[]) => g.setTimeout(...a), clearTimeout: (id: any) => g.clearTimeout(id),
    setInterval: (...a: any[]) => g.setInterval(...a), clearInterval: (id: any) => g.clearInterval(id),
};
afterAll(() => { g.window = oldWindow; });

// Spreads the real module: the mock outlives this file, and useRecording imports isMac.
const realHotkey = { ...(await import("../../../src/dictation/hotkey")) };
mock.module("../../../src/dictation/hotkey", () => ({
    ...realHotkey,
    HOTKEY_CHANGED_EVENT: "hotkey-changed",
    KEY_LABELS: { ControlLeft: "Ctrl", AltLeft: "Alt" },
    loadHotkeyBinding: async () => ({ keys: ["ControlLeft", "AltLeft"], mode: "hold" }),
}));
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...realEvent, listen: async () => () => {} }));

const { DictationStatus, dictationPhase, DONE_FLASH_MS } = await import("../../../src/dictation/DictationStatus");

const nodes = (x: any): any[] => !x || typeof x !== "object" ? [] : Array.isArray(x) ? x.flatMap(nodes) : [x, ...nodes(x.props?.children)];
const byTest = (tree: any, id: string) => nodes(tree).find(n => n.props?.["data-testid"] === id);

test("phases follow recording, pause and transcription", () => {
    expect(dictationPhase(false, false, false)).toBe("ready");
    expect(dictationPhase(true, false, false)).toBe("listening");
    expect(dictationPhase(true, true, false)).toBe("paused");
    expect(dictationPhase(false, false, true)).toBe("transcribing");
    expect(dictationPhase(true, false, true)).toBe("listening");
});

test("transcribing keeps the bars as a working wave without the timer", async () => {
    let props = { isRecording: false, isPaused: false, isProcessing: true, pendingCount: 0, getRecordingMs: () => 0 };
    const h = renderHook(() => DictationStatus(props)); await h.settle();
    const status = byTest(h.handle.current, "dictation-status");
    expect(status.props["data-phase"]).toBe("transcribing");
    const wave = nodes(h.handle.current).find(n => String(n.props?.className ?? "").includes("dictation-wave--working"));
    expect(wave).toBeDefined();
    expect(nodes(h.handle.current).some(n => n.type === "time")).toBe(false);
});

test("a check appears only when transcription finishes, then goes away", async () => {
    jest.useFakeTimers();
    try {
    let props = { isRecording: true, isPaused: false, isProcessing: false, pendingCount: 0, getRecordingMs: () => 1000 };
    const h = renderHook(() => DictationStatus(props)); await h.settle();
    props = { ...props, isRecording: false }; h.rerender(); await h.settle();
    expect(byTest(h.handle.current, "dictation-done")).toBeUndefined(); // stopped without transcribing
    props = { ...props, isProcessing: true }; h.rerender(); await h.settle();
    props = { ...props, isProcessing: false }; h.rerender(); await h.settle();
    expect(byTest(h.handle.current, "dictation-done")).toBeDefined();
    jest.advanceTimersByTime(DONE_FLASH_MS + 100); await h.settle();
    expect(byTest(h.handle.current, "dictation-done")).toBeUndefined();
    } finally { jest.useRealTimers(); }
});

test("starting a new dictation clears the check at once", async () => {
    let props = { isRecording: false, isPaused: false, isProcessing: true, pendingCount: 0, getRecordingMs: () => 0 };
    const h = renderHook(() => DictationStatus(props)); await h.settle();
    props = { ...props, isProcessing: false }; h.rerender(); await h.settle();
    expect(byTest(h.handle.current, "dictation-done")).toBeDefined();
    props = { ...props, isRecording: true }; h.rerender(); await h.settle();
    expect(byTest(h.handle.current, "dictation-done")).toBeUndefined();
    expect(byTest(h.handle.current, "dictation-status").props["data-phase"]).toBe("listening");
});

test("every animation stops when the system asks for reduced motion", () => {
    const css = require("fs").readFileSync(require("path").join(import.meta.dir, "../../../src/dictation/Dictation.css"), "utf8");
    const reduced = css.slice(css.lastIndexOf("@media (prefers-reduced-motion: reduce)"));
    for (const selector of [".dictation-card--live", ".dictation-card--working::after", ".dictation-heading", ".dictation-live", ".dictation-wave--working i", ".dictation-done"]) {
        expect(reduced.includes(selector)).toBe(true);
    }
});
