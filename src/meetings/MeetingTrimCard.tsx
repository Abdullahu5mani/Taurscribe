import { useEffect, useState } from "react";
import type { DiarizedTurn } from "../shared/types/meetings";
import { formatDurationMs } from "../shared/formatTime";

export interface TrimReport {
    duration_ms: number;
    removed_ms: number;
    removed_turns: number;
    original_kept: string | null;
}

/** `h:mm:ss` or `m:ss` from milliseconds. */
export function clockOf(ms: number): string {
    const total = Math.max(0, Math.round(ms / 1000));
    const h = Math.floor(total / 3600), m = Math.floor((total % 3600) / 60), s = total % 60;
    const ss = String(s).padStart(2, "0");
    return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

/** Milliseconds from `h:mm:ss`, `m:ss` or plain seconds; null when unreadable. */
export function parseClock(text: string): number | null {
    const parts = text.trim().split(":");
    if (!parts.length || parts.length > 3 || parts.some(p => !/^\d+(\.\d+)?$/.test(p.trim()))) return null;
    const seconds = parts.reduce((total, p) => total * 60 + Number(p), 0);
    return Number.isFinite(seconds) ? Math.round(seconds * 1000) : null;
}

/** Turns the trim drops: mostly outside the kept stretch (as the backend decides). */
export function droppedTurns(turns: DiarizedTurn[], start: number, end: number): number {
    return turns.filter(t => {
        const overlap = Math.min(t.end_ms, end) - Math.max(t.start_ms, start);
        return overlap <= 0 || overlap * 2 < Math.max(1, t.end_ms - t.start_ms);
    }).length;
}

/** Where the talking stopped, when a long quiet stretch follows (a recording left running). */
export function runawayEnd(turns: DiarizedTurn[], durationMs: number): number | null {
    const spoken = turns.filter(t => t.speaker_id !== "background" && t.text.trim());
    if (!spoken.length) return null;
    const last = Math.max(...spoken.map(t => t.end_ms));
    const end = Math.min(durationMs, last + 5_000);
    return durationMs - end >= 60_000 ? end : null;
}

/**
 * Trim a recording to the part worth keeping: a recording left running after
 * the meeting (or started early) loses its silent or unrelated ends.
 */
export function MeetingTrimCard({ meetingId, durationMs, turns, positionMs, disabled, onTrim }: {
    meetingId: number;
    durationMs: number;
    turns: DiarizedTurn[];
    /** The player's position, for "Use playback position". Null when it can't play. */
    positionMs: number | null;
    disabled: boolean;
    onTrim: (startMs: number, endMs: number) => Promise<TrimReport>;
}) {
    const [startText, setStartText] = useState("0:00");
    const [endText, setEndText] = useState(() => clockOf(durationMs));
    const [confirming, setConfirming] = useState(false);
    const [working, setWorking] = useState(false);
    const [error, setError] = useState("");
    const [done, setDone] = useState("");

    // Another meeting, or this one after a trim: start from its whole length.
    useEffect(() => {
        setStartText("0:00"); setEndText(clockOf(durationMs)); setConfirming(false); setError("");
    }, [meetingId, durationMs]);
    useEffect(() => { setDone(""); }, [meetingId]);

    const start = parseClock(startText), end = parseClock(endText);
    // The box shows whole seconds: left at the full length, it keeps the last part second too.
    const keepEnd = end === null ? null : end === parseClock(clockOf(durationMs)) ? durationMs : Math.min(end, durationMs);
    const problem = start === null || end === null ? "Use a time like 1:05 or 1:02:30."
        : keepEnd! - start < 1_000 ? "Keep at least a second." : null;
    const changes = !problem && start !== null && keepEnd !== null && (start > 0 || keepEnd < durationMs);
    const lost = changes ? droppedTurns(turns, start!, keepEnd!) : 0;
    const suggestion = runawayEnd(turns, durationMs);

    const removedText = () => {
        const parts = [
            start! > 0 && `${formatDurationMs(start!)} from the start`,
            keepEnd! < durationMs && `${formatDurationMs(durationMs - keepEnd!)} from the end`,
        ].filter(Boolean);
        return `Removes ${parts.join(" and ")}${lost ? `; ${lost} transcript line${lost === 1 ? " goes" : "s go"} with it` : ""}.`;
    };

    const trim = async () => {
        if (!changes) return;
        if (!confirming) { setConfirming(true); return; }
        setWorking(true); setError("");
        try {
            const r = await onTrim(start!, keepEnd!);
            setConfirming(false);
            setDone(`Trimmed to ${clockOf(r.duration_ms)}.${r.original_kept ? " The untrimmed recording was kept aside in the meetings folder (audio › before-trim)." : ""}`);
        } catch (e) {
            setError(String(e));
        } finally {
            setWorking(false);
        }
    };

    const position = positionMs === null ? null : Math.min(durationMs, Math.max(0, positionMs));
    return (
        <div className="meeting-maintenance-card meeting-trim-card" id="meeting-trim-card" data-testid="meeting-trim-card">
            <h3>Trim recording</h3>
            <p>Left it running after the meeting, or started early? Keep only the part you want; the transcript, bookmarks and action items move with it.</p>
            {suggestion !== null && (
                <button type="button" className="meeting-trim-suggest" id="meeting-trim-suggest" data-testid="meeting-trim-suggest" disabled={disabled || working}
                    onClick={() => { setEndText(clockOf(suggestion)); setConfirming(false); }}>
                    Nobody speaks after {clockOf(suggestion)}: keep up to there
                </button>
            )}
            <div className="meeting-trim-fields">
                <label>Keep from
                    <input id="meeting-trim-start" data-testid="meeting-trim-start" type="text" inputMode="numeric" value={startText} disabled={disabled || working}
                        onChange={e => { setStartText(e.target.value); setConfirming(false); }} aria-label="Keep from (time)" />
                </label>
                {position !== null && (
                    <button type="button" className="turn-clip-btn" id="meeting-trim-start-here" data-testid="meeting-trim-start-here" disabled={disabled || working}
                        onClick={() => { setStartText(clockOf(position)); setConfirming(false); }} title="Start from where playback is now">Use {clockOf(position)}</button>
                )}
                <label>to
                    <input id="meeting-trim-end" data-testid="meeting-trim-end" type="text" inputMode="numeric" value={endText} disabled={disabled || working}
                        onChange={e => { setEndText(e.target.value); setConfirming(false); }} aria-label="Keep until (time)" />
                </label>
                {position !== null && (
                    <button type="button" className="turn-clip-btn" id="meeting-trim-end-here" data-testid="meeting-trim-end-here" disabled={disabled || working}
                        onClick={() => { setEndText(clockOf(position)); setConfirming(false); }} title="End where playback is now">Use {clockOf(position)}</button>
                )}
                <span className="meeting-trim-of">of {clockOf(durationMs)}</span>
            </div>
            <p id="meeting-trim-summary" className={`meeting-trim-summary${problem ? " meeting-trim-summary--warn" : ""}`} data-testid="meeting-trim-summary" role="status">
                {problem ?? (changes ? removedText() : "Change a time to trim.")}
            </p>
            <div className="meeting-speaker-tools">
                <button type="button" className={`detail-tool-btn${confirming ? " danger" : ""}`} id="meeting-trim-btn" data-testid="meeting-trim-btn"
                    disabled={disabled || working || !changes} onClick={() => void trim()}>
                    {working ? "Trimming…" : confirming ? "Trim for good" : "Trim…"}
                </button>
                {confirming && !working && <>
                    <span>The cut parts are removed from this meeting. The untrimmed recording is kept aside, not deleted.</span>
                    <button type="button" className="turn-clip-btn" id="meeting-trim-cancel" data-testid="meeting-trim-cancel" onClick={() => setConfirming(false)}>Cancel</button>
                </>}
            </div>
            {error && <p id="meeting-trim-error" data-testid="meeting-trim-error" className="meeting-trim-error" role="alert">{error}</p>}
            {done && !error && <p className="meeting-trim-done" data-testid="meeting-trim-done">{done}</p>}
        </div>
    );
}
