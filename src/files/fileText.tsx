import { formatModelDisplay } from "../models/modelDisplay";
import { MODELS } from "../settings/types";
import type { FileHistoryRecord } from "../shared/types/fileHistory";
import type { LibraryHit } from "../shared/LibrarySearch";
import type { FileItem } from "./fileTypes";

const PHASE_LABELS: Record<string, string> = {
    "paused by user": "Paused — press Resume to continue",
    paused: "Paused for recording — resumes automatically",
    "loading model": "Loading model…",
    waiting: "Waiting…",
    done: "Finishing…",
    finalizing: "Finishing…",
    cancelled: "Cancelling…",
    resampling: "Converting audio to 16 kHz mono…",
    "detecting speech": "Finding speech…",
};

export function phaseLabel(item: FileItem) {
    if (!item.phase || item.phase === "decoding") return "Decoding…";
    return PHASE_LABELS[item.phase] ?? "Transcribing…";
}

export type StepState = "complete" | "active" | "paused" | "stopped" | "pending";

export function stepState(item: FileItem, key: string): StepState {
    const complete = key === "save"
        ? item.status === "done" && !item.historySaving && !item.historyError
        : item.status === "done" || !!item.stepsCompleted?.includes(key);
    if (complete) return "complete";
    const active = key === "save" ? !!item.historySaving : !!item.stepsStarted?.includes(key) && !complete;
    if (!active) return "pending";
    if (item.phase === "paused" || item.phase === "paused by user") return "paused";
    if (item.status === "error" || item.status === "cancelled") return "stopped";
    return "active";
}

export function stepGlyph(state: StepState) {
    if (state === "complete") return "✓";
    if (state === "active" || state === "paused" || state === "stopped") return "◉";
    return "○";
}

export function stepCaption(state: StepState) {
    if (state === "complete") return "Done";
    if (state === "active") return "In progress";
    if (state === "paused") return "Paused";
    if (state === "stopped") return "Stopped";
    return "Waiting";
}

export function formatDuration(ms: number) {
    const s = Math.round(ms / 1000);
    if (s < 60) return `${s}s`;
    const m = Math.floor(s / 60);
    const rem = s % 60;
    return rem > 0 ? `${m}m ${rem}s` : `${m}m`;
}

/** The model's plain name: "Granite Speech 5", "Cohere Transcribe 2 Nano", "Whisper Small". */
export function engineLabel(engine: string, modelId?: string | null) {
    const listed = modelId ? MODELS.find(model => model.id === modelId)?.name : undefined;
    if (listed) {
        // Size, precision and licence notes in brackets are for Settings, not here.
        const plain = listed.replace(/\s*\([^)]*\)\s*$/, "").trim();
        return modelId!.startsWith("whisper-") && !/^whisper\b/i.test(plain) ? `Whisper ${plain}` : plain;
    }
    const base = engine === "granite" ? "Granite"
        : engine === "cohere2" ? "Cohere Transcribe"
        // Retired engines, still named by older history.
        : engine === "parakeet" ? "Parakeet"
        : engine === "qwen3" ? "Qwen3-ASR"
        : "Whisper";
    const variant = formatModelDisplay(modelId ?? null);
    return variant ? `${base} · ${variant}` : base;
}

/** "transcribed 20× faster than real time" (null when either time is missing). */
export function speedPhrase(audioDurationMs: number, processingTimeMs: number) {
    if (!Number.isFinite(audioDurationMs) || !Number.isFinite(processingTimeMs) || audioDurationMs <= 0 || processingTimeMs <= 0) return null;
    const ratio = audioDurationMs / processingTimeMs;
    if (ratio >= 1.05) return `transcribed ${ratio >= 10 ? Math.round(ratio) : Number(ratio.toFixed(1))}× faster than real time`;
    if (ratio > 0.95) return "transcribed in about real time";
    return `transcribed at ${ratio < 0.1 ? "under 0.1" : ratio.toFixed(1)}× real time`;
}

export function formatRealtime(audioDurationMs: number, processingTimeMs: number) {
    if (!Number.isFinite(audioDurationMs) || !Number.isFinite(processingTimeMs) || audioDurationMs <= 0 || processingTimeMs <= 0) return null;
    const ratio = audioDurationMs / processingTimeMs;
    return ratio < 0.1 ? '<0.1×' : `${ratio.toFixed(1)}×`;
}

export function backendLabel(backend?: string) {
    return backend ? ` · ${backend.replace(/^(CUDA|Vulkan|ROCm)\d+$/i, "$1").replace(/^MTL\d+$/, "Metal")}` : "";
}

export function stripExt(name: string) {
    return name.replace(/\.[^.\\/]+$/, "");
}

export function dayLabel(iso: string) {
    const day = new Date(iso); const today = new Date();
    const start = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
    const days = Math.round((start(today) - start(day)) / 86_400_000);
    if (days <= 0) return "Today";
    if (days === 1) return "Yesterday";
    if (days < 7) return day.toLocaleDateString(undefined, { weekday: "long" });
    return day.toLocaleDateString(undefined, { month: "long", day: "numeric", ...(day.getFullYear() !== today.getFullYear() ? { year: "numeric" } : {}) });
}

/** File-row snippet: 40 characters before the hit, 140 characters long. Search keeps its own longer window. */
export function passage(text: string, query: string) {
    const at = text.toLocaleLowerCase().indexOf(query.trim().toLocaleLowerCase());
    const start = Math.max(0, at - 40);
    return `${start ? "…" : ""}${text.slice(start, start + 140)}${start + 140 < text.length ? "…" : ""}`;
}

/** Marks every occurrence of `query` in `text`. */
export function highlight(text: string, query: string): React.ReactNode {
    const needle = query.trim();
    if (!needle) return text;
    const lower = text.toLocaleLowerCase(), target = needle.toLocaleLowerCase();
    const parts: React.ReactNode[] = [];
    let from = 0;
    for (let at = lower.indexOf(target); at >= 0; at = lower.indexOf(target, from)) {
        if (at > from) parts.push(text.slice(from, at));
        parts.push(<mark key={at}>{text.slice(at, at + needle.length)}</mark>);
        from = at + needle.length;
    }
    if (from < text.length) parts.push(text.slice(from));
    return parts;
}

export function fileHitStub(hit: LibraryHit): FileHistoryRecord {
    return {
        id: hit.id,
        created_at: hit.created_at,
        transcript: hit.text,
        engine: "",
        model_id: null,
        audio_source: null,
        display_name: hit.title,
        source_path: null,
        import_method: null,
        duration_ms: null,
        processing_time_ms: null,
        grammar_llm_used: false,
        kind: "file",
    };
}
