// Read by both the mic and the speech bubble, so that the two never disagree.

import type { VoiceStatus } from "../../lib/appIpc";
import type { AtlasReceiptEvent, AtlasVoice } from "../../lib/atlasIpc";
import { accessName } from "../../lib/macos";
import { spokenShortcut } from "../../lib/shortcut";

export type HowToTalk = Pick<VoiceStatus, "mode" | "shortcut">;

/** A spoken yes counts only while the keys are held: with the microphone left on, a loudspeaker could say it. */
export function confirmHint(talk: HowToTalk | null): string {
  switch (talk?.mode) {
    case "hold":
      return `Hold ${spokenShortcut(talk.shortcut)} and say yes or no, or press Return.`;
    case "toggle":
    case "always":
      return "Press Return to allow it, or say no.";
    default:
      return "Press Return to allow it, or Esc to refuse.";
  }
}

/** No voice and no key outside the window allow a question that is too long for the bubble. */
export const READ_IN_WINDOW = "Read all of it in the Atlas window, and allow it there.";

export type AtlasActivity =
  | "stopped"
  | "blocked"
  | "error"
  | "paused"
  | "hearing"
  | "waiting"
  | "thinking"
  | "acting"
  | "listening"
  | "ready";

/** The backend's pause for Secure Event Input is not a takeover and must not read like one. */
export function standingNotice(state: string, reason: string | null, macos = ""): string | null {
  if (state === "paused") {
    const why = reason && /secure input/i.test(reason) ? "password field active" : "you're typing or moving";
    return `Paused: ${why}.`;
  }
  if (state === "killed") return "Stopped. Ask me something to start again.";
  if (state === "needs_permission") return `Atlas needs ${accessName(macos)}. I'll start as soon as you turn it on.`;
  return null;
}

export interface StatusIn {
  state: string;
  reason: string | null;
  /** Whether Atlas could hear the person (`connected`), not whether it listens. null: not known yet. */
  voice: AtlasVoice | null;
  mic: boolean;
  target: string | null;
  error: string | null;
  macos?: string;
}

/** The one thing to show: the most specific state wins. A stopped, blocked or paused Atlas comes first whatever the
 *  voice does, and it claims to listen only while the microphone is open. */
export function atlasStatus({ state, reason, voice, mic, target, error, macos }: StatusIn): { activity: AtlasActivity; label: string } {
  const notice = standingNotice(state, reason, macos);
  if (notice !== null) return { activity: state === "killed" ? "stopped" : state === "paused" ? "paused" : "blocked", label: notice };
  if (error !== null) return { activity: "error", label: error };
  if (state === "listening" && (voice === null || voice === "connected")) return { activity: "hearing", label: "Hearing you" };
  if (state === "confirming") return { activity: "waiting", label: "Waiting for your yes or no" };
  if (state === "thinking") return { activity: "thinking", label: "Thinking…" };
  if (state === "waiting") return { activity: "thinking", label: "Waiting for the right moment" };
  if (state === "acting") return { activity: "acting", label: "Working…" };
  if (mic) return { activity: "listening", label: target ? `Listening… \u2192 ${target}` : "Listening…" };
  return { activity: "ready", label: "Ready" };
}

export interface Outcome {
  /** "unsure": it was done, but nothing on the screen showed it. */
  kind: "ok" | "unsure" | "fail" | "stopped";
  text: string;
}

const CHANGED = "The screen changed, so I couldn't do it. Please ask again.";
const FAILED: Record<string, string> = {
  snapshot_failed: "I couldn't read that app's window. Try again.",
  not_fresh: CHANGED,
  refused_not_fresh: CHANGED,
  refused_stale_ref: CHANGED,
  not_performed_invalid_element: "I couldn't find that, so I didn't do it.",
  secure_input: "A password field has the keyboard, so I couldn't do it.",
  spotlight_not_open: "Spotlight didn't open, so I couldn't do it.",
  spotlight_lost_focus: "Spotlight closed too early, so I couldn't do it.",
};

/** For a task that said nothing itself; null: it ended before anything was done. */
export function outcomeOf(receipt: AtlasReceiptEvent | null): Outcome {
  if (!receipt || receipt.reason === "interrupted" || receipt.reason === "refused_stale_epoch" || receipt.reason === "refused_user_active") {
    return { kind: "stopped", text: "Stopped." };
  }
  if (receipt.disposition === "delivered_verified") return { kind: "ok", text: "Done" };
  if (receipt.disposition === "delivered_unverified") return { kind: "unsure", text: "Done, but I couldn't check it." };
  return { kind: "fail", text: FAILED[receipt.reason ?? ""] ?? "I couldn't do that." };
}
