// The pure math of sceneGeometry.ts: the pointer's flight, markdown-lite, the placement of cards and labels.

import { describe, it, expect } from "vitest";
import * as fc from "fast-check";
import {
  ANSWER_MAX_CHARS,
  CARD_MARGIN,
  EYE_SPEED,
  FLIGHT_MAX_MS,
  FLIGHT_MS,
  LABEL_CLEAR,
  LABEL_GAP,
  arrowHead,
  between,
  cardWidth,
  circleAround,
  estimateLabelSize,
  flightDuration,
  layoutCards,
  lineBoxes,
  parseMarkdownLite,
  placeLabels,
  planFlight,
  poseAt,
  reachIn,
  rectGap,
  type CardIn,
  type Flight,
  type LabelIn,
  type Obstacle,
  type Seat,
} from "./sceneGeometry";

const SCREEN = { w: 1440, h: 900 };
const card = (id: string, anchor: CardIn["anchor"], w = 300, h = 80): CardIn => ({ id, anchor, size: { w, h } });
const rectOf = (c: { x: number; y: number }, w = 300, h = 80) => ({ x: c.x, y: c.y, w, h });
const overlap = (a: { x: number; y: number; w: number; h: number }, b: { x: number; y: number; w: number; h: number }) =>
  a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;

// Two displays side by side that do not line up: right of the first and above the second there is nothing.
const LEFT = { x: 0, y: 0, w: 1440, h: 900 };
const RIGHT = { x: 1440, y: 300, w: 1920, h: 1080 };
const holds = (s: typeof LEFT, p: { x: number; y: number }) => p.x >= s.x - 1e-6 && p.x <= s.x + s.w + 1e-6 && p.y >= s.y - 1e-6 && p.y <= s.y + s.h + 1e-6;
const pointIn = (s: typeof LEFT) => fc.record({ x: fc.integer({ min: s.x, max: s.x + s.w - 1 }), y: fc.integer({ min: s.y, max: s.y + s.h - 1 }) });
const mode = fc.constantFrom("act" as const, "guide" as const);
const given = fc.option(fc.integer({ min: 60, max: 400 }), { nil: undefined });
/** The poses of a flight, one a millisecond. */
const film = (f: Flight) => Array.from({ length: Math.ceil(f.duration) + 1 }, (_, t) => poseAt(f, f.start + Math.min(t, f.duration)));

describe("flight", () => {
  it("acting takes at most 280 ms, guiding between 420 and 1320 ms, and a longer way never less", () => {
    expect(FLIGHT_MS).toEqual({ act: { min: 90, max: 280 }, guide: { min: 420, max: 1320 } });
    expect(FLIGHT_MAX_MS).toBe(1320);
    fc.assert(
      fc.property(fc.double({ min: 0, max: 20000, noNaN: true }), fc.double({ min: 0, max: 500, noNaN: true }), mode, (d, more, m) => {
        const ms = flightDuration(d, m);
        expect(ms).toBeGreaterThanOrEqual(FLIGHT_MS[m].min);
        expect(ms).toBeLessThanOrEqual(FLIGHT_MS[m].max);
        expect(flightDuration(d + more, m)).toBeGreaterThanOrEqual(ms);
        expect(flightDuration(d, "act")).toBeLessThan(flightDuration(d, "guide"));
      }),
    );
  });

  it("guiding shows all of a way over the width of a MacBook's screen", () => {
    expect(reachIn(FLIGHT_MS.guide.max)).toBe(1620);
    expect(planFlight({ x: 0, y: 500 }, { x: 1512, y: 500 }, 0, "guide").skip).toBe(0);
    expect(planFlight({ x: 0, y: 500 }, { x: 1700, y: 500 }, 0, "guide").skip).toBeCloseTo(80);
  });

  it("property: starts where the pointer is, ends exactly on the target, and takes exactly the time it was given", () => {
    fc.assert(
      fc.property(pointIn(LEFT), pointIn(LEFT), mode, given, (a, b, m, ms) => {
        fc.pre(a.x !== b.x || a.y !== b.y);
        const f = planFlight(a, b, 1000, m, { ms });
        if (ms !== undefined) expect(f.duration).toBe(ms);
        expect(poseAt(f, 1000)).toMatchObject({ x: a.x, y: a.y, done: false });
        expect(poseAt(f, 0)).toMatchObject({ x: a.x, y: a.y });
        expect(poseAt(f, 1000 + f.duration)).toEqual({ ...b, opacity: 1, left: 0, done: true });
        expect(poseAt(f, 1e9).done).toBe(true);
      }),
    );
  });

  it("property: keeps to the straight line, only ever gets nearer, and stays on the screen that holds both ends", () => {
    fc.assert(
      fc.property(pointIn(LEFT), pointIn(LEFT), mode, given, (a, b, m, ms) => {
        const d = Math.hypot(b.x - a.x, b.y - a.y);
        fc.pre(d > 1);
        let last = d;
        for (const p of film(planFlight(a, b, 0, m, { ms }))) {
          expect(Math.abs((b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x)) / d).toBeLessThan(1e-6);
          const left = Math.hypot(b.x - p.x, b.y - p.y);
          expect(left).toBeLessThanOrEqual(last + 1e-6);
          expect(holds(LEFT, p)).toBe(true);
          last = left;
        }
      }),
      { numRuns: 60 },
    );
  });

  it("property: is never faster than the eye, however far it goes and however little time there is", () => {
    fc.assert(
      fc.property(pointIn(LEFT), pointIn(RIGHT), mode, given, fc.boolean(), (a, b, m, ms, known) => {
        const f = planFlight(a, b, 0, m, { ms, screens: known ? [LEFT, RIGHT] : undefined });
        const poses = film(f);
        // All steps but the one over the skip.
        const steps = poses.slice(1).map((p, i) => Math.hypot(p.x - poses[i].x, p.y - poses[i].y));
        const fast = steps.filter((s) => s > EYE_SPEED + 1e-6);
        expect(fast.length).toBeLessThanOrEqual(f.skip > 0 ? 1 : 0);
        expect(Math.max(0, ...fast)).toBeLessThanOrEqual(f.skip + EYE_SPEED + 1e-6);
      }),
      { numRuns: 60 },
    );
  });

  it("property: between two displays it is drawn on the one and then on the other, never in the space between", () => {
    fc.assert(
      fc.property(pointIn(LEFT), pointIn(RIGHT), mode, given, fc.boolean(), (a, b, m, ms, back) => {
        const [from, to] = back ? [b, a] : [a, b];
        const poses = film(planFlight(from, to, 0, m, { ms, screens: [LEFT, RIGHT] }));
        for (const p of poses) expect(holds(LEFT, p) || holds(RIGHT, p), JSON.stringify(p)).toBe(true);
      }),
      { numRuns: 60 },
    );
  });

  it("leaves out the middle of a way that is too long: a quarter leaving, the rest arriving, faded at the gap", () => {
    const f = planFlight({ x: 0, y: 0 }, { x: 1000, y: 0 }, 0, "act", { ms: 200 });
    expect([f.leave, f.skip, f.arrive]).toEqual([46.875, 812.5, 140.625]);
    const poses = film(f);
    expect(poses.every((p) => p.x <= f.leave || p.x >= f.leave + f.skip)).toBe(true);
    expect(Math.min(...poses.map((p) => p.opacity))).toBeLessThan(0.1);
    expect(poses[0].opacity).toBe(1);
  });

  it("speeds up, keeps an even speed, and slows down for twice as long", () => {
    const f = planFlight({ x: 0, y: 0 }, { x: 1200, y: 0 }, 0, "guide");
    const poses = film(f);
    const speed = poses.slice(1).map((p, i) => p.x - poses[i].x);
    const even = speed.filter((v) => v > EYE_SPEED - 0.001);
    expect(f.duration).toBe(1040);
    expect(even.length).toBeGreaterThan(540);
    expect(speed.findIndex((v) => v > EYE_SPEED - 0.001)).toBeLessThanOrEqual(160);
    for (let i = 1; i < 160; i++) expect(speed[i]).toBeGreaterThanOrEqual(speed[i - 1] - 1e-9);
    for (let i = 722; i < 1040; i++) expect(speed[i]).toBeLessThanOrEqual(speed[i - 1] + 1e-9);
  });

  it("a way of no length is over at once", () => {
    expect(poseAt(planFlight({ x: 5, y: 5 }, { x: 5, y: 5 }, 0), 0)).toEqual({ x: 5, y: 5, opacity: 1, left: 0, done: true });
  });
});

describe("parseMarkdownLite", () => {
  it("reads bold and inline code inside a paragraph", () => {
    expect(parseMarkdownLite("It is **blue** and `ls -l`.")).toEqual([
      {
        type: "p",
        inline: [
          { t: "text", s: "It is " },
          { t: "b", s: "blue" },
          { t: "text", s: " and " },
          { t: "code", s: "ls -l" },
          { t: "text", s: "." },
        ],
      },
    ]);
  });

  it("reads bullet and numbered lists, grouping consecutive items", () => {
    const b = parseMarkdownLite("Steps:\n- one\n- **two**\n\n1. first\n2) second");
    expect(b.map((x) => x.type)).toEqual(["p", "ul", "ol"]);
    expect(b[1]).toEqual({
      type: "ul",
      items: [[{ t: "text", s: "one" }], [{ t: "b", s: "two" }]],
    });
    expect(b[2]).toMatchObject({ type: "ol", items: [[{ t: "text", s: "first" }], [{ t: "text", s: "second" }]] });
  });

  it("joins the lines of a paragraph and splits paragraphs at blank lines", () => {
    const b = parseMarkdownLite("a\nb\n\nc");
    expect(b).toEqual([
      { type: "p", inline: [{ t: "text", s: "a b" }] },
      { type: "p", inline: [{ t: "text", s: "c" }] },
    ]);
  });

  it("leaves unclosed markers, HTML and links as plain text", () => {
    const b = parseMarkdownLite("**open <b>x</b> [l](http://e.x)");
    expect(b).toEqual([{ type: "p", inline: [{ t: "text", s: "**open <b>x</b> [l](http://e.x)" }] }]);
  });

  it("drops control and direction characters and caps the length", () => {
    const b = parseMarkdownLite("a‮b\u0007c​d");
    expect(b).toEqual([{ type: "p", inline: [{ t: "text", s: "ab cd" }] }]);
    const long = parseMarkdownLite("x".repeat(ANSWER_MAX_CHARS + 500));
    const text = (long[0] as { inline: { s: string }[] }).inline.map((i) => i.s).join("");
    expect(text.length).toBe(ANSWER_MAX_CHARS + 1);
    expect(text.endsWith("…")).toBe(true);
  });

  it("returns nothing for empty text", () => {
    expect(parseMarkdownLite("")).toEqual([]);
    expect(parseMarkdownLite("  \n \n")).toEqual([]);
  });

  it("property: never throws and never emits an empty inline run", () => {
    fc.assert(
      fc.property(fc.string({ maxLength: 400 }), (s) => {
        for (const b of parseMarkdownLite(s)) {
          const runs = b.type === "p" ? [b.inline] : b.items;
          for (const r of runs) for (const i of r) expect(i.s).not.toBe("");
        }
      }),
    );
  });
});

describe("layoutCards", () => {
  it("is at most 40% of the screen wide, capped, and never narrower than 200", () => {
    expect(cardWidth(1440)).toBe(400);
    expect(cardWidth(800)).toBe(320);
    expect(cardWidth(300)).toBe(200);
  });

  it("puts a card below its anchor with the arrow on the top edge pointing at the anchor's centre", () => {
    const [c] = layoutCards([card("a", { x: 600, y: 300, w: 100, h: 20 })], SCREEN, null);
    expect(c.y).toBe(300 + 20 + 12);
    expect(c.arrow?.side).toBe("top");
    // The arrow's x on the screen is the anchor's centre.
    expect(c.x + (c.arrow?.offset ?? 0)).toBeCloseTo(650, 0);
  });

  it("goes above when there is no room below, and beside when neither fits", () => {
    const [above] = layoutCards([card("a", { x: 600, y: 850, w: 100, h: 20 })], SCREEN, null);
    expect(above.arrow?.side).toBe("bottom");
    expect(above.y).toBe(850 - 12 - 80);
    // A tall card beside a tall anchor: neither above nor below fits.
    const [side] = layoutCards([card("a", { x: 100, y: 20, w: 200, h: 860 }, 300, 600)], SCREEN, null);
    expect(side.arrow?.side).toBe("left");
    expect(side.x).toBe(100 + 200 + 12);
  });

  it("keeps a card on screen with its arrow still on the card, for an anchor at the edge", () => {
    const [c] = layoutCards([card("a", { x: 1420, y: 300, w: 20, h: 20 })], SCREEN, null);
    expect(c.x + 300).toBeLessThanOrEqual(SCREEN.w - CARD_MARGIN);
    expect(c.arrow!.offset).toBeLessThanOrEqual(300 - 18);
    expect(c.arrow!.offset).toBeGreaterThanOrEqual(18);
  });

  it("stacks anchored cards for the same anchor without overlap", () => {
    const anchor = { x: 600, y: 300, w: 100, h: 20 };
    const out = layoutCards([card("a", anchor), card("b", anchor), card("c", anchor)], SCREEN, null);
    const rs = out.map((o) => rectOf(o));
    for (let i = 0; i < rs.length; i++) for (let j = i + 1; j < rs.length; j++) expect(overlap(rs[i], rs[j])).toBe(false);
    expect(out.map((o) => o.id)).toEqual(["a", "b", "c"]);
  });

  // `pill` is the pill's OWN rect on this screen (the person can park it anywhere), not the 560 x 260 HUD box. A
  // card with no anchor sits right next to it: above when there is room, else below. "Right next to" = a gap of
  // between 0 and CARD_NEAR points between the card and the pill.
  const CARD_NEAR = 48;

  it("puts a card with no anchor just above the pill, arrow down, and stacks the next one above it", () => {
    const pill = { x: 440, y: 820, w: 560, h: 56 };
    const [a, b] = layoutCards([card("a", null), card("b", null)], SCREEN, pill);
    expect(a.arrow?.side).toBe("bottom");
    const gap = pill.y - (a.y + 80);
    expect(gap, "clear of the pill, and close to it (not 74 points up as if the pill were the 260 high box)").toBeGreaterThanOrEqual(0);
    expect(gap).toBeLessThanOrEqual(CARD_NEAR);
    expect(a.x + 150).toBe(720);
    expect(b.y + 80).toBeLessThanOrEqual(a.y - CARD_MARGIN);
  });

  it("a pill parked mid-screen gets its card above it, over the pill's own centre", () => {
    const pill = { x: 300, y: 400, w: 400, h: 56 };
    const [a] = layoutCards([card("a", null)], SCREEN, pill);
    expect(a.arrow?.side).toBe("bottom");
    expect(a.y + 80).toBeLessThanOrEqual(pill.y);
    expect(pill.y - (a.y + 80)).toBeLessThanOrEqual(CARD_NEAR);
    expect(a.x + (a.arrow?.offset ?? 0)).toBeCloseTo(500, 0);
  });

  it("goes below the pill, arrow up, when the pill is parked near the top and there is no room above it", () => {
    const pill = { x: 440, y: 30, w: 560, h: 56 };
    const [a] = layoutCards([card("a", null)], SCREEN, pill);
    expect(a.arrow?.side).toBe("top");
    const gap = a.y - (pill.y + pill.h);
    expect(gap, "below the pill, not on top of it").toBeGreaterThanOrEqual(0);
    expect(gap).toBeLessThanOrEqual(CARD_NEAR);
    expect(a.x + (a.arrow?.offset ?? 0)).toBeCloseTo(720, 0);
    expect(a.y + 80).toBeLessThanOrEqual(SCREEN.h - CARD_MARGIN);
  });

  it("stacks further cards downwards when they went below the pill", () => {
    const pill = { x: 440, y: 30, w: 560, h: 56 };
    const [a, b, c] = layoutCards([card("a", null), card("b", null), card("c", null)], SCREEN, pill);
    const rs = [a, b, c].map((o) => rectOf(o));
    for (let i = 0; i < rs.length; i++) for (let j = i + 1; j < rs.length; j++) expect(overlap(rs[i], rs[j])).toBe(false);
    for (const r of rs) expect(r.y).toBeGreaterThanOrEqual(pill.y + pill.h);
    expect(b.y).toBeGreaterThanOrEqual(a.y + 80);
    expect(c.y).toBeGreaterThanOrEqual(b.y + 80);
  });

  it("an anchored card ignores the pill", () => {
    const pill = { x: 440, y: 30, w: 560, h: 56 };
    const [withPill] = layoutCards([card("a", { x: 600, y: 300, w: 100, h: 20 })], SCREEN, pill);
    const [without] = layoutCards([card("a", { x: 600, y: 300, w: 100, h: 20 })], SCREEN, null);
    expect(withPill).toEqual(without);
  });

  it("property: a card with no anchor is on screen and never covers the pill, wherever the pill is parked", () => {
    fc.assert(
      fc.property(
        fc.record({
          x: fc.integer({ min: 0, max: 1440 - 560 }),
          y: fc.integer({ min: 0, max: 900 - 56 }),
          w: fc.integer({ min: 120, max: 560 }),
          h: fc.integer({ min: 40, max: 56 }),
        }),
        fc.integer({ min: 30, max: 150 }),
        (pill, h) => {
          const [a] = layoutCards([card("a", null, 300, h)], SCREEN, pill);
          const r = rectOf(a, 300, h);
          expect(r.x).toBeGreaterThanOrEqual(CARD_MARGIN);
          expect(r.y).toBeGreaterThanOrEqual(CARD_MARGIN);
          expect(r.x + 300).toBeLessThanOrEqual(SCREEN.w);
          expect(r.y + h).toBeLessThanOrEqual(SCREEN.h);
          expect(overlap(r, pill), `${JSON.stringify(r)} vs pill ${JSON.stringify(pill)}`).toBe(false);
        },
      ),
    );
  });

  it("works without a pill (a harness): bottom centre", () => {
    const [a] = layoutCards([card("a", null)], SCREEN, null);
    expect(a.x + 150).toBe(720);
    expect(a.y).toBeGreaterThan(SCREEN.h / 2);
  });

  it("property: every card ends up on screen", () => {
    fc.assert(
      fc.property(
        fc.array(
          fc.record({
            anchor: fc.option(
              fc.record({
                x: fc.integer({ min: -200, max: 1700 }),
                y: fc.integer({ min: -200, max: 1100 }),
                w: fc.integer({ min: 0, max: 600 }),
                h: fc.integer({ min: 0, max: 400 }),
              }),
              { nil: null },
            ),
            h: fc.integer({ min: 30, max: 300 }),
          }),
          { maxLength: 5 },
        ),
        (specs) => {
          const out = layoutCards(
            specs.map((s, i) => card(String(i), s.anchor, 300, s.h)),
            SCREEN,
            null,
          );
          out.forEach((o, i) => {
            expect(o.x).toBeGreaterThanOrEqual(CARD_MARGIN);
            expect(o.y).toBeGreaterThanOrEqual(CARD_MARGIN);
            expect(o.x + 300).toBeLessThanOrEqual(SCREEN.w);
            expect(o.y + specs[i].h).toBeLessThanOrEqual(SCREEN.h);
          });
        },
      ),
    );
  });
});

describe("ink geometry", () => {
  it("circleAround is centred on the rect and contains its corners", () => {
    const r = { x: 100, y: 200, w: 80, h: 30 };
    const c = circleAround(r);
    expect([c.cx, c.cy]).toEqual([140, 215]);
    for (const [px, py] of [
      [100, 200],
      [180, 200],
      [100, 230],
      [180, 230],
    ]) {
      expect(((px - c.cx) / c.rx) ** 2 + ((py - c.cy) / c.ry) ** 2).toBeLessThanOrEqual(1.02);
    }
    // A point still gets a visible circle.
    expect(circleAround({ x: 5, y: 5, w: 0, h: 0 })).toMatchObject({ rx: 14, ry: 14 });
  });

  it("arrowHead puts both barbs behind the tip, symmetric about the shaft", () => {
    const [a, b] = arrowHead(0, 0, 100, 0, 14);
    expect(a.x).toBeLessThan(100);
    expect(b.x).toBeLessThan(100);
    expect(a.x).toBeCloseTo(b.x);
    expect(a.y).toBeCloseTo(-b.y);
    expect(Math.hypot(a.x - 100, a.y)).toBeCloseTo(14);
  });

  it("a slanted line counts as small boxes along it, not as the one big box around it", () => {
    const boxes = lineBoxes([
      { x: 0, y: 0 },
      { x: 400, y: 300 },
    ]);
    expect(boxes.length).toBe(8);
    expect(boxes[0]).toMatchObject({ x: 0, y: 0, w: 50, h: 37.5 });
    for (let t = 0; t <= 1; t += 0.05) expect(boxes.some((b) => rectGap(b, { x: 400 * t, y: 300 * t, w: 0, h: 0 }) < 1e-6)).toBe(true);
    expect(lineBoxes([{ x: 3, y: 4 }, { x: 3, y: 4 }])).toEqual([{ x: 3, y: 4, w: 0, h: 0 }]);
    expect(lineBoxes([])).toEqual([]);
  });

  it("the line from a label to its target is the shortest one between them", () => {
    expect(between({ x: 0, y: 0, w: 10, h: 10 }, { x: 50, y: 0, w: 10, h: 10 })).toEqual([{ x: 10, y: 5 }, { x: 50, y: 5 }]);
    expect(between({ x: 0, y: 40, w: 100, h: 10 }, { x: 20, y: 0, w: 20, h: 10 })).toEqual([{ x: 30, y: 40 }, { x: 30, y: 10 }]);
  });

  it("a label with wide letters is as wide as they are", () => {
    expect(estimateLabelSize("\u9001\u4fe1\u9001\u4fe1").w).toBeGreaterThan(estimateLabelSize("Send").w + 20);
    expect(estimateLabelSize("x".repeat(60)).h).toBeGreaterThan(estimateLabelSize("x").h);
  });
});

describe("placeLabels", () => {
  const size = { w: 120, h: 36 };
  const one = (target: LabelIn["target"], obstacles: Obstacle[] = [], seats?: Map<string, Seat>) => {
    const { x, y } = placeLabels([{ id: "l", target, size }], obstacles, SCREEN, seats).get("l")!;
    return { x, y };
  };
  const plate = (p: { x: number; y: number }, s = size) => ({ x: p.x, y: p.y, ...s });
  const target = { x: 400, y: 300, w: 80, h: 30 };
  const rect = (maxW: number, maxH: number) =>
    fc.record({ x: fc.integer({ min: 0, max: 1400 }), y: fc.integer({ min: 0, max: 870 }), w: fc.integer({ min: 0, max: maxW }), h: fc.integer({ min: 0, max: maxH }) });
  const label = (id: string) => fc.record({ id: fc.constant(id), target: rect(300, 200), size: fc.record({ w: fc.integer({ min: 40, max: 340 }), h: fc.constantFrom(36, 58) }) });

  it("stands above what it names, flush with its left edge", () => {
    expect(one(target)).toEqual({ x: 400, y: 300 - LABEL_GAP - 36 });
    expect(one({ x: 400, y: 300, w: 0, h: 0 })).toEqual({ x: 400, y: 254 });
  });

  it("goes below at the top of the screen and moves in at the right edge", () => {
    expect(one({ x: 400, y: 12, w: 200, h: 30 })).toEqual({ x: 400, y: 52 });
    expect(one({ x: 1400, y: 300, w: 20, h: 20 })).toEqual({ x: 1440 - CARD_MARGIN - 120, y: 254 });
  });

  it("property: every label is on the screen and off its target, the other marks and the other labels whenever there is room", () => {
    fc.assert(
      fc.property(fc.tuple(label("a"), label("b"), label("c")), fc.array(rect(260, 180), { maxLength: 8 }), (labels, marks) => {
        const out = placeLabels(labels, marks, SCREEN);
        const at = labels.map((l) => ({ ...plate(out.get(l.id)!, l.size), target: l.target }));
        at.forEach((r, i) => {
          expect(r.x).toBeGreaterThanOrEqual(CARD_MARGIN);
          expect(r.y).toBeGreaterThanOrEqual(CARD_MARGIN);
          expect(r.x + r.w).toBeLessThanOrEqual(SCREEN.w - CARD_MARGIN);
          expect(r.y + r.h).toBeLessThanOrEqual(SCREEN.h - CARD_MARGIN);
          // Eight marks and targets of at most this size never fill the screen.
          expect(rectGap(r, r.target)).toBeGreaterThanOrEqual(LABEL_GAP - 1e-6);
          for (const m of marks) expect(rectGap(r, m)).toBeGreaterThanOrEqual(LABEL_CLEAR - 1e-6);
          for (const other of at.slice(0, i)) expect(rectGap(r, other)).toBeGreaterThanOrEqual(LABEL_CLEAR - 1e-6);
        });
      }),
    );
  });

  it("property: finds the one gap that is left, wherever it is", () => {
    fc.assert(
      fc.property(fc.integer({ min: 20, max: 1280 }), fc.integer({ min: 20, max: 820 }), rect(50, 50), (x, y, t) => {
        // A hole just big enough for the label and its margins, in a wall over the whole screen.
        const hole = { x, y, w: 120 + 2 * LABEL_CLEAR, h: 36 + 2 * LABEL_CLEAR };
        fc.pre(rectGap(hole, t) > LABEL_GAP);
        const wall = [
          { x: 0, y: 0, w: 1440, h: hole.y },
          { x: 0, y: hole.y + hole.h, w: 1440, h: 900 },
          { x: 0, y: 0, w: hole.x, h: 900 },
          { x: hole.x + hole.w, y: 0, w: 1440, h: 900 },
        ];
        expect(one(t, wall)).toEqual({ x: x + LABEL_CLEAR, y: y + LABEL_CLEAR });
      }),
    );
  });

  it("property: stays exactly where it is while nothing is drawn on it, also when a better place becomes free", () => {
    fc.assert(
      fc.property(fc.tuple(label("a"), label("b")), fc.array(rect(260, 180), { maxLength: 6 }), fc.array(rect(260, 180), { maxLength: 6 }), (labels, before, after) => {
        const first = placeLabels(labels, before, SCREEN);
        const room = (l: LabelIn) => ({ x: first.get(l.id)!.x - LABEL_CLEAR, y: first.get(l.id)!.y - LABEL_CLEAR, w: l.size.w + 2 * LABEL_CLEAR, h: l.size.h + 2 * LABEL_CLEAR });
        const clear = after.filter((m) => !labels.some((l) => overlap(room(l), m)));
        expect(placeLabels(labels, clear, SCREEN, first)).toEqual(first);
      }),
      { numRuns: 1000 },
    );
  });

  it("property: goes along with what it names, point for point", () => {
    fc.assert(
      fc.property(rect(300, 200), fc.integer({ min: -30, max: 30 }), fc.integer({ min: -30, max: 30 }), (t, dx, dy) => {
        const seats = placeLabels([{ id: "l", target: t, size }], [], SCREEN);
        const from = seats.get("l")!;
        fc.pre(from.x > 40 && from.y > 40 && from.x < 1270 && from.y < 810);
        expect(one({ ...t, x: t.x + dx, y: t.y + dy }, [], seats)).toEqual({ x: from.x + dx, y: from.y + dy });
      }),
    );
  });

  it("makes room with the smallest move for something drawn on it; the other labels stay, and a new label yields", () => {
    const other = { id: "o", target: { x: 900, y: 500, w: 50, h: 20 }, size };
    const first = placeLabels([{ id: "l", target, size }, other], [], SCREEN);
    // Over the right end of the label.
    const mark = { x: 500, y: 240, w: 100, h: 20 };
    const next = placeLabels([{ id: "new", target, size }, { id: "l", target, size }, other], [mark], SCREEN, first);
    expect(next.get("o")).toEqual(first.get("o"));
    expect(next.get("l")).toMatchObject({ x: 500 - LABEL_CLEAR - 120, y: 254 });
    expect(rectGap(plate(next.get("new")!), plate(next.get("l")!))).toBeGreaterThanOrEqual(LABEL_CLEAR);
  });

  it("a label for a thing inside a circle may be inside it too, but not on its line", () => {
    const circle = { x: 200, y: 100, w: 600, h: 500, hollow: true };
    expect(one(target, [circle])).toEqual({ x: 400, y: 254 });
    const tight = { x: 390, y: 290, w: 100, h: 50, hollow: true };
    expect(one(target, [tight])).toEqual({ x: 400, y: 290 - LABEL_CLEAR - 36 });
  });

  it("with no free place at all it lies on other things before it lies on what it names, and on the screen always", () => {
    const everywhere = { x: 0, y: 0, w: 1440, h: 900 };
    expect(rectGap(plate(one(target, [everywhere])), target)).toBe(LABEL_GAP);
    expect(one(everywhere)).toEqual({ x: CARD_MARGIN, y: CARD_MARGIN });
  });
});
