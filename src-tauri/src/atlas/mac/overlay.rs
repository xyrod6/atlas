//! The native windows of Atlas's on-screen presence: the HUD pill and the target outline. Nothing
//! here is unit-tested (it needs a display); the geometry and the decisions are in `atlas::overlay`, and the
//! end-to-end run is the test.
//!
//! # Why a panel
//! Atlas is used while the person looks at another app, so these windows must never take that app's focus.
//! A plain Tauri/tao window activates its app when it is clicked or keyed, which would bring Atlas in front.
//! An `NSPanel` with `NSWindowStyleMaskNonactivatingPanel` can be clicked and can become key without activating
//! its app. Tauri cannot create panels, so each overlay is built in two steps:
//! 1. a normal Tauri `WebviewWindow` (hidden) is created so that wry builds the `WKWebView` with Tauri's IPC;
//! 2. the `WKWebView` is moved into our own `OverlayPanel` (an `NSPanel` subclass). The Tauri window stays
//!    alive, hidden and never closed (closing it would tear the webview's IPC handlers down).
//!
//! # The windows
//! Both: borderless, non-opaque, clear background, no shadow, level `NSStatusWindowLevel`, on every space and
//! over full-screen apps (`CanJoinAllSpaces | Stationary | IgnoresCycle | FullScreenAuxiliary`), not hidden when
//! Atlas deactivates, and ignoring the mouse. The `WKWebView` draws no background (`drawsBackground = NO`, the
//! KVC key wry itself uses for transparent windows; this build does not enable Tauri's `macos-private-api`).
//! - HUD: a fixed box (`HUD_SIZE`) at the bottom centre of the screen `NSScreen.mainScreen` names (the screen
//!   of the window with keyboard focus, i.e. the focused app). `Hidden` is alpha 0 and ignoring the mouse but
//!   still ordered in, so the page keeps running (a window that is ordered out is throttled by WebKit and the
//!   pill has to react to events by itself). `Passive` is alpha 1, ignoring the mouse. `Interactive` takes the
//!   mouse and may become key: `canBecomeKeyWindow` is true only then, so the panel is never key while no
//!   confirm sheet is up. Leaving `Interactive` orders the panel out and back in, which gives the key window
//!   back to the app the person was in.
//!   The pill can be moved. `HudState` keeps the pill's rect inside the box (reported by the page),
//!   the saved `HudSpot` (`atlas-hud.json` in the app data dir) and `place_hud` uses `hud_frame_at`. While the HUD
//!   is `Passive` the box is click-through except over the pill: a 30 Hz main-thread timer reads the pointer and
//!   flips `ignoresMouseEvents` (it never makes the panel key and never activates Atlas, and it does nothing while
//!   a mouse button is down, so a click or a drag under way is never interrupted). The pill catches the mouse only
//!   after the pointer rested on it for a few ticks (`hover_dwell`), so a pointer sweeping across never swallows a
//!   click meant for the app beneath. The HUD's web view accepts the first mouse (`accept_first_mouse`): the panel
//!   is never key, and without it WebKit drops the very click that would start a drag. The page reports a left
//!   mouse-down on the pill (`hud_drag`); the panel then hands the drag to the window server
//!   (`performWindowDragWithEvent`). That call returns at once and may send no mouse-up, so the end of the drag is
//!   found by a second short-lived timer that waits for the left button to be up (`NSEvent.pressedMouseButtons`),
//!   then saves the spot and re-places the box (which pulls a half-off-screen pill back). The event for the call is
//!   `NSApp.currentEvent` when that is still the mouse-down on the HUD, else the last HUD mouse-down a local event
//!   monitor recorded (the page's message can arrive after the pointer already produced another event), if it is
//!   under `DRAG_DOWN_MAX_AGE` old and not followed by a mouse-up.
//!   Once a spot is saved the box follows the pill to the screen it is on (`hud_screen`) and uses that screen's usable
//!   area; `mainScreen` is only for the first placement, with no spot.
//! - Outline: covers the whole screen holding the target, ignores the mouse always, is ordered in only while
//!   an outline is drawn, and has a 3 s backstop in case the frontend never asks to hide it. A hidden outline is
//!   shrunk to 1x1 (`park`) so its web view drops its backing stores.
//! - Being told where things went: the pages place everything by the layout that comes with an event. When it changes
//!   with no event (the displays, the Dock, the pill, the window behind a confirmation or an answer) they get a
//!   `atlas-layout` event, and one that says `reset` when Atlas is turned off (`screens_changed`, `track_tick`).
//!   A page asks for its window to be hidden by the number of the show it is done with, so a request that crosses a
//!   newer show does nothing.
//! - Scenes (the AI cursor, answer cards and ink): one full-screen panel per display, built when Atlas
//!   starts (a display plugged in later gets its panel on the next scene event) and reframed to its display on
//!   every scene event, so a rearranged or resized display is followed. A panel is built like the outline (always
//!   click-through, never key) but one level above the other two (`SCENE_WINDOW_LEVEL`) so the cursor is over the
//!   pill and the outline, and below the screensaver and the Dock's drag layer, which keeps drag and drop working.
//!   A panel is ordered in by the scene event that needs it and out again when its page says it is empty
//!   (`scene_hide`). A hidden panel is shrunk to 1x1 (`park`) so its web view drops its backing stores.
//!   A screen recording shows them, like the pill, so that the drawings are in a video. The planner's
//!   screenshot shows them too (`capture`). Only for the picture that Atlas takes for the user are they
//!   out of every capture (`without_scenes`). The page of panel `i` is `atlas-overlay.html?view=scene&idx=i`;
//!   every panel hears every event and the backend's payload tells it which display is `i`
//!   (`overlay::scene_payload`).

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

/// `NSStatusWindowLevel`: above normal windows, the Dock and full-screen apps' content.
const STATUS_WINDOW_LEVEL: isize = 25;

/// One above the HUD and the outline, so the AI cursor is drawn over them. Still far below the screensaver level,
/// which would break drag and drop for the person.
const SCENE_WINDOW_LEVEL: isize = STATUS_WINDOW_LEVEL + 1;

/// The tick of the hover catch and of the drag watch: 30 Hz, with the slack the system needs to coalesce wake-ups.
const TICK_SECONDS: f64 = 1.0 / 30.0;
const TICK_TOLERANCE: f64 = 0.01;

/// How often the window behind a confirmation or an answer is looked up while one is on screen.
const TRACK_SECONDS: f64 = 0.25;

/// The last layout worked out, for an event that finds the main thread busy: a question placed by where things were a
/// moment ago is better than a question nobody sees.
static LAST_LAYOUT: Mutex<Option<SceneLayout>> = Mutex::new(None);

/// How long the primary screen's height is trusted before it is read again (a screen change refreshes it at once).
const PRIMARY_H_MAX_AGE: Duration = Duration::from_secs(1);

/// A recorded HUD mouse-down older than this (seconds) is not the press that the page is reporting.
const DRAG_DOWN_MAX_AGE: f64 = 0.5;

const HUD_LABEL: &str = "atlas-hud";
const HIGHLIGHT_LABEL: &str = "atlas-highlight";
/// Scene windows are `atlas-scene-0`, `atlas-scene-1`, ...; the capability (`atlas-overlay.json`) matches the glob.
const SCENE_LABEL_PREFIX: &str = "atlas-scene-";

define_class!(
    // SAFETY: NSPanel has no subclassing requirements beyond its designated initialiser, which `new` calls.
    // The class adds one ivar and overrides two predicates; it does not implement `Drop`.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "AtlasOverlayPanel"]
    #[ivars = Cell<bool>]
    struct OverlayPanel;

    impl OverlayPanel {
        /// A borderless panel cannot become key by default; the HUD may, but only while a confirm sheet is up.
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

/// Hide a panel that is not drawn and shrink it to 1x1. An ordered-out `WKWebView` keeps its full-size layer backing
/// stores (measured: 60-90 MB per full-screen panel, 242 MB after use), and shrinking the panel frees them. Every
/// show sets the real frame before ordering the panel in (`place_outline`, `place_scenes`). Not for the HUD: it stays
/// ordered in at alpha 0 by design.
fn park(panel: &OverlayPanel) {
    panel.orderOut(None);
    panel.setFrame_display(
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0)),
        false,
    );
}

/// One overlay: its panel, the web view that lives in it, and the (hidden, never closed) Tauri window that owns
/// the web view's IPC.
struct Overlay {
    panel: Retained<OverlayPanel>,
    web: Retained<NSView>,
    _tauri_window: WebviewWindow,
}

struct Windows {
    hud: Overlay,
    outline: Overlay,
    /// One per display, in `NSScreen.screens` order (index 0 = the primary display).
    scenes: Vec<Overlay>,
}

/// What the movable pill needs between calls (main thread only, like `OVERLAYS`).
#[derive(Default)]
struct HudState {
    /// The pill inside the HUD box (box coordinates), as the page last reported it.
    pill: Option<Rect>,
    /// Where the person parked the pill; `None` = bottom centre.
    spot: Option<HudSpot>,
    /// The app data dir, where the spot is saved.
    dir: Option<PathBuf>,
    /// A window-server drag is under way: the panel is not re-placed meanwhile.
    dragging: bool,
    /// The panel's origin (Cocoa) when the drag began, to tell a drag from a click.
    drag_from: Option<(f64, f64)>,
    /// The address of the HUD panel, to recognise its mouse-downs in the event monitor.
    panel_id: usize,
    /// The last left mouse-down on the HUD panel, consumed by `drag_on_main`; cleared by the next left mouse-up.
    last_down: Option<Retained<NSEvent>>,
    hover: Option<Retained<NSTimer>>,
    /// Consecutive hover ticks the pointer has been inside the pill (`hover_dwell`).
    hover_ticks: u8,
    drag_watch: Option<Retained<NSTimer>>,
    monitor: Option<Retained<AnyObject>>,
    /// The panel has been given a frame by `place_hud`: before that, its frame says nothing about where the pill is.
    placed: bool,
    /// The primary screen's height and when it was read; the hover tick must not ask AppKit 30 times a second.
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

/// A rect something on screen is anchored to, and the window it is in (AX coordinates, as the window server's are).
struct Tracked {
    channel: &'static str,
    rect: Rect,
    window: u32,
    frame: Rect,
}

/// The windows of `options` as (id, layer, on screen, frame), front to back.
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
    // The frontmost ordinary window there. A menu or a system panel (another layer) is not followed.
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

/// Tell the pages about every followed window that moved or went away. False when there is nothing left to follow.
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

/// The first view of the tree under `root` that is a `WKWebView` (wry's `WryWebView` is a subclass).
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

/// Build the Tauri window (hidden), take its web view and put it in a new panel. `first_mouse`: the web view takes
/// the click that would otherwise only select its window. The HUD needs it (its panel is never key, and wry's web
/// view refuses first mouse by default, so the mouse-down on the pill would never reach the page); the others are
/// click-through and never see a click.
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

    // The page behind the pill and the outline must be see-through.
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
    // After `setFloatingPanel`, which puts the level back to 3: under menus, the Dock and every always-on-top window.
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
    // Hiding Atlas hides its windows; what shows that it listens and works stays.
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

/// Screens as Cocoa frames, and the height of the primary one (the origin of the AX / Cocoa flip).
fn screens(mtm: MainThreadMarker) -> Option<(Vec<NSRect>, f64)> {
    let all: Vec<NSRect> = NSScreen::screens(mtm).iter().map(|s| s.frame()).collect();
    let primary_h = all.first()?.size.height;
    HUD.with_borrow_mut(|h| h.primary_h = Some((primary_h, Instant::now())));
    Some((all, primary_h))
}

/// The primary screen's height for the 30 Hz hover tick: the cached value while it is under a second old and no
/// screen change has dropped it, else read afresh.
fn primary_height(mtm: MainThreadMarker) -> Option<f64> {
    let cached = HUD.with_borrow(|h| h.primary_h);
    match cached {
        Some((height, at)) if at.elapsed() < PRIMARY_H_MAX_AGE => Some(height),
        _ => screens(mtm).map(|(_, height)| height),
    }
}

/// The displays changed (one was plugged in or out, moved or resized, or the Dock did): put the pill and the scene
/// windows that are up where they belong now, and tell the pages.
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

/// Tell the pages where the displays and the pill are now, without showing a window.
fn emit_layout(app: &AppHandle, mtm: MainThreadMarker) {
    if let Some(layout) = layout_now(mtm) {
        let _ = app.emit(LAYOUT_EVENT, layout_payload(&layout));
    }
}

/// Follow every change of the screens (once, on first use).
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

/// Index (into `cocoa`) of the screen `NSScreen.mainScreen` names, else 0.
fn main_screen_index(mtm: MainThreadMarker, cocoa: &[NSRect]) -> usize {
    NSScreen::mainScreen(mtm)
        .and_then(|m| {
            let f = rect_of(m.frame());
            cocoa.iter().position(|c| rect_of(*c) == f)
        })
        .unwrap_or(0)
}

/// The HUD box on `usable` (AX coordinates): where the person parked the pill, or the bottom centre. The pill's
/// rect is needed to put the pill (not the box) at the spot, so until the page has reported it the box is at home.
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
    // With no spot (or before the panel has ever been placed, when its frame says nothing) the HUD is on the screen of
    // the focused app; once the person parked the pill, it stays on whichever screen the pill is on now.
    let main = main_screen_index(mtm, &cocoa);
    let idx = if HUD.with_borrow(|h| h.spot.is_some() && h.placed) {
        pill_on_screen(panel, primary_h).map_or(main, |p| hud_screen(&p, &ax, main))
    } else {
        main
    };
    let Some(screen) = NSScreen::screens(mtm).iter().nth(idx) else {
        return;
    };
    // Work in AX coordinates, like the geometry module, then flip back to Cocoa for AppKit.
    let usable = flip_y(&rect_of(screen.visibleFrame()), primary_h);
    let frame = flip_y(&hud_box(&usable), primary_h);
    panel.setFrame_display(ns_rect(&frame), true);
    HUD.with_borrow_mut(|h| h.placed = true);
}

/// The pill on screen (AX coordinates), from the panel's live frame and the pill's rect in the box.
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

/// One tick of the Passive hover catch: take the mouse once the pointer has rested over the pill for a few ticks
/// (`hover_dwell`), give it back (click-through) the moment it leaves. Silent: it runs 30 times a second.
fn hover_tick(mtm: MainThreadMarker) {
    // A button that is down belongs to a click or drag already under way (the pill's own, or another app's, such
    // as a file being dragged over the pill): switching now would cut it off or catch a drop. The dwell count is
    // left as it is.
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

/// A repeating main-run-loop timer (every `seconds`, with slack so the system can coalesce its wake-ups) whose body runs on
/// the main thread. A panic in `tick` is caught in debug builds only: release builds are `panic = "abort"`, where
/// `catch_unwind` does nothing and a panic ends the process, so `tick` must not panic.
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

/// Remember every left mouse-down on the HUD panel, and forget it at the next left mouse-up (the monitor passes
/// events on untouched). Installed once.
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

/// The mouse-down that starts a drag: the current event when it is a left mouse-down on the HUD, else the last one
/// the monitor saw while the left button is still held and no more than `DRAG_DOWN_MAX_AGE` ago. Anything else (a
/// stale event, another window) is not a drag, so a stray IPC call can never move the pill.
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
    // Cloned out of the `OVERLAYS` borrow: the window server's drag may run the run loop, and anything in it that
    // reaches for `OVERLAYS` (a scene event, a deactivate) must not find it borrowed.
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
    // `performWindowDragWithEvent` returns at once and a mouse-up may never reach us, so the drag is over when the
    // left button is up. The deadline-free wait is safe: a button cannot stay down forever, and the timer
    // stops itself.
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

/// The drag is over: remember where the pill ended up, as a fraction of the usable area of the screen it is on, then
/// re-place the box from that spot (a pill dropped half off a screen is pulled back on it).
fn finish_drag(mtm: MainThreadMarker) {
    let from = HUD.with_borrow_mut(|h| {
        h.dragging = false;
        h.drag_from.take()
    });
    // A press that did not move the window (the first half of a double click, a plain click) parks nothing.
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

/// Save where the dropped pill is as the spot of the screen holding its centre (the screen `place_hud` will put the
/// box on). A pill dropped off every screen keeps its old spot.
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

/// The page measured the pill. A moved pill's box depends on where the pill is inside it, so a changed rect
/// re-places the box when a spot is saved.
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
        // Only Passive runs the hover catch, which owns the mouse state from then on: a repeated Passive must
        // not reset it (the pointer may be on the pill, button down).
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

/// Cover the screen holding `rect` with the outline window and order it in. Returns that screen (AX coordinates).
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

/// A scene window for display `idx`: an overlay like the others, one level higher.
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

/// The app whose scene windows are up, for a thread that has no handle of it.
static SCENES_APP: OnceLock<AppHandle> = OnceLock::new();

/// Puts the scene windows into every screen capture, or takes them out. Waits a moment for the main thread.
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

/// Runs `take`, which takes a picture for the user, with the AI cursor, the cards and the ink out of it.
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
            // Scene windows are built now, hidden, so their pages have loaded long before the first event.
            let n = screens(mtm).map_or(1, |(all, _)| all.len());
            let mut scenes = Vec::new();
            for i in 0..n {
                match build_scene(app, mtm, i) {
                    Ok(s) => scenes.push(s),
                    Err(e) => crate::atlas::logfile::line(&format!("[atlas-overlay] {e}")),
                }
            }
            // The parked place of the pill (a missing or bad file is the bottom centre).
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

/// Show one scene window per display, each framed on its display, and say where they are. Windows are added for
/// displays that appeared since the last call; one for a display that went away is ordered out and kept for reuse.
/// `None` when the overlay was never built or no display is known. `shown` numbers this show.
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

/// Where the displays, the pill and the pointer are now. `None` when the overlay was never built.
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
    // The pill's own rect on screen (AX coordinates; the page subtracts its display's origin), and the display it is
    // on: not the HUD box, which is mostly empty and, with a moved pill, nowhere near it. Unknown until the page has
    // reported the pill.
    let main = main_screen_index(mtm, &cocoa);
    let pill = OVERLAYS
        .with_borrow(|o| {
            o.as_ref()
                .and_then(|o| pill_on_screen(&o.hud.panel, primary_h))
        })
        .map(|rect| (hud_screen(&rect, &ax, main), rect));
    // Where the person's real pointer is (AX global points): a speech bubble with no AI cursor yet appears next to it.
    let at = NSEvent::mouseLocation();
    let pointer = Some((at.x, primary_h - at.y)).filter(|(x, y)| x.is_finite() && y.is_finite());
    // Only the windows that exist can be told about; a display whose window failed to build is left out.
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
    // A drag cannot outlive the window; its watch timer would find no button down soon anyway.
    if let Some(t) = HUD.with_borrow_mut(|h| {
        h.dragging = false;
        h.drag_watch.take()
    }) {
        t.invalidate();
    }
    // Only the first of several calls in a row ends a run.
    let was_up = OVERLAYS.with_borrow(|o| o.as_ref().is_some_and(|o| o.hud.panel.isVisible()));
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
    if was_up {
        let _ = app.emit(LAYOUT_EVENT, reset_payload());
    }
}

/// The `OverlayHost` of a macOS build. Every call may come from any thread; the AppKit work runs on the main one.
pub struct MacOverlay {
    app: AppHandle,
    /// Bumped by every outline shown or hidden: the backstop only hides the outline it was started for.
    generation: Arc<AtomicU64>,
    /// Bumped by every show of the scene windows (`SceneLayout::shown`).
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

    /// Run `f` on the main thread: at once when already there, else queued (never waits).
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
            // The executor thread needs the screen before it can broadcast the rect; the wait is bounded so a
            // busy main thread (or one that is joining this very thread at exit) only costs one outline.
            let (tx, rx) = sync_channel(1);
            self.post(move |mtm| {
                let _ = tx.send(place_outline(&rect, mtm));
            });
            rx.recv_timeout(Duration::from_millis(250)).ok().flatten()
        };
        let Some(screen) = placed else {
            // The outline that is still up, if any, is of an earlier target.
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
            // Same bounded wait as `highlight`: the emitter needs the layout before it can broadcast. The windows
            // come up as soon as the main thread is free, so the event goes out with the last known layout.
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

    /// Only from the main thread (a page's command runs there).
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
