// The overlay windows cover a whole display, but the menu bar, the notch and the Dock cover a part of it: bubbles and
// cards belong in the usable area. They also keep clear of each other. Everything here is in one window's points.
import { describe, it, expect } from "vitest";
import * as fc from "fast-check";
import { estimateBubbleSize, layoutCards, placeBubble } from "./sceneGeometry";

type R = { x: number; y: number; w: number; h: number };
const overlaps = (a: R, b: R) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
const inside = (r: R, a: R) => r.x >= a.x - 1e-6 && r.y >= a.y - 1e-6 && r.x + r.w <= a.x + a.w + 1e-6 && r.y + r.h <= a.y + a.h + 1e-6;
/** A 1512 x 982 notch display: 38 points of menu bar on top, a Dock of 80 points on the left. */
const AREA: R = { x: 80, y: 38, w: 1432, h: 944 };
const SIZE = { w: 240, h: 56 };

describe("placeBubble: the usable area", () => {
  it("a cursor on the menu bar gets its bubble below the menu bar", () => {
    expect(inside(placeBubble({ x: 700, y: 10 }, undefined, AREA, SIZE).rect, AREA)).toBe(true);
  });

  it("a cursor beside a Dock on the left gets its bubble beside the Dock, not under it", () => {
    expect(inside(placeBubble({ x: 60, y: 500 }, undefined, AREA, SIZE).rect, AREA)).toBe(true);
  });

  it("property: always inside the area, and never over the target when any side has room for it", () => {
    const area = fc.record({ x: fc.integer({ min: -3000, max: 3000 }), y: fc.integer({ min: -2000, max: 2000 }), w: fc.integer({ min: 400, max: 3000 }), h: fc.integer({ min: 300, max: 2000 }) });
    const unit = fc.double({ min: 0, max: 1, noNaN: true });
    fc.assert(
      fc.property(area, unit, unit, unit, unit, fc.integer({ min: 120, max: 340 }), fc.integer({ min: 38, max: 200 }), (a, ux, uy, uw, uh, w, h) => {
        const target = { x: a.x + ux * a.w * 0.9, y: a.y + uy * a.h * 0.9, w: 0, h: 0 };
        target.w = uw * (a.x + a.w - target.x);
        target.h = uh * (a.y + a.h - target.y);
        const tip = { x: target.x + target.w / 2, y: target.y + target.h / 2 };
        const { rect } = placeBubble(tip, target, a, { w, h });
        expect(inside(rect, a)).toBe(true);
        const room = target.x - a.x >= w || a.x + a.w - (target.x + target.w) >= w || target.y - a.y >= h || a.y + a.h - (target.y + target.h) >= h;
        if (room) expect(overlaps(rect, target)).toBe(false);
      }),
      { numRuns: 2000 },
    );
  });

  it("a target that fills the screen leaves no room: the bubble stays beside the cursor instead of going to a far edge", () => {
    const { rect } = placeBubble({ x: 760, y: 500 }, { ...AREA }, AREA, SIZE);
    expect(rect.x).toBeGreaterThan(760);
    expect(rect.x).toBeLessThan(760 + 60);
  });
});

describe("placeBubble: clear of the other things on screen", () => {
  it("takes the next side when the first one is taken", () => {
    const taken = { x: 520, y: 450, w: 300, h: 100 };
    const { rect } = placeBubble({ x: 500, y: 500 }, undefined, AREA, SIZE, [taken]);
    expect(overlaps(rect, taken)).toBe(false);
    expect(inside(rect, AREA)).toBe(true);
  });

  it("property: one other card never ends up under the bubble while the screen has room around the cursor", () => {
    fc.assert(
      fc.property(fc.integer({ min: 500, max: 1000 }), fc.integer({ min: 300, max: 650 }), fc.integer({ min: -250, max: 100 }), fc.integer({ min: -150, max: 100 }), (x, y, dx, dy) => {
        const card = { x: x + dx, y: y + dy, w: 200, h: 60 };
        expect(overlaps(placeBubble({ x, y }, undefined, AREA, SIZE, [card]).rect, card)).toBe(false);
      }),
      { numRuns: 1000 },
    );
  });
});

describe("layoutCards: the usable area", () => {
  it("a card anchored at the top or the bottom of the screen stays off the menu bar and the Dock", () => {
    const area = { x: 0, y: 38, w: 1512, h: 864 }; // Dock at the bottom: 80 points
    const cards = [40, 880].map((y, i) => ({ id: `c${i}`, size: { w: 300, h: 200 }, anchor: { x: 600, y, w: 100, h: 20 } }));
    for (const c of cards) {
      const [p] = layoutCards([c], area, null);
      expect(inside({ x: p.x, y: p.y, ...c.size }, area)).toBe(true);
    }
  });
});

describe("estimateBubbleSize", () => {
  it("gives wide characters the room they take", () => {
    const latin = estimateBubbleSize(["a".repeat(40)]);
    const wide = estimateBubbleSize(["\u6f22".repeat(40)]);
    expect(wide.h).toBeGreaterThan(latin.h);
  });
});
