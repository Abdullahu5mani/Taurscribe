import { invoke } from "@tauri-apps/api/core";

/** A device the speech engines can run on (see gpu.rs `ComputeDevice`). */
export interface ComputeDevice {
    /** "cpu", or "<backend>:<name>" e.g. "vulkan:AMD Radeon(TM) Graphics". */
    id: string;
    name: string;
    /** "CUDA", "Vulkan", "Metal", "ROCm", "CPU" or "NPU". */
    backend: string;
    kind: "gpu" | "igpu" | "cpu" | "npu";
    memory_gb: number | null;
    usable: boolean;
    note: string | null;
}

export interface DeviceReport {
    build_flavor: string;
    compute_devices: ComputeDevice[];
    preferred_device: string;
}

/** One device's result from `benchmark_compute_devices`. */
export interface DeviceSpeed {
    device_id: string;
    name: string;
    backend: string;
    load_s: number;
    transcribe_s: number;
    unloaded_total_s: number;
    loaded_total_s: number;
    flowscribe_load_s: number;
    flowscribe_s: number;
    flowscribe_device_id: string | null;
    /** Seconds of audio per second of compute. */
    realtime: number;
    /** Average transcription after the GPU idled, as while someone talks (0 or absent: not measured). */
    after_idle_s?: number;
    /** Average transcription with "Keep GPU ready while recording" on (0 or absent: not measured). */
    kept_ready_s?: number;
    error: string | null;
}

/** settings.json key read by the backend at each recording start (see gpu_ready.rs). */
export const KEEP_GPU_READY_KEY = "keep_gpu_ready";

/**
 * Work that can run on another device than dictation, at the same time, and
 * its settings.json key (read by the backend at each job, see lanes.rs).
 */
export const JOB_DEVICES = [
    { key: "live_meeting_device", label: "Live meeting text" },
    { key: "final_meeting_device", label: "Final meeting transcript" },
    { key: "files_device", label: "Files" },
] as const;
export type JobDeviceKey = (typeof JOB_DEVICES)[number]["key"];

export interface SpeedReport {
    engine: string;
    model: string;
    clip_seconds: number;
    results: DeviceSpeed[];
    rounds: number;
    include_flowscribe: boolean;
    /** RAM a second model could use while dictation's is loaded (null: unknown). */
    free_ram_mb?: number | null;
    restore_error: string | null;
}

/** A chip the rehearsal tried (see rehearsal.rs). */
export interface RehearsalChip {
    device_id: string;
    name: string;
    /** Seconds of speech per second, working alone. */
    realtime: number;
    load_s: number;
    error: string | null;
}

/** One way of sharing the work, and how it did. */
export interface Arrangement {
    dictation: string;
    live: string;
    files: string;
    dictation_wait_s: number;
    worst_dictation_wait_s: number;
    live_behind_s: number;
    worst_live_behind_s: number;
    /** 0: the file waited for the meeting to end. */
    file_realtime: number;
}

/** What `rehearse_chips` returns. */
export interface Rehearsal {
    model: string;
    chips: RehearsalChip[];
    arrangements: Arrangement[];
    finals: { device_id: string; seconds: number; dictation_wait_s: number }[];
    final_audio_s: number;
    restore_error?: string | null;
}

export interface RehearsalStep {
    step: number;
    steps: number;
    stage: "alone" | "together" | "final";
    dictation: string;
    live: string;
    files: string;
}

/** settings.json key: the last rehearsal's results, so they are still there next time. */
export const REHEARSAL_KEY = "chip_rehearsal";

/** Live text further behind than this at its worst is no longer live. */
const TOO_FAR_BEHIND_S = 6;

/**
 * What an arrangement costs you, in seconds of annoyance. Your own dictation
 * counts most, then live text falling behind, then a slow or waiting file.
 * Each extra chip costs a little: another copy of the model, more power.
 */
export function arrangementCost(a: Arrangement): number {
    const file = a.file_realtime > 0 ? Math.min(2, 20 / a.file_realtime) : 2;
    const chips = new Set([a.dictation, a.live, a.files]).size;
    const late = a.worst_live_behind_s > TOO_FAR_BEHIND_S ? 100 : 0;
    return a.dictation_wait_s * 3 + a.live_behind_s + file + (chips - 1) * 0.1 + late;
}

export interface ChipRecommendation {
    best: Arrangement;
    /** Everything on dictation's chip, to compare with. */
    together: Arrangement | undefined;
    final: string;
}

/** The arrangement that did best in the rehearsal, and where final transcripts finish soonest. */
export function recommendChips(r: Rehearsal): ChipRecommendation | null {
    const best = r.arrangements.reduce<Arrangement | null>((b, a) => (!b || arrangementCost(a) < arrangementCost(b) ? a : b), null);
    if (!best) return null;
    const cost = (f: Rehearsal["finals"][number]) => f.seconds + f.dictation_wait_s * 3;
    const own = r.finals.find((f) => f.device_id === best.dictation);
    // Dictation's chip already has the model: another must be clearly quicker.
    const final = r.finals.reduce((b, f) => (!b || cost(f) < cost(b) * 0.9 ? f : b), own);
    return {
        best,
        together: r.arrangements.find((a) => a.live === a.dictation && a.files === a.dictation),
        final: final?.device_id ?? best.dictation,
    };
}

export const COMPUTE_DEVICE_CHANGED_EVENT = "taurscribe:compute-device-changed";

let cached: Promise<DeviceReport | null> | null = null;

/** The device list, fetched once (detection shells out on Windows). */
export function loadDeviceReport(): Promise<DeviceReport | null> {
    cached ??= invoke<DeviceReport>("get_gpu_report").catch(() => {
        cached = null;
        return null;
    });
    return cached;
}

export interface DeviceChoices {
    /** Usable GPUs, ggml's first (the automatic pick) first. */
    gpus: ComputeDevice[];
    /** NPUs, listed so the user sees why they aren't offered. */
    npus: ComputeDevice[];
    /** More than one GPU: offer the full picker instead of GPU / CPU. */
    showPicker: boolean;
}

export function deviceChoices(report: DeviceReport | null): DeviceChoices {
    const devices = report?.compute_devices ?? [];
    const gpus = devices.filter((d) => d.usable && (d.kind === "gpu" || d.kind === "igpu"));
    return { gpus, npus: devices.filter((d) => d.kind === "npu"), showPicker: gpus.length > 1 };
}

/** The device id the UI shows as selected. "auto" means ggml's first GPU. */
export function selectedDeviceId(asrBackend: "gpu" | "cpu", computeDevice: string, gpus: ComputeDevice[]): string {
    if (asrBackend === "cpu" || gpus.length === 0) return "cpu";
    return presentDevice(computeDevice, gpus) ?? gpus[0].id;
}

/** The device with this id, or the same card through another driver (CUDA in older versions, Vulkan now). */
export function presentDevice(id: string | undefined, devices: ComputeDevice[]): string | undefined {
    if (!id) return undefined;
    const card = id.slice(id.indexOf(":") + 1);
    return (devices.find((d) => d.id === id) ?? devices.find((d) => id.includes(":") && d.name === card))?.id;
}

/** "RTX 5070 · CUDA", or "CPU". */
export function deviceLabel(d: Pick<ComputeDevice, "name" | "backend" | "kind">): string {
    if (d.kind === "cpu") return "CPU";
    const name = d.name.replace(/^(NVIDIA|AMD|Intel\(R\)|Intel)\s+/i, "").replace(/\((TM|R)\)/g, "").replace(/\s+/g, " ").trim();
    return `${name} · ${d.backend}`;
}

/** "RTX 5070", or "CPU": the chip alone, without its driver. */
export function chipName(d: Pick<ComputeDevice, "name" | "backend" | "kind">): string {
    return deviceLabel(d).split(" · ")[0].replace(/^GeForce\s+/i, "").replace(/\s+(Laptop GPU|Graphics)$/i, "");
}

/** The fastest result, by real-time factor; null when none succeeded. */
export function fastest(results: DeviceSpeed[]): DeviceSpeed | null {
    return results.filter((r) => !r.error && r.realtime > 0).reduce<DeviceSpeed | null>((best, r) => (!best || r.realtime > best.realtime ? r : best), null);
}
