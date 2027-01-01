//! Executor: the imperative shell around `Runtime::step`. `executor_tests.rs` and
//! `commands_tests.rs` are the spec; the contract below is what they pin.
//!
//! # Pieces
//! - `Executor`: owns the `Runtime` and the OS-facing ports. `handle(input, now_ms)` steps the
//!   runtime and carries out the returned effects IN THE ORDER RETURNED. Effects that produce an
//!   answer feed it back to the runtime as the next input (FIFO, until nothing is left):
//!   `TakeSnapshot{app, req}` -> `desk.snapshot(app)` -> `Input::Snapshot{req, result}` (the SAME
//!   `req`); `Perform{snap, ..}` -> `desk.perform(snap, ..)` -> `Input::Delivered`
//!   (the desk acts through the element table of snapshot `snap`, see `SnapshotTable`);
//!   `ReadPoint{pid, x, y, name, req}` -> `planner.read_point(pid, x, y, name)` -> `Input::PointRead` (the SAME `req`).
//!   `AskConfirm(req)` -> `ui.emit("atlas://confirm",
//!   UiEvent::Confirm(req).to_json())`. `Ui(ev)` -> `ui.emit("atlas://<ev.channel()>",
//!   ev.to_json())`. `StartPlanner(r)` / `CancelPlanner` -> `planner.start(r)` / `planner.cancel()`.
//! - Perform and snapshot gates (the executor re-checks what the runtime decided, because another
//!   thread may have moved on in between): a `Perform` whose `epoch` is not `epoch.current()` is
//!   skipped (`desk.perform` is not called), and so is every `Perform` or `TakeSnapshot` while the
//!   kill flag is set. A skipped `Perform` is answered with `Input::Delivered` carrying
//!   `Delivery::Refused(StaleEpoch)` (epoch moved) or `Refused(UserActive)` (kill flag); the runtime
//!   reports a delivery of a voided Perform once, as a receipt with reason "interrupted", and
//!   nothing for an id it does not know. A skipped `TakeSnapshot` is answered with
//!   `Input::Snapshot{req, result: Err(SnapshotError::Failed(..))}` (same `req`).
//! - Before `desk.snapshot`, `desk.perform` and `planner.start` the executor waits while `planner.picture_waits()`:
//!   macOS may ask the person about the first picture, in front of the app that is worked in. Then the same work goes
//!   on. Nothing is guessed ahead meanwhile, and a question that stays is the end of the task (`Input::Stop`).
//! - `act_gate` is the one decision behind the `MacAct` gate closure (`may_continue`): kill flag,
//!   epoch, the takeover cell and a LIVE `input_tap::hands_off()` (a password is typed, or the screen is locked).
//! - On-screen presence: for a `Perform` that passes the gates the executor emits, in this order,
//!   `UiEvent::Step{action_id, text}` (always), `UiEvent::Highlight{rect, action_id}` (only when the anchor
//!   recorded a frame), then calls `desk.perform`, then `UiEvent::HighlightClear{action_id}` if it
//!   highlighted (also after a panic in the desk), and only then does the receipt follow. A skipped
//!   `Perform` emits none of them.
//! - AI cursor: for a pointer action (`Press`, `ShowMenu` on an element with a
//!   frame, `ClickAt`, `DragAt`) the executor also emits `UiEvent::Cursor` `fly` at the target (after the
//!   `Step`/`Highlight`), `press` right before `desk.perform` and `rest` after it returns (the `rest` of a drag
//!   is at its end point). Typing into a field with a frame flies there too (`fly`, `rest`, label "Typing…",
//!   no `press`). Other actions move no cursor. See `cursor_path`.
//! - The glide: the `fly` carries `ms`, how long the flight takes (`glide_ms`), and with a glide set
//!   (`set_glide`; production sleeps) the executor waits that long before `press` and the OS call, so the
//!   person sees the cursor arrive and then click, like a hand. The wait is cut into 10 ms slices; a kill
//!   or an epoch change during it cancels the action (`Refused`), clears the outline and sends no `rest`.
//! - Earcons: with a player set (`set_earcon`), every UI event `emit`ted and every `Input::Tick`
//!   is shown to the `Earcons` state machine (`earcon.rs`) and the sound it names is handed to the
//!   player, under `catch` like any other seam. No player: no sound.
//! - `SnapshotTable<T>` is what a `DeskPort` keeps its per-snapshot element tables in.
//! - Serial: the executor calls the desk from one thread, one call at a time (a `Perform` never
//!   overlaps another `Perform` or a snapshot). Queued Performs of one batch run in order, and the
//!   kill flag is re-read before each of them (a kill raised during the first drops the second).
//! - Panics: every effect runs under `catch_unwind` (no build of Atlas may use
//!   `panic = "abort"`). A panic is counted (`panics()`), logged with
//!   `eprintln!("[atlas-exec] ..")`, and the batch goes on with the next effect. A panic in
//!   `desk.perform` is answered with `Delivery::SentUncertain` + `VerifyOutcome::NoEvidence` (the
//!   action may have landed, so the receipt is `delivered_unverified`, `retry_safe: false`). A panic
//!   in `desk.snapshot` is answered with `Snapshot(Err(SnapshotError::Failed(..)))`. A panic in the
//!   emitter, the planner or the store is only counted.
//! - `StatusBoard` mirrors what the UI was told (state, voice, reason, pending confirmation ids) so
//!   the Tauri commands can answer without asking the loop thread. The executor feeds it every
//!   `UiEvent` it emits (including the forwarded `AskConfirm`), and does so BEFORE it calls the
//!   emitter, so a UI that reacts to an event can answer it at once (`confirm_respond` checks the
//!   board).
//!
//! # Triggers
//! While the runtime has triggers (`Runtime::looks`), every pass of the loop ends with one look at their controls
//! (`DeskPort::look`) and `Input::Looked`. The whole window is read for them only where that is needed, and then it
//! rests for as long as the reading took. Their first step does not wait for the cursor (`Runtime::hurries`).
//!
//! # What is held down
//! A key or the mouse button that an action left down (`Hold::Open`) is let go (`DeskPort::release_held`) after every
//! input that ends the planner's turn (with triggers: when the last of them is over), and after every input on which
//! the runtime says that nothing may be held (`Runtime::may_hold`: a stop, a refused or failed command, the person's
//! hands, no planner at work).
//!
//! # The loop
//! `EventLoop::iterate(now_ms)` is one pass: (1) poll every source in the order given, handling the
//! inputs of each in order; (2) drain the command channel without blocking, FIFO; (3) when
//! `now_ms - last_tick >= cfg.tick_every_ms` handle ONE `Input::Tick` (the first pass only records
//! the time). `Command::Shutdown` ends the pass at once (`Flow::Stopped`): commands queued before it
//! were handled, those after it are not. `run` blocks: it repeats `iterate(clock.now_ms())`, between
//! passes waiting up to `cfg.idle_wait` for a command (a command wakes it immediately, so a stop
//! never waits out `idle_wait`), and returns on `Shutdown` or when every command sender is gone.
//! `spawn` runs `run` on a thread named `atlas-executor`.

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

/// Tauri event name for a UI channel suffix.
pub const EVENT_PREFIX: &str = "atlas://";
/// File of the per-app allow/deny book under the app data dir.
pub const POLICY_FILE: &str = "atlas-apps.json";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic under one of these locks is survived by the executor (`catch`), so a poisoned lock
    // still holds consistent data.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// Unix epoch milliseconds from the system clock.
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

/// The OS seam of the executor: production is `snapshot_pid_with_elements` + `actuate` over `MacAct`.
pub trait DeskPort: Send {
    fn snapshot(&mut self, app: &AppRef) -> Result<Snapshot, SnapshotError>;
    /// `snap` is the snapshot the action was resolved on; production acts through that snapshot's
    /// live elements (an unknown or evicted `snap` is `Refused(StaleRef)`, nothing is sent).
    fn perform(
        &mut self,
        snap: SnapshotId,
        action_id: u64,
        action: &ResolvedAction,
        anchor: Option<&Anchor>,
        epoch: Epoch,
    ) -> Actuation;
    /// Closes the menu that `node` of the snapshot `snap` opened (`None`: one of the menu bar), if it is open.
    fn close_menu(&mut self, _snap: SnapshotId, _node: Option<NodeId>, _epoch: Epoch) {}
    /// The element `node` of `snap` as it is now. `None`: it is gone or gives no answer.
    fn look(&mut self, _snap: SnapshotId, _node: NodeId) -> Option<Seen> {
        None
    }
    /// What a field shows after the last `perform`, if that looked.
    fn take_shown(&mut self) -> Option<String> {
        None
    }
    /// Lets go of every key and of the mouse button that an action left down.
    fn release_held(&mut self) {}
}

/// The recent snapshots' per-snapshot payload (the `MacAct` with its element table), keyed by
/// `SnapshotId`. Contract:
/// - holds at most `cap` entries (`cap == 0` is treated as 1); inserting beyond that evicts the
///   OLDEST INSERTED entry;
/// - `SnapshotId(0)` is never valid (the runtime refuses it): `insert` ignores it and `get(0)` is
///   `None`;
/// - inserting an id that is present replaces its payload and counts as the newest insertion;
/// - `get` of an unknown or evicted id is `None`; `clear` forgets everything (a kill, a stop).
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

/// The gate behind `ActOs::may_continue` for one `Perform`. Order of the
/// checks, first failure wins:
/// 1. kill flag set -> `Refused(UserActive)`;
/// 2. `epoch.current() != expected` -> `Refused(StaleEpoch)`;
/// 3. cell paused or killed -> `Refused(UserActive)`;
/// 4. `secure_input` (the live `IsSecureEventInputEnabled()` reading) -> `Refused(SecureInput)`:
///    with Secure Event Input on, the tap cannot see Esc, so nothing may act. It outranks a
///    keyboard-blind cell, which the tap publishes for this very reason;
/// 5. cell keyboard-blind (the tap is off) -> `Refused(UserActive)`.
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

/// Where UI events go: `event` is the full Tauri event name (`atlas://state`, ...).
pub trait UiEmitter: Send + Sync {
    fn emit(&self, event: &str, payload: serde_json::Value);
}

/// The per-app policy book on disk.
pub trait PolicyStore: Send {
    /// Nothing stored yet is an empty policy. What cannot be read is an error, as a sentence for the user: the apps
    /// that must be left alone are not known.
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

/// A producer of runtime inputs, polled by the loop thread; `poll` never blocks.
pub trait InputSource: Send {
    fn poll(&mut self) -> Vec<Input>;
}

/// Whether the user can be heard -> `Input::VoiceStatus` on change only. The assumed first status is
/// `Disconnected` (the runtime starts with voice `Absent`), so a first poll that still reads
/// `Disconnected` yields nothing.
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

/// Takeover transitions of the input tap -> `Input::Takeover`, in order.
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
        // A dropped sender (the tap thread ended) is not an error: nothing more will come.
        std::iter::from_fn(|| self.rx.try_recv().ok())
            .map(Input::Takeover)
            .collect()
    }
}

/// The observer's event log -> `Input::Desk`, in order. Events logged before the reader was made
/// are not delivered (reader semantics of `EventLog::reader`).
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

/// The frontmost-app tracker -> `Input::Frontmost` when the app changed (first `Some`, then each
/// change); `None` (no app but Atlas known) yields nothing and forgets nothing.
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

/// The last app in front that is not Atlas -> `Input::BehindOwn` when it changed (first `Some`, then each
/// change, an app coming back after it was gone included) and `Input::BehindOwnGone` once when it
/// goes from `Some` to `None` (it quit), so the runtime stops aiming at a dead pid.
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

/// What reaches the loop thread besides the sources.
// Commands are queued by value and rare (a few per second at most), so the size of `Input` does not
// matter; boxing it would only make every sender write `Box::new`.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Input(Input),
    /// An input like any other, by which the planner's port tells something about its turn before the input that ends it.
    Aside(Input),
    /// The policy changed (Settings): the runtime's book is replaced (`Runtime::set_policy`).
    SetPolicy(AppPolicy),
    /// A UI event that does not come out of the runtime (the null planner's "not available").
    Emit(UiEvent),
    /// The Atlas settings changed (or a run started with them): earcons on/off, and the runtime is told
    /// whether voice commands need the spoken name.
    Settings(AtlasSettings),
    Shutdown,
}

/// Voice events -> the loop's command channel, on a thread named `atlas-voice-fwd`. A `Final`
/// that is a new command (`runtime::final_is_a_command`) bumps `epoch` BEFORE it is forwarded: the
/// loop thread may be inside a long `Perform`, and the bump is what makes the actuator's per-chunk
/// `may_continue` stop it. A `SpeechStart` does not: a cough or the rest of a sentence must not
/// stop the running task (the runtime decides on the final). Order is
/// preserved; the thread ends when `rx` is disconnected (the client was dropped) or when `tx` is
/// (the loop is gone).
///
/// `name_required` is the setting "only with the name": read at every final, never captured at spawn. While it is set, a command final that was not said to Atlas (a TV, a colleague)
/// does not bump the epoch, so it cannot void a running task; it is still forwarded, in order, and the
/// runtime drops it. A spoken stop (`says_stop`) always bumps it: the loop, which will read the stop, may be busy with
/// a long action until then.
/// Nor does the final of an utterance the runtime is acting on already (`EpochCell::claim`), nor what is said in the room
/// while a task goes on (`EpochCell::goes_on`): the planner decides on that.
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
    /// Fold one emitted event in: `State` sets state/voice/reason; `Confirm` adds the id to the
    /// pending list; `ConfirmClosed` removes it; every other event changes nothing.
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

    /// `Idle` until told otherwise.
    pub fn state(&self) -> UiState {
        lock(&self.inner).state
    }

    /// `Absent` until told otherwise.
    pub fn voice(&self) -> VoiceState {
        lock(&self.inner).voice
    }

    pub fn reason(&self) -> Option<String> {
        lock(&self.inner).reason.clone()
    }

    /// The app Atlas acts on, as the last `State` event named it.
    pub fn target_app(&self) -> Option<String> {
        lock(&self.inner).target_app.clone()
    }

    /// Pending confirmation ids, oldest first.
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

/// Run `f`; a panic is counted and logged, and yields `None`.
fn catch<R>(what: &str, panics: &mut u32, f: impl FnOnce() -> R) -> Option<R> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => Some(r),
        // Its place is in the log already (`logfile::panic_line`); its text may hold what was on the screen.
        Err(_) => {
            *panics += 1;
            crate::atlas::logfile::line(&format!("[atlas-exec] {what} panicked"));
            None
        }
    }
}

/// Where the pointer goes, where it rests afterwards, the label chip, and whether it presses there.
type CursorPath = ((f64, f64), (f64, f64), Option<String>, bool);

/// The flight of a cursor that is not on screen yet (it comes out of the pill; the overlay knows where).
pub const FIRST_GLIDE_MS: u64 = 100;
/// The shortest and longest flight before a click: long enough to be seen, short enough not to drag.
/// Keys of one keypad are ~60 points apart: their flights sit at the floor, so a run of clicks stays quick.
pub const GLIDE_MIN_MS: u64 = 60;
pub const GLIDE_MAX_MS: u64 = 200;
/// Flight speed between the bounds, in points per millisecond.
const GLIDE_PT_PER_MS: f64 = 4.0;
const GLIDE_SLICE: Duration = Duration::from_millis(10);

/// How long the AI cursor flies from `from` (where it last was; `None`: not on screen) to `to`.
pub fn glide_ms(from: Option<(f64, f64)>, to: (f64, f64)) -> u64 {
    match from {
        None => FIRST_GLIDE_MS,
        Some((x, y)) => {
            let d = (to.0 - x).hypot(to.1 - y);
            ((d / GLIDE_PT_PER_MS).round() as u64).clamp(GLIDE_MIN_MS, GLIDE_MAX_MS)
        }
    }
}

/// Waits out one slice of a cursor flight (production: `std::thread::sleep`).
pub type Glide = Box<dyn FnMut(Duration) + Send>;

/// Plays one earcon (production: `afplay` on a thread of its own, so it never blocks the loop).
pub type EarconPlayer = Box<dyn FnMut(Earcon) + Send>;

/// Where the AI cursor goes for `action`: the point it presses and the point it rests at afterwards, with
/// the label chip text. `None` for an action that moves no pointer.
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
        // A hover flies there and rests: nothing is pressed, so no ripple.
        Action::Hover { x, y } => Some(((*x, *y), (*x, *y), None, false)),
        // Typing goes where the text goes: a little in from the field's left edge, at its middle.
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
    /// `None`: the cursor flights are not waited for (tests); see the module doc, "The glide".
    glide: Option<Glide>,
    /// Where the last flight went, for the length of the next one.
    cursor_at: Option<(f64, f64)>,
    /// Which sound the events and ticks call for; played by `earcon` (`None`: silent).
    earcons: Earcons,
    earcon: Option<EarconPlayer>,
    /// The clock of the step being carried out, for the earcons' 2 s and 120 ms rules.
    now_ms: u64,
    answer_within: Duration,
    watching: Option<Watching>,
}

/// Said while macOS asks about the picture of the screen.
pub const MACOS_ASKS: &str =
    "macOS asks whether Atlas may see the screen. Answer it there, then I go on.";
/// Said when nobody answered that.
pub const MACOS_STILL_ASKS: &str =
    "macOS still asks whether Atlas may see the screen, so I stopped. Answer it there, then say it again.";
/// The answer of the person is waited for this long.
const ANSWER_WITHIN: Duration = Duration::from_secs(120);
const PICTURE_LOOK: Duration = Duration::from_millis(20);
/// While it asks: each look goes through the windows on the screen.
const QUESTION_LOOK: Duration = Duration::from_millis(100);
const FRONT_COMES_BACK: Duration = Duration::from_millis(400);

/// The least time between two readings of the whole window for a trigger.
const TREE_REST: Duration = Duration::from_millis(50);

/// The looks at the controls of the triggers that stand, counted for the log.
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

/// How the wait for a picture ended.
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

    /// Play the earcons the UI events call for (module doc). The player must not block.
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

    /// Wait for each cursor flight before the click it leads to (module doc, "The glide").
    pub fn set_glide(&mut self, glide: Glide) {
        self.glide = Some(glide);
    }

    /// macOS may ask the person about the first picture, in front of the app that is worked in, also beside a picture
    /// it has handed out already. Nothing goes on before that is over. A kill or a newer epoch ends the wait, and so
    /// does a question that nobody answers: the task is stopped then.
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

    /// Waits `d` in slices while neither a kill nor a newer epoch says stop. `false`: stopped.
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

    /// Step the runtime with `input` and carry out everything that follows from it (see the module
    /// contract). Never panics.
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

    /// Carry out effects as if a step had returned them (including the feedback), for the
    /// gates and the ordering rules.
    pub fn run_effects(&mut self, effects: Vec<Effect>, now_ms: u64) {
        self.now_ms = now_ms;
        let mut inbox = VecDeque::new();
        self.apply(effects, &mut inbox);
        self.drain(&mut inbox, now_ms);
    }

    /// One look at what the triggers wait for (module doc, "Triggers").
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

    /// Apply the Atlas settings (`Command::Settings`, and at launch): earcons on or off, and the runtime
    /// hears the rest, including whether the planner can speculate (its settings may have changed too).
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

    /// The planner hears that one more of its commands was carried out, refused or dropped.
    fn action_handled(&mut self) {
        let halted = self.runtime.planner_halted();
        catch("planner action_handled", &mut self.panics, || {
            if halted {
                self.ports.planner.turn_halted();
            }
            self.ports.planner.action_handled()
        });
    }

    /// Replace the runtime's policy book (`Command::SetPolicy`).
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

    /// Step the runtime with every queued input, FIFO, until nothing is left.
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
                        // The one that was waited for may show the question.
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
                    // Re-read right before the OS call: the voice thread may have bumped the epoch
                    // and the tap may have raised the kill flag since the runtime decided.
                    let result = if self.kill.load(Ordering::SeqCst) {
                        refused(RefuseReason::UserActive)
                    } else if self.epoch.current() != epoch {
                        refused(RefuseReason::StaleEpoch)
                    } else {
                        // The person looks at another app, so say what is about to happen and where.
                        // Only for a Perform that goes ahead; a skipped one shows nothing.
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
                            // The person sees the cursor arrive, then the click.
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
                        // Before the receipt (queued below), on every path out of the OS call.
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

/// A command of the planner, which waits to hear that it was handled.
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
    /// Longest wait between two passes (the sources' polling period in production, ~10 ms).
    pub idle_wait: Duration,
    /// One `Input::Tick` this often (ms of the injected clock).
    pub tick_every_ms: u64,
}

pub struct EventLoop {
    exec: Executor,
    sources: Vec<Box<dyn InputSource>>,
    commands: Receiver<Command>,
    cfg: LoopConfig,
    last_tick: Option<u64>,
    /// A command `run` received while waiting; the next pass handles it first (after the sources).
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

    /// A stop does not wait behind the planner's commands queued before it (`key down x20` is twenty):
    /// those are dropped, everything else keeps its order.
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
