import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { MeetingInfo } from "../components/MeetingHeaderPill";
import { EVENTS } from "../events";

/** A call the detector is sure enough of to offer recording it. */
const isLive = (m: MeetingInfo) => m.should_record || m.confidence >= 70;

/**
 * The call the meeting detector currently reports, or null: an initial scan,
 * then its detected/changed/ended events, with a slow poll as a safety net.
 */
export function useActiveMeeting(): MeetingInfo | null {
  const [activeMeeting, setActiveMeeting] = useState<MeetingInfo | null>(null);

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
        setActiveMeeting(curr => curr?.should_record && !m.should_record ? curr : m);
      }
    });

    const unlistenChangedPromise = listen<MeetingInfo>(EVENTS.meetingChanged, (event) => {
      const m = event.payload;
      setActiveMeeting((curr) => (curr?.pid === m.pid ? m : curr));
    });

    const unlistenEndedPromise = listen<MeetingInfo>(EVENTS.meetingEnded, (event) => {
      const m = event.payload;
      setActiveMeeting((curr) => {
        if (!curr || curr.pid === m.pid || m.pid === 99999) {
          return null;
        }
        return curr;
      });
    });

    // 3. Safety-net reconciliation in case an event was missed. The events above
    // carry every change, so this runs rarely; it keeps running while the window
    // is hidden because auto-record depends on it.
    const pollInterval = setInterval(() => {
      if (!isSubscribed) return;
      invoke<{ active_meetings: MeetingInfo[] }>("get_meeting_detection_status")
        .then((status) => {
          if (!isSubscribed) return;
          const live = status.active_meetings?.find((m) => isLive(m));
          setActiveMeeting((curr) => {
            if (!live && curr !== null) {
              return null;
            } else if (live && (!curr || curr.pid !== live.pid || curr.title !== live.title)) {
              return live;
            }
            return curr;
          });
        })
        .catch(() => {});
    }, 10_000);

    return () => {
      isSubscribed = false;
      clearInterval(pollInterval);
      unlistenDetectedPromise.then((u) => u());
      unlistenChangedPromise.then((u) => u());
      unlistenEndedPromise.then((u) => u());
    };
  }, []);


  return activeMeeting;
}
