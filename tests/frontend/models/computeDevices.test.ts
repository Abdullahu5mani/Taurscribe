import { expect, mock, test } from "bun:test";

const realCore = await import("@tauri-apps/api/core");
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async () => null }));
const { deviceChoices, deviceLabel, chipName, fastest, presentDevice, recommendChips, selectedDeviceId } = await import("../../../src/models/computeDevices");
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

test("a card chosen under CUDA is still that card in a Vulkan build", () => {
    const now = [dev("vulkan:780M", "igpu"), dev("vulkan:RTX", "gpu"), dev("cpu", "cpu")];
    expect(selectedDeviceId("gpu", "cuda:RTX", now)).toBe("vulkan:RTX");
    expect(presentDevice("cuda:RTX", now)).toBe("vulkan:RTX");
    expect(presentDevice("cpu", now)).toBe("cpu");
    expect(presentDevice("same", now)).toBeUndefined();
    expect(presentDevice("cuda:unplugged", now)).toBeUndefined();
    expect(presentDevice(undefined, now)).toBeUndefined();
});

test("a chip's short name leaves out its driver and maker", () => {
    expect(chipName({ name: "NVIDIA GeForce RTX 4070 Laptop GPU", backend: "Vulkan", kind: "gpu" })).toBe("RTX 4070");
    expect(chipName({ name: "AMD Radeon 780M Graphics", backend: "Vulkan", kind: "igpu" })).toBe("Radeon 780M");
    expect(chipName({ name: "CPU", backend: "CPU", kind: "cpu" })).toBe("CPU");
});

type Results = Parameters<typeof recommendChips>[0];
/** [live, files, dictation wait, live behind, file speed], dictation on the card. */
const rehearsal = (rows: [string, string, number, number, number][], finals: [string, number, number][]): Results => ({
    model: "m", chips: [], final_audio_s: 66,
    arrangements: rows.map(([live, files, dictation_wait_s, live_behind_s, file_realtime]) => ({
        dictation: "card", live, files, dictation_wait_s, worst_dictation_wait_s: dictation_wait_s, live_behind_s, worst_live_behind_s: live_behind_s, file_realtime,
    })),
    finals: finals.map(([device_id, seconds, dictation_wait_s]) => ({ device_id, seconds, dictation_wait_s })),
});

test("a file goes to the chip that lets it run during the meeting", () => {
    const r = recommendChips(rehearsal([
        ["card", "card", 0.13, 0.12, 0], ["card", "igpu", 0.12, 0.11, 70], ["card", "cpu", 0.12, 0.12, 20], ["igpu", "igpu", 0.1, 0.3, 60],
    ], [["card", 0.6, 0.15], ["igpu", 0.9, 0.1]]))!;
    expect([r.best.live, r.best.files]).toEqual(["card", "igpu"]);
    expect(r.together?.file_realtime).toBe(0);
});

test("a chip that makes you wait for your own words loses, however fast its files", () => {
    const r = recommendChips(rehearsal([["card", "igpu", 1.5, 0.1, 100], ["card", "cpu", 0.2, 0.1, 15]], [["card", 1, 0]]))!;
    expect(r.best.files).toBe("cpu");
});

test("live text that can't keep up is never recommended", () => {
    const r = recommendChips(rehearsal([["cpu", "igpu", 0.05, 7, 90], ["card", "card", 1, 1, 0]], [["card", 1, 0]]))!;
    expect(r.best.live).toBe("card");
});

test("another chip isn't used for next to nothing", () => {
    const r = recommendChips(rehearsal([["igpu", "cpu", 0.1, 0.1, 40], ["card", "cpu", 0.11, 0.11, 40]], [["card", 1, 0.1], ["igpu", 0.98, 0.1]]))!;
    expect(r.best.live).toBe("card");
    expect(r.final).toBe("card");
});

test("final transcripts leave dictation's chip when that is clearly quicker for you", () => {
    const r = recommendChips(rehearsal([["card", "card", 0.1, 0.1, 0]], [["card", 4, 1], ["igpu", 4.2, 0.1]]))!;
    expect(r.final).toBe("igpu");
    expect(recommendChips(rehearsal([], []))).toBeNull();
});
