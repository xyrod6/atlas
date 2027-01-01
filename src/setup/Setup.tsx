import { useEffect, useRef, useState, type ReactNode } from "react";
import { useAtlas } from "../app/data";
import { goesTo, plannerKind, plannerReady, CLI_OF } from "../app/planner";
import { describe } from "../app/live";
import { onboardingSet } from "../lib/appIpc";
import { onAtlasSay } from "../lib/atlasIpc";
import { visible } from "../components/atlas/ConfirmSheet";
import ModelPanel from "../settings/ModelPanel";
import PermissionRows, { looksAtScreen } from "../settings/PermissionRows";
import PlannerChooser from "../settings/PlannerChooser";
import { useHearsAll, useNamed } from "../settings/switches";
import VoicePanel from "../settings/VoicePanel";
import Icon from "../ui/Icon";
import { Notice } from "../ui/controls";
import TalkPad from "../ui/TalkPad";
import Frame from "../app/Frame";
import WelcomeScene from "./WelcomeScene";

export const STEPS = ["welcome", "permissions", "planner", "voice", "model", "try"] as const;
export type Step = (typeof STEPS)[number];

const NAME: Record<Step, string> = { welcome: "Welcome", permissions: "Permissions", planner: "Planner", voice: "Voice", model: "Fast model", try: "Try it" };

/** Where the person was, so that the setup goes on there: also after the restart that Screen Recording needs. */
const PLACE = "atlas.setup.step";
const savedStep = (): Step => STEPS.find((s) => s === localStorage.getItem(PLACE)) ?? "welcome";

function Page({ title, lead, children }: { title: string; lead: string; children: ReactNode }) {
  const heading = useRef<HTMLHeadingElement>(null);
  // A new page is read out from its heading.
  useEffect(() => heading.current?.focus(), []);
  return (
    <div className="page">
      <h1 ref={heading} tabIndex={-1}>
        {title}
      </h1>
      <p className="lead">{lead}</p>
      {children}
    </div>
  );
}

/** Harmless things to say first. */
const EXAMPLES = ["Open Notes and start a new note", "Make the text bigger", "What does this button do?"];
/** As they have to be said: with the name first where the person wants that. */
export const examples = (named: boolean): string[] => (named ? EXAMPLES.map((e) => `Atlas, ${e[0].toLowerCase()}${e.slice(1)}`) : EXAMPLES);

/** Nothing is drawn on the screen during the setup, so this page shows what Atlas says. `complete`: nothing from the pages before is missing; `ready`: Atlas runs, too. Nobody is invited to talk before Atlas can hear and act. */
function TryIt({ complete, ready }: { complete: boolean; ready: boolean }) {
  const { activity, live, switching, setEnabled } = useAtlas();
  const named = useNamed();
  const stopped = live?.availability === "stopped";
  useEffect(() => {
    if (stopped) void setEnabled(true);
  }, [stopped, setEnabled]);
  const running = live?.availability === "running";
  const waiting = live === null || stopped || switching;
  const latest = activity.requests[0];
  // What was said before Atlas ran here is over.
  const old = useRef(activity.line);
  useEffect(() => {
    if (!running) old.current = activity.line;
  }, [running, activity.line]);
  const line = running && activity.line !== old.current ? activity.line : null;
  return (
    <>
      {!complete && <Notice kind="warn">Something from the pages before is still missing. Look for the steps without a tick on the left.</Notice>}
      {!running && (waiting ? <p className="muted">Starting Atlas…</p> : <Notice kind="bad">{[describe(live, false).title, live.reason].filter(Boolean).join(": ")}</Notice>)}
      {ready && <TalkPad ready named={named} />}
      {line && <Notice kind={line.failed ? "bad" : "plain"}>{visible(line.text)}</Notice>}
      {latest && (latest.outcome || latest.said) ? (
        <Notice kind={latest.outcome === "ok" || latest.outcome === "unsure" ? "good" : "plain"}>
          “{visible(latest.text)}”: {visible(latest.said ?? "Done")}
        </Notice>
      ) : ready ? (
        <div className="examples">
          <p className="muted">For example:</p>
          <ul>
            {examples(named).map((e) => (
              <li key={e}>“{e}”</li>
            ))}
          </ul>
        </div>
      ) : null}
      <p className="muted small">Atlas asks before it sends, deletes or buys something. Press Esc twice and it stops at once.</p>
    </>
  );
}

/** `service`: who gets it; null: nobody. */
function WhatLeaves({ service }: { service: string | null }) {
  const hearsAll = useHearsAll();
  return (
    <Notice kind="private">
      {service === null
        ? "With this choice, your requests and your screen stay on your Mac."
        : hearsAll
          ? `While Atlas is on, every sentence it hears goes to ${service}, with what is on the screen, also one meant for somebody else in the room.`
          : `While you talk to Atlas and while it works, your request and what is on the screen go to ${service}.`}
    </Notice>
  );
}

/** The first start, one thing per page. Every page can be left for later, and nothing has to be confirmed twice: the
 *  pages notice by themselves when something is done. */
export default function Setup({ onLeave }: { onLeave: () => void }) {
  const { live, permissions, screen, voice, planner, provider, probes, model, setInfo } = useAtlas();
  const [step, setStep] = useState<Step>(savedStep);
  const scroller = useRef<HTMLDivElement>(null);
  const at = STEPS.indexOf(step);
  const [problem, setProblem] = useState<string | null>(null);
  useEffect(() => {
    if (problem) scroller.current?.scrollTo?.(0, 0);
  }, [problem]);
  const go = (s: Step) => {
    localStorage.setItem(PLACE, s);
    setStep(s);
    setProblem(null);
    scroller.current?.scrollTo?.(0, 0);
  };

  // No speech bubble can say during the setup why a press of the keys did nothing, so this window does.
  const running = live?.availability === "running";
  useEffect(() => {
    if (running) setProblem(null);
  }, [running]);
  const shownBelow = running && step === "try";
  useEffect(() => {
    if (shownBelow) return;
    let gone = false;
    let off: (() => void) | null = null;
    void onAtlasSay((e) => e.kind === "error" && setProblem(e.text)).then((f) => {
      if (gone) f?.();
      else off = f;
    });
    return () => {
      gone = true;
      off?.();
    };
  }, [shownBelow]);

  const kind = planner ? plannerKind(planner.planner) : null;
  const probe = (kind && CLI_OF[kind] && probes[CLI_OF[kind]]) || null;
  const done: Record<Step, boolean> = {
    welcome: at > 0,
    permissions: permissions?.accessibility === true && permissions.screen_recording && screen !== null && screen !== "asking" && screen.ok && voice?.microphone === "granted",
    planner: planner !== null && plannerReady(planner.planner, provider, probe, model) === true,
    voice: voice?.state === "ready" && voice.mode !== "off",
    model: model?.state === "ready",
    try: false,
  };
  const complete = permissions?.accessibility === true && voice?.microphone === "granted" && done.voice && done.planner;
  const ready = complete && running;

  const finish = async () => {
    const r = await onboardingSet(true);
    if (!r.ok) return setProblem(r.error);
    setInfo(r.value);
    localStorage.removeItem(PLACE);
    onLeave();
  };

  const service = planner ? goesTo(planner.planner, provider, planner.local_url) : null;
  const pages: Record<Step, ReactNode> = {
    welcome: (
      <Page title="Say what you want done" lead="Atlas clicks, types and scrolls for you, in the apps you already have.">
        <WelcomeScene />
        <p className="muted">Setting it up takes a few minutes. You can leave at any point and go on later.</p>
      </Page>
    ),
    permissions: (
      <Page title="Let Atlas see, hear and click" lead={`macOS asks you for three permissions. ${looksAtScreen(voice?.mode)}`}>
        <PermissionRows />
      </Page>
    ),
    planner: (
      <Page title="Choose a planner" lead="The planner is a large model. It works out what has to happen when a request takes some thinking.">
        {kind !== null && <WhatLeaves service={service} />}
        <PlannerChooser />
      </Page>
    ),
    voice: (
      <Page title="Talk to Atlas" lead="Atlas is used by voice. A speech model on your Mac turns what you say into text.">
        <VoicePanel />
      </Page>
    ),
    model: (
      <Page title="Add the fast model" lead="Recommended. Sleight-2B is a small model that runs on your Mac and makes Atlas a lot quicker with simple steps.">
        <ModelPanel />
      </Page>
    ),
    try: (
      <Page title="Try it" lead={ready ? "That’s all. From now on this works in every app." : "This is where you say your first request."}>
        <TryIt complete={complete} ready={ready} />
      </Page>
    ),
  };

  const loading = (step === "voice" && voice?.state === "installing") || (step === "model" && model?.state === "installing");
  const next = STEPS[at + 1];
  const open = !done[step] && step !== "welcome" && step !== "try";
  return (
    <Frame
      side={
        <nav aria-label="Setup">
          <ol className="setup-steps">
            {STEPS.map((s, i) => (
              <li key={s}>
                <button type="button" className="nav-item" aria-current={s === step ? "step" : undefined} data-done={done[s]} onClick={() => go(s)}>
                  <span className="step-mark">{done[s] ? <Icon name="check" size={12} /> : i + 1}</span>
                  {NAME[s]}
                  {done[s] && <span className="sr-only">(done)</span>}
                </button>
              </li>
            ))}
          </ol>
        </nav>
      }
      sideFoot={
        <button type="button" className="link quiet" onClick={onLeave}>
          Finish later
        </button>
      }
      scroller={scroller}
      foot={
        <div className="setup-foot">
          {at > 0 && (
            <button type="button" className="btn" onClick={() => go(STEPS[at - 1])}>
              Back
            </button>
          )}
          <span className="muted small setup-next">{loading ? "You can go on; the download continues." : next ? `Next: ${NAME[next]}` : ""}</span>
          {next ? (
            <button type="button" className={open && !loading ? "btn" : "btn btn-primary"} onClick={() => go(next)}>
              {step === "welcome" ? "Get started" : open && !loading ? "Do this later" : "Continue"}
            </button>
          ) : (
            <button type="button" className="btn btn-primary" onClick={() => void finish()}>
              Finish
            </button>
          )}
        </div>
      }
    >
      {problem && (
        <div className="page setup-problem">
          <Notice kind="bad">{problem}</Notice>
        </div>
      )}
      <div key={step}>{pages[step]}</div>
    </Frame>
  );
}
