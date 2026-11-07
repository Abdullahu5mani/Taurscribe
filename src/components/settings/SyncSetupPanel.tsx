import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { EVENTS } from '../../events';

/** What `sync_setup_status` reports (sync_setup.rs). */
export interface SetupPeer { id: string; name: string; platform: string; paired: boolean; connected: boolean }
export interface SetupStatus {
    available: boolean;
    installed: boolean;
    running: boolean;
    folder: string | null;
    paired: SetupPeer[];
    nearby: SetupPeer[];
    requests: SetupPeer[];
    error: string | null;
}

const MB = 1024 * 1024;

/**
 * One-click syncing: Taurscribe installs and runs Syncthing, finds your other
 * computers on this network, and pairs with a press on each side.
 * `onEnabled` refreshes the sync card once the shared folder is in use.
 */
export function SyncSetupPanel({ syncOn, onEnabled, onChooseFolder }: {
    syncOn: boolean;
    onEnabled: () => void;
    onChooseFolder: () => void;
}) {
    const [setup, setSetup] = useState<SetupStatus | null>(null);
    const [busy, setBusy] = useState(false);
    const [progress, setProgress] = useState<[number, number] | null>(null);
    const [error, setError] = useState('');

    useEffect(() => {
        let disposed = false;
        const load = () => invoke<SetupStatus>('sync_setup_status').then(s => { if (!disposed) setSetup(s); }).catch(() => {});
        void load();
        // Nearby computers and requests come and go.
        const timer = setInterval(load, 4000);
        const off = listen<[number, number]>(EVENTS.syncSetupProgress, e => setProgress(e.payload));
        return () => { disposed = true; clearInterval(timer); off.then(f => f()); };
    }, []);

    const run = async (cmd: string, args?: Record<string, unknown>) => {
        setBusy(true); setError('');
        try {
            const next = await invoke<SetupStatus>(cmd, args);
            setSetup(next);
            if (cmd === 'sync_setup_enable') onEnabled();
        } catch (e) {
            setError(String(e));
        } finally {
            setBusy(false);
            setProgress(null);
        }
    };

    if (!setup) return null;

    // Off: offer to set it up, or to use a folder you already sync.
    if (!setup.running) {
        if (syncOn) return null; // a folder of your own is in use
        return (
            <div className="sync-setup" data-testid="sync-setup">
                {setup.available && (
                    <>
                        <button type="button" id="sync-setup-enable" data-testid="sync-setup-enable" className="ghost-btn storage-primary" disabled={busy} onClick={() => void run('sync_setup_enable')}>
                            {busy ? <><span className="storage-spinner" /> {progress && progress[1] ? `Downloading Syncthing · ${Math.round(progress[0] / MB)} of ${Math.round(progress[1] / MB)} MB` : 'Setting up…'}</> : 'Set up syncing'}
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
                {error && <p className="storage-warning storage-warning--error" role="alert" data-testid="sync-setup-error">{error}</p>}
            </div>
        );
    }

    const kind = (p: SetupPeer) => p.platform === 'macos' ? 'Mac' : p.platform === 'windows' ? 'Windows' : '';
    return (
        <div className="sync-setup sync-setup--on" data-testid="sync-setup">
            {setup.requests.map(p => (
                <div key={p.id} className="sync-request" role="alert" data-testid={`sync-request-${p.id}`}>
                    <span><strong>{p.name}</strong> wants to sync with this computer.</span>
                    <button type="button" className="ghost-btn storage-primary" data-testid={`sync-accept-${p.id}`} disabled={busy} onClick={() => void run('sync_setup_accept', { id: p.id, name: p.name })}>Accept</button>
                    <button type="button" className="ghost-btn" data-testid={`sync-ignore-${p.id}`} disabled={busy} onClick={() => void run('sync_setup_ignore', { id: p.id })}>Not now</button>
                </div>
            ))}
            <span className="sync-option-title">Syncing with</span>
            {setup.paired.length ? (
                <ul className="sync-peers">
                    {setup.paired.map(p => (
                        <li key={p.id} data-testid={`sync-paired-${p.id}`}>
                            <i className={p.connected ? 'sync-peer-dot sync-peer-dot--on' : 'sync-peer-dot'} aria-hidden="true" />
                            <span className="sync-device-name">{p.name}</span>
                            <span className="storage-hint">{[kind(p), p.connected ? 'connected' : 'not connected right now'].filter(Boolean).join(' · ')}</span>
                        </li>
                    ))}
                </ul>
            ) : <span className="storage-hint">No other computers yet. Turn on syncing in Taurscribe on another computer on this network, then pair it below.</span>}
            <span className="sync-option-title">Nearby</span>
            {setup.nearby.length ? (
                <ul className="sync-peers">
                    {setup.nearby.map(p => (
                        <li key={p.id} data-testid={`sync-nearby-${p.id}`}>
                            <span className="sync-device-name">{p.name}</span>
                            <span className="storage-hint">{kind(p)}</span>
                            <button type="button" className="ghost-btn" data-testid={`sync-pair-${p.id}`} disabled={busy} onClick={() => void run('sync_setup_pair', { id: p.id, name: p.name })}>Pair</button>
                        </li>
                    ))}
                </ul>
            ) : <span className="storage-hint">Looking for other computers running Taurscribe on this network…</span>}
            <span className="storage-hint">After you press Pair, accept on the other computer. Paired computers keep syncing away from home too, encrypted end to end.</span>
            {error && <p className="storage-warning storage-warning--error" role="alert" data-testid="sync-setup-error">{error}</p>}
        </div>
    );
}
