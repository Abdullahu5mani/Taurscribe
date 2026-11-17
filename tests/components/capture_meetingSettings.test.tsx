// Settings › Meetings: the meeting model when the chosen one is gone, and the
// meeting audio permission card's "Could not verify" and Check again.
import "./dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "./backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup } = await import("@testing-library/react");
const { MeetingsTab } = await import("../../src/components/settings/MeetingsTab");
const { MeetingAudioPermissions } = await import("../../src/components/settings/MeetingAudioPermissions");

const models = [
    { id: "granite-speech-5", label: "Granite Speech 5", engine: "granite" as const, size_mb: 948 },
    { id: "small.en-q5_1", label: "Whisper Small", engine: "whisper" as const, size_mb: 181 },
];
beforeEach(() => {
    backend.reset();
    backend.handlers.set("get_audio_source_mode", () => "mic");
    backend.handlers.set("get_auto_record_meetings", () => false);
    backend.handlers.set("get_speaker_match_threshold", () => 0.6);
    backend.handlers.set("get_meeting_continue_minutes", () => 10);
    backend.handlers.set("get_meeting_detection_status", () => ({ is_watching: true, active_meetings_count: 0 }));
});
afterEach(() => cleanup());

const meetingsTab = () => render(<MeetingsTab speakerModelDownloaded diarizationModelDownloaded onOpenModels={() => {}} speechModels={models} activeModelId="tiny.en-q5_1" />);
const loaded = () => waitFor(() => expect(backend.called("get_meeting_detection_status").length).toBe(1));

test("a chosen meeting model that was deleted falls back to Automatic and the recommended model", async () => {
    backend.handlers.set("get_meeting_transcription_model", () => "large-v3-turbo");
    meetingsTab(); await loaded();
    expect(screen.getByText("Automatic")).toBeTruthy();
    expect((screen.getByTestId("meeting-model-custom-toggle") as HTMLInputElement).checked).toBe(false);
    // Automatic picks Granite over a tiny dictation model.
    expect(screen.getByTestId("settings-meeting-model-auto").textContent).toBe("Granite Speech 5");
    expect(screen.queryByTestId("settings-meeting-model-select")).toBeNull();
});

test("a chosen meeting model that is still downloaded stays chosen and can be changed", async () => {
    backend.handlers.set("get_meeting_transcription_model", () => "small.en-q5_1");
    meetingsTab(); await loaded();
    await waitFor(() => expect(screen.getByText("Your choice")).toBeTruthy());
    const select = screen.getByTestId("settings-meeting-model-select") as HTMLSelectElement;
    expect(select.value).toBe("small.en-q5_1");
    expect([...select.options].map((o) => o.textContent)).toEqual(["Granite Speech 5 (recommended)", "Whisper Small"]);
    fireEvent.change(select, { target: { value: "granite-speech-5" } });
    await waitFor(() => expect(backend.settings.meeting_transcription_model).toBe("granite-speech-5"));
    expect(backend.called("set_meeting_transcription_model").at(-1)?.args).toEqual({ modelId: "granite-speech-5" });
});

test("with no speech model downloaded the meeting model can't be chosen", async () => {
    render(<MeetingsTab speakerModelDownloaded diarizationModelDownloaded onOpenModels={() => {}} speechModels={[]} activeModelId={null} />);
    await loaded();
    expect((screen.getByTestId("meeting-model-custom-toggle") as HTMLInputElement).disabled).toBe(true);
    expect(screen.getByText(/Download a speech model first/)).toBeTruthy();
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
