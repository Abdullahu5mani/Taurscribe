import { IconPlay, IconStop, IconVolumeHigh, IconVolumeLow, IconVolumeMuted } from "../shared/Icons";
import { formatSeconds } from "../shared/formatTime";

interface MeetingAudioDockProps {
  playing: boolean;
  currentTime: number;
  /** From the loaded file, or 0 before it loads. */
  duration: number;
  /** The meeting's stored length, used until the file reports its own. */
  meetingDurationMs: number;
  bookmarkMarks: number[];
  volume: number;
  speed: number;
  onToggle: () => void;
  onScrub: (seconds: number) => void;
  onVolume: (volume: number) => void;
  onCycleSpeed: () => void;
}

/** The recording's play button, scrubber with bookmark marks, volume and speed. */
export function MeetingAudioDock({
  playing, currentTime, duration, meetingDurationMs, bookmarkMarks, volume, speed,
  onToggle, onScrub, onVolume, onCycleSpeed,
}: MeetingAudioDockProps) {
  const total = duration || Math.round(meetingDurationMs / 1000);
  return (
    <div className="meeting-audio-player meeting-audio-player--dock">
      <button
        id="meetings-audio-play-btn"
        data-testid="meetings-audio-play-btn"
        type="button"
        className="audio-play-toggle-btn"
        onClick={onToggle}
        title={playing ? "Pause Audio" : "Play Recording"}
        aria-keyshortcuts="Space K J L E"
      >
        {playing ? <IconStop size={14} /> : <IconPlay size={14} />}
      </button>

      <div className="audio-timeline-wrap">
        <span className="audio-time-label">{formatSeconds(currentTime)}</span>
        <span className="meeting-scrubber">
          {bookmarkMarks.map(ms => (
            <span key={ms} className="meeting-scrubber-mark" aria-hidden="true"
              style={{ left: `${Math.min(100, ms / 10 / Math.max(1, duration || meetingDurationMs / 1000))}%` }} />
          ))}
          <input
            aria-label="Playback position"
            id="meetings-audio-scrubber"
            data-testid="meetings-audio-scrubber"
            type="range"
            className="audio-scrubber-slider"
            min={0}
            max={total || 1}
            step={0.01}
            value={currentTime}
            onChange={(e) => onScrub(parseFloat(e.target.value))}
          />
        </span>
        <span className="audio-time-label">{formatSeconds(total)}</span>
      </div>

      <label className="audio-volume" title={`Playback volume: ${Math.round(volume * 100)}%`}>
        {volume === 0 ? <IconVolumeMuted size={14} /> : volume > 0.5 ? <IconVolumeHigh size={14} /> : <IconVolumeLow size={14} />}
        <input
          aria-label="Playback volume"
          id="meetings-audio-volume"
          data-testid="meetings-audio-volume"
          type="range"
          min={0}
          max={1}
          step={0.01}
          value={volume}
          onChange={(e) => onVolume(parseFloat(e.target.value))}
        />
      </label>

      <button
        id="meetings-audio-speed-btn"
        data-testid="meetings-audio-speed-btn"
        type="button"
        className="audio-speed-btn"
        onClick={onCycleSpeed}
        title="Change playback speed"
      >
        {speed}x
      </button>
    </div>
  );
}
