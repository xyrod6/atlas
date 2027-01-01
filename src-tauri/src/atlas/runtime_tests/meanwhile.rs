// What is said while a task runs and the microphone is open to the room: the task does not end, and the planner says
// whether the words were for it.

use super::*;

const ROOM: [&str; 2] = [
    "I told my brother about the atlas on the shelf",
    "yeah, I'll call you back later",
];

/// A planner's task runs, and Atlas listens all the time without the name.
fn working_in_the_open() -> (Sim, Epoch) {
    let mut s = Sim::new();
    s.rt.set_spoken_yes_probe(Box::new(|| false));
    let pe = planner_task(&mut s);
    s.advance(20_000);
    (s, pe)
}

/// What the person would notice.
fn shows_nothing(fx: &[Effect], why: &str) {
    assert!(transcripts(fx).is_empty(), "{why}: {fx:?}");
    assert!(states(fx).is_empty(), "{why}: {fx:?}");
    assert!(!has_cancel_planner(fx), "{why}: {fx:?}");
    assert!(
        !ui(fx).iter().any(|e| matches!(e, UiEvent::Say { .. })),
        "{why}: {fx:?}"
    );
}

/// The turn is over and the next one starts.
fn next_turn(s: &mut Sim, pe: Epoch) -> PlannerRequest {
    let before = s.planner.started.len();
    s.step(Input::PlannerReplan { epoch: pe });
    if s.planner.started.len() == before {
        s.snap();
    }
    assert_eq!(s.planner.started.len(), before + 1, "no next turn");
    s.planner.started.last().unwrap().clone()
}

#[test]
fn words_said_in_the_room_do_not_end_the_task_and_nobody_notices() {
    for words in ROOM {
        let (mut s, pe) = working_in_the_open();
        let mut fx = s.step(speech_start(9));
        fx.extend(s.step(partial(9, 1, words, "")));
        fx.extend(s.step(final_text(9, 2, words)));
        fx.extend(s.step(end(9, 3, EndReason::Final)));
        shows_nothing(&fx, words);
        assert_eq!(s.epoch.current(), pe, "{words}");

        // What the planner does in this turn is still done.
        let id = planner_press(&mut s, "Reply", pe);
        s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        let turn = next_turn(&mut s, pe);
        assert_eq!(turn.turn.meanwhile, [words]);
        let task = turn.msg.clone();
        let fx = s.step(Input::PlannerHeard {
            epoch: pe,
            for_atlas: false,
        });
        shows_nothing(&fx, words);

        // And so it goes on, without the words.
        let turn = next_turn(&mut s, pe);
        assert!(turn.turn.meanwhile.is_empty(), "{words}");
        assert_eq!(turn.msg, task);
        let fx = said_done(&mut s);
        assert!(transcripts(&fx).iter().all(|t| !t.1.contains(words)));
        assert_eq!(last_state(&fx), Some(UiState::Idle));
        assert!(!s.rt.may_hold());
    }
}

#[test]
fn an_addition_goes_to_the_planner_with_the_task_and_is_the_users_from_then_on() {
    let (mut s, pe) = working_in_the_open();
    let task = s.planner.started.last().unwrap().msg.clone();
    shows_nothing(&say(&mut s, 9, "and also close it"), "before it is decided");
    let turn = next_turn(&mut s, pe);
    assert_eq!(turn.turn.meanwhile, ["and also close it"]);
    assert_eq!(turn.msg, task);
    let fx = s.step(Input::PlannerHeard {
        epoch: pe,
        for_atlas: true,
    });
    let shown = (Some(9), "and also close it".into(), TranscriptStage::Final);
    assert_eq!(transcripts(&fx), [shown]);
    // Every later turn has it with the request.
    let turn = next_turn(&mut s, pe);
    assert_eq!(turn.msg, format!("{task}{MEANWHILE_MARK}and also close it"));
    assert!(turn.turn.meanwhile.is_empty());
}

#[test]
fn a_correction_does_not_wait_for_the_end_of_the_turn() {
    let (mut s, pe) = working_in_the_open();
    let task = s.planner.started.last().unwrap().msg.clone();
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let fx = say(&mut s, 9, "no, the other one");
    assert!(has_cancel_planner(&fx), "{fx:?}");
    assert!(transcripts(&fx).is_empty(), "{fx:?}");
    if planner_starts(&fx).is_empty() {
        s.snap();
    }
    let turn = s.planner.started.last().unwrap().clone();
    assert_eq!(turn.msg, task, "the same task");
    assert!(turn.turn.continued);
    assert_eq!(turn.turn.meanwhile, ["no, the other one"]);
    // What it did is known: nothing is done a second time.
    assert!(
        turn.turn.last_turn.iter().any(|l| l.contains("Reply")),
        "{:?}",
        turn.turn.last_turn
    );
    // A line of the turn that was cut off is gone.
    let view = s.desk.snapshot(s.now);
    let fx = s.action_in(&view, ra(Action::Press, Some(NodeId(1))), pe);
    assert_no_actions(&fx);
}

#[test]
fn a_stop_and_words_with_the_name_do_what_they_always_did() {
    for stop in ["stop", "Atlas, stop", "wait"] {
        let (mut s, pe) = working_in_the_open();
        let fx = say(&mut s, 9, stop);
        assert!(has_cancel_planner(&fx), "{stop}");
        assert!(s.epoch.current() > pe, "{stop}");
        assert!(!s.rt.may_hold(), "{stop}");
    }
    let (mut s, _) = working_in_the_open();
    let fx = say(&mut s, 9, "Atlas, click Reply");
    assert!(has_cancel_planner(&fx), "a new request");
    assert_eq!(transcripts(&fx).len(), 1);
}

#[test]
fn with_the_key_held_or_the_name_required_a_new_sentence_is_a_new_request() {
    let mut s = Sim::new();
    planner_task(&mut s);
    s.advance(20_000);
    let fx = say(&mut s, 9, "find the bill of last month");
    assert!(has_cancel_planner(&fx));
}

#[test]
fn words_that_no_turn_saw_are_a_request_when_the_task_is_over() {
    let (mut s, _) = working_in_the_open();
    say(&mut s, 9, "click Reply");
    let fx = said_done(&mut s);
    let heard = transcripts(&fx).iter().any(|t| t.1 == "click Reply");
    assert!(heard, "{fx:?}");
    // But never the answer to a question that came after them.
    let (mut s, pe) = working_in_the_open();
    say(&mut s, 9, "the blue one");
    let end = PlannerEnd::Asked("Which one?".into());
    s.step(Input::PlannerEnded { epoch: pe, end });
    let fx = s.step(Input::PlannerDone { epoch: pe });
    assert!(transcripts(&fx).is_empty(), "{fx:?}");
    assert!(!s.rt.may_hold());
}

#[test]
fn a_stop_forgets_what_was_said_before_it() {
    let (mut s, _) = working_in_the_open();
    say(&mut s, 9, "and also close it");
    s.step(Input::Stop);
    s.advance(100);
    let fx = s.step(Input::Tick);
    assert!(transcripts(&fx).is_empty(), "{fx:?}");
    assert!(!s.rt.may_hold());
}

/// The voice thread moves the epoch on a spoken stop before the runtime has its words.
#[test]
fn nothing_starts_between_a_spoken_stop_and_its_words() {
    let (mut s, _) = working_in_the_open();
    say(&mut s, 9, "and also close it");
    s.epoch.bump();
    let fx = s.step(Input::Tick);
    assert!(transcripts(&fx).is_empty(), "{fx:?}");
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
}

#[test]
fn the_voice_thread_is_told_when_a_task_goes_on() {
    let (mut s, _) = working_in_the_open();
    assert!(s.epoch.goes_on());
    s.step(Input::Stop);
    assert!(!s.epoch.goes_on());
    let mut s = Sim::new();
    planner_task(&mut s);
    assert!(!s.epoch.goes_on(), "the key is held");
}
