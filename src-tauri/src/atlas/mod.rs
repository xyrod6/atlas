//! Atlas: voice-driven desktop control.
//! - `model` and `serialize`: what is on the screen, and what of it a planner may see (the privacy boundary
//!   between the accessibility tree and the planner).
//! - `refs`, `epoch`, `takeover`, `action`, `typing`, `safety`: the safety core, free of any OS call.
//! - `runtime`, `executor` and the handle in this file: the running service; `commands`: what the windows call.

pub mod action;
pub mod actuate;
pub mod capture;
pub mod clause;
pub mod commands;
mod condition;
pub mod confirm;
pub mod earcon;
pub mod epoch;
pub mod executor;
mod hidden;
pub mod hold;
pub mod logfile;
pub mod memory;
pub mod model;
pub mod observe;
pub mod overlay;
pub mod plan;
pub mod refs;
pub mod resolver;
mod risky_words;
pub mod runtime;
pub mod safety;
mod said;
pub mod serialize;
pub mod settings;
pub mod speech;
pub mod takeover;
pub mod tap;
pub mod target;
pub mod trace;
pub mod trigger;
pub mod typing;
pub mod usage;
pub mod walk;
mod web_apps;

#[cfg(test)]
mod capture_tests;
#[cfg(test)]
mod earcon_tests;
#[cfg(test)]
mod logfile_tests;
#[cfg(test)]
mod risky_words_tests;
#[cfg(test)]
mod said_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod trace_tests;

#[cfg(target_os = "macos")]
pub mod mac;

// ---------------------------------------------------------------------------------------
// The handle and the platform seam. `commands_tests.rs` is the spec.
//
// Contract:
// - `AtlasHandle` is the managed state. `new` starts nothing. `start()` is idempotent: while
//   running it returns the running status without calling the platform again. It builds the epoch
//   cell, the kill flag and the command channel (`StartEnv`), asks the platform for its `Parts`,
//   loads the policy from the store, builds `Runtime` + `Executor` + `EventLoop` and spawns the loop
//   thread. A platform error is mapped to the status and nothing keeps running: `Unsupported(r)`
//   -> `Availability::Unsupported`, `NeedsPermission(r)` -> `NeedsPermission`, `Failed(r)` ->
//   `Failed`, with `reason: Some(r)`. A later `start()` asks the platform again (the user may have
//   granted the permission in between).
// - `shutdown()` is idempotent and a no-op when nothing runs. It first sets the run's kill flag (so a
//   `Perform` that is in flight stops at its next gate), then sends
//   `Command::Shutdown`, waits for the loop thread (promptly: it never waits out `idle_wait`) for at
//   most `SHUTDOWN_WAIT` (~1 s: a desk call that never returns must not hang the app; on timeout
//   the thread is detached, it refuses everything under the kill flag and ends by itself), then drops
//   the `Parts::guards` (tap, observer, the line to the voice) and resets the status board. Afterwards `is_running()` is false,
//   `status().availability` is `Stopped`, `send` is false, and `start()` may start afresh (new
//   epoch cell, kill flag clear).
// - `status()`: `Running` while the loop thread runs (state, voice and reason from the board),
//   else the last start failure, else `Stopped`.
// - `send(input)` queues `Command::Input(input)`; false when nothing runs.
// - `policy()` is `store.load()`. `set_policy(p)` saves to the store (an `Err` is returned and
//   nothing else happens) and, while running, queues `Command::SetPolicy(p)`.
// ---------------------------------------------------------------------------------------

use std::any::Any;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::Serialize;

use self::epoch::EpochCell;
use self::executor::{
    Clock, Command, DeskPort, EventLoop, Executor, InputSource, LoopConfig, PolicyStore, Ports,
    SharedStore, StatusBoard, UiEmitter,
};
use self::runtime::{
    AppProbe, FrontmostProbe, Input, PlannerPort, Runtime, RuntimeConfig, UiState, VoiceState,
};
use self::safety::AppPolicy;
use self::settings::AtlasSettings;
use self::takeover::TakeoverCell;
use crate::voice::Voice;

/// Whether Atlas can run, as the windows show it. Wire form: snake_case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    /// This OS cannot run it.
    Unsupported,
    NeedsPermission,
    Stopped,
    Running,
    Failed,
}

/// Wire form: `{"availability","state","voice","reason","target_app"}`, enums as snake_case strings.
/// `target_app` is the display name of the app Atlas will act on (null when none is known).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AtlasStatus {
    pub availability: Availability,
    pub state: UiState,
    pub voice: VoiceState,
    pub reason: Option<String>,
    pub target_app: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    Unsupported(String),
    NeedsPermission(String),
    Failed(String),
}

/// What a platform needs to build its parts.
pub struct StartEnv {
    pub own_pid: i32,
    /// The apps that are in no picture of the screen, as they are when it is asked.
    pub denied: Denied,
    pub epoch: Arc<EpochCell>,
    pub kill: Arc<AtomicBool>,
    /// The loop's command channel (the voice forwarder feeds it).
    pub commands: Sender<Command>,
    /// "voice commands need the spoken name", for the voice forwarder
    /// (`executor::forward_voice_with`). One cell for the handle's whole life, written by
    /// `AtlasHandle::apply_settings` on the caller's thread, so it holds the setting at once.
    pub name_required: Arc<AtomicBool>,
}

/// The bundle ids of the apps that the user has denied, read anew each time.
pub type Denied = Arc<dyn Fn() -> BTreeSet<String> + Send + Sync>;

/// The deny list of `store`. While it cannot be read, the one before it counts.
fn deny_list(store: SharedStore) -> Denied {
    let known = Mutex::new(BTreeSet::new());
    Arc::new(move || {
        let now = store.lock().unwrap_or_else(|e| e.into_inner()).load();
        let mut known = known.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(policy) = now {
            *known = policy.deny;
        }
        known.clone()
    })
}

/// Everything the platform built; `guards` are dropped after the loop thread has ended.
pub struct Parts {
    pub desk: Box<dyn DeskPort>,
    pub planner: Box<dyn PlannerPort>,
    pub sources: Vec<Box<dyn InputSource>>,
    /// The cell the input tap publishes; the `Runtime` reads it.
    pub takeover: Arc<TakeoverCell>,
    /// A synchronous read of the app to drive, for a command that starts with none known
    /// (`Runtime::set_frontmost_probe`).
    pub frontmost_probe: Option<FrontmostProbe>,
    /// Whether a spoken name is an installed app (`Runtime::set_app_probe`).
    pub app_probe: Option<AppProbe>,
    /// Waits out the AI cursor's flight before a click (`Executor::set_glide`); `None`: no wait.
    pub glide: Option<executor::Glide>,
    /// Plays an earcon (`Executor::set_earcon`); `None`: silent.
    pub earcon: Option<executor::EarconPlayer>,
    pub guards: Vec<Box<dyn Any + Send>>,
}

pub trait Platform: Send + Sync {
    fn start(&self, env: &StartEnv) -> Result<Parts, StartError>;

    /// Which app of a spoken name may be opened while the user is still speaking
    /// (`Runtime::set_early_open_probe`). Default: none is.
    fn early_open_probe(&self) -> Option<runtime::EarlyAppProbe> {
        None
    }

    /// Where the app behind a name is, and which one (`Runtime::set_app_lookup`). Default: nothing is known.
    fn app_lookup(&self) -> Option<runtime::AppLookup> {
        None
    }

    /// Whether a spoken yes counts now (`Runtime::set_spoken_yes_probe`). Default: it always does.
    fn spoken_yes_probe(&self) -> Option<runtime::SpokenYesProbe> {
        None
    }
}

/// Every non-macOS build: `start` is `Err(Unsupported(..))` with a reason that names macOS.
pub struct UnsupportedPlatform;

impl Platform for UnsupportedPlatform {
    fn start(&self, env: &StartEnv) -> Result<Parts, StartError> {
        let _ = env;
        Err(StartError::Unsupported("Atlas needs macOS".to_string()))
    }
}

/// macOS: the real platform (tap, observer, frontmost, `MacAct`); elsewhere `UnsupportedPlatform`. Building it has no
/// side effect: only `start` does. In `data_dir` the planner keeps its daily cap setting and usage count (`usage.rs`).
pub fn default_platform_in(data_dir: std::path::PathBuf, voice: Arc<Voice>) -> Box<dyn Platform> {
    platform_for(Some(data_dir), Some(voice))
}

fn platform_for(
    data_dir: Option<std::path::PathBuf>,
    voice: Option<Arc<Voice>>,
) -> Box<dyn Platform> {
    #[cfg(target_os = "macos")]
    {
        Box::new(mac::platform::MacPlatform { data_dir, voice })
    }
    #[cfg(not(target_os = "macos"))]
    {
        Box::new(UnsupportedPlatform)
    }
}

/// MacOS builds the real overlay windows (the HUD pill and the target outline); elsewhere nothing is ever
/// shown. Building it has no side effect: only `activate` does.
pub fn default_overlay(app: tauri::AppHandle) -> Arc<dyn overlay::OverlayHost> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(mac::overlay::MacOverlay::new(app))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Arc::new(overlay::NoOverlay)
    }
}

pub struct HandleConfig {
    pub platform: Box<dyn Platform>,
    pub store: Box<dyn PolicyStore>,
    pub ui: Arc<dyn UiEmitter>,
    pub clock: Arc<dyn Clock>,
    pub own_pid: i32,
    pub loop_cfg: LoopConfig,
}

/// How long `shutdown` waits for the loop thread before it gives up on it.
const SHUTDOWN_WAIT: Duration = Duration::from_millis(1_000);

/// One start of the service.
struct Run {
    commands: Sender<Command>,
    thread: JoinHandle<()>,
    /// Signalled when the loop thread has ended (`shutdown` waits on it with a deadline).
    done: Receiver<()>,
    kill: Arc<AtomicBool>,
    /// Dropped after the loop thread ended (tap, observer, the line to the voice).
    guards: Vec<Box<dyn Any + Send>>,
}

/// The way to the engine that runs, for everybody who only talks to it.
struct Line {
    commands: Sender<Command>,
    epoch: Arc<EpochCell>,
    board: Arc<StatusBoard>,
    /// Gone as soon as the loop thread has ended.
    alive: Weak<()>,
}

impl Line {
    fn is_alive(&self) -> bool {
        self.alive.strong_count() > 0
    }
}

#[derive(Default)]
struct Live {
    line: Option<Line>,
    /// The last start that did not come up (cleared by a successful start).
    failure: Option<(Availability, String)>,
}

pub struct AtlasHandle {
    platform: Box<dyn Platform>,
    store: SharedStore,
    ui: Arc<dyn UiEmitter>,
    clock: Arc<dyn Clock>,
    own_pid: i32,
    loop_cfg: LoopConfig,
    /// Held through a whole start or stop, which wait for other threads: never to be taken on the main thread, but when
    /// the app ends.
    run: Mutex<Option<Run>>,
    /// Held for a moment only, so that the windows, the menu bar and the shortcut never wait.
    live: Mutex<Live>,
    /// The Atlas settings every launch starts with (`apply_settings`).
    settings: Mutex<AtlasSettings>,
    /// `settings.name_required` as the voice thread reads it.
    name_required: Arc<AtomicBool>,
    /// The directory of the settings file, once clauses may run while the user speaks.
    speaking: Option<std::path::PathBuf>,
}

impl AtlasHandle {
    pub fn new(cfg: HandleConfig) -> AtlasHandle {
        AtlasHandle {
            platform: cfg.platform,
            store: Arc::new(Mutex::new(cfg.store)),
            ui: cfg.ui,
            clock: cfg.clock,
            own_pid: cfg.own_pid,
            loop_cfg: cfg.loop_cfg,
            run: Mutex::new(None),
            live: Mutex::new(Live::default()),
            settings: Mutex::new(AtlasSettings::default()),
            name_required: Arc::new(AtomicBool::new(false)),
            speaking: None,
        }
    }

    /// Requests are acted on while they are still being spoken (`runtime/clauses.rs`), unless the settings file in
    /// `dir` says `"early_open": false`, which is read each time.
    pub fn acting_while_spoken_to(mut self, dir: std::path::PathBuf) -> AtlasHandle {
        self.speaking = Some(dir);
        self
    }

    /// The Atlas settings in force (what the next start begins with).
    pub fn settings(&self) -> AtlasSettings {
        *self.settings.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take `s` into force: remembered for every later start, the voice thread's flag written now (on
    /// this thread, not through the loop: the loop may be inside a long perform), and queued to the
    /// running loop for the earcons and the runtime.
    pub fn apply_settings(&self, s: AtlasSettings) {
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = s;
        self.name_required.store(s.name_required, Ordering::SeqCst);
        // The loop may be ending; the settings are already remembered.
        self.tell(Command::Settings(s));
    }

    /// For a start and a stop, one after the other.
    fn switching(&self) -> MutexGuard<'_, Option<Run>> {
        self.run.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether there is a loop that takes it.
    fn tell(&self, command: Command) -> bool {
        let live = self.live();
        (live.line.as_ref()).is_some_and(|l| l.commands.send(command).is_ok())
    }

    fn store(&self) -> MutexGuard<'_, Box<dyn PolicyStore>> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn start(&self) -> AtlasStatus {
        let mut run = self.switching();
        if self.is_running() {
            return self.status();
        }
        // What is left of a loop that ended by itself.
        *run = None;
        let settings = self.settings();
        // Its lock ends here: the windows read and change it while the engine starts.
        let kept = self.store().load();
        let started = kept.map_err(StartError::Failed).and_then(|policy| {
            let (run, line) = self.launch(policy.clone(), settings)?;
            Ok((run, line, policy))
        });
        match started {
            Ok((new, line, policy)) => {
                *run = Some(new);
                *self.live() = Live {
                    line: Some(line),
                    failure: None,
                };
                // Until now a change found nobody to tell.
                if self.settings() != settings {
                    self.tell(Command::Settings(self.settings()));
                }
                let kept = self.store().load();
                if let Some(changed) = kept.ok().filter(|p| *p != policy) {
                    self.tell(Command::SetPolicy(changed));
                }
            }
            Err(e) => {
                let (availability, reason) = match e {
                    StartError::Unsupported(r) => (Availability::Unsupported, r),
                    StartError::NeedsPermission(r) => (Availability::NeedsPermission, r),
                    StartError::Failed(r) => (Availability::Failed, r),
                };
                // The windows show it, the log keeps it.
                crate::atlas::logfile::line(&format!("[atlas] start failed: {reason}"));
                *self.live() = Live {
                    line: None,
                    failure: Some((availability, reason)),
                };
            }
        }
        self.status()
    }

    /// Everything a start builds; on an error nothing keeps running (the parts drop here).
    fn launch(
        &self,
        policy: AppPolicy,
        settings: AtlasSettings,
    ) -> Result<(Run, Line), StartError> {
        let epoch = Arc::new(EpochCell::default());
        let kill = Arc::new(AtomicBool::new(false));
        let (commands, rx) = channel();
        let env = StartEnv {
            own_pid: self.own_pid,
            denied: deny_list(self.store.clone()),
            epoch: epoch.clone(),
            kill: kill.clone(),
            commands: commands.clone(),
            name_required: self.name_required.clone(),
        };
        let parts = self.platform.start(&env)?;
        let mut runtime = Runtime::new(
            RuntimeConfig {
                own_pid: self.own_pid,
                policy,
            },
            epoch.clone(),
            kill.clone(),
            parts.takeover.clone(),
        );
        runtime.trace_to(trace::app());
        if let Some(probe) = parts.frontmost_probe {
            runtime.set_frontmost_probe(probe);
        }
        if let Some(probe) = parts.app_probe {
            runtime.set_app_probe(probe);
        }
        if let Some(probe) = self.platform.early_open_probe() {
            runtime.set_early_open_probe(probe);
        }
        if let Some(lookup) = self.platform.app_lookup() {
            runtime.set_app_lookup(lookup);
        }
        if let Some(probe) = self.platform.spoken_yes_probe() {
            runtime.set_spoken_yes_probe(probe);
        }
        if let Some(dir) = self.speaking.clone() {
            runtime.set_clause_probe(Box::new(move || settings::load_early_open(&dir)));
        }
        let ports = Ports {
            desk: parts.desk,
            planner: parts.planner,
            ui: self.ui.clone(),
        };
        let mut exec = Executor::new(runtime, ports, epoch.clone(), kill.clone());
        if let Some(glide) = parts.glide {
            exec.set_glide(glide);
        }
        if let Some(player) = parts.earcon {
            exec.set_earcon(player);
        }
        // The settings in force when this run starts, before any input reaches the runtime.
        exec.apply_settings(settings, self.clock.now_ms());
        let board = exec.board();
        let event_loop = EventLoop::new(exec, parts.sources, rx, self.loop_cfg);
        let clock = self.clock.clone();
        // `EventLoop::spawn` is not used: `shutdown` needs a done signal to wait on with a deadline.
        // The signal is sent after `run` returned, i.e. after the executor (and its desk) was dropped;
        // a panicking loop drops the sender unsent, which `shutdown` reads as "ended" too.
        let (done_tx, done) = channel();
        let alive = Arc::new(());
        let line = Line {
            commands: commands.clone(),
            epoch,
            board,
            alive: Arc::downgrade(&alive),
        };
        let thread = std::thread::Builder::new()
            .name("atlas-executor".into())
            .spawn(move || {
                let _alive = alive;
                event_loop.run(&*clock);
                let _ = done_tx.send(());
            })
            .map_err(|e| StartError::Failed(format!("cannot start the Atlas thread: {e}")))?;
        let run = Run {
            commands,
            thread,
            done,
            kill,
            guards: parts.guards,
        };
        Ok((run, line))
    }

    pub fn shutdown(&self) {
        // The lock is held across the join (promptly, see below) so a concurrent `start` cannot bring
        // up a second run while this one still owns the tap.
        let mut run = self.switching();
        let run = run.take();
        // For everybody else it is off from now on, also when the last start failed.
        *self.live() = Live::default();
        let Some(run) = run else {
            return;
        };
        // A `Perform` in flight stops at its next gate; the loop then reads `Shutdown`.
        run.kill.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = run.commands.send(Command::Shutdown);
        match run.done.recv_timeout(SHUTDOWN_WAIT) {
            // Ended (or panicked and dropped the sender): the join returns at once.
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                if run.thread.join().is_err() {
                    crate::atlas::logfile::line("[atlas] the executor thread panicked");
                }
            }
            // Stuck inside a desk call (an app that never answers an Accessibility read or a
            // click). The kill flag is set, so it refuses everything once the call returns and then
            // ends by itself; nothing here waits for it. The tap, the observer and the line to the voice go anyway.
            Err(RecvTimeoutError::Timeout) => {
                crate::atlas::logfile::line(&format!(
                    "[atlas] the executor did not stop within {SHUTDOWN_WAIT:?}; detached"
                ));
                drop(run.thread);
            }
        }
        drop(run.guards);
        // The planner port is owned by the loop thread, so its Drop has already killed its `claude`
        // process groups by the join above (`plan::process::kill_all` is not called here: it is
        // process-wide and would take other runs' planners too).
    }

    pub fn status(&self) -> AtlasStatus {
        let live = self.live();
        if let Some(line) = live.line.as_ref().filter(|l| l.is_alive()) {
            return AtlasStatus {
                availability: Availability::Running,
                state: line.board.state(),
                voice: line.board.voice(),
                reason: line.board.reason(),
                target_app: line.board.target_app(),
            };
        }
        let (availability, reason) = match &live.failure {
            Some((a, r)) => (*a, Some(r.clone())),
            None => (Availability::Stopped, None),
        };
        AtlasStatus {
            availability,
            state: UiState::Idle,
            voice: VoiceState::Absent,
            reason,
            target_app: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.live().line.as_ref().is_some_and(Line::is_alive)
    }

    pub fn send(&self, input: Input) -> bool {
        self.tell(Command::Input(input))
    }

    /// Ends what Atlas is doing. An action that is under way ends at its next gate: the loop, which reads the stop, is
    /// busy with it until then.
    pub fn stop(&self) {
        if let Some(line) = &self.live().line {
            line.epoch.bump();
            let _ = line.commands.send(Command::Input(Input::Stop));
        }
    }

    /// Pending confirmation ids as the UI last saw them (empty when nothing runs).
    pub fn pending_confirms(&self) -> Vec<String> {
        let live = self.live();
        (live.line.as_ref()).map_or_else(Vec::new, |l| l.board.pending())
    }

    pub fn policy(&self) -> Result<AppPolicy, String> {
        self.store().load()
    }

    pub fn set_policy(&self, policy: AppPolicy) -> Result<(), String> {
        self.store().save(&policy)?;
        // The loop may be ending; the file is already right.
        self.tell(Command::SetPolicy(policy));
        Ok(())
    }
}

#[cfg(test)]
mod action_tests;
#[cfg(test)]
mod actuate_tests;
#[cfg(test)]
mod commands_tests;
#[cfg(test)]
mod confirm_tests;
#[cfg(test)]
mod epoch_tests;
#[cfg(test)]
mod exec_fakes;
#[cfg(test)]
mod executor_tests;
#[cfg(test)]
pub(crate) mod fakes;
#[cfg(test)]
mod hold_tests;
#[cfg(test)]
mod observe_tests;
#[cfg(test)]
mod overlay_tests;
#[cfg(test)]
mod refs_tests;
#[cfg(test)]
mod resolver_tests;
#[cfg(test)]
mod runtime_tests;
#[cfg(test)]
mod safety_tests;
#[cfg(test)]
mod serialize_tests;
#[cfg(test)]
mod takeover_tests;
#[cfg(test)]
mod tap_tests;
#[cfg(test)]
mod target_tests;
#[cfg(test)]
mod typing_tests;
#[cfg(test)]
mod usage_tests;
#[cfg(test)]
mod walk_tests;
