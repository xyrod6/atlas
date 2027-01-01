import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { AtlasInkColor, AtlasInkEvent, AtlasRect } from "../../lib/atlasIpc";
import { arrowHead, between, circleAround, estimateLabelSize, lineBoxes, placeLabels, rectGap, type LabelIn, type Obstacle, type Pt, type Seat } from "./sceneGeometry";
import "./pointer.css";

// The marks belong to the pointer: the same blue in the same white edge, so that they can be read on any background. The
// light colours, which a white edge would swallow, get a dark one. A label is a dark plate with the pointer's ball on it
// in the colour of its mark; where it goes is worked out in sceneGeometry.ts (placeLabels).

const COLORS: Record<AtlasInkColor, string> = {
  accent: "var(--pointer, #3f74f2)",
  red: "#ff5577",
  green: "#38c98b",
  yellow: "#ffbb2e",
  blue: "#6f9bff",
  orange: "#ff8a3d",
  pink: "#ff8fd8",
  purple: "#b18cff",
  white: "#ffffff",
};

const LIGHT = new Set<AtlasInkColor>(["white", "yellow", "pink"]);

/** The text of a note: its color when one was asked for, else the plate's own white. */
const textColor = (m: InkMark) => (m.color === "accent" ? undefined : COLORS[m.color]);

const JUSTIFY = { top: "flex-start", middle: "center", bottom: "flex-end" } as const;

/** Room between a boxed element and its box. */
const PAD = 3;

/** A note's text size when the event gives none (the planner assumes the same). */
export const NOTE_DEFAULT_SIZE = 18;

/** A label further than this from what it names gets a line to it. */
const LEADER_FROM = 24;

export type InkMark = AtlasInkEvent;

function bounds(m: InkMark, o: Pt): AtlasRect {
  if (m.shape === "arrow") {
    const x1 = Math.min(m.x, m.x2 ?? m.x) - o.x;
    const y1 = Math.min(m.y, m.y2 ?? m.y) - o.y;
    return { x: x1, y: y1, w: Math.abs((m.x2 ?? m.x) - m.x), h: Math.abs((m.y2 ?? m.y) - m.y) };
  }
  return { x: m.x - o.x, y: m.y - o.y, w: m.w, h: m.h };
}

/** What a label has to keep clear of for the sake of `m`, as it is drawn. */
function obstacles(m: InkMark, o: Pt): Obstacle[] {
  const r = bounds(m, o);
  switch (m.shape) {
    case "box":
      return [{ x: r.x - PAD, y: r.y - PAD, w: r.w + 2 * PAD, h: r.h + 2 * PAD, hollow: true }];
    case "circle": {
      const c = circleAround(r);
      return [{ x: c.cx - c.rx, y: c.cy - c.ry, w: 2 * c.rx, h: 2 * c.ry, hollow: true }];
    }
    case "underline":
      return [{ x: r.x, y: r.y + r.h + PAD, w: r.w, h: 2 }];
    case "arrow":
      return lineBoxes([
        { x: m.x - o.x, y: m.y - o.y },
        { x: (m.x2 ?? m.x) - o.x, y: (m.y2 ?? m.y) - o.y },
      ]);
    case "path":
      return lineBoxes((m.points ?? []).map(([x, y]) => ({ x: x - o.x, y: y - o.y })));
    case "note":
      return [r];
    default:
      return [];
  }
}

function Geometry({ m, o, stroke, width, fill }: { m: InkMark; o: Pt; stroke: string; width: number; fill?: string }) {
  const common = { stroke, strokeWidth: width, fill: fill ?? "none", strokeLinecap: "round" as const, strokeLinejoin: "round" as const, pathLength: 1 };
  const r = bounds(m, o);
  switch (m.shape) {
    case "box":
      return <rect {...common} x={r.x - PAD} y={r.y - PAD} width={r.w + 2 * PAD} height={r.h + 2 * PAD} rx={6} />;
    case "circle": {
      const c = circleAround(r);
      return <ellipse {...common} cx={c.cx} cy={c.cy} rx={c.rx} ry={c.ry} />;
    }
    case "path": {
      const pts = m.points ?? [];
      return <path {...common} d={pts.map(([x, y], i) => `${i ? "L" : "M"} ${x - o.x} ${y - o.y}`).join(" ")} />;
    }
    case "underline":
      return <path {...common} d={`M ${r.x} ${r.y + r.h + PAD + 1} L ${r.x + r.w} ${r.y + r.h + PAD + 1}`} />;
    case "arrow": {
      const x1 = m.x - o.x;
      const y1 = m.y - o.y;
      const x2 = (m.x2 ?? m.x) - o.x;
      const y2 = (m.y2 ?? m.y) - o.y;
      const [a, b] = arrowHead(x1, y1, x2, y2);
      return <path {...common} d={`M ${x1} ${y1} L ${x2} ${y2} M ${a.x} ${a.y} L ${x2} ${y2} L ${b.x} ${b.y}`} />;
    }
    default:
      return null;
  }
}

/** What the ink marks of one scene window draw: boxes, circles, underlines and arrows as SVG (the coloured stroke on a
 *  wider edge, drawn in with a short stroke animation), labels as plates next to what they name. Click-through, and always: the contract's
 *  hover-to-remove "x" would need a window that takes the mouse, which the overlay never does; ink goes with the
 *  next utterance, Esc-Esc or a `clear` instead. `origin` is this window's screen top-left in global points. */
export default function AtlasInk({ marks, origin, screen, instant }: { marks: InkMark[]; origin: Pt; screen: { w: number; h: number }; instant?: boolean }) {
  // Marks that have been up for one frame: they get the "drawn" state, so the CSS transition has a start to run from.
  const [drawn, setDrawn] = useState<Set<string>>(new Set());
  useEffect(() => {
    const fresh = marks.filter((m) => !drawn.has(m.id));
    if (fresh.length === 0) return;
    const t = setTimeout(() => setDrawn((d) => new Set([...d, ...fresh.map((m) => m.id)])), 20);
    return () => clearTimeout(t);
  }, [marks, drawn]);

  const shapes = marks.filter((m) => m.shape !== "label" && m.shape !== "note");
  const labels = marks.filter((m) => m.shape === "label");
  const notes = marks.filter((m) => m.shape === "note");
  // Where the labels stand: the next placement starts from there, so that they stay put.
  const seats = useRef<Map<string, Seat>>(new Map());
  const placed = useMemo(() => {
    const o = { x: origin.x, y: origin.y };
    const wanted: LabelIn[] = labels.map((m) => ({ id: m.id, target: bounds(m, o), size: estimateLabelSize(m.text ?? "") }));
    const at = placeLabels(wanted, [...shapes, ...notes].flatMap((m) => obstacles(m, o)), { w: screen.w, h: screen.h }, seats.current);
    return { wanted, at };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- shapes, labels and notes are `marks`
  }, [marks, origin.x, origin.y, screen.w, screen.h]);
  useLayoutEffect(() => {
    seats.current = placed.at;
  }, [placed]);
  const plates = labels.map((m, i) => {
    const { target, size } = placed.wanted[i];
    const at = placed.at.get(m.id)!;
    const plate = { x: at.x, y: at.y, ...size };
    return { m, at, leader: rectGap(plate, target) > LEADER_FROM ? between(plate, target) : null };
  });

  return (
    <div className="atlas-ink" style={{ pointerEvents: "none" }} data-testid="atlas-ink-layer">
      <svg className="atlas-ink-svg" width={screen.w} height={screen.h} style={{ pointerEvents: "none" }}>
        {shapes.map((m) => {
          const color = COLORS[m.color];
          const on = instant || drawn.has(m.id);
          const filled = m.shape === "box" || m.shape === "circle";
          return (
            <g
              key={m.id}
              className="atlas-ink-mark"
              data-testid="atlas-ink"
              data-id={m.id}
              data-shape={m.shape}
              data-color={m.color}
              data-drawn={on}
              style={{ pointerEvents: "none" }}
            >
              <g className="atlas-ink-under">
                <Geometry m={m} o={origin} stroke={LIGHT.has(m.color) ? "rgb(15 20 36 / 0.8)" : "rgb(255 255 255 / 0.92)"} width={6} />
              </g>
              <g className="atlas-ink-color">
                <Geometry m={m} o={origin} stroke={color} width={3} fill={filled ? `color-mix(in srgb, ${color} 10%, transparent)` : undefined} />
              </g>
            </g>
          );
        })}
        {plates.map(({ m, leader }) => {
          if (!leader) return null;
          const [a, b] = leader;
          const line = { x1: a.x, y1: a.y, x2: b.x, y2: b.y };
          return (
            <g key={m.id} className="atlas-ink-leader" data-testid="atlas-ink-leader">
              <line {...line} stroke="rgb(255 255 255 / 0.92)" strokeWidth={4} />
              <line {...line} stroke="rgb(20 24 36)" strokeWidth={1.5} />
              <circle cx={b.x} cy={b.y} r={3.5} fill={COLORS[m.color]} stroke="#fff" strokeWidth={1.5} />
            </g>
          );
        })}
      </svg>
      {notes.map((m) => (
        <div
          key={m.id}
          className="atlas-ink-note"
          data-testid="atlas-ink"
          data-id={m.id}
          data-shape="note"
          data-color={m.color}
          style={{
            pointerEvents: "none",
            left: `${m.x - origin.x}px`,
            top: `${m.y - origin.y}px`,
            width: `${m.w}px`,
            minHeight: `${m.h}px`,
            fontSize: `${m.size ?? NOTE_DEFAULT_SIZE}px`,
            borderColor: COLORS[m.color],
            color: textColor(m),
            textAlign: m.align,
            justifyContent: m.valign && JUSTIFY[m.valign],
          }}
        >
          {m.text}
        </div>
      ))}
      {plates.map(({ m, at }) => (
        <div
          key={m.id}
          className="atlas-ink-label"
          data-testid="atlas-ink"
          data-id={m.id}
          data-shape="label"
          data-color={m.color}
          style={{ pointerEvents: "none", left: Math.round(at.x), top: Math.round(at.y) }}
        >
          <i className="atlas-ink-ball" style={{ background: COLORS[m.color] }} />
          <span>{m.text}</span>
        </div>
      ))}
    </div>
  );
}
