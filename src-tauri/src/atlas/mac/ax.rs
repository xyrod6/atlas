//! macOS AX reader: the real `AxNodeSource`, Chromium/Electron enablement and
//! `snapshot_pid`. Public HIServices API only (no `_AX*` SPI).
//!
//! `objc2-application-services` 0.3.2 binds every symbol needed here:
//! `AXUIElementCreateApplication` (`AXUIElement::new_application`), `CopyAttributeValue`,
//! `CopyMultipleAttributeValues`, `SetMessagingTimeout`, `CopyActionNames`,
//! `IsAttributeSettable`, `SetAttributeValue`, `CopyElementAtPosition`, `PerformAction`,
//! `AXIsProcessTrusted`, `AXValueGetValue` (`AXValue::value`) and the `AXObserver*` family.
//! So no `extern "C"` declaration is needed here.
//!
//! The hardware tests (`hw_tests.rs`) use exactly one entry point: `snapshot_pid`.

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::{self, NonNull};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use objc2_app_kit::NSRunningApplication;
use objc2_application_services::{
    AXCopyMultipleAttributeOptions, AXError, AXUIElement, AXValue, AXValueType,
};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFEqual, CFHash, CFNumber, CFRetained, CFString, CFType,
    CGPoint, CGSize, Type,
};

use crate::atlas::actuate::FrontPage;
use crate::atlas::model::{Rect, Snapshot};
use crate::atlas::trigger::Seen;
use crate::atlas::walk::{
    action_names_from_items, attr_attempt_from_codes, classify_app, enable_outcome,
    poll_after_attempt, secure_role_decision, secure_with_one_retry, walk, walk_in_time,
    walk_with_elements, without_its_page, AppFacts, AppKind, AttrProbe, AxNodeSource, EnableCache,
    EnableOutcome, EnablePlan, FocusProbe, InView, RawAttrs, ReadErr, RoleRead, SystemWalkClock,
    WalkBudget, READ_SLICE_MS,
};

const ROLE: usize = 0;
const SUBROLE: usize = 1;
const TITLE: usize = 2;
const DESC: usize = 3;
const IDENT: usize = 4;
const VALUE: usize = 5;
const SELECTED: usize = 6;
const FOCUSED: usize = 7;
const POSITION: usize = 8;
const SIZE: usize = 9;
/// Order matters: the indexes above address the batch result.
const BATCH_ATTRS: [&str; 10] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXIdentifier",
    "AXValue",
    "AXSelected",
    "AXFocused",
    "AXPosition",
    "AXSize",
];

/// How long enablement waits for an `AXWebArea` to appear once a switch got an answer, accepted or
/// declined: some Chromium builds say "no" and turn accessibility on anyway.
const WEB_AREA_WAIT: Duration = Duration::from_secs(2);
const WEB_AREA_POLL_EVERY: Duration = Duration::from_millis(100);
/// Timeout for the application element during root lookup and enablement writes.
const APP_TIMEOUT_SECS: f32 = 1.0;

/// An `AXUIElementRef`, released when the last clone drops.
#[derive(Clone)]
pub struct AxElement(pub(crate) CFRetained<AXUIElement>);

/// The real `AxNodeSource`: batch attribute reads with a per-call messaging timeout.
pub struct MacAx {
    batch: CFRetained<CFArray<CFString>>,
    /// What a trigger looks at (`MacAx::seen`).
    seen: CFRetained<CFArray<CFString>>,
    children: CFRetained<CFString>,
    rows: CFRetained<CFString>,
    visible_rows: CFRetained<CFString>,
    visible_children: CFRetained<CFString>,
    focused_window: CFRetained<CFString>,
    main_window: CFRetained<CFString>,
    windows: CFRetained<CFString>,
    /// The walk's global deadline, when the caller has one: the root lookup (up to three sequential
    /// reads of the application element) must not outlive it.
    walk_deadline: Option<Instant>,
    /// The deadline of a focus probe holds for all of its reads together: no retry.
    in_time: bool,
}

impl MacAx {
    /// The root lookup stops at `deadline` (`ReadErr::Timeout`) and each read of it is capped by what
    /// is left.
    pub fn with_walk_deadline(mut self, deadline: Instant) -> MacAx {
        self.walk_deadline = Some(deadline);
        self
    }

    /// Messaging timeout of one root-lookup read: `APP_TIMEOUT_SECS`, capped by the walk deadline.
    fn root_timeout(&self, app: &AXUIElement) -> Result<(), ReadErr> {
        let mut secs = APP_TIMEOUT_SECS;
        if let Some(d) = self.walk_deadline {
            let left = d.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ReadErr::Timeout);
            }
            secs = secs.min(left.as_secs_f32().max(0.001));
        }
        // SAFETY: `app` is live; the call only stores a float in the reference.
        unsafe { app.set_messaging_timeout(secs) };
        Ok(())
    }

    pub fn new() -> MacAx {
        let names: Vec<CFRetained<CFString>> =
            BATCH_ATTRS.iter().map(|n| CFString::from_str(n)).collect();
        MacAx {
            batch: CFArray::from_retained_objects(&names),
            seen: CFArray::from_retained_objects(
                &["AXRole", "AXTitle", "AXDescription", "AXValue", "AXEnabled"]
                    .map(CFString::from_static_str),
            ),
            children: CFString::from_str("AXChildren"),
            rows: CFString::from_str("AXRows"),
            visible_rows: CFString::from_str("AXVisibleRows"),
            visible_children: CFString::from_str("AXVisibleChildren"),
            focused_window: CFString::from_str("AXFocusedWindow"),
            main_window: CFString::from_str("AXMainWindow"),
            windows: CFString::from_str("AXWindows"),
            walk_deadline: None,
            in_time: false,
        }
    }
}

impl Default for MacAx {
    fn default() -> Self {
        Self::new()
    }
}

pub(super) fn map_err(e: AXError) -> ReadErr {
    match e {
        AXError::CannotComplete => ReadErr::Timeout,
        AXError::InvalidUIElement => ReadErr::Gone,
        AXError::AttributeUnsupported
        | AXError::NoValue
        | AXError::ActionUnsupported
        | AXError::NotImplemented => ReadErr::Unsupported,
        AXError::APIDisabled => ReadErr::Denied,
        other => ReadErr::Other(other.0),
    }
}

impl MacAx {
    /// What a control shows now. `None`: it is gone, or did not answer until `deadline`.
    pub(super) fn seen(&self, el: &AxElement, deadline: Instant) -> Option<Seen> {
        set_timeout(&el.0, deadline);
        let slots = batch_of(&el.0, &self.seen).ok()?;
        // An element without a role is a dead one.
        text(&slots[0])?;
        Some(Seen {
            title: text(&slots[1]).unwrap_or_default(),
            desc: text(&slots[2]).unwrap_or_default(),
            value: text(&slots[3]),
            enabled: matches!(slots[4], Val::Bool(_)).then(|| flag(&slots[4])),
        })
    }
}

/// The values of the attributes `names`, in their order.
fn batch_of(el: &AXUIElement, names: &CFArray<CFString>) -> Result<Vec<Val>, ReadErr> {
    let mut out: *const CFArray = ptr::null();
    // SAFETY: `el` and the attribute array are live; `out` is a valid out-pointer.
    let err = unsafe {
        el.copy_multiple_attribute_values(
            names.as_ref(),
            AXCopyMultipleAttributeOptions::empty(),
            NonNull::from(&mut out),
        )
    };
    if err != AXError::Success {
        return Err(map_err(err));
    }
    // SAFETY: `copy_multiple_attribute_values` returned `Success`, so `out` is an owned `CFArray` or null.
    let arr = unsafe { take(out) }.ok_or(ReadErr::Unsupported)?;
    // SAFETY: the batch result holds one CF object per requested attribute.
    let arr = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(arr) };
    Ok((0..names.len())
        .map(|i| arr.get(i).map_or(Val::Other, |v| decode(&v)))
        .collect())
}

/// Takes ownership of a `Copy*` out-parameter (+1 retained by the callee).
///
/// # Safety
/// `raw` must be null or an owned (+1) reference to a live CF object whose type is `T`, as an AX
/// `Copy*` call that returned `Success` leaves in its out-parameter, and nothing else may release it.
pub(super) unsafe fn take<T: Type>(raw: *const T) -> Option<CFRetained<T>> {
    // SAFETY: the caller promises ownership and the type (see above); `CFRetained` releases on drop.
    NonNull::new(raw as *mut T).map(|p| unsafe { CFRetained::from_raw(p) })
}

/// `AXUIElementSetMessagingTimeout` from the call deadline. 0 would mean "global default", so
/// the value is clamped to 1 ms.
pub(super) fn set_timeout(el: &AXUIElement, deadline: Instant) {
    let secs = deadline
        .saturating_duration_since(Instant::now())
        .as_secs_f32()
        .max(0.001);
    // SAFETY: `el` is a live AXUIElement; the call only stores a float in the reference.
    unsafe { el.set_messaging_timeout(secs) };
}

pub(super) fn copy_attr(el: &AXUIElement, name: &CFString) -> Result<CFRetained<CFType>, AXError> {
    let mut out: *const CFType = ptr::null();
    // SAFETY: `el` and `name` are live; `out` is a valid out-pointer for the call.
    let err = unsafe { el.copy_attribute_value(name, NonNull::from(&mut out)) };
    if err != AXError::Success {
        return Err(err);
    }
    // SAFETY: `copy_attribute_value` returned `Success`, so `out` is an owned `CFType` or null.
    unsafe { take(out) }.ok_or(AXError::NoValue)
}

/// One string attribute as the secure-field decision wants it: the AX error code decides between
/// "the element has no such attribute" and "the read failed". `None` is `CannotComplete`, the app not
/// answering in time, which the caller may retry.
fn attr_probe_checked(el: &AXUIElement, name: &str) -> Option<AttrProbe> {
    match copy_attr(el, &CFString::from_str(name)) {
        Ok(v) => Some(
            v.downcast_ref::<CFString>()
                .map_or(AttrProbe::NonString, |s| AttrProbe::Text(s.to_string())),
        ),
        Err(AXError::CannotComplete) => None,
        Err(e) => Some(AttrProbe::from_ax_code(e.0)),
    }
}

/// `AXRole` and `AXSubrole` of `el`, read separately; either timing out is `TimedOut`. Each has the timeout that
/// `el` was given, or with `until` both together end then.
fn role_read(el: &AXUIElement, until: Option<Instant>) -> RoleRead {
    let probe = |name| {
        if let Some(end) = until {
            set_timeout(el, end);
        }
        attr_probe_checked(el, name)
    };
    match (probe("AXRole"), probe("AXSubrole")) {
        (Some(role), Some(subrole)) => RoleRead::Probed { role, subrole },
        _ => RoleRead::TimedOut,
    }
}

/// Is `el` a secure text field? Fails closed on any role/subrole read error (`secure_role_decision`);
/// a read that timed out is repeated once first (a busy Chromium app misses the odd slice).
pub(super) fn is_secure(el: &AXUIElement) -> bool {
    secure_with_one_retry(|| role_read(el, None))
}

/// `AXParent` of `el`, `None` when it has none or the read fails. The messaging timeout is the caller's.
pub(super) fn parent_of(el: &AXUIElement) -> Option<CFRetained<AXUIElement>> {
    copy_attr(el, &CFString::from_str("AXParent"))
        .ok()?
        .downcast::<AXUIElement>()
        .ok()
}

/// The front window of the app and its title, read now; the walk starts at the same window. `None`: not readable.
pub(super) fn front_page(pid: i32) -> Option<FrontPage> {
    let deadline = Instant::now() + Duration::from_millis(READ_SLICE_MS);
    // SAFETY: plain constructor; the result is owned by `CFRetained`.
    let app = unsafe { AXUIElement::new_application(pid) };
    set_timeout(&app, deadline);
    let window = copy_attr(&app, &CFString::from_str("AXFocusedWindow"))
        .ok()?
        .downcast::<AXUIElement>()
        .ok()?;
    set_timeout(&window, deadline);
    let title = copy_attr(&window, &CFString::from_str("AXTitle"))
        .ok()?
        .downcast::<CFString>()
        .ok()?;
    let address = copy_attr(&window, &CFString::from_str("AXDocument"))
        .ok()
        .and_then(|v| v.downcast::<CFString>().ok());
    Some(FrontPage {
        window: CFHash(Some(window.as_ref())) as u64,
        title: title.to_string(),
        address: address.map(|a| a.to_string()),
    })
}

/// The app's `AXFocusedUIElement`, as the safety checks want it.
pub(super) enum FocusRead {
    /// `NoValue` / `AttributeUnsupported`: the app reports no focused element.
    Nothing,
    Element(CFRetained<AXUIElement>),
    /// Any other error, or something that is not an element: fail closed.
    Unreadable,
}

/// Reads `AXFocusedUIElement` of the application element `app` (its messaging timeout is the caller's).
pub(super) fn read_app_focus(app: &AXUIElement) -> FocusRead {
    match copy_attr(app, &CFString::from_str("AXFocusedUIElement")) {
        Ok(v) => v
            .downcast::<AXUIElement>()
            .map_or(FocusRead::Unreadable, FocusRead::Element),
        Err(AXError::NoValue | AXError::AttributeUnsupported) => FocusRead::Nothing,
        Err(_) => FocusRead::Unreadable,
    }
}

/// An attribute that holds an array, as `CFArray<CFType>`.
pub(super) fn copy_array(
    el: &AXUIElement,
    name: &CFString,
) -> Result<CFRetained<CFArray<CFType>>, AXError> {
    let v = copy_attr(el, name)?;
    let arr = v
        .downcast::<CFArray>()
        .map_err(|_| AXError::IllegalArgument)?;
    // SAFETY: AX array attributes hold CF objects, never NULL.
    Ok(unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(arr) })
}

pub(super) fn elements_of(arr: &CFArray<CFType>) -> Vec<AxElement> {
    (0..arr.len())
        .filter_map(|i| arr.get(i))
        .filter_map(|v| v.downcast::<AXUIElement>().ok())
        .map(AxElement)
        .collect()
}

/// One decoded slot of a batch result.
enum Val {
    Text(String),
    Bool(bool),
    Point(CGPoint),
    Size(CGSize),
    /// The slot holds an `AXValue` of type `kAXValueAXErrorType` (attribute missing or failed).
    Failed(AXError),
    Other,
}

/// Decodes the payload of `v` as a `T`.
///
/// # Safety
/// `T` must have exactly the layout `ty` stores (`CGPoint` for `CGPoint`, `CGSize` for `CGSize`,
/// `CFRange` for `CFRange`, `i32` for `AXError`); `AXValueGetValue` writes that many bytes into it.
pub(super) unsafe fn ax_value<T: Default>(v: &AXValue, ty: AXValueType) -> Option<T> {
    let mut out = T::default();
    // SAFETY: `out` is a writable `T`; the caller promises its layout matches `ty`.
    let ok = unsafe { v.value(ty, NonNull::from(&mut out).cast::<c_void>()) };
    ok.then_some(out)
}

fn decode(v: &CFType) -> Val {
    if let Some(s) = v.downcast_ref::<CFString>() {
        return Val::Text(s.to_string());
    }
    if let Some(b) = v.downcast_ref::<CFBoolean>() {
        return Val::Bool(b.as_bool());
    }
    if let Some(n) = v.downcast_ref::<CFNumber>() {
        return match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => Val::Text(i.to_string()),
            (None, Some(f)) => Val::Text(f.to_string()),
            _ => Val::Other,
        };
    }
    if let Some(a) = v.downcast_ref::<AXValue>() {
        // SAFETY: plain getter on a live AXValue.
        let ty = unsafe { a.r#type() };
        // SAFETY (all three): the payload type is the one named by `ty` in the matching arm.
        return match ty {
            AXValueType::CGPoint => {
                unsafe { ax_value::<CGPoint>(a, ty) }.map_or(Val::Other, Val::Point)
            }
            AXValueType::CGSize => {
                unsafe { ax_value::<CGSize>(a, ty) }.map_or(Val::Other, Val::Size)
            }
            AXValueType::AXError => {
                unsafe { ax_value::<i32>(a, ty) }.map_or(Val::Other, |c| Val::Failed(AXError(c)))
            }
            _ => Val::Other,
        };
    }
    Val::Other
}

/// An attribute that holds a text or a number, as text.
pub(super) fn attr_text(el: &AXUIElement, name: &str) -> Option<String> {
    text(&decode(
        copy_attr(el, &CFString::from_str(name)).ok()?.as_ref(),
    ))
}

fn text(v: &Val) -> Option<String> {
    match v {
        Val::Text(s) => Some(s.clone()),
        Val::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn flag(v: &Val) -> bool {
    matches!(v, Val::Bool(true)) || matches!(v, Val::Text(s) if s == "1")
}

impl AxNodeSource for MacAx {
    type El = AxElement;

    /// The focused window, else the main window, else the first of `AXWindows`.
    fn root(&self, pid: i32) -> Result<AxElement, ReadErr> {
        // SAFETY: plain constructor; the result is owned by `CFRetained`.
        let app = unsafe { AXUIElement::new_application(pid) };
        let mut last = AXError::NoValue;
        for name in [&self.focused_window, &self.main_window] {
            self.root_timeout(&app)?;
            match copy_attr(&app, name) {
                Ok(v) => {
                    if let Ok(w) = v.downcast::<AXUIElement>() {
                        return Ok(AxElement(w));
                    }
                }
                Err(AXError::APIDisabled) => return Err(ReadErr::Denied),
                Err(e) => last = e,
            }
        }
        self.root_timeout(&app)?;
        match copy_array(&app, &self.windows) {
            Ok(arr) => elements_of(&arr)
                .into_iter()
                .next()
                .ok_or(ReadErr::Unsupported),
            Err(e) if e == AXError::NoValue || e == AXError::AttributeUnsupported => {
                Err(map_err(last))
            }
            Err(e) => Err(map_err(e)),
        }
    }

    fn read(&self, el: &AxElement, deadline: Instant) -> Result<RawAttrs, ReadErr> {
        set_timeout(&el.0, deadline);
        let slots = batch_of(&el.0, &self.batch)?;

        // A failed role slot says why the element cannot be read; any other failure is a
        // missing attribute.
        let role = match &slots[ROLE] {
            Val::Failed(AXError::CannotComplete) => return Err(ReadErr::Timeout),
            Val::Failed(AXError::InvalidUIElement) => return Err(ReadErr::Gone),
            Val::Failed(AXError::APIDisabled) => return Err(ReadErr::Denied),
            v => text(v).unwrap_or_default(),
        };
        let frame = match (&slots[POSITION], &slots[SIZE]) {
            (Val::Point(p), Val::Size(s)) => Some(Rect {
                x: p.x,
                y: p.y,
                w: s.width,
                h: s.height,
            }),
            _ => None,
        };
        // Without a name or a press it would be no control, on a screen that looks as if it was read to its end.
        let silent = |slot: usize| matches!(slots[slot], Val::Failed(AXError::CannotComplete));
        let mut late = silent(TITLE) || silent(DESC);
        let actions = read_action_names(&el.0).or_else(|e| match e {
            AXError::InvalidUIElement => Err(ReadErr::Gone),
            // A failure other than a dead element means "no actions": the node is still worth reporting.
            e => {
                late |= e == AXError::CannotComplete;
                Ok(Vec::new())
            }
        })?;
        Ok(RawAttrs {
            role,
            subrole: text(&slots[SUBROLE]),
            title: text(&slots[TITLE]).unwrap_or_default(),
            desc: text(&slots[DESC]).unwrap_or_default(),
            identifier: text(&slots[IDENT]).unwrap_or_default(),
            value: text(&slots[VALUE]),
            actions,
            selected: flag(&slots[SELECTED]),
            focused: flag(&slots[FOCUSED]),
            frame,
            // Only when the wait ended: an app may give this error at once, for the same element each time.
            late: late && Instant::now() >= deadline,
        })
    }

    fn children(&self, el: &AxElement, deadline: Instant) -> Result<Vec<AxElement>, ReadErr> {
        set_timeout(&el.0, deadline);
        match copy_array(&el.0, &self.children) {
            Ok(arr) => Ok(elements_of(&arr)),
            // Leaves often have no `AXChildren` at all: that is "no children", not a failure.
            Err(AXError::AttributeUnsupported | AXError::NoValue) => Ok(Vec::new()),
            Err(e) => Err(map_err(e)),
        }
    }

    fn key(&self, el: &AxElement) -> u64 {
        CFHash(Some(el.0.as_ref())) as u64
    }

    /// Two different elements of one window can share a CFHash.
    fn same(&self, a: &AxElement, b: &AxElement) -> bool {
        CFEqual(Some(a.0.as_ref()), Some(b.0.as_ref()))
    }

    fn parent(&self, el: &AxElement, deadline: Instant) -> Option<AxElement> {
        set_timeout(&el.0, deadline);
        parent_of(&el.0).map(AxElement)
    }

    /// `AXVisibleRows` of `AXRows` (a table, an outline), else `AXVisibleChildren`.
    fn in_view(&self, el: &AxElement, deadline: Instant) -> Result<InView<AxElement>, ReadErr> {
        let list = |name| {
            set_timeout(&el.0, deadline);
            copy_array(&el.0, name)
                .map(|a| elements_of(&a))
                .map_err(map_err)
        };
        match list(&self.visible_rows) {
            Ok(shown) if !shown.is_empty() => Ok(InView {
                of: Some(list(&self.rows)?),
                shown,
            }),
            Err(ReadErr::Timeout) => Err(ReadErr::Timeout),
            _ => Ok(InView {
                of: None,
                shown: list(&self.visible_children)?,
            }),
        }
    }

    /// The search that VoiceOver uses in web pages; WebKit and Chromium have it.
    fn seen_in_page(
        &self,
        page: &AxElement,
        most: usize,
        deadline: Instant,
    ) -> Result<Vec<AxElement>, ReadErr> {
        set_timeout(&page.0, deadline);
        let any = CFString::from_static_str("AXAnyTypeSearchKey");
        let next = CFString::from_static_str("AXDirectionNext");
        let most = CFNumber::new_i32(i32::try_from(most).unwrap_or(i32::MAX));
        let keys = [
            "AXSearchKey",
            "AXDirection",
            "AXResultsLimit",
            "AXVisibleOnly",
            "AXImmediateDescendantsOnly",
        ]
        .map(CFString::from_static_str);
        let values: [&CFType; 5] = [
            any.as_ref(),
            next.as_ref(),
            most.as_ref(),
            CFBoolean::new(true).as_ref(),
            CFBoolean::new(false).as_ref(),
        ];
        let what =
            CFDictionary::<CFString, CFType>::from_slices(&keys.each_ref().map(|k| &**k), &values);
        let mut out: *const CFType = ptr::null();
        // SAFETY: all are live for the call, the parameter is the dictionary this attribute takes, and `out` is
        // a valid out-pointer.
        let err = unsafe {
            page.0.copy_parameterized_attribute_value(
                &CFString::from_static_str("AXUIElementsForSearchPredicate"),
                what.as_ref(),
                NonNull::from(&mut out),
            )
        };
        if err != AXError::Success {
            return Err(map_err(err));
        }
        // SAFETY: the call returned `Success`, so `out` is an owned `CFType` or null.
        let found = unsafe { take(out) }.ok_or(ReadErr::Unsupported)?;
        let found = found
            .downcast::<CFArray>()
            .map_err(|_| ReadErr::Unsupported)?;
        // SAFETY: the array holds CF objects, never NULL.
        let found = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(found) };
        let elements = elements_of(&found);
        // What is no element cannot be compared with what was read.
        if elements.len() != found.len() {
            return Err(ReadErr::Unsupported);
        }
        Ok(elements)
    }

    /// WebKit and Chromium have it.
    fn page_loaded(&self, page: &AxElement, deadline: Instant) -> Option<bool> {
        set_timeout(&page.0, deadline);
        loaded_of(copy_attr(&page.0, &CFString::from_static_str("AXLoaded")))
    }

    fn default_button(&self, window: &AxElement, deadline: Instant) -> Option<AxElement> {
        set_timeout(&window.0, deadline);
        let name = CFString::from_static_str("AXDefaultButton");
        let button = copy_attr(&window.0, &name).ok()?;
        button.downcast::<AXUIElement>().ok().map(AxElement)
    }

    /// The app's own `AXFocusedUIElement`. A focused element whose role or subrole cannot be read
    /// (or is not a string) is `Unreadable`: nobody can say it is not a password field.
    fn focused(&self, pid: i32, deadline: Instant) -> FocusProbe<AxElement> {
        // SAFETY: plain constructor; the result is owned by `CFRetained`.
        let app = unsafe { AXUIElement::new_application(pid) };
        set_timeout(&app, deadline);
        match read_app_focus(&app) {
            FocusRead::Nothing => FocusProbe::Nothing,
            FocusRead::Unreadable => FocusProbe::Unreadable,
            FocusRead::Element(el) => {
                set_timeout(&el, deadline);
                // A role read that timed out is repeated once; two timeouts fail closed.
                let read = match role_read(&el, self.in_time.then_some(deadline)) {
                    RoleRead::TimedOut if !self.in_time => role_read(&el, None),
                    read => read,
                };
                let RoleRead::Probed { role, subrole } = read else {
                    return FocusProbe::Unreadable;
                };
                let unreadable =
                    |p: &AttrProbe| matches!(p, AttrProbe::Failed | AttrProbe::NonString);
                if unreadable(&role) || unreadable(&subrole) {
                    FocusProbe::Unreadable
                } else {
                    // The decision made from the very reads above travels with the element, so a later
                    // failed or different re-read in the walk cannot clear it.
                    let secure = secure_role_decision(&role, &subrole);
                    FocusProbe::Element {
                        el: AxElement(el),
                        secure,
                    }
                }
            }
        }
    }
}

/// What a page says about `AXLoaded`. One that does not answer in time is busy, as a page that loads is; `None` is for
/// one that has nothing to say.
pub(super) fn loaded_of(said: Result<CFRetained<CFType>, AXError>) -> Option<bool> {
    match said {
        Ok(said) => said.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool),
        Err(e) => (map_err(e) == ReadErr::Timeout).then_some(false),
    }
}

/// Raw action names of `el` (`AXPress`, ...), strict: any AX error is an `Err` (a caller that decides "is there NO `AXPress`?"
/// must not read a failed read as "no actions").
pub(super) fn action_names_strict(el: &AXUIElement) -> Result<Vec<String>, AXError> {
    read_action_names(el)
}

fn read_action_names(el: &AXUIElement) -> Result<Vec<String>, AXError> {
    let mut out: *const CFArray = ptr::null();
    // SAFETY: `el` is live; `out` is a valid out-pointer for the call.
    let err = unsafe { el.copy_action_names(NonNull::from(&mut out)) };
    if err != AXError::Success {
        return Err(err);
    }
    // SAFETY: `copy_action_names` returned `Success`, so `out` is an owned `CFArray` or null.
    let Some(arr) = (unsafe { take(out) }) else {
        return Ok(Vec::new());
    };
    // SAFETY: CF arrays hold non-NULL CF objects; reading them as `CFType` claims nothing about the
    // element type, so a non-string item is dropped by the downcast below instead of being mistaken
    // for a string.
    let arr = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(arr) };
    let items: Vec<Option<String>> = (0..arr.len())
        .map(|i| {
            arr.get(i)
                .and_then(|v| v.downcast_ref::<CFString>().map(ToString::to_string))
        })
        .collect();
    Ok(action_names_from_items(&items))
}

// ---------------------------------------------------------------------------------------
// App facts and Chromium/Electron enablement
// ---------------------------------------------------------------------------------------

struct AppInfo {
    bundle_id: String,
    name: String,
    frameworks: Vec<String>,
}

fn app_info(pid: i32) -> AppInfo {
    let mut info = AppInfo {
        bundle_id: String::new(),
        name: String::new(),
        frameworks: Vec::new(),
    };
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
        return info;
    };
    info.bundle_id = app
        .bundleIdentifier()
        .map(|s| s.to_string())
        .unwrap_or_default();
    info.name = app
        .localizedName()
        .map(|s| s.to_string())
        .unwrap_or_default();
    if let Some(path) = app.bundleURL().and_then(|u| u.path()) {
        let dir = PathBuf::from(path.to_string())
            .join("Contents")
            .join("Frameworks");
        if let Ok(rd) = std::fs::read_dir(dir) {
            info.frameworks = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
        }
    }
    info
}

/// Process start time in microseconds since the epoch; 0 when the kernel will not say.
fn process_start(pid: i32) -> u64 {
    // SAFETY: `proc_bsdinfo` is plain old data; all-zero is a valid value.
    let mut bsd: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is `size` writable bytes, exactly what PROC_PIDTBSDINFO fills.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            ptr::from_mut(&mut bsd).cast::<c_void>(),
            size,
        )
    };
    if got == size {
        bsd.pbi_start_tvsec * 1_000_000 + bsd.pbi_start_tvusec
    } else {
        0
    }
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn enable_cache() -> MutexGuard<'static, EnableCache> {
    static CACHE: OnceLock<Mutex<EnableCache>> = OnceLock::new();
    CACHE
        .get_or_init(|| Mutex::new(EnableCache::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// True when the walk finds an `AXWebArea` within a small budget.
fn has_web_area(ax: &MacAx, pid: i32) -> bool {
    let budget = WalkBudget {
        max_nodes: 600,
        max_depth: 25,
        total: Duration::from_millis(500),
        read_slice: Duration::from_millis(250),
    };
    walk(ax, pid, &budget, &SystemWalkClock)
        .nodes
        .iter()
        .any(|n| n.role == "AXWebArea")
}

/// Sets the plan's boolean attributes on the application element, reads each back, and, when any
/// switch got an answer, waits for an `AXWebArea`. `Enabled` when a web area showed up or the app
/// accepted a switch, `Refused` when the app answered "no" to every switch and no web area came.
/// `None` when no switch was accepted and at least one got no usable answer (a timeout, a dying
/// app): that must not be remembered as a refusal, so the caller caches nothing and the next
/// snapshot tries again. The wait for the web area is for the first attempt on an app only: a
/// retry (`is_retry`, a refusal is on record) takes the switches' answers as they come. Every attribute
/// is logged with the pid and bundle id.
fn attempt_enable(
    ax: &MacAx,
    pid: i32,
    attrs: &[&'static str],
    is_retry: bool,
) -> Option<EnableOutcome> {
    // SAFETY: plain constructor; the result is owned by `CFRetained`.
    let app = unsafe { AXUIElement::new_application(pid) };
    // SAFETY: `app` is live.
    unsafe { app.set_messaging_timeout(APP_TIMEOUT_SECS) };
    let mut attempts = Vec::with_capacity(attrs.len());
    for name in attrs {
        let key = CFString::from_str(name);
        // SAFETY: `app`, `key` and the boolean are live for the call.
        let set_code = unsafe { app.set_attribute_value(&key, CFBoolean::new(true).as_ref()) }.0;
        // The read-back only means something after a set that went through.
        let read_back = (set_code == 0).then(|| {
            copy_attr(&app, &key)
                .ok()
                .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
        });
        let attempt = attr_attempt_from_codes(set_code, read_back.flatten());
        crate::atlas::logfile::line(&format!("[atlas-ax] enable {name}: set={set_code} read_back={read_back:?} -> {attempt:?} (pid {pid})"));
        attempts.push(attempt);
    }
    // -1 = never polled or never seen.
    let mut web_area_ms: i64 = -1;
    if poll_after_attempt(&attempts, is_retry) {
        let started = Instant::now();
        loop {
            if has_web_area(ax, pid) {
                web_area_ms = started.elapsed().as_millis() as i64;
                break;
            }
            if started.elapsed() >= WEB_AREA_WAIT {
                break;
            }
            std::thread::sleep(WEB_AREA_POLL_EVERY);
        }
    }
    let outcome = enable_outcome(&attempts, web_area_ms >= 0);
    crate::atlas::logfile::line(&format!(
        "[atlas-ax] enable outcome: {outcome:?} web_area_ms={web_area_ms} (pid {pid})"
    ));
    outcome
}

/// Snapshot of the app with this pid: Chromium/Electron enablement (cached by pid and start
/// time; a refusal is asked again after `ENABLE_RETRY_MS`), then `walk` with `MacAx` and the system clock.
/// `Snapshot::app.bundle_id`/`name` are filled from the running application; `id` is left at
/// `SnapshotId(0)`. A root that cannot be read gives an empty, incomplete snapshot (the
/// walker's contract).
pub fn snapshot_pid(pid: i32, budget: &WalkBudget) -> Snapshot {
    snapshot_pid_with_elements(pid, budget).snapshot
}

/// Whether the app answers one read within `READ_SLICE_MS`, with whatever.
pub fn answers(pid: i32) -> bool {
    // SAFETY: plain constructor; the result is owned by `CFRetained`.
    let app = unsafe { AXUIElement::new_application(pid) };
    set_timeout(&app, Instant::now() + Duration::from_millis(READ_SLICE_MS));
    !matches!(
        copy_attr(&app, &CFString::from_str("AXFocusedWindow")),
        Err(AXError::CannotComplete)
    )
}

/// The app's tree alone, as `snapshot_pid` walks it, for an app that was snapshotted before; `None` when it did
/// not answer within `total`.
pub fn tree_in_time(pid: i32, total: Duration) -> Option<Snapshot> {
    let budget = WalkBudget {
        total,
        ..WalkBudget::default()
    };
    let mut ax = MacAx::new().with_walk_deadline(Instant::now() + total);
    ax.in_time = true;
    walk_in_time(&ax, pid, &budget, &SystemWalkClock)
}

/// A snapshot together with what the actuator needs to act on it.
pub struct AxSnapshot {
    pub snapshot: Snapshot,
    /// `elements[i]` is the live element behind `snapshot.nodes[i]`.
    pub elements: Vec<AxElement>,
    pub app_kind: AppKind,
}

/// `snapshot_pid`, keeping the live element of every node.
pub fn snapshot_pid_with_elements(pid: i32, budget: &WalkBudget) -> AxSnapshot {
    let info = app_info(pid);
    let facts = AppFacts {
        pid,
        start_time: process_start(pid),
        bundle_id: info.bundle_id.clone(),
        frameworks: info.frameworks,
    };
    let ax = MacAx::new();
    // The lock is not held across the attempt (up to 4 s); a second caller may race a repeat,
    // which is harmless (setting the switch twice).
    let plan = enable_cache().plan(&facts, wall_ms());
    if let EnablePlan::Attempt(attrs) = plan {
        // Read before the new outcome is recorded: a refusal on record makes this attempt a retry.
        let is_retry = enable_cache().is_retry(pid, facts.start_time);
        // Only a real answer is cached; a timeout is retried on the next snapshot.
        if let Some(outcome) = attempt_enable(&ax, pid, &attrs, is_retry) {
            enable_cache().record(pid, facts.start_time, outcome, wall_ms());
        }
    }
    let app_kind = classify_app(&facts);
    // The root lookup shares the walk's global deadline.
    let ax = ax.with_walk_deadline(Instant::now() + budget.total);
    let (mut snap, elements) = walk_with_elements(&ax, pid, budget, &SystemWalkClock);
    snap.app.bundle_id = info.bundle_id;
    snap.app.name = info.name;
    snap.complete &= !without_its_page(&snap);
    AxSnapshot {
        snapshot: snap,
        elements,
        app_kind,
    }
}
