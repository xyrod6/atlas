// @vitest-environment node
// Atlas is used by voice. The typed request box and the made-up backend are for developers, so nothing of them may be
// in the files that people install. This builds them for real and looks.
import { build } from "vite";
import { describe, expect, it } from "vitest";

const DEV_ONLY = ["atlas_command", "typed request", "Typed request", "mockIPC", "__TAURI_INTERNALS__.mock", "window.fake", "io.github.xyrod6.atlas/", "signed-out"];

describe("the built windows", () => {
  it("have neither the typed box nor the made-up backend", async () => {
    const out = await build({ logLevel: "silent", build: { write: false } });
    const files = (Array.isArray(out) ? out : [out]).flatMap((o) => ("output" in o ? o.output : []));
    const text = files.map((f) => (f.type === "chunk" ? f.code : String(f.source))).join("\n");
    // The right files were built: what the windows really use is in there.
    expect(files.map((f) => f.fileName)).toEqual(expect.arrayContaining(["index.html", "atlas-overlay.html"]));
    for (const used of ["atlas_confirm_respond", "voice_set", "Hold the keys and say what you want"]) expect(text).toContain(used);
    for (const word of DEV_ONLY) expect(text.includes(word), word).toBe(false);
  }, 60_000);
});
