import type { DownloadableModel, DownloadProgress } from './types';
import { IconCheck } from '../shared/Icons';
import { ModelRow } from './ModelRow';
import { getEngineForModelId } from '../models/engineUtils';
import { isSpeechModel, speechCardFacts, totalSize } from '../models/speechChoices';
import type { SpeechBenchResult } from '../models/speechBenchmarkResults';
import './SpeechChoicesSection.css';
import './ModelRow.css';

const FAMILIES: { type: DownloadableModel['type']; name: string }[] = [
    { type: 'Cohere', name: 'Cohere' },
    { type: 'Whisper', name: 'Whisper' },
];

/** One button per Whisper size; a check marks the ones on this computer. */
function SizePicker({ models, shown, onPick }: { models: DownloadableModel[]; shown: string; onPick: (id: string) => void }) {
    return (
        <div id="whisper-sizes" className="model-sizes" role="group" aria-label="Whisper size" data-testid="whisper-sizes">
            {models.map(m => {
                const name = speechCardFacts(m.id)?.sizeName ?? m.name;
                return (
                    <button key={m.id} type="button" id={`whisper-size-${m.id}`} data-testid={`whisper-size-${m.id}`}
                        aria-pressed={m.id === shown} aria-label={`Whisper ${name}, ${m.size}${m.downloaded ? ', downloaded' : ''}`}
                        onClick={() => onPick(m.id)}>
                        <span>{name}{m.downloaded && <IconCheck size={11} />}</span>
                        <small>{m.size}</small>
                    </button>
                );
            })}
        </div>
    );
}

export function SpeechChoicesSection({
    machine, offered, pickedSize, setPickedSize, recommendedId, speeds, olderModels, showOlder, setOlderOpen, languageWithChoices, spokenLanguageCard,
    pulseModelIds, rowProps, aneBadgeFor, activeModel, onUseSpeechModel, speechSwitchBlockedReason,
    whisperEncoder, children,
}: {
    machine: unknown;
    /** Every speech model offered on this computer, a card each. */
    offered: DownloadableModel[];
    /** The Whisper size chosen on its card; null until one is. */
    pickedSize: string | null;
    setPickedSize: (id: string) => void;
    recommendedId?: string;
    /** The last speed test on this computer. */
    speeds: SpeechBenchResult[];
    olderModels: DownloadableModel[];
    showOlder: boolean;
    setOlderOpen: (open: boolean) => void;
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
    /** Whisper's Neural Engine encoder, when Whisper is here without it. */
    whisperEncoder: DownloadableModel | undefined;
    /** Below the cards: the speed test. */
    children?: React.ReactNode;
}) {
    const tested = speeds.filter(r => !r.error && offered.some(m => m.id === r.model_id && m.downloaded));
    const quickest = Math.min(...tested.map(r => r.dictation_ms));
    // Bars compare models, so they need two; an untested card keeps an empty one so rows line up.
    const compare = tested.length > 1;
    // An engine with two models (Cohere Transcribe's Nano and 2B) names only
    // its first card, so a link to the engine lands on one element.
    const namedEngines = new Set<string | null>();
    // Whisper is one card with its sizes on it. Until a size is picked: the one
    // in use, else one downloading or downloaded, else Turbo.
    const sizes = offered.filter(m => m.type === 'Whisper');
    const turbo = sizes.find(m => speechCardFacts(m.id)?.sizeName === 'Turbo');
    const whisper = sizes.find(m => m.id === pickedSize) ?? sizes.find(m => m.id === activeModel?.id)
        ?? [turbo, ...sizes].find(m => m && rowProps.downloadProgress[m.id] && !m.downloaded)
        ?? [turbo, ...sizes].find(m => m?.downloaded) ?? turbo ?? sizes[0];
    const speechCard = (m: DownloadableModel) => {
        const engine = getEngineForModelId(m.id);
        const groupId = namedEngines.has(engine) ? undefined : `models-group-${engine}`;
        namedEngines.add(engine);
        const known = speechCardFacts(m.id);
        const speed = tested.find(r => r.model_id === m.id);
        return (
            <div
                key={m.type === 'Whisper' ? 'whisper' : m.id}
                id={groupId}
                data-testid={groupId}
                className={`model-item-wrapper${pulseModelIds.has(m.id) ? ' model-item-wrapper--pulse' : ''}`}
            >
                <ModelRow
                    model={m}
                    {...rowProps}
                    recommended={m.id === recommendedId}
                    showAneBadge={aneBadgeFor(m)}
                    inUse={activeModel?.id === m.id}
                    onUse={onUseSpeechModel ? () => onUseSpeechModel(m.id) : undefined}
                    useBlockedReason={speechSwitchBlockedReason}
                    card={{
                        role: known?.role,
                        picker: m.type === 'Whisper' && sizes.length > 1
                            ? <SizePicker models={sizes} shown={m.id} onPick={setPickedSize} /> : undefined,
                        facts: [
                            ...(known ? [{ label: 'Languages', value: known.languages }] : []),
                            { label: 'Size', value: m.size },
                            // Only what was measured on this computer: no guesses.
                            ...(tested.length > 0 ? [speed
                                ? { label: '11 s of speech', value: `${(speed.dictation_ms / 1000).toFixed(2)} s`, bar: compare ? quickest / speed.dictation_ms : undefined }
                                : { label: '11 s of speech', value: 'Not tested', bar: compare ? 0 : undefined }] : []),
                        ],
                    }}
                />
            </div>
        );
    };

    return (
        <>
            {/* ── Speech models: every one offered, by family ── */}
            <div className="model-group" id="models-speech" data-testid="models-speech">
                <div className="model-group-header">
                    <h3 className="settings-section-title">Speech model</h3>
                </div>
                {!machine ? (
                    // Placeholders shaped like the cards, so they fill in without a jump.
                    <div className="model-cards" id="models-speech-loading" data-testid="models-speech-loading" role="status" aria-label="Checking this computer…">
                        {[0, 1, 2].map(i => (
                            <div key={i} className="model-item model-skeleton" aria-hidden="true">
                                <span className="model-skeleton-bar model-skeleton-bar--title" />
                                <span className="model-skeleton-bar" />
                                <span className="model-skeleton-bar model-skeleton-bar--meta" />
                            </div>
                        ))}
                    </div>
                ) : (
                    <div className="model-cards" id="models-speech-choices" data-testid="models-speech-choices">
                        {FAMILIES.map(f => ({ ...f, models: offered.filter(m => m.type === f.type && (m.type !== 'Whisper' || m === whisper)) })).filter(f => f.models.length > 0).map(f => (
                            <section key={f.type} className="model-family" style={{ '--cards': f.models.length } as React.CSSProperties}
                                data-testid={`models-family-${f.type.toLowerCase()}`} aria-labelledby={`models-family-${f.type.toLowerCase()}`}>
                                <h4 id={`models-family-${f.type.toLowerCase()}`}>{f.name}</h4>
                                <div className="model-family-cards">{f.models.map(speechCard)}</div>
                            </section>
                        ))}
                    </div>
                )}
                {!!machine && whisperEncoder && (
                    <div className="model-list model-list--slim whisper-coreml-match">
                        <ModelRow model={whisperEncoder} {...rowProps} />
                    </div>
                )}
                {languageWithChoices && spokenLanguageCard}
                {children}

                {/* ── Retired models still on disk ── */}
                {!!machine && olderModels.length > 0 && (
                    <div className="models-disclosure">
                        <button
                            type="button"
                            className="models-disclosure-toggle"
                            id="models-more-toggle"
                            data-testid="models-more-toggle"
                            aria-expanded={showOlder}
                            aria-controls="models-more"
                            onClick={() => setOlderOpen(!showOlder)}
                        >
                            <svg className={showOlder ? 'is-open' : undefined} width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="m9 6 6 6-6 6" /></svg>
                            Older models
                            <span className="model-group-sub">{olderModels.length} on this computer · {totalSize(olderModels)}</span>
                        </button>
                        {showOlder && (
                            <div id="models-more" data-testid="models-more">
                                <div id="models-group-older" data-testid="models-group-older">
                                    <p className="model-group-desc">No longer offered. They keep working until you delete them.</p>
                                    <div className="model-list model-list--slim model-list--older">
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
                            </div>
                        )}
                    </div>
                )}
            </div>
        </>
    );
}
