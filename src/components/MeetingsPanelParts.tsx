// Pieces of the Meetings panel that need none of its state: platform colours,
// file names, initials, date groups, search highlighting and the live meters.
import type React from "react";
import { IconMic, IconVideo } from "./Icons";
import { isPlaceholderName } from "./SpeakerNamingDialog";
import { levelToPercent } from "../utils/audioLevel";
import { useDualLevels } from "../hooks/useDualLevels";

export const PLATFORM_META: Record<string, { label: string; color: string; bg: string; border: string }> = {
  "Google Meet": { label: "Google Meet", color: "#10b981", bg: "rgba(16, 185, 129, 0.14)", border: "rgba(16, 185, 129, 0.3)" },
  "Zoom": { label: "Zoom", color: "#3b82f6", bg: "rgba(59, 130, 246, 0.14)", border: "rgba(59, 130, 246, 0.3)" },
  "Microsoft Teams": { label: "Teams", color: "#8b5cf6", bg: "rgba(139, 92, 246, 0.14)", border: "rgba(139, 92, 246, 0.3)" },
  "Slack": { label: "Slack", color: "#f59e0b", bg: "rgba(245, 158, 11, 0.14)", border: "rgba(245, 158, 11, 0.3)" },
  "Webex": { label: "Webex", color: "#06b6d4", bg: "rgba(6, 182, 212, 0.14)", border: "rgba(6, 182, 212, 0.3)" },
  "Discord": { label: "Discord", color: "#6366f1", bg: "rgba(99, 102, 241, 0.14)", border: "rgba(99, 102, 241, 0.3)" },
  "Direct Audio": { label: "Direct Audio", color: "#ec4899", bg: "rgba(236, 72, 153, 0.14)", border: "rgba(236, 72, 153, 0.3)" },
  "In person": { label: "In person", color: "#14b8a6", bg: "rgba(20, 184, 166, 0.14)", border: "rgba(20, 184, 166, 0.3)" },
};

// Meetings are saved under the detector's platform keys ("meet", "zoom", …).
const PLATFORM_KEY_NAMES: Record<string, string> = {
  meet: "Google Meet",
  zoom: "Zoom",
  teams: "Microsoft Teams",
  slack: "Slack",
  webex: "Webex",
  discord: "Discord",
};

export function getPlatformMeta(plat: string) {
  return (
    PLATFORM_META[plat] || PLATFORM_META[PLATFORM_KEY_NAMES[plat.toLowerCase()] ?? ""] || {
      // An id like "in_person" reads as "In person".
      label: plat.replace(/[_-]+/g, " ").replace(/^\w/, c => c.toUpperCase()),
      color: "#94a3b8",
      bg: "rgba(148, 163, 184, 0.14)",
      border: "rgba(148, 163, 184, 0.3)",
    }
  );
}

/** What `get_meeting_import_status` reports about meeting processing. */
export interface MeetingImportStatus {
  running?: boolean;
  title: string;
  platform: string;
  startedAt: number;
  stage?: string;
  job_id?: string;
  error?: string | null;
  queued_recordings?: { job_id: string; title: string }[];
  preview?: { title: string; model_id?: string; paragraphs: { start_ms: number; end_ms: number; text: string }[]; completed_ms: number; total_ms: number } | null;
}

/** A safe download name for a meeting's notes ("Budget: Q3/Q4" → "Budget_Q3_Q4_transcript.md"). */
export function exportFileName(title: string, format: "markdown" | "text" | "json"): string {
  // Control characters are invalid in file names, so matching them is the point.
  // eslint-disable-next-line no-control-regex
  const base = title.replace(/[\\/:*?"<>|\u0000-\u001f]+/g, " ").trim().replace(/\s+/g, "_") || "meeting";
  return `${base}_transcript.${format === "markdown" ? "md" : format === "json" ? "json" : "txt"}`;
}

/** Speaker colours cycle through six tones; "You" is always tone 0. */
export const SPEAKER_TONE_COUNT = 6;

export function speakerInitials(name: string): string {
  const trimmed = name.trim();
  const words = trimmed.split(/\s+/).filter(Boolean);
  if (words.length === 0) return "?";
  const numbered = trimmed.match(/^speaker\s*(\d+)$/i);
  if (numbered) return `S${numbered[1]}`;
  // By code point, not UTF-16 unit: indexing split emoji and other characters
  // outside the BMP in half and showed a broken glyph.
  const chars = (word: string) => Array.from(word);
  const first = chars(words[0]);
  return (words.length === 1 ? first.slice(0, 2).join("") : first[0] + chars(words[words.length - 1])[0]).toUpperCase();
}

/** "Today", "Yesterday", "This week", or the month, for the library's date headers. */
export function dayBucket(iso: string, now: Date = new Date()): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "Earlier";
  const startOfDay = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((startOfDay(now) - startOfDay(d)) / 86_400_000);
  if (days <= 0) return "Today";
  if (days === 1) return "Yesterday";
  if (days < 7) return "This week";
  return d.toLocaleDateString(undefined, { month: "long", year: d.getFullYear() === now.getFullYear() ? undefined : "numeric" });
}

/** Wraps case-insensitive matches of `query` in <mark>; returns the plain text when there is no query. */
export function highlightMatches(text: string, query: string, start = 0, end = text.length): React.ReactNode {
  const q = query.trim();
  if (!q) return text.slice(start, end);
  const lower = text.toLowerCase(), needle = q.toLowerCase();
  const out: React.ReactNode[] = [];
  let from = start;
  for (let found = lower.indexOf(needle); found !== -1 && found < end; found = lower.indexOf(needle, found + needle.length)) {
    if (found + needle.length <= start) continue;
    const at = Math.max(start, found), stop = Math.min(end, found + needle.length);
    if (at > from) out.push(text.slice(from, at));
    out.push(<mark key={at}>{text.slice(at, stop)}</mark>);
    from = stop;
  }
  if (from < end) out.push(text.slice(from, end));
  return out;
}



/** Speakers the naming dialog walks through: everyone but you and background
 * noise, unnamed first, in the order they first spoke. */
export function namingCandidates(turns: { speaker_id: string; speaker_name: string; channel?: number }[], onlyUnnamed: boolean) {
  const seen = new Map<string, { speaker_id: string; name: string }>();
  for (const turn of turns) {
    if (turn.speaker_id === "background" || turn.channel === 0 || seen.has(turn.speaker_id)) continue;
    if (turn.speaker_name.trim().toLowerCase() === "you") continue;
    seen.set(turn.speaker_id, { speaker_id: turn.speaker_id, name: turn.speaker_name.trim() || "Unknown" });
  }
  const all = [...seen.values()];
  const unnamed = all.filter(s => isPlaceholderName(s.name));
  return onlyUnnamed ? unnamed : [...unnamed, ...all.filter(s => !isPlaceholderName(s.name))];
}

// A channel louder than this counts as someone talking on it.
export const SPEAKING_PERCENT = 35;

/** "You" and "Callers" level meters; re-render on their own at the 20 Hz level rate. */
export function MeetingLiveMeters() {
  const levels = useDualLevels(true);
  const meters = [["You", levelToPercent(levels.mic), <IconMic key="mic" size={12} />], ["Callers", levelToPercent(levels.system), <IconVideo key="sys" size={12} />]] as const;
  return (
    <div className="meeting-live-meters" aria-label="Who is speaking">
      {meters.map(([who, pct, icon]) => (
        <span id={`meetings-panel-span-1-${who}`} data-testid={`meetings-panel-span-1-${who}`} key={who} className={`meeting-live-who${pct >= SPEAKING_PERCENT ? " is-speaking" : ""}`}
          role="meter" aria-label={who === "You" ? "Microphone audio level" : "Call audio level"}
          aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct} aria-valuetext={`${pct}%`}>
          {icon}
          <span>{who}</span>
          <span className="meeting-live-who-track" aria-hidden="true"><span style={{ width: `${pct}%` }} /></span>
        </span>
      ))}
    </div>
  );
}
