//! Actions, deliveries and receipts. An uncertain delivery is terminal: it is never auto-retried.
//!
//! Contract. `receipt(delivery, verify) -> (Disposition, retry_safe)`:
//!
//! | delivery        | Verified                | NoEvidence                |
//! |-----------------|-------------------------|---------------------------|
//! | Refused(_)      | (NotDelivered, true)    | (NotDelivered, true)      |
//! | NotPerformed(_) | (NotDelivered, true)    | (NotDelivered, true)      |
//! | Sent            | (DeliveredVerified, false) | (DeliveredUnverified, false) |
//! | SentUncertain   | (DeliveredVerified, false) | (DeliveredUnverified, false) |
//!
//! `retry_safe` is true only for NotDelivered.
//!
//! `delivery_from_ax_error(code)` maps a raw `AXError` (0 = success):
//! -25204 CannotComplete -> `SentUncertain`; -25206 ActionUnsupported, -25202 InvalidUIElement,
//! -25201 IllegalArgument, -25205 AttributeUnsupported, -25211 APIDisabled -> `NotPerformed(..)`;
//! 0 -> `Sent`. Every other code (generic failure, NoValue, NotImplemented, unknown) is
//! `SentUncertain`: when in doubt the action may have landed, so it must not be retried.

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

/// How long a key or a mouse button stays down. A part of the key and of the click, no action of its own: whatever
/// judges the tapped one judges the held one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hold {
    /// Down and up at once.
    #[default]
    Tap,
    /// For so many milliseconds.
    For(u16),
    /// Until an `Action::Release`, or until `hold::Holds` lets go by itself.
    Open,
}

/// What an `Action::Release` lets go of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Release {
    All,
    Mouse,
    /// A key by its name, whatever modifiers it was pressed with.
    Key(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
}

/// How a click is given: the modifier keys held during it (cmd-click adds to a selection, shift-click extends it),
/// and how long the button stays down (a single left click only).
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
    /// Type over what is selected in the field now: the planner's own doing, just before. A `TypeText` never does
    /// (the selection may be the user's). `must`: it selected something, so with nothing selected nothing is typed;
    /// else it only went into the field, and the text is typed at the caret then.
    TypeOver {
        text: String,
        must: bool,
    },
    /// Select these words in the field's text, by their place in it (never by pixel).
    SelectText(String),
    Key(KeyCombo),
    /// Lets go of what Atlas holds down. Touches nothing else, so it needs no target and nobody is asked.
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
    /// Menu bar path, outermost first: `["File", "New Window"]`.
    MenuPath(Vec<String>),
    OpenApp(String),
    /// Open anything by name through Spotlight: cmd+space, the query, return, all through the HID tap (global
    /// keys, never aimed at the driven app). Binds no target.
    Spotlight(String),
    /// A mouse click at a global screen point (top-left origin, the space of AX frames).
    /// `count` is 1 (click), 2 (double click) or 3 (triple click: a line or paragraph). Delivered through
    /// the HID tap with the real pointer moved onto the point and put back (see `actuate::Ptr`).
    ClickAt {
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
        mods: Mods,
    },
    /// Press at `from`, move, release at `to` (global points).
    DragAt {
        from: (f64, f64),
        to: (f64, f64),
    },
    /// Move the real pointer onto a global point and rest there, pressing nothing (menus, tooltips).
    Hover {
        x: f64,
        y: f64,
    },
    /// `http`/`https` URL, opened with `/usr/bin/open` in the browser in front, else in the default one.
    OpenUrl(String),
    /// A picture of `rect` (global points; `None`: the whole screen) saved on the Desktop and put on
    /// the clipboard, like the user's own Cmd+Shift+4.
    Screenshot {
        rect: Option<Rect>,
    },
}

impl Action {
    /// The name of the variant, nothing of its payload (typed text, a name or a URL): safe for the log.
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

/// An action the resolver or planner bound to a target; what `classify` judges.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedAction {
    pub action: Action,
    pub target: Option<NodeId>,
    /// Process the action is aimed at.
    pub pid: i32,
    pub bundle_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefuseReason {
    StaleRef,
    StaleEpoch,
    NotFresh,
    UserActive,
    /// Secure Event Input is on (a password field somewhere): the tap cannot see Esc, so nothing may
    /// act. Not the user taking over; the receipt says so.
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
    /// A `type` aimed at an element that takes no text (a button, a slider): the click that would give
    /// it the focus is skipped, so nothing was pressed. Not a missing attribute: the receipt must not
    /// send the planner to click the element by pixel.
    NotATextBox,
    /// `spotlight`: its search box did not come up in time, so nothing was typed.
    SpotlightNotOpen,
    /// `spotlight`: its search box went away before the return, so none was sent.
    SpotlightLostFocus,
    /// Text meant to go over the selection Atlas made, and that is not what is selected there now: typed, it would
    /// stand beside the old words or delete the person's.
    NothingSelected,
    /// `SelectText`: the field's text does not hold these words, or holds them more than once.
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
