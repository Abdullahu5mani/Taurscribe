import { test } from 'node:test';
import assert from 'node:assert/strict';
import { pcm16 } from './wav.mjs';
function wav() {
  const b=Buffer.alloc(48); b.write('RIFF'); b.writeUInt32LE(40,4); b.write('WAVEfmt ',8); b.writeUInt32LE(16,16);
  b.writeUInt16LE(1,20); b.writeUInt16LE(1,22); b.writeUInt32LE(16000,24); b.writeUInt16LE(16,34);
  b.write('data',36); b.writeUInt32LE(4,40); b.writeInt16LE(-32768,44); b.writeInt16LE(32767,46); return b;
}
test('reads a sliced Buffer without publishing unrelated slab memory',()=>{
  const slab=Buffer.concat([Buffer.alloc(17,123),wav(),Buffer.alloc(29,123)]);
  assert.deepEqual([...pcm16(slab.subarray(17,65)).samples],[-32768,32767]);
});
test('rejects truncated and unsupported audio instead of padding a false success',()=>{
  assert.throws(()=>pcm16(wav().subarray(0,47)),/Truncated/);
  const b=wav(); b.writeUInt16LE(32,34); assert.throws(()=>pcm16(b),/PCM16/);
});
