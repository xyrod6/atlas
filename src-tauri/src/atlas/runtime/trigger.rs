//! The triggers of a planner's turn (`when`): steps that Atlas does by itself at the moment when a control shows what
//! they wait for. The executor reads the controls many times a second (`looks`, `Input::Looked`); nothing here waits.
//!
//! - The gate judges every step when the trigger is set (one that would need the person's yes is not set: nobody could
//!   ask in time) and again when it is done.
//! - The first step is done on the screen that the trigger was set on, with what the control shows now: a new reading
//!   of the window would come too late. The actuator looks at the live element before it acts, as always. That is only
//!   for a step on an element or with a known focus, and only while the same windows are there. Any other step is an
//!   ordinary command: it gets a new reading of the window first.
//! - A turn with triggers is over when none of them stands any more. Its `done` or its next turn waits for that.
//! - They belong to the task: whatever ends it or takes the controls away (a stop, a new request, the person's hands,
//!   a locked screen, a question) clears them, at the end of the very step that heard of it (`go_on_watching`).

use std::collections::VecDeque;

use super::gate::is_macos_question;
use super::*;
use crate::atlas::resolver::normalize;
use crate::atlas::trigger::{Looks, On, Seen, Step, Test, Trigger};

/// How many may stand at once.
const MAX_TRIGGERS: usize = 8;
/// What a control shows, in a receipt.
const SHOWN_MAX: usize = 60;

pub(super) struct Standing {
    trigger: Trigger,
    /// The screen that its elements belong to.
    snap: Snapshot,
    /// The control; `None`: it is looked for by its name, or was lost.
    node: Option<NodeId>,
    /// An element of its steps is not on `snap`: they are found again when it is time.
    missing: bool,
    set_ms: u64,
    /// What the control showed last.
    last: String,
}

/// The triggers of the turn.
pub(super) struct Watch {
    epoch: Epoch,
    standing: Vec<Standing>,
    /// The steps of the one that came true, as far as they are not done yet.
    steps: VecDeque<Step>,
    /// The turn is written to its end: the next one begins when nothing stands any more.
    replan: bool,
}

impl Watch {
    fn is_over(&self) -> bool {
        self.standing.is_empty() && self.steps.is_empty()
    }
}

/// Press the element `id` of `snap`.
fn press(snap: &Snapshot, id: NodeId) -> ResolvedAction {
    ResolvedAction {
        action: Action::Press,
        target: Some(id),
        pid: snap.app.pid,
        bundle_id: snap.app.bundle_id.clone(),
    }
}

/// What is called `name` on the screen. `Err`: more than one that could be pressed.
fn named(snap: &Snapshot, name: &str) -> Option<Result<NodeId, ()>> {
    let asked = normalize(name);
    let node = |id: NodeId| snap.nodes.get(id.0 as usize);
    let says = |n: &&Node| {
        let value = n.value.as_deref().filter(|_| !is_secure(n));
        let texts = [Some(n.title.as_str()), Some(n.desc.as_str()), value];
        texts.into_iter().flatten().any(|t| normalize(t) == asked)
    };
    let can = |n: &Node| n.actions.iter().any(|a| a == "press");
    let found: Vec<&Node> = snap.nodes.iter().filter(says).collect();
    let first = found.first()?;
    // The text of a button stands in an element of its own.
    let mut buttons: Vec<NodeId> = (found.iter())
        .filter_map(|n| {
            std::iter::successors(Some(*n), |n| n.parent.and_then(node))
                .take(3)
                .find(|n| can(n))
                .map(|n| n.id)
        })
        .collect();
    buttons.dedup();
    Some(match buttons[..] {
        [] => Ok(first.id),
        [one] => Ok(one),
        _ => Err(()),
    })
}

fn is_secure(n: &Node) -> bool {
    n.subrole.as_deref() == Some("AXSecureTextField")
}

fn seen_in(snap: &Snapshot, id: NodeId) -> Option<Seen> {
    let n = snap.nodes.get(id.0 as usize)?;
    Some(Seen {
        title: n.title.clone(),
        desc: n.desc.clone(),
        value: n.value.clone().filter(|_| !is_secure(n)),
        enabled: None,
    })
}

fn shown(seen: &Seen) -> String {
    let mut text: String = seen.shows().chars().take(SHOWN_MAX).collect();
    text.retain(|c| !c.is_control());
    text
}

/// The control of `anchor`. What it shows may be all that it is known by, and that changes: then it is the one of its
/// kind in its place.
fn control(snap: &Snapshot, anchor: &Anchor) -> Option<NodeId> {
    const NEAR: f64 = 4.0;
    let in_place = |n: &&Node| {
        let same_kind = n.role == anchor.identity.role && n.subrole == anchor.identity.subrole;
        let at = n.frame.as_ref().zip(anchor.frame.as_ref());
        same_kind && at.is_some_and(|(a, b)| (a.x - b.x).abs() <= NEAR && (a.y - b.y).abs() <= NEAR)
    };
    locate(snap, anchor).or_else(|| {
        let mut there = snap.nodes.iter().filter(in_place).map(|n| n.id);
        let one = there.next()?;
        there.next().is_none().then_some(one)
    })
}

impl Standing {
    /// Its elements on the screen `snap`, where the control is `node`. `Err`: one of its steps has none there.
    fn moves_to(&mut self, snap: &Snapshot, node: Option<NodeId>) -> Result<(), &'static str> {
        self.snap = snap.clone();
        self.node = node;
        self.missing = true;
        let mut trigger = self.trigger.clone();
        let steps = trigger.steps.iter_mut().chain(&mut trigger.otherwise);
        for step in steps {
            if let Step::Do { action, anchor } = step {
                let is_it =
                    matches!((&trigger.on, &*anchor), (On::Control(c), Some(a)) if *c == **a);
                let now = node.filter(|_| is_it).map(|n| anchor_of(snap, n));
                *action = relocate(action.clone(), now.as_ref().or(anchor.as_deref()), snap)?;
            }
        }
        self.trigger = trigger;
        self.missing = false;
        Ok(())
    }

    /// Whether it is true now, by a newer reading of the whole window. `answers`: the control itself still does.
    fn is_true_in(&mut self, snap: &Snapshot, answers: bool) -> bool {
        let found = match &self.trigger.on {
            On::Control(anchor) => control(snap, anchor),
            On::Named(name) => match named(snap, name) {
                Some(Ok(id)) => Some(id),
                Some(Err(())) => {
                    // There, but nobody can say which one to press.
                    self.node = None;
                    self.last = "more than one of that name".to_string();
                    return self.trigger.test == Test::Appears;
                }
                None => None,
            },
        };
        let Some(id) = found else {
            if answers && self.trigger.test != Test::Gone {
                return false;
            }
            self.node = None;
            // Of a window that was not read to its end nobody knows what is not in it.
            let gone = self.trigger.test == Test::Gone && !snap.view_cut;
            if gone {
                let _ = self.moves_to(snap, None);
            }
            return gone;
        };
        let _ = self.moves_to(snap, Some(id));
        let seen = seen_in(snap, id).unwrap_or_default();
        self.last = shown(&seen);
        seen.is(&self.trigger.test)
    }
}

impl Runtime {
    /// A `when` line: judged on a screen of now, then it stands.
    pub(super) fn set_trigger(
        &mut self,
        trigger: Trigger,
        snap: Snapshot,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        if !self.planner_active {
            return self.settle(fx);
        }
        self.what = Some(clip(&trigger.what));
        if self.stranger(&snap.app).is_some() {
            return self.refuse(fx, "other_app");
        }
        let mut standing = Standing {
            node: None,
            missing: false,
            set_ms: now,
            last: String::new(),
            snap,
            trigger,
        };
        if let Err((code, hint)) = self.may_stand(&mut standing) {
            return self.refuse_with_hint(fx, code, hint);
        }
        // Nothing was done to the screen: the next line can use the same reading.
        self.latest_used = false;
        self.what = None;
        let epoch = self.planner_epoch;
        let watch = self.watch.get_or_insert_with(|| Watch {
            epoch,
            standing: Vec::new(),
            steps: VecDeque::new(),
            replan: false,
        });
        watch.standing.push(standing);
        crate::atlas::logfile::line(&format!(
            "[atlas-watch] set, {} standing",
            watch.standing.len()
        ));
        self.settle(fx);
    }

    /// Whether it can be watched and every step of it may be done without asking: else the code and what helps.
    fn may_stand(&self, s: &mut Standing) -> Result<(), (&'static str, &'static str)> {
        if (self.watch.as_ref()).is_some_and(|w| w.standing.len() >= MAX_TRIGGERS) {
            return Err(("too_many_triggers", "at most 8 when lines stand at once"));
        }
        if let On::Control(anchor) = &s.trigger.on {
            let id = control(&s.snap, anchor).ok_or(("stale_target", "stale_target"))?;
            let node = &s.snap.nodes[id.0 as usize];
            if is_secure(node) {
                return Err(("blocked_secure_field", "blocked_secure_field"));
            }
            let seen = seen_in(&s.snap, id).unwrap_or_default();
            let wants_number = matches!(s.trigger.test, Test::Number(..));
            if wants_number
                && seen.number().is_none()
                && seen.shows().contains(|c: char| c.is_ascii_digit())
            {
                let hint = "that element shows more than one number; watch the element that shows only the one you mean, or use is or has";
                return Err(("no_single_number", hint));
            }
            s.node = Some(id);
            s.last = shown(&seen);
        }
        let snap = s.snap.clone();
        s.moves_to(&snap, s.node).map_err(|code| (code, code))?;
        for step in s.trigger.steps.iter().chain(&s.trigger.otherwise) {
            let action = match step {
                Step::Do { action, .. } => action.clone(),
                // What is not there yet is judged when it is.
                Step::PressIt => match s.node {
                    Some(id) => press(&snap, id),
                    None => continue,
                },
            };
            self.would_ask(action, &snap)?;
        }
        Ok(())
    }

    /// `Ok`: the gate lets `a` through as it is.
    fn would_ask(
        &self,
        a: ResolvedAction,
        snap: &Snapshot,
    ) -> Result<(), (&'static str, &'static str)> {
        if is_macos_question(&a, snap) {
            return Err(("blocked_macos_question", "blocked_macos_question"));
        }
        if a.pid == self.own_pid {
            return Err(("blocked_own_process", "blocked_own_process"));
        }
        let a = prepare(a, snap).map_err(|code| (code, code))?;
        let source = Source::Do(a.clone());
        match self.weigh(&a, &source, self.words_for(&source), snap).risk {
            Risk::Safe => Ok(()),
            Risk::Block(r) => Err((block_code(r), block_code(r))),
            Risk::Confirm(_) => Err((
                "needs_a_yes",
                "a step of it needs the user's yes, which cannot be waited for at that moment: write that step as a line of its own",
            )),
        }
    }

    /// What is to be read for the triggers now. `None`: none stands, or something else is being done.
    pub fn looks(&self) -> Option<Looks> {
        let w = self.watch.as_ref().filter(|w| !w.standing.is_empty())?;
        let busy = !w.steps.is_empty() || self.turn.is_some() || self.inflight.is_some();
        if busy || !self.cell.may_act() {
            return None;
        }
        let controls = (w.standing.iter())
            .map(|s| Some((s.snap.id, s.node?)))
            .collect();
        // After a window came or went the screen of a trigger is an old one: a new one now leaves time for its step.
        let lost = w.standing.iter().find(|s| {
            s.node.is_none()
                || matches!(s.trigger.test, Test::Gone | Test::Appears)
                || !self.freshness.same_windows_since(s.snap.taken_ms)
        });
        Some(Looks {
            controls,
            tree: lost.map(|s| s.snap.app.clone()),
        })
    }

    /// Whether a trigger stands or its steps are being done.
    pub fn watches(&self) -> bool {
        self.watch.is_some()
    }

    /// The controls were read: the first trigger that has come true is carried out, or one whose time is over ends.
    pub(super) fn on_looked(
        &mut self,
        controls: Vec<Option<Seen>>,
        tree: Option<Snapshot>,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        let Some(w) = self.watch.as_mut() else {
            return;
        };
        let mut came = None;
        let seen = controls.into_iter().chain(std::iter::repeat(None));
        for (i, (s, mut seen)) in w.standing.iter_mut().zip(seen).enumerate() {
            let node = s.node.and_then(|n| s.snap.nodes.get(n.0 as usize));
            if let (Some(seen), Some(true)) = (&mut seen, node.map(is_secure)) {
                seen.value = None;
            }
            let by_control = match (&seen, s.node) {
                (Some(seen), Some(_)) => {
                    s.last = shown(seen);
                    seen.is(&s.trigger.test)
                }
                // It is not where it was: only the whole window says whether it is gone.
                (None, Some(_)) if tree.is_none() => {
                    s.node = None;
                    false
                }
                _ => false,
            };
            let by_tree =
                !by_control && (tree.as_ref()).is_some_and(|t| s.is_true_in(t, seen.is_some()));
            let in_time = now.saturating_sub(s.set_ms) <= s.trigger.within_ms;
            if (by_control || by_tree) && in_time {
                came = Some((i, seen.filter(|_| by_control)));
                break;
            }
        }
        if let Some((i, seen)) = came {
            return self.came_true(i, seen, now, fx);
        }
        let late = |s: &Standing| now.saturating_sub(s.set_ms) > s.trigger.within_ms;
        if let Some(i) = w.standing.iter().position(late) {
            let s = w.standing.remove(i);
            w.steps = s.trigger.otherwise.into();
            let then = if w.steps.is_empty() {
                ""
            } else {
                ", so the steps behind else"
            };
            let note = format!(
                "{}: that did not come within {} s, it last showed {:?}{then}",
                clip(&s.trigger.what),
                s.trigger.within_ms / 1000,
                s.last
            );
            crate::atlas::logfile::line("[atlas-watch] the time is over");
            self.latest_used = true;
            self.planner_clean = false;
            self.note(note);
        }
    }

    fn came_true(&mut self, i: usize, seen: Option<Seen>, now: u64, fx: &mut Vec<Effect>) {
        let Some(w) = self.watch.as_mut() else {
            return;
        };
        let mut s = w.standing.remove(i);
        w.steps = s.trigger.steps.into();
        // Time went by: what was read when it was set says nothing about the screen of now.
        self.latest_used = true;
        let after = now.saturating_sub(s.set_ms);
        crate::atlas::logfile::line(&format!("[atlas-watch] came true after {after} ms"));
        let first = w.steps.pop_front();
        self.note(format!(
            "{}: that came after {}.{} s, it showed {:?}",
            clip(&s.trigger.what),
            after / 1000,
            after % 1000 / 100,
            s.last
        ));
        // The control as it is now: its name decides what pressing it means.
        if let (Some(seen), Some(n)) = (
            seen,
            s.node.and_then(|n| s.snap.nodes.get_mut(n.0 as usize)),
        ) {
            (n.title, n.desc, n.value) = (seen.title, seen.desc, seen.value);
        }
        let (action, anchor) = match first {
            Some(Step::PressIt) => match s.node {
                Some(id) => (press(&s.snap, id), None),
                None => {
                    self.what = Some("Press it".to_string());
                    return self.refuse(fx, "stale_target");
                }
            },
            Some(Step::Do { action, anchor }) => (action, anchor),
            None => return,
        };
        self.refresh_frontmost();
        if s.missing {
            return self.begin(Work::Do { action, anchor }, now, fx);
        }
        let knows_where = action.target.is_some()
            || matches!(action.action, Action::Key(_)) && s.snap.focus.is_some();
        let here = (self.frontmost.as_ref()).is_some_and(|f| f.pid == s.snap.app.pid);
        if knows_where && here && self.freshness.same_windows_since(s.snap.taken_ms) {
            self.at_once = true;
            let epoch = self.planner_epoch;
            self.vet(action.clone(), Source::Do(action), &s.snap, epoch, now, fx);
            self.at_once = false;
        } else {
            // What it is on is found again by what that is called now.
            let now_called = action.target.map(|t| anchor_of(&s.snap, t));
            let anchor = now_called.map(Box::new).or(anchor);
            self.begin(Work::Do { action, anchor }, now, fx);
        }
    }

    /// The turn is written to its end. `true`: what follows waits for the triggers.
    pub(super) fn replan_waits(&mut self) -> bool {
        match self.watch.as_mut() {
            Some(w) => {
                w.replan = true;
                true
            }
            None => false,
        }
    }

    /// At the end of every step of the runtime: the next step of a trigger, the end of all, or the next turn.
    pub(super) fn go_on_watching(&mut self, now: u64, fx: &mut Vec<Effect>) {
        let Some(w) = self.watch.as_mut() else {
            return;
        };
        let epoch = self.epoch.current();
        if self.killed || !self.planner_active || w.epoch != epoch || self.planner_epoch != epoch {
            self.watch = None;
            return crate::atlas::logfile::line("[atlas-watch] cleared, the task does not go on");
        }
        if self.turn.is_some() || self.inflight.is_some() {
            return;
        }
        if self.planner_halted {
            // What they were set for did not happen as it was written.
            let left = !w.is_over();
            w.standing.clear();
            w.steps.clear();
            if left {
                self.planner_clean = false;
                self.note(SKIPPED.to_string());
            }
        }
        let Some(w) = self.watch.as_mut() else {
            return;
        };
        if let Some(step) = w.steps.pop_front() {
            let Step::Do { action, anchor } = step else {
                // Only the first step knows which control that was.
                self.what = Some("Press it".to_string());
                return self.refuse(fx, "stale_target");
            };
            return self.begin(Work::Do { action, anchor }, now, fx);
        }
        if w.is_over() {
            let replan = w.replan;
            self.watch = None;
            if replan {
                self.replan(now, fx);
            }
        }
    }
}
