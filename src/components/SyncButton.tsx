import { useCallback, useEffect, useRef, useState, type CSSProperties } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";
import { useSyncDevices, type SyncDevice } from "../utils/syncDevices";
import { deviceColor, deviceColorVar } from "../utils/deviceColors";
import { peerLine, type SetupPeer, type SetupStatus } from "./settings/SyncSetupPanel";
import { syncedAgo, type SyncReport, type SyncStatus } from "./settings/SyncFolderCard";
import "../deviceColors.css";
import "./SyncButton.css";

/** What a finished sync brought in or sent, in a few words. */
export function syncResult(r: SyncReport | null): string {
    if (!r) return "Synced.";
    const got = r.imported + (r.dictations_received ?? 0);
    const parts = [
        got && `${got} new`,
        r.updated && `${r.updated} updated`,
        r.removed + (r.dictations_removed ?? 0) && `${r.removed + (r.dictations_removed ?? 0)} removed`,
        r.exported + (r.dictations_sent ?? 0) && `${r.exported + (r.dictations_sent ?? 0)} sent`,
    ].filter(Boolean);
    return parts.length ? `Synced · ${parts.join(", ")}` : "Everything is up to date.";
}

/** The sync folder's computer for a Syncthing peer: they share the computer's name. */
const deviceFor = (peer: SetupPeer, devices: SyncDevice[]) =>
    devices.find(d => d.name.trim().toLowerCase() === peer.name.trim().toLowerCase());

/** Sync now, from anywhere: the header button and Quick settings share it. */
export function useSyncNow() {
    const { enabled } = useSyncDevices();
    const [status, setStatus] = useState<SyncStatus | null>(null);
    const [setup, setSetup] = useState<SetupStatus | null>(null);
    const [syncing, setSyncing] = useState(false);
    const [result, setResult] = useState<{ text: string; ok: boolean } | null>(null);

    useEffect(() => {
        if (!enabled) return;
        let disposed = false;
        invoke<SyncStatus>("get_meeting_sync").then(s => { if (!disposed) setStatus(s); }).catch(() => {});
        const off = listen<SyncStatus>(EVENTS.meetingSyncStatus, e => setStatus(e.payload));
        return () => { disposed = true; off.then(f => f()).catch(() => {}); };
    }, [enabled]);

    const loadSetup = useCallback(() => invoke<SetupStatus>("sync_setup_status").then(setSetup).catch(() => {}), []);

    const syncNow = useCallback(async () => {
        setSyncing(true); setResult(null);
        try {
            // Syncthing first: look the folder over and call computers that aren't connected.
            let unreachable: string[] = [];
            if (setup?.running ?? true) {
                const s = await invoke<SetupStatus>("sync_setup_refresh").catch(() => null);
                if (s) { setSetup(s); unreachable = s.paired.filter(p => !p.connected).map(p => p.name); }
            }
            const s = await invoke<SyncStatus>("sync_meetings_now");
            setStatus(s);
            if (s.last_error) setResult({ text: s.last_error, ok: false });
            else if (unreachable.length) setResult({ text: `${syncResult(s.last_report).replace(/\.$/, "")} · couldn’t reach ${unreachable.length === 1 ? unreachable[0] : `${unreachable.length} computers`}.`, ok: false });
            else setResult({ text: syncResult(s.last_report), ok: true });
        } catch (e) {
            setResult({ text: String(e), ok: false });
        } finally {
            setSyncing(false);
        }
    }, [setup?.running]);

    // The result stays a while, then gives way to "last synced".
    useEffect(() => {
        if (!result) return;
        const t = setTimeout(() => setResult(null), 6000);
        return () => clearTimeout(t);
    }, [result]);

    return { enabled, status, setup, loadSetup, syncing: syncing || !!status?.running, result, syncNow };
}

function SyncGlyph({ size = 14 }: { size?: number }) {
    return (
        <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <path d="M20 11a8 8 0 0 0-14.3-4.9L4 8" /><path d="M4 4v4h4" />
            <path d="M4 13a8 8 0 0 0 14.3 4.9L20 16" /><path d="M20 20v-4h-4" />
        </svg>
    );
}

/** "Last synced 4 min ago", or the result of the sync just run. */
function SyncLine({ s }: { s: ReturnType<typeof useSyncNow> }) {
    const [, tick] = useState(0);
    useEffect(() => { const t = setInterval(() => tick(n => n + 1), 30_000); return () => clearInterval(t); }, []);
    if (s.syncing) return <span className="sync-now-line" key="syncing">Syncing…</span>;
    if (s.result) return <span className={`sync-now-line${s.result.ok ? "" : " sync-now-line--warn"}`} key={s.result.text} role="status" data-testid="sync-now-result" id="sync-now-result">{s.result.text}</span>;
    if (s.status?.last_error) return <span className="sync-now-line sync-now-line--warn" key="error">{s.status.last_error}</span>;
    return <span className="sync-now-line" key="last">{s.status?.last_sync ? `Last synced ${syncedAgo(s.status.last_sync)}` : "Not synced yet"}</span>;
}

/** The header's Sync button and its panel: sync now, and how each computer is doing. */
export function SyncButton({ onOpenSettings }: { onOpenSettings?: () => void }) {
    const s = useSyncNow();
    const { devices } = useSyncDevices();
    const [open, setOpen] = useState(false);
    const wrap = useRef<HTMLDivElement | null>(null);
    const { loadSetup } = s;

    // While open, keep each computer's state fresh.
    useEffect(() => {
        if (!open) return;
        void loadSetup();
        const t = setInterval(() => void loadSetup(), 4000);
        const onDown = (e: MouseEvent) => { if (wrap.current && !wrap.current.contains(e.target as Node)) setOpen(false); };
        const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") setOpen(false); };
        document.addEventListener("mousedown", onDown);
        window.addEventListener("keydown", onKey);
        return () => { clearInterval(t); document.removeEventListener("mousedown", onDown); window.removeEventListener("keydown", onKey); };
    }, [open, loadSetup]);

    if (!s.enabled) return null;
    const peers = s.setup?.paired ?? [];
    const trouble = !!s.status?.last_error || (s.result && !s.result.ok);

    return (
        <div className="sync-btn-wrap" ref={wrap}>
            <button type="button" id="sync-btn" data-testid="sync-btn" className={`top-settings-btn sync-btn${s.syncing ? " sync-btn--busy" : ""}`}
                title={s.syncing ? "Syncing…" : "Sync"} aria-label="Sync" aria-expanded={open} aria-controls="sync-panel" onClick={() => setOpen(o => !o)}>
                <SyncGlyph />
                {trouble && <span className="sync-btn-alert" aria-hidden="true" />}
            </button>
            {open && (
                <div className="sync-panel" id="sync-panel" data-testid="sync-panel" role="group" aria-label="Sync">
                    <div className="sync-panel-head">
                        <SyncLine s={s} />
                        <button type="button" className="sync-now-btn" id="sync-now" data-testid="sync-now" disabled={s.syncing} onClick={() => void s.syncNow()}>
                            <span className={s.syncing ? "sync-now-spin" : undefined}><SyncGlyph size={12} /></span>
                            {s.syncing ? "Syncing…" : "Sync now"}
                        </button>
                    </div>
                    {peers.length > 0 ? (
                        <ul className="sync-panel-list" aria-label="Computers">
                            {peers.map(p => {
                                const line = peerLine(p);
                                const d = deviceFor(p, devices);
                                return (
                                    <li key={p.id} className="sync-panel-peer" data-state={p.state} id={`sync-panel-peer-${p.id}`} data-testid={`sync-panel-peer-${p.id}`}>
                                        <i className="device-dot" aria-hidden="true" style={d ? { "--dot": deviceColorVar(deviceColor(d)) } as CSSProperties : undefined} />
                                        <span className="sync-panel-peer-text">
                                            <span className="sync-panel-peer-name" title={p.name}>{p.name}</span>
                                            <span className={`sync-panel-peer-state sync-panel-peer-state--${line.tone}`} key={line.text}>
                                                {p.state === "up_to_date" ? "up to date · connected now" : line.text}
                                            </span>
                                        </span>
                                    </li>
                                );
                            })}
                        </ul>
                    ) : s.setup && (
                        <p className="sync-panel-empty">No other computers paired yet.</p>
                    )}
                    {onOpenSettings && (
                        <button type="button" className="sync-panel-settings" id="sync-panel-settings" data-testid="sync-panel-settings" onClick={() => { setOpen(false); onOpenSettings(); }}>
                            Sync settings…
                        </button>
                    )}
                </div>
            )}
        </div>
    );
}

/** Quick settings' Sync row: the same Sync now, with when it last ran. */
export function SyncQuickRow() {
    const s = useSyncNow();
    if (!s.enabled) return null;
    return (
        <div className="qs-row sync-quick-row">
            <div className="qs-row-left">
                <span className="qs-row-label">Sync</span>
                <span className="qs-row-hint"><SyncLine s={s} /></span>
            </div>
            <div className="qs-row-right">
                <button type="button" className="sync-now-btn" id="qs-sync-now" data-testid="qs-sync-now" disabled={s.syncing} onClick={() => void s.syncNow()}>
                    <span className={s.syncing ? "sync-now-spin" : undefined}><SyncGlyph size={12} /></span>
                    {s.syncing ? "Syncing…" : "Sync now"}
                </button>
            </div>
        </div>
    );
}
