import type { DownloadableModel, DownloadProgress } from './types';
import { ModelRow } from './ModelRow';
import { MEETING_SPEAKERS_ID, cancelMeetingSpeakers, deleteMeetingSpeakers, downloadMeetingSpeakers } from '../meetings/meetingSpeakers';
import { ComputeDeviceCard } from './ComputeDeviceCard';
import { AUTO_UNLOAD_OPTIONS } from '../models/useAutoUnload';
import './SpeechChoicesSection.css';
import './ModelExtrasSection.css';
import './ModelRow.css';

export function ModelExtrasSection({
    models, llmModels, actionModels, speakerBundle, speakerBundleProgress, rowProps, pulseModelIds,
    tickSize, advancedOpen, setAdvancedOpen, languageWithChoices, spokenLanguageCard,
    autoUnloadTimeout, handleUpdateAutoUnload, unloadsAfterEachUse, loadOnLaunch, handleLoadOnLaunch,
    onSelectComputeDevice, asrBackend, computeDevice, deviceSwitchBlocked, llmBackend, llmComputeDevice, onSelectLlmDevice,
    enableGrammarLM, transcriptionStyle, downloadProgress, onDownload, onDelete, onCancelDownload,
}: {
    models: DownloadableModel[];
    llmModels: DownloadableModel[];
    actionModels: DownloadableModel[];
    speakerBundle: DownloadableModel;
    speakerBundleProgress: DownloadProgress | undefined;
    rowProps: {
        downloadProgress: Record<string, DownloadProgress>;
        onDownload: (id: string, name: string) => void;
        onDelete: (id: string, name: string) => Promise<void>;
        onCancelDownload: (id: string) => void;
        pageUrls: Record<string, string>;
    };
    pulseModelIds: Set<string>;
    tickSize: string;
    advancedOpen: boolean;
    setAdvancedOpen: React.Dispatch<React.SetStateAction<boolean>>;
    languageWithChoices: boolean;
    spokenLanguageCard: React.ReactNode;
    autoUnloadTimeout: number;
    handleUpdateAutoUnload: (seconds: number) => void;
    unloadsAfterEachUse: boolean;
    loadOnLaunch: boolean;
    handleLoadOnLaunch: (enabled: boolean) => void;
    onSelectComputeDevice?: (backend: "gpu" | "cpu", device?: string, label?: string) => Promise<void>;
    asrBackend: "gpu" | "cpu";
    computeDevice: string;
    deviceSwitchBlocked: boolean;
    llmBackend?: "gpu" | "cpu";
    llmComputeDevice?: string;
    onSelectLlmDevice?: (id: string) => void;
    enableGrammarLM?: boolean;
    transcriptionStyle?: string;
    downloadProgress: Record<string, DownloadProgress>;
    onDownload: (id: string, name: string) => void;
    onDelete: (id: string, name: string) => Promise<void>;
    onCancelDownload: (id: string) => void;
}) {
    return (
        <>
            {/* ── Extras: each one a feature, downloaded when wanted ── */}
            <div className="model-group" id="models-group-extras" data-testid="models-group-extras">
                <div className="model-group-header">
                    <h3 className="settings-section-title">Extras</h3>
                    <span className="model-group-sub">optional · download the ones you want</span>
                </div>
                <div className="model-list">
                    <div id="models-group-postprocessing" data-testid="models-group-postprocessing" className="model-item-wrapper">
                        {llmModels.map(m => <ModelRow key={m.id} model={m} {...rowProps} />)}
                    </div>
                    {/* ── Meeting speakers (separation + recognition) ── */}
                    <div id="models-group-speaker" data-testid="models-group-speaker" className="model-item-wrapper">
                        <ModelRow
                            model={speakerBundle}
                            title="Tell speakers apart"
                            downloadProgress={speakerBundleProgress ? { [MEETING_SPEAKERS_ID]: speakerBundleProgress } : {}}
                            onDownload={() => downloadMeetingSpeakers(models, onDownload)}
                            onDelete={() => deleteMeetingSpeakers(models, onDelete)}
                            onCancelDownload={() => cancelMeetingSpeakers(onCancelDownload, downloadProgress)}
                        />
                    </div>
                    <div id="models-group-actions" data-testid="models-group-actions" className={`model-item-wrapper${actionModels.some(m => pulseModelIds.has(m.id)) ? ' model-item-wrapper--pulse' : ''}`}>
                        {actionModels.map(m => <ModelRow key={m.id} model={m} {...rowProps} />)}
                    </div>
                </div>
            </div>

            {/* ── Built-in models (ship with the app, nothing to download) ── */}
            <div className="model-group" id="models-group-builtin" data-testid="models-group-builtin">
                <div className="model-group-header">
                    <h3 className="settings-section-title">Built into the app</h3>
                    <span className="model-group-sub">always installed · no download</span>
                </div>
                <ul className="builtin-list">
                    <li data-testid="models-builtin-tick" aria-label="Tick word timing, built in">
                        <span className="builtin-name">Tick</span>
                        <span className="builtin-what">Taurscribe’s own word timing model: places each word on the recording, so word-by-word playback lands on the word being said.</span>
                        <span className="builtin-size">{tickSize}</span>
                    </li>
                    <li aria-label="RNNoise noise reduction, built in">
                        <span className="builtin-name">RNNoise</span>
                        <span className="builtin-what">Background noise reduction, when it is switched on.</span>
                        <span className="builtin-size" />
                    </li>
                    <li data-testid="models-builtin-voice-isolation" aria-label="Overlapping voice isolation, built in">
                        <span className="builtin-name">Duet</span>
                        <span className="builtin-what">
                            Splits moments where two people talk at once into two voices, so a meeting transcript can give each person their own line, and for voice previews. Never changes the recording. Based on SEAL-small: <a href="https://github.com/Xiang-Lin75/SEAL" target="_blank" rel="noreferrer">model and credits (MIT)</a>
                        </span>
                        <span className="builtin-size">2.8 MB</span>
                    </li>
                </ul>
            </div>

            {/* ── Advanced: memory, hardware, language ── */}
            <div className="models-disclosure models-disclosure--advanced">
                <button
                    type="button"
                    className="models-disclosure-toggle"
                    id="models-advanced-toggle"
                    data-testid="models-advanced-toggle"
                    aria-expanded={advancedOpen}
                    aria-controls="models-advanced"
                    onClick={() => setAdvancedOpen(open => !open)}
                >
                    <svg className={advancedOpen ? 'is-open' : undefined} width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="m9 6 6 6-6 6" /></svg>
                    Advanced
                    <span className="model-group-sub">memory · which GPU runs speech{languageWithChoices ? '' : ' · spoken language'}</span>
                </button>
                {advancedOpen && (
                    <div className="models-disclosure-body" id="models-advanced" data-testid="models-advanced">
                        {/* ── Model Memory & Auto-Unload ──────────────────────────── */}
                        <div className="setting-card model-memory-card" id="models-memory-retention">
                            <div className="setting-card-header">
                                <span className="setting-card-label">Keep model loaded</span>
                            </div>
                            <p className="setting-card-desc">Unload after this much idle time to free memory.</p>
                            <div id="model-memory-retention-options" data-testid="model-memory-retention-options" className="recording-mode-seg" role="radiogroup" aria-label="Model memory retention timeout">
                                {AUTO_UNLOAD_OPTIONS.map((opt) => (
                                    <button
                                        key={opt.value}
                                        type="button"
                                        role="radio"
                                        aria-checked={autoUnloadTimeout === opt.value}
                                        id={`model-memory-retention-${opt.value}`}
                                        data-testid={`model-memory-retention-${opt.value}`}
                                        className={autoUnloadTimeout === opt.value ? 'active' : ''}
                                        onClick={() => handleUpdateAutoUnload(opt.value)}
                                        title={opt.description}
                                    >
                                        {opt.value === 1 ? 'After each use' : opt.value === 0 ? 'Never' : opt.shortLabel}
                                    </button>
                                ))}
                            </div>
                            {unloadsAfterEachUse && (
                                <p className="setting-card-desc model-memory-warning" id="model-memory-each-use-note" data-testid="model-memory-each-use-note" role="note">
                                    Every dictation loads the model again while you talk, so short ones can wait a few seconds for their text (longer for large models such as Cohere Transcribe 2). Choose 5 minutes or more to keep it ready between dictations.
                                </p>
                            )}
                            <div className="model-memory-launch">
                                <div className="model-memory-launch-text">
                                    <span className="setting-card-label">Load model when Taurscribe starts</span>
                                    <p className="setting-card-desc">
                                        {unloadsAfterEachUse
                                            ? 'Off while the model unloads after each use: it loads when you start recording.'
                                            : loadOnLaunch
                                                ? 'Your first dictation starts right away, but the model uses memory from launch.'
                                                : 'Saves memory until you first record; that first dictation waits a few seconds for the model.'}
                                    </p>
                                </div>
                                <label className="switch" htmlFor="model-load-on-launch-toggle">
                                    <input
                                        id="model-load-on-launch-toggle"
                                        data-testid="model-load-on-launch-toggle"
                                        role="switch"
                                        aria-checked={loadOnLaunch && !unloadsAfterEachUse}
                                        aria-label="Load model when Taurscribe starts"
                                        type="checkbox"
                                        checked={loadOnLaunch && !unloadsAfterEachUse}
                                        disabled={unloadsAfterEachUse}
                                        onChange={e => handleLoadOnLaunch(e.target.checked)}
                                    />
                                    <span className="slider round" />
                                </label>
                            </div>
                        </div>

                        {onSelectComputeDevice && (
                            <ComputeDeviceCard
                                asrBackend={asrBackend}
                                computeDevice={computeDevice}
                                onSelect={onSelectComputeDevice}
                                blocked={deviceSwitchBlocked}
                                llmBackend={llmBackend}
                                llmComputeDevice={llmComputeDevice}
                                onSelectLlmDevice={onSelectLlmDevice}
                                enableGrammarLM={enableGrammarLM}
                                transcriptionStyle={transcriptionStyle}
                            />
                        )}
                        {!languageWithChoices && spokenLanguageCard}
                    </div>
                )}
            </div>
        </>
    );
}
