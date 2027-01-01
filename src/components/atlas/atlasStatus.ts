// What Atlas is doing, in one place: the mic (AtlasHud) and the speech bubble (AtlasScene) both read it from here, so
// that the two never disagree. Pure: no DOM, no IPC.

import type { VoiceStatus } from "../../lib/appIpc";
import type { AtlasReceiptEvent, AtlasVoice } from "../../lib/atlasIpc";
import { accessName } from "../../lib/macos";
import { spokenShortcut } from "../../lib/shortcut";

/** How the person talks to Atlas now. */
export type HowToTalk = Pick<VoiceStatus, "mode" | "shortcut">;

/** How to answer a question. A spoken yes counts only while the keys are held: with the microphone left on, a voice from
 *  a loudspeaker could say it. A spoken no always counts, and so do the keys. null: not known. */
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

/** In the bubble, the same for a question whose text is too long for it: no voice and no key outside of the window allow
 *  that one. */
export const READ_IN_WINDOW = "Read all of it in the Atlas window, and allow it there.";

/** What the mic shows. Every one has a shape of its own (AtlasGlyph), not only a colour. */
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

/** The notice of a state in which Atlas does not work, for as long as the state lasts; null for any other state. The
 *  backend's keyboard-blind pause (Secure Event Input) is not a takeover and must not read like one. `macos`: its version, which decides what it calls the permission. */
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
  /** The microphone is open right now. */
  mic: boolean;
  /** The app Atlas would act on. */
  target: string | null;
  /** The last failure, while it stands. */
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

/** How a task ended that said nothing itself, from its last receipt (null: it ended before anything was done). */
export function outcomeOf(receipt: AtlasReceiptEvent | null): Outcome {
  if (!receipt || receipt.reason === "interrupted" || receipt.reason === "refused_stale_epoch" || receipt.reason === "refused_user_active") {
    return { kind: "stopped", text: "Stopped." };
  }
  if (receipt.disposition === "delivered_verified") return { kind: "ok", text: "Done" };
  if (receipt.disposition === "delivered_unverified") return { kind: "unsure", text: "Done, but I couldn't check it." };
  return { kind: "fail", text: FAILED[receipt.reason ?? ""] ?? "I couldn't do that." };
}
