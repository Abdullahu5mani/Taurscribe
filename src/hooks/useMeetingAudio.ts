import { useEffect, useRef, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { claimAudioPlayback, releaseAudioPlayback } from "../utils/audioPlayback";
import { clipRange, sampleTurns } from "../components/SpeakerNamingDialog";
import { log } from "../utils/log";

const PLAYBACK_VOLUME_KEY = "meeting_playback_volume";

export function readPlaybackVolume() {
  try {
    const stored = localStorage.getItem(PLAYBACK_VOLUME_KEY);
    const volume = stored === null ? 1 : Number(stored);
    return volume >= 0 && volume <= 1 ? volume : 1;
  } catch {
    return 1;
  }
}

export interface MeetingAudioSource {
  audio_path?: string | null;
  audio_missing?: boolean;
  turns: Parameters<typeof sampleTurns>[0];
}

/**
 * The meeting's recording player (play, pause, seek, speed, volume) and the
 * speaker sample player. Only one plays at a time across the app
 * (`claimAudioPlayback`); the volume is shared and remembered.
 */
export function useMeetingAudio(meeting: MeetingAudioSource | null) {
  const [isPlayingAudio, setIsPlayingAudio] = useState(false);
  const [audioFailed, setAudioFailed] = useState(false);
  const [audioCurrentTime, setAudioCurrentTime] = useState(0);
  const [audioDuration, setAudioDuration] = useState(0);
  const [playbackSpeed, setPlaybackSpeed] = useState<number>(1.0);
  const [playbackVolume, setPlaybackVolume] = useState<number>(readPlaybackVolume);
  const [playingSnippetSpeakerId, setPlayingSnippetSpeakerId] = useState<string | null>(null);
  const fullAudioRef = useRef<HTMLAudioElement | null>(null);
  const snippetAudioRef = useRef<HTMLAudioElement | null>(null);

  // `timeupdate` fires about four times a second; follow the playhead per frame
  // so the spoken word highlight keeps up.
  useEffect(() => {
    if (!isPlayingAudio || typeof requestAnimationFrame === "undefined") return;
    let frame = 0;
    const tick = () => {
      const audio = fullAudioRef.current;
      if (audio) setAudioCurrentTime(audio.currentTime);
      frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(frame);
  }, [isPlayingAudio]);

  const stopFullAudio = () => {
    if (fullAudioRef.current) {
      releaseAudioPlayback(fullAudioRef.current);
      fullAudioRef.current = null;
    }
    setIsPlayingAudio(false);
  };

  /** Moves the playhead; the recording keeps playing if it was. */
  const seekFullAudio = (targetSec: number) => {
    const target = Math.max(0, targetSec);
    setAudioCurrentTime(target);
    const audio = fullAudioRef.current;
    if (!audio) return;
    if (audio.readyState >= 1) audio.currentTime = target;
    else
      audio.onloadedmetadata = () => {
        if (fullAudioRef.current === audio) {
          audio.currentTime = target;
          setAudioDuration(audio.duration || 0);
        }
      };
  };

  /** Play or pause; `seekTo` starts from that second, `forcePlay` never pauses. */
  const toggleFullAudio = (seekTo?: number, forcePlay = false) => {
    const path = meeting?.audio_path;
    if (!path) return;
    if (isPlayingAudio && !forcePlay) {
      fullAudioRef.current?.pause();
      setIsPlayingAudio(false);
      return;
    }
    if (!fullAudioRef.current) {
      const audio = new Audio(convertFileSrc(path));
      // The file can vanish after the list was loaded.
      audio.onerror = () => {
        if (fullAudioRef.current !== audio) return;
        setIsPlayingAudio(false);
        fullAudioRef.current = null;
        setAudioFailed(true);
      };
      audio.onplay = () => {
        if (fullAudioRef.current === audio) setIsPlayingAudio(true);
      };
      audio.playbackRate = playbackSpeed;
      audio.volume = playbackVolume;
      const initialTime = seekTo ?? audioCurrentTime;
      audio.onloadedmetadata = () => {
        if (fullAudioRef.current === audio) {
          audio.currentTime = initialTime;
          setAudioDuration(audio.duration || 0);
        }
      };
      audio.ontimeupdate = () => {
        if (fullAudioRef.current !== audio) return;
        setAudioCurrentTime(audio.currentTime);
        setAudioDuration(audio.duration || 0);
      };
      audio.onended = () => {
        if (fullAudioRef.current !== audio) return;
        setIsPlayingAudio(false);
        setAudioCurrentTime(0);
      };
      fullAudioRef.current = audio;
      if (audio.readyState >= 1) audio.currentTime = initialTime;
    }
    const audio = fullAudioRef.current;
    if (seekTo !== undefined) seekFullAudio(seekTo);
    claimAudioPlayback(audio, () => setIsPlayingAudio(false));
    audio
      .play()
      .then(() => {
        if (fullAudioRef.current === audio && !audio.paused) setIsPlayingAudio(true);
      })
      .catch((error) => {
        // Pausing or hiding the window cancels a pending play request normally.
        if (error?.name === "AbortError") return;
        log.error("Meeting audio playback failed:", error);
        if (fullAudioRef.current === audio) {
          fullAudioRef.current = null;
          setAudioFailed(true);
          setIsPlayingAudio(false);
        }
      });
  };

  const cycleSpeed = () => {
    const nextSpeed = playbackSpeed === 1 ? 1.25 : playbackSpeed === 1.25 ? 1.5 : 1;
    setPlaybackSpeed(nextSpeed);
    if (fullAudioRef.current) fullAudioRef.current.playbackRate = nextSpeed;
  };

  const changeVolume = (nextVolume: number) => {
    setPlaybackVolume(nextVolume);
    if (fullAudioRef.current) fullAudioRef.current.volume = nextVolume;
    if (snippetAudioRef.current) snippetAudioRef.current.volume = nextVolume;
    try {
      localStorage.setItem(PLAYBACK_VOLUME_KEY, String(nextVolume));
    } catch {
      /* preference only */
    }
  };

  const stopSnippetAudio = () => {
    if (snippetAudioRef.current) {
      releaseAudioPlayback(snippetAudioRef.current);
      snippetAudioRef.current = null;
    }
    setPlayingSnippetSpeakerId(null);
  };

  /**
   * Plays a speaker's sample. With the meeting's audio available it plays the
   * speaker's best passage from that file: the separate 16 kHz WAV snippets
   * stayed silent over Jump Desktop on a Mac while meeting playback was heard.
   */
  const playSnippet = (speakerId: string, snippetPath?: string | null, replace = false) => {
    const clipKey = `${speakerId}:${snippetPath ?? ""}`;
    if (!replace && playingSnippetSpeakerId === clipKey) {
      stopSnippetAudio();
      return;
    }
    stopSnippetAudio();
    const meetingAudio = meeting?.audio_path && !meeting.audio_missing && !audioFailed ? meeting.audio_path : null;
    const passage = meetingAudio && meeting ? sampleTurns(meeting.turns, speakerId)[0] : undefined;
    const range = passage ? clipRange(passage) : null;
    const source = range ? meetingAudio : snippetPath;
    if (!source) return;

    try {
      const audio = new Audio(convertFileSrc(source));
      audio.volume = playbackVolume;
      if (range) {
        audio.ontimeupdate = () => {
          if (snippetAudioRef.current === audio && audio.currentTime * 1000 >= range[1]) stopSnippetAudio();
        };
      }
      snippetAudioRef.current = audio;
      setPlayingSnippetSpeakerId(clipKey);
      const forget = () => {
        if (snippetAudioRef.current !== audio) return;
        setPlayingSnippetSpeakerId(null);
        snippetAudioRef.current = null;
      };
      audio.onended = forget;
      audio.onerror = forget;
      claimAudioPlayback(audio, forget);
      const start = () =>
        audio.play().catch((error) => {
          log.error("Snippet playback failed:", error);
          if (snippetAudioRef.current === audio) stopSnippetAudio();
        });
      if (range) {
        audio.onloadedmetadata = () => {
          if (snippetAudioRef.current !== audio) return;
          audio.currentTime = range[0] / 1000;
          void start();
        };
        audio.load();
      } else {
        void start();
      }
    } catch (e) {
      log.error("Snippet play error:", e);
    }
  };

  /** Forget the loaded recording (another meeting was opened). */
  const resetFullAudio = () => {
    stopFullAudio();
    stopSnippetAudio();
    setAudioCurrentTime(0);
    setAudioDuration(0);
    setAudioFailed(false);
  };

  return {
    isPlayingAudio,
    audioFailed,
    setAudioFailed,
    audioCurrentTime,
    setAudioCurrentTime,
    audioDuration,
    setAudioDuration,
    playbackSpeed,
    playbackVolume,
    stopFullAudio,
    seekFullAudio,
    toggleFullAudio,
    cycleSpeed,
    changeVolume,
    playingSnippetSpeakerId,
    stopSnippetAudio,
    playSnippet,
    resetFullAudio,
  };
}
