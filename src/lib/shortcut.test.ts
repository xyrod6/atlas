import fc from "fast-check";
import { describe, expect, it } from "vitest";
import { fromKeyPress, keycaps, spokenShortcut } from "./shortcut";

const press = (code: string, mods = "") => ({ code, ctrlKey: mods.includes("c"), altKey: mods.includes("a"), shiftKey: mods.includes("s"), metaKey: mods.includes("m") });

describe("shortcuts", () => {
  it("are drawn in the order of macOS, whatever order they come in", () => {
    expect(keycaps("alt+ctrl+space")).toEqual(["⌃", "⌥", "Space"]);
    expect(keycaps("cmd+shift+KeyK")).toEqual(["⇧", "⌘", "K"]);
    expect(spokenShortcut("ctrl+alt+space")).toBe("Control Option Space");
  });

  it("come from the keys pressed", () => {
    expect(fromKeyPress(press("Space", "ca"))).toBe("ctrl+alt+space");
    expect(fromKeyPress(press("KeyJ", "sm"))).toBe("shift+cmd+j");
    expect(fromKeyPress(press("F6"))).toBe("f6");
  });

  it("wait for the real key, and refuse one that is needed for typing", () => {
    expect(fromKeyPress(press("ControlLeft", "c"))).toBe("more");
    expect(fromKeyPress(press("KeyJ"))).toBeNull();
    expect(fromKeyPress(press("KeyJ", "s"))).toBeNull();
    expect(fromKeyPress(press("AudioVolumeUp", "c"))).toBeNull();
  });

  it("show every key that was pressed: as many caps as keys", () => {
    const key = fc.constantFrom("Space", "KeyA", "Digit7", "ArrowUp", "F12", "Comma", "Enter");
    fc.assert(
      fc.property(key, fc.subarray(["c", "a", "s", "m"], { minLength: 1 }), (code, mods) => {
        fc.pre(mods.join("") !== "s");
        const made = fromKeyPress(press(code, mods.join("")));
        expect(keycaps(made as string)).toHaveLength(mods.length + 1);
      }),
    );
  });
});
