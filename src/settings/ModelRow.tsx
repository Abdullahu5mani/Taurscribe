import { useState, useRef, useEffect } from "react";
import type { DownloadableModel } from "./types";
import type { DownloadProgress } from "./types";
import { openUrl } from "@tauri-apps/plugin-opener";
import { IconShieldCheck, IconTrash, IconCheck, IconDownload } from "../shared/Icons";

interface ModelRowProps {
    model: DownloadableModel;
    downloadProgress: Record<string, DownloadProgress>;
    onDownload: (id: string, name: string) => void;
    onDelete: (id: string, name: string) => Promise<void>;
    onCancelDownload: (id: string) => void;
    /** Show the "Neural Engine" badge (Apple Silicon + ANE-capable Whisper model). */
    showAneBadge?: boolean;
    /** Model id → its repository page (Hugging Face, or GitHub releases). */
    pageUrls?: Record<string, string>;
    /** What the row is called instead of the model's own name ("Fast"); the model's name moves to the line below. */
    title?: string;
    /** Marks the row "Recommended for this computer". */
    recommended?: boolean;
    /** The speech model dictation uses now. */
    inUse?: boolean;
    /** Switch dictation to this model; shown once it is downloaded. */
    onUse?: () => void;
    /** Why switching is off for now ("Stop recording first."). */
    useBlockedReason?: string;
    /** Drawn as a card beside the other speech models: what it is the pick for, and its facts. */
    card?: { role?: string; facts: { label: string; value: string; /** 0–1, a bar under the value. */ bar?: number }[]; /** Switches the card between a family's sizes. */ picker?: React.ReactNode };
}

type DeletePhase = 'idle' | 'confirm' | 'deleting' | 'deleted';

const SPEECH_TYPES: DownloadableModel['type'][] = ['Whisper', 'Granite', 'Cohere'];

export function ModelRow({ model, downloadProgress, onDownload, onDelete, onCancelDownload, showAneBadge, pageUrls, title, recommended, inUse, onUse, useBlockedReason, card }: ModelRowProps) {
    // The exact model, with its family when the name leaves it out ("Whisper Large V3 Turbo").
    const exactName = model.name.toLowerCase().includes(model.type.toLowerCase()) || !SPEECH_TYPES.includes(model.type)
        ? model.name : `${model.type} ${model.name}`;
    // Older models have no plain name: they keep their exact one.
    const friendly = model.friendlyName ?? exactName;
    const heading = title ?? friendly;
    const [showDetails, setShowDetails] = useState(false);
    const progress = downloadProgress[model.id];
    const pageUrl = pageUrls?.[model.id];
    const pageLabel = pageUrl?.startsWith('https://github.com/') ? 'GitHub' : 'Hugging Face';
    const [deletePhase, setDeletePhase] = useState<DeletePhase>('idle');
    const [deleteError, setDeleteError] = useState<string | null>(null);
    const confirmTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

    // A card can switch to another size: its delete prompt must not follow.
    const shownId = useRef(model.id);
    useEffect(() => {
        shownId.current = model.id;
        setDeletePhase('idle');
        setDeleteError(null);
    }, [model.id]);

    // Auto-cancel the confirm prompt after 4s of inactivity
    useEffect(() => {
        if (deletePhase === 'confirm') {
            confirmTimerRef.current = setTimeout(() => setDeletePhase('idle'), 4000);
        }
        return () => {
            if (confirmTimerRef.current) clearTimeout(confirmTimerRef.current);
        };
    }, [deletePhase]);

    const handleDeleteClick = () => {
        if (deletePhase === 'idle') {
            setDeletePhase('confirm');
        }
    };

    const handleConfirmDelete = async () => {
        if (confirmTimerRef.current) clearTimeout(confirmTimerRef.current);
        setDeletePhase('deleting');
        setDeleteError(null);
        try {
            await onDelete(model.id, model.name);
            if (shownId.current !== model.id) return;
            setDeletePhase('deleted');
            setTimeout(() => setDeletePhase('idle'), 1500);
        } catch (err) {
            if (shownId.current !== model.id) return;
            setDeletePhase('idle');
            setDeleteError(err instanceof Error ? err.message : 'Delete failed');
            setTimeout(() => setDeleteError(null), 5000);
        }
    };

    const handleCancelDelete = () => {
        if (confirmTimerRef.current) clearTimeout(confirmTimerRef.current);
        setDeletePhase('idle');
    };

    const tagClass = model.type === 'LLM' ? 'model-tag--llm'
        : model.type === 'Granite' ? 'model-tag--granite'
        : model.type === 'Whisper' || model.type === 'CoreML' ? 'model-tag--whisper'
        : 'model-tag--default';

    const pick = recommended && (
        <span className="model-group-badge model-group-badge--pick" data-testid={`model-recommended-badge-${model.id}`}>
            {card ? 'Recommended' : 'Recommended for this computer'}
        </span>
    );

    return (
        <div
            className={`model-item${card ? ' model-item--card' : ''}${inUse ? ' model-item--in-use' : ''}`}
            id={`model-row-${model.id}`}
            data-testid={`model-row-${model.id}`}
            role="region"
            // Engine in the label, so every card has a unique accessible name.
            aria-label={`Model ${model.name.includes(model.type) ? model.name : `${model.type} ${model.name}`}`}
        >
            <div className="model-info">
                {card && <div className="model-card-top">{pick || <span className="model-card-role">{card.role}</span>}</div>}
                <div className="model-title-row">
                    <h3>{heading}</h3>
                    {!card && pick}
                    {model.beta && (
                        <span
                            className="model-group-badge model-group-badge--warn"
                            data-testid={`model-beta-badge-${model.id}`}
                            title="Beta: works well in testing, but may still make occasional mistakes"
                        >
                            Beta
                        </span>
                    )}
                </div>
                <p className="model-desc">{model.tagline ?? model.description}</p>
                {card?.picker}
                {card && (
                    <dl className="model-card-facts">
                        {card.facts.map(f => (
                            <div key={f.label}>
                                <dt>{f.label}</dt>
                                <dd>{f.value}</dd>
                                {f.bar !== undefined && <span className="model-card-bar" aria-hidden="true"><i style={{ width: `${f.bar && Math.max(4, f.bar * 100)}%` }} /></span>}
                            </div>
                        ))}
                    </dl>
                )}
                <div className="model-meta">
                    {/* Under a plain title ("Fast") the model behind it is small print. */}
                    {heading !== friendly && <span className="model-meta-name">{SPEECH_TYPES.includes(model.type) ? `uses ${friendly}` : friendly}</span>}
                    {!card && <span>{model.size}</span>}
                    <button
                        type="button"
                        className="model-page-link model-details-toggle"
                        id={`model-details-toggle-${model.id}`}
                        data-testid={`model-details-toggle-${model.id}`}
                        aria-expanded={showDetails}
                        aria-controls={`model-details-${model.id}`}
                        onClick={() => setShowDetails(v => !v)}
                    >
                        Details
                        <svg className={showDetails ? 'is-open' : undefined} width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="m6 9 6 6 6-6" /></svg>
                    </button>
                </div>
                {showDetails && (
                    <div className="model-details" id={`model-details-${model.id}`} data-testid={`model-details-${model.id}`}>
                        <div className="model-meta">
                            {!exactName.toLowerCase().includes(model.type.toLowerCase()) && <span className={`model-tag ${tagClass}`}>{model.type}</span>}
                            <span>{exactName}</span>
                            {showAneBadge && (
                                <span className="model-meta-ane"
                                    title="Downloads with the Apple Neural Engine encoder on this Mac — up to 85x real-time">
                                    Neural Engine
                                </span>
                            )}
                            {pageUrl && (
                                <button
                                    type="button"
                                    className="model-page-link"
                                    id={`model-page-${model.id}`}
                                    data-testid={`model-page-${model.id}`}
                                    title={pageUrl.replace('https://', '')}
                                    aria-label={`Open ${model.name} on ${pageLabel}`}
                                    onClick={() => { openUrl(pageUrl).catch(() => {}); }}
                                >
                                    {pageLabel}
                                    <svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M7 17 17 7M9 7h8v8" /></svg>
                                </button>
                            )}
                        </div>
                        <p className="model-desc">{model.details ?? model.description}</p>
                    </div>
                )}
                {deleteError && (
                    <p
                        id={`model-delete-error-${model.id}`}
                        data-testid={`model-delete-error-${model.id}`}
                        role="alert"
                        className="model-delete-error"
                    >
                        {deleteError}
                    </p>
                )}
            </div>
            <div className="model-row-actions">
                {progress?.status === 'verifying' ? (
                    /* ── Verification in-progress — real progress bar ──── */
                    <div className="model-progress-area">
                        <div className="model-progress-header model-progress-header--verify">
                            <span style={{ display: 'flex', alignItems: 'center', gap: '5px' }}>
                                <span className="verify-pulse"><IconShieldCheck size={14} /></span>
                                Verifying{(progress.total_files || 0) > 1 ? ` (${progress.current_file || 1}/${progress.total_files})` : ''}...
                            </span>
                            <span>{progress.total > 0 ? Math.round((progress.bytes / progress.total) * 100) : 0}%</span>
                        </div>
                        <div id={`model-progress-track-${model.id}`} data-testid={`model-progress-track-${model.id}`} className="progress-track progress-track--verify" role="progressbar" aria-label={`Verifying ${model.name}`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={progress.total > 0 ? Math.round((progress.bytes / progress.total) * 100) : 0}>
                            <div className="progress-fill progress-fill--verify" style={{ width: `${progress.total > 0 ? (progress.bytes / progress.total) * 100 : 0}%` }} />
                        </div>
                    </div>
                ) : progress?.status === 'extracting' ? (
                    /* ── Extraction in-progress — purple bar ─────────── */
                    <div className="model-progress-area">
                        <div className="model-progress-header model-progress-header--extract">
                            <span>Extracting...</span>
                            <span>{progress.total > 0 ? Math.round((progress.bytes / progress.total) * 100) : 0}%</span>
                        </div>
                        <div id={`model-progress-track-${model.id}`} data-testid={`model-progress-track-${model.id}`} className="progress-track progress-track--extract" role="progressbar" aria-label={`Extracting ${model.name}`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={progress.total > 0 ? Math.round((progress.bytes / progress.total) * 100) : 0}>
                            <div className="progress-fill progress-fill--extract" style={{ width: `${progress.total > 0 ? (progress.bytes / progress.total) * 100 : 0}%` }} />
                        </div>
                    </div>
                ) : progress && !model.downloaded ? (
                    /* ── Download progress bar ──────────────────────────── */
                    <div className="model-progress-area">
                        <div className="model-progress-header model-progress-header--download">
                            <span>
                                {progress.status === 'starting' ? 'Starting download...' :
                                    progress.status === 'copying' ? 'Copying model...' :
                                    progress.status === 'cancelling' ? 'Cancelling download...' :
                                    progress.status === 'finalizing' ? 'Finalizing...' :
                                (progress.total_files || 0) > 1 ?
                                    `Downloading (${progress.current_file || 1}/${progress.total_files || 1})...` :
                                    'Downloading...'}
                            </span>
                            <div style={{ display: 'flex', alignItems: 'center', gap: '8px' }}>
                                <span>{progress.total > 0 ? Math.round((progress.bytes / progress.total) * 100) : 0}%</span>
                                {progress.status !== 'finalizing' && progress.status !== 'cancelling' && (
                                    <button
                                        type="button"
                                        id={`model-cancel-download-btn-${model.id}`}
                                        data-testid={`model-cancel-download-btn-${model.id}`}
                                        className="model-cancel-btn"
                                        onClick={() => onCancelDownload(model.id)}
                                        aria-label={`Cancel download of ${model.name}`}
                                        title="Cancel download and delete partial files"
                                    >
                                        Cancel
                                    </button>
                                )}
                            </div>
                        </div>
                        <div id={`model-progress-track-${model.id}`} data-testid={`model-progress-track-${model.id}`} className="progress-track progress-track--download" role="progressbar" aria-label={`Downloading ${model.name}`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={progress.total > 0 ? Math.round((progress.bytes / progress.total) * 100) : 0}>
                            <div className="progress-fill progress-fill--download" style={{ width: `${progress.total > 0 ? (progress.bytes / progress.total) * 100 : 0}%` }} />
                        </div>
                    </div>
                ) : deletePhase === 'deleting' ? (
                    /* ── Deleting in-progress — real progress bar ──────── */
                    (() => {
                        const delProgress = progress?.status === 'deleting' ? progress : null;
                        const pct = delProgress && delProgress.total > 0 ? Math.round((delProgress.bytes / delProgress.total) * 100) : 0;
                        return (
                            <div className="model-progress-area">
                                <div className="model-progress-header model-progress-header--delete">
                                    <span style={{ display: 'flex', alignItems: 'center', gap: '5px' }}>
                                        <span className="verify-pulse"><IconTrash size={14} /></span>
                                        Deleting{delProgress && (delProgress.total_files || 0) > 1 ? ` (${delProgress.current_file || 1}/${delProgress.total_files})` : ''}...
                                    </span>
                                    <span>{pct}%</span>
                                </div>
                                <div id={`model-progress-track-${model.id}`} data-testid={`model-progress-track-${model.id}`} className="progress-track progress-track--delete" role="progressbar" aria-label={`Deleting ${model.name}`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct}>
                                    <div className="progress-fill progress-fill--delete" style={{ width: `${pct}%` }} />
                                </div>
                            </div>
                        );
                    })()
                ) : deletePhase === 'deleted' ? (
                    /* ── Deleted confirmation ────────────────────────────── */
                    <div className="delete-confirmed">
                        <IconCheck size={14} /> Deleted
                    </div>
                ) : (
                    <div className="model-buttons-row">
                        {model.downloaded ? (
                            deletePhase === 'confirm' ? (
                                /* ── Confirm / Cancel inline prompt ─────────── */
                                <div className="delete-confirm-row">
                                    <span className="delete-confirm-label">Delete?</span>
                                    <button
                                        type="button"
                                        id={`model-confirm-delete-yes-${model.id}`}
                                        data-testid={`model-confirm-delete-yes-${model.id}`}
                                        className="delete-confirm-btn delete-confirm-btn--yes"
                                        onClick={handleConfirmDelete}
                                        aria-label={`Confirm delete ${model.name}`}
                                    >
                                        Yes
                                    </button>
                                    <button
                                        type="button"
                                        id={`model-confirm-delete-no-${model.id}`}
                                        data-testid={`model-confirm-delete-no-${model.id}`}
                                        className="delete-confirm-btn delete-confirm-btn--no"
                                        onClick={handleCancelDelete}
                                        aria-label={`Cancel delete ${model.name}`}
                                    >
                                        No
                                    </button>
                                </div>
                            ) : (
                                <>
                                    {inUse && (
                                        <span className="model-in-use" data-testid={`model-in-use-badge-${model.id}`}>
                                            <IconCheck size={14} /> {card ? 'In use for dictation' : 'In use'}
                                        </span>
                                    )}
                                    {onUse && !inUse && (
                                        <button
                                            type="button"
                                            id={`model-use-btn-${model.id}`}
                                            data-testid={`model-use-btn-${model.id}`}
                                            className="download-btn model-use-btn"
                                            onClick={onUse}
                                            disabled={!!useBlockedReason}
                                            title={useBlockedReason ?? `Use ${friendly} for dictation`}
                                            aria-label={`Use ${exactName} for dictation`}
                                        >
                                            Use
                                        </button>
                                    )}
                                    <button
                                        type="button"
                                        id={`model-delete-btn-${model.id}`}
                                        data-testid={`model-delete-btn-${model.id}`}
                                        className="model-delete-icon-btn"
                                        onClick={handleDeleteClick}
                                        title="Delete Model"
                                        aria-label={`Delete ${model.name}`}
                                    >
                                        <IconTrash size={16} />
                                    </button>

                                    {/* Verified is the normal state and shows nothing; only a file not checked yet is marked. */}
                                    {!model.verified && (
                                        <span
                                            id={`model-status-badge-${model.id}`}
                                            data-testid={`model-status-badge-${model.id}`}
                                            className="model-unverified"
                                            role="status"
                                            aria-label={`${model.name} is Installed`}
                                            title="Installed · not integrity-checked yet"
                                        >
                                            Not checked yet
                                        </span>
                                    )}
                                </>
                            )
                        ) : (
                            <button
                                type="button"
                                id={`model-download-btn-${model.id}`}
                                data-testid={`model-download-btn-${model.id}`}
                                className="download-btn"
                                onClick={() => onDownload(model.id, model.name)}
                                aria-label={`Download ${model.name}`}
                                title="Download Model"
                            >
                                <IconDownload size={14} /> Download
                            </button>
                        )}
                    </div>
                )}
            </div>
        </div>
    );
}
