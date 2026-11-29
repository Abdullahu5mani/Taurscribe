#!/usr/bin/env python3
"""Phase 2b of the Decider meeting E2E: does Taurscribe record the call properly?

With the meeting live and detected, Decider starts a dual-channel recording from
the Taurscribe UI, the guest speaks known sentences INTO the meeting (its mic shim
never plays locally), Decider stops the recording from the UI, and the saved
meeting is checked against the script:

  * saved as a meeting with the right platform
  * transcript covers the script
  * the call channel (Ch2, system loopback) carries the guest's speech
  * the saved WAV is stereo with real signal on the call channel
"""

from __future__ import annotations

import json
import os
import re
import struct
import shutil
import subprocess
import time
import urllib.request
import urllib.error
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Dict, List, Optional

import ax_driver
from meeting_decider import MeetingDecider, PlanStep
from asr_quality import word_error_rate

HARNESS_DIR = Path(__file__).resolve().parent
CONTROL_BASE = "http://127.0.0.1:" + os.environ.get("TAURSCRIBE_CONTROL_PORT", "8766")
AUDIO_DIR = HARNESS_DIR / "audio"

# Clips from generate_test_audio.py, with the exact synthesized text.
HOST_INTRO = ("01_host_intro.wav", "Welcome to the Taurscribe architecture review. Today we are verifying dual channel recording and vocal isolation.")
HOST_CROSSTALK = ("03a_crosstalk_host.wav", "Let me interrupt for a moment to discuss the architecture.")
GUEST_CROSSTALK = ("03b_crosstalk_rem.wav", "I am continuing to speak while the host speaks at the exact same time.")
CLIPS = [  # the guest's clean lines
    ("02_remote1_clean1.wav", "Thank you. I am speaker one, and I am speaking clearly from the remote conference room."),
    ("04_remote1_clean2.wav", "Here is another clean statement from speaker one, perfect for candidate snippet cycling."),
]
CONTINUATION_CLIP = ("07_remote1_call2.wav", "Hello again. This is speaker one following up in our second scheduled meeting.")

# "You" speak through a virtual mic: audio played into BlackHole's output comes
# out of its input, which the test makes the macOS default input (Taurscribe's
# mic channel always records the default input).
LOCAL_MIC_DEVICE = "BlackHole 2ch"
PLAYER_SRC = HARNESS_DIR / "play_to_device.swift"
PLAYER_BIN = HARNESS_DIR / "bin" / "play_to_device"
MAX_CROSS_LEAK = 0.25  # share of one side's distinctive words allowed on the other channel
_original_input: Optional[str] = None

MIN_TRANSCRIPT_COVERAGE = 0.6   # share of script words found in the transcript
MIN_CALL_CHANNEL_COVERAGE = 0.4  # share of script words found in channel-1 turns
MAX_CHANNEL_WER = 0.45  # ordered words, including insertions and repetitions
RMS_FLOOR = 0.002
CORRELATION_CEILING = 0.5
PROCESSING_TIMEOUT = 240.0  # debug builds transcribe slowly
# "Unmute", "Unmute mic", "unmute my microphone", "Unmute (⌘+Shift+M)", "Turn on microphone"
UNMUTE = PlanStep("Unmute to speak", r"\bunmute\b|^turn on microphone\b", plain_only=False)


def app_snapshot(pid: int) -> Dict[str, Any]:
    """Retry transient WebKit accessibility misses under heavy ASR inference."""
    for attempt in range(3):
        try:
            snap = ax_driver.snapshot(pid)
            if snap.get("elements"):
                return snap
        except Exception:
            if attempt == 2:
                raise
        subprocess.run(
            ["osascript", "-e", f'tell application "System Events" to set frontmost of (first process whose unix id is {pid}) to true'],
            capture_output=True,
            timeout=5,
        )
        time.sleep(0.8)
    raise RuntimeError("Taurscribe accessibility tree remained empty")


def words(text: str) -> List[str]:
    return re.findall(r"[a-z0-9']+", text.lower())


def guest_snapshot_js() -> str:
    """Loaded when a guest page is snapped, so importing this module does not start Chrome."""
    from cdp_guest import SNAPSHOT_JS
    return SNAPSHOT_JS


def assert_saved_meeting(detail, processing, metrics, references):
    """Shared saved-meeting gate used by the Mac conversation script and the local lab.

    Raises AssertionError listing every miss. WER limit is 0.45, RMS floor is
    0.002, correlation ceiling is 0.5, raw capture is two channels. Playback
    clipping, duration, and RMS use the already-decoded `metrics`.
    `channel_correlation` on a WAV and `audio_quality.measure` still disagree
    when a channel has no variance (0.0 versus None); this gate reads the
    processing value the app stored, and does not make those two formulas equal.
    """
    failures = []
    turns = detail.get("turns") or []
    for channel, reference in references:
        actual = " ".join(turn.get("text", "") for turn in turns if turn.get("channel") == channel)
        wer = word_error_rate(reference, actual)
        if wer > MAX_CHANNEL_WER:
            failures.append(f"channel {channel} WER {wer:.3f} is over {MAX_CHANNEL_WER:.2f}")
    rms = (processing or {}).get("channel_rms") or []
    correlation = (processing or {}).get("channel_correlation")
    if (processing or {}).get("raw_channels") != 2 or len(rms) != 2 or min(rms) <= RMS_FLOOR:
        failures.append(f"raw channels {(processing or {}).get('raw_channels')} rms {rms} (need 2 channels, each RMS above {RMS_FLOOR})")
    if correlation is None or not correlation < CORRELATION_CEILING:
        failures.append(f"channel correlation {correlation} (need a number under {CORRELATION_CEILING})")
    channel_metrics = (metrics or {}).get("channel_metrics") or []
    if not channel_metrics or any(item.get("clipped_fraction", 0) >= 0.01 for item in channel_metrics):
        failures.append("playback clipping is not under 1% on each channel")
    stored_ms = detail.get("duration_ms")
    decoded = None if not metrics else metrics.get("seconds")
    if stored_ms is None or decoded is None or abs(decoded - stored_ms / 1000) >= 0.5:
        failures.append(f"playback duration {decoded}s vs stored {stored_ms} ms")
    if not channel_metrics or min(item["rms"] for item in channel_metrics) <= RMS_FLOOR:
        failures.append(f"playback RMS {( [item['rms'] for item in channel_metrics] )} is not above {RMS_FLOOR}")
    if failures:
        raise AssertionError("; ".join(failures))


def coverage(expected: str, actual: str) -> float:
    want = words(expected)
    have = set(words(actual))
    return sum(1 for w in want if w in have) / max(len(want), 1)


def api(path: str) -> Any:
    req = urllib.request.Request(f"http://127.0.0.1:{os.environ.get('TAURSCRIBE_CONTROL_PORT', '8766')}{path}", headers={"Authorization": "Bearer " + os.environ["TAURSCRIBE_CONTROL_TOKEN"]})
    with urllib.request.urlopen(req, timeout=20) as r:
        return json.loads(r.read().decode())


def verify_pause_rejected(report, recording: bool):
    """Native contract: idle and dual-channel pause/resume fail without mutation."""
    before = api('/api/status')['recording']
    report.check(before['is_recording'] == recording, 'Pause precondition matches native recording state')
    expected = ("Call recordings can't be paused", "Meeting recordings can't be paused") if recording else ('Not recording',)
    for operation in ('pause', 'resume'):
        request = urllib.request.Request(
            f'{CONTROL_BASE}/api/capture/{operation}', data=b'', method='POST',
            headers={'Authorization': 'Bearer ' + os.environ['TAURSCRIBE_CONTROL_TOKEN']})
        try:
            with urllib.request.urlopen(request, timeout=20) as response:
                code, body = response.status, json.loads(response.read())
        except urllib.error.HTTPError as response:
            code, body = response.code, json.loads(response.read())
        report.check(code == 400 and body.get('success') is False and body.get('detail') in expected,
                     f'Native {operation} honestly rejects unsupported state', f'{code}: {body.get("detail")}')
        after = api('/api/status')['recording']
        report.check(after == before, f'Rejected {operation} leaves recording state unchanged')
    if recording:
        request = urllib.request.Request(
            CONTROL_BASE + '/api/capture/input', method='POST', data=b'{"name":null}',
            headers={'Authorization': 'Bearer ' + os.environ['TAURSCRIBE_CONTROL_TOKEN'],
                     'Content-Type': 'application/json'})
        try:
            with urllib.request.urlopen(request, timeout=20) as response:
                code = response.status
        except urllib.error.HTTPError as response:
            code = response.code
        report.check(code == 409 and api('/api/status')['recording'] == before,
                     'Fixture input changes are rejected during active capture without mutation')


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


def _switch_audio(*args: str) -> str:
    res = subprocess.run(["SwitchAudioSource", *args], capture_output=True, text=True, timeout=10)
    if res.returncode != 0:
        raise RuntimeError(f"SwitchAudioSource {' '.join(args)} failed: {res.stderr.strip()}")
    return res.stdout.strip()


# ── Optional disruption: audio route changes mid-recording ─────────────────
# TAURSCRIBE_CHAOS=output switches the Mac's default output device during the
# call and back, like AirPods moving into call mode. The library restarts its
# tap on "default output device changed"; the recording must survive it.
CHAOS = {c.strip() for c in os.environ.get("TAURSCRIBE_CHAOS", "").split(",") if c.strip()}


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


def select_app_microphone(app, name, report):
    """Authenticated fixture setup; never changes the persisted user preference."""
    request = urllib.request.Request(
        CONTROL_BASE + '/api/capture/input', method='POST',
        data=json.dumps({'name': name}).encode(), headers={
            'Authorization': 'Bearer ' + os.environ['TAURSCRIBE_CONTROL_TOKEN'],
            'Content-Type': 'application/json'})
    with urllib.request.urlopen(request, timeout=20) as response:
        result = json.loads(response.read())
    if not result.get('success') or api('/api/status')['recording']['selected_input_device'] != name:
        raise AssertionError(f'Native test input was not selected: {name}')


@contextmanager
def app_microphone_for_test(app, report):
    original = api('/api/status')['recording']['selected_input_device']
    try:
        select_app_microphone(app, LOCAL_MIC_DEVICE, report)
        report.log('REPORT', 'Native capture input set to BlackHole through authenticated fixture setup; OS default alone is insufficient')
        yield
    finally:
        if api('/api/status')['recording'].get('is_recording'):
            request = urllib.request.Request(
                CONTROL_BASE + '/api/capture/stop', method='POST',
                headers={'Authorization': 'Bearer ' + os.environ['TAURSCRIBE_CONTROL_TOKEN']})
            with urllib.request.urlopen(request, timeout=PROCESSING_TIMEOUT) as response:
                if not json.loads(response.read()).get('success'):
                    raise AssertionError('Could not stop the test capture before restoring input')
        select_app_microphone(app, original, report)
        report.log('REPORT', 'Restored original native input; persisted microphone preference was not changed')


def speak_locally(clip: str) -> subprocess.Popen:
    """Plays a clip into the virtual mic (non-blocking)."""
    if not PLAYER_BIN.exists() or PLAYER_BIN.stat().st_mtime < PLAYER_SRC.stat().st_mtime:
        PLAYER_BIN.parent.mkdir(exist_ok=True)
        subprocess.run(["swiftc", "-O", str(PLAYER_SRC), "-o", str(PLAYER_BIN)], check=True, capture_output=True)
    return subprocess.Popen([str(PLAYER_BIN), LOCAL_MIC_DEVICE, str(AUDIO_DIR / clip)],
                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)


HISTORY_DB = Path(os.environ.get("TAURSCRIBE_HARNESS_DATA_DIR", Path.home() / "Library" / "Application Support" / "Taurscribe")) / "transcript_history.db"


def dictation_history_count() -> int:
    """Rows in the dictation (Mic) history. Meeting recordings must not add any."""
    import sqlite3
    con = sqlite3.connect(f"file:{HISTORY_DB}?mode=ro", uri=True)
    try:
        return con.execute("SELECT COUNT(*) FROM transcriptions").fetchone()[0]
    finally:
        con.close()


def meeting_parts(meeting_id: int) -> int:
    import sqlite3
    with sqlite3.connect(f'file:{HISTORY_DB}?mode=ro', uri=True) as connection:
        row = connection.execute('SELECT parts FROM meetings WHERE id = ?', (meeting_id,)).fetchone()
        if row is None:
            raise AssertionError(f'Meeting {meeting_id} disappeared')
        return row[0]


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


def guest_click(session, index: int):
    """Real pointer click on a snapshot.js-indexed element in the guest page."""
    box = session.page.evaluate(f"""
    (() => {{
        const el = document.querySelector('[data-jev-index="{index}"]');
        if (!el) return null;
        el.scrollIntoView({{block: 'center'}});
        const r = el.getBoundingClientRect();
        return [r.left + r.width / 2, r.top + r.height / 2];
    }})()""")
    if not box:
        return
    for kind, buttons in (("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)):
        session.page.call("Input.dispatchMouseEvent", {"type": kind, "x": box[0], "y": box[1],
                                                      "button": "left", "buttons": buttons, "clickCount": 1})


def guest_mute_shortcut(session):
    """⌘⇧M / Ctrl+Shift+M, the mute toggle in Teams and Zoom web (isolated guest only)."""
    session.page.evaluate("document.body && document.body.focus()")
    for mods, key_mod in ((12, "Meta"), (10, "Control")):  # 4=meta|8=shift, 2=ctrl|8=shift
        for kind in ("keyDown", "keyUp"):
            session.page.call("Input.dispatchKeyEvent", {
                "type": kind, "modifiers": mods, "key": "M", "code": "KeyM",
                "windowsVirtualKeyCode": 77, "nativeVirtualKeyCode": 46})
        time.sleep(1.2)
        after = session.page.evaluate(guest_snapshot_js()) or {}
        if not any(re.search(r"\bunmute\b|^turn on microphone", e["text"], re.I) for e in after.get("elements", [])):
            return key_mod
    return None


def guest_unmute(session, decider: MeetingDecider, report) -> bool:
    """Decider unmutes the guest (it muted itself while joining)."""
    size = session.page.evaluate("[innerWidth, innerHeight]") or [1200, 800]
    for attempt in range(6):
        if attempt == 2:
            # Two clicks did not take (split buttons can swallow them); use the shortcut.
            used = guest_mute_shortcut(session)
            if used:
                report.log("GUEST", f"unmuted with the {used}+Shift+M shortcut")
                return True
        session.page.call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": size[0] // 2, "y": size[1] // 2})
        snap = session.page.evaluate(guest_snapshot_js()) or {}
        action = decider.decide_plan(snap, [UNMUTE])
        if action.operation != "CLICK":
            muted_hint = any(re.search(r"\bunmute\b|^turn on microphone", e["text"], re.I) for e in snap.get("elements", []))
            if muted_hint:
                (report.dir / "guest_unmute_snapshot.txt").write_text(snap.get("table", ""))
            return not muted_hint
        target = session.page.evaluate(f"""(() => {{ const el = document.querySelector('[data-jev-index="{action.target}"]');
            return el ? el.outerHTML.slice(0, 160) : null; }})()""")
        report.log("GUEST", f"Decider → {action}", element=target)
        guest_click(session, action.target)
        # A toggle: wait for its label to change before clicking again, or a
        # slow UI (Teams) gets flipped back off by the next click.
        deadline = time.time() + 6
        while time.time() < deadline:
            time.sleep(0.75)
            after = session.page.evaluate(guest_snapshot_js()) or {}
            if decider.decide_plan(after, [UNMUTE]).operation != "CLICK":
                break
        try:
            session.screenshot(report.dir / f"guest_unmute_{int(time.time())}.png")
        except Exception:
            pass
    return False


class GuestSpeaker:
    """The remote participant is the guest (Meet, Teams): a CDP guest session."""

    def __init__(self, guest):
        self.guest = guest

    def unmute(self, decider: MeetingDecider, report) -> bool:
        return guest_unmute(self.guest.session, decider, report)

    def play(self, path: Path) -> float:
        return self.guest.session.play_audio(path)


class HostSpeaker:
    """The remote participant is the host (Zoom in the VM): a ChromeHostCDP whose
    meeting UI lives in an iframe, so the mic shim is driven inside that frame."""

    def __init__(self, host):
        self.host = host

    MUTE_VISIBLE = re.compile(r"^(mute my microphone|mute mic|mute)\b", re.I)

    def _look(self) -> Dict[str, Any]:
        # Zoom's toolbar is hover-only: reveal it before reading the mic state.
        self.host.hover()
        time.sleep(0.6)
        return self.host.snapshot()

    def unmute(self, decider: MeetingDecider, report) -> bool:
        """Only positive evidence counts: a visible "mute my microphone" control.
        A missing "unmute" control can just mean the toolbar is hidden."""
        for _ in range(8):
            snap = self._look()
            if any(self.MUTE_VISIBLE.search(e["text"]) for e in snap.get("elements", [])):
                return True
            action = decider.decide_plan(snap, [UNMUTE])
            if action.operation == "CLICK":
                report.log("HOST", f"Decider → {action}")
                self.host.act(action)
                time.sleep(2.0)
            else:
                time.sleep(1.0)
        return False

    def play(self, path: Path) -> float:
        # The meeting frame is evaluated through an isolated world, which cannot
        # call the shim's page function; the shim also listens for this DOM event.
        import base64
        b64 = base64.b64encode(Path(path).read_bytes()).decode()
        self.host._eval(f"window.dispatchEvent(new CustomEvent('taurscribe-play', {{detail: '{b64}'}})); true")
        ch, rate, _, samples = read_wav(str(path))
        return len(samples) / max(ch, 1) / rate


def _clock_seconds(text: str) -> Optional[int]:
    m = re.match(r"^(\d+):(\d\d)$", text)
    return int(m.group(1)) * 60 + int(m.group(2)) if m else None


MAX_PLAYBACK_BYTES_PER_SECOND = 3_500  # 16 kbps Opus is 2,000 B/s plus container


def check_playback_file(report, audio_path: str, raw_seconds: float, measured: Optional[Dict[str, Any]]) -> Dict[str, Any]:
    """The saved meeting audio is the small playback copy, not the raw capture.

    `measured` is the `audio_quality.recording` result for this file. Duration
    is that decode (`abs(decoded_seconds - raw_seconds) < 0.5`). Mean volume is
    the same 10*log10(mean square) figure, taken from those samples, and must
    stay above -45 dB. No second ffprobe or volumedetect.
    """
    path = Path(audio_path) if audio_path else Path()
    report.check(bool(audio_path) and path.exists(), "Meeting playback file exists", audio_path)
    report.check(path.suffix == ".webm", "Playback copy is compressed (WebM/Opus), not the raw WAV", path.name)
    report.check(not path.with_suffix(".wav").exists(), "Raw WAV removed after processing",
                 str(path.with_suffix(".wav")))
    size = path.stat().st_size if audio_path and path.exists() else 0
    bps = size / raw_seconds if raw_seconds else 0
    raw_bytes = raw_seconds * 48_000 * 2 * 4
    report.check(0 < bps <= MAX_PLAYBACK_BYTES_PER_SECOND, "Playback copy is small",
                 f"{size / 1024:.0f} KB for {raw_seconds:.0f}s = {bps:.0f} B/s "
                 f"(~{raw_bytes / max(size, 1):.0f}x smaller than the raw capture)")
    info: Dict[str, Any] = {"bytes": size}
    if measured:
        info.update(duration=measured["seconds"], mean_db=measured.get("mean_db"))
        report.check(abs(info["duration"] - raw_seconds) < 0.5, "Playback copy has the full length",
                     f"{info['duration']:.1f}s vs {raw_seconds:.1f}s recorded")
        report.check(info["mean_db"] is not None and info["mean_db"] > -45, "Playback copy decodes to audible audio",
                     f"mean volume {info['mean_db']} dB")
    return info


def verify_playback(app, report, expected_seconds: float) -> None:
    """Decider presses Play Recording on the displayed meeting: the position must
    advance and the player must know the recording's real length."""
    def player(snap):
        els = snap["elements"]
        i = next((k for k, e in enumerate(els) if e["text"] in ("Play Recording", "Pause Audio")), None)
        return (els[i], [e["text"] for e in els[i + 1:i + 3]]) if i is not None else (None, [])

    btn, _ = player(app_snapshot(app.pid))
    report.check(btn is not None and btn["text"] == "Play Recording", "Decider finds Play Recording on the meeting",
                 btn["text"] if btn else "no player visible")
    ax_driver.press(app.pid, btn["index"], expect="Play Recording")
    positions, length = [], None
    for _ in range(4):
        time.sleep(1.0)
        _, clocks = player(app_snapshot(app.pid))
        if len(clocks) == 2:
            positions.append(_clock_seconds(clocks[0]) or 0)
            length = _clock_seconds(clocks[1])
    # The running clock can shift element indices between reading and pressing,
    # so read the screen again if the press lands on something else.
    for _ in range(3):
        stop, _ = player(app_snapshot(app.pid))
        if not stop or stop["text"] != "Pause Audio":
            break
        try:
            ax_driver.press(app.pid, stop["index"], expect="Pause Audio")
            break
        except ax_driver.StaleElement:
            time.sleep(0.2)
    report.check(len(positions) >= 2 and positions[-1] > positions[0], "Meeting recording plays back in the app",
                 f"position over 4s: {positions}")
    report.check(length is not None and abs(length - expected_seconds) <= 2,
                 "Player shows the recording's real length", f"player says {length}s, file is {expected_seconds:.0f}s")


def ensure_model_loaded(app, decider: MeetingDecider, report) -> None:
    """Pre-flight (normal screen, before any meeting): Decider loads a model if needed.
    Meeting mode hides the engine picker, so this cannot wait until the call."""
    snap = app_snapshot(app.pid)
    if not any("status" in e["text"].lower() for e in snap["elements"]):
        dictation = next((e for e in snap["elements"] if e["text"] == "Microphone dictation mode"), None)
        if dictation:
            report.log("DECIDER", "app is in meeting mode (engine picker hidden); switching to dictation view")
            ax_driver.press(app.pid, dictation["index"])
            time.sleep(1.5)
            snap = app_snapshot(app.pid)
    load = decider.find_load_model_control(snap)
    if not load and any('status LOAD REQUIRED' in e.get('text','') for e in snap['elements']):
        picker=next((e for e in snap['elements'] if e.get('text','').startswith('Switch engine or model')),None)
        if picker:
            ax_driver.press(app.pid,picker['index'],expect=picker['text'])
            time.sleep(.3)
            snap=app_snapshot(app.pid)
            active=next((e for e in snap['elements'] if e.get('text','').startswith('Engine ') and e.get('text','').endswith(', active')),None)
            report.check(active is not None,'Current engine is identifiable in the model picker')
            ax_driver.press(app.pid,active['index'],expect=active['text'])
            # A just-launched app may still be listing its models; give it a moment.
            selected=[]
            for _ in range(25):
                time.sleep(.2)
                snap=app_snapshot(app.pid)
                selected=[e for e in snap['elements'] if e.get('role')=='AXRadioButton' and e.get('text','').startswith('Select model ') and e.get('checked')]
                if selected:
                    break
            report.check(len(selected)==1,'Exactly one installed model is selected in the current engine')
            load=selected[0]
    if load:
        report.log("DECIDER", f"app says LOAD REQUIRED; selecting '{load['text']}'")
        ax_driver.press(app.pid, load["index"])
        deadline = time.time() + 120
        while time.time() < deadline:
            loading_snapshot = app_snapshot(app.pid)
            status = next((e["text"] for e in loading_snapshot["elements"] if "status" in e["text"].lower()), "")
            if "status ready" in status.lower():
                break
            if re.search(r"status (error|failed|load failed)", status, re.I):
                break
            # The Load button disappears as soon as loading starts. Its absence
            # is not proof that the model is ready for another recording.
            time.sleep(0.5)
    snap = app_snapshot(app.pid)
    status = next((e["text"] for e in snap["elements"] if "status" in e["text"].lower()), "")
    report.check("status ready" in status.lower(), "Transcription model is loaded in the app", status or "no engine status visible")


def accessible_meter(snapshot, label):
    for element in snapshot.get('elements',[]):
        if element.get('text')!=label or element.get('role') not in ('AXLevelIndicator','AXProgressIndicator'):
            continue
        description=element.get('value_description','')
        match=re.fullmatch(r'(\d+(?:\.\d+)?)%',description)
        try:
            value=float(match.group(1)) if match else float(element.get('value',''))
            if not match and element.get('value_min') and element.get('value_max'):
                low,high=float(element['value_min']),float(element['value_max'])
                value=(value-low)/(high-low)*100
            if 0<=value<=100: return round(value)
        except (ValueError, ZeroDivisionError):
            pass  # An unreadable value means this element is not the meter, so the caller tries the next source.
    return None


def call_meter(snapshot: Dict[str, Any]) -> Optional[int]:
    """Call-channel level: the telemetry panel's 'Right: Meeting Callers' reading,
    else the footer's compact 'DUAL-CH M n % · S n %' meter."""
    els = snapshot.get("elements", [])
    current=accessible_meter(snapshot,'Call audio level')
    if current is not None: return current
    for i, e in enumerate(els):
        if re.search(r"meeting callers", e["text"], re.I):
            for nxt in els[i + 1:i + 4]:
                m = re.match(r"^(\d+)%$", nxt["text"])
                if m:
                    return int(m.group(1))
    for i, e in enumerate(els):
        if e["text"] == "DUAL-CH":
            tail = [x["text"] for x in els[i:i + 9]]
            if "S" in tail:
                j = tail.index("S")
                if j + 1 < len(tail) and tail[j + 1].isdigit():
                    return int(tail[j + 1])
    return None


def mic_meter(snapshot: Dict[str, Any]) -> Optional[int]:
    """Mic-channel level: 'Left: Your Microphone' in the panel, else footer 'M n %'."""
    els = snapshot.get("elements", [])
    current=accessible_meter(snapshot,'Microphone audio level')
    if current is not None: return current
    for i, e in enumerate(els):
        if re.search(r"your microphone", e["text"], re.I):
            for nxt in els[i + 1:i + 4]:
                m = re.match(r"^(\d+)%$", nxt["text"])
                if m:
                    return int(m.group(1))
    for i, e in enumerate(els):
        if e["text"] == "DUAL-CH":
            tail = [x["text"] for x in els[i:i + 9]]
            if "M" in tail:
                j = tail.index("M")
                if j + 1 < len(tail) and tail[j + 1].isdigit():
                    return int(tail[j + 1])
    return None


def open_meetings_view(app, report) -> None:
    """Decider switches the app to its meetings area (telemetry, processing
    indicator, meetings list) the way a user would, if it isn't showing."""
    snap = app_snapshot(app.pid)
    if any(re.search(r"meeting callers", e["text"], re.I) for e in snap["elements"]):
        return
    tab = next((e for e in snap["elements"] if e["text"] == "Meeting detection and dual-channel recording mode"), None)
    if tab:
        report.log("DECIDER", "opening the app's meetings view")
        ax_driver.press(app.pid, tab["index"])
        time.sleep(1.5)


def suspend_navigation_models(decider, remote, report):
    decider.suspend_model()
    session = getattr(getattr(remote, "guest", None), "session", None)
    guest_decider = getattr(session, "decider", None)
    if guest_decider is not None and guest_decider is not decider:
        guest_decider.suspend_model()
    report.log("REPORT", "optional Decider released; recording and processing use deterministic controls")


def saved_meeting_is_selected(snapshot, detail):
    titles = [e.get('value') for e in snapshot.get('elements', [])
              if e.get('role') == 'AXTextField' and e.get('text') == 'Meeting title']
    modal = any(e.get('text') == 'Save & View Notes' for e in snapshot.get('elements', []))
    return titles == [detail['title']] and not modal


def visible_meeting_transcript(snapshot):
    elements=snapshot.get('elements',[])
    start=next((i for i,e in enumerate(elements) if e.get('text','').startswith('MEETING TRANSCRIPT')
        or (e.get('text')=='Transcript' and e.get('role') in ('AXTab','AXRadioButton','AXButton'))),None)
    return '' if start is None else ' '.join(e.get('text','') for e in elements[start:])


def view_saved_meeting(app, report, detail):
    """The just-recorded meeting opens by itself once processed, with no details popup in the way."""
    snap = app_snapshot(app.pid)
    report.check(not any(e.get('text') == 'Save & View Notes' for e in snap['elements']),
                 'No details popup opens after the call is processed')
    deadline = time.time() + 15
    while time.time() < deadline:
        snap = app_snapshot(app.pid)
        if saved_meeting_is_selected(snap, detail):
            break
        time.sleep(.5)
    report.check(saved_meeting_is_selected(snap, detail), 'Just-recorded meeting is selected before transcript/playback assertions')
    transcript=next((e for e in snap['elements'] if e.get('text')=='Transcript'
        and e.get('role') in ('AXTab','AXRadioButton','AXButton')),None)
    report.check(transcript is not None,'Selected meeting exposes its Transcript tab')
    ax_driver.press(app.pid,transcript['index'],expect=transcript['text'])
    time.sleep(.3)


def verify_recording(app, remote, adapter, decider: MeetingDecider, report) -> None:
    """Runs the recording phase; raises AssertionError via report.check on failure."""
    suspend_navigation_models(decider, remote, report)
    verify_pause_rejected(report, recording=False)
    open_meetings_view(app, report)
    # Configure both OS input and app preference before capture. An explicit
    # app device wins over OS default. Both are restored after the test.
    use_local_mic(report)
    try:
        with app_microphone_for_test(app, report):
            detail = _record_conversation(app, remote, adapter, decider, report, app_snapshot(app.pid))
            verify_continuation(app, remote, decider, report, detail)
    finally:
        restore_default_input()


def _record_conversation(app, remote, adapter, decider: MeetingDecider, report, snap) -> Dict[str, Any]:
    # 2. Decider starts the dual-channel recording from the meeting pill.
    before = {m["id"] for m in api("/api/meetings")}
    history_before = dictation_history_count()
    record = decider.find_record_call_control(snap)
    report.check(record is not None, "Decider finds the app's 'record this call' control",
                 record["text"] if record else "no record control visible")
    report.log("DECIDER", f"pressing app control '{record['text'][:70]}'")
    ax_driver.press(app.pid, record["index"])
    state: Dict[str, Any] = {}
    deadline = time.time() + 20
    while time.time() < deadline:
        state = decider.assess_recording(app_snapshot(app.pid))
        if state["recording"]:
            break
        time.sleep(1)
    report.check(state["recording"], "Decider sees the app recording the call", str(state.get("evidence")))
    rec_status = api("/api/status")["recording"]
    report.check(rec_status["is_recording"] and rec_status["is_dual_channel"],
                 "API cross-check: dual-channel recording running", json.dumps(rec_status))
    verify_pause_rejected(report, recording=True)

    # 3. A two-person conversation: "you" on the local (virtual) mic, the guest in
    #    the meeting, one overlapping exchange, then the guest again.
    report.check(remote.unmute(decider, report), "Remote participant's mic is on (unmuted)")
    peaks = {"mic_while_you": 0, "call_while_guest": 0}

    def watch(seconds: float, key: str, meter):
        end = time.time() + seconds
        while time.time() < end:  # Decider watches the app's live meters
            peaks[key] = max(peaks[key], meter(app_snapshot(app.pid)) or 0)
            time.sleep(0.3)

    def you_say(clip, text):
        proc = speak_locally(clip)
        report.log("YOU", f"speaking on this Mac's mic: \"{text}\"")
        watch(4.0, "mic_while_you", mic_meter)
        rc = proc.wait(timeout=30)
        err = proc.stderr.read().decode(errors="replace").strip() if proc.stderr else ""
        if rc != 0 or err:
            report.log("YOU", f"clip player exited {rc}: {err or 'no error text'}")
        time.sleep(1.0)

    def guest_says(clip, text):
        seconds = remote.play(AUDIO_DIR / clip)
        report.log("GUEST", f"speaking in the meeting ({seconds:.1f}s): \"{text}\"")
        watch(seconds + 1.2, "call_while_guest", call_meter)

    time.sleep(1.0)
    you_say(*HOST_INTRO)
    restarts_before = (api("/api/status").get("capture") or {}).get("tap_restarts", 0)
    original_output = chaos_flip_output(report, "before the guest's first line")
    try:
        guest_says(*CLIPS[0])
    finally:
        if original_output:
            time.sleep(1.0)
            chaos_restore_output(report, original_output)
            time.sleep(2.0)
    if original_output:
        rec = api("/api/status")["recording"]
        report.check(rec["is_recording"] and rec["is_dual_channel"],
                     "Recording survives the output device switching twice", json.dumps(rec))
        restarts_after = (api("/api/status").get("capture") or {}).get("tap_restarts", 0)
        report.log("CHAOS", f"tap restarts {restarts_before} -> {restarts_after}")
    # Crosstalk: both talk at once.
    proc = speak_locally(HOST_CROSSTALK[0])
    seconds = remote.play(AUDIO_DIR / GUEST_CROSSTALK[0])
    report.log("BOTH", f"talking over each other: you \"{HOST_CROSSTALK[1]}\" / guest \"{GUEST_CROSSTALK[1]}\"")
    proc.wait(timeout=30)
    time.sleep(seconds + 1.0)
    guest_says(*CLIPS[1])
    time.sleep(3.0)  # network + jitter buffer tail

    report.check(peaks["mic_while_you"] >= 10, "App's live meter shows your mic while you talk",
                 f"'Your Microphone' peaked at {peaks['mic_while_you']}%")
    report.check(peaks["call_while_guest"] >= 10, "App's live meter shows call audio while the guest talks",
                 f"'Meeting Callers' peaked at {peaks['call_while_guest']}%")

    you_script = " ".join([HOST_INTRO[1], HOST_CROSSTALK[1]])
    guest_script = " ".join([CLIPS[0][1], GUEST_CROSSTALK[1], CLIPS[1][1]])
    script = " ".join([HOST_INTRO[1], CLIPS[0][1], HOST_CROSSTALK[1], GUEST_CROSSTALK[1], CLIPS[1][1]])

    # What the capture did (target, callers watchdog, tap restarts).
    capture = api("/api/status").get("capture") or {}
    report.log("REPORT", f"capture: {json.dumps(capture)}")
    if str(capture.get("target", "")).startswith("Process"):
        report.check(bool(capture.get("watchdog_app")), "Callers-track watchdog is armed on the meeting app",
                     f"watchdog_app={capture.get('watchdog_app')} restarts={capture.get('tap_restarts')}")

    # 4. Decider stops the recording from the app.
    snap = app_snapshot(app.pid)
    stop = decider.find_stop_recording_control(snap)
    report.check(stop is not None, "Decider finds the app's stop-recording control",
                 stop["text"] if stop else "\n".join(snap["table"].splitlines()[:40]))
    report.log("DECIDER", f"pressing app control '{stop['text'][:70]}'")
    ax_driver.press(app.pid, stop["index"])

    # 5. The meetings area must show that the call is being processed.
    indicator = None
    deadline = time.time() + 10
    while time.time() < deadline and not indicator:
        snap = app_snapshot(app.pid)
        indicator = next((e["text"] for e in snap["elements"] if e["text"].startswith("Processing meeting")), None)
        time.sleep(0.5)
    if indicator:
        app.screenshot("phase2b_processing_indicator")
    report.check(indicator is not None, "Decider sees the 'Processing meeting' indicator in the meetings area",
                 indicator or "no processing indicator within 10s of stopping")
    started = time.time()

    # ...and clear it once the meeting is saved.
    new_id = None
    still_processing = True
    deadline = time.time() + PROCESSING_TIMEOUT
    while time.time() < deadline:
        new = [m for m in api("/api/meetings") if m["id"] not in before]
        snap = app_snapshot(app.pid)
        still_processing = any(e["text"].startswith("Processing meeting") for e in snap["elements"])
        failed = next((e["text"] for e in snap["elements"] if e["text"] == "Meeting processing failed"), None)
        report.check(not failed, "App reports no processing failure", failed or "")
        native_recording=api('/api/status')['recording']
        if new and not still_processing and not native_recording['transition_active'] and not native_recording['is_recording']:
            new_id = max(m["id"] for m in new)
            break
        time.sleep(2)
    report.log("REPORT", f"processing took {time.time() - started:.0f}s")
    report.check(not still_processing, "Processing indicator clears when done",
                 "still showing" if still_processing else "cleared")
    report.check(new_id is not None, "Recording was saved as a meeting",
                 f"meeting #{new_id}" if new_id else f"nothing saved within {PROCESSING_TIMEOUT:.0f}s")
    detail = api(f"/api/meetings/{new_id}")
    (report.dir / "recorded_meeting.json").write_text(json.dumps(detail, indent=2))
    if detail.get('audio_path') and Path(detail['audio_path']).is_file():
        shutil.copy2(detail['audio_path'],report.dir/('recorded_audio'+Path(detail['audio_path']).suffix))
    transcript = detail.get("transcript_raw", "")
    report.log("REPORT", f"saved transcript: \"{transcript[:300]}\"")

    report.check(detail.get("platform") == adapter.key, f"Meeting saved with platform '{adapter.key}'",
                 f"saved as '{detail.get('platform')}' / '{detail.get('title')}'")
    cov = coverage(script, transcript)
    report.check(cov >= MIN_TRANSCRIPT_COVERAGE, "Transcript contains both speakers",
                 f"{cov:.0%} of the conversation's words present (need {MIN_TRANSCRIPT_COVERAGE:.0%})")

    turns = detail.get("turns", [])
    turn_list = [(t.get("channel"), t.get("speaker_name"), t.get("text", "")[:50]) for t in turns]
    you_text = " ".join(t["text"] for t in turns if t.get("channel") == 0)
    call_text = " ".join(t["text"] for t in turns if t.get("channel") == 1)
    report.log("REPORT", f"turns: {turn_list}")

    you_cov = coverage(HOST_INTRO[1], you_text)
    report.check(you_cov >= MIN_CALL_CHANNEL_COVERAGE, "Your speech is on the mic channel (Ch1, 'You')",
                 f"{you_cov:.0%} of your intro in channel-0 turns")
    call_cov = coverage(" ".join(t for _, t in CLIPS), call_text)
    report.check(call_cov >= MIN_CALL_CHANNEL_COVERAGE, "Guest speech is on the call channel (Ch2, 'Remote Participant')",
                 f"{call_cov:.0%} of the guest's lines in channel-1 turns")

    # Separation: words only one side said must not show up on the other channel.
    you_only = " ".join(w for w in words(you_script) if w not in set(words(guest_script)))
    guest_only = " ".join(w for w in words(guest_script) if w not in set(words(you_script)))
    you_leak = coverage(you_only, call_text)
    guest_leak = coverage(guest_only, you_text)
    report.check(you_leak <= MAX_CROSS_LEAK, "Your words do not leak into the call channel",
                 f"{you_leak:.0%} of your distinctive words appear in channel-1 turns (max {MAX_CROSS_LEAK:.0%})")
    report.check(guest_leak <= MAX_CROSS_LEAK, "Guest words do not leak into your channel",
                 f"{guest_leak:.0%} of the guest's distinctive words appear in channel-0 turns (max {MAX_CROSS_LEAK:.0%})")

    # Crosstalk: both overlapping lines survive, each on its own side.
    xt_you = coverage(HOST_CROSSTALK[1], you_text)
    xt_guest = coverage(GUEST_CROSSTALK[1], call_text)
    report.check(xt_you >= 0.3 and xt_guest >= 0.3, "Crosstalk: both overlapping lines captured on their own channels",
                 f"your line {xt_you:.0%} in Ch1, guest line {xt_guest:.0%} in Ch2")

    # Capture is stereo; the finished Opus playback is intentionally mixed to
    # mono. Check the measured raw channels and independently decode playback.
    from audio_quality import recording as measure_recording
    audio_path = detail.get("audio_path") or ""
    metrics = measure_recording(audio_path)
    (report.dir/'recorded_audio_metrics.json').write_text(json.dumps(metrics,indent=2))
    proc=api('/api/status').get('processing') or {}
    try:
        assert_saved_meeting(detail, proc, metrics, [(0, you_script), (1, guest_script)])
    except AssertionError as error:
        report.check(False, "Saved meeting meets WER, stereo, and separation limits", str(error))
    else:
        report.check(True, "Saved meeting meets WER, stereo, and separation limits",
                     f"WER limit {MAX_CHANNEL_WER:.2f}, RMS above {RMS_FLOOR}, correlation under {CORRELATION_CEILING}")

    raw_seconds = detail['duration_ms']/1000
    check_playback_file(report, audio_path, raw_seconds, metrics)

    # The transcript belongs to the meetings area only: nothing in dictation history.
    history_after = dictation_history_count()
    report.check(history_after == history_before, "Meeting transcript stays out of the dictation (Mic) history",
                 f"dictation history rows {history_before} → {history_after}")

    view_saved_meeting(app, report, detail)

    # 6. Decider finds the meeting and the guest's words in the app's transcript area.
    title = detail.get("title", "")
    seen: Dict[str, Any] = {}
    deadline = time.time() + 20
    while time.time() < deadline:
        snap = app_snapshot(app.pid)
        seen["listed"] = saved_meeting_is_selected(snap,detail)
        area = visible_meeting_transcript(snap)
        seen["coverage"] = coverage(script, area)
        if seen["listed"] and seen["coverage"] >= MIN_CALL_CHANNEL_COVERAGE:
            break
        time.sleep(2)
    report.save_snapshot("phase2b_app_after_recording", snap)
    verify_playback(app, report, raw_seconds)
    report.check(seen.get("listed"), "Just-recorded meeting remains selected in the app", f"title '{title}'")
    report.check(seen.get("coverage", 0) >= MIN_CALL_CHANNEL_COVERAGE, "Decider reads the conversation in the app's transcript area",
                 f"{seen.get('coverage', 0):.0%} of script words visible under MEETING TRANSCRIPT")
    return detail


def continuation_checks(before, after, ids_before, ids_after, parts_before, parts_after):
    """Independent postconditions; a second history card is not continuation."""
    old_words = before.get('transcript_raw', '')
    return {
        'Continuation keeps the original meeting ID and adds no history card':
            before['id'] == after['id'] and ids_before == ids_after,
        'Continuation increments parts exactly once': parts_after == parts_before + 1,
        'Continuation extends recording duration': after['duration_ms'] > before['duration_ms'] + 1000,
        'Continuation preserves earlier speech': bool(words(old_words)) and coverage(old_words, after.get('transcript_raw', '')) >= .9,
        'Continuation includes the new remote speech': coverage(CONTINUATION_CLIP[1], after.get('transcript_raw', '')) >= MIN_TRANSCRIPT_COVERAGE,
        'New remote speech remains on the call channel': coverage(
            CONTINUATION_CLIP[1], ' '.join(t['text'] for t in after.get('turns', [])
                if t.get('channel') == 1 and t.get('start_ms', 0) >= before['duration_ms'])) >= MIN_CALL_CHANNEL_COVERAGE,
    }


def verify_continuation(app, remote, decider, report, before):
    ids_before = {m['id'] for m in api('/api/meetings')}
    parts_before = meeting_parts(before['id'])
    history_before = dictation_history_count()
    record = decider.find_record_call_control(app_snapshot(app.pid))
    report.check(record is not None, 'Same live call can be recorded again from its UI pill')
    ax_driver.press(app.pid, record['index'], expect=record['text'])
    deadline = time.time() + 20
    while time.time() < deadline:
        if decider.assess_recording(app_snapshot(app.pid))['recording']:
            break
        time.sleep(.5)
    report.check(decider.assess_recording(app_snapshot(app.pid))['recording'], 'Continuation visibly starts recording')
    report.check(api('/api/status')['recording']['is_dual_channel'], 'Continuation uses both audio channels')
    seconds = remote.play(AUDIO_DIR / CONTINUATION_CLIP[0])
    report.log('GUEST', f'Continuation speech: "{CONTINUATION_CLIP[1]}"')
    time.sleep(seconds + 3)
    stop = decider.find_stop_recording_control(app_snapshot(app.pid))
    report.check(stop is not None, 'Continuation has a visible Stop recording control')
    ax_driver.press(app.pid, stop['index'], expect=stop['text'])
    indicator_seen = False
    deadline = time.time() + PROCESSING_TIMEOUT
    after = before
    while time.time() < deadline:
        snap = app_snapshot(app.pid)
        processing = any(e['text'].startswith('Processing meeting') for e in snap['elements'])
        indicator_seen = indicator_seen or processing
        report.check(not any(e['text'] == 'Meeting processing failed' for e in snap['elements']),
                     'Continuation reports no processing failure')
        after = api(f'/api/meetings/{before["id"]}')
        native_recording=api('/api/status')['recording']
        native_busy=native_recording.get('transition_active',False)
        if not processing and not native_busy and not native_recording['is_recording']:
            break
        time.sleep(1)
    report.log('REPORT','Continuation processing observation',visible_pulse_seen=indicator_seen)
    report.check(not processing and not native_busy, 'Continuation finishes processing before result assertions')
    (report.dir / 'continued_meeting.json').write_text(json.dumps(after, indent=2))
    ids_after = {m['id'] for m in api('/api/meetings')}
    for label, ok in continuation_checks(before, after, ids_before, ids_after, parts_before, meeting_parts(before['id'])).items():
        report.check(ok, label)
    report.check(dictation_history_count() == history_before, 'Continuation stays out of dictation history')
    old_audio, new_audio = before.get('audio_path'), after.get('audio_path')
    report.check(bool(old_audio and new_audio) and old_audio != new_audio and not Path(old_audio).exists(),
                 'Successful continuation replaces playback and removes only its old audio')
    continued = None
    if new_audio and Path(new_audio).is_file() and shutil.which("ffmpeg") and shutil.which("ffprobe"):
        from audio_quality import recording as measure_recording
        continued = measure_recording(new_audio)
    check_playback_file(report, new_audio, after['duration_ms'] / 1000, continued)
    snap = app_snapshot(app.pid)
    dismiss = next((e for e in snap['elements'] if e['text'] == 'Dismiss'), None)
    if dismiss:
        ax_driver.press(app.pid, dismiss['index'], expect='Dismiss')
    deadline = time.time() + 15
    while time.time() < deadline:
        snap = app_snapshot(app.pid)
        if saved_meeting_is_selected(snap, after) and coverage(CONTINUATION_CLIP[1], ' '.join(e['text'] for e in snap['elements'])) >= MIN_CALL_CHANNEL_COVERAGE:
            break
        time.sleep(.5)
    report.save_snapshot('phase2b_continuation_ui', snap)
    report.check(saved_meeting_is_selected(snap, after) and coverage(CONTINUATION_CLIP[1], ' '.join(e['text'] for e in snap['elements'])) >= MIN_CALL_CHANNEL_COVERAGE,
                 'Selected meeting UI refreshes with the continuation transcript')
    verify_playback(app, report, after['duration_ms'] / 1000)
    app.screenshot('phase2b_continued_meeting')


AUTO_STOP_LIMIT = 75.0  # detector clearing the call (≤45 s) + the app's 20 s grace + margin


def start_recording_before_call_ends(app, decider, report) -> bool:
    """Records the live call again so the end of the call can stop it."""
    record = decider.find_record_call_control(app_snapshot(app.pid))
    report.check(record is not None, 'Call can be recorded again before it ends')
    ax_driver.press(app.pid, record['index'], expect=record['text'])
    deadline = time.time() + 20
    while time.time() < deadline and not api('/api/status')['recording']['is_recording']:
        time.sleep(.5)
    recording = api('/api/status')['recording']['is_recording']
    report.check(recording, 'Recording is running as the call ends')
    return recording


def verify_auto_stop_after_call(app, report, left_at: float) -> None:
    """Nobody presses Stop: the app stops and saves by itself once the call is gone."""
    while time.time() - left_at < AUTO_STOP_LIMIT and api('/api/status')['recording']['is_recording']:
        time.sleep(1)
    stopped_after = time.time() - left_at
    report.check(not api('/api/status')['recording']['is_recording'],
                 'Recording stops by itself after the call ends', f'{stopped_after:.0f}s after leaving')
    deadline = time.time() + PROCESSING_TIMEOUT
    while time.time() < deadline:
        snap = app_snapshot(app.pid)
        report.check(not any(e['text'] == 'Meeting processing failed' for e in snap['elements']),
                     'Auto-stopped call reports no processing failure')
        busy = api('/api/status')['recording'].get('transition_active', False)
        if not busy and not any(e['text'].startswith('Processing meeting') for e in snap['elements']):
            break
        time.sleep(1)
    snap = app_snapshot(app.pid)
    report.check(not any(e['text'].startswith('Processing meeting') for e in snap['elements']),
                 'Auto-stopped call finishes processing', f'{time.time() - left_at:.0f}s after leaving')
    report.check(not any(e.get('text') == 'Save & View Notes' for e in snap['elements']),
                 'No details popup after the auto-stopped call')
