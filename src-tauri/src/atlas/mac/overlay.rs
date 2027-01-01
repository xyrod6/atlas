//! The native windows of Atlas's on-screen presence: HUD pill, target outline and scenes. They must never take the
//! focus of the person's app, so each Tauri web view is moved into a non-activating `NSPanel`. The Tauri window
//! stays hidden and is never closed: that would tear down the web view's IPC.

use std::cell::{Cell, RefCell};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{
    class, define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly, Message,
};
use objc2_app_kit::{
    NSApplication, NSApplicationDidChangeScreenParametersNotification, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSColor, NSEvent, NSEventMask, NSEventType, NSPanel, NSScreen, NSView,
    NSWindow, NSWindowCollectionBehavior, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_graphics::{
    kCGWindowBounds, kCGWindowIsOnscreen, kCGWindowLayer, kCGWindowNumber,
    CGWindowListCopyWindowInfo, CGWindowListOption,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSNumber, NSObjectProtocol, NSOperationQueue, NSPoint,
    NSRect, NSSize, NSString, NSTimer,
};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::atlas::model::Rect;
use crate::atlas::overlay::{
    clear_hud_spot, flip_y, follow_window, hover_dwell, hud_frame, hud_frame_at, hud_ignores_mouse,
    hud_may_become_key, hud_screen, layout_payload, load_hud_spot, moved_payload, reset_payload,
    save_hud_spot, screen_for_rect, spot_from, usable_area, HudMode, HudSpot, LastState,
    OverlayHost, SceneLayout, HIGHLIGHT_BACKSTOP_MS, HUD_SIZE, LAYOUT_EVENT,
};

/// `NSStatusWindowLevel`.
const STATUS_WINDOW_LEVEL: isize = 25;

/// Above the HUD and outline. At the screensaver level it would break drag and drop.
const SCENE_WINDOW_LEVEL: isize = STATUS_WINDOW_LEVEL + 1;

/// Hover catch and drag watch.
const TICK_SECONDS: f64 = 1.0 / 30.0;
const TICK_TOLERANCE: f64 = 0.01;

/// How often the window behind a confirmation or answer is looked up.
const TRACK_SECONDS: f64 = 0.25;

/// Used when the main thread is busy: a slightly stale placement beats a question nobody sees.
static LAST_LAYOUT: Mutex<Option<SceneLayout>> = Mutex::new(None);

const PRIMARY_H_MAX_AGE: Duration = Duration::from_secs(1);

/// Seconds. An older HUD mouse-down is not the press the page is reporting.
const DRAG_DOWN_MAX_AGE: f64 = 0.5;

const HUD_LABEL: &str = "atlas-hud";
const HIGHLIGHT_LABEL: &str = "atlas-highlight";
/// The capability `atlas-overlay.json` matches this prefix by glob.
const SCENE_LABEL_PREFIX: &str = "atlas-scene-";

define_class!(
    // SAFETY: NSPanel only requires its designated initialiser, which `new` calls; the class has no `Drop`.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "AtlasOverlayPanel"]
    #[ivars = Cell<bool>]
    struct OverlayPanel;

    impl OverlayPanel {
        /// Key only while a confirm sheet is up.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            self.ivars().get()
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }
    }
);

impl OverlayPanel {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<OverlayPanel> {
        let this = mtm.alloc::<OverlayPanel>().set_ivars(Cell::new(false));
        // SAFETY: the designated initialiser of NSWindow, with valid arguments, on the main thread.
        unsafe {
            msg_send![
                super(this),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ]
        }
    }

    fn may_become_key(&self, yes: bool) {
        self.ivars().set(yes);
    }
}

/// An ordered-out `WKWebView` keeps its backing stores (measured: 60-90 MB per full-screen panel, 242 MB after
/// use); shrinking to 1x1 frees them. Not for the HUD, which stays ordered in.
fn park(panel: &OverlayPanel) {
    panel.orderOut(None);
    panel.setFrame_display(
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0)),
        false,
    );
}

struct Overlay {
    panel: Retained<OverlayPanel>,
    web: Retained<NSView>,
    _tauri_window: WebviewWindow,
}

struct Windows {
    hud: Overlay,
    outline: Overlay,
    /// In `NSScreen.screens` order, 0 = primary.
    scenes: Vec<Overlay>,
}

/// Main thread only.
#[derive(Default)]
struct HudState {
    /// In box coordinates, as the page last reported it.
    pill: Option<Rect>,
    /// `None` = bottom centre.
    spot: Option<HudSpot>,
    dir: Option<PathBuf>,
    dragging: bool,
    /// Panel origin (Cocoa) when the drag began, to tell a drag from a click.
    drag_from: Option<(f64, f64)>,
    panel_id: usize,
    /// Cleared by the next left mouse-up.
    last_down: Option<Retained<NSEvent>>,
    hover: Option<Retained<NSTimer>>,
    hover_ticks: u8,
    drag_watch: Option<Retained<NSTimer>>,
    monitor: Option<Retained<AnyObject>>,
    /// Before `place_hud` the panel's frame says nothing about where the pill is.
    placed: bool,
    /// Cached: the hover tick must not ask AppKit 30 times a second.
    primary_h: Option<(f64, Instant)>,
    screen_observer: bool,
}

thread_local! {
    /// Main thread only: AppKit objects are not `Send`.
    static OVERLAYS: RefCell<Option<Windows>> = const { RefCell::new(None) };
    static HUD: RefCell<HudState> = RefCell::new(HudState::default());
    static TRACKED: RefCell<Vec<Tracked>> = const { RefCell::new(Vec::new()) };
    static TRACK_TIMER: RefCell<Option<Retained<NSTimer>>> = const { RefCell::new(None) };
}

/// AX coordinates.
struct Tracked {
    channel: &'static str,
    rect: Rect,
    window: u32,
    frame: Rect,
}

/// (id, layer, on screen, frame), front to back.
fn window_list(options: CGWindowListOption, id: u32) -> Vec<(u32, i32, bool, Rect)> {
    let Some(list) = CGWindowListCopyWindowInfo(options, id) else {
        return Vec::new();
    };
    // SAFETY: the window list is documented as an array of window dictionaries keyed by strings.
    let list =
        unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(list) };
    let num = |d: &CFDictionary<CFString, CFType>, key: &CFString| {
        d.get(key)?.downcast_ref::<CFNumber>()?.as_f64()
    };
    let keys = ["X", "Y", "Width", "Height"].map(CFString::from_str);
    // SAFETY: reading CoreGraphics string constants.
    let (number, layer, onscreen, bounds) = unsafe {
        (
            kCGWindowNumber,
            kCGWindowLayer,
            kCGWindowIsOnscreen,
            kCGWindowBounds,
        )
    };
    list.to_vec()
        .iter()
        .filter_map(|w| {
            let b = w.get(bounds)?.downcast::<CFDictionary>().ok()?;
            // SAFETY: the bounds of a window are a dictionary of `X`/`Y`/`Width`/`Height` numbers.
            let b = unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(b) };
            let shown = w
                .get(onscreen)
                .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool));
            Some((
                num(w, number)? as u32,
                num(w, layer)? as i32,
                shown.unwrap_or(false),
                Rect {
                    x: num(&b, &keys[0])?,
                    y: num(&b, &keys[1])?,
                    w: num(&b, &keys[2])?,
                    h: num(&b, &keys[3])?,
                },
            ))
        })
        .collect()
}

fn track_on_main(
    app: &AppHandle,
    mtm: MainThreadMarker,
    channel: &'static str,
    rect: Option<Rect>,
) {
    TRACKED.with_borrow_mut(|t| t.retain(|x| x.channel != channel));
    let Some(rect) = rect else { return };
    let centre = Rect {
        x: rect.x + rect.w / 2.0,
        y: rect.y + rect.h / 2.0,
        w: 0.0,
        h: 0.0,
    };
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    // A menu or a system panel (another layer) is not followed.
    let Some((window, _, _, frame)) = window_list(options, 0)
        .into_iter()
        .find(|(_, layer, _, f)| *layer == 0 && screen_for_rect(&centre, &[*f]).is_some())
    else {
        return;
    };
    TRACKED.with_borrow_mut(|t| {
        t.push(Tracked {
            channel,
            rect,
            window,
            frame,
        })
    });
    if TRACK_TIMER.with_borrow(|t| t.is_none()) {
        let app = app.clone();
        let timer = main_timer(mtm, TRACK_SECONDS, move |_, timer| {
            if !track_tick(&app) {
                timer.invalidate();
                TRACK_TIMER.with_borrow_mut(|t| *t = None);
            }
        });
        TRACK_TIMER.with_borrow_mut(|t| *t = Some(timer));
    }
}

/// False when there is nothing left to follow.
fn track_tick(app: &AppHandle) -> bool {
    let up = OVERLAYS.with_borrow(|o| {
        o.as_ref()
            .is_some_and(|o| o.scenes.iter().any(|s| s.panel.isVisible()))
    });
    let mut moves = Vec::new();
    let left = TRACKED.with_borrow_mut(|tracked| {
        if !up {
            tracked.clear();
        }
        tracked.retain_mut(|t| {
            let now = window_list(CGWindowListOption::OptionIncludingWindow, t.window)
                .into_iter()
                .find(|(id, _, onscreen, _)| *id == t.window && *onscreen)
                .map(|(_, _, _, frame)| frame);
            let Some(to) = follow_window(&t.rect, &t.frame, now.as_ref()) else {
                return true;
            };
            moves.push(moved_payload(&t.rect, to.as_ref()));
            let (Some(rect), Some(frame)) = (to, now) else {
                return false;
            };
            (t.rect, t.frame) = (rect, frame);
            true
        });
        !tracked.is_empty()
    });
    for m in moves {
        let _ = app.emit(LAYOUT_EVENT, m);
    }
    left
}

fn rect_of(f: NSRect) -> Rect {
    Rect {
        x: f.origin.x,
        y: f.origin.y,
        w: f.size.width,
        h: f.size.height,
    }
}

fn ns_rect(r: &Rect) -> NSRect {
    NSRect::new(NSPoint::new(r.x, r.y), NSSize::new(r.w, r.h))
}

fn find_web_view(root: &NSView) -> Option<Retained<NSView>> {
    let wk = AnyClass::get(c"WKWebView")?;
    fn walk(v: &NSView, wk: &AnyClass) -> Option<Retained<NSView>> {
        if v.isKindOfClass(wk) {
            return Some(v.retain());
        }
        v.subviews().iter().find_map(|s| walk(&s, wk))
    }
    walk(root, wk)
}

/// The HUD needs `first_mouse`: its panel is never key, and wry's web view would otherwise drop the mouse-down
/// on the pill.
fn build_overlay(
    app: &AppHandle,
    mtm: MainThreadMarker,
    label: &str,
    view: &str,
    size: (f64, f64),
    level: isize,
    first_mouse: bool,
) -> Result<Overlay, String> {
    // These windows cannot ask for it; macOS calls a permission by another name from 27.3 on.
    let macos = crate::app::macos_version();
    let url = WebviewUrl::App(format!("atlas-overlay.html?view={view}&macos={macos}").into());
    let window = WebviewWindowBuilder::new(app, label, url)
        .title("Atlas")
        .inner_size(size.0, size.1)
        .visible(false)
        .focused(false)
        .decorations(false)
        .resizable(false)
        .shadow(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .accept_first_mouse(first_mouse)
        .build()
        .map_err(|e| format!("cannot create the {label} window: {e}"))?;
    let ns_window = window
        .ns_window()
        .map_err(|e| format!("no NSWindow for {label}: {e}"))?;
    // SAFETY: `ns_window` is the live NSWindow of the window just created; we are on the main thread.
    let old: &NSWindow = unsafe { &*(ns_window as *const NSWindow) };
    let root = old
        .contentView()
        .ok_or_else(|| format!("{label} has no content view"))?;
    let web = find_web_view(&root).ok_or_else(|| format!("{label} has no web view"))?;

    // See-through without Tauri's `macos-private-api`.
    let no = NSNumber::numberWithBool(false);
    let key = NSString::from_str("drawsBackground");
    // SAFETY: WKWebView's KVC key `drawsBackground` takes an NSNumber (the same call wry makes).
    unsafe {
        let _: () = msg_send![&*web, setValue: &*no, forKey: &*key];
    }

    let panel = OverlayPanel::new(
        mtm,
        ns_rect(&Rect {
            x: 0.0,
            y: 0.0,
            w: size.0,
            h: size.1,
        }),
    );
    panel.setFloatingPanel(true);
    // Must come after `setFloatingPanel`, which puts the level back to 3.
    panel.setLevel(level);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setHidesOnDeactivate(false);
    // Hiding Atlas must not hide what shows that it listens and works.
    panel.setCanHide(false);
    panel.setWorksWhenModal(true);
    panel.setIgnoresMouseEvents(true);

    let container = NSView::new(mtm);
    web.removeFromSuperview();
    web.setFrame(container.bounds());
    web.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    container.addSubview(&web);
    panel.setContentView(Some(&container));
    Ok(Overlay {
        panel,
        web,
        _tauri_window: window,
    })
}

/// Cocoa frames, and the primary height (the origin of the AX / Cocoa flip).
fn screens(mtm: MainThreadMarker) -> Option<(Vec<NSRect>, f64)> {
    let all: Vec<NSRect> = NSScreen::screens(mtm).iter().map(|s| s.frame()).collect();
    let primary_h = all.first()?.size.height;
    HUD.with_borrow_mut(|h| h.primary_h = Some((primary_h, Instant::now())));
    Some((all, primary_h))
}

fn primary_height(mtm: MainThreadMarker) -> Option<f64> {
    let cached = HUD.with_borrow(|h| h.primary_h);
    match cached {
        Some((height, at)) if at.elapsed() < PRIMARY_H_MAX_AGE => Some(height),
        _ => screens(mtm).map(|(_, height)| height),
    }
}

/// A display or the Dock changed.
fn screens_changed(app: &AppHandle, mtm: MainThreadMarker) {
    HUD.with_borrow_mut(|h| h.primary_h = None);
    let Some((cocoa, _)) = screens(mtm) else {
        return;
    };
    OVERLAYS.with_borrow(|o| {
        let Some(o) = o else { return };
        if HUD.with_borrow(|h| h.placed) {
            place_hud(mtm, &o.hud.panel);
        }
        for (i, scene) in o.scenes.iter().enumerate() {
            match cocoa.get(i) {
                Some(frame) if scene.panel.isVisible() => {
                    scene.panel.setFrame_display(*frame, true)
                }
                Some(_) => {}
                None => park(&scene.panel),
            }
        }
    });
    emit_layout(app, mtm);
}

/// Shows no window.
fn emit_layout(app: &AppHandle, mtm: MainThreadMarker) {
    if let Some(layout) = layout_now(mtm) {
        let _ = app.emit(LAYOUT_EVENT, layout_payload(&layout));
    }
}

fn install_screen_observer(app: &AppHandle) {
    if HUD.with_borrow(|h| h.screen_observer) {
        return;
    }
    let app = app.clone();
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        if let Some(mtm) = MainThreadMarker::new() {
            screens_changed(&app, mtm);
        }
    });
    // SAFETY: the block runs on the main queue (given below), the only thread that touches `HUD`; the centre keeps
    // the observer for the life of the process, so the returned token need not be held.
    let _token = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            Some(&NSOperationQueue::mainQueue()),
            &block,
        )
    };
    HUD.with_borrow_mut(|h| h.screen_observer = true);
}

/// `mainScreen` (the one with keyboard focus), else 0.
fn main_screen_index(mtm: MainThreadMarker, cocoa: &[NSRect]) -> usize {
    NSScreen::mainScreen(mtm)
        .and_then(|m| {
            let f = rect_of(m.frame());
            cocoa.iter().position(|c| rect_of(*c) == f)
        })
        .unwrap_or(0)
}

/// AX coordinates. Until the page has reported the pill's rect, the box stays at the bottom centre.
fn hud_box(usable: &Rect) -> Rect {
    HUD.with_borrow(|h| match &h.pill {
        Some(pill) => hud_frame_at(usable, HUD_SIZE, pill, h.spot),
        None => hud_frame(usable, HUD_SIZE),
    })
}

fn place_hud(mtm: MainThreadMarker, panel: &OverlayPanel) {
    // The window server is moving the panel: setting its frame now would fight the person's hand.
    if HUD.with_borrow(|h| h.dragging) {
        return;
    }
    let Some((cocoa, primary_h)) = screens(mtm) else {
        return;
    };
    let ax: Vec<Rect> = cocoa
        .iter()
        .map(|f| flip_y(&rect_of(*f), primary_h))
        .collect();
    // A parked pill stays on its screen; otherwise the HUD follows the focused app.
    let main = main_screen_index(mtm, &cocoa);
    let idx = if HUD.with_borrow(|h| h.spot.is_some() && h.placed) {
        pill_on_screen(panel, primary_h).map_or(main, |p| hud_screen(&p, &ax, main))
    } else {
        main
    };
    let Some(screen) = NSScreen::screens(mtm).iter().nth(idx) else {
        return;
    };
    let usable = flip_y(&rect_of(screen.visibleFrame()), primary_h);
    let frame = flip_y(&hud_box(&usable), primary_h);
    panel.setFrame_display(ns_rect(&frame), true);
    HUD.with_borrow_mut(|h| h.placed = true);
}

/// AX coordinates.
fn pill_on_screen(panel: &OverlayPanel, primary_h: f64) -> Option<Rect> {
    let pill = HUD.with_borrow(|h| h.pill)?;
    let frame = flip_y(&rect_of(panel.frame()), primary_h);
    Some(Rect {
        x: frame.x + pill.x,
        y: frame.y + pill.y,
        w: pill.w,
        h: pill.h,
    })
}

/// The pill takes the mouse only after the pointer rested on it, so a sweep never swallows a click meant for the
/// app beneath. Silent: it runs 30 times a second.
fn hover_tick(mtm: MainThreadMarker) {
    // A button down is a click or drag under way: switching now would cut it off or catch a drop.
    if NSEvent::pressedMouseButtons() != 0 {
        return;
    }
    let Some(primary_h) = primary_height(mtm) else {
        return;
    };
    OVERLAYS.with_borrow(|o| {
        let Some(o) = o else { return };
        let panel = &o.hud.panel;
        let pill = pill_on_screen(panel, primary_h);
        let at = NSEvent::mouseLocation();
        let inside = !hud_ignores_mouse(HudMode::Passive, pill.as_ref(), (at.x, primary_h - at.y));
        let (ticks, catch) = hover_dwell(HUD.with_borrow(|h| h.hover_ticks), inside);
        HUD.with_borrow_mut(|h| h.hover_ticks = ticks);
        if panel.ignoresMouseEvents() == catch {
            panel.setIgnoresMouseEvents(!catch);
        }
    });
}

/// `tick` must not panic: release builds are `panic = "abort"`, where `catch_unwind` does nothing.
fn main_timer(
    mtm: MainThreadMarker,
    seconds: f64,
    tick: impl Fn(MainThreadMarker, &NSTimer) + 'static,
) -> Retained<NSTimer> {
    let block = RcBlock::new(move |t: NonNull<NSTimer>| {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: the timer is live for the duration of its own block.
            tick(mtm, unsafe { t.as_ref() });
        }));
    });
    // SAFETY: `mtm` proves this is the main thread, so the timer is on the main run loop and the block (which holds
    // the marker and touches only main-thread state) runs there; the timer copies the block.
    let timer =
        unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(seconds, true, &block) };
    timer.setTolerance(TICK_TOLERANCE);
    timer
}

fn start_hover(mtm: MainThreadMarker) {
    if HUD.with_borrow(|h| h.hover.is_some()) {
        return;
    }
    let timer = main_timer(mtm, TICK_SECONDS, |mtm, _| hover_tick(mtm));
    HUD.with_borrow_mut(|h| {
        h.hover_ticks = 0;
        h.hover = Some(timer);
    });
}

fn stop_hover() {
    if let Some(t) = HUD.with_borrow_mut(|h| {
        h.hover_ticks = 0;
        h.hover.take()
    }) {
        t.invalidate();
    }
}

fn is_hud_down(ev: &NSEvent, mtm: MainThreadMarker) -> bool {
    ev.r#type() == NSEventType::LeftMouseDown
        && ev
            .window(mtm)
            .is_some_and(|w| Retained::as_ptr(&w) as usize == HUD.with_borrow(|h| h.panel_id))
}

/// Seconds since boot, the clock of `NSEvent.timestamp`.
fn system_uptime() -> f64 {
    // SAFETY: `+[NSProcessInfo processInfo]` returns the shared instance, and `systemUptime` takes no arguments and
    // returns an `NSTimeInterval` (a double).
    unsafe {
        let info: Retained<AnyObject> = msg_send![class!(NSProcessInfo), processInfo];
        msg_send![&*info, systemUptime]
    }
}

/// The page's message can arrive after other events, so HUD mouse-downs are recorded.
fn install_down_monitor() {
    if HUD.with_borrow(|h| h.monitor.is_some()) {
        return;
    }
    let block = RcBlock::new(|e: NonNull<NSEvent>| -> *mut NSEvent {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Some(mtm) = MainThreadMarker::new() {
                // SAFETY: AppKit hands a live event to the handler.
                let ev = unsafe { e.as_ref() };
                if ev.r#type() == NSEventType::LeftMouseUp {
                    HUD.with_borrow_mut(|h| h.last_down = None);
                } else if is_hud_down(ev, mtm) {
                    HUD.with_borrow_mut(|h| h.last_down = Some(ev.retain()));
                }
            }
        }));
        e.as_ptr()
    });
    // SAFETY: the handler returns the event it was given, which is a valid return.
    let monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(
            NSEventMask::LeftMouseDown | NSEventMask::LeftMouseUp,
            &block,
        )
    };
    HUD.with_borrow_mut(|h| h.monitor = monitor);
}

/// Only a fresh left mouse-down on the HUD starts a drag, so a stray IPC call can never move the pill.
fn drag_event(mtm: MainThreadMarker) -> Option<Retained<NSEvent>> {
    let recorded = HUD.with_borrow_mut(|h| h.last_down.take());
    NSApplication::sharedApplication(mtm)
        .currentEvent()
        .filter(|e| is_hud_down(e, mtm))
        .or_else(|| {
            recorded.filter(|e| {
                NSEvent::pressedMouseButtons() & 1 != 0
                    && system_uptime() - e.timestamp() <= DRAG_DOWN_MAX_AGE
            })
        })
}

fn drag_on_main(app: &AppHandle, mtm: MainThreadMarker) {
    if HUD.with_borrow(|h| h.dragging) {
        return;
    }
    let Some(event) = drag_event(mtm) else {
        let seen = NSApplication::sharedApplication(mtm)
            .currentEvent()
            .map_or_else(|| "none".to_string(), |e| e.r#type().0.to_string());
        crate::atlas::logfile::line(&format!("[atlas-overlay] hud drag refused ({seen})"));
        return;
    };
    // Cloned out of the borrow: the drag may run the run loop, and what runs there may reach for `OVERLAYS`.
    let Some(panel) = OVERLAYS.with_borrow(|o| o.as_ref().map(|o| o.hud.panel.clone())) else {
        return;
    };
    let at = panel.frame().origin;
    HUD.with_borrow_mut(|h| {
        h.dragging = true;
        h.drag_from = Some((at.x, at.y));
    });
    crate::atlas::logfile::line("[atlas-overlay] hud drag started");
    panel.performWindowDragWithEvent(&event);
    if !HUD.with_borrow(|h| h.dragging) {
        return;
    }
    // `performWindowDragWithEvent` returns at once and may send no mouse-up: watch for the button to be up.
    let app = app.clone();
    let watch = main_timer(mtm, TICK_SECONDS, move |mtm, timer| {
        if NSEvent::pressedMouseButtons() & 1 == 0 {
            timer.invalidate();
            HUD.with_borrow_mut(|h| h.drag_watch = None);
            finish_drag(mtm);
            // A notice that sits by the pill goes with it.
            emit_layout(&app, mtm);
        }
    });
    HUD.with_borrow_mut(|h| h.drag_watch = Some(watch));
}

/// Re-placing pulls a pill dropped half off a screen back on it.
fn finish_drag(mtm: MainThreadMarker) {
    let from = HUD.with_borrow_mut(|h| {
        h.dragging = false;
        h.drag_from.take()
    });
    // A plain click, or half of a double click, parks nothing.
    let unmoved = OVERLAYS.with_borrow(|o| {
        o.as_ref().is_some_and(|o| {
            let now = o.hud.panel.frame().origin;
            from == Some((now.x, now.y))
        })
    });
    if unmoved {
        return;
    }
    save_dropped_spot(mtm);
    let panel = OVERLAYS.with_borrow(|o| o.as_ref().map(|o| o.hud.panel.clone()));
    if let Some(panel) = panel {
        place_hud(mtm, &panel);
    }
}

/// A pill dropped off every screen keeps its old spot.
fn save_dropped_spot(mtm: MainThreadMarker) {
    let Some((cocoa, primary_h)) = screens(mtm) else {
        return;
    };
    let pill = OVERLAYS.with_borrow(|o| {
        o.as_ref()
            .and_then(|o| pill_on_screen(&o.hud.panel, primary_h))
    });
    let Some(pill) = pill else {
        crate::atlas::logfile::line("[atlas-overlay] hud drag ended with no pill rect");
        return;
    };
    let ax: Vec<Rect> = cocoa
        .iter()
        .map(|f| flip_y(&rect_of(*f), primary_h))
        .collect();
    let centre = Rect {
        x: pill.x + pill.w / 2.0,
        y: pill.y + pill.h / 2.0,
        w: 0.0,
        h: 0.0,
    };
    let Some(screen) =
        screen_for_rect(&centre, &ax).and_then(|i| NSScreen::screens(mtm).iter().nth(i))
    else {
        crate::atlas::logfile::line("[atlas-overlay] hud drag ended off screen");
        return;
    };
    let usable = flip_y(&rect_of(screen.visibleFrame()), primary_h);
    let Some(spot) = spot_from(&usable, &pill) else {
        crate::atlas::logfile::line("[atlas-overlay] hud drag ended with no spot");
        return;
    };
    crate::atlas::logfile::line(&format!(
        "[atlas-overlay] hud spot saved fx={:.3} fy={:.3}",
        spot.fx, spot.fy
    ));
    let dir = HUD.with_borrow_mut(|h| {
        h.spot = Some(spot);
        h.dir.clone()
    });
    if let Some(dir) = dir {
        if let Err(e) = save_hud_spot(&dir, &spot) {
            crate::atlas::logfile::line(&format!("[atlas-overlay] cannot save the HUD spot: {e}"));
        }
    }
}

fn reset_on_main(app: &AppHandle, mtm: MainThreadMarker) {
    let dir = HUD.with_borrow_mut(|h| {
        h.spot = None;
        h.dir.clone()
    });
    if let Some(dir) = dir {
        if let Err(e) = clear_hud_spot(&dir) {
            crate::atlas::logfile::line(&format!(
                "[atlas-overlay] cannot delete the HUD spot: {e}"
            ));
        }
    }
    OVERLAYS.with_borrow(|o| {
        if let Some(o) = o {
            place_hud(mtm, &o.hud.panel);
        }
    });
    emit_layout(app, mtm);
}

/// A parked box depends on where the pill is inside it, so a changed rect re-places it.
fn pill_on_main(mtm: MainThreadMarker, rect: Rect) {
    let (changed, moved) = HUD.with_borrow_mut(|h| {
        let changed = h.pill != Some(rect);
        h.pill = Some(rect);
        (changed, h.spot.is_some())
    });
    if changed && moved {
        OVERLAYS.with_borrow(|o| {
            if let Some(o) = o {
                place_hud(mtm, &o.hud.panel);
            }
        });
    }
}

fn set_hud(mtm: MainThreadMarker, mode: HudMode) {
    OVERLAYS.with_borrow(|o| {
        let Some(o) = o else { return };
        let hud = &o.hud;
        let was_key = hud.panel.isKeyWindow();
        // The hover catch owns the mouse state: a repeated Passive must not reset it (button may be down).
        let hovering = HUD.with_borrow(|h| h.hover.is_some());
        if mode == HudMode::Passive {
            start_hover(mtm);
        } else {
            stop_hover();
        }
        hud.panel.may_become_key(hud_may_become_key(mode));
        if !(mode == HudMode::Passive && hovering) {
            hud.panel
                .setIgnoresMouseEvents(hud_ignores_mouse(mode, None, (0.0, 0.0)));
        }
        match mode {
            HudMode::Hidden | HudMode::Passive => {
                if mode == HudMode::Passive {
                    place_hud(mtm, &hud.panel);
                }
                hud.panel
                    .setAlphaValue(if mode == HudMode::Passive { 1.0 } else { 0.0 });
                if was_key {
                    // Ordering out gives the key window back to the app the person was in.
                    hud.panel.orderOut(None);
                }
                hud.panel.orderFrontRegardless();
            }
            HudMode::Interactive => {
                place_hud(mtm, &hud.panel);
                hud.panel.setAlphaValue(1.0);
                hud.panel.makeKeyAndOrderFront(None);
                hud.panel.makeFirstResponder(Some(&hud.web));
            }
        }
    });
}

/// Returns the screen holding `rect` (AX coordinates).
fn place_outline(rect: &Rect, mtm: MainThreadMarker) -> Option<Rect> {
    let (cocoa, primary_h) = screens(mtm)?;
    let ax: Vec<Rect> = cocoa
        .iter()
        .map(|f| flip_y(&rect_of(*f), primary_h))
        .collect();
    let idx = screen_for_rect(rect, &ax)?;
    OVERLAYS.with_borrow(|o| {
        let o = o.as_ref()?;
        o.outline.panel.setFrame_display(cocoa[idx], true);
        o.outline.panel.setIgnoresMouseEvents(true);
        o.outline.panel.setAlphaValue(1.0);
        o.outline.panel.orderFrontRegardless();
        Some(ax[idx])
    })
}

fn hide_outline() {
    OVERLAYS.with_borrow(|o| {
        if let Some(o) = o {
            park(&o.outline.panel);
        }
    });
}

fn build_scene(app: &AppHandle, mtm: MainThreadMarker, idx: usize) -> Result<Overlay, String> {
    let _ = SCENES_APP.set(app.clone());
    build_overlay(
        app,
        mtm,
        &format!("{SCENE_LABEL_PREFIX}{idx}"),
        &format!("scene&idx={idx}"),
        (400.0, 300.0),
        SCENE_WINDOW_LEVEL,
        false,
    )
}

/// For a thread that has no app handle.
static SCENES_APP: OnceLock<AppHandle> = OnceLock::new();

/// Waits a moment for the main thread.
fn scenes_in_captures(shown: bool) {
    let Some(app) = SCENES_APP.get() else {
        return;
    };
    let (tx, rx) = sync_channel(1);
    let queued = app.run_on_main_thread(move || {
        OVERLAYS.with_borrow(|o| {
            for scene in o.iter().flat_map(|o| &o.scenes) {
                scene.panel.setSharingType(if shown {
                    NSWindowSharingType::ReadOnly
                } else {
                    NSWindowSharingType::None
                });
            }
        });
        let _ = tx.send(());
    });
    if queued.is_ok() {
        let _ = rx.recv_timeout(Duration::from_millis(250));
    }
}

/// Keeps the AI cursor, cards and ink out of a picture taken for the user. Recordings and the planner's
/// screenshot show them.
pub(super) fn without_scenes<T>(take: impl FnOnce() -> T) -> T {
    scenes_in_captures(false);
    let taken = take();
    scenes_in_captures(true);
    taken
}

fn activate_on_main(app: &AppHandle, mtm: MainThreadMarker) {
    if OVERLAYS.with_borrow(|o| o.is_some()) {
        set_hud(mtm, HudMode::Hidden);
        return;
    }
    let built = build_overlay(
        app,
        mtm,
        HUD_LABEL,
        "hud",
        HUD_SIZE,
        STATUS_WINDOW_LEVEL,
        true,
    )
    .and_then(|hud| {
        build_overlay(
            app,
            mtm,
            HIGHLIGHT_LABEL,
            "highlight",
            (400.0, 300.0),
            STATUS_WINDOW_LEVEL,
            false,
        )
        .map(|outline| (hud, outline))
    });
    match built {
        Ok((hud, outline)) => {
            // Built now, hidden, so their pages have loaded long before the first event.
            let n = screens(mtm).map_or(1, |(all, _)| all.len());
            let mut scenes = Vec::new();
            for i in 0..n {
                match build_scene(app, mtm, i) {
                    Ok(s) => scenes.push(s),
                    Err(e) => crate::atlas::logfile::line(&format!("[atlas-overlay] {e}")),
                }
            }
            let dir = app.path().app_data_dir().ok();
            let spot = dir.as_deref().and_then(load_hud_spot);
            HUD.with_borrow_mut(|h| {
                h.panel_id = Retained::as_ptr(&hud.panel) as usize;
                h.dir = dir;
                h.spot = spot;
            });
            install_down_monitor();
            install_screen_observer(app);
            OVERLAYS.with_borrow_mut(|o| {
                *o = Some(Windows {
                    hud,
                    outline,
                    scenes,
                })
            });
            set_hud(mtm, HudMode::Hidden);
        }
        Err(e) => crate::atlas::logfile::line(&format!("[atlas-overlay] {e}")),
    }
}

/// Reframed on every call, so a changed display is followed. A window of a gone display is kept for reuse.
fn place_scenes(app: &AppHandle, mtm: MainThreadMarker, shown: u64) -> Option<SceneLayout> {
    let (cocoa, _) = screens(mtm)?;
    let have = OVERLAYS.with_borrow(|o| o.as_ref().map(|o| o.scenes.len()))?;
    let mut fresh = Vec::new();
    for i in have..cocoa.len() {
        match build_scene(app, mtm, i) {
            Ok(s) => fresh.push(s),
            Err(e) => {
                crate::atlas::logfile::line(&format!("[atlas-overlay] {e}"));
                break;
            }
        }
    }
    OVERLAYS.with_borrow_mut(|o| {
        let o = o.as_mut()?;
        o.scenes.extend(fresh);
        for (i, scene) in o.scenes.iter().enumerate() {
            match cocoa.get(i) {
                Some(frame) => {
                    scene.panel.setFrame_display(*frame, true);
                    scene.panel.setIgnoresMouseEvents(true);
                    scene.panel.setAlphaValue(1.0);
                    scene.panel.orderFrontRegardless();
                }
                None => park(&scene.panel),
            }
        }
        Some(())
    })?;
    Some(SceneLayout {
        shown,
        ..layout_now(mtm)?
    })
}

/// `None` when the overlay was never built.
fn layout_now(mtm: MainThreadMarker) -> Option<SceneLayout> {
    let (cocoa, primary_h) = screens(mtm)?;
    let have = OVERLAYS.with_borrow(|o| o.as_ref().map(|o| o.scenes.len()))?;
    let ax: Vec<Rect> = cocoa
        .iter()
        .map(|f| flip_y(&rect_of(*f), primary_h))
        .collect();
    let areas: Vec<Rect> = NSScreen::screens(mtm)
        .iter()
        .zip(&ax)
        .map(|(s, frame)| {
            let i = s.safeAreaInsets();
            let visible = flip_y(&rect_of(s.visibleFrame()), primary_h);
            usable_area(frame, &visible, (i.top, i.left, i.bottom, i.right))
        })
        .collect();
    // The pill's own rect, not the HUD box, which is mostly empty and may be far from a moved pill.
    let main = main_screen_index(mtm, &cocoa);
    let pill = OVERLAYS
        .with_borrow(|o| {
            o.as_ref()
                .and_then(|o| pill_on_screen(&o.hud.panel, primary_h))
        })
        .map(|rect| (hud_screen(&rect, &ax, main), rect));
    // A speech bubble with no AI cursor yet appears next to the real pointer.
    let at = NSEvent::mouseLocation();
    let pointer = Some((at.x, primary_h - at.y)).filter(|(x, y)| x.is_finite() && y.is_finite());
    // A display whose window failed to build is left out.
    let n = ax.len().min(have);
    let layout = SceneLayout {
        screens: ax[..n].to_vec(),
        areas: areas[..n.min(areas.len())].to_vec(),
        shown: 0,
        pill: pill.filter(|(i, _)| *i < n),
        pointer,
    };
    if let Ok(mut last) = LAST_LAYOUT.lock() {
        *last = Some(layout.clone());
    }
    Some(layout)
}

fn hide_scene(idx: usize) {
    OVERLAYS.with_borrow(|o| {
        if let Some(scene) = o.as_ref().and_then(|o| o.scenes.get(idx)) {
            park(&scene.panel);
        }
    });
}

fn deactivate_on_main(app: &AppHandle) {
    stop_hover();
    TRACKED.with_borrow_mut(Vec::clear);
    // A drag cannot outlive the window.
    if let Some(t) = HUD.with_borrow_mut(|h| {
        h.dragging = false;
        h.drag_watch.take()
    }) {
        t.invalidate();
    }
    OVERLAYS.with_borrow(|o| {
        if let Some(o) = o {
            o.hud.panel.may_become_key(false);
            o.hud.panel.orderOut(None);
            park(&o.outline.panel);
            for scene in &o.scenes {
                park(&scene.panel);
            }
        }
    });
    // Also when the windows were away already: the pages ask for the status then, and it may have changed.
    let _ = app.emit(LAYOUT_EVENT, reset_payload());
}

/// Callable from any thread; AppKit work runs on the main one.
pub struct MacOverlay {
    app: AppHandle,
    /// So the backstop only hides the outline it was started for.
    generation: Arc<AtomicU64>,
    /// A page hides by show number, so a request that crosses a newer show does nothing.
    shows: Arc<AtomicU64>,
    last_state: LastState,
}

impl MacOverlay {
    pub fn new(app: AppHandle) -> MacOverlay {
        MacOverlay {
            app,
            generation: Arc::new(AtomicU64::new(0)),
            shows: Arc::new(AtomicU64::new(0)),
            last_state: LastState::default(),
        }
    }

    /// Never waits.
    fn post(&self, f: impl FnOnce(MainThreadMarker) + Send + 'static) {
        if let Some(mtm) = MainThreadMarker::new() {
            f(mtm);
        } else if let Err(e) = self.app.run_on_main_thread(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                f(mtm);
            }
        }) {
            crate::atlas::logfile::line(&format!(
                "[atlas-overlay] cannot reach the main thread: {e}"
            ));
        }
    }
}

impl OverlayHost for MacOverlay {
    fn activate(&self) {
        let app = self.app.clone();
        self.post(move |mtm| {
            activate_on_main(&app, mtm);
            let _ = layout_now(mtm);
        });
    }

    fn deactivate(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.last_state.forget();
        let app = self.app.clone();
        self.post(move |_| deactivate_on_main(&app));
    }

    fn hud(&self, mode: HudMode) {
        self.post(move |mtm| set_hud(mtm, mode));
    }

    fn highlight(&self, rect: &Rect) -> Option<Rect> {
        let rect = *rect;
        // Counted before it is put up, so a request to hide the one before cannot hide this one.
        let mine = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let placed = if let Some(mtm) = MainThreadMarker::new() {
            place_outline(&rect, mtm)
        } else {
            // Bounded wait: a busy main thread, or one joining this thread at exit, only costs one outline.
            let (tx, rx) = sync_channel(1);
            self.post(move |mtm| {
                let _ = tx.send(place_outline(&rect, mtm));
            });
            rx.recv_timeout(Duration::from_millis(250)).ok().flatten()
        };
        let Some(screen) = placed else {
            // An outline still up is of an earlier target.
            self.highlight_hide();
            return None;
        };
        let (generation, app) = (self.generation.clone(), self.app.clone());
        let spawned = std::thread::Builder::new()
            .name("atlas-outline-backstop".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(HIGHLIGHT_BACKSTOP_MS));
                if generation.load(Ordering::SeqCst) == mine {
                    let _ = app.run_on_main_thread(hide_outline);
                }
            });
        if let Err(e) = spawned {
            crate::atlas::logfile::line(&format!(
                "[atlas-overlay] cannot start the outline backstop: {e}"
            ));
        }
        Some(screen)
    }

    fn highlight_hide(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.post(|_| hide_outline());
    }

    fn highlight_shown(&self) -> Option<u64> {
        Some(self.generation.load(Ordering::SeqCst))
    }

    fn highlight_hide_shown(&self, shown: u64) {
        let generation = self.generation.clone();
        self.post(move |_| {
            if generation.load(Ordering::SeqCst) == shown {
                hide_outline();
            }
        });
    }

    fn scenes(&self) -> Option<SceneLayout> {
        let app = self.app.clone();
        // Counted before they are shown, so a request to hide that is already on its way does nothing.
        let shown = self.shows.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(mtm) = MainThreadMarker::new() {
            place_scenes(&app, mtm, shown)
        } else {
            // Bounded wait as in `highlight`; on timeout the event goes out with the last known layout.
            let (tx, rx) = sync_channel(1);
            self.post(move |mtm| {
                let _ = tx.send(place_scenes(&app, mtm, shown));
            });
            rx.recv_timeout(Duration::from_millis(250))
                .unwrap_or_else(|_| {
                    let last = LAST_LAYOUT.lock().ok()?.clone()?;
                    Some(SceneLayout { shown, ..last })
                })
        }
    }

    /// Only from the main thread.
    fn scene_layout(&self) -> Option<SceneLayout> {
        let layout = layout_now(MainThreadMarker::new()?)?;
        Some(SceneLayout {
            shown: self.shows.load(Ordering::SeqCst),
            ..layout
        })
    }

    fn last_state(&self) -> Option<&LastState> {
        Some(&self.last_state)
    }

    fn scene_hide(&self, idx: usize) {
        self.post(move |_| hide_scene(idx));
    }

    fn scene_hide_shown(&self, idx: usize, shown: u64) {
        let shows = self.shows.clone();
        self.post(move |_| {
            if shows.load(Ordering::SeqCst) == shown {
                hide_scene(idx);
            }
        });
    }

    fn track(&self, channel: &'static str, rect: Option<Rect>) {
        let app = self.app.clone();
        self.post(move |mtm| track_on_main(&app, mtm, channel, rect));
    }

    fn hud_drag(&self) {
        let app = self.app.clone();
        self.post(move |mtm| drag_on_main(&app, mtm));
    }

    fn hud_reset(&self) {
        let app = self.app.clone();
        self.post(move |mtm| reset_on_main(&app, mtm));
    }

    fn hud_pill(&self, rect: &Rect) {
        let rect = *rect;
        self.post(move |mtm| pill_on_main(mtm, rect));
    }
}
