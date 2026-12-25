import { expect, test } from "bun:test";
import { popoverPosition } from "../../../src/shared/popoverPosition";

test("a menu near the bottom opens above its control and stays fully visible", () => {
    const p = popoverPosition({ top: 330, bottom: 360, right: 270 }, 300, { width: 380, height: 440 });
    expect(p.opensBelow).toBe(false);
    expect(p.top).toBeGreaterThanOrEqual(40);
    expect(p.top + p.height).toBeLessThanOrEqual(432);
    expect(p.left).toBeGreaterThanOrEqual(8);
    expect(p.left + p.width).toBeLessThanOrEqual(372);
});
test("a popover below its anchor keeps today's coordinates", () => {
    expect(popoverPosition({ top: 80, bottom: 110, right: 400 }, 200, { width: 800, height: 600 })).toEqual({
        top: 118, left: 128, width: 272, height: 200, maxHeight: 474, opensBelow: true,
    });
});

test("a popover above its anchor keeps today's coordinates", () => {
    expect(popoverPosition({ top: 330, bottom: 360, right: 270 }, 300, { width: 380, height: 440 })).toEqual({
        top: 40, left: 8, width: 272, height: 282, maxHeight: 282, opensBelow: false,
    });
});

test("menus adapt to both sides of controls across supported window sizes", () => {
    for (const [width, height] of [[380,440], [480,600], [640,480], [780,730], [900,600], [1280,720]]) {
        for (const top of [70, height / 2, height - 50]) {
            const p = popoverPosition({ top, bottom: top + 30, right: width - 20 }, 500, { width, height });
            expect(p.top).toBeGreaterThanOrEqual(0);
            expect(p.top + p.height).toBeLessThanOrEqual(height - 8);
            expect(p.left + p.width).toBeLessThanOrEqual(width - 8);
        }
    }
});
