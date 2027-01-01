//! Spec of the line about the selected text (`selection`). The cases were written with the script that wrote the training questions
//! (`selected`; data/new16/selection/cases.jsonl): the same line and the same whole question have to come out here.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use proptest::prelude::*;
use serde::Deserialize;
use serde_json::Value;

use super::commands::on_one_line;
use super::commands_tests::{asked, at, command, did, play, screen, DONE, SELECTION, TRACE};
use super::hand::Control;
use super::hand_tests::Rig;
use super::menu::Command;
use super::selection::{may_be_told, may_read, read, Focused, Selection, Spot, TextSource, MOST};
use super::steps::{clean, cut, question_in, Form, Shown};
use super::steps_tests::{picks, writes};
use super::turns_tests::both_are_scripted;
use crate::atlas::fakes::LOG_LOCK;
use crate::atlas::logfile;
use crate::atlas::model::{Node, NodeId, Rect, Snapshot};
use crate::atlas::runtime::Input;
use crate::atlas::trace::Trace;

const SAYS: &str =
    r#"{"ready": true, "steps": 0.95, "commands": true, "selection": true, "form": 2}"#;
const SILENT: &str = r#"{"ready": true, "steps": 0.95, "commands": true, "form": 2}"#;

// ---- the cases ----------------------------------------------------------------------------------

#[derive(Deserialize)]
struct Case {
    name: String,
    selection: Option<Chosen>,
    controls: Vec<Listed>,
    line: String,
    app: String,
    ask: String,
    did: Vec<String>,
    question: String,
}

#[derive(Deserialize)]
struct Chosen {
    text: Option<String>,
    whole: Option<String>,
    secure: bool,
}

#[derive(Deserialize)]
struct Listed {
    role: String,
    name: String,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    shortcut: String,
    #[serde(default)]
    selected: bool,
    #[serde(default)]
    focused: bool,
}

/// A text as an app tells it, and what was asked of it.
struct Text {
    role: &'static str,
    frame: Option<Rect>,
    secure: bool,
    /// `None`: it cannot be read.
    whole: Option<String>,
    /// The place in UTF-16 units; `None`: it cannot be read.
    range: Option<(usize, usize)>,
    /// What the app calls selected, where that is not simply what is in the place.
    said: Option<String>,
    has_total: bool,
    has_parts: bool,
    /// It tells the selected words.
    has_words: bool,
    /// Each answer takes so long, on a clock of its own: the speed of the Mac does not count.
    slow: Duration,
    began: Instant,
    passed: Cell<Duration>,
    calls: Cell<usize>,
    /// The longest text that one call brought, in units.
    longest: Cell<usize>,
}

impl Text {
    fn new(whole: &str, at: usize, len: usize) -> Text {
        Text {
            role: "AXTextArea",
            frame: Some(PLACE),
            secure: false,
            whole: Some(whole.to_string()),
            range: Some((at, len)),
            said: None,
            has_total: true,
            has_parts: true,
            has_words: true,
            slow: Duration::ZERO,
            began: Instant::now(),
            passed: Cell::default(),
            calls: Cell::new(0),
            longest: Cell::new(0),
        }
    }

    fn of(c: &Chosen, role: &'static str) -> Text {
        let text = c.text.as_deref().unwrap_or_default();
        let units = |s: &str| s.encode_utf16().count();
        let whole = c.whole.as_deref();
        let at = whole.map_or(0, |w| {
            // Two of the cases only say what is selected, whatever the whole is.
            units(&w[..w.find(text).unwrap_or(0)])
        });
        Text {
            role,
            secure: c.secure,
            whole: whole.map(str::to_string),
            range: c.text.is_some().then_some((at, units(text))),
            said: Some(text.to_string()),
            ..Text::new("", 0, 0)
        }
    }

    /// An answer that takes its time, but never longer than until `until`, as a message to an app.
    fn answer<T>(&self, until: Instant, get: impl FnOnce() -> Option<T>) -> Option<T> {
        self.calls.set(self.calls.get() + 1);
        let left = until.saturating_duration_since(self.now());
        self.passed.set(self.passed.get() + self.slow.min(left));
        (self.slow < left).then(get).flatten()
    }

    fn cut(&self, at: usize, len: usize) -> Option<String> {
        let units: Vec<u16> = self.whole.as_ref()?.encode_utf16().collect();
        let part = units.get(at..at.checked_add(len)?)?;
        self.longest.set(self.longest.get().max(len));
        Some(String::from_utf16_lossy(part))
    }
}

impl TextSource for Text {
    type El = ();
    fn now(&self) -> Instant {
        self.began + self.passed.get()
    }

    fn focused(&self, _: i32, until: Instant) -> Option<Focused<()>> {
        let whole = self.whole.as_ref();
        let total = whole.filter(|_| self.has_total);
        self.answer(until, || {
            let (at, len) = self.range?;
            Some(Focused {
                el: (),
                role: self.role.to_string(),
                frame: self.frame,
                secure: self.secure,
                at,
                len,
                total: total.map(|w| w.encode_utf16().count()),
            })
        })
    }

    fn selected(&self, _: &(), until: Instant) -> Option<String> {
        let (at, len) = self.range?;
        self.answer(until, || {
            let words = self.said.clone().or_else(|| self.cut(at, len));
            words.filter(|_| self.has_words)
        })
    }

    fn part(&self, _: &(), at: usize, len: usize, until: Instant) -> Option<String> {
        self.answer(until, || self.cut(at, len).filter(|_| self.has_parts))
    }

    fn whole(&self, _: &(), until: Instant) -> Option<String> {
        let len = self.whole.as_ref()?.encode_utf16().count();
        self.answer(until, || self.cut(0, len))
    }
}

const PLACE: Rect = Rect {
    x: 100.0,
    y: 60.0,
    w: 400.0,
    h: 300.0,
};

/// The screen had the cursor in a text of this role.
fn spot(role: &str) -> Spot {
    Spot {
        pid: 1,
        role: role.to_string(),
        frame: Some(PLACE),
    }
}

fn now(text: &Text) -> Option<Selection> {
    read(
        text,
        &spot(text.role),
        Instant::now() + Duration::from_secs(5),
    )
}

fn line_of(text: &Text) -> String {
    now(text).map_or(String::new(), |s| s.line())
}

fn node(c: &Listed) -> Node {
    Node {
        id: NodeId(0),
        parent: None,
        children: Vec::new(),
        role: c.role.clone(),
        subrole: None,
        title: c.name.clone(),
        desc: String::new(),
        identifier: String::new(),
        value: c.value.clone(),
        actions: Vec::new(),
        selected: c.selected,
        frame: None,
    }
}

#[test]
fn the_line_and_the_question_are_those_of_the_training() {
    let cases = include_str!("fixtures/selection-cases.jsonl").lines();
    let cases: Vec<Case> = cases.map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(cases.len(), 36);
    let role = |c: &Case| {
        let on = c.controls.iter().find(|c| c.focused);
        match on.map(|c| c.role.as_str()) {
            Some("AXTextField") => "AXTextField",
            Some("AXSearchField") => "AXSearchField",
            _ => "AXTextArea",
        }
    };
    let mut wrong = Vec::new();
    for c in &cases {
        let (commands, controls): (Vec<_>, Vec<_>) =
            c.controls.iter().partition(|c| c.role == "Command");
        let nodes: Vec<Node> = controls.iter().map(|c| node(c)).collect();
        let shown = nodes.iter().zip(&controls).map(|(n, c)| Shown {
            control: Control {
                node: n,
                role: &n.role,
                name: n.title.clone(),
            },
            focused: c.focused,
            selected: n.selected,
        });
        let offer: Vec<Shown> = shown.collect();
        let keyboard: Vec<Command> = (commands.iter())
            .map(|c| command(&c.name, &c.shortcut))
            .collect();
        let read = c.selection.as_ref().map(|s| Text::of(s, role(c)));
        let line = match read.filter(|_| may_be_told(&offer)) {
            Some(text) => line_of(&text),
            None => String::new(),
        };
        let form = Form {
            form2: true,
            top: true,
            selected: &line,
        };
        let question = question_in(form, &c.app, &offer, &keyboard, &c.ask, &c.did);
        if (&line, &question) != (&c.line, &c.question) {
            wrong.push(format!("{}: {line:?}\n{question}", c.name));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

// ---- how it is read -----------------------------------------------------------------------------

/// `selected` of rows.py, from the whole text.
fn by_definition(text: &str, whole: &str) -> String {
    let (seen, all) = (clean(&on_one_line(text)), clean(&on_one_line(whole)));
    match () {
        _ if text.is_empty() => "Selected: nothing".to_string(),
        _ if seen.is_empty() => String::new(),
        _ if seen == all => "Selected: all the text".to_string(),
        _ => format!("Selected: \"{}\"", cut(&seen, 40)),
    }
}

proptest! {
    /// Whatever the app can tell: the whole text is never needed for it.
    #[test]
    fn the_line_is_the_defined_one_though_little_is_read(
        signs in proptest::collection::vec(prop::sample::select(vec![
            'a', 'b', ' ', '"', '\n', '\r', '\t', '\u{2028}', '\u{200d}', '\u{e9}', '\u{1f34b}', '.',
        ]), 0..90),
        ends in (0usize..=100, 0usize..=100),
        blanks in (0usize..12, 0usize..12),
        times in prop::sample::select(vec![1usize, 1, 30]),
        tells in (any::<bool>(), any::<bool>()),
    ) {
        let inner: String = signs.iter().collect::<String>().repeat(times);
        let whole = format!("{}{inner}{}", "\n ".repeat(blanks.0), " \n".repeat(blanks.1));
        let places: Vec<usize> = whole.char_indices().map(|(i, _)| i).chain([whole.len()]).collect();
        let place = |p: usize| places[p * (places.len() - 1) / 100];
        let (from, to) = (place(ends.0.min(ends.1)), place(ends.0.max(ends.1)));
        let units = |s: &str| s.encode_utf16().count();
        let text = Text {
            has_total: tells.0,
            has_parts: tells.1,
            ..Text::new(&whole, units(&whole[..from]), units(&whole[from..to]))
        };
        prop_assert_eq!(line_of(&text), by_definition(&whole[from..to], &whole));
    }
}

#[test]
fn of_a_long_text_only_a_little_is_read() {
    let whole = "The quick brown fox jumps over the lazy dog, and then once more.\n".repeat(20_000);
    let units = whole.len();
    let most = |at, len, line: &str| {
        let text = Text::new(&whole, at, len);
        assert_eq!(line_of(&text), line);
        assert!(
            text.longest.get() <= 1_000,
            "{at} {len}: {}",
            text.longest.get()
        );
        assert!(text.calls.get() <= 4, "{at} {len}: {}", text.calls.get());
    };
    most(500_000, 0, "Selected: nothing");
    most(4, 5, "Selected: \"quick\"");
    most(
        4,
        900_000,
        "Selected: \"quick brown fox jumps over the lazy dog,\"",
    );
    most(0, units, "Selected: all the text");
    most(0, units - 1, "Selected: all the text");
    most(
        1,
        units - 1,
        "Selected: \"he quick brown fox jumps over the lazy d\"",
    );
}

#[test]
fn a_slow_app_costs_no_more_than_the_limit() {
    assert!(MOST <= Duration::from_millis(50));
    for ms in [5, 30, 2_000] {
        let text = Text {
            slow: Duration::from_millis(ms),
            ..Text::new("Packing list\nTent", 0, 12)
        };
        let got = read(&text, &spot(text.role), text.began + MOST);
        let took = text.passed.get();
        assert!(took <= MOST, "{ms}: {took:?}");
        let words = Selection::Text("Packing list".to_string());
        assert_eq!(got, (ms == 5).then_some(words), "{ms}");
    }
}

/// What could not be checked in time is not said: "Packing list" may be all there is.
#[test]
fn a_text_whose_rest_was_not_read_in_time_has_no_line() {
    struct Late(Text);
    impl TextSource for Late {
        type El = ();
        fn focused(&self, pid: i32, until: Instant) -> Option<Focused<()>> {
            self.0.focused(pid, until)
        }
        fn selected(&self, el: &(), until: Instant) -> Option<String> {
            self.0.selected(el, until)
        }
        fn part(&self, _: &(), _: usize, _: usize, until: Instant) -> Option<String> {
            std::thread::sleep(until.saturating_duration_since(Instant::now()));
            None
        }
        fn whole(&self, el: &(), until: Instant) -> Option<String> {
            self.part(el, 0, 0, until)
        }
    }
    let late = Late(Text::new("Packing list\n", 0, 12));
    assert_eq!(
        read(&late, &spot("AXTextArea"), Instant::now() + MOST),
        None
    );
}

#[test]
fn only_a_field_for_text_that_is_no_password_is_read() {
    let of = |role, secure| {
        let text = Text {
            role,
            secure,
            ..Text::new("Tent and rope", 0, 4)
        };
        let got = now(&text);
        assert_eq!(
            text.calls.get() > 1,
            got.is_some(),
            "{role}: no word is read"
        );
        got.is_some()
    };
    for role in ["AXTextArea", "AXTextField", "AXComboBox", "AXSearchField"] {
        assert!(of(role, false), "{role}");
        assert!(!of(role, true), "{role}");
    }
    for role in ["AXWebArea", "AXButton", "AXStaticText", "AXTable", ""] {
        assert!(!of(role, false), "{role}");
    }
}

/// An app that tells no length may have any text: that is not gone through, whatever has come.
#[test]
fn a_text_too_long_to_go_through_is_given_up() {
    let whole = |n: usize| format!("Tent{}", "\n".repeat(n));
    let of = |blanks, has_words| Text {
        has_total: false,
        has_parts: false,
        has_words,
        ..Text::new(&whole(blanks), 0, 4)
    };
    assert_eq!(now(&of(9_996, false)), Some(Selection::All));
    assert_eq!(now(&of(9_997, false)), None, "the words are not looked for");
    // The words are known, only the rest is not.
    assert_eq!(now(&of(9_996, true)), Some(Selection::All));
    let words = Selection::Text("Tent".to_string());
    assert_eq!(now(&of(9_997, true)), Some(words));
    // Nor is a long selection taken whole where the app gives no pieces.
    let long = "rope ".repeat(2_001);
    let text = Text {
        has_parts: false,
        ..Text::new(&long, 0, long.len())
    };
    assert_eq!(now(&text), None);
    assert!(text.longest.get() <= 1_000, "{}", text.longest.get());
}

/// The list of the question is from the screen, the selection from now: the cursor may be elsewhere by then.
#[test]
fn a_text_that_is_not_the_one_of_the_screen_has_no_line() {
    let at = |x: f64, w: f64| Some(Rect { x, w, ..PLACE });
    for (role, frame, same) in [
        ("AXTextArea", Some(PLACE), true),
        ("AXTextField", Some(PLACE), false),
        ("AXTextArea", at(100.4, 400.0), true),
        ("AXTextArea", at(130.0, 400.0), false),
        ("AXTextArea", at(100.0, 380.0), false),
        // Without a place there is only the role to go by.
        ("AXTextArea", None, true),
        ("AXTextField", None, false),
    ] {
        for screen_has_place in [true, false] {
            let text = Text {
                role,
                frame,
                ..Text::new("Tent and rope", 0, 4)
            };
            let mut was = spot("AXTextArea");
            was.frame = was.frame.filter(|_| screen_has_place);
            let same = same || (role == was.role && !screen_has_place);
            let got = read(&text, &was, Instant::now() + Duration::from_secs(5));
            assert_eq!(got.is_some(), same, "{role} {frame:?} {screen_has_place}");
            assert_eq!(text.calls.get() > 1, same, "no word is read");
        }
    }
}

#[test]
fn nothing_is_read_while_a_password_is_typed_or_of_atlas_itself() {
    assert!(may_read(1, 2, false));
    assert!(!may_read(1, 2, true), "a password");
    assert!(!may_read(2, 2, false), "Atlas");
}

// ---- in a task ----------------------------------------------------------------------------------

const SECRET: &str = "walrus parade";

/// An editor with the cursor in it, and two buttons.
fn editor(role: &str) -> Snapshot {
    let mut s = screen(&["Notes", "Crop", "Bold"], "1");
    s.nodes[2].role = role.to_string();
    s.focus = Some(NodeId(2));
    s
}

/// The next port of this test reads `what`; and how often it did.
fn selects(what: Option<Selection>) -> Arc<AtomicUsize> {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    SELECTION.with(|s| {
        *s.borrow_mut() = Some(Box::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            what.clone()
        }))
    });
    reads
}

fn secret() -> Option<Selection> {
    Some(Selection::Text(SECRET.to_string()))
}

fn questions(r: &Rig) -> Vec<Value> {
    let asked = asked(r);
    asked
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The questions of one turn, and how often the selection was read.
fn told(ready: &str, s: &Snapshot, msg: &str, answers: &[String]) -> (Vec<Value>, usize) {
    let reads = selects(secret());
    let (mut r, _) = play(ready, answers, Some(Vec::new()));
    both_are_scripted(&r);
    r.go(msg, at(0), s.clone());
    (questions(&r), reads.load(Ordering::SeqCst))
}

/// Of both questions about a step, which one read serves; never of the one for the text to type.
#[test]
fn only_a_model_that_says_so_is_told_what_is_selected() {
    let s = editor("AXTextArea");
    let twice = [picks(1), picks(2)];
    let types = [picks(0), writes("hello")];
    let (today, reads) = told(SILENT, &s, "use the usual one", &twice);
    assert_eq!((today.len(), reads), (2, 0), "{today:?}");
    for no in ["false", "null", "1", "\"true\""] {
        let ready = SAYS.replace("\"selection\": true", &format!("\"selection\": {no}"));
        assert_eq!(
            told(&ready, &s, "use the usual one", &twice),
            (today.clone(), 0),
            "{no}"
        );
    }
    let (got, reads) = told(SAYS, &s, "use the usual one", &twice);
    assert_eq!(reads, 1);
    let with_line = |q: &Value| {
        let text = q["step"].as_str().unwrap().replacen(
            "\nA ",
            &format!("\nSelected: \"{SECRET}\"\nA "),
            1,
        );
        let mut q = q.clone();
        q["step"] = text.into();
        q
    };
    assert_eq!(got, today.iter().map(with_line).collect::<Vec<_>>());

    let (today, _) = told(SILENT, &s, "type hello into the notes", &types);
    let (got, _) = told(SAYS, &s, "type hello into the notes", &types);
    assert!(today[1]["write"].is_string(), "{today:?}");
    assert_eq!(got, [with_line(&today[0]), today[1].clone()]);
}

#[test]
fn nothing_is_read_where_the_line_would_not_be_told() {
    let ask = |s: &Snapshot| {
        let (got, reads) = told(SAYS, s, "crop it", &[DONE.to_string()]);
        assert_eq!(got.len(), 1);
        let has = got[0]["step"].as_str().unwrap().contains("Selected: ");
        assert_eq!(has, reads > 0);
        reads
    };
    assert_eq!(ask(&editor("AXTextArea")), 1);
    assert_eq!(ask(&editor("AXTextField")), 1);
    assert_eq!(ask(&editor("AXButton")), 0, "no text has the cursor");
    let mut s = editor("AXTextArea");
    s.focus = None;
    assert_eq!(ask(&s), 0, "nothing has the cursor");
    let mut s = editor("AXTextArea");
    s.secure_focus = true;
    assert_eq!(ask(&s), 0, "a password field has the cursor");
    for (role, read) in [("AXTextArea", 1), ("AXTextField", 0)] {
        let mut s = editor(role);
        s.nodes[3].selected = true;
        assert_eq!(ask(&s), read, "a marked button beside the {role}");
    }
}

/// The reader is told what had the cursor on the screen of the question.
#[test]
fn the_reader_knows_where_the_cursor_was() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let spots = seen.clone();
    SELECTION.with(|s| {
        *s.borrow_mut() = Some(Box::new(move |spot| {
            spots.lock().unwrap().push(spot.clone());
            None
        }))
    });
    let mut s = editor("AXTextField");
    s.nodes[2].frame = Some(PLACE);
    let (mut r, _) = play(SAYS, &[DONE.to_string()], Some(Vec::new()));
    r.go("crop it", at(0), s.clone());
    let want = Spot {
        pid: s.app.pid,
        ..spot("AXTextField")
    };
    assert_eq!(*seen.lock().unwrap(), [want]);
}

/// The words go to the model on this Mac: not into the log, the trace, the planner's prompt or what the runtime hears.
#[test]
fn nobody_but_the_model_gets_the_words() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let out = tempfile::tempdir().unwrap();
    logfile::install(out.path());
    let trace = Trace::of(true, Some(out.path().as_os_str().to_owned()));
    TRACE.with(|t| *t.borrow_mut() = trace.clone());
    selects(secret());
    let gives_up = r#""pick": "planner", "p": 0.97"#.to_string();
    let (mut r, _) = play(SAYS, &[picks(1), gives_up], Some(Vec::new()));
    TRACE.with(|t| *t.borrow_mut() = Trace::default());
    let got: Vec<Input> = [(0, "1"), (1, "2")]
        .into_iter()
        .flat_map(|(turn, text)| {
            let mut s = editor("AXTextArea");
            s.nodes[1].title = text.to_string();
            r.go("crop and then sort it", at(turn), s)
        })
        .collect();
    assert_eq!(did(&got).len(), 1, "{got:?}");
    trace.flush();
    let asked = asked(&r);
    assert_eq!(asked.matches(SECRET).count(), 2, "{asked}");
    let read = |name: &str| std::fs::read_to_string(out.path().join(name)).unwrap();
    let (log, traced) = (read("atlas.log"), read("1.jsonl"));
    assert_eq!(r.planned().lines().count(), 1);
    for (of, text) in [
        ("log", &log),
        ("trace", &traced),
        ("prompt", &r.planned()),
        ("runtime", &format!("{got:?}")),
    ] {
        assert!(!text.contains("walrus"), "{of}: {text}");
    }
    assert_eq!(
        traced.matches("Selected: \\\"\u{2026}\\\"\\nA ").count(),
        2,
        "{traced}"
    );
    assert!(log.contains("[atlas-selection] ms "), "{log}");
}

/// `selection` in the atlas.json of a model, through hand.py to the ready line; the libraries and the model are left
/// out.
#[test]
fn the_ready_line_says_selection_only_for_a_model_whose_file_does() {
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
        ("", ""),
        (r#", "selection": true"#, r#", "selection": true"#),
        (r#", "selection": false"#, ""),
        (r#", "selection": 1"#, ""),
        (r#", "selection": "true""#, ""),
    ] {
        let limits = format!(r#"{{"sure": 0.86, "steps": 0.95, "top": true, "form": 2{file}}}"#);
        std::fs::write(model.path().join("atlas.json"), limits).unwrap();
        let out = std::process::Command::new("python3")
            .args(["-I", "-c", check, hand])
            .arg(model.path())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let want = format!(r#"{{"ready": true, "steps": 0.95, "top": true{says}, "form": 2}}"#);
        let why = String::from_utf8_lossy(&out.stderr);
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), want, "{why}");
    }
}
