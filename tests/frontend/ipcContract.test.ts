// The frontend and the Rust backend name commands and events with string
// literals on both sides. These checks read both sources so a typo or a
// removed command fails here instead of at runtime.
import { expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "fs";
import { join } from "path";

const ROOT = join(import.meta.dir, "../..");

function files(dir: string, ext: RegExp): string[] {
    return readdirSync(dir).flatMap((name) => {
        const path = join(dir, name);
        if (statSync(path).isDirectory()) return name === "dev" ? [] : files(path, ext);
        return ext.test(name) ? [path] : [];
    });
}

const frontend = files(join(ROOT, "src"), /\.(ts|tsx)$/).map((path) => ({ path, text: readFileSync(path, "utf8") }));
const rust = files(join(ROOT, "src-tauri/src"), /\.rs$/).map((path) => readFileSync(path, "utf8")).join("\n");

/** Commands registered with `tauri::generate_handler!`, by function name. */
function registeredCommands(): Set<string> {
    const lib = readFileSync(join(ROOT, "src-tauri/src/lib.rs"), "utf8");
    const start = lib.indexOf("generate_handler![");
    const list = lib.slice(start, lib.indexOf("])", start));
    return new Set([...list.matchAll(/([a-z_][a-z0-9_]*)\s*,?\s*$/gm)].map((m) => m[1]));
}

function literals(pattern: RegExp): Map<string, string[]> {
    const found = new Map<string, string[]>();
    for (const { path, text } of frontend) {
        for (const match of text.matchAll(pattern)) {
            const where = found.get(match[1]) ?? [];
            where.push(path.slice(ROOT.length + 1));
            found.set(match[1], where);
        }
    }
    return found;
}

test("every command the frontend invokes is registered in lib.rs", () => {
    const registered = registeredCommands();
    expect(registered.size).toBeGreaterThan(100);
    const invoked = literals(/invoke(?:<[^(]*>)?\(\s*["']([a-z][a-z0-9_]*)["']/g);
    expect(invoked.size).toBeGreaterThan(100);
    const missing = [...invoked].filter(([name]) => !registered.has(name)).map(([name, where]) => `${name} (${where.join(", ")})`);
    expect(missing).toEqual([]);
});

const { EVENTS } = await import("../../src/events");
const rustEvents = new Map(
    [...readFileSync(join(ROOT, "src-tauri/src/events.rs"), "utf8").matchAll(/pub const ([A-Z0-9_]+): &str = "([^"]+)";/g)]
        .map((m) => [m[2], m[1]] as const),
);

test("the frontend and the backend list the same event names", () => {
    expect(rustEvents.size).toBeGreaterThan(20);
    expect([...Object.values(EVENTS)].sort()).toEqual([...rustEvents.keys()].sort());
});

test("every listed event is sent from somewhere, and every name the frontend uses is listed", () => {
    const rustUses = rust.replace(readFileSync(join(ROOT, "src-tauri/src/events.rs"), "utf8"), "");
    const frontendEmits = new Set(literals(/emit(?:To)?\(\s*EVENTS\.(\w+)/g).keys());
    const unsent = Object.entries(EVENTS)
        .filter(([key, name]) => !rustUses.includes(`events::${rustEvents.get(name)}`) && !frontendEmits.has(key))
        .map(([, name]) => name);
    expect(unsent).toEqual([]);
    const unknown = [...literals(/EVENTS\.(\w+)/g)].filter(([key]) => !(key in EVENTS)).map(([key, where]) => `${key} (${where.join(", ")})`);
    expect(unknown).toEqual([]);
});

test("events are named through EVENTS, not string literals", () => {
    const raw = literals(/(?:listen|once|emit|emitTo)(?:<[^(]*>)?\(\s*["']([a-z][a-z0-9:_-]*)["']/g);
    const stray = [...raw].filter(([name]) => !name.startsWith("tauri://")).map(([name, where]) => `${name} (${where.join(", ")})`);
    expect(stray).toEqual([]);
    const rustRaw = [...rust.matchAll(/\.emit\(\s*"([a-z][a-z0-9:_-]*)"/g)].map((m) => m[1]);
    expect(rustRaw).toEqual([]);
});
