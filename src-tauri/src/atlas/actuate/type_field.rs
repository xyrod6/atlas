//! Typing into a field: focus the target (by `AXFocused`, else one guarded click like a person would),
//! wait for the app's focus to land, check that what receives the keys takes text, then type.

use super::*;

/// WebView2 answers `AttributeUnsupported` or `Failure` for a rich-text box that cannot take `AXFocused`: the click
/// fallback still runs. Any other code ends without a click.
const AX_FAILURE: i32 = -25200;
const AX_ATTRIBUTE_UNSUPPORTED: i32 = -25205;

#[derive(Clone)]
pub(super) struct TypeCtx {
    /// For the log.
    seen: String,
    frame: Option<Rect>,
    /// Only a text box may be clicked: `type` is safe-class, so a click on a button or link would press it with
    /// no confirmation.
    text_entry: bool,
    /// May be a text box once focused: the selection read after the focus decides.
    maybe_text: bool,
    /// Focusing page text presses nothing.
    page_text: bool,
    /// Focused, never clicked.
    typed_value: bool,
    /// Web combo boxes open their list on ArrowDown whatever the Cmd flag says, so no caret-to-end key is sent.
    combo_box: bool,
}

impl TypeCtx {
    pub(super) fn of(f: &TargetFacts) -> TypeCtx {
        TypeCtx {
            seen: format!(
                "{} settable {} press {} selection {}",
                f.role,
                f.settable,
                f.actions.iter().any(|a| a == "press"),
                f.has_selection.is_some()
            ),
            frame: f.frame,
            text_entry: is_text_box(f),
            maybe_text: is_maybe_text_box(f),
            page_text: is_page_text(f),
            typed_value: is_typed_value(&f.role) && !is_text_box(f),
            combo_box: f.role == "AXComboBox",
        }
    }

    /// A button, link, range control or page: the focus must not be moved onto it.
    fn definitely_not_text(&self) -> bool {
        !self.text_entry && !self.maybe_text && !self.page_text && !self.typed_value
    }
}

fn log_not_a_text_box(pid: i32, who: &str, ctx: &TypeCtx) {
    crate::atlas::logfile::line(&format!(
        "[atlas-act] pid {pid} type refused: not a text box ({who}; target {})",
        ctx.seen
    ));
}

enum FocusPoll {
    Landed,
    Never,
    Stopped(RefuseReason),
    Secure,
}

/// Bounded by summed sleeps and by the OS clock (a slow AX read costs time the sleeps do not count).
/// `secure_first`: after a click, which may have landed in a password box.
fn poll_focus(os: &dyn ActOs, pid: i32, node: NodeId, secure_first: bool) -> FocusPoll {
    let start = os.now_ms();
    let mut waited = 0;
    loop {
        if secure_first && os.secure_focus(pid) {
            return FocusPoll::Secure;
        }
        if let Err(r) = os.may_continue() {
            return FocusPoll::Stopped(r);
        }
        if matches!(os.focus_is(node), Ok(true)) {
            return FocusPoll::Landed;
        }
        if waited >= FOCUS_WAIT_MS || os.now_ms().saturating_sub(start) >= FOCUS_WAIT_MS {
            return FocusPoll::Never;
        }
        os.sleep_ms(FOCUS_POLL_MS);
        waited += FOCUS_POLL_MS;
    }
}

/// `Ok(clicked)`: focused, and `clicked` means the caret sits where the fallback click landed.
/// `Err` is the final result: nothing was typed.
fn focus_for_typing(
    os: &dyn ActOs,
    a: &ResolvedAction,
    node: NodeId,
    ctx: &TypeCtx,
) -> Result<bool, Actuation> {
    if let Err(r) = os.may_continue() {
        return Err(unsent(Delivery::Refused(r)));
    }
    if let Err(r) = guard(os, a.pid, Cover::NotApplicable) {
        return Err(unsent(Delivery::Refused(r)));
    }
    // Typed text goes to the app that has the keyboard, and that may be the HUD or another app.
    if let Err(r) = activate_if_behind(os, a.pid) {
        return Err(unsent(Delivery::Refused(r)));
    }
    // Decided from the app's own focus, not the target's `AXFocused` flag, which a window or unrelated element can
    // also report. `ax_focus` is harmless on a focused element.
    let focus_first = !matches!(os.focus_is(node), Ok(true));
    if let Err(r) = os.may_continue() {
        return Err(unsent(Delivery::Refused(r)));
    }
    if focus_first {
        // `ax_focus` on a button moves the focus onto it, and a later `key return` would press it.
        if ctx.definitely_not_text() {
            log_not_a_text_box(a.pid, "target", ctx);
            return Err(unsent(not_performed(AxErr::NotATextBox)));
        }
        let code = os.ax_focus(node);
        if code != 0 {
            crate::atlas::logfile::line(&format!(
                "[atlas-act] pid {} ax_focus failed, code {code}, frame {}",
                a.pid,
                if ctx.frame.is_some() { "yes" } else { "no" }
            ));
            let cannot_take_focus = code == AX_ATTRIBUTE_UNSUPPORTED || code == AX_FAILURE;
            if ctx.typed_value {
                return Err(unsent(not_performed(AxErr::AttributeUnsupported)));
            }
            // `NotATextBox`, since `AttributeUnsupported` would tell the planner to press it by pixel. A Chromium
            // rich-text box reports a group role, so "maybe text" still gets the guarded click.
            if !(ctx.text_entry || ctx.maybe_text && cannot_take_focus) {
                return Err(unsent(not_performed(AxErr::NotATextBox)));
            }
            if !cannot_take_focus {
                return Err(unsent(not_performed(AxErr::AttributeUnsupported)));
            }
            return click_to_focus(os, a, node, ctx, true).map(|()| true);
        }
    }
    // A success code from `ax_focus` does not mean the app's focus is on this element, and the events go to the
    // app's focus. Chromium needs a few more frames, so poll.
    match poll_focus(os, a.pid, node, false) {
        FocusPoll::Landed => return Ok(false),
        FocusPoll::Stopped(r) => return Err(unsent(Delivery::Refused(r))),
        FocusPoll::Never | FocusPoll::Secure => {}
    }
    crate::atlas::logfile::line(&format!(
        "[atlas-act] pid {} focus never landed after ax_focus, trying the click ({})",
        a.pid,
        if ctx.frame.is_some() {
            "frame known"
        } else {
            "no frame"
        }
    ));
    // Chromium/WebView2 rich-text boxes ignore `AXFocused`: click into the field like a person would.
    click_to_focus(os, a, node, ctx, false).map(|()| true)
}

/// One guarded click on the field's centre, never retried. Once posted, every failure but a secure field is
/// `SentUncertain`: the click may have pressed something, so the receipt must not say a retry is safe.
fn click_to_focus(
    os: &dyn ActOs,
    a: &ResolvedAction,
    node: NodeId,
    ctx: &TypeCtx,
    maybe_text_ok: bool,
) -> Result<(), Actuation> {
    let no_focus = || unsent(not_performed(AxErr::AttributeUnsupported));
    if ctx.typed_value {
        return Err(no_focus());
    }
    if !(ctx.text_entry || maybe_text_ok && ctx.maybe_text) {
        crate::atlas::logfile::line(&format!(
            "[atlas-act] pid {} click-to-focus skipped: the target is not a text box",
            a.pid
        ));
        // Not `attribute_unsupported`, which tells the planner to press this element by pixel.
        return Err(unsent(not_performed(AxErr::NotATextBox)));
    }
    let Some(at) = ctx.frame.as_ref().and_then(frame_center) else {
        return Err(no_focus());
    };
    if let Err(r) = point_guard(os, a.pid, at) {
        crate::atlas::logfile::line(&format!(
            "[atlas-act] pid {} click-to-focus refused by the point guard",
            a.pid
        ));
        return Err(unsent(Delivery::Refused(r)));
    }
    // A pid-level guard is not enough: a sticky toolbar of the same app can sit over the field.
    if covered_by_other(os, at, node) {
        crate::atlas::logfile::line(&format!(
            "[atlas-act] pid {} click-to-focus refused, another element at the point",
            a.pid
        ));
        return Err(unsent(Delivery::Refused(RefuseReason::Covered)));
    }
    if let Err(r) = os.may_continue() {
        return Err(unsent(Delivery::Refused(r)));
    }
    let ptr = Ptr {
        os,
        pid: a.pid,
        flags: 0,
    };
    let clicked = click_events(&ptr, at, MouseButton::Left, 1);
    ptr.restore();
    if clicked != Delivery::Sent {
        // A refused first event sent nothing; a later one may have clicked something.
        crate::atlas::logfile::line(&format!(
            "[atlas-act] pid {} click-to-focus click not delivered",
            a.pid
        ));
        return Err(unsent(clicked));
    }
    let uncertain = || unsent(Delivery::SentUncertain);
    match poll_focus(os, a.pid, node, true) {
        FocusPoll::Landed => {
            crate::atlas::logfile::line(&format!(
                "[atlas-act] pid {} click-to-focus landed",
                a.pid
            ));
            Ok(())
        }
        FocusPoll::Secure => Err(unsent(Delivery::Refused(RefuseReason::SecureField))),
        FocusPoll::Stopped(_) => Err(uncertain()),
        FocusPoll::Never => {
            crate::atlas::logfile::line(&format!(
                "[atlas-act] pid {} click-to-focus clicked, focus never landed",
                a.pid
            ));
            Err(uncertain())
        }
    }
}

/// The click went out, so any stop is uncertain, except a secure field.
fn after_click(r: Actuation) -> Actuation {
    match r.delivery {
        Delivery::Refused(RefuseReason::SecureField) => r,
        Delivery::Refused(_) | Delivery::NotPerformed(_) => unsent(Delivery::SentUncertain),
        Delivery::Sent | Delivery::SentUncertain => r,
    }
}

/// Clears the field, then types. Empty text clears only. The target is not secure (`actuate` checked).
pub(super) fn replace_text(
    os: &dyn ActOs,
    a: &ResolvedAction,
    ctx: &TypeCtx,
    steps: &[TypingStep],
) -> Actuation {
    let Some(node) = a.target else {
        return unsent(not_performed(AxErr::InvalidUIElement));
    };
    let clicked = match focus_for_typing(os, a, node, ctx) {
        Ok(c) => c,
        Err(done) => return done,
    };
    let r = replace_focused(os, a, node, ctx, steps);
    if clicked {
        after_click(r)
    } else {
        r
    }
}

fn replace_focused(
    os: &dyn ActOs,
    a: &ResolvedAction,
    node: NodeId,
    ctx: &TypeCtx,
    steps: &[TypingStep],
) -> Actuation {
    let receiver = os.key_receiver(node);
    let takes_text = match receiver {
        KeyReceiver::Target => {
            ctx.text_entry || (ctx.maybe_text && os.has_selection(node).is_some())
        }
        KeyReceiver::Focused => os.focused_takes_text(),
    };
    if !takes_text {
        log_not_a_text_box(
            a.pid,
            match receiver {
                KeyReceiver::Target => "target",
                KeyReceiver::Focused => "focused",
            },
            ctx,
        );
        return unsent(not_performed(AxErr::NotATextBox));
    }
    let mut io = OsTypeIo {
        os,
        pid: a.pid,
        node,
        receiver,
        partial: false,
        panel: false,
    };
    let report = run_typing(steps, &mut io, &Pacing::default());
    let (delivery, verify) = typing_result(&report);
    if io.partial && matches!(delivery, Delivery::NotPerformed(_)) {
        return unsent(Delivery::SentUncertain);
    }
    typed(a, delivery, verify)
}

pub(super) fn typed(a: &ResolvedAction, delivery: Delivery, verify: VerifyOutcome) -> Actuation {
    if verify == VerifyOutcome::Verified {
        log_verified(a, false, "echo");
    }
    Actuation { delivery, verify }
}

/// An app reports a selection a moment after the double click that made it.
pub(super) const SELECTION_WAIT_MS: u64 = 300;

fn value_there(os: &dyn ActOs, node: NodeId) -> Option<String> {
    match os.key_receiver(node) {
        KeyReceiver::Target => os.read_value(node),
        KeyReceiver::Focused => os.read_focused_value(),
    }
}

/// The selection, only if it is all of the text there.
fn all_selected(os: &dyn ActOs, node: NodeId) -> Option<TextSelection> {
    let len = value_there(os, node)?.encode_utf16().count();
    os.focused_selection()
        .filter(|s| s.at == 0 && s.len > 0 && s.len == len)
}

/// Did the act before this one enter a field that selected all of its text? It may take a moment.
pub(super) fn entering_selected(os: &dyn ActOs, node: NodeId, own: Option<&Selected>) -> bool {
    let Some(Selected::Entered { before, again }) = own else {
        return false;
    };
    let mut waited = 0;
    while value_there(os, node).is_some_and(|v| !v.is_empty()) {
        if let Some(now) = all_selected(os, node) {
            return *again || before.as_ref() != Some(&now);
        }
        if waited >= SELECTION_WAIT_MS {
            break;
        }
        os.sleep_ms(FOCUS_POLL_MS);
        waited += FOCUS_POLL_MS;
    }
    false
}

/// Types over `own` (what Atlas just selected), or without `must` over all the text of a field just entered. Anything
/// else: nothing is typed, it would delete the person's words. `actuate` checked non-empty and not secure.
pub(super) fn type_over(
    os: &dyn ActOs,
    a: &ResolvedAction,
    ctx: &TypeCtx,
    text: &str,
    own: Option<&Selected>,
    must: bool,
) -> Actuation {
    let Some(node) = a.target else {
        return unsent(not_performed(AxErr::InvalidUIElement));
    };
    let ready = os
        .may_continue()
        .and_then(|()| guard(os, a.pid, Cover::NotApplicable))
        .and_then(|()| activate_if_behind(os, a.pid))
        .and_then(|()| os.may_continue());
    if let Err(r) = ready {
        return unsent(Delivery::Refused(r));
    }
    if !matches!(os.focus_is(node), Ok(true)) {
        return unsent(not_performed(AxErr::NothingSelected));
    }
    let Some(selected) = os.focused_selection() else {
        return unsent(not_performed(AxErr::AttributeUnsupported));
    };
    if selected.len == 0 && value_there(os, node).as_deref() == Some("") {
        let steps: Vec<_> = chunks(text).into_iter().map(TypingStep::Chunk).collect();
        return replace_focused(os, a, node, ctx, &steps);
    }
    let meant = if must {
        matches!(own, Some(Selected::Text(s)) if *s == selected)
    } else {
        all_selected(os, node).is_some()
    };
    if !meant {
        return unsent(not_performed(AxErr::NothingSelected));
    }
    replace_focused(os, a, node, ctx, &plan_over(text))
}

/// The focus comes first: a field focused later selects all of its text, and an address bar shows other text then.
/// A selection changes nothing, so any failure is "not performed".
pub(super) fn select_text(
    os: &dyn ActOs,
    a: &ResolvedAction,
    ctx: &TypeCtx,
    words: &str,
) -> (Actuation, Option<TextSelection>) {
    let no = |d: Delivery| (unsent(d), None);
    let Some(node) = a.target else {
        return no(not_performed(AxErr::InvalidUIElement));
    };
    if let Err(done) = focus_for_typing(os, a, node, ctx) {
        return (done, None);
    }
    let Some(value) = os.read_value(node) else {
        return no(not_performed(AxErr::AttributeUnsupported));
    };
    let (at, len) = match find_words(&value, words) {
        Ok(place) => place,
        Err(e) => return no(not_performed(e)),
    };
    if let Err(r) = os.may_continue() {
        return no(Delivery::Refused(r));
    }
    if os.select_range(node, at, len) != 0 {
        return no(not_performed(AxErr::ActionUnsupported));
    }
    let mut waited = 0;
    loop {
        // The focused element may be inside the target with offsets of its own, so compare the words.
        let there = os.focused_selection().filter(|s| s.text == words);
        if there.is_some() && os.selected_range(node) == Some((at, len)) {
            log_verified(a, false, "selection");
            let done = Actuation {
                delivery: Delivery::Sent,
                verify: VerifyOutcome::Verified,
            };
            return (done, there);
        }
        if waited >= SELECTION_WAIT_MS {
            return no(not_performed(AxErr::ActionUnsupported));
        }
        os.sleep_ms(FOCUS_POLL_MS);
        waited += FOCUS_POLL_MS;
    }
}

/// A field that reports no selection is typed into only when it reads back as empty.
/// `actuate` checked that `text` is non-empty and the target not secure.
pub(super) fn type_text(
    os: &dyn ActOs,
    a: &ResolvedAction,
    ctx: &TypeCtx,
    text: &str,
    planned: Option<&[TypingStep]>,
) -> Actuation {
    let Some(node) = a.target else {
        return unsent(not_performed(AxErr::InvalidUIElement));
    };
    let clicked = match focus_for_typing(os, a, node, ctx) {
        Ok(c) => c,
        Err(done) => return done,
    };
    let r = type_focused(os, a, node, ctx, clicked && !ctx.combo_box, text, planned);
    if clicked {
        after_click(r)
    } else {
        r
    }
}

fn type_focused(
    os: &dyn ActOs,
    a: &ResolvedAction,
    node: NodeId,
    ctx: &TypeCtx,
    caret_to_end: bool,
    text: &str,
    planned: Option<&[TypingStep]>,
) -> Actuation {
    let receiver = os.key_receiver(node);
    // The element that has the keys must be a text box: a focused button (even inside an editable target) would
    // take a typed space as a press, with no confirmation.
    let takes_text = match receiver {
        KeyReceiver::Target => {
            ctx.text_entry || (ctx.maybe_text && os.has_selection(node).is_some())
        }
        KeyReceiver::Focused => os.focused_takes_text(),
    };
    if !takes_text {
        log_not_a_text_box(
            a.pid,
            match receiver {
                KeyReceiver::Target => "target",
                KeyReceiver::Focused => "focused",
            },
            ctx,
        );
        return unsent(not_performed(AxErr::NotATextBox));
    }
    let owned;
    let steps = match (receiver, planned) {
        (KeyReceiver::Target, Some(steps)) => steps,
        _ => {
            let empty = |v: Option<String>| v.filter(String::is_empty).map(|_| false);
            let has_selection = match receiver {
                KeyReceiver::Target => os
                    .has_selection(node)
                    .or_else(|| empty(os.read_value(node))),
                KeyReceiver::Focused => os
                    .focused_has_selection()
                    .or_else(|| empty(os.read_focused_value())),
            };
            let Some(has_selection) = has_selection else {
                return unsent(not_performed(AxErr::AttributeUnsupported));
            };
            match plan(
                text,
                &TypeTarget {
                    secure: false,
                    has_selection,
                },
            ) {
                Ok(s) => {
                    owned = s;
                    &owned[..]
                }
                Err(_) => return unsent(Delivery::Refused(RefuseReason::SecureField)),
            }
        }
    };
    let mut io = OsTypeIo {
        os,
        pid: a.pid,
        node,
        receiver,
        partial: false,
        panel: false,
    };
    // A click leaves the caret where it landed: the text goes at the end, never into the middle of a draft.
    if caret_to_end {
        let value = match receiver {
            KeyReceiver::Target => os.read_value(node),
            KeyReceiver::Focused => os.read_focused_value(),
        };
        if value.as_deref() != Some("") {
            if let Err(r) = io.may_continue() {
                return unsent(Delivery::Refused(r));
            }
            if io.post_caret_to_end().is_err() {
                return unsent(not_performed(AxErr::ApiDisabled));
            }
        }
    }
    let report = run_typing(steps, &mut io, &Pacing::default());
    let (delivery, verify) = typing_result(&report);
    // A refused post after an earlier event of the same chunk went out: text may have landed.
    if io.partial && matches!(delivery, Delivery::NotPerformed(_)) {
        return unsent(Delivery::SentUncertain);
    }
    typed(a, delivery, verify)
}

pub(super) const KEY_GAP_MS: u64 = 40;

/// Key by key, for a date, time or number that is no text box. A full part hands the keyboard to the next; whatever
/// has it then must take text and be no password.
pub(super) fn type_by_key(
    os: &dyn ActOs,
    a: &ResolvedAction,
    ctx: &TypeCtx,
    text: &str,
) -> Actuation {
    let Some(node) = a.target else {
        return unsent(not_performed(AxErr::InvalidUIElement));
    };
    if let Err(done) = focus_for_typing(os, a, node, ctx) {
        return done;
    }
    let before = os.read_value(node);
    let panel = os.in_file_panel(a.pid);
    for (i, key) in text.graphemes(true).enumerate() {
        if i > 0 {
            os.sleep_ms(KEY_GAP_MS);
        }
        let stop = |d: Delivery| unsent(if i > 0 { Delivery::SentUncertain } else { d });
        if os.secure_focus(a.pid) {
            return stop(Delivery::Refused(RefuseReason::SecureField));
        }
        if !os.focused_takes_text() {
            log_not_a_text_box(a.pid, "focused", ctx);
            return stop(not_performed(AxErr::NotATextBox));
        }
        if let Err(r) = os.may_continue() {
            return stop(Delivery::Refused(r));
        }
        for down in [true, false] {
            let text = key.to_string();
            let ev = SyntheticEvent::new(RawEvent::Unicode { text, down });
            if post_typed(os, a.pid, panel, &ev).is_err() {
                return if down {
                    stop(not_performed(AxErr::ApiDisabled))
                } else {
                    unsent(Delivery::SentUncertain)
                };
            }
        }
    }
    let mut waited = 0;
    loop {
        let now = os.read_value(node);
        // A number must read back as typed. Of a text only the change can be told.
        let there = match (text.parse::<f64>(), &now) {
            (Ok(n), Some(now)) => now.trim().parse() == Ok(n),
            (_, now) => now.is_some() && *now != before,
        };
        if there {
            return typed(a, Delivery::Sent, VerifyOutcome::Verified);
        }
        if waited >= SELECTION_WAIT_MS {
            if let Some(now) = now.filter(|n| !n.is_empty()) {
                os.tell_shown(&now);
            }
            return typed(a, Delivery::Sent, VerifyOutcome::NoEvidence);
        }
        os.sleep_ms(FOCUS_POLL_MS);
        waited += FOCUS_POLL_MS;
    }
}
