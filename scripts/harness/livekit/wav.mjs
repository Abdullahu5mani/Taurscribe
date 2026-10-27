// Decode only the fixture format we promise to publish; reject truncated WAVs.
export function pcm16(buffer) {
  if (buffer.length < 12 || buffer.toString('ascii', 0, 4) !== 'RIFF' || buffer.toString('ascii', 8, 12) !== 'WAVE') throw Error('Expected RIFF/WAVE');
  let format, data;
  for (let at = 12; at + 8 <= buffer.length;) {
    const size = buffer.readUInt32LE(at + 4), start = at + 8;
    if (start + size > buffer.length) throw Error('Truncated WAV');
    const name = buffer.toString('ascii', at, at + 4);
    if (name === 'fmt ') {
      if (size < 16) throw Error('Invalid WAV format');
      format = { tag: buffer.readUInt16LE(start), channels: buffer.readUInt16LE(start + 2), rate: buffer.readUInt32LE(start + 4), bits: buffer.readUInt16LE(start + 14) };
    }
    if (name === 'data') data = buffer.subarray(start, start + size);
    at = start + size + (size & 1);
  }
  if (!format || !data || format.tag !== 1 || format.bits !== 16 || ![1, 2].includes(format.channels) || ![16000, 24000, 48000].includes(format.rate) || !data.length || data.length % (2 * format.channels)) throw Error('Expected complete PCM16 mono/stereo at 16/24/48 kHz');
  // Buffer.byteOffset is significant: a Node Buffer may share a larger slab.
  const samples = new Int16Array(data.length / 2);
  for (let i = 0; i < samples.length; i++) samples[i] = data.readInt16LE(i * 2);
  return { ...format, samples, seconds: samples.length / format.channels / format.rate };
}
