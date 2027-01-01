//! CGEventTap thread feeding the takeover decision.
//!
//! Mode is `TAP_MODE` (active but pass-through, Accessibility only; the callback returns the
//! event it was given, except NULL for the key of a confirmation answer). The raw event fields
//! (and, for a key, its flags and character) go through `TapBrain::on_key_event`, which runs
//! `TapCore` and the `Takeover` state machine INSIDE the callback with the event's own timestamp, and
//! publishes the result to a shared `TakeoverCell`. `Reenable` calls
//! `CGEventTapEnable(tap, true)` and then `TapBrain::reenabled`.
//!
//! # Events posted with `CGEventPostToPid` are invisible to this tap
//! Measured on hardware: a session tap sees real input and anything posted with
//! `CGEventPost(kCGHIDEventTap / kCGSessionEventTap)`, but NOT `CGEventPostToPid`, which is what the
//! actuator uses. The agent's own events therefore never reach the callback; the tag filter in
//! `tap.rs` is a second line only. The hardware tests simulate "the user" with a HID-level post while
//! the scratch document is frontmost. Such a post made by the tap's own process carries that process's
//! pid as its source pid, so the hardware tests start the tap with `own_pid` 0 (rule 2 of `tap.rs`
//! would drop it); real hardware events have source pid 0.
//!
//! # Starting
//! `MacInputTap::start_takeover(own_pid)` is what the runtime uses: it returns the tap, the
//! `Arc<TakeoverCell>` (authoritative pause/kill/blind state) and a `Receiver<Signal>` carrying only
//! the rare `Pause`/`Resume`/`Kill` transitions (a full queue drops a signal, never state: the cell
//! holds it). The runtime never sees raw input.
//!
//! `MacInputTap::start(own_pid)` is the raw variant: every forwarded `UserInput` goes on a bounded
//! queue with no takeover decision. It exists only for the hardware tests (`hw_tests.rs`), which
//! observe what the tap sees; production code must not use it.
//!
//! # Clock
//! `CGEvent` timestamps are `mach_absolute_time` ticks on Apple Silicon (the header says ns; the two
//! are the same only on Intel). Both are converted to ms of "nanoseconds since boot" with the mach
//! timebase; which of the two readings the OS uses is decided from the first event (the one that
//! lands closer to `mach_absolute_time()` now), so a wrong assumption cannot skew the Esc pair or the
//! idle resume. `tick()` runs on the same clock (`now_ms()` below).
//!
//! # The slice loop
//! Every `SLICE_SECS` the run-loop thread (QoS `USER_INTERACTIVE`, so the callback is never queued
//! behind background work) calls `TapBrain::tick` (idle resume), retries a failed re-enable, publishes
//! `blind_state(os_disabled, IsSecureEventInputEnabled())` to the cell and prints the
//! `[atlas-tap]` lines of `TapLogger`.
//!
//! The callback is on the system's input path, so it stays O(1) and never allocates per event. It
//! makes no OS query for the confirm key answer: which app is in front comes from the cell, published
//! by `MacFrontmost` from the NSWorkspace activation notifications. The only lock it can take is
//! the uncontended one of the cell's answer slot, when a Return / Esc actually answers a
//! confirmation. It runs on this module's own run-loop thread only; the thread-confined cells below
//! rely on that. `RefCell::try_borrow_mut` is used so a re-entrant call skips an event instead of panicking
//! (the build aborts on panic, so a `catch_unwind` could not save it).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;

use objc2_application_services::AXIsProcessTrusted;
use objc2_core_foundation::{kCFRunLoopDefaultMode, CFMachPort, CFRetained, CFRunLoop};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};

use super::session::nobody_is_here;
use crate::atlas::model::UserInput;
use crate::atlas::takeover::{Signal, TakeoverCell};
use crate::atlas::tap::{
    blind_state, is_disable_notice, publish_blind, KeyDetails, RawTapEvent, TapAction, TapBrain,
    TapCore, TapLogger, TapMode, TapStatus, Verdict, TAP_EVENT_MASK, TAP_MODE,
};

// CGEventType values of the key events (CGEventTypes.h); the same numbers as in `tap.rs`.
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;

/// Inputs queued for the raw consumer (hardware tests). A human cannot produce this many between two
/// reads; a stalled consumer loses the newest input instead of stalling the system's event delivery.
const QUEUE_CAPACITY: usize = 1024;
/// Takeover transitions queued for the runtime: a handful per user action, so this is generous.
const SIGNAL_CAPACITY: usize = 64;
/// The run loop wakes at least this often to notice `stop`, tick the brain, retry a failed re-enable
/// and publish the blind state.
const SLICE_SECS: f64 = 0.25;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    /// HIToolbox, public API: true while some process has Secure Event Input on (a password field is
    /// focused, `EnableSecureEventInput`), in which case the tap receives no key events at all.
    fn IsSecureEventInputEnabled() -> u8;
}

/// Live read of Secure Event Input (the executor's `MacAct` gate calls it on every
/// check, next to `cell.may_act()`, instead of trusting the slice loop's last published value).
pub fn secure_input_enabled() -> bool {
    // SAFETY: plain C call without arguments.
    unsafe { IsSecureEventInputEnabled() != 0 }
}

/// When Atlas neither reads nor touches anything, whatever it was told before: while a password is typed, and while the
/// screen is locked.
pub fn hands_off() -> bool {
    secure_input_enabled() || nobody_is_here()
}

/// `mach_timebase_info_data_t`. (`libc` marks its binding deprecated in favour of `mach2`, which is
/// not a dependency here; both calls are stable libSystem API.)
#[repr(C)]
struct MachTimebase {
    numer: u32,
    denom: u32,
}

extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut MachTimebase) -> i32;
}

/// `mach_timebase_info` as (numer, denom): `ticks * numer / denom` = ns.
fn timebase() -> (u64, u64) {
    let mut tb = MachTimebase { numer: 0, denom: 0 };
    // SAFETY: `tb` is a valid out-pointer for the call.
    let ok = unsafe { mach_timebase_info(&mut tb) } == 0 && tb.numer != 0 && tb.denom != 0;
    if ok {
        (u64::from(tb.numer), u64::from(tb.denom))
    } else {
        (1, 1)
    }
}

fn now_ns(tb: (u64, u64)) -> u64 {
    // SAFETY: plain C call without arguments.
    let ticks = unsafe { mach_absolute_time() };
    (u128::from(ticks) * u128::from(tb.0) / u128::from(tb.1)) as u64
}

/// ms since boot on the clock `tick()` and the event timestamps share.
fn now_ms(tb: (u64, u64)) -> u64 {
    now_ns(tb) / 1_000_000
}

/// How an event timestamp becomes ns: as `mach_absolute_time` ticks (timebase) or already as ns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TsUnit {
    Ticks,
    Nanos,
}

/// The unit whose reading of `ts` lands closer to `now_ns`.
fn pick_unit(ts: u64, now_ns: u64, tb: (u64, u64)) -> TsUnit {
    let as_ticks = (u128::from(ts) * u128::from(tb.0) / u128::from(tb.1)) as u64;
    if as_ticks.abs_diff(now_ns) <= ts.abs_diff(now_ns) {
        TsUnit::Ticks
    } else {
        TsUnit::Nanos
    }
}

#[derive(Debug)]
pub enum TapErr {
    /// `AXIsProcessTrusted()` is false.
    NotTrusted,
    /// `CGEventTapCreate` returned NULL.
    CreateFailed,
    Thread(String),
}

/// A run loop handle that other threads use only for `CFRunLoopStop`.
struct StopHandle(CFRetained<CFRunLoop>);

// SAFETY: `CFRunLoopStop`, the only call made through this handle off the owning thread, is
// documented as thread-safe.
unsafe impl Send for StopHandle {}
unsafe impl Sync for StopHandle {}

impl std::fmt::Debug for StopHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StopHandle")
    }
}

#[derive(Debug)]
pub struct MacInputTap {
    stop: Arc<AtomicBool>,
    blind: Arc<AtomicBool>,
    run_loop: StopHandle,
    thread: Option<JoinHandle<()>>,
}

/// What the callback feeds events into.
enum Sink {
    /// Production: the takeover decision is made here, state goes to the cell.
    Brain(TapBrain),
    /// Hardware tests: raw forwarded inputs, no decision.
    Raw {
        core: TapCore,
        tx: SyncSender<UserInput>,
    },
}

impl Sink {
    fn on_event(&mut self, raw: &RawTapEvent, details: KeyDetails, ts_ms: u64) -> Verdict {
        match self {
            Sink::Brain(b) => b.on_key_event(raw, details, ts_ms),
            // A full queue drops the input: blocking here would stall the whole session's input.
            Sink::Raw { core, tx } => {
                if let TapAction::Forward(input) = core.handle(raw) {
                    let _ = tx.try_send(input);
                }
                Verdict::PassThrough
            }
        }
    }

    fn tick(&mut self, now_ms: u64) {
        if let Sink::Brain(b) = self {
            b.tick(now_ms);
        }
    }

    fn is_blind(&self) -> bool {
        match self {
            Sink::Brain(b) => b.is_blind(),
            Sink::Raw { core, .. } => core.is_blind(),
        }
    }

    fn reenabled(&mut self) {
        match self {
            Sink::Brain(b) => b.reenabled(),
            Sink::Raw { core, .. } => core.reenabled(),
        }
    }

    fn signals_dropped(&self) -> u64 {
        match self {
            Sink::Brain(b) => b.signals_dropped(),
            Sink::Raw { .. } => 0,
        }
    }
}

/// Everything the callback touches. Owned by the tap thread; the callback gets a raw pointer.
struct TapCtx {
    sink: RefCell<Sink>,
    /// Set right after `CGEventTapCreate`, before the run loop can deliver anything.
    port: Cell<*const CFMachPort>,
    blind: Arc<AtomicBool>,
    timebase: (u64, u64),
    /// Decided on the first real event, see "Clock" in the module doc.
    unit: Cell<Option<TsUnit>>,
    /// The chosen unit was written to the log (once, from `slice`: never from the event callback).
    unit_logged: Cell<bool>,
}

impl TapCtx {
    /// `event` is `None` for the disable notices, which carry no usable event. `Swallow`: the callback
    /// returns NULL, so the event reaches no app (only the key of a confirmation answer, see `tap.rs`).
    fn on_event(&self, kind: u32, event: Option<&CGEvent>) -> Verdict {
        let raw = event.map_or_else(|| RawTapEvent::new(kind), |ev| read_raw(kind, ev));
        let details = match event {
            Some(ev) if matches!(kind, KEY_DOWN | KEY_UP) => read_key_details(ev),
            _ => KeyDetails::default(),
        };
        let ts_ms = event.map_or_else(|| now_ms(self.timebase), |ev| self.event_ms(ev));
        // A re-entrant call (the borrow is held) skips the event: never panic into the event path.
        let verdict = match self.sink.try_borrow_mut() {
            Ok(mut sink) => sink.on_event(&raw, details, ts_ms),
            Err(_) => Verdict::PassThrough,
        };
        if is_disable_notice(kind) {
            self.reenable();
        }
        self.publish_blind();
        verdict
    }

    /// The event's own time in ms. A zero timestamp (not stamped) falls back to now.
    fn event_ms(&self, ev: &CGEvent) -> u64 {
        let ts = CGEvent::timestamp(Some(ev));
        if ts == 0 {
            return now_ms(self.timebase);
        }
        let unit = match self.unit.get() {
            Some(u) => u,
            None => {
                let u = pick_unit(ts, now_ns(self.timebase), self.timebase);
                self.unit.set(Some(u));
                u
            }
        };
        let ns = match unit {
            TsUnit::Ticks => {
                (u128::from(ts) * u128::from(self.timebase.0) / u128::from(self.timebase.1)) as u64
            }
            TsUnit::Nanos => ts,
        };
        ns / 1_000_000
    }

    /// Turns the tap back on after an OS disable; only a confirmed enable ends the blind state.
    fn reenable(&self) {
        let port = self.port.get();
        if port.is_null() {
            return;
        }
        // SAFETY: `port` points at the `CFMachPort` the tap thread keeps alive until the run loop
        // has stopped delivering callbacks.
        let port = unsafe { &*port };
        CGEvent::tap_enable(port, true);
        if CGEvent::tap_is_enabled(port) {
            if let Ok(mut sink) = self.sink.try_borrow_mut() {
                sink.reenabled();
            }
        }
    }

    fn publish_blind(&self) {
        if let Ok(sink) = self.sink.try_borrow() {
            self.blind.store(sink.is_blind(), Ordering::Release);
        }
    }
}

fn read_raw(kind: u32, ev: &CGEvent) -> RawTapEvent {
    let e = Some(ev);
    RawTapEvent {
        kind,
        keycode: CGEvent::integer_value_field(e, CGEventField::KeyboardEventKeycode),
        autorepeat: CGEvent::integer_value_field(e, CGEventField::KeyboardEventAutorepeat) != 0,
        user_data: CGEvent::integer_value_field(e, CGEventField::EventSourceUserData),
        source_pid: CGEvent::integer_value_field(e, CGEventField::EventSourceUnixProcessID),
        dx: CGEvent::double_value_field(e, CGEventField::MouseEventDeltaX),
        dy: CGEvent::double_value_field(e, CGEventField::MouseEventDeltaY),
    }
}

/// The modifier flags of a key event, for the confirm key answer. The character the key types is not
/// read: only Return, keypad Enter and Esc answer, and they go by keycode.
fn read_key_details(ev: &CGEvent) -> KeyDetails {
    KeyDetails {
        flags: CGEvent::flags(Some(ev)).0,
        ch: None,
    }
}

/// # Safety
/// Called by the system with the `info` pointer given to `CGEventTapCreate` (a live `TapCtx`)
/// on the tap thread's run loop.
unsafe extern "C-unwind" fn tap_callback(
    _proxy: CGEventTapProxy,
    ty: CGEventType,
    event: NonNull<CGEvent>,
    info: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `info` is the `TapCtx` the tap thread boxed and keeps alive until the tap is
    // invalidated; this callback only runs on that thread. No `catch_unwind`: the build aborts on
    // panic, and every borrow in `TapCtx` is a `try_borrow*`.
    let ctx = unsafe { &*(info as *const TapCtx) };
    // SAFETY: for every kind but the disable notices `event` is a live CGEvent for the duration of
    // the call; for those it is never dereferenced.
    let verdict = if is_disable_notice(ty.0) {
        ctx.on_event(ty.0, None)
    } else {
        ctx.on_event(ty.0, Some(unsafe { event.as_ref() }))
    };
    // The tap observes and never edits input; the one thing it swallows is the key that answers a
    // confirmation: returning NULL drops the event.
    match verdict {
        Verdict::PassThrough => event.as_ptr(),
        Verdict::Swallow => std::ptr::null_mut(),
    }
}

fn tap_options() -> CGEventTapOptions {
    match TAP_MODE {
        TapMode::ActivePassThrough => CGEventTapOptions::Default,
        TapMode::ListenOnly => CGEventTapOptions::ListenOnly,
    }
}

impl MacInputTap {
    /// Production start: the takeover decision runs in the callback; see "Starting" in the module doc.
    /// The cell is authoritative for pause/kill/keyboard-blind, the receiver carries transitions only.
    pub fn start_takeover(
        own_pid: i32,
    ) -> Result<(MacInputTap, Arc<TakeoverCell>, Receiver<Signal>), TapErr> {
        let cell = Arc::new(TakeoverCell::default());
        let (tx, rx) = sync_channel(SIGNAL_CAPACITY);
        let sink = Sink::Brain(TapBrain::new(own_pid, cell.clone(), tx));
        let tap = Self::start_with(sink, Some(cell.clone()))?;
        Ok((tap, cell, rx))
    }

    /// Raw start for the hardware tests: every forwarded `UserInput` on a bounded queue.
    pub fn start(own_pid: i32) -> Result<(MacInputTap, Receiver<UserInput>), TapErr> {
        let (tx, rx) = sync_channel(QUEUE_CAPACITY);
        let tap = Self::start_with(
            Sink::Raw {
                core: TapCore::new(own_pid),
                tx,
            },
            None,
        )?;
        Ok((tap, rx))
    }

    fn start_with(sink: Sink, cell: Option<Arc<TakeoverCell>>) -> Result<MacInputTap, TapErr> {
        // SAFETY: plain C call without arguments.
        if !unsafe { AXIsProcessTrusted() } {
            return Err(TapErr::NotTrusted);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let blind = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = sync_channel::<Result<StopHandle, TapErr>>(1);
        let thread = {
            let (stop, blind) = (stop.clone(), blind.clone());
            std::thread::Builder::new()
                .name("atlas-input-tap".into())
                .spawn(move || run_tap(sink, cell, stop, blind, ready_tx))
                .map_err(|e| TapErr::Thread(e.to_string()))?
        };
        match ready_rx.recv() {
            Ok(Ok(run_loop)) => Ok(MacInputTap {
                stop,
                blind,
                run_loop,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(TapErr::Thread(
                    "tap thread ended before it was ready".into(),
                ))
            }
        }
    }

    /// True between an OS disable and a confirmed re-enable.
    pub fn is_blind(&self) -> bool {
        self.blind.load(Ordering::Acquire)
    }

    /// Stops the thread and joins it.
    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for MacInputTap {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.run_loop.0.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The tap callback must not queue behind background work: a late callback is a late Esc.
fn raise_qos() {
    // SAFETY: plain call that only changes the calling thread's QoS class.
    let rc = unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0)
    };
    if rc != 0 {
        crate::atlas::logfile::line(&format!(
            "[atlas-tap] could not raise the tap thread to USER_INTERACTIVE QoS (error {rc})"
        ));
    }
}

fn run_tap(
    sink: Sink,
    cell: Option<Arc<TakeoverCell>>,
    stop: Arc<AtomicBool>,
    blind: Arc<AtomicBool>,
    ready: SyncSender<Result<StopHandle, TapErr>>,
) {
    raise_qos();
    let timebase = timebase();
    let ctx = Box::new(TapCtx {
        sink: RefCell::new(sink),
        port: Cell::new(std::ptr::null()),
        blind,
        timebase,
        unit: Cell::new(None),
        unit_logged: Cell::new(false),
    });
    let info = &*ctx as *const TapCtx as *mut c_void;
    // SAFETY: `tap_callback` matches `CGEventTapCallBack` and only reads `info`, which is `ctx`;
    // `ctx` outlives the tap (it is dropped after the port is invalidated, below).
    let port = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            tap_options(),
            TAP_EVENT_MASK,
            Some(tap_callback),
            info,
        )
    };
    let (Some(port), Some(run_loop)) = (port, CFRunLoop::current()) else {
        let _ = ready.send(Err(TapErr::CreateFailed));
        return;
    };
    let Some(source) = CFMachPort::new_run_loop_source(None, Some(&port), 0) else {
        let _ = ready.send(Err(TapErr::CreateFailed));
        return;
    };
    ctx.port.set(&*port as *const CFMachPort);
    // SAFETY: reading a CF constant.
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(Some(&source), mode);
    CGEvent::tap_enable(&port, true);
    let _ = ready.send(Ok(StopHandle(run_loop.clone())));

    let mut logger = TapLogger::new();
    while !stop.load(Ordering::Acquire) {
        CFRunLoop::run_in_mode(mode, SLICE_SECS, false);
        slice(&ctx, cell.as_deref(), &mut logger);
    }

    CGEvent::tap_enable(&port, false);
    run_loop.remove_source(Some(&source), mode);
    source.invalidate();
    port.invalidate();
    // `ctx` drops last: no callback can run any more.
    drop(ctx);
}

/// One pass of the slice loop: idle resume, re-enable retry, blind publication, log lines.
fn slice(ctx: &TapCtx, cell: Option<&TakeoverCell>, logger: &mut TapLogger) {
    let (os_disabled, dropped) = match ctx.sink.try_borrow_mut() {
        Ok(mut sink) => {
            sink.tick(now_ms(ctx.timebase));
            (sink.is_blind(), sink.signals_dropped())
        }
        // Cannot happen off the callback, which runs on this very thread between slices.
        Err(_) => return,
    };
    // The OS stops delivering to a disabled tap, so a re-enable that failed inside the callback can
    // only be retried from here.
    let os_disabled = if os_disabled {
        ctx.reenable();
        ctx.sink.try_borrow().map_or(os_disabled, |s| s.is_blind())
    } else {
        os_disabled
    };
    ctx.blind.store(os_disabled, Ordering::Release);
    // No key reaches Atlas while the screen is locked either.
    let secure = hands_off();
    let state = match cell {
        Some(cell) => publish_blind(cell, os_disabled, secure),
        None => blind_state(os_disabled, secure),
    };
    for line in logger.poll(TapStatus {
        signals_dropped: dropped,
        blind: state,
    }) {
        crate::atlas::logfile::line(&line);
    }
    // The first event decided the unit; say which one, once, so a wrong reading is visible in the log.
    if let Some(unit) = ctx.unit.get() {
        if !ctx.unit_logged.replace(true) {
            crate::atlas::logfile::line(&format!("[atlas-tap] event timestamps read as {unit:?}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timestamp_unit_is_the_reading_closest_to_now() {
        let tb = (125, 3); // Apple Silicon
        let now_ticks = 14_000_000_000_000u64;
        let now = now_ticks * 125 / 3;
        assert_eq!(pick_unit(now_ticks - 1_000, now, tb), TsUnit::Ticks);
        assert_eq!(pick_unit(now - 41_000, now, tb), TsUnit::Nanos);
        // Intel: both readings agree, the choice is harmless.
        let one = (1, 1);
        assert_eq!(pick_unit(now, now, one), TsUnit::Ticks);
    }
}
