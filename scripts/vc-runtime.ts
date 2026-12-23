import { existsSync, readdirSync } from "fs";
import { join } from "path";
import { spawnSync } from "child_process";

/**
 * Microsoft's C++ runtime. The app and llama.cpp link it, and Windows does not
 * include it: without these files the installed app stops at "MSVCP140_1.dll
 * was not found" on a PC where no other program brought them. They are
 * redistributable next to an app under the Visual Studio license.
 */
export const VC_RUNTIME_DLLS = ["msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll", "vcruntime140_1.dll"];

/** The newest `Microsoft.VC*.CRT` folder holding all of them, in `<VC>\Redist\MSVC\<version>` folders. */
export function findVcRuntime(versionDirs: string[], arch: "x64" | "arm64"): string | null {
  const version = (dir: string) => (/(\d+)\.(\d+)\.(\d+)[\\/]?$/.exec(dir)?.slice(1) ?? ["0", "0", "0"]).map(Number);
  const newestFirst = [...versionDirs].sort((a, b) => {
    const [x, y] = [version(a), version(b)];
    return y[0] - x[0] || y[1] - x[1] || y[2] - x[2];
  });
  for (const dir of newestFirst) {
    const base = join(dir, arch);
    if (!existsSync(base)) continue;
    for (const crt of readdirSync(base).filter((name) => /^Microsoft\.VC\d+\.CRT$/i.test(name))) {
      if (VC_RUNTIME_DLLS.every((dll) => existsSync(join(base, crt, dll)))) return join(base, crt);
    }
  }
  return null;
}

/** Redist version folders of the active developer prompt, then of every installed Visual Studio. */
export function vcRedistVersionDirs(): string[] {
  const dirs = process.env.VCToolsRedistDir ? [process.env.VCToolsRedistDir] : [];
  const vswhere = join(process.env["ProgramFiles(x86)"] ?? "C:\\Program Files (x86)",
    "Microsoft Visual Studio", "Installer", "vswhere.exe");
  if (!existsSync(vswhere)) return dirs;
  const found = spawnSync(vswhere, ["-all", "-products", "*", "-property", "installationPath"], { encoding: "utf8" });
  for (const install of (found.stdout ?? "").split(/\r?\n/).filter(Boolean)) {
    const root = join(install.trim(), "VC", "Redist", "MSVC");
    if (existsSync(root)) dirs.push(...readdirSync(root).map((name) => join(root, name)));
  }
  return dirs;
}
