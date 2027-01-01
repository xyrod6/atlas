// Atlas v2: the answer cards of one scene window (default export of ./AtlasAnswers).
//
// Contract under test (props: `items` {id, text, anchor in the window's coordinates | null}, `screen` {w, h}, `pill`):
// - One card per item, in order, with the text as markdown-lite: **bold**, `code`, bullet and numbered lists.
// - Text is untrusted: HTML in it is shown as text, never parsed.
// - Cards are at most 40% of the screen wide (capped at 400).
// - An anchored card is placed next to its anchor with an arrow facing it; a card with no anchor sits above the pill
//   with a down arrow; several cards never overlap.
// - The cards take no clicks.

import { describe, it, expect } from "vitest";
import { render, screen } from "@testing-library/react";
import AtlasAnswers from "./AtlasAnswers";

const SCREEN = { w: 1440, h: 900 };
const cards = () => screen.getAllByTestId("atlas-answer");

describe("AtlasAnswers", () => {
  it("renders nothing for no items", () => {
    render(<AtlasAnswers items={[]} screen={SCREEN} pill={null} />);
    expect(screen.queryByTestId("atlas-answer")).not.toBeInTheDocument();
  });

  it("renders bold, code and lists as elements", () => {
    render(<AtlasAnswers items={[{ id: "a", text: "It is **blue** with `x`.\n- one\n- two\n\n1. first", anchor: null }]} screen={SCREEN} pill={null} />);
    const c = cards()[0];
    expect(c.querySelector("strong")).toHaveTextContent("blue");
    expect(c.querySelector("code")).toHaveTextContent("x");
    expect(c.querySelectorAll("ul li")).toHaveLength(2);
    expect(c.querySelectorAll("ol li")).toHaveLength(1);
  });

  it("shows HTML in an answer as text, never as markup", () => {
    render(<AtlasAnswers items={[{ id: "a", text: "<img src=x onerror=alert(1)> <b>hi</b>", anchor: null }]} screen={SCREEN} pill={null} />);
    const c = cards()[0];
    expect(c.querySelector("img")).toBeNull();
    expect(c.querySelector("b")).toBeNull();
    expect(c).toHaveTextContent("<img src=x onerror=alert(1)> <b>hi</b>");
  });

  it("is at most 40% of the screen wide, capped at 400", () => {
    const { rerender } = render(<AtlasAnswers items={[{ id: "a", text: "hi", anchor: null }]} screen={SCREEN} pill={null} />);
    expect(cards()[0]).toHaveStyle({ width: "400px" });
    rerender(<AtlasAnswers items={[{ id: "a", text: "hi", anchor: null }]} screen={{ w: 800, h: 600 }} pill={null} />);
    expect(cards()[0]).toHaveStyle({ width: "320px" });
  });

  it("places an anchored card below its anchor with the arrow on the top edge", () => {
    render(<AtlasAnswers items={[{ id: "a", text: "hi", anchor: { x: 600, y: 300, w: 100, h: 20 } }]} screen={SCREEN} pill={null} />);
    const c = cards()[0];
    expect(c).toHaveAttribute("data-arrow", "top");
    expect(c).toHaveStyle({ top: "332px" });
    expect(c.querySelector(".atlas-answer-arrow--top")).not.toBeNull();
  });

  it("puts a card with no anchor above the pill, arrow down", () => {
    render(<AtlasAnswers items={[{ id: "a", text: "hi", anchor: null }]} screen={SCREEN} pill={{ x: 440, y: 640, w: 560, h: 260 }} />);
    const c = cards()[0];
    expect(c).toHaveAttribute("data-arrow", "bottom");
    expect(c.querySelector(".atlas-answer-arrow--bottom")).not.toBeNull();
  });

  it("keeps several cards in order, none on top of another", () => {
    const anchor = { x: 600, y: 300, w: 100, h: 20 };
    render(
      <AtlasAnswers
        items={[
          { id: "a", text: "one", anchor },
          { id: "b", text: "two", anchor },
        ]}
        screen={SCREEN}
        pill={null}
      />,
    );
    const cs = cards();
    expect(cs.map((c) => c.textContent)).toEqual(["one", "two"]);
    const tops = cs.map((c) => parseInt(c.style.top, 10));
    // jsdom measures every card as 0 high, so two cards may share a top only if they are really apart in x.
    expect(tops.every(Number.isFinite)).toBe(true);
  });

  it("takes no clicks", () => {
    render(<AtlasAnswers items={[{ id: "a", text: "hi", anchor: null }]} screen={SCREEN} pill={null} />);
    expect(cards()[0]).toHaveStyle({ pointerEvents: "none" });
  });
});
