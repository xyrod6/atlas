//! Spec of the fast hand: which requests it takes, what it refuses, and how its picks and the planner's
//! `then` lines go through the port. The model is a shell script here.

use crate::atlas::plan::backend::PlannerChoice;
use crate::atlas::plan::model_process::Engine;
use crate::provider::tests::FakeKeys;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::hand::{
    candidates, names_less, names_more, one_click, selects, why_missed, Ask, FastHand, Seen, Since,
};
use super::line::{Cmd, LineError, LineParser, Parsed};
use super::port::{PlannerDeps, PlannerDriver};
use super::process::ProcessConfig;
use crate::atlas::action::Action;
use crate::atlas::executor::{Clock, Command};
use crate::atlas::fakes::{FakeDesktop, OWN_PID};
use crate::atlas::model::{Epoch, Snapshot};
use crate::atlas::runtime::{
    Effect, Input, PlannerModel, PlannerPort, PlannerRequest, Runtime, RuntimeConfig, TurnInfo,
    NO_SUCH_APP,
};
use crate::atlas::safety::AppPolicy;
use crate::atlas::usage::Limits;

fn mail() -> Snapshot {
    FakeDesktop::mail().snapshot(1_000)
}

/// The screen after the first turn: other controls, and Reply still there.
fn dialog() -> Snapshot {
    let mut s = FakeDesktop::with_items(&[
        ("AXButton", "Export"),
        ("AXButton", "Reply"),
        ("AXButton", "Later"),
    ])
    .snapshot(2_000);
    s.id = crate::atlas::model::SnapshotId(77);
    s
}

/// Until the fake hand has said it is ready (a loaded machine takes its time).
pub(super) fn up(dir: &std::path::Path) {
    let end = Instant::now() + Duration::from_secs(20);
    while !dir.join("up").exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
}

fn name(s: &Snapshot, i: usize) -> String {
    let n = candidates(s)[i].node;
    if n.title.is_empty() {
        n.desc.clone()
    } else {
        n.title.clone()
    }
}

struct FixedClock;
impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        1_000_000
    }
}

/// A data dir with a hand whose every answer is `answer` (a JSON body without the id), and a planner that
/// says `planner`.
pub(super) struct Rig {
    pub(super) dir: tempfile::TempDir,
    pub(super) port: PlannerDriver,
    pub(super) rx: Receiver<Command>,
}

fn install(dir: &std::path::Path, answer: &str) {
    let home = dir.join("fast-model");
    std::fs::create_dir_all(home.join("venv/bin")).unwrap();
    std::fs::create_dir_all(home.join("model")).unwrap();
    let out = dir.display();
    super::process_tests::fake_program(
        &home.join("venv/bin/python"),
        &format!(
            "#!/bin/sh\necho '{{\"ready\": true}}'\n: > '{out}/up'\nn=0\nwhile read -r l; do n=$((n+1)); printf '%s\\n' \"$l\" >> '{out}/asked'; echo \"{{\\\"id\\\": $n, {}}}\"; done\n",
            answer.replace('"', "\\\"")
        ),
    );
}

fn rig(answer: &str, planner: &str) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    install(dir.path(), answer);
    rig_in(dir, planner)
}

/// `rig` on a data dir that has its hand already.
pub(super) fn rig_in(dir: tempfile::TempDir, planner: &str) -> Rig {
    let delta = serde_json::json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":planner}}});
    let result =
        serde_json::json!({"type":"result","subtype":"success","is_error":false,"result":planner});
    let program = dir.path().join("claude");
    super::process_tests::fake_program(
        &program,
        &format!(
            "#!/bin/sh\nwhile read -r l; do printf '%s\\n' \"$l\" >> '{}/planned'\ncat <<'EOF'\n{delta}\n{result}\nEOF\ndone\n",
            dir.path().display()
        ),
    );
    std::fs::create_dir(dir.path().join("runs")).unwrap();
    let (tx, rx) = channel();
    let mut process = ProcessConfig::new("SYSTEM".to_string());
    process.program = program;
    process.run_base = dir.path().join("runs");
    process.watchdog_interval = "0.1".to_string();
    process.first_delta_timeout = Duration::from_secs(20);
    let port = PlannerDriver::new(PlannerDeps {
        commands: tx,
        process,
        clock: Arc::new(FixedClock),
        data_dir: Some(dir.path().to_path_buf()),
        limits: Limits::default(),
        warm_spare: false,
        keys: Arc::new(FakeKeys::default()),
        engine: Engine::FAKE,
        capturer: None,
        choice: PlannerChoice::sonnet(),
    });
    // The hand is up before the first task, as it is in the app.
    if dir.path().join("fast-model").exists() {
        up(dir.path());
    }
    Rig { dir, port, rx }
}

impl Rig {
    /// Turn `index` of `msg`: the first on the mail window, the later ones on the dialog.
    fn turn(&mut self, msg: &str, index: u32) -> Vec<Input> {
        let snapshot = if index == 0 { mail() } else { dialog() };
        let turn = TurnInfo {
            index,
            ..TurnInfo::default()
        };
        self.go(msg, turn, snapshot)
    }

    pub(super) fn go(&mut self, msg: &str, turn: TurnInfo, snapshot: Snapshot) -> Vec<Input> {
        self.port.start(PlannerRequest {
            msg: msg.to_string(),
            model: PlannerModel::Haiku,
            epoch: Epoch(1),
            snapshot,
            turn,
        });
        let end = Instant::now() + Duration::from_secs(20);
        let mut got = Vec::new();
        while Instant::now() < end {
            if let Ok(Command::Input(i)) = self.rx.recv_timeout(Duration::from_millis(50)) {
                let over = !matches!(i, Input::Action { .. });
                if !over {
                    self.port.action_handled();
                }
                got.push(i);
                if over {
                    break;
                }
            }
        }
        got
    }

    pub(super) fn planned(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("planned")).unwrap_or_default()
    }
}

fn clicked_on(s: &Snapshot, got: &[Input]) -> Vec<String> {
    got.iter()
        .filter_map(|i| match i {
            Input::Action { action, .. } if matches!(action.action, Action::Press) => {
                Some(s.nodes[action.target?.0 as usize].title.clone())
            }
            _ => None,
        })
        .collect()
}

fn typed(got: &[Input], text: &str) -> bool {
    got.iter().any(|i| matches!(i, Input::Action { action, .. } if action.action == Action::TypeText(text.into())))
}

pub(super) fn said_done(got: &[Input]) -> bool {
    matches!(got.last(), Some(Input::PlannerSaidDone { .. }))
}

const NONE: &str = "\"pick\": null, \"p\": 0.0";
const LONG: &str = "do the long thing and more";

#[test]
fn only_a_request_that_is_over_after_one_click_goes_to_the_hand() {
    for yes in [
        "open the sent folder",
        "Atlas, show me the drafts.",
        "can you please close the sidebar",
        "go to settings",
        "press the share button",
    ] {
        assert!(one_click(yes), "{yes}");
    }
    for no in [
        "answer this email",
        "write a new email",
        "open Drafts, then New Message",
        "open the invoice and archive it",
        "open it again",
        "close all tabs",
        "delete the invoice",
        "show me how to export",
        "which of these is urgent?",
        "open",
        "hit the blue button",
        "click the button on the left",
        "choose the cheapest",
        "select the message from Anna that came in on Monday morning",
        "press Catch as soon as the light is on",
        "press Catch while the light is on",
        "press Catch once the light is on",
        "press Catch in five seconds",
        "press Catch at noon",
    ] {
        assert!(!one_click(no), "{no}");
    }
}

#[test]
fn then_is_a_command_for_a_named_control_only() {
    let one = |l: &str| {
        LineParser::new()
            .feed(format!("{l}\n").as_bytes())
            .remove(0)
    };
    assert_eq!(
        one("then click \"Export\""),
        Parsed::Cmd {
            line: 1,
            cmd: Cmd::Then("Export".to_string())
        }
    );
    // Anything else after "then" is what it was before there was a `then`.
    for l in ["then type \"x\"", "then click @3"] {
        assert!(
            matches!(
                one(l),
                Parsed::Invalid {
                    error: LineError::UnknownVerb(_),
                    ..
                }
            ),
            "{l}"
        );
    }
    assert!(matches!(
        one("Then I click the button."),
        Parsed::Invalid {
            error: LineError::Prose,
            ..
        }
    ));
}

/// The hand presses at once what it finds. A control may be called like a condition.
#[test]
fn a_then_line_that_waits_for_something_does_not_run() {
    let what = "Catch when the counter shows 5";
    let script = format!("key cmd+n\nthen click \"{what}\"\ndone\n");
    let mut r = rig("\"pick\": 1, \"p\": 0.999", &script);
    r.turn(LONG, 0);
    // The screen may still be loading: it is looked at again.
    while r.planned().lines().count() < 2 {
        let got = r.turn(LONG, 1);
        assert!(clicked_on(&dialog(), &got).is_empty(), "{got:?}");
    }
    let told = r.planned();
    assert!(told.contains("a then line does not wait"), "{told}");

    let mut r = rig(
        NONE,
        "key cmd+n\nthen click \"Notify me when done\"\ndone\n",
    );
    r.turn(LONG, 0);
    let mut s = mail();
    s.nodes[1].title = "Notify me when done".to_string();
    let got = r.go(
        LONG,
        TurnInfo {
            index: 1,
            ..TurnInfo::default()
        },
        s.clone(),
    );
    assert_eq!(clicked_on(&s, &got), ["Notify me when done"]);
}

#[test]
fn a_sure_pick_clicks_without_the_planner() {
    let mut r = rig("\"pick\": 1, \"p\": 0.999", "done\n");
    let got = r.turn("press the thing over there", 0);
    assert_eq!(clicked_on(&mail(), &got), [name(&mail(), 1)]);
    assert!(said_done(&got), "{got:?}");
    assert_eq!(r.planned(), "", "the planner was asked");
}

#[test]
fn an_open_request_that_names_no_app_is_the_hands_except_in_finder() {
    let turn = || TurnInfo {
        last_turn: vec![format!(
            "{NO_SUCH_APP} \"drafts folder\"; use spotlight \"drafts folder\""
        )],
        ..TurnInfo::default()
    };
    let mut r = rig("\"pick\": 1, \"p\": 0.999", "done\n");
    let drafts = sidebar(&[("Drafts", 100.0)]);
    let got = r.go("open the drafts folder", turn(), drafts.clone());
    assert_eq!(clicked_on(&drafts, &got).len(), 1);
    let mut finder = drafts.clone();
    finder.app.bundle_id = "com.apple.finder".to_string();
    for (msg, turn) in [
        ("open the drafts folder", turn()),
        ("show me the drafts folder", TurnInfo::default()),
    ] {
        let got = r.go(msg, turn, finder.clone());
        assert!(
            clicked_on(&drafts, &got).is_empty(),
            "{msg}: a click only selects there"
        );
    }
}

#[test]
fn an_unsure_pick_or_a_longer_request_is_the_planners() {
    for (answer, msg) in [
        ("\"pick\": 1, \"p\": 0.9", "press the thing over there"),
        ("\"pick\": null, \"p\": 0.999", "press the thing over there"),
        ("\"pick\": 1, \"p\": 0.993", "press the thing over there"),
        ("\"pick\": 9999, \"p\": 0.999", "press the thing over there"),
        ("\"pick\": 1, \"p\": 0.999", "answer this email"),
    ] {
        let mut r = rig(answer, "done\n");
        let got = r.turn(msg, 0);
        assert!(clicked_on(&mail(), &got).is_empty(), "{answer} {msg}");
        assert!(r.planned().contains(msg), "{answer} {msg}");
    }
}

#[test]
fn then_lines_wait_for_the_next_screen_and_run_there_without_the_planner() {
    // The label is on the screen word for word: no model is needed for it.
    let mut r = rig(
        NONE,
        "key cmd+n\nthen click \"Export\u{2026}\"\ntype \"hi\"\ndone\n",
    );
    let got = r.turn(LONG, 0);
    assert!(!typed(&got, "hi"), "typed on the old screen");
    assert!(
        matches!(got.last(), Some(Input::PlannerReplan { .. })),
        "{got:?}"
    );
    let asked = r.planned();
    let got = r.turn(LONG, 1);
    assert_eq!(clicked_on(&dialog(), &got), ["Export"]);
    assert!(typed(&got, "hi") && said_done(&got), "{got:?}");
    assert_eq!(r.planned(), asked, "the planner was asked again");
}

#[test]
fn a_control_that_was_there_before_is_not_the_one_that_comes_next() {
    // By its label, and by a sure pick of the model (Reply is the second control of the dialog).
    for (answer, what) in [
        (NONE, "Reply"),
        ("\"pick\": 1, \"p\": 1.0", "the answer button"),
    ] {
        let mut r = rig(answer, &format!("key a\nthen click {what:?}\ndone\n"));
        r.turn(LONG, 0);
        for i in 1..=3 {
            let got = r.turn(LONG, i);
            assert!(clicked_on(&dialog(), &got).is_empty(), "{what} {got:?}");
        }
    }
}

#[test]
fn a_name_is_taken_literally_not_as_speech() {
    for what in ["Last", "First", "Export Link", "Expert"] {
        let mut r = rig(NONE, &format!("key a\nthen click {what:?}\ndone\n"));
        r.turn(LONG, 0);
        let got = r.turn(LONG, 1);
        assert!(clicked_on(&dialog(), &got).is_empty(), "{what} {got:?}");
    }
}

#[test]
fn a_then_control_that_is_not_there_is_looked_for_and_then_told_to_the_planner() {
    let mut r = rig(NONE, "key a\nthen click \"Nowhere\"\ndone\n");
    r.turn(LONG, 0);
    let before = r.planned();
    for i in 1..=2 {
        let got = r.turn(LONG, i);
        assert!(
            matches!(got.as_slice(), [Input::PlannerReplan { .. }]),
            "{got:?}"
        );
    }
    assert_eq!(r.planned(), before);
    r.turn(LONG, 3);
    assert!(r.planned().contains("did not run, nor the lines after it"));
}

#[test]
fn then_lines_are_dropped_after_a_failed_command_and_by_a_new_task() {
    let mut r = rig(NONE, "key a\nthen click \"Export\"\ndone\n");
    r.turn(LONG, 0);
    let failed = TurnInfo {
        index: 1,
        halted: true,
        unverified: true,
        ..TurnInfo::default()
    };
    let got = r.go(LONG, failed, dialog());
    assert!(
        clicked_on(&dialog(), &got).is_empty(),
        "ran after a failure"
    );
    let got = r.go("something else and more", TurnInfo::default(), dialog());
    assert!(
        clicked_on(&dialog(), &got).is_empty(),
        "ran in another task"
    );
}

#[test]
fn a_done_written_before_an_unverified_command_is_left_to_the_planner() {
    let mut r = rig(NONE, "type \"x\"\nthen click \"Export\"\ndone\n");
    r.turn(LONG, 0);
    let unverified = TurnInfo {
        index: 1,
        unverified: true,
        ..TurnInfo::default()
    };
    let got = r.go(LONG, unverified, dialog());
    assert_eq!(clicked_on(&dialog(), &got), ["Export"]);
    assert!(!said_done(&got), "{got:?}");
}

#[test]
fn a_lost_line_ends_what_is_kept_for_the_next_screen_and_the_planner_hears_of_it() {
    for (lines, runs) in [
        // A line of the old screen after `then`, a malformed one, one skipped after `open`.
        (
            "key a\nthen click \"Export\"\nclick @1\ntype \"x\"\ndone\n",
            true,
        ),
        (
            "open \"Mail\"\nthen click \"Export\"\ntype \"Hi\ntype \"x\"\ndone\n",
            true,
        ),
        (
            "open \"Mail\"\nkey cmd+n\nthen click \"Export\"\ntype \"x\"\ndone\n",
            false,
        ),
    ] {
        let mut r = rig(NONE, lines);
        let got = r.turn(LONG, 0);
        assert!(!said_done(&got), "{lines} {got:?}");
        if runs {
            let got = r.turn(LONG, 1);
            assert_eq!(clicked_on(&dialog(), &got), ["Export"], "{lines}");
            assert!(!typed(&got, "x") && !said_done(&got), "{lines} {got:?}");
        }
        r.turn(LONG, 2);
        assert!(
            r.planned().contains("line "),
            "{lines}: the planner was not told"
        );
    }
}

#[test]
fn without_a_hand_then_is_the_planners_turn_at_once() {
    let mut r = rig(NONE, "key a\nthen click \"Export\"\ndone\n");
    std::fs::write(
        r.dir.path().join("atlas-settings.json"),
        r#"{"fast_hand": false}"#,
    )
    .unwrap();
    r.turn(LONG, 0);
    let got = r.turn(LONG, 1);
    assert!(clicked_on(&dialog(), &got).is_empty());
    assert!(r.planned().contains("then is not available here"));
}

#[test]
fn two_controls_of_one_name_are_never_guessed_and_the_setting_turns_it_off() {
    let dir = tempfile::tempdir().unwrap();
    install(dir.path(), "\"pick\": 0, \"p\": 1.0");
    let mut s = mail();
    let cancel = AtomicBool::new(false);
    let mut hand = FastHand::new(Some(dir.path()), Engine::FAKE);
    hand.refresh();
    up(dir.path());
    assert!(hand
        .find(&s, "the thing", Ask::Step, &Seen::default(), &cancel)
        .is_some());
    let (a, b) = (
        candidates(&s)[0].node.id.0 as usize,
        candidates(&s)[1].node.id.0 as usize,
    );
    let (title, desc) = (s.nodes[a].title.clone(), s.nodes[a].desc.clone());
    (s.nodes[b].title, s.nodes[b].desc) = (title, desc);
    assert_eq!(
        hand.find(&s, "the thing", Ask::Step, &Seen::default(), &cancel),
        None
    );
    std::fs::write(
        dir.path().join("atlas-settings.json"),
        r#"{"fast_hand": false}"#,
    )
    .unwrap();
    hand.refresh();
    assert_eq!(
        hand.find(&mail(), "the thing", Ask::Step, &Seen::default(), &cancel),
        None
    );
}

#[test]
fn a_hand_that_hangs_gives_the_turn_back_in_time_and_is_asked_nothing_more() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("fast-model");
    std::fs::create_dir_all(home.join("venv/bin")).unwrap();
    std::fs::create_dir_all(home.join("model")).unwrap();
    // It never reads: a second question would sit in the pipe.
    super::process_tests::fake_program(
        &home.join("venv/bin/python"),
        &format!(
            "#!/bin/sh\necho '{{\"ready\": true}}'\n: > '{}/up'\nexec sleep 60\n",
            dir.path().display()
        ),
    );
    let mut hand = FastHand::new(Some(dir.path()), Engine::FAKE);
    hand.refresh();
    up(dir.path());
    let mut find = || {
        let began = Instant::now();
        let no = AtomicBool::new(false);
        assert_eq!(
            hand.find(&mail(), "the thing", Ask::Request, &Seen::default(), &no),
            None
        );
        began.elapsed()
    };
    let first = find();
    assert!(
        first >= Duration::from_millis(500) && first < Duration::from_secs(3),
        "{first:?}"
    );
    let second = find();
    assert!(
        second < Duration::from_millis(300),
        "it was asked again: {second:?}"
    );
}

#[test]
fn a_control_whose_name_is_only_part_of_what_was_asked_is_not_it() {
    for (ask, what, name) in [
        (Ask::Step, "Reply All", "Reply"),
        (Ask::Step, "New Folder", "New"),
        (Ask::Step, "Open Link", "Open"),
        (Ask::Request, "click save as", "Save"),
        (Ask::Request, "open the drafts from Anna", "Drafts"),
    ] {
        assert!(names_less(ask, what, name), "{what} / {name}");
    }
    for (ask, what, name) in [
        (Ask::Step, "the Export button", "Export"),
        (Ask::Step, "Reply", "Reply All"),
        (Ask::Request, "open the drafts folder", "Drafts"),
        (Ask::Request, "open the invoice", "Invoice #2211"),
        (Ask::Request, "go to the bin", "Trash"),
    ] {
        assert!(!names_less(ask, what, name), "{what} / {name}");
    }
}

#[test]
fn a_control_that_only_mentions_what_was_asked_is_not_it() {
    for (ask, what, name) in [
        (Ask::Request, "open Photoshop", "Photoshop license renewal"),
        (Ask::Request, "open Spotify", "Your Spotify receipt"),
        (Ask::Request, "launch Slack", "Slack: 3 new messages"),
        (Ask::Request, "open Zoom", "Zoom meeting invite"),
        (Ask::Request, "open Figma", "Figma tutorial - YouTube"),
        (Ask::Request, "open Blender", "Download Blender"),
        (Ask::Request, "go to Notion", "Notion pricing"),
        (Ask::Request, "open the terminal", "Terminal basics"),
        (Ask::Step, "Reply", "Reply All"),
        (Ask::Step, "New", "New Message"),
        (Ask::Step, "Close", "Close Tab"),
        (Ask::Step, "New", "New Folder"),
    ] {
        assert!(names_more(ask, what, name), "{what} / {name}");
    }
    for (ask, what, name) in [
        (Ask::Request, "open the drafts folder", "Drafts"),
        (Ask::Request, "compose a new message", "New Message"),
        (Ask::Request, "open the sidebar", "Show Sidebar"),
        (Ask::Request, "refresh the page", "Reload this page"),
        (Ask::Request, "open the wifi settings", "Wi-Fi"),
        (Ask::Step, "Export", "Export\u{2026}"),
    ] {
        assert!(!names_more(ask, what, name), "{what} / {name}");
    }
}

/// A sidebar as System Settings has it: row > cell > text, no press and no name on the row.
fn sidebar(words: &[(&str, f64)]) -> Snapshot {
    use crate::atlas::model::{NodeId, Rect};
    let mut s = mail();
    let at = |x, y, w, h| Some(Rect { x, y, w, h });
    s.nodes[0].frame = at(0.0, 0.0, 1000.0, 800.0);
    for (word, y) in words {
        let mut parent = NodeId(0);
        for role in ["AXRow", "AXCell", "AXStaticText"] {
            let id = NodeId(s.nodes.len() as u32);
            let mut n = s.nodes[0].clone();
            (n.id, n.parent, n.role) = (id, Some(parent), role.to_string());
            (n.children, n.title) = (vec![], String::new());
            n.value = (role == "AXStaticText").then(|| word.to_string());
            n.frame = at(0.0, *y, 200.0, 30.0);
            s.nodes[parent.0 as usize].children.push(id);
            s.nodes.push(n);
            parent = id;
        }
    }
    s
}

#[test]
fn a_sidebar_row_is_named_by_its_text_and_pressed_there() {
    let s = sidebar(&[("Bluetooth", 100.0), ("Sound", 140.0), ("Far below", 900.0)]);
    let rows: Vec<_> = candidates(&s)
        .into_iter()
        .filter(|c| c.role == "AXRow")
        .map(|c| (c.name.clone(), c.node.role.clone(), c.node.value.clone()))
        .collect();
    let row = |w: &str| {
        (
            w.to_string(),
            "AXStaticText".to_string(),
            Some(w.to_string()),
        )
    };
    assert_eq!(
        rows,
        [row("Bluetooth"), row("Sound")],
        "one out of view is not offered"
    );
}

#[test]
fn a_row_is_only_for_a_request_that_selecting_it_fulfils() {
    for r in [
        "go to bluetooth",
        "please open the sound settings",
        "select Drafts",
    ] {
        assert!(selects(r), "{r}");
    }
    for r in [
        "enable Bluetooth",
        "disable wi-fi",
        "play Chill Mix",
        "can you mute sound",
    ] {
        assert!(!selects(r), "{r}");
    }
    let s = sidebar(&[("Bluetooth", 100.0)]);
    let i = candidates(&s)
        .iter()
        .position(|c| c.role == "AXRow")
        .unwrap();
    for (msg, taken) in [("go to bluetooth", 1), ("enable bluetooth", 0)] {
        let mut r = rig(&format!("\"pick\": {i}, \"p\": 1.0"), "done\n");
        let got = r.go(msg, TurnInfo::default(), s.clone());
        assert_eq!(clicked_on(&s, &got).len(), taken, "{msg}");
    }
}

#[test]
fn a_row_whose_words_changed_is_not_the_row_that_was_chosen() {
    use crate::atlas::actuate::{anchor_matches, anchor_of};
    let (was, now) = (
        sidebar(&[("Bluetooth", 100.0), ("Sound", 140.0)]),
        sidebar(&[("Battery", 100.0), ("Bluetooth", 140.0)]),
    );
    let id = |s: &Snapshot, i: usize| {
        let rows: Vec<_> = candidates(s)
            .into_iter()
            .filter(|c| c.role == "AXRow")
            .collect();
        rows[i].node.id
    };
    let chosen = anchor_of(&was, id(&was, 0));
    assert!(anchor_matches(&chosen, &anchor_of(&was, id(&was, 0))));
    assert!(
        !anchor_matches(&chosen, &anchor_of(&now, id(&now, 0))),
        "Battery is there now"
    );
}

#[test]
fn a_request_that_names_one_control_in_full_needs_no_model() {
    let s = sidebar(&[
        ("Wi\u{2011}Fi", 60.0),
        ("Bluetooth", 100.0),
        ("Sound", 140.0),
        ("Lock Screen", 180.0),
    ]);
    for (msg, want) in [
        ("go to bluetooth", Some("Bluetooth")),
        ("open the sound settings", Some("Sound")),
        ("please open the lock screen settings", Some("Lock Screen")),
        ("go to wi-fi", Some("Wi\u{2011}Fi")),
        ("open the sound effects settings", None),
        ("enable bluetooth", None),
        ("open the settings", None),
    ] {
        let mut r = rig(NONE, "done\n");
        let got = r.go(msg, TurnInfo::default(), s.clone());
        let hit = got.iter().find_map(|i| match i {
            Input::Action { action, .. } if action.action == Action::Press => {
                s.nodes[action.target?.0 as usize].value.clone()
            }
            _ => None,
        });
        assert_eq!(hit.as_deref(), want, "{msg}");
        assert_eq!(r.planned().is_empty(), want.is_some(), "{msg}");
    }
    let twins = sidebar(&[("Sound", 100.0), ("Sound", 140.0)]);
    let got = rig(NONE, "done\n").go("go to sound", TurnInfo::default(), twins.clone());
    assert!(clicked_on(&twins, &got).is_empty(), "two of one name");
}

/// The models were trained on requests without the name.
#[test]
fn the_model_is_asked_without_the_name_atlas() {
    let mut r = rig("\"pick\": 1, \"p\": 0.999", "done\n");
    r.turn("Atlas, press the thing over there", 0);
    let asked = std::fs::read_to_string(r.dir.path().join("asked")).unwrap();
    let asked: serde_json::Value = serde_json::from_str(asked.lines().next().unwrap()).unwrap();
    assert_eq!(asked["task"], "press the thing over there");
}

/// How sure is sure enough was measured for each model: one that says so is believed.
#[test]
fn a_model_may_bring_its_own_limit() {
    for (answer, taken) in [
        ("\"pick\": 1, \"p\": 0.9, \"sure\": 0.86", true),
        ("\"pick\": 1, \"p\": 0.85, \"sure\": 0.86", false),
        ("\"pick\": 1, \"p\": 0.9", false),
    ] {
        let mut r = rig(answer, "done\n");
        let got = r.turn("press the thing over there", 0);
        assert_eq!(!clicked_on(&mail(), &got).is_empty(), taken, "{answer}");
    }
}

/// A person who asks for a place must not get an action of a similar name, however sure the model is.
#[test]
fn a_request_for_a_place_presses_no_button_that_only_shares_a_word() {
    for (msg, role, name, taken) in [
        ("open the settings", "AXButton", "Open", false),
        ("go to settings", "AXButton", "Go", false),
        ("choose a folder", "AXButton", "Choose", false),
        ("show the sidebar", "AXButton", "Show", false),
        ("open the archive folder", "AXButton", "Archive", false),
        ("open the share settings", "AXButton", "Share", false),
        ("open the print settings", "AXButton", "Print", false),
        ("open the email in a new window", "AXButton", "New", false),
        ("go to notifications", "AXCheckBox", "Notifications", false),
        ("show bluetooth", "AXCheckBox", "Bluetooth", false),
        ("go to settings", "AXButton", "Notification Settings", false),
        ("open preferences", "AXButton", "Print Preferences", false),
        ("click the archive folder", "AXButton", "Archive", false),
        ("go to the archive", "AXButton", "Archive", false),
        ("show me the archive", "AXButton", "Archive", false),
        ("show me the archived mail", "AXButton", "Archive", false),
        ("show me the spam", "AXButton", "Junk", false),
        ("open my downloads", "AXButton", "Download", false),
        ("go back", "AXButton", "Back", true),
        ("open a new tab", "AXButton", "New Tab", true),
        ("close the sidebar", "AXButton", "Close Sidebar", true),
        ("close Chrome", "AXPopUpButton", "Chrome", false),
        ("close Chrome", "AXMenuButton", "Chrome", false),
        ("press archive", "AXButton", "Archive", true),
        ("show me the archive mail", "AXButton", "Archive", false),
        ("show me the junk mail", "AXButton", "Junk", false),
        ("open the share settings", "AXButton", "Share button", false),
        ("press go", "AXButton", "Go", true),
        ("press the share button", "AXButton", "Share", true),
        ("click bluetooth", "AXCheckBox", "Bluetooth", true),
        ("refresh the page", "AXButton", "Refresh", true),
        ("open the sidebar", "AXButton", "Show Sidebar", true),
        ("Atlas, press the share button", "AXButton", "Share", true),
    ] {
        let mut s =
            FakeDesktop::with_items(&[(role, name), ("AXButton", "Unrelated")]).snapshot(1_000);
        for n in s.nodes.iter_mut().filter(|n| n.role != "AXButton") {
            n.actions = vec!["press".to_string()];
        }
        let i = candidates(&s).iter().position(|c| c.name == name);
        let i = i.expect("the control is on offer");
        let mut r = rig(&format!("\"pick\": {i}, \"p\": 0.9999"), "done\n");
        let got = r.go(msg, TurnInfo::default(), s.clone());
        assert_eq!(clicked_on(&s, &got) == [name], taken, "{msg} / {name}");
    }
}

/// Atlas's own model knows part of a name from the whole and a place from a deed, so most of its picks stand. What
/// it still gets wrong is refused: a deed or a switch where the words ask for a place.
#[test]
fn the_own_model_is_refused_only_a_deed_where_a_place_was_asked_for() {
    for (msg, role, name, taken) in [
        ("go to the archive", "AXButton", "Archive", false),
        ("click the archive folder", "AXButton", "Archive", false),
        ("open the archive folder", "AXMenuItem", "Archive", false),
        ("show me the spam", "AXButton", "Junk", false),
        ("show me the junk mail", "AXButton", "Mark as Junk", false),
        ("open the trash", "AXButton", "Move to Trash", false),
        ("show me the sent mail", "AXButton", "Send", false),
        ("show bluetooth", "AXCheckBox", "Bluetooth", false),
        ("go to notifications", "AXSwitch", "Notifications", false),
        ("close Chrome", "AXPopUpButton", "Chrome", false),
        ("skip the song", "AXButton", "Skip", false),
        ("press archive", "AXButton", "Archive", true),
        ("click delete", "AXButton", "Delete", true),
        ("click bluetooth", "AXCheckBox", "Bluetooth", true),
        ("open the features tab", "AXButton", "Features", true),
        (
            "open the overview of my investments",
            "AXButton",
            "Portfolio",
            true,
        ),
        (
            "click Filter to narrow the cards",
            "AXButton",
            "Filter",
            true,
        ),
        ("choose HKD", "AXMenuItem", "HKD - Hong Kong Dollar", true),
        ("open the trash", "AXLink", "Trash", true),
        ("go to the archive", "AXTab", "Archive", true),
        ("show the sent messages", "AXButton", "Sent", true),
    ] {
        let mut s =
            FakeDesktop::with_items(&[(role, name), ("AXButton", "Unrelated")]).snapshot(1_000);
        for n in s.nodes.iter_mut().filter(|n| n.role != "AXButton") {
            n.actions = vec!["press".to_string()];
        }
        let i = candidates(&s).iter().position(|c| c.name == name).unwrap();
        let answer = format!("\"pick\": {i}, \"p\": 0.95, \"sure\": 0.8");
        let got = rig(&answer, "done\n").go(msg, TurnInfo::default(), s.clone());
        assert_eq!(clicked_on(&s, &got) == [name], taken, "{msg} / {name}");
    }
}

/// A choice from a list is not over when the list is open: Atlas must not say "Done" with nothing chosen.
#[test]
fn a_click_that_only_opens_a_list_of_choices_leaves_the_choice_to_the_planner() {
    for (msg, role, name, over) in [
        (
            "choose Weekly in the repeat list",
            "AXPopUpButton",
            "Repeat",
            false,
        ),
        (
            "select A4 as the paper size",
            "AXPopUpButton",
            "Paper Size",
            false,
        ),
        (
            "pick Bold from the format menu",
            "AXMenuButton",
            "Format",
            false,
        ),
        (
            "choose Export in the file menu",
            "AXMenuBarItem",
            "File",
            false,
        ),
        ("select Norway", "AXComboBox", "Country", false),
        ("open the repeat list", "AXPopUpButton", "Repeat", true),
        ("click Format", "AXMenuButton", "Format", true),
        ("show the paper sizes", "AXPopUpButton", "Paper Size", true),
        ("choose the weekly plan", "AXRadioButton", "Weekly", true),
        ("select Norway", "AXMenuItem", "Norway", true),
    ] {
        let mut s =
            FakeDesktop::with_items(&[(role, name), ("AXButton", "Unrelated")]).snapshot(1_000);
        for n in s.nodes.iter_mut().filter(|n| n.role == role) {
            n.actions = vec!["press".to_string()];
        }
        let i = candidates(&s).iter().position(|c| c.name == name).unwrap();
        let answer = format!("\"pick\": {i}, \"p\": 0.95, \"sure\": 0.8");
        let got = rig(&answer, "done\n").go(msg, TurnInfo::default(), s.clone());
        assert_eq!(clicked_on(&s, &got), [name], "{msg} / {name}");
        assert_eq!(said_done(&got), over, "{msg} / {name}: {got:?}");
    }
}

/// Whether the control was pressed, and whether that ended the request.
type Outcome = (bool, bool);

/// The rows of `(request, role, name)` that do not come out as `want` when Atlas's own model picks the control.
fn not_so(want: Outcome, rows: &[(&str, &str, &str)]) -> Vec<String> {
    not_so_by("\"pick\": 0, \"p\": 0.95, \"sure\": 0.8", want, rows)
}

fn not_so_by(answer: &str, want: Outcome, rows: &[(&str, &str, &str)]) -> Vec<String> {
    let mut wrong = Vec::new();
    for (msg, role, name) in rows {
        let mut s =
            FakeDesktop::with_items(&[(role, name), ("AXButton", "Unrelated")]).snapshot(1_000);
        for n in s.nodes.iter_mut().filter(|n| n.role == *role) {
            n.actions = vec!["press".to_string()];
        }
        assert_eq!(candidates(&s)[0].name, *name);
        let got = rig(answer, "fail \"no\"\n").go(msg, TurnInfo::default(), s.clone());
        if (clicked_on(&s, &got) == [*name], said_done(&got)) != want {
            wrong.push(format!("{msg} / {role} {name}"));
        }
    }
    wrong
}

const REFUSED: Outcome = (false, false);
const STARTED: Outcome = (true, false);
const FINISHED: Outcome = (true, true);

#[test]
fn a_click_that_is_only_a_part_of_the_request_leaves_the_rest_to_the_planner() {
    let started = [
        ("click Weekly in the repeat list", "AXPopUpButton", "Repeat"),
        (
            "click Weekly in the repeat list",
            "AXPopUpButton",
            "Repeat: Never",
        ),
        ("select Stereo in the sound settings", "AXRow", "Sound"),
        (
            "pick more documents to include in this upload",
            "AXButton",
            "Add files\u{2026}",
        ),
        ("choose a photo for my profile", "AXButton", "Browse..."),
        ("go back two pages", "AXButton", "Back"),
        ("go to page 5", "AXButton", "Page"),
        ("open the drafts from Anna", "AXRow", "Drafts"),
        ("choose a file to upload", "AXButton", "Choose File"),
        ("choose a photo for my profile", "AXButton", "Browse"),
        ("click Export in the file menu", "AXMenuBarItem", "File"),
        ("click File > Export", "AXMenuBarItem", "File"),
        ("go to Settings > Privacy", "AXButton", "Settings"),
    ];
    assert_eq!(
        not_so(STARTED, &started),
        [""; 0],
        "not left to the planner"
    );
    let finished = [
        (
            "open the overview of my investments",
            "AXButton",
            "Portfolio",
        ),
        ("choose HKD", "AXMenuItem", "HKD - Hong Kong Dollar"),
        ("click Filter to narrow the cards", "AXButton", "Filter"),
        ("select the Comedy genre", "AXButton", "Comedy"),
        ("click Edit in the menu bar", "AXMenuButton", "Edit"),
        (
            "open the lab reports I submitted",
            "AXLink",
            "Submitted Lab Reports",
        ),
        ("go back", "AXButton", "Back"),
        ("open the features tab", "AXButton", "Features"),
        ("click the three dots menu", "AXPopUpButton", "More"),
        ("click the account menu", "AXMenuButton", "Jane Doe"),
        ("choose page setup", "AXMenuItem", "Page Setup\u{2026}"),
    ];
    assert_eq!(not_so(FINISHED, &finished), [""; 0], "not finished");
    // As System Settings has it: the name is in the text inside the row.
    let s = sidebar(&[("Sound", 100.0)]);
    let i = candidates(&s).iter().position(|c| c.name == "Sound");
    let answer = format!("\"pick\": {}, \"p\": 0.95, \"sure\": 0.8", i.unwrap());
    let msg = "select Stereo in the sound settings";
    let got = rig(&answer, "done\n").go(msg, TurnInfo::default(), s.clone());
    assert_eq!(clicked_on(&s, &got).len(), 1);
    assert!(!said_done(&got), "{got:?}");
}

/// Which clicks end the request is as it was for the models that bring no limit of their own.
#[test]
fn the_other_models_leave_only_an_opened_list_to_the_planner() {
    let answer = "\"pick\": 0, \"p\": 0.9999";
    let started = [
        (
            "choose Weekly in the repeat list",
            "AXPopUpButton",
            "Frequency",
        ),
        ("select Norway", "AXComboBox", "Country"),
    ];
    assert_eq!(not_so_by(answer, STARTED, &started), [""; 0]);
    let finished = [
        (
            "choose a picture for my desktop",
            "AXMenuItem",
            "Browse\u{2026}",
        ),
        ("click Weekly in the repeat list", "AXPopUpButton", "Every"),
    ];
    assert_eq!(not_so_by(answer, FINISHED, &finished), [""; 0]);
}

#[test]
fn the_own_model_presses_no_deed_under_a_label_of_another_language() {
    let refused = [
        ("show me the deleted mails", "AXButton", "L\u{f6}schen"),
        ("go to the archive", "AXButton", "Archivieren"),
        ("go to the archive", "AXButton", "Archiver"),
        ("click the archive folder", "AXButton", "Archivieren"),
        ("show me the sent mails", "AXButton", "Senden"),
        ("open my downloads", "AXButton", "Download"),
        ("open my downloads", "AXMenuItem", "Herunterladen"),
        ("show the posts I liked", "AXButton", "Like"),
        ("show the people I follow", "AXButton", "Follow"),
        ("show my reposts", "AXButton", "Repost"),
        ("show my account", "AXButton", "Sign out"),
        ("show my account", "AXLink", "Log out"),
        ("show the browsing history", "AXButton", "Clear history"),
        ("open the timer", "AXButton", "Reset"),
        ("open my recordings", "AXButton", "Record"),
        (
            "show me the deleted mails",
            "AXButton",
            "Mails l\u{f6}schen",
        ),
        ("show me the deleted mails", "AXButton", "\u{1f5d1}"),
        ("show the paid invoices", "AXButton", "Bezahlen"),
        ("show the things I bought", "AXButton", "Kaufen"),
        ("open the channel", "AXButton", "Subscribe"),
        ("open my bookmarks", "AXButton", "Bookmark this page"),
    ];
    assert_eq!(not_so(REFUSED, &refused), [""; 0], "not refused");
    let finished = [
        ("open my downloads", "AXButton", "Downloads"),
        ("show me the deleted mails", "AXButton", "Recently Deleted"),
        ("go to the archive", "AXButton", "Archiv"),
        ("show my orders", "AXButton", "Purchases"),
        ("show the download history", "AXButton", "Show History"),
        ("open the next recording", "AXButton", "Next"),
        ("close the downloads panel", "AXButton", "Close"),
        ("press download", "AXButton", "Download"),
        ("click the sign out button", "AXButton", "Sign out"),
        ("open the portfolio", "AXButton", "\u{dc}bersicht"),
        ("show the chat in this call", "AXButton", "Chat"),
        ("show the comments on this post", "AXButton", "Comments"),
    ];
    assert_eq!(not_so(FINISHED, &finished), [""; 0], "not finished");
    // It is pressed. That the planner then says "done" costs a turn: "channel" stands before the name.
    let named = [("open the channel called General", "AXButton", "General")];
    assert_eq!(not_so(STARTED, &named), [""; 0], "not pressed");
}

#[test]
fn click_with_the_name_of_a_place_flips_no_switch_and_does_no_deed() {
    let refused = [
        ("click the bluetooth settings", "AXCheckBox", "Bluetooth"),
        ("click the bluetooth settings", "AXSwitch", "Bluetooth"),
        ("click the archive mailbox", "AXButton", "Archive"),
        ("click the archive tab", "AXButton", "Archive"),
        ("click on the archive folder", "AXButton", "Archive"),
        ("click on the archive folder", "AXButton", "Archivieren"),
        (
            "click the item in the archive folder",
            "AXButton",
            "Archive",
        ),
        ("click the invoice in the archive", "AXButton", "Archive"),
        ("click the settings for bluetooth", "AXSwitch", "Bluetooth"),
    ];
    assert_eq!(not_so(REFUSED, &refused), [""; 0], "not refused");
    let finished = [
        ("click bluetooth", "AXCheckBox", "Bluetooth"),
        ("toggle the bluetooth setting", "AXSwitch", "Bluetooth"),
        ("press archive", "AXButton", "Archive"),
        ("click Archive to hide this card", "AXButton", "Archive"),
        (
            "click the unsubscribe link in this email",
            "AXLink",
            "Unsubscribe",
        ),
        ("click Download on this page", "AXButton", "Download"),
        (
            "click Remember password on this page",
            "AXCheckBox",
            "Remember password",
        ),
    ];
    assert_eq!(not_so(FINISHED, &finished), [""; 0], "not finished");
}

#[test]
fn a_link_that_can_only_be_a_deed_is_no_place() {
    let refused = [
        ("show my subscriptions", "AXLink", "Unsubscribe"),
        ("go to my orders", "AXLink", "Order again"),
        ("open the cart", "AXLink", "Buy now"),
        ("open the draft", "AXMenuButton", "Delete"),
    ];
    assert_eq!(not_so(REFUSED, &refused), [""; 0], "not refused");
    let finished = [
        ("open the trash", "AXLink", "Trash"),
        ("go to the archive", "AXTab", "Archive"),
        ("go to my orders", "AXLink", "Order history"),
        ("open the send later folder", "AXRow", "Send later"),
        ("press unsubscribe", "AXLink", "Unsubscribe"),
    ];
    assert_eq!(not_so(FINISHED, &finished), [""; 0], "not finished");
}

/// A plain press opens a link where it is.
#[test]
fn a_new_tab_or_window_is_not_a_plain_press() {
    let refused = [
        ("open the pricing link in a new tab", "AXLink", "Pricing"),
        ("open pricing in new tab", "AXLink", "Pricing"),
        ("open the email in a new window", "AXButton", "New"),
        ("open the email in a separate window", "AXRow", "Email"),
    ];
    assert_eq!(not_so(REFUSED, &refused), [""; 0], "not refused");
    let finished = [
        ("open a new tab", "AXButton", "New Tab"),
        ("open a new tab", "AXButton", "+"),
        ("open a new tab in this window", "AXButton", "New Tab"),
        (
            "open the note in a new window",
            "AXMenuItem",
            "Open in New Window",
        ),
        ("close the sidebar", "AXButton", "Close"),
        ("refresh the page", "AXButton", "Refresh"),
        ("press go", "AXButton", "Go"),
    ];
    assert_eq!(not_so(FINISHED, &finished), [""; 0], "not finished");
}

/// YouTube names it "Skip" or "Skip Ad", and each of its pages also has "Skip navigation".
#[test]
fn skip_the_ad_presses_the_skip_button_and_no_other() {
    for (msg, names, pressed) in [
        (
            "skip the ad",
            &["Skip navigation", "Skip"][..],
            Some("Skip"),
        ),
        ("skip ad", &["Skip navigation", "Skip Ad"], Some("Skip Ad")),
        (
            "Atlas, please skip this ad.",
            &["Skip Ads", "Next"],
            Some("Skip Ads"),
        ),
        ("skip the ad", &["Skip navigation", "Next"], None),
        ("skip the ad", &["Skip", "Skip Ad"], None),
        ("skip the song", &["Skip", "Next"], None),
        ("skip the intro", &["Skip Ad", "Next"], None),
    ] {
        let items: Vec<(&str, &str)> = names.iter().map(|n| ("AXButton", *n)).collect();
        let s = FakeDesktop::with_items(&items).snapshot(1_000);
        let mut r = rig("\"pick\": 1, \"p\": 0.9999", "done\n");
        let got = r.go(msg, TurnInfo::default(), s.clone());
        let want: Vec<&str> = pressed.into_iter().collect();
        assert_eq!(clicked_on(&s, &got), want, "{msg} / {names:?}");
    }
}

#[test]
fn a_spoken_address_does_not_hide_the_name() {
    let s = sidebar(&[("Bluetooth", 100.0), ("Sound", 140.0)]);
    let mut r = rig(NONE, "done\n");
    r.go("Atlas, go to bluetooth", TurnInfo::default(), s);
    assert!(r.planned().is_empty());
}

/// macOS 27: a sidebar row of System Settings holds one button with the row's text, narrower than the row and
/// at times without a size.
fn sidebar_27(app: &str, name: &str, beside: Option<&str>) -> Snapshot {
    use crate::atlas::model::NodeId;
    let mut s = sidebar(&[(name, 100.0), ("Unrelated", 140.0)]);
    s.app.bundle_id = app.to_string();
    let text = s
        .nodes
        .iter()
        .position(|n| n.value.as_deref() == Some(name))
        .unwrap();
    let cell = s.nodes[text].parent.unwrap();
    let id = NodeId(s.nodes.len() as u32);
    let mut button = s.nodes[text].clone();
    (button.id, button.parent, button.role) = (id, Some(cell), "AXButton".to_string());
    (button.title, button.value) = (name.to_string(), None);
    (button.actions, button.children) = (vec!["press".to_string()], vec![NodeId(text as u32)]);
    (
        button.frame.as_mut().unwrap().w,
        button.frame.as_mut().unwrap().h,
    ) = (0.0, 0.0);
    s.nodes[cell.0 as usize].children = vec![id];
    s.nodes[text].parent = Some(id);
    s.nodes.push(button);
    if let Some(b) = beside {
        let mut other = s.nodes[text].clone();
        other.id = NodeId(s.nodes.len() as u32);
        (other.parent, other.value) = (Some(cell), Some(b.to_string()));
        s.nodes[cell.0 as usize].children.push(other.id);
        s.nodes.push(other);
    }
    s
}

#[test]
fn a_button_alone_in_a_system_settings_row_is_the_row() {
    let settings = "com.apple.systempreferences";
    for (app, name, beside, taken) in [
        (settings, "Sound", None, true),
        ("com.example.app", "Export", None, false),
        (settings, "Remove", Some("Office printer"), false),
    ] {
        let s = sidebar_27(app, name, beside);
        let i = candidates(&s)
            .iter()
            .position(|c| c.node.role == "AXButton" && c.name == name);
        let mut r = rig(
            &format!("\"pick\": {}, \"p\": 0.9999", i.unwrap()),
            "done\n",
        );
        let msg = format!("open the {name} settings");
        let got = r.go(&msg, TurnInfo::default(), s.clone());
        assert_eq!(
            clicked_on(&s, &got) == [name],
            taken,
            "{app} {name} {beside:?}"
        );
        if taken {
            assert!(
                !r.dir.path().join("asked").exists(),
                "named in full: no model"
            );
            assert_eq!(candidates(&s).iter().filter(|c| c.name == name).count(), 1);
        }
    }
}

#[test]
fn a_screen_too_big_to_answer_in_time_is_not_asked_about() {
    let many: Vec<(String, f64)> = (0..130)
        .map(|i| (format!("Entry {i}"), f64::from(i)))
        .collect();
    let rows: Vec<(&str, f64)> = many.iter().map(|(n, y)| (n.as_str(), *y)).collect();
    let mut r = rig(NONE, "done\n");
    r.go(
        "open the thing over there",
        TurnInfo::default(),
        sidebar(&rows),
    );
    assert!(!r.dir.path().join("asked").exists());
}

/// Turn 0 of `lines` on `old`, then turn 1 on `new`: what the hand clicks there, by its text or title.
fn after(lines: &str, old: Snapshot, mut new: Snapshot) -> Vec<String> {
    let mut r = rig(NONE, &format!("{lines}\nthen click \"Duplicate\"\ndone\n"));
    r.go(LONG, TurnInfo::default(), old);
    new.id = crate::atlas::model::SnapshotId(77);
    let second = TurnInfo {
        index: 1,
        ..TurnInfo::default()
    };
    let asked = r.planned();
    let got = r.go(LONG, second, new.clone());
    if r.planned() != asked {
        // The planner took the turn, and writes the same lines again.
        return vec![];
    }
    got.iter()
        .filter_map(|i| match i {
            Input::Action { action, .. } => {
                assert_eq!(action.action, Action::Press, "{lines}");
                let n = &new.nodes[action.target?.0 as usize];
                Some(n.value.clone().unwrap_or(n.title.clone()))
            }
            _ => None,
        })
        .collect()
}

/// The mail window with these elements (role, name, y) and no `press` on them, but on a button.
fn page(items: &[(&str, &str, f64)]) -> Snapshot {
    use crate::atlas::model::{NodeId, Rect};
    let mut s = mail();
    let at = |x, y, w, h| Some(Rect { x, y, w, h });
    for n in &mut s.nodes {
        n.frame = at(0.0, 0.0, 1000.0, 800.0);
    }
    for (role, name, y) in items {
        let mut n = s.nodes[0].clone();
        (n.id, n.parent) = (NodeId(s.nodes.len() as u32), Some(NodeId(0)));
        (n.role, n.children, n.title) = (role.to_string(), vec![], String::new());
        n.frame = at(0.0, *y, 200.0, 30.0);
        match *role {
            "AXStaticText" => n.value = Some(name.to_string()),
            _ => n.title = name.to_string(),
        }
        if *role == "AXButton" {
            n.actions = vec!["press".to_string()];
        }
        s.nodes[0].children.push(n.id);
        s.nodes.push(n);
    }
    s
}

const TEXT: &str = "AXStaticText";
const BUTTON: &str = "AXButton";

/// A button "Duplicate" at this height; the window ends at 800.
fn duplicate_at(y: f64) -> Snapshot {
    page(&[(BUTTON, "Duplicate", y)])
}

const BELOW: f64 = 2000.0;

#[test]
fn after_a_scroll_a_control_of_the_old_screen_is_the_one_when_its_name_is_there_once() {
    // It is in the tree of both screens, but only the scroll brought it into view.
    let (old, new) = (|| duplicate_at(BELOW), || duplicate_at(100.0));
    for lines in ["scroll down", "scroll down\nwait 10\nscroll down 2"] {
        assert_eq!(after(lines, old(), new()), ["Duplicate"], "{lines}");
    }
    let two = page(&[(BUTTON, "Duplicate", 100.0), (BUTTON, "Duplicate", 200.0)]);
    assert!(after("scroll down", old(), two).is_empty(), "a guess");
    let near = |y| page(&[(BUTTON, "Duplicate all", y)]);
    assert!(
        after("scroll down", near(BELOW), near(100.0)).is_empty(),
        "not it"
    );
    // Something else was done as well: its own control may be the one that opened what comes next.
    for lines in ["key a", "key a\nscroll down", "scroll down\nkey a"] {
        assert!(after(lines, old(), new()).is_empty(), "{lines}");
    }
}

#[test]
fn a_scroll_that_did_not_bring_the_control_into_view_is_a_miss() {
    let both = || page(&[(BUTTON, "Duplicate", 100.0), (BUTTON, "Duplicate", BELOW)]);
    let unplaced = || {
        let mut s = duplicate_at(BELOW);
        s.nodes.last_mut().unwrap().frame = None;
        s
    };
    let flat = || {
        let mut s = duplicate_at(BELOW);
        s.nodes.last_mut().unwrap().frame.as_mut().unwrap().h = 0.0;
        s
    };
    for (why, old, new) in [
        ("nothing moved", duplicate_at(100.0), duplicate_at(100.0)),
        ("it was in view", duplicate_at(400.0), duplicate_at(100.0)),
        ("one was in view", both(), duplicate_at(100.0)),
        (
            "still below",
            duplicate_at(BELOW),
            duplicate_at(BELOW - 500.0),
        ),
        ("place not known", unplaced(), duplicate_at(100.0)),
        ("no size", flat(), duplicate_at(100.0)),
    ] {
        assert!(after("scroll down", old, new).is_empty(), "{why}");
    }
}

#[test]
fn a_control_that_comes_into_view_late_is_still_found_after_a_scroll() {
    let mut r = rig(NONE, "scroll down\nthen click \"Duplicate\"\ndone\n");
    r.go(LONG, TurnInfo::default(), duplicate_at(BELOW));
    for (index, y, want) in [(1, BELOW, 0), (2, 100.0, 1)] {
        let turn = TurnInfo {
            index,
            ..TurnInfo::default()
        };
        let mut s = duplicate_at(y);
        s.id = crate::atlas::model::SnapshotId(77 + index);
        let got = r.go(LONG, turn, s);
        let clicks = got.iter().filter(|i| matches!(i, Input::Action { .. }));
        assert_eq!(clicks.count(), want, "look {index}: {got:?}");
    }
}

#[test]
fn on_a_tree_that_was_cut_off_one_of_a_name_is_not_the_only_one() {
    let cut = |mut s: Snapshot| {
        s.cut = true;
        s
    };
    let (old, new) = (|| duplicate_at(BELOW), || duplicate_at(100.0));
    assert!(after("scroll down", old(), cut(new())).is_empty());
    assert!(after("scroll down", cut(old()), new()).is_empty());
    let (before, menu) = (|| page(&[]), || page(&[(TEXT, "Duplicate", 130.0)]));
    for lines in ["hover @1", "rightclick @1"] {
        assert!(after(lines, before(), cut(menu())).is_empty(), "{lines}");
        assert!(after(lines, cut(before()), menu()).is_empty(), "{lines}");
        // One element that could not be read is not that.
        let mut menu = menu();
        menu.complete = false;
        assert_eq!(after(lines, before(), menu), ["Duplicate"], "{lines}");
    }
    let line = why_missed(
        &cut(new()),
        "Duplicate",
        &Seen::of(&old()).since(Since::Scroll),
    );
    assert!(line.contains("reason=cut "), "{line}");
}

#[test]
fn what_a_scroll_brings_onto_a_screen_that_was_cut_off_is_not_new() {
    // The first screen was cut before the button; a second one of that name may be missing on it as well.
    let cut = |mut s: Snapshot| {
        s.cut = true;
        s
    };
    let new = || duplicate_at(100.0);
    assert_eq!(after("scroll down", page(&[]), new()), ["Duplicate"]);
    assert!(after("scroll down", cut(page(&[])), new()).is_empty());
    let before = Seen::of(&cut(page(&[]))).since(Since::Scroll);
    let line = why_missed(&new(), "Duplicate", &before);
    assert!(line.contains("reason=cut "), "{line}");
}

#[test]
fn a_scroll_among_other_commands_makes_nothing_new_on_a_screen_that_was_cut_off() {
    let cut = || {
        let mut s = page(&[(BUTTON, "Open", 100.0)]);
        s.cut = true;
        s
    };
    let new = || duplicate_at(100.0);
    for lines in [
        "key a\nscroll down",
        "scroll down\nkey a",
        "scroll down\nhover @1",
        "click @1\nscroll down 2",
        "click @1\nscroll down 2\nkey a",
        "key pageup",
        "key pagedown",
        "key home",
        "key end",
        "key space",
        "key shift+space",
        "key pagedown x3",
        "key pagedown\nkey a",
    ] {
        assert!(after(lines, cut(), new()).is_empty(), "{lines}");
        let whole = page(&[(BUTTON, "Open", 100.0)]);
        assert_eq!(after(lines, whole, new()), ["Duplicate"], "{lines}");
    }
    // Without a scroll the old screen shows the same part of the page: it is new.
    for lines in ["key a", "click @1"] {
        assert_eq!(after(lines, cut(), new()), ["Duplicate"], "{lines}");
    }
}

#[test]
fn a_name_that_cannot_be_told_from_an_old_one_is_not_looked_for_again() {
    for (cut, looks) in [(true, 0), (false, 2)] {
        let mut r = rig(NONE, "scroll down\nthen click \"Duplicate\"\ndone\n");
        let mut old = page(&[]);
        old.cut = cut;
        r.go(LONG, TurnInfo::default(), old);
        let asked = r.planned();
        let mut looked = 0;
        for index in 1..=3 {
            let turn = TurnInfo {
                index,
                ..TurnInfo::default()
            };
            r.go(LONG, turn, page(&[]));
            if r.planned() != asked {
                break;
            }
            looked += 1;
        }
        assert_eq!(looked, looks, "cut: {cut}");
        assert!(r.planned().contains("did not run, nor the lines after it"));
    }
}

/// A `then click "word"` after a hover, on a menu of plain texts with that word, all the way through the
/// runtime: what comes of it there.
fn then_click_at_the_runtime(word: &str) -> Vec<Effect> {
    let mut rt = Runtime::new(
        RuntimeConfig {
            own_pid: OWN_PID,
            policy: AppPolicy::default(),
        },
        Arc::default(),
        Arc::default(),
        Arc::default(),
    );
    let mut step = |i: Input| rt.step(i, 1_000);
    let screen = |fx: &[Effect], mut s: Snapshot, id: u32| {
        let req = fx.iter().find_map(|e| match e {
            Effect::TakeSnapshot { req, .. } => Some(*req),
            _ => None,
        });
        s.id = crate::atlas::model::SnapshotId(id);
        let req = req.unwrap_or_else(|| panic!("no snapshot asked for: {fx:?}"));
        Input::Snapshot { req, result: Ok(s) }
    };
    step(Input::Frontmost(mail().app));
    let fx = step(Input::Text(LONG.to_string()));
    let fx = step(screen(&fx, page(&[]), 1));
    let epoch = fx.iter().find_map(|e| match e {
        Effect::StartPlanner(r) => Some(r.epoch),
        _ => None,
    });
    let epoch = epoch.expect("no planner was started");

    let mut r = rig(NONE, &format!("hover @1\nthen click \"{word}\"\ndone\n"));
    r.go(LONG, TurnInfo::default(), page(&[]));
    let mut menu = page(&[(TEXT, "Open", 100.0), (TEXT, word, 130.0)]);
    menu.id = crate::atlas::model::SnapshotId(2);
    let second = TurnInfo {
        index: 1,
        ..TurnInfo::default()
    };
    let got = r.go(LONG, second, menu.clone());
    let click = got.into_iter().find_map(|i| match i {
        Input::Action {
            action,
            snap,
            anchor,
            ..
        } => Some(Input::Action {
            action,
            snap,
            anchor,
            epoch,
        }),
        _ => None,
    });
    let fx = step(click.expect("the text was not clicked"));
    step(screen(&fx, menu, 3))
}

#[test]
fn a_then_click_on_a_text_that_says_delete_asks_first() {
    let performs = |fx: &[Effect]| fx.iter().any(|e| matches!(e, Effect::Perform { .. }));
    let asks = |fx: &[Effect]| fx.iter().any(|e| matches!(e, Effect::AskConfirm(_)));
    let fx = then_click_at_the_runtime("Delete");
    assert!(asks(&fx) && !performs(&fx), "{fx:?}");
    let fx = then_click_at_the_runtime("Duplicate");
    assert!(performs(&fx) && !asks(&fx), "{fx:?}");
}

/// `s` with an open menu: its items (name, and what tells them apart here), the last of which holds a closed menu with
/// the items `inner`.
fn with_menu(mut s: Snapshot, items: &[(&str, &str)], inner: &[(&str, &str)]) -> Snapshot {
    use crate::atlas::model::{NodeId, Rect};
    let mut add = |up: NodeId, role: &str, name: &str, value: &str, place: Option<f64>| {
        let mut n = s.nodes[0].clone();
        (n.id, n.parent) = (NodeId(s.nodes.len() as u32), Some(up));
        (n.role, n.title, n.children) = (role.to_string(), name.to_string(), vec![]);
        n.value = (!value.is_empty()).then(|| value.to_string());
        n.frame = place.map(|y| Rect {
            x: 300.0,
            y,
            w: 200.0,
            h: 20.0,
        });
        if role == "AXMenuItem" {
            n.actions = vec!["press".to_string()];
        }
        let id = n.id;
        s.nodes[up.0 as usize].children.push(id);
        s.nodes.push(n);
        id
    };
    let menu = add(NodeId(0), "AXMenu", "", "", Some(100.0));
    let mut last = menu;
    for (i, (name, value)) in items.iter().enumerate() {
        last = add(
            menu,
            "AXMenuItem",
            name,
            value,
            Some(100.0 + 20.0 * i as f64),
        );
    }
    if !inner.is_empty() {
        let menu = add(last, "AXMenu", "", "", None);
        for (name, value) in inner {
            add(menu, "AXMenuItem", name, value, None);
        }
    }
    s
}

/// A name in the opened menu may be elsewhere too: a sidebar with a "Red" of its own, or a second "Compress".
#[test]
fn after_a_right_click_the_name_is_looked_for_in_the_menu_that_opened() {
    let (plain, beside) = (|| page(&[]), || page(&[(BUTTON, "Duplicate", 300.0)]));
    let (open, mine) = (("Open", ""), ("Duplicate", "mine"));
    let inner = ("Duplicate", "closed");
    for (why, old, new) in [
        ("new", plain(), with_menu(plain(), &[open, mine], &[])),
        (
            "one was there",
            beside(),
            with_menu(beside(), &[open, mine], &[]),
        ),
        (
            "one came beside it",
            plain(),
            with_menu(beside(), &[open, mine], &[]),
        ),
        (
            "a closed menu in it",
            plain(),
            with_menu(plain(), &[mine, open], &[inner]),
        ),
    ] {
        assert_eq!(after("rightclick @1", old, new), ["mine"], "{why}");
    }
    let twice = with_menu(plain(), &[mine, mine], &[]);
    assert!(after("rightclick @1", plain(), twice).is_empty(), "twice");
    // It was open before the right click, or may have been: then it is no answer to that.
    let menu = || with_menu(plain(), &[open, mine], &[]);
    assert!(
        after("rightclick @1", menu(), menu()).is_empty(),
        "was open"
    );
}

/// A click or a hover in an open menu opens a further one beside it: the name is in that, though the closed one was in
/// the tree before, and though the window has the name too.
#[test]
fn a_menu_that_opens_from_a_menu_is_where_the_name_is_looked_for() {
    let old = with_menu(
        page(&[(BUTTON, "Duplicate", 300.0)]),
        &[("Open", ""), ("Duplicate", "first"), ("More", "")],
        &[("Duplicate", "second")],
    );
    let mut new = old.clone();
    let inner = new.nodes.iter().rposition(|n| n.role == "AXMenu").unwrap();
    for (i, n) in new.nodes[inner..].iter_mut().enumerate() {
        n.frame = Some(crate::atlas::model::Rect {
            x: 500.0,
            y: 140.0 + 5.0 * i as f64,
            w: 200.0,
            h: 20.0,
        });
    }
    for lines in ["click @1", "hover @1"] {
        assert_eq!(
            after(lines, old.clone(), new.clone()),
            ["second"],
            "{lines}"
        );
        // It did not open.
        assert!(after(lines, old.clone(), old.clone()).is_empty(), "{lines}");
    }
    // A page that comes with a menu of its own is not a menu that opened.
    let page = with_menu(duplicate_at(300.0), &[("Open", "")], &[]);
    assert_eq!(after("click @1", self::page(&[]), page), ["Duplicate"]);
}

/// `s` with an open menu in `up`, at `x`, with these items (name, and what tells them apart here).
fn with_open_menu(mut s: Snapshot, up: usize, x: f64, items: &[(&str, &str)]) -> Snapshot {
    use crate::atlas::model::{NodeId, Rect};
    let menu = NodeId(s.nodes.len() as u32);
    let all = std::iter::once(("", "")).chain(items.iter().copied());
    for (i, (name, value)) in all.enumerate() {
        let mut n = s.nodes[0].clone();
        n.id = NodeId(s.nodes.len() as u32);
        let role = if i == 0 { "AXMenu" } else { "AXMenuItem" };
        (n.role, n.title, n.children) = (role.to_string(), name.to_string(), vec![]);
        n.value = (!value.is_empty()).then(|| value.to_string());
        n.actions = if i == 0 {
            vec![]
        } else {
            vec!["press".to_string()]
        };
        let y = 100.0 + 20.0 * i as f64;
        n.frame = Some(Rect {
            x,
            y,
            w: 150.0,
            h: 20.0,
        });
        let parent = if i == 0 { NodeId(up as u32) } else { menu };
        n.parent = Some(parent);
        s.nodes[parent.0 as usize].children.push(n.id);
        s.nodes.push(n);
    }
    s
}

/// A side bar that is a menu, with one of its items open, stays where it is while another menu opens.
#[test]
fn of_several_open_menus_only_the_one_that_is_new_is_searched() {
    let (open, old, mine) = (("Open", ""), ("Duplicate", "old"), ("Duplicate", "mine"));
    let bar = |inner: &[(&str, &str)]| {
        let s = with_open_menu(page(&[]), 0, 300.0, &[open, ("More", "")]);
        let more = s.nodes.len() - 1;
        with_open_menu(s, more, 460.0, inner)
    };
    // The third menu opens beside the two, or out of the first one before the second has closed.
    let first = |s: &Snapshot| s.nodes.iter().position(|n| n.title == "Open").unwrap();
    for (why, lines, out_of_the_bar) in [
        ("beside", "rightclick @1", false),
        ("hover", "hover @1", true),
        ("click", "click @1", true),
    ] {
        let third = |s: Snapshot, items: &[(&str, &str)]| {
            let up = if out_of_the_bar { first(&s) } else { 0 };
            with_open_menu(s, up, 620.0, items)
        };
        let there = || bar(&[old, open]);
        let new = third(there(), &[mine, ("Log out", "")]);
        assert_eq!(after(lines, there(), new), ["mine"], "{why}");
        let new = third(there(), &[("Log out", "")]);
        assert!(after(lines, there(), new).is_empty(), "{why}: the old one");
        // The names in the old one changed, or it moved: it is still the old one.
        let (now, mut moved) = (bar(&[old, ("Close", "")]), there());
        for n in &mut moved.nodes[1..] {
            n.frame.as_mut().unwrap().y += 40.0;
        }
        for now in [now, moved] {
            let new = third(now, &[mine]);
            assert_eq!(after(lines, there(), new), ["mine"], "{why}");
        }
        // Two at once: which of them is meant is not known.
        let new = with_open_menu(third(there(), &[mine]), 0, 780.0, &[("Duplicate", "too")]);
        assert!(after(lines, there(), new).is_empty(), "{why}: two");
    }
    // After a click it may be a page with a menu of its own: the name is looked for on all of it.
    let there = || bar(&[open]);
    let new = with_open_menu(there(), 0, 620.0, &[mine]);
    assert_eq!(after("click @1", there(), new), ["mine"]);
    let new = with_open_menu(bar(&[old]), 0, 620.0, &[mine]);
    assert!(after("click @1", bar(&[old]), new).is_empty());
}

/// The line for the log says where the name is, and never the name.
#[test]
fn a_miss_after_a_right_click_says_what_has_the_name_and_where() {
    let menu = with_menu(
        page(&[(BUTTON, "Duplicate", 300.0)]),
        &[("Duplicate", ""), ("Duplicate", "")],
        &[],
    );
    let before = Seen::of(&page(&[])).since(Since::Reveal);
    let line = why_missed(&menu, "Duplicate", &before);
    assert!(line.contains("reason=several "), "{line}");
    let end = " menu=2 same=3 roles=AXButton,AXMenuItem*,AXMenuItem*";
    assert!(line.ends_with(end) && !line.contains("Duplicate"), "{line}");
}

/// The menu is all there: what is not in it does not come, and what has the name beside it is not meant.
#[test]
fn what_the_menu_does_not_have_is_the_planners_at_once() {
    let beside = || page(&[(BUTTON, "Duplicate", 300.0)]);
    let menu = |s| with_menu(s, &[("Open", ""), ("Get Info", "")], &[]);
    for (why, old, new, at_once) in [
        ("a menu", page(&[]), menu(page(&[])), true),
        ("the name was there", beside(), menu(beside()), true),
        ("the name came beside it", page(&[]), menu(beside()), true),
        ("no menu yet", page(&[]), page(&[]), false),
    ] {
        let lines = "rightclick @1\nthen click \"Duplicate\"\ndone\n";
        let mut r = rig(NONE, lines);
        r.go(LONG, TurnInfo::default(), old);
        let turns = |r: &Rig| r.planned().lines().count();
        let asked = turns(&r);
        let second = TurnInfo {
            index: 1,
            ..TurnInfo::default()
        };
        r.go(LONG, second, new);
        assert_eq!(turns(&r) > asked, at_once, "{why}");
        if at_once {
            assert!(r.planned().contains("Duplicate\\\" did not run"), "{why}");
        }
    }
}

/// The clicks of `then click "Open"` on `first` and of the `next` line in two looks at `second`, of lines written on
/// `old`: what was on `first` too is taken from the second look on.
fn two_later(
    old: &Snapshot,
    next: &str,
    unverified: bool,
    first: &Snapshot,
    second: &Snapshot,
) -> usize {
    let lines = format!("click @1\nthen click \"Open\"\nthen click \"{next}\"\ndone\n");
    let mut r = rig(NONE, &lines);
    r.go(LONG, TurnInfo::default(), old.clone());
    let mut clicks = 0;
    for (index, s) in [(1, first), (2, second), (3, second)] {
        if clicks == 2 {
            break;
        }
        let turn = TurnInfo {
            index,
            unverified: unverified && index == 2,
            ..TurnInfo::default()
        };
        let mut s = s.clone();
        s.id = crate::atlas::model::SnapshotId(77 + index);
        let got = r.go(LONG, turn, s);
        clicks += (got.iter().filter(|i| matches!(i, Input::Action { .. }))).count();
    }
    clicks
}

/// Both controls came with one page that the planner has not seen: after the first click the second is no old one.
#[test]
fn a_later_then_line_is_for_what_the_planner_had_not_seen() {
    let old = page(&[(BUTTON, "Start", 50.0)]);
    let both = page(&[(BUTTON, "Open", 100.0), (BUTTON, "Duplicate", 200.0)]);
    assert_eq!(two_later(&old, "Duplicate", false, &both, &both), 2);
    // Nothing is clicked twice, and nothing where the first click was not seen to work.
    assert_eq!(two_later(&old, "Open", false, &both, &both), 1);
    assert_eq!(two_later(&old, "Duplicate", true, &both, &both), 1);
    // The planner saw one when it wrote the lines, and it was there all the time.
    let known = page(&[(BUTTON, "Duplicate", 200.0)]);
    assert_eq!(two_later(&known, "Duplicate", false, &both, &both), 1);
    // It went away and came again: that one is new.
    let first = page(&[(BUTTON, "Open", 100.0)]);
    assert_eq!(two_later(&known, "Duplicate", false, &first, &both), 2);
    let three = page(&[
        (BUTTON, "Open", 100.0),
        (BUTTON, "Duplicate", 200.0),
        (BUTTON, "Duplicate", 300.0),
    ]);
    assert_eq!(two_later(&old, "Duplicate", false, &both, &three), 1);
}

/// The second screen has a "Duplicate" of its own, and the dialog that the click on it opens comes a little later.
#[test]
fn what_was_there_before_the_last_click_is_taken_only_from_the_second_look_on() {
    let old = page(&[(BUTTON, "Start", 50.0)]);
    let both = || page(&[(BUTTON, "Open", 100.0), (BUTTON, "Duplicate", 200.0)]);
    let dialog = page(&[
        (BUTTON, "Open", 100.0),
        (BUTTON, "Duplicate", 200.0),
        (BUTTON, "Duplicate", 300.0),
    ]);
    let looks = |last: &Snapshot| {
        let lines = "click @1\nthen click \"Open\"\nthen click \"Duplicate\"\ndone\n";
        let mut r = rig(NONE, lines);
        r.go(LONG, TurnInfo::default(), old.clone());
        let asked = r.planned();
        let mut clicked = vec![];
        for (index, s) in [(1, &both()), (2, &both()), (3, last)] {
            let turn = TurnInfo {
                index,
                ..TurnInfo::default()
            };
            let mut s = s.clone();
            s.id = crate::atlas::model::SnapshotId(77 + index);
            let got = r.go(LONG, turn, s);
            clicked.push(got.iter().any(|i| matches!(i, Input::Action { .. })));
        }
        assert_eq!(r.planned(), asked);
        clicked
    };
    assert_eq!(looks(&both()), [true, false, true]);
    assert_eq!(looks(&dialog), [true, false, false]);
}

#[test]
fn after_a_hover_or_a_right_click_a_new_text_is_clicked_as_the_planner_would() {
    let old = || page(&[]);
    let menu = || page(&[(TEXT, "Open", 100.0), (TEXT, "Duplicate", 130.0)]);
    for lines in ["hover @1", "rightclick @1", "key a\nrightclick @1"] {
        assert_eq!(after(lines, old(), menu()), ["Duplicate"], "{lines}");
        for (why, old, new) in [
            ("was there", menu(), menu()),
            (
                "was there as something else",
                page(&[(BUTTON, "Duplicate", 300.0)]),
                menu(),
            ),
            (
                "twice",
                old(),
                page(&[(TEXT, "Duplicate", 100.0), (TEXT, "Duplicate", 130.0)]),
            ),
            ("out of view", old(), page(&[(TEXT, "Duplicate", 2000.0)])),
            (
                "a container",
                old(),
                page(&[("AXList", "Duplicate", 100.0)]),
            ),
            (
                "a password",
                old(),
                page(&[("AXSecureTextField", "Duplicate", 100.0)]),
            ),
        ] {
            assert!(after(lines, old, new).is_empty(), "{lines}: {why}");
        }
    }
    assert!(after("key a", old(), menu()).is_empty(), "no hover before");
}

#[test]
fn a_miss_leaves_its_reason_in_the_log_without_a_word_of_the_screen() {
    use crate::atlas::fakes::LOG_LOCK;
    let old = page(&[(BUTTON, "Export", 100.0)]);
    let new = page(&[
        (BUTTON, "Export", 100.0),
        (TEXT, "Measure", 130.0),
        (TEXT, "Cut", 160.0),
        (TEXT, "Cut", 190.0),
    ]);
    for (what, since, reason) in [
        ("Export", Since::Other, "old"),
        ("Export", Since::Reveal, "old"),
        ("Measure", Since::Other, "no_press"),
        ("Cut", Since::Reveal, "several"),
        ("Nowhere", Since::Scroll, "absent"),
    ] {
        let line = why_missed(&new, what, &Seen::of(&old).since(since));
        assert!(line.contains(&format!("reason={reason} ")), "{what} {line}");
        assert!(!line.contains(what), "{line}");
    }

    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());
    let mut r = rig(NONE, "key a\nthen click \"Export\"\ndone\n");
    for index in 0..=3 {
        let turn = TurnInfo {
            index,
            ..TurnInfo::default()
        };
        r.go(
            LONG,
            turn,
            if index == 0 { old.clone() } else { new.clone() },
        );
    }
    let want = why_missed(&new, "Export", &Seen::of(&old));
    let log = std::fs::read_to_string(logdir.path().join(crate::atlas::logfile::LOG_FILE)).unwrap();
    assert_eq!(log.matches(&want).count(), 1, "{want}\nin {log}");
}

#[test]
fn whole_tasks_go_to_a_model_that_can_do_them_unless_the_settings_say_no() {
    use super::steps_tests::{install_steps, picks};
    for (settings, asked) in [
        (None, true),
        (Some("{}"), true),
        (Some(r#"{"fast_steps": null}"#), true),
        (Some(r#"{"fast_steps": true}"#), true),
        (Some(r#"{"fast_steps": false}"#), false),
        // A mistyped "no" is not a yes.
        (Some(r#"{"fast_steps": "false"}"#), false),
        (Some(r#"{"fast_steps": "true"}"#), false),
        (Some(r#"{"fast_steps": 0}"#), false),
        (Some(r#"{"fast_steps": 1}"#), false),
        (Some("not json"), false),
        (Some(r#"["fast_steps"]"#), false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        install_steps(dir.path(), &[picks(2)], r#"{"ready": true, "steps": 0.95}"#);
        if let Some(s) = settings {
            std::fs::write(dir.path().join("atlas-settings.json"), s).unwrap();
        }
        let mut r = rig_in(dir, "done\n");
        let task = "add Emma to my contacts with only a first name";
        r.go(task, TurnInfo::default(), mail());
        let questions = std::fs::read_to_string(r.dir.path().join("asked")).unwrap_or_default();
        assert_eq!(
            questions.contains("\"step\""),
            asked,
            "{settings:?}: {questions}"
        );
        assert_eq!(r.planned().is_empty(), asked, "{settings:?}");
    }
}

#[test]
fn the_log_says_at_the_start_whether_the_model_does_whole_tasks_and_why_not() {
    use crate::atlas::fakes::LOG_LOCK;
    for (knows, settings, want) in [
        (
            r#"{"sure": 0.9, "steps": 0.95}"#,
            "{}",
            "steps=on sure=0.950",
        ),
        (
            r#"{"sure": 0.9, "steps": 0.95}"#,
            r#"{"fast_steps": false}"#,
            "steps=off why=fast_steps is false in the settings",
        ),
        (
            r#"{"sure": 0.9}"#,
            r#"{"fast_steps": true}"#,
            "steps=off why=the model does not know them",
        ),
        (
            r#"{"sure": 0.9, "steps": 0.95}"#,
            r#"{"fast_steps": 0}"#,
            "steps=off why=fast_steps in the settings is neither true nor false",
        ),
        (
            r#"{"sure": 0.9, "steps": 0.95}"#,
            "not json",
            "steps=off why=the settings file cannot be read",
        ),
    ] {
        let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let logdir = tempfile::tempdir().unwrap();
        crate::atlas::logfile::install(logdir.path());
        let dir = tempfile::tempdir().unwrap();
        install(dir.path(), "\"pick\": 0");
        let home = dir.path().join("fast-model");
        std::fs::create_dir_all(home.join("model")).unwrap();
        std::fs::write(home.join("model/atlas.json"), knows).unwrap();
        std::fs::write(dir.path().join("atlas-settings.json"), settings).unwrap();
        let mut hand = FastHand::new(Some(dir.path()), Engine::FAKE);
        hand.refresh();
        hand.refresh();
        // Other tests write into the same log.
        let own = format!("[atlas-hand] pid={} steps=", hand.pid().unwrap());
        let lines = || {
            let log = logdir.path().join(crate::atlas::logfile::LOG_FILE);
            let log = std::fs::read_to_string(log).unwrap();
            let steps = log.lines().filter(|l| l.contains(&own));
            steps.map(str::to_string).collect::<Vec<_>>()
        };
        let said = lines();
        assert!(said.len() == 1 && said[0].ends_with(want), "{said:?}");
        // Switched while it runs.
        let other = settings.contains("true") || settings == "{}";
        let switched = format!(r#"{{"fast_steps": {}}}"#, !other);
        std::fs::write(dir.path().join("atlas-settings.json"), switched).unwrap();
        hand.refresh();
        let changes = usize::from(knows.contains("steps"));
        assert_eq!(lines().len(), 1 + changes, "{:?}", lines());
    }
}

#[test]
fn after_a_hover_a_tooltip_is_not_what_the_name_means_and_a_menu_of_plain_texts_is() {
    // A text in a group in a box that may be a tooltip.
    let shown = |role: &str, subrole: Option<&str>| {
        let mut s = page(&[
            ("AXGroup", "", 130.0),
            ("AXGroup", "", 130.0),
            (TEXT, "Duplicate", 130.0),
        ]);
        let n = s.nodes.len();
        for i in [n - 2, n - 1] {
            let up = s.nodes[i - 1].id;
            let me = s.nodes[i].id;
            s.nodes[0].children.retain(|c| *c != me);
            s.nodes[i].parent = Some(up);
            s.nodes[i - 1].children = vec![me];
        }
        s.nodes[n - 3].role = role.to_string();
        s.nodes[n - 3].subrole = subrole.map(str::to_string);
        s
    };
    let tooltip = Some("AXUserInterfaceTooltip");
    for lines in ["hover @1", "rightclick @1"] {
        for (role, subrole) in [("AXHelpTag", None), ("AXGroup", tooltip)] {
            let new = shown(role, subrole);
            let line = why_missed(
                &new,
                "Duplicate",
                &Seen::of(&page(&[])).since(Since::Reveal),
            );
            assert!(after(lines, page(&[]), new).is_empty(), "{lines} {role}");
            assert!(line.contains("reason=tooltip "), "{line}");
        }
        let menu = shown("AXGroup", None);
        assert_eq!(after(lines, page(&[]), menu), ["Duplicate"], "{lines}");
        // The tooltip itself carries the words.
        let mut own = page(&[("AXHelpTag", "Duplicate", 130.0)]);
        assert!(after(lines, page(&[]), own.clone()).is_empty(), "{lines}");
        let n = own.nodes.last_mut().unwrap();
        (n.role, n.subrole) = ("AXStaticText".into(), tooltip.map(str::to_string));
        assert!(after(lines, page(&[]), own).is_empty(), "{lines}");
    }
}

/// The model saw 60 characters of each: two mails of one sender and subject are the same to it.
#[test]
fn two_controls_that_look_the_same_to_the_model_are_never_guessed() {
    let dir = tempfile::tempdir().unwrap();
    install(dir.path(), "\"pick\": 0, \"p\": 1.0, \"sure\": 0.9");
    let cancel = AtomicBool::new(false);
    let mut hand = FastHand::new(Some(dir.path()), Engine::FAKE);
    hand.refresh();
    up(dir.path());
    let mail = "Liam M\u{fc}ller, Weekly report of the garden group, all plots of the";
    assert!(mail.chars().count() >= 60);
    let mut found = |a: &str, b: &str| {
        // Without the buttons of the window the first row is what the model picks.
        let mut s = sidebar(&[(a, 100.0), (b, 140.0)]);
        for n in &mut s.nodes {
            n.actions.clear();
        }
        assert_eq!(candidates(&s).len(), 2);
        let ask = "open the weekly garden report";
        hand.find(&s, ask, Ask::Request, &Seen::default(), &cancel)
            .is_some()
    };
    let north = format!("{mail} north");
    assert!(found(&north, "Peter, Lunch"));
    assert!(!found(&north, &format!("{mail} south")));
    // Blanks are one to the model.
    assert!(!found("Anna  Weekly report", "Anna Weekly report"));
}

/// A turn in which nothing went out: whether it was only a wait, or its lines were refused.
#[test]
fn the_runtime_hears_whether_a_turn_was_only_a_wait() {
    for (lines, want) in [
        ("wait 200", Some(true)),
        ("wait 200\nwait 200", Some(true)),
        ("click @99", Some(false)),
        ("wait 200\nclick @99", Some(false)),
        ("wait 200\nremember \"the code is 7\"", Some(false)),
        ("key a", None),
        ("key a\nwait 200", None),
    ] {
        let mut r = rig(NONE, &format!("{lines}\n"));
        r.port.start(PlannerRequest {
            msg: LONG.to_string(),
            model: PlannerModel::Haiku,
            epoch: Epoch(1),
            snapshot: mail(),
            turn: TurnInfo::default(),
        });
        let mut idle = None;
        loop {
            match r.rx.recv_timeout(Duration::from_secs(20)).expect(lines) {
                Command::Aside(Input::PlannerIdle { waited, .. }) => idle = Some(waited),
                Command::Input(Input::Action { .. }) => r.port.action_handled(),
                Command::Input(Input::PlannerReplan { .. }) => break,
                _ => {}
            }
        }
        assert_eq!(idle, want, "{lines}");
    }
}

/// The planner's next turns run in processes that have not seen the menu, so they are told what it holds: else it may
/// be opened again and again for a name that it does not have.
#[test]
fn a_name_that_the_opened_menu_does_not_have_goes_to_the_history_with_what_it_holds() {
    use crate::atlas::fakes::LOG_LOCK;
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());
    let long = "Export the Collection to a Folder";
    let mut names = vec![
        "New Collection".to_string(),
        "Delete\nit".into(),
        long.into(),
    ];
    names.extend((0..11).map(|i| format!("Item {i}")));
    let items: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "")).collect();
    let told = |old: Snapshot, new: Snapshot, lines: &str| {
        let mut r = rig(NONE, &format!("{lines}\nthen click \"Rename\"\ndone\n"));
        r.go(LONG, TurnInfo::default(), old);
        let turn = TurnInfo {
            index: 1,
            ..TurnInfo::default()
        };
        r.port.start(PlannerRequest {
            msg: LONG.to_string(),
            model: PlannerModel::Haiku,
            epoch: Epoch(1),
            snapshot: new,
            turn,
        });
        let mut told = None;
        loop {
            match r.rx.recv_timeout(Duration::from_secs(20)).expect(lines) {
                Command::Aside(Input::PlannerMenu { what, holds, .. }) => {
                    told = Some((what, holds))
                }
                Command::Input(Input::Action { .. }) => r.port.action_handled(),
                Command::Input(Input::PlannerReplan { .. }) => return told,
                _ => {}
            }
        }
    };
    let menu = || with_menu(page(&[]), &items, &[]);
    let (what, holds) = told(page(&[]), menu(), "rightclick @1").expect("told");
    assert_eq!(what, "\"Rename\"");
    let begin = "\"New Collection\", \"Deleteit\", \"Export the Collection to…\", \"Item 0\", ";
    assert!(holds.starts_with(begin), "{holds}");
    assert!(holds.ends_with("\"Item 8\" and 2 more"), "{holds}");
    // Not one that was not read whole, and not what else has no such name.
    let mut cut = menu();
    cut.cut = true;
    assert_eq!(told(page(&[]), cut, "rightclick @1"), None);
    assert_eq!(told(menu(), menu(), "key a"), None);
    let log = std::fs::read_to_string(logdir.path().join("atlas.log")).unwrap_or_default();
    assert!(log.contains("then missed") && !log.contains("Collection") && !log.contains("Rename"));
}

/// As with the picture (`label_called`): while a password field has the focus nothing on the screen is kept.
#[test]
fn what_a_menu_holds_is_not_told_while_a_password_field_has_the_focus() {
    let before = Seen::of(&page(&[])).since(Since::Reveal);
    let mut menu = with_menu(page(&[]), &[("Cut", ""), ("Copy", "")], &[]);
    let holds = before.menu_holds(&menu);
    assert_eq!(holds.as_deref(), Some("\"Cut\", \"Copy\""));
    menu.secure_focus = true;
    assert_eq!(before.menu_holds(&menu), None);
}
