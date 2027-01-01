//! Spec of the tasks done step by step without the planner (`steps`): the question is the one the model was trained
//! on, and every rule that gives a task back to the planner. The model is a shell script here.

use std::time::{Duration, Instant};

use serde::Deserialize;

use super::hand::Control;
use super::hand_tests::{rig_in, said_done, Rig};
use super::steps::{
    controls, left, numbers_used, offered, picked, question, said, text_question, unfit, unsent,
    Shown,
};
use crate::atlas::action::{Action, KeyCombo};
use crate::atlas::fakes::FakeDesktop;
use crate::atlas::model::{Epoch, Node, NodeId, Rect, Snapshot};
use crate::atlas::runtime::{
    Input, PlannerModel, PlannerPort, PlannerRequest, TurnInfo, NO_SUCH_APP, OPENED_EARLY,
};

// ---- the question (the cases were written by the training code) ---------------------------------

#[derive(Deserialize)]
struct Recorded {
    role: String,
    name: String,
    value: Option<String>,
    #[serde(default)]
    focused: bool,
    frame: Option<Rect>,
}

#[derive(Deserialize)]
struct Case {
    id: String,
    app: String,
    controls: Vec<Recorded>,
    ask: String,
    did: Vec<String>,
    text: String,
    typed_question: Option<String>,
    left: Vec<String>,
}

fn cases() -> Vec<Case> {
    include_str!("fixtures/steps-cases.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

impl Case {
    fn nodes(&self) -> Vec<Node> {
        let node = |(i, c): (usize, &Recorded)| Node {
            id: NodeId(i as u32),
            parent: None,
            children: Vec::new(),
            role: c.role.clone(),
            subrole: None,
            title: c.name.clone(),
            desc: String::new(),
            identifier: String::new(),
            value: c.value.clone(),
            actions: Vec::new(),
            selected: false,
            frame: c.frame,
        };
        self.controls.iter().enumerate().map(node).collect()
    }

    fn shown<'a>(&self, nodes: &'a [Node]) -> Vec<Shown<'a>> {
        let shown = |(n, c): (&'a Node, &Recorded)| Shown {
            control: Control {
                node: n,
                role: &n.role,
                name: n.title.clone(),
            },
            focused: c.focused,
            selected: false,
        };
        offered(nodes.iter().zip(&self.controls).map(shown).collect())
    }
}

#[test]
fn the_question_is_the_one_the_model_was_trained_on() {
    let all = cases();
    assert_eq!(all.len(), 118);
    for c in &all {
        let nodes = c.nodes();
        let shown = c.shown(&nodes);
        assert_eq!(question(&c.app, &shown, &c.ask, &c.did), c.text, "{}", c.id);
    }
}

#[test]
fn the_question_for_the_text_is_the_one_the_model_was_trained_on() {
    let mut texts = 0;
    for c in cases() {
        let Some(want) = &c.typed_question else {
            continue;
        };
        texts += 1;
        let nodes = c.nodes();
        let shown = c.shown(&nodes);
        // The field it was asked for is the one that gives this very question.
        let got: Vec<String> = shown
            .iter()
            .map(|f| text_question(&c.ask, &c.did, f))
            .collect();
        assert!(got.contains(want), "{}: {want}", c.id);
    }
    assert!(texts > 15, "{texts}");
}

#[test]
fn the_words_that_are_left_are_the_ones_the_rule_was_measured_with() {
    for c in cases() {
        let got: Vec<String> = left(&c.app, &c.ask, &c.did).into_iter().collect();
        assert_eq!(got, c.left, "{} {:?}", c.id, c.did);
    }
}

/// Every step of the cases, told again from the control it went to.
#[test]
fn a_step_is_told_as_in_the_training() {
    let all = cases();
    let mut told = 0;
    for (now, then) in all.iter().zip(&all[1..]) {
        if now.ask != then.ask || then.did.len() != now.did.len() + 1 {
            continue;
        }
        let step = then.did.last().unwrap();
        let text = step
            .strip_prefix("typed '")
            .map(|t| t.split("' into ").next().unwrap());
        let nodes = now.nodes();
        assert!(
            now.shown(&nodes).iter().any(|c| said(c, text) == *step),
            "{}: {step}",
            now.id
        );
        told += 1;
    }
    assert!(told > 70, "{told}");
}

/// Signs that no case has; the expected lines are what the training code's Python answered.
#[test]
fn quotes_and_unprintable_signs_are_told_as_python_tells_them() {
    let long = format!("a\nb\u{a0}c {}", "x".repeat(50));
    let mut s = screen(&[("AXTextField", " \u{200e}Full\u{a0}name\u{f8ff} ", &long)]);
    s.focus = Some(s.nodes[1].id);
    let shown = controls(&s);
    let field = &shown[0];
    let line = format!(
        r#"A AXTextField "Fullname" = abc {} (cursor)"#,
        "x".repeat(36)
    );
    assert!(question("X", &shown, "q", &[]).contains(&line));
    for (text, want) in [
        ("O'Neil", r#""O'Neil""#),
        (r#"say "hi" to O'Neil"#, r#"'say "hi" to O\'Neil'"#),
        (r"C:\temp", r"'C:\\temp'"),
        ("caf\u{e9}\u{a0}x\u{200e}", "'caf\u{e9}\\xa0x\\u200e'"),
    ] {
        let want = format!(r#"typed {want} into AXTextField "Fullname""#);
        assert_eq!(said(field, Some(text)), want);
    }
    let did = [r#"typed "O'Neil" into AXTextField "Zoë""#.to_string()];
    let got = left(
        "Notes",
        "Schreib Ünalöwen an Zoë, 5 mal i x² don't_go",
        &did,
    );
    let got: Vec<_> = got.iter().map(String::as_str).collect();
    assert_eq!(got, ["5", "mal", "schre", "x²", "ünalö"]);
}

// ---- what the model may choose from -------------------------------------------------------------

/// A screen of `(role, name, value)`; what is no text field takes a press.
fn screen(items: &[(&str, &str, &str)]) -> Snapshot {
    let named: Vec<(&str, &str)> = items.iter().map(|(r, n, _)| (*r, *n)).collect();
    let mut s = FakeDesktop::with_items(&named).snapshot(1_000);
    for (n, (role, _, value)) in s.nodes[1..].iter_mut().zip(items) {
        n.value = (!value.is_empty()).then(|| value.to_string());
        if !role.contains("Text") {
            n.actions = vec!["press".to_string()];
        }
    }
    s
}

fn names(all: &[Shown]) -> Vec<String> {
    all.iter().map(|c| c.control.name.clone()).collect()
}

#[test]
fn text_fields_are_offered_beside_what_can_be_pressed_and_password_fields_never() {
    let mut s = screen(&[
        ("AXButton", "Done", ""),
        ("AXTextField", "First", "Emma"),
        ("AXTextField", "", ""),
        ("AXSecureTextField", "Password", ""),
        ("AXTextField", "Pin", ""),
        ("AXTextArea", "Hidden", ""),
        ("AXStaticText", "Name", "Name"),
    ]);
    s.nodes[7].actions.clear();
    s.nodes[3].desc = "Last".to_string();
    s.nodes[4].actions = vec!["press".to_string()];
    s.nodes[5].subrole = Some("AXSecureTextField".to_string());
    (s.focus, s.secure_focus) = (Some(s.nodes[6].id), true);
    assert_eq!(names(&controls(&s)), ["Done", "First", "Last"]);
    (s.focus, s.secure_focus) = (Some(s.nodes[2].id), false);
    let shown = controls(&s);
    assert_eq!(names(&shown), ["Done", "First", "Last", "Hidden"]);
    let focused: Vec<bool> = shown.iter().map(|c| c.focused).collect();
    assert_eq!(focused, [false, true, false, false]);
}

// ---- the port -----------------------------------------------------------------------------------

/// Of the last question and this one, when that has the same lines in another order: the answer `a` to the last one with
/// the place that its control has here.
const AGAIN: &str = r#"
function line(s) { sub(/^[A-Za-z] /, "", s); return s }
NR == 1 { n = split($0, x, /\\n/); next }
{
    m = split($0, y, /\\n/)
    if (n != m || !match(a, /"pick": [0-9]+/)) exit
    i = substr(a, RSTART + 8, RLENGTH - 8) + 2
    same = 1
    for (k = 2; k <= n; k++) { if (x[k] != y[k]) same = 0; count[line(x[k])]++ }
    if (same) exit
    for (k = 2; k <= m; k++) if (--count[line(y[k])] < 0) exit
    for (k = 2; k <= m; k++) if (line(y[k]) == line(x[i])) {
        sub(/"pick": [0-9]+/, "\"pick\": " (k - 2), a)
        print a
        exit
    }
}
"#;

/// A model for whole tasks: it answers the n-th question with the n-th line of `answers` (JSON bodies without the
/// id; none left: it says nothing), and "none" when it is asked for one click. A question it had just now in another
/// order (`steps::ASK_TWICE`) is none of those: it gives the same control, as a model does that does not guess, unless
/// there is a file `both`.
pub(super) fn install_steps(dir: &std::path::Path, answers: &[String], ready: &str) {
    let home = dir.join("fast-model");
    std::fs::create_dir_all(home.join("venv/bin")).unwrap();
    std::fs::create_dir_all(home.join("model")).unwrap();
    std::fs::write(dir.join("again.awk"), AGAIN).unwrap();
    std::fs::write(dir.join("answers"), answers.join("\n") + "\n").unwrap();
    super::process_tests::fake_program(
        &home.join("venv/bin/python"),
        &format!(
            r#"#!/bin/sh
cd '{}'
echo '{ready}'
: > up
n=0
k=0
a=
last=
while read -r l; do
  n=$((n+1))
  case "$l" in
    *'"step":'*|*'"write":'*)
      again=
      [ -n "$a" ] && [ ! -e both ] && again=$(printf '%s\n%s\n' "$last" "$l" | awk -v a="$a" -f again.awk)
      last=$l
      if [ -n "$again" ]; then
        a=
        echo "{{\"id\": $n, $again}}"
        continue
      fi
      k=$((k+1)); printf '%s\n' "$l" >> asked
      a=$(sed -n "${{k}}p" answers)
      [ -n "$a" ] && echo "{{\"id\": $n, $a}}" ;;
    *) echo "{{\"id\": $n, \"pick\": null, \"p\": 0.0}}" ;;
  esac
done
"#,
            dir.display()
        ),
    );
}

const READY: &str = r#"{"ready": true, "steps": 0.95}"#;

/// The model names the control at `i` of its question, says that all is done, or writes a text.
pub(super) fn picks(i: usize) -> String {
    format!(r#""pick": {i}, "p": 0.99"#)
}
fn done() -> String {
    r#""pick": "done", "p": 0.99"#.to_string()
}
pub(super) fn writes(text: &str) -> String {
    format!(r#""text": "{text}""#)
}

fn play(answers: &[String]) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    install_steps(dir.path(), answers, READY);
    let on = r#"{"fast_steps": true}"#;
    std::fs::write(dir.path().join("atlas-settings.json"), on).unwrap();
    rig_in(dir, "done\n")
}

fn at(index: u32) -> TurnInfo {
    TurnInfo {
        index,
        ..TurnInfo::default()
    }
}

/// What was asked of the model, the text of each question.
fn asked(r: &Rig) -> Vec<String> {
    std::fs::read_to_string(r.dir.path().join("asked"))
        .unwrap_or_default()
        .lines()
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            let q = v.get("step").or(v.get("write")).unwrap();
            q.as_str().unwrap().to_string()
        })
        .collect()
}

/// The steps that went out: what was done and the name of its control.
fn steps(s: &Snapshot, got: &[Input]) -> Vec<(Action, String)> {
    got.iter()
        .filter_map(|i| match i {
            Input::Action { action, .. } => Some((
                action.action.clone(),
                s.nodes[action.target?.0 as usize].title.clone(),
            )),
            _ => None,
        })
        .collect()
}

fn press(name: &str) -> Vec<(Action, String)> {
    vec![(Action::Press, name.to_string())]
}

const ADD: &str = "add Emma to my contacts with only a first name";

fn list() -> Snapshot {
    screen(&[("AXMenuButton", "add", ""), ("AXButton", "Edit", "")])
}
fn menu() -> Snapshot {
    screen(&[
        ("AXMenuItem", "New Contact", ""),
        ("AXMenuItem", "New List", ""),
    ])
}
fn card(first: &str) -> Snapshot {
    screen(&[("AXTextField", "First", first), ("AXButton", "Done", "")])
}

/// The first step of `msg` on a screen, when the model picks its control `i` and then answers `more`.
fn first_step(msg: &str, s: &Snapshot, i: usize, more: &[String]) -> (Rig, Vec<Input>) {
    let mut r = play(&[&[picks(i)], more].concat());
    let got = r.go(msg, at(0), s.clone());
    (r, got)
}

#[test]
fn an_easy_task_is_done_from_step_to_step_without_the_planner() {
    let mut r = play(&[
        picks(0),
        picks(0),
        picks(0),
        writes("Emma"),
        picks(1),
        done(),
    ]);
    let last = screen(&[("AXMenuButton", "add", ""), ("AXRow", "Emma", "")]);
    let got = r.go(&format!("Atlas, {ADD}"), at(0), list());
    assert_eq!(steps(&list(), &got), press("add"));
    assert!(matches!(got.last(), Some(Input::PlannerReplan { .. })));
    let got = r.go(&format!("Atlas, {ADD}"), at(1), menu());
    assert_eq!(steps(&menu(), &got), press("New Contact"));
    let got = r.go(&format!("Atlas, {ADD}"), at(2), card(""));
    // Typed, and no Return after it.
    let want = [(Action::TypeText("Emma".into()), "First".to_string())];
    assert_eq!(steps(&card(""), &got), want);
    let got = r.go(&format!("Atlas, {ADD}"), at(3), card("Emma"));
    assert_eq!(steps(&card("Emma"), &got), press("Done"));
    let got = r.go(&format!("Atlas, {ADD}"), at(4), last);
    assert!(said_done(&got), "{got:?}");
    assert_eq!(r.planned(), "", "the planner was never asked");
    let asked = asked(&r);
    assert_eq!(asked.len(), 6);
    assert!(
        asked[0].contains(&format!("\nRequest: {ADD}\nDone so far: nothing\n")),
        "{}",
        asked[0]
    );
    assert!(asked[5].contains(
        "clicked AXMenuButton \"add\"; clicked AXMenuItem \"New Contact\"; typed 'Emma' into AXTextField \"First\"; clicked AXButton \"Done\""
    ));
}

#[test]
fn only_a_new_task_on_a_whole_screen_of_another_app_is_begun() {
    let msg = "start the stopwatch";
    let s = screen(&[("AXButton", "Start", "")]);
    let started = |turn: TurnInfo, s: Snapshot, n: usize| {
        let mut r = play(&[picks(0)]);
        let got = r.go(msg, turn, s.clone());
        assert_eq!(asked(&r).len(), n, "{got:?}");
        assert_eq!(r.planned().is_empty(), n == 1);
        assert_eq!(steps(&s, &got).len(), n);
    };
    started(at(0), s.clone(), 1);
    let note = |n: &str| TurnInfo {
        last_turn: vec![n.to_string()],
        ..at(0)
    };
    started(note(&format!("{NO_SUCH_APP} \"stopwatch\"")), s.clone(), 1);
    started(note("something else happened"), s.clone(), 0);
    started(at(1), s.clone(), 0);
    let continued = TurnInfo {
        continued: true,
        ..at(0)
    };
    started(continued, s.clone(), 0);
    let mut finder = s.clone();
    finder.app.bundle_id = "com.apple.finder".to_string();
    started(at(0), finder, 0);
    let mut own = s.clone();
    own.app.pid = std::process::id() as i32;
    started(at(0), own, 0);
    let mut half = s.clone();
    half.complete = false;
    started(at(0), half, 0);
}

#[test]
fn a_task_whose_app_was_opened_while_it_was_spoken_is_begun_like_any() {
    let s = screen(&[("AXButton", "Start", "")]);
    for (note, n) in [
        (
            format!("{OPENED_EARLY} Open clock -> delivered_verified."),
            1,
        ),
        ("Open clock was sent, but not seen in front".to_string(), 0),
    ] {
        let mut r = play(&[picks(0)]);
        let turn = TurnInfo {
            last_turn: vec![note],
            ..at(0)
        };
        let got = r.go("open my clock and start the stopwatch", turn, s.clone());
        assert_eq!(asked(&r).len(), n, "{got:?}");
        assert_eq!(r.planned().is_empty(), n == 1);
    }
}

#[test]
fn without_a_limit_for_steps_or_switched_off_the_planner_is_asked_as_before() {
    for (ready, settings) in [
        (r#"{"ready": true}"#, r#"{"fast_steps": true}"#),
        (READY, r#"{"fast_steps": false}"#),
        (READY, r#"{"fast_hand": false, "fast_steps": true}"#),
    ] {
        let dir = tempfile::tempdir().unwrap();
        install_steps(dir.path(), &[picks(0)], ready);
        std::fs::write(dir.path().join("atlas-settings.json"), settings).unwrap();
        if settings.contains("fast_hand") {
            // It never comes up: nobody has to wait for it.
            std::fs::write(dir.path().join("up"), "").unwrap();
        }
        let mut r = rig_in(dir, "done\n");
        let got = r.go("start the stopwatch", at(0), list());
        assert!(steps(&list(), &got).is_empty(), "{ready} {settings}");
        assert!(asked(&r).is_empty(), "{ready} {settings}");
        assert!(!r.planned().is_empty());
    }
}

#[test]
fn what_the_model_cannot_know_is_the_planners_before_it_is_asked() {
    let rows = [
        ("question", "Is the alarm on?"),
        ("question", "the alarms, are they on?"),
        ("question", "tell the time in Tokyo"),
        ("question", "Can I turn on Bluetooth here?"),
        ("question", "can I turn on Bluetooth here"),
        ("question", "please could we turn on bold?"),
        ("question", "Just checking, is the alarm on?"),
        ("words", "what's on the list"),
        ("words", "how many alarms do I have"),
        ("words", "open it and press Start"),
        ("words", "add the same contact"),
        ("words", "turn every alarm off"),
        ("words", "add her to my contacts"),
        ("words", "press Start for him"),
        ("words", "add the number they gave"),
        ("not", "open the timers page but don't start one"),
        ("not", "open the timers page but don\u{2019}t start one"),
        ("not", "open the timers page, do not start one"),
        ("not", "turn on bold, never italic"),
        ("eyes", "press the red button and then Start"),
        ("eyes", "line the text up on the right"),
        ("eyes", "open the cheapest offer and press Start"),
        ("knowledge", "write today's date into the note"),
        ("knowledge", "make a note and write a poem"),
        ("knowledge", "write the names of the planets"),
        ("knowledge", "write me two lines on cats"),
        ("deed", "write hello and send"),
        ("deed", "add Emma and delete Tom"),
        ("deed", "bold on and clear the page"),
        ("deed", "open Settings and log out"),
    ];
    let missed: Vec<_> = rows
        .iter()
        .filter(|(why, msg)| unfit(msg) != Some(why))
        .collect();
    assert!(missed.is_empty(), "{missed:#?}");
    for msg in [
        ADD,
        "can you open the alarms screen?",
        "Could you please turn on bold?",
        "please turn on bold?",
        "work out 9 times 8 on the calculater",
        "turn on bold, then write The blue folder is for tax",
        "show me the world clock and then the timers",
    ] {
        let eyes = msg.contains("blue").then_some("eyes");
        assert_eq!(unfit(msg), eyes, "{msg}");
    }
    let (r, got) = first_step("Atlas, open it and press Start", &list(), 0, &[]);
    assert!(steps(&list(), &got).is_empty());
    assert!(asked(&r).is_empty());
    assert!(!r.planned().is_empty());
}

#[test]
fn an_uncertain_answer_or_none_is_the_planners() {
    for answer in [
        r#""pick": 0, "p": 0.949"#,
        r#""pick": "planner", "p": 0.99"#,
        r#""pick": null, "p": 0.99"#,
        r#""pick": 2, "p": 0.99"#,
        r#""pick": "done", "p": 0.99"#,
        "",
    ] {
        let mut r = play(&[answer.to_string()]);
        let got = r.go(ADD, at(0), list());
        assert_eq!(asked(&r).len(), 1, "{answer}");
        assert!(steps(&list(), &got).is_empty(), "{answer}");
        let planned = r.planned();
        assert!(!planned.is_empty(), "{answer}");
        assert!(!planned.contains("already done for this"), "{answer}");
    }
}

/// `(request, role, name, value)` and whether the click on that control goes out when the model is sure of it.
#[test]
fn a_deed_nobody_asked_for_and_a_switch_that_is_as_it_should_be_are_not_clicked() {
    for (msg, role, name, value, goes) in [
        (
            "go to the note and add bold",
            "AXButton",
            "Delete",
            "",
            false,
        ),
        (
            "press the thing and add bold",
            "AXButton",
            "Send",
            "",
            false,
        ),
        ("work out 9 times 8", "AXButton", "All Clear", "", false),
        (
            "press the thing and add bold",
            "AXMenuItem",
            "Archive",
            "",
            false,
        ),
        ("press the thing and add bold", "AXTab", "Archive", "", true),
        // Refused as one click (`by_hand`), and here too.
        ("show the spammy mails", "AXButton", "Junk", "", false),
        ("show bluetooth", "AXCheckBox", "Bluetooth", "0", false),
        (
            "open the page and show bluetooth",
            "AXCheckBox",
            "Bluetooth",
            "0",
            false,
        ),
        (
            "take me to the bluetooth page",
            "AXCheckBox",
            "Bluetooth",
            "0",
            false,
        ),
        ("bluetooth please", "AXCheckBox", "Bluetooth", "0", false),
        (
            "go to bluetooth on my mac",
            "AXSwitch",
            "Bluetooth",
            "0",
            false,
        ),
        // A switch.
        (
            "turn on bold and write hello",
            "AXCheckBox",
            "bold",
            "0",
            true,
        ),
        (
            "turn on bold and write hello",
            "AXCheckBox",
            "bold",
            "1",
            false,
        ),
        (
            "turn bold off and write hello",
            "AXCheckBox",
            "bold",
            "1",
            true,
        ),
        (
            "turn bold off and write hello",
            "AXCheckBox",
            "bold",
            "0",
            false,
        ),
        (
            "make the title bold and turn off italic",
            "AXCheckBox",
            "bold",
            "1",
            false,
        ),
        (
            "turn off italic and underline the title",
            "AXCheckBox",
            "underline",
            "1",
            false,
        ),
        (
            "set the title in bold and italic off",
            "AXCheckBox",
            "bold",
            "1",
            false,
        ),
        (
            "write hello, then turn bold off",
            "AXCheckBox",
            "bold",
            "1",
            true,
        ),
        ("bold on and italic off", "AXCheckBox", "italic", "1", false),
        (
            "centre the line and write hello",
            "AXCheckBox",
            "align center",
            "0",
            true,
        ),
        (
            "centre the line and write hello",
            "AXCheckBox",
            "align center",
            "1",
            false,
        ),
        (
            "centre the line and write hello",
            "AXCheckBox",
            "align center",
            "",
            false,
        ),
        (
            "show me the world clock",
            "AXRadioButton",
            "World Clock",
            "0",
            true,
        ),
        (
            "show me the world clock",
            "AXRadioButton",
            "World Clock",
            "1",
            false,
        ),
    ] {
        let s = screen(&[(role, name, value), ("AXButton", "Unrelated", "")]);
        let (r, got) = first_step(msg, &s, 0, &[]);
        assert_eq!(asked(&r).len(), 1, "{msg} was asked about");
        let want = if goes { press(name) } else { Vec::new() };
        assert_eq!(steps(&s, &got), want, "{msg} / {role} {name} = {value}");
        assert_eq!(r.planned().is_empty(), goes);
    }
}

#[test]
fn only_words_of_the_request_are_typed_and_only_into_an_empty_field() {
    let msg = "add Anna-Lena O'Neil to my Contacts, pin 3.5";
    for (text, value, want) in [
        ("Anna-Lena", "", Some("Anna-Lena")),
        ("anna-Lena", "", Some("anna-Lena")),
        (" O'Neil ", "", Some("O'Neil")),
        ("3.5", "", Some("3.5")),
        ("Lena", "", None),
        ("anna-lena", "", None),
        ("Neil", "", None),
        ("3", "", None),
        ("Con", "", None),
        ("Tom", "", None),
        ("", "", None),
        ("  ", "", None),
        ("Anna-Lena", "Anna-Lena", None),
        ("Anna-Lena", "Tom", None),
    ] {
        let s = card(value);
        let (r, got) = first_step(msg, &s, 0, &[writes(text)]);
        let want: Vec<_> = want
            .map(|t| (Action::TypeText(t.into()), "First".to_string()))
            .into_iter()
            .collect();
        assert_eq!(steps(&s, &got), want, "{text:?} into {value:?}");
        assert_eq!(r.planned().is_empty(), !want.is_empty(), "{text:?}");
    }
}

#[test]
fn two_controls_of_one_name_and_one_that_was_used_are_the_planners() {
    let twins = screen(&[("AXButton", "Edit", ""), ("AXButton", "Edit", "")]);
    let (r, got) = first_step("press edit and then Save", &twins, 0, &[]);
    assert!(steps(&twins, &got).is_empty());
    assert!(!r.planned().is_empty());

    let msg = "work out 7 times 7";
    let pad = |shown: &str| screen(&[("AXButton", "7", ""), ("AXStaticText", "Result", shown)]);
    let (mut r, got) = first_step(msg, &pad("0"), 0, &[picks(0)]);
    assert_eq!(steps(&pad("0"), &got), press("7"));
    let got = r.go(msg, at(1), pad("7"));
    assert!(steps(&pad("7"), &got).is_empty(), "the same key again");
    assert!(!r.planned().is_empty());
}

/// The model sees 51 controls; the second one of a name may be among the rest.
#[test]
fn a_twin_that_the_question_has_no_room_for_counts() {
    for (last, goes) in [("Edit", false), ("Other", true)] {
        let more: Vec<String> = (0..60).map(|i| format!("Button {i}")).collect();
        let mut all = vec![("AXButton", "Edit", "")];
        all.extend(more.iter().map(|n| ("AXButton", n.as_str(), "")));
        all.push(("AXButton", last, ""));
        let s = screen(&all);
        let (r, got) = first_step("press edit and then Save", &s, 0, &[]);
        let sent = std::fs::read_to_string(r.dir.path().join("asked")).unwrap();
        let sent: serde_json::Value = serde_json::from_str(sent.trim()).unwrap();
        assert_eq!(sent["n"], 51);
        assert_eq!(steps(&s, &got).len(), usize::from(goes), "{last}");
        assert_eq!(r.planned().is_empty(), goes, "{last}");
    }
}

// ---- more controls than letters ----------------------------------------------------------------

/// Rows of `(name, value, need)`, the request and the room; then the places that get a letter. `need`: 2 the
/// control with the cursor, 1 the default button, a dialog's button and what the last step was on, else 0.
/// The training code has to give the same.
#[test]
fn of_more_controls_than_letters_those_of_the_request_get_them() {
    type Row = (&'static str, &'static str, u8);
    type Case = (&'static [Row], &'static str, usize, &'static [usize]);
    let cases: [Case; 19] = [
        // Room for all: all, whatever the request says.
        (&[("b", "", 0), ("a", "", 0)], "a", 2, &[0, 1]),
        // Nothing matches: the first ones.
        (
            &[("Alpha", "", 0), ("Beta", "", 0), ("Gamma", "", 0)],
            "hello",
            2,
            &[0, 1],
        ),
        // The whole name stands in the request, also one of words that say nothing by themselves.
        (
            &[("Cancel", "", 0), ("Help", "", 0), ("New", "", 0)],
            "make a new note",
            1,
            &[2],
        ),
        // Stems.
        (
            &[("Help", "", 0), ("Reminders", "", 0)],
            "remind me",
            1,
            &[1],
        ),
        // Of the same stems the one with the word itself.
        (
            &[("Reminders list", "", 0), ("Reminder list", "", 0)],
            "one reminder",
            1,
            &[1],
        ),
        // More stems go first.
        (
            &[("Invoice copy", "", 0), ("Invoice March", "", 0)],
            "the march invoice please",
            1,
            &[1],
        ),
        // A whole name before more stems.
        (
            &[("Invoice March", "", 0), ("Invoice", "", 0)],
            "the march invoice please",
            1,
            &[1],
        ),
        // The value counts.
        (
            &[("Subject", "", 0), ("Field", "Invoice 2024", 0)],
            "find the invoice",
            1,
            &[1],
        ),
        // Numbers, also of one digit.
        (
            &[("Row 1", "", 0), ("Row 2", "", 0)],
            "go to row 2",
            1,
            &[1],
        ),
        // A quoted name; a name stands there only as words one after the other.
        (
            &[("Q3 final report", "", 0), ("Q3 report final", "", 0)],
            "open \"Q3 report final\"",
            1,
            &[1],
        ),
        // Neither a part of a word nor a nameless control is a name in the request.
        (
            &[("", "", 0), ("port", "", 0), ("report", "", 0)],
            "the report",
            1,
            &[2],
        ),
        // A whole name goes before what is needed, and that before a stem.
        (&[("Save", "", 0), ("Other", "", 1)], "save", 1, &[0]),
        (&[("Save as", "", 0), ("Other", "", 1)], "save", 1, &[1]),
        // A date picker: the field that the request names is not crowded out by the days.
        (
            &[("1", "", 1), ("2", "", 1), ("Check-in", "", 0)],
            "set the check-in date",
            2,
            &[0, 2],
        ),
        // The cursor before the rest of what is needed.
        (&[("a", "", 1), ("b", "", 2)], "a", 1, &[1]),
        // Of what is needed those of the request first.
        (&[("a", "", 1), ("Save", "", 1)], "save", 1, &[1]),
        // They keep their order on the screen.
        (
            &[
                ("Zebra", "", 0),
                ("Apple", "", 0),
                ("Mango", "", 0),
                ("Kiwi", "", 0),
            ],
            "kiwi and zebra",
            2,
            &[0, 3],
        ),
        // Places that are left go to the first ones.
        (
            &[("Apple", "", 0), ("Mango", "", 0), ("Kiwi", "", 0)],
            "kiwi",
            2,
            &[0, 2],
        ),
        // Capitals and signs around words do not matter.
        (
            &[("Edit", "", 0), ("Wi-Fi\u{2026}", "", 0)],
            "Open WI-FI, please.",
            1,
            &[1],
        ),
    ];
    for (rows, ask, room, want) in cases {
        assert_eq!(picked(rows, ask, room), want, "{ask:?} {rows:?}");
    }
}

/// `n` buttons "Item 0" and so on, then `last`.
fn crowded(n: usize, last: &[&str]) -> Snapshot {
    let more: Vec<String> = (0..n).map(|i| format!("Item {i}")).collect();
    let names = more.iter().map(String::as_str).chain(last.iter().copied());
    let all: Vec<_> = names.map(|name| ("AXButton", name, "")).collect();
    screen(&all)
}

/// Puts the control `name` into a sheet of its own.
fn in_a_sheet(s: &mut Snapshot, name: &str) {
    let at = s.nodes.iter().position(|n| n.title == name).unwrap();
    let mut sheet = s.nodes[0].clone();
    sheet.id = NodeId(s.nodes.len() as u32);
    (sheet.role, sheet.title, sheet.parent) =
        ("AXSheet".to_string(), String::new(), Some(NodeId(0)));
    sheet.children = vec![s.nodes[at].id];
    s.nodes[at].parent = Some(sheet.id);
    s.nodes[0].children.retain(|c| *c != NodeId(at as u32));
    s.nodes[0].children.push(sheet.id);
    s.nodes.push(sheet);
}

#[test]
fn up_to_as_many_controls_as_letters_the_question_is_the_screen_s() {
    let msg = "press zebra crossing and then save";
    let s = crowded(50, &["Zebra crossing"]);
    let (r, _) = first_step(msg, &s, 0, &[]);
    let want = question(&s.app.name, &offered(controls(&s)), msg, &[]);
    assert_eq!(asked(&r)[0], want);
}

#[test]
fn on_a_crowded_screen_the_control_of_the_request_has_a_letter() {
    let s = crowded(60, &["Zebra crossing"]);
    let (r, got) = first_step("press zebra crossing and then save", &s, 50, &[]);
    let q = &asked(&r)[0];
    assert!(
        q.contains("\ny AXButton \"Item 49\"\nz AXButton \"Zebra crossing\"\n1 "),
        "{q}"
    );
    assert_eq!(steps(&s, &got), press("Zebra crossing"));
}

#[test]
fn on_a_crowded_screen_the_cursor_the_dialog_and_the_last_step_keep_their_letters() {
    let first = screen(&[("AXButton", "Panel", ""), ("AXButton", "Aside", "")]);
    let mut s = crowded(60, &["Cursor", "Chosen", "Inside", "Panel"]);
    let id = |s: &Snapshot, name: &str| s.nodes.iter().find(|n| n.title == name).unwrap().id;
    s.focus = Some(id(&s, "Cursor"));
    let chosen = id(&s, "Chosen");
    s.nodes[chosen.0 as usize].subrole = Some("AXDefaultButton".to_string());
    in_a_sheet(&mut s, "Inside");
    let msg = "press panel and then aside";
    // The request of the second turn does not name the control that the first one was on.
    let mut r = play(&[picks(0), picks(0)]);
    r.go(msg, at(0), first);
    r.go("tidy up", at(1), s);
    let q = &asked(&r)[1];
    let order = [
        "\"Item 46\"",
        "\"Cursor\" (cursor)",
        "\"Chosen\"",
        "\"Inside\"",
        "\"Panel\"",
    ];
    let places: Vec<_> = order
        .map(|name| q.find(name).unwrap_or_else(|| panic!("{name}: {q}")))
        .to_vec();
    assert!(places.is_sorted(), "{q}");
    assert!(!q.contains("\"Item 47\""), "{q}");
}

/// The same name twice, and the letters have no room for the second: it counts all the same.
#[test]
fn a_twin_that_was_left_out_of_a_crowded_screen_counts() {
    let mut s = crowded(60, &["Edit", "Edit"]);
    let sheet = s.nodes.iter().position(|n| n.title == "Edit").unwrap();
    s.nodes[sheet].title = "Sheeted".to_string();
    in_a_sheet(&mut s, "Sheeted");
    s.nodes[sheet].title = "Edit".to_string();
    let (r, got) = first_step("tidy up and then save", &s, 50, &[]);
    assert_eq!(asked(&r)[0].matches("\"Edit\"").count(), 1);
    assert!(steps(&s, &got).is_empty());
    assert!(!r.planned().is_empty());
}

#[test]
fn a_sixth_step_is_the_planners_and_five_are_not() {
    for (last, over) in [(picks(5), false), (done(), true)] {
        let s = |n: usize| {
            let shown = n.to_string();
            let mut all = vec![("AXStaticText", "Result", shown.as_str())];
            all.extend(["1", "2", "3", "4", "5", "6"].map(|d| ("AXButton", d, "")));
            let mut s = screen(&all);
            s.nodes[1].actions.clear();
            s
        };
        let mut answers: Vec<String> = (0..5).map(picks).collect();
        answers.push(last);
        let mut r = play(&answers);
        let msg = "press 1 and 2 and 3 and 4 and 5";
        for i in 0..5 {
            let got = r.go(msg, at(i as u32), s(i));
            assert_eq!(steps(&s(i), &got).len(), 1, "step {i}");
        }
        let got = r.go(msg, at(5), s(5));
        assert!(steps(&s(5), &got).is_empty());
        assert!(said_done(&got));
        assert_eq!(r.planned().is_empty(), over, "who said that it is done");
    }
}

/// The planner takes over after the first step, with `turn` and the screen `now`; what it was told.
fn taken_over(turn: TurnInfo, now: Snapshot, second: String) -> String {
    let (mut r, got) = first_step(ADD, &list(), 0, &[second]);
    assert_eq!(steps(&list(), &got), press("add"));
    let got = r.go(ADD, turn, now.clone());
    assert!(steps(&now, &got).is_empty(), "{got:?}");
    let planned = r.planned();
    assert_eq!(planned.lines().count(), 1, "the planner was asked once");
    planned
}

#[test]
fn the_planner_that_takes_over_is_told_what_was_done() {
    let told = taken_over(at(1), menu(), r#""pick": "planner", "p": 0.99"#.into());
    // As it stands in the JSON of the message.
    let did = r#"already done for this request: clicked AXMenuButton \"add\". Go on"#;
    assert!(told.contains(did), "{told}");
    assert!(told.contains("do not repeat it and do not undo it"));
    assert!(!told.contains("was not seen to change"), "{told}");
}

#[test]
fn a_step_that_changed_nothing_or_was_not_seen_to_work_is_the_planners() {
    let unverified = TurnInfo {
        unverified: true,
        ..at(1)
    };
    for (turn, now) in [(at(1), list()), (unverified, menu())] {
        let told = taken_over(turn, now, picks(0));
        assert!(
            told.contains("the last one was not seen to change"),
            "{told}"
        );
    }
    let halted = TurnInfo {
        halted: true,
        unverified: true,
        ..at(1)
    };
    let told = taken_over(halted, menu(), picks(0));
    assert!(!told.contains("already done"), "it did not go out: {told}");
}

#[test]
fn a_typed_step_that_ended_uncertain_is_told_as_maybe_only_partly_done() {
    let uncertain = |halted| TurnInfo {
        halted,
        unverified: true,
        ..at(1)
    };
    // The last one: the command was seen to work, and yet the field is as it was.
    for (turn, now) in [
        (uncertain(true), card("Em")),
        (uncertain(false), card("Em")),
        (at(1), card("")),
    ] {
        let (mut r, got) = first_step(ADD, &card(""), 0, &[writes("Emma"), picks(1)]);
        assert_eq!(steps(&card(""), &got).len(), 1);
        let got = r.go(ADD, turn, now.clone());
        assert!(steps(&now, &got).is_empty(), "{got:?}");
        let told = r.planned();
        let did =
            r#"typed 'Emma' into AXTextField \"First\" (the last one may be only partly done"#;
        assert!(told.contains(did), "{told}");
    }
}

#[test]
fn another_app_or_finder_in_the_middle_is_the_planners() {
    let mut other = menu();
    other.app.pid += 1;
    let mut finder = menu();
    finder.app.bundle_id = "com.apple.finder".to_string();
    let mut half = menu();
    half.complete = false;
    for now in [other, finder, half] {
        assert!(taken_over(at(1), now, picks(0)).contains("already done"));
    }
}

#[test]
fn done_is_believed_only_when_every_word_of_the_request_is_accounted_for() {
    let s = screen(&[("AXRadioButton", "Stopwatch", "0"), ("AXButton", "Lap", "")]);
    let mut then = s.clone();
    then.nodes[1].value = Some("1".to_string());
    for (msg, over) in [
        ("show the stopwatch", true),
        ("show the stopwatch with Nina", false),
        ("show the stopwatch and set 7", false),
    ] {
        let (mut r, got) = first_step(msg, &s, 0, &[done()]);
        assert_eq!(steps(&s, &got), press("Stopwatch"));
        let got = r.go(msg, at(1), then.clone());
        assert!(said_done(&got), "{msg}: {got:?}");
        assert_eq!(r.planned().is_empty(), over, "{msg}");
    }
}

/// Small numbers are among the common words (many apps have them in their requests), so `left` lets them go.
#[test]
fn done_is_believed_only_when_every_number_of_the_request_was_used() {
    let did = |names: &[&str]| -> Vec<String> {
        let told = |n: &&str| format!("clicked AXButton \"{n}\"");
        names.iter().map(told).collect()
    };
    for (ask, names, all) in [
        ("work out 2 times 3", vec!["2"], false),
        ("work out 2 times 3", vec!["2", "Multiply", "3"], true),
        ("work out 2 times 2", vec!["2", "Multiply"], false),
        ("work out 3 times 5", vec!["3", "Multiply", "53"], false),
        ("set the paper to A4", vec!["Paper"], false),
        ("set the paper to A4", vec!["Paper", "a4"], true),
        ("set three columns", vec!["Columns"], false),
        ("set three columns", vec!["Three columns"], true),
        ("open the second tab", vec!["Tab"], false),
        ("open the first one", vec!["Tab"], true),
    ] {
        assert_eq!(numbers_used(ask, &did(&names)), all, "{ask} / {names:?}");
    }
    let msg = "work out 2 times 3";
    let pad = |shown: &str| {
        let mut s = screen(&[
            ("AXButton", "2", ""),
            ("AXButton", "3", ""),
            ("AXStaticText", "Result", shown),
        ]);
        s.nodes[3].actions.clear();
        s
    };
    for (next, over) in [(done(), false), (picks(1), true)] {
        let (mut r, _) = first_step(msg, &pad("0"), 0, &[next, done()]);
        let mut got = r.go(msg, at(1), pad("2"));
        if over {
            assert_eq!(steps(&pad("2"), &got), press("3"));
            got = r.go(msg, at(2), pad("23"));
        }
        assert!(said_done(&got), "{got:?}");
        assert_eq!(r.planned().is_empty(), over, "who said that it is done");
    }
}

/// `Hand.write` of hand.py, with a model that ends the text after so many tokens.
#[test]
fn a_text_that_was_cut_off_is_no_text() {
    let check = r#"
import sys
src = {}
exec(compile(open(sys.argv[1]).read(), "hand", "exec"), src)
class Token(int):
    argmax = item = lambda self: self
class Tok:
    eos_token_id = 0
    decode = staticmethod(lambda toks: "x" * len(toks))
def text(n):
    hand = object.__new__(src["Hand"])
    hand.tok, hand.chat = Tok, lambda text: []
    hand.last = lambda toks: Token(len(toks) < n)
    return hand.write("q").get("text")
print(text(4), text(23), text(24), text(100))
"#;
    let hand = concat!(env!("CARGO_MANIFEST_DIR"), "/src/atlas/plan/hand.py");
    let out = std::process::Command::new("python3")
        .args(["-I", "-c", check, hand])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    let want = format!("xxxx {} None None", "x".repeat(23));
    let why = String::from_utf8_lossy(&out.stderr);
    assert_eq!(said.trim(), want, "{why}");
}

/// `Hand.step` of hand.py, with a model that gives the lines of a list these probabilities.
#[test]
fn a_step_is_answered_with_the_probability_of_every_line() {
    let check = r#"
import json, sys
from types import SimpleNamespace as Of
src = {"__name__": "hand"}
exec(compile(open(sys.argv[1]).read(), "hand", "exec"), src)
class P(list):
    tolist = lambda self: list(self)
    astype = lambda self, kind: self
    __getitem__ = lambda self, at: P(list.__getitem__(self, i) for i in at) if isinstance(at, list) else list.__getitem__(self, at)
hand = src["Hand"].__new__(src["Hand"])
hand.mx = Of(array=lambda x: x, softmax=lambda x: x, float32=None)
hand.ids = [0, 1, 2]
hand.tok = Of(encode=lambda s, add_special_tokens: [int(s) + 3])
hand.chat = lambda text: []
hand.last = lambda toks: P([0.25, 0.5, 0.1, 0.09, 0.06])
print(json.dumps(hand.step("", 3)))
"#;
    let hand = concat!(env!("CARGO_MANIFEST_DIR"), "/src/atlas/plan/hand.py");
    let out = std::process::Command::new("python3")
        .args(["-I", "-c", check, hand])
        .output()
        .unwrap();
    let why = String::from_utf8_lossy(&out.stderr);
    // The lines, then "1", then "0".
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        r#"{"pick": 1, "p": 0.5, "all": [0.25, 0.5, 0.1, 0.06, 0.09]}"#,
        "{why}"
    );
}

/// The ready line of hand.py for a model with and without `gaps` in its atlas.json.
#[test]
fn the_ready_line_says_what_the_model_was_trained_on() {
    let check = r#"
import sys
src = {"__name__": "hand"}
exec(compile(open(sys.argv[1]).read(), "hand", "exec"), src)
class Own:
    steps, knows = 0.95, ["commands"] + [k for k in ("gaps", "menus") if k == sys.argv[2]]
    form = 2 if sys.argv[2] == "form" else 1
    answer = staticmethod(lambda *a: {})
src["Hand"] = lambda path: Own
sys.argv[1] = "model"
src["main"]()
"#;
    let hand = concat!(env!("CARGO_MANIFEST_DIR"), "/src/atlas/plan/hand.py");
    for (gaps, says) in [
        ("gaps", r#", "gaps": true"#),
        ("menus", r#", "menus": true"#),
        ("form", r#", "form": 2"#),
        ("none", ""),
    ] {
        let out = std::process::Command::new("python3")
            .args(["-I", "-c", check, hand, gaps])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let want = format!(r#"{{"ready": true, "steps": 0.95, "commands": true{says}}}"#);
        let why = String::from_utf8_lossy(&out.stderr);
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), want, "{why}");
    }
}

/// `top` in the atlas.json of a model, through hand.py to the ready line; the libraries and the model are left out.
#[test]
fn the_ready_line_says_top_only_for_a_model_whose_file_does() {
    let check = r#"
import sys
src = {"__name__": "hand"}
exec(compile(open(sys.argv[1]).read(), "hand", "exec"), src)
src["Hand"].load = lambda self, path: None
src["Hand"].answer = lambda *a: {}
sys.argv[1] = sys.argv[2]
src["main"]()
"#;
    let hand = concat!(env!("CARGO_MANIFEST_DIR"), "/src/atlas/plan/hand.py");
    let model = tempfile::tempdir().unwrap();
    for (top, says) in [
        ("", ""),
        (r#", "top": true"#, r#", "top": true"#),
        (r#", "top": false"#, ""),
        (r#", "top": 1"#, ""),
        (r#", "top": "true""#, ""),
    ] {
        let file = format!(r#"{{"sure": 0.86, "steps": 0.95, "commands": true, "form": 2{top}}}"#);
        std::fs::write(model.path().join("atlas.json"), file).unwrap();
        let out = std::process::Command::new("python3")
            .args(["-I", "-c", check, hand])
            .arg(model.path())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let want =
            format!(r#"{{"ready": true, "steps": 0.95, "commands": true{says}, "form": 2}}"#);
        let why = String::from_utf8_lossy(&out.stderr);
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), want, "{why}");
    }
}

/// How sure a model has to be is measured for it and comes with it, in its atlas.json. Never less than 0.95, and what
/// cannot be meant is 0.95. Without the value the model does not know steps.
#[test]
fn how_sure_a_model_has_to_be_comes_with_it_and_is_never_less_than_the_default() {
    let check = r#"
import sys
src = {"__name__": "hand"}
exec(compile(open(sys.argv[1]).read(), "hand", "exec"), src)
src["Hand"].load = lambda self, path: None
src["Hand"].answer = lambda *a: {}
sys.argv[1] = sys.argv[2]
src["main"]()
"#;
    let hand = concat!(env!("CARGO_MANIFEST_DIR"), "/src/atlas/plan/hand.py");
    let model = tempfile::tempdir().unwrap();
    for (file, says) in [
        (r#", "steps": 0.95"#, r#", "steps": 0.95"#),
        (r#", "steps": 0.975"#, r#", "steps": 0.975"#),
        (r#", "steps": 0.999"#, r#", "steps": 0.999"#),
        (r#", "steps": 0.94"#, r#", "steps": 0.95"#),
        (r#", "steps": 0.9995"#, r#", "steps": 0.95"#),
        (r#", "steps": 1"#, r#", "steps": 0.95"#),
        (r#", "steps": "0.975""#, r#", "steps": 0.95"#),
        (r#", "steps": null"#, r#", "steps": 0.95"#),
        (r#", "steps": NaN"#, r#", "steps": 0.95"#),
        ("", ""),
    ] {
        let text = format!(r#"{{"sure": 0.86{file}}}"#);
        std::fs::write(model.path().join("atlas.json"), text).unwrap();
        let out = std::process::Command::new("python3")
            .args(["-I", "-c", check, hand])
            .arg(model.path())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let want = format!(r#"{{"ready": true{says}}}"#);
        let why = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            want,
            "{file} {why}"
        );
    }
    // And Atlas holds to it, whatever the child says.
    for (says, p, taken) in [
        ("0.975", 0.97, false),
        ("0.975", 0.98, true),
        ("0.95", 0.96, true),
        ("0.5", 0.94, false),
        ("0.5", 0.96, true),
        ("1", 0.96, true),
        (r#""0.975""#, 0.96, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let ready = format!(r#"{{"ready": true, "steps": {says}}}"#);
        install_steps(dir.path(), &[format!(r#""pick": 0, "p": {p}"#)], &ready);
        std::fs::write(
            dir.path().join("atlas-settings.json"),
            r#"{"fast_steps": true}"#,
        )
        .unwrap();
        let mut r = super::hand_tests::rig_in(dir, "done\n");
        let got = steps(&list(), &r.go(ADD, at(0), list()));
        assert_eq!(!got.is_empty(), taken, "{says} {p}");
    }
}

#[test]
fn a_cancel_while_the_model_thinks_stops_at_once_and_leaves_nothing_to_the_next_task() {
    let mut r = play(&[picks(0)]);
    let start = |r: &mut Rig, index, snapshot| {
        r.port.start(PlannerRequest {
            msg: ADD.to_string(),
            model: PlannerModel::Haiku,
            epoch: Epoch(1),
            snapshot,
            turn: at(index),
        });
    };
    assert_eq!(steps(&list(), &r.go(ADD, at(0), list())), press("add"));
    // The model has no second answer: it is still thinking.
    start(&mut r, 1, menu());
    let end = Instant::now() + Duration::from_secs(20);
    while asked(&r).len() < 2 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    r.port.cancel();
    assert!(r.rx.recv_timeout(Duration::from_millis(1_500)).is_err());
    assert_eq!(r.planned(), "", "nor is the planner asked");
    // A new task, which is not for the model: nothing of the old one is told.
    r.go("what is this", at(0), menu());
    assert!(!r.planned().contains("already done"), "{}", r.planned());
}

#[test]
fn a_task_that_was_dropped_is_not_gone_on_with() {
    let (mut r, _) = first_step(ADD, &list(), 0, &[picks(0)]);
    r.go("what is this", at(0), menu());
    let got = r.go("what is this", at(1), menu());
    assert!(steps(&menu(), &got).is_empty());
    assert_eq!(asked(&r).len(), 1);
}

// ---- keys, and searches that were only typed ----------------------------------------------------

/// A screen with the field `(role, name, subrole)`, which holds `value` and has the cursor.
fn page(field: (&str, &str, Option<&str>), value: &str, below: &str) -> Snapshot {
    let mut s = screen(&[
        (field.0, field.1, value),
        ("AXButton", "Go", ""),
        ("AXStaticText", "Status", below),
    ]);
    s.nodes[3].actions.clear();
    s.nodes[1].subrole = field.2.map(str::to_string);
    s.focus = Some(s.nodes[1].id);
    s
}

/// "hello world" was typed into `field` for `msg`; the model then says `next`, on the screen `now`.
fn typed(msg: &str, empty: &Snapshot, now: &Snapshot, next: String) -> (Rig, Vec<Input>) {
    let (mut r, got) = first_step(msg, empty, 0, &[writes("hello world"), next]);
    assert_eq!(steps(empty, &got).len(), 1, "{msg}: {got:?}");
    let got = r.go(msg, at(1), now.clone());
    (r, got)
}

fn keys(got: &[Input]) -> Vec<KeyCombo> {
    got.iter()
        .filter_map(|i| match i {
            Input::Action { action, .. } => match &action.action {
                Action::Key(k) => Some(k.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn enter() -> Vec<KeyCombo> {
    vec![KeyCombo {
        key: "return".to_string(),
        ..KeyCombo::default()
    }]
}

const PLAIN: (&str, &str, Option<&str>) = ("AXTextField", "Box", None);
const SEARCH: (&str, &str, Option<&str>) = ("AXTextField", "Box", Some("AXSearchField"));

/// Whether "done" is believed after "hello world" was typed into a plain field; no key goes out either way.
fn believed(msg: &str) -> bool {
    let now = page(PLAIN, "hello world", "");
    let (r, got) = typed(msg, &page(PLAIN, "", ""), &now, done());
    assert!(keys(&got).is_empty(), "{msg}: {got:?}");
    assert!(said_done(&got), "{msg}: {got:?}");
    r.planned().is_empty()
}

#[test]
fn done_is_not_believed_while_a_key_of_the_request_was_not_pressed() {
    let wrong: Vec<_> = [
        (
            "type hello world into the search box and press enter",
            false,
        ),
        ("type hello world into the box, hit return", false),
        (
            "type hello world into the box and push the enter key",
            false,
        ),
        ("type hello world into the box and press tab", false),
        ("type hello world into the box then press space", false),
        (
            "type hello world into the box and press the down arrow",
            false,
        ),
        ("type hello world into the box and press command s", false),
        ("type hello world into the box and hit cmd+s", false),
        ("type hello world into the search box", true),
        ("type hello world into the box", true),
        ("type hello world into the tab box", true),
    ]
    .into_iter()
    .filter(|(msg, over)| believed(msg) != *over)
    .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn why_a_request_is_not_done_yet() {
    let (key, search) = (Some("key"), Some("not sent"));
    let wrong: Vec<_> = [
        ("press escape", None, key),
        ("open the page and hit the esc key", None, key),
        ("push \"delete\"", None, key),
        ("press the up arrow", None, key),
        ("press shift tab", None, key),
        ("make it bold with cmd-b", None, key),
        ("save with \u{2318}S", None, key),
        ("option + 2", None, key),
        ("type cats and press enter", Some("cats"), key),
        ("search for cats and press enter", Some("cats"), key),
        ("press Start and then Lap", None, None),
        ("choose option 2", None, None),
        ("open the Tab menu", None, None),
        ("enter cats into the box", Some("cats"), None),
        ("search for cats", Some("cats"), search),
        ("search for cats", None, None),
        ("search for search", Some("search"), search),
        ("I want to search the wiki for cats", Some("cats"), search),
        ("write deep search tips", Some("deep search tips"), None),
        ("type cats into the find field", Some("cats"), None),
        ("search field: type cats", Some("cats"), None),
    ]
    .into_iter()
    .filter(|(ask, text, why)| unsent(ask, *text) != *why)
    .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn done_is_not_believed_for_a_search_that_was_only_typed() {
    let wrong: Vec<_> = [
        ("search for hello world", false),
        ("please search hello world", false),
        ("look up hello world", false),
        ("look hello world up", false),
        ("find hello world", false),
        ("go to the box and search for hello world", false),
        ("type hello world into the box and search", false),
        ("type hello world into the search box", true),
        ("type hello world into the search", true),
    ]
    .into_iter()
    .filter(|(msg, over)| believed(msg) != *over)
    .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");

    // Sent with a click: that is a search.
    let msg = "search for hello world";
    let (empty, full) = (page(PLAIN, "", ""), page(PLAIN, "hello world", ""));
    let (mut r, got) = first_step(msg, &empty, 0, &[writes("hello world"), picks(1), done()]);
    assert_eq!(steps(&empty, &got).len(), 1);
    assert_eq!(steps(&full, &r.go(msg, at(1), full.clone())), press("Go"));
    let got = r.go(msg, at(2), page(PLAIN, "hello world", "2 found"));
    assert!(said_done(&got), "{got:?}");
    assert_eq!(r.planned(), "");
}

#[test]
fn a_search_that_was_typed_into_a_search_field_is_sent_with_return_once() {
    // The field without a name and the button "Search" in it: one control for the model.
    let magnifier = |s: &mut Snapshot| {
        let frame = |x, w| {
            Some(Rect {
                x,
                y: 10.0,
                w,
                h: 20.0,
            })
        };
        s.nodes[2].title = "Search".to_string();
        (s.nodes[1].frame, s.nodes[2].frame) = (frame(10.0, 200.0), frame(180.0, 20.0));
    };
    let fields = [
        (("AXSearchField", "", None), false),
        (("AXComboBox", "Find it", Some("AXSearchField")), false),
        (SEARCH, false),
        (("AXTextField", "", None), true),
    ];
    for (field, merged) in fields {
        for msg in [
            "search for hello world",
            "type hello world into the search box and press enter",
            "type hello world into the search box and press return",
        ] {
            let on = |value, below| {
                let mut s = page(field, value, below);
                if merged {
                    magnifier(&mut s);
                }
                s
            };
            let now = on("hello world", "");
            let (mut r, got) = typed(msg, &on("", ""), &now, done());
            assert_eq!(keys(&got), enter(), "{msg} / {field:?}: {got:?}");
            assert!(matches!(got.last(), Some(Input::PlannerReplan { .. })));
            let mut found = on("hello world", "2 found");
            // The page of results may be a long one.
            found.complete = false;
            let got = r.go(msg, at(2), found);
            assert!(said_done(&got), "{msg}: {got:?}");
            assert!(keys(&got).is_empty());
            assert_eq!(r.planned(), "", "{msg}");
            assert_eq!(asked(&r).len(), 3, "the model never sees a key step");
        }
    }
}

#[test]
fn a_field_named_search_is_a_search_field() {
    let msg = "type hello world into the search box and press enter";
    let wrong: Vec<_> = [
        ("AXTextField", "Search", true),
        ("AXTextField", "Search Wikipedia", true),
        ("AXTextField", "Search or enter address", true),
        ("AXComboBox", "Search", true),
        ("AXComboBox", "Search Wikipedia", true),
        ("AXTextArea", "Search", false),
        ("AXTextArea", "Search Wikipedia", false),
        ("AXTextField", "Research", false),
        ("AXTextField", "Searches", false),
        ("AXTextField", "Job search notes", false),
        ("AXTextField", "Job Search", false),
        ("AXComboBox", "Research", false),
    ]
    .into_iter()
    .filter(|(role, name, sent)| {
        let on = |value| page((role, name, None), value, "");
        let (r, got) = typed(msg, &on(""), &on("hello world"), done());
        assert_eq!(r.planned().is_empty(), !said_done(&got), "{role} {name}");
        (keys(&got) == enter()) != *sent
    })
    .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");

    // The whole way, on a field that has its name from its description, as in a web page.
    let on = |value, below| {
        let mut s = page(("AXTextField", "", None), value, below);
        s.nodes[1].desc = "Search".to_string();
        s
    };
    let (mut r, got) = typed(msg, &on("", ""), &on("hello world", ""), done());
    assert_eq!(keys(&got), enter(), "{got:?}");
    let got = r.go(msg, at(2), on("hello world", "You searched: hello world"));
    assert!(said_done(&got) && keys(&got).is_empty(), "{got:?}");
    assert_eq!(r.planned(), "");
}

#[test]
fn return_is_pressed_for_nothing_else() {
    let empty = page(SEARCH, "", "");
    let full = page(SEARCH, "hello world", "");
    let mut away = full.clone();
    away.focus = Some(away.nodes[2].id);
    let longer = page(SEARCH, "hello world map", "");
    let ask = "search for hello world";
    for (msg, now, next) in [
        (ask, &away, done()),
        (ask, &longer, done()),
        (ask, &full, r#""pick": "done", "p": 0.94"#.to_string()),
        (ask, &full, r#""pick": "planner", "p": 0.99"#.to_string()),
        ("search for hello world with Nina", &full, done()),
        ("search for hello world and press tab", &full, done()),
        (
            "search for hello world and press command enter",
            &full,
            done(),
        ),
        (
            "search for hello world, press enter and press enter",
            &full,
            done(),
        ),
        (
            "press enter and type hello world into the box",
            &full,
            done(),
        ),
        (
            "type hello world into the box and press space",
            &full,
            done(),
        ),
    ] {
        let (r, got) = typed(msg, &empty, now, next);
        assert!(keys(&got).is_empty(), "{msg}: {got:?}");
        assert!(!r.planned().is_empty(), "{msg}");
    }
    let msg = "type hello world into the box";
    let (r, got) = typed(msg, &empty, &full, done());
    assert!(keys(&got).is_empty() && said_done(&got), "{got:?}");
    assert_eq!(r.planned(), "");
    // It did not go out as it should have.
    let (mut r, _) = first_step(ask, &empty, 0, &[writes("hello world"), done()]);
    let unverified = TurnInfo {
        unverified: true,
        ..at(1)
    };
    assert!(keys(&r.go(ask, unverified, full)).is_empty());
    assert!(!r.planned().is_empty());
}

#[test]
fn after_return_the_planner_goes_on_when_nothing_changed_or_something_is_left() {
    let (empty, full) = (page(SEARCH, "", ""), page(SEARCH, "hello world", ""));
    let found = page(SEARCH, "hello world", "2 found");
    let ask = "search for hello world";
    let turn = |halted, unverified| TurnInfo {
        halted,
        unverified,
        ..at(2)
    };
    for (msg, turn, now, pressed) in [
        (ask, at(2), &full, true),
        (ask, turn(false, true), &found, true),
        (ask, turn(true, true), &found, false),
        (
            "search for hello world and open the first result",
            at(2),
            &found,
            true,
        ),
        ("search for hello world, then press Go", at(2), &found, true),
    ] {
        let (mut r, got) = typed(msg, &empty, &full, done());
        assert_eq!(keys(&got), enter(), "{msg}: {got:?}");
        assert_eq!(r.planned(), "");
        let got = r.go(msg, turn, now.clone());
        assert!(keys(&got).is_empty());
        let told = r.planned();
        assert!(
            told.contains("already done for this request"),
            "{msg}: {told}"
        );
        assert_eq!(told.contains("; pressed Return"), pressed, "{msg}: {told}");
    }
}
