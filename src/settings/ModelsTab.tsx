import { useState, useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { DownloadableModel, DownloadProgress } from './types';
import { meetingSpeakersModel, meetingSpeakersProgress } from '../meetings/meetingSpeakers';
import { LOAD_MODEL_ON_LAUNCH_KEY, SMALLER_MODEL_WHEN_LOW_KEY } from '../models/useAutoUnload';
import { settingsStore } from "./store";
import { log } from "../shared/log";
import { useSpeechMachine } from "../models/useSpeechMachine";
import { whisperModelIdFor } from "../models/modelRecommendations";
import { bySpeechCardOrder, catalogModelFor, isSpeechModel, offeredOnThisMachine, speechChoices, modelFriendlyName } from "../models/speechChoices";
import { SpeechBenchmark } from '../models/SpeechBenchmark';
import { SPEECH_BENCHMARK_KEY, type SavedSpeechBenchmark, type SpeechBenchResult } from '../models/speechBenchmarkResults';
import { SpeechChoicesSection } from './SpeechChoicesSection';
import { ModelExtrasSection } from './ModelExtrasSection';
import { alignModelSize, type AlignStatus } from "../meetings/AlignSettings";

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
    /** The speech model dictation uses, as the app holds it ("large-v3-turbo" for Whisper). */
    activeSpeechModelId?: string | null;
    /** Switch dictation to a downloaded speech model (catalog id). */
    onUseSpeechModel?: (id: string) => void;
    /** Why switching models is off for now ("Stop recording first."). */
    speechSwitchBlockedReason?: string;
}

export function ModelsTab({ models, downloadProgress, onDownload, onDelete, onCancelDownload, scrollTarget, onScrollHandled, asrBackend = "gpu", computeDevice = "auto", onSelectComputeDevice, deviceSwitchBlocked = false, llmBackend, llmComputeDevice, onSelectLlmDevice, enableGrammarLM, transcriptionStyle, activeSpeechModelId, onUseSpeechModel, speechSwitchBlockedReason }: ModelsTabProps) {
    // Hardware and use, for the models offered; null while it is being read.
    const machine = useSpeechMachine();
    const isAppleSilicon = machine?.isAppleSilicon ?? false;
    // null: follow the default (open when the model in use is listed there).
    const [olderOpen, setOlderOpen] = useState<boolean | null>(null);
    const [pickedSize, setPickedSize] = useState<string | null>(null);
    const [advancedOpen, setAdvancedOpen] = useState(false);
    const [tickSize, setTickSize] = useState('');
    const [autoUnloadTimeout, setAutoUnloadTimeout] = useState<number>(1800);
    const [loadOnLaunch, setLoadOnLaunch] = useState(true);
    const [smallerWhenLow, setSmallerWhenLow] = useState(false);
    // Unset means detect (whisper.rs), so that is what the picker shows.
    const [spokenLanguage, setSpokenLanguage] = useState('auto');
    const [pulseModelIds, setPulseModelIds] = useState<Set<string>>(new Set());
    const [testOpen, setTestOpen] = useState(false);
    const [speeds, setSpeeds] = useState<SpeechBenchResult[]>([]);
    useEffect(() => {
        invoke<AlignStatus | null>('get_align_status').then(s => setTickSize(alignModelSize(s))).catch(() => setTickSize(alignModelSize(null)));
        settingsStore()
            .then(async (store) => {
                const savedLanguage = await store.get<string>('whisper_language');
                if (savedLanguage) setSpokenLanguage(savedLanguage);
                const savedTimeout = await store.get<number>('auto_unload_timeout_secs');
                if (savedTimeout !== null && savedTimeout !== undefined) {
                    setAutoUnloadTimeout(savedTimeout);
                }
                setSpeeds((await store.get<SavedSpeechBenchmark>(SPEECH_BENCHMARK_KEY))?.results ?? []);
                setLoadOnLaunch((await store.get<boolean>(LOAD_MODEL_ON_LAUNCH_KEY)) !== false);
                setSmallerWhenLow((await store.get<boolean>(SMALLER_MODEL_WHEN_LOW_KEY)) === true);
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

    const handleSmallerWhenLow = async (enabled: boolean) => {
        setSmallerWhenLow(enabled);
        try {
            const store = await settingsStore();
            await store.set(SMALLER_MODEL_WHEN_LOW_KEY, enabled);
            await store.save();
        } catch (e) {
            log.error('Failed to save the smaller-model setting:', e);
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

    // Every model offered on this computer is a card, the Cohere
    // family then Whisper; retired ones still on disk are under "Older models".
    const { choices, more } = machine ? speechChoices(models, machine) : { choices: [], more: [] };
    const cards = [...choices.map(c => c.model), ...more].sort(bySpeechCardOrder);
    const offered = offeredOnThisMachine(models, isAppleSilicon);
    // Also a speech model for another kind of computer that is here anyway. An
    // encoder that came with an offered Whisper is part of that one, not older.
    const olderModels = models.filter(m => m.downloaded
        && (m.retired || (!!machine && isSpeechModel(m) && !offered.includes(m)))
        && !offered.some(o => o.downloaded && m.id === `${o.id}-coreml`));
    const whisperModel = offered.find(m => m.id === whisperModelIdFor(isAppleSilicon));
    const whisperEncoder = offered.find(m => m.type === 'CoreML');
    const llmModels = models.filter(m => m.type === 'LLM' && !m.retired && m.id !== 'taurscribe-actions-4b-q4');
    const actionModels = models.filter(m => m.id === 'taurscribe-actions-4b-q4');
    // The two speaker models are one "Meeting speakers" download.
    const speakerBundle = meetingSpeakersModel(models);
    const speakerBundleProgress = meetingSpeakersProgress(models, downloadProgress);

    const activeModel = catalogModelFor(models, activeSpeechModelId);
    const showOlder = olderOpen ?? olderModels.some(m => m.id === activeModel?.id);
    // The language setting is Whisper's; it sits with the choices while Whisper is in use.
    const languageWithChoices = activeModel?.type === 'Whisper';

    // Scroll to the target model (an engine name, or "actions") and pulse it if it still needs downloading.
    const machineReady = machine !== null;
    useEffect(() => {
        if (!scrollTarget || !machineReady) return;
        const engineTarget = ['whisper', 'granite', 'cohere2'].includes(scrollTarget);
        if (!engineTarget && scrollTarget !== 'actions') return;
        const targetModel = engineTarget
            ? choices.find(c => c.engine === scrollTarget)?.model
            : actionModels[0];
        const targetModelId = targetModel && !targetModel.downloaded ? targetModel.id : undefined;

        const timer = setTimeout(() => {
            const el = document.getElementById(`models-group-${scrollTarget}`);
            if (el) {
                const container = el.closest('.settings-content') as HTMLElement | null;
                if (container) {
                    // Sections above keep loading (download states, model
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
                    el.scrollIntoView?.({ behavior: 'smooth', block: 'start' });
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
    // eslint-disable-next-line react-hooks/exhaustive-deps -- scrolls only when the target changes (or once the choices are known)
    }, [scrollTarget, machineReady]);

    const unloadsAfterEachUse = autoUnloadTimeout === 1;
    const testable = models.filter(m => isSpeechModel(m) && m.downloaded && !m.retired)
        .map(m => ({ id: m.id, name: modelFriendlyName(m) }));

    const spokenLanguageCard = (
        <div className="setting-card" id="whisper-spoken-language">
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
            <p className="setting-card-desc">For Whisper, the model with the most languages. Auto-detect can misread short phrases.</p>
        </div>
    );

    return (
        <div className="models-tab">
            <SpeechChoicesSection
                machine={machine} offered={cards} pickedSize={pickedSize} setPickedSize={setPickedSize} recommendedId={choices.find(c => c.recommended)?.model.id} speeds={speeds}
                olderModels={olderModels} showOlder={showOlder} setOlderOpen={setOlderOpen}
                languageWithChoices={languageWithChoices} spokenLanguageCard={spokenLanguageCard}
                pulseModelIds={pulseModelIds} rowProps={rowProps} aneBadgeFor={aneBadgeFor} activeModel={activeModel}
                onUseSpeechModel={onUseSpeechModel} speechSwitchBlockedReason={speechSwitchBlockedReason}
                whisperEncoder={whisperModel?.downloaded && !whisperEncoder?.downloaded ? whisperEncoder : undefined}
            >
                <div className="models-speed" id="models-speech-test" data-testid="models-speech-test">
                    <div className="models-speed-line">
                        <p className="setting-card-desc">Not sure? Time the models you have on this computer.</p>
                        <button type="button" id="models-speech-test-btn" data-testid="models-speech-test-btn" className="ghost-btn"
                            aria-expanded={testOpen} onClick={() => setTestOpen(o => !o)}>
                            {testOpen ? 'Close' : 'Test speed'}
                        </button>
                    </div>
                    {testOpen && (
                        <SpeechBenchmark idPrefix="models" models={testable} showSaved onTested={run => setSpeeds(run.results)}
                            onUseDictation={(id) => onUseSpeechModel?.(id)} />
                    )}
                </div>
            </SpeechChoicesSection>
            <ModelExtrasSection
                models={models} llmModels={llmModels} actionModels={actionModels} speakerBundle={speakerBundle}
                speakerBundleProgress={speakerBundleProgress} rowProps={rowProps} pulseModelIds={pulseModelIds}
                tickSize={tickSize} advancedOpen={advancedOpen} setAdvancedOpen={setAdvancedOpen}
                languageWithChoices={languageWithChoices} spokenLanguageCard={spokenLanguageCard}
                autoUnloadTimeout={autoUnloadTimeout} handleUpdateAutoUnload={handleUpdateAutoUnload}
                unloadsAfterEachUse={unloadsAfterEachUse} loadOnLaunch={loadOnLaunch} handleLoadOnLaunch={handleLoadOnLaunch}
                smallerWhenLow={smallerWhenLow} handleSmallerWhenLow={handleSmallerWhenLow} activeSpeechModelId={activeSpeechModelId}
                onSelectComputeDevice={onSelectComputeDevice} asrBackend={asrBackend} computeDevice={computeDevice}
                deviceSwitchBlocked={deviceSwitchBlocked} llmBackend={llmBackend} llmComputeDevice={llmComputeDevice}
                onSelectLlmDevice={onSelectLlmDevice} enableGrammarLM={enableGrammarLM} transcriptionStyle={transcriptionStyle}
                downloadProgress={downloadProgress} onDownload={onDownload} onDelete={onDelete} onCancelDownload={onCancelDownload}
            />
        </div>
    );
}
