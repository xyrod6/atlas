// The parts of a sentence that short pauses cut into finals of their own: what of it is done, begun or still to do, and
// how the planner (and before it the small model) is told.

use super::*;

/// The first half `text` ran and was seen to work.
fn say_and_do(s: &mut Sim, session: u64, text: &str) {
    say(s, session, text);
    let fx = s.snap();
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
}

/// The last request that the planner was given, and the notes it came with.
fn last_request(s: &Sim) -> (String, Vec<String>) {
    let r = s.planner.started.last().expect("a planner turn");
    (r.msg.clone(), r.turn.last_turn.clone())
}

#[test]
fn a_request_by_itself_after_a_done_half_is_told_apart_from_the_note_about_that_half() {
    // "do not do it again" in Atlas's own wrapper would read like the user's words, and the small model would
    // never be asked.
    for (second, request) in [
        ("and then make it pink", "make it pink"),
        ("then make the title bigger.", "make the title bigger."),
        ("I want you to show me the drafts", "show me the drafts"),
        ("then I'd like you to find the bill", "find the bill"),
    ] {
        let mut s = Sim::new();
        say_and_do(&mut s, 1, "click Reply");
        s.advance(500);
        let fx = say(&mut s, 2, second);
        let whole = format!("click Reply {second}");
        let shown = |e: &Effect| matches!(e, Effect::Ui(UiEvent::Transcript { text, .. }) if *text == whole);
        assert!(fx.iter().any(shown), "{second}: {fx:?}");
        s.snap();
        let (msg, notes) = last_request(&s);
        assert_eq!(msg, request, "{second}");
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with(OPENED_EARLY), "{notes:?}");
        assert!(notes[0].contains("\"click Reply\""), "{notes:?}");
        assert!(notes[0].contains("Do not do it again"), "{notes:?}");
    }
}

#[test]
fn a_fragment_after_a_done_half_is_told_with_the_whole_sentence() {
    for second in ["the blue one", "plus 3", "add 3", "and then say hi to Anna"] {
        let mut s = Sim::new();
        say_and_do(&mut s, 1, "click Reply");
        s.advance(500);
        say(&mut s, 2, second);
        s.snap();
        assert_eq!(
            last_request(&s).0,
            format!(
                "The user said: \"click Reply {second}\". \"click Reply\" is already done: do not do it again. Do only the rest: \"{second}\"."
            )
        );
    }
}

#[test]
fn a_part_that_was_cut_off_before_it_did_anything_is_not_called_done() {
    let mut s = Sim::new();
    say_and_do(&mut s, 1, "click Reply");
    s.advance(500);
    say(&mut s, 2, "then make the title bigger");
    s.snap();
    // The planner has done nothing yet.
    for (session, more, want) in [
        (
            3,
            "and make it pink too",
            "make the title bigger and make it pink too",
        ),
        (
            4,
            "with a frame",
            "make the title bigger and make it pink too with a frame",
        ),
    ] {
        s.advance(500);
        say(&mut s, session, more);
        s.snap();
        let (msg, notes) = last_request(&s);
        assert_eq!(msg, want);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("\"click Reply\""), "{notes:?}");
        assert!(!notes[0].contains("title"), "{notes:?}");
    }
}

#[test]
fn every_part_that_is_done_is_named_and_only_those() {
    let mut s = Sim::new();
    say_and_do(&mut s, 1, "click Reply");
    s.advance(500);
    say(&mut s, 2, "then make the title bigger");
    s.snap();
    let pe = s.planner.started.last().unwrap().epoch;
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let mut fx = s.step(Input::PlannerSaidDone {
        epoch: pe,
        summary: None,
    });
    read_for_done(&mut s, &mut fx);
    s.advance(500);
    say(&mut s, 3, "and make it pink too");
    s.snap();
    let (msg, notes) = last_request(&s);
    assert_eq!(msg, "make it pink too");
    assert!(notes[0].starts_with(OPENED_EARLY), "{notes:?}");
    let both = "\"click Reply\", \"then make the title bigger\"";
    assert!(notes[0].contains(both), "{notes:?}");
}

#[test]
fn a_part_that_was_begun_and_cut_off_is_neither_done_nor_lost() {
    // By the planner, after its first press; and a click of which nobody has said yet what became of it.
    for (first, planner) in [("write a mail to Anna", true), ("click Reply", false)] {
        let mut s = Sim::new();
        say(&mut s, 1, first);
        let fx = s.snap();
        if planner {
            let pe = s.planner.started[0].epoch;
            let id = planner_press(&mut s, "Reply", pe);
            s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        } else {
            assert_eq!(performs(&fx).len(), 1, "{fx:?}");
        }
        s.advance(500);
        say(&mut s, 2, "then make the title bigger");
        s.snap();
        let (msg, notes) = last_request(&s);
        assert_eq!(msg, format!("{first} then make the title bigger"));
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(!notes[0].contains("already done"), "{notes:?}");
        let begun = format!("\"{first}\" was begun");
        assert!(notes[0].contains(&begun), "{notes:?}");
    }
}

/// The small model reads no notes: it must not be asked where one says that something was only begun.
#[test]
fn what_was_begun_after_a_done_part_is_for_the_planner_alone() {
    let mut s = Sim::new();
    say_and_do(&mut s, 1, "click Reply");
    s.advance(500);
    say(&mut s, 2, "then make the title bigger");
    s.snap();
    let pe = s.planner.started.last().unwrap().epoch;
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(500);
    say(&mut s, 3, "and make it pink too");
    s.snap();
    let (msg, notes) = last_request(&s);
    assert_eq!(msg, "then make the title bigger and make it pink too");
    assert!(!notes[0].starts_with(OPENED_EARLY), "{notes:?}");
    assert!(
        notes[0].contains("\"then make the title bigger\" was begun"),
        "{notes:?}"
    );
    let done = format!("{OPENED_EARLY} \"click Reply\". Do not do it again");
    assert!(notes[0].contains(&done), "{notes:?}");
}

#[test]
fn a_command_the_grammar_knows_does_not_push_aside_the_half_before_it() {
    let mut s = Sim::new();
    say(&mut s, 1, "write a mail to Anna");
    s.snap();
    s.advance(500);
    say(&mut s, 2, "then click Reply");
    let fx = s.snap();
    assert!(!has_perform(&fx), "{fx:?}");
    let (msg, notes) = last_request(&s);
    assert_eq!(msg, "write a mail to Anna then click Reply");
    assert!(notes.is_empty(), "{notes:?}");

    // After a half that is done it is a command of its own, and local.
    let mut s = Sim::new();
    say_and_do(&mut s, 1, "click Reply");
    s.advance(500);
    say(&mut s, 2, "then click Get Mail");
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
    assert!(s.planner.started.is_empty());
}

#[test]
fn a_then_never_approves_or_skips_a_confirmation() {
    let buttons = || FakeDesktop::with_items(&[("AXButton", "Send"), ("AXButton", "Reply")]);
    for second in ["then click Reply", "then send it", "then do it", "then yes"] {
        let mut s = Sim::new();
        s.desk = buttons();
        say(&mut s, 1, "click Send");
        let fx = s.snap();
        assert_eq!(asks(&fx).len(), 1, "{fx:?}");
        s.advance(500);
        let mut fx = say(&mut s, 2, second);
        fx.extend(s.snap());
        assert!(!has_perform(&fx), "{second}: {fx:?}");
    }
    let mut s = Sim::new();
    s.desk = buttons();
    say(&mut s, 1, "then I want you to click Send");
    let fx = s.snap();
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    assert!(!has_perform(&fx), "{fx:?}");
}

#[test]
fn what_was_denied_is_not_told_as_something_to_go_on_with() {
    // Said, and by the button.
    for by_voice in [true, false] {
        let mut s = Sim::new();
        s.desk = FakeDesktop::with_items(&[("AXButton", "Send"), ("AXButton", "Reply")]);
        say_and_do(&mut s, 1, "click Reply");
        s.advance(200);
        say(&mut s, 2, "then click Send");
        let fx = s.snap();
        let id = asks(&fx)[0].id.clone();
        s.advance(200);
        if by_voice {
            say(&mut s, 3, "no");
        } else {
            s.confirm(&id, ConfirmAnswer::Deny);
        }
        s.advance(200);
        say(&mut s, 4, "and make it pink too");
        s.snap();
        let (msg, notes) = last_request(&s);
        assert!(!msg.contains("Send"), "{by_voice}: {msg}");
        assert!(!notes.iter().any(|n| n.contains("Send")), "{notes:?}");
    }
}
