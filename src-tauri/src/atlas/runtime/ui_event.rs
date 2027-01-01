//! What the backend tells the frontend: the UI states and the `UiEvent`s.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiState {
    Idle,
    Listening,
    Thinking,
    Acting,
    /// Nothing is done until a control shows what the planner waits for (`when`).
    Waiting,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SayKind {
    Say,
    Ask,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorPhase {
    Fly,
    Press,
    Rest,
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InkAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InkValign {
    Top,
    Middle,
    Bottom,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    State {
        state: UiState,
        voice: VoiceState,
        reason: Option<String>,
        /// The last app in front that is not Atlas.
        target_app: Option<String>,
    },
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
    /// `rect` is in AX screen coordinates.
    Highlight {
        rect: Rect,
        action_id: u64,
    },
    HighlightClear {
        action_id: u64,
    },
    Step {
        action_id: u64,
        text: String,
    },
    /// `x`, `y` are global points.
    Cursor {
        x: f64,
        y: f64,
        action_id: u64,
        label: Option<String>,
        phase: CursorPhase,
        /// A `fly`'s duration: the executor waits it out before the click.
        ms: Option<u32>,
    },
    /// `anchor` is in global points; without one it is shown near the pill.
    Answer {
        text: String,
        anchor: Option<Rect>,
    },
    /// Nothing is clicked.
    Point {
        x: f64,
        y: f64,
        label: String,
    },
    Ink(Ink),
    AlignedNote(Ink, InkAlign, InkValign),
    InkClear,
    InkRemove {
        id: String,
    },
}

/// Global points. `x2`/`y2` are the end point of an arrow; `text` belongs to a label.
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
    /// In points; `None`: the overlay's default.
    pub size: Option<f64>,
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
