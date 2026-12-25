import { beforeEach, expect, test } from "bun:test";
import { byLabel, cards, createFilePanelHarness, deferred, nodes, text } from "../hookHarness";
import { testTrace } from "../trace";
const trace = testTrace("file-failure-paths");
let lostSaveReply = 0;
let cancelFailure = false;
let pickerFailure = false;
let cancellationReply: Promise<unknown> | null = null;
let pickerReply: Promise<string | string[] | null> | null = null;
const savedRows = new Map<string, any>();
let unnamedSave = 0;

const fp = await createFilePanelHarness({
    onCall: (cmd, args) => trace("invoke", { cmd, args }),
    commands: {
        // The system clipboard, played by the test's navigator.clipboard.
        copy_text_to_clipboard: (args) => navigator.clipboard.writeText(args.text),
        save_transcript_history: (args) => {
            const key = args.jobId ?? `unidentified-${++unnamedSave}`;
            if (!savedRows.has(key)) savedRows.set(key, args);
            if (lostSaveReply-- > 0) throw new Error("reply lost after history commit");
            return null;
        },
        cancel_file_transcription: () => {
            if (cancelFailure) throw new Error("cancel command unavailable");
            return cancellationReply;
        },
    },
    open: () => {
        if (pickerFailure) throw new Error("file picker unavailable");
        return pickerReply ?? fp.pickerResult;
    },
});
const { calls, jobs, drop, result, fixture } = fp;
beforeEach(() => {
    lostSaveReply = 0; cancelFailure = pickerFailure = false; savedRows.clear(); unnamedSave = 0;
    cancellationReply = pickerReply = null;
    fp.reset();
});


test("retrying a save whose reply was lost cannot duplicate file history", async () => {
    trace("scenario", "lost-history-reply");
    lostSaveReply = 1;
    const h = fixture(); drop("/memo.wav"); await h.settle();
    jobs[0].resolve(result()); await h.settle();
    expect(savedRows.size).toBe(1);
    const retry = nodes(h.handle.current).find(n => n.props?.title === "Retry saving transcript to history");
    expect(retry).toBeDefined(); retry.props.onClick(); await h.settle();
    trace("final.save-retry", { rows: [...savedRows.values()], calls });
    expect(savedRows.size).toBe(1);
    expect(calls.filter(c => c.cmd === "save_transcript_history")[0].args.jobId).toBe(jobs[0].args.jobId);
    expect(calls.filter(c => c.cmd === "save_transcript_history")[1].args).toEqual(calls.filter(c => c.cmd === "save_transcript_history")[0].args);
});

test("a fresh rerun gets a distinct history row even when its text is identical", async () => {
    const h = fixture(); drop("/memo.wav"); await h.settle(); jobs[0].resolve(result()); await h.settle();
    nodes(h.handle.current).find(n => n.props?.["aria-label"]?.startsWith("Re-transcribe memo.wav")).props.onClick();
    await h.settle(); jobs[1].resolve(result()); await h.settle();
    expect(savedRows.size).toBe(2);
    const saves = calls.filter(c => c.cmd === "save_transcript_history");
    expect(saves[0].args.jobId).not.toBe(saves[1].args.jobId);
});

test("a failed file cancellation shows its error and keeps the active job retryable", async () => {
    cancelFailure = true;
    const h = fixture(); drop("/long.wav"); await h.settle();
    const cancel = nodes(h.handle.current).find(n => n.props?.["aria-label"]?.startsWith("Cancel transcription for"));
    cancel.props.onClick(); await h.settle();
    const shown = nodes(h.handle.current).some(n => n.props?.role === "alert" && text(n).includes("cancel command unavailable"));
    const busy = h.processing.at(-1);
    cancelFailure = false; cancel.props.onClick(); await h.settle();
    jobs[0].reject("Transcription cancelled"); await h.settle();
    trace("final.cancel-retry", { shown, busy, processing: h.processing, calls });
    expect(shown).toBe(true);
    expect(busy).toBe(true);
    expect(calls.filter(c => c.cmd === "cancel_file_transcription")).toHaveLength(2);
    expect(h.processing.at(-1)).toBe(false);
});

test("a rejected file picker is reported and a later selection still works", async () => {
    pickerFailure = true;
    const h = fixture();
    let unhandled: unknown = null;
    try { await byLabel(h.handle.current, "Browse audio files").props.onClick(); } catch (error) { unhandled = error; }
    await h.settle();
    const shown = nodes(h.handle.current).some(n => n.props?.role === "alert" && text(n).includes("file picker unavailable"));
    pickerFailure = false; fp.pickerResult = "/ready.wav";
    await byLabel(h.handle.current, "Browse audio files").props.onClick(); await h.settle();
    jobs[0].resolve(result()); await h.settle();
    expect(unhandled).toBeNull(); expect(shown).toBe(true);
    expect(jobs).toHaveLength(1);
});

async function withClipboard(writeText: (value: string) => Promise<void>, work: () => Promise<void>) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, "navigator");
    Object.defineProperty(globalThis, "navigator", { configurable: true, value: { userAgent: navigator.userAgent, clipboard: { writeText } } });
    try { await work(); } finally {
        if (previous) Object.defineProperty(globalThis, "navigator", previous); else delete (globalThis as any).navigator;
    }
}

test("file transcript copy failure is visible without altering the completed transcript", async () => {
    await withClipboard(async () => { throw new Error("clipboard unavailable"); }, async () => {
        const h = fixture(); drop("/copied.wav"); await h.settle(); jobs[0].resolve(result("Synthetic original words")); await h.settle();
        await byLabel(h.handle.current, "Copy transcript for copied.wav").props.onClick(); await h.settle();
        expect(nodes(h.handle.current).some(n => n.props?.role === "alert" && text(n).includes("clipboard unavailable"))).toBe(true);
        // The selected file already shows its transcript in the detail pane.
        expect(text(h.handle.current)).toContain("Synthetic original words");
    });
});

test("a late cancellation failure cannot replace a newer successful request", async () => {
    const pending = deferred<unknown>(); cancellationReply = pending.promise;
    const h = fixture(); drop("/long.wav"); await h.settle();
    const cancel = nodes(h.handle.current).find(n => n.props?.["aria-label"]?.startsWith("Cancel transcription for"));
    const oldRequest = cancel.props.onClick();
    cancellationReply = null; await cancel.props.onClick(); await h.settle();
    pending.reject(new Error("obsolete cancel error")); await oldRequest; await h.settle();
    expect(text(h.handle.current)).not.toContain("obsolete cancel error");
    expect(h.processing.at(-1)).toBe(true);
    jobs[0].reject("Transcription cancelled"); await h.settle();
});

test("a late cancellation failure does not mark a completed transcript as failed", async () => {
    const pending = deferred<unknown>(); cancellationReply = pending.promise;
    const h = fixture(); drop("/finished.wav"); await h.settle();
    const request = nodes(h.handle.current).find(n => n.props?.["aria-label"]?.startsWith("Cancel transcription for")).props.onClick();
    jobs[0].resolve(result()); await h.settle();
    pending.reject(new Error("obsolete cancel error")); await request; await h.settle();
    expect(text(h.handle.current)).not.toContain("obsolete cancel error");
    expect(savedRows.size).toBe(1); expect(h.processing.at(-1)).toBe(false);
});

test("a late clipboard failure cannot erase a newer successful copy", async () => {
    const pending = deferred<void>(); let attempts = 0;
    await withClipboard(async () => { if (++attempts === 1) return pending.promise; }, async () => {
        const h = fixture(); drop("/copied.wav"); await h.settle(); jobs[0].resolve(result()); await h.settle();
        const copy = byLabel(h.handle.current, "Copy transcript for copied.wav");
        const oldRequest = copy.props.onClick(); await copy.props.onClick(); await h.settle();
        pending.reject(new Error("obsolete clipboard error")); await oldRequest; await h.settle();
        expect(text(h.handle.current)).not.toContain("obsolete clipboard error");
        expect(attempts).toBe(2);
    });
});

test("a late picker failure cannot replace a newer successful selection", async () => {
    const pending = deferred<string | null>(); pickerReply = pending.promise;
    const h = fixture(); const oldRequest = byLabel(h.handle.current, "Browse audio files").props.onClick();
    pickerReply = null; fp.pickerResult = "/selected.wav";
    await byLabel(h.handle.current, "Browse audio files").props.onClick(); await h.settle();
    pending.reject(new Error("obsolete picker error")); await oldRequest; await h.settle();
    expect(text(h.handle.current)).not.toContain("obsolete picker error");
    expect(jobs).toHaveLength(1); jobs[0].resolve(result()); await h.settle();
});

test("a failed transcribe stays listed with its error and the next file still starts", async () => {
    const h = fixture(); drop("/bad.wav", "/next.wav"); await h.settle();
    jobs[0].reject(new Error("corrupt audio")); await h.settle();
    expect(cards(h.handle.current).map(c => c.props.className.match(/file-card--\w+/)?.[0])).toEqual(["file-card--error", "file-card--processing"]);
    expect(text(cards(h.handle.current)[0])).toContain("Failed");
    expect(nodes(h.handle.current).some(n => n.props?.role === "alert" && text(n).includes("corrupt audio"))).toBe(true);
    expect(jobs.map(job => job.args.path)).toEqual(["/bad.wav", "/next.wav"]);
    expect(calls.filter(c => c.cmd === "save_transcript_history")).toHaveLength(0);
});
