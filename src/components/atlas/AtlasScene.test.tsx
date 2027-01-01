// Atlas v2: one scene window (default export of ./AtlasScene; prop `index` = the display it covers). It owns the
// subscriptions and puts the cursor, the answer cards and the ink on screen.
//
// Contract under test:
// - A cursor event moves the cursor (data-phase follows `phase`); a point event flies it there and labels it.
// - An answer event adds a card; several stack (at most 4, the oldest goes first). Each goes after 30 s, with the next
//   utterance (typed or final transcript, state listening), with a kill, but not with a pause or a partial transcript.
// - Ink events draw marks (same id replaces, at most 12); ink_clear, the next utterance and a kill remove them.
// - With the backend's `screens`, positions are local to this window's screen, an anchored answer belongs to the
//   display holding its anchor's centre only, an unanchored one to the display with the pill; a window whose index
//   has no display renders nothing.
// - When the last thing on screen goes the window calls atlasSceneHide(index) once; a window that never drew
//   anything never calls it.

import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, act } from "@testing-library/react";

const m = vi.hoisted(() => ({
  atlasSceneHide: vi.fn(),
  // Asked for once the page listens: what it missed while it loaded (AtlasScene.place.test.tsx).
  atlasSceneLayout: vi.fn(),
  atlasGetStatus: vi.fn(),
  onAtlasAnswer: vi.fn(),
  onAtlasCursor: vi.fn(),
  onAtlasInk: vi.fn(),
  onAtlasInkClear: vi.fn(),
  onAtlasInkRemove: vi.fn(),
  onAtlasPoint: vi.fn(),
  onAtlasState: vi.fn(),
  onAtlasTranscript: vi.fn(),
  // The speech bubble also listens to these four (AtlasScene.bubble.test.tsx tests it).
  onAtlasSay: vi.fn(),
  onAtlasStep: vi.fn(),
  onAtlasReceipt: vi.fn(),
  onAtlasConfirm: vi.fn(),
  onAtlasHighlight: vi.fn(),
  onAtlasLayout: vi.fn(),
}));
vi.mock("../../lib/atlasIpc", () => m);

import AtlasScene, { ANSWER_TTL_MS, MAX_ANSWERS } from "./AtlasScene";
import { CURSOR_REST_MS } from "./AtlasCursor";

type Listener = (e: unknown) => void;
type Channel = "answer" | "cursor" | "ink" | "inkClear" | "inkRemove" | "point" | "state" | "transcript" | "say" | "step" | "receipt" | "confirm";
const listeners: Record<Channel, Listener[]> = {
  answer: [],
  cursor: [],
  ink: [],
  inkClear: [],
  inkRemove: [],
  point: [],
  state: [],
  transcript: [],
  say: [],
  step: [],
  receipt: [],
  confirm: [],
};
const unlisten = vi.fn();
function emit(ch: Channel, e: unknown) {
  act(() => {
    for (const l of [...listeners[ch]]) l(e);
  });
}

const SCREENS = [
  { x: 0, y: 0, w: 1440, h: 900 },
  { x: 1440, y: -100, w: 1920, h: 1080 },
];
const PILL = { x: 440, y: 640, w: 560, h: 260 };
const LAYOUT = { screens: SCREENS, pill: PILL, pill_screen: 0 };
const cursor = (phase: string, x: number, y: number, label: string | null = null, extra = {}) => ({ type: "cursor", x, y, action_id: "1", label, phase, ...extra });
const answer = (text: string, anchor: [number, number, number, number] | null = null, extra = {}) => ({
  type: "answer",
  text,
  x: anchor?.[0] ?? null,
  y: anchor?.[1] ?? null,
  w: anchor?.[2] ?? null,
  h: anchor?.[3] ?? null,
  ...extra,
});
const ink = (id: string, shape: string, extra = {}) => ({ type: "ink", id, shape, x: 100, y: 100, w: 80, h: 30, x2: null, y2: null, text: null, color: "accent", ...extra });
const tr = (stage: string) => ({ type: "transcript", session: 1, text: "hello", stage });
const state = (s: string) => ({ type: "state", state: s, voice: "connected", reason: null });
const flush = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
const advance = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));
const cardTexts = () => screen.queryAllByTestId("atlas-answer").map((c) => c.textContent);
const inkIds = () => screen.queryAllByTestId("atlas-ink").map((n) => n.getAttribute("data-id"));
const cursorPos = () => /translate\((-?[\d.]+)px, (-?[\d.]+)px\)/.exec(screen.getByTestId("atlas-cursor").style.transform)!.slice(1).map(Number);

beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  for (const k of Object.keys(listeners) as Channel[]) listeners[k] = [];
  const sub = (ch: Channel) => (l: Listener) => {
    listeners[ch].push(l);
    return Promise.resolve(unlisten);
  };
  m.onAtlasAnswer.mockImplementation(sub("answer"));
  m.onAtlasCursor.mockImplementation(sub("cursor"));
  m.onAtlasInk.mockImplementation(sub("ink"));
  m.onAtlasInkClear.mockImplementation(sub("inkClear"));
m.onAtlasInkRemove.mockImplementation(sub("inkRemove"));
  m.onAtlasPoint.mockImplementation(sub("point"));
  m.onAtlasState.mockImplementation(sub("state"));
  m.onAtlasTranscript.mockImplementation(sub("transcript"));
  m.onAtlasSay.mockImplementation(sub("say"));
  m.onAtlasStep.mockImplementation(sub("step"));
  m.onAtlasReceipt.mockImplementation(sub("receipt"));
  m.onAtlasConfirm.mockImplementation(sub("confirm"));
  m.onAtlasHighlight.mockResolvedValue(unlisten);
  m.onAtlasLayout.mockResolvedValue(unlisten);
  m.atlasSceneHide.mockResolvedValue(undefined);
  m.atlasSceneLayout.mockResolvedValue(null);
  m.atlasGetStatus.mockResolvedValue(null);
});
afterEach(() => {
  vi.useRealTimers();
});

describe("AtlasScene: gating", () => {
  it("unsubscribes everything on unmount and leaves no timer behind", async () => {
    const { unmount } = render(<AtlasScene index={0} />);
    await flush();
    emit("answer", answer("x"));
    unmount();
    // 8 scene channels + say, step, receipt and confirm for the speech bubble + highlight and
    // layout, which it is placed by.
    expect(unlisten).toHaveBeenCalledTimes(14);
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe("AtlasScene: cursor", () => {
  it("moves the cursor with cursor events and follows the phase", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("fly", 300, 200, "Reply"));
    expect(cursorPos()).toEqual([300, 200]);
    expect(screen.getByTestId("atlas-cursor-chip")).toHaveTextContent("Reply");
    emit("cursor", cursor("press", 300, 200, null));
    expect(screen.getByTestId("atlas-cursor")).toHaveAttribute("data-phase", "press");
    expect(screen.getByTestId("atlas-cursor-chip")).toHaveTextContent("Reply");
    emit("cursor", cursor("rest", 300, 200));
    expect(screen.getByTestId("atlas-cursor")).toHaveAttribute("data-phase", "rest");
  });

  it("the first cursor of a task flies out of the pill for the event's ms", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    // The pill's top centre is (720, 640) in global points.
    emit("cursor", cursor("fly", 300, 200, "Reply", { ...LAYOUT, ms: 380 }));
    await advance(20);
    const [x, y] = cursorPos();
    expect(y).toBeGreaterThan(450);
    expect(x).toBeGreaterThan(500);
    await advance(400);
    expect(cursorPos()).toEqual([300, 200]);
  });

  it("keeps the cursor up while Atlas thinks or acts, then lets it rest out", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("acting"));
    emit("cursor", cursor("rest", 300, 200));
    await advance(CURSOR_REST_MS * 2);
    expect(screen.getByTestId("atlas-cursor")).toHaveAttribute("data-visible", "true");
    emit("state", state("idle"));
    await advance(CURSOR_REST_MS + 100);
    expect(screen.getByTestId("atlas-cursor")).toHaveAttribute("data-visible", "false");
  });

  it("a point event flies the cursor there and labels it", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("rest", 10, 10));
    emit("point", { type: "point", x: 500, y: 400, label: "Send" });
    await advance(1250);
    expect(cursorPos()).toEqual([500, 400]);
    expect(screen.getByTestId("atlas-cursor-chip")).toHaveTextContent("Send");
  });

  it("draws the cursor in this window's coordinates when the backend gives the screens", async () => {
    render(<AtlasScene index={1} />);
    await flush();
    emit("cursor", cursor("fly", 1640, 100, null, LAYOUT));
    // It comes out of the pill first (a flight of at most 280 ms without `ms`).
    await advance(300);
    expect(cursorPos()).toEqual([200, 200]);
  });

  it("on a way to another display the cursor is never where no display is", async () => {
    const screens = [SCREENS[0], { x: 1440, y: 600, w: 1440, h: 900 }];
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("rest", 1400, 100, null, { screens, pill: null, pill_screen: null }));
    emit("point", { type: "point", x: 1900, y: 700, label: null });
    for (let i = 0; i < 80; i++) {
      await advance(16);
      const [x, y] = cursorPos();
      expect(x < 1440 || y >= 600, `${x}, ${y}`).toBe(true);
    }
    expect(cursorPos()).toEqual([1900, 700]);
  });
});

describe("AtlasScene: answers", () => {
  it("adds a card per answer, in order, and stacks them", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("answer", answer("one"));
    emit("answer", answer("two **b**", [600, 300, 100, 20]));
    expect(cardTexts()).toEqual(["two b"]);
  });

  // Older answers that stay up at their own spots read as the same answer
  // duplicated around the screen. Only the newest answer is shown.
  it("keeps only the newest card", async () => {
    expect(MAX_ANSWERS).toBe(1);
    render(<AtlasScene index={0} />);
    await flush();
    for (let i = 1; i <= 6; i++) emit("answer", answer(`a${i}`));
    expect(cardTexts()).toEqual(["a6"]);
  });

  it("keeps a card for minutes, removes it only at the backstop, and only that one", async () => {
    expect(ANSWER_TTL_MS).toBeGreaterThanOrEqual(5 * 60_000);
    render(<AtlasScene index={0} />);
    await flush();
    emit("answer", answer("old"));
    await advance(10_000);
    emit("answer", answer("new"));
    await advance(ANSWER_TTL_MS - 10_000 + 100);
    expect(cardTexts()).toEqual(["new"]);
    await advance(10_000);
    expect(cardTexts()).toEqual([]);
  });

  it.each([
    ["a typed transcript", "transcript", tr("typed")],
    ["a final transcript", "transcript", tr("final")],
    ["speech starting", "state", state("listening")],
    ["a kill (Esc-Esc)", "state", state("killed")],
  ] as const)("goes with %s", async (_l, ch, ev) => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("answer", answer("x"));
    emit("ink", ink("k1", "box"));
    emit(ch, ev);
    expect(cardTexts()).toEqual([]);
    expect(inkIds()).toEqual([]);
  });

  it.each([
    ["a partial transcript", "transcript", tr("partial")],
    ["a pause", "state", state("paused")],
    ["thinking", "state", state("thinking")],
    ["a not-understood notice", "transcript", { type: "not_understood", text: "x", ambiguous: false }],
  ] as const)("stays through %s", async (_l, ch, ev) => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("answer", answer("x"));
    emit(ch, ev);
    expect(cardTexts()).toEqual(["x"]);
  });

  // Atlas's own lines ("Atlas: Done", "Atlas: I couldn't confirm it worked") arrive as `final`
  // transcripts with `session: null`. They are not the user's next utterance: the answer it just gave and the pointing
  // ink it drew must stay. Only the user's final (a session) takes them, and a typed command (stage "typed", which
  // never has a session) still does.
  const atlasFinal = { type: "transcript", session: null, text: "Atlas: Done", stage: "final" };
  const userFinal = { type: "transcript", session: 4, text: "and the second one", stage: "final" };
  const typed = { type: "transcript", session: null, text: "click reply", stage: "typed" };

  it("stays through Atlas's own session-less final", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("answer", answer("x"));
    emit("ink", ink("k1", "box"));
    emit("ink", ink("k2", "note", { text: "keep" }));
    emit("transcript", atlasFinal);
    expect(cardTexts()).toEqual(["x"]);
    expect(inkIds().sort()).toEqual(["k1", "k2"]);
  });

  it.each([
    ["the user's final (a session)", userFinal],
    ["a typed command (no session)", typed],
  ] as const)("goes with %s", async (_l, ev) => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("answer", answer("x"));
    emit("ink", ink("k1", "box"));
    emit("ink", ink("k2", "note", { text: "keep" }));
    emit("transcript", ev);
    expect(cardTexts()).toEqual([]);
    expect(inkIds()).toEqual(["k2"]); // the note stays: only answers and pointing marks go
  });
});

describe("AtlasScene: notes and drawings", () => {
  it.each([
    ["a final transcript", "transcript", tr("final")],
    ["speech starting", "state", state("listening")],
  ] as const)("stay through %s while other marks go", async (_l, ch, ev) => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("ink", ink("k1", "box"));
    emit("ink", ink("k2", "note", { text: "keep" }));
    emit("ink", ink("k3", "path", { points: [[1, 2], [3, 4]] }));
    emit(ch, ev);
    expect(inkIds().sort()).toEqual(["k2", "k3"]);
  });

  it("go with a kill or ink_clear, and one by one with ink_remove", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("ink", ink("k2", "note", { text: "keep" }));
    emit("ink", ink("k3", "path", { points: [[1, 2], [3, 4]] }));
    emit("inkRemove", { type: "ink_remove", id: "k3" });
    expect(inkIds()).toEqual(["k2"]);
    emit("state", state("killed"));
    expect(inkIds()).toEqual([]);
  });
});

describe("AtlasScene: ink", () => {
  it("draws marks, replaces one with the same id and caps the count at 12", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("ink", ink("k1", "box"));
    emit("ink", ink("k2", "label", { text: "Here" }));
    emit("ink", ink("k1", "circle"));
    expect(screen.getAllByTestId("atlas-ink").map((n) => `${n.getAttribute("data-id")}:${n.getAttribute("data-shape")}`).sort()).toEqual(["k1:circle", "k2:label"]);
    for (let i = 0; i < 14; i++) emit("ink", ink(`m${i}`, "box"));
    expect(screen.getAllByTestId("atlas-ink")).toHaveLength(12);
    expect(inkIds()).not.toContain("k1");
    expect(inkIds()).toContain("m13");
  });

  it("ink_clear removes every mark", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("ink", ink("k1", "box"));
    emit("ink", ink("k2", "arrow", { x2: 5, y2: 5 }));
    emit("inkClear", { type: "ink_clear" });
    expect(inkIds()).toEqual([]);
  });

  it("ink does not time out", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("ink", ink("k1", "box"));
    await advance(10 * 60_000);
    expect(inkIds()).toEqual(["k1"]);
  });
});

describe("AtlasScene: displays", () => {
  it("shows an anchored answer only on the display holding its anchor", async () => {
    const a = render(<AtlasScene index={0} />);
    const b = render(<AtlasScene index={1} />);
    await flush();
    emit("answer", answer("on two", [1600, 100, 100, 20], LAYOUT));
    expect(a.container.querySelectorAll('[data-testid="atlas-answer"]')).toHaveLength(0);
    expect(b.container.querySelectorAll('[data-testid="atlas-answer"]')).toHaveLength(1);
    // Local to the second display: 1600 - 1440 = 160, 100 + 100 = 200; the card sits 12 below the anchor (200 + 20 + 12).
    expect(b.container.querySelector<HTMLElement>('[data-testid="atlas-answer"]')!.style.top).toBe("232px");
  });

  it("shows an unanchored answer only on the display with the pill", async () => {
    const a = render(<AtlasScene index={0} />);
    const b = render(<AtlasScene index={1} />);
    await flush();
    emit("answer", answer("near the pill", null, LAYOUT));
    expect(a.container.querySelectorAll('[data-testid="atlas-answer"]')).toHaveLength(1);
    expect(b.container.querySelectorAll('[data-testid="atlas-answer"]')).toHaveLength(0);
  });

  it("draws ink on every display in its local coordinates (clipped by the window)", async () => {
    const b = render(<AtlasScene index={1} />);
    await flush();
    emit("ink", ink("k1", "box", { x: 1540, y: 100, ...LAYOUT }));
    const r = b.container.querySelector("rect")!;
    expect(r.getAttribute("x")).toBe("97");
    expect(r.getAttribute("y")).toBe("197");
  });

  it("a window whose index has no display renders nothing", async () => {
    const { container } = render(<AtlasScene index={2} />);
    await flush();
    emit("cursor", cursor("fly", 10, 10, null, LAYOUT));
    expect(container).toBeEmptyDOMElement();
  });
});

describe("AtlasScene: hiding the window", () => {
  it("asks the backend to hide the window once, when the last thing is gone", async () => {
    render(<AtlasScene index={1} />);
    await flush();
    expect(m.atlasSceneHide).not.toHaveBeenCalled();
    emit("answer", answer("x"));
    emit("ink", ink("k1", "box"));
    emit("transcript", tr("typed"));
    await flush();
    expect(m.atlasSceneHide).toHaveBeenCalledTimes(1);
    expect(m.atlasSceneHide).toHaveBeenCalledWith(1);
  });

  it("waits for the cursor to fade out too", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("rest", 5, 5));
    emit("answer", answer("x"));
    emit("state", state("killed"));
    // the "Stopped" notice stands while killed, so leave the killed state before the cursor rest.
    emit("state", state("idle"));
    await flush();
    expect(m.atlasSceneHide).not.toHaveBeenCalled();
    await advance(CURSOR_REST_MS + 100);
    expect(m.atlasSceneHide).toHaveBeenCalledTimes(1);
  });
});
