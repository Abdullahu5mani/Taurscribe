import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { act, cleanup, render } from "@testing-library/react";
import { backend, installBackend } from "../backend";

await installBackend();
const { createMeetingDictation } = await import("../../../src/dictation/meetingDictation");
const { DictationStatus } = await import("../../../src/dictation/DictationStatus");

beforeEach(() => backend.reset());
afterEach(() => cleanup());

test("the overlay is hidden when the meeting ends while a dictation is transcribed", async () => {
    const phases: string[] = [];
    let release!: (heard: { text: string; history_id: null }) => void;
    backend.handlers.set("stop_meeting_dictation", () => new Promise(resolve => { release = resolve; }));
    const controller = createMeetingDictation({
        overlay: { feedback: async (phase: string) => { phases.push(phase); }, waitForPendingClips: async () => {} } as any,
        playError() {}, setHeaderStatus() {},
    });
    await controller.press();
    const done = controller.release();
    await Promise.resolve();
    controller.meetingEnded();
    release({ text: "hello there", history_id: null });
    await done;
    expect(phases).toEqual(["recording", "transcribing", "hidden"]);
    expect(backend.called("type_text")).toHaveLength(0);
    // Nothing is left to hide: a later ending must not touch the overlay.
    controller.meetingEnded();
    expect(phases).toHaveLength(3);
});

test("a status message shows on the Mic screen even with no model", async () => {
    const status = (message: string | null) => <DictationStatus isRecording={false} isPaused={false} isProcessing={false}
        pendingCount={0} getRecordingMs={() => 0} message={message} noModel />;
    const view = render(status("Microphone access is off"));
    await act(async () => { await Promise.resolve(); });
    expect(view.container.textContent).toContain("Microphone access is off");
    view.rerender(status(null));
    expect(view.container.textContent).toContain("Download a speech model below");
});

const terminal = { id: "t", name: "Terminal", pattern: "Terminal", enabled: true, style: "Original" as const, vocabulary: ["kubectl"] };

/** One dictation into a call, with the Terminal in front and the clean-up on. */
async function dictateDuringCall(profiles: any[]) {
    backend.handlers.set("get_active_context_preview", () => ({ active_window: "Terminal" }));
    backend.handlers.set("stop_meeting_dictation", () => ({ text: "git push origin main", history_id: 5 }));
    backend.handlers.set("correct_text", () => "Git push to the origin's main.");
    backend.handlers.set("type_text", () => ({ ok: true }));
    const controller = createMeetingDictation({
        overlay: { feedback: async () => {}, waitForPendingClips: async () => {} } as any,
        playError() {}, setHeaderStatus() {},
        text: { dictionary: () => [], snippets: () => [], cleanup: () => "Clean", profiles: () => profiles },
    });
    await controller.press();
    await controller.release();
}

test("a dictation during a call is not rewritten for an app set to Original", async () => {
    await dictateDuringCall([terminal]);
    expect(backend.called("correct_text")).toHaveLength(0);
    expect(backend.called("type_text")[0].args.text).toBe("git push origin main");
    expect(backend.called("stop_meeting_dictation")[0].args).toEqual({ vocabulary: ["kubectl"] });
    expect(backend.called("set_transcript_profile")[0].args).toEqual({ id: 5, name: "Terminal" });
});

test("a dictation during a call uses its app's style and vocabulary", async () => {
    await dictateDuringCall([{ ...terminal, style: "Formatted" }]);
    expect(backend.called("correct_text")[0].args).toEqual({
        text: "git push origin main", style: "Formatted", vocabulary: ["kubectl"], appContext: "Terminal",
    });
});

test("with no app profiles a dictation during a call is cleaned up as before", async () => {
    await dictateDuringCall([]);
    expect(backend.called("get_active_context_preview")).toHaveLength(0);
    expect(backend.called("correct_text")[0].args).toEqual({ text: "git push origin main", style: "Clean" });
    expect(backend.called("set_transcript_profile")).toHaveLength(0);
});

test("Esc throws away a dictation made during a call", async () => {
    const phases: string[] = [];
    const controller = createMeetingDictation({
        overlay: { feedback: async (phase: string) => { phases.push(phase); }, waitForPendingClips: async () => {} } as any,
        playError() {}, setHeaderStatus() {},
    });
    await controller.press();
    controller.cancel();
    await controller.release();
    expect(phases).toEqual(["recording", "cancelled"]);
    expect(backend.called("cancel_meeting_dictation")).toHaveLength(1);
    expect(backend.called("stop_meeting_dictation")).toHaveLength(0);
    expect(backend.called("type_text")).toHaveLength(0);
    // Nothing to cancel: Esc is left alone.
    controller.cancel();
    expect(backend.called("cancel_meeting_dictation")).toHaveLength(1);
});
