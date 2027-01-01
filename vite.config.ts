import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";

/** Only the dev server adds a file of dev/, so no build can contain one (src/noDevTools.test.ts). */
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
