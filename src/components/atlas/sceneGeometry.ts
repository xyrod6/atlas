// Everything is in points: "global" is the accessibility interface's space (top left of the primary screen), "local"
// is relative to one scene window's screen.

import type { AtlasRect } from "../../lib/atlasIpc";

export interface Pt {
  x: number;
  y: number;
}

// The pointer flies straight and never faster than the eye follows. What does not fit the time, or lies on another
// display, is skipped in the middle, not rushed.

/** `act`: Atlas is about to do something there. `guide`: it only shows where something is. */
export type FlightMode = "act" | "guide";

/** Points per ms: about 30 degrees a second, the fastest an eye keeps in focus. */
export const EYE_SPEED = 1.5;
/** In ms. The eye needs about 200 ms to get going, hence the long shortest `guide`. */
export const FLIGHT_MS: Record<FlightMode, { min: number; max: number }> = {
  act: { min: 90, max: 280 },
  guide: { min: 420, max: 1320 },
};
export const FLIGHT_MAX_MS = FLIGHT_MS.guide.max;

const speedUp = (ms: number) => Math.min(160, ms / 4);
const slowDown = (ms: number) => Math.min(320, ms / 2);

export function reachIn(ms: number): number {
  return EYE_SPEED * (ms - speedUp(ms) / 2 - slowDown(ms) / 2);
}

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
  /** In points of the way: shown before the skip, skipped (0: none), shown after it. */
  leave: number;
  skip: number;
  arrive: number;
}

/** The part of the way from `a` to `b` inside `r`, as distances from `a`. */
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

/** `ms` is the time the backend waits for the flight, and then it takes exactly that. */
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

function progress(u: number, a: number, b: number): number {
  const ramp = (s: number) => s * s * s - (s * s * s * s) / 2;
  const top = 1 / (1 - a / 2 - b / 2);
  if (u < a) return top * a * ramp(u / a);
  if (u > 1 - b) return 1 - top * b * ramp((1 - u) / b);
  return top * (u - a / 2);
}

/** Points of fading around a skip, so that the gap is not a flicker. */
const SKIP_FADE = 36;

export interface Pose extends Pt {
  opacity: number;
  /** Points of the shown way that are left. */
  left: number;
  done: boolean;
}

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

export type Inline = { t: "text" | "b" | "code"; s: string };
export type Block = { type: "p"; inline: Inline[] } | { type: "ul" | "ol"; items: Inline[][] };

/** An answer is untrusted (a model wrote it from screen content): at most this many characters are shown. */
export const ANSWER_MAX_CHARS = 1200;

const HAZARD = new RegExp("[\\u2028\\u2029\\u202A-\\u202E\\u2066-\\u2069\\u200B-\\u200F]");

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

/** No links, no images, no HTML (it stays visible as text): the text is untrusted. */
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

export const CARD_GAP = 12;
export const CARD_MARGIN = 8;
/** With no pill rect (a harness), where a pill's top edge is taken to be, from the bottom of the screen. */
const HARNESS_PILL_TOP = 154;
export const CARD_MAX_W = 400;

export function cardWidth(screenW: number): number {
  return Math.round(Math.max(200, Math.min(CARD_MAX_W, screenW * 0.4)));
}

export type ArrowSide = "top" | "bottom" | "left" | "right";

export interface CardIn {
  id: string;
  size: { w: number; h: number };
  /** Null: near the pill. */
  anchor: AtlasRect | null;
}

export interface CardOut {
  id: string;
  x: number;
  y: number;
  arrow: { side: ArrowSide; offset: number } | null;
}

/** The screen's usable area (no menu bar, notch or Dock), in the window's own points. */
export interface Area {
  x?: number;
  y?: number;
  w: number;
  h: number;
}

const ARROW_INSET = 18;
const clamp = (v: number, lo: number, hi: number) => Math.min(Math.max(v, lo), Math.max(lo, hi));
const overlaps = (a: AtlasRect, b: AtlasRect) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;

export function layoutCards(cards: CardIn[], screen: Area, pill: AtlasRect | null): CardOut[] {
  const { x: ox = 0, y: oy = 0 } = screen;
  if (ox !== 0 || oy !== 0) {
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
        // Nothing fits cleanly.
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

/** The bubble's text is untrusted (model and screen content); the CSS clamps the lines. */
export const BUBBLE_MAX_CHARS = 140;
export const BUBBLE_MAX_LINES = 3;
/** The pointer itself takes about 23 points below and right of its point. */
const BUBBLE_CURSOR_GAP = 28;
const BUBBLE_TARGET_GAP = 14;
/** The bubble's corners are rounded. */
const TAIL_INSET = 14;

export interface BubblePlacement {
  rect: AtlasRect;
  /** `offset` runs along the edge from the rect's origin; `tip` is the cursor. */
  tail: { side: ArrowSide; tip: Pt; offset: number };
}

/** For rendering as text, never as markup. */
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

const WIDE = /[\u1100-\u115F\u2E80-\uA4CF\uAC00-\uD7A3\uF900-\uFAFF\uFE30-\uFE6F\uFF00-\uFF60\uFFE0-\uFFE6]|\p{Extended_Pictographic}/u;
const columns = (t: string) => [...t].reduce((n, c) => n + (WIDE.test(c) ? 1.8 : 1), 0);

/** The size before it can be measured: 0.56 em per character, a little generous so that nothing spills out. */
export function estimateBubbleSize(texts: string[]): { w: number; h: number } {
  const perChar = BUBBLE_FONT * 0.56;
  const widest = Math.max(1, ...texts.map(columns));
  const w = Math.min(BUBBLE_MAX_W, Math.max(BUBBLE_MIN_W, Math.ceil(widest * perChar) + 2 * BUBBLE_PAD_X));
  const inner = w - 2 * BUBBLE_PAD_X;
  const lines = texts.reduce((n, t) => n + Math.min(BUBBLE_MAX_LINES, Math.max(1, Math.ceil((columns(t) * perChar) / inner))), 0);
  const h = lines * Math.round(BUBBLE_FONT * 1.4) + Math.max(0, texts.length - 1) * BUBBLE_ROW_GAP + 2 * BUBBLE_PAD_Y;
  return { w, h };
}

/** Never covers `target` while any side has room; `avoid` are the other things on screen. */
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
    // No side has room: the one that covers the least.
    const area = (a: AtlasRect, b: AtlasRect) =>
      Math.max(0, Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x)) * Math.max(0, Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y));
    const pushed = sides.map((r) => ({ ...r, x: clamp(r.x, ox, maxX), y: clamp(r.y, oy, maxY) }));
    rect = pushed.reduce((best, r) => (area(r, keep) < area(best, keep) ? r : best), pushed[0]);
    if (target && overlaps(rect, target)) return placeBubble(tip, undefined, screen, size, avoid);
  }
  return { rect, tail: tailTo(rect, tip) };
}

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

/** Wider than the inscribed ellipse, so that the corners are inside. */
export function circleAround(r: AtlasRect): { cx: number; cy: number; rx: number; ry: number } {
  return {
    cx: r.x + r.w / 2,
    cy: r.y + r.h / 2,
    rx: Math.max(14, (r.w / 2) * Math.SQRT2 * 0.92 + 4),
    ry: Math.max(14, (r.h / 2) * Math.SQRT2 * 0.92 + 4),
  };
}

export function arrowHead(x1: number, y1: number, x2: number, y2: number, len = 14): [Pt, Pt] {
  const back = Math.atan2(y1 - y2, x1 - x2);
  const spread = (28 * Math.PI) / 180;
  return [
    { x: x2 + len * Math.cos(back + spread), y: y2 + len * Math.sin(back + spread) },
    { x: x2 + len * Math.cos(back - spread), y: y2 + len * Math.sin(back - spread) },
  ];
}

// A label gets a free place whenever the screen has one, as near as can be to what it names (above it: the pointer
// hangs below and to the right). It then stays there, because people are reading it.

export const LABEL_GAP = 10;
export const LABEL_CLEAR = 6;
/** Being a point further from the named thing is as bad as moving this many points. */
const LABEL_PULL = 3;

/** A `hollow` one is an outline: a label for something inside it may be inside too, off the line. */
export interface Obstacle extends AtlasRect {
  hollow?: boolean;
}

/** `target` is where the named thing was when the label got this place. */
export interface Seat extends Pt {
  target: AtlasRect;
}

export interface LabelIn {
  id: string;
  target: AtlasRect;
  size: { w: number; h: number };
}

export function rectGap(a: AtlasRect, b: AtlasRect): number {
  return Math.hypot(Math.max(0, b.x - a.x - a.w, a.x - b.x - b.w), Math.max(0, b.y - a.y - a.h, a.y - b.y - b.h));
}

const contains = (a: AtlasRect, b: AtlasRect) => a.x <= b.x && a.y <= b.y && a.x + a.w >= b.x + b.w && a.y + a.h >= b.y + b.h;

/** `solid` have their margins added. Any free place can be pushed left and up against an edge of the room or of an
 *  obstacle, so trying those edges finds one whenever there is one. */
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

/** `seats` is what the last call gave for these labels. */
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

const LINE_BOXES = 8;

/** Several small boxes: one box around a slanted line would take a lot of room that is free. */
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

/** The oldest goes first. */
export const INK_MAX_MARKS = 12;
export const LABEL_MAX_W = 340;
const LABEL_FONT = 17;
const LABEL_LINE = 22;
/** Padding, ball and gap: must match `.atlas-ink-label` in pointer.css. */
const LABEL_SIDES = 12 + 9 + 8 + 13;

export function estimateLabelSize(text: string): { w: number; h: number } {
  const textW = Math.max(1, columns(text)) * LABEL_FONT * 0.56;
  const inner = LABEL_MAX_W - LABEL_SIDES;
  const lines = Math.max(1, Math.ceil(textW / inner));
  return { w: Math.min(LABEL_MAX_W, Math.ceil(textW) + LABEL_SIDES), h: lines * LABEL_LINE + 14 };
}
