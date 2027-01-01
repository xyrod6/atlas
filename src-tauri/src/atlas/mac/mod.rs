//! macOS adapters for Atlas: the AX reader, the actuator, the observer, the input tap, frontmost
//! tracking and screen capture.

pub mod act;
pub mod ax;
pub mod capture;
pub mod input_tap;
pub mod launch;
pub mod menu;
pub mod names;
pub mod observer;
pub mod overlay;
pub mod platform;
pub mod selection;
pub mod session;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidTerminateApplicationNotification,
};
use objc2_foundation::{NSNotification, NSObjectProtocol};

use crate::atlas::model::AppRef;
use crate::atlas::observe::{EventLog, FrontmostTracker};
use crate::atlas::takeover::TakeoverCell;

/// `ProcessSerialNumber` (the crate binding keeps its fields private, so it cannot be built there).
#[repr(C)]
#[derive(Default)]
struct Psn {
    high: u32,
    low: u32,
}

extern "C" {
    // Process Manager, deprecated but still shipped: asks the window server directly, so it works
    // without a running main run loop. Both return 0 on success.
    fn GetFrontProcess(psn: *mut Psn) -> i16;
    fn GetProcessPID(psn: *const Psn, pid: *mut libc::pid_t) -> i32;
}

/// Pid of the frontmost process according to the window server.
fn front_pid() -> Option<i32> {
    let mut psn = Psn::default();
    let mut pid: libc::pid_t = 0;
    // SAFETY: both pointers are valid for the calls and the calls only write through them.
    let ok = unsafe { GetFrontProcess(&mut psn) == 0 && GetProcessPID(&psn, &mut pid) == 0 };
    (ok && pid > 0).then_some(pid)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn app_ref(app: &NSRunningApplication) -> AppRef {
    AppRef {
        pid: app.processIdentifier(),
        bundle_id: app
            .bundleIdentifier()
            .map(|s| s.to_string())
            .unwrap_or_default(),
        name: app
            .localizedName()
            .map(|s| s.to_string())
            .unwrap_or_default(),
    }
}

/// The `NSRunningApplication` an NSWorkspace notification is about.
fn notification_app(n: &NSNotification) -> Option<Retained<NSRunningApplication>> {
    let info = n.userInfo()?;
    // SAFETY: reading an AppKit string constant.
    let key: &AnyObject = unsafe { NSWorkspaceApplicationKey }.as_ref();
    info.objectForKey(key)?
        .downcast::<NSRunningApplication>()
        .ok()
}

struct Shared {
    tracker: Mutex<FrontmostTracker>,
    log: EventLog,
    /// Where the input tap's cell learns which app is in front, and Atlas's own pid to tell
    /// whether it is Atlas. `None` for the hardware tests, which have no confirmation to answer.
    front_cell: Option<(i32, Arc<TakeoverCell>)>,
}

impl Shared {
    fn tracker(&self) -> MutexGuard<'_, FrontmostTracker> {
        self.tracker.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tell the tap's cell which app is in front now (every activation, Atlas's own too: the
    /// tracker above leaves Atlas out, the keyboard confirm answer must not). The flag first, then the
    /// change counter, so whoever sees the new count sees the new flag.
    fn publish_front(&self, pid: i32) {
        if let Some((own_pid, cell)) = &self.front_cell {
            cell.set_own_app_frontmost(pid == *own_pid);
            cell.note_front_app_changed();
        }
    }

    /// The push stays under the tracker lock so two sources cannot log out of order.
    fn activated(&self, app: AppRef) {
        // The app of the task stays the one that is worked in.
        if capture::asks_for_atlas(&app.bundle_id) {
            return;
        }
        self.publish_front(app.pid);
        let mut t = self.tracker();
        if let Some(ev) = t.on_activated(app, now_ms()) {
            self.log.push(ev);
        }
    }

    fn terminated(&self, pid: i32) {
        self.tracker().on_terminated(pid);
    }
}

type ObserverToken = Retained<ProtocolObject<dyn NSObjectProtocol>>;

/// The notification-center tokens, used only to unregister.
struct Tokens(Vec<ObserverToken>);

// SAFETY: `NSNotificationCenter` is thread-safe and the tokens are only handed back to it.
unsafe impl Send for Tokens {}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tokens")
    }
}

/// NSWorkspace activation/termination notifications feeding a `FrontmostTracker`. Writes
/// `AppActivated` events into the log.
///
/// NSWorkspace delivers those notifications on the main run loop, which the app spins but a bare test
/// process does not. Production (`poll: None`) therefore uses notifications only, seeded from
/// `NSWorkspace.frontmostApplication`, and spawns no thread. A caller without a main run loop (the
/// hardware tests) passes `Some(period)` and gets a poller thread that also asks the window server
/// for the front process; the tracker drops the duplicate when both saw the change.
///
/// Measured with a Swift probe activating Finder/TextEdit with osascript: with the main run
/// loop spinning, every activation arrives as a notification on the main thread, and
/// `NSWorkspace.frontmostApplication` is current. With no main run loop there are no notifications
/// at all and `frontmostApplication` stays frozen at its first answer, while `GetFrontProcess` keeps
/// working. The Tauri app qualifies: `App::run` drives the tao event loop (an `NSApplication` run
/// loop) on the main thread, so `None` is right in production.
///
/// The seed is silent: the app in front when the tracker starts produces no `AppActivated`, and
/// activating that same app again is no change either (only leaving and returning is).
#[derive(Debug)]
pub struct MacFrontmost {
    shared: Arc<Shared>,
    tokens: Mutex<Tokens>,
    stop: Arc<AtomicBool>,
    poller: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shared")
    }
}

impl MacFrontmost {
    /// `poll`: `Some(every)` also runs the window-server poller at that period (hardware tests, which
    /// spin no main run loop); `None` is production: notifications only, no poller thread.
    pub fn start(
        own_pid: i32,
        log: EventLog,
        poll: Option<Duration>,
    ) -> Result<MacFrontmost, String> {
        Self::start_publishing(own_pid, log, poll, None)
    }

    /// `start`, also telling `cell` which app is in front: `own_app_frontmost` set once from the
    /// app in front now, here and not in the input tap's callback, then with every activation
    /// notification, which also bumps `front_app_epoch`.
    pub fn start_publishing(
        own_pid: i32,
        log: EventLog,
        poll: Option<Duration>,
        cell: Option<Arc<TakeoverCell>>,
    ) -> Result<MacFrontmost, String> {
        let shared = Arc::new(Shared {
            tracker: Mutex::new(FrontmostTracker::new(own_pid)),
            log,
            front_cell: cell.map(|c| (own_pid, c)),
        });

        // Seed with whoever is in front now, silently: it is not a change. Without a poller the
        // process is a real app, where NSWorkspace is current; with one it may not be.
        let seed = match poll {
            None => NSWorkspace::sharedWorkspace().frontmostApplication(),
            Some(_) => {
                front_pid().and_then(NSRunningApplication::runningApplicationWithProcessIdentifier)
            }
        };
        let seed = seed.map(|a| app_ref(&a));
        // Not a change (no epoch bump), but the flag starts right. An unreadable front app counts as
        // Atlas: the keyboard answer stays off until an activation says otherwise.
        if let Some((_, cell)) = &shared.front_cell {
            cell.set_own_app_frontmost(seed.as_ref().is_none_or(|a| a.pid == own_pid));
        }
        // With Atlas itself in front at the start, no activation will ever name the app behind it:
        // that app is the frontmost ordinary window that is not Atlas's. It is learnt first, so Atlas's
        // own activation below leaves it as `behind()` (what a command given with the focus in Atlas's
        // own UI is about). Atlas itself is the tracker's `target()` from then on, and the runtime
        // chooses between the two.
        if seed.as_ref().is_none_or(|a| a.pid == own_pid) {
            if let Some(behind) = launch::front_app(own_pid) {
                let _ = shared.tracker().on_activated(behind, now_ms());
            }
        }
        if let Some(app) = seed {
            let _ = shared.tracker().on_activated(app, now_ms());
        }

        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let on_activate = {
            let shared = shared.clone();
            RcBlock::new(move |n: NonNull<NSNotification>| {
                // A panic must not unwind into AppKit.
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    // SAFETY: the notification is live for the duration of the block.
                    if let Some(app) = notification_app(unsafe { n.as_ref() }) {
                        shared.activated(app_ref(&app));
                    }
                }));
            })
        };
        let on_terminate = {
            let shared = shared.clone();
            RcBlock::new(move |n: NonNull<NSNotification>| {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    // SAFETY: the notification is live for the duration of the block.
                    if let Some(app) = notification_app(unsafe { n.as_ref() }) {
                        shared.terminated(app.processIdentifier());
                    }
                }));
            })
        };
        // SAFETY: reading AppKit string constants. The blocks capture only `Arc<Shared>`, which is
        // Send + Sync, and the center keeps its own copy of each block.
        let tokens = unsafe {
            vec![
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceDidActivateApplicationNotification),
                    None,
                    None,
                    &on_activate,
                ),
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceDidTerminateApplicationNotification),
                    None,
                    None,
                    &on_terminate,
                ),
            ]
        };

        let stop = Arc::new(AtomicBool::new(false));
        let poller = match poll {
            None => None,
            Some(every) => {
                let (shared, stop) = (shared.clone(), stop.clone());
                let spawned = std::thread::Builder::new()
                    .name("atlas-frontmost".into())
                    .spawn(move || poll_front(&shared, &stop, every));
                match spawned {
                    Ok(p) => Some(p),
                    Err(e) => {
                        // Nothing owns the tokens yet: without this the blocks would stay registered
                        // (and keep `shared` alive) for the life of the process.
                        remove_tokens(tokens);
                        return Err(e.to_string());
                    }
                }
            }
        };
        Ok(MacFrontmost {
            shared,
            tokens: Mutex::new(Tokens(tokens)),
            stop,
            poller: Mutex::new(poller),
        })
    }

    /// The app in front, Atlas itself included while its main window is in front.
    pub fn frontmost(&self) -> Option<AppRef> {
        self.shared.tracker().target()
    }

    /// The last app other than Atlas that was activated: what a command given with the focus in
    /// Atlas's own UI is about while Atlas is in front (`Input::BehindOwn`).
    pub fn behind(&self) -> Option<AppRef> {
        self.shared.tracker().frontmost()
    }

    /// Take `app` as the target without an activation (the runtime's probe found it). Silent like
    /// the seed: nothing is logged, `frontmost()` answers it from now on.
    pub fn learn(&self, app: AppRef) {
        let _ = self.shared.tracker().on_activated(app, now_ms());
    }

    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for MacFrontmost {
    fn drop(&mut self) {
        let tokens = std::mem::take(&mut self.tokens.lock().unwrap_or_else(|e| e.into_inner()).0);
        remove_tokens(tokens);
        self.stop.store(true, Ordering::Release);
        if let Some(p) = self.poller.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = p.join();
        }
    }
}

fn remove_tokens(tokens: Vec<ObserverToken>) {
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    for t in tokens {
        // SAFETY: `t` is a token returned by this center's `addObserverForName...`.
        unsafe { center.removeObserver(t.as_ref()) };
    }
}

fn poll_front(shared: &Shared, stop: &AtomicBool, every: Duration) {
    let mut last = None;
    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(every);
        let pid = front_pid();
        if pid == last {
            continue;
        }
        last = pid;
        if let Some(app) =
            pid.and_then(NSRunningApplication::runningApplicationWithProcessIdentifier)
        {
            shared.activated(app_ref(&app));
        }
    }
}

#[cfg(test)]
mod ax_tests;
#[cfg(test)]
mod hw_tests;
