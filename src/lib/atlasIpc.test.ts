// Typed wrappers over the `atlas_*` Tauri commands and the `atlas://*` event
// channels (backend: src-tauri/src/atlas/commands.rs, runtime.rs `UiEvent::to_json`, confirm.rs).
//
// Contract under test:
// - Every command wrapper resolves, never rejects. A refusal (a sentence of the backend, a missing command) is an
//   ordinary answer. Value-returning wrappers resolve `null` (confirm: `false`) on failure.
// - `atlasConfirmRespond` resolves a boolean (the backend's own bool); anything but `true` is `false`.
// - Results and event payloads are validated. A payload that is not exactly one of the known shapes (unknown
//   enum string, wrong type, missing field, wrong `type` for the channel, JSON that does not parse) is DROPPED:
//   the listener is not called and nothing throws. A string payload is parsed as JSON first.
// - Parsed events keep the wire field names (snake_case) and the `type` tag, so a valid payload is returned equal.
// Only the Tauri boundary (invoke / listen) is mocked.

import { describe, it, expect, beforeEach, vi } from "vitest";
import * as fc from "fast-check";

const mockInvoke = vi.fn();
const mockListen = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => mockInvoke(...a) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: (...a: unknown[]) => mockListen(...a) }));

import * as k from "./atlasIpc";

const STATUS = { availability: "running", state: "idle", voice: "connected", reason: null };
const POLICY = { allow: ["com.apple.mail"], deny: ["com.apple.Terminal"] };

interface Case {
  fn: string;
  cmd: string;
  /** Exact args object the command must receive (camelCase). undefined = no args (none or `{}`). */
  args?: Record<string, unknown>;
  call: () => Promise<unknown>;
  ok: unknown;
  /** What the wrapper resolves for `ok` (defaults to `ok`). */
  out?: unknown;
}

const CASES: Case[] = [
  { fn: "atlasGetStatus", cmd: "atlas_status", call: () => k.atlasGetStatus(), ok: STATUS },
  {
    fn: "atlasSetEnabled(true)",
    cmd: "atlas_set_enabled",
    args: { on: true },
    call: () => k.atlasSetEnabled(true),
    ok: STATUS,
  },
  {
    fn: "atlasSetEnabled(false)",
    cmd: "atlas_set_enabled",
    args: { on: false },
    call: () => k.atlasSetEnabled(false),
    ok: { ...STATUS, availability: "stopped", voice: "absent" },
  },
  {
    fn: "atlasConfirmRespond",
    cmd: "atlas_confirm_respond",
    args: { reqId: "a1b2c3d4e5f6-c1", decision: "once" },
    call: () => k.atlasConfirmRespond("a1b2c3d4e5f6-c1", "once"),
    ok: true,
  },
  { fn: "atlasStop", cmd: "atlas_stop", call: () => k.atlasStop(), ok: null, out: undefined },
  { fn: "atlasReset", cmd: "atlas_reset", call: () => k.atlasReset(), ok: null, out: undefined },
];

beforeEach(() => {
  mockInvoke.mockReset();
  mockListen.mockReset();
});

describe("atlasIpc commands: success", () => {
  it.each(CASES)("$fn invokes $cmd with the contract's argument names and resolves the result", async (c) => {
    mockInvoke.mockResolvedValue(c.ok);
    const out = await c.call();
    expect(out).toEqual("out" in c ? c.out : c.ok);
    expect(mockInvoke).toHaveBeenCalledTimes(1);
    expect(mockInvoke.mock.calls[0][0]).toBe(c.cmd);
    expect(mockInvoke.mock.calls[0][1] ?? {}).toEqual(c.args ?? {});
  });

  it.each(["once", "deny"] as const)("atlasConfirmRespond passes the decision %s through unchanged", async (d) => {
    mockInvoke.mockResolvedValue(true);
    await k.atlasConfirmRespond("req-1", d);
    expect(mockInvoke.mock.calls[0][1]).toEqual({ reqId: "req-1", decision: d });
  });
});

describe("atlasIpc commands: failure never throws", () => {
  const failures: [string, () => void][] = [
    ["rejects with an Error", () => mockInvoke.mockRejectedValue(new Error("boom"))],
    ["rejects with a bare string (a Tauri Err)", () => mockInvoke.mockRejectedValue("a refusal")],
    ["rejects as an unknown command (Rust not built yet)", () => mockInvoke.mockRejectedValue("command atlas_status not found")],
    [
      "throws synchronously",
      () =>
        mockInvoke.mockImplementation(() => {
          throw new Error("sync boom");
        }),
    ],
    ["rejects with undefined", () => mockInvoke.mockRejectedValue(undefined)],
  ];

  // Value-returning commands resolve null; the others have their own failure shapes, asserted further down.
  const NULLABLE = ["atlasGetStatus", "atlasSetEnabled(true)", "atlasSetEnabled(false)"];
  for (const c of CASES.filter((c) => NULLABLE.includes(c.fn))) {
    for (const [label, arm] of failures) {
      it(`${c.fn} -> null when invoke ${label}`, async () => {
        arm();
        await expect(c.call()).resolves.toBeNull();
      });
    }
  }

  for (const [label, arm] of failures) {
    it(`atlasConfirmRespond -> false when invoke ${label}`, async () => {
      arm();
      await expect(k.atlasConfirmRespond("r", "deny")).resolves.toBe(false);
    });
    it(`atlasStop and atlasReset resolve undefined when invoke ${label}`, async () => {
      arm();
      await expect(k.atlasStop()).resolves.toBeUndefined();
      await expect(k.atlasReset()).resolves.toBeUndefined();
    });
  }

});

describe("atlasIpc command results are validated", () => {
  const BAD_STATUS: [string, unknown][] = [
    ["null", null],
    ["a string", "running"],
    ["an array", []],
    ["an unknown availability", { ...STATUS, availability: "booting" }],
    ["an availability that the backend never sends", { ...STATUS, availability: "off" }],
    ["an unknown state", { ...STATUS, state: "dancing" }],
    ["an unknown voice", { ...STATUS, voice: "shouting" }],
    ["a numeric reason", { ...STATUS, reason: 7 }],
    ["a missing state", { availability: "running", voice: "connected", reason: null }],
    ["camelCase keys instead of the wire names", { Availability: "running", State: "idle", Voice: "connected", Reason: null }],
  ];
  it.each(BAD_STATUS)("atlasGetStatus and atlasSetEnabled -> null for a malformed status (%s)", async (_l, v) => {
    mockInvoke.mockResolvedValue(v);
    expect(await k.atlasGetStatus()).toBeNull();
    expect(await k.atlasSetEnabled(true)).toBeNull();
  });

  it.each(["unsupported", "needs_permission", "stopped", "running", "failed"])("status accepts availability %s", async (a) => {
    mockInvoke.mockResolvedValue({ ...STATUS, availability: a, reason: "why" });
    expect(await k.atlasGetStatus()).toEqual({ ...STATUS, availability: a, reason: "why" });
  });

  it.each(["idle", "listening", "thinking", "acting", "confirming", "paused", "killed", "needs_permission"])("status accepts state %s", async (s) => {
    mockInvoke.mockResolvedValue({ ...STATUS, state: s });
    expect(await k.atlasGetStatus()).toEqual({ ...STATUS, state: s });
  });

  it.each(["absent", "connected"])("status accepts voice %s", async (v) => {
    mockInvoke.mockResolvedValue({ ...STATUS, voice: v });
    expect(await k.atlasGetStatus()).toEqual({ ...STATUS, voice: v });
  });

  it.each(["untrusted", "incompatible", "open", ""])("status refuses voice %j, which the backend does not know", async (v) => {
    mockInvoke.mockResolvedValue({ ...STATUS, voice: v });
    expect(await k.atlasGetStatus()).toBeNull();
  });

  it.each([
    ["null", null],
    ["a string", "allow"],
    ["allow is not an array", { allow: "com.a", deny: [] }],
    ["a non-string entry", { allow: [1], deny: [] }],
    ["a missing deny", { allow: [] }],
  ])("parsePolicy -> null for malformed rules (%s)", (_l, v) => expect(k.parsePolicy(v)).toBeNull());

  it("parsePolicy keeps good rules", () => expect(k.parsePolicy(POLICY)).toEqual(POLICY));

  it.each([
    [false, false],
    ["true", false],
    [1, false],
    [null, false],
    [undefined, false],
    [true, true],
  ])("atlasConfirmRespond resolves true only for the boolean true (got %j)", async (raw, want) => {
    mockInvoke.mockResolvedValue(raw);
    expect(await k.atlasConfirmRespond("r", "once")).toBe(want);
  });
});

// ---- events -----------------------------------------------------------------------------------------------

const STATE_EV = { type: "state", state: "listening", voice: "connected", reason: null };
const TRANSCRIPT_EV = { type: "transcript", session: 7, text: "click reply", stage: "partial" };
const NOT_UNDERSTOOD_EV = { type: "not_understood", text: "frobnicate the widget", ambiguous: false };
const RECEIPT_EV = {
  type: "receipt",
  action_id: 12,
  epoch: 3,
  disposition: "delivered_verified",
  retry_safe: false,
  reason: null,
  ms: 140,
};
const CONFIRM_EV = {
  type: "confirm",
  id: "a1b2c3d4e5f6-c1",
  summary: 'Press "Send"',
  app: "Mail",
  reason: "lexicon",
  detail: "send",
  expires_at_ms: 1_800_000_030_000,
};
const CONFIRM_CLOSED_EV = { type: "confirm_closed", id: "a1b2c3d4e5f6-c1", outcome: "denied" };

interface Channel {
  name: string;
  event: string;
  subscribe: (cb: (e: never) => void) => Promise<(() => void) | null>;
  valid: Record<string, unknown>[];
  /** Payloads that look close but must be dropped. */
  invalid: [string, unknown][];
  /** Valid payloads of ANOTHER channel: dropped here. */
  foreign: Record<string, unknown>[];
}

const CHANNELS: Channel[] = [
  {
    name: "onAtlasState",
    event: "atlas://state",
    subscribe: (cb) => k.onAtlasState(cb as never),
    valid: [
      STATE_EV,
      { ...STATE_EV, state: "needs_permission", voice: "absent", reason: "Accessibility is not granted" },
      { ...STATE_EV, state: "killed", reason: "esc esc" },
    ],
    invalid: [
      ["an unknown state", { ...STATE_EV, state: "sleeping" }],
      ["an unknown voice", { ...STATE_EV, voice: "yelling" }],
      ["a numeric reason", { ...STATE_EV, reason: 3 }],
      ["a missing state", { type: "state", voice: "connected", reason: null }],
      ["an upper-case state", { ...STATE_EV, state: "Idle" }],
      ["a wrong type tag", { ...STATE_EV, type: "status" }],
      ["no type tag", { state: "idle", voice: "absent", reason: null }],
    ],
    foreign: [TRANSCRIPT_EV, RECEIPT_EV, CONFIRM_EV],
  },
  {
    name: "onAtlasTranscript",
    event: "atlas://transcript",
    subscribe: (cb) => k.onAtlasTranscript(cb as never),
    valid: [
      TRANSCRIPT_EV,
      { ...TRANSCRIPT_EV, stage: "final" },
      { ...TRANSCRIPT_EV, session: null, stage: "typed" },
      { ...TRANSCRIPT_EV, text: "" },
      { ...TRANSCRIPT_EV, text: "öffne Café 🙂 <b>x</b>" },
      NOT_UNDERSTOOD_EV,
      { ...NOT_UNDERSTOOD_EV, ambiguous: true },
    ],
    invalid: [
      ["an unknown stage", { ...TRANSCRIPT_EV, stage: "interim" }],
      ["a string session", { ...TRANSCRIPT_EV, session: "7" }],
      ["a non-string text", { ...TRANSCRIPT_EV, text: 5 }],
      ["a missing text", { type: "transcript", session: 1, stage: "final" }],
      ["a non-boolean ambiguous", { ...NOT_UNDERSTOOD_EV, ambiguous: "yes" }],
      ["a not_understood without text", { type: "not_understood", ambiguous: true }],
      ["a wrong type tag", { ...TRANSCRIPT_EV, type: "speech" }],
    ],
    foreign: [STATE_EV, RECEIPT_EV, CONFIRM_EV, CONFIRM_CLOSED_EV],
  },
  {
    name: "onAtlasReceipt",
    event: "atlas://receipt",
    subscribe: (cb) => k.onAtlasReceipt(cb as never),
    valid: [
      RECEIPT_EV,
      { ...RECEIPT_EV, disposition: "delivered_unverified", reason: "no evidence in 500 ms" },
      { ...RECEIPT_EV, disposition: "not_delivered", retry_safe: true, reason: "stale_target" },
    ],
    invalid: [
      ["an unknown disposition", { ...RECEIPT_EV, disposition: "delivered" }],
      ["a camelCase disposition", { ...RECEIPT_EV, disposition: "deliveredVerified" }],
      ["a string action_id", { ...RECEIPT_EV, action_id: "12" }],
      ["a string ms", { ...RECEIPT_EV, ms: "140" }],
      ["a non-boolean retry_safe", { ...RECEIPT_EV, retry_safe: 0 }],
      ["a numeric reason", { ...RECEIPT_EV, reason: 4 }],
      ["a missing epoch", { type: "receipt", action_id: 1, disposition: "not_delivered", retry_safe: false, reason: null, ms: 1 }],
      ["a wrong type tag", { ...RECEIPT_EV, type: "confirm" }],
    ],
    foreign: [STATE_EV, TRANSCRIPT_EV, CONFIRM_EV],
  },
  {
    name: "onAtlasConfirm",
    event: "atlas://confirm",
    subscribe: (cb) => k.onAtlasConfirm(cb as never),
    valid: [
      CONFIRM_EV,
      { ...CONFIRM_EV, detail: null, reason: "command" },
      CONFIRM_CLOSED_EV,
      { ...CONFIRM_CLOSED_EV, outcome: "approved" },
      { ...CONFIRM_CLOSED_EV, outcome: "expired" },
      { ...CONFIRM_CLOSED_EV, outcome: "cancelled" },
    ],
    invalid: [
      ["an empty id", { ...CONFIRM_EV, id: "" }],
      ["a missing id", { type: "confirm", summary: "x", app: "Mail", reason: "lexicon", detail: null, expires_at_ms: 1 }],
      ["a non-string summary", { ...CONFIRM_EV, summary: { html: "<b>" } }],
      ["a string expires_at_ms", { ...CONFIRM_EV, expires_at_ms: "1800000030000" }],
      ["a negative expires_at_ms", { ...CONFIRM_EV, expires_at_ms: -1 }],
      ["a numeric detail", { ...CONFIRM_EV, detail: 9 }],
      ["a confirm_closed with an unknown outcome", { ...CONFIRM_CLOSED_EV, outcome: "timeout" }],
      ["a confirm_closed with an empty id", { ...CONFIRM_CLOSED_EV, id: "" }],
      ["a confirm_closed without outcome", { type: "confirm_closed", id: "x" }],
    ],
    foreign: [STATE_EV, TRANSCRIPT_EV, RECEIPT_EV, NOT_UNDERSTOOD_EV],
  },
];

describe.each(CHANNELS)("$name ($event)", (ch) => {
  let handler: ((e: { payload: unknown }) => void) | null;
  let unlisten: ReturnType<typeof vi.fn>;
  let got: unknown[];

  beforeEach(() => {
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
    off?.();
    expect(unlisten).toHaveBeenCalledTimes(1);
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

  it.each([
    ["malformed JSON", "{not json"],
    ["a truncated JSON object", '{"type":"state","state":"idle"'],
    ["an empty string", ""],
    ["JSON null", "null"],
    ["the literal null", null],
    ["undefined", undefined],
    ["a number", 42],
    ["an array", [ch.valid[0]]],
    ["a JSON array string", JSON.stringify([ch.valid[0]])],
    ["a boolean", true],
  ])("drops %s safely", async (_l, payload) => {
    await ch.subscribe((e) => got.push(e));
    expect(() => fire(payload)).not.toThrow();
    expect(got).toEqual([]);
  });

  it("a bad payload does not stop later good ones", async () => {
    await ch.subscribe((e) => got.push(e));
    fire("{oops");
    fire(ch.valid[0]);
    fire(42);
    fire(ch.valid[0]);
    expect(got).toEqual([ch.valid[0], ch.valid[0]]);
  });

  it("resolves null (never rejects) when events are unavailable", async () => {
    mockListen.mockRejectedValue(new Error("no event system"));
    await expect(ch.subscribe(() => {})).resolves.toBeNull();
    mockListen.mockImplementation(() => {
      throw new Error("sync listen failure");
    });
    await expect(ch.subscribe(() => {})).resolves.toBeNull();
  });

  it("property: arbitrary payloads never throw and only ever deliver an object with a string type tag", async () => {
    await ch.subscribe((e) => got.push(e));
    fc.assert(
      fc.property(fc.oneof(fc.anything(), fc.string(), fc.json()), (payload) => {
        got.length = 0;
        fire(payload);
        for (const e of got) {
          expect(typeof (e as { type?: unknown }).type).toBe("string");
        }
      }),
      { numRuns: 300 },
    );
  });
});

describe("the listeners are independent", () => {
  it("each subscribes to its own event name; together they cover state, transcript, receipt, confirm", async () => {
    mockListen.mockResolvedValue(() => {});
    await k.onAtlasState(() => {});
    await k.onAtlasTranscript(() => {});
    await k.onAtlasReceipt(() => {});
    await k.onAtlasConfirm(() => {});
    expect(mockListen.mock.calls.map((c) => c[0])).toEqual([
      "atlas://state",
      "atlas://transcript",
      "atlas://receipt",
      "atlas://confirm",
    ]);
  });
});
