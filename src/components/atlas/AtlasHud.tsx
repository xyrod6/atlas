import { useCallback, useEffect, useRef, useState, type MouseEvent } from "react";
import {
  atlasHudDrag,
  atlasHudPill,
  atlasHudReset,
  atlasHudSetMode,
  atlasGetStatus,
  atlasSetEnabled,
  onAtlasLayout,
  onAtlasSay,
  onAtlasState,
  type AtlasAvailability,
  type AtlasHudMode,
  type AtlasVoice,
} from "../../lib/atlasIpc";
import { onVoice } from "../../lib/appIpc";
import AtlasGlyph, { type Glyph } from "./AtlasGlyph";
import { atlasStatus, type AtlasActivity } from "./atlasStatus";
import { usePulse } from "./usePulse";
import "./atlas.css";

const ERROR_MS = 10_000;
const PULSE_CALM_MS = 900;
const PULSE_HEARING_MS = 350;
/** The shape of each state, so that none of them is told by its colour alone. */
const GLYPH: Record<AtlasActivity, Glyph> = {
  listening: "mic",
  hearing: "wave",
  ready: "ready",
  blocked: "lock",
  paused: "pause",
  stopped: "stop",
  waiting: "question",
  thinking: "dots",
  acting: "cursor",
  error: "alert",
};

/** A subscription that resolves after cleanup is unsubscribed at once. */
function useSubscriptions(subscribe: () => Promise<(() => void) | null>[]) {
  const make = useRef(subscribe);
  make.current = subscribe;
  useEffect(() => {
    let cancelled = false;
    const offs: ((() => void) | null)[] = [];
    for (const p of make.current()) {
      void p.then((off) => {
        if (cancelled) off?.();
        else offs.push(off);
      });
    }
    return () => {
      cancelled = true;
      for (const off of offs) off?.();
    };
  }, []);
}

/** The mic and the switch of Atlas. It has no text: its shape and colour are its state. It stays while Atlas is off,
 *  so that it can be switched on again here. */
export default function AtlasHud({ macos }: { macos?: string }) {
  const [uiState, setUiState] = useState("idle");
  const [reason, setReason] = useState<string | null>(null);
  // Set at once: a status reply that an event has overtaken must not bring an older state back.
  const newer = useRef(false);
  // null until the first status or state event answers.
  const [voice, setVoice] = useState<AtlasVoice | null>(null);
  const [mic, setMic] = useState(false);
  // The last failure Atlas reported: the dot is red while it stands.
  const [error, setError] = useState<string | null>(null);
  const [target, setTarget] = useState<string | null>(null);
  const [availability, setAvailability] = useState<AtlasAvailability | null>(null);
  const running = availability === "running";
  const off = availability === "stopped";

  const ask = useCallback(async () => {
    const st = await atlasGetStatus();
    if (!st) return;
    setVoice((v) => v ?? st.voice);
    if (st.target_app) setTarget((t) => t ?? st.target_app ?? null);
    // An event that already arrived is newer than this reply.
    if (newer.current) return;
    setAvailability(st.availability);
    setUiState(st.state);
    setReason(st.reason);
  }, []);

  useSubscriptions(() => [
    onAtlasState((e) => {
      newer.current = true;
      setUiState(e.state);
      setReason(e.reason);
      setVoice(e.voice);
      if (e.target_app !== undefined) setTarget(e.target_app);
      if (e.state === "listening" || e.state === "thinking" || e.state === "acting") setError(null);
      setAvailability("running");
    }),
    onVoice((v) => setMic(v.listening)),
    onAtlasSay((e) => {
      if (e.kind === "error") setError(e.text);
    }),
    onAtlasLayout((e) => {
      if (!e.reset) return;
      newer.current = false;
      setUiState("idle");
      setReason(null);
      setError(null);
      setTarget(null);
      void ask();
    }),
  ]);

  useEffect(() => void ask(), [ask]);

  const switching = useRef(false);
  const turn = async (on: boolean) => {
    if (switching.current) return;
    switching.current = true;
    const st = await atlasSetEnabled(on);
    switching.current = false;
    if (!st) return;
    newer.current = true;
    // Atlas that could not start stays "Off" here, to be tried again; its window says what is missing.
    setAvailability(st.availability === "running" ? "running" : "stopped");
    setUiState(st.state);
    setReason(st.reason);
  };

  useEffect(() => {
    if (error === null) return;
    const t = setTimeout(() => setError(null), ERROR_MS);
    return () => clearTimeout(t);
  }, [error]);

  const { activity, label } = atlasStatus({ state: running ? uiState : "idle", reason, voice, mic, target, error, macos });
  // An open microphone is never hidden behind what else Atlas does.
  const live = mic && activity !== "listening" && activity !== "hearing";
  // Waiting for a moment on the screen can take long: no beat then.
  const beating = activity === "hearing" || (activity === "thinking" && uiState !== "waiting") || activity === "listening";
  const pulse = usePulse(running && beating, activity === "hearing" ? PULSE_HEARING_MS : PULSE_CALM_MS);
  const visible = running || off;
  // Never interactive: a confirmation is answered by voice, so the window never takes the mouse or the keyboard.
  const mode: AtlasHudMode = !visible ? "hidden" : "passive";

  // Sent on change only, and never while the window is already hidden (it starts hidden).
  const sent = useRef<AtlasHudMode>("hidden");
  useEffect(() => {
    if (mode === sent.current) return;
    sent.current = mode;
    void atlasHudSetMode(mode);
  }, [mode]);
  useEffect(
    () => () => {
      if (sent.current !== "hidden") void atlasHudSetMode("hidden");
    },
    [],
  );

  // The backend places the pill, not the box, where the person parked it, and takes the mouse only over the pill.
  const pillRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = pillRef.current;
    if (!visible || !el) return;
    const report = () => {
      const r = el.getBoundingClientRect();
      if (r.width > 0 && r.height > 0) void atlasHudPill(r.left, r.top, r.width, r.height);
    };
    report();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(report);
    ro.observe(el);
    return () => ro.disconnect();
  }, [visible]);

  // The second press of a double click is left alone, so that the double click can reset the place.
  const onGripDown = (e: MouseEvent) => {
    if (!visible || e.button !== 0 || e.ctrlKey || e.metaKey || e.altKey || e.shiftKey || e.detail >= 2) return;
    void atlasHudDrag();
  };
  const onGripDoubleClick = () => {
    if (visible) void atlasHudReset();
  };

  // The HUD is a bare WKWebView: a right click would open WebKit's own menu (Reload, Inspect Element).
  const onGripContextMenu = (e: MouseEvent) => e.preventDefault();

  const keepFromGrip = (e: MouseEvent) => e.stopPropagation();

  return (
    <div className="atlas-hud" data-testid="atlas-hud" data-mode={mode}>
      <div
        ref={pillRef}
        className="atlas-pill"
        role="group"
        aria-label="Atlas mic"
        data-visible={visible ? "true" : "false"}
        data-off={off ? "true" : undefined}
        data-hud-grip
        onMouseDown={onGripDown}
        onContextMenu={onGripContextMenu}
        onDoubleClick={onGripDoubleClick}
      >
        {off && <span className="atlas-hud-off">Off</span>}
        {running && (
          <span
            className="atlas-hud-mic"
            data-testid="atlas-hud-mic"
            data-activity={activity}
            data-pulse={pulse ? "high" : "low"}
            role="img"
            aria-label={label}
          >
            <AtlasGlyph glyph={GLYPH[activity]} />
          </span>
        )}
        {running && live && (
          <span className="atlas-hud-live" data-testid="atlas-hud-live">
            <AtlasGlyph glyph="mic" size={9} />
          </span>
        )}
        {visible && (
          <button
            type="button"
            className="atlas-hud-switch"
            aria-label={off ? "Turn Atlas on" : "Turn Atlas off"}
            onMouseDown={keepFromGrip}
            onDoubleClick={keepFromGrip}
            // The second click of a double click would undo the first.
            onClick={(e) => e.detail < 2 && void turn(off)}
          >
            <AtlasGlyph glyph="power" size={11} />
          </button>
        )}
      </div>
    </div>
  );
}
