import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { MODELS, type DownloadableModel } from './types';
import { modelFriendlyName } from '../models/speechChoices';
import { log } from '../shared/log';
import './StorageTab.css';

/** What `get_storage_breakdown` returns (storage.rs). */
export interface StorageBreakdown {
    app_bytes: number;
    models_bytes: number;
    recordings_bytes: number;
    data_bytes: number;
}

interface ModelStatus { id: string; downloaded: boolean; size_on_disk: number }

export interface ModelUsage { id: string; name: string; bytes: number }

/** "1.4 GB", "312 MB", "18 KB". */
export function formatUsageBytes(bytes: number): string {
    if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(1)} GB`;
    if (bytes >= 1e6) return `${Math.round(bytes / 1e6)} MB`;
    if (bytes >= 1e3) return `${Math.round(bytes / 1e3)} KB`;
    return `${bytes} B`;
}

/** Downloaded models, largest first, by their plain names. */
export function modelUsage(statuses: ModelStatus[], models: DownloadableModel[]): ModelUsage[] {
    return statuses
        .filter(s => s.downloaded && s.size_on_disk > 0)
        .map(s => {
            const model = models.find(m => m.id === s.id);
            return { id: s.id, name: model ? modelFriendlyName(model) : s.id, bytes: s.size_on_disk };
        })
        .sort((a, b) => b.bytes - a.bytes);
}

const PARTS = [
    { key: 'app_bytes', label: 'The app', hint: 'Taurscribe itself, with its speech engines' },
    { key: 'models_bytes', label: 'Downloaded models', hint: 'Speech, cleanup and speaker models' },
    { key: 'recordings_bytes', label: 'Meeting recordings', hint: 'Audio of saved meetings, snippets and voice samples' },
    { key: 'data_bytes', label: 'History and other data', hint: 'Your transcripts, logs and temporary files' },
] as const;

/** Settings → About: what Taurscribe takes on disk, and which models take it. */
export function StorageUsageCard() {
    const [usage, setUsage] = useState<StorageBreakdown | null>(null);
    const [models, setModels] = useState<ModelUsage[]>([]);
    const [failed, setFailed] = useState(false);

    useEffect(() => {
        let live = true;
        void invoke<StorageBreakdown | null>('get_storage_breakdown')
            .then(b => {
                if (!live) return;
                // An older backend has no such command and answers nothing.
                if (b && typeof b.app_bytes === 'number') setUsage(b);
                else setFailed(true);
            })
            .catch(e => { log.warn('get_storage_breakdown failed:', e); if (live) setFailed(true); });
        void invoke<ModelStatus[]>('get_download_status', { modelIds: MODELS.map(m => m.id) })
            .then(s => { if (live) setModels(modelUsage(Array.isArray(s) ? s : [], MODELS)); })
            .catch(() => {});
        return () => { live = false; };
    }, []);

    const total = usage ? PARTS.reduce((sum, p) => sum + usage[p.key], 0) : 0;
    const known = models.reduce((sum, m) => sum + m.bytes, 0);
    // Files in the models folder that aren't a current download (older or unfinished ones).
    const other = usage ? Math.max(0, usage.models_bytes - known) : 0;

    return (
        <div className="setting-card" style={{ marginTop: '12px' }} id="about-storage-usage" data-testid="about-storage-usage">
            <div className="about-section-header">
                <h4 className="setting-card-label-plain" style={{ margin: 0 }}>Storage used</h4>
                {usage && <span className="storage-usage-total" data-testid="storage-usage-total">{formatUsageBytes(total)}</span>}
            </div>
            {!usage && !failed && (
                <div role="status" aria-label="Measuring…" id="storage-usage-loading" data-testid="storage-usage-loading">
                    {PARTS.map(p => (
                        <div key={p.key} className="storage-skeleton-row" aria-hidden="true">
                            <span className="storage-skeleton-bar" /><span className="storage-skeleton-bar" />
                        </div>
                    ))}
                </div>
            )}
            {failed && <p className="setting-card-desc">Couldn't measure the space Taurscribe uses.</p>}
            {usage && total > 0 && (
                <>
                    <div id="storage-usage-bar" data-testid="storage-usage-bar" className="storage-usage-bar" role="img" aria-label={PARTS.map(p => `${p.label} ${formatUsageBytes(usage[p.key])}`).join(', ')}>
                        {PARTS.map((p, i) => usage[p.key] > 0 && (
                            <span key={p.key} className={`storage-usage-seg storage-usage-seg--${i}`} style={{ flexGrow: usage[p.key] }} />
                        ))}
                    </div>
                    {PARTS.map((p, i) => (
                        <div key={p.key}>
                            <div className="about-row" data-testid={`storage-usage-${p.key}`} title={p.hint}>
                                <span className="about-row-label"><span className={`storage-usage-dot storage-usage-seg--${i}`} />{p.label}</span>
                                <span className="about-row-value">{formatUsageBytes(usage[p.key])}</span>
                            </div>
                            {p.key === 'models_bytes' && models.length > 0 && (
                                <div className="storage-usage-models" data-testid="storage-usage-models">
                                    {models.map(m => (
                                        <div className="about-row storage-usage-model" key={m.id}>
                                            <span className="about-row-label">{m.name}</span>
                                            <span className="about-row-value">{formatUsageBytes(m.bytes)}</span>
                                        </div>
                                    ))}
                                    {other >= 1e6 && (
                                        <div className="about-row storage-usage-model" data-testid="storage-usage-other-models">
                                            <span className="about-row-label">Older or unfinished downloads</span>
                                            <span className="about-row-value">{formatUsageBytes(other)}</span>
                                        </div>
                                    )}
                                </div>
                            )}
                        </div>
                    ))}
                    <p className="setting-card-desc">Models can be deleted in Settings → Models; where they and recordings are kept is under Storage.</p>
                </>
            )}
        </div>
    );
}
