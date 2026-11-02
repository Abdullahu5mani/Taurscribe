import { createPortal } from "react-dom";
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { menuPosition, type MenuPlacement } from "../utils/menuPosition";
import "./Menu.css";

/**
 * A menu opened from a button, or at the pointer for a right-click
 * (`anchorPoint`). It renders at the top of the page (so no panel can clip or
 * cover it), sits beside its button or pointer inside the window, and closes
 * on a press outside it, Escape, or the window losing focus, handing focus
 * back to the button. Arrow keys move between items.
 *
 * A menu can show one page of items at a time (`page`): an item with
 * `aria-haspopup="menu"` opens a page (Right arrow or click), and Left arrow
 * goes back (`onBack`). Each new page puts focus on its first item.
 */
export function Menu({ anchorRef, anchorPoint, open, onClose, label, className, id, testId, page, onBack, children }: {
    anchorRef?: RefObject<HTMLElement | null>;
    /** Open at this window position instead of beside `anchorRef`. */
    anchorPoint?: { x: number; y: number } | null;
    open: boolean;
    onClose: () => void;
    label: string;
    className?: string;
    id?: string;
    testId?: string;
    /** Which page of items is showing; a change refocuses the first item. */
    page?: string;
    /** Back from a page to the one that opened it (Left arrow). */
    onBack?: () => void;
    children: ReactNode;
}) {
    const menuRef = useRef<HTMLDivElement>(null);
    const [placement, setPlacement] = useState<MenuPlacement | null>(null);
    const onCloseRef = useRef(onClose);
    onCloseRef.current = onClose;
    const onBackRef = useRef(onBack);
    onBackRef.current = onBack;

    const anchorX = anchorPoint?.x, anchorY = anchorPoint?.y;
    useLayoutEffect(() => {
        // Rebuilt from its coordinates so a new object for the same spot does not re-run this.
        const point = anchorX === undefined || anchorY === undefined ? null : { x: anchorX, y: anchorY };
        if (!open) { setPlacement(null); return; }
        const place = () => {
            const menu = menuRef.current;
            const rect = point
                ? { top: point.y, bottom: point.y, left: point.x, right: point.x }
                : anchorRef?.current?.getBoundingClientRect();
            if (!rect || !menu) return;
            setPlacement(menuPosition(rect, { width: menu.offsetWidth, height: menu.scrollHeight },
                { width: window.innerWidth, height: window.innerHeight }, point ? 2 : 8, point ? "start" : "end"));
        };
        place();
        window.addEventListener("resize", place);
        window.addEventListener("scroll", place, true);
        return () => { window.removeEventListener("resize", place); window.removeEventListener("scroll", place, true); };
        // A page of a different length is placed again.
    }, [open, anchorRef, anchorX, anchorY, page]);

    useEffect(() => {
        if (!open) return;
        const close = (returnFocus: boolean) => {
            onCloseRef.current();
            if (returnFocus) anchorRef?.current?.focus();
        };
        const onPointerDown = (e: PointerEvent) => {
            const target = e.target as Node | null;
            if (!target || menuRef.current?.contains(target) || anchorRef?.current?.contains(target)) return;
            close(false);
        };
        const onKeyDown = (e: KeyboardEvent) => {
            if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); close(true); return; }
            const active = document.activeElement as HTMLElement | null;
            if (e.key === "ArrowRight" && active?.getAttribute("aria-haspopup") === "menu" && menuRef.current?.contains(active)) {
                e.preventDefault(); active.click(); return;
            }
            if (e.key === "ArrowLeft" && onBackRef.current) { e.preventDefault(); onBackRef.current(); return; }
            const items = Array.from(menuRef.current?.querySelectorAll<HTMLElement>('[role^="menuitem"]:not(:disabled)') ?? []);
            if (!items.length || !["ArrowDown", "ArrowUp", "Home", "End"].includes(e.key)) return;
            e.preventDefault();
            const at = items.indexOf(document.activeElement as HTMLElement);
            const next = e.key === "Home" ? 0 : e.key === "End" ? items.length - 1
                : e.key === "ArrowDown" ? (at + 1) % items.length : (at - 1 + items.length) % items.length;
            items[next].focus();
        };
        const onBlur = () => close(false);
        document.addEventListener("pointerdown", onPointerDown, true);
        document.addEventListener("keydown", onKeyDown, true);
        window.addEventListener("blur", onBlur);
        return () => {
            document.removeEventListener("pointerdown", onPointerDown, true);
            document.removeEventListener("keydown", onKeyDown, true);
            window.removeEventListener("blur", onBlur);
        };
    }, [open, anchorRef]);

    // Keyboard users land on the first item once the menu is placed (a hidden
    // element can't take focus).
    const placed = placement !== null;
    useEffect(() => {
        if (open && placed) menuRef.current?.querySelector<HTMLElement>('[role^="menuitem"]:not(:disabled)')?.focus({ preventScroll: true });
    }, [open, placed, page]);

    if (!open) return null;
    const menu = (
        <div ref={menuRef} id={id} data-testid={testId} role="menu" aria-label={label}
            className={`app-menu${placement && !placement.opensBelow ? " app-menu--above" : ""}${className ? ` ${className}` : ""}`}
            // Inline so a menu's own class (sized or styled elsewhere) can't move it.
            style={placement
                ? { position: "fixed", top: placement.top, left: placement.left, right: "auto", bottom: "auto", maxHeight: placement.maxHeight }
                : { position: "fixed", visibility: "hidden", top: 0, left: 0, right: "auto", bottom: "auto" }}>
            {children}
        </div>
    );
    return typeof document !== "undefined" && document.body ? createPortal(menu, document.body) : menu;
}
