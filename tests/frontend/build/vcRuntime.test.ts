import { afterAll, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "fs";
import { tmpdir } from "os";
import { join } from "path";
import { findVcRuntime, VC_RUNTIME_DLLS } from "../../../scripts/vc-runtime";

const root = mkdtempSync(join(tmpdir(), "vc-runtime-"));
afterAll(() => rmSync(root, { recursive: true, force: true }));

function redist(version: string, arch: string, dlls: string[]) {
  const dir = join(root, version, arch, "Microsoft.VC143.CRT");
  mkdirSync(dir, { recursive: true });
  for (const dll of dlls) writeFileSync(join(dir, dll), "");
  return join(root, version);
}

test("the installer takes the newest complete C++ runtime for its processor", () => {
  const old = redist("14.9.100", "x64", VC_RUNTIME_DLLS);
  const good = redist("14.44.35112", "x64", VC_RUNTIME_DLLS);
  const partial = redist("14.50.1", "x64", ["msvcp140.dll"]);
  const notAVersion = redist("v143", "x64", []);
  expect(findVcRuntime([old, partial, notAVersion, good], "x64")).toBe(join(good, "x64", "Microsoft.VC143.CRT"));
  expect(findVcRuntime([good], "arm64")).toBeNull();
  expect(findVcRuntime([], "x64")).toBeNull();
});
