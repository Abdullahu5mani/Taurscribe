// The model list in Settings comes from src/models/modelCatalog.json. The Rust
// tests (model_registry.rs, catalog_tests) check every entry can be downloaded;
// these check the frontend reads it as is and names the same speaker models.
import { expect, test } from "bun:test";
import { readFileSync } from "fs";
import { join } from "path";

const ROOT = join(import.meta.dir, "../../..");
const { MODELS, SPEAKER_MODEL_ID, DIARIZATION_MODEL_ID } = await import("../../../src/settings/types");
const catalog = JSON.parse(readFileSync(join(ROOT, "src/models/modelCatalog.json"), "utf8")) as { id: string }[];

test("Settings lists the catalog in order, none downloaded until checked", () => {
    expect(MODELS.map((m) => m.id)).toEqual(catalog.map((m) => m.id));
    expect(MODELS.every((m) => m.downloaded === false)).toBe(true);
});

test("the speaker model ids match the backend's", () => {
    const rust = readFileSync(join(ROOT, "src-tauri/src/speech/commands/model_registry.rs"), "utf8");
    const constant = (name: string) => rust.match(new RegExp(`pub const ${name}: &str = "([^"]+)";`))?.[1];
    expect(SPEAKER_MODEL_ID).toBe(constant("SPEAKER_MODEL_ID")!);
    expect(DIARIZATION_MODEL_ID).toBe(constant("DIARIZATION_MODEL_ID")!);
});
