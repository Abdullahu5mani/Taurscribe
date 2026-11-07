export interface TranscriptRecord {
  id: number;
  created_at: string;
  transcript: string;
  engine: string;
  duration_ms: number | null;
  grammar_llm_used: boolean;
  processing_time_ms: number | null;
  audio_source: string | null;
  kind?: "dictation" | "file";
  source_path?: string | null;
  original_transcript?: string | null;
  cleaned_transcript?: string | null;
  review_audio_path?: string | null;
  profile_name?: string | null;
  /** The computer that made it (sync folder device id); null = this computer. */
  origin_device?: string | null;
  model_id?: string | null;
  import_method?: string | null;
  /** The Files job that saved this entry, so Files can show it once. */
  job_id?: string | null;
  /** A file entry's name as the user renamed it. */
  display_name?: string | null;
}
