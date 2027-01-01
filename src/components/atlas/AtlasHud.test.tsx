// the floating HUD (default export of ./AtlasHud), rendered by the second,
// always-on-top Tauri window. It is a tiny draggable MIC DOT now: Atlas talks through a speech bubble at its own AI cursor
// (AtlasScene.bubble.test.tsx), so the HUD no longer renders a transcript strip, a confirm sheet, a say, a status or a
// step line, and has no text and no tooltip of its own.
//
// Contract under test:
// - Visible while Atlas runs (status availability running) and while the person has switched it off (stopped):
//   `.atlas-pill[data-hud-grip]` holds the `atlas-hud-mic` dot, or "Off", and the switch; it is the element whose rect is reported and that is dragged. The dot's state is data on
//   `atlas-hud-mic`: `data-activity` is
//     listening    the microphone is open, waiting for speech (calm pulse)
//     hearing      state `listening` = speech started (stronger pulse, cyan)
//     thinking     state `thinking` (pulses)
//     acting       state `acting`
//     ready        the microphone is closed (`voice: connected` only says that the keys would open it)
//     blocked      no Accessibility permission
//     error        a say of kind `error` arrived (red); goes with the next utterance (state listening) or after 10 s
//   `aria-label` says it for screen readers ("Listening…", "Hearing you", "Ready", ...). Nothing
//   else in the HUD has text or a `title`.
// - Window mode (atlasHudSetMode): `hidden` while Atlas cannot run, `passive` while it runs or is off, never `interactive`.
//   It is sent only when it changes and `hidden` is sent on unmount if the mode was not hidden.
// - Movable (the existing machinery): the dot is measured and reported with atlasHudPill, a plain left press drags,
//   a double click resets, no browser chrome.
// - window.confirm / alert / prompt are never used.

import { readFileSync } from "fs";
import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, fireEvent, act } from "@testing-library/react";

const m = vi.hoisted(() => ({
  atlasGetStatus: vi.fn(),
  atlasSetEnabled: vi.fn(),
  atlasConfirmRespond: vi.fn(),
  atlasStop: vi.fn(),
  atlasReset: vi.fn(),
  atlasHudSetMode: vi.fn(),
  atlasHudPill: vi.fn(),
  atlasHudDrag: vi.fn(),
  atlasHudReset: vi.fn(),
  atlasHighlightHide: vi.fn(),
  onAtlasState: vi.fn(),
  onAtlasTranscript: vi.fn(),
  onAtlasReceipt: vi.fn(),
  onAtlasConfirm: vi.fn(),
  onAtlasStep: vi.fn(),
  onAtlasSay: vi.fn(),
  onAtlasHighlight: vi.fn(),
  onAtlasLayout: vi.fn(),
}));
vi.mock("../../lib/atlasIpc", () => m);
const onVoice = vi.hoisted(() => vi.fn());
vi.mock("../../lib/appIpc", () => ({ onVoice }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn().mockResolvedValue(null) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn().mockResolvedValue(() => {}) }));

import AtlasHud from "./AtlasHud";

type Listener = (e: unknown) => void;
type Channel = "state" | "transcript" | "receipt" | "confirm" | "step" | "say" | "voice" | "layout";
const listeners: Record<Channel, Listener[]> = { state: [], transcript: [], receipt: [], confirm: [], step: [], say: [], voice: [], layout: [] };
const unlisten = vi.fn();

function emit(ch: Channel, e: unknown) {
  act(() => {
    for (const l of [...listeners[ch]]) l(e);
  });
}
const state = (s: string, voice = "connected") => ({ type: "state", state: s, voice, reason: null });
const step = (text: string, action_id = 1) => ({ type: "step", action_id, text });
const receipt = (action_id = 1, disposition = "delivered_verified") => ({
  type: "receipt",
  action_id,
  epoch: 1,
  disposition,
  retry_safe: false,
  reason: null,
  ms: 12,
});
const tr = (text: string, stage = "final", session = 1) => ({ type: "transcript", session, text, stage });
const confirm = (id: string) => ({
  type: "confirm",
  id,
  summary: `Press "Send" (${id})`,
  app: "Mail",
  reason: "lexicon",
  detail: "send",
  expires_at_ms: Date.now() + 30_000,
});
const sayEv = (kind: string, text = "Which Reply?") => ({ type: "say", text, kind });

const flush = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
/** The microphone opens or closes (`atlas://voice-model`). */
const mic = (listening: boolean) => emit("voice", { listening });
const advance = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));
const modes = () => m.atlasHudSetMode.mock.calls.map((c) => c[0]);

let confirmSpy: { mock: unknown };

// jsdom has no ResizeObserver: a recording stand-in, fired by hand with `fireResize`.
interface FakeObserver {
  cb: ResizeObserverCallback;
  observed: Element[];
  disconnected: boolean;
}
let observers: FakeObserver[] = [];
class FakeResizeObserver {
  private o: FakeObserver;
  constructor(cb: ResizeObserverCallback) {
    this.o = { cb, observed: [], disconnected: false };
    observers.push(this.o);
  }
  observe(el: Element) {
    this.o.observed.push(el);
  }
  unobserve(el: Element) {
    this.o.observed = this.o.observed.filter((e) => e !== el);
  }
  disconnect() {
    this.o.disconnected = true;
    this.o.observed = [];
  }
}
const fireResize = () =>
  act(() => {
    for (const o of observers) if (!o.disconnected && o.observed.length > 0) o.cb([], o as unknown as ResizeObserver);
  });

beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  observers = [];
  vi.stubGlobal("ResizeObserver", FakeResizeObserver);
  for (const k of Object.keys(listeners) as Channel[]) listeners[k] = [];
  const sub = (ch: Channel) => (l: Listener) => {
    listeners[ch].push(l);
    return Promise.resolve(unlisten);
  };
  m.onAtlasState.mockImplementation(sub("state"));
  m.onAtlasTranscript.mockImplementation(sub("transcript"));
  m.onAtlasReceipt.mockImplementation(sub("receipt"));
  m.onAtlasConfirm.mockImplementation(sub("confirm"));
  m.onAtlasStep.mockImplementation(sub("step"));
  m.onAtlasSay.mockImplementation(sub("say"));
  m.onAtlasLayout.mockImplementation(sub("layout"));
  onVoice.mockImplementation(sub("voice"));
  m.atlasConfirmRespond.mockResolvedValue(true);
  m.atlasGetStatus.mockResolvedValue(runningStatus());
  m.atlasHudSetMode.mockResolvedValue(undefined);
  confirmSpy = vi.spyOn(window, "confirm").mockReturnValue(true);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function runningStatus(over: Record<string, unknown> = {}) {
  return { availability: "running", state: "idle", voice: "connected", reason: null, ...over };
}

const hud = () => screen.getByTestId("atlas-hud");
const dot = () => screen.getByTestId("atlas-hud-mic");
const label = () => dot().getAttribute("aria-label");

describe("AtlasHud: gating and lifecycle", () => {
  // The HUD only needs the state (the dot) and the say events (the red error dot); step, receipt,
  // transcript and confirm went to the speech bubble in the scene windows.
  it("subscribes to state and say, and unsubscribes on unmount", async () => {
    const { unmount } = render(<AtlasHud />);
    await flush();
    for (const ch of ["state", "say"] as const) expect(listeners[ch].length, ch).toBeGreaterThanOrEqual(1);
    const subscribed = unlisten.mock.calls.length;
    unmount();
    expect(unlisten.mock.calls.length).toBeGreaterThan(subscribed);
  });

  it("shows the dot passive as soon as the status says Atlas runs", async () => {
    render(<AtlasHud />);
    await flush();
    expect(hud()).toHaveAttribute("data-mode", "passive");
    expect(modes()).toEqual(["passive"]);
    emit("state", state("idle"));
    expect(modes()).toEqual(["passive"]);
  });

  it("stays hidden and sends no mode while Atlas cannot run", async () => {
    m.atlasGetStatus.mockResolvedValue(runningStatus({ availability: "needs_permission" }));
    render(<AtlasHud />);
    await flush();
    expect(hud()).toHaveAttribute("data-mode", "hidden");
    expect(screen.queryByTestId("atlas-hud-mic")).not.toBeInTheDocument();
    expect(m.atlasHudSetMode).not.toHaveBeenCalled();
  });
});

// WebKit may leave a container without a role out of the accessibility tree, so the pill (the dot's draggable grip) is
// a labelled group. The dot inside keeps its own role and live label.
describe("AtlasHud: the pill", () => {
  it("is a group with the label 'Atlas mic', and holds the dot", async () => {
    render(<AtlasHud />);
    await flush();
    const pill = dot().closest(".atlas-pill") as HTMLElement;
    expect(pill).not.toBeNull();
    expect(pill.tagName).toBe("DIV");
    expect(pill.getAttribute("role")).toBe("group");
    expect(pill.getAttribute("aria-label")).toBe("Atlas mic");
  });

  it("the dot keeps its own role and its state label", async () => {
    render(<AtlasHud />);
    await flush();
    expect(dot().getAttribute("role")).toBe("img");
    expect((dot().getAttribute("aria-label") ?? "").length).toBeGreaterThan(0);
    expect(dot().getAttribute("aria-label")).not.toBe("Atlas mic");
  });
});

describe("AtlasHud: the mic dot and its states", () => {
  it("is a calm pulsing dot while the microphone is open, and only then", async () => {
    render(<AtlasHud />);
    await flush();
    expect(dot()).toHaveAttribute("data-activity", "ready");
    mic(true);
    expect(dot()).toHaveAttribute("data-activity", "listening");
    expect(label()).toBe("Listening…");
    const first = dot().getAttribute("data-pulse");
    await advance(1000);
    expect(dot().getAttribute("data-pulse")).not.toBe(first);
    mic(false);
    expect(dot()).toHaveAttribute("data-activity", "ready");
  });

  it.each(["connected", "absent"])("is a still dot, labelled Ready, while the microphone is closed (voice %s)", async (voice) => {
    m.atlasGetStatus.mockResolvedValue(runningStatus({ voice }));
    render(<AtlasHud />);
    await flush();
    emit("state", state("idle", voice));
    expect(dot()).toHaveAttribute("data-activity", "ready");
    expect(label()).toBe("Ready");
    await advance(1000);
    expect(dot()).toHaveAttribute("data-pulse", "low");
  });

  it("is hearing (stronger) while the state is listening, then goes back", async () => {
    render(<AtlasHud />);
    await flush();
    emit("state", state("listening"));
    expect(dot()).toHaveAttribute("data-activity", "hearing");
    expect(label()).toBe("Hearing you");
    emit("state", state("idle"));
    expect(dot()).toHaveAttribute("data-activity", "ready");
  });

  it("pulses while the planner thinks, and goes back to ready when the task ends", async () => {
    render(<AtlasHud />);
    await flush();
    emit("state", state("thinking"));
    expect(dot()).toHaveAttribute("data-activity", "thinking");
    const first = dot().getAttribute("data-pulse");
    await advance(1000);
    expect(dot().getAttribute("data-pulse")).not.toBe(first);
    emit("state", state("idle"));
    expect(dot()).toHaveAttribute("data-activity", "ready");
  });

  it("is acting while Atlas acts", async () => {
    render(<AtlasHud />);
    await flush();
    emit("state", state("acting"));
    expect(dot()).toHaveAttribute("data-activity", "acting");
    emit("state", state("idle"));
    expect(dot()).toHaveAttribute("data-activity", "ready");
  });

  it("turns red (error) when Atlas reports a failure, for 10 s or until the next utterance", async () => {
    render(<AtlasHud />);
    await flush();
    emit("say", sayEv("error", 'Didn\'t catch that: "Cold target up."'));
    expect(dot()).toHaveAttribute("data-activity", "error");
    await advance(9900);
    expect(dot()).toHaveAttribute("data-activity", "error");
    await advance(200);
    expect(dot()).toHaveAttribute("data-activity", "ready");
    emit("say", sayEv("error"));
    expect(dot()).toHaveAttribute("data-activity", "error");
    emit("state", state("listening"));
    expect(dot()).toHaveAttribute("data-activity", "hearing");
  });

  it("an ordinary say or a question does not change the dot", async () => {
    render(<AtlasHud />);
    await flush();
    emit("say", sayEv("say", "It is 4"));
    emit("say", sayEv("ask"));
    expect(dot()).toHaveAttribute("data-activity", "ready");
  });

  // a killed Atlas is not "Listening…": the dot is `stopped`, its label says how to bring it back, and it
  // goes back to ready with the next state that is not killed (the backend re-arms on the next command).
  it.each([
    ["connected", "connected"],
    ["absent", "absent"],
  ])("is stopped, not listening, while the state is killed (voice %s)", async (_n, voice) => {
    m.atlasGetStatus.mockResolvedValue(runningStatus({ voice }));
    render(<AtlasHud />);
    await flush();
    emit("state", state("killed", voice));
    expect(dot()).toHaveAttribute("data-activity", "stopped");
    expect(label()).toBe("Stopped. Ask me something to start again.");
    expect(dot()).toHaveAttribute("data-pulse", "low");
    await advance(5000);
    expect(dot()).toHaveAttribute("data-activity", "stopped");
    expect(dot()).toHaveAttribute("data-pulse", "low");
    emit("state", state("idle", voice));
    expect(dot()).not.toHaveAttribute("data-activity", "stopped");
    expect(label()).not.toContain("Stopped");
    expect(dot()).toHaveAttribute("data-activity", "ready");
  });

  it("says it needs its permission by the name that macOS gives it, not Listening…, while the state is needs_permission", async () => {
    render(<AtlasHud macos="27.3" />);
    await flush();
    emit("state", state("needs_permission"));
    expect(label()).toBe("Atlas needs System & App Protection Override. I'll start as soon as you turn it on.");
    expect(dot()).toHaveAttribute("data-activity", "blocked");
    emit("state", state("idle"));
    expect(label()).toBe("Ready");
    expect(dot()).toHaveAttribute("data-activity", "ready");
  });

  it("names the target app in the label, and drops it when none is reported", async () => {
    m.atlasGetStatus.mockResolvedValue(runningStatus({ target_app: "Calculator" }));
    render(<AtlasHud />);
    await flush();
    mic(true);
    expect(label()).toBe("Listening… \u2192 Calculator");
    emit("state", { ...state("idle"), target_app: "Notes" });
    expect(label()).toBe("Listening… \u2192 Notes");
    emit("state", { ...state("idle"), target_app: null });
    expect(label()).toBe("Listening…");
  });
});

describe("AtlasHud: nothing but the dot (the words moved to the speech bubble)", () => {
  const GONE = [
    "atlas-transcript",
    "atlas-transcript-text",
    "atlas-not-understood",
    "atlas-receipt",
    "atlas-confirm",
    "atlas-confirm-summary",
    "atlas-confirm-hint",
    "atlas-hud-say",
    "atlas-hud-status",
    "atlas-hud-step",
    "atlas-hud-hearing",
    "atlas-hud-voice",
  ];

  it("renders no transcript strip, confirm sheet, say, status or step, whatever happens", async () => {
    render(<AtlasHud />);
    await flush();
    emit("state", state("listening"));
    emit("transcript", tr("click Reply"));
    emit("state", state("thinking"));
    emit("say", sayEv("say", "Opening Calculator"));
    emit("say", sayEv("ask"));
    emit("step", step("Pressing Reply"));
    emit("receipt", receipt(1));
    emit("confirm", confirm("c1"));
    emit("state", state("paused"));
    emit("state", state("killed"));
    for (const id of GONE) expect(screen.queryByTestId(id), id).not.toBeInTheDocument();
    expect(hud().textContent).toBe("");
  });

  it("has no tooltip anywhere", async () => {
    render(<AtlasHud />);
    await flush();
    expect(hud().querySelector("[title]")).toBeNull();
  });

  it("the grip holds the dot and the switch and nothing else: its rect is what is reported and dragged", async () => {
    render(<AtlasHud />);
    await flush();
    const grip = document.querySelector(".atlas-pill") as HTMLElement;
    expect(grip).toHaveAttribute("data-hud-grip");
    const inside = Array.from(grip.querySelectorAll("*"));
    const button = screen.getByRole("button", { name: "Turn Atlas off" });
    expect(inside.every((el) => dot().contains(el) || button.contains(el))).toBe(true);
    expect(grip === dot() || grip.contains(dot())).toBe(true);
    expect(grip.textContent).toBe("");
  });

  it("never asks for an interactive window, whatever happens (a confirmation is answered by voice)", async () => {
    render(<AtlasHud />);
    await flush();
    emit("confirm", confirm("c1"));
    emit("transcript", tr("click Send"));
    emit("confirm", { type: "confirm_closed", id: "c1", outcome: "denied" });
    emit("state", state("confirming"));
    expect(modes()).toEqual(["passive"]);
    expect(hud()).toHaveAttribute("data-mode", "passive");
  });

  it("takes no focus and never uses window.confirm", async () => {
    render(<AtlasHud />);
    await flush();
    const before = document.activeElement;
    emit("confirm", confirm("c1"));
    fireEvent.keyDown(window, { key: "Enter" });
    fireEvent.keyDown(window, { key: "Escape" });
    expect(document.activeElement).toBe(before);
    expect(m.atlasConfirmRespond).not.toHaveBeenCalled();
    expect(confirmSpy.mock).toMatchObject({ calls: [] });
  });
});

// The movable dot (the "pill" is the dot). Contract:
// - The page measures `.atlas-pill` (getBoundingClientRect: CSS px = points in the panel, so box coordinates) and
//   reports it with atlasHudPill(x, y, w, h): when the dot first shows, and on every resize (ResizeObserver on it).
//   A hidden dot and a dot with no size report nothing.
// - The whole dot is a grip (`data-hud-grip`): a plain left mousedown on it (or on anything inside it) calls
//   atlasHudDrag(); a right or middle button, any modifier, a press outside the dot, a hidden dot and the second
//   press of a double click do not. Dragging never changes the window mode.
// - A double click on the dot calls atlasHudReset() (back to bottom centre).
describe("AtlasHud: the movable dot", () => {
  const PILL = { x: 100, y: 200, w: 28, h: 28 };
  let pillRect = { x: 0, y: 0, w: 0, h: 0 };
  const setPill = (p: typeof PILL) => {
    pillRect = { ...p };
  };
  const domRect = (p: { x: number; y: number; w: number; h: number }) =>
    ({ x: p.x, y: p.y, left: p.x, top: p.y, width: p.w, height: p.h, right: p.x + p.w, bottom: p.y + p.h, toJSON: () => ({}) }) as DOMRect;
  const pills = () => m.atlasHudPill.mock.calls;
  const pillEl = () => document.querySelector(".atlas-pill") as HTMLElement;
  const left = { button: 0 };

  beforeEach(() => {
    pillRect = { x: 0, y: 0, w: 0, h: 0 };
    vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
      return domRect(this.classList.contains("atlas-pill") ? pillRect : { x: 0, y: 0, w: 0, h: 0 });
    });
    m.atlasHudPill.mockResolvedValue(undefined);
    m.atlasHudDrag.mockResolvedValue(undefined);
    m.atlasHudReset.mockResolvedValue(undefined);
  });

  describe("reporting the dot rect", () => {
    it("reports the measured rect once the dot shows", async () => {
      setPill(PILL);
      render(<AtlasHud />);
      await flush();
      expect(pills().length).toBeGreaterThanOrEqual(1);
      expect(pills().at(-1)).toEqual([100, 200, 28, 28]);
      for (const c of pills()) expect(c, "never a different or a zero rect").toEqual([100, 200, 28, 28]);
    });

    it("observes the dot and reports again when it resizes (hearing makes it bigger)", async () => {
      setPill(PILL);
      render(<AtlasHud />);
      await flush();
      expect(observers.some((o) => o.observed.some((el) => el.classList.contains("atlas-pill")))).toBe(true);
      setPill({ x: 96, y: 196, w: 36, h: 36 });
      fireResize();
      expect(pills().at(-1)).toEqual([96, 196, 36, 36]);
      setPill({ x: 100, y: 200, w: 28, h: 28 });
      fireResize();
      expect(pills().at(-1)).toEqual([100, 200, 28, 28]);
    });

    it("reports when the dot appears after Atlas starts running (a mode change from hidden)", async () => {
      m.atlasGetStatus.mockResolvedValue(runningStatus({ availability: "needs_permission" }));
      setPill(PILL);
      render(<AtlasHud />);
      await flush();
      expect(pills()).toEqual([]);
      emit("state", state("idle"));
      await flush();
      expect(pills().at(-1)).toEqual([100, 200, 28, 28]);
    });

    it("reports nothing for a hidden dot, even when it resizes", async () => {
      m.atlasGetStatus.mockResolvedValue(runningStatus({ availability: "needs_permission" }));
      setPill(PILL);
      render(<AtlasHud />);
      await flush();
      await advance(1000);
      fireResize();
      expect(pills()).toEqual([]);
    });

    it("reports nothing for a dot that has no size (the backend would refuse it)", async () => {
      setPill({ x: 0, y: 0, w: 0, h: 0 });
      render(<AtlasHud />);
      await flush();
      fireResize();
      expect(pills()).toEqual([]);
      setPill({ x: 10, y: 10, w: 28, h: 0 });
      fireResize();
      expect(pills()).toEqual([]);
    });

    it("stops observing when it unmounts", async () => {
      setPill(PILL);
      const { unmount } = render(<AtlasHud />);
      await flush();
      const seen = pills().length;
      unmount();
      for (const o of observers) expect(o.disconnected || o.observed.length === 0).toBe(true);
      setPill({ x: 1, y: 2, w: 3, h: 4 });
      fireResize();
      expect(pills().length).toBe(seen);
    });
  });

  describe("dragging", () => {
    it("makes the whole dot a grip", async () => {
      render(<AtlasHud />);
      await flush();
      expect(pillEl()).toHaveAttribute("data-hud-grip");
    });

    it("a plain left mousedown on the dot starts the window drag", async () => {
      render(<AtlasHud />);
      await flush();
      fireEvent.mouseDown(pillEl(), left);
      expect(m.atlasHudDrag).toHaveBeenCalledTimes(1);
      expect(m.atlasHudReset).not.toHaveBeenCalled();
    });

    // There is no voice line inside the grip any more; the dot is all there is.
    it("so does a press on the mic dot itself", async () => {
      render(<AtlasHud />);
      await flush();
      fireEvent.mouseDown(screen.getByTestId("atlas-hud-mic"), left);
      expect(m.atlasHudDrag).toHaveBeenCalledTimes(1);
    });

    it.each([
      ["a right-button press", { button: 2 }],
      ["a middle-button press", { button: 1 }],
      ["ctrl+click (a right click on a Mac)", { button: 0, ctrlKey: true }],
      ["cmd+click", { button: 0, metaKey: true }],
      ["alt+click", { button: 0, altKey: true }],
      ["shift+click", { button: 0, shiftKey: true }],
    ])("%s does not start a drag", async (_name, init) => {
      render(<AtlasHud />);
      await flush();
      fireEvent.mouseDown(pillEl(), init);
      fireEvent.mouseDown(screen.getByTestId("atlas-hud-mic"), init);
      expect(m.atlasHudDrag).not.toHaveBeenCalled();
    });

    it("a right click (contextmenu) and a plain click or release do not drag either", async () => {
      render(<AtlasHud />);
      await flush();
      fireEvent.contextMenu(pillEl());
      fireEvent.click(pillEl());
      fireEvent.mouseUp(pillEl(), left);
      fireEvent.mouseMove(pillEl(), left);
      expect(m.atlasHudDrag).not.toHaveBeenCalled();
    });

    it("a press in the empty part of the box, outside the dot, does not drag", async () => {
      render(<AtlasHud />);
      await flush();
      fireEvent.mouseDown(hud(), left);
      expect(m.atlasHudDrag).not.toHaveBeenCalled();
    });

    it("the second press of a double click does not start a drag (it would swallow the double click)", async () => {
      render(<AtlasHud />);
      await flush();
      fireEvent.mouseDown(pillEl(), { button: 0, detail: 2 });
      expect(m.atlasHudDrag).not.toHaveBeenCalled();
    });

    it("a hidden dot cannot be dragged", async () => {
      m.atlasGetStatus.mockResolvedValue(runningStatus({ availability: "needs_permission" }));
      render(<AtlasHud />);
      await flush();
      fireEvent.mouseDown(pillEl(), left);
      expect(m.atlasHudDrag).not.toHaveBeenCalled();
    });

    it("never changes the window mode or takes focus", async () => {
      render(<AtlasHud />);
      await flush();
      const before = document.activeElement;
      fireEvent.mouseDown(pillEl(), left);
      await flush();
      expect(modes()).toEqual(["passive"]);
      expect(hud()).toHaveAttribute("data-mode", "passive");
      expect(document.activeElement).toBe(before);
    });
  });

  // The HUD is a bare WKWebView, so a right click opens WebKit's own
  // menu ("Reload", "Inspect Element") and a drag across the text selects it.
  describe("no browser chrome on the dot", () => {
    it("a right click (contextmenu) on the dot is default-prevented", async () => {
      render(<AtlasHud />);
      await flush();
      // fireEvent returns false when a handler called preventDefault.
      expect(fireEvent.contextMenu(pillEl())).toBe(false);
    });

    it("also on the mic dot inside it", async () => {
      render(<AtlasHud />);
      await flush();
      expect(fireEvent.contextMenu(screen.getByTestId("atlas-hud-mic"))).toBe(false);
    });

    it("the menu is suppressed without starting a drag or a reset", async () => {
      render(<AtlasHud />);
      await flush();
      fireEvent.contextMenu(pillEl());
      expect(m.atlasHudDrag).not.toHaveBeenCalled();
      expect(m.atlasHudReset).not.toHaveBeenCalled();
    });

    it("the dot cannot be selected (user-select: none on .atlas-pill in atlas.css)", () => {
      // jsdom does not load the stylesheet, so read the rule itself: some rule for `.atlas-pill` (the plain class,
      // or with the grip attribute) must switch selection off, prefixed or not.
      const css = readFileSync(`${process.cwd()}/src/components/atlas/atlas.css`, "utf8");
      const rules = [...css.matchAll(/([^{}]+)\{([^}]*)\}/g)].map((x) => ({ selector: x[1].trim(), body: x[2] }));
      const pillRules = rules.filter((x) => x.selector.split(",").some((s) => /^\.atlas-pill(\[data-hud-grip\])?$/.test(s.trim())));
      expect(pillRules.length).toBeGreaterThan(0);
      expect(pillRules.some((x) => /(^|[\s;])(-webkit-)?user-select\s*:\s*none\s*(;|$)/.test(x.body))).toBe(true);
    });
  });

  describe("resetting", () => {
    it("a double click on the dot puts it back", async () => {
      render(<AtlasHud />);
      await flush();
      fireEvent.doubleClick(pillEl());
      expect(m.atlasHudReset).toHaveBeenCalledTimes(1);
    });

    it("also on the mic dot inside it", async () => {
      render(<AtlasHud />);
      await flush();
      fireEvent.doubleClick(screen.getByTestId("atlas-hud-mic"));
      expect(m.atlasHudReset).toHaveBeenCalledTimes(1);
    });

    it("a single click, a press, or a double click outside the dot does not reset", async () => {
      render(<AtlasHud />);
      await flush();
      fireEvent.click(pillEl());
      fireEvent.mouseDown(pillEl(), left);
      fireEvent.doubleClick(hud());
      expect(m.atlasHudReset).not.toHaveBeenCalled();
    });

    it("a hidden dot does not reset", async () => {
      m.atlasGetStatus.mockResolvedValue(runningStatus({ availability: "needs_permission" }));
      render(<AtlasHud />);
      await flush();
      fireEvent.doubleClick(pillEl());
      expect(m.atlasHudReset).not.toHaveBeenCalled();
    });
  });
});

describe("AtlasHud: the switch", () => {
  const OFF = "Turn Atlas off";
  const ON = "Turn Atlas on";
  const button = (name: string) => screen.getByRole("button", { name });
  const pill = () => document.querySelector(".atlas-pill") as HTMLElement;
  const click = (name: string, init = {}) => act(async () => void fireEvent.click(button(name), init));
  const stopped = () => runningStatus({ availability: "stopped", voice: "absent" });
  const looksOff = () => {
    expect(pill()).toHaveAttribute("data-off", "true");
    expect(pill()).toHaveAttribute("data-visible", "true");
    expect(pill()).toHaveTextContent("Off");
    expect(hud()).toHaveAttribute("data-mode", "passive");
    expect(screen.queryByTestId("atlas-hud-mic")).not.toBeInTheDocument();
    expect(screen.queryByTestId("atlas-hud-live")).not.toBeInTheDocument();
    expect(button(ON)).toBeInTheDocument();
  };

  it("one click switches Atlas off, and the pill stays to switch it on again", async () => {
    render(<AtlasHud />);
    await flush();
    mic(true);
    m.atlasSetEnabled.mockResolvedValueOnce(stopped());
    await click(OFF);
    expect(m.atlasSetEnabled.mock.calls).toEqual([[false]]);
    looksOff();
    m.atlasSetEnabled.mockResolvedValueOnce(runningStatus());
    await click(ON);
    expect(m.atlasSetEnabled.mock.calls).toEqual([[false], [true]]);
    expect(pill()).not.toHaveAttribute("data-off", "true");
    expect(dot()).toBeInTheDocument();
    expect(button(OFF)).toBeInTheDocument();
    expect(modes()).toEqual(["passive"]);
  });

  it("follows the switch in the Atlas window", async () => {
    render(<AtlasHud />);
    await flush();
    m.atlasGetStatus.mockResolvedValue(stopped());
    emit("layout", { type: "layout", reset: true });
    await flush();
    looksOff();
    emit("state", state("idle"));
    expect(dot()).toHaveAttribute("data-activity", "ready");
    expect(button(OFF)).toBeInTheDocument();
  });

  it("shows that Atlas is off when it was so from the beginning", async () => {
    m.atlasGetStatus.mockResolvedValue(stopped());
    render(<AtlasHud />);
    await flush();
    looksOff();
    expect(modes()).toEqual(["passive"]);
  });

  it("a state event from before the click does not bring a switched-off Atlas back", async () => {
    let answer: (v: unknown) => void = () => {};
    m.atlasSetEnabled.mockReturnValueOnce(new Promise((r) => (answer = r)));
    render(<AtlasHud />);
    await flush();
    await click(OFF);
    emit("state", state("idle"));
    await act(async () => answer(stopped()));
    looksOff();
  });

  it("stays as it is when the backend refuses, and can be tried again when Atlas cannot start", async () => {
    render(<AtlasHud />);
    await flush();
    m.atlasSetEnabled.mockResolvedValueOnce(null);
    await click(OFF);
    expect(dot()).toBeInTheDocument();
    m.atlasSetEnabled.mockResolvedValueOnce(stopped());
    await click(OFF);
    m.atlasSetEnabled.mockResolvedValueOnce(runningStatus({ availability: "needs_permission" }));
    await click(ON);
    looksOff();
  });

  it("the second click of a double click, or one while it is switching, does nothing", async () => {
    let answer: (v: unknown) => void = () => {};
    m.atlasSetEnabled.mockReturnValueOnce(new Promise((r) => (answer = r)));
    render(<AtlasHud />);
    await flush();
    await click(OFF, { detail: 1 });
    await click(OFF);
    await act(async () => answer(stopped()));
    await click(ON, { detail: 2 });
    expect(m.atlasSetEnabled.mock.calls).toEqual([[false]]);
    looksOff();
  });

  it("neither drags nor resets the pill, whose rest still does both, also while Atlas is off", async () => {
    render(<AtlasHud />);
    await flush();
    const press = (el: Element) => {
      fireEvent.mouseDown(el, { button: 0 });
      fireEvent.doubleClick(el);
    };
    press(button(OFF));
    press(button(OFF).querySelector("svg")!);
    m.atlasSetEnabled.mockResolvedValueOnce(stopped());
    await click(OFF);
    press(button(ON));
    expect(m.atlasHudDrag).not.toHaveBeenCalled();
    expect(m.atlasHudReset).not.toHaveBeenCalled();
    press(screen.getByText("Off"));
    expect(m.atlasHudDrag).toHaveBeenCalledTimes(1);
    expect(m.atlasHudReset).toHaveBeenCalledTimes(1);
  });

  // jsdom does not turn keys into clicks; a native, enabled button does that by itself when its keys are left alone.
  it("is a real button for the keyboard, inside of the rect that the backend catches the mouse over", async () => {
    render(<AtlasHud />);
    await flush();
    const b = button(OFF) as HTMLButtonElement;
    expect(b.tagName).toBe("BUTTON");
    expect([b.type, b.disabled, b.tabIndex]).toEqual(["button", false, 0]);
    expect(pill()).toContainElement(b);
    b.focus();
    expect(b).toHaveFocus();
    for (const key of ["Enter", " "]) expect(fireEvent.keyDown(b, { key })).toBe(true);
  });
});

describe("AtlasHud: unmount", () => {
  it("sends hidden when it leaves while the window is shown", async () => {
    const { unmount } = render(<AtlasHud />);
    await flush();
    emit("state", state("listening"));
    m.atlasHudSetMode.mockClear();
    unmount();
    expect(modes()).toEqual(["hidden"]);
  });

  it("sends nothing when it leaves while already hidden", async () => {
    m.atlasGetStatus.mockResolvedValue(runningStatus({ availability: "needs_permission" }));
    const { unmount } = render(<AtlasHud />);
    await flush();
    unmount();
    expect(m.atlasHudSetMode).not.toHaveBeenCalled();
  });
});
