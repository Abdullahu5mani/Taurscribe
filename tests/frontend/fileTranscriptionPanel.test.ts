import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "./hookHarness";

function deferred<T>() {
    let resolve!: (v: T) => void, reject!: (e: unknown) => void;
    const promise = new Promise<T>((a, b) => { resolve = a; reject = b; });
    return { promise, resolve, reject };
}
const calls: { cmd: string; args: any }[] = [];
const jobs: { args: any; resolve: (v: any) => void; reject: (e: unknown) => void }[] = [];
let historyFailure = false;
let historyPending: Promise<unknown> | null = null;
let pickerResult: string[] | string | null = null;
let historyRows: any[] | null = null;
let deleteFailure = false;
let searchResponse: (() => Promise<any[]>) | null = null;
let fullRecords = new Map<number, any>();
let registrationPending = false;
const registrations: (() => void)[] = [];
const progressListeners = new Set<(e: any) => void>();
const pausedListeners = new Set<(e: any) => void>();
let filesPaused = false;
const dropListeners = new Set<(e: any) => void>();
const frames = new Map<number, (time: number) => void>();
let nextFrame = 0;

const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string, args: any) => {
    calls.push({ cmd, args });
    if (cmd === "transcribe_file") {
        const pending = deferred<any>(); jobs.push({ args, ...pending }); return pending.promise;
    }
    if (cmd === "save_transcript_history") {
        if (historyFailure) throw new Error("disk full");
        return historyPending;
    }
    if (["finish_file_transcription_batch", "cancel_file_transcription"].includes(cmd)) return null;
    if (cmd === "rename_file_transcript") return null;
    if (cmd === "delete_transcript_history") {
        if (deleteFailure) throw new Error("delete failed");
        historyRows = (historyRows ?? []).filter(row => row.id !== args.id);
        fullRecords.delete(args.id);
        return null;
    }
    if (cmd === "search_library") return searchResponse ? searchResponse() : [];
    if (cmd === "get_transcript_history") return fullRecords.get(args.id);
    if (cmd === "get_file_transcription_paused") return filesPaused;
    if (cmd === "list_transcript_history" && historyRows) return historyRows;
    if (cmd === "set_file_transcription_paused") {
        filesPaused = args.paused;
        for (const fn of pausedListeners) fn({ payload: filesPaused });
        return null;
    }
    throw new Error(`Unexpected command ${cmd}`);
} }));
const register = async (set: Set<any>, fn: any) => {
    set.add(fn);
    if (registrationPending) await new Promise<void>(r => registrations.push(r));
    return () => set.delete(fn);
};
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...realEvent, listen: (name: string, fn: any) => {
    if (name === "file-transcription-paused") {
        pausedListeners.add(fn);
        return Promise.resolve(() => pausedListeners.delete(fn));
    }
    if (name === "file-transcription-paused") return Promise.resolve(() => {});
    expect(name).toBe("file-transcription-progress"); return register(progressListeners, fn);
} }));
const realWebview = { ...(await import("@tauri-apps/api/webview")) };
mock.module("@tauri-apps/api/webview", () => ({ ...realWebview,
    getCurrentWebview: () => ({ onDragDropEvent: (fn: any) => register(dropListeners, fn) }),
}));
const realDialog = { ...(await import("@tauri-apps/plugin-dialog")) };
mock.module("@tauri-apps/plugin-dialog", () => ({ ...realDialog, open: async () => pickerResult }));
(globalThis as any).requestAnimationFrame = (fn: any) => { frames.set(++nextFrame, fn); return nextFrame; };
(globalThis as any).cancelAnimationFrame = (id: number) => frames.delete(id);

const { FileTranscriptionPanel } = await import("../../src/components/FileTranscriptionPanel");
const nodes = (root: any): any[] => root == null || typeof root !== "object" ? []
    : Array.isArray(root) ? root.flatMap(nodes) : [root, ...nodes(root.props?.children)];
const text = (root: any): string => root == null || typeof root === "boolean" ? ""
    : typeof root !== "object" ? String(root) : Array.isArray(root) ? root.map(text).join(" ").replace(/\s+%/g, "%") : text(root.props?.children);
const byLabel = (root: any, label: string) => nodes(root).find(n => n.props?.["aria-label"] === label);
const cards = (root: any) => nodes(root).filter(n => n.props?.role === "article");
/** The selected file's pane (the first file until another is picked). */
const detail = (root: any) => nodes(root).find(n => n.props?.["data-testid"] === "files-detail");
const select = async (h: any, job: number) => { nodes(h.handle.current).find(n => n.props?.["data-testid"] === `file-select-${jobs[job].args.jobId}`).props.onClick(); await h.settle(); };
const openMenu = async (h: any, name: string) => { byLabel(h.handle.current, `More actions for ${name}`).props.onClick(); await h.settle(); };
const progress = (job: number, percent: number, status = "transcribing", id = jobs[job].args.jobId, timing: Record<string, any> = {}) => {
    for (const fn of progressListeners) fn({ payload: { path: jobs[job].args.path, job_id: id, percent, status, ...timing } });
};
const flushFrames = () => { const pending = [...frames.values()]; frames.clear(); for (const fn of pending) fn(0); };
const drop = (...paths: string[]) => { for (const fn of dropListeners) fn({ payload: { type: "drop", paths } }); };
const result = (transcript = "Recognized file speech") => ({ transcript, audio_duration_ms: 12000, processing_time_ms: 300 });
function fixture(strictEffects = false) {
    let props: any = { activeEngine: "granite", currentGraniteModel: "granite-test", asrBackend: "cpu" };
    const processing: boolean[] = [];
    props.onFileProcessingChange = (v: boolean) => processing.push(v);
    const view = renderHook(() => (FileTranscriptionPanel as any).type(props), { strictEffects });
    return { ...view, processing, setProps: (next: any) => { props = { ...props, ...next }; view.rerender(); } };
}
beforeEach(() => {
    calls.length = 0; jobs.length = 0; historyFailure = false; historyPending = null; pickerResult = null;
    registrationPending = false; registrations.length = 0; progressListeners.clear(); dropListeners.clear(); frames.clear();
    pausedListeners.clear(); filesPaused = false; historyRows = null;
    deleteFailure = false; searchResponse = null; fullRecords.clear();
});

test("hidden Files panel does not consume meeting recording drops", async () => {
    const view = fixture(); await view.settle();
    view.setProps({ isVisible: false });
    drop("/audio/meeting.wav"); await view.settle();
    expect(jobs).toHaveLength(0);
    view.setProps({ isVisible: true });
    drop("/audio/dictation.wav"); await view.settle();
    expect(jobs).toHaveLength(1);
});

test("picker preserves original path, chosen engine/model and timing in text-only history", async () => {
    const h = fixture(); pickerResult = ["/Users/test/Interview.WAV"];
    await byLabel(h.handle.current, "Browse audio files").props.onClick(); await h.settle();
    expect(jobs[0].args).toMatchObject({ path: pickerResult[0], expectedEngine: "granite", expectedModelId: "granite-test", useGpu: false, deferAutoUnload: true });
    jobs[0].resolve(result()); await h.settle();
    expect(calls.find(c => c.cmd === "save_transcript_history")?.args).toMatchObject({ sourcePath: pickerResult[0], importMethod: "picker", audioSource: "Interview.WAV", engine: "granite", modelId: "granite-test", durationMs: 12000, processingTimeMs: 300 });
    expect(calls.filter(c => /copy|delete|remove.*audio/.test(c.cmd))).toHaveLength(0);
});

test("OS drop handles mixed extensions and Windows paths without transcribing unsupported files", async () => {
    const h = fixture(); drop("C:\\Calls\\brief.MP3", "/notes.txt", "/clip.FLAC"); await h.settle();
    expect(cards(h.handle.current)).toHaveLength(2);
    expect(jobs[0].args.path).toBe("C:\\Calls\\brief.MP3");
    jobs[0].resolve(result()); await h.settle();
    expect(calls.find(c => c.cmd === "save_transcript_history")?.args).toMatchObject({ importMethod: "drop", audioSource: "brief.MP3", sourcePath: "C:\\Calls\\brief.MP3" });
    jobs[1].resolve(result()); await h.settle();
});

test("model loading blocks OS drops, including events after a prop change", async () => {
    const h = fixture(); h.setProps({ isModelLoading: true }); drop("/blocked.wav"); await h.settle();
    expect(jobs).toHaveLength(0); expect(text(h.handle.current)).toContain("Loading model");
    h.setProps({ isModelLoading: false }); drop("/ready.wav"); await h.settle(); expect(jobs).toHaveLength(1);
});

test("queue runs one file at a time and releases the batch only after the last file", async () => {
    const h = fixture(); drop("/a.wav", "/b.wav", "/c.wav"); await h.settle(); expect(jobs).toHaveLength(1);
    for (let n = 0; n < 3; n++) {
        expect(jobs[n].args.path).toBe(`/${"abc"[n]}.wav`);
        expect(calls.filter(c => c.cmd === "finish_file_transcription_batch")).toHaveLength(0);
        jobs[n].resolve(result()); await h.settle();
    }
    expect(jobs).toHaveLength(3); expect(cards(h.handle.current).every(c => c.props.className.includes("--done"))).toBe(true);
    expect(calls.filter(c => c.cmd === "finish_file_transcription_batch")).toHaveLength(1);
    expect(h.processing.at(-1)).toBe(false);
});

test("Pause all holds file transcription until Resume, and says so", async () => {
    const h = fixture(); drop("/long.wav", "/next.wav"); await h.settle();
    const pauseButton = () => nodes(h.handle.current).find(n => n.props?.["data-testid"] === "file-queue-pause-all");
    expect(text(pauseButton())).toBe("Pause all");
    await pauseButton().props.onClick(); await h.settle();
    expect(calls.find(c => c.cmd === "set_file_transcription_paused")?.args).toEqual({ paused: true });
    expect(text(pauseButton())).toBe("Resume");
    progress(0, 40, "paused by user"); flushFrames(); await h.settle();
    expect(text(cards(h.handle.current)[0])).toContain("Paused — press Resume to continue");
    // Another window (or the CLI) resuming is reflected here too.
    for (const fn of pausedListeners) fn({ payload: false });
    await h.settle();
    expect(text(pauseButton())).toBe("Pause all");
});

test("same-path jobs ignore old, missing and foreign job identifiers", async () => {
    const h = fixture(); drop("/repeat.wav", "/repeat.wav"); await h.settle();
    jobs[0].resolve(result()); await h.settle();
    progress(1, 90, "transcribing", jobs[0].args.jobId); progress(1, 95, "transcribing", null as any);
    for (const fn of progressListeners) fn({ payload: { path: "/other.wav", job_id: jobs[1].args.jobId, percent: 95 } });
    flushFrames(); await h.settle();
    expect(text(cards(h.handle.current)[1])).toContain("Decoding…");
    progress(1, 70); flushFrames(); await h.settle(); expect(text(cards(h.handle.current)[1])).toContain("Transcribing…");
});

test("the pipeline does not display fabricated percentages", async () => {
    const h = fixture(); drop("/progress.wav"); await h.settle();
    progress(0, 90); progress(0, 20); flushFrames(); await h.settle();
    expect(text(cards(h.handle.current)[0])).not.toContain("%");
});

test("done progress does not expose incomplete results or unlock removal before the command returns", async () => {
    const h = fixture(); drop("/tail.wav"); await h.settle(); progress(0, 100, "done"); flushFrames(); await h.settle();
    expect(cards(h.handle.current)[0].props.className).toContain("--processing");
    // A file being transcribed offers Cancel, never Remove.
    expect(byLabel(h.handle.current, "Remove tail.wav")).toBeUndefined();
    jobs[0].resolve(result()); await h.settle(); expect(cards(h.handle.current)[0].props.className).toContain("--done");
});

test("live speed uses measured chunks, survives stale events, and resets between queued files", async () => {
    const h = fixture(); drop("/first.wav", "/second.wav"); await h.settle();
    expect(text(detail(h.handle.current))).toContain("Measuring speech speed");
    progress(0, 53, "transcribing", jobs[0].args.jobId, { transcribed_audio_ms: 60000, transcription_time_ms: 4000 });
    flushFrames(); await h.settle();
    expect(text(detail(h.handle.current))).toContain("15.0× realtime");
    // Timing changes even while the pipeline's percent remains unchanged.
    progress(0, 53, "transcribing", jobs[0].args.jobId, { transcribed_audio_ms: 90000, transcription_time_ms: 9000 });
    progress(0, 53, "transcribing", jobs[0].args.jobId, { transcribed_audio_ms: 60000, transcription_time_ms: 4000 });
    flushFrames(); await h.settle();
    expect(text(detail(h.handle.current))).toContain("10.0× realtime");
    progress(0, 53, "transcribing", "stale-job", { transcribed_audio_ms: 900000, transcription_time_ms: 1 });
    progress(0, 53, "transcribing", jobs[0].args.jobId, { transcribed_audio_ms: 90000, transcription_time_ms: 0 });
    flushFrames(); await h.settle();
    expect(text(detail(h.handle.current))).toContain("10.0× realtime");
    jobs[0].resolve(result()); await h.settle();
    expect(text(detail(h.handle.current))).toMatch(/40\.0×\s+overall speed/);
    await select(h, 1);
    expect(text(detail(h.handle.current))).toContain("Measuring speech speed");
    expect(text(detail(h.handle.current))).not.toContain("10.0×");
    jobs[1].resolve(result()); await h.settle();
});

test("file phases do not claim a speed during model loading or decoding", async () => {
    const h = fixture(); drop("/load.wav"); await h.settle();
    progress(0, 0, "loading model"); flushFrames(); await h.settle();
    expect(text(h.handle.current)).toContain("Loading model…");
    expect(text(h.handle.current)).not.toContain("× realtime");
    progress(0, 20, "decoding"); flushFrames(); await h.settle();
    expect(text(h.handle.current)).toContain("Decoding…");
    jobs[0].resolve(result()); await h.settle();
});

test("history failure preserves visible transcript and retry saves it without new inference", async () => {
    const h = fixture(); historyFailure = true; drop("/keep.wav"); await h.settle(); jobs[0].resolve(result()); await h.settle();
    // The transcript is on screen even though history could not save it.
    expect(text(detail(h.handle.current))).toContain("Recognized file speech");
    historyFailure = false;
    const retry = nodes(h.handle.current).find(n => n.props?.title === "Retry saving transcript to history");
    retry.props.onClick(); await h.settle(); expect(jobs).toHaveLength(1);
    expect(calls.filter(c => c.cmd === "save_transcript_history")).toHaveLength(2);
    expect(text(h.handle.current)).not.toContain("disk full");
});

test("two retry-save clicks from the same render cannot create duplicate history rows", async () => {
    const h = fixture(); historyFailure = true; drop("/retry.wav"); await h.settle(); jobs[0].resolve(result()); await h.settle();
    historyFailure = false; const pending = deferred<unknown>(); historyPending = pending.promise;
    const retry = nodes(h.handle.current).find(n => n.props?.title === "Retry saving transcript to history");
    retry.props.onClick(); retry.props.onClick(); await h.settle();
    const count = calls.filter(c => c.cmd === "save_transcript_history").length;
    pending.resolve(null); await h.settle(); expect(count).toBe(2);
});

test("saving history blocks Re-run and removal until persistence settles", async () => {
    const h = fixture(); const pending = deferred<unknown>(); historyPending = pending.promise;
    drop("/save.wav"); await h.settle(); jobs[0].resolve(result()); await h.settle();
    await openMenu(h, "save.wav");
    expect(byLabel(h.handle.current, "Remove save.wav").props.disabled).toBe(true);
    expect(nodes(h.handle.current).find(n => n.props?.["aria-label"]?.startsWith("Re-transcribe save.wav"))?.props.disabled).toBe(true);
    pending.resolve(null); await h.settle(); expect(byLabel(h.handle.current, "Remove save.wav").props.disabled).toBe(false);
});

test("failed and cancelled files do not block the next queued file or write history", async () => {
    const h = fixture(); drop("/failure.wav", "/cancel.wav", "/good.wav"); await h.settle();
    jobs[0].reject(new Error("corrupt audio")); await h.settle();
    jobs[1].reject(new Error("Transcription cancelled")); await h.settle();
    jobs[2].resolve(result()); await h.settle();
    expect(cards(h.handle.current).map(c => c.props.className.match(/file-card--\w+/)?.[0])).toEqual(["file-card--error", "file-card--cancelled", "file-card--done"]);
    expect(calls.filter(c => c.cmd === "save_transcript_history")).toHaveLength(1);
});

test("empty recognized text does not create a history entry", async () => {
    const h = fixture(); drop("/silence.wav"); await h.settle(); jobs[0].resolve(result("   ")); await h.settle();
    expect(calls.filter(c => c.cmd === "save_transcript_history")).toHaveLength(0);
});

test("changing models mid-batch: the current file keeps its model, queued files take the new one", async () => {
    const h = fixture(); drop("/a.wav", "/b.wav"); await h.settle();
    expect(jobs[0].args).toMatchObject({ expectedEngine: "granite", expectedModelId: "granite-test" });
    h.setProps({ activeEngine: "cohere2", currentCohere2Model: "cohere-test", asrBackend: "gpu" }); await h.settle();
    expect(text(h.handle.current)).toContain("Queued files will use the model you just picked");
    jobs[0].resolve(result()); await h.settle();
    expect(calls.find(c => c.cmd === "save_transcript_history")?.args).toMatchObject({ engine: "granite", modelId: "granite-test" });
    expect(jobs[1].args).toMatchObject({ expectedEngine: "cohere2", expectedModelId: "cohere-test", useGpu: true });
    jobs[1].resolve(result()); await h.settle();
    expect(calls.filter(c => c.cmd === "save_transcript_history")[1]?.args).toMatchObject({ engine: "cohere2", modelId: "cohere-test" });
});

test("progress and drag subscriptions arriving after unmount are both removed", async () => {
    registrationPending = true; const h = fixture(); h.unmount();
    for (const done of registrations) done(); await h.settle();
    expect(progressListeners.size).toBe(0); expect(dropListeners.size).toBe(0);
});

test("effect replay retains exactly one progress and one drag subscription", async () => {
    const h = fixture(true); await h.settle();
    expect(progressListeners.size).toBe(1); expect(dropListeners.size).toBe(1);
    h.unmount(); await h.settle(); expect(progressListeners.size).toBe(0); expect(dropListeners.size).toBe(0);
});

test("unmount cancels a scheduled progress frame and prevents queued inference after current work", async () => {
    const h = fixture(); drop("/current.wav", "/later.wav"); await h.settle(); progress(0, 60);
    h.unmount(); await h.settle(); expect(frames.size).toBe(0);
    jobs[0].resolve(result()); await h.settle(); expect(jobs).toHaveLength(1);
});


test("voice setup blocks file drops and gives a truthful busy message", async () => {
    const h = fixture(); h.setProps({ isVoiceEnrolling: true });
    drop("/blocked.wav"); await h.settle();
    expect(jobs).toHaveLength(0);
    expect(text(h.handle.current)).toContain("Voice setup in progress");
    expect(text(h.handle.current)).not.toContain("Loading model");
    h.setProps({ isVoiceEnrolling: false }); drop("/ready.wav"); await h.settle();
    expect(jobs).toHaveLength(1);
    jobs[0].resolve(result()); await h.settle();
});

test("streamed steps stay active until the whole file finishes and saving has its own step", async () => {
    const h = fixture(); drop("/steps.wav"); await h.settle();
    const step = (key: string) => nodes(detail(h.handle.current)).find(n => n.props?.["data-step"] === key);
    progress(0, 83, "transcribing", jobs[0].args.jobId, {
        steps_started: ["open", "convert", "speech", "recognize"], steps_completed: ["model", "open"], backend: "CUDA0",
        transcribed_audio_ms: 16000, transcription_time_ms: 1000,
    }); flushFrames(); await h.settle();
    expect(step("open").props["data-state"]).toBe("complete");
    expect(step("convert").props["data-state"]).toBe("active");
    expect(text(step("recognize"))).toContain("CUDA");
    expect(text(h.handle.current)).toContain("16.0× realtime");
    expect(text(h.handle.current)).not.toContain("83%");
    progress(0, 83, "paused"); flushFrames(); await h.settle();
    expect(text(h.handle.current)).toContain("Paused for recording");
    expect(step("recognize").props["data-state"]).toBe("paused");
    const pending = deferred<unknown>(); historyPending = pending.promise;
    jobs[0].resolve(result()); await h.settle();
    expect(step("convert").props["data-state"]).toBe("complete");
    expect(text(step("recognize"))).toContain("CUDA");
    expect(step("save").props["data-state"]).toBe("active");
    pending.resolve(null); await h.settle();
    expect(step("save")).toBeUndefined();
    expect(text(h.handle.current)).not.toContain("Done");
    byLabel(h.handle.current, "Transcription details for steps.wav").props.onClick(); await h.settle();
    expect(step("save").props["data-state"]).toBe("complete");
});


test("failed jobs collapse stale checkmarks and retry starts with fresh details", async () => {
    const h = fixture(); drop("/failed.wav"); await h.settle();
    progress(0, 5, "transcribing", jobs[0].args.jobId, {
        steps_started: ["model", "open", "recognize"], steps_completed: ["model", "open"], backend: "CUDA0",
    }); flushFrames(); await h.settle();
    jobs[0].reject("transcribe: model load failed: run: gguf load error (status 4)"); await h.settle();
    expect(text(h.handle.current)).toContain("status 4");
    expect(nodes(h.handle.current).some(n => n.props?.["data-step"])).toBe(false);
    byLabel(h.handle.current, "Transcription details for failed.wav").props.onClick(); await h.settle();
    expect(text(h.handle.current)).toContain("Stopped");
    expect(text(h.handle.current)).not.toContain("CUDA0");
    byLabel(h.handle.current, "Retry transcribing failed.wav").props.onClick(); await h.settle();
    expect(jobs).toHaveLength(2);
    expect(nodes(h.handle.current).filter(n => n.props?.["data-state"] === "complete")).toHaveLength(0);
    jobs[1].resolve(result()); await h.settle();
    expect(nodes(h.handle.current).some(n => n.props?.["data-step"])).toBe(false);
});

const saved = (id: number, extra: Record<string, unknown> = {}) => ({
    id, created_at: new Date().toISOString(), transcript: `Saved transcript ${id}`, engine: "qwen3", model_id: "qwen3-asr-0.6b",
    audio_source: "notes.wav", source_path: "/missing/original/notes.wav", import_method: "drop",
    duration_ms: 1200, processing_time_ms: 200, grammar_llm_used: false, kind: "file", job_id: null, ...extra,
});

test("saved transcripts are listed with this session's files and open to their text", async () => {
    historyRows = [saved(1)];
    const h = fixture(); await h.settle();
    expect(text(h.handle.current)).toContain("1 saved transcript");
    // The newest entry opens on its own; its transcript is readable at once.
    expect(text(detail(h.handle.current))).toContain("Saved transcript 1");
    nodes(h.handle.current).find(n => n.props?.children === "Details").props.onClick(); await h.settle();
    expect(text(detail(h.handle.current))).toContain("/missing/original/notes.wav");
    expect(text(detail(h.handle.current))).toContain("Dragged and dropped");
});

test("legacy history entries label absent metadata honestly", async () => {
    historyRows = [saved(2, { source_path: null, import_method: null, model_id: null })];
    const h = fixture(); await h.settle();
    nodes(h.handle.current).find(n => n.props?.children === "Details").props.onClick(); await h.settle();
    expect(text(detail(h.handle.current))).toContain("Saved transcript 2");
    expect(text(detail(h.handle.current))).toContain("Not recorded for this older entry");
    expect(text(detail(h.handle.current))).toContain("Unknown (older entry)");
});

test("a file saved to history is listed once, as its history entry", async () => {
    historyRows = [];
    const h = fixture(); drop("/once.wav"); await h.settle();
    jobs[0].resolve(result()); await h.settle();
    expect(cards(h.handle.current)).toHaveLength(1);
    historyRows = [saved(7, { audio_source: "once.wav", source_path: "/once.wav", job_id: jobs[0].args.jobId })];
    // The save bumps the history refresh; the session row then gives way.
    h.setProps({ libraryRefreshKey: 1 }); await h.settle();
    expect(cards(h.handle.current)).toHaveLength(0);
    expect(nodes(h.handle.current).some(n => n.props?.["data-testid"] === "file-history-row-7")).toBe(true);
});

test("a queued library title survives transcription without changing the original source", async () => {
    const h = fixture(); drop("/recordings/REC_00987.wav"); await h.settle();
    const title = nodes(h.handle.current).find(n => n.props?.originalName === "REC_00987.wav");
    await title.props.onRename("Project kickoff"); await h.settle();
    expect(text(h.handle.current)).toContain("Project kickoff");
    jobs[0].resolve(result()); await h.settle();
    const save = calls.find(call => call.cmd === "save_transcript_history");
    expect(save?.args).toMatchObject({ audioSource: "REC_00987.wav", sourcePath: "/recordings/REC_00987.wav" });
    expect(calls.find(call => call.cmd === "rename_file_transcript")?.args).toMatchObject({ jobId: jobs[0].args.jobId, title: "Project kickoff" });
    expect(calls.some(call => /move|rename.*audio/.test(call.cmd))).toBe(false);
    h.unmount();
});

const byTestId = (h: ReturnType<typeof fixture>, id: string) => nodes(h.handle.current).find(n => n.props?.["data-testid"] === id);
const deleteSaved = async (h: ReturnType<typeof fixture>, id: number) => {
    byTestId(h, `file-history-more-${id}`).props.onClick(); await h.settle();
    byTestId(h, `file-history-delete-${id}`).props.onClick(); await h.settle();
    await byTestId(h, `file-history-delete-${id}`).props.onClick(); await h.settle();
};

test("deleting a saved session transcript removes its session copy too", async () => {
    historyRows = [];
    const h = fixture(); await h.settle();
    drop("/delete-me.wav"); await h.settle();
    historyRows = [saved(8, { job_id: jobs[0].args.jobId })];
    jobs[0].resolve(result("Private session words")); await h.settle();
    expect(byTestId(h, "file-history-row-8")).toBeDefined();
    expect(cards(h.handle.current)).toHaveLength(0);
    await deleteSaved(h, 8);
    expect(historyRows).toHaveLength(0);
    expect(cards(h.handle.current)).toHaveLength(0);
    expect(text(h.handle.current)).not.toContain("Private session words");
    expect(byTestId(h, "file-history-row-8")).toBeUndefined();
});

test("a failed deletion preserves the saved transcript and its session state", async () => {
    historyRows = [saved(9)];
    deleteFailure = true;
    const h = fixture(); await h.settle();
    await deleteSaved(h, 9);
    expect(byTestId(h, "file-history-row-9")).toBeDefined();
    expect(text(detail(h.handle.current))).toContain("Saved transcript 9");
    expect(text(h.handle.current)).toContain("delete failed");
});

test("deleting a fetched search result clears its text and stale search responses", async () => {
    historyRows = [saved(11, { transcript: "Unrelated file" })];
    const record = saved(10);
    fullRecords.set(10, record);
    const hit = { id: 10, kind: "file", title: "notes", text: record.transcript, created_at: record.created_at };
    searchResponse = async () => [hit];
    const h = fixture(); await h.settle();
    const search = byLabel(h.handle.current, "Search transcripts");
    search.props.onChange({ target: { value: "Saved" } }); await h.settle();
    await new Promise(resolve => setTimeout(resolve, 220)); await h.settle();
    byTestId(h, "file-history-row-10").props.onClick(); await h.settle();
    expect(text(detail(h.handle.current)).replace(/\s+/g, " ")).toContain(record.transcript);
    const late = deferred<any[]>();
    searchResponse = () => late.promise;
    byLabel(h.handle.current, "Search transcripts").props.onChange({ target: { value: "Saved transcript" } }); await h.settle();
    await new Promise(resolve => setTimeout(resolve, 220)); await h.settle();
    await deleteSaved(h, 10);
    expect(byTestId(h, "file-history-row-10")).toBeUndefined();
    expect(text(h.handle.current).replace(/\s+/g, " ")).not.toContain(record.transcript);
    late.resolve([hit]); await h.settle();
    expect(byTestId(h, "file-history-row-10")).toBeUndefined();
    expect(text(h.handle.current).replace(/\s+/g, " ")).not.toContain(record.transcript);
});

test("a dropped or picked path is queued, the next file waits, and the open row shows its transcript", async () => {
    const h = fixture();
    drop("/lectures/one.wav", "/lectures/two.wav"); await h.settle();
    expect(jobs.map(job => job.args.path)).toEqual(["/lectures/one.wav"]);
    expect(text(cards(h.handle.current)[1])).toContain("Queued");
    pickerResult = ["/lectures/three.wav"];
    await byLabel(h.handle.current, "Browse audio files").props.onClick(); await h.settle();
    expect(jobs).toHaveLength(1);
    expect(cards(h.handle.current)).toHaveLength(3);
    expect(text(cards(h.handle.current)[2])).toContain("Queued");
    const openName = () => nodes(detail(h.handle.current)).find(n => n.props?.originalName).props.originalName;
    expect(openName()).toBe("one.wav");
    jobs[0].resolve(result("Words from the first file")); await h.settle();
    expect(jobs.map(job => job.args.path)).toEqual(["/lectures/one.wav", "/lectures/two.wav"]);
    expect(openName()).toBe("one.wav");
    expect(text(detail(h.handle.current))).toContain("Words from the first file");
    expect(text(cards(h.handle.current)[2])).toContain("Queued");
});

test("the row you selected stays open after another file finishes", async () => {
    const h = fixture();
    drop("/lectures/one.wav", "/lectures/two.wav"); await h.settle();
    const selects = () => nodes(h.handle.current).filter(n => String(n.props?.["data-testid"] ?? "").startsWith("file-select-"));
    selects()[1].props.onClick(); await h.settle();
    expect(text(detail(h.handle.current))).toContain("Waiting for the files ahead of it");
    const openName = () => nodes(detail(h.handle.current)).find(n => n.props?.originalName).props.originalName;
    expect(openName()).toBe("two.wav");
    jobs[0].resolve(result("Words from the first file")); await h.settle();
    expect(jobs.map(job => job.args.path)).toEqual(["/lectures/one.wav", "/lectures/two.wav"]);
    expect(openName()).toBe("two.wav");
    expect(text(detail(h.handle.current))).not.toContain("Words from the first file");
    nodes(h.handle.current).find(n => n.props?.["data-testid"] === `file-select-${jobs[0].args.jobId}`).props.onClick(); await h.settle();
    expect(text(detail(h.handle.current))).toContain("Words from the first file");
});

test("selecting a finished file follows it onto its history row and keeps that transcript open", async () => {
    historyRows = [saved(1, { transcript: "Older unrelated transcript", audio_source: "older.wav" })];
    const h = fixture(); await h.settle();
    drop("/finished.wav"); await h.settle();
    jobs[0].resolve(result("Words from this session")); await h.settle();
    nodes(h.handle.current).find(n => n.props?.["data-testid"] === `file-select-${jobs[0].args.jobId}`).props.onClick(); await h.settle();
    expect(text(detail(h.handle.current))).toContain("Words from this session");
    historyRows = [
        saved(1, { transcript: "Older unrelated transcript", audio_source: "older.wav" }),
        saved(7, { transcript: "Words stored in history", audio_source: "finished.wav", source_path: "/finished.wav", job_id: jobs[0].args.jobId }),
    ];
    h.setProps({ libraryRefreshKey: 1 }); await h.settle();
    expect(cards(h.handle.current)).toHaveLength(0);
    expect(nodes(h.handle.current).find(n => n.props?.["data-testid"] === "file-history-row-7").props["aria-current"]).toBe("true");
    expect(nodes(h.handle.current).find(n => n.props?.["data-testid"] === "file-history-row-1").props["aria-current"]).toBeUndefined();
    expect(text(detail(h.handle.current))).toContain("Words stored in history");
    expect(text(detail(h.handle.current))).not.toContain("Words from this session");
    expect(text(detail(h.handle.current))).not.toContain("Older unrelated transcript");
});

test("pause leaves the transcribing file and the queued file in place, and says so", async () => {
    const h = fixture(); drop("/long.wav", "/next.wav"); await h.settle();
    const pauseButton = () => nodes(h.handle.current).find(n => n.props?.["data-testid"] === "file-queue-pause-all");
    await pauseButton().props.onClick(); await h.settle();
    progress(0, 40, "paused by user"); flushFrames(); await h.settle();
    expect(jobs.map(job => job.args.path)).toEqual(["/long.wav"]);
    expect(cards(h.handle.current)).toHaveLength(2);
    expect(text(cards(h.handle.current)[0])).toContain("Paused — press Resume to continue");
    expect(text(cards(h.handle.current)[1])).toContain("Queued");
    expect(text(detail(h.handle.current))).toContain("Paused — press Resume to continue");
    expect(text(pauseButton())).toBe("Resume");
});
