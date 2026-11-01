import { useEffect, useRef, useState } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import type { RecordingSource } from "../utils/meetingImport";

export const isVideoSource = (source: RecordingSource) => /\.(mp4|mov|mkv|webm)$/i.test(source.path);
/** Source offsets refer to the joined playback timeline, not recording dates. */
export function videoAt(sources: RecordingSource[], ms: number) {
  return sources.find(source => isVideoSource(source) && ms >= source.offset_ms && ms < source.offset_ms + source.duration_ms);
}

export function MeetingVideo({ meetingId, sources, currentMs, playing, playbackRate, seekVersion = 0 }: {
  meetingId: number; sources: RecordingSource[]; currentMs: number; playing: boolean; playbackRate: number; seekVersion?: number;
}) {
  const [allowed, setAllowed] = useState<RecordingSource[]>([]);
  const [error, setError] = useState("");
  const video = useRef<HTMLVideoElement | null>(null);
  const playingRef = useRef(playing); playingRef.current = playing;
  const loading = useRef<HTMLVideoElement | null>(null);
  const lastSeek = useRef(-1);
  const sourceKey = JSON.stringify(sources.filter(isVideoSource).map(s => [s.path, s.offset_ms, s.duration_ms]));
  useEffect(() => {
    let disposed = false; setAllowed([]); setError("");
    if (sourceKey !== "[]") void invoke<RecordingSource[]>("get_meeting_video_sources", { meetingId })
      .then(rows => { if (!disposed) { setAllowed(rows); if (!rows.length) setError("Original video unavailable. Audio and transcript still work."); } })
      .catch(() => { if (!disposed) setError("Original video unavailable. Audio and transcript still work."); });
    return () => { disposed = true; };
  }, [meetingId, sourceKey]);
  const source = videoAt(allowed, currentMs);
  useEffect(() => {
    const element = video.current; setError("");
    return () => { element?.pause(); };
  }, [source?.path]);
  const sync = () => {
    const element = video.current;
    if (!element || !source) return;
    element.muted = true;
    element.playbackRate = playbackRate;
    const target = Math.max(0, (currentMs - source.offset_ms) / 1000);
    // Wait for metadata before seeking. Avoid continuous seeks during playback.
    if (element.readyState >= 1) {
      if (lastSeek.current !== seekVersion || !playing || Math.abs(element.currentTime - target) > .15) element.currentTime = target;
      lastSeek.current = seekVersion;
    }
    if (!playing) element.pause();
    else if (element.readyState >= 1 && element.paused && loading.current !== element) {
      loading.current = element;
      void element.play().then(() => {
        if (video.current !== element || !playingRef.current) element.pause();
      }).catch(() => {
        if (video.current === element && playingRef.current) setError("Video playback unavailable. Audio and transcript still work.");
      }).finally(() => { if (loading.current === element) loading.current = null; });
    }
  };
  // Keeps the <video> in step with the meeting player on exactly these changes;
  // `sync` reads the rest through refs.
  // eslint-disable-next-line react-hooks/exhaustive-deps -- sync reads everything else through refs
  useEffect(sync, [source?.path, source?.offset_ms, currentMs, playing, playbackRate, seekVersion]);
  if (!sources.some(isVideoSource)) return null;
  return <div className="meeting-video" data-testid="meeting-video">
    {source && <>
      <video key={source.path} ref={video} src={convertFileSrc(source.path)} muted playsInline preload="metadata"
        aria-label={`Original video: ${source.name}`} data-testid="meeting-video-player"
        onLoadedMetadata={sync} onError={() => setError("Original video is missing or its format is unsupported. Audio and transcript still work.")} />
      <small>{source.name} · Click a transcript word to seek. Uses the original local video file.</small>
    </>}
    {!source && !error && <small>No video in this section. Audio playback remains available.</small>}
    {error && <p id="meeting-video-p-1" data-testid="meeting-video-p-1" role="status">{error}</p>}
  </div>;
}
