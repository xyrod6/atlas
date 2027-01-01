// The app's own commands (the engine's are in atlasIpc.ts). Nothing rejects: a refusal, or a reply of an unknown
// shape, comes back as `{ ok: false, error }`.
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

/** `signed_in` null: cannot tell. `supported` false: checked only up to `checked_version`. */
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

/** The key itself never comes back. */
export interface Provider {
  preset: Preset;
  base_url: string;
  model: string;
  has_key: boolean;
  key_error: string | null;
}

export interface PlannerTest {
  ok: boolean;
  ms: number | null;
  error: string | null;
}

const DOWNLOAD_STATES = ["unsupported", "absent", "installing", "ready", "failed"] as const;
export type DownloadState = (typeof DOWNLOAD_STATES)[number];

export interface Download {
  state: DownloadState;
  /** `tools | python | packages | model | check`, or one this window does not know. */
  step: string | null;
  done_bytes: number;
  total_bytes: number;
  free_bytes: number | null;
  /** Includes what unpacking takes. */
  need_bytes: number | null;
  error: string | null;
}

export interface ModelStatus extends Download {
  version: string | null;
  /** The person's own model, used in place of Sleight-2B. */
  other_model: { folder: string; problem: string | null } | null;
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

/** The level is 0 to 1. */
export interface VoiceLevel {
  level: number;
  text: string;
}

export interface InstalledApp {
  name: string;
  bundle_id: string;
}

export interface Credit {
  name: string;
  license: string;
  text: string;
}

const SCREEN_ERRORS = ["permission", "declined", "unanswered", "failed"] as const;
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
  if (!d || !isObj(v)) return null;
  const other = v.other_model;
  return { ...d, version: strOrNull(v.version), other_model: isObj(other) && isStr(other.folder) ? { folder: other.folder, problem: strOrNull(other.problem) } : null };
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

/** Takes a picture and drops it, so that macOS asks now and not in a task. Waits up to two minutes. */
export const screenCheck = () => ask("screen_check", parseScreenCheck);

/** System Settings may take two seconds to open. */
export const windowBeside = (on: boolean) => ask("window_beside_settings", done, { on });

export const providerGet = () => ask("provider_get", parseProvider);
export const providerSet = (preset: Preset, baseUrl: string, model: string) =>
  ask("provider_set", parseProvider, { preset, base_url: baseUrl, model });
/** The only way a key goes through the window: once, from the field to the Keychain. */
export const providerKeySet = (key: string) => ask("provider_key_set", parseProvider, { key });
export const providerKeyClear = () => ask("provider_key_clear", parseProvider);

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
export const modelLogOpen = () => ask("model_log_open", done);
export const onModel = (cb: (m: ModelStatus) => void) => subscribe("atlas://model", parseModel, cb);

export const voiceStatus = () => ask("voice_status", parseVoice);
export const voiceInstall = () => ask("voice_install", parseVoice);
export const voiceCancel = () => ask("voice_cancel", parseVoice);
export const voiceRemove = () => ask("voice_remove", parseVoice);
export const voiceLogOpen = () => ask("voice_log_open", done);
export const voiceSet = (mode: VoiceMode, shortcut: string) => ask("voice_set", parseVoice, { mode, shortcut });
export const voiceMicRequest = () => ask("voice_mic_request", parseVoice);
/** Only a test: nothing is asked of Atlas by it. */
export const voiceTest = (on: boolean) => ask("voice_test", done, { on });
export const onVoice = (cb: (v: VoiceStatus) => void) => subscribe("atlas://voice-model", parseVoice, cb);
export const onVoiceLevel = (cb: (v: VoiceLevel) => void) => subscribe("atlas://voice-level", parseLevel, cb);

export const appCredits = () => ask("app_credits", parseCredits);
export const licensesOpen = () => ask("licenses_open", done);

export const logsOpen = () => ask("logs_open", done);
export const clearLogs = () => ask("data_clear_logs", done);
