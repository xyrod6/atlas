//! macOS actuator: the real `ActOs`.
//!
//! - `MacAct::snapshot(pid, budget)` walks the app like `ax::snapshot_pid` and ALSO keeps the live
//!   `AxElement` for every `NodeId` of the returned snapshot, so `ActOs` calls by `NodeId` act on the
//!   very element that was read. (The plain `Snapshot` carries no element handles.)
//! - Every synthetic event carries `ATLAS_EVENT_TAG` in `kCGEventSourceUserData`, so the input tap knows
//!   it is not the person. Keys and text go to the app with `CGEventPostToPid`; typing uses
//!   `CGEventKeyboardSetUnicodeString`. Mouse and wheel events go through the HID tap, where the window
//!   server finds the window under the point as it does for a real mouse: posted to a pid they are
//!   ignored by the apps tried. That moves the real pointer, so its place is saved before and restored
//!   after, and a button left down is released on `Drop`. `CGWarpMouseCursorPosition` is never called.
//!   `activate` brings an app to the front (`AXFrontmost` plus `NSRunningApplication`). The one other
//!   exception is `post_hid` (the `spotlight` action): key and text events through the HID tap, tagged too,
//!   aimed at no pid, so cmd+space, the query and return reach Spotlight and never the driven app.
//! - Public HIServices / CoreGraphics API only (no SPI).
//!
//! The decisions (which mechanism, what is refused, how typing is paced) live in
//! `atlas::actuate`; this file only turns each `ActOs` call into one OS call.

use std::cell::{Cell, OnceCell, RefCell};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};
use objc2_application_services::{AXError, AXIsProcessTrusted, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFEqual, CFNumber, CFRange, CFRetained, CFString, CFType,
    CGPoint, Type,
};
use objc2_core_graphics::{
    kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer, kCGWindowOwnerPID, CGEvent, CGEventField,
    CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType,
    CGMouseButton, CGScrollEventUnit, CGWindowListCopyWindowInfo, CGWindowListOption,
};

use crate::atlas::action::{MouseButton, RefuseReason};
use crate::atlas::actuate::{
    focus_matches, is_non_text_role, is_spotlight_panel, is_text_role, is_typed_value,
    live_index_in_parent, menu_step, order_of, selection_state, title_matches, tree_look,
    unnamed_text, ActOs, Anchor, FieldPart, FocusTree, KeyReceiver, KeyboardIn, LiveTarget,
    MenuLookup, MenuStep, MouseKind, PostErr, RangeRead, RawEvent, SyntheticEvent, SystemUi,
    TargetFacts, TextSelection, TreeLook, Unit, ATLAS_EVENT_TAG, FOCUS_PARENT_STEPS,
    LIVE_INDEX_MISSING, LIVE_INDEX_UNKNOWN, SYSTEM_UI_BUNDLES,
};
use crate::atlas::hold::{Gate, HoldPost, Holds};
use crate::atlas::mac::ax::{
    action_names_strict, attr_text, copy_array, copy_attr, elements_of, is_secure, parent_of,
    read_app_focus, snapshot_pid_with_elements, take, AxElement, FocusRead, MacAx,
};
use crate::atlas::model::{AppRef, DeskEvent, Node, NodeId, Rect, Snapshot, SnapshotId};
use crate::atlas::refs::identity_of;
use crate::atlas::trigger::Seen;
use crate::atlas::walk::{
    find_again, inside_web_area, position_among, short_action, AppKind, AxNodeSource, RawAttrs,
    ReadErr, WalkBudget,
};

/// How many elements of a date field are looked at, how deep its parts may lie in it, and how far around a part the
/// field may be.
const FIELD_NODES_MAX: usize = 60;
const FIELD_DEPTH: usize = 4;
const FIELD_STEPS_UP: usize = 2;
const FIELD_READ: Duration = Duration::from_millis(600);
/// Messaging timeout for every element the actuator talks to. The walker leaves a deadline-sized
/// timeout (down to 1 ms) on the elements it read, so each call site sets this first.
const ACT_TIMEOUT_SECS: f32 = 1.0;
/// For a control that a trigger looks at many times a second.
const LOOK_TIMEOUT: Duration = Duration::from_millis(100);
/// Deadline for one live attribute read.
const READ_TIMEOUT: Duration = Duration::from_millis(250);
/// The press-container check of a group reads at most this many children, each with this timeout.
const PRESSABLE_CHILDREN_MAX: usize = 40;
const PRESSABLE_CHILD_TIMEOUT_SECS: f32 = 0.1;
/// A submenu fills in a moment after its item was pressed.
const MENU_POLL: Duration = Duration::from_millis(50);
const MENU_POLLS: usize = 6;
/// Longest wait for an app to come to the front after `activate`.
const ACTIVATE_WAIT: Duration = Duration::from_millis(200);
/// The label of a system control is on the element under the point or on one just around it.
const SYSTEM_UI_LABEL_STEPS: usize = 3;

type EventSource = Arc<dyn Fn() -> Vec<DeskEvent> + Send + Sync>;

/// The real OS seam for one snapshot of one app.
pub struct MacAct {
    ax: MacAx,
    snap: Snapshot,
    /// `elements[i]` is the live element behind `snap.nodes[i]`.
    elements: Vec<AxElement>,
    /// The element found in the place of `elements[i]` after that one was gone (`find_again`).
    again: Vec<OnceCell<AxElement>>,
    app_kind: AppKind,
    /// The pid the snapshot was taken for: every `NodeId` belongs to this process.
    pid: i32,
    gate: Gate,
    events: EventSource,
    pointer: Pointer,
    /// What is held down on this desk, for longer than this handle lives.
    holds: Option<Arc<Holds>>,
    /// What the walk behind `snap` took.
    read_ms: u64,
    /// The date or time field that was asked for last, and its parts.
    field: RefCell<Option<(AxElement, Vec<AxElement>)>>,
    shown: RefCell<Option<String>>,
}

impl MacAct {
    /// Snapshot `pid` and bind every node of it to its live element.
    pub fn snapshot(pid: i32, budget: &WalkBudget) -> (Snapshot, MacAct) {
        let began = Instant::now();
        let s = snapshot_pid_with_elements(pid, budget);
        let act = MacAct {
            ax: MacAx::new(),
            snap: s.snapshot.clone(),
            again: s.elements.iter().map(|_| OnceCell::new()).collect(),
            elements: s.elements,
            app_kind: s.app_kind,
            pid,
            gate: Arc::new(|| Ok(())),
            events: Arc::new(Vec::new),
            pointer: Pointer::default(),
            holds: None,
            read_ms: began.elapsed().as_millis() as u64,
            field: RefCell::default(),
            shown: RefCell::default(),
        };
        (s.snapshot, act)
    }

    /// The epoch / kill-switch check `ActOs::may_continue` answers with (wired by the executor).
    /// Until set, nothing refuses.
    pub fn with_gate(
        mut self,
        gate: impl Fn() -> Result<(), RefuseReason> + Send + Sync + 'static,
    ) -> MacAct {
        self.gate = Arc::new(gate);
        self
    }

    /// What holds keys and the mouse button down for this handle. Until set, nothing can be held.
    pub fn with_holds(mut self, holds: Arc<Holds>) -> MacAct {
        self.holds = Some(holds);
        self
    }

    /// Where `drain_events` gets the desktop events seen since the snapshot (the observer).
    /// Until set, none are reported and every delivered act stays unverified by events.
    pub fn with_event_source(
        mut self,
        events: impl Fn() -> Vec<DeskEvent> + Send + Sync + 'static,
    ) -> MacAct {
        self.events = Arc::new(events);
        self
    }

    /// The element `n` as it is now, in one message to the app. `None`: it is gone or gives no answer in time.
    pub fn look(&self, n: NodeId) -> Option<Seen> {
        self.ax
            .seen(self.element(n)?, Instant::now() + LOOK_TIMEOUT)
    }

    /// What a field shows after the last act, if that was told.
    pub fn take_shown(&self) -> Option<String> {
        self.shown.take()
    }

    /// The parts in `el` that a person types a number into, as they stand there: the innermost ones.
    fn typed_parts(&self, el: &AxElement, deadline: Instant) -> Vec<AxElement> {
        let mut found: Vec<AxElement> = Vec::new();
        let mut open = vec![(el.clone(), 0)];
        let mut looked = 0;
        while let Some((e, depth)) = open.pop() {
            looked += 1;
            if looked > FIELD_NODES_MAX || Instant::now() >= deadline {
                break;
            }
            if depth > 0 && attr_text(&e.0, "AXRole").is_some_and(|r| is_typed_value(&r)) {
                // Comes right after what it is in.
                if (found.last()).is_some_and(|l| is_same_or_inside(&e.0, &l.0)) {
                    found.pop();
                }
                found.push(e.clone());
            }
            if depth < FIELD_DEPTH {
                let inside = self.ax.children(&e, deadline).unwrap_or_default();
                open.extend(inside.into_iter().rev().map(|k| (k, depth + 1)));
            }
        }
        found
    }

    fn part<T>(&self, i: usize, look: impl FnOnce(&AXUIElement) -> T) -> Option<T> {
        let field = self.field.borrow();
        let e = &field.as_ref()?.1.get(i)?.0;
        // SAFETY: `e` is live; the call only stores a float in the reference.
        unsafe { e.set_messaging_timeout(ACT_TIMEOUT_SECS) };
        Some(look(e))
    }

    /// The open menu of the element `n`, which holds one only while it is open. `None`: the entry of the menu bar
    /// whose menu is open (every entry holds its menu, the open one is selected).
    fn open_menu(&self, n: Option<NodeId>) -> Option<AxElement> {
        let Some(n) = n else {
            let bar = attr_element(&app_element(self.pid), "AXMenuBar")?;
            return menu_entries(&bar).ok()?.into_iter().find(|e| {
                copy_attr(&e.0, &cf("AXSelected"))
                    .is_ok_and(|v| v.downcast_ref::<CFBoolean>().is_some_and(|b| b.as_bool()))
            });
        };
        menu_children(self.el(n)?).ok()?.into_iter().find(|k| {
            // SAFETY: `k` is live.
            unsafe { k.0.set_messaging_timeout(ACT_TIMEOUT_SECS) };
            attr_string(&k.0, "AXRole").as_deref() == Some("AXMenu")
        })
    }

    /// The live element of `n`: the one from the walk, or the one found in its place.
    fn element(&self, n: NodeId) -> Option<&AxElement> {
        let i = n.0 as usize;
        self.again.get(i)?.get().or(self.elements.get(i))
    }

    /// The element of `n` with a sane timeout, or `None` for a node the snapshot does not have.
    fn el(&self, n: NodeId) -> Option<&AXUIElement> {
        let e = &self.element(n)?.0;
        // SAFETY: `e` is a live AXUIElement; the call only stores a float in the reference.
        unsafe { e.set_messaging_timeout(ACT_TIMEOUT_SECS) };
        Some(e)
    }

    /// Identity, frame and place of the element behind `n`, read now (a list may recycle its rows).
    fn live_anchor(&self, n: NodeId, attrs: &RawAttrs) -> Anchor {
        let parent = self.snap.nodes[n.0 as usize].parent;
        let deadline = Instant::now() + READ_TIMEOUT;

        // `identity_of` hashes the parent of an unlabeled node. Rebuild the two nodes it looks at from
        // live reads so the hash comes out of the same function the snapshot used.
        let unlabeled =
            attrs.title.is_empty() && attrs.desc.is_empty() && attrs.identifier.is_empty();
        let mut nodes = Vec::new();
        let mut me = NodeId(0);
        if let Some(p) = parent {
            let live_parent = if unlabeled {
                self.ax.read(&self.elements[p.0 as usize], deadline).ok()
            } else {
                None
            };
            nodes.push(mini_node(0, None, &live_parent.unwrap_or_default()));
            me = NodeId(1);
        }
        nodes.push(mini_node(me.0, parent.map(|_| 0), attrs));
        let mini = Snapshot {
            id: SnapshotId(0),
            app: AppRef {
                pid: 0,
                bundle_id: String::new(),
                name: String::new(),
            },
            taken_ms: 0,
            nodes,
            focus: None,
            secure_focus: false,
            default_button: None,
            complete: true,
            cut: false,
            view_cut: false,
            page: None,
        };

        // Position among the parent's live children that made it into the snapshot, the same set
        // `actuate::anchor_of` counts over.
        let found_again = self.again[n.0 as usize].get().is_some();
        let kids = parent.map(|p| self.ax.children(&self.elements[p.0 as usize], deadline));
        let known = !found_again && !matches!(kids, Some(Err(_)));
        let position = parent.zip(kids).and_then(|(p, kids)| {
            let kept = self.snap.nodes[p.0 as usize]
                .children
                .iter()
                .map(|c| &self.elements[c.0 as usize]);
            // The element from the walk on purpose: one found again is not among these, so one of
            // several with its name is refused.
            position_among(&self.ax, kept, &kids.ok()?, &self.elements[n.0 as usize])
        });
        // Not found among the live children, or not known: a sentinel no recorded anchor has.
        let index_in_parent = match live_index_in_parent(parent.is_some(), position) {
            LIVE_INDEX_MISSING if !known => LIVE_INDEX_UNKNOWN,
            i => i,
        };

        Anchor {
            identity: identity_of(&mini, me),
            frame: attrs.frame,
            index_in_parent,
            duplicates: 1,
            // Whether it is in a row does not matter here: only the recorded side asks for the words.
            row_text: unnamed_text(
                &attrs.role,
                &attrs.title,
                &attrs.desc,
                attrs.value.as_deref(),
            ),
        }
    }

    /// Does a direct child of `n` have a `press` action? Bounded: at most `PRESSABLE_CHILDREN_MAX`
    /// children, `READ_TIMEOUT` in all. A child that cannot be read counts as not pressable.
    fn has_pressable_child(&self, n: NodeId) -> bool {
        let Some(el) = self.element(n) else {
            return false;
        };
        let deadline = Instant::now() + READ_TIMEOUT;
        let Ok(kids) = self.ax.children(el, deadline) else {
            return false;
        };
        kids.iter().take(PRESSABLE_CHILDREN_MAX).any(|k| {
            if Instant::now() >= deadline {
                return false;
            }
            // SAFETY: `k` is live; the call only stores a float in the reference.
            unsafe { k.0.set_messaging_timeout(PRESSABLE_CHILD_TIMEOUT_SECS) };
            action_names_strict(&k.0)
                .is_ok_and(|names| names.iter().any(|a| short_action(a) == Some("press")))
        })
    }
}

/// The real pointer in Atlas' hand, and the source its events are made from.
#[derive(Default)]
struct Pointer {
    source: OnceCell<Option<CFRetained<CGEventSource>>>,
    /// Where the real pointer was before the first mouse event of an action.
    saved: Cell<Option<CGPoint>>,
    /// The mouse button that is down right now, if any (released on `Drop`).
    pressed: Cell<Option<Pressed>>,
}

impl Pointer {
    /// Its own event source, made when the first event needs it. One for all of them: a press, the way
    /// of a drag and the release belong together, and the state table in which the button is down lives only as
    /// long as its source. `None` (none could be made): the events come from the default source.
    fn source(&self) -> Option<&CGEventSource> {
        self.source.get_or_init(own_source).as_deref()
    }

    /// One mouse event through the HID tap, which moves the real pointer; the place it had before the first one is
    /// remembered and `Restore` puts it back. A button that is down is remembered until its up (`Drop` releases
    /// it).
    fn post(&self, ev: &SyntheticEvent) -> Result<(), PostErr> {
        let RawEvent::Mouse {
            kind,
            x,
            y,
            button,
            click_state,
            flags,
        } = ev.kind
        else {
            return Err(PostErr);
        };
        let (at, tag) = (CGPoint { x, y }, ev.tag);
        if kind == MouseKind::Restore {
            if let Some(p) = self.saved.take() {
                self.move_to(p, tag)?;
            }
            return Ok(());
        }
        if self.saved.get().is_none() {
            let here = CGEvent::new(None)
                .map(|e| CGEvent::location(Some(&e)))
                .ok_or(PostErr)?;
            self.saved.set(Some(here));
        }
        let e = mouse_event(self.source(), kind, at, button, click_state, flags)?;
        post_global(&e, tag);
        match kind {
            MouseKind::Down => self.pressed.set(Some(Pressed { at, button })),
            MouseKind::Up => self.pressed.set(None),
            _ => {}
        }
        Ok(())
    }

    fn move_to(&self, to: CGPoint, tag: i64) -> Result<(), PostErr> {
        let (source, left) = (self.source(), MouseButton::Left);
        let e = mouse_event(source, MouseKind::Move, to, left, 0, 0)?;
        post_global(&e, tag);
        Ok(())
    }
}

/// A mouse button this pointer pressed and has not released yet.
#[derive(Clone, Copy)]
struct Pressed {
    at: CGPoint,
    button: MouseButton,
}

impl Drop for Pointer {
    /// Whatever was pressed is released, and a real pointer that was moved is put back: a stop, a panic
    /// or a dropped snapshot must never leave a button down.
    fn drop(&mut self) {
        if let Some(h) = self.pressed.take() {
            let up = mouse_event(self.source(), MouseKind::Up, h.at, h.button, 1, 0);
            if let Ok(e) = up {
                post_global(&e, ATLAS_EVENT_TAG);
            }
        }
        if let Some(p) = self.saved.take() {
            let _ = self.move_to(p, ATLAS_EVENT_TAG);
        }
    }
}

/// Sends the events of held keys and of the held mouse button (`Holds`). Its pointer lives as long as the desk: the
/// press and the release of a button belong to one source, and between them come other acts with other handles.
#[derive(Default)]
pub struct HeldEvents(Pointer);

// SAFETY: as for the desk's `MacAct`: CoreFoundation counts references atomically and CoreGraphics takes events from any
// thread. `Holds` keeps it behind a lock, so no two threads use it at once.
unsafe impl Send for HeldEvents {}

impl HoldPost for HeldEvents {
    fn post(&mut self, pid: i32, ev: &SyntheticEvent) -> Result<(), PostErr> {
        // Without the grant the post is silently dropped.
        // SAFETY: plain C call without arguments.
        if !unsafe { AXIsProcessTrusted() } {
            return Err(PostErr);
        }
        match &ev.kind {
            RawEvent::Key { .. } => {
                let e = keyboard_event(&ev.kind, None)?;
                post_to_app(pid, &e, ev.tag);
                Ok(())
            }
            _ => self.0.post(ev),
        }
    }
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    /// The region settings of the person (`CFLocaleRef`).
    fn CFLocaleCopyCurrent() -> *mut CFType;
    /// How a region writes the given parts of a date.
    fn CFDateFormatterCreateDateFormatFromTemplate(
        allocator: *const CFType,
        template: &CFString,
        options: usize,
        locale: *const CFType,
    ) -> *mut CFString;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceCreate(state_id: CGEventSourceStateID) -> *mut CGEventSource;
}

/// A source with a state table of its own. CoreGraphics keeps the modifiers, keys and buttons that are down in a table
/// per source state (`CGEventSource.h`). The two shared ones are the login session's and the hardware's: an event from
/// either takes over the keys the person holds, and somebody who speaks to Atlas holds the voice shortcut, which
/// would turn a click into a ctrl-click and a scroll into a zoom. The private state is the one Apple names for
/// programs that operate the Mac on behalf of a person.
fn own_source() -> Option<CFRetained<CGEventSource>> {
    // SAFETY: a plain call; the result is an owned (+1) source or null.
    let source = unsafe { CGEventSourceCreate(CGEventSourceStateID::Private) };
    // SAFETY: not null, and owned by the caller (the create rule).
    NonNull::new(source).map(|p| unsafe { CFRetained::from_raw(p) })
}

/// Tags `e` and sends it to one app.
fn post_to_app(pid: i32, e: &CGEvent, tag: i64) {
    CGEvent::set_integer_value_field(Some(e), CGEventField::EventSourceUserData, tag);
    CGEvent::post_to_pid(pid, Some(e));
}

/// Tags `e` and sends it in where the events of the hardware come in: the window server finds the window for it.
fn post_global(e: &CGEvent, tag: i64) {
    CGEvent::set_integer_value_field(Some(e), CGEventField::EventSourceUserData, tag);
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(e));
}

/// A mouse event at a global point, with exactly the modifiers in `flags`.
fn mouse_event(
    source: Option<&CGEventSource>,
    kind: MouseKind,
    at: CGPoint,
    button: MouseButton,
    click_state: i64,
    flags: u64,
) -> Result<CFRetained<CGEvent>, PostErr> {
    let right = button == MouseButton::Right;
    let (ty, which) = match (kind, right) {
        (MouseKind::Move | MouseKind::Restore, _) => (CGEventType::MouseMoved, CGMouseButton::Left),
        (MouseKind::Down, false) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
        (MouseKind::Up, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
        (MouseKind::Drag, false) => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
        (MouseKind::Down, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
        (MouseKind::Up, true) => (CGEventType::RightMouseUp, CGMouseButton::Right),
        (MouseKind::Drag, true) => (CGEventType::RightMouseDragged, CGMouseButton::Right),
    };
    let e = CGEvent::new_mouse_event(source, ty, at, which).ok_or(PostErr)?;
    CGEvent::set_flags(Some(&e), CGEventFlags::from_bits_retain(flags));
    // A new event is a first click; the second of a double click has to say so.
    if matches!(kind, MouseKind::Down | MouseKind::Up) {
        CGEvent::set_integer_value_field(Some(&e), CGEventField::MouseEventClickState, click_state);
    }
    Ok(e)
}

/// A turn of the wheel at a global point, in lines, without modifiers: a held shift would turn it sideways, a held
/// cmd or ctrl would zoom.
fn wheel_event(
    source: Option<&CGEventSource>,
    at: CGPoint,
    dx: i32,
    dy: i32,
) -> Result<CFRetained<CGEvent>, PostErr> {
    let e = CGEvent::new_scroll_wheel_event2(source, CGScrollEventUnit::Line, 2, dy, dx, 0)
        .ok_or(PostErr)?;
    CGEvent::set_flags(Some(&e), CGEventFlags::empty());
    CGEvent::set_location(Some(&e), at);
    Ok(e)
}

/// A keyboard event for a `Key` or `Unicode` kind (any other kind is no keyboard event), made from `source`
/// (`None`: the default one, which takes the modifiers held right now; `own_source` does not).
fn keyboard_event(
    kind: &RawEvent,
    source: Option<&CGEventSource>,
) -> Result<CFRetained<CGEvent>, PostErr> {
    match kind {
        RawEvent::Key { code, down, flags } => {
            let e = CGEvent::new_keyboard_event(source, *code, *down).ok_or(PostErr)?;
            CGEvent::set_flags(Some(&e), CGEventFlags::from_bits_retain(*flags));
            Ok(e)
        }
        RawEvent::Unicode { text, down } => {
            let e = CGEvent::new_keyboard_event(source, 0, *down).ok_or(PostErr)?;
            // A fresh event takes the modifiers held right now; typed text must not.
            CGEvent::set_flags(Some(&e), CGEventFlags::empty());
            let units: Vec<u16> = text.encode_utf16().collect();
            // SAFETY: `units` outlives the call and holds `units.len()` UTF-16 units.
            unsafe {
                CGEvent::keyboard_set_unicode_string(Some(&e), units.len() as _, units.as_ptr())
            };
            Ok(e)
        }
        _ => Err(PostErr),
    }
}

/// The search panel is at least this big; Spotlight's menu bar item (a window of the same process) is not.
const SPOTLIGHT_MIN_PANEL: (f64, f64) = (300.0, 40.0);

/// The pid of the app that has the keyboard right now: the system-wide `AXFocusedApplication`.
fn focused_app_pid() -> Option<i32> {
    // SAFETY: plain constructor; the result is owned by `CFRetained`.
    let system = unsafe { AXUIElement::new_system_wide() };
    // SAFETY: `system` is live.
    unsafe { system.set_messaging_timeout(ACT_TIMEOUT_SECS) };
    let app = copy_attr(&system, &cf("AXFocusedApplication"))
        .ok()?
        .downcast::<AXUIElement>()
        .ok()?;
    let mut pid: i32 = 0;
    // SAFETY: `app` is live and `pid` is a valid out-pointer.
    let err = unsafe { app.pid(NonNull::from(&mut pid)) };
    (err == AXError::Success).then_some(pid)
}

/// What holds the keyboard inside the app `pid`.
fn keyboard_in(pid: i32) -> KeyboardIn {
    let child = |el: &AXUIElement, name: &str| {
        copy_attr(el, &cf(name))
            .ok()?
            .downcast::<AXUIElement>()
            .ok()
    };
    let subrole_is = |el: &AXUIElement, want: &str| {
        copy_attr(el, &cf("AXSubrole"))
            .ok()
            .and_then(|v| v.downcast::<CFString>().ok())
            .is_some_and(|s| s.to_string() == want)
    };
    let Some(element) = child(&app_element(pid), "AXFocusedUIElement") else {
        return KeyboardIn::default();
    };
    KeyboardIn {
        search_field: subrole_is(&element, "AXSearchField"),
        system_dialog: child(&element, "AXWindow")
            .is_some_and(|w| subrole_is(&w, "AXSystemDialog")),
    }
}

/// Does Spotlight have the keyboard? The system-wide focused application owns the search panel (a panel
/// that is on screen but under a window the user clicked into does not take keys, and the text would go
/// to that window), and a visible (alpha > 0) window of it is the search panel by owner, layer and focus
/// (`is_spotlight_panel`) and size (not its menu bar item). The window list alone is not enough: the panel
/// does not make Spotlight the front application, and it can stay on screen without the keyboard.
fn spotlight_panel_up() -> bool {
    let Some(focused) = focused_app_pid() else {
        return false;
    };
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(options, 0) else {
        return false;
    };
    // SAFETY: the window list is documented as an array of window dictionaries keyed by strings.
    let list =
        unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(list) };
    let num = |d: &CFDictionary<CFString, CFType>, key: &CFString| {
        d.get(key)?.downcast_ref::<CFNumber>()?.as_f64()
    };
    let (w_key, h_key) = (CFString::from_str("Width"), CFString::from_str("Height"));
    // Only windows of the focused process are looked at.
    let bundle = NSRunningApplication::runningApplicationWithProcessIdentifier(focused)
        .and_then(|a| a.bundleIdentifier())
        .map(|b| b.to_string());
    let Some(bundle) = bundle else {
        return false;
    };
    let keyboard = keyboard_in(focused);
    for win in list.to_vec().iter() {
        // SAFETY: reading CoreGraphics string constants.
        let (k_pid, k_bounds) = unsafe { (kCGWindowOwnerPID, kCGWindowBounds) };
        let Some(pid) = num(win, k_pid).map(|p| p as i32) else {
            continue;
        };
        if pid != focused {
            continue;
        }
        // SAFETY: reading a CoreGraphics string constant. Absent means opaque.
        if num(win, unsafe { kCGWindowAlpha }).unwrap_or(1.0) <= 0.0 {
            continue;
        }
        let Some(bounds) = win
            .get(k_bounds)
            .and_then(|b| b.downcast::<CFDictionary>().ok())
        else {
            continue;
        };
        // SAFETY: the bounds of a window are a dictionary of `X`/`Y`/`Width`/`Height` numbers.
        let bounds =
            unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(bounds) };
        let (Some(w), Some(h)) = (num(&bounds, &w_key), num(&bounds, &h_key)) else {
            continue;
        };
        if w < SPOTLIGHT_MIN_PANEL.0 || h < SPOTLIGHT_MIN_PANEL.1 {
            continue;
        }
        // SAFETY: reading a CoreGraphics string constant. Absent means an ordinary window.
        let layer = num(win, unsafe { kCGWindowLayer }).unwrap_or(0.0) as i64;
        if is_spotlight_panel(&bundle, layer, keyboard) {
            return true;
        }
    }
    false
}

/// A node holding only what `identity_of` reads.
fn mini_node(id: u32, parent: Option<u32>, a: &RawAttrs) -> Node {
    Node {
        id: NodeId(id),
        parent: parent.map(NodeId),
        children: Vec::new(),
        role: a.role.clone(),
        subrole: a.subrole.clone(),
        title: a.title.clone(),
        desc: a.desc.clone(),
        identifier: a.identifier.clone(),
        value: None,
        actions: Vec::new(),
        selected: false,
        frame: a.frame,
    }
}

fn cf(s: &str) -> CFRetained<CFString> {
    CFString::from_str(s)
}

fn perform(el: &AXUIElement, action: &str) -> i32 {
    // SAFETY: `el` and the action name are live for the call.
    unsafe { el.perform_action(&cf(action)) }.0
}

fn set_attr(el: &AXUIElement, name: &str, value: &CFType) -> i32 {
    // SAFETY: `el`, the attribute name and the value are live for the call.
    unsafe { el.set_attribute_value(&cf(name), value) }.0
}

fn attr_string(el: &AXUIElement, name: &str) -> Option<String> {
    copy_attr(el, &cf(name))
        .ok()?
        .downcast_ref::<CFString>()
        .map(ToString::to_string)
}

fn attr_element(el: &AXUIElement, name: &str) -> Option<CFRetained<AXUIElement>> {
    copy_attr(el, &cf(name))
        .ok()?
        .downcast::<AXUIElement>()
        .ok()
}

fn value_settable(el: &AXUIElement) -> bool {
    // `Boolean` of the C API is an unsigned char.
    let mut settable: u8 = 0;
    // SAFETY: `el` and the name are live; `settable` is a valid out-pointer.
    let err = unsafe { el.is_attribute_settable(&cf("AXValue"), NonNull::from(&mut settable)) };
    err == AXError::Success && settable != 0
}

/// `AXSelectedTextRange` as `Some(has a non-empty selection)`; `None` when it cannot be read (an
/// unseen selection must never be typed over).
fn has_selection(el: &AXUIElement) -> Option<bool> {
    selection_state(
        selected_range(el).map_or(RangeRead::Unreadable, |r| RangeRead::Length(r.length)),
    )
}

fn selected_range(el: &AXUIElement) -> Option<CFRange> {
    let read = copy_attr(el, &cf("AXSelectedTextRange")).ok()?;
    let mut out = CFRange {
        location: 0,
        length: 0,
    };
    // SAFETY: `out` is a writable `CFRange`, the layout `kAXValueTypeCFRange` stores.
    let ok = unsafe {
        read.downcast_ref::<AXValue>()?
            .value(AXValueType::CFRange, NonNull::from(&mut out).cast())
    };
    ok.then_some(out)
}

/// The live AX tree for `focus_matches`. Every read gets `ACT_TIMEOUT_SECS`; an unreadable parent,
/// role or editability counts as "not that" (so a match is never assumed).
struct AxFocusTree;

impl AxFocusTree {
    fn timed(el: &AXUIElement) -> &AXUIElement {
        // SAFETY: `el` is live; the call only stores a float in the reference.
        unsafe { el.set_messaging_timeout(ACT_TIMEOUT_SECS) };
        el
    }
}

impl FocusTree for AxFocusTree {
    type El = CFRetained<AXUIElement>;

    fn same(&self, a: &Self::El, b: &Self::El) -> bool {
        CFEqual(Some(a.as_ref()), Some(b.as_ref()))
    }

    fn parent(&self, el: &Self::El) -> Option<Self::El> {
        parent_of(Self::timed(el))
    }

    fn role(&self, el: &Self::El) -> String {
        attr_string(Self::timed(el), "AXRole").unwrap_or_default()
    }

    /// A text box, as `actuate::is_text_box` says it: a text area / field / combo box (a Chromium
    /// `contenteditable` role=textbox is an `AXTextArea`), or any element whose value can be set, except
    /// the roles that never take typed text (range controls and the page itself).
    ///
    /// The gap to `is_text_box`: that predicate also wants no `press` action and a readable selection
    /// for a non-text role. Here only the role and `AXValue` settable are read, on purpose: a focus
    /// that sits inside a rich-text box often cannot report a selection until it is focused, and a
    /// containment match must not fail on that. Deliberately not "has a selection range" alone, which
    /// plain page text reports too.
    fn is_editable(&self, el: &Self::El) -> bool {
        let el = Self::timed(el);
        match attr_string(el, "AXRole").as_deref() {
            Some(role) if is_text_role(role) || is_typed_value(role) => true,
            Some(role) if is_non_text_role(role) => false,
            _ => value_settable(el),
        }
    }
}

/// The topmost accessibility element at a global point, whichever app it belongs to.
pub(super) fn element_at(x: f64, y: f64) -> Option<CFRetained<AXUIElement>> {
    // SAFETY: plain constructor; the result is owned by `CFRetained`.
    let system = unsafe { AXUIElement::new_system_wide() };
    // SAFETY: `system` is live.
    unsafe { system.set_messaging_timeout(ACT_TIMEOUT_SECS) };
    let mut out: *const AXUIElement = ptr::null();
    // SAFETY: `system` is live and `out` is a valid out-pointer.
    let err =
        unsafe { system.copy_element_at_position(x as f32, y as f32, NonNull::from(&mut out)) };
    if err != AXError::Success {
        return None;
    }
    // SAFETY: `copy_element_at_position` returned `Success`, so `out` is an owned element or null.
    unsafe { take(out) }
}

/// Most levels between the focused element and the panel it is in.
const FILE_PANEL_STEPS: usize = 25;

/// The app's focused element, with a sane messaging timeout; `None` when there is none or it cannot
/// be read.
fn focused_element(pid: i32) -> Option<CFRetained<AXUIElement>> {
    match read_app_focus(&app_element(pid)) {
        FocusRead::Element(el) => {
            // SAFETY: `el` is live.
            unsafe { el.set_messaging_timeout(ACT_TIMEOUT_SECS) };
            Some(el)
        }
        FocusRead::Nothing | FocusRead::Unreadable => None,
    }
}

/// Is `el` the same element as `ancestor` or at most `FOCUS_PARENT_STEPS` parent steps below it?
fn is_same_or_inside(el: &CFRetained<AXUIElement>, ancestor: &AXUIElement) -> bool {
    let mut cur = el.clone();
    for _ in 0..=FOCUS_PARENT_STEPS {
        if CFEqual(Some(cur.as_ref()), Some(ancestor.as_ref())) {
            return true;
        }
        match parent_of(AxFocusTree::timed(&cur)) {
            Some(p) => cur = p,
            None => return false,
        }
    }
    false
}

fn app_element(pid: i32) -> CFRetained<AXUIElement> {
    // SAFETY: plain constructor; the result is owned by `CFRetained`.
    let app = unsafe { AXUIElement::new_application(pid) };
    // SAFETY: `app` is live.
    unsafe { app.set_messaging_timeout(ACT_TIMEOUT_SECS) };
    app
}

/// `AXChildren` of a menu element with a sane timeout. No children attribute is "no children"; any
/// other failure is the raw `AXError` code.
fn menu_children(el: &AXUIElement) -> Result<Vec<AxElement>, i32> {
    // SAFETY: `el` is live; the call only stores a float in the reference.
    unsafe { el.set_messaging_timeout(ACT_TIMEOUT_SECS) };
    match copy_array(el, &cf("AXChildren")) {
        Ok(a) => Ok(elements_of(&a)),
        Err(AXError::NoValue | AXError::AttributeUnsupported) => Ok(Vec::new()),
        Err(e) => Err(e.0),
    }
}

/// Items of a menu bar or of the menu under a (bar) item. A menu item holds one `AXMenu` whose
/// children are the entries. Every returned entry has its own messaging timeout: the walker
/// leaves a deadline-sized one on elements it read, and these were never read by it.
fn menu_entries(el: &AXUIElement) -> Result<Vec<AxElement>, i32> {
    let mut entries = menu_children(el)?;
    if let [only] = entries.as_slice() {
        // SAFETY: `only` is live.
        unsafe { only.0.set_messaging_timeout(ACT_TIMEOUT_SECS) };
        if attr_string(&only.0, "AXRole").as_deref() == Some("AXMenu") {
            entries = menu_children(&only.0)?;
        }
    }
    for e in &entries {
        // SAFETY: `e` is live.
        unsafe { e.0.set_messaging_timeout(ACT_TIMEOUT_SECS) };
    }
    Ok(entries)
}

/// Does the menu entry hold an `AXMenu` child (a submenu)?
fn has_submenu(item: &AXUIElement) -> Result<bool, i32> {
    let kids = menu_children(item)?;
    Ok(kids.iter().any(|k| {
        // SAFETY: `k` is live.
        unsafe { k.0.set_messaging_timeout(ACT_TIMEOUT_SECS) };
        attr_string(&k.0, "AXRole").as_deref() == Some("AXMenu")
    }))
}

/// Finds the entry titled `wanted` under `current`. The submenu question is only asked (and its read
/// failure only reported) when `need_submenu`, i.e. for an item that must open the next level.
fn menu_lookup(
    current: &AXUIElement,
    wanted: &str,
    need_submenu: bool,
) -> (MenuLookup, Option<AxElement>) {
    let entries = match menu_entries(current) {
        Ok(e) => e,
        Err(code) => return (MenuLookup::ReadFailed(code), None),
    };
    let Some(item) = entries
        .into_iter()
        .find(|c| attr_string(&c.0, "AXTitle").is_some_and(|t| title_matches(&t, wanted)))
    else {
        return (MenuLookup::Missing, None);
    };
    let greyed = || {
        copy_attr(&item.0, &cf("AXEnabled"))
            .is_ok_and(|v| v.downcast_ref::<CFBoolean>().is_some_and(|b| !b.as_bool()))
    };
    // The entry that is to run: pressed while greyed out it does nothing and says nothing.
    if !need_submenu && greyed() {
        return (MenuLookup::Disabled, None);
    }
    let submenu = if need_submenu {
        match has_submenu(&item.0) {
            Ok(s) => s,
            Err(code) => return (MenuLookup::ReadFailed(code), None),
        }
    } else {
        false
    };
    (
        MenuLookup::Found {
            has_submenu: submenu,
        },
        Some(item),
    )
}

/// Closes the menus a failed menu path opened, innermost first (best effort).
fn cancel_menus(opened: &[CFRetained<AXUIElement>]) {
    for item in opened.iter().rev() {
        perform(item, "AXCancel");
    }
}

impl ActOs for MacAct {
    fn own_pid(&self) -> i32 {
        std::process::id() as i32
    }

    fn bound_pid(&self) -> i32 {
        self.pid
    }

    /// `focus_matches` of `AXFocusedUIElement` of the bound app and `elements[n]`: the same element
    /// (CFEqual), or the one stands inside the other as Chromium reports it. "No focused element" is
    /// `false`; any read error is `Err` (the actuator then fails closed).
    fn focus_is(&self, n: NodeId) -> Result<bool, ReadErr> {
        let el = self.element(n).ok_or(ReadErr::Gone)?;
        match read_app_focus(&app_element(self.pid)) {
            FocusRead::Nothing => Ok(false),
            FocusRead::Unreadable => Err(ReadErr::Other(AXError::Failure.0)),
            FocusRead::Element(focused) => Ok(focus_matches(&AxFocusTree, &focused, &el.0)),
        }
    }

    /// `AXSelectedTextRange` of the element, read now (after it was focused).
    fn has_selection(&self, n: NodeId) -> Option<bool> {
        has_selection(self.el(n)?)
    }

    fn select_range(&self, n: NodeId, at: usize, len: usize) -> i32 {
        let Some(e) = self.el(n) else {
            return AXError::InvalidUIElement.0;
        };
        let mut range = CFRange {
            location: at as isize,
            length: len as isize,
        };
        // SAFETY: `range` is a live `CFRange`, the layout `kAXValueTypeCFRange` copies from the pointer.
        let value = unsafe { AXValue::new(AXValueType::CFRange, NonNull::from(&mut range).cast()) };
        value.map_or(AXError::Failure.0, |v| {
            set_attr(e, "AXSelectedTextRange", v.as_ref())
        })
    }

    fn selected_range(&self, n: NodeId) -> Option<(usize, usize)> {
        let r = selected_range(self.el(n)?)?;
        Some((r.location.try_into().ok()?, r.length.try_into().ok()?))
    }

    /// The keys reach the app's focused element; when that is not the element itself the focus matched
    /// by containment (Chromium's inner element of a text box, or a paragraph in a focused editable).
    /// A focus that cannot be read now (it was matched a moment ago by `poll_focus`) is `Focused`, not
    /// `Target`: `focused_takes_text` then fails closed instead of trusting the target's own facts for
    /// keys that may go elsewhere.
    fn key_receiver(&self, n: NodeId) -> KeyReceiver {
        match (self.element(n), focused_element(self.pid)) {
            (Some(el), Some(f)) if CFEqual(Some(f.as_ref()), Some(el.0.as_ref())) => {
                KeyReceiver::Target
            }
            (Some(_), _) => KeyReceiver::Focused,
            (None, _) => KeyReceiver::Target,
        }
    }

    fn focused_has_selection(&self) -> Option<bool> {
        let f = focused_element(self.pid)?;
        has_selection(&f)
    }

    fn focused_selection(&self) -> Option<TextSelection> {
        let f = focused_element(self.pid)?;
        let r = selected_range(&f)?;
        let at = usize::try_from(r.location).ok()?;
        let len = usize::try_from(r.length).ok()?;
        let text = if len == 0 {
            String::new()
        } else {
            attr_string(&f, "AXSelectedText").or_else(|| {
                let units: Vec<u16> = attr_string(&f, "AXValue")?.encode_utf16().collect();
                String::from_utf16(units.get(at..at.checked_add(len)?)?).ok()
            })?
        };
        Some(TextSelection { at, len, text })
    }

    fn read_focused_value(&self) -> Option<String> {
        let f = focused_element(self.pid)?;
        attr_string(&f, "AXValue")
    }

    /// The app's focused element takes typed text: a text role, a date or number that has the keyboard, or (not a range or page role) a
    /// settable value with no `AXPress`, like `actuate::is_text_box` minus the selection read (a rich-text
    /// box often has none until typed into). Fails closed: nothing focused, a role that cannot be read
    /// or is empty, or an action list that cannot be read (any AX error): no.
    fn focused_takes_text(&self) -> bool {
        let Some(f) = focused_element(self.pid) else {
            return false;
        };
        let Some(role) = attr_string(&f, "AXRole").filter(|r| !r.is_empty()) else {
            return false;
        };
        if is_text_role(&role) || is_typed_value(&role) {
            return true;
        }
        if is_non_text_role(&role) {
            return false;
        }
        value_settable(&f)
            && action_names_strict(&f).is_ok_and(|actions| !actions.iter().any(|a| a == "AXPress"))
    }

    fn hit_within(&self, x: f64, y: f64, n: NodeId) -> Option<bool> {
        let hit = element_at(x, y)?;
        let el = self.element(n)?;
        Some(is_same_or_inside(&hit, &el.0))
    }

    fn may_continue(&self) -> Result<(), RefuseReason> {
        (self.gate)()
    }

    fn holds(&self) -> Option<(&Holds, Gate)> {
        Some((self.holds.as_deref()?, self.gate.clone()))
    }

    fn read_target(&self, n: NodeId) -> Result<LiveTarget, ReadErr> {
        let read = |n| {
            let el = self.element(n).ok_or(ReadErr::Gone)?;
            self.ax.read(el, Instant::now() + READ_TIMEOUT)
        };
        let attrs = match read(n) {
            Err(ReadErr::Gone) => {
                let until = Instant::now() + READ_TIMEOUT;
                let el = find_again(&self.ax, &self.snap.nodes, &self.elements, n, until)
                    .ok_or(ReadErr::Gone)?;
                let cell = self.again.get(n.0 as usize).ok_or(ReadErr::Gone)?;
                let _ = cell.set(el);
                crate::atlas::logfile::line("[atlas-act] target was gone, found again");
                read(n)?
            }
            r => r?,
        };
        // `read` leaves a deadline-sized timeout on the element.
        let e = self.el(n).ok_or(ReadErr::Gone)?;
        let mut actions: Vec<String> = Vec::new();
        for short in attrs.actions.iter().filter_map(|raw| short_action(raw)) {
            if !actions.iter().any(|a| a == short) {
                actions.push(short.to_string());
            }
        }
        let facts = TargetFacts {
            role: attrs.role.clone(),
            subrole: attrs.subrole.clone(),
            actions,
            settable: value_settable(e),
            in_web_area: inside_web_area(&self.snap, n),
            app_kind: self.app_kind,
            focused: attrs.focused,
            has_selection: has_selection(e),
            frame: attrs.frame,
            // Only a group without `press` can reach the click fallback and be judged a container.
            has_pressable_children: attrs.role == "AXGroup"
                && !attrs
                    .actions
                    .iter()
                    .any(|a| short_action(a) == Some("press"))
                && self.has_pressable_child(n),
        };
        let anchor = self.live_anchor(n, &attrs);
        Ok(LiveTarget { facts, anchor })
    }

    /// The focused element of the app is a secure field. A focused element that cannot be read at
    /// all fails closed (`true`); "nothing is focused" is not secure.
    fn secure_focus(&self, pid: i32) -> bool {
        match read_app_focus(&app_element(pid)) {
            FocusRead::Nothing => false,
            FocusRead::Unreadable => true,
            FocusRead::Element(el) => {
                // SAFETY: `el` is live.
                unsafe { el.set_messaging_timeout(ACT_TIMEOUT_SECS) };
                // Fails closed on a role/subrole that cannot be read.
                is_secure(&el)
            }
        }
    }

    fn window_frame(&self, pid: i32) -> Option<Rect> {
        let win = self.ax.root(pid).ok()?;
        self.ax
            .read(&win, Instant::now() + READ_TIMEOUT)
            .ok()?
            .frame
    }

    /// Pid of the topmost accessibility element at the point, whichever app it belongs to.
    fn element_pid_at(&self, x: f64, y: f64) -> Option<i32> {
        let hit = element_at(x, y)?;
        let mut pid: i32 = 0;
        // SAFETY: `hit` is live and `pid` is a valid out-pointer.
        let err = unsafe { hit.pid(NonNull::from(&mut pid)) };
        (err == AXError::Success).then_some(pid)
    }

    fn system_ui_at(&self, x: f64, y: f64) -> Option<SystemUi> {
        let hit = element_at(x, y)?;
        let mut pid: i32 = 0;
        // SAFETY: `hit` is live and `pid` is a valid out-pointer.
        if unsafe { hit.pid(NonNull::from(&mut pid)) } != AXError::Success {
            return None;
        }
        let bundle = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?
            .bundleIdentifier()?
            .to_string();
        if !SYSTEM_UI_BUNDLES.contains(&bundle.as_str()) {
            return None;
        }
        let mut ui = SystemUi {
            secure: is_secure(&hit),
            labels: Vec::new(),
        };
        let mut at = Some(hit);
        for _ in 0..SYSTEM_UI_LABEL_STEPS {
            let Some(el) = at else { break };
            // SAFETY: `el` is live; the call only stores a float in the reference.
            unsafe { el.set_messaging_timeout(ACT_TIMEOUT_SECS) };
            ui.labels.extend(
                ["AXTitle", "AXDescription"]
                    .into_iter()
                    .filter_map(|a| attr_string(&el, a)),
            );
            at = parent_of(&el);
        }
        Some(ui)
    }

    fn ax_press(&self, n: NodeId) -> i32 {
        self.el(n)
            .map_or(AXError::InvalidUIElement.0, |e| perform(e, "AXPress"))
    }

    fn ax_show_menu(&self, n: NodeId) -> i32 {
        self.el(n)
            .map_or(AXError::InvalidUIElement.0, |e| perform(e, "AXShowMenu"))
    }

    fn menu_open(&self, n: Option<NodeId>) -> bool {
        self.open_menu(n).is_some()
    }

    fn ax_cancel_menu(&self, n: Option<NodeId>) -> i32 {
        self.open_menu(n)
            .map_or(AXError::InvalidUIElement.0, |m| perform(&m.0, "AXCancel"))
    }

    /// Brings the app to the front (`AXFrontmost`), then raises the window: the node's element, or
    /// the app's focused window.
    fn ax_raise(&self, pid: i32, n: Option<NodeId>) -> i32 {
        let app = app_element(pid);
        let front = set_attr(&app, "AXFrontmost", CFBoolean::new(true).as_ref());
        let window = match n {
            Some(n) => self.el(n).map(|e| e.retain()),
            None => self.ax.root(pid).ok().map(|w| w.0),
        };
        match window {
            Some(w) => {
                // SAFETY: `w` is live.
                unsafe { w.set_messaging_timeout(ACT_TIMEOUT_SECS) };
                perform(&w, "AXRaise")
            }
            None => front,
        }
    }

    fn ax_set_value(&self, n: NodeId, text: &str) -> i32 {
        self.el(n).map_or(AXError::InvalidUIElement.0, |e| {
            set_attr(e, "AXValue", cf(text).as_ref())
        })
    }

    fn ax_focus(&self, n: NodeId) -> i32 {
        self.el(n).map_or(AXError::InvalidUIElement.0, |e| {
            set_attr(e, "AXFocused", CFBoolean::new(true).as_ref())
        })
    }

    /// Walks the app's `AXMenuBar`: every item but the last must hold a submenu and is pressed to open
    /// it, the last is pressed to run it (`menu_step` decides; a leaf in the middle of the path is never
    /// pressed). An item that is not there is `InvalidUIElement`, a failed read passes its code
    /// through; any abort closes the menus opened so far.
    fn ax_menu_path(&self, pid: i32, items: &[String]) -> i32 {
        let not_found = AXError::InvalidUIElement.0;
        let Some(bar) = attr_element(&app_element(pid), "AXMenuBar") else {
            return not_found;
        };
        let mut current = bar;
        let mut opened: Vec<CFRetained<AXUIElement>> = Vec::new();
        for (i, wanted) in items.iter().enumerate() {
            let is_last = i + 1 == items.len();
            let mut attempt = 0;
            let (step, item) = loop {
                let (lookup, item) = menu_lookup(&current, wanted, !is_last);
                // A submenu fills in a moment after its parent was pressed: only those levels retry.
                if lookup == MenuLookup::Missing && i > 0 && attempt + 1 < MENU_POLLS {
                    attempt += 1;
                    std::thread::sleep(MENU_POLL);
                    continue;
                }
                break (menu_step(is_last, &lookup), item);
            };
            let descend = match step {
                MenuStep::Press { descend } => descend,
                MenuStep::Abort(code) => {
                    cancel_menus(&opened);
                    return code;
                }
            };
            // `Press` only comes from a `Found` lookup, which always carries the entry.
            let Some(item) = item else {
                cancel_menus(&opened);
                return not_found;
            };
            let code = perform(&item.0, "AXPress");
            if code != 0 {
                cancel_menus(&opened);
                return code;
            }
            if !descend {
                return 0;
            }
            opened.push(item.0.clone());
            current = item.0;
        }
        not_found
    }

    fn read_value(&self, n: NodeId) -> Option<String> {
        attr_text(self.el(n)?, "AXValue")
    }

    /// The nearest element around `n`, or `n` itself, that has more than one part in it. Not beyond a few steps: two
    /// numbers in one form are no date (and `date_field.rs` looks whether they fit one).
    fn field_parts(&self, n: NodeId) -> Vec<FieldPart> {
        let deadline = Instant::now() + FIELD_READ;
        let mut at = self.element(n).cloned();
        for _ in 0..=FIELD_STEPS_UP {
            let Some(el) = at else { break };
            let parts = self.typed_parts(&el, deadline);
            if parts.len() > 1 {
                let read = |e: &AxElement| {
                    let text = |name| attr_text(&e.0, name);
                    let number = |name| text(name)?.parse().ok();
                    let names = ["AXTitle", "AXDescription"].map(|n| text(n).unwrap_or_default());
                    FieldPart {
                        label: names.join(" "),
                        min: number("AXMinValue"),
                        max: number("AXMaxValue"),
                        frame: self.ax.read(e, Instant::now() + READ_TIMEOUT).ok()?.frame,
                    }
                    .into()
                };
                let read: Option<Vec<FieldPart>> = parts.iter().map(read).collect();
                *self.field.borrow_mut() = Some((el, parts));
                return read.unwrap_or_default();
            }
            let role = attr_text(&el.0, "AXRole").unwrap_or_default();
            // A whole field without parts: those around it are of another one.
            let whole = is_typed_value(&role) && role != "AXIncrementor";
            if whole || matches!(role.as_str(), "AXWebArea" | "AXWindow") {
                break;
            }
            at = self.ax.parent(&el, deadline);
        }
        *self.field.borrow_mut() = None;
        Vec::new()
    }

    fn part_focus(&self, part: usize) -> i32 {
        self.part(part, |e| {
            set_attr(e, "AXFocused", CFBoolean::new(true).as_ref())
        })
        .unwrap_or(AXError::InvalidUIElement.0)
    }

    fn part_focused(&self, part: usize) -> bool {
        let focused = focused_element(self.pid);
        self.part(part, |e| {
            focused.is_some_and(|f| is_same_or_inside(&f, e))
                || attr_text(e, "AXFocused").is_some_and(|f| f == "true")
        }) == Some(true)
    }

    fn part_set(&self, part: usize, value: &str) -> i32 {
        self.part(part, |e| {
            if !value_settable(e) {
                return AXError::AttributeUnsupported.0;
            }
            // What a part holds is a number where it says one.
            let is_number =
                copy_attr(e, &cf("AXValue")).is_ok_and(|v| v.downcast_ref::<CFNumber>().is_some());
            match value.parse::<i32>() {
                Ok(n) if is_number => set_attr(e, "AXValue", CFNumber::new_i32(n).as_ref()),
                _ => set_attr(e, "AXValue", cf(value).as_ref()),
            }
        })
        .unwrap_or(AXError::InvalidUIElement.0)
    }

    fn part_reads(&self, part: usize) -> Vec<String> {
        self.part(part, |e| {
            let inside = AxElement(e.retain());
            let inside = (self.ax)
                .children(&inside, Instant::now() + READ_TIMEOUT)
                .unwrap_or_default();
            let inside = inside.iter().filter_map(|k| attr_text(&k.0, "AXValue"));
            let own = ["AXValueDescription", "AXValue"];
            let mut reads: Vec<String> = attr_text(e, own[0]).into_iter().collect();
            reads.extend(inside);
            reads.extend(attr_text(e, own[1]));
            reads.retain(|r| !r.trim().is_empty());
            reads
        })
        .unwrap_or_default()
    }

    fn field_focused(&self) -> bool {
        let field = self.field.borrow();
        let (Some(f), Some((whole, _))) = (focused_element(self.pid), field.as_ref()) else {
            return false;
        };
        CFEqual(Some(f.as_ref()), Some(whole.0.as_ref()))
    }

    fn field_reads(&self) -> Vec<String> {
        let field = self.field.borrow();
        let value = field.as_ref().and_then(|(w, _)| attr_text(&w.0, "AXValue"));
        value.into_iter().collect()
    }

    fn date_order(&self) -> [Unit; 3] {
        // SAFETY: plain calls with live arguments; both results are owned (+1) or null.
        let pattern = unsafe {
            let locale = NonNull::new(CFLocaleCopyCurrent()).map(|l| CFRetained::from_raw(l));
            let parts = cf("yMd");
            let locale = locale.as_deref().map_or(ptr::null(), ptr::from_ref);
            NonNull::new(CFDateFormatterCreateDateFormatFromTemplate(
                ptr::null(),
                &parts,
                0,
                locale,
            ))
            .map(|p| CFRetained::from_raw(p))
        };
        order_of(&pattern.map_or_else(|| "M/d/y".to_string(), |p| p.to_string()))
    }

    fn tell_shown(&self, shows: &str) {
        *self.shown.borrow_mut() = Some(shows.to_string());
    }

    fn post(&self, pid: i32, ev: &SyntheticEvent) -> Result<(), PostErr> {
        // Without the grant the post is silently dropped; say so instead of reporting a delivery.
        // SAFETY: plain C call without arguments.
        if !unsafe { AXIsProcessTrusted() } {
            return Err(PostErr);
        }
        let event = match &ev.kind {
            RawEvent::Key { .. } | RawEvent::Unicode { .. } => keyboard_event(&ev.kind, None)?,
            // Chrome takes no wheel event as live input that was posted to a pid. The pointer is on the point
            // already: a `Mouse` event before this one moved it there.
            RawEvent::HidScroll { x, y, dy } => {
                let e = wheel_event(self.pointer.source(), CGPoint { x: *x, y: *y }, 0, *dy)?;
                post_global(&e, ev.tag);
                return Ok(());
            }
            RawEvent::Wheel { x, y, dx, dy } => {
                let e = wheel_event(self.pointer.source(), CGPoint { x: *x, y: *y }, *dx, *dy)?;
                post_global(&e, ev.tag);
                return Ok(());
            }
            RawEvent::Mouse { .. } => return self.pointer.post(ev),
        };
        post_to_app(pid, &event, ev.tag);
        Ok(())
    }

    /// The same launch the target-less path uses (`launch::open_app`: the spoken name resolved to an
    /// installed app, `/usr/bin/open` with a deadline).
    fn open_app(&self, argv: &[String]) -> Result<(), i32> {
        super::launch::open_app(argv)
    }

    fn drain_events(&self) -> Vec<DeskEvent> {
        (self.events)()
    }

    fn spotlight_up(&self) -> bool {
        spotlight_panel_up()
    }

    /// A key or text event through the HID tap (global: whatever has the keyboard gets it, which is
    /// the point of `spotlight`), tagged so the input tap ignores it, from the handle's own source so the modifiers
    /// the user happens to hold do not mix in. Without the Accessibility grant the post is silently dropped:
    /// say so instead.
    fn post_hid(&self, ev: &SyntheticEvent) -> Result<(), PostErr> {
        // SAFETY: plain C call without arguments.
        if !unsafe { AXIsProcessTrusted() } {
            return Err(PostErr);
        }
        let event = keyboard_event(&ev.kind, self.pointer.source())?;
        post_global(&event, ev.tag);
        Ok(())
    }

    /// The pointer a hover moved rests where it is: forget the position saved before the move, so the
    /// handle's `Drop` does not teleport the pointer back later.
    fn keep_pointer(&self) {
        self.pointer.saved.take();
    }

    /// A fresh walk of the app against the snapshot this handle was bound to.
    fn ax_changed(&self) -> Option<bool> {
        let read = || {
            Some(crate::atlas::mac::ax::snapshot_pid(
                self.pid,
                &WalkBudget::default(),
            ))
        };
        match tree_look(&self.snap, read) {
            TreeLook::Same => Some(false),
            TreeLook::Changed(_) => Some(true),
            TreeLook::Unknown => None,
        }
    }

    fn ax_look(&self, within_ms: u64) -> TreeLook {
        let within = Duration::from_millis(within_ms);
        tree_look(&self.snap, || {
            crate::atlas::mac::ax::tree_in_time(self.pid, within)
        })
    }

    fn answers(&self) -> bool {
        crate::atlas::mac::ax::answers(self.pid)
    }

    fn tree_read_ms(&self) -> u64 {
        self.read_ms
    }

    fn in_file_panel(&self, pid: i32) -> bool {
        let id = CFString::from_str("AXIdentifier");
        let mut at = focused_element(pid);
        for _ in 0..FILE_PANEL_STEPS {
            let Some(el) = at else { break };
            let name = copy_attr(AxFocusTree::timed(&el), &id)
                .ok()
                .and_then(|v| v.downcast::<CFString>().ok());
            if name.is_some_and(|n| matches!(n.to_string().as_str(), "save-panel" | "open-panel")) {
                return true;
            }
            at = parent_of(&el);
        }
        false
    }

    /// The window server's frontmost process (`GetFrontProcess`): unlike `NSWorkspace.frontmostApplication`
    /// it is current without a main run loop too.
    fn frontmost_pid(&self) -> Option<i32> {
        super::front_pid()
    }

    /// `AXFrontmost` (what `ax_raise` relies on; `NSRunningApplication` activation is cooperative on
    /// recent macOS and a background caller may not get it) plus `NSRunningApplication` activation,
    /// then up to `ACTIVATE_WAIT` for the app to be in front so the focus and keys that follow land in it.
    /// The code is the `AXFrontmost` write's.
    fn activate(&self, pid: i32) -> i32 {
        if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            let _ = app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows);
        }
        let code = set_attr(
            &app_element(pid),
            "AXFrontmost",
            CFBoolean::new(true).as_ref(),
        );
        let deadline = Instant::now() + ACTIVATE_WAIT;
        while super::front_pid() != Some(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        code
    }

    fn sleep_ms(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Events are only made here, never posted: nothing moves.

    fn field(e: &CGEvent, f: CGEventField) -> i64 {
        CGEvent::integer_value_field(Some(e), f)
    }

    fn click(
        source: Option<&CGEventSource>,
        kind: MouseKind,
        n: i64,
        flags: u64,
    ) -> CFRetained<CGEvent> {
        let at = CGPoint { x: 40.0, y: 50.0 };
        mouse_event(source, kind, at, MouseButton::Left, n, flags).unwrap()
    }

    #[test]
    fn a_mouse_event_says_where_which_button_which_click_and_only_the_modifiers_asked_for() {
        let source = own_source();
        let cmd = CGEventFlags::MaskCommand;
        let down = click(source.as_deref(), MouseKind::Down, 2, cmd.bits());
        assert_eq!(CGEvent::r#type(Some(&down)), CGEventType::LeftMouseDown);
        let at = CGEvent::location(Some(&down));
        assert_eq!((at.x, at.y), (40.0, 50.0));
        assert_eq!(field(&down, CGEventField::MouseEventClickState), 2);
        assert_eq!(CGEvent::flags(Some(&down)), cmd);

        for kind in [MouseKind::Move, MouseKind::Drag, MouseKind::Up] {
            let e = click(source.as_deref(), kind, 1, 0);
            assert_eq!(CGEvent::flags(Some(&e)), CGEventFlags::empty(), "{kind:?}");
        }
        let at = CGPoint { x: 1.0, y: 2.0 };
        for (kind, ty) in [
            (MouseKind::Down, CGEventType::RightMouseDown),
            (MouseKind::Drag, CGEventType::RightMouseDragged),
            (MouseKind::Up, CGEventType::RightMouseUp),
        ] {
            let e = mouse_event(source.as_deref(), kind, at, MouseButton::Right, 1, 0).unwrap();
            assert_eq!(CGEvent::r#type(Some(&e)), ty);
        }
    }

    #[test]
    fn every_source_has_a_state_of_its_own_that_all_its_events_share() {
        let (one, other) = (own_source(), own_source());
        let state = |s: &Option<CFRetained<CGEventSource>>, kind| {
            field(
                &click(s.as_deref(), kind, 1, 0),
                CGEventField::EventSourceStateID,
            )
        };
        let down = state(&one, MouseKind::Down);
        assert_eq!(down, state(&one, MouseKind::Up));
        assert_ne!(down, state(&other, MouseKind::Down));
        for shared in [
            CGEventSourceStateID::CombinedSessionState,
            CGEventSourceStateID::HIDSystemState,
        ] {
            assert_ne!(down, i64::from(shared.0), "the person's keys are in there");
        }
    }

    #[test]
    fn the_wheel_turns_by_lines_at_the_point_without_modifiers() {
        let source = own_source();
        let at = CGPoint { x: 300.0, y: 20.0 };
        let e = wheel_event(source.as_deref(), at, 3, -7).unwrap();
        assert_eq!(field(&e, CGEventField::ScrollWheelEventDeltaAxis1), -7);
        assert_eq!(field(&e, CGEventField::ScrollWheelEventDeltaAxis2), 3);
        assert_eq!(field(&e, CGEventField::ScrollWheelEventIsContinuous), 0);
        let there = CGEvent::location(Some(&e));
        assert_eq!((there.x, there.y), (300.0, 20.0));
        assert_eq!(CGEvent::flags(Some(&e)), CGEventFlags::empty());
    }
}
