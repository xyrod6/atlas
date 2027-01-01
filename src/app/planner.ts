// What a planner value means ("claude:sonnet", "api:…", "none") and where requests go with it.
import type { Cli, CliProbe, ModelStatus, Provider } from "../lib/appIpc";

export type PlannerKind = "claude" | "chatgpt" | "api" | "local" | "none";

export function plannerKind(planner: string): PlannerKind | null {
  if (planner === "none") return "none";
  const kind = planner.slice(0, planner.indexOf(":"));
  return kind === "claude" || kind === "chatgpt" || kind === "api" || kind === "local" ? kind : null;
}

export const plannerModel = (planner: string): string => (planner.includes(":") ? planner.slice(planner.indexOf(":") + 1) : "");

/** The model that Atlas' numbers were measured with: what a new choice of the Claude subscription begins with. */
export const CLAUDE_RECOMMENDED = "claude:claude-opus-5-6";
/** The ones without a number are aliases that follow the newest model of that name. */
export const CLAUDE_MODELS = [
  { value: CLAUDE_RECOMMENDED, name: "Opus 5.6" },
  { value: "claude:sonnet", name: "Sonnet" },
  { value: "claude:haiku", name: "Haiku" },
];
/** Not offered, but it may be set. */
const OTHER_NAMES: Record<string, string> = { "chatgpt:default": "the one that Codex chooses", "claude:opus": "Opus" };

/** The model of a planner, in a person's words. */
export const modelName = (planner: string): string =>
  CLAUDE_MODELS.find((m) => m.value === planner)?.name ?? OTHER_NAMES[planner] ?? plannerModel(planner);

export const CLI_OF: Partial<Record<PlannerKind, Cli>> = { claude: "claude", chatgpt: "codex" };

/** Where the usual servers for local models listen. */
export const LOCAL_SERVERS = [
  { name: "LM Studio", url: "http://localhost:1234/v1" },
  { name: "Ollama", url: "http://localhost:11434/v1" },
  { name: "llama.cpp", url: "http://localhost:8080/v1" },
] as const;

const onThisMac = (url: string): boolean => {
  try {
    return ["localhost", "127.0.0.1", "[::1]"].includes(new URL(url).hostname);
  } catch {
    return false;
  }
};

const SERVICE: Record<Provider["preset"], string> = { openai: "OpenAI", anthropic: "Anthropic", openrouter: "OpenRouter", custom: "" };
export function serviceName(p: Provider): string {
  if (p.preset !== "custom") return SERVICE[p.preset];
  try {
    return new URL(p.base_url).host;
  } catch {
    return "your service";
  }
}

/** Who sees the requests and the screen. null: nobody, it all stays on this Mac. */
export function goesTo(planner: string, provider: Provider | null, localUrl?: string): string | null {
  switch (plannerKind(planner)) {
    case "claude":
      return "Anthropic, through your Claude Code app";
    case "chatgpt":
      return "OpenAI, through your Codex app";
    case "api":
      return provider ? (onThisMac(provider.base_url) ? null : serviceName(provider)) : "the service you chose";
    case "local":
      return localUrl !== undefined && onThisMac(localUrl) ? null : "the server you entered";
    default:
      return null;
  }
}

/** Why Atlas does not use the installed version of a program. */
export const tooNew = (app: string, { version, checked_version: checked }: CliProbe): string =>
  version && checked ? `${app} ${version} is newer than ${checked}, the last version that Atlas was checked with.` : `Atlas was not checked with the installed version of ${app}.`;

/** What keeps the planner from working, as far as one can tell without asking it. */
export function plannerProblem(planner: string, provider: Provider | null, probe: CliProbe | null): string | null {
  const kind = plannerKind(planner);
  if (kind === "claude" || kind === "chatgpt") {
    const app = kind === "claude" ? "Claude Code" : "Codex";
    if (probe && !probe.installed) return `${app} is not installed.`;
    if (probe?.supported === false) return tooNew(app, probe);
    if (probe?.signed_in === false) return `You are not signed in to ${app}.`;
  }
  if (kind === "api" && provider?.key_error) return provider.key_error;
  // A service on this Mac may need no key.
  if (kind === "api" && provider && !provider.has_key && !onThisMac(provider.base_url)) return "No API key is saved.";
  return null;
}

/** Whether Atlas can think with this planner now. null: that is not known yet. */
export function plannerReady(planner: string, provider: Provider | null, probe: CliProbe | null, model: ModelStatus | null): boolean | null {
  const kind = plannerKind(planner);
  if (kind === null) return null;
  if (kind === "none") return model && model.state === "ready";
  if (CLI_OF[kind] && !probe) return null;
  return plannerProblem(planner, provider, probe) === null;
}
