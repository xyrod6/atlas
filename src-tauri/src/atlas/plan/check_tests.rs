//! Spec of the planner's one look before Atlas says "Done" on the word of the small model alone (`Worker::check`).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::commands_tests::{asked, at, command, key, led_as, screen, READY, TWO};
use super::hand_tests::{said_done, Rig};
use super::menu::Command as Entry;
use super::port::END_CHECK;
use super::steps_tests::{picks, writes};
use crate::atlas::action::Action;
use crate::atlas::capture::{CaptureError, Capturer, Shot};
use crate::atlas::executor::Command;
use crate::atlas::fakes::LOG_LOCK;
use crate::atlas::logfile;
use crate::atlas::model::{Epoch, Rect, Snapshot};
use crate::atlas::runtime::{
    InkShape, Input, PlannerEnd, PlannerModel, PlannerPort, PlannerRequest, TurnInfo, UiEvent,
};

const ENDS: &str = r#"{"ready": true, "steps": 0.95, "commands": true, "ends": true}"#;
const PRESSED: &str = "turn 0: Press \"Crop\" -> delivered_verified";

thread_local! {
    /// The task of this test: another one may write into the same log.
    static TASK: Epoch = {
        static NEXT: AtomicU64 = AtomicU64::new(9_001);
        Epoch(NEXT.fetch_add(1, Ordering::SeqCst))
    };
}

fn task() -> Epoch {
    TASK.with(|t| *t)
}

fn sure_done() -> String {
    r#""pick": "done", "p": 1.0"#.to_string()
}

/// A later turn, as the runtime starts it.
fn later(index: u32) -> TurnInfo {
    TurnInfo {
        last_turn: vec![PRESSED.to_string()],
        check_end: true,
        ..at(index)
    }
}

/// `s`, read so long `after` this moment.
fn read(mut s: Snapshot, after: Duration) -> Snapshot {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    s.taken_ms = (now + after).as_millis() as u64;
    s
}

/// `s`, read long after whatever was done before.
fn rested(s: Snapshot) -> Snapshot {
    read(s, Duration::from_secs(60))
}

fn now(text: &str) -> Snapshot {
    rested(screen(&["Crop", "Save"], text))
}

fn planned(r: &Rig) -> usize {
    r.planned().lines().count()
}

/// What a turn came to: what the runtime got, and what the user saw or heard.
#[derive(Default)]
struct Turn {
    got: Vec<Input>,
    shown: Vec<UiEvent>,
    /// The runtime was told of the check, before anything else.
    told: bool,
}

impl Turn {
    fn did(&self) -> Vec<Action> {
        super::commands_tests::did(&self.got)
    }

    fn quiet(&self) -> bool {
        self.shown.is_empty()
    }

    /// The task ended as it does today: "Done", and no words of the planner's.
    fn ended_plainly(&self) -> bool {
        self.quiet() && matches!(self.got[..], [Input::PlannerSaidDone { summary: None, .. }])
    }
}

fn start(r: &mut Rig, msg: &str, turn: TurnInfo, snapshot: Snapshot) {
    r.port.start(PlannerRequest {
        msg: msg.to_string(),
        model: PlannerModel::Haiku,
        epoch: task(),
        snapshot,
        turn,
    });
}

fn go(r: &mut Rig, msg: &str, turn: TurnInfo, snapshot: Snapshot) -> Turn {
    start(r, msg, turn, snapshot);
    let mut all = Turn::default();
    loop {
        match r.rx.recv_timeout(Duration::from_secs(20)).expect("an end") {
            Command::Aside(Input::PlannerChecks { .. }) => {
                assert!(all.got.is_empty() && all.shown.is_empty());
                all.told = true;
            }
            Command::Input(i) => {
                let over = !matches!(i, Input::Action { .. } | Input::PlannerEnded { .. });
                if matches!(i, Input::Action { .. }) {
                    r.port.action_handled();
                }
                all.got.push(i);
                if over {
                    return all;
                }
            }
            Command::Emit(e) => all.shown.push(e),
            _ => {}
        }
    }
}

/// The model presses "Crop" and then says that all is done; the planner would write `says`, turn by turn.
fn cropped(ready: &str, says: &[&str]) -> Rig {
    let answers = [picks(0), sure_done(), sure_done(), sure_done()];
    let mut r = led_as(ready, says, &answers, Vec::new(), None);
    let first = go(&mut r, TWO, at(0), now("1"));
    assert_eq!((first.did(), first.told), (vec![Action::Press], false));
    r
}

/// `cropped`, and the turn in which the model says so.
fn checked(says: &[&str]) -> (Rig, Turn) {
    let mut r = cropped(READY, says);
    let t = go(&mut r, TWO, later(1), now("2"));
    (r, t)
}

/// The lines of the log about the check, from their milliseconds on: "done".
fn logged(f: impl FnOnce()) -> Vec<String> {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    logfile::install(dir.path());
    f();
    let log = std::fs::read_to_string(dir.path().join("atlas.log")).unwrap_or_default();
    let of = format!("[atlas-check] task {} turn 1 ms ", task().0);
    let lines = log.lines().filter_map(|l| l.split_once(&of));
    lines
        .map(|(_, l)| {
            let (ms, came_to) = l.split_once(' ').unwrap();
            assert!(ms.parse::<u64>().is_ok(), "{l}");
            came_to.to_string()
        })
        .collect()
}

// ---- the look ------------------------------------------------------------------------------------

#[test]
fn the_planner_looks_once_before_a_task_ends_on_the_word_of_the_small_model() {
    let lines = logged(|| {
        let (r, t) = checked(&["done"]);
        assert!(t.told && t.ended_plainly());
        let said = r.planned();
        assert_eq!(said.lines().count(), 1);
        // The usual turn, with the note as a whole: the request, the screen and what was done.
        for part in [TWO, "Save", END_CHECK] {
            assert!(said.contains(part), "{part}: {said}");
        }
        assert!(
            said.contains("Press \\\"Crop\\\"") || said.contains("Press \\\\\\\"Crop"),
            "{said}"
        );
        // Its own words about the end are not said either.
        assert!(checked(&["done \"It is all there\""]).1.ended_plainly());
        assert!(checked(&["say \"It is all there\"\ndone"])
            .1
            .ended_plainly());
    });
    assert_eq!(lines, ["done"; 3]);
}

#[test]
fn the_note_is_short() {
    assert!(END_CHECK.split_whitespace().count() <= 60);
    // A longer line of the last turn is cut (`serialize::render_with`).
    assert!(END_CHECK.chars().count() <= 320);
}

#[test]
fn what_is_missing_is_done_and_from_there_on_the_planner_leads() {
    let lines = logged(|| {
        let (mut r, t) = checked(&["click @2", "done"]);
        assert_eq!((t.did(), t.quiet()), (vec![Action::Press], true));
        assert!(matches!(t.got.last(), Some(Input::PlannerReplan { .. })));
        let asked_so_far = asked(&r).lines().count();
        // The model would say again that all is done; nobody asks it, and there is no second check.
        let t = go(&mut r, TWO, later(2), now("3"));
        assert!(said_done(&t.got) && !t.told);
        assert_eq!((planned(&r), asked(&r).lines().count()), (2, asked_so_far));
        assert_eq!(r.planned().matches(END_CHECK).count(), 1);
    });
    assert_eq!(lines, ["steps 1"]);
}

/// The commands of the check and its `done` are those of any turn: the runtime judges them.
#[test]
fn a_done_behind_the_missing_steps_goes_to_the_runtime_as_ever() {
    let lines = logged(|| {
        let (_, t) = checked(&["click @2\ndone \"Cropped and saved\""]);
        assert_eq!(t.did(), [Action::Press]);
        let summary = Some("Cropped and saved".to_string());
        assert_eq!(
            t.got.last(),
            Some(&Input::PlannerSaidDone {
                epoch: task(),
                summary
            })
        );
    });
    assert_eq!(lines, ["steps 1"]);
}

#[test]
fn nobody_looks_where_the_end_needs_none() {
    // The model has earned it, or the runtime does not want it now.
    let mut r = cropped(ENDS, &["done"]);
    let t = go(&mut r, TWO, later(1), now("2"));
    assert!(t.ended_plainly() && !t.told);
    assert_eq!(planned(&r), 0);
    let mut r = cropped(READY, &["done"]);
    let t = go(&mut r, TWO, at(1), now("2"));
    assert!(t.ended_plainly() && !t.told);
    assert_eq!(planned(&r), 0);
}

/// A planner that only looked knows the state in which the model ends the task; one that acted does not.
#[test]
fn a_planner_that_has_seen_the_last_state_is_not_asked_again() {
    for (says, times) in [("wait 100", 1), ("click @1", 2)] {
        let unsure = r#""pick": 0, "p": 0.4"#.to_string();
        let answers = [picks(0), unsure, sure_done()];
        let mut r = led_as(READY, &[says, "done"], &answers, Vec::new(), None);
        go(&mut r, TWO, at(0), now("1"));
        go(&mut r, TWO, later(1), now("2"));
        assert_eq!(planned(&r), 1, "{says}");
        let t = go(&mut r, TWO, later(2), now("3"));
        assert!(t.ended_plainly(), "{says}: {:?}", t.got);
        assert_eq!((planned(&r), t.told), (times, times == 2), "{says}");
    }
}

// ---- nobody to ask -------------------------------------------------------------------------------

/// The task ends as the model said, and the user hears nothing of it.
#[test]
fn a_planner_that_cannot_be_asked_changes_nothing() {
    let error = |text: &str| {
        serde_json::json!({"type":"result","subtype":"success","is_error":true,"result":text})
            .to_string()
            + "\n"
    };
    type Prepare = Box<dyn Fn(&std::path::Path)>;
    let writes = |file: &'static str, text: String| -> Prepare {
        Box::new(move |d| std::fs::write(d.join(file), &text).unwrap())
    };
    let cases: [(&str, Prepare); 5] = [
        ("none (error)", writes("says1", error("Overloaded"))),
        (
            "none (limit)",
            writes("says1", error("Claude usage limit reached")),
        ),
        (
            "none (error)",
            writes("claude.body", "exit 1\n".to_string()),
        ),
        (
            "none (no planner)",
            Box::new(|d| std::fs::remove_file(d.join("claude")).unwrap()),
        ),
        (
            "none (limit)",
            writes(
                "atlas-settings.json",
                r#"{"fast_steps": true, "planner_daily_cap": 0}"#.into(),
            ),
        ),
    ];
    for (i, (want, prepare)) in cases.iter().enumerate() {
        let lines = logged(|| {
            let answers = [picks(0), sure_done()];
            let mut r = led_as(READY, &["done"], &answers, Vec::new(), None);
            prepare(r.dir.path());
            go(&mut r, TWO, at(0), now("1"));
            let t = go(&mut r, TWO, later(1), now("2"));
            assert!(t.ended_plainly(), "{i} {want}: {:?} {:?}", t.got, t.shown);
        });
        assert_eq!(lines, [*want], "{i}");
    }
}

#[test]
fn a_planner_that_does_not_answer_in_time_changes_nothing() {
    let lines = logged(|| {
        // It reads the message and says nothing.
        let mut r = cropped(READY, &[]);
        let began = Instant::now();
        assert!(go(&mut r, TWO, later(1), now("2")).ended_plainly());
        let took = began.elapsed();
        assert!((3..8).contains(&took.as_secs()), "{took:?}");
        assert_eq!(planned(&r), 1, "asked once");
    });
    assert_eq!(lines, ["none (time)"]);
}

#[test]
fn an_answer_without_a_command_changes_nothing() {
    for says in ["Everything is there.", "say \"All is there\"", "ignore"] {
        let lines = logged(|| assert!(checked(&[says]).1.ended_plainly(), "{says}"));
        assert_eq!(lines, ["none (no command)"], "{says}");
    }
}

/// The runtime has ended the task by then: whoever speaks, stops or takes the mouse.
#[test]
fn a_check_that_is_cancelled_says_nothing_more() {
    let lines = logged(|| {
        let mut r = cropped(READY, &[]);
        start(&mut r, TWO, later(1), now("2"));
        let end = Instant::now() + Duration::from_secs(20);
        while planned(&r) == 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        r.port.cancel();
        std::thread::sleep(Duration::from_millis(500));
        let left: Vec<Command> = r.rx.try_iter().collect();
        assert!(
            matches!(left[..], [Command::Aside(Input::PlannerChecks { .. })]),
            "{}",
            left.len()
        );
    });
    assert_eq!(lines, ["none (stopped)"]);
}

// ---- a planner that would improve what is finished ----------------------------------------------------

/// What was asked for is an answer, and the model gives none: the planner's is the part that was missing.
#[test]
fn an_answer_that_was_asked_for_is_given() {
    let lines = logged(|| {
        let (_, t) = checked(&["answer \"It is 5\""]);
        let end = PlannerEnd::Answered(Some("It is 5".to_string()));
        let epoch = task();
        assert_eq!(t.got[0], Input::PlannerEnded { epoch, end });
    });
    assert_eq!(lines, ["answer"]);
}

/// A copy, a save or a sound changes nothing on the screen: the planner is told what went out, and that this is no reason
/// to do it again.
#[test]
fn a_change_that_nobody_sees_is_in_the_history_and_the_note() {
    let menu: Vec<Entry> = vec![command("Copy", "cmd+c")];
    let mut r = led_as(READY, &["done"], &[picks(1), sure_done()], menu, None);
    let s = rested(screen(&["Crop"], "1"));
    let copy = "copy the picture";
    assert_eq!(go(&mut r, copy, at(0), s.clone()).did(), key("cmd+c"));
    let went_out = "turn 0: Key cmd+c -> delivered_unverified (no_evidence)";
    let turn = TurnInfo {
        last_turn: vec![went_out.to_string()],
        unverified: true,
        check_end: true,
        ..at(1)
    };
    let t = go(&mut r, copy, turn, s);
    assert!(t.ended_plainly() && t.told, "{:?}", t.got);
    let said = r.planned();
    assert!(said.contains(went_out) && said.contains("copied"), "{said}");
}

/// The model has typed "milk" into the second of two fields, and in the check the planner would write `line`.
fn types_again(line: &str) -> (Turn, String) {
    let mut s = now("1");
    for (i, name) in [(2, "Name"), (3, "List")] {
        s.nodes[i].role = "AXTextField".to_string();
        s.nodes[i].title = name.to_string();
    }
    s.focus = Some(s.nodes[3].id);
    // What has the cursor is listed first.
    let answers = [picks(0), writes("milk"), sure_done()];
    let says = [&format!("{line}\ndone"), "done"];
    let mut r = led_as(READY, &says, &answers, Vec::new(), None);
    let msg = "put milk in the list";
    let milk = Action::TypeText("milk".to_string());
    assert_eq!(go(&mut r, msg, at(0), s.clone()).did(), [milk]);
    s.nodes[3].value = Some("milk".to_string());
    let t = go(&mut r, msg, later(1), s.clone());
    assert!(t.told);
    go(&mut r, msg, later(2), s);
    (t, r.planned())
}

#[test]
fn a_text_that_is_there_is_not_typed_a_second_time() {
    for line in ["type \"milk\"", "type @2 \"milk\""] {
        let (t, planned) = types_again(line);
        // It did not go out, so nothing ends on it either; the planner hears why.
        assert!(
            matches!(t.got[..], [Input::PlannerRefusedDone { .. }]),
            "{line}: {:?}",
            t.got
        );
        let next = planned.lines().nth(1).unwrap();
        assert!(next.contains("holds that text already"), "{next}");
    }
    // It belongs into the other field, or another text into this one.
    for (line, text) in [("type @1 \"milk\"", "milk"), ("type \"2 l\"", "2 l")] {
        let (t, _) = types_again(line);
        assert_eq!(t.did(), [Action::TypeText(text.to_string())], "{line}");
    }
}

/// The check writes `again`, which the task has done already: nothing goes out, the planner sees a newer screen and is
/// told why, and there it decides freely.
fn is_not_done_again(r: &mut Rig, msg: &str, s: &Snapshot, index: u32, action: &Action) {
    let t = go(r, msg, later(index), s.clone());
    assert!(t.told && t.quiet(), "{action:?}");
    let told = &t.got[..];
    assert!(matches!(told, [Input::PlannerReplan { .. }]), "{told:?}");
    let before = planned(r);
    let t = go(r, msg, later(index + 1), s.clone());
    assert!(!t.told);
    assert_eq!(t.did(), std::slice::from_ref(action));
    let planned = r.planned();
    let next = planned.lines().nth(before).unwrap();
    assert!(
        next.contains("done a moment ago") && !next.contains(END_CHECK),
        "{next}"
    );
}

/// The list and the picture may be from before the effect: the counter that follows a second later, the switch that waits
/// for its server.
#[test]
fn a_press_of_the_task_is_not_made_a_second_time_by_the_check() {
    // The last one, and one before it.
    for (says, line) in [(1, "click @1"), (2, "click @1"), (2, "click @2")] {
        let mut answers = vec![picks(0), picks(1)];
        answers.truncate(says);
        answers.push(sure_done());
        let mut r = led_as(READY, &[line, line], &answers, Vec::new(), None);
        for i in 0..says {
            let turn = if i == 0 { at(0) } else { later(i as u32) };
            let t = go(&mut r, TWO, turn, now(&i.to_string()));
            assert_eq!(t.did(), [Action::Press]);
        }
        is_not_done_again(&mut r, TWO, &now("9"), says as u32, &Action::Press);
    }
}

/// The planner made it, before the model said that all is done.
#[test]
fn nor_is_a_press_that_the_planner_made() {
    let unsure = r#""pick": 0, "p": 0.4"#.to_string();
    let answers = [picks(0), unsure, sure_done()];
    let says = ["click @2", "click @2", "click @2"];
    let mut r = led_as(READY, &says, &answers, Vec::new(), None);
    assert_eq!(go(&mut r, TWO, at(0), now("1")).did(), [Action::Press]);
    assert_eq!(planned(&r), 0);
    assert_eq!(go(&mut r, TWO, later(1), now("2")).did(), [Action::Press]);
    assert_eq!(planned(&r), 1);
    is_not_done_again(&mut r, TWO, &now("3"), 2, &Action::Press);
}

#[test]
fn nor_is_one_whose_place_is_clicked_in_the_picture() {
    let camera = Arc::new(Camera {
        taken: AtomicUsize::new(0),
        allowed: true,
    });
    let place = |mut s: Snapshot| {
        for (i, x) in [(2, 5.0), (3, 105.0)] {
            let (y, w, h) = (10.0, 40.0, 20.0);
            s.nodes[i].frame = Some(Rect { x, y, w, h });
        }
        s
    };
    // "Crop" is there, then "Save".
    for (line, goes) in [("click 40 40", 0), ("click 240 40", 1)] {
        let answers = [picks(0), sure_done()];
        let mut r = led_as(READY, &[line], &answers, Vec::new(), Some(camera.clone()));
        go(&mut r, TWO, at(0), place(now("1")));
        let t = go(&mut r, TWO, later(1), place(now("2")));
        assert_eq!((t.told, t.did().len()), (true, goes), "{line}");
    }
}

/// A control without a name is known by its place.
#[test]
fn a_press_of_a_control_without_a_name_is_known_by_its_place() {
    // The model goes on after a step that it cannot be told of, and its end counts after another one.
    const GAPS: &str = r#"{"ready": true, "steps": 0.95, "commands": true, "gaps": true}"#;
    let place = |text: &str| {
        let mut s = rested(screen(&["", "", "Print"], text));
        for (i, x) in [(2, 5.0), (3, 105.0)] {
            let (y, w, h) = (10.0, 40.0, 20.0);
            s.nodes[i].frame = Some(Rect { x, y, w, h });
        }
        s
    };
    for (line, goes) in [("click @1", 0), ("click @2", 1)] {
        let unsure = r#""pick": 0, "p": 0.4"#.to_string();
        let answers = [unsure.clone(), unsure, sure_done()];
        let says = ["click @1", "click @3", line];
        let mut r = led_as(GAPS, &says, &answers, Vec::new(), None);
        go(&mut r, TWO, at(0), place("1"));
        go(&mut r, TWO, later(1), place("2"));
        let t = go(&mut r, TWO, later(2), place("3"));
        assert_eq!((t.told, t.did().len()), (true, goes), "{line}: {:?}", t.got);
    }
}

/// Beside the middle of a control without a name is still on it.
#[test]
fn a_click_on_the_edge_of_a_control_without_a_name_is_the_same_press() {
    const GAPS: &str = r#"{"ready": true, "steps": 0.95, "commands": true, "gaps": true}"#;
    let camera = Arc::new(Camera {
        taken: AtomicUsize::new(0),
        allowed: true,
    });
    // The first one lies at 5 to 45, 10 to 30, the second one at 105; two pixels are a point, and 0 is at 5.
    let place = |text: &str| {
        let mut s = rested(screen(&["", "", "Print"], text));
        for (i, x) in [(2, 5.0), (3, 105.0)] {
            let (y, w, h) = (10.0, 40.0, 20.0);
            s.nodes[i].frame = Some(Rect { x, y, w, h });
        }
        s
    };
    for (pressed, line, goes) in [
        ("click @1", "click 4 22", 0),
        ("click 4 22", "click @1", 0),
        ("click 4 22", "click 76 56", 0),
        ("click @1", "click 204 22", 1),
        ("click 4 22", "click 204 22", 1),
        ("click @1", "click 100 22", 1),
    ] {
        let unsure = r#""pick": 0, "p": 0.4"#.to_string();
        let answers = [unsure.clone(), unsure, sure_done()];
        let says = [pressed, "click @3", line];
        let mut r = led_as(GAPS, &says, &answers, Vec::new(), Some(camera.clone()));
        go(&mut r, TWO, at(0), place("1"));
        go(&mut r, TWO, later(1), place("2"));
        let t = go(&mut r, TWO, later(2), place("3"));
        let got = (t.told, t.did().len());
        assert_eq!(got, (true, goes), "{pressed}, {line}: {:?}", t.got);
    }
}

/// A drag moves again, and an address opens one more tab.
#[test]
fn a_drag_or_an_address_of_the_task_is_not_repeated_by_the_check() {
    const GAPS: &str = r#"{"ready": true, "steps": 0.95, "commands": true, "gaps": true}"#;
    let camera = Arc::new(Camera {
        taken: AtomicUsize::new(0),
        allowed: true,
    });
    for (did, line, goes) in [
        ("drag 10 10 200 100", "drag 10 10 200 100", 0),
        ("drag 10 10 200 100", "drag 20 20 190 110", 0),
        ("drag 10 10 200 100", "drag 10 10 300 100", 1),
        ("drag 10 10 200 100", "drag 60 10 200 100", 1),
        (
            "open_url https://a.example/b",
            "open_url https://a.example/b/",
            0,
        ),
        (
            "open_url https://a.example/b",
            "open_url https://a.example/c",
            1,
        ),
    ] {
        let unsure = r#""pick": 0, "p": 0.4"#.to_string();
        let answers = [unsure.clone(), unsure, sure_done()];
        let says = [did, "click @1", line];
        let mut r = led_as(GAPS, &says, &answers, Vec::new(), Some(camera.clone()));
        assert_eq!(go(&mut r, TWO, at(0), now("1")).did().len(), 1, "{did}");
        go(&mut r, TWO, later(1), now("2"));
        let t = go(&mut r, TWO, later(2), now("3"));
        let got = (t.told, t.did().len());
        assert_eq!(got, (true, goes), "{did}, {line}: {:?}", t.got);
    }
}

fn menu() -> Vec<Entry> {
    let entry = |name: &str, shortcut: &str| Entry {
        menu: "Edit".to_string(),
        path: vec!["Edit".to_string(), name.to_string()],
        ..command(name, shortcut)
    };
    vec![entry("Rotate Right", "cmd+r"), entry("Flip Vertical", "")]
}

/// A menu command and its keys are one deed.
#[test]
fn a_key_or_a_menu_item_of_the_task_is_not_sent_a_second_time_by_the_check() {
    const MENUS: &str = r#"{"ready": true, "steps": 0.95, "commands": true, "menus": true}"#;
    let path = |name: &str| Action::MenuPath(vec!["Edit".to_string(), name.to_string()]);
    let rotate = key("cmd+r").remove(0);
    let (turn, flip) = (
        ("rotate right the picture", 1, &rotate),
        ("flip vertical the picture", 2, &path("Flip Vertical")),
    );
    for ((msg, pick, first), line, again) in [
        (turn, "key cmd+r", &rotate),
        (turn, "key cmd+r x3", &rotate),
        (
            turn,
            r#"menu "Edit" > "Rotate Right""#,
            &path("Rotate Right"),
        ),
        (
            flip,
            r#"menu "Edit" > "Flip Vertical""#,
            &path("Flip Vertical"),
        ),
    ] {
        let answers = [picks(pick), sure_done()];
        let mut r = led_as(MENUS, &[line, line], &answers, menu(), None);
        let s = |text: &str| rested(screen(&["Crop"], text));
        let t = go(&mut r, msg, at(0), s("1"));
        assert_eq!(t.did(), std::slice::from_ref(first));
        assert_eq!(planned(&r), 0, "the model's: {}", asked(&r));
        let t = go(&mut r, msg, later(1), s("2"));
        assert!(t.told && t.did().is_empty(), "{line}: {:?}", t.got);
        assert!(matches!(t.got[..], [Input::PlannerReplan { .. }]));
        let t = go(&mut r, msg, later(2), s("3"));
        assert!(!t.did().is_empty(), "{line}: {:?}", t.got);
        assert!(t.did().iter().all(|a| a == again), "{line}: {:?}", t.got);
    }
    // Another key and another item go out.
    for (line, other) in [
        ("key cmd+s", key("cmd+s").remove(0)),
        (r#"menu "Edit" > "Flip Vertical""#, path("Flip Vertical")),
    ] {
        let mut r = led_as(MENUS, &[line], &[picks(1), sure_done()], menu(), None);
        let s = |text: &str| rested(screen(&["Crop"], text));
        go(&mut r, turn.0, at(0), s("1"));
        let t = go(&mut r, turn.0, later(1), s("2"));
        assert_eq!((t.told, t.did()), (true, vec![other]), "{line}");
    }
}

/// What is missing goes out, and the repetition behind it does not, nor what the model would press unseen.
#[test]
fn a_repetition_behind_a_missing_step_is_left_out_too() {
    for says in [
        "click @2\nclick @1\ndone",
        "click @2\nthen click \"Crop\"\ndone",
    ] {
        let (mut r, t) = checked(&[says, "done"]);
        assert!(t.told);
        assert_eq!(t.did(), [Action::Press], "{says}");
        let last = t.got.last().unwrap();
        assert!(matches!(last, Input::PlannerRefusedDone { .. }), "{last:?}");
        let t = go(&mut r, TWO, later(2), now("3"));
        assert!(said_done(&t.got) && t.did().is_empty(), "{:?}", t.got);
        assert_eq!(planned(&r), 2, "the planner has seen the new screen");
    }
}

/// A click that puts the cursor into a field counts once, however often it is made.
#[test]
fn a_click_into_a_field_may_be_made_again() {
    let field = |text: &str| {
        let mut s = now(text);
        s.nodes[3].role = "AXTextField".to_string();
        s
    };
    let unsure = r#""pick": 0, "p": 0.4"#.to_string();
    let answers = [picks(0), unsure, sure_done()];
    let says = ["click @2", "click @2"];
    let mut r = led_as(READY, &says, &answers, Vec::new(), None);
    go(&mut r, TWO, at(0), now("1"));
    assert_eq!(go(&mut r, TWO, later(1), field("2")).did(), [Action::Press]);
    let t = go(&mut r, TWO, later(2), field("3"));
    assert_eq!((t.told, t.did()), (true, vec![Action::Press]));
}

/// The first evidence ends the wait after a press, and what follows from it may still be on its way.
#[test]
fn the_check_waits_for_a_screen_that_is_not_of_the_moment_of_the_last_step() {
    let camera = Arc::new(Camera {
        taken: AtomicUsize::new(0),
        allowed: true,
    });
    let answers = [picks(0), sure_done()];
    let mut r = led_as(READY, &["done"], &answers, Vec::new(), Some(camera.clone()));
    go(&mut r, TWO, at(0), now("1"));
    let pressed = Instant::now();
    let soon = |text: &str| read(now(text), Duration::from_millis(50));
    r.port.prefetch(&now("2").app);
    let t = go(&mut r, TWO, later(1), soon("2"));
    // A new list and a new picture, no sooner than 600 ms after the press.
    assert!(!t.told && t.quiet(), "{:?}", t.got);
    assert!(matches!(t.got[..], [Input::PlannerReplan { .. }]));
    let took = pressed.elapsed().as_millis();
    assert!((550..1_500).contains(&took), "{took}");
    assert_eq!(planned(&r), 0);
    // The model has said it, and is not asked again. It waits only once, whatever the clocks say.
    let asked_so_far = asked(&r).lines().count();
    r.port.prefetch(&now("3").app);
    let t = go(&mut r, TWO, later(2), soon("3"));
    assert!(t.told && t.ended_plainly(), "{:?}", t.got);
    assert_eq!((planned(&r), asked(&r).lines().count()), (1, asked_so_far));
    assert_eq!(camera.taken.load(Ordering::SeqCst), 2);
}

/// From the first moment of that wait on the task is as good as done.
#[test]
fn the_runtime_hears_of_the_check_before_it_waits() {
    let mut r = cropped(READY, &["done"]);
    let pressed = Instant::now();
    start(&mut r, TWO, later(1), read(now("2"), Duration::ZERO));
    let next = || r.rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let first = next();
    let at = pressed.elapsed().as_millis();
    let epoch = task();
    assert!(
        matches!(first, Command::Aside(Input::PlannerChecksNext { epoch: e }) if e == epoch),
        "{first:?}"
    );
    assert!(at < 450, "{at}");
    let then = next();
    assert!(matches!(then, Command::Input(Input::PlannerReplan { .. })));
    assert!(pressed.elapsed().as_millis() >= 550);
}

/// Somebody has begun to speak in that moment: no check, and the task is done.
#[test]
fn a_check_that_is_not_wanted_any_more_after_that_wait_is_none() {
    let mut r = cropped(READY, &["done"]);
    let s = read(now("2"), Duration::ZERO);
    let t = go(&mut r, TWO, later(1), s);
    assert!(matches!(t.got[..], [Input::PlannerReplan { .. }]));
    let t = go(&mut r, TWO, at(2), now("3"));
    assert!(!t.told && t.ended_plainly(), "{:?}", t.got);
    assert_eq!(planned(&r), 0);
}

/// What the planner cannot do is no reason to call a finished task a failure.
#[test]
fn a_check_that_fails_leaves_the_task_done() {
    let lines = logged(|| {
        for says in ["fail \"I cannot see it\"", "click @2\nfail \"No\""] {
            let (_, t) = checked(&[says]);
            let end = t.got.last().unwrap();
            assert!(
                matches!(end, Input::PlannerSaidDone { summary: None, .. }) && t.quiet(),
                "{says}: {:?} {:?}",
                t.got,
                t.shown
            );
        }
    });
    assert_eq!(lines, ["fail", "fail"]);
}

/// A planner that thinks first has no word within the time of a check.
#[test]
fn a_planner_that_thinks_first_is_not_asked() {
    for (effort, asked, log) in [("low", 1, "done"), ("medium", 0, "none (effort)")] {
        let lines = logged(|| {
            let answers = [picks(0), sure_done()];
            let mut r = led_as(READY, &["done"], &answers, Vec::new(), None);
            let settings = format!(r#"{{"fast_steps": true, "planner_effort": "{effort}"}}"#);
            std::fs::write(r.dir.path().join("atlas-settings.json"), settings).unwrap();
            go(&mut r, TWO, at(0), now("1"));
            // It does not wait for a newer screen either.
            let s = if asked == 0 {
                read(now("2"), Duration::ZERO)
            } else {
                now("2")
            };
            let t = go(&mut r, TWO, later(1), s);
            assert!(t.ended_plainly(), "{effort}: {:?}", t.got);
            assert_eq!((planned(&r), t.told), (asked, asked == 1), "{effort}");
        });
        assert_eq!(lines, [log]);
    }
}

/// The last calls of a day are for tasks that need the planner.
#[test]
fn a_check_leaves_a_tenth_of_the_days_calls() {
    for (cap, asked, log) in [(1, 0, "none (limit)"), (2, 1, "done")] {
        let lines = logged(|| {
            let answers = [picks(0), sure_done()];
            let mut r = led_as(READY, &["done"], &answers, Vec::new(), None);
            let settings = format!(r#"{{"fast_steps": true, "planner_daily_cap": {cap}}}"#);
            std::fs::write(r.dir.path().join("atlas-settings.json"), settings).unwrap();
            go(&mut r, TWO, at(0), now("1"));
            let t = go(&mut r, TWO, later(1), now("2"));
            assert!(t.ended_plainly(), "{cap}: {:?}", t.got);
            assert_eq!(planned(&r), asked, "{cap}");
        });
        assert_eq!(lines, [log]);
    }
}

#[test]
fn a_drawing_stays_and_is_listed() {
    let unsure = r#""pick": 0, "p": 0.4"#.to_string();
    let answers = [unsure, sure_done()];
    let says = ["note 10 10 100 40 \"home\"\nclick @1", "done"];
    let mut r = led_as(READY, &says, &answers, Vec::new(), None);
    let t = go(&mut r, TWO, at(0), now("1"));
    let notes = |t: &Turn| {
        let drawn = |e: &&UiEvent| matches!(e, UiEvent::Ink(i) if i.shape == InkShape::Note);
        t.shown.iter().filter(drawn).count()
    };
    assert_eq!((notes(&t), t.did()), (1, vec![Action::Press]));
    let t = go(&mut r, TWO, later(1), now("2"));
    assert!(t.told && t.ended_plainly(), "{:?}", t.shown);
    let check = r.planned().lines().nth(1).unwrap().to_string();
    assert!(check.contains("k1") && check.contains("home"), "{check}");
}

// ---- how long it takes ------------------------------------------------------------------------------------

/// How many pictures were taken; without the permission there is none.
struct Camera {
    taken: AtomicUsize,
    allowed: bool,
}

impl Capturer for Camera {
    fn capture(&self, _: Option<i32>) -> Result<Shot, CaptureError> {
        self.taken.fetch_add(1, Ordering::SeqCst);
        if !self.allowed {
            return Err(CaptureError::NoPermission);
        }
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

/// The picture is the one that was begun when the screen was read after the last step. That the permission for it is
/// missing is not said by a check.
#[test]
fn the_check_uses_the_picture_that_was_begun_with_the_list() {
    for allowed in [true, false] {
        let camera = Arc::new(Camera {
            taken: AtomicUsize::new(0),
            allowed,
        });
        let answers = [picks(0), sure_done()];
        let mut r = led_as(READY, &["done"], &answers, Vec::new(), Some(camera.clone()));
        go(&mut r, TWO, at(0), now("1"));
        let s = now("2");
        if allowed {
            r.port.prefetch(&s.app);
        }
        let t = go(&mut r, TWO, later(1), s);
        assert!(t.told && t.ended_plainly(), "{:?}", t.shown);
        assert_eq!(camera.taken.load(Ordering::SeqCst), 1);
        assert_eq!(r.planned().contains("image/jpeg"), allowed);
    }
}

/// `ends` in the atlas.json of a model, through hand.py to the ready line; the libraries and the model are left out.
#[test]
fn the_ready_line_says_ends_only_for_a_model_whose_file_does() {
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
    for (ends, says) in [
        ("", ""),
        (r#", "ends": true"#, r#", "ends": true"#),
        (r#", "ends": false"#, ""),
        (r#", "ends": 1"#, ""),
    ] {
        let file = format!(r#"{{"sure": 0.86, "steps": 0.95{ends}}}"#);
        std::fs::write(model.path().join("atlas.json"), file).unwrap();
        let out = std::process::Command::new("python3")
            .args(["-I", "-c", check, hand])
            .arg(model.path())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let want = format!(r#"{{"ready": true, "steps": 0.95{says}}}"#);
        let why = String::from_utf8_lossy(&out.stderr);
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), want, "{why}");
    }
}
