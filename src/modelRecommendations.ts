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
    return { title: "GPU detected (no CUDA).", warn: true, text: "Whisper via CPU — consider downloading a smaller model." };
  }
  return { text: "No GPU detected. Transcription will use the CPU — choose a small Whisper model for best performance." };
}

export type WhisperTier = "Tiny" | "Base" | "Small" | "Medium" | "Large";
export type RecommendationEngine = "whisper" | "granite" | "parakeet" | "qwen3";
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
  whisperTier: WhisperTier | null;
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
    description: "You switch languages often and need the safer multilingual Whisper path.",
    audience: "Flexible",
  },
];

const ENGINE_LABELS: Record<RecommendationEngine, string> = {
  whisper: "Whisper",
  granite: "Granite",
  parakeet: "Parakeet",
  qwen3: "Qwen3-ASR",
};

/** The non-Whisper picks, by what they are best at (see the Open ASR leaderboard). */
const GRANITE = { engine: "granite" as const, id: "granite-speech-5", label: "Granite Speech 5 (470M)" };
const PARAKEET = { engine: "parakeet" as const, id: "parakeet-tdt-0.6b-v3", label: "Parakeet TDT 0.6B v3" };
const QWEN3 = { engine: "qwen3" as const, id: "qwen3-asr-1.7b-q8", label: "Qwen3-ASR 1.7B (Q8)" };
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
 *  Engine encoder on Apple Silicon, 5-bit everywhere else. Smaller sizes are
 *  retired; Parakeet is the fast choice now. */
function whisperModelId(_tier: WhisperTier, _multilingual: boolean, isAppleSilicon: boolean): string {
  return isAppleSilicon ? "whisper-large-v3-turbo" : "whisper-large-v3-turbo-q5_0";
}

function whisperLabel(_tier: WhisperTier, _multilingual: boolean): string {
  return "Whisper Large V3 Turbo";
}

function modelTierForUseCase(
  useCase: OnboardingUseCase,
  profile: ReturnType<typeof hardwareProfile>,
): WhisperTier {
  if (useCase === "quick_notes") {
    if (profile.mediumHeadroom) return "Small";
    if (profile.entryHeadroom) return "Base";
    return "Tiny";
  }
  if (useCase === "coding") {
    if (profile.highHeadroom) return "Medium";
    if (profile.mediumHeadroom) return "Small";
    if (profile.entryHeadroom) return "Base";
    return "Tiny";
  }
  if (useCase === "meetings") {
    if (profile.highHeadroom) return "Medium";
    if (profile.mediumHeadroom) return "Small";
    return "Base";
  }
  if (profile.highHeadroom) return "Medium";
  if (profile.mediumHeadroom) return "Small";
  return "Base";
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
    return `Detected ${sysInfo.ram_total_gb.toFixed(0)} GB RAM with no acceleration, so smaller models are the safer starting point.`;
  }
  return `No strong accelerator was detected, so this recommendation prioritizes stable CPU-friendly models first.`;
}

export function getEngineLabel(engine: RecommendationEngine): string {
  return ENGINE_LABELS[engine];
}

export function getWhisperTierFromModelId(modelId: string | null | undefined): WhisperTier | null {
  if (!modelId) return null;
  if (modelId.includes("tiny")) return "Tiny";
  if (modelId.includes("base")) return "Base";
  if (modelId.includes("small")) return "Small";
  if (modelId.includes("medium")) return "Medium";
  if (modelId.includes("large")) return "Large";
  return null;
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
  const tier = modelTierForUseCase(useCase, profile);
  const useCaseLabel = ONBOARDING_USE_CASES.find((item) => item.id === useCase)?.label ?? "Quick Dictation";
  const baseHardwareLine = hardwareLine(sysInfo, profile);

  const whisperPick = (t: WhisperTier, multilingual: boolean): Pick =>
    ({ engine: "whisper", id: whisperModelId(t, multilingual, isAppleSilicon), label: whisperLabel(t, multilingual) });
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
    whisperTier: primary.engine === "whisper" ? getWhisperTierFromModelId(primary.id) : backup?.engine === "whisper" ? getWhisperTierFromModelId(backup.id) : null,
  });
  // A GPU (CUDA, Metal) with room for a 2 GB model runs Qwen3-ASR 1.7B, the
  // most accurate model Taurscribe can run, at dictation speed.
  const qwenFits = profile.accelerated && profile.mediumHeadroom;

  if (useCase === "quick_notes") {
    if (profile.accelerated && profile.entryHeadroom) {
      return build(
        "Fast live dictation first",
        "Granite gives the fastest English text on a GPU, with Parakeet as a punctuated alternative that also speaks 24 more languages.",
        GRANITE,
        [
          "Best fit for short English dictation where sub-second feedback matters.",
          "Your GPU runs it in well under a second for a typical dictation.",
          "Parakeet writes punctuation and capitals itself if you'd rather not rely on clean-up.",
        ],
        PARAKEET,
      );
    }
    return build(
      "Fast dictation without a GPU",
      "Parakeet transcribes quickly on the processor alone, with punctuation and capitals, in English and 24 other European languages.",
      PARAKEET,
      [
        "Among the fastest accurate models on the Open ASR leaderboard, and quick even without a GPU.",
        "Writes punctuated, capitalised text, so dictation reads right away.",
        "A small Whisper model is a fallback if you need a language Parakeet doesn't cover.",
      ],
      whisperPick(tier, false),
    );
  }

  if (useCase === "coding") {
    if (qwenFits && profile.highHeadroom) {
      return build(
        "Accuracy-first technical dictation",
        "Qwen3-ASR is the most accurate model Taurscribe runs, which matters most for names, acronyms and technical terms.",
        QWEN3,
        [
          "Top-five average error rate on the Open ASR leaderboard.",
          "This machine has the GPU and memory to run it at dictation speed.",
          "Parakeet is a faster switch when you want lower latency.",
        ],
        PARAKEET,
      );
    }
    return build(
      "Accurate technical dictation",
      "Parakeet keeps proper casing and punctuation, which suits code-adjacent vocabulary, and stays fast on this machine.",
      PARAKEET,
      [
        "Writes capitalised, punctuated text with a low error rate.",
        profile.highHeadroom
          ? "Fast on this machine without needing a GPU."
          : "Light enough to stay responsive on this machine.",
        "An English Whisper model is a second opinion for unusual terms.",
      ],
      whisperPick(tier, false),
    );
  }

  if (useCase === "meetings") {
    if (qwenFits) {
      return build(
        "Most accurate for longer captures",
        "Qwen3-ASR gives the most accurate meeting transcripts Taurscribe can produce; Parakeet is a fast fallback.",
        QWEN3,
        [
          "Lowest error rate of the models Taurscribe runs, including on conversational speech.",
          "This GPU transcribes an hour-long meeting in a few minutes.",
          "Parakeet is several times faster when you need a meeting back sooner.",
        ],
        PARAKEET,
      );
    }
    return build(
      "Balanced for longer captures",
      "Parakeet transcribes long recordings quickly on the processor alone, with punctuation, in 25 languages.",
      PARAKEET,
      [
        "Keeps an hour-long meeting quick to transcribe without a GPU.",
        "Punctuated output makes meeting notes readable without clean-up.",
        "Multilingual Whisper covers languages Parakeet doesn't.",
      ],
      whisperPick(tier, true),
    );
  }

  const multilingualTier = tier === "Tiny" ? "Base" : tier;
  const fallbackTier = multilingualTier === "Medium" ? "Base" : multilingualTier;
  if (qwenFits) {
    return build(
      "Accurate in many languages",
      "Qwen3-ASR recognises around 30 languages and leads the multilingual results among models Taurscribe runs.",
      QWEN3,
      [
        "Detects the language by itself, so switching languages needs no setting.",
        "This machine has the GPU and memory to run it at dictation speed.",
        "Multilingual Whisper covers rarer languages.",
      ],
      whisperPick(fallbackTier, true),
    );
  }
  return build(
    "Safer multilingual baseline",
    "A multilingual Whisper model keeps the app flexible when you switch languages or work with mixed-language audio.",
    whisperPick(multilingualTier, true),
    [
      "Multilingual Whisper covers the most languages and runs on any computer.",
      profile.mediumHeadroom
        ? "This tier keeps a good balance between language coverage and responsiveness."
        : "This smaller tier keeps the first-run download and CPU cost under control.",
      "Parakeet is faster if your languages are among its 25 European ones.",
    ],
    whisperPick(fallbackTier, true),
  );
}
