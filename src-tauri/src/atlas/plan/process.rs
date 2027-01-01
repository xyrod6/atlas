//! The planner process: one warm `claude -p` in stream-json mode. The message goes on stdin, never argv.
//! Claude reads `CLAUDE.md` from every ancestor of its cwd, so the run base must be a directory nobody else
//! can write to, never `/tmp`.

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

const STDERR_TAIL: usize = 2000;
/// Cancel latency.
const POLL: Duration = Duration::from_millis(20);
const STDERR_GRACE: Duration = Duration::from_millis(300);

/// `on_text` gets it when the message is complete, possibly more than once, so that an unterminated last
/// line is acted on at once. Real deltas are never empty.
pub const MESSAGE_END: &str = "";

/// Measured: only this stops Haiku 5.5 and Sonnet 5.5 thinking, each with its own value. Sonnet 5.6 and
/// Opus 5.6 refuse both with a 400 and hardly think at low effort.
pub fn thinking_off_body(model: &str) -> Option<&'static str> {
    match model {
        "claude-sonnet-5-5" => Some(r#"{"thinking":{"type":"between_tools"}}"#),
        "haiku" | "claude-haiku-5-5" => Some(r#"{"thinking":{"type":"disabled"}}"#),
        _ => None,
    }
}

/// The CLI reports the API's 400 as a failed result with the message as its text.
pub fn thinking_body_rejected(r: &TurnResult) -> bool {
    let says = |s: &str| s.contains("thinking.type") && s.contains("400");
    !r.ok && (says(&r.text) || r.error.as_deref().is_some_and(says))
}

/// `--fallback-model haiku` only for a model with no thinking-off body: the fallback reuses the environment,
/// and Haiku refuses Sonnet 5.5's body.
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
    /// A full path, or `claude` for the user's own.
    pub program: PathBuf,
    pub model: String,
    /// `low` also applies the thinking-off body.
    pub effort: String,
    pub system_prompt: String,
    pub run_base: PathBuf,
    /// Neither text nor thinking for this long fails the turn.
    pub first_delta_timeout: Duration,
    pub turn_timeout: Duration,
    /// A `sleep` argument, in seconds.
    pub watchdog_interval: String,
    pub watchdog: bool,
    /// Set once the API refused the thinking-off body (an alias moved to another model). Shared by all clones:
    /// a process still carrying the body then counts as dead.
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

/// Without `HOME` there is no safe place: never fall back to a shared temp dir.
pub fn default_run_base() -> PathBuf {
    std::env::var_os("HOME").map_or_else(
        || PathBuf::from("no-home/.cache/atlas-planner"),
        |h| PathBuf::from(h).join(".cache/atlas-planner"),
    )
}

/// Process groups of the live planners.
static LIVE: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn live() -> MutexGuard<'static, Vec<i32>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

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

pub fn kill_all() {
    let groups: Vec<i32> = live().clone();
    for g in groups {
        kill_group(g);
    }
}

/// A no-op once the process was killed.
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

/// `child` must lead its own process group (`process_group(0)`).
pub(super) fn adopt(child: &Child) -> Killer {
    let pgid = child.id() as i32;
    live().push(pgid);
    Killer {
        pgid,
        done: Arc::new(AtomicBool::new(false)),
    }
}

const WATCHDOG_SCRIPT: &str =
    r#"while kill -0 "$1" 2>/dev/null; do sleep "$3"; done; kill -KILL -- "-$2" 2>/dev/null"#;

/// A SIGKILL of Atlas runs no `Drop`, so this kills group `pgid` once `parent_pid` is gone. It joins the
/// group, which keeps the group id from being reused while it sleeps.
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

/// A fresh folder for one process, deleted with it.
pub(super) struct RunDir(PathBuf);

/// Removes crash leftovers. Only before any planner runs.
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

enum Msg {
    Event(Event),
    Eof,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TurnReport {
    pub result: TurnResult,
    /// From the write of the message, as is `total`.
    pub first_delta: Option<Duration>,
    pub total: Duration,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TurnOutcome {
    /// `result.ok` says whether it succeeded.
    Done(TurnReport),
    Cancelled,
    TimedOut {
        first_delta: bool,
    },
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
    /// Diagnostic: tells a claude that never woke from a model that stayed silent.
    init_after: Option<Duration>,
    wrote_at: Option<Instant>,
    streamed: bool,
    queued: VecDeque<Polled>,
    /// Last sign of work that was no text.
    alive_at: Option<Instant>,
    thinking_body: bool,
    thinking_refused: Arc<AtomicBool>,
    // Last: removed after the process is gone.
    _run_dir: RunDir,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Polled {
    /// An empty one still counts as "text came".
    Text(String),
    MessageEnd,
    /// claude acknowledged the message.
    Init,
    Result(TurnResult),
    Eof,
    /// Nothing came within the wait.
    Idle,
}

/// For the user.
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

/// A bare name is the user's own program, never the first one on a `PATH`.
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
        // At low effort thinking only adds silent seconds that the first-text watchdog counts as a stall.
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
                    // Bounded: a chatty child cannot grow this.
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

    /// A process carrying a since-refused thinking-off body counts as dead.
    pub fn is_alive(&mut self) -> bool {
        let refused = self.thinking_body && self.thinking_refused.load(Ordering::SeqCst);
        !refused
            && !self.killer.done.load(Ordering::SeqCst)
            && matches!(self.child.try_wait(), Ok(None))
    }

    /// `claude` finishes and exits at EOF.
    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// Idempotent.
    pub fn kill(&mut self) {
        self.stdin = None;
        self.killer.kill();
        let _ = self.child.wait();
        if let Some(d) = self.dog.as_mut() {
            let _ = d.wait();
        }
    }

    pub fn init_after(&self) -> Option<Duration> {
        self.init_after
    }

    pub fn wrote_at(&self) -> Option<Instant> {
        self.wrote_at
    }

    /// Waits up to `STDERR_GRACE` for the pipe to drain.
    pub fn stderr_tail(&self) -> String {
        let end = Instant::now() + STDERR_GRACE;
        while !self.stderr_done.load(Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        let tail = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
        String::from_utf8_lossy(&tail).trim().to_string()
    }

    pub fn run_turn(
        &mut self,
        msg: &str,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> TurnOutcome {
        self.run_line(user_message(msg), cancel, on_text)
    }

    pub fn run_turn_image(
        &mut self,
        msg: &str,
        jpeg: &[u8],
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> TurnOutcome {
        self.run_line(user_message_with_image(msg, jpeg), cancel, on_text)
    }

    /// The process is killed on `Err`.
    pub fn send_line(&mut self, line: String) -> Result<(), TurnOutcome> {
        let wrote = match self.stdin.as_mut() {
            Some(w) => w.write_all(line.as_bytes()).and_then(|()| w.flush()),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        };
        if wrote.is_err() {
            // A dead process leaves its reason on stderr: report it as an EOF.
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

    /// A model that thinks is only bounded by `turn_timeout`.
    fn hung(&self, start: Instant) -> bool {
        self.alive_at.unwrap_or(start).elapsed() > self.first_delta_timeout
    }

    fn failed_result_next(&self) -> bool {
        matches!(self.queued.front(), Some(Polled::Result(r)) if !r.ok)
    }

    fn eof_outcome(&mut self) -> TurnOutcome {
        let stderr = self.stderr_tail();
        self.kill();
        TurnOutcome::Eof { stderr }
    }

    /// Kills nothing: timeouts, cancels and `Eof` are the caller's.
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

    /// For a message already written (speculative start); the timeouts run from the write.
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
                    // A delta must never look like `MESSAGE_END`.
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

// The time-to-first-token hedge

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

/// The pure core of the hedge.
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

    /// Never due when `after` is zero.
    pub fn due(&self, elapsed: Duration) -> bool {
        self.winner.is_none() && !self.fired && !self.after.is_zero() && elapsed >= self.after
    }

    pub fn fired(&mut self) {
        self.fired = true;
    }

    /// The first call decides the race and returns the side to kill.
    pub fn first_text(&mut self, side: Side) -> Option<Side> {
        if self.winner.is_some() {
            return None;
        }
        self.winner = Some(side);
        self.fired.then(|| side.other())
    }

    /// `side` ended without a result; returns the side that carries on, if any.
    pub fn lost(&mut self, side: Side) -> Option<Side> {
        if !self.fired || self.winner.is_some() || self.lost.is_some() {
            return None;
        }
        self.lost = Some(side);
        Some(side.other())
    }
}

pub struct HedgeReport {
    pub fired: bool,
    pub winner: Side,
    pub fire_ms: Option<u64>,
    /// The primary's `init` had come when the spare fired.
    pub init_seen: bool,
    /// The spare process, when it took the turn (the caller makes it its process).
    pub spare: Option<PlannerProcess>,
}

const RACE_SLICE: Duration = Duration::from_millis(10);

enum Got {
    Text(String),
    Result(TurnResult),
}

/// The first text wins: the loser's group is killed and only the winner's text reaches `on_text`.
/// `spare_src` is asked at most once.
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
                // On a failed write the primary goes on alone.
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
        // A spare that has shown nothing yet does not make the turn wait longer.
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
        // Primary first: it wins a tie.
        let seen = [
            (Side::Primary, (!primary_dead).then(|| primary.poll(wait))),
            (Side::Spare, spare.as_mut().map(|s| s.poll(wait))),
        ];
        let mut decided = None;
        for (side, mut ev) in seen {
            // A failed result's error message, handed out as text, is not an answer.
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
                // Like an EOF: the other side carries on, if there is one.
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

/// The rest of the turn, on the winner alone.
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
