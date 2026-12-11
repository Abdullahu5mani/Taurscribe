/** What `preview_meeting_transcript` found in a pasted or chosen transcript. */
export interface TranscriptPreview {
  format: string;
  speakers: string[];
  turns: number;
  words: number;
  duration_ms: number;
  /** The file's name without its extension. */
  file_name: string | null;
  /** When the meeting probably began (RFC 3339), from the file's time. */
  started_at: string | null;
}

/** Files the transcript picker offers: exports from Otter, Zoom, Teams and Meet. */
export const TRANSCRIPT_EXTENSIONS = ["txt", "vtt", "srt", "md"];

const pad = (n: number) => String(n).padStart(2, "0");

/** A date as a `datetime-local` input value, in local time. */
export function toLocalDateTimeInput(date: Date): string {
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

/** A `datetime-local` value (local time) as RFC 3339, or null when blank or invalid. */
export function localDateTimeToIso(value: string): string | null {
  if (!value.trim()) return null;
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? null : date.toISOString();
}

const plural = (n: number, word: string) => `${n.toLocaleString()} ${word}${n === 1 ? "" : "s"}`;

function length(ms: number): string {
  const minutes = Math.round(ms / 60_000);
  if (minutes < 1) return "under a minute";
  return minutes < 60 ? `about ${minutes} min` : `about ${Math.floor(minutes / 60)} h ${pad(minutes % 60)} min`;
}

/** "WebVTT captions · 4 speakers, 132 turns · about 32 min". */
export function transcriptPreviewSummary(preview: TranscriptPreview): string {
  return `${preview.format} · ${plural(preview.speakers.length, "speaker")}, ${plural(preview.turns, "turn")} detected · ${length(preview.duration_ms)}`;
}

/** The speakers' names, the first few then how many more. */
export function speakerList(speakers: string[], shown = 4): string {
  const extra = speakers.length - shown;
  return extra > 0 ? `${speakers.slice(0, shown).join(", ")} and ${extra} more` : speakers.join(", ");
}
