// Saved meetings are relabelled no looser than a floor the backend sets
// (voice_bank.rs); Settings names it under the match slider.
import { expect, test } from "bun:test";
import { readFileSync } from "fs";
import { join } from "path";
import { SAVED_MEETING_MIN_THRESHOLD } from "../../../src/settings/types";

test("Settings names the backend's floor for relabelling saved meetings", () => {
    const rust = readFileSync(join(import.meta.dir, "../../../src-tauri/src/meetings/commands/voice_bank.rs"), "utf8");
    const floor = rust.match(/SAVED_MEETING_MIN_THRESHOLD: f32 = ([\d.]+);/)?.[1];
    expect(SAVED_MEETING_MIN_THRESHOLD).toBe(Number(floor));
});
