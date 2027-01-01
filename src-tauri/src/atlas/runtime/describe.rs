//! How an action reads to a person (the confirm sheet, receipts, history): one clipped line per action,
//! naming its target by title, description or role. UI text is untrusted and made safe here.

use super::*;
use crate::atlas::hidden::{is_hidden, write_code};

/// One line for a person; UI text is untrusted: control characters become spaces, characters that nobody sees are
/// written as their code.
pub(super) fn visible(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_control() {
            out.push(' ');
        } else if is_hidden(c) {
            write_code(&mut out, c);
        } else {
            out.push(c);
        }
    }
    out
}

/// `visible`, cut when it is long (at `SUMMARY_CLIP` source characters).
pub(super) fn clip(s: &str) -> String {
    match s.char_indices().nth(SUMMARY_CLIP) {
        Some((end, _)) => visible(&s[..end]) + "…",
        None => visible(s),
    }
}

fn key_name(k: &KeyCombo) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for (on, name) in [
        (k.ctrl, "ctrl"),
        (k.opt, "opt"),
        (k.shift, "shift"),
        (k.cmd, "cmd"),
    ] {
        if on {
            parts.push(name);
        }
    }
    let key = clip(&k.key);
    parts.push(&key);
    parts.join("+")
}

/// What a person would call the element: its label, else the first text in it, else its role.
pub(super) fn name_or_role(snap: &Snapshot, id: NodeId) -> String {
    let role = snap.nodes.get(id.0 as usize).map(|n| n.role.clone());
    clip(
        &names_in(snap, id)
            .into_iter()
            .next()
            .or(role)
            .unwrap_or_default(),
    )
}

/// The name of the element at a point when it is a risky one ("Delete").
fn risky_at(snap: &Snapshot, (x, y): (f64, f64)) -> Option<String> {
    let id = node_at(snap, x, y)?;
    let n = snap.nodes.get(id.0 as usize)?;
    // Judged as they are, and only then made fit to be shown.
    let own = [&n.title, &n.desc].into_iter();
    own.filter(|name| is_risky_label(name))
        .map(|name| clip(name))
        .chain(Some(name_or_role(snap, id)).filter(|name| is_risky_label(name)))
        .next()
}

/// What the confirm sheet says will happen.
pub(super) fn describe(a: &ResolvedAction, snap: &Snapshot) -> String {
    describe_as_seen(a, snap, None)
}

/// `describe`, naming the target as the plan saw it (`anchor`, recorded on an older view of the
/// screen) when there is one: the node ids of `snap` need not mean the same elements, and a line
/// refused as `stale_target` before it could be relocated must still name the command it was.
pub(super) fn describe_as_seen(
    a: &ResolvedAction,
    snap: &Snapshot,
    anchor: Option<&Anchor>,
) -> String {
    let label = a.target.map(|t| match anchor {
        Some(an) => {
            let id = &an.identity;
            clip(if !id.title.is_empty() {
                &id.title
            } else if !id.desc.is_empty() {
                &id.desc
            } else {
                &id.role
            })
        }
        None => name_or_role(snap, t),
    });
    let quoted = || {
        label
            .as_ref()
            .map_or("the selected element".to_string(), |l| format!("\"{l}\""))
    };
    match &a.action {
        // Asked because of what lies at its middle: the question says so.
        Action::Press | Action::ShowMenu => {
            let on = press_click_point(snap, a)
                .and_then(|p| risky_at(snap, p))
                .filter(|on| label.as_ref() != Some(on))
                .map_or(String::new(), |on| format!(" (on \"{on}\")"));
            match a.action {
                Action::Press => format!("Press {}{on}", quoted()),
                _ => format!("Open the menu of {}{on}", quoted()),
            }
        }
        Action::Raise => format!("Raise {}", quoted()),
        Action::SetValue(v) => format!("Set {} to \"{}\"", quoted(), clip(v)),
        Action::TypeText(t) => format!("Type \"{}\" into {}", clip(t), quoted()),
        Action::ReplaceText(t) => format!("Replace {} with \"{}\"", quoted(), clip(t)),
        Action::TypeOver {
            text: t,
            must: false,
        } => format!("Type \"{}\" into {}", clip(t), quoted()),
        Action::TypeOver { text: t, .. } => {
            format!("Type \"{}\" over the selection in {}", clip(t), quoted())
        }
        Action::SelectText(t) => format!("Select \"{}\" in {}", clip(t), quoted()),
        Action::Key(k) => match k.hold {
            Hold::Tap => format!("Press the key {}", key_name(k)),
            _ => format!("Hold down the key {}", key_name(k)),
        },
        Action::Release(Release::All) => "Let go of everything held".to_string(),
        Action::Release(Release::Mouse) => "Let go of the mouse button".to_string(),
        Action::Release(Release::Key(k)) => format!("Let go of the key {k}"),
        Action::Scroll { dy } => format!("Scroll {}", if *dy < 0 { "up" } else { "down" }),
        Action::ScrollBy { dx, dy, .. } => format!(
            "Scroll {}",
            match (dx, dy) {
                (x, _) if *x < 0 => "left",
                (x, _) if *x > 0 => "right",
                (_, y) if *y < 0 => "up",
                _ => "down",
            }
        ),
        Action::MenuPath(p) => format!("Choose menu item {}", clip(&p.join(" > "))),
        Action::OpenApp(n) => format!("Open {}", clip(n)),
        Action::Spotlight(q) => format!("Open {}", clip(q)),
        Action::ClickAt {
            x,
            y,
            button,
            count,
            mods,
        } => {
            let verb = match (button, count) {
                _ if mods.hold != Hold::Tap => "Hold the mouse on",
                (MouseButton::Right, _) => "Right-click",
                (_, 2) => "Double-click",
                (_, 3) => "Triple-click",
                _ => "Click",
            };
            let held: String = [
                (mods.cmd, "Cmd+"),
                (mods.ctrl, "Ctrl+"),
                (mods.opt, "Alt+"),
                (mods.shift, "Shift+"),
            ]
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, name)| *name)
            .collect();
            let verb = format!("{held}{verb}");
            // The element it names (`click @3 cmd`), else the one the point lies in.
            if let (Some(l), Some(on)) = (&label, risky_at(snap, (*x, *y))) {
                if *l != on {
                    return format!("{verb} \"{l}\" (on \"{on}\")");
                }
            }
            let under = label.or_else(|| node_at(snap, *x, *y).map(|n| name_or_role(snap, n)));
            match under {
                Some(l) => format!("{verb} \"{l}\""),
                None => format!("{verb} at ({:.0}, {:.0})", x, y),
            }
        }
        Action::DragAt { from, to } => {
            let point = |p: &(f64, f64)| format!("({:.0}, {:.0})", p.0, p.1);
            let first = |p: &(f64, f64)| names_at(snap, *p).into_iter().next();
            let named = |n: String| format!("\"{}\"", clip(&n));
            let what = label
                .or_else(|| first(from))
                .map_or_else(|| format!("from {}", point(from)), named);
            // A drop that asks because of a trash says so, whatever lies nearest.
            let end = trash_at(snap, *to)
                .or_else(|| first(to))
                .map_or_else(|| point(to), named);
            format!("Drag {what} to {end}")
        }
        Action::Hover { x, y } => format!("Hover at ({:.0}, {:.0})", x, y),
        Action::OpenUrl(u) => format!("Open the link {}", clip(u)),
        Action::Screenshot { rect: None } => "Take a screenshot of the screen".to_string(),
        Action::Screenshot { rect: Some(_) } => "Take a screenshot of an area".to_string(),
    }
}
