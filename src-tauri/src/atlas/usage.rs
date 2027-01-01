//! Planner usage caps. `usage_tests.rs` is the spec. Pure but for the two small files.
//!
//! The planner can spend the user's own subscription or API credit, which is shared with everything
//! else they run, so Atlas keeps its own counters.
//! None of these caps is on by default (`u32::MAX`): a game spends dozens of calls in minutes, and
//! Esc-Esc or "stop" ends a runaway task. They stay for tests and the opt-in daily cap:
//! - `max_turns` planner calls per task: a task is the utterance and its replans;
//! - `max_steps` commands run per task;
//! - `per_hour` calls in any rolling hour;
//! - `per_day` calls per UTC day, the one setting: `<app_data>/atlas-settings.json`
//!   `{"planner_daily_cap": N}` (default none; 0 turns the planner off; anything that is not a
//!   non-negative integer within `u32` is ignored). It is read when a task starts, so a change
//!   applies to the next task without a restart. The day's count is kept in
//!   `<app_data>/atlas-usage.json` so a restart does not reset it.
//! - after the plan's own usage limit was hit (`record_usage_limit`) every call is refused for
//!   `USAGE_LIMIT_BACKOFF_MS`.
//!
//! A refused call is never counted. A call is counted when it is admitted (the cost is incurred
//! whether or not the answer is any use).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::support::write_private_file;
const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 86_400_000;
/// After the subscription's usage limit says no, nothing is asked for this long.
pub const USAGE_LIMIT_BACKOFF_MS: u64 = 30 * 60 * 1000;
pub const USAGE_FILE: &str = "atlas-usage.json";
pub const SETTINGS_FILE: &str = "atlas-settings.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_turns: u32,
    pub max_steps: u32,
    pub per_hour: u32,
    pub per_day: u32,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_turns: u32::MAX,
            max_steps: u32::MAX,
            per_hour: u32::MAX,
            per_day: u32::MAX,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    TurnCap,
    StepCap,
    HourCap,
    DayCap,
    UsageLimit,
}

impl Refusal {
    /// Why, in words for the transcript strip.
    pub fn describe(self) -> &'static str {
        match self {
            Refusal::TurnCap => "the planner used all its turns on this task",
            Refusal::StepCap => "the planner reached its limit of commands for one task",
            Refusal::HourCap => "the planner reached its hourly limit; try again later",
            // No setting or file name in user text (they go to the log): the user cannot act on them.
            Refusal::DayCap => "I've used today's allowance. Simple commands still work.",
            Refusal::UsageLimit => "I've hit my usage limit for now. Simple commands still work.",
        }
    }
}

/// Planner calls made on one UTC day.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayCount {
    pub day: u64,
    pub calls: u32,
}

pub struct UsageGate {
    limits: Limits,
    day: DayCount,
    /// Call times inside the rolling hour, oldest first.
    hour: VecDeque<u64>,
    task_turns: u32,
    task_steps: u32,
    blocked_until: u64,
}

impl UsageGate {
    pub fn new(limits: Limits, day: DayCount) -> UsageGate {
        UsageGate {
            limits,
            day,
            hour: VecDeque::new(),
            task_turns: 0,
            task_steps: 0,
            blocked_until: 0,
        }
    }

    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    pub fn day(&self) -> DayCount {
        self.day
    }

    /// A new task: its own turn and step counts.
    pub fn start_task(&mut self) {
        self.task_turns = 0;
        self.task_steps = 0;
    }

    /// One planner call. `Ok` counts it.
    pub fn admit_turn(&mut self, now_ms: u64) -> Result<(), Refusal> {
        let today = now_ms / DAY_MS;
        if self.day.day != today {
            self.day = DayCount {
                day: today,
                calls: 0,
            };
        }
        while self
            .hour
            .front()
            .is_some_and(|t| now_ms.saturating_sub(*t) >= HOUR_MS)
        {
            self.hour.pop_front();
        }
        if now_ms < self.blocked_until {
            return Err(Refusal::UsageLimit);
        }
        if self.day.calls >= self.limits.per_day {
            return Err(Refusal::DayCap);
        }
        if self.hour.len() >= self.limits.per_hour as usize {
            return Err(Refusal::HourCap);
        }
        if self.task_turns >= self.limits.max_turns {
            return Err(Refusal::TurnCap);
        }
        self.hour.push_back(now_ms);
        self.day.calls += 1;
        self.task_turns += 1;
        Ok(())
    }

    /// Whether one more call (a hedge) would still fit the day's cap; the day count is the one of
    /// `now_ms`'s UTC day.
    pub fn extra_allowed(&self, now_ms: u64) -> bool {
        let calls = if self.day.day == now_ms / DAY_MS {
            self.day.calls
        } else {
            0
        };
        calls < self.limits.per_day
    }

    /// Whether `n` more calls fit under the day's cap with no usage limit holding calls back (a
    /// speculative start needs room for itself and for the turn that follows).
    pub fn room_for(&self, now_ms: u64, n: u32) -> bool {
        let calls = if self.day.day == now_ms / DAY_MS {
            self.day.calls
        } else {
            0
        };
        now_ms >= self.blocked_until
            && u64::from(calls) + u64::from(n) <= u64::from(self.limits.per_day)
    }

    /// Whether a call that can be left out may be made: a tenth of the day's cap stays for tasks that need the planner.
    pub fn room_to_spare(&self, now_ms: u64) -> bool {
        let kept = self.limits.per_day.div_ceil(10);
        self.room_for(now_ms, kept.saturating_add(1))
    }

    /// A call that was made on top of the task's turn (the hedge's second process asked the same
    /// question). It costs like any call, so it counts toward the day and the rolling hour even past
    /// a cap, but it is neither a turn nor a step of the task and never refuses.
    pub fn count_extra(&mut self, now_ms: u64) {
        let today = now_ms / DAY_MS;
        if self.day.day != today {
            self.day = DayCount {
                day: today,
                calls: 0,
            };
        }
        self.hour.push_back(now_ms);
        self.day.calls = self.day.calls.saturating_add(1);
    }

    /// One command about to run for this task.
    pub fn charge_step(&mut self) -> Result<(), Refusal> {
        if self.task_steps >= self.limits.max_steps {
            return Err(Refusal::StepCap);
        }
        self.task_steps += 1;
        Ok(())
    }

    pub fn record_usage_limit(&mut self, now_ms: u64) {
        self.blocked_until = now_ms + USAGE_LIMIT_BACKOFF_MS;
    }
}

/// The day's count on disk. Best effort: a failed save only means a restart forgets some calls.
pub struct FileUsageStore {
    path: PathBuf,
}

impl FileUsageStore {
    pub fn new(dir: &Path) -> FileUsageStore {
        FileUsageStore {
            path: dir.join(USAGE_FILE),
        }
    }

    /// Nothing stored, or a file that is not ours, is an empty count.
    pub fn load(&self) -> DayCount {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, day: &DayCount) {
        let Ok(json) = serde_json::to_string(day) else {
            return;
        };
        if let Err(e) = write_private_file(&self.path, json.as_bytes()) {
            crate::atlas::logfile::line(&format!(
                "[atlas-plan] cannot save the planner usage count: {e}"
            ));
        }
    }
}

/// The limits with the daily cap from the settings file (see the module doc).
pub fn load_limits(dir: &Path) -> Limits {
    let mut limits = Limits::default();
    let cap = std::fs::read_to_string(dir.join(SETTINGS_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("planner_daily_cap")?.as_u64())
        .and_then(|n| u32::try_from(n).ok());
    if let Some(n) = cap {
        limits.per_day = n;
    }
    limits
}
