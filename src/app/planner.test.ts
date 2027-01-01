import { describe, expect, it } from "vitest";
import type { Provider } from "../lib/appIpc";
import { fresh, settled } from "../../dev/fakeBackend";
import { issues, type Known } from "./issues";
import { goesTo, modelName, plannerKind, plannerModel, plannerProblem, plannerReady } from "./planner";

const provider = (p: Partial<Provider>): Provider => ({ preset: "openai", base_url: "https://api.openai.com/v1", model: "m", has_key: true, key_error: null, ...p });
const at = (base_url: string) => provider({ preset: "custom", base_url });

describe("where requests go", () => {
  it.each([
    ["claude:sonnet", null, /^Anthropic/],
    ["chatgpt:default", null, /^OpenAI/],
    ["api:m", provider({ preset: "openrouter" }), /^OpenRouter$/],
    ["api:m", at("https://ai.example.com/v1"), /^ai\.example\.com$/],
  ] as const)("%s names who gets them", (planner, p, who) => expect(goesTo(planner, p)).toMatch(who));

  it("claims that all stays here only when it does", () => {
    expect(goesTo("none", null)).toBeNull();
    expect(goesTo("local:m", null, "http://localhost:1234/v1")).toBeNull();
    expect(goesTo("api:m", at("http://127.0.0.1:8080/v1"))).toBeNull();
    expect(goesTo("local:m", null, "http://192.0.2.7:1234/v1")).not.toBeNull();
    expect(goesTo("local:m", null, "http://localhost.example.com/v1")).not.toBeNull();
    expect(goesTo("local:m", null)).not.toBeNull();
    expect(goesTo("api:m", null)).not.toBeNull();
  });
});

it("reads planner values, also model names with a colon", () => {
  expect(plannerKind("local:qwen:8b")).toBe("local");
  expect(plannerModel("local:qwen:8b")).toBe("qwen:8b");
  expect([plannerKind("none"), plannerKind("else:x"), plannerKind("")]).toEqual(["none", null, null]);
});

it("finds what keeps a planner from working, and does not guess", () => {
  const cli = settled().claude;
  expect(plannerProblem("claude:sonnet", null, { ...cli, installed: false })).toMatch(/not installed/);
  expect(plannerProblem("chatgpt:default", null, { ...cli, signed_in: false })).toMatch(/not signed in to Codex/);
  expect(plannerProblem("claude:sonnet", null, { ...cli, signed_in: null })).toBeNull();
  expect(plannerProblem("claude:sonnet", null, null)).toBeNull();
  const codex = { ...settled().codex, version: "0.181.0", signed_in: true };
  expect(plannerProblem("chatgpt:default", null, { ...codex, supported: false })).toMatch(/0\.181\.0.*0\.180\.0/);
  expect(plannerProblem("chatgpt:default", null, { ...codex, version: null, supported: false, checked_version: null })).toMatch(/Codex/);
  for (const supported of [true, null]) expect(plannerProblem("chatgpt:default", null, { ...codex, supported })).toBeNull();
  expect(plannerProblem("api:m", provider({ has_key: false }), null)).toMatch(/No API key/);
  const locked = "The Keychain could not be read.";
  expect(plannerProblem("api:m", provider({ has_key: false, key_error: locked }), null)).toBe(locked);
  expect(plannerProblem("claude:sonnet", provider({ has_key: false, key_error: locked }), null)).toBeNull();
  expect(plannerProblem("api:m", { ...at("http://localhost:1/v1"), has_key: false }, null)).toBeNull();
});

it("knows when a planner can work now, and when that cannot be told yet", () => {
  const { claude, model } = settled();
  expect(plannerReady("claude:sonnet", null, claude, null)).toBe(true);
  expect(plannerReady("claude:sonnet", null, { ...claude, installed: false }, null)).toBe(false);
  expect(plannerReady("claude:sonnet", null, null, null)).toBeNull();
  expect([plannerReady("none", null, null, model), plannerReady("none", null, null, fresh().model), plannerReady("none", null, null, null)]).toEqual([true, false, null]);
  expect(plannerReady("api:m", provider({ has_key: false }), null, null)).toBe(false);
  expect(plannerReady("else:x", null, null, null)).toBeNull();
});

it("names a model as a person would", () => {
  expect(["claude:claude-opus-5-6", "claude:sonnet", "claude:opus", "claude:claude-made-up", "chatgpt:default", "chatgpt:some-model"].map(modelName)).toEqual(["Opus 5.6", "Sonnet", "Opus", "claude-made-up", "the one that Codex chooses", "some-model"]);
});

describe("what Home warns about", () => {
  const known = (f = settled()): Known => ({ permissions: f.permissions, voice: f.voice, planner: f.planner.planner, provider: f.provider, probe: f.claude, model: f.model, policyError: null, macos: f.info.macos });
  const ids = (k: Known) => issues(k).map((i) => i.id);

  it("nothing when all is set up, and nothing that is not known yet", () => {
    expect(ids(known())).toEqual([]);
    expect(ids({ permissions: null, voice: null, planner: null, provider: null, probe: null, model: null, policyError: null, macos: "" })).toEqual([]);
  });

  it("the speech model and the microphone first, what can wait last", () => {
    const all = issues(known(fresh()));
    expect(all.map((i) => i.id)).toEqual(["speech", "microphone", "accessibility", "nothing", "screen"]);
    expect(all.filter((i) => i.blocks).map((i) => i.id)).toEqual(["speech", "microphone", "accessibility", "nothing"]);
  });

  it("names the permission as the person's macOS does", () => {
    const detail = (macos: string) => issues({ ...known(fresh()), macos }).find((i) => i.id === "accessibility")?.detail;
    expect(detail("15.5")).toBe("It has no permission for Accessibility.");
    expect(detail("27.3")).toBe("It has no permission for System & App Protection Override.");
  });

  it("rules that cannot be read before all else, with the backend's sentence", () => {
    const [first] = issues({ ...known(fresh()), policyError: "Your app rules cannot be read." });
    expect(first).toMatchObject({ id: "rules", page: "apps", detail: "Your app rules cannot be read.", blocks: true });
  });

  it("no planner and no fast model leaves nothing to think with", () => {
    expect(ids({ ...known(), planner: "none" })).toEqual([]);
    expect(ids({ ...known(), planner: "none", model: fresh().model })).toEqual(["nothing"]);
  });

  it("nothing about a fast model that cannot run on this Mac", () => {
    expect(ids({ ...known(), model: { ...fresh().model, state: "unsupported" } })).toEqual([]);
  });
});
