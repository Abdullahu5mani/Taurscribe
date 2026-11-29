/** How a file transcript was added. Older rows have none. */
export type FileImportMethod = "drop" | "picker" | "meeting";

export type HistoryKind = "dictation" | "file";

export interface TranscriptRecord {
  id: number;
  created_at: string;
  transcript: string;
  engine: string;
  duration_ms: number | null;
  grammar_llm_used: boolean;
  processing_time_ms: number | null;
  audio_source: string | null;
  kind?: HistoryKind;
  source_path?: string | null;
  original_transcript?: string | null;
  cleaned_transcript?: string | null;
  review_audio_path?: string | null;
  profile_name?: string | null;
  /** The computer that made it (sync folder device id); null = this computer. */
  origin_device?: string | null;
  model_id?: string | null;
  import_method?: FileImportMethod | null;
  /** The Files job that saved this entry, so Files can show it once. */
  job_id?: string | null;
  /** A file entry's name as the user renamed it. */
  display_name?: string | null;
  /** Kept, but listed only in the Archived view. */
  archived?: boolean;
}

/**
 * The fields Files reads off a history row. `import_method` and `kind` are the
 * values Files branches on; the rest of `TranscriptRecord` stays on the full row.
 */
export type FileHistoryRecord = Required<Pick<TranscriptRecord,
  "id" | "created_at" | "transcript" | "engine" | "model_id" | "audio_source" | "source_path" | "import_method" | "duration_ms" | "processing_time_ms" | "grammar_llm_used" | "kind"
>> & Pick<TranscriptRecord, "job_id" | "display_name">;

/** What `save_transcript_history` is called with, from Files and from a dictation retry. */
export interface SaveTranscriptHistoryArgs {
  transcript: string;
  engine: string;
  durationMs: number | null;
  grammarLlmUsed: boolean;
  processingTimeMs: number | null;
  modelId: string | null;
  audioSource: string | null;
  sourcePath?: string;
  importMethod?: FileImportMethod;
  completedAt?: string | null;
  /** Sent only when the Files job has an id. */
  jobId?: string;
  originalTranscript?: string;
}
