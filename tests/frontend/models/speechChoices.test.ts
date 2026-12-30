// The two speech choices the engine picker offers (Settings › Models shows every model):
// which model each one is on a given computer, which is recommended, and
// what is left for "More models".
import { describe, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
import { DIARIZATION_MODEL_ID, MODELS, SPEAKER_MODEL_ID, type DownloadableModel } from "../../../src/settings/types";
import { asUseCase, catalogModelFor, modelFriendlyName, offeredOnThisMachine, speechChoices, totalSize } from "../../../src/models/speechChoices";
import type { SystemInfo } from "../../../src/models/modelRecommendations";

const sys = (ram: number, extra: Partial<SystemInfo> = {}): SystemInfo => ({
    cpu_name: "CPU", cpu_cores: 8, ram_total_gb: ram, gpu_name: "Unknown", cuda_available: false, vram_gb: null, backend_hint: "CPU", ...extra,
});
const cuda = sys(32, { gpu_name: "RTX 4090", cuda_available: true, vram_gb: 24, backend_hint: "CUDA" });
const mac = sys(16, { gpu_name: "Apple M4", backend_hint: "Metal" });
const pick = (sysInfo: SystemInfo | null, isAppleSilicon = false, useCase: any = "quick_notes") =>
    speechChoices(MODELS, { sysInfo, isAppleSilicon, useCase });
const ids = (r: ReturnType<typeof pick>) => Object.fromEntries(r.choices.map(c => [c.id, c.model.id]));

describe("speechChoices", () => {
    test("every machine gets Accurate = Cohere Transcribe 2 Nano, More languages = its Whisper", () => {
        for (const [info, apple] of [[cuda, false], [mac, true], [sys(4), false], [sys(16), false], [null, false]] as const) {
            const r = pick(info, apple);
            expect(ids(r)).toEqual({ accurate: "cohere-transcribe-2.0-nano", languages: apple ? "whisper-large-v3-turbo" : "whisper-large-v3-turbo-q5_0" });
            expect(r.choices.map(c => c.title)).toEqual(["Accurate", "More languages"]);
            // The larger Cohere Transcribe 2 and the other Whisper sizes are in Settings.
            expect(r.more.map(m => m.id).sort()).toEqual(["cohere-transcribe-2.0", ...(apple
                ? ["whisper-base", "whisper-large-v3-q5_0", "whisper-small"] : ["whisper-base-q5_1", "whisper-large-v3-q5_0", "whisper-small-q5_1"])]);
        }
    });

    test("exactly one choice is recommended: the setup wizard's pick, Cohere Transcribe 2 Nano, for every use", () => {
        const recommended = (r: ReturnType<typeof pick>) => r.choices.filter(c => c.recommended).map(c => c.id);
        for (const useCase of ["quick_notes", "coding", "meetings", "multilingual", "nonsense"]) {
            for (const [info, apple] of [[cuda, false], [mac, true], [sys(4), false], [null, false]] as const) {
                expect(recommended(pick(info, apple, asUseCase(useCase)))).toEqual(["accurate"]);
            }
        }
    });

    test("no choice or More model is retired or another machine's build, and none is listed twice", () => {
        for (const apple of [true, false]) {
            const r = pick(apple ? mac : cuda, apple);
            const all = [...r.choices.map(c => c.model), ...r.more];
            expect(new Set(all.map(m => m.id)).size).toBe(all.length);
            expect(all.map(m => m.type).sort()).toEqual(["Cohere", "Cohere", "Whisper", "Whisper", "Whisper", "Whisper"]);
            for (const m of all) {
                expect(m.retired).toBeFalsy();
                expect(offeredOnThisMachine(MODELS, apple)).toContain(m);
            }
        }
    });

    test("sizes shown are the catalog's", () => {
        for (const c of pick(cuda).choices) expect(c.model.size).toBe(MODELS.find(m => m.id === c.model.id)!.size);
    });
});

test("every model Settings offers has a plain name, a one-line benefit and its exact details", () => {
    const jargon = /GGUF|Q\d_|F16|CoreML|transcribe\.cpp|CC-BY|licen[cs]e/i;
    for (const apple of [true, false]) {
        for (const m of offeredOnThisMachine(MODELS, apple).filter(m => m.type !== "Speaker")) {
            expect(m.friendlyName).toBeTruthy();
            expect(m.tagline).toBeTruthy();
            expect(m.details).toBeTruthy();
            expect(`${m.friendlyName} ${m.tagline}`).not.toMatch(jargon);
        }
    }
    // Licences stay reachable: they moved to Details, they were not dropped.
    expect(MODELS.find(m => m.id === "cohere-transcribe-2.0-nano")!.details).toContain("Apache-2.0");
    expect(MODELS.find(m => m.id === "granite-speech-5")!.details).toContain("Apache-2.0");
});

test("totalSize adds catalog sizes", () => {
    const of = (...sizes: string[]) => sizes.map(size => ({ size }) as DownloadableModel);
    expect(totalSize(of("31 MB", "142 MB"))).toBe("173 MB");
    expect(totalSize(of("1.5 GB", "568 MB"))).toBe("2.1 GB");
});

test("catalogModelFor finds a model by the id the app holds, Whisper's list form included", () => {
    expect(catalogModelFor(MODELS, "large-v3-turbo-q5_0")?.id).toBe("whisper-large-v3-turbo-q5_0");
    expect(catalogModelFor(MODELS, "tiny.en")?.id).toBe("whisper-tiny-en");
    expect(catalogModelFor(MODELS, "granite-speech-5")?.id).toBe("granite-speech-5");
    expect(catalogModelFor(MODELS, "not-a-model")).toBeUndefined();
    expect(catalogModelFor(MODELS, null)).toBeUndefined();
});

test("asUseCase keeps the four use cases and treats anything else as quick notes", () => {
    expect(asUseCase("quick_notes")).toBe("quick_notes");
    expect(asUseCase("coding")).toBe("coding");
    expect(asUseCase("meetings")).toBe("meetings");
    expect(asUseCase("multilingual")).toBe("multilingual");
    for (const value of ["nonsense", "", null, undefined, 1, "Quick_notes"]) {
        expect(asUseCase(value)).toBe("quick_notes");
    }
});

test("modelFriendlyName: the plain name, else the exact one with its family", () => {
    const m = (id: string) => MODELS.find(x => x.id === id) as DownloadableModel;
    expect(modelFriendlyName(m("cohere-transcribe-2.0-nano"))).toBe("Cohere Transcribe 2 Nano");
    expect(modelFriendlyName(m("whisper-tiny-en"))).toBe("Whisper Tiny (English)");
    expect(modelFriendlyName(m("granite-speech-5-nc"))).toBe("Granite Speech 5 (470M, non-commercial)");
});

const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string) => {
        if (cmd === "get_system_info") return cuda;
        if (cmd === "is_apple_silicon") return false;
        if (cmd === "get_align_status") return null;
        if (cmd === "get_model_page_urls") return {};
        return null;
    },
}));
const realStore = { ...(await import("@tauri-apps/plugin-store")) };
mock.module("@tauri-apps/plugin-store", () => ({
    ...realStore,
    Store: { load: async () => ({ get: async () => null, set: async () => {}, save: async () => {} }) },
}));
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...realEvent, listen: async () => () => {} }));
const { ModelRow } = await import("../../../src/settings/ModelRow");
const { ModelsTab } = await import("../../../src/settings/ModelsTab");
const { SpeechChoicesSection } = await import("../../../src/settings/SpeechChoicesSection");
const { ModelExtrasSection } = await import("../../../src/settings/ModelExtrasSection");
const OPEN = new Set<unknown>([SpeechChoicesSection, ModelExtrasSection]);
const nodes = (root: any): any[] => {
    if (root == null || typeof root !== "object") return [];
    if (Array.isArray(root)) return root.flatMap(nodes);
    const children = OPEN.has(root.type) ? root.type(root.props) : root.props?.children;
    return [root, ...nodes(children)];
};
const textOf = (root: any): string => root == null || typeof root === "boolean" ? ""
    : typeof root !== "object" ? String(root) : Array.isArray(root) ? root.map(textOf).join(" ") : textOf(root.props?.children);
const under = (root: any, id: string) => {
    const host = nodes(root).find(n => n.props?.["data-testid"] === id);
    return nodes(host).filter(n => n.type === ModelRow);
};

test("Models tab cards and older models use the catalog ids, and a finished download is not in progress", async () => {
    const installed = new Set(["granite-speech-5", DIARIZATION_MODEL_ID, SPEAKER_MODEL_ID]);
    const models = MODELS.map(m => installed.has(m.id) ? { ...m, downloaded: true, verified: true } : m);
    const machine = { sysInfo: cuda, isAppleSilicon: false, useCase: "quick_notes" as const };
    const expected = speechChoices(models, machine);
    const tab = renderHook(() => ModelsTab({
        models,
        downloadProgress: {
            "granite-speech-5": { status: "done", bytes: 5, total: 5 },
            "cohere-transcribe-2.0-nano": { status: "downloading", bytes: 1, total: 4 },
            [DIARIZATION_MODEL_ID]: { status: "done", bytes: 10, total: 10 },
            [SPEAKER_MODEL_ID]: { status: "done", bytes: 10, total: 10 },
        },
        onDownload() {},
        onDelete: async () => {},
        onCancelDownload() {},
    }));
    await tab.settle();
    expect(under(tab.handle.current, "models-speech-choices").map(row => row.props.model.id)).toEqual(["cohere-transcribe-2.0-nano", "cohere-transcribe-2.0", "whisper-large-v3-turbo-q5_0"]);
    expect(under(tab.handle.current, "models-speech-choices").filter(row => row.props.recommended).map(row => row.props.model.id)).toEqual(expected.choices.filter(c => c.recommended).map(c => c.model.id));
    nodes(tab.handle.current).find(n => n.props?.["data-testid"] === "models-more-toggle").props.onClick();
    await tab.settle();
    expect(under(tab.handle.current, "models-more").map(row => row.props.model.id)).toEqual(["granite-speech-5"]); // the Granite already here

    const renderRow = async (id: string) => {
        const row = nodes(tab.handle.current).find(n => n.type === ModelRow && n.props.model.id === id);
        const view = renderHook(() => row.type(row.props));
        await view.settle();
        return view;
    };
    const finished = await renderRow("granite-speech-5");
    expect(nodes(finished.handle.current).some(n => n.props?.["data-testid"] === "model-progress-track-granite-speech-5")).toBe(false);
    expect(textOf(finished.handle.current)).not.toContain("Downloading");
    const busy = await renderRow("cohere-transcribe-2.0-nano");
    expect(nodes(busy.handle.current).some(n => n.props?.["data-testid"] === "model-progress-track-cohere-transcribe-2.0-nano")).toBe(true);
    expect(textOf(busy.handle.current)).toContain("Downloading");
    const speakers = await renderRow("meeting-speakers");
    expect(nodes(speakers.handle.current).some(n => String(n.props?.["data-testid"] ?? "").startsWith("model-progress-track-"))).toBe(false);
    expect(textOf(speakers.handle.current)).not.toContain("Downloading");
});
