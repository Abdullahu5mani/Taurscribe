import { beforeEach, expect, test } from "bun:test";
import { byLabel, cards, createFilePanelHarness, nodes, text } from "../hookHarness";

const { jobs, drop, result, fixture, reset } = await createFilePanelHarness();
beforeEach(reset);

test("voice enrollment blocks Re-run without losing the completed transcript", async () => {
    const h = fixture(); drop("/saved.wav"); await h.settle();
    jobs[0].resolve(result("Original completed transcript")); await h.settle();
    // The completed, selected file already displays its transcript.
    expect(text(h.handle.current)).toContain("Original completed transcript");
    h.setProps({ isVoiceEnrolling: true });
    const rerun = nodes(h.handle.current).find(n => n.props?.["aria-label"]?.startsWith("Re-transcribe saved.wav"));
    if (!rerun.props.disabled) await rerun.props.onClick();
    await h.settle();
    const jobCount = jobs.length;
    const visible = text(h.handle.current);
    if (jobs[1]) { jobs[1].resolve(result()); await h.settle(); }
    expect(jobCount).toBe(1);
    expect(visible).toContain("Original completed transcript");
});

test("model loading blocks Retry on an earlier failed file", async () => {
    const h = fixture(); drop("/failed.wav"); await h.settle();
    jobs[0].reject("temporary inference failure"); await h.settle();
    h.setProps({ isModelLoading: true });
    const retry = byLabel(h.handle.current, "Retry transcribing failed.wav");
    if (!retry.props.disabled) await retry.props.onClick();
    await h.settle();
    const jobCount = jobs.length;
    if (jobs[1]) { jobs[1].resolve(result()); await h.settle(); }
    expect(jobCount).toBe(1);
});

test("a failed transcribe keeps its error text while model loading blocks retry", async () => {
    const h = fixture(); drop("/failed.wav"); await h.settle();
    jobs[0].reject("temporary inference failure"); await h.settle();
    h.setProps({ isModelLoading: true }); await h.settle();
    expect(cards(h.handle.current)).toHaveLength(1);
    expect(cards(h.handle.current)[0].props.className).toContain("file-card--error");
    expect(text(h.handle.current)).toContain("temporary inference failure");
    const retry = byLabel(h.handle.current, "Retry transcribing failed.wav");
    expect(retry.props.disabled).toBe(true);
    await h.settle();
    expect(jobs).toHaveLength(1);
});
