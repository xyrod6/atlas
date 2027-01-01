import { useEffect, useId, useState, type FormEvent, type ReactNode } from "react";
import { useAtlas } from "../app/data";
import { CLAUDE_MODELS, CLAUDE_RECOMMENDED, goesTo, modelName, plannerKind, plannerModel } from "../app/planner";
import { atlasHudReset, type AtlasPolicyStatus } from "../lib/atlasIpc";
import { appCredits, appsList, clearLogs, licensesOpen, logsOpen, plannerChoose, policySet, type Credit, type InstalledApp } from "../lib/appIpc";
import Mark from "../ui/Mark";
import { ExternalLink, Group, Notice, Row, Segmented, SwitchRow } from "../ui/controls";
import { appName, findApps } from "./apps";
import ModelPanel from "./ModelPanel";
import PermissionRows, { looksAtScreen } from "./PermissionRows";
import PlannerChooser from "./PlannerChooser";
import { useHearsAll, useSwitches } from "./switches";
import VoicePanel from "./VoicePanel";

function Page({ title, lead, children }: { title: string; lead?: string; children: ReactNode }) {
  return (
    <div className="page">
      <h1>{title}</h1>
      {lead && <p className="lead">{lead}</p>}
      {children}
    </div>
  );
}

export function GeneralPage({ onSetup }: { onSetup: () => void }) {
  const { live, switching, setEnabled } = useAtlas();
  const { settings, change } = useSwitches();
  const on = live?.availability === "running" || live?.availability === "needs_permission";
  return (
    <Page title="General">
      <Group>
        <SwitchRow label="Atlas" hint="When it is off, Atlas does not listen and does not look at your screen." checked={on} disabled={live === null || switching} onChange={(v) => void setEnabled(v)} />
        <SwitchRow label="Sounds" hint="A short tone when Atlas starts to listen, finishes or needs you." checked={settings?.sounds ?? true} disabled={!settings} onChange={(sounds) => change({ sounds })} />
      </Group>
      <Group>
        <Row label="The dot on your screen" hint="It shows what Atlas is doing. Drag it where you like.">
          <button type="button" className="btn" onClick={() => void atlasHudReset()}>
            Put it back
          </button>
        </Row>
        <Row label="Setup" hint="Go through the first steps once more. Nothing is lost.">
          <button type="button" className="btn" onClick={onSetup}>
            Open the setup
          </button>
        </Row>
      </Group>
    </Page>
  );
}

export function VoicePage() {
  return (
    <Page title="Voice" lead="A speech model on your Mac turns what you say into text.">
      <VoicePanel settings />
      <p className="muted small">
        The speech model is Parakeet v3 by NVIDIA (CC BY 4.0). It understands 25 European languages. <ExternalLink to="speech">About the model</ExternalLink>
      </p>
    </Page>
  );
}

const EFFORTS = [
  { value: "low", label: "Low" },
  { value: "medium", label: "Medium" },
  { value: "high", label: "High" },
  { value: "xhigh", label: "Extra high" },
  { value: "max", label: "Maximum" },
];

function PlannerOptions() {
  const { planner, setPlanner } = useAtlas();
  const [error, setError] = useState<string | null>(null);
  const [typed, setTyped] = useState<string | null>(null);
  const id = useId();
  const kind = planner ? plannerKind(planner.planner) : null;
  if (!planner || kind === null || kind === "none") return null;
  const choose = async (value: string, effort?: string) => {
    const r = await plannerChoose(value, { effort });
    if (r.ok) setPlanner(r.value);
    setTyped(null);
    setError(r.ok ? null : r.error);
  };
  const known = CLAUDE_MODELS.some((m) => m.value === planner.planner);
  const model = plannerModel(planner.planner);
  return (
    <Group title="Options" foot="Changes count from your next request on.">
      {kind === "claude" && (
        <Row label="Model" hint="Sonnet uses less of your plan’s limit." htmlFor={`${id}-model`}>
          <select id={`${id}-model`} className="select" value={planner.planner} onChange={(e) => void choose(e.target.value)}>
            {CLAUDE_MODELS.map((m) => (
              <option key={m.value} value={m.value}>
                {m.value === CLAUDE_RECOMMENDED ? `${m.name} (recommended)` : m.name}
              </option>
            ))}
            {!known && <option value={planner.planner}>{modelName(planner.planner)}</option>}
          </select>
        </Row>
      )}
      {kind === "chatgpt" && (
        <Row label="Model" hint="“default” is the one that Codex chooses." htmlFor={`${id}-model`}>
          <input
            id={`${id}-model`}
            className="input input-short"
            value={typed ?? model}
            spellCheck={false}
            onChange={(e) => setTyped(e.target.value)}
            onBlur={() => typed !== null && void choose(`chatgpt:${typed.trim() || "default"}`)}
            onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
          />
        </Row>
      )}
      <Row label="Effort" hint="How long the planner thinks. Low answers fastest." htmlFor={`${id}-effort`}>
        <select id={`${id}-effort`} className="select" value={planner.effort} onChange={(e) => void choose(planner.planner, e.target.value)}>
          {EFFORTS.map((x) => (
            <option key={x.value} value={x.value}>
              {x.label}
            </option>
          ))}
          {!EFFORTS.some((x) => x.value === planner.effort) && <option value={planner.effort}>{planner.effort}</option>}
        </select>
      </Row>
      {error && (
        <div className="pad">
          <Notice kind="bad">{error}</Notice>
        </div>
      )}
    </Group>
  );
}

export function PlannerPage() {
  return (
    <Page title="Planner" lead="The large model that works out what has to happen. It gets your request and what is on the screen.">
      <PlannerChooser settings />
      <PlannerOptions />
    </Page>
  );
}

export function ModelPage() {
  return (
    <Page title="Fast model" lead="Sleight-2B, a small model that runs on your Mac and does the simple steps.">
      <ModelPanel settings />
      <p className="muted small">
        <ExternalLink to="sleight">About Sleight-2B</ExternalLink>
      </p>
    </Page>
  );
}

export function AppsPage() {
  const { policy, policyError, setPolicy } = useAtlas();
  const [apps, setApps] = useState<InstalledApp[]>([]);
  const [listed, setListed] = useState(true);
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  const id = useId();
  useEffect(() => void appsList().then((r) => (r.ok ? setApps(r.value) : setListed(false))), []);
  const set = async (bundle: string, status: AtlasPolicyStatus) => {
    const r = await policySet(bundle, status);
    if (r.ok) setPolicy(r.value);
    setError(r.ok ? null : r.error);
    return r.ok;
  };
  const add = async (e: FormEvent) => {
    e.preventDefault();
    const found = findApps(apps, text);
    if (found.length === 0) return setError("Atlas doesn’t know this app by name. Enter its bundle identifier, for example com.example.notes.");
    for (const bundle of found) if (!(await set(bundle, "deny"))) return;
    setText("");
  };
  const name = (bundle: string) => appName(apps, bundle);
  const lead = "Atlas may work in every app and asks before it sends, deletes or buys something. Here you can keep it out of an app.";
  if (!policy) {
    return (
      <Page title="App rules" lead={lead}>
        {policyError === null ? <p className="muted">One moment…</p> : <Notice kind="bad">{policyError}</Notice>}
      </Page>
    );
  }
  const rules = [...policy.deny.map((b) => ({ b, status: "deny" as const })), ...policy.allow.map((b) => ({ b, status: "allow" as const }))].sort((x, y) => name(x.b).localeCompare(name(y.b)));
  return (
    <Page title="App rules" lead={lead}>
      <form className="add-app" onSubmit={(e) => void add(e)}>
        <label htmlFor={id} className="sr-only">
          App to keep Atlas out of
        </label>
        <input id={id} className="input" list={`${id}-apps`} value={text} placeholder={listed ? "Name of an app, for example Mail" : "Bundle identifier, for example com.example.notes"} spellCheck={false} autoComplete="off" onChange={(e) => (setText(e.target.value), setError(null))} />
        <datalist id={`${id}-apps`}>
          {apps.map((a) => (
            <option key={`${a.bundle_id} ${a.name}`} value={a.name} />
          ))}
        </datalist>
        <button type="submit" className="btn" disabled={text.trim() === ""}>
          Keep Atlas out
        </button>
      </form>
      {error && <Notice kind="bad">{error}</Notice>}
      {rules.length === 0 ? (
        <p className="empty muted">No rules yet. Atlas asks before risky steps everywhere.</p>
      ) : (
        <Group foot="“Allow” does not skip any question: Atlas still asks before it sends, deletes or buys something.">
          {rules.map(({ b, status }) => (
            <Row key={b} label={name(b)} hint={name(b) === b ? undefined : b}>
              <Segmented
                label={`Rule for ${name(b)}`}
                value={status}
                options={[
                  { value: "deny", label: "Keep out" },
                  { value: "allow", label: "Allow" },
                ]}
                onChange={(s) => void set(b, s)}
              />
              <button type="button" className="btn btn-small" aria-label={`Remove the rule for ${name(b)}`} onClick={() => void set(b, "ask")}>
                Remove
              </button>
            </Row>
          ))}
        </Group>
      )}
    </Page>
  );
}

export function PermissionsPage() {
  const { voice } = useAtlas();
  return (
    <Page title="Permissions" lead={`What macOS lets Atlas do. ${looksAtScreen(voice?.mode)}`}>
      <PermissionRows />
    </Page>
  );
}

export function PrivacyPage() {
  const { planner, provider } = useAtlas();
  const hearsAll = useHearsAll();
  const [done, setDone] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const service = planner ? goesTo(planner.planner, provider, planner.local_url) : null;
  const say = (words: string | null) => (r: { ok: boolean; error?: string }) => {
    setDone(r.ok ? words : null);
    setError(r.ok ? null : (r.error ?? "That did not work."));
  };
  return (
    <Page title="Privacy" lead="Atlas has no server, no account and no telemetry.">
      <Group title="What leaves your Mac">
        <Row
          label="Your requests and your screen"
          hint={`${hearsAll ? "From every sentence Atlas hears, also one meant for somebody else in the room, until the request is done: what was said" : "From the moment you start to talk until the request is done: what you ask"}, the controls and texts of the app in front, a picture of the screen, and what was done so far.`}
        >
          <span className="goes-to">{planner === null ? "…" : service === null ? "Stays on your Mac" : `To ${service}`}</span>
        </Row>
        <Row label="The sound of your voice" hint="It becomes text right here and is never stored.">
          <span className="goes-to">Stays on your Mac</span>
        </Row>
      </Group>
      <Notice kind="private">
        Close what the planner should not see, or keep Atlas out of that app. If nothing may leave your Mac, choose a planner on this Mac or none: the fast model alone does not ensure it.
      </Notice>
      <Group title="Log" foot="The log holds times, counts and error codes. It holds no requests, no typed text and nothing from your screen.">
        <Row label="Log files" hint={done ?? "On your Mac only."}>
          <button type="button" className="btn" onClick={() => void logsOpen().then(say(null))}>
            Show in Finder
          </button>
          <button type="button" className="btn" onClick={() => void clearLogs().then(say("The log is empty now."))}>
            Clear
          </button>
        </Row>
      </Group>
      {error && <Notice kind="bad">{error}</Notice>}
      <p className="muted small">
        <ExternalLink to="privacy">Everything about what goes where</ExternalLink>
      </p>
    </Page>
  );
}

export function AboutPage() {
  const { info } = useAtlas();
  const [credits, setCredits] = useState<Credit[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => void appCredits().then((r) => r.ok && setCredits(r.value)), []);
  return (
    <div className="page about">
      <Mark size={64} />
      <h1>Atlas</h1>
      <p className="muted">{info ? `Version ${info.version}` : ""}</p>
      <p className="lead">Say what you want done. Atlas clicks, types and scrolls for you.</p>
      <Group>
        <Row label="Source code">
          <ExternalLink to="repository">github.com/xyrod6/atlas</ExternalLink>
        </Row>
        <Row label="Sleight-2B, the fast model">
          <ExternalLink to="sleight">huggingface.co/xyrod6/Sleight-2B</ExternalLink>
        </Row>
        {!credits && (
          <Row label="Parakeet v3 by NVIDIA, for speech">
            <ExternalLink to="speech">CC BY 4.0</ExternalLink>
          </Row>
        )}
        <Row label="License of Atlas">
          <ExternalLink to="license">MIT</ExternalLink>
        </Row>
        <Row label="Software and models of others">
          <ExternalLink to="notices">Third-party notices</ExternalLink>
        </Row>
        <Row label="Every license in full" hint="A text file with the licenses of all packages in Atlas.">
          <button type="button" className="btn" onClick={() => void licensesOpen().then((r) => setError(r.ok ? null : r.error))}>
            Open the list
          </button>
        </Row>
      </Group>
      {error && <Notice kind="bad">{error}</Notice>}
      {credits && (
        <Group title="With the work of">
          {credits.map((c, i) => {
            const head = (
              <>
                <span>{c.name}</span>
                <span className="muted">{c.license}</span>
              </>
            );
            return c.text === "" ? (
              <div key={i} className="credit">
                <div className="credit-head">{head}</div>
              </div>
            ) : (
              <details key={i} className="credit">
                <summary className="credit-head">{head}</summary>
                <p className="credit-text">{c.text}</p>
              </details>
            );
          })}
        </Group>
      )}
      <p className="muted small">Product names belong to their owners. Atlas is not connected to any of them.</p>
    </div>
  );
}
