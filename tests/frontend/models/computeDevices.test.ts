import { expect, mock, test } from "bun:test";

const realCore = await import("@tauri-apps/api/core");
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async () => null }));
const { deviceChoices, deviceLabel, fastest, selectedDeviceId, sizeInMb, suggestLiveDevice } = await import("../../../src/models/computeDevices");
type Report = Parameters<typeof deviceChoices>[0];

const dev = (id: string, kind: "gpu" | "igpu" | "cpu" | "npu", usable = true) => ({
    id, name: id.split(":")[1] ?? "CPU", backend: id.split(":")[0].toUpperCase(), kind, memory_gb: null, usable, note: null,
});
const report = (...devices: ReturnType<typeof dev>[]): Report => ({ build_flavor: "nvidia", preferred_device: "auto", compute_devices: devices });

test("one GPU keeps the plain GPU / CPU switch", () => {
    const c = deviceChoices(report(dev("cuda:RTX 5070", "gpu"), dev("cpu", "cpu")));
    expect(c.showPicker).toBe(false);
    expect(c.gpus.map((g) => g.id)).toEqual(["cuda:RTX 5070"]);
});

test("CUDA and Vulkan, or a card and an iGPU, get the picker", () => {
    const c = deviceChoices(report(dev("cuda:RTX 5070", "gpu"), dev("vulkan:RTX 5070", "gpu"), dev("vulkan:Radeon 780M", "igpu"), dev("cpu", "cpu"), dev("npu:NPU Compute Accelerator Device", "npu", false)));
    expect(c.showPicker).toBe(true);
    expect(c.gpus).toHaveLength(3);
    expect(c.npus).toHaveLength(1);
});

test("no report means no GPUs and no picker", () => {
    expect(deviceChoices(null)).toEqual({ gpus: [], npus: [], showPicker: false });
});

test("the selection falls back to the first GPU, and CPU wins when chosen", () => {
    const gpus = deviceChoices(report(dev("cuda:A", "gpu"), dev("vulkan:B", "igpu"))).gpus;
    expect(selectedDeviceId("gpu", "auto", gpus)).toBe("cuda:A");
    expect(selectedDeviceId("gpu", "vulkan:B", gpus)).toBe("vulkan:B");
    expect(selectedDeviceId("gpu", "vulkan:unplugged", gpus)).toBe("cuda:A");
    expect(selectedDeviceId("cpu", "vulkan:B", gpus)).toBe("cpu");
    expect(selectedDeviceId("gpu", "auto", [])).toBe("cpu");
});

test("labels drop vendor prefixes and trademarks", () => {
    expect(deviceLabel({ name: "NVIDIA GeForce RTX 5070", backend: "CUDA", kind: "gpu" })).toBe("GeForce RTX 5070 · CUDA");
    expect(deviceLabel({ name: "AMD Radeon(TM) Graphics", backend: "Vulkan", kind: "igpu" })).toBe("Radeon Graphics · Vulkan");
    expect(deviceLabel({ name: "CPU", backend: "CPU", kind: "cpu" })).toBe("CPU");
});

test("fastest ignores failures", () => {
    const r = (device_id: string, realtime: number, error: string | null = null) => ({ device_id, name: "", backend: "", load_s: 1, transcribe_s: 1, realtime, error });
    expect(fastest([r("a", 20), r("b", 90, "out of memory"), r("c", 35)])?.device_id).toBe("c");
    expect(fastest([r("a", 0, "x")])).toBeNull();
});

/** An 11 s clip, and how many times faster than speech each chip ran it. */
const speedTest = (free_ram_mb: number, ...speeds: [id: string, realtime: number][]) => ({
    engine: "cohere", model: "m", clip_seconds: 11, rounds: 3, include_flowscribe: false, restore_error: null, free_ram_mb,
    results: speeds.map(([id, realtime]) => ({ ...dev(id, "gpu"), device_id: id, load_s: 1, transcribe_s: realtime ? 11 / realtime : 0, unloaded_total_s: 0, loaded_total_s: 0, flowscribe_load_s: 0, flowscribe_s: 0, flowscribe_device_id: null, realtime, error: realtime ? null : "failed" })),
}) as Parameters<typeof suggestLiveDevice>[0];
const RTX = dev("cuda:RTX", "gpu"), RADEON = dev("vulkan:780M", "igpu"), CPU = dev("cpu", "cpu");

test("live meeting text is suggested on the fastest chip dictation doesn't use", () => {
    const speeds = speedTest(16_000, ["cuda:RTX", 90], ["vulkan:RTX", 70], ["vulkan:780M", 12], ["cpu", 9]);
    const suggest = (dictation: string, chips = [RTX, RADEON, CPU]) => suggestLiveDevice(speeds, chips, dictation, 503)?.device_id;
    expect(suggest("cuda:RTX")).toBe("vulkan:780M");
    // The same card through another driver is not another chip.
    expect(suggest("vulkan:RTX")).toBe("vulkan:780M");
    expect(suggest("vulkan:780M")).toBe("cuda:RTX");
    expect(suggest("cuda:RTX", [RTX, CPU])).toBe("cpu");
});

test("nothing is suggested when the other chips are too slow, failed, or RAM is short", () => {
    const suggest = (free: number, igpu: number, cpu: number, modelMb = 2_243) =>
        suggestLiveDevice(speedTest(free, ["cuda:RTX", 60], ["vulkan:780M", igpu], ["cpu", cpu]), [RTX, RADEON, CPU], "cuda:RTX", modelMb)?.device_id ?? null;
    expect(suggest(16_000, 5, 2)).toBeNull();
    expect(suggest(16_000, 0, 0)).toBeNull();
    expect(suggest(1_500, 12, 9)).toBeNull();
    expect(suggest(1_500, 12, 9, 503)).toBe("vulkan:780M");
});

test("a second card needs its own memory, not RAM", () => {
    const second = dev("cuda:Old card", "gpu");
    expect(suggestLiveDevice(speedTest(500, ["cuda:RTX", 90], ["cuda:Old card", 30]), [RTX, second, CPU], "cuda:RTX", 2_243)?.device_id).toBe("cuda:Old card");
});

test("catalog sizes are read in MB", () => {
    expect(sizeInMb("503 MB")).toBe(503);
    expect(sizeInMb("2.5 GB")).toBe(2560);
    expect(sizeInMb(undefined)).toBeNull();
});
