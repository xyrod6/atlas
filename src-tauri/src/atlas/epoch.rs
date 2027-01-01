//! Turn epoch and the freshness gate with event attribution.
//!
//! Contract:
//! - `EpochCell::default()` starts at `Epoch(0)`; `bump` returns the new value (first bump is 1),
//!   is lock-free and never returns the same value twice across threads. `check(e)` is Ok only
//!   when `e == current()`.
//! - `Freshness::on_event` records the time of the last *unexpected* change on the target pid:
//!   - events of another pid are ignored;
//!   - `SelectedText` (caret/selection) is noise: always ignored;
//!   - `WindowCreated`/`WindowClosed` always count, even when self-caused (a window-count change
//!     is never noise);
//!   - every other event is self-caused (ignored) when `last_self_action_ms = Some(t)` and
//!     `t <= at_ms <= t + 1500`; otherwise it counts.
//! - `may_act(snap_ms, now_ms)`: `now - snap > 2000` (saturating) -> `TooOld`; a snapshot taken
//!   before the last unexpected change -> `ChangedSince`; equal times are fresh.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::model::{DeskEvent, Epoch};

/// An event this soon after our own action on the target is taken to be its effect.
const SELF_CAUSED_MS: u64 = 1500;
const MAX_SNAPSHOT_AGE_MS: u64 = 2000;

#[derive(Debug, Default)]
pub struct EpochCell {
    cur: AtomicU64,
    /// `claim`: the session and one more, 0 for none.
    claimed: AtomicU64,
    /// `set_goes_on`.
    goes_on: AtomicBool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaleEpoch {
    pub given: Epoch,
    pub current: Epoch,
}

impl EpochCell {
    pub fn current(&self) -> Epoch {
        Epoch(self.cur.load(Ordering::SeqCst))
    }

    pub fn bump(&self) -> Epoch {
        Epoch(self.cur.fetch_add(1, Ordering::SeqCst) + 1)
    }

    /// The runtime is acting on the first words of this utterance: its final is no new command that ends what runs.
    pub fn claim(&self, session: Option<u64>) {
        let s = session.map_or(0, |s| s.wrapping_add(1));
        self.claimed.store(s, Ordering::SeqCst);
    }

    pub fn is_claimed(&self, session: u64) -> bool {
        self.claimed.load(Ordering::SeqCst) == session.wrapping_add(1)
    }

    /// A task runs that ordinary words from the room do not end (`runtime::is_aside`).
    pub fn set_goes_on(&self, yes: bool) {
        self.goes_on.store(yes, Ordering::SeqCst);
    }

    pub fn goes_on(&self) -> bool {
        self.goes_on.load(Ordering::SeqCst)
    }

    pub fn check(&self, e: Epoch) -> Result<(), StaleEpoch> {
        let current = self.current();
        if e == current {
            Ok(())
        } else {
            Err(StaleEpoch { given: e, current })
        }
    }
}

/// Who the caller says caused an event: the pid being driven and when we last acted on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attribution {
    pub target_pid: i32,
    pub last_self_action_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotFresh {
    /// The snapshot is more than 2000 ms old.
    TooOld,
    /// Something changed on screen after the snapshot was taken.
    ChangedSince,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Freshness {
    last_unexpected_ms: Option<u64>,
    /// Of those the last one that says more than that something in a window looks different now.
    last_window_ms: Option<u64>,
}

impl Freshness {
    pub fn on_event(&mut self, ev: &DeskEvent, a: Attribution) {
        let (pid, at_ms, always_counts) = match *ev {
            DeskEvent::SelectedText { .. } => return,
            DeskEvent::WindowCreated { pid, at_ms } | DeskEvent::WindowClosed { pid, at_ms } => {
                (pid, at_ms, true)
            }
            DeskEvent::Focus { pid, at_ms }
            | DeskEvent::Value { pid, at_ms, .. }
            | DeskEvent::MenuOpened { pid, at_ms }
            | DeskEvent::MenuClosed { pid, at_ms }
            | DeskEvent::Layout { pid, at_ms }
            | DeskEvent::AppActivated { pid, at_ms } => (pid, at_ms, false),
        };
        if pid != a.target_pid {
            return;
        }
        let ours = a
            .last_self_action_ms
            .is_some_and(|t| t <= at_ms && at_ms <= t.saturating_add(SELF_CAUSED_MS));
        if ours && !always_counts {
            return;
        }
        // An older event arriving late must not lower the mark.
        self.last_unexpected_ms = self.last_unexpected_ms.max(Some(at_ms));
        if !matches!(ev, DeskEvent::Value { .. } | DeskEvent::Layout { .. }) {
            self.last_window_ms = self.last_window_ms.max(Some(at_ms));
        }
    }

    /// Whether no window or menu came or went and nothing else took the focus after `snap_ms`, as far as is known.
    pub fn same_windows_since(&self, snap_ms: u64) -> bool {
        self.last_window_ms.is_none_or(|t| snap_ms >= t)
    }

    pub fn may_act(&self, snap_ms: u64, now_ms: u64) -> Result<(), NotFresh> {
        if now_ms.saturating_sub(snap_ms) > MAX_SNAPSHOT_AGE_MS {
            return Err(NotFresh::TooOld);
        }
        match self.last_unexpected_ms {
            Some(t) if snap_ms < t => Err(NotFresh::ChangedSince),
            _ => Ok(()),
        }
    }
}
