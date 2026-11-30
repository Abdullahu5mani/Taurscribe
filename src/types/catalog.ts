/** A model Settings can download. The list itself lives in modelCatalog.json. */
export interface DownloadableModel {
    id: string;
    name: string;
    type: "Whisper" | "Granite" | "LLM" | "CoreML" | "Cohere" | "Speaker" | "Audio";
    size: string;
    description: string;
    /** The plain name shown first in Settings ("Cohere Transcribe 2 Nano", "Clean up my dictation"); `name` is the exact one. */
    friendlyName?: string;
    /** One line on what the model is good for, without jargon. */
    tagline?: string;
    /** Exact model, build, runtime and licence, shown under "Details". */
    details?: string;
    downloaded: boolean;
    verified?: boolean;
    macosOnly?: boolean;
    /** Hide unless running on Windows (e.g. NVIDIA CUDA-only download). */
    windowsOnly?: boolean;
    /**
     * Full-precision Whisper model whose download bundles the CoreML ANE
     * encoder (ggml-{stem}-encoder.mlmodelc) on Apple Silicon. The UI shows
     * an "⚡ ANE Accelerated" badge for these when running on Apple Silicon.
     */
    aneCapable?: boolean;
    /** Shown with a "Beta" badge: works, but still being evaluated. */
    beta?: boolean;
    /** No longer offered: shown only when downloaded, under "Older models", so it can be deleted. */
    retired?: boolean;
    /** The build for Apple Silicon Macs only. */
    appleSiliconOnly?: boolean;
    /** The build for every machine except Apple Silicon Macs. */
    notAppleSilicon?: boolean;
}

export interface DownloadProgress {
    bytes: number;
    total: number;
    status: string;
    current_file?: number;
    total_files?: number;
    error?: string;
}
