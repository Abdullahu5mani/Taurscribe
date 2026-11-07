import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";
import { formatSeconds } from "../utils/formatTime";
import { IconPause, IconPlay } from "./Icons";
import "./LiveMeetingTranscript.css";

export interface LivePiece { start_ms: number; end_ms: number; text: string; catch_up: boolean }
export interface LiveStatus {
    active: boolean;
    paused: boolean;
    position_ms: number;
    catch_up_done_ms: number | null;
    catch_up_total_ms: number | null;
    pieces: LivePiece[];
}

const insertPiece = (pieces: LivePiece[], piece: LivePiece) => {
    if (pieces.some(p => p.start_ms === piece.start_ms && p.text === piece.text)) return pieces;
    const at = pieces.findIndex(p => p.start_ms > piece.start_ms);
    return at < 0 ? [...pieces, piece] : [...pieces.slice(0, at), piece, ...pieces.slice(at)];
};

/**
 * What's been said so far in the call being recorded (meeting_live.rs). It
 * transcribes as you go, or waits until you ask ("Transcribe now"), which
 * first catches up on everything said so far. Pause stops the work to save
 * power. Speakers are worked out when the meeting ends.
 */
export function LiveMeetingTranscript() {
    const [status, setStatus] = useState<LiveStatus | null>(null);
    const [open, setOpen] = useState(true);
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState("");
    const listRef = useRef<HTMLOListElement | null>(null);
    const stickToEnd = useRef(true);

    useEffect(() => {
        let disposed = false;
        invoke<LiveStatus>("get_meeting_live_transcript").then(s => { if (!disposed) setStatus(s); }).catch(() => {});
        // Status updates carry no lines; keep ours unless a new recording began.
        const offStatus = listen<LiveStatus>(EVENTS.meetingLiveStatus, e => setStatus(s => ({
            ...e.payload,
            pieces: e.payload.pieces.length || !s || e.payload.position_ms < s.position_ms ? e.payload.pieces : s.pieces,
        })));
        const offPiece = listen<LivePiece>(EVENTS.meetingLivePiece, e =>
            setStatus(s => s && { ...s, pieces: insertPiece(s.pieces, e.payload) }));
        return () => { disposed = true; offStatus.then(f => f()); offPiece.then(f => f()); };
    }, []);

    // Follow the newest line unless you've scrolled up to read.
    useEffect(() => {
        const list = listRef.current;
        if (list && stickToEnd.current) list.scrollTop = list.scrollHeight;
    }, [status?.pieces.length]);

    if (!status?.active) return null;
    const catchingUp = status.catch_up_total_ms != null;
    const toggle = async () => {
        setBusy(true); setError("");
        try { setStatus(await invoke<LiveStatus>("set_meeting_live_paused", { paused: !status.paused })); }
        catch (e) { setError(String(e)); }
        finally { setBusy(false); }
    };
    const state = status.paused ? "Paused" : catchingUp
        ? `Catching up · ${formatSeconds(Math.round((status.catch_up_done_ms ?? 0) / 1000))} of ${formatSeconds(Math.round((status.catch_up_total_ms ?? 0) / 1000))}`
        : "Live";

    return (
        <section className="live-transcript" id="live-transcript" data-testid="live-transcript" aria-label="Live transcript">
            <div className="live-transcript-head">
                <button type="button" className="live-transcript-title" aria-expanded={open} onClick={() => setOpen(o => !o)} data-testid="live-transcript-toggle">
                    Transcript so far
                </button>
                <span className={`live-transcript-state${status.paused ? " live-transcript-state--paused" : ""}`} role="status" data-testid="live-transcript-state">
                    {!status.paused && <i aria-hidden="true" />}{state}
                </span>
                <button type="button" className="live-transcript-btn" id="live-transcript-pause" data-testid="live-transcript-pause" disabled={busy} onClick={() => void toggle()}
                    title={status.paused ? "Transcribe everything said so far, then keep up as the call goes on" : "Stop transcribing to save power; the recording carries on"}>
                    {status.paused ? <><IconPlay size={11} /> Transcribe now</> : <><IconPause size={11} /> Pause</>}
                </button>
            </div>
            {catchingUp && (
                <span className="live-transcript-progress" aria-hidden="true">
                    <span style={{ width: `${Math.min(100, ((status.catch_up_done_ms ?? 0) / Math.max(1, status.catch_up_total_ms ?? 1)) * 100)}%` }} />
                </span>
            )}
            {error && <p className="live-transcript-error" role="alert">{error}</p>}
            {open && (status.pieces.length ? (
                <ol className="live-transcript-list" ref={listRef} data-testid="live-transcript-list"
                    onScroll={e => { const el = e.currentTarget; stickToEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24; }}>
                    {status.pieces.map(p => (
                        <li key={`${p.start_ms}-${p.text.slice(0, 12)}`}>
                            <time>{formatSeconds(Math.round(p.start_ms / 1000))}</time>
                            <span>{p.text}</span>
                        </li>
                    ))}
                </ol>
            ) : (
                <p className="live-transcript-empty">{status.paused
                    ? "Not transcribing yet. Press Transcribe now to see what's been said; the recording keeps going either way."
                    : "Listening… lines appear here a few seconds after they're said."}</p>
            ))}
            {open && status.pieces.length > 0 && <p className="live-transcript-note">Speakers are added when the call ends.</p>}
        </section>
    );
}
