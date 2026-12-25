// The frontend and the Rust backend name commands and events with string
// literals on both sides. These checks read both sources so a typo or a
// removed command fails here instead of at runtime.
import { expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "fs";
import { join } from "path";
import ts from "typescript";

const ROOT = join(import.meta.dir, "../../..");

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

function commandLiterals(expr: ts.Expression | undefined): string[] {
    if (!expr) return [];
    if (ts.isStringLiteral(expr) || ts.isNoSubstitutionTemplateLiteral(expr)) return [expr.text];
    if (ts.isParenthesizedExpression(expr) || ts.isAsExpression(expr) || ts.isNonNullExpression(expr) || ts.isSatisfiesExpression(expr)) {
        return commandLiterals(expr.expression);
    }
    if (ts.isConditionalExpression(expr)) return [...commandLiterals(expr.whenTrue), ...commandLiterals(expr.whenFalse)];
    if (ts.isBinaryExpression(expr) && (expr.operatorToken.kind === ts.SyntaxKind.BarBarToken || expr.operatorToken.kind === ts.SyntaxKind.QuestionQuestionToken)) {
        return [...commandLiterals(expr.left), ...commandLiterals(expr.right)];
    }
    return [];
}

/** Collects command names passed to `invoke(...)` (including ternaries) and same-file `invoke(param, ...)` helpers. */
function invokedCommandsInSource(path: string, text: string): string[] {
    const source = ts.createSourceFile(path, text, ts.ScriptTarget.Latest, false, path.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
    const helpers = new Map<string, Set<number>>();
    const found: string[] = [];

    const recordHelpers = (node: ts.Node) => {
        let name: string | undefined;
        let fn: ts.FunctionLikeDeclaration | undefined;
        if (ts.isFunctionDeclaration(node) && node.name && node.body) {
            name = node.name.text;
            fn = node;
        } else if (
            ts.isVariableDeclaration(node) &&
            ts.isIdentifier(node.name) &&
            node.initializer &&
            (ts.isArrowFunction(node.initializer) || ts.isFunctionExpression(node.initializer))
        ) {
            name = node.name.text;
            fn = node.initializer;
        }
        if (name && fn?.body) {
            const paramIndex = new Map<string, number>();
            fn.parameters.forEach((param, index) => {
                if (ts.isIdentifier(param.name)) paramIndex.set(param.name.text, index);
            });
            if (paramIndex.size > 0) {
                const scanBody = (child: ts.Node, shadowed: Set<string>) => {
                    if (ts.isCallExpression(child) && ts.isIdentifier(child.expression) && child.expression.text === "invoke") {
                        const first = child.arguments[0];
                        if (first && ts.isIdentifier(first) && !shadowed.has(first.text)) {
                            const index = paramIndex.get(first.text);
                            if (index !== undefined) {
                                const indices = helpers.get(name!) ?? new Set<number>();
                                indices.add(index);
                                helpers.set(name!, indices);
                            }
                        }
                    }
                    if (ts.isFunctionLike(child)) {
                        const nextShadowed = new Set(shadowed);
                        for (const param of child.parameters) {
                            if (ts.isIdentifier(param.name)) nextShadowed.add(param.name.text);
                        }
                        ts.forEachChild(child, (grandchild) => scanBody(grandchild, nextShadowed));
                        return;
                    }
                    ts.forEachChild(child, (grandchild) => scanBody(grandchild, shadowed));
                };
                scanBody(fn.body, new Set());
            }
        }
        ts.forEachChild(node, recordHelpers);
    };
    recordHelpers(source);

    const collectCalls = (node: ts.Node) => {
        if (ts.isCallExpression(node) && ts.isIdentifier(node.expression)) {
            const callee = node.expression.text;
            if (callee === "invoke") {
                found.push(...commandLiterals(node.arguments[0]));
            } else {
                const indices = helpers.get(callee);
                if (indices) {
                    for (const index of indices) found.push(...commandLiterals(node.arguments[index]));
                }
            }
        }
        ts.forEachChild(node, collectCalls);
    };
    collectCalls(source);
    return found;
}

function invokedCommands(): Map<string, string[]> {
    const found = new Map<string, string[]>();
    for (const { path, text } of frontend) {
        const rel = path.slice(ROOT.length + 1);
        for (const name of invokedCommandsInSource(path, text)) {
            const where = found.get(name) ?? [];
            where.push(rel);
            found.set(name, where);
        }
    }
    return found;
}

test("every command the frontend invokes is registered in lib.rs", () => {
    const registered = registeredCommands();
    expect(registered.size).toBeGreaterThan(100);
    const invoked = invokedCommands();
    expect(invoked.size).toBeGreaterThan(100);
    const missing = [...invoked].filter(([name]) => !registered.has(name)).map(([name, where]) => `${name} (${where.join(", ")})`);
    expect(missing).toEqual([]);
});

test("command scan captures toggle ternaries and same-file invoke helpers without args noise", () => {
    const sample = `
        const mutate = async (command: string, args: Record<string, unknown>) => invoke(command, args);
        const toggle = (on: boolean) => invoke<void>(on ? "start_cmd" : "stop_cmd", { mode: "dual_channel" });
        mutate("add_bookmark", { kind: "ignored_arg" });
        mutate(ok ? "enable_sync" : "disable_sync", {});
    `;
    expect(invokedCommandsInSource("sample.ts", sample)).toEqual([
        "start_cmd", "stop_cmd", "add_bookmark", "enable_sync", "disable_sync",
    ]);
});

const { EVENTS } = await import("../../../src/events");
const rustEvents = new Map(
    [...readFileSync(join(ROOT, "src-tauri/src/app/events.rs"), "utf8").matchAll(/pub const ([A-Z0-9_]+): &str = "([^"]+)";/g)]
        .map((m) => [m[2], m[1]] as const),
);

test("the frontend and the backend list the same event names", () => {
    expect(rustEvents.size).toBeGreaterThan(20);
    expect([...Object.values(EVENTS)].sort()).toEqual([...rustEvents.keys()].sort());
});

test("every listed event is sent from somewhere, and every name the frontend uses is listed", () => {
    const rustUses = rust.replace(readFileSync(join(ROOT, "src-tauri/src/app/events.rs"), "utf8"), "");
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
