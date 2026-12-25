import { claimAudioPlayback } from "../shared/audioPlayback";
import { useEffect, useRef, useState } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import type { SpeakerNameSuggestion } from "../shared/types/meetings";
import { IconCheck, IconPlay, IconStop, IconX } from "../shared/Icons";
import { isPlaceholderName } from "./SpeakerNamingDialog";

interface Props {
    meetingId: number;
    /** A speaker was labelled: reload the meeting. */
    onLabelled: () => void;
    /** The meeting's speakers as they are now: one who has a name is no longer asked about. */
    speakers?: { speaker_id: string; speaker_name: string; snippet_path?: string | null }[];
}

/**
 * "Speaker 2 sounds like Dana — is it?" for a meeting's unnamed speakers whose
 * voice is close to someone in the Speaker Vault but not close enough to be
 * labelled automatically. Yes labels them and keeps their voice as another
 * sample of the person; No is remembered.
 */
export function SpeakerSuggestions({ meetingId, onLabelled, speakers }: Props) {
    const [items, setItems] = useState<SpeakerNameSuggestion[]>([]);
    const [busy, setBusy] = useState<string | null>(null);
    const [error, setError] = useState("");
    const [playing, setPlaying] = useState<string | null>(null);
    const audio = useRef<HTMLAudioElement | null>(null);

    const stop = () => {
        audio.current?.pause();
        audio.current = null;
        setPlaying(null);
    };

    useEffect(() => {
        setItems([]);
        setError("");
        return stop;
    }, [meetingId]);

    // Ask again when speakers change: a re-transcribed meeting can reuse an id for another voice.
    const speakersKey = JSON.stringify((speakers ?? []).map(p => [p.speaker_id, p.speaker_name, p.snippet_path ?? null]));
    useEffect(() => {
        let current = true;
        invoke<SpeakerNameSuggestion[]>("suggest_speaker_names", { meetingId })
            .then((list) => { if (current) setItems(list); })
            .catch(() => { if (current) setItems([]); });
        return () => { current = false; };
    }, [meetingId, speakersKey]);

    const shown = speakers
        ? items.filter(s => speakers.some(p => p.speaker_id === s.speaker_id && isPlaceholderName(p.speaker_name)))
        : items;
    const playingGone = playing !== null && !shown.some(s => s.speaker_id === playing);
    useEffect(() => { if (playingGone) stop(); }, [playingGone]);

    const play = (s: SpeakerNameSuggestion) => {
        if (playing === s.speaker_id) return stop();
        stop();
        if (!s.clip_path) return;
        const a = new Audio(convertFileSrc(s.clip_path));
        audio.current = a;
        setPlaying(s.speaker_id);
        const done = () => { if (audio.current === a) { audio.current = null; setPlaying(null); } };
        a.onended = done;
        a.onerror = done;
        claimAudioPlayback(a, done);
        a.play().catch(done);
    };

    const answer = async (s: SpeakerNameSuggestion, yes: boolean) => {
        if (busy) return;
        setBusy(s.speaker_id);
        if (playing === s.speaker_id) stop();
        try {
            await invoke(yes ? "accept_voice_sample" : "reject_voice_sample", {
                personId: s.person_id, meetingId, speakerId: s.speaker_id,
            });
            setItems((prev) => prev.filter((x) => x.speaker_id !== s.speaker_id));
            setError("");
            if (yes) onLabelled();
        } catch (err) {
            setError(String(err));
        } finally {
            setBusy(null);
        }
    };

    if (shown.length === 0 && !error) return null;
    return (
        <div id="speaker-suggestions" data-testid="speaker-suggestions" className="speaker-suggestions" role="region" aria-label="Who might these speakers be">
            {shown.map((s) => (
                <div key={s.speaker_id} className="speaker-suggestion" data-testid={`speaker-suggestion-${s.speaker_id}`}>
                    <button id={`speaker-suggestion-play-${s.speaker_id}`} data-testid={`speaker-suggestion-play-${s.speaker_id}`}
                        type="button"
                        className="speaker-suggestion-play"
                        onClick={() => play(s)}
                        disabled={!s.clip_path}
                        aria-label={playing === s.speaker_id ? "Stop" : `Play ${s.speaker_name}`}
                    >
                        {playing === s.speaker_id ? <IconStop size={11} /> : <IconPlay size={11} />}
                    </button>
                    <span className="speaker-suggestion-text">
                        <strong>{s.speaker_name}</strong> sounds like <strong>{s.person_name}</strong>
                        <span className="speaker-suggestion-pct"> · {Math.round(s.similarity * 100)}% match</span>
                    </span>
                    <button id={`speaker-suggestion-yes-${s.speaker_id}`} data-testid={`speaker-suggestion-yes-${s.speaker_id}`}
                        type="button"
                        className="detail-tool-btn speaker-suggestion-yes"
                        onClick={() => answer(s, true)}
                        disabled={busy !== null}

                    >
                        <IconCheck size={11} /><span>It's {s.person_name}</span>
                    </button>
                    <button id={`speaker-suggestion-no-${s.speaker_id}`} data-testid={`speaker-suggestion-no-${s.speaker_id}`}
                        type="button"
                        className="detail-tool-btn"
                        onClick={() => answer(s, false)}
                        disabled={busy !== null}

                    >
                        <IconX size={11} /><span>Not {s.person_name}</span>
                    </button>
                </div>
            ))}
            {error && <p id="speaker-suggestions-error" data-testid="speaker-suggestions-error" className="detail-toolbar-error" role="alert">{error}</p>}
        </div>
    );
}
