// Everything the main window knows, in one place: asked once, kept fresh while it is on screen, handed down by context.
import { createContext, useCallback, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { atlasPermissions, atlasPlannerGet, type AtlasPermissions, type AtlasPlannerSetting, type AtlasPolicy } from "../lib/atlasIpc";
import { appInfo, cliProbe, modelStatus, onModel, onVoice, policyGet, providerGet, screenCheck, voiceStatus, type AppInfo, type Cli, type CliProbe, type DownloadState, type ModelStatus, type Provider, type ScreenCheck, type VoiceStatus } from "../lib/appIpc";
import { useActivity, type Activity } from "./activity";
import { useLive, type LiveControl } from "./live";
import { CLI_OF, plannerKind } from "./planner";

/** While something is still missing that the person is just granting in System Settings. */
const SOON_MS = 1500;
/** Otherwise: a permission can also be taken away. */
const LATER_MS = 15_000;
const PROBE_MS = 4000;
/** While a download waits for room on the disk. */
const ROOM_MS = 5000;

export interface AtlasData extends LiveControl {
  info: AppInfo | null;
  /** Why `info` could not be read. */
  infoError: string | null;
  setInfo: (i: AppInfo) => void;
  permissions: AtlasPermissions | null;
  /** What came of the last look at the screen; "asking" while macOS waits for the person. null: none yet. */
  screen: ScreenCheck | "asking" | null;
  checkScreen: () => void;
  planner: AtlasPlannerSetting | null;
  setPlanner: (p: AtlasPlannerSetting) => void;
  provider: Provider | null;
  setProvider: (p: Provider) => void;
  probes: Partial<Record<Cli, CliProbe>>;
  setProbe: (cli: Cli, p: CliProbe) => void;
  model: ModelStatus | null;
  setModel: (m: ModelStatus) => void;
  voice: VoiceStatus | null;
  setVoice: (v: VoiceStatus) => void;
  /** The app rules. null: not known yet, or `policyError` says why they cannot be read. */
  policy: AtlasPolicy | null;
  policyError: string | null;
  setPolicy: (p: AtlasPolicy) => void;
  activity: Activity;
}

const Context = createContext<AtlasData | null>(null);

export function useAtlas(): AtlasData {
  const d = useContext(Context);
  if (!d) throw new Error("useAtlas outside of AtlasProvider");
  return d;
}

/** Runs `tick` now and then every `ms`, while the window can be seen. */
export function usePoll(tick: () => void, ms: number | null) {
  useEffect(() => {
    if (ms === null) return;
    tick();
    const t = setInterval(() => {
      if (!document.hidden) tick();
    }, ms);
    window.addEventListener("focus", tick);
    return () => {
      clearInterval(t);
      window.removeEventListener("focus", tick);
    };
  }, [tick, ms]);
}

export function AtlasProvider({ children }: { children: ReactNode }) {
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [infoError, setInfoError] = useState<string | null>(null);
  const [permissions, setPermissions] = useState<AtlasPermissions | null>(null);
  const [screen, setScreen] = useState<ScreenCheck | "asking" | null>(null);
  const asking = useRef(false);
  const [planner, setPlanner] = useState<AtlasPlannerSetting | null>(null);
  const [provider, setProvider] = useState<Provider | null>(null);
  const [probes, setProbes] = useState<Partial<Record<Cli, CliProbe>>>({});
  const [model, setModel] = useState<ModelStatus | null>(null);
  const [voice, setVoice] = useState<VoiceStatus | null>(null);
  const [policy, setPolicy] = useState<AtlasPolicy | null>(null);
  const [policyError, setPolicyError] = useState<string | null>(null);
  const live = useLive(permissions);
  const activity = useActivity();

  useEffect(() => {
    let gone = false;
    const offs: (() => void)[] = [];
    const keep = (p: Promise<(() => void) | null>) =>
      void p.then((off) => {
        if (!off) return;
        if (gone) off();
        else offs.push(off);
      });
    void appInfo().then((r) => (r.ok ? setInfo(r.value) : setInfoError(r.error)));
    void atlasPlannerGet().then((p) => p && setPlanner(p));
    void providerGet().then((r) => r.ok && setProvider(r.value));
    void modelStatus().then((r) => r.ok && setModel(r.value));
    keep(onModel(setModel));
    keep(onVoice(setVoice));
    return () => {
      gone = true;
      for (const off of offs) off();
    };
  }, []);

  const askPermissions = useCallback(() => {
    void atlasPermissions().then((p) => p && setPermissions(p));
    void voiceStatus().then((r) => r.ok && setVoice(r.value));
  }, []);
  const missing = !permissions?.accessibility || !permissions.screen_recording || voice?.microphone !== "granted";
  usePoll(askPermissions, missing ? SOON_MS : LATER_MS);

  // One question at a time, also when the page is left and opened again while macOS waits.
  const checkScreen = useCallback(() => {
    if (asking.current) return;
    asking.current = true;
    setScreen("asking");
    void screenCheck().then((r) => {
      asking.current = false;
      setScreen(r.ok ? r.value : { ok: false, error: "failed" });
    });
  }, []);
  const noRecording = permissions?.screen_recording === false;
  useEffect(() => {
    if (noRecording) setScreen(null);
  }, [noRecording]);

  // The rules are in a file, which can be damaged, and repaired again.
  const askPolicy = useCallback(
    () =>
      void policyGet().then((r) => {
        setPolicy(r.ok ? r.value : null);
        setPolicyError(r.ok ? null : r.error);
      }),
    [],
  );
  usePoll(askPolicy, LATER_MS);

  const setProbe = useCallback((cli: Cli, p: CliProbe) => setProbes((old) => ({ ...old, [cli]: p })), []);
  // Whether the program of the chosen planner is there: Home warns when it is not.
  const kind = planner && plannerKind(planner.planner);
  const cli = kind ? CLI_OF[kind] : undefined;
  useEffect(() => {
    if (cli) void cliProbe(cli).then((r) => r.ok && setProbe(cli, r.value));
  }, [cli, setProbe]);

  return (
    <Context.Provider value={{ ...live, info, infoError, setInfo, permissions, screen, checkScreen, planner, setPlanner, provider, setProvider, probes, setProbe, model, setModel, voice, setVoice, policy, policyError, setPolicy, activity }}>
      {children}
    </Context.Provider>
  );
}

/** Looks for `claude` or `codex` again and again until it is there, signed in and a version that Atlas uses, so nobody has to press "check". */
export function useProbe(cli: Cli): CliProbe | null {
  const { probes, setProbe } = useAtlas();
  const probe = probes[cli] ?? null;
  const ask = useCallback(() => void cliProbe(cli).then((r) => r.ok && setProbe(cli, r.value)), [cli, setProbe]);
  usePoll(ask, probe?.installed && probe.signed_in !== false && probe.supported !== false ? null : PROBE_MS);
  return probe;
}

/** The free space can change while a page with a download that has not begun, or broke off, is open. */
export const useRoomPoll = (look: () => void, state: DownloadState | undefined) => usePoll(look, state === "absent" || state === "failed" ? ROOM_MS : null);
