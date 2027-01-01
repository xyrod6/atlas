import { describe, it, expect, vi } from "vitest";
const h = vi.hoisted(() => ({ cbs: {} as Record<string, (e: { payload: unknown }) => void>, invoke: vi.fn().mockResolvedValue(null) }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((c: string, cb: (e: { payload: unknown }) => void) => {
    h.cbs[c] = cb;
    return Promise.resolve(() => {});
  }),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: h.invoke }));
import { atlasHighlightHide, atlasSceneHide, atlasSceneLayout, onAtlasHighlight, onAtlasLayout, onAtlasState, onAtlasTranscript } from "./atlasIpc";

const R = { x: -10, y: 0, w: 100, h: 50 };
const LAYOUT = { screens: [R], areas: [R], pill: null, pill_screen: null, pointer: { x: 1, y: 2 }, shown: 7 };
async function heard(sub: (cb: (e: unknown) => void) => Promise<unknown>, channel: string, payload: unknown) {
  const cb = vi.fn();
  await sub(cb);
  h.cbs[`atlas://${channel}`]({ payload });
  return cb.mock.calls[0]?.[0];
}

describe("the layout that comes with an event", () => {
  it("is kept on a state and a transcript", async () => {
    const st = { type: "state", state: "thinking", voice: "connected", reason: null };
    expect(await heard(onAtlasState, "state", { ...st, ...LAYOUT })).toEqual({ ...st, ...LAYOUT });
    const tr = { type: "transcript", session: 1, text: "x", stage: "final" };
    expect(await heard(onAtlasTranscript, "transcript", { ...tr, ...LAYOUT })).toEqual({ ...tr, ...LAYOUT });
  });

  it("a broken layout never costs the state itself", async () => {
    const st = { type: "state", state: "killed", voice: "connected", reason: null };
    expect(await heard(onAtlasState, "state", { ...st, screens: "x" })).toEqual(st);
  });

  it("comes on its own when the displays change, a window moves or Atlas is turned off", async () => {
    expect(await heard(onAtlasLayout, "layout", { type: "layout", ...LAYOUT })).toEqual({ type: "layout", ...LAYOUT });
    expect(await heard(onAtlasLayout, "layout", { type: "layout", reset: true })).toEqual({ type: "layout", reset: true });
    expect(await heard(onAtlasLayout, "layout", { type: "layout", moved: { from: R, to: null } })).toEqual({ type: "layout", moved: { from: R, to: null } });
    expect(await heard(onAtlasLayout, "layout", { type: "layout", moved: { from: R } })).toBeUndefined();
    expect(await heard(onAtlasLayout, "layout", { type: "other" })).toBeUndefined();
  });
});

describe("a page that has just loaded", () => {
  it("asks for the layout and gets null when there is none", async () => {
    h.invoke.mockResolvedValueOnce({ type: "layout", ...LAYOUT });
    expect(await atlasSceneLayout()).toEqual({ type: "layout", ...LAYOUT });
    expect(await atlasSceneLayout()).toBeNull();
    expect(h.invoke.mock.calls.map((c) => c[0])).toEqual(["atlas_scene_layout", "atlas_scene_layout"]);
    h.invoke.mockClear();
  });
});

describe("hiding a window names the show it answers", () => {
  it("for a scene and for the outline; without one the old call is made", async () => {
    await atlasSceneHide(1, 7);
    await atlasSceneHide(1);
    await atlasHighlightHide(3);
    await atlasHighlightHide();
    expect(h.invoke.mock.calls).toEqual([
      ["atlas_scene_hide", { idx: 1, shown: 7 }],
      ["atlas_scene_hide", { idx: 1 }],
      ["atlas_highlight_hide", { shown: 3 }],
      ["atlas_highlight_hide", undefined],
    ]);
    const ev = { type: "highlight", rect: R, action_id: 1, screen: R, shown: 3 };
    expect(await heard(onAtlasHighlight, "highlight", ev)).toEqual(ev);
  });
});
