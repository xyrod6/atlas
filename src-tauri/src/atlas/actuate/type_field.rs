//! Typing into a field: focus the target (by `AXFocused`, else one guarded click like a person would),
//! wait for the app's focus to land, check that what receives the keys takes text, then type.

use super::*;

/// `AXError` codes an `ax_focus` can answer with when the element simply cannot take `AXFocused`
/// (WebView2 answers `AttributeUnsupported` or `Failure` for a rich-text box): the click fallback
/// still runs. Any other code (API disabled, invalid element, ...) means the app cannot be driven
/// that way at all, and ends without a click.
const AX_FAILURE: i32 = -25200;
const AX_ATTRIBUTE_UNSUPPORTED: i32 = -25205;

/// What `focus_for_typing` knows about the element, from the live read of the target.
#[derive(Clone)]
pub(super) struct TypeCtx {
    /// For the log: what a refused target was, and why it is no text box.
    seen: String,
    frame: Option<Rect>,
    /// The target is a text box (`is_text_box`), so the click fallback may click it. A `type` is
    /// safe-class: a click on a button, link or slider aimed at by mistake would press it with no
    /// confirmation.
    text_entry: bool,
    /// The target may be a text box once it has the focus (`is_maybe_text_box`): it is focused, and the
    /// selection read after the focus decides. Neither this nor `text_entry`: definitely not text.
    maybe_text: bool,
    /// The target is page text (`is_page_text`): no text box, but focusing it presses nothing.
    page_text: bool,
    /// `is_typed_value`, and no text box: it is focused, and never clicked.
    typed_value: bool,
    /// An `AXComboBox`: web combo boxes open their list on ArrowDown whatever the Cmd flag says, so the
    /// caret-to-end key after a click is not sent to one.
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

    /// A target that can never take text, and that the focus must not be moved onto: a button, a link,
    /// a range control, the page. (Page text and "maybe text" are focused first.)
    fn definitely_not_text(&self) -> bool {
        !self.text_entry && !self.maybe_text && !self.page_text && !self.typed_value
    }
}

/// A typed text was refused because the element that would get the keys is no text box. `who` is
/// `target` or `focused` (the receiver).
fn log_not_a_text_box(pid: i32, who: &str, ctx: &TypeCtx) {
    crate::atlas::logfile::line(&format!(
        "[atlas-act] pid {pid} type refused: not a text box ({who}; target {})",
        ctx.seen
    ));
}

/// Where the wait for the app's focus ended.
enum FocusPoll {
    Landed,
    /// The budget ran out; the focus is not on the element.
    Never,
    /// The kill switch or the epoch said stop.
    Stopped(RefuseReason),
    /// A secure field has the focus (only asked when the caller wants it).
    Secure,
}

/// Looks at the app's focus now, then every `FOCUS_POLL_MS`, for up to `FOCUS_WAIT_MS` by the summed
/// sleeps and by the OS clock (a slow AX read costs time the sleeps do not count). The kill switch is
/// asked before every look. `secure_first`: a secure focus outranks everything else, checked before each
/// look (after a click, which may have landed in a password box).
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

/// Focuses the typing target (when the app's focus is elsewhere) and waits for the app to report it.
/// `Ok(clicked)`: the focus is on the target, and `clicked` says it got there by the click fallback
/// (the caret then sits where the click landed). `Err` is the final result: nothing was typed.
fn focus_for_typing(
    os: &dyn ActOs,
    a: &ResolvedAction,
    node: NodeId,
    ctx: &TypeCtx,
) -> Result<bool, Actuation> {
    // The kill switch right before the first act of this mechanism (activation).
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
    // Whether to focus is decided from the app's own focus, not from the target's `AXFocused` flag
    // (`Mechanism::EchoType::focus_first`, which a window or unrelated element can also report).
    // Undeterminable counts as "not focused": `ax_focus` is harmless on a focused element.
    let focus_first = !matches!(os.focus_is(node), Ok(true));
    // Activation and the read took time: a kill that landed in them stops the act before `ax_focus`.
    if let Err(r) = os.may_continue() {
        return Err(unsent(Delivery::Refused(r)));
    }
    if focus_first {
        // `ax_focus` on a button moves the app's focus onto it, and a later `key return` would press
        // it: a target that can never take text is refused before the focus is touched.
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
            // Not a text box: whatever the code, the receipt is `NotATextBox`. `AttributeUnsupported`
            // tells the planner to click the middle, which would press this element by pixel. A "maybe
            // text" element (a Chromium rich-text box reports a group role) whose `AXFocused` fails
            // that way is the one exception: it gets the guarded click, and the selection it reads
            // afterwards decides (`type_focused`).
            if !(ctx.text_entry || ctx.maybe_text && cannot_take_focus) {
                return Err(unsent(not_performed(AxErr::NotATextBox)));
            }
            if !cannot_take_focus {
                return Err(unsent(not_performed(AxErr::AttributeUnsupported)));
            }
            // The box cannot take `AXFocused` (nothing moved, so there is nothing to wait for).
            return click_to_focus(os, a, node, ctx, true).map(|()| true);
        }
    }
    // A success code from `ax_focus` (or the element's own `AXFocused`) does not mean the app's focus
    // is this element, and the events go to the app's focus. Undeterminable counts as "no". The
    // first look is immediate; Chromium needs a few more frames, so look again every `FOCUS_POLL_MS`.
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

/// The last resort for a focus that never landed: one click on the field's frame centre, aimed (the point belongs to the
/// app, and the element there is the target or inside it, so a toolbar or popup of the same app over
/// the field refuses), then the focus is awaited again. A field that is now a secure one outranks
/// everything else (the click may have landed in a password box). Never retried. `Ok` = the focus is on
/// `node`. Once the click is posted every failure but a secure field is `SentUncertain`: the click
/// may have pressed something, so the receipt must not say "nothing happened, retry is safe".
/// `maybe_text_ok`: a "maybe text" element may be clicked too (only after its `ax_focus` failed with
/// a code that says the element cannot take `AXFocused`).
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
        // Its own receipt: `attribute_unsupported` tells the planner to click the middle, which would
        // press this element by pixel.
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
    // The lookups above take time; the last check comes right before the first pointer event.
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

/// After the click fallback, whatever stopped the act is uncertain (the click went out), except a
/// secure field, which is a refusal whatever came before.
fn after_click(r: Actuation) -> Actuation {
    match r.delivery {
        Delivery::Refused(RefuseReason::SecureField) => r,
        Delivery::Refused(_) | Delivery::NotPerformed(_) => unsent(Delivery::SentUncertain),
        Delivery::Sent | Delivery::SentUncertain => r,
    }
}

/// Replacing the whole value of a target: focus it, then clear it (select all, delete) and type the
/// new text. Like `type_text` it focuses and checks that the receiver takes text, but the steps come
/// from `plan_replace`, so no selection is ever read and no caret-to-end is sent: the field is cleared
/// first. Empty text clears only; the target is not secure (`actuate` checked).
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

/// The result of typing, with a line in the log when the field echoed the text.
pub(super) fn typed(a: &ResolvedAction, delivery: Delivery, verify: VerifyOutcome) -> Actuation {
    if verify == VerifyOutcome::Verified {
        log_verified(a, false, "echo");
    }
    Actuation { delivery, verify }
}

/// How long a selection may take to show: an app tells it a moment after the double click that made it.
pub(super) const SELECTION_WAIT_MS: u64 = 300;

/// The value of what receives the keys that go to `node`.
fn value_there(os: &dyn ActOs, node: NodeId) -> Option<String> {
    match os.key_receiver(node) {
        KeyReceiver::Target => os.read_value(node),
        KeyReceiver::Focused => os.read_focused_value(),
    }
}

/// The selection in what receives the keys, if it is all of the text there.
fn all_selected(os: &dyn ActOs, node: NodeId) -> Option<TextSelection> {
    let len = value_there(os, node)?.encode_utf16().count();
    os.focused_selection()
        .filter(|s| s.at == 0 && s.len > 0 && s.len == len)
}

/// Did the act before this one go into a field that selected all of its text for it? It may take a moment.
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

/// Typing over the selection in the target, which has the focus already: a field that gets it now may select all of
/// its text, or what the person had selected there. `must`: only over `own`, what Atlas selected right before;
/// else over all of the text of a field that was only entered. Anything else is selected, or nothing: nothing is
/// typed, it would delete the person's words or stand beside the ones it is meant to replace. `text` is non-empty
/// and the target is not secure (`actuate` checked both, here and for `select_text`).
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

/// Selects `words` in the target's text by their place in it, and reads the selection back: its place and its words.
/// The focus first: a field that gets it later selects all of its text, and an address bar shows other text then.
/// A selection changes nothing, so whatever goes wrong was "not performed". With it: what is selected now.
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
        // The focused element may be one inside the target, with places of its own: there the words must be the same.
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

/// Typing into a target: focus it, then type into whatever receives the keys. `planned`: the typing
/// steps, when the selection of the target was readable at snapshot time. Otherwise (and whenever the
/// focus stands for the target by containment, so the keys go to another element) the selection is
/// read now from the element that receives the keys. A field that still reports no selection is typed
/// into only when it reads back as empty (nothing there to replace); otherwise nothing is posted.
/// `text` is non-empty and the target is not secure (`actuate` checked both).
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
    // The focus matches the target by identity, which says nothing about editability: a button that
    // takes the focus would get the typed space as a press, with no confirmation. The element that
    // receives the keys must be a text box. The target itself is one by its facts, or (a "maybe text"
    // element, e.g. Chromium rich text) by the selection it reads now that it has the focus. The app's
    // focused element is asked: the focus match vetted the target, not the element that has the keys
    // (a button inside an editable target).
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
    // A click (not into a combo box, see `TypeCtx`) leaves the caret where it landed: into a field
    // that may hold a draft the text goes at the end, never into the middle of it.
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

/// Between two characters of `type_by_key`.
pub(super) const KEY_GAP_MS: u64 = 40;

/// Typing into a date, a time or a number that is no text box (`is_typed_value`), as a person does: it gets the keyboard,
/// then one key after the other. A full part hands the keyboard to the next, so the target may lose it; what has it
/// then must take text too, and be no password. What was there is typed over by the field itself. `text` is
/// non-empty and the target is not secure (`actuate` checked both).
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
        // A number has to be there as it was typed. Of a text only the change can be told.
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
