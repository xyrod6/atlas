import { describe, expect, it } from "vitest";
import type { AtlasReceiptEvent, AtlasUiState } from "../lib/atlasIpc";
import { EMPTY, reduce, type ActivityEvent } from "./activity";

const heard = (text: string, stage: "partial" | "final" = "final", session: number | null = 1) => ({ type: "transcript", session, text, stage }) as const;
const state = (s: AtlasUiState) => ({ type: "state", state: s, voice: "absent", reason: null }) as const;
const say = (text: string, kind: "say" | "ask" | "error" = "say") => ({ type: "say", text, kind }) as const;
const receipt = (disposition: AtlasReceiptEvent["disposition"], reason: string | null = null) => ({ type: "receipt", action_id: 1, epoch: 1, disposition, retry_safe: false, reason, ms: 5 }) as const;
const play = (...events: ActivityEvent["e"][]) => events.reduce((s, e, i) => reduce(s, { at: i, e }), EMPTY);
const newest = (...events: ActivityEvent["e"][]) => play(...events).requests[0];

describe("the requests of this session", () => {
  it("shows the words while they are heard, then the request", () => {
    expect(play(heard("open no", "partial"))).toMatchObject({ hearing: "open no", requests: [] });
    expect(play(heard("open no", "partial"), heard("open Notes"))).toMatchObject({ hearing: "", requests: [{ text: "open Notes", outcome: null }] });
  });

  it("ends well with what Atlas said", () => {
    expect(newest(heard("open Notes"), state("thinking"), say("Notes is open."), state("idle"))).toMatchObject({ outcome: "ok", said: "Notes is open." });
  });

  it("ends with the last receipt when nothing was said", () => {
    expect(newest(heard("a"), state("acting"), receipt("delivered_verified"), state("idle"))).toMatchObject({ outcome: "ok" });
    expect(newest(heard("a"), state("acting"), receipt("delivered_unverified"), state("idle"))).toMatchObject({ outcome: "unsure" });
    expect(newest(heard("a"), state("acting"), receipt("not_delivered"), state("idle"))).toMatchObject({ outcome: "fail" });
  });

  it("is still under way while it waits for a moment on the screen", () => {
    expect(newest(heard("a"), state("waiting"), say("I’ll do it then."))).toMatchObject({ outcome: null, said: "I’ll do it then." });
  });

  it("does not call an error a success", () => {
    expect(newest(heard("a"), state("thinking"), say("I can’t find it.", "error"), state("idle"))).toMatchObject({ outcome: "fail", said: "I can’t find it." });
    expect(newest(heard("a"), { type: "not_understood", text: "a", ambiguous: false })).toMatchObject({ outcome: "fail" });
  });

  it("keeps a line that belongs to no request, until the next one", () => {
    expect(play(say("I can’t hear you.", "error")).line).toEqual({ text: "I can’t hear you.", failed: true });
    expect(play(say("Which one?", "ask"), heard("a")).line).toBeNull();
    expect(play(heard("a"), state("thinking"), say("b")).line).toBeNull();
    // The same words a second time say nothing new.
    expect(play(heard("a"), say("b"), say("b")).line).toBeNull();
    expect(play(heard("a"), say("b"), say("c")).line).toEqual({ text: "c", failed: false });
  });

  it("marks a stopped request, and one that a new request replaces", () => {
    expect(newest(heard("a"), state("acting"), state("killed"))).toMatchObject({ outcome: "stopped" });
    expect(play(heard("a"), state("acting"), heard("b")).requests).toMatchObject([
      { text: "b", outcome: null },
      { text: "a", outcome: "stopped" },
    ]);
  });

  it("leaves out Atlas' own lines and silence, and keeps the newest 30", () => {
    expect(play(heard("Done", "final", null), heard("  ")).requests).toEqual([]);
    const many = play(...Array.from({ length: 40 }, (_, i) => heard(`r${i}`))).requests;
    expect([many.length, many[0].text]).toEqual([30, "r39"]);
  });
});
