#!/usr/bin/env bun
/**
 * One ggml for whisper.cpp and transcribe.cpp.
 *
 * whisper-rs and transcribe-cpp each compile their own static ggml, of
 * different versions (whisper.cpp 1.8.2 ships ggml 0.9.4, transcribe.cpp
 * 0.20.2). Both define the same symbols; the Windows and Linux links accept
 * duplicates (/FORCE:MULTIPLE, --allow-multiple-definition, needed for
 * llama.cpp's DLLs), and then keep one definition per symbol — so the app can
 * run a mix of two ggml versions. One such mix crashed in a CUDA kernel
 * ("CUDA error: invalid argument" in softmax.cu on the first Granite run).
 *
 * This script builds transcribe.cpp — the revision pinned in Cargo.lock, with
 * the GPU backends of the chosen features — into an install prefix, and sets:
 *   TRANSCRIBE_DIR           transcribe-cpp-sys links that prefix instead of building
 *   WHISPER_USE_SYSTEM_GGML  whisper-rs builds whisper.cpp against the prefix's ggml
 *   CMAKE_PREFIX_PATH        where whisper.cpp's find_package(ggml) finds it
 *   CARGO_ENCODED_RUSTFLAGS  adds "-L native=<prefix>/lib": whisper-rs-sys bundles
 *                            the static ggml into its rlib when it compiles, so it
 *                            must find the libraries itself. Encoded flags win over
 *                            RUSTFLAGS and .cargo/config.toml, so they carry whichever
 *                            of those Cargo would have used (CI sets RUSTFLAGS).
 * so one ggml serves both. (llama.cpp keeps its own ggml inside its DLLs.)
 *
 *   bun scripts/ggml-stack.ts --features gpu-nvidia,gpu-vulkan [--target <triple>]
 *       prints KEY=VALUE lines;  --github-env appends them to $GITHUB_ENV.
 * scripts/build-windows.ts calls ggmlStackEnv() itself. The prefix is cached
 * under target/ggml-stack/<key> and rebuilt only when its inputs change.
 *
 * macOS has the same conflict: transcribe.cpp models abort in whisper.cpp's
 * older ggml (Qwen3-ASR's unpadded attention mask did, before Cohere replaced it). Enable the matching ggml BLAS backend there too,
 * because whisper-rs links it unconditionally on macOS.
 */

import { appendFileSync, cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "fs";
import { basename, dirname, join } from "path";
import { spawnSync } from "child_process";
import { createHash } from "crypto";

const root = join(import.meta.dir, "..");
const srcTauri = join(root, "src-tauri");

/** Stand-in for a ggml constant whisper.cpp 1.8.2 still uses. ggml no longer
 * needs the attention mask padded; upstream whisper.cpp dropped the padding,
 * and a pad of 1 is the same as none. */
const GGML_COMPAT_SHIM = `
// Taurscribe (scripts/ggml-stack.ts): whisper.cpp 1.8.2 pads its attention mask
// to GGML_KQ_MASK_PAD, which this ggml removed (it no longer needs padding, and
// upstream whisper.cpp dropped it). A pad of 1 is no padding.
#ifndef GGML_KQ_MASK_PAD
#define GGML_KQ_MASK_PAD 1
#endif
`;

/** transcribe.cpp reads weights through std::ifstream, which Microsoft's library
 * turns into 4 KB disk reads: 2.2 GB took 50 s on a laptop short of memory,
 * where Windows can't keep the file cached. fread asks for each 16 MB piece in
 * one read. Only the weight reader changes, and only on Windows. */
const LOADER = join("src", "transcribe-load-common.cpp");
const LOADER_READER = `
// Taurscribe (scripts/ggml-stack.ts): reads each piece of the weights in one go.
class WeightFile {
  public:
    explicit WeightFile(const std::filesystem::path & path) : file_(_wfopen(path.c_str(), L"rbS")), ok_(file_ != nullptr) {}
    ~WeightFile() { if (file_ != nullptr) std::fclose(file_); }
    WeightFile(const WeightFile &) = delete;
    WeightFile & operator=(const WeightFile &) = delete;
    void seekg(std::streamoff at) { ok_ = ok_ && _fseeki64(file_, at, SEEK_SET) == 0; }
    void read(char * out, std::streamsize n) {
        const size_t want = static_cast<size_t>(n);
        ok_ = ok_ && std::fread(out, 1, want, file_) == want;
    }
    bool operator!() const { return !ok_; }

  private:
    std::FILE * file_;
    bool        ok_;
};
`;

/** The weight loader with `WeightFile` in place of std::ifstream. Throws when
 * the source no longer looks as expected, so an update can't drop the fix. */
export function withLargeReads(source: string): string {
  const swap = (text: string, from: string, to: string) => {
    if (!text.includes(from)) throw new Error(`transcribe.cpp's weight loader changed; "${from}" not found`);
    return text.replace(from, to);
  };
  const at = source.indexOf("transcribe_status stream_tensor_data(");
  if (at === -1) throw new Error("transcribe.cpp's weight loader changed; stream_tensor_data not found");
  const head = swap(swap(source.slice(0, at), "#include <cstring>\n", "#include <cstring>\n#include <filesystem>\n"),
    "namespace transcribe::load_common {\n", `namespace transcribe::load_common {\n${LOADER_READER}`);
  return head + swap(source.slice(at), "std::ifstream fin(path_from_utf8(path), std::ios::binary);",
    "WeightFile fin(path_from_utf8(path));");
}

/** A copy of transcribe.cpp's source in `dir` with the patched loader. */
function patchedSource(source: string, dir: string): string {
  rmSync(dir, { recursive: true, force: true });
  const skip = new Set([".git", "samples", "reports", "docs", "bindings"]);
  cpSync(source, dir, { recursive: true, filter: (from) => dirname(from) !== source || !skip.has(basename(from)) });
  writeFileSync(join(dir, LOADER), withLargeReads(readFileSync(join(source, LOADER), "utf8").replace(/\r\n/g, "\n")));
  return dir;
}

function run(cmd: string, args: string[], cwd?: string) {
  console.error(`[ggml-stack] ${cmd} ${args.join(" ")}`);
  // The tool's stdout goes to our stderr: our stdout carries only the KEY=VALUE
  // lines that CI exports, and CMake prints "-- Installing: …" lines.
  const r = spawnSync(cmd, args, { cwd, stdio: ["ignore", 2, "inherit"], shell: process.platform === "win32" });
  if (r.status !== 0) throw new Error(`${cmd} failed (exit ${r.status})`);
}

/** transcribe.cpp's source tree: the git checkout Cargo uses for transcribe-cpp-sys. */
function transcribeSource(target: string | null): { dir: string; rev: string } {
  const args = ["metadata", "--format-version", "1", "--manifest-path", join(srcTauri, "Cargo.toml")];
  if (target) args.push("--filter-platform", target);
  const r = spawnSync("cargo", args, { encoding: "utf8", maxBuffer: 256 * 1024 * 1024, shell: process.platform === "win32" });
  if (r.status !== 0) throw new Error(`cargo metadata failed: ${r.stderr}`);
  const pkg = JSON.parse(r.stdout).packages.find((p: { name: string }) => p.name === "transcribe-cpp-sys");
  if (!pkg) throw new Error("transcribe-cpp-sys is not a dependency");
  // The checkout root (CMakeLists.txt and ggml/) above the crate's Cargo.toml.
  let dir = dirname(pkg.manifest_path);
  while (!(existsSync(join(dir, "CMakeLists.txt")) && existsSync(join(dir, "ggml")))) {
    const up = dirname(dir);
    if (up === dir) throw new Error(`transcribe.cpp sources not found above ${pkg.manifest_path}`);
    dir = up;
  }
  const rev = /rev=([0-9a-f]+)/.exec(pkg.source ?? "")?.[1] ?? /#([0-9a-f]+)$/.exec(pkg.source ?? "")?.[1] ?? "unknown";
  return { dir, rev };
}

/** CMake options for the features, as transcribe-cpp-sys's build.rs sets them. */
export function cmakeDefines(features: string[], target: string): string[] {
  const d = [
    "-DCMAKE_BUILD_TYPE=Release",
    "-DTRANSCRIBE_INSTALL=ON",
    "-DTRANSCRIBE_BUILD_TESTS=OFF",
    "-DTRANSCRIBE_BUILD_EXAMPLES=OFF",
    "-DTRANSCRIBE_BUILD_TOOLS=OFF",
    "-DTRANSCRIBE_BUILD_SHARED=OFF",
    "-DTRANSCRIBE_USE_OPENMP=OFF",
  ];
  if (features.includes("gpu-nvidia")) {
    d.push("-DTRANSCRIBE_CUDA=ON");
    // CMake reads CUDAARCHS, not this variable, so pass it on. Without it ggml
    // builds its whole default list; since ggml 0.6.0 that includes Blackwell
    // FP8 kernels MSVC spent hours on (one compile was stopped after 2 h).
    const arch = process.env.CMAKE_CUDA_ARCHITECTURES?.trim();
    if (arch) d.push(`-DCMAKE_CUDA_ARCHITECTURES=${arch}`);
  }
  if (features.includes("gpu-vulkan")) d.push("-DTRANSCRIBE_VULKAN=ON");
  if (features.includes("gpu-amd")) d.push("-DTRANSCRIBE_HIP=ON");
  if (target === "aarch64-pc-windows-msvc") {
    // Cross-compiled on an x64 PC. ggml doesn't support MSVC for ARM, so clang-cl.
    d.push(
      "-DCMAKE_SYSTEM_NAME=Windows",
      "-DCMAKE_SYSTEM_PROCESSOR=ARM64",
      "-DCMAKE_C_COMPILER=clang-cl",
      "-DCMAKE_CXX_COMPILER=clang-cl",
      `-DCMAKE_C_COMPILER_TARGET=${target}`,
      `-DCMAKE_CXX_COMPILER_TARGET=${target}`,
    );
  }
  if (target.endsWith("apple-darwin")) {
    d.push(
      "-DTRANSCRIBE_METAL=ON",
      "-DGGML_METAL_EMBED_LIBRARY=ON",
      "-DCMAKE_OSX_DEPLOYMENT_TARGET=14.0",
      `-DCMAKE_OSX_ARCHITECTURES=${target.startsWith("aarch64") ? "arm64" : "x86_64"}`,
      `-DCMAKE_PROJECT_ggml_INCLUDE=${join(root, "scripts", "ggml-macos.cmake")}`,
    );
  }
  // By default ggml uses every instruction the building machine has. An
  // installer built on a CPU with AVX-512 then crashes, as soon as it loads a
  // model, on the many PCs without it. OFF is ggml's portable AVX2 baseline.
  if (!target.endsWith("apple-darwin")) d.push("-DGGML_NATIVE=OFF");
  // Same escape hatch transcribe-cpp-sys honours; later options win.
  for (const extra of [process.env.TRANSCRIBE_CMAKE_ARGS, process.env.CMAKE_ARGS]) {
    if (extra) d.push(...extra.split(/\s+/).filter(Boolean));
  }
  return d;
}

export type GgmlStackEnv = Record<string, string>;

/** Cargo splits string rustflags on whitespace; encoded flags preserve checkout
 * paths containing spaces. Preserve the normal Cargo precedence and the target's
 * configured flags when adding the native archive search path. */
export function nativeSearchFlags(
  libDir: string, configured: string[], targetFlags?: string,
  rustflags?: string, encoded?: string,
): string {
  const flags = encoded !== undefined ? encoded.split("\x1f").filter(Boolean)
    : rustflags !== undefined ? rustflags.split(/\s+/).filter(Boolean)
    : [...configured, ...(targetFlags?.split(/\s+/).filter(Boolean) ?? [])];
  const libFlag = `native=${libDir}`;
  if (!flags.some((flag, i) => flag === libFlag && flags[i - 1] === "-L")) {
    flags.push("-L", libFlag);
  }
  return flags.join("\x1f");
}

/** A whisper-rs-sys build-script output that compiled whisper.cpp's own ggml. */
const OWN_GGML = /^cargo:rustc-link-search=.*[\\/]out[\\/]build[\\/]ggml\s*$/m;

/**
 * whisper-rs-sys reads WHISPER_USE_SYSTEM_GGML and CMAKE_PREFIX_PATH but never
 * asks Cargo to watch them, so a build of it made before the shared prefix
 * existed is reused as it is: with whisper.cpp's own older ggml, which then wins
 * symbols at link time. On Windows that aborted every Qwen3-ASR load (since
 * replaced by Cohere) in the old ggml's flash-attention mask assert. Removing such a build and its fingerprint
 * makes Cargo run whisper-rs-sys's build script again, against the prefix.
 * Returns the build directories removed.
 */
export function dropStaleWhisperBuilds(targetDir: string): string[] {
  const removed: string[] = [];
  const dirs = (path: string) => {
    try { return readdirSync(path, { withFileTypes: true }).filter((e) => e.isDirectory()).map((e) => join(path, e.name)); }
    catch { return []; }
  };
  // <target>/<profile>/build and <target>/<triple>/<profile>/build
  const profiles = dirs(targetDir).flatMap((d) => [d, ...dirs(d)]).filter((d) => existsSync(join(d, "build")));
  for (const profile of profiles) {
    for (const build of dirs(join(profile, "build"))) {
      const name = basename(build);
      if (!name.startsWith("whisper-rs-sys-")) continue;
      let output = "";
      try { output = readFileSync(join(build, "output"), "utf8"); } catch { continue; }
      if (!OWN_GGML.test(output)) continue;
      rmSync(join(profile, ".fingerprint", name), { recursive: true, force: true });
      rmSync(build, { recursive: true, force: true });
      removed.push(build);
    }
  }
  return removed;
}

/** True when a built binary contains whisper.cpp's own ggml (its assert paths
 * name whisper.cpp/ggml/src), i.e. the shared prefix was not used for it. */
export function hasWhisperGgml(binary: string): boolean {
  const data = readFileSync(binary);
  return ["whisper.cpp/ggml/src/", "whisper.cpp\\ggml\\src\\"].some((p) => data.includes(p));
}

/** The triple cargo builds for: --target, else the host's. */
function buildTriple(target: string | null): string {
  if (target) return target;
  const r = spawnSync("rustc", ["-vV"], { encoding: "utf8", shell: process.platform === "win32" });
  const host = /^host: (\S+)/m.exec(r.stdout ?? "")?.[1];
  if (!host) throw new Error("could not read the host triple from rustc -vV");
  return host;
}

/** Builds (or reuses) the shared prefix and returns the environment to build with. */
export function ggmlStackEnv(featureList: string | null, target: string | null): GgmlStackEnv {
  const triple = buildTriple(target);
  const features = (featureList ?? "").split(",").map((f) => f.trim()).filter(Boolean).sort();
  const { dir: source, rev } = transcribeSource(target);
  const defines = cmakeDefines(features, triple);
  const windows = triple.includes("windows");
  const key = createHash("sha256")
    .update(JSON.stringify({ rev, defines, target: triple, compat: GGML_COMPAT_SHIM, ...(windows ? { loader: LOADER_READER } : {}),
      macos: triple.endsWith("apple-darwin") ? readFileSync(join(root, "scripts", "ggml-macos.cmake"), "utf8") : "",
      cuda: process.env.CMAKE_CUDA_ARCHITECTURES ?? "", gen: process.env.CMAKE_GENERATOR ?? "" }))
    .digest("hex")
    .slice(0, 16);
  const targetDir = process.env.CARGO_TARGET_DIR || join(srcTauri, "target");
  const prefix = join(targetDir, "ggml-stack", key);
  const stamp = join(prefix, ".built");
  // Windows: build in a short directory; the Vulkan shader generator's nested
  // CMake project overflows MAX_PATH under a deep target dir.
  const build = process.platform === "win32" && process.env.LOCALAPPDATA
    ? join(process.env.LOCALAPPDATA, "tgs", key)
    : join(prefix, "build");

  if (!existsSync(stamp)) {
    console.error(`[ggml-stack] building transcribe.cpp ${rev.slice(0, 8)} (${features.join(",") || "cpu"}) into ${prefix}`);
    mkdirSync(build, { recursive: true });
    run("cmake", ["-S", windows ? patchedSource(source, `${build}-src`) : source, "-B", build, ...defines]);
    run("cmake", ["--build", build, "--config", "Release", "--parallel"]);
    run("cmake", ["--install", build, "--config", "Release", "--prefix", prefix]);
    const header = join(prefix, "include", "ggml.h");
    if (!readFileSync(header, "utf8").includes("GGML_KQ_MASK_PAD")) appendFileSync(header, GGML_COMPAT_SHIM);
    writeFileSync(stamp, JSON.stringify({ rev, features, defines, target }, null, 2));
  } else {
    console.error(`[ggml-stack] reusing ${prefix}`);
  }
  for (const stale of dropStaleWhisperBuilds(targetDir)) {
    console.error(`[ggml-stack] removed ${stale}: it built whisper.cpp's own ggml; Cargo rebuilds it against ${prefix}`);
  }

  // CMake takes ';'-separated lists on every platform; keep what is already
  // there (CI puts SPIRV-Headers on it for transcribe.cpp's Vulkan build).
  const existing = process.env.CMAKE_PREFIX_PATH;
  const flagsVar = `CARGO_TARGET_${triple.toUpperCase().replace(/-/g, "_")}_RUSTFLAGS`;
  // A target-specific variable alone is ignored whenever RUSTFLAGS is set, as it
  // is on CI for Linux and Windows; whisper-rs-sys then can't find ggml.
  const config = Bun.TOML.parse(readFileSync(join(srcTauri, ".cargo", "config.toml"), "utf8")) as {
    target?: Record<string, { rustflags?: string[] }>;
  };
  return {
    TRANSCRIBE_DIR: prefix,
    WHISPER_USE_SYSTEM_GGML: "ON",
    // Keep what is already there; running twice must not drop other entries.
    CMAKE_PREFIX_PATH: !existing ? prefix : existing.split(";").includes(prefix) ? existing : `${prefix};${existing}`,
    CARGO_ENCODED_RUSTFLAGS: nativeSearchFlags(join(prefix, "lib"),
      config.target?.[triple]?.rustflags ?? [], process.env[flagsVar],
      process.env.RUSTFLAGS, process.env.CARGO_ENCODED_RUSTFLAGS),
  };
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const opt = (name: string) => {
    const i = args.indexOf(name);
    return i !== -1 && args[i + 1] ? args[i + 1] : null;
  };
  const env = ggmlStackEnv(opt("--features"), opt("--target"));
  const lines = Object.entries(env).map(([k, v]) => `${k}=${v}`);
  if (args.includes("--github-env")) {
    const file = process.env.GITHUB_ENV;
    if (!file) throw new Error("--github-env needs GITHUB_ENV");
    appendFileSync(file, lines.join("\n") + "\n");
  }
  console.log(lines.join("\n"));
}
