//! Observer-side decisions, pure and portable: nothing here touches the OS. The macOS
//! AXObserver / NSWorkspace threads (`mac/observer.rs`, `mac/mod.rs`) only feed raw facts in and
//! forward what comes out.
//!
//! # Notification names -> `DeskEvent` (`desk_event_from_notification`)
//! Exact, case-sensitive match on the AX notification string. `pid <= 0` -> `None`. An unknown
//! name -> `None`.
//!
//! | name                                              | event                              |
//! |-|-|
//! | `AXFocusedUIElementChanged`, `AXFocusedWindowChanged` | `Focus`                        |
//! | `AXValueChanged`                                   | `Value { el_hash: n.el_hash }`     |
//! | `AXWindowCreated`                                  | `WindowCreated`                    |
//! | `AXUIElementDestroyed`                             | `WindowClosed` when `is_window`, else `None` (a destroyed button is not a window count change) |
//! | `AXMenuOpened` / `AXMenuClosed`                    | `MenuOpened` / `MenuClosed`        |
//! | `AXLayoutChanged`, `AXResized`, `AXMoved`          | `Layout`                           |
//! | `AXSelectedTextChanged`                            | `SelectedText`                     |
//! | `AXApplicationActivated`                           | `AppActivated`                     |
//!
//! `OBSERVED_NOTIFICATIONS` lists exactly the names above (no duplicates); the observer registers
//! for those and nothing else.
//!
//! # Coalescer (`Coalescer`)
//! High-rate kinds (`Value`, `Layout`, `SelectedText`) are throttled per key; every other kind
//! passes through immediately and is never delayed. Key = (kind, pid), plus `el_hash` for
//! `Value` (two elements' values never merge; equal hashes do; no identity is needed).
//! - Leading edge: the first event of a key with no open window is returned at once and opens a
//!   window `[now, now + window_ms)`.
//! - Inside a window further events of that key are not returned; the one with the greatest
//!   `at_ms` is kept as pending (so freshness never loses the latest change time).
//! - `tick(now)` and `push` (first) flush a pending event whose window ended (`now >= start +
//!   window_ms`): returned once, window closed. The next event of the key is a leading edge again.
//! - A window that saw no second event leaves nothing pending. `window_ms == 0` never delays.
//! - `next_deadline()` = earliest window end that still has a pending event, else `None`.
//!
//! # EventLog / EventReader
//! Shared bounded log (oldest dropped past `capacity`). A reader sees only events pushed after it
//! was created; `drain` returns each event once, in push order. Readers are independent. This is
//! what `MacAct::with_event_source` closes over.
//!
//! # ObserverSet
//! Which pid the AXObserver is attached to: only the current target (the frontmost app that is not
//! Atlas). Atlas's own pid and `pid <= 0` are never attached.
//!
//! # AttachRetry
//! The pure schedule of attach retries after a failed attach: 100, 200, 400, 800, 1600 ms, then
//! none; cancelled for good by a target change away from the pid or its termination.
//!
//! # FrontmostTracker
//! The last app other than Atlas that was activated (`Desktop::frontmost`).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use super::model::{AppRef, DeskEvent};

/// Default coalescing window.
pub const COALESCE_MS: u64 = 25;

/// Notification names the AXObserver registers for.
pub const OBSERVED_NOTIFICATIONS: &[&str] = &[
    "AXFocusedUIElementChanged",
    "AXFocusedWindowChanged",
    "AXValueChanged",
    "AXWindowCreated",
    "AXUIElementDestroyed",
    "AXMenuOpened",
    "AXMenuClosed",
    "AXLayoutChanged",
    "AXResized",
    "AXMoved",
    "AXSelectedTextChanged",
    "AXApplicationActivated",
];

/// A poisoned lock only means another thread panicked mid-push; the data is still a valid log.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One raw AX notification as the observer callback sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct AxNotification<'a> {
    pub name: &'a str,
    pub pid: i32,
    pub at_ms: u64,
    /// `CFHash` of the element that changed (0 when unknown); only `AXValueChanged` uses it. No
    /// attribute is read to get it.
    pub el_hash: u64,
    /// The element the notification came from is a window (the observer registered
    /// `AXUIElementDestroyed` on it for that reason).
    pub is_window: bool,
}

pub fn desk_event_from_notification(n: &AxNotification) -> Option<DeskEvent> {
    if n.pid <= 0 {
        return None;
    }
    let (pid, at_ms) = (n.pid, n.at_ms);
    Some(match n.name {
        "AXFocusedUIElementChanged" | "AXFocusedWindowChanged" => DeskEvent::Focus { pid, at_ms },
        "AXValueChanged" => DeskEvent::Value {
            pid,
            el_hash: n.el_hash,
            at_ms,
        },
        "AXWindowCreated" => DeskEvent::WindowCreated { pid, at_ms },
        "AXUIElementDestroyed" if n.is_window => DeskEvent::WindowClosed { pid, at_ms },
        "AXMenuOpened" => DeskEvent::MenuOpened { pid, at_ms },
        "AXMenuClosed" => DeskEvent::MenuClosed { pid, at_ms },
        "AXLayoutChanged" | "AXResized" | "AXMoved" => DeskEvent::Layout { pid, at_ms },
        "AXSelectedTextChanged" => DeskEvent::SelectedText { pid, at_ms },
        "AXApplicationActivated" => DeskEvent::AppActivated { pid, at_ms },
        _ => return None,
    })
}

/// (kind, pid, element hash for `Value`). `None` for the kinds that are never throttled.
type CoalesceKey = (u8, i32, u64);

fn coalesce_key(ev: &DeskEvent) -> Option<CoalesceKey> {
    match ev {
        DeskEvent::Value { pid, el_hash, .. } => Some((0, *pid, *el_hash)),
        DeskEvent::Layout { pid, .. } => Some((1, *pid, 0)),
        DeskEvent::SelectedText { pid, .. } => Some((2, *pid, 0)),
        _ => None,
    }
}

fn at_ms_of(ev: &DeskEvent) -> u64 {
    match ev {
        DeskEvent::Focus { at_ms, .. }
        | DeskEvent::Value { at_ms, .. }
        | DeskEvent::WindowCreated { at_ms, .. }
        | DeskEvent::WindowClosed { at_ms, .. }
        | DeskEvent::MenuOpened { at_ms, .. }
        | DeskEvent::MenuClosed { at_ms, .. }
        | DeskEvent::Layout { at_ms, .. }
        | DeskEvent::SelectedText { at_ms, .. }
        | DeskEvent::AppActivated { at_ms, .. } => *at_ms,
    }
}

#[derive(Clone, Debug)]
struct Window {
    start: u64,
    /// The event with the greatest `at_ms` seen after the leading edge.
    pending: Option<DeskEvent>,
}

#[derive(Clone, Debug)]
pub struct Coalescer {
    window_ms: u64,
    windows: HashMap<CoalesceKey, Window>,
}

impl Coalescer {
    pub fn new(window_ms: u64) -> Coalescer {
        Coalescer {
            window_ms,
            windows: HashMap::new(),
        }
    }

    fn end_of(&self, w: &Window) -> u64 {
        w.start.saturating_add(self.window_ms)
    }

    pub fn push(&mut self, ev: DeskEvent, now: u64) -> Vec<DeskEvent> {
        let Some(key) = coalesce_key(&ev) else {
            return vec![ev];
        };
        if self.window_ms == 0 {
            return vec![ev];
        }
        let mut out = Vec::new();
        if let Some(w) = self.windows.get(&key) {
            if now >= self.end_of(w) {
                // The old window ended without a tick: its tail goes out before the new event.
                if let Some(old) = self.windows.remove(&key).and_then(|w| w.pending) {
                    out.push(old);
                }
            }
        }
        match self.windows.get_mut(&key) {
            Some(w) => {
                let newer = w
                    .pending
                    .as_ref()
                    .is_none_or(|p| at_ms_of(&ev) >= at_ms_of(p));
                if newer {
                    w.pending = Some(ev);
                }
            }
            None => {
                self.windows.insert(
                    key,
                    Window {
                        start: now,
                        pending: None,
                    },
                );
                out.push(ev);
            }
        }
        out
    }

    pub fn tick(&mut self, now: u64) -> Vec<DeskEvent> {
        let window_ms = self.window_ms;
        let mut flushed: Vec<(u64, DeskEvent)> = Vec::new();
        self.windows.retain(|_, w| {
            let end = w.start.saturating_add(window_ms);
            if now < end {
                return true;
            }
            if let Some(ev) = w.pending.take() {
                flushed.push((end, ev));
            }
            false
        });
        // HashMap order is arbitrary; deliver in window-end then event-time order.
        flushed.sort_by_key(|(end, ev)| (*end, at_ms_of(ev)));
        flushed.into_iter().map(|(_, ev)| ev).collect()
    }

    pub fn next_deadline(&self) -> Option<u64> {
        self.windows
            .values()
            .filter(|w| w.pending.is_some())
            .map(|w| self.end_of(w))
            .min()
    }
}

#[derive(Debug)]
struct LogInner {
    buf: VecDeque<DeskEvent>,
    /// Sequence number of `buf[0]`; `base + buf.len()` is the next one to be assigned.
    base: u64,
    capacity: usize,
}

#[derive(Clone, Debug)]
pub struct EventLog {
    inner: Arc<Mutex<LogInner>>,
}

#[derive(Debug)]
pub struct EventReader {
    inner: Arc<Mutex<LogInner>>,
    /// Sequence number of the next event this reader has not returned.
    cursor: Mutex<u64>,
}

impl EventLog {
    /// `capacity == 0` is treated as 1.
    pub fn new(capacity: usize) -> EventLog {
        let capacity = capacity.max(1);
        EventLog {
            inner: Arc::new(Mutex::new(LogInner {
                buf: VecDeque::new(),
                base: 0,
                capacity,
            })),
        }
    }

    pub fn push(&self, ev: DeskEvent) {
        let mut g = lock(&self.inner);
        if g.buf.len() >= g.capacity {
            g.buf.pop_front();
            g.base += 1;
        }
        g.buf.push_back(ev);
    }

    pub fn reader(&self) -> EventReader {
        let next = {
            let g = lock(&self.inner);
            g.base + g.buf.len() as u64
        };
        EventReader {
            inner: self.inner.clone(),
            cursor: Mutex::new(next),
        }
    }
}

impl EventReader {
    pub fn drain(&self) -> Vec<DeskEvent> {
        let g = lock(&self.inner);
        let mut cursor = lock(&self.cursor);
        // A reader that fell behind skips what was dropped.
        let from = (*cursor).max(g.base);
        let skip = usize::try_from(from - g.base).unwrap_or(usize::MAX);
        *cursor = g.base + g.buf.len() as u64;
        g.buf.iter().skip(skip).cloned().collect()
    }
}

/// Notification -> coalescer -> log, the whole observer thread body minus the run loop.
#[derive(Debug)]
pub struct ObserverPipeline {
    log: EventLog,
    coalescer: Coalescer,
}

impl ObserverPipeline {
    pub fn new(log: EventLog, window_ms: u64) -> ObserverPipeline {
        ObserverPipeline {
            log,
            coalescer: Coalescer::new(window_ms),
        }
    }

    /// Translate (unknown names are dropped), coalesce with `now = n.at_ms`, log what comes out.
    pub fn on_notification(&mut self, n: &AxNotification) {
        if let Some(ev) = desk_event_from_notification(n) {
            self.on_desk_event(ev, n.at_ms);
        }
    }

    /// An event that did not come from an AX notification (e.g. `AppActivated` from the
    /// frontmost tracker): coalesced and logged like the rest.
    pub fn on_desk_event(&mut self, ev: DeskEvent, now: u64) {
        for e in self.coalescer.push(ev, now) {
            self.log.push(e);
        }
    }

    pub fn tick(&mut self, now: u64) {
        for e in self.coalescer.tick(now) {
            self.log.push(e);
        }
    }

    pub fn next_deadline(&self) -> Option<u64> {
        self.coalescer.next_deadline()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObsCmd {
    Attach(i32),
    Detach(i32),
}

#[derive(Clone, Debug)]
pub struct ObserverSet {
    own_pid: i32,
    attached: Option<i32>,
}

impl ObserverSet {
    pub fn new(own_pid: i32) -> ObserverSet {
        ObserverSet {
            own_pid,
            attached: None,
        }
    }

    /// Wanted target. Same target -> no commands; a new one -> `[Detach(old), Attach(new)]`;
    /// `None` -> `[Detach(old)]`. Atlas's own pid and `pid <= 0` are ignored: no commands and
    /// the current attachment is kept.
    pub fn set_target(&mut self, pid: Option<i32>) -> Vec<ObsCmd> {
        match pid {
            Some(p) if p <= 0 || p == self.own_pid => Vec::new(),
            Some(p) if self.attached == Some(p) => Vec::new(),
            Some(p) => {
                let mut cmds: Vec<ObsCmd> = self
                    .attached
                    .replace(p)
                    .map(ObsCmd::Detach)
                    .into_iter()
                    .collect();
                cmds.push(ObsCmd::Attach(p));
                cmds
            }
            None => self
                .attached
                .take()
                .map(ObsCmd::Detach)
                .into_iter()
                .collect(),
        }
    }

    /// The app quit: `[Detach(pid)]` when it was the attached one, else nothing. The same pid can
    /// then be attached again.
    pub fn terminated(&mut self, pid: i32) -> Vec<ObsCmd> {
        if self.attached == Some(pid) {
            self.attached = None;
            vec![ObsCmd::Detach(pid)]
        } else {
            Vec::new()
        }
    }

    pub fn attached(&self) -> Option<i32> {
        self.attached
    }
}

/// Delays of the observer attach retries after a failed attach, in ms.
const ATTACH_RETRY_DELAYS_MS: [u64; 5] = [100, 200, 400, 800, 1600];

/// The schedule of attach retries for one target whose attach failed: `AXObserverCreate` /
/// `AddNotification` fail for an app that has only just come to the front (its AX tree is not ready),
/// and without a retry every action in that app would run with no events and its `done` would be
/// refused as unverified. The observer thread asks `next_delay_ms` for the timer; the retry goes on
/// only while nothing is attached and the wanted pid is unchanged, so a target change (`on_target_change`)
/// cancels it for good (coming back to the pid is a new attach, the set's job). Running out of delays
/// is not a cancel: the pid is still wanted, there is just no retry left.
#[derive(Clone, Debug)]
pub struct AttachRetry {
    pid: i32,
    attempt: u32,
    cancelled: bool,
}

impl AttachRetry {
    pub fn new(pid: i32) -> AttachRetry {
        AttachRetry {
            pid,
            attempt: 0,
            cancelled: false,
        }
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// Delays handed out so far (at most 5).
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The delay before the next retry; `None` once cancelled or after the fifth retry.
    pub fn next_delay_ms(&mut self) -> Option<u64> {
        if self.cancelled {
            return None;
        }
        let delay = *ATTACH_RETRY_DELAYS_MS.get(self.attempt as usize)?;
        self.attempt += 1;
        Some(delay)
    }

    /// The wanted target changed: only "still this pid" keeps the retry alive.
    pub fn on_target_change(&mut self, wanted: Option<i32>) {
        if wanted != Some(self.pid) {
            self.cancelled = true;
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

#[derive(Clone, Debug)]
pub struct FrontmostTracker {
    own_pid: i32,
    front: Option<AppRef>,
    own_front: bool,
    /// Atlas itself as it was last activated (what `target` answers while Atlas is in front).
    own_app: Option<AppRef>,
}

impl FrontmostTracker {
    pub fn new(own_pid: i32) -> FrontmostTracker {
        FrontmostTracker {
            own_pid,
            front: None,
            own_front: false,
            own_app: None,
        }
    }

    /// An NSWorkspace activation. Another app: it becomes `frontmost()` and `Some(AppActivated)`
    /// is returned, except when it already was the frontmost one with nothing activated in
    /// between (duplicate notification -> `None`). Atlas's own pid: it becomes the
    /// `target()`, `frontmost()` stays, `None`. `pid <= 0`: ignored entirely.
    pub fn on_activated(&mut self, app: AppRef, now_ms: u64) -> Option<DeskEvent> {
        if app.pid <= 0 {
            return None;
        }
        if app.pid == self.own_pid {
            self.own_front = true;
            self.own_app = Some(app);
            return None;
        }
        let duplicate = !self.own_front && self.front.as_ref().is_some_and(|f| f.pid == app.pid);
        self.own_front = false;
        let pid = app.pid;
        self.front = Some(app);
        (!duplicate).then_some(DeskEvent::AppActivated { pid, at_ms: now_ms })
    }

    /// The app quit: when it was `frontmost()` there is none until the next activation.
    pub fn on_terminated(&mut self, pid: i32) {
        if self.front.as_ref().is_some_and(|f| f.pid == pid) {
            self.front = None;
        }
    }

    /// The last app other than Atlas that was activated.
    pub fn frontmost(&self) -> Option<AppRef> {
        self.front.clone()
    }

    /// The app Atlas acts on: Atlas itself while its main window is in front, else `frontmost()`.
    pub fn target(&self) -> Option<AppRef> {
        if self.own_front {
            self.own_app.clone()
        } else {
            self.front.clone()
        }
    }
}
