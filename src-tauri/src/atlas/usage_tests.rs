// Planner usage caps. Contract at the top of `usage.rs`. The clock is an argument.

use crate::atlas::usage::*;

const HOUR: u64 = 3_600_000;
const DAY: u64 = 86_400_000;

fn gate() -> UsageGate {
    UsageGate::new(Limits::default(), DayCount::default())
}

#[test]
fn the_defaults_let_long_tasks_and_games_run() {
    // A long task such as a game makes many calls, so Atlas sets no limits of its own here: the
    // subscription's own limit (record_usage_limit) is the guard, and Esc-Esc and "stop" end a
    // runaway task.
    let l = Limits::default();
    assert_eq!(
        (l.max_turns, l.max_steps, l.per_hour, l.per_day),
        (u32::MAX, u32::MAX, u32::MAX, u32::MAX)
    );
}

#[test]
fn a_task_gets_at_most_its_turns() {
    let mut g = UsageGate::new(
        Limits {
            max_turns: 6,
            ..Limits::default()
        },
        DayCount::default(),
    );
    g.start_task();
    for i in 0..6 {
        assert_eq!(g.admit_turn(1_000 + i), Ok(()), "turn {i}");
    }
    assert_eq!(g.admit_turn(2_000), Err(Refusal::TurnCap));
    g.start_task();
    assert_eq!(g.admit_turn(2_001), Ok(()), "a new task starts afresh");
}

#[test]
fn steps_are_counted_per_task() {
    let mut g = UsageGate::new(
        Limits {
            max_steps: 3,
            ..Limits::default()
        },
        DayCount::default(),
    );
    g.start_task();
    for _ in 0..3 {
        assert_eq!(g.charge_step(), Ok(()));
    }
    assert_eq!(g.charge_step(), Err(Refusal::StepCap));
    g.start_task();
    assert_eq!(g.charge_step(), Ok(()));
}

#[test]
fn forty_calls_an_hour_then_the_window_rolls() {
    let mut g = UsageGate::new(
        Limits {
            max_turns: 1000,
            per_hour: 40,
            per_day: 1000,
            ..Limits::default()
        },
        DayCount::default(),
    );
    g.start_task();
    for i in 0..40 {
        assert_eq!(g.admit_turn(10_000 + i * 1000), Ok(()), "call {i}");
    }
    assert_eq!(g.admit_turn(10_000 + 41_000), Err(Refusal::HourCap));
    // The first call leaves the window one hour after it was made.
    assert_eq!(g.admit_turn(10_000 + HOUR - 1), Err(Refusal::HourCap));
    assert_eq!(g.admit_turn(10_000 + HOUR + 1), Ok(()));
}

#[test]
fn a_refused_call_is_not_counted() {
    let mut g = UsageGate::new(
        Limits {
            max_turns: 1,
            ..Limits::default()
        },
        DayCount::default(),
    );
    g.start_task();
    assert_eq!(g.admit_turn(1), Ok(()));
    for _ in 0..50 {
        assert_eq!(g.admit_turn(2), Err(Refusal::TurnCap));
    }
    assert_eq!(g.day().calls, 1);
}

#[test]
fn the_day_cap_comes_from_the_limits_and_rolls_over_at_utc_midnight() {
    let mut g = UsageGate::new(
        Limits {
            per_day: 3,
            per_hour: 100,
            max_turns: 100,
            ..Limits::default()
        },
        DayCount::default(),
    );
    g.start_task();
    for i in 0..3 {
        assert_eq!(g.admit_turn(DAY * 5 + i * HOUR * 2), Ok(()));
    }
    assert_eq!(g.admit_turn(DAY * 5 + 7 * HOUR), Err(Refusal::DayCap));
    assert_eq!(g.day(), DayCount { day: 5, calls: 3 });
    assert_eq!(g.admit_turn(DAY * 6 + 1), Ok(()), "a new day");
    assert_eq!(g.day(), DayCount { day: 6, calls: 1 });
}

#[test]
fn a_day_cap_of_zero_turns_the_planner_off() {
    let mut g = UsageGate::new(
        Limits {
            per_day: 0,
            ..Limits::default()
        },
        DayCount::default(),
    );
    g.start_task();
    assert_eq!(g.admit_turn(1), Err(Refusal::DayCap));
}

#[test]
fn lowering_the_cap_takes_effect_on_the_next_call() {
    let mut g = gate();
    g.start_task();
    assert_eq!(g.admit_turn(1), Ok(()));
    g.set_limits(Limits {
        per_day: 1,
        ..Limits::default()
    });
    assert_eq!(g.admit_turn(2), Err(Refusal::DayCap));
    g.set_limits(Limits {
        per_day: 2,
        ..Limits::default()
    });
    assert_eq!(g.admit_turn(3), Ok(()));
}

#[test]
fn the_count_of_today_survives_a_restart_but_yesterdays_does_not() {
    let mut g = UsageGate::new(
        Limits {
            per_day: 5,
            ..Limits::default()
        },
        DayCount { day: 9, calls: 5 },
    );
    g.start_task();
    assert_eq!(g.admit_turn(DAY * 9 + 5), Err(Refusal::DayCap));
    assert_eq!(g.admit_turn(DAY * 10), Ok(()));
}

#[test]
fn a_usage_limit_blocks_every_call_for_a_while() {
    let mut g = gate();
    g.start_task();
    g.record_usage_limit(1_000);
    assert_eq!(g.admit_turn(1_001), Err(Refusal::UsageLimit));
    assert_eq!(
        g.admit_turn(1_000 + USAGE_LIMIT_BACKOFF_MS - 1),
        Err(Refusal::UsageLimit)
    );
    assert_eq!(g.admit_turn(1_000 + USAGE_LIMIT_BACKOFF_MS), Ok(()));
}

#[test]
fn refusals_have_a_reason_the_user_can_read() {
    for r in [
        Refusal::TurnCap,
        Refusal::StepCap,
        Refusal::HourCap,
        Refusal::DayCap,
        Refusal::UsageLimit,
    ] {
        assert!(r.describe().len() > 10, "{r:?}");
    }
}

// What the user reads. Exact copy for the two limits that the user can hit from outside
// Atlas's own caps, and never a config name or file name in any of them (those go to the log).
#[test]
fn the_two_limits_read_as_plain_sentences() {
    assert_eq!(
        Refusal::UsageLimit.describe(),
        "I've hit my usage limit for now. Simple commands still work."
    );
    assert_eq!(
        Refusal::DayCap.describe(),
        "I've used today's allowance. Simple commands still work."
    );
}

#[test]
fn no_refusal_text_names_a_setting_or_a_file() {
    for r in [
        Refusal::TurnCap,
        Refusal::StepCap,
        Refusal::HourCap,
        Refusal::DayCap,
        Refusal::UsageLimit,
    ] {
        let t = r.describe();
        for banned in ["planner_daily_cap", "atlas-settings", ".json", "_cap"] {
            assert!(!t.contains(banned), "{r:?}: {t}");
        }
    }
}

#[test]
fn the_day_count_is_stored_and_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileUsageStore::new(dir.path());
    assert_eq!(store.load(), DayCount::default(), "nothing stored yet");
    store.save(&DayCount { day: 3, calls: 17 });
    assert_eq!(store.load(), DayCount { day: 3, calls: 17 });
    std::fs::write(dir.path().join(USAGE_FILE), "not json").unwrap();
    assert_eq!(
        store.load(),
        DayCount::default(),
        "a corrupt file is no usage, not a crash"
    );
}

#[test]
fn saving_into_a_missing_directory_does_not_panic() {
    let store = FileUsageStore::new(std::path::Path::new("/nonexistent-atlas-dir/x"));
    store.save(&DayCount { day: 1, calls: 1 });
}

// ---- an extra call (the hedge's second process asked the same question) ------------------------------
// `count_extra(now_ms)` counts one more call toward the day and the rolling hour, and toward nothing
// else: it is not a turn of the task (`max_turns`) and never refuses (the call was made). A hedge that
// would be refused by the day cap is not fired in the first place (the port asks `admit`-style first).

#[test]
fn an_extra_call_counts_toward_the_day_and_the_hour() {
    let mut g = UsageGate::new(
        Limits {
            per_hour: 2,
            per_day: 3,
            ..Limits::default()
        },
        DayCount::default(),
    );
    g.start_task();
    assert_eq!(g.admit_turn(DAY * 4 + 1_000), Ok(()));
    g.count_extra(DAY * 4 + 1_100);
    assert_eq!(g.day(), DayCount { day: 4, calls: 2 });
    assert_eq!(
        g.admit_turn(DAY * 4 + 2_000),
        Err(Refusal::HourCap),
        "the hedge's call is in the hour"
    );
    // Past the hour the third call of the day is the last one the day cap lets through.
    assert_eq!(g.admit_turn(DAY * 4 + HOUR + 2_000), Ok(()));
    assert_eq!(g.admit_turn(DAY * 4 + HOUR + 3_000), Err(Refusal::DayCap));
}

#[test]
fn an_extra_call_is_not_a_turn_of_the_task() {
    let mut g = UsageGate::new(
        Limits {
            max_turns: 2,
            ..Limits::default()
        },
        DayCount::default(),
    );
    g.start_task();
    assert_eq!(g.admit_turn(1_000), Ok(()));
    for i in 0..5 {
        g.count_extra(1_000 + i);
    }
    assert_eq!(
        g.admit_turn(2_000),
        Ok(()),
        "five hedges did not use up the task's turns"
    );
    assert_eq!(g.admit_turn(3_000), Err(Refusal::TurnCap));
}

#[test]
fn an_extra_call_is_not_a_step() {
    let mut g = UsageGate::new(
        Limits {
            max_steps: 1,
            ..Limits::default()
        },
        DayCount::default(),
    );
    g.start_task();
    g.count_extra(1_000);
    assert_eq!(g.charge_step(), Ok(()));
    assert_eq!(g.charge_step(), Err(Refusal::StepCap));
}

#[test]
fn an_extra_call_is_counted_even_when_the_cap_is_already_reached() {
    // It was made; the cost is incurred. The count says so, and the next real turn is refused.
    let mut g = UsageGate::new(
        Limits {
            per_day: 1,
            ..Limits::default()
        },
        DayCount::default(),
    );
    g.start_task();
    assert_eq!(g.admit_turn(1_000), Ok(()));
    g.count_extra(1_500);
    assert_eq!(g.day().calls, 2);
    assert_eq!(g.admit_turn(2_000), Err(Refusal::DayCap));
}

#[test]
fn an_extra_call_on_a_new_day_starts_that_days_count() {
    let mut g = UsageGate::new(Limits::default(), DayCount { day: 9, calls: 7 });
    g.count_extra(DAY * 10 + 5);
    assert_eq!(g.day(), DayCount { day: 10, calls: 1 });
}

#[test]
fn an_extra_call_does_not_lift_a_usage_limit_or_trip_one() {
    let mut g = gate();
    g.start_task();
    g.record_usage_limit(1_000);
    g.count_extra(1_100);
    assert_eq!(g.admit_turn(1_200), Err(Refusal::UsageLimit));
    assert_eq!(g.admit_turn(1_000 + USAGE_LIMIT_BACKOFF_MS), Ok(()));
}

#[test]
fn the_daily_cap_is_a_setting_with_a_default() {
    let dir = tempfile::tempdir().unwrap();
    let default = Limits::default().per_day;
    assert_eq!(load_limits(dir.path()).per_day, default);
    std::fs::write(
        dir.path().join(SETTINGS_FILE),
        r#"{"planner_daily_cap": 25}"#,
    )
    .unwrap();
    assert_eq!(load_limits(dir.path()).per_day, 25);
    std::fs::write(
        dir.path().join(SETTINGS_FILE),
        r#"{"planner_daily_cap": 0}"#,
    )
    .unwrap();
    assert_eq!(
        load_limits(dir.path()).per_day,
        0,
        "0 turns the planner off"
    );
    for bad in [
        "",
        "nope",
        r#"{"planner_daily_cap": -4}"#,
        r#"{"planner_daily_cap": "x"}"#,
        r#"{"planner_daily_cap": 1e12}"#,
        "{}",
    ] {
        std::fs::write(dir.path().join(SETTINGS_FILE), bad).unwrap();
        assert_eq!(load_limits(dir.path()).per_day, default, "{bad:?}");
    }
    // The other caps are not settings.
    assert_eq!(
        load_limits(dir.path()).max_turns,
        Limits::default().max_turns
    );
}

/// The planner's look before the end of a task that the small model did (`Worker::by_steps`) is no reason to refuse a
/// task later in the day.
#[test]
fn a_call_that_can_be_left_out_leaves_a_tenth_of_the_days_calls() {
    let used = |per_day: u32, calls: u32| {
        let limits = Limits {
            per_day,
            ..Limits::default()
        };
        UsageGate::new(limits, DayCount { day: 3, calls })
    };
    let now = 3 * DAY + 1;
    for (per_day, most) in [(100, 89), (25, 21), (2, 0)] {
        assert!(used(per_day, most).room_to_spare(now), "{per_day}");
        assert!(!used(per_day, most + 1).room_to_spare(now), "{per_day}");
        // Yesterday's calls do not count.
        assert!(used(per_day, per_day).room_to_spare(now + DAY));
    }
    for per_day in [0, 1] {
        assert!(!used(per_day, 0).room_to_spare(now), "{per_day}");
    }
    // No cap is set.
    assert!(used(u32::MAX, 1_000_000).room_to_spare(now));
    let mut g = gate();
    g.record_usage_limit(now);
    assert!(!g.room_to_spare(now + 1));
}

#[test]
fn the_count_is_a_file_for_this_user_only_and_no_link_is_written_through() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (other, file) = (dir.path().join("other"), dir.path().join(USAGE_FILE));
    std::fs::write(&other, "mine").unwrap();
    std::os::unix::fs::symlink(&other, &file).unwrap();
    FileUsageStore::new(dir.path()).save(&DayCount { day: 3, calls: 17 });
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "mine");
    let file = std::fs::symlink_metadata(&file).unwrap();
    assert!(file.is_file());
    assert_eq!(file.permissions().mode() & 0o777, 0o600);
}
