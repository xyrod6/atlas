//! macOS adapters.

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

/// Own `ProcessSerialNumber`: the crate binding keeps its fields private.
#[repr(C)]
#[derive(Default)]
struct Psn {
    high: u32,
    low: u32,
}

extern "C" {
    // Deprecated Process Manager, but it asks the window server directly and works without a main run loop.
    fn GetFrontProcess(psn: *mut Psn) -> i16;
    fn GetProcessPID(psn: *const Psn, pid: *mut libc::pid_t) -> i32;
}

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
    /// (Atlas's own pid, the input tap's cell). `None` in the hardware tests.
    front_cell: Option<(i32, Arc<TakeoverCell>)>,
}

impl Shared {
    fn tracker(&self) -> MutexGuard<'_, FrontmostTracker> {
        self.tracker.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Includes Atlas's own activations (the keyboard confirm needs them). The flag first, then the counter, so
    /// whoever sees the new count sees the new flag.
    fn publish_front(&self, pid: i32) {
        if let Some((own_pid, cell)) = &self.front_cell {
            cell.set_own_app_frontmost(pid == *own_pid);
            cell.note_front_app_changed();
        }
    }

    /// The push stays under the tracker lock so two sources cannot log out of order.
    fn activated(&self, app: AppRef) {
        // The screen-recording question coming up must not replace the app of the task.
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

struct Tokens(Vec<ObserverToken>);

// SAFETY: `NSNotificationCenter` is thread-safe and the tokens are only handed back to it.
unsafe impl Send for Tokens {}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tokens")
    }
}

/// Without a main run loop (hardware tests) NSWorkspace sends no notifications and `frontmostApplication` stays
/// frozen, while `GetFrontProcess` keeps working: hence the poller. The app has one, so it polls nothing.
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
    /// `poll: Some` is for the hardware tests only.
    pub fn start(
        own_pid: i32,
        log: EventLog,
        poll: Option<Duration>,
    ) -> Result<MacFrontmost, String> {
        Self::start_publishing(own_pid, log, poll, None)
    }

    /// `start`, also telling `cell` whether Atlas is in front.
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

        // The seed is silent: it is not a change. NSWorkspace is current only without a poller.
        let seed = match poll {
            None => NSWorkspace::sharedWorkspace().frontmostApplication(),
            Some(_) => {
                front_pid().and_then(NSRunningApplication::runningApplicationWithProcessIdentifier)
            }
        };
        let seed = seed.map(|a| app_ref(&a));
        // An unreadable front app counts as Atlas: the keyboard answer stays off until an activation says otherwise.
        if let Some((_, cell)) = &shared.front_cell {
            cell.set_own_app_frontmost(seed.as_ref().is_none_or(|a| a.pid == own_pid));
        }
        // With Atlas in front, no activation names the app behind it. Learnt before Atlas's own activation below,
        // so it stays `behind()`.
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
                        // Nothing owns the tokens yet: the blocks would stay registered for the life of the process.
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

    /// Atlas itself included while its main window is in front.
    pub fn frontmost(&self) -> Option<AppRef> {
        self.shared.tracker().target()
    }

    /// The last app other than Atlas: what a command given in Atlas's own UI is about.
    pub fn behind(&self) -> Option<AppRef> {
        self.shared.tracker().frontmost()
    }

    /// Takes `app` as the target without an activation; silent like the seed.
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
