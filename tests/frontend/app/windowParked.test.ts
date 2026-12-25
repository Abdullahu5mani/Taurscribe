import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

const listeners = new Map<string, Function>();
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...realEvent, listen: async (name: string, fn: Function) => {
    listeners.set(name, fn);
    return () => { listeners.delete(name); };
} }));
const { useWindowParked } = await import("../../../src/shared/useWindowParked");
const { EVENTS } = await import("../../../src/events");

const docListeners = new Map<string, Function>();
const winListeners = new Map<string, Function>();
let oldDocument: unknown, oldWindow: unknown;
beforeEach(() => {
    listeners.clear(); docListeners.clear(); winListeners.clear();
    oldDocument = globalThis.document; oldWindow = globalThis.window;
    (globalThis as any).document = {
        visibilityState: "visible",
        addEventListener: (n: string, f: Function) => docListeners.set(n, f),
        removeEventListener: (n: string) => docListeners.delete(n),
    };
    (globalThis as any).window = {
        addEventListener: (n: string, f: Function) => winListeners.set(n, f),
        removeEventListener: (n: string) => winListeners.delete(n),
    };
});
const hooks: { unmount: () => void }[] = [];
afterEach(() => {
    for (const h of hooks.splice(0)) h.unmount();
    (globalThis as any).document = oldDocument;
    (globalThis as any).window = oldWindow;
});

const wait = (ms: number) => new Promise(r => setTimeout(r, ms));
const DELAY = 30;

test("views park only after the window has stayed hidden, and come back when it is shown", async () => {
    const h = renderHook(() => useWindowParked(false, DELAY)); hooks.push(h);
    await h.settle();
    expect(h.handle.current).toBe(false);

    listeners.get(EVENTS.windowHidden)!();
    await h.settle();
    expect(h.handle.current).toBe(false);
    await wait(DELAY + 20);
    await h.settle();
    expect(h.handle.current).toBe(true);

    listeners.get(EVENTS.windowRestored)!();
    await h.settle();
    expect(h.handle.current).toBe(false);
});

test("a quick hide and show never parks", async () => {
    const h = renderHook(() => useWindowParked(false, DELAY)); hooks.push(h);
    await h.settle();
    listeners.get(EVENTS.windowHidden)!();
    await h.settle();
    winListeners.get("focus")!();
    await h.settle();
    await wait(DELAY + 20);
    await h.settle();
    expect(h.handle.current).toBe(false);
});

test("busy work keeps the views mounted while hidden, and they park once it ends", async () => {
    let busy = true;
    const h = renderHook(() => useWindowParked(busy, DELAY)); hooks.push(h);
    await h.settle();
    (globalThis as any).document.visibilityState = "hidden";
    docListeners.get("visibilitychange")!();
    await h.settle();
    await wait(DELAY + 20);
    await h.settle();
    expect(h.handle.current).toBe(false);

    busy = false;
    h.rerender();
    await h.settle();
    expect(h.handle.current).toBe(true);
});
