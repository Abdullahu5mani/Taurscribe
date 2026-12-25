// Copy buttons go through the app (copy_text_to_clipboard), never the
// WebView's navigator.clipboard, which the macOS and Windows WebViews can refuse.
import { expect, mock, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const calls: { cmd: string; args: unknown }[] = [];
let fail: Error | null = null;
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string, args?: unknown) => {
        calls.push({ cmd, args });
        if (fail) throw fail;
        return null;
    },
}));
const { copyText } = await import("../../../src/shared/clipboard");

test("copyText sends the exact text to the app's clipboard command", async () => {
    const text = "  line one\nline two — ünïcode 👍  ";
    await copyText(text);
    expect(calls).toEqual([{ cmd: "copy_text_to_clipboard", args: { text } }]);
});

test("a refused copy rejects, so a button can say it failed", async () => {
    fail = new Error("clipboard busy");
    await expect(copyText("x")).rejects.toThrow("clipboard busy");
    fail = null;
});

const root = join(import.meta.dir, "..", "..", "..");
const sources = (dir: string): string[] => readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return name === "dev" ? [] : sources(path);
    return /\.(ts|tsx)$/.test(name) ? [path] : [];
});
const code = (text: string) => text.replace(/\/\*[\s\S]*?\*\//g, "").replace(/(^|[^:])\/\/.*$/gm, "$1");

test("no app code outside the dev preview uses navigator.clipboard", () => {
    const offenders = sources(join(root, "src")).filter((file) => /navigator\s*\.\s*clipboard/.test(code(readFileSync(file, "utf8"))));
    expect(offenders.map((f) => relative(root, f))).toEqual([]);
});
