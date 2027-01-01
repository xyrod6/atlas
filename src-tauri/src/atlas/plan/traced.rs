//! The port's lines of the trace (`crate::atlas::trace`): what the hand was asked, and what the planner then
//! took. Only the port calls them, and only where there is a trace.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{json, Value};

use super::hand::{FastHand, SURE};
use super::line::Cmd;
use super::menu::{combo, Command};
use super::port::{to_action, verb_of};
use super::selection::Selection;
use super::steps::{clean, controls, offered, smallest_at, Shown, IDS};
use crate::atlas::action::{Action, ResolvedAction};
use crate::atlas::capture::Shot;
use crate::atlas::model::{NodeId, Snapshot, SnapshotId};
use crate::atlas::runtime::PlannerRequest;
use crate::atlas::trace::Trace;

/// What a question offered under one letter.
#[derive(Debug)]
pub(super) struct Letter {
    pub letter: String,
    pub role: String,
    pub name: String,
    pub node: Option<NodeId>,
    /// Of a command; else "".
    pub shortcut: String,
}

/// The letters of a question about `snap`, and how many controls there were to choose from.
#[derive(Debug)]
pub(super) struct Offered {
    pub snap: SnapshotId,
    pub letters: Vec<Letter>,
    pub controls: usize,
    /// What the question said is selected: those words are not for the trace.
    pub selection: Option<Selection>,
}

impl Offered {
    /// The first `shown` of `offer` have a letter, and the commands and keys after them.
    pub fn of(snap: SnapshotId, offer: &[Shown], shown: usize, keyboard: &[Command]) -> Offered {
        let controls = offer[..shown].iter().map(|c| Letter {
            letter: String::new(),
            role: c.control.role.to_string(),
            name: c.name(),
            node: Some(c.control.node.id),
            shortcut: String::new(),
        });
        let commands = keyboard.iter().map(|c| Letter {
            letter: String::new(),
            role: "Command".to_string(),
            name: clean(&c.name),
            node: None,
            shortcut: c.shortcut.clone(),
        });
        let mut letters: Vec<Letter> = controls.chain(commands).collect();
        for (i, l) in letters.iter_mut().enumerate() {
            l.letter = IDS.get(i..=i).unwrap_or_default().to_string();
        }
        Offered {
            snap,
            letters,
            controls: offer.len(),
            selection: None,
        }
    }
}

/// What became of one decision of the hand.
pub(super) struct Outcome<'a> {
    pub outcome: &'static str,
    pub why: Option<&'a str>,
    pub sure: f64,
    pub took: Duration,
}

#[derive(Default)]
pub(super) struct Tracer {
    pub to: Trace,
    /// The last question that had letters.
    last: Option<Offered>,
}

impl Tracer {
    pub fn new(to: Trace) -> Tracer {
        Tracer { to, last: None }
    }

    /// A turn starts: nobody has said yet that the task is over, and a new task was asked nothing.
    pub fn begin(&mut self, req: &PlannerRequest) {
        self.to.said("");
        if req.turn.index == 0 {
            self.last = None;
        }
    }

    /// The hand's turn at step `step` of a task.
    pub fn step(
        &mut self,
        req: &PlannerRequest,
        hand: &mut FastHand,
        offered: Option<Offered>,
        step: usize,
        how: Outcome,
    ) {
        let seen = hand.traced.as_mut().map(std::mem::take).unwrap_or_default();
        // Of two questions about the step the first one: `offered` has its letters.
        let of = |key: &str| seen.iter().find(|(q, _)| !q[key].is_null());
        let (question, answer) = of("step").map_or((&Value::Null, &Value::Null), |(q, a)| (q, a));
        let letters = offered.as_ref().map_or(&[][..], |o| &o.letters[..]);
        let letter = |pick: &Value| match pick.as_u64() {
            Some(i) => letters.get(i as usize).map(|l| l.letter.clone()),
            None => pick
                .as_str()
                .map(|s| if s == "done" { "1" } else { "0" }.to_string()),
        };
        let mut question = question["step"].clone();
        if let Some(s) = offered.as_ref().and_then(|o| o.selection.as_ref()) {
            let text = question.as_str().unwrap_or_default();
            question = text.replace(&s.line(), &s.line_without_words()).into();
        }
        self.to.write(req.epoch.0, || {
            let mut line = json!({
                "kind": "ask", "what": "step", "step": step, "turn": req.turn.index,
                "app": req.snapshot.app.name, "question": question,
                "letters": listed(letters), "controls": offered.as_ref().map(|o| o.controls),
                "top": top(answer, letter), "p": answer["p"], "sure": how.sure,
                "outcome": how.outcome, "why": how.why, "ms": how.took.as_millis() as u64,
            });
            // The text it was then asked for.
            if let Some((_, written)) = of("write") {
                line["text"] = written["text"].clone();
            }
            line
        });
        self.last = offered.or(self.last.take());
    }

    /// The hand's look for the one control `what`.
    pub fn find(
        &mut self,
        req: &PlannerRequest,
        hand: &mut FastHand,
        what: &str,
        hit: bool,
        took: Duration,
    ) {
        let seen = hand.traced.as_mut().map(std::mem::take).unwrap_or_default();
        let (question, answer) = seen
            .last()
            .map_or((&Value::Null, &Value::Null), |(q, a)| (q, a));
        let els = question["els"].as_array().map_or(&[][..], Vec::as_slice);
        let id = |i: usize| {
            IDS.get(i..=i)
                .map_or_else(|| format!("#{i}"), str::to_string)
        };
        let letters: Vec<Letter> = els
            .iter()
            .enumerate()
            .map(|(i, e)| Letter {
                letter: id(i),
                role: e[0].as_str().unwrap_or_default().to_string(),
                name: clean(e[1].as_str().unwrap_or_default()),
                node: None,
                shortcut: String::new(),
            })
            .collect();
        let letter = |pick: &Value| pick.as_u64().map(|i| id(i as usize));
        let sure = answer["sure"].as_f64().unwrap_or(SURE);
        self.to.write(req.epoch.0, || {
            json!({
                "kind": "ask", "what": "find", "turn": req.turn.index, "app": req.snapshot.app.name,
                "question": what, "letters": listed(&letters), "controls": letters.len(),
                "top": top(answer, letter), "p": answer["p"], "sure": sure,
                "outcome": if hit { "did" } else { "planner" },
                "why": if question.is_null() { Some("not asked") } else { None },
                "ms": took.as_millis() as u64,
            })
        });
        if !letters.is_empty() {
            let (snap, controls) = (req.snapshot.id, letters.len());
            self.last = Some(Offered {
                snap,
                letters,
                controls,
                selection: None,
            });
        }
    }

    /// A turn of the planner: all it wrote, and what its commands (`acted`) were aimed at.
    pub fn planner(
        &self,
        req: &PlannerRequest,
        raw: &str,
        acted: &[Cmd],
        refs: &BTreeMap<u32, NodeId>,
        shot: Option<&Shot>,
    ) {
        let s = &req.snapshot;
        let there = offered(controls(s));
        let did: Vec<Value> = acted
            .iter()
            .filter_map(|cmd| {
                let (a, _) = to_action(cmd, s, refs, shot).ok()?;
                let (role, name, node) = met(s, &there, &a);
                let letter = self.letter(s.id, &a.action, node, role.as_deref(), name.as_deref());
                Some(json!({"cmd": verb_of(cmd), "role": role, "name": name, "letter": letter}))
            })
            .collect();
        let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
        self.to.write(
            req.epoch.0,
            || json!({"kind": "planner", "turn": req.turn.index, "raw": lines, "did": did}),
        );
    }

    /// The letter in the last question of what a command met.
    fn letter(
        &self,
        snap: SnapshotId,
        action: &Action,
        node: Option<NodeId>,
        role: Option<&str>,
        name: Option<&str>,
    ) -> Option<&str> {
        let last = self.last.as_ref()?;
        let find = |is: &dyn Fn(&Letter) -> bool| last.letters.iter().find(|l| is(l));
        let by_name = || find(&|l| Some(l.role.as_str()) == role && Some(l.name.as_str()) == name);
        let found = match action {
            Action::Key(k) => find(&|l| combo(&l.shortcut).as_ref() == Some(k)),
            Action::MenuPath(_) => by_name(),
            // Another screen numbers its elements anew.
            _ => find(&|l| last.snap == snap && node.is_some() && l.node == node).or_else(by_name),
        };
        found.map(|l| l.letter.as_str())
    }
}

/// Role, name and element of what `a` is aimed at.
fn met(
    s: &Snapshot,
    there: &[Shown],
    a: &ResolvedAction,
) -> (Option<String>, Option<String>, Option<NodeId>) {
    match &a.action {
        Action::MenuPath(path) => {
            let name = path.last().map(|n| clean(n));
            return (Some("Command".to_string()), name, None);
        }
        Action::Key(_)
        | Action::Release(_)
        | Action::OpenApp(_)
        | Action::OpenUrl(_)
        | Action::Screenshot { .. } => return (None, None, None),
        _ => {}
    }
    let at = match a.action {
        Action::ClickAt { x, y, .. } | Action::Hover { x, y } => Some((x, y)),
        Action::DragAt { from, .. } => Some(from),
        _ => None,
    };
    let node = a
        .target
        .or_else(|| at.and_then(|(x, y)| Some(smallest_at(there, x, y)?.control.node.id)))
        // Typed where the cursor is.
        .or(s.focus.filter(|_| at.is_none()));
    let Some(n) = node.and_then(|id| s.nodes.get(id.0 as usize)) else {
        return (None, None, None);
    };
    let shown = there.iter().find(|c| c.control.node.id == n.id);
    let (role, name) = shown.map_or_else(
        || {
            let name = if n.title.is_empty() {
                &n.desc
            } else {
                &n.title
            };
            (n.role.clone(), clean(name))
        },
        |c| (c.control.role.to_string(), c.name()),
    );
    (Some(role), Some(name), node)
}

fn listed(letters: &[Letter]) -> Vec<Value> {
    letters
        .iter()
        .map(|l| json!([l.letter, l.role, l.name]))
        .collect()
}

/// The most likely answers of the hand, each by its letter.
fn top(answer: &Value, letter: impl Fn(&Value) -> Option<String>) -> Vec<Value> {
    let all = answer["top"].as_array().map_or(&[][..], Vec::as_slice);
    all.iter().map(|t| json!([letter(&t[0]), t[1]])).collect()
}
