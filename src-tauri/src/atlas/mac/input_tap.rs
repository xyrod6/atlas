//! CGEventTap thread feeding the takeover decision. The callback is on the system's input path: O(1), no allocation,
//! no OS query. Events posted with `CGEventPostToPid` (what the actuator uses) never reach this tap: measured.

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

// CGEventType values (CGEventTypes.h).
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;

/// Bounded: a stalled consumer loses input instead of stalling the system's event delivery.
const QUEUE_CAPACITY: usize = 1024;
const SIGNAL_CAPACITY: usize = 64;
const SLICE_SECS: f64 = 0.25;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    /// While Secure Event Input is on (a password field), the tap receives no key events at all.
    fn IsSecureEventInputEnabled() -> u8;
}

/// A live read: the act gate does not trust the slice loop's last published value.
pub fn secure_input_enabled() -> bool {
    // SAFETY: plain C call without arguments.
    unsafe { IsSecureEventInputEnabled() != 0 }
}

/// A password being typed or the screen locked: Atlas then neither reads nor touches anything.
pub fn hands_off() -> bool {
    secure_input_enabled() || nobody_is_here()
}

/// Own binding: `libc` deprecates its one in favour of `mach2`, which is not a dependency.
#[repr(C)]
struct MachTimebase {
    numer: u32,
    denom: u32,
}

extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut MachTimebase) -> i32;
}

/// (numer, denom): `ticks * numer / denom` = ns.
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

/// ms since boot, the clock of the event timestamps.
fn now_ms(tb: (u64, u64)) -> u64 {
    now_ns(tb) / 1_000_000
}

/// `CGEvent` timestamps are mach ticks on Apple Silicon although the header says ns.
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
    NotTrusted,
    CreateFailed,
    Thread(String),
}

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

enum Sink {
    Brain(TapBrain),
    /// Hardware tests only.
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

/// Owned by the tap thread; the callback gets a raw pointer.
struct TapCtx {
    sink: RefCell<Sink>,
    /// Set before the run loop can deliver anything.
    port: Cell<*const CFMachPort>,
    blind: Arc<AtomicBool>,
    timebase: (u64, u64),
    /// Decided from the first real event, so a wrong assumption cannot skew the Esc pair.
    unit: Cell<Option<TsUnit>>,
    /// Logged from `slice`, never from the event callback.
    unit_logged: Cell<bool>,
}

impl TapCtx {
    /// `event` is `None` for the disable notices.
    fn on_event(&self, kind: u32, event: Option<&CGEvent>) -> Verdict {
        let raw = event.map_or_else(|| RawTapEvent::new(kind), |ev| read_raw(kind, ev));
        let details = match event {
            Some(ev) if matches!(kind, KEY_DOWN | KEY_UP) => read_key_details(ev),
            _ => KeyDetails::default(),
        };
        let ts_ms = event.map_or_else(|| now_ms(self.timebase), |ev| self.event_ms(ev));
        // A re-entrant call skips the event: the build aborts on panic.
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

    /// A zero timestamp falls back to now.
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

    /// Only a confirmed enable ends the blind state.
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

/// The typed character is not read: the answer keys go by keycode.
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
    // Input is never edited; only the key that answers a confirmation is swallowed (NULL).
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
    /// The cell is authoritative; the receiver carries transitions only, so a full queue loses no state.
    pub fn start_takeover(
        own_pid: i32,
    ) -> Result<(MacInputTap, Arc<TakeoverCell>, Receiver<Signal>), TapErr> {
        let cell = Arc::new(TakeoverCell::default());
        let (tx, rx) = sync_channel(SIGNAL_CAPACITY);
        let sink = Sink::Brain(TapBrain::new(own_pid, cell.clone(), tx));
        let tap = Self::start_with(sink, Some(cell.clone()))?;
        Ok((tap, cell, rx))
    }

    /// Raw input for the hardware tests only.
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

fn slice(ctx: &TapCtx, cell: Option<&TakeoverCell>, logger: &mut TapLogger) {
    let (os_disabled, dropped) = match ctx.sink.try_borrow_mut() {
        Ok(mut sink) => {
            sink.tick(now_ms(ctx.timebase));
            (sink.is_blind(), sink.signals_dropped())
        }
        // Cannot happen: the callback runs on this thread, between slices.
        Err(_) => return,
    };
    // A disabled tap gets no events, so a re-enable that failed in the callback can only be retried here.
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
    // Logged once, so a wrong reading is visible.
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
