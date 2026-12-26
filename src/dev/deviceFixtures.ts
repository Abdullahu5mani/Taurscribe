import type { Arrangement, Rehearsal } from "../models/computeDevices";

// Devices and test results of a PC with an NVIDIA card, AMD built-in graphics
// and an NPU, for the dev previews. The numbers are close to our 4070 laptop's.
const CARD = "vulkan:NVIDIA GeForce RTX 5070", BUILT_IN = "vulkan:AMD Radeon(TM) 780M Graphics";

export const DEMO_DEVICES = [
    { id: CARD, name: "NVIDIA GeForce RTX 5070", backend: "Vulkan", kind: "gpu", memory_gb: 12, usable: true, note: null },
    { id: BUILT_IN, name: "AMD Radeon(TM) 780M Graphics", backend: "Vulkan", kind: "igpu", memory_gb: 2, usable: true, note: null },
    { id: "cpu", name: "CPU", backend: "CPU", kind: "cpu", memory_gb: null, usable: true, note: null },
    { id: "npu:NPU Compute Accelerator Device", name: "NPU Compute Accelerator Device", backend: "NPU", kind: "npu", memory_gb: null, usable: false, note: "ggml has no backend for this NPU yet" },
];

export const DEMO_SPEEDS = { engine: "cohere", model: "cohere-transcribe-2.0-nano", clip_seconds: 11, rounds: 3, include_flowscribe: false, restore_error: null, free_ram_mb: 9_000, results: [
    { device_id: CARD, name: "NVIDIA GeForce RTX 5070", backend: "Vulkan", load_s: 0.9, transcribe_s: 0.08, error: null, after_idle_s: 0.31, kept_ready_s: 0.09 },
    { device_id: BUILT_IN, name: "AMD Radeon(TM) 780M Graphics", backend: "Vulkan", load_s: 1.1, transcribe_s: 0.14, error: null, after_idle_s: 0.2, kept_ready_s: 0.15 },
    { device_id: "cpu", name: "CPU", backend: "CPU", load_s: 0.3, transcribe_s: 0.39, error: null },
].map(r => ({ ...r, unloaded_total_s: r.load_s + r.transcribe_s, loaded_total_s: r.transcribe_s, flowscribe_load_s: 0, flowscribe_s: 0, flowscribe_device_id: null, realtime: 11 / r.transcribe_s })) };

const tried = (live: string, files: string, wait: number, behind: number, file: number): Arrangement => ({
    dictation: CARD, live, files, dictation_wait_s: wait, worst_dictation_wait_s: wait * 1.6, live_behind_s: behind, worst_live_behind_s: behind * 1.5, file_realtime: file,
});

export const DEMO_REHEARSAL: Rehearsal = {
    model: "cohere-transcribe-2.0-nano",
    chips: DEMO_SPEEDS.results.map((r) => ({ device_id: r.device_id, name: r.name, realtime: r.realtime, load_s: r.load_s, error: null })),
    arrangements: [
        tried(CARD, CARD, 0.13, 0.12, 0), tried(CARD, BUILT_IN, 0.12, 0.11, 71), tried(CARD, "cpu", 0.12, 0.12, 24),
        tried(BUILT_IN, CARD, 0.1, 0.09, 0), tried(BUILT_IN, BUILT_IN, 0.09, 0.24, 62), tried(BUILT_IN, "cpu", 0.1, 0.1, 23),
        tried("cpu", CARD, 0.1, 0.25, 0), tried("cpu", BUILT_IN, 0.1, 0.27, 68), tried("cpu", "cpu", 0.09, 0.62, 17),
    ],
    finals: [
        { device_id: CARD, seconds: 0.6, dictation_wait_s: 0.18 }, { device_id: BUILT_IN, seconds: 0.9, dictation_wait_s: 0.09 }, { device_id: "cpu", seconds: 2.5, dictation_wait_s: 0.09 },
    ],
    final_audio_s: 66,
};

/** Runs the demo rehearsal: each arrangement shows on the board for a moment. */
export async function demoRehearsal(emit: (event: string, payload: unknown) => void, stopped: () => boolean) {
    const steps = [
        ...DEMO_REHEARSAL.chips.map((c) => ({ stage: "alone", dictation: c.device_id, live: "", files: "" })),
        ...DEMO_REHEARSAL.arrangements.map((a) => ({ stage: "together", dictation: a.dictation, live: a.live, files: a.files })),
        ...DEMO_REHEARSAL.finals.map((f) => ({ stage: "final", dictation: CARD, live: f.device_id, files: "" })),
    ];
    for (const [i, step] of steps.entries()) {
        if (stopped()) throw new Error("cancelled");
        emit("chip-rehearsal-progress", { ...step, step: i + 1, steps: steps.length });
        await new Promise((r) => setTimeout(r, 900));
    }
    return { ok: true, data: DEMO_REHEARSAL };
}
