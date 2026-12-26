import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import {
    JOB_DEVICES,
    KEEP_GPU_READY_KEY,
    deviceChoices,
    deviceLabel,
    fastest,
    loadDeviceReport,
    selectedDeviceId,
    sizeInMb,
    suggestLiveDevice,
    type ComputeDevice,
    type DeviceReport,
    type DeviceSpeed,
    type JobDeviceKey,
    type SpeedReport,
} from '../models/computeDevices';
import modelCatalog from '../models/modelCatalog.json';
import { settingsStore } from "./store";
import { EVENTS } from "../events";
import { log } from "../shared/log";

interface Props {
    asrBackend: 'gpu' | 'cpu';
    computeDevice: string;
    onSelect: (backend: 'gpu' | 'cpu', device?: string, label?: string) => Promise<void>;
    /** Recording or a model loading: switching would be refused. */
    blocked: boolean;
    llmBackend?: 'gpu' | 'cpu';
    llmComputeDevice?: string;
    onSelectLlmDevice?: (id: string) => void;
    enableGrammarLM?: boolean;
    transcriptionStyle?: string;
}

interface CommandResult<T> { ok: boolean; data?: T; error?: { code: string; message: string } }

function formatRealtime(x: number) {
    return x >= 10 ? `${Math.round(x)}×` : `${x.toFixed(1)}×`;
}

/**
 * Settings → Models: which device the speech models run on, and a speed test
 * across them. Hidden where there is nothing to choose (Macs, CPU builds).
 */
export function ComputeDeviceCard({ asrBackend, computeDevice, onSelect, blocked, llmBackend = 'gpu', llmComputeDevice = 'same', onSelectLlmDevice, enableGrammarLM = false, transcriptionStyle = 'Clean' }: Props) {
    const [report, setReport] = useState<DeviceReport | null>(null);
    const [speeds, setSpeeds] = useState<SpeedReport | null>(null);
    const [measuring, setMeasuring] = useState<string | null>(null);
    const [error, setError] = useState<string | null>(null);
    const [includeFlowScribe, setIncludeFlowScribe] = useState(enableGrammarLM);
    const [flowAvailable, setFlowAvailable] = useState(false);
    const [keepGpuReady, setKeepGpuReady] = useState(false);
    const [jobDevices, setJobDevices] = useState<Partial<Record<JobDeviceKey, string>>>({});

    useEffect(() => {
        let alive = true;
        loadDeviceReport().then((r) => alive && setReport(r));
        settingsStore()
            .then(async (store) => {
                const saved = await store.get<boolean>(KEEP_GPU_READY_KEY);
                const jobs = await Promise.all(JOB_DEVICES.map(async ({ key }) => [key, await store.get<string>(key)] as const));
                if (!alive) return;
                setKeepGpuReady(saved === true);
                setJobDevices(Object.fromEntries(jobs.filter(([, id]) => id)));
            })
            .catch(() => { });
        const refresh = () => { void invoke<boolean>('check_grammar_llm_available').then((available) => alive && setFlowAvailable(available)).catch(() => {}); };
        refresh();
        const off = listen(EVENTS.modelsChanged, refresh);
        return () => { alive = false; off.then(f => f()).catch(() => {}); };
    }, []);

    useEffect(() => {
        if (measuring === null) return;
        const off = listen<{ index: number; total: number; device: string; round?: number; rounds?: number }>(EVENTS.computeBenchmarkProgress, (e) => {
            setMeasuring(`Testing ${e.payload.device} (${e.payload.index + 1} of ${e.payload.total})${e.payload.round ? ` · run ${e.payload.round}/${e.payload.rounds}` : ''}…`);
        });
        return () => { off.then((f) => f()); };
    }, [measuring !== null]); // eslint-disable-line react-hooks/exhaustive-deps -- subscribes when a measurement starts or stops, not as its text changes

    if (!report || report.build_flavor === 'apple') return null;
    const { gpus, npus } = deviceChoices(report);
    if (gpus.length === 0) return null;

    const cpu: ComputeDevice = report.compute_devices.find((d) => d.kind === 'cpu') ?? { id: 'cpu', name: 'CPU', backend: 'CPU', kind: 'cpu', memory_gb: null, usable: true, note: null };
    const options = [...gpus, cpu];
    // One entry per chip: a card reached through two drivers is still one card.
    const chips = options.filter((d, i) => options.findIndex((o) => o.name === d.name) === i);
    const selected = selectedDeviceId(asrBackend, computeDevice, gpus);
    const modelMb = sizeInMb((modelCatalog as { id: string; size: string }[]).find((m) => m.id === speeds?.model)?.size);
    const suggested = speeds ? suggestLiveDevice(speeds, chips, selected, modelMb) : null;
    const suggestedChip = chips.find((d) => d.id === suggested?.device_id);
    const usesSuggestion = JOB_DEVICES.every(({ key }) => (jobDevices[key] ?? 'same') === (key === 'live_meeting_device' && suggested ? suggested.device_id : 'same'));
    const best = speeds ? fastest(speeds.results) : null;
    const max = Math.max(...(speeds?.results.map((r) => r.realtime) ?? [1]), 1);
    const speedFor = (id: string): DeviceSpeed | undefined => speeds?.results.find((r) => r.device_id === id);

    const choose = (d: ComputeDevice) => {
        if (blocked || d.id === selected) return;
        void onSelect(d.kind === 'cpu' ? 'cpu' : 'gpu', d.kind === 'cpu' ? undefined : d.id, deviceLabel(d));
    };

    const handleKeepGpuReady = async (enabled: boolean) => {
        setKeepGpuReady(enabled);
        try {
            const store = await settingsStore();
            await store.set(KEEP_GPU_READY_KEY, enabled);
            await store.save();
        } catch (e) {
            log.error('Failed to save the keep-GPU-ready setting:', e);
        }
    };

    const chooseJobDevice = async (key: JobDeviceKey, id: string) => {
        const before = jobDevices[key];
        setJobDevices((all) => ({ ...all, [key]: id }));
        try {
            const store = await settingsStore();
            await store.set(key, id);
            await store.save();
        } catch (e) {
            setJobDevices((all) => ({ ...all, [key]: before }));
            setError(`Could not save the device: ${e}`);
        }
    };

    const applySuggestion = async () => {
        for (const { key } of JOB_DEVICES) await chooseJobDevice(key, key === 'live_meeting_device' && suggested ? suggested.device_id : 'same');
    };

    const measure = async () => {
        setError(null);
        setMeasuring('Starting…');
        try {
            const res = await invoke<CommandResult<SpeedReport>>('benchmark_compute_devices', {
                includeFlowscribe: includeFlowScribe,
                flowscribeDeviceId: llmComputeDevice,
                flowscribeUseGpu: llmBackend === 'gpu',
                style: transcriptionStyle,
            });
            if (res.ok && res.data) { setSpeeds(res.data); if (res.data.restore_error) setError(`Test finished, but the previous model could not be restored: ${res.data.restore_error}`); }
            else setError(res.error?.message ?? 'The speed test failed');
        } catch (e) {
            setError(String(e));
        } finally {
            setMeasuring(null);
        }
    };

    return (
        <div className="setting-card device-card" id="models-compute-device" data-testid="models-compute-device">
            <div className="setting-card-header">
                <span className="setting-card-label">Speech runs on</span>
            </div>
            <div id="device-list" data-testid="device-list" className="device-list" role="radiogroup" aria-label="Speech model device">
                {options.map((d) => {
                    const speed = speedFor(d.id);
                    const isBest = best?.device_id === d.id && (speeds?.results.length ?? 0) > 1;
                    return (
                        <button id={`device-row-${d.kind === 'cpu' ? 'cpu' : d.id}`} data-testid={`device-row-${d.kind === 'cpu' ? 'cpu' : d.id}`}
                            key={d.id}
                            type="button"
                            role="radio"
                            aria-checked={d.id === selected}
                            className={`device-row${d.id === selected ? ' device-row--active' : ''}`}

                            onClick={() => choose(d)}
                            disabled={blocked || measuring !== null}
                        >
                            <span className="device-radio" aria-hidden />
                            <span className="device-name">
                                {d.kind === 'cpu' ? 'CPU' : d.name}
                                <span className="device-meta">
                                    {d.kind === 'cpu' ? 'Works everywhere, slowest' : `${d.backend}${d.kind === 'igpu' ? ' · integrated' : ''}${d.memory_gb ? ` · ${d.memory_gb.toFixed(0)} GB` : ''}`}
                                </span>
                            </span>
                            {speed && (
                                speed.error
                                    ? <span className="device-speed device-speed--error" title={speed.error}>Failed</span>
                                    : <span className="device-speed">
                                        <span className="storage-bar-track"><span className="storage-bar-fill" style={{ width: `${Math.max(3, (speed.realtime / max) * 100)}%` }} /></span>
                                        <span className="storage-bar-value">{formatRealtime(speed.realtime)}</span>
                                        <span className="device-timing">Unloaded {speed.unloaded_total_s.toFixed(2)} s · Loaded {speed.loaded_total_s.toFixed(2)} s</span>
                                        <span className="device-timing">Speech load {speed.load_s.toFixed(2)} s · Transcribe {speed.transcribe_s.toFixed(2)} s</span>
                                        {(speed.after_idle_s ?? 0) > 0 && (speed.kept_ready_s ?? 0) > 0 && (
                                            <span className="device-timing" data-testid={`device-idle-vs-ready-${d.kind === 'cpu' ? 'cpu' : d.id}`}>After idle {speed.after_idle_s!.toFixed(2)} s · Kept ready {speed.kept_ready_s!.toFixed(2)} s</span>
                                        )}
                                        {speeds?.include_flowscribe && <span className="device-timing">Cleanup load {speed.flowscribe_load_s.toFixed(2)} s · Clean up {speed.flowscribe_s.toFixed(2)} s</span>}
                                        {isBest && <span className="device-best">Fastest</span>}
                                    </span>
                            )}
                        </button>
                    );
                })}
                {npus.map((d) => (
                    <div key={d.id} className="device-row device-row--unavailable" title={d.note ?? undefined}>
                        <span className="device-radio" aria-hidden />
                        <span className="device-name">
                            {d.name}
                            <span className="device-meta">NPU · not supported by the speech models yet</span>
                        </span>
                    </div>
                ))}
            </div>
            <div className="model-memory-launch">
                <div className="model-memory-launch-text">
                    <span className="setting-card-label">Keep GPU ready while recording</span>
                    <p className="setting-card-desc">
                        After a couple of seconds idle, a graphics card drops to power saving, which adds a few hundred milliseconds when you stop. This keeps it busy while you talk so text arrives faster. <strong>Uses more power while recording</strong> (on a laptop GPU, about 4 W more with Granite and up to 20 W with larger models) and drains a laptop battery faster. Measure speed shows the difference on this PC.
                    </p>
                </div>
                <label className="switch" htmlFor="keep-gpu-ready-toggle">
                    <input
                        id="keep-gpu-ready-toggle"
                        data-testid="keep-gpu-ready-toggle"
                        role="switch"
                        aria-checked={keepGpuReady}
                        aria-label="Keep GPU ready while recording (uses more power)"
                        type="checkbox"
                        checked={keepGpuReady}
                        onChange={e => handleKeepGpuReady(e.target.checked)}
                    />
                    <span className="slider round" />
                </label>
            </div>
            <div className="device-jobs" data-testid="device-jobs">
                <span className="setting-card-label">Run other work somewhere else</span>
                <p className="setting-card-desc">
                    Put meetings or files on another chip and they run at the same time as dictation. Each chip loads its own copy of the model, in its own memory or in RAM. When memory runs low, they share dictation’s model instead.
                </p>
                {speeds && measuring === null && chips.length > 1 && (
                    <div className="device-suggestion" data-testid="device-suggestion">
                        <span>
                            {suggested && suggestedChip
                                ? <><strong>Suggested:</strong> live meeting text on {suggestedChip.kind === 'cpu' ? 'the CPU' : deviceLabel(suggestedChip).split(' · ')[0]} ({formatRealtime(speeds.clip_seconds / suggested.transcribe_s)} faster than speech). Keep files and final transcripts with dictation.</>
                                : <><strong>Suggested:</strong> keep everything with dictation. No other chip here is fast enough with room for a second model.</>}
                        </span>
                        {!usesSuggestion && <button id="use-device-suggestion" data-testid="use-device-suggestion" type="button" className="ghost-btn" onClick={() => void applySuggestion()}>Use this</button>}
                    </div>
                )}
                {JOB_DEVICES.map(({ key, label }) => {
                    const saved = jobDevices[key] ?? 'same';
                    const value = chips.some((d) => d.id === saved) ? saved : 'same';
                    return (
                        <label key={key} className="device-cleanup-select">
                            <span>{label}</span>
                            <select id={`job-device-${key}`} data-testid={`job-device-${key}`} aria-label={`${label} runs on`} value={value} onChange={(e) => void chooseJobDevice(key, e.target.value)}>
                                <option value="same">Same as dictation</option>
                                {chips.map((d) => <option key={d.id} value={d.id}>{deviceLabel(d).split(' · ')[0]}{d.kind === 'gpu' ? ' · own memory' : ' · uses RAM'}</option>)}
                            </select>
                        </label>
                    );
                })}
            </div>
            {onSelectLlmDevice && (
                <label className="device-cleanup-select">
                    <span>Word cleanup runs on</span>
                    <select id="flowscribe-compute-device" data-testid="flowscribe-compute-device" aria-label="Word cleanup runs on" value={llmBackend === 'cpu' ? 'cpu' : llmComputeDevice === 'cpu' ? 'same' : llmComputeDevice} onChange={(e) => { onSelectLlmDevice(e.target.value); setSpeeds(null); }} disabled={blocked || measuring !== null}>
                        <option value="same">Follow speech GPU</option>
                        {gpus.map((d) => <option key={d.id} value={d.id}>{deviceLabel(d)}{d.kind === 'igpu' ? ' · integrated' : ''}</option>)}
                        <option value="cpu">CPU</option>
                    </select>
                    <span className="storage-hint">FlowScribe can use the same GPU, another GPU, or the CPU.</span>
                </label>
            )}
            <div className="storage-speed-block">
                <label className="device-benchmark-toggle">
                    <input id="benchmark-include-flowscribe" data-testid="benchmark-include-flowscribe" aria-label="Include FlowScribe cleanup" type="checkbox" checked={includeFlowScribe} onChange={(e) => { setIncludeFlowScribe(e.target.checked); setSpeeds(null); }} disabled={blocked || measuring !== null || (!flowAvailable && !includeFlowScribe)} />
                    Include FlowScribe cleanup
                </label>
                {!flowAvailable && <span className="storage-hint">Download FlowScribe in Models to include cleanup.</span>}
                <button id="device-measure-speed" data-testid="device-measure-speed" type="button" className="ghost-btn" onClick={measure} disabled={blocked || measuring !== null}>
                    {measuring !== null ? <><span className="storage-spinner" /> {measuring}</> : 'Measure speed'}
                </button>
                {speeds && measuring === null && (
                    <span className="storage-hint">
                        {speeds.model} · {speeds.clip_seconds} s of speech · median of {speeds.rounds} runs · FlowScribe {speeds.include_flowscribe ? 'included' : 'off'}. Loaded totals include {speeds.include_flowscribe ? 'speech and cleanup' : 'speech recognition'}. Unloaded totals also include model loading. Disk caches are not cleared.
                        {speeds.results.some((r) => (r.kept_ready_s ?? 0) > 0) && ` After idle: transcription once the GPU sat idle 4 s, as while you talk. Kept ready: the same wait with Keep GPU ready on. Both are averages of ${speeds.rounds} runs.`}
                    </span>
                )}
                {error && <span className="storage-hint device-error">{error}</span>}
            </div>
        </div>
    );
}
