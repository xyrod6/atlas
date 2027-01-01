// the target outline (default export of ./AtlasHighlight), rendered by the click-through overlay
// window that covers the screen holding the target. It draws a box around the element Atlas is about to act on.
//
// Contract under test:
// - A `highlight` event draws `atlas-highlight-box` around its rect, padded by 3 px, in the window's own
//   coordinates: the rect (global AX coordinates) minus the `screen` origin the backend adds (no `screen` = 0, 0).
// - The window never takes a click: the root and the box carry `pointer-events: none` inline (as well as in CSS).
// - The outline goes, and `atlasHighlightHide()` is called once so the window can be hidden, when
//   * the `highlight_clear` or the receipt of the SAME action arrives (events of another action are ignored),
//     but not before the outline has been up for 300 ms (a fast press must still be seen);
//   * the state becomes paused or killed (the person took over or pressed Esc-Esc), at once;
//   * 2 s have passed since it was drawn, whatever else happens.
// - A newer highlight replaces the outline and restarts the 2 s clock; a clear of the older action is ignored.
// - Everything stops on unmount.

import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, act } from "@testing-library/react";

const m = vi.hoisted(() => ({
  atlasHighlightHide: vi.fn(),
  onAtlasHighlight: vi.fn(),
  onAtlasReceipt: vi.fn(),
  onAtlasState: vi.fn(),
}));
vi.mock("../../lib/atlasIpc", () => m);
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn().mockResolvedValue(null) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn().mockResolvedValue(() => {}) }));

import AtlasHighlight from "./AtlasHighlight";

type Listener = (e: unknown) => void;
type Channel = "highlight" | "receipt" | "state";
const listeners: Record<Channel, Listener[]> = { highlight: [], receipt: [], state: [] };
const unlisten = vi.fn();

function emit(ch: Channel, e: unknown) {
  act(() => {
    for (const l of [...listeners[ch]]) l(e);
  });
}
const hl = (action_id: number, over: Record<string, unknown> = {}) => ({
  type: "highlight",
  action_id,
  rect: { x: 120, y: 80, w: 64, h: 22 },
  ...over,
});
const clear = (action_id: number) => ({ type: "highlight_clear", action_id });
const receipt = (action_id: number) => ({ type: "receipt", action_id, epoch: 1, disposition: "delivered_verified", retry_safe: false, reason: null, ms: 5 });
const state = (s: string) => ({ type: "state", state: s, voice: "connected", reason: null });
const flush = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
const advance = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));
const box = () => screen.getByTestId("atlas-highlight-box");
const gone = () => expect(screen.queryByTestId("atlas-highlight-box")).not.toBeInTheDocument();

beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  for (const k of Object.keys(listeners) as Channel[]) listeners[k] = [];
  const sub = (ch: Channel) => (l: Listener) => {
    listeners[ch].push(l);
    return Promise.resolve(unlisten);
  };
  m.onAtlasHighlight.mockImplementation(sub("highlight"));
  m.onAtlasReceipt.mockImplementation(sub("receipt"));
  m.onAtlasState.mockImplementation(sub("state"));
  m.atlasHighlightHide.mockResolvedValue(undefined);
});

afterEach(() => {
  vi.useRealTimers();
});

describe("AtlasHighlight: gating and drawing", () => {
  it("draws nothing until a highlight arrives", async () => {
    render(<AtlasHighlight />);
    await flush();
    gone();
    expect(m.onAtlasHighlight).toHaveBeenCalledTimes(1);
  });

  it("draws the box around the rect, padded by 3 px, with no screen offset when none is given", async () => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    expect(box()).toHaveStyle({ left: "117px", top: "77px", width: "70px", height: "28px" });
  });

  it("converts the global rect into the window's own coordinates by the screen origin", async () => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1, { rect: { x: 1500, y: 80, w: 64, h: 22 }, screen: { x: 1440, y: -100, w: 1920, h: 1080 } }));
    expect(box()).toHaveStyle({ left: "57px", top: "177px", width: "70px", height: "28px" });
  });

  it("never takes a click", async () => {
    const { container } = render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    expect(container.firstElementChild).toHaveStyle({ pointerEvents: "none" });
    expect(box()).toHaveStyle({ pointerEvents: "none" });
  });

  it("unsubscribes on unmount", async () => {
    const { unmount } = render(<AtlasHighlight />);
    await flush();
    unmount();
    expect(unlisten).toHaveBeenCalledTimes(3);
  });
});

describe("AtlasHighlight: when the outline goes", () => {
  it("clears on the receipt of the same action, after the 300 ms minimum", async () => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    await advance(100);
    emit("receipt", receipt(1));
    expect(box()).toBeInTheDocument();
    await advance(150);
    expect(box()).toBeInTheDocument();
    await advance(100); // 350 ms since it was drawn
    gone();
    expect(m.atlasHighlightHide).toHaveBeenCalledTimes(1);
  });

  it("clears at once when the minimum has already passed", async () => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    await advance(500);
    emit("highlight", clear(1));
    gone();
    expect(m.atlasHighlightHide).toHaveBeenCalledTimes(1);
  });

  it("ignores a receipt or a clear of another action", async () => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(2));
    await advance(500);
    emit("receipt", receipt(1));
    emit("highlight", clear(1));
    expect(box()).toBeInTheDocument();
    expect(m.atlasHighlightHide).not.toHaveBeenCalled();
  });

  it.each(["paused", "killed"])("clears at once when the state becomes %s, even inside the minimum", async (s) => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    await advance(50);
    emit("state", state(s));
    gone();
    expect(m.atlasHighlightHide).toHaveBeenCalledTimes(1);
  });

  it.each(["acting", "idle", "thinking"])("keeps the outline when the state becomes %s", async (s) => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    emit("state", state(s));
    expect(box()).toBeInTheDocument();
  });

  it("clears after 2 s whatever happens", async () => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    await advance(1900);
    expect(box()).toBeInTheDocument();
    await advance(200);
    gone();
    expect(m.atlasHighlightHide).toHaveBeenCalledTimes(1);
  });

  it("calls hide once, not again when a late clear follows the timeout", async () => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    await advance(2100);
    emit("highlight", clear(1));
    emit("receipt", receipt(1));
    await advance(1000);
    expect(m.atlasHighlightHide).toHaveBeenCalledTimes(1);
  });
});

describe("AtlasHighlight: a second action", () => {
  it("replaces the outline and restarts the 2 s clock", async () => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    await advance(1500);
    emit("highlight", hl(2, { rect: { x: 10, y: 10, w: 20, h: 20 } }));
    expect(box()).toHaveStyle({ left: "7px", top: "7px" });
    await advance(1500); // 3000 since the first, 1500 since the second
    expect(box()).toBeInTheDocument();
    await advance(600);
    gone();
    expect(m.atlasHighlightHide).toHaveBeenCalledTimes(1);
  });

  it("a clear of the older action does not remove the newer outline", async () => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    emit("highlight", hl(2));
    await advance(500);
    emit("highlight", clear(1));
    emit("receipt", receipt(1));
    expect(box()).toBeInTheDocument();
    emit("receipt", receipt(2));
    gone();
  });

  it("a clear that was waiting out the minimum does not remove a newer outline", async () => {
    render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    await advance(100);
    emit("highlight", clear(1)); // would fire at 300 ms
    emit("highlight", hl(2));
    await advance(400);
    expect(box()).toBeInTheDocument();
  });
});

describe("AtlasHighlight: unmount", () => {
  it("leaves no timer behind", async () => {
    const { unmount } = render(<AtlasHighlight />);
    await flush();
    emit("highlight", hl(1));
    unmount();
    await advance(5000);
    expect(m.atlasHighlightHide).not.toHaveBeenCalled();
  });
});
