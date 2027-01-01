// Atlas' pointer (default export of ./AtlasCursor), one per scene window.
//
// Contract under test (props: `cue`, `origin` = the window's screen top-left in global points, `onVisible`):
// - Nothing is visible until the first cue; it then appears exactly at the cue's point (no flight from nowhere).
// - A later `fly` or `point` cue moves it straight to the point: a `fly` (acting) within 280 ms, a `point` (guiding) over
//   420 to 1320 ms. The ring and the name are at the goal from the first frame; the ring closes as the pointer comes in.
// - The pointer itself never turns or grows: its tip is the point of action in every state.
// - `press` snaps to the point, fills the ring for 420 ms and sets data-phase="press"; `rest` snaps too, except after a
//   press elsewhere: that is a drag, which it goes along (data-phase="drag") with a line from where it was picked up.
// - The label chip shows the cue's label, keeps it when the label is undefined while the cursor is up and held, and
//   goes when it is null. The label belongs to the action: once the cursor has faded out, or held has turned false,
//   a cue with an undefined label shows no chip.
// - After a rest or a point the cursor fades out (data-visible=false) after 5 s, after a bare fly or press after 8 s;
//   `onVisible` reports both edges. A cursor that faded out reappears at its target, not flying in.
// - Reduce Motion: it snaps. Positions are rendered in the window's own coordinates (global minus origin).
// - It never takes a click (pointer-events none inline).

import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, act } from "@testing-library/react";
import AtlasCursor, { CURSOR_REST_MS, CURSOR_STALE_MS, type CursorCue } from "./AtlasCursor";

const O = { x: 0, y: 0 };
const cue = (seq: number, kind: CursorCue["kind"], x: number, y: number, label?: string | null): CursorCue => ({ seq, kind, x, y, label });
const el = () => screen.getByTestId("atlas-cursor");
const at = () => {
  const m = /translate\((-?[\d.]+)px, (-?[\d.]+)px\)/.exec(el().style.transform);
  return m ? { x: Number(m[1]), y: Number(m[2]) } : null;
};
const ring = () => screen.getByTestId("atlas-cursor-ring").getAttribute("data-ring");
const radius = () => Number(screen.getByTestId("atlas-cursor-ring").querySelector("circle")!.getAttribute("r"));
const placeOf = (e: HTMLElement) => /translate\((-?[\d.]+)px, (-?[\d.]+)px\)/.exec(e.style.transform)!.slice(1).map(Number);
const line = () => screen.getByTestId("atlas-cursor-line");
const ball = () => screen.getByTestId("atlas-cursor-ball").getAttribute("data-ball");
const advance = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("AtlasCursor", () => {
  it("is invisible until the first cue, then appears exactly at its point", () => {
    const { rerender } = render(<AtlasCursor cue={null} origin={O} />);
    expect(el()).toHaveAttribute("data-visible", "false");
    rerender(<AtlasCursor cue={cue(1, "fly", 300, 200)} origin={O} />);
    expect(el()).toHaveAttribute("data-visible", "true");
    expect(at()).toEqual({ x: 300, y: 200 });
  });

  it("goes to a later fly cue within 280 ms, straight, and lands exactly", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 100, 500)} origin={O} />);
    rerender(<AtlasCursor cue={cue(2, "fly", 900, 500)} origin={O} />);
    await advance(60);
    expect(at()!.x).toBeGreaterThan(100);
    await advance(140);
    expect(at()!.x).toBeLessThan(900);
    expect(at()!.y).toBe(500);
    await advance(90);
    expect(at()).toEqual({ x: 900, y: 500 });
  });

  it("the ring is at the goal, open, and the name beside it before the pointer has moved; it closes at the landing", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "rest", 100, 500)} origin={O} />);
    expect(ring()).toBe("off");
    rerender(<AtlasCursor cue={cue(2, "point", 700, 300, "Send")} origin={O} />);
    expect(at()).toEqual({ x: 100, y: 500 });
    expect(ring()).toBe("open");
    const open = radius();
    for (const el of [screen.getByTestId("atlas-cursor-ring"), screen.getByTestId("atlas-cursor-chip")]) expect(placeOf(el.parentElement!)).toEqual([700, 300]);
    let last = open;
    for (let i = 0; i < 40; i++) {
      await advance(20);
      expect(radius()).toBeLessThanOrEqual(last);
      last = radius();
    }
    expect(ring()).toBe("closed");
    expect(last).toBeLessThan(open / 2);
  });

  it("the line shows the way that is left and is used up at the landing; a short way to act has none", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "rest", 100, 500)} origin={O} />);
    rerender(<AtlasCursor cue={cue(2, "point", 700, 500)} origin={O} />);
    expect(line().dataset).toMatchObject({ on: "true", kind: "ahead" });
    const full = parseFloat(line().style.width);
    expect(full).toBeGreaterThan(560);
    await advance(300);
    expect(parseFloat(line().style.width)).toBeLessThan(full / 1.5);
    await advance(500);
    expect(line().dataset.on).toBe("false");
    rerender(<AtlasCursor cue={{ ...cue(3, "fly", 760, 500), ms: 60 }} origin={O} />);
    expect(line().dataset.on).toBe("false");
    await advance(100);
    rerender(<AtlasCursor cue={{ ...cue(4, "fly", 100, 500), ms: 200 }} origin={O} />);
    expect(line().dataset.on).toBe("true");
  });

  it("after a press elsewhere a rest is the end of a drag: the pointer pulls a line there and lets go", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "press", 200, 200)} origin={O} />);
    await advance(600);
    rerender(<AtlasCursor cue={cue(2, "rest", 500, 200)} origin={O} />);
    expect(el()).toHaveAttribute("data-phase", "drag");
    expect(ring()).toBe("held");
    await advance(300);
    expect(at()).toEqual({ x: 500, y: 200 });
    expect(el()).toHaveAttribute("data-phase", "rest");
    expect(line().dataset).toMatchObject({ on: "true", kind: "pulled" });
    expect(parseFloat(line().style.width)).toBe(300);
    await advance(500);
    expect([ring(), line().dataset.on]).toEqual(["off", "false"]);
  });

  it("a press is still seen when its rest follows at once", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "press", 200, 200)} origin={O} />);
    await advance(20);
    rerender(<AtlasCursor cue={cue(2, "rest", 200, 200)} origin={O} />);
    expect(el()).toHaveAttribute("data-phase", "rest");
    expect([ring(), ball()]).toEqual(["press", "pressed"]);
    await advance(450);
    expect([ring(), ball()]).toEqual(["off", "still"]);
  });

  it("only the ball moves: back on the way, from side to side while Atlas works, and still otherwise", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "rest", 200, 200)} origin={O} held />);
    const seen = new Set<string | null>();
    for (let i = 0; i < 5; i++) {
      seen.add(ball());
      await advance(800);
    }
    expect(seen).toEqual(new Set(["left", "right"]));
    rerender(<AtlasCursor cue={cue(2, "point", 900, 200)} origin={O} held />);
    await advance(50);
    expect(ball()).toBe("back");
    // The drawing has no turn and no size of its own, in no state.
    expect(screen.getByTestId("atlas-cursor-ball").closest("svg")!.style.transform).toBe("");
    rerender(<AtlasCursor cue={cue(3, "rest", 900, 200)} origin={O} />);
    await advance(50);
    expect(ball()).toBe("still");
  });

  it("the blue begins exactly at the point of action", () => {
    render(<AtlasCursor cue={cue(1, "fly", 10, 10)} origin={O} />);
    expect(screen.getByTestId("atlas-cursor-ball").parentElement!.querySelector("path")!.getAttribute("d")).toMatch(/^M0 0 /);
  });

  it("at rest nothing runs: one timer, for leaving", async () => {
    render(<AtlasCursor cue={cue(1, "rest", 10, 10)} origin={O} />);
    await advance(100);
    expect(vi.getTimerCount()).toBe(1);
  });

  it("a way to another display skips the space between the two", async () => {
    const screens = [
      { x: 0, y: 0, w: 1440, h: 900 },
      { x: 1440, y: 600, w: 1440, h: 900 },
    ];
    const { rerender } = render(<AtlasCursor cue={cue(1, "rest", 1400, 100)} origin={O} screens={screens} />);
    rerender(<AtlasCursor cue={cue(2, "point", 1900, 700)} origin={O} screens={screens} />);
    for (let i = 0; i < 80; i++) {
      await advance(16);
      const p = at()!;
      expect(p.x < 1440 || p.y >= 600, JSON.stringify(p)).toBe(true);
    }
    expect(at()).toEqual({ x: 1900, y: 700 });
  });

  it("has landed by 280 ms even for a far flight", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 0, 0)} origin={O} />);
    rerender(<AtlasCursor cue={cue(2, "fly", 5000, 3000)} origin={O} />);
    await advance(290);
    expect(at()).toEqual({ x: 5000, y: 3000 });
  });

  it("a press does not wait for the flight: it lands on the point at once", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 0, 0)} origin={O} />);
    rerender(<AtlasCursor cue={cue(2, "fly", 1000, 0)} origin={O} />);
    await advance(30);
    expect(at()!.x).toBeLessThan(1000);
    rerender(<AtlasCursor cue={cue(3, "press", 1000, 0)} origin={O} />);
    expect(at()).toEqual({ x: 1000, y: 0 });
  });

  it("a new cue mid-flight starts from where the cursor is and goes on to the new point", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 0, 0)} origin={O} />);
    rerender(<AtlasCursor cue={cue(2, "fly", 1000, 0)} origin={O} />);
    await advance(150);
    const mid = at()!;
    rerender(<AtlasCursor cue={cue(3, "fly", 0, 800)} origin={O} />);
    await advance(450);
    expect(at()).toEqual({ x: 0, y: 800 });
    expect(mid.x).toBeGreaterThan(0);
  });

  it("press snaps to the point, fills the ring for 420 ms and marks the phase", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 100, 100)} origin={O} />);
    rerender(<AtlasCursor cue={cue(2, "press", 400, 300)} origin={O} />);
    expect(at()).toEqual({ x: 400, y: 300 });
    expect(el()).toHaveAttribute("data-phase", "press");
    expect(ring()).toBe("press");
    await advance(450);
    expect(ring()).toBe("off");
    rerender(<AtlasCursor cue={cue(3, "rest", 400, 300)} origin={O} />);
    expect(el()).toHaveAttribute("data-phase", "rest");
  });

  it("shows, keeps and removes the label chip", () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 10, 10, "Reply")} origin={O} />);
    expect(screen.getByTestId("atlas-cursor-chip")).toHaveTextContent("Reply");
    rerender(<AtlasCursor cue={cue(2, "press", 10, 10)} origin={O} />);
    expect(screen.getByTestId("atlas-cursor-chip")).toHaveTextContent("Reply");
    rerender(<AtlasCursor cue={cue(3, "rest", 10, 10, null)} origin={O} />);
    expect(screen.queryByTestId("atlas-cursor-chip")).not.toBeInTheDocument();
  });

  it("renders the label as text, never as markup", () => {
    render(<AtlasCursor cue={cue(1, "fly", 10, 10, "<img src=x onerror=alert(1)>")} origin={O} />);
    expect(screen.getByTestId("atlas-cursor-chip").querySelector("img")).toBeNull();
  });

  it("fades out 5 s after a rest, 8 s after a bare fly, and reports both edges", async () => {
    const onVisible = vi.fn();
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 10, 10)} origin={O} onVisible={onVisible} />);
    expect(onVisible).toHaveBeenLastCalledWith(true);
    await advance(CURSOR_STALE_MS - 100);
    expect(el()).toHaveAttribute("data-visible", "true");
    await advance(200);
    expect(el()).toHaveAttribute("data-visible", "false");
    expect(onVisible).toHaveBeenLastCalledWith(false);
    rerender(<AtlasCursor cue={cue(2, "rest", 10, 10)} origin={O} onVisible={onVisible} />);
    expect(el()).toHaveAttribute("data-visible", "true");
    await advance(CURSOR_REST_MS - 100);
    expect(el()).toHaveAttribute("data-visible", "true");
    await advance(200);
    expect(el()).toHaveAttribute("data-visible", "false");
  });

  it("a cursor that faded out reappears at its target instead of flying in", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "rest", 0, 0)} origin={O} />);
    await advance(CURSOR_REST_MS + 100);
    rerender(<AtlasCursor cue={cue(2, "fly", 700, 600)} origin={O} />);
    expect(at()).toEqual({ x: 700, y: 600 });
  });

  it("a point cue flies, shows its label and rests by itself", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "rest", 0, 0)} origin={O} />);
    rerender(<AtlasCursor cue={cue(2, "point", 600, 400, "Send")} origin={O} />);
    // Guiding takes its time: still on its way after the longest time for acting.
    await advance(300);
    expect(at()).not.toEqual({ x: 600, y: 400 });
    // 721 points: 721 / 1.5 + 240 ms.
    await advance(600);
    expect(at()).toEqual({ x: 600, y: 400 });
    expect(screen.getByTestId("atlas-cursor-chip")).toHaveTextContent("Send");
    await advance(CURSOR_REST_MS + 100);
    expect(el()).toHaveAttribute("data-visible", "false");
  });

  it("draws in the window's own coordinates (global minus the screen origin)", () => {
    render(<AtlasCursor cue={cue(1, "fly", 1600, 100)} origin={{ x: 1440, y: -100 }} />);
    expect(at()).toEqual({ x: 160, y: 200 });
  });

  it("follows a screen origin change while at rest", () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "rest", 1600, 100)} origin={{ x: 1440, y: -100 }} />);
    rerender(<AtlasCursor cue={cue(1, "rest", 1600, 100)} origin={{ x: 1500, y: 0 }} />);
    expect(at()).toEqual({ x: 100, y: 100 });
  });

  it("snaps instead of flying under Reduce Motion", () => {
    vi.stubGlobal("matchMedia", (q: string) => ({ matches: q.includes("reduce"), addEventListener() {}, removeEventListener() {} }));
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 0, 0)} origin={O} />);
    rerender(<AtlasCursor cue={cue(2, "fly", 900, 700)} origin={O} />);
    expect(at()).toEqual({ x: 900, y: 700 });
  });

  it("never takes a click", () => {
    render(<AtlasCursor cue={cue(1, "fly", 1, 1)} origin={O} />);
    expect(el()).toHaveStyle({ pointerEvents: "none" });
    expect(screen.getByTestId("atlas-cursor-layer")).toHaveStyle({ pointerEvents: "none" });
  });

  // ---- used like a hand: the backend waits `ms` for the flight before it clicks ----

  it("a fly with ms takes exactly that long, so it lands as the click happens", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 100, 500)} origin={O} />);
    rerender(<AtlasCursor cue={{ ...cue(2, "fly", 900, 500), ms: 420 }} origin={O} />);
    await advance(300);
    expect(at()).not.toEqual({ x: 900, y: 500 });
    await advance(140);
    expect(at()).toEqual({ x: 900, y: 500 });
  });

  it("first appearance with a from point (the pill) flies out of it instead of popping up", async () => {
    const onVisible = vi.fn();
    render(<AtlasCursor cue={{ ...cue(1, "fly", 900, 200), ms: 380, from: { x: 700, y: 800 } }} origin={O} onVisible={onVisible} />);
    expect(el()).toHaveAttribute("data-visible", "true");
    expect(onVisible).toHaveBeenLastCalledWith(true);
    await advance(30);
    const start = at()!;
    expect(start.y).toBeGreaterThan(600);
    await advance(400);
    expect(at()).toEqual({ x: 900, y: 200 });
  });

  it("stays on screen while Atlas works (held) and rests out once it stops", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "rest", 10, 10)} origin={O} held />);
    await advance(CURSOR_REST_MS * 3);
    expect(el()).toHaveAttribute("data-visible", "true");
    expect(el()).toHaveAttribute("data-busy", "true");
    rerender(<AtlasCursor cue={cue(1, "rest", 10, 10)} origin={O} held={false} />);
    expect(el()).toHaveAttribute("data-busy", "false");
    await advance(CURSOR_REST_MS - 100);
    expect(el()).toHaveAttribute("data-visible", "true");
    await advance(200);
    expect(el()).toHaveAttribute("data-visible", "false");
  });

  it("held does not bring back a cursor that never appeared", async () => {
    render(<AtlasCursor cue={null} origin={O} held />);
    await advance(100);
    expect(el()).toHaveAttribute("data-visible", "false");
  });

  it("stops its timers and frame loop on unmount", async () => {
    const { rerender, unmount } = render(<AtlasCursor cue={cue(1, "fly", 0, 0)} origin={O} />);
    rerender(<AtlasCursor cue={cue(2, "fly", 900, 700)} origin={O} />);
    unmount();
    expect(vi.getTimerCount()).toBe(0);
  });

  // ---- the label belongs to its action: an undefined label keeps the chip only while the cursor is up and held ----

  it("after a rest fades out, a cue with no label shows no chip", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "rest", 10, 10, "Delete")} origin={O} />);
    expect(screen.getByTestId("atlas-cursor-chip")).toHaveTextContent("Delete");
    await advance(CURSOR_REST_MS + 100);
    expect(el()).toHaveAttribute("data-visible", "false");
    rerender(<AtlasCursor cue={cue(2, "fly", 300, 200)} origin={O} />);
    expect(el()).toHaveAttribute("data-visible", "true");
    expect(screen.queryByTestId("atlas-cursor-chip")).not.toBeInTheDocument();
  });

  it("after a bare fly goes stale and fades out, a press with no label shows no chip", async () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 10, 10, "Delete")} origin={O} />);
    expect(screen.getByTestId("atlas-cursor-chip")).toHaveTextContent("Delete");
    await advance(CURSOR_STALE_MS + 100);
    expect(el()).toHaveAttribute("data-visible", "false");
    rerender(<AtlasCursor cue={cue(2, "press", 300, 200)} origin={O} />);
    expect(screen.queryByTestId("atlas-cursor-chip")).not.toBeInTheDocument();
  });

  it("when held turns false and the cursor then fades, the old label is gone", async () => {
    const delete1 = cue(1, "fly", 10, 10, "Delete");
    const { rerender } = render(<AtlasCursor cue={delete1} origin={O} held />);
    await advance(CURSOR_STALE_MS + 100);
    // Held: it never fades, so the chip stays with it.
    expect(el()).toHaveAttribute("data-visible", "true");
    expect(screen.getByTestId("atlas-cursor-chip")).toHaveTextContent("Delete");
    rerender(<AtlasCursor cue={delete1} origin={O} held={false} />);
    await advance(CURSOR_REST_MS + 100);
    expect(el()).toHaveAttribute("data-visible", "false");
    expect(screen.queryByTestId("atlas-cursor-chip")).not.toBeInTheDocument();
  });

  it("a cue with no label arriving after held turned false shows no chip", () => {
    const delete1 = cue(1, "fly", 10, 10, "Delete");
    const { rerender } = render(<AtlasCursor cue={delete1} origin={O} held />);
    rerender(<AtlasCursor cue={delete1} origin={O} held={false} />);
    rerender(<AtlasCursor cue={cue(2, "rest", 10, 10)} origin={O} held={false} />);
    expect(screen.queryByTestId("atlas-cursor-chip")).not.toBeInTheDocument();
  });

  it("guard: within one action, an undefined label keeps the chip while the cursor is up and held", () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 10, 10, "Delete")} origin={O} held />);
    rerender(<AtlasCursor cue={cue(2, "press", 10, 10)} origin={O} held />);
    expect(screen.getByTestId("atlas-cursor-chip")).toHaveTextContent("Delete");
  });

  it("guard: a cue with label null removes the chip", () => {
    const { rerender } = render(<AtlasCursor cue={cue(1, "fly", 10, 10, "Delete")} origin={O} />);
    expect(screen.getByTestId("atlas-cursor-chip")).toHaveTextContent("Delete");
    rerender(<AtlasCursor cue={cue(2, "press", 10, 10, null)} origin={O} />);
    expect(screen.queryByTestId("atlas-cursor-chip")).not.toBeInTheDocument();
  });
});
