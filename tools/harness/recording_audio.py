#!/usr/bin/env python3
"""WAV metrics, virtual-mic routing, output chaos, and local speech playback."""

from __future__ import annotations

import os
import shutil
import struct
import subprocess
from pathlib import Path
from typing import Any, Dict, Optional

HARNESS_DIR = Path(__file__).resolve().parent
AUDIO_DIR = HARNESS_DIR / "audio"

# "You" speak through a virtual mic: audio played into BlackHole's output comes
# out of its input, which the test makes the macOS default input (Taurscribe's
# mic channel always records the default input).
LOCAL_MIC_DEVICE = "BlackHole 2ch"
PLAYER_SRC = HARNESS_DIR / "play_to_device.swift"
PLAYER_BIN = HARNESS_DIR / "bin" / "play_to_device"
_original_input: Optional[str] = None

# Optional disruption: audio route changes mid-recording.
# TAURSCRIBE_CHAOS=output switches the Mac's default output device during the
# call and back, like AirPods moving into call mode. The library restarts its
# tap on "default output device changed"; the recording must survive it.
CHAOS = {c.strip() for c in os.environ.get("TAURSCRIBE_CHAOS", "").split(",") if c.strip()}


def read_wav(path: str):
    """Minimal RIFF reader: PCM16/24/32 and IEEE float32, including
    WAVE_FORMAT_EXTENSIBLE (65534), which Python's wave module rejects."""
    data = Path(path).read_bytes()
    if data[:4] != b"RIFF" or data[8:12] != b"WAVE":
        raise ValueError(f"not a WAV file: {path}")
    pos, fmt, pcm = 12, None, None
    while pos + 8 <= len(data):
        cid, size = data[pos:pos + 4], struct.unpack("<I", data[pos + 4:pos + 8])[0]
        body = data[pos + 8:pos + 8 + size]
        if cid == b"fmt ":
            tag, ch, rate, _, _, bits = struct.unpack("<HHIIHH", body[:16])
            if tag == 0xFFFE and len(body) >= 26:
                tag = struct.unpack("<H", body[24:26])[0]  # sub-format GUID starts with the real tag
            fmt = (tag, ch, rate, bits)
        elif cid == b"data":
            pcm = body
        pos += 8 + size + (size & 1)
    if not fmt or pcm is None:
        raise ValueError(f"WAV missing fmt/data chunk: {path}")
    tag, ch, rate, bits = fmt
    if tag == 3 and bits == 32:
        samples = struct.unpack(f"<{len(pcm) // 4}f", pcm[:len(pcm) // 4 * 4])
    elif tag == 1 and bits == 16:
        samples = [x / 32768.0 for x in struct.unpack(f"<{len(pcm) // 2}h", pcm[:len(pcm) // 2 * 2])]
    elif tag == 1 and bits == 32:
        samples = [x / 2147483648.0 for x in struct.unpack(f"<{len(pcm) // 4}i", pcm[:len(pcm) // 4 * 4])]
    else:
        raise ValueError(f"unsupported WAV encoding tag={tag} bits={bits}")
    return ch, rate, bits, samples


def channel_rms(path: str) -> Dict[str, Any]:
    """Per-channel RMS (0..1 full scale) plus basic format facts."""
    ch, rate, bits, samples = read_wav(path)
    rms = []
    for c in range(ch):
        chan = samples[c::ch]
        rms.append((sum(x * x for x in chan) / max(len(chan), 1)) ** 0.5)
    frames = len(samples) // max(ch, 1)
    return {"channels": ch, "rate": rate, "bits": bits, "seconds": round(frames / max(rate, 1), 1),
            "rms": [round(r, 5) for r in rms]}


def channel_correlation(path: str) -> float:
    """Pearson correlation between the two channels (1.0 = the same signal)."""
    ch, _, _, samples = read_wav(path)
    if ch != 2:
        return 0.0
    a, b = samples[0::2], samples[1::2]
    n = min(len(a), len(b))
    if n == 0:
        return 0.0
    ma, mb = sum(a[:n]) / n, sum(b[:n]) / n
    cov = sum((x - ma) * (y - mb) for x, y in zip(a[:n], b[:n]))
    va = sum((x - ma) ** 2 for x in a[:n])
    vb = sum((y - mb) ** 2 for y in b[:n])
    return cov / ((va * vb) ** 0.5) if va > 0 and vb > 0 else 0.0


def _switch_audio(*args: str) -> str:
    res = subprocess.run(["SwitchAudioSource", *args], capture_output=True, text=True, timeout=10)
    if res.returncode != 0:
        raise RuntimeError(f"SwitchAudioSource {' '.join(args)} failed: {res.stderr.strip()}")
    return res.stdout.strip()


def _switch_output(name: str) -> bool:
    return subprocess.run(["SwitchAudioSource", "-t", "output", "-s", name],
                          capture_output=True, timeout=10).returncode == 0


def chaos_flip_output(report, phase: str) -> Optional[str]:
    """Moves the default output to another device; returns the original to restore."""
    if "output" not in CHAOS or not shutil.which("SwitchAudioSource"):
        return None
    current = subprocess.check_output(["SwitchAudioSource", "-t", "output", "-c"], text=True).strip()
    devices = subprocess.check_output(["SwitchAudioSource", "-t", "output", "-a"], text=True).splitlines()
    # Never the test's virtual mic: playing the call into it would put the
    # guest on your mic channel. Prefer real speakers, like a headset dropping out.
    choices = [d.strip() for d in devices if d.strip() and d.strip() not in (current, LOCAL_MIC_DEVICE)]
    other = next((d for d in choices if "speaker" in d.lower()), choices[0] if choices else None)
    if not other:
        report.log("CHAOS", "no second output device to switch to")
        return None
    ok = _switch_output(other)
    report.log("CHAOS", f"{phase}: default output {current!r} -> {other!r} ({'ok' if ok else 'FAILED'})")
    return current


def chaos_restore_output(report, original: Optional[str]) -> None:
    if original:
        ok = _switch_output(original)
        report.log("CHAOS", f"default output restored to {original!r} ({'ok' if ok else 'FAILED'})")


def use_local_mic(report) -> None:
    """Makes BlackHole the default input for the recording (remembering the old one)."""
    global _original_input
    inputs = _switch_audio("-a", "-t", "input").splitlines()
    if LOCAL_MIC_DEVICE not in inputs:
        raise AssertionError(f"'{LOCAL_MIC_DEVICE}' is not an input device. Install BlackHole 2ch "
                             "(brew install blackhole-2ch) and run: sudo killall coreaudiod")
    if _original_input is None:
        _original_input = _switch_audio("-c", "-t", "input")
    _switch_audio("-t", "input", "-s", LOCAL_MIC_DEVICE)
    report.log("REPORT", f"default input: '{_original_input}' → '{LOCAL_MIC_DEVICE}' for the recording")


def restore_default_input() -> None:
    """Puts the user's input device back. Safe to call any number of times."""
    global _original_input
    if _original_input:
        try:
            _switch_audio("-t", "input", "-s", _original_input)
        finally:
            _original_input = None


def speak_locally_path(path: Path) -> subprocess.Popen:
    """Plays a WAV file into the virtual mic (non-blocking), rebuilding the player if stale."""
    if not PLAYER_BIN.exists() or PLAYER_BIN.stat().st_mtime < PLAYER_SRC.stat().st_mtime:
        PLAYER_BIN.parent.mkdir(exist_ok=True)
        subprocess.run(["swiftc", "-O", str(PLAYER_SRC), "-o", str(PLAYER_BIN)], check=True, capture_output=True)
    return subprocess.Popen([str(PLAYER_BIN), LOCAL_MIC_DEVICE, str(path)],
                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)


def speak_locally(clip: str) -> subprocess.Popen:
    """Plays a clip from AUDIO_DIR into the virtual mic (non-blocking)."""
    return speak_locally_path(AUDIO_DIR / clip)
