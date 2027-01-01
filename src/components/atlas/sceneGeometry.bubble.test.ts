// The pure part of the speech bubble at the AI cursor (sceneGeometry.ts).
//
// API under test (new):
//   placeBubble(cursor: Pt, target: AtlasRect | undefined, screen: {w, h}, size: {w, h}): BubblePlacement
//   BubblePlacement = { rect: AtlasRect; tail: { side: ArrowSide; tip: Pt; offset: number } }
//     - rect: the bubble's box, in the same coordinate space as `cursor` and `target`, fully inside `screen` (origin 0,0).
//     - tail.tip: the point the tail points at: the cursor, as given.
//     - tail.side: the edge of `rect` the tail sits on; the tip lies on the outer side of that edge's line
//       ("left": tip.x <= rect.x, "right": tip.x >= rect.x + rect.w, "top": tip.y <= rect.y, "bottom": tip.y >= rect.y + rect.h).
//     - tail.offset: where along that edge (x for top/bottom, y for left/right, from the rect's own origin) the tail base is,
//       within [0, edge length].
//   clipBubbleText(text: string): string, with BUBBLE_MAX_CHARS = 140 and BUBBLE_MAX_LINES = 3.
// Contract:
//   - Without a target the bubble sits next to the cursor: its gap to the cursor point is between 12 and 48 points (the
//     cursor's own arrow takes ~25 points below and right of the tip), and it never contains the cursor point.
//   - With a target (the rect the cursor is acting on) the bubble never overlaps it, whatever side it has to go to.
//   - Near an edge it flips instead of leaving the screen.

import { describe, it, expect } from "vitest";
import * as fc from "fast-check";
import { BUBBLE_MAX_CHARS, BUBBLE_MAX_LINES, clipBubbleText, placeBubble } from "./sceneGeometry";

type R = { x: number; y: number; w: number; h: number };
const SCREEN = { w: 1440, h: 900 };
const SIZE = { w: 240, h: 56 };

const overlaps = (a: R, b: R) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
const contains = (r: R, p: { x: number; y: number }) => p.x >= r.x && p.x <= r.x + r.w && p.y >= r.y && p.y <= r.y + r.h;
const within = (r: R, s: { w: number; h: number }) => r.x >= 0 && r.y >= 0 && r.x + r.w <= s.w + 1e-6 && r.y + r.h <= s.h + 1e-6;
const gap = (r: R, p: { x: number; y: number }) => {
  const dx = Math.max(r.x - p.x, 0, p.x - (r.x + r.w));
  const dy = Math.max(r.y - p.y, 0, p.y - (r.y + r.h));
  return Math.hypot(dx, dy);
};
const tailIsConsistent = (p: ReturnType<typeof placeBubble>, cursor: { x: number; y: number }) => {
  const { rect, tail } = p;
  expect(tail.tip).toEqual(cursor);
  if (tail.side === "left") expect(tail.tip.x).toBeLessThanOrEqual(rect.x);
  if (tail.side === "right") expect(tail.tip.x).toBeGreaterThanOrEqual(rect.x + rect.w);
  if (tail.side === "top") expect(tail.tip.y).toBeLessThanOrEqual(rect.y);
  if (tail.side === "bottom") expect(tail.tip.y).toBeGreaterThanOrEqual(rect.y + rect.h);
  const len = tail.side === "top" || tail.side === "bottom" ? rect.w : rect.h;
  expect(tail.offset).toBeGreaterThanOrEqual(0);
  expect(tail.offset).toBeLessThanOrEqual(len);
};

describe("placeBubble: next to the cursor", () => {
  it("sits beside the cursor, on screen, clear of the cursor point, with the tail pointing at it", () => {
    const cursor = { x: 700, y: 400 };
    const p = placeBubble(cursor, undefined, SCREEN, SIZE);
    expect(p.rect.w).toBe(SIZE.w);
    expect(p.rect.h).toBe(SIZE.h);
    expect(within(p.rect, SCREEN)).toBe(true);
    expect(contains(p.rect, cursor)).toBe(false);
    expect(gap(p.rect, cursor)).toBeGreaterThanOrEqual(12);
    expect(gap(p.rect, cursor)).toBeLessThanOrEqual(48);
    tailIsConsistent(p, cursor);
  });

  it("is a pure function: the same inputs give the same placement", () => {
    const args = [{ x: 123, y: 456 }, undefined, SCREEN, SIZE] as const;
    expect(placeBubble(...args)).toEqual(placeBubble(...args));
  });

  it("flips to the left of a cursor at the right edge, where there is no room", () => {
    const cursor = { x: SCREEN.w - 20, y: 400 };
    const p = placeBubble(cursor, undefined, SCREEN, SIZE);
    expect(within(p.rect, SCREEN)).toBe(true);
    expect(p.rect.x).toBeLessThan(cursor.x);
    expect(contains(p.rect, cursor)).toBe(false);
    tailIsConsistent(p, cursor);
  });

  it("flips above a cursor at the bottom edge", () => {
    const cursor = { x: 600, y: SCREEN.h - 10 };
    const p = placeBubble(cursor, undefined, SCREEN, SIZE);
    expect(within(p.rect, SCREEN)).toBe(true);
    expect(p.rect.y).toBeLessThan(cursor.y);
    expect(contains(p.rect, cursor)).toBe(false);
    tailIsConsistent(p, cursor);
  });

  it("copes with the bottom-right corner and the top-left corner", () => {
    for (const cursor of [
      { x: SCREEN.w - 1, y: SCREEN.h - 1 },
      { x: 0, y: 0 },
      { x: SCREEN.w, y: 0 },
      { x: 0, y: SCREEN.h },
    ]) {
      const p = placeBubble(cursor, undefined, SCREEN, SIZE);
      expect(within(p.rect, SCREEN), JSON.stringify(cursor)).toBe(true);
      expect(contains(p.rect, cursor), JSON.stringify(cursor)).toBe(false);
      expect(gap(p.rect, cursor), JSON.stringify(cursor)).toBeLessThanOrEqual(48);
      tailIsConsistent(p, cursor);
    }
  });

  it("keeps a cursor that is off screen (a display that was unplugged) from taking the bubble off screen", () => {
    for (const cursor of [
      { x: -300, y: 200 },
      { x: SCREEN.w + 500, y: SCREEN.h + 500 },
    ]) {
      const p = placeBubble(cursor, undefined, SCREEN, SIZE);
      expect(within(p.rect, SCREEN), JSON.stringify(cursor)).toBe(true);
    }
  });

  it("never returns a non-finite rect, even for a NaN cursor", () => {
    const p = placeBubble({ x: NaN, y: Infinity }, undefined, SCREEN, SIZE);
    for (const v of [p.rect.x, p.rect.y, p.rect.w, p.rect.h]) expect(Number.isFinite(v)).toBe(true);
    expect(within(p.rect, SCREEN)).toBe(true);
  });
});

describe("placeBubble: never over the target", () => {
  it("goes around a big target the cursor sits in the middle of", () => {
    const target = { x: 500, y: 300, w: 400, h: 260 };
    const cursor = { x: 700, y: 430 };
    const p = placeBubble(cursor, target, SCREEN, SIZE);
    expect(overlaps(p.rect, target)).toBe(false);
    expect(within(p.rect, SCREEN)).toBe(true);
    tailIsConsistent(p, cursor);
  });

  it("takes the only side with room: a target filling the left of the screen sends the bubble right", () => {
    const screen = { w: 1000, h: 700 };
    const target = { x: 0, y: 0, w: 700, h: 700 };
    const p = placeBubble({ x: 350, y: 350 }, target, screen, SIZE);
    expect(p.rect.x).toBeGreaterThanOrEqual(700);
    expect(within(p.rect, screen)).toBe(true);
  });

  it("takes the only side with room: a target as wide as the screen sends the bubble above or below", () => {
    const screen = { w: 1000, h: 700 };
    const target = { x: 0, y: 200, w: 1000, h: 300 };
    const p = placeBubble({ x: 500, y: 350 }, target, screen, SIZE);
    expect(overlaps(p.rect, target)).toBe(false);
    expect(within(p.rect, screen)).toBe(true);
  });

  it("a target that is only a point (zero size) is still not covered", () => {
    const target = { x: 700, y: 400, w: 0, h: 0 };
    const p = placeBubble({ x: 700, y: 400 }, target, SCREEN, SIZE);
    expect(contains(p.rect, { x: 700, y: 400 })).toBe(false);
  });

  it("property: with room on some side, the bubble is on screen and clear of the target, tail on the cursor", () => {
    fc.assert(
      fc.property(
        fc.record({
          sw: fc.integer({ min: 800, max: 2400 }),
          sh: fc.integer({ min: 600, max: 1400 }),
          bw: fc.integer({ min: 80, max: 340 }),
          bh: fc.integer({ min: 24, max: 90 }),
          tw: fc.integer({ min: 4, max: 220 }),
          th: fc.integer({ min: 4, max: 140 }),
          fx: fc.double({ min: 0, max: 1, noNaN: true }),
          fy: fc.double({ min: 0, max: 1, noNaN: true }),
          cx: fc.double({ min: 0, max: 1, noNaN: true }),
          cy: fc.double({ min: 0, max: 1, noNaN: true }),
        }),
        (g) => {
          const screen = { w: g.sw, h: g.sh };
          const target = { x: g.fx * (g.sw - g.tw), y: g.fy * (g.sh - g.th), w: g.tw, h: g.th };
          // The cursor is somewhere in the target (it is acting on it).
          const cursor = { x: target.x + g.cx * g.tw, y: target.y + g.cy * g.th };
          const p = placeBubble(cursor, target, screen, { w: g.bw, h: g.bh });
          expect(within(p.rect, screen)).toBe(true);
          expect(overlaps(p.rect, target)).toBe(false);
          expect(p.rect.w).toBe(g.bw);
          expect(p.rect.h).toBe(g.bh);
          tailIsConsistent(p, cursor);
        },
      ),
      { numRuns: 300 },
    );
  });

  it("property: with no target the bubble is on screen, beside the cursor and never over it, anywhere on screen", () => {
    fc.assert(
      fc.property(
        fc.integer({ min: 800, max: 2400 }),
        fc.integer({ min: 600, max: 1400 }),
        fc.double({ min: 0, max: 1, noNaN: true }),
        fc.double({ min: 0, max: 1, noNaN: true }),
        fc.integer({ min: 80, max: 340 }),
        fc.integer({ min: 24, max: 90 }),
        (sw, sh, fx, fy, bw, bh) => {
          const screen = { w: sw, h: sh };
          const cursor = { x: fx * sw, y: fy * sh };
          const p = placeBubble(cursor, undefined, screen, { w: bw, h: bh });
          expect(within(p.rect, screen)).toBe(true);
          expect(contains(p.rect, cursor)).toBe(false);
          expect(gap(p.rect, cursor)).toBeGreaterThanOrEqual(12 - 1e-6);
          expect(gap(p.rect, cursor)).toBeLessThanOrEqual(48 + 1e-6);
          tailIsConsistent(p, cursor);
        },
      ),
      { numRuns: 300 },
    );
  });
});

describe("clipBubbleText: at most 3 lines / 140 characters, as safe text", () => {
  it("exports the limits", () => {
    expect(BUBBLE_MAX_CHARS).toBe(140);
    expect(BUBBLE_MAX_LINES).toBe(3);
  });

  it("leaves a short text alone, trimmed", () => {
    expect(clipBubbleText("  Opening Calculator  ")).toBe("Opening Calculator");
  });

  it("cuts a long text to 140 characters including a closing ellipsis", () => {
    const out = clipBubbleText("word ".repeat(200));
    expect([...out].length).toBeLessThanOrEqual(140);
    expect([...out].length).toBeGreaterThan(100);
    expect(out.endsWith("…")).toBe(true);
  });

  it("a text of exactly 140 characters is not cut", () => {
    const t = "a".repeat(140);
    expect(clipBubbleText(t)).toBe(t);
    expect(clipBubbleText(t + "b").endsWith("…")).toBe(true);
  });

  it("counts characters, not UTF-16 units: an emoji is never cut in half", () => {
    const out = clipBubbleText("😀".repeat(300));
    expect([...out].length).toBeLessThanOrEqual(140);
    expect(out).not.toMatch(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])/);
    expect(out).not.toMatch(/(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/);
  });

  it("turns line breaks and control characters into single spaces, and drops direction marks", () => {
    expect(clipBubbleText("one\ntwo\r\n\tthree")).toBe("one two three");
    expect(clipBubbleText("a\u202Eb\u200Bc\u2066d")).toBe("abcd");
  });

  it("an empty or blank text stays empty", () => {
    expect(clipBubbleText("")).toBe("");
    expect(clipBubbleText(" \n\t ")).toBe("");
  });

  it("keeps markup as plain characters (the bubble renders text)", () => {
    expect(clipBubbleText('<img src=x onerror="alert(1)">')).toBe('<img src=x onerror="alert(1)">');
  });

  it("property: any input gives at most 140 characters, no control or direction characters, no leading or trailing space", () => {
    fc.assert(
      fc.property(fc.string({ maxLength: 600 }), fc.fullUnicodeString({ maxLength: 300 }), (a, b) => {
        for (const s of [a, b, a + b]) {
          const out = clipBubbleText(s);
          expect([...out].length).toBeLessThanOrEqual(140);
          expect(out).not.toMatch(/[\p{Cc}\u2028\u2029\u202A-\u202E\u2066-\u2069\u200B-\u200F]/u);
          expect(out).toBe(out.trim());
        }
      }),
      { numRuns: 200 },
    );
  });
});
