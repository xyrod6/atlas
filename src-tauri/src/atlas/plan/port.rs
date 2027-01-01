//! The real planner port: `PlannerPort` over a warm `claude -p` process. Unix only.
//! `port_tests.rs` is the spec; it runs a fake `claude`.
//!
//! # Shape
//! `start`/`cancel` are called on the executor's thread and must not block, so a worker thread
//! (`atlas-planner`) owns the processes and runs the turns; it talks to the runtime only through the
//! executor's command channel (`Command::Input` / `Command::Emit`), like the voice forwarder does.
//!
//! # A turn
//! 0. The screen is captured: a fresh screenshot at the start of every turn (the whole display
//!    the app being driven is on, or its window alone on a display too large to read; `capture::Capturer`;
//!    no Screen Recording grant ends the task with the way to grant it, any other failure runs the turn on
//!    the element table alone). The model's pixel coordinates become global
//!    points through that `Shot`. The planner (`backend::Planner`) is the settings' choice, `claude:<m>`,
//!    `chatgpt:<m>`, `api:<m>` or `local:<m>`; with `none` a turn that the small model does not do ends the task. The planner decides from the user's words
//!    whether to act or to only mark and answer; this port enforces safety, not intent.
//!    The ink the model drew is in the screenshot and is listed back to it each turn, with the ids to change it by.
//! 1. The usage gate (`usage.rs`) admits the call or the task ends with the reason as text.
//! 2. Process: every turn takes the warm spare (a fresh `claude` started right away to replace it) and
//!    kills the process that ran the previous turn: the message of a turn is a full render with a
//!    screenshot of its own, so the earlier conversation is of no use and a process that keeps it only
//!    grows. A spare is kept for a `claude` planner, none for the others. With no spare alive a replan turn reuses the task's process, but only until it
//!    has answered `MAX_TURNS_PER_PROCESS` turns: then it is reaped and a new one starts (no fallback
//!    to the old one). A first turn starts a new one.
//! 3. The message is `prompt::vision_message` of the request's snapshot, the utterance and the receipts
//!    of the last turn (`req.turn.last_turn`, then this port's own parse feedback).
//! 4. The answer streams through the line parser. Each line is acted on when its LF arrives:
//!    an action line becomes `Input::Action` with the snapshot, anchor and epoch the planner saw (the
//!    runtime re-locates the target and vets it); `wait` pauses the reading; `say` goes to the user;
//!    `done`/`fail`/`ask` end the task at once (the process is killed without waiting for the result);
//!    a bad line (unknown verb, a ref not in the tree) is kept for the next turn.
//!    After an `open` the rest of the batch is skipped (the screen is another app's by then), and so it is
//!    after a rejected command: what follows was written as if that one had run.
//!    A `wait` counts from when the executor is done with the commands before it (`action_handled`).
//!    `remember` keeps a fact for every later turn of the task.
//!    An `answer` in a turn that ran or lost a command is not taken: its result was not seen yet.
//!    A `done` that follows a line the port itself rejected or skipped in the same turn is not taken
//!    (the runtime never hears of such a line, so it could not tell the turn did not do what was
//!    written): the turn is an ordinary replan and the feedback reaches the next turn.
//! 5. When the turn ends with lines run (or bad lines) and no end, the port sends `Input::PlannerReplan`
//!    (`Input::PlannerRefusedDone{epoch, lines}` instead when a `done` was refused as in 4: the runtime's
//!    loop guard counts it) and waits for the runtime's next `start` (`turn.index` + 1). A `wait` counts as
//!    something run (a plain replan: the planner let an app load and wants another look; the runtime's turn
//!    cap bounds a planner that only waits). A turn of only `say` or marks ends the task as answered.
//!    With nothing at all run it ends the task (the nothing-to-do error). An empty answer, and in the middle of
//!    a task (index above 0) a turn of only `say`, first gets one replan that says so. Asked whether the result
//!    is there (`TurnInfo::asked_if_done`), a planner that answers twice in words and no command ends the task
//!    as not sure.
//!    The same commands on a screen that stays the same are pointed out after the third time and end the
//!    task after the fourth (`guards::Rounds`). So do six turns in a row whose commands, whichever they were, left
//!    the picture as it was, and that is pointed out after the fifth; a turn that waited long is none,
//!    nor is one that gave an element it aimed at a new value or state, or whose picture shows the window alone.
//!    A call that failed (timeout, exit, an error result other than a usage limit) before the turn did
//!    or said anything is made once more on a fresh process; then the task ends with the reason.
//!    Where the small model ends a task on a state no planner has seen, the planner looks first, in the same turn
//!    (`Worker::check`); that turn is not asked again, and when it fails the task ends as the model said.
//!    Its screen is read no sooner than `CHECK_REST_MS` after the last step (the runtime hears `PlannerChecksNext`
//!    before that wait), and it repeats no press, key, menu item, drag or address of the task (`deeds`): such a line
//!    does not run, and the next turn, which is no check, decides on a newer screen.
//!    Nobody is asked where the planner thinks first, or when less than a tenth of the day's calls would be left.
//!    Every end (fail, ask, answer, ignore, error, cap, nothing to do) sends `Input::PlannerDone{epoch}`
//!    after its text; the `done` command sends `Input::PlannerSaidDone{epoch, summary}` instead,
//!    which the runtime takes only when every command of the turn was delivered and verified, and which
//!    it alone announces ("Done" or the summary) once it took it.
//! 6. `cancel` (and a new task's `start`) set the job's flag and kill the process group at once; a
//!    cancelled job says nothing more.
//!
//! The port's texts reach the user as `Say{text, kind}` (the speech bubble): `say` and `answer` are
//! `say`, `ask` is `ask` (with the planner's own words), `fail` is `error` (with the planner's reason).
//! A cap, a usage limit, a dead or missing planner are ONE plain `error` sentence each, and a planner
//! that is reachable but did not answer in time has its own ("That took too long. Try again."):
//! the cause (stderr, an error string, a setting or file name) goes to the log only. Nothing goes
//! through `NotUnderstood` (the strip would print "Not understood: ..."). `say` and `answer` also leave
//! a `Transcript` line. A `done` says nothing here (the runtime announces it).
//!
//! # Speculative start
//! `speculate(req)` (the speech part said the utterance is probably over) has the worker ask a warm spare
//! the first turn ahead of time and keep the process aside as `pending`. Nothing it answers is read, so
//! nothing can run, before the final's own `start`: a turn for the same words (index 0, no notes) on the
//! same screen (snapshot id), at most 3 s later and with the process alive, adopts it and reads its
//! answer as its own (one message ever sent, lines dispatched once with that turn's epoch). Anything
//! else kills it, counts the wasted call (`UsageGate::count_extra`) and logs `speculation discarded
//! reason=<code>` (never the words). It is not made when the setting `speculative_start` is false, the
//! planner is not `claude`, no spare is alive, the day cap lacks room for it and the turn, or the
//! breaker (4 discards among the last 5) is open for 10 minutes. A pending speculation that exited or is
//! older than 3 s is discarded by the worker itself, and dropping the port kills it.
//!
//! # Turns without the planner (`hand`)
//! `by_hand` comes before every first call of a turn. A task that is one plain click, and the lines after
//! a `then click "name"` (kept in `queued` until the next replan brings the new screen), run with the
//! element the fast hand finds; everything else about them is an ordinary turn. A control that was on the
//! screen the lines were written on is not taken, but after a scroll; a missing one is looked for
//! `THEN_LOOKS` times. One that came only after the lines were written, but was there before the last click, is taken
//! from the second look on. In a menu that has just opened the name is looked for in it alone, and only once.
//! Whatever goes wrong is a feedback line, and the planner takes the turn.
//! `by_steps` comes right after it: a new task that is a few clicks and typed words is done by Atlas' own model
//! (`steps`), one step per turn, each looking at the screen the last one left. Whenever it is not sure, the
//! planner takes the turn and is told what was done. A model that knows commands is asked first again on every new
//! screen: all lines of the planner's turn have run by then.
//!
//! # Session memory
//! The runtime owns it and hands it over in `req.turn.memory` (one line per task, oldest first); the
//! port only renders it. What it does report is how each task it ends on its own ended:
//! `Input::PlannerEnded{epoch, end}` right before the `PlannerDone` of that task (never for `done`:
//! the runtime records that itself, since only it knows whether it took the done).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::atlas::action::{Action, Hold, Mods, MouseButton, ResolvedAction};
use crate::atlas::actuate::{anchor_of, title_matches, Anchor};
use crate::atlas::capture::{CaptureError, Capturer, Eyes, Shot, QUESTION_COMES};
use crate::atlas::condition;
use crate::atlas::executor::{Clock, Command};
use crate::atlas::logfile::{self, turn_line, TurnProcess, TurnTiming};
use crate::atlas::model::{AppRef, Epoch, NodeId, Snapshot};
use crate::atlas::resolver::{label_on_screen, name_in_tree, same_words, AtPoint, By};
use crate::atlas::runtime::{
    Ink, InkAlign, InkColor, InkShape, InkValign, Input, PlannerEnd, PlannerPort, PlannerRequest,
    SayKind, TranscriptStage, UiEvent, ANSWER_MARK, MEANWHILE_MARK, NOT_FOR_ME, NO_SUCH_APP,
    OPENED_EARLY,
};
use crate::atlas::safety::is_risky_key;
use crate::atlas::serialize::request_fits;
use crate::atlas::speech::TOO_LONG;
use crate::atlas::trigger::{Compare, On, Step, Test, Trigger};
use crate::atlas::usage::{load_limits, FileUsageStore, Limits, Refusal, UsageGate};

use super::backend::{
    chosen, failure_class, load_hedge_after, load_planner_effort, load_speculative_start,
    say_failure, thinking_timeouts, Chat, ClaudeBackend, Planner, PlannerChoice,
    DEFAULT_PLANNER_EFFORT,
};
use super::codex::Codex;
use super::deeds::{both_ways, Deed};
use super::facts::Facts;
use super::guards::{
    wants_screenshot, Rounds, Screen, LONG_WAIT_MS, MAX_SAME_ROUNDS, MAX_STILL_ROUNDS,
};
use super::hand::{one_click, why_missed, Ask, FastHand, Seen, Since};
use super::line::{
    shape, Cmd, Dir, Do, LineError, LineParser, Parsed, Ref, Region, ShotArea, Style, Target, When,
    Who,
};
use super::menu::MenuReader;
use super::model_process::Engine;
use super::process::{
    read_turn_hedged, HedgeReport, Killer, PlannerProcess, ProcessConfig, Side, TurnOutcome,
    MESSAGE_END,
};
use super::prompt::{vision_message, TurnInput, VisionInput, SYSTEM_PROMPT, WHILE_YOU_WORK};
use super::selection::SelectionReader;
use super::steps::{read_menu, under, Next, Steps, LOADING};
use super::stream_json::{user_message, user_message_with_image};
use super::traced::{Outcome, Tracer};
use crate::atlas::trace::Trace;
use crate::provider::{origin_of, Keychain, Keys};
use crate::support::dev_build;

/// Text shown to the user is cut here.
const UI_TEXT_MAX: usize = 300;
/// A coordinate action is refused when its screenshot is older than this: the model's answer takes a
/// few seconds, but a screen that old has most likely changed under the pixels it names. A run of a
/// dozen commands with waits between them takes longer than one short answer (10 s cut such runs in
/// half), and a user who touches the machine meanwhile pauses the task anyway.
const COORD_MAX_AGE: Duration = Duration::from_secs(45);
/// The same for a planner whose effort makes it think before its first word.
const COORD_MAX_AGE_THINKING: Duration = Duration::from_secs(120);
/// A `wait` counts from when the commands before it were carried out; it gives up waiting for that after
/// this long.
const HANDLED_WAIT: Duration = Duration::from_secs(5);
/// Before a failed call is asked again: an overloaded service gets a moment.
const RETRY_PAUSE: Duration = Duration::from_millis(500);
/// Marks one turn may draw.
const MAX_MARKS_PER_TURN: usize = 6;
/// A task's process answers at most this many turns: its conversation keeps every earlier screenshot,
/// so each turn it is asked again is slower than the last.
const MAX_TURNS_PER_PROCESS: u32 = 3;

/// What the user reads when the planner could not run or answer (the process died, exited, could not
/// start, or reported a failed result). The cause goes to the log.
const BRAIN: &str = "I couldn't reach my brain. Check your connection and try again.";
/// What the user reads when the planner is reachable but did not answer in time (no first text within
/// `first_delta_timeout`, or no result within `turn_timeout`): the connection is fine, retrying is the fix.
const TIMEOUT: &str = "That took too long. Try again.";
/// What the user reads when no planner is chosen and the small model alone cannot go on.
const NO_PLANNER: &str =
    "That is more than I can do on my own. Choose a planner in the settings for it.";
/// How long a chat endpoint may take to its first word, and for its whole answer. Slower models than Claude's sit
/// behind them, and a local one reads the picture first.
const CHAT_FIRST_WORD: Duration = Duration::from_secs(30);
const CHAT_WHOLE: Duration = Duration::from_secs(90);
/// What the user reads when the planner answered with nothing to do (no command, no answer).
const NOTHING_TO_DO: &str = "I didn't know what to do with that. Try saying it another way.";
/// The planner was asked whether the result is there and gave no command, only words, twice.
const NOT_SURE: &str = "I'm not sure it worked, please check.";
/// What the user reads when the planner goes round in circles (`guards::Rounds`).
const GOING_ROUND: &str = "I kept doing the same thing and nothing changed, so I stopped.";
/// Between the reason a line was refused for and the line itself, in the feedback. What follows is for the
/// planner alone: some planners do not see what they wrote before.
pub(super) const YOU_WROTE: &str = "; you wrote: ";

/// A feedback line without the planner's own words, for the log and the runtime's loop guard.
fn reason_only(feedback: &str) -> &str {
    feedback.split(YOU_WROTE).next().unwrap_or(feedback)
}

/// A screenshot grabbed ahead of the turn that will use it (`PlannerPort::prefetch`).
const PREFETCH_MAX_AGE: Duration = Duration::from_millis(2500);
/// A turn waits this long for a prefetch that is still being taken before it takes its own.
const PREFETCH_WAIT: Duration = Duration::from_millis(700);

#[derive(Default)]
struct CacheState {
    inflight: bool,
    shot: Option<(Instant, i32, Shot)>,
    /// How many `start`s there have been, and the app of the newest. A capture that began under an
    /// older count is stale: the screen may have changed after it began, and a request made since
    /// must never be served the picture taken before it.
    requests: u64,
    pid: i32,
    /// When a picture last came back, or was refused.
    came: Option<Instant>,
    /// Until then macOS may still ask about the one that came back.
    settles: Option<Instant>,
}

/// Once a picture came back macOS does not ask about the next ones for weeks. After this long the next one is waited
/// for again: cheap, and the question never falls into the middle of a task.
const TRUSTED_FOR: Duration = Duration::from_secs(3600);

impl CacheState {
    fn trusted(&self) -> bool {
        self.came.is_some_and(|at| at.elapsed() <= TRUSTED_FOR)
    }
}

/// The one screenshot in flight or ready. A prefetch replaces whatever was there (a shot older than the
/// last action must never be shown to the model), a turn takes it once.
#[derive(Default)]
struct ShotCache {
    state: Mutex<CacheState>,
    ready: Condvar,
}

impl ShotCache {
    /// Grab a screenshot of `pid` on a thread of its own. While one is already being taken, this marks
    /// it stale: the thread discards its picture and takes another once it ends (one more, however many
    /// starts came meanwhile), so `take` never returns a picture that began before the newest start.
    fn start(self: &Arc<Self>, capturer: Arc<dyn Capturer>, pid: i32) {
        let began = {
            let mut st = lock(&self.state);
            st.requests += 1;
            st.pid = pid;
            st.shot = None;
            if st.inflight {
                return;
            }
            st.inflight = true;
            st.requests
        };
        let cache = self.clone();
        let spawned = std::thread::Builder::new()
            .name("atlas-capture".into())
            .spawn(move || {
                let (mut began, mut pid) = (began, pid);
                loop {
                    let got = capturer.capture(Some(pid)).ok();
                    let mut st = lock(&cache.state);
                    if got.is_some() && !st.trusted() {
                        st.settles = Some(Instant::now() + QUESTION_COMES);
                    }
                    st.came = Some(Instant::now());
                    if st.requests != began {
                        (began, pid) = (st.requests, st.pid);
                        continue;
                    }
                    st.shot = got.map(|s| (Instant::now(), pid, s));
                    st.inflight = false;
                    cache.ready.notify_all();
                    return;
                }
            });
        if spawned.is_err() {
            lock(&self.state).inflight = false;
        }
    }

    /// Whether macOS may still ask about the newest one.
    fn waits(&self) -> bool {
        let st = lock(&self.state);
        (st.inflight && !st.trusted()) || st.settles.is_some_and(|until| Instant::now() < until)
    }

    /// The prefetched shot of `pid` when it is fresh, waiting briefly for one still being taken; as long as it takes
    /// while `asking`.
    fn take(&self, pid: i32, asking: impl Fn() -> bool) -> Option<(Instant, Shot)> {
        let mut st = lock(&self.state);
        loop {
            (st, _) = self
                .ready
                .wait_timeout_while(st, PREFETCH_WAIT, |s| s.inflight)
                .unwrap_or_else(|e| e.into_inner());
            if !st.inflight || !asking() {
                break;
            }
        }
        let (at, p, shot) = st.shot.take()?;
        (p == pid && at.elapsed() <= PREFETCH_MAX_AGE).then_some((at, shot))
    }
}

pub struct PlannerDeps {
    /// The executor's command channel.
    pub commands: Sender<Command>,
    pub process: ProcessConfig,
    pub clock: Arc<dyn Clock>,
    /// Where `atlas-settings.json` (the daily cap) and `atlas-usage.json` live. `None`: the
    /// `limits` below, nothing persisted.
    pub data_dir: Option<PathBuf>,
    pub limits: Limits,
    /// Keep a started `claude` ready for the next task.
    pub warm_spare: bool,
    /// The screenshot source; `None`: the planner works from the element table alone.
    pub capturer: Option<Arc<dyn Capturer>>,
    /// The planner when `data_dir` has no (valid) `planner` setting. In the app that is none.
    pub choice: PlannerChoice,
    /// Where the key of an `api:` planner comes from.
    pub keys: Keys,
    /// How the small model is started.
    pub engine: Engine,
}

/// `PlannerDeps` for the application: the system prompt, `claude` from `PATH`, a spare.
pub fn production_deps(
    commands: Sender<Command>,
    clock: Arc<dyn Clock>,
    data_dir: Option<PathBuf>,
) -> PlannerDeps {
    PlannerDeps {
        commands,
        process: ProcessConfig::new(SYSTEM_PROMPT.to_string()),
        clock,
        limits: data_dir
            .as_deref()
            .map_or_else(Limits::default, load_limits),
        data_dir,
        warm_spare: true,
        capturer: None,
        choice: PlannerChoice::None,
        keys: Arc::new(Keychain),
        engine: Engine::INSTALLED,
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------
// Command -> action
// ---------------------------------------------------------------------------------------

/// The global point of a node's frame center.
fn center_of(snap: &Snapshot, id: NodeId) -> Option<(f64, f64)> {
    let f = snap.nodes.get(id.0 as usize)?.frame?;
    Some((f.x + f.w / 2.0, f.y + f.h / 2.0))
}

/// The global point of a screenshot pixel; `Err` for no screenshot or a pixel off it.
fn point_of(shot: Option<&Shot>, px: f64, py: f64) -> Result<(f64, f64), String> {
    let shot = shot.ok_or("there is no screenshot this turn: use @N")?;
    if !shot.contains_pixel(px, py) {
        return Err(format!(
            "{px} {py} is outside the {}x{} screenshot",
            shot.px_w, shot.px_h
        ));
    }
    Ok(shot.to_point(px, py))
}

/// Pages to the right and down.
fn scroll_pages(dir: Dir, pages: u8) -> (i32, i32) {
    let n = i32::from(pages);
    match dir {
        Dir::Up => (0, -n),
        Dir::Down => (0, n),
        Dir::Left => (-n, 0),
        Dir::Right => (n, 0),
    }
}

/// The action a planner line stands for, bound to the app of `snap`, with the anchor of its target in
/// `snap` (the producer's view; the runtime re-locates by it). `Err` is the text for the planner:
/// a ref that is not in the tree it was shown, or a command that is not a desktop action.
/// `shot` is the screenshot that the pixel coordinates of the line refer to.
pub fn to_action(
    cmd: &Cmd,
    snap: &Snapshot,
    refs: &BTreeMap<u32, NodeId>,
    shot: Option<&Shot>,
) -> Result<(ResolvedAction, Option<Anchor>), String> {
    let node = |r: &Ref| {
        refs.get(&r.0)
            .copied()
            .ok_or_else(|| format!("@{} is not in the tree you were shown", r.0))
    };
    let named = |t: &Target| match t {
        Target::Ref(r) => node(r).ok(),
        Target::Px(..) => None,
    };
    let place = |t: &Target| match t {
        Target::Ref(r) => {
            center_of(snap, node(r)?).ok_or_else(|| format!("@{} has no position on screen", r.0))
        }
        Target::Px(px, py) => point_of(shot, *px, *py),
    };
    let (action, target) = match cmd {
        Cmd::Click(r) => (Action::Press, Some(node(r)?)),
        Cmd::RightClick(r) => (Action::ShowMenu, Some(node(r)?)),
        // AX has no double press: the element's center is double-clicked as a point.
        Cmd::DoubleClick(r) => {
            let id = node(r)?;
            let (x, y) =
                center_of(snap, id).ok_or_else(|| format!("@{} has no position on screen", r.0))?;
            (
                Action::ClickAt {
                    x,
                    y,
                    button: MouseButton::Left,
                    count: 2,
                    mods: Mods::default(),
                },
                Some(id),
            )
        }
        Cmd::ClickPx {
            x,
            y,
            button,
            count,
        } => {
            let (x, y) = point_of(shot, *x, *y)?;
            (
                Action::ClickAt {
                    x,
                    y,
                    button: *button,
                    count: *count,
                    mods: Mods::default(),
                },
                None,
            )
        }
        Cmd::ClickWith {
            target,
            button,
            count,
            mods,
        } => {
            let (x, y) = place(target)?;
            (
                Action::ClickAt {
                    x,
                    y,
                    button: *button,
                    count: *count,
                    mods: *mods,
                },
                named(target),
            )
        }
        Cmd::Drag { x1, y1, x2, y2 } => (
            Action::DragAt {
                from: point_of(shot, *x1, *y1)?,
                to: point_of(shot, *x2, *y2)?,
            },
            None,
        ),
        Cmd::DragTo { from, to } => (
            Action::DragAt {
                from: place(from)?,
                to: place(to)?,
            },
            named(from),
        ),
        Cmd::Hover(t) => {
            let (x, y) = place(t)?;
            (Action::Hover { x, y }, None)
        }
        Cmd::Focus(r) => (Action::Raise, Some(node(r)?)),
        Cmd::Set(r, s) => (Action::SetValue(s.clone()), Some(node(r)?)),
        Cmd::Replace(r, s) => (Action::ReplaceText(s.clone()), Some(node(r)?)),
        Cmd::Type(r, s) => (
            Action::TypeText(s.clone()),
            r.as_ref().map(node).transpose()?,
        ),
        Cmd::Select(r, s) => (
            Action::SelectText(s.clone()),
            r.as_ref().map(node).transpose()?,
        ),
        Cmd::Key(k) => (Action::Key(k.clone()), None),
        Cmd::KeyTimes(k, _) => {
            if is_risky_key(k) {
                return Err("a key that asks the user first is pressed once per line".to_string());
            }
            (Action::Key(k.clone()), None)
        }
        Cmd::Release(what) => (Action::Release(what.clone()), None),
        Cmd::Scroll { target, dir, pages } => {
            let (dx, dy) = scroll_pages(*dir, *pages);
            let action = if dx == 0 {
                Action::Scroll { dy }
            } else {
                Action::ScrollBy { at: None, dx, dy }
            };
            (action, target.as_ref().map(node).transpose()?)
        }
        Cmd::ScrollPx { x, y, dir, pages } => {
            let (dx, dy) = scroll_pages(*dir, *pages);
            let at = Some(point_of(shot, *x, *y)?);
            (Action::ScrollBy { at, dx, dy }, None)
        }
        Cmd::Menu(path) => (Action::MenuPath(path.clone()), None),
        Cmd::Open(name) => (Action::OpenApp(name.clone()), None),
        // The keys go to Spotlight, not to an element: no target, the query verbatim.
        Cmd::Spotlight(query) => (Action::Spotlight(query.clone()), None),
        Cmd::OpenUrl(url) => (Action::OpenUrl(url.clone()), None),
        Cmd::Screenshot(area) => {
            let rect = match area {
                ShotArea::Screen => None,
                // The window being driven: the one the capturer found, else the app's first window as the
                // tree knows it. Never the whole display, which the planner's picture usually is.
                ShotArea::Window => Some(
                    shot.and_then(|s| s.window)
                        .or_else(|| {
                            snap.nodes
                                .iter()
                                .find(|n| n.role == "AXWindow")
                                .and_then(|n| n.frame)
                        })
                        .ok_or("the app has no window on screen")?,
                ),
                ShotArea::Region(Region::Ref(r)) => {
                    let id = node(r)?;
                    let f = snap.nodes.get(id.0 as usize).and_then(|n| n.frame);
                    Some(f.ok_or_else(|| format!("@{} has no position on screen", r.0))?)
                }
                ShotArea::Region(Region::Px { x, y, w, h }) => {
                    let shot = shot.ok_or("there is no screenshot this turn: use @N")?;
                    point_of(Some(shot), *x, *y)?;
                    Some(shot.rect_to_points(*x, *y, *w, *h))
                }
            };
            (Action::Screenshot { rect }, None)
        }
        Cmd::Wait(_)
        | Cmd::Remember(_)
        | Cmd::Say(_)
        | Cmd::Ask(_)
        | Cmd::Done(_)
        | Cmd::Fail(_)
        | Cmd::Then(_)
        | Cmd::When(_)
        | Cmd::Ignore
        | Cmd::Point { .. }
        | Cmd::Answer { .. }
        | Cmd::Circle(_)
        | Cmd::Box(_)
        | Cmd::Arrow { .. }
        | Cmd::Label { .. }
        | Cmd::Clear
        | Cmd::Note { .. }
        | Cmd::Draw(_)
        | Cmd::Move { .. }
        | Cmd::Resize { .. }
        | Cmd::Edit { .. }
        | Cmd::Style { .. }
        | Cmd::Styled(..)
        | Cmd::Delete(_) => return Err("not a desktop action".to_string()),
    };
    let anchor = target.map(|t| anchor_of(snap, t));
    Ok((
        ResolvedAction {
            action,
            target,
            pid: snap.app.pid,
            bundle_id: snap.app.bundle_id.clone(),
        },
        anchor,
    ))
}

fn ui_text(prefix: &str, s: &str) -> String {
    let body: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(UI_TEXT_MAX)
        .collect();
    format!("{prefix}{body}")
}

// ---------------------------------------------------------------------------------------
// One turn's line handling
// ---------------------------------------------------------------------------------------

enum End {
    Done(Option<String>),
    Fail(String),
    Ask(String),
    /// `answer`: the text is on screen already (the overlay events were sent when the line was read).
    Answered(String),
    Capped(Refusal),
    /// `ignore`: the words were for someone else. Nothing is said or remembered.
    Ignored,
}

/// One thing the model drew, in global points, kept to tell the model next turn what is on screen.
#[derive(Clone, Debug, PartialEq)]
pub struct InkRecord {
    /// `kN` to the model and the overlay; 0 until `draw` numbers it.
    id: u32,
    shape: InkShape,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    x2: Option<f64>,
    y2: Option<f64>,
    text: Option<String>,
    /// A note's text size (points).
    size: Option<f64>,
    /// A freehand line's points; `x y w h` is their bounding box.
    points: Option<Vec<(f64, f64)>>,
    /// Color and alignment; `None` in it: the default.
    style: Style,
}

/// A note's text size when the model gives none (the overlay draws the same).
const NOTE_DEFAULT_SIZE: f64 = 18.0;
/// Why `center` and the like do nothing for a box, a label...
const ONLY_NOTES_ALIGN: &str = "only a note's text has an alignment; colors go on any mark";

impl InkRecord {
    fn shape(shape: InkShape, x: f64, y: f64, w: f64, h: f64) -> InkRecord {
        InkRecord {
            id: 0,
            shape,
            x,
            y,
            w,
            h,
            x2: None,
            y2: None,
            text: None,
            size: None,
            points: None,
            style: Style::default(),
        }
    }

    /// Notes and drawings stay for the next request ("make it bigger"); the other marks point at
    /// something on the screen of the request they answered, and go with it.
    fn persists(&self) -> bool {
        matches!(self.shape, InkShape::Note | InkShape::Path)
    }

    fn event(&self) -> UiEvent {
        let ink = Ink {
            id: format!("k{}", self.id),
            shape: self.shape,
            x: self.x,
            y: self.y,
            w: self.w,
            h: self.h,
            x2: self.x2,
            y2: self.y2,
            text: self.text.clone(),
            color: self.style.color.unwrap_or(InkColor::Accent),
            size: self.size,
            points: self.points.clone(),
        };
        if !self.style.aligns() {
            return UiEvent::Ink(ink);
        }
        UiEvent::AlignedNote(
            ink,
            self.style.align.unwrap_or(InkAlign::Left),
            self.style.valign.unwrap_or(InkValign::Top),
        )
    }

    /// Moves the mark so that its top-left (an arrow's start) is at `(x, y)`.
    fn move_to(&mut self, x: f64, y: f64) {
        let (dx, dy) = (x - self.x, y - self.y);
        self.x = x;
        self.y = y;
        self.x2 = self.x2.map(|v| v + dx);
        self.y2 = self.y2.map(|v| v + dy);
        if let Some(p) = &mut self.points {
            p.iter_mut()
                .for_each(|(px, py)| (*px, *py) = (*px + dx, *py + dy));
        }
    }

    /// Gives the mark the size `w` x `h` (points), its top-left kept. A drawing and an arrow scale
    /// with it; a note's text scales with the height unless `size` says otherwise.
    fn resize(&mut self, w: f64, h: f64, size: Option<f64>) {
        let fx = if self.w > 0.0 { w / self.w } else { 1.0 };
        let fy = if self.h > 0.0 { h / self.h } else { 1.0 };
        let (ox, oy) = (self.x, self.y);
        if let Some(p) = &mut self.points {
            p.iter_mut()
                .for_each(|(px, py)| (*px, *py) = (ox + (*px - ox) * fx, oy + (*py - oy) * fy));
        }
        self.x2 = self.x2.map(|v| ox + (v - ox) * fx);
        self.y2 = self.y2.map(|v| oy + (v - oy) * fy);
        if self.shape == InkShape::Note {
            let scaled = (self.size.unwrap_or(NOTE_DEFAULT_SIZE) * fy)
                .round()
                .clamp(8.0, 120.0);
            self.size = Some(size.unwrap_or(scaled));
        }
        self.w = w;
        self.h = h;
    }

    /// One line for the model, positions in pixels of `shot` (the picture it is looking at). The style is in
    /// front: the line is cut behind a long text.
    pub fn describe(&self, shot: Option<&Shot>) -> String {
        let mut words = vec![format!("k{}", self.id)];
        words.extend(self.style.words().into_iter().map(str::to_string));
        words.push(self.describe_shape(shot));
        words.join(" ")
    }

    fn describe_shape(&self, shot: Option<&Shot>) -> String {
        let at = |x: f64, y: f64| match shot {
            Some(s) => {
                let (px, py) = s.to_pixel(x, y);
                (px.round(), py.round())
            }
            None => (x.round(), y.round()),
        };
        let (px, py) = at(self.x, self.y);
        let scale = shot.map_or(1.0, |s| s.scale);
        let (w, h) = ((self.w * scale).round(), (self.h * scale).round());
        let text = self
            .text
            .as_deref()
            .map(|t| serde_json::to_string(t).unwrap_or_default())
            .unwrap_or_default();
        match self.shape {
            InkShape::Label => format!("label {text} at {px} {py}"),
            InkShape::Arrow => {
                let (qx, qy) = at(self.x2.unwrap_or(self.x), self.y2.unwrap_or(self.y));
                format!("arrow {px} {py} -> {qx} {qy}")
            }
            InkShape::Box => format!("box {px} {py} {w} {h}"),
            InkShape::Circle => format!("circle {px} {py} {w} {h}"),
            InkShape::Underline => format!("underline {px} {py} {w}"),
            InkShape::Note => match self.size {
                Some(sz) => format!("note {px} {py} {w} {h} {text} size {sz}"),
                None => format!("note {px} {py} {w} {h} {text}"),
            },
            InkShape::Path => format!(
                "draw, {} points, in box {px} {py} {w} {h}",
                self.points.as_ref().map_or(0, Vec::len)
            ),
        }
    }
}

/// What the executor said about the commands of this turn.
#[derive(Default)]
struct Handled {
    /// How many it is done with (`PlannerPort::action_handled`).
    count: AtomicU64,
    /// One did not go through (`PlannerPort::turn_halted`).
    halted: AtomicBool,
    /// When it was done with the latest one (`Clock::now_ms`).
    at_ms: AtomicU64,
}

struct TurnCtx<'a> {
    req: &'a PlannerRequest,
    refs: BTreeMap<u32, NodeId>,
    commands: &'a Sender<Command>,
    cancel: &'a AtomicBool,
    parser: LineParser,
    dispatched: usize,
    /// How many of the dispatched commands the executor is done with (`PlannerPort::action_handled`).
    handled: &'a Handled,
    /// Why no further command of this turn runs: an app was opened, or an earlier command was rejected
    /// and the ones after it were written as if it had run.
    batch_closed: Option<&'static str>,
    /// `coord_max_age` of the planner's effort.
    coord_max_age: Duration,
    /// What `remember` wrote this turn.
    remembered: Vec<String>,
    /// Bad lines, for the next turn.
    feedback: Vec<String>,
    /// How many entries of `feedback` are failed drawing commands (a bad `point`...): they mean no
    /// action went missing, so they do not refuse a `done`.
    overlay_failures: usize,
    /// How many entries of `feedback` are prose lines (`LineError::Prose`): ignored, no action went
    /// missing, so they do not refuse a `done` either.
    prose_lines: usize,
    /// How many entries of `feedback` are screenshots nobody asked for: refused, and no loss for what follows.
    unasked_shots: usize,
    /// The commands that went to the executor, as the planner wrote them.
    acted: Vec<Cmd>,
    /// The elements they were aimed at (`Rounds::still`).
    targets: Vec<NodeId>,
    /// What the clicks among them hit that named only a point: the index in `acted`, and role and name as in the
    /// snapshot. For the steps of the task (`Steps::pointed`).
    pointed: Vec<(usize, AtPoint)>,
    /// Finds that for a point of which the snapshot knows nothing.
    eyes: Eyes,
    /// The label the next click was aimed at (`Worker::label_called`): it is not looked up again.
    aimed: Option<AtPoint>,
    /// The command was chosen from the menu bar as it was just read (`Worker::by_steps`): it is not looked up again.
    from_menu: bool,
    /// `Worker::refused_menus`.
    refused_menus: Vec<Vec<String>>,
    /// When the message-end flush released an unterminated last line (the turn line's `tail_ms` runs
    /// from here to the result).
    flushed_at: Option<Instant>,
    /// The turn's `done` was refused because an action line was rejected or skipped.
    refused_done: bool,
    ended: Option<End>,
    /// The screenshot this turn's pixel coordinates refer to, and when it was taken.
    shot: Option<Shot>,
    shot_at: Instant,
    /// What is drawn on screen (the task's, carried over from turn to turn).
    ink: Vec<InkRecord>,
    ink_seq: u32,
    marks_this_turn: usize,
    /// A mark that was there before was changed or removed.
    changed_marks: bool,
    /// When the message was handed to the planner; the timing log measures from it.
    began: Instant,
    first_line: Option<Duration>,
    first_action: Option<Duration>,
    /// The turn was told words said meanwhile, and nothing says yet whether they were for Atlas.
    undecided: bool,
    /// The verb word of the turn's first command line (the timing line; never its arguments).
    first_verb: Option<&'static str>,
    /// The turn had a `wait`: the planner let something load and wants another look, which is progress.
    waited: bool,
    /// How long its `wait`s were together (ms): after a long one a picture that stays is no sign of a planner that is
    /// stuck (`Rounds::still`).
    waited_ms: u32,
    /// The turn had a `say`: with nothing else, the turn was an answer.
    said: bool,
    /// The turn is a check (`Worker::check`): the user hears nothing of it before it does something, and what the task
    /// has done so far is not done a second time.
    check: Option<&'a Check>,
    /// What went out that may count twice (`Worker::deeds`).
    deeds: Vec<Deed>,
    /// The first `then` of the turn and every line after it, for the next screen.
    queued: Vec<Cmd>,
    /// What the turn's commands did to the screen `queued` was written on.
    since: Since,
    /// One of them may have scrolled it.
    scrolled: bool,
}

/// The request, and what was said while it is worked on, marked as the prompt names it.
fn transcript_of(req: &PlannerRequest) -> Vec<String> {
    let aside = req.turn.meanwhile.join(" / ");
    let aside = (!aside.is_empty()).then(|| format!("{WHILE_YOU_WORK} {aside}"));
    std::iter::once(req.msg.clone()).chain(aside).collect()
}

/// Whether `cmd` may scroll: the keys do so on a page.
fn may_scroll(cmd: &Cmd) -> bool {
    match cmd {
        Cmd::Key(k) | Cmd::KeyTimes(k, _) => {
            ["pageup", "pagedown", "home", "end", "space"].contains(&k.key.as_str())
        }
        _ => verb_of(cmd) == "scroll",
    }
}

/// The verb word of a command, for the timing line: no argument ever reaches the log.
pub(super) fn verb_of(cmd: &Cmd) -> &'static str {
    match cmd {
        Cmd::DoubleClick(_) | Cmd::ClickPx { count: 2, .. } => "doubleclick",
        Cmd::RightClick(_)
        | Cmd::ClickPx {
            button: MouseButton::Right,
            ..
        }
        | Cmd::ClickWith {
            button: MouseButton::Right,
            ..
        } => "rightclick",
        Cmd::ClickWith { mods, .. } if mods.hold != Hold::Tap => "hold",
        Cmd::ClickWith { count: 3, .. } => "tripleclick",
        Cmd::ClickWith { count: 2, .. } => "doubleclick",
        Cmd::Click(_) | Cmd::ClickPx { .. } | Cmd::ClickWith { .. } => "click",
        Cmd::Focus(_) => "focus",
        Cmd::Drag { .. } | Cmd::DragTo { .. } => "drag",
        Cmd::Hover(_) => "hover",
        Cmd::Set(..) => "set",
        Cmd::Replace(..) => "replace",
        Cmd::Type(..) => "type",
        Cmd::Select(..) => "select",
        Cmd::Key(k) if k.hold != Hold::Tap => "hold",
        Cmd::Key(_) | Cmd::KeyTimes(..) => "key",
        Cmd::Release(_) => "release",
        Cmd::Scroll { .. } | Cmd::ScrollPx { .. } => "scroll",
        Cmd::Menu(_) => "menu",
        Cmd::Open(_) => "open",
        Cmd::Spotlight(_) => "spotlight",
        Cmd::OpenUrl(_) => "open_url",
        Cmd::Wait(_) => "wait",
        Cmd::Remember(_) => "remember",
        Cmd::Point { .. } => "point",
        Cmd::Answer { .. } => "answer",
        Cmd::Circle(_) => "circle",
        Cmd::Box(_) => "box",
        Cmd::Arrow { .. } => "arrow",
        Cmd::Label { .. } => "label",
        Cmd::Clear => "clear",
        Cmd::Note { .. } => "note",
        Cmd::Draw(_) => "draw",
        Cmd::Move { .. } => "move",
        Cmd::Resize { .. } => "resize",
        Cmd::Edit { .. } => "edit",
        Cmd::Delete(_) => "delete",
        Cmd::Style { .. } => "style",
        Cmd::Styled(cmd, _) => verb_of(cmd),
        Cmd::Screenshot(_) => "screenshot",
        Cmd::Ask(_) => "ask",
        Cmd::Say(_) => "say",
        Cmd::Done(_) => "done",
        Cmd::Fail(_) => "fail",
        Cmd::Ignore => "ignore",
        Cmd::Then(_) => "then",
        Cmd::When(_) => "when",
    }
}

/// How often the control of a `then` line is looked for, and the time between two looks (a page or a
/// dialog that is still coming up). The steps of a task wait as long for their one more look (`Next::Look`).
const THEN_LOOKS: u32 = 3;
pub(super) const THEN_PAUSE: Duration = Duration::from_millis(350);

/// What the planner is told when it looks before a task ends on the word of the small model (`Worker::check`). At most
/// 320 characters: a longer line of the last turn is cut.
pub(super) const END_CHECK: &str = "check: a helper did the steps above and believes everything asked is done. Compare the request part by part with the screen. All there, or by nature unseen (copied, saved, a sound): write done alone. Something missing or on the wrong thing: write only the steps for that. Do not repeat, undo or tidy up what is right";

/// So long that look may take to its first word.
const CHECK_WAIT: Duration = Duration::from_secs(4);
const CHECK_POLL: Duration = Duration::from_millis(100);
/// The screen of a check is read no sooner than this after the last step. The wait after a step ends at the first
/// evidence, on the average 0.1 s before the model says that all is done (193 recorded ends).
const CHECK_REST_MS: u64 = 600;

/// What came first: a word of the planner's, or the end of `CHECK_WAIT`.
const NEITHER: u8 = 0;
const ANSWER: u8 = 1;
const TOO_LATE: u8 = 2;

/// Sets `cancel` when `CHECK_WAIT` is over and nobody has made the returned value `ANSWER`.
fn cancel_when_late(cancel: &Arc<AtomicBool>) -> Arc<AtomicU8> {
    let first = Arc::new(AtomicU8::new(NEITHER));
    let (cancel, came) = (cancel.clone(), first.clone());
    let _ = std::thread::Builder::new()
        .name("atlas-check".into())
        .spawn(move || {
            let end = Instant::now() + CHECK_WAIT;
            while Instant::now() < end {
                if came.load(Ordering::SeqCst) != NEITHER || !pause(&cancel, CHECK_POLL) {
                    return;
                }
            }
            if comes_first(&came, TOO_LATE) {
                cancel.store(true, Ordering::SeqCst);
            }
        });
    first
}

/// Whether `what` is what came first.
fn comes_first(first: &AtomicU8, what: u8) -> bool {
    first
        .compare_exchange(NEITHER, what, Ordering::SeqCst, Ordering::SeqCst)
        .map_or_else(|was| was == what, |_| true)
}

/// The small model says that all is done, and the planner looks before that counts (`Worker::check`).
struct Check {
    began: Instant,
    /// What the task has typed.
    typed: Vec<String>,
    /// `Worker::deeds`, each in both ways.
    deeds: Vec<Deed>,
}

/// What a check came to that took `steps`; `idle`: it wrote no line that can be a command. `Err`: nobody has looked, and
/// why.
fn came_to(
    ended: &Option<End>,
    outcome: &TurnOutcome,
    steps: usize,
    idle: bool,
) -> Result<String, &'static str> {
    Ok(match (ended, outcome) {
        (Some(End::Answered(_)), _) => "answer".to_string(),
        (Some(End::Ask(_)), _) => "ask".to_string(),
        (Some(End::Fail(_)), _) => "fail".to_string(),
        (Some(End::Done(_)), _) if steps == 0 => "done".to_string(),
        (Some(End::Ignored), _) if steps == 0 => return Err("no command"),
        (Some(End::Capped(_)), _) if steps == 0 => return Err("limit"),
        (None, TurnOutcome::Done(r)) if steps == 0 && r.result.usage_limit => return Err("limit"),
        (None, TurnOutcome::Done(r)) if steps == 0 && r.result.ok && idle => {
            return Err("no command")
        }
        (None, TurnOutcome::Done(r)) if r.result.ok => format!("steps {steps}"),
        (None, _) if steps == 0 => return Err("error"),
        _ => format!("steps {steps}"),
    })
}

/// Numbers and codes only, nothing of the screen. `took`: until the planner's first word, or until it was given up.
fn log_check(req: &PlannerRequest, took: Duration, came_to: &str) {
    logfile::line(&format!(
        "[atlas-check] task {} turn {} ms {} {came_to}",
        req.epoch.0,
        req.turn.index,
        took.as_millis()
    ));
}

/// Why the rest of a batch does not run (`TurnCtx::batch_closed`).
const AFTER_OPEN: &str = "the screen changes after open, look at it first";
const AFTER_REJECTED: &str = "an earlier line of this turn did not run";

/// Sleeps `d` in small steps; `false` when `cancel` was set meanwhile.
pub(super) fn pause(cancel: &AtomicBool, d: Duration) -> bool {
    let end = Instant::now() + d;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(20)));
    }
}

impl<'a> TurnCtx<'a> {
    fn new(
        req: &'a PlannerRequest,
        refs: BTreeMap<u32, NodeId>,
        commands: &'a Sender<Command>,
        cancel: &'a AtomicBool,
        handled: &'a Handled,
        eyes: &Eyes,
        (ink, ink_seq): (Vec<InkRecord>, u32),
    ) -> TurnCtx<'a> {
        TurnCtx {
            req,
            refs,
            commands,
            cancel,
            parser: if req.turn.meanwhile.is_empty() {
                LineParser::new()
            } else {
                LineParser::going_on()
            },
            undecided: !req.turn.meanwhile.is_empty(),
            dispatched: 0,
            handled,
            batch_closed: None,
            coord_max_age: COORD_MAX_AGE,
            remembered: Vec::new(),
            feedback: Vec::new(),
            overlay_failures: 0,
            prose_lines: 0,
            unasked_shots: 0,
            acted: Vec::new(),
            targets: Vec::new(),
            pointed: Vec::new(),
            eyes: eyes.clone(),
            aimed: None,
            from_menu: false,
            refused_menus: Vec::new(),
            flushed_at: None,
            refused_done: false,
            ended: None,
            shot: None,
            shot_at: Instant::now(),
            ink,
            ink_seq,
            marks_this_turn: 0,
            changed_marks: false,
            began: Instant::now(),
            first_line: None,
            first_action: None,
            first_verb: None,
            waited: false,
            waited_ms: 0,
            said: false,
            check: None,
            deeds: Vec::new(),
            queued: Vec::new(),
            since: Since::Other,
            scrolled: false,
        }
    }

    /// A `then` line, or a line after one: kept for the next screen (`Worker::by_hand`). `false`: an
    /// ordinary line of this turn.
    fn queue(&mut self, line: usize, cmd: &Cmd) -> bool {
        if self.queued.is_empty() && !matches!(cmd, Cmd::Then(_)) {
            return false;
        }
        // Any line that was lost: also one skipped after `open`, or a bad one among the queued.
        if self.batch_closed == Some(AFTER_REJECTED) || self.lost_an_action() {
            self.feedback
                .push(format!("line {line} skipped: {AFTER_REJECTED}"));
        } else if cmd.fits_any_screen() {
            self.queued.push(cmd.clone());
        } else {
            // The numbers and pixels are this screen's: nothing after it may run either.
            self.batch_closed = Some(AFTER_REJECTED);
            self.feedback.push(format!(
                "line {line} skipped: after then, name controls with then click \"name\", not with @N or X Y"
            ));
        }
        true
    }

    fn feed(&mut self, text: &str, gate: &mut UsageGate) {
        if text == MESSAGE_END {
            return self.message_end(gate);
        }
        for p in self.parser.feed(text.as_bytes()) {
            self.handle(p, gate);
        }
    }

    /// The model's message is complete: judge the unterminated last line now instead of at the `result`
    /// event. Idempotent (the stream may say it more than once).
    fn message_end(&mut self, gate: &mut UsageGate) {
        let tail = self.parser.finish();
        if tail.is_empty() {
            return;
        }
        self.flushed_at.get_or_insert_with(Instant::now);
        for p in tail {
            self.handle(p, gate);
        }
    }

    fn flush(&mut self, gate: &mut UsageGate) {
        for p in self.parser.finish() {
            self.handle(p, gate);
        }
    }

    fn send(&mut self, c: Command) {
        if self.commands.send(c).is_err() {
            // The loop is gone: nobody is listening any more.
            self.cancel.store(true, Ordering::SeqCst);
        }
    }

    fn emit(&mut self, ev: UiEvent) {
        self.send(Command::Emit(ev));
    }

    fn end(&mut self, e: End) {
        self.ended = Some(e);
        // The task is over: stop reading, the process is retired.
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// The global frame of the element `@N` names in the snapshot the model was shown.
    fn frame_of(&self, r: &Ref) -> Result<crate::atlas::model::Rect, String> {
        let id = self
            .refs
            .get(&r.0)
            .copied()
            .ok_or_else(|| format!("@{} is not in the tree you were shown", r.0))?;
        self.req
            .snapshot
            .nodes
            .get(id.0 as usize)
            .and_then(|n| n.frame)
            .ok_or_else(|| format!("@{} has no position on screen", r.0))
    }

    fn target_point(&self, t: &Target) -> Result<(f64, f64), String> {
        match t {
            Target::Ref(r) => {
                let f = self.frame_of(r)?;
                Ok((f.x + f.w / 2.0, f.y + f.h / 2.0))
            }
            Target::Px(x, y) => point_of(self.shot.as_ref(), *x, *y),
        }
    }

    fn region_rect(&self, r: &Region) -> Result<crate::atlas::model::Rect, String> {
        match r {
            Region::Ref(r) => self.frame_of(r),
            Region::Px { x, y, w, h } => match self.shot.as_ref() {
                Some(shot) => {
                    point_of(Some(shot), *x, *y)?;
                    Ok(shot.rect_to_points(*x, *y, *w, *h))
                }
                // No picture: the numbers are screen points, like the element table's.
                None => Ok(crate::atlas::model::Rect {
                    x: *x,
                    y: *y,
                    w: *w,
                    h: *h,
                }),
            },
        }
    }

    /// Draw one item: number it, emit it, remember it.
    fn draw(&mut self, mut rec: InkRecord, style: Style) -> Result<(), String> {
        if style.aligns() && rec.shape != InkShape::Note {
            return Err(ONLY_NOTES_ALIGN.to_string());
        }
        rec.style = rec.style.changed_by(style);
        if self.marks_this_turn >= MAX_MARKS_PER_TURN {
            return Err(format!("at most {MAX_MARKS_PER_TURN} marks per turn"));
        }
        self.marks_this_turn += 1;
        self.ink_seq += 1;
        rec.id = self.ink_seq;
        self.emit(rec.event());
        self.ink.push(rec);
        Ok(())
    }

    fn rect_ink(
        &mut self,
        shape: InkShape,
        r: crate::atlas::model::Rect,
        style: Style,
    ) -> Result<(), String> {
        self.draw(InkRecord::shape(shape, r.x, r.y, r.w, r.h), style)
    }

    /// Change the mark `kN` in place and draw it again (same id: the overlay replaces it).
    fn edit_mark(&mut self, id: u32, change: impl FnOnce(&mut InkRecord)) -> Result<(), String> {
        let rec = self
            .ink
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| format!("k{id} is not on screen"))?;
        change(rec);
        let event = rec.event();
        self.changed_marks = true;
        self.emit(event);
        Ok(())
    }

    /// A size in the line's units (screenshot pixels, or screen points without one) as points.
    fn size_of(&self, w: f64, h: f64) -> (f64, f64) {
        self.shot
            .as_ref()
            .map_or((w, h), |shot| (w / shot.scale, h / shot.scale))
    }

    /// A drawing's point: a screenshot pixel, or without a screenshot a screen point (the unit of the
    /// element table), so writing on screen works without the Screen Recording grant. Clicks by
    /// coordinates still need a screenshot.
    fn ink_point(&self, x: f64, y: f64) -> Result<(f64, f64), String> {
        match self.shot.as_ref() {
            Some(_) => point_of(self.shot.as_ref(), x, y),
            None => Ok((x, y)),
        }
    }

    /// The overlay-only commands: they draw or speak on screen and never touch an app.
    fn overlay(&mut self, cmd: Cmd) -> Result<(), String> {
        let (cmd, style) = match cmd {
            Cmd::Styled(cmd, style) => (*cmd, style),
            cmd => (cmd, Style::default()),
        };
        match cmd {
            Cmd::Point { target, label } => {
                let (x, y) = self.target_point(&target)?;
                let label = label.map(|l| ui_text("", &l)).unwrap_or_default();
                self.emit(UiEvent::Point { x, y, label });
            }
            Cmd::Circle(r) => {
                let rect = self.region_rect(&r)?;
                self.rect_ink(InkShape::Circle, rect, style)?;
            }
            Cmd::Box(r) => {
                let rect = self.region_rect(&r)?;
                self.rect_ink(InkShape::Box, rect, style)?;
            }
            Cmd::Arrow { x1, y1, x2, y2 } => {
                let (ax, ay) = self.ink_point(x1, y1)?;
                let (bx, by) = self.ink_point(x2, y2)?;
                let mut rec = InkRecord::shape(InkShape::Arrow, ax, ay, 0.0, 0.0);
                (rec.x2, rec.y2) = (Some(bx), Some(by));
                self.draw(rec, style)?;
            }
            Cmd::Label { x, y, text } => {
                let (px, py) = self.ink_point(x, y)?;
                let text = ui_text("", &text);
                let mut rec = InkRecord::shape(InkShape::Label, px, py, 0.0, 0.0);
                rec.text = Some(text);
                self.draw(rec, style)?;
            }
            Cmd::Clear => {
                self.ink.clear();
                self.changed_marks = true;
                self.emit(UiEvent::InkClear);
            }
            Cmd::Note {
                x,
                y,
                w,
                h,
                text,
                size,
            } => {
                let r = self.region_rect(&Region::Px { x, y, w, h })?;
                let mut rec = InkRecord::shape(InkShape::Note, r.x, r.y, r.w, r.h);
                rec.text = Some(ui_text("", &text));
                rec.size = size.map(f64::from);
                self.draw(rec, style)?;
            }
            Cmd::Draw(px) => {
                let pts = px
                    .iter()
                    .map(|&(x, y)| self.ink_point(x, y))
                    .collect::<Result<Vec<_>, _>>()?;
                let (x0, y0) = pts
                    .iter()
                    .fold((f64::MAX, f64::MAX), |(a, b), &(x, y)| (a.min(x), b.min(y)));
                let (x1, y1) = pts
                    .iter()
                    .fold((f64::MIN, f64::MIN), |(a, b), &(x, y)| (a.max(x), b.max(y)));
                let mut rec = InkRecord::shape(InkShape::Path, x0, y0, x1 - x0, y1 - y0);
                rec.points = Some(pts);
                self.draw(rec, style)?;
            }
            Cmd::Move { id, x, y } => {
                let (px, py) = self.ink_point(x, y)?;
                self.edit_mark(id, |r| r.move_to(px, py))?;
            }
            Cmd::Resize { id, w, h, size } => {
                let (w, h) = self.size_of(w, h);
                self.edit_mark(id, |r| r.resize(w, h, size.map(f64::from)))?;
            }
            Cmd::Edit { id, text } => {
                let text = ui_text("", &text);
                self.edit_mark(id, |r| r.text = Some(text))?;
            }
            Cmd::Style { id, style } => {
                let mark = self.ink.iter().find(|r| r.id == id);
                if style.aligns() && mark.is_some_and(|r| r.shape != InkShape::Note) {
                    return Err(ONLY_NOTES_ALIGN.to_string());
                }
                self.edit_mark(id, |r| r.style = r.style.changed_by(style))?;
            }
            Cmd::Delete(id) => {
                let i = self
                    .ink
                    .iter()
                    .position(|r| r.id == id)
                    .ok_or_else(|| format!("k{id} is not on screen"))?;
                self.ink.remove(i);
                self.changed_marks = true;
                self.emit(UiEvent::InkRemove {
                    id: format!("k{id}"),
                });
            }
            Cmd::Answer { text, at } => {
                let anchor = match &at {
                    Some(Target::Ref(r)) => {
                        let f = self.frame_of(r)?;
                        // "answer ... @N" is a box around @N plus the text beside it.
                        self.rect_ink(InkShape::Box, f, style)?;
                        Some(f)
                    }
                    Some(Target::Px(x, y)) => {
                        let (px, py) = point_of(self.shot.as_ref(), *x, *y)?;
                        Some(crate::atlas::model::Rect {
                            x: px,
                            y: py,
                            w: 0.0,
                            h: 0.0,
                        })
                    }
                    None => None,
                };
                self.emit(UiEvent::Answer {
                    text: text.clone(),
                    anchor,
                });
                self.end(End::Answered(text));
            }
            _ => unreachable!("overlay() only gets overlay commands"),
        }
        Ok(())
    }

    /// An action line of this turn was rejected or skipped. Every such line left feedback, and the runtime
    /// never hears of it. A failed drawing command, an ignored sentence or a screenshot nobody asked for lost
    /// no action.
    fn lost_an_action(&self) -> bool {
        self.feedback.len() > self.overlay_failures + self.prose_lines + self.unasked_shots
    }

    /// Sleeps `d` in small steps; `false` when the turn was cancelled meanwhile.
    fn pause(&self, d: Duration) -> bool {
        pause(self.cancel, d)
    }

    /// Until the executor is done with every command sent so far, at most `HANDLED_WAIT`. `false` when
    /// the turn was cancelled meanwhile.
    fn until_handled(&self) -> bool {
        let end = Instant::now() + HANDLED_WAIT;
        while self.handled.count.load(Ordering::SeqCst) < self.dispatched as u64
            && Instant::now() < end
        {
            if !self.pause(Duration::from_millis(20)) {
                return false;
            }
        }
        true
    }

    /// Why a menu command is not even tried: its entry is not in the menu bar of the app. The user must not be asked
    /// about something that cannot be done. Once in a task for each entry: some menus fill in when they are opened,
    /// and a planner that insists is believed.
    fn not_in_menu(&mut self, cmd: &Cmd) -> Option<String> {
        let Cmd::Menu(path) = cmd else {
            return None;
        };
        let same = |p: &Vec<String>| {
            p.len() == path.len() && p.iter().zip(path).all(|(a, b)| title_matches(a, b))
        };
        // A command before it may still change what the menus hold.
        let settled = !self.from_menu
            && self.eyes.can_see()
            && !self.refused_menus.iter().any(same)
            && self.until_handled()
            && self.handled.count.load(Ordering::SeqCst) >= self.dispatched as u64;
        let pid = self.req.snapshot.app.pid;
        let near = settled.then(|| self.eyes.not_in_menu(pid, path))??;
        self.refused_menus.push(path.clone());
        let path: Vec<String> = path.iter().map(|t| format!("{t:?}")).collect();
        // No title before `YOU_WROTE`: what stands there goes into the log. The number tells the runtime's loop guard
        // another path from the same one again.
        Some(format!(
            "the menu bar has no such entry, nothing was done (wrong path {} of this task){YOU_WROTE}menu {}; the closest there: {}",
            self.refused_menus.len(),
            path.join(" > "),
            near.join(", ")
        ))
    }

    /// In a check, before anything else was done: whether `cmd` types what the task has typed before into a field that
    /// shows it.
    fn types_again(&self, cmd: &Cmd) -> bool {
        let (Cmd::Type(at, text), Some(check)) = (cmd, self.check) else {
            return false;
        };
        let s = &self.req.snapshot;
        let field = match at {
            Some(r) => self.refs.get(&r.0).copied(),
            None => s.focus,
        };
        let held = field.and_then(|id| s.nodes.get(id.0 as usize)?.value.as_deref());
        let text = text.trim();
        self.dispatched == 0
            && check.typed.iter().any(|t| t.trim() == text)
            && held.is_some_and(|v| v.contains(text))
    }

    /// What a click on a bare point hits: what the snapshot has there, else the element that is there now, else
    /// the text in the picture. Not while a password field is in use. The log gets no name.
    fn named_point(&mut self, a: &ResolvedAction) -> Option<AtPoint> {
        let (Action::ClickAt { x, y, .. }, None) = (&a.action, a.target) else {
            return None;
        };
        let (x, y) = (*x, *y);
        let s = &self.req.snapshot;
        let began = Instant::now();
        // After another command the snapshot is old: what that brought up is what this click is meant for.
        let known = self.aimed.take().or_else(|| {
            let fresh = self.dispatched == 0 || !self.eyes.can_see();
            fresh.then(|| name_in_tree(s, x, y)).flatten()
        });
        let found = known.or_else(|| {
            if s.secure_focus || !self.eyes.can_see() || !self.until_handled() {
                return None;
            }
            self.eyes.look_at(a.pid, x, y, |_| true).ok()
        });
        logfile::line(&format!(
            "[atlas-point] by={} ms={}",
            match found.as_ref().map(|f| f.by) {
                Some(By::Tree) => "tree",
                Some(By::Element) => "element",
                Some(By::Text) => "text",
                None => "none",
            },
            began.elapsed().as_millis()
        ));
        found
    }

    /// A `when` line: its elements become those of the screen that the planner was shown, and the runtime keeps it.
    fn set_trigger(&mut self, line: usize, w: When, gate: &mut UsageGate) {
        if let Some(why) = self.batch_closed {
            return self.feedback.push(format!("line {line} skipped: {why}"));
        }
        match self.trigger_of(&w) {
            Err(why) => {
                self.batch_closed = Some(AFTER_REJECTED);
                self.feedback.push(format!("line {line} invalid: {why}"));
            }
            Ok(trigger) => {
                let steps = w.steps.len() + w.otherwise.len();
                for _ in 0..steps {
                    if let Err(r) = gate.charge_step() {
                        return self.end(End::Capped(r));
                    }
                }
                self.dispatched += 1;
                // The planner lets time pass, as with a `wait`: a picture that stays is no sign that it is stuck.
                self.waited = true;
                self.waited_ms += u32::from(w.within_s) * 1000;
                self.first_action
                    .get_or_insert_with(|| self.began.elapsed());
                self.acted.push(Cmd::When(Box::new(w)));
                self.send(Command::Input(Input::Trigger {
                    epoch: self.req.epoch,
                    trigger: Box::new(trigger),
                }));
            }
        }
    }

    fn trigger_of(&self, w: &When) -> Result<Trigger, String> {
        let snap = &self.req.snapshot;
        let (on, who) = match &w.who {
            Who::Named(name) => (On::Named(name.clone()), format!("{name:?}")),
            Who::At(r) => {
                let id = (self.refs.get(&r.0).copied())
                    .ok_or_else(|| format!("@{} is not in the tree you were shown", r.0))?;
                let n = &snap.nodes[id.0 as usize];
                let name = [&n.title, &n.desc].into_iter().find(|t| !t.is_empty());
                let who = name.map_or_else(|| format!("@{}", r.0), |t| format!("{t:?}"));
                (On::Control(anchor_of(snap, id)), who)
            }
        };
        let test = match &w.test {
            Test::Is(t) => format!("is {t:?}"),
            Test::Has(t) => format!("has {t:?}"),
            Test::Number(how, n) => {
                let sign = match how {
                    Compare::Under => "<",
                    Compare::AtMost => "<=",
                    Compare::AtLeast => ">=",
                    Compare::Over => ">",
                };
                format!("{sign} {n}")
            }
            Test::Enabled => "enabled".to_string(),
            Test::Appears => "appears".to_string(),
            Test::Gone => "gone".to_string(),
        };
        let made = |steps: &[Do]| {
            let mut made = Vec::new();
            for step in steps {
                let Do::Cmd(cmd) = step else {
                    made.push(Step::PressIt);
                    continue;
                };
                let (action, anchor) = to_action(cmd, snap, &self.refs, self.shot.as_ref())?;
                let times = match cmd {
                    Cmd::KeyTimes(_, n) => usize::from(*n),
                    _ => 1,
                };
                let anchor = anchor.map(Box::new);
                made.extend(std::iter::repeat_n(Step::Do { action, anchor }, times));
            }
            Ok::<_, String>(made)
        };
        Ok(Trigger {
            what: format!("when {who} {test}"),
            on,
            test: w.test.clone(),
            within_ms: u64::from(w.within_s) * 1000,
            steps: made(&w.steps)?,
            otherwise: made(&w.otherwise)?,
        })
    }

    fn handle(&mut self, p: Parsed, gate: &mut UsageGate) {
        if self.ended.is_some() {
            return;
        }
        let (line, cmd) = match p {
            Parsed::Invalid { line, error } => {
                if error == LineError::Prose {
                    self.prose_lines += 1;
                } else {
                    self.batch_closed.get_or_insert(AFTER_REJECTED);
                }
                let mut note = format!("line {line} invalid: {}", error.describe());
                if let Some(text) = self.parser.refused(line) {
                    logfile::line(&format!(
                        "[atlas-planner] turn {} line {line} was: {}",
                        self.req.turn.index,
                        shape(text)
                    ));
                    if error != LineError::Prose {
                        note.push_str(YOU_WROTE);
                        note.push_str(text);
                    }
                }
                self.feedback.push(note);
                return;
            }
            Parsed::Cmd { line, cmd } => (line, cmd),
        };
        self.first_line.get_or_insert_with(|| self.began.elapsed());
        self.first_verb.get_or_insert_with(|| verb_of(&cmd));
        // The first line decides; the runtime hears it before any command that may lean on those words.
        if std::mem::take(&mut self.undecided) {
            self.send(Command::Input(Input::PlannerHeard {
                epoch: self.req.epoch,
                for_atlas: cmd != Cmd::Ignore,
            }));
        }
        if cmd == Cmd::Ignore && !self.req.turn.meanwhile.is_empty() {
            // With nothing after it the task goes on with the next turn, as after a wait.
            self.waited = true;
            return;
        }
        // Nobody would look before a `then` presses what the task may have pressed already.
        if self.check.is_some() && matches!(cmd, Cmd::Then(_) | Cmd::When(_)) {
            self.batch_closed.get_or_insert(AFTER_REJECTED);
            self.feedback.push(format!(
                "line {line} skipped: no then and no when in this turn, look at the new screen first"
            ));
            return;
        }
        if self.queue(line, &cmd) {
            return;
        }
        // An answer written before its commands ran, or after one that never did, is a guess: the planner
        // looks at the result first.
        if matches!(cmd, Cmd::Answer { .. }) {
            let why = if self.lost_an_action() {
                self.refused_done = true;
                "an earlier line of this turn was rejected, fix it and look at the screen"
            } else if self.dispatched > 0 {
                "look at the result of your commands first, then answer"
            } else {
                ""
            };
            if !why.is_empty() {
                self.feedback
                    .push(format!("line {line} answer not taken: {why}"));
                return;
            }
        }
        if cmd.is_overlay() {
            if let Err(why) = self.overlay(cmd) {
                // An alignment that cannot be is a word too many: without it the mark is drawn, so a `done` waits.
                if why != ONLY_NOTES_ALIGN {
                    self.overlay_failures += 1;
                }
                self.feedback.push(format!("line {line} invalid: {why}"));
            }
            return;
        }
        match cmd {
            Cmd::Wait(ms) => {
                self.waited = true;
                // Nothing after a rejected command runs, so there is nothing to wait for.
                if self.batch_closed != Some(AFTER_REJECTED) && self.until_handled() {
                    self.waited_ms += u32::from(ms);
                    self.pause(Duration::from_millis(u64::from(ms)));
                }
            }
            Cmd::Remember(t) => {
                // Like a wait: something was done, and the task goes on.
                self.waited = true;
                self.remembered.push(t);
            }
            Cmd::Say(_) if self.check.is_some() && self.dispatched == 0 => {}
            Cmd::Say(t) => {
                self.said = true;
                let text = ui_text("Atlas: ", &t);
                self.send(Command::Emit(UiEvent::Transcript {
                    session: None,
                    text,
                    stage: TranscriptStage::Final,
                }));
                self.send(Command::Emit(UiEvent::Say {
                    text: ui_text("", &t),
                    kind: SayKind::Say,
                }));
            }
            Cmd::Done(s) => {
                // Every line the port rejected or skipped this turn left feedback, and the runtime never
                // hears of those lines: a `done` after one would end the task with nothing done. The
                // turn replans instead, and the feedback (plus this note) reaches the next one. A
                // failed drawing command or an ignored sentence lost no action, so neither counts. A refused
                // screenshot counts when it was all the turn did: the `done` may be about it.
                let only_a_shot = self.unasked_shots > 0 && self.dispatched == 0;
                if !self.lost_an_action() && !only_a_shot {
                    self.end(End::Done(s));
                } else {
                    self.refused_done = true;
                    self.feedback.push(format!(
                        "line {line} done not taken: an earlier line of this turn was rejected, fix it and look at the screen"
                    ));
                }
            }
            Cmd::Ignore => self.end(End::Ignored),
            Cmd::Fail(s) => self.end(End::Fail(s)),
            Cmd::Ask(s) => self.end(End::Ask(s)),
            Cmd::When(w) => self.set_trigger(line, *w, gate),
            shot @ Cmd::Screenshot(_)
                if !wants_screenshot(&self.req.msg, &self.req.turn.memory) =>
            {
                self.unasked_shots += 1;
                self.acted.push(shot);
                self.feedback.push(format!(
                    "line {line} not run: the user asked for no screenshot; you get a new picture every turn anyway"
                ));
            }
            action => {
                if let Some(why) = self.batch_closed {
                    // A line that could not have run anyway is told as that.
                    let own =
                        to_action(&action, &self.req.snapshot, &self.refs, self.shot.as_ref())
                            .err();
                    self.feedback.push(match own {
                        Some(e) => format!("line {line} invalid: {e}"),
                        None => format!("line {line} skipped: {why}"),
                    });
                    return;
                }
                let by_coordinates = matches!(
                    action,
                    Cmd::ClickPx { .. }
                        | Cmd::ClickWith { .. }
                        | Cmd::Drag { .. }
                        | Cmd::DragTo { .. }
                        | Cmd::ScrollPx { .. }
                        | Cmd::DoubleClick(_)
                        | Cmd::Hover(Target::Px(..))
                );
                if by_coordinates && self.shot_at.elapsed() > self.coord_max_age {
                    self.batch_closed = Some(AFTER_REJECTED);
                    self.feedback.push(format!(
                        "line {line} skipped: the screenshot is {}s old and the screen may have changed; look at the new one",
                        self.shot_at.elapsed().as_secs()
                    ));
                    return;
                }
                if self.types_again(&action) {
                    self.batch_closed = Some(AFTER_REJECTED);
                    self.feedback.push(format!(
                        "line {line} not run: the field holds that text already, nothing was typed"
                    ));
                    return;
                }
                if let Some(why) = self.not_in_menu(&action) {
                    self.batch_closed = Some(AFTER_REJECTED);
                    self.feedback.push(format!("line {line} not run: {why}"));
                    return;
                }
                match to_action(&action, &self.req.snapshot, &self.refs, self.shot.as_ref()) {
                    Err(why) => {
                        self.batch_closed = Some(AFTER_REJECTED);
                        self.feedback.push(format!("line {line} invalid: {why}"));
                    }
                    Ok((resolved, anchor)) => {
                        if let Err(r) = gate.charge_step() {
                            return self.end(End::Capped(r));
                        }
                        let times = match action {
                            Cmd::KeyTimes(_, n) => n,
                            _ => 1,
                        };
                        let point = self.named_point(&resolved);
                        let deed = Deed::of(&resolved, &self.req.snapshot, point.as_ref());
                        let again = |d: &Deed| {
                            self.check
                                .is_some_and(|c| c.deeds.iter().any(|done| done.is(d)))
                        };
                        if deed.as_ref().is_some_and(again) {
                            self.batch_closed = Some(AFTER_REJECTED);
                            self.feedback.push(format!(
                                "line {line} not run: that was done a moment ago, look at this newer screen first"
                            ));
                            return;
                        }
                        self.deeds.extend(deed);
                        let anchor = anchor.or_else(|| point.as_ref().map(AtPoint::anchor));
                        self.pointed.extend(point.map(|p| (self.acted.len(), p)));
                        self.since = self.since.and(verb_of(&action), self.dispatched == 0);
                        self.scrolled |= may_scroll(&action);
                        self.dispatched += usize::from(times);
                        self.first_action
                            .get_or_insert_with(|| self.began.elapsed());
                        if matches!(action, Cmd::Open(_) | Cmd::Spotlight(_) | Cmd::OpenUrl(_)) {
                            self.batch_closed = Some(AFTER_OPEN);
                        }
                        self.acted.push(action);
                        self.targets.extend(resolved.target);
                        // Each press is vetted and stoppable on its own.
                        for _ in 0..times {
                            self.send(Command::Input(Input::Action {
                                action: resolved.clone(),
                                snap: self.req.snapshot.id,
                                anchor: anchor.clone(),
                                epoch: self.req.epoch,
                            }));
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// The worker
// ---------------------------------------------------------------------------------------

enum Job {
    Turn {
        req: Box<PlannerRequest>,
        cancel: Arc<AtomicBool>,
    },
    /// `PlannerPort::speculate`.
    Speculate(Box<PlannerRequest>),
    Stop,
}

/// What `cancel` reaches: the running job's flag and its process.
#[derive(Default)]
struct Current {
    cancel: Option<Arc<AtomicBool>>,
    killer: Option<Killer>,
}

struct Worker {
    cfg: ProcessConfig,
    commands: Sender<Command>,
    clock: Arc<dyn Clock>,
    current: Arc<Mutex<Current>>,
    gate: UsageGate,
    store: Option<FileUsageStore>,
    data_dir: Option<PathBuf>,
    /// The task's planner (turn 0 onward).
    process: Option<Box<dyn Planner>>,
    /// Turns the process of the current turn has answered: set to 0 wherever a turn gets a process
    /// other than `process`, counted up when it is kept as `process`.
    process_turns: u32,
    spare: Option<Box<dyn Planner>>,
    /// What answers turns: the settings' choice, read when a task starts.
    choice: PlannerChoice,
    default_choice: PlannerChoice,
    /// The settings' planner effort, read when a task starts (and at startup for the first spare).
    effort: String,
    /// The keys for `api:` planners, read when one is asked.
    keys: Keys,
    /// How long the primary may be silent before the warm spare is asked too (zero: never; read
    /// when a task starts, and zero without a data dir to read it from).
    hedge_after: Duration,
    capturer: Option<Arc<dyn Capturer>>,
    eyes: Eyes,
    cache: Arc<ShotCache>,
    /// What the model has drawn in this task, and the id counter of its drawings.
    ink: Vec<InkRecord>,
    ink_seq: u32,
    /// When `spare` was started (for the log: how long it had to boot).
    spare_since: Option<Instant>,
    warm_spare: bool,
    spare_failed: bool,
    /// How long the executor's latest accessibility read took (`PlannerPort::snapshot_took`), for the
    /// turn line.
    snapshot_ms: Arc<AtomicU64>,
    /// Bad lines of the last turn, for the next one.
    feedback: Vec<String>,
    /// What the task asked to `remember`, shown in every later turn of it.
    remembered: Facts,
    /// The request `remembered` belongs to, and the same of the task before it (`recall`).
    remembered_for: String,
    remembered_before: (String, Facts),
    /// The last turn of this task held no command at all (only a `say`, or nothing).
    idle_turn: bool,
    /// Asked whether the result is there, the planner answered in words and no command.
    words_when_asked: bool,
    /// Notices a planner that goes round in circles.
    rounds: Rounds,
    /// Finds a control by name without the planner (`hand`).
    hand: FastHand,
    tracer: Tracer,
    /// What the planner wrote for the screen that comes next, a `Cmd::Then` first; and how often that
    /// control was looked for so far.
    queued: Vec<Cmd>,
    /// The screen those lines were written on, and whether everything done since was seen to work.
    queued_on: Seen,
    queued_unverified: bool,
    looked: u32,
    /// The task that is being done without the planner, once it had its first step (`by_steps`).
    steps: Option<Steps>,
    /// Something was done since a planner last saw the screen.
    unseen: bool,
    /// The turn that begins is the planner's look before the task ends on the small model's word: once in a task, for
    /// from there on the planner leads. It is a turn like any other, on the screen the model had, with `END_CHECK` among
    /// its notes. Its `done` ends the task as the model's would have, and so does everything that is no answer: nobody
    /// to ask, an error, no word within `CHECK_WAIT`, or a `fail`. What the task has done it does not repeat (`Deed`).
    check: Option<Check>,
    /// The model said so on a screen that was read right after the last step (`CHECK_REST_MS`): the check is due on the
    /// next one, and the model is not asked again.
    rests: bool,
    /// The presses, keys, menu items, drags and addresses of the task so far, whoever chose them.
    deeds: Vec<Deed>,
    /// The process whose screen the last turn was about, of whatever task; and whether it is another one now.
    front: Option<i32>,
    arrived: bool,
    /// Reads the menu bar for the questions that offer commands.
    menu: Option<MenuReader>,
    /// The menu paths of this task that were refused because they are not in the menu bar (`TurnCtx::not_in_menu`).
    refused_menus: Vec<Vec<String>>,
    /// How many commands of this turn the executor is done with.
    handled: Arc<Handled>,
    /// The missing Screen Recording grant was already told to the user (once per task: reset when a
    /// task's first turn starts).
    no_capture_warned: bool,
    /// The process that was asked a first turn ahead of time, until a turn adopts it, a newer
    /// speculation replaces it or it grows too old.
    pending: Option<Speculation>,
    /// Whether each of the latest speculations was discarded (newest last); see `BREAKER_WINDOW`.
    spec_outcomes: std::collections::VecDeque<bool>,
    /// The breaker's pause: no speculation before this time of the port's clock.
    spec_paused_until_ms: u64,
}

/// Retire a process off the critical path: the signal goes out now (a no-op the second time), the
/// reaping waits for a thread of its own. Atlas dying meanwhile is covered by the process's watchdog
/// (see `process.rs`).
fn reap(mut old: Box<dyn Planner>) {
    if let Some(k) = old.killer() {
        k.kill();
    }
    let _ = std::thread::Builder::new()
        .name("atlas-reap".into())
        .spawn(move || old.kill());
}

/// The first-turn message of a request, with what the turn needs besides it: the screenshot its pixel
/// coordinates refer to, and how the capture went (for the log).
struct Prepared {
    text: String,
    refs: BTreeMap<u32, NodeId>,
    jpeg: Option<Vec<u8>>,
    shot: Option<Shot>,
    shot_at: Instant,
    capture_ms: u32,
    encode_ms: u32,
    prefetch_hit: bool,
    /// The capture failed for want of the Screen Recording grant. Said by the turn that uses this
    /// message, not by `prepare`: a speculation has no task to warn about, and one that is adopted
    /// still owes its task the warning.
    no_permission: bool,
}

/// A process that was asked the first turn ahead of it, waiting to be adopted by the turn that
/// starts for the same words on the same screen. Nothing it answers reaches the runtime meanwhile: its
/// output is not read until the turn adopts it.
struct Speculation {
    proc: Box<dyn Planner>,
    req: PlannerRequest,
    message: Prepared,
    /// When it was asked, by the wall clock (the expiry timer) and by the port's clock (its age).
    at: Instant,
    at_ms: u64,
}

/// A speculation older than this is not adopted.
const SPECULATION_MAX_AGE: Duration = Duration::from_millis(3000);
/// While a speculation is pending the worker looks at its process this often.
const SPECULATION_POLL: Duration = Duration::from_millis(100);
/// The breaker looks at this many of the latest speculations ...
const BREAKER_WINDOW: usize = 5;
/// ... and pauses speculating when this many of them were discarded ...
const BREAKER_DISCARDS: usize = 4;
/// ... for this long (the port's clock).
const BREAKER_PAUSE_MS: u64 = 10 * 60 * 1000;

/// A line of the earlier-turns history the runtime hands over: `turn <k>: ...` (`runtime::history_line`).
fn is_history_line(l: &str) -> bool {
    l.strip_prefix("turn ").is_some_and(|rest| {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        digits > 0 && rest[digits..].starts_with(": ")
    })
}

impl Worker {
    fn run(mut self, jobs: Receiver<Job>) {
        // The saved planner choice before the first spare boots: else the first spare is one of the default
        // planner, which may not even be installed.
        self.reload_settings();
        self.ensure_spare();
        loop {
            // A speculation nobody adopts must not linger (it is a process that holds the screen's
            // text), and one that exited is reaped (a zombie is "alive" to `kill(pid, 0)`): while one is
            // pending the wait for a job is cut short to look at it.
            let job = match self.pending.as_ref() {
                Some(spec) => {
                    let left = SPECULATION_MAX_AGE
                        .saturating_sub(spec.at.elapsed())
                        .min(SPECULATION_POLL);
                    match jobs.recv_timeout(left) {
                        Ok(job) => job,
                        Err(RecvTimeoutError::Timeout) => {
                            self.check_speculation();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                None => match jobs.recv() {
                    Ok(job) => job,
                    Err(_) => break,
                },
            };
            match job {
                Job::Stop => break,
                Job::Turn { req, cancel } => self.turn(&req, &cancel),
                Job::Speculate(req) => self.speculate(*req),
            }
        }
        // A speculation still pending is written off like any other (killed, its call counted, logged).
        // Dropping the worker kills the rest of the processes.
        if let Some(spec) = self.pending.take() {
            self.discard_speculation(spec, "stopped");
        }
    }

    /// The settings read when a task starts: the day's cap, the planner, the hedge time.
    fn reload_settings(&mut self) {
        let Some(dir) = self.data_dir.clone() else {
            return;
        };
        self.gate.set_limits(load_limits(&dir));
        let choice = chosen(&dir).unwrap_or_else(|| self.default_choice.clone());
        if choice != self.choice {
            logfile::line(&format!("[atlas-planner] planner is now {}", choice.id()));
            self.choice = choice;
        }
        let effort = load_planner_effort(&dir);
        if effort != self.effort {
            logfile::line(&format!("[atlas-planner] planner effort is now {effort}"));
            self.effort = effort;
        }
        self.hedge_after = load_hedge_after(&dir);
        self.hand.refresh();
    }

    /// What a warm spare/list process must answer to be reused: the choice and its effort.
    fn wanted_id(&self) -> String {
        format!("{}|{}", self.choice.id(), self.effort)
    }

    /// The first-turn message of `req` (its screenshot included). `ahead`: it is built for a speculative
    /// start, before the turn: the previous task's feedback is not its (the turn that starts clears
    /// it), and the marks that turn will have dropped are not listed.
    fn prepare(&mut self, req: &PlannerRequest, now: u64, ahead: bool) -> Prepared {
        // A fresh screenshot of the app being driven, every turn. Any failure, a missing Screen Recording
        // grant included, runs this turn on the element table alone: Atlas stays useful without vision,
        // and the user is told once per run how to grant it.
        // The session memory is the runtime's: one line per task, oldest first, rendered as it came.
        let memory = req.turn.memory.clone();
        // The runtime hands the earlier turns' history over ahead of the last turn's notes, in one
        // list; the message gives the history a section of its own.
        let (history, mut last_turn): (Vec<String>, Vec<String>) = req
            .turn
            .last_turn
            .iter()
            .cloned()
            .partition(|l| is_history_line(l));
        let pid = req.snapshot.app.pid;
        // Grabbed ahead at the executor's `TakeSnapshot` when there was time; otherwise taken now.
        let prefetched = (self.capturer.as_ref()).and_then(|c| self.cache.take(pid, || c.asking()));
        let prefetch_hit = prefetched.is_some();
        let captured = match prefetched {
            Some((at, s)) => Some(Ok((at, s))),
            None => self
                .capturer
                .as_ref()
                .map(|c| c.capture(Some(pid)).map(|s| (Instant::now(), s))),
        };
        let mut no_permission = false;
        let (shot, shot_at) = match captured {
            Some(Ok((at, s))) => (Some(s), at),
            Some(Err(CaptureError::NoPermission)) => {
                logfile::line(&format!(
                    "[atlas-planner] turn {} no screenshot: Screen Recording not granted",
                    req.turn.index
                ));
                no_permission = true;
                last_turn.push(
                    "no screenshot (Screen Recording not granted); use the element table"
                        .to_string(),
                );
                (None, Instant::now())
            }
            Some(Err(e)) => {
                logfile::line(&format!(
                    "[atlas-planner] turn {} no screenshot: {}",
                    req.turn.index,
                    e.say()
                ));
                last_turn
                    .push("the screenshot failed this turn; use the element table".to_string());
                (None, Instant::now())
            }
            None => (None, Instant::now()),
        };
        let (capture_ms, encode_ms) = shot
            .as_ref()
            .map_or((0, 0), |s| (s.capture_ms, s.encode_ms));
        if !ahead {
            last_turn.append(&mut self.feedback);
            last_turn.extend(self.rounds.look(Screen::of(&req.snapshot, shot.as_ref())));
        }
        let vision = VisionInput {
            shot_px: shot.as_ref().map(|s| (s.px_w, s.px_h)),
            ink: self
                .ink
                .iter()
                .filter(|r| !ahead || r.persists())
                .map(|r| r.describe(shot.as_ref()))
                .collect(),
            window_only: shot
                .as_ref()
                .filter(|s| s.cropped)
                .map(|_| req.snapshot.app.name.clone()),
            memory,
            history,
            remembered: if ahead {
                Vec::new()
            } else {
                self.remembered.all().to_vec()
            },
        };
        let msg = vision_message(
            TurnInput {
                snapshot: req.snapshot.clone(),
                epoch: req.epoch,
                now_ms: now,
                since: None,
                events: Vec::new(),
                transcript: transcript_of(req),
                last_turn,
                user_interacted: req.turn.user_interacted,
            },
            &vision,
        );
        let jpeg = shot.as_ref().map(|s| s.jpeg.clone());
        Prepared {
            text: msg.text,
            refs: msg.refs,
            jpeg,
            shot,
            shot_at,
            capture_ms,
            encode_ms,
            prefetch_hit,
            no_permission,
        }
    }

    /// The runtime expects a turn for `req` to start in a moment. Ask a warm spare its first turn
    /// now and keep the process aside (`pending`); nothing it answers is read before the turn adopts it,
    /// so no action can run before the final's own start. Does nothing (nothing sent, nothing counted)
    /// when the setting is off, the planner is not `claude`, no spare is alive, the day cap lacks room
    /// for this call and the turn's, or the breaker is open.
    fn speculate(&mut self, req: PlannerRequest) {
        if self
            .data_dir
            .as_deref()
            .is_some_and(|d| !load_speculative_start(d))
        {
            return;
        }
        self.reload_settings();
        let now = self.clock.now_ms();
        if !matches!(self.choice, PlannerChoice::Claude { .. })
            || now < self.spec_paused_until_ms
            // Room for this call and the turn, and for writing off the pending speculation it replaces.
            || !self.gate.room_for(now, 2 + u32::from(self.pending.is_some()))
        {
            return;
        }
        let wanted = self.wanted_id();
        let live = self
            .spare
            .as_mut()
            .is_some_and(|p| p.process_mut().is_some() && p.is_alive() && p.id() == wanted);
        if !live {
            return;
        }
        if let Some(old) = self.pending.take() {
            self.discard_speculation(old, "superseded");
        }
        let message = self.prepare(&req, now, true);
        let Some(mut spare) = self.spare.take().filter_mut_alive() else {
            self.ensure_spare();
            return;
        };
        let spare_age_ms = self.spare_since.map(|t| t.elapsed().as_millis());
        let line = match message.jpeg.as_deref() {
            Some(j) => user_message_with_image(&message.text, j),
            None => user_message(&message.text),
        };
        // `send_line` kills the process when it cannot write.
        if !matches!(spare.process_mut().map(|p| p.send_line(line)), Some(Ok(()))) {
            logfile::line("[atlas-planner] speculative start could not write to the spare");
            self.ensure_spare();
            return;
        }
        logfile::line(&format!(
            "[atlas-planner] speculating spare_age_ms={spare_age_ms:?}"
        ));
        self.pending = Some(Speculation {
            proc: spare,
            req,
            message,
            at: Instant::now(),
            at_ms: now,
        });
        // The next turn's (or speculation's) process starts booting now.
        self.ensure_spare();
    }

    /// A pending speculation whose process exited, or that nobody adopted in time, is discarded.
    fn check_speculation(&mut self) {
        let Some(mut spec) = self.pending.take() else {
            return;
        };
        if !spec.proc.is_alive() {
            self.discard_speculation(spec, "dead");
        } else if spec.at.elapsed() >= SPECULATION_MAX_AGE {
            self.discard_speculation(spec, "age");
        } else {
            self.pending = Some(spec);
        }
    }

    /// The pending speculation when the turn for `req` may adopt it; otherwise it is discarded (the
    /// reason is logged) and `None`.
    fn adoptable_speculation(&mut self, req: &PlannerRequest) -> Option<Speculation> {
        let mut spec = self.pending.take()?;
        let reason = if spec.req.msg != req.msg {
            "text"
        } else if spec.req.snapshot.id != req.snapshot.id {
            "snapshot"
        } else if req.turn.index != 0 || req.turn.continued || !req.turn.last_turn.is_empty() {
            "notes"
        } else if self.clock.now_ms().saturating_sub(spec.at_ms)
            > SPECULATION_MAX_AGE.as_millis() as u64
            || spec.at.elapsed() > SPECULATION_MAX_AGE
        {
            "age"
        } else if !spec.proc.is_alive() {
            "dead"
        } else {
            return Some(spec);
        };
        self.discard_speculation(spec, reason);
        None
    }

    /// Kill a speculation nobody used. The call it made is counted (it was paid for); the log line
    /// carries a code only, never the words.
    fn discard_speculation(&mut self, spec: Speculation, reason: &str) {
        reap(spec.proc);
        self.gate.count_extra(self.clock.now_ms());
        self.save_usage();
        logfile::line(&format!(
            "[atlas-planner] speculation discarded reason={reason}"
        ));
        // One the hand made needless says nothing about how well speculation guesses.
        if reason != "hand" {
            self.record_speculation(true);
        }
    }

    /// The breaker: after `BREAKER_DISCARDS` discards among the latest `BREAKER_WINDOW` speculations,
    /// speculating pauses for `BREAKER_PAUSE_MS` of the port's clock.
    fn record_speculation(&mut self, discarded: bool) {
        self.spec_outcomes.push_back(discarded);
        while self.spec_outcomes.len() > BREAKER_WINDOW {
            self.spec_outcomes.pop_front();
        }
        if self.spec_outcomes.iter().filter(|d| **d).count() >= BREAKER_DISCARDS {
            self.spec_outcomes.clear();
            self.spec_paused_until_ms = self.clock.now_ms() + BREAKER_PAUSE_MS;
            logfile::line("[atlas-planner] speculation paused: too many discards");
        }
    }

    /// A fresh planner of the current choice.
    fn spawn_planner(&self) -> Result<Box<dyn Planner>, String> {
        let id = self.wanted_id();
        // An effort above low thinks before its first word; a configured timeout longer than that stays.
        let (first, whole) = thinking_timeouts(&self.effort).unwrap_or_default();
        let first_delta_timeout = self.cfg.first_delta_timeout.max(first);
        let turn_timeout = self.cfg.turn_timeout.max(whole);
        match &self.choice {
            PlannerChoice::Claude { model } => {
                let cfg = ProcessConfig {
                    model: model.clone(),
                    effort: self.effort.clone(),
                    first_delta_timeout,
                    turn_timeout,
                    ..self.cfg.clone()
                };
                Ok(Box::new(ClaudeBackend::new(
                    PlannerProcess::spawn(&cfg)?,
                    &id,
                )))
            }
            PlannerChoice::Chatgpt { model } => {
                let (first, whole) = self.times();
                Ok(Box::new(
                    Codex::new(
                        model,
                        &self.effort,
                        &self.cfg.system_prompt,
                        &self.cfg.run_base,
                    )
                    // Its answer comes in one piece.
                    .with_timeouts(whole.max(first), whole),
                ))
            }
            PlannerChoice::Api { model, base_url } => {
                let origin = origin_of(base_url).ok_or("no address is set")?;
                let key = self.keys.get(&origin)?;
                let chat = Chat::api(model, base_url, &self.cfg.system_prompt, key)?;
                Ok(Box::new(self.timed(chat.with_effort(&self.effort))))
            }
            PlannerChoice::Local { model, base_url } => {
                let chat = Chat::local(model, base_url, &self.cfg.system_prompt)?;
                Ok(Box::new(self.timed(chat.with_effort(&self.effort))))
            }
            PlannerChoice::None => Err("no planner is chosen".to_string()),
        }
    }

    /// To the first word and to the end, for a planner that is no `claude`. An effort above low needs longer.
    fn times(&self) -> (Duration, Duration) {
        let (first, whole) = thinking_timeouts(&self.effort).unwrap_or_default();
        (first.max(CHAT_FIRST_WORD), whole.max(CHAT_WHOLE))
    }

    fn timed(&self, chat: Chat) -> Chat {
        let (first, whole) = self.times();
        chat.with_timeouts(first, whole)
    }

    fn ensure_spare(&mut self) {
        // Only a `claude` process is worth keeping warm, not a chat endpoint; a spare of another model is no spare.
        let wanted = self.wanted_id();
        if !self.warm_spare
            || !matches!(self.choice, PlannerChoice::Claude { .. })
            || self
                .spare
                .as_mut()
                .is_some_and(|p| p.is_alive() && p.id() == wanted)
        {
            return;
        }
        match self.spawn_planner() {
            Ok(p) => {
                self.spare = Some(p);
                self.spare_since = Some(Instant::now());
                self.spare_failed = false;
            }
            Err(e) => {
                if !self.spare_failed {
                    logfile::line(&format!("[atlas-planner] no warm planner process: {e}"));
                }
                self.spare_failed = true;
            }
        }
    }

    /// The process for this turn, and which kind it is. Every turn takes the warm spare when it is
    /// alive and of the wanted id: a replan turn carries a full render and screenshot of its own, so
    /// the task's earlier conversation is of no use, and a process that keeps it grows every turn
    /// (slower first token, and in the end a compaction stall). The process that ran the previous turn
    /// is killed after the swap and the next spare starts booting. With no spare alive the task's
    /// process answers again (a later turn, `MAX_TURNS_PER_PROCESS` in all) or a new one starts (the
    /// first turn, or a process that has had its share: it is reaped first).
    fn take_process(&mut self, turn: u32) -> (Result<Box<dyn Planner>, String>, TurnProcess) {
        let spare_age_ms = self.spare_since.map(|t| t.elapsed().as_millis());
        let wanted = self.wanted_id();
        let taken = self.spare.take();
        // Why a cold start was needed, for the log.
        let source = match &taken {
            None => "cold (no spare)",
            Some(p) if p.id() != wanted => "cold (spare of another planner)",
            Some(_) => "cold (the spare had died)",
        };
        let spare = taken.filter(|p| p.id() == wanted).filter_mut_alive();
        let previous = self.process.take().filter_mut_alive();
        let picked = match spare {
            Some(p) => {
                if let Some(old) = previous {
                    reap(old);
                }
                logfile::line(&format!(
                    "[atlas-planner] turn {turn} takes: spare spare_age_ms={spare_age_ms:?}"
                ));
                (Ok(p), TurnProcess::Spare)
            }
            None => match previous {
                Some(p) if turn > 0 && self.process_turns < MAX_TURNS_PER_PROCESS => {
                    logfile::line(&format!(
                        "[atlas-planner] turn {turn} reuses the task process (no spare)"
                    ));
                    (Ok(p), TurnProcess::Reused)
                }
                Some(p) if turn > 0 => {
                    reap(p);
                    logfile::line(&format!(
                        "[atlas-planner] turn {turn} takes: cold (task process served {} turns)",
                        self.process_turns
                    ));
                    (self.spawn_planner(), TurnProcess::Cold)
                }
                _ => {
                    logfile::line(&format!(
                        "[atlas-planner] turn {turn} takes: {source} spare_age_ms={spare_age_ms:?}"
                    ));
                    (self.spawn_planner(), TurnProcess::Cold)
                }
            },
        };
        if picked.1 != TurnProcess::Reused {
            self.process_turns = 0;
        }
        // The next turn's process starts booting now.
        self.ensure_spare();
        picked
    }

    fn save_usage(&self) {
        if let Some(s) = &self.store {
            s.save(&self.gate.day());
        }
    }

    fn emit(&self, ev: UiEvent) {
        let _ = self.commands.send(Command::Emit(ev));
    }

    /// The task is over: say `say` (the speech bubble's text and kind, if there is anything to say),
    /// report how it ended (`end`, the runtime's session memory), tell the runtime the planner is done,
    /// retire the process.
    fn finish_saying(&mut self, epoch: Epoch, end: PlannerEnd, say: Option<(String, SayKind)>) {
        self.process = None;
        if let Some((text, kind)) = say {
            self.emit(UiEvent::Say { text, kind });
        }
        let _ = self
            .commands
            .send(Command::Input(Input::PlannerEnded { epoch, end }));
        let _ = self
            .commands
            .send(Command::Input(Input::PlannerDone { epoch }));
        self.ensure_spare();
    }

    /// The task could not run or finish: `sentence` is all the user reads (the cause is logged by the
    /// caller, codes only for a refusal).
    fn fail_with(&mut self, epoch: Epoch, sentence: &str) {
        self.finish_saying(
            epoch,
            PlannerEnd::Failed(sentence.to_string()),
            Some((sentence.to_string(), SayKind::Error)),
        );
    }

    /// The `done` command: the runtime takes it only after every command of the turn was delivered and
    /// verified (`Input::PlannerSaidDone`), and alone says "Done" (or the `summary`) then, and records
    /// the task in the session memory. Nothing is said or reported here.
    fn finish_done(&mut self, epoch: Epoch, summary: Option<String>) {
        self.process = None;
        let _ = self
            .commands
            .send(Command::Input(Input::PlannerSaidDone { epoch, summary }));
        self.ensure_spare();
    }

    fn finish_with(&mut self, epoch: Epoch, end: End) {
        match end {
            End::Answered(text) => {
                self.emit(UiEvent::Transcript {
                    session: None,
                    text: ui_text("Atlas: ", &text),
                    stage: TranscriptStage::Final,
                });
                let said = ui_text("", &text);
                self.finish_saying(
                    epoch,
                    PlannerEnd::Answered(Some(said.clone())),
                    Some((said, SayKind::Say)),
                );
            }
            End::Done(summary) => self.finish_done(
                epoch,
                summary
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| ui_text("", s)),
            ),
            End::Fail(r) => {
                let reason = ui_text("", &r);
                self.finish_saying(
                    epoch,
                    PlannerEnd::Failed(reason.clone()),
                    Some((reason, SayKind::Error)),
                );
            }
            End::Ask(q) => {
                let question = ui_text("", &q);
                self.finish_saying(
                    epoch,
                    PlannerEnd::Asked(question.clone()),
                    Some((question, SayKind::Ask)),
                );
            }
            End::Capped(r) => self.refused(epoch, r),
            End::Ignored => {
                // A quiet line, so a wrongly ignored instruction is visible and can be said again.
                self.emit(UiEvent::Transcript {
                    session: None,
                    text: NOT_FOR_ME.to_string(),
                    stage: TranscriptStage::Final,
                });
                // Not a task: the runtime must not remember it.
                self.finish_saying(epoch, PlannerEnd::Ignored, None);
            }
        }
    }

    /// Nobody has looked, for `why`: the task ends as the small model said.
    fn end_unchecked(&mut self, req: &PlannerRequest, check: &Check, why: &str) {
        log_check(req, check.began.elapsed(), &format!("none ({why})"));
        self.tracer.to.said("hand");
        self.finish_with(req.epoch, End::Done(None));
    }

    /// The usage gate (or a hit usage limit) ended the task: the plain sentence for the user, the
    /// code for the log.
    fn refused(&mut self, epoch: Epoch, r: Refusal) {
        logfile::line(&format!("[atlas-planner] task {} refused ({r:?})", epoch.0));
        self.fail_with(epoch, r.describe());
    }

    /// One turn: a call that failed before the turn did anything is made once more (one slow or
    /// overloaded answer must not end a task of twenty turns).
    fn turn(&mut self, req: &PlannerRequest, cancel: &Arc<AtomicBool>) {
        self.tracer.begin(req);
        if self.attempt(req, cancel, false) && pause(cancel, RETRY_PAUSE) {
            logfile::line(&format!(
                "[atlas-planner] turn {} is asked again",
                req.turn.index
            ));
            self.attempt(req, cancel, true);
        }
    }

    /// What the task of `req` remembered: its own facts when it goes on, nothing when it is new. The facts
    /// of the task before it are kept once, for "continue" after another task ran in between.
    fn recall(&mut self, req: &PlannerRequest) {
        if !req.turn.continued && self.remembered_for == req.msg {
            // The same new task started once more (a takeover before it acted).
            self.remembered = Facts::default();
            return;
        }
        // An answered question and a wish said meanwhile are added to the request.
        let own = |request: &str| {
            req.turn.continued
                && !request.is_empty()
                && req.msg.strip_prefix(request).is_some_and(|rest| {
                    rest.is_empty()
                        || rest.starts_with(ANSWER_MARK)
                        || rest.starts_with(MEANWHILE_MARK)
                })
        };
        if !own(&self.remembered_for) {
            let before = (
                std::mem::take(&mut self.remembered_for),
                std::mem::take(&mut self.remembered),
            );
            let older = std::mem::replace(&mut self.remembered_before, before);
            if own(&older.0) {
                self.remembered = older.1;
            }
        }
        self.remembered_for = req.msg.clone();
    }

    /// The turn without the planner: a request that is one plain click, or the lines the planner wrote for
    /// this screen before it saw it. Only the element comes from the hand; its click is dispatched like a
    /// line of the planner's, with everything that vets and verifies those. `false`: the planner's turn.
    fn by_hand(&mut self, req: &PlannerRequest, cancel: &Arc<AtomicBool>) -> bool {
        let mut lines = std::mem::take(&mut self.queued);
        let t = &req.turn;
        let ask = if t.index == 0 {
            // A new task: what an earlier one left is not its.
            lines.clear();
            self.queued_on = Seen::default();
            self.queued_unverified = false;
            // "open the drafts folder" arrives with the note that no app is called that: a control may be.
            let plain = t.last_turn.iter().all(|n| n.starts_with(NO_SUCH_APP));
            // Not in Finder, where a click only selects.
            let finder = req.snapshot.app.bundle_id == "com.apple.finder";
            if t.continued || finder || !plain || !one_click(&req.msg) {
                return false;
            }
            // A model for steps that knows commands is as good with a single click: `by_steps` asks it at once.
            if self.hand.steps_sure().is_some() && self.hand.knows_commands() {
                return false;
            }
            lines.extend([Cmd::Then(req.msg.clone()), Cmd::Done(None)]);
            Ask::Request
        } else {
            self.queued_unverified |= t.unverified;
            Ask::Step
        };
        if lines.is_empty() {
            return false;
        }
        if !t.meanwhile.is_empty() && self.choice != PlannerChoice::None {
            self.feedback
                .push("the then lines did not run: the user said something first".to_string());
            return false;
        }
        if !self.hand.is_on() {
            if ask == Ask::Step {
                self.feedback
                    .push("the then lines did not run: then is not available here".to_string());
            }
            return false;
        }
        if t.halted {
            self.feedback
                .push("the then lines did not run: a command before them failed".to_string());
            return false;
        }
        let Cmd::Then(what) = lines.remove(0) else {
            return false;
        };
        if t.unverified && self.looked == 0 {
            self.queued_on.may_be_the_same();
        }
        let asked = Instant::now();
        let (node, half) = self
            .hand
            .find(&req.snapshot, &what, ask, &self.queued_on, cancel)
            .unzip();
        if self.tracer.to.on() {
            let took = asked.elapsed();
            self.tracer
                .find(req, &mut self.hand, &what, node.is_some(), took);
        }
        let mut label = None;
        if node.is_none() {
            if cancel.load(Ordering::SeqCst) {
                return true;
            }
            if ask == Ask::Request {
                return false;
            }
            self.looked += 1;
            self.queued_on.look_again();
            let menu = self.queued_on.menu_is_there(&req.snapshot);
            let hopeless = menu || self.queued_on.unsure(&req.snapshot);
            if !hopeless && self.looked < THEN_LOOKS && pause(cancel, THEN_PAUSE) {
                // The screen may still be loading: look at a fresh one.
                lines.insert(0, Cmd::Then(what));
                self.queued = lines;
                let _ = self
                    .commands
                    .send(Command::Input(Input::PlannerReplan { epoch: req.epoch }));
                return true;
            }
            if cancel.load(Ordering::SeqCst) {
                return true;
            }
            logfile::line(&why_missed(&req.snapshot, &what, &self.queued_on));
            if let Some(holds) = self.queued_on.menu_holds(&req.snapshot) {
                let what = serde_json::to_string(&clip_chars(&what, 40)).unwrap_or_default();
                let epoch = req.epoch;
                let held = Input::PlannerMenu { epoch, what, holds };
                let _ = self.commands.send(Command::Aside(held));
            }
            // A click beside an open menu only closes it.
            if !menu {
                label = self.label_called(&req.snapshot, &what);
            }
            if label.is_none() {
                let why = if condition::waits(&what) {
                    "a then line does not wait, it takes only the name of a control"
                } else {
                    "no single control here is surely that one"
                };
                self.feedback.push(format!(
                    "then click {} did not run, nor the lines after it: {why}",
                    serde_json::to_string(&what).unwrap_or_default()
                ));
                return false;
            }
        }
        let half = half.unwrap_or(false);
        if let Some(spec) = self.pending.take() {
            self.discard_speculation(spec, "hand");
        }
        if half {
            logfile::line("[atlas-hand] done dropped: the click is only a part of the request");
        }
        if self.queued_unverified || half {
            // The `done` was written before a command failed to show its effect, or more than this click was
            // asked for: the planner judges.
            lines.retain(|c| !matches!(c, Cmd::Done(_)));
        }
        let began = Instant::now();
        let mut ctx = TurnCtx::new(
            req,
            node.map(|n| (1, n)).into_iter().collect(),
            &self.commands,
            cancel,
            &self.handled,
            &self.eyes,
            (std::mem::take(&mut self.ink), self.ink_seq),
        );
        let mut click = Cmd::Click(Ref(1));
        if let Some(f) = label.as_ref().and_then(|l| l.frame) {
            // A click of the planner's on that place, on a picture that is only the label.
            ctx.shot = Some(Shot::without_picture(&f));
            click = Cmd::ClickPx {
                x: f.w / 2.0,
                y: f.h / 2.0,
                button: MouseButton::Left,
                count: 1,
            };
        }
        ctx.aimed = label;
        ctx.refused_menus = std::mem::take(&mut self.refused_menus);
        for (i, cmd) in std::iter::once(click).chain(lines).enumerate() {
            ctx.handle(Parsed::Cmd { line: i + 1, cmd }, &mut self.gate);
        }
        logfile::line(&format!(
            "[atlas-turn] task {} turn {} process hand turn_ms {} lines {}",
            req.epoch.0,
            t.index,
            began.elapsed().as_millis(),
            ctx.dispatched
        ));
        Self::follow(&mut self.steps, &ctx, self.menu.as_mut());
        (self.ink, self.ink_seq) = (ctx.ink, ctx.ink_seq);
        self.refused_menus = ctx.refused_menus;
        self.unseen |= ctx.dispatched > 0;
        self.deeds.extend(ctx.deeds);
        let refused = ctx.refused_done;
        self.feedback.extend(ctx.feedback);
        (self.queued, self.looked) = (ctx.queued, 0);
        let before = std::mem::take(&mut self.queued_on);
        self.queued_on = before.then(&req.snapshot, node, ctx.since, ctx.scrolled);
        match ctx.ended {
            Some(end) => {
                self.tracer.to.said("hand");
                self.finish_with(req.epoch, end)
            }
            None if cancel.load(Ordering::SeqCst) => {}
            None => {
                let epoch = req.epoch;
                let _ = self.commands.send(Command::Input(if refused {
                    Input::PlannerRefusedDone {
                        epoch,
                        lines: self
                            .feedback
                            .iter()
                            .map(|f| reason_only(f).to_string())
                            .collect(),
                    }
                } else {
                    Input::PlannerReplan { epoch }
                }));
            }
        }
        true
    }

    /// Where the one label is that says `name`, a name no control has: read from the picture of the app's window.
    fn label_called(&self, s: &Snapshot, name: &str) -> Option<AtPoint> {
        if s.secure_focus {
            return None;
        }
        let began = Instant::now();
        let found = label_on_screen(s, &self.eyes.words(s.app.pid), name);
        logfile::line(&format!(
            "[atlas-point] label {} ms={}",
            if found.is_some() { "found" } else { "none" },
            began.elapsed().as_millis()
        ));
        found
    }

    /// The turn without the planner of a task that a few clicks and typed words do: the next step, or its end.
    /// The step is dispatched like a line of the planner's, with everything that vets and verifies those, and
    /// the replan after it brings the screen for the next one. `false`: the planner's turn.
    fn by_steps(&mut self, req: &PlannerRequest, cancel: &Arc<AtomicBool>) -> bool {
        let t = &req.turn;
        let rests = std::mem::take(&mut self.rests);
        let sure = self.hand.steps_sure();
        // What a turn that was cancelled had asked belongs to other letters.
        if let Some(traced) = &mut self.hand.traced {
            traced.clear();
        }
        if t.asked_if_done {
            return false;
        }
        if !t.meanwhile.is_empty() {
            // Only a planner can tell whether they were for Atlas.
            if self.choice != PlannerChoice::None {
                return false;
            }
            let _ = self.commands.send(Command::Input(Input::PlannerHeard {
                epoch: req.epoch,
                for_atlas: false,
            }));
        }
        let mut steps = match self.steps.take() {
            Some(steps) => steps,
            None => {
                // An app the user's first words opened is the one on this screen: as new a task as any.
                let plain = |n: &String| n.starts_with(NO_SUCH_APP) || n.starts_with(OPENED_EARLY);
                let plain = t.last_turn.iter().all(plain);
                if t.index > 0 || t.continued || !plain || sure.is_none() {
                    return false;
                }
                let mut steps = Steps::new(self.hand.knows_commands());
                steps.gaps = self.hand.knows_gaps();
                steps.effects = self.hand.knows_effects();
                steps.menus = self.hand.knows_menus();
                steps.form2 = self.hand.knows_form2();
                steps.top = self.hand.knows_top();
                steps
            }
        };
        if rests {
            return self.over(req, steps, false, cancel);
        }
        steps.arrived = self.arrived;
        let began = Instant::now();
        let n = steps.count() + 1;
        // A model that is gone answers nothing, whatever the limit.
        let menu = self.menu.as_mut();
        let d = steps.next(req, &mut self.hand, menu, sure.unwrap_or(1.0), cancel);
        if cancel.load(Ordering::SeqCst) {
            return true;
        }
        logfile::line(&format!(
            "[atlas-step] task {} step {n} pick {} p {:.3} ms {}{}{} sure={:.3} -> {}",
            req.epoch.0,
            d.pick,
            d.p,
            began.elapsed().as_millis(),
            d.twice.map(|t| t.to_string()).unwrap_or_default(),
            d.shares.map(|s| s.to_string()).unwrap_or_default(),
            d.sure,
            match &d.next {
                Next::Do(..) => "did".to_string(),
                Next::Done => "done".to_string(),
                Next::Look(why) => format!("looks again ({why})"),
                Next::Planner(why) => format!("planner ({why})"),
            }
        ));
        if self.tracer.to.on() {
            let (outcome, why) = match &d.next {
                Next::Do(..) => ("did", None),
                Next::Done => ("done", None),
                Next::Look(why) => ("look", Some(*why)),
                Next::Planner(why) => ("planner", Some(*why)),
            };
            let how = Outcome {
                outcome,
                why,
                sure: d.sure,
                took: began.elapsed(),
            };
            let offered = steps.offered.take();

            self.tracer.step(req, &mut self.hand, offered, n, how);
        }
        let (node, cmd) = match d.next {
            Next::Do(node, cmd) => (node, cmd),
            Next::Done => {
                let at = self.handled.at_ms.load(Ordering::SeqCst);
                let soon = req.snapshot.taken_ms < at.saturating_add(CHECK_REST_MS);
                return self.over(req, steps, soon, cancel);
            }
            Next::Look(why) => {
                // The history comes again with every turn.
                let wait = if why == LOADING {
                    steps.loading_pause()
                } else {
                    THEN_PAUSE
                };
                let notes = t.last_turn.iter().filter(|l| !is_history_line(l));
                steps.notes.extend(notes.cloned());
                self.steps = Some(steps);
                if pause(cancel, wait) {
                    let _ = self
                        .commands
                        .send(Command::Input(Input::PlannerReplan { epoch: req.epoch }));
                }
                return true;
            }
            Next::Planner(_) => {
                // Of a long list only the end is shown: this port's own notes come last, as in every turn.
                self.feedback.splice(..0, std::mem::take(&mut steps.notes));
                self.feedback.extend(steps.handover(req));
                if self.hand.knows_commands() {
                    steps.yields(&req.snapshot);
                    self.steps = Some(steps);
                }
                return false;
            }
        };
        if let Some(spec) = self.pending.take() {
            self.discard_speculation(spec, "hand");
        }
        let mut ctx = TurnCtx::new(
            req,
            BTreeMap::from([(1, node)]),
            &self.commands,
            cancel,
            &self.handled,
            &self.eyes,
            (std::mem::take(&mut self.ink), self.ink_seq),
        );
        ctx.from_menu = true;
        ctx.handle(Parsed::Cmd { line: 1, cmd }, &mut self.gate);
        logfile::line(&format!(
            "[atlas-turn] task {} turn {} process hand turn_ms {} lines {}",
            req.epoch.0,
            t.index,
            began.elapsed().as_millis(),
            ctx.dispatched
        ));
        (self.ink, self.ink_seq) = (ctx.ink, ctx.ink_seq);
        self.unseen |= ctx.dispatched > 0;
        self.deeds.extend(ctx.deeds);
        self.feedback.extend(ctx.feedback);
        match ctx.ended {
            Some(end) => {
                self.tracer.to.said("hand");
                self.finish_with(req.epoch, end)
            }
            None => {
                self.steps = Some(steps);
                let _ = self
                    .commands
                    .send(Command::Input(Input::PlannerReplan { epoch: req.epoch }));
            }
        }
        true
    }

    /// The model says that all is done, `soon` after the last step. `false`: the planner looks first (`check`); `true`:
    /// the task ends, or the check waits for a newer screen (`rests`).
    fn over(
        &mut self,
        req: &PlannerRequest,
        steps: Steps,
        soon: bool,
        cancel: &AtomicBool,
    ) -> bool {
        let began = Instant::now();
        if req.turn.check_end && self.unseen && !self.hand.ends_tasks() {
            let why = if self.choice == PlannerChoice::None {
                Some("no planner")
            } else if thinking_timeouts(&self.effort).is_some() {
                // It says nothing for longer than `CHECK_WAIT`.
                Some("effort")
            } else {
                let room = self.gate.room_to_spare(self.clock.now_ms());
                (!room).then_some("limit")
            };
            if let Some(why) = why {
                log_check(req, began.elapsed(), &format!("none ({why})"));
            } else if soon {
                let at = self.handled.at_ms.load(Ordering::SeqCst);
                let gone = self.clock.now_ms().saturating_sub(at);
                let left = CHECK_REST_MS.saturating_sub(gone);
                self.rests = true;
                self.steps = Some(steps);
                // The user sees already that it is done: from here on nothing interrupts the task.
                let next = Input::PlannerChecksNext { epoch: req.epoch };
                let _ = self.commands.send(Command::Aside(next));
                if pause(cancel, Duration::from_millis(left)) {
                    let _ = self
                        .commands
                        .send(Command::Input(Input::PlannerReplan { epoch: req.epoch }));
                }
                return true;
            } else {
                let menu = self.menu.as_mut().filter(|_| self.hand.knows_commands());
                let menu = read_menu(menu, req.snapshot.app.pid, false).unwrap_or_default();
                self.check = Some(Check {
                    began,
                    typed: steps.typed().to_vec(),
                    deeds: both_ways(self.deeds.clone(), &menu),
                });
                return false;
            }
        }
        self.tracer.to.said("hand");
        self.finish_with(req.epoch, End::Done(None));
        true
    }

    /// The planner's commands of this turn join the steps of the task, so that the model can go on after them.
    fn follow(steps: &mut Option<Steps>, ctx: &TurnCtx, menu: Option<&mut MenuReader>) {
        let Some(steps) = steps else {
            return;
        };
        let s = &ctx.req.snapshot;
        let at = |t: &Target| match t {
            Target::Ref(r) => ctx.refs.get(&r.0).copied(),
            Target::Px(x, y) => under(s, *x, *y),
        };
        // A screenshot that nobody asked for was not taken.
        let taken = |c: &&Cmd| ctx.unasked_shots == 0 || !matches!(c, Cmd::Screenshot(_));
        let mut acted: Vec<Cmd> = ctx.acted.iter().filter(taken).cloned().collect();
        for c in &mut acted {
            if let Cmd::ClickPx { x, y, .. } = c {
                (*x, *y) = point_of(ctx.shot.as_ref(), *x, *y).unwrap_or((*x, *y));
            }
        }
        let place = |i: usize| ctx.acted[..i].iter().filter(taken).count();
        let pointed = ctx.pointed.iter();
        steps.pointed = pointed.map(|(i, p)| (place(*i), p.clone())).collect();
        steps.follow(&ctx.req.msg, s, &acted, at, menu);
        // The planner meant this turn to end the task: it judges what came of it. And the runtime counts such turns in
        // a row, which a look would interrupt.
        if ctx.ended.is_some() || ctx.refused_done {
            steps.no_look();
        }
    }

    /// Ask the planner and act on its answer. `true`: the call failed, nothing was done or said, and
    /// asking again is worth it and allowed (never on the second attempt, `again`).
    fn attempt(&mut self, req: &PlannerRequest, cancel: &Arc<AtomicBool>, again: bool) -> bool {
        // The accessibility read that fed THIS turn, reported before `start`. The executor reports again
        // after every action of the turn; those reads feed the next turn and must not reach this line.
        let snapshot_ms = self.snapshot_ms.load(Ordering::SeqCst);
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        let epoch = req.epoch;
        if !request_fits(&req.msg) {
            logfile::line(&format!(
                "[atlas-planner] task {} refused (request too long)",
                epoch.0
            ));
            self.fail_with(epoch, TOO_LONG);
            return false;
        }
        let first = req.turn.index == 0 && !again;
        let now = self.clock.now_ms();
        self.handled.count.store(0, Ordering::SeqCst);
        self.handled.halted.store(false, Ordering::SeqCst);
        if first {
            self.reload_settings();
            self.gate.start_task();
            self.feedback.clear();
            self.idle_turn = false;
            self.words_when_asked = false;
            self.rounds = Rounds::default();
            self.steps = None;
            self.unseen = true;
            self.rests = false;
            self.deeds.clear();
            self.recall(req);
            if !req.turn.continued {
                self.refused_menus.clear();
            }
            self.no_capture_warned = false;
            // A new task: the marks the last one pointed with go; notes and drawings stay (and are
            // listed to the model, so "make the note bigger" can name them).
            let gone: Vec<u32> = self
                .ink
                .iter()
                .filter(|r| !r.persists())
                .map(|r| r.id)
                .collect();
            self.ink.retain(InkRecord::persists);
            for id in gone {
                self.emit(UiEvent::InkRemove {
                    id: format!("k{id}"),
                });
            }
        }
        if !again {
            let pid = req.snapshot.app.pid;
            self.arrived = self.front.replace(pid) != Some(pid);
        }
        if let Some(steps) = &mut self.steps {
            steps.settle(&req.turn, &req.snapshot);
            // Lines of the planner's still wait or did not run, or one before them was not seen to work.
            if !self.queued.is_empty() || !self.feedback.is_empty() || self.queued_unverified {
                steps.not_over();
            }
        }
        if !again && (self.by_hand(req, cancel) || self.by_steps(req, cancel)) {
            // One more look is no progress.
            if !self.steps.as_ref().is_some_and(Steps::looks) {
                self.rounds = Rounds::default();
            }
            return false;
        }
        if self.choice == PlannerChoice::None {
            logfile::line("[atlas-planner] no planner is chosen");
            self.fail_with(epoch, NO_PLANNER);
            return false;
        }
        let check = self.check.take();
        let first_word = check.as_ref().map(|_| cancel_when_late(cancel));
        if check.is_some() {
            let _ = self
                .commands
                .send(Command::Aside(Input::PlannerChecks { epoch }));
            if let Some(spec) = self.pending.take() {
                self.discard_speculation(spec, "check");
            }
            self.feedback.push(END_CHECK.to_string());
        }
        // The planner is about to look at the screen, and may click a point of it.
        self.eyes.warm();
        // A speculative start for these very words, on this very screen, is the turn's process.
        let mut adopted_spec = if first {
            self.adoptable_speculation(req)
        } else {
            None
        };
        if again {
            // The task's turn was admitted already; this is one more call of it.
            self.gate.count_extra(now);
        } else if let Err(r) = self.gate.admit_turn(now) {
            if let Some(spec) = adopted_spec.take() {
                self.discard_speculation(spec, "refused");
            }
            match &check {
                Some(c) => self.end_unchecked(req, c, "limit"),
                None => self.refused(epoch, r),
            }
            return false;
        }
        self.save_usage();
        let adopted = adopted_spec.is_some();
        let (taken, process_kind, adopted_message) = match adopted_spec {
            Some(spec) => {
                logfile::line(&format!(
                    "[atlas-planner] turn {} takes: speculative process age_ms={}",
                    req.turn.index,
                    spec.at.elapsed().as_millis()
                ));
                self.record_speculation(false);
                if let Some(old) = self.process.take().filter_mut_alive() {
                    reap(old);
                }
                self.process_turns = 0;
                self.ensure_spare();
                (Ok(spec.proc), TurnProcess::Spare, Some(spec.message))
            }
            None => {
                let (taken, kind) = self.take_process(req.turn.index);
                (taken, kind, None)
            }
        };
        let mut proc = match taken {
            Ok(p) => p,
            Err(e) => {
                logfile::line(&format!(
                    "[atlas-planner] turn {} could not start the planner: {e}",
                    req.turn.index
                ));
                match &check {
                    Some(c) => self.end_unchecked(req, c, "no planner"),
                    None => self.fail_with(epoch, BRAIN),
                }
                return false;
            }
        };
        lock(&self.current).killer = proc.killer();
        // A check that is late already is judged below, with the others.
        if cancel.load(Ordering::SeqCst) && check.is_none() {
            proc.kill();
            lock(&self.current).killer = None;
            return false;
        }

        // The message takes the last turn's feedback; a second attempt has to say it again.
        let feedback_before = self.feedback.clone();
        // The message of the turn: a speculative start may have written it already (`adopted`).
        let Prepared {
            text: msg_text,
            refs,
            jpeg,
            shot,
            shot_at,
            capture_ms,
            encode_ms,
            prefetch_hit,
            no_permission,
        } = match adopted_message {
            Some(p) => p,
            None => self.prepare(req, now, false),
        };
        if no_permission && !self.no_capture_warned && check.is_none() {
            self.no_capture_warned = true;
            // An Error persists; a plain Say was replaced by the next bubble and a user without the
            // grant never learned why the planner was half blind.
            self.emit(UiEvent::Say {
                text: CaptureError::NoPermission.say(),
                kind: SayKind::Error,
            });
        }
        let same = self.rounds.times >= MAX_SAME_ROUNDS;
        if check.is_none() && (same || self.rounds.still >= MAX_STILL_ROUNDS) {
            let why = if same {
                format!(
                    "the same commands {} times and the same screen",
                    self.rounds.times
                )
            } else {
                format!(
                    "commands in {} turns and the same picture",
                    self.rounds.still
                )
            };
            logfile::line(&format!(
                "[atlas-planner] turn {} stopped: {why}",
                req.turn.index
            ));
            lock(&self.current).killer = None;
            reap(proc);
            self.finish_with(epoch, End::Fail(GOING_ROUND.to_string()));
            return false;
        }
        let thinks = thinking_timeouts(&self.effort).is_some();
        let mut ctx = TurnCtx {
            coord_max_age: if thinks {
                COORD_MAX_AGE_THINKING
            } else {
                COORD_MAX_AGE
            },
            shot,
            shot_at,
            refused_menus: self.refused_menus.clone(),
            check: check.as_ref(),
            ..TurnCtx::new(
                req,
                refs,
                &self.commands,
                cancel,
                &self.handled,
                &self.eyes,
                (std::mem::take(&mut self.ink), self.ink_seq),
            )
        };
        // The hedge needs a spare of the wanted `claude` that is alive, a hedge time, and room
        // under the day's cap for the extra call. Claude only: elsewhere a second call is a second bill on
        // the user's key. Nor for a planner that thinks first:
        // its silence is work, and the spare would only start the same thinking later.
        let wanted = self.wanted_id();
        let hedge_ok = !adopted
            && !thinks
            && matches!(self.choice, PlannerChoice::Claude { .. })
            && !self.hedge_after.is_zero()
            && self.gate.extra_allowed(now)
            && proc.process_mut().is_some()
            && self
                .spare
                .as_mut()
                .is_some_and(|p| p.process_mut().is_some() && p.is_alive() && p.id() == wanted);
        let hedge_after = self.hedge_after;
        let gate = &mut self.gate;
        let began = Instant::now();
        let mut hedge_report: Option<HedgeReport> = None;
        let (tracing, mut raw) = (self.tracer.to.on(), String::new());
        let mut answered = None;
        let outcome = {
            let mut on_text = |t: &str| {
                if let (Some(first), Some(c)) = (&first_word, &check) {
                    if !comes_first(first, ANSWER) {
                        return;
                    }
                    answered.get_or_insert_with(|| c.began.elapsed());
                }
                if tracing {
                    raw.push_str(t);
                }
                ctx.feed(t, gate)
            };
            let mut hedged = None;
            if hedge_ok {
                if let Some(primary) = proc.process_mut() {
                    let line = match jpeg.as_deref() {
                        Some(j) => user_message_with_image(&msg_text, j),
                        None => user_message(&msg_text),
                    };
                    let spare_slot = &mut self.spare;
                    hedged = Some(read_turn_hedged(
                        primary,
                        &mut || spare_slot.take().and_then(|b| b.into_process()),
                        line,
                        hedge_after,
                        cancel,
                        &mut on_text,
                    ));
                }
            }
            match hedged {
                Some((outcome, report)) => {
                    hedge_report = Some(report);
                    outcome
                }
                // Its message went out at the speculative start: only the answer is read.
                None if adopted => proc.process_mut().map_or(TurnOutcome::WriteFailed, |p| {
                    p.read_turn(cancel, &mut on_text)
                }),
                None => proc.run_turn(&msg_text, jpeg.as_deref(), cancel, &mut on_text),
            }
        };
        let waited = began.elapsed();
        // From the flush of an unterminated last line at the end of the message to the result event: what
        // dispatching at message end saved. Only a turn that reached its result has one.
        let tail_ms = match outcome {
            TurnOutcome::Done(_) => ctx.flushed_at.map(|at| at.elapsed().as_millis() as u64),
            _ => None,
        };
        if matches!(outcome, TurnOutcome::Done(_)) {
            ctx.flush(gate);
        }
        // The hedge's bookkeeping: the extra call is counted, the log line says how it went (numbers
        // and codes only), and a winning spare becomes the task's process.
        let hedge_fired = hedge_report.as_ref().is_some_and(|r| r.fired);
        if let Some(report) = hedge_report {
            if report.fired {
                self.gate.count_extra(self.clock.now_ms());
                if let Some(s) = &self.store {
                    s.save(&self.gate.day());
                }
                let first_ms = match &outcome {
                    TurnOutcome::Done(r) => r.first_delta.map_or(-1, |d| d.as_millis() as i64),
                    _ => -1,
                };
                logfile::line(&format!(
                    "[atlas-hedge] turn={} fired_ms={} winner={} first_ms={first_ms} init_seen={}",
                    req.turn.index,
                    report.fire_ms.unwrap_or(0),
                    match report.winner {
                        Side::Primary => "primary",
                        Side::Spare => "spare",
                    },
                    u8::from(report.init_seen),
                ));
            }
            if let Some(process) = report.spare {
                // The loser was killed by the race; dropping it reaps it.
                proc = Box::new(ClaudeBackend::new(process, &self.wanted_id()));
                self.process_turns = 0;
            }
        }
        self.ink_seq = ctx.ink_seq;
        let drew = ctx.marks_this_turn > 0 || ctx.changed_marks;
        // Numbers only (no screen text): where the time of this turn went.
        let ms = |d: Option<Duration>| d.map_or(-1, |d| d.as_millis() as i64);
        logfile::line(&format!(
            "[atlas-timing] planner turn={} capture_ms={capture_ms} encode_ms={encode_ms} prefetched={prefetch_hit} first_line_ms={} first_action_ms={} total_ms={} lines={} first_verb={}",
            req.turn.index,
            ms(ctx.first_line),
            ms(ctx.first_action),
            waited.as_millis(),
            ctx.dispatched,
            ctx.first_verb.unwrap_or("none"),
        ));
        // The persistent one-line summary of the turn (numbers only), with the tokens the result event
        // reported when the turn got that far. A turn that ends on done/fail/ask/answer cancels the
        // process before its result, so it has no first-token time from the stream: the arrival of its
        // first command line stands in (the only time such a turn has). Tokens stay absent then.
        let (stream_ttft, tokens) = match &outcome {
            TurnOutcome::Done(r) => {
                let u = r.result.usage;
                let any = u.input_tokens > 0 || u.cache_read_tokens > 0;
                (
                    r.first_delta.map(|d| d.as_millis() as u64),
                    any.then_some((u.input_tokens, u.cache_read_tokens)),
                )
            }
            _ => (None, None),
        };
        // The stream's value counts from the stdin write, so the fallback does too (not from before the
        // message was built and written).
        let first_line_after_write = ctx.first_line.map(|d| {
            proc.wrote_at()
                .map_or(d, |w| (ctx.began + d).saturating_duration_since(w))
        });
        let ttft_ms = stream_ttft.or(first_line_after_write.map(|d| d.as_millis() as u64));
        let mut turn = turn_line(&TurnTiming {
            task: epoch.0,
            turn: req.turn.index,
            process: process_kind,
            capture_ms: u64::from(capture_ms),
            snapshot_ms,
            nodes: req.snapshot.nodes.len(),
            image_bytes: jpeg.as_ref().map_or(0, Vec::len),
            ttft_ms,
            turn_ms: waited.as_millis() as u64,
            lines: ctx.dispatched,
            input_tokens: tokens.map(|t| t.0),
            cache_read_tokens: tokens.map(|t| t.1),
        });
        if let Some(ms) = tail_ms {
            turn.push_str(&format!(" tail_ms {ms}"));
        }
        logfile::line(&turn);
        // The runtime may not take a `done`: then the task goes on after these commands.
        if matches!(ctx.ended, None | Some(End::Done(_))) {
            Self::follow(&mut self.steps, &ctx, self.menu.as_mut());
        }
        if tracing {
            self.tracer
                .planner(req, &raw, &ctx.acted, &ctx.refs, ctx.shot.as_ref());
        }
        let (dispatched, mut feedback, ended, refused_done) =
            (ctx.dispatched, ctx.feedback, ctx.ended, ctx.refused_done);
        // Lines kept for the next screen are progress like a wait: the task goes on there.
        self.queued = ctx.queued;
        self.queued_on = Seen::of(&req.snapshot)
            .since(ctx.since)
            .scrolled(ctx.scrolled);
        (self.queued_unverified, self.looked) = (false, 0);
        let steps_taken = dispatched + ctx.marks_this_turn + usize::from(ctx.changed_marks);
        self.deeds.extend(ctx.deeds);
        if dispatched > 0 {
            self.unseen = true;
        } else if matches!(&outcome, TurnOutcome::Done(r) if r.result.ok) {
            self.unseen = false;
        }
        let only_prose = ctx.prose_lines == feedback.len();
        let (waited_in_turn, said_in_turn) = (ctx.waited || !self.queued.is_empty(), ctx.said);
        self.ink = ctx.ink;
        let only_waited =
            ctx.waited_ms > 0 && !drew && ctx.remembered.is_empty() && self.queued.is_empty();
        // What became of the facts is no fault of the turn, so it is counted with nothing above.
        let facts = ctx.remembered.iter();
        feedback.extend(facts.filter_map(|fact| self.remembered.add(fact)));
        // Asked again only when nothing of the failed call reached the screen or the user.
        let ask_again = !again
            && check.is_none()
            && dispatched == 0
            && !said_in_turn
            && !drew
            && self.gate.extra_allowed(self.clock.now_ms());
        // A call that is made again was no turn: what `Rounds` counted before it stays, and nobody heard its refusals.
        if !ask_again || matches!(&outcome, TurnOutcome::Done(r) if r.result.ok) {
            self.refused_menus = ctx.refused_menus;
            self.rounds.wrote(
                ctx.acted,
                ctx.targets,
                Screen::of(&req.snapshot, ctx.shot.as_ref()),
                ctx.waited_ms >= LONG_WAIT_MS,
            );
        }
        // The race took the spare (it won, or it was killed, or the task was cancelled mid-race): the
        // next one starts booting whatever became of the task, or the next task starts cold.
        if hedge_fired {
            self.ensure_spare();
        }
        lock(&self.current).killer = None;

        if let Some(check) = &check {
            let late = first_word.is_some_and(|f| f.load(Ordering::SeqCst) == TOO_LATE);
            // The runtime has ended the task already.
            let stopped = !late && ended.is_none() && cancel.load(Ordering::SeqCst);
            let came_to = match late {
                true => Err("time"),
                false if stopped => Ok("none (stopped)".to_string()),
                false => came_to(&ended, &outcome, steps_taken, only_prose && !waited_in_turn),
            };
            // That it cannot do more is no reason to call the finished task a failure.
            let done = match &ended {
                Some(End::Done(_)) => steps_taken == 0,
                Some(End::Fail(_)) => true,
                _ => false,
            };
            match came_to {
                Ok(what) => {
                    let took = answered.unwrap_or_else(|| check.began.elapsed());
                    log_check(req, took, &what);
                }
                Err(why) => {
                    if matches!(&outcome, TurnOutcome::Done(r) if r.result.usage_limit) {
                        self.gate.record_usage_limit(now);
                    }
                    reap(proc);
                    self.end_unchecked(req, check, why);
                    return false;
                }
            }
            if stopped {
                return false;
            }
            if done {
                reap(proc);
                self.tracer.to.said("hand");
                self.finish_with(epoch, End::Done(None));
                return false;
            }
        }
        // The planner said it was done (or hit a cap): the task is over whatever else is pending.
        if let Some(end) = ended {
            drop(proc);
            self.tracer.to.said("planner");
            self.finish_with(epoch, end);
            return false;
        }
        // `cancel()` or a newer task: the runtime has moved on, and killing the process may well have
        // shown up as an EOF before the flag was looked at. Nothing more is said.
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        match outcome {
            TurnOutcome::Cancelled => {}
            TurnOutcome::Done(report) => {
                let u = report.result.usage;
                logfile::line(&format!(
                    "[atlas-planner] turn {} first_text_ms={:?} total_ms={} in={} out={} cache_read={} lines={dispatched} init_after_ms={:?}",
                    req.turn.index,
                    report.first_delta.map(|d| d.as_millis()),
                    report.total.as_millis(),
                    u.input_tokens,
                    u.output_tokens,
                    u.cache_read_tokens,
                    proc.init_after().map(|d| d.as_millis()),
                ));
                if !report.result.ok {
                    if report.result.usage_limit {
                        self.gate.record_usage_limit(now);
                        self.refused(epoch, Refusal::UsageLimit);
                        return false;
                    }
                    // The cause is for the log, as a code; the user reads one plain sentence.
                    let error = report.result.error.unwrap_or_default();
                    logfile::line(&format!(
                        "[atlas-planner] turn {} failed: {}",
                        req.turn.index,
                        failure_class(&error)
                    ));
                    let by_program = proc.process_mut().is_some();
                    reap(proc);
                    // What a service refuses for good it refuses again.
                    let why = (!by_program).then(|| say_failure(&error)).flatten();
                    if let Some(why) = why {
                        self.fail_with(epoch, why);
                        return false;
                    }
                    if ask_again {
                        self.feedback = feedback_before;
                        return true;
                    }
                    self.fail_with(epoch, BRAIN);
                    return false;
                }
                let nothing = dispatched == 0 && !waited_in_turn && !drew;
                let empty = report.result.text.trim().is_empty();
                // Asked whether the result is there, and twice only words: yes or no is not guessed from them.
                let words = nothing && !empty && only_prose;
                if words && self.words_when_asked {
                    drop(proc);
                    self.finish_with(epoch, End::Fail(NOT_SURE.to_string()));
                    return false;
                }
                self.words_when_asked = words && req.turn.asked_if_done;
                // Only words in the middle of a task, or nothing at all (a planner that spent its turn thinking):
                // the planner is told once what was wrong. A second such turn in a row is an end like any other.
                let idle = nothing && feedback.is_empty();
                let goes_on = req.turn.index > 0 || req.turn.continued || empty;
                if idle && goes_on && !self.idle_turn {
                    feedback.push(
                        if empty {
                            "your last answer was empty: think less, and write the next command, or done, answer, ask or fail"
                        } else {
                            "your last turn had no command: go on with the task, or end it with done, answer, ask or fail"
                        }
                        .to_string(),
                    );
                    self.idle_turn = true;
                } else {
                    self.idle_turn = false;
                }
                // A wait is progress too: the planner let something load (a launching app) and wants
                // another look. The runtime's turn cap bounds a planner that only ever waits.
                if dispatched > 0 || !feedback.is_empty() || waited_in_turn {
                    // Why a turn is repeated. The reasons may name what is on the screen.
                    logfile::line(&format!(
                        "[atlas-planner] turn {} told={}",
                        req.turn.index,
                        feedback.len()
                    ));
                    if dev_build() {
                        for f in &feedback {
                            eprintln!("[atlas-planner] {}", clip_chars(reason_only(f), 160));
                        }
                    }
                    // A refused `done` travels with the rejected lines, so the runtime can tell the
                    // planner repeating itself from one trying something else.
                    let input = if refused_done {
                        Input::PlannerRefusedDone {
                            epoch,
                            lines: feedback
                                .iter()
                                .map(|f| reason_only(f).to_string())
                                .collect(),
                        }
                    } else {
                        if dispatched == 0 {
                            let waited = only_waited && feedback.is_empty();
                            let idle = Input::PlannerIdle { epoch, waited };
                            let _ = self.commands.send(Command::Aside(idle));
                        }
                        Input::PlannerReplan { epoch }
                    };
                    self.feedback = feedback;
                    self.process_turns += 1;
                    self.process = Some(proc);
                    let _ = self.commands.send(Command::Input(input));
                } else if drew || said_in_turn {
                    // Only marks and no `answer`: the model showed what it meant and has nothing to do.
                    // Likewise a turn of only `say`: the words were said, nothing is left to act on.
                    drop(proc);
                    self.finish_saying(epoch, PlannerEnd::Answered(None), None);
                } else {
                    drop(proc);
                    logfile::line(&format!(
                        "[atlas-planner] turn {} had nothing to do",
                        req.turn.index
                    ));
                    self.finish_saying(
                        epoch,
                        PlannerEnd::Failed(NOTHING_TO_DO.to_string()),
                        Some((NOTHING_TO_DO.to_string(), SayKind::Error)),
                    );
                }
            }
            TurnOutcome::TimedOut { first_delta } => {
                // The process is dead by now; its stderr is what it said before it was killed.
                let stderr = proc.stderr_tail();
                logfile::line(&format!(
                    "[atlas-planner] turn {} timed out after {}ms text_started={first_delta} init_after_ms={:?} why={}",
                    req.turn.index,
                    waited.as_millis(),
                    proc.init_after().map(|d| d.as_millis()),
                    failure_class(&stderr),
                ));
                if ask_again {
                    self.feedback = feedback_before;
                    return true;
                }
                self.fail_with(epoch, TIMEOUT);
            }
            TurnOutcome::Eof { stderr } => {
                let name = proc.name().to_string();
                logfile::line(&format!(
                    "[atlas-planner] turn {} ended early: {name} exited, why={}",
                    req.turn.index,
                    failure_class(&stderr)
                ));
                if ask_again {
                    self.feedback = feedback_before;
                    return true;
                }
                let known = proc.process_mut().is_none().then(|| say_failure(&stderr));
                self.fail_with(epoch, known.flatten().unwrap_or(BRAIN));
            }
            TurnOutcome::WriteFailed => {
                logfile::line(&format!(
                    "[atlas-planner] turn {} could not write to {}",
                    req.turn.index,
                    proc.name()
                ));
                if ask_again {
                    self.feedback = feedback_before;
                    return true;
                }
                self.fail_with(epoch, BRAIN);
            }
        }
        false
    }
}

/// `Option<Box<dyn Planner>>` that keeps only a running planner.
trait LiveOnly {
    fn filter_mut_alive(self) -> Option<Box<dyn Planner>>;
}

impl LiveOnly for Option<Box<dyn Planner>> {
    fn filter_mut_alive(self) -> Option<Box<dyn Planner>> {
        self.and_then(|mut p| p.is_alive().then_some(p))
    }
}

// ---------------------------------------------------------------------------------------
// The port
// ---------------------------------------------------------------------------------------

pub struct PlannerDriver {
    jobs: Sender<Job>,
    current: Arc<Mutex<Current>>,
    commands: Sender<Command>,
    worker: Option<JoinHandle<()>>,
    capturer: Option<Arc<dyn Capturer>>,
    eyes: Eyes,
    cache: Arc<ShotCache>,
    snapshot_ms: Arc<AtomicU64>,
    handled: Arc<Handled>,
    clock: Arc<dyn Clock>,
    /// For `speculates`: where the settings are, and the planner when they name none.
    data_dir: Option<PathBuf>,
    default_choice: PlannerChoice,
    warm_spare: bool,
}

impl PlannerDriver {
    pub fn new(deps: PlannerDeps) -> PlannerDriver {
        PlannerDriver::with_menu(deps, None)
    }

    /// `menu` reads the menu bar of the app being driven.
    pub fn with_menu(deps: PlannerDeps, menu: Option<MenuReader>) -> PlannerDriver {
        PlannerDriver::traced(deps, menu, Trace::default())
    }

    /// `with_menu` that writes what the hand is asked into `trace`.
    pub fn traced(deps: PlannerDeps, menu: Option<MenuReader>, trace: Trace) -> PlannerDriver {
        PlannerDriver::reading(deps, menu, None, trace)
    }

    /// `traced`; `selection` reads what is selected, for a model that is told that.
    pub fn reading(
        deps: PlannerDeps,
        menu: Option<MenuReader>,
        selection: Option<SelectionReader>,
        trace: Trace,
    ) -> PlannerDriver {
        let (jobs, rx) = channel();
        let current = Arc::new(Mutex::new(Current::default()));
        let store = deps.data_dir.as_deref().map(FileUsageStore::new);
        let day = store.as_ref().map(FileUsageStore::load).unwrap_or_default();
        let commands = deps.commands.clone();
        let capturer = deps.capturer.clone();
        let eyes = Eyes::new(deps.capturer.clone());
        let cache = Arc::new(ShotCache::default());
        let worker_cache = cache.clone();
        let snapshot_ms = Arc::new(AtomicU64::new(0));
        let handled = Arc::new(Handled::default());
        let default_choice = deps.choice.clone();
        // The first warm spare starts before any task's reload_settings: read the effort now.
        let initial_effort = deps
            .data_dir
            .as_deref()
            .map(load_planner_effort)
            .unwrap_or_else(|| DEFAULT_PLANNER_EFFORT.to_string());
        let (data_dir, warm_spare) = (deps.data_dir.clone(), deps.warm_spare);
        let worker = Worker {
            cfg: deps.process,
            commands: deps.commands,
            clock: deps.clock.clone(),
            current: current.clone(),
            gate: UsageGate::new(deps.limits, day),
            store,
            data_dir: deps.data_dir,
            process: None,
            process_turns: 0,
            choice: default_choice.clone(),
            default_choice: default_choice.clone(),
            effort: initial_effort,
            keys: deps.keys,
            hedge_after: Duration::ZERO,
            eyes: eyes.clone(),
            capturer: deps.capturer.clone(),
            cache: worker_cache,
            ink: Vec::new(),
            ink_seq: 0,
            spare: None,
            spare_since: None,
            warm_spare: deps.warm_spare,
            spare_failed: false,
            snapshot_ms: snapshot_ms.clone(),
            feedback: Vec::new(),
            remembered: Facts::default(),
            remembered_for: String::new(),
            remembered_before: Default::default(),
            idle_turn: false,
            words_when_asked: false,
            rounds: Rounds::default(),
            hand: {
                let mut hand = FastHand::new(data_dir.as_deref(), deps.engine);
                hand.traced = trace.on().then(Vec::new);
                hand.selection = selection;
                hand
            },
            tracer: Tracer::new(trace),
            queued: Vec::new(),
            queued_on: Seen::default(),
            queued_unverified: false,
            looked: 0,
            steps: None,
            unseen: true,
            check: None,
            rests: false,
            deeds: Vec::new(),
            front: None,
            arrived: false,
            menu,
            refused_menus: Vec::new(),
            handled: handled.clone(),
            no_capture_warned: false,
            pending: None,
            spec_outcomes: std::collections::VecDeque::new(),
            spec_paused_until_ms: 0,
        };
        let worker = std::thread::Builder::new()
            .name("atlas-planner".into())
            .spawn(move || worker.run(rx))
            .map_err(|e| {
                logfile::line(&format!(
                    "[atlas-planner] cannot start the planner thread: {e}"
                ))
            })
            .ok();
        PlannerDriver {
            jobs,
            current,
            commands,
            worker,
            capturer,
            eyes,
            cache,
            snapshot_ms,
            handled,
            clock: deps.clock,
            data_dir,
            default_choice,
            warm_spare,
        }
    }
}

impl PlannerPort for PlannerDriver {
    fn start(&mut self, req: PlannerRequest) {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut cur = lock(&self.current);
            if req.turn.index == 0 {
                // A new task: whatever is still running for the old one is void.
                if let Some(old) = cur.cancel.take() {
                    old.store(true, Ordering::SeqCst);
                }
                if let Some(k) = cur.killer.take() {
                    k.kill();
                }
            }
            cur.cancel = Some(cancel.clone());
        }
        let epoch = req.epoch;
        if self
            .jobs
            .send(Job::Turn {
                req: Box::new(req),
                cancel,
            })
            .is_err()
        {
            // The worker is gone: nothing may wait for it.
            let _ = self.commands.send(Command::Emit(UiEvent::Say {
                text: BRAIN.to_string(),
                kind: SayKind::Error,
            }));
            let _ = self.commands.send(Command::Input(Input::PlannerEnded {
                epoch,
                end: PlannerEnd::Failed(BRAIN.to_string()),
            }));
            let _ = self
                .commands
                .send(Command::Input(Input::PlannerDone { epoch }));
        }
    }

    /// Whether `speculate` can do anything: a warm spare, the `claude` planner and the setting on, as
    /// the worker reads them (two small file reads; asked at launch and when the settings change).
    fn speculates(&self) -> bool {
        let (choice, on) = match self.data_dir.as_deref() {
            Some(dir) => (
                chosen(dir).unwrap_or_else(|| self.default_choice.clone()),
                load_speculative_start(dir),
            ),
            None => (self.default_choice.clone(), true),
        };
        self.warm_spare && on && matches!(choice, PlannerChoice::Claude { .. })
    }

    fn speculate(&mut self, req: PlannerRequest) {
        // Never blocks: the worker decides, and does nothing when it should not speculate.
        let _ = self.jobs.send(Job::Speculate(Box::new(req)));
    }

    fn prefetch(&mut self, app: &AppRef) {
        if let Some(c) = &self.capturer {
            self.cache.start(c.clone(), app.pid);
        }
    }

    fn picture_waits(&self) -> Option<bool> {
        let c = self.capturer.as_ref()?;
        if c.asking() {
            return Some(true);
        }
        self.cache.waits().then_some(false)
    }

    fn read_point(&mut self, pid: i32, x: f64, y: f64, name: &str) -> bool {
        let began = Instant::now();
        // Read as a text before, it may be a button now: only the words count.
        let again = self
            .eyes
            .look_at(pid, x, y, |now| same_words(&now.name, name));
        logfile::line(&format!(
            "[atlas-point] again={} ms={}",
            again.as_ref().map_or_else(|why| *why, |_| "same"),
            began.elapsed().as_millis()
        ));
        again.is_ok()
    }

    fn snapshot_took(&mut self, ms: u64) {
        self.snapshot_ms.store(ms, Ordering::SeqCst);
    }

    fn action_handled(&mut self) {
        let now = self.clock.now_ms();
        self.handled.at_ms.store(now, Ordering::SeqCst);
        self.handled.count.fetch_add(1, Ordering::SeqCst);
    }

    fn turn_halted(&mut self) {
        self.handled.halted.store(true, Ordering::SeqCst);
    }

    fn cancel(&mut self) {
        let cur = lock(&self.current);
        if let Some(c) = &cur.cancel {
            c.store(true, Ordering::SeqCst);
        }
        if let Some(k) = &cur.killer {
            k.kill();
        }
    }
}

impl Drop for PlannerDriver {
    fn drop(&mut self) {
        self.cancel();
        let _ = self.jobs.send(Job::Stop);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

/// At most `n` characters of `s`, with an ellipsis when cut.
fn clip_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}
