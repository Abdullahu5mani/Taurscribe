import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { open, save } from '@tauri-apps/plugin-dialog';
import { formatBytes } from './StorageTab';
import { EVENTS } from '../events';
import { createTask, useTask } from './backgroundTasks';

/** What `backup_estimate` / `backup_inspect` / `backup_restore` report (backup.rs). */
interface Estimate { meetings: number; dictations: number; speakers: number; audio_files: number; audio_bytes: number; data_bytes: number }
export interface BackupManifest {
    created_at: string; device_name: string; platform: string; app_version: string;
    includes_audio: boolean; includes_voices: boolean; includes_settings: boolean;
    meetings: number; dictations: number; speakers: number; audio_files: number; audio_bytes: number;
    /** Recordings that weren't in the folder when it was made (0 or absent: none). */
    audio_missing?: number;
}
export interface RestoreReport {
    meetings_added: number; meetings_skipped: number; dictations_added: number; dictations_skipped: number;
    speakers_added: number; files_copied: number; safety_backup: string | null; restart: boolean;
}

const plural = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString()} ${n === 1 ? one : many}`;

/** "12 meetings, 40 dictations and 3 speakers" */
export function contents(c: { meetings: number; dictations: number; speakers: number }, extra?: string) {
    const parts = [plural(c.meetings, 'meeting'), plural(c.dictations, 'dictation')];
    if (c.speakers) parts.push(plural(c.speakers, 'speaker'));
    if (extra) parts.push(extra);
    return `${parts.slice(0, -1).join(', ')} and ${parts[parts.length - 1]}`;
}

/** What adding a backup did, in a sentence. */
export function restoreSummary(r: RestoreReport) {
    if (r.restart) return 'Restored. Taurscribe is restarting…';
    const added = [r.meetings_added && plural(r.meetings_added, 'meeting'), r.dictations_added && plural(r.dictations_added, 'dictation'), r.speakers_added && plural(r.speakers_added, 'speaker')].filter(Boolean);
    const had = r.meetings_skipped + r.dictations_skipped;
    if (!added.length) return 'Everything in this backup is already here.';
    const list = added.length > 1 ? `${added.slice(0, -1).join(', ')} and ${added[added.length - 1]}` : added[0];
    return `Added ${list}.${had ? ` ${plural(had, 'item')} ${had === 1 ? 'was' : 'were'} already here.` : ''}`;
}

/** What a new backup holds, and what it had to leave out. */
export function backupSummary(m: BackupManifest, name: string) {
    const saved = `Saved ${contents(m, m.includes_audio ? `${formatBytes(m.audio_bytes)} of recordings` : undefined)} to ${name}.`;
    const missing = m.audio_missing ?? 0;
    return missing
        ? `${saved} ${plural(missing, 'recording')} ${missing === 1 ? 'wasn’t' : 'weren’t'} in the recordings folder, so ${missing === 1 ? 'it isn’t' : 'they aren’t'} in this backup.`
        : saved;
}

type Restore = { path: string; manifest: BackupManifest };

/** A backup or restore under way, or how the last one ended. */
interface BackupTask {
    busy: 'backup' | 'restore' | null;
    progress: { done: number; total: number } | null;
    done: string | null;
    error: string;
    /** The restore under way, so its panel is there when the tab is opened again. */
    restoring: (Restore & { mode: 'add' | 'replace' }) | null;
    /** Goes up when a restore added to this computer, to count it again. */
    added: number;
}
const backupTask = createTask<BackupTask>({ busy: null, progress: null, done: null, error: '', restoring: null, added: 0 }, s => s.busy !== null);

/** Runs a backup or restore to its end, whether or not the card stays open. */
async function runBackupTask(start: Partial<BackupTask>, failure: string, work: () => Promise<void>) {
    // One at a time, however often the card has been opened since.
    if (backupTask.get().busy) return;
    backupTask.set({ ...start, progress: null, done: null, error: '' });
    let stop: (() => void) | undefined;
    try {
        stop = await listen<{ done: number; total: number }>(EVENTS.backupProgress, e => backupTask.set({ progress: e.payload })).catch(() => undefined);
        await work();
    } catch (e) {
        backupTask.set({ error: `${failure}: ${String(e)}` });
    } finally {
        stop?.();
        backupTask.set({ busy: null, progress: null, restoring: null });
    }
}

/** Today's date where you are, as 2026-11-23. */
const today = () => { const d = new Date(); return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`; };

/**
 * Settings › Storage: save everything to one file, or bring a backup back,
 * adding to what's here or replacing it.
 */
export function BackupCard() {
    const [estimate, setEstimate] = useState<Estimate | null>(null);
    const [audio, setAudio] = useState(true);
    const [voices, setVoices] = useState(true);
    const { busy, progress, done, error, restoring, added } = useTask(backupTask);
    const [picked, setPicked] = useState<Restore | null>(null);
    const [confirmReplace, setConfirmReplace] = useState(false);

    useEffect(() => { invoke<Estimate>('backup_estimate').then(setEstimate).catch(() => {}); }, [added]);

    const backUp = async () => {
        backupTask.set({ error: '', done: null });
        const path = await save({ defaultPath: `Taurscribe backup ${today()}.taurscribe`, filters: [{ name: 'Taurscribe backup', extensions: ['taurscribe'] }] }).catch(() => null);
        if (!path) return;
        await runBackupTask({ busy: 'backup' }, 'Couldn’t back up', async () => {
            const m = await invoke<BackupManifest>('backup_create', { path, includeAudio: audio, includeVoices: voices });
            backupTask.set({ done: backupSummary(m, path.split(/[\\/]/).pop() ?? path) });
        });
    };

    const choose = async () => {
        backupTask.set({ error: '', done: null }); setConfirmReplace(false);
        const path = await open({ multiple: false, directory: false, filters: [{ name: 'Taurscribe backup', extensions: ['taurscribe'] }] }).catch(() => null);
        if (typeof path !== 'string') return;
        try { setPicked({ path, manifest: await invoke<BackupManifest>('backup_inspect', { path }) }); }
        catch (e) { backupTask.set({ error: String(e) }); }
    };

    const restore = async (mode: 'add' | 'replace') => {
        if (!picked) return;
        await runBackupTask({ busy: 'restore', restoring: { ...picked, mode } }, 'Couldn’t restore', async () => {
            const report = await invoke<RestoreReport>('backup_restore', { path: picked.path, mode });
            backupTask.set({ done: restoreSummary(report), added: backupTask.get().added + (report.restart ? 0 : 1) });
            if (!report.restart) setPicked(null);
        });
        setConfirmReplace(false);
    };

    const confirming = restoring ? restoring.mode === 'replace' : confirmReplace;
    const m = (restoring ?? picked)?.manifest;
    const made = m ? new Date(m.created_at).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' }) : '';
    const pct = progress?.total ? Math.min(100, (progress.done / progress.total) * 100) : 0;

    return (
        <div className="setting-card storage-card backup-card" id="backup-card" data-testid="backup-card">
            <div className="setting-card-header"><span className="setting-card-label">Back up and restore</span></div>
            <p className="setting-card-desc">
                Save your meetings, dictations, speakers and settings to one file, to keep somewhere safe or move to another computer. Models aren’t included; they download again.
            </p>
            {/* The line keeps its space while the count loads, so the switches below don't jump. */}
            {estimate
                ? <p className="storage-estimate" id="backup-estimate" data-testid="backup-estimate">Right now: <strong>{contents(estimate)}</strong>.</p>
                : <p className="storage-estimate" aria-hidden="true">{'\u00A0'}</p>}

            <label className="sync-option" htmlFor="backup-include-audio">
                <span className="switch">
                    <input id="backup-include-audio" data-testid="backup-include-audio" aria-label="Include recordings" role="switch" type="checkbox" aria-checked={audio}
                        checked={audio} disabled={!!busy} onChange={e => setAudio(e.target.checked)} />
                    <span className="slider round" />
                </span>
                <span>
                    <span className="sync-option-title">Include recordings</span>
                    <span className="storage-hint">{estimate ? `${formatBytes(estimate.audio_bytes)} of meeting audio and speaker clips. ` : ''}Off keeps transcripts and notes only.</span>
                </span>
            </label>
            <label className="sync-option" htmlFor="backup-include-voices">
                <span className="switch">
                    <input id="backup-include-voices" data-testid="backup-include-voices" aria-label="Include speaker profiles" role="switch" type="checkbox" aria-checked={voices}
                        checked={voices} disabled={!!busy} onChange={e => setVoices(e.target.checked)} />
                    <span className="slider round" />
                </span>
                <span>
                    <span className="sync-option-title">Include speaker profiles</span>
                    <span className="storage-hint">The voiceprints that recognize people. They’re personal, so leave them out of a backup you’ll share.</span>
                </span>
            </label>

            <div className="storage-confirm-actions">
                <button type="button" className="ghost-btn storage-primary" id="backup-create" data-testid="backup-create" disabled={!!busy} onClick={() => void backUp()}>
                    {busy === 'backup' ? <><span className="storage-spinner" /> Backing up…</> : 'Back up…'}
                </button>
                <button type="button" className="ghost-btn" id="backup-choose" data-testid="backup-choose" disabled={!!busy} onClick={() => void choose()}>Restore…</button>
            </div>

            {busy && progress && progress.total > 0 && (
                <div className="storage-progress" id="backup-progress" data-testid="backup-progress" role="progressbar" aria-valuemin={0} aria-valuemax={progress.total} aria-valuenow={progress.done}>
                    <span className="storage-bar-track"><span className="storage-bar-fill" style={{ width: `${pct}%` }} /></span>
                    <span className="storage-bar-value">{formatBytes(progress.done)} / {formatBytes(progress.total)}</span>
                </div>
            )}

            {m && (
                <div className="storage-confirm" id="backup-restore" data-testid="backup-restore">
                    <p className="storage-confirm-title">Backup from {m.device_name}, {made}</p>
                    <p className="storage-estimate" id="backup-restore-contents" data-testid="backup-restore-contents">
                        {contents(m)}{m.includes_audio ? `, with ${formatBytes(m.audio_bytes)} of recordings` : ', without recordings'}{m.includes_voices ? '' : ', without speaker profiles'}{m.includes_settings ? '' : ', without settings'}.
                    </p>
                    {!confirming ? (
                        <>
                            <div className="storage-confirm-actions">
                                <button type="button" className="ghost-btn storage-primary" id="backup-restore-add" data-testid="backup-restore-add" disabled={!!busy} onClick={() => void restore('add')}>
                                    {busy === 'restore' ? <><span className="storage-spinner" /> Adding…</> : 'Add to this computer'}
                                </button>
                                <button type="button" className="ghost-btn" id="backup-restore-replace" data-testid="backup-restore-replace" disabled={!!busy} onClick={() => setConfirmReplace(true)}>Replace everything…</button>
                                <button type="button" className="ghost-btn" id="backup-restore-cancel" data-testid="backup-restore-cancel" disabled={!!busy} onClick={() => setPicked(null)}>Cancel</button>
                            </div>
                            <span className="storage-hint">Adding keeps everything here and brings in only what’s missing. Your settings stay as they are.</span>
                        </>
                    ) : (
                        <>
                            <p className="storage-warning" role="note" id="backup-replace-warning" data-testid="backup-replace-warning">
                                This computer’s meetings, dictations{m.includes_settings ? ' and settings' : ''} become the backup’s.
                                {m.includes_voices ? '' : ' The backup has no speaker profiles, so the ones on this computer are removed.'} What’s here now is saved first, in the <code>backups</code> folder of Taurscribe’s data. Taurscribe restarts to finish.
                            </p>
                            <div className="storage-confirm-actions">
                                <button type="button" className="ghost-btn storage-primary" id="backup-replace-confirm" data-testid="backup-replace-confirm" disabled={!!busy} onClick={() => void restore('replace')}>
                                    {busy === 'restore' ? <><span className="storage-spinner" /> Restoring…</> : 'Replace and restart'}
                                </button>
                                <button type="button" className="ghost-btn" id="backup-replace-cancel" data-testid="backup-replace-cancel" disabled={!!busy} onClick={() => setConfirmReplace(false)}>Back</button>
                            </div>
                        </>
                    )}
                </div>
            )}

            {done && <p className="storage-verdict storage-verdict--good" role="status" id="backup-done" data-testid="backup-done">{done}</p>}
            {error && <p className="storage-warning storage-warning--error" role="alert" id="backup-error" data-testid="backup-error">{error}</p>}
        </div>
    );
}
