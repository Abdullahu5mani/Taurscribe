import { beforeEach, expect, test } from "bun:test";
import { byLabel, cards, createFilePanelHarness, nodes, text } from "../hookHarness";

const { calls, jobs, progressListeners, flushFrames, drop, result, fixture, reset } = await createFilePanelHarness();
beforeEach(reset);

test("Cancel all keeps the app busy until its active native job has stopped", async () => {
    const h = fixture(); drop("/long.wav", "/waiting.wav"); await h.settle();
    expect(jobs.length).toBe(1);
    expect(h.processing.at(-1)).toBe(true);
    byLabel(h.handle.current, "Cancel all queued and active file transcriptions").props.onClick();
    await h.settle();
    expect(calls.filter(c => c.cmd === "cancel_file_transcription").map(c => c.args.path)).toEqual(["/long.wav"]);
    expect(calls.find(c => c.cmd === "cancel_file_transcription")?.args.jobId).toBe(jobs[0].args.jobId);
    const busyBeforeNativeExit = h.processing.at(-1);
    const finishedBeforeExit = calls.some(c => c.cmd === "finish_file_transcription_batch");
    jobs[0].reject("Transcription cancelled"); await h.settle();
    expect(jobs.length).toBe(1);
    expect(finishedBeforeExit).toBe(false);
    expect(h.processing.at(-1)).toBe(false);
    expect(busyBeforeNativeExit).toBe(true);
});

test("cancelling one file keeps the app busy while the native job drains", async () => {
    const h = fixture(); drop("/one.wav"); await h.settle();
    const cancel = nodes(h.handle.current).find(n => n.props?.["aria-label"]?.startsWith("Cancel transcription for"));
    expect(cancel).toBeDefined();
    cancel.props.onClick(); await h.settle();
    expect(h.processing.at(-1)).toBe(true);
    jobs[0].reject("Transcription cancelled"); await h.settle();
    expect(h.processing.at(-1)).toBe(false);
});

test("file cancellation targets the exact run, so a delayed request cannot cancel a rerun", async () => {
    const h = fixture(); drop("/repeat.wav"); await h.settle();
    const cancel = nodes(h.handle.current).find(n => n.props?.["aria-label"]?.startsWith("Cancel transcription for"));
    cancel.props.onClick(); await h.settle();
    const request = calls.find(c => c.cmd === "cancel_file_transcription")!;
    expect(request.args).toEqual({ path: "/repeat.wav", jobId: jobs[0].args.jobId });
    jobs[0].reject("Transcription cancelled"); await h.settle();
    const retry = byLabel(h.handle.current, "Transcribe repeat.wav");
    expect(retry).toBeDefined();
    retry.props.onClick(); await h.settle();
    expect(jobs[1].args.jobId).not.toBe(request.args.jobId);
});

test("rerunning a finished file has a fresh identity and ignores progress from its earlier run", async () => {
    const h = fixture(); drop("/again.wav"); await h.settle();
    const previousId = jobs[0].args.jobId;
    jobs[0].resolve(result()); await h.settle();
    const rerun = nodes(h.handle.current).find(n => n.props?.["aria-label"]?.startsWith("Re-transcribe again.wav"));
    rerun.props.onClick(); await h.settle();
    expect(jobs[1].args.jobId).not.toBe(previousId);
    for (const fn of progressListeners) fn({payload:{path:jobs[1].args.path,job_id:jobs[1].args.jobId,percent:30,status:"transcribing",backend:"CUDA0"}});
    flushFrames(); await h.settle();
    for (const fn of progressListeners) fn({payload:{path:jobs[0].args.path,job_id:previousId,percent:99,status:"finalizing",backend:"CPU"}});
    flushFrames(); await h.settle();
    // Hardware is shown in the detail pipeline, rather than the compact row.
    expect(text(h.handle.current)).toContain("CUDA");
    expect(text(h.handle.current)).not.toContain("CPU");
    expect(text(cards(h.handle.current)[0])).toContain("Transcribing…");
});

test("cancelling the active file leaves it listed as Cancelled and still runs the file behind it", async () => {
    const h = fixture(); drop("/long.wav", "/waiting.wav"); await h.settle();
    nodes(h.handle.current).find(n => n.props?.["aria-label"]?.startsWith("Cancel transcription for")).props.onClick();
    await h.settle();
    jobs[0].reject("Transcription cancelled"); await h.settle();
    expect(cards(h.handle.current).map(c => c.props.className.match(/file-card--\w+/)?.[0])).toEqual(["file-card--cancelled", "file-card--processing"]);
    // Said once, beside the file's name: stopping it yourself is not an error.
    expect(nodes(h.handle.current).some(n => n.props?.role === "alert" && text(n).includes("Cancelled"))).toBe(false);
    expect(nodes(h.handle.current).some(n => n.type === "span" && text(n) === "Cancelled")).toBe(true);
    expect(jobs.map(job => job.args.path)).toEqual(["/long.wav", "/waiting.wav"]);
    expect(calls.filter(c => c.cmd === "save_transcript_history")).toHaveLength(0);
});

test("a re-run is a new file and closes the steps that were open", async () => {
    const h = fixture(); drop("/again.wav"); await h.settle();
    const previousId = jobs[0].args.jobId;
    jobs[0].resolve(result("Again words")); await h.settle();
    byLabel(h.handle.current, "Transcription details for again.wav").props.onClick(); await h.settle();
    expect(text(h.handle.current)).toContain("Hide steps");
    expect(nodes(h.handle.current).some(n => n.props?.["data-state"] === "complete")).toBe(true);
    nodes(h.handle.current).find(n => n.props?.["aria-label"]?.startsWith("Re-transcribe again.wav")).props.onClick();
    await h.settle();
    expect(jobs).toHaveLength(2);
    expect(jobs[1].args.jobId).not.toBe(previousId);
    expect(cards(h.handle.current)).toHaveLength(1);
    expect(nodes(h.handle.current).find(n => n.props?.["data-testid"] === `file-select-${previousId}`)).toBeUndefined();
    jobs[1].resolve(result("Again words")); await h.settle();
    expect(text(h.handle.current)).toContain("Again words");
    expect(text(h.handle.current)).toContain("Show steps");
    expect(text(h.handle.current)).not.toContain("Hide steps");
    expect(nodes(h.handle.current).some(n => n.props?.["data-step"])).toBe(false);
});
