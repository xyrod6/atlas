import { Fragment, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { AtlasRect } from "../../lib/atlasIpc";
import { cardWidth, layoutCards, parseMarkdownLite, type Area, type Block, type Inline } from "./sceneGeometry";
import "./atlas.css";

export interface AnswerItem {
  id: string;
  text: string;
  /** The anchor rect in this window's own coordinates; null = near the pill. */
  anchor: AtlasRect | null;
}

function Runs({ runs }: { runs: Inline[] }) {
  return (
    <>
      {runs.map((r, i) =>
        r.t === "b" ? <strong key={i}>{r.s}</strong> : r.t === "code" ? <code key={i}>{r.s}</code> : <Fragment key={i}>{r.s}</Fragment>,
      )}
    </>
  );
}

/** Markdown-lite as React elements: the answer is untrusted text, so nothing here is ever parsed as HTML. */
function Body({ blocks }: { blocks: Block[] }) {
  return (
    <>
      {blocks.map((b, i) =>
        b.type === "p" ? (
          <p key={i}>
            <Runs runs={b.inline} />
          </p>
        ) : b.type === "ul" ? (
          <ul key={i}>
            {b.items.map((it, j) => (
              <li key={j}>
                <Runs runs={it} />
              </li>
            ))}
          </ul>
        ) : (
          <ol key={i}>
            {b.items.map((it, j) => (
              <li key={j}>
                <Runs runs={it} />
              </li>
            ))}
          </ol>
        ),
      )}
    </>
  );
}

/** The speech-bubble cards of one scene window: each next to its anchor with an arrow to it (or next to the
 *  pill's own rect, above it or below when there is no room, when it has none), at most 40% of the screen wide, stacked without overlap. Click-through. Cards are measured
 *  after they render and placed before the browser paints, so a card is never seen in a wrong place. */
export default function AtlasAnswers({
  items,
  screen,
  pill,
  onPlaced,
}: {
  items: AnswerItem[];
  /** The part of the window's screen cards may be placed in. */
  screen: Area;
  pill: AtlasRect | null;
  /** Told where the cards are, whenever that changes: the speech bubble keeps clear of them. */
  onPlaced?: (cards: AtlasRect[]) => void;
}) {
  const width = cardWidth(screen.w);
  const refs = useRef(new Map<string, HTMLDivElement>());
  const [sizes, setSizes] = useState<Record<string, number>>({});

  useLayoutEffect(() => {
    const next: Record<string, number> = {};
    for (const it of items) {
      const el = refs.current.get(it.id);
      if (el) next[it.id] = el.offsetHeight;
    }
    const same = Object.keys(next).length === Object.keys(sizes).length && Object.entries(next).every(([k, v]) => sizes[k] === v);
    if (!same) setSizes(next);
  }, [items, width, sizes]);

  const blocks = useMemo(() => new Map(items.map((it) => [it.id, parseMarkdownLite(it.text)])), [items]);
  const placed = layoutCards(
    items.map((it) => ({ id: it.id, anchor: it.anchor, size: { w: width, h: sizes[it.id] ?? 0 } })),
    screen,
    pill,
  );

  const rects = placed.map((p, i) => ({ x: p.x, y: p.y, w: width, h: sizes[items[i].id] ?? 0 }));
  const rectsKey = JSON.stringify(rects);
  useLayoutEffect(() => {
    onPlaced?.(rects);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `rectsKey` is `rects` by value
  }, [rectsKey]);

  return (
    <div className="atlas-answers" style={{ pointerEvents: "none" }}>
      {items.map((it, i) => {
        const p = placed[i];
        const measured = sizes[it.id] !== undefined;
        return (
          <div
            key={it.id}
            ref={(el) => {
              if (el) refs.current.set(it.id, el);
              else refs.current.delete(it.id);
            }}
            className="atlas-answer"
            data-testid="atlas-answer"
            data-arrow={p.arrow?.side ?? "none"}
            style={{ pointerEvents: "none", left: p.x, top: p.y, width, visibility: measured ? "visible" : "hidden" }}
          >
            {p.arrow && (
              <span
                className={`atlas-answer-arrow atlas-answer-arrow--${p.arrow.side}`}
                style={p.arrow.side === "top" || p.arrow.side === "bottom" ? { left: p.arrow.offset } : { top: p.arrow.offset }}
              />
            )}
            <Body blocks={blocks.get(it.id) ?? []} />
          </div>
        );
      })}
    </div>
  );
}
