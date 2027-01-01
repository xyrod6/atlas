//! Actuator decision layer: every decision the macOS actuator makes, as pure code over an injectable OS seam
//! (`ActOs`). `mac/act.rs` is the real one; nothing here touches the OS.

use std::time::Duration;

use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

use super::action::{
    delivery_from_ax_error, Action, AxErr, Delivery, Hold, KeyCombo, MouseButton, RefuseReason,
    Release, ResolvedAction, VerifyOutcome,
};
use super::hold::{self, Gate, Held, Holds};
use super::model::{DeskEvent, Identity, Node, NodeId, Rect, Snapshot};
use super::refs::identity_of;
use super::safety::is_risky_label;
use super::typing::{chunks, plan, plan_over, plan_replace, TypeTarget, TypingStep};
use super::walk::{is_browser, may_set_value, AppKind, ReadErr, SetValueFacts, WalkBudget};

mod date_field;
mod open_link;
mod spotlight;
mod type_field;
use date_field::fill_date;
pub use date_field::{date_of, order_of, FieldPart, Unit};
pub use open_link::{link_opened, FrontPage, LinkIo, LINK_OPEN_MS, LINK_REST_MS, LINK_SEEN_MS};
use spotlight::{spotlight, spotlight_evidence};
use type_field::{
    entering_selected, replace_text, select_text, type_by_key, type_over, type_text, TypeCtx,
    SELECTION_WAIT_MS,
};

/// `kCGEventSourceUserData` on every synthetic event; the input tap filters on it. Non-zero ("ATLAS").
pub const ATLAS_EVENT_TAG: i64 = 0x004B_4553_5452_454C;
/// `CGEventKeyboardSetUnicodeString` takes at most this many UTF-16 code units per event.
pub const MAX_UNICODE_UNITS: usize = 20;
/// Points.
pub const ANCHOR_FRAME_TOLERANCE_PX: f64 = 8.0;
pub const VERIFY_WAIT_MS: u64 = 150;
pub const VERIFY_POLL_MS: u64 = 25;
/// For a key, a scroll and a menu path.
pub const SLOW_VERIFY_WAIT_MS: u64 = 400;
/// A click's change must last this long: a button that shows only while the pointer is over its row is no
/// evidence.
pub const POINTER_REST_MS: u64 = 75;
pub const SCROLL_REST_MS: u64 = 100;
/// For an app whose last key showed no evidence (2048 in Chrome emits no AX events: 8 arrow keys spent 400 ms
/// each waiting for one).
pub const KEY_QUIET_WAIT_MS: u64 = 60;
pub const KEY_QUIET_WINDOW_MS: u64 = 5_000;

/// The focus is polled after `ax_focus`: Chromium (Teams, Slack) moves it a few frames later.
pub const FOCUS_POLL_MS: u64 = 25;
pub const FOCUS_WAIT_MS: u64 = 300;

/// `Scroll { dy }` counts pages, down positive; a positive wheel line moves the content down (view scrolls up).
pub const LINES_PER_PAGE: i32 = 10;
pub const MAX_WHEEL_LINES: i32 = 200;

// Carbon virtual key codes.
const KEY_A: u16 = 0;
const KEY_DELETE: u16 = 51;
const KEY_RIGHT: u16 = 124;
const KEY_DOWN: u16 = 125;

/// Read live, just before the act.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TargetFacts {
    pub role: String,
    pub subrole: Option<String>,
    /// Short names, see `walk::short_action`.
    pub actions: Vec<String>,
    /// `AXValue` is settable.
    pub settable: bool,
    pub in_web_area: bool,
    pub app_kind: AppKind,
    pub focused: bool,
    /// `None`: unreadable. Typing refuses then, as it would replace an unseen selection.
    pub has_selection: Option<bool>,
    pub frame: Option<Rect>,
    /// Such an `AXGroup` is a container: its centre is some other element.
    pub has_pressable_children: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mechanism {
    AxPress,
    AxShowMenu,
    AxRaise,
    AxSetValue(String),
    EchoType {
        focus_first: bool,
        steps: Vec<TypingStep>,
    },
    PostKey(KeyCombo),
    /// A system-wide shortcut (`is_system_combo`), posted through the HID tap with real modifier events.
    GlobalKey(KeyCombo),
    PostScroll {
        dy: i32,
    },
    /// Always through the HID tap.
    WheelAt {
        at: Option<(f64, f64)>,
        dx: i32,
        dy: i32,
    },
    MenuPath(Vec<String>),
    /// argv for `/usr/bin/open`.
    OpenApp(Vec<String>),
    /// All through the HID tap, aimed at no app.
    Spotlight(String),
    PostClick {
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
    },
    PostDrag {
        from: (f64, f64),
        to: (f64, f64),
    },
    /// The pointer stays there: no button, no restore.
    PostHover {
        x: f64,
        y: f64,
    },
    /// Validated http/https, so never an option of `/usr/bin/open`.
    OpenUrl(Vec<String>),
    /// `None`: the whole screen. The platform runs it detached.
    Screenshot(Option<Rect>),
}

pub fn is_http_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    else {
        return false;
    };
    url.len() <= 2048
        && rest
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '[')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn finite_point((x, y): (f64, f64)) -> bool {
    x.is_finite() && y.is_finite()
}

fn is_secure(f: &TargetFacts) -> bool {
    f.role == "AXSecureTextField" || f.subrole.as_deref() == Some("AXSecureTextField")
}

fn not_performed(e: AxErr) -> Delivery {
    Delivery::NotPerformed(e)
}

/// A text box whatever else the element reports.
pub fn is_text_role(role: &str) -> bool {
    matches!(role, "AXTextField" | "AXTextArea" | "AXComboBox")
}

/// Settable and unpressable like a text box, but never take typed text: value controls, and a web page itself.
pub fn is_non_text_role(role: &str) -> bool {
    matches!(
        role,
        "AXSlider" | "AXLevelIndicator" | "AXScrollBar" | "AXValueIndicator" | "AXWebArea"
    )
}

/// Typed values that are no text. Nothing tells them from a native stepper, so whether one takes keys is seen only
/// when it is asked to take the keyboard.
pub fn is_typed_value(role: &str) -> bool {
    matches!(
        role,
        "AXIncrementor" | "AXDateField" | "AXTimeField" | "AXDateTimeArea"
    )
}

/// A readable selection is what tells a web rich-text box (group role) from a slider or stepper. An unreadable
/// role fails closed.
pub fn is_text_box(f: &TargetFacts) -> bool {
    is_text_role(&f.role)
        || (!f.role.is_empty()
            && !is_non_text_role(&f.role)
            && f.settable
            && !f.actions.iter().any(|a| a == "press")
            && f.has_selection.is_some())
}

/// A Chromium rich-text box reports no selection until it has the focus, so typing focuses it and reads again.
pub fn is_maybe_text_box(f: &TargetFacts) -> bool {
    !is_text_box(f)
        && !f.role.is_empty()
        && !is_non_text_role(&f.role)
        && !is_typed_value(&f.role)
        && f.settable
        && !f.actions.iter().any(|a| a == "press")
}

/// Page text is not refused before the focus: focusing it presses nothing, and it is what a planner names inside
/// a focused rich-text box.
fn is_page_text(f: &TargetFacts) -> bool {
    !f.role.is_empty()
        && !is_non_text_role(&f.role)
        && !is_typed_value(&f.role)
        && !f.settable
        && !f.actions.iter().any(|a| a == "press")
        && f.has_selection.is_some()
}

/// Roles whose centre is some other element.
fn is_press_container(f: &TargetFacts) -> bool {
    matches!(
        f.role.as_str(),
        "AXWebArea"
            | "AXWindow"
            | "AXScrollArea"
            | "AXSplitGroup"
            | "AXList"
            | "AXOutline"
            | "AXTable"
    ) || (f.role == "AXGroup" && f.has_pressable_children)
}

pub fn choose_mechanism(
    action: &Action,
    target: Option<&TargetFacts>,
) -> Result<Mechanism, Delivery> {
    let need_target = || target.ok_or(not_performed(AxErr::InvalidUIElement));
    match action {
        Action::Press => {
            let f = need_target()?;
            if f.actions.iter().any(|a| a == "press") {
                return Ok(Mechanism::AxPress);
            }
            // Click its centre as a person would. Never a secure element or a container: the centre of a container
            // is an element that `vet` never classified.
            if is_press_container(f) {
                return Err(not_performed(AxErr::ActionUnsupported));
            }
            match f.frame.as_ref().and_then(frame_center) {
                Some((x, y)) if !is_secure(f) => Ok(Mechanism::PostClick {
                    x,
                    y,
                    button: MouseButton::Left,
                    count: 1,
                }),
                _ => Err(not_performed(AxErr::ActionUnsupported)),
            }
        }
        Action::ShowMenu => {
            let f = need_target()?;
            if f.actions.iter().any(|a| a == "menu") {
                return Ok(Mechanism::AxShowMenu);
            }
            // No menu action (most rows, images, canvases): right-click its middle.
            match f.frame.as_ref().and_then(frame_center) {
                Some((x, y)) if !is_secure(f) => Ok(Mechanism::PostClick {
                    x,
                    y,
                    button: MouseButton::Right,
                    count: 1,
                }),
                _ => Err(not_performed(AxErr::ActionUnsupported)),
            }
        }
        Action::Raise => Ok(Mechanism::AxRaise),
        Action::SetValue(text) => {
            let f = need_target()?;
            if is_secure(f) {
                return Err(Delivery::Refused(RefuseReason::SecureField));
            }
            let facts = SetValueFacts {
                role: f.role.clone(),
                subrole: f.subrole.clone(),
                app_kind: f.app_kind,
                in_web_area: f.in_web_area,
                settable: f.settable,
            };
            if may_set_value(&facts) {
                Ok(Mechanism::AxSetValue(text.clone()))
            } else {
                Err(not_performed(AxErr::AttributeUnsupported))
            }
        }
        Action::TypeText(text) => {
            let f = need_target()?;
            if is_secure(f) {
                return Err(Delivery::Refused(RefuseReason::SecureField));
            }
            if text.is_empty() {
                return Err(not_performed(AxErr::IllegalArgument));
            }
            // Typing over a selection that could not be read would replace it unseen.
            let Some(has_selection) = f.has_selection else {
                return Err(not_performed(AxErr::AttributeUnsupported));
            };
            // `plan` only fails for a secure target, which was refused above.
            let steps = plan(
                text,
                &TypeTarget {
                    secure: false,
                    has_selection,
                },
            )
            .map_err(|_| Delivery::Refused(RefuseReason::SecureField))?;
            Ok(Mechanism::EchoType {
                focus_first: !f.focused,
                steps,
            })
        }
        // Both need a live look at the selection: `actuate` does them itself.
        Action::TypeOver { .. } | Action::SelectText(_) => {
            Err(not_performed(AxErr::InvalidUIElement))
        }
        Action::ReplaceText(text) => {
            let f = need_target()?;
            if is_secure(f) {
                return Err(Delivery::Refused(RefuseReason::SecureField));
            }
            // No `may_set_value` check: typing works where `AXSetValue` is refused. The field is cleared first.
            Ok(Mechanism::EchoType {
                focus_first: !f.focused,
                steps: plan_replace(text),
            })
        }
        Action::Key(k) => {
            if key_code(&k.key).is_none() {
                Err(not_performed(AxErr::IllegalArgument))
            } else if is_system_combo(k) && k.hold != Hold::Tap {
                // The system acts on key down; held, it would keep the modifiers down for everything else.
                Err(not_performed(AxErr::ActionUnsupported))
            } else if is_system_combo(k) {
                Ok(Mechanism::GlobalKey(k.clone()))
            } else {
                Ok(Mechanism::PostKey(k.clone()))
            }
        }
        Action::Scroll { dy } => {
            if *dy == 0 {
                Err(not_performed(AxErr::IllegalArgument))
            } else {
                Ok(Mechanism::PostScroll { dy: *dy })
            }
        }
        Action::ScrollBy { at, dx, dy } => {
            if (*dx, *dy) == (0, 0) || at.is_some_and(|p| !finite_point(p)) {
                Err(not_performed(AxErr::IllegalArgument))
            } else {
                Ok(Mechanism::WheelAt {
                    at: *at,
                    dx: *dx,
                    dy: *dy,
                })
            }
        }
        Action::MenuPath(items) => {
            if items.is_empty() || items.iter().any(|i| i.trim().is_empty()) {
                Err(not_performed(AxErr::IllegalArgument))
            } else {
                Ok(Mechanism::MenuPath(items.clone()))
            }
        }
        Action::OpenApp(name) => {
            // `open` would read a leading dash as an option.
            let bad = name.trim().is_empty()
                || name.contains(['\0', '\n', '\r'])
                || name.starts_with('-');
            if bad {
                Err(not_performed(AxErr::IllegalArgument))
            } else {
                Ok(Mechanism::OpenApp(vec!["-a".to_string(), name.clone()]))
            }
        }
        Action::Spotlight(query) => {
            // A line break typed into Spotlight acts as return and would launch the top hit.
            if query.trim().is_empty() || query.contains(['\0', '\n', '\r']) {
                Err(not_performed(AxErr::IllegalArgument))
            } else {
                Ok(Mechanism::Spotlight(query.clone()))
            }
        }
        Action::ClickAt {
            x,
            y,
            button,
            count,
            mods,
        } => {
            let may_hold = mods.hold == Hold::Tap || (*button, *count) == (MouseButton::Left, 1);
            if finite_point((*x, *y)) && matches!(count, 1..=3) && may_hold {
                Ok(Mechanism::PostClick {
                    x: *x,
                    y: *y,
                    button: *button,
                    count: *count,
                })
            } else {
                Err(not_performed(AxErr::IllegalArgument))
            }
        }
        Action::DragAt { from, to } => {
            // A drag that goes nowhere is a click in disguise.
            if finite_point(*from) && finite_point(*to) && from != to {
                Ok(Mechanism::PostDrag {
                    from: *from,
                    to: *to,
                })
            } else {
                Err(not_performed(AxErr::IllegalArgument))
            }
        }
        // `actuate_with` lets go by itself.
        Action::Release(_) => Err(not_performed(AxErr::IllegalArgument)),
        Action::Hover { x, y } => {
            if finite_point((*x, *y)) {
                Ok(Mechanism::PostHover { x: *x, y: *y })
            } else {
                Err(not_performed(AxErr::IllegalArgument))
            }
        }
        Action::OpenUrl(url) => {
            if is_http_url(url) {
                Ok(Mechanism::OpenUrl(vec![url.clone()]))
            } else {
                Err(not_performed(AxErr::IllegalArgument))
            }
        }
        Action::Screenshot { rect } => match rect {
            Some(r)
                if !(r.x.is_finite()
                    && r.y.is_finite()
                    && r.w.is_finite()
                    && r.h.is_finite()
                    && r.w >= 1.0
                    && r.h >= 1.0) =>
            {
                Err(not_performed(AxErr::IllegalArgument))
            }
            _ => Ok(Mechanism::Screenshot(*rect)),
        },
    }
}

/// Carbon virtual key code (ANSI layout), case-insensitive.
pub fn key_code(name: &str) -> Option<u16> {
    Some(match name.to_ascii_lowercase().as_str() {
        "a" => 0,
        "s" => 1,
        "d" => 2,
        "f" => 3,
        "h" => 4,
        "g" => 5,
        "z" => 6,
        "x" => 7,
        "c" => 8,
        "v" => 9,
        "b" => 11,
        "q" => 12,
        "w" => 13,
        "e" => 14,
        "r" => 15,
        "y" => 16,
        "t" => 17,
        "1" => 18,
        "2" => 19,
        "3" => 20,
        "4" => 21,
        "6" => 22,
        "5" => 23,
        "9" => 25,
        "7" => 26,
        "8" => 28,
        "0" => 29,
        "o" => 31,
        "u" => 32,
        "i" => 34,
        "p" => 35,
        "l" => 37,
        "j" => 38,
        "k" => 40,
        "n" => 45,
        "m" => 46,
        "return" | "enter" => 36,
        "tab" => 48,
        "space" => 49,
        "delete" | "backspace" => 51,
        "esc" | "escape" => 53,
        "forwarddelete" => 117,
        "home" => 115,
        "pageup" => 116,
        "end" => 119,
        "pagedown" => 121,
        "left" => 123,
        "right" => 124,
        "down" => 125,
        "up" => 126,
        "[" | "leftbracket" => 33,
        "]" | "rightbracket" => 30,
        "=" | "equal" => 24,
        "-" | "minus" => 27,
        "," | "comma" => 43,
        "." | "period" => 47,
        "/" | "slash" => 44,
        ";" | "semicolon" => 41,
        "'" | "quote" => 39,
        "\\" | "backslash" => 42,
        "`" | "grave" | "backtick" => 50,
        "f1" => 122,
        "f2" => 120,
        "f3" => 99,
        "f4" => 118,
        "f5" => 96,
        "f6" => 97,
        "f7" => 98,
        "f8" => 100,
        "f9" => 101,
        "f10" => 109,
        "f11" => 103,
        "f12" => 111,
        _ => return None,
    })
}

// `kCGEventFlagMask*` bits.
const FLAG_SHIFT: u64 = 0x0002_0000;
const FLAG_CONTROL: u64 = 0x0004_0000;
const FLAG_OPTION: u64 = 0x0008_0000;
const FLAG_COMMAND: u64 = 0x0010_0000;
const FLAG_NUMERIC_PAD: u64 = 0x0020_0000;
const FLAG_SECONDARY_FN: u64 = 0x0080_0000;

pub fn key_flags(k: &KeyCombo) -> u64 {
    let mut f = 0;
    if k.shift {
        f |= FLAG_SHIFT;
    }
    if k.ctrl {
        f |= FLAG_CONTROL;
    }
    if k.opt {
        f |= FLAG_OPTION;
    }
    if k.cmd {
        f |= FLAG_COMMAND;
    }
    f
}

/// Adds the fn / numeric-pad bits a real keyboard sets: Ctrl+arrow for Spaces and some apps ignore an arrow
/// without them. For shortcuts only; typing keeps `key_flags`.
pub fn key_event_flags(k: &KeyCombo) -> u64 {
    let intrinsic = match key_code(&k.key) {
        // left, right, down, up
        Some(123..=126) => FLAG_SECONDARY_FN | FLAG_NUMERIC_PAD,
        // home, pageup, forwarddelete, end, pagedown, then the F-keys
        Some(115 | 116 | 117 | 119 | 121) => FLAG_SECONDARY_FN,
        Some(96..=101 | 103 | 109 | 111 | 118 | 120 | 122) => FLAG_SECONDARY_FN,
        _ => 0,
    };
    key_flags(k) | intrinsic
}

/// Shortcuts WindowServer / the Dock handle: a `CGEventPostToPid` event never reaches them. An exact allowlist;
/// cmd+f5 (VoiceOver) is left out on purpose.
pub fn is_system_combo(k: &KeyCombo) -> bool {
    let key = k.key.to_ascii_lowercase();
    let key = key.as_str();
    // (cmd, shift, opt, ctrl)
    match (k.cmd, k.shift, k.opt, k.ctrl) {
        (false, false, false, false) => key == "f11",
        // app switcher, Spotlight
        (true, false, false, false) => matches!(key, "tab" | "space"),
        (true, true, false, false) => matches!(key, "tab" | "3" | "4" | "5"),
        // input source, Mission Control / App Exposé / Spaces, Desktop N, menu bar / Dock / status menus
        (false, false, false, true) => matches!(
            key,
            "space"
                | "up"
                | "down"
                | "left"
                | "right"
                | "1"
                | "2"
                | "3"
                | "4"
                | "5"
                | "6"
                | "7"
                | "8"
                | "9"
                | "f2"
                | "f3"
                | "f8"
        ),
        (false, false, true, true) => key == "space",
        // screenshot to clipboard
        (true, true, false, true) => matches!(key, "3" | "4"),
        // lock screen
        (true, false, false, true) => key == "q",
        // Force Quit window, Dock hiding
        (true, false, true, false) => matches!(key, "esc" | "escape" | "d"),
        _ => false,
    }
}

/// Pieces of at most `max_units` UTF-16 units; a grapheme cluster is split only when it alone is longer.
pub fn split_utf16(text: &str, max_units: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_units = 0;
    for g in text.graphemes(true) {
        let units = g.encode_utf16().count();
        if units <= max_units {
            if cur_units + units > max_units {
                out.push(std::mem::take(&mut cur));
                cur_units = 0;
            }
            cur.push_str(g);
            cur_units += units;
            continue;
        }
        // An oversized cluster starts its own piece and is cut between chars.
        if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
            cur_units = 0;
        }
        for c in g.chars() {
            let cu = c.len_utf16();
            if cur_units + cu > max_units && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
                cur_units = 0;
            }
            cur.push(c);
            cur_units += cu;
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub enum RawEvent {
    Key {
        code: u16,
        down: bool,
        flags: u64,
    },
    Unicode {
        text: String,
        down: bool,
    },
    /// `dy` in lines, through the HID tap: Chrome ignores a pid-posted one.
    HidScroll {
        x: f64,
        y: f64,
        dy: i32,
    },
    /// Lines; positive moves the content down / right.
    Wheel {
        x: f64,
        y: f64,
        dx: i32,
        dy: i32,
    },
    /// Through the HID tap: it moves the real pointer.
    Mouse {
        kind: MouseKind,
        x: f64,
        y: f64,
        button: MouseButton,
        click_state: i64,
        /// Never what the user happens to hold.
        flags: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Move,
    Down,
    Up,
    Drag,
    /// Back to where the pointer was; the event's point is ignored.
    Restore,
}

/// Only `new` builds one, so the tag cannot be forgotten.
#[derive(Clone, Debug, PartialEq)]
pub struct SyntheticEvent {
    pub tag: i64,
    pub kind: RawEvent,
}

impl SyntheticEvent {
    pub fn new(kind: RawEvent) -> SyntheticEvent {
        SyntheticEvent {
            tag: ATLAS_EVENT_TAG,
            kind,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostErr;

/// Who owns the element under the point the raw event is aimed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cover {
    /// Keyboard events: no point involved.
    NotApplicable,
    At(i32),
    /// No point, or nothing found there: fail closed.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawGuard {
    pub target_pid: i32,
    pub secure_focus: bool,
    pub cover: Cover,
}

/// Secure focus is checked first.
pub fn raw_guard(g: &RawGuard) -> Result<(), RefuseReason> {
    if g.secure_focus {
        return Err(RefuseReason::SecureField);
    }
    match g.cover {
        Cover::NotApplicable => Ok(()),
        Cover::At(p) if p == g.target_pid => Ok(()),
        Cover::At(_) | Cover::Unknown => Err(RefuseReason::Covered),
    }
}

/// Hashes only what a person would see change, so two reads of an unchanged screen agree.
pub fn tree_digest(s: &Snapshot) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.nodes.len().hash(&mut h);
    for n in &s.nodes {
        (&n.role, &n.subrole, &n.title, &n.desc, &n.value, n.selected).hash(&mut h);
        if let Some(f) = n.frame {
            (
                f.x.round() as i64,
                f.y.round() as i64,
                f.w.round() as i64,
                f.h.round() as i64,
            )
                .hash(&mut h);
        }
    }
    h.finish()
}

/// A walk cut by time stops at another place each time, unlike one cut by the node or depth limits.
fn cut_by_time(s: &Snapshot) -> bool {
    let most = WalkBudget::default();
    let up = |id: &NodeId| s.nodes.get(id.0 as usize).and_then(|n| n.parent);
    let depth = |n: &Node| std::iter::successors(n.parent, up).take(most.max_depth);
    s.cut
        && !s.nodes.is_empty()
        && s.nodes.len() < most.max_nodes
        && !s.nodes.iter().any(|n| depth(n).count() >= most.max_depth)
}

/// What a walk had no time for would read as a change.
pub fn tree_look(before: &Snapshot, read: impl FnOnce() -> Option<Snapshot>) -> TreeLook {
    if cut_by_time(before) {
        return TreeLook::Unknown;
    }
    let Some(now) = read().filter(|now| !cut_by_time(now)) else {
        return TreeLook::Unknown;
    };
    match tree_digest(&now) {
        d if d == tree_digest(before) => TreeLook::Same,
        d => TreeLook::Changed(d),
    }
}

pub fn frame_center(r: &Rect) -> Option<(f64, f64)> {
    let finite = [r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite());
    (finite && r.w > 0.0 && r.h > 0.0).then(|| (r.x + r.w / 2.0, r.y + r.h / 2.0))
}

/// What a ref remembers beyond `Identity`, to re-check duplicate labels (recycled table rows).
#[derive(Clone, Debug, PartialEq)]
pub struct Anchor {
    pub identity: Identity,
    pub frame: Option<Rect>,
    pub index_in_parent: u32,
    /// Nodes in the snapshot with this identity, itself included; only the recorded side is consulted.
    pub duplicates: u32,
    /// List row text only: `Identity` leaves values out, and in a changed list another row may sit in the same
    /// place with the same frame.
    pub row_text: Option<String>,
}

/// `Anchor::row_text` of a text without a name of its own.
pub fn unnamed_text(role: &str, title: &str, desc: &str, value: Option<&str>) -> Option<String> {
    let unnamed = role == "AXStaticText" && title.is_empty() && desc.is_empty();
    value.filter(|_| unnamed).map(str::to_string)
}

pub fn in_row(s: &Snapshot, n: &crate::atlas::model::Node) -> bool {
    let mut up = n.parent;
    while let Some(a) = up.and_then(|p| s.nodes.get(p.0 as usize)) {
        if a.role == "AXRow" {
            return true;
        }
        up = a.parent;
    }
    false
}

/// Live position not found. No recorded anchor has it, so a duplicate-label recheck never matches.
pub const LIVE_INDEX_MISSING: u32 = u32::MAX;
/// The same when it could not be found out, or the element was found in the place of another.
pub const LIVE_INDEX_UNKNOWN: u32 = u32::MAX - 2;

pub fn live_index_in_parent(has_parent: bool, position: Option<usize>) -> u32 {
    if !has_parent {
        return 0;
    }
    match position {
        // Clamped below the sentinel so a huge real position can never alias "missing".
        Some(p) => p.min(LIVE_INDEX_MISSING as usize - 1) as u32,
        None => LIVE_INDEX_MISSING,
    }
}

/// One `AXSelectedTextRange` read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeRead {
    Length(isize),
    Unreadable,
}

pub fn selection_state(r: RangeRead) -> Option<bool> {
    match r {
        RangeRead::Length(n) if n > 0 => Some(true),
        RangeRead::Length(0) => Some(false),
        RangeRead::Length(_) | RangeRead::Unreadable => None,
    }
}

/// In UTF-16 units (what accessibility counts in): the only place, or the only one that is not inside a longer
/// word.
pub fn find_words(value: &str, words: &str) -> Result<(usize, usize), AxErr> {
    let joined = |a: Option<char>, b: Option<char>| {
        a.is_some_and(char::is_alphanumeric) && b.is_some_and(char::is_alphanumeric)
    };
    let found: Vec<usize> = value
        .char_indices()
        .map(|(i, _)| i)
        .filter(|&i| value[i..].starts_with(words))
        .collect();
    let whole: Vec<usize> = found
        .iter()
        .copied()
        .filter(|&i| {
            let after = value[i + words.len()..].chars().next();
            !joined(value[..i].chars().next_back(), words.chars().next())
                && !joined(words.chars().next_back(), after)
        })
        .collect();
    match (&found[..], &whole[..]) {
        ([], _) => Err(AxErr::WordsNotThere),
        ([i], _) | (_, [i]) => Ok((
            value[..*i].encode_utf16().count(),
            words.encode_utf16().count(),
        )),
        _ => Err(AxErr::WordsNotUnique),
    }
}

const AX_INVALID_UI_ELEMENT: i32 = -25202;
const AX_ILLEGAL_ARGUMENT: i32 = -25201;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuLookup {
    Found {
        has_submenu: bool,
    },
    Missing,
    /// The last entry is there and greyed out.
    Disabled,
    /// Raw `AXError`.
    ReadFailed(i32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuStep {
    Press {
        descend: bool,
    },
    /// Raw `AXError`; nothing is pressed at this step.
    Abort(i32),
}

/// A leaf in the middle of a path is never pressed.
pub fn menu_step(is_last: bool, lookup: &MenuLookup) -> MenuStep {
    match lookup {
        MenuLookup::ReadFailed(code) => MenuStep::Abort(*code),
        MenuLookup::Missing => MenuStep::Abort(AX_INVALID_UI_ELEMENT),
        MenuLookup::Disabled => MenuStep::Abort(AX_ILLEGAL_ARGUMENT),
        MenuLookup::Found { has_submenu } => match (is_last, has_submenu) {
            (false, true) => MenuStep::Press { descend: true },
            (false, false) => MenuStep::Abort(AX_ILLEGAL_ARGUMENT),
            (true, _) => MenuStep::Press { descend: false },
        },
    }
}

/// A trailing ellipsis is optional.
pub fn title_matches(title: &str, wanted: &str) -> bool {
    let norm = |s: &str| {
        s.trim()
            .trim_end_matches(['…', '.'])
            .trim_end()
            .to_lowercase()
    };
    norm(title) == norm(wanted)
}

pub fn anchor_of(s: &Snapshot, id: NodeId) -> Anchor {
    let identity = identity_of(s, id);
    let node = &s.nodes[id.0 as usize];
    let index_in_parent = node
        .parent
        .and_then(|p| s.nodes.get(p.0 as usize))
        .and_then(|p| p.children.iter().position(|c| *c == id))
        .unwrap_or(0) as u32;
    let duplicates = (0..s.nodes.len())
        .filter(|i| identity_of(s, NodeId(*i as u32)) == identity)
        .count() as u32;
    Anchor {
        identity,
        frame: node.frame,
        index_in_parent,
        duplicates: duplicates.max(1),
        row_text: unnamed_text(&node.role, &node.title, &node.desc, node.value.as_deref())
            .filter(|_| in_row(s, node)),
    }
}

/// Place and frame are checked only for duplicates: a unique element may have scrolled.
pub fn anchor_matches(recorded: &Anchor, live: &Anchor) -> bool {
    if recorded.identity != live.identity
        || (recorded.row_text.is_some() && recorded.row_text != live.row_text)
    {
        return false;
    }
    if recorded.duplicates <= 1 {
        return true;
    }
    if recorded.index_in_parent != live.index_in_parent {
        return false;
    }
    match (&recorded.frame, &live.frame) {
        (Some(a), Some(b)) => {
            let near = |x: f64, y: f64| (x - y).abs() <= ANCHOR_FRAME_TOLERANCE_PX;
            near(a.x, b.x) && near(a.y, b.y) && near(a.w, b.w) && near(a.h, b.h)
        }
        _ => true,
    }
}

/// Folds away what an editor rewrites while text is typed, before the echo comparison.
fn echo_fold(c: char) -> Option<char> {
    match c {
        '\u{a0}' => Some(' '),
        '\u{2018}' | '\u{2019}' => Some('\''),
        '\u{201C}' | '\u{201D}' => Some('"'),
        '\u{2013}' | '\u{2014}' => Some('-'),
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}' => None,
        c => Some(c),
    }
}

pub(crate) fn echo_folded(s: &str) -> String {
    s.nfc().filter_map(echo_fold).collect()
}

/// `after` is `before` with `typed` inserted anywhere. A text that folds to nothing never matches. Must not be
/// quadratic: values reach 50k chars.
pub fn echo_matches(before: &str, after: &str, typed: &str) -> bool {
    let before = echo_folded(before);
    let after = echo_folded(after);
    let typed = echo_folded(typed);
    let (b, a, t) = (before.as_bytes(), after.as_bytes(), typed.as_bytes());
    if t.is_empty() || a.len() != b.len() + t.len() {
        return false;
    }
    // An insertion point `p` keeps `before[..p]` as a prefix and `before[p..]` as a suffix of `after`.
    let prefix = b.iter().zip(a).take_while(|(x, y)| x == y).count();
    let suffix = b
        .iter()
        .rev()
        .zip(a.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let lo = b.len().saturating_sub(suffix);
    (lo..=prefix.min(b.len())).any(|p| &a[p..p + t.len()] == t)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pacing {
    pub echo_timeout_ms: u64,
    pub poll_ms: u64,
    /// Between chunks when the value cannot be read.
    pub blind_gap_ms: u64,
}

impl Default for Pacing {
    fn default() -> Self {
        Pacing {
            echo_timeout_ms: 400,
            poll_ms: 20,
            blind_gap_ms: 40,
        }
    }
}

pub trait TypeIo {
    /// Epoch and kill switch; consulted before every post.
    fn may_continue(&mut self) -> Result<(), RefuseReason>;
    fn post_collapse(&mut self) -> Result<(), PostErr>;
    fn post_select_all(&mut self) -> Result<(), PostErr> {
        Err(PostErr)
    }
    fn post_delete_selection(&mut self) -> Result<(), PostErr> {
        Err(PostErr)
    }
    fn post_text(&mut self, chunk: &str) -> Result<(), PostErr>;
    fn read_value(&mut self) -> Option<String>;
    fn sleep_ms(&mut self, ms: u64);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypingOutcome {
    Echoed,
    /// Value unreadable: sent without evidence.
    Blind,
    /// The remaining chunks are not sent.
    EchoMismatch {
        chunk: usize,
    },
    Aborted(RefuseReason),
    PostFailed,
    /// The selection is deleted and nothing was typed.
    DeletedOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypingReport {
    /// Text chunks posted; collapse steps do not count.
    pub sent_chunks: usize,
    pub outcome: TypingOutcome,
}

/// Echo-paced typing: a chunk is posted only after the previous one's echo was seen. An unreadable value selects
/// blind mode.
pub fn run_typing(steps: &[TypingStep], io: &mut dyn TypeIo, pacing: &Pacing) -> TypingReport {
    let mut prev = io.read_value();
    let blind = prev.is_none();
    let mut sent = 0;
    let mut deleted = false;
    // Nothing typed yet is "not done, try again" only while nothing was deleted.
    let cut_off = |sent: usize, deleted: bool, why: TypingOutcome| TypingReport {
        sent_chunks: sent,
        outcome: if deleted && sent == 0 {
            TypingOutcome::DeletedOnly
        } else {
            why
        },
    };
    for step in steps {
        // The check comes after the gap so it is as late as possible.
        if blind && sent > 0 && matches!(step, TypingStep::Chunk(_)) {
            io.sleep_ms(pacing.blind_gap_ms);
        }
        if let Err(r) = io.may_continue() {
            return cut_off(sent, deleted, TypingOutcome::Aborted(r));
        }
        let chunk = match step {
            TypingStep::Collapse => {
                if io.post_collapse().is_err() {
                    return TypingReport {
                        sent_chunks: sent,
                        outcome: TypingOutcome::PostFailed,
                    };
                }
                continue;
            }
            TypingStep::SelectAll => {
                if io.post_select_all().is_err() {
                    return TypingReport {
                        sent_chunks: sent,
                        outcome: TypingOutcome::PostFailed,
                    };
                }
                continue;
            }
            TypingStep::DeleteSelection => {
                if io.post_delete_selection().is_err() {
                    return TypingReport {
                        sent_chunks: sent,
                        outcome: TypingOutcome::PostFailed,
                    };
                }
                deleted = true;
                // The first chunk's echo must compare against the cleared value.
                let old = prev.filter(|v| !v.is_empty());
                let mut waited = 0;
                prev = io.read_value();
                // The deletion may still be on its way.
                while old.is_some() && prev == old && waited < pacing.echo_timeout_ms {
                    io.sleep_ms(pacing.poll_ms);
                    waited += pacing.poll_ms;
                    prev = io.read_value();
                }
                continue;
            }
            TypingStep::Chunk(c) => c,
        };
        if io.post_text(chunk).is_err() {
            return cut_off(sent, deleted, TypingOutcome::PostFailed);
        }
        sent += 1;
        let Some(before) = prev.as_deref() else {
            continue;
        };
        let mut waited = 0;
        loop {
            if let Some(now) = io.read_value() {
                if echo_matches(before, &now, chunk) {
                    prev = Some(now);
                    break;
                }
            }
            if waited >= pacing.echo_timeout_ms {
                return TypingReport {
                    sent_chunks: sent,
                    outcome: TypingOutcome::EchoMismatch { chunk: sent - 1 },
                };
            }
            io.sleep_ms(pacing.poll_ms);
            waited += pacing.poll_ms;
        }
    }
    let outcome = if blind || sent == 0 {
        TypingOutcome::Blind
    } else {
        TypingOutcome::Echoed
    };
    TypingReport {
        sent_chunks: sent,
        outcome,
    }
}

pub fn typing_result(r: &TypingReport) -> (Delivery, VerifyOutcome) {
    let nothing_sent = r.sent_chunks == 0;
    match r.outcome {
        TypingOutcome::Echoed => (Delivery::Sent, VerifyOutcome::Verified),
        TypingOutcome::Blind => (Delivery::Sent, VerifyOutcome::NoEvidence),
        TypingOutcome::EchoMismatch { .. } => (Delivery::SentUncertain, VerifyOutcome::NoEvidence),
        TypingOutcome::Aborted(reason) if nothing_sent => {
            (Delivery::Refused(reason), VerifyOutcome::NoEvidence)
        }
        TypingOutcome::PostFailed if nothing_sent => {
            (not_performed(AxErr::ApiDisabled), VerifyOutcome::NoEvidence)
        }
        TypingOutcome::Aborted(_) | TypingOutcome::PostFailed | TypingOutcome::DeletedOnly => {
            (Delivery::SentUncertain, VerifyOutcome::NoEvidence)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Observed {
    pub value_before: Option<String>,
    pub value_after: Option<String>,
    pub events: Vec<DeskEvent>,
}

fn event_pid(e: &DeskEvent) -> i32 {
    match e {
        DeskEvent::Focus { pid, .. }
        | DeskEvent::Value { pid, .. }
        | DeskEvent::WindowCreated { pid, .. }
        | DeskEvent::WindowClosed { pid, .. }
        | DeskEvent::MenuOpened { pid, .. }
        | DeskEvent::MenuClosed { pid, .. }
        | DeskEvent::Layout { pid, .. }
        | DeskEvent::SelectedText { pid, .. }
        | DeskEvent::AppActivated { pid, .. } => *pid,
    }
}

fn event_kind(e: &DeskEvent) -> &'static str {
    match e {
        DeskEvent::Focus { .. } => "Focus",
        DeskEvent::Value { .. } => "Value",
        DeskEvent::WindowCreated { .. } => "WindowCreated",
        DeskEvent::WindowClosed { .. } => "WindowClosed",
        DeskEvent::MenuOpened { .. } => "MenuOpened",
        DeskEvent::MenuClosed { .. } => "MenuClosed",
        DeskEvent::Layout { .. } => "Layout",
        DeskEvent::SelectedText { .. } => "SelectedText",
        DeskEvent::AppActivated { .. } => "AppActivated",
    }
}

fn nfc_eq(a: &str, b: &str) -> bool {
    a.nfc().eq(b.nfc())
}

pub fn verify_effect(action: &Action, o: &Observed, pid: i32) -> VerifyOutcome {
    let on_pid =
        |f: &dyn Fn(&DeskEvent) -> bool| o.events.iter().any(|e| event_pid(e) == pid && f(e));
    let ok = match action {
        Action::SetValue(t) | Action::ReplaceText(t) => {
            o.value_after.as_deref().is_some_and(|v| nfc_eq(v, t))
        }
        Action::TypeText(t) => match (&o.value_before, &o.value_after) {
            (Some(b), Some(a)) => echo_matches(b, a, t),
            _ => false,
        },
        // They read back what they did.
        Action::TypeOver { .. } | Action::SelectText(_) => false,
        Action::ShowMenu => on_pid(&|e| matches!(e, DeskEvent::MenuOpened { .. })),
        Action::Raise => {
            on_pid(&|e| matches!(e, DeskEvent::Focus { .. } | DeskEvent::AppActivated { .. }))
        }
        // `screencapture` reports success only after the file exists.
        Action::Screenshot { .. } => true,
        // Nothing was pressed: there is nothing to wait for.
        Action::Hover { .. } | Action::Release(_) => true,
        Action::OpenApp(_) | Action::OpenUrl(_) => o
            .events
            .iter()
            .any(|e| matches!(e, DeskEvent::AppActivated { .. })),
        Action::Spotlight(_) => spotlight_evidence(&o.events),
        // Another process's activation or a new window counts too (cmd+space, cmd+tab). The app's own activation
        // does not: `activate_if_behind` emits it.
        Action::Key(_) => {
            on_pid(&|e| !matches!(e, DeskEvent::AppActivated { .. }))
                || o.events.iter().any(|e| {
                    matches!(e, DeskEvent::WindowCreated { .. })
                        || (matches!(e, DeskEvent::AppActivated { .. }) && event_pid(e) != pid)
                })
        }
        Action::Press
        | Action::Scroll { .. }
        | Action::ScrollBy { .. }
        | Action::MenuPath(_)
        | Action::ClickAt { .. }
        | Action::DragAt { .. } => on_pid(&|e| !matches!(e, DeskEvent::AppActivated { .. })),
    };
    if ok {
        VerifyOutcome::Verified
    } else {
        VerifyOutcome::NoEvidence
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveTarget {
    pub facts: TargetFacts,
    pub anchor: Anchor,
}

/// Who receives typed keys once the app's focus stands for the planner's target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyReceiver {
    Target,
    /// The focus matched by containment, in either direction.
    Focused,
}

/// macOS UI that another process draws over the app. Password and permission dialogs are left out on purpose:
/// only the user answers those.
pub const SYSTEM_UI_BUNDLES: [&str; 7] = [
    "com.apple.dock",
    "com.apple.controlcenter",
    "com.apple.systemuiserver",
    "com.apple.notificationcenterui",
    "com.apple.Spotlight",
    "com.apple.WindowManager",
    "com.apple.appkit.xpc.openAndSavePanelService",
];

/// A subrole that cannot be read is `false`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyboardIn {
    pub search_field: bool,
    /// Its window is a system dialog.
    pub system_dialog: bool,
}

/// From macOS 27 `com.apple.campo` (Siri AI) draws the panel, and its other windows are chats where a query would
/// be sent: the focus must be in the panel's own search field.
pub fn is_spotlight_panel(bundle: &str, layer: i64, keyboard: KeyboardIn) -> bool {
    match bundle {
        "com.apple.Spotlight" => true,
        "com.apple.campo" => layer > 0 && keyboard.search_field && keyboard.system_dialog,
        _ => false,
    }
}

/// The element of a `SYSTEM_UI_BUNDLES` process at a point.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemUi {
    /// A password field, or a role that could not be read.
    pub secure: bool,
    /// Titles and descriptions of it and its ancestors: what a press would do.
    pub labels: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeLook {
    Same,
    /// Digest: two equal ones in a row are a change that is over.
    Changed(u64),
    /// No answer in time.
    Unknown,
}

/// Place in UTF-16 units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextSelection {
    pub at: usize,
    pub len: usize,
    pub text: String,
}

/// AX codes are raw `AXError` values (0 = success). `NodeId`s refer to the snapshot the action was resolved
/// against.
pub trait ActOs {
    fn own_pid(&self) -> i32;
    /// The pid this handle was snapshotted for.
    fn bound_pid(&self) -> i32;
    /// `Err`: the focus could not be determined.
    fn focus_is(&self, n: NodeId) -> Result<bool, ReadErr>;
    /// Epoch and kill switch, atomically re-read on every call.
    fn may_continue(&self) -> Result<(), RefuseReason>;
    /// `None`: nothing can be held.
    fn holds(&self) -> Option<(&Holds, Gate)> {
        None
    }
    fn read_target(&self, n: NodeId) -> Result<LiveTarget, ReadErr>;
    fn secure_focus(&self, pid: i32) -> bool;
    fn window_frame(&self, pid: i32) -> Option<Rect>;
    fn element_pid_at(&self, x: f64, y: f64) -> Option<i32>;
    /// `None`: another app's, or cannot be told.
    fn system_ui_at(&self, _x: f64, _y: f64) -> Option<SystemUi> {
        None
    }
    fn ax_press(&self, n: NodeId) -> i32;
    fn ax_show_menu(&self, n: NodeId) -> i32;
    /// `None`: the app's menu bar.
    fn menu_open(&self, _n: Option<NodeId>) -> bool {
        false
    }
    fn ax_cancel_menu(&self, _n: Option<NodeId>) -> i32 {
        AX_INVALID_UI_ELEMENT
    }
    fn ax_raise(&self, pid: i32, n: Option<NodeId>) -> i32;
    fn ax_set_value(&self, n: NodeId, text: &str) -> i32;
    fn ax_focus(&self, n: NodeId) -> i32;
    fn ax_menu_path(&self, pid: i32, items: &[String]) -> i32;
    fn read_value(&self, n: NodeId) -> Option<String>;
    /// The `part_*` and `field_*` calls are about the field asked for last.
    fn field_parts(&self, _n: NodeId) -> Vec<FieldPart> {
        Vec::new()
    }
    fn part_focus(&self, _part: usize) -> i32 {
        -25205
    }
    fn part_focused(&self, _part: usize) -> bool {
        false
    }
    fn part_set(&self, _part: usize, _value: &str) -> i32 {
        -25205
    }
    /// Words first; a number that stands for "empty" may be among them.
    fn part_reads(&self, _part: usize) -> Vec<String> {
        Vec::new()
    }
    /// What has the keyboard is the field as a whole.
    fn field_focused(&self) -> bool {
        false
    }
    fn field_reads(&self) -> Vec<String> {
        Vec::new()
    }
    /// Of the Mac's region.
    fn date_order(&self) -> [Unit; 3] {
        [Unit::Month, Unit::Day, Unit::Year]
    }
    fn tell_shown(&self, _shows: &str) {}
    fn post(&self, pid: i32, ev: &SyntheticEvent) -> Result<(), PostErr>;
    fn open_app(&self, argv: &[String]) -> Result<(), i32>;
    fn drain_events(&self) -> Vec<DeskEvent>;
    fn sleep_ms(&self, ms: u64);
    /// Since the bound snapshot; `None`: cannot be told. The only evidence of a coordinate click.
    fn ax_changed(&self) -> Option<bool> {
        None
    }
    fn ax_look(&self, _within_ms: u64) -> TreeLook {
        match self.ax_changed() {
            Some(true) => TreeLook::Changed(0),
            Some(false) => TreeLook::Same,
            None => TreeLook::Unknown,
        }
    }
    /// Asked after a look at the tree ran out of time: a stuck app's cut-off tree is no evidence.
    fn answers(&self) -> bool {
        true
    }
    fn tree_read_ms(&self) -> u64 {
        0
    }
    /// Call before the wheel turns.
    fn watch_scroll(&self, _x: f64, _y: f64) {}
    /// Signs of right and down since `watch_scroll`, 0 for not at all.
    fn scrolled(&self) -> Vec<(i32, i32)> {
        Vec::new()
    }
    /// `None`: unreadable. Asked only after the focus, when the snapshot-time read said `None`.
    fn has_selection(&self, _n: NodeId) -> Option<bool> {
        None
    }
    /// UTF-16 units.
    fn select_range(&self, _n: NodeId, _at: usize, _len: usize) -> i32 {
        AX_INVALID_UI_ELEMENT
    }
    /// Start and length in UTF-16 units.
    fn selected_range(&self, _n: NodeId) -> Option<(usize, usize)> {
        None
    }
    /// `len` 0: nothing; `None`: unreadable.
    fn focused_selection(&self) -> Option<TextSelection> {
        None
    }
    fn frontmost_pid(&self) -> Option<i32> {
        None
    }
    /// Monotonic ms: a slow AX read costs time the summed sleeps do not see.
    fn now_ms(&self) -> u64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis() as u64
    }
    /// Asked after the focus is confirmed.
    fn key_receiver(&self, _n: NodeId) -> KeyReceiver {
        KeyReceiver::Target
    }
    fn focused_has_selection(&self) -> Option<bool> {
        None
    }
    fn read_focused_value(&self) -> Option<String> {
        None
    }
    /// A button inside an editable would get a typed space as a press. Default false: fail closed.
    fn focused_takes_text(&self) -> bool {
        false
    }
    /// `None`: cannot be told; the click fallback then relies on the pid-level guard alone.
    fn hit_within(&self, _x: f64, _y: f64, _n: NodeId) -> Option<bool> {
        None
    }
    /// An open or save panel runs in its own process: an event posted to the app's pid never reaches it.
    fn in_file_panel(&self, _pid: i32) -> bool {
        false
    }
    /// 0 = asked. Best effort.
    fn activate(&self, _pid: i32) -> i32 {
        0
    }
    /// Default false: nothing is typed.
    fn spotlight_up(&self) -> bool {
        false
    }
    /// Through the HID tap: reaches whatever has the keyboard. Only `Key` and `Unicode` events.
    fn post_hid(&self, _ev: &SyntheticEvent) -> Result<(), PostErr> {
        Err(PostErr)
    }
    /// The pointer stays where the act moved it (a hover on a menu).
    fn keep_pointer(&self) {}
}

/// Atlas's HUD or another app may hold the keyboard. Activation takes time, so callers ask `may_continue` again
/// before the next act.
fn activate_if_behind(os: &dyn ActOs, pid: i32) -> Result<(), RefuseReason> {
    os.may_continue()?;
    if os.frontmost_pid() != Some(pid) {
        let code = os.activate(pid);
        crate::atlas::logfile::line(&format!("[atlas-act] pid {pid} activate code {code}"));
    }
    Ok(())
}

pub const FOCUS_PARENT_STEPS: usize = 25;

/// The element tree the focus match walks.
pub trait FocusTree {
    type El;
    fn same(&self, a: &Self::El, b: &Self::El) -> bool;
    fn parent(&self, el: &Self::El) -> Option<Self::El>;
    fn role(&self, el: &Self::El) -> String;
    fn is_editable(&self, el: &Self::El) -> bool;
}

/// The step limit also ends a cyclic chain.
fn is_below<T: FocusTree>(tree: &T, el: &T::El, ancestor: &T::El) -> bool {
    let Some(mut cur) = tree.parent(el) else {
        return false;
    };
    for _ in 0..FOCUS_PARENT_STEPS {
        if tree.same(&cur, ancestor) {
            return true;
        }
        match tree.parent(&cur) {
            Some(p) => cur = p,
            None => return false,
        }
    }
    false
}

/// Chromium reports the focus inside a text box, or on the box when a child was named. Containment counts only
/// around an editable: Enter on a link would follow it, and keys to a web area or window trigger page shortcuts.
pub fn focus_matches<T: FocusTree>(tree: &T, focused: &T::El, target: &T::El) -> bool {
    if tree.same(focused, target) {
        return true;
    }
    let page_level = |el: &T::El| matches!(tree.role(el).as_str(), "AXWebArea" | "AXWindow");
    (tree.is_editable(target) && !page_level(target) && is_below(tree, focused, target))
        || (tree.is_editable(focused) && !page_level(focused) && is_below(tree, target, focused))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Actuation {
    pub delivery: Delivery,
    pub verify: VerifyOutcome,
}

/// No evidence to look for.
fn unsent(delivery: Delivery) -> Actuation {
    Actuation {
        delivery,
        verify: VerifyOutcome::NoEvidence,
    }
}

struct OsTypeIo<'a> {
    os: &'a dyn ActOs,
    pid: i32,
    node: NodeId,
    /// Whose value is the echo to read.
    receiver: KeyReceiver,
    /// Some event was posted, then a later one was refused.
    partial: bool,
    /// `in_file_panel` takes time, so it is read before `may_continue`, never after.
    panel: bool,
}

impl OsTypeIo<'_> {
    fn post_all(&mut self, events: Vec<RawEvent>) -> Result<(), PostErr> {
        for (i, kind) in events.into_iter().enumerate() {
            if let Err(e) = post_typed(self.os, self.pid, self.panel, &SyntheticEvent::new(kind)) {
                self.partial |= i > 0;
                return Err(e);
            }
        }
        Ok(())
    }

    /// Cmd+Down: End only scrolls on macOS, and Cmd+Right ends only the current line.
    fn post_caret_to_end(&mut self) -> Result<(), PostErr> {
        let (code, flags) = (
            KEY_DOWN,
            key_flags(&KeyCombo {
                cmd: true,
                ..KeyCombo::default()
            }),
        );
        self.post_all(vec![
            RawEvent::Key {
                code,
                down: true,
                flags,
            },
            RawEvent::Key {
                code,
                down: false,
                flags,
            },
        ])
    }

    /// Typed text goes to whatever has the focus. The secure check comes first: a password field outranks every
    /// other reason.
    fn check_focus(&self) -> Result<(), RefuseReason> {
        if self.os.secure_focus(self.pid) {
            return Err(RefuseReason::SecureField);
        }
        match self.os.focus_is(self.node) {
            Ok(true) => Ok(()),
            Ok(false) | Err(_) => Err(RefuseReason::StaleRef),
        }
    }
}

impl TypeIo for OsTypeIo<'_> {
    fn may_continue(&mut self) -> Result<(), RefuseReason> {
        self.panel = self.os.in_file_panel(self.pid);
        self.os.may_continue()?;
        self.check_focus()
    }

    fn post_collapse(&mut self) -> Result<(), PostErr> {
        self.post_all(vec![
            RawEvent::Key {
                code: KEY_RIGHT,
                down: true,
                flags: 0,
            },
            RawEvent::Key {
                code: KEY_RIGHT,
                down: false,
                flags: 0,
            },
        ])
    }

    fn post_select_all(&mut self) -> Result<(), PostErr> {
        let flags = key_flags(&KeyCombo {
            cmd: true,
            ..KeyCombo::default()
        });
        self.post_all(vec![
            RawEvent::Key {
                code: KEY_A,
                down: true,
                flags,
            },
            RawEvent::Key {
                code: KEY_A,
                down: false,
                flags,
            },
        ])
    }

    fn post_delete_selection(&mut self) -> Result<(), PostErr> {
        self.post_all(vec![
            RawEvent::Key {
                code: KEY_DELETE,
                down: true,
                flags: 0,
            },
            RawEvent::Key {
                code: KEY_DELETE,
                down: false,
                flags: 0,
            },
        ])
    }

    fn post_text(&mut self, chunk: &str) -> Result<(), PostErr> {
        // The focus is re-checked before every piece; `may_continue` covered the first.
        for (i, piece) in split_utf16(chunk, MAX_UNICODE_UNITS)
            .into_iter()
            .enumerate()
        {
            if i > 0 && (self.os.may_continue().is_err() || self.check_focus().is_err()) {
                self.partial = true;
                return Err(PostErr);
            }
            self.post_all(vec![
                RawEvent::Unicode {
                    text: piece.clone(),
                    down: true,
                },
                RawEvent::Unicode {
                    text: piece,
                    down: false,
                },
            ])
            .inspect_err(|_| self.partial |= i > 0)?;
        }
        Ok(())
    }

    fn read_value(&mut self) -> Option<String> {
        match self.receiver {
            KeyReceiver::Target => self.os.read_value(self.node),
            KeyReceiver::Focused => self.os.read_focused_value(),
        }
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.os.sleep_ms(ms);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TreeEnd {
    /// It changed and came to rest.
    AtRest,
    /// The last look got no answer in time.
    Late,
    Open,
}

/// A key, a scroll and a menu path show their effect later than a click or press.
fn verify_wait_ms(action: &Action) -> u64 {
    match action {
        Action::Key(_) | Action::Scroll { .. } | Action::ScrollBy { .. } | Action::MenuPath(_) => {
            SLOW_VERIFY_WAIT_MS
        }
        _ => VERIFY_WAIT_MS,
    }
}

/// Longer with the real pointer (hover-only changes are none) and for a scroll, whose page rests between two
/// steps. `None`: not looked at before the limit.
fn tree_rest_ms(action: &Action, by_pointer: bool) -> Option<u64> {
    match action {
        Action::Press | Action::ShowMenu | Action::ClickAt { .. } | Action::DragAt { .. } => {
            Some(if by_pointer {
                POINTER_REST_MS
            } else {
                VERIFY_POLL_MS
            })
        }
        Action::Scroll { .. } | Action::ScrollBy { .. } => Some(SCROLL_REST_MS),
        _ => None,
    }
}

/// For the log.
fn evidence(action: &Action, o: &Observed, pid: i32) -> String {
    let proves = |events: Vec<DeskEvent>| {
        let o = Observed {
            events,
            ..o.clone()
        };
        verify_effect(action, &o, pid) == VerifyOutcome::Verified
    };
    if proves(Vec::new()) {
        let by = o.value_after.as_ref().map_or("none", |_| "read_back");
        return by.to_string();
    }
    let mut kinds: Vec<&str> = Vec::new();
    for e in &o.events {
        if !kinds.contains(&event_kind(e)) && proves(vec![e.clone()]) {
            kinds.push(event_kind(e));
        }
    }
    kinds.join("+")
}

/// Codes only. A press also logs how it went: the pointer's own passing makes events.
pub fn log_verified(a: &ResolvedAction, by_pointer: bool, by: &str) {
    let how = match a.action {
        Action::Press if by_pointer => " by pointer",
        Action::Press => " by accessibility",
        _ => "",
    };
    crate::atlas::logfile::line(&format!(
        "[atlas-act] pid {} {}{how} verified by {by}",
        a.pid,
        a.action.kind()
    ));
}

/// A look at the tree that would not fit into `limit` is not begun.
fn observe(
    os: &dyn ActOs,
    a: &ResolvedAction,
    limit: u64,
    by_pointer: bool,
) -> (VerifyOutcome, TreeEnd) {
    let mut o = Observed::default();
    let mut waited = 0;
    let rest = tree_rest_ms(&a.action, by_pointer);
    let mut look = os.tree_read_ms();
    let mut changed: Option<(u64, u64)> = None;
    let mut end = TreeEnd::Open;
    loop {
        o.events.extend(os.drain_events());
        if let (Action::SetValue(_), Some(n)) = (&a.action, a.target) {
            o.value_after = os.read_value(n);
        }
        let v = verify_effect(&a.action, &o, a.pid);
        if v == VerifyOutcome::Verified {
            log_verified(a, by_pointer, &evidence(&a.action, &o, a.pid));
        }
        if v == VerifyOutcome::Verified || end == TreeEnd::AtRest || waited >= limit {
            return (v, end);
        }
        os.sleep_ms(VERIFY_POLL_MS);
        waited += VERIFY_POLL_MS;
        if let Some(rest) = rest.filter(|_| waited + look <= limit) {
            let began = os.now_ms();
            let tree = os.ax_look(limit - waited);
            look = os.now_ms().saturating_sub(began);
            end = if tree == TreeLook::Unknown {
                TreeEnd::Late
            } else {
                TreeEnd::Open
            };
            changed = match (tree, changed) {
                (TreeLook::Changed(now), Some((before, since))) if now == before => {
                    if waited - since >= rest {
                        end = TreeEnd::AtRest;
                    }
                    changed
                }
                (TreeLook::Changed(now), _) => Some((now, waited)),
                (TreeLook::Same | TreeLook::Unknown, _) => None,
            };
            waited += look;
        }
    }
}

fn finish(
    os: &dyn ActOs,
    a: &ResolvedAction,
    delivery: Delivery,
    quiet: &KeyQuiet,
    tree_is_evidence: bool,
    by_pointer: bool,
) -> Actuation {
    match delivery {
        Delivery::Sent | Delivery::SentUncertain => {
            let is_key = matches!(a.action, Action::Key(_));
            let limit = if is_key && quiet.is_quiet(a.pid, os.now_ms()) {
                KEY_QUIET_WAIT_MS
            } else {
                verify_wait_ms(&a.action)
            };
            let (mut verify, end) = observe(os, a, limit, by_pointer);
            if is_key {
                match verify {
                    VerifyOutcome::Verified => quiet.forget(a.pid),
                    VerifyOutcome::NoEvidence => quiet.remember(a.pid, os.now_ms()),
                }
            }
            // Many apps (web views, a terminal, Calculator) give no event: any change of the tree counts, else every
            // `done` is refused as unverified, costing a ~3.5 s replan.
            if verify == VerifyOutcome::NoEvidence
                && tree_is_evidence
                && matches!(
                    a.action,
                    Action::ClickAt { .. }
                        | Action::DragAt { .. }
                        | Action::Press
                        | Action::ShowMenu
                        | Action::Key(_)
                        | Action::MenuPath(_)
                )
                && match end {
                    TreeEnd::AtRest => true,
                    // Stuck: the long look would end cut off, and that reads as a change.
                    TreeEnd::Late if !os.answers() => false,
                    TreeEnd::Late | TreeEnd::Open => os.ax_changed() == Some(true),
                }
            {
                verify = VerifyOutcome::Verified;
                log_verified(a, by_pointer, "tree");
            }
            if verify == VerifyOutcome::NoEvidence && went_as_asked(&a.action, || os.scrolled()) {
                verify = VerifyOutcome::Verified;
                log_verified(a, by_pointer, "position");
            }
            Actuation { delivery, verify }
        }
        Delivery::Refused(_) | Delivery::NotPerformed(_) => unsent(delivery),
    }
}

fn went_as_asked(action: &Action, scrolled: impl FnOnce() -> Vec<(i32, i32)>) -> bool {
    let (dx, dy) = match action {
        Action::Scroll { dy } => (0, *dy),
        Action::ScrollBy { dx, dy, .. } => (*dx, *dy),
        _ => return false,
    };
    let (dx, dy) = (dx.signum(), dy.signum());
    (scrolled().into_iter()).any(|(x, y)| (dx != 0 && x == dx) || (dy != 0 && y == dy))
}

const MOVED_PX: f64 = 1.0;
const MOVED_BAR: f64 = 0.0001;

/// Content that went up shows what is below.
pub fn way_of_content(before: (f64, f64), now: (f64, f64)) -> (i32, i32) {
    (
        way(now.0, before.0, MOVED_PX),
        way(now.1, before.1, MOVED_PX),
    )
}

/// Bar positions from 0 to 1.
pub fn way_of_bar(before: f64, now: f64) -> i32 {
    way(before, now, MOVED_BAR)
}

fn way(from: f64, to: f64, least: f64) -> i32 {
    match to - from {
        d if d >= least => 1,
        d if d <= -least => -1,
        _ => 0,
    }
}

fn guard(os: &dyn ActOs, pid: i32, cover: Cover) -> Result<(), RefuseReason> {
    raw_guard(&RawGuard {
        target_pid: pid,
        secure_focus: os.secure_focus(pid),
        cover,
    })
}

const MENU_CLOSE_MS: u64 = 100;

/// Escape goes out only while the menu is seen to be open (else it would close a dialog or clear a calculator),
/// and never into another app.
pub fn close_menu(os: &dyn ActOs, n: Option<NodeId>) {
    let pid = os.bound_pid();
    if pid == os.own_pid() || !os.menu_open(n) || os.may_continue().is_err() {
        return;
    }
    os.ax_cancel_menu(n);
    os.sleep_ms(MENU_CLOSE_MS);
    let key = os.menu_open(n) && keyboard_reaches(os, pid) && os.may_continue().is_ok();
    if key {
        let escape = KeyCombo {
            key: "escape".into(),
            ..KeyCombo::default()
        };
        post_key(os, pid, false, &escape);
        os.sleep_ms(MENU_CLOSE_MS);
    }
    crate::atlas::logfile::line(&format!(
        "[atlas-act] pid {pid} closed the menu it left open: escape={key} open={}",
        os.menu_open(n)
    ));
}

const MENU_CHOICE_MS: u64 = 300;

const FILE_PANEL_SETTLE_MS: u64 = 600;

/// Spotlight takes the keys without being in front.
fn keyboard_reaches(os: &dyn ActOs, pid: i32) -> bool {
    let reaches = os.frontmost_pid() == Some(pid) && !os.spotlight_up();
    if !reaches {
        crate::atlas::logfile::line(&format!(
            "[atlas-act] pid {pid} panel key refused: the keyboard is elsewhere"
        ));
    }
    reaches
}

/// `panel`: an open or save panel has the focus.
fn post_typed(os: &dyn ActOs, pid: i32, panel: bool, ev: &SyntheticEvent) -> Result<(), PostErr> {
    if !panel {
        return os.post(pid, ev);
    }
    if !keyboard_reaches(os, pid) {
        return Err(PostErr);
    }
    os.post_hid(ev)
}

/// `panel`: what `in_file_panel` said before the caller's last check.
fn post_key(os: &dyn ActOs, pid: i32, panel: bool, k: &KeyCombo) -> Delivery {
    if panel {
        if !keyboard_reaches(os, pid) {
            return not_performed(AxErr::ApiDisabled);
        }
        let sent = post_global_key(os, k);
        if k.cmd {
            // cmd+shift+g opens a box with a field of its own: text must not go out before it is there.
            os.sleep_ms(FILE_PANEL_SETTLE_MS);
        }
        return sent;
    }
    let Some(code) = key_code(&k.key) else {
        return not_performed(AxErr::IllegalArgument);
    };
    let flags = key_event_flags(k);
    for (i, down) in [true, false].into_iter().enumerate() {
        if os
            .post(
                pid,
                &SyntheticEvent::new(RawEvent::Key { code, down, flags }),
            )
            .is_err()
        {
            return if i == 0 {
                not_performed(AxErr::ApiDisabled)
            } else {
                Delivery::SentUncertain
            };
        }
    }
    Delivery::Sent
}

/// The target is not activated before these: it would bounce the switch back.
fn is_app_switcher(k: &KeyCombo) -> bool {
    k.cmd && !k.opt && !k.ctrl && k.key.eq_ignore_ascii_case("tab")
}

/// In posting order: cmd, shift, opt, ctrl.
const MODIFIER_KEYS: [(u16, u64); 4] = [
    (55, FLAG_COMMAND),
    (56, FLAG_SHIFT),
    (58, FLAG_OPTION),
    (59, FLAG_CONTROL),
];

/// As a real keyboard would: Cmd+Tab commits on the Cmd release. A refusal still releases every modifier that
/// went down.
fn post_global_key(os: &dyn ActOs, k: &KeyCombo) -> Delivery {
    let Some(code) = key_code(&k.key) else {
        return not_performed(AxErr::IllegalArgument);
    };
    let wanted = [k.cmd, k.shift, k.opt, k.ctrl];
    let post = |code: u16, down: bool, flags: u64| {
        os.post_hid(&SyntheticEvent::new(RawEvent::Key { code, down, flags }))
            .is_ok()
    };
    let mut sent_any = false;
    let mut failed = false;
    let mut held: Vec<(u16, u64)> = Vec::new();
    let mut flags = 0;
    for (&(m_code, bit), _) in MODIFIER_KEYS.iter().zip(wanted).filter(|(_, w)| *w) {
        if !post(m_code, true, flags | bit) {
            failed = true;
            break;
        }
        flags |= bit;
        sent_any = true;
        held.push((m_code, bit));
    }
    if !failed {
        let key_flags = key_event_flags(k);
        for down in [true, false] {
            if !post(code, down, key_flags) {
                failed = true;
                break;
            }
            sent_any = true;
        }
    }
    for (m_code, bit) in held.into_iter().rev() {
        flags &= !bit;
        if !post(m_code, false, flags) {
            failed = true;
        }
    }
    match (failed, sent_any) {
        (false, _) => Delivery::Sent,
        (true, false) => not_performed(AxErr::ApiDisabled),
        (true, true) => Delivery::SentUncertain,
    }
}

/// Pages to wheel lines; the sign flips. `dy` is clamped first: `i32::MIN` has no negation.
fn wheel_lines(dy: i32) -> i32 {
    let pages = dy.clamp(-MAX_WHEEL_LINES, MAX_WHEEL_LINES);
    (-pages * LINES_PER_PAGE).clamp(-MAX_WHEEL_LINES, MAX_WHEEL_LINES)
}

fn scroll_point(
    os: &dyn ActOs,
    a: &ResolvedAction,
    target: Option<&TargetFacts>,
    at: Option<(f64, f64)>,
) -> Result<(f64, f64), RefuseReason> {
    // An aimed scroll with no usable frame is refused instead of landing in the window center.
    let point = if at.is_some() {
        at
    } else if a.target.is_some() {
        target.and_then(|t| t.frame.as_ref()).and_then(frame_center)
    } else {
        os.window_frame(a.pid).as_ref().and_then(frame_center)
    };
    let Some(p) = point else {
        guard(os, a.pid, Cover::Unknown)?;
        return Err(RefuseReason::Covered);
    };
    point_guard(os, a.pid, p)?;
    Ok(p)
}

fn scroll(os: &dyn ActOs, a: &ResolvedAction, target: Option<&TargetFacts>, dy: i32) -> Delivery {
    let (x, y) = match scroll_point(os, a, target, None) {
        Ok(p) => p,
        Err(r) => return Delivery::Refused(r),
    };
    let lines = wheel_lines(dy);
    hid_scroll(os, a.pid, (x, y), RawEvent::HidScroll { x, y, dy: lines })
}

/// Through the HID tap: Chrome ignores a pid-posted wheel event. The pointer is put back whatever happens.
fn hid_scroll(os: &dyn ActOs, pid: i32, at: (f64, f64), wheel: RawEvent) -> Delivery {
    let ptr = Ptr { os, pid, flags: 0 };
    if ptr.send(MouseKind::Move, at, MouseButton::Left, 0).is_err() {
        // The move may have taken effect before the OS reported the failure.
        ptr.restore();
        return not_performed(AxErr::ApiDisabled);
    }
    os.sleep_ms(SETTLE_MS);
    os.watch_scroll(at.0, at.1);
    let delivery = match os.may_continue() {
        Err(r) => Delivery::Refused(r),
        Ok(()) => match os.post(pid, &SyntheticEvent::new(wheel)) {
            Ok(()) => Delivery::Sent,
            Err(PostErr) => not_performed(AxErr::ApiDisabled),
        },
    };
    ptr.restore();
    delivery
}

/// Well inside the system's double-click interval.
const MULTI_CLICK_GAP_MS: u64 = 60;
/// Between the pointer move and the button down, and between press and release.
const SETTLE_MS: u64 = 15;

/// One step per 60 Hz refresh: closer together, AppKit and web pages merge the movements and they are lost.
pub const DRAG_STEP_MS: u64 = 17;
/// Points, about a file icon's width, so the drop target sees the pointer come in.
pub const DRAG_STRIDE: f64 = 50.0;
/// Enough to pass the click-or-drag distance and still arrive.
pub const DRAG_STEPS_MIN: u32 = 4;
/// 0.4 s: beyond 1,200 points the steps grow, not the time the person cannot use the mouse.
pub const DRAG_STEPS_MAX: u32 = 24;
/// Finder and web pages start a drag only after a held press, and take a drop only where the pointer rested.
const DRAG_PICK_MS: u64 = 60;
const DRAG_DROP_MS: u64 = 80;

/// The last point is exactly `to`.
pub fn drag_path(from: (f64, f64), to: (f64, f64)) -> Vec<(f64, f64)> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let wanted = (dx.hypot(dy) / DRAG_STRIDE).ceil() as u32;
    let steps = wanted.clamp(DRAG_STEPS_MIN, DRAG_STEPS_MAX);
    let point = |i: u32| {
        let part = f64::from(i) / f64::from(steps);
        (from.0 + dx * part, from.1 + dy * part)
    };
    (1..steps).map(point).chain([to]).collect()
}

/// Through the HID tap: Chrome, TextEdit and Calculator ignore mouse events posted to their pid.
struct Ptr<'a> {
    os: &'a dyn ActOs,
    pid: i32,
    /// Modifiers of the button events.
    flags: u64,
}

impl Ptr<'_> {
    fn send(
        &self,
        kind: MouseKind,
        (x, y): (f64, f64),
        button: MouseButton,
        click_state: i64,
    ) -> Result<(), PostErr> {
        self.os
            .post(self.pid, &self.event(kind, (x, y), button, click_state))
    }

    fn event(
        &self,
        kind: MouseKind,
        (x, y): (f64, f64),
        button: MouseButton,
        click_state: i64,
    ) -> SyntheticEvent {
        SyntheticEvent::new(RawEvent::Mouse {
            kind,
            x,
            y,
            button,
            click_state,
            flags: match kind {
                MouseKind::Down | MouseKind::Up => self.flags,
                MouseKind::Move | MouseKind::Drag | MouseKind::Restore => 0,
            },
        })
    }

    /// Best effort.
    fn restore(&self) {
        let _ = self.send(MouseKind::Restore, (0.0, 0.0), MouseButton::Left, 0);
    }
}

/// A refused later event may have landed.
fn first_or_uncertain(posted_any: bool) -> Delivery {
    if posted_any {
        Delivery::SentUncertain
    } else {
        not_performed(AxErr::ApiDisabled)
    }
}

/// System UI over the point counts as the app's, unless its label would have to be confirmed: the screen the action
/// was judged on did not show it, so nobody was asked.
fn point_guard(os: &dyn ActOs, pid: i32, (x, y): (f64, f64)) -> Result<(), RefuseReason> {
    let owner = os.element_pid_at(x, y);
    if owner != Some(pid) {
        if let Some(ui) = os.system_ui_at(x, y) {
            if ui.secure {
                return Err(RefuseReason::SecureField);
            }
            if ui.labels.iter().any(|l| is_risky_label(l)) {
                return Err(RefuseReason::Blocked);
            }
            return guard(os, pid, Cover::At(pid));
        }
    }
    owner_guard(os, pid, owner)
}

/// Without the exception for system UI.
fn app_point_guard(os: &dyn ActOs, pid: i32, (x, y): (f64, f64)) -> Result<(), RefuseReason> {
    owner_guard(os, pid, os.element_pid_at(x, y))
}

fn owner_guard(os: &dyn ActOs, pid: i32, owner: Option<i32>) -> Result<(), RefuseReason> {
    if owner != Some(pid) {
        // A pid only: which process was in the way.
        crate::atlas::logfile::line(&format!(
            "[atlas-act] pid {pid} point belongs to pid {owner:?}"
        ));
    }
    guard(os, pid, owner.map_or(Cover::Unknown, Cover::At))
}

const HIT_RETRY_MS: [u64; 2] = [60, 120];

/// Chromium answers the first hit test after a change from its last one, so a "no" is asked again. Only a clear
/// "yes" takes it back.
fn covered_by_other(os: &dyn ActOs, (x, y): (f64, f64), n: NodeId) -> bool {
    if os.hit_within(x, y, n) != Some(false) {
        return false;
    }
    !HIT_RETRY_MS.into_iter().any(|wait| {
        os.sleep_ms(wait);
        os.hit_within(x, y, n) == Some(true)
    })
}

/// The move first, so hover state is right.
fn click_at(
    os: &dyn ActOs,
    a: &ResolvedAction,
    at: (f64, f64),
    button: MouseButton,
    count: u8,
    aimed_at: Option<NodeId>,
) -> Delivery {
    if let Err(r) = point_guard(os, a.pid, at) {
        return Delivery::Refused(r);
    }
    if let Some(n) = aimed_at {
        if covered_by_other(os, at, n) {
            crate::atlas::logfile::line(&format!(
                "[atlas-act] pid {} press click refused, another element at the point",
                a.pid
            ));
            return Delivery::Refused(RefuseReason::Covered);
        }
    }
    let ptr = Ptr {
        os,
        pid: a.pid,
        flags: match &a.action {
            Action::ClickAt { mods, .. } => key_flags(&KeyCombo {
                cmd: mods.cmd,
                shift: mods.shift,
                opt: mods.opt,
                ctrl: mods.ctrl,
                ..KeyCombo::default()
            }),
            _ => 0,
        },
    };
    if let Action::ClickAt { mods, .. } = &a.action {
        if mods.hold != Hold::Tap {
            return hold_mouse(&ptr, at, mods.hold);
        }
    }
    let d = click_events(&ptr, at, button, count);
    ptr.restore();
    d
}

fn click_events(ptr: &Ptr, at: (f64, f64), button: MouseButton, count: u8) -> Delivery {
    let os = ptr.os;
    let send = |kind, state| ptr.send(kind, at, button, state);
    if send(MouseKind::Move, 0).is_err() {
        return first_or_uncertain(false);
    }
    for n in 1..=i64::from(count) {
        os.sleep_ms(if n == 1 {
            SETTLE_MS
        } else {
            MULTI_CLICK_GAP_MS
        });
        // The kill switch before every press; an up always follows its down (no stuck button).
        if let Err(r) = os.may_continue() {
            return if n == 1 {
                Delivery::Refused(r)
            } else {
                Delivery::SentUncertain
            };
        }
        if send(MouseKind::Down, n).is_err() {
            return first_or_uncertain(n > 1);
        }
        os.sleep_ms(SETTLE_MS);
        if send(MouseKind::Up, n).is_err() {
            return Delivery::SentUncertain;
        }
    }
    Delivery::Sent
}

/// Between two looks at the kill switch while something is held.
const HOLD_SLICE_MS: u64 = 10;
/// The watcher lets go this much later, only if `act` hangs.
const HOLD_GRACE_MS: u64 = 200;

fn hold_key(os: &dyn ActOs, pid: i32, k: &KeyCombo) -> Delivery {
    let Some(code) = key_code(&k.key) else {
        return not_performed(AxErr::IllegalArgument);
    };
    let flags = key_event_flags(k);
    let event = |down| SyntheticEvent::new(RawEvent::Key { code, down, flags });
    // No key repeats: what was judged is one press.
    let press = [(event(true), event(false))];
    keep_down(os, pid, Held::Key(code), press.into(), k.hold)
}

fn hold_mouse(ptr: &Ptr, at: (f64, f64), how: Hold) -> Delivery {
    let event = |kind, state| ptr.event(kind, at, MouseButton::Left, state);
    let press = vec![
        (event(MouseKind::Move, 0), event(MouseKind::Restore, 0)),
        (event(MouseKind::Down, 1), event(MouseKind::Up, 1)),
    ];
    keep_down(ptr.os, ptr.pid, Held::Mouse, press, how)
}

/// Each down of `press` comes with the event that undoes it.
fn keep_down(
    os: &dyn ActOs,
    pid: i32,
    what: Held,
    press: Vec<(SyntheticEvent, SyntheticEvent)>,
    how: Hold,
) -> Delivery {
    let Some((holds, gate)) = os.holds() else {
        return not_performed(AxErr::ActionUnsupported);
    };
    let most = match how {
        Hold::For(ms) => Duration::from_millis(u64::from(ms) + HOLD_GRACE_MS),
        Hold::Tap | Hold::Open => hold::LONGEST,
    };
    for (i, events) in press.into_iter().enumerate() {
        if i > 0 {
            os.sleep_ms(SETTLE_MS);
            if let Err(r) = os.may_continue() {
                holds.release(what);
                return Delivery::Refused(r);
            }
        }
        if holds.press(what, pid, events, gate.clone(), most).is_err() {
            holds.release(what);
            return not_performed(AxErr::ApiDisabled);
        }
    }
    let Hold::For(ms) = how else {
        return Delivery::Sent;
    };
    let end = os.now_ms() + u64::from(ms);
    let mut whole = true;
    while whole && os.now_ms() < end {
        os.sleep_ms((end - os.now_ms()).min(HOLD_SLICE_MS));
        whole = os.may_continue().is_ok();
    }
    holds.release(what);
    if whole {
        Delivery::Sent
    } else {
        Delivery::SentUncertain
    }
}

/// Held keys go with other keys and with the mouse, a held button only with keys; everything else, and another app,
/// begins with nothing held.
fn make_way(holds: &Holds, a: &ResolvedAction) {
    if holds.pids().iter().any(|p| *p != a.pid) {
        return holds.release_all();
    }
    match &a.action {
        Action::Key(k) if !is_system_combo(k) => {
            if let Some(code) = key_code(&k.key) {
                holds.release(Held::Key(code));
            }
        }
        Action::ClickAt { .. }
        | Action::DragAt { .. }
        | Action::Hover { .. }
        | Action::Scroll { .. }
        | Action::ScrollBy { .. } => holds.release(Held::Mouse),
        _ => holds.release_all(),
    }
}

/// Menus and tooltips open a moment after the pointer arrives.
const HOVER_REST_MS: u64 = 300;

/// No `Restore`: the menu or tooltip it opens would close again.
fn hover_at(os: &dyn ActOs, a: &ResolvedAction, at: (f64, f64)) -> Delivery {
    let ptr = Ptr {
        os,
        pid: a.pid,
        flags: 0,
    };
    if ptr.send(MouseKind::Move, at, MouseButton::Left, 0).is_err() {
        return not_performed(AxErr::ApiDisabled);
    }
    // The saved position must not be restored when this act's handle is dropped.
    os.keep_pointer();
    os.sleep_ms(HOVER_REST_MS);
    Delivery::Sent
}

/// A kill mid-drag still releases the button where the pointer is.
fn drag_at(os: &dyn ActOs, a: &ResolvedAction, from: (f64, f64), to: (f64, f64)) -> Delivery {
    // Dropped only on the app itself: a drop on the Dock's Trash deletes, one on an app's icon opens.
    if let Err(r) = point_guard(os, a.pid, from).and_then(|()| app_point_guard(os, a.pid, to)) {
        return Delivery::Refused(r);
    }
    // A named drag must pick up that, not something lying over it.
    if a.target.is_some_and(|n| covered_by_other(os, from, n)) {
        return Delivery::Refused(RefuseReason::Covered);
    }
    let ptr = Ptr {
        os,
        pid: a.pid,
        flags: 0,
    };
    let d = drag_events(&ptr, from, to);
    ptr.restore();
    d
}

fn drag_events(ptr: &Ptr, from: (f64, f64), to: (f64, f64)) -> Delivery {
    let os = ptr.os;
    let left = MouseButton::Left;
    if ptr.send(MouseKind::Move, from, left, 0).is_err() {
        return first_or_uncertain(false);
    }
    os.sleep_ms(SETTLE_MS);
    if let Err(r) = os.may_continue() {
        return Delivery::Refused(r);
    }
    if ptr.send(MouseKind::Down, from, left, 1).is_err() {
        return first_or_uncertain(false);
    }
    os.sleep_ms(DRAG_PICK_MS);
    let mut here = from;
    let mut aborted = false;
    for next in drag_path(from, to) {
        os.sleep_ms(DRAG_STEP_MS);
        if os.may_continue().is_err() {
            aborted = true;
            break;
        }
        here = next;
        if ptr.send(MouseKind::Drag, here, left, 1).is_err() {
            aborted = true;
            break;
        }
    }
    if !aborted {
        os.sleep_ms(DRAG_DROP_MS);
    }
    let released = ptr.send(MouseKind::Up, here, left, 1).is_ok();
    if aborted || !released {
        Delivery::SentUncertain
    } else {
        Delivery::Sent
    }
}

/// Memory between acts, one per desk. A poisoned lock only loses a speed-up or a selection, so it is read through.
#[derive(Default)]
pub struct KeyQuiet(
    std::sync::Mutex<std::collections::HashMap<i32, u64>>,
    std::sync::Mutex<Option<(i32, Selected)>>,
);

impl KeyQuiet {
    fn map(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<i32, u64>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_quiet(&self, pid: i32, now: u64) -> bool {
        self.map()
            .get(&pid)
            .is_some_and(|&t| now.saturating_sub(t) <= KEY_QUIET_WINDOW_MS)
    }

    fn remember(&self, pid: i32, now: u64) {
        self.map().insert(pid, now);
    }

    fn forget(&self, pid: i32) {
        self.map().remove(&pid);
    }

    /// Takes it: after the next act it no longer holds.
    fn take_selected(&self, pid: i32) -> Option<Selected> {
        let mut selected = self.1.lock().unwrap_or_else(|e| e.into_inner());
        selected.take().filter(|(p, _)| *p == pid).map(|(_, s)| s)
    }

    fn selected(&self, pid: i32, s: Option<Selected>) {
        *self.1.lock().unwrap_or_else(|e| e.into_inner()) = s.map(|s| (pid, s));
    }
}

enum Selected {
    Text(TextSelection),
    /// A field may select all of its text a moment later. `before` may be the person's own, so it does not count
    /// unless `again`.
    Entered {
        before: Option<TextSelection>,
        again: bool,
    },
}

/// How an act selects text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Selects {
    Word,
    Line,
    Drag,
    Extends,
}

impl Selects {
    /// A click that brings the focus may bring back what the person had selected.
    fn fits(self, text: &str) -> bool {
        match self {
            Selects::Word => !text.trim().contains(char::is_whitespace),
            Selects::Line => !text.trim().contains(['\n', '\r']),
            Selects::Drag | Selects::Extends => true,
        }
    }
}

fn how_it_selects(action: &Action) -> Option<Selects> {
    match action {
        Action::Key(k) if k.shift && is_caret_move(&k.key) => Some(Selects::Extends),
        Action::ClickAt {
            button: MouseButton::Left,
            count,
            mods,
            ..
        } => match (mods.shift, *count) {
            (true, _) => Some(Selects::Extends),
            (false, 1) => None,
            (false, 2) => Some(Selects::Word),
            (false, _) => Some(Selects::Line),
        },
        Action::DragAt { .. } => Some(Selects::Drag),
        _ => None,
    }
}

/// `Some` when the act goes into a field; the value is `again` of `Selected::Entered` (cmd+l in a browser).
fn enters(a: &ResolvedAction) -> Option<bool> {
    match &a.action {
        Action::Key(k) if k.opt || k.ctrl => None,
        Action::Key(k) if k.key.eq_ignore_ascii_case("tab") && !k.cmd => Some(false),
        Action::Key(k) if k.key.eq_ignore_ascii_case("l") && k.cmd && !k.shift => {
            Some(is_browser(&a.bundle_id))
        }
        // An event's info opens with the cursor in its title.
        Action::Key(k) if k.key.eq_ignore_ascii_case("i") && k.cmd && !k.shift => {
            (a.bundle_id == "com.apple.iCal").then_some(false)
        }
        Action::Press => Some(false),
        Action::ClickAt {
            button: MouseButton::Left,
            count: 1,
            mods,
            ..
        } if !mods.shift => Some(false),
        _ => None,
    }
}

/// Keys that select with shift held.
pub fn is_caret_move(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "left", "right", "up", "down", "home", "end", "pageup", "pagedown",
    ]
    .contains(&key.as_str())
}

/// In doubt none: text typed over a selection is gone. The same words as `before` may be the person's own, and one
/// is extended only from Atlas's own or an empty selection.
fn selection_it_made(
    os: &dyn ActOs,
    how: Selects,
    before: Option<TextSelection>,
    value: Option<String>,
    own: Option<TextSelection>,
) -> Option<TextSelection> {
    if how == Selects::Extends {
        let from = before.as_ref()?;
        if from.len > 0 && Some(from) != own.as_ref() {
            return None;
        }
        value.as_ref()?;
    }
    let mut last = None;
    let mut waited = 0;
    loop {
        // No text has the focus: nothing to wait for.
        let now = os.focused_selection()?;
        let made = now.len > 0
            && how.fits(&now.text)
            && before.as_ref().is_none_or(|b| b.text != now.text);
        if made && last.as_ref() == Some(&now) {
            let same_text = how != Selects::Extends || os.read_focused_value() == value;
            return same_text.then_some(now);
        }
        if waited >= SELECTION_WAIT_MS {
            // Selected again what Atlas had selected already.
            return Some(now).filter(|now| now.len > 0 && Some(now) == own.as_ref());
        }
        last = Some(now);
        os.sleep_ms(FOCUS_POLL_MS);
        waited += FOCUS_POLL_MS;
    }
}

/// No memory across calls.
pub fn actuate(os: &dyn ActOs, a: &ResolvedAction, anchor: Option<&Anchor>) -> Actuation {
    actuate_with(os, a, anchor, &KeyQuiet::default())
}

/// With memory: apps that showed no evidence for their last key get a short wait, and `TypeOver` goes only over
/// what the act before selected.
pub fn actuate_with(
    os: &dyn ActOs,
    a: &ResolvedAction,
    anchor: Option<&Anchor>,
    quiet: &KeyQuiet,
) -> Actuation {
    let own = quiet.take_selected(a.pid);
    let holds = os.holds().map(|(holds, _)| holds);
    // Whatever refuses an act, letting go is always done.
    if let Action::Release(what) = &a.action {
        match (holds, what) {
            (None, _) => {}
            (Some(h), Release::All) => h.release_all(),
            (Some(h), Release::Mouse) => h.release(Held::Mouse),
            (Some(h), Release::Key(name)) => {
                if let Some(code) = key_code(name) {
                    h.release(Held::Key(code));
                }
            }
        }
        return Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified,
        };
    }
    if let Err(r) = os.may_continue() {
        if let Some(h) = holds {
            h.release_all();
        }
        return unsent(Delivery::Refused(r));
    }
    if let Some(h) = holds {
        make_way(h, a);
    }
    // Atlas never acts on its own windows. Opening an app touches none of them.
    if a.pid == os.own_pid() && !matches!(a.action, Action::OpenApp(_)) {
        return unsent(Delivery::Refused(RefuseReason::OwnProcess));
    }
    // The handle's nodes belong to one pid; an action for another is stale.
    if a.pid != os.bound_pid() {
        crate::atlas::logfile::line("[atlas-act] stale_ref: another pid");
        return unsent(Delivery::Refused(RefuseReason::StaleRef));
    }
    let (how, enters) = (how_it_selects(&a.action), enters(a));
    let looks = (how.is_some() || enters.is_some()) && !os.secure_focus(a.pid);
    let before = looks.then(|| os.focused_selection()).flatten();
    let value = (looks && how == Some(Selects::Extends))
        .then(|| os.read_focused_value())
        .flatten();
    let r = act(os, a, anchor, quiet, own.as_ref());
    if r.delivery != Delivery::Sent {
        return r;
    }
    if let Some(again) = enters {
        quiet.selected(a.pid, Some(Selected::Entered { before, again }));
    } else if let Some(how) = how.filter(|_| looks && !os.secure_focus(a.pid)) {
        let own = match own {
            Some(Selected::Text(s)) => Some(s),
            _ => None,
        };
        let made = selection_it_made(os, how, before, value, own);
        quiet.selected(a.pid, made.map(Selected::Text));
    }
    r
}

/// An app may report a focus that its parent does not list (Font Book's second "Hide Sidebar" button). It has no
/// live place to compare; still being the focus, by name and frame, identifies it.
fn is_key_to_unlisted_focus(
    os: &dyn ActOs,
    a: &ResolvedAction,
    recorded: &Anchor,
    live: &Anchor,
) -> bool {
    let placed = Anchor {
        index_in_parent: recorded.index_in_parent,
        ..live.clone()
    };
    matches!(a.action, Action::Key(_))
        && live.index_in_parent == LIVE_INDEX_MISSING
        && recorded.frame.is_some()
        && live.frame.is_some()
        && anchor_matches(recorded, &placed)
        && a.target.is_some_and(|n| os.focus_is(n) == Ok(true))
}

/// After the first checks. `own`: what the act before selected.
fn act(
    os: &dyn ActOs,
    a: &ResolvedAction,
    anchor: Option<&Anchor>,
    quiet: &KeyQuiet,
    own: Option<&Selected>,
) -> Actuation {
    let live = match a.target.map(|n| os.read_target(n)) {
        None => None,
        Some(Ok(t)) => Some(t),
        Some(Err(ReadErr::Denied)) => return unsent(not_performed(AxErr::ApiDisabled)),
        Some(Err(_)) => return unsent(not_performed(AxErr::InvalidUIElement)),
    };
    if let (Some(rec), Some(live)) = (anchor, &live) {
        if !anchor_matches(rec, &live.anchor) && !is_key_to_unlisted_focus(os, a, rec, &live.anchor)
        {
            crate::atlas::logfile::line(&format!(
                "[atlas-act] stale_ref: target same_identity={} of={} index={} live={}",
                rec.identity == live.anchor.identity,
                rec.duplicates,
                rec.index_in_parent,
                live.anchor.index_in_parent as i32,
            ));
            return unsent(Delivery::Refused(RefuseReason::StaleRef));
        }
    }
    let facts = live.as_ref().map(|l| &l.facts);
    // The field did not select all of its text: an ordinary `type`, which deletes nothing.
    let plain;
    let a = match (&a.action, facts) {
        (Action::TypeOver { text, must: false }, Some(f))
            if !(f.focused
                && !is_secure(f)
                && a.target.is_some_and(|n| entering_selected(os, n, own))) =>
        {
            plain = ResolvedAction {
                action: Action::TypeText(text.clone()),
                ..a.clone()
            };
            &plain
        }
        _ => a,
    };
    if let (Action::TypeText(t) | Action::ReplaceText(t) | Action::SetValue(t), Some(f)) =
        (&a.action, facts)
    {
        let date = date_of(t).filter(|_| !is_text_role(&f.role) && !is_secure(f));
        if let Some(done) = date.and_then(|d| fill_date(os, a, f, &d)) {
            return done;
        }
    }
    if let (Action::TypeText(text) | Action::ReplaceText(text), Some(f)) = (&a.action, facts) {
        if is_typed_value(&f.role) && !is_text_box(f) && !is_secure(f) && !text.is_empty() {
            return type_by_key(os, a, &TypeCtx::of(f), text);
        }
    }
    // Chromium often reports no selection until the box has the focus, so it is read after focusing.
    if let (Action::TypeText(text), Some(f)) = (&a.action, facts) {
        if f.has_selection.is_none() && !is_secure(f) && !text.is_empty() {
            return type_text(os, a, &TypeCtx::of(f), text, None);
        }
    }
    if let (Action::TypeOver { text, .. } | Action::SelectText(text), Some(f)) = (&a.action, facts)
    {
        if is_secure(f) {
            return unsent(Delivery::Refused(RefuseReason::SecureField));
        }
        if text.is_empty() {
            return unsent(not_performed(AxErr::IllegalArgument));
        }
        let ctx = TypeCtx::of(f);
        return match a.action {
            Action::TypeOver { must, .. } => type_over(os, a, &ctx, text, own, must),
            _ => {
                let (r, selected) = select_text(os, a, &ctx, text);
                quiet.selected(a.pid, selected.map(Selected::Text));
                r
            }
        };
    }
    let mechanism = match choose_mechanism(&a.action, facts) {
        Ok(m) => m,
        Err(d) => return unsent(d),
    };
    let node = a.target;
    let ax = |f: &dyn Fn(NodeId) -> i32| match node {
        Some(n) => delivery_from_ax_error(f(n)),
        None => not_performed(AxErr::InvalidUIElement),
    };
    if let (Mechanism::EchoType { steps, .. }, Action::TypeText(text), Some(f)) =
        (&mechanism, &a.action, facts)
    {
        return type_text(os, a, &TypeCtx::of(f), text, Some(steps));
    }
    if let (Mechanism::EchoType { steps, .. }, Action::ReplaceText(_), Some(f)) =
        (&mechanism, &a.action, facts)
    {
        return replace_text(os, a, &TypeCtx::of(f), steps);
    }
    // Has its own kill-switch checks and drains its own events.
    if let Mechanism::Spotlight(query) = &mechanism {
        return spotlight(os, a, query);
    }
    // The kill switch again: the live read above took time.
    if let Err(r) = os.may_continue() {
        return unsent(Delivery::Refused(r));
    }
    // Events that exist now belong to earlier acts and must not verify this one.
    let _ = os.drain_events();
    // The app's tree says nothing about a system-wide key.
    let tree_is_evidence = !matches!(mechanism, Mechanism::GlobalKey(_));
    let by_pointer = matches!(
        mechanism,
        Mechanism::PostClick { .. } | Mechanism::PostDrag { .. }
    );
    let delivery = match mechanism {
        Mechanism::AxPress => {
            let d = ax(&|n| os.ax_press(n));
            // A web page's list hands the choice over a moment after its item was pressed.
            if d == Delivery::Sent && facts.is_some_and(|f| f.role.starts_with("AXMenuItem")) {
                os.sleep_ms(MENU_CHOICE_MS);
            }
            d
        }
        Mechanism::AxShowMenu => ax(&|n| os.ax_show_menu(n)),
        Mechanism::AxSetValue(text) => ax(&|n| os.ax_set_value(n, &text)),
        Mechanism::AxRaise => delivery_from_ax_error(os.ax_raise(a.pid, node)),
        Mechanism::MenuPath(items) => delivery_from_ax_error(os.ax_menu_path(a.pid, &items)),
        Mechanism::OpenApp(argv) => match os.open_app(&argv) {
            Ok(()) => Delivery::Sent,
            Err(_) => not_performed(AxErr::InvalidUIElement),
        },
        Mechanism::PostKey(k) => match guard(os, a.pid, Cover::NotApplicable) {
            // A key aimed at an element only reaches it when it is the app's focus.
            Ok(()) => match activate_if_behind(os, a.pid) {
                Err(r) => Delivery::Refused(r),
                Ok(()) => match node.map(|n| os.focus_is(n)) {
                    // The activation and the focus read took time: ask the kill switch again.
                    None | Some(Ok(true)) => {
                        let panel = os.in_file_panel(a.pid);
                        match os.may_continue() {
                            Ok(()) if k.hold == Hold::Tap => post_key(os, a.pid, panel, &k),
                            // The panel's keys go to the keyboard, where a held one would be everybody's.
                            Ok(()) if panel => not_performed(AxErr::ActionUnsupported),
                            Ok(()) => hold_key(os, a.pid, &k),
                            Err(r) => Delivery::Refused(r),
                        }
                    }
                    Some(Ok(false)) | Some(Err(_)) => not_performed(AxErr::AttributeUnsupported),
                },
            },
            Err(r) => Delivery::Refused(r),
        },
        // No focus check. The app is still activated: with Atlas in front, a combo macOS does not claim would land
        // in Atlas's own window.
        Mechanism::GlobalKey(k) => match guard(os, a.pid, Cover::NotApplicable) {
            Ok(()) => {
                let activate = !is_app_switcher(&k);
                let activated = activate && os.frontmost_pid() != Some(a.pid);
                let prepared = if activate {
                    activate_if_behind(os, a.pid)
                } else {
                    Ok(())
                };
                // The activation took time: ask the kill switch again.
                let delivery = match prepared.and_then(|()| os.may_continue()) {
                    Ok(()) => post_global_key(os, &k),
                    Err(r) => Delivery::Refused(r),
                };
                crate::atlas::logfile::line(&format!(
                    "[atlas-act] global key code={} mods={} activated={activated} result={delivery:?}",
                    key_code(&k.key).unwrap_or(0),
                    [k.cmd, k.shift, k.opt, k.ctrl].iter().filter(|m| **m).count(),
                ));
                delivery
            }
            Err(r) => Delivery::Refused(r),
        },
        Mechanism::PostScroll { dy } => scroll(os, a, facts, dy),
        Mechanism::WheelAt { at, dx, dy } => match scroll_point(os, a, facts, at) {
            Ok((x, y)) => hid_scroll(
                os,
                a.pid,
                (x, y),
                RawEvent::Wheel {
                    x,
                    y,
                    dx: wheel_lines(dx),
                    dy: wheel_lines(dy),
                },
            ),
            Err(r) => Delivery::Refused(r),
        },
        Mechanism::PostClick {
            x,
            y,
            button,
            count,
        } => click_at(
            os,
            a,
            (x, y),
            button,
            count,
            // A click aimed at an element refuses when another one lies over it (a sticky toolbar).
            node,
        ),
        Mechanism::PostDrag { from, to } => drag_at(os, a, from, to),
        Mechanism::PostHover { x, y } => hover_at(os, a, (x, y)),
        Mechanism::OpenUrl(argv) => match os.open_app(&argv) {
            Ok(()) => Delivery::Sent,
            Err(_) => not_performed(AxErr::InvalidUIElement),
        },
        // Returned above.
        Mechanism::EchoType { .. } | Mechanism::Spotlight(_) => {
            not_performed(AxErr::IllegalArgument)
        }
        // The platform takes screenshots itself (`MacDesk::perform`).
        Mechanism::Screenshot(_) => not_performed(AxErr::IllegalArgument),
    };
    // What is still down shows its effect when let go.
    if stays_down(&a.action) {
        return unsent(delivery);
    }
    finish(os, a, delivery, quiet, tree_is_evidence, by_pointer)
}

fn stays_down(action: &Action) -> bool {
    match action {
        Action::Key(k) => k.hold == Hold::Open,
        Action::ClickAt { mods, .. } => mods.hold == Hold::Open,
        _ => false,
    }
}
