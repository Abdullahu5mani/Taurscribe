import { invoke } from "@tauri-apps/api/core";
import type { FileImportMethod, SaveTranscriptHistoryArgs } from "../shared/types/transcript";

interface CompletedFile {
    id?: string;
    path: string;
    transcript: string;
    engine: string;
    modelId?: string | null;
    audioDurationMs?: number;
    processingTimeMs?: number;
    importMethod: FileImportMethod;
    completedAt?: string;
}

/** Only text and metadata go to history; the source audio is never copied. */
export async function saveFileHistory(item: CompletedFile): Promise<void> {
    if (!item.transcript.trim()) return;
    const args: SaveTranscriptHistoryArgs = {
        transcript: item.transcript,
        engine: item.engine,
        durationMs: item.audioDurationMs ?? null,
        grammarLlmUsed: false,
        processingTimeMs: item.processingTimeMs ?? null,
        modelId: item.modelId ?? null,
        audioSource: item.path.split(/[\\/]/).pop() ?? item.path,
        sourcePath: item.path,
        importMethod: item.importMethod,
        completedAt: item.completedAt ?? null,
    };
    if (item.id) args.jobId = item.id;
    await invoke("save_transcript_history", { ...args });
}

export function importMethodLabel(method: FileImportMethod | null): string {
    switch (method) {
        case "drop": return "Dragged and dropped";
        case "picker": return "Selected with file picker";
        case "meeting": return "Moved from Meetings";
        default: return "Unknown (older entry)";
    }
}
