// Audit F26: a meeting update put the tray back to Ready mid-download or
// mid-file, hiding what the app was doing.
import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

let trays: { state: string; detail?: string }[] = [];
const tray = { ...await import("../../../src/shared/tray") };
mock.module("../../../src/shared/tray", () => ({
    ...tray,
    setTrayMeeting: () => {},
    setTrayState: async (state: string, _meeting?: unknown, detail?: string) => { trays.push({ state, detail }); },
}));
const { useTraySync } = await import("../../../src/shared/useTraySync");
beforeEach(() => { trays = []; });

const base = {
    meeting: null, callEnded: false, activeMeeting: null, isRecording: false, isPaused: false,
    isProcessingTranscript: false, isFileTranscribing: false, notice: null,
    downloadProgress: {}, settingsModels: [],
};
const call = (pid: number) => ({ pid, app_name: "Zoom", title: `Call ${pid}`, url: "", platform: "zoom", confidence: 90, should_record: true, is_using_mic: true, is_playing_audio: true });

test("a meeting update during a file's transcription keeps the file in the tray", async () => {
    let props: any = { ...base, isFileTranscribing: true };
    const v = renderHook(() => useTraySync(props)); await v.settle();
    trays = [];
    props = { ...props, meeting: call(1) }; v.rerender(); await v.settle();
    expect(trays.map(t => t.state)).not.toContain("ready");
    v.unmount();
});

test("a meeting update during a download keeps the download in the tray", async () => {
    let props: any = { ...base, downloadProgress: { granite: { bytes: 10, total: 100 } }, settingsModels: [{ id: "granite", name: "Granite" }] };
    const v = renderHook(() => useTraySync(props)); await v.settle();
    trays = [];
    props = { ...props, meeting: call(2) }; v.rerender(); await v.settle();
    expect(trays.map(t => t.state)).not.toContain("ready");
    expect(trays.at(-1)).toMatchObject({ state: "downloading", detail: "Granite · 10%" });
    v.unmount();
});

test("with nothing else going on, a meeting update still shows Ready", async () => {
    let props: any = { ...base };
    const v = renderHook(() => useTraySync(props)); await v.settle();
    trays = [];
    props = { ...props, meeting: call(3) }; v.rerender(); await v.settle();
    expect(trays.at(-1)?.state).toBe("ready");
    v.unmount();
});
