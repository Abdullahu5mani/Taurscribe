import { expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "fs";
import { tmpdir } from "os";
import { join } from "path";
import { cmakeDefines, dropStaleWhisperBuilds, hasWhisperGgml, nativeSearchFlags, withLargeReads } from "../../../scripts/ggml-stack";

test("native archive search paths with spaces remain one rustc argument", () => {
  const flags = nativeSearchFlags("/Volumes/ExternalSSD/Code Projects/lib",
    ["-C", "link-arg=-mmacosx-version-min=14.0"], "-C debuginfo=1");
  expect(flags.split("\x1f")).toEqual([
    "-C", "link-arg=-mmacosx-version-min=14.0", "-C", "debuginfo=1",
    "-L", "native=/Volumes/ExternalSSD/Code Projects/lib",
  ]);
});

test("nested build invocations preserve encoded flags without duplicate search paths", () => {
  const first = nativeSearchFlags("/project with spaces/lib", ["-lc++"]);
  expect(nativeSearchFlags("/project with spaces/lib", ["-lc++"],
    "-C debuginfo=1", "-C opt-level=2", first)).toBe(first);
});

test("explicit RUSTFLAGS retain Cargo precedence over target configuration", () => {
  expect(nativeSearchFlags("/lib", ["-lc++"], "-C debuginfo=1", "-C opt-level=2")
    .split("\x1f")).toEqual(["-C", "opt-level=2", "-L", "native=/lib"]);
});

test("an explicitly empty encoded flag list does not create an empty rustc argument", () => {
  expect(nativeSearchFlags("/lib", ["-lc++"], undefined, undefined, "")
    .split("\x1f")).toEqual(["-L", "native=/lib"]);
});

test("Windows and Linux builds do not depend on the building machine's processor", () => {
  for (const target of ["x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc", "x86_64-unknown-linux-gnu"]) {
    expect(cmakeDefines(["gpu-vulkan"], target)).toContain("-DGGML_NATIVE=OFF");
  }
});

function fakeBuild(profile: string, hash: string, linkSearches: string[]) {
  const build = join(profile, "build", `whisper-rs-sys-${hash}`);
  mkdirSync(join(build, "out"), { recursive: true });
  mkdirSync(join(profile, ".fingerprint", `whisper-rs-sys-${hash}`), { recursive: true });
  writeFileSync(join(build, "output"), linkSearches.map((p) => `cargo:rustc-link-search=${p}`).join("\r\n") + "\r\ncargo:rustc-link-lib=static=whisper\r\n");
  return build;
}

test("a cached whisper-rs-sys build with its own ggml is removed so Cargo rebuilds it", () => {
  const target = mkdtempSync(join(tmpdir(), "ggml-stack-"));
  try {
    const release = join(target, "release");
    const own = fakeBuild(release, "976985ad4e5b8d9c", [
      String.raw`C:\t\relnv\release\build\whisper-rs-sys-976985ad4e5b8d9c\out\build`,
      String.raw`C:\t\relnv\release\build\whisper-rs-sys-976985ad4e5b8d9c\out\build\ggml`,
    ]);
    const shared = fakeBuild(release, "12e599a3ab0c6aa2", [
      String.raw`C:\t\relnv\release\build\whisper-rs-sys-12e599a3ab0c6aa2\out\build\src`,
    ]);
    const crossOwn = fakeBuild(join(target, "aarch64-apple-darwin", "debug"), "0a45c5e5f094c9ca", [
      "/x/target/aarch64-apple-darwin/debug/build/whisper-rs-sys-0a45c5e5f094c9ca/out/build/ggml",
    ]);
    expect(dropStaleWhisperBuilds(target).sort()).toEqual([crossOwn, own].sort());
    expect(existsSync(own)).toBe(false);
    expect(existsSync(join(release, ".fingerprint", "whisper-rs-sys-976985ad4e5b8d9c"))).toBe(false);
    expect(existsSync(shared)).toBe(true);
    expect(existsSync(join(release, ".fingerprint", "whisper-rs-sys-12e599a3ab0c6aa2"))).toBe(true);
    expect(dropStaleWhisperBuilds(target)).toEqual([]);
    expect(dropStaleWhisperBuilds(join(target, "missing"))).toEqual([]);
  } finally {
    rmSync(target, { recursive: true, force: true });
  }
});

test("a binary built with whisper.cpp's own ggml is recognised by its assert paths", () => {
  const dir = mkdtempSync(join(tmpdir(), "ggml-bin-"));
  try {
    const mixed = join(dir, "mixed.exe"), shared = join(dir, "shared"), mac = join(dir, "mac");
    writeFileSync(mixed, Buffer.concat([Buffer.from([0, 1, 2]), Buffer.from(String.raw`C:\t\relnv\release\build\whisper-rs-sys-9\out\whisper.cpp\ggml\src\ggml.c`), Buffer.from([0])]));
    writeFileSync(shared, "\0/Users/a/.cargo/git/checkouts/transcribe.cpp-1/b893ed2/ggml/src/ggml.c\0/x/out/whisper.cpp/src/whisper.cpp\0");
    writeFileSync(mac, "\0/x/out/whisper.cpp/ggml/src/ggml.c\0");
    expect(hasWhisperGgml(mixed)).toBe(true);
    expect(hasWhisperGgml(shared)).toBe(false);
    expect(hasWhisperGgml(mac)).toBe(true);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the Windows build hands its environment to every command it starts", () => {
  // Bun on Windows ignores later process.env changes in child processes unless
  // `env` is passed, so the ggml stack settings never reached cargo.
  const source = require("fs").readFileSync(join(import.meta.dir, "../../../scripts/build-windows.ts"), "utf8") as string;
  const afterStack = source.slice(source.indexOf("ggmlStackEnv(features"));
  const calls = [...afterStack.matchAll(/spawnSync\(\s*"(cargo|bunx|powershell\.exe)"[\s\S]*?\}\s*\)/g)];
  expect(calls.length).toBeGreaterThanOrEqual(4);
  for (const call of calls) expect(call[0]).toContain("env: process.env");
});

test("Windows ARM64 builds the shared ggml for ARM, not for the PC building it", () => {
  const arm = cmakeDefines([], "aarch64-pc-windows-msvc");
  expect(arm).toContain("-DCMAKE_SYSTEM_PROCESSOR=ARM64");
  expect(arm).toContain("-DCMAKE_C_COMPILER_TARGET=aarch64-pc-windows-msvc");
  expect(arm).toContain("-DCMAKE_CXX_COMPILER=clang-cl");
  expect(cmakeDefines([], "x86_64-pc-windows-msvc").join(" ")).not.toContain("ARM64");
});

test("every Windows target uses the shared ggml", () => {
  // The ARM64 build once skipped it: two ggmls in one exe crashed the app at startup.
  const source = require("fs").readFileSync(join(import.meta.dir, "../../../scripts/build-windows.ts"), "utf8") as string;
  const guard = /if \(([^\n]*)\) \{\n  Object\.assign\(process\.env, ggmlStackEnv\(/.exec(source);
  expect(guard?.[1]).toBe("!bundleOnly");
});

test("the weight loader reads large pieces, and a changed source stops the build", () => {
  const reader = "std::ifstream fin(path_from_utf8(path), std::ios::binary);";
  const source = `#include <cstring>\nnamespace transcribe::load_common {\nvoid other() { ${reader} }\n`
    + `transcribe_status stream_tensor_data(\n) { ${reader} }\n}\n`;
  const patched = withLargeReads(source);
  expect(patched).toContain("#include <filesystem>");
  expect(patched).toContain("std::fread(out, 1, want, file_)");
  // Only the weight reader changes.
  expect(patched.split(reader).length).toBe(2);
  expect(patched.split("WeightFile fin(path_from_utf8(path));").length).toBe(2);
  expect(() => withLargeReads(source.replace("stream_tensor_data", "renamed"))).toThrow("weight loader changed");
  expect(() => withLargeReads(source.replace(/std::ifstream fin/g, "Reader fin"))).toThrow("weight loader changed");
});
