// The planner's one look before a task ends on the word of the small model (`Input::PlannerChecks`; the port does it, see
// `plan/check_tests.rs`): when the runtime wants none, and what ends one.

use super::*;

/// A task that pressed Reply, in the turn after it: its epoch.
fn pressed(s: &mut Sim) -> Epoch {
    let pe = planner_task_that_pressed(s);
    s.step(Input::PlannerReplan { epoch: pe });
    s.snap();
    pe
}

/// The same, and the check of its end has begun.
fn checking(s: &mut Sim) -> Epoch {
    let epoch = pressed(s);
    let fx = s.step(Input::PlannerChecks { epoch });
    assert!(fx.is_empty(), "{fx:?}");
    epoch
}

fn wants_a_check(s: &Sim) -> bool {
    s.planner.started.last().unwrap().turn.check_end
}

/// The check is over and the task ended as the model said.
fn ends_as_done(fx: &[Effect], epoch: Epoch) {
    assert!(has_cancel_planner(fx), "{fx:?}");
    assert_eq!(done_takens(fx), [epoch], "{fx:?}");
    assert_eq!(says(fx), [("Done".to_string(), SayKind::Say)], "{fx:?}");
}

#[test]
fn the_end_may_be_checked_once_something_was_done_and_while_nobody_speaks() {
    let mut s = Sim::new();
    pressed(&mut s);
    assert!(!s.planner.started[0].turn.check_end && wants_a_check(&s));
    for (ends, reason) in [(true, EndReason::Empty), (false, EndReason::Empty)] {
        let mut s = Sim::new();
        let epoch = pressed(&mut s);
        s.step(speech_start(7));
        if ends {
            s.step(end(7, 1, reason));
        }
        s.advance(2_000);
        s.step(Input::PlannerReplan { epoch });
        s.snap();
        assert_eq!(wants_a_check(&s), ends);
    }
}

#[test]
fn a_done_that_was_checked_ends_the_task_as_ever() {
    let mut s = Sim::new();
    let epoch = checking(&mut s);
    let fx = said_done(&mut s);
    assert_eq!(done_takens(&fx), [epoch]);
    assert_eq!(says(&fx), [("Done".to_string(), SayKind::Say)]);
    assert_eq!(last_state(&fx), Some(UiState::Idle));
}

#[test]
fn whoever_begins_to_speak_ends_the_check_and_the_task_is_done() {
    let mut s = Sim::new();
    let epoch = checking(&mut s);
    let view = s.desk.snapshot(s.now);
    let fx = s.step(speech_start(7));
    ends_as_done(&fx, epoch);
    assert_eq!(last_state(&fx), Some(UiState::Listening), "{fx:?}");
    // A step of the check that was on its way comes too late.
    let press = ra(Action::Press, Some(s.desk.id_of("Reply")));
    let late = s.action_in(&view, press, epoch);
    assert!(late.is_empty(), "{late:?}");
    // They were speaking already.
    let mut s = Sim::new();
    let epoch = pressed(&mut s);
    s.step(speech_start(7));
    ends_as_done(&s.step(Input::PlannerChecks { epoch }), epoch);
}

#[test]
fn whoever_takes_the_mouse_ends_the_check_and_nothing_was_interrupted() {
    let mut s = Sim::new();
    let epoch = checking(&mut s);
    let fx = s.user(key_down(0));
    ends_as_done(&fx, epoch);
    assert_eq!(last_state(&fx), Some(UiState::Paused));
    assert_eq!(last_state(&user_lets_go(&mut s)), Some(UiState::Idle));
    let memory = memory_now(&mut s);
    assert!(memory[0].ends_with("(done)"), "{memory:?}");
}

#[test]
fn a_stop_or_a_new_request_ends_the_check_and_the_task_counts_as_done() {
    for typed in ["stop", "look up the weather and then the news"] {
        let mut s = Sim::new();
        checking(&mut s);
        let fx = s.text(typed);
        assert!(has_cancel_planner(&fx) && says(&fx).is_empty(), "{fx:?}");
        s.step(Input::Stop);
        let memory = memory_now(&mut s);
        assert!(memory[0].ends_with("(done)"), "{typed}: {memory:?}");
    }
}

/// Once the planner does something about it, the task is one like any other.
#[test]
fn a_check_that_found_something_missing_is_a_task_again() {
    let mut s = Sim::new();
    let epoch = checking(&mut s);
    let id = planner_press(&mut s, "Reply", epoch);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let fx = s.step(speech_start(7));
    assert!(!has_cancel_planner(&fx) && says(&fx).is_empty(), "{fx:?}");
    let fx = s.user(key_down(0));
    assert_eq!(says(&fx), [(TOOK_OVER.to_string(), SayKind::Say)]);
}

#[test]
fn a_check_of_another_task_is_none() {
    let mut s = Sim::new();
    let epoch = pressed(&mut s);
    s.step(Input::PlannerChecks {
        epoch: Epoch(epoch.0 + 5),
    });
    let fx = s.step(speech_start(7));
    assert!(!has_cancel_planner(&fx), "{fx:?}");
}

/// A check that would do something a second time does nothing (the port), and the planner decides on a newer screen: the
/// picture is taken with it, and this is no check any more.
#[test]
fn a_check_that_did_nothing_gets_a_newer_screen() {
    let mut s = Sim::new();
    let epoch = checking(&mut s);
    let old = s.planner.started.last().unwrap().snapshot.id;
    let turns = s.planner.started.len();
    let fx = s.step(Input::PlannerReplan { epoch });
    let reads = fx
        .iter()
        .filter(|e| matches!(e, Effect::TakeSnapshot { .. }));
    assert_eq!(reads.count(), 1, "{fx:?}");
    s.snap();
    assert_eq!(s.planner.started.len(), turns + 1);
    assert_ne!(s.planner.started.last().unwrap().snapshot.id, old);
    let fx = s.step(speech_start(7));
    assert!(!has_cancel_planner(&fx), "{fx:?}");
}

// ---- the check waits for a newer screen ---------------------------------------------------------------------

/// The model has ended the task right after its last step. `reads`: that moment is over, and the screen is read again.
fn waiting(s: &mut Sim, reads: bool) -> Epoch {
    let epoch = pressed(s);
    let fx = s.step(Input::PlannerChecksNext { epoch });
    assert!(fx.is_empty(), "{fx:?}");
    s.advance(400);
    if reads {
        let fx = s.step(Input::PlannerReplan { epoch });
        assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    }
    epoch
}

/// The user sees that it is done and goes on with their work.
#[test]
fn whoever_takes_the_mouse_while_the_check_waits_has_interrupted_nothing() {
    for reads in [false, true] {
        let mut s = Sim::new();
        let epoch = waiting(&mut s, reads);
        let turns = s.planner.started.len();
        let fx = s.user(key_down(0));
        ends_as_done(&fx, epoch);
        assert_eq!(last_state(&fx), Some(UiState::Paused));
        // The port's replan comes too late, and nothing goes on when the user lets go.
        s.step(Input::PlannerReplan { epoch });
        let fx = user_lets_go(&mut s);
        assert_eq!(last_state(&fx), Some(UiState::Idle));
        assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
        assert_eq!(s.planner.started.len(), turns);
        let memory = memory_now(&mut s);
        assert!(memory[0].ends_with("(done)"), "{reads}: {memory:?}");
    }
}

#[test]
fn whoever_speaks_while_the_check_waits_ends_it_and_the_task_is_done() {
    for reads in [false, true] {
        let mut s = Sim::new();
        let epoch = waiting(&mut s, reads);
        let fx = s.step(speech_start(7));
        ends_as_done(&fx, epoch);
        assert_eq!(last_state(&fx), Some(UiState::Listening), "{fx:?}");
        if reads {
            let turns = s.planner.started.len();
            let fx = s.snap();
            assert_eq!(s.planner.started.len(), turns, "{fx:?}");
            assert_eq!(done_takens(&fx), []);
        }
    }
    // They were speaking already.
    let mut s = Sim::new();
    let epoch = pressed(&mut s);
    s.step(speech_start(7));
    ends_as_done(&s.step(Input::PlannerChecksNext { epoch }), epoch);
}

#[test]
fn a_stop_or_a_new_request_while_the_check_waits_leaves_the_task_done() {
    for reads in [false, true] {
        for typed in ["stop", "look up the weather and then the news"] {
            let mut s = Sim::new();
            waiting(&mut s, reads);
            let fx = s.text(typed);
            assert!(has_cancel_planner(&fx) && says(&fx).is_empty(), "{fx:?}");
            s.step(Input::Stop);
            let memory = memory_now(&mut s);
            assert!(memory[0].ends_with("(done)"), "{typed}: {memory:?}");
        }
    }
}

/// Without a newer screen nobody looks, and that is no failure of the task: a screen that cannot be read, one that is
/// always old, or a task that has had all its turns.
#[test]
fn a_check_that_gets_no_newer_screen_leaves_the_task_done() {
    for error in [
        SnapshotError::Failed("app gone".into()),
        SnapshotError::NoPermission,
    ] {
        let mut s = Sim::new();
        let epoch = waiting(&mut s, true);
        let (req, result) = (s.last_req, Err(error));
        let fx = s.step(Input::Snapshot { req, result });
        ends_as_done(&fx, epoch);
        assert!(receipts(&fx).is_empty(), "{fx:?}");
        assert_eq!(last_state(&fx), Some(UiState::Idle));
        let memory = memory_now(&mut s);
        assert!(memory[0].ends_with("(done)"), "{memory:?}");
    }

    let mut s = Sim::new();
    let epoch = waiting(&mut s, true);
    let mut fx = vec![];
    for _ in 0..3 {
        let at_ms = s.now + 5;
        let pid = MAIL_PID;
        s.step(Input::Desk(DeskEvent::WindowCreated { pid, at_ms }));
        fx = s.snap_taken_at(s.now);
        s.advance(10);
    }
    ends_as_done(&fx, epoch);
    assert!(receipts(&fx).is_empty(), "{fx:?}");

    let mut s = Sim::new();
    let epoch = planner_task(&mut s);
    for _ in 1..25 {
        s.step(Input::PlannerReplan { epoch });
        s.snap();
    }
    s.step(Input::PlannerChecksNext { epoch });
    ends_as_done(&s.step(Input::PlannerReplan { epoch }), epoch);
}

/// The task is as good as done until the look is over, and only one replan belongs to the wait.
#[test]
fn a_check_goes_on_over_the_one_replan_it_waits_for() {
    let mut s = Sim::new();
    let epoch = waiting(&mut s, true);
    s.snap();
    assert!(wants_a_check(&s));
    // Before the port has said that the look begins.
    ends_as_done(&s.step(speech_start(7)), epoch);

    let mut s = Sim::new();
    let epoch = waiting(&mut s, true);
    s.snap();
    s.step(Input::PlannerChecks { epoch });
    // It would have done something a second time.
    s.step(Input::PlannerReplan { epoch });
    s.snap();
    let fx = s.step(speech_start(7));
    assert!(!has_cancel_planner(&fx) && says(&fx).is_empty(), "{fx:?}");
}
