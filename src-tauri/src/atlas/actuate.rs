//! Actuator decision layer: every decision the macOS actuator makes, as pure code over an
//! injectable OS seam (`ActOs`). `mac/act.rs` is the thin real `ActOs`; nothing here touches the OS.
//!
//! The contract is the tests in `actuate_tests.rs` plus the rules below.
//!
//! # Contract
//!
//! ## `choose_mechanism(action, target) -> Result<Mechanism, Delivery>`
//! The `Err` is the final delivery: nothing was sent.
//! - `Press` needs the short action `press` in `TargetFacts::actions`; `ShowMenu` needs `menu`. Without
//!   it: `NotPerformed(ActionUnsupported)`. The one click fallback: a `Press` on any element
//!   (not secure by role or subrole) with a usable frame and no `press` action is `PostClick` (left,
//!   once) at the frame centre (see `ClickAt`); without a usable frame it
//!   stays unsupported.
//! - `Press`, `ShowMenu`, `SetValue`, `TypeText`, `ReplaceText` with no target facts:
//!   `NotPerformed(InvalidUIElement)`.
//! - `SetValue`/`TypeText`/`ReplaceText` on a secure target (role or subrole `AXSecureTextField`):
//!   `Refused(SecureField)` (checked before anything else for those three actions).
//! - `SetValue(t)`: `walk::may_set_value` false (not settable, web area, Chromium/Electron web content)
//!   -> `NotPerformed(AttributeUnsupported)` (no fallback to typing; the planner must choose `type`).
//!   Otherwise `AxSetValue(t)`. An empty `t` is allowed (clears the field).
//! - `TypeText(t)`: empty -> `NotPerformed(IllegalArgument)`; otherwise
//!   `EchoType { focus_first: !focused, steps: typing::plan(t, {secure:false, has_selection}) }`.
//! - `ReplaceText(t)`: no `may_set_value` check (typing works where `AXSetValue` is refused) and no
//!   `has_selection` requirement (the field is cleared first); empty is allowed (clears the field).
//!   `EchoType { focus_first: !focused, steps: typing::plan_replace(t) }`.
//! - `Raise` needs no facts -> `AxRaise`.
//! - `Key(k)`: `key_code(&k.key)` unknown -> `NotPerformed(IllegalArgument)`; `is_system_combo(k)` (a shortcut
//!   WindowServer / the Dock handles itself, so a pid-posted event never reaches it) -> `GlobalKey(k)`; else `PostKey(k)`.
//! - `Scroll{dy}`: `dy == 0` -> `NotPerformed(IllegalArgument)`, else `PostScroll{dy}`.
//! - `MenuPath(items)`: empty list or any blank item -> `NotPerformed(IllegalArgument)`, else `MenuPath`.
//! - `OpenApp(name)`: blank (only whitespace), containing NUL or a line break, or starting with `-`
//!   -> `NotPerformed(IllegalArgument)`; else `OpenApp(["-a", name])` (argv for `/usr/bin/open`,
//!   verbatim, never through a shell).
//!
//! ## `actuate(os, action, anchor) -> Actuation`
//! Order: `may_continue` (Err -> `Refused(r)`, nothing else is called) -> own pid
//! (`a.pid == os.own_pid()`: `OwnProcess`, but for `OpenApp`) -> bound pid (`a.pid != os.bound_pid()` ->
//! `Refused(StaleRef)`) -> live read of the target (`Gone` or any
//! non-`Denied` failure -> `NotPerformed(InvalidUIElement)`, `Denied` -> `NotPerformed(ApiDisabled)`)
//! -> anchor re-check (`!anchor_matches` -> `Refused(StaleRef)`; a key: see `is_key_to_unlisted_focus`) -> `choose_mechanism` -> raw-event
//! guard for every mechanism that posts events -> `may_continue` again -> pre-act drain ->
//! perform -> verify. `may_continue` is called again before `ax_focus` and before every typed chunk
//! (together with the focus checks below). AX results go through `action::delivery_from_ax_error`.
//! - `AxPress`/`AxShowMenu`/`AxRaise`/`AxSetValue`/`MenuPath` map the returned AX code. Verification:
//!   `verify_effect` over the events drained after the act (`SetValue`: over a value read-back).
//! - Whenever nothing was sent (`Refused`, `NotPerformed`) the verify outcome is `NoEvidence`, even
//!   if a desktop event happened to arrive.
//! - Tree fallback (`finish`): a delivery that was `Sent` or `SentUncertain` and
//!   drained no evidence is still `Verified` when `os.ax_changed() == Some(true)`, for `Press`,
//!   `ShowMenu`, `Key` (posted keys only, not `GlobalKey`: a system-wide effect says nothing about the
//!   app's tree), `MenuPath`, `ClickAt` and `DragAt`. Typing and `SetValue` have their own read-back
//!   and never take it. Why: in an app whose observer did not attach there are no events at all.
//!   For a press, a menu, a click and a drag the tree is looked at while waiting too, and a change that is the
//!   same in two looks ends the wait. For a scroll it only ends the wait (`tree_rest_ms`): no evidence.
//! - `AxFocus` failure before typing (nonzero code): `NotPerformed(AttributeUnsupported)`, nothing typed.
//! - `EchoType`: `may_continue`, raw guard (`Cover::NotApplicable`), then the target app is activated
//!   (`ActOs::activate`, best effort, its code ignored) unless `frontmost_pid()` is already its pid
//!   (`None` activates; Atlas in front still activates the target), `ax_focus` first unless
//!   `os.focus_is(target)` is already `Ok(true)` (the mechanism's `focus_first` flag, taken from the
//!   target's own `AXFocused`, is not consulted at act time), then `os.focus_is(target)` must become
//!   `Ok(true)`: looked at once, then every `FOCUS_POLL_MS` for up to `FOCUS_WAIT_MS` (Chromium moves
//!   the focus asynchronously); an `ax_focus` that "succeeds" or the element's own `AXFocused` is no
//!   proof. A focus that never landed after an `ax_focus` that answered 0 gets one
//!   click-to-focus: the frame centre (`frame_center`; none or degenerate ->
//!   `NotPerformed(AttributeUnsupported)`, nothing posted) through `point_guard` (covered or unknown
//!   -> `Refused(Covered)`, nothing posted), clicked once (`Move`, `Down`, `Up`, `Restore`), then the
//!   focus is polled again the same way: a secure focus found there is `Refused(SecureField)` before anything else is looked at, no
//!   focus is `NotPerformed(AttributeUnsupported)`. A target whose selection could
//!   not be read before (`has_selection == None`) is read after the focus (`ActOs::has_selection`;
//!   a Chromium text box has no `AXSelectedTextRange` before): `Some` decides collapse or not; still
//!   unknown, the field must read back as empty, else `NotPerformed(AttributeUnsupported)` and nothing
//!   is posted (typing over an unseen selection would replace it). Then `run_typing`
//!   with `may_continue` + secure focus + `focus_is` re-checked before every chunk and every piece
//!   (a failed focus check is `Refused(StaleRef)`, a secure one `Refused(SecureField)`);
//!   result via `typing_result`. Each chunk is posted as `Unicode` key down+up events,
//!   each event carrying at most `MAX_UNICODE_UNITS` UTF-16 units (`split_utf16`).
//! - `PostKey`: raw guard (`NotApplicable`), the same activation as for typing, then one `Key{down:true}` and one `Key{down:false}` event to
//!   `a.pid` with `key_event_flags` (the modifier mask plus the fn / numeric-pad bits a real keyboard sets
//!   on arrows, navigation keys and F-keys). A key aimed at an element (target `Some`) needs `os.focus_is` to be
//!   `Ok(true)` (else `NotPerformed(AttributeUnsupported)`); a key without a target does not check it.
//!   A refused `post` -> `NotPerformed(ApiDisabled)` when it is the first event, else `SentUncertain`.
//! - `GlobalKey`: raw guard (`NotApplicable`), then the target app is activated as for `PostKey`
//!   (`activate_if_behind`; a refusal is `Refused`, nothing posted) except for cmd+tab / cmd+shift+tab
//!   (activating first would bounce the app switcher back). Why: with Atlas in front a combo macOS does
//!   not claim (ctrl+3 with Desktop switching off) would land in Atlas's own window, where
//!   nothing may act. No focus check (the key is aimed at the system, not at an element);
//!   `may_continue` right before the first event; one codes-only log line per key. Everything goes through
//!   `ActOs::post_hid`, never `post`: the modifier key-downs (cmd 55, shift 56, opt 58, ctrl 59, in that
//!   order, each carrying the flags accumulated so far), the key down and up with `key_event_flags`, then the
//!   modifier key-ups in reverse (flags shrinking, the last one 0: Cmd+Tab commits on the Cmd release). A
//!   refused first event -> `NotPerformed(ApiDisabled)`, nothing was sent. A later refusal stops the
//!   remaining downs but still posts the key-ups of every modifier already pressed (best effort, a modifier
//!   is never left logically held) and the result is `SentUncertain`. Verified like `PostKey`.
//! - `PostScroll`: the point is the center of the target frame; only a scroll without a target uses
//!   `os.window_frame(a.pid)` (a scroll with a target but no usable frame is refused);
//!   no point -> `Cover::Unknown`. Raw guard with `Cover::At(os.element_pid_at(x, y))`. The real pointer
//!   is moved onto the point (`Mouse{Move}`), rests `SETTLE_MS`, `may_continue` is asked (a kill is
//!   `Refused`), one `HidScroll` goes through the HID tap and `Mouse{Restore}` follows in every case. A
//!   refused post is `NotPerformed(ApiDisabled)`.
//! - `OpenApp`: `os.open_app(argv)`: Ok -> `Sent`, Err -> `NotPerformed(InvalidUIElement)`.
//! - `Spotlight(q)`: see `spotlight`. A blank query or one with NUL / a line break is
//!   `NotPerformed(IllegalArgument)`; otherwise cmd+space, the query and return through the HID tap
//!   (`ActOs::post_hid`), never to a pid, with Spotlight checked up (`ActOs::spotlight_up`) before the text
//!   and before the return. Evidence: another app in front, an activation or a window within 1500 ms.
//! - A `Key` or a left `ClickAt` with a `Hold`: the same checks, then the down through `ActOs::holds`, which lifts it
//!   whatever happens (`hold`). `Hold::For(ms)` waits out its time in slices of `HOLD_SLICE_MS` with `may_continue`
//!   between them and lets go; cut short it is `SentUncertain`. `Hold::Open` returns at once with no evidence. A system
//!   combo and a key in a file panel cannot be held (`NotPerformed(ActionUnsupported)`). `Release` lets go whatever
//!   `may_continue` says; every other act first lets go of what cannot stay down during it (`make_way`).
//! - `Hover { x, y }`: one pointer move and a rest; afterwards `ActOs::keep_pointer`, so nothing
//!   puts the pointer back later.
//! - `OpenUrl(u)`: `is_http_url` (http/https with a host, no whitespace or control char) else
//!   `NotPerformed(IllegalArgument)`; then `os.open_app([u])` (`/usr/bin/open <u>`, default browser).
//! - `ClickAt { x, y, button, count }` (global top-left points): a non-finite point or a count
//!   other than 1 or 2 is `NotPerformed(IllegalArgument)`. The point must be owned by the target pid
//!   (`Cover::At(element_pid_at)`, else `Refused(Covered)`) and no secure field may have the focus.
//!   Events: `Mouse{Move}` and a rest of `SETTLE_MS`, then per click `Mouse{Down}` and `Mouse{Up}` with
//!   `click_state` 1 (and 2 for the second click), and a final `Mouse{Restore}` that puts the pointer
//!   back. The kill switch is asked before every press. Verification: events as for `Press`, else
//!   `os.ax_changed()`.
//! - `DragAt { from, to }`: as `ClickAt` for both points (left button): `Move`, `Down` at `from`, a
//!   `Drag` for each point of `drag_path`, `Up` at `to`, `Restore`. A kill mid-drag still releases the
//!   button (`Up` where the pointer is) and the delivery is `SentUncertain`. `from == to` is
//!   `IllegalArgument`.
//! - Every event handed to `os.post` is built with `SyntheticEvent::new` and carries
//!   `ATLAS_EVENT_TAG`.
//!
//! Rules beyond the tests:
//! - `Collapse` (caret to the end of a selection) is a tagged plain Right-arrow key down+up.
//! - A chunk whose first event posted but a later one was refused counts as "something landed":
//!   the result is `SentUncertain`, not `NotPerformed`.
//! - Right before the act (after the live read and the second `may_continue`) the queued events are
//!   drained and discarded: they belong to earlier acts and never verify this one. After the act
//!   the wait for evidence is `VERIFY_WAIT_MS`, polled every `VERIFY_POLL_MS`, and ends early at the
//!   first event that verifies (a `Key`, a `Scroll` and a `MenuPath` wait up to `SLOW_VERIFY_WAIT_MS`,
//!   400, and a `Key` is also verified by any app activation or window creation).
//!   `MacAct::drain_events` therefore has to return the events observed
//!   since the previous drain. Typing is verified by its echo and has no pre-act drain.
//! - `Scroll { dy }` is in pages, down positive. The wheel delta posted (`Scroll` and `HidScroll`) is
//!   `-dy * LINES_PER_PAGE` lines (the CG delta is positive when the content moves down, i.e. the view
//!   scrolls up), `dy` clamped before the multiply and the result to `MAX_WHEEL_LINES` in magnitude.
//! - Kill window: `may_continue` is asked right before the activation, again right after the first
//!   focus look (before `ax_focus`), right before the key event, on every iteration of both focus
//!   polls, and right before the first pointer event of the click-to-focus (after its point guard and
//!   `ActOs::hit_within`, which refuses `Covered` when another element of the app is at the point).
//!   Both polls also stop at `FOCUS_WAIT_MS` of `ActOs::now_ms`, not only of the summed sleeps.
//! - Receiver: when the focus stands for the target by containment (`ActOs::key_receiver` is
//!   `Focused`), the selection and emptiness checks and the echo read the app's focused element
//!   (`focused_has_selection`, `read_focused_value`), not the planner's target.
//! - Click-to-focus aftermath: once the click is posted every failure but a secure field is
//!   `SentUncertain` (never retry-safe); a click into a field that may hold text is followed by the
//!   caret to the end (Cmd+Down, in every box but an `AXComboBox`, where ArrowDown opens the list)
//!   before the text. An `ax_focus` that answers `AttributeUnsupported` (-25205) or `Failure` (-25200)
//!   goes straight to the same guarded click, but only for a text box or a "maybe text" element
//!   (`TypeCtx`; a rich-text box of Chromium reports a group role and refuses `AXFocused` this way;
//!   the selection it reads after the click decides, below); any other
//!   element gets `NotPerformed(NotATextBox)` and no click, and any other non-zero code is
//!   `NotPerformed(AttributeUnsupported)` with no click. The "any other code" rule is for a text box
//!   only; a type never reaches `ax_focus` for a target that is definitely not text (not a text role,
//!   and not settable, or pressable, or a range or page role; except page text, a non-settable,
//!   unpressable element that reads a selection, which is focused and left to the receiver check):
//!   it is refused `NotPerformed(NotATextBox)` first, so the app's focus never moves onto a button. A settable, unpressable
//!   element whose selection is unreadable ("maybe text", `is_maybe_text_box`) is focused, and is
//!   refused the same way only when `ActOs::has_selection` still reads `None` after the focus.
//! - Key receiver check: nothing is typed unless the element that gets the keys is a text box. For
//!   `KeyReceiver::Target` that is the target (as above); for `KeyReceiver::Focused` it is the app's
//!   focused element, asked through `ActOs::focused_takes_text` (default false: fail closed). Either
//!   way a refusal posts nothing and is `NotPerformed(NotATextBox)`.
//! - A date, a time, a part of one and a number with arrows (`is_typed_value`) that is no text box by its facts is typed
//!   into one character per key event (`type_field::type_by_key`), once it took the keyboard by `ax_focus`. It is never
//!   clicked for it: the click could hit an arrow. A part that is full hands the keyboard to the next one, so from then
//!   on only `focused_takes_text` is asked; the evidence is that the target shows the number that was typed.
//! - A date or a time in the ISO form (`date_of`) for a field made of parts, or for one of its parts, fills all of them
//!   (`date_field.rs`), whichever of `type`, `replace` and `set` asks for it.
//! - The Press click fallback (any framed element without `press` that is no container: a text box,
//!   Electron's static text, a leaf group or image) is aimed like the type click fallback: the
//!   point belongs to the app, and `ActOs::hit_within` must not say another element is there
//!   (`Refused(Covered)`, nothing posted). A container (web area, window, scroll area, split group,
//!   list, outline, table, or a group with a pressable child) is never clicked at its centre: what is
//!   there is some other element, and `ActionUnsupported` is the answer.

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

/// Value of the CGEvent `eventSourceUserData` field (`kCGEventSourceUserData`) on every synthetic
/// event; the input tap filters on it. Non-zero ("ATLAS").
pub const ATLAS_EVENT_TAG: i64 = 0x004B_4553_5452_454C;
/// `CGEventKeyboardSetUnicodeString` takes at most this many UTF-16 code units per event.
pub const MAX_UNICODE_UNITS: usize = 20;
/// Two frames are "the same place" when origin and size each differ by at most this many points.
pub const ANCHOR_FRAME_TOLERANCE_PX: f64 = 8.0;
/// Longest wait for a desktop event that proves an act, and the sleep between two drains.
pub const VERIFY_WAIT_MS: u64 = 150;
pub const VERIFY_POLL_MS: u64 = 25;
/// The longer wait of a key, a scroll and a menu path; both end at the first evidence.
pub const SLOW_VERIFY_WAIT_MS: u64 = 400;
/// What a click by the real pointer changed must last this long: a button that shows only while the pointer is
/// over its row is no evidence.
pub const POINTER_REST_MS: u64 = 75;
/// A scrolled page whose tree stays the same this long has come to rest.
pub const SCROLL_REST_MS: u64 = 100;
/// A key to an app whose last key showed no evidence waits only this long for it (2048 in Chrome: the
/// page never emits AX events, and 8 arrow keys spent 400 ms each waiting for one).
pub const KEY_QUIET_WAIT_MS: u64 = 60;
/// How long after its last silent key an app counts as "quiet".
pub const KEY_QUIET_WINDOW_MS: u64 = 5_000;

/// After a successful `ax_focus` the app's focus is looked at every `FOCUS_POLL_MS` for up to
/// `FOCUS_WAIT_MS`: Chromium (Teams, Slack) moves the focus a few frames later.
pub const FOCUS_POLL_MS: u64 = 25;
pub const FOCUS_WAIT_MS: u64 = 300;

/// `Action::Scroll { dy }` counts pages (down positive); the wheel event counts lines (positive = the
/// content moves down, the view scrolls up). One page is this many lines, and the wheel delta of one
/// scroll never exceeds `MAX_WHEEL_LINES` in magnitude.
pub const LINES_PER_PAGE: i32 = 10;
pub const MAX_WHEEL_LINES: i32 = 200;

/// Carbon virtual key code of `a` (with Cmd, select all).
const KEY_A: u16 = 0;
/// Carbon virtual key code of delete; deletes the selection.
const KEY_DELETE: u16 = 51;
/// Carbon virtual key code of the right arrow; collapses a selection to its end.
const KEY_RIGHT: u16 = 124;
/// Carbon virtual key code of the down arrow: with Cmd, the caret to the end of the text.
const KEY_DOWN: u16 = 125;

// ---------------------------------------------------------------------------------------
// Target facts and mechanism choice
// ---------------------------------------------------------------------------------------

/// What the actuator knows about the element it is about to act on (read live, just before).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TargetFacts {
    pub role: String,
    pub subrole: Option<String>,
    /// Short action names (`press`, `confirm`, `menu`, ...), see `walk::short_action`.
    pub actions: Vec<String>,
    /// `AXUIElementIsAttributeSettable(AXValue)`.
    pub settable: bool,
    pub in_web_area: bool,
    pub app_kind: AppKind,
    pub focused: bool,
    /// `Some(true)` the text has a non-empty selection, `Some(false)` it has none, `None` it could not
    /// be read: typing refuses an unknown selection (`NotPerformed(AttributeUnsupported)`),
    /// because typing over an unseen selection would replace it.
    pub has_selection: Option<bool>,
    pub frame: Option<Rect>,
    /// A direct child of the element has a `press` action: an `AXGroup` with one is a container
    /// whose centre is some other element, so the Press click fallback refuses it.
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
    /// `Action::ScrollBy`: always through the HID tap.
    WheelAt {
        at: Option<(f64, f64)>,
        dx: i32,
        dy: i32,
    },
    MenuPath(Vec<String>),
    /// argv for `/usr/bin/open`: `["-a", name]`.
    OpenApp(Vec<String>),
    /// cmd+space, the query, return: all through the HID tap, aimed at no app (see `spotlight`).
    Spotlight(String),
    /// Mouse click(s) at a global point, posted to the target pid.
    PostClick {
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
    },
    /// Press at `from`, move in steps, release at `to`.
    PostDrag {
        from: (f64, f64),
        to: (f64, f64),
    },
    /// Move the real pointer onto a global point and leave it there: no button event, no restore.
    PostHover {
        x: f64,
        y: f64,
    },
    /// argv for `/usr/bin/open`: `[url]` (validated http/https, so never an option).
    OpenUrl(Vec<String>),
    /// `screencapture` of a validated rect (or the whole screen); the platform runs it detached.
    Screenshot(Option<Rect>),
}

/// An `http` or `https` URL with a host, and no whitespace or control character in it.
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

/// The text roles: a text box whatever else the element reports.
pub fn is_text_role(role: &str) -> bool {
    matches!(role, "AXTextField" | "AXTextArea" | "AXComboBox")
}

/// Roles that can never take typed text although their value is settable and they have no `press`:
/// value controls (settable, unpressable, like a text box) and the page itself (a web page reports
/// a settable value and a text selection, and is not a field).
pub fn is_non_text_role(role: &str) -> bool {
    matches!(
        role,
        "AXSlider" | "AXLevelIndicator" | "AXScrollBar" | "AXValueIndicator" | "AXWebArea"
    )
}

/// Roles whose value a person types although it is no text: a number with arrows, a date or a time and the parts of one.
/// They report nothing that tells them from a native stepper, which has only arrows, so whether one takes keys is
/// seen only when it is asked to take the keyboard (`type_field::type_by_key`).
pub fn is_typed_value(role: &str) -> bool {
    matches!(
        role,
        "AXIncrementor" | "AXDateField" | "AXTimeField" | "AXDateTimeArea"
    )
}

/// The one "takes typed text" predicate (the Press click fallback, the type click fallback and the
/// refusal to type into a button all use it). A text role is a text box whatever else the element says;
/// any other element is one only when its value is settable, it has no `press` action and its text
/// selection is readable (a web rich-text box that reports a group role), and it is no range or page
/// role. A readable selection is what tells it from a slider or a stepper. An unreadable (empty) role
/// is no text box: it fails closed.
pub fn is_text_box(f: &TargetFacts) -> bool {
    is_text_role(&f.role)
        || (!f.role.is_empty()
            && !is_non_text_role(&f.role)
            && f.settable
            && !f.actions.iter().any(|a| a == "press")
            && f.has_selection.is_some())
}

/// An element that may be a text box although `is_text_box` says no: its value is settable, it has no
/// `press` and its role is no range or page role, but its text selection could not be read (a Chromium
/// rich-text box reports a group role and no selection until it has the focus). Typing focuses it and
/// reads the selection again before it decides. Anything else that is no text box is definitely none.
pub fn is_maybe_text_box(f: &TargetFacts) -> bool {
    !is_text_box(f)
        && !f.role.is_empty()
        && !is_non_text_role(&f.role)
        && !is_typed_value(&f.role)
        && f.settable
        && !f.actions.iter().any(|a| a == "press")
}

/// Text that is only read: a paragraph or line of page text. It reports a text selection but its value
/// cannot be set and it has no `press`, so it is no text box by its own facts; yet focusing it cannot
/// press anything, and it is what a planner names inside a focused rich-text box (the keys then go to
/// the app's focused element). Typing is not refused before the focus for it.
fn is_page_text(f: &TargetFacts) -> bool {
    !f.role.is_empty()
        && !is_non_text_role(&f.role)
        && !is_typed_value(&f.role)
        && !f.settable
        && !f.actions.iter().any(|a| a == "press")
        && f.has_selection.is_some()
}

/// Roles whose centre is some other element; a group only when a child has a `press` action.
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
            // An element with no `press` (a text box in Chromium or TextEdit, Electron's static text,
            // leaf groups and images): a click on its centre is what a person would do. Needs a usable
            // frame and is never a secure element or a container (the centre of a container is some other
            // element that `vet` never classified); without either it stays unsupported.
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
            // No menu action (most rows, images and canvases): right-click its middle, as a person would.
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
        // Both need a live look at the selection: `actuate` does them itself, once it knows the target.
        Action::TypeOver { .. } | Action::SelectText(_) => {
            Err(not_performed(AxErr::InvalidUIElement))
        }
        Action::ReplaceText(text) => {
            let f = need_target()?;
            if is_secure(f) {
                return Err(Delivery::Refused(RefuseReason::SecureField));
            }
            // No `may_set_value` check: typing works where `AXSetValue` is refused. No
            // `has_selection` requirement: the field is cleared first. Empty clears the field.
            Ok(Mechanism::EchoType {
                focus_first: !f.focused,
                steps: plan_replace(text),
            })
        }
        Action::Key(k) => {
            if key_code(&k.key).is_none() {
                Err(not_performed(AxErr::IllegalArgument))
            } else if is_system_combo(k) && k.hold != Hold::Tap {
                // The system acts when it goes down; held, it would keep the modifiers down for everything else.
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
            // `open` would read a leading dash as an option, and a NUL or line break has no
            // business in an application name.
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
            // A line break typed into Spotlight acts as return (it would launch the top hit), a NUL has no
            // business in a name, and a blank query opens nothing.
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
            // A drag that goes nowhere is a click in disguise: the planner has to say what it means.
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

/// Carbon virtual key code (`kVK_*`, ANSI layout) for a key name, case-insensitive. `None` when unknown.
/// Names: letters, digits, `return`/`enter` (36), `tab`, `space`, `delete`/`backspace` (51),
/// `forwarddelete`, `esc`/`escape`, `up`, `down`, `left`, `right`, `home`, `end`, `pageup`, `pagedown`,
/// `[`, `]`, `=`, `-` (back, forward, zoom), `,` `.` `/` `;` `'` `\` `` ` `` (settings, find, next window),
/// the same punctuation by word (`comma` `period` `slash` `semicolon` `quote` `backslash` `grave`/`backtick`
/// `minus` `equal` `leftbracket` `rightbracket`), `f1`..`f12`.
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

/// `CGEventFlags` bits (`kCGEventFlagMask*`).
const FLAG_SHIFT: u64 = 0x0002_0000;
const FLAG_CONTROL: u64 = 0x0004_0000;
const FLAG_OPTION: u64 = 0x0008_0000;
const FLAG_COMMAND: u64 = 0x0010_0000;
const FLAG_NUMERIC_PAD: u64 = 0x0020_0000;
const FLAG_SECONDARY_FN: u64 = 0x0080_0000;

/// `CGEventFlags` mask for the combo: shift, control, option and command.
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

/// `key_flags` plus the bits a real keyboard sets on the key itself: arrows carry SecondaryFn (0x800000)
/// and NumericPad (0x200000); home, end, page up/down, forward delete and F-keys carry SecondaryFn. Some
/// system shortcuts (Ctrl+arrow for Spaces) and apps ignore an arrow without them. Only keys that are
/// posted as shortcuts use this; typing keeps `key_flags`.
pub fn key_event_flags(k: &KeyCombo) -> u64 {
    let intrinsic = match key_code(&k.key) {
        // left, right, down, up
        Some(123..=126) => FLAG_SECONDARY_FN | FLAG_NUMERIC_PAD,
        // home, pageup, forwarddelete, end, pagedown, then f5 f6 f7 f3 f8 f9 f11 f10 f12 f4 f2 f1
        Some(115 | 116 | 117 | 119 | 121) => FLAG_SECONDARY_FN,
        Some(96..=101 | 103 | 109 | 111 | 118 | 120 | 122) => FLAG_SECONDARY_FN,
        _ => 0,
    };
    key_flags(k) | intrinsic
}

/// Whether the system itself (WindowServer / the Dock) handles this shortcut: an exact allowlist, the
/// modifiers must match exactly. A `CGEventPostToPid` event never reaches those handlers; they only see
/// events from the HID tap. Deliberately left out: cmd+f5 (turns VoiceOver on).
pub fn is_system_combo(k: &KeyCombo) -> bool {
    let key = k.key.to_ascii_lowercase();
    let key = key.as_str();
    // (cmd, shift, opt, ctrl) as the exact modifier set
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

/// Greedy split into pieces of at most `max_units` UTF-16 code units. Concatenation gives `text`; a
/// piece never splits a `char`; it splits a grapheme cluster only when that single cluster alone is
/// longer than `max_units`. Empty text gives no pieces.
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
        // An oversized cluster starts its own piece and is cut between chars (a char is at most
        // two units, so a piece of `max_units >= 2` always takes one).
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

// ---------------------------------------------------------------------------------------
// Synthetic events and the raw-event guard
// ---------------------------------------------------------------------------------------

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
    /// Scroll wheel event at (x, y), `dy` lines, through the HID tap: Chrome ignores a pid-posted one.
    /// The pointer is moved onto (x, y) by a `Mouse` event before it, and put back after.
    HidScroll {
        x: f64,
        y: f64,
        dy: i32,
    },
    /// `HidScroll` in both directions, in lines (positive: the content moves down / right).
    Wheel {
        x: f64,
        y: f64,
        dx: i32,
        dy: i32,
    },
    /// A mouse event at a global point, through the HID tap: it moves the real pointer.
    /// `click_state` is the click count of a `Down`/`Up` (2 = second click of a double click).
    Mouse {
        kind: MouseKind,
        x: f64,
        y: f64,
        button: MouseButton,
        click_state: i64,
        /// The modifier mask of the event (cmd-click), 0 for none: never what the user happens to hold.
        flags: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Move,
    Down,
    Up,
    Drag,
    /// The real pointer returns to where it was before the first mouse event (the point of the event is
    /// ignored).
    Restore,
}

/// An event on its way to `ActOs::post` or `ActOs::post_hid`. Only `new` builds one, so the tag cannot be forgotten.
#[derive(Clone, Debug, PartialEq)]
pub struct SyntheticEvent {
    pub tag: i64,
    pub kind: RawEvent,
}

impl SyntheticEvent {
    /// Wraps `kind` with `ATLAS_EVENT_TAG`.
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
    /// The topmost element at the point belongs to this pid.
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

/// `Err(SecureField)` when the secure focus flag is set; `Err(Covered)` when `cover` is `Unknown` or
/// `At(p)` with `p != target_pid`; else `Ok`. Secure focus is checked first.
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

/// A hash of what a person would see change in the tree: roles, labels, values, selection and frames
/// (rounded to whole points), in tree order. Ids, the snapshot id, the time and `complete` are not part
/// of it, so two reads of an unchanged screen agree.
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

/// Whether the walk of `s` was cut off by time, at another place each time. The limits of nodes and depth cut every
/// walk of an unchanged screen at the same one; after a scroll they do not, as what is in view is read first. An
/// app that has quit has no tree at all.
fn cut_by_time(s: &Snapshot) -> bool {
    let most = WalkBudget::default();
    let up = |id: &NodeId| s.nodes.get(id.0 as usize).and_then(|n| n.parent);
    let depth = |n: &Node| std::iter::successors(n.parent, up).take(most.max_depth);
    s.cut
        && !s.nodes.is_empty()
        && s.nodes.len() < most.max_nodes
        && !s.nodes.iter().any(|n| depth(n).count() >= most.max_depth)
}

/// The tree that `read` gives (`None`: no answer in time) against `before`. What a walk had no time for would read
/// as a change.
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

/// Center of a frame; `None` for a frame with non-positive width or height or a non-finite value.
pub fn frame_center(r: &Rect) -> Option<(f64, f64)> {
    let finite = [r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite());
    (finite && r.w > 0.0 && r.h > 0.0).then(|| (r.x + r.w / 2.0, r.y + r.h / 2.0))
}

// ---------------------------------------------------------------------------------------
// Identity re-check for duplicate labels (recycled table rows)
// ---------------------------------------------------------------------------------------

/// What a ref remembers about its element beyond `Identity`.
#[derive(Clone, Debug, PartialEq)]
pub struct Anchor {
    pub identity: Identity,
    pub frame: Option<Rect>,
    /// Position among the parent's `children`; 0 for the root.
    pub index_in_parent: u32,
    /// Number of nodes in the snapshot whose `identity_of` equals this one (itself included), >= 1.
    /// A live read does not know it and reports 0 or 1; only the recorded side is consulted.
    pub duplicates: u32,
    /// The words of a list row's text, which `Identity` does not hold (it leaves values out): in a list that
    /// changed, another row may sit in the same place with the same frame. `None` for anything else.
    pub row_text: Option<String>,
}

/// `Anchor::row_text` of `n`, when it is a text without a name of its own.
pub fn unnamed_text(role: &str, title: &str, desc: &str, value: Option<&str>) -> Option<String> {
    let unnamed = role == "AXStaticText" && title.is_empty() && desc.is_empty();
    value.filter(|_| unnamed).map(str::to_string)
}

/// Whether `n` lies in a list row.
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

/// `Anchor::index_in_parent` of a live element whose position among its parent's kept children could
/// not be found. No recorded anchor has this index, so a duplicate-label recheck never matches.
pub const LIVE_INDEX_MISSING: u32 = u32::MAX;
/// The same when that was not found out: the parent's children could not be read, or the element is another one that was
/// found in its place. No snapshot has that many nodes.
pub const LIVE_INDEX_UNKNOWN: u32 = u32::MAX - 2;

/// Live `index_in_parent`: no parent -> 0 (the root); a parent and `Some(p)` -> `p`; a parent
/// but `None` (the element is not among the parent's live children) -> `LIVE_INDEX_MISSING`. A real
/// position never aliases the sentinel, however large (`Some(usize::MAX)` -> `LIVE_INDEX_MISSING - 1`).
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

/// Selection state from one `AXSelectedTextRange` read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeRead {
    /// Decoded `CFRange::length`.
    Length(isize),
    /// The attribute could not be read: read error, not an `AXValue`, or the CFRange getter failed.
    Unreadable,
}

/// `Length(n)` with `n > 0` -> `Some(true)`; `Length(0)` -> `Some(false)`; a negative length (garbage)
/// or `Unreadable` -> `None`.
pub fn selection_state(r: RangeRead) -> Option<bool> {
    match r {
        RangeRead::Length(n) if n > 0 => Some(true),
        RangeRead::Length(0) => Some(false),
        RangeRead::Length(_) | RangeRead::Unreadable => None,
    }
}

/// Where `words` stand in `value`, in UTF-16 units (what accessibility counts in): the one place, or the one
/// place where they are not a part of a longer word.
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

/// What the search for one menu path item under the current menu level found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuLookup {
    /// An entry with that title exists; `has_submenu` = it holds an `AXMenu` child.
    Found { has_submenu: bool },
    /// The level was read fine and has no such entry.
    Missing,
    /// The last entry is there and greyed out.
    Disabled,
    /// The entries could not be read (raw `AXError`, e.g. CannotComplete -25204).
    ReadFailed(i32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuStep {
    /// Press the entry. `descend`: more path items follow, continue under its menu.
    Press { descend: bool },
    /// Stop with this raw `AXError`, pressing nothing at this step (the caller closes the menus it
    /// opened so far).
    Abort(i32),
}

/// - `ReadFailed(c)` -> `Abort(c)` (the code passes through, last or not).
/// - `Missing` -> `Abort(-25202)` (InvalidUIElement), last or not.
/// - `Found`, not last: with a submenu -> `Press { descend: true }`; a leaf -> `Abort(-25201)`
///   (IllegalArgument): a leaf in the middle of a path is pressed never.
/// - `Found`, last -> `Press { descend: false }` (a last item that has a submenu just opens it).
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

/// Menu titles match ignoring case and surrounding space; a trailing ellipsis is optional.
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

/// Identity must be equal, and the words of a list row's text. When the recorded anchor had duplicates (`duplicates > 1`) the element is
/// also required to sit in the same place: equal `index_in_parent`, and (when both frames are known)
/// origin and size each within `ANCHOR_FRAME_TOLERANCE_PX`. A unique identity ignores index and frame
/// (the element may have scrolled).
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

// ---------------------------------------------------------------------------------------
// Typing: echo comparison, paced driver, delivery
// ---------------------------------------------------------------------------------------

/// What an editor rewrites while text is typed, folded away before the echo comparison: NBSP is a
/// space, smart quotes and dashes are their ASCII forms, zero-width characters show nothing.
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

/// True when `after` is `before` with `typed` inserted at one position (anywhere), comparing after
/// NFC normalisation and `echo_fold`. A typed text that folds to nothing proves nothing, so it never
/// matches. Linear-ish in the value length (a 50k char value must not be quadratic).
pub fn echo_matches(before: &str, after: &str, typed: &str) -> bool {
    let before = echo_folded(before);
    let after = echo_folded(after);
    let typed = echo_folded(typed);
    let (b, a, t) = (before.as_bytes(), after.as_bytes(), typed.as_bytes());
    if t.is_empty() || a.len() != b.len() + t.len() {
        return false;
    }
    // An insertion at `p` keeps `before[..p]` as a prefix and `before[p..]` as a suffix of `after`, so
    // `p` lies between "the rest of `before` is a common suffix" and "the common prefix ends".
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
    /// Longest wait for one chunk's echo.
    pub echo_timeout_ms: u64,
    /// Sleep between two read-backs while waiting.
    pub poll_ms: u64,
    /// Sleep between chunks when the value cannot be read (no echo to pace on).
    pub blind_gap_ms: u64,
}

impl Default for Pacing {
    /// 400 ms / 20 ms / 40 ms.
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
    /// Select all (Cmd+A), before a replace. Default: cannot post.
    fn post_select_all(&mut self) -> Result<(), PostErr> {
        Err(PostErr)
    }
    /// Delete the selection (key 51), clearing the field before a replace. Default: cannot post.
    fn post_delete_selection(&mut self) -> Result<(), PostErr> {
        Err(PostErr)
    }
    fn post_text(&mut self, chunk: &str) -> Result<(), PostErr>;
    fn read_value(&mut self) -> Option<String>;
    fn sleep_ms(&mut self, ms: u64);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypingOutcome {
    /// Every chunk was echoed (and at least one was typed).
    Echoed,
    /// The value is unreadable: chunks were sent paced by `blind_gap_ms`, no evidence.
    Blind,
    /// Chunk `chunk` (0-based) was not echoed in time or the echo differs. The remaining chunks are not sent.
    EchoMismatch {
        chunk: usize,
    },
    Aborted(RefuseReason),
    PostFailed,
    /// Stopped with the selection deleted and nothing typed.
    DeletedOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypingReport {
    /// Text chunks successfully posted (collapse steps do not count).
    pub sent_chunks: usize,
    pub outcome: TypingOutcome,
}

/// Echo-paced typing. Reads the value once first: `None` selects blind mode. Before every post
/// `may_continue` is consulted. In echo mode a chunk is posted only after the previous chunk's echo
/// was seen (`echo_matches(prev, now, chunk)`), polling `read_value` every `poll_ms` for up to
/// `echo_timeout_ms` (total sleep). `Collapse` posts `post_collapse` and is not echo-compared.
/// `SelectAll` and `DeleteSelection` post and are not echo-compared; after `DeleteSelection` the
/// value is re-read, so the first chunk's echo compares against the post-delete value.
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
        // In blind mode the gap goes before every chunk but the first; the check comes after it so it
        // is as late as possible.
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
                // The field is cleared now: the first chunk's echo must compare against this
                // value, not the pre-delete one.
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

/// Echoed -> (Sent, Verified); Blind -> (Sent, NoEvidence); EchoMismatch -> (SentUncertain, NoEvidence);
/// Aborted(r) -> `Refused(r)` when nothing was sent else SentUncertain; PostFailed -> `NotPerformed(ApiDisabled)`
/// when nothing was sent else SentUncertain; DeletedOnly -> SentUncertain (all NoEvidence).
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

// ---------------------------------------------------------------------------------------
// Verification from observed outcomes
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Observed {
    pub value_before: Option<String>,
    pub value_after: Option<String>,
    /// Desktop events seen since the act was issued.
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

/// What a log line calls the event.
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

/// - `SetValue(t)`: Verified iff `value_after` is `Some` and equals `t` (NFC).
/// - `TypeText(t)`: Verified iff both values are known and `echo_matches(before, after, t)`.
/// - `ShowMenu`: Verified iff a `MenuOpened` on `pid`.
/// - `Raise`: Verified iff `Focus` or `AppActivated` on `pid`.
/// - `OpenApp`: Verified iff an `AppActivated` on any pid.
/// - `OpenUrl`: like `OpenApp` (the browser coming to the front).
/// - everything else (`Press`, `Key`, `Scroll`, `MenuPath`, `ClickAt`, `DragAt`): Verified iff any of Value, Focus,
///   WindowCreated, WindowClosed, MenuOpened, MenuClosed, Layout, SelectedText on `pid`
///   (`AppActivated` alone is not evidence). Otherwise `NoEvidence`.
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
        // They read back what they did (`type_over`, `select_text`).
        Action::TypeOver { .. } | Action::SelectText(_) => false,
        Action::ShowMenu => on_pid(&|e| matches!(e, DeskEvent::MenuOpened { .. })),
        Action::Raise => {
            on_pid(&|e| matches!(e, DeskEvent::Focus { .. } | DeskEvent::AppActivated { .. }))
        }
        // `screencapture` reported success only after the file existed.
        Action::Screenshot { .. } => true,
        // Nothing was pressed: there is nothing to wait for. The pointer was moved or the move was refused.
        Action::Hover { .. } | Action::Release(_) => true,
        Action::OpenApp(_) | Action::OpenUrl(_) => o
            .events
            .iter()
            .any(|e| matches!(e, DeskEvent::AppActivated { .. })),
        // `spotlight` looks for its own evidence after the return (`spotlight`); this is the same test.
        Action::Spotlight(_) => spotlight_evidence(&o.events),
        // A key can open another process's window (cmd+space shows Spotlight) or switch the app
        // (cmd+tab): another process's activation, or a window appearing in any process, is its evidence
        // too. The action's own app being activated is not: Atlas's own `activate_if_behind` emits it.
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

// ---------------------------------------------------------------------------------------
// The injectable OS seam and the orchestrator
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct LiveTarget {
    pub facts: TargetFacts,
    pub anchor: Anchor,
}

/// Who receives typed keys once the app's focus stands for the planner's target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyReceiver {
    /// The target element itself (the focus is that element).
    Target,
    /// The app's focused element: the focus matched by containment (the target is a paragraph inside
    /// the focused editable, or the focus sits inside the target).
    Focused,
}

/// The macOS UI a person clicks while working in an app, although another process draws it: the Dock,
/// Control Centre and the menu bar extras, notifications, Spotlight's results, Mission Control, the open and
/// save panels. Password and permission dialogs (`SecurityAgent`, `UserNotificationCenter`,
/// `universalAccessAuthWarn`, the login window) are not here: only the user answers those.
pub const SYSTEM_UI_BUNDLES: [&str; 7] = [
    "com.apple.dock",
    "com.apple.controlcenter",
    "com.apple.systemuiserver",
    "com.apple.notificationcenterui",
    "com.apple.Spotlight",
    "com.apple.WindowManager",
    "com.apple.appkit.xpc.openAndSavePanelService",
];

/// What holds the keyboard inside the focused app. A subrole that cannot be read is `false`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyboardIn {
    /// The focused element is a search field.
    pub search_field: bool,
    /// Its window is a system dialog.
    pub system_dialog: bool,
}

/// Is a window of the app `bundle` on window layer `layer` Spotlight's search panel, with the keyboard in it?
/// From macOS 27 the Siri AI app (`com.apple.campo`) draws the panel, floating above the apps. Its other windows
/// are chats, and a query typed there would be sent: the panel can be on screen while a chat has the keyboard,
/// so the focus must be in the panel's own search field.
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
    /// Its title and description, and those of the elements it is in: what a press on it would do.
    pub labels: Vec<String>,
}

/// What a look at the app's tree while an act is waited for says (`ActOs::ax_look`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeLook {
    Same,
    /// Its digest: two equal ones in a row are a change that is over.
    Changed(u64),
    /// The app did not answer, or not in time.
    Unknown,
}

/// A selected part of a text: its place in UTF-16 units and its words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextSelection {
    pub at: usize,
    pub len: usize,
    pub text: String,
}

/// The OS, as the actuator sees it. AX codes are raw `AXError` values (0 = success). `NodeId`s refer
/// to the snapshot the action was resolved against.
pub trait ActOs {
    fn own_pid(&self) -> i32;
    /// The pid this OS handle was snapshotted for. `actuate` refuses `StaleRef` when
    /// `a.pid != bound_pid()`, after the own-process check and before anything is read or done.
    fn bound_pid(&self) -> i32;
    /// Is the element behind `n` the app's focused element right now (`CFEqual` of
    /// `AXFocusedUIElement` and the element)? `Err` = the focus could not be determined.
    fn focus_is(&self, n: NodeId) -> Result<bool, ReadErr>;
    /// Epoch and kill switch, atomically re-read on every call.
    fn may_continue(&self) -> Result<(), RefuseReason>;
    /// What is held down through this handle and the others of its desk, and `may_continue` for it. `None`: nothing can
    /// be held.
    fn holds(&self) -> Option<(&Holds, Gate)> {
        None
    }
    fn read_target(&self, n: NodeId) -> Result<LiveTarget, ReadErr>;
    fn secure_focus(&self, pid: i32) -> bool;
    fn window_frame(&self, pid: i32) -> Option<Rect>;
    /// Pid owning the topmost accessibility element at the point.
    fn element_pid_at(&self, x: f64, y: f64) -> Option<i32>;
    /// The system's own UI at the point (`SYSTEM_UI_BUNDLES`), read now. `None`: another app's, or cannot be
    /// told.
    fn system_ui_at(&self, _x: f64, _y: f64) -> Option<SystemUi> {
        None
    }
    fn ax_press(&self, n: NodeId) -> i32;
    fn ax_show_menu(&self, n: NodeId) -> i32;
    /// Is a menu of the element open now (`None`: of the app's menu bar)?
    fn menu_open(&self, _n: Option<NodeId>) -> bool {
        false
    }
    /// Asks that menu to close (`AXCancel`); an AX code.
    fn ax_cancel_menu(&self, _n: Option<NodeId>) -> i32 {
        AX_INVALID_UI_ELEMENT
    }
    fn ax_raise(&self, pid: i32, n: Option<NodeId>) -> i32;
    fn ax_set_value(&self, n: NodeId, text: &str) -> i32;
    fn ax_focus(&self, n: NodeId) -> i32;
    fn ax_menu_path(&self, pid: i32, items: &[String]) -> i32;
    fn read_value(&self, n: NodeId) -> Option<String>;
    /// The parts of the date or time field that `n` is, or is a part of, as they stand in it. The `part_*` and
    /// `field_*` calls are about the field that was asked for last.
    fn field_parts(&self, _n: NodeId) -> Vec<FieldPart> {
        Vec::new()
    }
    /// Gives a part the keyboard: an AX code.
    fn part_focus(&self, _part: usize) -> i32 {
        -25205
    }
    fn part_focused(&self, _part: usize) -> bool {
        false
    }
    fn part_set(&self, _part: usize, _value: &str) -> i32 {
        -25205
    }
    /// All that a part says it shows, words first; a number that stands for "empty" may be among it.
    fn part_reads(&self, _part: usize) -> Vec<String> {
        Vec::new()
    }
    /// What has the keyboard is the field as a whole.
    fn field_focused(&self) -> bool {
        false
    }
    /// What the field as a whole says it holds.
    fn field_reads(&self) -> Vec<String> {
        Vec::new()
    }
    /// The order in which the region of this Mac writes a date.
    fn date_order(&self) -> [Unit; 3] {
        [Unit::Month, Unit::Day, Unit::Year]
    }
    /// What a field shows after this act, for who asked for it.
    fn tell_shown(&self, _shows: &str) {}
    fn post(&self, pid: i32, ev: &SyntheticEvent) -> Result<(), PostErr>;
    fn open_app(&self, argv: &[String]) -> Result<(), i32>;
    fn drain_events(&self) -> Vec<DeskEvent>;
    fn sleep_ms(&self, ms: u64);
    /// Did the app's accessibility tree change since the snapshot this handle is bound to? A fresh
    /// read compared with the bound one; `None` when it cannot be told. This is the evidence of a
    /// coordinate click, which names no element whose own value could be read back.
    fn ax_changed(&self) -> Option<bool> {
        None
    }
    /// The app's tree now against the bound snapshot (`ax_changed`), read within about `_within_ms`.
    fn ax_look(&self, _within_ms: u64) -> TreeLook {
        match self.ax_changed() {
            Some(true) => TreeLook::Changed(0),
            Some(false) => TreeLook::Same,
            None => TreeLook::Unknown,
        }
    }
    /// Does the app answer one short read now? Asked after a look at its tree that ran out of time: an app that is
    /// stuck would only cost a long look more, and a tree cut off by it is no evidence.
    fn answers(&self) -> bool {
        true
    }
    /// What one look at the tree costs, as far as it is known.
    fn tree_read_ms(&self) -> u64 {
        0
    }
    /// Does the focused text have a non-empty selection (`AXSelectedTextRange` read now)? `None` when
    /// it cannot be read. Asked only after the element was focused and only when the snapshot-time
    /// read of the target said `None`.
    fn has_selection(&self, _n: NodeId) -> Option<bool> {
        None
    }
    /// Selects `len` UTF-16 units of the element's text from `at` on (`AXSelectedTextRange`); an AX code.
    fn select_range(&self, _n: NodeId, _at: usize, _len: usize) -> i32 {
        AX_INVALID_UI_ELEMENT
    }
    /// What is selected in the element's text now: start and length in UTF-16 units.
    fn selected_range(&self, _n: NodeId) -> Option<(usize, usize)> {
        None
    }
    /// What is selected in the app's focused element, read now (`len` 0: nothing). `None`: it cannot be read.
    fn focused_selection(&self) -> Option<TextSelection> {
        None
    }
    /// Pid of the frontmost app; `None` when it cannot be told.
    fn frontmost_pid(&self) -> Option<i32> {
        None
    }
    /// Milliseconds on a monotonic clock, for the wall-clock bound of the focus waits (a slow AX read
    /// costs time the summed sleeps do not see).
    fn now_ms(&self) -> u64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis() as u64
    }
    /// Who receives the keys once the focus stands for `n`: `n` itself, or (the focus matched by
    /// containment) the app's focused element. Asked after the focus is confirmed.
    fn key_receiver(&self, _n: NodeId) -> KeyReceiver {
        KeyReceiver::Target
    }
    /// Does the app's focused element have a non-empty selection (read now)? `None`: unreadable.
    fn focused_has_selection(&self) -> Option<bool> {
        None
    }
    /// The value of the app's focused element, read now.
    fn read_focused_value(&self) -> Option<String> {
        None
    }
    /// Does the app's focused element take typed text (a text role, or a settable, unpressable element
    /// of a non-range role)? Asked when the keys go to the focused element (`KeyReceiver::Focused`):
    /// `focus_matches` vetted the target and the focused element's editability, but a button inside an
    /// editable would still get a typed space as a press. Default false: fail closed.
    fn focused_takes_text(&self) -> bool {
        false
    }
    /// Is the topmost accessibility element at the point `n` or inside it? `None`: cannot be told
    /// (the click fallback then relies on the pid-level guard alone).
    fn hit_within(&self, _x: f64, _y: f64, _n: NodeId) -> Option<bool> {
        None
    }
    /// Does the keyboard focus of the app lie in an open or save panel? The panel runs in a process of its
    /// own, so an event posted to the app's pid never reaches it. Default: no.
    fn in_file_panel(&self, _pid: i32) -> bool {
        false
    }
    /// Brings the app to the front (its window becomes key); an AX-style code, 0 = asked. Best effort:
    /// the callers go on whatever it answers.
    fn activate(&self, _pid: i32) -> i32 {
        0
    }
    /// Is Spotlight's search UI up on screen (and so the one that gets the keys) right now? Default false:
    /// a `spotlight` act then types nothing.
    fn spotlight_up(&self) -> bool {
        false
    }
    /// A key or text event through the HID tap, the global input stream: it reaches whatever has the
    /// keyboard, not a pid (`post` is `CGEventPostToPid`). Only `Key` and `Unicode` events. Default: refused.
    fn post_hid(&self, _ev: &SyntheticEvent) -> Result<(), PostErr> {
        Err(PostErr)
    }
    /// The pointer the act moved stays where it is: nothing puts it back (a hover that rests on a menu).
    /// Called once, after the move. Default: nothing to forget.
    fn keep_pointer(&self) {}
}

/// Typing and keys go to the app that has the keyboard focus, which Atlas's own HUD or another app
/// may hold: bring the target app to the front unless it already is. Best effort (the result is not
/// looked at: a failed activation shows up as a focus that never lands or a key that does nothing).
/// The kill switch is asked right before (the callers' own checks come earlier, and the secure-focus
/// guard and every static refusal have passed); `Err` is that refusal. Activation takes time, so the
/// callers ask `may_continue` again before the next act (`ax_focus`, the key event): a kill that lands
/// inside it must stop the act before anything is focused or posted. A refused act never reaches
/// this function, so it never activates anything.
fn activate_if_behind(os: &dyn ActOs, pid: i32) -> Result<(), RefuseReason> {
    os.may_continue()?;
    if os.frontmost_pid() != Some(pid) {
        let code = os.activate(pid);
        crate::atlas::logfile::line(&format!("[atlas-act] pid {pid} activate code {code}"));
    }
    Ok(())
}

/// Most `AXParent` steps between a focused element and the target when one stands in for the other.
pub const FOCUS_PARENT_STEPS: usize = 25;

/// The element tree the focus match walks; `mac/act.rs` answers it with CFEqual / `AXParent` /
/// `AXRole` / editability, the tests with an index tree.
pub trait FocusTree {
    type El;
    /// Same element (CFEqual).
    fn same(&self, a: &Self::El, b: &Self::El) -> bool;
    fn parent(&self, el: &Self::El) -> Option<Self::El>;
    fn role(&self, el: &Self::El) -> String;
    fn is_editable(&self, el: &Self::El) -> bool;
}

/// Is `el` at most `FOCUS_PARENT_STEPS` parent steps below `ancestor`? A broken or cyclic chain ends
/// at the step limit.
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

/// Does the app's focus stand for the target? Chromium reports the focus on an element inside a text
/// box (or on the box when the planner named a child), so beside the same element this accepts a
/// focus inside the target (only when the target is itself an editable: a link or button inside a
/// plain group, row or list is not a text box, and Enter on it follows the link), and a target inside
/// a focused editable. A web area or window is never accepted as either side, nor is a non-editable
/// ancestor as the focus: keys sent while those have the focus trigger page shortcuts instead of
/// typing. An unreadable role or editability reads as "no" and so fails closed.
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

/// A final delivery with no evidence to look for (nothing was sent, or the typing report already
/// decided).
fn unsent(delivery: Delivery) -> Actuation {
    Actuation {
        delivery,
        verify: VerifyOutcome::NoEvidence,
    }
}

/// `TypeIo` over the OS seam, for one element of one process.
struct OsTypeIo<'a> {
    os: &'a dyn ActOs,
    pid: i32,
    node: NodeId,
    /// Who the keys reach: the target, or (focus matched by containment) the app's focused element,
    /// whose value is then the echo to read.
    receiver: KeyReceiver,
    /// Some event of an earlier chunk was posted, then a later one was refused.
    partial: bool,
    /// `in_file_panel`, read before each check (`may_continue`): it takes time, so never after it.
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

    /// Puts the caret at the end of the text: Cmd+Down (`moveToEndOfDocument:`) in every box, one line
    /// or many, Cocoa or Chromium. End would be `scrollToEndOfDocument:` on macOS, which leaves the
    /// caret where it is, and Cmd+Right ends only the current line.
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

    /// Typed text goes to whatever the app focuses, so the target must still be that element and the
    /// focus must not be a secure field. A focus that cannot be read counts as "not the target".
    /// The secure check comes first: a password field outranks every other reason.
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
        // One chunk can span several events' worth of UTF-16 units; the focus is re-checked before
        // every piece (the first piece was covered by `may_continue`).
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

/// What `observe` learned from its looks at the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TreeEnd {
    /// It changed and came to rest.
    AtRest,
    /// The last look got no answer in time.
    Late,
    Open,
}

/// How long `observe` waits for evidence of this act: a key, a scroll and a menu path show their effect
/// later (Spotlight opening, a page scrolling, a menu bar item) than a click or a press.
fn verify_wait_ms(action: &Action) -> u64 {
    match action {
        Action::Key(_) | Action::Scroll { .. } | Action::ScrollBy { .. } | Action::MenuPath(_) => {
            SLOW_VERIFY_WAIT_MS
        }
        _ => VERIFY_WAIT_MS,
    }
}

/// How long the changed tree must stay the same to end the wait of `action` early; `None`: it is not looked at
/// before the limit. One more look for a press (a dialog that still moves is not there yet); longer when the
/// real pointer went there (`by_pointer`), since what shows only while it is over an element is no change, and
/// for a scroll, whose page rests between two steps.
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

/// What `o` verified `action` by, for the log: each kind of event that is evidence by itself, in the order they
/// came, or `read_back` for a value, or `none` for an act that needs no evidence.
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

/// Why an act was held for proven (codes only). Of a press also how it went: the pointer's own passing makes events.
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

/// Waits for evidence of a delivered act: drains events (and re-reads the value for `SetValue`)
/// until `verify_effect` is satisfied, the changed tree came to rest (`tree_rest_ms`) or
/// `limit` ran out. A look at the tree that would not fit into the limit is not begun, and one that takes longer
/// than what is left of it tells nothing.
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

/// A delivery that may have landed is observed for evidence; one that did not has none.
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
            // A click at a point names no element to read back, and many apps (web views above all)
            // emit no AX notification for it: any change of the tree since the snapshot counts. So it
            // does for a press, a menu, a menu path or a key: in an app whose observer did not attach
            // (a terminal, Calculator) none of them has an event, and every `done` after them would be
            // refused as unverified, costing a ~3.5 s replan. Typing has its own read-back and is left
            // out.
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
            Actuation { delivery, verify }
        }
        Delivery::Refused(_) | Delivery::NotPerformed(_) => unsent(delivery),
    }
}

fn guard(os: &dyn ActOs, pid: i32, cover: Cover) -> Result<(), RefuseReason> {
    raw_guard(&RawGuard {
        target_pid: pid,
        secure_focus: os.secure_focus(pid),
        cover,
    })
}

/// A menu that was asked to close is given this long.
const MENU_CLOSE_MS: u64 = 100;

/// Closes the menu the element `n` opened (`None`: one of the menu bar), if it is still open. The escape key goes out only while that menu is
/// seen to be open (without one it would close a dialog or clear a calculator), and never into another app.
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

/// After a menu item was pressed, before anything else is sent.
const MENU_CHOICE_MS: u64 = 300;

/// After a command key in an open or save panel, before anything else is sent.
const FILE_PANEL_SETTLE_MS: u64 = 600;

/// Would the keyboard's keys reach a panel of the app? Not with another app in front, and not while
/// Spotlight is up, which takes the keys without being in front.
fn keyboard_reaches(os: &dyn ActOs, pid: i32) -> bool {
    let reaches = os.frontmost_pid() == Some(pid) && !os.spotlight_up();
    if !reaches {
        crate::atlas::logfile::line(&format!(
            "[atlas-act] pid {pid} panel key refused: the keyboard is elsewhere"
        ));
    }
    reaches
}

/// One event of typed text: to the app, or (`panel`) to the keyboard when an open or save panel has the
/// focus.
fn post_typed(os: &dyn ActOs, pid: i32, panel: bool, ev: &SyntheticEvent) -> Result<(), PostErr> {
    if !panel {
        return os.post(pid, ev);
    }
    if !keyboard_reaches(os, pid) {
        return Err(PostErr);
    }
    os.post_hid(ev)
}

/// Posts a key down and up; a refused first event sent nothing, a refused second one is uncertain.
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

/// cmd+tab and cmd+shift+tab: the app switcher must see the app in front now, so the target is not
/// activated before them (it would bounce the switch back).
fn is_app_switcher(k: &KeyCombo) -> bool {
    k.cmd && !k.opt && !k.ctrl && k.key.eq_ignore_ascii_case("tab")
}

/// Modifier virtual key codes and their flag bits, in the posting order (cmd, shift, opt, ctrl).
const MODIFIER_KEYS: [(u16, u64); 4] = [
    (55, FLAG_COMMAND),
    (56, FLAG_SHIFT),
    (58, FLAG_OPTION),
    (59, FLAG_CONTROL),
];

/// A system shortcut as a real keyboard would type it, all through the HID tap: modifier downs (each with
/// the flags so far), the key down and up, then the modifier ups in reverse. A refused first event sent
/// nothing; a later refusal stops the downs but still releases every modifier that went down (best effort,
/// none may stay held) and is uncertain.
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

/// The wheel delta (lines) for `dy` pages, down positive: the CG wheel delta is positive when the
/// content moves down (the view scrolls up), so the sign flips. `dy` is clamped before the multiply
/// (`i32::MIN` has no negation), the result to `MAX_WHEEL_LINES`.
fn wheel_lines(dy: i32) -> i32 {
    let pages = dy.clamp(-MAX_WHEEL_LINES, MAX_WHEEL_LINES);
    (-pages * LINES_PER_PAGE).clamp(-MAX_WHEEL_LINES, MAX_WHEEL_LINES)
}

/// Where a scroll goes, once it may: `at`, else the target element's middle, else the window's.
fn scroll_point(
    os: &dyn ActOs,
    a: &ResolvedAction,
    target: Option<&TargetFacts>,
    at: Option<(f64, f64)>,
) -> Result<(f64, f64), RefuseReason> {
    // A scroll aimed at an element goes to that element's frame; one with no usable frame is refused
    // instead of landing in the window center. Only a target-less scroll uses the window.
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

/// The real pointer moves onto the point, rests `SETTLE_MS`, the wheel turns
/// through the HID tap (Chrome ignores a pid-posted wheel event), and the pointer is put back whatever
/// happened. A kill between the move and the wheel scrolls nothing. `wheel` is the wheel event.
fn hid_scroll(os: &dyn ActOs, pid: i32, at: (f64, f64), wheel: RawEvent) -> Delivery {
    let ptr = Ptr { os, pid, flags: 0 };
    if ptr.send(MouseKind::Move, at, MouseButton::Left, 0).is_err() {
        // The move may have taken effect before the OS reported the failure.
        ptr.restore();
        return not_performed(AxErr::ApiDisabled);
    }
    os.sleep_ms(SETTLE_MS);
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

/// Pause between the clicks of a double click (the second must come inside the system's double-click
/// interval, which is far longer).
const MULTI_CLICK_GAP_MS: u64 = 60;
/// After the real pointer was moved onto the target and before the button goes down, and between a press and its
/// release.
const SETTLE_MS: u64 = 15;

/// An app follows a drag by the movements it is told of, and AppKit merges those that wait for it, as web pages do
/// until their next frame. So one step for each refresh of the screen: every 16.7 ms at 60 Hz, which most displays
/// have (a faster one shows every step too). Closer together they would be lost, further apart only takes longer.
pub const DRAG_STEP_MS: u64 = 17;
/// Longest step, in points: about the width of a file's icon or of a narrow column, so that the thing that the drop is
/// for, and what lies on the way, sees the pointer come in.
pub const DRAG_STRIDE: f64 = 50.0;
/// Fewest steps, also over a short way: the first ones take the pointer past the distance from which on it is a drag
/// and no click, the app gets its drag going, and there is still one that arrives.
pub const DRAG_STEPS_MIN: u32 = 4;
/// Most steps (0.4 s): beyond 1,200 points the steps grow instead of the time in which the person cannot use the mouse.
pub const DRAG_STEPS_MAX: u32 = 24;
/// A drag rests this long after the press and before the release: Finder and web pages start a
/// drag only when the press was held a moment, and take a drop only where the pointer came to rest.
const DRAG_PICK_MS: u64 = 60;
const DRAG_DROP_MS: u64 = 80;

/// The points a drag goes through after the press at `from`, one every `DRAG_STEP_MS`, the last one exactly `to`. A
/// straight line in even steps: what is drawn with it, or a slider on the way, moves as evenly.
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

/// The mouse events of one pointer action. They go through the HID tap (the apps tried, Chrome, TextEdit and
/// Calculator, ignore mouse events posted to their pid), so the real pointer is moved onto the target and put
/// back afterwards.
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

    /// The real pointer goes back to where the person left it. Best effort.
    fn restore(&self) {
        let _ = self.send(MouseKind::Restore, (0.0, 0.0), MouseButton::Left, 0);
    }
}

/// A refused first event sent nothing; a refused later one may have landed.
fn first_or_uncertain(posted_any: bool) -> Delivery {
    if posted_any {
        Delivery::SentUncertain
    } else {
        not_performed(AxErr::ApiDisabled)
    }
}

/// The point must belong to the target app's own topmost element (a window of another app or Atlas's
/// overlay on top of it refuses), and no secure field may have the focus. The system's own UI over it (the
/// Dock, a menu bar extra, an open or save panel) is what a person would click there, so it counts as the
/// app's, unless its label is one that would have to be confirmed: the screen the action was judged on did
/// not show that label, so nobody was asked.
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

/// `point_guard` without the exception for the system's own UI.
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

/// Waits before the second and third look of `covered_by_other`.
const HIT_RETRY_MS: [u64; 2] = [60, 120];

/// Is something else than `n` on top at the point? Chromium answers the first hit test after a change
/// from its last one (a menu that just opened), so a "no" is asked again before it counts. Only a clear
/// "yes" takes it back, not a look that failed.
fn covered_by_other(os: &dyn ActOs, (x, y): (f64, f64), n: NodeId) -> bool {
    if os.hit_within(x, y, n) != Some(false) {
        return false;
    }
    !HIT_RETRY_MS.into_iter().any(|wait| {
        os.sleep_ms(wait);
        os.hit_within(x, y, n) == Some(true)
    })
}

/// Move (so hover state is right), then `count` x (down, up) at the point.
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
/// A hold with a time is let go by `act`; only if that hangs does the watcher do it, so much later.
const HOLD_GRACE_MS: u64 = 200;

fn hold_key(os: &dyn ActOs, pid: i32, k: &KeyCombo) -> Delivery {
    let Some(code) = key_code(&k.key) else {
        return not_performed(AxErr::IllegalArgument);
    };
    let flags = key_event_flags(k);
    let event = |down| SyntheticEvent::new(RawEvent::Key { code, down, flags });
    // One down, and no repeats as from a keyboard: what was judged is one press of the key.
    let press = [(event(true), event(false))];
    keep_down(os, pid, Held::Key(code), press.into(), k.hold)
}

/// The pointer stays on the point as long as the button is down, and goes back after it.
fn hold_mouse(ptr: &Ptr, at: (f64, f64), how: Hold) -> Delivery {
    let event = |kind, state| ptr.event(kind, at, MouseButton::Left, state);
    let press = vec![
        (event(MouseKind::Move, 0), event(MouseKind::Restore, 0)),
        (event(MouseKind::Down, 1), event(MouseKind::Up, 1)),
    ];
    keep_down(ptr.os, ptr.pid, Held::Mouse, press, how)
}

/// Sends the downs of `press`, each with the event that undoes it, and waits out the time if there is one.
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

/// Lets go of what cannot stay down while `a` is done. Held keys go with other keys and with the mouse, a held button
/// only with keys; everything else, and everything in another app, begins with nothing held.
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

/// How long a hovered point rests before the act reports: menus and tooltips open a moment after the pointer arrives.
const HOVER_REST_MS: u64 = 300;

/// One pointer move and a rest. No button event and no `Restore`: the pointer stays where it was put, or the menu or
/// tooltip it is there to open would close again. The kill switch was asked at the top of `actuate`.
fn hover_at(os: &dyn ActOs, a: &ResolvedAction, at: (f64, f64)) -> Delivery {
    let ptr = Ptr {
        os,
        pid: a.pid,
        flags: 0,
    };
    if ptr.send(MouseKind::Move, at, MouseButton::Left, 0).is_err() {
        return not_performed(AxErr::ApiDisabled);
    }
    // Where the pointer rests is where the person left it from now on: the position saved before the move
    // must not be restored when this act's handle is dropped, which would teleport the pointer later.
    os.keep_pointer();
    os.sleep_ms(HOVER_REST_MS);
    Delivery::Sent
}

/// Down at `from`, along `drag_path`, up at `to`. A kill between the down and the up
/// still releases the button where the pointer is, and the drag is then uncertain.
fn drag_at(os: &dyn ActOs, a: &ResolvedAction, from: (f64, f64), to: (f64, f64)) -> Delivery {
    // Dropped only on the app itself: a drop on the Dock's Trash deletes, one on an app's icon opens.
    if let Err(r) = point_guard(os, a.pid, from).and_then(|()| app_point_guard(os, a.pid, to)) {
        return Delivery::Refused(r);
    }
    // A drag that names what it picks up picks up that, not something lying over it.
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

/// What is remembered between two acts: per pid, when its last key ended with no evidence, and what the newest act
/// selected. Shared by `&` (one per desk, outliving the per-action OS handles); a poisoned lock only loses a
/// speed-up or a selection to type over, so it is read through.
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

    /// What the act before this one selected in the app; whatever comes next, it is that no longer.
    fn take_selected(&self, pid: i32) -> Option<Selected> {
        let mut selected = self.1.lock().unwrap_or_else(|e| e.into_inner());
        selected.take().filter(|(p, _)| *p == pid).map(|(_, s)| s)
    }

    fn selected(&self, pid: i32, s: Option<Selected>) {
        *self.1.lock().unwrap_or_else(|e| e.into_inner()) = s.map(|s| (pid, s));
    }
}

/// What an act selected.
enum Selected {
    Text(TextSelection),
    /// It went into a field, which may select all of its text a moment later. `before`: what was selected until then,
    /// maybe by the person, so it does not count, unless the act selects all in any case (`again`).
    Entered {
        before: Option<TextSelection>,
        again: bool,
    },
}

/// How an act selects text: a word (double click), a line or paragraph (triple click), any part (drag), or from the
/// selection there is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Selects {
    Word,
    Line,
    Drag,
    Extends,
}

impl Selects {
    /// Can it have selected this? A click that brings the focus may bring back what the person had selected.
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

/// Does the act go into a field? With it `again` of `Selected::Entered`: cmd+l in a browser.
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

/// The keys that select when shift is held.
pub fn is_caret_move(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "left", "right", "up", "down", "home", "end", "pageup", "pagedown",
    ]
    .contains(&key.as_str())
}

/// The selection an act made, read when it has come to rest. In doubt none: text that is typed over it is gone.
/// Other words than were selected `before` it (the same words may be the person's own, left or moved by the act),
/// and made longer only from a selection that was Atlas's own (`own`) or empty, in the same text.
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

/// See the module contract. No memory across calls.
pub fn actuate(os: &dyn ActOs, a: &ResolvedAction, anchor: Option<&Anchor>) -> Actuation {
    actuate_with(os, a, anchor, &KeyQuiet::default())
}

/// `actuate` with a memory of apps that showed no evidence for their last key: the next keys to
/// them wait `KEY_QUIET_WAIT_MS` instead of `SLOW_VERIFY_WAIT_MS`. And of what the act before this one selected:
/// `TypeOver` goes over nothing else.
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
    // The OS handle (and the nodes it knows) belongs to one pid; an action for another is stale.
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

/// A key's target is only what had the focus. The app may report a focus that its parent does not list among its
/// children: Font Book does, with a second "Hide Sidebar" button. Among several of its name such an element has no
/// live place to compare, ever; that it still is the focus, by that name and in that frame, says that it is the one.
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

/// The act itself, after the first checks. `own`: what the act before this one selected.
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
    // The planner only went into the field, which did not select all of its text then: an ordinary `type`, which
    // deletes nothing.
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
    // The selection of a text box is often unreadable until it has the focus (Chromium), so typing
    // with an unknown one reads it after focusing; `choose_mechanism` itself still refuses it.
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
    // Every mechanism but `Raise` that is given a node needs it; the facts exist only for a target.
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
    // Global keys, aimed at no app: it has its own kill-switch checks and drains its own events.
    if let Mechanism::Spotlight(query) = &mechanism {
        return spotlight(os, a, query);
    }
    // The kill switch again right before the act: the live read above took time.
    if let Err(r) = os.may_continue() {
        return unsent(Delivery::Refused(r));
    }
    // Events that exist now belong to earlier acts and must not verify this one.
    let _ = os.drain_events();
    // A system-wide key acts on the whole system: the target app's tree says nothing about it.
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
            // A key aimed at an element only reaches it when it is the app's focus; a key without
            // a target goes to whatever the app focuses.
            Ok(()) => match activate_if_behind(os, a.pid) {
                Err(r) => Delivery::Refused(r),
                Ok(()) => match node.map(|n| os.focus_is(n)) {
                    // The activation and the focus read took time: the kill switch right before the key.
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
        // Aimed at the system, not at an element: no focus check. The target app is activated first like
        // a `PostKey`: with Atlas in front, a combo macOS does not claim (ctrl+3 with Desktop switching
        // off) would otherwise land in Atlas's own window, where nothing may act. The app
        // switcher is the exception: activating first would make the switch bounce back to the target.
        Mechanism::GlobalKey(k) => match guard(os, a.pid, Cover::NotApplicable) {
            Ok(()) => {
                let activate = !is_app_switcher(&k);
                let activated = activate && os.frontmost_pid() != Some(a.pid);
                let prepared = if activate {
                    activate_if_behind(os, a.pid)
                } else {
                    Ok(())
                };
                // The activation took time: the kill switch right before the first event.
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
            // The Press fallback on a text box is aimed at the element: another element of the app over the field
            // (a sticky toolbar) refuses, like the type click fallback. So is the right click of a `ShowMenu`, and a
            // click with a held key on `@N`. A coordinate click names no element (`node` is none).
            node,
        ),
        Mechanism::PostDrag { from, to } => drag_at(os, a, from, to),
        Mechanism::PostHover { x, y } => hover_at(os, a, (x, y)),
        Mechanism::OpenUrl(argv) => match os.open_app(&argv) {
            Ok(()) => Delivery::Sent,
            Err(_) => not_performed(AxErr::InvalidUIElement),
        },
        // Typing and `spotlight` returned above; nothing is sent here.
        Mechanism::EchoType { .. } | Mechanism::Spotlight(_) => {
            not_performed(AxErr::IllegalArgument)
        }
        // The platform takes screenshots itself, with no app's act behind them (`MacDesk::perform`).
        Mechanism::Screenshot(_) => not_performed(AxErr::IllegalArgument),
    };
    // What is still down is not waited for: its time runs, and what it does shows when it is let go.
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
