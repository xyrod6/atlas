//! What a planner's click on a bare point is called (`resolver::AtPoint`), and `then click "name"` for a name that
//! only the picture has. The looks at the screen are a fake; `mac::names` tests the real reader.

use crate::atlas::plan::backend::PlannerChoice;
use crate::atlas::plan::model_process::Engine;
use crate::provider::tests::FakeKeys;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::port::{PlannerDeps, PlannerDriver};
use super::process::ProcessConfig;
use crate::atlas::action::Action;
use crate::atlas::capture::{CaptureError, Capturer, Shot, Word};
use crate::atlas::executor::{Clock, Command};
use crate::atlas::fakes::FakeDesktop;
use crate::atlas::model::{Epoch, Node, Rect, Snapshot, SnapshotId};
use crate::atlas::resolver::SEEN;
use crate::atlas::runtime::{Input, PlannerModel, PlannerPort, PlannerRequest, TurnInfo};
use crate::atlas::usage::Limits;

const SCREEN: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 1000.0,
    h: 800.0,
};

/// A screen of one point a pixel, with these elements under every point and these words on it.
#[derive(Default)]
struct Screen {
    elements: Vec<Node>,
    words: Vec<Word>,
    asked: Mutex<Vec<&'static str>>,
    warmed: Mutex<u32>,
}

impl Capturer for Screen {
    fn capture(&self, _: Option<i32>) -> Result<Shot, CaptureError> {
        Ok(Shot::without_picture(&SCREEN))
    }

    fn elements_at(&self, pid: i32, _: f64, _: f64) -> Option<Vec<Node>> {
        assert_eq!(pid, mail().app.pid);
        self.asked.lock().unwrap().push("elements");
        Some(self.elements.clone())
    }

    fn warm(&self) {
        *self.warmed.lock().unwrap() += 1;
    }

    fn words(&self, _: i32, near: Option<(f64, f64)>) -> Vec<Word> {
        let what = near.map_or("window", |_| "near");
        self.asked.lock().unwrap().push(what);
        self.words.clone()
    }
}

fn word(text: &str, x: f64, y: f64) -> Word {
    Word {
        text: text.into(),
        rect: Rect {
            x,
            y,
            w: 40.0,
            h: 12.0,
        },
        line: y as usize,
    }
}

/// The point of a click, and role and name of its anchor.
type Clicked = ((f64, f64), Option<(String, String)>);

struct FixedClock;
impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        1_000_000
    }
}

struct Rig {
    dir: tempfile::TempDir,
    port: PlannerDriver,
    rx: Receiver<Command>,
    screen: Arc<Screen>,
}

/// A planner that always says `planner`, on `screen`; with `hand`, `then` lines work (its model finds nothing).
fn rig(planner: &str, screen: Screen, hand: bool) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().display().to_string();
    if hand {
        let home = dir.path().join("fast-model");
        std::fs::create_dir_all(home.join("venv/bin")).unwrap();
        std::fs::create_dir_all(home.join("model")).unwrap();
        super::process_tests::fake_program(
            &home.join("venv/bin/python"),
            &format!("#!/bin/sh\necho '{{\"ready\": true}}'\n: > '{out}/up'\nn=0\nwhile read -r l; do n=$((n+1)); echo \"{{\\\"id\\\": $n, \\\"pick\\\": null, \\\"p\\\": 0.1}}\"; done\n"),
        );
    }
    let delta = serde_json::json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":planner}}});
    let result =
        serde_json::json!({"type":"result","subtype":"success","is_error":false,"result":planner});
    let program = dir.path().join("claude");
    super::process_tests::fake_program(
        &program,
        &format!("#!/bin/sh\nwhile read -r l; do printf '%s\\n' \"$l\" >> '{out}/planned'\ncat <<'EOF'\n{delta}\n{result}\nEOF\ndone\n"),
    );
    std::fs::create_dir(dir.path().join("runs")).unwrap();
    let (tx, rx) = channel();
    let mut process = ProcessConfig::new("SYSTEM".to_string());
    process.program = program;
    process.run_base = dir.path().join("runs");
    process.watchdog_interval = "0.1".to_string();
    process.first_delta_timeout = Duration::from_secs(20);
    let screen = Arc::new(screen);
    let port = PlannerDriver::new(PlannerDeps {
        commands: tx,
        process,
        clock: Arc::new(FixedClock),
        data_dir: Some(dir.path().to_path_buf()),
        limits: Limits::default(),
        warm_spare: false,
        keys: Arc::new(FakeKeys::default()),
        engine: Engine::FAKE,
        capturer: Some(screen.clone()),
        choice: PlannerChoice::sonnet(),
    });
    if hand {
        super::hand_tests::up(dir.path());
    }
    Rig {
        dir,
        port,
        rx,
        screen,
    }
}

/// The mail window, which knows no place of any of its controls but Reply's: (300, 400, 80 x 20).
fn mail() -> Snapshot {
    let mut s = FakeDesktop::mail().snapshot(1_000);
    s.nodes[0].frame = Some(SCREEN);
    s.nodes[2].frame = Some(Rect {
        x: 300.0,
        y: 400.0,
        w: 80.0,
        h: 20.0,
    });
    s
}

impl Rig {
    /// The clicks of turn `index` on `snapshot`.
    fn turn(&mut self, index: u32, mut snapshot: Snapshot) -> Vec<Clicked> {
        snapshot.id = SnapshotId(70 + index);
        self.port.start(PlannerRequest {
            msg: "please do the thing that we talked about with the picture yesterday".into(),
            model: PlannerModel::Haiku,
            epoch: Epoch(3),
            snapshot,
            turn: TurnInfo {
                index,
                ..TurnInfo::default()
            },
        });
        let end = Instant::now() + Duration::from_secs(30);
        let mut got = Vec::new();
        while Instant::now() < end {
            match self.rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Command::Input(Input::Action { action, anchor, .. })) => {
                    assert_eq!(action.target, None);
                    let Action::ClickAt { x, y, .. } = action.action else {
                        panic!("{action:?}");
                    };
                    let id = anchor.map(|a| {
                        assert_eq!(a.identity.identifier, SEEN);
                        (a.identity.role, a.identity.title)
                    });
                    got.push(((x, y), id));
                    self.port.action_handled();
                }
                Ok(Command::Input(
                    Input::PlannerReplan { .. }
                    | Input::PlannerRefusedDone { .. }
                    | Input::PlannerDone { .. }
                    | Input::PlannerSaidDone { .. },
                )) => break,
                _ => {}
            }
        }
        got
    }

    fn asked(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.screen.asked.lock().unwrap())
    }
}

fn named(role: &str, name: &str) -> Option<(String, String)> {
    Some((role.into(), name.into()))
}

#[test]
fn a_point_on_a_control_of_the_tree_needs_no_look() {
    let mut r = rig("click 340 410\n", Screen::default(), false);
    assert_eq!(
        r.turn(0, mail()),
        [((340.0, 410.0), named("AXButton", "Reply"))]
    );
    assert!(r.asked().is_empty());
}

#[test]
fn the_element_at_the_point_comes_before_the_text_in_the_picture() {
    let mut button = mail().nodes[2].clone();
    button.title = "Grid".into();
    let screen = Screen {
        elements: vec![button],
        words: vec![word("Tiles", 600.0, 500.0)],
        ..Screen::default()
    };
    let mut r = rig("click 610 505\n", screen, false);
    assert_eq!(
        r.turn(0, mail()),
        [((610.0, 505.0), named("AXButton", "Grid"))]
    );
    assert_eq!(r.asked(), ["elements"]);
}

#[test]
fn the_port_reads_a_point_again_for_an_approved_click() {
    // "Send" was read as a text; the element there and the text there now, and whether that is still it.
    for (element, text, still) in [
        (None, "Send", true),
        (None, "SEND…", true),
        (None, "Delete", false),
        (None, "Send all", false),
        (Some("Send"), "", true),
        (Some("Submit form"), "Send", true),
        (Some("Submit form"), "Delete", false),
        (Some("Delete"), "", false),
    ] {
        let mut button = mail().nodes[2].clone();
        button.title = element.unwrap_or_default().into();
        let screen = Screen {
            elements: element.map(|_| button).into_iter().collect(),
            words: vec![word(text, 600.0, 500.0)],
            ..Screen::default()
        };
        let mut r = rig("done\n", screen, false);
        let pid = mail().app.pid;
        let at = |r: &mut Rig, x| r.port.read_point(pid, x, 505.0, "Send");
        assert_eq!(at(&mut r, 610.0), still, "{element:?} {text}");
        assert!(element.is_some() || !at(&mut r, 10.0), "beside it");
    }
}

#[test]
fn what_stands_in_a_box_is_not_read_again_either() {
    for (role, subrole) in [
        ("AXTextField", None),
        ("AXSearchField", None),
        ("AXTextField", Some("AXSecureTextField")),
    ] {
        let mut field = mail().nodes[2].clone();
        (field.role, field.title) = (role.into(), String::new());
        field.subrole = subrole.map(str::to_string);
        let screen = Screen {
            elements: vec![field],
            words: vec![word("Send", 600.0, 500.0)],
            ..Screen::default()
        };
        let mut r = rig("done\n", screen, false);
        assert!(!r.port.read_point(mail().app.pid, 610.0, 505.0, "Send"));
        assert_eq!(r.asked(), ["elements"], "{role}");
    }
}

#[test]
fn a_symbol_is_only_the_same_symbol() {
    let screen = Screen {
        words: vec![word("✕", 600.0, 500.0)],
        ..Screen::default()
    };
    let mut r = rig("done\n", screen, false);
    let pid = mail().app.pid;
    assert!(r.port.read_point(pid, 610.0, 505.0, "✕"));
    assert!(!r.port.read_point(pid, 610.0, 505.0, "✓"));
}

#[test]
fn the_reader_is_warmed_up_when_the_planner_gets_its_first_task() {
    let mut r = rig("click 340 410\n", Screen::default(), false);
    assert_eq!(*r.screen.warmed.lock().unwrap(), 0);
    r.turn(0, mail());
    r.turn(1, mail());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(*r.screen.warmed.lock().unwrap(), 1);
}

#[test]
fn after_another_command_the_tree_is_old_and_what_is_there_now_counts() {
    let mut item = mail().nodes[2].clone();
    (item.role, item.title) = ("AXMenuItem".into(), "Sort by date".into());
    let screen = Screen {
        elements: vec![item],
        ..Screen::default()
    };
    let mut r = rig("click 340 410\nclick 340 415\n", screen, false);
    let got = r.turn(0, mail());
    assert_eq!(got[0].1, named("AXButton", "Reply"));
    assert_eq!(got[1].1, named("AXMenuItem", "Sort by date"));
}

#[test]
fn a_point_no_element_names_is_called_by_the_text_there() {
    let screen = || Screen {
        words: vec![word("Moves", 600.0, 500.0)],
        ..Screen::default()
    };
    let mut r = rig("click 610 505\nclick 100 100\n", screen(), false);
    assert_eq!(
        r.turn(0, mail()),
        [
            ((610.0, 505.0), named("AXStaticText", "Moves")),
            ((100.0, 100.0), None)
        ]
    );
    assert_eq!(r.asked(), ["elements", "near", "elements", "near"]);
    // While a password field is in use nothing is read.
    let mut s = mail();
    s.secure_focus = true;
    let mut r = rig("click 610 505\n", screen(), false);
    assert_eq!(r.turn(0, s), [((610.0, 505.0), None)]);
    assert!(r.asked().is_empty());
}

#[test]
fn a_text_box_without_a_name_is_not_read() {
    let mut field = mail().nodes[2].clone();
    (field.role, field.title) = ("AXTextField".into(), String::new());
    let screen = Screen {
        elements: vec![field],
        words: vec![word("Send", 600.0, 500.0)],
        ..Screen::default()
    };
    let mut r = rig("click 610 505\n", screen, false);
    assert_eq!(
        r.turn(0, mail()),
        [((610.0, 505.0), named("AXTextField", ""))]
    );
    assert_eq!(r.asked(), ["elements"]);
}

/// The clicks of turn 1 after a turn 0 that ends with `then click "Export"`, on a screen with `words`.
fn then_export(words: Vec<Word>, tree: Snapshot) -> (Vec<Clicked>, Rig) {
    let screen = Screen {
        words,
        ..Screen::default()
    };
    let mut r = rig("click 100 100\nthen click \"Export\"\n", screen, true);
    r.turn(0, mail());
    r.asked();
    // Nothing in the tree is looked for more than once: the control may still come up.
    let mut got = Vec::new();
    for _ in 0..3 {
        got = r.turn(1, tree.clone());
        if !got.is_empty() {
            break;
        }
    }
    (got, r)
}

#[test]
fn a_name_that_no_control_has_is_clicked_where_the_one_label_says_it() {
    let words = vec![word("Export", 600.0, 500.0), word("Cancel", 500.0, 500.0)];
    let (got, r) = then_export(words, mail());
    assert_eq!(got, [((620.0, 506.0), named("AXStaticText", "Export"))]);
    assert_eq!(r.asked(), ["window"], "found once, and not looked up again");
    let planned = std::fs::read_to_string(r.dir.path().join("planned")).unwrap();
    assert_eq!(planned.lines().count(), 1, "no planner turn");
}

#[test]
fn two_labels_of_that_name_are_the_planners_to_tell_apart() {
    let words = vec![word("Export", 600.0, 500.0), word("Export", 600.0, 100.0)];
    let (got, r) = then_export(words, mail());
    let at = (620.0, 506.0);
    assert!(got.iter().all(|(p, _)| *p != at), "{got:?}");
    let planned = std::fs::read_to_string(r.dir.path().join("planned")).unwrap();
    assert_eq!(planned.lines().count(), 2, "the planner looks for itself");
    assert!(planned.contains("did not run"));
}
