//! The text with the cursor of an app as `plan::selection` reads it: through accessibility, one call for the focused
//! element, one for all that is asked of it and one for each piece of the text. Nothing is changed.

use std::ptr::{self, NonNull};
use std::time::Instant;

use objc2_application_services::{
    AXCopyMultipleAttributeOptions, AXError, AXUIElement, AXValue, AXValueType,
};
use objc2_core_foundation::{
    CFArray, CFNumber, CFRange, CFRetained, CFString, CFType, CGPoint, CGSize,
};

use crate::atlas::mac::ax::{
    ax_value, copy_attr, read_app_focus, set_timeout, take, AxElement, FocusRead,
};
use crate::atlas::model::Rect;
use crate::atlas::plan::selection::{Focused, TextSource, WHOLE};
use crate::atlas::walk::{secure_role_decision, AttrProbe};

const ROLE: usize = 0;
const SUBROLE: usize = 1;
const RANGE: usize = 2;
const TOTAL: usize = 3;
const POSITION: usize = 4;
const SIZE: usize = 5;
/// Order matters: the indexes above address the result.
const ATTRS: [&str; 6] = [
    "AXRole",
    "AXSubrole",
    "AXSelectedTextRange",
    "AXNumberOfCharacters",
    "AXPosition",
    "AXSize",
];

pub struct MacText;

/// `el` with what is left of the time; `None`: nothing is.
fn in_time(el: &AXUIElement, until: Instant) -> Option<&AXUIElement> {
    (Instant::now() < until).then(|| set_timeout(el, until))?;
    Some(el)
}

/// A text of at most `WHOLE` units; its length is known without going through it.
fn text(el: &AXUIElement, name: &str, until: Instant) -> Option<String> {
    let read = copy_attr(in_time(el, until)?, &CFString::from_str(name)).ok()?;
    not_too_long(&read)
}

fn not_too_long(read: &CFType) -> Option<String> {
    let text = read.downcast_ref::<CFString>()?;
    let len = usize::try_from(text.length()).ok()?;
    (len <= WHOLE).then(|| text.to_string())
}

fn rect_of(position: &CFType, size: &CFType) -> Option<Rect> {
    let (p, s) = (
        position.downcast_ref::<AXValue>()?,
        size.downcast_ref::<AXValue>()?,
    );
    // SAFETY: values of these types store a `CGPoint` and a `CGSize`; of another type nothing is written.
    let (p, s) = unsafe {
        (
            ax_value::<CGPoint>(p, AXValueType::CGPoint)?,
            ax_value::<CGSize>(s, AXValueType::CGSize)?,
        )
    };
    Some(Rect {
        x: p.x,
        y: p.y,
        w: s.width,
        h: s.height,
    })
}

/// What a read of several attributes brought for a role, for the decision whether this is a password field.
fn probe(v: Option<CFRetained<CFType>>) -> AttrProbe {
    let Some(v) = v else {
        return AttrProbe::Failed;
    };
    if let Some(s) = v.downcast_ref::<CFString>() {
        return AttrProbe::Text(s.to_string());
    }
    // SAFETY: an `AXValue` of this type stores an `i32`; of another type nothing is written.
    let code = (v.downcast_ref::<AXValue>())
        .and_then(|v| unsafe { ax_value::<i32>(v, AXValueType::AXError) });
    code.map_or(AttrProbe::NonString, AttrProbe::from_ax_code)
}

fn range_of(v: &CFType) -> Option<CFRange> {
    let mut out = CFRange {
        location: 0,
        length: 0,
    };
    // SAFETY: `out` is a writable `CFRange`, the layout `kAXValueTypeCFRange` stores; of another type nothing is
    // written.
    let ok = unsafe {
        v.downcast_ref::<AXValue>()?
            .value(AXValueType::CFRange, NonNull::from(&mut out).cast())
    };
    ok.then_some(out)
}

impl TextSource for MacText {
    type El = AxElement;

    fn focused(&self, pid: i32, until: Instant) -> Option<Focused<AxElement>> {
        // SAFETY: plain constructor; the result is owned by `CFRetained`.
        let app = unsafe { AXUIElement::new_application(pid) };
        let FocusRead::Element(el) = read_app_focus(in_time(&app, until)?) else {
            return None;
        };
        let names = ATTRS.map(CFString::from_static_str);
        let names = CFArray::from_retained_objects(&names);
        let mut out: *const CFArray = ptr::null();
        // SAFETY: the element and the attribute array are live; `out` is a valid out-pointer.
        let err = unsafe {
            in_time(&el, until)?.copy_multiple_attribute_values(
                names.as_ref(),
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
        let (role, subrole) = (probe(all.get(ROLE)), probe(all.get(SUBROLE)));
        let range = range_of(&*all.get(RANGE)?)?;
        let total = all.get(TOTAL).and_then(|v| {
            let n = v.downcast_ref::<CFNumber>()?.as_i64()?;
            usize::try_from(n).ok()
        });
        Some(Focused {
            el: AxElement(el),
            secure: secure_role_decision(&role, &subrole),
            role: match role {
                AttrProbe::Text(role) => role,
                _ => String::new(),
            },
            frame: (all.get(POSITION).zip(all.get(SIZE))).and_then(|(p, s)| rect_of(&p, &s)),
            at: range.location.try_into().ok()?,
            len: range.length.try_into().ok()?,
            total,
        })
    }

    fn selected(&self, el: &AxElement, until: Instant) -> Option<String> {
        text(&el.0, "AXSelectedText", until)
    }

    fn part(&self, el: &AxElement, at: usize, len: usize, until: Instant) -> Option<String> {
        let mut range = CFRange {
            location: at.try_into().ok()?,
            length: len.try_into().ok()?,
        };
        // SAFETY: `range` is a live `CFRange`, the layout `kAXValueTypeCFRange` copies from the pointer.
        let range =
            unsafe { AXValue::new(AXValueType::CFRange, NonNull::from(&mut range).cast()) }?;
        let mut out: *const CFType = ptr::null();
        // SAFETY: all are live for the call, the parameter is the range this attribute takes, and `out` is a valid
        // out-pointer.
        let err = unsafe {
            in_time(&el.0, until)?.copy_parameterized_attribute_value(
                &CFString::from_static_str("AXStringForRange"),
                range.as_ref(),
                NonNull::from(&mut out),
            )
        };
        if err != AXError::Success {
            return None;
        }
        // SAFETY: the call returned `Success`, so `out` is an owned `CFType` or null.
        let read = unsafe { take(out) }?;
        not_too_long(&read)
    }

    fn whole(&self, el: &AxElement, until: Instant) -> Option<String> {
        text(&el.0, "AXValue", until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value<T>(mut of: T, kind: AXValueType) -> CFRetained<CFType> {
        // SAFETY: `of` is live and each test gives the type that `kind` stores.
        let v = unsafe { AXValue::new(kind, NonNull::from(&mut of).cast()) };
        v.unwrap().into()
    }

    /// What several attributes at once bring: a value, or an `AXValue` with the error of that one read.
    #[test]
    fn a_range_and_a_role_are_told_from_the_error_of_a_read() {
        let place = CFRange {
            location: 3,
            length: 12,
        };
        let range = value(place, AXValueType::CFRange);
        let error = |e: AXError| value(e.0, AXValueType::AXError);
        let got = range_of(&range).unwrap();
        assert_eq!((got.location, got.length), (3, 12));
        assert!(range_of(&error(AXError::NoValue)).is_none());
        assert!(range_of(CFString::from_static_str("3").as_ref()).is_none());

        let at = value(CGPoint { x: 1.0, y: 2.0 }, AXValueType::CGPoint);
        let size = CGSize {
            width: 3.0,
            height: 4.0,
        };
        let size = value(size, AXValueType::CGSize);
        let want = Rect {
            x: 1.0,
            y: 2.0,
            w: 3.0,
            h: 4.0,
        };
        assert_eq!(rect_of(&at, &size), Some(want));
        assert_eq!(rect_of(&at, &error(AXError::NoValue)), None);

        let role = CFString::from_static_str("AXTextArea");
        assert_eq!(
            probe(Some(role.into())),
            AttrProbe::Text("AXTextArea".to_string())
        );
        let missing = [AXError::NoValue, AXError::AttributeUnsupported];
        for e in missing {
            assert_eq!(probe(Some(error(e))), AttrProbe::Missing);
        }
        // Nobody can say then that it is no password field.
        assert_eq!(
            probe(Some(error(AXError::CannotComplete))),
            AttrProbe::Failed
        );
        assert_eq!(probe(Some(range)), AttrProbe::NonString);
        assert_eq!(probe(None), AttrProbe::Failed);
    }

    #[test]
    fn a_text_is_only_taken_up_to_the_length_that_is_gone_through() {
        let of = |n: usize| not_too_long(CFString::from_str(&"\u{e9}".repeat(n)).as_ref());
        assert_eq!(of(WHOLE).map(|t| t.chars().count()), Some(WHOLE));
        assert_eq!(of(WHOLE + 1), None);
    }
}
