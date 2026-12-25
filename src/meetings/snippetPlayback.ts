import type { MutableRefObject } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { claimAudioPlayback } from "../shared/audioPlayback";
import { log } from "../shared/log";

export interface ToggleSnippetPlaybackOptions {
    id: string;
    snippetPath?: string | null;
    playingId: string | null;
    setPlayingId: (id: string | null) => void;
    audioRef: MutableRefObject<HTMLAudioElement | null>;
    stopAudio: () => void;
    onPlayError: (err: unknown) => void;
    loadErrorMessage: string;
}

export function toggleSnippetPlayback({
    id,
    snippetPath,
    playingId,
    setPlayingId,
    audioRef,
    stopAudio,
    onPlayError,
    loadErrorMessage,
}: ToggleSnippetPlaybackOptions): void {
    if (playingId === id) {
        stopAudio();
        return;
    }
    stopAudio();
    if (!snippetPath) return;

    try {
        const audio = new Audio(convertFileSrc(snippetPath));
        audioRef.current = audio;
        setPlayingId(id);

        const clearIfCurrent = () => {
            if (audioRef.current !== audio) return;
            audioRef.current = null;
            setPlayingId(null);
        };

        audio.onended = clearIfCurrent;
        audio.onerror = clearIfCurrent;

        claimAudioPlayback(audio, clearIfCurrent);
        audio.play().catch((err) => {
            if (audioRef.current !== audio) return;
            onPlayError(err);
        });
    } catch (err) {
        log.error(loadErrorMessage, err);
    }
}
