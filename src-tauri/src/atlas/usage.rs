//! Planner usage caps: the planner spends the user's own credit. None is on by default (a game spends
//! dozens of calls in minutes, and "stop" ends a runaway task); the daily cap is opt-in.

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
    /// For the transcript strip.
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

/// Calls of one UTC day.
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

    pub fn start_task(&mut self) {
        self.task_turns = 0;
        self.task_steps = 0;
    }

    /// Counted when admitted: the cost is incurred whether or not the answer is any use.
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

    pub fn extra_allowed(&self, now_ms: u64) -> bool {
        let calls = if self.day.day == now_ms / DAY_MS {
            self.day.calls
        } else {
            0
        };
        calls < self.limits.per_day
    }

    pub fn room_for(&self, now_ms: u64, n: u32) -> bool {
        let calls = if self.day.day == now_ms / DAY_MS {
            self.day.calls
        } else {
            0
        };
        now_ms >= self.blocked_until
            && u64::from(calls) + u64::from(n) <= u64::from(self.limits.per_day)
    }

    /// For calls that can be left out: a tenth of the day's cap stays for tasks that need the planner.
    pub fn room_to_spare(&self, now_ms: u64) -> bool {
        let kept = self.limits.per_day.div_ceil(10);
        self.room_for(now_ms, kept.saturating_add(1))
    }

    /// The hedge's second call costs like any call, so it counts even past a cap and never refuses.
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

/// Best effort: a failed save only means a restart forgets some calls.
pub struct FileUsageStore {
    path: PathBuf,
}

impl FileUsageStore {
    pub fn new(dir: &Path) -> FileUsageStore {
        FileUsageStore {
            path: dir.join(USAGE_FILE),
        }
    }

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

/// `planner_daily_cap` of the settings file; 0 turns the planner off.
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
