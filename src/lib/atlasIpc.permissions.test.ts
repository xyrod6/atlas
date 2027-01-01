// the two commands the permission card calls (backend: commands.rs `atlas_permissions` and
// `atlas_open_privacy`). Same rules as the rest of atlasIpc: arguments by name, a reply that does not
// have the exact shape is dropped (null / false), and nothing ever rejects.

import { describe, it, expect, beforeEach, vi } from "vitest";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => mockInvoke(...a) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

import * as k from "./atlasIpc";

beforeEach(() => {
  mockInvoke.mockReset();
  mockInvoke.mockResolvedValue(null);
});

describe("atlasPermissions", () => {
  it("calls its command with no arguments and returns the two flags", async () => {
    mockInvoke.mockResolvedValue({ accessibility: true, screen_recording: false });
    await expect(k.atlasPermissions()).resolves.toEqual({ accessibility: true, screen_recording: false });
    expect(mockInvoke).toHaveBeenCalledTimes(1);
    expect(mockInvoke.mock.calls[0][0]).toBe("atlas_permissions");
    expect(mockInvoke.mock.calls[0][1] ?? {}).toEqual({});
  });

  it.each([
    ["null", null],
    ["a string", "granted"],
    ["a number", 1],
    ["an array", [true, true]],
    ["a missing field", { accessibility: true }],
    ["the other missing field", { screen_recording: true }],
    ["a non-boolean flag", { accessibility: "yes", screen_recording: true }],
    ["a numeric flag", { accessibility: 1, screen_recording: 0 }],
    ["null flags", { accessibility: null, screen_recording: null }],
  ])("a reply that is %s is dropped to null", async (_l, reply) => {
    mockInvoke.mockResolvedValue(reply);
    await expect(k.atlasPermissions()).resolves.toBeNull();
  });

  it("keeps only the two known fields", async () => {
    mockInvoke.mockResolvedValue({ accessibility: false, screen_recording: false, microphone: true });
    await expect(k.atlasPermissions()).resolves.toEqual({ accessibility: false, screen_recording: false });
  });

  it("resolves null and does not reject when the backend refuses or the command is missing", async () => {
    mockInvoke.mockRejectedValue("Atlas is off");
    await expect(k.atlasPermissions()).resolves.toBeNull();
    mockInvoke.mockRejectedValue(new Error("command atlas_permissions not found"));
    await expect(k.atlasPermissions()).resolves.toBeNull();
  });
});

describe("atlasOpenPrivacy", () => {
  it.each(["accessibility", "screen_recording"] as const)("sends the pane %s by name", async (pane) => {
    mockInvoke.mockResolvedValue(null);
    await expect(k.atlasOpenPrivacy(pane)).resolves.toBe(true);
    expect(mockInvoke).toHaveBeenCalledTimes(1);
    expect(mockInvoke).toHaveBeenCalledWith("atlas_open_privacy", { pane });
  });

  it("is false, not a rejection, when the backend refuses (an unknown pane or a failed open)", async () => {
    mockInvoke.mockRejectedValue("unknown privacy pane");
    await expect(k.atlasOpenPrivacy("accessibility")).resolves.toBe(false);
    mockInvoke.mockRejectedValue(new Error("no such command"));
    await expect(k.atlasOpenPrivacy("screen_recording")).resolves.toBe(false);
  });

  it("makes exactly one call per open", async () => {
    await k.atlasOpenPrivacy("accessibility");
    await k.atlasOpenPrivacy("screen_recording");
    expect(mockInvoke).toHaveBeenCalledTimes(2);
  });
});
