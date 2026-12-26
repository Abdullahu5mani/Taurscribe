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

/**
 * How much faster than speech a chip must be to write live meeting text: it
 * transcribes two people's audio, and each stretch more than once.
 */
export const LIVE_MIN_REALTIME = 8;

/**
 * Where live meeting text should run, from the speed test: the fastest chip
 * dictation doesn't use, if it keeps up and has room for its own copy of the
 * model. Files and final transcripts always stay with dictation: nobody is
 * waiting to dictate for most of their run, so the fastest chip finishes first.
 */
export function suggestLiveDevice(speeds: SpeedReport, chips: ComputeDevice[], dictation: string, modelMb: number | null): DeviceSpeed | null {
    const main = chips.find((d) => d.id === dictation)?.name ?? speeds.results.find((r) => r.device_id === dictation)?.name;
    const fits = (d: ComputeDevice) => d.kind === "gpu" || modelMb === null || speeds.free_ram_mb == null || modelMb <= speeds.free_ram_mb;
    const candidates = speeds.results.filter((r) => {
        const chip = chips.find((d) => d.id === r.device_id);
        return chip && chip.name !== main && fits(chip) && r.transcribe_s > 0 && speeds.clip_seconds / r.transcribe_s >= LIVE_MIN_REALTIME;
    });
    return fastest(candidates);
}

/** A catalog size ("503 MB", "2.2 GB") in MB; null when it isn't one. */
export function sizeInMb(size: string | undefined): number | null {
    const m = /^~?([\d.]+)\s*(MB|GB)$/i.exec(size?.trim() ?? "");
    return m ? parseFloat(m[1]) * (m[2].toUpperCase() === "GB" ? 1024 : 1) : null;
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
    return gpus.some((g) => g.id === computeDevice) ? computeDevice : gpus[0].id;
}

/** "RTX 5070 · CUDA", or "CPU". */
export function deviceLabel(d: Pick<ComputeDevice, "name" | "backend" | "kind">): string {
    if (d.kind === "cpu") return "CPU";
    const name = d.name.replace(/^(NVIDIA|AMD|Intel\(R\)|Intel)\s+/i, "").replace(/\((TM|R)\)/g, "").replace(/\s+/g, " ").trim();
    return `${name} · ${d.backend}`;
}

/** The fastest result, by real-time factor; null when none succeeded. */
export function fastest(results: DeviceSpeed[]): DeviceSpeed | null {
    return results.filter((r) => !r.error && r.realtime > 0).reduce<DeviceSpeed | null>((best, r) => (!best || r.realtime > best.realtime ? r : best), null);
}
