import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { MeetingInfo } from "../components/MeetingHeaderPill";
import { EVENTS } from "../events";
import { sameCall } from "./useRecordingMeeting";

/** A call the detector is sure enough of to offer recording it. */
const isLive = (m: MeetingInfo) => m.should_record || m.confidence >= 70;

/**
 * The call the meeting detector currently reports, or null: an initial scan,
 * then its detected/changed/ended events, with a slow poll as a safety net.
 *
 * While a call is being recorded (`isRecordingCall`) it stays the active call
 * until it ends: the recording follows the active call, so another call being
 * detected (or then ending) would otherwise stop it.
 */
export function useActiveMeeting(isRecordingCall = false): MeetingInfo | null {
  const [activeMeeting, setActiveMeeting] = useState<MeetingInfo | null>(null);
  const holdRef = useRef(isRecordingCall);
  holdRef.current = isRecordingCall;
  const activeRef = useRef(activeMeeting);
  activeRef.current = activeMeeting;
  const refreshRef = useRef<() => void>(() => {});
  const wasHoldingRef = useRef(isRecordingCall);

  useEffect(() => {
    let isSubscribed = true;

    // 1. Initial scan on mount
    invoke<MeetingInfo[]>("scan_active_meetings")
      .then((meetings) => {
        if (!isSubscribed) return;
        const live = meetings.find((m) => isLive(m));
        setActiveMeeting(live || null);
      })
      .catch(() => {});

    // 2. Real-time events from Rust meeting detector
    const unlistenDetectedPromise = listen<MeetingInfo>(EVENTS.meetingDetected, (event) => {
      const m = event.payload;
      if (isLive(m)) {
        setActiveMeeting(curr => {
          if (curr && holdRef.current && !sameCall(curr, m)) return curr;
          return curr?.should_record && !m.should_record ? curr : m;
        });
      }
    });

    const unlistenChangedPromise = listen<MeetingInfo>(EVENTS.meetingChanged, (event) => {
      const m = event.payload;
      // Browser tabs share a pid: match the call (its room), not the process.
      setActiveMeeting((curr) => (sameCall(curr, m) ? m : curr));
      // The same browser may have moved on to another call. Ask which calls are
      // still there: the shown one stays only while it is one of them.
      const shown = activeRef.current;
      if (shown?.pid === m.pid && !sameCall(shown, m)) refreshRef.current();
    });

    const unlistenEndedPromise = listen<MeetingInfo>(EVENTS.meetingEnded, (event) => {
      const m = event.payload;
      setActiveMeeting((curr) => {
        if (!curr || sameCall(curr, m) || m.pid === 99999) {
          return null;
        }
        return curr;
      });
    });

    // 3. Safety-net reconciliation in case an event was missed. The events above
    // carry every change, so this runs rarely; it keeps running while the window
    // is hidden because auto-record depends on it.
    const refresh = () => {
      if (!isSubscribed) return;
      invoke<{ active_meetings: MeetingInfo[] }>("get_meeting_detection_status")
        .then((status) => {
          if (!isSubscribed) return;
          const meetings = status.active_meetings ?? [];
          setActiveMeeting((curr) => {
            // The recorded call while it is still detected, else the first live one.
            const held = holdRef.current && curr ? meetings.find((m) => isLive(m) && sameCall(curr, m)) : undefined;
            const live = held ?? meetings.find((m) => isLive(m));
            if (!live && curr !== null) {
              return null;
            } else if (live && (!curr || curr.title !== live.title || !sameCall(curr, live) || curr.pid !== live.pid)) {
              return live;
            }
            return curr;
          });
        })
        .catch(() => {});
    };
    refreshRef.current = refresh;
    const pollInterval = setInterval(refresh, 10_000);

    return () => {
      isSubscribed = false;
      clearInterval(pollInterval);
      unlistenDetectedPromise.then((u) => u());
      unlistenChangedPromise.then((u) => u());
      unlistenEndedPromise.then((u) => u());
    };
  }, []);

  // A call detected while another was recorded shows once the recording stops.
  useEffect(() => {
    if (wasHoldingRef.current && !isRecordingCall) refreshRef.current();
    wasHoldingRef.current = isRecordingCall;
  }, [isRecordingCall]);

  return activeMeeting;
}
