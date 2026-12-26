// Settings › Meetings: the live and final transcript models, and the
// meeting audio permission card's "Could not verify" and Check again.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup } = await import("@testing-library/react");
const { MeetingsTab } = await import("../../../src/settings/MeetingsTab");
const { MeetingAudioPermissions } = await import("../../../src/settings/MeetingAudioPermissions");
const { resetMeetingLiveModel } = await import("../../../src/meetings/meetingLive");

const models = [
    { id: "granite-speech-5", label: "Granite Speech 5", engine: "granite" as const, size_mb: 948 },
    { id: "small.en-q5_1", label: "Whisper Small", engine: "whisper" as const, size_mb: 181 },
];
beforeEach(() => {
    backend.reset();
    resetMeetingLiveModel();
    backend.handlers.set("get_audio_source_mode", () => "mic");
    backend.handlers.set("get_auto_record_meetings", () => false);
    backend.handlers.set("get_speaker_match_threshold", () => 0.6);
    backend.handlers.set("get_meeting_continue_minutes", () => 10);
    backend.handlers.set("get_meeting_detection_status", () => ({ is_watching: true, supported: true, active_meetings: [] }));
});
afterEach(() => cleanup());

const cohere = [
    { id: "cohere-transcribe-2.0", label: "Cohere Transcribe 2", engine: "cohere2" as const, size_mb: 2350 },
    { id: "cohere-transcribe-2.0-nano", label: "Cohere Transcribe 2 Nano", engine: "cohere2" as const, size_mb: 528 },
];
const meetingsTab = (speechModels = models) => render(<MeetingsTab speakerModelDownloaded diarizationModelDownloaded onOpenModels={() => {}} speechModels={speechModels} />);
const loaded = () => waitFor(() => expect(backend.called("get_meeting_detection_status").length).toBe(1));
const select = (id: string) => screen.getByTestId(id) as HTMLSelectElement;
const LIVE = "settings-meeting-live-model-select", FINAL = "settings-meeting-model-select";

test("by default meetings are live on Cohere Nano and finished with Cohere Transcribe 2", async () => {
    backend.handlers.set("get_meeting_transcription_model", () => null);
    meetingsTab([...cohere, ...models]); await loaded();
    expect(select(LIVE).value).toBe("cohere-transcribe-2.0-nano");
    expect(select(FINAL).value).toBe("cohere-transcribe-2.0");
    expect(select(LIVE).selectedOptions[0].textContent).toBe("Cohere Transcribe 2 Nano (default)");
    expect(select(FINAL).selectedOptions[0].textContent).toBe("Cohere Transcribe 2 (default)");
    expect([...select(FINAL).options].map(o => o.value)).toEqual(["live", "cohere-transcribe-2.0", "cohere-transcribe-2.0-nano", "granite-speech-5", "small.en-q5_1"]);
});

test("without the 2B the final default is Nano, then Granite, then keeping the live transcript", async () => {
    backend.handlers.set("get_meeting_transcription_model", () => null);
    meetingsTab([cohere[1], ...models]); await loaded();
    expect(select(FINAL).value).toBe("cohere-transcribe-2.0-nano");
    cleanup();
    meetingsTab(); await waitFor(() => expect(backend.called("get_meeting_detection_status").length).toBe(2));
    expect(select(FINAL).value).toBe("granite-speech-5");
    cleanup();
    meetingsTab([models[1]]); await waitFor(() => expect(backend.called("get_meeting_detection_status").length).toBe(3));
    expect(select(FINAL).value).toBe("live");
    expect(select(FINAL).selectedOptions[0].textContent).toBe("Keep the live transcript (default)");
});

test("choosing Keep the live transcript stores live", async () => {
    backend.handlers.set("get_meeting_transcription_model", () => null);
    meetingsTab([...cohere, ...models]); await loaded();
    fireEvent.change(select(FINAL), { target: { value: "live" } });
    await waitFor(() => expect(backend.settings.meeting_transcription_model).toBe("live"));
    expect(backend.called("set_meeting_transcription_model").at(-1)?.args).toEqual({ modelId: "live" });
    expect(select(FINAL).value).toBe("live");
});

test("a chosen live model is saved for the next meeting", async () => {
    meetingsTab([...cohere, ...models]); await loaded();
    fireEvent.change(select(LIVE), { target: { value: "cohere-transcribe-2.0-nano" } });
    await waitFor(() => expect(backend.settings.meeting_live_model).toBe("cohere-transcribe-2.0-nano"));
    expect(select(LIVE).value).toBe("cohere-transcribe-2.0-nano");
});

test("saved models that were deleted fall back to the defaults", async () => {
    backend.handlers.set("get_meeting_transcription_model", () => "large-v3-turbo");
    backend.settings.meeting_live_model = "cohere-transcribe-2.0";
    meetingsTab(); await loaded();
    expect(select(LIVE).value).toBe("granite-speech-5");
    expect(select(FINAL).value).toBe("granite-speech-5");
});

test("a chosen final model that is still downloaded stays chosen and can be changed", async () => {
    backend.handlers.set("get_meeting_transcription_model", () => "small.en-q5_1");
    meetingsTab(); await loaded();
    await waitFor(() => expect(select(FINAL).value).toBe("small.en-q5_1"));
    fireEvent.change(select(FINAL), { target: { value: "granite-speech-5" } });
    await waitFor(() => expect(backend.settings.meeting_transcription_model).toBe("granite-speech-5"));
    expect(backend.called("set_meeting_transcription_model").at(-1)?.args).toEqual({ modelId: "granite-speech-5" });
});

test("with no speech model downloaded only the live transcript can be kept", async () => {
    meetingsTab([]); await loaded();
    expect(screen.queryByTestId(LIVE)).toBeNull();
    expect(screen.getByText(/Download a speech model first/)).toBeTruthy();
    expect([...select(FINAL).options].map(o => o.value)).toEqual(["live"]);
});

test("the meeting audio card says when a permission could not be verified", async () => {
    backend.handlers.set("get_platform", () => "macos");
    backend.handlers.set("check_meeting_permissions", () => ({ microphone: "error", system_audio: "unsupported" }));
    render(<MeetingAudioPermissions />);
    await waitFor(() => expect(screen.getByText(/Microphone: Could not verify/)).toBeTruthy());
    expect(screen.getByText(/Call audio: Unavailable/)).toBeTruthy();
    expect(screen.getByText(/macOS 14.2 or later/)).toBeTruthy();
    expect(screen.getByTestId("meeting-audio-permissions-status").textContent).toBe("Needs attention");
});

test("Check again asks macOS when an update left the microphone undecided", async () => {
    let mic = "undetermined";
    backend.handlers.set("get_platform", () => "macos");
    backend.handlers.set("check_meeting_permissions", () => ({ microphone: mic, system_audio: "granted" }));
    backend.handlers.set("check_microphone_permission", () => mic);
    backend.handlers.set("request_microphone_permission", () => { mic = "granted"; return null; });
    render(<MeetingAudioPermissions />);
    await waitFor(() => expect(screen.getByText(/Microphone: Not enabled/)).toBeTruthy());
    fireEvent.click(screen.getByTestId("meeting-audio-check-again-btn"));
    await waitFor(() => expect(screen.getByTestId("meeting-audio-permissions-status").textContent).toBe("Ready"));
    expect(backend.called("request_microphone_permission")).toHaveLength(1);
    expect(backend.called("open_microphone_settings")).toHaveLength(0);
});

test("off macOS the meeting audio card isn't shown", async () => {
    backend.handlers.set("get_platform", () => "windows");
    const { container } = render(<MeetingAudioPermissions />);
    await waitFor(() => expect(backend.called("get_platform")).toHaveLength(1));
    expect(container.innerHTML).toBe("");
    expect(backend.called("check_meeting_permissions")).toHaveLength(0);
});

test("what counts as an action item is shown with the model's defaults and saved together", async () => {
    meetingsTab(); await loaded();
    const box = (id: string) => screen.getByTestId(`meeting-actions-${id}`) as HTMLInputElement;
    expect([box("maybes").checked, box("group-suggestions").checked, box("own-events").checked]).toEqual([true, false, false]);
    fireEvent.click(box("own-events"));
    fireEvent.click(box("maybes"));
    await waitFor(() => expect(backend.settings.meeting_action_choices).toEqual({ group_suggestions: false, own_events: true, maybes: false }));
    cleanup();
    meetingsTab();
    await waitFor(() => expect(box("own-events").checked).toBe(true));
    expect(box("maybes").checked).toBe(false);
});
