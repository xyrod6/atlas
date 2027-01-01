import { useCallback, useEffect, useState } from "react";
import { atlasConfirmRespond, onAtlasConfirm, type AtlasConfirmEvent, type AtlasDecision } from "../../lib/atlasIpc";
import { confirmHint, type HowToTalk } from "./atlasStatus";
// The list of the Rust side (src-tauri/src/atlas/hidden.rs).
import hidden from "../../../src-tauri/src/atlas/hidden_chars.json";

// setTimeout stores its delay as a 32-bit int; a longer one fires at once. The effect re-arms after an early wake.
const MAX_TIMEOUT_MS = 2_147_483_647;

// Characters that nobody sees or that reorder the words around them: left raw, they could hide a part of the question.
const HIDDEN_CHARS = new RegExp(`[${hidden.ranges.map(([a, b]) => `\\u{${a}}-\\u{${b}}`).join("")}]`, "gu");

/** Plain text with the hidden characters written as their code, in lower case: `\uXXXX`, or `\u{XXXXX}` for a longer one.
 *  A literal backslash text is left alone: the Rust side already escapes, so nothing is escaped twice. */
export function visible(text: string): string {
  return text.replace(HIDDEN_CHARS, (c) => {
    const code = c.codePointAt(0)!.toString(16);
    return code.length > 4 ? `\\u{${code}}` : `\\u${code.padStart(4, "0")}`;
  });
}

/** Return allows something only after this long without any key: the window comes to the front by itself, perhaps while the
 *  person types, and then the key was meant for something else. */
const PAUSE_MS = 1000;

/** What a question is about when that is a message, a command, an address or a path: the person decides about every part of
 *  it. */
const NAMES: Record<string, RegExp> = {
  lexicon: /^(Send in "[^"]*": )(.+)$/s,
  command: /^([^:]+: )(.+)$/s,
  address: /^(Open the link )(.+)$/s,
  outside_apps: /^(Open the program )(.+)$/s,
};

/** The question, whole, with what it is about set apart as code. */
function Question({ reason, summary }: { reason: string; summary: string }) {
  const parts = NAMES[reason]?.exec(visible(summary));
  return (
    <div className="confirm-question" data-testid="atlas-confirm-summary">
      {parts ? (
        <>
          <strong>{parts[1]}</strong>
          {/* A long one scrolls, so it has to be reachable with the keys. */}
          <code tabIndex={0}>{parts[2]}</code>
        </>
      ) : (
        <strong>{visible(summary)}</strong>
      )}
    </div>
  );
}

/** Atlas' question before a step that is hard to undo, in the main window: what it is about to do, and the answer. The
 *  person can also answer with a key or by voice (`confirmHint`; the bubble on the screen asks the same). One request at a time, oldest first.
 *  It goes when the backend closes it (answered, cancelled, expired) or at its own expiry, which never approves
 *  anything. It takes no focus and no key of its own, so nothing typed elsewhere can answer it by accident. Only a
 *  question that no other place shows whole (`in_window`) is answered by Return and Esc here. Atlas cannot press the buttons: its own windows are refused as targets. Everything shown is untrusted text (an app's own labels). */
export default function ConfirmSheet({ voice = null }: { voice?: HowToTalk | null }) {
  const [queue, setQueue] = useState<AtlasConfirmEvent[]>([]);
  const [now, setNow] = useState(() => Date.now());

  const remove = useCallback((id: string) => {
    setQueue((q) => (q.some((r) => r.id === id) ? q.filter((r) => r.id !== id) : q));
  }, []);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;
    void onAtlasConfirm((e) => {
      if (e.type === "confirm_closed") {
        remove(e.id);
        return;
      }
      // Already expired on arrival: never shown (it could not be approved in time anyway).
      if (e.expires_at_ms <= Date.now()) return;
      setQueue((q) => (q.some((r) => r.id === e.id) ? q : [...q, e]));
    }).then((off) => {
      if (cancelled) off?.();
      else unlisten = off;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [remove]);

  // Dismiss locally at the earliest expiry. The backend sends its own `confirm_closed (expired)` later; an
  // unknown id is ignored then.
  useEffect(() => {
    if (queue.length === 0) return;
    setNow(Date.now());
    const next = Math.min(...queue.map((r) => r.expires_at_ms));
    const t = setTimeout(
      () => setQueue((q) => q.filter((r) => r.expires_at_ms > Date.now())),
      Math.min(Math.max(next - Date.now(), 0), MAX_TIMEOUT_MS),
    );
    const beat = setInterval(() => setNow(Date.now()), 1000);
    return () => {
      clearTimeout(t);
      clearInterval(beat);
    };
  }, [queue]);

  const head = queue[0];
  const keysFor = head?.in_window ? head.id : null;
  useEffect(() => {
    if (keysFor === null) return;
    let last = Date.now();
    const busy = () => {
      last = Date.now();
    };
    const onKey = (e: KeyboardEvent) => {
      const paused = Date.now() - last >= PAUSE_MS;
      busy();
      if (e.repeat || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey || (e.key !== "Enter" && e.key !== "Escape")) return;
      // Return on a button or a link presses that.
      if (e.key === "Enter" && (!paused || (e.target instanceof Element && e.target.closest("button, a, input, select, textarea, summary")))) return;
      e.preventDefault();
      remove(keysFor);
      void atlasConfirmRespond(keysFor, e.key === "Enter" ? "once" : "deny");
    };
    window.addEventListener("keydown", onKey);
    // What was typed elsewhere before is not seen here.
    window.addEventListener("focus", busy);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("focus", busy);
    };
  }, [keysFor, remove]);

  if (!head) return null;
  const answer = (decision: AtlasDecision) => {
    remove(head.id);
    void atlasConfirmRespond(head.id, decision);
  };
  const seconds = Math.max(0, Math.ceil((head.expires_at_ms - now) / 1000));
  return (
    <div className="confirm" data-testid="atlas-confirm" role="group" aria-label="Atlas asks first">
      <div className="confirm-text" aria-live="polite">
        <Question reason={head.reason} summary={head.summary} />
        <span className="muted" data-testid="atlas-confirm-app">
          in {visible(head.app)}
        </span>
      </div>
      <p className="muted small" data-testid="atlas-confirm-hint">
        {head.in_window ? "Read all of it, then choose here. Return allows it, Esc refuses it." : `${confirmHint(voice)} Or choose here.`} Without an answer Atlas won’t do it <span className="tabular nowrap" aria-hidden="true">({seconds}&nbsp;s)</span>.
      </p>
      <div className="row-actions">
        <button type="button" className="btn" onClick={() => answer("deny")}>
          Don’t allow
        </button>
        <button type="button" className="btn btn-primary" onClick={() => answer("once")}>
          Allow
        </button>
      </div>
    </div>
  );
}
