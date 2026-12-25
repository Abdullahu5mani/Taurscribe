import { useEffect, useRef } from "react";

// Dialogs open now. One can open while another is still fading out, so the
// page behind comes back only when the last one is gone, whatever the order.
let openDialogs = 0;

/** Moves the keyboard into a dialog, keeps it there, and gives it back on close.
 *  `active` is for a dialog whose component stays mounted while it is closed. */
export function useDialogFocus(onClose: () => void, active = true) {
  const ref = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    if (!active || typeof document === "undefined" || typeof document.getElementById !== "function") return;
    const previous = document.activeElement as HTMLElement | null;
    const root = ref.current;
    const background = document.getElementById("root");
    const covers = !!background && !!root && !background.contains(root);
    if (covers && ++openDialogs === 1) background.inert = true;
    (
      root?.querySelector<HTMLElement>("[data-autofocus]") ??
      root?.querySelector<HTMLElement>("input, textarea, button")
    )?.focus();
    const keys = (event: KeyboardEvent) => {
      const dialogs = Array.from(
        document.querySelectorAll<HTMLElement>(
          '[role="dialog"][aria-modal="true"],[role="alertdialog"][aria-modal="true"]',
        ),
      );
      if (dialogs.length && dialogs[dialogs.length - 1] !== root) return;
      if (event.key === "Escape") {
        event.stopPropagation();
        close.current();
      }
      if (event.key !== "Tab" || !root) return;
      const nodes = Array.from(
        root.querySelectorAll<HTMLElement>(
          'button:not(:disabled),input:not(:disabled),textarea:not(:disabled),select:not(:disabled),a[href],[tabindex="0"]',
        ),
      ).filter((node) => !node.hidden && node.getClientRects().length > 0);
      if (!nodes.length) return;
      const first = nodes[0],
        last = nodes[nodes.length - 1];
      if (
        event.shiftKey &&
        (document.activeElement === first ||
          !root.contains(document.activeElement))
      ) {
        event.preventDefault();
        last.focus();
      } else if (
        !event.shiftKey &&
        (document.activeElement === last ||
          !root.contains(document.activeElement))
      ) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", keys);
    return () => {
      document.removeEventListener("keydown", keys);
      if (covers && --openDialogs === 0) background.inert = false;
      previous?.focus();
    };
  }, [active]);
  return ref;
}
