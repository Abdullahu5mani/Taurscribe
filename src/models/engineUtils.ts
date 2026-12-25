import { ENGINE_LABEL, RETIRED_ENGINE_LABEL, type EngineId } from "../shared/types/engine";

/**
 * How a model id is read. Engine prefixes select an engine. Filename stems
 * (`ggml`, `distil`) and display-only families (the old `cohere-speech` ids,
 * and the retired Qwen3-ASR and Parakeet ids old history still names) only
 * supply a label — they are not catalog ids a switch loads.
 * Granite is first so `granite-tdt-…` stays Granite; the token row is what makes
 * any other `tdt` / `ctc` / `nemotron` id read as Parakeet.
 */
const MODEL_ID_RULES: {
    matches: (id: string) => boolean;
    /** Set only for a prefix the original id must start with, so "Granite-…" stays unlabeled as an engine. */
    prefix?: string;
    engine: EngineId | null;
    label: string;
}[] = [
    { matches: (id) => id.startsWith("granite"), prefix: "granite", engine: "granite", label: ENGINE_LABEL.granite },
    { matches: (id) => id.startsWith("cohere-transcribe"), prefix: "cohere-transcribe", engine: "cohere2", label: ENGINE_LABEL.cohere2 },
    { matches: (id) => id.startsWith("parakeet") || id.includes("nemotron") || id.includes("tdt") || id.includes("ctc"), engine: null, label: RETIRED_ENGINE_LABEL.parakeet },
    { matches: (id) => id.startsWith("qwen"), engine: null, label: RETIRED_ENGINE_LABEL.qwen3 },
    { matches: (id) => id.startsWith("whisper"), prefix: "whisper", engine: "whisper", label: ENGINE_LABEL.whisper },
    { matches: (id) => id.startsWith("ggml") || id.startsWith("distil"), engine: null, label: ENGINE_LABEL.whisper },
    // Older `cohere` ids (`cohere-speech-…`) are not Cohere Transcribe: a label only.
    { matches: (id) => id.startsWith("cohere"), engine: null, label: "Cohere" },
];

/** One pass: the engine a switch can load, and the label the id is shown by. */
export function classifyModelId(id: string): { engine: EngineId | null; label: string | null } {
    const lower = id.toLowerCase();
    let engine: EngineId | null = null;
    let label: string | null = null;
    for (const rule of MODEL_ID_RULES) {
        if (!rule.matches(lower)) continue;
        if (label === null) label = rule.label;
        if (engine === null && rule.engine && rule.prefix && id.startsWith(rule.prefix)) engine = rule.engine;
    }
    return { engine, label };
}

/**
 * Maps a model ID to the engine that owns it, by prefix convention.
 * The only id-to-engine branch: filename stems and display-only families stay null.
 */
export function getEngineForModelId(id: string): EngineId | null {
    return classifyModelId(id).engine;
}

/**
 * The id `list_models` and the Whisper loader use ("tiny.en", "large-v3-turbo-q5_0")
 * for a Settings catalog id ("whisper-tiny-en", "whisper-large-v3-turbo-q5_0").
 * Ids already in list form are returned unchanged; CoreML encoder downloads
 * are not loadable models and give null.
 */
export function whisperListId(id: string): string | null {
    if (!id.startsWith("whisper-")) return id;
    if (id.endsWith("-coreml")) return null;
    return id.slice("whisper-".length).replace(/-en(?=$|-q)/, ".en");
}

/** The Settings catalog id for a Whisper list id (the inverse of `whisperListId`). */
export function whisperCatalogId(listId: string): string {
    return listId.startsWith("whisper-") ? listId : `whisper-${listId.replace(/\./g, "-")}`;
}
