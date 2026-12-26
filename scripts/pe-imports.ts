import { readFileSync } from "fs";

/** The DLLs Windows must find before it can load this exe or DLL. Delay-loaded ones are not listed. */
export function startupImports(file: string): string[] {
  const b = readFileSync(file);
  const pe = b.readUInt32LE(0x3c);
  if (b.toString("latin1", pe, pe + 4) !== "PE\0\0") throw new Error(`${file} is not a Windows program`);
  const optional = pe + 24;
  if (b.readUInt16LE(optional) !== 0x20b) throw new Error(`${file} is not a 64-bit program`);
  const importTable = b.readUInt32LE(optional + 112 + 8); // Data directory 1.
  if (importTable === 0) return [];
  const sections = optional + b.readUInt16LE(pe + 20);
  const count = b.readUInt16LE(pe + 6);
  const offset = (address: number) => {
    for (let s = sections; s < sections + count * 40; s += 40) {
      const start = b.readUInt32LE(s + 12);
      if (address >= start && address < start + b.readUInt32LE(s + 16)) return address - start + b.readUInt32LE(s + 20);
    }
    throw new Error(`${file}: address ${address} is in no section`);
  };
  const names: string[] = [];
  // 20-byte entries until one without a name.
  for (let entry = offset(importTable); b.readUInt32LE(entry + 12) !== 0; entry += 20) {
    const name = offset(b.readUInt32LE(entry + 12));
    names.push(b.toString("latin1", name, b.indexOf(0, name)));
  }
  return names;
}
