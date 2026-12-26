import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { EVENTS } from '../events';
import { createTask, useTask } from './backgroundTasks';

/** What `sync_setup_status` reports (sync_setup.rs). */
export interface SetupPeer {
    id: string; name: string; platform: string; paired: boolean; connected: boolean;
    /** Paired computers: "up_to_date" | "sending" | "waiting" | "never" | "unreachable" | "paused". */
    state?: string;
    last_seen?: string | null;
    need_items?: number;
}
export interface SetupStatus {
    available: boolean;
    installed: boolean;
    running: boolean;
    folder: string | null;
    paired: SetupPeer[];
    nearby: SetupPeer[];
    requests: SetupPeer[];
    error: string | null;
    folder_state?: string;
    receiving?: number;
    folder_errors?: string[];
}

const MB = 1024 * 1024;

/** "a moment ago", "4 min ago", "3 h ago", "2 days ago". */
export function seenAgo(iso: string, now = Date.now()): string {
    const s = Math.max(0, Math.round((now - Date.parse(iso)) / 1000));
    if (s < 60) return 'a moment ago';
    if (s < 3600) return `${Math.round(s / 60)} min ago`;
    if (s < 86400) return `${Math.round(s / 3600)} h ago`;
    const d = Math.round(s / 86400);
    return d === 1 ? 'yesterday' : `${d} days ago`;
}

const items = (n: number) => `${n} ${n === 1 ? 'item' : 'items'}`;

/** What a paired computer is doing, in words, and whether Reconnect helps. */
export function peerLine(p: SetupPeer, now = Date.now()): { text: string; tone: 'ok' | 'busy' | 'wait' | 'off'; reconnect: boolean } {
    const seen = p.last_seen ? `last seen ${seenAgo(p.last_seen, now)}` : null;
    switch (p.state) {
        case 'sending': return { text: `sending ${items(p.need_items ?? 0)}`, tone: 'busy', reconnect: false };
        case 'waiting': return { text: 'connected · waiting for it to accept', tone: 'wait', reconnect: false };
        case 'never': return { text: 'hasn’t connected yet · open Taurscribe on it and accept', tone: 'off', reconnect: true };
        case 'unreachable': return { text: `can’t reach it${seen ? ` · ${seen}` : ''}`, tone: 'off', reconnect: true };
        case 'paused': return { text: 'paused', tone: 'off', reconnect: true };
        case 'up_to_date': return { text: 'up to date', tone: 'ok', reconnect: false };
        // An older backend only says connected or not.
        default: return p.connected ? { text: 'connected', tone: 'ok', reconnect: false } : { text: 'not connected right now', tone: 'off', reconnect: true };
    }
}

/** "Set up syncing", which downloads Syncthing and can outlast the panel. */
interface Enable {
    running: boolean;
    progress: [number, number] | null;
    error: string;
    /** What it ended with when it worked, for whichever panel is open then. */
    result: SetupStatus | null;
}
export const enableTask = createTask<Enable>({ running: false, progress: null, error: '', result: null }, s => s.running);

export async function enableSync() {
    if (enableTask.get().running) return;
    enableTask.set({ running: true, progress: null, error: '', result: null });
    let stop: (() => void) | undefined;
    try {
        stop = await listen<[number, number]>(EVENTS.syncSetupProgress, e => enableTask.set({ progress: e.payload })).catch(() => undefined);
        const result = await invoke<SetupStatus>('sync_setup_enable');
        enableTask.set({ running: false, progress: null, result });
    } catch (e) {
        enableTask.set({ error: String(e) });
    } finally {
        stop?.();
        enableTask.set({ running: false, progress: null });
    }
}

/** What the button says meanwhile. */
export const enableProgress = ({ progress }: Pick<Enable, 'progress'>) => progress && progress[1]
    ? `Downloading Syncthing · ${Math.round(progress[0] / MB)} of ${Math.round(progress[1] / MB)} MB` : 'Setting up…';

/**
 * One-click syncing: Taurscribe installs and runs Syncthing, finds your other
 * computers on this network, and pairs with a press on each side.
 * `onEnabled` refreshes the sync card once the shared folder is in use.
 */
export function SyncSetupPanel({ syncOn, onEnabled, onChooseFolder, latest }: {
    syncOn: boolean;
    onEnabled: () => void;
    onChooseFolder: () => void;
    /** A status the card got from a setup command of its own (Stop syncing). */
    latest?: SetupStatus | null;
}) {
    const [setup, setSetup] = useState<SetupStatus | null>(null);
    const enable = useTask(enableTask);
    const [calling, setBusy] = useState(false);
    const [callError, setError] = useState('');
    const busy = calling || enable.running;
    const progress = enable.progress;
    const error = callError || enable.error;
    const [refreshing, setRefreshing] = useState(false);
    const [checked, setChecked] = useState<{ text: string; ok: boolean } | null>(null);
    const [trying, setTrying] = useState<string | null>(null);
    const [peerError, setPeerError] = useState<{ id: string; message: string } | null>(null);
    const [showErrors, setShowErrors] = useState(false);

    useEffect(() => { if (latest) setSetup(latest); }, [latest]);

    useEffect(() => {
        if (!checked) return;
        const t = setTimeout(() => setChecked(null), 4000);
        return () => clearTimeout(t);
    }, [checked]);

    useEffect(() => {
        let disposed = false;
        const load = () => invoke<SetupStatus>('sync_setup_status').then(s => { if (!disposed) setSetup(s); }).catch(() => {});
        void load();
        // Nearby computers and requests come and go.
        const timer = setInterval(load, 4000);
        return () => { disposed = true; clearInterval(timer); };
    }, []);

    // Set up: show it at once and let the card read the folder now in use.
    const seen = useRef(enable.result);
    useEffect(() => {
        if (!enable.result || enable.result === seen.current) return;
        seen.current = enable.result;
        setSetup(enable.result);
        onEnabled();
    }, [enable.result, onEnabled]);

    const run = async (cmd: string, args?: Record<string, unknown>) => {
        setBusy(true); setError(''); enableTask.set({ error: '' });
        try {
            setSetup(await invoke<SetupStatus>(cmd, args));
        } catch (e) {
            setError(String(e));
        } finally {
            setBusy(false);
        }
    };

    const refresh = async () => {
        setRefreshing(true); setError(''); enableTask.set({ error: '' }); setPeerError(null); setChecked(null);
        try {
            const next = await invoke<SetupStatus>('sync_setup_refresh');
            setSetup(next);
            const away = next.paired.filter(p => peerLine(p).reconnect);
            setChecked({
                ok: !away.length,
                text: !next.paired.length ? 'Checked the folder.'
                    : !away.length ? 'All computers are connected.'
                    : away.length === 1 ? `Couldn’t reach ${away[0].name}.` : `Couldn’t reach ${away.length} computers.`,
            });
        } catch (e) {
            setError(String(e));
        } finally {
            setRefreshing(false);
        }
    };

    const reconnect = async (p: SetupPeer) => {
        setTrying(p.id); setPeerError(null);
        try {
            setSetup(await invoke<SetupStatus>('sync_setup_reconnect', { id: p.id }));
        } catch (e) {
            setPeerError({ id: p.id, message: String(e) });
        } finally {
            setTrying(null);
        }
    };

    if (!setup) return null;

    // What Syncthing itself reports (not answering, failed to start), apart from a refused button press.
    const statusError = setup.error && setup.error !== error ? (
        <p className="storage-warning storage-warning--error" role="alert" id="sync-setup-status-error" data-testid="sync-setup-status-error">{setup.error}</p>
    ) : null;

    // Off: offer to set it up, or to use a folder you already sync.
    if (!setup.running) {
        if (syncOn) return null; // a folder of your own is in use
        return (
            <div className="sync-setup" id="sync-setup" data-testid="sync-setup">
                {setup.available && (
                    <>
                        <button type="button" id="sync-setup-enable" data-testid="sync-setup-enable" className="ghost-btn storage-primary" disabled={busy} onClick={() => { setError(''); void enableSync(); }}>
                            {busy ? <><span className="storage-spinner" /> {enableProgress({ progress })}</> : 'Set up syncing'}
                        </button>
                        <span className="storage-hint">
                            Installs Syncthing for Taurscribe ({setup.installed ? 'already downloaded' : 'about 15 MB'}), syncs <code>{setup.folder}</code>, and finds your other computers on this network.
                            No admin password; your Mac or PC may ask once to allow local network access.
                        </span>
                    </>
                )}
                <button type="button" id="sync-choose" data-testid="sync-choose" className={`ghost-btn${setup.available ? '' : ' storage-primary'}`} disabled={busy} onClick={onChooseFolder}>
                    Use a folder I already sync…
                </button>
                {statusError}
                {error && <p className="storage-warning storage-warning--error" role="alert" id="sync-setup-error" data-testid="sync-setup-error">{error}</p>}
            </div>
        );
    }

    const kind = (p: SetupPeer) => p.platform === 'macos' ? 'Mac' : p.platform === 'windows' ? 'Windows' : '';
    return (
        <div className="sync-setup sync-setup--on" id="sync-setup-on" data-testid="sync-setup">
            {setup.requests.map(p => (
                <div key={p.id} className="sync-request" role="alert" id={`sync-request-${p.id}`} data-testid={`sync-request-${p.id}`}>
                    <span><strong>{p.name}</strong> wants to sync with this computer.</span>
                    <button type="button" className="ghost-btn storage-primary" id={`sync-accept-${p.id}`} data-testid={`sync-accept-${p.id}`} disabled={busy} onClick={() => void run('sync_setup_accept', { id: p.id, name: p.name })}>Accept</button>
                    <button type="button" className="ghost-btn" id={`sync-ignore-${p.id}`} data-testid={`sync-ignore-${p.id}`} disabled={busy} onClick={() => void run('sync_setup_ignore', { id: p.id })}>Not now</button>
                </div>
            ))}
            <div className="sync-setup-head">
                <span className="sync-option-title">Syncing with</span>
                {checked && <span className={`storage-hint sync-checked${checked.ok ? '' : ' sync-checked--warn'}`} role="status" id="sync-refresh-result" data-testid="sync-refresh-result">{checked.text}</span>}
                <button type="button" id="sync-refresh" data-testid="sync-refresh" className="ghost-btn" disabled={busy || refreshing} onClick={() => void refresh()}
                    title="Look over the folder again and try every computer that isn't connected">
                    {refreshing ? <><span className="storage-spinner" /> Checking…</> : 'Refresh'}
                </button>
            </div>
            {statusError}
            <FolderHealth setup={setup} showErrors={showErrors} onToggle={() => setShowErrors(v => !v)} />
            {setup.paired.length ? (
                <ul className="sync-peers">
                    {setup.paired.map(p => {
                        const line = peerLine(p);
                        return (
                            <li key={p.id} className="sync-peer-row" id={`sync-paired-${p.id}`} data-testid={`sync-paired-${p.id}`} data-state={p.state ?? (p.connected ? 'connected' : 'off')}>
                                <i className={`sync-peer-dot sync-peer-dot--${line.tone}`} aria-hidden="true" />
                                <span className="sync-peer-text">
                                    <span className="sync-device-name" title={p.name}>{p.name}</span>
                                    {/* Keyed by what it says, so a change fades in rather than snapping. */}
                                    <span key={line.text} className="storage-hint sync-peer-state" id={`sync-paired-state-${p.id}`} data-testid={`sync-paired-state-${p.id}`}>
                                        {[kind(p), line.text].filter(Boolean).join(' · ')}
                                    </span>
                                    {peerError?.id === p.id && <span className="sync-peer-error" role="alert" id={`sync-paired-error-${p.id}`} data-testid={`sync-paired-error-${p.id}`}>{peerError.message}</span>}
                                </span>
                                {line.reconnect && (
                                    <button type="button" className="ghost-btn" id={`sync-reconnect-${p.id}`} data-testid={`sync-reconnect-${p.id}`}
                                        disabled={busy || refreshing || trying !== null} onClick={() => void reconnect(p)}>
                                        {trying === p.id ? <><span className="storage-spinner" /> Trying…</> : 'Reconnect'}
                                    </button>
                                )}
                            </li>
                        );
                    })}
                </ul>
            ) : <span className="storage-hint">No other computers yet. Turn on syncing in Taurscribe on another computer on this network, then pair it below.</span>}
            <span className="sync-option-title">Nearby</span>
            {setup.nearby.length ? (
                <ul className="sync-peers">
                    {setup.nearby.map(p => (
                        <li key={p.id} className="sync-peer-row" id={`sync-nearby-${p.id}`} data-testid={`sync-nearby-${p.id}`}>
                            <span className="sync-device-name" title={p.name}>{p.name}</span>
                            <span className="storage-hint">{kind(p)}</span>
                            <button type="button" className="ghost-btn" id={`sync-pair-${p.id}`} data-testid={`sync-pair-${p.id}`} disabled={busy} onClick={() => void run('sync_setup_pair', { id: p.id, name: p.name })}>Pair</button>
                        </li>
                    ))}
                </ul>
            ) : <span className="storage-hint">Looking for other computers running Taurscribe on this network…</span>}
            <span className="storage-hint">After you press Pair, accept on the other computer. Paired computers keep syncing away from home too, encrypted end to end.</span>
            {error && <p className="storage-warning storage-warning--error" role="alert" id="sync-setup-on-error" data-testid="sync-setup-error">{error}</p>}
        </div>
    );
}

/** Whether the shared folder itself is healthy: receiving, looking it over, or files that failed. */
function FolderHealth({ setup, showErrors, onToggle }: { setup: SetupStatus; showErrors: boolean; onToggle: () => void }) {
    const errors = setup.folder_errors ?? [];
    if (errors.length) {
        return (
            <div className="sync-folder-health sync-folder-health--error" role="alert" id="sync-folder-errors" data-testid="sync-folder-errors">
                <button type="button" className="sync-problems-toggle" id="sync-folder-errors-toggle" data-testid="sync-folder-errors-toggle" aria-expanded={showErrors} onClick={onToggle}>
                    {errors.length === 1 ? 'Couldn’t sync 1 file' : `Couldn’t sync ${errors.length} files`}
                </button>
                {showErrors && <ul>{errors.map(e => <li key={e}>{e}</li>)}</ul>}
            </div>
        );
    }
    const receiving = setup.receiving ?? 0;
    const text = receiving > 0 ? `Receiving ${items(receiving)}…`
        : setup.folder_state === 'scanning' || setup.folder_state === 'scan-waiting' ? 'Looking over the folder…'
        : setup.folder_state === 'syncing' || setup.folder_state === 'sync-preparing' ? 'Syncing…'
        : null;
    return text ? <span className="storage-hint sync-folder-health" role="status" id="sync-folder-activity" data-testid="sync-folder-activity"><span className="storage-spinner" /> {text}</span> : null;
}
