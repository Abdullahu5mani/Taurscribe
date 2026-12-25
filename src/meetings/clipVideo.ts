/**
 * Renders one transcript passage as an MP4: the passage's audio with its words
 * lighting up as they're spoken. Frames are drawn on a canvas and encoded with
 * the webview's WebCodecs encoders (through mediabunny, loaded on demand), so
 * no video tools need to be installed.
 */
import type { TimedWord } from "../shared/types/meetings";
import { formatSeconds } from "../shared/formatTime";
import { wordAt } from "./meetingTimeline";

export const CLIP_WIDTH = 1280;
export const CLIP_HEIGHT = 720;
const FPS = 30;
const MARGIN = 80;
const TEXT_SIZE = 44;
const LINE_HEIGHT = 66;
const LINES_PER_PAGE = 4;
const TEXT_TOP = 236;
const FONT = "'IBM Plex Sans', -apple-system, 'Segoe UI', sans-serif";

const COLORS = {
  background: "#0b0b0c",
  card: "#151517",
  spoken: "#f4f1ec",
  upcoming: "rgba(244, 241, 236, 0.30)",
  current: "#f2a65a",
  currentInk: "#1a1411",
  muted: "rgba(244, 241, 236, 0.55)",
  track: "rgba(244, 241, 236, 0.12)",
};

export interface ClipPassage {
  speaker: string;
  /** The meeting's title, shown under the speaker. */
  title: string;
  /** The clip's range on the meeting timeline. */
  startMs: number;
  endMs: number;
  /** The passage's words, timed on the meeting timeline. */
  words: TimedWord[];
}

/** Breaks the words into lines no wider than `maxWidth`; each line lists word indices. */
export function layoutClipLines(words: string[], measure: (text: string) => number, maxWidth: number): number[][] {
  const lines: number[][] = [];
  const space = measure(" ");
  let line: number[] = [];
  let width = 0;
  words.forEach((word, i) => {
    const w = measure(word);
    if (line.length && width + space + w > maxWidth) {
      lines.push(line);
      line = [];
      width = 0;
    }
    width += (line.length ? space : 0) + w;
    line.push(i);
  });
  if (line.length) lines.push(line);
  return lines;
}

/** How many words have started by `ms`. Words before that count are spoken. */
export function wordsStarted(words: TimedWord[], ms: number): number {
  let n = 0;
  while (n < words.length && words[n].start_ms <= ms) n++;
  return n;
}

/** The word being said at `ms`, or -1 in a pause. Half-open: start_ms <= ms < end_ms. */
export function wordSpoken(words: TimedWord[], ms: number): number {
  return wordAt(words, ms);
}

/** The page (of `perPage` lines) to show: the one holding the latest word started. */
export function clipPage(lines: number[][], started: number, perPage = LINES_PER_PAGE): number {
  if (started <= 0) return 0;
  const line = lines.findIndex(l => l.includes(started - 1));
  return Math.max(0, Math.floor(line / perPage));
}

/** "Sam at 12-04.mp4": a filename safe on every platform. */
export function clipFileName(speaker: string, startMs: number, extension: string): string {
  const s = Math.floor(startMs / 1000);
  const time = s >= 3600
    ? `${Math.floor(s / 3600)}-${String(Math.floor(s / 60) % 60).padStart(2, "0")}-${String(s % 60).padStart(2, "0")}`
    : `${Math.floor(s / 60)}-${String(s % 60).padStart(2, "0")}`;
  const name = Array.from(speaker).filter(c => c >= " " && !'\\/:*?"<>|'.includes(c)).join("").trim().slice(0, 60) || "Passage";
  return `${name} at ${time}.${extension}`;
}

const clock = (ms: number) => formatSeconds(Math.max(0, Math.floor(ms / 1000)));

function initials(name: string) {
  const parts = name.split(/\s+/).filter(Boolean);
  return ((parts[0]?.[0] ?? "?") + (parts.length > 1 ? parts[parts.length - 1][0] : "")).toUpperCase();
}

type Ctx = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;

function roundRect(ctx: Ctx, x: number, y: number, w: number, h: number, r: number) {
  ctx.beginPath();
  ctx.roundRect(x, y, w, h, r);
  ctx.fill();
}

function ellipsize(ctx: Ctx, text: string, maxWidth: number) {
  if (ctx.measureText(text).width <= maxWidth) return text;
  let t = text;
  while (t.length > 1 && ctx.measureText(`${t}…`).width > maxWidth) t = t.slice(0, -1);
  return `${t.trimEnd()}…`;
}

/** Draws the frame at `ms` on the meeting timeline. */
export function drawClipFrame(ctx: Ctx, passage: ClipPassage, lines: number[][], ms: number) {
  const { words } = passage;
  ctx.fillStyle = COLORS.background;
  ctx.fillRect(0, 0, CLIP_WIDTH, CLIP_HEIGHT);
  ctx.fillStyle = COLORS.card;
  roundRect(ctx, 40, 40, CLIP_WIDTH - 80, CLIP_HEIGHT - 80, 28);

  // Who is speaking.
  ctx.fillStyle = COLORS.current;
  ctx.beginPath();
  ctx.arc(MARGIN + 34, 128, 34, 0, Math.PI * 2);
  ctx.fill();
  ctx.fillStyle = COLORS.currentInk;
  ctx.font = `600 24px ${FONT}`;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(initials(passage.speaker), MARGIN + 34, 129);
  ctx.textAlign = "left";
  ctx.textBaseline = "alphabetic";
  ctx.fillStyle = COLORS.spoken;
  ctx.font = `600 30px ${FONT}`;
  ctx.fillText(ellipsize(ctx, passage.speaker, CLIP_WIDTH - 2 * MARGIN - 100), MARGIN + 88, 122);
  ctx.fillStyle = COLORS.muted;
  ctx.font = `400 20px ${FONT}`;
  ctx.fillText(ellipsize(ctx, `${passage.title} · ${clock(passage.startMs)}`, CLIP_WIDTH - 2 * MARGIN - 100), MARGIN + 88, 154);

  // The words: spoken ones bright, the current one marked, the rest dim.
  ctx.font = `500 ${TEXT_SIZE}px ${FONT}`;
  const started = wordsStarted(words, ms);
  const current = wordSpoken(words, ms);
  const page = clipPage(lines, started);
  const space = ctx.measureText(" ").width;
  lines.slice(page * LINES_PER_PAGE, (page + 1) * LINES_PER_PAGE).forEach((line, row) => {
    let x = MARGIN;
    const y = TEXT_TOP + row * LINE_HEIGHT + TEXT_SIZE;
    for (const i of line) {
      const text = words[i].text;
      const w = ctx.measureText(text).width;
      if (i === current) {
        ctx.fillStyle = COLORS.current;
        roundRect(ctx, x - 5, y - TEXT_SIZE + 2, w + 10, TEXT_SIZE + 16, 9);
        ctx.fillStyle = COLORS.currentInk;
      } else ctx.fillStyle = i < started ? COLORS.spoken : COLORS.upcoming;
      ctx.fillText(text, x, y);
      x += w + space;
    }
  });

  // Progress through the clip.
  const span = Math.max(1, passage.endMs - passage.startMs);
  const progress = Math.min(1, Math.max(0, (ms - passage.startMs) / span));
  const barY = CLIP_HEIGHT - 104;
  ctx.fillStyle = COLORS.track;
  roundRect(ctx, MARGIN, barY, CLIP_WIDTH - 2 * MARGIN, 6, 3);
  ctx.fillStyle = COLORS.current;
  roundRect(ctx, MARGIN, barY, Math.max(6, (CLIP_WIDTH - 2 * MARGIN) * progress), 6, 3);
  ctx.fillStyle = COLORS.muted;
  ctx.font = `400 18px ${FONT}`;
  ctx.fillText(`${clock(ms - passage.startMs)} / ${clock(span)}`, MARGIN, barY + 38);
  ctx.textAlign = "right";
  ctx.fillText("Taurscribe", CLIP_WIDTH - MARGIN, barY + 38);
  ctx.textAlign = "left";
}

export class ClipVideoUnsupported extends Error {}

/**
 * Encodes the passage as an MP4 (H.264 video, AAC or Opus audio).
 * `wav` is the passage's audio; `onProgress` gets 0–1.
 */
export async function renderClipVideo(passage: ClipPassage, wav: ArrayBuffer, onProgress?: (fraction: number) => void, signal?: AbortSignal): Promise<Uint8Array> {
  const mb = await import("./mediabunnyClip");
  if (typeof VideoEncoder === "undefined" || !(await mb.canEncodeVideo("avc", { width: CLIP_WIDTH, height: CLIP_HEIGHT })))
    throw new ClipVideoUnsupported("This computer can't make video clips. Save the audio clip instead.");

  // Decode the WAV at its own rate (no resampling).
  const rate = new DataView(wav).getUint32(24, true) || 48000;
  const audio = await new OfflineAudioContext(1, 1, rate).decodeAudioData(wav.slice(0));
  const audioOptions = { numberOfChannels: audio.numberOfChannels, sampleRate: audio.sampleRate };
  const audioCodec = (await mb.canEncodeAudio("aac", audioOptions)) ? "aac"
    : (await mb.canEncodeAudio("opus", audioOptions)) ? "opus" : null;
  if (!audioCodec) throw new ClipVideoUnsupported("This computer can't encode audio for video clips. Save the audio clip instead.");

  await Promise.all([500, 600].map(weight => document.fonts?.load(`${weight} ${TEXT_SIZE}px 'IBM Plex Sans'`)).filter(Boolean));
  const canvas = typeof OffscreenCanvas !== "undefined"
    ? new OffscreenCanvas(CLIP_WIDTH, CLIP_HEIGHT)
    : Object.assign(document.createElement("canvas"), { width: CLIP_WIDTH, height: CLIP_HEIGHT });
  const ctx = canvas.getContext("2d") as Ctx | null;
  if (!ctx) throw new ClipVideoUnsupported("Couldn't draw the video clip.");
  ctx.font = `500 ${TEXT_SIZE}px ${FONT}`;
  const lines = layoutClipLines(passage.words.map(w => w.text), t => ctx.measureText(t).width, CLIP_WIDTH - 2 * MARGIN);

  const output = new mb.Output({ format: new mb.Mp4OutputFormat({ fastStart: "in-memory" }), target: new mb.BufferTarget() });
  const video = new mb.CanvasSource(canvas, { codec: "avc", quality: mb.QUALITY_HIGH, keyFrameInterval: 2 });
  const sound = new mb.AudioBufferSource({ codec: audioCodec, quality: mb.QUALITY_HIGH });
  output.addVideoTrack(video, { frameRate: FPS });
  output.addAudioTrack(sound);
  await output.start();
  try {
    await sound.add(audio);
    sound.close();
    const frames = Math.max(1, Math.ceil(audio.duration * FPS));
    for (let f = 0; f < frames; f++) {
      if (signal?.aborted) throw new DOMException("Cancelled", "AbortError");
      drawClipFrame(ctx, passage, lines, passage.startMs + (f * 1000) / FPS);
      await video.add(f / FPS, 1 / FPS);
      if (f % 15 === 0) onProgress?.(f / frames);
    }
    video.close();
    await output.finalize();
  } catch (e) {
    await output.cancel().catch(() => {});
    throw e;
  }
  onProgress?.(1);
  return new Uint8Array(output.target.buffer!);
}

/** Hex of the path's UTF-8 bytes, for the `x-clip-path` header (headers are ASCII). */
export function clipPathHeader(path: string): string {
  return Array.from(new TextEncoder().encode(path), b => b.toString(16).padStart(2, "0")).join("");
}
