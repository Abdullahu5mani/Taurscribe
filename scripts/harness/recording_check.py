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
import shutil
import time
import urllib.error
import urllib.request
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Dict

import ax_driver
from meeting_decider import MeetingDecider, PlanStep  # noqa: F401
from asr_quality import word_error_rate  # noqa: F401

from recording_audio import (  # noqa: F401
    AUDIO_DIR,
    CHAOS,
    HARNESS_DIR,
    LOCAL_MIC_DEVICE,
    PLAYER_BIN,
    PLAYER_SRC,
    _switch_audio,
    _switch_output,
    channel_correlation,
    channel_rms,
    chaos_flip_output,
    chaos_restore_output,
    read_wav,
    restore_default_input,
    speak_locally,
    speak_locally_path,
    use_local_mic,
)
from recording_guest import (  # noqa: F401
    UNMUTE,
    GuestSpeaker,
    HostSpeaker,
    guest_click,
    guest_mute_shortcut,
    guest_snapshot_js,
    guest_unmute,
)
from recording_verify import (  # noqa: F401
    AUTO_STOP_LIMIT,
    CLIPS,
    CONTINUATION_CLIP,
    CORRELATION_CEILING,
    GUEST_CROSSTALK,
    HOST_CROSSTALK,
    HOST_INTRO,
    MAX_CHANNEL_WER,
    MAX_CROSS_LEAK,
    MAX_PLAYBACK_BYTES_PER_SECOND,
    MIN_CALL_CHANNEL_COVERAGE,
    MIN_TRANSCRIPT_COVERAGE,
    OSASCRIPT_TIMEOUT,
    PROCESSING_TIMEOUT,
    RMS_FLOOR,
    USER_APP_SUPPORT,
    _clock_seconds,
    accessible_meter,
    api,
    app_data_dir,
    app_snapshot,
    assert_saved_meeting,
    call_meter,
    check_playback_file,
    continuation_checks,
    control_base,
    control_token,
    coverage,
    dictation_history_count,
    history_db,
    meeting_parts,
    mic_meter,
    run_osascript,
    saved_meeting_is_selected,
    suspend_navigation_models,
    visible_meeting_transcript,
    words,
)


def __getattr__(name: str) -> Any:
    if name == "CONTROL_BASE":
        return control_base()
    if name == "HISTORY_DB":
        return history_db()
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")


def verify_pause_rejected(report, recording: bool):
    """Native contract: idle and dual-channel pause/resume fail without mutation."""
    before = api('/api/status')['recording']
    report.check(before['is_recording'] == recording, 'Pause precondition matches native recording state')
    expected = ("Call recordings can't be paused", "Meeting recordings can't be paused") if recording else ('Not recording',)
    for operation in ('pause', 'resume'):
        request = urllib.request.Request(
            f'{control_base()}/api/capture/{operation}', data=b'', method='POST',
            headers={'Authorization': 'Bearer ' + control_token()})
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
            control_base() + '/api/capture/input', method='POST', data=b'{"name":null}',
            headers={'Authorization': 'Bearer ' + control_token(),
                     'Content-Type': 'application/json'})
        try:
            with urllib.request.urlopen(request, timeout=20) as response:
                code = response.status
        except urllib.error.HTTPError as response:
            code = response.code
        report.check(code == 409 and api('/api/status')['recording'] == before,
                     'Fixture input changes are rejected during active capture without mutation')


def select_app_microphone(app, name, report):
    """Authenticated fixture setup; never changes the persisted user preference."""
    request = urllib.request.Request(
        control_base() + '/api/capture/input', method='POST',
        data=json.dumps({'name': name}).encode(), headers={
            'Authorization': 'Bearer ' + control_token(),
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
                control_base() + '/api/capture/stop', method='POST',
                headers={'Authorization': 'Bearer ' + control_token()})
            with urllib.request.urlopen(request, timeout=PROCESSING_TIMEOUT) as response:
                if not json.loads(response.read()).get('success'):
                    raise AssertionError('Could not stop the test capture before restoring input')
        select_app_microphone(app, original, report)
        report.log('REPORT', 'Restored original native input; persisted microphone preference was not changed')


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
    if not load and any('status LOAD REQUIRED' in e.get('text', '') for e in snap['elements']):
        picker = next((e for e in snap['elements'] if e.get('text', '').startswith('Switch engine or model')), None)
        if picker:
            ax_driver.press(app.pid, picker['index'], expect=picker['text'])
            time.sleep(.3)
            snap = app_snapshot(app.pid)
            active = next((e for e in snap['elements'] if e.get('text', '').startswith('Engine ') and e.get('text', '').endswith(', active')), None)
            report.check(active is not None, 'Current engine is identifiable in the model picker')
            ax_driver.press(app.pid, active['index'], expect=active['text'])
            # A just-launched app may still be listing its models; give it a moment.
            selected = []
            for _ in range(25):
                time.sleep(.2)
                snap = app_snapshot(app.pid)
                selected = [e for e in snap['elements'] if e.get('role') == 'AXRadioButton' and e.get('text', '').startswith('Select model ') and e.get('checked')]
                if selected:
                    break
            report.check(len(selected) == 1, 'Exactly one installed model is selected in the current engine')
            load = selected[0]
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
    transcript = next((e for e in snap['elements'] if e.get('text') == 'Transcript'
                       and e.get('role') in ('AXTab', 'AXRadioButton', 'AXButton')), None)
    report.check(transcript is not None, 'Selected meeting exposes its Transcript tab')
    ax_driver.press(app.pid, transcript['index'], expect=transcript['text'])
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
        native_recording = api('/api/status')['recording']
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
        shutil.copy2(detail['audio_path'], report.dir / ('recorded_audio' + Path(detail['audio_path']).suffix))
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
    (report.dir / 'recorded_audio_metrics.json').write_text(json.dumps(metrics, indent=2))
    proc = api('/api/status').get('processing') or {}
    try:
        assert_saved_meeting(detail, proc, metrics, [(0, you_script), (1, guest_script)])
    except AssertionError as error:
        report.check(False, "Saved meeting meets WER, stereo, and separation limits", str(error))
    else:
        report.check(True, "Saved meeting meets WER, stereo, and separation limits",
                     f"WER limit {MAX_CHANNEL_WER:.2f}, RMS above {RMS_FLOOR}, correlation under {CORRELATION_CEILING}")

    raw_seconds = detail['duration_ms'] / 1000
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
        seen["listed"] = saved_meeting_is_selected(snap, detail)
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
        native_recording = api('/api/status')['recording']
        native_busy = native_recording.get('transition_active', False)
        if not processing and not native_busy and not native_recording['is_recording']:
            break
        time.sleep(1)
    report.log('REPORT', 'Continuation processing observation', visible_pulse_seen=indicator_seen)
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
