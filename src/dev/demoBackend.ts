/**
 * Dev-only stand-in for the Tauri backend, used by #preview/app to render the
 * whole app in a normal browser with example data (README screenshots and
 * GIFs). Nothing here ships: it is only imported from src/dev/Preview.tsx.
 *
 * The data is made up. The backend keeps a little state so the demo behaves:
 * starting a recording streams audio levels, stopping it returns a transcript
 * and the feed picks it up from history.
 */

// Served by the Vite dev server from the project folder (the preview is dev-only).
const playbackSample = "/scripts/harness/audio/meeting_1_dual_channel.wav";
import { DEMO_DEVICES, DEMO_SPEEDS } from "./deviceFixtures";
import type { RecordingSource } from "../utils/meetingImport";
import type { FileHistoryRecord } from "../types/fileHistory";

type Callback = (msg: { event: string; id: number; payload: unknown }) => void;

// Set localStorage "taurscribe-demo-platform" to "windows" to preview the
// Windows layout (GPU pickers, CUDA backend) on any machine.
const DEMO_WINDOWS = (() => {
    try { return localStorage.getItem("taurscribe-demo-platform") === "windows"; } catch { return false; }
})();

// "#preview/app?errors" makes meeting calls fail (long, real-looking messages)
// so error layouts can be checked; "#preview/app?nomodel" has no speech model.
const demoFlag = (flag: string) => {
    try { return new URLSearchParams(window.location.hash.split("?")[1] ?? "").has(flag); } catch { return false; }
};
export const DEMO_ERRORS = demoFlag("errors");
const DEMO_NO_MODEL = demoFlag("nomodel");
// "#preview/app?call" has a Discord call going on, to record from the Meetings tab.
const DEMO_CALL = demoFlag("call");
// "…?call&wait": that call is recording but nobody else has talked yet.
const DEMO_WAIT = demoFlag("wait");
// "…?call&catchup": live transcription starts paused; Transcribe now catches up
// on 40 lines from the start while new lines keep arriving at the end.
const DEMO_CATCHUP = demoFlag("catchup");
let demoCatchUpTimer: ReturnType<typeof setInterval> | null = null;
const demoLive = (paused: boolean, done: number | null) => ({ active: true, paused, position_ms: Date.now() - recStart, catch_up_done_ms: done, catch_up_total_ms: done == null ? null : 240_000, pieces: [] });
function startDemoCatchUp() {
    if (demoCatchUpTimer) clearInterval(demoCatchUpTimer);
    let i = 0;
    demoCatchUpTimer = setInterval(() => {
        if (i < 40) {
            emitDemo("meeting-live-piece", { start_ms: i * 6000, end_ms: i * 6000 + 4000, text: `Earlier line ${i + 1}: something that was said before you pressed Transcribe now, long enough to wrap onto a second line in a narrow pane.`, catch_up: true });
            emitDemo("meeting-live-status", demoLive(false, i * 6000));
        } else if (i === 40) {
            emitDemo("meeting-live-status", demoLive(false, null));
        }
        if (i % 4 === 0) emitDemo("meeting-live-piece", { start_ms: 300_000 + i * 1500, end_ms: 301_000 + i * 1500, text: `Live line at ${i}`, catch_up: false });
        i++;
        if (i > 80 && demoCatchUpTimer) { clearInterval(demoCatchUpTimer); demoCatchUpTimer = null; }
    }, 350);
}
const DEMO_CALL_INFO = { pid: 4242, app_name: "Discord", title: "General | Demo server", url: "", platform: "discord", confidence: 90, should_record: true, is_using_mic: true, is_playing_audio: true };
const MISSING_MODEL = "Model not found: 'ggml-tiny.en-q5_1.bin'. Please download the Base model from Settings > Download Manager.";
const LONG_PATH = "/Users/me/Library/Application Support/Taurscribe/meetings/audio/meeting_import_2026-11-08_22-41-07_combined_recording_with_a_very_long_name.wav";
const DEMO_FAILURES: Record<string, string> = {
    generate_meeting_action_items: "NuExtract stopped unexpectedly: the model ran out of memory while reading this 2 h 14 min transcript (context 32768 tokens). Close other apps or try a shorter meeting.",
    update_meeting_title: "database is locked: another Taurscribe process is writing to transcript_history.db",
    set_meeting_tags: "Could not save tags: database is locked",
    add_meeting_bookmark: "Could not add the bookmark: database is locked",
    list_meeting_bookmarks: "Could not load bookmarks: no such table: meeting_bookmarks",
    rename_speaker: "Could not rename the speaker: the voiceprint store is busy relabelling 48 other meetings",
    suggest_meeting_title: "FlowScribe V3 is not loaded",
    summarize_meeting: "FlowScribe V3 is not loaded",
    export_meeting_excerpt: `Failed to write ${LONG_PATH}: Permission denied (os error 13)`,
    reseparate_meeting_speakers: `Meeting recording is missing; existing transcript is unchanged (${LONG_PATH})`,
    reprocess_meeting: `Meeting recording is missing; existing transcript is unchanged (${LONG_PATH})`,
};

const HOUR = 3600_000;
const now = Date.now();
const at = (msAgo: number) => new Date(now - msAgo).toISOString();

let nextId = 100;
const bookmarks: {id:string;meetingId:number;at_ms:number;label:string}[]=[];
let demoImportStatus: Record<string, unknown> | null = null;
let demoFilesPaused = false;
let demoMeetingModel: string | null = null;
const demoFileCancels = new Set<string>();
let cancelDemoImport: (() => void) | null = null;
const history: (FileHistoryRecord & {original_transcript?:string;cleaned_transcript?:string;profile_name?:string;job_id?:string|null;origin_device?:string|null})[] = [
    { text: "Can you move the design review to Thursday at 3? Friday is packed with the launch prep.", engine: "granite", model: "granite-speech-5-nc", ago: 0.2 * HOUR, dur: 5200, proc: 410, llm: true },
    { text: "Remind me to send Priya the updated pricing sheet before the call tomorrow.", engine: "granite", model: "granite-speech-5-nc", ago: 1.1 * HOUR, dur: 3900, proc: 380, llm: true },
    { text: "The onboarding flow should skip the hardware step when the machine has already been checked. Let's cache that result and only rerun it if the user changes GPUs.", engine: "qwen3", model: "qwen3-asr-0.6b", ago: 2.4 * HOUR, dur: 9800, proc: 920, llm: true },
    { text: "Hey team, quick update: the Windows build is green again. I'll cut a release candidate after lunch.", engine: "granite", model: "granite-speech-5-nc", ago: 5 * HOUR, dur: 6100, proc: 450, llm: true },
    { text: "git checkout -b fix/overlay-position", engine: "whisper", model: "whisper-base-en-q5_1", ago: 26 * HOUR, dur: 2600, proc: 310, llm: false },
    { text: "Grocery list: oat milk, two avocados, coffee beans, and something for dinner on Saturday.", engine: "granite", model: "granite-speech-5-nc", ago: 30 * HOUR, dur: 5600, proc: 400, llm: true },
].map((h, i) => ({
    id: 90 - i,
    created_at: at(h.ago),
    transcript: h.text,
    original_transcript: i===0 ? "can you move the design review to Thursday at 3 and bring the budget notes Friday is packed with launch prep" : h.text,
    cleaned_transcript: h.llm ? h.text : undefined,
    profile_name: i===0 ? "Work chat" : undefined,
    engine: h.engine,
    duration_ms: h.dur,
    grammar_llm_used: h.llm,
    processing_time_ms: h.proc,
    model_id: h.model,
    audio_source: "microphone",
    kind: "dictation",
    source_path: null,
    import_method: null,
    // With the sync folder on, two of these came from the other computers.
    origin_device: i === 1 ? "d-win" : i === 3 ? "d-mini" : null,
}));
history.push(
    { id: 84, created_at: at(2 * HOUR), transcript: "We agreed to review the draft on Thursday.\nThe updated schedule will be shared tomorrow.", engine: "granite", model_id: "granite-speech-5-nc", audio_source: "Product notes.m4a", source_path: "/Users/me/Documents/Project notes/Product notes.m4a", import_method: "drop", duration_ms: 84000, processing_time_ms: 4200, grammar_llm_used: false, kind: "file" },
    { id: 83, created_at: at(24 * HOUR), transcript: "Remember to send the revised proposal before Friday.", engine: "whisper", model_id: "small.en-q5_1", audio_source: "Voice memo.wav", source_path: "/Users/me/Downloads/Voice memo.wav", import_method: "picker", duration_ms: 12000, processing_time_ms: 1300, grammar_llm_used: false, kind: "file" },
    { id: 82, created_at: at(48 * HOUR), transcript: "A transcript saved before source tracking was added.", engine: "qwen3", model_id: "qwen3-asr-0.6b", audio_source: "Older recording.mp3", source_path: null, import_method: null, duration_ms: 9000, processing_time_ms: 1100, grammar_llm_used: false, kind: "file" },
);

const turn = (speaker_id: string, speaker_name: string, start: number, end: number, channel: number, text: string) =>
    ({ speaker_id, speaker_name, start_ms: start * 1000, end_ms: end * 1000, channel, text, snippet_path: null, candidate_snippets: [], current_snippet_idx: 0 });

const meetings = [
    {
        id: 15, session_id: "demo-playback", title: "Audio playback check (sample)", platform: "in_person", app_name: "Taurscribe",
        url: "", created_at: at(4 * HOUR), duration_ms: 41629, category: "work",
        summary: ["Local sample audio for checking playback, seeking, bookmarks and the docked player."],
        action_items: [],
        turns: [turn("you", "You", 0, 41.629, 0, "Sample recording for playback verification. This placeholder is not a transcription of the sample.")],
    },
    {
        id: 12, session_id: "demo-12", title: "Weekly product sync", platform: "meet", app_name: "Google Chrome",
        url: "https://meet.google.com/abc-defg-hij", created_at: at(3 * HOUR), duration_ms: 31 * 60_000, category: "work",
        summary: [
            "Launch moves to October 14 so the Windows installer can ship with it.",
            "Meeting detection works in Meet, Zoom and Teams; Webex still needs testing.",
            "Speaker names carry over between meetings once someone is named once.",
        ],
        action_items: [
            { id: "a1", task: "Test meeting detection in the Webex desktop app", assignee: "Marcus", status: "todo" },
            { id: "a2", task: "Write release notes for 0.3", assignee: "You", status: "done" },
            { id: "a3", task: "Send the beta build to the design group", assignee: "Priya", status: "todo" },
        ],
        turns: [
            turn("you", "You", 4, 19, 0, "Okay, let's start with the launch date. I think we should push to the fourteenth so Windows ships together with macOS."),
            turn("spk_priya", "Priya", 20, 33, 1, "Agreed. The installer is almost there, it just needs the signing step, and I'd rather not ship Mac alone."),
            turn("background", "Background noise", 33, 34, 1, "Can someone grab the conference room for two o'clock?"),
            turn("spk_marcus", "Marcus", 34, 51, 1, "Detection is solid in Meet, Zoom and Teams. I haven't tried Webex yet, so I'll take that this week."),
            turn("you", "You", 52, 63, 0, "Great. And the speaker names, once you name someone, they stick for the next call?"),
            turn("spk_priya", "Priya", 64, 78, 1, "Yes, it matches on the voiceprint. I named Marcus once on Monday and he was recognized in every call since."),
        ],
    },
    {
        id: 11, session_id: "demo-11", title: "Pricing review", platform: "zoom", app_name: "zoom.us",
        url: "", created_at: at(27 * HOUR), duration_ms: 18 * 60_000, category: "work",
        summary: ["Keep the app free and open source.", "Offer paid support for teams later."],
        action_items: [{ id: "b1", task: "Draft the support plan", assignee: "Dana", status: "todo" }],
        turns: [
            turn("spk_dana", "Dana", 2, 14, 1, "I don't think we should charge for the app itself. The whole point is that it runs on your own machine."),
            turn("you", "You", 15, 24, 0, "Same. If anything, teams would pay for setup help and priority fixes."),
        ],
    },
    {
        id: 10, session_id: "demo-10", title: "Standup", platform: "teams", app_name: "Microsoft Teams",
        url: "", created_at: at(50 * HOUR), duration_ms: 9 * 60_000, category: "work",
        summary: ["Overlay bug on external monitors is fixed.", "Qwen3 model download is faster with the new mirror."],
        action_items: [],
        turns: [turn("spk_marcus", "Marcus", 1, 9, 1, "The overlay was showing up on the wrong screen with two monitors. That's fixed now.")],
    },
    {
        id: 9, session_id: "demo-9", title: "Interview: Sam Okafor", platform: "slack", app_name: "Slack",
        url: "", created_at: at(75 * HOUR), duration_ms: 42 * 60_000, category: "interview",
        summary: ["Sam dictates most of their writing and wants it to work offline on flights."],
        action_items: [{ id: "c1", task: "Send Sam the beta link", assignee: "You", status: "done" }],
        turns: [turn("spk_sam", "Sam", 3, 16, 1, "Most of my writing is dictated now, but nothing I use works on a plane.")],
    },
];

const vault = [
    { id: "spk_priya", name: "Priya", created_at: at(200 * HOUR), sample_count: 6, meeting_count: 5, last_seen: at(3 * HOUR), snippet_path: null },
    { id: "spk_marcus", name: "Marcus", created_at: at(180 * HOUR), sample_count: 4, meeting_count: 4, last_seen: at(3 * HOUR), snippet_path: null },
    { id: "spk_dana", name: "Dana", created_at: at(90 * HOUR), sample_count: 2, meeting_count: 1, last_seen: at(27 * HOUR), snippet_path: null },
    { id: "spk_sam", name: "Sam", created_at: at(75 * HOUR), sample_count: 1, meeting_count: 1, last_seen: at(75 * HOUR), snippet_path: null },
];

const settings: Record<string, unknown> = {
    setup_complete: true,
    active_engine: "granite",
    granite_model: "granite-speech-5-nc",
    enable_grammar_lm: true,
    enable_overlay: true,
    transcription_style: "Clean",
};
let demoSpeechLoaded = !DEMO_NO_MODEL;

const INSTALLED = new Set([
    ...(DEMO_NO_MODEL ? [] : ["granite-speech-5-nc", "qwen3-asr-0.6b", "parakeet-tdt-0.6b-v3", "whisper-base-en-q5_1", "whisper-small-en-q5_1"]),
    "flowscribe-qwen3.5-0.8b-v3", "nuextract3-4b-q4", "speaker-campplus-en", "diarization-nemotron3", "whisper-base-en-coreml",
]);

// ── Events ──────────────────────────────────────────────────────────────────
const callbacks = new Map<number, Callback>();
const listeners = new Map<string, Set<number>>();
let demoVoice = { enrolled: false, speech_seconds: null as number | null, created_at: null as string | null, speaker_model_installed: true, pending: false };
let demoVoiceStop = false;
let cbSeq = 1;

export function emitDemo(event: string, payload: unknown) {
    for (const id of listeners.get(event) ?? []) callbacks.get(id)?.({ event, id, payload });
}

// ── Recording simulation ────────────────────────────────────────────────────
export const DEMO_DICTATION = "Let's ship the beta on Friday. I'll write the release notes tonight and send them to Priya first.";
let levelTimer: ReturnType<typeof setInterval> | null = null;
let recStart = 0;
let demoRecordingSource = "mic";

function startLevels() {
    recStart = Date.now();
    let t = 0;
    levelTimer = setInterval(() => {
        t += 1;
        // Speech-like envelope: syllable bursts with short pauses.
        const burst = Math.abs(Math.sin(t * 0.55)) * (0.5 + 0.5 * Math.abs(Math.sin(t * 0.13)));
        emitDemo("audio-level", t % 50 > 34 || burst < 0.2 ? 0 : Math.min(1, burst * 0.8));
    }, 50);
}

function stopLevels() {
    if (levelTimer) clearInterval(levelTimer);
    levelTimer = null;
    emitDemo("audio-level", 0);
}

const ok = <T,>(data: T) => ({ ok: true, data, error: null });

function handle(cmd: string, args: Record<string, unknown> = {}): unknown {
    switch (cmd) {
        // Tauri plugins
        case "plugin:event|listen": {
            const ev = String(args.event);
            if (!listeners.has(ev)) listeners.set(ev, new Set());
            listeners.get(ev)!.add(args.handler as number);
            return args.handler;
        }
        case "plugin:event|unlisten": return null;
        case "plugin:store|load": return 1;
        case "plugin:store|get": {
            const k = String(args.key);
            return [settings[k] ?? null, k in settings];
        }
        case "plugin:store|set": settings[String(args.key)] = args.value; return null;
        case "plugin:store|entries": return Object.entries(settings);
        case "plugin:autostart|is_enabled": return false;
        case "plugin:window|is_maximized": return false;
        case "plugin:window|is_fullscreen": return false;

        // System
        case "get_backend_info": return DEMO_WINDOWS ? "CUDA0" : "Metal (Apple M4)";
        case "get_platform": return DEMO_WINDOWS ? "windows" : "macos";
        case "is_apple_silicon": return !DEMO_WINDOWS;
        case "get_system_info": return { cpu_name: "Apple M4", cpu_cores: 10, ram_total_gb: 16, gpu_name: "Apple M4", cuda_available: false, vram_gb: null, backend_hint: "Metal" };
        case "check_microphone_permission": return "granted";
        case "check_meeting_permissions": return { microphone: "granted", system_audio: "granted" };
        case "request_system_audio_permission": return "granted";
        case "check_accessibility_permission":
        case "check_input_monitoring_permission": return true;
        case "list_input_devices": return ["MacBook Air Microphone", "AirPods Pro"];
        case "get_active_input_device": return "MacBook Air Microphone";
        case "get_hotkey": return { keys: ["ControlLeft", "MetaLeft"], mode: "hold" };

        // Models
        case "get_download_status":
            return (args.modelIds as string[]).map((id) => ({ id, downloaded: INSTALLED.has(id), verified: INSTALLED.has(id), size_on_disk: 0 }));
        case "list_models": if (DEMO_NO_MODEL) return []; return [
            { id: "base.en-q5_1", display_name: "Base English (Q5_1)", file_name: "ggml-base.en-q5_1.bin", size_mb: 57, has_coreml: true },
            { id: "small.en-q5_1", display_name: "Small English (Q5_1)", file_name: "ggml-small.en-q5_1.bin", size_mb: 181, has_coreml: false },
        ];
        case "list_granite_models": if (DEMO_NO_MODEL) return []; return [{ id: "granite-speech-5-nc", display_name: "Granite Speech 5", model_type: "gguf", size_mb: 948 }];
        case "list_qwen3_models": if (DEMO_NO_MODEL) return []; return [{ id: "qwen3-asr-0.6b", display_name: "Qwen3-ASR 0.6B", size_mb: 1600 }];
        case "list_parakeet_models": if (DEMO_NO_MODEL) return []; return [{ id: "parakeet-tdt-0.6b-v3", display_name: "Parakeet TDT 0.6B v3", size_mb: 740 }];
        case "get_engine_selection_state":
            return { active_engine: "granite", selected_model_id: "granite-speech-5-nc", loaded_engine: demoSpeechLoaded ? "granite" : null, loaded_model_id: demoSpeechLoaded ? "granite-speech-5-nc" : null, backend: "Metal", engine_loading: false, can_unload_asr: !levelTimer, asr_models_loaded: demoSpeechLoaded };
        case "get_granite_status": return { loaded: demoSpeechLoaded, model_id: "granite-speech-5-nc", model_type: "gguf", backend: "Metal" };
        case "get_qwen3_status": return { loaded: false, model_id: null };
        case "get_parakeet_status": return { loaded: false, model_id: null };
        case "get_current_model": return null;
        case "get_auto_unload_status": return { timeout_seconds: 1800, remaining_seconds: 1500, is_loaded: true, last_activity_epoch: Math.floor(now / 1000) };
        case "check_grammar_llm_available": return true;
        case "get_meeting_action_model_status": return {downloaded:true, model_id:"nuextract3-4b-q4", download_url:"https://huggingface.co/numind/NuExtract3-GGUF"};
        case "cancel_meeting_action_generation": return;
        case "generate_meeting_action_items": {
            const meeting = meetings.find(m => m.id === Number(args?.meetingId));
            const turn = meeting?.turns?.find(t => t.text.includes("take that this week"));
            return {items:turn ? [{id:"nu_demo_draft",task:"Check meeting detection in Webex this week",assignee:turn.speaker_name,status:"todo",evidence:{model:"nuextract3-4b-q4",turn_id:1,start_ms:turn.start_ms,quote:turn.text,deadline:null,kind:"requested",needs_review:true}}] : [], discarded:0,passages:1};
        }
        case "save_meeting_action_items": {
            const meeting = meetings.find(m => m.id === Number(args?.meetingId));
            if (meeting) meeting.action_items = args?.actionItems as typeof meeting.action_items;
            return;
        }
        case "init_llm": return "FlowScribe V3 (beta) ready";
        case "init_granite":
        case "init_qwen3":
        case "init_parakeet":
        case "switch_model": demoSpeechLoaded = true; return ok("Granite Speech 5 loaded");
        case "unload_current_model": demoSpeechLoaded = false; return ok(null);
        case "type_text": return ok(null);

        // Recording
        case "start_recording": demoRecordingSource = String(args.audioSource ?? "mic"); startLevels(); return ok("/tmp/demo.wav");
        case "stop_recording": {
            stopLevels();
            const id = nextId++;
            if (demoRecordingSource !== "mic") {
                meetings.unshift({ id, session_id: `demo-${id}`, title: "New meeting", platform: "in_person", app_name: "Taurscribe", url: "", created_at: new Date().toISOString(), duration_ms: Date.now() - recStart, category: "work", summary: [], action_items: [], turns: [turn("you", "You", 0, (Date.now() - recStart) / 1000, 0, DEMO_DICTATION)] });
                return ok({ transcript: DEMO_DICTATION, kind: "meeting", meeting_id: id, duration_ms: Date.now() - recStart, too_short: false, warnings: [], recording_path: null, history: { status: "skipped" } });
            }
            history.unshift({
                id, created_at: new Date().toISOString(), transcript: DEMO_DICTATION,
                engine: "granite", duration_ms: Date.now() - recStart, grammar_llm_used: false, processing_time_ms: 390,
                model_id: "granite-speech-5-nc", audio_source: "microphone", kind: "dictation", source_path: null, import_method: null,
            });
            return ok({
                transcript: DEMO_DICTATION, kind: "dictation", meeting_id: null,
                duration_ms: Date.now() - recStart, too_short: false, warnings: [], recording_path: null, history: { status: "saved", id },
            });
        }
        case "update_transcript_history": {
            const row = history.find(r => r.id === args.id);
            if (row) row.transcript = String(args.transcript ?? row.transcript);
            return null;
        }
        case "cancel_recording": stopLevels(); return ok(null);
        case "correct_text": return args.text;
        case "save_transcript_history": {
            const source = args.audioSource == null ? null : String(args.audioSource);
            history.unshift({
                id: nextId++, created_at: String(args.completedAt ?? new Date().toISOString()), transcript: String(args.transcript ?? DEMO_DICTATION),
                engine: String(args.engine ?? "granite"), duration_ms: args.durationMs == null ? null : Number(args.durationMs),
                grammar_llm_used: Boolean(args.grammarLlmUsed), processing_time_ms: args.processingTimeMs == null ? null : Number(args.processingTimeMs),
                model_id: args.modelId == null ? null : String(args.modelId), audio_source: source,
                kind: args.sourcePath != null || (source != null && source !== "microphone") ? "file" : "dictation",
                source_path: args.sourcePath == null ? null : String(args.sourcePath),
                import_method: args.importMethod == null ? null : String(args.importMethod),
                job_id: args.jobId == null ? null : String(args.jobId),
            });
            return ok(null);
        }
        case "get_transcript_history": {
            const row=history.find(h=>h.id===args.id);if(!row)throw new Error("Transcript not found");return {...row};
        }
        case "revise_transcript_history": {
            const row=history.find(h=>h.id===args.id);if(!row)throw new Error("Transcript not found");
            row.transcript=String(args.revision==="original" ? row.original_transcript : args.revision==="cleaned" ? row.cleaned_transcript : args.text);return row.transcript;
        }
        case "rename_file_transcript": {
            const row = history.find(h => args.id != null ? h.id === args.id : h.job_id === args.jobId);
            if (!row || row.kind !== "file") throw new Error("File transcript not found");
            row.display_name = String(args.title).trim();
            return null;
        }
        case "search_library": {
            const q=args.query as {text:string;kind:string;speaker?:string;from?:string;to?:string};
            const rows=[...history.map(h=>({id:h.id,kind:h.kind,title:h.display_name||h.source_path||"Dictation",text:h.transcript,created_at:h.created_at,speaker:null as string|null,start_ms:null as number|null,end_ms:null as number|null})),
                ...meetings.flatMap(m=>m.turns.map(t=>({id:m.id,kind:"meeting",title:m.title,text:t.text,created_at:m.created_at,speaker:t.speaker_name,start_ms:t.start_ms,end_ms:t.end_ms})))];
            return rows.filter(h=>(!q.kind||q.kind==="all"||q.kind===h.kind)&&(!q.speaker||h.speaker?.toLowerCase().includes(q.speaker.toLowerCase()))&&(h.text+" "+h.title).toLowerCase().includes(q.text.toLowerCase())&&(!q.from||h.created_at.slice(0,10)>=q.from)&&(!q.to||h.created_at.slice(0,10)<=q.to)).sort((a,b)=>Date.parse(b.created_at)-Date.parse(a.created_at)).slice(0,100);
        }
        case "list_meeting_bookmarks": return bookmarks.filter(b=>b.meetingId===args.meetingId).map(b=>({...b}));
        case "add_meeting_bookmark": { const b={id:String(nextId++),meetingId:Number(args.meetingId),at_ms:Number(args.atMs),label:String(args.label)};bookmarks.push(b);return b; }
        case "delete_meeting_bookmark": {const at=bookmarks.findIndex(b=>b.id===args.id);if(at>=0)bookmarks.splice(at,1);return null;}
        case "export_meeting_excerpt": return null;
        case "export_meeting_clip_audio": return null;
        case "get_meeting_sync": return { ...demoSync };
        case "sync_setup_status": return { ...demoSetup };
        case "sync_setup_enable": return (async () => {
            await new Promise(resolve => setTimeout(resolve, 900));
            demoSetup = { ...demoSetup, installed: true, running: true, folder_state: "idle", receiving: 0, folder_errors: [],
                paired: [
                    { id: "M".repeat(56), name: "Mac mini", platform: "macos", paired: true, connected: true, state: "up_to_date", need_items: 0, last_seen: new Date().toISOString() },
                    { id: "A".repeat(56), name: "Abdullah's Windows Desktop With A Long Name (RTX 5070)", platform: "windows", paired: true, connected: false, state: "unreachable", need_items: 0, last_seen: new Date(Date.now() - 3 * 3600_000).toISOString() },
                    { id: "O".repeat(56), name: "Old desktop", platform: "windows", paired: true, connected: false, state: "never", need_items: 0, last_seen: null },
                ],
                nearby: [{ id: "W".repeat(56), name: "Windows laptop", platform: "windows", paired: false, connected: false }],
                requests: [{ id: "M".repeat(56), name: "Mac mini", platform: "macos", paired: false, connected: false }] };
            demoSync = { ...demoSync, folder: "/Users/me/Taurscribe Sync" };
            // The Mac mini asks to pair a moment later, as the real watcher would say.
            setTimeout(() => emitDemo("sync-pair-requests", demoSetup.requests), 1500);
            return { ...demoSetup };
        })();
        case "sync_setup_pair": case "sync_setup_accept": {
            const peer = [...demoSetup.nearby, ...demoSetup.requests].find(p => p.id === args.id);
            demoSetup = { ...demoSetup, nearby: demoSetup.nearby.filter(p => p.id !== args.id), requests: demoSetup.requests.filter(p => p.id !== args.id),
                paired: peer ? [...demoSetup.paired, { ...peer, paired: true, connected: true, state: "waiting", need_items: 12, last_seen: new Date().toISOString() }] : demoSetup.paired };
            emitDemo("sync-pair-requests", demoSetup.requests);
            return { ...demoSetup };
        }
        // The Air comes back when asked; the old PC never answers.
        case "sync_setup_reconnect": return (async () => {
            await new Promise(resolve => setTimeout(resolve, 1500));
            const peer = demoSetup.paired.find(p => p.id === args.id);
            if (!peer || peer.name === "Old desktop") throw `Couldn't reach ${peer?.name ?? "that computer"}. Check that it's turned on, online, and has Taurscribe open.`;
            demoSetup = { ...demoSetup, paired: demoSetup.paired.map(p => p.id === args.id ? { ...p, connected: true, state: "sending", need_items: 4, last_seen: new Date().toISOString() } : p) };
            setTimeout(() => { demoSetup = { ...demoSetup, paired: demoSetup.paired.map(p => p.id === args.id ? { ...p, state: "up_to_date", need_items: 0 } : p) }; }, 5000);
            return { ...demoSetup };
        })();
        case "sync_setup_refresh": return (async () => {
            demoSetup = { ...demoSetup, folder_state: "scanning" };
            await new Promise(resolve => setTimeout(resolve, 1200));
            demoSetup = { ...demoSetup, folder_state: "idle" };
            return { ...demoSetup };
        })();
        case "sync_setup_ignore": demoSetup = { ...demoSetup, requests: demoSetup.requests.filter(p => p.id !== args.id) }; return { ...demoSetup };
        case "sync_setup_disable": demoSetup = { ...demoSetup, running: false }; return { ...demoSetup };
        case "request_meeting_wait_for_others": return null;
        case "copy_text_to_clipboard": return navigator.clipboard.writeText(String(args?.text ?? ""));
        case "get_meeting_waiting": return DEMO_WAIT && levelTimer !== null && demoRecordingSource !== "mic";
        case "set_meeting_live_paused": if (!args.paused) startDemoCatchUp(); return demoLive(!!args.paused, args.paused ? null : 0);
        case "get_meeting_live_transcript": {
            const active = DEMO_CALL && levelTimer !== null && demoRecordingSource !== "mic";
            if (DEMO_WAIT) return { active, paused: false, position_ms: 0, catch_up_done_ms: null, catch_up_total_ms: null, pieces: [] };
            if (DEMO_CATCHUP) return { active, paused: true, position_ms: active ? Date.now() - recStart : 0, catch_up_done_ms: null, catch_up_total_ms: null, pieces: [] };
            const lines = ["Okay, can everyone hear me?", "Yes, loud and clear.", "Great, let's start with the release.", "The build is green on both platforms.", "Then we ship it on Thursday.", "I'll write the notes tonight."];
            return { active, paused: false, position_ms: active ? Date.now() - recStart : 0, catch_up_done_ms: null, catch_up_total_ms: null,
                pieces: active ? lines.map((text, i) => ({ start_ms: i * 6000, end_ms: i * 6000 + 4000, text, catch_up: false })) : [] };
        }
        case "rename_sync_device": {
            demoSync = { ...demoSync, devices: demoSync.devices.map(d => d.id === args.id ? { ...d, name: String(args.name) } : d) };
            emitDemo("meeting-sync-status", { ...demoSync });
            return { ...demoSync };
        }
        case "backup_estimate": return { meetings: meetings.length, dictations: history.length, speakers: 4, audio_files: 212, audio_bytes: 470e6, data_bytes: 7.1e6 };
        case "backup_create": return (async () => {
            const total = 477e6;
            for (let done = 0; done <= total; done += total / 12) { emitDemo("backup-progress", { done, total }); await new Promise(r => setTimeout(r, 160)); }
            return { created_at: new Date().toISOString(), device_name: "Abdullah's MacBook Air", platform: "macos", app_version: "0.2.0", includes_audio: !!args.includeAudio,
                includes_voices: !!args.includeVoices, includes_settings: true, meetings: meetings.length, dictations: history.length, speakers: args.includeVoices ? 4 : 0, audio_files: 212, audio_bytes: args.includeAudio ? 470e6 : 0 };
        })();
        case "backup_inspect": return { created_at: "2026-11-20T21:14:00Z", device_name: "Mac mini", platform: "macos", app_version: "0.2.0", includes_audio: true, includes_voices: true,
            includes_settings: true, meetings: 96, dictations: 64, speakers: 3, audio_files: 190, audio_bytes: 431e6 };
        case "backup_restore": return (async () => {
            const total = 431e6;
            for (let done = 0; done <= total; done += total / 8) { emitDemo("backup-progress", { done, total }); await new Promise(r => setTimeout(r, 150)); }
            return args.mode === "replace"
                ? { meetings_added: 96, meetings_skipped: 0, dictations_added: 64, dictations_skipped: 0, speakers_added: 3, files_copied: 12, safety_backup: "/Users/me/Library/Application Support/Taurscribe/backups/Before restoring.taurscribe", restart: true, meeting_ids: [] }
                : { meetings_added: 3, meetings_skipped: 93, dictations_added: 5, dictations_skipped: 59, speakers_added: 0, files_copied: 12, safety_backup: null, restart: false, meeting_ids: [] };
        })();
        case "set_sync_device_color": {
            demoSync = { ...demoSync, devices: demoSync.devices.map(d => d.id === args.id ? { ...d, color: (args.color as string | null) ?? null } : d) };
            emitDemo("meeting-sync-status", { ...demoSync });
            return { ...demoSync };
        }
        case "set_meeting_sync": {
            demoSync = { ...demoSync, folder: (args.folder as string | null) ?? null, include_audio: !!args.includeAudio, last_sync: null, last_report: null, last_error: null };
            return { ...demoSync };
        }
        case "sync_meetings_now": return (async () => {
            await new Promise(resolve => setTimeout(resolve, 900));
            // A meeting recorded on the Mac mini and a dictation from the desktop arrive.
            const ids = meetings.map(m => m.id);
            let id = Math.max(...ids) + 1;
            while (id % 3 !== 2) id++;
            meetings.unshift({ ...meetings[0], id, session_id: `demo-synced-${id}`, title: "Design sync (from the Mac mini)", created_at: new Date().toISOString() });
            const did = Math.max(...history.map(h => h.id)) + 1;
            history.unshift({ ...history[0], id: did, created_at: new Date().toISOString(), transcript: "Synced from the desktop: remember to book the room for Thursday.", origin_device: "d-win" });
            const report = { exported: 2, imported: 1, updated: 0, removed: 0, conflicts: 0, problems: [] as string[], changed_ids: [id], removed_ids: [], dictations_received: 1, changed_dictations: true };
            emitDemo("meetings-synced", report);
            demoSync = { ...demoSync, running: false, last_sync: new Date().toISOString(), last_error: null, last_report: report };
            emitDemo("meeting-sync-status", { ...demoSync });
            return { ...demoSync };
        })();
        // A passage's audio for the video clip: a soft, speech-like hum.
        case "meeting_clip_audio": return demoClipWav(Number(args.endMs) - Number(args.startMs));
        case "save_meeting_clip_video": {
            const bytes = args as unknown as Uint8Array;
            (window as unknown as { demo: Record<string, unknown> }).demo.lastClip = URL.createObjectURL(new Blob([bytes as BlobPart], { type: "video/mp4" }));
            return null;
        }
        case "list_transcript_history": {
            const rows = history.filter(row => !args.kind || row.kind === args.kind)
                .sort((a, b) => Date.parse(b.created_at) - Date.parse(a.created_at) || b.id - a.id);
            const offset = Number(args.offset ?? 0);
            return rows.slice(offset, offset + Number(args.limit ?? 50));
        }

        // Meetings
        case "update_meeting_title": {
            const meeting = meetings.find(m => m.id === args.meetingId);
            if (!meeting) throw new Error("Meeting no longer exists");
            meeting.title = String(args.title).trim();
            return null;
        }
        case "get_meeting_import_status": return demoImportStatus;
        case "get_file_transcription_paused": return demoFilesPaused;
        case "set_file_transcription_paused":
            demoFilesPaused = Boolean(args.paused);
            emitDemo("file-transcription-paused", demoFilesPaused);
            return null;
        case "cancel_file_transcription": demoFileCancels.add(String(args.jobId)); return null;
        case "transcribe_file": {
            // About two seconds per file, holding while "Pause all" is on.
            const path = String(args.path), jobId = String(args.jobId);
            return (async () => {
                let percent = 5;
                let reported = "";
                while (percent < 100) {
                    if (demoFileCancels.has(jobId)) {
                        emitDemo("file-transcription-progress", { path, job_id: jobId, percent: 0, status: "cancelled" });
                        throw "Transcription cancelled";
                    }
                    const status = demoFilesPaused ? "paused by user" : "transcribing";
                    if (!demoFilesPaused) percent = Math.min(100, percent + 15);
                    if (status !== reported || !demoFilesPaused) {
                        emitDemo("file-transcription-progress", { path, job_id: jobId, percent, status });
                        reported = status;
                    }
                    await new Promise(resolve => setTimeout(resolve, 250));
                }
                return { transcript: `So the main thing we heard from ${path.split("/").pop()!.replace(/\.[^.]+$/, "")} is that onboarding still takes too long. People get stuck on the hardware check and the model download, and a few never come back after the first day. Let's look at caching the check and starting with the smallest model.`, audio_duration_ms: 60_000 * (4 + path.length % 40), processing_time_ms: 1800 + (path.length % 9) * 400 };
            })();
        }
        case "plugin:dialog|save": {
            const options = args.options as { title?: string; defaultPath?: string } | undefined;
            if (options?.defaultPath?.endsWith(".taurscribe")) return `/Users/me/Documents/${options.defaultPath}`;
            return options?.title?.includes("clip") ? `/Users/me/Desktop/${options.defaultPath}` : null;
        }
        case "plugin:dialog|open": {
            if ((args.options as { directory?: boolean } | undefined)?.directory) return "/Users/me/Sync/Taurscribe";
            // Files asks for "Audio"; Meetings import asks for "Meeting recordings".
            const filter = (args.options as { filters?: { name: string }[] } | undefined)?.filters?.[0]?.name;
            if (filter === "Taurscribe backup") return "/Users/me/Documents/Taurscribe backup 2026-11-20.taurscribe";
            if (filter === "Audio") return [
                "/Users/me/Downloads/Customer interview — Dana.m4a", "/Users/me/Downloads/Lecture 07 Distributed systems.mp3",
                "/Users/me/Voice Memos/Grocery and errands.m4a", "/Users/me/Downloads/Podcast ep 112 raw.wav",
                "/Users/me/Desktop/Standup 2026-10-24.m4a", "/Users/me/Downloads/Board call (audio only).mp4",
            ];
            if (DEMO_ERRORS) return Array.from({ length: 9 }, (_, i) => `/demo/Weekly sync ${String(i + 1).padStart(2, "0")} — product, design and engineering.m4a`);
            return ["/demo/Meeting part 2.m4a", "/demo/Meeting part 1.wav"];
        }
        case "inspect_meeting_recordings": {
            const recordings: RecordingSource[] = (args.paths as string[]).map(path => {
                const start = new Date(Date.now() - (path.includes("part 1") ? 4 : 2) * HOUR).toISOString();
                return { path, name: path.split("/").pop()!, duration_ms: 600_000, recorded_start: start,
                    recorded_end: new Date(Date.parse(start) + 600_000).toISOString(), timestamp_source: "Embedded recording timestamp (demo)",
                    file_created_at: null, file_modified_at: null, offset_ms: 0 };
            });
            return { recordings, errors: [] };
        }
        case "cancel_meeting_processing": {
            if (!cancelDemoImport) return false;
            cancelDemoImport(); return true;
        }
        case "import_meeting_recordings": {
            if (DEMO_ERRORS || DEMO_NO_MODEL) {
                emitDemo("meeting-processing-started", { title: args.title, platform: "Imported recording" });
                return new Promise((_, reject) => setTimeout(() => {
                    emitDemo("meeting-processing-finished", { meeting_id: null, error: MISSING_MODEL });
                    reject(MISSING_MODEL);
                }, 250));
            }
            demoImportStatus = {title:args.title,platform:"Imported recording",running:true,startedAt:Date.now(),preview:null,error:null};
            emitDemo("meeting-processing-started", { title: args.title, platform: "Imported recording" });
            setTimeout(() => {
                emitDemo("meeting-processing-progress", { stage: "Transcribing audio while GPU speaker labeling runs (demo)" });
                const preview = { title: args.title, model_id: "granite-speech-5-nc", paragraphs: meetings[0].turns.map(t => ({start_ms:t.start_ms,end_ms:t.end_ms,text:t.text})), completed_ms:120000,total_ms:600000 };
                if (demoImportStatus) {demoImportStatus.preview=preview;demoImportStatus.stage="Transcribing audio while GPU speaker labeling runs (demo)";}
                emitDemo("meeting-processing-preview", preview);
            }, 300);
            const sources = (handle("inspect_meeting_recordings", args) as { recordings: RecordingSource[] }).recordings;
            const id = nextId++;
            const imported = { ...meetings[0], id, session_id: `demo-import-${id}`, title: String(args.title), platform: "Imported recording", url: "", app_name: "Taurscribe",
                created_at: sources[0].recorded_start!, duration_ms: sources.reduce((ms, s) => ms + s.duration_ms, 0),
                recording_sources: sources.map((source, index) => ({ ...source, offset_ms: index * 600_000 })) };
            return new Promise((resolve, reject) => {
              const finishTimer=setTimeout(() => {
                cancelDemoImport=null;
                meetings.unshift(imported);
                demoImportStatus=null;
                emitDemo("meeting-processing-finished", {meeting_id:id,error:null});
                emitDemo("meeting-processing-complete", { meeting_id: id, imported: true });
                resolve(id);
              }, 90000);
              cancelDemoImport=()=>{
                clearTimeout(finishTimer); cancelDemoImport=null;
                if(demoImportStatus){demoImportStatus.running=false;demoImportStatus.error="Meeting processing stopped";}
                emitDemo("meeting-processing-finished",{cancelled:true,error:"Meeting processing stopped"});
                reject(new Error("Meeting processing stopped"));
              };
            });
        }
        case "suggest_speaker_names": return [];
        case "get_meeting_detection_status": return DEMO_CALL
            ? { is_watching: true, active_meetings_count: 1, active_meetings: [DEMO_CALL_INFO] }
            : { is_watching: true, active_meetings_count: 0, active_meetings: [] };
        case "list_meetings":
            return meetings.map((m) => ({
                id: m.id, session_id: m.session_id, title: m.title, platform: m.platform, app_name: m.app_name, url: m.url,
                created_at: m.created_at, duration_ms: m.duration_ms, category: m.category,
                speaker_count: new Set(m.turns.map((t) => t.speaker_id)).size,
                snippet_preview: m.turns[0]?.text ?? "", action_item_count: m.action_items.length, has_audio: true,
                origin_device: demoMeetingOrigin(m.id),
            }));
        case "delete_meeting": { const at = meetings.findIndex((m) => m.id === args.meetingId); if (at >= 0) meetings.splice(at, 1); return null; }
        case "get_meeting_platform_counts": {
            const counts = new Map<string, number>();
            meetings.forEach((m) => counts.set(m.platform, (counts.get(m.platform) ?? 0) + 1));
            return [...counts].map(([platform, count]) => ({ platform, count }));
        }
        case "get_meeting_detail": {
            const m = meetings.find((x) => x.id === args.id || x.id === args.meetingId) ?? meetings[0];
            return {
                ...m, turns: m.turns.map(t => ({ ...t })), turn_ids: m.turns.map((_, i) => m.id * 100000 + i), transcription_model: "granite-speech-5-nc", audio_path: m.id === 15 ? playbackSample : null, transcript_raw: m.turns.map((t) => `${t.speaker_name}: ${t.text}`).join("\n"),
                speaker_count: new Set(m.turns.map((t) => t.speaker_id)).size,
                origin_device: demoMeetingOrigin(m.id),
            };
        }
        case "rename_speaker": {
            const meeting = meetings.find(m => m.id === args.meetingId);
            if (!meeting) throw new Error("Meeting not found");
            const name = String(args.newName).trim();
            meeting.turns.forEach(turn => { if (turn.speaker_id === args.speakerId) turn.speaker_name = name; });
            return null;
        }
        case "play_ui_sound": return null;
        case "trim_meeting": {
            const meeting = meetings.find(m => m.id === args.meetingId);
            if (!meeting) throw new Error("That meeting no longer exists");
            const start = Math.max(0, Number(args.startMs)), end = Math.min(meeting.duration_ms, Number(args.endMs));
            if (end - start < 1000) throw new Error("Keep at least a second of the meeting");
            const before = meeting.turns.length;
            meeting.turns = meeting.turns
                .filter(t => { const o = Math.min(t.end_ms, end) - Math.max(t.start_ms, start); return o > 0 && o * 2 >= Math.max(1, t.end_ms - t.start_ms); })
                .map(t => ({ ...t, start_ms: Math.max(t.start_ms, start) - start, end_ms: Math.min(t.end_ms, end) - start }));
            const removed = meeting.duration_ms - (end - start);
            meeting.duration_ms = end - start;
            return { duration_ms: meeting.duration_ms, removed_ms: removed, removed_turns: before - meeting.turns.length, original_kept: "/demo/meetings/audio/before-trim/meeting.webm" };
        }
        case "rename_vault_speaker": {
            const person = vault.find(person => person.id === args.speakerId);
            if (!person) throw new Error("Speaker not found");
            person.name = String(args.newName).trim();
            meetings.forEach(meeting => meeting.turns.forEach(turn => { if (turn.speaker_id === person.id) turn.speaker_name = person.name; }));
            return null;
        }
        case "assign_meeting_turns": {
            const m = meetings.find(m => m.id === args.meetingId);
            if (!m) throw new Error("Meeting not found");
            const existing = m.turns.find(t => t.speaker_id === args.speakerId);
            const speaker = existing ?? { speaker_id: `manual_${Date.now()}`, speaker_name: String(args.newName ?? "") };
            m.turns.forEach((t, i) => { if (Array.isArray(args.turnIds) && args.turnIds.includes(m.id * 100000 + i)) { t.speaker_id = speaker.speaker_id; t.speaker_name = speaker.speaker_name; } });
            return null;
        }
        case "get_meeting_tags": return [];
        case "set_meeting_tags": return args.tags;
        case "list_speaker_vault": return vault;
        case "get_audio_source_mode": return "mic";
        case "get_auto_record_meetings": return false;
        case "get_speaker_match_threshold": return 0.6;
        case "get_meeting_continue_minutes": return 10;
        case "get_meeting_transcription_model": return demoMeetingModel;
        case "set_meeting_transcription_model": demoMeetingModel = (args.modelId as string | null) ?? null; return null;
        case "get_mcp_setup": return { command: "/Applications/Taurscribe.app/Contents/MacOS/taurscribe", args: ["mcp"] };
        case "get_gpu_report": return { primary: { name: "AMD Radeon RX 7800 XT", vendor: "amd" }, build_flavor: "vulkan", build_label: "Vulkan (Intel and other GPUs)", recommended_flavor: "amd", recommended_label: "AMD (ROCm)", better_build_available: true,
            preferred_device: "auto",
            compute_devices: DEMO_DEVICES };
        case "set_compute_device": return null;
        case "get_my_voice": return demoVoice;
        case "stop_my_voice": demoVoiceStop = true; return null;
        case "record_my_voice": {
            // Fake reading: speech builds up with a wobbling level until Done.
            demoVoiceStop = false;
            const started = Date.now();
            return new Promise((resolve) => {
                const tick = setInterval(() => {
                    const elapsed = Date.now() - started;
                    const speech = Math.max(0, elapsed - 1200) * 0.8;
                    const level = elapsed < 1200 ? 0.002 : 0.02 + 0.05 * Math.abs(Math.sin(elapsed / 170));
                    emitDemo("my-voice-progress", { elapsed_ms: elapsed, total_ms: 40000, level, speech_ms: Math.round(speech), device: "MacBook Air Microphone" });
                    if (demoVoiceStop || elapsed >= 40000) {
                        clearInterval(tick);
                        if (speech >= 8000) demoVoice = { ...demoVoice, enrolled: true, speech_seconds: speech / 1000, created_at: new Date().toISOString() };
                        resolve(speech < 8000
                            ? { ok: false, error: { code: "too_little_speech", message: `Only ${Math.round(speech / 1000)} s of speech was heard; it needs at least 8 s. Read the whole passage, close to the microphone.` } }
                            : { ok: true, data: demoVoice });
                    }
                }, 100);
            });
        }
        case "benchmark_compute_devices":
            return new Promise((r) => setTimeout(r, 1200)).then(() => ({ ok: true, data: { ...DEMO_SPEEDS, include_flowscribe: !!args?.includeFlowscribe } }));
        case "cli_install_status": return { installed: false, location: "/usr/local/bin/taurscribe", note: null, managed: false };
        case "cli_ui_ready": return null;
        case "get_storage_locations": return [
            { area: "models", path: "/Users/me/Library/Application Support/Taurscribe/models", default_path: "/Users/me/Library/Application Support/Taurscribe/models", is_custom: false, is_other_drive: false, is_removable: false, available: true, used_bytes: 4.2e9, free_bytes: 212e9, drive_name: "Macintosh HD" },
            { area: "recordings", path: "/Users/me/Library/Application Support/Taurscribe/meetings", default_path: "/Users/me/Library/Application Support/Taurscribe/meetings", is_custom: false, is_other_drive: false, is_removable: false, available: true, used_bytes: 184e6, free_bytes: 212e9, drive_name: "Macintosh HD" },
        ];
        default: return null;
    }
}

let demoSync = { folder: null as string | null, include_audio: true, running: false, last_sync: null as string | null,
    last_error: null as string | null, last_report: null as unknown, device: "Abdullah's MacBook Air", device_id: "d-air",
    devices: [
        { id: "d-air", name: "Abdullah's MacBook Air", platform: "macos" },
        { id: "d-mini", name: "Mac mini", platform: "macos" },
        { id: "d-win", name: "Abdullah's Windows Desktop With A Long Name (RTX 5070)", platform: "windows" },
    ] as { id: string; name: string; platform: string; color?: string | null }[] };

type DemoPeer = { id: string; name: string; platform: string; paired: boolean; connected: boolean; state?: string; need_items?: number; last_seen?: string | null };
let demoSetup = { available: true, installed: false, running: false, folder: "/Users/me/Taurscribe Sync" as string | null,
    paired: [] as DemoPeer[], nearby: [] as DemoPeer[], requests: [] as DemoPeer[], error: null as string | null,
    folder_state: "idle", receiving: 0, folder_errors: [] as string[] };

/** Which demo computer recorded a meeting, for the device chips. */
function demoMeetingOrigin(id: number): string | null {
    return id % 3 === 1 ? "d-win" : id % 3 === 2 ? "d-mini" : null;
}

/** Mono 16 kHz WAV of `ms` milliseconds: a hum that rises and falls like speech. */
function demoClipWav(ms: number): ArrayBuffer {
    const rate = 16000, n = Math.max(1, Math.round((ms / 1000) * rate));
    const view = new DataView(new ArrayBuffer(44 + n * 2));
    const text = (at: number, s: string) => [...s].forEach((c, i) => view.setUint8(at + i, c.charCodeAt(0)));
    text(0, "RIFF"); view.setUint32(4, 36 + n * 2, true); text(8, "WAVE"); text(12, "fmt ");
    view.setUint32(16, 16, true); view.setUint16(20, 1, true); view.setUint16(22, 1, true);
    view.setUint32(24, rate, true); view.setUint32(28, rate * 2, true); view.setUint16(32, 2, true); view.setUint16(34, 16, true);
    text(36, "data"); view.setUint32(40, n * 2, true);
    for (let i = 0; i < n; i++) {
        const t = i / rate, envelope = Math.max(0, Math.sin(Math.PI * 3.1 * t)) ** 2;
        view.setInt16(44 + i * 2, Math.round(4000 * envelope * Math.sin(2 * Math.PI * 160 * t)), true);
    }
    return view.buffer;
}

export function installDemoBackend() {
    const w = window as unknown as Record<string, unknown>;
    w.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
        unregisterListener: (_event: string, id: number) => { callbacks.delete(id); },
    };
    w.__TAURI_INTERNALS__ = {
        invoke: async (cmd: string, args?: Record<string, unknown>) => {
            const dictation = cmd === "stop_recording" && demoRecordingSource === "mic";
            if (DEMO_ERRORS && cmd in DEMO_FAILURES) { await new Promise(resolve => setTimeout(resolve, 150)); throw DEMO_FAILURES[cmd]; }
            const result = handle(cmd, args);
            // A real dictation takes a moment to transcribe; show that state.
            if (dictation) await new Promise(resolve => setTimeout(resolve, 1200));
            return result;
        },
        transformCallback: (cb: Callback) => { const id = cbSeq++; callbacks.set(id, cb); return id; },
        unregisterCallback: (id: number) => { callbacks.delete(id); },
        convertFileSrc: (p: string) => p,
        metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
    };
    (window as unknown as { demo: unknown }).demo = { emit: emitDemo };
}
