import { useAtlas } from "../app/data";
import { issues, type Issue, type Page } from "../app/issues";
import { isWorking } from "../app/live";
import { CLI_OF, plannerKind } from "../app/planner";
import type { Request } from "../app/activity";
import { atlasStop } from "../lib/atlasIpc";
import { visible } from "../components/atlas/ConfirmSheet";
import { useNamed } from "../settings/switches";
import { examples } from "../setup/Setup";
import Icon, { type IconName } from "../ui/Icon";
import { Switch } from "../ui/controls";
import TalkPad from "../ui/TalkPad";
import { describe } from "../app/live";

export function useIssues(): Issue[] {
  const { info, permissions, voice, planner, provider, probes, model, policyError } = useAtlas();
  const kind = planner && plannerKind(planner.planner);
  const cli = kind ? CLI_OF[kind] : undefined;
  return issues({ permissions, voice, planner: planner?.planner ?? null, provider, probe: (cli && probes[cli]) ?? null, model, policyError, macos: info?.macos ?? "" });
}

const OUTCOME: Record<string, { icon: IconName; words: string }> = {
  ok: { icon: "check", words: "Done" },
  unsure: { icon: "question", words: "Done, not checked" },
  fail: { icon: "warning", words: "Didn’t work" },
  stopped: { icon: "stop", words: "Stopped" },
};
const time = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" });

function RequestRow({ r }: { r: Request }) {
  const o = r.outcome && OUTCOME[r.outcome];
  return (
    <li className="request" data-outcome={r.outcome ?? "busy"}>
      <span className="request-mark">{o ? <Icon name={o.icon} /> : <span className="dot" data-tone="busy" />}</span>
      <div>
        <p className="request-text">{visible(r.text)}</p>
        <p className="muted small">
          <span className="sr-only">{o ? `${o.words}. ` : "Under way. "}</span>
          {r.said ? visible(r.said) : (o?.words ?? "Working on it…")}
        </p>
      </div>
      <time className="muted small tabular" dateTime={new Date(r.at).toISOString()}>
        {time.format(r.at)}
      </time>
    </li>
  );
}

export default function Home({ go, setupOpen, onSetup }: { go: (p: Page) => void; setupOpen: boolean; onSetup: () => void }) {
  const { live, switching, setEnabled, activity, voice } = useAtlas();
  const named = useNamed();
  const open = useIssues();
  const on = live?.availability === "running" || live?.availability === "needs_permission";
  const canSwitch = live !== null && live.availability !== "unsupported";
  const blocked = open.some((i) => i.blocks);
  const ready = on && !blocked;
  const state = describe(live, voice?.listening === true);
  // Atlas runs, but something it cannot do without is missing: never "Ready" above that list.
  const { title, tone } = state.tone === "ready" && blocked ? { title: "Almost ready", tone: "wait" } : state;
  return (
    <div className="home">
      <header className="home-head">
        <span className="dot" data-tone={tone} />
        <h1 className="home-state" aria-live="polite">
          {title}
        </h1>
        {live?.availability === "failed" && live.reason && !open.some((i) => i.detail === live.reason) && <span className="muted">{live.reason}</span>}
        <div className="home-side">
          {isWorking(live) && (
            <button type="button" className="btn btn-stop" onClick={() => void atlasStop()}>
              <Icon name="stop" size={14} />
              Stop
            </button>
          )}
          <Switch label="Atlas on" checked={on} disabled={!canSwitch || switching} onChange={(v) => void setEnabled(v)} />
        </div>
      </header>
      {(setupOpen || open.length > 0) && (
        <ul className="issues" aria-label="To do">
          {setupOpen && (
            <li className="issue">
              <Icon name="about" />
              <div>
                <strong>The setup isn’t finished</strong>
                <p className="muted small">You can go on where you were.</p>
              </div>
              <button type="button" className="btn" onClick={onSetup}>
                Go on
              </button>
            </li>
          )}
          {open.map((i) => (
            <li key={i.id} className="issue" data-blocks={i.blocks}>
              <Icon name={i.blocks ? "warning" : "about"} />
              <div>
                <strong>{i.title}</strong>
                <p className="muted small">{i.detail}</p>
              </div>
              <button type="button" className="btn" onClick={() => go(i.page)}>
                {i.action}
              </button>
            </li>
          ))}
        </ul>
      )}
      <TalkPad ready={ready} named={named} />
      <section className="recent" aria-labelledby="recent">
        <h2 className="group-title" id="recent">
          {activity.requests.length > 0 ? "This session" : "Things to say"}
        </h2>
        {activity.requests.length > 0 ? (
          <ul className="group-rows">
            {activity.requests.map((r) => (
              <RequestRow key={r.id} r={r} />
            ))}
          </ul>
        ) : (
          <ul className="sayings">
            {examples(named).map((e) => (
              <li key={e}>“{e}”</li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
}
