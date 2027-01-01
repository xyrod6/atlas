//! Vetting a resolved action before it is done: perform it, refuse it, or ask the user first.

use super::ending::is_dialog;
use super::gate::{is_macos_question, Weighed};
use super::*;
use crate::atlas::resolver::{is_live, name_in_tree, same_words};
use crate::atlas::said;

/// What `type` goes over after this action of the planner.
pub(super) fn selection_made_by(a: &ResolvedAction, anchor: Option<&Anchor>) -> Option<TypesOver> {
    let anchor = anchor.cloned();
    match &a.action {
        Action::Key(k) => {
            let key = k.key.to_ascii_lowercase();
            let plain = !(k.shift || k.opt || k.ctrl);
            let is_text = |a: &Anchor| is_text_role(&a.identity.role);
            match key.as_str() {
                "a" if k.cmd && plain => anchor.map(TypesOver::All),
                m if k.shift && is_caret_move(m) => anchor.map(|a| TypesOver::Part(Spot::In(a))),
                "return" | "enter"
                    if plain
                        && !k.cmd
                        && a.bundle_id == "com.apple.finder"
                        // In a text field return opens no rename box.
                        && !anchor.as_ref().is_some_and(is_text) =>
                {
                    Some(TypesOver::RenameBox)
                }
                // Tab goes to the next field, and with a held key to another app or page; cmd+l to the address.
                "tab" if !(k.cmd || k.opt || k.ctrl) => Some(TypesOver::Entered(None)),
                "l" if k.cmd && plain => Some(TypesOver::Entered(None)),
                // Get Info in Calendar: the event's title has the cursor.
                "i" if k.cmd && plain && a.bundle_id == "com.apple.iCal" => {
                    Some(TypesOver::Entered(None))
                }
                // New Folder: its name is open like one that is changed.
                "n" if k.cmd
                    && k.shift
                    && !(k.opt || k.ctrl)
                    && a.bundle_id == "com.apple.finder" =>
                {
                    Some(TypesOver::RenameBox)
                }
                _ => None,
            }
        }
        // The same by the menu, whatever its language; without a name to change the box is not there.
        Action::Press
            if a.bundle_id == "com.apple.finder"
                && anchor
                    .as_ref()
                    .is_some_and(|a| a.identity.role == "AXMenuItem") =>
        {
            Some(TypesOver::RenameBox)
        }
        Action::Press => Some(TypesOver::Entered(Some(Spot::In(anchor?)))),
        Action::ClickAt {
            x,
            y,
            button: MouseButton::Left,
            count,
            mods,
        } => {
            let at = Spot::At(*x, *y);
            Some(if *count > 1 || mods.shift {
                TypesOver::Part(at)
            } else {
                TypesOver::Entered(Some(at))
            })
        }
        Action::DragAt { from, .. } => Some(TypesOver::Part(Spot::At(from.0, from.1))),
        Action::SelectText(_) => anchor.map(|a| TypesOver::Part(Spot::In(a))),
        _ => None,
    }
}

/// As the last command of a turn it leaves the choice in the menu to be made.
pub(super) fn opens_a_menu(action: &Action, role: Option<&str>) -> bool {
    match action {
        Action::ShowMenu => true,
        Action::MenuPath(path) => path.len() == 1,
        Action::Press => matches!(role, Some("AXPopUpButton" | "AXMenuButton")),
        _ => false,
    }
}

/// Whether "verified" says the action did what it was meant to, not only that something changed: a point may
/// be beside the control, a key says nothing of its effect, text can land at the wrong place.
fn proves_itself(a: &ResolvedAction, snap: &Snapshot, brought: Option<&Anchor>) -> bool {
    let node = a.target.and_then(|t| snap.nodes.get(t.0 as usize));
    match &a.action {
        // With ctrl it is a right click.
        Action::ClickAt { mods, .. } if mods.ctrl => false,
        Action::ClickAt {
            x,
            y,
            button: MouseButton::Left,
            count: 1,
            ..
        } if a.target.is_none() => is_known_point(snap, *x, *y, brought),
        Action::ClickAt { count, .. } => {
            node.is_some_and(|n| *count == 1 || !is_text_role(&n.role))
        }
        Action::TypeText(_) | Action::TypeOver { must: false, .. } => {
            node.is_some_and(|n| n.value.as_deref() == Some(""))
        }
        Action::Key(_) | Action::DragAt { .. } => false,
        _ => true,
    }
}

/// Never in a text box (the place counts), on a menu (the choice is open), or in a dialog, where the button
/// beside the meant one closes it too.
fn is_known_point(snap: &Snapshot, x: f64, y: f64, brought: Option<&Anchor>) -> bool {
    let node = |id: NodeId| snap.nodes.get(id.0 as usize);
    let (Some(top), Some(p)) = (node_at(snap, x, y).and_then(node), name_in_tree(snap, x, y))
    else {
        return false;
    };
    let is_there = |b: &Anchor| {
        is_live(b) || (top.identifier != SEEN && same_words(&p.name, &b.identity.title))
    };
    let menu = opens_a_menu(&Action::Press, Some(&p.role)) || p.role == "AXMenuBarItem";
    let up = std::iter::successors(Some(top), |n| n.parent.and_then(node));
    let in_dialog = up.take(snap.nodes.len()).any(is_dialog);
    brought.is_none_or(is_there) && !p.is_box() && !menu && !in_dialog
}

fn typed_over(
    over: &TypesOver,
    text: &str,
    target: Option<NodeId>,
    snap: &Snapshot,
) -> Option<Action> {
    let t = target?;
    let is_it = |s: &Anchor| anchor_matches(s, &anchor_of(snap, t));
    let node = snap.nodes.get(t.0 as usize)?;
    let is_there = |s: &Spot| match s {
        Spot::In(a) => is_it(a),
        Spot::At(x, y) => node
            .frame
            .is_some_and(|f| (f.x..=f.x + f.w).contains(x) && (f.y..=f.y + f.h).contains(y)),
    };
    let type_over = |must| Action::TypeOver {
        text: text.to_string(),
        must,
    };
    match over {
        TypesOver::All(s) => is_it(s).then(|| Action::ReplaceText(text.to_string())),
        TypesOver::Part(s) => is_there(s).then(|| type_over(true)),
        // A text of several lines keeps the selection it had, which may be the user's.
        TypesOver::Entered(at) => {
            let there = at.as_ref().is_none_or(is_there);
            (there && is_text_role(&node.role) && node.role != "AXTextArea")
                .then(|| type_over(false))
        }
        TypesOver::RenameBox => {
            let n = node;
            // The box hangs right under the app (`walk`); a search or tag field lies deeper.
            let is_box =
                snap.focus == Some(t) && n.role == "AXTextField" && n.parent == Some(NodeId(0));
            let name = text.trim_end_matches(['\r', '\n']);
            if !is_box || name.is_empty() {
                return None;
            }
            // Finder selects the name without its ending: a new name without one keeps it.
            let kept = n
                .value
                .as_deref()
                .and_then(name_ending)
                .filter(|_| name_ending(name).is_none())
                .map_or(String::new(), |e| format!(".{e}"));
            Some(Action::ReplaceText(format!(
                "{name}{kept}{}",
                &text[name.len()..]
            )))
        }
    }
}

/// A click this close (points) to a text box was meant for it.
const NEAR_TEXT_BOX: f64 = 40.0;
/// A focused group up to this height may be an editor of its own; a higher one is a part of the page.
const MAX_EDITOR_GROUP_H: f64 = 300.0;
/// Text boxes named in the note about a refused `type`.
const MAX_NAMED_BOXES: usize = 5;

/// Never a password field.
fn text_boxes(snap: &Snapshot) -> impl Iterator<Item = &Node> {
    snap.nodes
        .iter()
        .filter(|n| is_text_role(&n.role) && n.subrole.as_deref() != Some("AXSecureTextField"))
}

/// Only a text without control characters: a line break could send what is there.
pub(super) fn fills(a: &ResolvedAction) -> Option<NodeId> {
    let (Action::TypeText(t) | Action::ReplaceText(t) | Action::SetValue(t)) = &a.action else {
        return None;
    };
    a.target.filter(|_| !t.chars().any(char::is_control))
}

/// A box can be 20 points high, and a click beside it gives the focus to the page: then the nearest text box
/// is meant. `None`: the target stays.
fn missed_text_box(
    a: &ResolvedAction,
    snap: &Snapshot,
    clicked: Option<(f64, f64)>,
) -> Option<NodeId> {
    let node = |id: NodeId| snap.nodes.get(id.0 as usize);
    let target = a.target.or(snap.focus).and_then(node);
    let mut up = target;
    while let Some(n) = up {
        if is_text_role(&n.role) || is_typed_value(&n.role) {
            return None;
        }
        up = n.parent.and_then(node);
    }
    let frame = target.and_then(|n| n.frame);
    let (x, y) = match a.target {
        Some(_) => frame_center(&frame?)?,
        None => clicked?,
    };
    if let (Some(n), Some(f)) = (target, frame) {
        // A web editor can be a plain group.
        let here = x >= f.x && x <= f.x + f.w && y >= f.y && y <= f.y + f.h;
        if n.role == "AXGroup" && here && f.h <= MAX_EDITOR_GROUP_H {
            return None;
        }
    }
    text_boxes(snap)
        .filter_map(|n| {
            let f = n.frame.filter(|f| f.w > 0.0 && f.h > 0.0)?;
            let dx = (f.x - x).max(x - f.x - f.w).max(0.0);
            let dy = (f.y - y).max(y - f.y - f.h).max(0.0);
            Some((dx.hypot(dy), n.id))
        })
        .filter(|(d, _)| *d <= NEAR_TEXT_BOX)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, id)| id)
}

/// Longest ending of a file name ("pages", "sqlite3").
const MAX_ENDING: usize = 10;

/// Not everything after a dot is an ending: "St. Moritz", "2026.12.22".
fn name_ending(name: &str) -> Option<&str> {
    let (stem, end) = name.rsplit_once('.')?;
    let ok = !stem.is_empty()
        && end.len() <= MAX_ENDING
        && end.chars().all(|c| c.is_ascii_alphanumeric())
        && end.chars().any(|c| c.is_ascii_alphabetic());
    ok.then_some(end)
}

impl Runtime {
    pub(super) fn vet(
        &mut self,
        a: ResolvedAction,
        source: Source,
        snap: &Snapshot,
        epoch: Epoch,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        let mut a = a;
        let brought = self.brought.take();
        // A macOS permission or password question is the person's: the task ends.
        if is_macos_question(&a, snap) {
            self.end_planner(fx);
            return self.refuse(fx, "blocked_macos_question");
        }
        if self.planner_active && matches!(a.action, Action::TypeText(_) | Action::ReplaceText(_)) {
            self.planner_text_boxes = text_boxes(snap)
                .take(MAX_NAMED_BOXES)
                .map(|n| format!("{:?}", name_or_role(snap, n.id)))
                .collect();
            if let Some(t) = missed_text_box(&a, snap, self.planner_clicked) {
                a.target = Some(t);
            }
        }
        let mut a = match prepare(a, snap) {
            Ok(a) => a,
            Err(reason) => return self.refuse(fx, reason),
        };
        // `type` goes over only a selection the planner itself made, never the user's.
        if let (true, Some(over), Action::TypeText(text)) =
            (self.planner_active, &self.planner_types_over, &a.action)
        {
            if let Some(over) = typed_over(over, text, a.target, snap) {
                a.action = over;
            }
        }
        if self.planner_active {
            let proven = proves_itself(&a, snap, brought.as_deref());
            self.planner_proven &= proven;
            self.ending.does(&a, snap, proven);
        }
        // Atlas never acts on its own windows: it could answer its own question, or change its own settings.
        if a.pid == self.own_pid {
            return self.refuse(fx, "blocked_own_process");
        }
        if self.planner_active {
            self.what = Some(describe(&a, snap));
        }
        // cmd+space from a planner is typed into the app in front, and the lines after it go there too:
        // Spotlight has its own action.
        if self.planner_active && matches!(source, Source::Do(_)) {
            if let Action::Key(k) = &a.action {
                if k.key.eq_ignore_ascii_case("space") && k.cmd && !(k.shift || k.opt || k.ctrl) {
                    return self.refuse_with_hint(fx, "use_spotlight", "use spotlight \"name\"");
                }
            }
        }
        // A screenshot makes a file and takes the clipboard: only when asked for.
        let shot = matches!(
            (&a.action, &source),
            (Action::Screenshot { .. }, Source::Do(_))
        );
        if shot && !said::asks_for_a_picture(self.words_for(&source)) {
            let hint = "the user did not ask for a screenshot; you see the screen anyway";
            return self.refuse_with_hint(fx, "not_asked_for", hint);
        }
        self.look(&a, snap);
        // A spoken key is judged like any other: send, log out and Trash must ask then too.
        let Weighed { risk, question } = self.weigh(&a, &source, self.words_for(&source), snap);
        match risk {
            Risk::Block(BlockReason::Path) => {
                let hint = "open takes the name of an app, never a path";
                self.refuse_with_hint(fx, block_code(BlockReason::Path), hint)
            }
            Risk::Block(r) => self.refuse(fx, block_code(r)),
            Risk::Confirm(why) => self.ask(a, source, (why, question), snap, now, fx),
            Risk::Safe => {
                let anchor = match &a.action {
                    _ if a.target.is_some() => a.target.map(|t| anchor_of(snap, t)),
                    Action::ClickAt { x, y, .. } => {
                        node_at(snap, *x, *y).map(|n| anchor_of(snap, n))
                    }
                    Action::DragAt { from, .. } => {
                        node_at(snap, from.0, from.1).map(|n| anchor_of(snap, n))
                    }
                    _ => None,
                };
                self.what = Some(describe(&a, snap));
                self.note_sent(&a, snap);
                self.perform(a, anchor, snap.id, epoch, now, fx);
            }
        }
    }

    pub(super) fn risk_by_name(&self, a: &ResolvedAction, snap: &Snapshot) -> Risk {
        let view = AppPolicyView {
            policy: &self.policy,
            own_pid: self.own_pid,
        };
        // A key goes to whatever has the live focus, whatever target it names.
        let facts_node = match &a.action {
            Action::Key(_) => snap.focus,
            Action::ClickAt { x, y, .. } => node_at(snap, *x, *y),
            Action::DragAt { from, .. } => node_at(snap, from.0, from.1),
            _ => a.target,
        };
        let mut risk = classify(a, facts_of(snap, facts_node).as_ref(), &view);
        // A drag also ends somewhere: the stricter of the two ends decides.
        if let (Action::DragAt { to, .. }, Risk::Safe) = (&a.action, &risk) {
            risk = classify(a, facts_of(snap, node_at(snap, to.0, to.1)).as_ref(), &view);
        }
        // ... and a drop on a trash deletes, although a click on it only opens it.
        if let (Action::DragAt { to, .. }, Risk::Safe) = (&a.action, &risk) {
            // Only the front window is known, so in Finder a drop on an unknown point may be on the Trash.
            if a.bundle_id == "com.apple.finder" && node_at(snap, to.0, to.1).is_none() {
                risk = Risk::Confirm(RiskReason::UnknownTarget);
            } else if trash_at(snap, *to).is_some() {
                risk = Risk::Confirm(RiskReason::Lexicon("trash".to_string()));
            }
        }
        // What lies at a named element's middle may be an unlabelled icon: the element is judged too.
        if matches!(a.action, Action::ClickAt { .. } | Action::DragAt { .. }) && a.target.is_some()
        {
            let named = classify(a, facts_of(snap, a.target).as_ref(), &view);
            if risk_rank(&named) > risk_rank(&risk) {
                risk = named;
            }
        }
        // A press without a `press` action becomes a click at the centre: what is there is judged too.
        if let Some((x, y)) = press_click_point(snap, a) {
            let under = classify(a, facts_of(snap, node_at(snap, x, y)).as_ref(), &view);
            if risk_rank(&under) > risk_rank(&risk) {
                risk = under;
            }
        }
        risk
    }

    fn ask(
        &mut self,
        a: ResolvedAction,
        source: Source,
        (why, question): (RiskReason, Option<String>),
        snap: &Snapshot,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        // A question ends the planner's task: its plan must not run behind an open sheet, and an approval
        // performs this one action only.
        let summary = question.unwrap_or_else(|| describe(&a, snap));
        // Read before the planner's task ends.
        let user = if self.planner_active {
            self.task_user.clone()
        } else {
            self.local_user.clone()
        };
        let carry = self.planner_active.then(|| Box::new(self.carry()));
        if self.planner_active {
            self.asked_epoch = Some(self.planner_epoch);
        }
        let mem_slot = self.end_planner_as(
            TaskOutcome::Asked,
            Some(format!("asked to confirm: {summary}")),
            fx,
        );
        let (code, detail) = match &why {
            RiskReason::Lexicon(lemma) => ("lexicon", Some(lemma.clone())),
            RiskReason::KeyCombo => ("key_combo", None),
            RiskReason::UnknownTarget => ("unknown_target", None),
            RiskReason::Command => ("command", None),
            RiskReason::Address => ("address", None),
            RiskReason::OutsideApps => ("outside_apps", None),
        };
        let pending = Pending {
            summary: summary.clone(),
            detail: detail.clone(),
            reason: code,
            heard: self.speech_started,
            anchor: a.target.map(|t| anchor_of(snap, t)),
            at_points: point_anchors(&a, snap),
            snap_id: snap.id,
            snap_taken_ms: snap.taken_ms,
            app: snap.app.clone(),
            source,
            action: a,
            user,
            mem_slot,
            carry,
        };
        let rect = pending.anchor.as_ref().and_then(|a| a.frame);
        match self.book.park(pending, now) {
            Err(_) => self.refuse(fx, "too_many_pending"),
            Ok(parked) => {
                // Privacy: the code only, never the label (`detail`).
                crate::atlas::logfile::line(&format!("[atlas] confirm asked reason={code}"));
                fx.push(Effect::AskConfirm(ConfirmRequest {
                    rect,
                    id: parked.id,
                    summary,
                    app: clip(&snap.app.name),
                    reason: code.to_string(),
                    detail,
                    expires_at_ms: parked.expires_at_ms,
                }));
                self.emit_state(fx, UiState::Confirming);
            }
        }
    }

    pub(super) fn on_confirm(
        &mut self,
        req: &str,
        answer: ConfirmAnswer,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        let Some(p) = self.book.take(req, now) else {
            return;
        };
        let id = req.to_string();
        let verdict = if answer == ConfirmAnswer::Deny {
            "denied"
        } else {
            "approved"
        };
        crate::atlas::logfile::line(&format!("[atlas] confirm {verdict}"));
        if answer == ConfirmAnswer::Deny {
            fx.push(Effect::Ui(UiEvent::ConfirmClosed {
                id,
                outcome: ConfirmOutcome::Denied,
            }));
            self.not_delivered(fx, "denied", false);
            self.remember_unconfirmed(&p);
            self.last_spoken = None;
            self.settle(fx);
            return;
        }
        // One message for a request, also when it was asked about.
        self.gate.sent |= p.detail.as_deref() == Some("send");
        self.local_user = p.user.clone();
        self.local_slot = p.mem_slot;
        self.local_carry = p.carry.clone();
        fx.push(Effect::Ui(UiEvent::ConfirmClosed {
            id,
            outcome: ConfirmOutcome::Approved,
        }));
        let epoch = self.known_epoch;
        let still_fresh = match (&self.latest, &self.frontmost) {
            // A read name is not in the snapshot, and nothing tells that a canvas scrolled.
            (Some(l), Some(f)) => {
                read_name(&p).is_none()
                    && l.id == p.snap_id
                    && l.app.pid == f.pid
                    && self.freshness.may_act(p.snap_taken_ms, now).is_ok()
            }
            _ => false,
        };
        if self.paused_now() {
            self.turn = Some(Turn {
                work: Work::Approved(Box::new(p)),
                epoch,
                awaiting: false,
                retakes: 0,
            });
        } else if still_fresh {
            self.what = Some(p.summary.clone());
            self.perform(p.action, p.anchor, p.snap_id, epoch, now, fx);
        } else {
            // The app it was asked in is snapshotted, whatever is in front now.
            let app = self.approved_app(&p);
            self.turn = Some(Turn {
                work: Work::Approved(Box::new(p)),
                epoch,
                awaiting: true,
                retakes: 0,
            });
            self.request_snapshot(app, fx);
            self.emit_state(fx, UiState::Thinking);
        }
    }

    /// An approved action on a new snapshot: the same action on the same element, else nothing.
    pub(super) fn rebind(
        &mut self,
        p: Pending,
        snap: &Snapshot,
        epoch: Epoch,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        let again = match &p.source {
            Source::Say(t) => match resolve_utterance(t, snap) {
                Resolution::Local(a) => Some(a),
                _ => None,
            },
            // The node id belongs to the old snapshot: follow the anchor. Typing was settled before the question.
            Source::Do(a) => {
                let typed = matches!(
                    p.action.action,
                    Action::TypeText(_) | Action::ReplaceText(_) | Action::TypeOver { .. }
                );
                let a = if typed { &p.action } else { a };
                relocate(a.clone(), p.anchor.as_ref(), snap).ok()
            }
        };
        let Some(again) = again else {
            return self.approved_is_gone(p, now, fx);
        };
        let a = match prepare(again, snap) {
            Ok(a) => a,
            Err(reason) => return self.refuse(fx, reason),
        };
        // The same element, not one that looks the same: identical labels are told apart by place.
        let same_target = match (a.target, &p.anchor) {
            (Some(n), Some(asked)) => anchor_matches(asked, &anchor_of(snap, n)),
            (None, None) => true,
            _ => false,
        };
        // What a bare point (a pixel click, the end of a drag) was on must still be there.
        let now_at = point_anchors(&a, snap);
        // A row's anchor does not hold its text, and a key presses whatever has the focus now: the words of
        // the question must still be true.
        let tells_more = matches!(
            a.action,
            Action::ClickAt { .. }
                | Action::DragAt { .. }
                | Action::Key(_)
                | Action::TypeText(_)
                | Action::SetValue(_)
                | Action::ReplaceText(_)
                | Action::TypeOver { .. }
        );
        let question = || self.weigh(&a, &p.source, &[], snap).question;
        let same_words =
            !tells_more || question().unwrap_or_else(|| describe(&a, snap)) == p.summary;
        let same_places = same_words
            && now_at.len() == p.at_points.len()
            && now_at
                .iter()
                .zip(&p.at_points)
                .all(|(now, asked)| match (now, asked) {
                    (Some(now), Some(asked)) => anchor_matches(asked, now),
                    (None, None) => true,
                    _ => false,
                });
        if !(same_target
            && same_places
            && same_action(&a, &p.action)
            && a.pid == p.action.pid
            && a.bundle_id == p.action.bundle_id)
        {
            return self.approved_is_gone(p, now, fx);
        }
        let anchor = a.target.map(|t| anchor_of(snap, t));
        self.local_user = p.user.clone();
        self.local_slot = p.mem_slot;
        self.local_carry = p.carry.clone();
        self.what = Some(describe(&a, snap));
        self.perform(a, anchor, snap.id, epoch, now, fx);
    }

    fn approved_is_gone(&mut self, p: Pending, now: u64, fx: &mut Vec<Effect>) {
        const GONE: &str = "stale_target";
        let goes_on = p.carry.and_then(|t| another_way(*t, &p.summary, GONE));
        let Some(resumed) = goes_on else {
            return self.refuse(fx, GONE);
        };
        crate::atlas::logfile::line(&format!("[atlas] refused {GONE}"));
        if let Some(user) = &p.user {
            let did = vec![GONE.replace('_', " ")];
            self.remember_task(user, did, TaskOutcome::Failed, p.mem_slot);
        }
        self.not_delivered(fx, GONE, true);
        self.bump_and_void(fx);
        self.begin(Work::Resume(resumed), now, fx);
    }
}
