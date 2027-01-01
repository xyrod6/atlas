// The requests of this session and what became of them, worked out from Atlas' events. Kept in memory only.
import { useEffect, useReducer } from "react";
import {
  onAtlasAnswer,
  onAtlasReceipt,
  onAtlasSay,
  onAtlasState,
  onAtlasTranscript,
  type AtlasAnswerEvent,
  type AtlasNotUnderstoodEvent,
  type AtlasReceiptEvent,
  type AtlasSayEvent,
  type AtlasStateEvent,
  type AtlasTranscriptEvent,
} from "../lib/atlasIpc";
import { outcomeOf, type Outcome } from "../components/atlas/atlasStatus";

const MAX_ITEMS = 30;

export interface Request {
  id: number;
  text: string;
  at: number;
  /** null while it is under way. */
  outcome: Outcome["kind"] | null;
  /** What Atlas said about it, or how it ended. */
  said: string | null;
}

export interface Activity {
  /** Newest first. */
  requests: Request[];
  /** The words being heard right now. */
  hearing: string;
  /** The last thing Atlas said that belongs to no request, for example that it cannot hear. */
  line: { text: string; failed: boolean } | null;
}

interface State extends Activity {
  /** Atlas has begun to work on the newest request. */
  live: boolean;
  failed: boolean;
  receipt: AtlasReceiptEvent | null;
  next: number;
}

export type ActivityEvent = { at: number; e: AtlasTranscriptEvent | AtlasNotUnderstoodEvent | AtlasSayEvent | AtlasAnswerEvent | AtlasReceiptEvent | AtlasStateEvent };

export const EMPTY: State = { requests: [], hearing: "", line: null, live: false, failed: false, receipt: null, next: 1 };

const change = (s: State, patch: Partial<Request>): State => {
  const [first, ...rest] = s.requests;
  return first ? { ...s, requests: [{ ...first, ...patch }, ...rest] } : s;
};

const close = (s: State, patch: Partial<Request>): State => ({ ...(s.requests[0]?.outcome === null ? change(s, patch) : s), live: false });

export function reduce(s: State, { at, e }: ActivityEvent): State {
  switch (e.type) {
    case "transcript": {
      if (e.stage === "partial") return { ...s, hearing: e.text.trim() };
      // A `final` without a session is Atlas' own line, not something the person said.
      if (e.stage === "final" && e.session === null) return s;
      const text = e.text.trim();
      if (text === "") return { ...s, hearing: "" };
      const before = close(s, { outcome: "stopped", said: s.requests[0]?.said ?? null });
      const request: Request = { id: s.next, text, at, outcome: null, said: null };
      return { requests: [request, ...before.requests].slice(0, MAX_ITEMS), hearing: "", line: null, live: false, failed: false, receipt: null, next: s.next + 1 };
    }
    case "not_understood":
      return close({ ...s, hearing: "" }, { outcome: "fail", said: "I didn’t understand that." });
    case "say":
    case "answer": {
      const failed = e.type === "say" && e.kind === "error";
      const open = s.requests[0]?.outcome === null;
      const text = e.text.trim();
      const news = text !== "" && text !== s.requests[0]?.said;
      const next = open ? change(s, { said: text || null }) : news ? { ...s, line: { text, failed } } : s;
      // Something said with no work under way is the whole reply.
      return open && !s.live ? close(next, { outcome: failed ? "fail" : "ok" }) : { ...next, failed };
    }
    case "receipt":
      return { ...s, receipt: e };
    case "state": {
      if (e.state === "thinking" || e.state === "acting") return { ...s, live: true, hearing: "" };
      if (e.state === "killed") return { ...close(s, { outcome: "stopped", said: "Stopped." }), hearing: "" };
      if (e.state !== "idle" || !s.live) return e.state === "listening" ? s : { ...s, hearing: "" };
      const said = s.requests[0]?.said ?? null;
      const end = outcomeOf(s.receipt);
      if (s.failed) return close(s, { outcome: "fail" });
      return close(s, said !== null ? { outcome: end.kind === "fail" ? "fail" : "ok" } : { outcome: end.kind, said: end.text });
    }
  }
}

export function useActivity(): Activity {
  const [state, send] = useReducer(reduce, EMPTY);
  useEffect(() => {
    let gone = false;
    const offs: (() => void)[] = [];
    const cb = (e: ActivityEvent["e"]) => send({ at: Date.now(), e });
    for (const p of [onAtlasTranscript(cb), onAtlasSay(cb), onAtlasAnswer(cb), onAtlasReceipt(cb), onAtlasState(cb)]) {
      void p.then((off) => {
        if (!off) return;
        if (gone) off();
        else offs.push(off);
      });
    }
    return () => {
      gone = true;
      for (const off of offs) off();
    };
  }, []);
  return state;
}
