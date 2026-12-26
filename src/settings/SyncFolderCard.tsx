import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { open } from '@tauri-apps/plugin-dialog';
import { EVENTS } from '../events';
import { updateSyncDevices, type SyncDevice } from './syncDevices';
import { SyncSetupPanel, type SetupStatus } from './SyncSetupPanel';
import { DEVICE_COLORS, DEVICE_COLOR_NAMES, deviceColor, deviceColorVar, type DeviceColor } from './deviceColors';
import './deviceColors.css';
import type { CSSProperties } from 'react';

/** What `get_meeting_sync` reports (meeting_sync.rs). */
export interface SyncReport {
    exported: number;
    imported: number;
    updated: number;
    removed: number;
    conflicts: number;
    problems: string[];
    dictations_sent?: number;
    dictations_received?: number;
    dictations_removed?: number;
}
export interface SyncStatus {
    folder: string | null;
    include_audio: boolean;
    running: boolean;
    last_sync: string | null;
    last_error: string | null;
    last_report: SyncReport | null;
    device: string;
    device_id?: string;
    devices?: SyncDevice[];
}

/** "just now", "4 min ago", "2 h ago", then the date. */
export function syncedAgo(iso: string, now = Date.now()): string {
    const s = Math.max(0, Math.round((now - Date.parse(iso)) / 1000));
    if (s < 45) return 'just now';
    if (s < 3600) return `${Math.max(1, Math.round(s / 60))} min ago`;
    if (s < 86400) return `${Math.round(s / 3600)} h ago`;
    return new Date(iso).toLocaleDateString();
}

/** One line for what the last pass did, or null when it changed nothing. */
export function reportLine(r: SyncReport | null): string | null {
    if (!r) return null;
    const parts = [
        r.imported && `${r.imported} ${r.imported === 1 ? 'meeting' : 'meetings'} added here`,
        r.dictations_received && `${r.dictations_received} ${r.dictations_received === 1 ? 'dictation' : 'dictations'} received`,
        r.updated && `${r.updated} updated`,
        r.exported && `${r.exported} ${r.exported === 1 ? 'meeting' : 'meetings'} sent`,
        r.dictations_sent && `${r.dictations_sent} ${r.dictations_sent === 1 ? 'dictation' : 'dictations'} sent`,
        (r.removed || r.dictations_removed) && `${(r.removed ?? 0) + (r.dictations_removed ?? 0)} removed`,
        r.conflicts && `${r.conflicts} edited on two computers (both versions kept)`,
    ].filter(Boolean);
    return parts.length ? parts.join(' · ') : null;
}

/**
 * Settings › Storage › "Sync across computers": the folder this computer
 * shares its meetings through. A sync tool (Syncthing, Nextcloud, …) moves
 * the folder between computers; Taurscribe reads and writes it.
 */
export function SyncFolderCard() {
    const [status, setStatus] = useState<SyncStatus | null>(null);
    const [busy, setBusy] = useState(false);
    const [syncing, setSyncing] = useState(false);
    const [error, setError] = useState('');
    const [showProblems, setShowProblems] = useState(false);
    const [, tick] = useState(0);
    const [renaming, setRenaming] = useState<{ id: string; name: string } | null>(null);
    const show = (next: SyncStatus) => { setStatus(next); updateSyncDevices(next); };
    const [setupStatus, setSetupStatus] = useState<SetupStatus | null>(null);

    useEffect(() => {
        invoke<SyncStatus>('get_meeting_sync').then(show).catch(e => setError(String(e)));
        const off = listen<SyncStatus>(EVENTS.meetingSyncStatus, e => show(e.payload));
        // Keeps "synced 3 min ago" current.
        const timer = setInterval(() => tick(n => n + 1), 30_000);
        return () => { off.then(f => f()); clearInterval(timer); };
    }, []);

    /** Whether the backend took the change. */
    const apply = async (folder: string | null, includeAudio: boolean): Promise<boolean> => {
        setBusy(true);
        setError('');
        try {
            show(await invoke<SyncStatus>('set_meeting_sync', { folder, includeAudio }));
            return true;
        } catch (e) {
            setError(String(e));
            return false;
        } finally {
            setBusy(false);
        }
    };

    // Stops one-click Syncthing; the setup panel shows the result at once.
    const stopSyncthing = async (): Promise<string> => {
        try {
            setSetupStatus(await invoke<SetupStatus>('sync_setup_disable'));
            return '';
        } catch (e) {
            return String(e);
        }
    };

    const stopSync = async () => {
        if (!status) return;
        const disableError = await stopSyncthing();
        await apply(null, status.include_audio);
        if (disableError) setError(disableError);
    };

    const choose = async () => {
        const picked = await open({ directory: true, multiple: false, title: 'Choose a folder to sync meetings through' }).catch(() => null);
        if (typeof picked !== 'string') return;
        // One-click Syncthing only syncs its own folder: moving away from it stops
        // it, but only once the new folder has been accepted.
        const setup = await invoke<SetupStatus>('sync_setup_status').catch(() => null);
        if (!await apply(picked, status?.include_audio ?? true)) return;
        const disableError = setup?.running && setup.folder !== picked ? await stopSyncthing() : '';
        if (disableError) setError(disableError);
    };

    const [coloring, setColoring] = useState<string | null>(null);
    const recolor = async (id: string, color: DeviceColor | null) => {
        setBusy(true); setError('');
        try { show(await invoke<SyncStatus>('set_sync_device_color', { id, color })); setColoring(null); }
        catch (e) { setError(String(e)); }
        finally { setBusy(false); }
    };
    const rename = async () => {
        if (!renaming) return;
        const name = renaming.name.trim();
        if (!name) { setError('Give the computer a name.'); return; }
        setBusy(true);
        setError('');
        try {
            show(await invoke<SyncStatus>('rename_sync_device', { id: renaming.id, name }));
            setRenaming(null);
        } catch (e) {
            setError(String(e));
        } finally {
            setBusy(false);
        }
    };

    const syncNow = async () => {
        setError('');
        setSyncing(true);
        try {
            show(await invoke<SyncStatus>('sync_meetings_now'));
        } catch (e) {
            setError(String(e));
        } finally {
            setSyncing(false);
        }
    };

    if (!status) return null;
    const on = !!status.folder;
    const running = syncing || status.running;
    const problems = status.last_report?.problems ?? [];
    const chip = !on ? { text: 'Off', tone: '' }
        : running ? { text: 'Syncing…', tone: '' }
        : status.last_error ? { text: 'Can’t sync', tone: ' storage-chip--error' }
        : status.last_sync ? { text: `Synced ${syncedAgo(status.last_sync)}`, tone: '' }
        : { text: 'Waiting to sync', tone: '' };
    const line = reportLine(status.last_report);

    return (
        <div className="setting-card storage-card sync-card" id="storage-sync" data-testid="storage-sync">
            <div className="setting-card-header">
                <span className="setting-card-label">Sync across computers</span>
                {/* Only a problem gets a pill; the normal states are plain text. */}
                <span className={chip.tone ? `storage-chip${chip.tone}` : 'storage-hint'} id="sync-state" data-testid="sync-state" role="status">{chip.text}</span>
            </div>
            <p className="setting-card-desc">
                Meetings and dictations are copied to a folder you choose, and the ones other computers put there show up here.
                Sync that folder with Syncthing, Nextcloud, Dropbox or OneDrive. Each computer keeps its own copy, so it all works offline.
            </p>

            {on ? (
                <>
                    <div className="storage-path-row">
                        <code className="storage-path" title={status.folder!}>{`‎${status.folder}‎`}</code>
                        <div className="storage-actions">
                            <button id="sync-now" data-testid="sync-now" type="button" className="ghost-btn" onClick={() => void syncNow()} disabled={busy || running}>
                                {running ? <><span className="storage-spinner" /> Syncing…</> : 'Sync now'}
                            </button>
                            <button id="sync-change" data-testid="sync-change" type="button" className="ghost-btn" onClick={() => void choose()} disabled={busy || running}>Change…</button>
                            <button id="sync-stop" data-testid="sync-stop" type="button" className="ghost-btn" onClick={() => void stopSync()} disabled={busy}>Stop syncing</button>
                        </div>
                    </div>
                    <label className="sync-option" htmlFor="sync-include-audio">
                        <span className="switch">
                            <input id="sync-include-audio" data-testid="sync-include-audio" aria-label="Include recordings" role="switch" type="checkbox" aria-checked={status.include_audio}
                                checked={status.include_audio} disabled={busy} onChange={e => void apply(status.folder, e.target.checked)} />
                            <span className="slider round" />
                        </span>
                        <span>
                            <span className="sync-option-title">Include recordings</span>
                            <span className="storage-hint">About 8 MB per hour of meeting. Off syncs transcripts and notes only; turn it off on every computer to keep recordings out of the folder.</span>
                        </span>
                    </label>
                    {status.last_error && <p className="storage-warning storage-warning--error" role="alert" id="sync-error" data-testid="sync-error">{status.last_error}</p>}
                    {line && !status.last_error && <p className="storage-estimate" id="sync-report" data-testid="sync-report">Last sync: {line}.</p>}
                    {problems.length > 0 && (
                        <div className="sync-problems" id="sync-problems" data-testid="sync-problems">
                            <button type="button" className="sync-problems-toggle" id="sync-problems-toggle" data-testid="sync-problems-toggle" aria-expanded={showProblems} onClick={() => setShowProblems(v => !v)}>
                                {problems.length === 1 ? '1 item in the folder was skipped' : `${problems.length} items in the folder were skipped`}
                            </button>
                            {showProblems && <ul>{problems.map(p => <li key={p}>{p}</li>)}</ul>}
                        </div>
                    )}
                    <div className="sync-devices" id="sync-devices" data-testid="sync-devices">
                        <span className="sync-option-title">Computers</span>
                        <span className="storage-hint">Each meeting and dictation shows which of these made it, with its color. Renaming or recoloring one changes it on every computer.</span>
                        <ul>
                            {(status.devices ?? []).map(d => (
                                <li key={d.id} className="sync-device" id={`sync-device-${d.id}`} data-testid={`sync-device-${d.id}`}>
                                    {renaming?.id === d.id ? (
                                        <form className="sync-device-rename" onSubmit={e => { e.preventDefault(); void rename(); }}>
                                            <input id={`sync-device-name-${d.id}`} data-testid="sync-device-name" aria-label={`New name for ${d.name}`} autoFocus maxLength={60}
                                                value={renaming.name} onChange={e => setRenaming({ id: d.id, name: e.target.value })} disabled={busy} />
                                            <button type="submit" className="ghost-btn storage-primary" id="sync-device-save" data-testid="sync-device-save" disabled={busy}>Save</button>
                                            <button type="button" className="ghost-btn" id="sync-device-cancel" data-testid="sync-device-cancel" onClick={() => setRenaming(null)} disabled={busy}>Cancel</button>
                                        </form>
                                    ) : (
                                        <>
                                            <button type="button" className="sync-device-color" id={`sync-device-color-${d.id}`} data-testid={`sync-device-color-${d.id}`}
                                                aria-label={`Color for ${d.name}: ${DEVICE_COLOR_NAMES[deviceColor(d)]}${d.color ? '' : ' (automatic)'}`} aria-expanded={coloring === d.id}
                                                title="Change this computer's color" disabled={busy} onClick={() => setColoring(c => c === d.id ? null : d.id)}>
                                                <i className="device-dot" aria-hidden="true" style={{ '--dot': deviceColorVar(deviceColor(d)) } as CSSProperties} />
                                            </button>
                                            <span className="sync-device-name" title={d.name}>{d.name}</span>
                                            <span className="storage-hint">{d.platform === 'macos' ? 'Mac' : d.platform === 'windows' ? 'Windows' : d.platform === 'linux' ? 'Linux' : ''}{d.id === status.device_id ? ' · this computer' : ''}</span>
                                            <button type="button" className="ghost-btn" id={`sync-device-rename-${d.id}`} data-testid={`sync-device-rename-${d.id}`} onClick={() => setRenaming({ id: d.id, name: d.name })} disabled={busy}>Rename</button>
                                        </>
                                    )}
                                    {coloring === d.id && renaming?.id !== d.id && (
                                        <div className="sync-device-swatches" role="radiogroup" aria-label={`Color for ${d.name}`} id={`sync-device-swatches-${d.id}`} data-testid={`sync-device-swatches-${d.id}`}>
                                            {DEVICE_COLORS.map(c => (
                                                <button key={c} type="button" role="radio" aria-checked={d.color === c} className="sync-device-swatch"
                                                    id={`sync-device-swatch-${d.id}-${c}`} data-testid={`sync-device-swatch-${c}`} title={DEVICE_COLOR_NAMES[c]} aria-label={DEVICE_COLOR_NAMES[c]}
                                                    style={{ '--dot': deviceColorVar(c) } as CSSProperties} disabled={busy} onClick={() => void recolor(d.id, c)} />
                                            ))}
                                            <button type="button" role="radio" aria-checked={!d.color} className="ghost-btn sync-device-auto" id={`sync-device-auto-${d.id}`} data-testid="sync-device-auto"
                                                disabled={busy} onClick={() => void recolor(d.id, null)}>Automatic</button>
                                        </div>
                                    )}
                                </li>
                            ))}
                        </ul>
                    </div>
                    <p className="storage-hint">Edited on two computers at once? The later sync wins, and the other version is saved in the folder’s <code>conflicts</code> folder.</p>
                </>
            ) : null}
            <SyncSetupPanel syncOn={on} onChooseFolder={() => void choose()} latest={setupStatus}
                onEnabled={() => { invoke<SyncStatus>('get_meeting_sync').then(show).catch(() => {}); }} />
            {error && <p className="storage-warning storage-warning--error" role="alert" id="sync-set-error" data-testid="sync-set-error">{error}</p>}
        </div>
    );
}
