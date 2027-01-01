// The pure part of Atlas' things on the screen (no DOM, no IPC): how the pointer travels, where answers, the speech
// bubble and labels go. Everything is in points; "global" means the space of the accessibility interface (top left of
// the primary screen, other screens at signed offsets), "local" means relative to one scene window's screen.

import type { AtlasRect } from "../../lib/atlasIpc";

export interface Pt {
  x: number;
  y: number;
}

// -- The pointer's way ---------------------------------------------------------------------------------------------
//
// The rules, and what they follow from:
//
// 1. STRAIGHT. Whoever watches has to know where the pointer will land long before it does. On a straight line the
//    first few frames already say it; on a curve only the end does. A straight line also never leaves a screen that
//    holds both of its ends.
// 2. NEVER FASTER THAN THE EYE. An eye keeps a moving thing in focus up to about 30 degrees a second. At the usual
//    distance from a Mac one degree is about 48 points, which makes 1.5 points a millisecond. At 60 frames a second that
//    is 25 points from one picture to the next, the size of the pointer: its pictures touch, it reads as one thing that
//    moves, and it needs nothing drawn behind it.
// 3. MOSTLY AT AN EVEN SPEED. The eye follows an even speed best, and an even middle keeps the top speed near the
//    average. It sets off gently, and slows down for twice as long as it sped up: the slowing down is what says "here".
// 4. WHAT DOES NOT FIT IS LEFT OUT, NOT RUSHED. There is never more time than the mode allows (acting: what the hand
//    gives; guiding: what a person waits for gladly). When the way is longer than rule 2 allows in that time, the
//    pointer leaves, skips the middle, and arrives: a quarter of what it shows is the leaving, the rest the arriving.
//    The eye jumps over such distances anyway. The ring at the goal and the line to it, there from the first frame
//    (AtlasCursor), tell it where to jump.
// 5. ONE SCREEN, THEN THE OTHER. Nobody can follow a thing over the edge between two displays. A way to another display
//    always skips from the first to the second, and no time goes by in the space between them, where nothing is drawn.

/** `act`: Atlas is about to do something there, so the time is short and given. `guide`: it only shows the person where
 *  something is. */
export type FlightMode = "act" | "guide";

/** Points per millisecond that the pointer never exceeds (rule 2). */
export const EYE_SPEED = 1.5;
/** Shortest and longest flight, in ms. `act` is what it takes when the backend gives no time of its own. Below the
 *  shortest `guide` the eye, which needs about 200 ms to get going, would come after the landing. The longest shows
 *  1620 points: a MacBook's screen from edge to edge. */
export const FLIGHT_MS: Record<FlightMode, { min: number; max: number }> = {
  act: { min: 90, max: 280 },
  guide: { min: 420, max: 1320 },
};
/** Longest a flight can take in any mode, in ms (what a caller waiting for the landing must allow for). */
export const FLIGHT_MAX_MS = FLIGHT_MS.guide.max;

/** Time to speed up and to slow down, in ms; a short flight gives a quarter of its time to the one and half to the other. */
const speedUp = (ms: number) => Math.min(160, ms / 4);
const slowDown = (ms: number) => Math.min(320, ms / 2);

/** How far the pointer gets in `ms` without ever exceeding `EYE_SPEED`. */
export function reachIn(ms: number): number {
  return EYE_SPEED * (ms - speedUp(ms) / 2 - slowDown(ms) / 2);
}

/** Duration in ms of a flight that shows `way` points: what `EYE_SPEED` asks for, within the mode's bounds. */
export function flightDuration(way: number, mode: FlightMode = "act"): number {
  const { min, max } = FLIGHT_MS[mode];
  const gentle = reachIn(640);
  const ms = way <= gentle ? (way / gentle) * 640 : way / EYE_SPEED + 240;
  return Math.min(max, Math.max(min, ms));
}

export interface Flight {
  from: Pt;
  to: Pt;
  start: number;
  duration: number;
  /** Points of the way that are shown before the skip, points that are skipped (0: none), and points shown after it. */
  leave: number;
  skip: number;
  arrive: number;
}

/** How much of the way from `a` to `b` lies inside `r`, as the distances from `a` at which it starts and ends; null when
 *  none does. */
function within(r: AtlasRect, a: Pt, b: Pt): [number, number] | null {
  const d = Math.hypot(b.x - a.x, b.y - a.y);
  let lo = 0;
  let hi = 1;
  for (const [p, q, min, max] of [
    [a.x, b.x, r.x, r.x + r.w],
    [a.y, b.y, r.y, r.y + r.h],
  ]) {
    if (p === q) {
      if (p < min || p > max) return null;
      continue;
    }
    const t = [(min - p) / (q - p), (max - p) / (q - p)];
    lo = Math.max(lo, Math.min(...t));
    hi = Math.min(hi, Math.max(...t));
  }
  return lo <= hi ? [lo * d, hi * d] : null;
}

/** The flight from `from` to `to`. `ms` is the time the backend waits for it, and then it takes exactly that.
 *  `screens` are the displays' frames in the space of the points; without them the way is taken as on one display. */
export function planFlight(from: Pt, to: Pt, start: number, mode: FlightMode = "act", { ms, screens = [] }: { ms?: number; screens?: AtlasRect[] } = {}): Flight {
  const d = Math.hypot(to.x - from.x, to.y - from.y);
  const way = Math.min(d, reachIn(ms ?? FLIGHT_MS[mode].max));
  let leave = way / 4;
  let arrive = way - leave;
  const holds = (p: Pt) => screens.find((s) => p.x >= s.x && p.x < s.x + s.w && p.y >= s.y && p.y < s.y + s.h);
  const [here, there] = [holds(from), holds(to)];
  if (here && there && here !== there) {
    leave = Math.min(leave, within(here, from, to)?.[1] ?? 0);
    arrive = Math.min(arrive, d - (within(there, from, to)?.[0] ?? d));
  }
  const skip = Math.max(0, d - leave - arrive);
  return { from, to, start, duration: ms ?? flightDuration(leave + arrive, mode), leave, skip, arrive };
}

/** Share of the shown way that is behind the pointer after the share `u` of the time: speeding up over the share `a`, an
 *  even speed, slowing down over the share `b`. Speed and its change have no jumps. */
function progress(u: number, a: number, b: number): number {
  const ramp = (s: number) => s * s * s - (s * s * s * s) / 2;
  const top = 1 / (1 - a / 2 - b / 2);
  if (u < a) return top * a * ramp(u / a);
  if (u > 1 - b) return 1 - top * b * ramp((1 - u) / b);
  return top * (u - a / 2);
}

/** The pointer fades over this many points before and after a skip, so that the gap is not a flicker. */
const SKIP_FADE = 36;

export interface Pose extends Pt {
  /** 0 to 1: under 1 only around a skip. */
  opacity: number;
  /** Points of the shown way that are left. */
  left: number;
  done: boolean;
}

/** Where the pointer is `now` (same clock as `Flight.start`). Exactly `to` once done. */
export function poseAt(f: Flight, now: number): Pose {
  const u = Math.min(1, Math.max(0, (now - f.start) / f.duration));
  const way = f.leave + f.arrive;
  if (u >= 1 - 1e-9 || way < 1e-6) return { ...f.to, opacity: 1, left: 0, done: true };
  const shown = way * progress(u, speedUp(f.duration) / f.duration, slowDown(f.duration) / f.duration);
  const e = (shown < f.leave ? shown : shown + f.skip) / (way + f.skip);
  return {
    x: f.from.x + (f.to.x - f.from.x) * e,
    y: f.from.y + (f.to.y - f.from.y) * e,
    opacity: f.skip > 0 ? Math.min(1, Math.abs(shown - f.leave) / SKIP_FADE) : 1,
    left: way - shown,
    done: false,
  };
}

// -- Markdown-lite ----------------------------------------------------------------------------------------------

export type Inline = { t: "text" | "b" | "code"; s: string };
export type Block = { type: "p"; inline: Inline[] } | { type: "ul" | "ol"; items: Inline[][] };

/** An answer is untrusted (a model wrote it from screen content): at most this many characters are shown. */
export const ANSWER_MAX_CHARS = 1200;

const HAZARD = new RegExp("[\\u2028\\u2029\\u202A-\\u202E\\u2066-\\u2069\\u200B-\\u200F]");

/** Control characters other than newline become spaces; line, paragraph and direction marks are dropped. */
function clean(s: string): string {
  let out = "";
  for (const c of s.slice(0, ANSWER_MAX_CHARS)) {
    if (c === "\n") out += c;
    else if (c === "\r") continue;
    else if (HAZARD.test(c)) continue;
    else out += /\p{Cc}/u.test(c) ? " " : c;
  }
  return out + (s.length > ANSWER_MAX_CHARS ? "…" : "");
}

function inline(s: string): Inline[] {
  const out: Inline[] = [];
  for (const part of s.split(/(\*\*[^*\n]+\*\*|`[^`\n]+`)/)) {
    if (part === "") continue;
    if (part.length > 4 && part.startsWith("**") && part.endsWith("**")) out.push({ t: "b", s: part.slice(2, -2) });
    else if (part.length > 2 && part.startsWith("`") && part.endsWith("`")) out.push({ t: "code", s: part.slice(1, -1) });
    else out.push({ t: "text", s: part });
  }
  return out;
}

const BULLET = /^\s*[-*•]\s+(.*)$/;
const NUMBERED = /^\s*\d+[.)]\s+(.*)$/;

/** Bold, inline code, bullet and numbered lists, paragraphs. Nothing else is interpreted: no links, no HTML (it
 *  stays visible as text), no images. */
export function parseMarkdownLite(text: string): Block[] {
  const blocks: Block[] = [];
  let para: string[] = [];
  const flush = () => {
    if (para.length > 0) blocks.push({ type: "p", inline: inline(para.join(" ")) });
    para = [];
  };
  for (const line of clean(text).split("\n")) {
    const bullet = BULLET.exec(line);
    const numbered = bullet ? null : NUMBERED.exec(line);
    const m = bullet ?? numbered;
    if (m) {
      flush();
      const type = bullet ? "ul" : "ol";
      const last = blocks[blocks.length - 1];
      if (last && last.type === type) last.items.push(inline(m[1]));
      else blocks.push({ type, items: [inline(m[1])] });
    } else if (line.trim() === "") {
      flush();
    } else {
      para.push(line.trim());
    }
  }
  flush();
  return blocks;
}

// -- Answer card placement ----------------------------------------------------------------------------------------

export const CARD_GAP = 12;
export const CARD_MARGIN = 8;
/** With no pill rect at all (a harness), a card with no anchor sits as if a pill's top edge were this far above the
 *  bottom of the screen. */
const HARNESS_PILL_TOP = 154;
/** Width of a card: at most 40% of the screen, never wider than this, never too narrow to read. */
export const CARD_MAX_W = 400;

export function cardWidth(screenW: number): number {
  return Math.round(Math.max(200, Math.min(CARD_MAX_W, screenW * 0.4)));
}

export type ArrowSide = "top" | "bottom" | "left" | "right";

export interface CardIn {
  id: string;
  size: { w: number; h: number };
  /** The anchor rect in this screen's local points, or null for "near the pill". */
  anchor: AtlasRect | null;
}

export interface CardOut {
  id: string;
  x: number;
  y: number;
  /** The edge the arrow sits on and its offset along that edge, in card-local points; null = no arrow. */
  arrow: { side: ArrowSide; offset: number } | null;
}

/** The part of a window's screen that things may be placed in: its usable area (no menu bar, notch or Dock), in the
 *  window's own points. Without `x` and `y` it starts at the window's corner. */
export interface Area {
  x?: number;
  y?: number;
  w: number;
  h: number;
}

const ARROW_INSET = 18;
const clamp = (v: number, lo: number, hi: number) => Math.min(Math.max(v, lo), Math.max(lo, hi));
const overlaps = (a: AtlasRect, b: AtlasRect) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;

/** Place every card in the area `screen`. Anchored cards go below their anchor, else above, right or left
 *  (the first that fits on screen and clears the cards placed before it), with the arrow on the edge facing the
 *  anchor. `pill` is the pill's own rect in this screen's local points. Cards with no anchor stack upwards from just
 *  above it, or downwards from just below it when there is no room above; the arrow points at the pill's centre.
 *  Never overlaps while there is room. */
export function layoutCards(cards: CardIn[], screen: Area, pill: AtlasRect | null): CardOut[] {
  const { x: ox = 0, y: oy = 0 } = screen;
  if (ox !== 0 || oy !== 0) {
    // Worked out from the area's own corner, then moved back.
    const local = (r: AtlasRect | null) => r && { ...r, x: r.x - ox, y: r.y - oy };
    const out = layoutCards(cards.map((c) => ({ ...c, anchor: local(c.anchor) })), { w: screen.w, h: screen.h }, local(pill));
    return out.map((c) => ({ ...c, x: c.x + ox, y: c.y + oy }));
  }
  const placed: AtlasRect[] = [];
  const out: CardOut[] = [];
  const maxX = (w: number) => screen.w - CARD_MARGIN - w;
  const maxY = (h: number) => screen.h - CARD_MARGIN - h;
  const fits = (r: AtlasRect) =>
    r.x >= CARD_MARGIN - 0.5 &&
    r.y >= CARD_MARGIN - 0.5 &&
    r.x + r.w <= screen.w - CARD_MARGIN + 0.5 &&
    r.y + r.h <= screen.h - CARD_MARGIN + 0.5 &&
    !placed.some((p) => overlaps(r, p));

  for (const c of cards) {
    const { w, h } = c.size;
    let rect: AtlasRect;
    let arrow: CardOut["arrow"];
    if (c.anchor) {
      const a = c.anchor;
      const cx = a.x + a.w / 2;
      const cy = a.y + a.h / 2;
      const candidates: { rect: AtlasRect; arrow: CardOut["arrow"] }[] = [
        { rect: { x: clamp(cx - w / 2, CARD_MARGIN, maxX(w)), y: a.y + a.h + CARD_GAP, w, h }, arrow: { side: "top", offset: 0 } },
        { rect: { x: clamp(cx - w / 2, CARD_MARGIN, maxX(w)), y: a.y - CARD_GAP - h, w, h }, arrow: { side: "bottom", offset: 0 } },
        { rect: { x: a.x + a.w + CARD_GAP, y: clamp(cy - h / 2, CARD_MARGIN, maxY(h)), w, h }, arrow: { side: "left", offset: 0 } },
        { rect: { x: a.x - CARD_GAP - w, y: clamp(cy - h / 2, CARD_MARGIN, maxY(h)), w, h }, arrow: { side: "right", offset: 0 } },
      ];
      let pick = candidates.find((k) => fits(k.rect));
      if (!pick) {
        // Nothing clean fits: below the anchor, kept on screen, pushed down past what is already there.
        pick = candidates[0];
        let y = clamp(pick.rect.y, CARD_MARGIN, maxY(h));
        for (const p of [...placed].sort((p, q) => p.y - q.y)) {
          if (overlaps({ ...pick.rect, y }, p)) y = Math.min(p.y + p.h + CARD_MARGIN, maxY(h));
        }
        pick = { ...pick, rect: { ...pick.rect, y, x: clamp(pick.rect.x, CARD_MARGIN, maxX(w)) } };
      }
      rect = pick.rect;
      const side = pick.arrow!.side;
      const offset =
        side === "top" || side === "bottom" ? clamp(cx - rect.x, ARROW_INSET, w - ARROW_INSET) : clamp(cy - rect.y, ARROW_INSET, h - ARROW_INSET);
      arrow = { side, offset };
    } else {
      const cx = pill ? pill.x + pill.w / 2 : screen.w / 2;
      const x = clamp(cx - w / 2, CARD_MARGIN, maxX(w));
      // Above the pill when there is room (stacking upwards past earlier cards in the same column), else below it
      // (stacking downwards). With no pill (a harness) a card sits near the bottom centre, as if above a pill there.
      const aboveEdge = pill ? pill.y : screen.h - HARNESS_PILL_TOP;
      let up = aboveEdge - CARD_GAP - h;
      for (const p of [...placed].sort((p, q) => q.y - p.y)) {
        if (overlaps({ x, y: up, w, h }, p)) up = p.y - CARD_MARGIN - h;
      }
      let y = up;
      let side: ArrowSide = "bottom";
      if (pill && up < CARD_MARGIN) {
        let down = pill.y + pill.h + CARD_GAP;
        for (const p of [...placed].sort((p, q) => p.y - q.y)) {
          if (overlaps({ x, y: down, w, h }, p)) down = p.y + p.h + CARD_MARGIN;
        }
        y = down;
        side = "top";
      }
      y = clamp(y, CARD_MARGIN, maxY(h));
      rect = { x, y, w, h };
      arrow = { side, offset: clamp(cx - x, ARROW_INSET, w - ARROW_INSET) };
    }
    placed.push(rect);
    out.push({ id: c.id, x: Math.round(rect.x), y: Math.round(rect.y), arrow });
  }
  return out;
}

// -- Speech bubble ------------------------------------------------------------------------------------------------

/** What the speech bubble shows is untrusted (the model wrote `say`; the others come from the screen): at most this
 *  many characters, over at most this many lines (the CSS clamps the lines). */
export const BUBBLE_MAX_CHARS = 140;
export const BUBBLE_MAX_LINES = 3;
/** Gap between the bubble and the cursor point (the pointer itself takes ~23 points below and right of it). */
const BUBBLE_CURSOR_GAP = 28;
/** Gap between the bubble and the rect the cursor is acting on. */
const BUBBLE_TARGET_GAP = 14;
/** The tail's base keeps this far from the corners of the bubble (its corners are rounded). */
const TAIL_INSET = 14;

export interface BubblePlacement {
  rect: AtlasRect;
  /** `side` is the edge of `rect` the tail sits on, `offset` where along that edge (x for top/bottom, y for
   *  left/right, from the rect's own origin), `tip` the point it points at: the cursor. */
  tail: { side: ArrowSide; tip: Pt; offset: number };
}

/** A bubble's text as one safe line of at most `BUBBLE_MAX_CHARS` characters: control characters and runs of
 *  whitespace become one space, direction and zero-width marks are dropped, a longer text is cut with an ellipsis.
 *  The result is for rendering as text, never as markup. */
export function clipBubbleText(text: string): string {
  const flat = text
    .replace(new RegExp(HAZARD.source, "gu"), "")
    .replace(/\p{Cc}/gu, " ")
    .replace(/\s+/g, " ")
    .trim();
  const chars = [...flat];
  if (chars.length <= BUBBLE_MAX_CHARS) return flat;
  return chars.slice(0, BUBBLE_MAX_CHARS - 1).join("").trimEnd() + "…";
}

const BUBBLE_FONT = 13.5;
const BUBBLE_PAD_X = 14;
const BUBBLE_PAD_Y = 10;
const BUBBLE_ROW_GAP = 4;
export const BUBBLE_MIN_W = 120;
export const BUBBLE_MAX_W = 340;

/** Characters drawn about twice as wide as a Latin letter: CJK, Hangul, kana, full-width forms and emoji. */
const WIDE = /[\u1100-\u115F\u2E80-\uA4CF\uAC00-\uD7A3\uF900-\uFAFF\uFE30-\uFE6F\uFF00-\uFF60\uFFE0-\uFFE6]|\p{Extended_Pictographic}/u;
const columns = (t: string) => [...t].reduce((n, c) => n + (WIDE.test(c) ? 1.8 : 1), 0);

/** A bubble's size before it has been measured (the first render; the scene then uses the real size): its rows
 *  are `texts`, 13.5 px text at about 0.56 em per character (a little generous, so a wrapped line never spills out of
 *  the reserved room), each row at most `BUBBLE_MAX_LINES` lines. */
export function estimateBubbleSize(texts: string[]): { w: number; h: number } {
  const perChar = BUBBLE_FONT * 0.56;
  const widest = Math.max(1, ...texts.map(columns));
  const w = Math.min(BUBBLE_MAX_W, Math.max(BUBBLE_MIN_W, Math.ceil(widest * perChar) + 2 * BUBBLE_PAD_X));
  const inner = w - 2 * BUBBLE_PAD_X;
  const lines = texts.reduce((n, t) => n + Math.min(BUBBLE_MAX_LINES, Math.max(1, Math.ceil((columns(t) * perChar) / inner))), 0);
  const h = lines * Math.round(BUBBLE_FONT * 1.4) + Math.max(0, texts.length - 1) * BUBBLE_ROW_GAP + 2 * BUBBLE_PAD_Y;
  return { w, h };
}

/** Where a bubble of `size` goes for an AI cursor at `cursor` in the area `screen` (everything in the same space).
 *  Next to the cursor (or next to `target`, the rect the cursor is acting on, which it never covers while any side has
 *  room): right, left, below, above, then the corners, then beyond what is in the way; the first that is fully in the area and clear of `avoid` (the
 *  other things on screen), else the first that is fully in the area. A target with no room on any side is let go: the
 *  bubble then keeps clear of the cursor alone. The tail points at the cursor. Pure. */
export function placeBubble(
  cursor: Pt,
  target: AtlasRect | undefined,
  screen: Area,
  size: { w: number; h: number },
  avoid: AtlasRect[] = [],
): BubblePlacement {
  const { w, h } = size;
  const { x: ox = 0, y: oy = 0 } = screen;
  const tip: Pt = {
    x: Number.isFinite(cursor.x) ? cursor.x : ox + screen.w / 2,
    y: Number.isFinite(cursor.y) ? cursor.y : oy + screen.h / 2,
  };
  // What the bubble keeps clear of: the target, grown to take in the cursor; with no target, the cursor itself.
  const gap = target ? BUBBLE_TARGET_GAP : BUBBLE_CURSOR_GAP;
  const x0 = target ? Math.min(target.x, tip.x) : tip.x;
  const y0 = target ? Math.min(target.y, tip.y) : tip.y;
  const keep: AtlasRect = {
    x: x0,
    y: y0,
    w: (target ? Math.max(target.x + target.w, tip.x) : tip.x) - x0,
    h: (target ? Math.max(target.y + target.h, tip.y) : tip.y) - y0,
  };
  const maxX = ox + screen.w - w;
  const maxY = oy + screen.h - h;
  const midY = clamp(tip.y - h / 2, oy, maxY);
  const midX = clamp(tip.x - w / 2, ox, maxX);
  const right = keep.x + keep.w + gap;
  const left = keep.x - gap - w;
  const below = keep.y + keep.h + gap;
  const above = keep.y - gap - h;
  const sides: AtlasRect[] = [
    { x: right, y: midY, w, h },
    { x: left, y: midY, w, h },
    { x: midX, y: below, w, h },
    { x: midX, y: above, w, h },
  ];
  const corners = [below, above].flatMap((y) => [right, left].map((x) => ({ x, y, w, h })));
  // Beyond a thing that lies around the cursor itself.
  const past = avoid.flatMap((o) => [
    { x: Math.max(right, o.x + o.w + CARD_MARGIN), y: midY, w, h },
    { x: Math.min(left, o.x - CARD_MARGIN - w), y: midY, w, h },
    { x: midX, y: Math.max(below, o.y + o.h + CARD_MARGIN), w, h },
    { x: midX, y: Math.min(above, o.y - CARD_MARGIN - h), w, h },
  ]);
  const inArea = (r: AtlasRect) => r.x >= ox && r.y >= oy && r.x <= maxX && r.y <= maxY;
  const covers = (r: AtlasRect) =>
    overlaps(r, keep) || (tip.x >= r.x && tip.x <= r.x + r.w && tip.y >= r.y && tip.y <= r.y + r.h);
  const free = (r: AtlasRect) => !avoid.some((o) => overlaps(r, o));
  let rect = [...sides, ...corners, ...past].find((r) => inArea(r) && !covers(r) && free(r)) ?? sides.find((r) => inArea(r) && !covers(r));
  if (!rect) {
    // No side has room for the bubble and its gap (a cursor off screen, a big target): the side that covers the
    // least, pushed into the area.
    const area = (a: AtlasRect, b: AtlasRect) =>
      Math.max(0, Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x)) * Math.max(0, Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y));
    const pushed = sides.map((r) => ({ ...r, x: clamp(r.x, ox, maxX), y: clamp(r.y, oy, maxY) }));
    rect = pushed.reduce((best, r) => (area(r, keep) < area(best, keep) ? r : best), pushed[0]);
    if (target && overlaps(rect, target)) return placeBubble(tip, undefined, screen, size, avoid);
  }
  return { rect, tail: tailTo(rect, tip) };
}

/** The tail from `rect` to `tip`: on the edge `tip` lies farthest beyond, its base level with `tip` (kept off the
 *  rounded corners). */
function tailTo(rect: AtlasRect, tip: Pt): BubblePlacement["tail"] {
  const beyond: [ArrowSide, number][] = [
    ["left", rect.x - tip.x],
    ["right", tip.x - (rect.x + rect.w)],
    ["top", rect.y - tip.y],
    ["bottom", tip.y - (rect.y + rect.h)],
  ];
  const side = beyond.reduce((best, b) => (b[1] > best[1] ? b : best))[0];
  const horizontal = side === "top" || side === "bottom";
  const len = horizontal ? rect.w : rect.h;
  const inset = Math.min(TAIL_INSET, len / 2);
  const offset = clamp(horizontal ? tip.x - rect.x : tip.y - rect.y, inset, len - inset);
  return { side, tip, offset };
}

// -- Ink ----------------------------------------------------------------------------------------------------------

/** The ellipse that circles `r`: a little wider than the rect's own inscribed ellipse so the corners are inside. */
export function circleAround(r: AtlasRect): { cx: number; cy: number; rx: number; ry: number } {
  return {
    cx: r.x + r.w / 2,
    cy: r.y + r.h / 2,
    rx: Math.max(14, (r.w / 2) * Math.SQRT2 * 0.92 + 4),
    ry: Math.max(14, (r.h / 2) * Math.SQRT2 * 0.92 + 4),
  };
}

/** The two barbs of an arrow head at (x2, y2) for a shaft from (x1, y1), each `len` long, spread 28 degrees. */
export function arrowHead(x1: number, y1: number, x2: number, y2: number, len = 14): [Pt, Pt] {
  const back = Math.atan2(y1 - y2, x1 - x2);
  const spread = (28 * Math.PI) / 180;
  return [
    { x: x2 + len * Math.cos(back + spread), y: y2 + len * Math.sin(back + spread) },
    { x: x2 + len * Math.cos(back - spread), y: y2 + len * Math.sin(back - spread) },
  ];
}

// Where a label goes. What a label needs, in this order:
//
// 1. It can be read: all of it on the screen, and nothing it covers or is covered by. These are limits, not prices to
//    weigh against each other: as long as the screen has a free place that is big enough, the label gets one. (Trying a
//    few fixed sides and taking the least bad one covers things although there is room next to them.)
// 2. It belongs to what it names: as close to it as the limits allow. Its own place is above, flush with the left edge,
//    as a heading stands over what it heads; the pointer hangs below and to the right of its point, and so does the name
//    at the pointer, so up there they never meet.
// 3. It stays. People are reading it while Atlas goes on drawing. A label that has a place keeps it, also when a better
//    one becomes free, and goes along when the thing it names moves. Only something drawn right on it makes it move, and
//    then to the nearest free place. Labels that stand go before new ones.

/** Room between a label and the thing it names. */
export const LABEL_GAP = 10;
/** Room between a label and everything else. */
export const LABEL_CLEAR = 6;
/** Being a point further from the named thing is as bad as moving this many points. */
const LABEL_PULL = 3;

/** Something a label must not lie on. A `hollow` one is an outline: a label for something inside it may be inside too, as
 *  long as it keeps off the line. */
export interface Obstacle extends AtlasRect {
  hollow?: boolean;
}

/** Where a label is, and where the thing it names was when it got there. */
export interface Seat extends Pt {
  target: AtlasRect;
}

export interface LabelIn {
  id: string;
  target: AtlasRect;
  size: { w: number; h: number };
}

/** The distance between two rects, 0 when they touch. */
export function rectGap(a: AtlasRect, b: AtlasRect): number {
  return Math.hypot(Math.max(0, b.x - a.x - a.w, a.x - b.x - b.w), Math.max(0, b.y - a.y - a.h, a.y - b.y - b.h));
}

const contains = (a: AtlasRect, b: AtlasRect) => a.x <= b.x && a.y <= b.y && a.x + a.w >= b.x + b.w && a.y + a.h >= b.y + b.h;

/** The free place for a label of `size` nearest to `want`. `solid` are rects with their margins already added.
 *
 *  Why it finds one whenever there is one: push any free label left and then up until something stops it. It then
 *  touches, on each axis, the edge of the room or of an obstacle. All those places are tried. */
function nearestFree(want: Pt, size: { w: number; h: number }, target: AtlasRect, room: AtlasRect, solid: AtlasRect[]): Pt | null {
  const { w, h } = size;
  const [maxX, maxY] = [room.x + room.w - w, room.y + room.h - h];
  const fitsX = (x: number) => x >= room.x && x <= maxX;
  const fitsY = (y: number) => y >= room.y && y <= maxY;
  const free = (p: Pt) => solid.every((r) => p.x + w <= r.x || p.x >= r.x + r.w || p.y + h <= r.y || p.y >= r.y + r.h);
  if (fitsX(want.x) && fitsY(want.y) && free(want)) return want;
  const xs = [...new Set([want.x, room.x, maxX, ...solid.flatMap((r) => [r.x - w, r.x + r.w])])].filter(fitsX);
  const ys = [...new Set([want.y, room.y, maxY, ...solid.flatMap((r) => [r.y - h, r.y + r.h])])].filter(fitsY);
  let best: Pt | null = null;
  let price = Infinity;
  for (const x of xs) {
    for (const y of ys) {
      const k = Math.hypot(x - want.x, y - want.y) + LABEL_PULL * rectGap({ x, y, w, h }, target);
      if (k < price && free({ x, y })) {
        best = { x, y };
        price = k;
      }
    }
  }
  return best;
}

/** A place for every label, by the rules above, in this screen's local points. `seats` is what the last call gave for
 *  these labels. Only when the screen has no free place for a label at all does it lie on other things, and on the thing
 *  it names only when that leaves no room beside it. */
export function placeLabels(labels: LabelIn[], obstacles: Obstacle[], screen: { w: number; h: number }, seats: ReadonlyMap<string, Seat> = new Map()): Map<string, Seat> {
  const room: AtlasRect = { x: CARD_MARGIN, y: CARD_MARGIN, w: screen.w - 2 * CARD_MARGIN, h: screen.h - 2 * CARD_MARGIN };
  const grow = (r: AtlasRect, by: number): AtlasRect => ({ x: r.x - by, y: r.y - by, w: r.w + 2 * by, h: r.h + 2 * by });
  const out = new Map<string, Seat>();
  const placed: AtlasRect[] = [];
  const put = (l: LabelIn, p: Pt) => {
    out.set(l.id, { ...p, target: l.target });
    placed.push(grow({ ...p, ...l.size }, LABEL_CLEAR));
  };
  const solidFor = ({ target: t }: LabelIn) => [
    grow(t, LABEL_GAP),
    ...placed,
    ...obstacles.flatMap((o) => {
      if (!o.hollow || !contains(o, t)) return [grow(o, LABEL_CLEAR)];
      const [right, bottom] = [o.x + o.w, o.y + o.h];
      return [
        { x: o.x, y: o.y, w: o.w, h: 0 },
        { x: o.x, y: bottom, w: o.w, h: 0 },
        { x: o.x, y: o.y, w: 0, h: o.h },
        { x: right, y: o.y, w: 0, h: o.h },
      ].map((edge) => grow(edge, LABEL_CLEAR));
    }),
  ];
  /** Where it stood, moved along with the thing it names. */
  const carried = (l: LabelIn): Pt | null => {
    const s = seats.get(l.id);
    return s ? { x: s.x + l.target.x - s.target.x, y: s.y + l.target.y - s.target.y } : null;
  };

  const rest: LabelIn[] = [];
  for (const l of labels) {
    const at = carried(l);
    const r = at && { ...at, ...l.size };
    if (r && contains(room, r) && !solidFor(l).some((o) => overlaps(r, o))) put(l, at);
    else rest.push(l);
  }
  for (const l of [...rest.filter((x) => seats.has(x.id)), ...rest.filter((x) => !seats.has(x.id))]) {
    const own = { x: l.target.x, y: l.target.y - LABEL_GAP - l.size.h };
    const want = carried(l) ?? own;
    put(
      l,
      nearestFree(want, l.size, l.target, room, solidFor(l)) ??
        nearestFree(want, l.size, l.target, room, [l.target]) ?? {
          x: clamp(own.x, room.x, room.x + room.w - l.size.w),
          y: clamp(own.y, room.y, room.y + room.h - l.size.h),
        },
    );
  }
  return out;
}

/** Most boxes that stand for one line. */
const LINE_BOXES = 8;

/** A line through `points` as a few small boxes along it: the one box around a slanted line would take a lot of room
 *  that is free. */
export function lineBoxes(points: Pt[]): AtlasRect[] {
  const lengths = points.slice(1).map((p, i) => Math.hypot(p.x - points[i].x, p.y - points[i].y));
  const piece = Math.max(40, lengths.reduce((a, b) => a + b, 0) / LINE_BOXES);
  const out: AtlasRect[] = [];
  let box: Pt[] = points.slice(0, 1);
  let filled = 0;
  const close = () => {
    const [x, y] = [Math.min(...box.map((p) => p.x)), Math.min(...box.map((p) => p.y))];
    out.push({ x, y, w: Math.max(...box.map((p) => p.x)) - x, h: Math.max(...box.map((p) => p.y)) - y });
    box = box.slice(-1);
    filled = 0;
  };
  lengths.forEach((length, i) => {
    const [a, b] = [points[i], points[i + 1]];
    let done = 0;
    while (length - done > piece - filled) {
      done += piece - filled;
      box.push({ x: a.x + ((b.x - a.x) * done) / length, y: a.y + ((b.y - a.y) * done) / length });
      close();
    }
    box.push(b);
    filled += length - done;
  });
  if (box.length > 1) close();
  return out;
}

/** The shortest line from rect `a` to rect `b`. */
export function between(a: AtlasRect, b: AtlasRect): [Pt, Pt] {
  const axis = (p: number, pl: number, q: number, ql: number): [number, number] => {
    if (p + pl < q) return [p + pl, q];
    if (q + ql < p) return [p, q + ql];
    const mid = (Math.max(p, q) + Math.min(p + pl, q + ql)) / 2;
    return [mid, mid];
  };
  const [x1, x2] = axis(a.x, a.w, b.x, b.w);
  const [y1, y2] = axis(a.y, a.h, b.y, b.h);
  return [
    { x: x1, y: y1 },
    { x: x2, y: y2 },
  ];
}

/** Max live ink marks; the oldest goes when a new one would exceed it. */
export const INK_MAX_MARKS = 12;
export const LABEL_MAX_W = 340;
const LABEL_FONT = 17;
const LABEL_LINE = 22;
/** Left and right padding, the ball and the room after it (`.atlas-ink-label` in pointer.css). */
const LABEL_SIDES = 12 + 9 + 8 + 13;

/** The size of a label's plate (`.atlas-ink-label`) without measuring it: about 0.56 em for a letter, so a little
 *  generous, and wide letters as wide as they are. */
export function estimateLabelSize(text: string): { w: number; h: number } {
  const textW = Math.max(1, columns(text)) * LABEL_FONT * 0.56;
  const inner = LABEL_MAX_W - LABEL_SIDES;
  const lines = Math.max(1, Math.ceil(textW / inner));
  return { w: Math.min(LABEL_MAX_W, Math.ceil(textW) + LABEL_SIDES), h: lines * LABEL_LINE + 14 };
}
