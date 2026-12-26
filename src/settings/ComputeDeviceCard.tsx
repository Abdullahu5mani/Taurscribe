import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import {
    JOB_DEVICES,
    KEEP_GPU_READY_KEY,
    REHEARSAL_KEY,
    chipName,
    deviceChoices,
    deviceLabel,
    fastest,
    loadDeviceReport,
    presentDevice,
    recommendChips,
    selectedDeviceId,
    type Arrangement,
    type ComputeDevice,
    type DeviceReport,
    type JobDeviceKey,
    type Rehearsal,
    type RehearsalStep,
    type SpeedReport,
} from '../models/computeDevices';
import { engineShortName, formatModelDisplay } from '../models/modelDisplay';
import { ChipBoard, type BoardJob } from './ChipBoard';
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

function seconds(s: number) {
    return `${s.toFixed(s < 0.095 ? 2 : 1)} s`;
}

/** How a file did during the mock meeting. */
function fileSpeed(a: Arrangement) {
    return a.file_realtime > 0 ? formatRealtime(a.file_realtime) : 'waits';
}

/**
 * Settings → Models: a board of this computer's chips, where each kind of work
 * is a tag you drag to the chip that should do it, and tests that say which
 * chip is best at what. Hidden where there is nothing to choose (Macs, CPU builds).
 */
export function ComputeDeviceCard({ asrBackend, computeDevice, onSelect, blocked, llmBackend = 'gpu', llmComputeDevice = 'same', onSelectLlmDevice, enableGrammarLM = false, transcriptionStyle = 'Clean' }: Props) {
    const [report, setReport] = useState<DeviceReport | null>(null);
    const [speeds, setSpeeds] = useState<SpeedReport | null>(null);
    const [measuring, setMeasuring] = useState<string | null>(null);
    const [error, setError] = useState<string | null>(null);
    const [includeFlowScribe, setIncludeFlowScribe] = useState(enableGrammarLM);
    const [flowAvailable, setFlowAvailable] = useState(false);
    const [keepGpuReady, setKeepGpuReady] = useState(false);
    const [rehearsal, setRehearsal] = useState<Rehearsal | null>(null);
    const [step, setStep] = useState<RehearsalStep | null>(null);
    const [rehearsing, setRehearsing] = useState(false);
    const [jobDevices, setJobDevices] = useState<Partial<Record<JobDeviceKey, string>>>({});

    useEffect(() => {
        let alive = true;
        loadDeviceReport().then((r) => alive && setReport(r));
        settingsStore()
            .then(async (store) => {
                const saved = await store.get<boolean>(KEEP_GPU_READY_KEY);
                const jobs = await Promise.all(JOB_DEVICES.map(async ({ key }) => [key, await store.get<string>(key)] as const));
                const last = await store.get<Rehearsal>(REHEARSAL_KEY);
                if (!alive) return;
                if (last?.arrangements?.length) setRehearsal(last);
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

    useEffect(() => {
        if (!rehearsing) return;
        const off = listen<RehearsalStep>(EVENTS.chipRehearsalProgress, (e) => setStep(e.payload));
        return () => { off.then((f) => f()); };
    }, [rehearsing]);

    if (!report || report.build_flavor === 'apple') return null;
    const { gpus, npus } = deviceChoices(report);
    if (gpus.length === 0) return null;

    const cpu: ComputeDevice = report.compute_devices.find((d) => d.kind === 'cpu') ?? { id: 'cpu', name: 'CPU', backend: 'CPU', kind: 'cpu', memory_gb: null, usable: true, note: null };
    const options = [...gpus, cpu];
    // One entry per chip: a card reached through two drivers is still one card.
    const chips = options.filter((d, i) => options.findIndex((o) => o.name === d.name) === i);
    const selected = selectedDeviceId(asrBackend, computeDevice, gpus);
    const main = chips.find((d) => d.name === options.find((o) => o.id === selected)?.name)?.id ?? selected;
    const jobOn = (key: JobDeviceKey) => presentDevice(jobDevices[key], chips) ?? main;
    const cleanupOn = llmBackend === 'cpu' || llmComputeDevice === 'cpu' ? 'cpu' : presentDevice(llmComputeDevice, chips) ?? main;
    const saved: Partial<Record<BoardJob, string>> = {
        dictation: main,
        live_meeting_device: jobOn('live_meeting_device'),
        final_meeting_device: jobOn('final_meeting_device'),
        files_device: jobOn('files_device'),
        ...(onSelectLlmDevice && enableGrammarLM ? { cleanup: cleanupOn } : {}),
    };
    // While it rehearses, the board shows the arrangement being tried.
    const placed = !step ? saved : {
        ...saved,
        dictation: step.dictation,
        ...(step.stage === 'together' ? { live_meeting_device: step.live, files_device: step.files } : {}),
        ...(step.stage === 'final' ? { final_meeting_device: step.live } : {}),
    };
    const busyChips = !step ? [] : [step.dictation, step.live, step.files].filter(Boolean);
    // Results from chips this computer no longer has say nothing about it now.
    const results = rehearsal && rehearsal.arrangements.every((r) => [r.dictation, r.live, r.files].every((id) => chips.some((d) => d.id === id))) ? rehearsal : null;
    const advice = results ? recommendChips(results) : null;
    const suggested: Partial<Record<BoardJob, string>> | undefined = advice ? {
        dictation: advice.best.dictation,
        live_meeting_device: advice.best.live,
        final_meeting_device: advice.final,
        files_device: advice.best.files,
    } : undefined;
    const follows = suggested && (Object.keys(suggested) as BoardJob[]).every((job) => suggested[job] === saved[job]);
    const now = results?.arrangements.find((r) => r.dictation === saved.dictation && r.live === saved.live_meeting_device && r.files === saved.files_device);
    const finalNow = results?.finals.find((f) => f.device_id === saved.final_meeting_device);
    const notes: Partial<Record<BoardJob, string>> = step || !now ? {} : {
        dictation: `${seconds(now.dictation_wait_s)} wait`,
        live_meeting_device: `${seconds(now.live_behind_s)} behind`,
        files_device: fileSpeed(now),
        ...(finalNow && results ? { final_meeting_device: formatRealtime(results.final_audio_s / finalNow.seconds) } : {}),
    };
    const chipSpeeds = Object.fromEntries([
        ...(results?.chips.map((c) => [c.device_id, c.realtime] as const) ?? []),
        ...(speeds?.results.filter((r) => !r.error).map((r) => [r.device_id, r.realtime] as const) ?? []),
    ]);
    const nameOf = (id: string) => { const chip = chips.find((d) => d.id === id); return chip ? chipName(chip) : id; };
    const best = speeds ? fastest(speeds.results) : null;
    const locked = blocked || measuring !== null || rehearsing;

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

    const chooseDictation = async (id: string) => {
        const chip = chips.find((d) => d.id === id);
        if (!chip) return;
        // The other tags stay where the board shows them.
        for (const { key } of JOB_DEVICES) if (jobOn(key) === main) await chooseJobDevice(key, main);
        if (saved.cleanup && llmBackend === 'gpu' && llmComputeDevice === 'same') onSelectLlmDevice?.(main);
        await onSelect(chip.kind === 'cpu' ? 'cpu' : 'gpu', chip.kind === 'cpu' ? undefined : chip.id, deviceLabel(chip));
    };

    const moveJob = (job: BoardJob, id: string) => {
        setError(null);
        if (job === 'dictation') void chooseDictation(id).catch((e) => setError(String(e)));
        else if (job === 'cleanup') onSelectLlmDevice?.(id !== 'cpu' && id === main ? 'same' : id);
        else void chooseJobDevice(job, id === main ? 'same' : id);
    };

    const applySuggestion = async () => {
        if (!suggested) return;
        setError(null);
        try {
            if (suggested.dictation !== main) await chooseDictation(suggested.dictation!);
            for (const { key } of JOB_DEVICES) await chooseJobDevice(key, suggested[key] === suggested.dictation ? 'same' : suggested[key]!);
        } catch (e) {
            setError(String(e));
        }
    };

    const rehearse = async () => {
        setError(null);
        setRehearsing(true);
        try {
            const res = await invoke<CommandResult<Rehearsal>>('rehearse_chips');
            if (!res.ok || !res.data) { setError(res.error?.message ?? 'The test failed'); return; }
            setRehearsal(res.data);
            if (res.data.restore_error) setError(`Test finished, but the previous model could not be restored: ${res.data.restore_error}`);
            const store = await settingsStore();
            await store.set(REHEARSAL_KEY, res.data);
            await store.save();
        } catch (e) {
            if (!String(e).includes('cancelled')) setError(String(e));
        } finally {
            setRehearsing(false);
            setStep(null);
        }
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

    const tried = Math.min(chips.length, 3);
    const minutes = Math.max(1, Math.round((chips.length * 8 + tried * tried * 17 + tried * 5) / 60));
    const doing = !step ? 'Getting the chips ready…'
        : step.stage === 'alone' ? `Timing ${nameOf(step.dictation)} on its own`
        : step.stage === 'final' ? `Finishing the meeting on ${nameOf(step.live)} while you dictate`
        : `A meeting on ${nameOf(step.live)}, a file on ${nameOf(step.files)}, you dictating on ${nameOf(step.dictation)}`;

    return (
        <div className="setting-card device-card" id="models-compute-device" data-testid="models-compute-device">
            <div className="setting-card-header">
                <span className="setting-card-label">What each chip does</span>
            </div>
            <p className="setting-card-desc">
                Drag a tag to the chip that should do that work, or select it and then the chip. Work on different chips runs at the same time. Each chip loads its own copy of the model: a graphics card keeps it in its own memory, the others in RAM. When memory runs low, everything shares dictation’s copy.
            </p>
            <ChipBoard chips={chips} placed={placed} onMove={moveJob} disabled={locked} rehearsing={rehearsing} busy={busyChips} speeds={chipSpeeds} notes={notes} suggested={rehearsing || follows ? undefined : suggested} />
            {npus.length > 0 && <p className="setting-card-desc" data-testid="npu-note">{npus.map((d) => d.name).join(', ')}: the speech models can’t use this chip yet.</p>}

            {chips.length > 1 && (
                <div className="rehearsal" data-testid="chip-rehearsal">
                    <div className="rehearsal-bar">
                        {rehearsing ? (
                            <>
                                <div id="rehearsal-now" data-testid="rehearsal-now" className="rehearsal-now" role="status">
                                    {doing}{step ? ` (${step.step} of ${step.steps})` : ''}
                                    <div className="rehearsal-track"><span style={{ width: `${step ? (step.step / step.steps) * 100 : 0}%` }} /></div>
                                </div>
                                <button id="stop-rehearsal" data-testid="stop-rehearsal" type="button" className="ghost-btn" onClick={() => { void invoke('stop_chip_rehearsal').catch(() => {}); }}>Stop</button>
                            </>
                        ) : (
                            <>
                                <button id="start-rehearsal" data-testid="start-rehearsal" type="button" className="ghost-btn storage-primary" onClick={() => void rehearse()} disabled={locked}>{results ? 'Test again' : 'Find the best setup'}</button>
                                <span className="storage-hint">Plays a mock meeting while it dictates and transcribes a file, on every combination of chips. About {minutes} {minutes === 1 ? 'minute' : 'minutes'}; it doesn’t record you or play sound.</span>
                            </>
                        )}
                    </div>
                    {!rehearsing && advice && results && (
                        <div className="rehearsal-verdict" data-testid="rehearsal-verdict">
                            <h4>{follows ? 'You’re using the best setup it found' : 'Best setup it found'}</h4>
                            <ul>
                                <li>Dictation on {nameOf(advice.best.dictation)}: text {seconds(advice.best.dictation_wait_s)} after you stop, with everything else running.</li>
                                <li>Live meeting text on {nameOf(advice.best.live)}: {seconds(advice.best.live_behind_s)} behind the speech.</li>
                                <li>Files on {nameOf(advice.best.files)}: {advice.best.file_realtime > 0 ? <>{Math.round(advice.best.file_realtime)} minutes of audio a minute, even during a meeting.{advice.together && advice.together.file_realtime === 0 && advice.best.files !== advice.best.dictation ? ' With dictation, a file would wait until the meeting ends.' : ''}</> : 'they wait until the meeting ends.'}</li>
                                <li>Final transcripts on {nameOf(advice.final)}: an hour takes about {Math.max(1, Math.round((results.finals.find((f) => f.device_id === advice.final)?.seconds ?? 0) / results.final_audio_s * 3600 / 60))} min, plus working out who spoke.</li>
                            </ul>
                            {!follows && <button id="use-device-suggestion" data-testid="use-device-suggestion" type="button" className="ghost-btn" onClick={() => void applySuggestion()} disabled={locked}>Use this setup</button>}
                            <details className="rehearsal-all">
                                <summary>All {results.arrangements.length} combinations, tested with {engineShortName(results.model) ?? 'Whisper'} {formatModelDisplay(results.model)}</summary>
                                <div className="rehearsal-scroll">
                                    <table>
                                        <thead><tr><th>Live text on</th><th>File on</th><th>Dictation wait</th><th>Live text behind</th><th>File speed</th></tr></thead>
                                        <tbody>
                                            {results.arrangements.map((r) => (
                                                <tr key={`${r.live}|${r.files}`} data-best={r === advice.best}>
                                                    <td>{nameOf(r.live)}</td><td>{nameOf(r.files)}</td><td>{seconds(r.dictation_wait_s)}</td><td>{seconds(r.live_behind_s)}</td><td>{fileSpeed(r)}</td>
                                                </tr>
                                            ))}
                                        </tbody>
                                    </table>
                                </div>
                                {results.chips.filter((c) => c.error).map((c) => <p key={c.device_id} className="storage-hint">{c.name} wasn’t tried: {c.error}</p>)}
                            </details>
                        </div>
                    )}
                </div>
            )}
            <div className="model-memory-launch">
                <div className="model-memory-launch-text">
                    <span className="setting-card-label">Keep GPU ready while recording</span>
                    <p className="setting-card-desc">
                        After a couple of seconds idle, a graphics card drops to power saving, which adds a few hundred milliseconds when you stop. This keeps it busy while you talk so text arrives faster. <strong>Uses more power while recording</strong> (on a laptop GPU, about 4 W more with Granite and up to 20 W with larger models) and drains a laptop battery faster. “Time each chip alone” shows the difference on this PC.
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
            <div className="storage-speed-block">
                <label className="device-benchmark-toggle">
                    <input id="benchmark-include-flowscribe" data-testid="benchmark-include-flowscribe" aria-label="Include FlowScribe cleanup" type="checkbox" checked={includeFlowScribe} onChange={(e) => { setIncludeFlowScribe(e.target.checked); setSpeeds(null); }} disabled={locked || (!flowAvailable && !includeFlowScribe)} />
                    Include FlowScribe cleanup
                </label>
                {!flowAvailable && <span className="storage-hint">Download FlowScribe in Models to include cleanup.</span>}
                <button id="device-measure-speed" data-testid="device-measure-speed" type="button" className="ghost-btn" onClick={measure} disabled={locked}>
                    {measuring !== null ? <><span className="storage-spinner" /> {measuring}</> : 'Time each chip alone'}
                </button>
                {speeds && measuring === null && (
                    <div className="rehearsal-all rehearsal-scroll" data-testid="device-speeds">
                        <table>
                            <thead><tr><th>Chip</th><th>Speed</th><th>Load</th><th>Transcribe</th><th>After idle</th><th>Kept ready</th>{speeds.include_flowscribe && <th>Cleanup</th>}</tr></thead>
                            <tbody>
                                {speeds.results.map((r) => {
                                    const d = options.find((o) => o.id === r.device_id);
                                    return (
                                        <tr key={r.device_id} data-best={best?.device_id === r.device_id && speeds.results.length > 1} data-testid={`device-speed-${r.device_id}`}>
                                            <td>{d ? (chips.includes(d) ? chipName(d) : deviceLabel(d)) : r.name}</td>
                                            {r.error ? <td colSpan={speeds.include_flowscribe ? 6 : 5} className="device-error" title={r.error}>Failed</td> : <>
                                                <td>{formatRealtime(r.realtime)}</td><td>{seconds(r.load_s)}</td><td>{seconds(r.transcribe_s)}</td>
                                                <td>{(r.after_idle_s ?? 0) > 0 ? seconds(r.after_idle_s!) : '–'}</td><td>{(r.kept_ready_s ?? 0) > 0 ? seconds(r.kept_ready_s!) : '–'}</td>
                                                {speeds.include_flowscribe && <td>{seconds(r.flowscribe_s)}</td>}
                                            </>}
                                        </tr>
                                    );
                                })}
                            </tbody>
                        </table>
                    </div>
                )}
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
