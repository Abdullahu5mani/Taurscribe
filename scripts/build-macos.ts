#!/usr/bin/env bun
/**
 * macOS build script that creates tauri.macos.conf.json BEFORE tauri build.
 *
 * WHY THIS EXISTS:
 * Tauri loads config (including tauri.macos.conf.json) at the start of
 * "tauri build". The beforeBundleCommand runs too late—tauri.macos.conf.json
 * is created after config load. So when you run "tauri build" directly,
 * the dylib frameworks never get merged and the app crashes with
 * "Library not loaded: @rpath/libggml-base.0.dylib".
 *
 * This script mirrors the CI flow: build binary → run dylibbundler →
 * tauri build. The config exists when tauri build starts.
 *
 * USAGE: bun scripts/build-macos.ts
 * Or: bun run build:macos
 */
import { platform } from "os";
import { existsSync } from "fs";
import { spawnSync } from "child_process";
import { join, dirname } from "path";
import { fileURLToPath } from "url";
import { ggmlStackEnv, hasWhisperGgml } from "./ggml-stack";

if (platform() !== "darwin") {
  console.error("build-macos: This script is for macOS only.");
  process.exit(1);
}

const root = join(dirname(fileURLToPath(import.meta.url)), "..");

const rawArgs = process.argv.slice(2);
let targetTriple = "";
const targetIdx = rawArgs.indexOf("--target");
if (targetIdx !== -1 && rawArgs[targetIdx + 1]) {
  targetTriple = rawArgs[targetIdx + 1];
}

const cargoArgs = ["build", "--release", "--features", "tauri/custom-protocol"];
const tauriArgs = ["run", "tauri", "build"];
if (targetTriple) {
  cargoArgs.push("--target", targetTriple);
  tauriArgs.push("--target", targetTriple);
}

// `--config <json>` merges into tauri.conf.json, e.g. to build the updater's
// package: --config '{"bundle":{"createUpdaterArtifacts":true}}' (needs
// TAURI_SIGNING_PRIVATE_KEY). Given to Cargo as TAURI_CONFIG too, so the
// binary it builds already has it and `tauri build` doesn't rebuild.
const configIdx = rawArgs.indexOf("--config");
const extraConfig = configIdx !== -1 ? rawArgs[configIdx + 1] : undefined;
if (extraConfig) tauriArgs.push("--config", extraConfig);

const buildEnv = {
  ...process.env,
  ...(extraConfig ? { TAURI_CONFIG: extraConfig } : {}),
  ...ggmlStackEnv(null, targetTriple || null),
  CI: "true",
  ...(targetTriple ? { TAURI_BUILD_TARGET: targetTriple } : {}),
};

function run(cmd: string, args: string[], opts?: { cwd?: string; env?: NodeJS.ProcessEnv }) {
  const cwd = opts?.cwd ?? root;
  const r = spawnSync(cmd, args, { stdio: "inherit", cwd, env: opts?.env ?? buildEnv });
  if (r.status !== 0) process.exit(r.status ?? 1);
}

console.log("build-macos: Building frontend...");
run("bun", ["run", "build"]);

console.log(`build-macos: Building Rust binary${targetTriple ? ` for ${targetTriple}` : ""}...`);
run("cargo", cargoArgs, { cwd: join(root, "src-tauri") });
// Two ggml versions in one binary abort transcribe.cpp model loads (scripts/ggml-stack.ts).
const binary = join(root, "src-tauri", "target", ...(targetTriple ? [targetTriple] : []), "release", "taurscribe");
if (hasWhisperGgml(binary)) {
  console.error(`build-macos: ${binary} contains whisper.cpp's own ggml as well as the shared one. Run \`cargo clean -p whisper-rs-sys --release\` and build again.`);
  process.exit(1);
}

console.log("build-macos: Bundling dylibs (dylibbundler)...");
run("bun", ["scripts/bundle-macos-dylibs.ts"], { cwd: root, env: buildEnv });

console.log(`build-macos: Creating app bundle${targetTriple ? ` for ${targetTriple}` : ""}...`);
// CI=true makes create-dmg skip the Finder AppleScript window-styling step
// (--skip-jenkins), which fails in non-interactive or restricted macOS sessions.
run("bun", tauriArgs, { cwd: root, env: buildEnv });

// Core Audio permission requests belong to the signed app bundle. A signed
// executable copied into an unsigned bundle can leave Info.plist unbound.
const appBundle = join(root, "src-tauri", "target", ...(targetTriple ? [targetTriple] : []), "release", "bundle", "macos", "Taurscribe.app");
console.log("build-macos: Verifying app signature and meeting audio permission metadata...");
run("codesign", ["--verify", "--deep", "--strict", appBundle]);
run("plutil", ["-extract", "NSAudioCaptureUsageDescription", "raw", "-o", "/dev/null", join(appBundle, "Contents", "Info.plist")]);


if ((!targetTriple && process.arch === "arm64") || targetTriple.startsWith("aarch64")) {
  const kernels = join(appBundle, "Contents", "Resources", "mlx.metallib");
  if (!existsSync(kernels)) throw new Error("Packaged app is missing MLX GPU kernels: " + kernels);
}
