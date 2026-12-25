import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";
import { formatSeconds } from "../shared/formatTime";
import { IconCheck, IconCopy, IconPause, IconPlay } from "../shared/Icons";
import "./LiveMeetingTranscript.css";
import { copyText } from "../shared/clipboard";

export interface LivePiece { start_ms: number; end_ms: number; text: string; catch_up: boolean }
export interface LiveStatus {
    active: boolean;
    paused: boolean;
    position_ms: number;
    catch_up_done_ms: number | null;
    catch_up_total_ms: number | null;
    pieces: LivePiece[];
    /** Paused by the load watcher (meeting_load.rs), not by you. */
    auto_paused?: boolean;
    /** How hard the computer is working during the call, and why. */
    load?: "normal" | "strained" | "paused";
    load_reason?: "behind" | "hot" | null;
}

/** What the load watcher is doing, in a sentence, or null when it isn't. */
export const loadNote = (status: Pick<LiveStatus, "auto_paused" | "load" | "load_reason" | "paused">) => {
    const why = status.load_reason === "hot" ? "running hot" : "struggling to keep up";
    if (status.paused && status.auto_paused) {
        return `Live transcript paused because your computer is ${why}. The recording carries on, and the full transcript is made after the call. It picks up again by itself once things calm down.`;
    }
    if (status.load && status.load !== "normal") {
        return `Your computer is ${why}, so other background work is on hold to keep the call smooth.`;
    }
    return null;
};

const insertPiece = (pieces: LivePiece[], piece: LivePiece) => {
    if (pieces.some(p => p.start_ms === piece.start_ms && p.text === piece.text)) return pieces;
    const at = pieces.findIndex(p => p.start_ms > piece.start_ms);
    return at < 0 ? [...pieces, piece] : [...pieces.slice(0, at), piece, ...pieces.slice(at)];
};

/** The transcript so far as plain text, ready to paste into a chat assistant. */
export const liveTranscriptText = (status: LiveStatus) => {
    const recorded = formatSeconds(Math.round(Math.max(status.position_ms, ...status.pieces.map(p => p.end_ms)) / 1000));
    const notes = ["speakers aren't identified yet"];
    if (status.catch_up_total_ms != null) notes.push("still catching up, so some earlier lines may be missing");
    return [
        `Meeting transcript so far (${recorded} recorded; ${notes.join("; ")}):`,
        "",
        ...status.pieces.map(p => `[${formatSeconds(Math.round(p.start_ms / 1000))}] ${p.text.trim()}`),
    ].join("\n");
};

/**
 * What's been said so far in the call being recorded (meeting_live.rs). It
 * transcribes as you go, or waits until you ask ("Transcribe now"), which
 * first catches up on everything said so far. Pause stops the work to save
 * power. Speakers are worked out when the meeting ends.
 */
export function LiveMeetingTranscript({ variant = "bar", onOpen, className = "" }: {
    /** "pane" fills the meeting detail pane; "bar" is one line above the meeting list. */
    variant?: "pane" | "bar";
    /** Bar only: show the transcript in the pane instead of opening it in place. */
    onOpen?: () => void;
    className?: string;
} = {}) {
    const pane = variant === "pane";
    const [status, setStatus] = useState<LiveStatus | null>(null);
    const [openBar, setOpenBar] = useState(false);
    const open = pane || openBar;
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState("");
    const [copied, setCopied] = useState(false);
    useEffect(() => {
        if (!copied) return;
        const t = setTimeout(() => setCopied(false), 1500);
        return () => clearTimeout(t);
    }, [copied]);
    const listRef = useRef<HTMLOListElement | null>(null);
    const stickToEnd = useRef(true);
    // The line you're reading and how far it sat from the top of the list.
    // Catch-up inserts earlier lines above it; keep it where it was.
    const anchor = useRef<{ key: string; offset: number } | null>(null);
    const noteAnchor = (list: HTMLOListElement) => {
        const top = list.scrollTop;
        const line = Array.from(list.children).find(li => (li as HTMLElement).offsetTop + (li as HTMLElement).offsetHeight > top) as HTMLElement | undefined;
        anchor.current = line?.dataset.key ? { key: line.dataset.key, offset: line.offsetTop - top } : null;
    };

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

    // Follow the newest line unless you've scrolled up to read; then the line
    // you're reading stays put while lines are added above or below it.
    // Before paint, so it never visibly jumps.
    useLayoutEffect(() => {
        const list = listRef.current;
        if (!list) return;
        if (stickToEnd.current) {
            list.scrollTop = list.scrollHeight;
            return;
        }
        const a = anchor.current;
        const line = a && Array.from(list.children).find(li => (li as HTMLElement).dataset.key === a.key) as HTMLElement | undefined;
        if (a && line) list.scrollTop = line.offsetTop - a.offset;
    }, [status?.pieces.length, open]);

    if (!status?.active) return null;
    const catchingUp = status.catch_up_total_ms != null;
    const toggle = async () => {
        setBusy(true); setError("");
        try { setStatus(await invoke<LiveStatus>("set_meeting_live_paused", { paused: !status.paused })); }
        catch (e) { setError(String(e)); }
        finally { setBusy(false); }
    };
    // Copies whatever is there at the moment you press it.
    const copy = async () => {
        try { await copyText(liveTranscriptText(status)); setError(""); setCopied(true); }
        catch (e) { setError(`Couldn't copy: ${String(e)}`); }
    };
    const state = status.paused ? (status.auto_paused ? "Paused to ease the load" : "Paused") : catchingUp
        ? `Catching up · ${formatSeconds(Math.round((status.catch_up_done_ms ?? 0) / 1000))} of ${formatSeconds(Math.round((status.catch_up_total_ms ?? 0) / 1000))}`
        : "Live";

    return (
        <section className={`live-transcript live-transcript--${variant} ${className}`.trim()} id={pane ? "live-transcript" : "live-transcript-bar"} data-testid={pane ? "live-transcript" : "live-transcript-bar"} aria-label="Live transcript">
            <div className="live-transcript-head">
                {pane ? <h3 className="live-transcript-title">Transcript so far</h3> : onOpen ? (
                    // Another meeting is open: a plain button back to the live transcript.
                    <button type="button" className="live-transcript-btn live-transcript-btn--open" id="live-transcript-open"
                        onClick={onOpen} data-testid="live-transcript-toggle">
                        View live transcript
                    </button>
                ) : (
                    <button id="live-transcript-toggle" type="button" className="live-transcript-title" aria-expanded={open}
                        onClick={() => setOpenBar(o => !o)} data-testid="live-transcript-toggle">
                        Transcript so far
                    </button>
                )}
                {!pane && status.pieces.length > 0 && !open && <span className="live-transcript-last">{status.pieces[status.pieces.length - 1].text}</span>}
                <span id="live-transcript-state" className={`live-transcript-state${status.paused ? " live-transcript-state--paused" : ""}`} role="status" data-testid="live-transcript-state">
                    {!status.paused && <i aria-hidden="true" />}{state}
                </span>
                {status.pieces.length > 0 && (
                    <button id="live-transcript-copy" type="button" className="live-transcript-btn" data-testid="live-transcript-copy" onClick={() => void copy()}
                        aria-label="Copy the transcript so far" title="Copy the transcript so far, with times, to paste into ChatGPT or anywhere else">
                        <span className="copy-swap-icon" key={copied ? "done" : "copy"}>{copied ? <IconCheck size={11} /> : <IconCopy size={11} />}</span>{copied ? "Copied" : "Copy"}
                    </button>
                )}
                <button type="button" className="live-transcript-btn" id="live-transcript-pause" data-testid="live-transcript-pause" disabled={busy} onClick={() => void toggle()}
                    title={status.paused ? "Transcribe everything said so far, then keep up as the call goes on" : "Stop transcribing to save power; the recording carries on"}>
                    {status.paused ? <><IconPlay size={11} /> Transcribe now</> : <><IconPause size={11} /> Pause</>}
                </button>
            </div>
            {/* Always takes its line in the pane, so starting and finishing a catch-up doesn't shift the transcript. */}
            {(catchingUp || pane) && (
                <span className={`live-transcript-progress${catchingUp ? "" : " live-transcript-progress--idle"}`} aria-hidden="true">
                    <span style={{ width: `${catchingUp ? Math.min(100, ((status.catch_up_done_ms ?? 0) / Math.max(1, status.catch_up_total_ms ?? 1)) * 100) : 0}%` }} />
                </span>
            )}
            {error && <p id="live-transcript-error" data-testid="live-transcript-error" className="live-transcript-error" role="alert">{error}</p>}
            {loadNote(status) && <p id="live-transcript-load" className="live-transcript-load" role="status" data-testid="live-transcript-load">{loadNote(status)}</p>}
            {open && (status.pieces.length ? (
                <ol className="live-transcript-list" ref={listRef} data-testid="live-transcript-list"
                    onScroll={e => { const el = e.currentTarget; stickToEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24; noteAnchor(el); }}>
                    {status.pieces.map(p => (
                        <li key={`${p.start_ms}-${p.text.slice(0, 12)}`} data-key={`${p.start_ms}-${p.text.slice(0, 12)}`}>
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

/** The live lines of a stopped meeting, as plain text with times. */
export const liveDraftText = (title: string, pieces: LivePiece[]) => [
    `${title || "Meeting"}, live transcript (made while recording; speakers aren't identified yet):`,
    "",
    ...pieces.map(p => `[${formatSeconds(Math.round(p.start_ms / 1000))}] ${p.text.trim()}`),
].join("\n");

/**
 * What was transcribed live during a meeting that has stopped and is still
 * being processed (get_meeting_live_draft). Rough and without speakers; the
 * full transcript replaces it once processing finishes.
 */
export function LiveDraftTranscript({ title, pieces }: { title: string; pieces: LivePiece[] }) {
    const [copied, setCopied] = useState(false);
    const [error, setError] = useState("");
    useEffect(() => {
        if (!copied) return;
        const t = setTimeout(() => setCopied(false), 1500);
        return () => clearTimeout(t);
    }, [copied]);
    const copy = async () => {
        try { await copyText(liveDraftText(title, pieces)); setError(""); setCopied(true); }
        catch (e) { setError(`Couldn't copy: ${String(e)}`); }
    };
    return (
        <section className="live-transcript live-transcript--pane" id="live-draft" data-testid="live-draft" aria-label="Live transcript">
            <div className="live-transcript-head">
                <h3 className="live-transcript-title">{title || "Meeting"}</h3>
                <span id="live-draft-state" className="live-transcript-state" role="status" data-testid="live-draft-state">Live transcript · still processing</span>
                {pieces.length > 0 && (
                    <button id="live-draft-copy" type="button" className="live-transcript-btn" data-testid="live-draft-copy" onClick={() => void copy()}
                        aria-label="Copy the live transcript" title="Copy the live transcript, with times">
                        <span className="copy-swap-icon" key={copied ? "done" : "copy"}>{copied ? <IconCheck size={11} /> : <IconCopy size={11} />}</span>{copied ? "Copied" : "Copy"}
                    </button>
                )}
            </div>
            <p className="live-transcript-note">Transcribed as the call happened, so it's rougher and has no speakers. The full transcript replaces it when processing finishes.</p>
            {error && <p id="live-draft-error" data-testid="live-draft-error" className="live-transcript-error" role="alert">{error}</p>}
            {pieces.length ? (
                <ol className="live-transcript-list" data-testid="live-draft-list">
                    {pieces.map(p => (
                        <li key={`${p.start_ms}-${p.text.slice(0, 12)}`}>
                            <time>{formatSeconds(Math.round(p.start_ms / 1000))}</time>
                            <span>{p.text}</span>
                        </li>
                    ))}
                </ol>
            ) : <p className="live-transcript-empty">Nothing was transcribed live for this meeting.</p>}
        </section>
    );
}
