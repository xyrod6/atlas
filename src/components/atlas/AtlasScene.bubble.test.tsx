// The speech bubble of the scene windows (AtlasScene). Atlas talks through a bubble at its own
// AI cursor instead of the bottom pill: its `say` text, the live status, what it heard, errors, and the confirm
// question at the target being confirmed. Answers keep their own cards (AtlasScene.test.tsx).
//
// DOM contract (the builder's, test ids in quotes):
// - Each bubble is an element `atlas-bubble` with `data-role` "cursor" or "confirm", `style.left` / `style.top` in px (local to
//   the window's screen), `data-w` / `data-h` in px (the size handed to `placeBubble`), `data-tail` = the tail's side
//   ("top" | "bottom" | "left" | "right"), and `pointer-events: none`. `aria-live` "polite" is on the say row and the confirm
//   row only (not on the bubble, not on the status or heard rows).
//   It holds no button and takes no focus. It exists only while it has a row to show.
// - The "cursor" bubble has up to four rows, each its own element:
//     `atlas-bubble-say`     Atlas's say text (data-kind "say" | "ask" | "error"), clipped by `clipBubbleText`
//     `atlas-bubble-status`  the live status: the current step ("Pressing Reply…"), else "Thinking…" while the planner works,
//                              else a notice ("Paused: …", "Stopped"); never the idle voice line
//     `atlas-bubble-heard`   what it heard: the user's FINAL transcript in typographic quotes, `data-dim="true"`, for 2 s
//     All text is React text, never markup.
// - The "confirm" bubble has one row `atlas-bubble-confirm`: the confirm summary plus how to answer it, placed at the confirm's `rect`.
// - New events the scene subscribes to (once each): say, step, receipt, confirm. Every scene event may carry `pointer`.
// - Placement: next to the AI cursor (the last cursor / point cue's point, while the cursor is visible), else next to
//   the user's real pointer (`pointer` of the last event that carried one), else anywhere on screen. A bubble is drawn
//   by the one window whose screen holds its anchor point.
// - Lifetime: say and status stay while a task runs (state thinking / acting / confirming); the say fades 4 s after the
//   task ends (state idle), or 4 s after it arrives when no task is running; `ask` stays until the next utterance starts
//   (state listening); a kill (state killed) and the next utterance clear the say.

import { readFileSync } from "fs";
import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, act, within } from "@testing-library/react";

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
  onAtlasSay: vi.fn(),
  onAtlasStep: vi.fn(),
  onAtlasReceipt: vi.fn(),
  onAtlasConfirm: vi.fn(),
  onAtlasHighlight: vi.fn(),
  onAtlasLayout: vi.fn(),
}));
vi.mock("../../lib/atlasIpc", () => m);
const onVoice = vi.hoisted(() => vi.fn());
vi.mock("../../lib/appIpc", () => ({ onVoice }));

import AtlasScene from "./AtlasScene";
import { CURSOR_REST_MS } from "./AtlasCursor";

type Listener = (e: unknown) => void;
type Channel = "answer" | "cursor" | "ink" | "inkClear" | "inkRemove" | "point" | "state" | "transcript" | "say" | "step" | "receipt" | "confirm";
const CHANNELS: Channel[] = ["answer", "cursor", "ink", "inkClear", "inkRemove", "point", "state", "transcript", "say", "step", "receipt", "confirm"];
const listeners = Object.fromEntries(CHANNELS.map((c) => [c, [] as Listener[]])) as Record<Channel, Listener[]>;
const unlisten = vi.fn();
function emit(ch: Channel, e: unknown) {
  act(() => {
    for (const l of [...listeners[ch]]) l(e);
  });
}

type R = { x: number; y: number; w: number; h: number };
const SCREENS = [
  { x: 0, y: 0, w: 1440, h: 900 },
  { x: 1440, y: -100, w: 1920, h: 1080 },
];
const PILL = { x: 700, y: 860, w: 28, h: 28 };
const POINTER = { x: 900, y: 500 };
const LAYOUT = { screens: SCREENS, pill: PILL, pill_screen: 0, pointer: POINTER };

const cursor = (phase: string, x: number, y: number, extra = {}) => ({ type: "cursor", x, y, action_id: "1", label: null, phase, ...LAYOUT, ...extra });
const say = (text: string, kind = "say", extra: Record<string, unknown> = LAYOUT) => ({ type: "say", text, kind, ...extra });
const step = (text: string, action_id = 1) => ({ type: "step", action_id, text, ...LAYOUT });
const receipt = (action_id = 1) => ({ type: "receipt", action_id, epoch: 1, disposition: "delivered_verified", retry_safe: false, reason: null, ms: 12 });
const tr = (text: string, stage = "final", session = 1) => ({ type: "transcript", session, text, stage });
const state = (s: string, reason: string | null = null) => ({ type: "state", state: s, voice: "connected", reason });
const confirm = (id: string, rect: R | null, over: Record<string, unknown> = {}) => ({
  type: "confirm",
  id,
  summary: `Press "Send" (${id})`,
  app: "Mail",
  reason: "lexicon",
  detail: "send",
  expires_at_ms: Date.now() + 30_000,
  rect,
  ...LAYOUT,
  ...over,
});
const closed = (id: string, outcome = "denied") => ({ type: "confirm_closed", id, outcome });

const flush = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
const advance = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));

const bubbles = (root: ParentNode = document) => Array.from(root.querySelectorAll<HTMLElement>('[data-testid="atlas-bubble"]'));
const bubble = (role: "cursor" | "confirm", root: ParentNode = document) => bubbles(root).find((b) => b.getAttribute("data-role") === role) ?? null;
const rectOf = (el: HTMLElement): R => ({
  x: parseFloat(el.style.left),
  y: parseFloat(el.style.top),
  w: Number(el.getAttribute("data-w")),
  h: Number(el.getAttribute("data-h")),
});
const row = (name: string, root: ParentNode = document) => root.querySelector<HTMLElement>(`[data-testid="atlas-bubble-${name}"]`);
const gap = (r: R, p: { x: number; y: number }) => Math.hypot(Math.max(r.x - p.x, 0, p.x - (r.x + r.w)), Math.max(r.y - p.y, 0, p.y - (r.y + r.h)));
const contains = (r: R, p: { x: number; y: number }) => p.x >= r.x && p.x <= r.x + r.w && p.y >= r.y && p.y <= r.y + r.h;
const overlaps = (a: R, b: R) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
const onScreen = (r: R, s: { w: number; h: number }) => r.x >= 0 && r.y >= 0 && r.x + r.w <= s.w + 1e-6 && r.y + r.h <= s.h + 1e-6;

beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  for (const k of CHANNELS) listeners[k] = [];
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
  onVoice.mockResolvedValue(vi.fn());
  m.onAtlasHighlight.mockResolvedValue(unlisten);
  m.onAtlasLayout.mockResolvedValue(unlisten);
  m.atlasSceneHide.mockResolvedValue(undefined);
  m.atlasSceneLayout.mockResolvedValue(null);
  m.atlasGetStatus.mockResolvedValue(null);
});
afterEach(() => {
  vi.useRealTimers();
});

describe("the bubble: gating and subscriptions", () => {
  it("subscribes to say, step, receipt and confirm (once each), and unsubscribes all fourteen channels on unmount with no timer left", async () => {
    const { unmount } = render(<AtlasScene index={0} />);
    await flush();
    for (const ch of ["say", "step", "receipt", "confirm"] as const) expect(listeners[ch], ch).toHaveLength(1);
    for (const ch of CHANNELS) expect(listeners[ch], ch).toHaveLength(1);
    emit("state", state("thinking"));
    emit("say", say("hi"));
    emit("step", step("Pressing Reply"));
    emit("transcript", tr("click reply"));
    emit("confirm", confirm("c1", { x: 10, y: 10, w: 10, h: 10 }));
    unmount();
    // The twelve above, the outline (the target it must not cover) and the layout.
    expect(unlisten).toHaveBeenCalledTimes(14);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("draws no bubble when there is nothing to say, and never asks the backend to hide because of it", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("idle"));
    emit("state", state("listening"));
    emit("transcript", tr("click re", "partial"));
    expect(bubbles()).toEqual([]);
    expect(m.atlasSceneHide).not.toHaveBeenCalled();
    // Control: a say does show, so the absence above is the rule and not a dead bubble.
    emit("say", say("hello"));
    expect(bubbles()).toHaveLength(1);
  });
});

describe("the bubble: say", () => {
  it("shows what Atlas says, as text, next to the cursor", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("rest", 300, 200));
    emit("say", say("Opening Calculator"));
    const b = bubble("cursor")!;
    expect(b).not.toBeNull();
    expect(within(b).getByTestId("atlas-bubble-say")).toHaveTextContent("Opening Calculator");
    expect(row("say")).toHaveAttribute("data-kind", "say");
  });

  it("renders untrusted text as text, never as markup", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("say", say('<img src=x onerror="alert(1)">'));
    expect(row("say")!.querySelector("img")).toBeNull();
    expect(row("say")!.textContent).toBe('<img src=x onerror="alert(1)">');
  });

  it("clips a long say to 140 characters with an ellipsis, and flattens line breaks", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("say", say("word ".repeat(200)));
    const t = row("say")!.textContent!;
    expect([...t].length).toBeLessThanOrEqual(140);
    expect(t.endsWith("…")).toBe(true);
    emit("say", say("one\ntwo\n\nthree"));
    expect(row("say")!.textContent).toBe("one two three");
  });

  it("clips what it heard the same way", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("transcript", tr("x".repeat(400)));
    expect([...row("heard")!.textContent!].length).toBeLessThanOrEqual(142); // 140 plus the two quotes
  });

  it("a newer say replaces the older one", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("say", say("first"));
    emit("say", say("second"));
    expect(screen.getAllByTestId("atlas-bubble-say")).toHaveLength(1);
    expect(row("say")).toHaveTextContent("second");
  });

  it("an error is flagged as such and stays long enough to read, then goes", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("say", say('Didn\'t catch that: "Cold target up."', "error"));
    expect(row("say")).toHaveAttribute("data-kind", "error");
    expect(row("say")).toHaveTextContent("Didn't catch that");
    await advance(3900);
    expect(row("say")).not.toBeNull();
    await advance(6300);
    expect(row("say")).toBeNull();
    expect(bubble("cursor")).toBeNull();
  });
});

describe("the bubble: how long a say lives", () => {
  it("stays while the task runs, then fades 4 s after it ends", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("thinking"));
    emit("say", say("Working on it"));
    await advance(60_000);
    expect(row("say")).not.toBeNull();
    emit("state", state("acting"));
    await advance(60_000);
    expect(row("say")).not.toBeNull();
    emit("state", state("idle"));
    await advance(3900);
    expect(row("say")).not.toBeNull();
    await advance(200);
    expect(row("say")).toBeNull();
  });

  it("a say that arrives when no task is running fades 4 s after it arrives", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("idle"));
    emit("say", say("Done"));
    await advance(3900);
    expect(row("say")).not.toBeNull();
    await advance(200);
    expect(row("say")).toBeNull();
  });

  it("a question (ask) stays until the next utterance starts", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("thinking"));
    emit("say", say("Which Reply?", "ask"));
    emit("state", state("idle"));
    await advance(120_000);
    expect(row("say")).toHaveAttribute("data-kind", "ask");
    emit("state", state("listening"));
    expect(row("say")).toBeNull();
  });

  it.each([
    ["speech starting", "listening"],
    ["a kill (Esc-Esc)", "killed"],
  ])("goes at once with %s", async (_l, s) => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("acting"));
    emit("say", say("Working"));
    expect(row("say")).toHaveTextContent("Working");
    emit("state", state(s));
    expect(row("say")).toBeNull();
  });

  it("does not go with a pause or a partial transcript", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("acting"));
    emit("say", say("Working"));
    emit("state", state("paused"));
    emit("transcript", tr("click", "partial"));
    expect(row("say")).toHaveTextContent("Working");
  });
});

describe("the bubble: live status", () => {
  const statusText = () => row("status")?.textContent ?? null;

  it("shows the current step with an ellipsis, as plain text", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("step", step("Pressing Reply"));
    expect(statusText()).toBe("Pressing Reply…");
    emit("step", step('Pressing <img src=x onerror="alert(1)">', 2));
    expect(row("status")!.querySelector("img")).toBeNull();
    expect(statusText()).toContain('<img src=x onerror="alert(1)">');
  });

  it("clears the step when the same action's receipt arrives, not another's", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("step", step("Pressing Reply", 7));
    emit("receipt", receipt(8));
    expect(statusText()).toBe("Pressing Reply…");
    emit("receipt", receipt(7));
    expect(row("status")).toBeNull();
  });

  it.each(["idle", "paused", "killed"])("clears the step when the state becomes %s", async (s) => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("step", step("Pressing Reply"));
    expect(statusText()).toBe("Pressing Reply…");
    emit("state", state(s));
    expect(statusText() ?? "").not.toContain("Pressing");
  });

  it("drops a step that never gets a receipt after 6 s; a newer step restarts the clock", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("step", step("Pressing Reply", 1));
    await advance(4000);
    emit("step", step("Typing", 2));
    await advance(4000);
    expect(statusText()).toBe("Typing…");
    await advance(2100);
    expect(row("status")).toBeNull();
  });

  it("says Thinking… while the planner works, and the step wins over it", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("thinking"));
    expect(statusText()).toBe("Thinking…");
    emit("step", step("Pressing Reply"));
    expect(statusText()).toBe("Pressing Reply…");
    emit("receipt", receipt(1));
    emit("state", state("acting"));
    expect(row("status")).toBeNull();
  });

  // "Paused" and "Stopped" are no longer a 3 s flash: they stand for as long as the state does, and the
  // stopped notice says how to bring Atlas back.
  it("says why it stopped for as long as it is paused or killed", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("paused"));
    expect(statusText()).toBe("Paused: you're typing or moving.");
    await advance(60_000);
    expect(statusText()).toBe("Paused: you're typing or moving.");
    emit("state", state("killed"));
    expect(statusText()).toBe("Stopped. Ask me something to start again.");
    await advance(60_000);
    expect(statusText()).toBe("Stopped. Ask me something to start again.");
    emit("state", state("idle"));
    expect(row("status")).toBeNull();
  });

  it.each(["idle", "listening", "thinking"])("the paused and stopped notices go with the state %s", async (next) => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("paused"));
    emit("state", state(next));
    expect(statusText() ?? "").not.toContain("Paused");
    emit("state", state("killed"));
    emit("state", state(next));
    expect(statusText() ?? "").not.toContain("Stopped");
  });

  it("a keyboard-blind pause keeps its own notice for as long as it lasts", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("paused", "kill switch unavailable: secure input active"));
    await advance(60_000);
    expect(statusText()).toBe("Paused: password field active.");
  });

  it("says Atlas needs its permission by the name that macOS gives it, for as long as the state is needs_permission", async () => {
    render(<AtlasScene index={0} macos="27.3" />);
    await flush();
    emit("state", state("needs_permission"));
    expect(statusText()).toBe("Atlas needs System & App Protection Override. I'll start as soon as you turn it on.");
    await advance(60_000);
    expect(statusText()).toBe("Atlas needs System & App Protection Override. I'll start as soon as you turn it on.");
    emit("state", state("idle"));
    expect(row("status")).toBeNull();
  });

  it("keeps the standing notice and a say that comes with it side by side (the take-over words)", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("acting"));
    emit("say", say('I stopped because you took over. Say "continue" to carry on.'));
    emit("state", state("paused"));
    await advance(60_000);
    expect(row("say")).toHaveTextContent('I stopped because you took over. Say "continue" to carry on.');
    expect(statusText()).toBe("Paused: you're typing or moving.");
    emit("state", state("idle"));
    await advance(3900);
    expect(row("say")).not.toBeNull();
    await advance(200);
    expect(row("say")).toBeNull();
  });

  it("shows I'm back after a kill and lets it fade", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("killed"));
    emit("state", state("idle"));
    emit("say", say("I'm back."));
    expect(row("say")).toHaveTextContent("I'm back.");
    expect(row("status")).toBeNull();
    await advance(4100);
    expect(row("say")).toBeNull();
  });

  it("a keyboard-blind pause (secure input) says so instead of claiming a takeover", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("paused", "kill switch unavailable: secure input active"));
    expect(statusText()).toBe("Paused: password field active.");
  });
});

describe("the bubble: what it heard", () => {
  it("shows the final in quotes, dim, for about 2 s", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("listening"));
    emit("transcript", tr("Click 7.", "final"));
    expect(row("heard")).toHaveTextContent("\u201cClick 7.\u201d");
    expect(row("heard")).toHaveAttribute("data-dim", "true");
    await advance(1900);
    expect(row("heard")).not.toBeNull();
    await advance(200);
    expect(row("heard")).toBeNull();
    expect(bubble("cursor")).toBeNull();
  });

  it("shows neither partials, nor typed text, nor an empty final", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("transcript", tr("click re", "partial"));
    emit("transcript", tr("typed words", "typed"));
    emit("transcript", tr("   ", "final"));
    emit("transcript", { type: "not_understood", text: "blah", ambiguous: false });
    expect(row("heard")).toBeNull();
    expect(bubbles()).toEqual([]);
    // Control: a final does show, so the absence above is the rule and not a dead bubble.
    emit("transcript", tr("click reply", "final"));
    expect(row("heard")).not.toBeNull();
  });

  it("renders heard words as text", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("transcript", tr("<b>bold</b>", "final"));
    expect(row("heard")!.querySelector("b")).toBeNull();
  });

  // the backend also sends Atlas's own lines ("Atlas: Done", "Atlas: I couldn't confirm it worked") as
  // `final` transcripts with `session: null` (a voice final has a session; a typed command is stage "typed"). They are
  // Atlas talking, not the user speaking: they are not "heard".
  const atlas = (text: string) => ({ type: "transcript", session: null, text, stage: "final" });

  it("does not show Atlas's own session-less final as something it heard", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("transcript", atlas("Atlas: Done"));
    expect(row("heard")).toBeNull();
    expect(bubbles()).toEqual([]);
    // Control: the same stage with a session is the user's voice, and shows.
    emit("transcript", tr("click reply", "final", 7));
    expect(row("heard")).toHaveTextContent("\u201cclick reply\u201d");
  });

  it("keeps the user's words on screen when Atlas's own final follows them", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("transcript", tr("open calculator", "final", 3));
    emit("transcript", atlas("Atlas: Done"));
    expect(row("heard")).toHaveTextContent("\u201copen calculator\u201d");
    expect(row("heard")!.textContent).not.toContain("Atlas");
    await advance(2100);
    expect(row("heard")).toBeNull();
  });

  it("does not stop a say or the status either", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("acting"));
    emit("say", say("Opening Calculator"));
    emit("step", step("Typing"));
    emit("transcript", atlas("Atlas: Done"));
    expect(row("say")).toHaveTextContent("Opening Calculator");
    expect(row("status")).not.toBeNull();
  });

  it("shows beside the say and the status in one bubble", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("acting"));
    emit("say", say("Opening Calculator"));
    emit("step", step("Typing"));
    emit("transcript", tr("open calculator"));
    expect(bubbles()).toHaveLength(1);
    const b = bubble("cursor")!;
    for (const r of ["say", "status", "heard"]) expect(row(r, b), r).not.toBeNull();
  });
});

describe("the bubble: where it is", () => {
  const frame = SCREENS[0];

  it("sits next to the AI cursor, on screen, never over the cursor point, tail set", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("fly", 300, 200, { ms: 100 }));
    emit("say", say("Here"));
    await advance(500);
    const b = bubble("cursor")!;
    const r = rectOf(b);
    expect(onScreen(r, frame)).toBe(true);
    expect(contains(r, { x: 300, y: 200 })).toBe(false);
    expect(gap(r, { x: 300, y: 200 })).toBeGreaterThanOrEqual(12);
    expect(gap(r, { x: 300, y: 200 })).toBeLessThanOrEqual(48);
    expect(["top", "bottom", "left", "right"]).toContain(b.getAttribute("data-tail"));
  });

  it("flips at the screen edge instead of leaving the screen", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("rest", 1430, 885));
    emit("say", say("At the corner"));
    const r = rectOf(bubble("cursor")!);
    expect(onScreen(r, frame)).toBe(true);
    expect(r.x).toBeLessThan(1430);
    expect(r.y).toBeLessThan(885);
  });

  it("follows the cursor to where it lands next", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("rest", 200, 200));
    emit("say", say("Following"));
    emit("cursor", cursor("fly", 1000, 600, { ms: 150 }));
    await advance(600);
    const r = rectOf(bubble("cursor")!);
    expect(gap(r, { x: 1000, y: 600 })).toBeLessThanOrEqual(48);
    expect(gap(r, { x: 200, y: 200 })).toBeGreaterThan(100);
  });

  it("a point cue moves it too", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("say", say("Look here"));
    emit("point", { type: "point", x: 800, y: 300, label: "Send", ...LAYOUT });
    await advance(1500);
    expect(gap(rectOf(bubble("cursor")!), { x: 800, y: 300 })).toBeLessThanOrEqual(48);
  });

  it("before the AI cursor is on screen it appears near the user's real pointer, offset from it", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("say", say("First words"));
    const r = rectOf(bubble("cursor")!);
    expect(onScreen(r, frame)).toBe(true);
    expect(contains(r, POINTER)).toBe(false);
    expect(gap(r, POINTER)).toBeGreaterThanOrEqual(8);
    expect(gap(r, POINTER)).toBeLessThanOrEqual(80);
  });

  // A question that jumps across the screen after 5 s is the bug.
  it("stays where it is once the cursor has faded out", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("rest", 200, 200));
    emit("say", say("Is anyone there?", "ask"));
    expect(gap(rectOf(bubble("cursor")!), { x: 200, y: 200 })).toBeLessThanOrEqual(48);
    await advance(CURSOR_REST_MS + 200);
    expect(screen.getByTestId("atlas-cursor")).toHaveAttribute("data-visible", "false");
    expect(gap(rectOf(bubble("cursor")!), { x: 200, y: 200 })).toBeLessThanOrEqual(48);
  });

  it("with no layout at all (a harness) it still appears, inside the window", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("say", { type: "say", text: "no layout", kind: "say" });
    const r = rectOf(bubble("cursor")!);
    expect(onScreen(r, { w: window.innerWidth, h: window.innerHeight })).toBe(true);
  });

  it("is drawn only by the display holding its anchor, in that display's local points", async () => {
    const a = render(<AtlasScene index={0} />);
    const b = render(<AtlasScene index={1} />);
    await flush();
    emit("cursor", cursor("rest", 1700, 100));
    emit("say", say("On the second display"));
    expect(bubbles(a.container)).toHaveLength(0);
    expect(bubbles(b.container)).toHaveLength(1);
    // Display 1 starts at (1440, -100): the cursor is at (260, 200) in its window.
    const r = rectOf(bubbles(b.container)[0]);
    expect(onScreen(r, { w: 1920, h: 1080 })).toBe(true);
    expect(gap(r, { x: 260, y: 200 })).toBeLessThanOrEqual(48);
    expect(gap(r, { x: 260, y: 200 })).toBeGreaterThanOrEqual(12);
  });

  it("never takes a click, a key or the focus", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    const before = document.activeElement;
    emit("say", say("Hello"));
    const b = bubble("cursor")!;
    expect(b.style.pointerEvents).toBe("none");
    expect(within(b).queryAllByRole("button")).toEqual([]);
    // `aria-live` is no longer on the whole bubble (it read the status line aloud on every
    // step); it moved to the say / confirm rows, see "announces only what Atlas says or asks".
    expect(document.activeElement).toBe(before);
  });

  // A screen reader should hear what Atlas says and the question it asks, not every "Pressing
  // Reply…" / "Thinking…" status flip or the user's own words played back. So `aria-live` sits on the say row and the
  // confirm row only, and no wrapper above the status row or the heard row carries it.
  it("announces only what Atlas says or asks, not the status or what it heard", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("state", state("acting"));
    emit("say", say("Hello"));
    emit("step", step("Pressing Reply"));
    emit("transcript", tr("open calculator"));
    expect(row("say")).toHaveAttribute("aria-live", "polite");
    expect(row("say")!.closest('[aria-live="polite"]')).not.toBeNull();
    expect(row("status")).not.toBeNull();
    expect(row("status")!.closest("[aria-live]")).toBeNull();
    expect(row("heard")).not.toBeNull();
    expect(row("heard")!.closest("[aria-live]")).toBeNull();
    expect(bubble("cursor")).not.toHaveAttribute("aria-live");
  });

  it("announces the confirm question", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", { x: 600, y: 400, w: 120, h: 40 }));
    expect(row("confirm")).toHaveAttribute("aria-live", "polite");
    expect(bubble("confirm")).not.toHaveAttribute("aria-live");
  });
});

describe("the bubble: the confirm question at the target", () => {
  const TARGET: R = { x: 600, y: 400, w: 120, h: 40 };

  it("shows the question next to the target, never over it, on screen", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", TARGET));
    const b = bubble("confirm")!;
    expect(b).not.toBeNull();
    expect(within(b).getByTestId("atlas-bubble-confirm")).toHaveTextContent('Press "Send" (c1)');
    expect(within(b).getByTestId("atlas-bubble-confirm")).toHaveTextContent("Press Return");
    const r = rectOf(b);
    expect(overlaps(r, TARGET)).toBe(false);
    expect(onScreen(r, SCREENS[0])).toBe(true);
    expect(gap(r, { x: TARGET.x + TARGET.w / 2, y: TARGET.y + TARGET.h / 2 })).toBeLessThanOrEqual(TARGET.w / 2 + 80);
  });

  it("says how to answer as the way to talk is now, also when that changes", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", TARGET));
    const voice = (mode: string) => act(() => onVoice.mock.calls.forEach(([cb]) => cb({ mode, shortcut: "ctrl+option+space", listening: false })));
    voice("hold");
    expect(row("confirm")).toHaveTextContent("Hold Control Option Space and say yes or no");
    voice("toggle");
    expect(row("confirm")).toHaveTextContent("Press Return to allow it, or say no.");
    expect(row("confirm")).not.toHaveTextContent(/say yes/i);
  });

  it("a target at the screen edge still gets a bubble on screen and clear of it", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    const edge: R = { x: 1300, y: 840, w: 140, h: 60 };
    emit("confirm", confirm("c1", edge));
    const r = rectOf(bubble("confirm")!);
    expect(onScreen(r, SCREENS[0])).toBe(true);
    expect(overlaps(r, edge)).toBe(false);
  });

  it("is drawn by the display that holds the target", async () => {
    const a = render(<AtlasScene index={0} />);
    const b = render(<AtlasScene index={1} />);
    await flush();
    emit("confirm", confirm("c1", { x: 1700, y: 100, w: 100, h: 30 }));
    expect(bubbles(a.container)).toHaveLength(0);
    expect(bubbles(b.container).filter((x) => x.getAttribute("data-role") === "confirm")).toHaveLength(1);
  });

  it("stays while the request is pending, goes when the backend closes it", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", TARGET));
    await advance(25_000);
    expect(bubble("confirm")).not.toBeNull();
    emit("confirm", closed("other"));
    expect(bubble("confirm")).not.toBeNull();
    emit("confirm", closed("c1", "approved"));
    expect(bubble("confirm")).toBeNull();
  });

  it("goes at its own expiry, and an already expired request is never shown", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", TARGET, { expires_at_ms: Date.now() + 5000 }));
    await advance(4900);
    expect(bubble("confirm")).not.toBeNull();
    await advance(200);
    expect(bubble("confirm")).toBeNull();
    emit("confirm", confirm("c2", TARGET, { expires_at_ms: Date.now() - 1 }));
    expect(bubble("confirm")).toBeNull();
  });

  // the question counts down. `atlas-bubble-countdown` is a child of the confirm bubble, beside (NOT
  // inside) the `atlas-bubble-confirm` row, so the announced question does not change every second. It shows the
  // whole seconds left until the request's `expires_at_ms`, rounded up (`data-seconds`, text "<n>s"), is
  // `aria-hidden`, and goes with the bubble. The keyboard answer (Return yes, Esc no, as the first key) is the backend tap's.
  const countdown = () => within(bubble("confirm")!).queryByTestId("atlas-bubble-countdown");

  it("counts the seconds left down, rounded up, once a second", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", TARGET, { expires_at_ms: Date.now() + 30_000 }));
    expect(countdown()).toHaveAttribute("data-seconds", "30");
    expect(countdown()).toHaveTextContent("30s");
    await advance(1000);
    expect(countdown()).toHaveAttribute("data-seconds", "29");
    expect(countdown()).toHaveTextContent("29s");
    await advance(27_500);
    expect(countdown()).toHaveAttribute("data-seconds", "2");
    await advance(1000);
    expect(countdown()).toHaveAttribute("data-seconds", "1");
    await advance(400);
    expect(countdown()).toHaveAttribute("data-seconds", "1");
    await advance(200);
    expect(bubble("confirm")).toBeNull();
  });

  it("rounds a part of a second up, and starts from what is left of an old request", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", TARGET, { expires_at_ms: Date.now() + 12_300 }));
    expect(countdown()).toHaveAttribute("data-seconds", "13");
  });

  it("is beside the question row, hidden from screen readers, and the row's text is unchanged", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", TARGET, { expires_at_ms: Date.now() + 30_000 }));
    expect(countdown()).toHaveAttribute("aria-hidden", "true");
    expect(row("confirm")!.contains(countdown())).toBe(false);
    expect(row("confirm")).toHaveTextContent('Press "Send" (c1)');
    expect(row("confirm")!.textContent).not.toMatch(/\d+s/);
    await advance(5000);
    expect(row("confirm")!.textContent).not.toMatch(/\d+s/);
  });

  it("has no countdown when there is no request, and drops it with the bubble when the backend closes it", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("say", say("hello"));
    expect(screen.queryByTestId("atlas-bubble-countdown")).toBeNull();
    emit("confirm", confirm("c1", TARGET));
    expect(countdown()).not.toBeNull();
    emit("confirm", closed("c1", "approved"));
    expect(screen.queryByTestId("atlas-bubble-countdown")).toBeNull();
  });

  it("follows the request that is shown: the next one counts from its own expiry", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", TARGET, { expires_at_ms: Date.now() + 30_000 }));
    emit("confirm", confirm("c2", TARGET, { expires_at_ms: Date.now() + 20_000 }));
    await advance(2000);
    emit("confirm", closed("c1", "denied"));
    expect(countdown()).toHaveAttribute("data-seconds", "18");
  });

  it("a request with no known target frame is shown near the cursor instead", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("rest", 300, 200));
    emit("confirm", confirm("c1", null));
    const r = rectOf(bubble("confirm")!);
    expect(onScreen(r, SCREENS[0])).toBe(true);
    expect(gap(r, { x: 300, y: 200 })).toBeLessThanOrEqual(48);
  });

  it("renders the summary as text and never answers by click or key", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", TARGET, { summary: '<img src=x onerror="alert(1)">' }));
    const b = bubble("confirm")!;
    expect(b.querySelector("img")).toBeNull();
    expect(within(b).queryAllByRole("button")).toEqual([]);
    // The question row announces itself, not the whole bubble (nit: aria-live on say/confirm rows only).
    expect(row("confirm")).toHaveAttribute("aria-live");
  });

  it("clips a long summary", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", TARGET, { summary: "Press the button ".repeat(40) }));
    const hint = row("confirm")!.querySelector(".atlas-bubble-hint")!.textContent!;
    expect(hint).toContain("Press Return");
    expect([...row("confirm")!.textContent!.replace(hint, "").trim()].length).toBeLessThanOrEqual(140);
  });

  it("sends the person to the window for a question that it cannot show whole", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("confirm", confirm("c1", TARGET, { summary: `Run in the terminal: ${"echo a; ".repeat(40)}`, in_window: true }));
    const hint = row("confirm")!.querySelector(".atlas-bubble-hint")!.textContent!;
    expect(hint).toBe("Read all of it in the Atlas window, and allow it there.");
    expect(hint).not.toMatch(/Return|say/);
  });

  it("sits beside a say in the cursor bubble, not instead of it", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("say", say("Send this email?", "ask"));
    emit("confirm", confirm("c1", TARGET));
    expect(bubble("cursor")).not.toBeNull();
    expect(bubble("confirm")).not.toBeNull();
  });
});

describe("the bubble keeps the window up", () => {
  it("the window is not hidden while a bubble shows, only once everything is gone", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("rest", 300, 200));
    emit("say", say("Still here?", "ask"));
    await advance(CURSOR_REST_MS + 500);
    expect(screen.getByTestId("atlas-cursor")).toHaveAttribute("data-visible", "false");
    expect(row("say")).not.toBeNull();
    expect(m.atlasSceneHide).not.toHaveBeenCalled();
    emit("state", state("listening"));
    await flush();
    expect(m.atlasSceneHide).toHaveBeenCalledTimes(1);
    expect(m.atlasSceneHide).toHaveBeenCalledWith(0);
  });

  it("a window with a bubble but no cursor hides once the bubble fades", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("say", say("Short"));
    await advance(4500);
    expect(bubble("cursor")).toBeNull();
    expect(m.atlasSceneHide).toHaveBeenCalledTimes(1);
  });
});

describe("the bubble's look (atlas.css)", () => {
  it("clamps its text to 3 lines", () => {
    // jsdom does not load the stylesheet: read the rules. Some rule for a `.atlas-bubble…` class must clamp to 3 lines.
    const css = readFileSync(`${process.cwd()}/src/components/atlas/atlas.css`, "utf8");
    const rules = [...css.matchAll(/([^{}]+)\{([^}]*)\}/g)].map((x) => ({ selector: x[1].trim(), body: x[2] }));
    const clamp = rules.filter((x) => /\.atlas-bubble/.test(x.selector) && /(-webkit-)?line-clamp\s*:\s*3\b/.test(x.body));
    expect(clamp.length).toBeGreaterThan(0);
  });
});

// An answer must not show twice, once as its card and once more in the cursor bubble (the backend
// sends the answer and then says the same words). The words appear once: on the card.
describe("the bubble: an answer is not repeated", () => {
  const answerEv = (text: string) => ({ type: "answer", text, x: null, y: null, w: null, h: null, ...LAYOUT });

  it("a say with the same words as the answer just shown does not fill the bubble", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("rest", 300, 200));
    emit("answer", answerEv("It is 4 pm in Tokyo."));
    emit("say", say("It is 4 pm in Tokyo."));
    expect(screen.getAllByText("It is 4 pm in Tokyo.")).toHaveLength(1);
    expect(screen.queryByTestId("atlas-bubble-say")).toBeNull();
  });

  it("a say with other words is still shown", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("cursor", cursor("rest", 300, 200));
    emit("answer", answerEv("It is 4 pm in Tokyo."));
    emit("say", say("Opening Calendar"));
    expect(screen.getByTestId("atlas-bubble-say")).toHaveTextContent("Opening Calendar");
  });
});
