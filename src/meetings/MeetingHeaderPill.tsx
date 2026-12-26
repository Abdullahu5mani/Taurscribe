import { useState, useRef, useEffect } from "react";
import { IconVideo } from "../shared/Icons";
import "./MeetingHeaderPill.css";
import { leavingClass, useLeaving } from "../shared/Presence";

export interface MeetingInfo {
  pid: number;
  app_name: string;
  title: string;
  url: string;
  platform: string;
  confidence: number;
  should_record: boolean;
  is_using_mic: boolean;
  is_playing_audio: boolean;
}

interface MeetingHeaderPillProps {
  meeting: MeetingInfo | null;
  isRecording: boolean;
  isDualChannelRecording: boolean;
  onStartDualRecording: () => void;
}

export function MeetingHeaderPill({
  meeting,
  isRecording,
  isDualChannelRecording,
  onStartDualRecording,
}: MeetingHeaderPillProps) {
  const [showTooltip, setShowTooltip] = useState(false);
  const hideTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (hideTimerRef.current) clearTimeout(hideTimerRef.current);
    };
  }, []);

  const leaving = useLeaving();
  if (!meeting) return null;

  const platformDisplayName =
    meeting.platform === "zoom"
      ? "Zoom"
      : meeting.platform === "teams"
      ? "Microsoft Teams"
      : meeting.platform === "meet"
      ? "Google Meet"
      : meeting.platform === "slack"
      ? "Slack Huddle"
      : meeting.platform === "discord"
      ? "Discord"
      : meeting.platform === "webex"
      ? "Cisco Webex"
      : meeting.app_name || "Meeting";

  const displayTitle = meeting.title.trim()
    ? meeting.title
    : `${platformDisplayName} Call`;

  const shortAppName = meeting.app_name
    .replace(/^Google\s+/i, "")
    .replace(/\.app$/i, "")
    .replace(/\.exe$/i, "");

  const isRecordingCall = isRecording && isDualChannelRecording;

  return (
    <div
      className={`meeting-header-pill-wrapper${leavingClass(leaving)}`}
      onMouseEnter={() => {
        if (hideTimerRef.current) clearTimeout(hideTimerRef.current);
        setShowTooltip(true);
      }}
      onMouseLeave={() => {
        hideTimerRef.current = setTimeout(() => setShowTooltip(false), 200);
      }}
    >
      <button
        type="button"
        id="meeting-header-pill-btn"
        data-testid="meeting-header-pill-btn"
        className={`meeting-header-pill ${
          isRecordingCall
            ? "meeting-header-pill--recording"
            : "meeting-header-pill--detected"
        }`}
        onMouseEnter={() => {
          if (hideTimerRef.current) clearTimeout(hideTimerRef.current);
          setShowTooltip(true);
        }}
        onMouseLeave={() => {
          hideTimerRef.current = setTimeout(() => setShowTooltip(false), 200);
        }}
        onClick={() => {
          if (!isRecording) {
            onStartDualRecording();
          }
        }}
        aria-label={
          isRecordingCall
            ? `Recording ${platformDisplayName} call in ${meeting.app_name}`
            : `Call detected: ${platformDisplayName}. Click to record it.`
        }
      >
        <span
          className={`meeting-header-pill__dot ${
            isRecordingCall
              ? "meeting-header-pill__dot--recording"
              : "meeting-header-pill__dot--active"
          }`}
        />

        {isRecordingCall ? (
          <>
            <span className="meeting-header-pill__name">Recording {platformDisplayName}</span>
          </>
        ) : (
          <>
            <IconVideo size={12} className="meeting-header-pill__icon" />
            <span className="meeting-header-pill__name">{platformDisplayName}</span>
            <span className="meeting-header-pill__action-hint">Record call</span>
          </>
        )}
      </button>

      {showTooltip && (
        <div
          id="meeting-header-pill-tooltip"
          className="meeting-header-pill__tooltip"
          role="tooltip"
          data-testid="meeting-header-pill-tooltip"
        >
          <div className="meeting-tooltip__header">
            <span
              className={`meeting-tooltip__status-dot ${
                isRecordingCall
                  ? "meeting-tooltip__status-dot--rec"
                  : "meeting-tooltip__status-dot--active"
              }`}
            />
            <span className="meeting-tooltip__title">
              {isRecordingCall ? "Recording call" : "Call detected"}
            </span>
          </div>

          <div className="meeting-tooltip__content">
            <div className="meeting-tooltip__row">
              <span className="meeting-tooltip__label">App:</span>
              <span className="meeting-tooltip__value">{shortAppName}</span>
            </div>
            {meeting.title.trim() && (
              <div className="meeting-tooltip__row">
                <span className="meeting-tooltip__label">Title:</span>
                <span className="meeting-tooltip__value meeting-tooltip__truncate">
                  {displayTitle}
                </span>
              </div>
            )}
          </div>

          <div className="meeting-tooltip__footer">
            <span className={isRecordingCall ? "meeting-tooltip__rec-tip" : "meeting-tooltip__click-tip"}>
              {isRecordingCall
                ? "Your microphone and the call audio are recorded on separate tracks."
                : "Click to record your microphone and the call audio on separate tracks."}
            </span>
          </div>
        </div>
      )}
    </div>
  );
}
