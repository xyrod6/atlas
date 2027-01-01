// the on-screen presence's slice of atlasIpc.ts. Two more event channels
// (`atlas://highlight` carrying `highlight` and `highlight_clear`, `atlas://step` carrying `step`;
// backend: runtime.rs `UiEvent::to_json`, overlay.rs `highlight_payload`) and two commands the overlay windows call
// (`atlas_hud_set_mode`, `atlas_highlight_hide`; backend: commands.rs).
//
// Same rules as the rest of atlasIpc: nothing rejects, a payload that is not exactly a known shape is dropped, a
// string payload is JSON text. `highlight` may carry the `screen` frame the backend adds (the screen the outline
// window covers); when present it must be a valid rect, otherwise the event is dropped.

import { describe, it, expect, beforeEach, vi } from "vitest";
import * as fc from "fast-check";

const mockInvoke = vi.fn();
const mockListen = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => mockInvoke(...a) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: (...a: unknown[]) => mockListen(...a) }));

import * as k from "./atlasIpc";

const RECT = { x: 120, y: 80.5, w: 64, h: 22 };
const SCREEN = { x: 1440, y: -100, w: 1920, h: 1080 };
const HIGHLIGHT = { type: "highlight", rect: RECT, action_id: 4 };
const HIGHLIGHT_ON_SCREEN = { ...HIGHLIGHT, screen: SCREEN };
const CLEAR = { type: "highlight_clear", action_id: 4 };
const STEP = { type: "step", action_id: 4, text: "Pressing Reply" };
const SAY = { type: "say", text: "Which Reply?", kind: "ask" };
const RECEIPT = { type: "receipt", action_id: 4, epoch: 1, disposition: "delivered_verified", retry_safe: false, reason: null, ms: 9 };

interface Channel {
  name: string;
  event: string;
  subscribe: (cb: (e: never) => void) => Promise<(() => void) | null>;
  valid: Record<string, unknown>[];
  invalid: [string, unknown][];
  foreign: Record<string, unknown>[];
}

const CHANNELS: Channel[] = [
  {
    name: "onAtlasHighlight",
    event: "atlas://highlight",
    subscribe: (cb) => k.onAtlasHighlight(cb as never),
    valid: [HIGHLIGHT, HIGHLIGHT_ON_SCREEN, CLEAR, { ...HIGHLIGHT, rect: { x: -5, y: -5, w: 0, h: 0 } }],
    invalid: [
      ["a missing rect", { type: "highlight", action_id: 4 }],
      ["a rect missing h", { ...HIGHLIGHT, rect: { x: 1, y: 2, w: 3 } }],
      ["a string coordinate", { ...HIGHLIGHT, rect: { ...RECT, x: "1" } }],
      ["a negative width", { ...HIGHLIGHT, rect: { ...RECT, w: -1 } }],
      ["a negative height", { ...HIGHLIGHT, rect: { ...RECT, h: -1 } }],
      ["a string action_id", { ...HIGHLIGHT, action_id: "4" }],
      ["a missing action_id", { type: "highlight", rect: RECT }],
      ["a malformed screen", { ...HIGHLIGHT, screen: { x: 0, y: 0 } }],
      ["a null screen", { ...HIGHLIGHT, screen: null }],
      ["a clear without action_id", { type: "highlight_clear" }],
      ["a clear with a string action_id", { type: "highlight_clear", action_id: "4" }],
      ["a wrong type tag", { ...HIGHLIGHT, type: "outline" }],
    ],
    foreign: [STEP, RECEIPT, { type: "state", state: "idle", voice: "absent", reason: null }],
  },
  {
    name: "onAtlasStep",
    event: "atlas://step",
    subscribe: (cb) => k.onAtlasStep(cb as never),
    valid: [STEP, { ...STEP, text: "" }, { ...STEP, text: "Pressing <b>x</b> 🙂" }],
    invalid: [
      ["a non-string text", { ...STEP, text: 5 }],
      ["a missing text", { type: "step", action_id: 4 }],
      ["a string action_id", { ...STEP, action_id: "4" }],
      ["a missing action_id", { type: "step", text: "x" }],
      ["a wrong type tag", { ...STEP, type: "receipt" }],
    ],
    foreign: [HIGHLIGHT, CLEAR, RECEIPT],
  },
  {
    name: "onAtlasSay",
    event: "atlas://say",
    subscribe: (cb) => k.onAtlasSay(cb as never),
    valid: [SAY, { ...SAY, kind: "say" }, { ...SAY, kind: "error", text: "Didn't catch that: \"Cold target up.\"" }, { ...SAY, text: "<b>x</b>" }],
    invalid: [
      ["an unknown kind", { ...SAY, kind: "shout" }],
      ["a missing kind", { type: "say", text: "x" }],
      ["a non-string text", { ...SAY, text: 3 }],
      ["a missing text", { type: "say", kind: "say" }],
      ["a wrong type tag", { ...SAY, type: "step" }],
    ],
    foreign: [STEP, RECEIPT, HIGHLIGHT],
  },
];

describe.each(CHANNELS)("$name ($event)", (ch) => {
  let handler: ((e: { payload: unknown }) => void) | null;
  let unlisten: ReturnType<typeof vi.fn>;
  let got: unknown[];

  beforeEach(() => {
    mockInvoke.mockReset();
    mockListen.mockReset();
    handler = null;
    got = [];
    unlisten = vi.fn();
    mockListen.mockImplementation((name: string, h: (e: { payload: unknown }) => void) => {
      if (name === ch.event) handler = h;
      return Promise.resolve(unlisten);
    });
  });

  const fire = (payload: unknown) => handler?.({ payload });

  it("subscribes to exactly its channel and resolves the unlisten function", async () => {
    const off = await ch.subscribe((e) => got.push(e));
    expect(mockListen).toHaveBeenCalledTimes(1);
    expect(mockListen.mock.calls[0][0]).toBe(ch.event);
    expect(off).toBe(unlisten);
  });

  it.each(ch.valid.map((v, i) => [i, v] as const))("delivers valid payload #%d unchanged", async (_i, payload) => {
    await ch.subscribe((e) => got.push(e));
    fire(payload);
    expect(got).toEqual([payload]);
  });

  it("delivers a valid payload that arrives as a JSON string (parsed)", async () => {
    await ch.subscribe((e) => got.push(e));
    fire(JSON.stringify(ch.valid[0]));
    expect(got).toEqual([ch.valid[0]]);
  });

  it.each(ch.invalid)("drops a payload with %s", async (_label, payload) => {
    await ch.subscribe((e) => got.push(e));
    expect(() => fire(payload)).not.toThrow();
    expect(got).toEqual([]);
  });

  it.each(ch.foreign.map((v, i) => [String(v.type) + "#" + i, v] as const))("drops the other channel's event (%s)", async (_l, payload) => {
    await ch.subscribe((e) => got.push(e));
    fire(payload);
    expect(got).toEqual([]);
  });

  it("drops non-objects and malformed JSON safely, and keeps going", async () => {
    await ch.subscribe((e) => got.push(e));
    for (const bad of ["{not json", "", "null", null, undefined, 42, true, [ch.valid[0]]]) {
      expect(() => fire(bad)).not.toThrow();
    }
    fire(ch.valid[0]);
    expect(got).toEqual([ch.valid[0]]);
  });

  it("resolves null (never rejects) when events are unavailable", async () => {
    mockListen.mockRejectedValue(new Error("no event system"));
    await expect(ch.subscribe(() => {})).resolves.toBeNull();
  });

  it("property: arbitrary payloads never throw and only ever deliver an object with a string type tag", async () => {
    await ch.subscribe((e) => got.push(e));
    fc.assert(
      fc.property(fc.oneof(fc.anything(), fc.string(), fc.json()), (payload) => {
        got.length = 0;
        fire(payload);
        for (const e of got) expect(typeof (e as { type?: unknown }).type).toBe("string");
      }),
      { numRuns: 200 },
    );
  });
});

describe("the overlay windows' commands", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
  });

  it("atlasHudSetMode sends the mode by name and resolves", async () => {
    mockInvoke.mockResolvedValue(null);
    await expect(k.atlasHudSetMode("interactive")).resolves.toBeUndefined();
    expect(mockInvoke).toHaveBeenCalledWith("atlas_hud_set_mode", { mode: "interactive" });
  });

  it("atlasHighlightHide calls its command with no arguments and resolves", async () => {
    mockInvoke.mockResolvedValue(null);
    await expect(k.atlasHighlightHide()).resolves.toBeUndefined();
    expect(mockInvoke).toHaveBeenCalledTimes(1);
    expect(mockInvoke.mock.calls[0][0]).toBe("atlas_highlight_hide");
  });

  it("neither rejects when the backend refuses or the command is missing", async () => {
    mockInvoke.mockRejectedValue("atlas is off");
    await expect(k.atlasHudSetMode("passive")).resolves.toBeUndefined();
    await expect(k.atlasHighlightHide()).resolves.toBeUndefined();
  });
});

describe("target_app on the status and the state event", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
    mockListen.mockReset();
  });
  const base = { availability: "running", state: "idle", voice: "connected", reason: null };

  it("is optional on atlas_status: absent stays absent, a string comes through", async () => {
    mockInvoke.mockResolvedValueOnce(base);
    expect(await k.atlasGetStatus()).toEqual(base);
    mockInvoke.mockResolvedValueOnce({ ...base, target_app: "Calculator" });
    expect(await k.atlasGetStatus()).toEqual({ ...base, target_app: "Calculator" });
    mockInvoke.mockResolvedValueOnce({ ...base, target_app: null });
    expect(await k.atlasGetStatus()).toEqual(base);
  });

  it("is optional on the state event too", async () => {
    let handler: ((e: { payload: unknown }) => void) | null = null;
    mockListen.mockImplementation((_n: string, h: (e: { payload: unknown }) => void) => {
      handler = h;
      return Promise.resolve(() => {});
    });
    const got: unknown[] = [];
    await k.onAtlasState((e) => got.push(e));
    const ev = { type: "state", state: "idle", voice: "connected", reason: null };
    (handler as unknown as (e: { payload: unknown }) => void)({ payload: ev });
    (handler as unknown as (e: { payload: unknown }) => void)({ payload: { ...ev, target_app: "Calculator" } });
    expect(got).toEqual([ev, { ...ev, target_app: "Calculator" }]);
  });
});
