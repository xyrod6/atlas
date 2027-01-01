// The pure observer layer. API and exact rules: described at the top of `observe.rs`. Nothing
// sleeps; the clock is a parameter.

use std::collections::{BTreeMap, HashSet};

use proptest::prelude::*;

use crate::atlas::action::Action;
use crate::atlas::action::VerifyOutcome;
use crate::atlas::actuate::{verify_effect, Observed};
use crate::atlas::model::{AppRef, DeskEvent};
use crate::atlas::observe::*;

const PID: i32 = 501;
const OWN: i32 = 4242;

fn own_is_front(t: &FrontmostTracker) -> bool {
    t.target().is_some_and(|a| a.pid == OWN)
}

fn note<'a>(name: &'a str, pid: i32, at_ms: u64) -> AxNotification<'a> {
    AxNotification {
        name,
        pid,
        at_ms,
        el_hash: 0,
        is_window: false,
    }
}

fn tr(name: &str) -> Option<DeskEvent> {
    desk_event_from_notification(&note(name, PID, 7))
}

fn at(e: &DeskEvent) -> u64 {
    match e {
        DeskEvent::Focus { at_ms, .. }
        | DeskEvent::Value { at_ms, .. }
        | DeskEvent::WindowCreated { at_ms, .. }
        | DeskEvent::WindowClosed { at_ms, .. }
        | DeskEvent::MenuOpened { at_ms, .. }
        | DeskEvent::MenuClosed { at_ms, .. }
        | DeskEvent::Layout { at_ms, .. }
        | DeskEvent::SelectedText { at_ms, .. }
        | DeskEvent::AppActivated { at_ms, .. } => *at_ms,
    }
}

// ---- notification names -> DeskEvent -----------------------------------------------------

#[test]
fn focus_notifications_map_to_focus() {
    for n in ["AXFocusedUIElementChanged", "AXFocusedWindowChanged"] {
        assert_eq!(tr(n), Some(DeskEvent::Focus { pid: PID, at_ms: 7 }), "{n}");
    }
}

#[test]
fn value_changed_maps_to_value_carrying_the_element_hash() {
    // The hash is all the observer reads.
    let n = AxNotification {
        el_hash: 0xDEAD_BEEF,
        ..note("AXValueChanged", PID, 9)
    };
    assert_eq!(
        desk_event_from_notification(&n),
        Some(DeskEvent::Value {
            pid: PID,
            el_hash: 0xDEAD_BEEF,
            at_ms: 9
        })
    );
    assert_eq!(
        tr("AXValueChanged"),
        Some(DeskEvent::Value {
            pid: PID,
            el_hash: 0,
            at_ms: 7
        })
    );
}

#[test]
fn only_value_changed_carries_the_hash_other_kinds_do_not_depend_on_it() {
    for n in ["AXLayoutChanged", "AXSelectedTextChanged", "AXMenuOpened"] {
        let a = desk_event_from_notification(&AxNotification {
            el_hash: 1,
            ..note(n, PID, 3)
        });
        let b = desk_event_from_notification(&AxNotification {
            el_hash: 2,
            ..note(n, PID, 3)
        });
        assert_eq!(a, b, "{n}");
    }
}

#[test]
fn window_created_maps_to_window_created() {
    assert_eq!(
        tr("AXWindowCreated"),
        Some(DeskEvent::WindowCreated { pid: PID, at_ms: 7 })
    );
}

#[test]
fn a_destroyed_window_is_window_closed_but_a_destroyed_other_element_is_nothing() {
    let w = AxNotification {
        is_window: true,
        ..note("AXUIElementDestroyed", PID, 7)
    };
    assert_eq!(
        desk_event_from_notification(&w),
        Some(DeskEvent::WindowClosed { pid: PID, at_ms: 7 })
    );
    assert_eq!(tr("AXUIElementDestroyed"), None);
}

#[test]
fn menu_notifications_map_to_menu_events() {
    assert_eq!(
        tr("AXMenuOpened"),
        Some(DeskEvent::MenuOpened { pid: PID, at_ms: 7 })
    );
    assert_eq!(
        tr("AXMenuClosed"),
        Some(DeskEvent::MenuClosed { pid: PID, at_ms: 7 })
    );
}

#[test]
fn layout_resize_and_move_map_to_layout() {
    for n in ["AXLayoutChanged", "AXResized", "AXMoved"] {
        assert_eq!(tr(n), Some(DeskEvent::Layout { pid: PID, at_ms: 7 }), "{n}");
    }
}

#[test]
fn selected_text_and_app_activation_map_to_their_events() {
    assert_eq!(
        tr("AXSelectedTextChanged"),
        Some(DeskEvent::SelectedText { pid: PID, at_ms: 7 })
    );
    assert_eq!(
        tr("AXApplicationActivated"),
        Some(DeskEvent::AppActivated { pid: PID, at_ms: 7 })
    );
}

#[test]
fn unknown_names_are_ignored() {
    for n in [
        "",
        " ",
        "AXApplicationDeactivated",
        "AXTitleChanged",
        "AXRowCountChanged",
        "AXSelectedChildrenChanged",
        "AXWindowMiniaturized",
        "AXAnnouncementRequested",
        "AXNotARealNotification",
        "axvaluechanged",
        "AXVALUECHANGED",
        "AXValueChanged ",
        " AXValueChanged",
        "AXValueChanged\0",
        "AXValueChanged\nAXWindowCreated",
        "AXValue",
        "ValueChanged",
        "AXWindowCreatéd",
        "🙂",
    ] {
        assert_eq!(tr(n), None, "{n:?}");
    }
}

#[test]
fn an_invalid_pid_gives_nothing() {
    for pid in [0, -1, i32::MIN] {
        assert_eq!(
            desk_event_from_notification(&note("AXValueChanged", pid, 1)),
            None,
            "pid {pid}"
        );
        assert_eq!(
            desk_event_from_notification(&note("AXWindowCreated", pid, 1)),
            None,
            "pid {pid}"
        );
    }
}

#[test]
fn the_pid_and_time_are_copied_through_including_extremes() {
    assert_eq!(
        desk_event_from_notification(&note("AXFocusedUIElementChanged", i32::MAX, u64::MAX)),
        Some(DeskEvent::Focus {
            pid: i32::MAX,
            at_ms: u64::MAX
        })
    );
}

#[test]
fn the_registration_list_is_exactly_the_names_that_map_to_events() {
    let names: HashSet<&str> = OBSERVED_NOTIFICATIONS.iter().copied().collect();
    assert_eq!(
        names.len(),
        OBSERVED_NOTIFICATIONS.len(),
        "duplicates in OBSERVED_NOTIFICATIONS"
    );
    for expected in [
        "AXFocusedUIElementChanged",
        "AXFocusedWindowChanged",
        "AXValueChanged",
        "AXWindowCreated",
        "AXUIElementDestroyed",
        "AXMenuOpened",
        "AXMenuClosed",
        "AXLayoutChanged",
        "AXResized",
        "AXMoved",
        "AXSelectedTextChanged",
        "AXApplicationActivated",
    ] {
        assert!(names.contains(expected), "missing {expected}");
    }
    assert_eq!(names.len(), 12, "{names:?}");
    for n in OBSERVED_NOTIFICATIONS {
        let w = AxNotification {
            is_window: true,
            ..note(n, PID, 1)
        };
        assert!(
            desk_event_from_notification(&w).is_some(),
            "{n} is registered but maps to nothing"
        );
    }
}

// ---- coalescer ---------------------------------------------------------------------------

const W: u64 = 20;

fn value(pid: i32, at_ms: u64) -> DeskEvent {
    DeskEvent::Value {
        pid,
        el_hash: 0,
        at_ms,
    }
}
fn value_of(pid: i32, el_hash: u64, at_ms: u64) -> DeskEvent {
    DeskEvent::Value {
        pid,
        el_hash,
        at_ms,
    }
}
fn layout(pid: i32, at_ms: u64) -> DeskEvent {
    DeskEvent::Layout { pid, at_ms }
}

#[test]
fn a_lone_event_is_emitted_at_once_and_leaves_nothing_pending() {
    let mut c = Coalescer::new(W);
    assert_eq!(c.push(value(PID, 100), 100), vec![value(PID, 100)]);
    assert_eq!(c.next_deadline(), None);
    assert!(c.tick(1_000).is_empty());
}

#[test]
fn a_burst_is_a_leading_event_then_one_trailing_event_with_the_latest_time() {
    let mut c = Coalescer::new(W);
    assert_eq!(c.push(value(PID, 0), 0), vec![value(PID, 0)]);
    for t in 1..10 {
        assert!(c.push(value(PID, t), t).is_empty(), "t={t}");
    }
    assert!(c.tick(10).is_empty(), "window still open");
    assert!(c.tick(19).is_empty(), "window still open");
    assert_eq!(c.tick(20), vec![value(PID, 9)]);
    assert!(c.tick(500).is_empty(), "emitted exactly once");
}

#[test]
fn a_thousand_event_burst_costs_two_emissions() {
    let mut c = Coalescer::new(W);
    let mut out = Vec::new();
    for t in 0..1000u64 {
        out.extend(c.push(layout(PID, t / 100), t / 100)); // all inside [0, 10)
    }
    out.extend(c.tick(50));
    assert_eq!(out.len(), 2, "{out:?}");
    assert_eq!(at(&out[1]), 9, "the trailing event carries the latest time");
}

#[test]
fn the_deadline_is_the_window_end_while_something_is_pending() {
    let mut c = Coalescer::new(W);
    assert_eq!(c.next_deadline(), None);
    c.push(value(PID, 100), 100);
    assert_eq!(c.next_deadline(), None, "no second event, nothing to flush");
    c.push(value(PID, 105), 105);
    assert_eq!(c.next_deadline(), Some(120));
    c.tick(120);
    assert_eq!(c.next_deadline(), None);
}

#[test]
fn the_deadline_is_the_earliest_of_several_pending_keys() {
    let mut c = Coalescer::new(W);
    c.push(layout(PID, 100), 100);
    c.push(layout(PID, 101), 101); // window ends 120
    c.push(value(7, 110), 110);
    c.push(value(7, 111), 111); // window ends 130
    assert_eq!(c.next_deadline(), Some(120));
    assert_eq!(c.tick(120), vec![layout(PID, 101)]);
    assert_eq!(c.next_deadline(), Some(130));
}

#[test]
fn after_the_trailing_flush_the_next_event_is_a_leading_edge_again() {
    let mut c = Coalescer::new(W);
    c.push(value(PID, 0), 0);
    c.push(value(PID, 5), 5);
    assert_eq!(c.tick(20), vec![value(PID, 5)]);
    assert_eq!(c.push(value(PID, 21), 21), vec![value(PID, 21)]);
}

#[test]
fn a_late_push_flushes_the_old_trailing_event_before_the_new_one_without_a_tick() {
    let mut c = Coalescer::new(W);
    c.push(value(PID, 0), 0);
    c.push(value(PID, 5), 5);
    // Nobody ticked; the next event of the key arrives after the window ended.
    assert_eq!(
        c.push(value(PID, 50), 50),
        vec![value(PID, 5), value(PID, 50)]
    );
}

#[test]
fn an_out_of_order_older_event_never_lowers_the_trailing_time() {
    let mut c = Coalescer::new(W);
    c.push(value(PID, 0), 0);
    c.push(value(PID, 9), 5);
    c.push(value(PID, 3), 6);
    assert_eq!(c.tick(30), vec![value(PID, 9)]);
}

#[test]
fn different_pids_kinds_and_value_element_hashes_do_not_merge() {
    let mut c = Coalescer::new(W);
    let a = value_of(PID, 0xA, 1);
    let b = value_of(PID, 0xB, 2);
    assert_eq!(c.push(a.clone(), 1), vec![a]);
    assert_eq!(c.push(b.clone(), 2), vec![b]);
    assert_eq!(c.push(value(PID + 1, 3), 3), vec![value(PID + 1, 3)]);
    assert_eq!(c.push(layout(PID, 4), 4), vec![layout(PID, 4)]);
    assert_eq!(
        c.push(DeskEvent::SelectedText { pid: PID, at_ms: 5 }, 5)
            .len(),
        1
    );
}

// ---- the coalescer is keyed by the element hash, no identity needed -----------------------

#[test]
fn value_events_with_equal_hashes_merge_into_one_window() {
    let mut c = Coalescer::new(W);
    assert_eq!(
        c.push(value_of(PID, 0xAB, 0), 0),
        vec![value_of(PID, 0xAB, 0)]
    );
    assert_eq!(
        c.push(value_of(PID, 0xAB, 5), 5),
        vec![],
        "same element, inside the window: held"
    );
    assert_eq!(c.push(value_of(PID, 0xAB, 9), 6), vec![]);
    assert_eq!(
        c.tick(W),
        vec![value_of(PID, 0xAB, 9)],
        "the latest one is flushed once"
    );
}

#[test]
fn value_events_with_different_hashes_do_not_merge_and_each_gets_its_own_leading_edge() {
    let mut c = Coalescer::new(W);
    assert_eq!(c.push(value_of(PID, 1, 0), 0).len(), 1);
    assert_eq!(
        c.push(value_of(PID, 2, 1), 1).len(),
        1,
        "another element is not throttled by the first"
    );
    assert_eq!(c.push(value_of(PID, 3, 2), 2).len(), 1);
    // ...and each element's own burst is throttled independently.
    assert_eq!(c.push(value_of(PID, 1, 8), 8), vec![]);
    assert_eq!(c.push(value_of(PID, 2, 9), 9), vec![]);
    assert_eq!(
        c.tick(W + 5),
        vec![value_of(PID, 1, 8), value_of(PID, 2, 9)],
        "window-end then time order"
    );
}

#[test]
fn a_typing_burst_across_many_elements_keeps_one_pending_value_per_element() {
    let mut c = Coalescer::new(W);
    for h in 0..50u64 {
        c.push(value_of(PID, h, 0), 0);
    }
    for h in 0..50u64 {
        assert_eq!(c.push(value_of(PID, h, 10 + h), 10), vec![], "element {h}");
    }
    let flushed = c.tick(W);
    assert_eq!(flushed.len(), 50);
    for (h, ev) in flushed.iter().enumerate() {
        assert_eq!(*ev, value_of(PID, h as u64, 10 + h as u64));
    }
}

#[test]
fn the_pipeline_keeps_two_fields_apart_by_hash_without_reading_any_identity() {
    let log = EventLog::new(64);
    let r = log.reader();
    let mut p = ObserverPipeline::new(log, W);
    p.on_notification(&AxNotification {
        el_hash: 11,
        ..note("AXValueChanged", PID, 100)
    });
    p.on_notification(&AxNotification {
        el_hash: 22,
        ..note("AXValueChanged", PID, 101)
    });
    assert_eq!(
        r.drain(),
        vec![value_of(PID, 11, 100), value_of(PID, 22, 101)],
        "both leading edges"
    );
}

#[test]
fn discrete_kinds_are_never_delayed_or_merged() {
    let mut c = Coalescer::new(W);
    let make: [fn(i32, u64) -> DeskEvent; 6] = [
        |pid, at_ms| DeskEvent::Focus { pid, at_ms },
        |pid, at_ms| DeskEvent::WindowCreated { pid, at_ms },
        |pid, at_ms| DeskEvent::WindowClosed { pid, at_ms },
        |pid, at_ms| DeskEvent::MenuOpened { pid, at_ms },
        |pid, at_ms| DeskEvent::MenuClosed { pid, at_ms },
        |pid, at_ms| DeskEvent::AppActivated { pid, at_ms },
    ];
    for (k, f) in make.iter().enumerate() {
        for t in 0..5u64 {
            let ev = f(PID, t);
            assert_eq!(c.push(ev.clone(), t), vec![ev], "kind #{k} event {t}");
        }
    }
    assert_eq!(c.next_deadline(), None);
    assert!(c.tick(1_000).is_empty());
}

#[test]
fn a_zero_window_never_delays_anything() {
    let mut c = Coalescer::new(0);
    for t in 0..5u64 {
        assert_eq!(c.push(value(PID, t), t), vec![value(PID, t)]);
    }
    assert_eq!(c.next_deadline(), None);
    assert!(c.tick(100).is_empty());
}

#[test]
fn a_clock_that_runs_backwards_does_not_lose_or_duplicate_events() {
    let mut c = Coalescer::new(W);
    c.push(value(PID, 100), 100);
    let mid = c.push(value(PID, 99), 99); // now < window start: still inside the window
    assert!(mid.is_empty(), "{mid:?}");
    let flushed = c.tick(10_000);
    assert_eq!(flushed.len(), 1);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Whatever the arrival pattern, the latest change time per key is delivered, nothing is
    /// invented, and the output never has more events than the input.
    #[test]
    fn the_latest_time_of_every_key_always_gets_out(
        steps in proptest::collection::vec((0u8..6, 1i32..4, 0u64..15), 1..120),
        window in 0u64..60,
    ) {
        let mut c = Coalescer::new(window);
        let mut now = 0u64;
        let mut pushed: BTreeMap<(u8, i32), u64> = BTreeMap::new();
        let mut out: Vec<DeskEvent> = Vec::new();
        let mut n_in = 0usize;
        for (kind, pid, dt) in steps {
            now += dt;
            let ev = match kind {
                0 => value(pid, now),
                1 => layout(pid, now),
                2 => DeskEvent::SelectedText { pid, at_ms: now },
                3 => DeskEvent::Focus { pid, at_ms: now },
                4 => DeskEvent::WindowCreated { pid, at_ms: now },
                _ => DeskEvent::MenuOpened { pid, at_ms: now },
            };
            n_in += 1;
            pushed.insert((kind, pid), now);
            out.extend(c.push(ev, now));
        }
        out.extend(c.tick(now + 1_000_000));
        prop_assert!(out.len() <= n_in);
        prop_assert_eq!(c.next_deadline(), None);
        let mut latest: BTreeMap<(u8, i32), u64> = BTreeMap::new();
        for e in &out {
            let (k, pid) = match e {
                DeskEvent::Value { pid, .. } => (0, *pid),
                DeskEvent::Layout { pid, .. } => (1, *pid),
                DeskEvent::SelectedText { pid, .. } => (2, *pid),
                DeskEvent::Focus { pid, .. } => (3, *pid),
                DeskEvent::WindowCreated { pid, .. } => (4, *pid),
                DeskEvent::MenuOpened { pid, .. } => (5, *pid),
                other => panic!("invented {other:?}"),
            };
            let slot = latest.entry((k, pid)).or_insert(0);
            *slot = (*slot).max(at(e));
        }
        prop_assert_eq!(latest, pushed);
    }
}

// ---- event log and readers ---------------------------------------------------------------

#[test]
fn a_reader_sees_only_events_pushed_after_it_was_created() {
    let log = EventLog::new(16);
    log.push(value(PID, 1));
    log.push(value(PID, 2));
    let r = log.reader();
    assert!(
        r.drain().is_empty(),
        "events before the snapshot are not evidence"
    );
    log.push(value(PID, 3));
    assert_eq!(r.drain(), vec![value(PID, 3)]);
}

#[test]
fn drain_returns_each_event_once_in_push_order() {
    let log = EventLog::new(16);
    let r = log.reader();
    log.push(layout(PID, 1));
    log.push(value(PID, 2));
    log.push(DeskEvent::MenuOpened { pid: PID, at_ms: 3 });
    assert_eq!(
        r.drain(),
        vec![
            layout(PID, 1),
            value(PID, 2),
            DeskEvent::MenuOpened { pid: PID, at_ms: 3 }
        ]
    );
    assert!(r.drain().is_empty());
    log.push(value(PID, 4));
    assert_eq!(r.drain(), vec![value(PID, 4)]);
}

#[test]
fn readers_are_independent() {
    let log = EventLog::new(16);
    let a = log.reader();
    log.push(value(PID, 1));
    let b = log.reader();
    log.push(value(PID, 2));
    assert_eq!(a.drain(), vec![value(PID, 1), value(PID, 2)]);
    assert_eq!(b.drain(), vec![value(PID, 2)]);
    assert!(a.drain().is_empty());
    assert!(b.drain().is_empty());
}

#[test]
fn past_capacity_the_oldest_events_are_dropped() {
    let log = EventLog::new(4);
    let r = log.reader();
    for t in 1..=10u64 {
        log.push(value(PID, t));
    }
    assert_eq!(
        r.drain(),
        (7..=10).map(|t| value(PID, t)).collect::<Vec<_>>()
    );
}

#[test]
fn a_slow_reader_that_fell_behind_still_gets_the_newest_events_and_then_keeps_in_step() {
    let log = EventLog::new(3);
    let r = log.reader();
    for t in 1..=5u64 {
        log.push(value(PID, t));
    }
    assert_eq!(r.drain().len(), 3);
    log.push(value(PID, 6));
    assert_eq!(r.drain(), vec![value(PID, 6)]);
}

#[test]
fn a_zero_capacity_log_keeps_one_event() {
    let log = EventLog::new(0);
    let r = log.reader();
    log.push(value(PID, 1));
    log.push(value(PID, 2));
    assert_eq!(r.drain(), vec![value(PID, 2)]);
}

#[test]
fn the_reader_works_as_a_shared_event_source_closure_from_other_threads() {
    // MacAct::with_event_source takes `Fn() -> Vec<DeskEvent> + Send + Sync + 'static`.
    let log = EventLog::new(2_000);
    let r = log.reader();
    let source = move || r.drain();
    let handles: Vec<_> = (0..4i32)
        .map(|t| {
            let log = log.clone();
            std::thread::spawn(move || {
                for i in 0..200u64 {
                    log.push(value(100 + t, i));
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let got = source();
    assert_eq!(got.len(), 800);
    for t in 0..4i32 {
        let times: Vec<u64> = got
            .iter()
            .filter_map(|e| match e {
                DeskEvent::Value { pid, at_ms, .. } if *pid == 100 + t => Some(*at_ms),
                _ => None,
            })
            .collect();
        assert_eq!(
            times,
            (0..200).collect::<Vec<u64>>(),
            "thread {t} lost or reordered events"
        );
    }
}

// ---- observer set (which pid is observed) ------------------------------------------------

#[test]
fn a_new_observer_set_observes_nothing() {
    assert_eq!(ObserverSet::new(OWN).attached(), None);
}

#[test]
fn setting_a_target_attaches_it_and_the_same_target_again_does_nothing() {
    let mut s = ObserverSet::new(OWN);
    assert_eq!(s.set_target(Some(10)), vec![ObsCmd::Attach(10)]);
    assert_eq!(s.attached(), Some(10));
    assert_eq!(s.set_target(Some(10)), vec![]);
}

#[test]
fn switching_target_detaches_the_old_one_first() {
    let mut s = ObserverSet::new(OWN);
    s.set_target(Some(10));
    assert_eq!(
        s.set_target(Some(11)),
        vec![ObsCmd::Detach(10), ObsCmd::Attach(11)]
    );
    assert_eq!(s.attached(), Some(11));
}

#[test]
fn no_target_detaches_and_repeats_are_quiet() {
    let mut s = ObserverSet::new(OWN);
    s.set_target(Some(10));
    assert_eq!(s.set_target(None), vec![ObsCmd::Detach(10)]);
    assert_eq!(s.attached(), None);
    assert_eq!(s.set_target(None), vec![]);
}

#[test]
fn own_pid_and_invalid_pids_are_never_attached_and_do_not_disturb_the_current_one() {
    let mut s = ObserverSet::new(OWN);
    assert_eq!(s.set_target(Some(OWN)), vec![]);
    assert_eq!(s.attached(), None);
    s.set_target(Some(10));
    for bad in [OWN, 0, -1, i32::MIN] {
        assert_eq!(s.set_target(Some(bad)), vec![], "pid {bad}");
        assert_eq!(s.attached(), Some(10), "pid {bad}");
    }
}

#[test]
fn a_terminated_target_is_detached_and_may_be_attached_again_later() {
    let mut s = ObserverSet::new(OWN);
    s.set_target(Some(10));
    assert_eq!(s.terminated(10), vec![ObsCmd::Detach(10)]);
    assert_eq!(s.attached(), None);
    assert_eq!(s.terminated(10), vec![], "already gone");
    assert_eq!(
        s.set_target(Some(10)),
        vec![ObsCmd::Attach(10)],
        "a recycled pid is a fresh attach"
    );
}

#[test]
fn another_apps_termination_leaves_the_target_alone() {
    let mut s = ObserverSet::new(OWN);
    s.set_target(Some(10));
    assert_eq!(s.terminated(99), vec![]);
    assert_eq!(s.attached(), Some(10));
}

// ---- frontmost tracking ------------------------------------------------------------------

fn app(pid: i32, bundle: &str) -> AppRef {
    AppRef {
        pid,
        bundle_id: bundle.into(),
        name: bundle.rsplit('.').next().unwrap_or("").into(),
    }
}
fn finder() -> AppRef {
    app(300, "com.apple.finder")
}
fn mail() -> AppRef {
    app(310, "com.apple.mail")
}
fn own() -> AppRef {
    app(OWN, "io.github.xyrod6.atlas")
}

#[test]
fn nothing_is_frontmost_before_the_first_activation() {
    let t = FrontmostTracker::new(OWN);
    assert_eq!(t.frontmost(), None);
    assert!(!own_is_front(&t));
}

#[test]
fn an_activation_becomes_the_frontmost_app_and_reports_app_activated() {
    let mut t = FrontmostTracker::new(OWN);
    assert_eq!(
        t.on_activated(finder(), 50),
        Some(DeskEvent::AppActivated {
            pid: 300,
            at_ms: 50
        })
    );
    assert_eq!(t.frontmost(), Some(finder()));
    assert!(!own_is_front(&t));
}

#[test]
fn the_latest_activation_wins() {
    let mut t = FrontmostTracker::new(OWN);
    t.on_activated(finder(), 1);
    assert_eq!(
        t.on_activated(mail(), 2),
        Some(DeskEvent::AppActivated { pid: 310, at_ms: 2 })
    );
    assert_eq!(t.frontmost(), Some(mail()));
}

#[test]
fn activating_this_app_keeps_the_last_other_app_and_emits_nothing() {
    let mut t = FrontmostTracker::new(OWN);
    t.on_activated(finder(), 1);
    assert_eq!(t.on_activated(own(), 2), None);
    assert_eq!(
        t.frontmost(),
        Some(finder()),
        "this app is in front; the target is still Finder"
    );
    assert!(own_is_front(&t));
    // Back to Finder: a real change from this app's point of view, so it is reported.
    assert_eq!(
        t.on_activated(finder(), 3),
        Some(DeskEvent::AppActivated { pid: 300, at_ms: 3 })
    );
    assert!(!own_is_front(&t));
}

// `FrontmostTracker::target() -> Option<AppRef>` is the app Atlas acts on: this app itself (as it was
// activated) while its main window is front, else `frontmost()`. `frontmost()` itself stays the last
// other app.

#[test]
fn the_target_is_this_app_while_it_is_front_and_the_other_app_otherwise() {
    let mut t = FrontmostTracker::new(OWN);
    assert_eq!(t.target(), None);
    t.on_activated(finder(), 1);
    assert_eq!(t.target(), Some(finder()));
    t.on_activated(own(), 2);
    assert_eq!(t.target(), Some(own()));
    assert_eq!(t.frontmost(), Some(finder()), "frontmost() is unchanged");
    t.on_activated(mail(), 3);
    assert_eq!(t.target(), Some(mail()));
    // This app, then back to the same app.
    t.on_activated(own(), 4);
    t.on_activated(mail(), 5);
    assert_eq!(t.target(), Some(mail()));
}

#[test]
fn this_app_in_front_with_no_earlier_app_is_the_target() {
    let mut t = FrontmostTracker::new(OWN);
    t.on_activated(own(), 1);
    assert_eq!(t.target(), Some(own()));
    assert_eq!(t.frontmost(), None);
}

#[test]
fn the_target_follows_a_quit_of_the_app_behind_this_one() {
    let mut t = FrontmostTracker::new(OWN);
    t.on_activated(finder(), 1);
    t.on_activated(own(), 2);
    t.on_terminated(300);
    assert_eq!(t.target(), Some(own()), "this app is still in front");
    assert_eq!(t.frontmost(), None);
}

#[test]
fn a_nonpositive_pid_never_becomes_the_target() {
    let mut t = FrontmostTracker::new(OWN);
    t.on_activated(app(0, "x.y"), 1);
    t.on_activated(app(-1, "x.z"), 2);
    assert_eq!(t.target(), None);
}

#[test]
fn this_app_in_front_with_no_earlier_app_has_no_frontmost_app() {
    let mut t = FrontmostTracker::new(OWN);
    assert_eq!(t.on_activated(own(), 1), None);
    assert!(own_is_front(&t));
    assert_eq!(t.frontmost(), None);
}

#[test]
fn a_duplicate_activation_notification_is_not_reported_twice() {
    let mut t = FrontmostTracker::new(OWN);
    assert!(t.on_activated(finder(), 1).is_some());
    assert_eq!(t.on_activated(finder(), 2), None);
    assert_eq!(t.frontmost(), Some(finder()));
}

// `MacFrontmost::start` seeds the tracker with whoever is in front and drops the event it returns, so
// activating that same app again is a duplicate (no `AppActivated`); only leaving and returning is a
// change. So an app that is already in front when the tracker starts gives no event when it is
// activated.
#[test]
fn a_seeded_app_activated_again_is_no_change_but_leaving_and_returning_is() {
    let mut t = FrontmostTracker::new(OWN);
    let _seed = t.on_activated(finder(), 1);
    assert_eq!(
        t.on_activated(finder(), 2),
        None,
        "already in front: not a change"
    );
    assert_eq!(t.frontmost(), Some(finder()));
    assert_eq!(
        t.on_activated(mail(), 3),
        Some(DeskEvent::AppActivated { pid: 310, at_ms: 3 })
    );
    assert_eq!(
        t.on_activated(finder(), 4),
        Some(DeskEvent::AppActivated { pid: 300, at_ms: 4 })
    );
}

#[test]
fn a_quit_frontmost_app_leaves_none_until_the_next_activation() {
    let mut t = FrontmostTracker::new(OWN);
    t.on_activated(finder(), 1);
    t.on_terminated(300);
    assert_eq!(t.frontmost(), None);
    assert!(
        t.on_activated(finder(), 5).is_some(),
        "a relaunched app with a recycled pid is a new activation"
    );
    assert_eq!(t.frontmost(), Some(finder()));
}

#[test]
fn a_quit_while_this_app_is_front_still_clears_the_remembered_app() {
    let mut t = FrontmostTracker::new(OWN);
    t.on_activated(finder(), 1);
    t.on_activated(own(), 2);
    t.on_terminated(300);
    assert_eq!(t.frontmost(), None);
    assert!(own_is_front(&t));
}

#[test]
fn another_apps_termination_changes_nothing() {
    let mut t = FrontmostTracker::new(OWN);
    t.on_activated(finder(), 1);
    t.on_terminated(999);
    assert_eq!(t.frontmost(), Some(finder()));
}

#[test]
fn an_invalid_pid_activation_is_ignored_entirely() {
    let mut t = FrontmostTracker::new(OWN);
    t.on_activated(finder(), 1);
    for pid in [0, -7] {
        assert_eq!(
            t.on_activated(app(pid, "com.example.bad"), 9),
            None,
            "pid {pid}"
        );
    }
    assert_eq!(t.frontmost(), Some(finder()));
    assert!(!own_is_front(&t));
}

#[test]
fn an_app_without_a_bundle_id_is_still_tracked() {
    let mut t = FrontmostTracker::new(OWN);
    let tool = AppRef {
        pid: 777,
        bundle_id: String::new(),
        name: "helper".into(),
    };
    assert!(t.on_activated(tool.clone(), 1).is_some());
    assert_eq!(t.frontmost(), Some(tool));
}

// ---- pipeline: notification -> coalescer -> log ------------------------------------------

#[test]
fn the_pipeline_logs_translated_events_and_drops_unknown_notifications() {
    let log = EventLog::new(64);
    let r = log.reader();
    let mut p = ObserverPipeline::new(log, W);
    p.on_notification(&note("AXNotARealNotification", PID, 1));
    p.on_notification(&note("AXMenuOpened", PID, 2));
    p.on_notification(&note("AXUIElementDestroyed", PID, 3)); // not a window
    p.on_notification(&note("AXValueChanged", 0, 4)); // invalid pid
    assert_eq!(
        r.drain(),
        vec![DeskEvent::MenuOpened { pid: PID, at_ms: 2 }]
    );
}

#[test]
fn the_pipeline_coalesces_a_value_burst_and_flushes_the_tail_on_tick() {
    let log = EventLog::new(64);
    let r = log.reader();
    let mut p = ObserverPipeline::new(log, W);
    for t in 100..110u64 {
        p.on_notification(&AxNotification {
            el_hash: 0xB0D1,
            ..note("AXValueChanged", PID, t)
        });
    }
    assert_eq!(r.drain().len(), 1, "only the leading event so far");
    assert_eq!(p.next_deadline(), Some(100 + W));
    p.tick(100 + W);
    assert_eq!(
        r.drain(),
        vec![DeskEvent::Value {
            pid: PID,
            el_hash: 0xB0D1,
            at_ms: 109
        }]
    );
    assert_eq!(p.next_deadline(), None);
}

#[test]
fn the_pipeline_takes_desk_events_from_other_sources_like_app_activation() {
    let log = EventLog::new(8);
    let r = log.reader();
    let mut p = ObserverPipeline::new(log, W);
    p.on_desk_event(DeskEvent::AppActivated { pid: 300, at_ms: 5 }, 5);
    assert_eq!(
        r.drain(),
        vec![DeskEvent::AppActivated { pid: 300, at_ms: 5 }]
    );
}

#[test]
fn an_observed_menu_open_is_what_the_actuators_verify_step_accepts_as_evidence() {
    // Same enum end to end: AX notification -> pipeline -> log -> reader -> verify_effect.
    let log = EventLog::new(8);
    let r = log.reader();
    let mut p = ObserverPipeline::new(log, W);
    p.on_notification(&note("AXMenuOpened", PID, 10));
    let o = Observed {
        events: r.drain(),
        ..Observed::default()
    };
    assert_eq!(
        verify_effect(&Action::ShowMenu, &o, PID),
        VerifyOutcome::Verified
    );
    // The same event on another pid is not evidence for this target.
    assert_eq!(
        verify_effect(&Action::ShowMenu, &o, PID + 1),
        VerifyOutcome::NoEvidence
    );
}

// ---- the observer attach is retried -------------------------------------------------------------------
// `AXObserverCreate` / `AXObserverAddNotification` can fail for a target that has only just come to the
// front (a terminal, a freshly launched app: the AX tree is not ready). Without a retry every action in
// that app would run with no events and its `done` would be refused as unverified. `AttachRetry` is the
// pure schedule of the retries the observer thread runs on its run loop timer: 100, 200, 400, 800,
// 1600 ms (5 retries), only while nothing is attached and the wanted pid is unchanged; a target change
// or the app's termination cancels it for good.

fn all_delays(r: &mut AttachRetry) -> Vec<u64> {
    std::iter::from_fn(|| r.next_delay_ms()).collect()
}

#[test]
fn a_failed_attach_is_retried_with_doubling_delays_and_gives_up_after_five() {
    let mut r = AttachRetry::new(10);
    assert_eq!(r.pid(), 10);
    assert_eq!(r.attempt(), 0, "nothing retried yet");
    assert_eq!(r.next_delay_ms(), Some(100));
    assert_eq!(r.attempt(), 1);
    assert_eq!(r.next_delay_ms(), Some(200));
    assert_eq!(r.next_delay_ms(), Some(400));
    assert_eq!(r.next_delay_ms(), Some(800));
    assert_eq!(r.next_delay_ms(), Some(1600));
    assert_eq!(r.attempt(), 5);
    assert_eq!(r.next_delay_ms(), None, "the sixth retry is not scheduled");
    assert_eq!(r.next_delay_ms(), None, "and it stays given up");
    assert_eq!(r.attempt(), 5, "a give-up does not count further");
}

#[test]
fn the_whole_retry_schedule_is_bounded_to_a_few_seconds() {
    let mut r = AttachRetry::new(10);
    let delays = all_delays(&mut r);
    assert_eq!(delays, vec![100, 200, 400, 800, 1600]);
    assert_eq!(delays.iter().sum::<u64>(), 3_100);
}

#[test]
fn each_failed_target_has_its_own_schedule() {
    let mut a = AttachRetry::new(10);
    let mut b = AttachRetry::new(11);
    assert_eq!(a.next_delay_ms(), Some(100));
    assert_eq!(a.next_delay_ms(), Some(200));
    assert_eq!(
        b.next_delay_ms(),
        Some(100),
        "b starts from the first delay"
    );
    assert_eq!(a.pid(), 10);
    assert_eq!(b.pid(), 11);
}

#[test]
fn a_target_change_cancels_the_retry_for_good() {
    for wanted in [None, Some(11), Some(OWN), Some(0), Some(-1)] {
        let mut r = AttachRetry::new(10);
        assert_eq!(r.next_delay_ms(), Some(100));
        r.on_target_change(wanted);
        assert!(r.is_cancelled(), "{wanted:?}");
        assert_eq!(r.next_delay_ms(), None, "{wanted:?}");
        // Coming back to the pid later is a new attach (the set's job), not this schedule resuming.
        r.on_target_change(Some(10));
        assert!(r.is_cancelled(), "{wanted:?}: never resurrected");
        assert_eq!(r.next_delay_ms(), None, "{wanted:?}");
    }
}

#[test]
fn the_same_target_again_keeps_the_retry_going() {
    let mut r = AttachRetry::new(10);
    assert_eq!(r.next_delay_ms(), Some(100));
    r.on_target_change(Some(10));
    assert!(!r.is_cancelled());
    assert_eq!(
        r.next_delay_ms(),
        Some(200),
        "the sequence goes on, not back to 100"
    );
}

#[test]
fn a_fresh_schedule_is_not_cancelled_and_a_retry_that_gave_up_is_not_cancelled_either() {
    let mut r = AttachRetry::new(10);
    assert!(!r.is_cancelled());
    let _ = all_delays(&mut r);
    assert!(
        !r.is_cancelled(),
        "giving up is not a cancel: the pid is still wanted, there are just no retries left"
    );
}

#[test]
fn after_a_failed_attach_the_set_takes_the_same_pid_again_and_a_new_one_without_a_detach() {
    // What the observer thread does: the attach of 10 failed, so the set is told the pid is gone
    // (`terminated`, as `attach_failed` does) and a retry is scheduled.
    let mut s = ObserverSet::new(OWN);
    assert_eq!(s.set_target(Some(10)), vec![ObsCmd::Attach(10)]);
    s.terminated(10);
    let mut retry = AttachRetry::new(10);
    assert_eq!(s.attached(), None, "nothing is attached while retrying");

    // The timer fires with the target unchanged: the set offers the attach again.
    let delay = retry.next_delay_ms().expect("a first retry");
    assert_eq!(delay, 100);
    assert_eq!(s.set_target(Some(10)), vec![ObsCmd::Attach(10)]);
    // It failed again: forgotten again, the next delay is the next step.
    s.terminated(10);
    assert_eq!(retry.next_delay_ms(), Some(200));

    // The user switches to another app before the timer fires: the retry is cancelled and the set
    // goes straight to the new pid (there is nothing to detach).
    retry.on_target_change(Some(11));
    assert!(retry.is_cancelled());
    assert_eq!(s.set_target(Some(11)), vec![ObsCmd::Attach(11)]);
    assert_eq!(s.attached(), Some(11));
}
