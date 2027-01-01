// A made-up Atlas backend, for the tests and for `pnpm dev:mock`. It knows the same commands and sends the same events;
// nothing in it is real, and nothing of it is in the app. All names and texts are invented.
import { emit } from "@tauri-apps/api/event";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { AtlasPermissions, AtlasPlannerSetting, AtlasPolicy, AtlasSettings, AtlasStatus } from "../src/lib/atlasIpc";
import type { AppInfo, CliProbe, Credit, InstalledApp, ModelStatus, PlannerTest, Provider, ScreenCheck, VoiceStatus } from "../src/lib/appIpc";

export interface Fake {
  info: AppInfo;
  status: AtlasStatus;
  permissions: AtlasPermissions;
  /** Lets `window_beside_settings` wait, as it does for System Settings. */
  beside?: Promise<null>;
  /** What `screen_check` answers; a promise: macOS waits for the person. */
  screen: ScreenCheck | Promise<ScreenCheck>;
  settings: AtlasSettings;
  planner: AtlasPlannerSetting;
  provider: Provider;
  claude: CliProbe;
  codex: CliProbe;
  test: PlannerTest;
  model: ModelStatus;
  voice: VoiceStatus;
  policy: AtlasPolicy;
  apps: InstalledApp[];
  credits: Credit[];
  /** A command that is refused, with its sentence. */
  refuse: Record<string, string>;
}

const GB = 1e9;
export const MODEL_BYTES = 2_209_000_000;
export const VOICE_BYTES = 670_576_784;
/** The newest Codex that Atlas was checked with. */
const CODEX_CHECKED = "0.180.0";
const gone = { step: null, done_bytes: 0, free_bytes: 182 * GB, error: null };
const SERVICE = { openai: "https://api.openai.com/v1", anthropic: "https://api.anthropic.com/v1", openrouter: "https://openrouter.ai/api/v1" };

/** A Mac on which Atlas was just opened for the first time. */
export const fresh = (): Fake => ({
  info: { version: "0.1.0", data_dir: "/Users/dev/Library/Application Support/io.github.xyrod6.atlas", macos: "15.5", apple_silicon: true, memory_gb: 16, onboarding_done: false },
  status: { availability: "stopped", state: "idle", voice: "absent", reason: null },
  permissions: { accessibility: false, screen_recording: false },
  screen: { ok: true, error: null },
  settings: { name_required: false, sounds: true },
  planner: { planner: "none", effort: "low" },
  provider: { preset: "openai", base_url: SERVICE.openai, model: "", has_key: false, key_error: null },
  claude: { installed: false, path: null, version: null, signed_in: null, supported: null, checked_version: null },
  codex: { installed: false, path: null, version: null, signed_in: null, supported: null, checked_version: CODEX_CHECKED },
  test: { ok: true, ms: 1240, error: null },
  model: { state: "absent", ...gone, total_bytes: MODEL_BYTES, need_bytes: 3_300_000_000, version: null },
  voice: { state: "absent", ...gone, total_bytes: VOICE_BYTES, need_bytes: 1_170_000_000, microphone: "undetermined", mode: "hold", shortcut: "ctrl+option+space", listening: false },
  policy: { allow: [], deny: [] },
  apps: [
    { name: "Mail", bundle_id: "com.apple.mail" },
    { name: "Notes", bundle_id: "com.apple.Notes" },
    { name: "Sketchbook", bundle_id: "com.example.sketchbook" },
  ],
  credits: [
    { name: "Parakeet TDT 0.6B v3 by NVIDIA", license: "CC BY 4.0", text: "Speech to text. © NVIDIA Corporation." },
    { name: "made-up-library", license: "MIT", text: "Permission is hereby granted, free of charge, to any person." },
  ],
  refuse: {},
});

/** A Mac on which everything is set up. */
export const settled = (): Fake => {
  const f = fresh();
  f.info.onboarding_done = true;
  f.status = { availability: "running", state: "idle", voice: "connected", reason: null };
  f.permissions = { accessibility: true, screen_recording: true };
  f.planner.planner = "claude:sonnet";
  f.claude = { ...f.claude, installed: true, path: "/Users/dev/.local/bin/claude", version: "2.1.0", signed_in: true };
  f.codex = { ...f.codex, installed: true, path: "/opt/homebrew/bin/codex", version: "0.179.0", signed_in: null, supported: true };
  f.model = { ...f.model, state: "ready", done_bytes: MODEL_BYTES, version: "0.3" };
  f.voice = { ...f.voice, state: "ready", done_bytes: VOICE_BYTES, microphone: "granted" };
  return f;
};

export interface Backend {
  state: Fake;
  /** Every command in the order it came, with its arguments. */
  calls: { cmd: string; args: Record<string, unknown> }[];
  called: (cmd: string) => Record<string, unknown>[];
  emit: (event: string, payload: unknown) => Promise<void>;
  /** The state of a download, also as its event. */
  setModel: (patch: Partial<ModelStatus>) => Promise<void>;
  setVoice: (patch: Partial<VoiceStatus>) => Promise<void>;
}

/** Puts the backend behind Tauri's interface. Downloads only begin; `setModel` and `setVoice` move them on. */
export function startFake(state: Fake): Backend {
  const b: Backend = {
    state,
    calls: [],
    called: (cmd) => b.calls.filter((c) => c.cmd === cmd).map((c) => c.args),
    emit: (event, payload) => emit(event, payload),
    setModel: (patch) => ((state.model = { ...state.model, ...patch }), b.emit("atlas://model", state.model)),
    setVoice: (patch) => ((state.voice = { ...state.voice, ...patch }), b.emit("atlas://voice-model", state.voice)),
  };
  const str = (v: unknown) => String(v ?? "");
  const begin = { state: "installing" as const, step: "tools", error: null };
  const commands: Record<string, (args: Record<string, unknown>) => unknown> = {
    app_info: () => state.info,
    onboarding_set: (a) => (state.info = { ...state.info, onboarding_done: a.done === true }),
    atlas_status: () => state.status,
    atlas_set_enabled: (a) =>
      (state.status = { ...state.status, state: "idle", availability: a.on !== true ? "stopped" : state.permissions.accessibility ? "running" : "needs_permission" }),
    atlas_permissions: () => state.permissions,
    atlas_open_privacy: () => null,
    screen_check: () => state.screen,
    window_beside_settings: () => state.beside ?? null,
    atlas_settings_get: () => state.settings,
    atlas_settings_set: (a) => (state.settings = { ...state.settings, ...(a.patch as Partial<AtlasSettings>) }),
    atlas_planner_get: () => state.planner,
    atlas_planner_set: (a) => (state.planner = { planner: str(a.planner), effort: a.effort ? str(a.effort) : state.planner.effort, local_url: a.localUrl ? str(a.localUrl) : state.planner.local_url }),
    atlas_policy_get: () => state.policy,
    atlas_policy_set: (a) => {
      const without = (l: string[]) => l.filter((x) => x !== a.bundleId);
      const next = { allow: without(state.policy.allow), deny: without(state.policy.deny) };
      if (a.status === "allow" || a.status === "deny") next[a.status].push(str(a.bundleId));
      return (state.policy = next);
    },
    apps_list: () => state.apps,
    app_credits: () => state.credits,
    atlas_confirm_respond: () => true,
    atlas_stop: () => null,
    atlas_hud_reset: () => null,
    claude_probe: () => state.claude,
    codex_probe: () => state.codex,
    provider_get: () => state.provider,
    provider_set: (a) => {
      const preset = a.preset as Provider["preset"];
      const same = preset === state.provider.preset;
      return (state.provider = { preset, base_url: preset === "custom" ? str(a.base_url) : SERVICE[preset], model: str(a.model), has_key: same && state.provider.has_key, key_error: same ? state.provider.key_error : null });
    },
    provider_key_set: () => (state.provider = { ...state.provider, has_key: true, key_error: null }),
    provider_key_clear: () => (state.provider = { ...state.provider, has_key: false, key_error: null }),
    planner_test: () => state.test,
    model_status: () => state.model,
    model_install: () => (state.model = { ...state.model, ...begin }),
    model_cancel: () => (state.model = { ...state.model, state: "absent", step: null }),
    model_remove: () => (state.model = { ...state.model, state: "absent", step: null, done_bytes: 0, version: null }),
    voice_status: () => state.voice,
    voice_install: () => (state.voice = { ...state.voice, ...begin }),
    voice_cancel: () => (state.voice = { ...state.voice, state: "absent", step: null }),
    voice_remove: () => (state.voice = { ...state.voice, state: "absent", step: null, done_bytes: 0 }),
    voice_set: (a) => (state.voice = { ...state.voice, mode: a.mode as VoiceStatus["mode"], shortcut: str(a.shortcut) }),
    voice_mic_request: () => (state.voice = { ...state.voice, microphone: "granted" }),
    voice_test: () => null,
    model_log_open: () => null,
    voice_log_open: () => null,
    logs_open: () => null,
    licenses_open: () => null,
    data_clear_logs: () => null,
    "plugin:opener|open_url": () => null,
  };
  mockIPC(
    (cmd, payload) => {
      const args = (payload ?? {}) as Record<string, unknown>;
      b.calls.push({ cmd, args });
      const refused = state.refuse[cmd];
      if (refused !== undefined) return Promise.reject(refused);
      const run = commands[cmd];
      return run ? run(args) : Promise.reject(`command ${cmd} not found`);
    },
    { shouldMockEvents: true },
  );
  return b;
}
