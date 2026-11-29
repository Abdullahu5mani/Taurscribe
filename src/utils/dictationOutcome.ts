// Steps after a dictation is transcribed that need none of the recording
// hook's state: storing the final text in history and wording the notices.
import { invoke } from "@tauri-apps/api/core";
import type { RecordingOutcome, SessionNotice } from "../types/session";
import type { SaveTranscriptHistoryArgs } from "../types/transcript";
import { log } from "./log";

export interface FinalText {
  outcome: RecordingOutcome;
  /** After dictionary, grammar and snippets. */
  text: string;
  grammarApplied: boolean;
  processingTimeMs: number;
  durationMs: number;
  engine: string;
  modelId: string | null;
  profileName?: string;
}

export interface HistoryResult {
  /** Why history is incomplete, or null when everything was stored. */
  error: string | null;
  title: string;
  /** A history row was written or updated. */
  saved: boolean;
}

/**
 * The backend saved the recognized text before deleting the recording; store
 * the final text in the same entry. If the backend could not save it, try once
 * more, and otherwise say so: the recording was kept.
 */
export async function storeFinalText(final: FinalText): Promise<HistoryResult> {
  const { outcome } = final;
  if (outcome.history.status === "saved") {
    const result: HistoryResult = { error: null, title: "Final edits not saved to history", saved: true };
    try {
      await invoke("update_transcript_history", {
        id: outcome.history.id,
        transcript: final.text,
        grammarLlmUsed: final.grammarApplied,
        processingTimeMs: final.processingTimeMs,
      });
    } catch (e) {
      log.warn("Failed to update transcript history (the recognized text is saved):", e);
      result.error = "The recognized text is saved, but the final edits could not be stored in history.";
    }
    if (final.profileName) {
      try {
        await invoke("set_transcript_profile", { id: outcome.history.id, name: final.profileName });
      } catch (error) {
        log.warn("Failed to save the dictation profile label:", error);
        if (!result.error) {
          result.error = "Your transcript is saved, but its app profile label could not be stored.";
          result.title = "Profile label not saved";
        }
      }
    }
    return result;
  }
  if (outcome.history.status === "not_saved") {
    try {
      const args: SaveTranscriptHistoryArgs = {
        transcript: final.text,
        originalTranscript: outcome.transcript,
        engine: final.engine,
        durationMs: final.durationMs,
        grammarLlmUsed: final.grammarApplied,
        processingTimeMs: final.processingTimeMs,
        modelId: final.modelId,
        audioSource: "microphone",
      };
      await invoke("save_transcript_history", { ...args });
      return { error: null, title: "Transcript not saved to history", saved: true };
    } catch (e) {
      log.warn("Failed to save transcript history:", e);
      const kept = outcome.history.recording_path ? ` The recording is kept at ${outcome.history.recording_path}.` : "";
      return { error: `It couldn't be saved to history (${outcome.history.error}).${kept}`, title: "Transcript not saved to history", saved: false };
    }
  }
  return { error: null, title: "", saved: false };
}

/** One notice for what went wrong after the text was ready, most serious first. */
export function afterTextNotice(history: HistoryResult, capture: SessionNotice | null, grammar: SessionNotice | null): SessionNotice | null {
  if (history.error) {
    return {
      level: "warning", code: "history_not_saved", title: history.title,
      message: [history.error, capture?.message, grammar?.message].filter(Boolean).join(" "), sticky: true,
    };
  }
  if (capture) return { ...capture, message: [capture.message, grammar?.message].filter(Boolean).join(" ") };
  return grammar;
}

/** The header line and notice code for a paste the target app refused. */
export function pasteFailure(pasteError: string): { message: string; code: SessionNotice["code"] } {
  if (pasteError.includes("secure_input")) {
    return { message: "Couldn't paste — a password field has locked keyboard input", code: "paste_blocked_secure_input" };
  }
  if (pasteError.includes("console")) {
    return { message: "Couldn't paste — right-click → Paste in console windows", code: "paste_blocked_console" };
  }
  return { message: "Couldn't paste — transcript is shown above", code: "paste_failed" };
}

/** `text` cut to 60 characters for the overlay and tray. */
export function preview(text: string): string {
  return text.slice(0, 60) + (text.length > 60 ? "…" : "");
}
