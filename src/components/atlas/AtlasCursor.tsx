import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { AtlasRect } from "../../lib/atlasIpc";
import { planFlight, poseAt, type Flight, type Pt } from "./sceneGeometry";
import { usePulse } from "./usePulse";
import "./pointer.css";

// Atlas' pointer: the app's mark (ui/Mark.tsx), a pointer that carries a ball. Every part says one thing, and only that:
//
// - THE TIP says where. The blue comes to a point with no rounding, exactly on the point of action, and nothing may move
//   it off: the pointer never turns, tilts, grows or swings. What moves is the ball.
// - THE RING says which point. It is there, wide, in the first frame of a flight, before the pointer has got anywhere, so
//   the eye can jump ahead to it. It closes as the pointer comes in and is tight when the pointer lands: a landing is a
//   ring that closes. A press fills it. Nothing ever spreads out from the point: that would lead the eye away from it.
// - THE LINE says from where to where. While the pointer is on its way it is the part that is still to go, and it is used
//   up at the landing. In a drag it is what was pulled, from where it was picked up, and it stays until it is let go.
// - THE BALL says what Atlas is doing. Carried: it lies still. On the way: it lies back against the direction of travel.
//   Pressing: it drops into the pointer's hollow. Thinking or waiting: it rolls from side to side, a step at a time.
// - THE NAME of the thing stands at the goal from the first frame: words that move cannot be read.
//
// Leaving, the pointer draws back into its tip, so the last thing seen is the point.

/** The pointer stays this long after the last thing it did, then leaves (the next move makes it appear again). */
export const CURSOR_REST_MS = 5000;
/** A flight that never gets its `rest` (the action was dropped) must not leave it up forever. */
export const CURSOR_STALE_MS = 8000;
/** A press is seen for this long, however quickly the `rest` follows: the eye needs about 200 ms to get there. */
const PRESS_SHOWN_MS = 420;
/** A `rest` this far from the press before it is the end of a drag. */
const DRAG_FROM = 8;
/** One step of the ball while Atlas thinks or waits. */
const ROLL_MS = 800;
/** Radius of the ring: open at the start of a flight, closed on the point; it starts to close this far from it. */
const RING = { open: 20, closed: 8, pressed: 10, closesFrom: 150 };
/** Guiding shows the line on every way longer than this, acting only on one that is not shown in full. */
const LINE_FROM = 60;

/** The mark's two shapes with the tip at (0, 0), and the two corners behind it rounded as the mark's are. */
const BODY = "M0 0 21.2 7.2Q23.3 8 21.1 8.6A13 13 0 0 0 8.6 21.1Q8 23.3 7.2 21.2Z";
const BALL = { cx: 18.2, cy: 18.2, r: 4.9 };

export interface CursorCue {
  /** Distinguishes two cues with the same fields. */
  seq: number;
  kind: "fly" | "press" | "rest" | "point";
  /** Global points. */
  x: number;
  y: number;
  /** undefined keeps the current chip, null removes it. */
  label?: string | null;
  /** A `fly`'s duration from the backend, which waits that long before it clicks: the pointer lands as the click
   *  happens. Without it a fly takes the short time of FLIGHT_MS.act. */
  ms?: number;
  /** Where a pointer that is not on screen comes from (the pill, global points); without it it appears at its target. */
  from?: Pt | null;
}

/** The ring: `open` during a flight, `closed` on the point, filled by a `press`, and while something is `held` in a drag. */
type Ring = "off" | "open" | "closed" | "press" | "held";

function reducedMotion(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

/** The pointer of one scene window (never the system's own), on its way from where it last was (or out of the pill) to
 *  each cue (sceneGeometry.ts says how), pressing, pulling and resting. While `held` (Atlas is thinking or acting) it
 *  never leaves; once released it rests out after CURSOR_REST_MS. All positions are global points; `origin` is the top
 *  left of this window's screen and `screens` are the frames of all displays, for a way from one to another.
 *  Click-through. Honours Reduce Motion: it is at its goal at once. */
export default function AtlasCursor({
  cue,
  origin,
  onVisible,
  held = false,
  screens,
}: {
  cue: CursorCue | null;
  origin: Pt;
  onVisible?: (visible: boolean) => void;
  held?: boolean;
  screens?: AtlasRect[];
}) {
  const [visible, setVisible] = useState(false);
  const [label, setLabel] = useState<string | null>(null);
  const [phase, setPhase] = useState<"fly" | "press" | "drag" | "rest">("rest");
  const [moving, setMoving] = useState(false);
  const [ring, setRing] = useState<Ring>("off");

  const rootRef = useRef<HTMLDivElement>(null);
  const bodyRef = useRef<SVGSVGElement>(null);
  const spotRef = useRef<HTMLDivElement>(null);
  const nameRef = useRef<HTMLDivElement>(null);
  const ringRefs = useRef<(SVGCircleElement | null)[]>([]);
  const lineRef = useRef<HTMLDivElement>(null);
  const originRef = useRef(origin);
  originRef.current = origin;
  const screensRef = useRef(screens);
  screensRef.current = screens;
  // Where the pointer is, in global points: null until its first cue (it appears where it is first told to go).
  const pos = useRef<Pt | null>(null);
  // Where the ring and the name are.
  const spot = useRef<Pt | null>(null);
  const flight = useRef<Flight | null>(null);
  // Where something was picked up: set by a press, so that a rest elsewhere is the end of a drag.
  const picked = useRef<Pt | null>(null);
  const raf = useRef<number | null>(null);
  const hideTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const ringTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const visibleRef = useRef(false);
  const onVisibleRef = useRef(onVisible);
  onVisibleRef.current = onVisible;
  const heldRef = useRef(held);
  heldRef.current = held;
  // A fade that came due while held: it happens CURSOR_REST_MS after the hold ends.
  const fadeDue = useRef(false);
  // `held` on the previous render, and whether it has since dropped (the task that set the chip ended).
  const heldBefore = useRef(held);
  const labelEnded = useRef(false);

  const move = (el: HTMLElement | null, p: Pt) => {
    const o = originRef.current;
    if (el) el.style.transform = `translate(${p.x - o.x}px, ${p.y - o.y}px)`;
  };
  const apply = (p: Pt, opacity = 1) => {
    pos.current = { x: p.x, y: p.y };
    move(rootRef.current, p);
    if (bodyRef.current) bodyRef.current.style.opacity = String(opacity);
  };
  const drawRing = (p: Pt, r: number) => {
    spot.current = p;
    move(spotRef.current, p);
    move(nameRef.current, p);
    for (const c of ringRefs.current) c?.setAttribute("r", r.toFixed(1));
  };
  /** The line from `a` to `b`, short of the ring by `gap`; gone when there is nothing left of it. */
  const drawLine = (a: Pt, b: Pt, gap = 0) => {
    const el = lineRef.current;
    if (!el) return;
    const o = originRef.current;
    const length = Math.hypot(b.x - a.x, b.y - a.y) - gap;
    el.dataset.on = String(length > 1);
    if (length <= 1) return;
    el.style.width = `${length}px`;
    el.style.transform = `translate(${a.x - o.x}px, ${a.y - o.y}px) rotate(${Math.atan2(b.y - a.y, b.x - a.x)}rad)`;
  };
  const dropLine = () => {
    if (lineRef.current) lineRef.current.dataset.on = "false";
  };
  /** Shows the ring as `kind`; with `ms` it goes after that time. */
  const showRing = (kind: Ring, ms?: number) => {
    if (ringTimer.current) clearTimeout(ringTimer.current);
    ringTimer.current = null;
    setRing(kind);
    if (ms !== undefined) {
      ringTimer.current = setTimeout(() => {
        ringTimer.current = null;
        setRing("off");
        dropLine();
      }, ms);
    }
  };
  const stopFlight = () => {
    if (raf.current !== null) cancelAnimationFrame(raf.current);
    raf.current = null;
    flight.current = null;
    setMoving(false);
  };
  const land = (to: Pt) => {
    stopFlight();
    dropLine();
    apply(to);
    drawRing(to, RING.closed);
  };
  const tick = () => {
    const f = flight.current;
    if (!f) return;
    const p = poseAt(f, performance.now());
    const pull = picked.current;
    if (p.done) {
      if (pull) {
        stopFlight();
        apply(f.to);
        drawRing(f.to, RING.pressed);
        drawLine(pull, f.to);
        picked.current = null;
        setPhase("rest");
        showRing("held", PRESS_SHOWN_MS);
      } else {
        land(f.to);
        showRing("closed");
      }
      return;
    }
    apply(p, p.opacity);
    if (pull) {
      drawRing(p, RING.pressed);
      drawLine(pull, p);
    } else {
      const r = RING.closed + (RING.open - RING.closed) * Math.min(1, p.left / RING.closesFrom);
      drawRing(f.to, r);
      if (lineRef.current?.dataset.kind === "ahead") drawLine(p, f.to, r);
    }
    raf.current = requestAnimationFrame(tick);
  };
  /** Sets off from `from`. The ball lies back against the direction of travel. */
  const setOff = (from: Pt, to: Pt, f: Flight, line: "ahead" | "pulled" | "none") => {
    stopFlight();
    flight.current = f;
    const d = Math.hypot(to.x - from.x, to.y - from.y);
    bodyRef.current?.style.setProperty("--back", `${((from.x - to.x) / d) * 3}px, ${((from.y - to.y) / d) * 3}px`);
    if (lineRef.current) lineRef.current.dataset.kind = line;
    dropLine();
    setMoving(true);
    tick();
  };
  const fade = () => {
    hideTimer.current = null;
    if (heldRef.current) {
      fadeDue.current = true;
      return;
    }
    visibleRef.current = false;
    setVisible(false);
    showRing("off");
    dropLine();
    // The action the chip named is over: a later cue without a label must not bring the old text back.
    setLabel(null);
  };

  useEffect(() => {
    if (!cue) return;
    const to = { x: cue.x, y: cue.y };
    // undefined keeps the chip only within the action that set it: not once the pointer has left, and not
    // after the task that set it ended (held went false), else an old "Delete" rides along into later tasks.
    if (cue.label !== undefined) setLabel(cue.label);
    else if (labelEnded.current || !visibleRef.current) setLabel(null);
    labelEnded.current = false;
    if (hideTimer.current) clearTimeout(hideTimer.current);
    const at = visibleRef.current ? pos.current : null;
    const far = (from: Pt) => Math.hypot(to.x - from.x, to.y - from.y);
    if (cue.kind === "fly" || cue.kind === "point") {
      picked.current = null;
      setPhase("fly");
      // A pointer that has left comes out of the pill when told where it is, else it appears at its target.
      const from = at ?? cue.from ?? null;
      if (!from || reducedMotion() || far(from) < 1) {
        land(to);
        showRing("closed");
      } else {
        const mode = cue.kind === "point" ? "guide" : "act";
        const ms = cue.kind === "fly" && cue.ms !== undefined && cue.ms > 0 ? cue.ms : undefined;
        const f = planFlight(from, to, performance.now(), mode, { ms, screens: screensRef.current });
        showRing("open");
        setOff(from, to, f, far(from) > LINE_FROM && (mode === "guide" || f.skip > 0) ? "ahead" : "none");
      }
    } else if (cue.kind === "press") {
      land(to);
      drawRing(to, RING.pressed);
      picked.current = to;
      setPhase("press");
      showRing("press", PRESS_SHOWN_MS);
    } else if (at && picked.current && far(picked.current) > DRAG_FROM && !reducedMotion()) {
      setPhase("drag");
      showRing("held");
      setOff(at, to, planFlight(at, to, performance.now(), "act", { screens: screensRef.current }), "pulled");
    } else {
      const pressed = ringTimer.current !== null && spot.current !== null && far(spot.current) < 1;
      if (!pressed) {
        land(to);
        showRing("off");
      }
      picked.current = null;
      setPhase("rest");
    }
    setVisible(true);
    visibleRef.current = true;
    fadeDue.current = false;
    // A point rests by itself; a fly or press waits for its rest, but not forever.
    hideTimer.current = setTimeout(fade, cue.kind === "rest" || cue.kind === "point" ? CURSOR_REST_MS : CURSOR_STALE_MS);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- the helpers only touch refs and setters
  }, [cue]);

  // Released: a fade that came due while held happens after a full rest from now.
  useEffect(() => {
    // Only a real release (held true -> false) ends the chip's action; a pointer that was never held keeps the
    // plain "undefined keeps the chip" rule.
    if (!held && heldBefore.current) labelEnded.current = true;
    heldBefore.current = held;
    if (held || !fadeDue.current || !visibleRef.current) return;
    fadeDue.current = false;
    if (hideTimer.current) clearTimeout(hideTimer.current);
    hideTimer.current = setTimeout(fade, CURSOR_REST_MS);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- fade only touches refs and setters
  }, [held]);

  // The window's screen can change under a pointer at rest (displays rearranged): keep it where it is globally.
  useLayoutEffect(() => {
    if (pos.current && !flight.current) apply(pos.current);
    for (const el of [spotRef.current, nameRef.current]) if (spot.current) move(el, spot.current);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [origin.x, origin.y]);

  useEffect(() => {
    onVisibleRef.current?.(visible);
  }, [visible]);

  useEffect(
    () => () => {
      if (raf.current !== null) cancelAnimationFrame(raf.current);
      if (hideTimer.current) clearTimeout(hideTimer.current);
      if (ringTimer.current) clearTimeout(ringTimer.current);
    },
    [],
  );

  const pressing = ring === "press" || ring === "held";
  const waiting = visible && held && phase === "rest" && !pressing;
  const rolled = usePulse(waiting && !reducedMotion(), ROLL_MS);
  const ball = pressing ? "pressed" : moving ? "back" : waiting ? (rolled ? "right" : "left") : "still";

  return (
    <div className="atlas-cursor-layer" style={{ pointerEvents: "none" }} data-testid="atlas-cursor-layer">
      <div ref={lineRef} className="atlas-cursor-line" data-testid="atlas-cursor-line" data-on="false" data-kind="none" />
      <div ref={spotRef} className="atlas-cursor-spot">
        <svg className="atlas-cursor-ring" data-testid="atlas-cursor-ring" data-ring={ring} width="48" height="48" viewBox="-24 -24 48 48" aria-hidden="true">
          {["edge", "line"].map((part, i) => (
            <circle
              key={part}
              ref={(el) => {
                ringRefs.current[i] = el;
              }}
              className={`atlas-cursor-ring-${part}`}
              r={RING.closed}
            />
          ))}
        </svg>
      </div>
      <div ref={rootRef} className="atlas-cursor" data-testid="atlas-cursor" data-visible={visible} data-phase={phase} data-busy={held} style={{ pointerEvents: "none" }}>
        <svg ref={bodyRef} className="atlas-cursor-body" width="28" height="28" viewBox="0 0 28 28" aria-hidden="true">
          <path d={BODY} />
          <circle {...BALL} data-testid="atlas-cursor-ball" data-ball={ball} />
        </svg>
      </div>
      <div ref={nameRef} className="atlas-cursor-spot">
        {label && (
          <div className="atlas-cursor-chip" data-testid="atlas-cursor-chip">
            {label}
          </div>
        )}
      </div>
    </div>
  );
}
