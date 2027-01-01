//! The menu bar of an app as `plan::menu` reads it: through accessibility, one call for the entries of a menu and one
//! for all that is asked of an entry. Nothing is pressed or opened.

use std::cell::Cell;
use std::ptr::{self, NonNull};
use std::time::{Duration, Instant};

use objc2_application_services::{
    AXCopyMultipleAttributeOptions, AXError, AXUIElement, AXValue, AXValueType,
};
use objc2_core_foundation::{CFArray, CFBoolean, CFEqual, CFNumber, CFRetained, CFString, CFType};

use crate::atlas::mac::ax::{
    ax_value, copy_array, copy_attr, elements_of, set_timeout, take, AxElement,
};
use crate::atlas::plan::menu::{shortcut, Item, MenuSource};

const TITLE: usize = 0;
const ENABLED: usize = 1;
const CHILDREN: usize = 2;
const CHAR: usize = 3;
const MODIFIERS: usize = 4;
const VIRTUAL_KEY: usize = 5;
/// Order matters: the indexes above address the result.
const ATTRS: [&str; 6] = [
    "AXTitle",
    "AXEnabled",
    "AXChildren",
    "AXMenuItemCmdChar",
    "AXMenuItemCmdModifiers",
    "AXMenuItemCmdVirtualKey",
];

/// An app that needs longer for its menu bar gets the planner.
const MOST: Duration = Duration::from_millis(400);

pub struct MacMenuBar {
    attrs: CFRetained<CFArray<CFString>>,
    children: CFRetained<CFString>,
    until: Cell<Instant>,
}

impl MacMenuBar {
    pub fn new() -> MacMenuBar {
        let names: Vec<_> = ATTRS.iter().map(|n| CFString::from_str(n)).collect();
        MacMenuBar {
            attrs: CFArray::from_retained_objects(&names),
            children: CFString::from_str("AXChildren"),
            until: Cell::new(Instant::now()),
        }
    }

    /// `el` with what is left of the time; `None`: nothing is.
    fn in_time<'a>(&self, el: &'a AXUIElement) -> Option<&'a AXUIElement> {
        let until = self.until.get();
        (Instant::now() < until).then(|| set_timeout(el, until))?;
        Some(el)
    }

    fn children(&self, el: &AXUIElement) -> Option<Vec<AxElement>> {
        match copy_array(self.in_time(el)?, &self.children) {
            Ok(a) => Some(elements_of(&a)),
            Err(AXError::NoValue | AXError::AttributeUnsupported) => Some(Vec::new()),
            Err(_) => None,
        }
    }
}

impl Default for MacMenuBar {
    fn default() -> Self {
        Self::new()
    }
}

fn number(v: &CFType) -> Option<i64> {
    v.downcast_ref::<CFNumber>()?.as_i64()
}

/// Whether what came for an attribute is the error of a read that failed, not of an attribute that is not there.
fn failed(v: &CFType) -> bool {
    let Some(v) = v.downcast_ref::<AXValue>() else {
        return false;
    };
    // SAFETY: an `AXValue` of this type stores an `i32`; of another type nothing is written.
    let code = unsafe { ax_value::<i32>(v, AXValueType::AXError) };
    code.is_some_and(|c| ![AXError::NoValue, AXError::AttributeUnsupported].contains(&AXError(c)))
}

impl MenuSource for MacMenuBar {
    type El = AxElement;

    fn begin(&self) {
        self.until.set(Instant::now() + MOST);
    }

    fn bar(&self, pid: i32) -> Option<Vec<AxElement>> {
        // SAFETY: plain constructor; the result is owned by `CFRetained`.
        let app = unsafe { AXUIElement::new_application(pid) };
        let bar = copy_attr(self.in_time(&app)?, &CFString::from_str("AXMenuBar")).ok()?;
        self.children(&*bar.downcast::<AXUIElement>().ok()?)
    }

    fn entries(&self, menu: &AxElement) -> Option<Vec<AxElement>> {
        self.children(&menu.0)
    }

    fn item(&self, entry: &AxElement) -> Option<Item<AxElement>> {
        let mut out: *const CFArray = ptr::null();
        // SAFETY: the element and the attribute array are live; `out` is a valid out-pointer.
        let err = unsafe {
            self.in_time(&entry.0)?.copy_multiple_attribute_values(
                self.attrs.as_ref(),
                AXCopyMultipleAttributeOptions::empty(),
                NonNull::from(&mut out),
            )
        };
        if err != AXError::Success {
            return None;
        }
        // SAFETY: the call returned `Success`, so `out` is an owned `CFArray` or null; it holds one CF object for
        // each attribute, an error value for one that the element does not have.
        let all = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(take(out)?) };
        let text = |i| {
            let v = all.get(i)?;
            Some(v.downcast_ref::<CFString>()?.to_string())
        };
        let under = all.get(CHILDREN).and_then(|v| {
            // SAFETY: AX array attributes hold CF objects, never NULL.
            let a = unsafe { CFRetained::cast_unchecked(v.downcast::<CFArray>().ok()?) };
            Some(elements_of(&a))
        });
        let enabled = all.get(ENABLED).is_some_and(|v| {
            v.downcast_ref::<CFBoolean>()
                .is_some_and(CFBoolean::as_bool)
        });
        Some(Item {
            title: text(TITLE).unwrap_or_default(),
            unread: all.get(TITLE).is_some_and(|v| failed(&v)),
            enabled,
            shortcut: shortcut(
                &text(CHAR).unwrap_or_default(),
                all.get(MODIFIERS).and_then(|v| number(&v)).unwrap_or(0),
                all.get(VIRTUAL_KEY).and_then(|v| number(&v)),
            ),
            under: under.unwrap_or_default(),
        })
    }

    fn same(&self, a: &AxElement, b: &AxElement) -> bool {
        CFEqual(Some(a.0.as_ref()), Some(b.0.as_ref()))
    }
}
