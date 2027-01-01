//! Input-tap decisions, pure and portable. The CGEventTap callback (`mac/input_tap.rs`)
//! copies the raw fields of each event into a `RawTapEvent`, asks `TapCore::handle` what it means
//! and forwards `Forward` inputs to the takeover state machine.
//!
//! # Tap mode
//! A listen-only keyboard tap needs Input Monitoring TCC; Atlas only has Accessibility. So the
//! tap is `TapMode::ActivePassThrough` (`kCGEventTapOptionDefault`, accessibility only), and the
//! callback's verdict is `Verdict::PassThrough` (it returns the very event it was given, never
//! NULL) for everything but one case: the key that answers a confirmation (below).
//!
//! # The confirm keyboard fallback: deliberate answers only
//! While the runtime publishes a confirm generation (`TakeoverCell::confirm_generation`), a plain
//! Return or keypad Enter (approve) or Esc (deny), no modifier held (`confirm_key_answer`), answers the
//! confirmation, but only when it is the FIRST user key-down the tap sees after that generation
//! appeared, it is not an autorepeat, and Atlas itself is not the frontmost app
//! (`TakeoverCell::own_app_frontmost`: the user is working in Atlas's own window). Any other user
//! key-down while the generation is up marks it "typed over": no key answers it any more and
//! Return / Esc pass through untouched. So does a user's mouse click (the click always passes) and
//! a change of the frontmost app since the generation appeared (`TakeoverCell::front_app_epoch`
//! against the baseline the cell recorded when it was published).
//! `y` and `n` are never answers.
//! An answer posts `(generation, answer)` on the cell (the runtime applies it only if that is still the
//! generation it has up) and the key is swallowed (`Verdict::Swallow`, the callback returns NULL) so it
//! does not reach the app; so are its autorepeats and its key-up, even once the confirmation is gone
//! (a small set of held answer keys, not one slot). Nothing else is ever swallowed. The takeover machine
//! is fed exactly as before, so Esc-Esc still kills with a confirmation up and a task in flight (it kills
//! nothing while the runtime is idle), whoever is in front.
//!
//! # The tap never sees our own events
//! A session `CGEventTap` does NOT see events posted with `CGEventPostToPid`, which is how the
//! actuator delivers every key and scroll (`mac/act.rs`). Measured on real hardware
//! (`hw_tap_a_post_to_pid_event_is_invisible_to_the_tap_and_still_reaches_the_app`): the tap saw only
//! the user's real mouse and keys, and the posted key still typed into its target. So Atlas's own
//! input cannot pause Atlas: self-pausing is impossible by construction. The `ATLAS_EVENT_TAG`
//! check below and rule 2 (own pid) stay as a second line of defence only (e.g. if a future actuator
//! posted to the session tap); they are not what keeps the agent from pausing itself today.
//!
//! # Raw event kinds (CGEventType values from CGEventTypes.h)
//! LeftMouseDown 1, LeftMouseUp 2, RightMouseDown 3, RightMouseUp 4, MouseMoved 5,
//! LeftMouseDragged 6, RightMouseDragged 7, KeyDown 10, KeyUp 11, FlagsChanged 12, ScrollWheel 22,
//! OtherMouseDown 25, OtherMouseUp 26, OtherMouseDragged 27, DisabledByTimeout 0xFFFF_FFFE,
//! DisabledByUserInput 0xFFFF_FFFF.
//!
//! # `TapCore::handle`
//! Order of decisions:
//! 1. Disabled kinds (either): `Reenable`, and the tap is `blind` until `reenabled()` is called.
//!    Every disable gets `Reenable`, however often it repeats.
//! 2. `source_pid == own_pid` (and `own_pid > 0`): `Ignore` (Atlas's own process is never "the
//!    user", tagged or not). Hardware events have source pid 0 and are never ignored by this rule.
//! 3. KeyDown / KeyUp: `Forward(Key { code, down, tagged })`. A keycode outside `0..=65535` is
//!    `Ignore`. An autorepeat Esc (keycode 53) KeyDown is `Ignore` (holding Esc must not look like
//!    Esc-Esc); autorepeat of any other key is forwarded as a normal down.
//! 4. MouseMoved and all three Dragged kinds: `Forward(MouseMove { dx, dy, tagged })` with the
//!    event's delta passed through unchanged.
//! 5. LeftMouseDown, RightMouseDown, OtherMouseDown: `Forward(Click { tagged })`. The matching
//!    ups are `Ignore`.
//! 6. ScrollWheel: `Forward(Click { tagged })` (user input, see "The scroll wheel" below).
//! 7. FlagsChanged and every unknown kind: `Ignore`.
//!
//! `tagged` = `user_data == ATLAS_EVENT_TAG` exactly.
//!
//! # Contract of the items below `TapCore`
//!
//! ## The scroll wheel is user input
//! An untagged `ScrollWheel` (22) is forwarded as an input `Takeover` treats like a click (pause,
//! idle timer restarts); a tagged scroll (the actuator's own `RawEvent::HidScroll`) is either `Ignore`
//! or forwarded `tagged: true`, and in no case pauses. The own-pid rule (2) still comes first.
//! `TAP_EVENT_MASK` includes bit 22 so the OS delivers it. `TapBrain::on_event` returns the
//! `Verdict`: `PassThrough` except for the key of a confirmation answer (above), for every kind
//! including the disable notices.
//!
//! ## The takeover decision runs inside the tap callback (`TapBrain`)
//! The runtime must never depend on a lossy queue of raw input. `TapBrain` owns `TapCore` and
//! `Takeover`, is fed the event's OWN timestamp (ms, the CGEvent timestamp; the callback converts),
//! and for each event: `TapCore::handle`, `Forward(input)` -> `Takeover::on_input(input, ts)`, then
//! publishes `(paused, killed, since_ms)` to the shared `TakeoverCell` and, only when `on_input`
//! returned a transition, `try_send`s that `Signal`. A full or disconnected channel never blocks and
//! never loses state: the cell is authoritative; a failed send bumps `signals_dropped()`.
//! - `since_ms` is the timestamp of the event that last changed the state (0 when never).
//! - No wall clock is read anywhere: the Esc pair (600 ms) and the idle resume (1500 ms) are timed
//!   by event timestamps, and `tick(now_ms)` takes `now_ms` in the SAME domain as those timestamps.
//!   `tick` is `Takeover::tick`: a `Resume` is published and sent like any other transition.
//! - Mouse-move floods are O(1) per event and send at most the one `Pause` transition.
//! - The cell can be reset behind the brain's back (the runtime calls `TakeoverCell::reset` on
//!   `Input::Reset`). The brain must notice before it next acts (cell says neither paused nor killed
//!   while its `Takeover` is not `may_act()`) and reset its `Takeover` too: a killed state must not
//!   stay absorbing after the runtime re-armed, and a stale pause must not send a `Resume` later.
//! - `is_blind()` / `reenabled()` forward to the `TapCore` (the OS disabled the tap).
//! - A disable notice also counts as a pause (it is fed to `Takeover` as an untagged click at
//!   the notice's timestamp), even if the re-enable succeeds: input may have been lost meanwhile.
//!   The usual idle rule lifts it, counted from the last notice; a kill stays as it is. (The
//!   brain marks such a pause with `TakeoverCell::set_pause_from_notice` before it publishes it, so the
//!   runtime does not call it "you took over"; real user input clears the mark.)
//!
//! ## Blind keyboard (`blind_state`, `publish_blind`)
//! Two independent reasons the kill switch cannot be trusted: the OS disabled the tap, and Secure
//! Event Input (`IsSecureEventInputEnabled()`) is on (the tap sees no key events at all, so Esc-Esc
//! cannot kill). A locked screen counts as the second (`input_tap::hands_off`). `blind_state(os_disabled, secure_input)` is the pure combination; both flags
//! make the keyboard blind. `BlindState::reason()` is the text for the UI: the secure-input reason is
//! exactly `runtime::KEYBOARD_BLIND_REASON`; a disabled tap has its own distinct reason; `Both`
//! shows the secure-input one (the user can act on it). `publish_blind(cell, ..)` is what the slice
//! loop does each pass: `cell.set_keyboard_blind(state.keyboard_blind())` and return the state. It
//! never touches `paused` / `killed`.
//!
//! ## `[atlas-tap]` log lines (`TapLogger`)
//! The slice loop polls `TapLogger::poll(TapStatus)` and prints the returned lines (`eprintln!`).
//! Every line starts with `LOG_PREFIX` (`[atlas-tap]`). No change since the last poll: no lines.
//! A rise of `signals_dropped`: ONE line with the number of newly dropped signals. A change of the
//! `BlindState`: ONE line; entering a blind state contains `BlindState::reason()`, returning to
//! `Sighted` contains the word `sighted`. Both kinds changing at once: two lines (drops first).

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

/// `CGEventMask` of the kinds `TapCore::handle` can forward (bit `1 << kind`). The two disable
/// notices are delivered to a tap whatever its mask says.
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

/// `kCGEventTapDisabledByTimeout` / `kCGEventTapDisabledByUserInput`: these carry no real event,
/// so the callback must not read any field from it.
pub const fn is_disable_notice(kind: u32) -> bool {
    kind == DISABLED_BY_TIMEOUT || kind == DISABLED_BY_USER_INPUT
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapMode {
    /// `kCGEventTapOptionDefault`, callback passes every event through except the key of a
    /// confirmation answer (`TapBrain`).
    ActivePassThrough,
    /// `kCGEventTapOptionListenOnly` (needs Input Monitoring; not used, see the module doc).
    ListenOnly,
}

/// The mode the tap is created with.
pub const TAP_MODE: TapMode = TapMode::ActivePassThrough;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Return the event unchanged.
    PassThrough,
    /// Return NULL (swallow). Produced only by `TapBrain` for the key that answered a confirmation
    /// (and its autorepeats and key-up), never by `verdict`.
    Swallow,
}

/// What the callback returns for an event that `handle` answered with `a`, before `TapBrain` decides
/// whether it is the key of a confirmation answer.
pub fn verdict(_a: &TapAction) -> Verdict {
    // Deliberately independent of the answer: the tap only observes; the one key it swallows is
    // decided by `TapBrain::swallows`.
    Verdict::PassThrough
}

/// The fields of one CGEvent the tap reads, copied out so the translation needs no OS.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawTapEvent {
    /// `CGEventType` as a raw `u32`.
    pub kind: u32,
    /// `kCGKeyboardEventKeycode`.
    pub keycode: i64,
    /// `kCGKeyboardEventAutorepeat != 0`.
    pub autorepeat: bool,
    /// `kCGEventSourceUserData`.
    pub user_data: i64,
    /// `kCGEventSourceUnixProcessID` (0 for hardware events).
    pub source_pid: i64,
    /// `kCGMouseEventDeltaX` / `Y`.
    pub dx: f64,
    pub dy: f64,
}

impl RawTapEvent {
    /// All-zero event of `kind`.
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

/// What a key event says beyond its keycode, read by the callback: the modifier `CGEventFlags` and the
/// character the key types (layout-aware). `None` when unknown.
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
/// Shift, Control, Option, Command, Fn: a key with one of these is a shortcut, not a plain answer.
/// (Caps lock 0x10000, the numeric pad 0x200000 and the device-dependent low bits are not modifiers.)
const MODIFIER_FLAGS: u64 = 0x2_0000 | 0x4_0000 | 0x8_0000 | 0x10_0000 | 0x80_0000;

/// The answer a plain key gives to a confirmation: Return or keypad Enter approves, Esc denies. Only
/// these deliberate keys answer: `y` and `n` are ordinary typing, so `ch` is ignored. Any modifier:
/// not an answer.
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

/// What the tap knows about the user's keys since the confirm generation it last saw appeared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GenState {
    /// No user key-down yet: the first one may answer.
    Fresh,
    /// A key answered it; no later key answers the same generation.
    Answered,
    /// The user typed something else first: no key answers it.
    TypedOver,
}

/// Swallowed answer keys whose release has not come yet. A sentinel (`NO_KEY`, no keycode is negative)
/// in a fixed array: no allocation on the event path, and room for a second answer key pressed while
/// the first is still held.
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

    /// `CGEventTapEnable(.., true)` succeeded.
    pub fn reenabled(&mut self) {
        self.blind = false;
    }
}

// ---------------------------------------------------------------------------------------
// Takeover in the tap callback, blind keyboard, log lines: see the module doc.
// ---------------------------------------------------------------------------------------

/// Takeover decisions made inside the tap callback; see the module doc.
#[derive(Debug)]
pub struct TapBrain {
    core: TapCore,
    takeover: Takeover,
    cell: Arc<TakeoverCell>,
    signals: SyncSender<Signal>,
    dropped: AtomicU64,
    /// The keycodes of swallowed confirmation keys whose release has not come yet, `NO_KEY`
    /// where empty.
    held: [i64; HELD_KEYS],
    /// The confirm generation the last user key saw, and what the user's keys did to it.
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

    /// `on_key_event` for an event whose flags and character are not known: only an unmodified Return
    /// or Esc can answer a confirmation then.
    pub fn on_event(&mut self, ev: &RawTapEvent, ts_ms: u64) -> Verdict {
        self.on_key_event(ev, KeyDetails::default(), ts_ms)
    }

    /// One tap event with its own timestamp (ms). `PassThrough` except for the key of a confirmation
    /// answer (see the module doc), its autorepeats and its key-up: those are swallowed.
    pub fn on_key_event(&mut self, ev: &RawTapEvent, details: KeyDetails, ts_ms: u64) -> Verdict {
        self.follow_cell_reset();
        // What the runtime last said about being busy: with nothing in flight or queued the user's
        // input pauses nothing.
        self.takeover.set_idle(self.cell.idle());
        if is_ask_key(ev, details.flags, ASK_KEY.load(Ordering::SeqCst)) {
            // To speak to Atlas is not to take over, and not to type over a question either.
            return Verdict::PassThrough;
        }
        let action = self.core.handle(ev);
        match action {
            TapAction::Forward(input) => {
                // The user's own hands make any pause theirs, however it began. A key release is no
                // input (it never changes the takeover state either).
                if self.cell.pause_from_notice() && counts_as_user_input(&input) {
                    self.cell.set_pause_from_notice(false);
                }
                let signal = self.takeover.on_input(input, ts_ms);
                self.publish(signal, ts_ms);
            }
            // Events were lost between the disable and the re-enable (the user may have been
            // typing or reaching for Esc), so the notice counts as an untagged click: a pause whose
            // idle timer runs from the notice, even when the re-enable succeeds.
            TapAction::Reenable => {
                let signal = self
                    .takeover
                    .on_input(UserInput::Click { tagged: false }, ts_ms);
                // The system paused, not the user: marked BEFORE the pause is published, so the
                // runtime that reads the pause finds the mark. A pause the user already caused stays theirs.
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

    /// Whether this event is the key of a confirmation answer, or the rest of one already swallowed.
    fn swallows(&mut self, ev: &RawTapEvent, details: KeyDetails) -> bool {
        let user_event = ev.user_data != ATLAS_EVENT_TAG
            && !(self.core.own_pid > 0 && ev.source_pid == i64::from(self.core.own_pid));
        // A click into some app is the user moving on, so whatever Return follows is not for the
        // confirmation. The click itself is always the app's. (Releases, moves, drags and the wheel are
        // not clicks.)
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

    /// The confirm generation the runtime has published, with the tap's memory of it brought up to date:
    /// a generation it has not seen starts afresh, and one over which the frontmost app has changed since
    /// it appeared is typed over, whether or not the tap looked at it in between.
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

    /// Forget `keycode` as held; whether it was.
    fn release_held(&mut self, keycode: i64) -> bool {
        match self.held.iter_mut().find(|k| **k == keycode) {
            Some(slot) => {
                *slot = NO_KEY;
                true
            }
            None => false,
        }
    }

    /// Remember a swallowed key until its release. With every slot taken (four answer keys held at
    /// once cannot happen) the first is overwritten.
    fn hold(&mut self, keycode: i64) {
        match self.held.iter_mut().find(|k| **k == NO_KEY) {
            Some(slot) => *slot = keycode,
            None => self.held[0] = keycode,
        }
    }

    /// Idle-resume check; `now_ms` is in the same domain as the event timestamps.
    pub fn tick(&mut self, now_ms: u64) {
        self.follow_cell_reset();
        let signal = self.takeover.tick(now_ms);
        // A pause that ends is over for whoever caused it.
        if signal == Some(Signal::Resume) {
            self.cell.set_pause_from_notice(false);
        }
        self.publish(signal, now_ms);
    }

    /// The runtime resets the shared cell on `Input::Reset` without telling this thread. A cell
    /// that shows neither pause nor kill while the machine has one means exactly that: reset the
    /// machine too, so a kill does not stay absorbing and a stale pause never sends a `Resume`.
    /// (The brain publishes after every transition, so the two only disagree after such a reset.)
    fn follow_cell_reset(&mut self) {
        if !self.takeover.may_act() && !self.cell.paused() && !self.cell.killed() {
            self.takeover.reset();
        }
    }

    /// Publishes a transition to the cell (authoritative) and queues its `Signal` without ever
    /// blocking: a full or closed channel only bumps the drop counter.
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

    /// The tap was disabled by the OS and not yet confirmed enabled again.
    pub fn is_blind(&self) -> bool {
        self.core.is_blind()
    }

    pub fn reenabled(&mut self) {
        self.core.reenabled();
    }

    /// Transitions that could not be queued (channel full or closed) since the start.
    pub fn signals_dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// An input of the user's own hands (not our synthetic one, not a key release).
fn counts_as_user_input(input: &UserInput) -> bool {
    !matches!(
        input,
        UserInput::Key { tagged: true, .. }
            | UserInput::Key { down: false, .. }
            | UserInput::Click { tagged: true }
            | UserInput::MouseMove { tagged: true, .. }
    )
}

/// Why (or whether) the keyboard kill switch cannot be trusted; see "Blind keyboard" in the module doc.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlindState {
    Sighted,
    /// The OS disabled the tap and it has not been re-enabled.
    TapDisabled,
    /// Secure Event Input is on.
    SecureInput,
    Both,
}

impl BlindState {
    /// The tap cannot see the keyboard (any state but `Sighted`).
    pub fn keyboard_blind(self) -> bool {
        self != BlindState::Sighted
    }

    /// UI reason; `None` when `Sighted`.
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

/// The slice loop's per-pass publication of the blind state to the cell.
pub fn publish_blind(cell: &TakeoverCell, os_disabled: bool, secure_input: bool) -> BlindState {
    let state = blind_state(os_disabled, secure_input);
    cell.set_keyboard_blind(state.keyboard_blind());
    state
}

/// Prefix of every line the tap prints.
pub const LOG_PREFIX: &str = "[atlas-tap]";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TapStatus {
    /// `TapBrain::signals_dropped()` (cumulative).
    pub signals_dropped: u64,
    pub blind: BlindState,
}

/// Turns status changes into `[atlas-tap]` lines; see the module doc.
#[derive(Debug)]
pub struct TapLogger {
    last_dropped: u64,
    last_blind: BlindState,
}

impl TapLogger {
    /// Starts from "nothing dropped, sighted".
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
