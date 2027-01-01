//! Actions, deliveries and receipts. An uncertain delivery is terminal: it is never auto-retried.

use super::model::{Epoch, NodeId, Rect};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyCombo {
    /// Key name, compared case-insensitively: `q`, `w`, `delete`, `backspace`, `enter`, `return`, `c`, ...
    pub key: String,
    pub cmd: bool,
    pub shift: bool,
    pub opt: bool,
    pub ctrl: bool,
    pub hold: Hold,
}

/// A held key or click is judged like a tapped one, so this is not an action of its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hold {
    #[default]
    Tap,
    For(u16),
    /// Until an `Action::Release`, or until `hold::Holds` lets go by itself.
    Open,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Release {
    All,
    Mouse,
    Key(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
}

/// Held modifiers of a click and how long its button stays down (a single left click only).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub cmd: bool,
    pub shift: bool,
    pub opt: bool,
    pub ctrl: bool,
    pub hold: Hold,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Press,
    ShowMenu,
    Raise,
    SetValue(String),
    TypeText(String),
    /// Clear the field (select all, delete) and type new text; an empty string clears only. Works
    /// where `AXSetValue` is refused (web/Chromium fields).
    ReplaceText(String),
    /// Types over the selection the planner just made; `TypeText` never does (the selection may be the user's).
    /// `must`: with nothing selected nothing is typed, else the text goes in at the caret.
    TypeOver {
        text: String,
        must: bool,
    },
    SelectText(String),
    Key(KeyCombo),
    /// Touches only what Atlas holds down, so it needs no target and no confirmation.
    Release(Release),
    Scroll {
        dy: i32,
    },
    /// Pages in either direction (`dx` right, `dy` down), at a global point; `None`: at the target
    /// element, else in the middle of the window.
    ScrollBy {
        at: Option<(f64, f64)>,
        dx: i32,
        dy: i32,
    },
    /// Outermost first: `["File", "New Window"]`.
    MenuPath(Vec<String>),
    OpenApp(String),
    /// Global keys through the HID tap, never aimed at the driven app.
    Spotlight(String),
    /// Global point, top-left origin (the space of AX frames). `count` is 1 to 3.
    ClickAt {
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
        mods: Mods,
    },
    DragAt {
        from: (f64, f64),
        to: (f64, f64),
    },
    Hover {
        x: f64,
        y: f64,
    },
    /// `http`/`https` only; opens in the browser in front, else the default one.
    OpenUrl(String),
    /// Saved on the Desktop and put on the clipboard. `rect: None` is the whole screen.
    Screenshot {
        rect: Option<Rect>,
    },
}

impl Action {
    /// Nothing of the payload (typed text, a name, a URL), so it is safe to log.
    pub fn kind(&self) -> &'static str {
        match self {
            Action::Press => "Press",
            Action::ShowMenu => "ShowMenu",
            Action::Raise => "Raise",
            Action::SetValue(_) => "SetValue",
            Action::TypeText(_) => "TypeText",
            Action::ReplaceText(_) => "ReplaceText",
            Action::TypeOver { .. } => "TypeOver",
            Action::SelectText(_) => "SelectText",
            Action::Key(_) => "Key",
            Action::Release(_) => "Release",
            Action::Scroll { .. } | Action::ScrollBy { .. } => "Scroll",
            Action::MenuPath(_) => "MenuPath",
            Action::OpenApp(_) => "OpenApp",
            Action::Spotlight(_) => "Spotlight",
            Action::ClickAt { .. } => "ClickAt",
            Action::DragAt { .. } => "DragAt",
            Action::Hover { .. } => "Hover",
            Action::OpenUrl(_) => "OpenUrl",
            Action::Screenshot { .. } => "Screenshot",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedAction {
    pub action: Action,
    pub target: Option<NodeId>,
    pub pid: i32,
    pub bundle_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefuseReason {
    StaleRef,
    StaleEpoch,
    NotFresh,
    UserActive,
    /// Secure Event Input is on: the tap cannot see Esc, so nothing may act.
    SecureInput,
    Covered,
    SecureField,
    OwnProcess,
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AxErr {
    ActionUnsupported,
    InvalidUIElement,
    IllegalArgument,
    AttributeUnsupported,
    ApiDisabled,
    /// Nothing was pressed. Kept apart from a missing attribute so the planner is not sent to click it by pixel.
    NotATextBox,
    SpotlightNotOpen,
    SpotlightLostFocus,
    /// The selection Atlas made is gone: typing would stand beside the old words or delete the person's.
    NothingSelected,
    /// `SelectText`: the words are absent or there more than once.
    WordsNotThere,
    WordsNotUnique,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Refused(RefuseReason),
    NotPerformed(AxErr),
    Sent,
    SentUncertain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyOutcome {
    Verified,
    NoEvidence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    DeliveredVerified,
    DeliveredUnverified,
    NotDelivered,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub action_id: u64,
    pub epoch: Epoch,
    pub disposition: Disposition,
    pub retry_safe: bool,
    pub reason: Option<String>,
    pub ms: u32,
}

pub fn receipt(d: Delivery, v: VerifyOutcome) -> (Disposition, bool) {
    match (d, v) {
        // Nothing was sent: the only case that may be retried.
        (Delivery::Refused(_) | Delivery::NotPerformed(_), _) => (Disposition::NotDelivered, true),
        (Delivery::Sent | Delivery::SentUncertain, VerifyOutcome::Verified) => {
            (Disposition::DeliveredVerified, false)
        }
        (Delivery::Sent | Delivery::SentUncertain, VerifyOutcome::NoEvidence) => {
            (Disposition::DeliveredUnverified, false)
        }
    }
}

pub fn delivery_from_ax_error(code: i32) -> Delivery {
    match code {
        0 => Delivery::Sent,
        -25206 => Delivery::NotPerformed(AxErr::ActionUnsupported),
        -25202 => Delivery::NotPerformed(AxErr::InvalidUIElement),
        -25201 => Delivery::NotPerformed(AxErr::IllegalArgument),
        -25205 => Delivery::NotPerformed(AxErr::AttributeUnsupported),
        -25211 => Delivery::NotPerformed(AxErr::ApiDisabled),
        // CannotComplete and every code we do not know: the action may have landed.
        _ => Delivery::SentUncertain,
    }
}
