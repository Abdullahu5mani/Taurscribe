import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { settingsStore } from "../settings/store";
import { EXIT_MS, usePresence } from "../shared/usePresence";
interface DuplicateReport { groups: { kind: string; meeting_ids: number[] }[]; checked_meetings: number; unavailable_audio: number }
const counted = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;
export function MeetingHistoryControls({ count, label = counted(count, "meeting"), onSelect }: { count: number; label?: string; onSelect: (id: number) => void }) {
    const [limit, setLimit] = useState<number | null>(null);
    const [draft, setDraft] = useState("");
    const [ready, setReady] = useState(false);
    const [error, setError] = useState("");
    const [busy, setBusy] = useState(false);
    const [report, setReport] = useState<DuplicateReport | null>(null);
    const mutation = useRef(false);
    // The panel floats over the list; closing waits for its fade (EXIT_MS) before <details> shuts.
    const [open, setOpen] = useState(false);
    const panel = usePresence(open, EXIT_MS);
    useEffect(() => {
        let active = true;
        void settingsStore().then(store => store.get<number>("meeting_history_limit")).then(value => {
            if (!active) return;
            const valid = value != null && Number.isSafeInteger(value) && value > 0 ? value : null;
            setLimit(valid); setDraft(valid == null ? "" : String(valid)); setReady(true);
        }).catch(err => { if (active) { setError(String(err)); setReady(true); } });
        return () => { active = false; };
    }, []);
    const save = async () => {
        if (mutation.current) return;
        const value = draft.trim() ? Number(draft) : null;
        if (value != null && (!Number.isSafeInteger(value) || value < 1)) { setError("Enter a positive whole number, or leave blank for unlimited."); return; }
        mutation.current = true; setBusy(true); setError("");
        try {
            const store = await settingsStore(); await store.set("meeting_history_limit", value); await store.save(); setLimit(value);
        } catch (err) { setError(String(err)); }
        finally { mutation.current = false; setBusy(false); }
    };
    const check = async () => {
        if (mutation.current) return;
        mutation.current = true; setBusy(true); setError(""); setReport(null);
        try { setReport(await invoke<DuplicateReport>("check_duplicate_meetings")); }
        catch (err) { setError(String(err)); }
        finally { mutation.current = false; setBusy(false); }
    };
    return <div className="meeting-history-controls">
        <span className="meeting-history-count">{label}</span>
        <details className="meeting-history-settings" open={panel.render || undefined}>
        <summary onClick={event => { event.preventDefault(); setOpen(value => !value); }}>Manage history</summary>
        <div className={`meeting-history-settings-body${panel.leaving ? " is-collapsing" : ""}`}>
        <label>Meeting limit <input id="meeting-history-limit-input" data-testid="meeting-history-limit-input" type="number" min="1" step="1" placeholder="Unlimited" aria-label="Meeting history advisory limit"
            value={draft} disabled={!ready || busy} onChange={event => setDraft(event.target.value)} /></label>
        <button id="meeting-history-save-limit-btn" data-testid="meeting-history-save-limit-btn" type="button" className="turn-clip-btn" onClick={save} disabled={!ready || busy}>Save limit</button>
        
        <button id="meeting-history-check-duplicates-btn" data-testid="meeting-history-check-duplicates-btn" type="button" className="turn-clip-btn" onClick={check} disabled={busy}>{busy ? "Working…" : "Check duplicates"}</button>
        <small>The limit is a reminder. Every meeting is kept and new meetings can still be saved.</small>

        {error && <p id="meeting-history-error" data-testid="meeting-history-error" role="alert">{error}</p>}
        {report && <div id="meeting-history-duplicate-report" data-testid="meeting-history-duplicate-report" role="status"><p>{report.groups.length ? counted(report.groups.length, "duplicate candidate") : "No duplicate candidates found"} · {counted(report.checked_meetings, "meeting")} checked. {report.unavailable_audio > 0 ? `${counted(report.unavailable_audio, "recording")} unavailable; ${report.unavailable_audio === 1 ? "its transcript was" : "transcripts were"} still checked.` : ""}</p>
            {report.groups.map((group, index) => <div key={index}><span>{group.kind === "identical_recording" ? "Identical recording" : "Matching transcript and duration — review to confirm"}: </span>
                {group.meeting_ids.map(id => <button id={`meeting-history-open-${index}-${id}`} data-testid={`meeting-history-open-${index}-${id}`} type="button" key={id} className="turn-clip-btn" aria-label={`Open meeting ${id}`} onClick={() => onSelect(id)}>Open meeting #{id}</button>)}
            </div>)}
        </div>}
        </div></details>
        {limit != null && count >= limit && <p id="meeting-history-limit-reached" data-testid="meeting-history-limit-reached" role="status">You have reached your {limit}-meeting reminder.</p>}
    </div>;
}
