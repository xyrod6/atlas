// What Atlas is doing right now, from its status and its state events.
import { useCallback, useEffect, useRef, useState } from "react";
import { atlasGetStatus, atlasSetEnabled, onAtlasLayout, onAtlasState, type AtlasAvailability, type AtlasPermissions, type AtlasStatus, type AtlasUiState, type AtlasVoice } from "../lib/atlasIpc";

export interface Live {
  availability: AtlasAvailability;
  state: AtlasUiState;
  /** Whether Atlas could hear the person. Whether the microphone is open is `VoiceStatus.listening`. */
  voice: AtlasVoice;
  reason: string | null;
}

export interface LiveControl {
  /** null until the backend has answered. */
  live: Live | null;
  switching: boolean;
  setEnabled: (on: boolean) => Promise<void>;
  refresh: () => void;
}

const pick = (s: AtlasStatus): Live => ({ availability: s.availability, state: s.state, voice: s.voice, reason: s.reason });

/** An event beats a status reply that arrives later, and means that Atlas runs. Atlas that waits for Accessibility is
 *  started as soon as macOS has granted it, once per wait. */
export function useLive(permissions: AtlasPermissions | null): LiveControl {
  const [live, setLive] = useState<Live | null>(null);
  const [switching, setSwitching] = useState(false);
  const inFlight = useRef(false);
  const newest = useRef(0);

  const refresh = useCallback(() => {
    const mine = ++newest.current;
    void atlasGetStatus().then((s) => {
      if (s && mine === newest.current) setLive(pick(s));
    });
  }, []);

  useEffect(() => {
    const offs: (() => void)[] = [];
    let gone = false;
    const keep = (p: Promise<(() => void) | null>) =>
      void p.then((f) => {
        if (gone) f?.();
        else if (f) offs.push(f);
      });
    refresh();
    keep(
      onAtlasState((e) => {
        newest.current++;
        setLive({ availability: "running", state: e.state, voice: e.voice, reason: e.reason });
      }),
    );
    // Switched off, maybe from the pill or the menu bar. No state event tells that.
    keep(onAtlasLayout((e) => e.reset && refresh()));
    // What keeps Atlas from running can have changed while the person was elsewhere, for example in System Settings.
    window.addEventListener("focus", refresh);
    return () => {
      gone = true;
      for (const off of offs) off();
      window.removeEventListener("focus", refresh);
    };
  }, [refresh]);

  const setEnabled = useCallback(async (on: boolean) => {
    if (inFlight.current) return;
    inFlight.current = true;
    setSwitching(true);
    const mine = ++newest.current;
    const s = await atlasSetEnabled(on);
    inFlight.current = false;
    setSwitching(false);
    if (s && mine === newest.current) setLive(pick(s));
  }, []);

  const waiting = live?.availability === "needs_permission";
  const tried = useRef(false);
  useEffect(() => {
    if (!waiting) tried.current = false;
    else if (permissions?.accessibility && !tried.current) {
      tried.current = true;
      void setEnabled(true);
    }
  }, [waiting, permissions, setEnabled]);

  return { live, switching, setEnabled, refresh };
}

const WORKING: readonly AtlasUiState[] = ["thinking", "acting", "confirming", "paused"];
/** A request is under way: there is something to stop. */
export const isWorking = (live: Live | null) => live?.availability === "running" && WORKING.includes(live.state);

export type Tone = "off" | "ready" | "busy" | "wait" | "bad";

/** The state in a person's words. `mic`: the microphone is open. */
export function describe(live: Live | null, mic: boolean): { title: string; tone: Tone } {
  if (!live) return { title: "Starting…", tone: "off" };
  switch (live.availability) {
    case "stopped":
      return { title: "Switched off", tone: "off" };
    case "unsupported":
      return { title: "Atlas can’t run on this Mac", tone: "bad" };
    case "failed":
      return { title: "Atlas could not start", tone: "bad" };
    case "needs_permission":
      return { title: "Waiting for your permission", tone: "wait" };
  }
  switch (live.state) {
    case "listening":
      return { title: "Listening", tone: "busy" };
    case "thinking":
      return { title: "Thinking", tone: "busy" };
    case "acting":
      return { title: "Working", tone: "busy" };
    case "confirming":
      return { title: "Waiting for your answer", tone: "wait" };
    case "paused":
      return { title: "Paused while you use the Mac", tone: "wait" };
    case "needs_permission":
      return { title: "Waiting for your permission", tone: "wait" };
    case "killed":
      return { title: "Stopped", tone: "off" };
    default:
      return mic ? { title: "Listening", tone: "busy" } : { title: "Ready", tone: "ready" };
  }
}
