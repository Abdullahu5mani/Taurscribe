import { useCallback, useEffect, useRef } from "react";
import type { MeetingInfo } from "../components/MeetingHeaderPill";
import type { DownloadableModel, DownloadProgress } from "../components/settings/types";
import type { SessionNotice } from "../types/session";
import { setTrayMeeting, setTrayState } from "../utils/tray";

interface TraySyncInputs {
  /** The call being recorded (kept through a short detector gap), else the detected one. */
  meeting: MeetingInfo | null;
  callEnded: boolean;
  activeMeeting: MeetingInfo | null;
  isRecording: boolean;
  isPaused: boolean;
  isProcessingTranscript: boolean;
  isFileTranscribing: boolean;
  notice: SessionNotice | null;
  downloadProgress: Record<string, DownloadProgress>;
  settingsModels: DownloadableModel[];
}

/**
 * Keeps the tray icon, tooltip and menu in step with the app: recording and
 * pause, errors, model downloads and background file transcription.
 */
export function useTraySync({
  meeting, callEnded, activeMeeting, isRecording, isPaused, isProcessingTranscript,
  isFileTranscribing, notice, downloadProgress, settingsModels,
}: TraySyncInputs) {
  // Sync active meeting state with system tray & menu bar
  // While a stopped recording is processing, useRecording owns the tray (it shows
  // what is being processed); this sync resumes when processing ends.
  // Declared first: the meeting sync below reads what downloads and files show.
  const trayDownloadRef = useRef<string | null>(null);
  const fileTrayActiveRef = useRef(false);
  // With nothing recording: a file being transcribed, else a download, else Ready.
  const showIdleTray = useCallback((m: MeetingInfo | null) => {
    if (isFileTranscribing) void setTrayState("processing_file");
    else if (trayDownloadRef.current !== null) void setTrayState("downloading", m, trayDownloadRef.current);
    else void setTrayState("ready", m);
  }, [isFileTranscribing]);
  useEffect(() => {
    setTrayMeeting(meeting);
    if (isProcessingTranscript) return;
    if (!isRecording) {
      // A detector tick used to put the tray back to Ready in the middle of a
      // download or a file's transcription (audit F26).
      showIdleTray(meeting);
    } else {
      void setTrayState(isPaused ? "paused" : "recording", meeting, callEnded ? "Call no longer detected — still recording" : undefined);
    }
  }, [meeting, callEnded, isRecording, isPaused, isProcessingTranscript, showIdleTray]);

  // Errors reach the tray from the notice the app shows for them.
  const lastTrayNoticeRef = useRef<unknown>(null);
  useEffect(() => {
    if (!notice || notice === lastTrayNoticeRef.current || notice.level !== "error") return;
    lastTrayNoticeRef.current = notice;
    if (notice.code === "mic_permission_denied") {
      void setTrayState("mic_blocked");
    } else {
      void setTrayState("error", undefined, notice.title || notice.message);
    }
  }, [notice]);

  // Model downloads: show progress in the tray (updated per whole percent).
  useEffect(() => {
    const active = Object.entries(downloadProgress).filter(([, p]) => p.total > 0 && p.bytes < p.total && !p.error);
    if (active.length === 0) {
      if (trayDownloadRef.current !== null) {
        trayDownloadRef.current = null;
        if (!isRecording && !isProcessingTranscript) showIdleTray(activeMeeting);
      }
      return;
    }
    const [id, p] = active[0];
    const name = settingsModels.find((m) => m.id === id)?.name ?? id;
    const label = `${name} · ${Math.floor((p.bytes / p.total) * 100)}%` + (active.length > 1 ? ` (+${active.length - 1} more)` : "");
    if (label === trayDownloadRef.current) return;
    trayDownloadRef.current = label;
    if (!isRecording && !isProcessingTranscript && !isFileTranscribing) void setTrayState("downloading", activeMeeting, label);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- updates the tray label only as download progress changes
  }, [downloadProgress]);

  // Foreground capture/cleanup takes priority over background file status.
  useEffect(() => {
    if (isRecording || isProcessingTranscript) return;
    if (isFileTranscribing) {
      fileTrayActiveRef.current = true;
      void setTrayState("processing_file");
    } else if (fileTrayActiveRef.current) {
      fileTrayActiveRef.current = false;
      showIdleTray(activeMeeting);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps -- switches the tray only when file transcription starts or ends
  }, [isFileTranscribing, isRecording, isProcessingTranscript]);
}
