import { useId, useRef, useState, type FormEvent, type ReactNode } from "react";
import { useAtlas, useProbe } from "../app/data";
import { CLAUDE_RECOMMENDED, CLI_OF, LOCAL_SERVERS, modelName, plannerKind, plannerModel, plannerProblem, plannerReady, tooNew, type PlannerKind } from "../app/planner";
import { plannerChoose, plannerTest, providerKeyClear, providerKeySet, providerSet, type Cli, type PlannerTest, type Preset } from "../lib/appIpc";
import type { LinkName } from "../lib/links";
import { CopyLine, ExternalLink, Notice, Segmented } from "../ui/controls";

const KINDS: { kind: PlannerKind; title: string; text: string }[] = [
  { kind: "claude", title: "Use my Claude subscription", text: "Through the Claude Code app that you install and sign in to yourself." },
  { kind: "chatgpt", title: "Use my ChatGPT plan", text: "Through OpenAI’s Codex app that you install and sign in to yourself." },
  { kind: "api", title: "Use an API key", text: "OpenAI, Anthropic, OpenRouter or another service. You pay them for what you use." },
  { kind: "local", title: "Use a model on this Mac", text: "Through LM Studio, Ollama or llama.cpp. Nothing leaves your Mac." },
  { kind: "none", title: "No planner", text: "Only the fast model, for simple steps. Nothing leaves your Mac." },
];

interface CliText {
  app: string;
  company: string;
  install: string;
  /** Put behind `install`, before the number of the version to get. */
  release?: string;
  signIn: string;
  setup: LinkName;
  terms: LinkName;
}
/** The makers' own commands. */
const CLI: Record<Cli, CliText> = {
  claude: { app: "Claude Code", company: "Anthropic", install: "curl -fsSL https://claude.ai/install.sh | bash", signIn: "claude", setup: "claudeSetup", terms: "claudeTerms" },
  codex: { app: "Codex", company: "OpenAI", install: "curl -fsSL https://chatgpt.com/codex/install.sh | sh", release: " -s -- --release ", signIn: "codex login", setup: "codexSetup", terms: "codexTerms" },
};

/** The state of `claude` or `codex` and what to do next. It looks again by itself. */
function CliCard({ cli }: { cli: Cli }) {
  const probe = useProbe(cli);
  const t = CLI[cli];
  // The newest version may be one that Atlas does not use.
  const install = t.release && probe?.checked_version ? t.install + t.release + probe.checked_version : t.install;
  const unsupported = probe?.supported === false;
  const terminal = "Open the Terminal app, paste this line and press Return:";
  return (
    <>
      {probe === null && <p className="muted">Looking for {t.app}…</p>}
      {probe && !probe.installed && <Notice kind="warn">{t.app} is not installed.</Notice>}
      {probe && !probe.installed && (
        <ol className="steps">
          <li>
            <p>{terminal}</p>
            <CopyLine text={install} />
            <p className="muted small">
              This is {t.company}’s own installer. <ExternalLink to={t.setup}>Other ways to install {t.app}</ExternalLink>
            </p>
          </li>
          <li>
            <p>Then sign in there, with this line:</p>
            <CopyLine text={t.signIn} />
          </li>
        </ol>
      )}
      {probe?.installed && unsupported && (
        <>
          <Notice kind="warn">{tooNew(t.app, probe)} Atlas does not use it.</Notice>
          <p>To get the checked version, open the Terminal app, paste this line and press Return:</p>
          <CopyLine text={install} />
        </>
      )}
      {probe?.installed && probe.signed_in === false && (
        <>
          <Notice kind="warn">{t.app} is installed, but you are not signed in.</Notice>
          <p>{terminal}</p>
          <CopyLine text={t.signIn} />
        </>
      )}
      {probe?.installed && !unsupported && probe.signed_in === true && (
        <Notice kind="good">
          {t.app}
          {probe.version && ` ${probe.version}`} is installed and signed in.
        </Notice>
      )}
      {probe?.installed && !unsupported && probe.signed_in === null && (
        <Notice kind="plain">
          {t.app}
          {probe.version && ` ${probe.version}`} is installed. Atlas can’t see whether you are signed in; the test below shows it.
        </Notice>
      )}
      {probe !== null && (!probe.installed || unsupported || probe.signed_in === false) && <p className="muted small">This page notices by itself when it is done.</p>}
      <p className="muted small">
        Atlas runs the {t.app} app on your Mac. It never asks for your login and never sees it. Please check that the terms of your plan allow this use.{" "}
        <ExternalLink to={t.terms}>{t.company}’s terms</ExternalLink>
      </p>
    </>
  );
}

const SERVICES: readonly { value: Preset; label: string }[] = [
  { value: "openai", label: "OpenAI" },
  { value: "anthropic", label: "Anthropic" },
  { value: "openrouter", label: "OpenRouter" },
  { value: "custom", label: "Other" },
];
const KEY_LINKS: Partial<Record<Preset, { keys: LinkName; models: LinkName }>> = {
  openai: { keys: "openaiKeys", models: "openaiModels" },
  anthropic: { keys: "anthropicKeys", models: "anthropicModels" },
  openrouter: { keys: "openrouterKeys", models: "openrouterModels" },
};

function ApiCard({ inUse }: { inUse: boolean }) {
  const { planner, provider, setProvider, setPlanner } = useAtlas();
  const problem = planner && plannerProblem(planner.planner, provider, null);
  const [preset, setPreset] = useState<Preset>(provider?.preset ?? "openai");
  // Of the service that is shown; a key belongs to one service.
  const same = provider?.preset === preset;
  const hasKey = same && provider.has_key;
  const keyError = same ? provider.key_error : null;
  const [model, setModel] = useState(provider?.model ?? "");
  const [address, setAddress] = useState(provider?.preset === "custom" ? provider.base_url : "");
  const [replacing, setReplacing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The key is never in React's state: it is read from the field once, and the field is emptied at once.
  const keyField = useRef<HTMLInputElement>(null);
  const id = useId();
  const links = KEY_LINKS[preset];

  const choose = (p: Preset) => {
    setPreset(p);
    setError(null);
    setReplacing(false);
    setModel(p === provider?.preset ? provider.model : "");
    if (keyField.current) keyField.current.value = "";
  };

  const save = async (e: FormEvent) => {
    e.preventDefault();
    const key = keyField.current?.value.trim() ?? "";
    if (keyField.current) keyField.current.value = "";
    if (model.trim() === "") return setError("Enter the name of a model.");
    setBusy(true);
    setError(null);
    const run = async (): Promise<string | null> => {
      const set = await providerSet(preset, preset === "custom" ? address.trim() : "", model.trim());
      if (!set.ok) return set.error;
      setProvider(set.value);
      if (key !== "") {
        const saved = await providerKeySet(key);
        if (!saved.ok) return saved.error;
        setProvider(saved.value);
      } else if (set.value.key_error) return null;
      else if (!set.value.has_key && preset !== "custom") return "Paste your key too.";
      const planner = await plannerChoose(`api:${model.trim()}`);
      if (!planner.ok) return planner.error;
      setPlanner(planner.value);
      return null;
    };
    const problem = await run();
    setError(problem);
    setBusy(false);
    if (problem === null) setReplacing(false);
  };

  return (
    <form className="fields" onSubmit={(e) => void save(e)} autoComplete="off">
      <Segmented label="Service" value={preset} options={SERVICES} onChange={choose} />
      {preset === "custom" && (
        <div className="field">
          <label htmlFor={`${id}-url`}>Address</label>
          <input id={`${id}-url`} className="input" type="text" inputMode="url" placeholder="https://example.com/v1" value={address} onChange={(e) => setAddress(e.target.value)} spellCheck={false} />
          <p className="muted small">Any service with an OpenAI-compatible interface.</p>
        </div>
      )}
      <div className="field">
        <label htmlFor={`${id}-key`}>Key</label>
        {hasKey && !replacing ? (
          <div className="field-line">
            <span className="saved">
              <Notice kind="good">Saved in your Mac’s Keychain</Notice>
            </span>
            <button type="button" className="btn btn-small" onClick={() => setReplacing(true)}>
              Replace…
            </button>
            <button type="button" className="btn btn-small" onClick={() => void providerKeyClear().then((r) => (r.ok ? setProvider(r.value) : setError(r.error)))}>
              Remove
            </button>
          </div>
        ) : (
          <input id={`${id}-key`} ref={keyField} className="input" type="password" autoComplete="off" spellCheck={false} placeholder="Paste your key" />
        )}
        {keyError && <Notice kind="bad">{keyError}</Notice>}
        {inUse && same && !keyError && !hasKey && problem && <Notice kind="warn">{problem}</Notice>}
        <p className="muted small">
          {links && <ExternalLink to={links.keys}>Get a key</ExternalLink>} The key is kept in the Keychain of your Mac and is never shown again.
        </p>
      </div>
      <div className="field">
        <label htmlFor={`${id}-model`}>Model</label>
        <input id={`${id}-model`} className="input" type="text" value={model} onChange={(e) => setModel(e.target.value)} spellCheck={false} placeholder="Name of the model" />
        <p className="muted small">It has to understand pictures. {links && <ExternalLink to={links.models}>See the names</ExternalLink>}</p>
      </div>
      {error && <Notice kind="bad">{error}</Notice>}
      <div className="field-line">
        <button type="submit" className="btn btn-primary" disabled={busy}>
          {inUse && same ? "Save" : "Save and use"}
        </button>
      </div>
    </form>
  );
}

function LocalCard({ inUse }: { inUse: boolean }) {
  const { planner, setPlanner } = useAtlas();
  const [url, setUrl] = useState(planner?.local_url ?? LOCAL_SERVERS[0].url);
  const [model, setModel] = useState(inUse && planner ? plannerModel(planner.planner) : "");
  const [error, setError] = useState<string | null>(null);
  const id = useId();
  const save = async (e: FormEvent) => {
    e.preventDefault();
    if (model.trim() === "") return setError("Enter the name of a model.");
    const r = await plannerChoose(`local:${model.trim()}`, { localUrl: url.trim() });
    if (!r.ok) return setError(r.error);
    setError(null);
    setPlanner(r.value);
  };
  const known = LOCAL_SERVERS.find((s) => s.url === url)?.name ?? "";
  return (
    <form className="fields" onSubmit={(e) => void save(e)} autoComplete="off">
      <Segmented label="Server" value={known} options={LOCAL_SERVERS.map((s) => ({ value: s.name as string, label: s.name }))} onChange={(n) => setUrl(LOCAL_SERVERS.find((s) => s.name === n)?.url ?? url)} />
      <div className="field">
        <label htmlFor={`${id}-url`}>Address</label>
        <input id={`${id}-url`} className="input" type="text" inputMode="url" value={url} onChange={(e) => setUrl(e.target.value)} spellCheck={false} />
        <p className="muted small">Start the server first, with a model loaded.</p>
      </div>
      <div className="field">
        <label htmlFor={`${id}-model`}>Model</label>
        <input id={`${id}-model`} className="input" type="text" value={model} onChange={(e) => setModel(e.target.value)} spellCheck={false} placeholder="Name of the model, as the server lists it" />
        <p className="muted small">It has to be a capable model that understands pictures.</p>
      </div>
      {error && <Notice kind="bad">{error}</Notice>}
      <div className="field-line">
        <button type="submit" className="btn btn-primary">
          {inUse ? "Save" : "Use it"}
        </button>
      </div>
    </form>
  );
}

/** Asks the planner one tiny question and says how it went. */
function TestPlanner() {
  const [state, setState] = useState<"idle" | "busy" | PlannerTest>("idle");
  const run = async () => {
    setState("busy");
    const r = await plannerTest();
    setState(r.ok ? r.value : { ok: false, ms: null, error: r.error });
  };
  const seconds = typeof state === "object" && state.ms !== null ? ` in ${(state.ms / 1000).toFixed(1)} seconds` : "";
  return (
    <div className="test">
      <button type="button" className="btn" disabled={state === "busy"} onClick={() => void run()}>
        {state === "busy" ? "Asking…" : "Test the planner"}
      </button>
      {typeof state === "object" ? (
        state.ok ? (
          <Notice kind="good">It works. The planner answered{seconds}.</Notice>
        ) : (
          <Notice kind="bad">{state.error ?? "The planner did not answer."}</Notice>
        )
      ) : (
        <span className="muted small">Sends one tiny question, nothing from your screen.</span>
      )}
    </div>
  );
}

/** The cards to choose a planner from. The open card is the one the person looks at; the tag is at the one Atlas
 *  uses, and says whether that can work now. The subscriptions and "no planner" are chosen with one click, the other two
 *  once they are filled in. */
export default function PlannerChooser({ settings }: { settings?: boolean }) {
  const { planner, setPlanner, model, provider, probes } = useAtlas();
  const current = planner ? plannerKind(planner.planner) : null;
  const cli = current ? CLI_OF[current] : undefined;
  const ready = planner && plannerReady(planner.planner, provider, (cli && probes[cli]) ?? null, model);
  const [picked, setPicked] = useState<PlannerKind | null>(null);
  const [error, setError] = useState<string | null>(null);
  const open = picked ?? current;
  const name = useId();

  const pick = async (kind: PlannerKind) => {
    setPicked(kind);
    setError(null);
    if (kind === current) return;
    const value = { claude: CLAUDE_RECOMMENDED, chatgpt: "chatgpt:default", none: "none", api: null, local: null }[kind];
    if (value === null) return;
    const r = await plannerChoose(value);
    if (r.ok) setPlanner(r.value);
    else setError(r.error);
  };

  const details: Record<PlannerKind, ReactNode> = {
    claude: <CliCard cli="claude" />,
    chatgpt: <CliCard cli="codex" />,
    api: <ApiCard inUse={current === "api"} />,
    local: <LocalCard inUse={current === "local"} />,
    none: (
      <p className="muted">
        {model?.state === "ready"
          ? "Atlas does what the fast model is sure of, such as opening an app or pressing a button. It can’t plan longer tasks."
          : "This needs the fast model, which is not on your Mac yet. Atlas then does simple steps only, such as opening an app or pressing a button."}
      </p>
    ),
  };

  return (
    <>
      <div className="cards" role="radiogroup" aria-label="Planner">
        {KINDS.map(({ kind, title, text }) => (
          <div key={kind} className="card" data-open={open === kind}>
            <label className="card-head">
              <input type="radio" className="radio" name={name} checked={open === kind} onChange={() => void pick(kind)} aria-labelledby={`${name}-${kind}-title`} aria-describedby={`${name}-${kind}`} />
              <span className="card-text">
                <span className="card-title" id={`${name}-${kind}-title`}>{title}</span>
                <span className="muted" id={`${name}-${kind}`}>
                  {text}
                </span>
              </span>
              {current === kind && ready !== null && <span className={ready ? "tag" : "tag tag-wait"}>{ready ? "In use" : "Not ready yet"}</span>}
            </label>
            {open === kind && (
              <div className="card-body">
                {details[kind]}
                {planner && current === kind && CLI_OF[kind] && (
                  <p>
                    Model: <strong>{modelName(planner.planner)}</strong>. {settings ? "You can change it below, under Options." : "You can change it in Settings, under Planner."}
                  </p>
                )}
                {current === kind && kind !== "none" && <TestPlanner key={planner?.planner} />}
              </div>
            )}
          </div>
        ))}
      </div>
      {error && <Notice kind="bad">{error}</Notice>}
    </>
  );
}
