import React from "react";
import ReactDOM from "react-dom/client";
import "overlayscrollbars/overlayscrollbars.css";
// Bundled fonts (work offline): IBM Plex Sans for the interface, IBM Plex Serif
// for transcripts and titles (they're documents),
// IBM Plex Mono only for times, sizes and other figures.
import "@fontsource/ibm-plex-sans/400.css";
import "@fontsource/ibm-plex-sans/500.css";
import "@fontsource/ibm-plex-sans/600.css";
import "@fontsource/ibm-plex-serif/400.css";
import "@fontsource/ibm-plex-serif/500.css";
import "@fontsource/ibm-plex-serif/600.css";
import "@fontsource/ibm-plex-mono/400.css";
import "@fontsource/ibm-plex-mono/500.css";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { initTheme } from "./theme";
import { loadMeetingLiveDefault } from "./utils/meetingLive";

// Disable right-click context menu app-wide (native desktop app behaviour)
document.addEventListener("contextmenu", (e) => e.preventDefault());

const isOverlay = window.location.hash === "#overlay";
const previewView = import.meta.env.DEV && window.location.hash.startsWith("#preview/")
  ? window.location.hash.slice("#preview/".length)
  : null;

if (!isOverlay) { initTheme(); if (!previewView) void loadMeetingLiveDefault(); }

// `import.meta.env.DEV &&` lets the build drop the preview (and its demo
// audio) from release bundles entirely.
if (import.meta.env.DEV && previewView) {
  // Dev-only design preview in a plain browser (see src/dev/Preview.tsx).
  import("./dev/Preview").then(({ Preview }) => {
    ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(<Preview view={previewView} />);
  });
} else if (isOverlay) {
  import("./OverlayApp").then(({ OverlayApp }) => {
    ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
      <React.StrictMode><ErrorBoundary fallback={null}><OverlayApp /></ErrorBoundary></React.StrictMode>
    );
  });
} else {
  // Loaded on demand like the overlay, so the overlay window never parses the app.
  import("./App").then(({ default: App }) => {
    ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
      <React.StrictMode><ErrorBoundary><App /></ErrorBoundary></React.StrictMode>
    );
  });
}
