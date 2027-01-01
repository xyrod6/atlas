// The `claude -p` planner process. Contract at the top of `process.rs`. These tests run a fake
// `claude` shell script (never the real one): each test writes the script it needs.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

use crate::atlas::plan::process::*;

const DELTA: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"click @1\n"}}}"#;
const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"click @1","usage":{"input_tokens":5,"output_tokens":2}}"#;

/// `kill_all` kills every planner of the process, other tests' too: it runs alone. Every other test
/// holds a read guard while it has a planner.
pub(super) static GATE: RwLock<()> = RwLock::new(());

/// Makes `path` a program that runs `body` as a shell script: a link to the one checked-in script, which
/// reads the body beside it. A freshly written executable is checked by macOS on its first run, which can take
/// up to a minute on a busy machine and would fail every test that waits for its fake.
pub(crate) fn fake_program(path: &std::path::Path, body: &str) {
    std::fs::write(path.with_extension("body"), body).unwrap();
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/atlas/testdata/fake_claude.sh"
    );
    std::os::unix::fs::symlink(script, path).unwrap();
}

struct Fake {
    dir: tempfile::TempDir,
    _gate: Option<RwLockReadGuard<'static, ()>>,
}

impl Fake {
    fn new(body: &str) -> Fake {
        let gate = GATE.read().unwrap_or_else(|e| e.into_inner());
        Fake::unguarded(body, Some(gate))
    }

    /// `body` runs after the recording preamble; `$OUT` is the directory the fake writes into.
    fn unguarded(body: &str, gate: Option<RwLockReadGuard<'static, ()>>) -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let script = format!(
            // Written aside and moved in, so a reader that sees the file sees all of it.
            "#!/bin/sh\nOUT='{}'\nprintf '%s\\n' \"$@\" > \"$OUT/argv.tmp\"; mv \"$OUT/argv.tmp\" \"$OUT/argv\"\npwd -P > \"$OUT/cwd.tmp\"; mv \"$OUT/cwd.tmp\" \"$OUT/cwd\"\nenv > \"$OUT/env.tmp\"; mv \"$OUT/env.tmp\" \"$OUT/env\"\n{body}\n",
            dir.path().display()
        );
        let path = dir.path().join("claude");
        fake_program(&path, &script);
        std::fs::create_dir(dir.path().join("runs")).unwrap();
        Fake { dir, _gate: gate }
    }

    fn cfg(&self) -> ProcessConfig {
        let mut c = ProcessConfig::new("SYSTEM PROMPT".to_string());
        c.program = self.dir.path().join("claude");
        c.run_base = self.dir.path().join("runs");
        c.watchdog_interval = "0.1".to_string();
        c
    }

    fn out(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// A freshly written script can take seconds to start (macOS checks it on first exec, and the
    /// tests run in parallel), so the budgets here are generous and timing tests wait for `ready`.
    fn read(&self, name: &str) -> String {
        wait_for(|| self.out(name).exists(), 20_000);
        std::fs::read_to_string(self.out(name)).unwrap_or_default()
    }

    /// The fake's shell is running (its preamble wrote everything).
    fn ready(&self) {
        assert!(
            wait_for(|| self.out("env").exists(), 20_000),
            "the fake never started"
        );
    }
}

/// Spawn and wait until the fake runs, so what a test times starts from a started process.
fn up(f: &Fake, cfg: &ProcessConfig) -> PlannerProcess {
    let p = PlannerProcess::spawn(cfg).unwrap();
    f.ready();
    p
}

/// A fake that answers every stdin line with one delta and a result.
fn echo_fake() -> Fake {
    Fake::new(&format!(
        r#"echo '{{"type":"system","subtype":"init"}}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$OUT/stdin"
  printf '%s\n' '{DELTA}'
  printf '%s\n' '{RESULT}'
done
echo eof > "$OUT/eof""#
    ))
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

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn run(p: &mut PlannerProcess, msg: &str) -> (TurnOutcome, String) {
    let cancel = AtomicBool::new(false);
    let mut text = String::new();
    let out = p.run_turn(msg, &cancel, &mut |t| text.push_str(t));
    (out, text)
}

#[test]
fn the_argv_is_the_documented_one() {
    let f = echo_fake();
    let p = up(&f, &f.cfg());
    let got: Vec<String> = f.read("argv").lines().map(str::to_string).collect();
    drop(p);
    assert_eq!(got, argv("sonnet", "low", "SYSTEM PROMPT"));
    assert_eq!(
        &argv("haiku", "high", "S")[8..11],
        ["haiku", "--effort", "high"]
    );
    assert!(
        !argv("haiku", "low", "S").contains(&"--fallback-model".to_string()),
        "haiku has no fallback to itself"
    );
    assert_eq!(
        got,
        [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--verbose",
            "--model",
            "sonnet",
            "--effort",
            "low",
            "--system-prompt",
            "SYSTEM PROMPT",
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--setting-sources",
            "",
            "--disable-slash-commands",
            "--fallback-model",
            "haiku",
        ]
    );
}

// Each model takes its own thinking-off value (`claude` 2.1.354): Haiku 5.5
// `disabled`, Sonnet 5.5 `between_tools`. Sonnet 5.6 and Opus 5.6 answer 400 to both ("Use
// thinking.type.adaptive ... effort low"), and the `sonnet`/`opus` aliases are those models now, so they
// get no body: effort low is what keeps them from thinking. Sending one costs a failed turn per start.
#[test]
fn thinking_is_turned_off_only_with_a_request_body_the_model_accepts() {
    for model in ["haiku", "claude-haiku-5-5"] {
        assert_eq!(
            thinking_off_body(model),
            Some(r#"{"thinking":{"type":"disabled"}}"#),
            "{model}"
        );
        assert!(!argv(model, "low", "S").contains(&"--fallback-model".to_string()));
    }
    assert_eq!(
        thinking_off_body("claude-sonnet-5-5"),
        Some(r#"{"thinking":{"type":"between_tools"}}"#)
    );
    assert!(
        !argv("claude-sonnet-5-5", "low", "S").contains(&"--fallback-model".to_string()),
        "a Haiku fallback would get Sonnet's body and fail with a 400"
    );
    for model in ["sonnet", "opus", "claude-sonnet-5-6", "claude-opus-5-6"] {
        assert_eq!(thinking_off_body(model), None, "{model}");
        assert!(
            argv(model, "low", "S")
                .windows(2)
                .any(|w| w == ["--fallback-model", "haiku"]),
            "{model}"
        );
    }
}

#[test]
fn the_planner_process_gets_the_thinking_off_body_in_its_environment() {
    for (model, body) in [
        (
            "haiku",
            Some(r#"CLAUDE_CODE_EXTRA_BODY={"thinking":{"type":"disabled"}}"#),
        ),
        ("claude-sonnet-5-6", None),
    ] {
        let f = echo_fake();
        let mut cfg = f.cfg();
        cfg.model = model.to_string();
        let p = up(&f, &cfg);
        let env = f.read("env");
        drop(p);
        assert_eq!(
            env.lines()
                .find(|l| l.starts_with("CLAUDE_CODE_EXTRA_BODY=")),
            body,
            "{model}"
        );
        assert!(env.lines().any(|l| l == "MAX_THINKING_TOKENS=0"), "{model}");
    }
}

#[test]
fn higher_effort_is_passed_and_leaves_thinking_alone() {
    let f = echo_fake();
    let mut cfg = f.cfg();
    cfg.effort = "high".to_string();
    let p = up(&f, &cfg);
    let env = f.read("env");
    let argv_file = f.read("argv");
    drop(p);
    assert_eq!(argv_file.lines().nth(10), Some("high"));
    assert!(
        !env.lines().any(|l| l == "MAX_THINKING_TOKENS=0"),
        "higher effort must not force thinking off: {env}"
    );
    assert!(
        !env.lines()
            .any(|l| l.starts_with("CLAUDE_CODE_EXTRA_BODY=")),
        "higher effort must not send the thinking-off body: {env}"
    );
}

// If the API ever rejects the body (an alias moves to a model that takes another value), the planner must
// not fail every turn: a result that says so is recognised, and later processes go without the body.
#[test]
fn a_result_that_rejects_the_thinking_body_is_recognised() {
    let rejected = |text: &str| crate::atlas::plan::stream_json::TurnResult {
        ok: false,
        text: text.to_string(),
        usage: Default::default(),
        error: Some(text.to_string()),
        usage_limit: false,
    };
    assert!(thinking_body_rejected(&rejected(
        r#"API Error: 400 "thinking.type.disabled" is not supported for this model. Use "thinking.type.adaptive""#
    )));
    assert!(thinking_body_rejected(&rejected(
        r#"API Error: 400 {"type":"error","error":{"message":"thinking.type: Input tag 'between_tools' found"}}"#
    )));
    assert!(!thinking_body_rejected(&rejected(
        "API Error: 529 overloaded"
    )));
    let mut fine = rejected("thinking.type mentioned in a fine answer");
    fine.ok = true;
    assert!(!thinking_body_rejected(&fine));
}

/// The real CLI's result line for a refused body (`claude` 2.1.352, other keys cut).
const REFUSED: &str = r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error: 400 \"thinking.type.disabled\" is not supported for this model. Use \"thinking.type.adaptive\" and to minimize thinking, set \"output_config.effort\" to \"low\".","usage":{"input_tokens":0,"output_tokens":0}}"#;

// A refusal must cost one failed turn, not every process spawned before it. Once a
// planner of the config sees it, every process still carrying the body counts as dead (the warm spare and
// a pending speculation are not reused), and the next process of the same config starts without it.
#[test]
fn a_refused_thinking_body_is_dropped_from_the_config_and_its_carriers_count_as_dead() {
    let f = Fake::new(&format!(
        r#"echo '{{"type":"system","subtype":"init"}}'
while IFS= read -r line; do
  printf '%s\n' '{REFUSED}'
done"#
    ));
    // Haiku: a model that gets a thinking-off body (the default `sonnet` has none).
    let mut cfg = f.cfg();
    cfg.model = "haiku".to_string();
    let mut first = up(&f, &cfg);
    let mut spare = PlannerProcess::spawn(&cfg).unwrap();
    assert!(spare.is_alive());
    let (out, _) = run(&mut first, "hi");
    match out {
        TurnOutcome::Done(r) => assert!(!r.result.ok, "a refusal is a failed turn"),
        other => panic!("{other:?}"),
    }
    assert!(
        !spare.is_alive(),
        "a spare spawned with the refused body must not be reused"
    );
    // Gone first: it writes the same file, and may do so only now.
    drop(spare);
    drop(first);
    std::fs::remove_file(f.out("env")).unwrap();
    let later = up(&f, &cfg);
    let env = f.read("env");
    drop(later);
    assert!(
        !env.contains("CLAUDE_CODE_EXTRA_BODY"),
        "a planner spawned after the refusal still sends the body: {env}"
    );
    // Drop every process of this fixture first: a second `Fake` takes a read guard, and a waiting
    // `kill_all` writer blocks new readers, so holding this fixture's guard would deadlock.
    drop(f);
    // Another config (another planner choice) is not affected.
    let other = Fake::new("sleep 5");
    let mut other_cfg = other.cfg();
    other_cfg.model = "haiku".to_string();
    let p = up(&other, &other_cfg);
    let env = other.read("env");
    drop(p);
    assert!(env.contains("CLAUDE_CODE_EXTRA_BODY"));
}

#[test]
fn the_default_program_is_claude_from_the_path() {
    assert_eq!(
        ProcessConfig::new(String::new()).program,
        PathBuf::from("claude")
    );
}

#[test]
fn a_missing_program_is_an_error_not_a_panic() {
    let f = echo_fake();
    let mut c = f.cfg();
    c.program = f.out("no-such-claude");
    assert!(PlannerProcess::spawn(&c).is_err());
    // The run dir of the failed spawn is gone.
    assert_eq!(std::fs::read_dir(f.out("runs")).unwrap().count(), 0);
}

#[test]
fn the_message_goes_on_stdin_as_one_stream_json_line_never_on_argv() {
    let f = echo_fake();
    let mut p = up(&f, &f.cfg());
    let (out, _) = run(&mut p, "click the \"Reply\"\nbutton");
    assert!(matches!(out, TurnOutcome::Done(_)), "{out:?}");
    assert!(!f.read("argv").contains("Reply"));
    let stdin = f.read("stdin");
    let lines: Vec<&str> = stdin.lines().collect();
    assert_eq!(lines.len(), 1, "{stdin:?}");
    let v: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(v["type"], "user");
    assert_eq!(v["message"]["content"], "click the \"Reply\"\nbutton");
}

#[test]
fn a_turn_reports_text_usage_and_the_first_delta() {
    let f = echo_fake();
    let mut p = up(&f, &f.cfg());
    let (out, text) = run(&mut p, "go");
    let TurnOutcome::Done(r) = out else {
        panic!("{out:?}")
    };
    assert_eq!(text, "click @1\n");
    assert!(r.result.ok);
    assert_eq!(r.result.usage.input_tokens, 5);
    assert!(r.first_delta.is_some());
    assert!(r.first_delta.unwrap() <= r.total);
    // The process stays warm for the next turn of the task.
    let (out, text) = run(&mut p, "again");
    assert!(matches!(out, TurnOutcome::Done(_)));
    assert_eq!(text, "click @1\n");
}

#[test]
fn a_result_without_streamed_text_hands_over_the_result_text() {
    let f = Fake::new(&format!(
        r#"while IFS= read -r line; do
  printf '%s\n' '{RESULT}'
done"#
    ));
    let mut p = up(&f, &f.cfg());
    let (out, text) = run(&mut p, "go");
    assert!(matches!(out, TurnOutcome::Done(_)));
    assert_eq!(text, "click @1");
}

#[test]
fn an_assistant_message_stands_in_for_missing_deltas_but_never_doubles_them() {
    let assistant =
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"click @1\n"}]}}"#;
    let f = Fake::new(&format!(
        r#"while IFS= read -r line; do
  printf '%s\n' '{DELTA}'
  printf '%s\n' '{assistant}'
  printf '%s\n' '{RESULT}'
done"#
    ));
    let mut p = up(&f, &f.cfg());
    assert_eq!(run(&mut p, "go").1, "click @1\n");
}

#[test]
fn the_process_leads_its_own_group_and_runs_in_a_private_dir() {
    let f = echo_fake();
    let p = up(&f, &f.cfg());
    let cwd = PathBuf::from(f.read("cwd").trim());
    let base = std::fs::canonicalize(f.out("runs")).unwrap();
    assert!(
        cwd.starts_with(&base) && cwd != base,
        "{cwd:?} not under {base:?}"
    );
    let mode = std::fs::metadata(&cwd).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    // SAFETY: plain getpgid call.
    assert_eq!(unsafe { libc::getpgid(p.pid()) }, p.pid());
    drop(p);
    assert!(!cwd.exists(), "the run dir is removed on drop");
    assert!(base.exists(), "the base stays");
}

const GRANDCHILD_BODY: &str = r#"sleep 30 &
echo $! > "$OUT/g.tmp"; mv "$OUT/g.tmp" "$OUT/grandchild"
while IFS= read -r line; do
  :
done"#;

fn grandchild_fake() -> Fake {
    Fake::new(GRANDCHILD_BODY)
}

fn grandchild(f: &Fake) -> i32 {
    f.read("grandchild").trim().parse().unwrap()
}

#[test]
fn kill_takes_the_whole_group_with_it() {
    let f = grandchild_fake();
    let mut p = up(&f, &f.cfg());
    let g = grandchild(&f);
    assert!(alive(g));
    let pid = p.pid();
    p.kill();
    assert!(
        wait_for(|| !alive(g), 1000),
        "the grandchild survived the kill"
    );
    assert!(!alive(pid));
    p.kill(); // idempotent
}

#[test]
fn dropping_kills_the_group_too() {
    let f = grandchild_fake();
    let p = up(&f, &f.cfg());
    let g = grandchild(&f);
    drop(p);
    assert!(
        wait_for(|| !alive(g), 1000),
        "the grandchild survived the drop"
    );
}

#[test]
fn a_killer_handle_kills_from_another_thread() {
    let f = grandchild_fake();
    let p = up(&f, &f.cfg());
    let g = grandchild(&f);
    let k = p.killer();
    std::thread::spawn(move || k.kill()).join().unwrap();
    assert!(wait_for(|| !alive(g), 1000));
    drop(p);
}

#[test]
fn kill_all_kills_every_registered_planner() {
    let _alone = GATE.write().unwrap_or_else(|e| e.into_inner());
    let f1 = Fake::unguarded(GRANDCHILD_BODY, None);
    let f2 = Fake::unguarded(GRANDCHILD_BODY, None);
    let p1 = up(&f1, &f1.cfg());
    let p2 = up(&f2, &f2.cfg());
    let (g1, g2) = (grandchild(&f1), grandchild(&f2));
    kill_all();
    assert!(wait_for(|| !alive(g1) && !alive(g2), 1000));
    // Dropping afterwards is harmless.
    drop(p1);
    drop(p2);
}

#[test]
fn a_planner_leaves_the_registry_when_it_is_killed_or_dropped() {
    let f = grandchild_fake();
    let mut p = up(&f, &f.cfg());
    let pid = p.pid();
    assert!(is_registered(pid));
    p.kill();
    // A stale entry would make `kill_all` signal a recycled process group.
    assert!(!is_registered(pid));
    let p2 = up(&f, &f.cfg());
    let pid2 = p2.pid();
    assert!(is_registered(pid2));
    drop(p2);
    assert!(!is_registered(pid2));
}

#[test]
fn closing_stdin_makes_the_process_exit() {
    let f = echo_fake();
    let mut p = up(&f, &f.cfg());
    p.close_stdin();
    assert!(
        wait_for(|| f.out("eof").exists(), 2000),
        "the fake did not see EOF"
    );
    assert!(wait_for(|| !p.is_alive(), 2000));
}

#[test]
fn no_first_delta_in_time_fails_the_turn_and_kills_the_process() {
    let f = Fake::new("while IFS= read -r line; do sleep 30; done");
    let mut cfg = f.cfg();
    cfg.first_delta_timeout = Duration::from_millis(300);
    let mut p = up(&f, &cfg);
    let pid = p.pid();
    let t = Instant::now();
    let (out, _) = run(&mut p, "go");
    assert!(
        matches!(out, TurnOutcome::TimedOut { first_delta: false }),
        "{out:?}"
    );
    assert!(t.elapsed() < Duration::from_secs(3));
    assert!(wait_for(|| !alive(pid), 1000));
}

#[test]
fn a_turn_that_never_finishes_times_out_after_its_first_delta() {
    let f = Fake::new(&format!(
        "while IFS= read -r line; do printf '%s\n' '{DELTA}'; sleep 30; done"
    ));
    let mut cfg = f.cfg();
    cfg.turn_timeout = Duration::from_millis(400);
    let mut p = up(&f, &cfg);
    let (out, text) = run(&mut p, "go");
    assert!(
        matches!(out, TurnOutcome::TimedOut { first_delta: true }),
        "{out:?}"
    );
    assert_eq!(text, "click @1\n");
    assert!(!p.is_alive());
}

#[test]
fn a_cancel_during_a_turn_kills_the_process_at_once() {
    let f = Fake::new(&format!(
        "while IFS= read -r line; do printf '%s\n' '{DELTA}'; sleep 30; done"
    ));
    let mut p = up(&f, &f.cfg());
    let pid = p.pid();
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        c2.store(true, Ordering::SeqCst);
    });
    let t = Instant::now();
    let out = p.run_turn("go", &cancel, &mut |_| {});
    assert!(matches!(out, TurnOutcome::Cancelled), "{out:?}");
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    assert!(wait_for(|| !alive(pid), 1000));
}

#[test]
fn a_process_that_dies_mid_turn_is_an_eof_with_its_stderr() {
    let f = Fake::new("read -r line; echo 'login required' >&2; exit 3");
    let mut p = up(&f, &f.cfg());
    let (out, _) = run(&mut p, "go");
    let TurnOutcome::Eof { stderr } = out else {
        panic!("{out:?}")
    };
    assert!(stderr.contains("login required"), "{stderr:?}");
}

#[test]
fn writing_to_a_dead_process_is_a_failure_not_a_panic() {
    let f = Fake::new("exit 0");
    let mut p = up(&f, &f.cfg());
    assert!(wait_for(|| !p.is_alive(), 2000));
    let (out, _) = run(&mut p, "go");
    assert!(
        matches!(out, TurnOutcome::Eof { .. } | TurnOutcome::WriteFailed),
        "{out:?}"
    );
}

#[test]
fn a_usage_limit_result_is_reported_as_a_failed_turn() {
    let limit = r#"{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|1765800000"}"#;
    let f = Fake::new(&format!(
        "while IFS= read -r line; do printf '%s\n' '{limit}'; done"
    ));
    let mut p = up(&f, &f.cfg());
    let (out, _) = run(&mut p, "go");
    let TurnOutcome::Done(r) = out else {
        panic!("{out:?}")
    };
    assert!(!r.result.ok && r.result.usage_limit);
}

#[test]
fn events_are_decoded_incrementally() {
    // The delta is readable before the result exists: the fake holds the result back.
    let f = Fake::new(&format!(
        r#"while IFS= read -r line; do printf '%s\n' '{DELTA}'; sleep 1; printf '%s\n' '{RESULT}'; done"#
    ));
    let mut p = up(&f, &f.cfg());
    let t = Instant::now();
    let cancel = AtomicBool::new(false);
    let mut first_seen = None;
    let out = p.run_turn("go", &cancel, &mut |_| {
        first_seen.get_or_insert(t.elapsed());
    });
    assert!(matches!(out, TurnOutcome::Done(_)));
    assert!(
        first_seen.unwrap() < Duration::from_millis(800),
        "{first_seen:?}"
    );
}

// ---- watchdog

fn sleeper(own_group: bool) -> std::process::Child {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new("sleep");
    c.arg("30");
    if own_group {
        c.process_group(0);
    }
    c.spawn().unwrap()
}

#[test]
fn the_watchdog_kills_the_group_when_its_parent_dies() {
    let mut parent = sleeper(false);
    let mut target = sleeper(true);
    let mut dog = spawn_watchdog(parent.id(), target.id() as i32, "0.1").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        target.try_wait().unwrap().is_none(),
        "the group was killed while the parent lives"
    );
    parent.kill().unwrap();
    parent.wait().unwrap();
    assert!(
        wait_for(|| target.try_wait().unwrap().is_some(), 3000),
        "the group outlived its parent"
    );
    let _ = dog.wait();
}

#[test]
fn the_watchdog_stays_in_the_planners_group() {
    let f = echo_fake();
    let mut p = up(&f, &f.cfg());
    let dog = p.watchdog_pid().expect("the watchdog is on by default");
    // SAFETY: plain getpgid call.
    assert_eq!(unsafe { libc::getpgid(dog as i32) }, p.pid());
    p.kill();
    assert!(
        wait_for(|| !alive(dog as i32), 1000),
        "killing the planner kills its watchdog"
    );
}

// ---------------------------------------------------------------------------------------------------
// The time-to-first-token hedge.
//
// `run_line` is split into `send_line(&mut self, line: String) -> Result<(), TurnOutcome>` (the write;
// `Err` is what `run_turn` returned for a failed write: `Eof` for a dead process, else `WriteFailed`,
// the process killed) and `poll(&mut self, wait: Duration) -> Polled`: one event of the turn, or `Idle`
// when `wait` passed with nothing. `run_turn` and `run_turn_image` are built on them.
//
// `HedgeRace` is the pure core of "ask a second, warm process when the first is slow":
// - `due(elapsed)`: true only while nobody has won, the hedge has not fired, `after` is not zero and
//   `elapsed >= after`;
// - `fired()`: the second process got the message; `first_text(side)`: the side that has text first wins
//   and the loser to kill is returned (the first call decides; a tie within one poll goes to the primary,
//   which is polled first; before the hedge fired there is no loser: `None`); `lost(side)`: a side
//   ended without a result (died): after the hedge fired, the side that carries on, else `None`.
//
// `read_turn_hedged(primary, spare, line, after, cancel, on_text) -> (TurnOutcome, HedgeReport)` runs one
// turn on `primary`; once `after` has passed with no text it takes the spare (the closure is called at
// most once, never when `after` is zero or text came first) and sends it the same `line`. The first text
// wins: the loser's whole process group is killed, and only the winner's text reaches `on_text`. A
// `cancel` kills both. `HedgeReport { fired, winner: Side, fire_ms: Option<u64>, init_seen: bool,
// spare: Option<PlannerProcess> }`: `fire_ms` is write -> fire, `init_seen` whether the primary's
// `init` had come by then, and `spare` is the spare process, alive, when it won (the caller makes it its
// process).
// ---------------------------------------------------------------------------------------------------

use crate::atlas::plan::stream_json::user_message;

const INIT: &str = r#"{"type":"system","subtype":"init"}"#;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn poll_until(
    p: &mut PlannerProcess,
    mut stop: impl FnMut(&Polled) -> bool,
    budget_ms: u64,
) -> Vec<Polled> {
    let end = Instant::now() + ms(budget_ms);
    let mut seen = Vec::new();
    while Instant::now() < end {
        let ev = p.poll(ms(50));
        let done = stop(&ev);
        seen.push(ev);
        if done {
            break;
        }
    }
    seen
}

#[test]
fn a_line_sent_by_hand_streams_its_text_then_its_result() {
    let f = echo_fake();
    let mut p = up(&f, &f.cfg());
    p.send_line(user_message("go")).unwrap();
    let seen = poll_until(&mut p, |e| matches!(e, Polled::Result(_)), 10_000);
    let texts: Vec<&str> = seen
        .iter()
        .filter_map(|e| match e {
            Polled::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["click @1\n"], "{seen:?}");
    let Some(Polled::Result(r)) = seen.last() else {
        panic!("no result: {seen:?}")
    };
    assert!(r.ok);
    assert!(f.read("stdin").contains("go"));
}

#[test]
fn poll_says_idle_when_nothing_came_within_the_wait() {
    let f = Fake::new("while IFS= read -r line; do sleep 30; done");
    let mut p = up(&f, &f.cfg());
    p.send_line(user_message("go")).unwrap();
    let t = Instant::now();
    assert!(matches!(p.poll(ms(100)), Polled::Idle));
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
}

#[test]
fn poll_reports_the_init_event_and_the_end_of_the_stream() {
    let f = Fake::new(&format!(
        "read -r line; printf '%s\\n' '{INIT}'; sleep 0.2; exit 0"
    ));
    let mut p = up(&f, &f.cfg());
    p.send_line(user_message("go")).unwrap();
    let seen = poll_until(&mut p, |e| matches!(e, Polled::Eof), 10_000);
    assert!(
        seen.iter().any(|e| matches!(e, Polled::Init)),
        "init was seen: {seen:?}"
    );
    assert!(
        matches!(seen.last(), Some(Polled::Eof)),
        "then the stream ended: {seen:?}"
    );
}

#[test]
fn sending_to_a_dead_process_is_an_outcome_not_a_panic() {
    let f = Fake::new("exit 0");
    let mut p = up(&f, &f.cfg());
    assert!(wait_for(|| !p.is_alive(), 2000));
    let err = p.send_line(user_message("go")).unwrap_err();
    assert!(
        matches!(err, TurnOutcome::Eof { .. } | TurnOutcome::WriteFailed),
        "{err:?}"
    );
}

#[test]
fn the_race_asks_for_the_spare_only_at_the_hedge_time() {
    let mut r = HedgeRace::new(ms(2200));
    assert!(!r.due(ms(0)));
    assert!(!r.due(ms(2199)));
    assert!(r.due(ms(2200)));
    assert!(r.due(ms(9_000)), "still due until somebody fires it");
    r.fired();
    assert!(!r.due(ms(2200)), "never again after it fired");
    assert!(!r.due(ms(60_000)));
}

#[test]
fn a_hedge_of_zero_is_off() {
    let r = HedgeRace::new(ms(0));
    for t in [0, 1, 2200, u64::MAX / 4] {
        assert!(!r.due(ms(t)), "t={t}");
    }
}

#[test]
fn text_from_the_primary_before_the_hedge_ends_the_race() {
    let mut r = HedgeRace::new(ms(2200));
    assert_eq!(r.first_text(Side::Primary), None, "no spare to kill yet");
    assert!(!r.due(ms(5_000)), "a winner needs no hedge");
}

#[test]
fn the_side_with_text_first_wins_and_the_other_is_killed() {
    let mut r = HedgeRace::new(ms(2200));
    r.fired();
    assert_eq!(r.first_text(Side::Spare), Some(Side::Primary));
    assert_eq!(
        r.first_text(Side::Primary),
        None,
        "the first call decided; the loser is not killed twice"
    );
    let mut r = HedgeRace::new(ms(2200));
    r.fired();
    assert_eq!(r.first_text(Side::Primary), Some(Side::Spare));
    assert_eq!(r.first_text(Side::Spare), None);
}

#[test]
fn a_tie_within_one_poll_goes_to_the_primary() {
    // Both had text when polled: the primary is polled first, so it is the first call.
    let mut r = HedgeRace::new(ms(2200));
    r.fired();
    assert_eq!(r.first_text(Side::Primary), Some(Side::Spare));
    assert_eq!(r.first_text(Side::Spare), None);
}

#[test]
fn a_side_that_dies_hands_the_race_to_the_other_only_after_the_hedge_fired() {
    let mut r = HedgeRace::new(ms(2200));
    assert_eq!(r.lost(Side::Primary), None, "no spare is running");
    r.fired();
    assert_eq!(r.lost(Side::Primary), Some(Side::Spare));
    let mut r = HedgeRace::new(ms(2200));
    r.fired();
    assert_eq!(r.lost(Side::Spare), Some(Side::Primary));
}

fn recording_loop(body_after_record: &str) -> String {
    format!(
        "while IFS= read -r line; do\n  printf '%s\\n' \"$line\" >> \"$OUT/stdin\"\n{body_after_record}\ndone"
    )
}

/// The primary's fake: it holds the read side of `GATE` (a `kill_all` test must not take it down).
/// A test has one such fake; its spare is `recording_spare`, unguarded, so one thread never takes the
/// read lock twice (a waiting writer would deadlock that).
fn recording_slow(body_after_record: &str) -> Fake {
    Fake::new(&recording_loop(body_after_record))
}

fn recording_spare(body_after_record: &str) -> Fake {
    Fake::unguarded(&recording_loop(body_after_record), None)
}

fn answer() -> String {
    format!("printf '%s\\n' '{DELTA}'\nprintf '%s\\n' '{RESULT}'")
}

fn stdin_lines(f: &Fake) -> usize {
    std::fs::read_to_string(f.out("stdin"))
        .unwrap_or_default()
        .lines()
        .count()
}

fn patient(f: &Fake) -> ProcessConfig {
    let mut c = f.cfg();
    c.first_delta_timeout = Duration::from_secs(20);
    c
}

struct Hedged {
    outcome: TurnOutcome,
    report: HedgeReport,
    text: String,
    spare_calls: usize,
    elapsed: Duration,
    /// The spare when the turn never took it (kept here, alive, until the test ends).
    #[allow(dead_code)]
    unused_spare: Option<PlannerProcess>,
}

/// One hedged turn: `primary` and `spare` are running fakes (`up`), the spare is handed out once.
fn hedge(
    primary: &mut PlannerProcess,
    spare: PlannerProcess,
    after_ms: u64,
    cancel: &AtomicBool,
) -> Hedged {
    let mut slot = Some(spare);
    let mut spare_calls = 0;
    let mut text = String::new();
    let t = Instant::now();
    let (outcome, report) = read_turn_hedged(
        primary,
        &mut || {
            spare_calls += 1;
            slot.take()
        },
        user_message("go"),
        ms(after_ms),
        cancel,
        &mut |t| text.push_str(t),
    );
    let elapsed = t.elapsed();
    Hedged {
        outcome,
        report,
        text,
        spare_calls,
        elapsed,
        unused_spare: slot,
    }
}

#[test]
fn a_slow_primary_loses_to_a_fast_spare() {
    let fp = recording_slow("  sleep 30");
    let fs = Fake::unguarded(
        &format!(
            "while IFS= read -r line; do\n  printf '%s\\n' \"$line\" >> \"$OUT/stdin\"\n{}\ndone",
            answer()
        ),
        None,
    );
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let (primary_pid, spare_pid) = (primary.pid(), spare.pid());
    let h = hedge(&mut primary, spare, 300, &AtomicBool::new(false));
    assert!(matches!(h.outcome, TurnOutcome::Done(_)), "{:?}", h.outcome);
    assert_eq!(h.text, "click @1\n", "only the spare's text, once");
    assert!(h.report.fired);
    assert_eq!(h.report.winner, Side::Spare);
    assert!(
        h.report.fire_ms.is_some_and(|m| m >= 300),
        "{:?}",
        h.report.fire_ms
    );
    assert_eq!(h.spare_calls, 1);
    assert!(
        wait_for(|| !alive(primary_pid), 2000),
        "the loser's group is dead"
    );
    assert_eq!(stdin_lines(&fp), 1);
    assert_eq!(stdin_lines(&fs), 1, "the spare got the same message once");
    assert!(
        h.elapsed < Duration::from_secs(10),
        "it did not wait for the slow one: {:?}",
        h.elapsed
    );
    // The winner comes back alive and warm: the caller makes it its process.
    let mut winner = h.report.spare.expect("the winning spare is handed back");
    assert_eq!(winner.pid(), spare_pid);
    assert!(winner.is_alive());
    let (out, text) = run(&mut winner, "again");
    assert!(matches!(out, TurnOutcome::Done(_)), "{out:?}");
    assert_eq!(text, "click @1\n");
}

#[test]
fn a_primary_that_answers_after_the_hedge_fired_still_wins_and_the_spare_is_killed() {
    let fp = recording_slow(&format!("  sleep 1\n{}", answer()));
    let fs = recording_spare("  sleep 30");
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let spare_pid = spare.pid();
    let h = hedge(&mut primary, spare, 300, &AtomicBool::new(false));
    assert!(matches!(h.outcome, TurnOutcome::Done(_)), "{:?}", h.outcome);
    assert_eq!(h.text, "click @1\n", "only the primary's text, once");
    assert!(h.report.fired);
    assert_eq!(h.report.winner, Side::Primary);
    assert!(h.report.spare.is_none(), "the spare did not win");
    assert!(
        wait_for(|| !alive(spare_pid), 2000),
        "the losing spare's group is dead"
    );
    assert_eq!(stdin_lines(&fs), 1, "it was asked, then killed");
    assert!(primary.is_alive(), "the winner stays warm");
}

#[test]
fn a_primary_that_answers_in_time_never_wakes_the_spare() {
    let fp = recording_slow(&format!("  sleep 0.05\n{}", answer()));
    let fs = recording_spare(&answer());
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let spare_pid = spare.pid();
    let h = hedge(&mut primary, spare, 1_500, &AtomicBool::new(false));
    assert!(matches!(h.outcome, TurnOutcome::Done(_)));
    assert_eq!(h.text, "click @1\n");
    assert!(!h.report.fired);
    assert_eq!(h.report.winner, Side::Primary);
    assert_eq!(h.report.fire_ms, None);
    assert_eq!(h.spare_calls, 0, "the spare was not even asked for");
    assert_eq!(stdin_lines(&fs), 0, "nothing was sent to it");
    assert!(alive(spare_pid), "and it was not killed");
    assert!(h.report.spare.is_none());
}

#[test]
fn a_hedge_of_zero_never_fires_however_slow_the_primary_is() {
    let fp = recording_slow(&format!("  sleep 0.8\n{}", answer()));
    let fs = recording_spare(&answer());
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let h = hedge(&mut primary, spare, 0, &AtomicBool::new(false));
    assert!(matches!(h.outcome, TurnOutcome::Done(_)), "{:?}", h.outcome);
    assert_eq!(h.text, "click @1\n");
    assert!(!h.report.fired);
    assert_eq!(h.spare_calls, 0);
    assert_eq!(stdin_lines(&fs), 0);
}

#[test]
fn a_cancel_during_the_race_kills_both_and_says_cancelled() {
    let fp = recording_slow("  sleep 30");
    let fs = recording_spare("  sleep 30");
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let (primary_pid, spare_pid) = (primary.pid(), spare.pid());
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(ms(900));
        c2.store(true, Ordering::SeqCst);
    });
    let h = hedge(&mut primary, spare, 200, &cancel);
    assert!(
        matches!(h.outcome, TurnOutcome::Cancelled),
        "{:?}",
        h.outcome
    );
    assert!(h.report.fired, "the hedge was already out when it came");
    assert!(h.elapsed < Duration::from_secs(5), "{:?}", h.elapsed);
    assert!(wait_for(|| !alive(primary_pid), 2000), "primary is dead");
    assert!(wait_for(|| !alive(spare_pid), 2000), "spare is dead");
    assert!(h.report.spare.is_none());
}

#[test]
fn a_cancel_before_the_hedge_kills_the_primary_and_never_asks_for_the_spare() {
    let fp = recording_slow("  sleep 30");
    let fs = recording_spare(&answer());
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let (primary_pid, spare_pid) = (primary.pid(), spare.pid());
    let h = hedge(&mut primary, spare, 5_000, &AtomicBool::new(true));
    assert!(
        matches!(h.outcome, TurnOutcome::Cancelled),
        "{:?}",
        h.outcome
    );
    assert_eq!(h.spare_calls, 0);
    assert!(wait_for(|| !alive(primary_pid), 2000));
    assert!(alive(spare_pid), "the spare was never taken");
}

#[test]
fn a_primary_that_dies_after_the_hedge_fired_leaves_the_turn_to_the_spare() {
    let fp = Fake::new("read -r line; sleep 0.6; echo 'login required' >&2; exit 3");
    let fs = recording_spare(&format!("  sleep 1\n{}", answer()));
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let h = hedge(&mut primary, spare, 200, &AtomicBool::new(false));
    assert!(matches!(h.outcome, TurnOutcome::Done(_)), "{:?}", h.outcome);
    assert_eq!(h.text, "click @1\n");
    assert!(h.report.fired);
    assert_eq!(h.report.winner, Side::Spare);
    assert!(h.report.spare.is_some());
}

#[test]
fn a_primary_that_dies_before_the_hedge_is_an_eof_and_the_spare_stays_untouched() {
    let fp = Fake::new("read -r line; echo 'login required' >&2; exit 3");
    let fs = recording_spare(&answer());
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let spare_pid = spare.pid();
    let h = hedge(&mut primary, spare, 5_000, &AtomicBool::new(false));
    let TurnOutcome::Eof { stderr } = h.outcome else {
        panic!("{:?}", h.outcome)
    };
    assert!(stderr.contains("login required"), "{stderr:?}");
    assert_eq!(h.spare_calls, 0);
    assert!(alive(spare_pid));
}

#[test]
fn when_both_die_the_turn_ends_in_an_eof_and_does_not_hang() {
    let fp = Fake::new("read -r line; sleep 0.5; exit 3");
    let fs = Fake::unguarded("read -r line; sleep 0.9; exit 4", None);
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let spare_pid = spare.pid();
    let h = hedge(&mut primary, spare, 200, &AtomicBool::new(false));
    assert!(
        matches!(h.outcome, TurnOutcome::Eof { .. }),
        "{:?}",
        h.outcome
    );
    assert!(h.elapsed < Duration::from_secs(8), "{:?}", h.elapsed);
    assert!(wait_for(|| !alive(spare_pid), 2000));
}

#[test]
fn a_spare_that_is_not_there_leaves_the_primary_to_finish() {
    let fp = recording_slow(&format!("  sleep 0.8\n{}", answer()));
    let mut primary = up(&fp, &patient(&fp));
    let mut text = String::new();
    let (out, report) = read_turn_hedged(
        &mut primary,
        &mut || None,
        user_message("go"),
        ms(200),
        &AtomicBool::new(false),
        &mut |t| text.push_str(t),
    );
    assert!(matches!(out, TurnOutcome::Done(_)), "{out:?}");
    assert_eq!(text, "click @1\n");
    assert_eq!(report.winner, Side::Primary);
    assert!(report.spare.is_none());
}

#[test]
fn the_report_says_whether_the_primary_had_woken_when_the_hedge_fired() {
    // The primary acknowledged the message (`init`) and then went quiet.
    let fp = recording_slow(&format!("  printf '%s\\n' '{INIT}'\n  sleep 30"));
    let fs = Fake::unguarded(
        &format!("while IFS= read -r line; do\n{}\ndone", answer()),
        None,
    );
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let h = hedge(&mut primary, spare, 500, &AtomicBool::new(false));
    assert!(h.report.fired);
    assert!(h.report.init_seen, "init came before the hedge");

    // A primary that never woke.
    let fp = recording_slow("  sleep 30");
    let fs = Fake::unguarded(
        &format!("while IFS= read -r line; do\n{}\ndone", answer()),
        None,
    );
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let h = hedge(&mut primary, spare, 500, &AtomicBool::new(false));
    assert!(h.report.fired);
    assert!(!h.report.init_seen);
}

#[test]
fn the_hedge_leaves_the_plain_turn_alone() {
    // An unhedged turn goes through the split `run_line` too: the same fake, the same answer.
    let f = echo_fake();
    let mut p = up(&f, &f.cfg());
    let (out, text) = run(&mut p, "go");
    let TurnOutcome::Done(r) = out else {
        panic!("{out:?}")
    };
    assert_eq!(text, "click @1\n");
    assert!(r.result.ok && r.first_delta.is_some());
}

// ---------------------------------------------------------------------------------------------------
// A side whose turn ends in an ERROR result or an EOF without having said any text
// has not answered anything: once the hedge fired it does not win the race, it is `lost(side)` and the
// other side carries on (both ways round). An error that follows text from that side is the winner's own
// result and stays. Before the hedge fired nothing changes: the primary's error result is the turn's.
// ---------------------------------------------------------------------------------------------------

const FAILED: &str = r#"{"type":"result","subtype":"success","is_error":true,"result":"boom"}"#;

fn fail_now() -> String {
    format!("  printf '%s\\n' '{FAILED}'")
}

#[test]
fn a_spare_that_fails_with_an_error_result_does_not_win_the_race() {
    let fp = recording_slow(&format!("  sleep 1\n{}", answer()));
    let fs = recording_spare(&fail_now());
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let h = hedge(&mut primary, spare, 200, &AtomicBool::new(false));
    let TurnOutcome::Done(r) = &h.outcome else {
        panic!("{:?}", h.outcome)
    };
    assert!(r.result.ok, "the primary's answer is the turn's: {r:?}");
    assert_eq!(h.text, "click @1\n");
    assert!(h.report.fired);
    assert_eq!(h.report.winner, Side::Primary);
    assert!(h.report.spare.is_none());
    assert!(primary.is_alive(), "the primary stays warm");
}

#[test]
fn a_spare_that_dies_without_text_does_not_win_either() {
    let fp = recording_slow(&format!("  sleep 1\n{}", answer()));
    let fs = recording_spare("  exit 3");
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let h = hedge(&mut primary, spare, 200, &AtomicBool::new(false));
    let TurnOutcome::Done(r) = &h.outcome else {
        panic!("{:?}", h.outcome)
    };
    assert!(r.result.ok, "{r:?}");
    assert_eq!(h.text, "click @1\n");
    assert_eq!(h.report.winner, Side::Primary);
    assert!(h.report.spare.is_none());
}

#[test]
fn a_primary_that_fails_with_an_error_result_after_the_hedge_fired_leaves_the_turn_to_the_spare() {
    let fp = recording_slow(&format!("  sleep 0.6\n{}", fail_now()));
    let fs = recording_spare(&format!("  sleep 1.2\n{}", answer()));
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let h = hedge(&mut primary, spare, 200, &AtomicBool::new(false));
    let TurnOutcome::Done(r) = &h.outcome else {
        panic!("{:?}", h.outcome)
    };
    assert!(
        r.result.ok,
        "the spare's answer is the turn's, not the primary's error: {r:?}"
    );
    assert_eq!(h.text, "click @1\n");
    assert!(h.report.fired);
    assert_eq!(h.report.winner, Side::Spare);
    assert!(h.report.spare.is_some());
}

#[test]
fn an_error_result_before_the_hedge_fired_is_the_turns_result() {
    let fp = recording_slow(&fail_now());
    let fs = recording_spare(&answer());
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let spare_pid = spare.pid();
    let h = hedge(&mut primary, spare, 5_000, &AtomicBool::new(false));
    let TurnOutcome::Done(r) = &h.outcome else {
        panic!("{:?}", h.outcome)
    };
    assert!(!r.result.ok, "{r:?}");
    assert!(!h.report.fired);
    assert_eq!(h.spare_calls, 0);
    assert!(alive(spare_pid), "the spare was never woken");
}

#[test]
fn an_error_that_follows_the_sides_own_text_is_still_its_result() {
    // The primary woke up late (after the hedge fired), said something and then failed: it won on its
    // text, so the failure is the turn's.
    let fp = recording_slow(&format!(
        "  sleep 0.6\n  printf '%s\\n' '{DELTA}'\n{}",
        fail_now()
    ));
    let fs = recording_spare("  sleep 30");
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let h = hedge(&mut primary, spare, 200, &AtomicBool::new(false));
    let TurnOutcome::Done(r) = &h.outcome else {
        panic!("{:?}", h.outcome)
    };
    assert!(!r.result.ok, "{r:?}");
    assert_eq!(h.text, "click @1\n");
    assert!(h.report.fired);
    assert_eq!(h.report.winner, Side::Primary);
}

#[test]
fn when_both_sides_fail_the_turn_ends_and_does_not_hang() {
    let fp = recording_slow(&format!("  sleep 0.5\n{}", fail_now()));
    let fs = recording_spare(&format!("  sleep 0.9\n{}", fail_now()));
    let mut primary = up(&fp, &patient(&fp));
    let spare = up(&fs, &patient(&fs));
    let spare_pid = spare.pid();
    let h = hedge(&mut primary, spare, 200, &AtomicBool::new(false));
    assert!(h.report.fired);
    match &h.outcome {
        TurnOutcome::Done(r) => assert!(!r.result.ok, "{r:?}"),
        TurnOutcome::Eof { .. } => {}
        other => panic!("{other:?}"),
    }
    assert!(h.elapsed < Duration::from_secs(8), "{:?}", h.elapsed);
    // The primary's failure (0.5 s) did not end the turn: it waited for the spare's (0.9 s) before giving up.
    assert!(
        h.elapsed >= Duration::from_millis(850),
        "the first failure ended the turn: {:?}",
        h.elapsed
    );
    assert!(
        wait_for(|| !alive(spare_pid), 2000),
        "nothing is left running"
    );
}

/// What the Mac's environment says may be anybody's: another address for the requests, a key that is billed
/// elsewhere, code for node to load first.
#[test]
fn the_planner_inherits_only_what_it_needs() {
    let stray = [
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "NODE_OPTIONS",
        "ATLAS_STRAY",
    ];
    for name in stray {
        std::env::set_var(name, "stray");
    }
    let f = echo_fake();
    let p = up(&f, &f.cfg());
    let env = f.read("env");
    drop(p);
    for name in stray {
        std::env::remove_var(name);
    }
    assert!(!env.contains("=stray"), "{env}");
    assert!(env.contains("HOME=") && env.contains("PATH="), "{env}");
    assert!(env.contains("MAX_THINKING_TOKENS=0"), "{env}");
}

#[test]
fn pictures_that_a_crash_left_behind_are_deleted_at_the_start() {
    let base = tempfile::tempdir().unwrap();
    let left = base.path().join("run.0123");
    std::fs::create_dir(&left).unwrap();
    std::fs::write(left.join("screen.jpg"), "picture").unwrap();
    std::fs::write(base.path().join("other"), "not ours").unwrap();
    super::process::sweep(base.path());
    assert!(!left.exists());
    assert!(base.path().join("other").exists());
    super::process::sweep(&base.path().join("not there"));
}

// ---- a model that thinks before its first word is working, not hung (Sonnet 5.6 thinks at every effort,
// and may think for longer than 8 s before it writes any text)

/// Thinks for `beats` x 0.2 s, one event each, then answers.
fn thinks_then_answers(beats: u32) -> String {
    let start = r#"{"type":"stream_event","event":{"type":"message_start","message":{}}}"#;
    let think = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}}"#;
    format!(
        "printf '%s\\n' '{start}'\n  i=0\n  while [ $i -lt {beats} ]; do sleep 0.2; printf '%s\\n' '{think}'; i=$((i+1)); done\n{}",
        answer()
    )
}

#[test]
fn a_thinking_model_is_not_timed_out_while_it_thinks() {
    for hedged in [false, true] {
        let f = recording_slow(&thinks_then_answers(10));
        let mut cfg = f.cfg();
        cfg.first_delta_timeout = ms(1_000);
        let mut p = up(&f, &cfg);
        let never = AtomicBool::new(false);
        let outcome = if hedged {
            let mut text = String::new();
            read_turn_hedged(
                &mut p,
                &mut || None,
                user_message("go"),
                ms(100),
                &never,
                &mut |t| text.push_str(t),
            )
            .0
        } else {
            run(&mut p, "go").0
        };
        assert!(
            matches!(&outcome, TurnOutcome::Done(r) if r.result.ok),
            "hedged={hedged}: {outcome:?}"
        );
    }
}

#[test]
fn a_model_that_thinks_for_ever_is_ended_by_the_turn_timeout() {
    for hedged in [false, true] {
        let f = recording_slow(&thinks_then_answers(200));
        let mut cfg = f.cfg();
        cfg.first_delta_timeout = ms(1_000);
        cfg.turn_timeout = ms(2_000);
        let mut p = up(&f, &cfg);
        let never = AtomicBool::new(false);
        let t = Instant::now();
        let outcome = if hedged {
            read_turn_hedged(
                &mut p,
                &mut || None,
                user_message("go"),
                ms(100),
                &never,
                &mut |_| {},
            )
            .0
        } else {
            run(&mut p, "go").0
        };
        assert!(
            matches!(outcome, TurnOutcome::TimedOut { first_delta: false }),
            "hedged={hedged}: {outcome:?}"
        );
        let took = t.elapsed();
        assert!(
            took >= ms(1_900) && took < ms(8_000),
            "hedged={hedged}: {took:?}"
        );
    }
}
