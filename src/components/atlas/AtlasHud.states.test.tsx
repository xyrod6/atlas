// Is it listening, muted or stopped must be readable from the mic's shape, and never stale.
import { describe, it, expect, beforeEach, vi } from "vitest";
import { render, screen, act } from "@testing-library/react";

const m = vi.hoisted(() => ({
  atlasGetStatus: vi.fn(),
  atlasHudSetMode: vi.fn(),
  atlasHudPill: vi.fn(),
  atlasHudDrag: vi.fn(),
  atlasHudReset: vi.fn(),
  onAtlasState: vi.fn(),
  onAtlasSay: vi.fn(),
  onAtlasLayout: vi.fn(),
}));
vi.mock("../../lib/atlasIpc", () => m);
const onVoice = vi.hoisted(() => vi.fn());
vi.mock("../../lib/appIpc", () => ({ onVoice }));
import AtlasHud from "./AtlasHud";

const listeners: Record<string, ((e: unknown) => void)[]> = {};
const emit = (c: string, e: unknown) => act(() => listeners[c].forEach((l) => l(e)));
const state = (s: string, voice = "connected") => ({ type: "state", state: s, voice, reason: null });
const status = (over = {}) => ({ availability: "running", state: "idle", voice: "connected", reason: null, ...over });
const flush = () => act(async () => void (await Promise.resolve(), await Promise.resolve()));
const mic = (listening: boolean) => emit("voice", { listening });
const dot = () => screen.getByTestId("atlas-hud-mic");
const glyph = () => dot().querySelector<SVGElement>("svg[data-glyph]")!.dataset.glyph!;

beforeEach(() => {
  for (const c of ["state", "say", "layout", "voice"]) listeners[c] = [];
  const sub = (c: string) => (l: (e: unknown) => void) => {
    listeners[c].push(l);
    return Promise.resolve(() => {});
  };
  m.onAtlasState.mockImplementation(sub("state"));
  m.onAtlasSay.mockImplementation(sub("say"));
  onVoice.mockImplementation(sub("voice"));
  m.onAtlasLayout.mockImplementation(sub("layout"));
  m.atlasHudSetMode.mockResolvedValue(undefined);
  m.atlasGetStatus.mockResolvedValue(status());
});

describe("AtlasHud: every state has its own shape", () => {
  it("listening, hearing, ready, blocked, paused, stopped, waiting for a yes, thinking and an error all differ", async () => {
    render(<AtlasHud />);
    await flush();
    mic(true);
    const seen: Record<string, string> = { listening: glyph() };
    mic(false);
    for (const [name, ev] of Object.entries({
      hearing: state("listening"),
      ready: state("idle", "absent"),
      blocked: state("needs_permission"),
      paused: state("paused"),
      stopped: state("killed"),
      waiting: state("confirming"),
      thinking: state("thinking"),
    })) {
      emit("state", ev);
      seen[name] = glyph();
    }
    emit("state", state("idle"));
    emit("say", { type: "say", kind: "error", text: "no" });
    seen.error = glyph();
    expect(new Set(Object.values(seen)).size, JSON.stringify(seen)).toBe(Object.keys(seen).length);
  });

  it("does not look like listening while Atlas is paused or waits for a yes", async () => {
    render(<AtlasHud />);
    await flush();
    emit("state", state("paused"));
    expect(dot()).toHaveAttribute("data-activity", "paused");
    emit("state", state("confirming"));
    expect(dot()).toHaveAttribute("data-activity", "waiting");
    expect(dot()).toHaveAttribute("aria-label", "Waiting for your yes or no");
  });

  it("waits for a moment on the screen as if it thought, but without a beat, and says so", async () => {
    vi.useFakeTimers();
    try {
      render(<AtlasHud />);
      await flush();
      emit("state", state("waiting"));
      expect(dot()).toHaveAttribute("data-activity", "thinking");
      expect(dot()).toHaveAttribute("aria-label", "Waiting for the right moment");
      const pulses = new Set<string | null>();
      for (let i = 0; i < 5; i++) {
        pulses.add(dot().getAttribute("data-pulse"));
        act(() => void vi.advanceTimersByTime(900));
      }
      expect(pulses.size).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not claim to hear the person once the voice is gone", async () => {
    render(<AtlasHud />);
    await flush();
    emit("state", state("listening"));
    emit("state", state("listening", "absent"));
    expect(dot()).toHaveAttribute("data-activity", "ready");
  });

  it("whatever else it shows, a small mic says that the microphone is open, and only then", async () => {
    const { container } = render(<AtlasHud />);
    await flush();
    const live = () => container.querySelector('[data-testid="atlas-hud-live"] svg[data-glyph="mic"]') !== null;
    mic(true);
    expect(live()).toBe(false);
    for (const st of ["paused", "killed", "thinking", "acting", "confirming"]) {
      emit("state", state(st));
      expect(live(), st).toBe(true);
      mic(false);
      expect(live(), `${st}, closed`).toBe(false);
      mic(true);
    }
    emit("state", state("listening"));
    expect(live()).toBe(false);
  });

  it.each(["thinking", "acting"])("the last failure is over once the next command is being worked on (%s)", async (st) => {
    render(<AtlasHud />);
    await flush();
    emit("say", { type: "say", kind: "error", text: "no" });
    emit("state", state("idle"));
    expect(dot()).toHaveAttribute("data-activity", "error");
    emit("state", state(st));
    expect(dot()).toHaveAttribute("data-activity", st);
  });

  it("a status reply that was overtaken by an event changes nothing", async () => {
    let answer: (v: unknown) => void = () => {};
    m.atlasGetStatus.mockReturnValue(new Promise((r) => (answer = r)));
    render(<AtlasHud />);
    await flush();
    emit("state", state("idle"));
    await act(async () => answer(status({ state: "thinking" })));
    expect(dot()).toHaveAttribute("data-activity", "ready");
  });

  it("forgets the last run's state when Atlas is turned off", async () => {
    render(<AtlasHud />);
    await flush();
    emit("state", state("killed"));
    emit("layout", { type: "layout", reset: true });
    expect(dot()).not.toHaveAttribute("data-activity", "stopped");
  });
});
