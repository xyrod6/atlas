import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import {
  atlasSceneHide,
  atlasSceneLayout,
  atlasGetStatus,
  onAtlasAnswer,
  onAtlasConfirm,
  onAtlasCursor,
  onAtlasHighlight,
  onAtlasInk,
  onAtlasInkClear,
  onAtlasInkRemove,
  onAtlasLayout,
  onAtlasPoint,
  onAtlasReceipt,
  onAtlasSay,
  onAtlasState,
  onAtlasStep,
  onAtlasTranscript,
  type AtlasReceiptEvent,
  type AtlasRect,
  type AtlasSayKind,
  type AtlasSceneLayout,
  type AtlasStateEvent,
} from "../../lib/atlasIpc";
import { onVoice } from "../../lib/appIpc";
import AtlasGlyph, { type Glyph } from "./AtlasGlyph";
import { confirmHint, outcomeOf, READ_IN_WINDOW, standingNotice, type HowToTalk, type Outcome } from "./atlasStatus";
import AtlasAnswers, { type AnswerItem } from "./AtlasAnswers";
import AtlasCursor, { type CursorCue } from "./AtlasCursor";
import AtlasInk, { type InkMark } from "./AtlasInk";
import { CARD_MARGIN, INK_MAX_MARKS, clipBubbleText, estimateBubbleSize, placeBubble, type Area, type BubblePlacement, type Pt } from "./sceneGeometry";
import "./atlas.css";

/** Only a backstop: an answer stays until the next utterance or a kill. */
export const ANSWER_TTL_MS = 600_000;
/** Several cards around the screen read as one answer duplicated. */
export const MAX_ANSWERS = 1;
/** A say this soon after an answer with the same words is the answer being spoken. */
const ANSWER_ECHO_MS = 5000;

const SAY_FADE_MS = 4000;
const READ_MS_PER_CHAR = 60;
const sayFade = (text: string) => Math.max(SAY_FADE_MS, text.length * READ_MS_PER_CHAR);
const SAY_ERROR_MS = 10_000;
/** A step whose action never reports a receipt (a crash, a dropped event) must not stay up. */
const STEP_MAX_MS = 6000;
const HEARD_MS = 2000;
const OUTCOME_MS: Record<Outcome["kind"], number> = { ok: 1800, unsure: 2500, stopped: 2500, fail: 5000 };
const STOP_HINT_MS = 1500;
const STOP_HINT = "Press Esc twice to stop";
/** The longest a timer may be set for. */
const MAX_TIMEOUT_MS = 2_147_000_000;
/** Must match `.atlas-cursor-chip` in pointer.css. */
const CHIP = { x: 20, y: 22, h: 27, maxW: 260, perChar: 7.5, pad: 23 };

interface Answer {
  id: string;
  text: string;
  /** Global points. */
  anchor: AtlasRect | null;
}

interface BubbleSay {
  text: string;
  kind: AtlasSayKind;
}

interface BubbleStep {
  id: number;
  text: string;
}

interface BubbleConfirm {
  id: string;
  summary: string;
  /** The target's frame, global points. */
  rect: AtlasRect | null;
  /** It can be approved only in the main window. */
  inWindow: boolean;
  /** Epoch ms; the backend then denies it. */
  expiresAt: number;
}

type BubbleTimer = "say" | "step" | "heard" | "outcome" | "stop";

const TASK_LIVE = new Set(["thinking", "acting", "waiting", "confirming", "paused"]);

type Size = { w: number; h: number };

const centerOf = (r: AtlasRect): Pt => ({ x: r.x + r.w / 2, y: r.y + r.h / 2 });
const sameRect = (a: AtlasRect | null, b: AtlasRect) => a !== null && a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h;
const inside = (p: Pt, r: AtlasRect) => p.x >= r.x && p.x < r.x + r.w && p.y >= r.y && p.y < r.y + r.h;

/** Only the say row and the confirm question carry `aria-live`, not the status or what it heard. */
function Bubble({
  role,
  placement,
  size,
  onSize,
  children,
}: {
  role: "cursor" | "confirm";
  placement: BubblePlacement;
  size: Size;
  onSize: (size: Size) => void;
  children: ReactNode;
}) {
  const el = useRef<HTMLDivElement>(null);
  // Before the browser paints, so it is never seen at the place of the estimated size.
  useLayoutEffect(() => {
    const w = el.current?.offsetWidth ?? 0;
    const h = el.current?.offsetHeight ?? 0;
    if (w > 0 && h > 0 && (w !== size.w || h !== size.h)) onSize({ w, h });
  });
  const { rect, tail } = placement;
  const along = tail.side === "top" || tail.side === "bottom" ? { left: tail.offset } : { top: tail.offset };
  return (
    <div
      ref={el}
      className="atlas-bubble"
      data-testid="atlas-bubble"
      data-role={role}
      data-w={size.w}
      data-h={size.h}
      data-tail={tail.side}
      style={{ pointerEvents: "none", left: Math.round(rect.x), top: Math.round(rect.y) }}
    >
      <span className={`atlas-bubble-tail atlas-bubble-tail--${tail.side}`} style={along} />
      {children}
    </div>
  );
}

const SAY_GLYPH: Record<AtlasSayKind, Glyph> = { say: "say", ask: "question", error: "alert" };
const OUTCOME_GLYPH: Record<Outcome["kind"], Glyph> = { ok: "check", unsure: "question", fail: "alert", stopped: "stop" };

function Line({ glyph, children }: { glyph: Glyph; children: ReactNode }) {
  return (
    <div className="atlas-bubble-line">
      <AtlasGlyph glyph={glyph} />
      {children}
    </div>
  );
}

const centerIn = (r: AtlasRect, f: AtlasRect) => {
  const cx = r.x + r.w / 2;
  const cy = r.y + r.h / 2;
  return cx >= f.x && cx < f.x + f.w && cy >= f.y && cy < f.y + f.h;
};

/** The click-through overlay of display `index`. Every window hears every event and draws only what is on its screen.
 *  The backend numbers each show (`shown`); a hide hands that number back, so one that crosses a newer show does
 *  nothing. */
export default function AtlasScene({ index, macos }: { index: number; macos?: string }) {
  const [layout, setLayout] = useState<AtlasSceneLayout>({});
  const [cue, setCue] = useState<CursorCue | null>(null);
  const [cursorVisible, setCursorVisible] = useState(false);
  // Atlas is thinking or acting: the cursor stays up between its actions.
  const [working, setWorking] = useState(false);
  const [answers, setAnswers] = useState<Answer[]>([]);
  const [ink, setInk] = useState<InkMark[]>([]);
  const [cursorAt, setCursorAt] = useState<Pt | null>(null);
  const [pointer, setPointer] = useState<Pt | null>(null);
  const [say, setSay] = useState<BubbleSay | null>(null);
  const [step, setStep] = useState<BubbleStep | null>(null);
  const [thinking, setThinking] = useState<string | null>(null);
  const [notice, setNotice] = useState<{ text: string; glyph: Glyph } | null>(null);
  const [heard, setHeard] = useState<string | null>(null);
  const [confirms, setConfirms] = useState<BubbleConfirm[]>([]);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const [stoppable, setStoppable] = useState(false);
  // The frame of the control the current or last step acts on, global points.
  const [target, setTarget] = useState<AtlasRect | null>(null);
  const [sizes, setSizes] = useState<Partial<Record<"cursor" | "confirm", Size & { key: string }>>>({});
  const [cards, setCards] = useState<AtlasRect[]>([]);
  // A new number starts the cursor afresh (Atlas was turned off).
  const [run, setRun] = useState(0);
  const seq = useRef(0);
  const answerTimers = useRef(new Map<string, ReturnType<typeof setTimeout>>());
  const bubbleTimers = useRef<Partial<Record<BubbleTimer, ReturnType<typeof setTimeout>>>>({});
  const confirmTimers = useRef(new Map<string, ReturnType<typeof setTimeout>>());

  useEffect(() => {
    let cancelled = false;
    const offs: ((() => void) | null)[] = [];
    const timers = answerTimers.current;
    const bt = bubbleTimers.current;
    const ct = confirmTimers.current;
    let task = "idle";
    let sayNow: BubbleSay | null = null;
    let stepNow: BubbleStep | null = null;
    // Of the last step, also after it is done.
    let stepId: number | null = null;
    // The backend says an answer right after sending it.
    let lastAnswer: { text: string; at: number } | null = null;
    let live = false;
    let spoke = false;
    let last: AtlasReceiptEvent | null = null;
    // The heard words have had their time and stay only because Atlas is still thinking about them.
    let heardDue = false;
    const releaseHeard = () => {
      if (heardDue) setHeard(null);
      heardDue = false;
    };
    const stop = (k: BubbleTimer) => {
      const t = bt[k];
      if (t) clearTimeout(t);
      delete bt[k];
    };
    const after = (k: BubbleTimer, ms: number, fn: () => void) => {
      stop(k);
      bt[k] = setTimeout(() => {
        delete bt[k];
        fn();
      }, ms);
    };
    const dropSay = () => {
      stop("say");
      sayNow = null;
      setSay(null);
    };
    const dropStep = () => {
      stop("step");
      stepNow = null;
      setStep(null);
    };
    const showOutcome = (o: Outcome | null) => {
      stop("outcome");
      setOutcome(o);
      if (o) after("outcome", OUTCOME_MS[o.kind], () => setOutcome(null));
    };
    /** Words of Atlas' own are how the task ended. */
    const spoken = () => {
      spoke = true;
      showOutcome(null);
      releaseHeard();
    };
    const dropStop = () => {
      stop("stop");
      setStoppable(false);
    };
    const dropConfirm = (id: string) => {
      const t = ct.get(id);
      if (t) clearTimeout(t);
      ct.delete(id);
      setConfirms((c) => c.filter((x) => x.id !== id));
    };
    const kept: Promise<void>[] = [];
    const keep = (p: Promise<(() => void) | null>) =>
      void kept.push(
        p.then((off) => {
          if (cancelled) off?.();
          else offs.push(off);
        }),
      );
    const noteLayout = (e: AtlasSceneLayout) => {
      const { screens, areas, shown } = e;
      // A layout that shows nothing has no number: keep the newest one.
      if (screens) {
        setLayout((old) => ({
          screens,
          areas,
          shown: shown === undefined ? old.shown : Math.max(shown, old.shown ?? 0),
          pill: e.pill ?? null,
          pill_screen: e.pill_screen ?? null,
        }));
      }
      // The person's real pointer: a bubble appears there before the cursor has moved.
      const p = e.pointer;
      if (p) setPointer((old) => (old && old.x === p.x && old.y === p.y ? old : p));
    };
    const dropAnswer = (id: string) => {
      const t = timers.get(id);
      if (t) clearTimeout(t);
      timers.delete(id);
      setAnswers((a) => a.filter((x) => x.id !== id));
    };
    // `keepNotes`: notes and drawings outlive the next utterance, so "make the note bigger" has something to change.
    const clearAll = (keepNotes = false) => {
      for (const t of timers.values()) clearTimeout(t);
      timers.clear();
      setAnswers([]);
      setInk((marks) => (keepNotes ? marks.filter((m) => m.shape === "note" || m.shape === "path") : []));
    };

    keep(
      onAtlasCursor((e) => {
        noteLayout(e);
        // A cursor that is not on screen comes out of the top centre of the pill.
        const from = e.pill ? { x: e.pill.x + e.pill.w / 2, y: e.pill.y } : null;
        setCursorAt({ x: e.x, y: e.y });
        setCursorVisible(true);
        // No chip when the bubble names this very action already.
        const named = stepId !== null && String(stepId) === e.action_id;
        setCue({
          seq: ++seq.current,
          kind: e.phase,
          x: e.x,
          y: e.y,
          label: named ? null : e.phase === "fly" ? e.label : (e.label ?? undefined),
          ms: e.ms,
          from,
        });
      }),
    );
    keep(
      onAtlasPoint((e) => {
        noteLayout(e);
        spoken();
        setTarget(null);
        setCursorAt({ x: e.x, y: e.y });
        setCursorVisible(true);
        setCue({ seq: ++seq.current, kind: "point", x: e.x, y: e.y, label: e.label });
      }),
    );
    keep(
      onAtlasAnswer((e) => {
        noteLayout(e);
        spoken();
        const id = `a${++seq.current}`;
        lastAnswer = { text: clipBubbleText(e.text), at: Date.now() };
        const anchor = e.x === null || e.y === null || e.w === null || e.h === null ? null : { x: e.x, y: e.y, w: e.w, h: e.h };
        setAnswers((a) => {
          const next = [...a, { id, text: e.text, anchor }];
          for (const old of next.slice(0, Math.max(0, next.length - MAX_ANSWERS))) {
            const t = timers.get(old.id);
            if (t) clearTimeout(t);
            timers.delete(old.id);
          }
          return next.slice(-MAX_ANSWERS);
        });
        timers.set(id, setTimeout(() => dropAnswer(id), ANSWER_TTL_MS));
      }),
    );
    keep(
      onAtlasInk((e) => {
        noteLayout(e);
        spoke = true;
        setInk((marks) => {
          const i = marks.findIndex((m) => m.id === e.id);
          if (i >= 0) return marks.map((m, j) => (j === i ? e : m));
          return [...marks, e].slice(-INK_MAX_MARKS);
        });
      }),
    );
    keep(onAtlasInkClear(() => setInk([])));
    keep(onAtlasInkRemove((e) => setInk((marks) => marks.filter((m) => m.id !== e.id))));
    keep(
      onAtlasTranscript((e) => {
        if (e.type !== "transcript") return;
        noteLayout(e);
        // A `final` transcript with no session is Atlas talking, not the next utterance.
        const userFinal = e.stage === "final" && e.session !== null;
        if (e.stage === "final" && e.session === null) spoke = true;
        if (e.stage === "typed" || userFinal) clearAll(true);
        if (e.stage === "typed") dropSay();
        if (userFinal) {
          const words = clipBubbleText(e.text);
          if (words !== "") {
            setHeard(`\u201c${words}\u201d`);
            heardDue = false;
            after("heard", HEARD_MS, () => {
              heardDue = true;
              if (task !== "thinking" || stepNow || sayNow) releaseHeard();
            });
          }
        }
      }),
    );
    let stateSeen = false;
    const onState = (e: AtlasStateEvent) => {
      stateSeen = true;
      noteLayout(e);
      task = e.state;
      if (task !== "thinking") releaseHeard();
      const working = task === "thinking" || task === "acting" || task === "waiting";
      if (working) {
        if (!live) spoke = false;
        live = true;
        last = null;
        showOutcome(null);
        if (!bt.stop) after("stop", STOP_HINT_MS, () => setStoppable(true));
      } else dropStop();
      if (task === "idle") {
        if (live && !spoke) showOutcome(outcomeOf(last));
        live = false;
      } else if (task === "listening" || task === "killed") {
        live = false;
        showOutcome(null);
        setTarget(null);
      }
      setWorking(working);
      setThinking(e.state === "thinking" ? "Thinking\u2026" : e.state === "waiting" ? "Waiting for the right moment\u2026" : null);
      if (e.state === "listening" || e.state === "killed") clearAll(e.state === "listening");
      if (e.state === "idle" || e.state === "paused" || e.state === "killed") dropStep();
      const text = standingNotice(e.state, e.reason, macos);
      setNotice(text === null ? null : { text, glyph: e.state === "killed" ? "stop" : e.state === "paused" ? "pause" : "lock" });
      if (e.state === "listening" || e.state === "killed") dropSay();
      else if (e.state === "idle" && sayNow?.kind === "say") after("say", sayFade(sayNow.text), dropSay);
    };
    keep(onAtlasState(onState));
    keep(
      onAtlasSay((e) => {
        noteLayout(e);
        const text = clipBubbleText(e.text);
        // The answer being spoken: its card already shows these words.
        if (e.kind === "say" && lastAnswer && lastAnswer.text === text && Date.now() - lastAnswer.at <= ANSWER_ECHO_MS) return;
        stop("say");
        sayNow = text === "" ? null : { text, kind: e.kind };
        setSay(sayNow);
        if (!sayNow) return;
        spoken();
        if (e.kind === "error") after("say", SAY_ERROR_MS, dropSay);
        else if (e.kind === "say" && !TASK_LIVE.has(task)) after("say", sayFade(text), dropSay);
      }),
    );
    keep(
      onAtlasStep((e) => {
        noteLayout(e);
        const text = clipBubbleText(e.text);
        if (text === "") return;
        stepId = e.action_id;
        // This step's own frame follows with the highlight.
        setTarget(null);
        releaseHeard();
        stepNow = { id: e.action_id, text: text.endsWith("\u2026") ? text : `${text}\u2026` };
        setStep(stepNow);
        after("step", STEP_MAX_MS, dropStep);
      }),
    );
    keep(
      onAtlasHighlight((e) => {
        if (e.type === "highlight") setTarget(e.rect);
      }),
    );
    keep(
      onAtlasLayout((e) => {
        if (e.reset) {
          clearAll();
          dropSay();
          dropStep();
          dropStop();
          showOutcome(null);
          for (const id of [...ct.keys()]) dropConfirm(id);
          stop("heard");
          setHeard(null);
          task = "idle";
          live = heardDue = false;
          stepId = null;
          setTarget(null);
          setThinking(null);
          setWorking(false);
          setNotice(null);
          setCue(null);
          setRun((n) => n + 1);
          return;
        }
        noteLayout(e);
        const moved = e.moved;
        if (!moved) return;
        setConfirms((c) => c.map((x) => (sameRect(x.rect, moved.from) ? { ...x, rect: moved.to } : x)));
        setAnswers((a) => a.map((x) => (sameRect(x.anchor, moved.from) ? { ...x, anchor: moved.to } : x)));
      }),
    );
    keep(
      onAtlasReceipt((e) => {
        last = e;
        // Words said before an action that went through are not its ending.
        if (e.disposition !== "not_delivered") spoke = false;
        if (stepNow && stepNow.id === e.action_id) dropStep();
      }),
    );
    keep(
      onAtlasConfirm((e) => {
        if (e.type === "confirm_closed") {
          dropConfirm(e.id);
          if (e.outcome === "denied") {
            spoken();
            showOutcome({ kind: "stopped", text: "OK, I didn't do it." });
          }
          return;
        }
        noteLayout(e);
        const left = e.expires_at_ms - Date.now();
        if (left <= 0) return;
        const item: BubbleConfirm = {
          id: e.id,
          summary: clipBubbleText(e.summary),
          rect: e.rect ?? null,
          inWindow: e.in_window === true,
          expiresAt: e.expires_at_ms,
        };
        setConfirms((c) => [...c.filter((x) => x.id !== e.id), item]);
        const old = ct.get(e.id);
        if (old) clearTimeout(old);
        ct.set(
          e.id,
          setTimeout(() => dropConfirm(e.id), Math.min(left, MAX_TIMEOUT_MS)),
        );
      }),
    );
    // The run's first State event may have shown this window before it was listening.
    void Promise.all(kept)
      .then(() => Promise.all([atlasSceneLayout(), atlasGetStatus()]))
      .then(([at, st]) => {
        if (cancelled) return;
        if (at) noteLayout(at);
        if (!stateSeen && st?.availability === "running") onState({ type: "state", state: st.state, voice: st.voice, reason: st.reason });
      });
    return () => {
      cancelled = true;
      for (const off of offs) off?.();
      for (const t of timers.values()) clearTimeout(t);
      timers.clear();
      for (const t of Object.values(bt)) clearTimeout(t);
      for (const k of Object.keys(bt)) delete bt[k as BubbleTimer];
      for (const t of ct.values()) clearTimeout(t);
      ct.clear();
    };
  }, []);

  const frame: AtlasRect = layout.screens?.[index] ?? { x: 0, y: 0, w: window.innerWidth, h: window.innerHeight };
  const known = layout.screens === undefined || index < layout.screens.length;
  const origin = { x: frame.x, y: frame.y };
  const ownsPill = (layout.pill_screen ?? 0) === index;
  const mine: AnswerItem[] = answers
    .filter((a) => (a.anchor ? layout.screens === undefined || centerIn(a.anchor, frame) : ownsPill))
    .map((a) => ({
      id: a.id,
      text: a.text,
      anchor: a.anchor ? { x: a.anchor.x - frame.x, y: a.anchor.y - frame.y, w: a.anchor.w, h: a.anchor.h } : null,
    }));
  const pill = layout.pill && ownsPill ? { ...layout.pill, x: layout.pill.x - frame.x, y: layout.pill.y - frame.y } : null;
  // Not under the menu bar, the notch or the Dock.
  const usable = layout.areas?.[index] ?? frame;
  const area: Area = { x: usable.x - frame.x, y: usable.y - frame.y, w: usable.w, h: usable.h };

  // Every window tracks the bubble, so that all hide at the same time; only the anchor's screen draws it.
  const standing = notice?.text ?? null;
  const statusText = step ? step.text : (thinking ?? standing);
  const statusGlyph: Glyph = step ? "cursor" : thinking ? "dots" : (notice?.glyph ?? "stop");
  const speaking = say !== null || step !== null || thinking !== null || heard !== null || outcome !== null;
  const hasCursorBubble = speaking || standing !== null;
  const confirm = confirms[0] ?? null;
  const confirmId = confirm?.id ?? null;
  const [talk, setTalk] = useState<HowToTalk | null>(null);
  useEffect(() => {
    let gone = false;
    let off: (() => void) | null = null;
    void onVoice(({ mode, shortcut }) => setTalk((old) => (old?.mode === mode && old.shortcut === shortcut ? old : { mode, shortcut }))).then((f) => {
      if (gone) f?.();
      else off = f;
    });
    return () => {
      gone = true;
      off?.();
    };
  }, []);
  const hint = confirm?.inWindow ? READ_IN_WINDOW : confirmHint(talk);
  // The countdown follows the clock.
  const [, setBeat] = useState(0);
  useEffect(() => {
    if (confirmId === null) return;
    const t = setInterval(() => setBeat((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, [confirmId]);
  const secondsLeft = confirm ? Math.max(0, Math.ceil((confirm.expiresAt - Date.now()) / 1000)) : 0;
  const fallbackAnchor = layout.pill ? centerOf(layout.pill) : layout.screens?.[0] ? centerOf(layout.screens[0]) : centerOf(frame);
  // A bubble stays where it is when the cursor fades out.
  const anchorNow = useRef<Pt | null>(null);
  const cursorAnchor = cursorVisible && cursorAt ? cursorAt : (anchorNow.current ?? pointer ?? fallbackAnchor);
  const anchored = speaking || confirm !== null;
  useEffect(() => {
    anchorNow.current = anchored ? cursorAnchor : null;
  });
  const drawnHere = (p: Pt) => {
    if (layout.screens === undefined) return true;
    const owner = layout.screens.findIndex((s) => inside(p, s));
    return (owner < 0 ? 0 : owner) === index;
  };
  const toLocal = (p: Pt): Pt => ({ x: p.x - frame.x, y: p.y - frame.y });
  const localRect = (r: AtlasRect): AtlasRect => ({ ...r, ...toLocal(r) });
  const room: Area = { x: (area.x ?? 0) + CARD_MARGIN, y: (area.y ?? 0) + CARD_MARGIN, w: area.w - 2 * CARD_MARGIN, h: area.h - 2 * CARD_MARGIN };
  const sizeOf = (which: "cursor" | "confirm", texts: string[]) => {
    const key = texts.join("\n");
    const measured = sizes[which];
    return { key, size: measured?.key === key ? { w: measured.w, h: measured.h } : estimateBubbleSize(texts) };
  };
  const others = [...(pill ? [pill] : []), ...(mine.length > 0 ? cards : [])];
  // The question first: it waits for an answer, so it gets the better place.
  let confirmBubble: { placement: BubblePlacement; size: Size; key: string } | null = null;
  if (confirm) {
    const anchor = confirm.rect ? centerOf(confirm.rect) : cursorAnchor;
    if (drawnHere(anchor)) {
      const { key, size } = sizeOf("confirm", [`${confirm.summary} ${hint}`, "30s"]);
      const clear = confirm.rect ? localRect(confirm.rect) : undefined;
      confirmBubble = { placement: placeBubble(toLocal(anchor), clear, room, size, others), size, key };
    }
  }
  let cursorBubble: { placement: BubblePlacement; size: Size; key: string } | null = null;
  // A standing notice alone is about Atlas itself: by the mic, not in the person's way.
  const byPill = !speaking && layout.pill;
  const speaksFrom = byPill ? centerOf(layout.pill!) : cursorAnchor;
  if (hasCursorBubble && drawnHere(speaksFrom)) {
    const rows = [say?.text, outcome?.text, statusText, heard, stoppable ? STOP_HINT : null].filter((t): t is string => !!t);
    const { key, size } = sizeOf("cursor", rows);
    const avoid = [...others];
    if (confirmBubble) {
      const q = confirmBubble.placement.rect;
      avoid.push({ x: q.x - CARD_MARGIN, y: q.y - CARD_MARGIN, w: q.w + 2 * CARD_MARGIN, h: q.h + 2 * CARD_MARGIN });
    }
    // Keep off the label at the cursor.
    if (cue?.label && !byPill && cursorVisible) {
      const plate = toLocal(speaksFrom);
      avoid.push({ x: plate.x + CHIP.x, y: plate.y + CHIP.y, w: Math.min(CHIP.maxW, cue.label.length * CHIP.perChar + CHIP.pad), h: CHIP.h });
    }
    if (confirmBubble && confirm?.rect) avoid.push(localRect(confirm.rect));
    let clear = byPill ? localRect(layout.pill!) : undefined;
    if (target && !byPill) {
      if (inside(speaksFrom, { x: target.x - 1, y: target.y - 1, w: target.w + 2, h: target.h + 2 })) clear = localRect(target);
      else avoid.push(localRect(target));
    }
    cursorBubble = { placement: placeBubble(toLocal(speaksFrom), clear, room, size, avoid), size, key };
  }
  const measured = (which: "cursor" | "confirm", key: string) => (size: Size) => setSizes((s) => ({ ...s, [which]: { ...size, key } }));

  // A running task keeps the window: how it ends is still to be said, and a State idle does not show it again.
  const busy = working || cursorVisible || mine.length > 0 || ink.length > 0 || hasCursorBubble || confirm !== null;
  const wasBusy = useRef(false);
  const { shown } = layout;
  const hiddenFor = useRef<number | undefined>(undefined);
  useEffect(() => {
    if (!busy && (wasBusy.current || shown !== hiddenFor.current)) {
      hiddenFor.current = shown;
      void (shown === undefined ? atlasSceneHide(index) : atlasSceneHide(index, shown));
    }
    wasBusy.current = busy;
  }, [busy, index, shown]);

  if (!known) return null;
  return (
    <div className="atlas-scene" style={{ pointerEvents: "none" }} data-testid="atlas-scene">
      <AtlasInk marks={ink} origin={origin} screen={{ w: frame.w, h: frame.h }} />
      <AtlasAnswers items={mine} screen={area} pill={pill} onPlaced={setCards} />
      <AtlasCursor key={run} cue={cue} origin={origin} screens={layout.screens} onVisible={setCursorVisible} held={working} />
      {cursorBubble && (
        <Bubble role="cursor" placement={cursorBubble.placement} size={cursorBubble.size} onSize={measured("cursor", cursorBubble.key)}>
          {say && (
            <Line glyph={SAY_GLYPH[say.kind]}>
              <div className="atlas-bubble-row atlas-bubble-say" data-testid="atlas-bubble-say" data-kind={say.kind} aria-live="polite">
                {say.text}
              </div>
            </Line>
          )}
          {outcome && (
            <Line glyph={OUTCOME_GLYPH[outcome.kind]}>
              <div className="atlas-bubble-row atlas-bubble-outcome" data-testid="atlas-bubble-outcome" data-outcome={outcome.kind}>
                {outcome.text}
              </div>
            </Line>
          )}
          {statusText !== null && (
            <Line glyph={statusGlyph}>
              <div className="atlas-bubble-row atlas-bubble-status" data-testid="atlas-bubble-status">
                {statusText}
              </div>
            </Line>
          )}
          {heard !== null && (
            <Line glyph="mic">
              <div className="atlas-bubble-row atlas-bubble-heard" data-testid="atlas-bubble-heard" data-dim="true">
                {heard}
              </div>
            </Line>
          )}
          {stoppable && (
            <div className="atlas-bubble-stop" data-testid="atlas-bubble-stop">
              {STOP_HINT}
            </div>
          )}
        </Bubble>
      )}
      {confirm && confirmBubble && (
        <Bubble role="confirm" placement={confirmBubble.placement} size={confirmBubble.size} onSize={measured("confirm", confirmBubble.key)}>
          <Line glyph="question">
            <div className="atlas-bubble-row atlas-bubble-confirm" data-testid="atlas-bubble-confirm" aria-live="polite">
              {confirm.summary} <span className="atlas-bubble-hint">{hint}</span>
            </div>
          </Line>
          <div className="atlas-bubble-countdown" data-testid="atlas-bubble-countdown" data-seconds={secondsLeft} aria-hidden="true">
            {secondsLeft}s
          </div>
        </Bubble>
      )}
    </div>
  );
}
