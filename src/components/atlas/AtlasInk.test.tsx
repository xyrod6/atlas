// The ink layer of one scene window (default export of ./AtlasInk).
//
// Contract under test (props: `marks` = decoded ink events in global points, `origin` = the window's screen top-left,
// `screen` {w, h}):
// - Every mark renders one `atlas-ink` element carrying data-id, data-shape and data-color; boxes, circles,
//   underlines and arrows are SVG with a wider edge under the coloured stroke; labels are text plates with a ball in the mark's colour.
// - Geometry is in the window's own coordinates (global minus origin): a box is its rect padded by 3.
// - A label's text is plain text (never markup) and its plate stands above the anchor, on screen, clear of the other
//   marks and notes, and stays there while nothing is drawn on it (sceneGeometry.test.ts has the rules).
// - Marks are drawn in over a frame (data-drawn goes true after ~20 ms) unless `instant`.
// - Nothing takes a click.

import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, act } from "@testing-library/react";
import AtlasInk, { type InkMark } from "./AtlasInk";

const O = { x: 0, y: 0 };
const SCREEN = { w: 1440, h: 900 };
const mark = (over: Partial<InkMark> & { id: string; shape: InkMark["shape"] }): InkMark => ({
  type: "ink",
  x: 100,
  y: 100,
  w: 80,
  h: 30,
  x2: null,
  y2: null,
  text: null,
  color: "accent",
  ...over,
});
const advance = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe("AtlasInk", () => {
  it("draws nothing for no marks", () => {
    render(<AtlasInk marks={[]} origin={O} screen={SCREEN} />);
    expect(screen.queryByTestId("atlas-ink")).not.toBeInTheDocument();
  });

  it("draws a box around the rect, padded by 3, in the window's own coordinates", () => {
    render(<AtlasInk marks={[mark({ id: "b", shape: "box", x: 1540, y: 100 })]} origin={{ x: 1440, y: -100 }} screen={SCREEN} />);
    const g = screen.getByTestId("atlas-ink");
    expect(g).toHaveAttribute("data-shape", "box");
    const rects = g.querySelectorAll("rect");
    // The edge and the coloured stroke share one geometry.
    expect(rects).toHaveLength(2);
    for (const r of rects) {
      expect(r.getAttribute("x")).toBe("97");
      expect(r.getAttribute("y")).toBe("197");
      expect(r.getAttribute("width")).toBe("86");
      expect(r.getAttribute("height")).toBe("36");
    }
  });

  it("draws a circle that contains the rect's corners, an underline below it and an arrow with a head", () => {
    render(
      <AtlasInk
        marks={[
          mark({ id: "c", shape: "circle", color: "red" }),
          mark({ id: "u", shape: "underline", color: "green" }),
          mark({ id: "a", shape: "arrow", x: 10, y: 10, x2: 200, y2: 90, color: "yellow" }),
        ]}
        origin={O}
        screen={SCREEN}
      />,
    );
    const [c, u, a] = screen.getAllByTestId("atlas-ink");
    const e = c.querySelector("ellipse")!;
    expect(Number(e.getAttribute("rx"))).toBeGreaterThan(40);
    expect(c).toHaveAttribute("data-color", "red");
    expect(u.querySelector("path")!.getAttribute("d")).toBe("M 100 134 L 180 134");
    const d = a.querySelector("path")!.getAttribute("d")!;
    expect(d.startsWith("M 10 10 L 200 90 M ")).toBe(true);
    expect(d.match(/L/g)).toHaveLength(3);
  });

  it("draws a label as a text plate above its anchor, flush with it", () => {
    render(<AtlasInk marks={[mark({ id: "l", shape: "label", x: 100, y: 100, w: 80, h: 30, text: "Click here" })]} origin={O} screen={SCREEN} />);
    const l = screen.getByTestId("atlas-ink");
    expect(l).toHaveTextContent("Click here");
    expect([l.style.left, l.style.top]).toEqual(["100px", `${100 - 10 - 36}px`]);
  });

  it("shows label text as text, not markup", () => {
    render(<AtlasInk marks={[mark({ id: "l", shape: "label", text: "<img src=x onerror=alert(1)>" })]} origin={O} screen={SCREEN} />);
    expect(screen.getByTestId("atlas-ink").querySelector("img")).toBeNull();
  });

  const label = () => screen.getAllByTestId("atlas-ink").find((n) => n.getAttribute("data-shape") === "label")!;

  it("a label keeps its place when marks come and go beside it, and moves only for one drawn on it", () => {
    const l = mark({ id: "l", shape: "label", x: 500, y: 310, text: "Here" });
    const show = (...others: InkMark[]) => <AtlasInk marks={[...others, l]} origin={O} screen={SCREEN} />;
    const { rerender } = render(show());
    expect([label().style.left, label().style.top]).toEqual(["500px", "264px"]);
    rerender(show(mark({ id: "b", shape: "box", x: 700, y: 250, w: 200, h: 60 })));
    expect([label().style.left, label().style.top]).toEqual(["500px", "264px"]);
    // A note right on it.
    rerender(show(mark({ id: "n", shape: "note", x: 480, y: 250, w: 300, h: 40, text: "x" })));
    const moved = [label().style.left, label().style.top];
    expect(moved).not.toEqual(["500px", "264px"]);
    // The note goes: the label does not jump back.
    rerender(show());
    expect([label().style.left, label().style.top]).toEqual(moved);
  });

  it("a label that had to go far from what it names gets a line to it", () => {
    const l = mark({ id: "l", shape: "label", x: 500, y: 310, text: "Here" });
    const { rerender } = render(<AtlasInk marks={[l]} origin={O} screen={SCREEN} />);
    expect(screen.queryByTestId("atlas-ink-leader")).not.toBeInTheDocument();
    rerender(<AtlasInk marks={[mark({ id: "n", shape: "note", x: 300, y: 150, w: 500, h: 400, text: "x" }), l]} origin={O} screen={SCREEN} />);
    expect(screen.getByTestId("atlas-ink-leader")).toBeInTheDocument();
  });

  it("keeps a label near the screen edge fully on screen", () => {
    render(<AtlasInk marks={[mark({ id: "l", shape: "label", x: 1400, y: 880, w: 30, h: 15, text: "Edge case label" })]} origin={O} screen={SCREEN} />);
    const l = screen.getByTestId("atlas-ink");
    expect(parseInt(l.style.left, 10)).toBeGreaterThanOrEqual(8);
    expect(parseInt(l.style.top, 10)).toBeGreaterThanOrEqual(8);
    expect(parseInt(l.style.left, 10)).toBeLessThan(1440 - 100);
  });

  it("draws marks in after a frame, or at once when instant", async () => {
    const { unmount } = render(<AtlasInk marks={[mark({ id: "b", shape: "box" })]} origin={O} screen={SCREEN} />);
    expect(screen.getByTestId("atlas-ink")).toHaveAttribute("data-drawn", "false");
    await advance(40);
    expect(screen.getByTestId("atlas-ink")).toHaveAttribute("data-drawn", "true");
    unmount();
    render(<AtlasInk marks={[mark({ id: "b", shape: "box" })]} origin={O} screen={SCREEN} instant />);
    expect(screen.getByTestId("atlas-ink")).toHaveAttribute("data-drawn", "true");
  });

  it("draws a note as a text box of its size, with its text size, as text not markup", () => {
    render(<AtlasInk marks={[mark({ id: "n", shape: "note", x: 100, y: 120, w: 300, h: 80, text: "Buy <b>milk</b>", size: 32 })]} origin={{ x: 0, y: 20 }} screen={SCREEN} />);
    const n = screen.getByTestId("atlas-ink");
    expect(n.getAttribute("data-shape")).toBe("note");
    expect(n).toHaveTextContent("Buy <b>milk</b>");
    expect(n.querySelector("b")).toBeNull();
    expect([n.style.left, n.style.top, n.style.width, n.style.minHeight, n.style.fontSize]).toEqual(["100px", "100px", "300px", "80px", "32px"]);
  });

  it("gives a note without a size the default text size", () => {
    render(<AtlasInk marks={[mark({ id: "n", shape: "note", text: "x" })]} origin={O} screen={SCREEN} />);
    expect(screen.getByTestId("atlas-ink").style.fontSize).toBe("18px");
  });

  it("draws a freehand line through its points", () => {
    render(<AtlasInk marks={[mark({ id: "p", shape: "path", points: [[10, 20], [30, 40], [50, 20]] })]} origin={{ x: 0, y: 10 }} screen={SCREEN} instant />);
    const g = screen.getByTestId("atlas-ink");
    expect(g.getAttribute("data-shape")).toBe("path");
    const d = g.querySelector(".atlas-ink-color path")?.getAttribute("d");
    expect(d).toBe("M 10 10 L 30 30 L 50 10");
  });

  it("colors a note's text and border and a label's ball, and leaves the text of a default note as it is", () => {
    render(
      <AtlasInk
        marks={[mark({ id: "r", shape: "note", text: "x", color: "white" }), mark({ id: "d", shape: "note", text: "y" }), mark({ id: "l", shape: "label", text: "z", color: "white" })]}
        origin={O}
        screen={SCREEN}
      />,
    );
    const [r, d, l] = screen.getAllByTestId("atlas-ink");
    expect(r).toHaveStyle({ color: "#ffffff", borderColor: "#ffffff" });
    expect(d.style.color).toBe("");
    expect(l.querySelector("i")).toHaveStyle({ background: "#ffffff" });
  });

  it("strokes a shape in its color", () => {
    const colors = ["orange", "pink", "purple", "white"] as const;
    render(<AtlasInk marks={colors.map((color) => mark({ id: color, shape: "box", color }))} origin={O} screen={SCREEN} />);
    const strokes = screen.getAllByTestId("atlas-ink").map((g) => g.querySelector(".atlas-ink-color rect")!.getAttribute("stroke"));
    expect(strokes.every((s) => /^#[0-9a-f]{6}$/.test(s ?? ""))).toBe(true);
    expect(new Set(strokes).size).toBe(4);
  });

  it("aligns a note's text inside its box, which grows with the text", () => {
    render(
      <AtlasInk
        marks={[
          mark({ id: "a", shape: "note", text: "one\ntwo", align: "center", valign: "middle" }),
          mark({ id: "b", shape: "note", text: "x", align: "right", valign: "bottom" }),
          mark({ id: "c", shape: "note", text: "x" }),
        ]}
        origin={O}
        screen={SCREEN}
      />,
    );
    const at = screen.getAllByTestId("atlas-ink").map((n) => [n.style.textAlign, n.style.justifyContent, n.style.minHeight, n.style.height]);
    expect(at).toEqual([
      ["center", "center", "30px", ""],
      ["right", "flex-end", "30px", ""],
      ["", "", "30px", ""],
    ]);
  });

  it("takes no clicks", () => {
    render(<AtlasInk marks={[mark({ id: "b", shape: "box" }), mark({ id: "l", shape: "label", text: "x" })]} origin={O} screen={SCREEN} />);
    expect(screen.getByTestId("atlas-ink-layer")).toHaveStyle({ pointerEvents: "none" });
    for (const n of screen.getAllByTestId("atlas-ink")) expect(n).toHaveStyle({ pointerEvents: "none" });
  });
});
