// Typed wrappers over the Atlas Tauri commands (src-tauri/src/atlas/commands.rs) and the
// `atlas://*` event channels (runtime.rs `UiEvent::to_json`, confirm.rs). A refusal is an ordinary
// answer here: no wrapper rejects.
//
// `atlasConfirmRespond` resolves the backend's own boolean (false = no longer pending).
//
// Results and event payloads are validated against the exact known shapes. Anything else (unknown enum string,
// wrong type, missing field, wrong `type` tag for the channel, JSON that does not parse) is dropped: the
// listener is not called and nothing throws. Parsed values keep the wire field names (snake_case).

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type AtlasAvailability = "unsupported" | "needs_permission" | "stopped" | "running" | "failed";
export type AtlasUiState = "idle" | "listening" | "thinking" | "acting" | "confirming" | "paused" | "killed" | "needs_permission";
export type AtlasVoice = "absent" | "connected";
export type AtlasDecision = "once" | "deny";
export type AtlasPolicyStatus = "allow" | "deny" | "ask";

export interface AtlasStatus {
  availability: AtlasAvailability;
  state: AtlasUiState;
  voice: AtlasVoice;
  reason: string | null;
  /** The app Atlas would act on (shown as "Listening… → Calculator"). Absent when it is not known. */
  target_app?: string | null;
}

export interface AtlasPolicy {
  allow: string[];
  deny: string[];
}

export interface AtlasStateEvent extends AtlasSceneLayout {
  type: "state";
  state: AtlasUiState;
  voice: AtlasVoice;
  reason: string | null;
  target_app?: string | null;
}

export type AtlasSayKind = "say" | "ask" | "error";

/** What Atlas tells the person: an answer (`say`), a question it waits on (`ask`) or a failure (`error`).
 *  Untrusted text (it may quote speech or an app label). */
export interface AtlasSayEvent extends AtlasSceneLayout {
  type: "say";
  text: string;
  kind: AtlasSayKind;
}

export type AtlasTranscriptStage = "partial" | "final" | "typed";

export interface AtlasTranscriptEvent extends AtlasSceneLayout {
  type: "transcript";
  session: number | null;
  text: string;
  stage: AtlasTranscriptStage;
}

export interface AtlasNotUnderstoodEvent {
  type: "not_understood";
  text: string;
  ambiguous: boolean;
}

export type AtlasDisposition = "delivered_verified" | "delivered_unverified" | "not_delivered";

export interface AtlasReceiptEvent {
  type: "receipt";
  action_id: number;
  epoch: number;
  disposition: AtlasDisposition;
  retry_safe: boolean;
  reason: string | null;
  ms: number;
}

export interface AtlasConfirmEvent extends AtlasSceneLayout {
  type: "confirm";
  id: string;
  summary: string;
  app: string;
  reason: string;
  detail: string | null;
  /** The text is too long for the speech bubble: it can be approved only in the main window, which shows all of it. */
  in_window?: true;
  expires_at_ms: number;
  /** The frame of the target being confirmed (global points), where the speech bubble puts the question; null or
   *  absent: no frame known. */
  rect?: AtlasRect | null;
}

export type AtlasConfirmOutcome = "approved" | "denied" | "expired" | "cancelled";

export interface AtlasConfirmClosedEvent {
  type: "confirm_closed";
  id: string;
  outcome: AtlasConfirmOutcome;
}

export interface AtlasRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** The target's frame in AX screen coordinates (points, top-left origin). `screen` is the frame of the screen
 *  the outline window covers, added by the backend on its way to that window. */
export interface AtlasHighlightEvent {
  type: "highlight";
  rect: AtlasRect;
  action_id: number;
  screen?: AtlasRect;
  /** The number of this show of the outline window; its page hands it back with `atlasHighlightHide`. */
  shown?: number;
}

export interface AtlasHighlightClearEvent {
  type: "highlight_clear";
  action_id: number;
}

/** One line for the pill right before an action ("Pressing Reply"). Untrusted text (an app's own label). */
export interface AtlasStepEvent extends AtlasSceneLayout {
  type: "step";
  action_id: number;
  text: string;
}

export type AtlasCursorPhase = "fly" | "press" | "rest";

/** The AI cursor (`atlas://cursor`). Global points, top-left origin (the AX space).
 *  `action_id` is the wire's string; a number is kept as its decimal string. */
export interface AtlasCursorEvent extends AtlasSceneLayout {
  type: "cursor";
  x: number;
  y: number;
  action_id: string;
  label: string | null;
  phase: AtlasCursorPhase;
  /** A `fly`'s duration in ms: the backend waits that long before it clicks. */
  ms?: number;
}

/** An on-screen answer (`atlas://answer`). The anchor rect is global points; it is all-or-nothing, and
 *  null means "near the pill". Untrusted text. */
export interface AtlasAnswerEvent extends AtlasSceneLayout {
  type: "answer";
  text: string;
  x: number | null;
  y: number | null;
  w: number | null;
  h: number | null;
}

/** The cursor flies to (x,y), shows `label`, and does not click (`atlas://point`). Untrusted text. */
export interface AtlasPointEvent extends AtlasSceneLayout {
  type: "point";
  x: number;
  y: number;
  label: string;
}

export type AtlasInkShape = "box" | "circle" | "arrow" | "label" | "underline" | "note" | "path";
export type AtlasInkColor = (typeof INK_COLOR)[number];

/** Ink (`atlas://ink`), global points. `box`, `circle` and `underline` use the rect; an `arrow`
 *  runs from (x, y) to (x2, y2) (w and h unused); a `label` carries `text` and sits beside the rect (a point when w
 *  and h are 0). A drawing with the same `id` replaces the earlier one. `text` is untrusted. */
export interface AtlasInkEvent extends AtlasSceneLayout {
  type: "ink";
  id: string;
  shape: AtlasInkShape;
  x: number;
  y: number;
  w: number;
  h: number;
  x2: number | null;
  y2: number | null;
  text: string | null;
  color: AtlasInkColor;
  /** A `note`'s text size in points; absent: the default. */
  size?: number;
  /** Where a `note`'s text is in its box; absent: left and top. */
  align?: (typeof INK_ALIGN)[number];
  valign?: (typeof INK_VALIGN)[number];
  /** A `path`'s freehand points (at least 2), global points; x, y, w, h are their bounding box. */
  points?: [number, number][];
}

/** `atlas://ink-clear`: every drawing goes. */
export interface AtlasInkClearEvent {
  type: "ink_clear";
}

/** `atlas://ink-remove`: the drawing with this id goes. */
export interface AtlasInkRemoveEvent {
  type: "ink_remove";
  id: string;
}

/** What the backend adds on its way to the scene windows (one per display, `atlas-overlay.html?view=scene&idx=N`):
 *  every display's frame in global points, index-aligned with the windows, and where the pill is (the screen it is
 *  on and its rect). Absent on an event that did not go through the backend (a test harness). */
export interface AtlasSceneLayout {
  screens?: AtlasRect[];
  /** The usable area of every display (no menu bar, notch or Dock), global points, index-aligned with `screens`. */
  areas?: AtlasRect[];
  /** The number of this show of the scene windows. A page hands back the last one it knows of when it asks to be
   *  hidden, so that a request that crosses a newer show cannot hide what was just shown. */
  shown?: number;
  pill?: AtlasRect | null;
  pill_screen?: number | null;
  /** Where the person's real mouse pointer is (global points); null: unknown. A bubble with no AI cursor yet appears
   *  next to it. */
  pointer?: { x: number; y: number } | null;
}

/** `atlas://layout`: where things are changed with no other event to say so. With a layout: the displays were
 *  rearranged, plugged in or out. `moved`: the window holding the rect `from` (an answer's or a confirmation's anchor)
 *  was moved, so the rect is now `to`, or null when it cannot be told any more (closed, resized, hidden). `reset`:
 *  Atlas was turned off, nothing on screen stands any more. */
export interface AtlasLayoutEvent extends AtlasSceneLayout {
  type: "layout";
  reset?: true;
  moved?: { from: AtlasRect; to: AtlasRect | null };
}

export type AtlasHudMode = "hidden" | "passive" | "interactive";

type Obj = Record<string, unknown>;

const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === "string";
const isNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const isStrOrNull = (v: unknown): v is string | null => v === null || typeof v === "string";
const oneOf = <T extends string>(set: readonly T[], v: unknown): v is T => typeof v === "string" && (set as readonly string[]).includes(v);

const AVAILABILITY = ["unsupported", "needs_permission", "stopped", "running", "failed"] as const;
const UI_STATE = ["idle", "listening", "thinking", "acting", "confirming", "paused", "killed", "needs_permission"] as const;
const VOICE = ["absent", "connected"] as const;
const SAY_KIND = ["say", "ask", "error"] as const;
const STAGE = ["partial", "final", "typed"] as const;
const DISPOSITION = ["delivered_verified", "delivered_unverified", "not_delivered"] as const;
const CURSOR_PHASE = ["fly", "press", "rest"] as const;
const INK_SHAPE = ["box", "circle", "arrow", "label", "underline", "note", "path"] as const;
const INK_COLOR = ["accent", "red", "green", "yellow", "blue", "orange", "pink", "purple", "white"] as const;
const INK_ALIGN = ["left", "center", "right"] as const;
const INK_VALIGN = ["top", "middle", "bottom"] as const;
const OUTCOME = ["approved", "denied", "expired", "cancelled"] as const;

function parseStatus(v: unknown): AtlasStatus | null {
  if (!isObj(v)) return null;
  if (!oneOf(AVAILABILITY, v.availability) || !oneOf(UI_STATE, v.state) || !oneOf(VOICE, v.voice) || !isStrOrNull(v.reason)) return null;
  const out: AtlasStatus = { availability: v.availability, state: v.state, voice: v.voice, reason: v.reason };
  // Tolerated when absent; a wrong type is dropped to "no target" rather than failing the whole status.
  if (isStr(v.target_app)) out.target_app = v.target_app;
  return out;
}

export function parsePolicy(v: unknown): AtlasPolicy | null {
  if (!isObj(v)) return null;
  const { allow, deny } = v;
  if (!Array.isArray(allow) || !Array.isArray(deny)) return null;
  if (!allow.every(isStr) || !deny.every(isStr)) return null;
  return { allow: [...allow], deny: [...deny] };
}

function parseState(v: unknown): AtlasStateEvent | null {
  if (!isObj(v) || v.type !== "state") return null;
  if (!oneOf(UI_STATE, v.state) || !oneOf(VOICE, v.voice) || !isStrOrNull(v.reason)) return null;
  const out: AtlasStateEvent = { type: "state", state: v.state, voice: v.voice, reason: v.reason };
  if (isStr(v.target_app)) out.target_app = v.target_app;
  // A layout that cannot be read costs the place of the bubble, never the state itself.
  return { ...out, ...parseLayout(v) };
}

function parseTranscript(v: unknown): AtlasTranscriptEvent | AtlasNotUnderstoodEvent | null {
  if (!isObj(v)) return null;
  if (v.type === "transcript") {
    if (!(v.session === null || isNum(v.session)) || !isStr(v.text) || !oneOf(STAGE, v.stage)) return null;
    return { type: "transcript", session: v.session, text: v.text, stage: v.stage, ...parseLayout(v) };
  }
  if (v.type === "not_understood") {
    if (!isStr(v.text) || typeof v.ambiguous !== "boolean") return null;
    return { type: "not_understood", text: v.text, ambiguous: v.ambiguous };
  }
  return null;
}

function parseReceipt(v: unknown): AtlasReceiptEvent | null {
  if (!isObj(v) || v.type !== "receipt") return null;
  if (!isNum(v.action_id) || !isNum(v.epoch) || !oneOf(DISPOSITION, v.disposition)) return null;
  if (typeof v.retry_safe !== "boolean" || !isStrOrNull(v.reason) || !isNum(v.ms)) return null;
  return {
    type: "receipt",
    action_id: v.action_id,
    epoch: v.epoch,
    disposition: v.disposition,
    retry_safe: v.retry_safe,
    reason: v.reason,
    ms: v.ms,
  };
}

function parseConfirm(v: unknown): AtlasConfirmEvent | AtlasConfirmClosedEvent | null {
  if (!isObj(v)) return null;
  if (v.type === "confirm") {
    if (!isStr(v.id) || v.id === "" || !isStr(v.summary) || !isStr(v.app) || !isStr(v.reason)) return null;
    if (!isStrOrNull(v.detail) || !isNum(v.expires_at_ms) || v.expires_at_ms < 0) return null;
    const layout = parseLayout(v);
    if (!layout) return null;
    const out: AtlasConfirmEvent = {
      type: "confirm",
      id: v.id,
      summary: v.summary,
      app: v.app,
      reason: v.reason,
      detail: v.detail,
      expires_at_ms: v.expires_at_ms,
      ...layout,
    };
    if (v.in_window === true) out.in_window = true;
    // The target's frame, for the bubble. Without one the key stays absent.
    if ("rect" in v) {
      if (v.rect === null) out.rect = null;
      else {
        const rect = parseRect(v.rect);
        if (!rect) return null;
        out.rect = rect;
      }
    }
    return out;
  }
  if (v.type === "confirm_closed") {
    if (!isStr(v.id) || v.id === "" || !oneOf(OUTCOME, v.outcome)) return null;
    return { type: "confirm_closed", id: v.id, outcome: v.outcome };
  }
  return null;
}

function parseRect(v: unknown): AtlasRect | null {
  if (!isObj(v) || !isNum(v.x) || !isNum(v.y) || !isNum(v.w) || !isNum(v.h) || v.w < 0 || v.h < 0) return null;
  return { x: v.x, y: v.y, w: v.w, h: v.h };
}

function parseHighlight(v: unknown): AtlasHighlightEvent | AtlasHighlightClearEvent | null {
  if (!isObj(v) || !isNum(v.action_id)) return null;
  if (v.type === "highlight_clear") return { type: "highlight_clear", action_id: v.action_id };
  if (v.type !== "highlight") return null;
  const rect = parseRect(v.rect);
  if (!rect) return null;
  if (!("screen" in v)) return { type: "highlight", rect, action_id: v.action_id };
  const screen = parseRect(v.screen);
  return screen ? { type: "highlight", rect, action_id: v.action_id, screen, ...(isNum(v.shown) ? { shown: v.shown } : {}) } : null;
}

function parseLayout(v: Obj): AtlasSceneLayout | null {
  const out: AtlasSceneLayout = {};
  if ("screens" in v) {
    if (!Array.isArray(v.screens)) return null;
    const screens = v.screens.map(parseRect);
    if (screens.some((r) => r === null)) return null;
    out.screens = screens as AtlasRect[];
  }
  if ("areas" in v) {
    if (!Array.isArray(v.areas)) return null;
    const areas = v.areas.map(parseRect);
    if (areas.some((r) => r === null)) return null;
    out.areas = areas as AtlasRect[];
  }
  if (isNum(v.shown)) out.shown = v.shown;
  if ("pill" in v) {
    if (v.pill === null) out.pill = null;
    else {
      const pill = parseRect(v.pill);
      if (!pill) return null;
      out.pill = pill;
    }
  }
  if ("pill_screen" in v) {
    if (v.pill_screen === null) out.pill_screen = null;
    else if (isNum(v.pill_screen) && Number.isInteger(v.pill_screen) && v.pill_screen >= 0) out.pill_screen = v.pill_screen;
    else return null;
  }
  if ("pointer" in v) {
    if (v.pointer === null) out.pointer = null;
    else if (isObj(v.pointer) && isNum(v.pointer.x) && isNum(v.pointer.y)) out.pointer = { x: v.pointer.x, y: v.pointer.y };
    else return null;
  }
  return out;
}

function parseLayoutEvent(v: unknown): AtlasLayoutEvent | null {
  if (!isObj(v) || v.type !== "layout") return null;
  const layout = parseLayout(v);
  if (!layout) return null;
  const out: AtlasLayoutEvent = { type: "layout", ...layout };
  if (v.reset === true) out.reset = true;
  if (v.moved !== undefined) {
    if (!isObj(v.moved)) return null;
    const from = parseRect(v.moved.from);
    const to = v.moved.to === null ? null : (parseRect(v.moved.to) ?? undefined);
    if (!from || to === undefined) return null;
    out.moved = { from, to };
  }
  return out;
}

function parseCursor(v: unknown): AtlasCursorEvent | null {
  if (!isObj(v) || v.type !== "cursor" || !isNum(v.x) || !isNum(v.y) || !isStrOrNull(v.label) || !oneOf(CURSOR_PHASE, v.phase)) return null;
  const actionId = isStr(v.action_id) ? v.action_id : isNum(v.action_id) ? String(v.action_id) : null;
  const layout = parseLayout(v);
  if (actionId === null || !layout) return null;
  const out: AtlasCursorEvent = { type: "cursor", x: v.x, y: v.y, action_id: actionId, label: v.label, phase: v.phase, ...layout };
  if (isNum(v.ms) && v.ms > 0 && v.ms <= 5000) out.ms = v.ms;
  return out;
}

function parseAnswer(v: unknown): AtlasAnswerEvent | null {
  if (!isObj(v) || v.type !== "answer" || !isStr(v.text)) return null;
  const parts = [v.x, v.y, v.w, v.h];
  const nulls = parts.filter((p) => p === null).length;
  // All four or none: a half anchor has no meaning.
  if (nulls !== 0 && nulls !== 4) return null;
  if (nulls === 0 && !(isNum(v.x) && isNum(v.y) && isNum(v.w) && isNum(v.h) && v.w >= 0 && v.h >= 0)) return null;
  const layout = parseLayout(v);
  if (!layout) return null;
  return {
    type: "answer",
    text: v.text,
    x: v.x as number | null,
    y: v.y as number | null,
    w: v.w as number | null,
    h: v.h as number | null,
    ...layout,
  };
}

function parseInk(v: unknown): AtlasInkEvent | null {
  if (!isObj(v) || v.type !== "ink" || !isStr(v.id) || v.id === "" || !oneOf(INK_SHAPE, v.shape) || !oneOf(INK_COLOR, v.color)) return null;
  if (!isNum(v.x) || !isNum(v.y) || !isNum(v.w) || !isNum(v.h) || v.w < 0 || v.h < 0) return null;
  const x2 = v.x2 ?? null;
  const y2 = v.y2 ?? null;
  const text = v.text ?? null;
  if (!(x2 === null || isNum(x2)) || !(y2 === null || isNum(y2)) || !isStrOrNull(text)) return null;
  // An arrow needs its far end and a label its words; the far end is all-or-nothing.
  if ((x2 === null) !== (y2 === null)) return null;
  if (v.shape === "arrow" && x2 === null) return null;
  if ((v.shape === "label" || v.shape === "note") && text === null) return null;
  // A note's text size and alignment and a path's points: only on the shapes that have them.
  const extra: Pick<AtlasInkEvent, "size" | "align" | "valign" | "points"> = {};
  if (v.size !== undefined) {
    if (!isNum(v.size) || v.size <= 0) return null;
    extra.size = v.size;
  }
  if (v.align !== undefined) {
    if (!oneOf(INK_ALIGN, v.align)) return null;
    extra.align = v.align;
  }
  if (v.valign !== undefined) {
    if (!oneOf(INK_VALIGN, v.valign)) return null;
    extra.valign = v.valign;
  }
  if (v.shape === "path" || v.points !== undefined) {
    const pts = v.points;
    if (!Array.isArray(pts) || pts.length < 2) return null;
    if (!pts.every((p) => Array.isArray(p) && p.length === 2 && isNum(p[0]) && isNum(p[1]))) return null;
    extra.points = pts as [number, number][];
  }
  const layout = parseLayout(v);
  if (!layout) return null;
  return { type: "ink", id: v.id, shape: v.shape, x: v.x, y: v.y, w: v.w, h: v.h, x2, y2, text, color: v.color, ...extra, ...layout };
}

function parseInkRemove(v: unknown): AtlasInkRemoveEvent | null {
  return isObj(v) && v.type === "ink_remove" && isStr(v.id) && v.id !== "" ? { type: "ink_remove", id: v.id } : null;
}

function parseInkClear(v: unknown): AtlasInkClearEvent | null {
  return isObj(v) && v.type === "ink_clear" ? { type: "ink_clear" } : null;
}

function parsePoint(v: unknown): AtlasPointEvent | null {
  if (!isObj(v) || v.type !== "point" || !isNum(v.x) || !isNum(v.y) || !isStr(v.label)) return null;
  const layout = parseLayout(v);
  return layout ? { type: "point", x: v.x, y: v.y, label: v.label, ...layout } : null;
}

function parseSay(v: unknown): AtlasSayEvent | null {
  if (!isObj(v) || v.type !== "say" || !isStr(v.text) || !oneOf(SAY_KIND, v.kind)) return null;
  const layout = parseLayout(v);
  return layout ? { type: "say", text: v.text, kind: v.kind, ...layout } : null;
}

function parseStep(v: unknown): AtlasStepEvent | null {
  if (!isObj(v) || v.type !== "step" || !isNum(v.action_id) || !isStr(v.text)) return null;
  const layout = parseLayout(v);
  return layout ? { type: "step", action_id: v.action_id, text: v.text, ...layout } : null;
}

/** The backend's error text for a rejected command: a Tauri `Err(String)` arrives as a bare string. For the windows that
 *  show it (appIpc.ts). */
export function errorText(e: unknown): string {
  const text = isStr(e) ? e : e instanceof Error ? e.message : "";
  return text.trim() === "" ? "Atlas command failed" : text;
}

async function call(cmd: string, args?: Obj): Promise<unknown> {
  try {
    return await invoke(cmd, args);
  } catch {
    return null;
  }
}

export async function atlasGetStatus(): Promise<AtlasStatus | null> {
  return parseStatus(await call("atlas_status"));
}

export async function atlasSetEnabled(on: boolean): Promise<AtlasStatus | null> {
  return parseStatus(await call("atlas_set_enabled", { on }));
}

export type AtlasPermissions = { accessibility: boolean; screen_recording: boolean };
export type AtlasPrivacyPane = "accessibility" | "screen_recording" | "microphone";

/** What macOS has granted Atlas so far. Null when the reply is not exactly two flags. */
export async function atlasPermissions(): Promise<AtlasPermissions | null> {
  const v = await call("atlas_permissions");
  if (!isObj(v) || typeof v.accessibility !== "boolean" || typeof v.screen_recording !== "boolean") return null;
  return { accessibility: v.accessibility, screen_recording: v.screen_recording };
}

/** Opens the System Settings pane for one permission. False when the backend refuses (unknown pane, failed open).
 *  `call` cannot tell a refusal from a bare `()`, so this one catches itself. */
export async function atlasOpenPrivacy(pane: AtlasPrivacyPane): Promise<boolean> {
  try {
    await invoke("atlas_open_privacy", { pane });
    return true;
  } catch {
    return false;
  }
}

export type AtlasSettings = { name_required: boolean; sounds: boolean };

function parseAtlasSettings(v: unknown): AtlasSettings | null {
  if (!isObj(v) || typeof v.name_required !== "boolean" || typeof v.sounds !== "boolean") return null;
  return { name_required: v.name_required, sounds: v.sounds };
}

/** The two switches of Settings. Null when the reply is not exactly the two flags. */
export async function atlasSettingsGet(): Promise<AtlasSettings | null> {
  return parseAtlasSettings(await call("atlas_settings_get"));
}

/** Sends only the keys in `patch`; the reply is the settings now in force. */
export async function atlasSettingsSet(patch: Partial<AtlasSettings>): Promise<AtlasSettings | null> {
  return parseAtlasSettings(await call("atlas_settings_set", { patch }));
}

export interface AtlasPlannerSetting {
  planner: string;
  effort: string;
  /** The address of the local model that was chosen last, also while another planner is in use. */
  local_url?: string;
}

export function parsePlanner(v: unknown): AtlasPlannerSetting | null {
  if (!isObj(v) || !isStr(v.planner) || !isStr(v.effort)) return null;
  return { planner: v.planner, effort: v.effort, ...(isStr(v.local_url) && { local_url: v.local_url }) };
}

/** The Atlas planner model and effort (`planner` / `planner_effort` of `atlas-settings.json`). Null when
 *  the reply is not `{planner: string, effort: string}`. */
export async function atlasPlannerGet(): Promise<AtlasPlannerSetting | null> {
  return parsePlanner(await call("atlas_planner_get"));
}

export async function atlasConfirmRespond(reqId: string, decision: AtlasDecision): Promise<boolean> {
  return (await call("atlas_confirm_respond", { reqId, decision })) === true;
}

export async function atlasStop(): Promise<void> {
  await call("atlas_stop");
}

export async function atlasReset(): Promise<void> {
  await call("atlas_reset");
}

/** Called by the HUD window: hidden (nothing to show), passive (shown, click-through) or interactive (a
 *  confirm sheet is up: the mouse works and the panel may take keys without bringing the app to the front). */
export async function atlasHudSetMode(mode: AtlasHudMode): Promise<void> {
  await call("atlas_hud_set_mode", { mode });
}

/** The HUD window reports where its pill is inside the box (CSS px = points, box coordinates). The backend ignores
 *  a rect that is empty or outside the box. */
export async function atlasHudPill(x: number, y: number, w: number, h: number): Promise<void> {
  await call("atlas_hud_pill", { x, y, w, h });
}

/** A left mouse-down on the pill: the backend hands the window to the window server to drag (it checks the event
 *  itself, so a stray call moves nothing). */
export async function atlasHudDrag(): Promise<void> {
  await call("atlas_hud_drag");
}

/** A double click on the pill: back to the bottom centre, and the saved place is forgotten. */
export async function atlasHudReset(): Promise<void> {
  await call("atlas_hud_reset");
}

/** Called by the outline window when it has nothing left to draw. `shown`: the show it answers. */
export async function atlasHighlightHide(shown?: number): Promise<void> {
  await call("atlas_highlight_hide", shown === undefined ? undefined : { shown });
}

/** Called by a scene window (one per display) when it has nothing left to draw. `shown`: the show it
 *  answers. */
export async function atlasSceneHide(idx: number, shown?: number): Promise<void> {
  await call("atlas_scene_hide", shown === undefined ? { idx } : { idx, shown });
}

/** Asked once by a scene window that has just begun to listen: where things are, and the last show it may have missed. */
export async function atlasSceneLayout(): Promise<AtlasLayoutEvent | null> {
  return parseLayoutEvent(await call("atlas_scene_layout"));
}

/** A string payload is JSON text; anything that does not parse is dropped by the caller's validator. */
function decode(payload: unknown): unknown {
  if (!isStr(payload)) return payload;
  try {
    return JSON.parse(payload);
  } catch {
    return null;
  }
}

async function subscribe<T>(channel: string, parse: (v: unknown) => T | null, cb: (e: T) => void): Promise<(() => void) | null> {
  try {
    return await listen(channel, (e) => {
      const parsed = parse(decode((e as { payload?: unknown } | null)?.payload));
      if (parsed) cb(parsed);
    });
  } catch {
    return null;
  }
}

export function onAtlasState(cb: (e: AtlasStateEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://state", parseState, cb);
}

export function onAtlasTranscript(cb: (e: AtlasTranscriptEvent | AtlasNotUnderstoodEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://transcript", parseTranscript, cb);
}

export function onAtlasReceipt(cb: (e: AtlasReceiptEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://receipt", parseReceipt, cb);
}

export function onAtlasConfirm(cb: (e: AtlasConfirmEvent | AtlasConfirmClosedEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://confirm", parseConfirm, cb);
}

export function onAtlasHighlight(cb: (e: AtlasHighlightEvent | AtlasHighlightClearEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://highlight", parseHighlight, cb);
}

export function onAtlasSay(cb: (e: AtlasSayEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://say", parseSay, cb);
}

export function onAtlasStep(cb: (e: AtlasStepEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://step", parseStep, cb);
}

export function onAtlasCursor(cb: (e: AtlasCursorEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://cursor", parseCursor, cb);
}

export function onAtlasAnswer(cb: (e: AtlasAnswerEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://answer", parseAnswer, cb);
}

export function onAtlasPoint(cb: (e: AtlasPointEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://point", parsePoint, cb);
}

export function onAtlasInk(cb: (e: AtlasInkEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://ink", parseInk, cb);
}

export function onAtlasInkClear(cb: (e: AtlasInkClearEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://ink-clear", parseInkClear, cb);
}

export function onAtlasInkRemove(cb: (e: AtlasInkRemoveEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://ink-remove", parseInkRemove, cb);
}

export function onAtlasLayout(cb: (e: AtlasLayoutEvent) => void): Promise<(() => void) | null> {
  return subscribe("atlas://layout", parseLayoutEvent, cb);
}
