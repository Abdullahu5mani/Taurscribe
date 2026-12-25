import "../dom";
import { afterEach, expect, test } from "bun:test";
import { useRef, useState } from "react";

const { render, screen, act, cleanup } = await import("@testing-library/react");
const { useSlidingIndicator } = await import("../../../src/shared/useSlidingIndicator");

afterEach(() => cleanup());

let showTabs: (shown: boolean) => void = () => {};

// Like App: a loading screen first, the tab group only on a later render,
// with the active tab unchanged in between.
function Tabs() {
    const [shown, setShown] = useState(false);
    showTabs = setShown;
    const groupRef = useRef<HTMLDivElement>(null);
    const box = useSlidingIndicator(groupRef, ".active", "mic");
    if (!shown) return <div>Loading…</div>;
    return (
        <div ref={groupRef}>
            <span data-testid="indicator" data-ready={String(box.ready)} />
            <button className="active">Mic</button>
            <button>Files</button>
        </div>
    );
}

test("the highlight appears when the tab group mounts after a loading screen", () => {
    render(<Tabs />);
    act(() => showTabs(true));
    expect(screen.getByTestId("indicator").dataset.ready).toBe("true");
});

test("the highlight is measured again when the tab group is replaced", () => {
    render(<Tabs />);
    act(() => showTabs(true));
    act(() => showTabs(false));
    act(() => showTabs(true));
    expect(screen.getByTestId("indicator").dataset.ready).toBe("true");
});
