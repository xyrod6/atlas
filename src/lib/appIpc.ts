// Typed wrappers over the app's own Tauri commands: setup, planner, downloads, voice and logs (the engine's
// `atlas_*` commands are in atlasIpc.ts). Nothing here rejects: a refusal comes back as `{ ok: false, error }` with the
// backend's own sentence, because the windows show it. A reply with an unknown shape counts as a refusal.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { errorText, parsePlanner, parsePolicy, type AtlasPlannerSetting, type AtlasPolicyStatus } from "./atlasIpc";

export type Result<T> = { ok: true; value: T } | { ok: false; error: string };

export interface AppInfo {
  version: string;
  data_dir: string;
  macos: string;
  apple_silicon: boolean;
  memory_gb: number;
  onboarding_done: boolean;
}

/** A program the person installed and signed in to themselves (`claude`, `codex`). `signed_in` null: cannot tell.
 *  `supported` false: Atlas does not use this version, because it was checked only up to `checked_version`. */
export interface CliProbe {
  installed: boolean;
  path: string | null;
  version: string | null;
  signed_in: boolean | null;
  supported: boolean | null;
  checked_version: string | null;
}

const PRESETS = ["openai", "anthropic", "openrouter", "custom"] as const;
export type Preset = (typeof PRESETS)[number];

/** What a window knows of the API provider. The key itself never comes back. */
export interface Provider {
  preset: Preset;
  base_url: string;
  model: string;
  has_key: boolean;
  /** Why it cannot be told whether there is a key. */
  key_error: string | null;
}

export interface PlannerTest {
  ok: boolean;
  ms: number | null;
  error: string | null;
}

const DOWNLOAD_STATES = ["unsupported", "absent", "installing", "ready", "failed"] as const;
export type DownloadState = (typeof DOWNLOAD_STATES)[number];

/** Something big that is fetched once: the fast model, or the speech model. */
export interface Download {
  state: DownloadState;
  /** `tools | python | packages | model | check`, or a step this window does not know by name. */
  step: string | null;
  done_bytes: number;
  total_bytes: number;
  free_bytes: number | null;
  /** The free space that is still needed, with what unpacking takes. null: not told. */
  need_bytes: number | null;
  error: string | null;
}

export interface ModelStatus extends Download {
  version: string | null;
}

const MICROPHONE = ["granted", "denied", "undetermined"] as const;
const VOICE_MODES = ["off", "hold", "toggle", "always"] as const;
export type VoiceMode = (typeof VOICE_MODES)[number];

export interface VoiceStatus extends Download {
  microphone: (typeof MICROPHONE)[number];
  mode: VoiceMode;
  shortcut: string;
  listening: boolean;
}

/** While the voice test is on: how loud it is (0 to 1) and the words so far. */
export interface VoiceLevel {
  level: number;
  text: string;
}

/** An app on this Mac, for the rules about apps. */
export interface InstalledApp {
  name: string;
  bundle_id: string;
}

/** Someone's work that is in Atlas, and the terms it is used under. */
export interface Credit {
  name: string;
  license: string;
  text: string;
}

const SCREEN_ERRORS = ["permission", "declined", "unanswered", "failed"] as const;
/** Whether Atlas got a picture of the screen, and if not, why: Screen Recording is off, the person did not allow it or did
 *  not answer, or something else. */
export type ScreenCheck = { ok: true; error: null } | { ok: false; error: (typeof SCREEN_ERRORS)[number] };

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === "string";
const isBool = (v: unknown): v is boolean => typeof v === "boolean";
const isCount = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v) && v >= 0;
const strOrNull = (v: unknown): string | null => (isStr(v) && v !== "" ? v : null);
const oneOf = <T extends string>(set: readonly T[], v: unknown): v is T => isStr(v) && (set as readonly string[]).includes(v);

function parseInfo(v: unknown): AppInfo | null {
  if (!isObj(v) || !isStr(v.version) || !isBool(v.apple_silicon) || !isBool(v.onboarding_done)) return null;
  return {
    version: v.version,
    data_dir: isStr(v.data_dir) ? v.data_dir : "",
    macos: isStr(v.macos) ? v.macos : "",
    apple_silicon: v.apple_silicon,
    memory_gb: isCount(v.memory_gb) ? v.memory_gb : 0,
    onboarding_done: v.onboarding_done,
  };
}

function parseProbe(v: unknown): CliProbe | null {
  if (!isObj(v) || !isBool(v.installed)) return null;
  return {
    installed: v.installed,
    path: strOrNull(v.path),
    version: strOrNull(v.version),
    signed_in: isBool(v.signed_in) ? v.signed_in : null,
    supported: isBool(v.supported) ? v.supported : null,
    checked_version: strOrNull(v.checked_version),
  };
}

function parseScreenCheck(v: unknown): ScreenCheck | null {
  if (!isObj(v) || !isBool(v.ok)) return null;
  return v.ok ? { ok: true, error: null } : { ok: false, error: oneOf(SCREEN_ERRORS, v.error) ? v.error : "failed" };
}

function parseProvider(v: unknown): Provider | null {
  if (!isObj(v) || !oneOf(PRESETS, v.preset) || !isStr(v.base_url) || !isStr(v.model) || !isBool(v.has_key)) return null;
  return { preset: v.preset, base_url: v.base_url, model: v.model, has_key: v.has_key, key_error: strOrNull(v.key_error) };
}

function parseTest(v: unknown): PlannerTest | null {
  if (!isObj(v) || !isBool(v.ok)) return null;
  return { ok: v.ok, ms: isCount(v.ms) ? v.ms : null, error: strOrNull(v.error) };
}

function parseDownload(v: unknown): Download | null {
  if (!isObj(v) || !oneOf(DOWNLOAD_STATES, v.state)) return null;
  return {
    state: v.state,
    step: strOrNull(v.step),
    done_bytes: isCount(v.done_bytes) ? v.done_bytes : 0,
    total_bytes: isCount(v.total_bytes) ? v.total_bytes : 0,
    free_bytes: isCount(v.free_bytes) ? v.free_bytes : null,
    need_bytes: isCount(v.need_bytes) ? v.need_bytes : null,
    error: strOrNull(v.error),
  };
}

function parseModel(v: unknown): ModelStatus | null {
  const d = parseDownload(v);
  return d && { ...d, version: strOrNull((v as Obj).version) };
}

function parseVoice(v: unknown): VoiceStatus | null {
  const d = parseDownload(v);
  if (!d || !isObj(v) || !oneOf(MICROPHONE, v.microphone) || !oneOf(VOICE_MODES, v.mode) || !isStr(v.shortcut)) return null;
  return { ...d, microphone: v.microphone, mode: v.mode, shortcut: v.shortcut, listening: v.listening === true };
}

function parseLevel(v: unknown): VoiceLevel | null {
  return isObj(v) && isCount(v.level) ? { level: Math.min(1, v.level), text: isStr(v.text) ? v.text : "" } : null;
}

function parseApps(v: unknown): InstalledApp[] | null {
  if (!Array.isArray(v)) return null;
  return v.filter((a): a is InstalledApp => isObj(a) && isStr(a.name) && isStr(a.bundle_id)).map(({ name, bundle_id }) => ({ name, bundle_id }));
}

/** An empty list counts as a refusal: there is always someone to name. */
function parseCredits(v: unknown): Credit[] | null {
  if (!Array.isArray(v)) return null;
  const all = v.filter((c): c is Credit => isObj(c) && isStr(c.name) && isStr(c.license) && isStr(c.text));
  return all.length > 0 ? all : null;
}

async function ask<T>(cmd: string, parse: (v: unknown) => T | null, args?: Obj): Promise<Result<T>> {
  try {
    const value = parse(await invoke(cmd, args));
    return value === null ? { ok: false, error: "Atlas gave an answer this window does not understand." } : { ok: true, value };
  } catch (e) {
    return { ok: false, error: errorText(e) };
  }
}

async function subscribe<T>(event: string, parse: (v: unknown) => T | null, cb: (v: T) => void): Promise<(() => void) | null> {
  try {
    return await listen(event, (e) => {
      const v = parse(e.payload);
      if (v) cb(v);
    });
  } catch {
    return null;
  }
}

const done = () => true as const;

export const appInfo = () => ask("app_info", parseInfo);
export const onboardingSet = (isDone: boolean) => ask("onboarding_set", parseInfo, { done: isDone });

export type Cli = "claude" | "codex";
export const cliProbe = (cli: Cli) => ask(cli === "claude" ? "claude_probe" : "codex_probe", parseProbe);

/** Takes a picture of the screen and drops it, so that macOS asks the person now and not in a task. It waits for their answer,
 *  up to two minutes. */
export const screenCheck = () => ask("screen_check", parseScreenCheck);

/** Puts this window beside System Settings, which may take it two seconds to open, or back to where it was. */
export const windowBeside = (on: boolean) => ask("window_beside_settings", done, { on });

export const providerGet = () => ask("provider_get", parseProvider);
export const providerSet = (preset: Preset, baseUrl: string, model: string) =>
  ask("provider_set", parseProvider, { preset, base_url: baseUrl, model });
/** The only way a key goes through the window: once, from the field to the Keychain. */
export const providerKeySet = (key: string) => ask("provider_key_set", parseProvider, { key });
export const providerKeyClear = () => ask("provider_key_clear", parseProvider);

/** Sets the planner (`local:<model>` with `localUrl` for a local server) and, when given, its effort. The value is what is
 *  now in force. */
export function plannerChoose(planner: string, more: { localUrl?: string; effort?: string } = {}): Promise<Result<AtlasPlannerSetting>> {
  const args: Obj = { planner };
  if (more.localUrl !== undefined) args.localUrl = more.localUrl;
  if (more.effort !== undefined) args.effort = more.effort;
  return ask("atlas_planner_set", parsePlanner, args);
}
export const plannerTest = () => ask("planner_test", parseTest);

export const policyGet = () => ask("atlas_policy_get", parsePolicy);
export const policySet = (bundleId: string, status: AtlasPolicyStatus) => ask("atlas_policy_set", parsePolicy, { bundleId, status });
export const appsList = () => ask("apps_list", parseApps);

export const modelStatus = () => ask("model_status", parseModel);
export const modelInstall = () => ask("model_install", parseModel);
export const modelCancel = () => ask("model_cancel", parseModel);
export const modelRemove = () => ask("model_remove", parseModel);
/** Shows in the Finder what a failed installation wrote down, if it did. */
export const modelLogOpen = () => ask("model_log_open", done);
export const onModel = (cb: (m: ModelStatus) => void) => subscribe("atlas://model", parseModel, cb);

export const voiceStatus = () => ask("voice_status", parseVoice);
export const voiceInstall = () => ask("voice_install", parseVoice);
export const voiceCancel = () => ask("voice_cancel", parseVoice);
export const voiceRemove = () => ask("voice_remove", parseVoice);
export const voiceLogOpen = () => ask("voice_log_open", done);
export const voiceSet = (mode: VoiceMode, shortcut: string) => ask("voice_set", parseVoice, { mode, shortcut });
export const voiceMicRequest = () => ask("voice_mic_request", parseVoice);
/** Opens the microphone for a test (or closes it): `onVoiceLevel` then reports. Nothing is asked of Atlas by it. */
export const voiceTest = (on: boolean) => ask("voice_test", done, { on });
export const onVoice = (cb: (v: VoiceStatus) => void) => subscribe("atlas://voice-model", parseVoice, cb);
export const onVoiceLevel = (cb: (v: VoiceLevel) => void) => subscribe("atlas://voice-level", parseLevel, cb);

export const appCredits = () => ask("app_credits", parseCredits);
/** Opens the full text of every license (`THIRD-PARTY-LICENSES.txt`, which the app carries). */
export const licensesOpen = () => ask("licenses_open", done);

export const logsOpen = () => ask("logs_open", done);
export const clearLogs = () => ask("data_clear_logs", done);
