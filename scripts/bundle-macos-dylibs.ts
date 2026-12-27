#!/usr/bin/env bun
/**
 * Cross-platform wrapper for platform-specific shared library bundling.
 *
 * WHY A WRAPPER:
 * beforeBundleCommand runs on every platform (Windows, Linux, macOS). Shell
 * scripts are platform-specific; this Bun script dispatches to the right one.
 *
 * macOS: dylibbundler finds libllama/libggml dylibs, copies to macos-dylibs/,
 *        rewrites @rpath → @executable_path/../Frameworks in the binary.
 * Linux: patchelf finds libllama/libggml/libonnxruntime .so files, copies to
 *        linux-libs/, rewrites RPATH → $ORIGIN/../lib/Taurscribe/linux-libs in the binary.
 * Windows: handled by scripts/build-windows.ts (not beforeBundleCommand).
 */
import { platform } from "os";
import { spawnSync } from "child_process";
import { join, dirname } from "path";
import { fileURLToPath } from "url";

const scriptDir = dirname(fileURLToPath(import.meta.url));
const cwd = join(scriptDir, "..");

if (platform() === "darwin") {
  const result = spawnSync("bash", [join(scriptDir, "bundle-macos-dylibs.sh")], {
    stdio: "inherit",
    cwd,
  });
  process.exit(result.status ?? 0);
} else if (platform() === "linux") {
  const result = spawnSync("bash", [join(scriptDir, "bundle-linux-solibs.sh")], {
    stdio: "inherit",
    cwd,
  });
  process.exit(result.status ?? 0);
} else {
  // Windows DLL bundling is handled by scripts/build-windows.ts.
  process.exit(0);
}
