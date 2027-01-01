import { useEffect, useRef, useState } from "react";
import { atlasHighlightHide, onAtlasHighlight, onAtlasReceipt, onAtlasState, type AtlasRect } from "../../lib/atlasIpc";
import "./atlas.css";

// Room between the element and the outline.
const PAD = 3;
// A press can be over in a few milliseconds; the outline must still be seen.
const MIN_VISIBLE_MS = 300;
// Whatever else happens, the outline does not outlive this.
const MAX_VISIBLE_MS = 2000;

interface Outline {
  actionId: number;
  /** The box in this window's own coordinates. */
  box: AtlasRect;
  shownAt: number;
  /** The show of the window it was drawn for: a request to hide names it, so it cannot hide a newer outline. */
  shown?: number;
}

/** The outline around the element Atlas is about to act on, drawn by the click-through overlay window that covers
 *  that element's screen (the backend adds the `screen` frame so the global rect can be made local). The window
 *  takes no clicks. Goes on the receipt or clear of its own action (after a short minimum), at once when the person
 *  takes over, and after 2 s regardless. */
export default function AtlasHighlight() {
  const [outline, setOutline] = useState<Outline | null>(null);
  // The outline the handlers see (state is one render behind), and the timers that belong to it.
  const current = useRef<Outline | null>(null);
  const timers = useRef<{ max: ReturnType<typeof setTimeout> | null; clear: ReturnType<typeof setTimeout> | null }>({
    max: null,
    clear: null,
  });

  useEffect(() => {
    let cancelled = false;
    const offs: ((() => void) | null)[] = [];
    const t = timers.current;

    const drop = () => {
      if (t.max) clearTimeout(t.max);
      if (t.clear) clearTimeout(t.clear);
      t.max = t.clear = null;
      if (current.current === null) return;
      const { shown } = current.current;
      current.current = null;
      setOutline(null);
      void (shown === undefined ? atlasHighlightHide() : atlasHighlightHide(shown));
    };
    // Clear the outline of `actionId`, but not before it has been up for the minimum.
    const clearAfterMinimum = (actionId: number) => {
      const cur = current.current;
      if (!cur || cur.actionId !== actionId) return;
      const wait = Math.max(0, cur.shownAt + MIN_VISIBLE_MS - Date.now());
      if (wait === 0) {
        drop();
        return;
      }
      if (t.clear) clearTimeout(t.clear);
      t.clear = setTimeout(() => {
        // A newer outline may have replaced it while this waited.
        if (current.current === cur) drop();
      }, wait);
    };

    const keep = (p: Promise<(() => void) | null>) =>
      void p.then((off) => {
        if (cancelled) off?.();
        else offs.push(off);
      });
    keep(
      onAtlasHighlight((e) => {
        if (e.type === "highlight_clear") {
          clearAfterMinimum(e.action_id);
          return;
        }
        const origin = e.screen ?? { x: 0, y: 0 };
        const next: Outline = {
          actionId: e.action_id,
          box: { x: e.rect.x - origin.x - PAD, y: e.rect.y - origin.y - PAD, w: e.rect.w + 2 * PAD, h: e.rect.h + 2 * PAD },
          shownAt: Date.now(),
          shown: e.shown,
        };
        if (t.max) clearTimeout(t.max);
        if (t.clear) clearTimeout(t.clear);
        t.clear = null;
        current.current = next;
        setOutline(next);
        t.max = setTimeout(drop, MAX_VISIBLE_MS);
      }),
    );
    keep(onAtlasReceipt((e) => clearAfterMinimum(e.action_id)));
    keep(
      onAtlasState((e) => {
        if (e.state === "paused" || e.state === "killed") drop();
      }),
    );
    return () => {
      cancelled = true;
      for (const off of offs) off?.();
      if (t.max) clearTimeout(t.max);
      if (t.clear) clearTimeout(t.clear);
      t.max = t.clear = null;
      current.current = null;
    };
  }, []);

  return (
    <div className="atlas-highlight" style={{ pointerEvents: "none" }}>
      {outline && (
        <div
          className="atlas-highlight-box"
          data-testid="atlas-highlight-box"
          style={{
            pointerEvents: "none",
            left: outline.box.x,
            top: outline.box.y,
            width: outline.box.w,
            height: outline.box.h,
          }}
        />
      )}
    </div>
  );
}
