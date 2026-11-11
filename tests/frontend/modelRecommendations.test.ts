import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  computeModelRecommendation,
  getWhisperTierFromModelId,
  hardwareVerdict,
  ONBOARDING_USE_CASES,
  type GpuReport,
  type SystemInfo,
} from "../../src/modelRecommendations";

const root = join(import.meta.dir, "..", "..");
const registry = readFileSync(join(root, "src-tauri/src/commands/model_registry.rs"), "utf8");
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
        if (rec.primaryEngine === "whisper") {
          expect(getWhisperTierFromModelId(rec.primaryModelId)).toBe(rec.whisperTier);
        }
        // Apple Silicon uses full-precision weights (CoreML encoder); others use quantized ones.
        const ids = [rec.primaryModelId, rec.backupModelId].filter((id): id is string => !!id && id.startsWith("whisper"));
        for (const id of ids) expect(/-q\d/.test(id)).toBe(!apple);
      });
    }
  }

  test("multilingual never recommends English-only models", () => {
    for (const [, info, apple] of machines) {
      const rec = computeModelRecommendation({ sysInfo: info, isAppleSilicon: apple, useCase: "multilingual" });
      expect(["whisper", "qwen3"]).toContain(rec.primaryEngine);
      expect(rec.primaryModelId).not.toContain("-en");
      expect(rec.primaryEngine).not.toBe("granite");
      expect(rec.backupModelId ?? "").not.toContain("-en");
    }
  });

  test("more memory never picks a smaller coding model", () => {
    const order = ["Tiny", "Base", "Small", "Medium", "Large"];
    let prev = -1;
    for (const ram of [4, 8, 16, 32]) {
      const rec = computeModelRecommendation({ sysInfo: sys(ram), isAppleSilicon: false, useCase: "coding" });
      const tier = order.indexOf(rec.whisperTier ?? "");
      expect(tier).toBeGreaterThanOrEqual(prev);
      prev = tier;
    }
  });

  test("fast dictation: Granite with a GPU, Parakeet on the processor alone", () => {
    const cpu = computeModelRecommendation({ sysInfo: sys(8), isAppleSilicon: false, useCase: "quick_notes" });
    expect(cpu.primaryModelId).toBe("parakeet-tdt-0.6b-v3");
    expect(cpu.backupEngine).toBe("whisper");
    const mac = computeModelRecommendation({ sysInfo: sys(16), isAppleSilicon: true, useCase: "quick_notes" });
    expect(mac.primaryModelId).toBe("granite-speech-5");
    expect(mac.backupEngine).toBe("parakeet");
  });

  test("Qwen3-ASR only where a GPU has room for it", () => {
    const cuda = sys(32, { gpu_name: "RTX 4090", cuda_available: true, vram_gb: 24, backend_hint: "CUDA" });
    for (const useCase of ["coding", "meetings", "multilingual"] as const) {
      expect(computeModelRecommendation({ sysInfo: cuda, isAppleSilicon: false, useCase }).primaryModelId).toBe("qwen3-asr-1.7b-q8");
      for (const ram of [4, 8, 16, 32]) {
        expect(computeModelRecommendation({ sysInfo: sys(ram), isAppleSilicon: false, useCase }).primaryEngine).not.toBe("qwen3");
      }
    }
  });

  test("no recommendation is the non-commercial Granite build", () => {
    for (const [, info, apple] of machines) {
      for (const { id: useCase } of ONBOARDING_USE_CASES) {
        const rec = computeModelRecommendation({ sysInfo: info, isAppleSilicon: apple, useCase });
        expect([rec.primaryModelId, rec.backupModelId]).not.toContain("granite-speech-5-nc");
      }
    }
  });
});

test("getWhisperTierFromModelId", () => {
  expect(getWhisperTierFromModelId("whisper-large-v3-turbo-q5_0")).toBe("Large");
  expect(getWhisperTierFromModelId("whisper-small-en")).toBe("Small");
  expect(getWhisperTierFromModelId("granite-speech-5-nc")).toBeNull();
  expect(getWhisperTierFromModelId(null)).toBeNull();
});

test("one current build of each speech model per kind of machine, and every recommendation is one of them", () => {
  const catalog = JSON.parse(readFileSync(join(root, "src/data/modelCatalog.json"), "utf8")) as
    { id: string; type: string; retired?: boolean; appleSiliconOnly?: boolean; notAppleSilicon?: boolean }[];
  const offered = (apple: boolean) => catalog.filter(m => !m.retired && !(m.appleSiliconOnly && !apple) && !(m.notAppleSilicon && apple));
  for (const apple of [true, false]) {
    for (const type of ["Whisper", "Granite", "Parakeet", "Qwen3"]) {
      expect(offered(apple).filter(m => m.type === type)).toHaveLength(1);
    }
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

  test("Macs, machines without a GPU, and a missing report", () => {
    const mac = sys(16, { gpu_name: "Apple M4", backend_hint: "Metal" });
    const apple: GpuReport = { primary: null, build_flavor: "apple", recommended_label: "Apple (Metal)", better_build_available: false };
    expect(hardwareVerdict(mac, apple, true)).toBeNull();
    // A Mac never offers another build, even if the report says one exists.
    expect(hardwareVerdict(mac, { ...apple, better_build_available: true }, true)).toBeNull();
    expect(hardwareVerdict(sys(8, { gpu_name: "Unknown" }), null, false)?.title).toBeUndefined();
    expect(hardwareVerdict(null, null, false)).toBeNull();
  });
});
