// What the speech bubble needs on the wire, in atlasIpc.ts.
//
// New payload fields (all optional, and an event without them keeps exactly its shape):
//   - `atlas://say`, `atlas://step` and `atlas://confirm` (type "confirm" only) now go through the
//     scene routing, so they carry the scene layout like cursor/answer/point/ink do: `screens`, `pill`, `pill_screen`, plus
//     the new `pointer`.
//   - `pointer` (every scene event): where the person's real mouse pointer is, global points: `{x, y}` with finite numbers, or
//     null (unknown). Anything else drops the event, like the other layout fields.
//   - `rect` on a confirm: the frame of the target being confirmed, global points: `{x, y, w, h}` (finite, w and h >= 0) or
//     null (no frame known). Anything else drops the event. A confirm without `rect` is still valid and is delivered
//     without the key.
//   - `confirm_closed` is unchanged and carries no layout.

import { describe, it, expect, beforeEach, vi } from "vitest";

const mockInvoke = vi.fn();
const mockListen = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => mockInvoke(...a) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: (...a: unknown[]) => mockListen(...a) }));

import * as k from "./atlasIpc";

const SCREENS = [{ x: 0, y: 0, w: 1512, h: 982 }];
const PILL = { x: 700, y: 900, w: 28, h: 28 };
const LAYOUT = { screens: SCREENS, pill: PILL, pill_screen: 0 };
const POINTER = { x: 640.5, y: 388 };

const SAY = { type: "say", text: "Opening Calculator", kind: "say" };
const STEP = { type: "step", action_id: 4, text: "Pressing Reply" };
const CONFIRM = {
  type: "confirm",
  id: "c1",
  summary: 'Press "Send"',
  app: "Mail",
  reason: "lexicon",
  detail: "send",
  expires_at_ms: 30_000,
};
const CLOSED = { type: "confirm_closed", id: "c1", outcome: "denied" };

let handler: ((e: { payload: unknown }) => void) | null = null;
let got: unknown[] = [];

async function subscribe(event: string, sub: (cb: (e: never) => void) => Promise<(() => void) | null>) {
  handler = null;
  got = [];
  mockListen.mockImplementation((name: string, h: (e: { payload: unknown }) => void) => {
    if (name === event) handler = h;
    return Promise.resolve(() => {});
  });
  await sub((e) => got.push(e));
}
const fire = (payload: unknown) => handler?.({ payload });

beforeEach(() => {
  vi.clearAllMocks();
});

describe.each([
  ["onAtlasSay", "atlas://say", (cb: (e: never) => void) => k.onAtlasSay(cb as never), SAY],
  ["onAtlasStep", "atlas://step", (cb: (e: never) => void) => k.onAtlasStep(cb as never), STEP],
  ["onAtlasConfirm (confirm)", "atlas://confirm", (cb: (e: never) => void) => k.onAtlasConfirm(cb as never), CONFIRM],
] as const)("%s carries the scene layout and the pointer", (_name, event, sub, base) => {
  it("an event without layout is delivered exactly as before (no keys added)", async () => {
    await subscribe(event, sub);
    fire(base);
    expect(got).toEqual([base]);
    expect(Object.keys(got[0] as object).sort()).toEqual(Object.keys(base).sort());
  });

  it("keeps screens, pill, pill_screen and a pointer", async () => {
    await subscribe(event, sub);
    const e = { ...base, ...LAYOUT, pointer: POINTER };
    fire(e);
    expect(got).toEqual([e]);
  });

  it("keeps a null pointer (unknown) and a null pill", async () => {
    await subscribe(event, sub);
    const e = { ...base, screens: SCREENS, pill: null, pill_screen: null, pointer: null };
    fire(e);
    expect(got).toEqual([e]);
  });

  it.each([
    ["a pointer with a missing y", { pointer: { x: 1 } }],
    ["a string pointer coordinate", { pointer: { x: "1", y: 2 } }],
    ["a non-finite pointer coordinate", { pointer: { x: null, y: 2 } }],
    ["a pointer that is an array", { pointer: [1, 2] }],
    ["a numeric pointer", { pointer: 5 }],
    ["a malformed screen list", { screens: "x" }],
  ])("drops the event for %s", async (_l, extra) => {
    await subscribe(event, sub);
    expect(() => fire({ ...base, ...extra })).not.toThrow();
    expect(got).toEqual([]);
  });

});

describe("the pointer rides on every scene channel (cursor, answer, point, ink)", () => {
  const cases = [
    ["atlas://cursor", (cb: (e: never) => void) => k.onAtlasCursor(cb as never), { type: "cursor", x: 1, y: 2, action_id: "1", label: null, phase: "fly" }],
    ["atlas://answer", (cb: (e: never) => void) => k.onAtlasAnswer(cb as never), { type: "answer", text: "t", x: null, y: null, w: null, h: null }],
    ["atlas://point", (cb: (e: never) => void) => k.onAtlasPoint(cb as never), { type: "point", x: 1, y: 2, label: "L" }],
  ] as const;
  it.each(cases)("%s", async (event, sub, base) => {
    await subscribe(event, sub);
    const e = { ...base, ...LAYOUT, pointer: POINTER };
    fire(e);
    expect(got).toEqual([e]);
    fire({ ...e, pointer: { x: 1 } });
    expect(got).toHaveLength(1);
  });
});

describe("onAtlasConfirm: the target rect", () => {
  const sub = (cb: (e: never) => void) => k.onAtlasConfirm(cb as never);
  const event = "atlas://confirm";

  it("keeps a rect", async () => {
    await subscribe(event, sub);
    const e = { ...CONFIRM, rect: { x: 600, y: 400, w: 120, h: 40 } };
    fire(e);
    expect(got).toEqual([e]);
  });

  it("keeps a null rect (no frame known) and a zero-size rect", async () => {
    await subscribe(event, sub);
    fire({ ...CONFIRM, rect: null });
    fire({ ...CONFIRM, id: "c2", rect: { x: 5, y: 6, w: 0, h: 0 } });
    expect(got).toEqual([
      { ...CONFIRM, rect: null },
      { ...CONFIRM, id: "c2", rect: { x: 5, y: 6, w: 0, h: 0 } },
    ]);
  });

  it("a confirm with no rect is delivered and gains no rect key", async () => {
    await subscribe(event, sub);
    fire(CONFIRM);
    expect(got).toEqual([CONFIRM]);
    expect("rect" in (got[0] as object)).toBe(false);
  });

  it.each([
    ["a rect with a missing side", { rect: { x: 1, y: 2, w: 3 } }],
    ["a negative width", { rect: { x: 1, y: 2, w: -3, h: 4 } }],
    ["a negative height", { rect: { x: 1, y: 2, w: 3, h: -4 } }],
    ["a string coordinate", { rect: { x: "1", y: 2, w: 3, h: 4 } }],
    ["a rect that is an array", { rect: [1, 2, 3, 4] }],
    ["a numeric rect", { rect: 7 }],
  ])("drops the confirm for %s", async (_l, extra) => {
    await subscribe(event, sub);
    expect(() => fire({ ...CONFIRM, ...extra })).not.toThrow();
    expect(got).toEqual([]);
  });

  it("a confirm_closed is unchanged and needs no layout", async () => {
    await subscribe(event, sub);
    fire(CLOSED);
    expect(got).toEqual([CLOSED]);
  });
});
