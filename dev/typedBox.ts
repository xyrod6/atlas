// For developers only: send Atlas a typed request. Neither this box nor the backend's `atlas_command` is in the app
// that people install (src/noDevTools.test.ts).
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
