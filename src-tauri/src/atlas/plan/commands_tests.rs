//! Spec of the questions with commands and keys (`commands`), of the menu bar's reader (`menu`) and of the steps a
//! model that knows them may take (`steps`). The recorded questions were written by the script that wrote the training questions from
//! recordings on its virtual Mac.

use crate::atlas::plan::backend::PlannerChoice;
use crate::atlas::plan::model_process::Engine;
use crate::provider::tests::FakeKeys;
use std::cell::{Cell, RefCell};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::commands::{app_name, choices, fill, with_values_on_one_line};
use super::hand::Control;
use super::hand_tests::{said_done, Rig};
use super::line::{Cmd, Ref, Target};
use super::menu::{combo, not_in_menu, shortcut, Command, Item, MenuReader, MenuSource, Menus};
use super::port::{PlannerDeps, PlannerDriver};
use super::process::ProcessConfig;
use super::selection::SelectionReader;
use super::steps::{
    controls, question_with, said, said_key, text_question, under, unfit, unfit_with_commands,
    Shown, Steps,
};
use super::steps_tests::{install_steps, picks};
use crate::atlas::action::{Action, KeyCombo, MouseButton};
use crate::atlas::capture::{CaptureError, Capturer, Shot};
use crate::atlas::executor::SystemClock;
use crate::atlas::fakes::FakeDesktop;
use crate::atlas::model::{AppRef, Epoch, Node, NodeId, Rect, Snapshot};
use crate::atlas::resolver::{name_in_tree, AtPoint, By};
use crate::atlas::runtime::{Input, PlannerModel, PlannerPort, PlannerRequest, TurnInfo};
use crate::atlas::safety::{classify, AppPolicy, AppPolicyView, Risk};
use crate::atlas::trace::Trace;
use crate::atlas::usage::Limits;

// ---- the recorded questions ---------------------------------------------------------------------

/// Role, name, value, marks (s: selected, f: focused) and frame; what is missing at the end is not there.
#[derive(Deserialize)]
struct Recorded(
    String,
    #[serde(default)] String,
    #[serde(default)] Option<String>,
    #[serde(default)] String,
    #[serde(default)] Option<[f64; 4]>,
);

/// Path of the menu, name, shortcut and whether it is enabled.
type Entry = (String, String, String, bool);

#[derive(Deserialize)]
struct Case {
    id: String,
    step: usize,
    app: String,
    bundle: String,
    ask: String,
    did: Vec<String>,
    controls: Vec<Recorded>,
    /// The menu bar, when it is another than in the case before.
    commands: Option<Vec<Entry>>,
    answer: String,
    text: String,
    typed: Option<[String; 2]>,
}

fn recorded() -> Vec<Case> {
    let mut all: Vec<Case> = Vec::new();
    for l in include_str!("fixtures/steps-commands.jsonl").lines() {
        let mut c: Case = serde_json::from_str(l).unwrap();
        if c.commands.is_none() {
            c.commands = all.last().and_then(|p| p.commands.clone());
        }
        all.push(c);
    }
    all
}

impl Case {
    fn nodes(&self) -> Vec<Node> {
        let node = |(i, c): (usize, &Recorded)| Node {
            id: NodeId(i as u32),
            parent: None,
            children: Vec::new(),
            role: c.0.clone(),
            subrole: None,
            title: c.1.clone(),
            desc: String::new(),
            identifier: String::new(),
            value: c.2.clone(),
            actions: Vec::new(),
            selected: c.3.contains('s'),
            frame: c.4.map(|[x, y, w, h]| Rect { x, y, w, h }),
        };
        self.controls.iter().enumerate().map(node).collect()
    }

    /// What `f` makes of the case's controls, lines for the keyboard and question.
    fn with<T>(&self, f: impl FnOnce(&[Shown], &[Command], String) -> T) -> T {
        let raw = self.nodes();
        let nodes = with_values_on_one_line(&raw);
        fn shown<'a>((n, c): (&'a Node, &Recorded)) -> Shown<'a> {
            Shown {
                control: Control {
                    node: n,
                    role: &n.role,
                    name: n.title.clone(),
                },
                focused: c.3.contains('f'),
                selected: n.selected,
            }
        }
        let all = raw.iter().zip(&self.controls).map(shown).collect();
        let bar = Bar::of(self.commands.as_ref().unwrap());
        let read = || Menus::new(&bar).commands(1, true);
        let (offer, keyboard) = choices(all, &nodes, &self.ask, read).unwrap();
        let app = AppRef {
            pid: 1,
            bundle_id: self.bundle.clone(),
            name: self.app.clone(),
        };
        let text = question_with(app_name(&app), &offer, &keyboard, &self.ask, &self.did);
        f(&offer, &keyboard, text)
    }
}

#[test]
fn the_question_with_commands_is_the_one_the_model_was_trained_on() {
    let all = recorded();
    assert_eq!(all.len(), 45);
    let apps: std::collections::BTreeSet<_> = all.iter().map(|c| c.app.as_str()).collect();
    assert_eq!(apps.len(), 9, "{apps:?}");
    for c in &all {
        c.with(|_, _, text| assert_eq!(text, c.text, "{} {}", c.id, c.step));
    }
}

/// Every step of the recordings, told again from the letter that was answered.
#[test]
fn a_step_with_commands_is_asked_and_told_as_in_the_training() {
    const IDS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmopqrstuvwxyz";
    let all = recorded();
    let (mut told, mut keys) = (0, 0);
    for (now, then) in all.iter().zip(&all[1..]) {
        let Some(i) = IDS.find(&now.answer) else {
            continue;
        };
        if now.id != then.id {
            continue;
        }
        let step = now.with(|offer, keyboard, _| {
            let shown = offer.len().min(IDS.len() - keyboard.len());
            if i >= shown {
                keys += 1;
                return said_key(&keyboard[i - shown], &now.ask, &now.did);
            }
            if let Some([asked, _]) = &now.typed {
                assert_eq!(&text_question(&now.ask, &now.did, &offer[i]), asked);
            }
            said(&offer[i], now.typed.as_ref().map(|t| t[1].as_str()))
        });
        let did: Vec<String> = now.did.iter().cloned().chain([step]).collect();
        // Return after a search is no question of its own there.
        let did = did.join("; ");
        assert!(then.did[0].starts_with(&did), "{}: {did}", now.id);
        told += 1;
    }
    assert_eq!((told, keys), (34, 9));
}

#[test]
fn return_after_the_text_of_a_search_is_told_as_atlas_told_it() {
    let key = command("Return", "return");
    let typed = ["typed 'x' into AXTextField \"Search\"".to_string()];
    let told = |ask, did: &[String]| said_key(&key, ask, did);
    assert_eq!(told("look the word x up", &typed), "pressed Return");
    assert_eq!(told("rename it to x", &typed), r#"used "Return" (return)"#);
    assert_eq!(told("find x", &[]), r#"used "Return" (return)"#);
}

// ---- the menu bar -------------------------------------------------------------------------------

/// A menu bar; an element is the path of its places ("2": the third entry of the bar, "2.": its menu, "2.0").
#[derive(Default)]
struct Bar {
    entries: RefCell<Vec<(String, Command)>>,
    asked: Cell<usize>,
    broken: Cell<bool>,
}

impl Bar {
    fn of(entries: &[Entry]) -> Bar {
        let mut out: Vec<(String, Command)> = Vec::new();
        for (path, name, shortcut, enabled) in entries {
            let mut at = String::new();
            for title in path.split(" > ") {
                at = Bar::place(&mut out, &at, title, "", true) + ".";
            }
            Bar::add(&mut out, &at, name, shortcut, *enabled);
        }
        Bar {
            entries: RefCell::new(out),
            ..Bar::default()
        }
    }

    fn within(all: &[(String, Command)], menu: &str) -> Vec<String> {
        let inside = |p: &&String| p.strip_prefix(menu).is_some_and(|r| !r.contains('.'));
        all.iter().map(|(p, _)| p).filter(inside).cloned().collect()
    }

    /// The last entry of `menu` when it is called `title`, else a new one.
    fn place(
        all: &mut Vec<(String, Command)>,
        menu: &str,
        title: &str,
        shortcut: &str,
        enabled: bool,
    ) -> String {
        let last = Bar::within(all, menu).pop();
        let known = last.filter(|p| all.iter().any(|(q, c)| q == p && c.name == title));
        known.unwrap_or_else(|| Bar::add(all, menu, title, shortcut, enabled))
    }

    fn add(
        all: &mut Vec<(String, Command)>,
        menu: &str,
        title: &str,
        shortcut: &str,
        enabled: bool,
    ) -> String {
        let at = format!("{menu}{}", Bar::within(all, menu).len());
        let c = Command {
            enabled,
            ..command(title, shortcut)
        };
        all.push((at.clone(), c));
        at
    }

    fn change(&self, name: &str, to: &str, enabled: bool) {
        let mut all = self.entries.borrow_mut();
        let c = all.iter_mut().find(|(_, c)| c.name == name).unwrap();
        (c.1.name, c.1.enabled) = (to.to_string(), enabled);
    }

    /// What was asked since the last time.
    fn asked(&self) -> usize {
        self.asked.take()
    }
}

impl MenuSource for &Bar {
    type El = String;
    fn begin(&self) {}
    fn bar(&self, _pid: i32) -> Option<Vec<String>> {
        self.entries(&String::new())
    }
    fn entries(&self, menu: &String) -> Option<Vec<String>> {
        self.asked.set(self.asked.get() + 1);
        (!self.broken.get()).then(|| Bar::within(&self.entries.borrow(), menu))
    }
    fn item(&self, entry: &String) -> Option<Item<String>> {
        self.asked.set(self.asked.get() + 1);
        let all = self.entries.borrow();
        let (_, c) = all.iter().find(|(p, _)| p == entry)?;
        let menu = format!("{entry}.");
        let opens = !Bar::within(&all, &menu).is_empty();
        // "?" stands for a title that could not be read.
        let unread = c.name == "?";
        Some(Item {
            title: if unread {
                String::new()
            } else {
                c.name.clone()
            },
            unread,
            enabled: c.enabled,
            shortcut: c.shortcut.clone(),
            under: opens.then_some(menu).into_iter().collect(),
        })
    }
    fn same(&self, a: &String, b: &String) -> bool {
        a == b
    }
}

pub(super) fn command(name: &str, shortcut: &str) -> Command {
    Command {
        name: name.to_string(),
        shortcut: shortcut.to_string(),
        enabled: true,
        menu: String::new(),
        path: Vec::new(),
    }
}

fn bar() -> Bar {
    let e = |menu: &str, name: &str, key: &str| {
        (menu.to_string(), name.to_string(), key.to_string(), true)
    };
    Bar::of(&[
        e("Apple", "Lock Screen", "cmd+ctrl+q"),
        e("Notes", "Quit Notes", "cmd+q"),
        e("File", "New Note", "cmd+n"),
        e("File > Export", "As Text", "cmd+e"),
        e("File", "", ""),
        e("File", "Share", ""),
        e("Edit > Services", "Look Up", "cmd+l"),
        e("Edit", "Copy \u{201c}a.txt\u{201d}", "cmd+c"),
        e("Window", "Minimize", "cmd+m"),
        e("Help", "Notes Help", "cmd+h"),
    ])
}

fn told(c: &[Command]) -> Vec<String> {
    let mark = |c: &Command| if c.enabled { "" } else { " off" };
    c.iter()
        .map(|c| format!("{} {}{}", c.name, c.shortcut, mark(c)))
        .collect()
}

#[test]
fn the_menu_bar_is_read_once_and_then_only_what_changes() {
    let bar = bar();
    let mut menus = Menus::new(&bar);
    let first = [
        "New Note cmd+n",
        "As Text cmd+e",
        "Share ",
        "Copy \u{201c}a.txt\u{201d} cmd+c",
    ];
    assert_eq!(told(&menus.commands(7, true).unwrap()), first);
    let whole = bar.asked();

    bar.change(
        "Copy \u{201c}a.txt\u{201d}",
        "Copy \u{201c}b.txt\u{201d}",
        true,
    );
    bar.change("As Text", "As Text", false);
    let next = [
        "New Note cmd+n",
        "As Text cmd+e off",
        "Share ",
        "Copy \u{201c}b.txt\u{201d} cmd+c",
    ];
    assert_eq!(told(&menus.commands(7, false).unwrap()), next);
    // The bar, three menus and three commands.
    let again = bar.asked();
    assert!(again == 7 && again < whole, "{again} {whole}");

    // Another app, or a new task: nothing is taken as known.
    menus.commands(8, false).unwrap();
    assert_eq!(bar.asked(), whole);
    menus.commands(8, true).unwrap();
    assert_eq!(bar.asked(), whole);
}

#[test]
fn a_menu_with_other_entries_is_read_anew_and_one_that_does_not_answer_is_none() {
    let bar = bar();
    let mut menus = Menus::new(&bar);
    menus.commands(7, true).unwrap();
    Bar::add(&mut bar.entries.borrow_mut(), "2.", "Pin", "cmd+p", true);
    let now = told(&menus.commands(7, false).unwrap());
    assert!(now.contains(&"Pin cmd+p".to_string()), "{now:?}");
    bar.broken.set(true);
    assert_eq!(menus.commands(7, false), None);
    bar.broken.set(false);
    assert_eq!(told(&menus.commands(7, false).unwrap()), now);
}

/// What `not_in_menu` says of `path` in `bar`.
fn missing(bar: &Bar, path: &[&str]) -> Option<Vec<String>> {
    let path: Vec<String> = path.iter().map(|t| t.to_string()).collect();
    not_in_menu(&bar, 7, &path)
}

#[test]
fn a_menu_path_that_is_not_there_is_told_with_the_closest_entries() {
    let bar = bar();
    let (services, copy) = (
        "\"Edit\" > \"Services\"",
        "\"Edit\" > \"Copy \u{201c}a.txt\u{201d}\"",
    );
    let near = missing(&bar, &["edit", "New Note"]).unwrap();
    assert_eq!(near, [services, copy]);
    // What shares a word with it comes first.
    let near = missing(&bar, &["Edit", "copy it"]).unwrap();
    assert_eq!(near, [copy, services]);
    // No such menu: the menus there are.
    let near = missing(&bar, &["Help Me", "Find"]).unwrap();
    assert_eq!(near[..2], ["\"Help\"", "\"Apple\""]);
    // What is greyed out is not offered.
    bar.change("Services", "Services", false);
    let near = missing(&bar, &["Edit", "New Note"]).unwrap();
    assert_eq!(near, [copy]);
}

#[test]
fn a_menu_path_is_missing_only_when_that_is_certain() {
    let bar = bar();
    for path in [
        &["File", "New Note"][..],
        &[" file", "new note\u{2026}"],
        &["FILE", "Share..."],
        &["File", "Export"],
        &["File", "Export", "As Text"],
        // A submenu may fill in only when it is opened.
        &["File", "Export", "As PDF"],
        &["File"],
    ] {
        assert_eq!(missing(&bar, path), None, "{path:?}");
    }
    // An entry whose title could not be read may be the one; the commands are offered without it.
    assert!(missing(&bar, &["Edit", "New Note"]).is_some());
    let before = told(&Menus::new(&bar).commands(7, true).unwrap());
    Bar::add(&mut bar.entries.borrow_mut(), "3.", "?", "cmd+u", true);
    assert_eq!(missing(&bar, &["Edit", "New Note"]), None);
    let after = told(&Menus::new(&bar).commands(7, true).unwrap());
    assert_eq!(after, before);
    bar.broken.set(true);
    assert_eq!(missing(&bar, &["File", "Pin"]), None);
    // Nor can it be told of a menu without entries: they may come when it is opened.
    let blank = |menu: &str| (menu.to_string(), String::new(), String::new(), true);
    let empty = Bar::of(&[blank("File"), blank("History")]);
    assert_eq!(missing(&empty, &["History", "Back"]), None);
}

/// What apps_menu.py answered.
#[test]
fn a_shortcut_is_written_as_in_the_training() {
    for (char, mods, key, want) in [
        ("S", 0, None, "cmd+s"),
        ("n", 1, None, "cmd+shift+n"),
        ("L", 2, None, "cmd+alt+l"),
        ("\u{8}", 0, Some(51), "cmd+delete"),
        ("\u{8}", 8, None, "delete"),
        ("", 8, Some(120), "f2"),
        ("", 0, None, ""),
        ("\u{f700}", 0, Some(126), "cmd+up"),
        ("\u{f70f}", 8, Some(111), "f12"),
        ("+", 0, Some(24), "cmd+plus"),
        ("=", 0, Some(24), "cmd+="),
        (" ", 4, Some(49), "cmd+ctrl+space"),
        ("F", 24, None, "f"),
        ("\u{232b}", 2, None, "cmd+alt+delete"),
        ("\r", 8, Some(76), "return"),
        ("\u{10}", 0, None, "cmd+\u{10}"),
        ("Ö", 3, None, "cmd+shift+alt+ö"),
    ] {
        assert_eq!(shortcut(char, mods, key), want, "{char:?} {mods} {key:?}");
    }
}

#[test]
fn a_shortcut_becomes_the_keys_it_names() {
    let k = combo("cmd+shift+alt+ctrl+n").unwrap();
    assert_eq!((k.cmd, k.shift, k.opt, k.ctrl), (true, true, true, true));
    assert_eq!(k.key, "n");
    assert_eq!(combo("return").unwrap(), plain_key("return"));
    assert_eq!(combo("cmd+ö"), None);
}

fn plain_key(key: &str) -> KeyCombo {
    KeyCombo {
        key: key.to_string(),
        ..KeyCombo::default()
    }
}

// ---- the steps ----------------------------------------------------------------------------------

pub(super) const READY: &str = r#"{"ready": true, "steps": 0.95, "commands": true}"#;
pub(super) const DONE: &str = r#""pick": "done", "p": 0.99"#;

/// A port whose model answers `answers` and whose menu bar is `menu`; and how often that was read.
pub(super) fn play(
    ready: &str,
    answers: &[String],
    menu: Option<Vec<Command>>,
) -> (Rig, Arc<Mutex<Vec<bool>>>) {
    play_seeing(ready, answers, menu, None)
}

thread_local! {
    /// What the next port of this test writes into.
    pub(super) static TRACE: RefCell<Trace> = RefCell::default();
    /// What reads the selection for the next port of this test.
    pub(super) static SELECTION: RefCell<Option<SelectionReader>> = RefCell::default();
}

/// `play` with a planner that sees pictures of the screen.
fn play_seeing(
    ready: &str,
    answers: &[String],
    menu: Option<Vec<Command>>,
    capturer: Option<Arc<dyn Capturer>>,
) -> (Rig, Arc<Mutex<Vec<bool>>>) {
    let dir = tempfile::tempdir().unwrap();
    install_steps(dir.path(), answers, ready);
    let on = r#"{"fast_steps": true}"#;
    std::fs::write(dir.path().join("atlas-settings.json"), on).unwrap();
    // The planner says nothing but "done".
    let program = dir.path().join("claude");
    super::process_tests::fake_program(
        &program,
        &format!(
            "#!/bin/sh\nwhile read -r l; do printf '%s\\n' \"$l\" >> '{}/planned'\necho '{}'\ndone\n",
            dir.path().display(),
            r#"{"type":"result","subtype":"success","is_error":false,"result":"done"}"#
        ),
    );
    std::fs::create_dir(dir.path().join("runs")).unwrap();
    let mut process = ProcessConfig::new("SYSTEM".to_string());
    process.program = program;
    process.run_base = dir.path().join("runs");
    process.watchdog_interval = "0.1".to_string();
    let (tx, rx) = channel();
    let reads = Arc::new(Mutex::new(Vec::new()));
    let seen = reads.clone();
    let reader: MenuReader = Box::new(move |_, fresh| {
        seen.lock().unwrap().push(fresh);
        menu.clone()
    });
    let deps = PlannerDeps {
        commands: tx,
        process,
        clock: Arc::new(SystemClock),
        data_dir: Some(dir.path().to_path_buf()),
        limits: Limits::default(),
        warm_spare: false,
        keys: Arc::new(FakeKeys::default()),
        engine: Engine::FAKE,
        capturer,
        choice: PlannerChoice::sonnet(),
    };
    let trace = TRACE.with(|t| t.borrow().clone());
    let port = PlannerDriver::reading(deps, Some(reader), SELECTION.take(), trace);
    super::hand_tests::up(dir.path());
    (Rig { dir, port, rx }, reads)
}

pub(super) fn at(index: u32) -> TurnInfo {
    TurnInfo {
        index,
        ..TurnInfo::default()
    }
}

/// A screen of buttons, and a text that tells it from the others.
pub(super) fn screen(buttons: &[&str], text: &str) -> Snapshot {
    let mut all = vec![("AXStaticText", text)];
    all.extend(buttons.iter().map(|b| ("AXButton", *b)));
    let mut s = FakeDesktop::with_items(&all).snapshot(1_000);
    for n in &mut s.nodes[2..] {
        n.actions = vec!["press".to_string()];
    }
    s
}

pub(super) fn did(got: &[Input]) -> Vec<Action> {
    got.iter()
        .filter_map(|i| match i {
            Input::Action { action, .. } => Some(action.action.clone()),
            _ => None,
        })
        .collect()
}

pub(super) fn key(shortcut: &str) -> Vec<Action> {
    vec![Action::Key(combo(shortcut).unwrap())]
}

pub(super) fn asked(r: &Rig) -> String {
    std::fs::read_to_string(r.dir.path().join("asked")).unwrap_or_default()
}

const SAVE: &str = "save the picture";

#[test]
fn a_command_is_done_by_its_shortcut_and_told_in_the_next_question() {
    let menu = Some(vec![command("Save", "cmd+s"), command("Hide", "cmd+h")]);
    let (mut r, reads) = play(READY, &[picks(1), DONE.to_string()], menu);
    let s = screen(&["Crop"], "1");
    assert_eq!(did(&r.go(SAVE, at(0), s.clone())), key("cmd+s"));
    // Saving shows nothing: that is no reason to give up.
    let unseen = TurnInfo {
        unverified: true,
        ..at(1)
    };
    r.go(SAVE, unseen, s);
    let asked = asked(&r);
    let mut asked = asked.lines();
    let first = asked.next().unwrap();
    assert!(
        first.contains(r#"\nB Command \"Save\" (cmd+s)\n1 "#),
        "{first}"
    );
    assert!(
        first.contains(r#""n":2"#) && !first.contains("Hide"),
        "{first}"
    );
    let next = asked.next().unwrap();
    assert!(
        next.contains(r#"Done so far: used \"Save\" (cmd+s)\n"#),
        "{next}"
    );
    assert_eq!(*reads.lock().unwrap(), [true, false]);
}

/// The model picks the one command there is, an everyday one that needs no word of the request.
fn picked(name: &str, shortcut: &str) -> (Vec<Action>, String) {
    let (mut r, _) = play(READY, &[picks(1)], Some(vec![command(name, shortcut)]));
    let got = r.go("use the usual one", at(0), screen(&["Crop"], "1"));
    assert!(asked(&r).contains("Command"), "it was on offer");
    (did(&got), r.planned())
}

#[test]
fn a_shortcut_goes_by_the_same_rule_as_a_button_of_that_name() {
    for (name, shortcut) in [
        ("Move to Trash", "cmd+delete"),
        ("Move to Trash", "cmd+shift+x"),
        ("Delete", "delete"),
        ("Delete \u{201c}a.txt\u{201d}", "cmd+shift+x"),
    ] {
        let (did, planned) = picked(name, shortcut);
        assert!(did.is_empty(), "{name}: {did:?}");
        assert_eq!(planned.lines().count(), 1, "{name}: the planner's turn");
    }
    // What a command is about is no part of its name.
    let (did, planned) = picked("Copy \u{201c}Send to Anna.txt\u{201d}", "cmd+c");
    assert_eq!((did, planned.as_str()), (key("cmd+c"), ""));
}

/// Commands that a word of the request brings: one by the rule for buttons, one only by the rule that asks the user.
#[test]
fn a_command_that_the_user_would_be_asked_about_is_not_pressed() {
    for (msg, name) in [
        ("sender and more", "Send"),
        ("transfers and more", "Transfer"),
    ] {
        let (mut r, _) = play(READY, &[picks(1)], Some(vec![command(name, "cmd+shift+x")]));
        let got = r.go(msg, at(0), screen(&["Crop"], "1"));
        assert!(asked(&r).contains(name), "it was on offer");
        assert!(did(&got).is_empty(), "{name}: {got:?}");
        assert_eq!(r.planned().lines().count(), 1);
    }
}

/// No list has every word; the key itself is vetted when it goes out, like the planner's.
#[test]
fn a_risky_key_asks_the_user_whatever_the_command_is_called() {
    let menu = Some(vec![command("Entfallen", "cmd+delete")]);
    let (mut r, _) = play(READY, &[picks(1)], menu);
    let got = r.go("entf\u{fc}hren and more", at(0), screen(&["Crop"], "1"));
    let Some(Input::Action { action, .. }) = got.first() else {
        panic!("{got:?}");
    };
    assert_eq!(action.action, key("cmd+delete")[0]);
    let policy = AppPolicy::default();
    let view = AppPolicyView {
        policy: &policy,
        own_pid: 1,
    };
    assert!(matches!(classify(action, None, &view), Risk::Confirm(_)));
}

/// In Preview half a turn is Rotate Right twice, then Save, and none of it shows among the controls.
#[test]
fn steps_that_change_nothing_go_on_until_one_is_repeated_three_times() {
    let menu = vec![command("Rotate Right", "cmd+r"), command("Save", "cmd+s")];
    let msg = "rotate the picture and save";
    let (turn, save) = ("cmd+r", "cmd+s");
    let steps = [turn, turn, save, turn, save, save, save];
    let answers = steps.map(|k| picks(if k == turn { 1 } else { 2 }));
    let (mut r, _) = play(READY, &answers, Some(menu));
    let s = screen(&["Crop"], "1");
    for (i, k) in steps.iter().enumerate() {
        assert_eq!(did(&r.go(msg, at(i as u32), s.clone())), key(k), "{i}");
    }
    assert_eq!(r.planned(), "");
    assert!(did(&r.go(msg, at(7), s)).is_empty());
    assert!(r.planned().contains("already done for this request"));
}

/// A field with the cursor, called `field`, in the app `bundle`; the model picks Return.
fn returns(bundle: &str, field: &str) -> (Vec<Action>, usize) {
    let (mut r, _) = play(READY, &[picks(2)], Some(Vec::new()));
    let mut s = files(true);
    s.app.bundle_id = bundle.to_string();
    s.nodes[3].title = field.to_string();
    let got = did(&r.go("use the usual one", at(0), s));
    assert!(asked(&r).contains(r#"\nC Command \"Return\" (return)\n"#));
    (got, r.planned().lines().count())
}

#[test]
fn return_is_the_planners_where_it_sends_a_message() {
    for (bundle, field) in [
        ("com.apple.MobileSMS", ""),
        ("com.tinyspeck.slackmacgap", ""),
        ("net.whatsapp.WhatsApp", ""),
        ("com.microsoft.teams2", ""),
        ("com.apple.mail", "Subject"),
        // A chat on a web page, whatever its language; and an app that is not known.
        ("org.mozilla.firefox", "\u{dc}zenet"),
        ("org.example.talk", "Message Anna"),
        ("org.example.talk", "Write a reply"),
    ] {
        assert_eq!(returns(bundle, field), (vec![], 1), "{bundle} {field}");
    }
    for bundle in [
        "com.apple.Notes",
        "com.apple.finder",
        "org.libreoffice.script",
        "com.apple.reminders",
        "com.apple.iCal",
    ] {
        assert_eq!(returns(bundle, ""), (key("return"), 0), "{bundle}");
    }
}

/// Atlas's own Return after the text of a search goes by the same apps; on a web page it stays.
#[test]
fn a_search_is_not_sent_in_an_app_for_messages() {
    for (bundle, sent) in [
        ("com.apple.MobileSMS", false),
        ("org.mozilla.firefox", true),
    ] {
        let msg = "search for plans";
        let write = r#""text": "plans""#.to_string();
        let answers = [picks(0), write, DONE.to_string()];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        let field = |value: Option<&str>| {
            let mut s = files(true);
            s.app.bundle_id = bundle.to_string();
            s.nodes[3].title = "Search".to_string();
            s.nodes[3].value = value.map(str::to_string);
            s
        };
        r.go(msg, at(0), field(None));
        let got = did(&r.go(msg, at(1), field(Some("plans"))));
        assert_eq!(got, if sent { key("return") } else { vec![] }, "{bundle}");
        assert_eq!(r.planned().is_empty(), sent, "{bundle}");
    }
}

/// The model picks the button Go, then says "1" with the certainty `p`, on a screen that shows `then`: whether that is
/// believed. If it is not, the planner has its turn.
fn believed(msg: &str, p: f64, then: &str) -> bool {
    let done = format!(r#""pick": "done", "p": {p}"#);
    let (mut r, _) = play(READY, &[picks(0), done], Some(Vec::new()));
    assert_eq!(
        did(&r.go(msg, at(0), screen(&["Go"], "45"))),
        [Action::Press]
    );
    r.go(msg, at(1), screen(&["Go"], then));
    r.planned().is_empty()
}

#[test]
fn the_model_is_believed_that_it_is_done_after_a_step() {
    // No step has a word of these.
    for msg in [
        "turn the photo clockwise and save",
        "sign Nadia up to the recipes",
        "add two pans to the basket",
    ] {
        assert!(believed(msg, 0.99, "x"), "{msg}");
        assert!(
            !believed(msg, 0.94, "x"),
            "less certain than for a step: {msg}"
        );
    }
    let (mut r, _) = play(READY, &[DONE.to_string()], Some(Vec::new()));
    r.go("turn the photo clockwise", at(0), screen(&["Go"], "x"));
    assert_eq!(r.planned().lines().count(), 1, "nothing was done");
}

/// What a program can see for itself. "45" was on the screen before the first step, which says nothing.
#[test]
fn a_number_or_a_quoted_text_that_was_never_there_is_not_done() {
    for (msg, then, done) in [
        ("set the timer to 45 minutes", "x", false),
        ("set the timer to 45 minutes", "145 minutes", false),
        ("set the timer to 45 minutes", "45 minutes", true),
        ("set the price to 1200", "1,200.00", true),
        ("set the alarm to 9:00 am", "09:00", true),
        ("set the alarm to 9:00 am", "10:00", false),
        ("set the alarm to 2 pm", "14:00", true),
        ("set the alarm to 14:30", "2:30 PM", true),
        ("set the alarm to 14:30", "2:45 PM", false),
        ("name the list \"Garden jobs\"", "Jobs", false),
        ("name the list \"Garden jobs\"", "My garden jobs", true),
        ("name the list \u{201c}Garden jobs\u{201d}", "Jobs", false),
    ] {
        assert_eq!(believed(msg, 0.99, then), done, "{msg}: {then}");
    }
    // The step itself counts too.
    let (mut r, _) = play(READY, &[picks(0), DONE.to_string()], Some(Vec::new()));
    let msg = "set 7 and \"Seven\"";
    r.go(msg, at(0), screen(&["7 Seven"], "1"));
    assert!(said_done(&r.go(msg, at(1), screen(&["x"], "2"))));
    assert_eq!(r.planned(), "");
}

/// Of the filter for one easy click only what the single steps do not see to is left.
#[test]
fn a_request_for_several_steps_reaches_a_model_that_knows_commands() {
    for msg in [
        "Open sunset.png and rotate it clockwise and save it.",
        "Put both Sun Hall and Pine Studio on hold, please.",
        "Add Tidy the shed to Home in Reminders without a time.",
        "Add Order the cake by 20 January to the end of Trip ideas.",
        "Move phone-list.txt from Archive back to Travel.",
        "Delete the event School play and then save everything",
        "Add Call Tom as the last line of bike-log.txt",
        "Insert the line Chill the wine in the middle of the note Packing list",
        "Type Amount into cell C1 at the top of hours.ods and save",
        "At the bottom of hours.ods, add a new last row",
        "Turn sail.png to the left by a quarter turn",
    ] {
        assert_eq!(unfit_with_commands(msg), None, "{msg}");
        assert!(unfit(msg).is_some(), "as before for the others: {msg}");
    }
    for (why, msg) in [
        ("question", "is 43 a prime number?"),
        ("words", "add her to my contacts"),
        ("words", "write one\ntwo"),
        ("words", "open the same note"),
        ("words", "save it if Anna agrees"),
        ("words", "copy all the files except notes.txt"),
        ("not", "open the note but do not save it"),
        ("knowledge", "write today's date into it"),
        ("eyes", "press the red button and then save it"),
        ("eyes", "click the last mail"),
        ("eyes", "press the button at the bottom of the page"),
        ("eyes", "line the text up on the right"),
        ("eyes", "turn on the left lamp"),
        ("eyes", "mark the cheapest item in the last row"),
        // Nothing of the step says so: the App Store calls it "Get", and here the button may have any name.
        ("deed", "install Slack"),
        ("deed", "press OK to delete the note"),
    ] {
        assert_eq!(unfit_with_commands(msg), Some(why), "{msg}");
    }
}

/// Asked about such requests on recorded screens, the model was right, or not sure, about as often as elsewhere
/// (1400 steps of runs it was not trained on, and 320 requests made up to mislead it).
#[test]
fn a_word_that_never_misled_the_model_does_not_keep_a_request_from_it() {
    for msg in [
        // A question that a request goes with.
        "how much is 3 nights at 89 euros? do it on the calculator",
        "open the page where I can add a printer",
        "Would you move contacts.csv onto the Desktop?",
        "Show Search in Podcasts. After that can you open the quick actions?",
        "Add up the payments in B8 so I can see what I earned.",
        // Words that tell which one is meant.
        "find where it says lighthouse in this document",
        "look up json in these docs",
        "Move lemon-tree.txt to the Desktop because that's where I'll see it",
        "Can you bring up the previous day's forecast?",
        // "not" for a place or a number, or about the user.
        "scones-recipe.txt should be on the Desktop, not in Documents",
        "B4 in swim-log.ods should be 46, not 36.",
        "Add a note about the gate so I don't knock on their door",
        "hide the Dock when I'm not using it",
        // Names of files and places, and what is written.
        "Open yellow-leaves.png and turn it upside down",
        "Write a new final line in story-ideas.txt: Check the tax letter. Save it afterwards.",
        "Create a note called Recipes that says Write a note for the neighbours",
        "open the guest list in this folder and add Maria at the end",
        "Open Popular Shows under News Commentary",
        "sort my shortcuts by last modified",
        "put Book the tickets at the bottom of Trip ideas",
        "Open meal-plans.txt, add Buy rice on a new line at the bottom, and save.",
        "how much space is left on this Mac? open the page that shows it",
        "hide the little page pictures on the left",
        "make the text size small",
        "Friday's weather as feels like",
        "put this whole line in capital letters",
        "add Tidy the shed to Home, no due date",
        "I want to send something back, open the answer about that",
    ] {
        assert_eq!(unfit_with_commands(msg), None, "{msg}");
        assert!(unfit(msg).is_some(), "as before for the others: {msg}");
    }
}

/// On the same screens it was sure of a wrong step for these, or would type words that are no text.
#[test]
fn a_word_that_misled_the_model_keeps_a_request_from_it() {
    for (why, msg) in [
        ("question", "what does my shopping note say?"),
        ("question", "what is still open on my list"),
        ("question", "how many reminders do I have?"),
        ("question", "can you tell me what is in this note?"),
        ("question", "can I share this note with someone?"),
        ("question", "where can I see the flagged ones?"),
        ("question", "remind me to buy milk"),
        ("words", "change it back to how it was"),
        ("words", "add it to the other list"),
        ("not", "don't show files as icons"),
        ("not", "write to Peter, but I don't want it to go out"),
        ("not", "make a list without numbers, not a checklist"),
        (
            "not",
            "make a folder called Trips, not here but in Documents",
        ),
        ("eyes", "tick off the red one"),
        ("eyes", "move the picture to the left"),
        ("eyes", "write 7 in the cell to the right of B2"),
        ("eyes", "open the link under the picture"),
        ("eyes", "make the last word bold"),
        ("eyes", "Play the latest episode of The Daily"),
        ("knowledge", "write a letter to my landlord"),
        ("knowledge", "open a new note and write a story about a cat"),
        ("knowledge", "add the date at the end"),
        ("knowledge", "answer Peter that Sunday is fine"),
        ("knowledge", "write something funny"),
        ("deed", "press OK to delete yellow-leaves.png"),
    ] {
        assert_eq!(unfit_with_commands(msg), Some(why), "{msg}");
    }
}

/// In Reminders, Shortcuts and System Settings one element never answers; the model was trained on such screens.
#[test]
fn a_screen_of_which_a_part_could_not_be_read_is_asked_about() {
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    let mut s = screen(&["Crop"], "1");
    s.complete = false;
    assert_eq!(did(&r.go("crop it", at(0), s)), [Action::Press]);
}

/// "called" is no deed, and Finder's New Folder is no button in a foreign language.
#[test]
fn a_name_that_is_given_does_not_make_every_button_a_deed() {
    for (msg, name) in [
        ("make a new folder called Garden", "New Folder"),
        ("add 5 followed by 7", "Plus"),
    ] {
        let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
        let got = r.go(msg, at(0), screen(&[name], "1"));
        assert_eq!(did(&got), [Action::Press], "{msg}");
    }
    let s = screen(&["L\u{f6}schen"], "1");
    is_the_planners(
        "show the deleted notes called Trip",
        s,
        vec![],
        "L\u{f6}schen",
    );
}

/// A dialog with these buttons over a list with a selected row.
fn dialog(buttons: &[&str], role: &str) -> Snapshot {
    let mut s = screen(buttons, "Are you sure?");
    for n in &mut s.nodes[2..] {
        n.role = role.to_string();
    }
    s.nodes[1].selected = true;
    s.nodes[1].role = "AXRow".to_string();
    s.nodes[1].actions = vec!["press".to_string()];
    s
}

/// `pick` is what the model answers: nothing goes out, and the planner has its turn.
fn is_the_planners(msg: &str, s: Snapshot, menu: Vec<Command>, name: &str) {
    let what = format!("{msg}: {name}");
    // The letter of the line with that name, from the question itself.
    let (mut r, _) = play(READY, &[picks(0)], Some(menu.clone()));
    r.go(msg, at(0), s.clone());
    let asked = asked(&r);
    assert!(!asked.is_empty(), "{what}: the model was asked");
    let line = asked
        .split("\\n")
        .skip(1)
        .position(|l| l.contains(&format!("\\\"{name}\\\"")));
    let line = line.unwrap_or_else(|| panic!("{what}: not on offer: {asked}"));
    let (mut r, _) = play(READY, &[picks(line)], Some(menu));
    let got = did(&r.go(msg, at(0), s));
    assert!(got.is_empty(), "{what}: {got:?}");
    assert_eq!(r.planned().lines().count(), 1, "{what}");
}

const DEED_REQUESTS: [(&str, &str); 6] = [
    ("delete the note and close it", "Delete"),
    ("move the file to the trash", "Move to Trash"),
    ("send the letter and close it", "Send"),
    ("pay the bill and close it", "Pay now"),
    ("order the basket and close it", "Place order"),
    ("go on and close it", "Install"),
];

#[test]
fn a_deed_is_the_planners_as_a_button_and_as_a_menu_item() {
    for (msg, name) in DEED_REQUESTS {
        for role in ["AXButton", "AXMenuItem"] {
            is_the_planners(msg, dialog(&[name, "Other"], role), vec![], name);
        }
    }
    // The name does not say it: the button of a question, or one in another language.
    for (msg, name) in [
        ("delete the note and close it", "OK"),
        ("delete the note and close it", "L\u{f6}schen"),
        ("delete the note and confirm", "Confirm"),
        ("delete the note, yes", "Yes"),
        ("pay the bill and continue", "Continue"),
    ] {
        is_the_planners(msg, dialog(&[name, "Other"], "AXButton"), vec![], name);
    }
    // A web page draws its buttons as it likes.
    let link = dialog(&["Order now", "Other"], "AXLink");
    is_the_planners("order the basket and close it", link, vec![], "Order now");
}

#[test]
fn a_deed_is_the_planners_as_a_shortcut() {
    for (msg, name) in DEED_REQUESTS {
        // A word of the request has to bring it onto the list.
        let msg = format!("{msg}, {name}");
        let msg = if name == "Install" {
            "installed fonts"
        } else {
            &msg
        };
        if unfit_with_commands(msg).is_none() {
            let menu = vec![command(name, "cmd+shift+x")];
            is_the_planners(msg, screen(&["Crop"], "1"), menu, name);
        }
    }
    // The key says it where the name does not.
    let menu = vec![command("Notiz entfernen", "delete")];
    is_the_planners("notiz weg", screen(&["Crop"], "1"), menu, "Notiz entfernen");
}

#[test]
fn a_deed_is_the_planners_as_return_on_the_default_button() {
    for (msg, name) in DEED_REQUESTS {
        is_the_planners(msg, dialog(&[name, "Other"], "AXButton"), vec![], "Return");
    }
    for (msg, buttons) in [
        // Nobody spoke of deleting, but Return does it.
        ("close the window", ["Delete", "Cancel"]),
        ("delete the note and close it", ["OK", "Cancel"]),
        (
            "delete the note and close it",
            ["L\u{f6}schen", "Abbrechen"],
        ),
    ] {
        is_the_planners(msg, dialog(&buttons, "AXButton"), vec![], "Return");
    }
    // Also when the dialog has a field with the cursor.
    let mut s = dialog(&["Cancel", "x"], "AXButton");
    s.nodes[3].role = "AXTextField".to_string();
    s.focus = Some(s.nodes[3].id);
    is_the_planners("delete the note and close it", s, vec![], "Return");
}

#[test]
fn return_goes_on_in_a_field_although_a_button_there_deletes() {
    // Calendar shows Delete beside the title, and a word of the text is no deed.
    for (msg, buttons) in [
        ("name the event Lunch and save it", ["Delete", "x"]),
        ("add Order the cake to the list", ["Other", "x"]),
        ("make a list called Work in Downloads", ["Cancel", "x"]),
    ] {
        let mut s = screen(&buttons, "1");
        s.nodes[3].role = "AXTextField".to_string();
        s.focus = Some(s.nodes[3].id);
        let (mut r, _) = play(READY, &[picks(2)], Some(Vec::new()));
        assert_eq!(did(&r.go(msg, at(0), s)), key("return"), "{msg}");
    }
}

#[test]
fn thirty_steps_are_done_the_same_button_again_too() {
    let answers = vec![picks(0); 31];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let msg = "press 1 and 1 and go on";
    for i in 0..30 {
        let s = screen(&["1"], &i.to_string());
        assert_eq!(did(&r.go(msg, at(i), s)), [Action::Press], "{i}");
    }
    assert!(did(&r.go(msg, at(30), screen(&["1"], "30"))).is_empty());
    assert_eq!(r.planned().lines().count(), 1);
}

#[test]
fn without_an_answer_of_the_menu_bar_it_is_the_planners_turn() {
    let (mut r, _) = play(READY, &[picks(0)], None);
    r.go(SAVE, at(0), screen(&["Crop"], "1"));
    assert_eq!((asked(&r).as_str(), r.planned().lines().count()), ("", 1));
}

/// "press Save" is one click: there was a question of its own for it, which such a model does as well without.
#[test]
fn a_single_click_is_asked_as_a_step_at_once() {
    let old = r#"{"ready": true, "steps": 0.95}"#;
    let limit = r#"{"ready": true, "commands": true}"#;
    for (ready, as_step) in [(READY, true), (old, false), (limit, false)] {
        let (mut r, _) = play(ready, &[picks(0), DONE.to_string()], Some(Vec::new()));
        let got = r.go("press Save", at(0), screen(&["Save"], "1"));
        let asked = asked(&r);
        let first = asked.lines().next().unwrap_or_default();
        assert_eq!(first.contains(r#""step""#), as_step, "{ready}: {asked}");
        if as_step {
            assert_eq!(did(&got), [Action::Press]);
            assert!(said_done(&r.go("press Save", at(1), screen(&["x"], "2"))));
            assert_eq!(r.planned(), "");
        }
    }
}

/// Words for what a text may be about are names here: nothing is typed.
#[test]
fn a_single_click_is_not_left_to_the_planner_for_its_name() {
    for (msg, name) in [("click Reply", "Reply"), ("open News", "News")] {
        let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
        let got = r.go(msg, at(0), screen(&[name], "1"));
        assert_eq!(did(&got), [Action::Press], "{msg}");
    }
    // As a part of more it may be the text to write.
    let msg = "open the note and write the news";
    assert_eq!(unfit_with_commands(msg), Some("knowledge"));
}

#[test]
fn a_model_without_commands_is_asked_as_before() {
    let old = r#"{"ready": true, "steps": 0.95}"#;
    let menu = Some(vec![command("Save", "cmd+s")]);
    let (mut r, reads) = play(old, &[picks(0)], menu);
    r.go(SAVE, at(0), screen(&["Crop"], "1"));
    assert!(!asked(&r).contains("Command"), "{}", asked(&r));
    assert!(reads.lock().unwrap().is_empty());
}

/// A file in a list of Finder is a field that holds its name.
fn files(focus: bool) -> Snapshot {
    let mut s = screen(&["Back", "x"], "1");
    s.app.bundle_id = "com.apple.finder".to_string();
    let n = &mut s.nodes[3];
    (n.role, n.title) = ("AXTextField".to_string(), String::new());
    n.value = Some("notes.txt".to_string());
    n.actions.clear();
    s.focus = focus.then_some(n.id);
    s
}

#[test]
fn a_field_that_holds_something_is_clicked_and_once_it_has_the_cursor_typed_into() {
    let msg = "name the file notes.txt plans.txt now";
    let write = r#""text": "plans.txt""#.to_string();
    let (mut r, _) = play(READY, &[picks(0), picks(0), write], Some(Vec::new()));
    assert_eq!(did(&r.go(msg, at(0), files(false))), [Action::Press]);
    let got = did(&r.go(msg, at(1), files(true)));
    assert_eq!(got, [Action::TypeText("plans.txt".to_string())]);
    assert!(asked(&r).contains(r#"A AXTextField \"notes.txt\" = notes.txt\nB AXButton"#));
}

#[test]
fn a_search_is_sent_and_then_the_model_is_asked_once_more() {
    let msg = "search for plans";
    let field = |value: &str, text: &str| {
        let mut s = files(true);
        s.nodes[1].title = text.to_string();
        s.nodes[3].title = "Search".to_string();
        s.nodes[3].value = (!value.is_empty()).then(|| value.to_string());
        s
    };
    let write = r#""text": "plans""#.to_string();
    let answers = [picks(0), write, DONE.to_string(), DONE.to_string()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    let typed = [Action::TypeText("plans".to_string())];
    assert_eq!(did(&r.go(msg, at(0), field("", "1"))), typed);
    let got = did(&r.go(msg, at(1), field("plans", "2")));
    assert_eq!(got, key("return"));
    assert!(said_done(&r.go(msg, at(2), field("plans", "3"))));
    assert!(asked(&r)
        .lines()
        .last()
        .unwrap()
        .contains("; pressed Return"));
    assert_eq!(r.planned(), "");
}

#[test]
fn an_open_menu_offers_its_entries_and_escape_and_the_menu_bar_is_not_read() {
    let reads = Cell::new(0);
    let mut s = screen(&["x"], "1");
    (s.nodes[2].role, s.nodes[2].title) = ("AXMenuItem".into(), "Rename".into());
    let (offer, keyboard) = choices(controls(&s), &s.nodes, "save", || {
        reads.set(reads.get() + 1);
        None
    })
    .unwrap();
    assert_eq!(offer.len(), 1);
    assert_eq!(keyboard, [command("Escape", "escape")]);
    assert_eq!(reads.get(), 0);
}

// ---- after a step of the planner ------------------------------------------------------------------

/// `play` with a planner that writes `says[i]` in its i-th turn.
fn led(says: &[&str], answers: &[String], menu: Vec<Command>) -> Rig {
    led_seeing(says, answers, menu, None)
}

fn led_seeing(
    says: &[&str],
    answers: &[String],
    menu: Vec<Command>,
    capturer: Option<Arc<dyn Capturer>>,
) -> Rig {
    led_as(READY, says, answers, menu, capturer)
}

/// The same for a model that says `ready`.
pub(super) fn led_as(
    ready: &str,
    says: &[&str],
    answers: &[String],
    menu: Vec<Command>,
    capturer: Option<Arc<dyn Capturer>>,
) -> Rig {
    let (r, _) = play_seeing(ready, answers, Some(menu), capturer);
    let dir = r.dir.path();
    for (i, lines) in says.iter().enumerate() {
        let delta = serde_json::json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":lines}}});
        let result = serde_json::json!({"type":"result","subtype":"success","is_error":false,"result":lines});
        std::fs::write(
            dir.join(format!("says{}", i + 1)),
            format!("{delta}\n{result}\n"),
        )
        .unwrap();
    }
    std::fs::remove_file(dir.join("claude")).unwrap();
    super::process_tests::fake_program(
        &dir.join("claude"),
        &format!(
            "#!/bin/sh\ncd '{}'\nwhile read -r l; do printf '%s\\n' \"$l\" >> planned\ncat \"says$(($(wc -l < planned)))\"\ndone\n",
            dir.display()
        ),
    );
    r
}

/// What the hand was asked, what it leaned to, and what the planner then took (of a handover only the
/// reason was in the log).
#[test]
fn a_trace_has_the_question_the_leanings_and_what_the_planner_took() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().as_os_str().to_owned();
    let trace = Trace::of(true, Some(folder));
    let answers = [
        r#""pick": 0, "p": 0.99, "top": [[0, 0.99], ["done", 0.006], ["planner", 0.004]]"#
            .to_string(),
        r#""pick": "planner", "p": 0.97, "top": [["planner", 0.97], [1, 0.02]]"#.to_string(),
    ];
    for traced in [true, false] {
        let with = if traced {
            trace.clone()
        } else {
            Trace::default()
        };
        TRACE.with(|t| *t.borrow_mut() = with);
        let mut r = led(&["click @2", "done"], &answers, Vec::new());
        r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
        r.go(TWO, at(1), screen(&["Crop", "Save"], "2"));
        TRACE.with(|t| *t.borrow_mut() = Trace::default());
        assert_eq!(asked(&r).contains(r#""top":5"#), traced, "{}", asked(&r));
    }
    trace.flush();
    let text = std::fs::read_to_string(out.path().join("1.jsonl")).unwrap();
    let got: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(got.len(), 3, "{text}");
    let (first, over, planner) = (&got[0], &got[1], &got[2]);
    let json = |v: &str| serde_json::from_str::<serde_json::Value>(v).unwrap();
    assert_eq!(
        (&first["kind"], &first["what"]),
        (&json("\"ask\""), &json("\"step\""))
    );
    assert_eq!(
        (&first["step"], &first["outcome"]),
        (&json("1"), &json("\"did\""))
    );
    assert!(first["question"].as_str().unwrap().contains("B AXButton"));
    assert_eq!(
        first["letters"],
        json(r#"[["A", "AXButton", "Crop"], ["B", "AXButton", "Save"]]"#)
    );
    assert_eq!(first["controls"], 2);
    assert_eq!(
        first["top"],
        json(r#"[["A", 0.99], ["1", 0.006], ["0", 0.004]]"#)
    );
    assert_eq!(first["sure"], 0.95);
    assert_eq!(
        (&over["outcome"], &over["why"], &over["step"]),
        (&json("\"planner\""), &json("\"not for me\""), &json("2"))
    );
    assert_eq!(over["top"], json(r#"[["0", 0.97], ["B", 0.02]]"#));
    assert_eq!(planner["kind"], "planner");
    assert_eq!(planner["raw"], json(r#"["click @2"]"#));
    let want = r#"[{"cmd": "click", "role": "AXButton", "name": "Save", "letter": "B"}]"#;
    assert_eq!(planner["did"], json(want));
}

/// Of two questions about one step (`steps::ASK_TWICE`) the trace has the first one, whose letters it lists.
#[test]
fn a_trace_of_a_step_that_was_asked_for_twice_has_the_first_question() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().as_os_str().to_owned();
    let trace = Trace::of(true, Some(folder));
    TRACE.with(|t| *t.borrow_mut() = trace.clone());
    let second = r#""pick": 1, "p": 0.96, "top": [[1, 0.96]]"#.to_string();
    let first = r#""pick": 0, "p": 0.99, "top": [[0, 0.99]]"#.to_string();
    let (mut r, _) = play(READY, &[first, second], Some(Vec::new()));
    super::turns_tests::both_are_scripted(&r);
    let got = r.go("use the usual one", at(0), screen(&["Crop", "Bold"], "1"));
    TRACE.with(|t| *t.borrow_mut() = Trace::default());
    assert_eq!(did(&got), [Action::Press]);
    assert_eq!(asked(&r).lines().count(), 2);
    trace.flush();
    let text = std::fs::read_to_string(out.path().join("1.jsonl")).unwrap();
    let step: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    let question = step["question"].as_str().unwrap();
    assert!(question.contains("A AXButton \"Crop\"\nB"), "{question}");
    assert_eq!(step["top"], serde_json::json!([["A", 0.99]]));
    assert_eq!(
        (&step["p"], &step["outcome"]),
        (&0.99.into(), &"did".into())
    );
}

/// The model was still thinking when the turn was cancelled: its question is not the one of the next turn, which has
/// other letters.
#[test]
fn a_trace_has_no_question_of_a_turn_that_was_cancelled() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().as_os_str().to_owned();
    let trace = Trace::of(true, Some(folder));
    TRACE.with(|t| *t.borrow_mut() = trace.clone());
    let (mut r, _) = play(READY, &[], Some(Vec::new()));
    TRACE.with(|t| *t.borrow_mut() = Trace::default());
    r.port.start(PlannerRequest {
        msg: TWO.to_string(),
        model: PlannerModel::Haiku,
        epoch: Epoch(1),
        snapshot: screen(&["Crop", "Save"], "1"),
        turn: at(0),
    });
    let end = Instant::now() + Duration::from_secs(20);
    while asked(&r).is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    r.port.cancel();
    assert!(r.rx.recv_timeout(Duration::from_millis(500)).is_err());
    r.go(TWO, at(0), screen(&["Bold", "Save"], "2"));
    trace.flush();
    let text = std::fs::read_to_string(out.path().join("1.jsonl")).unwrap();
    let step: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(step["letters"][0][2], "Bold", "{text}");
    let question = step["question"].as_str().unwrap();
    assert!(question.contains("A AXButton \"Bold\""), "{question}");
}

/// The model is not sure.
pub(super) fn unsure() -> String {
    r#""pick": 0, "p": 0.4"#.to_string()
}

/// The "done so far" of every question.
pub(super) fn so_far(r: &Rig) -> Vec<String> {
    let after = |l: &str| {
        Some(
            l.split("Done so far: ")
                .nth(1)?
                .split("\\n")
                .next()?
                .replace("\\\"", "\""),
        )
    };
    asked(r).lines().filter_map(after).collect()
}

pub(super) const TWO: &str = "crop it and save the picture";

#[test]
fn after_a_step_of_the_planner_the_model_goes_on_and_the_planner_is_told_only_that() {
    let answers = [unsure(), picks(1), unsure()];
    let mut r = led(&["click @1", "done"], &answers, Vec::new());
    let at_first = r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
    assert_eq!(did(&at_first), [Action::Press], "the planner's");
    let then = r.go(TWO, at(1), screen(&["Crop", "Save"], "2"));
    assert_eq!(did(&then), [Action::Press], "the model's");
    assert_eq!(r.planned().lines().count(), 1, "the planner was not asked");
    r.go(TWO, at(2), screen(&["Crop", "Save"], "3"));
    assert_eq!(
        so_far(&r),
        [
            "nothing",
            "clicked AXButton \"Crop\"",
            "clicked AXButton \"Crop\"; clicked AXButton \"Save\"",
        ]
    );
    let planned = r.planned();
    let second = planned.lines().nth(1).unwrap();
    let at = second.find("already done for this request:").unwrap();
    let line: String = second[at..].chars().take(120).collect();
    assert!(line.contains("Save") && !line.contains("Crop"), "{line}");
}

#[test]
fn done_after_a_step_of_the_planner_is_the_planners_to_say() {
    let answers = [unsure(), DONE.to_string(), DONE.to_string()];
    let mut r = led(&["click @1", "click @2", "done"], &answers, Vec::new());
    r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
    let got = r.go(TWO, at(1), screen(&["Crop", "Save"], "2"));
    assert_eq!(did(&got), [Action::Press], "the planner went on: {got:?}");
    assert!(said_done(&r.go(TWO, at(2), screen(&["Crop", "Save"], "3"))));
    assert_eq!(r.planned().lines().count(), 3);
}

/// It would answer the same.
#[test]
fn on_the_screen_it_has_seen_the_model_is_not_asked_again() {
    let mut r = led(
        &["click @1", "wait 100", "done"],
        &[unsure(), unsure()],
        Vec::new(),
    );
    r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
    r.go(TWO, at(1), screen(&["Crop", "Save"], "1"));
    assert_eq!(asked(&r).lines().count(), 1);
    r.go(TWO, at(2), screen(&["Crop", "Save"], "2"));
    assert_eq!(asked(&r).lines().count(), 2);
}

#[test]
fn a_step_of_the_planner_that_did_not_go_out_is_not_told_as_done() {
    // Without the receipts nobody can say which: then the model is not asked any more.
    for (first, sent, want) in [
        ("click @1", Some(Vec::new()), vec!["nothing", "nothing"]),
        ("click @1\nclick @2", None, vec!["nothing"]),
    ] {
        let halted = TurnInfo {
            halted: true,
            sent,
            ..at(1)
        };
        let mut r = led(
            &[first, "wait 100", "done"],
            &[unsure(), unsure()],
            Vec::new(),
        );
        r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
        r.go(TWO, halted, screen(&["Crop", "Save"], "2"));
        assert_eq!(
            so_far(&r),
            ["nothing"],
            "{first}: the planner looks at what went wrong"
        );
        r.go(TWO, at(2), screen(&["Crop", "Save"], "3"));
        assert_eq!(so_far(&r), want, "{first}");
    }
}

/// With a step missing in "done so far" the model was sure of a wrong step, often that very one, in 317 of 1000
/// questions.
#[test]
fn after_a_step_that_cannot_be_told_the_model_is_not_asked_any_more() {
    let mut r = led(
        &["key shift+return", "click @1", "done"],
        &[unsure(), picks(0), picks(0)],
        Vec::new(),
    );
    r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
    r.go(TWO, at(1), screen(&["Crop", "Save"], "2"));
    r.go(TWO, at(2), screen(&["Crop", "Save"], "3"));
    assert_eq!(asked(&r).lines().count(), 1);
    assert_eq!(r.planned().lines().count(), 3);
}

#[test]
fn no_step_is_made_a_second_time_after_the_planner() {
    let mut r = led(&["click @1", "done"], &[unsure(), picks(0)], Vec::new());
    r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
    let got = r.go(TWO, at(1), screen(&["Crop", "Save"], "2"));
    assert!(did(&got).is_empty(), "{got:?}");
    assert_eq!(
        (asked(&r).lines().count(), r.planned().lines().count()),
        (2, 2)
    );
}

#[test]
fn a_planner_that_is_asked_whether_it_is_done_is_not_forestalled() {
    let mut r = led(&["click @1", "done"], &[unsure(), picks(1)], Vec::new());
    r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
    let asked_if_done = TurnInfo {
        asked_if_done: true,
        ..at(1)
    };
    assert!(said_done(&r.go(
        TWO,
        asked_if_done,
        screen(&["Crop", "Save"], "2")
    )));
    assert_eq!(asked(&r).lines().count(), 1);
}

/// The planner's commands in the words of the training.
#[test]
fn the_planners_steps_are_told_as_in_the_training() {
    let field = |s: &mut Snapshot| {
        (s.nodes[2].role, s.nodes[2].title) = ("AXTextField".into(), "Search".into());
        s.focus = Some(s.nodes[2].id);
    };
    let menu = vec![command("Save", "cmd+s"), command("Rotate Left", "cmd+l")];
    for (msg, lines, want) in [
        (
            TWO,
            "type @1 \"plans\"",
            "typed 'plans' into AXTextField \"Search\"",
        ),
        (
            TWO,
            "type \"plans\"",
            "typed 'plans' into AXTextField \"Search\"",
        ),
        (
            TWO,
            "replace @1 \"plans\"",
            "typed 'plans' into AXTextField \"Search\"",
        ),
        (TWO, "key cmd+s", "used \"Save\" (cmd+s)"),
        (TWO, "key return", "used \"Return\" (return)"),
        (TWO, "key enter", "used \"Return\" (return)"),
        (TWO, "key escape", "used \"Escape\" (escape)"),
        (
            TWO,
            "menu \"Tools\" > \"Rotate Left\"",
            "used \"Rotate Left\" (cmd+l)",
        ),
        (
            TWO,
            "menu \"Tools\" > \"Sharpen\"",
            "clicked AXMenuItem \"Sharpen\"",
        ),
        (
            TWO,
            "click @1\nclick @2",
            "clicked AXTextField \"Search\"; clicked AXButton \"Save\"",
        ),
        (
            "search for plans",
            "type \"plans\"\nkey return",
            "typed 'plans' into AXTextField \"Search\"; pressed Return",
        ),
        // Another app or another part of the page is seen on the screen.
        (TWO, "open \"Notes\"", "nothing"),
        (TWO, "scroll down", "nothing"),
    ] {
        let mut r = led(&[lines, "done"], &[unsure(), unsure()], menu.clone());
        let mut s = screen(&["x", "Save"], "1");
        field(&mut s);
        r.go(msg, at(0), s);
        let mut s = screen(&["x", "Save"], "2");
        field(&mut s);
        r.go(msg, at(1), s);
        assert_eq!(so_far(&r), ["nothing", want], "{lines}");
    }
}

/// The planner may click a text in a row or the row itself, where the model has one letter for both, and a thing
/// that takes no press.
#[test]
fn a_click_of_the_planner_beside_the_controls_is_told_too() {
    let list = |text: &str| {
        let mut s = screen(&["x", "Kite"], text);
        let mut row = s.nodes[2].clone();
        (row.id, row.role) = (NodeId(4), "AXRow".to_string());
        row.title = String::new();
        row.actions.clear();
        row.children = vec![NodeId(5)];
        let mut name = s.nodes[2].clone();
        (name.id, name.role) = (NodeId(5), "AXStaticText".to_string());
        (name.title, name.parent) = ("Fitness".to_string(), Some(NodeId(4)));
        name.actions.clear();
        s.nodes[0].frame = None;
        name.frame = Some(Rect {
            x: 0.0,
            y: 0.0,
            w: 50.0,
            h: 10.0,
        });
        (s.nodes[3].role, s.nodes[3].actions) = ("AXImage".to_string(), Vec::new());
        s.nodes[0].children.push(NodeId(4));
        s.nodes.extend([row, name]);
        s
    };
    for (node, want) in [
        (4, "clicked AXRow \"Fitness\""),
        (5, "clicked AXRow \"Fitness\""),
        (3, "clicked AXImage \"Kite\""),
    ] {
        let mut steps = Steps::new(true);
        let click = [Cmd::Click(Ref(1))];
        steps.follow(TWO, &list("1"), &click, |_| Some(NodeId(node)), None);
        assert_eq!(steps.told(), [want]);
    }
    // Not what may be a password.
    let mut s = list("1");
    s.nodes[3].role = "AXSecureTextField".to_string();
    let mut steps = Steps::new(true);
    let click = [Cmd::Click(Ref(1))];
    steps.follow(TWO, &s, &click, |_| Some(NodeId(3)), None);
    assert!(steps.told().is_empty());
}

/// Finder opens a file with a double click, the recordings with a click and cmd+o.
#[test]
fn a_double_click_in_finder_is_told_as_open() {
    let mut r = led(
        &["doubleclick @1", "done"],
        &[unsure(), unsure()],
        Vec::new(),
    );
    let mut now = files(false);
    for n in &mut now.nodes {
        n.frame = Some(Rect {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 20.0,
        });
    }
    r.go("open it and save it", at(0), now);
    let mut then = files(false);
    then.nodes[1].title = "2".to_string();
    r.go("open it and save it", at(1), then);
    let told = so_far(&r);
    assert!(told[1].ends_with("; used \"Open\" (cmd+o)"), "{told:?}");
}

/// The smallest control under the point: a button in a row, not the row.
#[test]
fn a_click_on_a_point_is_a_click_on_the_control_there() {
    let mut s = screen(&["Row", "Delete"], "1");
    let at = |x, w| {
        Some(Rect {
            x,
            y: 0.0,
            w,
            h: 10.0,
        })
    };
    (s.nodes[2].frame, s.nodes[3].frame) = (at(0.0, 100.0), at(80.0, 10.0));
    assert_eq!(under(&s, 85.0, 5.0), Some(s.nodes[3].id));
    assert_eq!(under(&s, 5.0, 5.0), Some(s.nodes[2].id));
    assert_eq!(under(&s, 5.0, 50.0), None);
}

// ---- Seen live in 63 tasks: the thread was lost or the end left to the planner -------

/// Which commands went out is known: those are told, one that did not need not have words, and nothing is lost.
#[test]
fn of_a_turn_that_stopped_only_what_went_out_is_told() {
    let (crop, save) = ("clicked AXButton \"Crop\"", "clicked AXButton \"Save\"");
    let both = &format!("{crop}; {save}");
    for (lines, sent, want) in [
        ("click @1\nclick @2\nkey shift+return", 0, "nothing"),
        ("click @1\nclick @2\nkey shift+return", 1, crop),
        ("click @1\nclick @2\nkey shift+return", 2, both),
        ("key shift+return", 0, "nothing"),
    ] {
        let answers = [unsure(), unsure()];
        let mut r = led(&[lines, "wait 100", "done"], &answers, Vec::new());
        r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
        let halted = TurnInfo {
            halted: true,
            unverified: true,
            sent: Some(vec![true; sent]),
            ..at(1)
        };
        r.go(TWO, halted, screen(&["Crop", "Save"], "2"));
        r.go(TWO, at(2), screen(&["Crop", "Save"], "3"));
        assert_eq!(so_far(&r), ["nothing", want], "{lines} {sent}");
    }
    // What went out and has no words stays a reason to stop.
    let mut r = led(
        &["key shift+return\nclick @1", "wait 100", "done"],
        &[unsure(), unsure()],
        Vec::new(),
    );
    r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
    let halted = TurnInfo {
        halted: true,
        sent: Some(vec![true]),
        ..at(1)
    };
    r.go(TWO, halted, screen(&["Crop", "Save"], "2"));
    r.go(TWO, at(2), screen(&["Crop", "Save"], "3"));
    assert_eq!(so_far(&r), ["nothing"]);
}

const FRAME: Rect = Rect {
    x: 40.0,
    y: 10.0,
    w: 20.0,
    h: 10.0,
};

/// A page chosen and a filter filled in, in a tool bar behind a long list: `now` is what the planner clicked on.
fn told_by(cmds: &[Cmd], now: &Snapshot) -> Vec<String> {
    let mut long = screen(&["x"], "1");
    (long.complete, long.cut) = (false, true);
    told_after(&long, cmds, now)
}

fn told_after(long: &Snapshot, cmds: &[Cmd], now: &Snapshot) -> Vec<String> {
    let mut steps = Steps::new(true);
    let all = vec![command("Select All", "cmd+a"), command("Find", "cmd+f")];
    let mut menu: MenuReader = Box::new(move |_, _| Some(all.clone()));
    let none = |_: &Target| None;
    steps.follow(TWO, long, cmds, none, Some(&mut menu));
    assert!(steps.told().is_empty(), "nothing is known yet");
    steps.settle(&at(1), now);
    steps.told().to_vec()
}

fn click(x: f64) -> Cmd {
    Cmd::ClickPx {
        x,
        y: 15.0,
        button: MouseButton::Left,
        count: 1,
    }
}

#[test]
fn a_click_on_what_was_not_read_is_told_once_the_next_screen_shows_what_it_was() {
    let bar = |role: &str, value: &str, focus: bool| {
        let mut s = screen(&["Page", "x"], "2");
        let n = &mut s.nodes[2];
        (n.role, n.frame) = (role.to_string(), Some(FRAME));
        n.value = Some(value.to_string());
        if role == "AXTextField" {
            n.title.clear();
        }
        s.focus = focus.then_some(s.nodes[2].id);
        s
    };
    let page = |value| bar("AXRadioButton", value, false);
    let radio = "clicked AXRadioButton \"Page\"";
    assert_eq!(told_by(&[click(45.0)], &page("1")), [radio]);
    assert!(told_by(&[click(45.0)], &page("0")).is_empty(), "it is off");
    assert!(told_by(&[click(90.0)], &page("1")).is_empty(), "beside it");
    let button = bar("AXButton", "", false);
    assert!(
        told_by(&[click(45.0)], &button).is_empty(),
        "nothing says that it was there before"
    );
    // A field is told without its text, which may be the one that was typed.
    let field = |focus| bar("AXTextField", "plans", focus);
    let select = || Cmd::Key(combo("cmd+a").unwrap());
    let write = || Cmd::Type(None, "plans".to_string());
    assert_eq!(
        told_by(&[click(45.0), select(), write()], &field(true)),
        [
            "clicked AXTextField \"\"",
            "used \"Select All\" (cmd+a)",
            "typed 'plans' into AXTextField \"\"",
        ]
    );
    assert!(told_by(&[click(45.0), write()], &field(false)).is_empty());
}

/// What is at that point of the next screen was there before, and nothing else came of the click.
#[test]
fn a_click_is_not_told_by_a_screen_that_something_else_led_to() {
    let mut long = screen(&["x"], "1");
    (long.complete, long.cut) = (false, true);
    // A page, and a field beside it.
    let mut now = screen(&["Page", "Filter"], "2");
    (now.nodes[2].role, now.nodes[2].frame) = ("AXRadioButton".to_string(), Some(FRAME));
    now.nodes[2].value = Some("1".to_string());
    now.nodes[3].role = "AXTextField".to_string();
    now.nodes[3].frame = Some(Rect { x: 80.0, ..FRAME });
    now.nodes[3].value = Some("my plans".to_string());
    now.focus = Some(now.nodes[3].id);
    let (page, field) = (
        "clicked AXRadioButton \"Page\"",
        "clicked AXTextField \"Filter\"",
    );
    let write = |text: &str| Cmd::Type(None, text.to_string());
    let told = |cmds: &[Cmd]| told_after(&long, cmds, &now);
    assert_eq!(told(&[click(45.0)]), [page]);
    let select = || Cmd::Key(combo("cmd+a").unwrap());
    assert_eq!(told(&[click(85.0), select(), write("plans")])[0], field);
    // Another click may have led to that page.
    assert!(told(&[click(45.0), click(85.0), select()]).is_empty());

    let other = [click(85.0), select(), write("Anna")];
    assert!(told(&other).is_empty(), "not in it");
    assert!(told(&[click(45.0), click(45.0)]).is_empty(), "another page");
    for then in [
        Cmd::Open("Notes".into()),
        Cmd::Key(combo("cmd+f").unwrap()),
        Cmd::Menu(vec!["File".into(), "New".into()]),
    ] {
        let cmds = [click(85.0), select(), then.clone()];
        assert!(told(&cmds).is_empty(), "{then:?}");
        assert!(told(&[then.clone(), write("my plans"), then]).is_empty());
    }
    // Nor what a button that was known led to.
    let mut steps = Steps::new(true);
    let button = long.nodes[2].id;
    let known = |t: &Target| matches!(t, Target::Px(x, _) if *x > 70.0).then_some(button);
    steps.follow(TWO, &long, &[click(45.0), click(85.0)], known, None);
    steps.settle(&at(1), &now);
    assert!(steps.told().is_empty(), "{:?}", steps.told());
    // Everything was read, and nothing was there.
    let whole = screen(&["x"], "1");
    assert!(told_after(&whole, &[click(45.0)], &now).is_empty());
    // Another app came to the front.
    now.app.pid += 1;
    assert!(told_after(&long, &[click(45.0)], &now).is_empty());
}

/// A click on a note opens its text, with the cursor in it, where the note was. Who selects all right after the click
/// clicked into the text.
#[test]
fn a_click_that_opened_an_editor_is_not_told_as_a_click_into_it() {
    let mut now = screen(&["Body", "x"], "2");
    (now.nodes[2].role, now.nodes[2].frame) = ("AXTextArea".to_string(), Some(FRAME));
    now.nodes[2].value = Some("plans".to_string());
    now.focus = Some(now.nodes[2].id);
    let select = || Cmd::Key(combo("cmd+a").unwrap());
    let write = || Cmd::Type(None, "plans".to_string());
    for cmds in [
        vec![click(45.0)],
        vec![click(45.0), write()],
        vec![click(45.0), write(), select()],
        // The first one closed a tip.
        vec![click(45.0), click(45.0), select()],
    ] {
        assert!(told_by(&cmds, &now).is_empty(), "{cmds:?}");
    }
    assert_eq!(told_by(&[click(45.0), select(), write()], &now).len(), 3);
}

/// There an arrow may bring back what was sent before.
#[test]
fn in_an_app_for_messages_every_key_counts() {
    let answers = [unsure(), unsure()];
    let mut r = led(&["key up\ntype \"plans\"", "done"], &answers, Vec::new());
    for i in 0..2 {
        let mut s = screen(&["Body", "x"], &i.to_string());
        s.app.bundle_id = "com.tinyspeck.slackmacgap".to_string();
        s.nodes[2].role = "AXTextArea".to_string();
        s.focus = Some(s.nodes[2].id);
        r.go(TWO, at(i), s);
    }
    assert_eq!(so_far(&r), ["nothing"]);
}

/// The planner's click was not seen to work, the one that waited for the next screen was.
#[test]
fn a_click_that_worked_does_not_make_up_for_the_one_before_it() {
    let sure = r#""pick": "done", "p": 1.0"#.to_string();
    for (unverified, over) in [(false, true), (true, false)] {
        let answers = [unsure(), sure.clone()];
        let says = ["click @1\nthen click \"Export\"", "done"];
        let mut r = led(&says, &answers, Vec::new());
        r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
        let turn = TurnInfo {
            unverified,
            ..at(1)
        };
        let got = r.go(TWO, turn, screen(&["Export"], "2"));
        assert_eq!(did(&got), [Action::Press], "the one that waited");
        r.go(TWO, at(2), screen(&["Crop", "Save"], "3"));
        assert_eq!(asked(&r).lines().count(), 2);
        assert_eq!(r.planned().lines().count() == 1, over, "{unverified}");
    }
}

/// Such a text goes to the next text box (`vet`), or nowhere.
#[test]
fn a_text_is_told_only_as_typed_into_a_field() {
    let mut now = screen(&["Save", "Name"], "1");
    now.focus = Some(now.nodes[2].id);
    let write = |at| Cmd::Type(at, "plans".to_string());
    let button = now.nodes[2].id;
    for cmd in [write(None), write(Some(Ref(1)))] {
        let mut steps = Steps::new(true);
        steps.follow(TWO, &now, &[cmd], |_| Some(button), None);
        assert!(steps.told().is_empty(), "{:?}", steps.told());
    }
}

struct Picture;

impl Capturer for Picture {
    fn capture(&self, _pid: Option<i32>) -> Result<Shot, CaptureError> {
        Ok(Shot {
            jpeg: vec![0xff, 0xd8],
            bare: None,
            px_w: 400,
            px_h: 200,
            origin_x: 5.0,
            origin_y: 0.0,
            scale: 2.0,
            window: None,
            cropped: false,
            capture_ms: 1,
            encode_ms: 1,
        })
    }
}

/// The planner names pixels of its picture, the next screen has points.
#[test]
fn a_click_on_pixels_is_looked_for_at_that_point_of_the_next_screen() {
    let mut long = screen(&["x"], "1");
    (long.complete, long.cut) = (false, true);
    let mut page = screen(&["Page", "x"], "2");
    let n = &mut page.nodes[2];
    (n.role, n.frame) = ("AXRadioButton".to_string(), Some(FRAME));
    n.value = Some("1".to_string());
    let see = Some(Arc::new(Picture) as Arc<dyn Capturer>);
    let mut r = led_seeing(&["click 80 30", "done"], &[unsure()], Vec::new(), see);
    assert_eq!(did(&r.go(TWO, at(0), long)).len(), 1);
    r.go(TWO, at(1), page);
    assert_eq!(so_far(&r), ["clicked AXRadioButton \"Page\""]);
}

/// A shortcut opened a field: the one that has the cursor and holds just that text.
#[test]
fn a_text_typed_into_an_unknown_field_is_told_once_that_field_is_seen() {
    let find = || Cmd::Key(combo("cmd+f").unwrap());
    let write = || Cmd::Type(None, "plans".to_string());
    let field = |value: &str| {
        let mut s = screen(&["Search", "x"], "2");
        s.nodes[2].role = "AXTextField".to_string();
        s.nodes[2].value = Some(value.to_string());
        s.focus = Some(s.nodes[2].id);
        s
    };
    assert_eq!(
        told_by(&[find(), write()], &field("plans")),
        [
            "used \"Find\" (cmd+f)",
            "typed 'plans' into AXTextField \"Search\"",
        ]
    );
    // The text around the cursor may have had that word before.
    assert!(told_by(&[find(), write()], &field("my plans")).is_empty());
}

/// The model never sees where in a text the cursor is, and has no letter for such a key.
#[test]
fn a_key_that_only_moves_the_cursor_in_a_text_is_no_step() {
    let typed = "typed 'plans' into AXTextArea \"Body\"";
    for (role, press, want) in [
        ("AXTextArea", "key cmd+down", vec!["nothing", typed]),
        ("AXTextArea", "key end x2", vec!["nothing", typed]),
        // There it may choose a suggestion or go to the next cell.
        ("AXTextField", "key down", vec!["nothing"]),
        ("AXTextArea", "key f5", vec!["nothing"]),
        // It selects, and goes to another desktop.
        ("AXTextArea", "key shift+down", vec!["nothing"]),
        ("AXTextArea", "key ctrl+left x2", vec!["nothing"]),
        ("AXTextArea", "key cmd+alt+right", vec!["nothing"]),
    ] {
        let says = format!("{press}\ntype \"plans\"");
        let answers = [unsure(), unsure()];
        let mut r = led(&[&says, "done"], &answers, Vec::new());
        for i in 0..2 {
            let mut s = screen(&["Body", "Save"], &i.to_string());
            s.nodes[2].role = role.to_string();
            s.focus = Some(s.nodes[2].id);
            r.go(TWO, at(i), s);
        }
        assert_eq!(so_far(&r), want, "{role} {press}");
    }
}

/// The planner writes `says` first, then the model says "1" with the certainty `p`: whether that ends the task.
fn ends(msg: &str, says: &str, p: f64, turn: TurnInfo) -> bool {
    let answers = [unsure(), format!(r#""pick": "done", "p": {p}"#)];
    let mut r = led(&[says, "done"], &answers, vec![command("Save", "cmd+s")]);
    let field = |text: &str| {
        let mut s = screen(&["Search", "Save"], text);
        s.nodes[2].role = "AXTextField".to_string();
        s.focus = Some(s.nodes[2].id);
        s
    };
    r.go(msg, at(0), field("1"));
    assert!(said_done(&r.go(msg, turn, field("2"))));
    assert_eq!(asked(&r).lines().count(), 2, "{says}");
    r.planned().lines().count() == 1
}

/// "search for soup and open the tomato one": after the search the model said that all is done.
#[test]
fn a_part_of_the_task_that_nothing_has_a_word_of_is_not_done() {
    let soup = "search for soup and open the tomato one";
    let page = |title: &str, heading: &str, field: &str| {
        let mut s = FakeDesktop::with_items(&[
            ("AXTextField", "Search recipes"),
            ("AXButton", "Search"),
            ("AXHeading", heading),
            ("AXLink", "Tomato soup"),
        ])
        .snapshot(1_000);
        s.nodes[0].title = title.to_string();
        s.nodes[1].value = (!field.is_empty()).then(|| field.to_string());
        s.nodes[2].actions = vec!["press".to_string()];
        s.nodes[4].actions = vec!["press".to_string()];
        s.focus = Some(s.nodes[1].id);
        s
    };
    let note = |mut s: Snapshot| {
        s.nodes[1].title = "Note".to_string();
        s
    };
    let found = page("Ladle", "4 recipes", "soup");
    for (why, msg, second, last, over) in [
        // The list has a "Tomato soup", which is no sign that it was opened.
        ("the search alone", soup, 1, found.clone(), false),
        // What comes first is mostly what is open already.
        (
            "a first part",
            "open the ledger, search for soup",
            1,
            found.clone(),
            true,
        ),
        ("a step on it", soup, 2, found.clone(), true),
        (
            "its heading",
            soup,
            1,
            page("Ladle", "Tomato soup", "soup"),
            true,
        ),
        (
            "the window",
            soup,
            1,
            page("Tomato soup", "4 recipes", "soup"),
            true,
        ),
        (
            "a field",
            soup,
            1,
            note(page("Ladle", "4 recipes", "tomato soup")),
            true,
        ),
        // What was searched for is no sign that it was opened.
        (
            "the search field",
            soup,
            1,
            page("Ladle", "4 recipes", "tomato soup"),
            false,
        ),
        // To show only some of them is to filter: what was typed for it is all there is to see.
        (
            "a filter",
            "open the ledger and show only soup",
            1,
            found.clone(),
            true,
        ),
        (
            "a filter for something else",
            "search for soup and show only vegetarian",
            1,
            found.clone(),
            false,
        ),
        (
            "a filter with a plain word",
            "open the ledger and show only the program soup",
            1,
            found.clone(),
            true,
        ),
        // A single letter is no word that anything has to show, and "Anna's" is shown as "Anna".
        (
            "a letter",
            "search for soup and choose B",
            1,
            found.clone(),
            true,
        ),
        (
            "a possessive",
            "search for soup and open Anna's",
            1,
            page("Ladle", "Anna Berg", "soup"),
            true,
        ),
    ] {
        let text = r#""text": "soup""#.to_string();
        let answers = [picks(0), text, picks(second), DONE.to_string()];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        let typed = page("Ladle", "Recipes", "");
        assert_eq!(did(&r.go(msg, at(0), typed)).len(), 1, "{why}");
        assert_eq!(did(&r.go(msg, at(1), found.clone())).len(), 1, "{why}");
        let got = r.go(msg, at(2), last);
        assert!(did(&got).is_empty(), "{why}: {got:?}");
        assert_eq!(r.planned().is_empty(), over, "{why}");
    }
}

/// The page that was searched has the text in its title.
#[test]
fn a_typed_text_that_the_title_repeats_does_not_cover_a_later_part() {
    let msg = "search for tomato soup and open the tomato soup one";
    let page = |title: &str, field: &str| {
        let mut s = FakeDesktop::with_items(&[("AXTextField", "Search recipes")]).snapshot(1_000);
        s.nodes[0].title = title.to_string();
        s.nodes[1].value = (!field.is_empty()).then(|| field.to_string());
        s.focus = Some(s.nodes[1].id);
        s
    };
    let text = r#""text": "tomato soup""#.to_string();
    let answers = [picks(0), text, DONE.to_string(), DONE.to_string()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    assert_eq!(did(&r.go(msg, at(0), page("Ladle", ""))).len(), 1);
    let found = page("tomato soup - Ladle", "tomato soup");
    // The search is sent first.
    assert_eq!(did(&r.go(msg, at(1), found.clone())).len(), 1);
    r.go(msg, at(2), found);
    assert_eq!(r.planned().lines().count(), 1, "{}", asked(&r));
}

/// Two say so then: the planner made the last step, and the model that saw what came of it is all but certain.
#[test]
fn the_model_ends_a_task_after_a_step_of_the_planner_when_it_is_all_but_certain() {
    assert!(ends(TWO, "click @2", 0.997, at(1)));
    assert!(ends(TWO, "key cmd+s", 0.997, at(1)));
    assert!(ends(
        "search for plans",
        "type @1 \"plans\"\nkey return",
        0.997,
        at(1)
    ));

    assert!(!ends(TWO, "click @2", 0.993, at(1)));
    let unverified = TurnInfo {
        unverified: true,
        ..at(1)
    };
    assert!(!ends(TWO, "click @2", 0.997, unverified));
    // The model does not know of the last one.
    assert!(!ends(TWO, "click @2\nscroll down", 0.997, at(1)));
    // Nor of one that did not run.
    assert!(!ends(TWO, "click @2\nclick @99", 0.997, at(1)));
    assert!(!ends(TWO, "click @2\nopen \"Notes\"", 0.997, at(1)));
    // An answer in words may be wanted, a number or a text is missing, a search was only typed.
    let asks = "what does it weigh? open the page that shows it";
    assert!(!ends(asks, "click @2", 0.997, at(1)));
    assert!(!ends("save 45 of them", "click @2", 0.997, at(1)));
    assert!(!ends("search for plans", "type @1 \"plans\"", 0.997, at(1)));
}

/// What the planner wanted next did not run, or its click was not seen to work: the model knows of neither.
#[test]
fn what_became_of_the_planners_turn_is_not_forgotten_with_the_next_look() {
    let sure = r#""pick": "done", "p": 1.0"#.to_string();
    let unverified = TurnInfo {
        unverified: true,
        ..at(1)
    };
    for first in [at(1), unverified] {
        let answers = [unsure(), sure.clone()];
        let says = ["click @1\nthen click \"Zebra\"", "done"];
        let mut r = led(&says, &answers, Vec::new());
        let now = |i: u32| screen(&["Crop", "Save"], &i.to_string());
        r.go(TWO, at(0), now(0));
        r.go(TWO, first, now(1));
        for i in 2..4 {
            r.go(TWO, at(i), now(i));
        }
        assert_eq!(asked(&r).lines().count(), 2);
        assert_eq!(r.planned().lines().count(), 2);
    }
    // A later turn of the planner of which nothing ran.
    let answers = [unsure(), unsure(), sure];
    let says = ["click @1", "click @99", "done"];
    let mut r = led(&says, &answers, Vec::new());
    for i in 0..3 {
        r.go(TWO, at(i), screen(&["Crop", "Save"], &i.to_string()));
    }
    assert_eq!(asked(&r).lines().count(), 3);
    assert_eq!(r.planned().lines().count(), 3);
}

/// The runtime looks at the screen again before it takes such an end, and the task may go on.
#[test]
fn the_commands_before_a_done_that_was_not_taken_are_steps() {
    let answers = [unsure(), unsure()];
    let mut r = led(&["click @1\ndone", "done"], &answers, Vec::new());
    assert!(said_done(&r.go(TWO, at(0), screen(&["Crop", "Save"], "1"))));
    let unverified = TurnInfo {
        unverified: true,
        ..at(1)
    };
    r.go(TWO, unverified, screen(&["Crop", "Save"], "2"));
    assert_eq!(so_far(&r), ["nothing", "clicked AXButton \"Crop\""]);
}

/// The model would type it a second time.
#[test]
fn after_a_text_that_may_have_gone_out_in_part_the_model_is_not_asked() {
    let answers = [unsure(), unsure()];
    let says = ["type @1 \"plans\"", "wait 100", "done"];
    let mut r = led(&says, &answers, Vec::new());
    let now = |i: u32| {
        let mut s = screen(&["Body", "Save"], &i.to_string());
        s.nodes[2].role = "AXTextField".to_string();
        s
    };
    r.go(TWO, at(0), now(0));
    let in_part = TurnInfo {
        halted: true,
        unverified: true,
        sent: None,
        ..at(1)
    };
    r.go(TWO, in_part, now(1));
    r.go(TWO, at(2), now(2));
    assert_eq!(so_far(&r), ["nothing"]);
}

/// Save and Copy show nothing, a click that did not may have missed.
#[test]
fn of_a_turn_that_stopped_a_click_that_was_not_seen_to_work_is_not_told() {
    let save = "used \"Save\" (cmd+s)";
    for (lines, sent, want) in [
        ("click @1\nclick @2", vec![false], vec!["nothing"]),
        ("key cmd+s\nclick @2", vec![false], vec!["nothing", save]),
    ] {
        let answers = [unsure(), unsure()];
        let menu = vec![command("Save", "cmd+s")];
        let mut r = led(&[lines, "wait 100", "done"], &answers, menu);
        r.go(TWO, at(0), screen(&["Crop", "Open"], "1"));
        let halted = TurnInfo {
            halted: true,
            unverified: true,
            sent: Some(sent),
            ..at(1)
        };
        r.go(TWO, halted, screen(&["Crop", "Open"], "2"));
        r.go(TWO, at(2), screen(&["Crop", "Open"], "3"));
        assert_eq!(so_far(&r), want, "{lines}");
    }
}

#[test]
fn after_a_step_of_its_own_behind_the_planners_the_end_is_the_planners_to_say() {
    let sure = r#""pick": "done", "p": 1.0"#.to_string();
    let answers = [unsure(), picks(1), sure.clone(), sure];
    let mut r = led(&["click @1", "wait 100", "done"], &answers, Vec::new());
    for i in 0..2 {
        r.go(TWO, at(i), screen(&["Crop", "Save"], &i.to_string()));
    }
    assert_eq!(r.planned().lines().count(), 1);
    r.go(TWO, at(2), screen(&["Crop", "Save"], "2"));
    assert_eq!(r.planned().lines().count(), 2);
    // Nor after the planner only waited.
    r.go(TWO, at(3), screen(&["Crop", "Save"], "3"));
    assert_eq!(r.planned().lines().count(), 3);
}

/// The planner began on a screen that the model was not asked about: what the request names is still looked for.
#[test]
fn a_number_is_missed_also_when_the_planner_had_the_first_turn() {
    let sure = r#""pick": "done", "p": 1.0"#.to_string();
    let mut r = led(&["click @1", "done"], &[sure], Vec::new());
    let mut long = screen(&["Crop", "Save"], "1");
    (long.complete, long.cut) = (false, true);
    r.go("save 45 of them", at(0), long);
    r.go("save 45 of them", at(1), screen(&["Crop", "Save"], "2"));
    assert_eq!(asked(&r).lines().count(), 1);
    assert_eq!(r.planned().lines().count(), 2);
}

/// A page of so many controls that the letters run out: one that was not read could be named by the request.
#[test]
fn on_a_long_page_that_was_cut_off_the_model_may_not_say_that_it_is_done() {
    let names: Vec<String> = (0..60).map(|i| format!("Link {i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let page = |links: usize| {
        let mut s = screen(&names[..links], "2");
        (s.complete, s.cut) = (false, true);
        s
    };
    let done = r#""pick": "done", "p": 0.997"#.to_string();
    for (links, answer, asks, over) in [
        (60, done.clone(), 2, false),
        // A field that was not read would stand before all of them.
        (60, DONE.to_string(), 2, false),
        (60, picks(3), 2, false),
        // There is room for more: a control that was not read may be what is missing.
        (9, done, 1, false),
    ] {
        let (mut r, _) = play(READY, &[picks(0), answer], Some(Vec::new()));
        r.go("go back", at(0), screen(&["Back"], "1"));
        let got = r.go("go back", at(1), page(links));
        assert!(did(&got).is_empty(), "{links}: {got:?}");
        assert_eq!(asked(&r).lines().count(), asks, "{links}");
        assert_eq!(r.planned().is_empty(), over, "{links}");
    }
    // After a step of the planner the end of such a page is the planner's to see.
    let sure = r#""pick": "done", "p": 1.0"#.to_string();
    let mut r = led(&["click @1", "done"], &[unsure(), sure], Vec::new());
    r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
    r.go(TWO, at(1), page(60));
    assert_eq!(asked(&r).lines().count(), 1);
}

// ---- found by reading ----------------------------------------------------------------------------

/// What was left out may be the Delete button that Return presses, or a second control of the same name.
#[test]
fn a_screen_that_was_cut_off_is_the_planners() {
    let mut s = screen(&["Crop"], "1");
    (s.complete, s.cut) = (false, true);
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    assert!(did(&r.go("crop it", at(0), s)).is_empty());
    assert_eq!((asked(&r).as_str(), r.planned().lines().count()), ("", 1));
}

#[test]
fn no_key_that_confirms_goes_out_while_a_part_of_the_screen_was_not_read() {
    let mut s = dialog(&["Cancel", "x"], "AXButton");
    s.complete = false;
    let menu = vec![command("Close Window", "cmd+return")];
    is_the_planners("close the window", s.clone(), menu.clone(), "Return");
    is_the_planners("close the window", s, menu, "Close Window");

    // Nor the Return that sends a search.
    let msg = "search for plans";
    let field = |value: &str, text: &str| {
        let mut s = files(true);
        s.nodes[1].title = text.to_string();
        s.nodes[3].title = "Search".to_string();
        s.nodes[3].value = (!value.is_empty()).then(|| value.to_string());
        s.complete = false;
        s
    };
    let answers = [picks(0), r#""text": "plans""#.to_string(), DONE.to_string()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    r.go(msg, at(0), field("", "1"));
    assert!(did(&r.go(msg, at(1), field("plans", "2"))).is_empty());
}

#[test]
fn a_text_that_is_only_described_is_the_planners() {
    for msg in [
        "Make a note called Trip and write a packing list for the beach",
        "Open the 10:30 meeting and write a short description",
        "Open the meeting and write a short description for 10:30",
        "Open a new note. Write an apology to my boss",
        "Open a new note. Then write an apology to my boss",
        "Open a new note, Then write an apology to my boss",
        "write a packing list called Beach",
        "Open the mail from Peter and answer that Sunday is fine",
        "Open the mail from Peter. Answer that Sunday is fine",
    ] {
        assert_eq!(unfit_with_commands(msg), Some("knowledge"), "{msg}");
    }
    for msg in [
        "Open the 10:30 meeting and write a line: Bring the plans",
        "Open a new note. Write a line that says Bring the plans",
    ] {
        assert_eq!(unfit_with_commands(msg), None, "{msg}");
    }
}

/// "Done" is no answer.
#[test]
fn a_request_for_an_answer_in_words_is_the_planners() {
    for msg in [
        "open Calendar and tell me what is on Friday",
        "How many unread mails do I have? Please tell me.",
        "How many unread mails do I have? I want to know.",
        "can you check what time my meeting is?",
        "can you find out when the shop closes?",
        "open the note and read it to me",
        "what is 43 plus 5?",
        "Can you tell me 27 multiplied by 24?",
    ] {
        assert_eq!(unfit_with_commands(msg), Some("question"), "{msg}");
    }
    let msg = "Work out 43 plus 5 in Calculator";
    assert_eq!(unfit_with_commands(msg), None);
}

#[test]
fn a_click_that_did_nothing_is_not_done() {
    let unverified = TurnInfo {
        unverified: true,
        ..at(1)
    };
    let same = || screen(&["Crop"], "1");
    for (turn, then, done) in [
        (unverified.clone(), same(), false),
        (at(1), same(), true),
        (unverified.clone(), screen(&["Crop"], "2"), true),
    ] {
        let (mut r, _) = play(READY, &[picks(0), DONE.to_string()], Some(Vec::new()));
        r.go("crop it", at(0), same());
        r.go("crop it", turn, then);
        assert_eq!(r.planned().is_empty(), done);
    }
    // Copy and Save show nothing.
    let menu = vec![command("Save", "cmd+s")];
    let (mut r, _) = play(READY, &[picks(1), DONE.to_string()], Some(menu));
    assert_eq!(did(&r.go("save it", at(0), same())), key("cmd+s"));
    assert!(said_done(&r.go("save it", unverified, same())));
}

#[test]
fn a_not_that_forbids_something_is_seen() {
    for msg in [
        "Select all the files, not including the PDFs",
        "Save this so I don't overwrite the original",
        "Close it, because I don't want to replace the old one",
        "Tidy this up so I don't delete the wrong one",
        "Close it.Don't save",
    ] {
        assert_eq!(unfit_with_commands(msg), Some("not"), "{msg}");
    }
    let msg = "Add Water the plants so I don't forget";
    assert_eq!(unfit_with_commands(msg), None);
}

#[test]
fn a_size_is_seen_only_as_what_is_to_be_set() {
    assert_eq!(unfit_with_commands("open the big picture"), Some("eyes"));
    assert_eq!(unfit_with_commands("make the text size big"), None);
}

/// It would be told its own steps as news, without the last ones, and make those twice.
#[test]
fn the_planner_is_not_told_its_own_steps_when_the_thread_is_lost() {
    let halted = TurnInfo {
        halted: true,
        ..at(1)
    };
    for turn in [at(1), halted] {
        let says = ["click @1\ntype @1 \"Anna\"\nkey tab", "done"];
        let mut r = led(&says, &[unsure(), unsure()], Vec::new());
        let now = |text: &str| {
            let mut s = screen(&["Name", "Save"], text);
            s.nodes[2].role = "AXTextField".to_string();
            s
        };
        r.go(TWO, at(0), now("1"));
        r.go(TWO, turn, now("2"));
        let planned = r.planned();
        assert_eq!(planned.lines().count(), 2);
        assert!(!planned.contains("already done for this request"));
    }
}

#[test]
fn after_a_key_nobody_knows_which_field_has_the_cursor() {
    let mut s = screen(&["Body", "Save"], "1");
    s.nodes[2].role = "AXTextField".to_string();
    s.focus = Some(s.nodes[2].id);
    let press = |key: &str| {
        Cmd::Key(KeyCombo {
            key: key.to_string(),
            cmd: true,
            ..KeyCombo::default()
        })
    };
    let write = || Cmd::Type(None, "plans".to_string());
    let told = |first: Cmd| {
        let mut steps = Steps::new(true);
        let all = vec![command("Find", "cmd+f"), command("Select All", "cmd+a")];
        let mut menu: MenuReader = Box::new(move |_, _| Some(all.clone()));
        steps.follow(TWO, &s, &[first, write()], |_| None, Some(&mut menu));
        steps.told().to_vec()
    };
    let all = told(press("a"));
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(told(press("f")).is_empty());
    assert!(told(Cmd::Menu(vec!["Edit".into(), "Find".into()])).is_empty());
    assert!(told(Cmd::Open("Notes".into())).is_empty());
}

/// Of a name the model sees 80 characters.
#[test]
fn two_controls_that_look_the_same_to_the_model_are_the_planners() {
    let long = "x".repeat(80);
    let (a, b) = (format!("{long} north"), format!("{long} south"));
    let (mut r, _) = play(READY, &[picks(0)], Some(Vec::new()));
    let got = r.go("open it and save it", at(0), screen(&[&a, &b], "1"));
    assert!(did(&got).is_empty(), "{got:?}");
    assert_eq!(asked(&r).lines().count(), 1);
}

// ---- a point with a name (`resolver::AtPoint`) is told by it

fn spot(role: &str, name: &str, by: By) -> AtPoint {
    AtPoint {
        role: role.into(),
        subrole: None,
        name: name.into(),
        frame: None,
        by,
        lent: false,
    }
}

/// The steps after `cmds` on `s`, the last of which hit `hit`.
fn told_with(s: &Snapshot, cmds: &[Cmd], hit: AtPoint) -> Vec<String> {
    let mut steps = Steps::new(true);
    steps.pointed = vec![(cmds.len() - 1, hit)];
    let at = |t: &Target| match t {
        Target::Px(x, y) => under(s, *x, *y),
        Target::Ref(r) => Some(NodeId(r.0)),
    };
    steps.follow(TWO, s, cmds, at, None);
    steps.told().to_vec()
}

#[test]
fn a_click_on_a_named_point_is_told_by_the_name() {
    let whole = screen(&["Crop"], "1");
    let mut cut = whole.clone();
    (cut.complete, cut.cut) = (false, true);
    let secure = AtPoint {
        subrole: Some("AXSecureTextField".into()),
        ..spot("AXTextField", "PIN", By::Element)
    };
    let lent = AtPoint {
        lent: true,
        ..spot("AXButton", "Grid", By::Tree)
    };
    for s in [&whole, &cut] {
        for (hit, want) in [
            (
                spot("AXButton", "Grid", By::Element),
                "clicked AXButton \"Grid\"",
            ),
            (
                spot("AXStaticText", "Grid", By::Tree),
                "clicked AXStaticText \"Grid\"",
            ),
            (
                spot("AXTextField", "Filter", By::Element),
                "clicked AXTextField \"Filter\"",
            ),
            // It may stand beside what was clicked.
            (spot("AXStaticText", "Grid", By::Text), ""),
            (spot("AXTextField", "", By::Element), ""),
            (spot("AXSecureTextField", "PIN", By::Element), ""),
            (secure.clone(), ""),
            // A button is not offered by the name of what is in it.
            (lent.clone(), ""),
        ] {
            let told = told_with(s, &[click(45.0)], hit.clone());
            assert_eq!(told.concat(), want, "{hit:?}");
        }
    }
    let twice = Cmd::ClickPx {
        x: 45.0,
        y: 15.0,
        button: MouseButton::Left,
        count: 2,
    };
    let grid = || spot("AXButton", "Grid", By::Element);
    assert!(told_with(&whole, &[twice], grid()).is_empty());
    let mut s = whole.clone();
    s.secure_focus = true;
    assert!(told_with(&s, &[click(45.0)], grid()).is_empty());
}

/// As when the planner names the row: with all that the question shows of it.
#[test]
fn a_click_on_the_empty_end_of_a_row_is_a_click_on_the_row() {
    let mut s = screen(&["Crop"], "1");
    let at = |x, w| Some(Rect { x, w, ..FRAME });
    for (role, text, parent, frame) in [
        ("AXRow", "", 0, at(0.0, 200.0)),
        ("AXStaticText", "Fitness", 3, at(0.0, 50.0)),
        ("AXStaticText", "3 km", 3, at(60.0, 40.0)),
    ] {
        let mut n = s.nodes[1].clone();
        n.id = NodeId(s.nodes.len() as u32);
        (n.role, n.title) = (role.to_string(), text.to_string());
        (n.parent, n.frame) = (Some(NodeId(parent)), frame);
        s.nodes[parent as usize].children.push(n.id);
        s.nodes.push(n);
    }
    let row = ["clicked AXRow \"Fitness, 3 km\""];
    let by_ref = told_with(&s, &[Cmd::Click(Ref(3))], spot("", "", By::Text));
    assert_eq!(by_ref, row);
    for x in [70.0, 150.0] {
        let hit = name_in_tree(&s, x, 15.0).unwrap();
        assert_eq!(hit.lent, x > 100.0);
        assert_eq!(told_with(&s, &[click(x)], hit), row, "{x}");
    }
}

/// The text goes where the click went, which the next screen shows.
#[test]
fn a_text_after_a_click_on_a_named_field_is_told_too() {
    let mut now = screen(&["Filter"], "2");
    let n = &mut now.nodes[2];
    (n.role, n.frame) = ("AXTextField".to_string(), Some(FRAME));
    n.value = Some("plans".to_string());
    now.focus = Some(n.id);
    let mut steps = Steps::new(true);
    steps.pointed = vec![(0, spot("AXTextField", "Filter", By::Element))];
    let cmds = [click(45.0), Cmd::Type(None, "plans".to_string())];
    steps.follow(TWO, &screen(&["x"], "1"), &cmds, |_| None, None);
    steps.settle(&at(1), &now);
    assert_eq!(
        steps.told(),
        [
            "clicked AXTextField \"Filter\"",
            "typed 'plans' into AXTextField \"Filter\"",
        ]
    );
}

/// A picture with this element at every point.
struct Seen(Node);

impl Capturer for Seen {
    fn capture(&self, pid: Option<i32>) -> Result<Shot, CaptureError> {
        Picture.capture(pid)
    }

    fn elements_at(&self, _: i32, _: f64, _: f64) -> Option<Vec<Node>> {
        Some(vec![self.0.clone()])
    }
}

/// The screenshot that was not taken is no step: the name still goes to its click.
#[test]
fn the_model_goes_on_after_the_planners_click_on_a_named_point() {
    for says in ["click 80 30", "screenshot\nclick @1\nclick 80 30"] {
        let mut grid = screen(&["Grid"], "1").nodes[2].clone();
        grid.frame = Some(FRAME);
        let see = Some(Arc::new(Seen(grid)) as Arc<dyn Capturer>);
        let mut r = led_seeing(&[says, "done"], &[unsure(), unsure()], Vec::new(), see);
        r.go(TWO, at(0), screen(&["Crop", "Save"], "1"));
        r.go(TWO, at(1), screen(&["Crop", "Save"], "2"));
        let told = so_far(&r);
        let last = told.last().unwrap();
        assert!(
            told.len() == 2 && last.ends_with("clicked AXButton \"Grid\""),
            "{told:?}"
        );
    }
}

// ---- files as icons ------------------------------------------------------------------------------

/// A window with a picture for each name: a thing with a menu of its own, and nothing to press.
fn icons(names: &[&str], text: &str) -> Snapshot {
    let mut s = screen(names, text);
    for n in &mut s.nodes[2..] {
        n.role = "AXImage".to_string();
        n.actions = vec!["menu".to_string()];
    }
    s
}

fn offers(s: &Snapshot) -> Vec<String> {
    let all = controls(s);
    all.iter()
        .map(|c| format!("{} {}", c.control.role, c.control.name))
        .collect()
}

/// The files of an icon view are pictures, which the planner clicked and the hand never had.
#[test]
fn a_named_picture_that_can_be_acted_on_by_itself_is_offered_in_its_place() {
    let mut s = icons(&["ferry.png", "", "logo", "Open", "menu.txt"], "1");
    s.nodes[4].actions.clear();
    (s.nodes[5].role, s.nodes[5].actions) = ("AXButton".to_string(), vec!["press".to_string()]);
    assert_eq!(
        offers(&s),
        ["AXImage ferry.png", "AXButton Open", "AXImage menu.txt"]
    );
    // What is in a control, a row or a page is its decoration, or what the page calls a picture.
    for role in [
        "AXButton",
        "AXLink",
        "AXRow",
        "AXCell",
        "AXMenuItem",
        "AXCheckBox",
        "AXWebArea",
    ] {
        let mut s = icons(&["ferry.png"], "1");
        s.nodes[0].role = role.to_string();
        assert_eq!(offers(&s), [""; 0], "{role}");
    }
}

/// One click on a file selects it, which is all of the request only where it asks for that.
#[test]
fn a_selected_icon_is_not_the_end_of_a_request_that_asks_for_more() {
    for (ask, selects) in [
        ("select menu.txt", true),
        ("click on menu.txt", true),
        ("open menu.txt", false),
        ("make a copy of menu.txt", false),
        ("select menu.txt and move it to Summer", false),
        ("move menu.txt to Summer", false),
        ("rename menu.txt", false),
    ] {
        let mut r = led(&["done"], &[picks(0), DONE.to_string()], Vec::new());
        let got = r.go(ask, at(0), icons(&["menu.txt", "Summer"], "1"));
        assert_eq!(did(&got), [Action::Press], "{ask}");
        let mut then = icons(&["menu.txt", "Summer"], "2");
        then.nodes[2].selected = true;
        assert!(said_done(&r.go(ask, at(1), then)), "{ask}");
        assert_eq!(r.planned().is_empty(), selects, "{ask}: {}", r.planned());
    }
}

// ---- crowded screens -----------------------------------------------------------------------------

/// A new element in `parent`; with a `name` it can be pressed, but not where it only holds others.
fn put(s: &mut Snapshot, parent: NodeId, role: &str, name: &str) -> NodeId {
    let id = NodeId(s.nodes.len() as u32);
    let holds = [
        "AXTable",
        "AXOutline",
        "AXRow",
        "AXCell",
        "AXToolbar",
        "AXRadioGroup",
        "AXWebArea",
    ];
    let mut n = s.nodes[1].clone();
    (n.id, n.parent, n.role) = (id, Some(parent), role.to_string());
    (n.title, n.value) = (name.to_string(), None);
    n.actions = Vec::new();
    if !holds.contains(&role) {
        n.actions.push("press".to_string());
    }
    n.children.clear();
    s.nodes.push(n);
    s.nodes[parent.0 as usize].children.push(id);
    id
}

/// Of 1191 controls the 51 were the cells of a process table; neither the tab "Energy" nor the
/// search field of the toolbar had a place.
#[test]
fn the_fixed_controls_of_a_crowded_window_have_places_before_the_rows_of_its_table() {
    let mut s = screen(&[], "1");
    let window = NodeId(0);
    let table = put(&mut s, window, "AXTable", "");
    for i in 0..60 {
        let row = put(&mut s, table, "AXRow", "");
        let cell = put(&mut s, row, "AXCell", "");
        let name = if i == 57 { "filterd" } else { "daemon" };
        put(&mut s, cell, "AXButton", &format!("{name} {i}"));
    }
    // More loose buttons than the half that is kept, before the toolbar in the tree.
    for i in 0..30 {
        put(&mut s, window, "AXButton", &format!("tile {i}"));
    }
    let bar = put(&mut s, window, "AXToolbar", "");
    let tabs = put(&mut s, bar, "AXRadioGroup", "");
    put(&mut s, tabs, "AXRadioButton", "Energy");
    put(&mut s, bar, "AXButton", "Stop Process");
    put(&mut s, window, "AXSearchField", "Search");
    let side = put(&mut s, window, "AXOutline", "");
    s.nodes[side.0 as usize].desc = "Sidebar".to_string();
    let row = put(&mut s, side, "AXRow", "");
    put(&mut s, row, "AXButton", "Devices");
    let page = put(&mut s, window, "AXWebArea", "");
    put(&mut s, page, "AXButton", "advert");

    let (mut r, _) = play(READY, &[unsure()], Some(Vec::new()));
    r.go("filter this list", at(0), s);
    let q = asked(&r);
    for name in ["Energy", "Stop Process", "Search", "Devices", "filterd 57"] {
        assert!(q.contains(name), "{name}: {q}");
    }
    let has = |of: &str| q.matches(of).count();
    // Half of the letters for what is fixed; the rest for what else there is, rows of a long table last.
    assert_eq!(
        (has("tile "), has("advert"), has("daemon ")),
        (30, 1, 15),
        "{q}"
    );
}

// ---- the room left ------------------------------------------------------------------------------

/// "the calculator that has sine and cosine" needs View > Scientific, which shares no word with it
/// and was not among the 24 lines offered.
#[test]
fn the_room_left_is_filled_with_more_commands_of_the_apps_menus() {
    let e = |menu: &str, name: &str, key: &str, on: bool| {
        (menu.to_string(), name.to_string(), key.to_string(), on)
    };
    let bar = Bar::of(&[
        e("Apple", "Lock Screen", "cmd+ctrl+q", true),
        e("Notes", "Quit Notes", "cmd+q", true),
        e("File", "Duplicate", "cmd+d", true),
        e("File", "Save", "cmd+s", true),
        e("File", "Print\u{2026}", "cmd+p", true),
        e("Edit", "Undo", "cmd+z", true),
        e("Edit", "Start Dictation", "cmd+ctrl+d", true),
        e("View", "Scientific", "cmd+2", true),
        e("View", "Basic", "cmd+1", false),
        e("View", "Zoom In", "cmd+plus", true),
    ]);
    let menu = Menus::new(&bar).commands(1, true).unwrap();
    let (mut r, _) = play(READY, &[unsure()], Some(menu));
    r.go(SAVE, at(0), screen(&["Crop", "Cancel"], "1"));
    let want = [
        r#"C Command \"Save\" (cmd+s)"#,
        r#"D Command \"Scientific\" (cmd+2)"#,
        r#"E Command \"Duplicate\" (cmd+d)"#,
        r#"F Command \"Escape\" (escape)"#,
        "1 everything asked is done",
    ];
    assert!(asked(&r).contains(&want.join(r"\n")), "{}", asked(&r));
}

/// At most 24 more, and none in place of a control.
#[test]
fn only_so_many_commands_are_added_and_no_control_is_left_out_for_them() {
    let keys = "abcdefghijklmnopqrstuvwxyz".chars();
    let menu: Vec<Command> = keys
        .map(|k| command(&format!("Thing {k}"), &format!("cmd+{k}")))
        .chain((1..=9).map(|n| command(&format!("Thing {n}"), &format!("cmd+{n}"))))
        .collect();
    let buttons: Vec<String> = (0..45).map(|i| format!("button {i}")).collect();
    let buttons: Vec<&str> = buttons.iter().map(String::as_str).collect();
    for (shown, added) in [(1, 24), (45, 6)] {
        let (mut r, _) = play(READY, &[unsure()], Some(menu.clone()));
        r.go(SAVE, at(0), screen(&buttons[..shown], "1"));
        let q = asked(&r);
        let has = |of: &str| q.matches(of).count();
        assert_eq!((has("AXButton"), has("Command ")), (shown, added), "{q}");
    }
}

// ---- what a step did -----------------------------------------------------------------------------

/// Of a model that was trained on histories that say when a step did nothing.
const EFFECTS: &str = r#"{"ready": true, "steps": 0.95, "commands": true, "effects": true}"#;
const FAILED: &str = " - nothing changed";

/// The next look at the screen after a step that was not seen to work.
fn unseen(index: u32) -> TurnInfo {
    TurnInfo {
        unverified: true,
        ..at(index)
    }
}

/// The first step on `s`, and the turns after it on the same screen: one more look, then the question again.
fn without_effect(r: &mut Rig, ask: &str, s: &Snapshot) -> Vec<Vec<Action>> {
    vec![
        did(&r.go(ask, at(0), s.clone())),
        did(&r.go(ask, unseen(1), s.clone())),
        did(&r.go(ask, unseen(1), s.clone())),
    ]
}

#[test]
fn a_step_that_changed_nothing_is_told_so_and_asked_about_once_more() {
    const ASK: &str = "apply the filter";
    let s = screen(&["Apply", "Adjust", "More"], "1");
    let press = [Action::Press];
    let step = |answers: &[String]| led_as(EFFECTS, &["done"], answers, Vec::new(), None);

    // Another control may be tried, and if that does nothing either it is the planner's.
    let mut r = step(&[picks(0), picks(1), picks(2)]);
    let got = without_effect(&mut r, ASK, &s);
    assert_eq!(got[..2], [press.to_vec(), Vec::new()], "a look first");
    assert_eq!(got[2], press, "{}", asked(&r));
    let second = asked(&r).lines().nth(1).unwrap().to_string();
    let told = format!(r#"clicked AXButton \"Apply\"{FAILED}\n"#);
    assert!(second.contains(&told), "{second}");
    assert!(r.planned().is_empty());
    r.go(ASK, unseen(2), s.clone());
    r.go(ASK, unseen(2), s.clone());
    assert_eq!(asked(&r).lines().count(), 2, "not asked a third time");
    assert_eq!(r.planned().lines().count(), 1);

    // Not the one that did nothing.
    let mut r = step(&[picks(0), picks(0)]);
    assert_eq!(without_effect(&mut r, ASK, &s)[2], []);
    assert_eq!(r.planned().lines().count(), 1, "{}", asked(&r));

    // The look showed that it did something, only late.
    let mut r = step(&[picks(0), picks(1)]);
    r.go(ASK, at(0), s.clone());
    r.go(ASK, unseen(1), s.clone());
    r.go(ASK, unseen(1), screen(&["Apply", "Adjust", "More"], "2"));
    assert!(!asked(&r).contains(FAILED), "{}", asked(&r));
}

#[test]
fn only_a_harmless_click_of_a_model_that_knows_it_is_told_as_without_effect() {
    let step = |ready: &str, name: &str, role: &str| {
        let mut s = screen(&[name, "Other"], "1");
        s.nodes[2].role = role.to_string();
        let mut r = led_as(ready, &["done"], &[picks(0), picks(1)], Vec::new(), None);
        without_effect(&mut r, "apply the filter", &s);
        asked(&r)
    };
    assert!(step(EFFECTS, "Apply", "AXButton").contains(FAILED));
    for (ready, name, role) in [
        (READY, "Apply", "AXButton"),
        // What it does may not show, or come late; and these are not done twice.
        (EFFECTS, "Send", "AXButton"),
        (EFFECTS, "Submit order", "AXButton"),
        (EFFECTS, "Delete", "AXButton"),
        (EFFECTS, "Buy now", "AXButton"),
        (EFFECTS, "Copy", "AXButton"),
        (EFFECTS, "Save", "AXButton"),
        (EFFECTS, "Read more", "AXLink"),
    ] {
        let asked = step(ready, name, role);
        assert!(!asked.contains(FAILED), "{ready} {name}: {asked}");
    }
}

/// The second "2" of 2025 was taken for a repeat that goes nowhere.
#[test]
fn the_same_button_is_pressed_again_when_its_press_did_something_and_the_model_is_certain() {
    const ASK: &str = "show the third picture";
    let certain = |i: usize| format!(r#""pick": {i}, "p": 0.999"#);
    let show = |text: &str| screen(&["Open", "Next"], text);
    // The planner opens, then the model presses "Next" for as long as it says so.
    let run = |answers: &[String], screens: &[&str]| {
        let answers = [&[unsure()][..], answers].concat();
        let mut r = led(&["click @1", "done"], &answers, Vec::new());
        let each = screens.iter().enumerate();
        let pressed: Vec<usize> = each
            .map(|(i, text)| did(&r.go(ASK, at(i as u32), show(text))).len())
            .collect();
        (pressed, r.planned().lines().count())
    };
    let next = certain(1);
    let twice = [next.clone(), next.clone()];
    assert_eq!(run(&twice, &["1", "2", "3"]), (vec![1, 1, 1], 1));
    // The press before showed nothing, or the model is only fairly sure.
    assert_eq!(run(&twice, &["1", "2", "2"]).1, 2);
    assert_eq!(run(&[picks(1), picks(1)], &["1", "2", "3"]).1, 2);
    // The planner's press is not the model's to repeat.
    assert_eq!(run(&[certain(0)], &["1", "2"]).1, 2);
    // Ten times and no more.
    let screens: Vec<String> = (1..=12).map(|i| i.to_string()).collect();
    let screens: Vec<&str> = screens.iter().map(String::as_str).collect();
    let (pressed, planned) = run(&vec![next; 11], &screens);
    assert_eq!(
        (pressed.iter().sum::<usize>(), planned),
        (11, 2),
        "{pressed:?}"
    );
}

/// By name only the English ones were left out, and not all of those.
#[test]
fn no_command_that_closes_or_takes_back_is_filled_in_whatever_it_is_called() {
    const KEYS: [&str; 16] = [
        "delete",
        "forwarddelete",
        "cmd+y",
        "cmd+w",
        "cmd+alt+w",
        "cmd+shift+w",
        "cmd+p",
        "cmd+x",
        "cmd+z",
        "cmd+shift+z",
        "cmd+delete",
        "cmd+shift+delete",
        "cmd+backspace",
        "cmd+alt+shift+q",
        "cmd+e",
        "cmd+t",
    ];
    let mut menu: Vec<Command> = KEYS
        .iter()
        .enumerate()
        .map(|(i, k)| command(&format!("Befehl {i}"), k))
        .collect();
    let mut keyboard = Vec::new();
    assert_eq!(fill(&mut keyboard, menu.clone(), SAVE, 24), 1);
    assert_eq!(keyboard[0].shortcut, "cmd+t");
    // One that shares a word with the request is offered all the same, and filled in as the training questions do.
    let mut with = Vec::new();
    let close = vec![command("Close Tab", "cmd+w"), command("Delete", "delete")];
    assert_eq!(fill(&mut with, close, "close the tab", 24), 1);
    assert_eq!(with[0].name, "Close Tab");
    menu.retain(|c| c.shortcut != "cmd+alt+w");
    menu.push(command("Close Tab", "cmd+alt+w"));
    let (mut r, _) = play(READY, &[unsure()], Some(menu));
    r.go("close the tab", at(0), screen(&["Crop"], "1"));
    assert!(asked(&r).contains("Close Tab"), "{}", asked(&r));
}

/// The snapshot has one window, so a press that the runtime saw work may leave it as it was.
#[test]
fn a_step_that_was_seen_to_work_or_on_a_screen_not_all_read_is_not_told_as_without_effect() {
    for (why, second, complete) in [("seen", at(1), true), ("not all read", unseen(1), false)] {
        let mut s = screen(&["Apply", "Adjust"], "1");
        s.complete = complete;
        let answers = [picks(0), picks(1), picks(1)];
        let mut r = led_as(EFFECTS, &["done"], &answers, Vec::new(), None);
        for turn in [at(0), second.clone(), second.clone()] {
            r.go("apply the filter", turn, s.clone());
        }
        assert!(!asked(&r).contains(FAILED), "{why}: {}", asked(&r));
    }
}

/// A button on a web page may answer after a second, and so may one that fetches something.
#[test]
fn a_press_whose_answer_takes_its_time_is_not_told_as_without_effect() {
    let marked = |name: &str, on_page: bool| {
        let mut s = screen(&[], "1");
        let window = NodeId(0);
        let within = if on_page {
            put(&mut s, window, "AXWebArea", "")
        } else {
            window
        };
        put(&mut s, within, "AXButton", name);
        put(&mut s, window, "AXButton", "Other");
        let answers = [picks(0), picks(1)];
        let mut r = led_as(EFFECTS, &["done"], &answers, Vec::new(), None);
        without_effect(&mut r, "apply the filter", &s);
        asked(&r).contains(FAILED)
    };
    assert!(marked("Apply", false));
    assert!(!marked("Apply", true));
    for name in [
        "Refresh",
        "Sync now",
        "Connect",
        "Load more",
        "Add to Cart",
        "Back",
        "Reload",
        "Update",
        "Get Mail",
    ] {
        assert!(!marked(name, false), "{name}");
    }
}

/// The pick of the control `i` by a model that is certain.
fn certain(i: usize) -> String {
    format!(r#""pick": {i}, "p": 0.999"#)
}

/// The refused press was taken back, and the place that was noted as one whose press did
/// something held the planner's.
#[test]
fn a_refused_press_does_not_make_the_planners_press_the_models_own() {
    let answers = [unsure(), certain(1), certain(0), certain(0)];
    let mut r = led(&["click @1", "done"], &answers, Vec::new());
    let show = |text: &str| screen(&["Open", "Next"], text);
    const ASK: &str = "show the third picture";
    r.go(ASK, at(0), show("1"));
    assert_eq!(did(&r.go(ASK, at(1), show("2"))).len(), 1);
    let refused = TurnInfo {
        halted: true,
        sent: Some(Vec::new()),
        ..at(2)
    };
    assert_eq!(did(&r.go(ASK, refused, show("2"))), []);
    assert_eq!(did(&r.go(ASK, at(3), show("3"))), [], "{}", asked(&r));
}

/// A second press does the same as the first once more: only what is made to be pressed again and again may have it.
#[test]
fn only_what_is_made_to_be_pressed_again_is_pressed_again() {
    let again = |buttons: &[&str], on_page: bool, role: &str| {
        // The planner presses the first, the model the last, twice.
        let show = |text: &str| {
            let mut s = screen(&["Open"], text);
            let window = NodeId(0);
            let within = if on_page {
                put(&mut s, window, "AXWebArea", "")
            } else {
                window
            };
            for name in buttons {
                put(&mut s, within, role, name);
            }
            s
        };
        let last = certain(buttons.len());
        let answers = [unsure(), last.clone(), last];
        let mut r = led(&["click @1", "done"], &answers, Vec::new());
        let pressed: usize = (0..3)
            .map(|i| did(&r.go("work out 222 plus 1", at(i), show(&i.to_string()))).len())
            .sum();
        pressed == 3
    };
    let button = "AXButton";
    for name in ["Next", "Previous Month", "Back", "Forward", "Zoom In"] {
        assert!(again(&[name], false, button), "{name}");
    }
    assert!(again(&["Equals", "Add", "2"], false, button));
    assert!(again(&["Increase"], false, "AXIncrementor"));
    assert!(again(&["Next"], true, button));
    for name in [
        "Add to Cart",
        "Confirm",
        "+",
        "2",
        "T\u{f6}rl\u{e9}s",
        "Back Up",
    ] {
        assert!(!again(&[name], false, button), "{name}");
    }
    for name in ["Back", "Zoom In"] {
        assert!(!again(&[name], true, button), "{name}");
    }
    assert!(!again(&["Equals", "Add", "2"], true, button));
}

/// A button and a command of one name do the same.
#[test]
fn a_command_of_the_name_of_a_button_that_did_nothing_is_not_tried() {
    let menu = vec![command("New Note", "cmd+n")];
    let answers = [picks(0), picks(2)];
    let mut r = led_as(EFFECTS, &["done"], &answers, menu, None);
    let got = without_effect(
        &mut r,
        "make a new note",
        &screen(&["New Note", "Other"], "1"),
    );
    assert_eq!(got[2], [], "{}", asked(&r));
    assert_eq!(r.planned().lines().count(), 1);
}

const MENUS: &str = r#"{"ready": true, "steps": 0.95, "commands": true, "menus": true}"#;

/// Entries of which only "Save" has a shortcut.
fn notations() -> Vec<Command> {
    let e = |menu: &str, name: &str, key: &str, on: bool| {
        (menu.to_string(), name.to_string(), key.to_string(), on)
    };
    let bar = Bar::of(&[
        e("Apple", "Edge of the Apple", "", true),
        e("Graphs", "Edge Settings", "", true),
        e("File", "Save", "cmd+s", true),
        e("Edit", "Delete Edge", "", true),
        e("View", "Edge Notation", "", true),
        e("View", "Edge Notation Off", "", false),
        e("View", "Grid", "", true),
        e("View > Style", "Round Edge", "", true),
        e("View", "Edge One", "", true),
        e("View", "Edge Two", "", true),
    ]);
    Menus::new(&bar).commands(1, true).unwrap()
}

#[test]
fn entries_without_a_shortcut_that_share_a_word_are_behind_the_commands_and_run_by_their_path() {
    const ASK: &str = "show the edge notation";
    let s = || screen(&["Crop", "Cancel"], "1");
    let want = [
        r#"C Command \"Save\" (cmd+s)"#,
        r#"D Command \"Escape\" (escape)"#,
        r#"E Command \"Delete Edge\""#,
        r#"F Command \"Edge Notation\""#,
        r#"G Command \"Round Edge\""#,
        r#"H Command \"Edge One\""#,
        "1 everything asked is done",
    ];
    for (pick, path) in [
        (5, &["View", "Edge Notation"][..]),
        (6, &["View", "Style", "Round Edge"][..]),
    ] {
        let mut r = led_as(
            MENUS,
            &["done"],
            &[picks(pick), unsure()],
            notations(),
            None,
        );
        let got = r.go(ASK, at(0), s());
        assert!(asked(&r).contains(&want.join(r"\n")), "{}", asked(&r));
        let path = path.iter().map(|p| p.to_string()).collect();
        assert_eq!(did(&got), [Action::MenuPath(path)]);
        r.go(ASK, at(1), screen(&["Crop", "Cancel"], "2"));
        let name = if pick == 5 {
            "Edge Notation"
        } else {
            "Round Edge"
        };
        let told = format!(r#"Done so far: clicked AXMenuItem \"{name}\""#);
        assert!(asked(&r).contains(&told), "{}", asked(&r));
    }
    // What takes something away is the planner's, as with a shortcut.
    let mut r = led_as(MENUS, &["done"], &[picks(4)], notations(), None);
    assert_eq!(did(&r.go(ASK, at(0), s())), []);
    assert_eq!(r.planned().lines().count(), 1, "{}", asked(&r));
}

/// Pictures of a screen whose menu bar has no entry that anybody asks for.
struct NoEntry;

impl Capturer for NoEntry {
    fn capture(&self, pid: Option<i32>) -> Result<Shot, CaptureError> {
        Picture.capture(pid)
    }

    fn not_in_menu(&self, _: i32, _: &[String]) -> Option<Vec<String>> {
        Some(Vec::new())
    }
}

/// It was read from the menu bar just now, and is not looked up there again.
#[test]
fn an_entry_the_model_chose_goes_out_whatever_the_look_at_the_menu_bar_says() {
    let see = Some(Arc::new(NoEntry) as Arc<dyn Capturer>);
    let mut r = led_as(MENUS, &["done"], &[picks(5)], notations(), see);
    let got = r.go(
        "show the edge notation",
        at(0),
        screen(&["Crop", "Cancel"], "1"),
    );
    let path = vec!["View".to_string(), "Edge Notation".to_string()];
    assert_eq!(did(&got), [Action::MenuPath(path)]);
}

#[test]
fn a_model_that_did_not_learn_them_is_offered_no_entry_without_a_shortcut() {
    let mut r = led_as(READY, &["done"], &[unsure()], notations(), None);
    r.go("show the edge notation", at(0), screen(&["Crop"], "1"));
    assert!(asked(&r).contains("Save"), "{}", asked(&r));
    assert!(!asked(&r).contains("Edge Notation"), "{}", asked(&r));
}

/// A title under "Clear" or "Move to" says only what or where to.
#[test]
fn an_entry_under_a_menu_that_takes_away_or_hands_on_is_not_offered_or_not_run() {
    let e = |menu: &str, name: &str| (menu.to_string(), name.to_string(), String::new(), true);
    let bar = Bar::of(&[
        e("Apple", "About"),
        e("Notes", "Settings"),
        e("Edit > Clear", "Comments and Notes"),
        e("Edit > Move to", "Receipts Notes"),
        e("Edit > Send", "Notes Again"),
        e("File > Revert To", "Last Notes"),
        e("File > Share", "Notes Mail"),
        e("File > Export As", "Notes Text"),
        e("File", "Revert Notes"),
        e("File", "Move Notes"),
        e("File > Buy", "Notes Pro"),
        e("File", "Notes Panel"),
    ]);
    let menu = Menus::new(&bar).commands(1, true).unwrap();
    let want = [
        r#"B Command \"Notes Pro\""#,
        r#"C Command \"Notes Panel\""#,
        "1 everything asked is done",
    ];
    let policy = AppPolicy::default();
    let view = AppPolicyView {
        policy: &policy,
        own_pid: 1,
    };
    for (pick, run) in [(1, false), (2, true)] {
        let mut r = led_as(MENUS, &["done"], &[picks(pick)], menu.clone(), None);
        let got = r.go("show the notes", at(0), screen(&["Crop"], "1"));
        assert!(asked(&r).contains(&want.join(r"\n")), "{}", asked(&r));
        match got.first() {
            Some(Input::Action { action, .. }) if run => {
                assert_eq!(classify(action, None, &view), Risk::Safe);
            }
            _ => assert!(!run && did(&got).is_empty(), "{pick}: {got:?}"),
        }
    }
}

/// Of two entries of one name nobody can tell from the question which is meant.
#[test]
fn a_name_that_two_entries_have_is_offered_for_neither() {
    let e = |menu: &str, name: &str, key: &str, on: bool| {
        (menu.to_string(), name.to_string(), key.to_string(), on)
    };
    let bar = Bar::of(&[
        e("Apple", "About", "", true),
        e("Pages", "Settings", "", true),
        e("File", "Save", "cmd+s", true),
        e("Table > Remove", "Table", "", true),
        e("Table > Select", "Table", "", true),
        e("View", "Rulers", "", true),
        e("Format", "Rulers", "cmd+r", true),
        e("View", "Grid", "", true),
        e("Format", "Grid", "", false),
    ]);
    let menu = Menus::new(&bar).commands(1, true).unwrap();
    let mut r = led_as(MENUS, &["done"], &[unsure()], menu, None);
    r.go(
        "select the table rulers grid",
        at(0),
        screen(&["Crop"], "1"),
    );
    let asked = asked(&r);
    assert!(asked.contains(r#"Command \"Grid\""#), "{asked}");
    for no in [r#"Command \"Table\""#, r#"Command \"Rulers\"\n"#] {
        assert!(!asked.contains(no), "{no}: {asked}");
    }
}

/// The words that say what is taken away are English ones: no others can be judged.
#[test]
fn a_menu_bar_in_another_language_has_no_entry_offered_by_its_path() {
    let e = |menu: &str, name: &str, key: &str| {
        (menu.to_string(), name.to_string(), key.to_string(), true)
    };
    let bar = Bar::of(&[
        e("Apple", "About", ""),
        e("Notizen", "Einstellungen", ""),
        e("Ablage", "Sichern", "cmd+s"),
        e("Bearbeiten", "Notizen Leiste", ""),
    ]);
    let menu = Menus::new(&bar).commands(1, true).unwrap();
    let mut r = led_as(MENUS, &["done"], &[unsure()], menu, None);
    r.go("show the Notizen Leiste", at(0), screen(&["Crop"], "1"));
    assert!(asked(&r).contains("Sichern"), "{}", asked(&r));
    let offered = r#"Command \"Notizen Leiste\""#;
    assert!(!asked(&r).contains(offered), "{}", asked(&r));
}

/// Those that share more words come first of the four; "show" and "open" say what to do, not what with.
#[test]
fn of_the_entries_without_a_shortcut_those_that_share_the_most_words_are_offered() {
    let e = |name: &str| ("View".to_string(), name.to_string(), String::new(), true);
    let skipped = |top: &str| (top.to_string(), "About".to_string(), String::new(), true);
    let file = (
        "File".to_string(),
        "Show Grid".to_string(),
        String::new(),
        true,
    );
    let bar = Bar::of(&[
        skipped("Apple"),
        skipped("Pages"),
        file,
        e("Edge One"),
        e("Edge Two"),
        e("Edge Three"),
        e("Edge Four"),
        e("Edge Notation"),
    ]);
    let menu = Menus::new(&bar).commands(1, true).unwrap();
    let mut r = led_as(MENUS, &["done"], &[unsure()], menu, None);
    r.go("show the edge notation", at(0), screen(&["Crop"], "1"));
    let asked = asked(&r);
    assert!(asked.contains("Edge Notation"), "{asked}");
    assert!(!asked.contains("Show Grid"), "{asked}");
}

/// Without the planner any button could be pressed for as long as the screen changed.
#[test]
fn alone_the_model_presses_again_only_what_is_made_for_it_or_as_often_as_it_is_asked() {
    let again_as = |role: &str, ask: &str, name: &str, on_page: bool| {
        let show = |text: &str| {
            let mut s = screen(&[], text);
            let window = NodeId(0);
            let within = if on_page {
                put(&mut s, window, "AXWebArea", "")
            } else {
                window
            };
            put(&mut s, within, role, name);
            s
        };
        let (mut r, _) = play(READY, &[picks(0), picks(0)], Some(Vec::new()));
        assert_eq!(did(&r.go(ask, at(0), show("1"))).len(), 1, "{ask} {name}");
        !did(&r.go(ask, at(1), show("2"))).is_empty()
    };
    let again = |ask: &str, name: &str, on_page: bool| again_as("AXButton", ask, name, on_page);
    const ASK: &str = "add the mug to the cart";
    // A menu that is opened once more, and a place that is gone to again, add nothing.
    assert!(again_as("AXMenuButton", "move the notes", "More", false));
    assert!(again_as(
        "AXRadioButton",
        "move the files",
        "Documents",
        false
    ));
    assert!(!again_as("AXStaticText", ASK, "Add to Cart", true));
    assert!(!again(ASK, "Add to Cart", false));
    assert!(!again(ASK, "Add to Cart", true));
    assert!(!again("go back", "Back", true));
    assert!(again("show the third picture", "Next", false));
    assert!(again("show the third picture", "Next", true));
    assert!(again("press 1 and 1", "1", false));
    for ask in [
        "add the mug to the cart twice",
        "add 2 mugs to the cart",
        "add three mugs to the cart",
        "add both mugs to the cart",
    ] {
        assert!(again(ask, "Add to Cart", true), "{ask}");
    }
}

/// A window with one field that has the cursor, and a button.
fn field(role: &str, value: &str) -> Snapshot {
    let mut s = screen(&["Page", "Cancel"], "1");
    let n = &mut s.nodes[2];
    (n.role, n.actions) = (role.to_string(), Vec::new());
    n.value = (!value.is_empty()).then(|| value.to_string());
    s.focus = Some(n.id);
    s.app.bundle_id = "com.apple.Preview".to_string();
    s
}

/// What the model's `text` for the field of `s` comes to.
fn typing(ask: &str, s: Snapshot, text: &str) -> Vec<Action> {
    let answers = [picks(0), format!(r#""text": "{text}""#)];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    did(&r.go(ask, at(0), s))
}

fn typed(text: &str) -> Vec<Action> {
    vec![Action::TypeText(text.to_string())]
}

fn replaced(text: &str) -> Vec<Action> {
    vec![Action::ReplaceText(text.to_string())]
}

/// `field` in an app and under a name of their own.
fn named_field(bundle: &str, name: &str, value: &str) -> Snapshot {
    let mut s = field("AXTextField", value);
    (s.nodes[2].title, s.app.bundle_id) = (name.to_string(), bundle.to_string());
    s
}

/// The box held "1", the model typed 5 behind it and page 15 was asked for.
#[test]
fn a_number_a_search_or_an_address_replaces_what_the_field_holds() {
    let number = typing("go to page 5", field("AXTextField", "1"), "5");
    assert_eq!(number, replaced("5"));
    for (bundle, name) in [
        ("com.apple.Preview", "Search"),
        ("com.google.Chrome", "Address and search bar"),
    ] {
        let s = named_field(bundle, name, "beans");
        assert_eq!(
            typing("look up rice", s, "rice"),
            replaced("rice"),
            "{name}"
        );
    }
    for (ask, s, text) in [
        ("go to page 5", field("AXTextField", ""), "5"),
        ("go to page 5", field("AXComboBox", "1"), "5"),
        ("go to page 5", field("AXTextArea", "1"), "5"),
        // Words, not numbers, in a field that is no search.
        ("name it rice", field("AXTextField", "beans"), "rice"),
        // A number is a new name of a file.
        (
            "go to page 5",
            named_field("com.apple.finder", "", "1"),
            "5",
        ),
    ] {
        assert_eq!(typing(ask, s, text), typed(text), "{ask}");
    }
}

/// These asked for something to be put to what was there, and what was there was deleted.
#[test]
fn a_request_that_adds_keeps_the_users_text() {
    let search = || named_field("com.apple.mail", "Search", "Anna");
    for ask in [
        "put Ben in too",
        "also put Ben there",
        "put Ben in as well",
        "insert Ben before the name",
        "put Ben in front of the name",
        "put Ben next to it",
        "add Ben",
        "one more: Ben",
    ] {
        assert_eq!(typing(ask, search(), "Ben"), typed("Ben"), "{ask}");
    }
}

/// Select all and delete in a cell that is not being edited wipes the sheet.
#[test]
fn a_cell_of_a_spreadsheet_is_never_replaced() {
    // A sheet shows its Name Box, and a cell may be known by its address or by what it is in.
    let mut boxed = field("AXTextField", "17");
    let name_box = &mut boxed.nodes[3];
    (name_box.role, name_box.title) = ("AXComboBox".to_string(), "B4".to_string());
    name_box.value = Some("B4".to_string());
    let addressed = named_field("com.apple.Preview", "B4", "17");
    let mut in_a_table = field("AXTextField", "17");
    in_a_table.nodes[0].role = "AXTable".to_string();
    for (which, s) in [boxed, addressed, in_a_table].into_iter().enumerate() {
        // The Name Box stands before the cell.
        let answers = [
            picks(usize::from(which == 0)),
            r#""text": "77""#.to_string(),
        ];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        let got = did(&r.go("put 77 there", at(0), s));
        assert_eq!(got, typed("77"), "{which}: {}", asked(&r));
    }
}

/// A new line typed into a terminal ran what stood there.
#[test]
fn where_a_text_of_more_lines_has_a_place_the_planner_types() {
    let terminal = || {
        let mut s = field("AXTextArea", "$ rm -r old");
        s.app.bundle_id = "com.apple.Terminal".to_string();
        s
    };
    for ask in [
        "type ls at the end",
        "put ls at the top",
        "add ls as the last line",
        "insert ls before the first one",
        "append ls",
        "type ls below that",
    ] {
        let answers = [picks(0), r#""text": "ls""#.to_string()];
        let (mut r, _) = play(READY, &answers, Some(Vec::new()));
        let got = did(&r.go(ask, at(0), terminal()));
        assert_eq!((got, r.planned().lines().count()), (Vec::new(), 1), "{ask}");
    }
    assert_eq!(typing("type ls", terminal(), "ls"), typed("ls"));
    // The place may be a word of the text itself, and an empty area has only one.
    let note = "see you after lunch";
    let s = field("AXTextArea", "Hi.");
    assert_eq!(typing("write see you after lunch", s, note), typed(note));
    let s = field("AXTextArea", "");
    assert_eq!(typing("type ls at the end", s, "ls"), typed("ls"));
}

/// Whether the model is asked on, when after its `text` the field holds `after`.
fn goes_on_after(ask: &str, before: Snapshot, text: &str, after: Snapshot) -> bool {
    let answers = [picks(0), format!(r#""text": "{text}""#), unsure()];
    let (mut r, _) = play(READY, &answers, Some(Vec::new()));
    assert_eq!(did(&r.go(ask, at(0), before)).len(), 1, "{ask}: {text}");
    for _ in 0..2 {
        r.go(ask, at(1), after.clone());
    }
    let on = asked(&r).lines().count() == 3;
    assert!(
        on || r.planned().contains("only partly done"),
        "{ask}: {text}"
    );
    on
}

#[test]
fn a_field_that_shows_something_else_than_what_was_typed_is_the_planners() {
    let text = |value: &str| field("AXTextField", value);
    let search = |value: &str| named_field("com.apple.Preview", "Search", value);
    let lines = |value: &str| field("AXTextArea", value);
    let holds = |of: &dyn Fn(&str) -> Snapshot, old: &str, typed: &str, after: &str| {
        goes_on_after(&format!("type {typed} there"), of(old), typed, of(after))
    };
    for (old, typed, after, meant) in [
        ("", "5", "5", true),
        ("", "5", "5.0", true),
        ("", "5", "50", false),
        ("1", "5", "15", false),
        // A field writes digits its own way, but another value is another value.
        ("", "5551234567", "(555) 123-4567", true),
        ("", "0102", "01/02", true),
        ("", "1234567", "1,234,567", true),
        ("", "1234", "1\u{202f}234", true),
        ("", "1234", "12,34", false),
        ("", "1234", "12.34", false),
        ("", "1234", "1,235", false),
        ("", "5", "-5", false),
        ("", "5", "(5)", false),
        ("", "Bo", "Bob", false),
        ("", "Zoe\u{308}", "Zo\u{eb}", true),
        // Behind what was there, or before it, is not in its place.
        ("Ann", "Bob", "AnnBob", false),
        ("Ann", "Bob", "BobAnn", false),
        ("Ann", "Bob", "Bob.txt", true),
        ("Ann", "Bob", "Ann", false),
        // Nothing can be told of a field that shows nothing, hides it or cuts it off.
        ("", "5", "", true),
        ("", "word", "\u{2022}\u{2022}\u{2022}\u{2022}", true),
        ("", "milk and eggs", "milk an\u{2026}", true),
    ] {
        assert_eq!(
            holds(&text, old, typed, after),
            meant,
            "{old}+{typed}={after}"
        );
    }
    // A search field may finish the text.
    assert!(holds(&search, "", "Bo", "Bob"));
    // A text of more lines goes where the cursor is, also behind what was there.
    assert!(holds(&lines, "Ann ", "Bob", "Ann Bob"));
    assert!(!holds(&lines, "Ann", "Bob", "Ann"));
    // Where it is to be added to, what was there may stay.
    let ann = field("AXTextField", "Ann");
    let both = field("AXTextField", "AnnBob");
    assert!(goes_on_after("add Bob there", ann, "Bob", both));
    // Another field stands where the typed one was.
    let other = named_field("com.apple.Preview", "Margin", "12");
    assert!(goes_on_after("type 5 there", text(""), "5", other));
    // A cell shows its old value until Return: no judgement.
    let cell = |value: &str| named_field("com.apple.Preview", "B4", value);
    assert!(goes_on_after("put 77 there", cell("17"), "77", cell("17")));
}
