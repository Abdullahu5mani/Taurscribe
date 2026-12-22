import "./dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "./backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup } = await import("@testing-library/react");
const { MeetingsTab } = await import("../../src/components/settings/MeetingsTab");

let detecting = true;
let calls: unknown[] = [];
beforeEach(() => {
    backend.reset();
    detecting = true;
    calls = [];
    backend.handlers.set("get_audio_source_mode", () => "mic");
    backend.handlers.set("get_auto_record_meetings", () => false);
    backend.handlers.set("get_speaker_match_threshold", () => 0.6);
    backend.handlers.set("get_meeting_continue_minutes", () => 10);
    backend.handlers.set("get_meeting_detection_status", () => ({ is_watching: detecting, supported: true, active_meetings: calls }));
});
afterEach(() => cleanup());

const view = () => render(<MeetingsTab speakerModelDownloaded diarizationModelDownloaded onOpenModels={() => {}} speechModels={[{ id: "granite-speech-5-nc", label: "Granite" }]} />);
const ready = () => waitFor(() => expect(backend.called("get_meeting_detection_status").length).toBe(1));

test("turning on auto-record tells the backend and saves the setting", async () => {
    view(); await ready();
    const toggle = screen.getByTestId("auto-record-meetings-toggle");
    await waitFor(() => expect((toggle as HTMLInputElement).disabled).toBe(false));
    fireEvent.click(toggle);
    await waitFor(() => expect(backend.settings.auto_record_meetings).toBe(true));
    expect(backend.called("set_auto_record_meetings").at(-1)?.args).toEqual({ enabled: true });
});

test("turning off detection stops the detector, saves it, and disables auto-record and the banner", async () => {
    view(); await ready();
    fireEvent.click(screen.getByTestId("meeting-detection-toggle"));
    await waitFor(() => expect(backend.settings.meeting_detection_enabled).toBe(false));
    expect(backend.called("stop_meeting_detection").length).toBe(1);
    expect((screen.getByTestId("auto-record-meetings-toggle") as HTMLInputElement).disabled).toBe(true);
    expect((screen.getByTestId("meeting-banner-toggle") as HTMLInputElement).disabled).toBe(true);
});

test("the call audio source switches between microphone only and both channels", async () => {
    view(); await ready();
    fireEvent.click(screen.getByTestId("audio-source-dual-btn"));
    await waitFor(() => expect(backend.called("set_audio_source_mode").length).toBe(1));
    expect(backend.called("set_audio_source_mode")[0].args).toEqual({ mode: "dual_channel" });
    await waitFor(() => expect(backend.settings.audio_source_mode).toBe("dual_channel"));
    fireEvent.click(screen.getByTestId("audio-source-mic-btn"));
    await waitFor(() => expect(backend.settings.audio_source_mode).toBe("mic"));
    expect(backend.called("set_audio_source_mode").at(-1)?.args).toEqual({ mode: "mic" });
});

test("the continue window and auto-record delay save their chosen values", async () => {
    view(); await ready();
    const continueButtons = screen.getByTestId("continue-window-group").querySelectorAll("button");
    const last = continueButtons[continueButtons.length - 1];
    fireEvent.click(last);
    await waitFor(() => expect(backend.called("set_meeting_continue_minutes").length).toBe(1));
    const minutes = backend.called("set_meeting_continue_minutes")[0].args.minutes;
    await waitFor(() => expect(backend.settings.meeting_continue_minutes).toBe(minutes));
    // The undo window only applies to auto-recording, so it is disabled until that is on.
    expect((screen.getByTestId("auto-record-delay-10") as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByTestId("auto-record-meetings-toggle"));
    await waitFor(() => expect((screen.getByTestId("auto-record-delay-10") as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(screen.getByTestId("auto-record-delay-10"));
    await waitFor(() => expect(backend.settings.meeting_autorecord_delay).toBe(10));
});

test("Keep the live transcript stores live; choosing a model again is applied and saved", async () => {
    view(); await ready();
    const select = screen.getByTestId("settings-meeting-model-select") as HTMLSelectElement;
    expect(select.value).toBe("granite-speech-5-nc");
    fireEvent.change(select, { target: { value: "live" } });
    await waitFor(() => expect(backend.settings.meeting_transcription_model).toBe("live"));
    expect(backend.called("set_meeting_transcription_model")[0].args).toEqual({ modelId: "live" });
    fireEvent.change(select, { target: { value: "granite-speech-5-nc" } });
    await waitFor(() => expect(backend.settings.meeting_transcription_model).toBe("granite-speech-5-nc"));
    expect(backend.called("set_meeting_transcription_model").at(-1)?.args).toEqual({ modelId: "granite-speech-5-nc" });
});

test("separating overlapping speech is on by default and saves when turned off", async () => {
    view(); await ready();
    const toggle = screen.getByTestId("meeting-separate-overlaps") as HTMLInputElement;
    expect(toggle.checked).toBe(true);
    fireEvent.click(toggle);
    await waitFor(() => expect(backend.settings.meeting_separate_overlaps).toBe(false));
    expect(toggle.checked).toBe(false);
});

test("call notifications are on by default, save when turned off, and grey out with detection", async () => {
    view(); await ready();
    const toggle = screen.getByTestId("meeting-call-alerts-toggle") as HTMLInputElement;
    expect(toggle.checked).toBe(true);
    fireEvent.click(toggle);
    await waitFor(() => expect(backend.settings.meeting_call_alerts).toBe(false));
    expect(toggle.checked).toBe(false);
    fireEvent.click(screen.getByTestId("meeting-detection-toggle"));
    await waitFor(() => expect(toggle.disabled).toBe(true));
});

// MeetingInfo as meeting_detector.rs sends it.
const zoom = { pid: 4242, app_name: "zoom.us", title: "Zoom Meeting", url: "", platform: "zoom", confidence: 90, should_record: true, is_using_mic: true, is_playing_audio: true };
const activeCalls = () => [...document.querySelectorAll(".info-row")].find((n) => n.textContent?.includes("Active calls"))?.querySelector(".info-row-value")?.textContent;

test("Active calls counts the calls the detector reports, and follows them as they start and end", async () => {
    calls = [zoom];
    view(); await ready();
    await waitFor(() => expect(activeCalls()).toBe("1 in progress"));
    calls = [];
    backend.emit("meeting-ended", zoom);
    await waitFor(() => expect(activeCalls()).toBe("None detected"));
    calls = [zoom];
    backend.emit("meeting-detected", zoom);
    await waitFor(() => expect(activeCalls()).toBe("1 in progress"));
});
