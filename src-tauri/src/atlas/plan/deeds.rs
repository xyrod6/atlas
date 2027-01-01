//! The presses, keys, menu items, drags and addresses of a task, for the look before its end (`Worker::check`): that
//! turn repeats none of them, for its list and its picture may be from before their effect.

use crate::atlas::action::{Action, KeyCombo, ResolvedAction};
use crate::atlas::actuate::{title_matches, ANCHOR_FRAME_TOLERANCE_PX};
use crate::atlas::model::{Rect, Snapshot};
use crate::atlas::resolver::{AtPoint, MAX_ICON};
use crate::atlas::runtime::{names_of, node_at, CONTAINER_ROLES};

use super::menu::{combo, Command};
use super::steps::FIELDS;

/// What may count twice when it is done twice.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Deed {
    /// A control or a menu item: its name (empty: it has none), and where it is.
    Press(String, Option<Place>),
    Key(KeyCombo),
    Drag((f64, f64), (f64, f64)),
    Address(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Place {
    /// The middle of the control, or the point that was clicked (`by_point`).
    at: (f64, f64),
    by_point: bool,
    /// The control, as far as it is known.
    frame: Option<Rect>,
}

impl Place {
    /// The same middle or point, or the point that was clicked is on the other one's control.
    fn is(&self, other: &Place) -> bool {
        let on = |a: &Place, b: &Place| a.by_point && b.frame.is_some_and(|f| holds(&f, a.at));
        near(self.at, other.at) || on(self, other) || on(other, self)
    }
}

fn near(a: (f64, f64), b: (f64, f64)) -> bool {
    let near = |a: f64, b: f64| (a - b).abs() <= ANCHOR_FRAME_TOLERANCE_PX;
    near(a.0, b.0) && near(a.1, b.1)
}

fn holds(f: &Rect, (x, y): (f64, f64)) -> bool {
    x >= f.x && x <= f.x + f.w && y >= f.y && y <= f.y + f.h
}

/// The control without any name at a point: the innermost element there, unless it is so large that two places in it are
/// two things.
fn nameless_at(s: &Snapshot, (x, y): (f64, f64)) -> Option<Rect> {
    let n = s.nodes.get(node_at(s, x, y)?.0 as usize)?;
    n.frame.filter(|f| {
        !CONTAINER_ROLES.contains(&n.role.as_str()) && (f.w <= MAX_ICON || f.h <= MAX_ICON)
    })
}

/// One key has two names.
fn key(k: &KeyCombo) -> KeyCombo {
    let name = k.key.to_lowercase();
    let key = match name.as_str() {
        "enter" => "return".to_string(),
        "esc" => "escape".to_string(),
        _ => name,
    };
    KeyCombo { key, ..k.clone() }
}

impl Deed {
    /// `point`: what a click hits that names only a place. `None`: `a` does no more when it is done again (a click that
    /// puts the cursor into a field, cmd+a), or is no press.
    pub(super) fn of(a: &ResolvedAction, s: &Snapshot, point: Option<&AtPoint>) -> Option<Deed> {
        let spot = match &a.action {
            Action::Key(k) => {
                return (combo("cmd+a").as_ref() != Some(k)).then(|| Deed::Key(key(k)))
            }
            Action::DragAt { from, to } => return Some(Deed::Drag(*from, *to)),
            Action::OpenUrl(url) => {
                return Some(Deed::Address(url.trim_end_matches('/').to_string()))
            }
            Action::MenuPath(path) => return Some(Deed::Press(path.last()?.clone(), None)),
            Action::Press | Action::ShowMenu => None,
            Action::ClickAt { x, y, .. } => Some((*x, *y)),
            _ => return None,
        };
        let node = a.target.and_then(|id| s.nodes.get(id.0 as usize));
        if node.is_some_and(|n| FIELDS.contains(&n.role.as_str()))
            || point.is_some_and(AtPoint::is_box)
        {
            return None;
        }
        let name = match (node, point) {
            (Some(n), _) => names_of(n, s.secure_focus).next().unwrap_or_default(),
            (None, Some(p)) => &p.name,
            (None, None) => "",
        };
        let place = match (node, spot) {
            (Some(n), _) => n.frame.map(|f| Place {
                at: (f.x + f.w / 2.0, f.y + f.h / 2.0),
                by_point: false,
                frame: Some(f),
            }),
            (None, spot) => spot.map(|at| Place {
                at,
                by_point: true,
                frame: point.map_or_else(|| nameless_at(s, at), |p| p.frame),
            }),
        };
        Some(Deed::Press(name.to_string(), place))
    }

    /// Whether it is the same again. Where one of them has no name, the place says so.
    pub(super) fn is(&self, other: &Deed) -> bool {
        match (self, other) {
            (Deed::Key(a), Deed::Key(b)) => a == b,
            (Deed::Press(a, _), Deed::Press(b, _)) if !a.is_empty() && !b.is_empty() => {
                title_matches(a, b)
            }
            (Deed::Press(_, Some(a)), Deed::Press(_, Some(b))) => a.is(b),
            (Deed::Drag(from, to), Deed::Drag(from2, to2)) => {
                near(*from, *from2) && near(*to, *to2)
            }
            (Deed::Address(a), Deed::Address(b)) => a.eq_ignore_ascii_case(b),
            _ => false,
        }
    }
}

/// `deeds`, and the other way to do each that is a command of `menu`: its item and its keys do the same.
pub(super) fn both_ways(mut deeds: Vec<Deed>, menu: &[Command]) -> Vec<Deed> {
    let mut others = Vec::new();
    for c in menu {
        let item = Deed::Press(c.name.clone(), None);
        let Some(keys) = combo(&c.shortcut).map(|k| Deed::Key(key(&k))) else {
            continue;
        };
        if deeds.iter().any(|d| d.is(&item) || d.is(&keys)) {
            others.extend([item, keys]);
        }
    }
    deeds.extend(others);
    deeds
}
