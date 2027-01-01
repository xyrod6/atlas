//! The imperative shell around `Runtime::step`: carries out its effects in order, on one thread. It re-checks the
//! epoch and kill flag before acting (other threads may have moved on). No build may use `panic = "abort"`.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::action::{Action, Delivery, RefuseReason, ResolvedAction, VerifyOutcome};
use super::actuate::{Actuation, Anchor};
use super::earcon::{Earcon, Earcons};
use super::epoch::EpochCell;
use super::model::{AppRef, Epoch, NodeId, Snapshot, SnapshotId};
use super::observe::EventReader;
use super::overlay::step_text;
use super::runtime::{
    final_is_a_command, is_addressed, is_aside, is_stop, says_stop, CursorPhase, Effect, Input,
    PlannerPort, Runtime, SayKind, SnapshotError, UiEvent, UiState, VoiceState,
};
use super::safety::AppPolicy;
use super::settings::AtlasSettings;
use super::speech::SpeechEvent;
use super::takeover::Signal;
use super::trigger::Seen;

pub const EVENT_PREFIX: &str = "atlas://";
/// The per-app allow/deny book, under the app data dir.
pub const POLICY_FILE: &str = "atlas-apps.json";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // Panics are caught (`catch`), so a poisoned lock still holds consistent data.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// The OS seam of the executor.
pub trait DeskPort: Send {
    fn snapshot(&mut self, app: &AppRef) -> Result<Snapshot, SnapshotError>;
    /// Acts through the live elements of `snap`; an unknown or evicted one is `Refused(StaleRef)`.
    fn perform(
        &mut self,
        snap: SnapshotId,
        action_id: u64,
        action: &ResolvedAction,
        anchor: Option<&Anchor>,
        epoch: Epoch,
    ) -> Actuation;
    /// `node: None` is a menu of the menu bar.
    fn close_menu(&mut self, _snap: SnapshotId, _node: Option<NodeId>, _epoch: Epoch) {}
    /// `None`: it is gone or gives no answer.
    fn look(&mut self, _snap: SnapshotId, _node: NodeId) -> Option<Seen> {
        None
    }
    /// What a field showed after the last `perform`.
    fn take_shown(&mut self) -> Option<String> {
        None
    }
    fn release_held(&mut self) {}
}

/// Per-snapshot element tables, at most `cap`, the oldest inserted evicted first. `SnapshotId(0)` is never valid.
pub struct SnapshotTable<T> {
    cap: usize,
    /// Oldest insertion first.
    items: Vec<(SnapshotId, T)>,
}

impl<T> SnapshotTable<T> {
    pub fn new(cap: usize) -> SnapshotTable<T> {
        SnapshotTable {
            cap: cap.max(1),
            items: Vec::new(),
        }
    }

    pub fn insert(&mut self, id: SnapshotId, value: T) {
        if id.0 == 0 {
            return;
        }
        self.items.retain(|(i, _)| *i != id);
        self.items.push((id, value));
        while self.items.len() > self.cap {
            self.items.remove(0);
        }
    }

    pub fn get(&self, id: SnapshotId) -> Option<&T> {
        if id.0 == 0 {
            return None;
        }
        self.items.iter().find(|(i, _)| *i == id).map(|(_, v)| v)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }
}

/// The gate behind `ActOs::may_continue`. The order matters: Secure Event Input (the tap cannot see Esc then)
/// outranks the keyboard-blind cell, which the tap publishes for that very reason.
pub fn act_gate(
    epoch: &EpochCell,
    expected: Epoch,
    kill: &AtomicBool,
    cell: &super::takeover::TakeoverCell,
    secure_input: bool,
) -> Result<(), RefuseReason> {
    if kill.load(Ordering::SeqCst) {
        return Err(RefuseReason::UserActive);
    }
    if epoch.current() != expected {
        return Err(RefuseReason::StaleEpoch);
    }
    if cell.paused() || cell.killed() {
        return Err(RefuseReason::UserActive);
    }
    if secure_input {
        return Err(RefuseReason::SecureInput);
    }
    if cell.keyboard_blind() {
        return Err(RefuseReason::UserActive);
    }
    Ok(())
}

/// `event` is the full Tauri event name (`atlas://state`).
pub trait UiEmitter: Send + Sync {
    fn emit(&self, event: &str, payload: serde_json::Value);
}

pub trait PolicyStore: Send {
    /// Nothing stored is an empty policy. Unreadable is an error (a sentence for the user): the apps to leave alone
    /// are not known.
    fn load(&self) -> Result<AppPolicy, String>;
    fn save(&mut self, policy: &AppPolicy) -> Result<(), String>;
}

pub type SharedStore = Arc<Mutex<Box<dyn PolicyStore>>>;

/// `<dir>/atlas-apps.json`, written atomically.
pub struct FilePolicyStore {
    dir: PathBuf,
}

impl FilePolicyStore {
    pub fn new(dir: &Path) -> FilePolicyStore {
        FilePolicyStore {
            dir: dir.to_path_buf(),
        }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(POLICY_FILE)
    }
}

impl PolicyStore for FilePolicyStore {
    fn load(&self) -> Result<AppPolicy, String> {
        let read = match std::fs::read_to_string(self.path()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(AppPolicy::default()),
            r => r.map_err(|e| e.to_string()),
        };
        read.and_then(|s| AppPolicy::load_from_str(&s)).map_err(|e| {
            crate::atlas::logfile::line(&format!("[atlas-exec] cannot read the app rules: {e}"));
            format!(
                "Your app rules ({POLICY_FILE}) cannot be read, so Atlas will not act in any app. Repair or delete that file in Atlas' data folder."
            )
        })
    }

    fn save(&mut self, policy: &AppPolicy) -> Result<(), String> {
        crate::support::write_private_file(&self.path(), policy.to_json().as_bytes())
            .map_err(|e| e.to_string())
    }
}

/// `poll` never blocks.
pub trait InputSource: Send {
    fn poll(&mut self) -> Vec<Input>;
}

/// `Input::VoiceStatus` on change only. The first status is assumed `Disconnected`.
pub struct StatusSource {
    read: Box<dyn Fn() -> VoiceState + Send>,
    last: VoiceState,
}

impl StatusSource {
    pub fn new(read: Box<dyn Fn() -> VoiceState + Send>) -> StatusSource {
        StatusSource {
            read,
            last: VoiceState::Absent,
        }
    }
}

impl InputSource for StatusSource {
    fn poll(&mut self) -> Vec<Input> {
        let now = (self.read)();
        if now == self.last {
            return Vec::new();
        }
        self.last = now;
        vec![Input::VoiceStatus(now)]
    }
}

pub struct SignalSource {
    rx: Receiver<Signal>,
}

impl SignalSource {
    pub fn new(rx: Receiver<Signal>) -> SignalSource {
        SignalSource { rx }
    }
}

impl InputSource for SignalSource {
    fn poll(&mut self) -> Vec<Input> {
        std::iter::from_fn(|| self.rx.try_recv().ok())
            .map(Input::Takeover)
            .collect()
    }
}

pub struct ObserverSource {
    reader: EventReader,
}

impl ObserverSource {
    pub fn new(reader: EventReader) -> ObserverSource {
        ObserverSource { reader }
    }
}

impl InputSource for ObserverSource {
    fn poll(&mut self) -> Vec<Input> {
        self.reader.drain().into_iter().map(Input::Desk).collect()
    }
}

/// `None` (no app but Atlas known) yields nothing and forgets nothing.
pub struct FrontmostSource {
    read: Box<dyn Fn() -> Option<AppRef> + Send>,
    last: Option<AppRef>,
}

impl FrontmostSource {
    pub fn new(read: Box<dyn Fn() -> Option<AppRef> + Send>) -> FrontmostSource {
        FrontmostSource { read, last: None }
    }
}

impl InputSource for FrontmostSource {
    fn poll(&mut self) -> Vec<Input> {
        match (self.read)() {
            Some(app) if self.last.as_ref() != Some(&app) => {
                self.last = Some(app.clone());
                vec![Input::Frontmost(app)]
            }
            _ => Vec::new(),
        }
    }
}

/// The last app in front that is not Atlas. `BehindOwnGone` when it quits, so the runtime stops aiming at a dead
/// pid.
pub struct BehindOwnSource {
    read: Box<dyn Fn() -> Option<AppRef> + Send>,
    last: Option<AppRef>,
}

impl BehindOwnSource {
    pub fn new(read: Box<dyn Fn() -> Option<AppRef> + Send>) -> BehindOwnSource {
        BehindOwnSource { read, last: None }
    }
}

impl InputSource for BehindOwnSource {
    fn poll(&mut self) -> Vec<Input> {
        match (self.read)() {
            Some(app) if self.last.as_ref() != Some(&app) => {
                self.last = Some(app.clone());
                vec![Input::BehindOwn(app)]
            }
            None => self
                .last
                .take()
                .map(|gone| vec![Input::BehindOwnGone { pid: gone.pid }])
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }
}

// Commands are rare, so the size of `Input` does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Input(Input),
    /// The planner's port telling something about its turn before the input that ends it.
    Aside(Input),
    SetPolicy(AppPolicy),
    /// A UI event that does not come out of the runtime.
    Emit(UiEvent),
    Settings(AtlasSettings),
    Shutdown,
}

/// A command `Final` bumps `epoch` before it is forwarded: the loop may be inside a long `Perform`, and the bump
/// stops it. A `SpeechStart` does not (a cough), nor speech not said to Atlas while the name is required.
/// A spoken stop always bumps it.
pub fn forward_voice_with(
    rx: Receiver<SpeechEvent>,
    epoch: Arc<EpochCell>,
    tx: Sender<Command>,
    name_required: Arc<AtomicBool>,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("atlas-voice-fwd".into())
        .spawn(move || {
            while let Ok(ev) = rx.recv() {
                if matches!(&ev, SpeechEvent::Final { session, text, .. }
                    if says_stop(text)
                        || (final_is_a_command(text)
                            && !epoch.is_claimed(*session)
                            && !(epoch.goes_on() && is_aside(text))
                            && (!name_required.load(Ordering::SeqCst) || is_addressed(text))))
                {
                    epoch.bump();
                }
                if tx.send(Command::Input(Input::Voice(ev))).is_err() {
                    break;
                }
            }
        })
}

#[derive(Debug)]
struct BoardInner {
    state: UiState,
    voice: VoiceState,
    reason: Option<String>,
    target_app: Option<String>,
    pending: Vec<String>,
}

impl Default for BoardInner {
    fn default() -> BoardInner {
        BoardInner {
            state: UiState::Idle,
            voice: VoiceState::Absent,
            reason: None,
            target_app: None,
            pending: Vec::new(),
        }
    }
}

/// What the UI was last told, readable from any thread.
#[derive(Debug, Default)]
pub struct StatusBoard {
    inner: Mutex<BoardInner>,
}

impl StatusBoard {
    pub fn observe(&self, ev: &UiEvent) {
        let mut b = lock(&self.inner);
        match ev {
            UiEvent::State {
                state,
                voice,
                reason,
                target_app,
            } => {
                b.state = *state;
                b.voice = *voice;
                b.reason = reason.clone();
                b.target_app = target_app.clone();
            }
            UiEvent::Confirm(req) if !b.pending.contains(&req.id) => b.pending.push(req.id.clone()),
            UiEvent::ConfirmClosed { id, .. } => b.pending.retain(|p| p != id),
            _ => {}
        }
    }

    pub fn state(&self) -> UiState {
        lock(&self.inner).state
    }

    pub fn voice(&self) -> VoiceState {
        lock(&self.inner).voice
    }

    pub fn reason(&self) -> Option<String> {
        lock(&self.inner).reason.clone()
    }

    pub fn target_app(&self) -> Option<String> {
        lock(&self.inner).target_app.clone()
    }

    /// Oldest first.
    pub fn pending(&self) -> Vec<String> {
        lock(&self.inner).pending.clone()
    }

    pub fn is_pending(&self, id: &str) -> bool {
        lock(&self.inner).pending.iter().any(|p| p == id)
    }
}

pub struct Ports {
    pub desk: Box<dyn DeskPort>,
    pub planner: Box<dyn PlannerPort>,
    pub ui: Arc<dyn UiEmitter>,
}

fn catch<R>(what: &str, panics: &mut u32, f: impl FnOnce() -> R) -> Option<R> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => Some(r),
        // The panic's text is not logged: it may hold what was on the screen.
        Err(_) => {
            *panics += 1;
            crate::atlas::logfile::line(&format!("[atlas-exec] {what} panicked"));
            None
        }
    }
}

/// (target, rest point, label chip, presses)
type CursorPath = ((f64, f64), (f64, f64), Option<String>, bool);

/// For a cursor not on screen yet.
pub const FIRST_GLIDE_MS: u64 = 100;
/// Long enough to be seen. Keypad keys are ~60 points apart, so a run of clicks sits at this floor and stays quick.
pub const GLIDE_MIN_MS: u64 = 60;
pub const GLIDE_MAX_MS: u64 = 200;
const GLIDE_PT_PER_MS: f64 = 4.0;
const GLIDE_SLICE: Duration = Duration::from_millis(10);

pub fn glide_ms(from: Option<(f64, f64)>, to: (f64, f64)) -> u64 {
    match from {
        None => FIRST_GLIDE_MS,
        Some((x, y)) => {
            let d = (to.0 - x).hypot(to.1 - y);
            ((d / GLIDE_PT_PER_MS).round() as u64).clamp(GLIDE_MIN_MS, GLIDE_MAX_MS)
        }
    }
}

pub type Glide = Box<dyn FnMut(Duration) + Send>;

/// Must not block the loop.
pub type EarconPlayer = Box<dyn FnMut(Earcon) + Send>;

fn cursor_path(action: &Action, anchor: Option<&Anchor>) -> Option<CursorPath> {
    let label = || {
        anchor
            .map(|a| {
                if a.identity.title.is_empty() {
                    &a.identity.desc
                } else {
                    &a.identity.title
                }
            })
            .filter(|t| !t.is_empty())
            .map(|t| {
                t.chars()
                    .filter(|c| !c.is_control())
                    .take(40)
                    .collect::<String>()
            })
    };
    match action {
        Action::Press | Action::ShowMenu => {
            let f = anchor?.frame?;
            let c = (f.x + f.w / 2.0, f.y + f.h / 2.0);
            Some((c, c, label(), true))
        }
        Action::ClickAt { x, y, .. } => Some(((*x, *y), (*x, *y), label(), true)),
        Action::DragAt { from, to } => Some((*from, *to, None, true)),
        Action::Hover { x, y } => Some(((*x, *y), (*x, *y), None, false)),
        Action::TypeText(_)
        | Action::SetValue(_)
        | Action::ReplaceText(_)
        | Action::TypeOver { .. } => {
            let f = anchor?.frame?;
            let at = (f.x + (f.w / 2.0).min(16.0), f.y + f.h / 2.0);
            Some((at, at, Some("Typing…".to_string()), false))
        }
        _ => None,
    }
}

fn refused(reason: RefuseReason) -> Actuation {
    Actuation {
        delivery: Delivery::Refused(reason),
        verify: VerifyOutcome::NoEvidence,
    }
}

pub struct Executor {
    runtime: Runtime,
    ports: Ports,
    epoch: Arc<EpochCell>,
    kill: Arc<AtomicBool>,
    board: Arc<StatusBoard>,
    panics: u32,
    /// `None`: cursor flights are not waited for (tests).
    glide: Option<Glide>,
    cursor_at: Option<(f64, f64)>,
    earcons: Earcons,
    earcon: Option<EarconPlayer>,
    /// Clock of the step being carried out, for the earcons' timing rules.
    now_ms: u64,
    answer_within: Duration,
    watching: Option<Watching>,
}

pub const MACOS_ASKS: &str =
    "macOS asks whether Atlas may see the screen. Answer it there, then I go on.";
pub const MACOS_STILL_ASKS: &str =
    "macOS still asks whether Atlas may see the screen, so I stopped. Answer it there, then say it again.";
const ANSWER_WITHIN: Duration = Duration::from_secs(120);
const PICTURE_LOOK: Duration = Duration::from_millis(20);
/// Each look goes through the windows on the screen.
const QUESTION_LOOK: Duration = Duration::from_millis(100);
const FRONT_COMES_BACK: Duration = Duration::from_millis(400);

/// Least time between two whole-window reads for a trigger.
const TREE_REST: Duration = Duration::from_millis(50);

/// Counted for the log.
struct Watching {
    since: Instant,
    looks: u32,
    took: Duration,
    longest: Duration,
    next_tree: Option<Instant>,
}

impl Watching {
    fn new() -> Watching {
        Watching {
            since: Instant::now(),
            looks: 0,
            took: Duration::ZERO,
            longest: Duration::ZERO,
            next_tree: None,
        }
    }

    fn looked(&mut self, took: Duration) {
        self.looks += 1;
        self.took += took;
        self.longest = self.longest.max(took);
    }

    fn log(&self) {
        let all = self.since.elapsed().as_secs_f64().max(0.001);
        crate::atlas::logfile::line(&format!(
            "[atlas-watch] {} looks in {all:.1} s, {:.0} a second, the longest {} ms, {:.0} % of the time",
            self.looks,
            f64::from(self.looks) / all,
            self.longest.as_millis(),
            self.took.as_secs_f64() / all * 100.0
        ));
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Waited {
    /// macOS asked nothing.
    Nothing,
    Answered,
    Stopped,
}

impl Executor {
    /// `epoch` and `kill` are the very cells the `Runtime` was built with.
    pub fn new(
        runtime: Runtime,
        ports: Ports,
        epoch: Arc<EpochCell>,
        kill: Arc<AtomicBool>,
    ) -> Executor {
        Executor {
            runtime,
            ports,
            epoch,
            kill,
            board: Arc::new(StatusBoard::default()),
            panics: 0,
            glide: None,
            cursor_at: None,
            earcons: Earcons::new(),
            earcon: None,
            now_ms: 0,
            answer_within: ANSWER_WITHIN,
            watching: None,
        }
    }

    /// The player must not block.
    pub fn set_earcon(&mut self, player: EarconPlayer) {
        self.earcon = Some(player);
    }

    fn play(&mut self, e: Option<Earcon>) {
        let (Some(e), Some(player)) = (e, self.earcon.as_mut()) else {
            return;
        };
        catch("earcon", &mut self.panics, || player(e));
    }

    #[cfg(test)]
    pub fn set_answer_within(&mut self, d: Duration) {
        self.answer_within = d;
    }

    /// Wait for each cursor flight, so the person sees the cursor arrive and then click.
    pub fn set_glide(&mut self, glide: Glide) {
        self.glide = Some(glide);
    }

    /// macOS may ask about the first picture, in front of the app that is worked in. Nothing goes on until that is
    /// over; an unanswered question stops the task.
    fn wait_for_the_picture(&mut self, inbox: &mut VecDeque<Input>) -> Waited {
        let epoch = self.epoch.current();
        let mut asked: Option<std::time::Instant> = None;
        let mut stopped = false;
        while let Some(asks) = self.ports.planner.picture_waits() {
            stopped = self.kill.load(Ordering::SeqCst) || self.epoch.current() != epoch;
            if stopped {
                break;
            }
            if !asks {
                std::thread::sleep(PICTURE_LOOK);
                continue;
            }
            if asked.is_none() {
                self.runtime.hands_are_expected(true);
                self.emit(UiEvent::Say {
                    text: MACOS_ASKS.to_string(),
                    kind: SayKind::Say,
                });
            }
            if asked.get_or_insert_with(std::time::Instant::now).elapsed() >= self.answer_within {
                self.emit(UiEvent::Say {
                    text: MACOS_STILL_ASKS.to_string(),
                    kind: SayKind::Error,
                });
                self.epoch.bump();
                inbox.push_back(Input::Stop);
                stopped = true;
                break;
            }
            std::thread::sleep(QUESTION_LOOK);
        }
        if asked.is_some() {
            if !stopped {
                // The question closes and the app comes back to the front.
                std::thread::sleep(FRONT_COMES_BACK);
            }
            self.runtime.hands_are_expected(false);
        }
        match (stopped, asked) {
            (true, _) => Waited::Stopped,
            (false, Some(_)) => Waited::Answered,
            (false, None) => Waited::Nothing,
        }
    }

    /// `false`: a kill or a newer epoch stopped the wait.
    fn glide_for(&mut self, d: Duration, epoch: Epoch) -> bool {
        let stopped = |kill: &AtomicBool, cell: &EpochCell| {
            kill.load(Ordering::SeqCst) || cell.current() != epoch
        };
        let Some(sleep) = self.glide.as_mut() else {
            return true;
        };
        let mut left = d;
        while !left.is_zero() {
            if stopped(&self.kill, &self.epoch) {
                return false;
            }
            let slice = left.min(GLIDE_SLICE);
            sleep(slice);
            left -= slice;
        }
        !stopped(&self.kill, &self.epoch)
    }

    /// Never panics.
    pub fn handle(&mut self, input: Input, now_ms: u64) {
        self.now_ms = now_ms;
        let tick = matches!(input, Input::Tick);
        let mut inbox = VecDeque::from([input]);
        self.drain(&mut inbox, now_ms);
        if tick && self.earcon.is_some() {
            let e = self.earcons.on_tick(now_ms);
            self.play(e);
        }
    }

    /// As if a step had returned them.
    pub fn run_effects(&mut self, effects: Vec<Effect>, now_ms: u64) {
        self.now_ms = now_ms;
        let mut inbox = VecDeque::new();
        self.apply(effects, &mut inbox);
        self.drain(&mut inbox, now_ms);
    }

    /// One look at what the triggers wait for.
    pub fn watch(&mut self, now_ms: u64) {
        let Some(looks) = self.runtime.looks() else {
            if let Some(w) = self.watching.take() {
                w.log();
            }
            return;
        };
        if self.kill.load(Ordering::SeqCst) {
            return;
        }
        let began = Instant::now();
        let w = self.watching.get_or_insert_with(Watching::new);
        let desk = &mut self.ports.desk;
        let panics = &mut self.panics;
        let controls = (looks.controls.iter())
            .map(|c| {
                let (snap, node) = (*c)?;
                catch("look", panics, || desk.look(snap, node)).flatten()
            })
            .collect();
        let tree = (looks.tree).filter(|_| w.next_tree.is_none_or(|t| began >= t));
        let tree = tree.and_then(|app| {
            let read_began = Instant::now();
            let read = catch("snapshot", panics, || desk.snapshot(&app)).and_then(Result::ok);
            w.next_tree = Some(Instant::now() + read_began.elapsed().max(TREE_REST));
            read.map(Box::new)
        });
        w.looked(began.elapsed());
        self.handle(Input::Looked { controls, tree }, now_ms);
    }

    pub fn apply_settings(&mut self, settings: AtlasSettings, now_ms: u64) {
        self.earcons.set_enabled(settings.sounds);
        let speculates = catch("planner speculates", &mut self.panics, || {
            self.ports.planner.speculates()
        })
        .unwrap_or(false);
        self.handle(Input::SpeculationAvailable(speculates), now_ms);
        self.handle(
            Input::Settings {
                name_required: settings.name_required,
            },
            now_ms,
        );
    }

    /// Carried out, refused or dropped: the planner hears of each.
    fn action_handled(&mut self) {
        let halted = self.runtime.planner_halted();
        catch("planner action_handled", &mut self.panics, || {
            if halted {
                self.ports.planner.turn_halted();
            }
            self.ports.planner.action_handled()
        });
    }

    pub fn set_policy(&mut self, policy: AppPolicy) {
        self.runtime.set_policy(policy);
    }

    /// Effect panics survived so far.
    pub fn panics(&self) -> u32 {
        self.panics
    }

    pub fn board(&self) -> Arc<StatusBoard> {
        self.board.clone()
    }

    fn drain(&mut self, inbox: &mut VecDeque<Input>, now_ms: u64) {
        while let Some(input) = inbox.pop_front() {
            // Every command of the turn was carried out before this.
            let turn_is_over = matches!(
                input,
                Input::PlannerReplan { .. }
                    | Input::PlannerSaidDone { .. }
                    | Input::PlannerRefusedDone { .. }
                    | Input::PlannerEnded { .. }
                    | Input::PlannerDone { .. }
            );
            let watched = self.runtime.watches();
            let step = catch("runtime step", &mut self.panics, || {
                self.runtime.step(input, now_ms)
            });
            self.earcons.set_open(self.runtime.hears_the_room());
            if let Some(effects) = step {
                self.apply(effects, inbox);
            }
            let over = (turn_is_over || watched) && !self.runtime.watches();
            if over || !self.runtime.may_hold() {
                catch("release held", &mut self.panics, || {
                    self.ports.desk.release_held()
                });
            }
        }
    }

    fn apply(&mut self, effects: Vec<Effect>, inbox: &mut VecDeque<Input>) {
        for effect in effects {
            match effect {
                Effect::TakeSnapshot { app, req } => {
                    // The screenshot is grabbed beside the accessibility read, not after it.
                    self.ports.planner.prefetch(&app);
                    if self.wait_for_the_picture(inbox) == Waited::Answered {
                        // The waited-for picture may show the question.
                        self.ports.planner.prefetch(&app);
                    }
                    let read_began = std::time::Instant::now();
                    let result = if self.kill.load(Ordering::SeqCst) {
                        Err(SnapshotError::Failed("stopped by the kill switch".into()))
                    } else {
                        catch("snapshot", &mut self.panics, || {
                            self.ports.desk.snapshot(&app)
                        })
                        .unwrap_or_else(|| Err(SnapshotError::Failed("snapshot panicked".into())))
                    };
                    self.ports
                        .planner
                        .snapshot_took(read_began.elapsed().as_millis() as u64);
                    inbox.push_back(Input::Snapshot { req, result });
                }
                Effect::ReadPoint {
                    pid,
                    x,
                    y,
                    name,
                    req,
                } => {
                    let there = catch("read point", &mut self.panics, || {
                        self.ports.planner.read_point(pid, x, y, &name)
                    });
                    inbox.push_back(Input::PointRead {
                        req,
                        there: there.unwrap_or(false),
                    });
                }
                Effect::Perform {
                    action_id,
                    action,
                    anchor,
                    epoch,
                    snap,
                } => {
                    self.wait_for_the_picture(inbox);
                    // Re-read right before the OS call: other threads may have bumped the epoch or raised kill.
                    let result = if self.kill.load(Ordering::SeqCst) {
                        refused(RefuseReason::UserActive)
                    } else if self.epoch.current() != epoch {
                        refused(RefuseReason::StaleEpoch)
                    } else {
                        self.emit(UiEvent::Step {
                            action_id,
                            text: step_text(&action.action, anchor.as_ref()),
                        });
                        let outlined = anchor.as_ref().and_then(|a| a.frame);
                        if let Some(rect) = outlined {
                            self.emit(UiEvent::Highlight { rect, action_id });
                        }
                        let path = cursor_path(&action.action, anchor.as_ref());
                        let mut arrived = true;
                        if let Some(((x, y), _, label, presses)) = &path {
                            let ms = match self.runtime.hurries(action_id) {
                                true => 0,
                                false => glide_ms(self.cursor_at, (*x, *y)),
                            };
                            self.cursor_at = Some((*x, *y));
                            self.emit(UiEvent::Cursor {
                                x: *x,
                                y: *y,
                                action_id,
                                label: label.clone(),
                                phase: CursorPhase::Fly,
                                ms: Some(ms as u32),
                            });
                            arrived = self.glide_for(Duration::from_millis(ms), epoch);
                            if arrived && *presses {
                                self.emit(UiEvent::Cursor {
                                    x: *x,
                                    y: *y,
                                    action_id,
                                    label: label.clone(),
                                    phase: CursorPhase::Press,
                                    ms: None,
                                });
                            }
                        }
                        let done = if !arrived {
                            // Esc-Esc or a newer utterance while the cursor was on its way.
                            refused(if self.kill.load(Ordering::SeqCst) {
                                RefuseReason::UserActive
                            } else {
                                RefuseReason::StaleEpoch
                            })
                        } else {
                            let performed = std::time::Instant::now();
                            let desk = &mut self.ports.desk;
                            // A panic mid-action: it may have landed, so it is neither retried nor verified.
                            let done = catch("perform", &mut self.panics, || {
                                desk.perform(snap, action_id, &action, anchor.as_ref(), epoch)
                            })
                            .unwrap_or(Actuation {
                                delivery: Delivery::SentUncertain,
                                verify: VerifyOutcome::NoEvidence,
                            });
                            if let Some((_, (x, y), label, _)) = path {
                                self.cursor_at = Some((x, y));
                                self.emit(UiEvent::Cursor {
                                    x,
                                    y,
                                    action_id,
                                    label,
                                    phase: CursorPhase::Rest,
                                    ms: None,
                                });
                            }
                            crate::atlas::logfile::line(&format!(
                                "[atlas-timing] perform action_id={action_id} ms={}",
                                performed.elapsed().as_millis()
                            ));
                            done
                        };
                        // Cleared before the receipt on every path out of the OS call.
                        if outlined.is_some() {
                            self.emit(UiEvent::HighlightClear { action_id });
                        }
                        done
                    };
                    if let Some(shows) = self.ports.desk.take_shown() {
                        inbox.push_back(Input::FieldShows { action_id, shows });
                    }
                    inbox.push_back(Input::Delivered { action_id, result });
                }
                Effect::AskConfirm(req) => self.emit(UiEvent::Confirm(req)),
                Effect::Ui(ev) => self.emit(ev),
                Effect::StartPlanner(req) => {
                    match self.wait_for_the_picture(inbox) {
                        Waited::Nothing => {}
                        // The picture there is may show the question.
                        Waited::Answered => self.ports.planner.prefetch(&req.snapshot.app),
                        Waited::Stopped => continue,
                    }
                    catch("planner start", &mut self.panics, || {
                        self.ports.planner.start(req)
                    });
                }
                // A guess with the question on its picture is worth nothing.
                Effect::Speculate(_) if self.ports.planner.picture_waits() == Some(true) => {}
                Effect::Speculate(req) => {
                    catch("planner speculate", &mut self.panics, || {
                        self.ports.planner.speculate(req)
                    });
                }
                Effect::CancelPlanner => {
                    catch("planner cancel", &mut self.panics, || {
                        self.ports.planner.cancel()
                    });
                }
                Effect::PlannerDoneTaken { epoch } => {
                    catch("planner done_taken", &mut self.panics, || {
                        self.ports.planner.done_taken(epoch)
                    });
                }
                Effect::CloseMenu { snap, node, epoch } => {
                    if !self.kill.load(Ordering::SeqCst) && self.epoch.current() == epoch {
                        catch("close menu", &mut self.panics, || {
                            self.ports.desk.close_menu(snap, node, epoch)
                        });
                    }
                }
            }
        }
    }

    /// The board is told first: a UI that answers the event at once finds it pending.
    fn emit(&mut self, ev: UiEvent) {
        self.board.observe(&ev);
        let name = format!("{EVENT_PREFIX}{}", ev.channel());
        let payload = ev.to_json();
        catch("emit", &mut self.panics, || {
            self.ports.ui.emit(&name, payload)
        });
        if self.earcon.is_some() {
            let e = self.earcons.on_event(&ev, self.now_ms);
            self.play(e);
        }
    }
}

/// The planner waits to hear that its command was handled.
fn is_planner_line(input: &Input) -> bool {
    matches!(input, Input::Action { .. } | Input::Trigger { .. })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Stopped,
}

#[derive(Clone, Copy, Debug)]
pub struct LoopConfig {
    /// Longest wait between two passes; a command wakes it at once.
    pub idle_wait: Duration,
    pub tick_every_ms: u64,
}

pub struct EventLoop {
    exec: Executor,
    sources: Vec<Box<dyn InputSource>>,
    commands: Receiver<Command>,
    cfg: LoopConfig,
    last_tick: Option<u64>,
    /// Received and not handled yet, oldest first.
    held: VecDeque<Command>,
}

impl EventLoop {
    pub fn new(
        exec: Executor,
        sources: Vec<Box<dyn InputSource>>,
        commands: Receiver<Command>,
        cfg: LoopConfig,
    ) -> EventLoop {
        EventLoop {
            exec,
            sources,
            commands,
            cfg,
            last_tick: None,
            held: VecDeque::new(),
        }
    }

    /// A stop does not wait behind queued planner commands (`key down x20` is twenty): those are dropped.
    fn stop_first(&mut self) {
        while let Ok(c) = self.commands.try_recv() {
            self.held.push_back(c);
        }
        let stop = self
            .held
            .iter()
            .rposition(|c| matches!(c, Command::Input(i) if is_stop(i)));
        let Some(mut before) = stop else { return };
        let mut i = 0;
        while i < before {
            if matches!(&self.held[i], Command::Input(i) if is_planner_line(i)) {
                self.held.remove(i);
                before -= 1;
                self.exec.action_handled();
            } else {
                i += 1;
            }
        }
    }

    pub fn iterate(&mut self, now_ms: u64) -> Flow {
        for source in &mut self.sources {
            for input in source.poll() {
                self.exec.handle(input, now_ms);
            }
        }
        loop {
            self.stop_first();
            let command = match self.held.pop_front() {
                Some(c) => c,
                None => match self.commands.try_recv() {
                    Ok(c) => c,
                    Err(TryRecvError::Empty) => break,
                    // Every sender is gone and nothing is queued: nobody can stop us any more.
                    Err(TryRecvError::Disconnected) => return Flow::Stopped,
                },
            };
            match command {
                Command::Input(input) | Command::Aside(input) => {
                    let is_action = is_planner_line(&input);
                    self.exec.handle(input, now_ms);
                    if is_action {
                        self.exec.action_handled();
                    }
                }
                Command::SetPolicy(policy) => self.exec.set_policy(policy),
                Command::Emit(ev) => self.exec.run_effects(vec![Effect::Ui(ev)], now_ms),
                Command::Settings(s) => self.exec.apply_settings(s, now_ms),
                Command::Shutdown => return Flow::Stopped,
            }
        }
        self.exec.watch(now_ms);
        match self.last_tick {
            None => self.last_tick = Some(now_ms),
            Some(t) if now_ms.saturating_sub(t) >= self.cfg.tick_every_ms => {
                self.last_tick = Some(now_ms);
                self.exec.handle(Input::Tick, now_ms);
            }
            Some(_) => {}
        }
        Flow::Continue
    }

    pub fn run(mut self, clock: &dyn Clock) {
        loop {
            if self.iterate(clock.now_ms()) == Flow::Stopped {
                return;
            }
            match self.commands.recv_timeout(self.cfg.idle_wait) {
                Ok(c) => self.held.push_back(c),
                Err(RecvTimeoutError::Timeout) => {}
                // The next `iterate` sees the same and stops.
                Err(RecvTimeoutError::Disconnected) => {}
            }
        }
    }

    pub fn spawn(self, clock: Arc<dyn Clock>) -> std::io::Result<JoinHandle<()>> {
        std::thread::Builder::new()
            .name("atlas-executor".into())
            .spawn(move || self.run(&*clock))
    }
}
