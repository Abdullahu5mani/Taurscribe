import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  computeModelRecommendation,
  hardwareVerdict,
  ONBOARDING_USE_CASES,
  cohere2bFitsMachine,
  whisperModelIdFor,
  type GpuReport,
  type SystemInfo,
} from "../../../src/models/modelRecommendations";

const root = join(import.meta.dir, "..", "..", "..");
const registry = readFileSync(join(root, "src-tauri/src/speech/commands/model_registry.rs"), "utf8");
const registryIds = new Set([...registry.matchAll(/^\s*"([a-z0-9._-]+)" => Some\(/gm)].map((m) => m[1]));

function sys(ram: number, extra: Partial<SystemInfo> = {}): SystemInfo {
  return {
    cpu_name: "CPU",
    cpu_cores: 8,
    ram_total_gb: ram,
    gpu_name: "Unknown",
    cuda_available: false,
    vram_gb: null,
    backend_hint: "CPU",
    ...extra,
  };
}

const machines: Array<[string, SystemInfo | null, boolean]> = [
  ["unknown", null, false],
  ["4 GB laptop", sys(4), false],
  ["8 GB CPU", sys(8), false],
  ["16 GB CPU", sys(16), false],
  ["32 GB CUDA", sys(32, { gpu_name: "RTX 4090", cuda_available: true, vram_gb: 24, backend_hint: "CUDA" }), false],
  ["8 GB Apple Silicon", sys(8, { backend_hint: "Metal" }), true],
  ["24 GB Apple Silicon", sys(24, { backend_hint: "Metal" }), true],
];

test("the registry parse found the model ids", () => {
  expect(registryIds.has("whisper-base-en")).toBe(true);
  expect(registryIds.size).toBeGreaterThan(20);
});

describe("computeModelRecommendation", () => {
  for (const [name, info, apple] of machines) {
    for (const { id: useCase } of ONBOARDING_USE_CASES) {
      test(`${useCase} on ${name} recommends downloadable models`, () => {
        const rec = computeModelRecommendation({ sysInfo: info, isAppleSilicon: apple, useCase });
        expect(rec.useCase).toBe(useCase);
        expect(registryIds.has(rec.primaryModelId)).toBe(true);
        if (rec.backupModelId !== null) {
          expect(registryIds.has(rec.backupModelId)).toBe(true);
          expect(rec.backupEngine).not.toBeNull();
        }
        // Whisper is always this machine's one build, whatever the use.
        if (rec.primaryEngine === "whisper") expect(rec.primaryModelId).toBe(whisperModelIdFor(apple));
        // No advice names a model size that is no longer offered.
        expect([rec.summary, rec.hardwareLine, ...rec.primaryReasoning].join(" ")).not.toMatch(/small Whisper|smaller model|this tier/i);
        // Apple Silicon uses full-precision weights (CoreML encoder); others use quantized ones.
        const ids = [rec.primaryModelId, rec.backupModelId].filter((id): id is string => !!id && id.startsWith("whisper"));
        for (const id of ids) expect(/-q\d/.test(id)).toBe(!apple);
      });
    }
  }

  test("multilingual never recommends English-only models", () => {
    for (const [, info, apple] of machines) {
      const rec = computeModelRecommendation({ sysInfo: info, isAppleSilicon: apple, useCase: "multilingual" });
      expect(["whisper", "cohere2"]).toContain(rec.primaryEngine);
      expect(rec.primaryModelId).not.toContain("-en");
      expect(rec.primaryEngine).not.toBe("granite");
      expect(rec.backupModelId ?? "").not.toContain("-en");
    }
  });

  test("Cohere Transcribe 2 Nano is the pick for every use on every machine; the backup is Cohere Transcribe 2 where it fits, else Whisper", () => {
    for (const [, info, apple] of machines) {
      for (const { id: useCase } of ONBOARDING_USE_CASES) {
        const rec = computeModelRecommendation({ sysInfo: info, isAppleSilicon: apple, useCase });
        expect(rec.primaryModelId).toBe("cohere-transcribe-2.0-nano");
        expect(rec.primaryEngineLabel).toBe("Cohere Transcribe");
      }
      const backup = cohere2bFitsMachine(info, apple) ? "cohere-transcribe-2.0" : apple ? "whisper-large-v3-turbo" : "whisper-large-v3-turbo-q5_0";
      for (const useCase of ["quick_notes", "coding", "meetings"] as const) {
        expect(computeModelRecommendation({ sysInfo: info, isAppleSilicon: apple, useCase }).backupModelId).toBe(backup);
      }
      expect(computeModelRecommendation({ sysInfo: info, isAppleSilicon: apple, useCase: "multilingual" }).backupEngine).toBe("whisper");
    }
  });

  test("coding backs up with Cohere Transcribe 2 (2B) only where a GPU has room for it", () => {
    const cuda = sys(32, { gpu_name: "RTX 4090", cuda_available: true, vram_gb: 24, backend_hint: "CUDA" });
    expect(computeModelRecommendation({ sysInfo: cuda, isAppleSilicon: false, useCase: "coding" }).backupModelId).toBe("cohere-transcribe-2.0");
    for (const ram of [4, 8, 16, 32]) {
      expect(computeModelRecommendation({ sysInfo: sys(ram), isAppleSilicon: false, useCase: "coding" }).backupModelId).toBe("whisper-large-v3-turbo-q5_0");
    }
  });

  test("no advice names a retired engine or the old language counts", () => {
    for (const [, info, apple] of machines) {
      for (const { id: useCase } of ONBOARDING_USE_CASES) {
        const rec = computeModelRecommendation({ sysInfo: info, isAppleSilicon: apple, useCase });
        expect([rec.title, rec.summary, ...rec.primaryReasoning, rec.primaryLabel, rec.backupLabel ?? ""].join(" ")).not.toMatch(/Parakeet|Qwen|24 other|25 languages/);
      }
    }
  });

  test("no recommendation is a Granite", () => {
    for (const [, info, apple] of machines) {
      for (const { id: useCase } of ONBOARDING_USE_CASES) {
        const rec = computeModelRecommendation({ sysInfo: info, isAppleSilicon: apple, useCase });
        expect([rec.primaryModelId, rec.backupModelId].join(" ")).not.toContain("granite");
      }
    }
  });
});

test("Cohere Transcribe 2 (2B) fits a GPU with room for it, and nothing else", () => {
  expect(cohere2bFitsMachine(sys(32, { gpu_name: "RTX 4090", cuda_available: true, vram_gb: 24, backend_hint: "CUDA" }), false)).toBe(true);
  expect(cohere2bFitsMachine(sys(8, { backend_hint: "Metal" }), true)).toBe(true);
  for (const ram of [4, 8, 16, 32]) expect(cohere2bFitsMachine(sys(ram), false)).toBe(false);
  expect(cohere2bFitsMachine(null, false)).toBe(false);
});

test("Granite is no longer offered, but a copy already here stays in the catalog", () => {
  const catalog = JSON.parse(readFileSync(join(root, "src/models/modelCatalog.json"), "utf8")) as { id: string; type: string; retired?: boolean }[];
  const granite = catalog.filter(m => m.type === "Granite");
  expect(granite.map(m => m.id)).toContain("granite-speech-5");
  expect(granite.every(m => m.retired)).toBe(true);
});

test("the labels are the plain names Settings uses, without sizes or quantization", () => {
  const cuda = sys(32, { gpu_name: "RTX 4090", cuda_available: true, vram_gb: 24, backend_hint: "CUDA" });
  const labels = ONBOARDING_USE_CASES.flatMap(({ id: useCase }) => [cuda, sys(8)].flatMap((info) => {
    const rec = computeModelRecommendation({ sysInfo: info, isAppleSilicon: false, useCase });
    return [rec.primaryLabel, rec.backupLabel ?? ""];
  }));
  for (const label of labels) expect(label).not.toMatch(/\(|Q\d|F16|470M|TDT/);
});

test("one current build of each speech model and size per kind of machine, and every recommendation is one of them", () => {
  const catalog = JSON.parse(readFileSync(join(root, "src/models/modelCatalog.json"), "utf8")) as
    { id: string; type: string; retired?: boolean; appleSiliconOnly?: boolean; notAppleSilicon?: boolean }[];
  const offered = (apple: boolean) => catalog.filter(m => !m.retired && !(m.appleSiliconOnly && !apple) && !(m.notAppleSilicon && apple));
  for (const apple of [true, false]) {
    // Whisper comes in four sizes: full precision on Apple Silicon, smaller builds elsewhere.
    expect(offered(apple).filter(m => m.type === "Whisper").map(m => m.id).sort()).toEqual(apple
      ? ["whisper-base", "whisper-large-v3-q5_0", "whisper-large-v3-turbo", "whisper-small"]
      : ["whisper-base-q5_1", "whisper-large-v3-q5_0", "whisper-large-v3-turbo-q5_0", "whisper-small-q5_1"]);
    // Cohere Transcribe 2 comes in two sizes: Nano and 2B.
    expect(offered(apple).filter(m => m.type === "Cohere").map(m => m.id).sort()).toEqual(["cohere-transcribe-2.0", "cohere-transcribe-2.0-nano"]);
    const ids = new Set(offered(apple).map(m => m.id));
    for (const [, info] of machines) {
      for (const { id: useCase } of ONBOARDING_USE_CASES) {
        const rec = computeModelRecommendation({ sysInfo: info, isAppleSilicon: apple, useCase });
        expect(ids.has(rec.primaryModelId)).toBe(true);
        if (rec.backupModelId) expect(ids.has(rec.backupModelId)).toBe(true);
      }
    }
  }
});

describe("hardwareVerdict", () => {
  const rtx = { primary: { name: "NVIDIA GeForce RTX 5070" } };
  const nvidiaPc = sys(32, { gpu_name: "NVIDIA GeForce RTX 5070", cuda_available: true, vram_gb: 12 });

  test("a CPU build on a CUDA machine says the GPU isn't used and names the build that uses it", () => {
    const gpu: GpuReport = { ...rtx, build_flavor: "cpu", recommended_label: "NVIDIA (CUDA)", better_build_available: true };
    const v = hardwareVerdict(nvidiaPc, gpu, false);
    expect(v?.warn).toBe(true);
    expect(v?.title).toBe("This download doesn't use your GPU.");
    expect(v?.text).toContain("NVIDIA (CUDA) build");
    expect(v?.text).toContain("RTX 5070");
  });

  test("a GPU build that isn't the best one for the machine says which is faster", () => {
    const gpu: GpuReport = { ...rtx, build_flavor: "vulkan", recommended_label: "NVIDIA (CUDA)", better_build_available: true };
    const v = hardwareVerdict(nvidiaPc, gpu, false);
    expect(v?.warn).toBeUndefined();
    expect(v?.title).toBe("A faster build is available.");
    expect(v?.text).toContain("NVIDIA (CUDA) build of Taurscribe runs faster");
  });

  test("the matching build has nothing to say: a working GPU is the normal case", () => {
    const gpu: GpuReport = { ...rtx, build_flavor: "nvidia", recommended_label: "NVIDIA (CUDA)", better_build_available: false };
    expect(hardwareVerdict(nvidiaPc, gpu, false)).toBeNull();
  });

  test("a Vulkan or ROCm build that runs speech on the card says nothing about the processor", () => {
    for (const [flavor, backend_hint, name] of [["vulkan", "Vulkan", "AMD Radeon RX 7800 XT"], ["vulkan", "Vulkan", "Intel(R) Arc(TM) A770"], ["amd", "ROCm", "AMD Radeon RX 7900 XTX"]]) {
      const pc = sys(32, { gpu_name: name, vram_gb: 16, backend_hint });
      const gpu: GpuReport = { primary: { name }, build_flavor: flavor, recommended_label: flavor, better_build_available: false };
      expect(hardwareVerdict(pc, gpu, false)).toBeNull();
    }
  });

  test("a build with no GPU backend for the card still says speech runs on the processor", () => {
    const pc = sys(16, { gpu_name: "Qualcomm Adreno X1-85", backend_hint: "CPU" });
    const gpu: GpuReport = { primary: { name: "Qualcomm Adreno X1-85" }, build_flavor: "adreno", recommended_label: "Snapdragon (OpenCL)", better_build_available: false };
    expect(hardwareVerdict(pc, gpu, false)?.text).toContain("Speech runs on the processor");
  });

  test("Macs, machines without a GPU, and a missing report", () => {
    const mac = sys(16, { gpu_name: "Apple M4", backend_hint: "Metal" });
    const apple: GpuReport = { primary: null, build_flavor: "apple", recommended_label: "Apple (Metal)", better_build_available: false };
    expect(hardwareVerdict(mac, apple, true)).toBeNull();
    // A Mac never offers another build, even if the report says one exists.
    expect(hardwareVerdict(mac, { ...apple, better_build_available: true }, true)).toBeNull();
    expect(hardwareVerdict(sys(8, { gpu_name: "Unknown" }), null, false)?.title).toBeUndefined();
    // The models it used to point at ("a small Whisper model") are no longer offered.
    for (const info of [sys(8, { gpu_name: "Unknown" }), sys(16, { gpu_name: "Intel Arc" })]) {
      expect(hardwareVerdict(info, null, false)?.text).not.toMatch(/small Whisper|smaller model/);
    }
    expect(hardwareVerdict(null, null, false)).toBeNull();
  });
});
