// A minimal single-component React hook runtime, so hooks can be tested
// without a DOM or a renderer. Supports the hooks our hooks use: useState,
// useRef, useEffect, useCallback, useMemo. Effects run after each render in
// declaration order, as in React; state set during effects or async work
// triggers another render on the next `settle()`.
import { expect, jest, mock } from "bun:test";

type EffectSlot = { kind: "effect"; deps?: unknown[]; cleanup?: () => void; setup: () => void | (() => void) };
type Runtime = { slots: any[]; cursor: number; pending: (() => void)[]; dirty: boolean; mounted: boolean };
let active: Runtime | undefined;
// Unmounted after every test by harnessCleanup.ts (a preload in bunfig.toml).
const mounted: Set<() => void> = ((globalThis as any).__hookHarnessMounted ??= new Set());
const runtime = () => {
    if (!active) throw new Error("Hook called outside renderHook");
    return active;
};

const depsChanged = (prev: unknown[] | undefined, next: unknown[] | undefined) =>
    !prev || !next || prev.length !== next.length || next.some((d, i) => !Object.is(d, prev[i]));

const hooks = {
    /** No providers render here, so a context reads its default value. */
    useContext<T>(context: { _currentValue?: T; _defaultValue?: T }) {
        return (context._currentValue ?? context._defaultValue) as T;
    },
    useState<T>(init: T | (() => T)) {
        const r = runtime(), i = r.cursor++;
        if (!(i in r.slots)) {
            const slot = { value: typeof init === "function" ? (init as () => T)() : init, set: undefined as any };
            slot.set = (v: T | ((p: T) => T)) => {
                if (!r.mounted) return;
                const next = typeof v === "function" ? (v as (p: T) => T)(slot.value) : v;
                if (!Object.is(next, slot.value)) { slot.value = next; r.dirty = true; }
            };
            r.slots[i] = slot;
        }
        return [r.slots[i].value as T, r.slots[i].set as (v: T | ((p: T) => T)) => void] as const;
    },
    useRef<T>(init: T) {
        const r = runtime(), i = r.cursor++;
        if (!(i in r.slots)) r.slots[i] = { current: init };
        return r.slots[i] as { current: T };
    },
    useEffect(fn: () => void | (() => void), deps?: unknown[]) {
        const r = runtime(), i = r.cursor++;
        const prev = r.slots[i] as EffectSlot | undefined;
        if (!depsChanged(prev?.deps, deps)) return;
        const slot: EffectSlot = { kind: "effect", deps, cleanup: prev?.cleanup, setup: fn };
        r.slots[i] = slot;
        r.pending.push(() => {
            slot.cleanup?.();
            const cleanup = fn();
            slot.cleanup = typeof cleanup === "function" ? cleanup : undefined;
        });
    },
    useCallback<T>(fn: T, deps: unknown[]) {
        return hooks.useMemo(() => fn, deps);
    },
    useMemo<T>(make: () => T, deps: unknown[]) {
        const r = runtime(), i = r.cursor++;
        const prev = r.slots[i] as { deps: unknown[]; value: T } | undefined;
        if (prev && !depsChanged(prev.deps, deps)) return prev.value;
        const value = make();
        r.slots[i] = { deps, value };
        return value;
    },
};

const realReact = { ...(await import("react")) };
mock.module("react", () => ({ ...realReact, ...hooks, useLayoutEffect: hooks.useEffect, default: { ...realReact, ...hooks, useLayoutEffect: hooks.useEffect } }));

/** Renders `hook` and returns a handle whose `current` is the latest result. */
export function renderHook<T>(hook: () => T, options: { strictEffects?: boolean } = {}) {
    const r: Runtime = { slots: [], cursor: 0, pending: [], dirty: false, mounted: true };
    const handle = { current: undefined as unknown as T };
    const render = () => {
        if (!r.mounted) throw new Error("Cannot render an unmounted hook");
        r.cursor = 0;
        r.dirty = false;
        const previous = active;
        active = r;
        try { handle.current = hook(); } finally { active = previous; }
        const effects = r.pending;
        r.pending = [];
        effects.forEach((run) => run());
    };
    const unmount = () => {
        if (!r.mounted) return;
        r.mounted = false;
        for (const slot of r.slots) if (slot?.kind === "effect") slot.cleanup?.();
        mounted.delete(unmount);
    };
    mounted.add(unmount);
    render();
    if (options.strictEffects) {
        for (const slot of r.slots) if (slot?.kind === "effect") slot.cleanup?.();
        for (const slot of r.slots) if (slot?.kind === "effect") {
            const cleanup = slot.setup();
            slot.cleanup = typeof cleanup === "function" ? cleanup : undefined;
        }
    }
    /** Lets promises resolve and re-renders until nothing changes. */
    const settle = async () => {
        for (let round = 0; round < 50; round++) {
            for (let t = 0; t < 10; t++) await Promise.resolve();
            // Under fake timers (which also stop real setTimeout in Bun) run
            // what is due now instead of waiting for a timer tick.
            if (jest.isFakeTimers()) jest.advanceTimersByTime(0);
            else await new Promise((r) => setTimeout(r, 0));
            if (!r.mounted || !r.dirty) return;
            render();
        }
        throw new Error("hook never settled");
    };
    return { handle, settle, rerender: render, unmount };
}

export function deferred<T>() {
    let resolve!: (v: T) => void, reject!: (e: unknown) => void;
    const promise = new Promise<T>((a, b) => { resolve = a; reject = b; });
    return { promise, resolve, reject };
}

export const nodes = (root: any): any[] => root == null || typeof root !== "object" ? []
    : Array.isArray(root) ? root.flatMap(nodes) : [root, ...nodes(root.props?.children)];
export const text = (root: any): string => root == null || typeof root === "boolean" ? ""
    : typeof root !== "object" ? String(root) : Array.isArray(root) ? root.map(text).join(" ").replace(/\s+%/g, "%") : text(root.props?.children);
export const byLabel = (root: any, label: string) => nodes(root).find(n => n.props?.["aria-label"] === label);
export const cards = (root: any) => nodes(root).filter(n => n.props?.role === "article");

type FilePanelHarnessOptions = {
    onCall?: (cmd: string, args: any) => void;
    commands?: Record<string, (args: any) => unknown>;
    open?: () => unknown;
};

type FilePanelDelegate = {
    invoke: (cmd: string, args: any) => Promise<unknown>;
    listen: (name: string, fn: any) => Promise<() => void>;
    onDragDropEvent: (fn: any) => Promise<() => void>;
    open: () => Promise<unknown>;
    raf: (fn: any) => number;
    cancelRaf: (id: number) => void;
};

let filePanelMocks: {
    core: Record<string, unknown>;
    event: Record<string, unknown>;
    webview: Record<string, unknown>;
    dialog: Record<string, unknown>;
} | null = null;
let activeFilePanel: FilePanelDelegate | null = null;

/** Shared Tauri/RAF harness and fixture for FileTranscriptionPanel tests. */
export async function createFilePanelHarness(options: FilePanelHarnessOptions = {}) {
    const calls: { cmd: string; args: any }[] = [];
    const jobs: { args: any; resolve: (v: any) => void; reject: (e: unknown) => void }[] = [];
    const registrations: (() => void)[] = [];
    const progressListeners = new Set<(e: any) => void>();
    const pausedListeners = new Set<(e: any) => void>();
    const dropListeners = new Set<(e: any) => void>();
    const frames = new Map<number, (time: number) => void>();
    let nextFrame = 0;

    const register = async (set: Set<any>, fn: any) => {
        set.add(fn);
        if (harness.registrationPending) await new Promise<void>(r => registrations.push(r));
        return () => { set.delete(fn); };
    };

    const delegate: FilePanelDelegate = {
        invoke: async (cmd, args) => {
            calls.push({ cmd, args });
            options.onCall?.(cmd, args);
            if (options.commands && Object.hasOwn(options.commands, cmd)) return options.commands[cmd](args);
            if (cmd === "transcribe_file") {
                const pending = deferred<any>(); jobs.push({ args, ...pending }); return pending.promise;
            }
            if (cmd === "save_transcript_history") {
                if (harness.historyFailure) throw new Error("disk full");
                return harness.historyPending;
            }
            if (cmd === "finish_file_transcription_batch" || cmd === "cancel_file_transcription") return null;
            throw new Error(`Unexpected command ${cmd}`);
        },
        listen: (name, fn) => {
            if (name === "file-transcription-paused") return register(pausedListeners, fn);
            expect(name).toBe("file-transcription-progress");
            return register(progressListeners, fn);
        },
        onDragDropEvent: (fn) => register(dropListeners, fn),
        open: async () => (options.open ? options.open() : harness.pickerResult),
        raf: (fn) => { frames.set(++nextFrame, fn); return nextFrame; },
        cancelRaf: (id) => { frames.delete(id); },
    };

    activeFilePanel = delegate;
    filePanelMocks ??= {
        core: { ...(await import("@tauri-apps/api/core")) },
        event: { ...(await import("@tauri-apps/api/event")) },
        webview: { ...(await import("@tauri-apps/api/webview")) },
        dialog: { ...(await import("@tauri-apps/plugin-dialog")) },
    };
    mock.module("@tauri-apps/api/core", () => ({ ...filePanelMocks!.core, invoke: (cmd: string, args: any) => activeFilePanel!.invoke(cmd, args) }));
    mock.module("@tauri-apps/api/event", () => ({ ...filePanelMocks!.event, listen: (name: string, fn: any) => activeFilePanel!.listen(name, fn) }));
    mock.module("@tauri-apps/api/webview", () => ({ ...filePanelMocks!.webview, getCurrentWebview: () => ({ onDragDropEvent: (fn: any) => activeFilePanel!.onDragDropEvent(fn) }) }));
    mock.module("@tauri-apps/plugin-dialog", () => ({ ...filePanelMocks!.dialog, open: () => activeFilePanel!.open() }));
    (globalThis as any).requestAnimationFrame = (fn: any) => activeFilePanel!.raf(fn);
    (globalThis as any).cancelAnimationFrame = (id: number) => activeFilePanel!.cancelRaf(id);

    const { FileTranscriptionPanel } = await import("../../src/components/FileTranscriptionPanel");

    const harness = {
        calls, jobs, registrations, progressListeners, pausedListeners, dropListeners, frames,
        historyFailure: false,
        historyPending: null as Promise<unknown> | null,
        pickerResult: null as string[] | string | null,
        registrationPending: false,
        progress: (job: number, percent: number, status = "transcribing", id = jobs[job].args.jobId, timing: Record<string, any> = {}) => {
            for (const fn of progressListeners) fn({ payload: { path: jobs[job].args.path, job_id: id, percent, status, ...timing } });
        },
        flushFrames: () => { const pending = [...frames.values()]; frames.clear(); for (const fn of pending) fn(0); },
        drop: (...paths: string[]) => { for (const fn of dropListeners) fn({ payload: { type: "drop", paths } }); },
        result: (transcript = "Recognized file speech") => ({ transcript, audio_duration_ms: 12000, processing_time_ms: 300 }),
        fixture: (strictEffects = false) => {
            let props: any = { activeEngine: "granite", currentGraniteModel: "granite-test", asrBackend: "cpu" };
            const processing: boolean[] = [];
            props.onFileProcessingChange = (v: boolean) => processing.push(v);
            const view = renderHook(() => (FileTranscriptionPanel as any).type(props), { strictEffects });
            return { ...view, processing, setProps: (next: any) => { props = { ...props, ...next }; view.rerender(); } };
        },
        reset: () => {
            activeFilePanel = delegate;
            calls.length = 0; jobs.length = 0; harness.historyFailure = false; harness.historyPending = null; harness.pickerResult = null;
            harness.registrationPending = false; registrations.length = 0;
            progressListeners.clear(); pausedListeners.clear(); dropListeners.clear(); frames.clear();
        },
    };
    return harness;
}
