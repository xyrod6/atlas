//! Turns that a model with commands gets although they are not plain steps of its own, and what stays the planner's.

use super::commands_tests::{
    asked, at, command, did, key, led_as, play, screen, so_far, unsure, DONE, READY, TWO,
};
use super::forms::wanted;
use super::hand::{one_click, Control};
use super::hand_tests::{said_done, Rig};
use super::steps::{refusal, unfit_with_commands, Twice};
use super::steps_tests::picks;
use crate::atlas::action::Action;
use crate::atlas::model::{NodeId, PageState, Rect, Snapshot};
use crate::atlas::runtime::{Input, TurnInfo};

const GAPS: &str = r#"{"ready": true, "steps": 0.95, "commands": true, "gaps": true}"#;
const GAP: &str = "did something else here";
const CROP: &str = "clicked AXButton \"Crop\"";
const SAVE: &str = "clicked AXButton \"Save\"";
/// A key without a name in the menu bar.
const NAMELESS: &str = "key shift+return";

fn sure_done() -> String {
    r#""pick": "done", "p": 1.0"#.to_string()
}

fn writes(text: &str) -> String {
    format!(r#""text": "{text}""#)
}

fn planned(r: &Rig) -> usize {
    r.planned().lines().count()
}

fn questions(r: &Rig) -> usize {
    asked(r).lines().count()
}

fn looks(got: &[Input]) -> bool {
    matches!(got, [Input::PlannerReplan { .. }])
}

fn two(text: &str) -> Snapshot {
    screen(&["Crop", "Save"], text)
}

/// `buttons` with a place on the screen, the last one below the window.
fn placed(buttons: &[&str], text: &str) -> Snapshot {
    let mut s = screen(buttons, text);
    let at = |y| {
        Some(Rect {
            x: 10.0,
            y,
            w: 100.0,
            h: 20.0,
        })
    };
    s.nodes[0].frame = Some(Rect {
        x: 0.0,
        y: 0.0,
        w: 800.0,
        h: 600.0,
    });
    for (i, n) in s.nodes.iter_mut().enumerate().skip(1) {
        n.frame = at(i as f64 * 25.0);
    }
    s.nodes.last_mut().unwrap().frame = at(900.0);
    s
}

fn cut(mut s: Snapshot) -> Snapshot {
    (s.complete, s.cut) = (false, true);
    s
}

#[test]
fn a_step_that_cannot_be_told_is_told_as_something_else_and_the_model_goes_on() {
    for (says, before) in [
        (NAMELESS.to_string(), GAP.to_string()),
        (
            format!("click @1\n{NAMELESS}\nclick @2"),
            format!("{CROP}; {GAP}; {SAVE}"),
        ),
        (
            "rightclick @1\nkey f5 x3".to_string(),
            format!("{GAP}; {GAP}"),
        ),
    ] {
        let answers = [unsure(), picks(2)];
        let mut r = led_as(GAPS, &[&says, "done"], &answers, Vec::new(), None);
        let now = |i: &str| screen(&["Crop", "Save", "Send off"], i);
        r.go(TWO, at(0), now("1"));
        r.go(TWO, at(1), now("2"));
        assert_eq!(so_far(&r), ["nothing", &before], "{says}");
    }
    let mut r = led_as(
        GAPS,
        &[NAMELESS, "done"],
        &[unsure(), picks(1)],
        vec![],
        None,
    );
    r.go(TWO, at(0), two("1"));
    let got = r.go(TWO, at(1), two("2"));
    assert_eq!(did(&got), [Action::Press], "the model's");
    assert_eq!(planned(&r), 1);
}

#[test]
fn of_a_turn_that_stopped_after_a_key_that_cannot_be_told_nothing_else_is_told() {
    let says = [&format!("{NAMELESS} x3\nclick @1"), "done"];
    let mut r = led_as(GAPS, &says, &[unsure(), unsure()], Vec::new(), None);
    r.go(TWO, at(0), two("1"));
    let halted = TurnInfo {
        halted: true,
        unverified: true,
        sent: Some(vec![true; 3]),
        ..at(1)
    };
    r.go(TWO, halted, two("2"));
    r.go(TWO, at(2), two("3"));
    assert_eq!(so_far(&r), ["nothing", GAP]);
}

#[test]
fn after_a_text_that_went_out_in_part_the_planner_has_the_next_turn_and_then_the_model() {
    let says = ["type @1 \"plans\"", "wait 100", "done"];
    let mut r = led_as(GAPS, &says, &[unsure(), unsure()], Vec::new(), None);
    let now = |i: &str| {
        let mut s = screen(&["Body", "Save"], i);
        s.nodes[2].role = "AXTextField".to_string();
        s
    };
    r.go(TWO, at(0), now("1"));
    let in_part = TurnInfo {
        halted: true,
        unverified: true,
        sent: None,
        ..at(1)
    };
    r.go(TWO, in_part, now("2"));
    assert_eq!((planned(&r), questions(&r)), (2, 1));
    r.go(TWO, at(2), now("3"));
    assert_eq!(so_far(&r), ["nothing", GAP]);
}

fn ends(says: &[&str], unverified: bool) -> bool {
    let mut answers = vec![unsure(); says.len()];
    answers.push(sure_done());
    let says = [says, &["done"]].concat();
    let mut r = led_as(GAPS, &says, &answers, Vec::new(), None);
    for i in 0..says.len() as u32 {
        let turn = TurnInfo {
            unverified: unverified && i == 1,
            ..at(i)
        };
        r.go(TWO, turn, two(&i.to_string()));
    }
    assert_eq!(questions(&r), says.len());
    planned(&r) == says.len() - 1
}

#[test]
fn that_all_is_done_is_not_believed_right_after_such_a_step() {
    assert!(ends(&["click @1"], false), "without one");
    assert!(!ends(&[NAMELESS], false));
    assert!(!ends(&[&format!("{NAMELESS}\nclick @1")], false));
    assert!(ends(&[NAMELESS, "click @1"], false));
    assert!(!ends(&[NAMELESS, "click @1"], true), "nor seen to work");
}

type Placed = fn(&mut Snapshot);

fn ends_with_text(place: Placed, says: &[&str], holds: &[&str]) -> bool {
    let msg = "open it and type plans";
    let mut answers = vec![unsure(); says.len()];
    answers.push(sure_done());
    let lines = [says, &["done"]].concat();
    let mut r = led_as(GAPS, &lines, &answers, Vec::new(), None);
    for (i, value) in holds.iter().enumerate() {
        let mut s = screen(&["Name", "Open"], &i.to_string());
        s.nodes[2].role = "AXTextField".to_string();
        s.nodes[2].value = Some(value.to_string());
        s.focus = Some(s.nodes[2].id);
        place(&mut s);
        r.go(msg, at(i as u32), s);
    }
    assert_eq!(questions(&r), holds.len(), "{says:?}");
    planned(&r) == says.len()
}

fn in_finder(s: &mut Snapshot) {
    s.app.bundle_id = "com.apple.finder".to_string();
}
/// The cursor is not in the field any more once the text is.
fn elsewhere(s: &mut Snapshot) {
    if s.nodes[2].value.as_deref() == Some("plans") {
        s.focus = Some(s.nodes[3].id);
    }
}
fn search(s: &mut Snapshot) {
    s.nodes[2].subrole = Some("AXSearchField".to_string());
}
fn search_with_results(s: &mut Snapshot) {
    search(s);
    if s.nodes[2].value.as_deref() == Some("plans") {
        let mut found = s.nodes[1].clone();
        found.id = NodeId(s.nodes.len() as u32);
        found.title = "Plans for May".to_string();
        s.nodes.push(found);
    }
}
fn in_cell(s: &mut Snapshot) {
    let mut cell = s.nodes[2].clone();
    cell.id = NodeId(s.nodes.len() as u32);
    (cell.role, cell.title, cell.value) = ("AXCell".to_string(), String::new(), None);
    cell.actions = Vec::new();
    s.nodes[2].parent = Some(cell.id);
    s.nodes.push(cell);
}
fn message(s: &mut Snapshot) {
    s.nodes[2].desc = "Message".to_string();
}
fn on_a_page(s: &mut Snapshot) {
    s.app.bundle_id = "com.apple.Safari".to_string();
    s.nodes[0].role = "AXWebArea".to_string();
}
fn small_box(s: &mut Snapshot) {
    s.nodes[2].role = "AXTextArea".to_string();
    s.nodes[2].frame = Some(Rect {
        x: 0.0,
        y: 0.0,
        w: 300.0,
        h: 40.0,
    });
}
fn terminal(s: &mut Snapshot) {
    s.nodes[2].role = "AXTextArea".to_string();
    s.app.bundle_id = "com.googlecode.iterm2".to_string();
}

#[test]
fn while_text_may_wait_for_return_the_model_ends_nothing() {
    let name = "type @1 \"plans\"";
    let cases: [(&str, Placed, &[&str], &[&str]); 22] = [
        (
            "a search without return, results shown",
            search_with_results,
            &[name],
            &["", "plans"],
        ),
        ("a setting", |_| (), &[name], &["", "plans"]),
        (
            "a setting after return, applied or not",
            |_| (),
            &[name, "key return"],
            &["", "plans", "plans"],
        ),
        (
            "a setting, and a click",
            |_| (),
            &[name, "click @2"],
            &["", "plans", "plans"],
        ),
        (
            "nobody knows where the cursor is",
            |s| s.focus = None,
            &[name],
            &["", "plans"],
        ),
        (
            "a rename, the cursor elsewhere",
            |s| {
                in_finder(s);
                elsewhere(s);
            },
            &[name],
            &["", "plans"],
        ),
        (
            "a search, the cursor elsewhere",
            |s| {
                search(s);
                elsewhere(s);
            },
            &[name],
            &["", "plans"],
        ),
        (
            "a cell, the cursor elsewhere",
            |s| {
                in_cell(s);
                elsewhere(s);
            },
            &[name],
            &["", "plans"],
        ),
        (
            "a message, the cursor elsewhere",
            |s| {
                message(s);
                elsewhere(s);
            },
            &[name],
            &["", "plans"],
        ),
        (
            "a search on a page",
            |s| {
                on_a_page(s);
                search(s);
            },
            &[name],
            &["", "plans"],
        ),
        (
            "a message on a page",
            |s| {
                on_a_page(s);
                message(s);
            },
            &[name],
            &["", "plans"],
        ),
        (
            "a rename",
            in_finder,
            &["key return\ntype @1 \"plans\""],
            &["old", "plans"],
        ),
        (
            "in two turns",
            in_finder,
            &["key return", name],
            &["old", "old", "plans"],
        ),
        (
            "a new folder",
            in_finder,
            &["click @2", "type \"plans\""],
            &["new", "new", "plans"],
        ),
        (
            "return left the cursor there",
            in_finder,
            &[name, "key return"],
            &["", "plans", "plans"],
        ),
        (
            "another step in between",
            in_finder,
            &[name, "click @2"],
            &["", "plans", "plans"],
        ),
        ("a search", search, &[name], &["", "plans"]),
        ("a cell", in_cell, &[name], &["", "plans"]),
        ("a message", message, &[name], &["", "plans"]),
        (
            "a line break in it",
            message,
            &[name, "key return"],
            &["", "plans", "plans\n"],
        ),
        (
            "in a small box",
            small_box,
            &[name, "key return"],
            &["", "plans", "plans\n"],
        ),
        ("in a terminal", terminal, &[name], &["", "$ plans"]),
    ];
    let ended = cases.into_iter();
    let ended = ended.filter(|(_, place, says, holds)| ends_with_text(*place, says, holds));
    let ended: Vec<&str> = ended.map(|c| c.0).collect();
    assert!(ended.is_empty(), "{ended:?}");
}

#[test]
fn text_that_waits_for_nothing_ends_the_task_as_before() {
    let (name, sent) = ("type @1 \"plans\"", "type @1 \"plans\"\nkey return");
    let cases: [(&str, Placed, &[&str], &[&str]); 7] = [
        (
            "a search after return, the cursor still in it",
            search_with_results,
            &[sent],
            &["", "plans"],
        ),
        (
            "a field that the cursor left",
            elsewhere,
            &[name],
            &["", "plans"],
        ),
        (
            "another field of a page",
            on_a_page,
            &[name],
            &["", "plans"],
        ),
        (
            "a new name that was confirmed",
            |s| {
                in_finder(s);
                elsewhere(s);
            },
            &[sent],
            &["", "plans"],
        ),
        (
            "a search that ran",
            |s| {
                search(s);
                elsewhere(s);
            },
            &[sent],
            &["", "plans"],
        ),
        ("a message that was sent", message, &[sent], &["", ""]),
        (
            "in a later turn",
            message,
            &[name, "key return"],
            &["", "plans", ""],
        ),
    ];
    let goes_on = cases.into_iter();
    let goes_on = goes_on.filter(|(_, place, says, holds)| !ends_with_text(*place, says, holds));
    let goes_on: Vec<&str> = goes_on.map(|c| c.0).collect();
    assert!(goes_on.is_empty(), "{goes_on:?}");
}

#[test]
fn while_a_dialog_or_a_menu_is_open_the_model_ends_nothing() {
    let ends = |open: Placed| {
        let answers = [unsure(), sure_done()];
        let mut r = led_as(GAPS, &["click @1", "done"], &answers, Vec::new(), None);
        r.go(TWO, at(0), two("1"));
        let mut s = two("2");
        open(&mut s);
        r.go(TWO, at(1), s);
        assert_eq!(questions(&r), 2);
        planned(&r) == 1
    };
    assert!(ends(|_| ()));
    assert!(!ends(|s| s.nodes[3].role = "AXSheet".to_string()));
    assert!(!ends(|s| s.nodes[3].role = "AXMenu".to_string()));
    assert!(!ends(|s| s.nodes[3].subrole = Some("AXDialog".to_string())));
}

#[test]
fn no_text_is_typed_a_second_time_after_such_a_step() {
    let msg = "put plans and then Maria in and save it";
    let typed = "type \"plans\"";
    for (says, text, label, goes) in [
        (typed, "Maria", "x", true),
        (typed, "plans", "x", false),
        (typed, "Plans", "x", false),
        (NAMELESS, "Maria", "x", true),
        (NAMELESS, "Maria", "maria was here", false),
        ("click @2", "Maria", "maria was here", true),
    ] {
        let answers = [unsure(), picks(0), writes(text)];
        let mut r = led_as(GAPS, &[says, "done"], &answers, Vec::new(), None);
        let now = |label: &str| {
            let mut s = screen(&["Name", "Save"], label);
            s.nodes[2].role = "AXTextField".to_string();
            s
        };
        r.go(msg, at(0), now("1"));
        let got = r.go(msg, at(1), now(label));
        let want = goes.then(|| Action::TypeText(text.to_string()));
        assert_eq!(did(&got), Vec::from_iter(want), "{says} {text} {label}");
        assert_eq!(planned(&r), if goes { 1 } else { 2 });
    }
}

/// The screen's last button is out of view.
fn made(msg: &str, buttons: &[&str], pick: String) -> Vec<Action> {
    let menu = vec![command("Memory", "cmd+m")];
    let (mut r, _) = play(READY, &[pick], Some(menu));
    let got = did(&r.go(msg, at(0), cut(placed(buttons, "1"))));
    assert_eq!(planned(&r), usize::from(got.is_empty()), "{msg}");
    got
}

#[test]
fn on_a_screen_that_was_cut_off_a_control_that_the_request_names_is_clicked() {
    let all = ["Memory", "Reply", "Folder", "Energy"];
    for (msg, i, goes) in [
        ("go to the memory page and filter the list", 0, true),
        ("Atlas, open Memory", 0, true),
        // Its name is only a part of what is asked for, which may be what was not read.
        ("reply all", 1, false),
        ("make a new folder", 2, false),
        ("show me what uses the most memory", 0, false),
        ("show me the running programs", 0, false),
        ("go back", 1, false),
        ("open Energy", 3, false),
    ] {
        assert_eq!(made(msg, &all, picks(i)).len(), usize::from(goes), "{msg}");
    }
    let twins = ["Memory", "Memory", "x"];
    assert!(made("open Memory", &twins, picks(0)).is_empty());
    for pick in [
        picks(4),
        r#""pick": "planner", "p": 1.0"#.to_string(),
        sure_done(),
        r#""pick": 0, "p": 0.94"#.to_string(),
    ] {
        assert!(made("open Memory", &all, pick.clone()).is_empty(), "{pick}");
    }
}

/// Cut off, but all that is in view was read.
fn cut_below(s: Snapshot) -> Snapshot {
    Snapshot {
        view_cut: false,
        ..cut(s)
    }
}

fn made_in_view(msg: &str, pick: String) -> (Vec<Action>, bool) {
    let menu = vec![command("Running Programs", "cmd+p")];
    let (mut r, _) = play(READY, &[pick], Some(menu));
    let all = ["Memory", "Reply", "Folder", "Energy"];
    let got = did(&r.go(msg, at(0), cut_below(placed(&all, "1"))));
    assert_eq!(planned(&r), usize::from(got.is_empty()), "{msg}");
    (got, questions(&r) > 0)
}

#[test]
fn where_all_in_view_was_read_a_step_needs_no_name_in_the_request() {
    let msg = "show me the running programs";
    assert_eq!(made_in_view(msg, picks(0)), (vec![Action::Press], true));
    assert_eq!(made_in_view(msg, picks(4)), (key("cmd+p"), true));
    for pick in [
        // Out of view: what was not read beside it may be meant.
        picks(3),
        r#""pick": "planner", "p": 1.0"#.to_string(),
        r#""pick": 0, "p": 0.94"#.to_string(),
        sure_done(),
    ] {
        assert_eq!(made_in_view(msg, pick.clone()), (vec![], true), "{pick}");
    }
}

#[test]
fn a_request_that_goes_beyond_what_is_in_view_is_the_planners_on_a_screen_that_was_cut_off() {
    for msg in [
        "show me all the running programs",
        "tick every box",
        "move the remaining files",
        "open the second chapter",
        "go to the end of the list",
        "open the first chapter",
        "open the 3rd chapter",
        "go to the start of the list",
        "show me the others",
        "show me several programs",
        "open the middle chapter",
    ] {
        assert_eq!(made_in_view(msg, picks(0)), (vec![], false), "{msg}");
    }
    let msg = "open Memory and show all of it";
    assert_eq!(made_in_view(msg, picks(0)), (vec![Action::Press], true));
    assert_eq!(made_in_view(msg, picks(1)), (vec![], true));
}

fn ends_on(msg: &str, answer: &str, turn: TurnInfo, then: Snapshot) -> bool {
    let answers = [picks(0), answer.to_string()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    assert_eq!(did(&r.go(msg, at(0), placed(&["Crop", "x"], "1"))).len(), 1);
    let over = said_done(&r.go(msg, turn, then));
    over && planned(&r) == 0
}

#[test]
fn that_all_is_done_is_believed_where_all_in_view_was_read_and_never_of_what_is_out_of_view() {
    let now = |i: &str| placed(&["Crop", "x"], i);
    let sure = &sure_done();
    let msg = "crop the picture";
    assert!(ends_on(msg, sure, at(1), cut_below(now("2"))));
    assert!(!ends_on(msg, sure, at(1), cut(now("2"))));
    // Less certain than it has to be there, but enough on a screen that was read to its end.
    assert!(!ends_on(msg, DONE, at(1), cut_below(now("2"))));
    assert!(ends_on(msg, DONE, at(1), now("2")));
    for msg in [
        "crop all the pictures",
        "crop both",
        "crop the three of them",
    ] {
        assert!(!ends_on(msg, sure, at(1), cut_below(now("2"))), "{msg}");
        assert!(ends_on(msg, sure, at(1), now("2")), "{msg}");
    }
    // The click was not seen to do anything, and another end of the tree says nothing about that.
    let unverified = || TurnInfo {
        unverified: true,
        ..at(1)
    };
    assert!(!ends_on(msg, sure, unverified(), cut_below(now("2"))));
    assert!(ends_on(msg, sure, unverified(), now("2")));
}

#[test]
fn a_step_that_shows_nothing_is_not_repeated_for_ever_on_a_screen_that_was_cut_off() {
    let answers = vec![picks(0); 8];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let mut made = 0;
    for i in 0..8 {
        let turn = TurnInfo {
            unverified: i > 0,
            ..at(i)
        };
        let now = cut_below(placed(&["Next", "x"], &i.to_string()));
        made += did(&r.go("press next until", turn, now)).len();
    }
    assert!(made <= 3, "{made}");
}

fn typed_into(msg: &str, field: &str, text: &str, whole: bool) -> Vec<Action> {
    let answers = [picks(0), writes(text)];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let mut s = placed(&[field, "x"], "1");
    s.nodes[2].role = "AXTextField".to_string();
    let got = did(&r.go(msg, at(0), if whole { s } else { cut_below(s) }));
    assert_eq!(planned(&r), usize::from(got.is_empty()), "{msg}");
    got
}

#[test]
fn a_control_that_the_request_tells_from_others_of_its_name_is_the_planners_on_a_screen_that_was_cut_off(
) {
    let types = || vec![Action::TypeText("Vienna".to_string())];
    let msg = "put Vienna in the shipping city";
    assert_eq!(typed_into(msg, "City", "Vienna", false), []);
    assert_eq!(typed_into(msg, "City", "Vienna", true), types());
    for (msg, field) in [
        ("put Vienna in the city", "City"),
        (msg, "Shipping city"),
        (msg, "Town"),
    ] {
        let got = typed_into(msg, field, "Vienna", false);
        assert_eq!(got, types(), "{msg} {field}");
    }
    for (msg, name, goes) in [
        ("open the comment from Anna", "Comment", false),
        ("add the milk to the cart", "Add to cart", false),
        ("call the home phone", "Phone", false),
        ("open the comment", "Comment", true),
        ("go to the reply page and thank Anna", "Reply", true),
        ("move plan-2.txt to the bin", "plan-2.txt", true),
        ("make cell B3 bold", "B3", true),
    ] {
        for whole in [true, false] {
            let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
            let s = placed(&[name, "x"], "1");
            let got = did(&r.go(msg, at(0), if whole { s } else { cut_below(s) }));
            assert_eq!(got.len(), usize::from(whole || goes), "{msg} {whole}");
        }
    }
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    let now = cut_below(placed(&["Reply", "x"], "1"));
    let msg = "find the comment from Anna and reply";
    assert!(did(&r.go(msg, at(0), now)).is_empty());
    let says = ["click @1", "done"];
    let mut r = led_as(READY, &says, &[unsure(), picks(1)], Vec::new(), None);
    let now = |i: &str| cut_below(placed(&["Comment from Anna", "Reply", "x"], i));
    r.go(msg, at(0), now("1"));
    assert_eq!(did(&r.go(msg, at(1), now("2"))), [Action::Press]);
}

#[test]
fn of_several_things_the_model_does_not_say_that_all_is_done_on_a_screen_that_was_cut_off() {
    for whole in [true, false] {
        let answers = [picks(0), picks(1), picks(2), sure_done()];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        for i in 0..4 {
            let s = placed(&["Milk", "Eggs", "Bread", "x"], &i.to_string());
            let got = r.go(
                "tick the boxes",
                at(i),
                if whole { s } else { cut_below(s) },
            );
            assert_eq!(did(&got).len(), usize::from(i < 3), "{i}");
        }
        assert_eq!((questions(&r), planned(&r)), (4, usize::from(!whole)));
    }
    let now = |i: &str| placed(&["Crop", "x"], i);
    let sure = &sure_done();
    for (msg, ends) in [
        ("crop the pictures", false),
        ("crop the PDFs", false),
        ("crop several", false),
        ("crop a few", false),
        ("crop them", false),
        ("crop page 7", false),
        ("crop the 7th", false),
        ("crop it in Photos", true),
        ("crop notes-7.png", true),
        ("crop the address", true),
    ] {
        let shown = "Page 7 and the 7th";
        assert_eq!(
            ends_on(msg, sure, at(1), cut_below(now(shown))),
            ends,
            "{msg}"
        );
        assert!(ends_on(msg, sure, at(1), now(shown)), "{msg}");
    }
}

#[test]
fn what_was_typed_counts_as_done_on_a_screen_that_was_cut_off() {
    for (msg, text) in [("type 45", "45"), ("type apples", "apples")] {
        let answers = [picks(0), writes(text), sure_done()];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        let now = |value: &str, i: &str| {
            let mut s = placed(&["Amount", "x"], i);
            s.nodes[2].role = "AXTextField".to_string();
            s.nodes[2].value = (!value.is_empty()).then(|| value.to_string());
            cut_below(s)
        };
        assert_eq!(did(&r.go(msg, at(0), now("", "1"))).len(), 1);
        assert!(said_done(&r.go(msg, at(1), now(text, "2"))), "{msg}");
    }
}

/// Time cuts it off at another place each time, so another tree does not show that the planner's step did something.
#[test]
fn a_step_of_the_planner_that_was_not_seen_is_looked_for_once_more_on_a_screen_that_was_cut_off() {
    for (whole, unverified, look) in [
        (false, true, true),
        (false, false, false),
        (true, true, false),
    ] {
        let answers = [unsure(), picks(1)];
        let mut r = led_as(READY, &["click @1", "done"], &answers, Vec::new(), None);
        let now = |i: &str| {
            let s = placed(&["Crop", "Save", "x"], i);
            if whole {
                s
            } else {
                cut_below(s)
            }
        };
        r.go(TWO, at(0), now("1"));
        let turn = TurnInfo {
            unverified,
            ..at(1)
        };
        let got = r.go(TWO, turn, now("2"));
        assert_eq!(looks(&got), look, "{whole} {unverified}");
        let got = if look {
            r.go(TWO, at(2), now("3"))
        } else {
            got
        };
        assert_eq!(did(&got), [Action::Press], "{whole} {unverified}");
        assert_eq!(planned(&r), 1);
    }
}

#[test]
fn after_a_step_that_cannot_be_told_no_text_is_typed_on_a_screen_that_was_cut_off() {
    let msg = "put plans and then Maria in and save it";
    for (whole, goes) in [(true, 1), (false, 0)] {
        let answers = [unsure(), picks(0), writes("Maria")];
        let mut r = led_as(GAPS, &[NAMELESS, "done"], &answers, Vec::new(), None);
        let now = |i: &str| {
            let mut s = placed(&["Name", "Save", "x"], i);
            s.nodes[2].role = "AXTextField".to_string();
            s
        };
        r.go(msg, at(0), now("1"));
        let then = if whole { now("2") } else { cut_below(now("2")) };
        assert_eq!(did(&r.go(msg, at(1), then)).len(), goes);
        assert_eq!(questions(&r), 3, "also for the text");
    }
}

#[test]
fn return_goes_out_where_all_in_view_was_read_and_the_focus_is_known() {
    for (view_cut, focus, goes) in [
        (false, Some(NodeId(2)), true),
        (true, Some(NodeId(2)), false),
        (false, None, false),
    ] {
        let menu = vec![command("Open", "return")];
        let (mut r, _) = play(READY, &[picks(1)], Some(menu));
        let mut s = screen(&["Crop"], "1");
        (s.complete, s.view_cut, s.focus) = (false, view_cut, focus);
        let got = did(&r.go("crop it and open it", at(0), s));
        assert_eq!(
            got.len(),
            usize::from(goes),
            "{view_cut} {focus:?}: {got:?}"
        );
    }
}

/// A scroll of the planner's is no step, a page key is one that cannot be told.
#[test]
fn after_a_scroll_on_a_screen_that_was_cut_off_the_model_goes_on_and_does_not_end_the_task() {
    let now = |i: &str| cut_below(placed(&["Crop", "Save", "x"], i));
    for (says, before) in [
        ("click @1\nscroll down", CROP.to_string()),
        ("click @1\nkey pagedown", format!("{CROP}; {GAP}")),
    ] {
        for look in [false, true] {
            for (answer, goes) in [(picks(1), true), (sure_done(), false)] {
                let answers = [unsure(), answer];
                let mut r = led_as(GAPS, &[says, "done"], &answers, Vec::new(), None);
                r.go(TWO, at(0), now("1"));
                if look {
                    assert!(looks(&r.go(TWO, at(1), now("1"))), "{says}");
                }
                let got = r.go(TWO, at(1 + u32::from(look)), now("2"));
                assert_eq!(so_far(&r), ["nothing", &before], "{says} {look}");
                assert_eq!(did(&got).len(), usize::from(goes), "{says} {look}");
                assert_eq!(planned(&r) == 1, goes, "{says} {look}");
            }
        }
    }
}

#[test]
fn a_model_without_commands_is_asked_where_all_in_view_was_read() {
    let old = r#"{"ready": true, "steps": 0.95}"#;
    let msg = "open Crop and save the picture";
    let now = || placed(&["Crop", "Save", "x"], "1");
    for (s, asks) in [(cut_below(now()), 1), (cut(now()), 0)] {
        let (mut r, _) = play(old, &[picks(0)], None);
        r.go(msg, at(0), s);
        assert_eq!((questions(&r), planned(&r)), (asks, 1 - asks));
    }
}

fn goes(msg: &str, buttons: &[&str], picked: &[usize]) -> (Vec<String>, bool) {
    let answers: Vec<String> = picked.iter().map(|i| picks(*i)).collect();
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let mut names = Vec::new();
    for (i, pick) in (0..).zip(picked) {
        let got = did(&r.go(msg, at(i), screen(buttons, &i.to_string())));
        if got.is_empty() {
            break;
        }
        assert_eq!(got, [Action::Press], "{msg}");
        names.push(buttons[*pick].to_string());
    }
    (names, planned(&r) > 0)
}

#[test]
fn a_step_that_waits_for_something_is_the_planners_and_those_before_it_are_not() {
    for msg in [
        "Press Start. Then press Catch when the counter shows 5 or less",
        "press Start and then press Catch as soon as the light is on",
        "press Start, then press Catch once the bar is full",
        "press Start, then press Catch after the bell rings",
        "press Start. Press Catch while the light is on.",
        "press Start, then press Catch every time the light turns on",
        "press Start, then press Catch before the counter reaches zero",
        "press Start, then press Catch in ten seconds",
        "press Start, then press Catch at 5",
        "press Start, then when the counter shows 5 press Catch",
    ] {
        let got = goes(msg, &["Start", "Catch"], &[0, 1]);
        assert_eq!(got, (vec!["Start".to_string()], true), "{msg}");
    }
    for msg in [
        "press Catch when the counter shows 5 or less",
        "when the counter shows 5, press Catch",
        "press Catch until the counter shows 5",
        "press Catch unless the light is off",
        "press Catch if the light is on",
        "press Catch. But only when the light is on",
        "press Catch, when the light is on",
        "after ten seconds press Catch",
        "as soon as the light is on press Catch and then press Start",
        "press Catch at noon",
    ] {
        assert_eq!(
            answered(msg, &["Catch", "Start"], 0),
            (false, false),
            "{msg}"
        );
    }
}

#[test]
fn a_request_with_a_step_that_waits_ends_only_with_the_planner() {
    let msg = "Press Start. Then press Catch when the counter shows 5 or less";
    let (mut r, _) = play(READY, &[picks(0), sure_done(), picks(1)], Some(Vec::new()));
    let now = |i: &str| screen(&["Start", "Catch"], i);
    r.go(msg, at(0), now("1"));
    let question = asked(&r);
    assert!(question.contains("Request: Press Start\\n"), "{question}");
    let got = r.go(msg, at(1), now("2"));
    assert!(did(&got).is_empty(), "{got:?}");
    assert!(r.planned().contains("already done for this request"));
    assert!(r.planned().contains("when the counter shows 5 or less"));
    let asked = questions(&r);
    r.go(msg, at(2), now("3"));
    assert_eq!((questions(&r), planned(&r)), (asked, 2));
}

#[test]
fn plain_steps_are_still_the_models() {
    for msg in [
        "press Start",
        "press Start once",
        "click Start then close it",
        "press Start, then press Catch",
        "press Start and press Catch at once",
    ] {
        let (names, asked) = goes(msg, &["Start", "Catch"], &[0]);
        assert_eq!((names.len(), asked), (1, false), "{msg}");
    }
    let got = goes(
        "click Save then close the window",
        &["Save", "Close"],
        &[0, 1],
    );
    assert_eq!(got, (vec!["Save".to_string(), "Close".to_string()], false));
}

fn answered(msg: &str, buttons: &[&str], pick: usize) -> (bool, bool) {
    let (mut r, _) = play(READY, &[picks(pick)], Some(Vec::new()));
    let got = did(&r.go(msg, at(0), screen(buttons, "1")));
    (questions(&r) > 0, !got.is_empty())
}

#[test]
fn a_word_that_keeps_a_request_from_the_model_does_not_where_a_control_is_called_so() {
    for (msg, name) in [
        ("turn on the left lamp", "Left lamp"),
        ("make it red", "Red"),
        ("go to the last page", "Last page"),
        ("show me the latest stories", "Latest"),
        ("Play the latest episode of The Daily", "Latest Episode"),
        ("switch to the other tab and save it", "Other"),
        ("press try again and save it", "Try Again"),
        ("open how it works and save it", "How it works"),
        ("switch the page to Spanish and save it", "Spanish"),
        ("jump to today and show the week", "Today"),
        ("please reply to this mail and save it", "Reply"),
    ] {
        let screen = [name, "Something else"];
        assert_eq!(answered(msg, &screen, 0), (true, true), "{msg}");
        assert_eq!(answered(msg, &screen, 1), (true, false), "{msg}");
        let other = ["Something else", "Memory"];
        assert_eq!(answered(msg, &other, 0), (false, false), "{msg}");
    }
    let msg = "jump to today and show the week";
    let menu = vec![command("Go to Today", "cmd+t")];
    let (mut r, _) = play(READY, &[picks(2)], Some(menu));
    let got = did(&r.go(msg, at(0), screen(&["Memory", "x"], "1")));
    assert_eq!(got, key("cmd+t"));
}

#[test]
fn what_only_eyes_or_a_writer_can_do_stays_the_planners_whatever_a_control_is_called() {
    for (msg, name) in [
        ("tick off the red one", "Red"),
        ("press the red button and then save it", "Red"),
        ("click the red kite in the picture", "Red"),
        ("press the button on the right and save it", "Right"),
        ("press the button at the bottom of the page", "Bottom"),
        ("write today's date into it", "Today"),
        ("add the date at the end", "Date"),
        ("add a Left column to the table", "Left"),
        ("open a new note and write a story about a cat", "Story"),
        ("answer Peter that Sunday is fine", "Answer"),
        ("open the note but do not save it", "Not"),
        ("where can I see the flagged ones?", "Where"),
        ("translate this page and save it", "Translate"),
        ("press OK to delete the note", "OK"),
        ("write one\nother", "Other"),
    ] {
        assert_eq!(answered(msg, &[name, "x"], 0), (false, false), "{msg}");
    }
    for (msg, name) in [
        ("make it red", "Red wine"),
        ("mark the cheapest item in the last row", "Last"),
        ("open the other list", "Other people"),
    ] {
        assert_eq!(answered(msg, &[name, "x"], 0), (false, false), "{msg}");
    }
}

#[test]
fn such_a_request_ends_and_writes_only_with_the_planner() {
    let msg = "reply to this mail that Sunday is fine";
    let field = |i: &str| {
        let mut s = screen(&["Body", "Reply"], i);
        s.nodes[2].role = "AXTextField".to_string();
        s
    };
    for second in [DONE.to_string(), picks(0)] {
        let answers = [picks(1), second, writes("Sunday is fine")];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        assert_eq!(did(&r.go(msg, at(0), field("1"))), [Action::Press]);
        assert!(did(&r.go(msg, at(1), field("2"))).is_empty());
        assert_eq!((questions(&r), planned(&r)), (2, 1));
    }
    let answers = [picks(0), DONE.to_string()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let msg = "go to today, please";
    assert_eq!(did(&r.go(msg, at(0), screen(&["Today"], "1"))).len(), 1);
    assert!(said_done(&r.go(msg, at(1), screen(&["x"], "2"))));
    assert_eq!(planned(&r), 0);
}

/// "choose bluetooth" may be the page, where a switch turns something on.
#[test]
fn a_box_that_is_chosen_by_its_name_is_ticked_and_a_switch_is_not() {
    for (msg, subrole, value, goes) in [
        ("choose Weekly and save it", None, "0", true),
        ("choose Weekly and save it", None, "1", false),
        ("choose Weekly and save it", Some("AXSwitch"), "0", false),
        ("show Weekly and save it", None, "0", false),
        ("choose the weekly report and save it", None, "0", false),
    ] {
        let mut s = screen(&["Weekly", "x"], "1");
        let n = &mut s.nodes[2];
        (n.role, n.value) = ("AXCheckBox".into(), Some(value.into()));
        n.subrole = subrole.map(str::to_string);
        let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
        let got = did(&r.go(msg, at(0), s));
        assert_eq!(got.len(), usize::from(goes), "{msg} {subrole:?} {value}");
    }
}

fn halted(index: u32) -> TurnInfo {
    TurnInfo {
        halted: true,
        unverified: true,
        sent: Some(Vec::new()),
        ..at(index)
    }
}

#[test]
fn a_step_of_the_model_that_did_not_go_out_is_tried_once_more_after_a_look_and_never_again() {
    let menu = || vec![command("Save", "cmd+s")];
    let save = "save the picture";
    let answers = [picks(1), picks(1), picks(1), DONE.to_string()];
    let says = ["wait 100", "done"];
    let mut r = led_as(READY, &says, &answers, menu(), None);
    let now = |i: &str| screen(&["Crop"], i);
    assert_eq!(did(&r.go(save, at(0), now("1"))), key("cmd+s"));
    assert!(looks(&r.go(save, halted(1), now("1"))));
    assert_eq!(did(&r.go(save, at(2), now("1"))), key("cmd+s"));
    assert_eq!(so_far(&r), ["nothing", "nothing"], "it was not done");
    assert!(did(&r.go(save, halted(3), now("1"))).is_empty());
    assert_eq!((questions(&r), planned(&r)), (2, 1));
    assert!(!r.planned().contains("already done"), "nothing was");
    assert!(did(&r.go(save, at(4), now("2"))).is_empty());
    assert_eq!((questions(&r), planned(&r)), (3, 2));
}

#[test]
fn after_a_step_that_did_not_go_out_the_model_does_not_say_that_all_is_done() {
    let answers = [picks(0), picks(1), DONE.to_string()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    r.go(TWO, at(0), two("1"));
    r.go(TWO, at(1), two("2"));
    assert!(looks(&r.go(TWO, halted(2), two("2"))));
    r.go(TWO, at(3), two("2"));
    assert_eq!((questions(&r), planned(&r)), (3, 1));
    let told = r.planned();
    assert!(told.contains("Crop") && !told.contains("clicked AXButton \\\"Save"));
    assert!(!told.contains("was not seen to change"), "{told}");
}

#[test]
fn after_a_command_of_the_planner_that_did_not_go_out_the_model_is_asked_on_a_new_look() {
    let says = ["click @1\nclick @2", "done"];
    let mut r = led_as(READY, &says, &[unsure(), picks(1)], Vec::new(), None);
    r.go(TWO, at(0), two("1"));
    let turn = TurnInfo {
        sent: Some(vec![true]),
        ..halted(1)
    };
    assert!(looks(&r.go(TWO, turn, two("2"))));
    assert_eq!(did(&r.go(TWO, at(2), two("2"))), [Action::Press]);
    assert_eq!(so_far(&r), ["nothing", CROP]);
    assert_eq!(planned(&r), 1);
}

/// The runtime says only once what became of a command, and the turn that it says it to is only a look.
#[test]
fn the_planner_still_learns_after_a_look_why_its_command_did_not_go_out() {
    let says = ["click @1\nclick @2", "done"];
    let answers = [unsure(), picks(1), unsure()];
    let mut r = led_as(READY, &says, &answers, Vec::new(), None);
    r.go(TWO, at(0), two("1"));
    let turn = TurnInfo {
        sent: Some(vec![true]),
        last_turn: vec!["@2 click -> refused_covered".to_string()],
        ..halted(1)
    };
    assert!(looks(&r.go(TWO, turn, two("2"))));
    assert_eq!(did(&r.go(TWO, at(2), two("2"))), [Action::Press]);
    assert_eq!(planned(&r), 1);
    r.go(TWO, at(3), two("3"));
    assert_eq!(planned(&r), 2);
    assert_eq!(r.planned().matches("refused_covered").count(), 1);
}

#[test]
fn a_request_that_is_always_the_planners_gets_no_second_look() {
    let says = ["click @1", "done"];
    let sent = TurnInfo {
        sent: Some(vec![true]),
        ..halted(1)
    };
    for (msg, looked) in [("why is the picture so dark?", false), (TWO, true)] {
        for turn in [sent.clone(), at(1)] {
            let mut r = led_as(READY, &says, &[unsure()], Vec::new(), None);
            r.go(msg, at(0), two("1"));
            assert_eq!(planned(&r), 1, "{msg}");
            assert_eq!(looks(&r.go(msg, turn, two("1"))), looked, "{msg}");
            assert_eq!(planned(&r), if looked { 1 } else { 2 }, "{msg}");
        }
    }
}

#[test]
fn there_is_no_look_after_a_turn_in_which_the_planner_said_done() {
    for says in ["click @1\ndone", "click @99\nclick @1\ndone"] {
        for turn in [halted(1), at(1)] {
            let mut r = led_as(READY, &[says, "done"], &[unsure()], Vec::new(), None);
            r.go(TWO, at(0), two("1"));
            assert!(!looks(&r.go(TWO, turn, two("1"))), "{says}");
            assert_eq!(planned(&r), 2, "{says}");
        }
    }
}

#[test]
fn a_screen_that_the_planners_step_has_not_changed_is_looked_at_once_more() {
    let says = ["click @1", "done"];
    for (then, answer, goes) in [
        ("2", picks(1), true),
        // Stays as it is, like after Copy, but the model knows of a step it did not know of before.
        ("1", picks(1), true),
        ("1", sure_done(), false),
        ("2", sure_done(), true),
    ] {
        let answers = [unsure(), answer.clone()];
        let mut r = led_as(READY, &says, &answers, Vec::new(), None);
        r.go(TWO, at(0), two("1"));
        assert!(looks(&r.go(TWO, at(1), two("1"))));
        r.go(TWO, at(2), two(then));
        assert_eq!(so_far(&r), ["nothing", CROP]);
        assert_eq!(planned(&r) == 1, goes, "{then} {answer}");
    }
    let says = ["wait 100", "done"];
    let mut r = led_as(READY, &says, &[unsure()], Vec::new(), None);
    r.go(TWO, at(0), two("1"));
    r.go(TWO, at(1), two("1"));
    assert_eq!((questions(&r), planned(&r)), (1, 2));
}

#[test]
fn a_text_that_was_not_seen_is_looked_for_once_more() {
    let msg = "write plans and save it";
    let now = |value: &str, i: &str| {
        let mut s = screen(&["Body", "Save"], i);
        s.nodes[2].role = "AXTextField".to_string();
        s.nodes[2].value = (!value.is_empty()).then(|| value.to_string());
        s.focus = Some(NodeId(2));
        s
    };
    let unverified = TurnInfo {
        unverified: true,
        ..at(1)
    };
    for (then, goes) in [("plans", true), ("", false), ("pla", false)] {
        let answers = [picks(0), writes("plans"), picks(1)];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        assert_eq!(did(&r.go(msg, at(0), now("", "1"))).len(), 1);
        assert!(looks(&r.go(msg, unverified.clone(), now("", "2"))));
        let got = did(&r.go(msg, at(2), now(then, "3")));
        assert_eq!(got.len(), usize::from(goes), "{then}");
        assert_eq!(questions(&r), if goes { 3 } else { 2 });
        let partly = r.planned().contains("may be only partly done");
        assert_eq!(partly, !goes, "{then}");
    }
}

#[test]
fn a_menu_bar_that_has_no_answer_is_read_once_more_in_a_task() {
    let (mut r, reads) = play(READY, &[], None);
    r.go(TWO, at(0), two("1"));
    assert_eq!(*reads.lock().unwrap(), [true, true]);
    r.go(TWO, at(1), two("2"));
    assert_eq!(reads.lock().unwrap().len(), 3);
    assert_eq!((questions(&r), planned(&r)), (0, 2));
}

/// The button would be pressed in the wrong place: Bob's mail is open, "Left" aligns a text, and "Last page" turns to
/// the end of a list.
#[test]
fn a_control_that_has_the_word_but_not_what_it_is_about_is_not_pressed() {
    for (msg, name) in [
        ("reply to Peter that Sunday is fine", "Reply"),
        ("reply to the mail from Peter and save it", "Reply"),
        ("select the left column and make it bold", "Left"),
        ("choose the right account and save it", "Right"),
        ("close the top panel and save it", "Top"),
        ("go back to the last page", "Last page"),
        ("open the last page I was on and save it", "Last page"),
    ] {
        assert_eq!(answered(msg, &[name, "x"], 0), (false, false), "{msg}");
    }
    for (msg, name) in [
        ("select the left column and make it bold", "Left column"),
        ("press left and save it", "Left"),
        ("reply to the message and save it", "Reply"),
    ] {
        assert_eq!(answered(msg, &[name, "x"], 0), (true, true), "{msg}");
    }
}

#[test]
fn a_side_is_told_only_together_with_what_is_on_it() {
    let msg = "select the left column and make it bold";
    let says = ["click @1", "done"];
    let mut r = led_as(READY, &says, &[picks(1)], Vec::new(), None);
    let now = |i: &str| screen(&["Column B", "Left"], i);
    r.go(msg, at(0), now("1"));
    assert!(did(&r.go(msg, at(1), now("2"))).is_empty());
    assert_eq!(planned(&r), 2);
}

#[test]
fn a_text_that_is_wanted_is_not_there_once_a_link_of_that_name_was_clicked() {
    for (msg, name) in [
        ("give me a summary of this page", "Summary"),
        ("Please make me a short summary of it", "Summary"),
        ("get me the Spanish translation of this text", "Spanish"),
    ] {
        assert_eq!(answered(msg, &[name, "x"], 0), (false, false), "{msg}");
    }
}

#[test]
fn that_all_is_done_is_not_believed_while_no_step_was_called_by_such_a_word() {
    let msg = "save it and go to the last page";
    let menu = vec![command("Save", "cmd+s")];
    let says = ["key cmd+s", "done"];
    let mut r = led_as(READY, &says, &[unsure(), sure_done()], menu, None);
    let now = |i: &str| screen(&["Last page", "x"], i);
    r.go(msg, at(0), now("1"));
    r.go(msg, at(1), now("2"));
    assert_eq!((questions(&r), planned(&r)), (2, 2), "the planner says it");
}

/// The model picks the first button on two screens; the second was cut off, and the first if `cut_first`.
fn after_one(msg: &str, cut_first: bool, first: &str, then: &str) -> (usize, usize) {
    let (mut r, _) = play(READY, &[picks(0), picks(0)], Some(Vec::new()));
    let one = placed(&[first, "x"], "1");
    let one = if cut_first { cut(one) } else { one };
    let one = did(&r.go(msg, at(0), one)).len();
    let two = did(&r.go(msg, at(1), cut(placed(&[then, "x"], "2")))).len();
    (one, two)
}

#[test]
fn nothing_is_clicked_twice_in_a_row_where_only_what_is_out_of_view_was_not_read() {
    let msg = "press Next and fill in my name";
    for (whole, clicks) in [(true, 2), (false, 1)] {
        let (mut r, _) = play(READY, &[picks(0), picks(0)], Some(Vec::new()));
        let mut made = 0;
        for i in 0..2 {
            let s = placed(&["Next", "x"], &i.to_string());
            made += did(&r.go(msg, at(i), if whole { s } else { cut_below(s) })).len();
        }
        assert_eq!(made, clicks);
    }
}

#[test]
fn a_name_or_a_noun_that_ends_in_est_is_no_superlative() {
    for msg in [
        "put Brest in the city and save it",
        "add Ernest and Bucharest to the list",
        "write Everest into the title and save it",
        "open the guest list and save it",
        "open the forest folder and save it",
        "write interest into the title and save it",
        "send the contest request",
    ] {
        assert_eq!(unfit_with_commands(msg), None, "{msg}");
        let (mut r, _) = play(READY, &[unsure()], Some(Vec::new()));
        r.go(msg, at(0), cut_below(placed(&["Crop", "x"], "1")));
        assert_eq!(questions(&r), 1, "{msg}");
    }
    for msg in [
        "put it in the cheapest city and save it",
        "Latest news first, then save it",
        "save it. Biggest file first",
        "write down the LATEST price and save it",
    ] {
        assert_eq!(unfit_with_commands(msg), Some("eyes"), "{msg}");
        let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
        r.go(msg, at(0), cut_below(placed(&["Crop", "x"], "1")));
        assert_eq!(questions(&r), 0, "{msg}");
    }
    assert!(one_click("open Brest"));
    assert!(one_click("open the guest list"));
    assert!(!one_click("open the latest list"));
}

#[test]
fn on_a_screen_that_was_cut_off_nothing_is_clicked_twice_or_too_early() {
    let msg = "press Next and fill in my name";
    assert_eq!(after_one(msg, true, "Next", "Next"), (1, 0));
    // Its told name is shorter than the name.
    let long = "Next page of the very long registration form for new members";
    let msg = format!("press {long}");
    assert_eq!(after_one(&msg, true, long, long), (1, 0));
    let msg = "open the mail from Anna and click Forward";
    assert!(made(msg, &["Forward", "x"], picks(0)).is_empty());
    assert!(made(
        "open the mail and click Forward",
        &["Forward", "x"],
        picks(0)
    )
    .is_empty());
    assert_eq!(after_one(msg, false, "Anna", "Forward"), (1, 1));
}

#[test]
fn a_text_that_stood_in_another_field_before_does_not_prove_the_typing() {
    let msg = "write plans and save it";
    let now = |value: Option<&str>, i: &str| {
        let mut s = screen(&["Body", "Address", "Save"], i);
        for n in &mut s.nodes[2..4] {
            n.role = "AXTextField".to_string();
        }
        s.nodes[2].value = value.map(str::to_string);
        s.nodes[3].value = Some("example.com/?q=plans".to_string());
        s.focus = Some(NodeId(2));
        s
    };
    let unverified = TurnInfo {
        unverified: true,
        ..at(1)
    };
    for (then, asks) in [(None, 2), (Some("plans"), 3)] {
        let answers = [picks(0), writes("plans"), unsure()];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        assert_eq!(did(&r.go(msg, at(0), now(None, "1"))).len(), 1);
        assert!(looks(&r.go(msg, unverified.clone(), now(None, "2"))));
        r.go(msg, at(2), now(then, "3"));
        assert_eq!(questions(&r), asks, "{then:?}");
    }
}

#[test]
fn after_a_look_the_planner_reads_its_own_mistake_and_the_history_once() {
    let mut r = led_as(
        READY,
        &["click @1\nbogus", "done"],
        &[unsure(), unsure()],
        Vec::new(),
        None,
    );
    r.go(TWO, at(0), two("1"));
    let history = |i: u32| {
        let last_turn = (0..7).map(|k| format!("turn {k}: earlier step {k}"));
        TurnInfo {
            last_turn: last_turn.collect(),
            ..at(i)
        }
    };
    assert!(looks(&r.go(TWO, history(1), two("1"))));
    r.go(TWO, history(2), two("1"));
    let told = r.planned();
    assert_eq!(told.lines().count(), 2);
    assert!(told.contains("line 2 invalid"), "{told}");
    assert_eq!(told.matches("earlier step 3").count(), 1, "{told}");
}

/// Four failures of one kind in a row end the task (`runtime`), and the planner needs one of them for another way.
#[test]
fn a_step_that_the_planner_tried_in_vain_is_tried_once_by_the_model() {
    let answers = [unsure(), picks(1), picks(1)];
    let says = ["click @2", "done"];
    let mut r = led_as(READY, &says, &answers, Vec::new(), None);
    let now = |i: &str| two(i);
    r.go(TWO, at(0), now("1"));
    assert!(looks(&r.go(TWO, halted(1), now("2"))));
    assert_eq!(did(&r.go(TWO, at(2), now("2"))), [Action::Press]);
    assert!(!looks(&r.go(TWO, halted(3), now("2"))));
    assert_eq!((questions(&r), planned(&r)), (2, 2));
}

#[test]
fn a_text_that_the_planner_typed_is_not_typed_again_into_a_field_of_another_name() {
    let msg = "put plans and then Maria in and save it";
    for (text, goes) in [("plans", false), ("Maria", true)] {
        let answers = [unsure(), picks(0), writes(text)];
        let says = ["type @1 \"plans\"", "done"];
        let mut r = led_as(READY, &says, &answers, Vec::new(), None);
        let now = |name: &str| {
            let mut s = screen(&[name, "Save"], name);
            s.nodes[2].role = "AXTextField".to_string();
            s
        };
        r.go(msg, at(0), now("Untitled"));
        let got = did(&r.go(msg, at(1), now("Title")));
        assert_eq!(got.len(), usize::from(goes), "{text}");
    }
}

#[test]
fn a_toggle_is_a_switch_too() {
    let mut s = screen(&["Weekly", "x"], "1");
    let n = &mut s.nodes[2];
    (n.role, n.value) = ("AXCheckBox".into(), Some("0".into()));
    n.subrole = Some("AXToggle".to_string());
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    let msg = "choose Weekly and save it";
    assert!(did(&r.go(msg, at(0), s)).is_empty());
}

fn with_find_bar(text: &str, find: &str, replace: &str) -> Snapshot {
    let mut s = screen(&["Text", "Find", "Replace", "Done"], "Untitled");
    for (n, role, value) in [
        (2, "AXTextArea", text),
        (3, "AXSearchField", find),
        (4, "AXTextField", replace),
    ] {
        s.nodes[n].role = role.to_string();
        s.nodes[n].value = (!value.is_empty()).then(|| value.to_string());
    }
    s
}

#[test]
fn that_a_text_was_replaced_is_believed_only_when_the_document_shows_it() {
    let old = "Dinner with Anna is on Tuesday at seven.";
    let new = "Dinner with Anna is on Thursday at seven.";
    let msg = "change Tuesday to Thursday";
    for (text, find, replace, over) in [
        (old, "Tuesday", "Thursday", false),
        (old, "", "", false),
        ("Thursday Dinner with Anna is on Tuesday.", "", "", false),
        ("Dinner with Anna is at seven.", "", "Thursday", false),
        (new, "Tuesday", "Thursday", true),
        (new, "", "", true),
    ] {
        let answers = [
            picks(1),
            writes("Tuesday"),
            picks(2),
            writes("Thursday"),
            picks(3),
            sure_done(),
        ];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        for (i, (f, w)) in [("", ""), ("Tuesday", ""), ("Tuesday", "Thursday")]
            .iter()
            .enumerate()
        {
            let got = did(&r.go(msg, at(i as u32), with_find_bar(old, f, w)));
            assert_eq!(got.len(), 1, "step {i}");
        }
        r.go(msg, at(3), with_find_bar(text, find, replace));
        assert_eq!((questions(&r), planned(&r) == 0), (6, over), "{text}");
    }
}

fn believed(msg: &str, old: &str, new: &str) -> bool {
    let (mut r, _) = play(READY, &[picks(3), sure_done()], Some(Vec::new()));
    assert_eq!(did(&r.go(msg, at(0), with_find_bar(old, "", ""))).len(), 1);
    r.go(msg, at(1), with_find_bar(new, "", ""));
    assert_eq!(questions(&r), 2, "{msg}");
    planned(&r) == 0
}

#[test]
fn what_is_to_be_replaced_by_what_is_read_from_the_request() {
    let old = "Report for Anna on Tuesday";
    for (msg, new) in [
        ("change tuesday to thursday", "Report for Anna on Thursday"),
        ("replace Anna with Peter", "Report for Peter on Tuesday"),
        ("Replace Anna by \"Peter\".", "Report for Peter on Tuesday"),
        (
            "please correct the word Tuesday to Thursday in the note, thanks",
            "Report for Anna on Thursday",
        ),
        (
            "change it from Tuesday to Thursday and save it",
            "Report for Anna on Thursday",
        ),
        (
            "change from Tuesday to Thursday",
            "Report for Anna on Thursday",
        ),
        (
            "change Anna to Anna Maria",
            "Report for Anna Maria on Tuesday",
        ),
        ("rename Report for Anna to Report", "Report on Tuesday"),
    ] {
        assert!(!believed(msg, old, old), "{msg}");
        assert!(believed(msg, old, new), "{msg}");
    }
    // The text was never there: the screen does not tell. The name of a file may just not be shown.
    assert!(!believed("change Monday to Friday", old, "Friday"));
    assert!(believed("rename Plans to Ideas", old, "Ideas"));
    assert!(believed("change the size to large", old, old));
    assert!(believed(
        "change to the large size, then go to the note",
        old,
        old
    ));
}

/// In `buttons`, a name that ends in "=" is a field.
fn done_after(msg: &str, buttons: &[&str], steps: &[(usize, &str)]) -> bool {
    let mut answers = Vec::new();
    for (i, text) in steps {
        answers.push(picks(*i));
        answers.extend((!text.is_empty()).then(|| writes(text)));
    }
    answers.push(sure_done());
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let now = |i: usize| {
        let mut s = screen(buttons, &format!("{i}"));
        for n in s.nodes.iter_mut().filter(|n| n.title.ends_with('=')) {
            n.role = "AXTextField".to_string();
            n.title.pop();
        }
        s
    };
    for i in 0..steps.len() {
        assert_eq!(did(&r.go(msg, at(i as u32), now(i))).len(), 1, "{msg} {i}");
    }
    r.go(msg, at(steps.len() as u32), now(steps.len()));
    planned(&r) == 0
}

#[test]
fn a_setting_that_was_changed_is_done_once_the_new_one_was_chosen() {
    for (msg, buttons, steps) in [
        (
            "change font to Arial",
            &["Font", "Arial"][..],
            &[(0, ""), (1, "")][..],
        ),
        ("change view to list", &["as List", "as Icons"], &[(0, "")]),
        (
            "change status to done",
            &["Status", "Done"],
            &[(0, ""), (1, "")],
        ),
        (
            "change appearance to dark mode",
            &["Dark", "Light"],
            &[(0, "")],
        ),
        ("change every font to Arial", &["Font", "Arial"], &[(1, "")]),
        ("change font size to 14", &["Font size="], &[(0, "14")]),
        ("change B3 to 45", &["B3="], &[(0, "45")]),
    ] {
        assert!(done_after(msg, buttons, steps), "{msg}");
    }
    for (msg, buttons, steps) in [
        (
            "change Tuesday to Thursday",
            &["Find=", "Replace=", "Done"][..],
            &[(0, "Tuesday"), (0, "Thursday"), (0, "")][..],
        ),
        ("change Anna to Anna Maria", &["Anna", "x"], &[(0, "")]),
        (
            "change Tuesday to Thursday",
            &["Dinner on Thursday", "x"],
            &[(0, "")],
        ),
    ] {
        let steps: Vec<_> = steps
            .iter()
            .enumerate()
            .map(|(i, (_, t))| (i, *t))
            .collect();
        assert!(!done_after(msg, buttons, &steps), "{msg}");
    }
}

#[test]
fn where_every_text_is_to_be_replaced_none_may_be_left() {
    let old = "Tuesday and Tuesday";
    for msg in [
        "change every Tuesday to Thursday",
        "replace all Tuesdays with Thursday",
        "replace all occurrences of Tuesday with Thursday",
        "change each Tuesday to Thursday",
    ] {
        assert!(!believed(msg, old, old), "{msg}");
        assert!(!believed(msg, old, "Thursday and Tuesday"), "{msg}");
        assert!(believed(msg, old, "Thursday and Thursday"), "{msg}");
    }
    // "bu" is in "bulb" as well.
    assert!(believed(
        "change every bus to train",
        "bus, bulb",
        "train, bulb"
    ));
    let answers = [picks(1), writes("Thursday"), sure_done()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let msg = "change Tuesday to Thursday";
    r.go(msg, at(0), with_find_bar(old, "", ""));
    r.go(msg, at(1), with_find_bar("Thursday and Tuesday", "", ""));
    assert_eq!((questions(&r), planned(&r)), (3, 0));
    let msg = "rename Report to Invoice in Finder";
    assert!(believed(msg, "Report", "Invoice"));
}

#[test]
fn a_text_that_was_seen_to_be_replaced_need_not_be_shown_at_the_end() {
    for (typed, over) in [("Thursday", true), ("Tuesday", false)] {
        let answers = [picks(1), writes("Thursday"), picks(3), sure_done()];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        let msg = "change Tuesday to Thursday and close it";
        r.go(msg, at(0), with_find_bar("On Tuesday", "", ""));
        r.go(msg, at(1), with_find_bar(&format!("On {typed}"), "", ""));
        r.go(msg, at(2), screen(&["Other"], "2"));
        assert_eq!((questions(&r), planned(&r) == 0), (4, over), "{typed}");
    }
}

#[test]
fn reply_is_pressed_only_for_the_mail_that_is_open() {
    for msg in [
        "respond to Peter that Sunday is fine",
        "write back to Peter that Sunday is fine",
        "get back to Peter and say Sunday is fine",
        "reply to the mail that Peter sent",
        "reply to the mail with the invoice and save it",
        "open the mail from Peter and reply to it",
        "open the mail from Peter, reply and save it",
    ] {
        assert!(!answered(msg, &["Reply", "x"], 0).1, "{msg}");
        let says = ["click @1", "done"];
        let mut r = led_as(READY, &says, &[picks(1), picks(1)], Vec::new(), None);
        let now = |i: &str| screen(&["Peter, the invoice", "Reply"], i);
        r.go(msg, at(0), now("1"));
        assert_eq!(did(&r.go(msg, at(1), now("2"))), [Action::Press], "{msg}");
    }
    for (msg, name) in [
        ("reply to all and save it", "Reply all"),
        ("reply to everyone that Sunday is fine", "Reply to everyone"),
        ("reply to it and save it", "Reply"),
        ("respond to this mail that Sunday is fine", "Reply"),
        ("reply that Sunday is fine", "Reply"),
        ("get back to Anna's page and save it", "Back"),
    ] {
        assert!(answered(msg, &[name, "x"], 0).1, "{msg}");
    }
}

#[test]
fn other_words_for_the_same_place_or_text_do_not_make_a_wrong_control_the_right_one() {
    for (msg, name) in [
        ("go back to last page", "Last page"),
        ("return to the last page and save it", "Last page"),
        ("select the left-hand column and make it bold", "Left"),
        ("select the right hand column and make it bold", "Right"),
        ("I need a summary of this page", "Summary"),
        ("I want a short summary of it", "Summary"),
        ("create a summary of this page", "Summary"),
    ] {
        assert!(!answered(msg, &[name, "x"], 0).1, "{msg}");
    }
    for (msg, name) in [
        (
            "select the left-hand column and make it bold",
            "Left column",
        ),
        ("create a new story and save it", "New story"),
        ("I want the Spanish page and save it", "Spanish"),
    ] {
        assert!(answered(msg, &[name, "x"], 0).1, "{msg}");
    }
}

/// (only what is out of view was not read, a part of what is in view was not)
fn clicked_when_cut(msg: &str, name: &str) -> (bool, bool) {
    let one = |view_cut: bool| {
        let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
        let mut s = cut_below(placed(&[name, "x"], "1"));
        s.view_cut = view_cut;
        s.app.name = "Activity Monitor".to_string();
        !did(&r.go(msg, at(0), s)).is_empty()
    };
    (one(false), one(true))
}

#[test]
fn what_comes_first_in_the_request_is_done_first_on_a_screen_that_was_cut_off() {
    for (msg, name) in [
        ("open the calendar and click Add", "Add"),
        ("go to my profile and click Edit", "Edit"),
        ("find the comment from Anna and click Share", "Share"),
    ] {
        assert_eq!(clicked_when_cut(msg, name), (false, false), "{msg}");
    }
    for (msg, name) in [
        ("open report.pdf", "report.pdf"),
        ("open privacy and security", "Privacy and Security"),
        ("open Terms, Privacy and save it", "Terms, Privacy"),
        ("open latest.log", "latest.log"),
        ("open Memory in Activity Monitor", "Memory"),
        ("click Add and open the calendar", "Add"),
    ] {
        assert!(clicked_when_cut(msg, name).0, "{msg}");
    }
    assert!(clicked_when_cut("open report.pdf", "report.pdf").1);
    assert!(clicked_when_cut("open privacy and security", "Privacy and Security").1);
    let msg = "crop the picture and click Share";
    let (mut r, _) = play(READY, &[picks(0), picks(0)], Some(Vec::new()));
    r.go(msg, at(0), placed(&["Crop", "x"], "1"));
    let got = did(&r.go(msg, at(1), cut(placed(&["Share", "x"], "2"))));
    assert_eq!(got, [Action::Press]);
    let msg = "put Vienna in the city for work";
    assert_eq!(typed_into(msg, "City", "Vienna", false), []);
    assert_eq!(typed_into(msg, "City", "Vienna", true).len(), 1);
}

#[test]
fn a_step_that_is_called_all_or_last_did_that_on_a_screen_that_was_cut_off() {
    for (msg, name, over) in [
        ("press Select all", "Select all", true),
        ("press Last", "Last", true),
        ("tick all of it", "Milk", false),
    ] {
        let (mut r, _) = play(READY, &[picks(0), sure_done()], Some(Vec::new()));
        assert_eq!(did(&r.go(msg, at(0), placed(&[name, "x"], "1"))).len(), 1);
        r.go(msg, at(1), cut_below(placed(&[name, "x"], "2")));
        assert_eq!(planned(&r) == 0, over, "{msg}");
    }
}

fn ticked(msg: &str, box_: &str, on: bool) -> bool {
    let mut s = screen(&[box_, "x"], "1");
    let value = if on { "1" } else { "0" };
    (s.nodes[2].role, s.nodes[2].value) = ("AXCheckBox".into(), Some(value.into()));
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    !did(&r.go(msg, at(0), s)).is_empty()
}

#[test]
fn a_box_that_the_request_names_is_ticked() {
    for (msg, name) in [
        (
            "I want wide margins switched on; save the settings afterwards.",
            "Wide margins",
        ),
        ("Filter the list to the Gentle level.", "Gentle"),
        (
            "Allow the analytics cookies and save that choice.",
            "Analytics cookies",
        ),
    ] {
        assert!(ticked(msg, name, false), "{msg}");
        assert!(!ticked(msg, name, true), "it is on: {msg}");
    }
    for (msg, name) in [
        ("show wide margins and save it", "Wide margins"),
        ("send the weekly report and save it", "Weekly"),
        ("open the garden notes and save it", "Garden notes"),
        ("replace the word shred with grate and save it", "Replace"),
        ("use Arial Rounded MT Bold in this text", "Bold"),
        ("order it without garden notes and save it", "Garden notes"),
        ("sign me up for recipes, no garden notes", "Garden notes"),
        ("turn on the info pane, then open the list", "Show Dock"),
        (
            "Sign up anna@example.org for garden notes emails and save it.",
            "Garden notes",
        ),
        (
            "Allow only the analytics cookies and save that choice.",
            "Analytics cookies",
        ),
        ("Filter the list to the Gentle and Hard levels.", "Gentle"),
        (
            "Sign up anna@example.org for recipes, every week.",
            "Recipes",
        ),
        ("Place my order and wrap it as a gift.", "Wrap it as a gift"),
        (
            "Sign up anna@example.org for local news and garden notes emails, every week.",
            "Garden notes",
        ),
        (
            "centre the line and open the Web page in Safari",
            "align center",
        ),
        (
            "I want anna@example.org to get events and recipes every week.",
            "Recipes",
        ),
        (
            "Turn on the info pane, then open the list.",
            "Show info pane",
        ),
    ] {
        assert!(!ticked(msg, name, false), "{msg}");
    }
}

#[test]
fn of_two_switches_none_is_set() {
    let msg = "turn off strikethrough in this text and then turn on italic";
    // The other part may say anything ("turn on the light when I say so").
    assert!(!ticked(msg, "strikethrough", true) && !ticked(msg, "italic", false));
    assert!(!ticked(msg, "strikethrough", false) && !ticked(msg, "italic", true));
    let msg = "turn bluetooth and wifi off";
    assert!(!ticked(msg, "bluetooth", false) && !ticked(msg, "bluetooth", true));
}

/// Also "ordered by price" is the planner's: a button in another language may send an order.
#[test]
fn a_button_that_shares_a_word_with_the_request_may_still_do_its_deed() {
    for (msg, name) in [
        ("I want the inventory ordered by price.", "Sort by price"),
        ("Order the routes by name and save it", "Show routes"),
        (
            "I want Felix Barrow removed; confirm when asked.",
            "Actions for Felix Barrow",
        ),
        (
            "Add a note named Call the bank with the text Buy milk",
            "New note",
        ),
        (
            "Subtract 50 from 906, then subtract 42, in that order.",
            "9",
        ),
        (
            "Order everything in my basket as a present.",
            "Empty basket",
        ),
        (
            "Multiply 37.68 by 90.8, then send that number to Anna.",
            "4",
        ),
        (
            "show the deleted notes from Anna and save it",
            "Anna l\u{f6}schen",
        ),
        ("order the red shoes and save it", "Jetzt kaufen"),
        (
            "order the shoes in my basket and save it",
            "Order the basket",
        ),
        ("add a note and delete the old one", "Neu"),
    ] {
        assert!(!answered(msg, &[name, "x"], 0).1, "{msg}");
    }
}

#[test]
fn return_is_not_pressed_where_the_request_has_the_word_of_a_deed() {
    let goes = |msg: &str| {
        let mut s = screen(&["Cancel", "x"], "1");
        s.nodes[3].role = "AXTextField".to_string();
        s.focus = Some(s.nodes[3].id);
        let (mut r, _) = play(READY, &[picks(2)], Some(Vec::new()));
        did(&r.go(msg, at(0), s)) == key("return")
    };
    for msg in [
        "Rename old-forms in Documents/Archive to archive-forms",
        "Add a Total column to order-sheet.ods",
        "Archive old-forms and close it",
        "Order the sheet and close it",
        "Send petrol-log.ods to Anna so I can close it",
        "Add a Total row to petrol-log.ods so I can send the figures to Anna",
        "log-out and close it",
    ] {
        assert!(!goes(msg), "{msg}");
    }
    assert!(goes("Rename notes in Documents/Travel to trip-notes"));
}

#[test]
fn a_file_gets_its_new_name_without_the_ending_that_it_keeps() {
    for (msg, text, goes) in [
        ("rename notes.txt to bike-log.txt", "bike-log", true),
        ("rename notes.txt to bike-log.csv", "bike-log", false),
        ("rename notes.txt to bike-log.txt", "bike", false),
        ("rename notes.txt to bike-log.txt", "log", false),
    ] {
        let mut s = screen(&["notes.txt", "x"], "1");
        s.nodes[2].role = "AXTextField".to_string();
        s.nodes[2].value = Some("notes.txt".to_string());
        s.focus = Some(s.nodes[2].id);
        let (mut r, _) = play(READY, &[picks(0), writes(text)], Some(Vec::new()));
        assert_eq!(!did(&r.go(msg, at(0), s)).is_empty(), goes, "{msg} {text}");
    }
}

fn pressed(msg: &str, keys: &[&str]) -> usize {
    let pad = [
        "1",
        "2",
        "5",
        "Point",
        "Add",
        "Subtract",
        "Equals",
        "Clear",
        "Show Sidebar",
    ];
    let at_key = |k: &&str| pad.iter().position(|p| p == k).unwrap();
    let answers: Vec<String> = keys.iter().map(|k| picks(at_key(k))).collect();
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let press =
        |i: usize| !did(&r.go(msg, at(i as u32), screen(&pad, &format!("d{i}")))).is_empty();
    (0..keys.len()).map(press).take_while(|p| *p).count()
}

#[test]
fn the_keys_of_a_sum_are_pressed_also_where_the_request_is_a_question() {
    let sum = ["1", "2", "Point", "5", "Add", "2", "1", "Equals"];
    for msg in [
        "What is 12.5 plus 21?",
        "Can you tell me what 12.5 plus 21 makes?",
        "can you do 12.5 plus 21?",
        "Two bags weigh 12.5 and 21 kg. What is their combined weight?",
        "What do I get if I add 12.5 to 21?",
    ] {
        assert_eq!(pressed(msg, &sum), sum.len(), "{msg}");
        assert_eq!(pressed(msg, &["1", "5"]), 1, "{msg}");
        assert_eq!(pressed(msg, &["1", "2", "Add"]), 2, "{msg}");
        assert_eq!(pressed(msg, &["2", "1", "Subtract"]), 2, "{msg}");
        assert_eq!(pressed(msg, &["2", "1", "Equals"]), 2, "{msg}");
        assert_eq!(pressed(msg, &["Clear"]), 0, "{msg}");
        assert_eq!(pressed(msg, &["Show Sidebar"]), 0, "{msg}");
    }
    assert_eq!(pressed("is 12 a prime number?", &["1"]), 0);
    assert_eq!(pressed("what is on between 12 and 15?", &["Add"]), 0);
    let msg = "What is 1 plus 2?";
    let answers = [picks(0), sure_done()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let pad = ["1", "2", "Add", "Equals"];
    r.go(msg, at(0), screen(&pad, "a"));
    r.go(msg, at(1), screen(&pad, "b"));
    assert_eq!((questions(&r), planned(&r)), (2, 1));
}

fn over_after(msg: &str, buttons: &[&str]) -> bool {
    let mut answers: Vec<String> = (0..buttons.len()).map(picks).collect();
    answers.push(sure_done());
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    for i in 0..buttons.len() {
        r.go(
            msg,
            at(i as u32),
            screen(buttons, &format!("s {}", "x".repeat(i))),
        );
    }
    r.go(msg, at(buttons.len() as u32), screen(buttons, "end"));
    planned(&r) == 0
}

#[test]
fn a_number_that_was_pressed_digit_by_digit_is_there() {
    let sum = ["4", "3", "Add", "5", "Point", "1", "Equals"];
    assert!(over_after("Work out 43 plus 5.1", &sum));
    assert!(!over_after("Work out 435 plus 1", &sum));
    assert!(!over_after("Work out 43 plus 5.1 plus 7", &sum));
    assert!(!over_after(
        "Press Crop in sail-2.ods and close it",
        &["Crop"]
    ));
    assert!(!over_after("Press Crop and call it sail-2.ods", &["Crop"]));
}

#[test]
fn what_needs_eyes_or_knowledge_and_what_does_not() {
    for msg in [
        "Add a Lowest row to b.ods",
        "Put Left in D1 of b.ods",
        "Change the language to Spanish and save it",
        "put Sunglasses in the middle of note Packing list",
    ] {
        assert_eq!(unfit_with_commands(msg), None, "{msg}");
    }
    for (why, msg) in [
        (
            "eyes",
            "Create a note that says Hello and press the red button",
        ),
        ("eyes", "Create a note called Hall, then click the last one"),
        ("eyes", "Make a note saying Hello. Move the left picture"),
        ("eyes", "click the link under the picture"),
        ("eyes", "open the left folder in Documents"),
        ("eyes", "mark the lowest row"),
        ("eyes", "click the link under the picture title"),
        ("eyes", "Two things: Click the red button and close it"),
        ("eyes", "swap seats with Anna on the left"),
        ("eyes", "add 2 rows with 3 cells on the left"),
        ("eyes", "change the blue title to green"),
        ("eyes", "click the middle line and save it"),
        ("eyes", "open the note with the red cover"),
        ("eyes", "open the smallest file because I need it"),
        ("knowledge", "Create a note that says what is on tomorrow"),
        ("knowledge", "Open the note Trip and write a story"),
        ("knowledge", "Accept all cookies and make up a story"),
        ("knowledge", "Add Compare prices to Errands with the date"),
        ("knowledge", "write the line in French"),
        ("knowledge", "Change the title to Spanish and save it"),
        ("knowledge", "write tonight into the title, then press OK"),
        ("not", "I do not want any cookies"),
        (
            "eyes",
            "Send a message from Lena under the reservation subject: I called this morning",
        ),
        ("not", "make it bold, do not save it"),
        ("not", "make it not Thursday"),
        ("question", "Add a row and let me know my best day"),
        ("not", "make it green not blue in Party plan"),
        (
            "eyes",
            "Create a note called Parcel locker that says Collect from the corner shop tomorrow",
        ),
        (
            "eyes",
            "Create a note titled Food with the lines Peel them at noon and Make the gravy last.",
        ),
        (
            "eyes",
            "Make a note called Hall saying Paint it green instead of blue",
        ),
        (
            "eyes",
            "I'd like a copy of a.txt on the Desktop, with the original left in Documents/Travel.",
        ),
        (
            "knowledge",
            "Move a.txt from Documents/Essay to the Desktop",
        ),
        (
            "knowledge",
            "Accept all cookies and then read the School story",
        ),
        (
            "knowledge",
            "Open the millstone section, then mark the story as finished",
        ),
        (
            "knowledge",
            "Add Compare prices to Errands without setting a date",
        ),
        (
            "knowledge",
            "Insert the line French on Wednesday in the middle of the note Study",
        ),
        ("eyes", "Change the word blue to green in Party plan"),
        (
            "eyes",
            "Create a Days note in Home with Green bin Monday and Black bin on Friday",
        ),
        (
            "eyes",
            "Add a Total row to b.ods because I want the quickest one first",
        ),
        ("question", "Add a Best row to b.ods so I know my best day"),
        (
            "knowledge",
            "underline on, then write Take the bins out tonight",
        ),
        ("eyes", "Write Anna the cheapest offer and save it"),
        ("eyes", "Open the note called Click the last one"),
    ] {
        assert_eq!(unfit_with_commands(msg), Some(why), "{msg}");
    }
}

#[test]
fn a_text_is_lined_up_on_a_side_by_the_button_that_is_called_so() {
    for (msg, name, goes) in [
        (
            "line the text up on the right and save it",
            "align right",
            true,
        ),
        (
            "Align the text to the right. After that open the log",
            "align right",
            false,
        ),
        (
            "line the text up on the right and save it",
            "align left",
            false,
        ),
        ("line the text up on the right and save it", "x", false),
        (
            "press the button on the right and save it",
            "align right",
            false,
        ),
        (
            "move the picture to the right and save it",
            "align right",
            false,
        ),
        (
            "click the line on the right and save it",
            "align right",
            false,
        ),
    ] {
        assert_eq!(ticked(msg, name, false), goes, "{msg}");
    }
}

#[test]
fn other_words_for_a_replacement_are_believed_only_when_it_shows_as_well() {
    for msg in [
        "make it Thursday not Tuesday in Walk routes",
        "make it Thursday, not Tuesday",
    ] {
        assert_eq!(unfit_with_commands(msg), Some("not"), "{msg}");
    }
    assert!(!done_after(
        "change B3 in mileage.ods to 22",
        &["B3="],
        &[(0, "22")]
    ));
    assert!(!done_after(
        "correct A4 in club.ods to Cones",
        &["A4="],
        &[(0, "Cones")]
    ));
    assert!(!done_after(
        "change B3 in mileage.ods to 22",
        &["B4="],
        &[(0, "22")]
    ));
    let msg = "Could you correct the name of plan.csv to log.csv?";
    assert!(!believed(msg, "plan.csv", "plan.csv"));
    assert!(!believed(msg, "plan.csv", "log.csv"));
}

#[test]
fn a_key_that_spoils_the_sum_is_not_pressed() {
    let msg = "Work out 12.5 plus 21";
    let sum = ["1", "2", "Point", "5", "Add", "2", "1", "Equals"];
    assert_eq!(pressed(msg, &sum), sum.len());
    for (keys, made) in [
        (&["1", "5"][..], 1),
        (&["1", "2", "Equals"], 2),
        (&["2", "1", "1"], 2),
        (&["1", "2", "Point", "5", "Add", "1"], 5),
    ] {
        assert_eq!(pressed(msg, keys), made, "{keys:?}");
    }
    assert_eq!(pressed("Work out twelve plus 5", &["1", "2"]), 2);
    assert!(over_after(
        "Press 1 on the calculator",
        &["1", "Add", "Equals"][..1]
    ));
    let pad = ["1", "Add", "Equals"];
    for (last, over) in [(2, true), (0, false)] {
        let answers = [picks(0), picks(1), picks(last), sure_done()];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        for i in 0..4 {
            r.go("Work out 1 plus 1", at(i), screen(&pad, &format!("d{i}")));
        }
        assert_eq!((questions(&r), planned(&r) == 0), (4, over));
    }
}

fn clicks(msg: &str, role: &str, name: &str, value: Option<&str>) -> bool {
    let mut s = screen(&[name, "x"], "1");
    (s.nodes[2].role, s.nodes[2].value) = (role.into(), value.map(str::to_string));
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    !did(&r.go(msg, at(0), s)).is_empty()
}

#[test]
fn a_word_for_a_deed_counts_wherever_it_stands() {
    for (msg, name) in [
        (
            "Open my basket so I can see the total and then order it",
            "Complete checkout",
        ),
        (
            "Open the draft so I can see it and then send it",
            "K\u{fc}ld\u{e9}s",
        ),
        (
            "Show the invoice because I need it, and pay it",
            "Complete checkout",
        ),
        (
            "Open the draft so I can send it to Anna",
            "K\u{fc}ld\u{e9}s",
        ),
        ("Book the flight and pay with my saved card", "Book now"),
        ("Order the Premium plan and save it", "Get Premium"),
        ("Remove the shoes from my basket", "Add to basket"),
        ("Delete the note Groceries", "New note"),
        (
            "Unsubscribe from the garden news and save it",
            "Start garden news",
        ),
        ("Pre-order the new Zelda game", "Complete checkout"),
        ("Re-order the groceries", "Megrendelem"),
        ("Please re-send the invoice to Anna", "K\u{fc}ld\u{e9}s"),
        ("I want to re-order the old-forms", "Weiter"),
        ("Remove Anna and Peter from the list", "Add"),
        ("Order 12 eggs and pay", "1"),
        ("Delete the lines 31 and 4", "3"),
        // The name of what is pressed says what it does.
        ("Use the button called Buy now and save it", "Jetzt kaufen"),
        (
            "Use the link named \"Place order\" and save it",
            "Jetzt kaufen",
        ),
        (
            "Make a note called Trip send it to Anna",
            "K\u{fc}ld\u{e9}s",
        ),
        ("Add a note named Call the bank and save it", "New note"),
        ("Add a note \"Pay the rent\" and save it", "New note"),
        ("Add a row to order-sheet.ods and save it", "Insert Row"),
    ] {
        assert!(!answered(msg, &[name, "x"], 0).1, "{msg}");
    }
}

#[test]
fn a_reason_takes_nothing_away_from_what_is_asked() {
    for (why, msg) in [
        (
            "question",
            "Open the calendar so I can see Friday and tell me what is on",
        ),
        (
            "question",
            "Open the log because I need it then read it to me",
        ),
        (
            "knowledge",
            "Open the list so I can see it and write a story",
        ),
        (
            "eyes",
            "Open the list because I need it but click the last one",
        ),
    ] {
        assert_eq!(unfit_with_commands(msg), Some(why), "{msg}");
    }
    let msg = "Add a Best row to b.ods so I know my best day and save it";
    assert_eq!(unfit_with_commands(msg), Some("question"));
}

#[test]
fn what_is_not_wanted_is_not_pressed_whatever_it_is() {
    const OFF: Option<&str> = Some("0");
    for (msg, role, name, value) in [
        (
            "I don't want marketing cookies, just save my choice",
            "AXCheckBox",
            "Marketing cookies",
            OFF,
        ),
        (
            "Turn on Wi-Fi, not Bluetooth",
            "AXCheckBox",
            "Bluetooth",
            OFF,
        ),
        ("Turn on Wi-Fi, not Bluetooth", "AXSwitch", "Bluetooth", OFF),
        ("Choose Weekly, not Daily", "AXRadioButton", "Daily", OFF),
        ("Choose Weekly not Daily", "AXRadioButton", "Daily", OFF),
        (
            "I don't want marketing or partner cookies, just save my choice",
            "AXCheckBox",
            "Partner cookies",
            OFF,
        ),
        (
            "I don't want marketing and partner cookies, just save my choice",
            "AXCheckBox",
            "Partner cookies",
            OFF,
        ),
        (
            "File a.txt under Bills, not Downloads",
            "AXButton",
            "Downloads",
            None,
        ),
        (
            "Pick the Oak theme instead of Pine and save it",
            "AXButton",
            "Pine",
            None,
        ),
        (
            "Save the page without pictures and close it",
            "AXRadioButton",
            "Pictures",
            OFF,
        ),
        (
            "Turn on everything but Bluetooth and save it",
            "AXCheckBox",
            "Bluetooth",
            OFF,
        ),
        (
            "Turn on all of them apart from Bluetooth and save it",
            "AXCheckBox",
            "Bluetooth",
            OFF,
        ),
        (
            "I don't want to skip ads, just save my choice",
            "AXButton",
            "Skip ads",
            None,
        ),
        (
            "Change Garden notes to Recipes and save it",
            "AXCheckBox",
            "Garden notes",
            OFF,
        ),
        (
            "Change Daily to Weekly and save it",
            "AXCheckBox",
            "Daily",
            OFF,
        ),
        (
            "Marketing cookies I don't want, just save my choice",
            "AXCheckBox",
            "Marketing cookies",
            OFF,
        ),
        (
            "Sign me up for recipes, no garden notes",
            "AXCheckBox",
            "Recipes",
            OFF,
        ),
        ("Turn on Wi-Fi, not Bluetooth", "AXCheckBox", "Wi-Fi", OFF),
        ("Choose Weekly, not Daily", "AXRadioButton", "Weekly", OFF),
        (
            "File a.txt under Bills, not Downloads",
            "AXButton",
            "Bills",
            None,
        ),
        (
            "Open the Weekly page, not just the Weekly list",
            "AXLink",
            "Weekly",
            None,
        ),
        ("make it Thursday, not Tuesday", "AXButton", "Tuesday", None),
        (
            "I do not want any cookies, so reject them all",
            "AXButton",
            "Reject all cookies",
            None,
        ),
    ] {
        assert!(!clicks(msg, role, name, value), "{msg}: {role} {name}");
    }
    for (msg, role, name, value) in [
        (
            "Set the light to off and save it",
            "AXRadioButton",
            "Off",
            OFF,
        ),
        (
            "Refuse all cookies and read the news",
            "AXButton",
            "Reject all cookies",
            None,
        ),
    ] {
        assert!(clicks(msg, role, name, value), "{msg}: {role} {name}");
    }
}

#[test]
fn a_box_is_not_ticked_for_a_word_that_refuses_it() {
    for (msg, name) in [
        (
            "Reject the marketing cookies and save my choice",
            "Marketing cookies",
        ),
        ("Decline marketing cookies and save it", "Marketing cookies"),
        ("Stop garden notes and save it", "Garden notes"),
        ("Opt me out of garden notes and save it", "Garden notes"),
        ("Skip garden notes and save it", "Garden notes"),
        ("Avoid marketing cookies and save it", "Marketing cookies"),
        ("Drop garden notes and save it", "Garden notes"),
        ("Cancel garden notes and save it", "Garden notes"),
        ("Block marketing cookies and save it", "Marketing cookies"),
    ] {
        assert!(!ticked(msg, name, false), "{msg}");
    }
    let msg = "Reject the marketing cookies and allow the analytics cookies";
    assert!(!ticked(msg, "Analytics cookies", false));
}

#[test]
fn a_switch_is_set_only_when_it_has_no_other_name() {
    let msg = "Turn on dark mode, then open the mail";
    assert!(!ticked(msg, "Dark Mode", false));
    assert!(!ticked(msg, "Low Power Mode", false));
    let msg = "Turn on the info pane, then open the list";
    assert!(!ticked(msg, "Show info pane", false));
    assert!(!ticked(msg, "Hide info pane", false));
}

#[test]
fn a_button_that_does_the_opposite_is_not_pressed() {
    for (msg, name) in [
        ("Hide the toolbar and save it", "Show toolbar"),
        ("Close the garden list and save it", "Open garden list"),
        ("Stop the timer and save it", "Start timer"),
        ("Add Anna to the group and save it", "Remove Anna"),
        ("Reject all cookies and open the news", "Accept all cookies"),
    ] {
        assert!(!answered(msg, &[name, "x"], 0).1, "{msg}");
    }
    for (msg, name) in [
        ("Hide the toolbar and save it", "Hide toolbar"),
        ("Stop the timer, then start the clock", "Start clock"),
    ] {
        assert!(answered(msg, &[name, "x"], 0).1, "{msg}");
    }
}

#[test]
fn a_name_does_not_hide_when_whether_or_what() {
    for (why, msg) in [
        ("knowledge", "Create an event called Dentist tomorrow at 9"),
        ("knowledge", "Add a task named Pay rent today"),
        ("knowledge", "Add an event with the text Dentist tomorrow"),
        ("words", "Start a chat with Anna if she is online"),
        ("words", "Add a task called Call Anna unless it is there"),
        ("words", "Create a note that says Hello if there is none"),
        ("knowledge", "Write Anna a summary of this page"),
        ("knowledge", "Type Peter a short poem about this town"),
        ("knowledge", "Write Anna about the weather tomorrow"),
        ("eyes", "Next: Rename the last one"),
        ("eyes", "Then this: Copy the red line"),
        ("eyes", "Add this line: Rename the last one"),
        (
            "knowledge",
            "Create a note with Milk today and Eggs tomorrow",
        ),
    ] {
        assert_eq!(unfit_with_commands(msg), Some(why), "{msg}");
    }
}

fn sum_is_over(msg: &str, keys: &[&str]) -> bool {
    let pad = [
        "0", "1", "2", "4", "5", "6", "9", "Add", "Subtract", "Equals", "Divide",
    ];
    let at_key = |k: &&str| pad.iter().position(|p| p == k).unwrap();
    let mut answers: Vec<String> = keys.iter().map(|k| picks(at_key(k))).collect();
    answers.push(sure_done());
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    for i in 0..=keys.len() {
        r.go(msg, at(i as u32), screen(&pad, &format!("d{i}")));
    }
    planned(&r) == 0
}

#[test]
fn a_sum_is_done_when_each_of_its_numbers_was_pressed() {
    let some = ["1", "5", "Add", "2", "0", "Equals"];
    let all = ["1", "5", "Add", "1", "5", "Add", "2", "0", "Equals"];
    for msg in ["Add up 15, 15 and 20", "Work out 15 plus 20 plus 15"] {
        assert!(!sum_is_over(msg, &some), "{msg}");
        assert!(sum_is_over(msg, &all), "{msg}");
    }
}

#[test]
fn what_is_taken_away_or_divided_begins_with_the_right_number() {
    for (msg, first, second) in [
        ("Subtract 50 from 906", ["9", "0", "6"], "5"),
        ("Work out 906 minus 50", ["9", "0", "6"], "5"),
        ("Divide 906 by 50", ["9", "0", "6"], "5"),
    ] {
        let minus = if msg.contains("ivide") {
            "Divide"
        } else {
            "Subtract"
        };
        let right = [&first[..], &[minus, "5", "0", "Equals"]].concat();
        assert!(sum_is_over(msg, &right), "{msg}");
        assert!(
            !sum_is_over(msg, &[second, "0", minus, "9", "0", "6", "Equals"]),
            "{msg}"
        );
    }
}

/// Another year's file may be open.
#[test]
fn the_file_that_is_to_be_opened_is_seen_first() {
    for (msg, shown, over) in [
        (
            "Open budget-2024.ods and add a Total row",
            "budget-2023.ods",
            false,
        ),
        (
            "Open budget-2024.ods and add a Total row",
            "budget-2024.ods",
            true,
        ),
        ("Open trip-7.txt and save it", "trip-6.txt", false),
    ] {
        let (mut r, _) = play(READY, &[picks(0), sure_done()], Some(Vec::new()));
        r.go(msg, at(0), screen(&["Add", "x"], shown));
        r.go(msg, at(1), screen(&["Add", "x"], &format!("{shown} b")));
        assert_eq!(planned(&r) == 0, over, "{msg} {shown}");
    }
}

/// Without the model: its start takes time that these many cases do not have.
fn refused(msg: &str, role: &str, name: &str, value: Option<&str>) -> bool {
    let mut node = screen(&[name], "1").nodes[2].clone();
    (node.role, node.value) = (role.into(), value.map(str::to_string));
    let control = Control {
        node: &node,
        role: &node.role,
        name: name.to_string(),
    };
    refusal(msg, &control, true).is_some()
}

fn set(msg: &str, on: bool) -> bool {
    let value = Some(if on { "1" } else { "0" });
    !refused(msg, "AXCheckBox", "Garden notes", value)
}

const NO_FORMS: [&str; 34] = [
    "deny",
    "deselect",
    "exclude",
    "skip",
    "get rid of",
    "opt out of",
    "refuse",
    "reject",
    "decline",
    "mute",
    "ban",
    "forbid",
    "ditch",
    "lose",
    "scrap",
    "dismiss",
    "ignore",
    "hate",
    "stop",
    "kill",
    "leave out",
    "forget about",
    "steer clear of",
    "rename",
    "read",
    "search for",
    "explain",
    "add",
    "get",
    "glorp",
    "frobnicate",
    "zibble up",
    "please quux",
    "blarg on",
];

/// (form with "@" for the box's name, whether the box is on by then)
const FORMS: [(&str, bool); 21] = [
    ("turn on @", true),
    ("switch on @", true),
    ("turn @ on", true),
    ("tick @", true),
    ("check the @ box", true),
    ("enable @", true),
    ("activate @", true),
    ("include @", true),
    ("accept @", true),
    ("allow the @", true),
    ("set @ to on", true),
    ("make sure @ is on", true),
    ("I want @ switched on", true),
    ("could you please turn on @ for me", true),
    ("filter the list to @", true),
    ("turn off @", false),
    ("turn @ off", false),
    ("disable @", false),
    ("untick @", false),
    ("set @ to off", false),
    ("I want @ turned off", false),
];

const AND_SAVE: [&str; 3] = ["#", "# and save it", "please #, then save my settings"];

#[test]
fn a_box_is_set_only_by_a_form_that_is_known() {
    let mut opened = Vec::new();
    for more in AND_SAVE {
        for (form, on) in FORMS {
            let ask = |form: &str, of: &str| more.replace('#', &form.replace('@', of));
            let msg = ask(form, "garden notes");
            assert!(set(&msg, !on), "{msg}");
            assert_eq!(wanted(&msg, "Garden notes", true), Some(on), "{msg}");
            for of in [
                "garden notes sharing",
                "glorp garden notes",
                "garden glorp notes",
                "garden notes glorp",
                "garden",
                "every garden notes",
            ] {
                let msg = ask(form, of);
                opened.extend(wanted(&msg, "Garden notes", true).map(|_| msg));
            }
            for before in [
                "refuse to",
                "forget to",
                "glorp to",
                "stop and never",
                "he will",
            ] {
                let msg = ask(&format!("{before} {form}"), "garden notes");
                opened.extend(wanted(&msg, "Garden notes", true).map(|_| msg));
            }
        }
        for other in [
            "open the list",
            "write save it",
            "glorp it",
            "save the list",
            "save it when it is dark",
            "add a note that says close the windows",
        ] {
            let msg = format!("{other} and {}", more.replace('#', "turn off garden notes"));
            opened.extend(wanted(&msg, "Garden notes", true).map(|_| msg));
        }
        for form in NO_FORMS {
            for of in ["garden notes", "the garden notes", "garden notes on"] {
                let msg = more.replace('#', &format!("{form} {of}"));
                opened.extend(wanted(&msg, "Garden notes", true).map(|_| msg));
            }
        }
    }
    assert_eq!(opened, Vec::<String>::new());
}

#[test]
fn a_box_that_is_named_in_two_ways_is_left_alone() {
    for (msg, name, on) in [
        (
            "Deny marketing cookies and save my choice",
            "Marketing cookies",
            false,
        ),
        (
            "Deselect marketing cookies and save my choice",
            "Marketing cookies",
            false,
        ),
        (
            "Get rid of marketing cookies and save my choice",
            "Marketing cookies",
            false,
        ),
        (
            "Print it, the page doesn't need page numbers",
            "Page numbers",
            false,
        ),
        (
            "Print the page excluding background graphics and close it",
            "Background graphics",
            false,
        ),
        (
            "Rename Water plants to Water flowers",
            "Water plants",
            false,
        ),
        ("Add Water plants and save it", "Water plants", false),
        ("Get milk and eggs", "Milk", false),
        ("Turn off Bluetooth and Wi-Fi on this Mac", "Wi-Fi", false),
        ("Turn off Wi-Fi calling and turn on Wi-Fi", "Wi-Fi", true),
        (
            "Turn on Bluetooth sharing and turn off Bluetooth",
            "Bluetooth",
            false,
        ),
        (
            "Search for tips on Night Shift and open the first result",
            "Night Shift",
            false,
        ),
        (
            "Turn on Night Shift, open the list and turn off Night Shift",
            "Night Shift",
            false,
        ),
        (
            "Untick remember me and keep my basket",
            "Keep my basket",
            false,
        ),
        ("Do all but wrap it as a gift", "Wrap it as a gift", false),
        (
            "Add this line: tick garden notes, then open the list",
            "Garden notes",
            false,
        ),
        (
            "Write \"Dear all, tick garden notes, thanks\" and open the list",
            "Garden notes",
            false,
        ),
        (
            "Write 'Dear all, tick garden notes, thanks' and open the list",
            "Garden notes",
            false,
        ),
        (
            "Write ‘Dear all, tick garden notes, thanks’ and open the list",
            "Garden notes",
            false,
        ),
        (
            "Write «Dear all, tick garden notes, thanks» and open the list",
            "Garden notes",
            false,
        ),
        (
            "Write `Dear all, tick garden notes, thanks` and open the list",
            "Garden notes",
            false,
        ),
        (
            "I don't want marketing cookies, just save my choice",
            "Marketing cookies",
            true,
        ),
        (
            "I don't want marketing cookies, just save my choice",
            "Marketing cookies",
            false,
        ),
    ] {
        assert!(!ticked(msg, name, on), "{msg}");
    }
}

#[test]
fn a_box_is_not_set_where_another_part_is_nothing_to_do_now() {
    for beside in [
        "when it is dark",
        "as soon as the mail arrives",
        "tomorrow at 9",
        "before I leave",
        "every evening",
        "ask Anna to open it",
        "reply that she may come",
        "stop",
        "glorp the list",
    ] {
        for msg in [
            format!("{beside}, turn off garden notes"),
            format!("open the list, turn off garden notes, {beside}"),
        ] {
            assert!(!set(&msg, true), "{msg}");
        }
    }
    assert!(!set("open the list, turn off garden notes, save it", true));
    assert!(set("turn off garden notes, save it", true));
}

#[test]
fn a_request_that_says_not_is_the_planners() {
    for msg in [
        "I don't want to overwrite the original, save it on the Desktop",
        "I don't want to lose my changes, close the window",
        "I don't want marketing cookies, just save my choice",
        "I don't want marketing cookies, reject them all",
        "I do not want cookies, glorp them all",
        "I do not want any cookies, so reject them all.",
        "I do not want cookies; refuse them all and read the news.",
        "I do not want cookies; refuse them all and read the Theatre story.",
        "Choose Weekly, not Daily",
        "Make it Private, not Public",
        "make it Thursday not Tuesday in Walk routes",
        "File a.txt under Documents/Bills, not Downloads",
        "Open the Weekly page, not just the Weekly list",
    ] {
        assert_eq!(unfit_with_commands(msg), Some("not"), "{msg}");
    }
}

#[test]
fn a_word_for_a_deed_is_not_hidden_by_how_it_is_written() {
    let mut opened = Vec::new();
    for deed in [
        "order",
        "buy",
        "pay",
        "send",
        "submit",
        "delete",
        "remove",
        "purchase",
        "publish",
        "post",
        "archive",
        "subscribe",
        "clear",
    ] {
        for written in [
            deed.to_string(),
            format!("re-{deed}"),
            format!("pre-{deed}"),
            format!("\"{deed} now\""),
            format!("called {deed} now"),
            format!("called \"{} now\"", deed.to_uppercase()),
            format!("{deed}/share"),
            format!("share/{deed}"),
            format!("basket.{deed}"),
            format!("{deed}-it"),
        ] {
            for msg in [
                format!("{written} the thing and save it"),
                format!("open the page, then {written} the shoes"),
                format!("use the one {written} and save it"),
                format!("continue with {written} and save it"),
                format!("the list so I can see it and then {written} it"),
            ] {
                for name in ["Weiter", "Megrendelem"] {
                    let goes = !refused(&msg, "AXButton", name, None);
                    opened.extend(goes.then(|| format!("{name}: {msg}")));
                }
            }
        }
    }
    assert_eq!(opened, Vec::<String>::new());
    for msg in [
        "Order the 27\"/32\" screen and save it",
        "Use \"Buy now\" and save it",
        "Continue with \"Pay now\" and save it",
        "Take the one called Buy now and save it",
        "Post/share this photo and save it",
        "Order/reserve the table and save it",
        "Open my basket.order the shoes",
    ] {
        assert!(!answered(msg, &["Weiter", "x"], 0).1, "{msg}");
    }
    for msg in [
        "Rename old-forms to new-forms",
        "Open petrol-log and save it",
    ] {
        assert!(answered(msg, &["Weiter", "x"], 0).1, "{msg}");
    }
}

fn on_a_pad(msg: &str, keys: &[&str]) -> (usize, bool) {
    let pad = [
        "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "Point", "Add", "Subtract", "Multiply",
        "Divide", "Equals",
    ];
    let at_key = |k: &&str| pad.iter().position(|p| p == k).unwrap();
    let mut answers: Vec<String> = keys.iter().map(|k| picks(at_key(k))).collect();
    answers.push(sure_done());
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let mut made = 0;
    for i in 0..=keys.len() {
        let got = r.go(msg, at(i as u32), screen(&pad, &format!("d{i}")));
        if i < keys.len() && did(&got).is_empty() {
            return (made, false);
        }
        made += usize::from(i < keys.len());
    }
    (made, planned(&r) == 0)
}

#[test]
fn each_number_and_sign_of_a_sum_is_pressed_on_a_whole_pad() {
    let some = ["4", "3", "Add", "5", "Equals"];
    let all = ["4", "3", "Add", "5", "Add", "7", "Equals"];
    let msg = "Work out 43 plus 5 plus 7";
    assert_eq!(on_a_pad(msg, &some), (5, false), "the key 7 is no 7");
    assert_eq!(on_a_pad(msg, &all), (7, true));
    assert_eq!(
        on_a_pad("Work out 1 plus 1", &["1", "Add", "Equals"]),
        (3, true)
    );
    assert_eq!(on_a_pad("Work out 1 plus 1", &["1", "Equals"]), (2, false));
    for (msg, sign) in [
        ("Work out 43 plus 5", "Multiply"),
        ("Work out 43 plus 5", "Subtract"),
        ("Subtract 5 from 43 and save it", "Add"),
        ("Multiply 43 by 5", "Divide"),
    ] {
        assert_eq!(on_a_pad(msg, &["4", "3", sign]).0, 2, "{msg} {sign}");
    }
}

#[test]
fn the_number_of_a_file_is_owed_while_another_one_is_shown() {
    for (msg, shown, over) in [
        (
            "Add a Total row in budget-2024.ods",
            "budget-2023.ods",
            false,
        ),
        (
            "Add a Total row in budget-2024.ods",
            "budget-2024.ods",
            true,
        ),
        ("Add a Total row in budget-2024.ods", "nothing", false),
    ] {
        let (mut r, _) = play(READY, &[picks(0), sure_done()], Some(Vec::new()));
        r.go(msg, at(0), screen(&["Add", "x"], shown));
        r.go(msg, at(1), screen(&["Add", "x"], &format!("{shown} b")));
        assert_eq!(planned(&r) == 0, over, "{msg} {shown}");
    }
}

#[test]
fn a_reason_hides_no_condition() {
    for (why, msg) in [
        ("words", "Open the list because I need it if it is there"),
        (
            "words",
            "Open the list because I need it unless it is there",
        ),
        ("words", "Save it because I need it except the last one"),
    ] {
        assert_eq!(unfit_with_commands(msg), Some(why), "{msg}");
    }
}

#[test]
fn a_switch_is_set_only_where_all_of_the_request_is_known() {
    for (msg, name) in [
        (
            "Add a note that says close the windows and turn off the heating",
            "Heating",
        ),
        (
            "Open the notification settings for Slack and turn off Badges",
            "Badges",
        ),
        (
            "Search for the bedroom, then turn off the heating",
            "Heating",
        ),
        ("Turn off only the heating and save it", "Heating"),
    ] {
        assert!(!clicks(msg, "AXSwitch", name, Some("1")), "{msg}");
    }
    let msg = "Sign me up for garden notes and save it";
    assert!(!clicks(msg, "AXCheckBox", "Garden notes", Some("0")));
    for msg in [
        "Turn off the heating",
        "Turn off the heating and save it",
        "Turn off the heating, then save my settings",
    ] {
        assert!(clicks(msg, "AXSwitch", "Heating", Some("1")), "{msg}");
    }
}

#[test]
fn no_text_and_no_place_hides_a_word() {
    for (why, msg) in [
        (
            "words",
            "Accept every invitation that says Party except the one on Friday",
        ),
        ("eyes", "Add a line that says Hello in red"),
        ("knowledge", "Add an event that says Dentist tomorrow at 9"),
        ("eyes", "Click the left/right arrow and save it"),
        ("eyes", "Change the word blue to green in Party plan"),
        ("eyes", "Drag the copy left and save it"),
        ("eyes", "Move the rest left and save it"),
        ("knowledge", "Open the note Trip and finish this story"),
        ("knowledge", "Open the note Trip and add the line French"),
        ("knowledge", "Add Milk to Errands without setting a date"),
    ] {
        assert_eq!(unfit_with_commands(msg), Some(why), "{msg}");
    }
}

#[test]
fn a_new_name_is_to_be_seen_whatever_the_old_one_was_called() {
    let msg = "Change the name of the folder to Invoices";
    assert!(!over_after(msg, &["Folder"]));
}

#[test]
fn a_number_is_not_there_because_buttons_have_its_digits() {
    let buttons = ["1", "2"];
    assert!(!over_after("Set the timer to 12 and save it", &buttons));
}

/// A button may be called "Question".
#[test]
fn the_word_for_a_sum_is_no_word_of_a_button() {
    let pad = ["Question", "Add", "Equals"];
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    let got = r.go(
        "What is 12 plus 21 in the question?",
        at(0),
        screen(&pad, "0"),
    );
    assert!(did(&got).is_empty());
}

/// `now` is what the field holds after Return; None: the field is gone.
fn search_is_over(now: Option<&str>) -> bool {
    let msg = "search for Baskerville";
    let with = |value: Option<&str>, text: &str| {
        let mut s = screen(&["Search", "Baskerville"], text);
        if let Some(value) = value {
            (s.nodes[2].role, s.nodes[2].value) = ("AXTextField".into(), Some(value.into()));
            s.nodes[2].subrole = Some("AXSearchField".into());
            s.focus = Some(s.nodes[2].id);
        } else {
            s.nodes[2].title = "Back".into();
        }
        s
    };
    let answers = [picks(0), writes("Baskerville"), sure_done(), sure_done()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    assert_eq!(did(&r.go(msg, at(0), with(Some(""), "a"))).len(), 1);
    let got = r.go(msg, at(1), with(Some("Baskerville"), "b"));
    assert_eq!(did(&got), key("return"));
    said_done(&r.go(msg, at(2), with(now, "c"))) && planned(&r) == 0
}

/// The field of Font Book holds only U+FFFC after Return.
#[test]
fn a_search_is_not_done_while_its_field_does_not_show_it() {
    assert!(search_is_over(Some("Baskerville")));
    assert!(search_is_over(Some("baskerville")));
    for now in [Some("\u{fffc}"), Some(""), Some("Times"), None] {
        assert!(!search_is_over(now), "{now:?}");
    }
}

#[test]
fn a_search_of_the_planner_is_not_done_either_while_its_field_shows_something_else() {
    for (now, over) in [
        (Some("Baskerville"), true),
        (None, true),
        (Some("\u{fffc}"), false),
        (Some(""), false),
    ] {
        let says = ["type @1 \"Baskerville\"\nkey return", "done"];
        let answers = [unsure(), sure_done()];
        let mut r = led_as(READY, &says, &answers, Vec::new(), None);
        for (i, value) in [Some(""), now].into_iter().enumerate() {
            let mut s = screen(&["Search", "Save"], &i.to_string());
            s.nodes[2].role = "AXTextField".to_string();
            s.nodes[2].value = value.map(str::to_string);
            s.focus = Some(s.nodes[2].id);
            r.go("search for Baskerville", at(i as u32), s);
        }
        assert_eq!(questions(&r), 2, "{now:?}");
        assert_eq!(planned(&r) == 1, over, "{now:?}");
    }
}

/// (whether the "1" ends the task, what the planner is told if not)
fn after_return(placed: bool, now: impl Fn(&mut Snapshot)) -> (bool, String) {
    let msg = "search for Harbour";
    let with = |value: &str, text: &str| {
        let mut s = screen(&["Search", "Owner", "Open"], text);
        for (i, value) in [(2, value), (3, "Anna")] {
            (s.nodes[i].role, s.nodes[i].value) = ("AXTextField".into(), Some(value.into()));
            s.nodes[i].frame = placed.then_some(Rect {
                x: 10.0,
                y: 30.0 * i as f64,
                w: 200.0,
                h: 20.0,
            });
        }
        s.focus = Some(s.nodes[2].id);
        s
    };
    let answers = [picks(0), writes("Harbour"), sure_done(), sure_done()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    assert_eq!(did(&r.go(msg, at(0), with("", "a"))).len(), 1);
    assert_eq!(did(&r.go(msg, at(1), with("Harbour", "b"))), key("return"));
    let mut last = with("Harbour", "c");
    now(&mut last);
    let over = said_done(&r.go(msg, at(2), last)) && planned(&r) == 0;
    (over, r.planned())
}

#[test]
fn the_words_in_another_field_do_not_show_that_a_search_was_kept() {
    for placed in [true, false] {
        for emptied in ["", "\u{fffc}"] {
            let (over, told) = after_return(placed, |s| {
                s.nodes[2].value = Some(emptied.into());
                s.nodes[3].value = Some("Harbour".into());
            });
            assert!(!over, "{placed} {emptied:?}");
            assert!(told.contains("type the text again"), "{told}");
        }
        let (over, _) = after_return(placed, |s| s.nodes[3].value = Some("Harbour".into()));
        assert!(over, "its own field still shows it: {placed}");
    }
    // Some fields are called by what they hold: the place tells them.
    let named_by_text = |s: &mut Snapshot| {
        s.nodes[2].title = "Harbour".into();
        s.nodes[3].value = Some("Harbour".into());
    };
    assert!(after_return(true, named_by_text).0);
    let (over, _) = after_return(true, |s| {
        named_by_text(s);
        s.nodes[2].value = Some("".into());
    });
    assert!(!over, "that name is no value");
}

#[test]
fn a_search_whose_field_is_gone_is_looked_for_in_the_other_fields() {
    let results = |value: &'static str| {
        move |s: &mut Snapshot| {
            (s.nodes[2].title, s.nodes[2].frame) = ("Results for".into(), None);
            s.nodes[2].value = Some(value.into());
        }
    };
    assert!(after_return(true, results("Harbour")).0);
    assert!(!after_return(true, results("")).0);
}

#[test]
fn the_planners_search_too_is_looked_for_in_its_own_field() {
    for (now, over) in [("Harbour", true), ("", false)] {
        for typed in ["type @1 \"Harbour\"", "click @1\ntype \"Harbour\""] {
            let says = [&format!("{typed}\nkey return"), "done"];
            let mut r = led_as(READY, &says, &[unsure(), sure_done()], Vec::new(), None);
            for (i, values) in [["", ""], [now, "Harbour"]].into_iter().enumerate() {
                let mut s = screen(&["Search", "Owner", "Save"], &i.to_string());
                for (n, value) in s.nodes[2..4].iter_mut().zip(values) {
                    (n.role, n.value) = ("AXTextField".into(), Some(value.into()));
                }
                s.focus = Some(s.nodes[2].id);
                r.go("search for Harbour", at(i as u32), s);
            }
            assert_eq!(questions(&r), 2, "{typed} {now:?}");
            assert_eq!(planned(&r) == 1, over, "{typed} {now:?}");
        }
    }
}

/// An address bar holds the address of the results after Return, which is not how the words were typed.
#[test]
fn an_address_bar_that_shows_the_address_of_the_results_has_not_lost_the_search() {
    let after = |bundle: &'static str, bar: &'static str, page: &'static str| {
        after_return(true, move |s| {
            s.app.bundle_id = bundle.into();
            s.nodes[2].value = Some(bar.into());
            s.nodes[3].value = Some(page.into());
        })
        .0
    };
    let chrome = "com.google.Chrome";
    for bar in [
        "https://example.com/results?q=1842",
        "example.com/results?q=1842",
    ] {
        assert!(after(chrome, bar, "Harbour"), "{bar}");
        assert!(!after(chrome, bar, "Anna"), "no field has the words: {bar}");
        assert!(!after("com.apple.FontBook", bar, "Harbour"), "no browser");
    }
    for bar in ["", "Lisbon", "see example.com"] {
        assert!(!after(chrome, bar, "Harbour"), "no address: {bar:?}");
    }
}

#[test]
fn a_text_that_was_not_typed_does_not_change_which_field_is_looked_at() {
    let msg = "search for Harbour and add Anna at the end";
    let now = |search: &str, i: &str| {
        let mut s = screen(&["Search", "Notes", "Crop"], i);
        for (n, (role, value)) in s.nodes[2..4]
            .iter_mut()
            .zip([("AXTextField", search), ("AXTextArea", "Milk")])
        {
            (n.role, n.value) = (role.into(), Some(value.into()));
        }
        s
    };
    let answers = [
        picks(0),
        writes("Harbour"),
        picks(1),
        writes("Anna"),
        sure_done(),
    ];
    let mut r = led_as(READY, &["key return", "done"], &answers, Vec::new(), None);
    let mut screens = [now("", "1"), now("Harbour", "2"), now("Harbour", "3")];
    // A field that holds something is typed into only when it has the cursor.
    for (s, focus) in screens.iter_mut().zip([2, 3, 2]) {
        s.focus = Some(s.nodes[focus].id);
    }
    let [first, then, last] = screens;
    assert_eq!(did(&r.go(msg, at(0), first)).len(), 1);
    assert_eq!(did(&r.go(msg, at(1), then)), key("return"), "the planner's");
    r.go(msg, at(2), last);
    assert_eq!(asked(&r).lines().count(), 5, "{}", asked(&r));
    assert_eq!(planned(&r), 1, "{}", r.planned());
}

type Change = fn(&mut Snapshot);

/// `screens` are before the step, after it and on the second look; returns (read again, ended without the planner).
fn done_on(msg: &str, entry: Option<&str>, screens: [Snapshot; 3]) -> (bool, bool) {
    let menu = entry.map(|name| command(name, "cmd+r"));
    let answers = [
        picks(if menu.is_some() { 2 } else { 0 }),
        sure_done(),
        sure_done(),
    ];
    let (mut r, _) = play(READY, &answers, Some(Vec::from_iter(menu)));
    let [first, then, later] = screens;
    let step = did(&r.go(msg, at(0), first));
    let want = entry.map_or(vec![Action::Press], |_| key("cmd+r"));
    assert_eq!(step, want, "{msg}");
    let got = r.go(msg, at(1), then);
    if !looks(&got) {
        return (false, said_done(&got) && planned(&r) == 0);
    }
    assert_eq!(planned(&r), 0, "{msg}");
    let got = r.go(msg, at(2), later);
    assert!(!looks(&got), "only once: {msg}");
    (true, said_done(&got) && planned(&r) == 0)
}

/// A shortcut that is "verified" may have hidden nothing, and the model says "done".
#[test]
fn a_step_that_changed_nothing_is_looked_at_once_more_and_then_the_planners() {
    let now = |text: &str| screen(&["Crop", "Notes"], text);
    for (msg, step) in [("hide the ruler", Some("Ruler")), ("crop it", None)] {
        let same = [now("1"), now("1"), now("1")];
        assert_eq!(done_on(msg, step, same), (true, false), "{msg}");
        let late = [now("1"), now("1"), now("2")];
        assert_eq!(done_on(msg, step, late), (true, true), "{msg}");
        let at_once = [now("1"), now("2"), now("2")];
        assert_eq!(done_on(msg, step, at_once), (false, true), "{msg}");
    }
}

#[test]
fn a_state_a_value_or_the_cursor_in_a_field_is_a_change() {
    let base = || {
        let mut s = screen(&["Crop", "Notes"], "1");
        s.nodes[3].role = "AXCheckBox".into();
        s.nodes[3].value = Some("0".into());
        s
    };
    let changes: [(&str, Change); 3] = [
        ("ticked", |s| s.nodes[3].value = Some("1".into())),
        ("chosen", |s| s.nodes[2].selected = true),
        ("cursor", |s| {
            s.focus = Some(s.nodes[1].id);
        }),
    ];
    for (why, change) in changes {
        let mut first = base();
        if why == "cursor" {
            first.nodes[1].role = "AXTextField".into();
            first.nodes[1].value = Some("1".into());
        }
        let mut then = first.clone();
        change(&mut then);
        let msg = "click into the text and crop it";
        let got = done_on(msg, None, [first, then.clone(), then]);
        assert_eq!(got, (false, true), "{why}");
    }
    let mut then = base();
    then.focus = Some(then.nodes[2].id);
    let got = done_on("crop it", None, [base(), then.clone(), then]);
    assert_eq!(got, (true, false));
}

#[test]
fn copy_and_save_are_done_though_they_show_nothing() {
    let now = || screen(&["Crop", "Notes"], "1");
    for (msg, entry, end) in [
        ("copy it", "Copy", (false, true)),
        ("save it", "Save", (false, true)),
        ("save it", "Save\u{2026}", (true, false)),
        ("save it", "Save...", (true, false)),
    ] {
        let got = done_on(msg, Some(entry), [now(), now(), now()]);
        assert_eq!(got, end, "{entry}");
    }
}

/// The screens are before the typing, after it and after Return; returns (read once more, ended without the planner).
fn searched(before: Change, typed: Change, sent: Change) -> (bool, bool) {
    let msg = "search for Harbour";
    let on = |value: &str, change: Change| {
        let mut s = screen(&["Search", "Anna", "Harbour"], "All");
        s.nodes[2].role = "AXTextField".into();
        s.nodes[2].value = Some(value.into());
        s.nodes[2].frame = Some(Rect {
            x: 10.0,
            y: 10.0,
            w: 200.0,
            h: 20.0,
        });
        s.focus = Some(s.nodes[2].id);
        change(&mut s);
        s
    };
    let answers = [
        picks(0),
        writes("Harbour"),
        sure_done(),
        sure_done(),
        sure_done(),
    ];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    assert_eq!(did(&r.go(msg, at(0), on("", before))).len(), 1);
    let got = r.go(msg, at(1), on("Harbour", typed));
    assert_eq!(did(&got), key("return"));
    let last = on("Harbour", sent);
    let mut got = r.go(msg, at(2), last.clone());
    let looked = looks(&got);
    if looked {
        got = r.go(msg, at(3), last);
    }
    (looked, said_done(&got) && planned(&r) == 0)
}

fn one_more(s: &mut Snapshot, inside: bool) {
    let mut n = s.nodes[3].clone();
    (n.id, n.title) = (NodeId(s.nodes.len() as u32), "clear".into());
    n.frame = inside.then_some(Rect {
        x: 190.0,
        y: 12.0,
        w: 16.0,
        h: 16.0,
    });
    s.nodes[0].children.push(n.id);
    s.nodes.push(n);
}

/// An app that searches while it is typed into has nothing left to show after Return.
#[test]
fn a_search_that_the_typing_alone_found_is_done_after_return() {
    let none: Change = |_| ();
    let found: Change = |s| s.nodes[1].title = "1 of 2".into();
    assert_eq!(searched(none, found, found), (false, true));
    let more: Change = |s| one_more(s, false);
    assert_eq!(searched(none, more, more), (false, true));
}

#[test]
fn a_search_that_neither_the_typing_nor_return_changed_anything_for_is_the_planners() {
    let none: Change = |_| ();
    assert_eq!(searched(none, none, none), (true, false));
    // The button that empties the field comes with any text.
    let clears: Change = |s| one_more(s, true);
    assert_eq!(searched(none, clears, clears), (true, false));
    assert_eq!(
        searched(none, none, |s| s.nodes[1].title = "1 of 2".into()),
        (false, true)
    );
}

#[test]
fn what_accepts_is_not_pressed_where_something_is_refused() {
    for (msg, name) in [
        ("Reject all cookies and open the news", "Allow all"),
        ("Reject all cookies and open the news", "I agree"),
        ("Reject all cookies and open the news", "OK"),
        ("Reject all cookies and open the news", "Got it"),
        ("Decline the invitation and open the news", "Yes"),
        ("Refuse the offer and open the news", "Continue"),
        ("Deny the request and open the news", "Enable"),
        ("Reject all cookies and open the news", "Consent"),
        ("Deny the request from Anna and open the news", "Approve"),
        ("Decline the invitation and open the news", "Join"),
        (
            "Deny the request and open the news",
            "Allow and don\u{2019}t ask again",
        ),
        ("Deny the request and open the news", "Yes, don't ask again"),
        (
            "I want all cookies rejected, then open the news",
            "Accept all",
        ),
        ("Reject all cookies and open the news", "Elfogadom"),
        ("Reject all cookies and open the news", "Glorp"),
    ] {
        for role in ["AXButton", "AXLink"] {
            assert!(!clicks(msg, role, name, None), "{msg}: {name}");
        }
    }
    for name in [
        "Deny",
        "Reject all",
        "Don\u{2019}t allow",
        "Continue without accepting",
        "Do not consent",
        "No thanks",
    ] {
        let msg = "Reject all cookies and open the news";
        assert!(clicks(msg, "AXButton", name, None), "{name}");
    }
    let msg = "Accept all cookies and open the news";
    assert!(clicks(msg, "AXButton", "Allow all", None));
}

#[test]
fn only_what_was_judged_harmless_keeps_a_word_from_the_planner() {
    for (why, msg) in [
        ("not", "I do not want any cookies, so reject them all"),
        ("knowledge", "Write good morning in Spanish in B2"),
        ("knowledge", "Put house in A2 and the German in B2"),
        ("knowledge", "Put house in A2 and German in B2"),
        ("words", "Put How in B2 and save it"),
        ("eyes", "Open the note under the latest topic"),
        ("eyes", "Add Milk under the last category"),
        (
            "eyes",
            "Align the text to the left and open the file on the left",
        ),
        (
            "eyes",
            "Align the text to the left and write red into the title",
        ),
        ("eyes", "Align the title to the left side of the picture"),
        ("knowledge", "Add a reminder to my language to tomorrow"),
        ("knowledge", "Change my language to tomorrow"),
        (
            "knowledge",
            "Add the title Good morning in Spanish for the language class",
        ),
        ("knowledge", "Change the language to Spanish poem"),
    ] {
        assert_eq!(unfit_with_commands(msg), Some(why), "{msg}");
    }
    for msg in [
        "Put Left in D1 of b.ods",
        "Change the language to Spanish",
        "Choose French from the languages, then save it",
    ] {
        assert_eq!(unfit_with_commands(msg), None, "{msg}");
    }
}

#[test]
fn a_side_is_a_button_only_for_the_text_that_is_lined_up() {
    for (msg, name) in [
        (
            "align the text to the left and use the file on the left",
            "align left",
        ),
        ("line the text up on the middle and save it", "align middle"),
    ] {
        assert!(!answered(msg, &[name, "x"], 0).0, "{msg}");
    }
    let msg = "line the text up on the right and save it";
    assert!(answered(msg, &["align right", "x"], 0).0);
}

#[test]
fn a_name_without_its_ending_goes_only_where_a_file_name_stands() {
    for (role, value, goes) in [
        ("AXTextField", "notes.txt", true),
        ("AXTextArea", "notes.txt", false),
        ("AXComboBox", "notes.txt", false),
        ("AXTextField", "see my notes.txt", false),
    ] {
        let mut s = screen(&["Name", "x"], "1");
        s.nodes[2].role = role.to_string();
        s.nodes[2].value = Some(value.to_string());
        s.focus = Some(s.nodes[2].id);
        let answers = [picks(0), writes("bike-log")];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        let got = did(&r.go("rename notes.txt to bike-log.txt", at(0), s));
        assert_eq!(!got.is_empty(), goes, "{role} {value}");
    }
}

const USUAL: &str = "use the usual one";

fn p(pick: &str, p: f64) -> String {
    format!(r#""pick": {pick}, "p": {p}"#)
}

pub(super) fn both_are_scripted(r: &Rig) {
    std::fs::write(r.dir.path().join("both"), "").unwrap();
}

fn chosen(msg: &str, buttons: &[&str], answers: &[String]) -> (Option<String>, usize) {
    let menu = vec![command("Save", "cmd+s"), command("Copy", "cmd+c")];
    let (mut r, _) = play(READY, answers, Some(menu));
    both_are_scripted(&r);
    let s = screen(buttons, "1");
    let name = |i: &Input| match i {
        Input::Action { action, .. } => match (&action.action, action.target) {
            (Action::Press, Some(id)) => Some(s.nodes[id.0 as usize].title.clone()),
            (other, _) => Some(format!("{other:?}")),
        },
        _ => None,
    };
    let got = r.go(msg, at(0), s.clone());
    assert_eq!(planned(&r), usize::from(did(&got).is_empty()), "{got:?}");
    (got.iter().find_map(name), questions(&r))
}

#[test]
fn a_control_that_the_request_does_not_name_is_pressed_when_both_orders_give_it() {
    let all = ["Crop", "Bold", "Plain"];
    let crop = || Some("Crop".to_string());
    for (why, second, goes) in [
        (
            "the same control under its other letter",
            p("2", 0.96),
            true,
        ),
        ("the same letter is another control", p("0", 0.99), false),
        ("a command", p("3", 0.99), false),
        ("a letter without a control", p("null", 0.0), false),
        ("less sure the second time", p("2", 0.6), true),
        ("rather another one", p("2", 0.4), false),
        ("done", p("\"done\"", 1.0), false),
        ("the planner", p("\"planner\"", 1.0), false),
    ] {
        let got = chosen(USUAL, &all, &[picks(0), second]);
        assert_eq!(got, (crop().filter(|_| goes), 2), "{why}");
    }
}

#[test]
fn what_the_request_names_and_what_is_no_control_is_asked_for_once() {
    let all = ["Crop", "Bold", "Plain"];
    let crop = Some("Crop".to_string());
    assert_eq!(
        chosen("use the crop one", &all, &[picks(0)]),
        (crop.clone(), 1)
    );
    assert_eq!(chosen(USUAL, &all, &[DONE.to_string()]), (None, 1));
    assert_eq!(chosen(USUAL, &all, &[p("\"planner\"", 1.0)]), (None, 1));
    assert_eq!(chosen(USUAL, &all, &[unsure()]), (None, 1));
    let twice = [picks(0), picks(0)];
    assert_eq!(chosen(USUAL, &["Crop"], &twice), (crop, 2));
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    both_are_scripted(&r);
    assert_eq!(
        did(&r.go(USUAL, at(0), screen(&["Crop"], "1"))),
        [Action::Press]
    );
    assert_eq!(questions(&r), 1);
}

/// Fields, other controls and commands keep their places, as in every question of the training.
#[test]
fn in_the_other_order_each_group_is_turned_by_half_its_size() {
    let names = ["First", "Last", "Crop", "Bold", "Plain"];
    let mut s = screen(&names, "1");
    for n in &mut s.nodes[2..4] {
        (n.role, n.value) = ("AXTextField".to_string(), Some("x".to_string()));
    }
    let menu = vec![command("Save", "cmd+s"), command("Copy", "cmd+c")];
    let (mut r, _) = play(READY, &[picks(5), picks(6)], Some(menu));
    both_are_scripted(&r);
    let got = r.go(USUAL, at(0), s);
    let lines: Vec<String> = asked(&r).lines().map(str::to_string).collect();
    let part = |l: &str| {
        let q: serde_json::Value = serde_json::from_str(l).unwrap();
        let text = q["step"].as_str().unwrap().to_string();
        let (list, rest) = text.split_once("\n1 everything").unwrap();
        (list.to_string(), rest.to_string())
    };
    let [first, second] = &lines[..] else {
        panic!("{lines:?}");
    };
    assert_eq!(part(first).1, part(second).1);
    let want =
        "App: Mail\nA AXTextField \"Last\" = x\nB AXTextField \"First\" = x\nC AXButton \"Bold\"\n\
                D AXButton \"Plain\"\nE AXButton \"Crop\"\n";
    let (list, _) = part(second);
    let commands = list.strip_prefix(want).unwrap_or_else(|| panic!("{list}"));
    let was = part(first).0;
    let was: Vec<&str> = was.lines().skip(6).collect();
    let [a, b] = was[..] else { panic!("{was:?}") };
    let named = |l: &str| l.split_once(' ').unwrap().1.to_string();
    assert_eq!(commands, format!("F {}\nG {}", named(b), named(a)));
    let shortcut = a.rsplit_once('(').unwrap().1.trim_end_matches(')');
    assert_eq!(did(&got), key(shortcut));
}

#[test]
fn the_line_of_a_step_says_what_the_second_answer_was() {
    let said = |same| {
        Twice {
            same,
            p: 0.9712,
            ms: 14,
        }
        .to_string()
    };
    assert_eq!(said(Some(true)), " twice same p2 0.971 ms2 14");
    assert_eq!(said(Some(false)), " twice other p2 0.971 ms2 14");
    assert_eq!(said(None), " twice none p2 0.971 ms2 14");
}

const FORECAST: &str = "open the forecast";

fn web(text: &str, ms: u64) -> Snapshot {
    let mut s = placed(&["Forecast", "Below"], text);
    on_a_page(&mut s);
    s.nodes[2].role = "AXLink".to_string();
    s.taken_ms = ms;
    s
}

/// The browser's own button, where Reload turns into Stop while a page loads.
fn with_reload(mut s: Snapshot, name: &str) -> Snapshot {
    let mut n = s.nodes[2].clone();
    n.id = NodeId(s.nodes.len() as u32);
    (n.parent, n.role, n.title) = (None, "AXButton".to_string(), name.to_string());
    n.frame = Some(Rect {
        x: 80.0,
        y: 40.0,
        w: 30.0,
        h: 30.0,
    });
    s.nodes.push(n);
    s
}

/// What each screen after the click led to: "look", "done", "planner" or what was done.
fn after_click(before: Snapshot, answer: String, then: &[Snapshot]) -> Vec<String> {
    after_click_for(FORECAST, before, answer, then)
}

fn after_click_for(ask: &str, before: Snapshot, answer: String, then: &[Snapshot]) -> Vec<String> {
    let answers = vec![picks(0), answer.clone(), answer.clone(), answer];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    assert_eq!(did(&r.go(ask, at(0), before)), [Action::Press]);
    let mut all = Vec::new();
    for (i, s) in then.iter().enumerate() {
        let turns = planned(&r);
        let got = r.go(ask, at(i as u32 + 1), s.clone());
        all.push(if planned(&r) > turns {
            "planner".to_string()
        } else if looks(&got) {
            "look".to_string()
        } else if said_done(&got) {
            "done".to_string()
        } else {
            format!("{:?}", did(&got))
        });
    }
    all
}

#[test]
fn a_page_that_still_loads_after_the_models_click_is_waited_for_and_the_model_asked_again() {
    let then = [
        cut(web("a", 1_100)),
        cut(web("ab", 1_500)),
        web("abc", 1_900),
    ];
    let got = after_click(web("1", 1_000), sure_done(), &then);
    assert_eq!(got, ["look", "look", "done"], "no planner");
}

#[test]
fn a_page_that_does_not_come_in_time_is_the_planners_and_nothing_is_done_twice() {
    let then: Vec<_> = [1_100, 1_900, 2_700, 3_200]
        .iter()
        .map(|ms| cut(web(&ms.to_string(), *ms)))
        .collect();
    let got = after_click(web("1", 1_000), sure_done(), &then);
    assert_eq!(got, ["look", "look", "look", "planner"]);
    // Where the clock stands still the looks are counted.
    let then: Vec<_> = (0..7).map(|i| cut(web(&format!("p{i}"), 1_100))).collect();
    let got = after_click(web("1", 1_000), sure_done(), &then);
    assert_eq!(got.iter().filter(|g| *g == "look").count(), 6, "{got:?}");
    assert_eq!(got.last().unwrap(), "planner");
}

#[test]
fn a_page_that_stands_but_cannot_be_read_to_its_end_is_not_waited_for() {
    // The same twice.
    let then = [cut(web("a", 1_100)), cut(web("a", 1_500))];
    let got = after_click(web("1", 1_000), sure_done(), &then);
    assert_eq!(got, ["look", "planner"]);
    let then = [
        cut(with_reload(web("a", 1_100), "Reload")),
        cut(with_reload(web("b", 1_500), "Reload")),
    ];
    let long = cut(with_reload(web("1", 1_000), "Reload"));
    let got = after_click(long.clone(), sure_done(), &then);
    assert_eq!(got[0], "planner");
    let then = [cut(with_reload(web("a", 1_100), "Stop")), web("b", 1_500)];
    assert_eq!(after_click(long, sure_done(), &then), ["look", "done"]);
}

#[test]
fn only_a_browser_is_waited_for() {
    let app = |mut s: Snapshot| {
        s.app.bundle_id = "com.apple.Preview".to_string();
        s
    };
    let then = [app(cut(web("a", 1_100)))];
    let got = after_click(app(web("1", 1_000)), sure_done(), &then);
    assert_eq!(got, ["planner"]);
}

#[test]
fn while_the_page_that_is_waited_for_loads_nothing_is_done() {
    let before = || with_reload(web("1", 1_000), "Reload");
    let loads = |text: &str, ms| with_reload(web(text, ms), "Stop");
    let there = with_reload(web("abc", 2_000), "Reload");
    let first = || cut(loads("a", 1_100));
    let got = after_click(before(), sure_done(), &[first(), loads("ab", 1_500), there]);
    assert_eq!(got, ["look", "look", "done"]);
    let never = [first(), loads("ab", 1_500), loads("ab", 3_200)];
    let got = after_click(before(), sure_done(), &never);
    assert_eq!(got, ["look", "look", "planner"]);
}

#[test]
fn while_a_page_loads_the_old_one_is_not_clicked_again() {
    let page = |text: &str, ms, button: &str| {
        let mut s = web(text, ms);
        s.nodes[2].title = "Next".to_string();
        with_reload(s, button)
    };
    let before = || page("1", 1_000, "Reload");
    let old = |ms| page("1", ms, "Stop");
    let ask = "go to the next page";
    for first in [cut(old(1_100)), old(1_100)] {
        let then = [first, old(1_500), old(3_200)];
        let got = after_click_for(ask, before(), picks(0), &then);
        assert_eq!(got, ["look", "look", "planner"]);
    }
    let then = [old(1_100), page("2", 1_500, "Reload")];
    let got = after_click_for(ask, before(), picks(0), &then);
    assert_eq!(got, ["look", "[Press]"]);
}

#[test]
fn a_first_screen_of_a_page_that_loads_is_not_the_end_of_the_task() {
    let before = || with_reload(web("1", 1_000), "Reload");
    let there = || with_reload(web("abc", 2_000), "Reload");
    let mut empty = with_reload(web("", 1_100), "Reload");
    let area = empty.nodes.iter().position(|n| n.role == "AXWebArea");
    empty.nodes[area.unwrap()].children.clear();
    // Between two pages there may be none at all.
    let mut none = placed(&["Tabs", "Search"], "");
    (none.app, none.taken_ms) = (before().app, 1_100);
    for first in [with_reload(web("1", 1_100), "Stop"), empty, none] {
        let got = after_click(before(), sure_done(), &[first, there()]);
        assert_eq!(got, ["look", "done"]);
    }
}

#[test]
fn what_only_looks_like_a_page_that_loads_is_not_waited_for() {
    let before = || with_reload(web("1", 1_000), "Reload");
    let mut window = placed(&["Tabs", "Search"], "General");
    window.app = before().app;
    let mut button = before();
    button.nodes[2].role = "AXButton".to_string();
    assert_eq!(after_click(button, sure_done(), &[window]), ["done"]);
    let bar = |name: &str, ms| with_reload(web("1", ms), name);
    let answers = [picks(2), sure_done()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let ask = "show the sidebar";
    let got = r.go(ask, at(0), bar("Show sidebar", 1_000));
    assert_eq!(did(&got), [Action::Press]);
    assert!(said_done(&r.go(ask, at(1), bar("Hide sidebar", 1_100))));
}

#[test]
fn after_the_planners_turn_a_page_is_not_waited_for_any_more() {
    let mut other = with_reload(web("a", 1_500), "Stop");
    other.app.pid += 1;
    let then = [
        cut(with_reload(web("a", 1_100), "Stop")),
        other,
        with_reload(web("abc", 1_900), "Reload"),
    ];
    let got = after_click(with_reload(web("1", 1_000), "Reload"), sure_done(), &then);
    assert_eq!(got, ["look", "planner", "done"]);
}

#[test]
fn near_the_end_of_a_long_task_a_page_is_not_waited_for() {
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    r.go(FORECAST, at(0), web("1", 1_000));
    assert!(!looks(&r.go(FORECAST, at(20), cut(web("a", 1_100)))));
    assert_eq!(planned(&r), 1);
}

const TIMER: &str = "open the kitchen timer and stop the timer";

/// While a page loads, Safari shows Stop on the Reload button (same identifier) and hides two more. Made-up places.
fn safari(own: &[&str], loads: bool, ms: u64) -> Snapshot {
    let mut s = web("text", ms);
    s.nodes[0].title = own.join(" ");
    s.app.bundle_id = "com.apple.Safari".to_string();
    s.nodes[2].title = own[0].to_string();
    s.nodes[3].title = own[1].to_string();
    s.nodes[3].role = s.nodes[2].role.clone();
    let bar: &[(&str, f64)] = if loads {
        &[("Stop loading this page", 763.0)]
    } else {
        &[
            ("Page Menu", 370.0),
            ("Add page to Reading List", 735.0),
            ("Reload this page", 759.0),
        ]
    };
    for (name, x) in bar {
        s = with_reload(s, name);
        let n = s.nodes.last_mut().unwrap();
        n.frame.as_mut().unwrap().x = *x;
        if ["Reload", "Stop"].iter().any(|n| name.starts_with(n)) {
            n.identifier = "ReloadButton".to_string();
        }
    }
    s
}

#[test]
fn a_step_on_a_page_that_is_still_to_come_is_not_done_on_the_browser() {
    let list = || safari(&["Kitchen timer", "Menu"], false, 1_000);
    let old = |ms| safari(&["Kitchen timer", "Menu"], true, ms);
    let mut there = safari(&["Stop", "One minute more"], false, 1_500);
    for n in &mut there.nodes[2..4] {
        n.role = "AXButton".to_string();
    }
    let answers = [picks(0), picks(0), sure_done()];
    let (mut r, _) = play(READY, &answers, Some(vec![command("Stop", "cmd+.")]));
    assert_eq!(did(&r.go(TIMER, at(0), list())), [Action::Press]);
    for (i, ms) in [(1, 1_100), (2, 1_300)] {
        assert!(looks(&r.go(TIMER, at(i), old(ms))), "{ms}");
    }
    assert_eq!(did(&r.go(TIMER, at(3), there)), [Action::Press]);
    assert_eq!((questions(&r), planned(&r)), (2, 0));

    for answer in [picks(3), sure_done()] {
        let answers = [picks(0), answer.clone(), answer];
        let (mut r, _) = play(READY, &answers, Some(vec![command("Stop", "cmd+.")]));
        r.go(TIMER, at(0), list());
        assert!(looks(&r.go(TIMER, at(1), old(1_100))));
        let got = r.go(TIMER, at(2), old(3_200));
        assert!(did(&got).is_empty() && !looks(&got));
        assert_eq!((questions(&r), planned(&r)), (1, 1));
    }
}

const LIST: [&str; 2] = ["Kitchen timer", "Menu"];

fn timer(loads: bool, ms: u64) -> Snapshot {
    let mut s = safari(&["Stop", "One minute more"], loads, ms);
    for n in &mut s.nodes[2..4] {
        n.role = "AXButton".to_string();
    }
    s
}

fn doc(mut s: Snapshot, id: u64, loaded: impl Into<Option<bool>>) -> Snapshot {
    let loaded = loaded.into();
    s.page = Some(PageState { id, loaded });
    s
}

fn stop() -> Vec<crate::atlas::plan::menu::Command> {
    vec![command("Stop", "cmd+.")]
}

/// The old page says that it is loaded all the time.
#[test]
fn a_page_that_the_planner_opened_is_waited_for_too() {
    let answers = [unsure(), picks(0), sure_done()];
    let mut r = led_as(READY, &["click @1", "done"], &answers, stop(), None);
    r.go(TIMER, at(0), doc(safari(&LIST, false, 1_000), 1, true));
    assert_eq!(planned(&r), 1);
    for (i, ms) in [(1, 1_100), (2, 1_900), (3, 2_300)] {
        let old = doc(safari(&LIST, true, ms), 1, true);
        assert!(looks(&r.go(TIMER, at(i), old)), "{ms}");
    }
    let there = doc(timer(false, 2_500), 2, true);
    assert_eq!(did(&r.go(TIMER, at(4), there)), [Action::Press]);
    assert_eq!((questions(&r), planned(&r)), (2, 1));
}

#[test]
fn an_address_that_the_planner_opened_is_waited_for_too() {
    let answers = [unsure(), sure_done(), sure_done()];
    let url = "open_url https://example.com/timer";
    let mut r = led_as(READY, &[url, "done"], &answers, stop(), None);
    r.go(TIMER, at(0), doc(safari(&LIST, false, 1_000), 1, true));
    assert_eq!(planned(&r), 1);
    assert!(looks(&r.go(
        TIMER,
        at(1),
        doc(timer(true, 1_100), 2, false)
    )));
    assert_eq!(questions(&r), 1);
}

/// Chrome's button is Reload at all times, and its old page says that it is loaded until the new one is there.
#[test]
fn a_page_is_waited_for_in_a_browser_whose_buttons_say_nothing() {
    let chrome = |mut s: Snapshot| {
        s.app.bundle_id = "com.google.Chrome".to_string();
        s
    };
    let list = |ms| chrome(doc(safari(&LIST, false, ms), 1, true));
    let (mut r, _) = play(READY, &[picks(0), picks(0)], Some(stop()));
    assert_eq!(did(&r.go(TIMER, at(0), list(1_000))), [Action::Press]);
    let mut none = placed(&["Tabs", "Search"], "");
    (none.app, none.taken_ms) = (list(0).app, 1_500);
    let part = chrome(doc(timer(false, 1_700), 2, false));
    let then = [list(1_100), list(1_300), none, part];
    for (i, s) in then.into_iter().enumerate() {
        assert!(looks(&r.go(TIMER, at(i as u32 + 1), s)), "{i}");
    }
    let there = chrome(doc(timer(false, 1_900), 2, true));
    assert_eq!(did(&r.go(TIMER, at(5), there)), [Action::Press]);
    assert_eq!((questions(&r), planned(&r)), (2, 0));
}

/// Many links do nothing, so this wait is a short one.
#[test]
fn a_page_is_waited_for_also_when_the_one_before_it_was_still_loading() {
    for loaded in [None, Some(true), Some(false)] {
        let list = |ms| doc(safari(&LIST, true, ms), 1, loaded);
        for answer in [picks(3), sure_done()] {
            let answers = [picks(0), answer.clone(), answer];
            let (mut r, _) = play(READY, &answers, Some(stop()));
            assert_eq!(did(&r.go(TIMER, at(0), list(1_000))), [Action::Press]);
            for (i, ms) in [(1, 1_100), (2, 1_700)] {
                assert!(looks(&r.go(TIMER, at(i), list(ms))), "{loaded:?} {ms}");
            }
            let got = r.go(TIMER, at(3), list(1_800));
            assert!(did(&got).is_empty() && !looks(&got));
            assert_eq!((questions(&r), planned(&r)), (1, 1), "{loaded:?}");
        }
        let (mut r, _) = play(READY, &[picks(0), picks(0)], Some(stop()));
        r.go(TIMER, at(0), list(1_000));
        assert!(looks(&r.go(TIMER, at(1), list(1_100))));
        let there = doc(timer(false, 1_300), 2, true);
        assert_eq!(did(&r.go(TIMER, at(2), there)), [Action::Press]);
        assert_eq!(planned(&r), 0);
    }
}

/// Safari's Stop stays for a moment after the end.
#[test]
fn a_page_that_has_come_is_not_waited_for_whatever_the_buttons_are() {
    for (before, after) in [(true, false), (false, true), (true, true)] {
        let (mut r, _) = play(READY, &[picks(0), picks(0)], Some(stop()));
        r.go(TIMER, at(0), doc(safari(&LIST, before, 1_000), 1, true));
        let there = doc(timer(after, 1_200), 2, true);
        let got = did(&r.go(TIMER, at(1), there));
        assert_eq!(got, [Action::Press], "{before} {after}");
    }
    let next = |loads, ms, id| doc(safari(&["Next", "Menu"], loads, ms), id, true);
    let (mut r, _) = play(READY, &[picks(0), sure_done()], Some(stop()));
    let ask = "go to the next page";
    r.go(ask, at(0), next(true, 1_000, 1));
    assert!(!looks(&r.go(ask, at(1), next(false, 1_200, 2))));
    assert_eq!(questions(&r), 2);
}

#[test]
fn a_new_page_that_says_nothing_of_itself_is_there_when_it_stands_still() {
    let (mut r, _) = play(READY, &[picks(0), picks(0)], Some(stop()));
    r.go(TIMER, at(0), safari(&LIST, false, 1_000));
    assert!(looks(&r.go(TIMER, at(1), timer(true, 1_200))));
    let got = did(&r.go(TIMER, at(2), timer(true, 1_400)));
    assert_eq!((got, planned(&r)), (vec![Action::Press], 0));
}

/// A link may only open a part of the page that it is on.
#[test]
fn a_click_that_opens_no_page_is_not_waited_for() {
    let page = |text: &str, loaded, ms| doc(with_reload(web(text, ms), "Reload"), 1, loaded);
    let got = after_click(
        page("a", true, 1_000),
        sure_done(),
        &[page("b", true, 1_100)],
    );
    assert_eq!(got, ["done"]);
    let button = |text, loaded, ms| {
        let mut s = page(text, loaded, ms);
        s.nodes[2].role = "AXButton".to_string();
        s
    };
    for (before, then) in [(true, "look"), (false, "look")] {
        let next = button("b", false, 1_100);
        let got = after_click(button("a", before, 1_000), sure_done(), &[next]);
        assert_eq!(got, [then], "{before}");
    }
}

/// Some pages load for ten seconds and more.
#[test]
fn on_a_page_that_loads_for_long_only_what_the_request_names_there_is_pressed() {
    let part = |ms| doc(timer(true, ms), 2, false);
    let long = |answer: String| {
        let answers = [picks(0), answer.clone(), answer];
        let (mut r, _) = play(READY, &answers, Some(stop()));
        r.go(TIMER, at(0), doc(safari(&LIST, false, 1_000), 1, true));
        assert!(looks(&r.go(TIMER, at(1), part(1_100))));
        assert!(looks(&r.go(TIMER, at(2), part(3_000))));
        let got = did(&r.go(TIMER, at(3), part(3_200)));
        (got, planned(&r))
    };
    assert_eq!(long(picks(0)), (vec![Action::Press], 0));
    for answer in [picks(1), picks(2), picks(3), sure_done()] {
        assert_eq!(long(answer.clone()), (vec![], 1), "{answer}");
    }
}

#[test]
fn a_request_for_the_browser_itself_is_done_while_a_page_loads() {
    let page = |loads, ms| safari(&["Kitchen timer", "Menu"], loads, ms);
    let (mut r, _) = play(
        READY,
        &[picks(3), sure_done()],
        Some(vec![command("Stop", "cmd+.")]),
    );
    assert_eq!(
        did(&r.go("stop loading", at(0), page(true, 1_000))),
        key("cmd+.")
    );
    assert!(said_done(&r.go("stop loading", at(1), page(false, 1_100))));

    let menu = Some(vec![command("Reload Page", "cmd+r")]);
    let (mut r, _) = play(READY, &[picks(5), sure_done()], menu);
    let ask = "reload the page";
    assert_eq!(did(&r.go(ask, at(0), page(false, 1_000))), key("cmd+r"));
    assert!(looks(&r.go(ask, at(1), page(true, 1_100))));
    assert!(said_done(&r.go(ask, at(2), page(false, 1_300))));
    assert_eq!(planned(&r), 0);

    let menu = Some(vec![command("Reload Page", "cmd+r")]);
    let (mut r, _) = play(READY, &[picks(5), sure_done()], menu);
    r.go(ask, at(0), doc(page(false, 1_000), 1, true));
    assert!(looks(&r.go(ask, at(1), doc(page(true, 1_100), 1, true))));
    assert!(looks(&r.go(ask, at(2), doc(page(true, 1_300), 2, false))));
    let got = r.go(ask, at(3), doc(page(false, 1_500), 2, true));
    assert!(said_done(&got) && planned(&r) == 0);
}

/// On `timer(true, ..)`: a control the request does not name, the browser's own Stop, its command, and the end.
fn not_while_it_loads() -> [String; 4] {
    [picks(1), picks(2), picks(3), sure_done()]
}

#[test]
fn on_a_page_that_the_planner_opened_from_another_app_nothing_of_the_browser_is_pressed() {
    let mut finder = two("1");
    finder.app.bundle_id = "com.apple.finder".to_string();
    let new = |mut s: Snapshot| {
        s.app.pid = finder.app.pid + 1;
        s
    };
    let mut none = placed(&["Tabs", "Stop"], "");
    (none.app, none.taken_ms) = (timer(true, 0).app, 1_500);
    let url = "open_url https://example.com/timer";
    for answer in not_while_it_loads() {
        for page in [doc(timer(true, 1_500), 2, false), timer(true, 1_500)] {
            let answers = [unsure(), answer.clone()];
            let mut r = led_as(READY, &[url, "done"], &answers, stop(), None);
            r.go(TIMER, at(0), finder.clone());
            assert_eq!(planned(&r), 1);
            assert!(did(&r.go(TIMER, at(1), new(page))).is_empty(), "{answer}");
            assert_eq!((questions(&r), planned(&r)), (2, 2), "{answer}");
        }
    }
    for answer in [picks(1), picks(2), sure_done()] {
        let answers = [unsure(), answer.clone()];
        let mut r = led_as(READY, &[url, "done"], &answers, stop(), None);
        r.go(TIMER, at(0), finder.clone());
        let got = did(&r.go(TIMER, at(1), new(none.clone())));
        assert!(got.is_empty() && planned(&r) == 2, "{answer}");
    }
    let mut r = led_as(READY, &[url, "done"], &[unsure(), picks(0)], stop(), None);
    r.go(TIMER, at(0), finder.clone());
    let got = did(&r.go(TIMER, at(1), new(doc(timer(true, 1_500), 2, false))));
    assert_eq!((got, planned(&r)), (vec![Action::Press], 1));
}

/// Chrome shows Reload at all times, and for a moment no page.
#[test]
fn a_browser_without_the_page_that_the_planner_opened_is_not_at_the_end() {
    let mut finder = two("1");
    finder.app.bundle_id = "com.apple.finder".to_string();
    let bare = |text: &str| {
        let mut s = placed(&["Tabs", "Timer"], text);
        s.app.bundle_id = "com.google.Chrome".to_string();
        s.app.pid = finder.app.pid + 1;
        s
    };
    let url = "open_url https://example.com/timer";
    for answer in [picks(1), picks(2), sure_done()] {
        let answers = [unsure(), answer.clone(), answer.clone()];
        let says = [url, "scroll down", "done"];
        let mut r = led_as(READY, &says, &answers, stop(), None);
        r.go(TIMER, at(0), finder.clone());
        for (i, text) in [(1, "a"), (2, "b")] {
            assert!(did(&r.go(TIMER, at(i), bare(text)))
                .iter()
                .all(|a| *a != Action::Press));
            let turns = i as usize + 1;
            assert_eq!((questions(&r), planned(&r)), (turns, turns), "{answer}");
        }
    }
    let says = ["open Google Chrome", "done"];
    let mut r = led_as(READY, &says, &[unsure(), picks(1)], stop(), None);
    r.go(TIMER, at(0), finder.clone());
    let got = did(&r.go(TIMER, at(1), bare("a")));
    assert_eq!((got, planned(&r)), (vec![Action::Press], 1));
}

/// Chrome first shows the page that was there or an empty tab, and a command would be for that. Where nothing tells
/// the new page from the old one, as when it was open already, the model goes on after 0.7 s.
#[test]
fn the_first_page_after_an_address_was_opened_may_be_the_old_one() {
    let chrome = |mut s: Snapshot, more: i32, ms| {
        s.app.bundle_id = "com.google.Chrome".to_string();
        s.app.pid += more;
        s.taken_ms = ms;
        s
    };
    let list = |id, ms| doc(safari(&LIST, false, ms), id, true);
    let empty = |id, ms| {
        let mut s = placed(&["Tabs", "Search"], "");
        let mut page = s.nodes[1].clone();
        page.id = NodeId(s.nodes.len() as u32);
        page.role = "AXWebArea".to_string();
        s.nodes.push(page);
        s.taken_ms = ms;
        doc(s, id, true)
    };
    let mut finder = two("1");
    finder.app.bundle_id = "com.apple.finder".to_string();
    let mail = || {
        let mut s = list(9, 1_000);
        s.app.bundle_id = "com.apple.mail".to_string();
        s
    };
    let here = || chrome(list(1, 1_000), 1, 1_000);
    let ask = "open the timer in a new window";
    let pressed_then = key("cmd+n");
    // (why, in front before, what comes, which answer is the command, from when on that is pressed)
    for (why, before, page, i, from) in [
        ("the old page", finder.clone(), list(1, 0), 5, 1_800),
        ("an empty tab", finder.clone(), empty(2, 0), 2, u64::MAX),
        ("after Mail", mail(), list(1, 0), 5, 1_800),
        ("after Safari", list(9, 1_000), list(1, 0), 5, 1_800),
        ("the same page", here(), list(1, 0), 5, 1_800),
        ("another page", here(), list(2, 0), 5, 1_100),
    ] {
        let answers = [unsure(), picks(i), picks(i), picks(i)];
        let says = [
            "open_url https://example.com/timer",
            "scroll down",
            "scroll down",
            "done",
        ];
        let mut r = led_as(
            READY,
            &says,
            &answers,
            vec![command("New Window", "cmd+n")],
            None,
        );
        r.go(ask, at(0), before);
        assert_eq!(planned(&r), 1, "{why}");
        for (turn, ms) in [(1, 1_100), (2, 1_700), (3, 1_800)] {
            let mut now = chrome(page.clone(), 1, ms);
            now.nodes[1].value = Some(ms.to_string());
            let pressed = did(&r.go(ask, at(turn), now)) == pressed_then;
            assert_eq!(pressed, ms >= from, "{why} {ms}");
            if pressed {
                break;
            }
        }
    }
}

#[test]
fn the_page_of_an_address_is_looked_at_again_before_the_planner_is_asked() {
    let mut finder = two("1");
    finder.app.bundle_id = "com.apple.finder".to_string();
    let chrome = |mut s: Snapshot| {
        s.app.bundle_id = "com.google.Chrome".to_string();
        s.app.pid = finder.app.pid + 1;
        s
    };
    let list = |loaded, ms| chrome(doc(safari(&LIST, false, ms), 1, loaded));
    let ask = "open the timer in a new window";
    let start = |answers: &[String], what: &str, keys: &str| {
        let says = ["open_url https://example.com/timer", "done"];
        let menu = vec![command(what, keys)];
        let mut r = led_as(READY, &says, answers, menu, None);
        r.go(ask, at(0), finder.clone());
        r
    };
    let mut r = start(
        &[unsure(), picks(5), picks(5), picks(5)],
        "New Window",
        "cmd+n",
    );
    assert!(looks(&r.go(ask, at(1), list(true, 1_100))));
    let there = |ms| chrome(doc(timer(false, ms), 2, true));
    assert!(looks(&r.go(ask, at(2), there(1_600))));
    assert_eq!(did(&r.go(ask, at(3), there(1_800))), key("cmd+n"));
    assert_eq!(planned(&r), 1);
    let mut r = start(
        &[unsure(), sure_done(), picks(5), picks(5)],
        "Stop",
        "cmd+.",
    );
    assert!(looks(&r.go(ask, at(1), list(true, 1_100))));
    assert!(looks(&r.go(ask, at(2), list(true, 1_700))));
    assert!(did(&r.go(ask, at(3), list(true, 1_800))).is_empty());
    assert_eq!(planned(&r), 2);
    for (answer, loaded) in [(sure_done(), false), (unsure(), true)] {
        let mut r = start(&[unsure(), answer], "New Window", "cmd+n");
        r.go(ask, at(1), list(loaded, 1_100));
        assert_eq!(planned(&r), 2, "{loaded}");
    }
}

/// The old page says that it is loaded, and only the name of the browser's button has changed.
#[test]
fn in_safari_the_button_says_that_the_page_is_still_to_come() {
    let list = |loads, ms| {
        let mut s = doc(safari(&LIST, loads, ms), 1, true);
        s.nodes[2].role = "AXButton".to_string();
        s
    };
    for answer in [picks(2), picks(3), sure_done()] {
        let (mut r, _) = play(READY, &[picks(0), answer.clone()], Some(stop()));
        assert_eq!(
            did(&r.go(TIMER, at(0), list(false, 1_000))),
            [Action::Press]
        );
        assert!(looks(&r.go(TIMER, at(1), list(true, 1_100))), "{answer}");
        let answers = [unsure(), answer.clone()];
        let mut r = led_as(READY, &["click @1", "done"], &answers, stop(), None);
        r.go(TIMER, at(0), list(true, 1_000));
        let mut then = list(true, 9_000);
        then.nodes[1].value = Some("more".to_string());
        let got = r.go(TIMER, at(1), then);
        assert_eq!((did(&got), planned(&r)), (vec![], 2), "{answer}");
    }
}

/// In Chrome nothing may say that a page is to come: the clock on the old one goes on.
#[test]
fn the_browsers_own_stop_is_for_requests_about_the_page_alone() {
    let page = |clock: &str, ms| {
        let mut s = doc(safari(&LIST, false, ms), 1, true);
        s.app.bundle_id = "com.google.Chrome".to_string();
        s.nodes[1].value = Some(clock.to_string());
        s
    };
    let answers = [unsure(), picks(5)];
    let mut r = led_as(READY, &["click @1", "done"], &answers, stop(), None);
    r.go(TIMER, at(0), page("12:00:01", 1_000));
    let mut n = 1;
    while planned(&r) == 1 {
        let got = r.go(
            TIMER,
            at(n),
            page(&format!("12:00:{n}"), 2_000 + 300 * u64::from(n)),
        );
        assert!(did(&got) != key("cmd+.") && n < 9);
        n += 1;
    }
    let first = |ask: &str, name: &str, keys: &str| {
        let menu = Some(vec![command(name, keys)]);
        let (mut r, _) = play(READY, &[picks(5)], menu);
        did(&r.go(ask, at(0), page("a", 1_000)))
    };
    for ask in [
        "stop loading",
        "stop the page",
        "stop this page from loading",
    ] {
        assert_eq!(first(ask, "Stop", "cmd+."), key("cmd+."), "{ask}");
    }
    for (ask, name) in [
        ("stop the timer", "Stop"),
        ("stop the timer on the page", "Stop"),
        ("stop it", "Stop Loading"),
    ] {
        assert!(first(ask, name, "cmd+.").is_empty(), "{ask} {name}");
    }
    let share = first("stop sharing", "Stop Sharing", "cmd+shift+s");
    assert_eq!(share, key("cmd+shift+s"));
    let menu = Some(stop());
    let (mut r, _) = play(READY, &[picks(5)], menu);
    let mut app = page("a", 1_000);
    app.app.bundle_id = "com.example.timer".to_string();
    assert_eq!(did(&r.go("stop the timer", at(0), app)), key("cmd+."));
}

/// A look takes about 15 ms besides the pause before it. The six of them are enough for the two seconds.
#[test]
fn a_page_that_answers_after_one_and_a_half_seconds_is_still_waited_for() {
    let list = |loads, ms| doc(safari(&LIST, loads, ms), 1, true);
    let (mut r, _) = play(READY, &[picks(0), picks(0)], Some(stop()));
    r.go(TIMER, at(0), list(false, 1_000));
    let (mut ms, mut turn) = (1_000, 1);
    while ms < 2_600 {
        let began = std::time::Instant::now();
        assert!(looks(&r.go(TIMER, at(turn), list(true, ms))), "{turn} {ms}");
        ms += began.elapsed().as_millis() as u64 + 15;
        turn += 1;
    }
    let there = doc(timer(false, ms), 2, true);
    assert_eq!(did(&r.go(TIMER, at(turn), there)), [Action::Press]);
    assert_eq!(planned(&r), 0);
}

/// Safari after `open_url` with a page open, as measured: after 53 ms there is a new document that is
/// empty and says that it is loaded, and after 1,681 ms the page.
#[test]
fn the_empty_page_that_safari_shows_first_is_not_the_one_that_was_opened() {
    let empty = |ms| {
        let mut s = doc(timer(true, ms), 2, true);
        let page = s.nodes.iter().position(|n| n.role == "AXWebArea").unwrap();
        s.nodes[page].title = "Untitled".to_string();
        s.nodes[page].children.clear();
        s.nodes.retain(|n| !(2..4).contains(&n.id.0));
        for (i, n) in s.nodes.iter_mut().enumerate() {
            n.id = NodeId(i as u32);
        }
        s
    };
    let url = "open_url https://example.com/timer";
    let mut finder = two("1");
    finder.app.bundle_id = "com.apple.finder".to_string();
    let safari = doc(safari(&LIST, false, 1_000), 1, true);
    for before in [finder, safari] {
        for answer in [picks(0), picks(1), sure_done()] {
            let answers = [unsure(), answer.clone(), answer.clone(), answer.clone()];
            let mut r = led_as(READY, &[url, "scroll down", "done"], &answers, stop(), None);
            r.go(TIMER, at(0), before.clone());
            for (i, ms) in [(1, 1_053), (2, 1_900)] {
                let mut s = empty(ms);
                s.app.pid = before.app.pid + i32::from(before.app.bundle_id.contains("finder"));
                let got = r.go(TIMER, at(i), s);
                assert!(did(&got)
                    .iter()
                    .all(|a| *a != Action::Press && vec![a.clone()] != key("cmd+.")));
                assert!(!said_done(&got), "{answer} {ms}");
            }
        }
    }
}

#[test]
fn while_a_page_loads_nothing_of_the_browser_is_pressed_after_the_planner_acted_either() {
    let part = |ms| doc(timer(true, ms), 2, false);
    for answer in not_while_it_loads() {
        let answers = [picks(0), unsure(), answer.clone(), answer.clone()];
        let mut r = led_as(READY, &["scroll down", "done"], &answers, stop(), None);
        r.go(TIMER, at(0), doc(safari(&LIST, false, 1_000), 1, true));
        assert!(looks(&r.go(TIMER, at(1), part(1_100))));
        assert!(!looks(&r.go(TIMER, at(2), part(3_200))));
        assert_eq!((questions(&r), planned(&r)), (2, 1));
        let mut scrolled = part(4_000);
        scrolled.nodes[1].value = Some("further down".to_string());
        assert!(did(&r.go(TIMER, at(3), scrolled)).is_empty(), "{answer}");
        assert_eq!((questions(&r), planned(&r)), (3, 2), "{answer}");
    }
}

#[test]
fn the_old_page_that_is_there_at_last_is_not_the_one_that_was_opened() {
    let list = |text: &str, loaded, ms| {
        let mut s = safari(&LIST, true, ms);
        s.nodes[1].value = Some(text.to_string());
        doc(s, 1, loaded)
    };
    for answer in [picks(2), picks(3), sure_done()] {
        let (mut r, _) = play(READY, &[picks(0), answer.clone()], Some(stop()));
        let first = r.go(TIMER, at(0), list("a part", false, 1_000));
        assert_eq!(did(&first), [Action::Press]);
        let got = r.go(TIMER, at(1), list("all of it", true, 1_100));
        assert!(did(&got).is_empty() && !said_done(&got), "{answer}");
    }
}

#[test]
fn a_page_that_was_loaded_again_at_once_is_seen_to_be_another_one() {
    let page = |ms, id| doc(safari(&["Kitchen timer", "Menu"], false, ms), id, true);
    let ask = "reload the page";
    for (id, done) in [(2, true), (1, false)] {
        let menu = Some(vec![command("Reload Page", "cmd+r")]);
        let (mut r, _) = play(READY, &[picks(5), sure_done()], menu);
        assert_eq!(did(&r.go(ask, at(0), page(1_000, 1))), key("cmd+r"));
        assert_eq!(said_done(&r.go(ask, at(1), page(1_300, id))), done, "{id}");
    }
}

#[test]
fn only_a_request_for_it_stops_the_loading_or_loads_again() {
    let list = || doc(safari(&["Kitchen timer", "Menu"], true, 1_000), 1, false);
    let (halt, again) = (("Stop", "cmd+."), ("Reload Page", "cmd+r"));
    for (ask, (name, keys), i, want) in [
        ("stop loading", halt, 2, vec![Action::Press]),
        ("stop loading the page", halt, 3, key("cmd+.")),
        ("stop the page loading", halt, 3, key("cmd+.")),
        ("reload the page", again, 3, key("cmd+r")),
        ("stop the timer", halt, 2, vec![]),
        ("stop the timer", halt, 3, vec![]),
        ("reload the page and stop the timer", halt, 3, vec![]),
        ("open a new tab", ("New Tab", "cmd+t"), 3, vec![]),
    ] {
        let menu = Some(vec![command(name, keys)]);
        let (mut r, _) = play(READY, &[picks(i)], menu);
        assert_eq!(did(&r.go(ask, at(0), list())), want, "{ask} {i}");
        assert_eq!(questions(&r), 1, "{ask} {i}");
    }
}

fn empty(pid: i32) -> Snapshot {
    let mut s = two("1");
    s.nodes.clear();
    s.focus = None;
    s.app.pid = pid;
    s
}

const CROP_IT: &str = "crop the picture";

#[test]
fn an_app_that_just_came_to_the_front_and_shows_nothing_yet_is_looked_at_once_more() {
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    let up = two("1");
    assert!(looks(&r.go(CROP_IT, at(0), empty(up.app.pid))));
    assert_eq!((planned(&r), questions(&r)), (0, 0));
    assert_eq!(did(&r.go(CROP_IT, at(1), up)), [Action::Press]);
    assert_eq!(planned(&r), 0);
}

#[test]
fn an_empty_screen_is_looked_at_again_only_once_and_not_when_its_app_was_there_before() {
    let pid = two("1").app.pid;
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    assert!(looks(&r.go(CROP_IT, at(0), empty(pid))));
    assert!(!looks(&r.go(CROP_IT, at(1), empty(pid))));
    assert_eq!(planned(&r), 1, "the second time it is the planner's");
    assert!(!looks(&r.go(CROP_IT, at(0), empty(pid))));
    assert_eq!(planned(&r), 2);

    // An app that has quit: its window was read before.
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    assert_eq!(did(&r.go(CROP_IT, at(0), two("1"))), [Action::Press]);
    assert!(!looks(&r.go(CROP_IT, at(1), empty(pid))));

    let (mut r, _) = play(READY, &[picks(0), picks(0)], Some(Vec::new()));
    r.go(CROP_IT, at(0), two("1"));
    assert!(!looks(&r.go(CROP_IT, at(24), empty(pid + 1))));
}

fn picks_at(i: usize, p: f64) -> String {
    format!(r#""pick": {i}, "p": {p}"#)
}

fn whole(buttons: &[&str], text: &str) -> Snapshot {
    let mut s = screen(buttons, text);
    s.view_cut = false;
    s
}

fn one(role: &str, name: &str) -> Snapshot {
    let mut s = whole(&[name], "1");
    s.nodes[2].role = role.to_string();
    s
}

fn inside(mut s: Snapshot, role: &str, subrole: Option<&str>) -> Snapshot {
    let (id, mut around) = (NodeId(3), s.nodes[1].clone());
    (around.id, around.children) = (id, vec![NodeId(2)]);
    (around.role, around.title) = (role.to_string(), String::new());
    around.subrole = subrole.map(str::to_string);
    around.value = None;
    s.nodes[0].children = vec![NodeId(1), id];
    s.nodes[2].parent = Some(id);
    s.nodes.push(around);
    s
}

#[test]
fn done_return_and_what_the_request_names_need_the_models_own_limit() {
    let answers = [picks(0), r#""pick": "done", "p": 0.94"#.to_string()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    r.go(CROP_IT, at(0), two("1"));
    r.go(CROP_IT, at(1), two("2"));
    assert_eq!(planned(&r), 1);

    let ask = "press return in the address";
    for (p, goes) in [(0.94, false), (0.96, true)] {
        let mut s = screen(&["Address"], "1");
        s.nodes[2].role = "AXTextField".to_string();
        s.nodes[2].value = Some("harbour".to_string());
        s.focus = Some(NodeId(2));
        let (mut r, _) = play(READY, &[picks_at(1, p)], Some(Vec::new()));
        let got = did(&r.go(ask, at(0), s));
        assert_eq!(got, if goes { key("return") } else { vec![] }, "{p}");
    }

    let menu = || Some(vec![command("Crop", "cmd+k")]);
    for (p, goes) in [(0.96, true), (0.94, false)] {
        let (mut r, _) = play(READY, &[picks_at(0, p)], Some(Vec::new()));
        let got = did(&r.go(CROP_IT, at(0), whole(&["Crop"], "1")));
        assert_eq!(!got.is_empty(), goes, "{p}");
        let (mut r, _) = play(READY, &[picks_at(1, p)], menu());
        let got = did(&r.go(CROP_IT, at(0), whole(&["x"], "1")));
        assert_eq!(got, if goes { key("cmd+k") } else { vec![] }, "{p}");
    }
}

#[test]
fn the_log_has_the_limit_that_counted_for_the_step() {
    use crate::atlas::logfile;
    let _lock = crate::atlas::fakes::LOG_LOCK.lock();
    let dir = tempfile::tempdir().unwrap();
    logfile::install(dir.path());
    // The other tests write into the same log: certainties that only this one has.
    for (ask, p, want) in [
        (CROP_IT, 0.871, "sure=0.950 -> planner (unsure)"),
        (TWO, 0.872, "sure=0.950 -> planner (unsure)"),
        (TWO, 0.973, "sure=0.950 -> did"),
    ] {
        let (mut r, _) = play(READY, &[picks_at(0, p)], Some(Vec::new()));
        r.go(ask, at(0), whole(&["Crop", "Save"], "1"));
        let log = std::fs::read_to_string(dir.path().join(logfile::LOG_FILE)).unwrap();
        let its = |l: &&str| l.contains("[atlas-step]") && l.contains(&format!(" p {p:.3} "));
        let line = log.lines().find(its).unwrap();
        assert!(line.ends_with(want), "{line}");
    }
}

/// `all` are the probabilities of every line, then of "1" and "0".
fn picks_of(i: usize, all: &[f64]) -> String {
    format!(r#""pick": {i}, "p": {}, "all": {all:?}"#, all[i])
}

#[test]
fn a_control_and_a_command_of_one_name_are_one_answer() {
    let commands = |all: &[(&str, &str)]| Some(all.iter().map(|(n, k)| command(n, k)).collect());
    let crop = [("Crop\u{2026}", "cmd+k")];
    let press = Some(Action::Press);
    let cmd_k = key("cmd+k").pop();
    let ten = [0.01; 10];
    for (what, ask, buttons, menu, i, all, want) in [
        (
            "the button",
            CROP_IT,
            vec!["Crop"],
            &crop[..],
            0,
            vec![0.5, 0.46, 0.01, 0.03],
            &press,
        ),
        (
            "the command",
            CROP_IT,
            vec!["Crop"],
            &crop,
            1,
            vec![0.46, 0.5, 0.01, 0.03],
            &cmd_k,
        ),
        (
            "too little",
            CROP_IT,
            vec!["Crop"],
            &crop,
            0,
            vec![0.5, 0.44, 0.01, 0.05],
            &None,
        ),
        (
            "another name",
            CROP_IT,
            vec!["Crop"],
            &[("Crop all", "cmd+k")],
            0,
            vec![0.5, 0.45, 0.02, 0.03],
            &None,
        ),
        (
            "two buttons",
            CROP_IT,
            vec!["Crop", "Crop"],
            &[],
            0,
            vec![0.5, 0.45, 0.02, 0.03],
            &None,
        ),
        (
            "three of them",
            CROP_IT,
            vec!["Crop", "Crop"],
            &crop,
            0,
            vec![0.5, 0.2, 0.28, 0.01, 0.01],
            &None,
        ),
        (
            "a deed",
            "print the picture",
            vec!["Print"],
            &[("Print", "cmd+k")],
            0,
            vec![0.5, 0.48, 0.01, 0.01],
            &None,
        ),
        (
            "the keys save",
            CROP_IT,
            vec!["Crop"],
            &[("Crop", "cmd+s")],
            0,
            vec![0.5, 0.48, 0.01, 0.01],
            &None,
        ),
        (
            "not named",
            "make it small",
            vec!["Crop"],
            &crop,
            0,
            vec![0.5, 0.48, 0.01, 0.01],
            &None,
        ),
        (
            "a wrong count",
            CROP_IT,
            vec!["Crop"],
            &crop,
            0,
            ten.to_vec(),
            &None,
        ),
    ] {
        let (mut r, _) = play(READY, &[picks_of(i, &all)], commands(menu));
        let got = did(&r.go(ask, at(0), whole(&buttons, "1"))).pop();
        assert_eq!(got, *want, "{what}");
        assert_eq!(planned(&r), usize::from(want.is_none()), "{what}");
    }
}

#[test]
fn a_control_of_a_page_or_a_row_is_not_the_command_of_its_name() {
    let plain = || one("AXButton", "Crop");
    for (s, sums) in [
        (plain(), true),
        (inside(plain(), "AXGroup", None), true),
        (inside(plain(), "AXWebArea", None), false),
        (inside(plain(), "AXRow", None), false),
        (inside(plain(), "AXCell", None), false),
    ] {
        for (i, all) in [(0, [0.5, 0.48, 0.01, 0.01]), (1, [0.48, 0.5, 0.01, 0.01])] {
            let menu = Some(vec![command("Crop", "cmd+k")]);
            let (mut r, _) = play(READY, &[picks_of(i, &all)], menu);
            let got = did(&r.go(CROP_IT, at(0), s.clone()));
            assert_eq!(!got.is_empty(), sums, "{i} {:?}", s.nodes.last());
        }
    }
}

#[test]
fn the_sum_counts_only_on_a_screen_that_was_read() {
    let sum = |a: f64, b: f64| picks_of(0, &[a, b, 0.01, 0.01]);
    let menu = || Some(vec![command("Crop", "cmd+k")]);
    let mut s = whole(&["Crop"], "1");
    s.view_cut = true;
    let (mut r, _) = play(READY, &[sum(0.5, 0.48)], menu());
    assert!(did(&r.go(CROP_IT, at(0), s)).is_empty());

    let (mut r, _) = play(READY, &[sum(0.5, 0.48), sure_done()], menu());
    assert_eq!(
        did(&r.go(CROP_IT, at(0), whole(&["Crop"], "1"))),
        [Action::Press]
    );
    r.go(CROP_IT, at(1), whole(&["Crop"], "2"));
    assert_eq!(planned(&r), 0);
}

#[test]
fn what_cannot_be_taken_back_or_answers_a_dialog_does_not_add_up() {
    let made = |name: &str, dialog: bool, shortcut: &str| {
        let mut s = one("AXButton", name);
        if dialog {
            s = inside(s, "AXGroup", Some("AXDialog"));
        }
        let menu = Some(vec![command(name, shortcut)]);
        let (mut r, _) = play(READY, &[picks_of(0, &[0.5, 0.48, 0.01, 0.01])], menu);
        !did(&r.go(&format!("click {name}"), at(0), s)).is_empty()
    };
    for name in ["Garden", "Start Recording"] {
        assert!(made(name, false, "cmd+k"), "{name}");
        assert!(!made(name, true, "cmd+k"), "{name}");
        assert!(!made(name, false, "cmd+q"), "{name}");
    }
    for name in [
        "Update",
        "Restart",
        "Shut Down",
        "Check Out",
        "Leave",
        "Sign In",
        "Discard",
        "Get Garden",
        "Cancel Subscription",
    ] {
        assert!(!made(name, false, "cmd+k"), "{name}");
    }
}

#[test]
fn the_log_says_how_the_answers_of_the_model_were_shared_out() {
    use crate::atlas::logfile;
    let _lock = crate::atlas::fakes::LOG_LOCK.lock();
    let dir = tempfile::tempdir().unwrap();
    logfile::install(dir.path());
    let answers = [
        picks_of(0, &[0.514, 0.012, 0.446, 0.011, 0.017]),
        picks_of(1, &[0.012, 0.961, 0.001, 0.014, 0.012]),
        r#""pick": "planner", "p": 0.963"#.to_string(),
    ];
    let (mut r, _) = play(READY, &answers, Some(vec![command("Crop", "cmd+k")]));
    let ask = "crop the picture and rotate it and make it brighter";
    for (i, p, want) in [
        (
            0,
            "0.514",
            " lines 3 first second 0.446 zero 0.017 both 0.960 sure=0.950 -> did",
        ),
        (
            1,
            "0.961",
            " lines 3 later second 0.014 zero 0.012 sure=0.950 -> did",
        ),
        (
            2,
            "0.963",
            " lines 3 later sure=0.950 -> planner (not for me)",
        ),
    ] {
        r.go(ask, at(i), whole(&["Crop", "Rotate"], p));
        let log = std::fs::read_to_string(dir.path().join(logfile::LOG_FILE)).unwrap();
        let its = |l: &&str| l.contains("[atlas-step]") && l.contains(&format!(" p {p} "));
        let line = log.lines().find(its).unwrap();
        assert!(line.ends_with(want), "{line}");
        assert!(
            !line.contains("rop"),
            "no text of the user or the screen: {line}"
        );
    }
}
