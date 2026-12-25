import { expect, test } from "bun:test";
import { menuPosition } from "../../../src/shared/menuPosition";

const viewport = { width: 1000, height: 600 };
const menu = { width: 220, height: 160 };

test("a menu opens below its button, right-aligned, when it fits", () => {
    const p = menuPosition({ top: 100, bottom: 130, left: 900, right: 930 }, menu, viewport);
    expect(p.opensBelow).toBe(true);
    expect(p.top).toBe(138);
    expect(p.left).toBe(930 - 220);
});

test("a button near the bottom opens its menu above it, still inside the window", () => {
    const p = menuPosition({ top: 560, bottom: 590, left: 900, right: 930 }, menu, viewport);
    expect(p.opensBelow).toBe(false);
    expect(p.top + Math.min(menu.height, p.maxHeight)).toBeLessThanOrEqual(560);
    expect(p.top).toBeGreaterThanOrEqual(8);
});

test("a menu taller than either side scrolls within the larger one", () => {
    const p = menuPosition({ top: 280, bottom: 310, left: 500, right: 530 }, { width: 220, height: 900 }, viewport);
    expect(p.maxHeight).toBeLessThan(900);
    expect(p.top).toBeGreaterThanOrEqual(8);
    expect(p.top + p.maxHeight).toBeLessThanOrEqual(600);
});

test("a button at the left edge keeps its menu on screen", () => {
    const p = menuPosition({ top: 100, bottom: 130, left: 10, right: 40 }, menu, viewport);
    expect(p.left).toBe(8);
});

test("a right-click menu starts at the pointer and flips left near the right edge", () => {
    const point = (x: number, y: number) => ({ top: y, bottom: y, left: x, right: x });
    expect(menuPosition(point(300, 200), menu, viewport, 2, "start").left).toBe(300);
    expect(menuPosition(point(950, 200), menu, viewport, 2, "start").left).toBe(1000 - 2 - 220);
});

test("a menu below its anchor keeps today's coordinates", () => {
    expect(menuPosition({ top: 100, bottom: 130, left: 900, right: 930 }, menu, viewport)).toEqual({
        top: 138, left: 710, maxHeight: 454, opensBelow: true,
    });
});

test("a menu above its anchor keeps today's coordinates", () => {
    expect(menuPosition({ top: 560, bottom: 590, left: 900, right: 930 }, menu, viewport)).toEqual({
        top: 392, left: 710, maxHeight: 544, opensBelow: false,
    });
});
