// Atlas v2 overlay: the three scene channels of atlasIpc.ts (contract section 3).
//   atlas://cursor  {"type":"cursor","x","y","action_id":"..","label":"Reply"|null,"phase":"fly"|"press"|"rest"}
//   atlas://answer  {"type":"answer","text":"..","x","y","w","h"} (anchor all numbers or all null)
//   atlas://point   {"type":"point","x","y","label":".."}
// plus the layout the backend adds for the scene windows (`screens`, `pill`, `pill_screen`) and the command a scene
// window calls when it is empty (`atlas_scene_hide`). Same rules as the rest of atlasIpc: nothing rejects, a
// payload that is not exactly a known shape is dropped, a string payload is JSON text.

import { describe, it, expect, beforeEach, vi } from "vitest";
import * as fc from "fast-check";

const mockInvoke = vi.fn();
const mockListen = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => mockInvoke(...a) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: (...a: unknown[]) => mockListen(...a) }));

import * as k from "./atlasIpc";

const SCREENS = [
  { x: 0, y: 0, w: 1512, h: 982 },
  { x: 1512, y: -200, w: 1920, h: 1080 },
];
const PILL = { x: 476, y: 698, w: 560, h: 260 };
const CURSOR = { type: "cursor", x: 640.5, y: 388, action_id: "7", label: "Reply", phase: "fly" };
const ANSWER = { type: "answer", text: "It is **blue**", x: 10, y: 20, w: 300, h: 40 };
const POINT = { type: "point", x: 5, y: 6, label: "Send" };
const INK = { type: "ink", id: "k1", shape: "box", x: 10, y: 20, w: 100, h: 30, x2: null, y2: null, text: null, color: "accent" };
const INK_CLEAR = { type: "ink_clear" };
const STEP = { type: "step", action_id: 4, text: "Pressing Reply" };
const HIGHLIGHT = { type: "highlight", rect: { x: 1, y: 2, w: 3, h: 4 }, action_id: 4 };

interface Channel {
  name: string;
  event: string;
  subscribe: (cb: (e: never) => void) => Promise<(() => void) | null>;
  valid: Record<string, unknown>[];
  invalid: [string, unknown][];
  foreign: Record<string, unknown>[];
}

const LAYOUT = { screens: SCREENS, pill: PILL, pill_screen: 0 };
const BAD_LAYOUTS: [string, Record<string, unknown>][] = [
  ["screens that is not a list", { screens: "x" }],
  ["a malformed screen", { screens: [{ x: 0, y: 0 }] }],
  ["a negative-size screen", { screens: [{ x: 0, y: 0, w: -1, h: 5 }] }],
  ["a malformed pill", { pill: { x: 0 } }],
  ["a negative pill_screen", { pill_screen: -1 }],
  ["a fractional pill_screen", { pill_screen: 0.5 }],
  ["a string pill_screen", { pill_screen: "0" }],
];

const CHANNELS: Channel[] = [
  {
    name: "onAtlasCursor",
    event: "atlas://cursor",
    subscribe: (cb) => k.onAtlasCursor(cb as never),
    valid: [
      CURSOR,
      { ...CURSOR, label: null, phase: "press" },
      { ...CURSOR, phase: "rest", x: -1920, y: -40 },
      { ...CURSOR, ...LAYOUT },
      { ...CURSOR, screens: [], pill: null, pill_screen: null },
    ],
    invalid: [
      ["an unknown phase", { ...CURSOR, phase: "hover" }],
      ["a missing phase", { type: "cursor", x: 1, y: 2, action_id: "1", label: null }],
      ["a string x", { ...CURSOR, x: "1" }],
      ["a NaN-like y (null)", { ...CURSOR, y: null }],
      ["a missing label", { type: "cursor", x: 1, y: 2, action_id: "1", phase: "fly" }],
      ["a non-string label", { ...CURSOR, label: 3 }],
      ["a missing action_id", { type: "cursor", x: 1, y: 2, label: null, phase: "fly" }],
      ["a null action_id", { ...CURSOR, action_id: null }],
      ["a wrong type tag", { ...CURSOR, type: "point" }],
      ...BAD_LAYOUTS.map(([l, extra]) => [l, { ...CURSOR, ...extra }] as [string, unknown]),
    ],
    foreign: [ANSWER, POINT, STEP, HIGHLIGHT],
  },
  {
    name: "onAtlasAnswer",
    event: "atlas://answer",
    subscribe: (cb) => k.onAtlasAnswer(cb as never),
    valid: [
      ANSWER,
      { ...ANSWER, text: "" },
      { ...ANSWER, x: null, y: null, w: null, h: null },
      { ...ANSWER, w: 0, h: 0 },
      { ...ANSWER, text: "- a\n- b <script>x</script>" },
      { ...ANSWER, ...LAYOUT },
    ],
    invalid: [
      ["a non-string text", { ...ANSWER, text: 3 }],
      ["a missing text", { type: "answer", x: null, y: null, w: null, h: null }],
      ["a half anchor (w null)", { ...ANSWER, w: null }],
      ["a half anchor (only x)", { type: "answer", text: "t", x: 1, y: null, w: null, h: null }],
      ["a missing anchor field", { type: "answer", text: "t", x: 1, y: 2, w: 3 }],
      ["a string anchor number", { ...ANSWER, x: "1" }],
      ["a negative width", { ...ANSWER, w: -1 }],
      ["a negative height", { ...ANSWER, h: -1 }],
      ["a wrong type tag", { ...ANSWER, type: "say" }],
      ...BAD_LAYOUTS.map(([l, extra]) => [l, { ...ANSWER, ...extra }] as [string, unknown]),
    ],
    foreign: [CURSOR, POINT, { type: "say", text: "x", kind: "say" }],
  },
  {
    name: "onAtlasPoint",
    event: "atlas://point",
    subscribe: (cb) => k.onAtlasPoint(cb as never),
    valid: [POINT, { ...POINT, label: "" }, { ...POINT, x: -10.25, y: 3000 }, { ...POINT, ...LAYOUT }],
    invalid: [
      ["a missing label", { type: "point", x: 1, y: 2 }],
      ["a null label", { ...POINT, label: null }],
      ["a string y", { ...POINT, y: "2" }],
      ["a missing x", { type: "point", y: 2, label: "L" }],
      ["a wrong type tag", { ...POINT, type: "cursor" }],
      ...BAD_LAYOUTS.map(([l, extra]) => [l, { ...POINT, ...extra }] as [string, unknown]),
    ],
    foreign: [CURSOR, ANSWER, STEP],
  },
  {
    name: "onAtlasInk",
    event: "atlas://ink",
    subscribe: (cb) => k.onAtlasInk(cb as never),
    valid: [
      INK,
      { ...INK, shape: "circle", color: "red" },
      { ...INK, shape: "underline", color: "green" },
      { ...INK, shape: "arrow", x2: 300, y2: -40.5, color: "yellow" },
      { ...INK, shape: "label", text: "Click here <b>", w: 0, h: 0 },
      { ...INK, shape: "label", text: "", x2: null, y2: null },
      { ...INK, ...LAYOUT },
      { ...INK, shape: "note", text: "Buy milk", w: 300, h: 80, size: 24 },
      { ...INK, shape: "note", text: "no size" },
      { ...INK, shape: "path", points: [[1, 2], [3, 4], [5, 6]] },
      { ...INK, shape: "note", text: "x", color: "orange", align: "center", valign: "middle" },
      { ...INK, shape: "note", text: "x", color: "purple", align: "right", valign: "bottom" },
      { ...INK, color: "white" },
    ],
    invalid: [
      ["an empty id", { ...INK, id: "" }],
      ["a numeric id", { ...INK, id: 1 }],
      ["an unknown shape", { ...INK, shape: "freehand" }],
      ["an unknown color", { ...INK, color: "teal" }],
      ["a missing color", { ...INK, color: undefined }],
      ["a string x", { ...INK, x: "1" }],
      ["a negative width", { ...INK, w: -1 }],
      ["a negative height", { ...INK, h: -1 }],
      ["a missing height", { ...INK, h: undefined }],
      ["an arrow without a far end", { ...INK, shape: "arrow" }],
      ["a half far end (x2 only)", { ...INK, shape: "arrow", x2: 5 }],
      ["a string x2", { ...INK, shape: "arrow", x2: "5", y2: 5 }],
      ["a label without text", { ...INK, shape: "label", text: null }],
      ["a non-string text", { ...INK, shape: "label", text: 4 }],
      ["a wrong type tag", { ...INK, type: "ink_clear" }],
      ["a note without text", { ...INK, shape: "note", text: null }],
      ["a note with a string size", { ...INK, shape: "note", text: "x", size: "24" }],
      ["a note with a zero size", { ...INK, shape: "note", text: "x", size: 0 }],
      ["an unknown alignment", { ...INK, shape: "note", text: "x", align: "middle" }],
      ["an unknown vertical alignment", { ...INK, shape: "note", text: "x", valign: "center" }],
      ["a path without points", { ...INK, shape: "path" }],
      ["a path with one point", { ...INK, shape: "path", points: [[1, 2]] }],
      ["a path with a bad point", { ...INK, shape: "path", points: [[1, 2], [3]] }],
      ["a path with a string coordinate", { ...INK, shape: "path", points: [[1, 2], ["3", 4]] }],
      ...BAD_LAYOUTS.map(([l, extra]) => [l, { ...INK, ...extra }] as [string, unknown]),
    ],
    foreign: [INK_CLEAR, CURSOR, ANSWER, POINT],
  },
  {
    name: "onAtlasInkClear",
    event: "atlas://ink-clear",
    subscribe: (cb) => k.onAtlasInkClear(cb as never),
    valid: [INK_CLEAR],
    invalid: [
      ["a wrong type tag", { type: "ink" }],
      ["no type", {}],
    ],
    foreign: [INK, CURSOR],
  },
  {
    name: "onAtlasInkRemove",
    event: "atlas://ink-remove",
    subscribe: (cb) => k.onAtlasInkRemove(cb as never),
    valid: [{ type: "ink_remove", id: "k3" }],
    invalid: [
      ["an empty id", { type: "ink_remove", id: "" }],
      ["no id", { type: "ink_remove" }],
      ["a wrong type tag", { type: "ink_clear", id: "k3" }],
    ],
    foreign: [INK, INK_CLEAR],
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

  it("property: arbitrary payloads never throw and only ever deliver an object with this channel's type tag", async () => {
    await ch.subscribe((e) => got.push(e));
    const tag = ch.valid[0].type;
    fc.assert(
      fc.property(fc.oneof(fc.anything(), fc.string(), fc.json()), (payload) => {
        got.length = 0;
        fire(payload);
        for (const e of got) expect((e as { type?: unknown }).type).toBe(tag);
      }),
      { numRuns: 200 },
    );
  });
});

describe("cursor action_id", () => {
  it("keeps a numeric id as its decimal string", async () => {
    mockListen.mockReset();
    let handler: ((e: { payload: unknown }) => void) | null = null;
    mockListen.mockImplementation((_n: string, h: (e: { payload: unknown }) => void) => {
      handler = h;
      return Promise.resolve(() => {});
    });
    const got: unknown[] = [];
    await k.onAtlasCursor((e) => got.push(e));
    (handler as unknown as (e: { payload: unknown }) => void)({ payload: { ...CURSOR, action_id: 12 } });
    expect(got).toEqual([{ ...CURSOR, action_id: "12" }]);
  });

  it("keeps a fly's ms only when it is a sane duration", async () => {
    mockListen.mockReset();
    let handler: ((e: { payload: unknown }) => void) | null = null;
    mockListen.mockImplementation((_n: string, h: (e: { payload: unknown }) => void) => {
      handler = h;
      return Promise.resolve(() => {});
    });
    const got: { ms?: number }[] = [];
    await k.onAtlasCursor((e) => got.push(e));
    const send = (ms: unknown) => (handler as unknown as (e: { payload: unknown }) => void)({ payload: { ...CURSOR, ms } });
    for (const ms of [380, 0, -5, 60_000, "300", null]) send(ms);
    expect(got.map((e) => e.ms)).toEqual([380, undefined, undefined, undefined, undefined, undefined]);
    expect(got).toHaveLength(6);
  });
});

describe("atlasSceneHide", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
  });

  it("calls atlas_scene_hide with the window's index and resolves", async () => {
    mockInvoke.mockResolvedValue(null);
    await expect(k.atlasSceneHide(2)).resolves.toBeUndefined();
    expect(mockInvoke).toHaveBeenCalledWith("atlas_scene_hide", { idx: 2 });
  });

  it("resolves even when the command is missing", async () => {
    mockInvoke.mockRejectedValue("unknown command");
    await expect(k.atlasSceneHide(0)).resolves.toBeUndefined();
  });
});
