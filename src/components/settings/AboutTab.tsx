import { useState, useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { getVersion } from '@tauri-apps/api/app';
import { openUrl } from '@tauri-apps/plugin-opener';
import { clearWebStorage } from '../../utils/webStorage';
import { settingsStore } from "../../settings";
import { log } from "../../utils/log";
import { alignModelSize, type AlignStatus } from "../AlignSettings";
import { StorageUsageCard } from "./StorageUsageCard";
import { RELEASES_URL, UpdatesCard } from "./UpdatesCard";

/** What `get_gpu_report` returns: this build's GPU flavor and the best one for this machine. */
interface GpuReport {
    primary: { name: string; vendor: string } | null;
    build_flavor: string;
    build_label: string;
    recommended_flavor: string;
    recommended_label: string;
    better_build_available: boolean;
}

/** Badge style from a framework description such as "llama.cpp · Metal GPU". */
function badgeFor(framework: string): string {
    const f = framework.toLowerCase();
    if (f.includes('coreml') || f.includes('neural engine')) return 'about-badge--ane';
    if (f.includes('cuda')) return 'about-badge--cuda';
    if (f.includes('cpu')) return 'about-badge--cpu';
    return 'about-badge--gpu';
}

/** The part after " · ", e.g. "Metal GPU". */
function backendOf(framework: string): string {
    return framework.split(' · ').slice(1).join(' · ') || framework;
}

export interface HardwareDiagnostics {
    platform: string;
    platform_label: string;
    os_detail: string;
    arch: string;
    is_apple_silicon: boolean;
    cpu_name: string;
    cpu_cores: number;
    ram_total_gb: number;
    ram_used_gb: number;
    gpu_name: string;
    gpu_cores: number | null;
    metal_version: string | null;
    vram_gb: number | null;
    neural_accelerator: string;
    ane_available: boolean;
    cuda_available: boolean;
    directml_available: boolean;
    vulkan_available: boolean;
    sim_dsp: string;
    audio_driver: string;
    whisper_framework: string;
    whisper_coreml_models: string[];
    granite_framework: string;
    grammar_framework: string;
    active_engine: string;
    active_model_id: string | null;
    active_backend: string;
}

interface AboutTabProps {
    /** Opens first-run setup again over the app; absent while it can't (recording). */
    onRunSetup?: () => void;
    /** Why setup can't be opened right now. */
    runSetupBlockedReason?: string;
}

export function AboutTab({ onRunSetup, runSetupBlockedReason }: AboutTabProps = {}) {
    const [platform, setPlatform] = useState('');
    const [version, setVersion] = useState('');
    const [hw, setHw] = useState<HardwareDiagnostics | null>(null);
    const [hwLoading, setHwLoading] = useState(true);
    const [gpu, setGpu] = useState<GpuReport | null>(null);
    const [confirmReset, setConfirmReset] = useState(false);
    const [resetting, setResetting] = useState(false);
    const [resetError, setResetError] = useState('');
    const [tickSize, setTickSize] = useState('');

    useEffect(() => {
        invoke<string>('get_platform').then(setPlatform).catch(() => setPlatform('unknown'));
        getVersion().then(setVersion).catch(() => setVersion('0.1.0'));

        invoke<GpuReport>('get_gpu_report').then(setGpu).catch(() => setGpu(null));
        invoke<AlignStatus>('get_align_status').then(s => setTickSize(s?.supported ? alignModelSize(s) : '')).catch(() => {});

        setHwLoading(true);
        invoke<HardwareDiagnostics>('get_hardware_diagnostics')
            .then((data) => {
                setHw(data);
                setHwLoading(false);
            })
            .catch((err) => {
                log.warn('get_hardware_diagnostics failed:', err);
                setHwLoading(false);
            });
    }, []);

    const platformLabel: Record<string, string> = {
        windows: 'Windows',
        macos: 'macOS',
        linux: 'Linux',
        unknown: 'Unknown',
    };

    const storageFolders: { label: string; folder: string; pathByPlatform: Record<string, string> }[] = [
        {
            label: 'Dictation audio',
            folder: 'recordings',
            pathByPlatform: {
                windows: '%LOCALAPPDATA%\\Taurscribe\\temp\\',
                macos: '~/Library/Application Support/Taurscribe/temp/',
                linux: '~/.local/share/Taurscribe/temp/',
            },
        },
        {
            label: 'Settings & history',
            folder: 'settings',
            pathByPlatform: {
                windows: '%LOCALAPPDATA%\\Taurscribe\\',
                macos: '~/Library/Application Support/Taurscribe/',
                linux: '~/.local/share/Taurscribe/',
            },
        },
        {
            // What the app printed, for reporting a problem. Never what was said.
            label: 'Logs',
            folder: 'logs',
            pathByPlatform: {
                windows: '%LOCALAPPDATA%\\Taurscribe\\logs\\',
                macos: '~/Library/Application Support/Taurscribe/logs/',
                linux: '~/.local/share/Taurscribe/logs/',
            },
        },
    ];

    const openFolder = (folder: string) => {
        invoke('open_app_folder', { folder }).catch(err => log.warn('open_app_folder failed:', err));
    };

    const handleFactoryReset = async () => {
        if (resetting) return;
        if (!confirmReset) {
            setConfirmReset(true);
            setResetError('');
            return;
        }
        try {
            setResetting(true);
            setResetError('');
            const restarted = await invoke<boolean>('factory_reset_app_data');
            if (!restarted) {
                // A release build clears this on the launch after the reset.
                clearWebStorage();
                const store = await settingsStore();
                await store.clear();
                await store.save();
                await store.close();
                window.location.reload();
                return;
            }

            window.setTimeout(() => {
                setResetting(false);
                setConfirmReset(false);
                setResetError('Restart did not complete. Reopen Taurscribe manually; the pending reset will retry on next launch.');
            }, 8000);
        } catch (err) {
            setResetting(false);
            setResetError(String(err));
        }
    };

    return (
        <div className="about-tab">
            <h3 className="settings-section-title">About</h3>

            <div className="setting-card">
                <div className="about-hero">
                    <span className="about-app-name">Taurscribe</span>
                    {version && <span className="about-version">v{version}</span>}
                </div>
                <p className="setting-card-desc">
                    Local speech-to-text. Recordings and transcripts stay on your machine.
                </p>
                <div className="about-row">
                    <span className="about-row-label">Publisher</span>
                    <span className="about-row-value">Abdullah Usmani</span>
                </div>
                <div className="about-row">
                    <span className="about-row-label">Platform</span>
                    <span className="about-row-value">{hw?.os_detail ?? platformLabel[platform] ?? platform} ({hw?.arch ?? 'unknown'})</span>
                </div>
                <div className="about-row">
                    <span className="about-row-label">Engine</span>
                    <span className="about-row-value">Tauri 2 · React · Rust</span>
                </div>
                <div className="about-row" data-testid="about-tick">
                    <span className="about-row-label">Own model</span>
                    <span className="about-row-value" title="Places each word on the recording for word-by-word playback. Built into the app; runs on this device.">Tick · word timing{tickSize ? ` · ${tickSize}` : ''}</span>
                </div>
            </div>

            <UpdatesCard />

            {/* Hardware & AI Acceleration Card */}
            <div className="setting-card" style={{ marginTop: '12px' }}>
                <div className="about-section-header">
                    <h4 className="setting-card-label-plain" style={{ margin: 0 }}>Hardware & AI Acceleration</h4>
                    {hw?.is_apple_silicon ? (
                        <span className="about-chip-badge about-chip-badge--apple" title="Apple Neural Engine & Metal active">
                            <span className="about-chip-dot" /> Apple Silicon ANE
                        </span>
                    ) : hw?.cuda_available ? (
                        <span className="about-chip-badge about-chip-badge--cuda" title="NVIDIA CUDA & Tensor Cores active">
                            <span className="about-chip-dot" /> NVIDIA CUDA
                        </span>
                    ) : hw?.vulkan_available ? (
                        <span className="about-chip-badge about-chip-badge--directml" title="Vulkan GPU acceleration active">
                            <span className="about-chip-dot" /> Vulkan
                        </span>
                    ) : hw?.whisper_framework?.includes('ROCm') ? (
                        <span className="about-chip-badge about-chip-badge--directml" title="AMD ROCm GPU acceleration active">
                            <span className="about-chip-dot" /> AMD ROCm
                        </span>
                    ) : hw?.directml_available ? (
                        <span className="about-chip-badge about-chip-badge--directml" title="Microsoft DirectML active">
                            <span className="about-chip-dot" /> DirectML
                        </span>
                    ) : (
                        <span className="about-chip-badge about-chip-badge--cpu" title="CPU Vector SIMD active">
                            <span className="about-chip-dot" /> CPU Accelerated
                        </span>
                    )}
                </div>

                {hwLoading ? (
                    <div className="about-hw-loading">Detecting hardware accelerators…</div>
                ) : hw ? (
                    <>
                        <div className="about-hw-group">
                            <div className="about-hw-group-title">System & Compute Topology</div>

                            <div className="about-row">
                                <span className="about-row-label">Processor</span>
                                <span className="about-row-value">{hw.cpu_name} · {hw.cpu_cores} Cores</span>
                            </div>

                            <div className="about-row">
                                <span className="about-row-label">Memory (RAM)</span>
                                <span className="about-row-value">
                                    {hw.ram_total_gb.toFixed(1)} GB Total
                                    {hw.ram_used_gb > 0 && <span className="about-subvalue"> ({hw.ram_used_gb.toFixed(1)} GB active)</span>}
                                </span>
                            </div>

                            <div className="about-row">
                                <span className="about-row-label">Graphics (GPU)</span>
                                <span className="about-row-value">
                                    {hw.gpu_name}
                                    {hw.gpu_cores ? ` · ${hw.gpu_cores} GPU Cores` : ''}
                                    {hw.metal_version ? ` · ${hw.metal_version}` : ''}
                                    {hw.vram_gb ? ` · ${hw.vram_gb.toFixed(1)} GB VRAM` : ''}
                                </span>
                            </div>

                            {gpu && (
                                <div className="about-row">
                                    <span className="about-row-label">GPU build</span>
                                    <span className="about-row-value">{gpu.build_label}</span>
                                </div>
                            )}

                            {gpu?.better_build_available && (
                                <div id="better-gpu-build" data-testid="better-gpu-build" className="about-row" role="note">
                                    <span className="about-row-label">Faster build</span>
                                    <span className="about-row-value about-row-value--highlight">
                                        {gpu.primary?.name ?? 'Your GPU'} runs faster with the {gpu.recommended_label} build.{' '}
                                        <button id="better-gpu-build-btn" data-testid="better-gpu-build-btn"
                                            type="button"
                                            className="about-open-btn"

                                            onClick={() => { openUrl(RELEASES_URL).catch(() => {}); }}
                                        >Download</button>
                                    </span>
                                </div>
                            )}

                            <div className="about-row">
                                <span className="about-row-label">Neural accelerator</span>
                                <span className="about-row-value about-row-value--highlight">
                                    {hw.neural_accelerator}
                                </span>
                            </div>

                            <div className="about-row">
                                <span className="about-row-label">DSP Vector SIMD</span>
                                <span className="about-row-value">{hw.sim_dsp}</span>
                            </div>

                            <div className="about-row">
                                <span className="about-row-label">Audio pipeline</span>
                                <span className="about-row-value">{hw.audio_driver}</span>
                            </div>
                        </div>

                        <div className="about-hw-group" style={{ marginTop: '16px' }}>
                            <div className="about-hw-group-title">Acceleration frameworks</div>

                            <div className="about-engine-row">
                                <div className="about-engine-header">
                                    <span className="about-engine-name">Whisper ASR</span>
                                    <span className={`about-badge ${badgeFor(hw.active_engine === 'whisper' ? hw.active_backend : hw.whisper_framework)}`}>
                                        {hw.active_engine === 'whisper' ? `Active: ${hw.active_backend}` : backendOf(hw.whisper_framework)}
                                    </span>
                                </div>
                                <div className="about-engine-desc">{hw.whisper_framework}</div>
                                {hw.whisper_coreml_models.length > 0 && (
                                    <div className="about-engine-extra">
                                        Neural Engine encoder: {hw.whisper_coreml_models.join(', ')} (up to 85× real time)
                                    </div>
                                )}
                            </div>

                            <div className="about-engine-row">
                                <div className="about-engine-header">
                                    <span className="about-engine-name">Granite Speech 5</span>
                                    <span className={`about-badge ${badgeFor(hw.granite_framework)}`}>
                                        {hw.active_engine === 'granite' ? `Active: ${hw.active_backend}` : backendOf(hw.granite_framework)}
                                    </span>
                                </div>
                                <div className="about-engine-desc">{hw.granite_framework}</div>
                            </div>

                            <div className="about-engine-row">
                                <div className="about-engine-header">
                                    <span className="about-engine-name">Grammar LLM (FlowScribe)</span>
                                    <span className={`about-badge ${badgeFor(hw.grammar_framework)}`}>
                                        {backendOf(hw.grammar_framework)}
                                    </span>
                                </div>
                                <div className="about-engine-desc">{hw.grammar_framework}</div>
                            </div>
                        </div>
                    </>
                ) : (
                    <div className="about-hw-error">Hardware diagnostics unavailable</div>
                )}
            </div>

            <StorageUsageCard />

            <div className="setting-card" style={{ marginTop: '12px' }}>
                <h4 className="setting-card-label-plain">Storage locations</h4>
                {storageFolders.map(({ label, folder, pathByPlatform }) => (
                    <div className="about-row about-row--folder" key={folder}>
                        <span className="about-row-label">{label}</span>
                        <code className="about-path">{pathByPlatform[platform] ?? pathByPlatform['windows']}</code>
                        <button
                            type="button"
                            id={`open-folder-${folder}-btn`}
                            data-testid={`open-folder-${folder}-btn`}
                            className="about-open-btn"
                            onClick={() => openFolder(folder)}
                            aria-label={`Open ${label} storage folder`}
                            title={`Open ${label} folder`}
                        >
                            Open
                        </button>
                    </div>
                ))}
            </div>

            <div className="setting-card" style={{ marginTop: '12px' }}>
                <h4 className="setting-card-label-plain">Setup</h4>
                <p className="setting-card-desc">Go through first-run setup again to pick a model, set the hotkey, FlowScribe and meeting options. Your history, models and other settings are kept.</p>
                <div className="about-reset-actions">
                    <button
                        type="button"
                        id="run-setup-btn"
                        data-testid="run-setup-btn"
                        className="about-open-btn"
                        onClick={onRunSetup}
                        disabled={!onRunSetup || !!runSetupBlockedReason}
                        title={runSetupBlockedReason}
                    >
                        Run setup again
                    </button>
                    {runSetupBlockedReason && <span className="setting-card-desc" data-testid="run-setup-blocked">{runSetupBlockedReason}</span>}
                </div>
            </div>

            <div className="setting-card" style={{ marginTop: '12px' }}>
                <h4 className="setting-card-label-plain">Factory reset</h4>
                <p className="setting-card-desc">Deletes settings, all history, speaker banks and app-managed recordings/models, including those in custom Storage folders, then restarts into setup. Original imported files and unrelated files are kept.</p>
                <div className="about-reset-actions">
                    <button
                        type="button"
                        id={confirmReset ? "factory-reset-confirm-btn" : "factory-reset-btn"}
                        data-testid={confirmReset ? "factory-reset-confirm-btn" : "factory-reset-btn"}
                        className={`ghost-btn ghost-btn--danger ${resetting ? 'ghost-btn--disabled' : ''}`}
                        onClick={handleFactoryReset}
                        disabled={resetting}
                        aria-label={confirmReset ? "Confirm factory reset of all application data" : "Factory reset application data"}
                    >
                        {resetting ? 'Resetting…' : confirmReset ? 'Confirm Factory Reset' : 'Factory Reset'}
                    </button>
                    {confirmReset && !resetting && (
                        <button
                            type="button"
                            id="factory-reset-cancel-btn"
                            data-testid="factory-reset-cancel-btn"
                            className="ghost-btn"
                            onClick={() => {
                                setConfirmReset(false);
                                setResetError('');
                            }}
                            aria-label="Cancel factory reset"
                        >
                            Cancel
                        </button>
                    )}
                </div>
                {confirmReset && !resetting && (
                    <p className="setting-card-error" style={{ marginTop: '10px' }}>
                        This action is permanent.
                    </p>
                )}
                {resetError && (
                    <p className="setting-card-error" style={{ marginTop: '10px' }}>
                        Reset failed: {resetError}
                    </p>
                )}
            </div>
        </div>
    );
}
