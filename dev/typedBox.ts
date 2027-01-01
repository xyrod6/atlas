// For developers only: a box to send Atlas a typed request, so that one can try things without speaking. Atlas itself is
// used by voice. Only the dev server adds this file to the window (vite.config.ts), and the backend has `atlas_command`
// only in a build with its developer tools, so neither is in the app that people install (src/noDevTools.test.ts).
import { invoke } from "@tauri-apps/api/core";

const box = document.createElement("form");
box.setAttribute("role", "group");
box.setAttribute("aria-label", "Typed request, for developers");
Object.assign(box.style, { position: "fixed", right: "12px", bottom: "12px", zIndex: "99" });
const input = Object.assign(document.createElement("input"), { placeholder: "dev: typed request", size: 32 });
box.append(input);
box.addEventListener("submit", (e) => {
  e.preventDefault();
  void invoke("atlas_command", { text: input.value }).then(
    () => (input.value = ""),
    (error: unknown) => input.setCustomValidity(String(error)),
  );
});
input.addEventListener("input", () => input.setCustomValidity(""));
document.body.append(box);
