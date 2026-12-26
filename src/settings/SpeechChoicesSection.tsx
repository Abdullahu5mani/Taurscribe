import type { DownloadableModel, DownloadProgress } from './types';
import { ModelRow } from './ModelRow';
import { getEngineForModelId } from '../models/engineUtils';
import { isSpeechModel } from '../models/speechChoices';
import type { SpeechChoice } from '../models/speechChoices';
import './SpeechChoicesSection.css';
import './ModelRow.css';

export function SpeechChoicesSection({
    machine, choices, more, olderModels, showMore, setMoreOpen, languageWithChoices, spokenLanguageCard,
    pulseModelIds, rowProps, aneBadgeFor, activeModel, onUseSpeechModel, speechSwitchBlockedReason,
    whisperEncoder, whisperModel,
}: {
    machine: unknown;
    choices: SpeechChoice[];
    more: DownloadableModel[];
    olderModels: DownloadableModel[];
    showMore: boolean;
    setMoreOpen: (open: boolean) => void;
    languageWithChoices: boolean;
    spokenLanguageCard: React.ReactNode;
    pulseModelIds: Set<string>;
    rowProps: {
        downloadProgress: Record<string, DownloadProgress>;
        onDownload: (id: string, name: string) => void;
        onDelete: (id: string, name: string) => Promise<void>;
        onCancelDownload: (id: string) => void;
        pageUrls: Record<string, string>;
    };
    aneBadgeFor: (model: DownloadableModel) => boolean;
    activeModel: DownloadableModel | undefined;
    onUseSpeechModel?: (id: string) => void;
    speechSwitchBlockedReason?: string;
    whisperEncoder: DownloadableModel | undefined;
    whisperModel: DownloadableModel | undefined;
}) {
    // An engine with two models (Cohere Transcribe's Nano and 2B) names only
    // its first row, so a link to the engine lands on one element.
    const namedEngines = new Set<string | null>();
    const speechRow = (m: DownloadableModel, extra: { title?: string; recommended?: boolean } = {}) => {
        const engine = getEngineForModelId(m.id);
        const groupId = namedEngines.has(engine) ? undefined : `models-group-${engine}`;
        namedEngines.add(engine);
        return (
            <div
                key={m.id}
                id={groupId}
                data-testid={groupId}
                className={`model-item-wrapper${pulseModelIds.has(m.id) ? ' model-item-wrapper--pulse' : ''}`}
            >
                <ModelRow
                    model={m}
                    {...rowProps}
                    {...extra}
                    showAneBadge={aneBadgeFor(m)}
                    inUse={activeModel?.id === m.id}
                    onUse={onUseSpeechModel ? () => onUseSpeechModel(m.id) : undefined}
                    useBlockedReason={speechSwitchBlockedReason}
                />
                {m.type === 'Whisper' && whisperEncoder && whisperModel?.downloaded && !whisperEncoder.downloaded && (
                    <div className="whisper-coreml-match">
                        <ModelRow model={whisperEncoder} {...rowProps} />
                    </div>
                )}
            </div>
        );
    };

    return (
        <>
            {/* ── Speech model: up to three choices for this computer ── */}
            <div className="model-group" id="models-speech" data-testid="models-speech">
                <div className="model-group-header">
                    <h3 className="settings-section-title">Speech model</h3>
                </div>
                {!machine ? (
                    // Placeholder rows shaped like the choices, so the list fills in without a jump.
                    <div className="model-list" id="models-speech-loading" data-testid="models-speech-loading" role="status" aria-label="Checking this computer…">
                        {[0, 1].map(i => (
                            <div key={i} className="model-item model-skeleton" aria-hidden="true">
                                <span className="model-skeleton-bar model-skeleton-bar--title" />
                                <span className="model-skeleton-bar" />
                                <span className="model-skeleton-bar model-skeleton-bar--meta" />
                            </div>
                        ))}
                    </div>
                ) : (
                    <div className="model-list" id="models-speech-choices" data-testid="models-speech-choices">
                        {choices.map(c => speechRow(c.model, { title: c.title, recommended: c.recommended }))}
                    </div>
                )}
                {languageWithChoices && spokenLanguageCard}

                {!!machine && (more.length > 0 || olderModels.length > 0) && (
                    <div className="models-disclosure">
                        <button
                            type="button"
                            className="models-disclosure-toggle"
                            id="models-more-toggle"
                            data-testid="models-more-toggle"
                            aria-expanded={showMore}
                            aria-controls="models-more"
                            onClick={() => setMoreOpen(!showMore)}
                        >
                            <svg className={showMore ? 'is-open' : undefined} width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="m9 6 6 6-6 6" /></svg>
                            More models
                            <span className="model-group-sub">{[
                                more.length > 0 ? `${more.length} other${more.length === 1 ? '' : 's'}` : '',
                                olderModels.length > 0 ? `${olderModels.length} older on this computer` : '',
                            ].filter(Boolean).join(' · ')}</span>
                        </button>
                        {showMore && (
                            <div className="models-disclosure-body" id="models-more" data-testid="models-more">
                                {more.length > 0 && <div className="model-list">{more.map(m => speechRow(m))}</div>}
                                {/* ── Retired models still on disk ── */}
                                {olderModels.length > 0 && (
                                    <div className="model-group" id="models-group-older" data-testid="models-group-older">
                                        <div className="model-group-header">
                                            <h3 className="settings-section-title">Older models</h3>
                                        </div>
                                        <p className="model-group-desc">No longer offered. They keep working until you delete them.</p>
                                        <div className="model-list">
                                            {olderModels.map(m => (
                                                <ModelRow
                                                    key={m.id}
                                                    model={m}
                                                    {...rowProps}
                                                    inUse={activeModel?.id === m.id}
                                                    onUse={onUseSpeechModel && isSpeechModel(m) ? () => onUseSpeechModel(m.id) : undefined}
                                                    useBlockedReason={speechSwitchBlockedReason}
                                                />
                                            ))}
                                        </div>
                                    </div>
                                )}
                            </div>
                        )}
                    </div>
                )}
            </div>
        </>
    );
}
