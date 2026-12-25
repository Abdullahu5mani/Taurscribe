#!/usr/bin/env python3
"""Recording verification oracles, DB/HTTP queries, and UI meter/selection helpers."""

from __future__ import annotations

import json
import os
import re
import sqlite3
import subprocess
import time
import urllib.request
from pathlib import Path
from typing import Any, Dict, List, Optional

import ax_driver
from asr_quality import word_error_rate

USER_APP_SUPPORT = Path.home() / "Library" / "Application Support" / "Taurscribe"
_KIT_ENV_MARKERS = (
    "TAURSCRIBE_TEST_PROFILE",
    "TAURSCRIBE_HARNESS_PID",
    "TAURSCRIBE_PROVIDER_REPORT_ROOT",
)
OSASCRIPT_TIMEOUT = 30.0


def control_base() -> str:
    """Resolve the control server base URL from the current environment."""
    return f"http://127.0.0.1:{os.environ.get('TAURSCRIBE_CONTROL_PORT', '8766')}"


def control_token() -> str:
    """Resolve the control server bearer token from the current environment."""
    return os.environ["TAURSCRIBE_CONTROL_TOKEN"]


def app_data_dir(*, require_harness_dir: bool = False) -> Path:
    """Resolve the Taurscribe data directory dynamically from the current environment.

    When `require_harness_dir=True` or kit markers are present in `os.environ`,
    `TAURSCRIBE_HARNESS_DATA_DIR` must be explicitly set and must never point
    at the user's real Application Support profile.
    """
    must_be_isolated = require_harness_dir or any(os.environ.get(marker) for marker in _KIT_ENV_MARKERS)
    raw = os.environ.get("TAURSCRIBE_HARNESS_DATA_DIR", "").strip()
    if raw:
        data_dir = Path(raw)
        if must_be_isolated and data_dir.expanduser().resolve() == USER_APP_SUPPORT.resolve():
            raise RuntimeError(
                f"Refusing to target the user profile ({USER_APP_SUPPORT}); "
                "set TAURSCRIBE_HARNESS_DATA_DIR to a disposable kit/harness data directory"
            )
        return data_dir
    if must_be_isolated:
        raise RuntimeError(
            "TAURSCRIBE_HARNESS_DATA_DIR must be set to the kit/harness data directory "
            "(refusing to fall back to the user profile)"
        )
    return USER_APP_SUPPORT


def history_db(*, require_harness_dir: bool = False) -> Path:
    """Resolve transcript_history.db dynamically from the current environment."""
    return app_data_dir(require_harness_dir=require_harness_dir) / "transcript_history.db"


def run_osascript(*scripts: str, timeout: float = OSASCRIPT_TIMEOUT) -> subprocess.CompletedProcess[str]:
    """Run one or more AppleScript `-e` snippets with an explicit timeout.

    `subprocess.run(..., timeout=timeout)` kills `osascript` and raises
    `subprocess.TimeoutExpired` if execution exceeds `timeout`.
    """
    cmd = ["osascript"]
    for script in scripts:
        cmd.extend(["-e", script])
    return subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)


def __getattr__(name: str) -> Any:
    if name == "CONTROL_BASE":
        return control_base()
    if name == "HISTORY_DB":
        return history_db()
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")

# Clips from generate_test_audio.py, with the exact synthesized text.
HOST_INTRO = ("01_host_intro.wav", "Welcome to the Taurscribe architecture review. Today we are verifying dual channel recording and vocal isolation.")
HOST_CROSSTALK = ("03a_crosstalk_host.wav", "Let me interrupt for a moment to discuss the architecture.")
GUEST_CROSSTALK = ("03b_crosstalk_rem.wav", "I am continuing to speak while the host speaks at the exact same time.")
CLIPS = [  # the guest's clean lines
    ("02_remote1_clean1.wav", "Thank you. I am speaker one, and I am speaking clearly from the remote conference room."),
    ("04_remote1_clean2.wav", "Here is another clean statement from speaker one, perfect for candidate snippet cycling."),
]
CONTINUATION_CLIP = ("07_remote1_call2.wav", "Hello again. This is speaker one following up in our second scheduled meeting.")

MAX_CROSS_LEAK = 0.25  # share of one side's distinctive words allowed on the other channel
MIN_TRANSCRIPT_COVERAGE = 0.6   # share of script words found in the transcript
MIN_CALL_CHANNEL_COVERAGE = 0.4  # share of script words found in channel-1 turns
MAX_CHANNEL_WER = 0.45  # ordered words, including insertions and repetitions
RMS_FLOOR = 0.002
CORRELATION_CEILING = 0.5
PROCESSING_TIMEOUT = 240.0  # debug builds transcribe slowly
MAX_PLAYBACK_BYTES_PER_SECOND = 3_500  # 16 kbps Opus is 2,000 B/s plus container
AUTO_STOP_LIMIT = 75.0  # detector clearing the call (≤45 s) + the app's 20 s grace + margin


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
        run_osascript(
            f'tell application "System Events" to set frontmost of (first process whose unix id is {pid}) to true',
            timeout=5,
        )
        time.sleep(0.8)
    raise RuntimeError("Taurscribe accessibility tree remained empty")


def words(text: str) -> List[str]:
    return re.findall(r"[a-z0-9']+", text.lower())


def coverage(expected: str, actual: str) -> float:
    want = words(expected)
    have = set(words(actual))
    return sum(1 for w in want if w in have) / max(len(want), 1)


def api(path: str) -> Any:
    req = urllib.request.Request(
        f"{control_base()}{path}",
        headers={"Authorization": "Bearer " + control_token()},
    )
    with urllib.request.urlopen(req, timeout=20) as r:
        return json.loads(r.read().decode())


def dictation_history_count() -> int:
    """Rows in the dictation (Mic) history. Meeting recordings must not add any."""
    con = sqlite3.connect(f"file:{history_db()}?mode=ro", uri=True)
    try:
        return con.execute("SELECT COUNT(*) FROM transcriptions").fetchone()[0]
    finally:
        con.close()


def meeting_parts(meeting_id: int) -> int:
    connection = sqlite3.connect(f'file:{history_db()}?mode=ro', uri=True)
    try:
        row = connection.execute('SELECT parts FROM meetings WHERE id = ?', (meeting_id,)).fetchone()
        if row is None:
            raise AssertionError(f'Meeting {meeting_id} disappeared')
        return row[0]
    finally:
        connection.close()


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


def _clock_seconds(text: str) -> Optional[int]:
    m = re.match(r"^(\d+):(\d\d)$", text)
    return int(m.group(1)) * 60 + int(m.group(2)) if m else None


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


def accessible_meter(snapshot, label):
    for element in snapshot.get('elements', []):
        if element.get('text') != label or element.get('role') not in ('AXLevelIndicator', 'AXProgressIndicator'):
            continue
        description = element.get('value_description', '')
        match = re.fullmatch(r'(\d+(?:\.\d+)?)%', description)
        try:
            value = float(match.group(1)) if match else float(element.get('value', ''))
            if not match and element.get('value_min') and element.get('value_max'):
                low, high = float(element['value_min']), float(element['value_max'])
                value = (value - low) / (high - low) * 100
            if 0 <= value <= 100:
                return round(value)
        except (ValueError, ZeroDivisionError):
            pass  # An unreadable value means this element is not the meter, so the caller tries the next source.
    return None


def _channel_meter(snapshot: Dict[str, Any], ax_label: str, panel_pattern: str, footer_key: str) -> Optional[int]:
    current = accessible_meter(snapshot, ax_label)
    if current is not None:
        return current
    els = snapshot.get("elements", [])
    for i, e in enumerate(els):
        if re.search(panel_pattern, e["text"], re.I):
            for nxt in els[i + 1:i + 4]:
                m = re.match(r"^(\d+)%$", nxt["text"])
                if m:
                    return int(m.group(1))
    for i, e in enumerate(els):
        if e["text"] == "DUAL-CH":
            tail = [x["text"] for x in els[i:i + 9]]
            if footer_key in tail:
                j = tail.index(footer_key)
                if j + 1 < len(tail) and tail[j + 1].isdigit():
                    return int(tail[j + 1])
    return None


def call_meter(snapshot: Dict[str, Any]) -> Optional[int]:
    """Call-channel level: the telemetry panel's 'Right: Meeting Callers' reading,
    else the footer's compact 'DUAL-CH M n % · S n %' meter."""
    return _channel_meter(snapshot, 'Call audio level', r"meeting callers", "S")


def mic_meter(snapshot: Dict[str, Any]) -> Optional[int]:
    """Mic-channel level: 'Left: Your Microphone' in the panel, else footer 'M n %'."""
    return _channel_meter(snapshot, 'Microphone audio level', r"your microphone", "M")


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
    elements = snapshot.get('elements', [])
    start = next((i for i, e in enumerate(elements) if e.get('text', '').startswith('MEETING TRANSCRIPT')
                  or (e.get('text') == 'Transcript' and e.get('role') in ('AXTab', 'AXRadioButton', 'AXButton'))), None)
    return '' if start is None else ' '.join(e.get('text', '') for e in elements[start:])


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
