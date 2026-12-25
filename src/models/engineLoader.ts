import { invoke } from "@tauri-apps/api/core";
import type { CommandResult } from "../shared/types/session";
import { LOAD_COMMAND, STATUS_COMMAND, type EngineId, type EngineStatus } from "../shared/types/engine";

export type { EngineId };

/** Thrown by `loadEngineModel` / `ensureEngineModel`: the backend's `CommandResult` error. */
export class EngineLoadError extends Error {
    code: string;
    constructor(code: string, message: string) {
        super(message);
        this.name = "EngineLoadError";
        this.code = code;
    }
}

/** Whether `modelId` is the model currently loaded for `engine`. */
export async function isEngineModelLoaded(engine: EngineId, modelId: string): Promise<boolean> {
    if (engine === "whisper") {
        const loaded = ((await invoke<string | null>(STATUS_COMMAND.whisper)) ?? "").trim();
        return loaded !== "" && loaded === modelId;
    }
    const status = await invoke<EngineStatus>(STATUS_COMMAND[engine]);
    return status.loaded && status.model_id === modelId;
}

/**
 * Loads `modelId` for `engine` (unloading the other engines; see
 * speech/commands/models.rs). Throws an `EngineLoadError` when the backend reports a
 * failure, so callers can map `code` to a notice.
 */
export async function loadEngineModel(engine: EngineId, modelId: string, useGpu: boolean): Promise<string> {
    const result = await invoke<CommandResult<string>>(LOAD_COMMAND[engine], { modelId, useGpu });
    if (!result.ok) {
        throw new EngineLoadError(
            result.error?.code ?? "model_load_failed",
            result.error?.message ?? `Failed to load ${engine} model`,
        );
    }
    return result.data ?? "";
}

/**
 * Makes sure `modelId` is loaded for `engine`, loading it only when needed.
 * Returns "already" when nothing had to be done and "loaded" after a load.
 * `onLoading` runs just before a load starts (for status messages).
 */
export async function ensureEngineModel(
    engine: EngineId,
    modelId: string,
    useGpu: boolean,
    onLoading?: () => void,
): Promise<"already" | "loaded"> {
    if (await isEngineModelLoaded(engine, modelId)) return "already";
    onLoading?.();
    await loadEngineModel(engine, modelId, useGpu);
    return "loaded";
}
