import { expect, test } from "bun:test";
import { mkdtempSync, writeFileSync } from "fs";
import { tmpdir } from "os";
import { join } from "path";
import { startupImports } from "../../../scripts/pe-imports";

/** A 64-bit DLL with one section that holds only an import table. */
function dll(imports: string[]): string {
  const b = Buffer.alloc(0x600);
  const pe = 0x80, optional = pe + 24, section = optional + 240, at = 0x1000, raw = 0x200;
  b.write("MZ", 0, "latin1");
  b.writeUInt32LE(pe, 0x3c);
  b.write("PE\0\0", pe, "latin1");
  b.writeUInt16LE(1, pe + 6);
  b.writeUInt16LE(240, pe + 20);
  b.writeUInt16LE(0x20b, optional);
  b.writeUInt32LE(imports.length ? at : 0, optional + 120);
  b.writeUInt32LE(at, section + 12);
  b.writeUInt32LE(0x400, section + 16);
  b.writeUInt32LE(raw, section + 20);
  imports.forEach((name, i) => {
    b.writeUInt32LE(at + 0x200 + i * 32, raw + i * 20 + 12);
    b.write(name, raw + 0x200 + i * 32, "latin1");
  });
  const file = join(mkdtempSync(join(tmpdir(), "pe-")), "x.dll");
  writeFileSync(file, b);
  return file;
}

test("lists the DLLs a program needs to start", () => {
  expect(startupImports(dll(["KERNEL32.dll", "vulkan-1.dll"]))).toEqual(["KERNEL32.dll", "vulkan-1.dll"]);
  expect(startupImports(dll([]))).toEqual([]);
});

test("refuses a file that is not a Windows program", () => {
  const file = join(mkdtempSync(join(tmpdir(), "pe-")), "x.dll");
  writeFileSync(file, Buffer.alloc(256));
  expect(() => startupImports(file)).toThrow("not a Windows program");
});
