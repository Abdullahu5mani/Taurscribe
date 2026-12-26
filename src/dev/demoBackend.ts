/**
 * Dev-only stand-in for the Tauri backend, used by #preview/app to render the
 * whole app in a normal browser with example data (README screenshots and
 * GIFs). Nothing here ships: it is only imported from src/dev/Preview.tsx and
 * tests/app/appSmoke.test.tsx.
 *
 * The data is made up. The backend keeps a little state so the demo behaves:
 * starting a recording streams audio levels, stopping it returns a transcript
 * and the feed picks it up from history.
 */

// Served by the Vite dev server from the project folder (the preview is dev-only).
const playbackSample = "/tools/harness/audio/meeting_1_dual_channel.wav";
import { DEMO_DEVICES, DEMO_SPEEDS, demoRehearsal } from "./deviceFixtures";

let demoRehearsalStopped = false;
import type { RecordingSource } from "../meetings/meetingImport";
import type { FileHistoryRecord } from "../shared/types/fileHistory";
import demoCatalog from "../models/modelCatalog.json";

/** A downloaded demo model's size on disk, from its catalog size ("948 MB", "1.5 GB"). */
const demoBytes = (id: string) => {
    const size = (demoCatalog as { id: string; size: string }[]).find((m) => m.id === id)?.size ?? "";
    const n = parseFloat(size);
    return Number.isFinite(n) ? Math.round(n * (/GB/.test(size) ? 1e9 : /KB/.test(size) ? 1e3 : 1e6)) : 0;
};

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
// "…?chat": the call is instead ChatGPT dictation in Chrome (an unrecognised site
// holding the mic), to check "Ignore chatgpt.com".
const DEMO_CHAT = demoFlag("chat");
const DEMO_CALL = demoFlag("call") || DEMO_CHAT;
let demoCallIgnored = false;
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
const DEMO_CALL_INFO = DEMO_CHAT
    ? { pid: 4243, app_name: "Google Chrome", title: "ChatGPT - Microphone recording - Google Chrome", url: "https://chatgpt.com/", platform: "browser", confidence: 95, should_record: true, is_using_mic: true, is_playing_audio: false }
    : { pid: 4242, app_name: "Discord", title: "General | Demo server", url: "", platform: "discord", confidence: 90, should_record: true, is_using_mic: true, is_playing_audio: true };
const MISSING_MODEL = "Model not found: 'ggml-tiny.en-q5_1.bin'. Please download the Base model from Settings > Download Manager.";
const LONG_PATH = "/Users/me/Library/Application Support/Taurscribe/meetings/audio/meeting_import_2026-11-08_22-41-07_combined_recording_with_a_very_long_name.wav";
const DEMO_FAILURES: Record<string, string> = {
    generate_meeting_action_items: "Taurscribe Actions stopped unexpectedly: the model ran out of memory while reading this 2 h 14 min transcript (context 32768 tokens). Close other apps or try a shorter meeting.",
    update_meeting_title: "database is locked: another Taurscribe process is writing to transcript_history.db",
    set_meeting_tags: "Could not save tags: database is locked",
    add_meeting_bookmark: "Could not add the bookmark: database is locked",
    list_meeting_bookmarks: "Could not load bookmarks: no such table: meeting_bookmarks",
    rename_speaker: "Could not rename the speaker: the voiceprint store is busy relabelling 48 other meetings",
    suggest_meeting_title: "FlowScribe is not loaded",
    summarize_meeting: "FlowScribe is not loaded",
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
const history: (FileHistoryRecord & {original_transcript?:string;cleaned_transcript?:string;profile_name?:string;job_id?:string|null;origin_device?:string|null;archived?:boolean})[] = [
    { text: "Can you move the design review to Thursday at 3? Friday is packed with the launch prep.", engine: "granite", model: "granite-speech-5", ago: 0.2 * HOUR, dur: 5200, proc: 410, llm: true },
    { text: "Remind me to send Priya the updated pricing sheet before the call tomorrow.", engine: "granite", model: "granite-speech-5", ago: 1.1 * HOUR, dur: 3900, proc: 380, llm: true },
    { text: "The onboarding flow should skip the hardware step when the machine has already been checked. Let's cache that result and only rerun it if the user changes GPUs.", engine: "cohere2", model: "cohere-transcribe-2.0-nano", ago: 2.4 * HOUR, dur: 9800, proc: 920, llm: true },
    { text: "Hey team, quick update: the Windows build is green again. I'll cut a release candidate after lunch.", engine: "granite", model: "granite-speech-5", ago: 5 * HOUR, dur: 6100, proc: 450, llm: true },
    { text: "git checkout -b fix/overlay-position", engine: "whisper", model: "whisper-base-en-q5_1", ago: 26 * HOUR, dur: 2600, proc: 310, llm: false },
    { text: "Grocery list: oat milk, two avocados, coffee beans, and something for dinner on Saturday.", engine: "granite", model: "granite-speech-5", ago: 30 * HOUR, dur: 5600, proc: 400, llm: true },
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
    { id: 84, created_at: at(2 * HOUR), transcript: "We agreed to review the draft on Thursday.\nThe updated schedule will be shared tomorrow.", engine: "granite", model_id: "granite-speech-5", audio_source: "Product notes.m4a", source_path: "/Users/me/Documents/Project notes/Product notes.m4a", import_method: "drop", duration_ms: 84000, processing_time_ms: 4200, grammar_llm_used: false, kind: "file" },
    { id: 83, created_at: at(24 * HOUR), transcript: "Remember to send the revised proposal before Friday.", engine: "whisper", model_id: "small.en-q5_1", audio_source: "Voice memo.wav", source_path: "/Users/me/Downloads/Voice memo.wav", import_method: "picker", duration_ms: 12000, processing_time_ms: 1300, grammar_llm_used: false, kind: "file" },
    { id: 82, created_at: at(48 * HOUR), transcript: "A transcript saved before source tracking was added.", engine: "cohere2", model_id: "cohere-transcribe-2.0-nano", audio_source: "Older recording.mp3", source_path: null, import_method: null, duration_ms: 9000, processing_time_ms: 1100, grammar_llm_used: false, kind: "file" },
);

const turn = (speaker_id: string, speaker_name: string, start: number, end: number, channel: number, text: string) =>
    ({ speaker_id, speaker_name, start_ms: start * 1000, end_ms: end * 1000, channel, text, snippet_path: null, candidate_snippets: [], current_snippet_idx: 0 });

/** A rough stand-in for the backend's transcript parser: "Name: text" lines,
 * else paragraphs. A chosen file reads as a short two-person call. */
function demoTranscriptTurns(args: Record<string, unknown>) {
    const text = typeof args.text === "string" && args.text.trim() ? args.text
        : args.path ? "Ana: Thanks for joining.\nLeo: Happy to. Let's go through the launch checklist.\nAna: First, the installer." : "";
    const lines = text.split(/\n\s*\n|\n(?=[^:\n]{1,40}:\s)/).map(l => l.trim()).filter(Boolean);
    const ids = new Map<string, string>();
    let at = 0;
    return lines.map(line => {
        const named = /^([^:\n]{1,40}):\s+([\s\S]+)$/.exec(line);
        const name = named?.[1].trim() ?? "Speaker 1", said = (named?.[2] ?? line).replace(/\s+/g, " ");
        if (!ids.has(name)) ids.set(name, `imported_${ids.size + 1}`);
        const start = at; at += Math.max(1, said.split(" ").length * 0.4);
        return turn(ids.get(name)!, name, start, at, 1, said);
    });
}

const archivedMeetings = new Set<number>();
const meetings = [
    {
        id: 15, session_id: "demo-playback", title: "Hallway chat", platform: "in_person", app_name: "Taurscribe",
        url: "", created_at: at(4 * HOUR), duration_ms: 41629, category: "work",
        summary: ["Local sample audio for checking playback, seeking, bookmarks and the docked player."],
        action_items: [],
        turns: [turn("you", "You", 0, 41.629, 0, "Sample recording for playback verification. This placeholder is not a transcription of the sample.")],
    },
    {
        id: 12, session_id: "demo-12", title: "Weekly product sync", platform: "meet", app_name: "Google Chrome",
        url: "https://meet.google.com/abc-defg-hij", created_at: at(3 * HOUR), duration_ms: 31 * 60_000, category: "work",
        summary: [
            "Launch moves to January 14 so the Windows installer can ship with it.",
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
        summary: ["Overlay bug on external monitors is fixed.", "Cohere Transcribe download is faster with the new mirror."],
        action_items: [],
        turns: [turn("spk_marcus", "Marcus", 1, 9, 1, "The overlay was showing up on the wrong screen with two monitors. That's fixed now.")],
    },
    {
        id: 8, session_id: "demo-8", title: "ChatGPT - Microphone recording - Google Chrome", platform: "browser", app_name: "Google Chrome",
        url: "https://chatgpt.com/", created_at: at(60 * HOUR), duration_ms: 22_613, category: "General",
        summary: [], action_items: [],
        turns: [turn("you", "You", 0, 22, 0, "Will attaching a larger model at the end let it fold the space in half?")],
    },
    {
        id: 9, session_id: "demo-9", title: "Interview: Sam Okafor", platform: "slack", app_name: "Slack",
        url: "", created_at: at(75 * HOUR), duration_ms: 42 * 60_000, category: "interview",
        summary: ["Sam dictates most of their writing and wants it to work offline on flights."],
        action_items: [{ id: "c1", task: "Send Sam the beta link", assignee: "You", status: "done" }],
        turns: [turn("spk_sam", "Sam", 3, 16, 1, "Most of my writing is dictated now, but nothing I use works on a plane.")],
    },
];

// "#preview/app?long": a two-hour weekly sync (1,200 turns) and 80 older
// meetings, for checking how long transcripts and lists lay out and resize
// (tools/perf/resize_bench.py).
if (demoFlag("long")) {
    const sync = meetings.find(m => m.id === 12)!;
    const base = sync.turns.filter(t => t.speaker_id !== "background");
    sync.duration_ms = 2 * 60 * 60_000;
    sync.turns = Array.from({ length: 1200 }, (_, i) => {
        const t = base[i % base.length];
        const start = i * 6;
        return turn(t.speaker_id, t.speaker_name, start, start + 5.5, t.channel, `${t.text} (${i + 1})`);
    });
    for (let i = 0; i < 80; i++) {
        meetings.push({
            id: 1000 + i, session_id: `demo-old-${i}`, title: `Older meeting ${i + 1}`, platform: ["meet", "zoom", "teams"][i % 3], app_name: "Google Chrome",
            url: "", created_at: at((100 + i * 20) * HOUR), duration_ms: (10 + (i % 50)) * 60_000, category: "work",
            summary: ["A meeting from before."], action_items: [],
            turns: [turn("spk_priya", "Priya", 1, 9, 1, "Notes from an older meeting, long enough to fill the preview line in the list.")],
        });
    }
}

const vault = [
    { id: "spk_priya", name: "Priya", created_at: at(200 * HOUR), sample_count: 6, meeting_count: 5, last_seen: at(3 * HOUR), snippet_path: null },
    { id: "spk_marcus", name: "Marcus", created_at: at(180 * HOUR), sample_count: 4, meeting_count: 4, last_seen: at(3 * HOUR), snippet_path: null },
    { id: "spk_dana", name: "Dana", created_at: at(90 * HOUR), sample_count: 2, meeting_count: 1, last_seen: at(27 * HOUR), snippet_path: null },
    { id: "spk_sam", name: "Sam", created_at: at(75 * HOUR), sample_count: 1, meeting_count: 1, last_seen: at(75 * HOUR), snippet_path: null },
];

const settings: Record<string, unknown> = {
    setup_complete: true,
    active_engine: "granite",
    granite_model: "granite-speech-5",
    enable_grammar_lm: true,
    enable_overlay: true,
    transcription_style: "Clean",
};
let demoSpeechLoaded = !DEMO_NO_MODEL;

const INSTALLED = new Set([
    ...(DEMO_NO_MODEL ? [] : ["granite-speech-5", "cohere-transcribe-2.0-nano", "whisper-base-en-q5_1", "whisper-small-en-q5_1"]),
    "flowscribe-350m", "taurscribe-actions-4b-q4", "speaker-campplus-en", "diarization-nemotron3", "whisper-base-en-coreml",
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

let demoApi: { emit: typeof emitDemo; lastClip?: string } | null = null;

function demoRecord(input: unknown): Record<string, unknown> {
    if (typeof input !== "object" || input === null || Array.isArray(input) || input instanceof Uint8Array) return {};
    const record: Record<string, unknown> = {};
    for (const [key, value] of Object.entries(input)) record[key] = value;
    return record;
}

type DemoCommand = (input: unknown) => unknown;

const demoLibrary: Record<string, DemoCommand> = {
    "update_transcript_history": (input) => {
        const args = demoRecord(input);
        {
            const row = history.find(r => r.id === args.id);
            if (row) row.transcript = String(args.transcript ?? row.transcript);
            return null;
        }
    },
    "correct_text": (input) => {
        const args = demoRecord(input);
        return args.text;
    },
    "save_transcript_history": (input) => {
        const args = demoRecord(input);
        {
            const source = args.audioSource == null ? null : String(args.audioSource);
            history.unshift({
                id: nextId++, created_at: String(args.completedAt ?? new Date().toISOString()), transcript: String(args.transcript ?? DEMO_DICTATION),
                engine: String(args.engine ?? "granite"), duration_ms: args.durationMs == null ? null : Number(args.durationMs),
                grammar_llm_used: Boolean(args.grammarLlmUsed), processing_time_ms: args.processingTimeMs == null ? null : Number(args.processingTimeMs),
                model_id: args.modelId == null ? null : String(args.modelId), audio_source: source,
                kind: args.sourcePath != null || (source != null && source !== "microphone") ? "file" : "dictation",
                source_path: args.sourcePath == null ? null : String(args.sourcePath),
                import_method: args.importMethod == null ? null : String(args.importMethod) as FileHistoryRecord["import_method"],
                job_id: args.jobId == null ? null : String(args.jobId),
            });
            return ok(null);
        }
    },
    "get_transcript_history": (input) => {
        const args = demoRecord(input);
        {
            const row=history.find(h=>h.id===args.id);if(!row)throw new Error("Transcript not found");return {...row};
        }
    },
    "revise_transcript_history": (input) => {
        const args = demoRecord(input);
        {
            const row=history.find(h=>h.id===args.id);if(!row)throw new Error("Transcript not found");
            row.transcript=String(args.revision==="original" ? row.original_transcript : args.revision==="cleaned" ? row.cleaned_transcript : args.text);return row.transcript;
        }
    },
    "rename_file_transcript": (input) => {
        const args = demoRecord(input);
        {
            const row = history.find(h => args.id != null ? h.id === args.id : h.job_id === args.jobId);
            if (!row || row.kind !== "file") throw new Error("File transcript not found");
            row.display_name = String(args.title).trim();
            return null;
        }
    },
    "search_library": (input) => {
        const args = demoRecord(input);
        {
            const q=args.query as {text:string;kind:string;speaker?:string;from?:string;to?:string};
            const rows=[...history.map(h=>({id:h.id,kind:h.kind,title:h.display_name||h.source_path||"Dictation",text:h.transcript,created_at:h.created_at,speaker:null as string|null,start_ms:null as number|null,end_ms:null as number|null})),
                ...meetings.flatMap(m=>m.turns.map(t=>({id:m.id,kind:"meeting",title:m.title,text:t.text,created_at:m.created_at,speaker:t.speaker_name,start_ms:t.start_ms,end_ms:t.end_ms})))];
            return rows.filter(h=>(!q.kind||q.kind==="all"||q.kind===h.kind)&&(!q.speaker||h.speaker?.toLowerCase().includes(q.speaker.toLowerCase()))&&(h.text+" "+h.title).toLowerCase().includes(q.text.toLowerCase())&&(!q.from||h.created_at.slice(0,10)>=q.from)&&(!q.to||h.created_at.slice(0,10)<=q.to)).sort((a,b)=>Date.parse(b.created_at)-Date.parse(a.created_at)).slice(0,100);
        }
    },
    "copy_text_to_clipboard": (input) => {
        const args = demoRecord(input);
        return navigator.clipboard.writeText(String(args?.text ?? ""));
    },
    "list_transcript_history": (input) => {
        const args = demoRecord(input);
        {
            const rows = history.filter(row => (!args.kind || row.kind === args.kind) && !!row.archived === !!args.archived)
                .sort((a, b) => Date.parse(b.created_at) - Date.parse(a.created_at) || b.id - a.id);
            const offset = Number(args.offset ?? 0);
            return rows.slice(offset, offset + Number(args.limit ?? 50));
        }
    },
    "set_transcript_archived": (input) => {
        const args = demoRecord(input);
        {
            const row = history.find(r => r.id === args.id);
            if (!row) throw new Error("This entry no longer exists");
            row.archived = !!args.archived;
            return null;
        }
    },
    "get_file_transcription_paused": (_input) => {
        return demoFilesPaused;
    },
    "set_file_transcription_paused": (input) => {
        const args = demoRecord(input);
            demoFilesPaused = Boolean(args.paused);
            emitDemo("file-transcription-paused", demoFilesPaused);
            return null;
    },
    "cancel_file_transcription": (input) => {
        const args = demoRecord(input);
        demoFileCancels.add(String(args.jobId)); return null;
    },
    "transcribe_file": (input) => {
        const args = demoRecord(input);
        {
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
                return { transcript: `So the main thing we heard from ${path.split("/").pop() ?? "".replace(/\.[^.]+$/, "")} is that onboarding still takes too long. People get stuck on the hardware check and the model download, and a few never come back after the first day. Let's look at caching the check and starting with the smallest model.`, audio_duration_ms: 60_000 * (4 + path.length % 40), processing_time_ms: 1800 + (path.length % 9) * 400 };
            })();
        }
    },
};

const pairDemoPeer: DemoCommand = (input) => {
    const args = demoRecord(input);
    const peer = [...demoSetup.nearby, ...demoSetup.requests].find(p => p.id === args.id);
    demoSetup = { ...demoSetup, nearby: demoSetup.nearby.filter(p => p.id !== args.id), requests: demoSetup.requests.filter(p => p.id !== args.id),
        paired: peer ? [...demoSetup.paired, { ...peer, paired: true, connected: true, state: "waiting", need_items: 12, last_seen: new Date().toISOString() }] : demoSetup.paired };
    emitDemo("sync-pair-requests", demoSetup.requests);
    return { ...demoSetup };
};

const demoSync: Record<string, DemoCommand> = {
    "get_meeting_sync": (_input) => {
        return { ...syncStatus };
    },
    "sync_setup_status": (_input) => {
        return { ...demoSetup };
    },
    "sync_setup_enable": (_input) => {
        return (async () => {
            await new Promise(resolve => setTimeout(resolve, 900));
            demoSetup = { ...demoSetup, installed: true, running: true, folder_state: "idle", receiving: 0, folder_errors: [],
                paired: [
                    { id: "M".repeat(56), name: "Mac mini", platform: "macos", paired: true, connected: true, state: "up_to_date", need_items: 0, last_seen: new Date().toISOString() },
                    { id: "A".repeat(56), name: "Abdullah's Windows Desktop With A Long Name (RTX 5070)", platform: "windows", paired: true, connected: false, state: "unreachable", need_items: 0, last_seen: new Date(Date.now() - 3 * 3600_000).toISOString() },
                    { id: "O".repeat(56), name: "Old desktop", platform: "windows", paired: true, connected: false, state: "never", need_items: 0, last_seen: null },
                ],
                nearby: [{ id: "W".repeat(56), name: "Windows laptop", platform: "windows", paired: false, connected: false }],
                requests: [{ id: "M".repeat(56), name: "Mac mini", platform: "macos", paired: false, connected: false }] };
            syncStatus = { ...syncStatus, folder: "/Users/me/Taurscribe Sync" };
            // The Mac mini asks to pair a moment later, as the real watcher would say.
            setTimeout(() => emitDemo("sync-pair-requests", demoSetup.requests), 1500);
            return { ...demoSetup };
        })();
    },
    "sync_setup_pair": pairDemoPeer,
    "sync_setup_accept": pairDemoPeer,
    "sync_setup_reconnect": (input) => {
        const args = demoRecord(input);
        return (async () => {
            await new Promise(resolve => setTimeout(resolve, 1500));
            const peer = demoSetup.paired.find(p => p.id === args.id);
            if (!peer || peer.name === "Old desktop") throw `Couldn't reach ${peer?.name ?? "that computer"}. Check that it's turned on, online, and has Taurscribe open.`;
            demoSetup = { ...demoSetup, paired: demoSetup.paired.map(p => p.id === args.id ? { ...p, connected: true, state: "sending", need_items: 4, last_seen: new Date().toISOString() } : p) };
            setTimeout(() => { demoSetup = { ...demoSetup, paired: demoSetup.paired.map(p => p.id === args.id ? { ...p, state: "up_to_date", need_items: 0 } : p) }; }, 5000);
            return { ...demoSetup };
        })();
    },
    "sync_setup_refresh": (_input) => {
        return (async () => {
            demoSetup = { ...demoSetup, folder_state: "scanning" };
            await new Promise(resolve => setTimeout(resolve, 1200));
            demoSetup = { ...demoSetup, folder_state: "idle" };
            return { ...demoSetup };
        })();
    },
    "sync_setup_ignore": (input) => {
        const args = demoRecord(input);
        demoSetup = { ...demoSetup, requests: demoSetup.requests.filter(p => p.id !== args.id) }; return { ...demoSetup };
    },
    "sync_setup_disable": (_input) => {
        demoSetup = { ...demoSetup, running: false }; return { ...demoSetup };
    },
    "rename_sync_device": (input) => {
        const args = demoRecord(input);
        {
            syncStatus = { ...syncStatus, devices: syncStatus.devices.map(d => d.id === args.id ? { ...d, name: String(args.name) } : d) };
            emitDemo("meeting-sync-status", { ...syncStatus });
            return { ...syncStatus };
        }
    },
    "backup_estimate": (_input) => {
        return { meetings: meetings.length, dictations: history.length, speakers: 4, audio_files: 212, audio_bytes: 470e6, data_bytes: 7.1e6 };
    },
    "backup_create": (input) => {
        const args = demoRecord(input);
        return (async () => {
            const total = 477e6;
            for (let done = 0; done <= total; done += total / 12) { emitDemo("backup-progress", { done, total }); await new Promise(r => setTimeout(r, 160)); }
            return { created_at: new Date().toISOString(), device_name: "Abdullah's MacBook Air", platform: "macos", app_version: "0.2.0", includes_audio: !!args.includeAudio,
                includes_voices: !!args.includeVoices, includes_settings: true, meetings: meetings.length, dictations: history.length, speakers: args.includeVoices ? 4 : 0, audio_files: 212, audio_bytes: args.includeAudio ? 470e6 : 0 };
        })();
    },
    "backup_inspect": (_input) => {
        return { created_at: "2026-11-20T21:14:00Z", device_name: "Mac mini", platform: "macos", app_version: "0.2.0", includes_audio: true, includes_voices: true,
            includes_settings: true, meetings: 96, dictations: 64, speakers: 3, audio_files: 190, audio_bytes: 431e6 };
    },
    "backup_restore": (input) => {
        const args = demoRecord(input);
        return (async () => {
            const total = 431e6;
            for (let done = 0; done <= total; done += total / 8) { emitDemo("backup-progress", { done, total }); await new Promise(r => setTimeout(r, 150)); }
            return args.mode === "replace"
                ? { meetings_added: 96, meetings_skipped: 0, dictations_added: 64, dictations_skipped: 0, speakers_added: 3, files_copied: 12, safety_backup: "/Users/me/Library/Application Support/Taurscribe/backups/Before restoring.taurscribe", restart: true, meeting_ids: [] }
                : { meetings_added: 3, meetings_skipped: 93, dictations_added: 5, dictations_skipped: 59, speakers_added: 0, files_copied: 12, safety_backup: null, restart: false, meeting_ids: [] };
        })();
    },
    "set_sync_device_color": (input) => {
        const args = demoRecord(input);
        {
            syncStatus = { ...syncStatus, devices: syncStatus.devices.map(d => d.id === args.id ? { ...d, color: (args.color as string | null) ?? null } : d) };
            emitDemo("meeting-sync-status", { ...syncStatus });
            return { ...syncStatus };
        }
    },
    "set_meeting_sync": (input) => {
        const args = demoRecord(input);
        {
            syncStatus = { ...syncStatus, folder: (args.folder as string | null) ?? null, include_audio: !!args.includeAudio, last_sync: null, last_report: null, last_error: null };
            return { ...syncStatus };
        }
    },
    "sync_meetings_now": (_input) => {
        return (async () => {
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
            syncStatus = { ...syncStatus, running: false, last_sync: new Date().toISOString(), last_error: null, last_report: report };
            emitDemo("meeting-sync-status", { ...syncStatus });
            return { ...syncStatus };
        })();
    },
};

const demoMeetings: Record<string, DemoCommand> = {
    "get_meeting_action_model_status": (_input) => {
        return {downloaded:true, model_id:"taurscribe-actions-4b-q4", download_url:"https://huggingface.co/Abdullahu5mani/Taurscribe-Actions-4B-GGUF"};
    },
    "cancel_meeting_action_generation": (_input) => {
        return;
    },
    "generate_meeting_action_items": (input) => {
        const args = demoRecord(input);
        {
            const meeting = meetings.find(m => m.id === Number(args?.meetingId));
            const turn = meeting?.turns?.find(t => t.text.includes("take that this week"));
            return {items:turn ? [{id:"nu_demo_draft",task:"Check meeting detection in Webex this week",assignee:turn.speaker_name,status:"todo",evidence:{model:"taurscribe-actions-4b-q4",turn_id:1,start_ms:turn.start_ms,quote:turn.text,deadline:null,kind:"requested",needs_review:true}}] : [], discarded:0,passages:1};
        }
    },
    "save_meeting_action_items": (input) => {
        const args = demoRecord(input);
        {
            const meeting = meetings.find(m => m.id === Number(args?.meetingId));
            if (meeting) meeting.action_items = args?.actionItems as typeof meeting.action_items;
            return;
        }
    },
    "start_recording": (input) => {
        const args = demoRecord(input);
        demoRecordingSource = String(args.audioSource ?? "mic"); startLevels(); return ok("/tmp/demo.wav");
    },
    "stop_recording": (_input) => {
        {
            stopLevels();
            const id = nextId++;
            if (demoRecordingSource !== "mic") {
                meetings.unshift({ id, session_id: `demo-${id}`, title: "New meeting", platform: "in_person", app_name: "Taurscribe", url: "", created_at: new Date().toISOString(), duration_ms: Date.now() - recStart, category: "work", summary: [], action_items: [], turns: [turn("you", "You", 0, (Date.now() - recStart) / 1000, 0, DEMO_DICTATION)] });
                return ok({ transcript: DEMO_DICTATION, kind: "meeting", meeting_id: id, duration_ms: Date.now() - recStart, too_short: false, warnings: [], recording_path: null, history: { status: "skipped" } });
            }
            history.unshift({
                id, created_at: new Date().toISOString(), transcript: DEMO_DICTATION,
                engine: "granite", duration_ms: Date.now() - recStart, grammar_llm_used: false, processing_time_ms: 390,
                model_id: "granite-speech-5", audio_source: "microphone", kind: "dictation", source_path: null, import_method: null,
            });
            return ok({
                transcript: DEMO_DICTATION, kind: "dictation", meeting_id: null,
                duration_ms: Date.now() - recStart, too_short: false, warnings: [], recording_path: null, history: { status: "saved", id },
            });
        }
    },
    "cancel_recording": (_input) => {
        stopLevels(); return ok(null);
    },
    "list_meeting_bookmarks": (input) => {
        const args = demoRecord(input);
        return bookmarks.filter(b=>b.meetingId===args.meetingId).map(b=>({...b}));
    },
    "add_meeting_bookmark": (input) => {
        const args = demoRecord(input);
        { const b={id:String(nextId++),meetingId:Number(args.meetingId),at_ms:Number(args.atMs),label:String(args.label)};bookmarks.push(b);return b; }
    },
    "delete_meeting_bookmark": (input) => {
        const args = demoRecord(input);
        {const at=bookmarks.findIndex(b=>b.id===args.id);if(at>=0)bookmarks.splice(at,1);return null;}
    },
    "export_meeting_excerpt": (_input) => {
        return null;
    },
    "export_meeting_clip_audio": (_input) => {
        return null;
    },
    "request_meeting_wait_for_others": (_input) => {
        return null;
    },
    "get_meeting_waiting": (_input) => {
        return DEMO_WAIT && levelTimer !== null && demoRecordingSource !== "mic";
    },
    "set_meeting_live_paused": (input) => {
        const args = demoRecord(input);
        if (!args.paused) startDemoCatchUp(); return demoLive(!!args.paused, args.paused ? null : 0);
    },
    "get_meeting_live_draft": (_input) => [],
    "get_meeting_live_transcript": (_input) => {
        {
            const active = DEMO_CALL && levelTimer !== null && demoRecordingSource !== "mic";
            if (DEMO_WAIT) return { active, paused: false, position_ms: 0, catch_up_done_ms: null, catch_up_total_ms: null, pieces: [] };
            if (DEMO_CATCHUP) return { active, paused: true, position_ms: active ? Date.now() - recStart : 0, catch_up_done_ms: null, catch_up_total_ms: null, pieces: [] };
            const lines = ["Okay, can everyone hear me?", "Yes, loud and clear.", "Great, let's start with the release.", "The build is green on both platforms.", "Then we ship it on Thursday.", "I'll write the notes tonight."];
            return { active, paused: false, position_ms: active ? Date.now() - recStart : 0, catch_up_done_ms: null, catch_up_total_ms: null,
                pieces: active ? lines.map((text, i) => ({ start_ms: i * 6000, end_ms: i * 6000 + 4000, text, catch_up: false })) : [] };
        }
    },
    "meeting_clip_audio": (input) => {
        const args = demoRecord(input);
        return demoClipWav(Number(args.endMs) - Number(args.startMs));
    },
    "save_meeting_clip_video": (input) => {
        if (!(input instanceof Uint8Array) || !demoApi) return null;
        const bytes = new Uint8Array(input.byteLength);
        bytes.set(input);
        demoApi.lastClip = URL.createObjectURL(new Blob([bytes], { type: "video/mp4" }));
        return null;
    },
    "set_meeting_archived": (input) => {
        const args = demoRecord(input);
        {
            if (!meetings.some(m => m.id === args.meetingId)) throw new Error("Meeting no longer exists");
            if (args.archived) archivedMeetings.add(Number(args.meetingId)); else archivedMeetings.delete(Number(args.meetingId));
            return null;
        }
    },
    "update_meeting_title": (input) => {
        const args = demoRecord(input);
        {
            const meeting = meetings.find(m => m.id === args.meetingId);
            if (!meeting) throw new Error("Meeting no longer exists");
            meeting.title = String(args.title).trim();
            return null;
        }
    },
    "get_meeting_import_status": (_input) => {
        return demoImportStatus;
    },
    "inspect_meeting_recordings": (input) => {
        const args = demoRecord(input);
        {
            const recordings: RecordingSource[] = (args.paths as string[]).map(path => {
                const start = new Date(Date.now() - (path.includes("part 1") ? 4 : 2) * HOUR).toISOString();
                return { path, name: path.split("/").pop() ?? "", duration_ms: 600_000, recorded_start: start,
                    recorded_end: new Date(Date.parse(start) + 600_000).toISOString(), timestamp_source: "Embedded recording timestamp (demo)",
                    file_created_at: null, file_modified_at: null, offset_ms: 0 };
            });
            return { recordings, errors: [] };
        }
    },
    "cancel_meeting_processing": (_input) => {
        {
            if (!cancelDemoImport) return false;
            cancelDemoImport(); return true;
        }
    },
    "import_meeting_recordings": (input) => {
        const args = demoRecord(input);
        {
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
                const preview = { title: args.title, model_id: "granite-speech-5", paragraphs: meetings[0].turns.map(t => ({start_ms:t.start_ms,end_ms:t.end_ms,text:t.text})), completed_ms:120000,total_ms:600000 };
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
    },
    "preview_meeting_transcript": (input) => {
        const turns = demoTranscriptTurns(demoRecord(input));
        if (!turns.length) throw "No transcript text was found. Paste the transcript or choose a .txt, .vtt or .srt file.";
        const path = demoRecord(input).path as string | null;
        return { format: turns.some(t => t.speaker_id !== "imported_1") ? "Speaker-labelled lines" : "Plain text",
            speakers: [...new Set(turns.map(t => t.speaker_name))], turns: turns.length, words: turns.reduce((n, t) => n + t.text.split(/\s+/).length, 0),
            duration_ms: turns[turns.length - 1].end_ms, file_name: path ? path.split("/").pop()!.replace(/\.[^.]+$/, "") : null,
            started_at: path ? new Date(Date.now() - 24 * HOUR).toISOString() : null };
    },
    "import_meeting_transcript": (input) => {
        const args = demoRecord(input);
        const turns = demoTranscriptTurns(args);
        if (!turns.length) throw "No transcript text was found. Paste the transcript or choose a .txt, .vtt or .srt file.";
        const id = nextId++;
        meetings.unshift({ ...meetings[1], id, session_id: `demo-transcript-${id}`, title: String(args.title ?? "Imported meeting"), platform: "Imported transcript", app_name: "Taurscribe", url: "",
            created_at: String(args.startedAt ?? new Date().toISOString()), duration_ms: turns[turns.length - 1].end_ms, summary: [], action_items: [], turns });
        emitDemo("meeting-processing-complete", { meeting_id: id, imported: true });
        return id;
    },
    "suggest_speaker_names": (_input) => {
        return [];
    },
    "set_ignored_meeting_sites": (input) => {
        const args = demoRecord(input);
        {
            const sites = [...new Set((args.sites as string[]).map(site => site.trim().toLowerCase()).filter(Boolean))];
            if (DEMO_CHAT && !demoCallIgnored && sites.includes("chatgpt.com")) {
                demoCallIgnored = true;
                emitDemo("meeting-ended", DEMO_CALL_INFO);
            }
            return sites;
        }
    },
    "scan_active_meetings": (_input) => {
        return DEMO_CHAT && !demoCallIgnored ? [DEMO_CALL_INFO] : [];
    },
    "get_meeting_detection_status": (_input) => {
        return DEMO_CALL && !demoCallIgnored
            ? { is_watching: true, supported: true, active_meetings: [DEMO_CALL_INFO] }
            : { is_watching: true, supported: true, active_meetings: [] };
    },
    "list_meetings": (input) => {
        const args = demoRecord(input);
            return meetings.filter(m => archivedMeetings.has(m.id) === !!args.archived).map((m) => ({
                id: m.id, session_id: m.session_id, title: m.title, platform: m.platform, app_name: m.app_name, url: m.url,
                created_at: m.created_at, duration_ms: m.duration_ms, category: m.category,
                speaker_count: new Set(m.turns.map((t) => t.speaker_id)).size,
                snippet_preview: m.turns[0]?.text ?? "", action_item_count: m.action_items.length, has_audio: true,
                origin_device: demoMeetingOrigin(m.id), archived: archivedMeetings.has(m.id),
            }));
    },
    "delete_meeting": (input) => {
        const args = demoRecord(input);
        { const at = meetings.findIndex((m) => m.id === args.meetingId); if (at >= 0) meetings.splice(at, 1); return null; }
    },
    "get_meeting_platform_counts": (_input) => {
        {
            const counts = new Map<string, number>();
            meetings.forEach((m) => counts.set(m.platform, (counts.get(m.platform) ?? 0) + 1));
            return [...counts].map(([platform, count]) => ({ platform, count }));
        }
    },
    "get_meeting_detail": (input) => {
        const args = demoRecord(input);
        {
            const m = meetings.find((x) => x.id === args.id || x.id === args.meetingId) ?? meetings[0];
            return {
                ...m, turns: m.turns.map(t => ({ ...t })), turn_ids: m.turns.map((_, i) => m.id * 100000 + i), transcription_model: "granite-speech-5", audio_path: m.id === 15 ? playbackSample : null, transcript_raw: m.turns.map((t) => `${t.speaker_name}: ${t.text}`).join("\n"),
                speaker_count: new Set(m.turns.map((t) => t.speaker_id)).size,
                origin_device: demoMeetingOrigin(m.id),
            };
        }
    },
    "rename_speaker": (input) => {
        const args = demoRecord(input);
        {
            const meeting = meetings.find(m => m.id === args.meetingId);
            if (!meeting) throw new Error("Meeting not found");
            const name = String(args.newName).trim();
            meeting.turns.forEach(turn => { if (turn.speaker_id === args.speakerId) turn.speaker_name = name; });
            return null;
        }
    },
    "trim_meeting": (input) => {
        const args = demoRecord(input);
        {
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
    },
    "rename_vault_speaker": (input) => {
        const args = demoRecord(input);
        {
            const person = vault.find(person => person.id === args.speakerId);
            if (!person) throw new Error("Speaker not found");
            person.name = String(args.newName).trim();
            meetings.forEach(meeting => meeting.turns.forEach(turn => { if (turn.speaker_id === person.id) turn.speaker_name = person.name; }));
            return null;
        }
    },
    "assign_meeting_turns": (input) => {
        const args = demoRecord(input);
        {
            const m = meetings.find(m => m.id === args.meetingId);
            if (!m) throw new Error("Meeting not found");
            const existing = m.turns.find(t => t.speaker_id === args.speakerId);
            const speaker = existing ?? { speaker_id: `manual_${Date.now()}`, speaker_name: String(args.newName ?? "") };
            m.turns.forEach((t, i) => { if (Array.isArray(args.turnIds) && args.turnIds.includes(m.id * 100000 + i)) { t.speaker_id = speaker.speaker_id; t.speaker_name = speaker.speaker_name; } });
            return null;
        }
    },
    "get_meeting_tags": (_input) => {
        return [];
    },
    "set_meeting_tags": (input) => {
        const args = demoRecord(input);
        return args.tags;
    },
    "list_speaker_vault": (_input) => {
        return vault;
    },
    "get_audio_source_mode": (_input) => {
        return "mic";
    },
    "get_auto_record_meetings": (_input) => {
        return false;
    },
    "get_speaker_match_threshold": (_input) => {
        return 0.6;
    },
    "get_meeting_continue_minutes": (_input) => {
        return 10;
    },
    "get_meeting_transcription_model": (_input) => {
        return demoMeetingModel;
    },
    "set_meeting_transcription_model": (input) => {
        const args = demoRecord(input);
        demoMeetingModel = (args.modelId as string | null) ?? null; return null;
    },
};

const demoSettings: Record<string, DemoCommand> = {
    "plugin:event|listen": (input) => {
        const args = demoRecord(input);
        {
            const ev = String(args.event);
            if (!listeners.has(ev)) listeners.set(ev, new Set());
            const handlers = listeners.get(ev);
            if (handlers) handlers.add(args.handler as number);
            return args.handler;
        }
    },
    "plugin:event|unlisten": (_input) => {
        return null;
    },
    "plugin:store|load": (_input) => {
        return 1;
    },
    "plugin:store|get": (input) => {
        const args = demoRecord(input);
        {
            const k = String(args.key);
            return [settings[k] ?? null, k in settings];
        }
    },
    "plugin:store|set": (input) => {
        const args = demoRecord(input);
        settings[String(args.key)] = args.value; return null;
    },
    "plugin:store|entries": (_input) => {
        return Object.entries(settings);
    },
    "plugin:autostart|is_enabled": (_input) => {
        return false;
    },
    "plugin:window|is_maximized": (_input) => {
        return false;
    },
    "plugin:window|is_fullscreen": (_input) => {
        return false;
    },
    "get_backend_info": (_input) => {
        return DEMO_WINDOWS ? "CUDA0" : "Metal (Apple M4)";
    },
    "get_platform": (_input) => {
        return DEMO_WINDOWS ? "windows" : "macos";
    },
    "is_apple_silicon": (_input) => {
        return !DEMO_WINDOWS;
    },
    "get_system_info": (_input) => {
        return { cpu_name: "Apple M4", cpu_cores: 10, ram_total_gb: 16, gpu_name: "Apple M4", cuda_available: false, vram_gb: null, backend_hint: "Metal" };
    },
    "check_microphone_permission": (_input) => {
        return "granted";
    },
    "check_meeting_permissions": (_input) => {
        return { microphone: "granted", system_audio: "granted" };
    },
    "request_system_audio_permission": (_input) => {
        return "granted";
    },
    "check_accessibility_permission": (_input) => {
        return true;
    },
    "check_input_monitoring_permission": (_input) => {
        return true;
    },
    "list_input_devices": (_input) => {
        return ["MacBook Air Microphone", "AirPods Pro"];
    },
    "get_active_input_device": (_input) => {
        return "MacBook Air Microphone";
    },
    "get_hotkey": (_input) => {
        return { keys: ["ControlLeft", DEMO_WINDOWS ? "MetaLeft" : "AltLeft"], mode: "hold" };
    },
    "get_download_status": (input) => {
        const args = demoRecord(input);
            return (args.modelIds as string[]).map((id) => ({ id, downloaded: INSTALLED.has(id), verified: INSTALLED.has(id), size_on_disk: INSTALLED.has(id) ? demoBytes(id) : 0 }));
    },
    "list_models": (_input) => {
        if (DEMO_NO_MODEL) return []; return [
            { id: "base.en-q5_1", display_name: "Base English (Q5_1)", file_name: "ggml-base.en-q5_1.bin", size_mb: 57, has_coreml: true },
            { id: "small.en-q5_1", display_name: "Small English (Q5_1)", file_name: "ggml-small.en-q5_1.bin", size_mb: 181, has_coreml: false },
        ];
    },
    "list_granite_models": (_input) => {
        if (DEMO_NO_MODEL) return []; return [{ id: "granite-speech-5", display_name: "Granite Speech 5", model_type: "gguf", size_mb: 948 }];
    },
    "list_cohere2_models": (_input) => {
        if (DEMO_NO_MODEL) return []; return [{ id: "cohere-transcribe-2.0-nano", display_name: "Cohere Transcribe 2 Nano", size_mb: 528 }];
    },
    "get_engine_selection_state": (_input) => {
            return { active_engine: "granite", selected_model_id: "granite-speech-5", loaded_engine: demoSpeechLoaded ? "granite" : null, loaded_model_id: demoSpeechLoaded ? "granite-speech-5" : null, backend: "Metal", engine_loading: false, can_unload_asr: !levelTimer, asr_models_loaded: demoSpeechLoaded };
    },
    "get_granite_status": (_input) => {
        return { loaded: demoSpeechLoaded, model_id: "granite-speech-5", model_type: "gguf", backend: "Metal" };
    },
    "get_cohere2_status": (_input) => {
        return { loaded: false, model_id: null, model_type: null, backend: "Metal" };
    },
    "get_current_model": (_input) => {
        return null;
    },
    "get_auto_unload_status": (_input) => {
        return { timeout_seconds: 1800, remaining_seconds: 1500, is_loaded: true, last_activity_epoch: Math.floor(now / 1000) };
    },
    "check_grammar_llm_available": (_input) => {
        return true;
    },
    "init_llm": (_input) => {
        return "FlowScribe (beta) ready";
    },
    "init_granite": (_input) => {
        demoSpeechLoaded = true; return ok("Granite Speech 5 loaded");
    },
    "init_cohere2": (_input) => {
        demoSpeechLoaded = true; return ok("Cohere Transcribe 2 Nano loaded");
    },
    "switch_model": (_input) => {
        demoSpeechLoaded = true; return ok("Granite Speech 5 loaded");
    },
    "unload_current_model": (_input) => {
        demoSpeechLoaded = false; return ok(null);
    },
    "type_text": (_input) => {
        return ok(null);
    },
    "plugin:dialog|save": (input) => {
        const args = demoRecord(input);
        {
            const options = args.options as { title?: string; defaultPath?: string } | undefined;
            if (options?.defaultPath?.endsWith(".taurscribe")) return `/Users/me/Documents/${options.defaultPath}`;
            return options?.title?.includes("clip") ? `/Users/me/Desktop/${options.defaultPath}` : null;
        }
    },
    "plugin:dialog|open": (input) => {
        const args = demoRecord(input);
        {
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
    },
    "play_ui_sound": (_input) => {
        return null;
    },
    "get_mcp_setup": (_input) => {
        return { command: "/Applications/Taurscribe.app/Contents/MacOS/taurscribe", args: ["mcp"] };
    },
    "get_gpu_report": (_input) => {
        return { primary: { name: "AMD Radeon RX 7800 XT", vendor: "amd" }, build_flavor: "vulkan", build_label: "Vulkan (Intel and other GPUs)", recommended_flavor: "amd", recommended_label: "AMD (ROCm)", better_build_available: true,
            preferred_device: "auto",
            compute_devices: DEMO_DEVICES };
    },
    "set_compute_device": (_input) => {
        return null;
    },
    "get_my_voice": (_input) => {
        return demoVoice;
    },
    "stop_my_voice": (_input) => {
        demoVoiceStop = true; return null;
    },
    "record_my_voice": (_input) => {
        {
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
    },
    "rehearse_chips": (_input) => {
        demoRehearsalStopped = false;
        return demoRehearsal(emitDemo, () => demoRehearsalStopped);
    },
    "stop_chip_rehearsal": (_input) => {
        demoRehearsalStopped = true; return null;
    },
    "benchmark_compute_devices": (input) => {
        const args = demoRecord(input);
            return new Promise((r) => setTimeout(r, 1200)).then(() => ({ ok: true, data: { ...DEMO_SPEEDS, include_flowscribe: !!args?.includeFlowscribe } }));
    },
    "benchmark_speech_models": async (input) => {
        // M-series numbers from our own runs; each model takes a moment.
        const numbers: Record<string, [number, number, number]> = {
            "granite-speech-5": [900, 80, 137], "cohere-transcribe-2.0-nano": [1500, 102, 83], "cohere-transcribe-2.0": [3200, 350, 32],
        };
        const ids = (demoRecord(input)?.modelIds as string[] | undefined) ?? [];
        const results = [];
        for (const [index, id] of ids.entries()) {
            for (const stage of ["loading", "dictation", "long", "done"]) {
                emitDemo("speech-benchmark-progress", { model_id: id, stage, index, total: ids.length });
                await new Promise((r) => setTimeout(r, 400));
            }
            const [load_ms, dictation_ms, realtime_factor] = numbers[id] ?? [1200, 600, 20];
            results.push({ model_id: id, engine: id.startsWith("granite") ? "granite" : id.startsWith("cohere") ? "cohere2" : "whisper",
                backend: "MTL0", load_ms, dictation_ms, realtime_factor, wer: 0, error: null });
        }
        return { ok: true, data: results, error: null };
    },
    "cli_install_status": (_input) => {
        return { installed: false, location: "/usr/local/bin/taurscribe", note: null, managed: false };
    },
    "cli_ui_ready": (_input) => {
        return null;
    },
    "get_storage_breakdown": (_input) => {
        return {
            app_bytes: 221e6,
            models_bytes: [...INSTALLED].reduce((sum, id) => sum + demoBytes(id), 0) + 190e6,
            recordings_bytes: 1.84e9,
            data_bytes: 46e6,
        };
    },
    "get_storage_locations": (_input) => {
        return [
            { area: "models", path: "/Users/me/Library/Application Support/Taurscribe/models", default_path: "/Users/me/Library/Application Support/Taurscribe/models", is_custom: false, is_other_drive: false, is_removable: false, available: true, used_bytes: 4.2e9, free_bytes: 212e9, drive_name: "Macintosh HD" },
            { area: "recordings", path: "/Users/me/Library/Application Support/Taurscribe/meetings", default_path: "/Users/me/Library/Application Support/Taurscribe/meetings", is_custom: false, is_other_drive: false, is_removable: false, available: true, used_bytes: 184e6, free_bytes: 212e9, drive_name: "Macintosh HD" },
        ];
    },
};

function handle(cmd: string, input: unknown = {}): unknown {
    const command = demoLibrary[cmd] ?? demoSync[cmd] ?? demoMeetings[cmd] ?? demoSettings[cmd];
    return command ? command(input) : null;
}

type SyncReport = {
    exported: number; imported: number; updated: number; removed: number; conflicts: number;
    problems: string[]; changed_ids: number[]; removed_ids: number[];
    dictations_received: number; changed_dictations: boolean;
};

let syncStatus: {
    folder: string | null; include_audio: boolean; running: boolean; last_sync: string | null;
    last_error: string | null; last_report: SyncReport | null; device: string; device_id: string;
    devices: { id: string; name: string; platform: string; color?: string | null }[];
} = { folder: null, include_audio: true, running: false, last_sync: null,
    last_error: null, last_report: null, device: "Abdullah's MacBook Air", device_id: "d-air",
    devices: [
        { id: "d-air", name: "Abdullah's MacBook Air", platform: "macos" },
        { id: "d-mini", name: "Mac mini", platform: "macos" },
        { id: "d-win", name: "Abdullah's Windows Desktop With A Long Name (RTX 5070)", platform: "windows" },
    ] };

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
        invoke: async (cmd: string, args?: unknown) => {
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
    demoApi = { emit: emitDemo };
    w.demo = demoApi;
}
