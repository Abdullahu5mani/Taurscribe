import { useState, useEffect, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { DownloadableModel, DownloadProgress } from './types';
import { ModelRow } from './ModelRow';
import { MEETING_SPEAKERS_ID, cancelMeetingSpeakers, deleteMeetingSpeakers, downloadMeetingSpeakers, meetingSpeakersModel, meetingSpeakersProgress } from '../../utils/meetingSpeakers';
import { ComputeDeviceCard } from './ComputeDeviceCard';
import { AUTO_UNLOAD_OPTIONS, LOAD_MODEL_ON_LAUNCH_KEY } from '../../hooks/useAutoUnload';
import { settingsStore } from "../../settings";
import { log } from "../../utils/log";

/** What multilingual Whisper models are told the speech is (settings key `whisper_language`, read by whisper.rs). */
const SPOKEN_LANGUAGES: { value: string; label: string }[] = [
    { value: 'auto', label: 'Detect automatically' },
    { value: 'system', label: 'Same as my computer' },
    { value: 'en', label: 'English' }, { value: 'es', label: 'Spanish' }, { value: 'fr', label: 'French' },
    { value: 'de', label: 'German' }, { value: 'it', label: 'Italian' }, { value: 'pt', label: 'Portuguese' },
    { value: 'nl', label: 'Dutch' }, { value: 'pl', label: 'Polish' }, { value: 'ru', label: 'Russian' },
    { value: 'uk', label: 'Ukrainian' }, { value: 'tr', label: 'Turkish' }, { value: 'ar', label: 'Arabic' },
    { value: 'hi', label: 'Hindi' }, { value: 'ur', label: 'Urdu' }, { value: 'ja', label: 'Japanese' },
    { value: 'ko', label: 'Korean' }, { value: 'zh', label: 'Chinese' }, { value: 'sv', label: 'Swedish' },
];
interface ModelsTabProps {
    models: DownloadableModel[];
    downloadProgress: Record<string, DownloadProgress>;
    onDownload: (id: string, name: string) => void;
    onDelete: (id: string, name: string) => Promise<void>;
    onCancelDownload: (id: string) => void;
    scrollTarget?: string;
    onScrollHandled?: () => void;
    asrBackend?: "gpu" | "cpu";
    computeDevice?: string;
    onSelectComputeDevice?: (backend: "gpu" | "cpu", device?: string, label?: string) => Promise<void>;
    deviceSwitchBlocked?: boolean;
    llmBackend?: "gpu" | "cpu";
    llmComputeDevice?: string;
    onSelectLlmDevice?: (id: string) => void;
    enableGrammarLM?: boolean;
    transcriptionStyle?: string;
}

export function ModelsTab({ models, downloadProgress, onDownload, onDelete, onCancelDownload, scrollTarget, onScrollHandled, asrBackend = "gpu", computeDevice = "auto", onSelectComputeDevice, deviceSwitchBlocked = false, llmBackend, llmComputeDevice, onSelectLlmDevice, enableGrammarLM, transcriptionStyle }: ModelsTabProps) {
    const [isAppleSilicon, setIsAppleSilicon] = useState(false);
    const [autoUnloadTimeout, setAutoUnloadTimeout] = useState<number>(1800);
    const [loadOnLaunch, setLoadOnLaunch] = useState(true);
    // Unset means detect (whisper.rs), so that is what the picker shows.
    const [spokenLanguage, setSpokenLanguage] = useState('auto');
    const [pulseModelIds, setPulseModelIds] = useState<Set<string>>(new Set());
    const whisperGroupRef = useRef<HTMLDivElement>(null);
    const graniteGroupRef = useRef<HTMLDivElement>(null);
    const qwen3GroupRef = useRef<HTMLDivElement>(null);
    const parakeetGroupRef = useRef<HTMLDivElement>(null);
    const actionsGroupRef = useRef<HTMLDivElement>(null);

    useEffect(() => {
        invoke<boolean>('is_apple_silicon').then(setIsAppleSilicon).catch(() => { });
        settingsStore()
            .then(async (store) => {
                const savedLanguage = await store.get<string>('whisper_language');
                if (savedLanguage) setSpokenLanguage(savedLanguage);
                const savedTimeout = await store.get<number>('auto_unload_timeout_secs');
                if (savedTimeout !== null && savedTimeout !== undefined) {
                    setAutoUnloadTimeout(savedTimeout);
                }
                setLoadOnLaunch((await store.get<boolean>(LOAD_MODEL_ON_LAUNCH_KEY)) !== false);
            })
            .catch(() => { });
    }, []);

    const handleUpdateAutoUnload = async (seconds: number) => {
        setAutoUnloadTimeout(seconds);
        try {
            await invoke('set_auto_unload_timeout', { seconds });
            const store = await settingsStore();
            await store.set('auto_unload_timeout_secs', seconds);
            await store.save();
        } catch (e) {
            log.error('Failed to save auto-unload timeout:', e);
        }
    };

    const handleLoadOnLaunch = async (enabled: boolean) => {
        setLoadOnLaunch(enabled);
        try {
            const store = await settingsStore();
            await store.set(LOAD_MODEL_ON_LAUNCH_KEY, enabled);
            await store.save();
        } catch (e) {
            log.error('Failed to save the load-at-launch setting:', e);
        }
    };

    const handleSpokenLanguage = async (value: string) => {
        setSpokenLanguage(value);
        try {
            const store = await settingsStore();
            await store.set('whisper_language', value);
            await store.save();
        } catch (e) {
            log.error('Failed to save spoken language:', e);
        }
    };

    // Each row links to its source repository; the backend registry is the one place repos live.
    const [pageUrls, setPageUrls] = useState<Record<string, string>>({});
    // Refetch only when the set of models changes, not on every new array.
    const modelIdsKey = models.map(m => m.id).join('|');
    useEffect(() => {
        let alive = true;
        invoke<Record<string, string>>('get_model_page_urls', { ids: modelIdsKey ? modelIdsKey.split('|') : [] })
            .then(urls => { if (alive) setPageUrls(urls ?? {}); })
            .catch(() => {});
        return () => { alive = false; };
    }, [modelIdsKey]);
    const rowProps = { downloadProgress, onDownload, onDelete, onCancelDownload, pageUrls };
    /** ANE badge: Apple Silicon + full-precision Whisper model with bundled encoder. */
    const aneBadgeFor = (m: DownloadableModel) => isAppleSilicon && m.aneCapable === true;

    // One build per model: the one for this kind of machine. Retired models
    // appear only once downloaded, under "Older models", to be deleted.
    const forThisMachine = (m: DownloadableModel) =>
        !m.retired && !(m.appleSiliconOnly && !isAppleSilicon) && !(m.notAppleSilicon && isAppleSilicon);
    const offered = models.filter(forThisMachine);
    const olderModels = models.filter(m => m.retired && m.downloaded);
    const graniteModels = offered.filter(m => m.type === 'Granite');
    const qwen3Models = offered.filter(m => m.type === 'Qwen3');
    const parakeetModels = offered.filter(m => m.type === 'Parakeet');
    const whisperModel = offered.find(m => m.type === 'Whisper');
    const whisperEncoder = offered.find(m => m.type === 'CoreML');
    const llmModels = models.filter(m => m.type === 'LLM' && m.id !== 'nuextract3-4b-q4');
    // The two speaker models are one "Meeting speakers" download.
    const speakerBundle = meetingSpeakersModel(models);
    const speakerBundleProgress = meetingSpeakersProgress(models, downloadProgress);

    // Scroll to the target engine section and pulse the first downloadable model
    useEffect(() => {
        if (!scrollTarget) return;

        let groupRef: React.RefObject<HTMLDivElement | null>;
        let targetModelId: string | undefined;

        if (scrollTarget === 'whisper') {
            groupRef = whisperGroupRef;
            targetModelId = whisperModel && !whisperModel.downloaded ? whisperModel.id : undefined;
        } else if (scrollTarget === 'granite') {
            groupRef = graniteGroupRef;
            targetModelId = models.find(m => m.type === 'Granite' && !m.downloaded)?.id;
        } else if (scrollTarget === 'qwen3') {
            groupRef = qwen3GroupRef;
            targetModelId = models.find(m => m.type === 'Qwen3' && !m.downloaded)?.id;
        } else if (scrollTarget === 'parakeet') {
            groupRef = parakeetGroupRef;
            targetModelId = models.find(m => m.type === 'Parakeet' && !m.downloaded)?.id;
        } else if (scrollTarget === 'actions') {
            groupRef = actionsGroupRef;
            targetModelId = models.find(m => m.id === 'nuextract3-4b-q4' && !m.downloaded)?.id;
        } else {
            return;
        }

        const timer = setTimeout(() => {
            const el = groupRef.current;
            if (el) {
                const container = el.closest('.settings-content') as HTMLElement | null;
                if (container) {
                    // Sections above keep loading (download states, devices, model
                    // links) and push the target down, so measure it every frame
                    // and keep it in view while the tab settles. Any user scroll
                    // or key press hands control back immediately.
                    const liveTarget = () => Math.max(0, el.getBoundingClientRect().top
                        - container.getBoundingClientRect().top
                        + container.scrollTop
                        - 16);
                    const start = container.scrollTop;
                    const duration = 900, settle = 1500;
                    const t0 = performance.now();
                    let cancelled = false;
                    const cancel = () => { cancelled = true; };
                    const events = ['wheel', 'touchstart', 'keydown', 'mousedown'] as const;
                    events.forEach(name => container.addEventListener(name, cancel, { passive: true, once: true }));
                    const step = (now: number) => {
                        if (cancelled || !container.isConnected) return;
                        const p = Math.min((now - t0) / duration, 1);
                        // ease-in-out cubic
                        const e = p < 0.5 ? 4 * p * p * p : 1 - Math.pow(-2 * p + 2, 3) / 2;
                        const target = liveTarget();
                        container.scrollTop = p < 1 ? start + (target - start) * e : target;
                        if (now - t0 < duration + settle) requestAnimationFrame(step);
                        else events.forEach(name => container.removeEventListener(name, cancel));
                    };
                    requestAnimationFrame(step);
                } else {
                    el.scrollIntoView({ behavior: 'smooth', block: 'start' });
                }
            }
            if (targetModelId) {
                const ids = new Set([targetModelId]);
                setPulseModelIds(ids);
                setTimeout(() => setPulseModelIds(new Set()), 7000);
            }
            onScrollHandled?.();
        }, 300);

        return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- scrolls only when the target changes
    }, [scrollTarget]);

    const unloadsAfterEachUse = autoUnloadTimeout === 1;

    return (
        <div className="models-tab">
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
                        Every dictation loads the model again while you talk, so short ones can wait a few seconds for their text (longer for large models such as Qwen3-ASR 1.7B). Choose 5 minutes or more to keep it ready between dictations.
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

            {/* ── Whisper ──────────────────────────────────────────── */}
            <div className="model-group" id="models-group-whisper" data-testid="models-group-whisper" ref={whisperGroupRef}>
                <div className="model-group-header">
                    <h3 className="settings-section-title">Whisper</h3>
                    <span className="model-group-sub model-group-sub--whisper">by OpenAI · multilingual · any hardware</span>
                </div>

                <p className="model-group-desc">The widest language coverage (about 100 languages). For English or the main European languages, Parakeet is faster.</p>
                {whisperModel && (
                    <div className={`model-item-wrapper${pulseModelIds.has(whisperModel.id) ? ' model-item-wrapper--pulse' : ''}`}>
                        <ModelRow model={whisperModel} {...rowProps} showAneBadge={aneBadgeFor(whisperModel)} />
                        {aneBadgeFor(whisperModel) && !whisperModel.downloaded && (
                            <p className="model-group-desc" data-testid="ane-bundle-note">
                                Includes the Apple Neural Engine encoder: one download gets both files.
                            </p>
                        )}
                    </div>
                )}
                {whisperEncoder && whisperModel?.downloaded && !whisperEncoder.downloaded && (
                    <div className="whisper-coreml-match">
                        <div className="coreml-inline-header">
                            <h4 className="settings-section-subtitle">Neural Engine encoder</h4>
                            <span className="model-group-badge">Apple Silicon</span>
                        </div>
                        <p className="model-group-desc">Only needed if Whisper was downloaded before the encoder came bundled with it.</p>
                        <ModelRow model={whisperEncoder} {...rowProps} />
                    </div>
                )}

                <div className="setting-card" id="whisper-spoken-language" style={{ marginTop: '12px' }}>
                    <div className="setting-card-header">
                        <span className="setting-card-label">Spoken language</span>
                        <select
                            id="whisper-spoken-language-select"
                            data-testid="whisper-spoken-language-select"
                            aria-label="Language you speak, for multilingual Whisper models"
                            className="select-input"
                            value={spokenLanguage}
                            onChange={(e) => handleSpokenLanguage(e.target.value)}
                        >
                            {SPOKEN_LANGUAGES.map(({ value, label }) => (
                                <option key={value} value={value}>{label}</option>
                            ))}
                        </select>
                    </div>
                    <p className="setting-card-desc">For multilingual models. Auto-detect can misread short phrases.</p>
                </div>
            </div>

            {/* ── Granite ─────────────────────────────────────────── */}
            <div className="model-group" id="models-group-granite" data-testid="models-group-granite" ref={graniteGroupRef}>
                <div className="model-group-header">
                    <h3 className="settings-section-title">Granite Speech 5</h3>
                    <span className="model-group-sub model-group-sub--granite">by IBM · English · fastest</span>
                </div>
                <div className="model-list">
                    {graniteModels.map(m => (
                        <div key={m.id} className={`model-item-wrapper${pulseModelIds.has(m.id) ? ' model-item-wrapper--pulse' : ''}`}>
                            <ModelRow model={m} {...rowProps} />
                        </div>
                    ))}
                </div>
            </div>

            {/* ── Parakeet ───── */}
            {parakeetModels.length > 0 && (
            <div className="model-group" id="models-group-parakeet" data-testid="models-group-parakeet" ref={parakeetGroupRef}>
                <div className="model-group-header">
                    <h3 className="settings-section-title">Parakeet</h3>
                    <span className="model-group-sub">by NVIDIA · 25 languages · punctuated · fast without a GPU</span>
                </div>
                <div className="model-list">
                    {parakeetModels.map(m => (
                        <div key={m.id} className={`model-item-wrapper${pulseModelIds.has(m.id) ? ' model-item-wrapper--pulse' : ''}`}>
                            <ModelRow model={m} {...rowProps} />
                        </div>
                    ))}
                </div>
            </div>
            )}

            {/* ── Qwen3-ASR ───── */}
            {qwen3Models.length > 0 && (
            <div className="model-group" id="models-group-qwen3" data-testid="models-group-qwen3" ref={qwen3GroupRef}>
                <div className="model-group-header">
                    <h3 className="settings-section-title">Qwen3-ASR</h3>
                    <span className="model-group-badge model-group-badge--warn">Experimental</span>
                    <span className="model-group-sub">by Qwen · multilingual · most accurate</span>
                </div>
                <div className="model-list">
                    {qwen3Models.map(m => (
                        <div key={m.id} className={`model-item-wrapper${pulseModelIds.has(m.id) ? ' model-item-wrapper--pulse' : ''}`}>
                            <ModelRow model={m} {...rowProps} />
                        </div>
                    ))}
                </div>
            </div>
            )}

            {/* ── Post-Processing Models ────────────────────────────── */}
            <div className="model-group" id="models-group-postprocessing" data-testid="models-group-postprocessing">
                <div className="model-group-header">
                    <h3 className="settings-section-title">Post-Processing</h3>
                    <span className="model-group-sub">optional · grammar correction</span>
                </div>
                <div className="model-list">
                    {llmModels.map(m => <ModelRow key={m.id} model={m} {...rowProps} />)}
                </div>
            </div>

            <div ref={actionsGroupRef} className="model-group" id="models-group-actions" data-testid="models-group-actions">
                <div className="model-group-header">
                    <h3 className="settings-section-title">Meeting action items</h3>
                    <span className="model-group-sub">local drafts · review before adding</span>
                </div>
                <div className="model-list">{models.filter(m => m.id === 'nuextract3-4b-q4').map(m => <ModelRow key={m.id} model={m} {...rowProps} />)}</div>
            </div>

            {/* ── Meeting speakers (separation + recognition) ──────── */}
            <div className="model-group" id="models-group-speaker" data-testid="models-group-speaker">
                <div className="model-group-header">
                    <h3 className="settings-section-title">Meeting speakers</h3>
                    <span className="model-group-sub">who spoke when · recognises people by voice · Speaker Vault</span>
                </div>
                <div className="model-list">
                    <ModelRow
                        model={speakerBundle}
                        downloadProgress={speakerBundleProgress ? { [MEETING_SPEAKERS_ID]: speakerBundleProgress } : {}}
                        onDownload={() => downloadMeetingSpeakers(models, onDownload)}
                        onDelete={() => deleteMeetingSpeakers(models, onDelete)}
                        onCancelDownload={() => cancelMeetingSpeakers(onCancelDownload, downloadProgress)}
                    />
                </div>
            </div>

            {/* ── Built-in models (ship with the app, nothing to download) ── */}
            <div className="model-group" id="models-group-builtin" data-testid="models-group-builtin">
                <div className="model-group-header">
                    <h3 className="settings-section-title">Built into the app</h3>
                    <span className="model-group-sub">always installed · no download</span>
                </div>
                <div className="model-list">
                    <div className="model-item" aria-label="RNNoise noise reduction, built in">
                        <div className="model-info">
                            <div className="model-title-row">
                                <h3>RNNoise (noise reduction)</h3>
                            </div>
                            <p className="model-desc">
                                Small neural network compiled into Taurscribe. Used when Background noise reduction is on.
                            </p>
                        </div>
                        <div className="model-row-actions">
                            <span className="model-group-sub">Built in</span>
                        </div>
                    </div>
                    <div className="model-item" aria-label="Overlapping voice isolation, built in" data-testid="models-builtin-voice-isolation">
                        <div className="model-info">
                            <div className="model-title-row">
                                <h3>Overlapping voice isolation (Duet)</h3>
                            </div>
                            <p className="model-desc">
                                Duet, a 2.8 MB two-voice separator built into Taurscribe and based on SEAL-small. Splits moments where two people talk at once into two voices for voice previews. Never changes the original recording or transcript. <a href="https://github.com/Xiang-Lin75/SEAL" target="_blank" rel="noreferrer">Model and credits (MIT)</a>
                            </p>
                        </div>
                        <div className="model-row-actions">
                            <span className="model-group-sub">Built in</span>
                        </div>
                    </div>
                </div>
            </div>

            {/* ── Retired models still on disk ── */}
            {olderModels.length > 0 && (
                <div className="model-group" id="models-group-older" data-testid="models-group-older">
                    <div className="model-group-header">
                        <h3 className="settings-section-title">Older models</h3>
                        <span className="model-group-sub">no longer offered · still work · delete to free space</span>
                    </div>
                    <p className="model-group-desc">Replaced by the models above. They keep working until you delete them.</p>
                    <div className="model-list">{olderModels.map(m => <ModelRow key={m.id} model={m} {...rowProps} />)}</div>
                </div>
            )}

        </div>
    );
}
