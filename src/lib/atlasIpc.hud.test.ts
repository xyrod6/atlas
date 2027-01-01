// Movable HUD pill: the three commands the HUD window calls (backend: commands.rs `atlas_hud_pill`,
// `atlas_hud_drag`, `atlas_hud_reset`). Same rules as the rest of atlasIpc: the wrappers pass the
// arguments by name, resolve with nothing, and never reject (a refusal or a missing command is dropped).

import { describe, it, expect, beforeEach, vi } from "vitest";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => mockInvoke(...a) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

import * as k from "./atlasIpc";

beforeEach(() => {
  mockInvoke.mockReset();
  mockInvoke.mockResolvedValue(null);
});

describe("the movable-pill commands", () => {
  it("atlasHudPill sends the rect as x, y, w, h", async () => {
    await expect(k.atlasHudPill(100, 200.5, 360, 56)).resolves.toBeUndefined();
    expect(mockInvoke).toHaveBeenCalledTimes(1);
    expect(mockInvoke).toHaveBeenCalledWith("atlas_hud_pill", { x: 100, y: 200.5, w: 360, h: 56 });
  });

  it("atlasHudDrag calls its command with no arguments", async () => {
    await expect(k.atlasHudDrag()).resolves.toBeUndefined();
    expect(mockInvoke).toHaveBeenCalledTimes(1);
    expect(mockInvoke.mock.calls[0][0]).toBe("atlas_hud_drag");
    expect(mockInvoke.mock.calls[0][1] ?? {}).toEqual({});
  });

  it("atlasHudReset calls its command with no arguments", async () => {
    await expect(k.atlasHudReset()).resolves.toBeUndefined();
    expect(mockInvoke).toHaveBeenCalledTimes(1);
    expect(mockInvoke.mock.calls[0][0]).toBe("atlas_hud_reset");
    expect(mockInvoke.mock.calls[0][1] ?? {}).toEqual({});
  });

  it("none of them rejects when the backend refuses or the command is missing", async () => {
    mockInvoke.mockRejectedValue("Atlas is off");
    await expect(k.atlasHudPill(1, 2, 3, 4)).resolves.toBeUndefined();
    await expect(k.atlasHudDrag()).resolves.toBeUndefined();
    await expect(k.atlasHudReset()).resolves.toBeUndefined();
  });
});
