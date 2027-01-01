//! Whether a `done` behind commands can be taken: a fact on the screen that speaks against it sends the planner
//! back for one more look. When there is none, the task is over: at once where all commands proved themselves
//! (`vet::proves_itself`; after a press or the like at the second reading), else when the screen is at rest.
//! In doubt it is asked: a second lost is better than a wrong "Done".

use super::*;
use crate::atlas::actuate::{echo_matches, frame_center, tree_digest, tree_look, TreeLook};
use crate::atlas::plan::steps::return_sends;
use crate::atlas::resolver::normalize;
use crate::atlas::walk::inside_web_area;

/// Two equal readings this far apart are a screen at rest.
pub(super) const REST_MS: u64 = 100;
/// No reading is begun later than this after the first one, but the one after a failed one, this much later.
const LIMIT_MS: u64 = 500;
/// A field of several lines that is no higher (points) is a box for a message or a comment, no document.
pub(crate) const MAX_MESSAGE_BOX_H: f64 = 80.0;
/// There a line waits for return, in a text of many lines.
pub(crate) const TERMINALS: [&str; 12] = [
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "com.github.wez.wezterm",
    "net.kovidgoyal.kitty",
    "org.alacritty",
    "dev.warp.Warp",
    "co.zeit.hyper",
    "org.tabby",
    "com.raphaelamorim.rio",
    "dev.commandline.waveterm",
    "com.termius",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    Take,
    /// Read the screen again, `REST_MS` later.
    Wait,
    /// The planner has to look; why, for the log.
    Ask(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Showed {
    /// What it was meant to do can be seen.
    Effect,
    /// It only put the cursor or a selection somewhere, for text that comes next.
    Cursor,
    Nothing,
}

/// A command, with the screen it was given on.
#[derive(Debug)]
struct Did {
    action: Action,
    proven: bool,
    /// The element it was aimed at: its target, for a key and a menu item the one with the focus, for a point with a
    /// name the one there.
    aim: Option<NodeId>,
    /// What the field it typed into held.
    field: Option<String>,
    before: Snapshot,
}

/// What the commands of one planner turn have shown so far.
#[derive(Debug, Default)]
pub(super) struct Ending {
    /// The dialogs the planner saw when it wrote its commands.
    dialogs: Vec<Dialog>,
    /// Those open just before the newest command, and the one it was aimed into.
    was_open: Vec<Dialog>,
    inside: Option<Dialog>,
    /// The newest command is a press, a click, a menu item or return: its receipt may come before its sheet is in
    /// the tree.
    late: bool,
    /// The screen the planner saw had a part in view that the walk's limits left out.
    holed: bool,
    /// The newest command, until the screen after it was read: one that does not prove itself, text, or a menu item
    /// or control, which may have done nothing (a document that was not saved).
    last: Option<Did>,
    /// An earlier one put the cursor somewhere and no text has followed.
    cursor: bool,
    /// An earlier one showed nothing.
    unseen: bool,
    /// The newest text and its field.
    typed: Option<(String, Option<Anchor>)>,
    /// When the first reading for the end began.
    began: Option<u64>,
    /// When a reading for the end failed.
    failed: Option<u64>,
    /// The screen that has not changed since, and since when.
    rest: Option<(u64, u64)>,
}

impl Ending {
    /// A turn begins on this screen.
    pub(super) fn of(snap: &Snapshot) -> Ending {
        Ending {
            dialogs: dialogs(snap),
            was_open: dialogs(snap),
            holed: snap.cut && snap.view_cut && limited(snap),
            ..Ending::default()
        }
    }

    /// A reading for the end failed: whether another one is due, `LIMIT_MS` later. Only once.
    pub(super) fn read_failed(&mut self, now: u64) -> bool {
        self.failed.replace(now).is_none()
    }

    pub(super) fn may_read(&self, now: u64) -> bool {
        self.failed
            .is_none_or(|t| now.saturating_sub(t) >= LIMIT_MS)
    }

    /// The planner's next command is about to be done on `snap`, which also shows what the one before it did.
    pub(super) fn does(&mut self, a: &ResolvedAction, snap: &Snapshot, proven: bool) {
        if let Some(did) = self.last.take() {
            match did.showed(snap) {
                Showed::Effect if did.text().is_some() => self.cursor = false,
                Showed::Cursor => self.cursor = true,
                Showed::Nothing if !did.proven => self.unseen = true,
                Showed::Effect | Showed::Nothing => {}
            }
        }
        self.was_open = dialogs(snap);
        let at = a.target.or_else(|| match a.action {
            Action::ClickAt { x, y, .. } => node_at(snap, x, y),
            Action::MenuPath(_) | Action::OpenApp(_) => None,
            _ => snap.focus,
        });
        let up = |n: &&Node| n.parent.and_then(|p| snap.nodes.get(p.0 as usize));
        let chain = std::iter::successors(at.and_then(|id| snap.nodes.get(id.0 as usize)), up);
        let around = chain.take(snap.nodes.len()).find(|n| is_dialog(n));
        self.inside = around.map(|n| dialog(snap, n));
        self.late = match &a.action {
            Action::Press | Action::ShowMenu | Action::MenuPath(_) | Action::ClickAt { .. } => true,
            Action::Key(k) => matches!(k.key.to_ascii_lowercase().as_str(), "return" | "enter"),
            _ => false,
        };
        let text = text_of(&a.action);
        if let Some(t) = text {
            self.typed = Some((t.to_string(), a.target.map(|id| anchor_of(snap, id))));
        }
        let looks_done = matches!(
            a.action,
            Action::Press | Action::MenuPath(_) | Action::ClickAt { .. }
        );
        if !proven || text.is_some() || looks_done {
            let node = a.target.and_then(|t| snap.nodes.get(t.0 as usize));
            self.last = Some(Did {
                action: a.action.clone(),
                proven,
                aim: match a.action {
                    Action::Key(_) | Action::MenuPath(_) => snap.focus,
                    Action::DragAt { from: (x, y), .. } => node_at(snap, x, y),
                    Action::ClickAt { x, y, .. } if proven && a.target.is_none() => {
                        in_tree_at(snap, x, y)
                    }
                    _ => a.target,
                },
                field: node.and_then(|n| n.value.clone()),
                before: snap.clone(),
            });
        }
    }

    /// Whether the task ends on the screen `now`, read after the last command. After commands that all prove what they
    /// did (`proven`) only a new dialog, the dialog of the last command, an open menu, text that waits and a reading
    /// cut short speak against it. After a `late` command no first reading is enough.
    pub(super) fn judge(&mut self, now: &Snapshot, proven: bool) -> End {
        let end = self.on_screen(now, proven);
        let began = self.began.unwrap_or(now.taken_ms);
        if end == End::Take && self.late && now.taken_ms.saturating_sub(began) < REST_MS {
            End::Wait
        } else {
            end
        }
    }

    /// What `now` alone says.
    fn on_screen(&mut self, now: &Snapshot, proven: bool) -> End {
        let began = *self.began.get_or_insert(now.taken_ms);
        if self.unseen {
            return End::Ask("no_change");
        }
        let last = self.last.as_ref();
        let is_text = last.is_some_and(|d| d.text().is_some());
        let limited = limited(now);
        if !proven && (limited || last.is_some_and(|d| !is_text && d.before.cut)) {
            return End::Ask("cut");
        }
        let open = dialogs(now);
        // One that stays or comes back, such as an alert after Retry, is not new to the turn.
        let stays = self.inside.as_ref().is_some_and(|d| open.contains(d));
        if opened(&self.dialogs, &open) || opened(&self.was_open, &open) || stays {
            return End::Ask("dialog");
        }
        if open.iter().any(|d| d.role == "AXMenu") {
            return End::Ask("menu");
        }
        if self.text_waits(now) {
            return End::Ask("unsent");
        }
        let in_time = now.taken_ms.saturating_sub(began) + REST_MS <= LIMIT_MS;
        // What comes of a dialog that has closed, such as an error, may take a moment.
        let was_open = last.map(|d| dialogs(&d.before)).unwrap_or_default();
        let closed = closed(&self.dialogs, &open) || closed(&was_open, &open);
        if proven {
            // What the limits left out of view when the planner wrote its commands, they leave out again. Else a part
            // in view was not read, or the time left out the field of the text.
            let lost = self.typed.is_some() && !self.has_field(now);
            let unseen = now.view_cut && !(limited && self.holed);
            let half = now.cut && (unseen || (lost && !limited));
            return match (half || closed, in_time) {
                (true, true) => End::Wait,
                (true, false) if half => End::Ask("cut"),
                _ => End::Take,
            };
        }
        if last.is_some_and(Did::is_bare) {
            return End::Ask("bare_point");
        }
        let showed = last.map_or(Showed::Effect, |d| d.showed(now));
        if showed == Showed::Cursor || (self.cursor && !(is_text && showed == Showed::Effect)) {
            return End::Ask("cursor_only");
        }
        // Text was read back when it was typed.
        let seen = showed == Showed::Effect || (is_text && last.is_some_and(|d| d.proven));
        let comes_late = !seen && last.is_some_and(|d| d.may_load(now));
        if !seen && !comes_late && last.is_some_and(|d| same(&d.before, now)) {
            return End::Ask("no_change");
        }
        let digest = tree_digest(now);
        let since = match self.rest {
            Some((d, since)) if d == digest => since,
            _ => now.taken_ms,
        };
        self.rest = (!now.cut).then_some((digest, since));
        let loads = loading(last.map(|d| &d.before), now);
        let at_rest = !now.cut && !loads && now.taken_ms.saturating_sub(since) >= REST_MS;
        match (at_rest, seen) {
            (true, true) if closed && in_time => End::Wait,
            (true, true) => End::Take,
            (true, false) if !comes_late => End::Ask("no_change"),
            _ if in_time => End::Wait,
            (true, false) => End::Ask("no_change"),
            (false, _) if loads => End::Ask("loading"),
            (false, _) => End::Ask("restless"),
        }
    }

    /// The field of the text typed last was read.
    fn has_field(&self, now: &Snapshot) -> bool {
        let field = self.typed.as_ref().and_then(|(_, field)| field.as_ref());
        field.is_some_and(|f| locate(now, f).is_some())
    }

    /// The text typed last still stands in a field or a message box. It may not be sent, and after a return nobody
    /// can tell from the tree whether it was applied. A document keeps its text: a high field of several lines where
    /// return sends nothing.
    fn text_waits(&self, now: &Snapshot) -> bool {
        let Some((text, field)) = &self.typed else {
            return false;
        };
        // An editor writes other quotes, spaces and dashes than were typed.
        let plain = |s: &str| normalize(s).replace(' ', "");
        let waits = |id: NodeId| {
            now.nodes.get(id.0 as usize).is_some_and(|n| {
                let value = n.value.as_deref().unwrap_or_default();
                is_text_role(&n.role)
                    && (n.role != "AXTextArea"
                        || n.frame.is_none_or(|f| f.h <= MAX_MESSAGE_BOX_H)
                        || TERMINALS.iter().any(|t| now.app.bundle_id.starts_with(t))
                        || inside_web_area(now, id)
                        || return_sends(now, Some(id)))
                    && !text.trim().is_empty()
                    && !value.trim().is_empty()
                    && plain(value).contains(&plain(text))
            })
        };
        let field = field.as_ref().and_then(|f| locate(now, f));
        field.into_iter().chain(now.focus).any(waits)
    }
}

impl Did {
    fn text(&self) -> Option<&str> {
        text_of(&self.action)
    }

    fn showed(&self, now: &Snapshot) -> Showed {
        let before = &self.before;
        // What a reading left out would look like a change.
        let comparable = !before.cut && !now.cut && (now.complete || !before.complete);
        if before.app.pid != now.app.pid || !comparable {
            return Showed::Nothing;
        }
        let shown = match &self.action {
            Action::ClickAt { x, y, .. } if in_text_box(now, *x, *y) => return Showed::Cursor,
            Action::ClickAt { .. } if self.is_bare() => false,
            Action::DragAt { .. } => touched(before, now, self.aim, true),
            action => match text_of(action) {
                Some(t) => self.is_there(t, now),
                None if has_page(before) || has_page(now) => page_came(before, now),
                None => touched(before, now, self.aim, false),
            },
        };
        let selects = match &self.action {
            Action::Key(k) => is_caret_move(&k.key) || (k.cmd && k.key.eq_ignore_ascii_case("a")),
            _ => false,
        };
        if shown {
            Showed::Effect
        } else if selects {
            Showed::Cursor
        } else {
            Showed::Nothing
        }
    }

    /// `text` is all that its field holds, or stands behind all that was there: anywhere else it may have landed at
    /// the wrong place.
    fn is_there(&self, text: &str, now: &Snapshot) -> bool {
        let value = now
            .focus
            .and_then(|f| now.nodes.get(f.0 as usize))
            .filter(|n| is_text_role(&n.role))
            .and_then(|n| n.value.as_deref());
        let Some(value) = value else { return false };
        let is_it = |v: &str| echo_matches("", v.trim(), text.trim());
        let old = self.field.as_deref().unwrap_or_default().trim_end();
        match self.action {
            Action::TypeText(_) => value.strip_prefix(old).is_some_and(is_it),
            Action::TypeOver { must: false, .. } => {
                is_it(value) || value.strip_prefix(old).is_some_and(is_it)
            }
            _ => is_it(value),
        }
    }

    /// A click on a point of the picture without a name: nobody knows what it was aimed at.
    fn is_bare(&self) -> bool {
        matches!(self.action, Action::ClickAt { .. }) && self.aim.is_none()
    }

    /// Something a page may take a moment to answer.
    fn may_load(&self, now: &Snapshot) -> bool {
        let sends = match &self.action {
            Action::Press | Action::ClickAt { .. } => true,
            Action::Key(k) => {
                matches!(
                    k.key.to_ascii_lowercase().as_str(),
                    "return" | "enter" | "space"
                )
            }
            _ => false,
        };
        sends && (has_page(&self.before) || has_page(now))
    }
}

/// The walk's limits cut it off, not only its time: it shows no more the next time.
fn limited(s: &Snapshot) -> bool {
    s.cut && !matches!(tree_look(s, || Some(s.clone())), TreeLook::Unknown)
}

/// The element of the tree at a point, below the name that `add_name` may have put there: that is in no later tree.
fn in_tree_at(s: &Snapshot, x: f64, y: f64) -> Option<NodeId> {
    let node = |id: NodeId| s.nodes.get(id.0 as usize);
    let top = node(node_at(s, x, y)?)?;
    let of_tree = top
        .parent
        .and_then(node)
        .map_or(top.id == NodeId(0), |p| p.children.contains(&top.id));
    if of_tree {
        Some(top.id)
    } else {
        top.parent
    }
}

fn text_of(action: &Action) -> Option<&str> {
    match action {
        Action::TypeText(t) | Action::ReplaceText(t) | Action::SetValue(t) => Some(t),
        Action::TypeOver { text, .. } => Some(text),
        _ => None,
    }
}

fn same(a: &Snapshot, b: &Snapshot) -> bool {
    a.app.pid == b.app.pid && !a.cut && !b.cut && tree_digest(a) == tree_digest(b)
}

/// The cursor is in a text box at this point.
fn in_text_box(now: &Snapshot, x: f64, y: f64) -> bool {
    let focus = now.focus.and_then(|f| now.nodes.get(f.0 as usize));
    focus.is_some_and(|n| {
        is_text_role(&n.role)
            && n.frame
                .is_none_or(|f| (f.x..=f.x + f.w).contains(&x) && (f.y..=f.y + f.h).contains(&y))
    })
}

/// `text` without what a clock, a counter or a badge changes by itself.
fn letters(text: &str) -> String {
    let kept = text
        .chars()
        .filter(|c| !c.is_numeric() && !c.is_ascii_punctuation());
    kept.collect::<String>().trim().to_string()
}

/// What an element says. That it is selected is left out: a click or a key that missed selects too.
fn says(n: &Node) -> (&str, Option<&str>, [String; 3]) {
    let value = n.value.as_deref().unwrap_or_default();
    let words = [&n.title, &n.desc, value].map(letters);
    (&n.role, n.subrole.as_deref(), words)
}

/// `id` and all that is in it.
fn within(s: &Snapshot, id: NodeId) -> Vec<&Node> {
    let mut all: Vec<&Node> = s.nodes.get(id.0 as usize).into_iter().collect();
    let mut at = 0;
    while at < all.len() && all.len() <= s.nodes.len() {
        let inside = all[at].children.iter();
        all.extend(inside.filter_map(|c| s.nodes.get(c.0 as usize)));
        at += 1;
    }
    all
}

/// What a command may change around the element it was aimed at. The window and a page are no such thing: too much
/// in them changes by itself.
const AROUND: [&str; 5] = [
    "AXScrollArea",
    "AXList",
    "AXOutline",
    "AXTable",
    "AXBrowser",
];

/// Whether the window itself, or what is around `aim`, says something else than `before`, or with `frames` is
/// somewhere else. Anything else may have changed by itself.
fn touched(before: &Snapshot, now: &Snapshot, aim: Option<NodeId>, frames: bool) -> bool {
    let place = |n: &Node| {
        let f = n.frame.filter(|_| frames);
        f.map(|f| [f.x, f.y, f.w, f.h].map(|v| v.round() as i64))
    };
    let differ = |a: &Node, b: &Node| says(a) != says(b) || place(a) != place(b);
    let windows = before.nodes.first().zip(now.nodes.first());
    if windows.is_some_and(|(a, b)| differ(a, b)) {
        return true;
    }
    let up = |n: &&Node| n.parent.and_then(|p| before.nodes.get(p.0 as usize));
    let Some(aim) = aim.and_then(|a| before.nodes.get(a.0 as usize)) else {
        return false;
    };
    if ["AXWindow", "AXWebArea"].contains(&aim.role.as_str()) {
        return false;
    }
    // A parent chain is never longer than the tree, whatever the snapshot says.
    let around = std::iter::successors(Some(aim), up)
        .take(before.nodes.len())
        .find(|n| AROUND.contains(&n.role.as_str()))
        .unwrap_or(aim);
    match locate(now, &anchor_of(before, around.id)) {
        Some(id) => {
            let (old, new) = (within(before, around.id), within(now, id));
            old.len() != new.len() || old.iter().zip(&new).any(|(a, b)| differ(a, b))
        }
        // Gone, unless it only counts something in its name, or stands among others like it.
        None => !now.nodes.iter().any(|n| says(n) == says(around)),
    }
}

fn page(s: &Snapshot) -> Option<&Node> {
    s.nodes.iter().find(|n| n.role == "AXWebArea")
}

fn has_page(s: &Snapshot) -> bool {
    page(s).is_some()
}

/// Another page is there: its name and what is in it. Either alone changes while it still loads.
fn page_came(before: &Snapshot, now: &Snapshot) -> bool {
    let Some(new) = page(now) else { return false };
    let inside =
        |s, p: &Node| -> Vec<_> { within(s, p.id).into_iter().skip(1).map(says).collect() };
    let differs = page(before)
        .is_none_or(|old| says(old) != says(new) && inside(before, old) != inside(now, new));
    differs && !new.children.is_empty()
}

/// Something says that the app is still at work.
fn loading(before: Option<&Snapshot>, now: &Snapshot) -> bool {
    let was = |says_so: &dyn Fn(&Node) -> bool| before.is_some_and(|b| b.nodes.iter().any(says_so));
    now.nodes.iter().any(|n| {
        let names = [Some(&n.title), Some(&n.desc), n.value.as_ref()];
        let goes_on =
            |t: &&String| t.trim_end().ends_with('\u{2026}') || t.trim_end().ends_with("...");
        let mut goes_on = names.into_iter().flatten().filter(goes_on);
        matches!(n.role.as_str(), "AXProgressIndicator" | "AXBusyIndicator")
            || (!is_text_role(&n.role)
                && goes_on.any(|t| {
                    !was(&|o| o.title == *t || o.desc == *t || o.value.as_ref() == Some(t))
                }))
            // Reload is Stop while a page loads, in the language of the browser.
            || (n.role == "AXButton"
                && has_page(now)
                && !inside_web_area(now, n.id)
                && !was(&|o| o.role == n.role && says(o) == says(n)))
    })
}

/// What is open over the window, and what it says (`says`): two sheets without a title differ in their text.
#[derive(Debug, PartialEq)]
struct Dialog {
    role: String,
    subrole: Option<String>,
    title: String,
    words: Vec<[String; 3]>,
}

pub(crate) fn is_dialog(n: &Node) -> bool {
    matches!(n.role.as_str(), "AXSheet" | "AXPopover")
        || matches!(
            n.subrole.as_deref(),
            Some(
                "AXDialog"
                    | "AXSystemDialog"
                    | "AXApplicationDialog"
                    | "AXApplicationAlert"
                    | "AXApplicationAlertDialog"
            )
        )
}

/// The dialogs, and the menus and lists that lie over the window.
fn dialogs(s: &Snapshot) -> Vec<Dialog> {
    let is_one =
        |n: &&Node| is_dialog(n) || n.role == "AXMenu" || (n.role == "AXList" && floats(s, n));
    s.nodes
        .iter()
        .filter(is_one)
        .map(|n| dialog(s, n))
        .collect()
}

fn dialog(s: &Snapshot, n: &Node) -> Dialog {
    let inside = within(s, n.id).into_iter().skip(1);
    let texts = inside.filter(|t| is_dialog(n) && t.role == "AXStaticText");
    Dialog {
        role: n.role.clone(),
        subrole: n.subrole.clone(),
        title: n.title.clone(),
        words: std::iter::once(n).chain(texts).map(|n| says(n).2).collect(),
    }
}

/// The list lies over something that is neither in it nor around it.
fn floats(s: &Snapshot, list: &Node) -> bool {
    let Some(f) = list.frame else { return true };
    let is_in = |n: &Node, id: NodeId| {
        let up = |n: &&Node| n.parent.and_then(|p| s.nodes.get(p.0 as usize));
        let mut chain = std::iter::successors(Some(n), up).take(s.nodes.len());
        chain.any(|n| n.id == id)
    };
    s.nodes.iter().any(|n| {
        let at = n.frame.as_ref().and_then(frame_center);
        at.is_some_and(|(x, y)| (f.x..=f.x + f.w).contains(&x) && (f.y..=f.y + f.h).contains(&y))
            && !is_in(n, list.id)
            && !is_in(list, n.id)
    })
}

/// A dialog that was open is not any more. A menu closes with the choice in it.
fn closed(before: &[Dialog], now: &[Dialog]) -> bool {
    let is_menu = |d: &Dialog| ["AXMenu", "AXList"].contains(&d.role.as_str());
    before.iter().any(|d| !is_menu(d) && !now.contains(d))
}

/// A dialog is open that was not.
fn opened(before: &[Dialog], now: &[Dialog]) -> bool {
    let count = |all: &[Dialog], d: &Dialog| all.iter().filter(|x| *x == d).count();
    now.iter().any(|d| count(now, d) > count(before, d))
}
