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

// An error turns the dot red for this long, or until the next utterance starts.
const ERROR_MS = 10_000;
// Calm beat while waiting for speech or while Atlas thinks, quicker beat while the person is speaking.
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

/** Subscribe while mounted; a subscription that resolves after cleanup is unsubscribed at once. */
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

/** The floating HUD, rendered by the always-on-top overlay window: a tiny mic and the switch of Atlas (cursor-first UI:
 *  what Atlas says, hears and asks is drawn in a speech bubble at its cursor by the scene windows, see AtlasScene).
 *  Its shape and colour are its state (`data-activity`, worked out by `atlasStatus`): listening (the microphone is open),
 *  hearing (speech started), waiting (for a yes or no), thinking, acting, paused, stopped, ready (the microphone is
 *  closed), blocked, or error (a failure was reported). While the microphone is open and the shape is not a mic itself, a
 *  small mic in its corner says so. It has no text and no tooltip; its aria-label says the same for screen readers. Switched
 *  off by the person, it stays, dimmed, with "Off" in place of the mic, so that it can be switched on again here. The
 *  window is told what to be (`atlasHudSetMode`): passive
 *  (click-through) for as long as Atlas runs or is switched off, so the person always sees whether it hears them, hidden
 *  when Atlas cannot run; it is never interactive, a confirmation is answered by voice. The mouse is caught only over the
 *  pill: on the switch to click it, on the rest to drag it (a press) or put it back (a double click). */
export default function AtlasHud({ macos }: { macos?: string }) {
  const [uiState, setUiState] = useState("idle");
  const [reason, setReason] = useState<string | null>(null);
  // Set at once: a status reply that an event has overtaken must not bring an older state back.
  const newer = useRef(false);
  // null until the first status or state event answers.
  const [voice, setVoice] = useState<AtlasVoice | null>(null);
  // The backend tells every opening and closing of the microphone at once.
  const [mic, setMic] = useState(false);
  // The text of the last failure Atlas reported (a say of kind error): the dot is red while it stands.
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
      // A new utterance starts, or a command is being worked on: the failure before it is over.
      if (e.state === "listening" || e.state === "thinking" || e.state === "acting") setError(null);
      setAvailability("running");
    }),
    onVoice((v) => setMic(v.listening)),
    onAtlasSay((e) => {
      if (e.kind === "error") setError(e.text);
    }),
    onAtlasLayout((e) => {
      // Atlas was turned off: the next run starts with nothing of this one.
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

  // An error is shown for a while, not for good (a new say of kind error restarts the time).
  useEffect(() => {
    if (error === null) return;
    const t = setTimeout(() => setError(null), ERROR_MS);
    return () => clearTimeout(t);
  }, [error]);

  const { activity, label } = atlasStatus({ state: running ? uiState : "idle", reason, voice, mic, target, error, macos });
  // An open microphone is never hidden behind what else Atlas does.
  const live = mic && activity !== "listening" && activity !== "hearing";
  const beating = activity === "hearing" || activity === "thinking" || activity === "listening";
  const pulse = usePulse(running && beating, activity === "hearing" ? PULSE_HEARING_MS : PULSE_CALM_MS);
  // Always shown while Atlas runs, and while it is off.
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

  // Tell the backend where the pill is inside the box: it puts the pill, not the box, where the person parked it,
  // and takes the mouse only over the pill. Reported when the pill shows and whenever it changes size.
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

  // The whole pill but the switch is a grip. A plain left press hands the window to the window server to drag (the backend checks
  // that a left press on the HUD is what is going on); the second press of a double click is left alone so the
  // double click can reset the place.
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
