//! Takeover state machine: the user's hands win. Only untagged input counts; tagged input is Atlas's own.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use super::confirm::ConfirmAnswer;
use super::model::UserInput;

pub const ESC_KEYCODE: u16 = 53;

/// What the input-tap thread publishes for the runtime. Authoritative: a `Signal` can be lost (full channel),
/// the atomics cannot.
#[derive(Debug, Default)]
pub struct TakeoverCell {
    paused: AtomicBool,
    killed: AtomicBool,
    blind: AtomicBool,
    since_ms: AtomicU64,
    idle: AtomicBool,
    /// The value is stored before the flag is raised, so a reader that sees the flag reads a published generation.
    confirm_gen_set: AtomicBool,
    confirm_gen: AtomicU64,
    confirm_answer: Mutex<Option<(u64, ConfirmAnswer)>>,
    own_app_frontmost: AtomicBool,
    front_app_epoch: AtomicU64,
    /// `front_app_epoch` when the confirmation appeared: a different value means the user is in another app.
    confirm_front_baseline: AtomicU64,
    /// The pause came from an OS tap-disable notice, not from the user's hands.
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

    /// A key pressed before a kill must not approve anything after the re-arm.
    pub fn reset(&self) {
        self.publish(false, false, 0);
        *self.answer_slot() = None;
        self.set_pause_from_notice(false);
    }

    pub fn confirm_generation(&self) -> Option<u64> {
        if self.confirm_gen_set.load(Ordering::Acquire) {
            Some(self.confirm_gen.load(Ordering::Acquire))
        } else {
            None
        }
    }

    /// The runtime publishes the same generation again at the end of every step: that keeps the old baseline.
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

    pub fn note_front_app_changed(&self) {
        self.front_app_epoch.fetch_add(1, Ordering::AcqRel);
    }

    pub fn front_app_epoch(&self) -> u64 {
        self.front_app_epoch.load(Ordering::Acquire)
    }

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

    /// A poisoned lock is fine: an `Option` cannot be left half-written.
    fn answer_slot(&self) -> std::sync::MutexGuard<'_, Option<(u64, ConfirmAnswer)>> {
        self.confirm_answer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Deny wins for the same generation: two quick keys must never approve what one of them denied.
    pub fn post_confirm_answer(&self, generation: u64, answer: ConfirmAnswer) {
        let mut slot = self.answer_slot();
        if let Some((g, ConfirmAnswer::Deny)) = *slot {
            if g == generation {
                return;
            }
        }
        *slot = Some((generation, answer));
    }

    pub fn take_confirm_answer(&self) -> Option<(u64, ConfirmAnswer)> {
        self.answer_slot().take()
    }
}

const ESC_PAIR_MS: u64 = 600;
const IDLE_RESUME_MS: u64 = 1500;
/// NET displacement within `MOVE_WINDOW_MS`: hand tremor, trackpad drift and a bumped mouse stay far below it.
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
    /// Busy at the first Esc: its Pause makes the runtime publish idle before the second Esc arrives, so
    /// judging the pair by the second alone would make the kill unreachable while acting.
    esc_busy: bool,
    moves: VecDeque<(u64, f64, f64)>,
    sum: (f64, f64),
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
            // A release counted as a second Esc would kill on one press.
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
                    // Idle at both, the pair is the front app's (many TUIs use a double Esc).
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
                    // No rounding error carried over from earlier sums.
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

    /// Idle: nothing is in flight or queued.
    pub fn set_idle(&mut self, idle: bool) {
        self.idle = idle;
    }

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

    pub fn reset(&mut self) {
        *self = Takeover::default();
    }
}
