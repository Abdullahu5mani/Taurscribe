import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { BackupCard } from './BackupCard';
import './StorageTab.css';
import { changeStorageFolder, folderChanges, useTask, type AreaInfo, type StorageArea as Area } from './backgroundTasks';

interface Speed {
    path: string;
    write_mb_s: number;
    read_mb_s: number;
}

const COPY: Record<Area, { title: string; desc: string }> = {
    models: {
        title: 'Models',
        desc: 'The biggest files; read every time a model loads.',
    },
    recordings: {
        title: 'Recordings',
        desc: 'Meeting audio and speaker voice clips.',
    },
};

/** A 2.35 GB model (Cohere Transcribe 2) is the largest one people usually load. */
const REFERENCE_MODEL_GB = 2.35;

export function formatBytes(bytes: number) {
    if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(1)} GB`;
    if (bytes >= 1e6) return `${Math.round(bytes / 1e6)} MB`;
    return `${Math.round(bytes / 1e3)} KB`;
}

function formatSpeed(mbs: number) {
    return mbs >= 1000 ? `${(mbs / 1024).toFixed(1)} GB/s` : `${Math.round(mbs)} MB/s`;
}

function loadSeconds(readMbs: number) {
    return (REFERENCE_MODEL_GB * 1024) / Math.max(readMbs, 1);
}

function verdict(readMbs: number): { tone: 'good' | 'ok' | 'slow'; text: string } {
    if (readMbs >= 1000) return { tone: 'good', text: 'Fast. Same as a built-in SSD.' };
    if (readMbs >= 350) return { tone: 'good', text: 'Good. Models load a little slower than from a built-in SSD.' };
    if (readMbs >= 120) return { tone: 'ok', text: 'OK. Expect a few extra seconds each time a model loads.' };
    return { tone: 'slow', text: 'Slow. Loading models will take a long time; a USB SSD or the built-in drive is better.' };
}

function SpeedResult({ area, speed, baseline }: { area: Area; speed: Speed; baseline: Speed | null }) {
    const v = verdict(speed.read_mb_s);
    const max = Math.max(speed.read_mb_s, speed.write_mb_s, baseline?.read_mb_s ?? 0, 1);
    const bar = (label: string, value: number, muted = false) => (
        <div className="storage-bar-row">
            <span className="storage-bar-label">{label}</span>
            <span className="storage-bar-track">
                <span className={`storage-bar-fill${muted ? ' storage-bar-fill--muted' : ''}`} style={{ width: `${Math.max(2, (value / max) * 100)}%` }} />
            </span>
            <span className="storage-bar-value">{formatSpeed(value)}</span>
        </div>
    );
    return (
        <div className="storage-speed" data-testid={`storage-speed-result-${area}`}>
            {bar('Read', speed.read_mb_s)}
            {bar('Write', speed.write_mb_s)}
            {baseline && bar('Built-in drive (read)', baseline.read_mb_s, true)}
            <p className={`storage-verdict storage-verdict--${v.tone}`}>{v.text}</p>
            {area === 'models' && (
                <p className="storage-estimate">
                    Loading a {REFERENCE_MODEL_GB} GB model takes about <strong>{loadSeconds(speed.read_mb_s).toFixed(1)} s</strong> from here
                    {baseline ? <> vs {loadSeconds(baseline.read_mb_s).toFixed(1)} s from the built-in drive</> : null}.
                </p>
            )}
        </div>
    );
}

function AreaCard({ info, onChanged }: { info: AreaInfo; onChanged: (next: AreaInfo) => void }) {
    const { area } = info;
    const [speed, setSpeed] = useState<Speed | null>(null);
    const [baseline, setBaseline] = useState<Speed | null>(null);
    const [measuring, setMeasuring] = useState(false);
    const [pending, setPending] = useState<{ path: string; speed: Speed | null } | null>(null);
    // A move goes on when the tab is left, so it is followed outside this card.
    const change = useTask(folderChanges[area]);
    const moving = change.progress;
    const [error, setError] = useState<string | null>(null);
    const clearError = () => { setError(null); folderChanges[area].set({ error: null }); };
    const measurementRequest = useRef(0);
    useEffect(() => () => { ++measurementRequest.current; }, []);
    const cancelMeasurement = () => {
        ++measurementRequest.current;
        setMeasuring(false);
    };

    const measure = async () => {
        const request = ++measurementRequest.current;
        setMeasuring(true);
        clearError();
        try {
            const s = await invoke<Speed>('measure_storage_speed', { area, path: null });
            if (request !== measurementRequest.current) return;
            setSpeed(s);
            // Compare against the built-in drive when the folder lives elsewhere.
            if (info.is_other_drive || info.is_custom) {
                const result = await invoke<Speed>('measure_storage_speed', { area, path: info.default_path }).catch(() => null);
                if (request === measurementRequest.current) setBaseline(result);
            } else {
                setBaseline(null);
            }
        } catch (e) {
            if (request === measurementRequest.current) setError(String(e));
        } finally {
            if (request === measurementRequest.current) setMeasuring(false);
        }
    };

    const choose = async () => {
        const request = ++measurementRequest.current;
        clearError();
        const picked = await open({ directory: true, multiple: false, title: `Choose a folder for ${COPY[area].title.toLowerCase()}` }).catch(() => null);
        if (request !== measurementRequest.current) return;
        if (!picked || typeof picked !== 'string') return;
        setPending({ path: picked, speed: null });
        setMeasuring(true);
        try {
            const s = await invoke<Speed>('measure_storage_speed', { area, path: picked });
            if (request !== measurementRequest.current) return;
            setPending({ path: picked, speed: s });
        } catch (e) {
            if (request === measurementRequest.current) {
                setPending(null);
                setError(String(e));
            }
        } finally {
            if (request === measurementRequest.current) setMeasuring(false);
        }
    };

    const apply = async (path: string | null, moveFiles: boolean) => {
        cancelMeasurement();
        setError(null);
        const next = await changeStorageFolder(area, path, moveFiles, info.used_bytes);
        if (!next) return;
        onChanged(next);
        setPending(null);
        setSpeed(null);
        setBaseline(null);
    };

    const driveLabel = !info.available
        ? 'Drive not connected'
        : info.is_other_drive
            ? `${info.is_removable ? 'External drive' : 'Other drive'}${info.drive_name ? ` · ${info.drive_name}` : ''}`
            : 'Built-in drive';

    return (
        <div className="setting-card storage-card" id={`storage-${area}`} data-testid={`storage-card-${area}`}>
            <div className="setting-card-header">
                <span className="setting-card-label">{COPY[area].title}</span>
                {/* The built-in drive is the normal case: plain text. Another drive, or a missing one, gets a pill. */}
                <span className={!info.available ? 'storage-chip storage-chip--error' : info.is_other_drive ? 'storage-chip storage-chip--warn' : 'storage-hint'}>
                    {driveLabel}
                </span>
            </div>
            <p className="setting-card-desc">{COPY[area].desc}</p>

            <div className="storage-path-row">
                <code className="storage-path" title={info.path}>{`\u200E${info.path}\u200E`}</code>
                <div className="storage-actions">
                    <button id={`storage-change-${area}`} type="button" className="ghost-btn" data-testid={`storage-change-${area}`} onClick={choose} disabled={change.running || measuring}>Change…</button>
                    <button id={`storage-open-${area}`} type="button" className="ghost-btn" data-testid={`storage-open-${area}`} onClick={() => invoke('open_storage_location', { area }).catch((e) => setError(String(e)))} disabled={!info.available}>Open</button>
                    {info.is_custom && (
                        <button id={`storage-reset-${area}`} type="button" className="ghost-btn" data-testid={`storage-reset-${area}`} onClick={() => { cancelMeasurement(); setPending({ path: info.default_path, speed: null }); }} disabled={change.running}>
                            Use default
                        </button>
                    )}
                </div>
            </div>

            <div className="storage-meta">
                <span>{formatBytes(info.used_bytes)} used</span>
                {info.free_bytes != null && <span>{formatBytes(info.free_bytes)} free on this drive</span>}
            </div>

            {info.is_other_drive && info.available && area === 'models' && (
                <p id={`storage-slow-drive-note-${area}`} data-testid={`storage-slow-drive-note-${area}`} className="storage-warning" role="note">
                    Models load from this drive each time you start dictating after they were unloaded. External drives can make that noticeably slower, and
                    Taurscribe can't transcribe while the drive is unplugged. Use <em>Measure speed</em> to see how long a load takes.
                </p>
            )}
            {!info.available && (
                <p id={`storage-unavailable-${area}`} data-testid={`storage-unavailable-${area}`} className="storage-warning storage-warning--error" role="alert">
                    {info.path} isn't available. Connect the drive, or switch back to the default folder.
                </p>
            )}

            {pending && (
                <div className="storage-confirm" data-testid={`storage-confirm-${area}`}>
                    <p className="storage-confirm-title">
                        {pending.path === info.default_path ? 'Move back to the default folder?' : 'Use this folder?'}
                    </p>
                    <code className="storage-path" title={pending.path}>{`\u200E${pending.path}\u200E`}</code>
                    {measuring && !pending.speed && <p className="storage-estimate storage-estimate--busy"><span className="storage-spinner" /> Testing the folder's speed…</p>}
                    {pending.speed && <SpeedResult area={area} speed={pending.speed} baseline={null} />}
                    <div className="storage-confirm-actions">
                        {info.used_bytes > 0 && (
                            <button id={`storage-move-${area}`} type="button" className="ghost-btn storage-primary" data-testid={`storage-move-${area}`} onClick={() => apply(pending.path, true)} disabled={change.running}>
                                Move {formatBytes(info.used_bytes)} of files
                            </button>
                        )}
                        <button
                            id={`storage-use-${area}`}
                            data-testid={`storage-use-${area}`}
                            type="button"
                            className={`ghost-btn${info.used_bytes > 0 ? '' : ' storage-primary'}`}
                            onClick={() => apply(pending.path, false)}
                            disabled={change.running}
                            title="Start using the folder as it is. Files already there are used; nothing is moved."
                        >
                            {info.used_bytes > 0 ? 'Switch without moving' : 'Use this folder'}
                        </button>
                        <button id={`storage-cancel-${area}`} data-testid={`storage-cancel-${area}`} type="button" className="ghost-btn" onClick={() => { cancelMeasurement(); setPending(null); }} disabled={change.running}>Cancel</button>
                    </div>
                </div>
            )}

            {moving && (
                <div id={`storage-progress-${area}`} data-testid={`storage-progress-${area}`} className="storage-progress" role="progressbar" aria-valuemin={0} aria-valuemax={moving.total} aria-valuenow={moving.done}>
                    <span className="storage-bar-track">
                        <span className="storage-bar-fill" style={{ width: `${moving.total ? (moving.done / moving.total) * 100 : 0}%` }} />
                    </span>
                    <span className="storage-bar-value">{formatBytes(moving.done)} / {formatBytes(moving.total)}</span>
                </div>
            )}

            {!pending && (
                <div className="storage-speed-block">
                    <button id={`storage-measure-${area}`} type="button" className="ghost-btn" data-testid={`storage-measure-${area}`} onClick={measure} disabled={measuring || !info.available || change.running}>
                        {measuring ? <><span className="storage-spinner" /> Measuring…</> : 'Measure speed'}
                    </button>
                    {!speed && !measuring && <span className="storage-hint">Writes and reads a 256 MB test file, then deletes it.</span>}
                    {speed && <SpeedResult area={area} speed={speed} baseline={baseline} />}
                </div>
            )}

            {(error ?? change.error) && <p id={`storage-error-${area}`} data-testid={`storage-error-${area}`} className="storage-warning storage-warning--error" role="alert">{error ?? change.error}</p>}
        </div>
    );
}

export function StorageTab() {
    const [areas, setAreas] = useState<AreaInfo[] | null>(null);
    const [loadError, setLoadError] = useState<string | null>(null);

    // Read again when a move ends, including one started before the tab was left.
    const modelsChanged = useTask(folderChanges.models).finished;
    const recordingsChanged = useTask(folderChanges.recordings).finished;
    useEffect(() => {
        let current = true;
        invoke<AreaInfo[]>('get_storage_locations')
            .then((next) => { if (current) { setAreas(next); setLoadError(null); } })
            .catch((e) => { if (current) setLoadError(String(e)); });
        return () => { current = false; };
    }, [modelsChanged, recordingsChanged]);

    // A failed re-read keeps what is on screen.
    if (!areas && loadError) return <p className="storage-warning storage-warning--error">{loadError}</p>;
    if (!areas) return (
        <div className="storage-tab" role="status" aria-label="Checking folders…" id="storage-loading" data-testid="storage-loading">
            <h3 className="settings-section-title">Where files are kept</h3>
            {[0, 1].map((i) => (
                <div key={i} className="setting-card storage-card storage-skeleton" aria-hidden="true">
                    <span className="storage-skeleton-bar storage-skeleton-bar--label" />
                    <span className="storage-skeleton-bar storage-skeleton-bar--path" />
                    <span className="storage-skeleton-bar storage-skeleton-bar--meta" />
                </div>
            ))}
        </div>
    );

    return (
        <div className="storage-tab">
            <h3 className="settings-section-title">Where files are kept</h3>
            {areas.map((info) => (
                <AreaCard
                    key={info.area}
                    info={info}
                    onChanged={(next) => setAreas((prev) => prev?.map((a) => (a.area === next.area ? next : a)) ?? null)}
                />
            ))}
            <BackupCard />
        </div>
    );
}
