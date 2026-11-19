import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";
import "./SyncPairRequestCard.css";
import type { SetupPeer, SetupStatus } from "./settings/SyncSetupPanel";

/**
 * Tells you when another computer asks to sync with this one, wherever you
 * are in the app, so you don't have to open Settings → Sync to see it.
 * The backend sends the full list of requests whenever it changes
 * (sync_setup.rs `watch_requests`); "Later" hides a request until it is
 * asked again, and it stays under Settings → Sync meanwhile.
 */
export function SyncPairRequestCard() {
    const [requests, setRequests] = useState<SetupPeer[]>([]);
    const [later, setLater] = useState<string[]>([]);
    const [busy, setBusy] = useState<string | null>(null);
    const [error, setError] = useState<{ id: string; message: string } | null>(null);
    const [paired, setPaired] = useState<string | null>(null);

    useEffect(() => {
        let disposed = false;
        let heard = false;
        const take = (list: SetupPeer[]) => {
            if (disposed) return;
            setRequests(list);
            // A request that went away and comes back is news again.
            setLater(prev => prev.filter(id => list.some(p => p.id === id)));
        };
        // Requests that arrived before this window was open.
        // An event that lands first is newer, so the status answer then gives way.
        invoke<SetupStatus>("sync_setup_status").then(s => { if (!heard) take(s.requests ?? []); }).catch(() => {});
        const unlisten = listen<SetupPeer[]>(EVENTS.syncPairRequests, e => { heard = true; take(e.payload ?? []); });
        return () => { disposed = true; void unlisten.then(u => u()); };
    }, []);

    useEffect(() => {
        if (!paired) return;
        const t = setTimeout(() => setPaired(null), 4000);
        return () => clearTimeout(t);
    }, [paired]);

    const accept = async (p: SetupPeer) => {
        setBusy(p.id);
        setError(null);
        try {
            await invoke("sync_setup_accept", { id: p.id, name: p.name });
            setRequests(prev => prev.filter(r => r.id !== p.id));
            setPaired(p.name);
        } catch (e) {
            setError({ id: p.id, message: String(e) });
        } finally {
            setBusy(null);
        }
    };

    const shown = requests.filter(p => !later.includes(p.id));
    if (!shown.length && !paired) return null;
    const kind = (p: SetupPeer) => (p.platform === "macos" ? "Mac" : p.platform === "windows" ? "Windows computer" : "computer");

    return (
        <div className="sync-pair-toasts" id="sync-pair-requests" data-testid="sync-pair-requests">
            {shown.map(p => (
                <section
                    key={p.id}
                    id={`sync-pair-request-${p.id}`}
                    data-testid={`sync-pair-request-${p.id}`}
                    className="sync-pair-toast"
                    role="alert"
                    aria-label={`${p.name} wants to sync with this computer`}
                >
                    <div className="sync-pair-toast__body">
                        <div className="sync-pair-toast__title">{p.name} wants to sync</div>
                        <div className="sync-pair-toast__message">
                            {error?.id === p.id
                                ? `Couldn't pair: ${error.message}`
                                : `Accept to share meetings and dictations with this ${kind(p)}.`}
                        </div>
                    </div>
                    <div className="sync-pair-toast__actions">
                        <button
                            type="button"
                            id={`sync-pair-accept-${p.id}`}
                            data-testid={`sync-pair-accept-${p.id}`}
                            className="sync-pair-toast__btn sync-pair-toast__btn--primary"
                            disabled={busy !== null}
                            onClick={() => void accept(p)}
                        >
                            {busy === p.id ? "Pairing…" : "Accept"}
                        </button>
                        <button
                            type="button"
                            id={`sync-pair-later-${p.id}`}
                            data-testid={`sync-pair-later-${p.id}`}
                            className="sync-pair-toast__btn"
                            disabled={busy === p.id}
                            onClick={() => setLater(prev => [...prev, p.id])}
                        >
                            Later
                        </button>
                    </div>
                </section>
            ))}
            {paired && !shown.length && (
                <section
                    id="sync-pair-done"
                    data-testid="sync-pair-done"
                    className="sync-pair-toast sync-pair-toast--done"
                    role="status"
                >
                    <div className="sync-pair-toast__body">
                        <div className="sync-pair-toast__title">Paired with {paired}</div>
                        <div className="sync-pair-toast__message">Meetings and dictations will start syncing in a minute.</div>
                    </div>
                </section>
            )}
        </div>
    );
}
