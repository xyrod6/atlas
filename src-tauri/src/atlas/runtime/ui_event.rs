//! What the runtime, the executor and the planner port tell the frontend: the UI states and the
//! `UiEvent`s, with their wire form (`to_json`) and the Tauri channel each one goes out on.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiState {
    Idle,
    Listening,
    Thinking,
    Acting,
    Confirming,
    Paused,
    Killed,
    NeedsPermission,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceState {
    Absent,
    Connected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptStage {
    Partial,
    Final,
    Typed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiDisposition {
    DeliveredVerified,
    DeliveredUnverified,
    NotDelivered,
}

impl UiDisposition {
    /// The wire name, also what the planner reads in its receipts.
    pub fn name(self) -> &'static str {
        match self {
            UiDisposition::DeliveredVerified => "delivered_verified",
            UiDisposition::DeliveredUnverified => "delivered_unverified",
            UiDisposition::NotDelivered => "not_delivered",
        }
    }
}

impl From<Disposition> for UiDisposition {
    fn from(d: Disposition) -> UiDisposition {
        match d {
            Disposition::DeliveredVerified => UiDisposition::DeliveredVerified,
            Disposition::DeliveredUnverified => UiDisposition::DeliveredUnverified,
            Disposition::NotDelivered => UiDisposition::NotDelivered,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmOutcome {
    Approved,
    Denied,
    Expired,
    Cancelled,
}

/// What a `Say` is: the planner talking (`say`, `done`), a question for the user (`ask`), or a
/// failure to report (`error`: not understood, a planner that could not run, a cap hit).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SayKind {
    Say,
    Ask,
    Error,
}

/// Where an action is for the AI cursor: it flies before a pointer action, presses right before the OS call
/// and rests after the receipt (`atlas://cursor`, `phase`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorPhase {
    Fly,
    Press,
    Rest,
}

/// What an ink drawing is (`atlas://ink`, `shape`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InkShape {
    Box,
    Circle,
    Arrow,
    Label,
    Underline,
    /// A text box (`text`, `size`) in the rect; stays across requests until cleared or deleted.
    Note,
    /// A freehand line through `points`; stays like a note.
    Path,
}

/// Ink colour (`atlas://ink`, `color`); `accent` is the app's accent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InkColor {
    Accent,
    Red,
    Green,
    Yellow,
    Blue,
    Orange,
    Pink,
    Purple,
    White,
}

/// Where a note's text is in its box, across (`atlas://ink`, `align`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InkAlign {
    Left,
    Center,
    Right,
}

/// Where a note's text is in its box, up and down (`atlas://ink`, `valign`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InkValign {
    Top,
    Middle,
    Bottom,
}

/// The events the windows consume. Wire form (`to_json`, internally tagged by `type`):
///
/// | variant | `type` | fields | `channel` |
/// |-|-|-|-|
/// | `State` | `state` | `state`, `voice` (snake_case strings), `reason` (string or null), `target_app` (the display name of the app Atlas acts on, or null) | `state` |
/// | `Transcript` | `transcript` | `session` (number or null), `text`, `stage` | `transcript` |
/// | `NotUnderstood` | `not_understood` | `text`, `ambiguous` | `transcript` |
/// | `Say` | `say` | `text`, `kind` (`"say"`, `"ask"` or `"error"`) | `say` |
/// | `Receipt` | `receipt` | `action_id`, `epoch` (numbers), `disposition`, `retry_safe`, `reason` (string or null), `ms` | `receipt` |
/// | `Confirm` | `confirm` | the `ConfirmRequest` fields | `confirm` |
/// | `ConfirmClosed` | `confirm_closed` | `id`, `outcome` | `confirm` |
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    State {
        state: UiState,
        voice: VoiceState,
        reason: Option<String>,
        /// The app Atlas acts on (the last app in front that is not Atlas).
        target_app: Option<String>,
    },
    /// What Atlas has to tell the user, for the HUD to show prominently (the transcript lines
    /// carry the same text with a "Atlas: " prefix, for the log).
    Say {
        text: String,
        kind: SayKind,
    },
    Transcript {
        session: Option<u64>,
        text: String,
        stage: TranscriptStage,
    },
    NotUnderstood {
        text: String,
        ambiguous: bool,
    },
    Receipt {
        action_id: u64,
        epoch: u64,
        disposition: UiDisposition,
        retry_safe: bool,
        reason: Option<String>,
        ms: u32,
    },
    Confirm(ConfirmRequest),
    ConfirmClosed {
        id: String,
        outcome: ConfirmOutcome,
    },
    /// Emitted by the executor (never the runtime) right before it acts: the on-screen outline goes
    /// around `rect`, the target's frame in AX screen coordinates.
    Highlight {
        rect: Rect,
        action_id: u64,
    },
    /// The OS call of `action_id` returned (or never started): the outline may go.
    HighlightClear {
        action_id: u64,
    },
    /// Emitted by the executor right before every action it performs: one line for the pill
    /// ("Pressing Reply"), see `overlay::step_text`.
    Step {
        action_id: u64,
        text: String,
    },
    /// The AI cursor. `x`, `y` are global points. The executor emits
    /// `fly` before every pointer action, `press` right before the OS call and `rest` after the receipt.
    Cursor {
        x: f64,
        y: f64,
        action_id: u64,
        label: Option<String>,
        phase: CursorPhase,
        /// A `fly`'s duration in ms (the executor waits it out before the click); `None` on the others.
        ms: Option<u32>,
    },
    /// An answer written on screen next to an anchor rectangle (global points), or near the
    /// pill when there is none. Emitted by the planner port.
    Answer {
        text: String,
        anchor: Option<Rect>,
    },
    /// The cursor flies there and shows a label chip; nothing is clicked.
    Point {
        x: f64,
        y: f64,
        label: String,
    },
    /// Ink; global points.
    Ink(Ink),
    /// A note whose text is not at the top left of its box: the same event with `align` and `valign`.
    AlignedNote(Ink, InkAlign, InkValign),
    InkClear,
    /// One mark goes (`atlas://ink-remove`).
    InkRemove {
        id: String,
    },
}

/// One drawn item. `x2`/`y2` are the end point of an arrow; `text` belongs to a label.
#[derive(Clone, Debug, PartialEq)]
pub struct Ink {
    pub id: String,
    pub shape: InkShape,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub x2: Option<f64>,
    pub y2: Option<f64>,
    pub text: Option<String>,
    pub color: InkColor,
    /// Text size of a note, in points; `None`: the overlay's default.
    pub size: Option<f64>,
    /// The points of a freehand line, global points.
    pub points: Option<Vec<(f64, f64)>>,
}

impl UiEvent {
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            UiEvent::State {
                state,
                voice,
                reason,
                target_app,
            } => {
                json!({"type": "state", "state": state, "voice": voice, "reason": reason, "target_app": target_app})
            }
            UiEvent::Say { text, kind } => json!({"type": "say", "text": text, "kind": kind}),
            UiEvent::Transcript {
                session,
                text,
                stage,
            } => {
                json!({"type": "transcript", "session": session, "text": text, "stage": stage})
            }
            UiEvent::NotUnderstood { text, ambiguous } => {
                json!({"type": "not_understood", "text": text, "ambiguous": ambiguous})
            }
            UiEvent::Receipt {
                action_id,
                epoch,
                disposition,
                retry_safe,
                reason,
                ms,
            } => json!({
                "type": "receipt",
                "action_id": action_id,
                "epoch": epoch,
                "disposition": disposition,
                "retry_safe": retry_safe,
                "reason": reason,
                "ms": ms,
            }),
            UiEvent::Confirm(req) => {
                let mut v = req.to_json();
                if let Some(o) = v.as_object_mut() {
                    o.insert("type".to_string(), json!("confirm"));
                }
                v
            }
            UiEvent::ConfirmClosed { id, outcome } => {
                json!({"type": "confirm_closed", "id": id, "outcome": outcome})
            }
            UiEvent::Highlight { rect, action_id } => {
                json!({"type": "highlight", "rect": {"x": rect.x, "y": rect.y, "w": rect.w, "h": rect.h}, "action_id": action_id})
            }
            UiEvent::HighlightClear { action_id } => {
                json!({"type": "highlight_clear", "action_id": action_id})
            }
            UiEvent::Step { action_id, text } => {
                json!({"type": "step", "action_id": action_id, "text": text})
            }
            UiEvent::Cursor {
                x,
                y,
                action_id,
                label,
                phase,
                ms,
            } => {
                let mut v = json!({
                    "type": "cursor", "x": x, "y": y, "action_id": action_id.to_string(), "label": label, "phase": phase,
                });
                if let Some(ms) = ms {
                    v["ms"] = json!(ms);
                }
                v
            }
            UiEvent::Answer { text, anchor } => json!({
                "type": "answer",
                "text": text,
                "x": anchor.map(|r| r.x),
                "y": anchor.map(|r| r.y),
                "w": anchor.map(|r| r.w),
                "h": anchor.map(|r| r.h),
            }),
            UiEvent::Point { x, y, label } => {
                json!({"type": "point", "x": x, "y": y, "label": label})
            }
            UiEvent::Ink(i) => {
                let mut v = json!({
                    "type": "ink", "id": i.id, "shape": i.shape, "x": i.x, "y": i.y, "w": i.w, "h": i.h,
                    "x2": i.x2, "y2": i.y2, "text": i.text, "color": i.color,
                });
                // Only the shapes that have them carry these keys.
                if let Some(size) = i.size {
                    v["size"] = json!(size);
                }
                if let Some(points) = &i.points {
                    v["points"] = json!(points.iter().map(|(x, y)| [x, y]).collect::<Vec<_>>());
                }
                v
            }
            UiEvent::AlignedNote(i, align, valign) => {
                let mut v = UiEvent::Ink(i.clone()).to_json();
                v["align"] = json!(align);
                v["valign"] = json!(valign);
                v
            }
            UiEvent::InkClear => json!({"type": "ink_clear"}),
            UiEvent::InkRemove { id } => json!({"type": "ink_remove", "id": id}),
        }
    }

    /// Suffix of the Tauri event `atlas://<channel>`.
    pub fn channel(&self) -> &'static str {
        match self {
            UiEvent::State { .. } => "state",
            UiEvent::Say { .. } => "say",
            UiEvent::Transcript { .. } | UiEvent::NotUnderstood { .. } => "transcript",
            UiEvent::Receipt { .. } => "receipt",
            UiEvent::Confirm(_) | UiEvent::ConfirmClosed { .. } => "confirm",
            UiEvent::Highlight { .. } | UiEvent::HighlightClear { .. } => "highlight",
            UiEvent::Step { .. } => "step",
            UiEvent::Cursor { .. } => "cursor",
            UiEvent::Answer { .. } => "answer",
            UiEvent::Point { .. } => "point",
            UiEvent::Ink(_) | UiEvent::AlignedNote(..) => "ink",
            UiEvent::InkClear => "ink-clear",
            UiEvent::InkRemove { .. } => "ink-remove",
        }
    }
}
