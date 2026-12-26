// "Test the models on this computer": the setup step (skip, waiting for
// downloads, results, applying the three suggestions) and the saved results
// Settings › Models shows again.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup } = await import("@testing-library/react");
const { StepBenchmark } = await import("../../../src/setup/StepBenchmark");
const { SpeechBenchmark } = await import("../../../src/models/SpeechBenchmark");
const { resetMeetingLiveModel } = await import("../../../src/meetings/meetingLive");
const { onMeetingModelChange } = await import("../../../src/meetings/meetingModel");

const models = [
    { id: "granite-speech-5", name: "Granite Speech 5" },
    { id: "cohere-transcribe-2.0-nano", name: "Cohere Transcribe 2 Nano" },
    { id: "cohere-transcribe-2.0", name: "Cohere Transcribe 2" },
];
const result = (model_id: string, dictation_ms: number, realtime_factor: number) => ({
    model_id, engine: model_id.startsWith("granite") ? "granite" : model_id.startsWith("cohere") ? "cohere2" : "whisper", backend: "MTL0",
    load_ms: 1500, dictation_ms, realtime_factor, wer: 0, error: null,
});
const fast = [result("granite-speech-5", 80, 137), result("cohere-transcribe-2.0-nano", 110, 85), result("cohere-transcribe-2.0", 350, 32)];

let nexts: number;
let dictation: string[];
beforeEach(() => {
    backend.reset();
    resetMeetingLiveModel();
    nexts = 0;
    dictation = [];
    backend.handlers.set("benchmark_speech_models", ({ modelIds }) => {
        for (const [index, id] of modelIds.entries()) {
            backend.emit("speech-benchmark-progress", { model_id: id, stage: "done", index, total: modelIds.length });
        }
        return { ok: true, data: fast.filter(r => modelIds.includes(r.model_id)), error: null };
    });
});
afterEach(() => cleanup());

const step = (pending: any[] = []) => (
    <StepBenchmark models={models} pending={pending} onNext={() => nexts++} onUseDictation={(id) => dictation.push(id)} />
);

test("Skip moves on without testing or saving anything", () => {
    render(step());
    expect(screen.getByTestId("wizard-bench-run").textContent).toBe("Run the test (about a minute)");
    fireEvent.click(screen.getByTestId("wizard-bench-skip"));
    expect(nexts).toBe(1);
    expect(backend.called("benchmark_speech_models")).toEqual([]);
    expect(backend.settings).toEqual({});
});

test("the test waits for running downloads, showing their progress, and can still be skipped", async () => {
    const downloading = [{ id: "cohere-transcribe-2.0", name: "Cohere Transcribe 2", state: { pct: 40, label: "40%" } }];
    const view = render(step(downloading));
    expect(screen.getByTestId("wizard-bench-downloads-note")).toBeTruthy();
    fireEvent.click(screen.getByTestId("wizard-bench-run"));
    const waiting = screen.getByTestId("wizard-bench-waiting");
    expect(waiting.textContent).toContain("Cohere Transcribe 2");
    expect(waiting.textContent).toContain("40%");
    expect(backend.called("benchmark_speech_models")).toEqual([]);
    expect((screen.getByTestId("wizard-bench-skip") as HTMLButtonElement).disabled).toBe(false);

    view.rerender(step([]));
    await waitFor(() => expect(screen.getByTestId("wizard-bench-results")).toBeTruthy());
    expect(backend.called("benchmark_speech_models")[0].args).toEqual({ modelIds: models.map(m => m.id) });
});

test("results show per model, with the three suggestions and their reasons, and are saved", async () => {
    render(step());
    fireEvent.click(screen.getByTestId("wizard-bench-run"));
    await waitFor(() => expect(screen.getByTestId("wizard-bench-results")).toBeTruthy());
    const row = screen.getByTestId("wizard-bench-result-cohere-transcribe-2.0").textContent;
    expect(row).toContain("Cohere Transcribe 2");
    expect(row).toContain("1.5 s");
    expect(row).toContain("0.35 s");
    expect(row).toContain("32×");
    const recs = screen.getByTestId("wizard-bench-recommendations").textContent!;
    expect(recs).toContain("DictationCohere Transcribe 2Most accurate that answers in under a second here (0.3 s)");
    expect(recs).toContain("Live meeting transcriptCohere Transcribe 2 NanoKeeps up with a call easily here (85× real time)");
    expect(recs).toContain("Final meeting transcriptCohere Transcribe 2Redoes an hour-long meeting");
    const saved = backend.settings.speech_benchmark as any;
    expect(saved.results).toEqual(fast);
    expect(Number.isNaN(Date.parse(saved.date))).toBe(false);

    // Keep the defaults applies nothing.
    fireEvent.click(screen.getByTestId("wizard-bench-keep"));
    expect(nexts).toBe(1);
    expect(dictation).toEqual([]);
    expect(backend.settings.meeting_live_model).toBeUndefined();
    expect(backend.called("set_meeting_transcription_model")).toEqual([]);
});

test("Use these applies the dictation model and both meeting models", async () => {
    render(step());
    fireEvent.click(screen.getByTestId("wizard-bench-run"));
    await waitFor(() => expect(screen.getByTestId("wizard-bench-use")).toBeTruthy());
    fireEvent.click(screen.getByTestId("wizard-bench-use"));
    await waitFor(() => expect(nexts).toBe(1));
    expect(dictation).toEqual(["cohere-transcribe-2.0"]);
    expect(backend.settings.meeting_live_model).toBe("cohere-transcribe-2.0-nano");
    expect(backend.settings.meeting_transcription_model).toBe("cohere-transcribe-2.0");
    expect(backend.called("set_meeting_transcription_model").map(c => c.args)).toEqual([{ modelId: "cohere-transcribe-2.0" }]);
});

test("while it runs, each model already has its row in the results table", async () => {
    let finish!: (v: unknown) => void;
    backend.handlers.set("benchmark_speech_models", () => new Promise((resolve) => { finish = resolve; }));
    render(step());
    fireEvent.click(screen.getByTestId("wizard-bench-run"));
    const table = await screen.findByTestId("wizard-bench-progress");
    expect(table.tagName).toBe("TABLE");
    expect(table.className).toContain("bench-table");
    for (const m of models) expect(screen.getByTestId(`wizard-bench-progress-${m.id}`).textContent).toContain(m.name);
    finish({ ok: true, data: fast, error: null });
    await waitFor(() => expect(screen.getByTestId("wizard-bench-results")).toBeTruthy());
});

test("a refused test says why and can run again", async () => {
    backend.handlers.set("benchmark_speech_models", () => ({ ok: false, data: null, error: { code: "already_recording", message: "Stop recording first" } }));
    render(step());
    fireEvent.click(screen.getByTestId("wizard-bench-run"));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toBe("Stop recording first"));
    expect(screen.getByTestId("wizard-bench-run")).toBeTruthy();
});

test("Settings shows the last saved test, and a Whisper pick is saved for meetings by its list id", async () => {
    backend.settings.speech_benchmark = {
        date: "2026-12-01T10:00:00.000Z",
        results: [result("whisper-large-v3-turbo", 400, 30), { ...result("cohere-transcribe-2.0", 0, 0), error: "Not enough memory" }],
    };
    render(<SpeechBenchmark idPrefix="models" showSaved models={[{ id: "whisper-large-v3-turbo", name: "Whisper Large v3 Turbo" }]}
        onUseDictation={(id) => dictation.push(id)} />);
    await waitFor(() => expect(screen.getByTestId("models-bench-results")).toBeTruthy());
    expect(screen.getByTestId("models-bench-result-cohere-transcribe-2.0").textContent).toContain("Failed: Not enough memory");
    expect(screen.queryByTestId("models-bench-keep")).toBeNull();
    fireEvent.click(screen.getByTestId("models-bench-use"));
    await waitFor(() => expect(backend.settings.meeting_transcription_model).toBe("large-v3-turbo"));
    expect(dictation).toEqual(["whisper-large-v3-turbo"]);
    expect(backend.settings.meeting_live_model).toBe("large-v3-turbo");
    expect(screen.getByTestId("models-bench-rerun")).toBeTruthy();
});

test("Use these shows an alert and skips saving when set_meeting_transcription_model fails", async () => {
    backend.handlers.set("set_meeting_transcription_model", () => {
        throw new Error("backend rejected model");
    });
    const announced: Array<string | null> = [];
    const unsubscribe = onMeetingModelChange((id) => announced.push(id));
    try {
        render(step());
        fireEvent.click(screen.getByTestId("wizard-bench-run"));
        await waitFor(() => expect(screen.getByTestId("wizard-bench-use")).toBeTruthy());
        fireEvent.click(screen.getByTestId("wizard-bench-use"));
        await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("backend rejected model"));
        expect(backend.settings.meeting_transcription_model).toBeUndefined();
        expect(backend.settings.meeting_live_model).toBeUndefined();
        expect(announced).toEqual([]);
        expect(dictation).toEqual([]);
        expect(nexts).toBe(0);
        expect(screen.queryByText("Saved.")).toBeNull();
    } finally {
        unsubscribe();
    }
});
