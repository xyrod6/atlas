use proptest::prelude::*;

use super::super::{LineParser, Parsed};
use super::*;
use crate::atlas::action::Release;

fn when(line: &str) -> When {
    match parse_line(line) {
        Ok(Some(Cmd::When(w))) => *w,
        other => panic!("{line}: {other:?}"),
    }
}

fn cmd(line: &str) -> Do {
    Do::Cmd(parse_line(line).unwrap().unwrap())
}

#[test]
fn a_when_line_says_what_to_wait_for_what_to_do_and_how_long() {
    let w = when("when @7 <= 5 within 60: click @9; key return else: key esc");
    assert_eq!(
        w,
        When {
            each: false,
            who: Who::At(Ref(7)),
            test: Test::Number(Compare::AtMost, 5.0),
            within_s: 60,
            steps: vec![cmd("click @9"), cmd("key return")],
            otherwise: vec![cmd("key esc")],
        }
    );
    let w = when("when @7 is \"Go: now; go\": click it");
    assert_eq!(w.test, Test::Is("Go: now; go".to_string()));
    assert_eq!((w.within_s, w.steps), (DEFAULT_WITHIN, vec![Do::It]));
    assert!(w.otherwise.is_empty());
}

#[test]
fn each_is_for_every_time() {
    let w = when("when each @7 is 5: click @9");
    assert!(w.each && w.who == Who::At(Ref(7)));
    let w = when("when Each \"OK\" appears: click it");
    assert!(w.each && w.who == Who::Named("OK".to_string()));
    assert!(!when("when \"each\" appears: click it").each);
    assert!(parse_line("when each: click @9").is_err());
}

#[test]
fn every_condition_can_be_written() {
    let text = |t: &str| t.to_string();
    for (cond, who, test) in [
        ("@7 < 5", Who::At(Ref(7)), Test::Number(Compare::Under, 5.0)),
        ("[7] >5", Who::At(Ref(7)), Test::Number(Compare::Over, 5.0)),
        (
            "@7 >= -2.5",
            Who::At(Ref(7)),
            Test::Number(Compare::AtLeast, -2.5),
        ),
        ("@7 is 5", Who::At(Ref(7)), Test::Is(text("5"))),
        ("@7 == \"Go\"", Who::At(Ref(7)), Test::Is(text("Go"))),
        ("@7 has \"done\"", Who::At(Ref(7)), Test::Has(text("done"))),
        (
            "@7 contains \"done\"",
            Who::At(Ref(7)),
            Test::Has(text("done")),
        ),
        ("@7 enabled", Who::At(Ref(7)), Test::Enabled),
        ("@7 is enabled", Who::At(Ref(7)), Test::Enabled),
        ("@7 gone", Who::At(Ref(7)), Test::Gone),
        ("\"Save\" appears", Who::Named(text("Save")), Test::Appears),
        ("\"Save\" disappears", Who::Named(text("Save")), Test::Gone),
    ] {
        let w = when(&format!("When {cond} within 9s: click it"));
        assert_eq!((w.who, w.test, w.within_s), (who, test, 9), "{cond}");
    }
}

#[test]
fn steps_are_parted_only_where_a_command_begins() {
    let w = when("when @1 gone: key cmd+;; type \"a; click @2 else: b\"; release right;");
    assert_eq!(
        w.steps,
        [
            cmd("key cmd+;"),
            cmd("type \"a; click @2 else: b\""),
            Do::Cmd(Cmd::Release(Release::Key("right".to_string()))),
        ]
    );
}

#[test]
fn what_is_no_when_line_is_refused_and_a_sentence_is_prose() {
    for bad in [
        "when @7 <= 5",
        "when @7 <= 5:",
        "when @7 <= 5 click @9",
        "when @7: click @9",
        "when @7 <= five: click @9",
        "when 5 <= @7: click @9",
        "when \"Save\" is \"x\": click it",
        "when \"\" appears: click it",
        "when @7 is \"\": click it",
        "when @7 <= 5 within 0: click @9",
        "when @7 <= 5 within 301: click @9",
        "when @7 <= 5 for 30: click @9",
        "when @7 <= 5: say \"now\"",
        "when @7 <= 5: then click \"x\"",
        "when @7 <= 5: screenshot",
        "when @7 <= 5: when @8 gone: click @9",
        "when @7 <= 5: click @1; click @2; click @3; click @4; click @5",
        "when @7 <= 5: click @9 else:",
    ] {
        assert!(parse_line(bad).is_err(), "{bad}");
    }
    let prose = parse_line("When the page is there, I click it.");
    assert_eq!(prose, Err(LineError::Prose));
}

#[test]
fn a_when_line_counts_as_one_action_and_the_turn_goes_on_after_it() {
    let parsed = LineParser::new().feed(b"when @7 <= 5: click @9\nclick @3\ndone\n");
    let cmds: Vec<&Cmd> = (parsed.iter())
        .map(|p| match p {
            Parsed::Cmd { cmd, .. } => cmd,
            bad => panic!("{bad:?}"),
        })
        .collect();
    assert!(matches!(
        cmds[..],
        [Cmd::When(_), Cmd::Click(_), Cmd::Done(None)]
    ));
}

proptest! {
    #[test]
    fn reading_it_never_panics(rest in "[@0-9a-z<>=:;\" \\\\+é]{0,60}|\\PC{0,40}") {
        let _ = parse_line(&format!("when {rest}"));
        let _ = parse_line(&format!("when @1 gone: {rest}"));
    }

    #[test]
    fn a_text_is_never_taken_for_grammar(shown in "\\PC{1,20}", typed in "\\PC{0,20}") {
        prop_assume!(!shown.trim().is_empty());
        let json = |t: &str| serde_json::to_string(t).unwrap();
        let w = when(&format!("when @1 is {}: type {} else: key esc", json(&shown), json(&typed)));
        prop_assert_eq!(w.test, Test::Is(shown));
        prop_assert_eq!(w.steps, vec![Do::Cmd(Cmd::Type(None, typed))]);
        prop_assert_eq!(w.otherwise.len(), 1);
    }
}
