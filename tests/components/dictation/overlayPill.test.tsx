// The dictation overlay capsule (OverlayPill): the queue badge and its
// wording, "Transcribing N clips…", and the app profile name.
import "../dom";
import { afterEach, expect, test } from "bun:test";
import { installBackend } from "../backend";
import type { LowMemory } from "../../../src/OverlayApp";

await installBackend();
const { render, screen, cleanup } = await import("@testing-library/react");
const { LOW_MEMORY_LABELS, OverlayPill } = await import("../../../src/OverlayApp");
afterEach(() => cleanup());

const base = { elapsedMs: 3000, latencyMs: 400, levels: [0.2, 0.5] };

test("transcribing with earlier clips queued counts this clip too", () => {
    render(<OverlayPill {...base} phase="transcribing" queued={2} />);
    expect(screen.getByTestId("overlay-label").textContent).toBe("Transcribing 3 clips…");
    cleanup();
    render(<OverlayPill {...base} phase="transcribing" queued={0} />);
    expect(screen.getByTestId("overlay-label").textContent).toBe("Transcribing…");
});

test("while recording, the badge counts earlier clips and says which are still transcribing", () => {
    render(<OverlayPill {...base} phase="recording" queued={1} waiting={0} />);
    let badge = screen.getByTestId("overlay-queue-badge");
    expect(badge.textContent).toBe("1");
    expect(badge.title).toBe("1 earlier clip still transcribing");
    expect(badge.querySelector(".ov-queue-spin")).not.toBeNull();
    cleanup();

    render(<OverlayPill {...base} phase="recording" queued={3} waiting={1} />);
    badge = screen.getByTestId("overlay-queue-badge");
    expect(badge.title).toBe("2 still transcribing, 1 transcribed and pasting when you stop");
    cleanup();

    // All transcribed: a check instead of the spinner; they paste once you stop.
    render(<OverlayPill {...base} phase="paused" queued={2} waiting={5} />);
    badge = screen.getByTestId("overlay-queue-badge");
    expect(badge.title).toBe("2 earlier clips transcribed, pasting when you stop");
    expect(badge.querySelector(".ov-queue-spin")).toBeNull();
    expect(badge.querySelector(".ov-queue-ready")).not.toBeNull();
});

test("no badge with nothing queued or outside recording", () => {
    render(<OverlayPill {...base} phase="recording" queued={0} />);
    expect(screen.queryByTestId("overlay-queue-badge")).toBeNull();
    cleanup();
    render(<OverlayPill {...base} phase="transcribing" queued={2} />);
    expect(screen.queryByTestId("overlay-queue-badge")).toBeNull();
});

test("the matched app profile is named on the capsule", () => {
    render(<OverlayPill {...base} phase="recording" profile="Terminal" />);
    expect(screen.getByTestId("overlay-pill").textContent).toContain("Terminal");
    cleanup();
    render(<OverlayPill {...base} phase="recording" />);
    expect(screen.getByTestId("overlay-pill").textContent).not.toContain("Terminal");
});

test("moving to a working microphone is said in place of the waveform", () => {
    const { container } = render(<OverlayPill {...base} phase="recording" micSwitched micWaiting="connecting" />);
    expect(screen.getByTestId("overlay-mic-switched").textContent).toBe("Switched mic");
    expect(container.querySelector(".ov-wave")).toBeNull();
    cleanup();
    render(<OverlayPill {...base} phase="done" micSwitched />);
    expect(screen.queryByTestId("overlay-mic-switched")).toBeNull();
});

test("a microphone that hasn't sent sound yet says it's connecting instead of a flat waveform", () => {
    const { container } = render(<OverlayPill {...base} phase="recording" micWaiting="connecting" />);
    expect(screen.getByTestId("overlay-mic-waiting").textContent).toBe("Connecting mic…");
    expect(container.querySelector(".ov-wave")).toBeNull();
    cleanup();

    const sound = render(<OverlayPill {...base} phase="recording" micWaiting={null} />);
    expect(screen.queryByTestId("overlay-mic-waiting")).toBeNull();
    expect(sound.container.querySelector(".ov-wave")).not.toBeNull();
    cleanup();

    // Paused keeps its paused look.
    render(<OverlayPill {...base} phase="paused" micWaiting="connecting" />);
    expect(screen.queryByTestId("overlay-mic-waiting")).toBeNull();
});

test("every memory notice is said while recording once, and while transcribing for as long as it lasts", () => {
    for (const [notice, label] of Object.entries(LOW_MEMORY_LABELS) as [LowMemory, string][]) {
        const { container } = render(<OverlayPill {...base} phase="recording" lowMemory={notice} lowMemoryNew />);
        expect(screen.getByTestId("overlay-low-memory").textContent).toBe(label);
        expect(container.querySelector(".ov-wave")).toBeNull();
        // Its room comes from the timer.
        expect(screen.getByTestId("overlay-time-label").textContent).toBe("");
        expect(screen.getByTestId("overlay-pill").getAttribute("aria-label")).toContain(label);
        cleanup();
        // Said already: the waveform is back.
        const later = render(<OverlayPill {...base} phase="recording" lowMemory={notice} />);
        expect(later.container.querySelector(".ov-wave")).not.toBeNull();
        cleanup();
        render(<OverlayPill {...base} phase="transcribing" queued={2} lowMemory={notice} />);
        expect(screen.getByTestId("overlay-label").textContent).toBe(notice === "returned" ? "Transcribing 3 clips…" : label);
        cleanup();
        render(<OverlayPill {...base} phase="done" lowMemory={notice} lowMemoryNew />);
        expect(screen.getByTestId("overlay-label").textContent).toBe("Pasted");
        cleanup();
    }
    render(<OverlayPill {...base} phase="transcription_failed" lowMemory="full" />);
    expect(screen.getByTestId("overlay-label").textContent).toBe(LOW_MEMORY_LABELS.full);
});

test("a mic that stays silent says why instead of connecting for ever", () => {
    for (const [why, label] of [["no_sound", "No sound from mic"], ["asking", "Allow the mic"],
        ["not_allowed", "Mic not allowed"], ["reopen", "Reopen Taurscribe"]] as const) {
        const { unmount } = render(<OverlayPill {...base} phase="recording" micWaiting={why} />);
        expect(screen.getByTestId("overlay-mic-waiting").textContent).toBe(label);
        unmount();
    }
});
