#!/usr/bin/env python3
"""Remote participant (guest/host) CDP helpers for unmuting and speech playback."""

from __future__ import annotations

import base64
import re
import time
from pathlib import Path
from typing import Any, Dict

from meeting_decider import MeetingDecider, PlanStep
from recording_audio import read_wav

# "Unmute", "Unmute mic", "unmute my microphone", "Unmute (⌘+Shift+M)", "Turn on microphone"
UNMUTE = PlanStep("Unmute to speak", r"\bunmute\b|^turn on microphone\b", plain_only=False)


def guest_snapshot_js() -> str:
    """Loaded when a guest page is snapped, so importing this module does not start Chrome."""
    from cdp_guest import SNAPSHOT_JS
    return SNAPSHOT_JS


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
        b64 = base64.b64encode(Path(path).read_bytes()).decode()
        self.host._eval(f"window.dispatchEvent(new CustomEvent('taurscribe-play', {{detail: '{b64}'}})); true")
        ch, rate, _, samples = read_wav(str(path))
        return len(samples) / max(ch, 1) / rate
