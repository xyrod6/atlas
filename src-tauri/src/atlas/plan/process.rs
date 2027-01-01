//! The planner process: one warm `claude -p` in stream-json mode. Unix only (process groups).
//! `process_tests.rs` is the spec; it runs a fake `claude` script, never the real one.
//!
//! # Contract
//! - `argv(model, effort, system_prompt)` is exactly the plan's section 4 argv; the turn message goes
//!   on stdin as one stream-json user line (`stream_json::user_message`) and never on argv.
//! - The child runs in a fresh `run.<uuid>` directory (mode 0700) under `ProcessConfig::run_base`
//!   (production: `$HOME/.cache/atlas-planner`, itself 0700), removed when the process is dropped.
//!   Claude reads `CLAUDE.md` from every ancestor of its cwd, so the base must be a directory nobody
//!   else can write to: never `/tmp`.
//!   At the default `low` effort, `MAX_THINKING_TOKENS=0` is set, and `CLAUDE_CODE_EXTRA_BODY` =
//!   `thinking_off_body(model)` unless the config's `thinking_refused` is set (a result refusing that
//!   body sets it; see `ProcessConfig`). Higher efforts leave thinking at the chosen level.
//! - The child leads its own process group (`process_group(0)`). `kill` (and `Drop`, and
//!   `Killer::kill` from any thread, and `kill_all` for every live planner) sends SIGKILL to the whole
//!   group, so a helper the planner forked dies with it, then reaps the child. Registered groups are
//!   forgotten the moment they are killed, so a recycled pid is never signalled.
//! - Orphans: a SIGKILL of Atlas runs no `Drop`. Every process has a watchdog, a tiny `/bin/sh` in
//!   the planner's own group that polls Atlas' pid once a second and kills the group when Atlas is
//!   gone (it can outlive neither the group nor, by design, Atlas). `claude` also exits at stdin EOF,
//!   which the closed pipe delivers; the watchdog covers a planner stuck mid-turn.
//! - `run_turn` writes the message, then decodes stdout until the `result` event. Text deltas (or, with
//!   no partial messages, the assistant text, or the result text) go to `on_text` as they arrive,
//!   and `MESSAGE_END` (an empty chunk) when the model's message is complete, before the result.
//!   `cancel` is polled every 20 ms: set, the process is killed and the outcome is `Cancelled`. No
//!   text and no sign of thinking for `first_delta_timeout`, or no result within `turn_timeout`: the process
//!   is killed, `TimedOut`. stdout closing early is `Eof` (with the tail of stderr), after which the
//!   process is killed too. After a `Done` the process is idle and warm for the next turn of the task.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::programs;
use crate::support::private_dir;

use super::stream_json::{user_message, user_message_with_image, Decoder, Event, TurnResult};

/// How much of the end of stderr an `Eof` reports.
const STDERR_TAIL: usize = 2000;
/// Poll period of `run_turn` (cancel latency).
const POLL: Duration = Duration::from_millis(20);
/// How long an `Eof` waits for the stderr reader to drain what the dead process wrote.
const STDERR_GRACE: Duration = Duration::from_millis(300);

/// What `on_text` gets when the model's message is complete, before the `result` event: an empty chunk
/// (never a real delta, empty deltas are dropped). The port flushes its line parser on it, so an unterminated
/// last line is acted on at once. It may arrive more than once per turn (block stop, message delta and stop).
pub const MESSAGE_END: &str = "";

/// The request-body override that turns thinking off for `model`, set as `CLAUDE_CODE_EXTRA_BODY`.
///
/// Each model takes its own value (measured): Haiku 5.5 `disabled`, Sonnet 5.5
/// `between_tools`; for them neither `MAX_THINKING_TOKENS=0` nor `--effort low` stops the thinking.
/// Sonnet 5.6 and Opus 5.6, which the `sonnet` and `opus` aliases mean now, refuse both values with a
/// 400 and hardly think at `--effort low`, so they get no override (`None`).
pub fn thinking_off_body(model: &str) -> Option<&'static str> {
    match model {
        "claude-sonnet-5-5" => Some(r#"{"thinking":{"type":"between_tools"}}"#),
        "haiku" | "claude-haiku-5-5" => Some(r#"{"thinking":{"type":"disabled"}}"#),
        _ => None,
    }
}

/// Whether `r` is the API refusing the thinking-off body (a 400 about `thinking.type`). The CLI reports it
/// as a result with `is_error` and the API message as its text.
pub fn thinking_body_rejected(r: &TurnResult) -> bool {
    let says = |s: &str| s.contains("thinking.type") && s.contains("400");
    !r.ok && (says(&r.text) || r.error.as_deref().is_some_and(says))
}

/// The argv of the planner process, without the program.
///
/// The default effort is `low`, the lowest level the CLI accepts (low, medium, high, xhigh, max),
/// because speed counts more here than depth. The default model is `sonnet`.
/// `--fallback-model haiku` only for a model with no thinking-off body: the fallback reuses the
/// environment, and Haiku refuses Sonnet 5.5's body.
pub fn argv(model: &str, effort: &str, system_prompt: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--verbose",
        "--model",
        model,
        "--effort",
        effort,
        "--system-prompt",
        system_prompt,
        "--tools",
        "",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--setting-sources",
        "",
        "--disable-slash-commands",
    ]
    .iter()
    .map(|a| a.to_string())
    .collect();
    if thinking_off_body(model).is_none() {
        args.extend(["--fallback-model".to_string(), "haiku".to_string()]);
    }
    args
}

#[derive(Clone, Debug)]
pub struct ProcessConfig {
    /// A full path, or `claude`: the user's own (`programs::find`).
    pub program: PathBuf,
    pub model: String,
    /// Reasoning effort passed to `--effort`; `low` also applies the thinking-off workaround.
    pub effort: String,
    pub system_prompt: String,
    /// Where the per-process `run.<uuid>` directories are made.
    pub run_base: PathBuf,
    /// Silence this long before the first text fails the turn: neither text nor thinking (`Event::Alive`).
    pub first_delta_timeout: Duration,
    pub turn_timeout: Duration,
    /// Seconds between the watchdog's looks at Atlas' pid (a `sleep` argument).
    pub watchdog_interval: String,
    pub watchdog: bool,
    /// Set once a planner of this config saw the API refuse the thinking-off body (an alias moved to a
    /// model that takes another value). Shared by every clone of the config: later processes start
    /// without the body, and a process still carrying it counts as dead (`is_alive`), so the warm spare
    /// and a pending speculation are not reused. A wrong value costs one failed turn.
    pub thinking_refused: Arc<AtomicBool>,
}

impl ProcessConfig {
    pub fn new(system_prompt: String) -> ProcessConfig {
        ProcessConfig {
            program: PathBuf::from("claude"),
            model: "sonnet".to_string(),
            effort: "low".to_string(),
            system_prompt,
            run_base: default_run_base(),
            first_delta_timeout: Duration::from_secs(8),
            turn_timeout: Duration::from_secs(60),
            watchdog_interval: "1".to_string(),
            watchdog: true,
            thinking_refused: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// `$HOME/.cache/atlas-planner`. Without `HOME` there is no safe place: the path is relative, so
/// `spawn` fails when it cannot create it, and never falls back to a shared temp dir.
pub fn default_run_base() -> PathBuf {
    std::env::var_os("HOME").map_or_else(
        || PathBuf::from("no-home/.cache/atlas-planner"),
        |h| PathBuf::from(h).join(".cache/atlas-planner"),
    )
}

// ---------------------------------------------------------------------------------------
// Registry and killing
// ---------------------------------------------------------------------------------------

/// Process groups of the live planners.
static LIVE: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn live() -> MutexGuard<'static, Vec<i32>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A planner group is registered (tests).
pub fn is_registered(pgid: i32) -> bool {
    live().contains(&pgid)
}

fn kill_group(pgid: i32) {
    if pgid > 1 {
        // SAFETY: plain signal to a process group this module created and has not yet reaped, so the
        // id cannot belong to anything else.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

/// SIGKILL every live planner's group (Cancel, shutdown, exit hooks).
pub fn kill_all() {
    let groups: Vec<i32> = live().clone();
    for g in groups {
        kill_group(g);
    }
}

/// Kills a planner's group from any thread; a no-op once the process was killed.
#[derive(Clone, Debug)]
pub struct Killer {
    pgid: i32,
    done: Arc<AtomicBool>,
}

impl Killer {
    pub fn kill(&self) {
        if !self.done.swap(true, Ordering::SeqCst) {
            // Forgotten before the signal: nothing may signal this group after its pid can be reused.
            live().retain(|g| *g != self.pgid);
            kill_group(self.pgid);
        }
    }
}

/// Registers `child`, the leader of a process group of its own (`process_group(0)`), so that it dies with Atlas.
pub(super) fn adopt(child: &Child) -> Killer {
    let pgid = child.id() as i32;
    live().push(pgid);
    Killer {
        pgid,
        done: Arc::new(AtomicBool::new(false)),
    }
}

// ---------------------------------------------------------------------------------------
// Watchdog
// ---------------------------------------------------------------------------------------

const WATCHDOG_SCRIPT: &str =
    r#"while kill -0 "$1" 2>/dev/null; do sleep "$3"; done; kill -KILL -- "-$2" 2>/dev/null"#;

/// A `/bin/sh` that joins process group `pgid`, waits until `parent_pid` is gone, then kills the group.
/// The group must exist (its leader was spawned): it keeps the group id from being reused while the
/// watchdog sleeps.
pub fn spawn_watchdog(parent_pid: u32, pgid: i32, interval: &str) -> std::io::Result<Child> {
    Command::new("/bin/sh")
        .args([
            "-c",
            WATCHDOG_SCRIPT,
            "sh",
            &parent_pid.to_string(),
            &pgid.to_string(),
            interval,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(pgid)
        .spawn()
}

// ---------------------------------------------------------------------------------------
// Run dir
// ---------------------------------------------------------------------------------------

/// A fresh folder for one process, deleted with it.
pub(super) struct RunDir(PathBuf);

/// Deletes the folders in `base` that a crash left behind. Only at the start, before any planner runs.
pub fn sweep(base: &Path) {
    for e in std::fs::read_dir(base).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with("run.") {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

impl RunDir {
    pub(super) fn path(&self) -> &Path {
        &self.0
    }

    pub(super) fn create(base: &Path) -> Result<RunDir, String> {
        use std::os::unix::fs::DirBuilderExt;
        private_dir(base).map_err(|e| {
            format!(
                "could not prepare the planner run directory {}: {e}",
                base.display()
            )
        })?;
        let path = base.join(format!("run.{}", uuid::Uuid::new_v4().simple()));
        // `create` (not `create_dir_all`) fails if the name exists: a planted directory is never reused.
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| format!("could not create the planner run directory: {e}"))?;
        Ok(RunDir(path))
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------------------
// The process
// ---------------------------------------------------------------------------------------

enum Msg {
    Event(Event),
    Eof,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TurnReport {
    pub result: TurnResult,
    /// Write of the message to the first text.
    pub first_delta: Option<Duration>,
    /// Write of the message to the result.
    pub total: Duration,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TurnOutcome {
    /// The turn ended; `result.ok` says whether it succeeded.
    Done(TurnReport),
    Cancelled,
    /// `first_delta` is true when text had started.
    TimedOut {
        first_delta: bool,
    },
    /// stdout closed before the result.
    Eof {
        stderr: String,
    },
    WriteFailed,
}

pub struct PlannerProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Msg>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_done: Arc<AtomicBool>,
    killer: Killer,
    dog: Option<Child>,
    first_delta_timeout: Duration,
    turn_timeout: Duration,
    /// Write of the last turn's message to claude's `init` event (it acknowledged the message);
    /// `None` while no `init` came. A diagnostic: it tells a claude that never woke from a model that
    /// stayed silent.
    init_after: Option<Duration>,
    /// When the last turn's message was written to claude's stdin (the base of `first_delta`).
    wrote_at: Option<Instant>,
    /// Text (a delta, an assistant message or the result's own text) has come in the current turn.
    streamed: bool,
    /// Events one stream event expands to (`poll` gives one at a time).
    queued: VecDeque<Polled>,
    /// The model's last sign of work on this turn that was no text (`Event::Alive`).
    alive_at: Option<Instant>,
    /// The thinking-off body went into this process's environment.
    thinking_body: bool,
    /// `ProcessConfig::thinking_refused` of the config it was spawned from.
    thinking_refused: Arc<AtomicBool>,
    // Last: removed after the process is gone.
    _run_dir: RunDir,
}

/// One event of a turn, as `PlannerProcess::poll` hands it out.
#[derive(Clone, Debug, PartialEq)]
pub enum Polled {
    /// Text of the answer (never empty from a real delta; an empty one still counts as "text came").
    Text(String),
    /// The model's message is complete (`MESSAGE_END` for `on_text`).
    MessageEnd,
    /// claude acknowledged the message.
    Init,
    Result(TurnResult),
    /// stdout closed before the result.
    Eof,
    /// Nothing came within the wait.
    Idle,
}

/// Why `program` could not be started, in words for the user ("claude not found").
fn spawn_error(program: &Path, e: &std::io::Error) -> String {
    let name = program
        .file_name()
        .unwrap_or(program.as_os_str())
        .to_string_lossy();
    if e.kind() == std::io::ErrorKind::NotFound {
        format!("{name} not found")
    } else {
        format!("{name} did not start: {e}")
    }
}

/// A bare name is the user's own program of that name (`programs::find`), never the first one on a `PATH`.
fn resolve(program: &Path) -> Result<PathBuf, String> {
    if program.components().count() > 1 {
        return Ok(program.to_path_buf());
    }
    let name = program.to_string_lossy();
    programs::find(&name).ok_or_else(|| format!("{name} not found"))
}

impl PlannerProcess {
    pub fn spawn(cfg: &ProcessConfig) -> Result<PlannerProcess, String> {
        let run_dir = RunDir::create(&cfg.run_base)?;
        let program = resolve(&cfg.program)?;
        let mut cmd = programs::command(&program);
        cmd.args(argv(&cfg.model, &cfg.effort, &cfg.system_prompt))
            .current_dir(&run_dir.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // At low effort a planner picks one line per step: extended thinking only adds silent seconds
        // that the first-text watchdog counts as a stall (live E2E "took too long" on
        // "Clip"). Higher efforts are the user asking to spend that time thinking.
        let low_effort = cfg.effort == "low";
        if low_effort {
            cmd.env("MAX_THINKING_TOKENS", "0");
        }
        let thinking_body = match thinking_off_body(&cfg.model) {
            Some(body) if low_effort && !cfg.thinking_refused.load(Ordering::SeqCst) => {
                cmd.env("CLAUDE_CODE_EXTRA_BODY", body);
                true
            }
            _ => false,
        };
        cmd.process_group(0);
        let mut child = programs::disclaimed(cmd)
            .and_then(|mut c| c.spawn())
            .map_err(|e| spawn_error(&cfg.program, &e))?;
        let pgid = child.id() as i32;
        crate::atlas::logfile::line(&format!(
            "[atlas-planner] started pid={pgid} model={} effort={} thinking_off={}",
            cfg.model,
            cfg.effort,
            u8::from(thinking_body)
        ));
        let killer = adopt(&child);

        let stdin = child.stdin.take();
        let mut out = child.stdout.take().expect("stdout was piped");
        let mut err = child.stderr.take().expect("stderr was piped");
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new()
            .name("atlas-planner-out".into())
            .spawn(move || {
                let mut decoder = Decoder::new();
                let mut buf = [0u8; 8192];
                loop {
                    match out.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            for e in decoder.feed(&buf[..n]) {
                                if tx.send(Msg::Event(e)).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
                for e in decoder.finish() {
                    let _ = tx.send(Msg::Event(e));
                }
                let _ = tx.send(Msg::Eof);
            });
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let stderr_done = Arc::new(AtomicBool::new(false));
        let spawned_err = {
            let (stderr, stderr_done) = (stderr.clone(), stderr_done.clone());
            std::thread::Builder::new()
                .name("atlas-planner-err".into())
                .spawn(move || {
                    let mut buf = [0u8; 4096];
                    // Bounded: a chatty child cannot grow this beyond its last `STDERR_TAIL` bytes.
                    while let Ok(n) = err.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        let mut tail = stderr.lock().unwrap_or_else(|e| e.into_inner());
                        tail.extend_from_slice(&buf[..n]);
                        if tail.len() > STDERR_TAIL {
                            let cut = tail.len() - STDERR_TAIL;
                            tail.drain(..cut);
                        }
                    }
                    stderr_done.store(true, Ordering::SeqCst);
                })
        };
        let dog = if cfg.watchdog {
            match spawn_watchdog(std::process::id(), pgid, &cfg.watchdog_interval) {
                Ok(d) => Some(d),
                Err(e) => {
                    crate::atlas::logfile::line(&format!(
                        "[atlas-planner] no watchdog for the planner process: {e}"
                    ));
                    None
                }
            }
        } else {
            None
        };
        let mut p = PlannerProcess {
            child,
            stdin,
            rx,
            stderr,
            stderr_done,
            killer,
            dog,
            first_delta_timeout: cfg.first_delta_timeout,
            turn_timeout: cfg.turn_timeout,
            init_after: None,
            wrote_at: None,
            alive_at: None,
            streamed: false,
            queued: VecDeque::new(),
            thinking_body,
            thinking_refused: Arc::clone(&cfg.thinking_refused),
            _run_dir: run_dir,
        };
        if let Err(e) = spawned.and(spawned_err) {
            p.kill();
            return Err(format!("could not start the planner reader threads: {e}"));
        }
        Ok(p)
    }

    pub fn pid(&self) -> i32 {
        self.killer.pgid
    }

    pub fn watchdog_pid(&self) -> Option<u32> {
        self.dog.as_ref().map(Child::id)
    }

    pub fn killer(&self) -> Killer {
        self.killer.clone()
    }

    /// Running, and usable: a process carrying a thinking-off body the API has since refused would fail
    /// its turn, so it counts as dead (see `ProcessConfig::thinking_refused`).
    pub fn is_alive(&mut self) -> bool {
        let refused = self.thinking_body && self.thinking_refused.load(Ordering::SeqCst);
        !refused
            && !self.killer.done.load(Ordering::SeqCst)
            && matches!(self.child.try_wait(), Ok(None))
    }

    /// Close the child's stdin: `claude` finishes and exits at EOF.
    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// Kill the whole group and reap. Idempotent.
    pub fn kill(&mut self) {
        self.stdin = None;
        self.killer.kill();
        let _ = self.child.wait();
        if let Some(d) = self.dog.as_mut() {
            let _ = d.wait();
        }
    }

    /// How long after the last turn's message claude's `init` event came, if it did.
    pub fn init_after(&self) -> Option<Duration> {
        self.init_after
    }

    /// When the last turn's message was written to stdin; `None` before the first turn.
    pub fn wrote_at(&self) -> Option<Instant> {
        self.wrote_at
    }

    /// What claude wrote to stderr (its last `STDERR_TAIL` bytes), once the pipe has drained or
    /// `STDERR_GRACE` passed.
    pub fn stderr_tail(&self) -> String {
        let end = Instant::now() + STDERR_GRACE;
        while !self.stderr_done.load(Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        let tail = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
        String::from_utf8_lossy(&tail).trim().to_string()
    }

    /// One turn: write `msg`, stream the answer's text to `on_text`, return how it ended.
    pub fn run_turn(
        &mut self,
        msg: &str,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> TurnOutcome {
        self.run_line(user_message(msg), cancel, on_text)
    }

    /// `run_turn` with the screenshot as an image block in front of the text.
    pub fn run_turn_image(
        &mut self,
        msg: &str,
        jpeg: &[u8],
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> TurnOutcome {
        self.run_line(user_message_with_image(msg, jpeg), cancel, on_text)
    }

    /// Write one stream-json line (a turn's message). `Err` is what `run_turn` returns for a failed
    /// write: `Eof` when the process is already gone (with its stderr), else `WriteFailed`; the
    /// process is killed either way.
    pub fn send_line(&mut self, line: String) -> Result<(), TurnOutcome> {
        let wrote = match self.stdin.as_mut() {
            Some(w) => w.write_all(line.as_bytes()).and_then(|()| w.flush()),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        };
        if wrote.is_err() {
            // A dead process leaves its reason on stdout/stderr: report it as an EOF when it is gone.
            if !self.is_alive() {
                return Err(self.eof_outcome());
            }
            self.kill();
            return Err(TurnOutcome::WriteFailed);
        }
        self.wrote_at = Some(Instant::now());
        self.init_after = None;
        self.alive_at = None;
        self.streamed = false;
        self.queued.clear();
        Ok(())
    }

    /// Silent for too long before the first text: the model neither started nor is it thinking. `start` is
    /// when the message was written. A model that thinks is only bounded by `turn_timeout`.
    fn hung(&self, start: Instant) -> bool {
        self.alive_at.unwrap_or(start).elapsed() > self.first_delta_timeout
    }

    /// The next event is the failed result whose error text `poll` just handed out as text.
    fn failed_result_next(&self) -> bool {
        matches!(self.queued.front(), Some(Polled::Result(r)) if !r.ok)
    }

    /// The process's stream ended: its stderr tail, and it is killed too.
    fn eof_outcome(&mut self) -> TurnOutcome {
        let stderr = self.stderr_tail();
        self.kill();
        TurnOutcome::Eof { stderr }
    }

    /// The next event of the turn sent by `send_line`, waiting at most `wait` for it. Nothing is
    /// killed here: timeouts, cancels and what to do with an `Eof` are the caller's.
    pub fn poll(&mut self, wait: Duration) -> Polled {
        if let Some(p) = self.queued.pop_front() {
            return p;
        }
        match self.rx.recv_timeout(wait) {
            Ok(Msg::Event(Event::TextDelta(t))) => {
                self.streamed = true;
                Polled::Text(t)
            }
            Ok(Msg::Event(Event::Assistant(t))) => {
                // The deltas already delivered this text.
                if self.streamed {
                    Polled::MessageEnd
                } else {
                    self.streamed = true;
                    self.queued.push_back(Polled::MessageEnd);
                    Polled::Text(t)
                }
            }
            Ok(Msg::Event(Event::MessageEnd)) => Polled::MessageEnd,
            Ok(Msg::Event(Event::Alive)) => {
                self.alive_at = Some(Instant::now());
                Polled::Idle
            }
            Ok(Msg::Event(Event::Result(result))) => {
                // Turn state for the caller's later choices (which process to reuse, what to spawn);
                // nothing is killed here.
                if self.thinking_body
                    && thinking_body_rejected(&result)
                    && !self.thinking_refused.swap(true, Ordering::SeqCst)
                {
                    crate::atlas::logfile::line(
                        "[atlas-planner] thinking-off body refused by the API; later planners go without it",
                    );
                }
                if !self.streamed && !result.text.is_empty() {
                    self.streamed = true;
                    let text = result.text.clone();
                    self.queued.push_back(Polled::Result(result));
                    Polled::Text(text)
                } else {
                    Polled::Result(result)
                }
            }
            Ok(Msg::Event(Event::Init)) => {
                if let Some(at) = self.wrote_at {
                    self.init_after.get_or_insert(at.elapsed());
                }
                Polled::Init
            }
            Ok(Msg::Eof) | Err(RecvTimeoutError::Disconnected) => Polled::Eof,
            Err(RecvTimeoutError::Timeout) => Polled::Idle,
        }
    }

    fn run_line(
        &mut self,
        line: String,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> TurnOutcome {
        if let Err(outcome) = self.send_line(line) {
            return outcome;
        }
        self.read_turn(cancel, on_text)
    }

    /// Read the turn whose message `send_line` already wrote (a speculative start writes it
    /// ahead of the turn that adopts the process). The events that came meanwhile are still queued, so
    /// they arrive first; the timeouts run from the write. Otherwise exactly the tail of `run_turn`.
    pub fn read_turn(&mut self, cancel: &AtomicBool, on_text: &mut dyn FnMut(&str)) -> TurnOutcome {
        let start = self.wrote_at.unwrap_or_else(Instant::now);
        let mut first_delta: Option<Duration> = None;
        loop {
            if cancel.load(Ordering::SeqCst) {
                self.kill();
                return TurnOutcome::Cancelled;
            }
            let elapsed = start.elapsed();
            if first_delta.is_none() && self.hung(start) {
                self.kill();
                return TurnOutcome::TimedOut { first_delta: false };
            }
            if elapsed > self.turn_timeout {
                self.kill();
                return TurnOutcome::TimedOut {
                    first_delta: first_delta.is_some(),
                };
            }
            match self.poll(POLL) {
                Polled::Text(t) => {
                    first_delta.get_or_insert(start.elapsed());
                    // An empty chunk is the message-end marker: a delta must never look like it.
                    if !t.is_empty() {
                        on_text(&t);
                    }
                }
                Polled::MessageEnd => on_text(MESSAGE_END),
                Polled::Result(result) => {
                    return TurnOutcome::Done(TurnReport {
                        result,
                        first_delta,
                        total: start.elapsed(),
                    });
                }
                Polled::Eof => return self.eof_outcome(),
                Polled::Init | Polled::Idle => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// The time-to-first-token hedge
// ---------------------------------------------------------------------------------------

/// Which of the two processes of a hedged turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Primary,
    Spare,
}

impl Side {
    fn other(self) -> Side {
        match self {
            Side::Primary => Side::Spare,
            Side::Spare => Side::Primary,
        }
    }
}

/// The pure core of the hedge: when to wake the spare, and who is out when one side has text or dies.
pub struct HedgeRace {
    after: Duration,
    fired: bool,
    winner: Option<Side>,
    lost: Option<Side>,
}

impl HedgeRace {
    pub fn new(after: Duration) -> HedgeRace {
        HedgeRace {
            after,
            fired: false,
            winner: None,
            lost: None,
        }
    }

    /// The spare should be sent the message now: nobody has won, it has not been sent, hedging is on
    /// (`after` is not zero) and the primary has been quiet for `after`.
    pub fn due(&self, elapsed: Duration) -> bool {
        self.winner.is_none() && !self.fired && !self.after.is_zero() && elapsed >= self.after
    }

    /// The spare got the message.
    pub fn fired(&mut self) {
        self.fired = true;
    }

    /// `side` has text. The first call decides the race; the side to kill is returned (`None` when no
    /// spare is running, and on every later call).
    pub fn first_text(&mut self, side: Side) -> Option<Side> {
        if self.winner.is_some() {
            return None;
        }
        self.winner = Some(side);
        self.fired.then(|| side.other())
    }

    /// `side` ended without a result. The side that carries on the turn: only while the race is open,
    /// the spare is running and the other side has not died already.
    pub fn lost(&mut self, side: Side) -> Option<Side> {
        if !self.fired || self.winner.is_some() || self.lost.is_some() {
            return None;
        }
        self.lost = Some(side);
        Some(side.other())
    }
}

/// What a hedged turn did besides its outcome.
pub struct HedgeReport {
    /// The spare was sent the message.
    pub fired: bool,
    pub winner: Side,
    /// Write of the message to the moment the spare was sent it.
    pub fire_ms: Option<u64>,
    /// The primary's `init` had come by then.
    pub init_seen: bool,
    /// The spare process, when it took the turn (the caller makes it its process).
    pub spare: Option<PlannerProcess>,
}

/// Wait of one look at a side while the other is polled too.
const RACE_SLICE: Duration = Duration::from_millis(10);

/// The event that decided the race.
enum Got {
    Text(String),
    Result(TurnResult),
}

/// One turn on `primary`; once `after` has passed with no text, the spare (`spare_src`, asked at most
/// once, never when `after` is zero or text came first) is sent the same `line`. The first text wins:
/// the loser's process group is killed and only the winner's text reaches `on_text`. A `cancel` kills
/// both. A side that dies hands the turn to the other once the spare is running.
pub fn read_turn_hedged(
    primary: &mut PlannerProcess,
    spare_src: &mut dyn FnMut() -> Option<PlannerProcess>,
    line: String,
    after: Duration,
    cancel: &AtomicBool,
    on_text: &mut dyn FnMut(&str),
) -> (TurnOutcome, HedgeReport) {
    let mut report = HedgeReport {
        fired: false,
        winner: Side::Primary,
        fire_ms: None,
        init_seen: false,
        spare: None,
    };
    if let Err(outcome) = primary.send_line(line.clone()) {
        return (outcome, report);
    }
    let start = primary.wrote_at().unwrap_or_else(Instant::now);
    let mut race = HedgeRace::new(after);
    let mut spare: Option<PlannerProcess> = None;
    let mut spare_wrote: Option<Instant> = None;
    let mut asked = false;
    let mut primary_dead = false;

    let (side, got) = loop {
        if cancel.load(Ordering::SeqCst) {
            primary.kill();
            if let Some(s) = spare.as_mut() {
                s.kill();
            }
            return (TurnOutcome::Cancelled, report);
        }
        let elapsed = start.elapsed();
        if !asked && race.due(elapsed) {
            asked = true;
            if let Some(mut s) = spare_src() {
                // A failed write killed it; the primary goes on alone.
                if s.send_line(line.clone()).is_ok() {
                    spare_wrote = s.wrote_at();
                    race.fired();
                    report.fired = true;
                    report.fire_ms = Some(elapsed.as_millis() as u64);
                    report.init_seen = primary.init_after().is_some();
                    spare = Some(s);
                }
            }
        }
        // The turn waits as long as one of the two is at work; a spare that has shown nothing yet does not
        // make it wait longer.
        let hung = match (primary_dead, spare.as_ref()) {
            (true, Some(s)) => s.hung(spare_wrote.unwrap_or(start)),
            (false, Some(s)) if s.alive_at.is_some() => primary.hung(start) && s.hung(start),
            _ => primary.hung(start),
        };
        let base = if primary_dead {
            spare_wrote.unwrap_or(start)
        } else {
            start
        };
        if hung || base.elapsed() > primary.turn_timeout {
            primary.kill();
            if let Some(s) = spare.as_mut() {
                s.kill();
            }
            return (TurnOutcome::TimedOut { first_delta: false }, report);
        }
        let wait = if spare.is_some() { RACE_SLICE } else { POLL };
        // The primary is looked at first: a tie within one pass goes to it.
        let seen = [
            (Side::Primary, (!primary_dead).then(|| primary.poll(wait))),
            (Side::Spare, spare.as_mut().map(|s| s.poll(wait))),
        ];
        let mut decided = None;
        for (side, mut ev) in seen {
            // Once the hedge is out, the text of a FAILED result (its error message, which `poll` hands
            // out as text when no delta came) is not an answer: skip to the failure itself.
            if report.fired && matches!(&ev, Some(Polled::Text(t)) if !t.is_empty()) {
                let proc = match side {
                    Side::Primary => Some(&mut *primary),
                    Side::Spare => spare.as_mut(),
                };
                if let Some(p) = proc.filter(|p| p.failed_result_next()) {
                    ev = Some(p.poll(Duration::ZERO));
                }
            }
            match ev {
                Some(Polled::Text(t)) if !t.is_empty() => {
                    decided = Some((side, Got::Text(t)));
                    break;
                }
                // A side that failed without a word has answered nothing: like an EOF it is out of the
                // race and the other side carries on. Before the hedge fired, or when the other side is
                // already out, the failure is the turn's.
                Some(Polled::Result(r)) if !r.ok && report.fired => {
                    if race.lost(side).is_some() {
                        match side {
                            Side::Primary => {
                                primary.kill();
                                primary_dead = true;
                            }
                            Side::Spare => {
                                if let Some(mut s) = spare.take() {
                                    s.kill();
                                }
                            }
                        }
                    } else {
                        primary.kill();
                        if let Some(s) = spare.as_mut() {
                            s.kill();
                        }
                        let outcome = TurnOutcome::Done(TurnReport {
                            result: r,
                            first_delta: None,
                            total: start.elapsed(),
                        });
                        return (outcome, report);
                    }
                }
                Some(Polled::Result(r)) => {
                    decided = Some((side, Got::Result(r)));
                    break;
                }
                Some(Polled::Eof) => {
                    if race.lost(side).is_some() {
                        // The other side carries on.
                        match side {
                            Side::Primary => {
                                primary.kill();
                                primary_dead = true;
                            }
                            Side::Spare => {
                                if let Some(mut s) = spare.take() {
                                    s.kill();
                                }
                            }
                        }
                    } else {
                        let outcome = match side {
                            Side::Primary => primary.eof_outcome(),
                            Side::Spare => match spare.as_mut() {
                                Some(s) => s.eof_outcome(),
                                None => TurnOutcome::Eof {
                                    stderr: String::new(),
                                },
                            },
                        };
                        primary.kill();
                        if let Some(s) = spare.as_mut() {
                            s.kill();
                        }
                        return (outcome, report);
                    }
                }
                _ => {}
            }
        }
        if let Some(d) = decided {
            break d;
        }
    };

    report.winner = side;
    if let Some(loser) = race.first_text(side) {
        match loser {
            Side::Primary => primary.kill(),
            Side::Spare => {
                if let Some(mut s) = spare.take() {
                    s.kill();
                }
            }
        }
    }
    match side {
        Side::Primary => {
            let outcome = finish_turn(primary, start, got, cancel, on_text);
            (outcome, report)
        }
        Side::Spare => {
            let Some(mut s) = spare.take() else {
                return (
                    TurnOutcome::Eof {
                        stderr: String::new(),
                    },
                    report,
                );
            };
            let outcome = finish_turn(&mut s, spare_wrote.unwrap_or(start), got, cancel, on_text);
            report.spare = Some(s);
            (outcome, report)
        }
    }
}

/// The rest of a turn after `got` decided the race, on the winner alone (`wrote` is when its message
/// was written).
fn finish_turn(
    w: &mut PlannerProcess,
    wrote: Instant,
    got: Got,
    cancel: &AtomicBool,
    on_text: &mut dyn FnMut(&str),
) -> TurnOutcome {
    let first_delta = match got {
        Got::Text(t) => {
            on_text(&t);
            Some(wrote.elapsed())
        }
        Got::Result(result) => {
            return TurnOutcome::Done(TurnReport {
                result,
                first_delta: None,
                total: wrote.elapsed(),
            });
        }
    };
    loop {
        if cancel.load(Ordering::SeqCst) {
            w.kill();
            return TurnOutcome::Cancelled;
        }
        if wrote.elapsed() > w.turn_timeout {
            w.kill();
            return TurnOutcome::TimedOut { first_delta: true };
        }
        match w.poll(POLL) {
            Polled::Text(t) => {
                if !t.is_empty() {
                    on_text(&t);
                }
            }
            Polled::MessageEnd => on_text(MESSAGE_END),
            Polled::Result(result) => {
                return TurnOutcome::Done(TurnReport {
                    result,
                    first_delta,
                    total: wrote.elapsed(),
                });
            }
            Polled::Eof => return w.eof_outcome(),
            Polled::Init | Polled::Idle => {}
        }
    }
}

impl Drop for PlannerProcess {
    fn drop(&mut self) {
        self.kill();
    }
}
