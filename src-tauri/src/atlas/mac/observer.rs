//! AXObserver run-loop thread.
//!
//! The thread attaches an `AXObserver` to the current target pid (`ObserverSet` decides which),
//! turns each callback into an `AxNotification`, and feeds an `ObserverPipeline` that writes
//! `DeskEvent`s into the shared `EventLog` (`MacAct::with_event_source` reads it through an
//! `EventReader`). Public HIServices API only; needs Accessibility. Never observes this app's own pid.
//!
//! Registrations on the target:
//! - every name of `OBSERVED_NOTIFICATIONS` on the application element (apps that do not support a
//!   name there simply refuse it). That list includes `AXValueChanged` and `AXSelectedTextChanged`,
//!   so those two are registered on the application element too; whether an app delivers them from
//!   there varies, and the focused-element registration below is the one that is relied on;
//! - `AXValueChanged` and `AXSelectedTextChanged` on the focused element, moved on every focus
//!   change;
//! - `AXUIElementDestroyed`, `AXResized` and `AXMoved` on each window, tagged in the refcon so a
//!   destroyed element is known to be a window (a dead element cannot be asked for its role).
//!
//! A value change carries no identity: the callback only takes `CFHash` of the changed element (a
//! local computation, no IPC to the app), which keys the coalescer so two fields never merge.
//!
//! Threads: one run-loop thread owns all CF state. Other threads talk to it through an mpsc
//! channel plus a `CFRunLoopSource` that wakes the loop. A repeating timer, re-armed after every
//! callback to the coalescer's next deadline, flushes trailing coalesced events.
//!
//! A failed attach (a target that has only just come to the front often is not ready) is retried on
//! that same timer with the `AttachRetry` schedule (100, 200, 400, 800, 1600 ms), only while nothing is
//! attached and the wanted pid is unchanged; a target command for another pid (or none) cancels the
//! retry, a success ends it. Without it the failure would be final and every action in that app would
//! run with no events.

use std::cell::RefCell;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::{self, NonNull};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use objc2_application_services::{AXError, AXIsProcessTrusted, AXObserver, AXUIElement};
use objc2_core_foundation::{
    kCFRunLoopDefaultMode, CFAbsoluteTimeGetCurrent, CFHash, CFRetained, CFRunLoop,
    CFRunLoopSource, CFRunLoopSourceContext, CFRunLoopTimer, CFRunLoopTimerContext, CFString,
};

use super::ax::{copy_array, copy_attr, elements_of, take};
use crate::atlas::observe::{
    AttachRetry, AxNotification, EventLog, ObsCmd, ObserverPipeline, ObserverSet, COALESCE_MS,
    OBSERVED_NOTIFICATIONS,
};

/// Per-call timeout for reads on the target while the observer thread is working.
const TARGET_TIMEOUT_SECS: f32 = 0.25;
/// "Never": the timer is parked this far in the future while nothing is pending.
const FAR_SECS: f64 = 1.0e9;

const WINDOW_NOTIFICATIONS: [&str; 3] = ["AXUIElementDestroyed", "AXResized", "AXMoved"];
const FOCUS_NOTIFICATIONS: [&str; 2] = ["AXValueChanged", "AXSelectedTextChanged"];
/// Low bit of the refcon: the registration was made on a window. `State` is at least 8-aligned.
const WINDOW_TAG: usize = 1;

#[derive(Debug)]
pub enum ObserverErr {
    /// `AXIsProcessTrusted()` is false.
    NotTrusted,
    /// The run-loop thread could not be started.
    Thread(String),
}

enum Cmd {
    Target(Option<i32>),
    Stop,
}

/// What other threads use to wake the observer's run loop.
struct Wake {
    run_loop: CFRetained<CFRunLoop>,
    source: CFRetained<CFRunLoopSource>,
}

// SAFETY: `CFRunLoopSourceSignal` and `CFRunLoopWakeUp`, the only calls made through this handle
// off the owning thread, are documented as thread-safe.
unsafe impl Send for Wake {}
unsafe impl Sync for Wake {}

impl Wake {
    fn wake(&self) {
        self.source.signal();
        self.run_loop.wake_up();
    }
}

impl std::fmt::Debug for Wake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Wake")
    }
}

#[derive(Debug)]
pub struct MacObserver {
    cmds: Sender<Cmd>,
    wake: Wake,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Cmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Cmd::Target(p) => write!(f, "Target({p:?})"),
            Cmd::Stop => f.write_str("Stop"),
        }
    }
}

impl MacObserver {
    /// Starts the observer thread. Events land in `log`; `own_pid` is never attached.
    pub fn start(own_pid: i32, log: EventLog) -> Result<MacObserver, ObserverErr> {
        // SAFETY: plain C call without arguments.
        if !unsafe { AXIsProcessTrusted() } {
            return Err(ObserverErr::NotTrusted);
        }
        let (cmds, rx) = channel();
        let (ready_tx, ready_rx) = sync_channel::<Result<Wake, String>>(1);
        let thread = std::thread::Builder::new()
            .name("atlas-observer".into())
            .spawn(move || run_observer(own_pid, log, rx, ready_tx))
            .map_err(|e| ObserverErr::Thread(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(wake)) => Ok(MacObserver {
                cmds,
                wake,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(ObserverErr::Thread(e))
            }
            Err(_) => {
                let _ = thread.join();
                Err(ObserverErr::Thread(
                    "observer thread ended before it was ready".into(),
                ))
            }
        }
    }

    /// Move the observer to `pid` (detaching the old one); `None` detaches.
    pub fn set_target(&self, pid: Option<i32>) {
        if self.cmds.send(Cmd::Target(pid)).is_ok() {
            self.wake.wake();
        }
    }

    /// Stops the thread and joins it.
    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for MacObserver {
    fn drop(&mut self) {
        if self.cmds.send(Cmd::Stop).is_ok() {
            self.wake.wake();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn cf_names(names: &[&str]) -> Vec<CFRetained<CFString>> {
    names.iter().map(|n| CFString::from_str(n)).collect()
}

struct Attached {
    pid: i32,
    observer: CFRetained<AXObserver>,
    app: CFRetained<AXUIElement>,
    focused: Option<CFRetained<AXUIElement>>,
}

/// Everything the callbacks touch. Lives on the observer thread; callbacks get a raw pointer.
struct State {
    /// Own address, the refcon of every registration.
    me: *const RefCell<State>,
    pipeline: ObserverPipeline,
    set: ObserverSet,
    cmds: Receiver<Cmd>,
    attached: Option<Attached>,
    /// The attach retry in progress and when its next try is due (ms, `now_ms` clock).
    retry: Option<AttachRetry>,
    retry_due_ms: Option<u64>,
    run_loop: CFRetained<CFRunLoop>,
    timer: Option<CFRetained<CFRunLoopTimer>>,
    observed: Vec<CFRetained<CFString>>,
    window_notes: Vec<CFRetained<CFString>>,
    focus_notes: Vec<CFRetained<CFString>>,
    focused_attr: CFRetained<CFString>,
    windows_attr: CFRetained<CFString>,
}

impl State {
    fn refcon(&self, window: bool) -> *mut c_void {
        (self.me as usize | if window { WINDOW_TAG } else { 0 }) as *mut c_void
    }

    fn drain_commands(&mut self) {
        while let Ok(cmd) = self.cmds.try_recv() {
            match cmd {
                Cmd::Target(pid) => {
                    if let Some(r) = self.retry.as_mut() {
                        r.on_target_change(pid);
                        if r.is_cancelled() {
                            self.retry = None;
                            self.retry_due_ms = None;
                        }
                    }
                    let cmds = self.set.set_target(pid);
                    self.apply(cmds);
                }
                Cmd::Stop => {
                    self.detach();
                    self.run_loop.stop();
                }
            }
        }
        self.rearm();
    }

    fn apply(&mut self, cmds: Vec<ObsCmd>) {
        for c in cmds {
            match c {
                ObsCmd::Detach(_) => self.detach(),
                ObsCmd::Attach(p) => self.attach(p),
            }
        }
    }

    /// The retry timer fired: attach again if the pid is still wanted and nothing is attached.
    fn retry_attach(&mut self) {
        let Some(pid) = self.retry.as_ref().map(AttachRetry::pid) else {
            self.retry_due_ms = None;
            return;
        };
        if self.retry_due_ms.is_none_or(|d| now_ms() < d) {
            return;
        }
        self.retry_due_ms = None;
        // The set forgot the pid when the attach failed, so it offers the attach again, unless it was
        // attached meanwhile or the wanted pid moved on (a target command cancels the retry first).
        let cmds = self.set.set_target(Some(pid));
        self.apply(cmds);
    }

    fn attach(&mut self, pid: i32) {
        let mut raw: *mut AXObserver = ptr::null_mut();
        // SAFETY: `ax_callback` matches `AXObserverCallback`; `raw` is a valid out-pointer.
        let err = unsafe { AXObserver::create(pid, Some(ax_callback), NonNull::from(&mut raw)) };
        // SAFETY: `AXObserverCreate` leaves an owned observer in `raw` on success and null otherwise.
        let observer = match (err, unsafe { take(raw as *const AXObserver) }) {
            (AXError::Success, Some(o)) => o,
            (err, _) => {
                return self.attach_failed(pid, format_args!("AXObserverCreate failed ({})", err.0))
            }
        };
        // SAFETY: plain constructor; the result is owned by `CFRetained`.
        let app = unsafe { AXUIElement::new_application(pid) };
        // SAFETY: `app` is live.
        unsafe { app.set_messaging_timeout(TARGET_TIMEOUT_SECS) };

        let refcon = self.refcon(false);
        let mut last_err = AXError::Success;
        let registered = self
            .observed
            .iter()
            .filter(|name| {
                // SAFETY: `refcon` is this thread's `State`, which outlives the observer (it is
                // detached before the state is dropped).
                let e = unsafe { observer.add_notification(&app, name, refcon) };
                let ok = e == AXError::Success || e == AXError::NotificationAlreadyRegistered;
                if !ok {
                    last_err = e;
                }
                ok
            })
            .count();
        if registered == 0 {
            return self.attach_failed(
                pid,
                format_args!(
                    "no notification could be registered (last AXError {})",
                    last_err.0
                ),
            );
        }
        self.retry = None;
        self.retry_due_ms = None;

        // SAFETY: the run loop source belongs to `observer`, which stays alive while attached.
        let source = unsafe { observer.run_loop_source() };
        // SAFETY: reading a CF constant.
        self.run_loop
            .add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        self.attached = Some(Attached {
            pid,
            observer,
            app,
            focused: None,
        });
        self.rewire_focus();
        self.watch_existing_windows();
    }

    /// A failed attach is forgotten by the set, so the next `set_target` for the pid retries, and a
    /// retry is scheduled (the one already running for this pid goes on with its next delay).
    fn attach_failed(&mut self, pid: i32, why: std::fmt::Arguments<'_>) {
        self.set.terminated(pid);
        if self.retry.as_ref().map(AttachRetry::pid) != Some(pid) {
            self.retry = Some(AttachRetry::new(pid));
        }
        let delay = self.retry.as_mut().and_then(AttachRetry::next_delay_ms);
        self.retry_due_ms = delay.map(|d| now_ms() + d);
        if delay.is_none() {
            self.retry = None;
        }
        let next = delay.map_or("giving up".to_string(), |d| format!("retry in {d} ms"));
        crate::atlas::logfile::line(&format!(
            "[atlas-observer] could not observe pid {pid}: {why}; {next}"
        ));
    }

    fn detach(&mut self) {
        if let Some(att) = self.attached.take() {
            // SAFETY: the source belongs to `att.observer`, still alive here.
            let source = unsafe { att.observer.run_loop_source() };
            // SAFETY: reading a CF constant.
            self.run_loop
                .remove_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
            // Invalidate before the last reference goes: a source that is released while still valid
            // can fire into a freed observer.
            source.invalidate();
            // Dropping `att` releases the observer and with it every registration.
        }
    }

    /// Moves the value/selection registrations to the app's current focused element.
    fn rewire_focus(&mut self) {
        let refcon = self.refcon(false);
        let Some(att) = self.attached.as_mut() else {
            return;
        };
        if let Some(old) = att.focused.take() {
            for n in &self.focus_notes {
                // SAFETY: both objects are live; failure (the element is gone) is irrelevant.
                let _ = unsafe { att.observer.remove_notification(&old, n) };
            }
        }
        let Some(el) = copy_attr(&att.app, &self.focused_attr)
            .ok()
            .and_then(|v| v.downcast::<AXUIElement>().ok())
        else {
            return;
        };
        // SAFETY: `el` is live.
        unsafe { el.set_messaging_timeout(TARGET_TIMEOUT_SECS) };
        for n in &self.focus_notes {
            // SAFETY: `refcon` is this thread's `State`, see `attach`.
            let _ = unsafe { att.observer.add_notification(&el, n, refcon) };
        }
        att.focused = Some(el);
    }

    fn watch_existing_windows(&mut self) {
        let Some(att) = self.attached.as_ref() else {
            return;
        };
        let Ok(arr) = copy_array(&att.app, &self.windows_attr) else {
            return;
        };
        for w in elements_of(&arr) {
            self.watch_window(&w.0);
        }
    }

    fn watch_window(&self, window: &AXUIElement) {
        let Some(att) = self.attached.as_ref() else {
            return;
        };
        let refcon = self.refcon(true);
        for n in &self.window_notes {
            // SAFETY: `refcon` is this thread's `State`, see `attach`.
            let _ = unsafe { att.observer.add_notification(window, n, refcon) };
        }
    }

    fn on_notification(&mut self, el: &AXUIElement, name: &str, window: bool) {
        let Some(pid) = self.attached.as_ref().map(|a| a.pid) else {
            return;
        };
        // The element's CFHash keys the coalescer; no attribute is read (and so no IPC to the app)
        // per notification. Equal elements hash equal; a collision only merges two values' events.
        let el_hash = if name == "AXValueChanged" {
            CFHash(Some(el.as_ref())) as u64
        } else {
            0
        };
        let n = AxNotification {
            name,
            pid,
            at_ms: now_ms(),
            el_hash,
            is_window: window,
        };
        self.pipeline.on_notification(&n);
        match name {
            "AXFocusedUIElementChanged" | "AXFocusedWindowChanged" => self.rewire_focus(),
            "AXWindowCreated" => self.watch_window(el),
            _ => {}
        }
        self.rearm();
    }

    /// Points the timer at the coalescer's next deadline, or parks it.
    fn rearm(&self) {
        let Some(timer) = self.timer.as_ref() else {
            return;
        };
        let wait = [self.pipeline.next_deadline(), self.retry_due_ms]
            .into_iter()
            .flatten()
            .min()
            .map_or(FAR_SECS, |d| d.saturating_sub(now_ms()) as f64 / 1000.0);
        timer.set_next_fire_date(CFAbsoluteTimeGetCurrent() + wait);
    }
}

/// Runs `f` on the thread's `State`; a panic or a re-entrant call is swallowed because neither may
/// cross the FFI boundary.
///
/// # Safety
/// `ptr` is the `State` pointer of the observer thread and the call is on that thread.
unsafe fn with_state(ptr: *const RefCell<State>, f: impl FnOnce(&mut State)) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: by the caller's contract `ptr` is live and only used from this thread.
        let cell = unsafe { &*ptr };
        if let Ok(mut st) = cell.try_borrow_mut() {
            f(&mut st);
        }
    }));
}

/// # Safety
/// Called by the system with the refcon given to `AXObserverAddNotification` (see
/// `State::refcon`) on the observer thread's run loop.
unsafe extern "C-unwind" fn ax_callback(
    _observer: NonNull<AXObserver>,
    element: NonNull<AXUIElement>,
    notification: NonNull<CFString>,
    refcon: *mut c_void,
) {
    let tagged = refcon as usize;
    let window = tagged & WINDOW_TAG != 0;
    let state = (tagged & !WINDOW_TAG) as *const RefCell<State>;
    // SAFETY: both arguments are live objects for the duration of the callback.
    let (el, name) = unsafe { (element.as_ref(), notification.as_ref().to_string()) };
    // SAFETY: `state` is the pointer registered by this thread's `State`.
    unsafe { with_state(state, |st| st.on_notification(el, &name, window)) };
}

/// # Safety
/// `info` is the `State` pointer the source was created with; runs on the observer thread.
unsafe extern "C-unwind" fn command_perform(info: *mut c_void) {
    // SAFETY: see above.
    unsafe { with_state(info as *const RefCell<State>, State::drain_commands) };
}

/// # Safety
/// `info` is the `State` pointer the timer was created with; runs on the observer thread.
unsafe extern "C-unwind" fn timer_fired(_timer: *mut CFRunLoopTimer, info: *mut c_void) {
    // SAFETY: see above.
    unsafe {
        with_state(info as *const RefCell<State>, |st| {
            st.pipeline.tick(now_ms());
            st.retry_attach();
            st.rearm();
        })
    };
}

fn run_observer(
    own_pid: i32,
    log: EventLog,
    cmds: Receiver<Cmd>,
    ready: SyncSender<Result<Wake, String>>,
) {
    let Some(run_loop) = CFRunLoop::current() else {
        let _ = ready.send(Err("no run loop for the observer thread".into()));
        return;
    };
    let state = Box::into_raw(Box::new(RefCell::new(State {
        me: ptr::null(),
        pipeline: ObserverPipeline::new(log, COALESCE_MS),
        set: ObserverSet::new(own_pid),
        cmds,
        attached: None,
        retry: None,
        retry_due_ms: None,
        run_loop: run_loop.clone(),
        timer: None,
        observed: cf_names(OBSERVED_NOTIFICATIONS),
        window_notes: cf_names(&WINDOW_NOTIFICATIONS),
        focus_notes: cf_names(&FOCUS_NOTIFICATIONS),
        focused_attr: CFString::from_str("AXFocusedUIElement"),
        windows_attr: CFString::from_str("AXWindows"),
    })));
    let info = state as *mut c_void;
    // SAFETY: `state` was just created and nothing else holds it yet.
    unsafe { (*state).borrow_mut().me = state };

    let mut source_ctx = CFRunLoopSourceContext {
        version: 0,
        info,
        retain: None,
        release: None,
        copyDescription: None,
        equal: None,
        hash: None,
        schedule: None,
        cancel: None,
        perform: Some(command_perform),
    };
    let mut timer_ctx = CFRunLoopTimerContext {
        version: 0,
        info,
        retain: None,
        release: None,
        copyDescription: None,
    };
    // SAFETY: the contexts are valid for the calls (CF copies them); the callbacks match their types.
    let source = unsafe { CFRunLoopSource::new(None, 0, &mut source_ctx) };
    // SAFETY: as above.
    let timer = unsafe {
        CFRunLoopTimer::new(
            None,
            CFAbsoluteTimeGetCurrent() + FAR_SECS,
            FAR_SECS,
            0,
            0,
            Some(timer_fired),
            &mut timer_ctx,
        )
    };
    let (Some(source), Some(timer)) = (source, timer) else {
        // SAFETY: nothing else has seen `state`.
        drop(unsafe { Box::from_raw(state) });
        let _ = ready.send(Err("could not create the observer run loop source".into()));
        return;
    };
    // SAFETY: reading a CF constant.
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(Some(&source), mode);
    run_loop.add_timer(Some(&timer), mode);
    // SAFETY: only this thread touches the state.
    unsafe { (*state).borrow_mut().timer = Some(timer.clone()) };
    let _ = ready.send(Ok(Wake {
        run_loop: run_loop.clone(),
        source: source.clone(),
    }));

    CFRunLoop::run();

    // SAFETY: the loop has stopped, so no callback can run; this thread is the only user.
    let mut st = (*unsafe { Box::from_raw(state) }).into_inner();
    st.detach();
    st.timer = None;
    run_loop.remove_source(Some(&source), mode);
    timer.invalidate();
    source.invalidate();
}
