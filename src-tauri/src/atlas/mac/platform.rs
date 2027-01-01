//! The real macOS `Platform`: turns the adapters of this folder into the `Parts` the handle
//! runs. Nothing here is unit-tested (it needs the real desktop); the end-to-end run is the test.
//!
//! `start` order, so that the kill switch is armed before anything can act:
//! 1. Accessibility (`AXIsProcessTrusted`), else `NeedsPermission` with the settings path;
//! 2. the input tap in takeover mode (Esc-Esc, user pause, Secure Event Input blindness);
//! 3. the AX observer and the frontmost tracker, both logging into one `EventLog`;
//! 4. the line to the voice (best effort: without it the rest of Atlas still runs).
//!
//! The pieces:
//! - `MacDesk` is the `DeskPort`. A snapshot takes `MacAct::snapshot`, gets a unique non-zero
//!   `SnapshotId` and keeps its `MacAct` (the live element table) in a `SnapshotTable`; a `Perform`
//!   acts through the `MacAct` of the snapshot it was resolved on, or is refused as `StaleRef`.
//!   Every `MacAct` gets the live gate (`act_gate`: kill flag, epoch, takeover cell, a LIVE
//!   `hands_off()`) and a reader of the observer log as its event source.
//! - The frontmost source also points the AX observer at the frontmost app.
//! - What the voice hears reaches the loop through `forward_voice_with` (with the handle's "name required" setting),
//!   which bumps the epoch before it forwards a command `final` said to Atlas.
//! - The planner is the `PlannerDriver`. A planner that is a program, such as `claude -p`, is killed with the run (guards
//!   are dropped, the port's `Drop` kills its process groups) and by a watchdog if Atlas itself is killed.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2_application_services::AXIsProcessTrusted;

use crate::atlas::action::{Action, AxErr, Delivery, RefuseReason, ResolvedAction, VerifyOutcome};
use crate::atlas::actuate::{
    actuate_with, choose_mechanism, close_menu, link_opened, log_verified, Actuation, Anchor,
    FrontPage, KeyQuiet, LinkIo, Mechanism,
};
use crate::atlas::earcon::{load_sounds, Earcon};
use crate::atlas::epoch::EpochCell;
use crate::atlas::executor::{
    act_gate, forward_voice_with, BehindOwnSource, DeskPort, EarconPlayer, FrontmostSource,
    InputSource, ObserverSource, SignalSource, SnapshotTable, StatusSource, SystemClock,
};
use crate::atlas::hold::Holds;
use crate::atlas::mac::act::{HeldEvents, MacAct};
use crate::atlas::mac::ax::front_page;
use crate::atlas::mac::capture::MacCapturer;
use crate::atlas::mac::input_tap::{hands_off, MacInputTap, TapErr};
use crate::atlas::mac::launch;
use crate::atlas::mac::menu::MacMenuBar;
use crate::atlas::mac::observer::{MacObserver, ObserverErr};
use crate::atlas::mac::selection::MacText;
use crate::atlas::mac::MacFrontmost;
use crate::atlas::model::{AppRef, DeskEvent, Epoch, NodeId, Rect, Snapshot, SnapshotId};
use crate::atlas::observe::{EventLog, EventReader};
use crate::atlas::plan::menu::{Command, Menus};
use crate::atlas::plan::port::{production_deps, PlannerDriver};
use crate::atlas::plan::selection;
use crate::atlas::runtime::{
    AppLookup, EarlyAppProbe, FrontmostProbe, SnapshotError, SpokenYesProbe, OPEN_EARLY,
};
use crate::atlas::settings::load_early_open;
use crate::atlas::takeover::TakeoverCell;
use crate::atlas::target::{link_app, link_argv, takes_links};
use crate::atlas::trigger::Seen;
use crate::atlas::walk::WalkBudget;
use crate::atlas::{Parts, Platform, StartEnv, StartError};
use crate::voice::Voice;

/// Recent snapshots whose element tables stay usable: the one being acted on, the one a parked
/// confirmation was asked on, and a few more for planner lines that name an earlier one.
const KEPT_SNAPSHOTS: usize = 8;
/// Desktop events kept for the runtime and the actuator's verification.
const EVENT_LOG_CAPACITY: usize = 1024;

const NEEDS_ACCESSIBILITY: &str =
    "Accessibility permission is missing: enable Atlas in System Settings > Privacy & \
                                   Security > Accessibility, then turn Atlas on again";

pub fn trusted() -> bool {
    // SAFETY: plain C call without arguments.
    unsafe { AXIsProcessTrusted() }
}

/// The system sound behind each earcon (all in `/System/Library/Sounds`, quiet and short).
fn earcon_sound(e: Earcon) -> &'static str {
    match e {
        Earcon::Heard => "/System/Library/Sounds/Tink.aiff",
        Earcon::Thinking => "/System/Library/Sounds/Pop.aiff",
        Earcon::Done => "/System/Library/Sounds/Glass.aiff",
        Earcon::Error => "/System/Library/Sounds/Basso.aiff",
        Earcon::Confirm => "/System/Library/Sounds/Purr.aiff",
    }
}

/// Plays each earcon with `afplay` on a thread that waits for it, so the event loop never blocks and
/// no zombie is left. The `sounds` setting is read on every play: a change applies at once.
fn earcon_player(data_dir: Option<PathBuf>) -> EarconPlayer {
    Box::new(move |e| {
        if let Some(dir) = &data_dir {
            if !load_sounds(dir) {
                return;
            }
        }
        let sound = earcon_sound(e);
        let spawned = std::thread::Builder::new()
            .name("atlas-earcon".into())
            .spawn(move || {
                let child = std::process::Command::new("/usr/bin/afplay")
                    .args(["-v", "0.25", sound])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
                match child {
                    Ok(mut c) => {
                        let _ = c.wait();
                    }
                    Err(e) => crate::atlas::logfile::line(&format!(
                        "[atlas] earcon player did not start: {e}"
                    )),
                }
            });
        if let Err(err) = spawned {
            crate::atlas::logfile::line(&format!("[atlas] earcon thread did not start: {err}"));
        }
    })
}

pub struct MacPlatform {
    /// Where spoken requests come from.
    pub voice: Option<Arc<Voice>>,
    /// The app data dir: the planner's daily cap setting and usage count (`usage.rs`).
    pub data_dir: Option<PathBuf>,
}

impl Platform for MacPlatform {
    fn start(&self, env: &StartEnv) -> Result<Parts, StartError> {
        if !trusted() {
            return Err(StartError::NeedsPermission(NEEDS_ACCESSIBILITY.to_string()));
        }
        // Everything below is dropped (and so stopped) on an early `?`.
        let (tap, cell, signals) =
            MacInputTap::start_takeover(env.own_pid).map_err(|e| match e {
                TapErr::NotTrusted => StartError::NeedsPermission(NEEDS_ACCESSIBILITY.to_string()),
                other => StartError::Failed(format!("the input tap could not start: {other:?}")),
            })?;
        let log = EventLog::new(EVENT_LOG_CAPACITY);
        let observer = Arc::new(MacObserver::start(env.own_pid, log.clone()).map_err(
            |e| match e {
                ObserverErr::NotTrusted => {
                    StartError::NeedsPermission(NEEDS_ACCESSIBILITY.to_string())
                }
                ObserverErr::Thread(m) => {
                    StartError::Failed(format!("the AX observer could not start: {m}"))
                }
            },
        )?);
        // `None`: notifications only (the app spins the main run loop), no poller thread.
        let frontmost = Arc::new(
            MacFrontmost::start_publishing(env.own_pid, log.clone(), None, Some(cell.clone()))
                .map_err(|m| {
                    StartError::Failed(format!("frontmost tracking could not start: {m}"))
                })?,
        );
        let voice = self.voice.as_ref().and_then(|v| start_voice(v, env));
        // A command that starts with no app known asks the window server for it (the tracker only
        // learns activations, and the user may speak right after Atlas started).
        let probe: FrontmostProbe = {
            let (frontmost, own_pid) = (frontmost.clone(), env.own_pid);
            Box::new(move || {
                let app = launch::target_app(own_pid)?;
                frontmost.learn(app.clone());
                Some(app)
            })
        };

        let mut sources: Vec<Box<dyn InputSource>> = Vec::new();
        // Frontmost first, so a command handled in the same pass already knows its app.
        sources.push(Box::new(FrontmostSource::new(frontmost_reader(
            frontmost.clone(),
            observer.clone(),
        ))));
        // The app behind Atlas, for a command given while a window of Atlas is in front.
        sources.push(Box::new(BehindOwnSource::new({
            let frontmost = frontmost.clone();
            Box::new(move || frontmost.behind())
        })));
        sources.push(Box::new(ObserverSource::new(log.reader())));
        sources.push(Box::new(SignalSource::new(signals)));
        let mut guards: Vec<Box<dyn std::any::Any + Send>> = vec![Box::new(tap)];
        if let Some(guard) = voice {
            let heard = guard.voice.clone();
            sources.push(Box::new(StatusSource::new(Box::new(move || heard.state()))));
            // The line to the voice goes first on shutdown: nothing new may arrive while the rest stops.
            guards.insert(0, Box::new(guard));
        }
        guards.push(Box::new(frontmost));
        guards.push(Box::new(observer));

        let desk = MacDesk {
            acts: SnapshotTable::new(KEPT_SNAPSHOTS),
            next_id: 1,
            log,
            epoch: env.epoch.clone(),
            kill: env.kill.clone(),
            cell: cell.clone(),
            expected: Arc::new(AtomicU64::new(0)),
            key_quiet: KeyQuiet::default(),
            shown: None,
            holds: Arc::new(Holds::new(Box::new(HeldEvents::default()))),
        };
        Ok(Parts {
            desk: Box::new(desk),
            planner: Box::new(PlannerDriver::reading(
                {
                    let mut deps = production_deps(
                        env.commands.clone(),
                        Arc::new(SystemClock),
                        self.data_dir.clone(),
                    );
                    // The planner sees the screen as the user sees it, its own cursor and drawings included.
                    deps.capturer = Some(Arc::new(
                        MacCapturer::new(env.own_pid).without(env.denied.clone()),
                    ));
                    deps
                },
                {
                    let mut menus = SendMenus(Menus::new(MacMenuBar::new()));
                    Some(Box::new(move |pid, fresh| menus.commands(pid, fresh)))
                },
                {
                    let own_pid = env.own_pid;
                    Some(Box::new(move |spot| {
                        let until = Instant::now() + selection::MOST;
                        let may = selection::may_read(spot.pid, own_pid, hands_off());
                        may.then(|| selection::read(&MacText, spot, until))?
                    }))
                },
                crate::atlas::trace::app(),
            )),
            sources,
            takeover: cell,
            frontmost_probe: Some(probe),
            // The same fuzzy match `open` launches with: a name it would not find is free speech.
            app_probe: Some(Box::new(super::launch::knows_app)),
            // The person sees the AI cursor arrive before each click.
            glide: Some(Box::new(std::thread::sleep)),
            earcon: Some(earcon_player(self.data_dir.clone())),
            guards,
        })
    }

    /// The setting is read each time: a change applies at once.
    fn early_open_probe(&self) -> Option<EarlyAppProbe> {
        let dir = self.data_dir.clone();
        Some(Box::new(move |name, article| {
            let on = dir.as_deref().is_none_or(load_early_open);
            on.then(|| launch::early_app(name, article)).flatten()
        }))
    }

    fn app_lookup(&self) -> Option<AppLookup> {
        Some(Box::new(launch::find_app))
    }

    fn spoken_yes_probe(&self) -> Option<SpokenYesProbe> {
        let voice = self.voice.clone()?;
        Some(Box::new(move || voice.listens_only_while_held()))
    }
}

/// The frontmost app, and the AX observer follows it (one registration set, on the app being driven).
fn frontmost_reader(
    frontmost: Arc<MacFrontmost>,
    observer: Arc<MacObserver>,
) -> Box<dyn Fn() -> Option<AppRef> + Send> {
    let target = AtomicI32::new(0);
    Box::new(move || {
        let app = frontmost.frontmost();
        if let Some(a) = &app {
            if target.swap(a.pid, Ordering::SeqCst) != a.pid {
                observer.set_target(Some(a.pid));
            }
        }
        app
    })
}

/// A `MacAct` that may be moved to the executor thread.
struct SendAct(MacAct);

// SAFETY: a `MacAct` holds CoreFoundation objects (AX element references, constant strings and arrays)
// that are not marked `Send` by the bindings. CF reference counting is atomic and the AX API may be
// called from any thread, one call at a time. The desk is built on the starting thread, moved once
// onto the executor thread and from then on used only there (`Executor` calls its `DeskPort` serially
// from one thread), so no two threads ever touch one `MacAct` concurrently.
unsafe impl Send for SendAct {}

/// A menu bar's reader that may be moved to the planner's thread.
struct SendMenus(Menus<MacMenuBar>);

// SAFETY: as for `SendAct`: it is made on the starting thread, moved once to the planner's thread and used only there.
unsafe impl Send for SendMenus {}

impl SendMenus {
    fn commands(&mut self, pid: i32, fresh: bool) -> Option<Vec<Command>> {
        self.0.commands(pid, fresh)
    }
}

struct MacDesk {
    acts: SnapshotTable<SendAct>,
    /// Never 0: `SnapshotId(0)` means "no snapshot".
    next_id: u32,
    log: EventLog,
    epoch: Arc<EpochCell>,
    kill: Arc<AtomicBool>,
    cell: Arc<TakeoverCell>,
    /// The epoch of the `Perform` in progress, read by every `MacAct` gate.
    expected: Arc<AtomicU64>,
    /// Which apps showed no evidence for their last key. One per desk: the per-snapshot `MacAct`
    /// handles die with their snapshot, this memory must outlive them.
    key_quiet: KeyQuiet,
    /// What a field showed after the last act.
    shown: Option<String>,
    /// The keys and the mouse button that are down. Dropped with the desk, they come up.
    holds: Arc<Holds>,
}

impl MacDesk {
    fn next_snapshot_id(&mut self) -> SnapshotId {
        let id = self.next_id;
        self.next_id = id.checked_add(1).unwrap_or(1);
        SnapshotId(id)
    }
}

/// How long a launch waits for the new app to come to the front before it reports "sent" with no
/// evidence.
const LAUNCH_VERIFY: Duration = Duration::from_millis(2_000);

/// The browser in front while a link opens in it.
struct FrontBrowser<'a> {
    pid: i32,
    events: &'a EventReader,
    gate: &'a dyn Fn() -> Result<(), RefuseReason>,
    began: Instant,
}

impl LinkIo for FrontBrowser<'_> {
    fn drain_events(&self) -> Vec<DeskEvent> {
        self.events.drain()
    }
    fn front_page(&self) -> Option<FrontPage> {
        front_page(self.pid)
    }
    fn may_continue(&self) -> bool {
        (self.gate)().is_ok()
    }
    fn sleep_ms(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn now_ms(&self) -> u64 {
        self.began.elapsed().as_millis() as u64
    }
}

impl MacDesk {
    /// "open <app>" with no snapshot behind it. Same checks as any act (the live gate, the argv
    /// rules of `choose_mechanism`), the same launch as the actuator's (`launch::open_app`). The
    /// verification is the app coming to the front: an `AppActivated` in the log within `wait`.
    /// A link whose browser is in front already activates nothing: there the page has to change (`link_opened`).
    ///
    /// Also the path of `OpenUrl`, whatever snapshot the planner issued it on: a link needs no
    /// target app, and the snapshot's app may have been closed or its handle evicted since (that
    /// went to `StaleRef` before).
    fn open_detached(
        &mut self,
        action: &ResolvedAction,
        epoch: Epoch,
        wait: Duration,
    ) -> Actuation {
        let open = &action.action;
        let gate = || act_gate(&self.epoch, epoch, &self.kill, &self.cell, hands_off());
        let unsent = |delivery| Actuation {
            delivery,
            verify: VerifyOutcome::NoEvidence,
        };
        if let Err(r) = gate() {
            return unsent(Delivery::Refused(r));
        }
        let mut argv = match choose_mechanism(open, None) {
            Ok(Mechanism::OpenApp(argv) | Mechanism::OpenUrl(argv)) => argv,
            Ok(_) => return unsent(Delivery::NotPerformed(AxErr::IllegalArgument)),
            Err(d) => return unsent(d),
        };
        let link = match open {
            Action::OpenUrl(url) => {
                let front = launch::app_in_front();
                let own_pid = std::process::id() as i32;
                argv = link_argv(url, link_app(front.as_ref(), own_pid, &action.bundle_id));
                // A browser behind Atlas comes to the front: that is waited for, as for any launch.
                let browser = front.filter(|f| takes_links(&f.bundle_id));
                // The default browser may be one that `is_browser` does not know.
                let pid = browser.map(|b| b.pid);
                pid.or_else(|| launch::opener_in_front(url))
                    .map(|pid| (pid, url))
            }
            _ => None,
        };
        // Without its page there is nothing to compare: the activation is waited for, as for any launch.
        let before = link.and_then(|(pid, url)| Some((pid, url, front_page(pid)?)));
        // Those reads took time: the kill switch right before the act.
        if let Err(r) = gate() {
            return unsent(Delivery::Refused(r));
        }
        let events = self.log.reader();
        if launch::open_app(&argv).is_err() {
            return unsent(Delivery::NotPerformed(AxErr::InvalidUIElement));
        }
        if let Some((pid, url, page)) = before {
            let io = FrontBrowser {
                pid,
                events: &events,
                gate: &gate,
                began: Instant::now(),
            };
            return Actuation {
                delivery: Delivery::Sent,
                verify: link_opened(&io, pid, url, &page),
            };
        }
        let until = Instant::now() + wait;
        loop {
            if events
                .drain()
                .iter()
                .any(|e| matches!(e, DeskEvent::AppActivated { .. }))
            {
                log_verified(action, false, "AppActivated");
                return Actuation {
                    delivery: Delivery::Sent,
                    verify: VerifyOutcome::Verified,
                };
            }
            if Instant::now() >= until || gate().is_err() {
                return Actuation {
                    delivery: Delivery::Sent,
                    verify: VerifyOutcome::NoEvidence,
                };
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl MacDesk {
    /// A screenshot needs no target app: the live gate, then `screencapture` to the Desktop and the
    /// clipboard. Verified when the file exists.
    fn screenshot_detached(&mut self, rect: Option<Rect>, epoch: Epoch) -> Actuation {
        if let Err(r) = act_gate(&self.epoch, epoch, &self.kill, &self.cell, hands_off()) {
            return Actuation {
                delivery: Delivery::Refused(r),
                verify: VerifyOutcome::NoEvidence,
            };
        }
        if let Err(d) = choose_mechanism(&Action::Screenshot { rect }, None) {
            return Actuation {
                delivery: d,
                verify: VerifyOutcome::NoEvidence,
            };
        }
        match super::overlay::without_scenes(|| launch::screenshot(rect)) {
            Ok(_) => {
                crate::atlas::logfile::line("[atlas] screenshot saved");
                Actuation {
                    delivery: Delivery::Sent,
                    verify: VerifyOutcome::Verified,
                }
            }
            Err(_) => Actuation {
                delivery: Delivery::NotPerformed(AxErr::InvalidUIElement),
                verify: VerifyOutcome::NoEvidence,
            },
        }
    }
}

impl DeskPort for MacDesk {
    fn snapshot(&mut self, app: &AppRef) -> Result<Snapshot, SnapshotError> {
        // A shutdown while this call was queued (or while enablement hangs) must not walk an app.
        if self.kill.load(Ordering::SeqCst) {
            return Err(SnapshotError::Failed("stopped by the kill switch".into()));
        }
        if !trusted() {
            return Err(SnapshotError::NoPermission);
        }
        let (mut snapshot, act) = MacAct::snapshot(app.pid, &WalkBudget::default());
        let id = self.next_snapshot_id();
        snapshot.id = id;
        let (epoch, kill, cell, expected) = (
            self.epoch.clone(),
            self.kill.clone(),
            self.cell.clone(),
            self.expected.clone(),
        );
        // Events seen from now on, which is what the actuator checks an act against.
        let reader = self.log.reader();
        let act = act
            .with_gate(move || {
                act_gate(
                    &epoch,
                    Epoch(expected.load(Ordering::SeqCst)),
                    &kill,
                    &cell,
                    hands_off(),
                )
            })
            .with_event_source(move || reader.drain())
            .with_holds(self.holds.clone());
        self.acts.insert(id, SendAct(act));
        Ok(snapshot)
    }

    fn perform(
        &mut self,
        snap: SnapshotId,
        _action_id: u64,
        action: &ResolvedAction,
        anchor: Option<&Anchor>,
        epoch: Epoch,
    ) -> Actuation {
        // What another task held is not this one's, and its gate would be asked about this one's epoch from here on.
        if self.expected.swap(epoch.0, Ordering::SeqCst) != epoch.0 {
            self.holds.release_all();
        }
        // `SnapshotId(0)` is the runtime's "no snapshot": a launch by name with no target app.
        match &action.action {
            Action::OpenApp(_) if snap == OPEN_EARLY => {
                return self.open_detached(action, epoch, Duration::ZERO)
            }
            Action::OpenApp(_) if snap == SnapshotId(0) => {
                return self.open_detached(action, epoch, LAUNCH_VERIFY)
            }
            Action::OpenUrl(_) => return self.open_detached(action, epoch, LAUNCH_VERIFY),
            Action::Screenshot { rect } => return self.screenshot_detached(*rect, epoch),
            _ => {}
        }
        let Some(act) = self.acts.get(snap) else {
            crate::atlas::logfile::line("[atlas-act] stale_ref: the snapshot is gone");
            return Actuation {
                delivery: Delivery::Refused(RefuseReason::StaleRef),
                verify: VerifyOutcome::NoEvidence,
            };
        };
        let done = actuate_with(&act.0, action, anchor, &self.key_quiet);
        self.shown = act.0.take_shown();
        done
    }

    fn look(&mut self, snap: SnapshotId, node: NodeId) -> Option<Seen> {
        self.acts.get(snap)?.0.look(node)
    }

    fn take_shown(&mut self) -> Option<String> {
        self.shown.take()
    }

    fn close_menu(&mut self, snap: SnapshotId, node: Option<NodeId>, epoch: Epoch) {
        if let Some(act) = self.acts.get(snap) {
            self.expected.store(epoch.0, Ordering::SeqCst);
            close_menu(&act.0, node);
        }
    }

    fn release_held(&mut self) {
        self.holds.release_all();
    }
}

/// The line from the listener to the loop. Dropping it cuts the line, which ends the forwarder's thread. Nobody waits for
/// that: its loop is gone already.
struct VoiceGuard {
    voice: Arc<Voice>,
}

impl Drop for VoiceGuard {
    fn drop(&mut self) {
        // Closes the microphone too.
        self.voice.disconnect();
    }
}

/// What is heard goes to the loop from now on; `None` when the thread for it cannot be started.
fn start_voice(voice: &Arc<Voice>, env: &StartEnv) -> Option<VoiceGuard> {
    let forwarder = forward_voice_with(
        voice.connect(),
        env.epoch.clone(),
        env.commands.clone(),
        env.name_required.clone(),
    );
    match forwarder {
        Ok(_) => Some(VoiceGuard {
            voice: voice.clone(),
        }),
        Err(e) => {
            voice.disconnect();
            crate::atlas::logfile::line(&format!(
                "[atlas-voice] cannot start the forwarder thread: {e}"
            ));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, RecvTimeoutError};
    use std::time::Duration;

    /// The ear still has the way to the engine then, as the real one does.
    #[test]
    fn the_engine_stops_while_the_microphone_is_open_and_after_it_was() {
        for closed in [false, true] {
            let voice = crate::voice::tests::listening("toggle");
            let (commands, rx) = channel();
            let env = StartEnv {
                own_pid: 1,
                denied: Arc::new(Default::default),
                epoch: Arc::default(),
                kill: Arc::default(),
                commands,
                name_required: Arc::default(),
            };
            let guard = start_voice(&voice, &env).unwrap();
            drop(env);
            voice.shortcut_pressed(true);
            if closed {
                voice.shortcut_pressed(true);
            }
            let (done, stopped) = channel();
            std::thread::spawn(move || {
                drop(guard);
                let _ = done.send(());
            });
            let most = Duration::from_secs(3);
            assert!(stopped.recv_timeout(most).is_ok(), "it waits for ever");
            // The forwarder's thread has ended too.
            assert!(matches!(
                rx.recv_timeout(most),
                Err(RecvTimeoutError::Disconnected)
            ));
        }
    }
}
