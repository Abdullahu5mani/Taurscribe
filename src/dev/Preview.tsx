/**
 * Dev-only design preview (http://localhost:1420/#preview/<view>), for checking
 * UI in a normal browser without the Tauri backend. Views: settings, overlay,
 * wizard, and app (the whole app on example data, see demoBackend.ts). A tiny stand-in for the Tauri IPC answers the calls these screens
 * make with plausible data, so they render.
 */
import { lazy, Suspense, useState } from "react";
// The colour, radius and stacking tokens every component stylesheet uses.
import "../App.css";
import "../components/TitleBar.css";
import { SettingsModal, type Tab } from "../components/SettingsModal";
import { SetupWizard } from "../components/SetupWizard";
import { MODELS } from "../components/settings/types";
import { DEMO_DEVICES, DEMO_SPEEDS } from "./deviceFixtures";
// Last, as in App.tsx: the paper-and-ink layer sits over every component style.
import "../identity.css";
// The motion tokens (--motion-in, …) component sheets use, and Reduce Motion.
import "../motion.css";

function settingsTab(segment: string): Tab {
  switch (segment) {
    case "models": case "storage": case "sync": case "recording":
    case "meetings": case "grammar": case "text": case "app": case "about":
      return segment;
    default:
      return "app";
  }
}

const FAKE: Record<string, unknown> = {
  benchmark_compute_devices: { ok: true, data: DEMO_SPEEDS },
  // Our M-series numbers, for the model test's results.
  benchmark_speech_models: { ok: true, error: null, data: [
    { model_id: "cohere-transcribe-2.0-nano", engine: "cohere2", backend: "MTL0", load_ms: 1516, dictation_ms: 102, realtime_factor: 83, wer: 0, error: null },
    { model_id: "whisper-large-v3-turbo", engine: "whisper", backend: "Metal", load_ms: 2100, dictation_ms: 480, realtime_factor: 21, wer: 0.05, error: null },
  ] },
  get_meeting_detection_status: { is_watching: true, supported: true, active_meetings: [] },
  get_audio_source_mode: "mic",
  get_auto_record_meetings: false,
  get_speaker_match_threshold: 0.6,
  get_meeting_continue_minutes: 10,
  get_mcp_setup: { command: "/Applications/Taurscribe.app/Contents/MacOS/taurscribe", args: ["mcp"] },
  get_hardware_diagnostics: {
    platform: "windows", platform_label: "Windows", os_detail: "Windows 11 Pro 24H2", arch: "x86_64", is_apple_silicon: false,
    cpu_name: "AMD Ryzen 7 7800X3D", cpu_cores: 16, ram_total_gb: 32, ram_used_gb: 11.2,
    gpu_name: "AMD Radeon RX 7800 XT", gpu_cores: null, metal_version: null, vram_gb: 16,
    neural_accelerator: "None", ane_available: false, cuda_available: false, directml_available: true, vulkan_available: true,
    sim_dsp: "AVX2 / FMA", audio_driver: "WASAPI",
    whisper_framework: "whisper.cpp · Vulkan GPU", whisper_coreml_models: [],
    granite_framework: "transcribe.cpp · Vulkan GPU", grammar_framework: "llama.cpp · Vulkan GPU",
    active_engine: "whisper", active_model_id: "base.en-q5_1", active_backend: "Vulkan",
  },
  get_gpu_report: { primary: { name: "AMD Radeon RX 7800 XT", vendor: "amd" }, build_flavor: "vulkan", build_label: "Vulkan (Intel and other GPUs)", recommended_flavor: "amd", recommended_label: "AMD (ROCm)", better_build_available: true, preferred_device: "auto", compute_devices: DEMO_DEVICES },
  cli_install_status: { installed: false, location: "/usr/local/bin/taurscribe", note: null },
  get_hotkey: { keys: ["ControlLeft", "AltLeft"], mode: "hold" },
  list_input_devices: ["MacBook Pro Microphone", "AirPods Pro"],
  get_platform: "macos",
  get_align_status: { supported: true, enabled: true, downloaded: true, model_bytes: 100_000 },
  is_apple_silicon: true,
  get_system_info: { cpu_name: "Apple M4", cpu_cores: 10, ram_total_gb: 16, gpu_name: "Apple M4", cuda_available: false, vram_gb: null, backend_hint: "Metal" },
  get_storage_locations: [
    { area: "models", path: "/Volumes/ExternalSSD/TaurscribeData/models", default_path: "/Users/me/Library/Application Support/Taurscribe/models", is_custom: true, is_other_drive: true, is_removable: true, available: true, used_bytes: 7.1e9, free_bytes: 412e9, drive_name: "ExternalSSD" },
    { area: "recordings", path: "/Users/me/Library/Application Support/Taurscribe/meetings", default_path: "/Users/me/Library/Application Support/Taurscribe/meetings", is_custom: false, is_other_drive: false, is_removable: false, available: true, used_bytes: 184e6, free_bytes: 96e9, drive_name: "Macintosh HD" },
  ],
  measure_storage_speed: { path: "", write_mb_s: 742, read_mb_s: 868 },
  get_storage_breakdown: { app_bytes: 221e6, models_bytes: 7.1e9, recordings_bytes: 184e6, data_bytes: 46e6 },
  get_download_status: [
    { id: "granite-speech-5", downloaded: true, verified: true, size_on_disk: 948e6 },
    { id: "cohere-transcribe-2.0-nano", downloaded: true, verified: true, size_on_disk: 528e6 },
    { id: "whisper-large-v3-turbo", downloaded: true, verified: true, size_on_disk: 1.62e9 },
    { id: "speaker-campplus-en", downloaded: true, verified: true, size_on_disk: 28e6 },
    { id: "diarization-nemotron3", downloaded: true, verified: true, size_on_disk: 199e6 },
  ],
  "plugin:store|load": 1,
  "plugin:store|get": [null, false],
};

function installFakeTauri() {
  const w = window as unknown as { __TAURI_INTERNALS__?: unknown; __TAURI_EVENT_PLUGIN_INTERNALS__?: unknown };
  if (w.__TAURI_INTERNALS__) return;
  w.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
  w.__TAURI_INTERNALS__ = {
    invoke: async (cmd: string) => (cmd in FAKE ? FAKE[cmd] : null),
    transformCallback: () => 0,
    convertFileSrc: (p: string) => p,
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
  };
}


const OverlayGallery = lazy(() => import("./OverlayGallery"));
const SpeakerNamingPreview = lazy(() => import("../components/SpeakerNamingDialog").then(({ SpeakerNamingDialog }) => ({
  default: () => <SpeakerNamingDialog meetingId={1} audioUrl={null} knownNames={["Priya", "Sam"]}
    speakers={[{ speaker_id: "s2", name: "Speaker 2" }, { speaker_id: "s3", name: "Speaker 3" }]}
    turns={[
      { speaker_id: "s2", speaker_name: "Speaker 2", start_ms: 5000, end_ms: 9500, text: "Let's ship the beta on Friday, right after the design review." },
      { speaker_id: "s2", speaker_name: "Speaker 2", start_ms: 20000, end_ms: 23000, text: "Sounds good to me." },
      { speaker_id: "s3", speaker_name: "Speaker 3", start_ms: 30000, end_ms: 34000, text: "I can take the docs." },
    ]}
    onRename={async () => {}} onBackground={async () => {}} onClose={() => {}} />,
})));
const OverlaySequence = lazy(() => import("./OverlayGallery").then((m) => ({ default: m.OverlaySequence })));
const DemoApp = lazy(() => import("./demoBackend").then(({ installDemoBackend }) => {
  installDemoBackend();
  return import("../App");
}));

export function Preview({ view }: { view: string }) {
  const [open, setOpen] = useState(true);
  const [asrBackend, setAsrBackend] = useState<"gpu" | "cpu">("gpu");
  const [computeDevice, setComputeDevice] = useState("auto");
  const [activeSpeechModelId, setActiveSpeechModelId] = useState("granite-speech-5");
  if (view.split("?")[0] === "app") return <Suspense fallback={null}><DemoApp /></Suspense>;
  installFakeTauri();
  const noop = () => {};
  if (view === "overlay/sequence") return <Suspense fallback={null}><OverlaySequence /></Suspense>;
  if (view === "overlay") return <Suspense fallback={null}><OverlayGallery /></Suspense>;
  if (view === "speaker-naming") return <Suspense fallback={null}><SpeakerNamingPreview /></Suspense>;
  if (view === "wizard") {
    return (
      <SetupWizard
        onComplete={noop}
        handleDownload={noop}
        handleCancelDownload={noop}
        downloadProgress={{}}
        settingsModels={MODELS}
        enableDenoise={true}
        setEnableDenoise={noop}
        enableOverlay={true}
        setEnableOverlay={noop}
        muteBackgroundAudio={false}
        setMuteBackgroundAudio={noop}
      />
    );
  }
  const tab = settingsTab(view.split("/")[1] || "app");
  return (
    <div style={{ height: "100vh", background: "#000" }}>
      <button type="button" id="preview-open-settings-btn" data-testid="preview-open-settings-btn" style={{ margin: 20 }} onClick={() => setOpen(true)}>Open settings</button>
      <SettingsModal
        isOpen={open}
        onClose={() => setOpen(false)}
        initialTab={tab}
        enableGrammarLM={true} setEnableGrammarLM={noop} llmStatus="Loaded"
        enableDenoise={true} setEnableDenoise={noop}
        muteBackgroundAudio={false} setMuteBackgroundAudio={noop}
        enableOverlay={true} setEnableOverlay={noop}
        llmBackend="gpu" setLlmBackend={noop}
        asrBackend={asrBackend} computeDevice={computeDevice}
        onSelectComputeDevice={async (backend, device) => { setAsrBackend(backend); if (device) setComputeDevice(device); }}
        transcriptionStyle="Casual" setTranscriptionStyle={noop}
        soundVolume={0.6} soundMuted={false} setSoundVolume={noop} setSoundMuted={noop}
        dictionary={[]} addDictEntry={noop} updateDictEntry={noop} removeDictEntry={noop}
        snippets={[]} addSnippet={noop} updateSnippet={noop} removeSnippet={noop}
        settingsModels={MODELS.map((m, i) => ({ ...m, downloaded: i % 3 === 0 }))}
        downloadProgress={{}}
        onDownload={noop} onDelete={async () => {}} onCancelDownload={noop}
        activeSpeechModelId={activeSpeechModelId} onUseSpeechModel={setActiveSpeechModelId}
        closeBehavior="tray" setCloseBehavior={noop}
      />
    </div>
  );
}
