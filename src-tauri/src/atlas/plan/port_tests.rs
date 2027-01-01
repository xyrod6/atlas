// The real planner port. The contract is described at the top of `port.rs`. The planner process is a fake
// `claude` shell script; the executor's command channel is a plain receiver.

use crate::atlas::plan::backend::PlannerChoice;
use crate::atlas::plan::model_process::Engine;
use crate::provider::tests::FakeKeys;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, RwLockReadGuard};
use std::time::{Duration, Instant};

use crate::atlas::action::{Action, KeyCombo, ResolvedAction};
use crate::atlas::actuate::anchor_of;
use crate::atlas::capture::{CaptureError, Capturer, Shot};
use crate::atlas::executor::{Clock, Command};
use crate::atlas::fakes::{FakeDesktop, MAIL_BUNDLE, MAIL_PID};
use crate::atlas::model::{Epoch, NodeId, Snapshot};
use crate::atlas::plan::line::{Cmd, Dir, Ref};
use crate::atlas::plan::port::*;
use crate::atlas::plan::process::ProcessConfig;
// `kill_all` (process_tests) takes every planner of the process, ours too: it runs alone.
use crate::atlas::plan::process_tests::GATE;
use crate::atlas::runtime::{
    InkShape, Input, PlannerEnd, PlannerModel, PlannerPort, PlannerRequest, SayKind, TurnInfo,
    UiEvent,
};
use crate::atlas::speech::TOO_LONG;
use crate::atlas::usage::{FileUsageStore, Limits, SETTINGS_FILE};

const EPOCH: Epoch = Epoch(7);

fn delta(text: &str) -> String {
    serde_json::json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}}).to_string()
}

fn result(ok: bool, text: &str) -> String {
    serde_json::json!({"type":"result","subtype":"success","is_error":!ok,"result":text,"usage":{"input_tokens":1500,"output_tokens":9,"cache_read_input_tokens":1200}}).to_string()
}

/// Shell lines that print a stream-json line as it is.
fn say(line: &str) -> String {
    format!("printf '%s\\n' '{}'\n", line.replace('\'', "'\\''"))
}

fn mail() -> Snapshot {
    FakeDesktop::mail().snapshot(1_000)
}

fn request(msg: &str, index: u32) -> PlannerRequest {
    PlannerRequest {
        msg: msg.to_string(),
        model: PlannerModel::Haiku,
        epoch: EPOCH,
        snapshot: mail(),
        turn: TurnInfo {
            index,
            ..TurnInfo::default()
        },
    }
}

struct FixedClock(AtomicU64);

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct Rig {
    dir: tempfile::TempDir,
    port: Option<PlannerDriver>,
    rx: Receiver<Command>,
    _gate: RwLockReadGuard<'static, ()>,
}

impl Rig {
    /// `body` is the fake's shell after its preamble: it runs once per spawned process. `$OUT` is a
    /// directory the fake writes into; every process leaves a `started.<pid>` file.
    fn new(body: &str) -> Rig {
        Rig::with(body, Limits::default(), true)
    }

    fn with(body: &str, limits: Limits, spare: bool) -> Rig {
        Rig::build(body, limits, spare, None)
    }

    fn with_capture(body: &str, capturer: Arc<dyn Capturer>) -> Rig {
        Rig::build(body, Limits::default(), false, Some(capturer))
    }

    fn build(body: &str, limits: Limits, spare: bool, capturer: Option<Arc<dyn Capturer>>) -> Rig {
        let gate = GATE.read().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let script = format!(
            "#!/bin/sh\nOUT='{}'\n: > \"$OUT/started.$$\"\n{body}\n",
            dir.path().display()
        );
        let path = dir.path().join("claude");
        super::process_tests::fake_program(&path, &script);
        std::fs::create_dir(dir.path().join("runs")).unwrap();
        let (tx, rx) = channel();
        let mut process = ProcessConfig::new("SYSTEM".to_string());
        process.program = path;
        process.run_base = dir.path().join("runs");
        process.watchdog_interval = "0.1".to_string();
        process.first_delta_timeout = Duration::from_secs(20);
        let deps = PlannerDeps {
            commands: tx,
            process,
            clock: Arc::new(FixedClock(AtomicU64::new(1_000_000))),
            data_dir: None,
            limits,
            warm_spare: spare,
            keys: Arc::new(FakeKeys::default()),
            engine: Engine::FAKE,
            capturer,
            choice: PlannerChoice::sonnet(),
        };
        let port = PlannerDriver::new(deps);
        Rig {
            dir,
            port: Some(port),
            rx,
            _gate: gate,
        }
    }

    fn port(&mut self) -> &mut PlannerDriver {
        self.port.as_mut().unwrap()
    }

    fn started(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("started."))
            .collect();
        v.sort();
        v
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
    }

    /// Everything the port sent, until `stop` says so or the time is up.
    fn collect(&self, ms: u64, stop: impl Fn(&[Command]) -> bool) -> Vec<Command> {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut got = Vec::new();
        while Instant::now() < end && !stop(&got) {
            if let Ok(c) = self.rx.recv_timeout(Duration::from_millis(20)) {
                got.push(c);
            }
        }
        got
    }

    fn until_done(&self) -> Vec<Command> {
        self.collect(30_000, |g| g.iter().any(is_done))
    }

    fn until_replan(&self) -> Vec<Command> {
        self.collect(30_000, |g| g.iter().any(is_replan) || g.iter().any(is_done))
    }
}

/// Any end of the task: the `done` command (`PlannerSaidDone`) or every other end (`PlannerDone`).
fn is_done(c: &Command) -> bool {
    matches!(
        c,
        Command::Input(Input::PlannerDone { .. } | Input::PlannerSaidDone { .. })
    )
}

fn is_said_done(c: &Command) -> bool {
    matches!(c, Command::Input(Input::PlannerSaidDone { .. }))
}

fn is_plain_done(c: &Command) -> bool {
    matches!(c, Command::Input(Input::PlannerDone { .. }))
}

/// The summary of the `PlannerSaidDone` in `cmds`: `None` when there is none, `Some(None)` for a bare
/// `done` (`Input::PlannerSaidDone { epoch, summary: Option<String> }`).
fn said_done_summary(cmds: &[Command]) -> Option<Option<String>> {
    cmds.iter().find_map(|c| match c {
        Command::Input(Input::PlannerSaidDone { summary, .. }) => Some(summary.clone()),
        _ => None,
    })
}

/// The turn ends as a request to replan: a plain `PlannerReplan`, or the
/// `PlannerRefusedDone` the port sends when it refuses a `done` that followed a rejected line.
fn is_replan(c: &Command) -> bool {
    matches!(
        c,
        Command::Input(Input::PlannerReplan { .. } | Input::PlannerRefusedDone { .. })
    )
}

fn is_plain_replan(c: &Command) -> bool {
    matches!(c, Command::Input(Input::PlannerReplan { .. }))
}

/// The rejected lines of the `PlannerRefusedDone` in `cmds`, if the port sent one.
fn refused_done_lines(cmds: &[Command]) -> Option<Vec<String>> {
    cmds.iter().find_map(|c| match c {
        Command::Input(Input::PlannerRefusedDone { lines, .. }) => Some(lines.clone()),
        _ => None,
    })
}

fn actions(
    cmds: &[Command],
) -> Vec<(
    &ResolvedAction,
    &Option<crate::atlas::actuate::Anchor>,
    Epoch,
)> {
    cmds.iter()
        .filter_map(|c| match c {
            Command::Input(Input::Action {
                action,
                anchor,
                epoch,
                ..
            }) => Some((action, anchor, *epoch)),
            _ => None,
        })
        .collect()
}

/// Every text the user could read from the port's events: strip lines, notices and the dedicated `Say`s.
fn texts(cmds: &[Command]) -> Vec<String> {
    cmds.iter()
        .filter_map(|c| match c {
            Command::Emit(UiEvent::NotUnderstood { text, .. })
            | Command::Emit(UiEvent::Transcript { text, .. })
            | Command::Emit(UiEvent::Say { text, .. }) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// How each task the planner ends on its own was reported to the runtime (`Input::PlannerEnded`,
/// sent right before the `PlannerDone` it belongs to), in order.
fn ended(cmds: &[Command]) -> Vec<(Epoch, PlannerEnd)> {
    cmds.iter()
        .filter_map(|c| match c {
            Command::Input(Input::PlannerEnded { epoch, end }) => Some((*epoch, end.clone())),
            _ => None,
        })
        .collect()
}

/// Nothing the port emits for a failure may go through `NotUnderstood`: the strip renders it as
/// "Not understood: <text>", which is wrong for a question, a failure or a limit.
fn not_understood_events(cmds: &[Command]) -> Vec<&UiEvent> {
    cmds.iter()
        .filter_map(|c| match c {
            Command::Emit(e @ UiEvent::NotUnderstood { .. }) => Some(e),
            _ => None,
        })
        .collect()
}

/// The one sentence for a planner that could not run or answer (the process died, exited, timed
/// out, could not start, or reported a failed result).
const BRAIN: &str = "I couldn't reach my brain. Check your connection and try again.";

/// The sentence for a planner that is reachable but did not answer in time (no first
/// text within `first_delta_timeout`, or no result within `turn_timeout`). Not the BRAIN sentence: the
/// connection is fine, the model is slow, and retrying is the fix.
const TIMEOUT: &str = "That took too long. Try again.";

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn wait_for(mut cond: impl FnMut() -> bool, ms: u64) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cond()
}

/// A fake that answers every turn with `reply` (text deltas of one answer) and a result.
fn replies(reply: &str) -> String {
    format!(
        "while IFS= read -r line; do\n  printf '%s\\n' \"$line\" >> \"$OUT/stdin\"\n  echo $$ >> \"$OUT/pids\"\n{}{}done\n",
        say(&delta(reply)),
        say(&result(true, reply))
    )
}

// ---- command -> action

fn refs_of(s: &Snapshot) -> BTreeMap<u32, NodeId> {
    // [1] Get Mail, [2] Reply, [3] Send, [4] Search, [5] Body: the order of `MAIL_ITEMS`.
    (1..=5u32).map(|n| (n, s.nodes[n as usize].id)).collect()
}

fn mapped(cmd: Cmd) -> Result<(ResolvedAction, Option<crate::atlas::actuate::Anchor>), String> {
    let s = mail();
    to_action(&cmd, &s, &refs_of(&s), None)
}

#[test]
fn commands_map_onto_actions_bound_to_the_snapshots_app() {
    let s = mail();
    let node = |n: u32| Some(s.nodes[n as usize].id);
    let cases: Vec<(Cmd, Action, Option<NodeId>)> = vec![
        (Cmd::Click(Ref(2)), Action::Press, node(2)),
        (Cmd::RightClick(Ref(3)), Action::ShowMenu, node(3)),
        (Cmd::Focus(Ref(1)), Action::Raise, node(1)),
        (
            Cmd::Set(Ref(4), "x".into()),
            Action::SetValue("x".into()),
            node(4),
        ),
        (
            Cmd::Type(Some(Ref(5)), "hi".into()),
            Action::TypeText("hi".into()),
            node(5),
        ),
        (
            Cmd::Replace(Ref(5), "x".into()),
            Action::ReplaceText("x".into()),
            node(5),
        ),
        (
            Cmd::Type(None, "hi".into()),
            Action::TypeText("hi".into()),
            None,
        ),
        (
            Cmd::Key(KeyCombo {
                key: "t".into(),
                cmd: true,
                ..Default::default()
            }),
            Action::Key(KeyCombo {
                key: "t".into(),
                cmd: true,
                ..Default::default()
            }),
            None,
        ),
        (
            Cmd::Scroll {
                target: None,
                dir: Dir::Down,
                pages: 3,
            },
            Action::Scroll { dy: 3 },
            None,
        ),
        (
            Cmd::Scroll {
                target: Some(Ref(5)),
                dir: Dir::Up,
                pages: 2,
            },
            Action::Scroll { dy: -2 },
            node(5),
        ),
        (
            Cmd::Menu(vec!["File".into(), "New".into()]),
            Action::MenuPath(vec!["File".into(), "New".into()]),
            None,
        ),
        (
            Cmd::Open("TextEdit".into()),
            Action::OpenApp("TextEdit".into()),
            None,
        ),
    ];
    for (cmd, action, target) in cases {
        let (a, anchor) = mapped(cmd.clone()).unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
        assert_eq!(a.action, action, "{cmd:?}");
        assert_eq!(a.target, target, "{cmd:?}");
        assert_eq!((a.pid, a.bundle_id.as_str()), (MAIL_PID, MAIL_BUNDLE));
        // The anchor is the producer's own view of the target (the runtime re-locates by it).
        assert_eq!(anchor, target.map(|t| anchor_of(&s, t)), "{cmd:?}");
    }
}

#[test]
fn replace_maps_to_replace_text_bound_to_the_target_and_empty_clears() {
    let s = mail();
    let (a, anchor) = mapped(Cmd::Replace(Ref(4), "fresh".into())).unwrap();
    assert_eq!(a.action, Action::ReplaceText("fresh".into()));
    assert_eq!(a.target, Some(s.nodes[4].id));
    assert_eq!((a.pid, a.bundle_id.as_str()), (MAIL_PID, MAIL_BUNDLE));
    assert_eq!(anchor, Some(anchor_of(&s, s.nodes[4].id)));
    // An empty string is a clear, not an error: the target is still bound.
    let (a, _) = mapped(Cmd::Replace(Ref(4), String::new())).unwrap();
    assert_eq!(a.action, Action::ReplaceText(String::new()));
    assert_eq!(a.target, Some(s.nodes[4].id));
}

#[test]
fn a_replace_with_a_ref_not_in_the_tree_is_an_error_that_names_it() {
    let e = mapped(Cmd::Replace(Ref(42), "x".into())).unwrap_err();
    assert!(e.contains("@42"), "{e}");
}

#[test]
fn a_ref_that_is_not_in_the_tree_is_an_error_that_names_it() {
    let e = mapped(Cmd::Click(Ref(42))).unwrap_err();
    assert!(e.contains("@42"), "{e}");
    assert!(mapped(Cmd::Type(Some(Ref(9)), "x".into())).is_err());
    assert!(mapped(Cmd::Scroll {
        target: Some(Ref(0)),
        dir: Dir::Up,
        pages: 1
    })
    .is_err());
}

#[test]
fn commands_that_do_not_act_on_the_desktop_are_not_actions() {
    for cmd in [
        Cmd::Wait(10),
        Cmd::Say("x".into()),
        Cmd::Done(None),
        Cmd::Ask("x".into()),
        Cmd::Fail("x".into()),
    ] {
        assert!(mapped(cmd).is_err());
    }
}

// ---- turns

#[test]
fn a_line_becomes_an_action_for_the_snapshot_the_planner_saw_then_a_replan() {
    let mut rig = Rig::new(&replies("click @2\n"));
    let req = request("open Notes and then type hi", 0);
    let snap = req.snapshot.clone();
    rig.port().start(req);
    let got = rig.until_replan();
    let acts = actions(&got);
    assert_eq!(acts.len(), 1, "{got:?}");
    let (a, anchor, epoch) = acts[0];
    assert_eq!(a.action, Action::Press);
    assert_eq!(a.target, Some(snap.nodes[2].id), "@2 is Reply");
    assert_eq!(*anchor, Some(anchor_of(&snap, snap.nodes[2].id)));
    assert_eq!(epoch, EPOCH);
    match got.iter().find_map(|c| {
        if let Command::Input(Input::Action { snap: s, .. }) = c {
            Some(*s)
        } else {
            None
        }
    }) {
        Some(id) => assert_eq!(id, snap.id),
        None => panic!("no action"),
    }
    assert!(
        got.iter().any(is_replan),
        "lines ran and the plan did not say done: {got:?}"
    );
    assert!(!got.iter().any(is_done));
    assert!(
        matches!(got.last(), Some(Command::Input(Input::PlannerReplan { epoch })) if *epoch == EPOCH)
    );
}

#[test]
fn a_when_line_goes_to_the_runtime_with_the_anchors_of_what_the_planner_saw() {
    use crate::atlas::trigger::{Compare, On, Step, Test, Trigger};
    fn triggers(got: &[Command]) -> Vec<&Trigger> {
        (got.iter())
            .filter_map(|c| match c {
                Command::Input(Input::Trigger { trigger, .. }) => Some(&**trigger),
                _ => None,
            })
            .collect()
    }
    let mut rig = Rig::new(&replies(
        "when @5 <= 5 within 60: click @2; key right x2 else: click it\n",
    ));
    let req = request("catch it", 0);
    let snap = req.snapshot.clone();
    rig.port().start(req);
    let got = rig.until_replan();
    let all = triggers(&got);
    assert_eq!(all.len(), 1, "{got:?}");
    let t = all[0];
    assert_eq!(t.on, On::Control(anchor_of(&snap, snap.nodes[5].id)));
    assert_eq!(t.test, Test::Number(Compare::AtMost, 5.0));
    assert_eq!((t.within_ms, t.steps.len()), (60_000, 3));
    assert_eq!(t.otherwise, [Step::PressIt]);
    let Step::Do { action, anchor } = &t.steps[0] else {
        panic!("{:?}", t.steps);
    };
    assert_eq!(action.target, Some(snap.nodes[2].id));
    assert_eq!(anchor.as_deref(), Some(&anchor_of(&snap, snap.nodes[2].id)));
    assert!(actions(&got).is_empty(), "nothing is done yet: {got:?}");

    // What is not in the tree is said, and nothing is set.
    let mut rig = Rig::new(&replies("when @99 <= 5: click @2\n"));
    rig.port().start(request("catch it", 0));
    let got = rig.until_replan();
    assert!(triggers(&got).is_empty() && actions(&got).is_empty());
}

#[test]
fn the_turn_message_is_the_world_text_with_the_users_words() {
    let mut rig = Rig::new(&replies("done\n"));
    rig.port().start(request("click the reply button", 0));
    rig.until_done();
    let stdin = rig.file("stdin");
    let v: serde_json::Value = serde_json::from_str(stdin.lines().next().unwrap()).unwrap();
    let msg = v["message"]["content"].as_str().unwrap();
    // No `mode:` header line.
    assert!(msg.starts_with("screenshot: none this turn"), "{msg}");
    assert!(msg.contains("# atlas world v1 snap="), "{msg}");
    assert!(msg.contains("@2 AXButton \"Reply\""), "{msg}");
    assert!(msg.contains("user: \"click the reply button\""), "{msg}");
}

#[test]
fn lines_run_as_they_arrive_not_when_the_turn_ends() {
    // Line 1 is written at once, the rest of the answer a second later.
    let body = format!(
        "while IFS= read -r line; do\n{}sleep 1\n{}{}done\n",
        say(&delta("click @1\n")),
        say(&delta("click @2\n")),
        say(&result(true, "x"))
    );
    let mut rig = Rig::new(&body);
    // The first exec of a fresh script can take seconds under load: time only the turn.
    assert!(wait_for(|| rig.started().len() == 1, 20_000));
    let t = Instant::now();
    rig.port().start(request("do two things", 0));
    let first = rig.collect(30_000, |g| !actions(g).is_empty());
    assert_eq!(actions(&first).len(), 1);
    assert!(
        t.elapsed() < Duration::from_millis(900),
        "the first line waited for the result: {:?}",
        t.elapsed()
    );
    let rest = rig.until_replan();
    assert_eq!(actions(&rest).len(), 1, "{rest:?}");
}

#[test]
fn a_line_split_across_deltas_is_one_line() {
    let body = format!(
        "while IFS= read -r line; do\n{}{}{}{}done\n",
        say(&delta("cli")),
        say(&delta("ck @")),
        say(&delta("2\ndone\n")),
        say(&result(true, "x"))
    );
    let mut rig = Rig::new(&body);
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert_eq!(actions(&got).len(), 1, "{got:?}");
}

#[test]
fn done_ends_the_task_without_waiting_for_the_result_and_retires_the_process() {
    // The fake writes `done` and then hangs for 30 s: the result never comes.
    let body = format!(
        "while IFS= read -r line; do\n  echo $$ > \"$OUT/pid\"\n{}sleep 30\ndone\n",
        say(&delta("click @1\ndone \"all set\"\n"))
    );
    let mut rig = Rig::new(&body);
    assert!(wait_for(|| rig.started().len() == 1, 20_000));
    let t = Instant::now();
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    // The fake would hang 30 s on the result.
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    assert_eq!(actions(&got).len(), 1);
    // The summary travels with the done; the runtime announces it once it took the done.
    assert_eq!(said_done_summary(&got), Some(Some("all set".to_string())));
    assert!(!got.iter().any(is_replan));
    let pid: i32 = rig.file("pid").trim().parse().unwrap();
    assert!(
        wait_for(|| !alive(pid), 3000),
        "the planner of a finished task keeps running"
    );
}

#[test]
fn nothing_after_done_is_acted_on() {
    let mut rig = Rig::new(&replies("click @1\ndone\nclick @2\nclick @3\n"));
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert_eq!(actions(&got).len(), 1, "{got:?}");
}

#[test]
fn fail_and_ask_end_the_task_with_their_text() {
    for (reply, needle) in [
        ("fail \"no such button\"\n", "no such button"),
        ("ask \"which account?\"\n", "which account?"),
    ] {
        let mut rig = Rig::new(&replies(reply));
        rig.port().start(request("go", 0));
        let got = rig.until_done();
        assert!(actions(&got).is_empty());
        assert!(
            texts(&got).iter().any(|t| t.contains(needle)),
            "{reply}: {got:?}"
        );
        assert!(!got.iter().any(is_replan));
    }
}

#[test]
fn say_is_shown_to_the_user() {
    let mut rig = Rig::new(&replies("say \"opening it\"\ndone\n"));
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert!(
        texts(&got).iter().any(|t| t.contains("opening it")),
        "{got:?}"
    );
}

/// The dedicated `Say` events the HUD shows prominently, in order.
fn says(cmds: &[Command]) -> Vec<(String, SayKind)> {
    cmds.iter()
        .filter_map(|c| match c {
            Command::Emit(UiEvent::Say { text, kind }) => Some((text.clone(), *kind)),
            _ => None,
        })
        .collect()
}

#[test]
fn the_planners_words_reach_the_user_as_say_events_without_a_prefix() {
    let mut rig = Rig::new(&replies("say \"opening it\"\ndone \"all set\"\n"));
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    // The `say` is the port's; the `done` text is the runtime's to announce.
    assert_eq!(
        says(&got),
        vec![("opening it".to_string(), SayKind::Say)],
        "{got:?}"
    );
    assert_eq!(said_done_summary(&got), Some(Some("all set".to_string())));
    // The transcript lines are there too.
    assert!(
        texts(&got).iter().any(|t| t == "Atlas: opening it"),
        "{got:?}"
    );
}

#[test]
fn done_says_nothing_itself_and_hands_its_summary_to_the_runtime() {
    // "Done" is announced by the runtime, and only when it took the done.
    for (reply, summary) in [
        ("done\n", None),
        ("done \"all set\"\n", Some("all set")),
        ("done \"   \"\n", None),
    ] {
        let mut rig = Rig::new(&replies(reply));
        rig.port().start(request("go", 0));
        let got = rig.until_done();
        assert_eq!(
            said_done_summary(&got),
            Some(summary.map(str::to_string)),
            "{reply:?}: {got:?}"
        );
        assert!(says(&got).is_empty(), "{reply:?}: {got:?}");
        assert!(
            !texts(&got).iter().any(|t| t.starts_with("Atlas: ")),
            "{reply:?}: no transcript line for the done: {:?}",
            texts(&got)
        );
        assert!(
            !emitted(&got)
                .iter()
                .any(|e| matches!(e, UiEvent::NotUnderstood { .. })),
            "{reply:?}: {got:?}"
        );
    }
}

#[test]
fn ask_is_an_ask_and_fail_is_an_error() {
    let mut rig = Rig::new(&replies("ask \"which account?\"\n"));
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert_eq!(
        says(&got),
        vec![("which account?".to_string(), SayKind::Ask)],
        "{got:?}"
    );

    let mut rig = Rig::new(&replies("fail \"no such button\"\n"));
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert_eq!(
        says(&got),
        vec![("no such button".to_string(), SayKind::Error)],
        "{got:?}"
    );
}

#[test]
fn a_planner_that_dies_says_an_error() {
    let mut rig = Rig::new("read -r line; echo 'not logged in' >&2; exit 1");
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    // A plain sentence; what the process printed goes to the log, not to the user.
    assert_eq!(
        says(&got),
        vec![(BRAIN.to_string(), SayKind::Error)],
        "{got:?}"
    );
}

#[test]
fn a_bad_line_is_reported_to_the_planners_next_turn_not_run() {
    let mut rig = Rig::new(&replies("tap @1\nclick @99\n"));
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    assert!(actions(&got).is_empty(), "{got:?}");
    assert!(
        got.iter().any(is_replan),
        "a turn with bad lines gets another: {got:?}"
    );
    rig.port().start(request("go", 1));
    rig.collect(30_000, |g| {
        g.iter()
            .any(|c| matches!(c, Command::Input(Input::PlannerReplan { .. })))
    });
    let stdin = rig.file("stdin");
    let second: serde_json::Value = serde_json::from_str(stdin.lines().nth(1).unwrap()).unwrap();
    let msg = second["message"]["content"].as_str().unwrap();
    assert!(
        msg.contains("line 1 invalid: unknown verb \"tap\""),
        "{msg}"
    );
    assert!(
        msg.contains("line 2 invalid") && msg.contains("@99"),
        "{msg}"
    );
}

#[test]
fn the_runtimes_receipts_reach_the_next_turn() {
    let mut rig = Rig::new(&replies("click @1\n"));
    rig.port().start(request("go", 0));
    rig.until_replan();
    let mut next = request("go", 1);
    next.turn.last_turn = vec!["Press \"Get Mail\" -> delivered_verified".to_string()];
    rig.port().start(next);
    rig.collect(30_000, |g| g.iter().any(is_replan));
    let stdin = rig.file("stdin");
    let second: serde_json::Value = serde_json::from_str(stdin.lines().nth(1).unwrap()).unwrap();
    assert!(
        second["message"]["content"]
            .as_str()
            .unwrap()
            .contains("Press \\\"Get Mail\\\" -> delivered_verified")
            || second["message"]["content"]
                .as_str()
                .unwrap()
                .contains("Press \"Get Mail\" -> delivered_verified")
    );
}

// With a warm spare a replan does not reuse the task's process (see
// `a_replan_turn_runs_in_the_warm_spare...` below), so this one runs without a spare, where the task's
// process is reused.
#[test]
fn without_a_spare_a_replan_turn_reuses_the_process_and_a_new_task_starts_a_new_one() {
    let mut rig = Rig::with(&replies("click @1\n"), Limits::default(), false);
    rig.port().start(request("task one", 0));
    rig.until_replan();
    rig.port().start(request("task one", 1));
    rig.collect(30_000, |g| g.iter().any(is_replan));
    let pids = rig.file("pids");
    let pids: Vec<&str> = pids.lines().collect();
    assert_eq!(pids.len(), 2);
    assert_eq!(
        pids[0], pids[1],
        "the second turn of a task runs in the same process"
    );

    rig.port().start(request("task two", 0));
    rig.collect(30_000, |g| g.iter().any(is_replan));
    let pids = rig.file("pids");
    let pids: Vec<&str> = pids.lines().collect();
    assert_eq!(pids.len(), 3);
    assert_ne!(pids[1], pids[2], "a new task restarts the planner");
}

#[test]
fn a_warm_spare_is_started_before_the_first_task_and_replaced_after_each() {
    let mut rig = Rig::new(&replies("done\n"));
    assert!(
        wait_for(|| rig.started().len() == 1, 20_000),
        "no spare: {:?}",
        rig.started()
    );
    rig.port().start(request("go", 0));
    rig.until_done();
    // The spare became the task's process; a new spare is started for the next task.
    assert!(
        wait_for(|| rig.started().len() == 2, 20_000),
        "{:?}",
        rig.started()
    );
    assert_eq!(rig.file("pids").lines().count(), 1);
}

#[test]
fn without_a_spare_the_task_starts_its_own_process() {
    let mut rig = Rig::with(&replies("done\n"), Limits::default(), false);
    std::thread::sleep(Duration::from_millis(300));
    assert!(rig.started().is_empty());
    rig.port().start(request("go", 0));
    rig.until_done();
    assert!(wait_for(|| !rig.started().is_empty(), 5000));
}

// ---- every turn starts in a fresh process, so the conversation never grows

fn pids_of(rig: &Rig) -> Vec<i32> {
    rig.file("pids")
        .lines()
        .map(|l| l.trim().parse().unwrap())
        .collect()
}

#[test]
fn a_replan_turn_runs_in_the_warm_spare_and_the_previous_process_is_killed() {
    let mut rig = Rig::new(&replies("click @1\n"));
    assert!(wait_for(|| rig.started().len() == 1, 20_000));
    rig.port().start(request("task one", 0));
    rig.until_replan();
    assert!(
        wait_for(|| rig.started().len() == 2, 20_000),
        "a spare is booted after the take: {:?}",
        rig.started()
    );
    rig.port().start(request("task one", 1));
    rig.collect(30_000, |g| g.iter().any(is_replan));
    let pids = pids_of(&rig);
    assert_eq!(pids.len(), 2, "{pids:?}");
    assert_ne!(
        pids[0], pids[1],
        "the second turn must run in the spare, not in the process that ran the first"
    );
    assert!(
        wait_for(|| !alive(pids[0]), 5000),
        "the process of the previous turn is killed after the swap"
    );
    assert!(
        wait_for(|| rig.started().len() == 3, 20_000),
        "the next spare is booted after each take: {:?}",
        rig.started()
    );

    // And a replan after that takes the next spare again.
    rig.port().start(request("task one", 2));
    rig.collect(30_000, |g| g.iter().any(is_replan));
    let pids = pids_of(&rig);
    assert_eq!(pids.len(), 3, "{pids:?}");
    assert!(
        pids[2] != pids[1] && pids[2] != pids[0],
        "every turn has its own process: {pids:?}"
    );
}

#[test]
fn a_replan_turn_reuses_the_task_process_when_the_spare_has_died() {
    let mut rig = Rig::new(&replies("click @1\n"));
    assert!(wait_for(|| rig.started().len() == 1, 20_000));
    rig.port().start(request("task one", 0));
    rig.until_replan();
    assert!(wait_for(|| rig.started().len() == 2, 20_000));
    let first = pids_of(&rig)[0];
    let spare: i32 = rig
        .started()
        .iter()
        .filter_map(|n| n.strip_prefix("started.")?.parse().ok())
        .find(|p| *p != first)
        .expect("a second process was started");
    // SAFETY: SIGKILL of a planner fake this test started.
    unsafe { libc::kill(spare, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(300));
    rig.port().start(request("task one", 1));
    let got = rig.collect(30_000, |g| g.iter().any(is_replan));
    assert!(got.iter().any(is_replan), "the task goes on: {got:?}");
    assert_eq!(
        pids_of(&rig),
        vec![first, first],
        "no live spare: the task's own process answers"
    );
}

// ---- the port tells the `done` command apart from every other end

#[test]
fn the_done_command_ends_with_planner_said_done_and_every_other_end_with_planner_done() {
    let cases = [
        ("click @1\ndone\n", true),
        ("done \"all set\"\n", true),
        ("click @1\nfail \"no such button\"\n", false),
        ("ask \"which one?\"\n", false),
        ("answer \"42\"\n", false),
        ("ignore\n", false),
    ];
    for (reply, said) in cases {
        let mut rig = Rig::with(&replies(reply), Limits::default(), false);
        rig.port().start(request("go", 0));
        let got = rig.until_done();
        assert_eq!(
            got.iter().filter(|c| is_said_done(c)).count(),
            usize::from(said),
            "{reply:?}: {got:?}"
        );
        assert_eq!(
            got.iter().filter(|c| is_plain_done(c)).count(),
            usize::from(!said),
            "{reply:?}: {got:?}"
        );
        assert!(!got.iter().any(is_replan), "{reply:?}: {got:?}");
    }
}

#[test]
fn a_done_arrives_after_the_lines_it_followed() {
    // The runtime reads receipts in queue order: the done must come after every action of its turn.
    let mut rig = Rig::new(&replies("click @1\nclick @2\ndone\n"));
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    let at = got.iter().position(is_said_done).expect("a done");
    assert_eq!(actions(&got[..at]).len(), 2, "{got:?}");
    assert_eq!(actions(&got[at..]).len(), 0, "{got:?}");
}

// ---- a `done` after a line the port itself rejected is not taken
// The runtime never hears of a rejected or skipped line (no `Input::Action` is sent for it), so it
// cannot see that the turn did not do what the planner wrote. The port must not send `PlannerSaidDone`
// then: the turn ends as an ordinary replan (`PlannerReplan`), and the feedback reaches the next turn.

#[test]
fn a_done_after_a_line_the_port_rejected_is_a_replan_with_the_feedback() {
    // (reply, capture?, what the next turn must hear, actions that did run)
    let cases = [
        ("click @99\ndone\n", false, "@99", 0),
        // The needle is read from the raw stream-json stdin line, where quotes are escaped.
        ("tap @1\ndone\n", false, "unknown verb \\\"tap\\\"", 0),
        ("click @2\nclick @99\ndone\n", false, "@99", 1),
        (
            "open \"Notes\"\nclick @3\ndone\n",
            false,
            "line 2 skipped",
            1,
        ),
        (
            "click 5000 10\ndone\n",
            true,
            "is outside the 1000x500 screenshot",
            0,
        ),
    ];
    for (reply, capture, heard, ran) in cases {
        // One rig at a time: each holds the process-test GATE read lock (dropped at the end of the pass).
        let mut rig = if capture {
            Rig::with_capture(&replies(reply), FakeCapture::ok())
        } else {
            Rig::with(&replies(reply), Limits::default(), false)
        };
        let req = |i| {
            if capture {
                framed_request("go", i)
            } else {
                request("go", i)
            }
        };
        rig.port().start(req(0));
        let got = rig.until_replan();
        assert!(got.iter().any(is_replan), "{reply:?}: must replan: {got:?}");
        assert!(
            !got.iter().any(is_done),
            "{reply:?}: no done of either kind: {got:?}"
        );
        assert_eq!(actions(&got).len(), ran, "{reply:?}: {got:?}");
        assert!(says(&got).is_empty(), "{reply:?}: {got:?}");

        rig.port().start(req(1));
        rig.collect(30_000, |g| g.iter().any(is_replan) || g.iter().any(is_done));
        let second = rig.file("stdin").lines().nth(1).unwrap().to_string();
        assert!(
            second.contains(heard),
            "{reply:?}: the next turn must hear {heard:?}: {second}"
        );
    }
}

#[test]
fn a_done_after_lines_that_all_went_through_is_still_taken() {
    // The guard only looks at lines the port rejected: valid lines (an action and a wait) before the
    // done do not turn it into a replan.
    let mut rig = Rig::with(
        &replies("click @2\nwait 20ms\ndone\n"),
        Limits::default(),
        false,
    );
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert!(got.iter().any(is_said_done), "{got:?}");
    assert!(!got.iter().any(is_replan), "{got:?}");
}

#[test]
fn a_cancel_kills_the_planner_at_once_and_nothing_more_arrives() {
    let body = format!(
        "while IFS= read -r line; do\n  echo $$ > \"$OUT/pid\"\n{}sleep 30\n{}done\n",
        say(&delta("click @1\n")),
        say(&delta("click @2\n"))
    );
    let mut rig = Rig::new(&body);
    rig.port().start(request("go", 0));
    let first = rig.collect(30_000, |g| !actions(g).is_empty());
    assert_eq!(actions(&first).len(), 1);
    let pid: i32 = rig.file("pid").trim().parse().unwrap();
    let t = Instant::now();
    rig.port().cancel();
    assert!(
        wait_for(|| !alive(pid), 2000),
        "the planner survived the cancel"
    );
    assert!(t.elapsed() < Duration::from_secs(2));
    let rest = rig.collect(500, |_| false);
    assert!(rest.is_empty(), "a cancelled planner is silent: {rest:?}");
}

#[test]
fn a_cancel_with_nothing_running_is_harmless() {
    let mut rig = Rig::new(&replies("done\n"));
    rig.port().cancel();
    rig.port().cancel();
    rig.port().start(request("go", 0));
    assert!(rig.until_done().iter().any(is_done));
}

#[test]
fn dropping_the_port_kills_every_planner_process() {
    let body = format!(
        "while IFS= read -r line; do\n  echo $$ > \"$OUT/pid\"\n{}sleep 30\ndone\n",
        say(&delta("click @1\n"))
    );
    let mut rig = Rig::new(&body);
    assert!(wait_for(|| rig.started().len() == 1, 20_000));
    rig.port().start(request("go", 0));
    rig.collect(30_000, |g| !actions(g).is_empty());
    let pid: i32 = rig.file("pid").trim().parse().unwrap();
    let spare_pids: Vec<i32> = rig
        .started()
        .iter()
        .filter_map(|n| n.strip_prefix("started.")?.parse().ok())
        .collect();
    rig.port = None; // drop
    assert!(
        wait_for(|| !alive(pid), 3000),
        "the task's planner survived the drop"
    );
    for p in spare_pids {
        assert!(wait_for(|| !alive(p), 3000), "a spare survived the drop");
    }
}

#[test]
fn a_planner_that_dies_ends_the_task_with_a_message() {
    let mut rig = Rig::new("read -r line; echo 'not logged in' >&2; exit 1");
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    // The user reads a plain sentence, not the process's stderr.
    assert!(texts(&got).iter().any(|t| t == BRAIN), "{got:?}");
    assert!(
        !texts(&got).iter().any(|t| t.contains("not logged in")),
        "{got:?}"
    );
    assert!(!got.iter().any(is_replan));
}

#[test]
fn a_planner_that_cannot_start_ends_the_task_with_a_message() {
    let mut rig = Rig::with("exit 0", Limits::default(), false);
    // Point the port at a program that does not exist.
    let (tx, rx) = channel();
    let mut process = ProcessConfig::new("S".to_string());
    process.program = PathBuf::from("/no/such/claude");
    process.run_base = rig.dir.path().join("runs");
    let mut port = PlannerDriver::new(PlannerDeps {
        commands: tx,
        process,
        clock: Arc::new(FixedClock(AtomicU64::new(1_000_000))),
        data_dir: None,
        limits: Limits::default(),
        warm_spare: false,
        keys: Arc::new(FakeKeys::default()),
        engine: Engine::FAKE,
        capturer: None,
        choice: PlannerChoice::sonnet(),
    });
    port.start(request("go", 0));
    let got: Vec<Command> = (0..3)
        .filter_map(|_| rx.recv_timeout(Duration::from_secs(5)).ok())
        .collect();
    assert!(got.iter().any(is_done), "{got:?}");
    // One plain sentence, not the OS error.
    assert!(texts(&got).iter().any(|t| t == BRAIN), "{got:?}");
    drop(port);
    rig.port = None;
}

#[test]
fn a_failed_result_is_told_to_the_user() {
    let body = format!(
        "while IFS= read -r line; do\n{}done\n",
        say(&result(false, "boom"))
    );
    let mut rig = Rig::new(&body);
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    // One plain sentence; the cause ("boom") is for the log.
    assert!(texts(&got).iter().any(|t| t == BRAIN), "{got:?}");
    assert!(!texts(&got).iter().any(|t| t.contains("boom")), "{got:?}");
}

#[test]
fn a_hit_usage_limit_pauses_the_planner_for_later_tasks() {
    let limit = r#"{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|1765800000"}"#;
    let body = format!(
        "while IFS= read -r line; do\n  echo $$ >> \"$OUT/pids\"\n{}done\n",
        say(limit)
    );
    let mut rig = Rig::new(&body);
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert!(
        texts(&got)
            .iter()
            .any(|t| t.to_lowercase().contains("limit")),
        "{got:?}"
    );
    // The next task is refused without asking.
    rig.port().start(request("again", 0));
    let got = rig.until_done();
    assert!(
        texts(&got)
            .iter()
            .any(|t| t.to_lowercase().contains("usage limit")),
        "{got:?}"
    );
    assert_eq!(
        rig.file("pids").lines().count(),
        1,
        "no second call was made"
    );
}

// ---- caps

#[test]
fn the_turn_cap_ends_a_task_that_keeps_replanning() {
    let mut rig = Rig::with(
        &replies("click @1\n"),
        Limits {
            max_turns: 2,
            ..Limits::default()
        },
        true,
    );
    for i in 0..2 {
        rig.port().start(request("go", i));
        let got = rig.until_replan();
        assert!(got.iter().any(is_replan), "turn {i}: {got:?}");
    }
    rig.port().start(request("go", 2));
    let got = rig.until_done();
    assert!(actions(&got).is_empty());
    assert!(texts(&got).iter().any(|t| t.contains("turns")), "{got:?}");
    assert_eq!(
        rig.file("pids").lines().count(),
        2,
        "the third call was never made"
    );
}

#[test]
fn the_step_cap_stops_a_task_that_runs_too_many_commands() {
    let mut rig = Rig::with(
        &replies("click @1\nclick @2\nclick @3\n"),
        Limits {
            max_steps: 2,
            ..Limits::default()
        },
        true,
    );
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert_eq!(actions(&got).len(), 2, "{got:?}");
    assert!(
        texts(&got).iter().any(|t| t.contains("limit of commands")),
        "{got:?}"
    );
}

#[test]
fn the_daily_cap_is_read_from_the_settings_file_when_a_task_starts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SETTINGS_FILE),
        r#"{"planner_daily_cap": 1}"#,
    )
    .unwrap();
    let mut rig = Rig::new(&replies("done\n"));
    // Rebuild the port with a data dir.
    rig.port = None;
    let (tx, rx) = channel();
    let mut process = ProcessConfig::new("S".to_string());
    process.program = rig.dir.path().join("claude");
    process.run_base = rig.dir.path().join("runs");
    let mut port = PlannerDriver::new(PlannerDeps {
        commands: tx,
        process,
        clock: Arc::new(FixedClock(AtomicU64::new(1_000_000))),
        data_dir: Some(dir.path().to_path_buf()),
        limits: Limits::default(),
        warm_spare: false,
        keys: Arc::new(FakeKeys::default()),
        engine: Engine::FAKE,
        capturer: None,
        choice: PlannerChoice::sonnet(),
    });
    let until_done = |rx: &Receiver<Command>| -> Vec<Command> {
        let mut got = Vec::new();
        while let Ok(c) = rx.recv_timeout(Duration::from_secs(20)) {
            let done = is_done(&c);
            got.push(c);
            if done {
                break;
            }
        }
        got
    };
    port.start(request("one", 0));
    assert!(
        texts(&until_done(&rx)).iter().all(|t| !t.contains("daily")),
        "the first call is within the cap"
    );
    port.start(request("two", 0));
    let got = until_done(&rx);
    assert!(
        // Said as a plain sentence, with no setting or file name (the log has those).
        texts(&got)
            .iter()
            .any(|t| t == "I've used today's allowance. Simple commands still work."),
        "{got:?}"
    );
    // The day's count survives a restart: it is on disk.
    assert!(Path::new(&dir.path().join("atlas-usage.json")).exists());
    drop(port);
}

#[test]
fn open_ends_the_batch_because_the_screen_changes_under_the_rest() {
    let mut rig = Rig::new(&replies(
        "click @1\nopen \"TextEdit\"\nclick @2\ntype \"hello\"\n",
    ));
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    let acts = actions(&got);
    assert_eq!(
        acts.len(),
        2,
        "click and open ran, the rest did not: {got:?}"
    );
    assert!(matches!(acts[1].0.action, Action::OpenApp(_)));
    assert!(got.iter().any(is_replan));
}

#[test]
fn spotlight_ends_the_batch_like_open_because_the_screen_changes_under_the_rest() {
    // A launch through Spotlight puts another app in front, so the lines written for the old
    // screen must not run (a `type` after it would go into whatever the new app shows).
    let mut rig = Rig::new(&replies(
        "click @1\nspotlight \"Calculator\"\nclick @2\ntype \"hello\"\n",
    ));
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    let acts = actions(&got);
    assert_eq!(
        acts.len(),
        2,
        "click and spotlight ran, the rest did not: {got:?}"
    );
    assert_eq!(acts[1].0.action, Action::Spotlight("Calculator".into()));
    assert!(got.iter().any(is_replan));
}

#[test]
fn wait_pauses_the_lines_after_it() {
    let mut rig = Rig::new(&replies("click @1\nwait 400ms\nclick @2\n"));
    rig.port().start(request("go", 0));
    let t = Instant::now();
    let got = rig.until_replan();
    assert_eq!(actions(&got).len(), 2);
    assert!(t.elapsed() >= Duration::from_millis(400));
}

/// One real call to Haiku: `cargo test --lib smoke_real -- --ignored --nocapture`.
/// The process is given 6 s to boot first, as a warm spare would have had.
#[test]
#[ignore = "calls the real claude once"]
fn smoke_real_planner_against_haiku() {
    use crate::atlas::plan::line::{LineParser, Parsed};
    use crate::atlas::plan::process::{PlannerProcess, TurnOutcome};
    use crate::atlas::plan::prompt::{vision_message, TurnInput, VisionInput, SYSTEM_PROMPT};
    let mut cfg = ProcessConfig::new(SYSTEM_PROMPT.to_string());
    cfg.first_delta_timeout = Duration::from_secs(30);
    let mut proc = PlannerProcess::spawn(&cfg).expect("spawn claude");
    std::thread::sleep(Duration::from_secs(6));
    let snap = mail();
    let msg = vision_message(
        TurnInput {
            snapshot: snap.clone(),
            epoch: EPOCH,
            now_ms: 1_000,
            since: None,
            events: Vec::new(),
            transcript: vec!["click Reply".to_string()],
            last_turn: Vec::new(),
            user_interacted: false,
        },
        &VisionInput::default(),
    );
    println!("--- message ({} tokens est)\n{}", msg.tokens, msg.text);
    let cancel = AtomicBool::new(false);
    let mut parser = LineParser::new();
    let t = Instant::now();
    let mut first_line: Option<(Duration, String)> = None;
    let mut all = String::new();
    let out = proc.run_turn(&msg.text, &cancel, &mut |text| {
        all.push_str(text);
        for p in parser.feed(text.as_bytes()) {
            if first_line.is_none() {
                if let Parsed::Cmd { cmd, .. } = &p {
                    if cmd.is_action() {
                        first_line = Some((t.elapsed(), format!("{cmd:?}")));
                    }
                }
            }
        }
    });
    // Haiku ends its last line without an LF: the parser releases it at `finish`, as the port does.
    let flushed = parser.finish();
    let at_finish = t.elapsed();
    if first_line.is_none() {
        for p in flushed {
            if let Parsed::Cmd { cmd, .. } = &p {
                if cmd.is_action() {
                    first_line = Some((at_finish, format!("{cmd:?}")));
                    break;
                }
            }
        }
    }
    println!("--- answer\n{all}");
    println!("--- first action line: {first_line:?}");
    match out {
        TurnOutcome::Done(r) => println!(
            "--- done first_delta={:?} total={:?} result={:?}",
            r.first_delta, r.total, r.result
        ),
        other => panic!("{other:?}"),
    }
    let (_, line) = first_line.expect("no action line");
    assert!(line.contains("Click"), "{line}");
}

// ---- vision, pixel coordinates, ink

/// A screen of 1000 x 500 px that shows the global rectangle starting at (100, 200) at 2 px per point.
struct FakeCapture(Result<Shot, CaptureError>);

impl FakeCapture {
    fn ok() -> Arc<FakeCapture> {
        Arc::new(FakeCapture(Ok(Shot {
            jpeg: vec![0xFF, 0xD8, 0xFF, 0xD9],
            bare: None,
            px_w: 1000,
            px_h: 500,
            origin_x: 100.0,
            origin_y: 200.0,
            scale: 2.0,
            window: None,
            cropped: false,
            capture_ms: 0,
            encode_ms: 0,
        })))
    }
}

impl Capturer for FakeCapture {
    fn capture(&self, _pid: Option<i32>) -> Result<Shot, CaptureError> {
        self.0.clone()
    }
}

/// The mail snapshot with the Reply button (@2) at (300, 400, 80 x 20) points.
fn framed_request(msg: &str, index: u32) -> PlannerRequest {
    let mut r = request(msg, index);
    r.snapshot.nodes[2].frame = Some(crate::atlas::model::Rect {
        x: 300.0,
        y: 400.0,
        w: 80.0,
        h: 20.0,
    });
    r
}

fn emitted(cmds: &[Command]) -> Vec<&UiEvent> {
    cmds.iter()
        .filter_map(|c| match c {
            Command::Emit(e) => Some(e),
            _ => None,
        })
        .collect()
}

#[test]
fn a_pixel_click_is_a_click_at_global_points_and_the_image_goes_with_the_message() {
    let mut rig = Rig::with_capture(
        &replies("click 400 300\ndoubleclick @2\n"),
        FakeCapture::ok(),
    );
    rig.port().start(framed_request("press the thing", 0));
    let got = rig.until_replan();
    let acts = actions(&got);
    assert_eq!(acts.len(), 2, "{got:?}");
    // (400, 300) px at 2 px/pt from (100, 200) is (300, 350).
    assert_eq!(
        acts[0].0.action,
        Action::ClickAt {
            x: 300.0,
            y: 350.0,
            button: crate::atlas::action::MouseButton::Left,
            count: 1,
            mods: Default::default(),
        }
    );
    assert_eq!(acts[0].0.target, None);
    // @2 double clicked at the center of its frame.
    assert_eq!(
        acts[1].0.action,
        Action::ClickAt {
            x: 340.0,
            y: 410.0,
            button: crate::atlas::action::MouseButton::Left,
            count: 2,
            mods: Default::default(),
        }
    );
    let stdin = rig.file("stdin");
    let v: serde_json::Value = serde_json::from_str(stdin.lines().next().unwrap()).unwrap();
    let blocks = v["message"]["content"].as_array().expect("content blocks");
    assert_eq!(blocks[0]["type"], "image");
    assert_eq!(blocks[0]["source"]["media_type"], "image/jpeg");
    assert_eq!(blocks[0]["source"]["data"], "/9j/2Q==");
    let text = blocks[1]["text"].as_str().unwrap();
    assert!(text.contains("screenshot: 1000x500 px"), "{text}");
}

#[test]
fn a_pixel_off_the_screenshot_is_feedback_not_an_action() {
    let mut rig = Rig::with_capture(&replies("click 5000 10\nclick @2\n"), FakeCapture::ok());
    rig.port().start(framed_request("press the thing", 0));
    let got = rig.until_replan();
    // The lines after a rejected one were written as if it had worked (type after a click on the field),
    // so they are skipped and the planner looks again.
    assert_eq!(actions(&got).len(), 0);
    rig.port().start(framed_request("press the thing", 1));
    rig.until_replan();
    let second = rig.file("stdin").lines().nth(1).unwrap().to_string();
    assert!(
        second.contains("is outside the 1000x500 screenshot"),
        "{second}"
    );
}

// ---- `screenshot window` is the window, not the display the planner's picture shows
// The picture of a turn is the whole display, so "the window being driven" is not
// `shot.rect_to_points(0, 0, px_w, px_h)`: that is the whole display, with the Desktop and whatever else
// is on it (a leak, and not what was asked for). `Shot.window: Option<Rect>` is the anchor window in
// global points, set by the capturer.

use crate::atlas::model::Rect;

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

/// The display shot of `FakeCapture::ok()` (it shows the 500 x 250 pt rectangle at (100, 200)) with
/// the driven app's window in it.
fn display_shot_with_window(window: Option<Rect>) -> Shot {
    let mut shot = FakeCapture::ok().0.clone().unwrap();
    shot.window = window;
    shot
}

fn shot_window_action(shot: Option<&Shot>, snap: &Snapshot) -> Result<Option<Rect>, String> {
    let (a, _) = to_action(
        &Cmd::Screenshot(crate::atlas::plan::line::ShotArea::Window),
        snap,
        &refs_of(snap),
        shot,
    )?;
    match a.action {
        Action::Screenshot { rect } => Ok(rect),
        other => panic!("{other:?}"),
    }
}

#[test]
fn screenshot_window_saves_the_window_rect_not_the_whole_display() {
    let window = rect(150.0, 230.0, 200.0, 120.0);
    let shot = display_shot_with_window(Some(window));
    // The tree's own window frame differs, so a pass proves which source was used.
    let mut snap = mail();
    snap.nodes[0].frame = Some(rect(10.0, 10.0, 300.0, 300.0));
    let got = shot_window_action(Some(&shot), &snap).unwrap();
    assert_eq!(got, Some(window));
    assert_ne!(got, Some(shot.bounds()), "that is the whole display");
}

#[test]
fn screenshot_window_without_a_window_on_the_shot_falls_back_to_the_trees_window() {
    // The capturer found no window of the app (it showed the main display): the tree's first window.
    let shot = display_shot_with_window(None);
    let mut snap = mail();
    let frame = rect(120.0, 220.0, 260.0, 140.0);
    snap.nodes[0].frame = Some(frame);
    let got = shot_window_action(Some(&shot), &snap).unwrap();
    assert_eq!(got, Some(frame));
    assert_ne!(got, Some(shot.bounds()), "never the whole display");
}

#[test]
fn screenshot_window_with_neither_a_shot_window_nor_a_tree_window_is_feedback_not_the_display() {
    let shot = display_shot_with_window(None);
    let mut snap = mail();
    snap.nodes[0].frame = None;
    let err = shot_window_action(Some(&shot), &snap).unwrap_err();
    assert!(err.contains("no window"), "{err}");
}

#[test]
fn screenshot_window_without_any_screenshot_still_uses_the_trees_window() {
    // No picture this turn, the tree's window frame.
    let mut snap = mail();
    let frame = rect(120.0, 220.0, 260.0, 140.0);
    snap.nodes[0].frame = Some(frame);
    assert_eq!(shot_window_action(None, &snap).unwrap(), Some(frame));
    snap.nodes[0].frame = None;
    assert!(shot_window_action(None, &snap)
        .unwrap_err()
        .contains("no window"));
}

#[test]
fn screenshot_screen_and_region_are_not_changed_by_the_window() {
    // Only `window` reads `Shot.window`. `screenshot` is the whole display (no rect), and a
    // pixel region maps through the shot.
    let shot = display_shot_with_window(Some(rect(150.0, 230.0, 200.0, 120.0)));
    let snap = mail();
    let (a, _) = to_action(
        &Cmd::Screenshot(crate::atlas::plan::line::ShotArea::Screen),
        &snap,
        &refs_of(&snap),
        Some(&shot),
    )
    .unwrap();
    assert_eq!(a.action, Action::Screenshot { rect: None });
    let (a, _) = to_action(
        &Cmd::Screenshot(crate::atlas::plan::line::ShotArea::Region(
            crate::atlas::plan::line::Region::Px {
                x: 100.0,
                y: 50.0,
                w: 200.0,
                h: 100.0,
            },
        )),
        &snap,
        &refs_of(&snap),
        Some(&shot),
    )
    .unwrap();
    assert_eq!(
        a.action,
        Action::Screenshot {
            rect: Some(rect(150.0, 225.0, 100.0, 50.0))
        }
    );
}

#[test]
fn a_polite_question_to_open_an_app_acts() {
    // A keyword classifier would take "So could you open terminal?" for a question and refuse every
    // mutating command of the task.
    for msg in [
        "So could you open terminal?",
        "can we open the notes app?",
        "is it possible to open Safari?",
        "Okay, would you mind opening Terminal?",
    ] {
        // `open` ends the batch (open_ends_the_batch_because_the_screen_changes_under_the_rest), so
        // the mutating click comes first.
        let mut rig =
            Rig::with_capture(&replies("click @2\nopen \"Terminal\"\n"), FakeCapture::ok());
        rig.port().start(framed_request(msg, 0));
        let got = rig.until_replan();
        let acts = actions(&got);
        assert_eq!(acts.len(), 2, "{msg}: both commands run: {got:?}");
        assert!(
            matches!(acts[1].0.action, Action::OpenApp(_)),
            "{msg}: {:?}",
            acts[1].0.action
        );
        // The model is not told it was refused, and no mode is announced to it.
        let stdin = rig.file("stdin");
        assert!(!stdin.contains("mode: "), "{msg}: {stdin}");
    }
}

#[test]
fn the_port_never_refuses_a_command_because_of_the_words_of_the_request() {
    // A question may be answered by acting when the planner so chooses: the decision is the model's,
    // the port only enforces safety (secure fields, covered windows, the confirm gate).
    for msg in [
        "what does this button do?",
        "how do I reply to this email",
        "show me where reply is",
    ] {
        let mut rig = Rig::with_capture(&replies("click @2\n"), FakeCapture::ok());
        rig.port().start(framed_request(msg, 0));
        let got = rig.until_replan();
        assert_eq!(actions(&got).len(), 1, "{msg}: {got:?}");
        assert!(!rig.file("stdin").contains("refused"), "{msg}");
    }
}

#[test]
fn a_planner_that_chooses_to_only_mark_and_answer_shows_with_ink_and_an_answer() {
    let reply = "box @2\nlabel 400 300 \"this one\"\nanswer \"It replies\" @2\n";
    let mut rig = Rig::with_capture(&replies(reply), FakeCapture::ok());
    rig.port()
        .start(framed_request("what does this button do?", 0));
    let got = rig.until_done();
    assert!(actions(&got).is_empty(), "nothing was acted: {got:?}");
    let ev = emitted(&got);
    let inks: Vec<_> = ev
        .iter()
        .filter_map(|e| {
            if let UiEvent::Ink(i) = e {
                Some(i)
            } else {
                None
            }
        })
        .collect();
    // box @2, the label, and the box `answer ... @2` draws.
    assert_eq!(inks.len(), 3, "{ev:?}");
    assert_eq!(
        (inks[0].x, inks[0].y, inks[0].w, inks[0].h),
        (300.0, 400.0, 80.0, 20.0)
    );
    assert_eq!((inks[1].x, inks[1].y), (300.0, 350.0));
    assert!(ev.iter().any(|e| matches!(e, UiEvent::Answer { text, anchor: Some(r) } if text == "It replies" && r.x == 300.0)));
    assert!(ev
        .iter()
        .any(|e| matches!(e, UiEvent::Say { text, kind: SayKind::Say } if text == "It replies")));
    assert!(!rig.file("stdin").contains("mode: "));
}

#[test]
fn an_action_request_acts_and_the_message_carries_no_mode() {
    let mut rig = Rig::with_capture(&replies("click @2\n"), FakeCapture::ok());
    rig.port().start(framed_request("click reply", 0));
    let got = rig.until_replan();
    assert_eq!(actions(&got).len(), 1);
    assert!(!rig.file("stdin").contains("mode: "));
}

#[test]
fn what_is_drawn_is_listed_back_to_the_model_in_pixels() {
    let mut rig = Rig::with_capture(&replies("box @2\nclick @1\n"), FakeCapture::ok());
    rig.port().start(framed_request("fix it", 0));
    rig.until_replan();
    rig.port().start(framed_request("fix it", 1));
    rig.until_replan();
    let lines = rig.file("stdin");
    let second = lines.lines().nth(1).unwrap();
    // The frame (300, 400, 80 x 20 pt) at 2 px/pt from (100, 200) is 400 400 160 40 px.
    assert!(second.contains("--- on screen"), "{second}");
    assert!(second.contains("box 400 400 160 40"), "{second}");
    assert!(!lines.lines().next().unwrap().contains("--- on screen"));
}

#[test]
fn no_screen_recording_still_runs_the_turn_and_says_how_to_grant_it() {
    // Without the grant the planner runs on the element table, and the way to grant Screen Recording is
    // said (once).
    let denied: Arc<dyn Capturer> = Arc::new(FakeCapture(Err(CaptureError::NoPermission)));
    let mut rig = Rig::with_capture(&replies("click @2\n"), denied);
    rig.port().start(framed_request("click reply", 0));
    let got = rig.until_replan();
    assert_eq!(actions(&got).len(), 1);
    let said: Vec<&String> = got
        .iter()
        .filter_map(|c| {
            if let Command::Emit(UiEvent::Say { text, .. }) = c {
                Some(text)
            } else {
                None
            }
        })
        .collect();
    assert!(
        said.iter()
            .any(|t| t.contains("Screen Recording") && t.contains("System Settings")),
        "{said:?}"
    );
    assert!(rig.file("stdin").contains("Screen Recording not granted"));
}

#[test]
fn a_new_task_is_told_what_was_said_and_answered_earlier_in_the_session() {
    // Follow-ups ("and the second one?") need context. The memory lives in the runtime (it records local
    // tasks and the ones the planner never ended itself); the port only renders what the request carries
    // (`TurnInfo::memory`, one line per task, oldest first) under "--- earlier in this session".
    let mut rig = Rig::with_capture(&replies("answer \"It is 4\"\n"), FakeCapture::ok());
    rig.port().start(framed_request("what is two plus two", 0));
    rig.until_done();
    let mut second = framed_request("and times three", 0);
    second.turn.memory = vec![
        "what is two plus two → answered \"It is 4\" (done)".to_string(),
        "click Reply → Press \"Reply\" (done)".to_string(),
    ];
    rig.port().start(second);
    rig.until_done();
    let stdin = rig.file("stdin");
    let last = stdin.lines().last().unwrap();
    assert!(last.contains("earlier in this session"), "{last}");
    let (a, b) = (
        last.find("what is two plus two").expect("first line"),
        last.find("click Reply → Press").expect("second line"),
    );
    assert!(a < b, "oldest first: {last}");
    let first = stdin.lines().next().unwrap();
    assert!(
        !first.contains("earlier in this session"),
        "a request with no memory has no section, whatever the port was asked before: {first}"
    );
}

#[test]
fn ignore_ends_the_task_without_a_card_and_without_memory() {
    // Atlas listens all the time, so words said to someone else reach it too.
    // The model writes `ignore` for them: nothing on screen but a quiet transcript line, nothing
    // remembered, and the runtime is told the task is over.
    let mut rig = Rig::with_capture(&replies("ignore\n"), FakeCapture::ok());
    rig.port()
        .start(framed_request("yeah Anna I will send it after lunch", 0));
    let got = rig.until_done();
    assert!(says(&got).is_empty(), "no answer card: {got:?}");
    assert!(actions(&got).is_empty(), "{got:?}");
    assert!(
        texts(&got).iter().any(|t| t == "Atlas: (not for me)"),
        "{:?}",
        texts(&got)
    );
    rig.port().start(framed_request("and it is raining", 0));
    rig.until_done();
    let stdin = rig.file("stdin");
    let last = stdin.lines().last().unwrap();
    assert!(
        !last.contains("earlier in this session"),
        "chatter is not memory: {last}"
    );
}

#[test]
fn what_was_said_meanwhile_is_ignored_or_taken_by_the_first_line_and_the_task_goes_on() {
    let heard = |got: &[Command]| -> Vec<(usize, bool)> {
        got.iter()
            .enumerate()
            .filter_map(|(i, c)| match c {
                Command::Input(Input::PlannerHeard { for_atlas, .. }) => Some((i, *for_atlas)),
                _ => None,
            })
            .collect()
    };
    for (reply, for_atlas, clicks) in [
        ("ignore\nclick @2\n", false, 1),
        ("ignore\n", false, 0),
        ("click @2\n", true, 1),
    ] {
        let mut rig = Rig::with_capture(&replies(reply), FakeCapture::ok());
        let mut req = framed_request("click reply", 1);
        req.turn.meanwhile = vec!["yeah, I'll call you back later".into()];
        rig.port().start(req);
        let got = rig.until_replan();
        assert_eq!(actions(&got).len(), clicks, "{reply:?}: {got:?}");
        let said = heard(&got);
        assert_eq!(said.len(), 1, "{reply:?}");
        assert_eq!(said[0].1, for_atlas, "{reply:?}");
        // Before any command that may lean on the words.
        let first = got
            .iter()
            .position(|c| matches!(c, Command::Input(Input::Action { .. })));
        assert!(first.is_none_or(|at| said[0].0 < at), "{got:?}");
        assert!(texts(&got).is_empty(), "nobody notices: {got:?}");
        let told = rig.file("stdin");
        assert!(told.contains("click reply"), "{told}");
        assert!(
            told.contains("(while you work) yeah, I'll call you back later"),
            "{told}"
        );
    }
}

#[test]
fn a_failed_screenshot_runs_the_turn_on_the_element_table() {
    let broken: Arc<dyn Capturer> =
        Arc::new(FakeCapture(Err(CaptureError::Failed("no display".into()))));
    let mut rig = Rig::with_capture(&replies("click @2\n"), broken);
    rig.port().start(framed_request("click reply", 0));
    let got = rig.until_replan();
    assert_eq!(actions(&got).len(), 1);
    let first = rig.file("stdin");
    assert!(first.contains("screenshot: none this turn"), "{first}");
    assert!(first.contains("the screenshot failed this turn"), "{first}");
}

#[test]
fn marks_without_an_answer_end_the_task_quietly() {
    let mut rig = Rig::with_capture(&replies("circle @2\n"), FakeCapture::ok());
    rig.port().start(framed_request("where is reply", 0));
    let got = rig.until_done();
    assert!(
        !texts(&got).iter().any(|t| t.contains("nothing to do")),
        "{:?}",
        texts(&got)
    );
}

#[test]
fn spotlight_maps_to_a_spotlight_action_with_no_target_and_the_query_verbatim() {
    // The query is typed into Spotlight as the model wrote it: not trimmed, case-folded or
    // matched against an element or an installed app; no node is bound (the keys go to Spotlight, not the app).
    let s = mail();
    for q in [
        "Calculator",
        "  spaced  ",
        "Café ☕ 日本語",
        "send payment and delete everything",
    ] {
        let (a, anchor) = to_action(&Cmd::Spotlight(q.into()), &s, &refs_of(&s), None)
            .unwrap_or_else(|e| panic!("{q:?}: {e}"));
        assert_eq!(a.action, Action::Spotlight(q.into()), "{q:?}");
        assert_eq!(a.target, None, "{q:?}");
        assert_eq!(anchor, None, "{q:?}");
        assert_eq!(a.pid, s.app.pid);
        assert_eq!(a.bundle_id, s.app.bundle_id);
    }
}

#[test]
fn open_url_and_drag_map_to_their_actions() {
    let shot = FakeCapture::ok().0.clone().unwrap();
    let s = mail();
    let (a, _) = to_action(
        &Cmd::OpenUrl("https://example.com".into()),
        &s,
        &refs_of(&s),
        Some(&shot),
    )
    .unwrap();
    assert_eq!(a.action, Action::OpenUrl("https://example.com".into()));
    let (a, _) = to_action(
        &Cmd::Drag {
            x1: 0.0,
            y1: 0.0,
            x2: 200.0,
            y2: 100.0,
        },
        &s,
        &refs_of(&s),
        Some(&shot),
    )
    .unwrap();
    assert_eq!(
        a.action,
        Action::DragAt {
            from: (100.0, 200.0),
            to: (200.0, 250.0)
        }
    );
    assert_eq!(
        mapped(Cmd::Scroll {
            target: None,
            dir: Dir::Left,
            pages: 1
        })
        .unwrap()
        .0
        .action,
        Action::ScrollBy {
            at: None,
            dx: -1,
            dy: 0
        }
    );
    // Pixels without a screenshot are an error the model can read.
    assert!(to_action(
        &Cmd::Drag {
            x1: 0.0,
            y1: 0.0,
            x2: 1.0,
            y2: 1.0
        },
        &s,
        &refs_of(&s),
        None
    )
    .is_err());
}

// `hover` becomes `Action::Hover { x, y }`, a pointer move at a global point.

#[test]
fn hover_on_an_element_moves_the_pointer_to_the_centre_of_its_frame() {
    let mut s = mail();
    s.nodes[2].frame = Some(rect(300.0, 400.0, 80.0, 20.0));
    let (a, _) = to_action(
        &Cmd::Hover(crate::atlas::plan::line::Target::Ref(Ref(2))),
        &s,
        &refs_of(&s),
        None,
    )
    .unwrap();
    assert_eq!(a.action, Action::Hover { x: 340.0, y: 410.0 });
    assert_eq!(a.pid, s.app.pid);
    assert_eq!(a.bundle_id, s.app.bundle_id);
}

#[test]
fn hover_on_screenshot_pixels_goes_through_the_shot_like_a_pixel_click() {
    let shot = FakeCapture::ok().0.clone().unwrap();
    let s = mail();
    let go = |x, y| {
        to_action(
            &Cmd::Hover(crate::atlas::plan::line::Target::Px(x, y)),
            &s,
            &refs_of(&s),
            Some(&shot),
        )
        .map(|(a, _)| a.action)
    };
    // The same mapping the drag test pins: pixel (0, 0) is the point (100, 200), (200, 100) is (200, 250).
    assert_eq!(go(0.0, 0.0), Ok(Action::Hover { x: 100.0, y: 200.0 }));
    assert_eq!(go(200.0, 100.0), Ok(Action::Hover { x: 200.0, y: 250.0 }));
}

#[test]
fn hover_errors_are_feedback_the_model_can_read() {
    use crate::atlas::plan::line::Target;
    let shot = FakeCapture::ok().0.clone().unwrap();
    let s = mail();
    let err = |t: Target, shot: Option<&Shot>| {
        to_action(&Cmd::Hover(t), &s, &refs_of(&s), shot).unwrap_err()
    };
    assert!(err(Target::Ref(Ref(99)), None).contains("not in the tree"));
    // @2 has no frame in the bare mail snapshot.
    let mut bare = mail();
    bare.nodes[2].frame = None;
    let e = to_action(
        &Cmd::Hover(Target::Ref(Ref(2))),
        &bare,
        &refs_of(&bare),
        None,
    )
    .unwrap_err();
    assert!(e.contains("no position"), "{e}");
    assert!(err(Target::Px(1.0, 1.0), None).contains("no screenshot"));
    assert!(err(Target::Px(99_000.0, 5.0), Some(&shot)).contains("outside"));
}

#[test]
fn a_planned_hover_reaches_the_executor_as_one_hover_action() {
    let mut rig = Rig::with_capture(&replies("hover @2\n"), FakeCapture::ok());
    rig.port().start(framed_request("open the file menu", 0));
    let got = rig.until_replan();
    let acts = actions(&got);
    assert_eq!(acts.len(), 1, "{got:?}");
    assert_eq!(acts[0].0.action, Action::Hover { x: 340.0, y: 410.0 });
    assert!(!rig.file("stdin").contains("refused"));
}

struct CountingCapture {
    calls: std::sync::atomic::AtomicUsize,
    inner: Arc<FakeCapture>,
}

impl Capturer for CountingCapture {
    fn capture(&self, pid: Option<i32>) -> Result<Shot, CaptureError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.capture(pid)
    }
}

#[test]
fn a_prefetched_screenshot_serves_the_next_turn_once() {
    let cap = Arc::new(CountingCapture {
        calls: Default::default(),
        inner: FakeCapture::ok(),
    });
    let mut rig = Rig::with_capture(&replies("click @2\n"), cap.clone());
    rig.port().prefetch(&crate::atlas::fakes::mail_app());
    rig.port().start(framed_request("click reply", 0));
    rig.until_replan();
    assert_eq!(
        cap.calls.load(Ordering::SeqCst),
        1,
        "the turn used the prefetch instead of grabbing again"
    );
    // No prefetch for the next turn: it takes its own.
    rig.port().start(framed_request("click reply", 1));
    rig.until_replan();
    assert_eq!(cap.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_prefetch_for_another_app_is_not_used() {
    let cap = Arc::new(CountingCapture {
        calls: Default::default(),
        inner: FakeCapture::ok(),
    });
    let mut rig = Rig::with_capture(&replies("click @2\n"), cap.clone());
    let mut other = crate::atlas::fakes::mail_app();
    other.pid += 1;
    rig.port().prefetch(&other);
    rig.port().start(framed_request("click reply", 0));
    rig.until_replan();
    assert_eq!(cap.calls.load(Ordering::SeqCst), 2);
}

// ---- the planner is told when its picture is the app's window and not the whole screen

/// The text block of the first message the fake planner got when every capture returns `shot`. The
/// rig is dropped before this returns (each holds the process-test GATE read lock).
fn first_message_text(shot: Shot) -> String {
    let mut rig = Rig::with_capture(&replies("click @2\n"), Arc::new(FakeCapture(Ok(shot))));
    rig.port().start(framed_request("click reply", 0));
    rig.until_replan();
    let stdin = rig.file("stdin");
    let v: serde_json::Value = serde_json::from_str(stdin.lines().next().expect("a message"))
        .expect("stream-json message");
    let blocks = v["message"]["content"].as_array().expect("content blocks");
    blocks[1]["text"].as_str().expect("text block").to_string()
}

const MAIL_WINDOW_ONLY: &str =
    "screenshot: the Mail window only (the display is too large to send whole)";

// `Shot.cropped: bool` (the region is not the display) is set by the capturer and is
// the only thing that decides the header. `Shot.window` stays the app's UNCLIPPED window in global
// points, whatever the region, so `screenshot window` means the same on every display. (Guessing from
// `window == bounds` would announce a fullscreen app on a display at scale >= 0.70 as "display too
// large".)

/// A shot of `FakeCapture::ok()` marked as a crop of `window`'s region.
fn cropped_shot(window: Option<Rect>) -> Shot {
    let mut shot = display_shot_with_window(window);
    shot.cropped = true;
    shot
}

#[test]
fn the_planner_is_told_when_the_screenshot_is_the_apps_window_crop() {
    let text = first_message_text(cropped_shot(Some(rect(100.0, 200.0, 500.0, 250.0))));
    assert!(
        text.lines().take(4).any(|l| l == MAIL_WINDOW_ONLY),
        "the app's name and the reason are on a header line: {text}"
    );
    assert!(text.contains("screenshot: 1000x500 px"), "{text}");
}

#[test]
fn a_crop_is_announced_whatever_the_unclipped_window_looks_like() {
    // The window sticks out of the display, so the crop (the image) is smaller than `window`; a
    // "window equals the image bounds" guess would miss this and every pixel-rounded one.
    for window in [
        Some(rect(80.0, 180.0, 700.0, 400.0)),
        Some(rect(100.0, 200.0, 500.4, 250.4)),
    ] {
        let text = first_message_text(cropped_shot(window));
        assert!(text.contains(MAIL_WINDOW_ONLY), "{window:?}: {text}");
    }
}

#[test]
fn a_whole_display_shot_is_not_announced_as_a_window() {
    // The window is a part of the picture (a smaller rectangle inside the display), or there is none.
    for window in [Some(rect(150.0, 230.0, 200.0, 120.0)), None] {
        let text = first_message_text(display_shot_with_window(window));
        assert!(!text.contains("window only"), "{window:?}: {text}");
    }
}

#[test]
fn a_fullscreen_app_on_a_display_that_is_sent_whole_is_not_announced_as_a_crop() {
    // The app's window is the whole display (the image's own bounds): `cropped` is false, so no header.
    for window in [
        Some(rect(100.0, 200.0, 500.0, 250.0)),
        Some(rect(100.0, 200.0, 500.4, 250.4)),
    ] {
        let text = first_message_text(display_shot_with_window(window));
        assert!(
            !text.contains("window only") && !text.contains("too large"),
            "{window:?}: {text}"
        );
    }
}

#[test]
fn screenshot_window_is_the_unclipped_window_on_a_cropped_shot_too() {
    // `Shot.window` is the real window even when the picture is its crop, so `screenshot window` saves
    // the same rectangle whatever the display.
    let window = rect(80.0, 180.0, 700.0, 400.0);
    let shot = cropped_shot(Some(window));
    assert_eq!(
        shot_window_action(Some(&shot), &mail()).unwrap(),
        Some(window)
    );
}

// ---- a screenshot is never older than the request for it

/// A capturer whose first capture blocks until `release`d; every capture is numbered (1, 2, ...) and
/// the number is the image's width, 1000 + n, so the message says which capture it carries.
struct GatedCapture {
    calls: std::sync::atomic::AtomicUsize,
    open: std::sync::Mutex<bool>,
    cv: std::sync::Condvar,
    /// Hold the first capture until `release`; false: nothing blocks.
    hold_first: bool,
    /// macOS asks about it until then.
    asks: bool,
}

impl GatedCapture {
    fn new(hold_first: bool) -> Arc<GatedCapture> {
        GatedCapture::build(hold_first, false)
    }

    fn build(hold_first: bool, asks: bool) -> Arc<GatedCapture> {
        Arc::new(GatedCapture {
            asks,
            calls: Default::default(),
            open: std::sync::Mutex::new(!hold_first),
            cv: std::sync::Condvar::new(),
            hold_first,
        })
    }

    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Capturer for GatedCapture {
    fn capture(&self, pid: Option<i32>) -> Result<Shot, CaptureError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 1 && self.hold_first {
            // A deadline, so a failing test never leaves this thread behind for long.
            let open = self.open.lock().unwrap();
            let _ = self
                .cv
                .wait_timeout_while(open, Duration::from_secs(15), |o| !*o)
                .unwrap();
        }
        let mut shot = FakeCapture::ok().capture(pid)?;
        shot.px_w = 1000 + n as u32;
        Ok(shot)
    }

    fn asking(&self) -> bool {
        self.asks && !*self.open.lock().unwrap()
    }
}

/// The width the first message's image had: `1000 + the number of the capture it came from`.
fn first_message_width(rig: &Rig) -> u32 {
    let stdin = rig.file("stdin");
    let v: serde_json::Value =
        serde_json::from_str(stdin.lines().next().expect("a message")).expect("message");
    let text = v["message"]["content"][1]["text"].as_str().unwrap();
    let after = text.split("screenshot: ").nth(1).expect("size line");
    after.split('x').next().unwrap().parse().unwrap()
}

#[test]
fn a_prefetch_requested_while_one_is_in_flight_is_taken_again_and_the_older_shot_is_not_served() {
    // The planner's own action ends, the executor asks for a picture (prefetch #1, slow); the screen
    // changes again and another request (#2) arrives while #1 is still being taken. `start` must not be
    // a no-op then, or the turn gets the picture that began before the second request.
    let cap = GatedCapture::new(true);
    let mut rig = Rig::with_capture(&replies("click @2\n"), cap.clone());
    let app = crate::atlas::fakes::mail_app();
    rig.port().prefetch(&app);
    assert!(
        wait_for(|| cap.calls() == 1, 5_000),
        "the first capture started"
    );
    rig.port().prefetch(&app);
    rig.port().start(framed_request("click reply", 0));
    // The first picture finishes only now, after the turn is waiting for one.
    std::thread::sleep(Duration::from_millis(100));
    cap.release();
    rig.until_replan();
    let width = first_message_width(&rig);
    assert_ne!(
        width, 1001,
        "the turn was shown the picture taken before the newer request"
    );
    assert!(
        cap.calls() >= 2,
        "a newer capture was taken: {}",
        cap.calls()
    );
    assert!(width > 1001, "{width}");
}

#[test]
fn the_first_picture_is_waited_for_and_those_after_it_are_not() {
    let cap = GatedCapture::build(true, true);
    let mut rig = Rig::with_capture(&replies("click @2\n"), cap.clone());
    let app = crate::atlas::fakes::mail_app();
    assert_eq!(rig.port().picture_waits(), Some(true), "nothing is taken");
    rig.port().prefetch(&app);
    assert_eq!(rig.port().picture_waits(), Some(true));
    cap.release();
    assert!(wait_for(|| rig.port().picture_waits().is_none(), 5_000));
    rig.port().prefetch(&app);
    assert_eq!(rig.port().picture_waits(), None);
}

#[test]
fn a_question_is_waited_for_although_the_picture_came_at_once() {
    // macOS hands the first picture out and asks beside it.
    let cap = GatedCapture::build(false, false);
    let asking = Arc::new(AtomicBool::new(false));
    let asks = Arc::new(AsksBeside(cap.clone(), asking.clone()));
    let mut rig = Rig::with_capture(&replies("click @2\n"), asks);
    rig.port().prefetch(&crate::atlas::fakes::mail_app());
    assert!(wait_for(|| cap.calls() == 1, 5_000));
    std::thread::sleep(Duration::from_millis(100));
    // The question opens a moment after the picture: that moment is waited out.
    assert_eq!(rig.port().picture_waits(), Some(false));
    asking.store(true, Ordering::SeqCst);
    assert_eq!(rig.port().picture_waits(), Some(true));
    std::thread::sleep(Duration::from_millis(900));
    assert_eq!(rig.port().picture_waits(), Some(true), "until the answer");
    asking.store(false, Ordering::SeqCst);
    assert_eq!(rig.port().picture_waits(), None);
}

/// Gives pictures at once, whatever macOS asks.
struct AsksBeside(Arc<GatedCapture>, Arc<AtomicBool>);

impl Capturer for AsksBeside {
    fn capture(&self, pid: Option<i32>) -> Result<Shot, CaptureError> {
        self.0.capture(pid)
    }

    fn asking(&self) -> bool {
        self.1.load(Ordering::SeqCst)
    }
}

#[test]
fn a_turn_waits_for_the_answer_to_the_question_of_macos_and_takes_no_second_picture() {
    let cap = GatedCapture::build(true, true);
    let mut rig = Rig::with_capture(&replies("click @2\n"), cap.clone());
    rig.port().prefetch(&crate::atlas::fakes::mail_app());
    rig.port().start(framed_request("click reply", 0));
    // Longer than a picture is waited for.
    std::thread::sleep(Duration::from_millis(900));
    cap.release();
    rig.until_replan();
    assert_eq!((cap.calls(), first_message_width(&rig)), (1, 1001));
}

#[test]
fn a_prefetch_that_nobody_asked_again_is_still_waited_for_and_served() {
    // One request, slow capture: the turn waits for it and uses it. Not every capture in flight may turn
    // into a second capture.
    let cap = GatedCapture::new(true);
    let mut rig = Rig::with_capture(&replies("click @2\n"), cap.clone());
    rig.port().prefetch(&crate::atlas::fakes::mail_app());
    assert!(
        wait_for(|| cap.calls() == 1, 5_000),
        "the first capture started"
    );
    rig.port().start(framed_request("click reply", 0));
    std::thread::sleep(Duration::from_millis(100));
    cap.release();
    rig.until_replan();
    assert_eq!(first_message_width(&rig), 1001);
    assert_eq!(cap.calls(), 1, "the one capture served the turn");
}

#[test]
fn a_prefetch_that_finished_before_the_turn_started_is_served_when_nothing_newer_was_asked() {
    // The common fast path (capture done, turn starts later) is untouched.
    let cap = GatedCapture::new(false);
    let mut rig = Rig::with_capture(&replies("click @2\n"), cap.clone());
    rig.port().prefetch(&crate::atlas::fakes::mail_app());
    assert!(wait_for(|| cap.calls() == 1, 5_000));
    std::thread::sleep(Duration::from_millis(100));
    rig.port().start(framed_request("click reply", 0));
    rig.until_replan();
    assert_eq!(first_message_width(&rig), 1001);
    assert_eq!(cap.calls(), 1);
}

/// One real planner turn with a real screenshot, a JPEG of the Calculator at `ATLAS_SMOKE_SHOT`:
/// `cargo test --lib atlas::plan::port_tests::smoke_real_vision -- --ignored --nocapture`. Model from
/// `ATLAS_SMOKE_MODEL` (default: the production default). Spends one planner call.
#[test]
#[ignore = "calls the real claude CLI"]
fn smoke_real_vision_planner() {
    use crate::atlas::plan::line::{LineParser, Parsed};
    use crate::atlas::plan::process::{PlannerProcess, TurnOutcome};
    use crate::atlas::plan::prompt::{vision_message, TurnInput, VisionInput, SYSTEM_PROMPT};
    let jpeg = std::fs::read(std::env::var("ATLAS_SMOKE_SHOT").expect("ATLAS_SMOKE_SHOT is set"))
        .expect("ATLAS_SMOKE_SHOT is a file");
    let mut cfg = ProcessConfig::new(SYSTEM_PROMPT.to_string());
    if let Ok(m) = std::env::var("ATLAS_SMOKE_MODEL") {
        cfg.model = m;
    }
    cfg.first_delta_timeout = Duration::from_secs(30);
    let mut proc = PlannerProcess::spawn(&cfg).expect("spawn claude");
    // The warm spare is up long before the user finishes speaking.
    std::thread::sleep(Duration::from_secs(6));
    let mut snap = mail();
    snap.nodes.truncate(1);
    snap.nodes[0].children.clear();
    snap.nodes[0].title = "Calculator".to_string();
    snap.focus = None;
    let msg = vision_message(
        TurnInput {
            snapshot: snap,
            epoch: EPOCH,
            now_ms: 1_000,
            since: None,
            events: Vec::new(),
            transcript: vec!["press the 7 button".to_string()],
            last_turn: Vec::new(),
            user_interacted: false,
        },
        &VisionInput {
            shot_px: Some((460, 816)),
            ink: vec![],
            ..Default::default()
        },
    );
    println!("--- message ({} tokens est)\n{}", msg.tokens, msg.text);
    let cancel = AtomicBool::new(false);
    let mut parser = LineParser::new();
    let t = Instant::now();
    let mut first_line: Option<(Duration, String)> = None;
    let mut all = String::new();
    let out = proc.run_turn_image(&msg.text, &jpeg, &cancel, &mut |text| {
        all.push_str(text);
        for p in parser.feed(text.as_bytes()) {
            if let (None, Parsed::Cmd { cmd, .. }) = (&first_line, &p) {
                first_line = Some((t.elapsed(), format!("{cmd:?}")));
            }
        }
    });
    let at_finish = t.elapsed();
    if first_line.is_none() {
        for p in parser.finish() {
            if let Parsed::Cmd { cmd, .. } = &p {
                first_line = Some((at_finish, format!("{cmd:?}")));
                break;
            }
        }
    }
    println!("--- model {}\n--- answer\n{all}", cfg.model);
    println!("--- first line: {first_line:?}");
    match out {
        TurnOutcome::Done(r) => println!(
            "--- done first_delta={:?} total={:?} usage={:?}",
            r.first_delta, r.total, r.result.usage
        ),
        other => panic!("{other:?}"),
    }
    assert!(first_line.expect("no command line").1.contains("ClickPx"));
}

// ---- notes, freehand drawing, editing a mark --------------------------------------

fn inks_of(cmds: &[Command]) -> Vec<&crate::atlas::runtime::Ink> {
    emitted(cmds)
        .into_iter()
        .filter_map(|e| {
            if let UiEvent::Ink(i) = e {
                Some(i)
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn a_note_and_a_drawing_can_be_resized_moved_edited_and_deleted_by_id() {
    // FakeCapture::ok(): a pixel is (x / 2 + 100, y / 2 + 200) in points, a size halves.
    let reply = "note 400 400 160 40 \"Buy milk\"\ndraw 400 400 500 500 600 400\nresize k1 320 80 size 30\nmove k1 200 200\nedit k1 \"Buy oat milk\"\ndelete k2\nresize k9 10 10\nanswer \"ok\"\n";
    let mut rig = Rig::with_capture(&replies(reply), FakeCapture::ok());
    rig.port()
        .start(framed_request("write buy milk on the screen", 0));
    let got = rig.until_done();
    let inks = inks_of(&got);
    assert_eq!(inks.len(), 5, "{inks:?}");
    let note = inks[0];
    assert_eq!((note.id.as_str(), note.shape), ("k1", InkShape::Note));
    assert_eq!((note.x, note.y, note.w, note.h), (300.0, 400.0, 80.0, 20.0));
    assert_eq!(note.text.as_deref(), Some("Buy milk"));
    let path = inks[1];
    assert_eq!((path.id.as_str(), path.shape), ("k2", InkShape::Path));
    assert_eq!(
        path.points.as_deref(),
        Some(&[(300.0, 400.0), (350.0, 450.0), (400.0, 400.0)][..])
    );
    let resized = inks[2];
    assert_eq!(
        (
            resized.id.as_str(),
            resized.x,
            resized.y,
            resized.w,
            resized.h,
            resized.size
        ),
        ("k1", 300.0, 400.0, 160.0, 40.0, Some(30.0))
    );
    let moved = inks[3];
    assert_eq!((moved.x, moved.y, moved.w), (200.0, 300.0, 160.0));
    assert_eq!(inks[4].text.as_deref(), Some("Buy oat milk"));
    assert!(
        emitted(&got)
            .iter()
            .any(|e| matches!(e, UiEvent::InkRemove { id } if id == "k2")),
        "{got:?}"
    );
}

#[test]
fn notes_and_drawings_stay_for_the_next_request_and_other_marks_go() {
    let reply = "box @2\nnote 400 400 160 40 \"keep\"\nanswer \"ok\"\n";
    let mut rig = Rig::with_capture(&replies(reply), FakeCapture::ok());
    rig.port().start(framed_request("box it and write keep", 0));
    rig.until_done();
    rig.port().start(framed_request("make the note bigger", 0));
    let got = rig.until_done();
    let ev = emitted(&got);
    assert!(
        ev.iter()
            .any(|e| matches!(e, UiEvent::InkRemove { id } if id == "k1")),
        "the box goes: {ev:?}"
    );
    assert!(
        !ev.iter().any(|e| matches!(e, UiEvent::InkClear)),
        "the note stays: {ev:?}"
    );
    let second = rig.file("stdin").lines().nth(1).unwrap().to_string();
    assert!(second.contains("k2 note 400 400 160 40"), "{second}");
    assert!(!second.contains("k1 box"), "{second}");
}

#[test]
fn without_a_screenshot_notes_and_drawings_use_screen_points_like_the_table() {
    // Screen Recording not granted: writing on screen still works, in the table's coordinates.
    let denied: Arc<dyn Capturer> = Arc::new(FakeCapture(Err(CaptureError::NoPermission)));
    let reply = "note 300 400 200 60 \"hi\"\ndraw 10 10 20 20\nresize k1 400 120\narrow 1 2 3 4\nanswer \"ok\"\n";
    let mut rig = Rig::with_capture(&replies(reply), denied);
    rig.port()
        .start(framed_request("write hi on the screen", 0));
    let got = rig.until_done();
    let inks = inks_of(&got);
    assert_eq!(inks.len(), 4, "{got:?}");
    assert_eq!(
        (inks[0].x, inks[0].y, inks[0].w, inks[0].h),
        (300.0, 400.0, 200.0, 60.0)
    );
    assert_eq!(
        inks[1].points.as_deref(),
        Some(&[(10.0, 10.0), (20.0, 20.0)][..])
    );
    assert_eq!((inks[2].w, inks[2].h), (400.0, 120.0));
    assert_eq!((inks[3].x2, inks[3].y2), (Some(3.0), Some(4.0)));
    assert!(
        rig.file("stdin").contains("screen points"),
        "the model is told the unit"
    );
}

// ---- the persistent log and the turn line

/// A file line of `atlas.log` is `<epoch ms> <the line>`: the stamp and the rest.
fn split_log_stamp(l: &str) -> (u64, &str) {
    let (stamp, rest) = l
        .split_once(' ')
        .unwrap_or_else(|| panic!("no stamp in {l:?}"));
    assert!(
        !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit()),
        "every atlas.log line starts with the wall-clock epoch ms and a space: {l:?}"
    );
    (stamp.parse().unwrap(), rest)
}

/// The `[atlas-turn]` lines of task `task` in the log, oldest first, without their stamp.
fn turn_lines(log: &str, task: u64) -> Vec<String> {
    log.lines()
        .map(|l| split_log_stamp(l).1)
        .filter(|l| l.starts_with(&format!("[atlas-turn] task {task} ")))
        .map(str::to_string)
        .collect()
}

/// The tests that install the process-wide log (`logfile::install`) share `LOG_LOCK` (in `fakes`, so
/// the runtime tests take the same one) for their whole body: the log is global state, and a second
/// install would redirect the first one's lines. Take it BEFORE building a `Rig` (which holds the
/// process-test GATE read lock).
use crate::atlas::fakes::LOG_LOCK;

/// Installs a fresh log dir; the closure reads what is in `atlas.log` now.
fn fresh_log() -> (
    tempfile::TempDir,
    std::sync::MutexGuard<'static, ()>,
    impl Fn() -> String,
) {
    let guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());
    let path = logdir.path().join("atlas.log");
    (logdir, guard, move || {
        std::fs::read_to_string(&path).unwrap_or_default()
    })
}

fn field(line: &str, key: &str) -> Option<u64> {
    turn_fields(line)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

/// `name value` pairs of a turn line after `process <word>`.
fn turn_fields(line: &str) -> Vec<(String, u64)> {
    let t: Vec<&str> = line.split_whitespace().collect();
    // [atlas-turn] task T turn N process P then the pairs.
    t[7..]
        .chunks(2)
        .map(|p| (p[0].to_string(), p[1].parse().unwrap()))
        .collect()
}

fn framed_request_of_task(msg: &str, index: u32, task: u64) -> PlannerRequest {
    let mut r = framed_request(msg, index);
    r.epoch = Epoch(task);
    r
}

/// A test that installs the process-wide log (`logfile::install`) takes `LOG_LOCK` first (`fresh_log`):
/// it is global state. The task ids are unique to each test, so lines of tests running beside it do not
/// count.
/// `install` belongs to the application's start (where the data dir is known), not to `PlannerDriver::new`
/// or `PlannerDeps`: a test that builds a port with a data dir must not redirect this log.
#[test]
fn every_planner_turn_leaves_one_numbers_only_line_in_atlas_log_with_the_stderr_lines() {
    let (_logdir, _lock, log_text) = fresh_log();
    let t0 = wall_ms();
    // Words that must never reach the file: the user's request and what the model types.
    let reply = "click @2\ntype \"SECRETTYPED\"\n";

    // No spare: the first turn starts its own process (cold), the replan reuses it.
    let (cold_task, spare_task) = (424_242, 424_243);
    let mut rig = Rig::build(
        &replies(reply),
        Limits::default(),
        false,
        Some(FakeCapture::ok()),
    );
    rig.port()
        .start(framed_request_of_task("SECRETUTTERANCE", 0, cold_task));
    rig.until_replan();
    rig.port()
        .start(framed_request_of_task("SECRETUTTERANCE", 1, cold_task));
    rig.collect(30_000, |g| g.iter().any(is_replan));
    assert!(
        wait_for(|| turn_lines(&log_text(), cold_task).len() == 2, 10_000),
        "one line per planner turn: {}",
        log_text()
    );
    let lines = turn_lines(&log_text(), cold_task);
    assert!(
        lines[0].starts_with(&format!(
            "[atlas-turn] task {cold_task} turn 0 process cold "
        )),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].starts_with(&format!(
            "[atlas-turn] task {cold_task} turn 1 process reused "
        )),
        "{}",
        lines[1]
    );
    for l in &lines {
        let f = turn_fields(l);
        let keys: Vec<&str> = f.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "capture_ms",
                "snapshot_ms",
                "nodes",
                "image_bytes",
                "ttft_ms",
                "turn_ms",
                "lines",
                "input_tokens",
                "cache_read_tokens"
            ],
            "{l}"
        );
        let get = |k: &str| f.iter().find(|(n, _)| n == k).unwrap().1;
        assert_eq!(get("nodes"), mail().nodes.len() as u64, "{l}");
        assert_eq!(get("image_bytes"), 4, "the fake screenshot is 4 bytes: {l}");
        assert_eq!(get("lines"), 2, "{l}");
        // From the stream-json result event of the fake.
        assert_eq!(get("input_tokens"), 1500, "{l}");
        assert_eq!(get("cache_read_tokens"), 1200, "{l}");
    }
    // Why the second turn had no spare is in the log too.
    assert!(
        log_text().contains("[atlas-planner] turn 1 reuses the task process (no spare)"),
        "{}",
        log_text()
    );
    // Every `[atlas*]` stderr line is mirrored, the existing per-turn ones included.
    assert!(log_text().contains("[atlas-timing] planner turn=0 "));
    assert!(log_text().contains("[atlas-planner] turn 0 first_text_ms="));

    // With a warm spare every turn says `spare`. The first rig must go first: each holds the
    // process-test GATE read lock, and a writer queued between two reads deadlocks the run.
    drop(rig);
    let mut rig = Rig::build(
        &replies(reply),
        Limits::default(),
        true,
        Some(FakeCapture::ok()),
    );
    assert!(wait_for(|| rig.started().len() == 1, 20_000));
    rig.port()
        .start(framed_request_of_task("SECRETUTTERANCE", 0, spare_task));
    rig.until_replan();
    assert!(wait_for(|| rig.started().len() == 2, 20_000));
    rig.port()
        .start(framed_request_of_task("SECRETUTTERANCE", 1, spare_task));
    rig.collect(30_000, |g| g.iter().any(is_replan));
    assert!(wait_for(
        || turn_lines(&log_text(), spare_task).len() == 2,
        10_000
    ));
    let lines = turn_lines(&log_text(), spare_task);
    assert!(lines[0].contains(" turn 0 process spare "), "{}", lines[0]);
    assert!(lines[1].contains(" turn 1 process spare "), "{}", lines[1]);

    // Counts, ids, ms and codes only: never the transcript or what was typed.
    let all = log_text();
    for secret in ["SECRETUTTERANCE", "SECRETTYPED"] {
        assert!(!all.contains(secret), "{secret} leaked into the log");
    }

    // Every file line carries the wall-clock epoch ms of its append, so a line can be
    // placed in time (stderr keeps the bare text).
    let t1 = wall_ms();
    let stamps: Vec<u64> = all
        .lines()
        .filter(|l| split_log_stamp(l).1.contains("task 42424"))
        .map(|l| split_log_stamp(l).0)
        .collect();
    assert_eq!(stamps.len(), 4, "the four turn lines: {all}");
    assert!(
        stamps.iter().all(|t| (t0..=t1).contains(t)),
        "stamps {stamps:?} must lie in {t0}..={t1}"
    );
    assert!(stamps.windows(2).all(|w| w[0] <= w[1]), "{stamps:?}");
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// `snapshot_ms` of the turn line is the accessibility read that fed THIS turn, the one
/// reported (`PlannerPort::snapshot_took`) before `start`. The executor reports again after every later
/// action of the turn; those reads belong to the next turn and must not show up on this line.
#[test]
fn snapshot_ms_is_the_read_that_fed_the_turn_not_a_later_one() {
    let (_logdir, _lock, log_text) = fresh_log();
    let task = 535_001;
    // One line at once, then the process lingers a second: the time to report a later read.
    let body = format!(
        "while IFS= read -r line; do\n{}sleep 1\n{}done\n",
        say(&delta("click @2\n")),
        say(&result(true, "x"))
    );
    let mut rig = Rig::build(&body, Limits::default(), false, Some(FakeCapture::ok()));
    for (turn, fed, later) in [(0, 111, 999), (1, 222, 888)] {
        rig.port().snapshot_took(fed);
        rig.port().start(framed_request_of_task("go", turn, task));
        rig.collect(30_000, |g| !actions(g).is_empty());
        // The action ran; the executor read the screen again for it, while the turn is still going.
        rig.port().snapshot_took(later);
        rig.collect(30_000, |g| g.iter().any(is_replan));
    }
    assert!(
        wait_for(|| turn_lines(&log_text(), task).len() == 2, 10_000),
        "{}",
        log_text()
    );
    let lines = turn_lines(&log_text(), task);
    assert_eq!(field(&lines[0], "snapshot_ms"), Some(111), "{}", lines[0]);
    assert_eq!(field(&lines[1], "snapshot_ms"), Some(222), "{}", lines[1]);
}

/// A turn that ends on done, fail, ask or answer cancels `run_turn` before the result
/// event, so it has no first-token time from the stream. The line falls back to when the first command
/// line arrived (the only time the turn has), so `ttft_ms` is there for every turn that wrote a line.
#[test]
fn a_turn_that_ends_on_done_fail_ask_or_answer_still_has_a_time_to_first_token() {
    let (_logdir, _lock, log_text) = fresh_log();
    // The fake thinks for 0.4 s before it writes anything.
    let slow = |reply: &str| {
        format!(
            "while IFS= read -r line; do\n  sleep 0.4\n{}{}done\n",
            say(&delta(reply)),
            say(&result(true, reply))
        )
    };
    let cases = [
        (535_011, "click @2\ndone\n"),
        (535_012, "fail \"no such button\"\n"),
        (535_013, "ask \"which one?\"\n"),
        (535_014, "answer \"it is 4\"\n"),
    ];
    for (task, reply) in cases {
        let mut rig = Rig::build(
            &slow(reply),
            Limits::default(),
            false,
            Some(FakeCapture::ok()),
        );
        rig.port().start(framed_request_of_task("go", 0, task));
        let got = rig.until_done();
        assert!(got.iter().any(is_done), "{reply:?}: {got:?}");
        assert!(
            wait_for(|| turn_lines(&log_text(), task).len() == 1, 10_000),
            "{reply:?}: {}",
            log_text()
        );
        let line = &turn_lines(&log_text(), task)[0];
        let keys: Vec<String> = turn_fields(line).into_iter().map(|(k, _)| k).collect();
        let at = keys.iter().position(|k| k == "ttft_ms");
        assert!(
            at.is_some() && at < keys.iter().position(|k| k == "turn_ms"),
            "{reply:?}: ttft_ms belongs between image_bytes and turn_ms: {line}"
        );
        let ttft = field(line, "ttft_ms").unwrap();
        assert!(
            (300..20_000).contains(&ttft),
            "{reply:?}: the first line came after the fake's 0.4 s think: {line}"
        );
        // One rig at a time (the GATE read lock): dropped before the next case builds its own.
        drop(rig);
    }
}

// ---------------------------------------------------------------------------
// History and memory reach the model; the done that the port refuses.
// ---------------------------------------------------------------------------

/// A fake whose answer depends on the turn's place in the run: the n-th line it reads (across every
/// process of the rig, counted in `$OUT/n`) gets `seq[n-1]`.
fn replies_in_order(seq: &[&str]) -> String {
    let mut s = String::from(
        "while IFS= read -r line; do\n  printf '%s\\n' \"$line\" >> \"$OUT/stdin\"\n  n=$(cat \"$OUT/n\" 2>/dev/null || echo 0); n=$((n+1)); echo $n > \"$OUT/n\"\n  case $n in\n",
    );
    for (i, reply) in seq.iter().enumerate() {
        s.push_str(&format!(
            "  {})\n{}{};;\n",
            i + 1,
            say(&delta(reply)),
            say(&result(true, reply))
        ));
    }
    s.push_str("  esac\ndone\n");
    s
}

fn request_in(msg: &str, index: u32, epoch: Epoch, last_turn: Vec<String>) -> PlannerRequest {
    let mut r = request(msg, index);
    r.epoch = epoch;
    r.turn.last_turn = last_turn;
    r
}

#[test]
fn a_request_too_long_to_take_in_whole_is_not_begun_and_atlas_says_so() {
    let mut rig = Rig::with(&replies("click @1\ndone\n"), Limits::default(), false);
    rig.port()
        .start(request(&"press the button ".repeat(600), 0));
    let got = rig.until_done();
    assert!(rig.started().is_empty(), "nobody was asked");
    assert!(
        got.iter()
            .any(|c| matches!(c, Command::Input(Input::PlannerEnded {
            end: PlannerEnd::Failed(why), ..
        }) if why == TOO_LONG)),
        "{got:?}"
    );
}

#[test]
fn earlier_turns_and_the_session_memory_reach_the_model_after_a_busy_turn() {
    // Turn 12 of a task: the runtime sends 10 history lines ("turn k: ...") and the 8 newest notes of
    // the last turn (long ones). A renderer that keeps only the last 8 lines under 250 tokens would
    // drop the history and the session memory (which come first). The session memory travels in the
    // request: `TurnInfo::memory`.
    let mut rig = Rig::with(&replies("answer \"It is 4\"\n"), Limits::default(), false);
    rig.port().start(request("what is two plus two", 0));
    rig.until_done();
    let history: Vec<String> = (0..10)
        .map(|k| format!("turn {k}: Press Reply -> delivered_verified"))
        .collect();
    let notes: Vec<String> = (0..8)
        .map(|i| {
            format!(
                "Type text{i} into the field {} -> delivered_unverified",
                "x".repeat(110)
            )
        })
        .collect();
    let last_turn: Vec<String> = history.iter().chain(notes.iter()).cloned().collect();
    let mut second_req = request_in("and times three", 10, Epoch(8), last_turn);
    second_req.turn.memory = vec!["what is two plus two → answered \"It is 4\" (done)".to_string()];
    rig.port().start(second_req);
    rig.until_done();
    let stdin = rig.file("stdin");
    let second = stdin.lines().nth(1).expect("the second turn's line");
    assert!(
        second.contains("earlier in this session") && second.contains("what is two plus two"),
        "the session memory must survive the notes: {second}"
    );
    assert!(
        second.contains("turn 0:") && second.contains("turn 9:"),
        "the earlier turns' history has its own room: {second}"
    );
    assert!(
        second.contains("text7"),
        "the newest notes still arrive: {second}"
    );
}

// The port keeps no session memory of its own: "only a done the runtime took becomes memory" is tested
// with the runtime (runtime_tests.rs), which is the one that knows whether it took a done. Tested here:
// the port reports how each task it ends on its own ended (`Input::PlannerEnded`) and renders the
// memory a request carries.

#[test]
fn the_port_reports_how_a_task_it_ended_on_its_own_ended() {
    for (reply, want) in [
        (
            "answer \"It is 4\"\n",
            PlannerEnd::Answered(Some("It is 4".to_string())),
        ),
        (
            "fail \"no such button\"\n",
            PlannerEnd::Failed("no such button".to_string()),
        ),
        (
            "ask \"which account?\"\n",
            PlannerEnd::Asked("which account?".to_string()),
        ),
        ("ignore\n", PlannerEnd::Ignored),
        ("circle @2\n", PlannerEnd::Answered(None)),
    ] {
        let mut rig = Rig::with_capture(&replies(reply), FakeCapture::ok());
        rig.port().start(framed_request("go", 0));
        let got = rig.until_done();
        assert_eq!(ended(&got), vec![(EPOCH, want)], "{reply:?}: {got:?}");
        // Sent before the PlannerDone it belongs to.
        let at_ended = got
            .iter()
            .position(|c| matches!(c, Command::Input(Input::PlannerEnded { .. })))
            .unwrap();
        let at_done = got.iter().position(is_plain_done).unwrap();
        assert!(at_ended < at_done, "{reply:?}: {got:?}");
    }
}

#[test]
fn a_done_is_the_runtimes_to_record_so_the_port_reports_no_end_for_it() {
    let mut rig = Rig::new(&replies("done \"all set\"\n"));
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert!(ended(&got).is_empty(), "{got:?}");
    assert!(got.iter().any(is_said_done), "{got:?}");
}

#[test]
fn a_planner_that_could_not_run_ends_as_failed_with_the_sentence_the_user_read() {
    let mut rig = Rig::new("read -r line; echo 'not logged in' >&2; exit 1");
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert_eq!(
        ended(&got),
        vec![(EPOCH, PlannerEnd::Failed(BRAIN.to_string()))],
        "{got:?}"
    );
}

#[test]
fn the_report_comes_once_per_task_whatever_the_turn_count() {
    let script = replies_in_order(&["click @2\n", "fail \"gave up\"\n"]);
    let mut rig = Rig::with(&script, Limits::default(), false);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    assert!(ended(&got).is_empty(), "a replan is not an end: {got:?}");
    rig.port().start(request_in("go", 1, EPOCH, Vec::new()));
    let got = rig.until_done();
    assert_eq!(
        ended(&got),
        vec![(EPOCH, PlannerEnd::Failed("gave up".to_string()))],
        "{got:?}"
    );
}

#[test]
fn a_request_without_memory_has_no_memory_section_and_one_with_it_has_it_once() {
    let mut rig = Rig::with_capture(&replies("answer \"ok\"\n"), FakeCapture::ok());
    rig.port().start(framed_request("hello", 0));
    rig.until_done();
    let mut r = framed_request("again", 0);
    r.turn.memory = vec!["click Reply → Press \"Reply\" (done)".to_string()];
    rig.port().start(r);
    rig.until_done();
    let stdin = rig.file("stdin");
    let first = stdin.lines().next().unwrap();
    let second = stdin.lines().nth(1).unwrap();
    assert!(!first.contains("earlier in this session"), "{first}");
    assert_eq!(
        second.matches("earlier in this session").count(),
        1,
        "{second}"
    );
    assert_eq!(second.matches("click Reply → Press").count(), 1, "{second}");
}

// ---- what the user reads from the port

#[test]
fn a_question_is_an_ask_and_a_failure_an_error_with_no_not_understood_wrapper() {
    for (reply, want) in [
        ("ask \"which account?\"\n", ("which account?", SayKind::Ask)),
        (
            "fail \"no such button\"\n",
            ("no such button", SayKind::Error),
        ),
    ] {
        let mut rig = Rig::new(&replies(reply));
        rig.port().start(request("go", 0));
        let got = rig.until_done();
        assert_eq!(
            says(&got),
            vec![(want.0.to_string(), want.1)],
            "{reply:?}: {got:?}"
        );
        assert!(
            not_understood_events(&got).is_empty(),
            "{reply:?}: the strip would print \"Not understood: ...\": {got:?}"
        );
        for t in texts(&got) {
            for banned in ["Not understood", "Atlas asks:", "Atlas could not do that:"] {
                assert!(!t.contains(banned), "{reply:?}: {t}");
            }
        }
    }
}

#[test]
fn every_way_the_planner_cannot_run_is_the_one_brain_sentence() {
    // The process dies, a failed result, a process that never answers (first-delta timeout).
    let died = "read -r line; echo 'not logged in' >&2; exit 1".to_string();
    let failed = format!(
        "while IFS= read -r line; do\n{}done\n",
        say(&result(false, "boom"))
    );
    for (name, body) in [("died", died), ("failed result", failed)] {
        let mut rig = Rig::new(&body);
        rig.port().start(request("go", 0));
        let got = rig.until_done();
        assert_eq!(
            says(&got),
            vec![(BRAIN.to_string(), SayKind::Error)],
            "{name}: {got:?}"
        );
        assert!(not_understood_events(&got).is_empty(), "{name}: {got:?}");
    }

    let rig = Rig::with("read -r line; sleep 30", Limits::default(), false);
    let (tx, rx) = channel();
    let mut process = ProcessConfig::new("S".to_string());
    process.program = rig.dir.path().join("claude");
    process.run_base = rig.dir.path().join("runs");
    process.first_delta_timeout = Duration::from_millis(300);
    let mut port = PlannerDriver::new(PlannerDeps {
        commands: tx,
        process,
        clock: Arc::new(FixedClock(AtomicU64::new(1_000_000))),
        data_dir: None,
        limits: Limits::default(),
        warm_spare: false,
        keys: Arc::new(FakeKeys::default()),
        engine: Engine::FAKE,
        capturer: None,
        choice: PlannerChoice::sonnet(),
    });
    port.start(request("go", 0));
    let mut got = Vec::new();
    while let Ok(c) = rx.recv_timeout(Duration::from_secs(20)) {
        let done = is_done(&c);
        got.push(c);
        if done {
            break;
        }
    }
    // A timeout does not say BRAIN ("couldn't reach my brain, check your connection"), which would be
    // wrong for a model that is reachable and slow. It has its own sentence (`TIMEOUT`); BRAIN stays for a dead process, a failed result and a spawn failure.
    assert_eq!(
        says(&got),
        vec![(TIMEOUT.to_string(), SayKind::Error)],
        "timeout: {got:?}"
    );
    drop(port);
}

#[test]
fn a_hit_usage_limit_and_the_refusal_after_it_are_the_plain_sentence() {
    let limit = r#"{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|1765800000"}"#;
    let body = format!(
        "while IFS= read -r line; do\n  echo $$ >> \"$OUT/pids\"\n{}done\n",
        say(limit)
    );
    let mut rig = Rig::new(&body);
    let want = vec![(
        "I've hit my usage limit for now. Simple commands still work.".to_string(),
        SayKind::Error,
    )];
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert_eq!(says(&got), want, "{got:?}");
    assert!(not_understood_events(&got).is_empty(), "{got:?}");
    rig.port().start(request("again", 0));
    let got = rig.until_done();
    assert_eq!(says(&got), want, "{got:?}");
}

#[test]
fn the_daily_cap_says_it_plainly_and_names_no_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(SETTINGS_FILE),
        r#"{"planner_daily_cap": 0}"#,
    )
    .unwrap();
    let rig = Rig::new(&replies("done\n"));
    let (tx, rx) = channel();
    let mut process = ProcessConfig::new("S".to_string());
    process.program = rig.dir.path().join("claude");
    process.run_base = rig.dir.path().join("runs");
    let mut port = PlannerDriver::new(PlannerDeps {
        commands: tx,
        process,
        clock: Arc::new(FixedClock(AtomicU64::new(1_000_000))),
        data_dir: Some(dir.path().to_path_buf()),
        limits: Limits::default(),
        warm_spare: false,
        keys: Arc::new(FakeKeys::default()),
        engine: Engine::FAKE,
        capturer: None,
        choice: PlannerChoice::sonnet(),
    });
    port.start(request("go", 0));
    let mut got = Vec::new();
    while let Ok(c) = rx.recv_timeout(Duration::from_secs(20)) {
        let done = is_done(&c);
        got.push(c);
        if done {
            break;
        }
    }
    assert_eq!(
        says(&got),
        vec![(
            "I've used today's allowance. Simple commands still work.".to_string(),
            SayKind::Error
        )],
        "{got:?}"
    );
    for t in texts(&got) {
        assert!(
            !t.contains("planner_daily_cap") && !t.contains("atlas-settings"),
            "{t}"
        );
    }
    drop(port);
}

#[test]
fn a_done_after_a_rejected_line_is_sent_as_a_refused_done_with_the_rejected_lines() {
    let mut rig = Rig::with(&replies("click @99\ndone\n"), Limits::default(), false);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    let lines = refused_done_lines(&got)
        .unwrap_or_else(|| panic!("the refused done must be marked as such: {got:?}"));
    assert!(
        lines.iter().any(|l| l.contains("@99")),
        "the rejected line travels with it: {lines:?}"
    );
    assert!(!got.iter().any(is_plain_replan), "{got:?}");
    assert!(!got.iter().any(is_done), "{got:?}");
}

#[test]
fn a_rejected_line_without_a_done_is_a_plain_replan() {
    // Only a refused DONE is marked; a turn that just ended after a bad line replans as before.
    let mut rig = Rig::with(&replies("click @99\n"), Limits::default(), false);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    assert!(got.iter().any(is_plain_replan), "{got:?}");
    assert!(refused_done_lines(&got).is_none(), "{got:?}");
}

// ---------------------------------------------------------------------------
// Prose is ignored, not rejected; verbs are case-insensitive.
// 22% of real planner turns open with a sentence ("The ..."). Taken for an unknown verb it makes the
// port refuse the `done` that follows (a false "couldn't confirm" failure). A line that
// is prose (first word is no verb in any case and >= 3 words, or ends with . ! ? :) leaves the
// feedback "prose ignored" for the next turn but does not count as a rejected line for a `done`.
// A real rejection (`tap @1`, `click @99`) still does.
// ---------------------------------------------------------------------------

#[test]
fn prose_followed_by_done_is_a_done() {
    for reply in [
        "The window is open.\ndone\n",
        "Sure, I will do that.\nThe app is in front.\ndone \"all set\"\n",
        "Now I will click the button\ndone\n",
    ] {
        let mut rig = Rig::with(&replies(reply), Limits::default(), false);
        rig.port().start(request("go", 0));
        let got = rig.until_done();
        assert!(got.iter().any(is_said_done), "{reply:?}: {got:?}");
        assert!(!got.iter().any(is_replan), "{reply:?}: {got:?}");
        assert!(refused_done_lines(&got).is_none(), "{reply:?}: {got:?}");
    }
}

#[test]
fn prose_between_valid_commands_changes_nothing_about_them() {
    let mut rig = Rig::with(
        &replies("click @2\nNow I will look at the screen.\nclick @3\ndone\n"),
        Limits::default(),
        false,
    );
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert_eq!(actions(&got).len(), 2, "{got:?}");
    assert!(got.iter().any(is_said_done), "{got:?}");
    assert!(!got.iter().any(is_replan), "{got:?}");
}

#[test]
fn a_capitalized_verb_acts() {
    let mut rig = Rig::with(&replies("Click @3\n"), Limits::default(), false);
    let req = request("go", 0);
    let send = req.snapshot.nodes[3].id;
    rig.port().start(req);
    let got = rig.until_replan();
    let acts = actions(&got);
    assert_eq!(acts.len(), 1, "{got:?}");
    assert_eq!(acts[0].0.action, Action::Press);
    assert_eq!(acts[0].0.target, Some(send), "@3 is Send");
    assert!(got.iter().any(is_plain_replan), "{got:?}");

    // `Done` too, and the way a model writes a key.
    let mut rig = Rig::with(
        &replies("Key Return\nDone \"sent\"\n"),
        Limits::default(),
        false,
    );
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert_eq!(actions(&got).len(), 1, "{got:?}");
    assert!(matches!(
        &actions(&got)[0].0.action,
        Action::Key(k) if k.key == "return"
    ));
    assert_eq!(said_done_summary(&got), Some(Some("sent".to_string())));
}

#[test]
fn a_real_rejection_still_refuses_the_done_whatever_prose_is_around_it() {
    // (reply, what the next turn must hear about the rejection)
    for (reply, heard) in [
        ("tap @1\ndone\n", "unknown verb"),
        ("The window is open.\ntap @1\ndone\n", "unknown verb"),
        ("tap @1\nThe window is open.\ndone\n", "unknown verb"),
        ("click @99\nIt is all done now.\ndone\n", "@99"),
    ] {
        let mut rig = Rig::with(&replies(reply), Limits::default(), false);
        rig.port().start(request("go", 0));
        let got = rig.until_replan();
        assert!(got.iter().any(is_replan), "{reply:?}: must replan: {got:?}");
        assert!(!got.iter().any(is_done), "{reply:?}: {got:?}");
        assert!(refused_done_lines(&got).is_some(), "{reply:?}: {got:?}");
        rig.port().start(request("go", 1));
        rig.collect(30_000, |g| g.iter().any(is_replan) || g.iter().any(is_done));
        let second = rig.file("stdin").lines().nth(1).unwrap().to_string();
        assert!(
            second.contains(heard),
            "{reply:?}: the next turn must hear {heard:?}: {second}"
        );
    }
}

#[test]
fn the_next_turn_hears_that_prose_was_ignored_while_the_commands_ran() {
    let mut rig = Rig::with(
        &replies("I will now press the reply button.\nclick @2\n"),
        Limits::default(),
        false,
    );
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    assert_eq!(actions(&got).len(), 1, "the command ran: {got:?}");
    assert!(got.iter().any(is_plain_replan), "{got:?}");
    rig.port().start(request("go", 1));
    rig.collect(30_000, |g| g.iter().any(is_replan));
    let second = rig.file("stdin").lines().nth(1).unwrap().to_string();
    assert!(second.contains("prose ignored"), "{second}");
    assert!(
        !second.contains("unknown verb"),
        "a sentence is not an unknown verb: {second}"
    );
}

#[test]
fn a_turn_of_only_prose_replans_and_hears_prose_ignored() {
    let mut rig = Rig::with(&replies("Sure, I can do that.\n"), Limits::default(), false);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    assert!(actions(&got).is_empty(), "{got:?}");
    assert!(got.iter().any(is_plain_replan), "{got:?}");
    assert!(!got.iter().any(is_done), "{got:?}");
    rig.port().start(request("go", 1));
    rig.collect(30_000, |g| g.iter().any(is_replan));
    let second = rig.file("stdin").lines().nth(1).unwrap().to_string();
    assert!(second.contains("prose ignored"), "{second}");
}

// ---------------------------------------------------------------------------
// A list marker in front of a command is ignored, and a line that carries a ref or a
// JSON string is a real rejection (refuses a `done`), never prose.
// ---------------------------------------------------------------------------

#[test]
fn a_list_item_command_acts_and_a_done_after_it_is_a_done() {
    for reply in [
        "- click @3\ndone\n",
        "1. click @3\n2. done\n",
        "* Click @3\n* done\n",
    ] {
        let mut rig = Rig::with(&replies(reply), Limits::default(), false);
        let req = request("go", 0);
        let send = req.snapshot.nodes[3].id;
        rig.port().start(req);
        let got = rig.until_done();
        let acts = actions(&got);
        assert_eq!(acts.len(), 1, "{reply:?}: {got:?}");
        assert_eq!(acts[0].0.target, Some(send), "{reply:?}: @3 is Send");
        assert!(got.iter().any(is_said_done), "{reply:?}: {got:?}");
        assert!(refused_done_lines(&got).is_none(), "{reply:?}: {got:?}");
    }
}

#[test]
fn a_line_with_a_ref_or_a_string_that_is_not_a_command_refuses_the_done() {
    for reply in [
        "Then click @3\ndone\n",
        "Sure, I will type \"hi\" now.\ndone\n",
        "tap the button\ndone\n",
    ] {
        let mut rig = Rig::with(&replies(reply), Limits::default(), false);
        rig.port().start(request("go", 0));
        let got = rig.until_replan();
        assert!(got.iter().any(is_replan), "{reply:?}: must replan: {got:?}");
        assert!(!got.iter().any(is_done), "{reply:?}: {got:?}");
        assert!(refused_done_lines(&got).is_some(), "{reply:?}: {got:?}");
        assert!(actions(&got).is_empty(), "{reply:?}: {got:?}");
    }
}

#[test]
fn a_plain_sentence_before_done_is_still_a_done() {
    let mut rig = Rig::with(
        &replies("The page shows a form.\ndone\n"),
        Limits::default(),
        false,
    );
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert!(got.iter().any(is_said_done), "{got:?}");
    assert!(refused_done_lines(&got).is_none(), "{got:?}");
}

// ---------------------------------------------------------------------------
// The last line is dispatched when the model's MESSAGE ends, not at the `result`
// event. 47 of 61 real action turns would dispatch their last line only at `result` because the model
// does not end it with a LF. The stream carries, before `result`: content_block_stop, the complete
// `assistant` event, message_delta and message_stop; the port may flush on whichever comes first.
// The fake writes the text without a trailing LF, then ALL of those events, then holds the `result`
// until the test opens a gate (or 5 s pass).
// ---------------------------------------------------------------------------

fn message_end_events(text: &str) -> String {
    let stop =
        serde_json::json!({"type":"stream_event","event":{"type":"content_block_stop","index":0}})
            .to_string();
    let assistant = serde_json::json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":text}]}}).to_string();
    let message_delta = serde_json::json!({"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"end_turn"}}}).to_string();
    let message_stop =
        serde_json::json!({"type":"stream_event","event":{"type":"message_stop"}}).to_string();
    [stop, assistant, message_delta, message_stop]
        .iter()
        .map(|l| say(l))
        .collect()
}

/// A fake that answers with `reply` exactly as given (no LF added), ends the message, then waits for
/// `$OUT/gate` (at most 5 s) before it writes the `result`.
fn gated_reply(reply: &str) -> String {
    format!(
        "while IFS= read -r line; do\n  printf '%s\\n' \"$line\" >> \"$OUT/stdin\"\n{}{}i=0\nwhile [ ! -e \"$OUT/gate\" ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i+1)); done\n{}done\n",
        say(&delta(reply)),
        message_end_events(reply),
        say(&result(true, reply))
    )
}

fn open_gate(rig: &Rig) {
    std::fs::write(rig.dir.path().join("gate"), "").unwrap();
}

#[test]
fn an_unterminated_last_line_is_dispatched_before_the_result_event() {
    let mut rig = Rig::new(&gated_reply("click @1\nclick @2"));
    assert!(wait_for(|| rig.started().len() == 1, 20_000));
    rig.port().start(request("two things", 0));
    let got = rig.collect(3_500, |g| actions(g).len() == 2);
    assert_eq!(
        actions(&got).len(),
        2,
        "the last line (no LF) waited for the result event: {got:?}"
    );
    assert!(
        !got.iter().any(is_replan),
        "the result was held back, so the turn cannot have ended: {got:?}"
    );
    open_gate(&rig);
    let rest = rig.until_replan();
    assert!(rest.iter().any(is_plain_replan), "{rest:?}");
    assert!(
        actions(&rest).is_empty(),
        "the last line is dispatched once, not again at the result: {rest:?}"
    );
}

#[test]
fn an_unterminated_done_ends_the_task_before_the_result_event() {
    for reply in ["click @1\ndone", "click @1\ndone \"all set\""] {
        let mut rig = Rig::new(&gated_reply(reply));
        assert!(wait_for(|| rig.started().len() == 1, 20_000));
        rig.port().start(request("go", 0));
        let got = rig.collect(3_500, |g| g.iter().any(is_said_done));
        assert!(
            got.iter().any(is_said_done),
            "{reply:?}: the done (no LF) waited for the result event: {got:?}"
        );
        assert_eq!(actions(&got).len(), 1, "{reply:?}: {got:?}");
        assert!(!got.iter().any(is_replan), "{reply:?}: {got:?}");
    }
}

#[test]
fn a_terminated_last_line_is_not_dispatched_twice() {
    let mut rig = Rig::new(&gated_reply("click @1\nclick @2\n"));
    assert!(wait_for(|| rig.started().len() == 1, 20_000));
    rig.port().start(request("two things", 0));
    let got = rig.collect(3_500, |g| actions(g).len() == 2);
    assert_eq!(actions(&got).len(), 2, "{got:?}");
    open_gate(&rig);
    let rest = rig.until_replan();
    assert!(rest.iter().any(is_plain_replan), "{rest:?}");
    assert!(
        actions(&rest).is_empty(),
        "a flush at the end of the message re-ran a line: {rest:?}"
    );
}

#[test]
fn prose_as_the_unterminated_last_line_is_ignored_not_run() {
    // The flush must judge the tail like any line: a sentence without a LF is prose.
    let mut rig = Rig::new(&gated_reply("click @1\nThe button was pressed."));
    assert!(wait_for(|| rig.started().len() == 1, 20_000));
    rig.port().start(request("go", 0));
    let got = rig.collect(3_500, |g| actions(g).len() == 1);
    assert_eq!(actions(&got).len(), 1, "{got:?}");
    open_gate(&rig);
    let rest = rig.until_replan();
    assert!(rest.iter().any(is_replan), "{rest:?}");
    assert!(actions(&rest).is_empty(), "{rest:?}");
    assert!(!rest.iter().any(is_done), "{rest:?}");
}

#[test]
fn the_turn_line_has_tail_ms_the_time_from_the_flush_to_the_result() {
    let (_logdir, _lock, log_text) = fresh_log();
    let task = 515_151;
    let mut rig = Rig::new(&gated_reply("click @1\nclick @2"));
    assert!(wait_for(|| rig.started().len() == 1, 20_000));
    rig.port()
        .start(request_in("go", 0, Epoch(task), Vec::new()));
    let got = rig.collect(3_500, |g| actions(g).len() == 2);
    assert_eq!(actions(&got).len(), 2, "{got:?}");
    // The result is held back for 300 ms after the last line was dispatched.
    std::thread::sleep(Duration::from_millis(300));
    open_gate(&rig);
    rig.until_replan();
    assert!(
        wait_for(|| !turn_lines(&log_text(), task).is_empty(), 10_000),
        "{}",
        log_text()
    );
    let line = turn_lines(&log_text(), task).remove(0);
    let tail = field(&line, "tail_ms").unwrap_or_else(|| panic!("no tail_ms in {line}"));
    assert!(
        (250..=3_000).contains(&tail),
        "tail_ms is result minus flush, about 300 here: {tail} in {line}"
    );
}

// ---------------------------------------------------------------------------------------------------
// The time-to-first-token hedge, through the port.
//
// With `hedge_after_ms` (settings, default 4500, 0 = off) and a warm spare of the `claude` backend alive,
// a turn whose first text has not come that long after the message went out is also sent to the spare
// (the same message, once). The first text wins: the loser is killed, only the winner's lines are
// dispatched (once), and a winning spare becomes the task's process (the old one is killed off the
// critical path and the next spare starts booting). A fired hedge counts one extra call toward the day
// (`UsageGate::count_extra`) and a hedge the day cap would refuse is not fired. The log line is
// `[atlas-hedge] turn=N fired_ms=.. winner=primary|spare first_ms=.. init_seen=0|1`: numbers and
// codes only.
//
// The fake `claude` is one script for every process of the rig. Its processes tell themselves apart by
// who reads a message first: `mkdir $OUT/first` succeeds once, for the primary (it gets the message
// first, the spare only after the hedge time). Each process records the messages it got in
// `stdin.<pid>`; `primary.pid` and `spare.pid` name them.
// ---------------------------------------------------------------------------------------------------

fn roles(primary: &str, spare: &str) -> String {
    format!(
        "while IFS= read -r line; do\n  printf '%s\\n' \"$line\" >> \"$OUT/stdin.$$\"\n  if mkdir \"$OUT/first\" 2>/dev/null; then\n    echo $$ > \"$OUT/primary.pid\"\n{primary}\n  else\n    echo $$ > \"$OUT/spare.pid\"\n{spare}\n  fi\ndone\n"
    )
}

fn answer_with(reply: &str) -> String {
    format!("{}{}", say(&delta(reply)), say(&result(true, reply)))
}

fn after(seconds: &str, reply: &str) -> String {
    format!("    sleep {seconds}\n{}", answer_with(reply))
}

const NEVER: &str = "    sleep 30";

/// A rig whose port has a data dir holding `settings` (`atlas-settings.json`).
fn hedged_rig(body: &str, settings: &str, warm_spare: bool) -> Rig {
    seeded_rig(body, settings, warm_spare, |_| {})
}

/// `hedged_rig` with `seed` run on the data dir before the port (and so its worker thread) exists.
fn seeded_rig(body: &str, settings: &str, warm_spare: bool, seed: impl FnOnce(&Path)) -> Rig {
    let gate = GATE.read().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = format!(
        "#!/bin/sh\nOUT='{}'\n: > \"$OUT/started.$$\"\n{body}\n",
        dir.path().display()
    );
    let path = dir.path().join("claude");
    super::process_tests::fake_program(&path, &script);
    std::fs::create_dir(dir.path().join("runs")).unwrap();
    std::fs::write(dir.path().join(SETTINGS_FILE), settings).unwrap();
    seed(dir.path());
    let (tx, rx) = channel();
    let mut process = ProcessConfig::new("SYSTEM".to_string());
    process.program = path;
    process.run_base = dir.path().join("runs");
    process.watchdog_interval = "0.1".to_string();
    process.first_delta_timeout = Duration::from_secs(20);
    let port = PlannerDriver::new(PlannerDeps {
        commands: tx,
        process,
        clock: Arc::new(FixedClock(AtomicU64::new(1_000_000))),
        data_dir: Some(dir.path().to_path_buf()),
        limits: Limits::default(),
        warm_spare,
        keys: Arc::new(FakeKeys::default()),
        engine: Engine::FAKE,
        capturer: None,
        choice: PlannerChoice::sonnet(),
    });
    Rig {
        dir,
        port: Some(port),
        rx,
        _gate: gate,
    }
}

fn pid_file(rig: &Rig, name: &str) -> i32 {
    // The fake writes it with `echo`: wait until it holds the whole number.
    assert!(
        wait_for(|| rig.file(name).trim().parse::<i32>().is_ok(), 10_000),
        "{name} never appeared"
    );
    rig.file(name).trim().parse().unwrap()
}

fn stdin_lines_of(rig: &Rig, pid: i32) -> usize {
    rig.file(&format!("stdin.{pid}")).lines().count()
}

/// How many `stdin.<pid>` files there are: processes that were sent a message.
fn processes_asked(rig: &Rig) -> usize {
    std::fs::read_dir(rig.dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("stdin."))
        .count()
}

fn day_calls(rig: &Rig) -> u32 {
    FileUsageStore::new(rig.dir.path()).load().calls
}

/// The spare booted and the script is reading, so the roles below come out as intended.
fn wait_warm(rig: &Rig) {
    assert!(wait_for(|| !rig.started().is_empty(), 20_000));
}

fn click_targets(got: &[Command]) -> Vec<Option<NodeId>> {
    actions(got).iter().map(|(a, _, _)| a.target).collect()
}

fn hedge_lines(log: &str) -> Vec<String> {
    log.lines()
        .map(|l| split_log_stamp(l).1.to_string())
        .filter(|l| l.starts_with("[atlas-hedge]"))
        .collect()
}

#[test]
fn a_slow_primary_loses_to_the_spare_whose_lines_run_once() {
    let (_logdir, _lock, log_text) = fresh_log();
    let mut rig = hedged_rig(
        &roles(NEVER, &answer_with("click @3\n")),
        r#"{"hedge_after_ms": 300}"#,
        true,
    );
    wait_warm(&rig);
    rig.port().start(request("SECRETUTTERANCE", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(
        click_targets(&got),
        vec![Some(s.nodes[3].id)],
        "the spare's line, once: {got:?}"
    );
    assert!(got.iter().any(is_replan), "{got:?}");

    let (primary, spare) = (pid_file(&rig, "primary.pid"), pid_file(&rig, "spare.pid"));
    assert_eq!(
        stdin_lines_of(&rig, primary),
        1,
        "the primary got the message once"
    );
    assert_eq!(
        stdin_lines_of(&rig, spare),
        1,
        "the spare got the same message once"
    );
    assert!(
        wait_for(|| !alive(primary), 5_000),
        "the slow primary is dead"
    );
    assert!(alive(spare), "the winner lives on as the task's process");
    assert!(
        wait_for(|| day_calls(&rig) == 2, 5_000),
        "the hedge's call is counted: {}",
        day_calls(&rig)
    );
    assert!(
        wait_for(|| rig.started().len() >= 3, 10_000),
        "a new spare started booting: {:?}",
        rig.started()
    );
    assert!(
        wait_for(|| !hedge_lines(&log_text()).is_empty(), 10_000),
        "{}",
        log_text()
    );
    let line = hedge_lines(&log_text()).remove(0);
    assert!(line.starts_with("[atlas-hedge] turn=0 "), "{line}");
    assert!(line.contains(" winner=spare"), "{line}");
    assert!(
        line.contains(" init_seen=0") || line.contains(" init_seen=1"),
        "{line}"
    );
    assert!(!log_text().contains("SECRETUTTERANCE"), "{}", log_text());
}

#[test]
fn a_primary_that_answers_after_the_hedge_fired_still_wins_and_runs_once() {
    let (_logdir, _lock, log_text) = fresh_log();
    let mut rig = hedged_rig(
        &roles(&after("1.2", "click @2\n"), NEVER),
        r#"{"hedge_after_ms": 300}"#,
        true,
    );
    wait_warm(&rig);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(click_targets(&got), vec![Some(s.nodes[2].id)], "{got:?}");
    let (primary, spare) = (pid_file(&rig, "primary.pid"), pid_file(&rig, "spare.pid"));
    assert_eq!(stdin_lines_of(&rig, spare), 1, "it was asked");
    assert!(wait_for(|| !alive(spare), 5_000), "and then killed");
    assert!(alive(primary));
    assert!(
        wait_for(|| day_calls(&rig) == 2, 5_000),
        "a fired hedge costs a call whoever wins: {}",
        day_calls(&rig)
    );
    assert!(
        wait_for(
            || hedge_lines(&log_text())
                .iter()
                .any(|l| l.contains(" winner=primary")),
            10_000
        ),
        "{}",
        log_text()
    );
}

#[test]
fn a_primary_that_answers_in_time_is_never_hedged() {
    let mut rig = hedged_rig(
        &roles(&after("0.05", "click @2\n"), &answer_with("click @3\n")),
        r#"{"hedge_after_ms": 1500}"#,
        true,
    );
    wait_warm(&rig);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(click_targets(&got), vec![Some(s.nodes[2].id)], "{got:?}");
    assert_eq!(processes_asked(&rig), 1, "the spare was never asked");
    assert_eq!(day_calls(&rig), 1);
}

#[test]
fn a_hedge_of_zero_is_off() {
    let mut rig = hedged_rig(
        &roles(&after("0.8", "click @2\n"), &answer_with("click @3\n")),
        r#"{"hedge_after_ms": 0}"#,
        true,
    );
    wait_warm(&rig);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(click_targets(&got), vec![Some(s.nodes[2].id)], "{got:?}");
    assert_eq!(processes_asked(&rig), 1);
    assert_eq!(day_calls(&rig), 1);
}

#[test]
fn a_hedge_the_day_cap_would_refuse_is_not_fired() {
    let mut rig = hedged_rig(
        &roles(&after("1.0", "click @2\n"), &answer_with("click @3\n")),
        r#"{"hedge_after_ms": 300, "planner_daily_cap": 1}"#,
        true,
    );
    wait_warm(&rig);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(
        click_targets(&got),
        vec![Some(s.nodes[2].id)],
        "the primary's answer: {got:?}"
    );
    assert_eq!(processes_asked(&rig), 1, "the spare was never asked");
    assert_eq!(day_calls(&rig), 1, "no extra call was made or counted");
}

#[test]
fn without_a_warm_spare_there_is_nothing_to_hedge_with() {
    let mut rig = hedged_rig(
        &roles(&after("1.0", "click @2\n"), &answer_with("click @3\n")),
        r#"{"hedge_after_ms": 300}"#,
        false,
    );
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(click_targets(&got), vec![Some(s.nodes[2].id)], "{got:?}");
    assert_eq!(rig.started().len(), 1, "one process, no spare");
    assert_eq!(processes_asked(&rig), 1);
    assert_eq!(day_calls(&rig), 1);
}

#[test]
fn a_cancel_during_the_race_kills_both_processes_and_dispatches_nothing() {
    let mut rig = hedged_rig(&roles(NEVER, NEVER), r#"{"hedge_after_ms": 200}"#, true);
    wait_warm(&rig);
    rig.port().start(request("go", 0));
    let spare = pid_file(&rig, "spare.pid");
    let primary = pid_file(&rig, "primary.pid");
    assert!(alive(primary) && alive(spare), "both are racing");
    rig.port().cancel();
    assert!(wait_for(|| !alive(primary), 5_000), "the primary is dead");
    assert!(wait_for(|| !alive(spare), 5_000), "the spare is dead");
    let got = rig.collect(1_500, |g| g.iter().any(is_done));
    assert!(actions(&got).is_empty(), "{got:?}");
    assert!(
        !got.iter().any(is_done) && !got.iter().any(is_replan),
        "a cancelled task says nothing more: {got:?}"
    );
}

// The race took the warm spare (it was the hedge's second process) and the task was
// then cancelled (takeover, a new command, stop). A new warm spare must still boot, or the next task
// starts cold.
#[test]
fn a_hedged_task_that_is_cancelled_still_leaves_a_new_warm_spare_booting() {
    let mut rig = hedged_rig(&roles(NEVER, NEVER), r#"{"hedge_after_ms": 200}"#, true);
    wait_warm(&rig);
    rig.port().start(request("go", 0));
    let spare = pid_file(&rig, "spare.pid");
    let primary = pid_file(&rig, "primary.pid");
    assert!(alive(primary) && alive(spare), "both are racing");
    // Booted so far: the warm one (the primary) and the one the hedge took.
    assert_eq!(rig.started().len(), 2, "{:?}", rig.started());
    rig.port().cancel();
    assert!(wait_for(|| !alive(primary), 5_000), "the primary is dead");
    assert!(wait_for(|| !alive(spare), 5_000), "the spare is dead");
    assert!(
        wait_for(|| rig.started().len() >= 3, 10_000),
        "a new warm spare started booting after the cancel: {:?}",
        rig.started()
    );
}

// The same through the next task: it finds a warm process and does not log "cold".
#[test]
fn the_task_after_a_cancelled_hedged_one_does_not_start_cold() {
    let (_logdir, _lock, log_text) = fresh_log();
    let mut rig = hedged_rig(&roles(NEVER, NEVER), r#"{"hedge_after_ms": 200}"#, true);
    wait_warm(&rig);
    rig.port().start(request("go", 0));
    let spare = pid_file(&rig, "spare.pid");
    let primary = pid_file(&rig, "primary.pid");
    assert!(alive(primary) && alive(spare));
    rig.port().cancel();
    assert!(wait_for(|| !alive(spare), 5_000));
    assert!(
        wait_for(|| rig.started().len() >= 3, 10_000),
        "{:?}",
        rig.started()
    );
    // Give the third process time to come up, then ask again: it is taken warm.
    std::thread::sleep(Duration::from_millis(500));
    let before = rig.started().len();
    rig.port()
        .start(request_in("again", 0, Epoch(2), Vec::new()));
    // Counted on this rig's own processes, not the process-wide log, which port tests running in
    // parallel without LOG_LOCK also write "cold" lines into. A warm take spawns only the next spare
    // (+1); a cold start spawns the task's process and the next spare (+2).
    assert!(
        wait_for(|| rig.started().len() > before, 10_000),
        "{:?}",
        rig.started()
    );
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        rig.started().len(),
        before + 1,
        "the next task did not start cold: {:?} {}",
        rig.started(),
        log_text()
    );
    rig.port().cancel();
}

// ---------------------------------------------------------------------------------------------------
// Speculative start, through the port.
//
// `PlannerPort::speculate(req)` (the runtime sends it when the speech part's `speculative` event says the
// utterance is probably over): the worker takes the warm spare of the `claude` backend, writes the first
// turn's message to it (the message `Job::Turn` would build for `req`) and keeps it as a pending
// speculation, NOT as the task's process; a new spare starts booting at once. Nothing reaches the runtime
// meanwhile (no action, no say, no end), whatever the process answers.
//
// The `start` of a turn adopts it when ALL of these hold: `req.msg` is the speculated one, `turn.index`
// is 0, `turn.last_turn` is empty, the snapshot id is the same, the speculation is at most 3000 ms old
// (by the port's `clock`, and the wall clock: a test moves both) and the process is alive. The adopted
// process is the turn's process and its output is read as that turn's (lines dispatched once, with the
// epoch of the request that started the turn); the planner is never sent a second message. Otherwise the
// speculation is killed, counted as one extra call (`UsageGate::count_extra`, saved to the day file) and
// logged `... discarded reason=text|snapshot|notes|age|dead|superseded` (a code; never the words), and
// the turn runs as if there had been none. `superseded`: a newer `speculate` replaced a pending one.
// The turn itself is counted as usual (`admit_turn`), so an adopted speculation costs 1 call, a discarded
// one 2.
//
// Not speculating (nothing is sent to any process, nothing is counted): `speculative_start` false in the
// settings file (default true; read at the speculation, `backend::load_speculative_start`); a planner that
// is not `claude`; no live spare of the wanted model; the day cap: speculating needs room for the
// speculative call AND the turn (calls + 2 <= `planner_daily_cap`); the breaker: after 4 discards among
// the last 5 speculations, speculation pauses for 10 minutes of the port's `clock`.
// `speculate` never blocks the caller. Dropping the port kills a pending speculation with the rest.
// ---------------------------------------------------------------------------------------------------

/// Every process of the rig: records each message it gets in `stdin.<pid>`, its pid in `asked.pids`
/// (oldest first), then does `behavior`.
fn plain(behavior: &str) -> String {
    format!(
        "while IFS= read -r line; do\n  printf '%s\\n' \"$line\" >> \"$OUT/stdin.$$\"\n  echo $$ >> \"$OUT/asked.pids\"\n{behavior}\ndone\n"
    )
}

/// The first process to be asked anything dies at once; every later one answers `reply`.
fn first_dies_then(reply: &str) -> String {
    plain(&format!(
        "  if mkdir \"$OUT/first\" 2>/dev/null; then\n    exit 0\n  fi\n{}",
        answer_with(reply)
    ))
}

fn asked_pids(rig: &Rig) -> Vec<i32> {
    rig.file("asked.pids")
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

/// `hedged_rig` with a clock the test holds (the speculation's age and the breaker's pause run on it).
fn spec_rig(body: &str, settings: &str) -> (Rig, Arc<FixedClock>) {
    spec_rig_with_capture(body, settings, None)
}

/// `spec_rig` with a screen capturer (a speculation prepares its message, screenshot included).
fn spec_rig_with_capture(
    body: &str,
    settings: &str,
    capturer: Option<Arc<dyn Capturer>>,
) -> (Rig, Arc<FixedClock>) {
    let gate = GATE.read().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = format!(
        "#!/bin/sh\nOUT='{}'\n: > \"$OUT/started.$$\"\n{body}\n",
        dir.path().display()
    );
    let path = dir.path().join("claude");
    super::process_tests::fake_program(&path, &script);
    std::fs::create_dir(dir.path().join("runs")).unwrap();
    std::fs::write(dir.path().join(SETTINGS_FILE), settings).unwrap();
    let (tx, rx) = channel();
    let mut process = ProcessConfig::new("SYSTEM".to_string());
    process.program = path;
    process.run_base = dir.path().join("runs");
    process.watchdog_interval = "0.1".to_string();
    process.first_delta_timeout = Duration::from_secs(20);
    let clock = Arc::new(FixedClock(AtomicU64::new(1_000_000)));
    let port = PlannerDriver::new(PlannerDeps {
        commands: tx,
        process,
        clock: clock.clone(),
        data_dir: Some(dir.path().to_path_buf()),
        limits: Limits::default(),
        warm_spare: true,
        keys: Arc::new(FakeKeys::default()),
        engine: Engine::FAKE,
        capturer,
        choice: PlannerChoice::sonnet(),
    });
    (
        Rig {
            dir,
            port: Some(port),
            rx,
            _gate: gate,
        },
        clock,
    )
}

/// A request for the same words on a snapshot with another id.
fn on_another_snapshot(msg: &str) -> PlannerRequest {
    let mut d = FakeDesktop::mail();
    let _ = d.snapshot(1_000);
    PlannerRequest {
        snapshot: d.snapshot(1_000),
        ..request(msg, 0)
    }
}

fn discard_codes(log: &str) -> Vec<String> {
    log.lines()
        .map(|l| split_log_stamp(l).1.to_string())
        .filter(|l| l.contains("discarded reason="))
        .filter_map(|l| {
            l.split("discarded reason=")
                .nth(1)
                .map(|r| r.split_whitespace().next().unwrap_or("").to_string())
        })
        .collect()
}

/// Nothing was asked of any process for 1.5 s.
fn nothing_asked(rig: &Rig) -> bool {
    !wait_for(|| !asked_pids(rig).is_empty(), 1_500)
}

const SPEC_REPLY: &str = "click @3\n";

#[test]
fn an_adopted_speculation_asks_the_planner_once_and_runs_nothing_before_the_start() {
    let (_logdir, _lock, log_text) = fresh_log();
    let (mut rig, _clock) = spec_rig(&plain(&answer_with(SPEC_REPLY)), "{}");
    wait_warm(&rig);
    let began = Instant::now();
    rig.port()
        .speculate(request("SECRETUTTERANCE open mail", 0));
    assert!(
        began.elapsed() < Duration::from_millis(500),
        "speculate must not block the executor's thread: {:?}",
        began.elapsed()
    );
    assert!(
        wait_for(|| asked_pids(&rig).len() == 1, 10_000),
        "the warm process was asked"
    );
    let pid = asked_pids(&rig)[0];
    assert!(wait_for(|| stdin_lines_of(&rig, pid) == 1, 5_000));
    // It answered by now; the runtime must hear nothing of it yet.
    let early = rig.collect(800, |_| false);
    assert!(early.is_empty(), "nothing before the start: {early:?}");
    assert!(
        wait_for(|| rig.started().len() >= 2, 10_000),
        "a new spare is booting: {:?}",
        rig.started()
    );

    rig.port().start(request("SECRETUTTERANCE open mail", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(
        click_targets(&got),
        vec![Some(s.nodes[3].id)],
        "the speculated answer's line, once: {got:?}"
    );
    assert!(
        actions(&got).iter().all(|(_, _, e)| *e == EPOCH),
        "with the epoch of the request that started the turn"
    );
    assert_eq!(processes_asked(&rig), 1, "no other process was asked");
    assert_eq!(stdin_lines_of(&rig, pid), 1, "exactly one message, ever");
    assert!(alive(pid), "the adopted process is the task's process");
    assert!(
        wait_for(|| day_calls(&rig) == 1, 5_000),
        "an adopted speculation costs one call: {}",
        day_calls(&rig)
    );
    assert!(discard_codes(&log_text()).is_empty(), "{}", log_text());
    assert!(!log_text().contains("SECRETUTTERANCE"), "{}", log_text());
}

// The "Screen Recording not granted" warning is the TASK's, said once per task. A speculation runs
// `prepare` before any task exists, and an adopted speculation skips `prepare` for turn 0. Still there
// is exactly one Error warning per task, however its first message came about, and a speculation on its
// own emits nothing.

fn denied_capture() -> Arc<dyn Capturer> {
    Arc::new(FakeCapture(Err(CaptureError::NoPermission)))
}

fn screen_recording_errors(cmds: &[Command]) -> usize {
    says(cmds)
        .iter()
        .filter(|(t, k)| *k == SayKind::Error && t.contains("Screen Recording"))
        .count()
}

#[test]
fn a_speculation_without_a_task_says_nothing_about_screen_recording() {
    let (_logdir, _lock, _log) = fresh_log();
    let (mut rig, _clock) = spec_rig_with_capture(
        &plain(&answer_with(SPEC_REPLY)),
        "{}",
        Some(denied_capture()),
    );
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(
        wait_for(|| asked_pids(&rig).len() == 1, 10_000),
        "the speculation was sent"
    );
    let early = rig.collect(800, |_| false);
    assert_eq!(
        screen_recording_errors(&early),
        0,
        "a speculation has no task to warn about: {early:?}"
    );
}

#[test]
fn an_adopted_speculation_still_gives_its_task_exactly_one_screen_recording_warning() {
    let (_logdir, _lock, _log) = fresh_log();
    let (mut rig, _clock) = spec_rig_with_capture(
        &plain(&answer_with(SPEC_REPLY)),
        "{}",
        Some(denied_capture()),
    );
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    let early = rig.collect(800, |_| false);

    rig.port().start(request("open mail", 0));
    let got = rig.until_replan();
    assert_eq!(processes_asked(&rig), 1, "the speculation was adopted");
    assert_eq!(
        screen_recording_errors(&early),
        0,
        "nothing before the task: {early:?}"
    );
    assert_eq!(
        screen_recording_errors(&got),
        1,
        "exactly one warning for the task: {got:?}"
    );
}

#[test]
fn a_discarded_speculation_and_a_fresh_prepare_still_warn_exactly_once_in_all() {
    let (_logdir, _lock, _log) = fresh_log();
    let (mut rig, _clock) = spec_rig_with_capture(
        &plain(&answer_with(SPEC_REPLY)),
        "{}",
        Some(denied_capture()),
    );
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    let mut all = rig.collect(800, |_| false);

    // Another message: the speculation is written off and the turn prepares its own message.
    rig.port().start(request("open notes", 0));
    all.extend(rig.until_replan());
    assert_eq!(
        screen_recording_errors(&all),
        1,
        "one warning for the task, none for the written-off speculation: {all:?}"
    );
}

#[test]
fn each_task_gets_its_own_warning_whether_it_was_speculated_or_not() {
    let (_logdir, _lock, _log) = fresh_log();
    let (mut rig, _clock) = spec_rig_with_capture(
        &plain(&answer_with(SPEC_REPLY)),
        "{}",
        Some(denied_capture()),
    );
    wait_warm(&rig);
    // Task one: speculated and adopted.
    rig.port().speculate(request("open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    let mut one = rig.collect(500, |_| false);
    rig.port().start(request("open mail", 0));
    one.extend(rig.until_replan());
    assert_eq!(screen_recording_errors(&one), 1, "task one: {one:?}");

    // Task two: not speculated, a fresh prepare.
    rig.port().start(request("open notes", 0));
    let two = rig.until_replan();
    assert_eq!(
        screen_recording_errors(&two),
        1,
        "task two warns again, once: {two:?}"
    );
}

#[test]
fn a_second_speculated_task_warns_once_more() {
    let (_logdir, _lock, _log) = fresh_log();
    let (mut rig, _clock) = spec_rig_with_capture(
        &plain(&answer_with(SPEC_REPLY)),
        "{}",
        Some(denied_capture()),
    );
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    let mut one = rig.collect(500, |_| false);
    rig.port().start(request("open mail", 0));
    one.extend(rig.until_replan());
    assert_eq!(screen_recording_errors(&one), 1, "task one: {one:?}");

    // The next spare boots; speculate and adopt the second task.
    assert!(wait_for(|| rig.started().len() >= 2, 10_000));
    rig.port().speculate(request("open notes", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 2, 10_000));
    let mut two = rig.collect(500, |_| false);
    rig.port().start(request("open notes", 0));
    two.extend(rig.until_replan());
    assert_eq!(
        screen_recording_errors(&two),
        1,
        "task two warns once more: {two:?}"
    );
}

#[test]
fn a_speculation_still_thinking_when_the_start_comes_is_adopted_too() {
    // Every speculating port test holds the log lock: a port dropped with a pending speculation logs
    // `reason=stopped` into whichever log is installed, which would leak into another test's window.
    let (_logdir, _lock, _log) = fresh_log();
    let (mut rig, _clock) = spec_rig(&plain(&after("0.8", SPEC_REPLY)), "{}");
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    let pid = asked_pids(&rig)[0];
    rig.port().start(request("open mail", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(click_targets(&got), vec![Some(s.nodes[3].id)], "{got:?}");
    assert_eq!(processes_asked(&rig), 1);
    assert_eq!(stdin_lines_of(&rig, pid), 1);
    assert!(wait_for(|| day_calls(&rig) == 1, 5_000));
}

/// A speculation that does not match the start: the process is killed, two calls are counted, the code
/// is logged, and the turn is answered by another process.
fn discarded_with(
    speculated: PlannerRequest,
    started: PlannerRequest,
    code: &str,
    before_start: impl FnOnce(&Arc<FixedClock>),
) {
    let (_logdir, _lock, log_text) = fresh_log();
    let (mut rig, clock) = spec_rig(&plain(&answer_with(SPEC_REPLY)), "{}");
    wait_warm(&rig);
    rig.port().speculate(speculated);
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000), "{code}");
    let pid = asked_pids(&rig)[0];
    before_start(&clock);
    rig.port().start(started);
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(
        click_targets(&got),
        vec![Some(s.nodes[3].id)],
        "{code}: the turn still runs, once: {got:?}"
    );
    assert!(
        wait_for(|| !alive(pid), 5_000),
        "{code}: the speculative process is dead"
    );
    assert_eq!(processes_asked(&rig), 2, "{code}: another process answered");
    assert!(
        wait_for(|| day_calls(&rig) == 2, 5_000),
        "{code}: the wasted call is counted with the turn's: {}",
        day_calls(&rig)
    );
    assert!(
        wait_for(
            || discard_codes(&log_text()) == vec![code.to_string()],
            5_000
        ),
        "{code}: {:?} in {}",
        discard_codes(&log_text()),
        log_text()
    );
    assert!(!log_text().contains("SECRETWORDS"), "{}", log_text());
}

#[test]
fn other_words_discard_the_speculation() {
    discarded_with(
        request("SECRETWORDS open mail", 0),
        request("SECRETWORDS open notes", 0),
        "text",
        |_| {},
    );
}

#[test]
fn another_snapshot_discards_the_speculation() {
    discarded_with(
        request("SECRETWORDS open mail", 0),
        on_another_snapshot("SECRETWORDS open mail"),
        "snapshot",
        |_| {},
    );
}

#[test]
fn a_start_with_notes_for_the_planner_discards_the_speculation() {
    let mut with_notes = request("SECRETWORDS open mail", 0);
    with_notes.turn.last_turn =
        vec!["no installed app is named \"mail\"; use spotlight \"mail\"".into()];
    discarded_with(
        request("SECRETWORDS open mail", 0),
        with_notes,
        "notes",
        |_| {},
    );
}

#[test]
fn an_old_speculation_is_discarded() {
    discarded_with(
        request("SECRETWORDS open mail", 0),
        request("SECRETWORDS open mail", 0),
        "age",
        |clock| {
            // Older than 3 s by the port's clock and by the wall clock alike.
            clock.0.fetch_add(3_100, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(3_200));
        },
    );
}

#[test]
fn a_speculative_process_that_died_is_discarded_and_the_turn_still_runs() {
    let (_logdir, _lock, log_text) = fresh_log();
    let (mut rig, _clock) = spec_rig(&first_dies_then(SPEC_REPLY), "{}");
    wait_warm(&rig);
    rig.port().speculate(request("SECRETWORDS open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    let pid = asked_pids(&rig)[0];
    assert!(wait_for(|| !alive(pid), 5_000), "it exited");
    rig.port().start(request("SECRETWORDS open mail", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(click_targets(&got), vec![Some(s.nodes[3].id)], "{got:?}");
    assert_eq!(processes_asked(&rig), 2);
    assert!(
        wait_for(
            || discard_codes(&log_text()) == vec!["dead".to_string()],
            5_000
        ),
        "{:?} in {}",
        discard_codes(&log_text()),
        log_text()
    );
    assert!(!log_text().contains("SECRETWORDS"), "{}", log_text());
}

#[test]
fn a_newer_speculation_supersedes_the_pending_one() {
    let (_logdir, _lock, log_text) = fresh_log();
    let (mut rig, _clock) = spec_rig(&plain(&answer_with(SPEC_REPLY)), "{}");
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    assert!(
        wait_for(|| rig.started().len() >= 2, 10_000),
        "the next spare booted"
    );
    rig.port().speculate(request("open mail and reply", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 2, 10_000));
    let (first, second) = (asked_pids(&rig)[0], asked_pids(&rig)[1]);
    assert!(wait_for(|| !alive(first), 5_000), "the older one is killed");
    rig.port().start(request("open mail and reply", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(click_targets(&got), vec![Some(s.nodes[3].id)], "{got:?}");
    assert_eq!(processes_asked(&rig), 2, "the newer one was adopted");
    assert_eq!(stdin_lines_of(&rig, second), 1);
    assert!(alive(second));
    assert!(
        wait_for(|| day_calls(&rig) == 2, 5_000),
        "one wasted call and the turn's: {}",
        day_calls(&rig)
    );
    assert_eq!(discard_codes(&log_text()), vec!["superseded".to_string()]);
}

#[test]
fn after_four_discards_in_five_speculation_pauses_for_ten_minutes() {
    let (_logdir, _lock, _log) = fresh_log();
    let (mut rig, clock) = spec_rig(&plain(&answer_with(SPEC_REPLY)), "{}");
    wait_warm(&rig);
    // Four speculations, each for other words than the turn that follows: four discards.
    for i in 0..4usize {
        rig.port().speculate(request(&format!("open mail {i}"), 0));
        assert!(
            wait_for(|| asked_pids(&rig).len() == 2 * i + 1, 15_000),
            "speculation {i} is still made: {} asked",
            asked_pids(&rig).len()
        );
        rig.port().start(request("something else entirely", 0));
        let got = rig.until_replan();
        assert!(got.iter().any(is_replan), "turn {i}: {got:?}");
        assert!(wait_for(|| asked_pids(&rig).len() == 2 * i + 2, 15_000));
    }
    assert_eq!(asked_pids(&rig).len(), 8);

    // The fifth is not made: nothing is asked of any process.
    rig.port().speculate(request("open mail 4", 0));
    assert!(
        !wait_for(|| asked_pids(&rig).len() > 8, 1_500),
        "paused: {} asked",
        asked_pids(&rig).len()
    );
    // The turn that follows is an ordinary one.
    rig.port().start(request("open mail 4", 0));
    let got = rig.until_replan();
    assert!(got.iter().any(is_replan), "{got:?}");
    assert_eq!(asked_pids(&rig).len(), 9);

    // Ten minutes later (the port's clock) it speculates again.
    clock.0.fetch_add(10 * 60 * 1000 + 1, Ordering::SeqCst);
    rig.port().speculate(request("open mail 5", 0));
    assert!(
        wait_for(|| asked_pids(&rig).len() == 10, 15_000),
        "{} asked",
        asked_pids(&rig).len()
    );
}

#[test]
fn the_setting_can_turn_speculation_off() {
    let (_logdir, _lock, _log) = fresh_log();
    let (mut rig, _clock) = spec_rig(
        &plain(&answer_with(SPEC_REPLY)),
        r#"{"speculative_start": false}"#,
    );
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(nothing_asked(&rig), "{:?}", asked_pids(&rig));
    rig.port().start(request("open mail", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(click_targets(&got), vec![Some(s.nodes[3].id)], "{got:?}");
    assert_eq!(processes_asked(&rig), 1);
    assert_eq!(day_calls(&rig), 1);
}

#[test]
fn the_day_cap_needs_room_for_the_speculation_and_the_turn() {
    let (_logdir, _lock, _log) = fresh_log();
    // Cap 1: the turn takes the one call; a speculation would eat it.
    let (mut rig, _clock) = spec_rig(
        &plain(&answer_with(SPEC_REPLY)),
        r#"{"planner_daily_cap": 1}"#,
    );
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(nothing_asked(&rig), "{:?}", asked_pids(&rig));
    rig.port().start(request("open mail", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(
        click_targets(&got),
        vec![Some(s.nodes[3].id)],
        "the turn gets its call: {got:?}"
    );
    assert_eq!(day_calls(&rig), 1);
    // One rig at a time: each holds the process-test gate.
    drop(rig);

    // Cap 2: room for both.
    let (mut rig, _clock) = spec_rig(
        &plain(&answer_with(SPEC_REPLY)),
        r#"{"planner_daily_cap": 2}"#,
    );
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
}

#[test]
fn only_the_claude_planner_speculates() {
    let (_logdir, _lock, _log) = fresh_log();
    let (mut rig, _clock) = spec_rig(
        &plain(&answer_with(SPEC_REPLY)),
        r#"{"planner": "local:some-model", "local_url": "http://127.0.0.1:9/v1"}"#,
    );
    // No wait_warm: a local planner keeps no warm spare, so nothing boots that we could wait for.
    rig.port().speculate(request("open mail", 0));
    assert!(nothing_asked(&rig), "{:?}", asked_pids(&rig));
    // nothing_asked() already waited 1.5 s, so a late Claude spawn would have shown up by now.
    assert!(
        rig.started().is_empty(),
        "no Claude spare is booted for a local planner"
    );
}

#[test]
fn without_a_warm_spare_there_is_nothing_to_speculate_with() {
    let (_logdir, _lock, _log) = fresh_log();
    let mut rig = Rig::with(&plain(&answer_with(SPEC_REPLY)), Limits::default(), false);
    rig.port().speculate(request("open mail", 0));
    assert!(nothing_asked(&rig), "{:?}", asked_pids(&rig));
    assert!(rig.started().is_empty(), "no process was started for it");
}

#[test]
fn dropping_the_port_kills_a_pending_speculation() {
    let (_logdir, _lock, _log) = fresh_log();
    let (mut rig, _clock) = spec_rig(&plain(&after("30", SPEC_REPLY)), "{}");
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    let pid = asked_pids(&rig)[0];
    assert!(alive(pid));
    rig.port = None;
    assert!(
        wait_for(|| !alive(pid), 5_000),
        "the speculative process must not outlive the port"
    );
}

// ---- the day cap and drop, for speculations ---------------------------------------------------------
//
// A speculation that replaces a pending one needs room for THREE calls (`room_for(now, 2 +
// pending.is_some() as u32)`): the pending one is about to be written off (+1), then the new one and
// the user's own turn. At that cap the newer speculation is not sent; whatever happens to the pending
// one, the user's real command still gets its turn.
// A speculation still pending when the port is dropped is discarded like any other: counted as one
// extra call in the day file and logged `reason=stopped`, besides being killed.

#[test]
fn a_superseding_speculation_needs_room_for_the_pending_ones_write_off_too() {
    let (_logdir, _lock, log_text) = fresh_log();
    // Cap 2, no calls yet: the first speculation fits (2 <= 2); a second one with the first still
    // pending would need 3.
    let (mut rig, _clock) = spec_rig(
        &plain(&answer_with(SPEC_REPLY)),
        r#"{"planner_daily_cap": 2}"#,
    );
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    assert!(
        wait_for(|| rig.started().len() >= 2, 10_000),
        "the next spare booted"
    );
    rig.port().speculate(request("open mail and reply", 0));
    assert!(
        !wait_for(|| asked_pids(&rig).len() > 1, 1_500),
        "no room for a third call: {:?}",
        asked_pids(&rig)
    );
    // The user's real command still runs, and is not refused for the day's cap.
    rig.port().start(request("open mail and reply", 0));
    let got = rig.until_replan();
    let s = mail();
    assert_eq!(
        click_targets(&got),
        vec![Some(s.nodes[3].id)],
        "the turn got its call: {got:?}"
    );
    assert!(
        wait_for(|| day_calls(&rig) == 2, 5_000),
        "the written-off speculation and the turn: {}",
        day_calls(&rig)
    );
    assert_eq!(discard_codes(&log_text()).len(), 1, "{}", log_text());
    drop(rig);

    // Control: with one more call of room the newer speculation is sent (and supersedes).
    let (mut rig, _clock) = spec_rig(
        &plain(&answer_with(SPEC_REPLY)),
        r#"{"planner_daily_cap": 3}"#,
    );
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    assert!(wait_for(|| rig.started().len() >= 2, 10_000));
    rig.port().speculate(request("open mail and reply", 0));
    assert!(
        wait_for(|| asked_pids(&rig).len() == 2, 10_000),
        "{:?}",
        asked_pids(&rig)
    );
}

#[test]
fn a_speculation_pending_when_the_port_drops_is_counted_and_logged_as_stopped() {
    let (_logdir, _lock, log_text) = fresh_log();
    let (mut rig, _clock) = spec_rig(&plain(&after("30", SPEC_REPLY)), "{}");
    wait_warm(&rig);
    rig.port()
        .speculate(request("SECRETUTTERANCE open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    let pid = asked_pids(&rig)[0];
    assert_eq!(day_calls(&rig), 0, "nothing is counted while it is pending");
    // Dropping joins the worker, so the day file is final when it returns.
    rig.port = None;
    assert!(wait_for(|| !alive(pid), 5_000), "killed");
    assert_eq!(
        day_calls(&rig),
        1,
        "it was paid for: counted as one extra call"
    );
    assert_eq!(
        discard_codes(&log_text()),
        vec!["stopped".to_string()],
        "{}",
        log_text()
    );
    assert!(!log_text().contains("SECRETUTTERANCE"), "{}", log_text());
}

#[test]
fn a_speculation_adopted_before_the_drop_is_not_counted_as_stopped() {
    let (_logdir, _lock, log_text) = fresh_log();
    let (mut rig, _clock) = spec_rig(&plain(&answer_with(SPEC_REPLY)), "{}");
    wait_warm(&rig);
    rig.port().speculate(request("open mail", 0));
    assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
    rig.port().start(request("open mail", 0));
    let _ = rig.until_replan();
    assert!(wait_for(|| day_calls(&rig) == 1, 5_000));
    rig.port = None;
    assert!(
        discard_codes(&log_text()).is_empty(),
        "nothing was pending at the drop: {}",
        log_text()
    );
    assert_eq!(day_calls(&rig), 1);
}

// ---------------------------------------------------------------------------
// A planner asked to "open textedit and write a haiku" may answer `wait 300` (to let the app open) and
// nothing else: no action is dispatched, but that is not a turn that "had nothing to do" with the error
// bubble "I didn't know what to do with that". A wait is
// progress (the screen is looked at again: a plain replan, the runtime's turn cap bounds loops). A turn
// that only `say`s something is an answer, not a failure.
// ---------------------------------------------------------------------------

/// The text of the error bubble of a turn that did nothing (`NOTHING_TO_DO` in `port.rs`).
const NOTHING_TO_DO_TEXT: &str = "I didn't know what to do with that. Try saying it another way.";

#[test]
fn a_turn_of_only_a_wait_replans_and_is_not_nothing_to_do() {
    let mut rig = Rig::with(&replies("wait 300\n"), Limits::default(), false);
    rig.port().start(request("open textedit and write hi", 0));
    let got = rig.until_replan();
    assert!(actions(&got).is_empty(), "{got:?}");
    assert!(got.iter().any(is_plain_replan), "must replan: {got:?}");
    assert!(!got.iter().any(is_done), "{got:?}");
    assert!(
        !texts(&got).iter().any(|t| t == NOTHING_TO_DO_TEXT),
        "{:?}",
        texts(&got)
    );
    assert!(says(&got).is_empty(), "no bubble: {got:?}");
    assert!(
        ended(&got).is_empty(),
        "a replan is not an end of the task: {got:?}"
    );
}

#[test]
fn a_wait_in_ms_or_with_prose_around_it_is_progress_too() {
    for reply in ["wait 300ms\n", "Give it a moment.\nwait 300\n"] {
        let mut rig = Rig::with(&replies(reply), Limits::default(), false);
        rig.port().start(request("go", 0));
        let got = rig.until_replan();
        assert!(got.iter().any(is_plain_replan), "{reply:?}: {got:?}");
        assert!(says(&got).is_empty(), "{reply:?}: {got:?}");
    }
}

#[test]
fn the_next_turn_after_a_wait_is_a_normal_turn() {
    // A wait, then the planner acts: the second turn is judged on its own.
    let script = replies_in_order(&["wait 300\n", "click @2\n"]);
    let mut rig = Rig::with(&script, Limits::default(), false);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    assert!(got.iter().any(is_plain_replan), "{got:?}");
    rig.port().start(request_in("go", 1, EPOCH, Vec::new()));
    let got = rig.until_replan();
    assert_eq!(actions(&got).len(), 1, "{got:?}");
    assert!(says(&got).is_empty(), "{got:?}");
}

#[test]
fn a_turn_of_only_a_say_ends_as_answered_without_the_error_bubble() {
    let mut rig = Rig::with(&replies("say \"x\"\n"), Limits::default(), false);
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert!(actions(&got).is_empty(), "{got:?}");
    assert!(
        !got.iter().any(is_plain_replan),
        "a say is not a reason to look again: {got:?}"
    );
    assert!(
        !texts(&got).iter().any(|t| t == NOTHING_TO_DO_TEXT),
        "{:?}",
        texts(&got)
    );
    let s = says(&got);
    assert!(
        s.iter().all(|(_, kind)| *kind != SayKind::Error),
        "no error bubble: {s:?}"
    );
    assert!(
        s.contains(&("x".to_string(), SayKind::Say)),
        "the words were said: {s:?}"
    );
    let e = ended(&got);
    assert_eq!(e.len(), 1, "{got:?}");
    assert!(
        matches!(e[0].1, PlannerEnd::Answered(_)),
        "an answered task, not a failed one: {e:?}"
    );
}

#[test]
fn a_say_with_an_action_still_replans_and_nothing_at_all_is_still_nothing_to_do() {
    // A say next to a real action changes nothing about that turn.
    let mut rig = Rig::with(
        &replies("say \"opening\"\nclick @2\n"),
        Limits::default(),
        false,
    );
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    assert_eq!(actions(&got).len(), 1, "{got:?}");
    assert!(got.iter().any(is_plain_replan), "{got:?}");

    // A turn that is only a sentence the parser ignores (no wait, no say, no command) replans as
    // "prose ignored" and is not a failure of its own.
    let mut rig = Rig::with(&replies("Sure, I can do that.\n"), Limits::default(), false);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    assert!(got.iter().any(is_plain_replan), "{got:?}");
}

#[test]
fn the_timing_line_names_the_verb_of_the_first_line_and_nothing_else_of_it() {
    let (_logdir, _lock, log_text) = fresh_log();
    // Turn indexes that no other test uses with these words keep the lines apart.
    for (idx, reply, verb) in [
        (5u32, "click @2\n", "click"),
        (6, "wait 300\n", "wait"),
        (7, "type \"SECRETTYPED\"\n", "type"),
    ] {
        let mut rig = Rig::with(&replies(reply), Limits::default(), false);
        rig.port().start(request("go", idx));
        let _ = rig.until_replan();
        let prefix = format!("[atlas-timing] planner turn={idx} ");
        let log = log_text();
        let line = log
            .lines()
            .find(|l| l.contains(&prefix) && l.contains("first_verb="))
            .unwrap_or_else(|| panic!("no timing line with first_verb for turn {idx}:\n{log}"));
        assert!(
            line.contains(&format!(" first_verb={verb}")),
            "{reply:?}: {line}"
        );
    }
    assert!(
        !log_text().contains("SECRETTYPED"),
        "the verb word only, never what is typed: {}",
        log_text()
    );
}

// ---------------------------------------------------------------------------
// A missing Screen Recording grant said once per RUN as a plain Say would be replaced by a later bubble,
// and the user would never learn why the planner is half blind. So it is an Error (it persists), said
// once per TASK (every new task says it again until the grant is there), and the log says so.
// ---------------------------------------------------------------------------

fn screen_recording_says(cmds: &[Command]) -> Vec<SayKind> {
    says(cmds)
        .into_iter()
        .filter(|(t, _)| t.contains("Screen Recording"))
        .map(|(_, k)| k)
        .collect()
}

#[test]
fn the_missing_screen_recording_grant_is_an_error_said_once_per_task() {
    let (_logdir, _lock, log_text) = fresh_log();
    let denied: Arc<dyn Capturer> = Arc::new(FakeCapture(Err(CaptureError::NoPermission)));
    let mut rig = Rig::with_capture(&replies("click @2\n"), denied);

    // Task 1: turn 0 says it; turn 1 of the same task does not say it again.
    rig.port()
        .start(framed_request_of_task("click reply", 0, 818_101));
    let mut got = rig.until_replan();
    assert_eq!(
        screen_recording_says(&got),
        vec![SayKind::Error],
        "persists, not a passing Say: {got:?}"
    );
    rig.port()
        .start(framed_request_of_task("click reply", 1, 818_101));
    got = rig.until_replan();
    assert!(
        screen_recording_says(&got).is_empty(),
        "once per task: {got:?}"
    );

    // Task 2 (a new epoch, turn 0): it is said again.
    rig.port()
        .start(framed_request_of_task("click reply", 0, 818_102));
    let got = rig.until_replan();
    assert_eq!(
        screen_recording_says(&got),
        vec![SayKind::Error],
        "a new task warns again: {got:?}"
    );
    // The turn still runs on the element table.
    assert_eq!(actions(&got).len(), 1, "{got:?}");

    assert!(
        log_text().contains("[atlas-planner] turn 0 no screenshot: Screen Recording not granted"),
        "{}",
        log_text()
    );
}

#[test]
fn a_granted_screen_recording_says_nothing() {
    let mut rig = Rig::with_capture(&replies("click @2\n"), FakeCapture::ok());
    rig.port()
        .start(framed_request_of_task("click reply", 0, 818_103));
    let got = rig.until_replan();
    assert!(screen_recording_says(&got).is_empty(), "{got:?}");
}

#[test]
fn another_capture_failure_is_not_the_grant_message() {
    // Only a missing grant asks the user to open System Settings.
    let broken: Arc<dyn Capturer> =
        Arc::new(FakeCapture(Err(CaptureError::Failed("no display".into()))));
    let mut rig = Rig::with_capture(&replies("click @2\n"), broken);
    rig.port()
        .start(framed_request_of_task("click reply", 0, 818_104));
    let got = rig.until_replan();
    assert!(screen_recording_says(&got).is_empty(), "{got:?}");
}

// ---------------------------------------------------------------------------
// A planner that is reachable but slow ("first token" or whole-turn timeout) must not say "I couldn't
// reach my brain. Check your connection": that sends the user looking at the network. It says `TIMEOUT`
// instead; EOF, a failed result and a spawn failure keep BRAIN
// (`every_way_the_planner_cannot_run_is_the_one_brain_sentence`).
// ---------------------------------------------------------------------------

/// A port whose fake `claude` runs `body`, with the given timeouts; the turn's commands arrive on `rx`.
fn slow_port(
    body: &str,
    first: Duration,
    turn: Duration,
) -> (Rig, PlannerDriver, Receiver<Command>) {
    let rig = Rig::with(body, Limits::default(), false);
    let (tx, rx) = channel();
    let mut process = ProcessConfig::new("S".to_string());
    process.program = rig.dir.path().join("claude");
    process.run_base = rig.dir.path().join("runs");
    process.first_delta_timeout = first;
    process.turn_timeout = turn;
    let port = PlannerDriver::new(PlannerDeps {
        commands: tx,
        process,
        clock: Arc::new(FixedClock(AtomicU64::new(1_000_000))),
        data_dir: None,
        limits: Limits::default(),
        warm_spare: false,
        keys: Arc::new(FakeKeys::default()),
        engine: Engine::FAKE,
        capturer: None,
        choice: PlannerChoice::sonnet(),
    });
    (rig, port, rx)
}

fn until_done_on(rx: &Receiver<Command>) -> Vec<Command> {
    let mut got = Vec::new();
    while let Ok(c) = rx.recv_timeout(Duration::from_secs(20)) {
        let done = is_done(&c);
        got.push(c);
        if done {
            break;
        }
    }
    got
}

#[test]
fn no_first_text_in_time_says_it_took_too_long_not_the_brain_sentence() {
    let (_logdir, _lock, log_text) = fresh_log();
    let (_rig, mut port, rx) = slow_port(
        "read -r line; sleep 30",
        Duration::from_millis(300),
        Duration::from_secs(60),
    );
    port.start(request("go", 41));
    let got = until_done_on(&rx);
    assert_eq!(
        says(&got),
        vec![(TIMEOUT.to_string(), SayKind::Error)],
        "{got:?}"
    );
    assert_eq!(
        ended(&got),
        vec![(EPOCH, PlannerEnd::Failed(TIMEOUT.to_string()))],
        "{got:?}"
    );
    assert!(not_understood_events(&got).is_empty(), "{got:?}");
    assert!(
        log_text().contains("[atlas-planner] turn 41 timed out"),
        "the log says which it was: {}",
        log_text()
    );
    drop(port);
}

#[test]
fn a_turn_that_starts_and_then_stalls_says_it_took_too_long_too() {
    let body = format!("read -r line\n{}sleep 30", say(&delta("Sure")));
    let (_rig, mut port, rx) =
        slow_port(&body, Duration::from_secs(20), Duration::from_millis(500));
    port.start(request("go", 0));
    let got = until_done_on(&rx);
    assert_eq!(
        says(&got),
        vec![(TIMEOUT.to_string(), SayKind::Error)],
        "{got:?}"
    );
    drop(port);
}

#[test]
fn a_dead_planner_and_a_failed_result_still_say_the_brain_sentence_not_the_timeout() {
    let died = "read -r line; echo 'not logged in' >&2; exit 1".to_string();
    let (_rig, mut port, rx) = slow_port(&died, Duration::from_secs(20), Duration::from_secs(60));
    port.start(request("go", 0));
    let got = until_done_on(&rx);
    assert_eq!(
        says(&got),
        vec![(BRAIN.to_string(), SayKind::Error)],
        "{got:?}"
    );
    drop(port);
}

// ---------------------------------------------------------------------------
// A long task gets slower turn by turn (ttft 1.3 s -> 6.3 s, cache_read +~3k per turn) when every replan
// is asked of the same process, whose conversation keeps every earlier screenshot. So:
//   - another provider keeps a warm spare too (a local planner keeps none);
//   - with no spare alive, a process answers at most 3 turns; then it is reaped and a cold one starts.
// ---------------------------------------------------------------------------

fn started_pids(rig: &Rig) -> Vec<i32> {
    rig.started()
        .iter()
        .filter_map(|n| n.strip_prefix("started.")?.parse().ok())
        .collect()
}

/// One turn of `task`, run to its replan (or end).
fn turn_of(rig: &mut Rig, task: u64, index: u32) -> Vec<Command> {
    rig.port()
        .start(request_in("go", index, Epoch(task), Vec::new()));
    rig.until_replan()
}

/// The `process <word>` of each turn line of `task`, in turn order, once there are `n` of them.
fn processes_of(log_text: &impl Fn() -> String, task: u64, n: usize) -> Vec<String> {
    assert!(
        wait_for(|| turn_lines(&log_text(), task).len() == n, 10_000),
        "{n} turn lines: {}",
        log_text()
    );
    turn_lines(&log_text(), task)
        .iter()
        .map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            t[6].to_string()
        })
        .collect()
}

/// A local chat server that answers `n` requests with `reply`, one connection each.
fn local_server(n: usize, reply: &'static str) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for _ in 0..n {
            let Ok((mut s, _)) = listener.accept() else {
                return;
            };
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let read = s.read(&mut buf).unwrap_or(0);
                got.extend_from_slice(&buf[..read]);
                let text = String::from_utf8_lossy(&got).to_string();
                let complete = text.find("\r\n\r\n").is_some_and(|i| {
                    let len = text[..i]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    got.len() >= i + 4 + len
                });
                if complete || read == 0 {
                    break;
                }
            }
            let chunk = serde_json::json!({"choices": [{"delta": {"content": reply}}]});
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {chunk}\n\ndata: [DONE]\n\n"
            );
        }
    });
    url
}

#[test]
fn atlas_turns_a_local_planner_still_keeps_no_spare() {
    let (_logdir, _lock, log_text) = fresh_log();
    let task = 616_004;
    let url = local_server(2, "click @1\n");
    let base = Rig::with(&replies("click @1\n"), Limits::default(), false);
    let (tx, rx) = channel();
    let mut process = ProcessConfig::new("SYSTEM".to_string());
    process.program = base.dir.path().join("claude");
    process.run_base = base.dir.path().join("runs");
    let port = PlannerDriver::new(PlannerDeps {
        commands: tx,
        process,
        clock: Arc::new(FixedClock(AtomicU64::new(1_000_000))),
        data_dir: None,
        limits: Limits::default(),
        warm_spare: true,
        keys: Arc::new(FakeKeys::default()),
        engine: Engine::FAKE,
        capturer: None,
        choice: PlannerChoice::parse("local:some-model", Some(&url)).unwrap(),
    });
    let Rig { dir, _gate, .. } = base;
    let mut rig = Rig {
        dir,
        port: Some(port),
        rx,
        _gate,
    };
    for index in 0..2 {
        let got = turn_of(&mut rig, task, index);
        assert!(got.iter().any(is_replan), "turn {index}: {got:?}");
    }
    assert_eq!(
        processes_of(&log_text, task, 2),
        ["cold", "reused"],
        "{}",
        log_text()
    );
    assert!(
        rig.started().is_empty(),
        "no claude process for a local planner"
    );
}

#[test]
fn atlas_turns_without_a_spare_a_process_answers_3_turns_then_a_cold_one_starts() {
    let (_logdir, _lock, log_text) = fresh_log();
    let task = 616_010;
    let mut rig = Rig::with(&replies("click @1\n"), Limits::default(), false);
    for index in 0..7 {
        // Each click changes the screen: the same click without any effect ends the task
        // (`the_same_command_on_the_same_screen_is_pointed_out_and_then_ends_the_task`).
        let mut req = request_in("go", index, Epoch(task), Vec::new());
        req.snapshot.nodes[2].title = format!("Reply {index}");
        rig.port().start(req);
        let got = rig.until_replan();
        assert!(got.iter().any(is_replan), "turn {index}: {got:?}");
    }
    let p = pids_of(&rig);
    assert_eq!(p.len(), 7, "{p:?}");
    let (a, b, c) = (p[0], p[3], p[6]);
    assert_eq!(p, [a, a, a, b, b, b, c], "three turns per process");
    assert!(a != b && b != c && a != c, "{p:?}");
    for old in [a, b] {
        assert!(wait_for(|| !alive(old), 5000), "{old} was not reaped");
    }
    assert_eq!(
        processes_of(&log_text, task, 7),
        ["cold", "reused", "reused", "cold", "reused", "reused", "cold"],
        "{}",
        log_text()
    );
    assert!(
        log_text().contains("[atlas-planner] turn 3 takes: cold (task process served 3 turns)"),
        "why the cold start is in the log: {}",
        log_text()
    );
}

#[test]
fn atlas_turns_a_new_task_counts_its_process_turns_from_zero() {
    let mut rig = Rig::with(&replies("click @1\n"), Limits::default(), false);
    for (task, turns) in [(616_020, 2), (616_021, 4)] {
        for index in 0..turns {
            let got = turn_of(&mut rig, task, index);
            assert!(
                got.iter().any(is_replan),
                "task {task} turn {index}: {got:?}"
            );
        }
    }
    let p = pids_of(&rig);
    assert_eq!(p.len(), 6, "{p:?}");
    let (a, b, c) = (p[0], p[2], p[5]);
    assert_eq!(
        p,
        [a, a, b, b, b, c],
        "the second task's process gets 3 turns of its own"
    );
    assert!(a != b && b != c && a != c, "{p:?}");
}

#[test]
fn atlas_turns_a_process_taken_from_the_spare_is_capped_too_when_spares_keep_dying() {
    let task = 616_030;
    let mut rig = Rig::new(&replies("click @1\n"));
    assert!(wait_for(|| rig.started().len() == 1, 20_000));
    let got = turn_of(&mut rig, task, 0);
    assert!(got.iter().any(is_replan), "{got:?}");
    let first = pids_of(&rig)[0];

    let mut known = vec![first];
    for index in 1..4 {
        let spare = |known: &[i32]| {
            started_pids(&rig)
                .into_iter()
                .find(|p| !known.contains(p) && alive(*p))
        };
        assert!(
            wait_for(|| spare(&known).is_some(), 20_000),
            "before turn {index}: no new spare: {:?}",
            rig.started()
        );
        let pid = spare(&known).unwrap();
        // SAFETY: SIGKILL of a planner fake this test started.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        known.push(pid);
        std::thread::sleep(Duration::from_millis(300));
        let got = turn_of(&mut rig, task, index);
        assert!(got.iter().any(is_replan), "turn {index}: {got:?}");
    }
    let p = pids_of(&rig);
    assert_eq!(p.len(), 4, "{p:?}");
    assert_eq!(
        &p[..3],
        [first, first, first],
        "no live spare: reused twice"
    );
    assert_ne!(
        p[3], first,
        "a process that answered 3 turns is not asked a 4th"
    );
    assert!(wait_for(|| !alive(first), 5000), "it is reaped");
}

#[test]
fn atlas_turns_a_cold_start_that_fails_at_the_cap_ends_the_task_and_reaps_the_old_process() {
    let task = 616_040;
    let mut rig = Rig::with(&replies("click @1\n"), Limits::default(), false);
    for index in 0..3 {
        let got = turn_of(&mut rig, task, index);
        assert!(got.iter().any(is_replan), "turn {index}: {got:?}");
    }
    let old = pids_of(&rig)[0];
    std::fs::remove_file(rig.dir.path().join("claude")).unwrap();
    let got = turn_of(&mut rig, task, 3);
    assert_eq!(
        says(&got),
        vec![(BRAIN.to_string(), SayKind::Error)],
        "the grown process is not used as a fallback: {got:?}"
    );
    assert_eq!(pids_of(&rig), [old, old, old], "no 4th message to it");
    assert!(wait_for(|| !alive(old), 5000), "it is reaped");
}

// ---------------------------------------------------------------------------
// What a warm spare of another provider must not bring with it.
//   - the hedge stays `claude` only;
//   - a spare booted with credentials that have since changed is retired, and that is logged;
//   - the settings are read when the worker starts, so the first spare is already the right one.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Long tasks: what would make a multi-step task stop or go wrong half way.
//   - the rest of a batch runs although an earlier command of it was rejected;
//   - one slow, dead or failed call ends the whole task;
//   - an `answer` is taken although a command before it was rejected, or before its result was seen;
//   - a `say` (or nothing) in the middle of a task ends it;
//   - `wait` runs while the commands before it are still being carried out;
//   - nothing the planner learned on one screen survives to a turn ten screens later.
// ---------------------------------------------------------------------------

/// The user message of the n-th call the rig's fake got.
fn message(rig: &Rig, n: usize) -> String {
    let stdin = rig.file("stdin");
    let line = stdin
        .lines()
        .nth(n)
        .unwrap_or_else(|| panic!("no call {n}: {stdin}"));
    let v: serde_json::Value = serde_json::from_str(line).unwrap();
    v["message"]["content"].as_str().unwrap().to_string()
}

#[test]
fn the_commands_after_a_rejected_one_do_not_run() {
    for reply in [
        "click @2\nclick @99\ntype \"hello\"\nkey return\n",
        "click @2\ntap @1\ntype \"hello\"\nkey return\n",
    ] {
        let mut rig = Rig::with(&replies(reply), Limits::default(), false);
        rig.port().start(request("go", 0));
        let got = rig.until_replan();
        assert_eq!(actions(&got).len(), 1, "{reply:?}: {got:?}");
        rig.port().start(request("go", 1));
        rig.collect(30_000, |g| g.iter().any(is_replan));
        let next = message(&rig, 1);
        assert!(next.contains("line 3 skipped"), "{reply:?}: {next}");
    }
}

#[test]
fn prose_and_a_failed_mark_do_not_stop_the_batch() {
    let mut rig = Rig::with(
        &replies("Now I will click.\ncircle @99\nclick @2\nclick @3\n"),
        Limits::default(),
        false,
    );
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    assert_eq!(actions(&got).len(), 2, "{got:?}");
}

/// A fake whose first process does `first` with its message; every later process answers `reply`.
fn fails_once(first: &str, reply: &str) -> String {
    format!(
        "while IFS= read -r line; do\n  printf '%s\\n' \"$line\" >> \"$OUT/stdin\"\n  if mkdir \"$OUT/first\" 2>/dev/null; then\n{first}\n  else\n{}  fi\ndone\n",
        answer_with(reply)
    )
}

#[test]
fn a_turn_that_failed_before_it_did_anything_is_asked_once_more() {
    for (name, first) in [
        ("exited", "    exit 1".to_string()),
        (
            "overloaded",
            say(&result(false, "API Error: 529 overloaded")),
        ),
        (
            "rate limited",
            say(&result(false, "API Error: 429 rate limit exceeded")),
        ),
    ] {
        let mut rig = Rig::with(&fails_once(&first, "click @2\n"), Limits::default(), false);
        let mut req = request("go", 3);
        req.turn.last_turn = vec!["Press \"Reply\" -> delivered_verified".to_string()];
        rig.port().start(req);
        let got = rig.until_replan();
        assert_eq!(actions(&got).len(), 1, "{name}: {got:?}");
        assert!(got.iter().any(is_replan), "{name}: {got:?}");
        assert!(says(&got).is_empty(), "{name}: {got:?}");
        assert!(
            message(&rig, 1).contains("delivered_verified"),
            "{name}: the second call must know what the first one did"
        );
    }
}

#[test]
fn a_silent_planner_is_asked_once_more() {
    let (_rig, mut port, rx) = slow_port(
        &fails_once("    sleep 30", "click @2\ndone\n"),
        Duration::from_millis(1500),
        Duration::from_secs(60),
    );
    port.start(request("go", 0));
    let got = until_done_on(&rx);
    assert!(got.iter().any(is_said_done), "{got:?}");
    assert!(says(&got).is_empty(), "{got:?}");
    drop(port);
}

#[test]
fn a_turn_that_already_acted_is_not_asked_again() {
    // The click went out: asking again could click twice.
    let first = format!("{}    exit 1", say(&delta("click @2\n")));
    let mut rig = Rig::with(&fails_once(&first, "click @2\n"), Limits::default(), false);
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert_eq!(actions(&got).len(), 1, "{got:?}");
    assert_eq!(rig.file("stdin").lines().count(), 1);
    assert_eq!(says(&got), vec![(BRAIN.to_string(), SayKind::Error)]);
}

#[test]
fn a_usage_limit_is_not_asked_again() {
    let mut rig = Rig::with(
        &fails_once(
            &say(&result(false, "Claude AI usage limit reached|1765800000")),
            "click @2\n",
        ),
        Limits::default(),
        false,
    );
    rig.port().start(request("go", 0));
    let got = rig.until_done();
    assert!(actions(&got).is_empty(), "{got:?}");
    assert_eq!(rig.file("stdin").lines().count(), 1);
}

#[test]
fn an_answer_after_a_rejected_command_or_before_the_result_is_seen_is_not_taken() {
    for reply in [
        "click @99\nanswer \"It is 4\"\n",
        "click @2\nanswer \"It is 4\"\n",
    ] {
        let mut rig = Rig::with(&replies(reply), Limits::default(), false);
        rig.port().start(request("go", 0));
        let got = rig.until_replan();
        assert!(!got.iter().any(is_done), "{reply:?}: {got:?}");
        assert!(says(&got).is_empty(), "{reply:?}: {got:?}");
        assert!(
            !got.iter()
                .any(|c| matches!(c, Command::Emit(UiEvent::Answer { .. }))),
            "{reply:?}: {got:?}"
        );
        rig.port().start(request("go", 1));
        rig.collect(30_000, |g| g.iter().any(is_replan));
        assert!(message(&rig, 1).contains("answer not taken"), "{reply:?}");
    }
}

#[test]
fn a_say_in_the_middle_of_a_task_does_not_end_it_but_two_in_a_row_do() {
    let mut rig = Rig::with(
        &replies("say \"now the second half\"\n"),
        Limits::default(),
        false,
    );
    rig.port().start(request("go", 4));
    let got = rig.until_replan();
    assert!(got.iter().any(is_plain_replan), "{got:?}");
    assert!(ended(&got).is_empty(), "{got:?}");
    rig.port().start(request("go", 5));
    let got = rig.until_done();
    assert!(
        message(&rig, 1).contains("no command"),
        "{}",
        message(&rig, 1)
    );
    assert!(
        matches!(ended(&got).as_slice(), [(_, PlannerEnd::Answered(_))]),
        "{got:?}"
    );
}

#[test]
fn a_wait_starts_when_the_commands_before_it_are_done() {
    let mut rig = Rig::with(
        &replies("click @1\nwait 300ms\nclick @2\n"),
        Limits::default(),
        false,
    );
    rig.port().start(request("go", 0));
    let first = rig.collect(30_000, |g| actions(g).len() == 1);
    assert_eq!(actions(&first).len(), 1);
    // The executor is still at the first click: longer than the whole wait.
    let early = rig.collect(900, |g| !actions(g).is_empty());
    assert!(actions(&early).is_empty(), "{early:?}");
    let handled = Instant::now();
    rig.port().action_handled();
    let second = rig.collect(30_000, |g| actions(g).len() == 1);
    assert_eq!(actions(&second).len(), 1, "{second:?}");
    assert!(
        handled.elapsed() >= Duration::from_millis(280),
        "the wait counts from there: {:?}",
        handled.elapsed()
    );
}

#[test]
fn a_remembered_fact_is_shown_in_every_later_turn_and_forgotten_with_the_task() {
    let script = replies_in_order(&[
        "remember \"order number is 48213\"\n",
        "click @2\n",
        "click @3\n",
        "click @3\n",
    ]);
    let mut rig = Rig::with(&script, Limits::default(), false);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    assert!(got.iter().any(is_plain_replan), "{got:?}");
    assert!(actions(&got).is_empty() && says(&got).is_empty(), "{got:?}");
    for i in 1..3u32 {
        rig.port().start(request("go", i));
        rig.collect(30_000, |g| g.iter().any(is_replan));
        let m = message(&rig, i as usize);
        assert!(m.contains("order number is 48213"), "turn {i}: {m}");
    }
    rig.port().start(request("something else", 0));
    rig.collect(30_000, |g| g.iter().any(is_replan));
    assert!(!message(&rig, 3).contains("48213"), "{}", message(&rig, 3));
}

/// Else the planner goes back and reads it again.
#[test]
fn a_letter_that_is_remembered_is_there_to_its_last_word() {
    let letter = format!(
        "Letter: berth 14; {}mail harbour@example.com",
        "two nights; ".repeat(60)
    );
    let script = replies_in_order(&[
        &format!("remember \"Letter: a ship\"\nremember \"{letter}\"\n"),
        "click @2\n",
    ]);
    let mut rig = Rig::with(&script, Limits::default(), false);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    // It is no fault of the turn.
    assert!(got.iter().any(is_plain_replan), "{got:?}");
    rig.port().start(request("go", 1));
    rig.collect(30_000, |g| g.iter().any(is_replan));
    let m = message(&rig, 1);
    assert!(m.contains(&letter), "{m}");
    assert!(
        m.contains("remember: \"Letter: a ship\" was replaced"),
        "{m}"
    );
}

#[test]
fn a_continued_task_keeps_what_it_remembered() {
    let script = replies_in_order(&["remember \"order number is 48213\"\n", "click @2\n"]);
    let mut rig = Rig::with(&script, Limits::default(), false);
    rig.port().start(request("go", 0));
    rig.until_replan();
    let mut again = request("go", 0);
    again.turn.continued = true;
    rig.port().start(again);
    rig.collect(30_000, |g| g.iter().any(is_replan));
    assert!(message(&rig, 1).contains("48213"), "{}", message(&rig, 1));
}

#[test]
fn a_planner_that_thinks_is_given_longer_and_is_not_hedged() {
    // Effort above low thinks before its first word: a hedge would only pay for a second thinker.
    let mut rig = hedged_rig(
        &roles(&after("1.0", "click @2\n"), &answer_with("click @3\n")),
        r#"{"hedge_after_ms": 300, "planner_effort": "high"}"#,
        true,
    );
    wait_warm(&rig);
    rig.port().start(request("go", 0));
    let got = rig.until_replan();
    assert_eq!(
        click_targets(&got),
        vec![Some(mail().nodes[2].id)],
        "{got:?}"
    );
    assert_eq!(processes_asked(&rig), 1);
}

// ---- acting like a person at the Mac

#[test]
fn held_keys_triple_clicks_element_drags_and_point_scrolls_become_actions() {
    use crate::atlas::action::{Mods, MouseButton};
    use crate::atlas::plan::line::Target;
    let shot = FakeCapture::ok().0.clone().unwrap();
    let mut s = mail();
    s.nodes[2].frame = Some(rect(300.0, 400.0, 80.0, 20.0));
    s.nodes[3].frame = Some(rect(500.0, 600.0, 40.0, 40.0));
    let refs = refs_of(&s);
    let act = |c: Cmd| to_action(&c, &s, &refs, Some(&shot)).map(|(a, _)| (a.action, a.target));
    let mods = Mods {
        cmd: true,
        ..Mods::default()
    };
    assert_eq!(
        act(Cmd::ClickWith {
            target: Target::Ref(Ref(2)),
            button: MouseButton::Left,
            count: 1,
            mods
        }),
        Ok((
            Action::ClickAt {
                x: 340.0,
                y: 410.0,
                button: MouseButton::Left,
                count: 1,
                mods
            },
            // With None only what lies at the point would be judged.
            Some(s.nodes[2].id)
        ))
    );
    assert_eq!(
        act(Cmd::DragTo {
            from: Target::Ref(Ref(2)),
            to: Target::Ref(Ref(3))
        }),
        Ok((
            Action::DragAt {
                from: (340.0, 410.0),
                to: (520.0, 620.0)
            },
            Some(s.nodes[2].id)
        ))
    );
    // (400, 300) px is (300, 350) on this screenshot.
    assert_eq!(
        act(Cmd::ScrollPx {
            x: 400.0,
            y: 300.0,
            dir: Dir::Right,
            pages: 2
        }),
        Ok((
            Action::ScrollBy {
                at: Some((300.0, 350.0)),
                dx: 2,
                dy: 0
            },
            None
        ))
    );
    // An element without a place on screen cannot be dragged.
    let why = act(Cmd::DragTo {
        from: Target::Ref(Ref(1)),
        to: Target::Ref(Ref(3)),
    });
    assert!(why.unwrap_err().contains("no position"));
}

#[test]
fn a_repeated_key_is_that_many_presses_and_a_key_that_asks_is_never_repeated() {
    let mut rig = Rig::new(&replies("key down x3\n"));
    rig.port().start(request("go down", 0));
    let got = rig.until_replan();
    let acts = actions(&got);
    assert_eq!(acts.len(), 3, "{got:?}");
    assert!(acts
        .iter()
        .all(|a| matches!(&a.0.action, Action::Key(k) if k.key == "down")));

    let trash = KeyCombo {
        key: "delete".into(),
        cmd: true,
        ..Default::default()
    };
    assert!(mapped(Cmd::KeyTimes(trash.clone(), 2)).is_err());
    assert!(mapped(Cmd::Key(trash)).is_ok());
}

#[test]
fn a_continued_task_never_sees_what_another_task_remembered() {
    let script = replies_in_order(&[
        "remember \"order number is 48213\"\n",
        "remember \"the cat is Biscuit\"\n",
        "click @2\n",
    ]);
    let mut rig = Rig::with(&script, Limits::default(), false);
    rig.port().start(request("book the ferry", 0));
    rig.until_replan();
    rig.port().start(request("feed the cat", 0));
    rig.collect(30_000, |g| g.iter().any(is_replan));
    let mut again = request("book the ferry", 0);
    again.turn.continued = true;
    rig.port().start(again);
    rig.collect(30_000, |g| g.iter().any(is_replan));
    let m = message(&rig, 2);
    assert!(m.contains("48213") && !m.contains("Biscuit"), "{m}");
}

#[test]
fn a_continued_task_whose_first_turn_only_talks_is_asked_for_a_command() {
    let mut rig = Rig::with(
        &replies_in_order(&["say \"on it\"\n", "click @2\n"]),
        Limits::default(),
        false,
    );
    let mut req = request("go", 0);
    req.turn.continued = true;
    rig.port().start(req);
    let got = rig.until_replan();
    assert!(got.iter().any(is_plain_replan), "{got:?}");
}

#[test]
fn a_task_is_not_taken_for_another_whose_words_begin_alike() {
    let script = replies_in_order(&["remember \"the code is 77\"\n", "click @2\n"]);
    let mut rig = Rig::with(&script, Limits::default(), false);
    rig.port().start(request("open mail", 0));
    rig.until_replan();
    let mut other = request("open mail and reply to Bob", 0);
    other.turn.continued = true;
    rig.port().start(other);
    rig.collect(30_000, |g| g.iter().any(is_replan));
    assert!(
        !message(&rig, 1).contains("the code is 77"),
        "{}",
        message(&rig, 1)
    );
}

// ---- tasks done step by step without the planner (`steps`) ------------------------------------------

/// The speculative start goes on while the model works; a step makes it needless, a refusal leaves it to the turn.
#[test]
fn a_first_step_drops_the_speculative_start_and_a_refusal_adopts_it() {
    use super::steps_tests::{install_steps, picks};
    for (answer, dropped) in [
        (picks(2), true),
        (r#""pick": "planner", "p": 1.0"#.into(), false),
    ] {
        let (_logdir, _lock, log_text) = fresh_log();
        let on = r#"{"fast_steps": true}"#;
        let mut rig = seeded_rig(&plain(&answer_with(SPEC_REPLY)), on, true, |dir| {
            install_steps(dir, &[answer], r#"{"ready": true, "steps": 0.95}"#)
        });
        wait_warm(&rig);
        assert!(wait_for(|| rig.dir.path().join("up").exists(), 20_000));
        std::thread::sleep(Duration::from_millis(100));
        let msg = "get SECRETNAME and Edit";
        rig.port().speculate(request(msg, 0));
        assert!(wait_for(|| asked_pids(&rig).len() == 1, 10_000));
        rig.port().start(request(msg, 0));
        let got = rig.until_replan();
        let target = mail().nodes[if dropped { 1 } else { 3 }].id;
        assert_eq!(click_targets(&got), [Some(target)], "{got:?}");
        let log = log_text();
        let codes: &[&str] = if dropped { &["hand"] } else { &[] };
        assert_eq!(discard_codes(&log), codes, "{log}");
        assert_eq!(asked_pids(&rig).len(), 1, "one call in all");
        let line = log.lines().find(|l| l.contains("[atlas-step] task 7 "));
        let line = split_log_stamp(line.expect("the decision is logged")).1;
        let (head, end) = if dropped {
            ("step 1 pick C p 0.990 ms ", " -> did")
        } else {
            ("step 1 pick 0 p 1.000 ms ", " -> planner (not for me)")
        };
        assert!(
            line.starts_with(&format!("[atlas-step] task 7 {head}")) && line.ends_with(end),
            "{line}"
        );
        assert!(
            !log.contains("SECRETNAME") && !log.contains("Get Mail"),
            "{log}"
        );
    }
}

// ---- a local planner took a screenshot only to look, lost its lines to a word behind them, and wrote
// the same menu command for 32 turns

fn shots(got: &[Command]) -> usize {
    actions(got)
        .iter()
        .filter(|a| matches!(a.0.action, Action::Screenshot { .. }))
        .count()
}

#[test]
fn a_screenshot_nobody_asked_for_is_refused_and_the_rest_of_the_batch_runs() {
    let reply = "click @2\nscreenshot\nclick @3\nscreenshot window\n";
    let mut rig = Rig::with(&replies(reply), Limits::default(), false);
    rig.port().start(request("show me the list of moves", 0));
    let got = rig.until_replan();
    assert_eq!(shots(&got), 0, "{got:?}");
    assert_eq!(actions(&got).len(), 2, "{got:?}");
    rig.port().start(request("show me the list of moves", 1));
    rig.until_replan();
    let next = message(&rig, 1);
    assert!(
        next.contains("line 2 not run: the user asked for no screenshot"),
        "{next}"
    );
    assert!(next.contains("new picture every turn"), "{next}");
}

#[test]
fn a_done_stands_beside_a_refused_screenshot_only_when_something_was_done() {
    for (reply, taken) in [
        ("click @2\nscreenshot\ndone\n", true),
        ("screenshot\ndone \"Saved a picture\"\n", false),
    ] {
        let mut rig = Rig::with(&replies(reply), Limits::default(), false);
        rig.port().start(request("click reply", 0));
        let got = rig.until_replan();
        assert_eq!(got.iter().any(is_said_done), taken, "{reply:?}: {got:?}");
    }
}

#[test]
fn a_screenshot_the_user_asked_for_is_taken() {
    for (msg, memory) in [
        ("take a screenshot of this window", ""),
        ("Mach ein Bildschirmfoto", ""),
        ("again", "take a screenshot → Take a screenshot (done)"),
    ] {
        let mut rig = Rig::with(&replies("screenshot\ndone\n"), Limits::default(), false);
        let mut req = request(msg, 0);
        req.turn.memory = vec![memory.to_string()];
        rig.port().start(req);
        let got = rig.until_replan();
        assert_eq!(shots(&got), 1, "{msg}: {got:?}");
        assert!(got.iter().any(is_said_done), "{msg}: {got:?}");
    }
}

#[test]
fn a_refused_line_is_shown_to_the_planner_and_only_its_shape_is_logged() {
    let (_logdir, _lock, log_text) = fresh_log();
    let reply = "note 10 20 300 80 \"SECRETNAME\" SECRETWORD\ndone\n";
    let mut rig = Rig::with(&replies(reply), Limits::default(), false);
    rig.port().start(request("note it", 0));
    let got = rig.until_replan();
    assert_eq!(
        refused_done_lines(&got).expect("a refused done")[0],
        "line 1 invalid: unexpected text after the command"
    );
    rig.port().start(request("note it", 1));
    rig.until_replan();
    let next = message(&rig, 1);
    assert!(next.contains("you wrote: note 10 20 300 80"), "{next}");
    assert!(next.contains("SECRETWORD"), "{next}");
    let log = log_text();
    assert!(
        log.contains("turn 0 line 1 was: note 00 00 000 00 \"…\" …"),
        "{log}"
    );
    assert!(!log.contains("SECRET"), "{log}");
}

/// A Mac without pictures whose menu bar surely has no "Delete Note"; of any other entry nothing can be told.
struct NoDeleteNote;

impl Capturer for NoDeleteNote {
    fn capture(&self, _pid: Option<i32>) -> Result<Shot, CaptureError> {
        Err(CaptureError::Failed("no picture".into()))
    }

    fn not_in_menu(&self, pid: i32, path: &[String]) -> Option<Vec<String>> {
        assert_eq!(pid, MAIL_PID);
        let gone = path[1].to_lowercase().starts_with("delete note");
        gone.then(|| vec!["\"File\" > \"SECRET Delete\"".to_string()])
    }
}

/// Some menus get entries only when they are opened: a planner that insists is believed.
#[test]
fn a_menu_entry_is_refused_once_in_a_task_and_then_goes_out() {
    let script = replies_in_order(&[
        "menu \"File\" > \"Delete Note\"\ndone\n",
        "menu \"Edit\" > \"Delete Note\"\ndone\n",
        "menu \"file\" > \"delete note\u{2026}\"\n",
        "menu \"File\" > \"Delete Note\"\n",
    ]);
    let mut rig = Rig::with_capture(&script, Arc::new(NoDeleteNote));
    let mut refused = Vec::new();
    for turn in 0..2 {
        rig.port().start(request("delete the note", turn));
        let got = rig.until_replan();
        assert!(actions(&got).is_empty(), "{got:?}");
        refused.push(refused_done_lines(&got).expect("a refused done"));
    }
    // The runtime ends a task whose lines are refused for the same reason twice: another path is no repeat.
    assert_ne!(refused[0], refused[1]);
    rig.port().start(request("delete the note", 2));
    let got = rig.until_replan();
    assert_eq!(
        actions(&got)[0].0.action,
        Action::MenuPath(vec!["file".into(), "delete note\u{2026}".into()])
    );
    // A new task.
    rig.port().start(request("delete the other note", 0));
    let got = rig.until_replan();
    assert!(actions(&got).is_empty(), "{got:?}");
}

#[test]
fn a_menu_entry_that_is_not_there_is_not_tried_and_the_planner_hears_the_closest() {
    let (_logdir, _lock, log_text) = fresh_log();
    let reply = "menu \"SECRET\" > \"Delete Note\"\nkey return\ndone\n";
    let mut rig = Rig::with_capture(&replies(reply), Arc::new(NoDeleteNote));
    rig.port().start(request("delete the note", 0));
    let got = rig.until_replan();
    assert!(actions(&got).is_empty(), "{got:?}");
    let lines = refused_done_lines(&got).expect("a refused done");
    assert!(!lines.concat().contains("SECRET"), "{lines:?}");
    rig.port().start(request("delete the note", 1));
    rig.until_replan();
    let next = message(&rig, 1);
    for part in [
        "line 1 not run: the menu bar has no such entry",
        "you wrote: menu \"SECRET\" > \"Delete Note\"",
        "the closest there: \"File\" > \"SECRET Delete\"",
        "line 2 skipped",
    ] {
        assert!(next.contains(part), "{part}: {next}");
    }
    let log = log_text();
    assert!(log.contains("turn 0 told=3"), "{log}");
    assert!(!log.contains("SECRET"), "{log}");
}

#[test]
fn a_menu_entry_goes_out_when_nobody_can_tell_that_it_is_missing() {
    let wanted = |title: &str| Action::MenuPath(vec!["File".into(), title.into()]);
    // It is there, or the menu bar could not be read.
    let reply = replies("menu \"File\" > \"Delete\"\n");
    let mut rig = Rig::with_capture(&reply, Arc::new(NoDeleteNote));
    rig.port().start(request("delete the note", 0));
    let got = rig.until_replan();
    assert_eq!(actions(&got)[0].0.action, wanted("Delete"));
    // One rig at a time: each holds the GATE.
    drop(rig);
    // Nothing reads the menu bar at all.
    let reply = replies("menu \"File\" > \"Delete Note\"\n");
    let mut rig = Rig::with(&reply, Limits::default(), false);
    rig.port().start(request("delete the note", 0));
    let got = rig.until_replan();
    assert_eq!(actions(&got)[0].0.action, wanted("Delete Note"));
}

#[test]
fn the_menu_bar_is_looked_at_when_the_command_before_is_done() {
    let reply = "click @2\nmenu \"File\" > \"Delete Note\"\n";
    let mut rig = Rig::with_capture(&replies(reply), Arc::new(NoDeleteNote));
    rig.port().start(request("delete the note", 0));
    let first = rig.collect(30_000, |g| actions(g).len() == 1);
    assert_eq!(actions(&first).len(), 1, "{first:?}");
    let early = rig.collect(300, |g| !g.is_empty());
    assert!(early.is_empty(), "{early:?}");
    rig.port().action_handled();
    let rest = rig.until_replan();
    assert!(rest.iter().any(is_replan), "{rest:?}");
    assert!(actions(&rest).is_empty(), "{rest:?}");
}

/// Shows `frame(n)` for the n-th capture: a picture of 200 x 100 px that is grey but for `n` dark pixels.
struct Pictures {
    calls: AtomicU64,
    dark: fn(u64) -> usize,
    window: Option<crate::atlas::model::Rect>,
}

impl Capturer for Pictures {
    fn capture(&self, pid: Option<i32>) -> Result<Shot, CaptureError> {
        let n = (self.dark)(self.calls.fetch_add(1, Ordering::SeqCst));
        let mut px = vec![200u8; 200 * 100 * 4];
        px[..n * 4].fill(0);
        let jpeg = crate::atlas::capture::encode_bgra(&px, 200, 100, 800, 200, 100).unwrap();
        let shot = FakeCapture::ok().capture(pid)?;
        Ok(Shot {
            jpeg,
            bare: None,
            px_w: 200,
            px_h: 100,
            window: self.window,
            ..shot
        })
    }
}

/// Runs turns that all answer `reply` until the task ends, at most `max`: the messages, and what ended it.
fn go_round(
    reply: &str,
    max: u32,
    dark: fn(u64) -> usize,
    screen: fn(u32, &mut Snapshot),
) -> (Vec<String>, Vec<String>) {
    go_round_on(&replies(reply), max, dark, screen)
}

/// The same with a planner whose answers are the script `body`.
fn go_round_on(
    body: &str,
    max: u32,
    dark: fn(u64) -> usize,
    screen: fn(u32, &mut Snapshot),
) -> (Vec<String>, Vec<String>) {
    go_round_beside(None, body, max, dark, screen)
}

/// The same with the app's `window` at a place in the picture.
fn go_round_beside(
    window: Option<crate::atlas::model::Rect>,
    body: &str,
    max: u32,
    dark: fn(u64) -> usize,
    screen: fn(u32, &mut Snapshot),
) -> (Vec<String>, Vec<String>) {
    let cap = Pictures {
        calls: AtomicU64::new(0),
        dark,
        window,
    };
    go_round_seeing(Arc::new(cap), body, max, screen)
}

/// The same with the pictures of `cap`.
fn go_round_seeing(
    cap: Arc<dyn Capturer>,
    body: &str,
    max: u32,
    screen: fn(u32, &mut Snapshot),
) -> (Vec<String>, Vec<String>) {
    // The log tests read the lines of turns by their number.
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut rig = Rig::with_capture(body, cap);
    for turn in 0..max {
        let mut req = request("show the moves", turn);
        screen(turn, &mut req.snapshot);
        rig.port().start(req);
        let got = rig.until_replan();
        if got.iter().any(is_done) {
            let sent = rig.file("stdin").lines().map(str::to_string).collect();
            return (sent, texts(&got));
        }
    }
    let sent = rig.file("stdin").lines().map(str::to_string).collect();
    (sent, Vec::new())
}

#[test]
fn the_same_command_on_the_same_screen_is_pointed_out_and_then_ends_the_task() {
    let menu = "menu \"Moves\" > \"Show Log\"\n";
    let (sent, said) = go_round(menu, 9, |_| 0, |_, _| ());
    let told = |m: &String| m.contains("3 times and the screen did not change");
    assert_eq!(
        sent.len(),
        4,
        "three turns, one more that was told, the end"
    );
    assert!(!sent[..3].iter().any(told), "{sent:?}");
    assert!(told(&sent[3]), "{}", sent[3]);
    assert_eq!(
        said,
        ["I kept doing the same thing and nothing changed, so I stopped."]
    );
    // A blinking caret, and an element that comes and goes: still the same screen most of the time.
    let caret = |n: u64| (n % 2) as usize * 12;
    let (sent, said) = go_round(menu, 9, caret, |_, _| ());
    assert_eq!((sent.len(), said.len()), (4, 1));
    let flicker = |t: u32, s: &mut Snapshot| {
        if t == 2 {
            s.nodes[1].title = "Loading".into();
        }
    };
    let (sent, said) = go_round(menu, 9, |_| 0, flicker);
    assert_eq!((sent.len(), said.len()), (6, 1));
}

#[test]
fn a_command_that_changes_the_screen_or_does_nothing_goes_on() {
    let menu = "menu \"Moves\" > \"Next\"\n";
    // The picture changes (a game, whose moves the elements do not show), or an element does: that alone goes on for
    // six turns, no longer (`the_same_command_on_a_picture_that_stays_ends_the_task_after_six_turns`).
    let (sent, said) = go_round(menu, 6, |n| 400 * n as usize, |_, _| ());
    assert_eq!((sent.len(), said.len()), (6, 0));
    assert!(!sent.iter().any(|m| m.contains("did not change")));
    let count = |t: u32, s: &mut Snapshot| s.nodes[1].title = format!("{t}");
    let (sent, said) = go_round(menu, 6, |_| 0, count);
    assert_eq!((sent.len(), said.len()), (6, 0));
    // Waiting for something to load is no command that failed.
    let (sent, said) = go_round("wait 1\n", 6, |_| 0, |_, _| ());
    assert_eq!((sent.len(), said.len()), (6, 0));
}

/// Twelve turns, each with another command, but for those in `waits`, which only wait.
fn other_commands(waits: &[usize]) -> String {
    other_commands_after(|n| if waits.contains(&n) { None } else { Some("") })
}

/// Twelve turns, each with another command behind the lines `before` has for it, or none (`None`).
fn other_commands_after(before: impl Fn(usize) -> Option<&'static str>) -> String {
    let turns: Vec<String> = (0..12)
        .map(|n| match before(n) {
            None => "wait 1\n".to_string(),
            Some(lines) => format!("{lines}menu \"Moves\" > \"Item {n}\"\n"),
        })
        .collect();
    let turns: Vec<&str> = turns.iter().map(String::as_str).collect();
    replies_in_order(&turns)
}

#[test]
fn other_commands_that_leave_the_picture_as_it_is_end_the_task_too() {
    // The elements say something else every turn: only the picture tells.
    let count = |t: u32, s: &mut Snapshot| s.nodes[1].title = format!("{t}");
    let caret = |n: u64| (n % 2) as usize * 12;
    for dark in [|_| 0, caret] {
        let (sent, said) = go_round_on(&other_commands(&[]), 12, dark, count);
        assert_eq!(sent.len(), 6, "six turns, then the end");
        assert_eq!(
            said,
            ["I kept doing the same thing and nothing changed, so I stopped."]
        );
    }
}

#[test]
fn other_commands_go_on_while_the_picture_changes_or_after_a_turn_that_waited() {
    let count = |t: u32, s: &mut Snapshot| s.nodes[1].title = format!("{t}");
    let (sent, said) = go_round_on(&other_commands(&[]), 12, |n| 400 * n as usize, count);
    assert_eq!((sent.len(), said.len()), (12, 0));
    // Another picture after the fifth turn begins the count again; so does a turn without commands.
    let once = |n: u64| if n < 6 { 0 } else { 400 };
    let (sent, said) = go_round_on(&other_commands(&[]), 11, once, count);
    assert_eq!((sent.len(), said.len()), (11, 0));
    let (sent, said) = go_round_on(&other_commands(&[5]), 12, |_| 0, count);
    assert_eq!((sent.len(), said.len()), (12, 0));
}

#[test]
fn the_same_command_on_a_picture_that_stays_ends_the_task_after_six_turns() {
    // Its elements change, so it is not the same screen to the count of equal commands.
    let count = |t: u32, s: &mut Snapshot| s.nodes[1].title = format!("{t}");
    let (sent, said) = go_round("menu \"Moves\" > \"Next\"\n", 9, |_| 0, count);
    assert_eq!((sent.len(), said.len()), (6, 1));
}

#[test]
fn slow_progress_adds_up_against_the_picture_the_run_began_on() {
    // One letter or one tick box a turn: each less than a caret may differ.
    let slow = |n: u64| 20 * n as usize;
    let (sent, said) = go_round_on(&other_commands(&[]), 12, slow, |_, _| ());
    assert_eq!((sent.len(), said.len()), (12, 0));
}

#[test]
fn a_change_beside_the_window_counts_for_other_commands_but_not_for_the_same_one() {
    // The first rows of the picture change: a menu bar extra, Control Centre, a panel.
    let window = Some(crate::atlas::model::Rect {
        x: 100.0,
        y: 215.0,
        w: 100.0,
        h: 35.0,
    });
    let beside = |n: u64| 100 * n as usize;
    let (sent, said) = go_round_beside(window, &other_commands(&[]), 12, beside, |_, _| ());
    assert_eq!((sent.len(), said.len()), (12, 0));
    let same = replies("menu \"Moves\" > \"Next\"\n");
    let (sent, said) = go_round_beside(window, &same, 9, beside, |_, _| ());
    assert_eq!((sent.len(), said.len()), (4, 1));
}

#[test]
fn a_command_with_a_long_wait_is_no_turn_that_did_nothing_but_one_with_a_short_pause_is() {
    let long = other_commands_after(|n| Some(if n == 5 { "wait 1000\n" } else { "" }));
    let (sent, said) = go_round_on(&long, 12, |_| 0, |_, _| ());
    assert_eq!((sent.len(), said.len()), (12, 0));
    let short = other_commands_after(|_| Some("wait 100\n"));
    let (sent, said) = go_round_on(&short, 12, |_| 0, |_, _| ());
    assert_eq!((sent.len(), said.len()), (6, 1));
}

#[test]
fn the_planner_is_told_one_turn_before_a_picture_that_stays_ends_the_task() {
    let told = |m: &String| m.contains("your last 5 turns did not change the picture");
    let (sent, _) = go_round_on(&other_commands(&[]), 12, |_| 0, |_, _| ());
    assert!(!sent[..5].iter().any(told), "{sent:?}");
    assert!(told(&sent[5]), "{}", sent[5]);
}

#[test]
fn a_new_value_or_state_of_the_element_a_turn_aimed_at_counts_where_the_picture_stays() {
    // It is scrolled out of view: accessibility sets and presses it all the same.
    let sets: Vec<String> = (0..12).map(|n| format!("set @4 \"{n}\"\n")).collect();
    let sets: Vec<&str> = sets.iter().map(String::as_str).collect();
    let sets = replies_in_order(&sets);
    let value = |t: u32, s: &mut Snapshot| s.nodes[4].value = Some(format!("{t}"));
    let (sent, said) = go_round_on(&sets, 12, |_| 0, value);
    assert_eq!((sent.len(), said.len()), (12, 0));
    let press = replies("click @2\n");
    let state = |t: u32, s: &mut Snapshot| s.nodes[2].selected = t % 2 == 1;
    let (sent, said) = go_round_on(&press, 12, |_| 0, state);
    assert_eq!((sent.len(), said.len()), (12, 0));

    // What changes by itself does not count: another element, and the name of the one that was set.
    let other = |t: u32, s: &mut Snapshot| s.nodes[5].value = Some(format!("{t}"));
    let name = |t: u32, s: &mut Snapshot| s.nodes[4].title = format!("{t}");
    for screen in [other, name] {
        let (sent, said) = go_round_on(&sets, 12, |_| 0, screen);
        assert_eq!((sent.len(), said.len()), (6, 1));
    }
    // Nor the state of another element that cannot be told from the one that was pressed.
    let twins = |t: u32, s: &mut Snapshot| {
        s.nodes[1] = crate::atlas::model::Node {
            id: s.nodes[1].id,
            selected: true,
            ..s.nodes[2].clone()
        };
        s.nodes[5].value = Some(format!("{t}"));
    };
    let (sent, said) = go_round_on(&press, 12, |_| 0, twins);
    assert_eq!((sent.len(), said.len()), (6, 1));
}

/// `Pictures` of the app's front window alone.
struct WindowOnly(Pictures);

impl Capturer for WindowOnly {
    fn capture(&self, pid: Option<i32>) -> Result<Shot, CaptureError> {
        let shot = self.0.capture(pid)?;
        Ok(Shot {
            cropped: true,
            ..shot
        })
    }
}

#[test]
fn a_picture_of_the_window_alone_does_not_say_that_nothing_happened() {
    // A panel, the menu bar and other windows are not in it.
    let cap = WindowOnly(Pictures {
        calls: AtomicU64::new(0),
        dark: |_| 0,
        window: None,
    });
    let (sent, said) = go_round_seeing(Arc::new(cap), &other_commands(&[]), 12, |_, _| ());
    assert_eq!((sent.len(), said.len()), (12, 0));
}

#[test]
fn a_call_that_is_made_again_keeps_the_count_of_turns_and_the_warning() {
    let told = |m: &String| m.contains("your last 5 turns did not change the picture");
    // The sixth call fails, once right after the warning and once with a screenshot nobody asked for.
    let shot = say(&delta("screenshot\n"));
    for first in [String::new(), shot] {
        let dies = other_commands(&[]).replacen("  6)\n", &format!("  6)\n{first}exit 1\n"), 1);
        let (sent, said) = go_round_on(&dies, 12, |_| 0, |_, _| ());
        assert_eq!(sent.len(), 7, "six turns, one of them asked twice");
        assert!(told(&sent[5]) && told(&sent[6]), "{}", sent[6]);
        assert_eq!(said.len(), 1);
    }
}

#[test]
fn select_maps_to_words_of_the_named_text_or_of_the_focused_one() {
    let s = mail();
    let (a, anchor) = mapped(Cmd::Select(Some(Ref(4)), "old".into())).unwrap();
    assert_eq!(a.action, Action::SelectText("old".into()));
    assert_eq!(a.target, Some(s.nodes[4].id));
    assert_eq!(anchor, Some(anchor_of(&s, s.nodes[4].id)));
    let (a, _) = mapped(Cmd::Select(None, "old".into())).unwrap();
    assert_eq!(a.target, None);
}

// ---------------------------------------------------------------------------
// Turns without a single command word must not just end the task.
// ---------------------------------------------------------------------------

/// Turns answered with `seq`, one after another from turn `first` on; `asked`: the turns ask whether the result
/// is there. What the last one led to, and the messages sent.
fn turns(seq: &[&str], first: u32, asked: bool) -> (Vec<Command>, Vec<String>) {
    let mut rig = Rig::with(&replies_in_order(seq), Limits::default(), false);
    let mut got = Vec::new();
    for i in 0..seq.len() as u32 {
        let mut req = request("go", first + i);
        req.turn.asked_if_done = asked && i == 0;
        rig.port().start(req);
        got = rig.until_replan();
        if got.iter().any(is_done) {
            break;
        }
    }
    let sent = rig.file("stdin").lines().map(str::to_string).collect();
    (got, sent)
}

#[test]
fn an_empty_answer_is_asked_for_once_more_and_told_what_was_wrong() {
    let empty = |m: &String| m.contains("your last answer was empty");
    for first in [0, 4] {
        let (got, sent) = turns(&["", "click @2\n"], first, false);
        assert_eq!(actions(&got).len(), 1, "{got:?}");
        assert!(!empty(&sent[0]) && empty(&sent[1]), "{sent:?}");
        // Once.
        let (got, sent) = turns(&["", "", "click @2\n"], first, false);
        assert_eq!(sent.len(), 2);
        assert_eq!(texts(&got), [NOTHING_TO_DO_TEXT]);
    }
}

#[test]
fn words_instead_of_a_command_are_no_done_when_the_planner_is_asked_if_it_is_done() {
    // They do not count as done. Whether words say yes or no is not guessed: the person is told to look.
    for words in ["It is done now.\n", "No, it is not bold yet.\n"] {
        let (got, sent) = turns(&[words, words, words], 3, true);
        assert_eq!(sent.len(), 2, "asked once for a command");
        assert!(!got.iter().any(is_said_done), "{got:?}");
        assert_eq!(texts(&got), ["I'm not sure it worked, please check."]);
        assert!(matches!(ended(&got)[0].1, PlannerEnd::Failed(_)));
        // The command itself still is one.
        let (got, _) = turns(&[words, "done\n"], 3, true);
        assert!(got.iter().any(is_said_done), "{got:?}");
    }
    // Not when nobody asked, and not after it went on working.
    let words = "It is done now.\n";
    let (got, _) = turns(&[words, words], 3, false);
    assert!(!got.iter().any(is_done), "{got:?}");
    let (got, _) = turns(&[words, "click @2\n", words], 3, true);
    assert!(!got.iter().any(is_done), "{got:?}");
}

#[test]
fn a_sentence_that_begins_with_done_costs_neither_the_done_nor_the_command_after_it() {
    let reply = |r: &str| {
        let mut rig = Rig::with(&replies(r), Limits::default(), false);
        rig.port().start(request("go", 0));
        rig.until_replan()
    };
    let got = reply("Done. The word is bold now.\ndone\n");
    assert!(got.iter().any(is_said_done), "{got:?}");
    let got = reply("Done! Now I click Save:\nclick @2\n");
    assert_eq!(actions(&got).len(), 1, "{got:?}");
}

#[test]
fn a_screenshot_that_is_refused_again_and_again_ends_the_task_too() {
    let (sent, said) = go_round("screenshot\n", 9, |_| 0, |_, _| ());
    assert_eq!(sent.len(), 4);
    assert_eq!(
        said,
        ["I kept doing the same thing and nothing changed, so I stopped."]
    );
}

// ---- color and alignment of a mark ------------------------------------------------------

/// What the overlay is told of every mark: id, color, align, valign (`-` when the event has none).
fn ink_styles(cmds: &[Command]) -> Vec<[String; 4]> {
    let word = |j: &serde_json::Value, k: &str| j[k].as_str().unwrap_or("-").to_string();
    emitted(cmds)
        .into_iter()
        .map(|e| (e.channel(), e.to_json()))
        .filter(|(channel, _)| *channel == "ink")
        .map(|(_, j)| ["id", "color", "align", "valign"].map(|k| word(&j, k)))
        .collect()
}

#[test]
fn a_new_mark_has_the_color_and_alignment_of_its_line() {
    let reply = "note 400 400 160 40 \"Hi\" size 40 red center middle\nnote 400 400 160 40 \"plain\"\nbox @2 green\ndraw 400 400 500 500 yellow\narrow 400 400 500 500 orange\nlabel 400 400 \"x\" pink\nanswer \"ok\"\n";
    let mut rig = Rig::with_capture(&replies(reply), FakeCapture::ok());
    rig.port().start(framed_request("write hi in red", 0));
    let got = rig.until_done();
    assert_eq!(
        ink_styles(&got),
        [
            ["k1", "red", "center", "middle"],
            ["k2", "accent", "-", "-"],
            ["k3", "green", "-", "-"],
            ["k4", "yellow", "-", "-"],
            ["k5", "orange", "-", "-"],
            ["k6", "pink", "-", "-"],
        ],
        "{got:?}"
    );
}

#[test]
fn style_changes_a_mark_in_place_and_every_other_change_keeps_the_style() {
    let reply = "note 400 400 160 40 \"Buy milk\" size 30\nstyle k1 purple center\nstyle k1 bottom\nmove k1 200 200\nresize k1 320 80 size 20\nedit k1 \"Oat\"\nstyle k1 blue left top\nanswer \"ok\"\n";
    let mut rig = Rig::with_capture(&replies(reply), FakeCapture::ok());
    rig.port().start(framed_request("make it purple", 0));
    let got = rig.until_done();
    let kept = ["k1", "purple", "center", "bottom"];
    assert_eq!(
        ink_styles(&got),
        [
            ["k1", "accent", "-", "-"],
            ["k1", "purple", "center", "top"],
            kept,
            kept,
            kept,
            kept,
            ["k1", "blue", "-", "-"],
        ],
        "{got:?}"
    );
    let json: Vec<_> = emitted(&got)
        .iter()
        .filter(|e| e.channel() == "ink")
        .map(|e| e.to_json())
        .collect();
    for k in ["type", "shape", "x", "y", "w", "h", "text", "size"] {
        assert_eq!(json[1][k], json[0][k], "{k} stays");
    }
}

#[test]
fn an_alignment_on_a_mark_that_is_not_a_note_is_refused_with_the_reason() {
    let reply = "box @2\nstyle k1 center\nstyle k1 red middle\ndraw 400 400 500 500 right\nstyle k9 red\nstyle k1 red\nclick @2\n";
    let mut rig = Rig::with_capture(&replies(reply), FakeCapture::ok());
    rig.port().start(framed_request("center it", 0));
    let got = rig.until_replan();
    assert_eq!(
        ink_styles(&got),
        [["k1", "accent", "-", "-"], ["k1", "red", "-", "-"]],
        "{got:?}"
    );
    rig.port().start(framed_request("center it", 1));
    rig.until_replan();
    let second = rig.file("stdin").lines().nth(1).unwrap().to_string();
    for line in [2, 3, 4] {
        let why = format!("line {line} invalid: only a note's text has an alignment");
        assert!(second.contains(&why), "{second}");
    }
    assert!(second.contains("k9 is not on screen"), "{second}");
}

#[test]
fn the_planner_sees_a_style_that_is_not_the_default_also_with_a_long_text() {
    let long = "word ".repeat(40);
    let reply = format!("note 400 400 160 40 \"{long}\" red center middle\nnote 400 400 160 40 \"plain\"\nanswer \"ok\"\n");
    let mut rig = Rig::with_capture(&replies(&reply), FakeCapture::ok());
    rig.port().start(framed_request("write it", 0));
    rig.until_done();
    rig.port().start(framed_request("make it bigger", 0));
    rig.until_done();
    let second = rig.file("stdin").lines().nth(1).unwrap().to_string();
    assert!(
        second.contains("- k1 red center middle note 400 400 160 40"),
        "{second}"
    );
    assert!(second.contains("- k2 note 400 400 160 40"), "{second}");
}

/// "Make it red" is done when the mark is red, also when the planner writes no `done`.
#[test]
fn a_turn_that_only_changes_a_mark_has_done_what_was_asked() {
    for change in ["style k1 red", "move k1 200 200", "delete k1", "clear"] {
        let script =
            replies_in_order(&["note 400 400 160 40 \"Hi\"\ndone\n", &format!("{change}\n")]);
        let mut rig = Rig::with_capture(&script, FakeCapture::ok());
        rig.port().start(framed_request("write hi", 0));
        rig.until_done();
        rig.port().start(framed_request("change it", 0));
        let got = rig.until_done();
        assert!(
            !texts(&got).iter().any(|t| t == NOTHING_TO_DO_TEXT),
            "{change}: {got:?}"
        );
    }
}

/// Without that the mark would be missing, and nobody would hear why.
#[test]
fn a_done_after_a_refused_alignment_is_not_taken() {
    for line in ["label 400 400 \"x\" yellow center", "box @2 middle"] {
        let mut rig = Rig::with_capture(&replies(&format!("{line}\ndone\n")), FakeCapture::ok());
        rig.port().start(framed_request("write x", 0));
        let got = rig.until_replan();
        assert!(!got.iter().any(is_done), "{line}: {got:?}");
        let lines = refused_done_lines(&got).expect("a refused done");
        assert!(lines.concat().contains("only a note's text"), "{lines:?}");
    }
}
