import { invoke } from "@tauri-apps/api/core";

/**
 * Copies text for a Copy button, through the app onto the system clipboard.
 * The WebView's own clipboard (navigator.clipboard) can refuse with
 * NotAllowedError in the macOS and Windows WebViews, so it isn't used.
 */
export function copyText(text: string): Promise<void> {
    return invoke("copy_text_to_clipboard", { text });
}
