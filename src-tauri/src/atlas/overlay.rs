//! The pure part of Atlas's on-screen presence. Atlas is used while the person looks at another
//! app, so two small always-on-top windows carry it there: the HUD pill (listening, transcript, current
//! step, receipts, confirm sheet) and a click-through outline around the element about to be acted on.
//! The windows themselves are native (`mac::overlay`); everything that can be decided without a display
//! lives here and is tested in `overlay_tests.rs`: the step label, screen geometry, the highlight payload
//! and the HUD mode.
//!
//! # Coordinates
//! Frames in a snapshot (and so `UiEvent::Highlight.rect`) are accessibility coordinates: points, origin at
//! the top-left of the primary screen, y growing downwards, other screens at signed offsets. Cocoa frames
//! have their origin at the bottom-left of the primary screen; `flip_y` converts either way. Everything in
//! this module takes and returns AX coordinates unless it says otherwise.
//!
//! # Trust
//! `step_text` shows an app's own label, which is untrusted: control characters are removed, bidi and
//! direction marks are dropped, the label is cut, and typed text or key names are never echoed.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Value};

use super::action::{Action, Hold, MouseButton};
use super::actuate::Anchor;
use super::executor::EVENT_PREFIX;
use super::model::Rect;
use crate::support::write_private_file;

/// Source characters of a target label kept in a step line.
pub const STEP_LABEL_CLIP: usize = 40;

/// Gap between the HUD's bottom edge and the bottom of the screen's usable area, in points.
pub const HUD_BOTTOM_MARGIN: f64 = 24.0;

/// The HUD window's size in points: room for the 28 pt mic dot at its biggest (hearing), nothing more. The
/// dot sits at the centre of this box, so its shadow has room on every side (the page reports its measured
/// rect).
pub const HUD_SIZE: (f64, f64) = (64.0, 64.0);

/// How long the outline window may stay up without the frontend hiding it (the frontend clears on receipt,
/// Esc-Esc or after 2 s; this is the backstop if it never does).
pub const HIGHLIGHT_BACKSTOP_MS: u64 = 3_000;

/// One clipped line of an app's own text: control characters become spaces, those that nobody sees are dropped.
fn label(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    for c in chars.by_ref().take(STEP_LABEL_CLIP) {
        if c.is_control() {
            out.push(' ');
        } else if !super::hidden::is_hidden(c) {
            out.push(c);
        }
    }
    let mut out = out.trim().to_string();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// What the pill says while `action` runs ("Pressing Reply"; the pill adds the trailing ellipsis).
pub fn step_text(action: &Action, anchor: Option<&Anchor>) -> String {
    let target = anchor
        .map(|a| {
            let t = label(&a.identity.title);
            if t.is_empty() {
                label(&a.identity.desc)
            } else {
                t
            }
        })
        .filter(|t| !t.is_empty());
    match action {
        Action::Press => format!("Pressing {}", target.as_deref().unwrap_or("a control")),
        Action::ShowMenu => format!(
            "Opening the menu of {}",
            target.as_deref().unwrap_or("a control")
        ),
        Action::Raise => "Raising the window".to_string(),
        Action::SetValue(_) => {
            target.map_or("Setting a value".to_string(), |t| format!("Filling in {t}"))
        }
        Action::TypeText(_) | Action::TypeOver { .. } => {
            target.map_or("Typing".to_string(), |t| format!("Typing in {t}"))
        }
        Action::SelectText(_) => target.map_or("Selecting text".to_string(), |t| {
            format!("Selecting text in {t}")
        }),
        Action::ReplaceText(_) => target.map_or("Replacing".to_string(), |t| {
            format!("Replacing the text in {t}")
        }),
        Action::Key(k) if k.hold != Hold::Tap => "Holding a key".to_string(),
        Action::Key(_) => "Pressing a key".to_string(),
        Action::Release(_) => "Letting go".to_string(),
        Action::Scroll { .. } | Action::ScrollBy { .. } => "Scrolling".to_string(),
        Action::MenuPath(path) => format!(
            "Choosing {}",
            path.iter()
                .map(|p| label(p))
                .collect::<Vec<_>>()
                .join(" > ")
        ),
        Action::OpenApp(name) | Action::Spotlight(name) => format!("Opening {}", label(name)),
        Action::ClickAt {
            button,
            count,
            mods,
            ..
        } => {
            let verb = match (button, count) {
                _ if mods.hold != Hold::Tap => "Holding",
                (MouseButton::Right, _) => "Right-clicking",
                (_, 2) => "Double-clicking",
                (_, 3) => "Triple-clicking",
                _ => "Clicking",
            };
            format!("{verb} {}", target.as_deref().unwrap_or("here"))
        }
        Action::DragAt { .. } => "Dragging".to_string(),
        Action::Hover { .. } => "Hovering…".to_string(),
        Action::OpenUrl(_) => "Opening a link".to_string(),
        Action::Screenshot { .. } => "Taking a screenshot".to_string(),
    }
}

fn finite(r: &Rect) -> bool {
    r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()
}

/// Index of the screen holding the largest part of `rect`; a rect with no area is on the screen that
/// contains its origin. `None` when it is on no screen or is not a finite rect.
pub fn screen_for_rect(rect: &Rect, screens: &[Rect]) -> Option<usize> {
    if !finite(rect) {
        return None;
    }
    let mut best: Option<(usize, f64)> = None;
    for (i, s) in screens.iter().enumerate() {
        let score = if rect.w > 0.0 && rect.h > 0.0 {
            let w = (rect.x + rect.w).min(s.x + s.w) - rect.x.max(s.x);
            let h = (rect.y + rect.h).min(s.y + s.h) - rect.y.max(s.y);
            if w > 0.0 && h > 0.0 {
                w * h
            } else {
                0.0
            }
        } else if rect.x >= s.x && rect.x < s.x + s.w && rect.y >= s.y && rect.y < s.y + s.h {
            1.0
        } else {
            0.0
        };
        if score > 0.0 && best.is_none_or(|(_, b)| score > b) {
            best = Some((i, score));
        }
    }
    best.map(|(i, _)| i)
}

/// AX (top-left) <-> Cocoa (bottom-left) for a rect, given the height of the primary screen. Its own inverse.
pub fn flip_y(rect: &Rect, primary_height: f64) -> Rect {
    Rect {
        x: rect.x,
        y: primary_height - rect.y - rect.h,
        w: rect.w,
        h: rect.h,
    }
}

/// The part of a display things may be placed on: `visible` (no menu bar, no Dock) without the camera housing, which is
/// the `(top, left, bottom, right)` safe area `insets` of the `frame` (a full-screen Space has no menu bar over it).
/// `visible` itself when nothing would be left.
pub fn usable_area(frame: &Rect, visible: &Rect, insets: (f64, f64, f64, f64)) -> Rect {
    let (top, left, bottom, right) = insets;
    let x = visible.x.max(frame.x + left);
    let y = visible.y.max(frame.y + top);
    let w = (visible.x + visible.w).min(frame.x + frame.w - right) - x;
    let h = (visible.y + visible.h).min(frame.y + frame.h - bottom) - y;
    if w > 0.0 && h > 0.0 {
        Rect { x, y, w, h }
    } else {
        *visible
    }
}

/// Where `rect`, which was inside a window at `was`, is now that the window is at `now` (`None`: closed, minimised or
/// on another Space). `None` = nothing changed; `Some(None)` = it cannot be told any more (the window is gone, or was
/// resized, which moves what is in it).
pub fn follow_window(rect: &Rect, was: &Rect, now: Option<&Rect>) -> Option<Option<Rect>> {
    let Some(now) = now else { return Some(None) };
    if now == was {
        return None;
    }
    if (now.w, now.h) != (was.w, was.h) {
        return Some(None);
    }
    Some(Some(Rect {
        x: rect.x + now.x - was.x,
        y: rect.y + now.y - was.y,
        ..*rect
    }))
}

/// The HUD's frame on `screen` (its usable area): bottom centre, a fixed margin above the bottom edge,
/// shrunk to the screen when the screen is smaller than the HUD.
pub fn hud_frame(screen: &Rect, size: (f64, f64)) -> Rect {
    let w = size.0.min(screen.w);
    let h = size.1.min(screen.h);
    Rect {
        x: screen.x + (screen.w - w) / 2.0,
        y: (screen.y + screen.h - h - HUD_BOTTOM_MARGIN).max(screen.y),
        w,
        h,
    }
}

/// Where the person parked the HUD pill: its top-left corner as a fraction (0..1) of a screen's usable area, so
/// the place means the same on any display size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HudSpot {
    pub fx: f64,
    pub fy: f64,
}

/// The file (in the app data dir) holding the parked place.
pub const HUD_SPOT_FILE: &str = "atlas-hud.json";

/// The HUD box on `usable` with the pill (`pill`, in box coordinates) at `spot`. No spot, or any non-finite
/// input, is `hud_frame` (bottom centre). Otherwise the box keeps its full size (the page lays out for it) and is
/// placed so the pill's top-left is at the spot, then moved just enough that the WHOLE pill is inside `usable`;
/// the empty part of the box may hang off the screen.
pub fn hud_frame_at(
    usable: &Rect,
    box_size: (f64, f64),
    pill: &Rect,
    spot: Option<HudSpot>,
) -> Rect {
    let default = hud_frame(usable, box_size);
    let Some(spot) = spot else { return default };
    if !(finite(usable) && finite(pill) && spot.fx.is_finite() && spot.fy.is_finite()) {
        return default;
    }
    // `max` after `min` so a pill larger than the area is pinned to the area's origin instead of panicking.
    let px = (usable.x + spot.fx * usable.w)
        .min(usable.x + usable.w - pill.w)
        .max(usable.x);
    let py = (usable.y + spot.fy * usable.h)
        .min(usable.y + usable.h - pill.h)
        .max(usable.y);
    Rect {
        x: px - pill.x,
        y: py - pill.y,
        w: box_size.0,
        h: box_size.1,
    }
}

/// The spot of a pill that is at `pill_on_screen` (AX coordinates) on a screen whose usable area is `usable`:
/// the inverse of `hud_frame_at`, clamped to 0..1. `None` for a non-finite rect or an area with no size.
pub fn spot_from(usable: &Rect, pill_on_screen: &Rect) -> Option<HudSpot> {
    if !(finite(usable) && finite(pill_on_screen) && usable.w > 0.0 && usable.h > 0.0) {
        return None;
    }
    Some(HudSpot {
        fx: ((pill_on_screen.x - usable.x) / usable.w).clamp(0.0, 1.0),
        fy: ((pill_on_screen.y - usable.y) / usable.h).clamp(0.0, 1.0),
    })
}

pub fn hud_spot_path(dir: &Path) -> PathBuf {
    dir.join(HUD_SPOT_FILE)
}

/// A spot file's text; `None` for anything but an object with numeric `fx` and `fy` in [0, 1] (extra keys are
/// a later version's and are ignored).
pub fn parse_hud_spot(text: &str) -> Option<HudSpot> {
    let v: Value = serde_json::from_str(text).ok()?;
    let part = |k: &str| v.get(k)?.as_f64().filter(|n| (0.0..=1.0).contains(n));
    Some(HudSpot {
        fx: part("fx")?,
        fy: part("fy")?,
    })
}

pub fn serialize_hud_spot(spot: &HudSpot) -> String {
    json!({"fx": spot.fx, "fy": spot.fy}).to_string()
}

/// The saved spot; a missing or unreadable file is no spot.
pub fn load_hud_spot(dir: &Path) -> Option<HudSpot> {
    parse_hud_spot(&std::fs::read_to_string(hud_spot_path(dir)).ok()?)
}

pub fn save_hud_spot(dir: &Path, spot: &HudSpot) -> std::io::Result<()> {
    write_private_file(&hud_spot_path(dir), serialize_hud_spot(spot).as_bytes())
}

/// Forget the saved spot; no file is not an error (a reset with nothing saved).
pub fn clear_hud_spot(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(hud_spot_path(dir)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Consecutive timer ticks the pointer must rest inside the pill before the HUD catches the mouse (~100 ms at 30 Hz):
/// a pointer merely sweeping across the pill must not swallow a click meant for the app beneath.
const HUD_DWELL_TICKS: u8 = 3;

/// One tick of the hover catch: `prev_ticks` is the count of consecutive ticks the pointer was inside the pill
/// before this one. Returns the new count (0 as soon as the pointer is outside; saturating, so a long rest never
/// wraps) and whether the HUD catches the mouse now (outside never does).
pub fn hover_dwell(prev_ticks: u8, inside: bool) -> (u8, bool) {
    if !inside {
        return (0, false);
    }
    let ticks = prev_ticks.saturating_add(1);
    (ticks, ticks >= HUD_DWELL_TICKS)
}

/// Index of the screen the pill is on now: the one holding the pill's centre (`pill_on_screen` and `screens` are
/// full frames in AX coordinates). `main_idx` when the rect is not finite, there are no screens or the centre is
/// on none of them.
pub fn hud_screen(pill_on_screen: &Rect, screens: &[Rect], main_idx: usize) -> usize {
    let centre = Rect {
        x: pill_on_screen.x + pill_on_screen.w / 2.0,
        y: pill_on_screen.y + pill_on_screen.h / 2.0,
        w: 0.0,
        h: 0.0,
    };
    screen_for_rect(&centre, screens).unwrap_or(main_idx)
}

/// Only the confirm sheet needs the keyboard. The pill is dragged and hovered in `Passive`, which must never
/// take key focus from the app the person is working in.
pub fn hud_may_become_key(mode: HudMode) -> bool {
    mode == HudMode::Interactive
}

/// Whether the HUD window ignores the mouse. `Passive` is click-through except over the pill (`pill_on_screen`,
/// AX coordinates; `mouse` the pointer in the same), so the pill can be grabbed while the rest of the box never
/// blocks the app beneath. An unknown or malformed pill, or a malformed pointer, stays click-through.
pub fn hud_ignores_mouse(mode: HudMode, pill_on_screen: Option<&Rect>, mouse: (f64, f64)) -> bool {
    match mode {
        HudMode::Hidden => true,
        HudMode::Interactive => false,
        HudMode::Passive => {
            let over = pill_on_screen.is_some_and(|p| {
                finite(p)
                    && p.w > 0.0
                    && p.h > 0.0
                    && mouse.0.is_finite()
                    && mouse.1.is_finite()
                    && mouse.0 >= p.x
                    && mouse.0 < p.x + p.w
                    && mouse.1 >= p.y
                    && mouse.1 < p.y + p.h
            });
            !over
        }
    }
}

fn rect_json(r: &Rect) -> Value {
    json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h})
}

/// The rect of a `highlight` event payload; `None` for any other event or a malformed rect.
pub fn highlight_rect(payload: &Value) -> Option<Rect> {
    if payload["type"] != "highlight" {
        return None;
    }
    rect_from(payload.get("rect")?)
}

/// The `x`, `y`, `w`, `h` of a JSON object as a finite rect.
fn rect_from(r: &Value) -> Option<Rect> {
    let rect = Rect {
        x: r.get("x")?.as_f64()?,
        y: r.get("y")?.as_f64()?,
        w: r.get("w")?.as_f64()?,
        h: r.get("h")?.as_f64()?,
    };
    finite(&rect).then_some(rect)
}

/// `atlas://layout`: what the pages must know when no other event tells them.
pub const LAYOUT_EVENT: &str = "atlas://layout";

/// The displays or the pill are somewhere else now.
pub fn layout_payload(layout: &SceneLayout) -> Value {
    scene_payload(json!({"type": "layout"}), layout)
}

/// Atlas was turned off: nothing the pages hold stands any more (they outlive the run).
pub fn reset_payload() -> Value {
    json!({"type": "layout", "reset": true})
}

/// What was anchored to `from` belongs at `to` now, or nowhere (`follow_window`).
pub fn moved_payload(from: &Rect, to: Option<&Rect>) -> Value {
    json!({"type": "layout", "moved": {"from": rect_json(from), "to": to.map(rect_json)}})
}

/// The `highlight` payload as the outline window gets it: the same event plus the `screen` it covers, so the
/// window can turn the global rect into its own coordinates.
pub fn highlight_payload(mut payload: Value, screen: &Rect) -> Value {
    if let Some(o) = payload.as_object_mut() {
        o.insert("screen".to_string(), rect_json(screen));
    }
    payload
}

/// The channels (suffix of `atlas://<channel>`, which is also the payload's `type`) the scene windows
/// draw: the AI cursor, the answer cards, the point, the ink and the speech bubble's sources (say, step, confirm).
pub const SCENE_CHANNELS: [&str; 7] =
    ["cursor", "answer", "point", "ink", "say", "step", "confirm"];

/// Whether `event` is one of them.
pub fn is_scene(event: &str) -> bool {
    (event.strip_prefix(EVENT_PREFIX)).is_some_and(|c| SCENE_CHANNELS.contains(&c))
}

/// Where the scene windows are: one per display, `screens[i]` the frame of display `i` (AX coordinates) and the
/// window with index `i` covers it. `pill` is the pill's own rect on screen (not the HUD box around it) and the
/// display (index) it is on, the place an answer with no anchor goes next to.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneLayout {
    pub screens: Vec<Rect>,
    /// The usable area of every display (`usable_area`), index-aligned with `screens`.
    pub areas: Vec<Rect>,
    /// The number of this show of the windows (0: they were not shown). A page asks to be hidden with the last number
    /// it knows of, and the host ignores one that is not the latest: a newer event is on its way to that page.
    pub shown: u64,
    pub pill: Option<(usize, Rect)>,
    /// Where the person's real pointer is (global points): a bubble with no AI cursor yet appears next to it.
    pub pointer: Option<(f64, f64)>,
}

/// The payload of a scene event as the windows get it: the event plus `screens` (every display's frame, index-aligned
/// with the windows), `areas` (their usable parts), `shown` (left out when 0), `pill` (the pill's own rect, or null) and `pill_screen` (its display's index, or null). Every window
/// hears the same broadcast and picks its own frame by its index.
pub fn scene_payload(mut payload: Value, layout: &SceneLayout) -> Value {
    if let Some(o) = payload.as_object_mut() {
        o.insert(
            "screens".to_string(),
            Value::Array(layout.screens.iter().map(rect_json).collect()),
        );
        o.insert(
            "areas".to_string(),
            Value::Array(layout.areas.iter().map(rect_json).collect()),
        );
        if layout.shown > 0 {
            o.insert("shown".to_string(), json!(layout.shown));
        }
        o.insert(
            "pill".to_string(),
            layout
                .pill
                .as_ref()
                .map_or(Value::Null, |(_, r)| rect_json(r)),
        );
        o.insert(
            "pill_screen".to_string(),
            layout.pill.as_ref().map_or(Value::Null, |(i, _)| json!(i)),
        );
        o.insert(
            "pointer".to_string(),
            layout
                .pointer
                .map_or(Value::Null, |(x, y)| json!({"x": x, "y": y})),
        );
    }
    payload
}

/// What the Tauri emitter broadcasts for one UI event: the payload, or `None` to broadcast nothing.
/// - A `highlight`: the host places the outline window on the target's screen first, and the payload goes out
///   with that screen added; a highlight the host cannot place (off every screen, no window) or that is malformed
///   is dropped, so the outline window is never told to draw where it is not.
/// - A scene event (cursor, answer, point, ink, and the bubble's say, step and confirm): the host shows its per-display windows first (they are hidden while
///   idle), and the payload goes out with their layout added; with no windows there is nothing to draw on, so it is
///   dropped. Not so a question that is approved in the main window (`in_window`): that one hears it in any case.
/// - While the windows are held back (`OverlayHost::held_back`) the scene events go out as they are, for the main window.
/// - The user's final transcript and the states the bubble has words for (`shows_scene_windows`) show the scene
///   windows too, and go out with the layout added; with no windows they still go out (the HUD hears them).
/// - A confirmation and an answer are placed by a rect in some app's window: the host is told to follow it (`track`).
/// - Everything else, `highlight_clear` and `ink_clear` included, passes through untouched.
pub fn route_ui_event(host: &dyn OverlayHost, event: &str, payload: Value) -> Option<Value> {
    let channel = event.strip_prefix(EVENT_PREFIX);
    if channel == Some("highlight") && payload["type"] == "highlight" {
        let rect = highlight_rect(&payload)?;
        let screen = host.highlight(&rect)?;
        let mut out = highlight_payload(payload, &screen);
        if let Some(shown) = host.highlight_shown() {
            out["shown"] = json!(shown);
        }
        return Some(out);
    }
    match channel {
        Some("confirm") => host.track("confirm", rect_from(&payload["rect"])),
        Some("answer") => host.track("answer", rect_from(&payload)),
        _ => {}
    }
    if let Some(c) = channel.filter(|c| SCENE_CHANNELS.contains(c)) {
        if payload["type"] == *c {
            return match host.scenes() {
                Some(layout) => Some(scene_payload(payload, &layout)),
                None => (host.held_back() || payload["in_window"] == true).then_some(payload),
            };
        }
    }
    // The bubble also draws what Atlas heard, "Thinking…" and why it does not work, which are not scene events: show
    // the windows for them too, or nothing appears until a step or a say comes. The payload goes out windows or not
    // (the HUD listens to the same events), with the layout when there is one.
    if shows_scene_windows(host, channel, &payload) {
        if let Some(layout) = host.scenes() {
            return Some(scene_payload(payload, &layout));
        }
        if let Some(last) = host.last_state() {
            last.forget();
        }
    }
    Some(payload)
}

/// Whether this event is one the speech bubble draws although it is no scene event: the user's own final
/// transcript (a `session`: Atlas's own "Atlas: ..." lines have none, a typed command is stage `typed` and a
/// partial is not drawn), the state `thinking`, and every state in which Atlas does not work or cannot hear. Of the
/// states only one that is new (`LastState`): what was said before is still up, or has had its time.
fn shows_scene_windows(host: &dyn OverlayHost, channel: Option<&str>, payload: &Value) -> bool {
    match (channel, payload["type"].as_str()) {
        (Some("transcript"), Some("transcript")) => {
            payload["stage"] == "final" && payload["session"].is_u64()
        }
        (Some("state"), Some("state")) => {
            let (state_new, voice_new) = host
                .last_state()
                .map_or((true, true), |last| last.note(payload));
            let drawn = matches!(
                payload["state"].as_str(),
                Some("thinking" | "paused" | "killed" | "needs_permission")
            );
            (drawn && (state_new || voice_new)) || (voice_new && payload["voice"] != "connected")
        }
        _ => false,
    }
}

/// The state and the voice of the last State event. One is sent for every app switch too, and one that says nothing
/// new must not put up empty windows.
#[derive(Default)]
pub struct LastState(Mutex<Option<(Value, Value)>>);

impl LastState {
    /// Remember this State event; whether its state and its voice are other than the last one's.
    fn note(&self, payload: &Value) -> (bool, bool) {
        let now = (payload["state"].clone(), payload["voice"].clone());
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let changed = last
            .as_ref()
            .map_or((true, true), |l| (l.0 != now.0, l.1 != now.1));
        *last = Some(now);
        changed
    }

    /// The next State event counts as new: Atlas was turned off, or there was no window to show for the last one.
    pub fn forget(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// What the HUD window is doing. `Passive` shows the pill and ignores the mouse; `Interactive` is only for a
/// confirm sheet: the mouse works and the panel may take keyboard focus (without activating Atlas).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudMode {
    Hidden,
    Passive,
    Interactive,
}

impl HudMode {
    pub fn parse(s: &str) -> Option<HudMode> {
        match s {
            "hidden" => Some(HudMode::Hidden),
            "passive" => Some(HudMode::Passive),
            "interactive" => Some(HudMode::Interactive),
            _ => None,
        }
    }
}

/// The native seam: the two overlay windows. Production on macOS is `mac::overlay::MacOverlay`; every other
/// build has `NoOverlay` (Atlas itself is unsupported there). Calls come from any thread and return at
/// once; the work is done on the main thread.
pub trait OverlayHost: Send + Sync {
    /// Atlas is running: build the (hidden) windows. Idempotent.
    fn activate(&self);
    /// Atlas stopped: hide and release both windows. Idempotent.
    fn deactivate(&self);
    /// The person switched Atlas off: a host that can (`WhenReady`) leaves the pill up, so that it can be switched on
    /// again there.
    fn switched_off(&self) {
        self.deactivate();
    }
    fn hud(&self, mode: HudMode);
    /// Cover the screen holding `rect` with the outline window and show it. Returns that screen's frame (AX
    /// coordinates), or `None` when the rect is on no screen or there is no window (nothing is shown).
    fn highlight(&self, rect: &Rect) -> Option<Rect>;
    fn highlight_hide(&self);
    /// The number of the last `highlight`; `None` from a host that does not count them.
    fn highlight_shown(&self) -> Option<u64> {
        None
    }
    /// `highlight_hide`, unless a newer outline than `shown` has been put up.
    fn highlight_hide_shown(&self, _shown: u64) {
        self.highlight_hide();
    }
    /// Show the scene windows (one per display, click-through, always on top) and return where they
    /// are, or `None` when there are none. They stay up until the page calls `scene_hide` for its index.
    fn scenes(&self) -> Option<SceneLayout> {
        None
    }
    /// Where the scene windows are and the number of their last show, without showing them: for a page that has only
    /// just loaded and missed the events before.
    fn scene_layout(&self) -> Option<SceneLayout> {
        None
    }
    /// Atlas runs, but its windows are kept away for now (`WhenReady`): what they would show is for the main window.
    fn held_back(&self) -> bool {
        false
    }
    /// What the last State event said, from a host that remembers it (it forgets it in `deactivate`).
    fn last_state(&self) -> Option<&LastState> {
        None
    }
    /// The scene window `idx` has nothing left to draw: hide it.
    fn scene_hide(&self, _idx: usize) {}
    /// `scene_hide`, unless the windows have been shown again since `shown` (`SceneLayout::shown`).
    fn scene_hide_shown(&self, idx: usize, _shown: u64) {
        self.scene_hide(idx);
    }
    /// What `channel` (`confirm` or `answer`) shows is anchored to `rect`: tell the pages when the window it is in
    /// moves or goes away. `None`: nothing is anchored there any more.
    fn track(&self, _channel: &'static str, _rect: Option<Rect>) {}
    /// The person grabbed the pill (left button down on it): start moving the HUD with the pointer.
    fn hud_drag(&self) {}
    /// Put the pill back at the bottom centre and forget its saved place.
    fn hud_reset(&self) {}
    /// Where the pill is inside the HUD box (box coordinates, already validated), as the page measures it.
    fn hud_pill(&self, _rect: &Rect) {}
}

/// The windows of `host`, but only while Atlas can really be used: during the setup, or with a permission missing, they
/// would lie over the questions of macOS, and the main window says what to do. While the person has Atlas switched off
/// only the pill is there.
pub struct WhenReady {
    host: Arc<dyn OverlayHost>,
    may: Box<dyn Fn() -> bool + Send + Sync>,
    now: Mutex<Shown>,
}

#[derive(Clone, Copy, Default)]
struct Shown {
    /// Atlas runs.
    wanted: bool,
    /// The person switched it off.
    off: bool,
    /// The windows are there.
    up: bool,
}

impl WhenReady {
    pub fn new(
        host: Arc<dyn OverlayHost>,
        may: impl Fn() -> bool + Send + Sync + 'static,
    ) -> WhenReady {
        WhenReady {
            host,
            may: Box::new(may),
            now: Mutex::default(),
        }
    }

    fn now(&self) -> MutexGuard<'_, Shown> {
        self.now.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The pill is there.
    fn up(&self) -> bool {
        self.now().up
    }

    /// The other windows may be shown.
    fn works(&self) -> bool {
        let now = self.now();
        now.up && now.wanted
    }

    /// Puts the windows up or takes them down when that has changed. To be called about every second.
    pub fn look(&self) {
        let mut now = self.now();
        let up = (now.wanted || now.off) && (self.may)();
        if up == now.up {
            return;
        }
        now.up = up;
        if up {
            self.host.activate();
            self.host.hud(HudMode::Passive);
        } else {
            self.host.deactivate();
        }
    }
}

impl OverlayHost for WhenReady {
    fn activate(&self) {
        let was = {
            let mut now = self.now();
            now.off = false;
            std::mem::replace(&mut now.wanted, true)
        };
        self.look();
        if was && self.up() {
            self.host.activate();
        }
    }
    fn deactivate(&self) {
        let mut now = self.now();
        *now = Shown::default();
        self.host.deactivate();
    }
    fn switched_off(&self) {
        {
            let mut now = self.now();
            *now = Shown {
                off: true,
                ..Shown::default()
            };
            // Ends what the windows show of the run that is over.
            self.host.deactivate();
        }
        self.look();
    }
    fn hud(&self, mode: HudMode) {
        if self.up() {
            self.host.hud(mode);
        }
    }
    fn highlight(&self, rect: &Rect) -> Option<Rect> {
        self.works().then(|| self.host.highlight(rect)).flatten()
    }
    fn highlight_hide(&self) {
        self.host.highlight_hide();
    }
    fn highlight_shown(&self) -> Option<u64> {
        self.host.highlight_shown()
    }
    fn highlight_hide_shown(&self, shown: u64) {
        self.host.highlight_hide_shown(shown);
    }
    fn scenes(&self) -> Option<SceneLayout> {
        self.works().then(|| self.host.scenes()).flatten()
    }
    fn scene_layout(&self) -> Option<SceneLayout> {
        self.works().then(|| self.host.scene_layout()).flatten()
    }
    fn held_back(&self) -> bool {
        let now = self.now();
        now.wanted && !now.up
    }
    fn last_state(&self) -> Option<&LastState> {
        self.host.last_state()
    }
    fn scene_hide(&self, idx: usize) {
        self.host.scene_hide(idx);
    }
    fn scene_hide_shown(&self, idx: usize, shown: u64) {
        self.host.scene_hide_shown(idx, shown);
    }
    fn track(&self, channel: &'static str, rect: Option<Rect>) {
        if self.works() {
            self.host.track(channel, rect);
        }
    }
    fn hud_drag(&self) {
        if self.up() {
            self.host.hud_drag();
        }
    }
    fn hud_reset(&self) {
        self.host.hud_reset();
    }
    fn hud_pill(&self, rect: &Rect) {
        self.host.hud_pill(rect);
    }
}

pub struct NoOverlay;

impl OverlayHost for NoOverlay {
    fn activate(&self) {}
    fn deactivate(&self) {}
    fn hud(&self, _mode: HudMode) {}
    fn highlight(&self, _rect: &Rect) -> Option<Rect> {
        None
    }
    fn highlight_hide(&self) {}
}
