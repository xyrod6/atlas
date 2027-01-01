// `pnpm dev:mock`: the main window in a normal browser with a made-up backend. `?as=` picks a scene, `window.fake`
// moves things on by hand, for example `fake.setModel({ state: "ready" })`.
import { clearMocks } from "@tauri-apps/api/mocks";
import { fresh, MODEL_BYTES, settled, startFake, VOICE_BYTES, type Backend, type Fake } from "./fakeBackend";

const asked = new URLSearchParams(location.search);
const as = asked.get("as") ?? "settled";
const step = asked.get("step");
localStorage.clear();
if (step) localStorage.setItem("atlas.setup.step", step);

/** Everything that is set up, in the middle of the first start. */
const during = (change: (f: Fake) => void): Fake => {
  const f = settled();
  f.info.onboarding_done = false;
  change(f);
  return f;
};
const SCENES: Record<string, () => Fake> = {
  fresh,
  settled,
  setup: () => during(() => {}),
  "signed-out": () => during((f) => (f.claude = { ...f.claude, signed_in: false })),
  "no-claude": () => during((f) => (f.claude = fresh().claude)),
  "codex-new": () => during((f) => ((f.planner.planner = "chatgpt:default"), (f.codex = { ...f.codex, version: "0.181.0", supported: false }))),
  api: () => during((f) => ((f.planner.planner = "api:some-model"), (f.provider = { ...f.provider, model: "some-model", has_key: true }))),
  "api-fails": () => during((f) => ((f.planner.planner = "api:some-model"), (f.provider = { ...f.provider, model: "some-model", has_key: true }), (f.test = { ok: false, ms: null, error: "The service did not accept the key. Check that it is complete." }))),
  local: () => during((f) => (f.planner = { ...f.planner, planner: "local:some-model", local_url: "http://localhost:11434/v1" })),
  none: () => during((f) => ((f.planner.planner = "none"), (f.model = fresh().model))),
  "not-started": () => during((f) => (f.status = { ...f.status, availability: "failed", reason: "cannot start the Atlas thread" })),
  "screen-asks": () => during((f) => (f.screen = new Promise(() => {}))),
  "screen-declined": () => during((f) => (f.screen = { ok: false, error: "declined" })),
  "voice-absent": () => during((f) => (f.voice = { ...fresh().voice, microphone: "granted" })),
  "voice-loading": () => during((f) => (f.voice = { ...f.voice, state: "installing", step: "model", done_bytes: 0.2 * VOICE_BYTES })),
  "voice-denied": () => during((f) => (f.voice = { ...f.voice, microphone: "denied" })),
  "model-absent": () => during((f) => (f.model = fresh().model)),
  "model-loading": () => during((f) => (f.model = { ...f.model, state: "installing", step: "model", done_bytes: 0.35 * MODEL_BYTES })),
  "model-python": () => during((f) => (f.model = { ...fresh().model, state: "installing", step: "python" })),
  "model-offline": () => during((f) => (f.model = { ...fresh().model, state: "failed", error: "The download needs an internet connection." })),
  "model-failed": () => during((f) => (f.model = { ...f.model, state: "failed", done_bytes: 0.6 * MODEL_BYTES, error: "The connection was lost. What is here already is kept." })),
  "model-full": () => during((f) => (f.model = { ...fresh().model, free_bytes: 1.1e9 })),
  broken: () => {
    const f = settled();
    f.voice = { ...fresh().voice, microphone: "denied" };
    f.permissions.screen_recording = false;
    f.claude = { ...f.claude, signed_in: false };
    f.model = fresh().model;
    return f;
  },
  rules: () => {
    const f = settled();
    f.policy = { allow: ["com.apple.Notes"], deny: ["com.1password.1password", "com.example.bank"] };
    return f;
  },
  "rules-damaged": () => {
    const f = settled();
    const sentence = "Your app rules (atlas-apps.json) cannot be read, so Atlas will not act in any app. Repair or delete that file in Atlas' data folder.";
    f.refuse.atlas_policy_get = sentence;
    f.status = { ...f.status, availability: "failed", reason: sentence };
    return f;
  },
  always: () => {
    const f = settled();
    f.voice = { ...f.voice, mode: "always", listening: true };
    return f;
  },
  toggle: () => {
    const f = settled();
    f.voice.mode = "toggle";
    return f;
  },
};

declare global {
  interface Window {
    fake: Backend;
    /** Plays three finished requests and one that is under way. */
    demo: () => Promise<void>;
  }
}

clearMocks();
window.fake = startFake((SCENES[as] ?? settled)());

const state = (name: string) => window.fake.emit("atlas://state", { type: "state", state: name, voice: "connected", reason: null });
const heard = (text: string) => window.fake.emit("atlas://transcript", { type: "transcript", session: 1, text, stage: "final" });
const say = (text: string, kind = "say") => window.fake.emit("atlas://say", { type: "say", text, kind });
window.demo = async () => {
  for (const [text, reply, kind] of [
    ["Open Notes and start a new note", "Done: there is a new note.", "say"],
    ["What does the button with the two arrows do?", "It keeps your files in step between this Mac and iCloud.", "say"],
    ["Play the album from yesterday", "I couldn’t find out which album you played.", "error"],
  ]) {
    await heard(text);
    await state("thinking");
    await say(reply, kind);
    await state("idle");
  }
  await heard("Put the invoices from the Downloads folder into Taxes 2026");
  await state("acting");
};

const rate: Partial<Record<string, () => void>> = {
  "model-loading": () => void window.fake.setModel({ done_bytes: Math.min(MODEL_BYTES, window.fake.state.model.done_bytes + 6.1e6) }),
  "voice-loading": () => void window.fake.setVoice({ done_bytes: Math.min(VOICE_BYTES, window.fake.state.voice.done_bytes + 3.2e6) }),
};
const move = rate[as];
if (move) setInterval(move, 250);
