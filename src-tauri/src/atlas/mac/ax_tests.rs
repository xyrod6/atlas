use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFBoolean, CFRetained, CFString};

use super::ax::{loaded_of, AxElement, MacAx};
use crate::atlas::walk::AxNodeSource;

#[test]
fn elements_are_the_same_only_when_core_foundation_calls_them_equal() {
    // Application elements are made from the pid alone: no app is asked anything.
    // SAFETY: plain constructor; the result is owned by `CFRetained`.
    let app = |pid| AxElement(unsafe { AXUIElement::new_application(pid) });
    let ax = MacAx::new();
    assert!(ax.same(&app(1), &app(1)));
    assert!(!ax.same(&app(1), &app(2)));
}

/// A page that is too busy to answer is not one that has nothing to say.
#[test]
fn a_page_that_does_not_answer_in_time_is_not_loaded() {
    for loaded in [true, false] {
        let said: CFRetained<CFBoolean> = CFBoolean::new(loaded).into();
        assert_eq!(loaded_of(Ok(said.into())), Some(loaded));
    }
    assert_eq!(loaded_of(Err(AXError::CannotComplete)), Some(false));
    assert_eq!(loaded_of(Err(AXError::AttributeUnsupported)), None);
    assert_eq!(loaded_of(Err(AXError::NoValue)), None);
    let text: CFRetained<CFString> = CFString::from_static_str("1");
    assert_eq!(loaded_of(Ok(text.into())), None);
}
