export interface SystemInfo {
  cpu_name: string;
  cpu_cores: number;
  ram_total_gb: number;
  gpu_name: string;
  cuda_available: boolean;
  vram_gb: number | null;
  backend_hint: string;
}

/** What `get_gpu_report` returns (gpu.rs): this build's GPU flavor and the best one for this machine. */
export interface GpuReport {
  primary: { name: string } | null;
  build_flavor: string;
  recommended_label: string;
  better_build_available: boolean;
}

/** The setup wizard's hardware verdict. `title` leads in bold; `warn` shows it in amber. */
export interface HardwareVerdict {
  title?: string;
  warn?: boolean;
  text: string;
}

/** What this download can use, not only what the machine has: a CPU build
 *  runs on the CPU even when CUDA is installed. */
export function hardwareVerdict(sys: SystemInfo | null, gpu: GpuReport | null, isMac: boolean): HardwareVerdict | null {
  if (!sys) return null;
  const gpuName = gpu?.primary?.name ?? "your GPU";
  if (gpu?.better_build_available && gpu.build_flavor === "cpu") {
    return {
      title: "This download doesn't use your GPU.",
      warn: true,
      text: `Transcription runs on the CPU; the ${gpu.recommended_label} build of Taurscribe runs it on ${gpuName}.`,
    };
  }
  // Only notes you can act on: a working GPU is the normal case and says nothing.
  // A Mac never has another build to switch to.
  if (gpu?.better_build_available && !isMac) {
    return { title: "A faster build is available.", text: `The ${gpu.recommended_label} build of Taurscribe runs faster on ${gpuName}.` };
  }
  if (sys.cuda_available || (isMac && sys.backend_hint === "Metal")) {
    return null;
  }
  if (sys.gpu_name && sys.gpu_name !== "Unknown") {
    // The hint names what this build runs speech on: Vulkan and ROCm use the card.
    if (sys.backend_hint !== "CPU") return null;
    return { title: "GPU detected (no CUDA).", warn: true, text: "Speech runs on the processor here, so long recordings take longer." };
  }
  return { text: "No GPU detected. Transcription will use the processor, so long recordings take longer." };
}

export type RecommendationEngine = "whisper" | "granite" | "cohere2";
export type OnboardingUseCase = "quick_notes" | "coding" | "meetings" | "multilingual";

export interface UseCaseOption {
  id: OnboardingUseCase;
  label: string;
  shortLabel: string;
  description: string;
  audience: string;
}

export interface ModelRecommendation {
  useCase: OnboardingUseCase;
  useCaseLabel: string;
  title: string;
  summary: string;
  primaryEngine: RecommendationEngine;
  primaryEngineLabel: string;
  primaryModelId: string;
  primaryLabel: string;
  primaryReasoning: string[];
  backupEngine: RecommendationEngine | null;
  backupEngineLabel: string | null;
  backupModelId: string | null;
  backupLabel: string | null;
  hardwareLine: string;
}

export const ONBOARDING_USE_CASES: UseCaseOption[] = [
  {
    id: "quick_notes",
    label: "Quick Dictation",
    shortLabel: "Dictation",
    description: "Fast notes, messages, and short bursts where latency matters most.",
    audience: "Low friction",
  },
  {
    id: "coding",
    label: "Coding",
    shortLabel: "Coding",
    description: "English-heavy dictation where proper terms, casing, and accuracy matter.",
    audience: "Technical",
  },
  {
    id: "meetings",
    label: "Meetings",
    shortLabel: "Meetings",
    description: "Longer captures where recall and overall accuracy matter more than speed.",
    audience: "Long form",
  },
  {
    id: "multilingual",
    label: "Multilingual",
    shortLabel: "Languages",
    description: "You switch languages often and want the language detected for you.",
    audience: "Flexible",
  },
];

const ENGINE_LABELS: Record<RecommendationEngine, string> = {
  whisper: "Whisper",
  granite: "Granite",
  cohere2: "Cohere Transcribe",
};

/**
 * The non-Whisper picks. Measured on a Mac (AMI meetings / LibriSpeech
 * dictation word error, speed): Cohere Nano 16.7% / 1.8% at 85× real time,
 * Cohere 2B 17.5% / 1.5% at 32×, Granite 5 24.2% / 1.9% at 137×.
 */
const COHERE_NANO = { engine: "cohere2" as const, id: "cohere-transcribe-2.0-nano", label: "Cohere Transcribe 2 Nano" };
const COHERE_2B = { engine: "cohere2" as const, id: "cohere-transcribe-2.0", label: "Cohere Transcribe 2" };
const GRANITE = { engine: "granite" as const, id: "granite-speech-5", label: "Granite Speech 5" };
type Pick = { engine: RecommendationEngine; id: string; label: string };

function hasDiscreteGpu(sysInfo: SystemInfo | null): boolean {
  if (!sysInfo) return false;
  return Boolean(sysInfo.gpu_name && sysInfo.gpu_name !== "Unknown");
}

function hardwareProfile(sysInfo: SystemInfo | null, isAppleSilicon: boolean) {
  const ram = sysInfo?.ram_total_gb ?? 0;
  const vram = sysInfo?.vram_gb ?? 0;
  const gpu = hasDiscreteGpu(sysInfo);
  const accelerated = Boolean(sysInfo?.cuda_available || isAppleSilicon || (gpu && ram >= 16));
  const highHeadroom = ram >= 24 || vram >= 10 || (isAppleSilicon && ram >= 16);
  const mediumHeadroom = ram >= 16 || vram >= 6 || isAppleSilicon;
  const entryHeadroom = ram >= 8;

  return {
    ram,
    accelerated,
    highHeadroom,
    mediumHeadroom,
    entryHeadroom,
    veryLowMemory: ram > 0 && ram < 8,
  };
}

/** The one Whisper offered: Large V3 Turbo, full precision with the Neural
 *  Engine encoder on Apple Silicon, 5-bit everywhere else. */
export function whisperModelIdFor(isAppleSilicon: boolean): string {
  return isAppleSilicon ? "whisper-large-v3-turbo" : "whisper-large-v3-turbo-q5_0";
}

/** A GPU (CUDA, Metal) with room for a 2.35 GB model runs Cohere Transcribe 2
 *  (2B), the fewest dictation mistakes of the models here, at dictation speed. */
export function cohere2bFitsMachine(sysInfo: SystemInfo | null, isAppleSilicon: boolean): boolean {
  const profile = hardwareProfile(sysInfo, isAppleSilicon);
  return profile.accelerated && profile.mediumHeadroom;
}

/** Granite, the fastest English model, is offered for live text where a GPU runs it. */
export function graniteFitsMachine(sysInfo: SystemInfo | null, isAppleSilicon: boolean): boolean {
  const profile = hardwareProfile(sysInfo, isAppleSilicon);
  return profile.accelerated && profile.entryHeadroom;
}

function hardwareLine(sysInfo: SystemInfo | null, profile: ReturnType<typeof hardwareProfile>): string {
  if (!sysInfo) {
    return "Recommendation based on the default balanced profile.";
  }
  if (profile.accelerated && profile.highHeadroom) {
    return `Detected ${sysInfo.backend_hint} acceleration with ${sysInfo.ram_total_gb.toFixed(0)} GB RAM, so this machine can handle larger models comfortably.`;
  }
  if (profile.accelerated) {
    return `Detected ${sysInfo.backend_hint} acceleration, so low-latency and mid-size models should feel responsive on this machine.`;
  }
  if (profile.veryLowMemory) {
    return `Detected ${sysInfo.ram_total_gb.toFixed(0)} GB RAM with no acceleration, so the lighter models are the safer starting point.`;
  }
  return `No strong accelerator was detected, so this recommendation prioritizes stable CPU-friendly models first.`;
}

export function getEngineLabel(engine: RecommendationEngine): string {
  return ENGINE_LABELS[engine];
}

export function computeModelRecommendation({
  sysInfo,
  isAppleSilicon,
  useCase,
}: {
  sysInfo: SystemInfo | null;
  isAppleSilicon: boolean;
  useCase: OnboardingUseCase;
}): ModelRecommendation {
  const profile = hardwareProfile(sysInfo, isAppleSilicon);
  const useCaseLabel = ONBOARDING_USE_CASES.find((item) => item.id === useCase)?.label ?? "Quick Dictation";
  const baseHardwareLine = hardwareLine(sysInfo, profile);

  const WHISPER: Pick = { engine: "whisper", id: whisperModelIdFor(isAppleSilicon), label: "Whisper Large V3 Turbo" };
  const build = (title: string, summary: string, primary: Pick, reasoning: string[], backup: Pick | null): ModelRecommendation => ({
    useCase,
    useCaseLabel,
    title,
    summary,
    primaryEngine: primary.engine,
    primaryEngineLabel: ENGINE_LABELS[primary.engine],
    primaryModelId: primary.id,
    primaryLabel: primary.label,
    primaryReasoning: reasoning,
    backupEngine: backup?.engine ?? null,
    backupEngineLabel: backup ? ENGINE_LABELS[backup.engine] : null,
    backupModelId: backup?.id ?? null,
    backupLabel: backup?.label ?? null,
    hardwareLine: baseHardwareLine,
  });
  const largeFits = profile.accelerated && profile.mediumHeadroom;

  // Cohere Transcribe 2 Nano is the default for every use: accurate, quick,
  // and it detects which of its 14 languages is spoken.
  if (useCase === "quick_notes") {
    return build(
      "Fast, accurate dictation",
      "Cohere Transcribe 2 Nano writes accurate text quickly and detects the language by itself.",
      COHERE_NANO,
      [
        "Few mistakes on everyday dictation, with punctuation and capitals.",
        "Handles 14 languages without a setting.",
        "Granite is quicker still if you only dictate in English.",
      ],
      GRANITE,
    );
  }

  if (useCase === "coding") {
    return build(
      "Accurate technical dictation",
      "Cohere Transcribe 2 Nano keeps casing and punctuation, which suits names, acronyms and technical terms.",
      COHERE_NANO,
      [
        "Few mistakes on English dictation.",
        "About 85 times faster than real time on a recent Mac.",
        largeFits
          ? "Cohere Transcribe 2 makes slightly fewer mistakes, at about a third of the speed."
          : "Granite is quicker if you want lower latency.",
      ],
      largeFits ? COHERE_2B : GRANITE,
    );
  }

  if (useCase === "meetings") {
    return build(
      "Accurate for longer captures",
      "Cohere Transcribe 2 Nano made the fewest mistakes on meeting audio of the models Taurscribe runs.",
      COHERE_NANO,
      [
        "Fewest mistakes on recorded meetings in our tests.",
        "Detects the language of each meeting by itself.",
        "Granite is quicker for English-only meetings.",
      ],
      GRANITE,
    );
  }

  return build(
    "Accurate in many languages",
    "Cohere Transcribe 2 Nano recognises 14 languages and detects which one is spoken.",
    COHERE_NANO,
    [
      "Switching languages needs no setting.",
      "Covers Arabic, Chinese, Dutch, English, French, German, Greek, Italian, Japanese, Korean, Polish, Portuguese, Spanish and Vietnamese.",
      "Whisper covers about 100 languages if yours isn't one of them.",
    ],
    WHISPER,
  );
}
