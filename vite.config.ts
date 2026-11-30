import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import type { Plugin } from "vite";
import { overlayScrollbarsLeanCss } from "./scripts/overlayscrollbars-css";

// @ts-expect-error process is a nodejs global
const host = process.env.TAURI_DEV_HOST;

// Fontsource lists a .woff fallback after each .woff2. Both webviews
// (WKWebView, WebView2) read woff2, so the fallbacks only add ~490 KB to the app.
const woff2Only = (): Plugin => ({
  name: "woff2-only",
  enforce: "pre",
  transform(code, id) {
    if (!id.includes("@fontsource/") || !id.endsWith(".css")) return null;
    return { code: code.replace(/,\s*url\([^)]*\.woff\)\s*format\(['"]woff['"]\)/g, ""), map: null };
  },
});

// https://vite.dev/config/
export default defineConfig(async () => ({
  plugins: [woff2Only(), overlayScrollbarsLeanCss(), react()],
  build: { target: "esnext" },

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  //
  // 1. prevent Vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      // 3. tell Vite to ignore watching `src-tauri`
      ignored: ["**/src-tauri/**"],
    },
  },
}));
