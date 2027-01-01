//! Input-tap decisions, pure and portable; `mac/input_tap.rs` is the CGEventTap callback. The tap is active, not
//! listen-only: listening needs Input Monitoring and Atlas only has Accessibility. It does not see events posted
//! with `CGEventPostToPid` (measured), so Atlas's own input cannot pause Atlas.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::Arc;

use super::actuate::ATLAS_EVENT_TAG;
use super::confirm::ConfirmAnswer;
use super::model::UserInput;
use super::runtime::KEYBOARD_BLIND_REASON;
use super::takeover::{Signal, Takeover, TakeoverCell, ESC_KEYCODE};
use crate::shortcut::{Shortcut, MODIFIERS};

// CGEventType values from CGEventTypes.h.
const LEFT_MOUSE_DOWN: u32 = 1;
const RIGHT_MOUSE_DOWN: u32 = 3;
const MOUSE_MOVED: u32 = 5;
const LEFT_MOUSE_DRAGGED: u32 = 6;
const RIGHT_MOUSE_DRAGGED: u32 = 7;
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const SCROLL_WHEEL: u32 = 22;
const OTHER_MOUSE_DOWN: u32 = 25;
const OTHER_MOUSE_DRAGGED: u32 = 27;
const DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

/// The two disable notices are delivered to a tap whatever its mask says.
pub const TAP_EVENT_MASK: u64 = (1 << LEFT_MOUSE_DOWN)
    | (1 << RIGHT_MOUSE_DOWN)
    | (1 << MOUSE_MOVED)
    | (1 << LEFT_MOUSE_DRAGGED)
    | (1 << RIGHT_MOUSE_DRAGGED)
    | (1 << KEY_DOWN)
    | (1 << KEY_UP)
    | (1 << SCROLL_WHEEL)
    | (1 << OTHER_MOUSE_DOWN)
    | (1 << OTHER_MOUSE_DRAGGED);

/// Disable notices carry no real event, so the callback must not read any field from them.
pub const fn is_disable_notice(kind: u32) -> bool {
    kind == DISABLED_BY_TIMEOUT || kind == DISABLED_BY_USER_INPUT
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapMode {
    ActivePassThrough,
    ListenOnly,
}

pub const TAP_MODE: TapMode = TapMode::ActivePassThrough;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    PassThrough,
    Swallow,
}

pub fn verdict(_a: &TapAction) -> Verdict {
    Verdict::PassThrough
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawTapEvent {
    pub kind: u32,
    pub keycode: i64,
    pub autorepeat: bool,
    pub user_data: i64,
    /// 0 for hardware events.
    pub source_pid: i64,
    pub dx: f64,
    pub dy: f64,
}

impl RawTapEvent {
    pub fn new(kind: u32) -> RawTapEvent {
        RawTapEvent {
            kind,
            keycode: 0,
            autorepeat: false,
            user_data: 0,
            source_pid: 0,
            dx: 0.0,
            dy: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyDetails {
    pub flags: u64,
    pub ch: Option<char>,
}

/// The shortcut that opens the microphone, packed: modifiers, key code, and bit 63 when there is one.
static ASK_KEY: AtomicU64 = AtomicU64::new(0);
const SET: u64 = 1 << 63;

fn packed(shortcut: Option<&Shortcut>) -> u64 {
    shortcut.map_or(0, |s| SET | s.modifiers << 16 | u64::from(s.keycode))
}

/// From now on presses of `shortcut` are for the voice alone.
pub fn set_ask_key(shortcut: Option<&Shortcut>) {
    ASK_KEY.store(packed(shortcut), Ordering::SeqCst);
}

fn is_ask_key(ev: &RawTapEvent, flags: u64, key: u64) -> bool {
    key != 0
        && matches!(ev.kind, KEY_DOWN | KEY_UP)
        && ev.keycode == (key & 0xFFFF) as i64
        // The modifiers may be let go first.
        && (ev.kind == KEY_UP || flags & MODIFIERS == (key & !SET) >> 16)
}

#[cfg(test)]
#[test]
fn only_the_shortcut_itself_is_the_key_to_ask_with() {
    let key = packed(Some(&Shortcut::default()));
    let press = |kind, keycode, flags| {
        let mut ev = RawTapEvent::new(kind);
        ev.keycode = keycode;
        is_ask_key(&ev, flags, key)
    };
    let held = Shortcut::default().modifiers;
    assert!(press(KEY_DOWN, 49, held | 0x1_0000));
    assert!(press(KEY_UP, 49, 0));
    assert!(!press(KEY_DOWN, 49, 0), "a space that is typed");
    assert!(!press(KEY_DOWN, 53, held), "Esc always counts");
    assert!(!press(LEFT_MOUSE_DOWN, 49, held));
    assert!(!is_ask_key(&RawTapEvent::new(KEY_DOWN), 0, packed(None)));
}

const KEY_RETURN: u16 = 36;
const KEY_KEYPAD_ENTER: u16 = 76;
/// Shift, Control, Option, Command, Fn. Caps lock and the numeric pad bits are not modifiers.
const MODIFIER_FLAGS: u64 = 0x2_0000 | 0x4_0000 | 0x8_0000 | 0x10_0000 | 0x80_0000;

/// Only deliberate keys answer a confirmation: `y` and `n` are ordinary typing.
pub fn confirm_key_answer(code: u16, _ch: Option<char>, flags: u64) -> Option<ConfirmAnswer> {
    if flags & MODIFIER_FLAGS != 0 {
        return None;
    }
    match code {
        KEY_RETURN | KEY_KEYPAD_ENTER => Some(ConfirmAnswer::Once),
        ESC_KEYCODE => Some(ConfirmAnswer::Deny),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GenState {
    Fresh,
    Answered,
    TypedOver,
}

/// A fixed array: no allocation on the event path.
const HELD_KEYS: usize = 4;
const NO_KEY: i64 = -1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TapAction {
    Forward(UserInput),
    /// The OS disabled the tap: call `CGEventTapEnable(tap, true)` and then `TapCore::reenabled`.
    Reenable,
    Ignore,
}

#[derive(Clone, Debug)]
pub struct TapCore {
    own_pid: i32,
    blind: bool,
}

impl TapCore {
    pub fn new(own_pid: i32) -> TapCore {
        TapCore {
            own_pid,
            blind: false,
        }
    }

    pub fn handle(&mut self, ev: &RawTapEvent) -> TapAction {
        if is_disable_notice(ev.kind) {
            self.blind = true;
            return TapAction::Reenable;
        }
        if self.own_pid > 0 && ev.source_pid == i64::from(self.own_pid) {
            return TapAction::Ignore;
        }
        let tagged = ev.user_data == ATLAS_EVENT_TAG;
        match ev.kind {
            KEY_DOWN | KEY_UP => {
                let Ok(code) = u16::try_from(ev.keycode) else {
                    return TapAction::Ignore;
                };
                let down = ev.kind == KEY_DOWN;
                // Holding Esc must not look like Esc-Esc.
                if down && ev.autorepeat && code == ESC_KEYCODE {
                    return TapAction::Ignore;
                }
                TapAction::Forward(UserInput::Key { code, down, tagged })
            }
            MOUSE_MOVED | LEFT_MOUSE_DRAGGED | RIGHT_MOUSE_DRAGGED | OTHER_MOUSE_DRAGGED => {
                TapAction::Forward(UserInput::MouseMove {
                    dx: ev.dx,
                    dy: ev.dy,
                    tagged,
                })
            }
            // The wheel is user input like a click; the actuator's own scroll arrives tagged and
            // so never pauses.
            LEFT_MOUSE_DOWN | RIGHT_MOUSE_DOWN | OTHER_MOUSE_DOWN | SCROLL_WHEEL => {
                TapAction::Forward(UserInput::Click { tagged })
            }
            _ => TapAction::Ignore,
        }
    }

    /// The tap was disabled and has not been confirmed enabled again: user input is invisible, so
    /// nothing may act on the desktop (the executor treats this like a pause).
    pub fn is_blind(&self) -> bool {
        self.blind
    }

    pub fn reenabled(&mut self) {
        self.blind = false;
    }
}

/// Takeover decisions are made inside the tap callback: the runtime must never depend on a lossy queue.
#[derive(Debug)]
pub struct TapBrain {
    core: TapCore,
    takeover: Takeover,
    cell: Arc<TakeoverCell>,
    signals: SyncSender<Signal>,
    dropped: AtomicU64,
    held: [i64; HELD_KEYS],
    seen_gen: Option<u64>,
    gen_state: GenState,
}

impl TapBrain {
    pub fn new(own_pid: i32, cell: Arc<TakeoverCell>, signals: SyncSender<Signal>) -> TapBrain {
        TapBrain {
            core: TapCore::new(own_pid),
            takeover: Takeover::default(),
            cell,
            signals,
            dropped: AtomicU64::new(0),
            held: [NO_KEY; HELD_KEYS],
            seen_gen: None,
            gen_state: GenState::Fresh,
        }
    }

    pub fn on_event(&mut self, ev: &RawTapEvent, ts_ms: u64) -> Verdict {
        self.on_key_event(ev, KeyDetails::default(), ts_ms)
    }

    pub fn on_key_event(&mut self, ev: &RawTapEvent, details: KeyDetails, ts_ms: u64) -> Verdict {
        self.follow_cell_reset();
        // With nothing in flight or queued the user's input pauses nothing.
        self.takeover.set_idle(self.cell.idle());
        if is_ask_key(ev, details.flags, ASK_KEY.load(Ordering::SeqCst)) {
            // To speak to Atlas is not to take over, and not to type over a question either.
            return Verdict::PassThrough;
        }
        let action = self.core.handle(ev);
        match action {
            TapAction::Forward(input) => {
                // The user's own hands make any pause theirs, however it began.
                if self.cell.pause_from_notice() && counts_as_user_input(&input) {
                    self.cell.set_pause_from_notice(false);
                }
                let signal = self.takeover.on_input(input, ts_ms);
                self.publish(signal, ts_ms);
            }
            // Events may have been lost (the user reaching for Esc), so the notice counts as a click and pauses.
            TapAction::Reenable => {
                let signal = self
                    .takeover
                    .on_input(UserInput::Click { tagged: false }, ts_ms);
                // The system paused, not the user: marked BEFORE the pause is published, so the
                // runtime that reads the pause finds the mark.
                if signal == Some(Signal::Pause) {
                    self.cell.set_pause_from_notice(true);
                }
                self.publish(signal, ts_ms);
            }
            TapAction::Ignore => {}
        }
        if self.swallows(ev, details) {
            Verdict::Swallow
        } else {
            verdict(&action)
        }
    }

    fn swallows(&mut self, ev: &RawTapEvent, details: KeyDetails) -> bool {
        let user_event = ev.user_data != ATLAS_EVENT_TAG
            && !(self.core.own_pid > 0 && ev.source_pid == i64::from(self.core.own_pid));
        // A click into some app is the user moving on: a Return that follows is not for the confirmation.
        if user_event
            && matches!(
                ev.kind,
                LEFT_MOUSE_DOWN | RIGHT_MOUSE_DOWN | OTHER_MOUSE_DOWN
            )
        {
            if self.observe_generation().is_some() && self.gen_state == GenState::Fresh {
                self.gen_state = GenState::TypedOver;
            }
            return false;
        }
        if !(user_event && matches!(ev.kind, KEY_DOWN | KEY_UP)) {
            return false;
        }
        // A key whose press was swallowed keeps being the tap's until its release, so the app never
        // sees half a keystroke (a held Return must not reach it after the runtime approved).
        if ev.kind == KEY_UP {
            return self.release_held(ev.keycode);
        }
        // An autorepeat is never an answer and never counts as typing: it is the held key's own.
        if ev.autorepeat {
            return self.is_held(ev.keycode);
        }
        // A fresh press of a key still recorded as held: its release was lost, so it is no longer held.
        self.release_held(ev.keycode);

        let Some(generation) = self.observe_generation() else {
            return false;
        };
        // Only the first key the user pressed after the confirmation appeared may answer it, and not
        // while Atlas itself is in front.
        let answer = match u16::try_from(ev.keycode) {
            Ok(code) if self.gen_state == GenState::Fresh && !self.cell.own_app_frontmost() => {
                confirm_key_answer(code, details.ch, details.flags)
            }
            _ => None,
        };
        match answer {
            Some(answer) => {
                self.cell.post_confirm_answer(generation, answer);
                self.gen_state = GenState::Answered;
                self.hold(ev.keycode);
                true
            }
            None => {
                if self.gen_state == GenState::Fresh {
                    self.gen_state = GenState::TypedOver;
                }
                false
            }
        }
    }

    /// A generation over which the frontmost app has changed is typed over.
    fn observe_generation(&mut self) -> Option<u64> {
        let generation = self.cell.confirm_generation();
        if generation != self.seen_gen {
            self.seen_gen = generation;
            self.gen_state = GenState::Fresh;
        }
        if generation.is_some()
            && self.gen_state == GenState::Fresh
            && self.cell.front_app_epoch() != self.cell.confirm_front_baseline()
        {
            self.gen_state = GenState::TypedOver;
        }
        generation
    }

    fn is_held(&self, keycode: i64) -> bool {
        self.held.contains(&keycode)
    }

    fn release_held(&mut self, keycode: i64) -> bool {
        match self.held.iter_mut().find(|k| **k == keycode) {
            Some(slot) => {
                *slot = NO_KEY;
                true
            }
            None => false,
        }
    }

    fn hold(&mut self, keycode: i64) {
        match self.held.iter_mut().find(|k| **k == NO_KEY) {
            Some(slot) => *slot = keycode,
            None => self.held[0] = keycode,
        }
    }

    /// `now_ms` is in the same domain as the event timestamps.
    pub fn tick(&mut self, now_ms: u64) {
        self.follow_cell_reset();
        let signal = self.takeover.tick(now_ms);
        if signal == Some(Signal::Resume) {
            self.cell.set_pause_from_notice(false);
        }
        self.publish(signal, now_ms);
    }

    /// The runtime resets the shared cell without telling this thread: reset the machine too, so a kill does not
    /// stay absorbing and a stale pause never sends a `Resume`.
    fn follow_cell_reset(&mut self) {
        if !self.takeover.may_act() && !self.cell.paused() && !self.cell.killed() {
            self.takeover.reset();
        }
    }

    /// The cell is authoritative. Never blocks: a full or closed channel only bumps the drop counter.
    fn publish(&self, signal: Option<Signal>, at_ms: u64) {
        let Some(signal) = signal else { return };
        self.cell
            .publish(self.takeover.paused(), self.takeover.killed(), at_ms);
        match self.signals.try_send(signal) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn is_blind(&self) -> bool {
        self.core.is_blind()
    }

    pub fn reenabled(&mut self) {
        self.core.reenabled();
    }

    pub fn signals_dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

fn counts_as_user_input(input: &UserInput) -> bool {
    !matches!(
        input,
        UserInput::Key { tagged: true, .. }
            | UserInput::Key { down: false, .. }
            | UserInput::Click { tagged: true }
            | UserInput::MouseMove { tagged: true, .. }
    )
}

/// Why the keyboard kill switch cannot be trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlindState {
    Sighted,
    TapDisabled,
    /// With Secure Event Input the tap sees no key events, so Esc-Esc cannot kill.
    SecureInput,
    Both,
}

impl BlindState {
    pub fn keyboard_blind(self) -> bool {
        self != BlindState::Sighted
    }

    pub fn reason(self) -> Option<&'static str> {
        match self {
            BlindState::Sighted => None,
            BlindState::TapDisabled => {
                Some("kill switch unavailable: input tap disabled by the system")
            }
            // `Both` shows the one the user can act on.
            BlindState::SecureInput | BlindState::Both => Some(KEYBOARD_BLIND_REASON),
        }
    }
}

pub fn blind_state(os_disabled: bool, secure_input: bool) -> BlindState {
    match (os_disabled, secure_input) {
        (false, false) => BlindState::Sighted,
        (true, false) => BlindState::TapDisabled,
        (false, true) => BlindState::SecureInput,
        (true, true) => BlindState::Both,
    }
}

pub fn publish_blind(cell: &TakeoverCell, os_disabled: bool, secure_input: bool) -> BlindState {
    let state = blind_state(os_disabled, secure_input);
    cell.set_keyboard_blind(state.keyboard_blind());
    state
}

pub const LOG_PREFIX: &str = "[atlas-tap]";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TapStatus {
    pub signals_dropped: u64,
    pub blind: BlindState,
}

#[derive(Debug)]
pub struct TapLogger {
    last_dropped: u64,
    last_blind: BlindState,
}

impl TapLogger {
    pub fn new() -> TapLogger {
        TapLogger {
            last_dropped: 0,
            last_blind: BlindState::Sighted,
        }
    }

    pub fn poll(&mut self, status: TapStatus) -> Vec<String> {
        let mut lines = Vec::new();
        if status.signals_dropped > self.last_dropped {
            let new = status.signals_dropped - self.last_dropped;
            lines.push(format!(
                "{LOG_PREFIX} {new} takeover signal(s) dropped (channel full or closed)"
            ));
        }
        // A counter that went backwards (a new tap) is re-baselined silently.
        self.last_dropped = status.signals_dropped;
        if status.blind != self.last_blind {
            lines.push(match status.blind.reason() {
                Some(reason) => format!("{LOG_PREFIX} keyboard blind: {reason}"),
                None => format!("{LOG_PREFIX} keyboard sighted again"),
            });
            self.last_blind = status.blind;
        }
        lines
    }
}

impl Default for TapLogger {
    fn default() -> Self {
        TapLogger::new()
    }
}
