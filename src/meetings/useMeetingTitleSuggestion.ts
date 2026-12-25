import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useHoldViews } from "../shared/useWindowParked";

export type Suggestion<T> =
  | { status: "idle" }
  | { status: "busy" }
  | { status: "ready"; value: T }
  | { status: "error"; message: string };
export type TitleSuggestion =
  | { status: "idle" }
  | { status: "busy" }
  | { status: "ready"; title: string }
  | { status: "error"; message: string };

/**
 * One Taurscribe Actions request for a meeting (a name, a summary). It only suggests:
 * the caller saves it when the user picks "Use". Switching meetings cancels it.
 */
export function useNuExtractSuggestion<T>(command: string, meetingId: number | null, useGpu?: boolean) {
  const [available, setAvailable] = useState(false);
  const [suggestion, setSuggestion] = useState<Suggestion<T>>({ status: "idle" });
  const request = useRef<string | null>(null), alive = useRef(true);
  useHoldViews(suggestion.status === "busy");

  useEffect(() => {
    alive.current = true;
    setSuggestion({ status: "idle" });
    void invoke<{ downloaded: boolean }>("get_meeting_action_model_status")
      .then(s => { if (alive.current) setAvailable(!!s?.downloaded); })
      .catch(() => { if (alive.current) setAvailable(false); });
    return () => {
      alive.current = false;
      if (request.current) void invoke("cancel_meeting_action_generation", { requestId: request.current }).catch(() => {});
      request.current = null;
    };
  }, [meetingId]);

  const suggest = useCallback(async () => {
    if (meetingId == null || request.current) return;
    const requestId = crypto.randomUUID();
    request.current = requestId;
    setSuggestion({ status: "busy" });
    try {
      const value = await invoke<T>(command, { meetingId, requestId, useGpu });
      if (alive.current && request.current === requestId) setSuggestion({ status: "ready", value });
    } catch (e) {
      if (alive.current && request.current === requestId) setSuggestion({ status: "error", message: String(e) });
    } finally {
      if (request.current === requestId) request.current = null;
    }
  }, [command, meetingId, useGpu]);

  const cancel = useCallback(() => {
    if (request.current) void invoke("cancel_meeting_action_generation", { requestId: request.current }).catch(() => {});
    request.current = null;
    setSuggestion({ status: "idle" });
  }, []);

  const dismiss = useCallback(() => setSuggestion({ status: "idle" }), []);
  return { available, suggestion, suggest, cancel, dismiss };
}

/** A suggested meeting name; nothing is renamed until the caller does it. */
export function useMeetingTitleSuggestion(meetingId: number | null, useGpu?: boolean) {
  const inner = useNuExtractSuggestion<string>("suggest_meeting_title", meetingId, useGpu);
  const s = inner.suggestion;
  const suggestion: TitleSuggestion = s.status === "ready" ? { status: "ready", title: s.value } : s;
  return { ...inner, suggestion };
}
