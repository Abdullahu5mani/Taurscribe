import http from 'node:http';
import { readFileSync, appendFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { randomUUID } from 'node:crypto';
import { AccessToken, RoomServiceClient } from 'livekit-server-sdk';
import { Room, AudioSource, LocalAudioTrack, AudioFrame, TrackPublishOptions, TrackSource, dispose } from '@livekit/rtc-node';
import { pcm16 } from './wav.mjs';

const base = path.dirname(fileURLToPath(import.meta.url));
const port = Number(process.env.LAB_PORT || 8998), rtcPort = Number(process.env.LAB_RTC_PORT || 7880);
const key = process.env.LAB_API_KEY, secret = process.env.LAB_API_SECRET, token = process.env.LAB_CONTROL_TOKEN;
if (!key || !secret || !token) throw Error('LAB_API_KEY, LAB_API_SECRET and LAB_CONTROL_TOKEN required');
const roomName = 'taurscribe-lab';
const rooms = new RoomServiceClient(`http://127.0.0.1:${rtcPort}`, key, secret);
const active = new Set(), events = [];
function event(type, data = {}) {
  const row = { type, utc_ms: Date.now(), monotonic_ns: process.hrtime.bigint().toString(), ...data };
  events.push(row);
  if (events.length > 10000) events.shift();
  if (process.env.LAB_EVENT_LOG) appendFileSync(process.env.LAB_EVENT_LOG, JSON.stringify(row) + '\n');
}
async function access(identity, publish) {
  const t = new AccessToken(key, secret, { identity, ttl: '1h' });
  t.addGrant({ roomJoin: true, room: roomName, canPublish: publish, canSubscribe: true });
  return t.toJwt();
}
async function publish(body) {
  if (!body.prime && !/^\d\d[a-z]?_[a-z0-9_]+\.wav$/.test(body.clip || '')) throw Error('Unknown fixture name');
  const gain = body.gain ?? 1;
  if (!Number.isFinite(gain) || gain < 0 || gain > 1) throw Error('gain must be between 0 and 1');
  const wav = body.prime ? {rate:16000,channels:1,seconds:10,samples:new Int16Array(160000)}
    : pcm16(readFileSync(path.join(base, '..', 'audio', body.clip)));
  const identity = `scripted-${randomUUID()}`, room = new Room();
  active.add(room);
  let source, track;
  try {
    await room.connect(`ws://127.0.0.1:${rtcPort}`, await access(identity, true));
    event('publisher_joined', { identity, clip: body.clip });
    source = new AudioSource(wav.rate, wav.channels, 200);
    track = LocalAudioTrack.createAudioTrack('fixture', source);
    const options = new TrackPublishOptions(); options.source = TrackSource.SOURCE_MICROPHONE;
    await room.localParticipant.publishTrack(track, options);
    // Give subscriptions time to arrive; log both membership and browser receipt.
    await new Promise(resolve => setTimeout(resolve, 700));
    event('audio_start', { identity, clip: body.clip, seconds: wav.seconds, gain });
    const size = wav.rate / 100 * wav.channels;
    for (let at = 0; at < wav.samples.length; at += size) {
      const samples = new Int16Array(size);
      const end = Math.min(size, wav.samples.length - at);
      for (let i = 0; i < end; i++) samples[i] = Math.round(wav.samples[at + i] * gain);
      await source.captureFrame(new AudioFrame(samples, wav.rate, wav.channels, size / wav.channels));
    }
    await source.waitForPlayout();
    event('audio_end', { identity, clip: body.clip });
    await new Promise(resolve => setTimeout(resolve, 500));
    return { identity, seconds: wav.seconds };
  } finally {
    await room.disconnect();
    await track?.close(); await source?.close(); active.delete(room);
    event('publisher_left', { identity });
  }
}
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, `http://127.0.0.1:${port}`);
  const authenticated = req.headers.authorization === `Bearer ${token}` || url.searchParams.get('token') === token;
  function json(status, value) { res.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' }); res.end(JSON.stringify(value)); }
  if (!authenticated) return json(401, { error: 'Authentication required' });
  try {
    if (req.method === 'GET' && url.pathname === '/meeting') {
      res.writeHead(200, { 'Content-Type': 'text/html', 'Cache-Control': 'no-store', 'Referrer-Policy': 'no-referrer' });
      return res.end(readFileSync(path.join(base, 'meeting.html')));
    }
    if (req.method === 'GET' && url.pathname === '/client.js') {
      res.writeHead(200, { 'Content-Type': 'text/javascript' });
      return res.end(readFileSync(path.join(base, 'node_modules/livekit-client/dist/livekit-client.umd.js')));
    }
    if (req.method === 'GET' && url.pathname === '/health') return json(200, { ok: true, provider: 'local_lab' });
    if (req.method === 'GET' && url.pathname === '/token') return json(200, { token: await access('browser-host', false), url: `ws://127.0.0.1:${rtcPort}` });
    if (req.method === 'GET' && url.pathname === '/state') return json(200, { participants: await rooms.listParticipants(roomName), events });
    if (req.method === 'POST' && url.pathname === '/publish') {
      let body = ''; for await (const chunk of req) { body += chunk; if (body.length > 4096) throw Error('Request too large'); }
      return json(200, await publish(JSON.parse(body)));
    }
    json(404, { error: 'Unknown route' });
  } catch (error) { event('error', { message: String(error) }); json(500, { error: String(error) }); }
});
server.listen(port, '127.0.0.1', () => event('listening', { port, rtcPort }));
async function shutdown() {
  server.close();
  for (const room of active) await room.disconnect();
  await dispose(); process.exit(0);
}
process.on('SIGTERM', shutdown); process.on('SIGINT', shutdown);
