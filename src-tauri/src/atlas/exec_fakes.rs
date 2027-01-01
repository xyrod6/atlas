//! Test doubles for the executor, the loop and the handle. `#[cfg(test)]` only. Everything
//! observable is behind an `Arc`, so a test can keep a reference after the double moved into the
//! executor or onto the loop thread. Nothing here touches the real desktop.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::action::{Action, Delivery, Hold, RefuseReason, ResolvedAction, VerifyOutcome};
use super::actuate::{Actuation, Anchor};
use super::epoch::EpochCell;
use super::executor::{
    Clock, DeskPort, Executor, InputSource, PolicyStore, Ports, UiEmitter, EVENT_PREFIX,
};
use super::fakes::{mail_app, FakeDesktop, MAIL_BUNDLE, OWN_PID};
use super::model::{AppRef, Epoch, NodeId, Snapshot, SnapshotId};
use super::runtime::{Input, PlannerPort, PlannerRequest, Runtime, RuntimeConfig, SnapshotError};
use super::safety::AppPolicy;
use super::takeover::TakeoverCell;
use super::trigger::Seen;
use super::{Parts, Platform, StartEnv, StartError};

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long a test waits for something another thread must do.
pub const DEADLINE: Duration = Duration::from_secs(5);

pub fn allowing_mail() -> AppPolicy {
    let mut p = AppPolicy::default();
    p.allow(MAIL_BUNDLE);
    p
}

// ---------------------------------------------------------------------------------------
// Clock and trace
// ---------------------------------------------------------------------------------------

/// Injected clock; the same `Arc<AtomicU64>` stamps the fake desktop's snapshots.
#[derive(Clone, Debug)]
pub struct ManualClock(pub Arc<AtomicU64>);

impl ManualClock {
    pub fn new(start_ms: u64) -> ManualClock {
        ManualClock(Arc::new(AtomicU64::new(start_ms)))
    }

    pub fn advance(&self, ms: u64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// One ordered log shared by every fake of a rig: what happened, in which order.
pub type Trace = Arc<Mutex<Vec<String>>>;

pub fn new_trace() -> Trace {
    Arc::new(Mutex::new(Vec::new()))
}

fn note(trace: &Option<Trace>, line: impl Into<String>) {
    if let Some(t) = trace {
        lock(t).push(line.into());
    }
}

// ---------------------------------------------------------------------------------------
// Desk
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct PerformRec {
    pub id: u64,
    pub action: ResolvedAction,
    pub epoch: Epoch,
    pub snap: SnapshotId,
}

#[derive(Debug, Default)]
pub struct DeskLog {
    pub snapshots: AtomicUsize,
    pub performs: Mutex<Vec<PerformRec>>,
    pub closed_menus: Mutex<Vec<(SnapshotId, Option<NodeId>, Epoch)>>,
    /// An action left a key or the mouse button down.
    pub held: AtomicBool,
    active: AtomicUsize,
    /// Most `perform` + `snapshot` calls ever running at the same moment.
    pub max_active: AtomicUsize,
}

impl DeskLog {
    pub fn perform_count(&self) -> usize {
        lock(&self.performs).len()
    }

    pub fn snapshot_count(&self) -> usize {
        self.snapshots.load(Ordering::SeqCst)
    }
}

struct Busy<'a>(&'a DeskLog);

impl<'a> Busy<'a> {
    fn enter(log: &'a DeskLog) -> Busy<'a> {
        let now = log.active.fetch_add(1, Ordering::SeqCst) + 1;
        log.max_active.fetch_max(now, Ordering::SeqCst);
        Busy(log)
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Shared cells of one executor under test.
#[derive(Clone)]
pub struct Env {
    pub epoch: Arc<EpochCell>,
    pub kill: Arc<AtomicBool>,
    pub cell: Arc<TakeoverCell>,
    pub clock: ManualClock,
}

impl Env {
    pub fn new() -> Env {
        Env {
            epoch: Arc::new(EpochCell::default()),
            kill: Arc::new(AtomicBool::new(false)),
            cell: Arc::new(TakeoverCell::default()),
            clock: ManualClock::new(10_000),
        }
    }

    pub fn now(&self) -> u64 {
        self.clock.now_ms()
    }
}

/// Changes what the desktop shows.
pub type ChangesDesk = Box<dyn FnMut(&mut FakeDesktop) + Send>;

/// A desktop that answers from `FakeDesktop` (Mail), stamping snapshots with the injected clock.
pub struct FakeDeskPort {
    pub log: Arc<DeskLog>,
    pub desk: FakeDesktop,
    now: ManualClock,
    pub trace: Option<Trace>,
    /// Runs inside `perform` after the call is recorded (a user pressing Esc mid-action, a panic).
    pub before_perform: Option<Box<dyn FnMut(u64) + Send>>,
    /// Runs inside `snapshot` (an utterance starting while the app is being read).
    pub before_snapshot: Option<Box<dyn FnMut() + Send>>,
    /// Runs inside `look` (a page that changes while a trigger stands).
    pub before_look: Option<ChangesDesk>,
    pub snapshot_panics: bool,
    /// What `perform` returns.
    pub result: Actuation,
    probe: Arc<()>,
    /// Snapshot ids this desk handed out (its "element tables").
    known: Vec<SnapshotId>,
}

impl FakeDeskPort {
    pub fn new(clock: &ManualClock) -> FakeDeskPort {
        FakeDeskPort {
            log: Arc::new(DeskLog::default()),
            desk: FakeDesktop::mail(),
            now: clock.clone(),
            trace: None,
            before_perform: None,
            before_snapshot: None,
            before_look: None,
            snapshot_panics: false,
            result: Actuation {
                delivery: Delivery::Sent,
                verify: VerifyOutcome::Verified,
            },
            probe: Arc::new(()),
            known: Vec::new(),
        }
    }

    /// Pretend this snapshot id was produced earlier (for tests that hand-craft a `Perform`).
    pub fn know(&mut self, id: SnapshotId) {
        self.known.push(id);
    }

    /// Its strong count is 1 once the port (and so the thread that owned it) is gone.
    pub fn probe(&self) -> Arc<()> {
        self.probe.clone()
    }
}

impl DeskPort for FakeDeskPort {
    fn snapshot(&mut self, app: &AppRef) -> Result<Snapshot, SnapshotError> {
        let _busy = Busy::enter(&self.log);
        self.log.snapshots.fetch_add(1, Ordering::SeqCst);
        note(&self.trace, format!("snapshot:{}", app.pid));
        if let Some(h) = self.before_snapshot.as_mut() {
            h();
        }
        if self.snapshot_panics {
            panic!("fake snapshot panic");
        }
        let s = self.desk.snapshot(self.now.now_ms());
        self.known.push(s.id);
        Ok(s)
    }

    fn look(&mut self, _snap: SnapshotId, node: NodeId) -> Option<Seen> {
        if let Some(h) = self.before_look.as_mut() {
            h(&mut self.desk);
        }
        let n = self.desk.nodes.get(node.0 as usize)?;
        Some(Seen {
            title: n.title.clone(),
            desc: n.desc.clone(),
            value: n.value.clone(),
            enabled: Some(true),
        })
    }

    fn perform(
        &mut self,
        snap: SnapshotId,
        action_id: u64,
        action: &ResolvedAction,
        _anchor: Option<&Anchor>,
        epoch: Epoch,
    ) -> Actuation {
        let _busy = Busy::enter(&self.log);
        lock(&self.log.performs).push(PerformRec {
            id: action_id,
            action: action.clone(),
            epoch,
            snap,
        });
        // Like production: an element table that this desk never produced cannot be acted through.
        if !self.known.contains(&snap) {
            return Actuation {
                delivery: Delivery::Refused(RefuseReason::StaleRef),
                verify: VerifyOutcome::NoEvidence,
            };
        }
        note(&self.trace, format!("perform:{action_id}"));
        if let Some(h) = self.before_perform.as_mut() {
            h(action_id);
        }
        if let Action::Key(k) = &action.action {
            self.log
                .held
                .fetch_or(k.hold == Hold::Open, Ordering::SeqCst);
        }
        self.result
    }

    fn close_menu(&mut self, snap: SnapshotId, node: Option<NodeId>, epoch: Epoch) {
        lock(&self.log.closed_menus).push((snap, node, epoch));
    }

    fn release_held(&mut self) {
        self.log.held.store(false, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------------------
// UI, planner, store
// ---------------------------------------------------------------------------------------

type Hook = Box<dyn FnMut(&str, &Value) + Send>;

pub struct RecordingEmitter {
    events: Mutex<Vec<(String, Value)>>,
    cv: Condvar,
    hook: Mutex<Option<Hook>>,
    trace: Option<Trace>,
}

impl RecordingEmitter {
    pub fn new(trace: Option<Trace>) -> Arc<RecordingEmitter> {
        Arc::new(RecordingEmitter {
            events: Mutex::new(Vec::new()),
            cv: Condvar::new(),
            hook: Mutex::new(None),
            trace,
        })
    }

    /// Called for every emit, before it is recorded (and may panic).
    pub fn set_hook(&self, h: impl FnMut(&str, &Value) + Send + 'static) {
        *lock(&self.hook) = Some(Box::new(h));
    }

    pub fn all(&self) -> Vec<(String, Value)> {
        lock(&self.events).clone()
    }

    /// Payloads sent on the channel `atlas://<suffix>`.
    pub fn on(&self, suffix: &str) -> Vec<Value> {
        let name = format!("{EVENT_PREFIX}{suffix}");
        lock(&self.events)
            .iter()
            .filter(|(n, _)| *n == name)
            .map(|(_, v)| v.clone())
            .collect()
    }

    /// `type` fields of everything on the channel.
    pub fn types_on(&self, suffix: &str) -> Vec<String> {
        self.on(suffix)
            .iter()
            .map(|v| v["type"].as_str().unwrap_or("?").to_string())
            .collect()
    }

    pub fn receipts(&self) -> Vec<Value> {
        self.on("receipt")
    }

    pub fn states(&self) -> Vec<String> {
        self.on("state")
            .iter()
            .map(|v| v["state"].as_str().unwrap_or("?").to_string())
            .collect()
    }

    /// Block until `pred` holds over the events so far, or `DEADLINE`.
    pub fn wait_for(&self, pred: impl Fn(&[(String, Value)]) -> bool) -> bool {
        let end = Instant::now() + DEADLINE;
        let mut g = lock(&self.events);
        loop {
            if pred(&g) {
                return true;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            g = self
                .cv
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    pub fn wait_receipts(&self, n: usize) -> bool {
        self.wait_for(|e| {
            e.iter()
                .filter(|(name, _)| name.ends_with("/receipt"))
                .count()
                >= n
        })
    }

    pub fn wait_state(&self, state: &str) -> bool {
        self.wait_for(|e| {
            e.iter()
                .any(|(n, v)| n.ends_with("/state") && v["state"] == state)
        })
    }

    pub fn wait_type(&self, ty: &str) -> bool {
        self.wait_for(|e| e.iter().any(|(_, v)| v["type"] == ty))
    }
}

impl UiEmitter for RecordingEmitter {
    fn emit(&self, event: &str, payload: Value) {
        if let Some(h) = lock(&self.hook).as_mut() {
            h(event, &payload);
        }
        note(
            &self.trace,
            format!("emit:{}", event.strip_prefix(EVENT_PREFIX).unwrap_or(event)),
        );
        lock(&self.events).push((event.to_string(), payload));
        self.cv.notify_all();
    }
}

pub struct SharedPlanner {
    pub started: Arc<Mutex<Vec<PlannerRequest>>>,
    pub cancels: Arc<AtomicUsize>,
    /// The epochs `PlannerPort::done_taken` was called with, in order.
    pub done_taken: Arc<Mutex<Vec<Epoch>>>,
    /// What `PlannerPort::speculate` was asked, in order.
    pub speculated: Arc<Mutex<Vec<PlannerRequest>>>,
    pub panic_on_start: bool,
    pub panic_on_done_taken: bool,
    pub panic_on_speculate: bool,
    /// The name `PlannerPort::read_point` finds.
    pub at_point: Option<&'static str>,
    /// What `PlannerPort::picture_waits` says, call after call; then nothing waits.
    pub picture: Arc<Mutex<VecDeque<Option<bool>>>>,
    pub trace: Option<Trace>,
}

impl SharedPlanner {
    pub fn new() -> SharedPlanner {
        SharedPlanner {
            started: Arc::new(Mutex::new(Vec::new())),
            cancels: Arc::new(AtomicUsize::new(0)),
            done_taken: Arc::new(Mutex::new(Vec::new())),
            speculated: Arc::new(Mutex::new(Vec::new())),
            panic_on_start: false,
            panic_on_done_taken: false,
            panic_on_speculate: false,
            at_point: None,
            picture: Arc::default(),
            trace: None,
        }
    }
}

impl PlannerPort for SharedPlanner {
    fn start(&mut self, req: PlannerRequest) {
        note(&self.trace, "planner.start");
        if self.panic_on_start {
            panic!("fake planner panic");
        }
        lock(&self.started).push(req);
    }

    fn cancel(&mut self) {
        note(&self.trace, "planner.cancel");
        self.cancels.fetch_add(1, Ordering::SeqCst);
    }

    fn done_taken(&mut self, epoch: Epoch) {
        note(&self.trace, "planner.done_taken");
        if self.panic_on_done_taken {
            panic!("fake planner panic");
        }
        lock(&self.done_taken).push(epoch);
    }

    fn prefetch(&mut self, _app: &AppRef) {
        note(&self.trace, "picture");
    }

    fn picture_waits(&self) -> Option<bool> {
        lock(&self.picture).pop_front().flatten()
    }

    fn read_point(&mut self, _pid: i32, _x: f64, _y: f64, name: &str) -> bool {
        note(&self.trace, "planner.read_point");
        self.at_point == Some(name)
    }

    fn speculate(&mut self, req: PlannerRequest) {
        note(&self.trace, "planner.speculate");
        if self.panic_on_speculate {
            panic!("fake planner panic");
        }
        lock(&self.speculated).push(req);
    }
}

pub struct RecordingStore {
    pub initial: AppPolicy,
    pub saved: Arc<Mutex<Vec<AppPolicy>>>,
    pub fail: bool,
}

impl RecordingStore {
    pub fn new(initial: AppPolicy) -> RecordingStore {
        RecordingStore {
            initial,
            saved: Arc::new(Mutex::new(Vec::new())),
            fail: false,
        }
    }
}

impl PolicyStore for RecordingStore {
    fn load(&self) -> Result<AppPolicy, String> {
        let saved = lock(&self.saved).last().cloned();
        Ok(saved.unwrap_or_else(|| self.initial.clone()))
    }

    fn save(&mut self, policy: &AppPolicy) -> Result<(), String> {
        if self.fail {
            return Err("disk full".into());
        }
        lock(&self.saved).push(policy.clone());
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------
// Sources
// ---------------------------------------------------------------------------------------

/// Hands out what the test queued, all of it on the next poll.
#[derive(Clone, Default)]
pub struct ScriptedSource(pub Arc<Mutex<VecDeque<Input>>>);

impl ScriptedSource {
    pub fn new(inputs: Vec<Input>) -> ScriptedSource {
        ScriptedSource(Arc::new(Mutex::new(inputs.into())))
    }

    pub fn push(&self, i: Input) {
        lock(&self.0).push_back(i);
    }
}

impl InputSource for ScriptedSource {
    fn poll(&mut self) -> Vec<Input> {
        lock(&self.0).drain(..).collect()
    }
}

// ---------------------------------------------------------------------------------------
// A synchronous rig: one executor, no thread
// ---------------------------------------------------------------------------------------

pub struct Rig {
    pub exec: Executor,
    pub env: Env,
    pub desk: Arc<DeskLog>,
    pub ui: Arc<RecordingEmitter>,
    pub planner_started: Arc<Mutex<Vec<PlannerRequest>>>,
    pub planner_cancels: Arc<AtomicUsize>,
    pub planner_done_taken: Arc<Mutex<Vec<Epoch>>>,
    /// The requests handed to `PlannerPort::speculate`.
    pub planner_speculated: Arc<Mutex<Vec<PlannerRequest>>>,
    /// What `PlannerPort::picture_waits` says, call after call.
    pub picture: Arc<Mutex<VecDeque<Option<bool>>>>,
    pub trace: Trace,
}

impl Rig {
    /// Mail in front, `policy` in force.
    pub fn new(policy: AppPolicy) -> Rig {
        let env = Env::new();
        let mut desk = FakeDeskPort::new(&env.clock);
        // Hand-crafted `Perform { snap: SnapshotId(1) }` effects act through a table this desk knows.
        desk.know(SnapshotId(1));
        Rig::with(env, desk, SharedPlanner::new(), policy)
    }

    pub fn with(
        env: Env,
        mut desk: FakeDeskPort,
        mut planner: SharedPlanner,
        policy: AppPolicy,
    ) -> Rig {
        let trace = new_trace();
        desk.trace = Some(trace.clone());
        planner.trace = Some(trace.clone());
        let ui = RecordingEmitter::new(Some(trace.clone()));
        let picture = planner.picture.clone();
        let (desk_log, started, cancels, done_taken, speculated) = (
            desk.log.clone(),
            planner.started.clone(),
            planner.cancels.clone(),
            planner.done_taken.clone(),
            planner.speculated.clone(),
        );
        let rt = Runtime::new(
            RuntimeConfig {
                own_pid: OWN_PID,
                policy,
            },
            env.epoch.clone(),
            env.kill.clone(),
            env.cell.clone(),
        );
        let ports = Ports {
            desk: Box::new(desk),
            planner: Box::new(planner),
            ui: ui.clone(),
        };
        let exec = Executor::new(rt, ports, env.epoch.clone(), env.kill.clone());
        Rig {
            exec,
            env,
            desk: desk_log,
            ui,
            planner_started: started,
            planner_cancels: cancels,
            planner_done_taken: done_taken,
            planner_speculated: speculated,
            picture,
            trace,
        }
    }

    /// Frontmost app announced (the loop's `FrontmostSource` does this in production).
    pub fn with_mail_in_front(mut self) -> Rig {
        self.send(Input::Frontmost(mail_app()));
        self
    }

    pub fn send(&mut self, i: Input) {
        let now = self.env.now();
        self.exec.handle(i, now);
    }

    pub fn text(&mut self, t: &str) {
        self.send(Input::Text(t.to_string()));
    }

    pub fn trace(&self) -> Vec<String> {
        lock(&self.trace).clone()
    }

    /// The trace entries starting with one of the prefixes, in order.
    pub fn trace_of(&self, prefixes: &[&str]) -> Vec<String> {
        self.trace()
            .into_iter()
            .filter(|l| prefixes.iter().any(|p| l.starts_with(p)))
            .collect()
    }
}

// ---------------------------------------------------------------------------------------
// A platform for the handle tests (these run the loop on a real thread, with deadlines)
// ---------------------------------------------------------------------------------------

/// Flips its flag when dropped: "the tap / observer / line to the voice was released".
pub struct DropFlag(pub Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

pub struct FakePlatform {
    pub starts: AtomicUsize,
    /// `Some(e)`: the next `start` fails with `e` (kept, so every later one fails too, until cleared).
    pub fail: Mutex<Option<StartError>>,
    pub env: Env,
    pub desk_log: Arc<DeskLog>,
    pub ui_trace: Option<Trace>,
    pub planner_started: Arc<Mutex<Vec<PlannerRequest>>>,
    pub planner_cancels: Arc<AtomicUsize>,
    pub guard_dropped: Arc<AtomicBool>,
    pub desk_probe: Mutex<Option<Arc<()>>>,
    pub extra_sources: Mutex<Vec<Box<dyn InputSource>>>,
    /// The epoch cell and kill flag of the run in progress.
    pub last_env: Mutex<Option<(Arc<EpochCell>, Arc<AtomicBool>)>>,
    pub desk_tweak: Mutex<Option<DeskTweak>>,
    /// The sound player the next start hands to the executor (`Parts::earcon`); taken by it.
    pub earcon: Mutex<Option<super::executor::EarconPlayer>>,
    /// The shared "name required" flag the last start's `StartEnv` carried (what a real
    /// platform hands to `forward_voice_with`).
    pub name_required_flag: Mutex<Option<Arc<AtomicBool>>>,
}

/// Runs once on the next desk the platform builds.
pub type DeskTweak = Box<dyn FnOnce(&mut FakeDeskPort) + Send>;

impl FakePlatform {
    pub fn new(env: Env) -> Arc<FakePlatform> {
        Arc::new(FakePlatform {
            starts: AtomicUsize::new(0),
            fail: Mutex::new(None),
            env,
            desk_log: Arc::new(DeskLog::default()),
            ui_trace: None,
            planner_started: Arc::new(Mutex::new(Vec::new())),
            planner_cancels: Arc::new(AtomicUsize::new(0)),
            guard_dropped: Arc::new(AtomicBool::new(false)),
            desk_probe: Mutex::new(None),
            extra_sources: Mutex::new(Vec::new()),
            last_env: Mutex::new(None),
            desk_tweak: Mutex::new(None),
            earcon: Mutex::new(None),
            name_required_flag: Mutex::new(None),
        })
    }

    pub fn start_count(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }
}

/// `Platform` over a shared `FakePlatform`, so the test keeps a reference.
pub struct PlatformRef(pub Arc<FakePlatform>);

impl Platform for PlatformRef {
    fn start(&self, env: &StartEnv) -> Result<Parts, StartError> {
        let p = &self.0;
        p.starts.fetch_add(1, Ordering::SeqCst);
        if let Some(e) = lock(&p.fail).clone() {
            return Err(e);
        }
        *lock(&p.last_env) = Some((env.epoch.clone(), env.kill.clone()));
        *lock(&p.name_required_flag) = Some(env.name_required.clone());
        let mut desk = FakeDeskPort::new(&p.env.clock);
        desk.log = p.desk_log.clone();
        desk.trace = p.ui_trace.clone();
        if let Some(t) = lock(&p.desk_tweak).take() {
            t(&mut desk);
        }
        *lock(&p.desk_probe) = Some(desk.probe());
        let mut planner = SharedPlanner::new();
        planner.started = p.planner_started.clone();
        planner.cancels = p.planner_cancels.clone();
        p.guard_dropped.store(false, Ordering::SeqCst);
        Ok(Parts {
            desk: Box::new(desk),
            planner: Box::new(planner),
            sources: std::mem::take(&mut *lock(&p.extra_sources)),
            takeover: p.env.cell.clone(),
            frontmost_probe: None,
            app_probe: None,
            glide: None,
            earcon: lock(&p.earcon).take(),
            guards: vec![Box::new(DropFlag(p.guard_dropped.clone())) as Box<dyn Any + Send>],
        })
    }
}
