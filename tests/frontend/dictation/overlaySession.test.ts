import { afterEach, beforeEach, expect, mock, test } from "bun:test";

type InvokeCall = { cmd: string; args: Record<string, unknown> | undefined };

const calls: InvokeCall[] = [];
let onInvoke: ((cmd: string, args: Record<string, unknown> | undefined) => unknown | Promise<unknown>) | null = null;

const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string, args?: Record<string, unknown>) => {
        calls.push({ cmd, args });
        return onInvoke ? await onInvoke(cmd, args) : null;
    },
}));

const { OverlaySession } = await import("../../../src/dictation/overlaySession");

const wait = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms));

const makeHarness = () => {
    const activity = {
        enableOverlayRef: { current: true },
        activeEngineRef: { current: "whisper" as const },
        hotkeySessionRef: { current: true },
        isRecordingRef: { current: false },
        isPausedRef: { current: false },
        startingRef: { current: false },
        activeProfileRef: { current: null as { name: string } | null },
    };
    const countsState = { pending: 0, queued: 0, waiting: 0 };
    const overlay = new OverlaySession(activity, {
        pending: () => countsState.pending,
        queued: () => countsState.queued,
        waiting: () => countsState.waiting,
    });
    sessionsToClean.push(overlay);
    return { activity, countsState, overlay };
};

const sessionsToClean: InstanceType<typeof OverlaySession>[] = [];

beforeEach(() => {
    calls.length = 0;
    onInvoke = null;
});

afterEach(() => {
    for (const session of sessionsToClean.splice(0)) {
        session.clearPendingHide();
        session.clearPendingFeedbackHide();
    }
});

test("emit writes state before show_overlay and serializes follow-up emits", async () => {
    const { overlay } = makeHarness();
    overlay.beginHotkeyBatch();

    let releaseFirstState!: () => void;
    const firstStateGate = new Promise<void>((resolve) => { releaseFirstState = resolve; });
    onInvoke = async (cmd, args) => {
        if (cmd === "set_overlay_state" && args?.phase === "recording") {
            await firstStateGate;
        }
    };

    const p1 = overlay.emit("recording");
    const p2 = overlay.emit("transcribing", "partial");
    await wait(5);
    expect(calls.map((c) => `${c.cmd}:${c.args?.phase ?? ""}`)).toEqual(["set_overlay_state:recording"]);

    releaseFirstState();
    await Promise.all([p1, p2]);
    expect(calls.map((c) => `${c.cmd}:${c.args?.phase ?? ""}`)).toEqual([
        "set_overlay_state:recording",
        "show_overlay:",
        "set_overlay_state:transcribing",
        "show_overlay:",
    ]);
});

test("terminal phases remap while busy and clear terminal payload", async () => {
    const { activity, countsState, overlay } = makeHarness();
    overlay.beginHotkeyBatch();

    // Busy because a newer recording is active (unpaused).
    activity.isRecordingRef.current = true;
    overlay.armTerminal();
    await overlay.emit("done", "old preview", 250, ["word"]);
    expect(overlay.terminal).toBe(false);
    expect(calls[0]).toMatchObject({
        cmd: "set_overlay_state",
        args: { phase: "recording", text: undefined, ms: undefined, words: undefined },
    });

    // Busy because recording is paused.
    calls.length = 0;
    activity.isPausedRef.current = true;
    await overlay.emit("done", "old preview");
    expect(calls[0]).toMatchObject({
        cmd: "set_overlay_state",
        args: { phase: "paused", text: undefined },
    });

    // Busy because a clip is still pending after recording stopped.
    calls.length = 0;
    activity.isRecordingRef.current = false;
    activity.isPausedRef.current = false;
    countsState.pending = 1;
    await overlay.emit("done", "old preview");
    expect(calls[0]).toMatchObject({
        cmd: "set_overlay_state",
        args: { phase: "transcribing", text: undefined },
    });

    // Non-recording phase during active recording refreshes instead of clobbering.
    calls.length = 0;
    countsState.pending = 0;
    activity.isRecordingRef.current = true;
    await overlay.emit("recording");
    calls.length = 0;
    countsState.queued = 2;
    await overlay.emit("transcribing", "stale");
    await wait(5);
    expect(calls).toHaveLength(1);
    expect(calls[0]).toMatchObject({
        cmd: "set_overlay_state",
        args: { phase: "recording", queued: 2 },
    });
});

test("hide re-checks busy inside the serialized queue and hides when idle", async () => {
    const { countsState, overlay } = makeHarness();
    overlay.beginHotkeyBatch();

    let releaseEmit!: () => void;
    const emitGate = new Promise<void>((resolve) => { releaseEmit = resolve; });
    onInvoke = async (cmd) => {
        if (cmd === "show_overlay") await emitGate;
    };

    const pEmit = overlay.emit("done", "ok");
    const pHide = overlay.hide();
    await wait(5);

    // Another clip arrives before hide executes in the chain.
    countsState.pending = 1;
    releaseEmit();
    await Promise.all([pEmit, pHide]);
    expect(calls.map((c) => c.cmd)).toEqual(["set_overlay_state", "show_overlay"]);
    expect(overlay.batchActive).toBe(true);

    // Once idle, hide executes hide_overlay then set_overlay_state(hidden).
    calls.length = 0;
    onInvoke = null;
    countsState.pending = 0;
    await overlay.hide();
    expect(calls.map((c) => `${c.cmd}:${c.args?.phase ?? ""}`)).toEqual([
        "hide_overlay:",
        "set_overlay_state:hidden",
    ]);
    expect(overlay.batchActive).toBe(false);
});

test("beginHotkeyBatch drops stale queued commands from the prior session", async () => {
    const { overlay } = makeHarness();
    overlay.beginHotkeyBatch();

    let releaseFirst!: () => void;
    const gate = new Promise<void>((resolve) => { releaseFirst = resolve; });
    onInvoke = async (cmd, args) => {
        if (cmd === "set_overlay_state" && args?.phase === "transcribing") {
            await gate;
        }
    };

    const stale1 = overlay.emit("transcribing");
    const stale2 = overlay.emit("done", "stale");
    await wait(5);

    overlay.beginHotkeyBatch();
    const fresh = overlay.emit("recording");
    releaseFirst();
    await Promise.all([stale1, stale2, fresh]);

    const phases = calls
        .filter((c) => c.cmd === "set_overlay_state")
        .map((c) => c.args?.phase);
    expect(phases).toEqual(["transcribing", "recording"]);
});

test("interleaved emit(done) + feedback(recording) + hide resolve in call order", async () => {
    const { overlay } = makeHarness();
    overlay.beginHotkeyBatch();

    const resolvers: Array<() => void> = [];
    const log: string[] = [];
    onInvoke = (cmd, args) => {
        const label = cmd === "set_overlay_state" ? `${cmd}:${String(args?.phase)}` : cmd;
        log.push(`start:${label}`);
        return new Promise<void>((resolve) => {
            resolvers.push(() => {
                log.push(`end:${label}`);
                resolve();
            });
        });
    };

    const p1 = overlay.emit("done", "hello");
    const p2 = overlay.feedback("recording");
    const p3 = overlay.hide();

    // Release one invoke at a time and verify the next never starts early.
    const expectedSteps = [
        "set_overlay_state:done",
        "show_overlay",
        "set_overlay_state:recording",
        "show_overlay",
        "hide_overlay",
        "set_overlay_state:hidden",
    ];
    for (const step of expectedSteps) {
        await wait(0);
        expect(resolvers).toHaveLength(1);
        expect(log.at(-1)).toBe(`start:${step}`);
        resolvers.shift()!();
    }

    await Promise.all([p1, p2, p3]);
    expect(log).toEqual(expectedSteps.flatMap((step) => [`start:${step}`, `end:${step}`]));
});

test("timed feedback auto-hides through the queue and can be cancelled", async () => {
    const { overlay } = makeHarness();
    await overlay.feedback("model_loading", 20);
    expect(calls.map((c) => `${c.cmd}:${c.args?.phase ?? ""}`)).toEqual([
        "set_overlay_state:model_loading",
        "show_overlay:",
    ]);

    await wait(35);
    expect(calls.map((c) => `${c.cmd}:${c.args?.phase ?? ""}`)).toEqual([
        "set_overlay_state:model_loading",
        "show_overlay:",
        "hide_overlay:",
        "set_overlay_state:hidden",
    ]);

    // Cancelling via clearPendingFeedbackHide prevents the delayed hide.
    calls.length = 0;
    await overlay.feedback("no_model", 25);
    overlay.clearPendingFeedbackHide();
    await wait(40);
    expect(calls.map((c) => c.cmd)).toEqual(["set_overlay_state", "show_overlay"]);

    // Starting a new hotkey batch also cancels any pending feedback hide.
    calls.length = 0;
    await overlay.feedback("no_model", 25);
    overlay.beginHotkeyBatch();
    await wait(40);
    expect(calls.map((c) => c.cmd)).toEqual(["set_overlay_state", "show_overlay"]);
});
