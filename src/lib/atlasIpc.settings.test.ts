import { describe, it, expect, beforeEach, vi } from "vitest";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => mockInvoke(...a) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

import * as a from "./appIpc";
import * as k from "./atlasIpc";

beforeEach(() => {
  mockInvoke.mockReset();
  mockInvoke.mockResolvedValue(null);
});

describe("atlasSettingsGet", () => {
  it("calls its command with no arguments and returns the two settings", async () => {
    mockInvoke.mockResolvedValue({ name_required: true, sounds: false });
    await expect(k.atlasSettingsGet()).resolves.toEqual({ name_required: true, sounds: false });
    expect(mockInvoke).toHaveBeenCalledTimes(1);
    expect(mockInvoke.mock.calls[0][0]).toBe("atlas_settings_get");
    expect(mockInvoke.mock.calls[0][1] ?? {}).toEqual({});
  });

  it.each([
    ["null", null],
    ["a string", "on"],
    ["a number", 1],
    ["an array", [true, true]],
    ["a missing field", { name_required: true }],
    ["the other missing field", { sounds: true }],
    ["a non-boolean flag", { name_required: "yes", sounds: true }],
    ["a numeric flag", { name_required: 1, sounds: 0 }],
    ["null flags", { name_required: null, sounds: null }],
  ])("a reply that is %s is dropped to null", async (_l, reply) => {
    mockInvoke.mockResolvedValue(reply);
    await expect(k.atlasSettingsGet()).resolves.toBeNull();
  });

  it("keeps only the two known fields", async () => {
    mockInvoke.mockResolvedValue({ name_required: false, sounds: true, planner: "claude:haiku" });
    await expect(k.atlasSettingsGet()).resolves.toEqual({ name_required: false, sounds: true });
  });

  it("resolves null and does not reject when the backend refuses or the command is missing", async () => {
    mockInvoke.mockRejectedValue("Atlas is off");
    await expect(k.atlasSettingsGet()).resolves.toBeNull();
    mockInvoke.mockRejectedValue(new Error("command atlas_settings_get not found"));
    await expect(k.atlasSettingsGet()).resolves.toBeNull();
  });
});

describe("atlasSettingsSet", () => {
  it("sends only the keys it is given, by name, and returns the settings now in force", async () => {
    mockInvoke.mockResolvedValue({ name_required: true, sounds: true });
    await expect(k.atlasSettingsSet({ name_required: true })).resolves.toEqual({ name_required: true, sounds: true });
    expect(mockInvoke).toHaveBeenCalledTimes(1);
    expect(mockInvoke).toHaveBeenCalledWith("atlas_settings_set", { patch: { name_required: true } });
  });

  it("sends both keys when it is given both", async () => {
    mockInvoke.mockResolvedValue({ name_required: false, sounds: false });
    await k.atlasSettingsSet({ name_required: false, sounds: false });
    expect(mockInvoke).toHaveBeenCalledWith("atlas_settings_set", { patch: { name_required: false, sounds: false } });
  });

  it.each([
    ["null", null],
    ["a missing field", { sounds: true }],
    ["a non-boolean flag", { name_required: "true", sounds: true }],
    ["an array", []],
  ])("a reply that is %s is dropped to null", async (_l, reply) => {
    mockInvoke.mockResolvedValue(reply);
    await expect(k.atlasSettingsSet({ sounds: true })).resolves.toBeNull();
  });

  it("is null, not a rejection, when the backend refuses", async () => {
    mockInvoke.mockRejectedValue("settings file is not valid JSON");
    await expect(k.atlasSettingsSet({ sounds: false })).resolves.toBeNull();
    mockInvoke.mockRejectedValue(new Error("no such command"));
    await expect(k.atlasSettingsSet({ sounds: false })).resolves.toBeNull();
  });
});

describe("atlasPlannerGet", () => {
  it("calls its command with no arguments and returns the planner and effort", async () => {
    mockInvoke.mockResolvedValue({ planner: "claude:haiku", effort: "high" });
    await expect(k.atlasPlannerGet()).resolves.toEqual({ planner: "claude:haiku", effort: "high" });
    expect(mockInvoke).toHaveBeenCalledTimes(1);
    expect(mockInvoke.mock.calls[0][0]).toBe("atlas_planner_get");
    expect(mockInvoke.mock.calls[0][1] ?? {}).toEqual({});
  });

  it.each([
    ["null", null],
    ["a string", "claude:haiku"],
    ["a number", 1],
    ["an array", ["claude:haiku"]],
    ["a missing field", {}],
    ["a non-string planner", { planner: 1, effort: "low" }],
    ["a null planner", { planner: null, effort: "low" }],
    ["a missing effort", { planner: "claude:haiku" }],
    ["a non-string effort", { planner: "claude:haiku", effort: 1 }],
    ["a null effort", { planner: "claude:haiku", effort: null }],
  ])("a reply that is %s is dropped to null", async (_l, reply) => {
    mockInvoke.mockResolvedValue(reply);
    await expect(k.atlasPlannerGet()).resolves.toBeNull();
  });

  it("resolves null and does not reject when the backend refuses or the command is missing", async () => {
    mockInvoke.mockRejectedValue("the settings file is not valid JSON");
    await expect(k.atlasPlannerGet()).resolves.toBeNull();
    mockInvoke.mockRejectedValue(new Error("command atlas_planner_get not found"));
    await expect(k.atlasPlannerGet()).resolves.toBeNull();
  });
});

describe("plannerChoose", () => {
  const setting = { planner: "claude:haiku", effort: "low" };

  it.each([
    ["the planner alone", () => a.plannerChoose("claude:haiku"), { planner: "claude:haiku" }],
    ["the address of a local one", () => a.plannerChoose("local:m", { localUrl: "http://127.0.0.1:9000/v1" }), { planner: "local:m", localUrl: "http://127.0.0.1:9000/v1" }],
    ["the effort", () => a.plannerChoose("claude:sonnet", { effort: "high" }), { planner: "claude:sonnet", effort: "high" }],
  ])("sends %s and nothing else, and returns what is now in force", async (_l, call, args) => {
    mockInvoke.mockResolvedValue({ ...setting, local_url: null });
    await expect(call()).resolves.toEqual({ ok: true, value: setting });
    expect(mockInvoke.mock.calls).toEqual([["atlas_planner_set", args]]);
  });

  it("keeps the address that the backend has", async () => {
    mockInvoke.mockResolvedValue({ ...setting, local_url: "http://127.0.0.1:9000/v1" });
    await expect(a.plannerChoose("claude:haiku")).resolves.toEqual({ ok: true, value: { ...setting, local_url: "http://127.0.0.1:9000/v1" } });
  });

  it("gives the backend's reason when it refuses, and refuses a reply it does not know", async () => {
    mockInvoke.mockRejectedValue("no API key is saved");
    await expect(a.plannerChoose("api:some-model")).resolves.toEqual({ ok: false, error: "no API key is saved" });
    for (const reply of [null, "claude:haiku", {}, { planner: 1, effort: "low" }, { planner: "claude:haiku", effort: null }]) {
      mockInvoke.mockResolvedValue(reply);
      await expect(a.plannerChoose("claude:haiku")).resolves.toMatchObject({ ok: false });
    }
  });
});

describe("what the setup is told", () => {
  it("reads why the Keychain gave no key, and takes a provider without that", async () => {
    const provider = { preset: "openai", base_url: "https://api.openai.com/v1", model: "m", has_key: false };
    mockInvoke.mockResolvedValue({ ...provider, key_error: "locked" });
    await expect(a.providerGet()).resolves.toEqual({ ok: true, value: { ...provider, key_error: "locked" } });
    mockInvoke.mockResolvedValue(provider);
    await expect(a.providerGet()).resolves.toEqual({ ok: true, value: { ...provider, key_error: null } });
  });

  it("reads which Codex was checked, and takes a probe without that", async () => {
    const probe = { installed: true, path: "/usr/local/bin/codex", version: "0.181.0", signed_in: true };
    mockInvoke.mockResolvedValue({ ...probe, supported: false, checked_version: "0.180.0" });
    await expect(a.cliProbe("codex")).resolves.toEqual({ ok: true, value: { ...probe, supported: false, checked_version: "0.180.0" } });
    mockInvoke.mockResolvedValue(probe);
    await expect(a.cliProbe("codex")).resolves.toEqual({ ok: true, value: { ...probe, supported: null, checked_version: null } });
  });

  it("reads the space that a download needs, and takes a status without that", async () => {
    const status = { state: "absent", step: null, done_bytes: 0, total_bytes: 10, free_bytes: 5, error: null, version: null, other_model: null };
    mockInvoke.mockResolvedValue({ ...status, need_bytes: 20 });
    await expect(a.modelStatus()).resolves.toEqual({ ok: true, value: { ...status, need_bytes: 20 } });
    mockInvoke.mockResolvedValue(status);
    await expect(a.modelStatus()).resolves.toEqual({ ok: true, value: { ...status, need_bytes: null } });
  });

  it("reads the person's own model, and takes a status without one", async () => {
    const own = async (other_model: unknown) => {
      mockInvoke.mockResolvedValue({ state: "ready", other_model });
      const r = await a.modelStatus();
      return r.ok ? r.value.other_model : r.error;
    };
    expect(await own({ folder: "/Users/dev/m", problem: null })).toEqual({ folder: "/Users/dev/m", problem: null });
    expect(await own({ folder: "/Users/dev/m", problem: "No config.json." })).toEqual({ folder: "/Users/dev/m", problem: "No config.json." });
    for (const none of [null, undefined, "x", {}, { folder: 1, problem: null }]) expect(await own(none)).toBeNull();
  });
});
