import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";

/** Adds a file of dev/ to the main window: the box for typed requests, or with `pnpm dev:mock` a made-up backend, so that
 *  the window runs in a normal browser. Only the dev server does this, and nothing in src/ knows of it, so no build can
 *  contain either (src/noDevTools.test.ts). */
const devOnly = (file: string): Plugin => ({
  name: "atlas-dev-only",
  apply: "serve",
  transformIndexHtml: (_html, { path }) => (path === "/index.html" ? [{ tag: "script", attrs: { type: "module", src: file }, injectTo: "head-prepend" }] : []),
});

export default defineConfig(({ mode }) => ({
  plugins: [react(), devOnly(mode === "mock" ? "/dev/mock.ts" : "/dev/typedBox.ts")],
  build: {
    // Atlas needs macOS 15, which has Safari 18.
    target: "safari18",
    rollupOptions: {
      input: { index: "index.html", "atlas-overlay": "atlas-overlay.html" },
    },
  },
  // Tauri shows its own errors, and expects exactly this port (src-tauri/tauri.conf.json).
  clearScreen: false,
  server: { port: 1420, strictPort: true, watch: { ignored: ["**/src-tauri/**"] } },
}));
