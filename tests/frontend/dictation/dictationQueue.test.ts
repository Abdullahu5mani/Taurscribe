import { afterEach, beforeEach, expect, mock, test } from "bun:test";

type InvokeCall = { cmd: string; args: Record<string, unknown> | undefined };

const calls: InvokeCall[] = [];
let handlers = new Map<string, (args: Record<string, unknown> | undefined) => unknown | Promise<unknown>>();

const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string, args?: Record<string, unknown>) => {
        calls.push({ cmd, args });
        const handler = handlers.get(cmd);
        return handler ? await handler(args) : null;
    },
}));

const { DictationQueue, pasteDictation } = await import("../../../src/dictation/dictationQueue");
const { OverlaySession } = await import("../../../src/dictation/overlaySession");
const { createMeetingDictation } = await import("../../../src/dictation/meetingDictation");

const wait = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms));

const makeBlockers = () => ({
    isRecordingRef: { current: false },
    meetingSessionRef: { current: false },
    startingRef: { current: false },
    startEventGenerationRef: { current: null as number | null },
});

const makeOverlay = (counts: { pending: () => number; queued: () => number; waiting: () => number }) =>
    new OverlaySession(
        {
            enableOverlayRef: { current: false },
            activeEngineRef: { current: "whisper" },
            hotkeySessionRef: { current: false },
            isRecordingRef: { current: true },
            isPausedRef: { current: false },
            startingRef: { current: false },
            activeProfileRef: { current: null },
        },
        counts,
    );

const overlaysToClean: InstanceType<typeof OverlaySession>[] = [];

beforeEach(() => {
    calls.length = 0;
    handlers = new Map();
    handlers.set("type_text", () => ({ ok: true, data: null, error: null }));
});

afterEach(() => {
    for (const overlay of overlaysToClean.splice(0)) {
        overlay.clearPendingHide();
        overlay.clearPendingFeedbackHide();
    }
});

test("join serializes clip pastes in FIFO order and updates pending/queued/waiting counts", async () => {
    const blockers = makeBlockers();
    const countLog: Array<[number, number]> = [];
    let changed = 0;
    const queue = new DictationQueue({
        blockers,
        onCounts: (pending, waiting) => countLog.push([pending, waiting]),
        onChanged: () => { changed += 1; },
    });

    let releaseFirst!: () => void;
    const firstGate = new Promise<void>((resolve) => { releaseFirst = resolve; });
    const typed: string[] = [];
    handlers.set("type_text", async (args) => {
        const text = String(args?.text ?? "");
        typed.push(text);
        if (text === "first") await firstGate;
        return { ok: true, data: null, error: null };
    });

    const clip1 = queue.join();
    const clip2 = queue.join();
    expect(queue.pendingCount()).toBe(2);
    expect(queue.queued()).toBe(1);
    expect(queue.waitingShown()).toBe(0);

    // Clip 2 finishes transcribing before clip 1 pastes: it must wait in line.
    const paste2 = pasteDictation(clip2, "second", () => false).finally(() => clip2.finish());
    await wait(5);
    expect(typed).toEqual([]);
    expect(queue.waitingShown()).toBe(1);
    expect(changed).toBeGreaterThan(0);

    const paste1 = pasteDictation(clip1, "first", () => false).finally(() => clip1.finish());
    await wait(5);
    expect(typed).toEqual(["first"]);

    releaseFirst();
    expect(await paste1).toBeNull();
    expect(await paste2).toBeNull();
    expect(typed).toEqual(["first", "second"]);
    expect(queue.pendingCount()).toBe(0);
    expect(queue.queued()).toBe(0);
    expect(queue.waitingShown()).toBe(0);

    // Repeated finish() calls are idempotent.
    clip2.finish();
    expect(queue.pendingCount()).toBe(0);
    expect(countLog.at(-1)).toEqual([0, 0]);
});

test("non-meeting recording blocks paste, whereas a meeting recording does not", async () => {
    const blockers = makeBlockers();
    blockers.isRecordingRef.current = true;
    blockers.meetingSessionRef.current = false;

    const queue = new DictationQueue({
        blockers,
        onCounts: () => {},
        onChanged: () => {},
    });

    const clip = queue.join();
    // While recording, queued() includes the pending clip.
    expect(queue.queued()).toBe(1);

    const pasting = pasteDictation(clip, "held while recording", () => false).finally(() => clip.finish());
    await wait(20);
    expect(calls.filter((c) => c.cmd === "type_text")).toHaveLength(0);
    expect(queue.waitingShown()).toBe(1);

    // Switching to a meeting session unblocks paste without stopping the meeting.
    blockers.meetingSessionRef.current = true;
    expect(await pasting).toBeNull();
    expect(calls.filter((c) => c.cmd === "type_text").map((c) => c.args?.text)).toEqual(["held while recording"]);
    expect(queue.pendingCount()).toBe(0);
    expect(queue.waitingShown()).toBe(0);
});

test("unconfirmed start blocks paste until the backend start event arrives", async () => {
    const blockers = makeBlockers();
    blockers.startingRef.current = true;
    blockers.startEventGenerationRef.current = null;

    const queue = new DictationQueue({
        blockers,
        onCounts: () => {},
        onChanged: () => {},
    });

    const clip = queue.join();
    const pasting = pasteDictation(clip, "after start event", () => false).finally(() => clip.finish());
    await wait(20);
    expect(calls.filter((c) => c.cmd === "type_text")).toHaveLength(0);

    // Once backend emits recording-started, even an in-flight start reply stops blocking.
    blockers.startEventGenerationRef.current = 1;
    expect(await pasting).toBeNull();
    expect(calls.filter((c) => c.cmd === "type_text").map((c) => c.args?.text)).toEqual(["after start event"]);
});

test("pasteDictation respects skip(), reports type_text errors, and ignore() is uncounted", async () => {
    const blockers = makeBlockers();
    const queue = new DictationQueue({
        blockers,
        onCounts: () => {},
        onChanged: () => {},
    });

    const ignored = queue.ignore();
    expect(queue.pendingCount()).toBe(0);
    const skippedError = await pasteDictation(ignored, "do not type", () => true);
    expect(skippedError).toContain("Paste skipped");
    expect(calls.filter((c) => c.cmd === "type_text")).toHaveLength(0);

    handlers.set("type_text", () => ({ ok: false, data: null, error: { code: "secure_input", message: "blocked" } }));
    const clip = queue.join();
    const err = await pasteDictation(clip, "blocked text", () => false);
    clip.finish();
    expect(err).toBe("secure_input");
});

test("meeting dictation joins shared DictationQueue order without counting as an overlay clip", async () => {
    const blockers = makeBlockers();
    blockers.isRecordingRef.current = true;
    blockers.meetingSessionRef.current = true;

    let overlay!: InstanceType<typeof OverlaySession>;
    const queue = new DictationQueue({
        blockers,
        onCounts: () => {},
        onChanged: () => overlay.refresh(),
    });
    overlay = makeOverlay({
        pending: () => queue.pendingCount(),
        queued: () => queue.queued(),
        waiting: () => queue.waitingShown(),
    });
    overlaysToClean.push(overlay);

    let releaseClip!: () => void;
    const clipGate = new Promise<void>((resolve) => { releaseClip = resolve; });
    const typed: string[] = [];
    handlers.set("stop_meeting_dictation", () => ({ text: "meeting follow-up", history_id: null }));
    handlers.set("type_text", async (args) => {
        const text = String(args?.text ?? "");
        typed.push(text);
        if (text === "prior clip") await clipGate;
        return { ok: true, data: null, error: null };
    });

    const clip = queue.join();
    const priorPaste = pasteDictation(clip, "prior clip", () => false).finally(() => clip.finish());
    await wait(5);
    expect(typed).toEqual(["prior clip"]);
    expect(queue.pendingCount()).toBe(1);

    const meeting = createMeetingDictation({
        overlay,
        queue,
        playError: () => {},
        setHeaderStatus: () => {},
    });
    await meeting.toggle();
    const meetingFinish = meeting.toggle();
    await wait(10);

    // Meeting dictation is waiting behind the prior clip and is never counted as a clip.
    expect(queue.pendingCount()).toBe(1);
    expect(typed).toEqual(["prior clip"]);

    releaseClip();
    await priorPaste;
    await meetingFinish;
    expect(typed).toEqual(["prior clip", "meeting follow-up"]);
    expect(queue.pendingCount()).toBe(0);
});

test("meeting dictation without direct queue waits until overlay pending clips drain", async () => {
    const blockers = makeBlockers();
    blockers.isRecordingRef.current = true;
    blockers.meetingSessionRef.current = true;

    let overlay!: InstanceType<typeof OverlaySession>;
    const queue = new DictationQueue({
        blockers,
        onCounts: () => {},
        onChanged: () => overlay.refresh(),
    });
    overlay = makeOverlay({
        pending: () => queue.pendingCount(),
        queued: () => queue.queued(),
        waiting: () => queue.waitingShown(),
    });
    overlaysToClean.push(overlay);

    let releaseClip!: () => void;
    const clipGate = new Promise<void>((resolve) => { releaseClip = resolve; });
    const typed: string[] = [];
    handlers.set("stop_meeting_dictation", () => ({ text: "meeting via overlay", history_id: null }));
    handlers.set("type_text", async (args) => {
        const text = String(args?.text ?? "");
        typed.push(text);
        if (text === "earlier clip") await clipGate;
        return { ok: true, data: null, error: null };
    });

    const clip = queue.join();
    const priorPaste = pasteDictation(clip, "earlier clip", () => false).finally(() => clip.finish());
    await wait(5);
    expect(typed).toEqual(["earlier clip"]);

    const meeting = createMeetingDictation({
        overlay,
        playError: () => {},
        setHeaderStatus: () => {},
    });
    await meeting.toggle();
    const meetingFinish = meeting.toggle();
    await wait(10);

    expect(queue.pendingCount()).toBe(1);
    expect(typed).toEqual(["earlier clip"]);

    releaseClip();
    await priorPaste;
    await meetingFinish;
    expect(typed).toEqual(["earlier clip", "meeting via overlay"]);
    expect(queue.pendingCount()).toBe(0);
});
