// What still keeps Atlas from working well, the most important first, each with the page that fixes it.
import type { AtlasPermissions } from "../lib/atlasIpc";
import type { CliProbe, ModelStatus, Provider, VoiceStatus } from "../lib/appIpc";
import { accessName } from "../lib/macos";
import { plannerProblem } from "./planner";

export type Page = "home" | "general" | "voice" | "planner" | "model" | "apps" | "permissions" | "privacy" | "about";

export interface Issue {
  id: string;
  title: string;
  detail: string;
  page: Page;
  action: string;
  /** Atlas cannot be used before this is done. */
  blocks: boolean;
}

export interface Known {
  permissions: AtlasPermissions | null;
  voice: VoiceStatus | null;
  planner: string | null;
  provider: Provider | null;
  probe: CliProbe | null;
  model: ModelStatus | null;
  /** Why the app rules cannot be read. */
  policyError: string | null;
  /** The version of macOS, empty when it is not known. */
  macos: string;
}

/** What is not known yet is not reported. */
export function issues({ permissions, voice, planner, provider, probe, model, policyError, macos }: Known): Issue[] {
  const out: Issue[] = [];
  const add = (id: string, page: Page, title: string, detail: string, action: string, blocks = false) => out.push({ id, page, title, detail, action, blocks });

  // Without them Atlas does not know which apps to keep out of, so it acts in none.
  if (policyError !== null) add("rules", "apps", "Atlas can’t read your app rules", policyError, "Details", true);
  if (voice && voice.state !== "ready") {
    if (voice.state === "installing") add("speech", "voice", "The speech model is still downloading", "You can talk to Atlas as soon as it is there.", "Show progress", true);
    else if (voice.state === "unsupported") add("speech", "voice", "Voice doesn’t work on this Mac", voice.error ?? "The speech model needs Apple silicon.", "Details", true);
    else add("speech", "voice", "Atlas can’t understand you yet", "The speech model is missing. It runs on your Mac.", "Get it", true);
  }
  if (voice && voice.microphone !== "granted") add("microphone", "permissions", "Atlas can’t hear you", "It has no permission to use the microphone.", "Allow it", true);
  if (permissions && !permissions.accessibility) add("accessibility", "permissions", "Atlas can’t click or type", `It has no permission for ${accessName(macos)}.`, "Allow it", true);
  if (voice && voice.state === "ready" && voice.mode === "off") add("voice-off", "voice", "Voice is switched off", "Choose how you want to talk to Atlas.", "Switch it on", true);

  const noModel = model !== null && model.state !== "ready";
  if (planner === "none" && noModel) add("nothing", "planner", "Atlas has nothing to think with", "Choose a planner, or download the fast model.", "Choose", true);
  const problem = planner === null ? null : plannerProblem(planner, provider, probe);
  if (problem) add("planner", "planner", "The planner isn’t ready", problem, "Fix it", true);
  if (permissions && !permissions.screen_recording) add("screen", "permissions", "Atlas can’t see pictures", "It has no permission for Screen Recording.", "Allow it");
  if (model && planner !== "none") {
    if (model.state === "absent") add("model", "model", "Simple steps could be faster", "The fast model does them on your Mac.", "Get it");
    if (model.state === "failed") add("model", "model", "The fast model is not complete", model.error ?? "The download did not finish.", "Fix it");
  }
  return out;
}
