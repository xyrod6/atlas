//! Opens anything by name through Spotlight, with global HID keys only: nothing is aimed at the app in front.

use super::*;

/// Carbon key codes.
const KEY_A: u16 = 0;
const KEY_RETURN: u16 = 36;
const KEY_SPACE: u16 = 49;
const KEY_ESC: u16 = 53;
const SPOTLIGHT_WAIT_MS: u64 = 1000;
const SPOTLIGHT_POLL_MS: u64 = 50;
const SPOTLIGHT_VERIFY_MS: u64 = 1500;

/// Spotlight's own window events are drained before the return, so they are not mistaken for the launched app.
pub(super) fn spotlight_evidence(events: &[DeskEvent]) -> bool {
    events.iter().any(|e| {
        matches!(
            e,
            DeskEvent::AppActivated { .. } | DeskEvent::WindowCreated { .. }
        )
    })
}

fn hid_key(os: &dyn ActOs, code: u16, flags: u64) -> Result<(), PostErr> {
    for down in [true, false] {
        os.post_hid(&SyntheticEvent::new(RawEvent::Key { code, down, flags }))?;
    }
    Ok(())
}

/// `piece` holds at most `MAX_UNICODE_UNITS` UTF-16 units.
fn hid_piece(os: &dyn ActOs, piece: &str) -> Result<(), PostErr> {
    for down in [true, false] {
        os.post_hid(&SyntheticEvent::new(RawEvent::Unicode {
            text: piece.to_string(),
            down,
        }))?;
    }
    Ok(())
}

fn cmd_only() -> KeyCombo {
    KeyCombo {
        cmd: true,
        ..KeyCombo::default()
    }
}

/// Nothing is aimed at an app: a name typed into the user's chat or terminal would be sent by the return.
/// No esc on failure, it would hit whatever has the keyboard then.
pub(super) fn spotlight(os: &dyn ActOs, a: &ResolvedAction, query: &str) -> Actuation {
    let front_before = os.frontmost_pid();
    let up_already = os.spotlight_up();
    let opened = if up_already {
        hid_key(os, KEY_A, key_flags(&cmd_only()))
    } else {
        hid_key(os, KEY_SPACE, key_flags(&cmd_only()))
    };
    if opened.is_err() {
        return unsent(not_performed(AxErr::ApiDisabled));
    }
    // OS clock, not summed sleeps: a slow `spotlight_up` costs time they do not see.
    let wait_from = os.now_ms();
    while !os.spotlight_up() {
        if os.now_ms().saturating_sub(wait_from) >= SPOTLIGHT_WAIT_MS {
            crate::atlas::logfile::line("[atlas-act] spotlight not_open");
            return unsent(not_performed(AxErr::SpotlightNotOpen));
        }
        // The cmd+space went out already: a stop is uncertain (it may have toggled Spotlight).
        if os.may_continue().is_err() {
            return unsent(Delivery::SentUncertain);
        }
        os.sleep_ms(SPOTLIGHT_POLL_MS);
    }
    // Keys went out already: a stop now is uncertain, and leaves Spotlight as it is.
    let stopped = || unsent(Delivery::SentUncertain);
    let lost_focus = || {
        crate::atlas::logfile::line("[atlas-act] spotlight lost_focus");
        unsent(Delivery::SentUncertain)
    };
    for piece in split_utf16(query, MAX_UNICODE_UNITS) {
        if os.may_continue().is_err() {
            return stopped();
        }
        if !os.spotlight_up() {
            return lost_focus();
        }
        if hid_piece(os, &piece).is_err() {
            return unsent(Delivery::SentUncertain);
        }
    }
    if os.may_continue().is_err() {
        return stopped();
    }
    crate::atlas::logfile::line(if up_already {
        "[atlas-act] spotlight already_up"
    } else {
        "[atlas-act] spotlight opened"
    });
    let _ = os.drain_events();
    let baseline = os.frontmost_pid();
    // The last OS call before the return: whatever the bookkeeping above took, a window that took the
    // keyboard meanwhile must not get the return.
    if !os.spotlight_up() {
        return lost_focus();
    }
    if hid_key(os, KEY_RETURN, 0).is_err() {
        let _ = hid_key(os, KEY_ESC, 0);
        return unsent(not_performed(AxErr::ApiDisabled));
    }
    let mut waited = 0;
    let by = loop {
        let moved = os
            .frontmost_pid()
            .is_some_and(|p| Some(p) != baseline && Some(p) != front_before);
        if moved {
            break Some("front");
        }
        let events = os.drain_events();
        let launch = |e: &&DeskEvent| spotlight_evidence(std::slice::from_ref(*e));
        if let Some(e) = events.iter().find(launch) {
            break Some(event_kind(e));
        }
        if waited >= SPOTLIGHT_VERIFY_MS {
            break None;
        }
        os.sleep_ms(SPOTLIGHT_POLL_MS);
        waited += SPOTLIGHT_POLL_MS;
    };
    if let Some(by) = by {
        log_verified(a, false, by);
    }
    Actuation {
        delivery: Delivery::Sent,
        verify: if by.is_some() {
            VerifyOutcome::Verified
        } else {
            VerifyOutcome::NoEvidence
        },
    }
}
