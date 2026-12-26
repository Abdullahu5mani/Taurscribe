import { useEffect, useState, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { MEETING_KEYS, DEFAULT_AUTORECORD_DELAY } from "../settings/types";
import { scheduleAutoRecord } from "./autoRecord";
import "./MeetingBanner.css";
import { settingsStore } from "../settings/store";
import { EVENTS } from "../events";
import { callIdentity, CALL_END_AUTO_STOP_MS, sameCall } from "./useRecordingMeeting";
import { useMeetingWaiting, waitsForOthers, WAITING_TEXT } from "./useMeetingWaiting";
import { EXIT_MS, usePresence } from "../shared/usePresence";
import { ignorableSite, ignoreSite } from "./ignoredSites";
import { log } from "../shared/log";
import type { MeetingInfo } from "./MeetingHeaderPill";
import { IconVideo } from "../shared/Icons";

export type { MeetingInfo };

/** How long a dismissed call stays dismissed after its room stops being detected. */
export const CALL_RESTART_GRACE_MS = 30_000;

/**
 * A recording still running this long after another call took over is recording
 * that call too ("Keep recording"). Sooner, it is on its way to stopping itself.
 */
const CALL_TAKEOVER_MS = CALL_END_AUTO_STOP_MS + 3_000;

interface MeetingBannerProps {
    meeting: MeetingInfo | null;
    isRecording: boolean;
    /** The recording is a dictation, not a meeting: a call that starts meanwhile is recorded once it ends. */
    isDictating?: boolean;
    isProcessing?: boolean;
    /** A promise here settles once the start has worked or been given up. */
    onStartDualRecording: () => void | Promise<unknown>;
    /** Throws away the recording auto-record just started (✕ within its window). */
    onDiscardRecording?: () => void;
    suppressBanner?: boolean;
}

export function MeetingBanner({ meeting, isRecording, isDictating = false, isProcessing = false, onStartDualRecording, onDiscardRecording, suppressBanner }: MeetingBannerProps) {
    const [dismissedMeetingKey, setDismissedMeetingKey] = useState<string | null>(null);
    const [autoRecordCountdown, setAutoRecordCountdown] = useState<number | null>(null);
    const waiting = useMeetingWaiting(isRecording);
    const [bannerEnabled, setBannerEnabled] = useState(true);
    const [autoRecordRevision, setAutoRecordRevision] = useState(0);
    const [autoRecordReady, setAutoRecordReady] = useState(false);
    const cancelAutoRecordRef = useRef<(() => void) | null>(null);
    const consumedMeetingKeyRef = useRef<string | null>(null);

    const isRecordingRef = useRef(isRecording);
    isRecordingRef.current = isRecording;
    const onStartDualRecordingRef = useRef(onStartDualRecording);
    onStartDualRecordingRef.current = onStartDualRecording;
    const onDiscardRecordingRef = useRef(onDiscardRecording);
    onDiscardRecordingRef.current = onDiscardRecording;
    // ✕ pressed while auto-record was still starting: discard once it records.
    const discardWhenRecordingRef = useRef(false);
    const [finishedStarts, setFinishedStarts] = useState(0);

    const cancelAutoRecord = () => {
        cancelAutoRecordRef.current?.();
        cancelAutoRecordRef.current = null;
        setAutoRecordCountdown(null);
    };

    /** ✕: hides the banner; within auto-record's window, also throws the recording away. */
    const dismiss = (discarding: boolean) => {
        cancelAutoRecord();
        setDismissedMeetingKey(meetingKey);
        if (!discarding) return;
        if (isRecordingRef.current) onDiscardRecordingRef.current?.();
        else discardWhenRecordingRef.current = true;
    };

    // Identifies the call by its room, or by its process when it has no URL;
    // never by its window title: titles change mid-call (browser tab badges
    // like "(1) Meet – …", Zoom renaming its window), and a title change must
    // not undo a dismissal or restart the auto-record countdown.
    const identity = meeting ? callIdentity(meeting) : null;
    const meetingKey = identity?.key ?? "";
    const isDismissed = Boolean(meetingKey && dismissedMeetingKey === meetingKey);
    // Whether the call that just ended was known by its room.
    const lastByRoomRef = useRef(false);

    useEffect(() => {
        discardWhenRecordingRef.current = false;
        if (identity) {
            lastByRoomRef.current = identity.byRoom;
            // Another call: an earlier call's dismissal is over.
            setDismissedMeetingKey(key => key === identity.key ? key : null);
            if (consumedMeetingKeyRef.current !== identity.key) consumedMeetingKeyRef.current = null;
            return;
        }
        const forget = () => {
            setDismissedMeetingKey(null);
            consumedMeetingKeyRef.current = null;
        };
        // A browser's audio process restarting reads as the call ending and
        // the same room being detected again moments later: keep the dismissal
        // through that. A desktop app's call (known by its process) is over.
        if (!lastByRoomRef.current) { forget(); return; }
        const timer = setTimeout(forget, CALL_RESTART_GRACE_MS);
        return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- keyed on the meeting's identity (meetingKey), not on every new meeting object from the detector
    }, [meetingKey]);

    useEffect(() => {
        let disposed = false;
        const subscription = listen<boolean>(EVENTS.autoRecordMeetingsChanged, () => {
            if (disposed) return;
            // Cancel synchronously, including an outstanding settings read.
            cancelAutoRecord();
            setAutoRecordRevision((v) => v + 1);
        }).catch(() => () => {});
        // Subscribe before reading the setting so startup hydration cannot
        // enable auto-record between the first read and listener registration.
        void subscription.then(() => { if (!disposed) setAutoRecordReady(true); });
        return () => {
            disposed = true;
            void subscription.then((unlisten) => unlisten()).catch(() => {});
        };
    }, []);

    useEffect(() => {
        let disposed = false;
        let bannerRevision = 0;
        let unlisten: (() => void) | undefined;
        void (async () => {
            const store = await settingsStore();
            if (disposed) return;
            unlisten = await store.onChange((key, value) => {
                if (disposed) return;
                if (key === MEETING_KEYS.showBanner) {
                    bannerRevision++;
                    setBannerEnabled(value !== false);
                } else if (key === MEETING_KEYS.autoRecordDelay) {
                    cancelAutoRecord();
                    setAutoRecordRevision((v) => v + 1);
                }
            });
            if (disposed) { unlisten(); return; }
            const revision = bannerRevision;
            const value = await store.get<boolean>(MEETING_KEYS.showBanner);
            if (!disposed && revision === bannerRevision) setBannerEnabled(value !== false);
        })().catch(() => {});
        return () => { disposed = true; unlisten?.(); };
    }, []);

    useEffect(() => {
        // A call in an app the detector doesn't know (should_record false) is
        // only offered: a DAW or a voice tool can look like one.
        if (!autoRecordReady || !meeting || isDismissed || isProcessing || !meeting.should_record || consumedMeetingKeyRef.current === meetingKey) {
            cancelAutoRecord();
            return;
        }

        // Cancelling also covers the settings read still in flight, so a
        // dismissal or a call that ends meanwhile can't start a recording.
        const cancel = scheduleAutoRecord({
            loadSettings: () =>
                Promise.all([
                    invoke<boolean>("get_auto_record_meetings"),
                    settingsStore().then((s) => s.get<number>(MEETING_KEYS.autoRecordDelay)).catch(() => undefined),
                ]).then(([autoRecord, delay]) => [autoRecord, delay ?? undefined] as [boolean, number | undefined]),
            defaultDelay: DEFAULT_AUTORECORD_DELAY,
            isRecording: () => isRecordingRef.current,
            start: () => {
                consumedMeetingKeyRef.current = meetingKey;
                const record = () => {
                    const started = onStartDualRecordingRef.current();
                    const finished = () => setFinishedStarts(n => n + 1);
                    if (started) void started.then(finished, finished);
                };
                // Joining a Discord channel alone looks like a call: record once someone else talks.
                if (waitsForOthers(meeting.platform)) {
                    void invoke("request_meeting_wait_for_others").catch(() => {}).finally(record);
                } else {
                    record();
                }
            },
            onCountdown: setAutoRecordCountdown,
        });
        cancelAutoRecordRef.current = cancel;

        return () => {
            cancel();
            if (cancelAutoRecordRef.current === cancel) cancelAutoRecordRef.current = null;
        };
        // should_record: the same process can go from an offered call to a known one.
    // eslint-disable-next-line react-hooks/exhaustive-deps -- keyed on the meeting's identity (meetingKey), not on every new meeting object from the detector
    }, [meetingKey, isDismissed, isProcessing, meeting?.should_record, autoRecordRevision, autoRecordReady]);

    // A manual/hotkey recording consumes auto-record for this call, even if it
    // stops at once; stopping doesn't re-arm it. Auto-record's own recording
    // (already marked consumed) keeps its discard window.
    // Joining the next call before the last one's recording has stopped does not
    // consume the next call: its turn comes when that recording ends. Nor does
    // a dictation: a call that began during one was never recorded.
    const recordedCallRef = useRef<{ meeting: MeetingInfo | null } | null>(null);
    useEffect(() => {
        if (!isRecording) {
            const ended = recordedCallRef.current;
            recordedCallRef.current = null;
            if (ended && meetingKey && consumedMeetingKeyRef.current !== meetingKey) setAutoRecordRevision(v => v + 1);
            return;
        }
        recordedCallRef.current ??= { meeting };
        if (discardWhenRecordingRef.current) {
            discardWhenRecordingRef.current = false;
            onDiscardRecordingRef.current?.();
        }
        if (isDictating || consumedMeetingKeyRef.current === meetingKey) return;
        const consume = () => {
            consumedMeetingKeyRef.current = meetingKey;
            cancelAutoRecord();
        };
        const recorded = recordedCallRef.current.meeting;
        if (recorded && meeting && !sameCall(recorded, meeting)) {
            const timer = setTimeout(consume, CALL_TAKEOVER_MS);
            return () => clearTimeout(timer);
        }
        consume();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- keyed on the meeting's identity (meetingKey), not on every new meeting object from the detector
    }, [isRecording, isDictating, meetingKey]);

    // A start that failed leaves nothing to discard: a later recording or
    // dictation in this call is the user's own.
    useEffect(() => {
        if (!finishedStarts || isRecordingRef.current) return;
        cancelAutoRecord();
        discardWhenRecordingRef.current = false;
    }, [finishedStarts]);

    // While an auto-recording can still be discarded, the banner shows even when
    // banners are off or the meetings view shows its own header pill: its ✕ is
    // the way to discard. Otherwise a recording hides it.
    const discarding = autoRecordCountdown !== null;
    const visible = !!meeting && !isDismissed && !(isRecording && !discarding) && !((suppressBanner || !bannerEnabled) && !discarding);
    // Slides away showing the call it was about, rather than vanishing.
    const presence = usePresence(visible, EXIT_MS);
    const lastMeetingRef = useRef(meeting);
    if (visible) lastMeetingRef.current = meeting;
    const shownMeeting = visible ? meeting : lastMeetingRef.current;
    if (!presence.render || !shownMeeting) {
        return null;
    }

    const platform = (shownMeeting?.platform || "").toLowerCase();
    const platformDisplayName =
        platform === "zoom"
            ? "Zoom"
            : platform === "teams"
            ? "Microsoft Teams"
            : platform === "meet"
            ? "Google Meet"
            : platform === "slack"
            ? "Slack Huddle"
            : platform === "discord"
            ? "Discord"
            : platform === "webex"
            ? "Cisco Webex"
            : shownMeeting?.app_name || "Meeting";

    // A website that holds the mic without being a call (dictating into ChatGPT).
    const site = ignorableSite(shownMeeting);
    const titleStr = (shownMeeting?.title || "").trim();
    const displayTitle = titleStr || `${platformDisplayName} Call`;

    return (
        <div
            id="meeting-banner"
            data-testid="meeting-banner"
            className={`meeting-banner-container${presence.leaving ? " is-leaving" : ""}`}
            role="alert"
        >
            <div className="meeting-banner-left">
                <div className="meeting-banner-icon-badge">
                    <IconVideo size={15} aria-hidden="true" />
                    <span className="meeting-banner-pulse" />
                </div>
                <div className="meeting-banner-text">
                    <div className="meeting-banner-title">
                        <span className="meeting-title-label">{displayTitle}</span>
                        {/* Without a window title the title already names the platform. */}
                        {titleStr && <span className="meeting-platform-tag">{platformDisplayName}</span>}
                    </div>
                    <div className="meeting-banner-sub">
                        {isProcessing ? "Finishing the previous recording…"
                            : discarding
                            ? (isRecording ? (waiting ? WAITING_TEXT : `Recording this call • press ✕ within ${autoRecordCountdown}s to discard it`) : "Starting to record this call…")
                            : "Call detected"}
                    </div>
                </div>
            </div>

            <div className="meeting-banner-actions">
                {!discarding && <button
                    type="button"
                    data-testid="meeting-banner-record-btn"
                    id="meeting-banner-record-btn"
                    className="meeting-banner-btn-record"
                    disabled={isProcessing}
                    onClick={() => {
                        if (isProcessing) return;
                        consumedMeetingKeyRef.current = meetingKey;
                        cancelAutoRecord();
                        onStartDualRecording();
                    }}
                    title="Records your microphone and the call audio on separate tracks"
                >
                    <span>Record call</span>
                </button>}

                {site && <button
                    type="button"
                    id="meeting-banner-ignore-site-btn"
                    data-testid="meeting-banner-ignore-site-btn"
                    className="meeting-banner-btn-ignore"
                    onClick={() => {
                        dismiss(discarding);
                        void ignoreSite(site).catch(err => log.error("Failed to ignore the site:", err));
                    }}
                    title={`Not a call: never detect or record ${site} again${discarding ? ", and discard this recording" : ""}. Undo in Settings → Meetings.`}
                >
                    Ignore {site}
                </button>}

                <button
                    type="button"
                    id="meeting-banner-dismiss-btn"
                    data-testid="meeting-banner-dismiss-btn"
                    className="meeting-banner-btn-dismiss"
                    onClick={() => dismiss(discarding)}
                    title={discarding ? "Discard this recording" : "Dismiss notification"}
                    aria-label={discarding ? "Discard the call recording" : "Dismiss meeting notification"}
                >
                    ✕
                </button>
            </div>
        </div>
    );
}
