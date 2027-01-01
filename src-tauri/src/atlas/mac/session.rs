//! Whether somebody who may use this Mac can be in front of it.

use objc2_core_foundation::{CFBoolean, CFNumber, CFString, CFType};
use objc2_core_graphics::CGSessionCopyCurrentDictionary;

/// The screen is locked, or the login window or another user has it. Who is in front of it then may neither use this
/// Mac nor tell Atlas to. Read anew each time.
pub fn nobody_is_here() -> bool {
    // No session: nobody is logged in.
    let Some(session) = CGSessionCopyCurrentDictionary() else {
        return true;
    };
    // SAFETY: the dictionary has strings as its keys and CoreFoundation objects as its values.
    let session = unsafe { session.cast_unchecked::<CFString, CFType>() };
    away(|key| {
        let v = session.get(&CFString::from_str(key))?;
        v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool).or(v
            .downcast_ref::<CFNumber>()
            .and_then(CFNumber::as_i64)
            .map(|n| n != 0))
    })
}

/// `says`: what the session says about an entry, `None` without it.
fn away(says: impl Fn(&str) -> Option<bool>) -> bool {
    // macOS has the first entry only while it is locked.
    says("CGSSessionScreenIsLocked") == Some(true)
        || says("kCGSSessionOnConsoleKey") == Some(false)
        || says("kCGSessionLoginDoneKey") == Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_screen_the_login_window_and_another_user_keep_atlas_away() {
        const ON: (&str, bool) = ("kCGSSessionOnConsoleKey", true);
        const IN: (&str, bool) = ("kCGSessionLoginDoneKey", true);
        let with = |entries: &[(&str, bool)]| {
            away(|key| entries.iter().find(|(k, _)| *k == key).map(|(_, v)| *v))
        };
        assert!(!with(&[ON, IN]));
        assert!(!with(&[ON, IN, ("CGSSessionScreenIsLocked", false)]));
        assert!(with(&[ON, IN, ("CGSSessionScreenIsLocked", true)]));
        assert!(with(&[(ON.0, false), IN]));
        assert!(with(&[ON, (IN.0, false)]));
    }
}
