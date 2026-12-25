// Settings are read and written with string keys in many files. Every literal
// key must be one of SETTING_KEYS (src/settings/store.ts), so a typo cannot quietly
// save a setting under a second name.
import { expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "fs";
import { join } from "path";

const ROOT = join(import.meta.dir, "../../..");
const { SETTING_KEYS } = await import("../../../src/settings/store");

function files(dir: string): string[] {
    return readdirSync(dir).flatMap((name) => {
        const path = join(dir, name);
        if (statSync(path).isDirectory()) return name === "dev" ? [] : files(path);
        return /\.(ts|tsx)$/.test(name) ? [path] : [];
    });
}

const STORE_CALL = /\b(?:store|loadedStore|storeRef\.current|settingsStoreRef\.current)\.(?:get|set|delete|has)(?:<[^(]*>)?\(\s*["']([a-z0-9_]+)["']/g;
const SNAPSHOT_READ = /\bsaved<[^(]*>\(\s*["']([a-z0-9_]+)["']/g;

test("every settings key used in the code is a known setting", () => {
    const known = new Set<string>(SETTING_KEYS);
    const used = new Map<string, string>();
    for (const path of files(join(ROOT, "src"))) {
        const text = readFileSync(path, "utf8");
        for (const pattern of [STORE_CALL, SNAPSHOT_READ]) {
            for (const match of text.matchAll(pattern)) used.set(match[1], path.slice(ROOT.length + 1));
        }
    }
    expect(used.size).toBeGreaterThan(20);
    const unknown = [...used].filter(([key]) => !known.has(key)).map(([key, where]) => `${key} (${where})`);
    expect(unknown).toEqual([]);
});

test("the settings key list has no duplicates", () => {
    expect(new Set(SETTING_KEYS).size).toBe(SETTING_KEYS.length);
});
