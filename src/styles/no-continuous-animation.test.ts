import { readFileSync, readdirSync } from "node:fs";
import { describe, expect, it } from "vitest";

// A CSS animation that never ends advances on every frame of the display and keeps the compositor busy for good. What
// has to look alive takes a step in JavaScript now and then (usePulse), or moves once and comes to rest.
const FILES = readdirSync("src", { recursive: true, encoding: "utf8" })
  .filter((f) => f.endsWith(".css"))
  .map((f) => `src/${f}`);

describe("no continuous CSS animation", () => {
  it("looks at every stylesheet", () => {
    expect(FILES).toEqual(expect.arrayContaining(["src/styles/pages.css", "src/styles/overlay.css", "src/components/atlas/atlas.css"]));
  });

  it.each(FILES)("%s", (file) => {
    const css = readFileSync(file, "utf8");
    expect(css).not.toMatch(/\binfinite\b/);
  });
});
