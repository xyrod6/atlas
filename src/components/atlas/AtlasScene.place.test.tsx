// Where the scene puts things, and when it takes them away again.
import { readFileSync } from "fs";
import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, act } from "@testing-library/react";

const CHANNELS = ["Answer", "Cursor", "Ink", "InkClear", "InkRemove", "Point", "State", "Transcript", "Say", "Step", "Receipt", "Confirm", "Highlight", "Layout"] as const;
type Channel = (typeof CHANNELS)[number];
const m = vi.hoisted(() => ({ atlasSceneHide: vi.fn(), atlasSceneLayout: vi.fn(), atlasGetStatus: vi.fn() }) as Record<string, ReturnType<typeof vi.fn>>);
const listeners = vi.hoisted(() => ({}) as Record<string, ((e: unknown) => void)[]>);
vi.mock("../../lib/atlasIpc", () => {
  for (const c of ["Answer", "Cursor", "Ink", "InkClear", "InkRemove", "Point", "State", "Transcript", "Say", "Step", "Receipt", "Confirm", "Highlight", "Layout"]) {
    m[`onAtlas${c}`] = vi.fn((l: (e: unknown) => void) => {
      (listeners[c] ??= []).push(l);
      return Promise.resolve(() => {});
    });
  }
  return m;
});

import AtlasScene from "./AtlasScene";
import { CURSOR_REST_MS } from "./AtlasCursor";

type R = { x: number; y: number; w: number; h: number };
const SCREENS: R[] = [
  { x: 0, y: 0, w: 1440, h: 900 },
  { x: -1920, y: -180, w: 1920, h: 1080 },
];
/** Usable areas: 38 points of notch and menu bar and an 80 point Dock on the first display, a menu bar on the second. */
const AREAS: R[] = [
  { x: 0, y: 38, w: 1440, h: 782 },
  { x: -1920, y: -156, w: 1920, h: 1056 },
];
const PILL: R = { x: 706, y: 780, w: 28, h: 28 };
const POINTER = { x: 900, y: 500 };
/** The backend's reason while a password field has the keyboard. */
const SECURE = "kill switch unavailable: secure input active";
let shown = 0;
const L = (over: object = {}) => ({ screens: SCREENS, areas: AREAS, pill: PILL, pill_screen: 0, pointer: POINTER, shown: ++shown, ...over });
const emit = (c: Channel, e: unknown) => act(() => [...(listeners[c] ?? [])].forEach((l) => l(e)));
const state = (s: string, over: object = {}) => ({ type: "state", state: s, voice: "connected", reason: null, ...over });
const say = (text: string, kind = "say", over: object = {}) => ({ type: "say", text, kind, ...L(), ...over });
const step = (text: string, action_id = 1) => ({ type: "step", action_id, text, ...L() });
const cursor = (phase: string, x: number, y: number, over: object = {}) => ({ type: "cursor", x, y, action_id: "1", label: null, phase, ...L(), ...over });
const receipt = (disposition = "delivered_verified", reason: string | null = null, action_id = 1) => ({ type: "receipt", action_id, epoch: 1, disposition, retry_safe: false, reason, ms: 1 });
const confirm = (rect: R | null, over: object = {}) => ({ type: "confirm", id: "c1", summary: 'Press "Send"', app: "Mail", reason: "r", detail: null, expires_at_ms: Date.now() + 30_000, rect, ...L(), ...over });
const flush = () => act(async () => void (await Promise.resolve()));
const advance = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));
const bubble = (role = "cursor", root: ParentNode = document) => root.querySelector<HTMLElement>(`[data-testid="atlas-bubble"][data-role="${role}"]`);
const row = (name: string) => document.querySelector<HTMLElement>(`[data-testid="atlas-bubble-${name}"]`);
const rectOf = (el: HTMLElement): R => ({ x: parseFloat(el.style.left), y: parseFloat(el.style.top), w: Number(el.dataset.w), h: Number(el.dataset.h) });
const gap = (r: R, p: { x: number; y: number }) => Math.hypot(Math.max(r.x - p.x, 0, p.x - (r.x + r.w)), Math.max(r.y - p.y, 0, p.y - (r.y + r.h)));
const overlaps = (a: R, b: R) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
const css = readFileSync(`${process.cwd()}/src/components/atlas/atlas.css`, "utf8");

beforeEach(() => {
  vi.useFakeTimers();
  for (const c of CHANNELS) listeners[c] = [];
  m.atlasSceneHide.mockReset().mockResolvedValue(undefined);
  m.atlasSceneLayout.mockReset().mockResolvedValue(null);
  m.atlasGetStatus.mockReset().mockResolvedValue(null);
  shown = 0;
});
afterEach(() => {
  vi.useRealTimers();
});

describe("where the bubble is", () => {
  it("the very first Thinking… is drawn once, by the display with the pointer, next to it", async () => {
    const a = render(<AtlasScene index={0} />);
    const b = render(<AtlasScene index={1} />);
    await flush();
    emit("State", { ...state("thinking"), ...L({ pointer: { x: -900, y: 300 } }) });
    expect(bubble("cursor", a.container)).toBeNull();
    expect(gap(rectOf(bubble("cursor", b.container)!), { x: 1020, y: 480 })).toBeLessThanOrEqual(48);
  });

  it("what it heard is placed by the layout that came with the words", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Say", say("old", "say", { pointer: { x: 100, y: 100 } }));
    await advance(5000);
    emit("Transcript", { type: "transcript", session: 3, text: "open mail", stage: "final", ...L() });
    expect(gap(rectOf(bubble()!), POINTER)).toBeLessThanOrEqual(48);
  });

  it("stays off the menu bar, the notch and the Dock", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    for (const y of [4, 895]) {
      emit("Cursor", cursor("rest", 700, y));
      emit("Say", say("Here"));
      const r = rectOf(bubble()!);
      expect(r.y).toBeGreaterThanOrEqual(38);
      expect(r.y + r.h).toBeLessThanOrEqual(820);
    }
  });

  it("does not jump away when the AI cursor fades out while a question still stands", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Cursor", cursor("rest", 200, 200));
    emit("Say", say("Which one?", "ask"));
    const before = rectOf(bubble()!);
    await advance(CURSOR_REST_MS + 200);
    expect(rectOf(bubble()!)).toEqual(before);
  });

  it("does not follow the person's pointer from event to event while it is up", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("State", { ...state("thinking"), ...L() });
    const before = rectOf(bubble()!);
    emit("Step", { ...step("Scrolling"), pointer: { x: 200, y: 700 } });
    expect(gap(rectOf(bubble()!), POINTER)).toBeLessThanOrEqual(48);
    expect(rectOf(bubble()!).y).toBe(before.y);
  });

  it("does not cover the control it is about to press", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    const target = { x: 500, y: 300, w: 260, h: 60 };
    emit("Step", step("Pressing Reply"));
    emit("Highlight", { type: "highlight", rect: target, action_id: 1, screen: SCREENS[0] });
    emit("Cursor", cursor("fly", 630, 330, { ms: 100 }));
    expect(overlaps(rectOf(bubble()!), target)).toBe(false);
  });

  it("a standing notice sits by the mic, not wherever the pointer was", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("State", { ...state("killed"), ...L() });
    const r = rectOf(bubble()!);
    expect(gap(r, { x: 720, y: 794 })).toBeLessThanOrEqual(60);
    expect(overlaps(r, PILL)).toBe(false);
  });

  it("the confirm question and the cursor's bubble never lie on each other", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Cursor", cursor("rest", 660, 415));
    emit("Say", say("I am about to send it, tell me if that is fine with you"));
    emit("Confirm", confirm({ x: 600, y: 400, w: 120, h: 30 }));
    expect(overlaps(rectOf(bubble()!), rectOf(bubble("confirm")!))).toBe(false);
    expect(overlaps(rectOf(bubble()!), { x: 600, y: 400, w: 120, h: 30 })).toBe(false);
  });

  it("two bubbles do not touch: there is a gap between them", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Confirm", confirm({ x: 760, y: 420, w: 120, h: 34 }));
    for (let y = 421; y < 454; y += 4) {
      emit("Cursor", cursor("rest", 820, y));
      for (let n = 5; n < 140; n += 9) {
        emit("Say", say("w".repeat(n)));
        const c = rectOf(bubble("confirm")!);
        expect(overlaps(rectOf(bubble()!), { x: c.x - 5, y: c.y - 5, w: c.w + 10, h: c.h + 10 }), `y ${y}, ${n} letters`).toBe(false);
      }
    }
  });

  it("does not cover the label at the cursor of a point", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Point", { type: "point", x: 700, y: 400, label: "Export", ...L() });
    emit("Say", say("This is the button that saves the whole project as one file, next to the one you used before"));
    // The label's plate hangs 20 right of and 22 below the cursor's point.
    expect(overlaps(rectOf(bubble()!), { x: 720, y: 422, w: 60, h: 24 })).toBe(false);
  });

  it("the room kept for a confirm question includes its countdown", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Confirm", confirm({ x: 600, y: 400, w: 120, h: 30 }));
    const withCountdown = rectOf(bubble("confirm")!).h;
    emit("Say", say('Press "Send" Say yes or no.'));
    expect(withCountdown).toBeGreaterThan(rectOf(bubble()!).h);
  });

  it("a long confirm question never loses its answer words to the line clamp", () => {
    const rules = [...css.matchAll(/([^{}]+)\{([^}]*)\}/g)].map((x) => ({ selector: x[1].trim(), body: x[2] }));
    const last = rules.filter((r) => /\.atlas-bubble-confirm\b/.test(r.selector) && /line-clamp/.test(r.body)).pop();
    expect(last?.body).toMatch(/-webkit-line-clamp:\s*(none|unset)/);
  });
});

describe("displays that change while something is up", () => {
  it("a rearranged display moves the bubble to the window that now holds its point", async () => {
    const a = render(<AtlasScene index={0} />);
    const b = render(<AtlasScene index={1} />);
    await flush();
    emit("Cursor", cursor("rest", -500, 300));
    emit("Say", say("Which one?", "ask"));
    expect(bubble("cursor", b.container)).not.toBeNull();
    emit("Layout", { type: "layout", ...L({ screens: [SCREENS[0]], areas: [AREAS[0]] }) });
    expect(b.container).toBeEmptyDOMElement();
    const r = rectOf(bubble("cursor", a.container)!);
    expect(r.x).toBeGreaterThanOrEqual(0);
    expect(r.x + r.w).toBeLessThanOrEqual(1440);
  });

  it("a confirm question follows the window its target is in", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    const from = { x: 300, y: 300, w: 100, h: 30 };
    const to = { x: 800, y: 450, w: 100, h: 30 };
    emit("Confirm", confirm(from));
    emit("Layout", { type: "layout", moved: { from, to } });
    const r = rectOf(bubble("confirm")!);
    expect(gap(r, { x: 850, y: 465 })).toBeLessThanOrEqual(100);
    expect(overlaps(r, to)).toBe(false);
  });

  it("a confirm question whose window is gone stays up, by the cursor's place", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    const from = { x: 100, y: 100, w: 100, h: 30 };
    emit("Confirm", confirm(from));
    emit("Layout", { type: "layout", moved: { from, to: null } });
    expect(gap(rectOf(bubble("confirm")!), POINTER)).toBeLessThanOrEqual(60);
  });

  it("an answer card whose window is gone goes to its place by the mic", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Answer", { type: "answer", text: "42", x: 100, y: 100, w: 50, h: 20, ...L() });
    const card = () => document.querySelector<HTMLElement>('[data-testid="atlas-answer"]')!;
    expect(parseFloat(card().style.top)).toBeLessThan(300);
    emit("Layout", { type: "layout", moved: { from: { x: 100, y: 100, w: 50, h: 20 }, to: null } });
    expect(parseFloat(card().style.top)).toBeGreaterThan(600);
  });
});

describe("the window is hidden when, and only when, it is empty", () => {
  it("a window that was shown for an event it does not draw asks to be hidden", async () => {
    render(<AtlasScene index={1} />);
    await flush();
    emit("Answer", { type: "answer", text: "42", x: 100, y: 100, w: 50, h: 20, ...L() });
    expect(m.atlasSceneHide).toHaveBeenCalledWith(1, shown);
  });

  it("names the last show it knows of, so a hide that crosses a newer show is ignored by the backend", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Say", say("Short"));
    const seen = shown;
    await advance(4100);
    expect(m.atlasSceneHide).toHaveBeenCalledTimes(1);
    expect(m.atlasSceneHide).toHaveBeenCalledWith(0, seen);
  });

  it("a running task keeps its window until the outcome has been seen, also with no AI cursor", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("State", { ...state("thinking"), ...L() });
    emit("State", state("acting"));
    emit("Step", step("Scrolling"));
    emit("Receipt", receipt());
    await advance(500);
    expect(m.atlasSceneHide).not.toHaveBeenCalled();
    emit("State", state("idle"));
    expect(row("outcome")).toHaveTextContent("Done");
    expect(m.atlasSceneHide).not.toHaveBeenCalled();
    await advance(3000);
    expect(m.atlasSceneHide).toHaveBeenCalledTimes(1);
  });

  // The first State event of a run can come before the page has loaded: the window is up and the page knows of nothing.
  const missed = (over: object) => {
    m.atlasSceneLayout.mockResolvedValue({ type: "layout", ...L() });
    m.atlasGetStatus.mockResolvedValue({ availability: "running", state: "idle", voice: "connected", reason: null, ...over });
  };

  it("a window that was put up before its page listened is hidden when there is nothing to say", async () => {
    missed({});
    render(<AtlasScene index={0} />);
    await advance(0);
    expect(bubble()).toBeNull();
    expect(m.atlasSceneHide.mock.calls).toEqual([[0, 1]]);
  });

  it("a notice that was sent before the page listened is still given, by the mic", async () => {
    missed({ state: "paused" });
    render(<AtlasScene index={0} />);
    await advance(0);
    expect(row("status")).toHaveTextContent("Paused");
    expect(gap(rectOf(bubble()!), { x: 720, y: 794 })).toBeLessThanOrEqual(60);
    expect(m.atlasSceneHide).not.toHaveBeenCalled();
  });

  it("what the page asked for on loading does not take the place of an event that came meanwhile", async () => {
    let answer: (v: unknown) => void = () => {};
    missed({});
    m.atlasGetStatus.mockReturnValue(new Promise((r) => (answer = r)));
    render(<AtlasScene index={0} />);
    await advance(0);
    emit("State", { ...state("thinking"), ...L() });
    await act(async () => answer({ availability: "running", state: "paused", voice: "connected", reason: null }));
    expect(row("status")).toHaveTextContent("Thinking");
    expect(m.atlasSceneHide).not.toHaveBeenCalled();
  });

  it("a stopped Atlas leaves nothing behind for the next start", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Cursor", cursor("rest", 300, 300));
    emit("State", { ...state("thinking"), ...L() });
    emit("Confirm", confirm(null));
    emit("Layout", { type: "layout", reset: true });
    await flush();
    expect(bubble()).toBeNull();
    expect(bubble("confirm")).toBeNull();
    expect(document.querySelector('[data-testid="atlas-cursor"]')!.getAttribute("data-visible")).toBe("false");
  });
});

describe("what the bubble says", () => {
  it("names an action once: no chip at the cursor beside the bubble's own step", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Step", step("Pressing Reply"));
    emit("Cursor", cursor("fly", 300, 200, { label: "Reply" }));
    expect(row("status")).toHaveTextContent("Pressing Reply");
    expect(document.querySelector('[data-testid="atlas-cursor-chip"]')).toBeNull();
  });

  it("keeps what it heard in view while it thinks about it, until it acts or answers", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Transcript", { type: "transcript", session: 3, text: "open mail", stage: "final", ...L() });
    emit("State", { ...state("thinking"), ...L() });
    await advance(6000);
    expect(row("heard")).toHaveTextContent("open mail");
    emit("Step", step("Opening Mail"));
    expect(row("heard")).toBeNull();
  });

  it.each([
    ["delivered_verified", null, "ok", /^Done/],
    ["delivered_unverified", null, "unsure", /check/],
    ["not_delivered", "snapshot_failed", "fail", /couldn't/],
  ])("an action that ends with no words of its own says how it ended (%s)", async (disposition, reason, outcome, words) => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("State", state("acting"));
    emit("Step", step("Pressing Reply"));
    emit("Receipt", receipt(disposition as string, reason as string | null));
    emit("State", state("idle"));
    expect(row("outcome")!.dataset.outcome).toBe(outcome);
    expect(row("outcome")!.textContent).toMatch(words as RegExp);
    await advance(6000);
    expect(bubble()).toBeNull();
  });

  it("an end that could not be checked does not look like one that was", async () => {
    const glyphs: string[] = [];
    for (const disposition of ["delivered_verified", "delivered_unverified"]) {
      const { unmount } = render(<AtlasScene index={0} />);
      await flush();
      emit("State", state("acting"));
      emit("Step", step("Pressing Reply"));
      emit("Receipt", receipt(disposition, null));
      emit("State", state("idle"));
      glyphs.push(bubble()!.querySelector<SVGElement>(".atlas-bubble-line:has([data-outcome]) svg[data-glyph]")!.dataset.glyph!);
      unmount();
    }
    expect(glyphs[0]).toBe("check");
    expect(glyphs[1]).not.toBe("check");
  });

  it("a task that is stopped says so; one that said its own ending is not talked over", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("State", { ...state("thinking"), ...L() });
    emit("State", state("idle"));
    expect(row("outcome")).toHaveTextContent("Stopped");
    emit("State", { ...state("thinking"), ...L() });
    expect(row("outcome")).toBeNull();
    emit("Say", say("Opened Mail"));
    emit("State", state("idle"));
    expect(row("outcome")).toBeNull();
  });

  it("a task that is stopped between two of its steps is not called done", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("State", { ...state("thinking"), ...L() });
    emit("Step", step("Pressing Reply"));
    emit("State", state("acting"));
    emit("Receipt", receipt());
    // The next turn: the task has acted, so the state stays `acting`.
    emit("State", state("acting"));
    emit("State", state("idle"));
    expect(row("outcome")).toHaveTextContent("Stopped.");
    expect(row("outcome")!.dataset.outcome).toBe("stopped");
  });

  // `voice` says whether Atlas could hear the person, not that the microphone is open: no notice claims to hear.
  it.each([
    ["killed", null, "Stopped. Ask me something to start again."],
    ["paused", null, "Paused: you're typing or moving."],
    ["paused", SECURE, "Paused: password field active."],
  ])("a standing notice stays and claims nothing about hearing (%s, %s)", async (st, reason, words) => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("State", { ...state(st, { voice: "connected", reason }), ...L() });
    expect(row("status")!.textContent).toBe(words);
    await advance(30_000);
    expect(row("status")!.textContent).toBe(words);
  });

  it("a denied confirmation is acknowledged", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("Confirm", confirm(null));
    emit("Confirm", { type: "confirm_closed", id: "c1", outcome: "denied" });
    expect(row("outcome")).toHaveTextContent("didn't do it");
  });

  it("says how to stop once a task takes a moment, and not when nothing runs", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    emit("State", { ...state("thinking"), ...L() });
    expect(row("stop")).toBeNull();
    await advance(1600);
    expect(row("stop")).toHaveTextContent("Press Esc twice to stop");
    emit("State", state("idle"));
    expect(row("stop")).toBeNull();
  });

  it("marks every kind of row with a shape, not only a colour", async () => {
    render(<AtlasScene index={0} />);
    await flush();
    const glyphs = new Set<string>();
    const glyph = () => glyphs.add(bubble()!.querySelector<SVGElement>("svg[data-glyph]")!.dataset.glyph!);
    emit("Say", say("Which one?", "ask"));
    glyph();
    emit("Say", say("It failed", "error"));
    glyph();
    emit("State", state("listening"));
    emit("State", { ...state("thinking"), ...L() });
    glyph();
    emit("State", { ...state("killed"), ...L() });
    glyph();
    emit("State", { ...state("paused"), ...L() });
    glyph();
    expect(glyphs.size).toBe(5);
  });
});
