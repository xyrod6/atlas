// Epoch cell and freshness gate. API: see the contract at the top of `epoch.rs`.
// No sleeps: every time is a parameter.

use std::collections::BTreeSet;
use std::sync::Arc;

use proptest::prelude::*;

use crate::atlas::epoch::*;
use crate::atlas::model::*;

#[test]
fn epoch_starts_at_zero_and_bump_returns_the_new_value() {
    let c = EpochCell::default();
    assert_eq!(c.current(), Epoch(0));
    assert_eq!(c.bump(), Epoch(1));
    assert_eq!(c.bump(), Epoch(2));
    assert_eq!(c.current(), Epoch(2));
}

#[test]
fn check_passes_only_for_the_current_epoch() {
    let c = EpochCell::default();
    let e0 = c.current();
    assert_eq!(c.check(e0), Ok(()));
    let e1 = c.bump();
    assert_eq!(
        c.check(e0),
        Err(StaleEpoch {
            given: e0,
            current: e1
        })
    );
    assert_eq!(c.check(e1), Ok(()));
    assert!(
        c.check(Epoch(e1.0 + 1)).is_err(),
        "an epoch from the future is not valid either"
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn concurrent_bumps_never_repeat_a_value(threads in 2usize..9, per in 1usize..300) {
        let cell = Arc::new(EpochCell::default());
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let c = cell.clone();
                std::thread::spawn(move || (0..per).map(|_| c.bump().0).collect::<Vec<u64>>())
            })
            .collect();
        let mut all = vec![];
        for h in handles {
            let got = h.join().unwrap();
            prop_assert!(got.windows(2).all(|w| w[0] < w[1]), "one thread saw epochs go backwards");
            all.extend(got);
        }
        let set: BTreeSet<u64> = all.iter().copied().collect();
        prop_assert_eq!(set.len(), threads * per, "duplicate epoch handed out");
        prop_assert_eq!(set, (1..=(threads * per) as u64).collect::<BTreeSet<u64>>());
        prop_assert_eq!(cell.current(), Epoch((threads * per) as u64));
    }
}

// --- freshness -------------------------------------------------------------

const PID: i32 = 77;

fn attr(last_action: Option<u64>) -> Attribution {
    Attribution {
        target_pid: PID,
        last_self_action_ms: last_action,
    }
}

fn focus(pid: i32, at: u64) -> DeskEvent {
    DeskEvent::Focus { pid, at_ms: at }
}

fn fresh_after(ev: DeskEvent, a: Attribution) -> Freshness {
    let mut f = Freshness::default();
    f.on_event(&ev, a);
    f
}

#[test]
fn a_quiet_screen_allows_a_snapshot_up_to_two_seconds_old() {
    let f = Freshness::default();
    assert_eq!(f.may_act(10_000, 10_000), Ok(()));
    assert_eq!(
        f.may_act(10_000, 12_000),
        Ok(()),
        "exactly 2000 ms is still fresh"
    );
    assert_eq!(f.may_act(10_000, 12_001), Err(NotFresh::TooOld));
    assert_eq!(
        f.may_act(10_000, 5_000),
        Ok(()),
        "a snapshot from the future (clock skew) is not old"
    );
}

#[test]
fn an_unexpected_change_after_the_snapshot_blocks_acting() {
    let f = fresh_after(focus(PID, 10_500), attr(None));
    assert_eq!(f.may_act(10_000, 10_600), Err(NotFresh::ChangedSince));
}

#[test]
fn a_snapshot_at_least_as_new_as_the_change_is_fresh() {
    let f = fresh_after(focus(PID, 10_500), attr(None));
    assert_eq!(
        f.may_act(10_500, 10_600),
        Ok(()),
        "equal time counts as seen"
    );
    assert_eq!(f.may_act(10_501, 10_600), Ok(()));
    assert_eq!(f.may_act(10_499, 10_600), Err(NotFresh::ChangedSince));
}

#[test]
fn the_newest_unexpected_change_is_the_one_that_counts() {
    let mut f = Freshness::default();
    f.on_event(&focus(PID, 10_900), attr(None));
    f.on_event(&focus(PID, 10_200), attr(None)); // delivered late and out of order
    assert_eq!(f.may_act(10_500, 11_000), Err(NotFresh::ChangedSince));
    assert_eq!(f.may_act(10_900, 11_000), Ok(()));
}

#[test]
fn self_caused_events_within_1500_ms_on_the_target_do_not_invalidate() {
    for at in [10_000u64, 10_001, 11_000, 11_500] {
        let f = fresh_after(
            DeskEvent::Value {
                pid: PID,
                el_hash: 0,
                at_ms: at,
            },
            attr(Some(10_000)),
        );
        // The snapshot predates the event (so it would be ChangedSince if the event counted) and is
        // well inside the 2 s age limit.
        assert_eq!(
            f.may_act(at - 1, at + 10),
            Ok(()),
            "event at {at} was caused by our action at 10000"
        );
    }
}

#[test]
fn events_outside_the_self_action_window_invalidate() {
    // 1501 ms after our action: someone else did it.
    let f = fresh_after(focus(PID, 11_501), attr(Some(10_000)));
    assert_eq!(f.may_act(11_000, 11_600), Err(NotFresh::ChangedSince));
    // Before our action: not ours either.
    let f = fresh_after(focus(PID, 9_999), attr(Some(10_000)));
    assert_eq!(f.may_act(9_000, 10_100), Err(NotFresh::ChangedSince));
    // We never acted.
    let f = fresh_after(focus(PID, 10_000), attr(None));
    assert_eq!(f.may_act(9_000, 10_100), Err(NotFresh::ChangedSince));
}

#[test]
fn events_of_other_processes_are_ignored() {
    let f = fresh_after(focus(PID + 1, 10_500), attr(None));
    assert_eq!(f.may_act(10_000, 10_600), Ok(()));
}

#[test]
fn caret_and_selection_moves_are_noise() {
    let f = fresh_after(
        DeskEvent::SelectedText {
            pid: PID,
            at_ms: 10_500,
        },
        attr(None),
    );
    assert_eq!(f.may_act(10_000, 10_600), Ok(()));
}

#[test]
fn a_window_count_change_is_never_noise_even_when_we_caused_it() {
    for ev in [
        DeskEvent::WindowCreated {
            pid: PID,
            at_ms: 10_100,
        },
        DeskEvent::WindowClosed {
            pid: PID,
            at_ms: 10_100,
        },
    ] {
        let f = fresh_after(ev.clone(), attr(Some(10_000)));
        assert_eq!(
            f.may_act(10_000, 10_200),
            Err(NotFresh::ChangedSince),
            "{ev:?}"
        );
    }
    // ...but another process's windows are not our business.
    let f = fresh_after(
        DeskEvent::WindowCreated {
            pid: PID + 1,
            at_ms: 10_100,
        },
        attr(None),
    );
    assert_eq!(f.may_act(10_000, 10_200), Ok(()));
}

#[test]
fn every_other_event_kind_counts_when_unexpected() {
    let evs = [
        DeskEvent::Focus {
            pid: PID,
            at_ms: 10_100,
        },
        DeskEvent::Value {
            pid: PID,
            el_hash: 0,
            at_ms: 10_100,
        },
        DeskEvent::MenuOpened {
            pid: PID,
            at_ms: 10_100,
        },
        DeskEvent::MenuClosed {
            pid: PID,
            at_ms: 10_100,
        },
        DeskEvent::Layout {
            pid: PID,
            at_ms: 10_100,
        },
        DeskEvent::AppActivated {
            pid: PID,
            at_ms: 10_100,
        },
    ];
    for ev in evs {
        let f = fresh_after(ev.clone(), attr(None));
        assert_eq!(
            f.may_act(10_000, 10_200),
            Err(NotFresh::ChangedSince),
            "{ev:?}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]

    /// Noise and foreign events never block, whatever their timing.
    #[test]
    fn noise_and_foreign_events_never_block(times in prop::collection::vec(0u64..100_000, 0..20), snap in 0u64..100_000) {
        let mut f = Freshness::default();
        for (i, t) in times.iter().enumerate() {
            if i % 2 == 0 {
                f.on_event(&DeskEvent::SelectedText { pid: PID, at_ms: *t }, attr(None));
            } else {
                f.on_event(&DeskEvent::Layout { pid: PID + 5, at_ms: *t }, attr(None));
            }
        }
        prop_assert_eq!(f.may_act(snap, snap + 2000), Ok(()));
    }

    /// The gate is exactly: no later unexpected change, and not older than 2000 ms.
    #[test]
    fn may_act_matches_its_definition(change in 0u64..100_000, snap in 0u64..100_000, age in 0u64..4_000) {
        let f = fresh_after(focus(PID, change), attr(None));
        let now = snap + age;
        let got = f.may_act(snap, now);
        if age > 2000 {
            // Which reason wins when both hold is not pinned; failing is.
            prop_assert!(got.is_err());
            if snap >= change {
                prop_assert_eq!(got, Err(NotFresh::TooOld));
            }
        } else if snap < change {
            prop_assert_eq!(got, Err(NotFresh::ChangedSince));
        } else {
            prop_assert_eq!(got, Ok(()));
        }
    }
}
