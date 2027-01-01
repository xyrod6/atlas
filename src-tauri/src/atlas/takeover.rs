//! Takeover state machine: the user's hands win. The clock is injected (`now` in ms).
//!
//! Contract. `Takeover::default()` is active (`may_act()` true). Only untagged input counts;
//! a tagged input (our own synthetic events) leaves the state exactly as it was.
//! - Untagged key-down or click: pauses. `Some(Pause)` when it was active, else `None`; either way the
//!   idle timer restarts at `now`.
//! - A key release (`down: false`) never changes anything, tagged or not: no pause, no idle-timer
//!   restart, no effect on the Esc pair.
//! - Untagged mouse move: the NET displacement (vector sum of the deltas) of the moves in the last
//!   300 ms (inclusive); strictly more than 24 px pauses (same signal rules as above). Jitter that
//!   comes back, and drift slower than 24 px per 300 ms, never pauses. While paused, any untagged move
//!   restarts the idle timer. The window is cleared on resume. A move whose distance is not finite
//!   (NaN or infinite delta) is dropped whole: no signal, state untouched.
//! - Idle (`set_idle(true)`, the runtime has nothing in flight or queued): a key, click, scroll or
//!   move pauses nothing and restarts no timer. Esc-Esc does not kill either, unless the runtime was
//!   busy at the first Esc of the pair (with nothing in flight there is nothing to kill, and the
//!   pair belongs to the app in front). Default: not idle.
//! - Esc (`ESC_KEYCODE`) key-down twice untagged within 600 ms (inclusive) of each other, busy at the
//!   first Esc or at the second: `Some(Kill)` (once). Idle at both: no kill. An untagged non-Esc
//!   key-down in between resets the pair. Kill is absorbing: no further signals, `may_act()` false,
//!   until `reset()`.
//! - `tick(now)`: when paused (not killed) and at least 1500 ms have passed (saturating) since the
//!   last untagged key-down, click or move: `Some(Resume)` and active again. Otherwise `None`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use super::confirm::ConfirmAnswer;
use super::model::UserInput;

pub const ESC_KEYCODE: u16 = 53;

/// The takeover state the input-tap thread publishes for the runtime. The
/// `Takeover` state machine runs inside the tap callback; the runtime NEVER sees raw `UserInput`.
/// This cell is authoritative: a `Signal` can be lost (full channel), the atomics cannot.
///
/// Contract (pinned by `runtime_tests.rs`):
/// - `Default` is active: `paused()`, `killed()`, `keyboard_blind()` false, `since_ms()` 0.
/// - `publish(paused, killed, since_ms)` stores all three (`since_ms` = when the state last changed).
/// - `set_keyboard_blind(b)`: Secure Event Input is on (the tap cannot see the keyboard, so Esc-Esc
///   cannot kill). An OS fact, independent of pause/kill.
/// - `may_act()` is `!paused && !killed && !keyboard_blind`.
/// - `reset()` clears `paused` and `killed` (and `since_ms`), NOT `keyboard_blind`. The runtime
///   calls it on `Input::Reset`; the owner of the `Takeover` machine resets that too.
#[derive(Debug, Default)]
pub struct TakeoverCell {
    paused: AtomicBool,
    killed: AtomicBool,
    blind: AtomicBool,
    since_ms: AtomicU64,
    /// The runtime has nothing in flight or queued: the tap's machine then pauses for no input.
    /// Default false (every input counts), so a cell nobody publishes to behaves as before.
    idle: AtomicBool,
    /// The generation of the confirmation that is up, published by the runtime: `None`
    /// (`confirm_gen_set` false) while nothing is. Two atomics, no sentinel value: the value is stored
    /// before the flag is raised, so a reader that sees the flag reads a generation that was published
    /// (possibly a newer one than the flag was raised for, which is just as valid).
    confirm_gen_set: AtomicBool,
    confirm_gen: AtomicU64,
    /// The tap's key answer to a confirmation and the generation it was meant for, one slot; the
    /// runtime takes it. Only posted when a user presses Return / Esc, so the lock is never contended
    /// on the event path of ordinary keys.
    confirm_answer: Mutex<Option<(u64, ConfirmAnswer)>>,
    /// Atlas itself is the frontmost app: the user is working in its own window, so the tap never
    /// takes a key as the answer to a confirmation.
    own_app_frontmost: AtomicBool,
    /// Counts the changes of the frontmost app, bumped by the platform layer from its activation
    /// notifications. A fact about the desktop: `reset()` leaves it.
    front_app_epoch: AtomicU64,
    /// `front_app_epoch` when the generation now published first appeared: a different value later
    /// means the user is in another app than the one the confirmation was shown over.
    confirm_front_baseline: AtomicU64,
    /// The pause now published came from an OS tap-disable notice, not from the user's hands.
    pause_from_notice: AtomicBool,
}

impl TakeoverCell {
    pub fn paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn killed(&self) -> bool {
        self.killed.load(Ordering::Acquire)
    }

    pub fn keyboard_blind(&self) -> bool {
        self.blind.load(Ordering::Acquire)
    }

    pub fn since_ms(&self) -> u64 {
        self.since_ms.load(Ordering::Acquire)
    }

    pub fn publish(&self, paused: bool, killed: bool, since_ms: u64) {
        self.since_ms.store(since_ms, Ordering::Release);
        self.paused.store(paused, Ordering::Release);
        self.killed.store(killed, Ordering::Release);
    }

    pub fn idle(&self) -> bool {
        self.idle.load(Ordering::Acquire)
    }

    pub fn set_idle(&self, idle: bool) {
        self.idle.store(idle, Ordering::Release);
    }

    pub fn set_keyboard_blind(&self, blind: bool) {
        self.blind.store(blind, Ordering::Release);
    }

    pub fn may_act(&self) -> bool {
        !self.paused() && !self.killed() && !self.keyboard_blind()
    }

    /// A reset forgets a posted answer (a key pressed before a kill must not approve anything after the
    /// re-arm) and the notice mark (the pause it described is over), but not the confirm generation
    /// (the runtime's to publish, like `idle`) nor which app is in front (a fact about the desktop).
    pub fn reset(&self) {
        self.publish(false, false, 0);
        *self.answer_slot() = None;
        self.set_pause_from_notice(false);
    }

    /// The generation of the confirmation that is up, `None` when nothing is.
    pub fn confirm_generation(&self) -> Option<u64> {
        if self.confirm_gen_set.load(Ordering::Acquire) {
            Some(self.confirm_gen.load(Ordering::Acquire))
        } else {
            None
        }
    }

    /// Publishing a generation that is not the one already published (a new one, or the first after
    /// `None`) records the front-app epoch as its baseline; publishing the same one again, as the runtime
    /// does at the end of every step, keeps the old baseline.
    pub fn set_confirm_generation(&self, generation: Option<u64>) {
        match generation {
            Some(g) => {
                if self.confirm_generation() != Some(g) {
                    self.confirm_front_baseline
                        .store(self.front_app_epoch(), Ordering::Release);
                }
                self.confirm_gen.store(g, Ordering::Release);
                self.confirm_gen_set.store(true, Ordering::Release);
            }
            None => self.confirm_gen_set.store(false, Ordering::Release),
        }
    }

    /// The platform layer saw another app come to the front.
    pub fn note_front_app_changed(&self) {
        self.front_app_epoch.fetch_add(1, Ordering::AcqRel);
    }

    pub fn front_app_epoch(&self) -> u64 {
        self.front_app_epoch.load(Ordering::Acquire)
    }

    /// `front_app_epoch` as it was when the published generation appeared.
    pub fn confirm_front_baseline(&self) -> u64 {
        self.confirm_front_baseline.load(Ordering::Acquire)
    }

    pub fn own_app_frontmost(&self) -> bool {
        self.own_app_frontmost.load(Ordering::Acquire)
    }

    pub fn set_own_app_frontmost(&self, frontmost: bool) {
        self.own_app_frontmost.store(frontmost, Ordering::Release);
    }

    pub fn pause_from_notice(&self) -> bool {
        self.pause_from_notice.load(Ordering::Acquire)
    }

    pub fn set_pause_from_notice(&self, from_notice: bool) {
        self.pause_from_notice.store(from_notice, Ordering::Release);
    }

    /// The slot, even if a panicking holder poisoned the lock: an `Option` cannot be left half-written.
    fn answer_slot(&self) -> std::sync::MutexGuard<'_, Option<(u64, ConfirmAnswer)>> {
        self.confirm_answer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Post the answer a key gave for the confirmation of generation `generation`. Deny wins over an
    /// approval of the SAME generation posted before or after it: two quick keys must never approve what
    /// one of them denied. An answer for another generation replaces the one in the slot (the runtime
    /// drops any answer that is not for the generation it has up, so either order is safe).
    pub fn post_confirm_answer(&self, generation: u64, answer: ConfirmAnswer) {
        let mut slot = self.answer_slot();
        if let Some((g, ConfirmAnswer::Deny)) = *slot {
            if g == generation {
                return;
            }
        }
        *slot = Some((generation, answer));
    }

    /// Consume the posted answer, if any.
    pub fn take_confirm_answer(&self) -> Option<(u64, ConfirmAnswer)> {
        self.answer_slot().take()
    }
}

const ESC_PAIR_MS: u64 = 600;
const IDLE_RESUME_MS: u64 = 1500;
/// A pointer move counts as the user taking the mouse when its NET displacement over the last
/// `MOVE_WINDOW_MS` is more than this. Hand tremor, a trackpad drifting while the user talks and a
/// bumped mouse stay far below it, and back-and-forth jitter nets out to nothing.
const MOVE_TAKEOVER_PX: f64 = 24.0;
const MOVE_WINDOW_MS: u64 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Pause,
    Resume,
    Kill,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Takeover {
    paused: bool,
    killed: bool,
    last_input_ms: u64,
    last_esc_ms: Option<u64>,
    /// The runtime was not idle at the Esc in `last_esc_ms`. The first Esc's Pause makes the runtime
    /// clear its in-flight work and publish idle before the second Esc arrives, so judging the pair by
    /// the idle flag at the second Esc alone would make the kill unreachable while acting.
    esc_busy: bool,
    /// Untagged pointer deltas of the last `MOVE_WINDOW_MS` (time, dx, dy) and their sum.
    moves: VecDeque<(u64, f64, f64)>,
    sum: (f64, f64),
    /// Nothing is in flight or queued (the runtime says so through the cell): a click, key or move
    /// then pauses nothing, there is nothing to pause, and Esc-Esc does not kill. Default false: counts.
    idle: bool,
}

impl Takeover {
    pub fn on_input(&mut self, i: UserInput, now: u64) -> Option<Signal> {
        if self.killed {
            return None;
        }
        match i {
            UserInput::Key { tagged: true, .. }
            | UserInput::Click { tagged: true }
            | UserInput::MouseMove { tagged: true, .. } => None,
            // A release says nothing new: the key-down already paused, and a release counted as
            // a second Esc would kill on one press (down + up).
            UserInput::Key { down: false, .. } => None,
            UserInput::Key {
                code,
                down: true,
                tagged: false,
            } => {
                if code == ESC_KEYCODE {
                    let pair = self
                        .last_esc_ms
                        .is_some_and(|t| now >= t && now - t <= ESC_PAIR_MS);
                    // Esc-Esc is the kill switch of a task in flight. Idle at both Escs, the pair is
                    // an ordinary double Esc for the app in front (many TUIs use it), and killing
                    // there would force a re-arm after every terminal interrupt.
                    if pair && (self.esc_busy || !self.idle) {
                        self.killed = true;
                        return Some(Signal::Kill);
                    }
                    self.last_esc_ms = Some(now);
                    self.esc_busy = !self.idle;
                } else {
                    self.last_esc_ms = None;
                    self.esc_busy = false;
                }
                self.pause(now)
            }
            UserInput::Click { tagged: false } => self.pause(now),
            UserInput::MouseMove {
                dx,
                dy,
                tagged: false,
            } => {
                // A NaN or infinite delta (a broken event source) would poison the sum for good.
                if !dx.hypot(dy).is_finite() {
                    return None;
                }
                // The net displacement of the last 300 ms: slow drift and jitter never add up.
                while let Some(&(t, ox, oy)) = self.moves.front() {
                    if now.saturating_sub(t) <= MOVE_WINDOW_MS {
                        break;
                    }
                    self.moves.pop_front();
                    self.sum = (self.sum.0 - ox, self.sum.1 - oy);
                }
                self.moves.push_back((now, dx, dy));
                self.sum = (self.sum.0 + dx, self.sum.1 + dy);
                if self.moves.len() == 1 {
                    // Nothing else in the window: no rounding error carried over from earlier sums.
                    self.sum = (dx, dy);
                }
                if self.paused {
                    self.last_input_ms = now;
                    None
                } else if self.sum.0.hypot(self.sum.1) > MOVE_TAKEOVER_PX {
                    self.pause(now)
                } else {
                    None
                }
            }
        }
    }

    /// The runtime's word that nothing is in flight or queued (see the `idle` field).
    pub fn set_idle(&mut self, idle: bool) {
        self.idle = idle;
    }

    /// The user acted: stop the agent (once) and restart the idle timer. Nothing to stop while idle.
    fn pause(&mut self, now: u64) -> Option<Signal> {
        if self.idle && !self.paused {
            return None;
        }
        self.last_input_ms = now;
        if self.paused {
            None
        } else {
            self.paused = true;
            Some(Signal::Pause)
        }
    }

    pub fn tick(&mut self, now: u64) -> Option<Signal> {
        if self.killed || !self.paused || now.saturating_sub(self.last_input_ms) < IDLE_RESUME_MS {
            return None;
        }
        self.paused = false;
        self.moves.clear();
        self.sum = (0.0, 0.0);
        Some(Signal::Resume)
    }

    pub fn may_act(&self) -> bool {
        !self.paused && !self.killed
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn killed(&self) -> bool {
        self.killed
    }

    /// Back to active, clearing a kill.
    pub fn reset(&mut self) {
        *self = Takeover::default();
    }
}
