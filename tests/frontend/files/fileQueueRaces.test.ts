import { beforeEach, expect, test } from "bun:test";
import { byLabel, cards, createFilePanelHarness, deferred, nodes, text } from "../hookHarness";
import { testTrace } from "../trace";
const trace = testTrace("file-queue");

const fp = await createFilePanelHarness({ onCall: (cmd, args) => trace("invoke", { cmd, args }) });
const { calls, jobs, drop, result, fixture } = fp;
beforeEach(fp.reset);


for (const busy of ["isModelLoading", "isVoiceEnrolling"]) {
    test(`queued files wait while ${busy} is active and resume when it clears`, async () => {
        trace("scenario", busy);
        const writing = deferred<null>(); fp.historyPending = writing.promise;
        const h = fixture(); drop("/first.wav", "/second.wav"); await h.settle();
        jobs[0].resolve(result()); await h.settle();
        h.setProps({ [busy]: true });
        writing.resolve(null); await h.settle();
        const startedWhileBusy = jobs.length;
        trace("while-busy", { started: startedWhileBusy, cards: cards(h.handle.current).map(text) });
        h.setProps({ [busy]: false }); await h.settle();
        expect(jobs).toHaveLength(2);
        jobs[1].resolve(result()); await h.settle();
        expect(startedWhileBusy).toBe(1);
    });
}

test("cancelling queued files while model loading is busy still finishes the native batch", async () => {
    const writing = deferred<null>(); fp.historyPending = writing.promise;
    const h = fixture(); drop("/first.wav", "/second.wav"); await h.settle();
    jobs[0].resolve(result()); await h.settle(); h.setProps({ isModelLoading: true });
    writing.resolve(null); await h.settle();
    byLabel(h.handle.current, "Cancel all queued and active file transcriptions").props.onClick(); await h.settle();
    trace("final.cancel-blocked-queue", calls);
    expect(jobs).toHaveLength(1);
    expect(calls.filter(c => c.cmd === "finish_file_transcription_batch")).toHaveLength(1);
});

test("a picked path waits behind a dropped file, and the finished row keeps its transcript open", async () => {
    const h = fixture();
    drop("/dropped.wav"); await h.settle();
    fp.pickerResult = "/picked.wav";
    await byLabel(h.handle.current, "Browse audio files").props.onClick(); await h.settle();
    expect(jobs.map(job => job.args.path)).toEqual(["/dropped.wav"]);
    expect(cards(h.handle.current)).toHaveLength(2);
    expect(text(cards(h.handle.current)[1])).toContain("Queued");
    jobs[0].resolve(result("Dropped file words")); await h.settle();
    expect(jobs.map(job => job.args.path)).toEqual(["/dropped.wav", "/picked.wav"]);
    const open = nodes(h.handle.current).find(n => n.props?.["data-testid"] === "files-detail");
    expect(text(open)).toContain("Dropped file words");
    expect(text(cards(h.handle.current)[0])).toContain("dropped");
});
