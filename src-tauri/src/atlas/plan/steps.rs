//! Easy tasks done step by step by Atlas' own model, without the planner. The question must match its training
//! byte for byte; whatever is uncertain is the planner's.

use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::{Captures, Match, Regex};

use super::commands::{
    app_name, by_path, choices, fill, named, never_filled, plain, with_values_on_one_line, CELL,
};
use super::forms;
use super::hand::{
    candidates, does_a_deed, has_deed, in_view, names_less, of_a_deed, one_click, superlatives,
    words, words_and_names, Answer, Ask, Control, FastHand, Pick, CLICK_VERBS, DEEDS, FILLER,
    FLIPS, NEEDS_EYES, NOT_ONE_CLICK, ONLY_DEEDS, PLACES, POLITE, PRESS_VERBS, ROW_VERBS,
};
use super::line::{Cmd, Ref, Target};
use super::menu::{combo, Command, MenuReader};
use super::port::{pause, THEN_PAUSE};
use super::selection::{may_be_told, Selection, Spot};
use super::traced::Offered;
use crate::atlas::action::{KeyCombo, MouseButton};
use crate::atlas::actuate::echo_folded;
use crate::atlas::clause::is_a_deed;
use crate::atlas::condition::at_once;
use crate::atlas::logfile;
use crate::atlas::model::{AppRef, Node, NodeId, PageState, Rect, Snapshot};
use crate::atlas::resolver::{normalize, strip_address, AtPoint, By};
use crate::atlas::runtime::{
    is_dialog, node_at, PlannerRequest, TurnInfo, MAX_MESSAGE_BOX_H, MAX_PLANNER_TURNS, TERMINALS,
};
use crate::atlas::safety::{is_risky_key, is_risky_label};
use crate::atlas::walk::is_browser;

/// As in hand.py.
pub(super) const IDS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmopqrstuvwxyz";
pub(super) const FIELDS: [&str; 4] = ["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"];
/// Besides `FIELDS`, their value is shown.
const STATE: [&str; 3] = ["AXCheckBox", "AXRadioButton", "AXPopUpButton"];
const MAX_IN_ROW: usize = 6;
/// More is no easy task.
const MAX_STEPS: usize = 5;
/// For a model that knows the keyboard.
const MAX_KEYBOARD_STEPS: usize = 30;
/// Same step in a row without change; in 830 recorded runs that never happens twice.
const MAX_STILL: usize = 3;
/// The model was trained on these words.
const NO_EFFECT: &str = " - nothing changed";
/// Buttons whose work does not show.
const SILENT: [&str; 13] = [
    "copy", "save", "print", "export", "share", "refresh", "sync", "connect", "load", "add",
    "back", "reload", "update",
];
/// Their work is never on screen, so the model is believed.
const UNSEEN: [&str; 2] = ["copy", "save"];
/// Presses of one button in a task.
const MAX_SAME: usize = 10;
/// Certainty needed for "done" after a planner step or on a cut-off screen. On recorded screens 229 of 233 were
/// this certain, all right.
const CERTAIN: f64 = 0.995;
/// A pick the request does not name must survive a second question in another order: a guess goes by the
/// place in the list.
const ASK_TWICE: bool = true;
/// Of 414 picks, .5 stops 7 of 32 wrong and 5 of 382 right ones; .95 stops 13 and 28.
const SURE_AGAIN: f64 = 0.5;
/// A planner step without words. The model was trained on this exact line.
pub(super) const GAP: &str = "did something else here";
/// Cursor keys; with modifiers other than shift they may go to another tab or desktop.
const MOVES: [&str; 8] = [
    "up", "down", "left", "right", "home", "end", "pageup", "pagedown",
];

static UNPRINTABLE: LazyLock<Regex> = LazyLock::new(|| re(r"[\p{C}\p{Z}--[ ]]"));
static WORD: LazyLock<Regex> = LazyLock::new(|| re(r"[\p{L}\p{N}]+"));
static PARTS: LazyLock<Regex> = LazyLock::new(|| re(r"[,;.]|\b(?:and|then|but|with|while)\b"));
static NOT_A_NAME: LazyLock<Regex> = LazyLock::new(|| re(r"\bAX\w+|clicked|typed|into"));
/// The key's name is in the first group.
static KEY: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"\b(?:press|hit|push)\s+(?:the\s+)?["'\u{201c}\u{2018}]?(enter|return|esc|escape|tab|space|spacebar|delete|backspace|up|down|left|right|arrow|command|cmd|control|ctrl|option|opt|alt|shift)\b"#,
    )
});
/// Also without a verb.
static CHORD: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(?:command|cmd|ctrl|control)[\s+-]+(?:\w|enter|return|escape|tab|space|delete|shift|option|alt)\b|\b(?:option|opt|alt|shift)\s*\+|[⌘⌥⌃⇧]",
    )
});
/// As trained: in a search, Return after the text is no step of the model's.
static SEARCH: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(?:search|find|look\b.*\bup)\b"));

pub(super) fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern")
}

fn in_page(s: &Snapshot, n: &Node) -> bool {
    and_above(s, n).any(|a| a.role == "AXWebArea")
}

/// Made to be pressed again and again. On a web page a press may buy or send under any name, so there only
/// "Next" and "Previous" count.
fn made_to_repeat(s: &Snapshot, offer: &[Shown], c: &Shown) -> bool {
    const BY: [&str; 8] = ["page", "month", "week", "day", "year", "track", "in", "out"];
    let name = words(&c.name());
    let goes = |all: &[&str]| {
        let first = name.first().is_some_and(|w| all.contains(&w.as_str()));
        first && name.iter().skip(1).all(|w| BY.contains(&w.as_str()))
    };
    if in_page(s, c.control.node) {
        return goes(&["next", "previous"]);
    }
    c.control.role == "AXIncrementor"
        || goes(&["next", "previous", "back", "forward", "zoom"])
        || (is_calculator(offer) && is_key(&c.name()))
}

/// Whether the request asks for more than one press of `name`.
fn asks_again(ask: &str, name: &str) -> bool {
    const AGAIN: [&str; 7] = ["twice", "thrice", "times", "both", "each", "every", "all"];
    let asked = words(ask);
    // The first 30 are counts, the rest ordinals.
    let many = |w: &str| NUMBERS[..30].contains(&w) || AGAIN.contains(&w);
    let count = |w: &str| w.parse::<u32>().is_ok_and(|n| (2..=30).contains(&n));
    let named = words(name);
    let twice = |w: &String| asked.iter().filter(|a| *a == w).count() > 1;
    asked.iter().any(|w| many(w) || count(w)) || (!named.is_empty() && named.iter().all(twice))
}

/// Did something and has words.
fn took(step: &str) -> bool {
    step != GAP && !step.ends_with(NO_EFFECT)
}

/// A press sends, buys and loses nothing.
fn harmless(name: &str) -> bool {
    let all = words(name);
    !(has_deed(&all, &DEEDS) || has_deed(&all, &ONLY_DEEDS) || is_risky_label(name))
}

/// Python's `isprintable`, and no blanks at the ends.
pub(super) fn clean(s: &str) -> String {
    UNPRINTABLE.replace_all(s, "").trim_matches(' ').to_string()
}

pub(super) fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Characters of a name the model sees.
const SEEN: usize = 80;

#[derive(Clone, Debug, PartialEq)]
pub struct Shown<'a> {
    pub control: Control<'a>,
    pub focused: bool,
    /// Also when its row or cell is. Only form 2 says so.
    pub selected: bool,
}

impl Shown<'_> {
    pub(super) fn is_field(&self) -> bool {
        FIELDS.contains(&self.control.role)
    }

    /// A click would tick or choose it.
    fn may_be_set(&self) -> bool {
        let role = self.control.role;
        (FLIPS.contains(&role) || role == "AXRadioButton")
            && self.control.node.value.as_deref().map(str::trim) != Some("1")
    }

    fn is_search(&self) -> bool {
        let (role, name) = (self.control.role, self.name());
        let named = WORD
            .find(&name)
            .is_some_and(|w| w.start() == 0 && w.as_str() == "Search");
        role == "AXSearchField"
            || self.control.node.subrole.as_deref() == Some("AXSearchField")
            || (["AXTextField", "AXComboBox"].contains(&role) && named)
    }

    pub(super) fn name(&self) -> String {
        clean(&self.control.name)
    }

    pub(super) fn value(&self) -> String {
        clean(self.control.node.value.as_deref().unwrap_or_default())
    }

    /// Not where a value already says it; a menu entry is only highlighted.
    pub(super) fn says_selected(&self) -> bool {
        let tells = match self.control.role {
            "AXRadioButton" | "AXCheckBox" | "AXMenuItem" => false,
            "AXTab" => self.value().is_empty(),
            _ => true,
        };
        self.selected && tells
    }

    fn line(&self, form2: bool) -> String {
        let role = self.control.role;
        let mut v = cut(&self.value(), 40);
        if ["AXCheckBox", "AXRadioButton"].contains(&role) {
            v = match v.as_str() {
                "1" => "on".to_string(),
                "0" => "off".to_string(),
                "true" if form2 => "on".to_string(),
                "false" if form2 => "off".to_string(),
                _ => v,
            };
        }
        let mut line = format!("{role} \"{}\"", cut(&self.name(), SEEN));
        if !v.is_empty() && (self.is_field() || STATE.contains(&role)) {
            line += &format!(" = {v}");
        }
        if form2 && self.says_selected() {
            line += " (selected)";
        }
        if self.focused {
            line += " (cursor)";
        }
        line
    }
}

/// A picture inside one of these is decoration, or a link or press of its own.
const HOLDS_A_PICTURE: [&str; 10] = [
    "AXButton",
    "AXMenuButton",
    "AXPopUpButton",
    "AXCheckBox",
    "AXRadioButton",
    "AXMenuItem",
    "AXLink",
    "AXRow",
    "AXCell",
    "AXWebArea",
];

/// `n` and its ancestors.
fn and_above<'a>(s: &'a Snapshot, n: &'a Node) -> impl Iterator<Item = &'a Node> {
    let up = std::iter::successors(Some(n), |n| s.nodes.get(n.parent?.0 as usize));
    up.take(s.nodes.len())
}

/// Like a file in an icon view: no press, a click only selects it.
fn is_icon(s: &Snapshot, n: &Node) -> bool {
    let named = [&n.title, &n.desc]
        .into_iter()
        .any(|t| !clean(t).is_empty());
    n.role == "AXImage"
        && named
        && !n.actions.is_empty()
        && !n.actions.iter().any(|a| a == "press")
        && !and_above(s, n)
            .skip(1)
            .any(|up| HOLDS_A_PICTURE.contains(&up.role.as_str()))
}

/// Never a password field.
pub fn controls(s: &Snapshot) -> Vec<Shown<'_>> {
    let mut all = candidates(s);
    for n in s.nodes.iter().filter(|n| is_icon(s, n)) {
        // Keeps tree order.
        let at = all.iter().position(|c| c.node.id.0 > n.id.0);
        let name = if clean(&n.title).is_empty() {
            &n.desc
        } else {
            &n.title
        };
        let icon = Control {
            node: n,
            role: &n.role,
            name: name.clone(),
        };
        all.insert(at.unwrap_or(all.len()), icon);
    }
    let have: HashSet<NodeId> = all.iter().map(|c| c.node.id).collect();
    let field = |n: &&Node| FIELDS.contains(&n.role.as_str()) && !have.contains(&n.id);
    all.extend(s.nodes.iter().filter(field).map(|n| {
        let name = if n.title.is_empty() {
            &n.desc
        } else {
            &n.title
        };
        Control {
            node: n,
            role: &n.role,
            name: name.clone(),
        }
    }));
    let focused = |n: &Node| s.focus == Some(n.id);
    all.into_iter()
        .filter(|c| {
            let secure = |r: &str| r == "AXSecureTextField";
            !(secure(&c.node.role)
                || c.node.subrole.as_deref().is_some_and(secure)
                || (s.secure_focus && focused(c.node)))
        })
        .map(|c| Shown {
            focused: focused(c.node),
            selected: c.node.selected || in_selected_row(s, c.node),
            control: c,
        })
        .collect()
}

/// Some lists select the row and not its cells.
pub(super) fn in_selected_row(s: &Snapshot, n: &Node) -> bool {
    let nearest = |role| and_above(s, n).skip(1).find(|a| a.role == role);
    ["AXRow", "AXCell"]
        .into_iter()
        .any(|role| nearest(role).is_some_and(|a| a.selected))
}

/// Smallest control containing the point.
pub fn under(s: &Snapshot, x: f64, y: f64) -> Option<NodeId> {
    Some(smallest_at(&controls(s), x, y)?.control.node.id)
}

pub(super) fn smallest_at<'b, 'a>(all: &'b [Shown<'a>], x: f64, y: f64) -> Option<&'b Shown<'a>> {
    let size = |c: &'b Shown<'a>| {
        let f = c.control.node.frame?;
        let inside = f.x <= x && x <= f.x + f.w && f.y <= y && y <= f.y + f.h;
        inside.then_some((f.w * f.h, c))
    };
    let found = all.iter().filter_map(size);
    Some(found.min_by(|a, b| a.0.total_cmp(&b.0))?.1)
}

/// Names an element that is none of the controls.
fn beside<'a>(id: NodeId, shown: &[Shown<'a>], s: &'a Snapshot) -> Option<Shown<'a>> {
    let node = |id: NodeId| s.nodes.get(id.0 as usize);
    let row = |id: NodeId| {
        let up = std::iter::successors(node(id), |n| node(n.parent?));
        up.take(MAX_IN_ROW).find(|n| n.role == "AXRow")
    };
    let n = node(id)?;
    let of_row = row(id).and_then(|r| {
        let mut rows = shown.iter().filter(|c| c.control.role == "AXRow");
        rows.find(|c| row(c.control.node.id).is_some_and(|x| x.id == r.id))
    });
    if let Some(c) = of_row {
        return Some(c.clone());
    }
    let name = [&n.title, &n.desc].into_iter().find(|t| !t.is_empty())?;
    let field = n.role == "AXSecureTextField" || FIELDS.contains(&n.role.as_str());
    (!field).then(|| Shown {
        control: Control {
            node: n,
            role: &n.role,
            name: name.clone(),
        },
        focused: false,
        selected: false,
    })
}

/// In question order, also those without a letter.
pub fn offered(all: Vec<Shown<'_>>) -> Vec<Shown<'_>> {
    in_order(one_search_field(all))
}

fn lies_in(b: &Rect, f: &Rect) -> bool {
    f.x - 2.0 <= b.x
        && f.y - 2.0 <= b.y
        && b.x + b.w <= f.x + f.w + 2.0
        && b.y + b.h <= f.y + f.h + 2.0
}

/// A nameless field with a "Search" button in it is one control.
pub(super) fn one_search_field(mut all: Vec<Shown<'_>>) -> Vec<Shown<'_>> {
    let (mut gone, mut search) = (HashSet::new(), HashSet::new());
    for b in &all {
        if b.control.role != "AXButton" || b.name() != "Search" {
            continue;
        }
        for f in &all {
            let (bf, ff) = (b.control.node.frame, f.control.node.frame);
            if f.control.role == "AXTextField"
                && f.name().is_empty()
                && bf.zip(ff).is_some_and(|(b, f)| lies_in(&b, &f))
            {
                gone.insert(b.control.node.id);
                search.insert(f.control.node.id);
            }
        }
    }
    all.retain(|c| !gone.contains(&c.control.node.id));
    for c in &mut all {
        if search.contains(&c.control.node.id) {
            c.control.name = "Search".to_string();
        }
    }
    all
}

pub(super) fn in_order(mut all: Vec<Shown<'_>>) -> Vec<Shown<'_>> {
    // An open menu is all there is to choose from.
    if all.iter().any(|c| c.control.role == "AXMenuItem") {
        all.retain(|c| c.control.role == "AXMenuItem");
        return all;
    }
    // Nameless fields cannot be told apart.
    let bare = |c: &Shown| c.is_field() && c.name().is_empty();
    if all.iter().filter(|c| bare(c)).count() > 1 {
        all.retain(|c| !bare(c) || c.focused);
    }
    all.sort_by_key(|c| !c.is_field());
    all
}

fn so_far(did: &[String]) -> String {
    if did.is_empty() {
        "nothing".to_string()
    } else {
        did.join("; ")
    }
}

pub fn question(app: &str, offer: &[Shown], ask: &str, did: &[String]) -> String {
    question_with(app, offer, &[], ask, did)
}

/// Controls that get a letter; the keyboard's lines are never left out.
pub(super) fn lettered(offer: &[Shown], keyboard: &[Command]) -> usize {
    offer.len().min(IDS.len() - keyboard.len())
}

/// Rows that make a table or outline long.
const LONG: usize = 10;

/// Rank of a control that is there whatever the window shows, 0 first; `None`: part of the content.
fn fixed(c: &Shown, s: &Snapshot) -> Option<u8> {
    let (node, role) = (c.control.node, c.control.role);
    let parent = node.parent.and_then(|p| s.nodes.get(p.0 as usize));
    let group = parent.is_some_and(|p| ["AXRadioGroup", "AXTabGroup"].contains(&p.role.as_str()));
    let tab = role == "AXTab" || (role == "AXRadioButton" && group);
    if tab || c.is_search() || and_above(s, node).any(|n| n.role == "AXToolbar") {
        return Some(0);
    }
    if in_sidebar(node, s) {
        return Some(0);
    }
    let among = [
        "AXTable",
        "AXOutline",
        "AXList",
        "AXRow",
        "AXCell",
        "AXWebArea",
    ];
    let button = ["AXButton", "AXMenuButton", "AXPopUpButton"].contains(&role);
    (button && !and_above(s, node).any(|n| among.contains(&n.role.as_str()))).then_some(1)
}

fn in_sidebar(n: &Node, s: &Snapshot) -> bool {
    let says = |t: &String| t.to_lowercase().contains("sidebar");
    let list = ["AXOutline", "AXList", "AXTable", "AXScrollArea"];
    and_above(s, n).skip(1).any(|n| {
        list.contains(&n.role.as_str()) && [&n.title, &n.desc, &n.identifier].into_iter().any(says)
    })
}

/// A sidebar does not count: its rows are fixed controls.
fn in_long_table(n: &Node, s: &Snapshot) -> bool {
    let rows = |table: &Node| {
        let of = table
            .children
            .iter()
            .filter_map(|c| s.nodes.get(c.0 as usize));
        of.filter(|c| c.role == "AXRow").count()
    };
    let long = |r: &Node| {
        r.role == "AXRow"
            && r.parent
                .and_then(|p| s.nodes.get(p.0 as usize))
                .is_some_and(|t| rows(t) > LONG)
    };
    !in_sidebar(n, s) && and_above(s, n).any(long)
}

/// Indices (rising) of the `rows` (name, value, need) that get the `room` letters. Need 2 is the cursor; the
/// named ones come before need 1, so a date picker's buttons cannot take the field the request names.
pub(super) fn picked(rows: &[(&str, &str, u8)], ask: &str, room: usize) -> Vec<usize> {
    let all = |s: &str| -> Vec<String> {
        let s = s.to_lowercase();
        WORD.find_iter(&s).map(|w| w.as_str().to_string()).collect()
    };
    let (asked, asked_stems, asked_words) = (all(ask), stems(ask), content_words(ask));
    let mut places: Vec<usize> = (0..rows.len()).collect();
    places.sort_by_cached_key(|&i| {
        let (name, value, need) = rows[i];
        let (name_words, text) = (all(name), format!("{name} {value}"));
        let named =
            !name_words.is_empty() && asked.windows(name_words.len()).any(|w| w == name_words);
        let by_stem = stems(&text).intersection(&asked_stems).count();
        let by_word = content_words(&text).intersection(&asked_words).count();
        Reverse((need == 2, named, need, by_stem, by_word))
    });
    places.truncate(room);
    places.sort_unstable();
    places
}

/// Moves those that get a letter to the front, keeping all: a twin or the Return button must still be found.
/// Fixed controls need letters like a default button, up to half of them; long-table rows come last.
pub(super) fn chosen_first<'a>(
    offer: Vec<Shown<'a>>,
    room: usize,
    ask: &str,
    last: Option<&String>,
    s: &Snapshot,
) -> Vec<Shown<'a>> {
    if offer.len() <= room {
        return offer;
    }
    let mut kept: Vec<_> = (offer.iter().enumerate())
        .filter_map(|(i, c)| Some((fixed(c, s)?, i)))
        .collect();
    kept.sort_unstable();
    let kept: HashSet<usize> = kept.into_iter().take(IDS.len() / 2).map(|k| k.1).collect();
    let row = |(i, c): (usize, &Shown)| {
        let (role, name, node) = (c.control.role, c.name(), c.control.node);
        let value = if c.is_field() || role == "AXPopUpButton" {
            c.value()
        } else {
            String::new()
        };
        let needed = kept.contains(&i)
            || last.is_some_and(|d| d.ends_with(&format!("{role} \"{}\"", cut(&name, 40))))
            || node.subrole.as_deref() == Some("AXDefaultButton")
            || (role == "AXButton" && and_above(s, node).any(is_dialog));
        let need = if c.focused { 2 } else { u8::from(needed) };
        (name, value, need)
    };
    let rows: Vec<_> = offer.iter().enumerate().map(row).collect();
    // `picked` takes the earlier of equal ones.
    let mut order: Vec<usize> = (0..offer.len()).collect();
    order.sort_by_cached_key(|&i| in_long_table(offer[i].control.node, s));
    let ordered: Vec<_> = order
        .iter()
        .map(|&i| {
            let (name, value, need) = &rows[i];
            (name.as_str(), value.as_str(), *need)
        })
        .collect();
    let mut chosen: Vec<usize> = picked(&ordered, ask, room)
        .into_iter()
        .map(|i| order[i])
        .collect();
    chosen.sort_unstable();
    let (first, rest): (Vec<_>, Vec<_>) = offer
        .into_iter()
        .enumerate()
        .partition(|(i, _)| chosen.binary_search(i).is_ok());
    first.into_iter().chain(rest).map(|(_, c)| c).collect()
}

/// A name of small words only ("Go") has to stand there whole.
fn is_named(ask: &str, name: &str) -> bool {
    let (asked, named) = (words(ask), words(name));
    !content_words(name).is_disjoint(&content_words(ask))
        || (!named.is_empty() && named.iter().all(|w| asked.contains(w)))
}

/// Order of the second question: each kind is rotated by half, so letters change but each kind stays where the
/// training has it.
fn other_order(shown: &[Shown], commands: usize) -> Vec<usize> {
    let kind = |i: usize| shown.get(i).map(Shown::is_field);
    let mut order: Vec<usize> = (0..shown.len() + commands).collect();
    for one in [Some(true), Some(false), None] {
        let mut places = order.clone();
        places.retain(|&i| kind(i) == one);
        let mut turned = places.clone();
        turned.rotate_left(places.len() / 2);
        for (place, of) in places.into_iter().zip(turned) {
            order[place] = of;
        }
    }
    order
}

pub fn question_with(
    app: &str,
    offer: &[Shown],
    keyboard: &[Command],
    ask: &str,
    did: &[String],
) -> String {
    question_as(false, false, app, offer, keyboard, ask, did)
}

/// As the model was trained.
#[derive(Clone, Copy, Debug, Default)]
pub struct Form<'a> {
    pub form2: bool,
    pub top: bool,
    /// Directly above the first letter; "": none.
    pub selected: &'a str,
}

/// `top` (form 3) puts the request and what was done above the list too.
pub fn question_as(
    form2: bool,
    top: bool,
    app: &str,
    offer: &[Shown],
    keyboard: &[Command],
    ask: &str,
    did: &[String],
) -> String {
    let form = Form {
        form2,
        top,
        selected: "",
    };
    question_in(form, app, offer, keyboard, ask, did)
}

pub fn question_in(
    form: Form,
    app: &str,
    offer: &[Shown],
    keyboard: &[Command],
    ask: &str,
    did: &[String],
) -> String {
    let Form {
        form2,
        top,
        selected,
    } = form;
    let shown = lettered(offer, keyboard);
    let controls = offer[..shown].iter().map(|c| c.line(form2));
    let commands = keyboard.iter().map(|c| {
        let name = cut(&clean(&c.name), 80);
        match c.shortcut.as_str() {
            "" => format!("Command \"{name}\""),
            keys => format!("Command \"{name}\" ({keys})"),
        }
    });
    let mut lines: Vec<String> = IDS
        .chars()
        .zip(controls.chain(commands))
        .map(|(id, line)| format!("{id} {line}"))
        .collect();
    match offer.len() - shown {
        1 if form2 => lines.push("(1 more control without a letter)".to_string()),
        n if form2 && n > 1 => lines.push(format!("({n} more controls without a letter)")),
        _ => {}
    }
    let asked = format!("Request: {ask}\nDone so far: {}\n", so_far(did));
    format!(
        "App: {app}\n{}{selected}{}{}\n1 everything asked is done\n0 cannot be done here\n{asked}\
         What is the next step? Answer with its letter, 1 or 0.",
        if top { &asked } else { "" },
        if selected.is_empty() { "" } else { "\n" },
        lines.join("\n")
    )
}

pub fn text_question(ask: &str, did: &[String], field: &Shown) -> String {
    // Forms 2 and 3 are about the question for the next step only.
    let line = field.line(false);
    format!(
        "Request: {ask}\nDone so far: {}\nWhat exactly goes into {}? Answer with the words of the request only.",
        so_far(did),
        line.split(" = ").next().unwrap_or_default()
    )
}

/// As Python's `repr`.
fn repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\\' => out += "\\\\",
            '\n' => out += "\\n",
            '\r' => out += "\\r",
            '\t' => out += "\\t",
            c if c == quote => out.extend(['\\', c]),
            c if UNPRINTABLE.is_match(c.encode_utf8(&mut [0; 4])) => {
                out += &match c as u32 {
                    n @ ..=0xff => format!("\\x{n:02x}"),
                    n @ ..=0xffff => format!("\\u{n:04x}"),
                    n => format!("\\U{n:08x}"),
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// A step as the next question tells it; with `text` it was typed.
pub fn said(c: &Shown, text: Option<&str>) -> String {
    let what = format!("{} \"{}\"", c.control.role, cut(&c.name(), 40));
    match text {
        Some(t) => format!("typed {} into {what}", repr(t)),
        None => format!("clicked {what}"),
    }
}

/// For a click on a point; `None`: no sure name. What is in a row is told as the row.
fn said_at(p: &AtPoint, x: f64, y: f64, shown: &[Shown], s: &Snapshot) -> Option<String> {
    let secure = [Some(p.role.as_str()), p.subrole.as_deref()].contains(&Some("AXSecureTextField"));
    let of_row = !p.lent || ["AXRow", "AXCell"].contains(&p.role.as_str());
    if p.by == By::Text || p.name.is_empty() || secure || s.secure_focus || !of_row {
        return None;
    }
    let there = (p.by == By::Tree).then(|| node_at(s, x, y)).flatten();
    let row = there.and_then(|id| beside(id, shown, s));
    match row.filter(|c| c.control.role == "AXRow") {
        Some(row) => Some(said(&row, None)),
        None => (!p.lent).then(|| format!("clicked {} \"{}\"", p.role, cut(&clean(&p.name), 40))),
    }
}

/// Return after a search's text is told as Atlas's own.
pub fn said_key(c: &Command, ask: &str, did: &[String]) -> String {
    let typed = did.last().is_some_and(|d| d.starts_with("typed "));
    if c.shortcut == "return" && typed && SEARCH.is_match(ask) {
        return PRESSED_RETURN.to_string();
    }
    // No keys: told as a click.
    if c.shortcut.is_empty() {
        return format!("clicked AXMenuItem \"{}\"", cut(&clean(&c.name), 40));
    }
    format!("used \"{}\" ({})", cut(&clean(&c.name), 40), c.shortcut)
}

const PRESSED_RETURN: &str = "pressed Return";
const LOST_SEARCH: &str =
    "after Return the field does not show the search any more: look whether the search is there, \
    and if not, type the text again";

/// Words that say nothing about what is wanted; and the stems that people use in requests to many apps.
const SMALL: &str = "a an the my me i i'd to in on of for and then it is that this please can could you would like want \
    need with at by from up out so be just now let let's get give have go do show open see look find bring put set make \
    add create new start turn switch change use take help some one";
const COMMON: &str = include_str!("steps_common.txt");

/// Without `SMALL` words and single letters.
fn content_words(s: &str) -> BTreeSet<String> {
    let s = s.to_lowercase();
    WORD.find_iter(&s)
        .map(|w| w.as_str())
        .filter(|w| !SMALL.split_whitespace().any(|x| x == *w))
        .filter(|w| w.chars().count() > 1 || w.chars().all(char::is_numeric))
        .map(str::to_string)
        .collect()
}

fn stems(s: &str) -> BTreeSet<String> {
    content_words(s).iter().map(|w| cut(w, 5)).collect()
}

/// Request words no step accounts for: while there is one, "done" is not believed.
pub fn left(app: &str, ask: &str, did: &[String]) -> BTreeSet<String> {
    let did = so_far(did);
    let known = &stems(&NOT_A_NAME.replace_all(&did, " ")) | &stems(app);
    stems(ask)
        .into_iter()
        .filter(|w| !known.contains(w) && !COMMON.lines().any(|c| c == w))
        .collect()
}

/// Words against one click that several clicks can answer.
const JOINS: [&str; 4] = ["and", "then", "me", "times"];
/// Start a question.
const ASKS: [&str; 26] = [
    "is",
    "are",
    "am",
    "was",
    "were",
    "do",
    "does",
    "did",
    "has",
    "have",
    "had",
    "should",
    "will",
    "would",
    "may",
    "tell",
    "read",
    "say",
    "explain",
    "describe",
    "summarize",
    "summarise",
    "count",
    "compare",
    "remind",
    "translate",
];
/// For what is not in the request: the model would type these words as they stand.
const KNOWLEDGE: [&str; 27] = [
    "today",
    "tomorrow",
    "yesterday",
    "tonight",
    "date",
    "weather",
    "news",
    "capital",
    "random",
    "poem",
    "story",
    "essay",
    "joke",
    "summary",
    "translate",
    "translated",
    "translation",
    "english",
    "german",
    "french",
    "spanish",
    "italian",
    "hungarian",
    "reply",
    "answer",
    "suggest",
    "something",
];
const WRITES: [&str; 5] = ["write", "type", "draft", "compose", "enter"];
/// After `WRITES`: a description follows, not the text ("write a poem").
const DESCRIBES: [&str; 10] = [
    "a", "an", "the", "some", "me", "my", "your", "our", "his", "her",
];

/// Only an earlier message tells who.
const SOMEBODY: [&str; 5] = ["he", "she", "they", "him", "her"];
/// The model may do what is negated, and "done" would not notice.
const NOT: [&str; 4] = ["don't", "dont", "not", "never"];

/// Why `ask` goes to the planner unseen by the model.
pub fn unfit(ask: &str) -> Option<&'static str> {
    let (whole, all) = asked_words(ask);
    let has = |of: &[&str]| all.iter().any(|w| of.contains(&w.as_str()));
    let first = all.iter().find(|w| !POLITE.contains(&w.as_str()));
    // "can you ..." is a request, "can I ..." a question. A "?" is only one of politeness after such a start.
    let can = |i: usize| ["can", "could"].contains(&all[i].as_str());
    let you = |i: usize| all.get(i + 1).is_some_and(|w| w == "you");
    let request =
        all.first().is_some_and(|w| w == "please") || (!all.is_empty() && can(0) && you(0));
    let asks = first.is_some_and(|w| ASKS.contains(&w.as_str()))
        || (0..all.len()).any(|i| can(i) && !you(i))
        || (ask.contains('?') && !request);
    let joined = |w: &String| {
        let w = w.as_str();
        NOT_ONE_CLICK.contains(&w) && !JOINS.contains(&w)
    };
    let raw: Vec<&str> = ask.split_whitespace().collect();
    let described = raw
        .windows(2)
        .any(|w| WRITES.contains(&w[0].to_lowercase().as_str()) && DESCRIBES.contains(&w[1]));
    // Without commands "guest" counts too (`superlatives`).
    let eyes = |w: &String| NEEDS_EYES.contains(&w.as_str()) || (w.len() > 4 && w.ends_with("est"));
    [
        ("question", asks),
        (
            "words",
            ask.contains('\n') || all.iter().any(joined) || has(&SOMEBODY),
        ),
        ("not", whole.iter().any(|w| NOT.contains(&w.as_str()))),
        ("eyes", all.iter().any(eyes)),
        ("knowledge", has(&KNOWLEDGE) || described),
        (
            "deed",
            has_deed(&all, &DEEDS) || has_deed(&all, &ONLY_DEEDS),
        ),
    ]
    .into_iter()
    .find_map(|(why, is)| is.then_some(why))
}

/// The second list drops what follows an apostrophe.
fn asked_words(ask: &str) -> (Vec<String>, Vec<String>) {
    let whole = words(&ask.replace('\u{2019}', "'"));
    let all = whole
        .iter()
        .map(|w| w.split('\'').next().unwrap_or_default().to_string())
        .collect();
    (whole, all)
}

/// "it.Don't" is a sentence end, not a file name.
static FILE_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"\S+\.(?:\p{Ll}[\p{Ll}\d_]+|\p{Lu}[\p{Lu}\d_]+)\b"));
/// What stands in a cell, or is the name of a row: "Left in D1", "a Lowest row".
static IN_A_CELL: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b\p{Lu}\w* (?:in|at|into) (?:cell )?[A-Z]{1,2}\d+\b|\b[A-Z]{1,2}\d+ (?:to (?:read|say)|named|as|=) \p{Lu}\w*|\ban? \p{Lu}\w+est row\b",
    )
});

/// A deed word anywhere, also in a name or text: then no switch is set.
fn speaks_of_a_deed(ask: &str) -> bool {
    const MORE: [&str; 5] = ["book", "reserve", "checkout", "donate", "transfer"];
    let is = |w: &String| {
        let bare = ["re", "pre"].iter().find_map(|p| w.strip_prefix(p));
        of_a_deed(w) || bare.is_some_and(of_a_deed) || MORE.contains(&w.as_str())
    };
    words(&deeds_of(ask, true)).iter().any(is)
}

static CAN_YOU: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(?:can|could|would|will) you\b"));
/// Only the planner answers in words.
static TELL: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:tell (?:me|us)|know|find out|read (?:it |them |this |that )?(?:to )?(?:me|us|out|aloud)|check (?:what|how|when|which|who|whose|whether|where|why))\b",
    )
});
/// Besides `ASKS`.
const QUESTIONS: [&str; 7] = ["what", "how", "which", "who", "whose", "why", "where"];
/// Conditions, and what only an earlier message or another screen can tell.
const DEPENDS: [&str; 8] = [
    "until", "if", "unless", "except", "those", "again", "same", "other",
];
/// A "not" that only says where or how many, or gives a reason ("so I don't ...").
static ONLY_NOT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i), not (?:(?:in|on|from)\b|\d)|\b(?:so|when|while|because) i(?:'m| am)? (?:not|don't|do not|never)\b([^,.;]*)",
    )
});
/// In such a reason these can be taken back.
const CHANGES: [&str; 6] = ["change", "changing", "edit", "editing", "move", "moving"];
/// And these may not.
const LOSES: [&str; 13] = [
    "save",
    "saving",
    "replace",
    "replacing",
    "overwrite",
    "overwriting",
    "close",
    "closing",
    "quit",
    "quitting",
    "deleting",
    "removing",
    "sending",
];
/// `NEEDS_EYES` words that need none here.
static NO_EYES: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:(?:size|text) (?:big|small)|last modified)\b|\b(?-i:under \p{Lu})|\b(?:last|top|bottom) (?:lines?|row|cell)\b|\b(?:top|bottom|middle) of (?:the note\b|it\b|(?-i:\p{Lu}))|\bline at the (?:top|bottom)\b|\b(?:is|are) left\b|\bmiddle of (?:the )?note\b|\bnew middle line (?:in|to|of)\b",
    )
});
/// A command turns a picture left, and what is hidden there has a button.
const TURNS: [&str; 6] = [
    "rotate",
    "rotated",
    "quarter",
    "clockwise",
    "upside",
    "hide",
];
/// `KNOWLEDGE` words that name a place or only a part.
static NO_KNOWLEDGE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(?:weather|news|something|capital letters?|(?:no|without a|due|by) (?:due )?date)\b")
});
/// A language as a setting's value, not "in Spanish for the language class".
static LANGUAGE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:(?:the|my) (?:\w+ )?languages? (?:to|on|as|is) (?:english|german|french|spanish|italian|hungarian)|(?:english|german|french|spanish|italian|hungarian) (?:from the languages|for the language|as the language))(?:$|[.,;!?]| (?:and|then|but)\b)",
    )
});
/// A described text ("write a poem"); `GIVEN` says it is quoted instead.
static DESCRIBED: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[,.;!?] |\b(?:and|then|you|please) )(?:write|type|draft|compose|enter) (?:a|an|the|some|something|me|my|your|our|his|her)\b",
    )
});
/// Not the colon of a time, nor what the thing is called.
static GIVEN: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?i):(?:\D|$)|["\u{201c}\u{201e}]|\b(?:says|saying|reading)\b"#));
/// "answer" as a deed, not a name.
static ANSWER: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[,.;!?] |\b(?:and|then|you|please) )answer\b"));

/// Place or looks: no control name says that.
static BY_SIGHT: LazyLock<Regex> = LazyLock::new(|| {
    let looks = NEEDS_EYES.join("|");
    re(&format!(
        r"(?i)\b(?:in|on|of|at|from|to) (?:the|this|that|my) (?:very )?(?:(?:left|right|top|bottom|middle|corner)(?:$|[^\w ]| (?:and|then|of|in|to|side|half|corner)\b)|(?:picture|photo|image|drawing|painting|chart|graph|diagram|map|screenshot)s?\b)|\b(?:{looks}) (?:\w+ )?(?:ones|things?|buttons?|icons?|dots?|lights?|box|boxes|squares?|circles?|lines?|arrows?|areas?|parts?|side|half|corner)\b|\b(?:{looks}|\w{{2,}}est) (?:\w+ )?one\b|\b(?:back|return) to (?:the |my )?last\b|\blast \w+ (?:that )?(?:i|we|you)\b"
    ))
});
/// "the left column" is not the button "Left".
static SIDE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(left|right|top|bottom|middle)(?:[- ]hand)? (\p{L}+)"));
/// After the side these say nothing about what is there.
const NO_THING: [&str; 21] = [
    "and",
    "then",
    "but",
    "with",
    "while",
    "of",
    "in",
    "to",
    "on",
    "at",
    "for",
    "from",
    "by",
    "so",
    "that",
    "now",
    "please",
    "aligned",
    "alignment",
    "align",
    "again",
];
/// A text to be made. "Create a new story" may be what a button does.
static MADE: LazyLock<Regex> = LazyLock::new(|| {
    let what = KNOWLEDGE.join("|");
    re(&format!(
        r"(?i)\b(?:(?:(?:give|get)(?: me| us)?|(?:make|create|prepare) (?:me|us)) (?:a|an|the|some)|(?:need|want) (?:a|an|some)) (?:\w+ )?(?:{what})\b|\b(?:make|create|prepare) (?:a|an|the|some) (?:\w+ )?(?:{what}) (?:of|about|from|for)\b"
    ))
});
/// With these, "Left" is what is put there ("add a Left column").
const PUTS: [&str; 5] = ["add", "insert", "put", "append", "fill"];
/// Start a part that picks one thing.
const PICKS: [&str; 5] = ["open", "click", "show", "choose", "play"];
/// For an icon these want no more than selection.
const SELECTS: [&str; 6] = ["select", "click", "choose", "pick", "highlight", "mark"];

/// Words that make a request the planner's, unless they are a control's name ("Last page").
#[derive(Clone, Debug)]
struct Muted {
    why: &'static str,
    /// Asks for a sum's result: calculator keys are still pressed.
    sum: bool,
    /// `None`: the planner's whatever is on screen.
    words: Option<Vec<String>>,
}

/// No word, so no control is called by it.
const RESULT: &str = "\u{1}";

fn all_in(phrase: &str, of: &[String]) -> bool {
    phrase.split(' ').all(|w| of.iter().any(|o| o == w))
}

/// All `open` words, and none unasked.
fn answers_to(name: &str, open: &[String], ask: &str) -> bool {
    let ((_, asked), named) = (asked_words(ask), words(name));
    let lines_up = lines_up(ask);
    let spare = |w: &str| {
        FILLER.contains(&w)
            || (CLICK_VERBS.contains(&w) && !["close", "skip"].contains(&w))
            || (lines_up && ["align", "text"].contains(&w))
    };
    open.iter().all(|w| all_in(w, &named)) && named.iter().all(|w| asked.contains(w) || spare(w))
}

/// (why, applies, whatever a control is called, words)
type Rule = (&'static str, bool, bool, Vec<String>);

/// The button for it is called "align right".
static LINES_UP: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:align|line|move) (?:the|this|my) (?:whole |entire )?(?:text|title|line|paragraph|heading)s?(?: up)? (?:to|on) the (?:left|right)\b(?:$|[^\w ]| (?:and|then|side)\b)",
    )
});

fn lines_up(ask: &str) -> bool {
    LINES_UP.is_match(ask)
}

/// `unfit` for a model that knows commands.
#[cfg(test)]
pub fn unfit_with_commands(ask: &str) -> Option<&'static str> {
    muted(ask).map(|m| m.why)
}

/// Asks for `name` and no more: "Reply" is not "reply all".
fn is_asked_for(ask: &str, name: &str) -> bool {
    let (ask, named) = (ask.to_lowercase(), words(name));
    let fits = |part: &str| {
        let asked = words(part);
        named.iter().all(|w| asked.contains(w)) && !names_less(Ask::Request, part, name)
    };
    named.iter().any(|w| !FILLER.contains(&w.as_str()))
        && (fits(&ask) || PARTS.split(&ask).any(fits))
}

/// Only the words with which a model that knows commands was sure of wrong steps on recorded screens. Deeds are
/// checked per step.
fn muted(ask: &str) -> Option<Muted> {
    let first = |all: &[String]| {
        let first = all.iter().find(|w| !POLITE.contains(&w.as_str()));
        first.cloned().unwrap_or_default()
    };
    // `does_a_deed` does not see "press OK to delete it", and installing has too many names.
    let (_, said) = asked_words(ask);
    let deed = has_deed(&said, &DEEDS) || has_deed(&said, &ONLY_DEEDS);
    let pressed = PRESS_VERBS.contains(&first(&said).as_str());

    let lines = ask.contains('\n');
    let ask = &*FILE_NAME.replace_all(ask, "it").replace('\u{2019}', "'");
    let (_, all) = asked_words(ask);
    let has = |of: &[&str]| all.iter().any(|w| of.contains(&w.as_str()));
    let begins = first(&all);
    let begins = begins.as_str();

    let you = CAN_YOU.is_match(ask);
    let answer = QUESTIONS.contains(&begins)
        || (ASKS.contains(&begins) && !["would", "will"].contains(&begins))
        || (!you && (ask.contains('?') || all.first().is_some_and(|w| w == "can" || w == "could")));
    // "How much space is left? Open the page that shows it."
    let goes_on = ask
        .rsplit_once('?')
        .is_some_and(|(_, rest)| words(rest).len() > 1);

    let other = |w: &&String| {
        let w = w.as_str();
        // "back to how it was"
        let tells = !goes_on && ["how", "why", "who"].contains(&w);
        tells || DEPENDS.contains(&w) || SOMEBODY.contains(&w)
    };
    let others: Vec<String> = all.iter().filter(other).cloned().collect();

    let harmless = ONLY_NOT.replace_all(ask, |c: &Captures| {
        let reason = words(c.get(1).map_or("", |r| r.as_str()));
        let loses = [&LOSES[..], &CHANGES, &DEEDS, &ONLY_DEEDS];
        let loses = loses.iter().any(|of| has_deed(&reason, of));
        if loses { &c[0] } else { " " }.to_string()
    });
    let not = |w: &String| NOT.contains(&w.as_str());
    let not = words(&harmless).iter().any(not);
    // Only here: "German in B2" may be to translate.
    let plain = &*IN_A_CELL.replace_all(ask, "It");
    let needs_eyes = |of: &str| {
        let shows = NO_EYES.replace_all(of, " ");
        let (mut seen, most) = (words(&shows), superlatives(&shows));
        if has(&TURNS) {
            seen.retain(|w| w != "left" && w != "right");
        }
        seen.retain(|w| NEEDS_EYES.contains(&w.as_str()) || most.contains(w));
        seen
    };
    let mut seen = needs_eyes(plain);
    // Lining up text has a button.
    let rest = &*LINES_UP.replace_all(plain, " ");
    let by_sight =
        BY_SIGHT.is_match(rest) || (has(&WRITES) || has(&PUTS)) && !needs_eyes(rest).is_empty();
    for side in SIDE.captures_iter(plain) {
        let [of, thing] = [1, 2].map(|i| side[i].to_lowercase());
        if !NO_THING.contains(&thing.as_str()) {
            if let Some(w) = seen.iter_mut().find(|w| **w == of) {
                *w = format!("{of} {thing}");
            }
        }
    }
    let facts = NO_KNOWLEDGE.replace_all(ask, " ");
    let facts = LANGUAGE.replace_all(&facts, " ");
    let mut known = words(&facts);
    known.retain(|w| KNOWLEDGE.contains(&w.as_str()) && w != "answer");
    let answers = begins == "answer" || ANSWER.is_match(ask);
    let described = |m: Match| !GIVEN.is_match(&ask[m.end()..]);
    let written = answers || DESCRIBED.find_iter(ask).any(described) || MADE.is_match(&facts);
    let puts = has(&WRITES) || has(&PUTS);

    let question = (answer && !goes_on) || TELL.is_match(ask);
    let deed = (deed && pressed) || installs(&said);
    let rules: [Rule; 6] = [
        ("question", question, true, Vec::new()),
        ("words", lines || !others.is_empty(), lines, others),
        ("not", not, true, Vec::new()),
        ("eyes", !seen.is_empty(), by_sight, seen),
        (
            "knowledge",
            written || !known.is_empty(),
            written || puts,
            known,
        ),
        ("deed", deed, true, Vec::new()),
    ];
    let hit = || rules.iter().filter(|(_, is, ..)| *is);
    let (why, ..) = hit().next()?;
    // "Enter the logarithm of 100": the result is what is described.
    let of_a_sum = |(why, _, _, words): &Rule| match *why {
        "question" => true,
        "knowledge" => words.is_empty(),
        // "How much is left", "what do I get if I add".
        "words" => question && words.iter().all(|w| w == "how" || w == "if"),
        _ => false,
    };
    if is_sum(ask) && hit().all(of_a_sum) {
        return Some(Muted {
            why,
            sum: true,
            words: Some(vec![RESULT.to_string()]),
        });
    }
    let always = hit().any(|(_, _, always, _)| *always);
    let words = (!always).then(|| hit().flat_map(|(.., words)| words.clone()).collect());
    Some(Muted {
        why,
        sum: false,
        words,
    })
}

fn installs(words: &[String]) -> bool {
    let of = |w: &String| {
        ["install", "uninstall", "reinstall"]
            .iter()
            .any(|i| w.starts_with(i))
    };
    words.iter().any(of)
}

const SETS: [&str; 17] = [
    "on",
    "off",
    "turn",
    "enable",
    "disable",
    "activate",
    "deactivate",
    "make",
    "set",
    "align",
    "line",
    "centre",
    "center",
    "check",
    "uncheck",
    "tick",
    "untick",
];
const LOOKS: [&str; 7] = ["see", "view", "find", "bring", "take", "look", "display"];
const OFF: [&str; 5] = ["off", "disable", "deactivate", "uncheck", "untick"];

/// About more than what its "off" is for ("make the title bold and turn off italic").
fn sets_more(ask: &str) -> bool {
    let sets = |w: &String| {
        let w = w.as_str();
        SETS.contains(&w) && !OFF.contains(&w) && w != "turn"
    };
    let ask = ask.to_lowercase();
    let parts = PARTS.split(&ask).filter(|part| {
        let part = words(part);
        let verb = part.iter().find(|w| !POLITE.contains(&w.as_str()));
        verb.is_some_and(|w| !WRITES.contains(&w.as_str()))
    });
    words(&ask).iter().any(sets) || parts.count() > 1
}

/// "called" and "followed by" would make buttons deeds of calling and following.
static NO_DEED: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(?:called|followed)\b"));

fn deeds_of(ask: &str, keyboard: bool) -> Cow<'_, str> {
    if keyboard {
        NO_DEED.replace_all(ask, " ")
    } else {
        ask.into()
    }
}

/// Why a click on `c` is not to be made, whatever the model says.
fn refuses(ask: &str, c: &Control) -> Option<&'static str> {
    let (asked, named) = (words(ask), words(&c.name));
    let has = |of: &[&str]| asked.iter().any(|w| of.contains(&w.as_str()));
    // A deed nobody asked for, or the planner's.
    let button = ["AXButton", "AXMenuItem"].contains(&c.role);
    if has_deed(&named, &ONLY_DEEDS) || (button && has_deed(&named, &DEEDS)) {
        return Some("deed");
    }
    // Only when the words set something and ask for no place: "show bluetooth" is not its switch.
    let goes = asked.iter().any(|w| {
        let w = w.as_str();
        let place = ROW_VERBS.contains(&w) && !PRESS_VERBS.contains(&w);
        place || LOOKS.contains(&w) || (PLACES.contains(&w) && !named.iter().any(|n| n == w))
    });
    match does_a_deed(ask, c) {
        Some("switch") if has(&SETS) && !goes => {}
        None => {}
        why => return why,
    }
    let flips = FLIPS.contains(&c.role);
    if !flips && c.role != "AXRadioButton" {
        return None;
    }
    let on = match c.node.value.as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => return flips.then_some("state"),
    };
    // A click flips a switch: it must not be as wanted already.
    let want = !(flips && has(&OFF));
    let unclear = flips && has(&OFF) && sets_more(ask);
    (on == want || unclear).then_some("state")
}

/// With commands a switch is also set where `forms` knows the wording.
pub(super) fn refusal(ask: &str, c: &Control, keyboard: bool) -> Option<&'static str> {
    let opens = |why: &str| match why {
        "switch" => chooses_box(ask, c) || is_to_be_set(ask, c),
        "state" => is_to_be_set(ask, c),
        _ => false,
    };
    refuses(&deeds_of(ask, keyboard), c)
        .filter(|why| !(keyboard && opens(why)))
        .or_else(|| (keyboard && does_the_deed(ask, c)).then_some("deed"))
}

fn is_to_be_set(ask: &str, c: &Control) -> bool {
    let on = match c.node.value.as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => return false,
    };
    let box_ = is_box(c);
    FLIPS.contains(&c.role)
        && (box_ || !speaks_of_a_deed(ask))
        && forms::wanted(ask, &c.name, box_) == Some(!on)
}

/// Not a switch shaped as a box.
fn is_box(c: &Control) -> bool {
    let subrole = c.node.subrole.as_deref();
    c.role == "AXCheckBox" && !subrole.is_some_and(|r| ["AXSwitch", "AXToggle"].contains(&r))
}

const OPPOSITES: [(&str, &str); 14] = [
    ("add", "remove"),
    ("add", "delete"),
    ("new", "delete"),
    ("open", "close"),
    ("show", "hide"),
    ("start", "stop"),
    ("accept", "reject"),
    ("accept", "decline"),
    ("allow", "block"),
    ("enable", "disable"),
    ("expand", "collapse"),
    ("lock", "unlock"),
    ("mute", "unmute"),
    ("connect", "disconnect"),
];

/// "Show toolbar" for "hide the toolbar".
fn does_the_opposite(ask: &str, name: &str) -> bool {
    let (asked, named) = (words(ask), words(name));
    let Some(verb) = named.first().filter(|w| !asked.contains(w)) else {
        return false;
    };
    let asks = |w: &str| asked.iter().any(|a| a == w);
    OPPOSITES
        .iter()
        .any(|(a, b)| (verb == a && asks(b)) || (verb == b && asks(a)))
}

/// Accepting has too many names ("OK", "Join", "Elfogadom"), so only a button that refuses too is allowed.
fn accepts_what_is_refused(ask: &str, name: &str) -> bool {
    let refuses = |w: &String| {
        ["reject", "declin", "refus", "deny", "denied", "denies"]
            .iter()
            .any(|v| w.starts_with(v))
    };
    let named = words(&name.replace('\u{2019}', "'"));
    let says_no = named.iter().any(refuses)
        || named.iter().any(|w| w == "without")
        || named.first().is_some_and(|w| NEGATES.contains(&w.as_str()))
        || named.starts_with(&["do".to_string(), "not".to_string()]);
    !says_no && words(ask).iter().any(refuses)
}

/// What follows is not wanted; what follows `ALL_THE_SAME` is.
static UNWANTED: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(?:don't|dont|do not|does not|never|not|no|nor|neither|without|except|avoid|reject|decline|refuse|instead of|rather than|apart from|other than)\b",
    )
});
static ALL_THE_SAME: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\bnot (?:just|only|yet|sure)\b|\b(?:don't|dont|do not|never) (?:forget|mind|miss)\b")
});
/// "everything but Bluetooth"
static ALL_BUT: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(all|any|everything|anything|every \w+|all \w+) but\b"));
/// For a box also these: "take garden notes out" does not want it ticked.
const OTHERWISE: [&str; 23] = [
    "stop",
    "reject",
    "decline",
    "refuse",
    "cancel",
    "unsubscribe",
    "avoid",
    "skip",
    "block",
    "clear",
    "drop",
    "out",
    "opt",
    "hide",
    "remove",
    "delete",
    "leave",
    "off",
    "disable",
    "deactivate",
    "uncheck",
    "untick",
    "without",
];
/// A button named so does the refusing ("Reject all").
const REFUSES: [&str; 5] = ["reject", "decline", "refuse", "deny", "avoid"];
const NEGATES: [&str; 5] = ["no", "not", "don't", "never", "without"];
/// Begin another deed: "I don't want ads, save it" is about saving.
const BEGINS: [&str; 37] = [
    "just", "only", "i", "we", "so", "it", "instead", "save", "keep", "leave", "use", "move",
    "rename", "make", "create", "accept", "allow", "give", "take", "find", "get", "let", "copy",
    "change", "delete", "remove", "switch", "mark", "read", "play", "search", "print", "send",
    "start", "stop", "bring", "look",
];

/// `name` is named only as unwanted. An unticked box (`box_`) is refused by more words.
fn is_unwanted(ask: &str, name: &str, box_: bool) -> bool {
    let named = words(name);
    let small = |w: &str| FILLER.contains(&w) || SMALL.split_whitespace().any(|x| x == w);
    let own = |w: &&String| {
        let w = w.as_str();
        !small(w) && !["accept", "allow", "enable", "activate", "all"].contains(&w)
    };
    let own: Vec<_> = named.iter().filter(own).collect();
    let has = |of: &[&str]| named.iter().any(|w| of.contains(&w.as_str()));
    if own.is_empty() || has(&NEGATES) {
        return false;
    }
    let refuses = has(&REFUSES) || has(&OTHERWISE);
    let ask = ask.to_lowercase().replace('\u{2019}', "'");
    let ask = ALL_THE_SAME.replace_all(&ask, " ");
    let ask = ALL_BUT.replace_all(&ask, "$1 except");
    let (mut wanted, mut unwanted) = (Vec::new(), Vec::new());
    let begins = |part: &[String]| {
        let first = part.iter().find(|w| !POLITE.contains(&w.as_str()));
        first.is_some_and(|w| {
            let w = w.as_str();
            let lists: [&[&str]; 5] = [&CLICK_VERBS, &WRITES, &PUTS, &SETS, &BEGINS];
            lists.iter().any(|l| l.contains(&w))
        })
    };
    // Of "I don't want marketing and partner cookies" both parts are not wanted.
    let (mut goes_on, mut from) = (false, 0);
    let ends = PARTS.find_iter(&ask).map(|m| (m.start(), m.end()));
    for (end, next) in ends.chain([(ask.len(), ask.len())]) {
        let part = &ask[from..end];
        let all = words(part);
        if !all.is_empty() {
            let refused = box_ && !refuses && all.iter().any(|w| OTHERWISE.contains(&w.as_str()));
            let not = |m: &Match| !(refuses && REFUSES.contains(&m.as_str()));
            let not = UNWANTED.find_iter(part).find(not);
            let after = not.map_or(Vec::new(), |m| words(&part[m.end()..]));
            if refused || (not.is_none() && goes_on && !begins(&all)) {
                unwanted.extend(all);
            } else if after.iter().any(|w| !small(w)) {
                wanted.extend(words(&part[..not.map_or(0, |m| m.start())]));
                unwanted.extend(after);
                goes_on = true;
            } else if not.is_some() {
                unwanted.extend(all);
            } else {
                wanted.extend(all);
                goes_on = false;
            }
        }
        goes_on &= [",", "and"].contains(&&ask[end..next]);
        from = next;
    }
    let only =
        |of: &[String], but: &[String]| own.iter().any(|w| of.contains(w) && !but.contains(w));
    let named = |w: &&String| wanted.contains(w) || unwanted.contains(w);
    only(&unwanted, &wanted) && !only(&wanted, &unwanted) && (box_ || own.iter().all(named))
}

/// "choose Weekly" ticks a box; "choose bluetooth" may mean a page, so switches do not count.
fn chooses_box(ask: &str, c: &Control) -> bool {
    let off = c.node.value.as_deref().map(str::trim) == Some("0");
    let ask = ask.to_lowercase();
    let chooses = |part: &str| {
        let part = words(part);
        let verb = part.iter().find(|w| !POLITE.contains(&w.as_str()));
        verb.is_some_and(|w| ["choose", "select", "pick"].contains(&w.as_str()))
    };
    let mut parts = PARTS.split(&ask).filter(|p| chooses(p));
    is_box(c) && off && parts.any(|p| is_asked_for(p, &c.name))
}

/// Buttons that confirm any question.
const CONFIRMS: [&str; 9] = [
    "ok", "okay", "yes", "confirm", "continue", "proceed", "agree", "accept", "allow",
];

fn asks_for_a_deed(ask: &str) -> bool {
    let asked = words(ask);
    has_deed(&asked, &ONLY_DEEDS) || has_deed(&asked, &DEEDS)
}

fn names_a_deed(name: &str) -> bool {
    let named = words(name);
    has_deed(&named, &ONLY_DEEDS)
        || has_deed(&named, &DEEDS)
        || installs(&named)
        || is_risky_label(name)
}

/// Says something that cannot be taken back.
fn may_lose(text: &str) -> bool {
    let all = words(text);
    has_deed(&all, &LOSES) || has_deed(&all, &ONLY_DEEDS) || installs(&all) || is_a_deed(text)
}

/// "Get ..." may buy, and "Cancel ..." ends more than what is open.
fn may_do_harm(name: &str) -> bool {
    let all = words(name);
    let gets = all.first().is_some_and(|w| w == "get");
    let cancels = all.len() > 1 && all.iter().any(|w| w == "cancel");
    gets || cancels || may_lose(name) || names_a_deed(name) || confirms(name)
}

/// Every meaningful word of the name is said, not only a sign or digit.
fn is_said(ask: &str, name: &str) -> bool {
    let (asked, named) = (words(ask), words(name));
    let word = |w: &String| w.chars().filter(|c| c.is_alphabetic()).count() > 1;
    let small = |w: &String| w != "on" && FILLER.contains(&w.as_str());
    named.iter().any(word)
        && is_named(ask, name)
        && named.iter().all(|w| small(w) || asked.contains(w))
}

/// Whether a same-named control and command count as one answer. Never with anything irreversible, in a dialog, or
/// for keys that do their work under any name.
fn adds_up(ask: &str, s: &Snapshot, c: &Shown, k: &Command) -> bool {
    const PRESSED: [&str; 7] = [
        "AXButton",
        "AXLink",
        "AXMenuItem",
        "AXRadioButton",
        "AXTab",
        "AXPopUpButton",
        "AXMenuButton",
    ];
    let (name, role) = (c.name(), c.control.role);
    let outside = role == "AXLink"
        && (FILE_NAME.is_match(&name) || name.contains('@') || name.contains("://"));
    let mut titles = k.path.iter().chain([&k.name]).map(|t| plain(&clean(t)));
    let key = k.shortcut.as_str();
    let bare = ["return", "escape"].contains(&key);
    let risky = never_filled(key) || key == "cmd+s" || combo(key).is_some_and(|k| is_risky_key(&k));
    (PRESSED.contains(&role) || FLIPS.contains(&role))
        && is_said(ask, &plain(&clean(&k.name)))
        && !(outside || bare || risky || may_lose(ask) || may_do_harm(&name))
        && !titles.any(|t| may_do_harm(&t))
        && !and_above(s, c.control.node).any(is_dialog)
}

/// Only with one of each; not for what is on a page or in a row. The first `shown` lines are controls.
fn same_thing(
    s: &Snapshot,
    i: usize,
    shown: usize,
    offer: &[Shown],
    keyboard: &[Command],
) -> Option<usize> {
    let named = |name: &str| words(&plain(&clean(name)));
    let name = match i.checked_sub(shown) {
        Some(i) => named(&keyboard[i].name),
        None => named(&offer[i].name()),
    };
    let mut controls = (offer.iter())
        .enumerate()
        .filter(|(_, c)| named(&c.name()) == name);
    let mut commands = (keyboard.iter())
        .enumerate()
        .filter(|(_, c)| named(&c.name) == name);
    let ((control, c), command) = (controls.next()?, shown + commands.next()?.0);
    let only = controls.next().is_none() && commands.next().is_none();
    let of_a_part = and_above(s, c.control.node)
        .any(|n| ["AXWebArea", "AXRow", "AXCell"].contains(&n.role.as_str()));
    let other = if i < shown { command } else { control };
    (only && control < shown && !of_a_part).then_some(other)
}

fn confirms(name: &str) -> bool {
    words(name).iter().any(|w| CONFIRMS.contains(&w.as_str()))
}

/// A deed under another name or on a non-button. Rows, cells and fields only hold a thing's name.
fn does_the_deed(ask: &str, c: &Control) -> bool {
    let named = words(&c.name);
    let holds = FIELDS.contains(&c.role) || ["AXRow", "AXCell"].contains(&c.role);
    let does = confirms(&c.name) || has_deed(&named, &DEEDS);
    !holds && (installs(&named) || (asks_for_a_deed(ask) && does))
}

/// The default button is unknown. In a field Return is about the field, except for a deed: Calendar has Delete
/// beside the title.
fn return_confirms(ask: &str, offer: &[Shown]) -> bool {
    let button = |is: &dyn Fn(&str) -> bool| {
        let mut all = offer.iter().filter(|c| c.control.role == "AXButton");
        all.any(|c| is(&c.name()))
    };
    let deed = button(&names_a_deed);
    let field = offer.iter().any(|c| c.focused && c.is_field());
    if asks_for_a_deed(ask) {
        !field || deed || button(&|n| n == "Cancel")
    } else {
        !field && deed
    }
}

/// A shortcut goes by the same words as the button of its name; the key is also vetted when it goes out.
fn refuses_command(c: &Command) -> Option<&'static str> {
    // The Delete key under any name; cmd+delete is asked about anyway.
    let deletes =
        combo(&c.shortcut).is_some_and(|k| k.key.ends_with("delete") && !is_risky_key(&k));
    // A menu entry under "Delete" or "Send" says only what or to whom.
    let mut titles = c.path.iter().chain([&c.name]);
    (deletes || titles.any(|t| names_a_deed(&plain(&clean(t))))).then_some("deed")
}

/// Return may send there; prefixes ("com.microsoft.teams2").
const MESSAGE_APPS: [&str; 22] = [
    "com.apple.MobileSMS",
    "com.apple.iChat",
    "com.apple.mail",
    "com.tinyspeck.slackmacgap",
    "net.whatsapp.WhatsApp",
    "com.microsoft.teams",
    "com.microsoft.Outlook",
    "com.microsoft.SkypeForBusiness",
    "com.skype.skype",
    "com.hnc.Discord",
    "ru.keepcoder.Telegram",
    "org.telegram.desktop",
    "org.whispersystems.signal-desktop",
    "com.facebook.archon",
    "com.viber.osx",
    "jp.naver.line.mac",
    "com.tencent.xinWeChat",
    "us.zoom.xos",
    "org.mozilla.thunderbird",
    "com.readdle.",
    "com.openai.chat",
    "com.anthropic.claude",
];

pub(crate) fn is_message_app(app: &AppRef) -> bool {
    MESSAGE_APPS.iter().any(|a| app.bundle_id.starts_with(a))
}

/// Also on any web page, which may be a chat in any language.
pub(crate) fn return_sends(s: &Snapshot, field: Option<NodeId>) -> bool {
    let field = field.and_then(|f| s.nodes.get(f.0 as usize));
    is_message_app(&s.app)
        || is_browser(&s.app.bundle_id)
        || field.is_some_and(is_named_for_messages)
}

fn is_named_for_messages(n: &Node) -> bool {
    let name = format!("{} {}", n.title, n.desc).to_lowercase();
    name.contains("messag") || name.contains("reply")
}

/// Only text that stands word for word in the request is typed.
fn asked_text(ask: &str, text: &str) -> Option<String> {
    let text = text.trim();
    let first = text.chars().next()?;
    let rest = &text[first.len_utf8()..];
    // "Fi" is no word of "Wi-Fi", nor "3" of "3.5".
    fn ends(mut next: impl Iterator<Item = char>) -> bool {
        let c = match next.next() {
            Some('\'' | '\u{2019}' | '-' | '.' | ',' | '@' | '_') => next.next(),
            c => c,
        };
        !c.is_some_and(char::is_alphanumeric)
    }
    let found = ask.char_indices().any(|(at, c)| {
        let after = &ask[at + c.len_utf8()..];
        c.to_lowercase().eq(first.to_lowercase())
            && after.starts_with(rest)
            && ends(ask[..at].chars().rev())
            && ends(after[rest.len()..].chars())
    });
    found.then(|| text.to_string())
}

/// A file name without its ending: Finder selects only what stands before it.
fn asked_stem(ask: &str, text: &str, c: &Shown) -> Option<String> {
    let (text, value) = (text.trim(), c.value());
    if c.control.role != "AXTextField" || value.contains(char::is_whitespace) {
        return None;
    }
    let (_, ending) = value.rsplit_once('.')?;
    let whole = format!("{text}.{ending}");
    let mut files = FILE_NAME.find_iter(ask);
    (!text.is_empty() && files.any(|f| f.as_str() == whole)).then(|| text.to_string())
}

/// (calculator key, word stem that asks for it)
const SIGNS: [(&str, &str); 10] = [
    ("add", "plus add total sum gain combi"),
    ("plus", "plus add total sum gain combi"),
    ("subtract", "minus subtr less take lose deduct"),
    ("minus", "minus subtr less take lose deduct"),
    ("multiply", "times multi produ"),
    ("divide", "divid over split"),
    ("square root", "root"),
    ("cube root", "cube"),
    ("factorial", "facto"),
    ("log base 10", "logar"),
];

fn digit(name: &str) -> Option<&str> {
    let one = name.len() == 1 && name.chars().all(|c| c.is_ascii_digit());
    (one || name == "point").then_some(if one { name } else { "." })
}

fn is_calculator(offer: &[Shown]) -> bool {
    let has = |key: &str| offer.iter().any(|c| c.name() == key);
    has("Equals") && has("Add")
}

fn is_key(name: &str) -> bool {
    let name = name.to_lowercase();
    digit(&name).is_some() || name == "equals" || SIGNS.iter().any(|(sign, _)| *sign == name)
}

static PRESSED: LazyLock<Regex> = LazyLock::new(|| re(r"\d+(?:,\d{3}\b)*(?:\.\d+)?"));

fn numbers_of(ask: &str) -> Vec<String> {
    let numbers = PRESSED.find_iter(ask);
    numbers.map(|m| m.as_str().replace(',', "")).collect()
}

fn is_sum(ask: &str) -> bool {
    let all = words(ask);
    let sign = |w: &String| {
        let stem = cut(w, 5);
        let mut of = SIGNS.iter().flat_map(|(_, of)| of.split(' '));
        of.any(|s| stem.starts_with(s))
    };
    !numbers_of(ask).is_empty() && all.iter().any(sign)
}

/// The last number may be partial; empty after a sign.
fn pressed<'a>(did: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut all = vec![String::new()];
    for step in did {
        let name = step.strip_prefix("clicked AXButton \"").unwrap_or_default();
        let key = name.trim_end_matches('"').to_lowercase();
        match (all.last_mut(), digit(&key)) {
            (Some(last), Some(digit)) => last.push_str(digit),
            (Some(last), None) if !last.is_empty() => all.push(String::new()),
            _ => {}
        }
    }
    all
}

/// (numbers still to press, typed part of the next). `None`: `did` pressed something else.
fn to_press<'a>(ask: &str, did: impl Iterator<Item = &'a String>) -> Option<(Vec<String>, String)> {
    let mut open = numbers_of(ask);
    let mut made = pressed(did);
    let now = made.pop().unwrap_or_default();
    for n in made {
        let at = open.iter().position(|o| *o == n)?;
        open.swap_remove(at);
    }
    Some((open, now))
}

/// The next digit of a number, or an asked sign after a complete one.
fn is_next_key<'a>(ask: &str, name: &str, did: impl Iterator<Item = &'a String>) -> bool {
    let name = name.to_lowercase();
    let Some((open, now)) = to_press(ask, did).filter(|_| is_key(&name)) else {
        return false;
    };
    if let Some(digit) = digit(&name) {
        let next = format!("{now}{digit}");
        return open.iter().any(|n| n.starts_with(&next));
    }
    let complete = open.contains(&now);
    if name == "equals" {
        return open.is_empty() || (complete && open.len() == 1);
    }
    asks_for_sign(ask, &name) && (now.is_empty() || complete)
}

fn asks_for_sign(ask: &str, name: &str) -> bool {
    let of = SIGNS.iter().find(|(sign, _)| *sign == name);
    let of = of.map_or("", |(_, of)| of);
    of.split(' ')
        .any(|s| !s.is_empty() && words(ask).iter().any(|w| w.starts_with(s)))
}

/// A key that spoils the sum. The model was as sure of such a key as of the right one.
fn is_wrong_key<'a>(ask: &str, name: &str, did: impl Iterator<Item = &'a String>) -> bool {
    let name = name.to_lowercase();
    let written = |w: &String| NUMBERS.contains(&w.as_str()) || w == "one";
    if !is_key(&name) || !is_sum(ask) {
        return false;
    }
    if digit(&name).is_none() && name != "equals" && !asks_for_sign(ask, &name) {
        return true;
    }
    if words(ask).iter().any(written) {
        return false;
    }
    let all = numbers_of(ask).len();
    to_press(ask, did).is_some_and(|(open, now)| match digit(&name) {
        Some(digit) => {
            let next = format!("{now}{digit}");
            let begun = open.len() < all;
            let first = begins_with(ask).filter(|_| !begun);
            !open.iter().any(|n| n.starts_with(&next))
                || first.is_some_and(|n| !n.starts_with(&next))
        }
        None => !now.is_empty() && !open.contains(&now),
    })
}

/// First number where order matters ("subtract 50 from 906"); `None` if unclear.
fn begins_with(ask: &str) -> Option<String> {
    let ask = ask.to_lowercase();
    let numbers: Vec<_> = PRESSED.find_iter(&ask).collect();
    let [a, b] = numbers[..] else {
        return None;
    };
    let has = |of: &[&str]| words(&ask).iter().any(|w| of.contains(&w.as_str()));
    let away = has(&["subtract", "minus", "less", "take", "deduct"]);
    let parts = has(&["divide", "divided", "over"]);
    let between = words(&ask[a.end()..b.start()]);
    let from = between
        .iter()
        .any(|w| ["from", "off", "than"].contains(&w.as_str()));
    if (!away && !parts) || between.iter().any(|w| w == "into") {
        return None;
    }
    let first = if away && from { b } else { a };
    Some(first.as_str().replace(',', ""))
}

/// From two on: "one" and "first" say too little.
const NUMBERS: [&str; 39] = [
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
    "twenty",
    "thirty",
    "forty",
    "fifty",
    "sixty",
    "seventy",
    "eighty",
    "ninety",
    "hundred",
    "thousand",
    "million",
    "billion",
    "second",
    "third",
    "fourth",
    "fifth",
    "sixth",
    "seventh",
    "eighth",
    "ninth",
    "tenth",
];

/// `left` does not check this: small numbers are among its common words.
pub fn numbers_used(ask: &str, did: &[String]) -> bool {
    let tokens = |s: &str| -> Vec<String> {
        let s = s.to_lowercase();
        WORD.find_iter(&s).map(|w| w.as_str().to_string()).collect()
    };
    let mut done = tokens(&did.join(" "));
    tokens(ask)
        .iter()
        .filter(|w| w.contains(char::is_numeric) || NUMBERS.contains(&w.as_str()))
        .all(|w| match done.iter().position(|d| d == w) {
            Some(i) => {
                done.swap_remove(i);
                true
            }
            None => false,
        })
}

/// (times Return is asked, any other key asked)
fn keys(ask: &str) -> (usize, bool) {
    let ask = ask.to_lowercase();
    let named: Vec<_> = KEY.captures_iter(&ask).map(|c| c[1].to_string()).collect();
    let returns = named.iter().filter(|k| *k == "enter" || *k == "return");
    let returns = returns.count();
    (returns, returns < named.len() || CHORD.is_match(&ask))
}

/// "the search box" is only a place.
fn searches(ask: &str) -> bool {
    let ask = ask.to_lowercase();
    let found = PARTS.split(&ask).any(|part| {
        let part = words(part);
        let part: Vec<&str> = part
            .iter()
            .map(String::as_str)
            .skip_while(|w| POLITE.contains(w))
            .collect();
        let has = |w: &str| part.contains(&w);
        let verb = |(i, w): (usize, &&str)| {
            let next = part.get(i + 1);
            let place = next.is_some_and(|n| ["box", "field", "bar"].contains(n));
            let noun = i > 0
                && (next.is_none()
                    || ["the", "a", "an", "in", "into", "on", "my", "this"].contains(&part[i - 1]));
            ["search", "find", "lookup"].contains(w) && !place && !noun
        };
        part.iter().enumerate().any(verb) || (has("look") && has("up"))
    });
    found
}

/// (before, after) `text`, lower-cased.
fn around(ask: &str, text: &str) -> Option<(String, String)> {
    let (ask, text) = (ask.to_lowercase(), text.to_lowercase());
    let (before, after) = ask.rsplit_once(&text)?;
    Some((before.to_string(), after.to_string()))
}

/// Why it is not done: a key not pressed, or a search only typed (`text`, by the last step).
pub fn unsent(ask: &str, text: Option<&str>) -> Option<&'static str> {
    if keys(ask) != (0, false) {
        return Some("key");
    }
    let rest = match around(ask, text?) {
        Some((before, after)) => format!("{before} {after}"),
        None => ask.to_string(),
    };
    searches(&rest).then_some("not sent")
}

/// Return asked once after the text, or to send a search.
fn wants_return(ask: &str, text: &str) -> bool {
    match (keys(ask), around(ask, text)) {
        ((0, false), Some((before, after))) => searches(&format!("{before} {after}")),
        ((1, false), Some((_, after))) => keys(&after).0 == 1,
        _ => false,
    }
}

/// "... and open the first result"
fn goes_on(ask: &str, text: &str) -> bool {
    const SENDS: [&str; 9] = [
        "press", "hit", "push", "the", "enter", "return", "key", "search", "it",
    ];
    around(ask, text).is_none_or(|(_, after)| {
        let more = |part: &str| words(part).iter().any(|w| !SENDS.contains(&w.as_str()));
        PARTS.split(&after).skip(1).any(more)
    })
}

fn open(app: &str, ask: &str, did: &[String]) -> Option<&'static str> {
    if !left(app, ask, did).is_empty() {
        Some("left")
    } else {
        (!numbers_used(ask, did)).then_some("number")
    }
}

static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| re(r"\d{1,3}(?:[,'\u{2019}\u{a0}\u{202f}]\d{3}\b)+|\d+"));
static OF_AN_HOUR: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^(?::\d\d|\s*[ap]\.?m\b)"));
static IN_QUOTES: LazyLock<Regex> = LazyLock::new(|| {
    re(r#"["\u{201c}\u{201e}\u{ab}]([^"\u{201c}-\u{201e}\u{ab}\u{bb}]+)["\u{201c}\u{201d}\u{bb}]"#)
});

/// Must show on screen or in a step.
#[derive(Clone, Debug)]
enum Owed {
    Text(String),
    /// An hour also counts by the other clock.
    Number(Vec<u64>),
}

impl Owed {
    /// Quoted texts and numbers.
    fn of(ask: &str) -> Vec<Owed> {
        let texts = IN_QUOTES
            .captures_iter(ask)
            .map(|c| Owed::Text(c[1].trim_matches([' ', '.', ',']).to_lowercase()));
        let numbers = NUMBER.find_iter(ask).filter_map(|m| {
            let n = whole(m.as_str())?;
            // "9:00" may be shown as "9".
            if n == 0 && ask[..m.start()].ends_with(':') {
                return None;
            }
            let hour = n <= 24 && OF_AN_HOUR.is_match(&ask[m.end()..]);
            let other = hour.then_some(if n > 12 { n - 12 } else { (n + 12) % 24 });
            Some(Owed::Number(std::iter::once(n).chain(other).collect()))
        });
        texts.chain(numbers).collect()
    }

    fn is_in(&self, text: &str) -> bool {
        match self {
            Owed::Text(t) => text.to_lowercase().contains(t),
            Owed::Number(any) => NUMBER
                .find_iter(text)
                .filter_map(|m| whole(m.as_str()))
                .any(|n| any.contains(&n)),
        }
    }

    fn is_on(&self, s: &Snapshot) -> bool {
        s.nodes.iter().any(|n| {
            self.is_in(&n.title)
                || self.is_in(&n.desc)
                || n.value.as_deref().is_some_and(|v| self.is_in(v))
        })
    }
}

fn whole(number: &str) -> Option<u64> {
    let digits: String = number.chars().filter(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// "change Tuesday to Thursday": old and new.
static REPLACES: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(change|replace|correct|rename) ([^,;]+?) (?:to|with|by|into) (.+?)(?: (?:and|then|but|everywhere|throughout|please)\b| (?:in|on|at) (?:(?:the|my|this|that|it|all)\b|(?-i:\p{Lu}))|[,;]|[.!?](?:\s|$)|$)",
    )
});
/// Lead words before the old text ("the size"), not part of it.
static OLD_ONE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^(?:(?:.* )?from |(?:(?:the|this|my) )?(?:words?|text|name|title|heading|phrase|line|file|folder|note|document) (?:called |named )?)",
    )
});
/// "all occurrences of": none may be left.
static EVERY_ONE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^(?:all|every|each)(?: of)?(?: the)? (?:(?:occurrences?|instances?) of )?")
});
static NO_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^(?:the|this|that|my|your|our|his|her|its|it|a|an|to|with|by|into)\b")
});

/// Typing both into a find bar is no replacement: the model called it done with nothing changed.
#[derive(Debug, Default)]
struct Swap {
    old: String,
    new: String,
    /// A name may not be on screen.
    name: bool,
    every: bool,
    /// Counts per role before any text was typed.
    was: BTreeMap<String, (usize, usize)>,
}

impl Swap {
    fn of(ask: &str) -> Option<Swap> {
        let c = REPLACES.captures(ask)?;
        let quotes =
            |t: char| " \"'\u{201c}\u{201d}\u{201e}\u{ab}\u{bb}\u{2018}\u{2019}".contains(t);
        let bare = |t: &str| t.trim_matches(quotes).to_lowercase();
        let one = EVERY_ONE.replace(&c[2], "");
        let every = one.len() < c[2].len();
        let old = OLD_ONE.replace(&one, "");
        // "all Tuesdays"
        let all = cut(&c[2], 4).eq_ignore_ascii_case("all ");
        let single = old.strip_suffix('s').filter(|_| all).unwrap_or(&old);
        let swap = Swap {
            old: bare(single),
            new: bare(&c[3]),
            name: c[1].eq_ignore_ascii_case("rename"),
            every,
            was: BTreeMap::new(),
        };
        let text = !NO_TEXT.is_match(&old) && !swap.old.is_empty() && !swap.new.is_empty();
        text.then_some(swap)
    }

    /// (old, new); where one is part of the other it is not counted.
    fn count(&self, text: &str) -> (usize, usize) {
        let text = clean(text).to_lowercase();
        let times = |of: &str, more: &str| {
            let text = if more.contains(of) {
                text.replace(more, " ")
            } else {
                text.clone()
            };
            text.matches(of).count()
        };
        (times(&self.old, &self.new), times(&self.new, &self.old))
    }

    /// Search fields excluded.
    fn shown(&self, nodes: &[Node]) -> BTreeMap<String, (usize, usize)> {
        let searches = |n: &Node| {
            let named = words(&format!("{} {} {}", n.title, n.desc, n.identifier));
            let is = |r: &str| r == "AXSearchField";
            is(&n.role)
                || n.subrole.as_deref().is_some_and(is)
                || (FIELDS.contains(&n.role.as_str())
                    && named
                        .iter()
                        .any(|w| ["find", "search", "replace"].contains(&w.as_str())))
        };
        let mut all = BTreeMap::new();
        for n in nodes.iter().filter(|n| !searches(n)) {
            let value = n.value.as_deref().unwrap_or_default();
            for (old, new) in [value, &n.title, &n.desc].map(|t| self.count(t)) {
                if old + new > 0 {
                    let sum: &mut (usize, usize) = all.entry(n.role.clone()).or_default();
                    *sum = (sum.0 + old, sum.1 + new);
                }
            }
        }
        all
    }

    /// One more new and one less old in the same role.
    fn is_seen(&self, s: &Snapshot) -> bool {
        let now = self.shown(&s.nodes);
        self.was.iter().any(|(role, was)| {
            let now = now.get(role).copied().unwrap_or_default();
            now.0 < was.0 && now.1 > was.1 && (now.0 == 0 || !self.every)
        })
    }

    /// A setting or cell done in one step: a click on the new one ("Arial"), or typing it into a field named
    /// by the old.
    fn is_set<'a>(&self, mut did: impl Iterator<Item = &'a String>) -> bool {
        let (old, new) = (words(&self.old), words(&self.new));
        did.any(|step| match TYPED.captures(step) {
            Some(c) => {
                let field = words(&c[2]);
                clean(&c[1]).to_lowercase() == self.new && old.iter().all(|w| field.contains(w))
            }
            None => {
                let name = words(step.split_once('"').map_or("", |(_, name)| name));
                let asked = |w: &String| new.contains(w) || old.contains(w) || w.len() < 3;
                name.iter().any(|w| new.contains(w) && !old.contains(w)) && name.iter().all(asked)
            }
        })
    }

    fn is_open<'a>(&self, s: &Snapshot, did: impl Iterator<Item = &'a String>) -> bool {
        let known = self.was.values().any(|(old, _)| *old > 0);
        (known || !self.name) && !self.is_seen(s) && !self.is_set(did)
    }
}

/// (text, field name) of a typing step as `said` words it.
static TYPED: LazyLock<Regex> = LazyLock::new(|| re(r#"^typed ['"](.*)['"] into AX\w+ "(.*)"$"#));

pub(super) fn read_menu(
    menu: Option<&mut MenuReader>,
    pid: i32,
    fresh: bool,
) -> Option<Vec<Command>> {
    let began = Instant::now();
    let read = menu?(pid, fresh);
    logfile::line(&format!(
        "[atlas-menu] ms {} fresh {} commands {}",
        began.elapsed().as_millis(),
        u8::from(fresh),
        read.as_ref().map_or(-1, |c| c.len() as i64)
    ));
    read
}

fn moves(k: &KeyCombo) -> bool {
    let more = k.shift || k.ctrl || (k.cmd && k.opt);
    !more && MOVES.contains(&k.key.to_lowercase().as_str())
}

fn selects_all(step: &str) -> bool {
    step.ends_with(" (cmd+a)")
}

#[derive(Clone, Copy)]
enum Cursor {
    Field(NodeId),
    Point(f64, f64),
    Unknown,
}

/// A planner action in training words, or what the next screen must show to word it.
#[derive(Debug)]
enum Told {
    Step(String),
    /// A click or typing at a point with no known control.
    At(f64, f64, Option<String>),
    /// Typed into an unknown field.
    Typed(String),
    No,
}

impl Told {
    /// A focused field may be what the click opened: it was clicked into only if select-all followed (`then`).
    fn words(&self, now: &[Shown], then: Option<&String>) -> Option<String> {
        let field = |c: &&Shown| c.focused && c.is_field();
        match self {
            Told::Step(words) => Some(words.clone()),
            Told::At(x, y, text) => {
                let c = smallest_at(now, *x, *y)?;
                let chosen = c.control.role == "AXRadioButton" && c.value() == "1";
                let shows = match text {
                    Some(text) => field(&c) && c.value().contains(&clean(text)),
                    None => chosen || (field(&c) && then.is_some_and(|t| selects_all(t))),
                };
                shows.then(|| said(c, text.as_deref()))
            }
            Told::Typed(text) => {
                let c = now.iter().find(field)?;
                (c.value() == clean(text)).then(|| said(c, Some(text)))
            }
            Told::No => None,
        }
    }
}

pub(super) const LOADING: &str = "loading";
/// The page may still be the one before the planner's address.
const OLD_PAGE: &str = "old page";
/// The next step waits for an event or a time.
const WAITS: &str = "waits";
/// The planner turn this wait saves takes about as long.
const LOADING_MS: u64 = 2_000;
const LOADING_LOOKS: u32 = 6;
/// ms between looks; with about 15 ms per screen read they add up to `LOADING_MS`.
const LOADING_PAUSES: [u64; LOADING_LOOKS as usize] = [150, 150, 250, 350, 450, 550];
/// After a link click alone: many links open nothing new, and a browser may show the old page without saying so.
const LINK_MS: u64 = 700;

#[derive(Debug)]
struct Wait {
    since: u64,
    looks: u32,
    /// ms.
    pause: u64,
    seen: Vec<Node>,
}

/// An address the planner opened.
#[derive(Debug)]
struct Address {
    before: Option<(i32, u64)>,
    since: Option<u64>,
}

impl Address {
    /// An already open address cannot be told apart, so the wait has an end.
    fn is_there(&mut self, s: &Snapshot) -> bool {
        let since = *self.since.get_or_insert(s.taken_ms);
        let page = s.nodes.iter().find(|n| n.role == "AXWebArea");
        let (pid, id) = (s.app.pid, s.page.map(|p| p.id));
        let another = (self.before.zip(id)).is_some_and(|((p, old), new)| p == pid && old != new);
        page.is_some_and(|n| !n.children.is_empty())
            && (another || s.taken_ms.saturating_sub(since) >= LINK_MS)
    }
}

/// No page, an empty one, or a new progress indicator.
fn no_page_yet(before: &[Node], s: &Snapshot) -> bool {
    let same = |a: &Node, b: &Node| a.role == b.role && a.frame.is_some() && a.frame == b.frame;
    let page = |nodes: &[Node]| {
        let page = nodes.iter().find(|n| n.role == "AXWebArea");
        page.map(|n| n.children.is_empty())
    };
    let gone = page(&s.nodes).unwrap_or(page(before).is_some());
    let progress = |n: &&Node| ["AXProgressIndicator", "AXBusyIndicator"].contains(&&*n.role);
    let new = |n: &Node| !before.iter().any(|b| same(b, n));
    gone || s.nodes.iter().filter(progress).any(new)
}

/// A browser button swapped, as Reload turns into Stop. Frames are ignored: a same-frame rule saw none of 23
/// recorded Safari cases. The button `own` pressed says nothing.
fn turned(before: &[Node], now: &[Node], own: &str) -> bool {
    let (was, is) = (own_buttons(before), own_buttons(now));
    let pressed = own.split('"').nth(1).filter(|name| !name.is_empty());
    let by_step = |b: &Node| {
        let named = |t: &str| pressed.is_some_and(|p| t.to_lowercase().starts_with(p));
        named(&b.title) || named(&b.desc)
    };
    let among = |b: &Node, all: &[&Node]| {
        all.iter()
            .any(|a| (&a.title, &a.desc) == (&b.title, &b.desc))
    };
    if is.iter().any(|b| b.identifier == "ReloadButton") {
        return says_stop(&is) && !says_stop(&was);
    }
    was.iter().any(|b| !among(b, &is) && !by_step(b)) && is.iter().any(|b| !among(b, &was))
}

/// (title, description, contents) of the first web area.
fn page_of(nodes: &[Node]) -> Option<(&str, &str, Vec<&Node>)> {
    let page = nodes.iter().find(|n| n.role == "AXWebArea")?;
    let inside = |n: &&Node| {
        let up = |n: &&Node| n.parent.and_then(|p| nodes.get(p.0 as usize));
        let mut above = std::iter::successors(Some(*n), up).take(nodes.len());
        above.any(|a| a.id == page.id)
    };
    let all = nodes.iter().filter(inside).skip(1).collect();
    Some((&page.title, &page.desc, all))
}

/// Safari's Reload and Stop are one button with one identifier (measured); only the English name tells.
fn says_stop(own: &[&Node]) -> bool {
    let first = |t: &str| words(t).first().is_some_and(|w| w == "stop");
    let reload = own.iter().filter(|b| b.identifier == "ReloadButton");
    reload
        .into_iter()
        .any(|b| first(&b.title) || first(&b.desc))
}

/// Until the new page answers, the old one says it is loaded; only Safari's Stop knows better (measured; Chrome
/// always has Reload). A window without a page may be an empty tab.
fn is_loading(s: &Snapshot) -> bool {
    is_browser(&s.app.bundle_id)
        && (s.page.and_then(|p| p.loaded) == Some(false) || says_stop(&own_buttons(&s.nodes)))
}

/// The browser's own Stop.
fn stops_loading(name: &str, keys: &str) -> bool {
    const OF_PAGE: [&str; 6] = ["loading", "load", "this", "the", "page", "site"];
    let named = words(name);
    let rest = |all: &[String]| all.iter().all(|w| OF_PAGE.contains(&w.as_str()));
    keys == "cmd+."
        || (named.split_first()).is_some_and(|(first, more)| first == "stop" && rest(more))
}

static STOPS_LOADING: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\bstop(?: the| this)?(?: (?:page|site|tab)(?:[.!]?$| (?:from )?(?:re)?loading\b)| (?:re)?loading\b)",
    )
});

/// "Stop" alone may be anything on the page.
fn is_about_loading(ask: &str, name: &str) -> bool {
    let (asked, named) = (words(ask), words(name));
    let again = ["reload", "refresh"];
    let both = |w: &&str| {
        [&asked, &named]
            .iter()
            .all(|all| all.iter().any(|a| a == w))
    };
    again.iter().any(both)
        || (named.first().is_some_and(|w| w == "stop") && STOPS_LOADING.is_match(ask))
}

/// Name and content both differ; either alone may change within one page.
fn page_came(before: &[Node], now: &[Node]) -> bool {
    match (page_of(before), page_of(now)) {
        (Some(a), Some(b)) => (a.0, a.1) != (b.0, b.1) && !same_things(&a.2, &b.2),
        (None, Some(_)) => true,
        (_, None) => false,
    }
}

/// Focus does not count.
fn same_things(a: &[&Node], b: &[&Node]) -> bool {
    let same = |a: &Node, b: &Node| {
        a.frame == b.frame
            && (&a.role, &a.title, &a.desc, &a.value) == (&b.role, &b.title, &b.desc, &b.value)
    };
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
}

/// Outside the page.
fn own_buttons(nodes: &[Node]) -> Vec<&Node> {
    let up = |n: &&Node| n.parent.and_then(|p| nodes.get(p.0 as usize));
    // Bounded, whatever the snapshot says.
    let above = |n| std::iter::successors(Some(n), up).take(nodes.len());
    (nodes.iter())
        .filter(|n| n.role == "AXButton" && !above(n).any(|a| a.role == "AXWebArea"))
        .collect()
}

/// A control in view may be missing.
fn unread(s: &Snapshot) -> bool {
    s.cut && s.view_cut
}

/// Words for what may be out of view; also superlatives and `NUMBERS`.
const BEYOND: [&str; 28] = [
    "all",
    "every",
    "each",
    "everything",
    "everyone",
    "any",
    "none",
    "both",
    "rest",
    "remaining",
    "many",
    "count",
    "first",
    "last",
    "final",
    "top",
    "bottom",
    "end",
    "beginning",
    "whole",
    "entire",
    "everybody",
    "anything",
    "several",
    "few",
    "more",
    "others",
    "middle",
];
/// "the 3rd", but not "3".
static PLACE: LazyLock<Regex> = LazyLock::new(|| re(r"^\d+(?:st|nd|rd|th)$"));

/// Unless a step is called so ("Select all"). "start" is mostly a deed.
fn goes_beyond(ask: &str, did: &[String]) -> bool {
    let ask = &FILE_NAME.replace_all(ask, " ");
    let (_, all) = asked_words(ask);
    let open = |w: &String| !did.contains(w);
    let beyond = |w: &String| {
        BEYOND.contains(&w.as_str()) || NUMBERS.contains(&w.as_str()) || PLACE.is_match(w)
    };
    all.iter().any(|w| beyond(w) && open(w))
        || superlatives(ask).iter().any(open)
        || all.windows(2).any(|w| w == ["the", "start"])
}

fn falls_short(s: &Snapshot, ask: &str, did: &[String]) -> bool {
    unread(s) || (s.cut && goes_beyond(ask, did))
}

/// Plurals without a final "s".
const MANY: [&str; 7] = [
    "them", "these", "those", "people", "children", "men", "women",
];

/// A number or plural no step names: there may be more out of view. Requiring every word would pass only 1 of 12
/// done requests in training; this passes 3 of 5.
fn may_want_more<'a>(ask: &str, steps: impl Iterator<Item = &'a String>) -> bool {
    let done: Vec<String> = steps.flat_map(|d| asked_words(d).1).collect();
    let ask = FILE_NAME.replace_all(ask, " ").replace('\u{2019}', "'");
    words_and_names(&ask).iter().any(|(w, name)| {
        let w = w.split('\'').next().unwrap_or_default().to_string();
        let one = ["ss", "us", "is"].iter().any(|end| w.ends_with(end));
        let many = (w.len() > 3 && w.ends_with('s') && !one) || MANY.contains(&w.as_str());
        ((many && !name) || w.contains(char::is_numeric)) && !done.contains(&w)
    })
}

/// Return or Space may press something unread.
fn hides_a_button(s: &Snapshot) -> bool {
    !s.complete && (s.view_cut || s.focus.is_none())
}

/// A file name and `name` stay in one piece ("privacy and security").
fn parts_of<'a>(ask: &'a str, name: &str) -> Vec<&'a str> {
    let whole = |all: &str, of: &str| -> Vec<_> {
        let found = all.match_indices(of).filter(|_| !of.is_empty());
        found.map(|(at, of)| at..at + of.len()).collect()
    };
    let lower = ask.to_lowercase();
    let mut names = Vec::new();
    // Else byte offsets differ.
    if lower.len() == ask.len() {
        names = whole(&lower, &name.to_lowercase());
        names.extend(FILE_NAME.find_iter(ask).map(|m| m.range()));
    }
    let (mut parts, mut from) = (Vec::new(), 0);
    for m in PARTS.find_iter(&lower).filter(|_| lower.len() == ask.len()) {
        if !names
            .iter()
            .any(|n| n.start <= m.start() && m.end() <= n.end)
        {
            parts.push(&ask[from..m.start()]);
            from = m.end();
        }
    }
    parts.push(&ask[from..]);
    parts
}

/// Positions of the meaningful words not `known`.
fn telling(part: &[String], known: &[String]) -> Vec<usize> {
    let small: Vec<&str> = SMALL.split_whitespace().collect();
    let lists: [&[&str]; 6] = [&small, &FILLER, &CLICK_VERBS, &POLITE, &WRITES, &PUTS];
    let tells = |w: &String| !known.contains(w) && !lists.iter().any(|l| l.contains(&w.as_str()));
    (0..part.len()).filter(|i| tells(&part[*i])).collect()
}

fn says_more(later: &str, now: &str, name: &str) -> bool {
    let (later, now) = (words(later), words(now));
    (words(name).iter())
        .any(|w| later.contains(w) && !now.contains(w) && !FILLER.contains(&w.as_str()))
}

fn everyday(w: &str) -> bool {
    let stem = cut(w, 5);
    COMMON.lines().any(|c| c == stem)
}

/// A step is seldom called by all words of its part ("Crop" for "crop the picture"), but one that tells several
/// apart ("from Anna") must be `known`.
fn is_to_do(part: &[String], known: &[String]) -> bool {
    let left = telling(part, known);
    let begun = left.len() < telling(part, &[]).len();
    !left.is_empty() && (!begun || left.iter().any(|i| !everyday(&part[*i])))
}

/// The current part names `c`, so it is the one even on a partly read screen.
fn plainly_there(c: &Shown, ask: &str, known: &[String], begins: bool, s: &Snapshot) -> bool {
    let name = c.name();
    let now = |part: &&str| {
        let part = words(part);
        let any = part.iter().any(|w| !POLITE.contains(&w.as_str()));
        (any && begins) || is_to_do(&part, known)
    };
    !c.is_field()
        && in_view(s, c.control.node)
        && is_asked_for(ask, &name)
        && (parts_of(ask, &name).into_iter().find(now))
            .is_some_and(|part| is_asked_for(part, &name))
}

/// Whether unknown words say which `name` is meant or what comes first ("find the comment from Anna and reply").
/// One everyday word ("save the picture") does not, unless right before the name ("the home city").
fn tells_apart(ask: &str, name: &str, known: &[String], typed: bool) -> bool {
    let named = words(name);
    if name.contains(char::is_numeric)
        || FILE_NAME.is_match(name)
        || !named.iter().any(|w| !FILLER.contains(&w.as_str()))
    {
        return false;
    }
    let has_it = |part: &Vec<String>| named.iter().all(|w| part.contains(w));
    let parts: Vec<Vec<String>> = parts_of(ask, name).into_iter().map(words).collect();
    let (before, part) = match parts.iter().position(has_it) {
        Some(at) => (&parts[..at], parts[at].clone()),
        None => (&parts[..0], parts.concat()),
    };
    let known = [known, &named].concat();
    let left = telling(&part, &known);
    let which = |i: usize| {
        let mut to = part[..i].iter().rev();
        let to = to.find(|w| !["the", "a", "an", "my"].contains(&w.as_str()));
        part.get(i + 1).is_some_and(|w| named.contains(w))
            || typed && to.is_some_and(|w| ["for", "of"].contains(&w.as_str()))
    };
    let own = match left[..] {
        [] => false,
        [i] => !everyday(&part[i]) || which(i),
        _ => true,
    };
    has_it(&part) && (own || before.iter().any(|part| is_to_do(part, &known)))
}

/// Asking to answer someone, and which mail ("the mail with the invoice").
static REPLY: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:reply|respond|(?:write|get) back)\b( to)?"));
static WITH_THE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i) with (?:the|a|an) "));

/// "Reply" answers the open mail, which may not be the one `ask` means and no step opened.
fn answers_another(ask: &str, name: &str, known: &[String]) -> Option<&'static str> {
    const THE_OPEN_ONE: [&str; 6] = ["this", "it", "all", "everyone", "everybody", "them"];
    if !words(name).iter().any(|w| w == "reply" || w == "respond") {
        return None;
    }
    let to = REPLY.captures(ask)?;
    let after = WITH_THE.replace_all(&ask[to.get(0)?.end()..], " of ");
    let whom = words(parts_of(&after, name)[0]);
    let open = whom
        .first()
        .is_none_or(|w| THE_OPEN_ONE.contains(&w.as_str()));
    let (all, left) = (telling(&whom, &[]).len(), telling(&whom, known).len());
    if to.get(1).is_some() && !open && left > 0 && left == all {
        return Some("whose");
    }
    let before = parts_of(&ask[..to.get(0)?.start()], name);
    let first = before.iter().any(|part| is_to_do(&words(part), known));
    first.then_some("first")
}

/// Say where in existing text the new one goes.
const WHERE_IN_IT: [&str; 15] = [
    "end",
    "start",
    "beginning",
    "top",
    "bottom",
    "first line",
    "last line",
    "before",
    "after",
    "above",
    "below",
    "behind",
    "in front of",
    "next to",
    "append",
];
/// What is there is to stay.
const MORE: [&str; 7] = ["add", "insert", "also", "too", "as well", "another", "more"];

/// Whole words only.
fn says(text: &str, any: &[&str]) -> bool {
    let all = format!(" {} ", words(text).join(" "));
    any.iter().any(|w| all.contains(&format!(" {w} ")))
}

fn number(text: &str) -> Option<f64> {
    let text = text.trim();
    let plain = text
        .chars()
        .all(|c| c.is_ascii_digit() || "+-.".contains(c));
    text.parse().ok().filter(|_| plain)
}

/// `shows` is the digits of `text` as a phone, card, date or amount field formats them.
fn is_written_as(text: &str, shows: &str) -> bool {
    static THOUSANDS: LazyLock<Regex> = LazyLock::new(|| re(r"^\d{1,3}(?:,\d{3})+$"));
    let digit = |c: char| c.is_ascii_digit();
    let grouped = |c: char| digit(c) || c.is_whitespace() || "()-/:".contains(c);
    !text.is_empty()
        && text.chars().all(digit)
        && shows.chars().filter(|c| digit(*c)).eq(text.chars())
        && (THOUSANDS.is_match(shows)
            || (shows.chars().all(grouped) && !shows.starts_with('-') && shows.ends_with(digit)))
}

/// A table cell, or a field in a window with a Name Box.
fn in_grid(s: &Snapshot, n: &Node) -> bool {
    const GRIDS: [&str; 5] = ["AXCell", "AXRow", "AXTable", "AXGrid", "AXOutline"];
    let name_box = |n: &Node| {
        let value = n.value.as_deref().unwrap_or_default();
        (n.role == "AXComboBox" && CELL.is_match(value))
            || n.title.starts_with("Name Box")
            || n.desc.starts_with("Name Box")
    };
    CELL.is_match(&n.title)
        || CELL.is_match(&n.desc)
        || and_above(s, n).any(|a| GRIDS.contains(&a.role.as_str()))
        || s.nodes.iter().any(name_box)
}

fn holds_an_address(s: &Snapshot, n: &Node) -> bool {
    static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i)^(?:https?://)?[\w-]+(?:\.[\w-]+)*\.[a-z]{2,}(?::\d+)?(?:[/?#]\S*)?$")
    });
    let value = n.value.as_deref().unwrap_or_default();
    is_browser(&s.app.bundle_id) && !in_page(s, n) && ADDRESS.is_match(value.trim())
}

#[derive(Debug)]
struct Meant {
    role: String,
    /// (title, description): another field may take this one's place.
    name: (String, String),
    frame: Option<Rect>,
    old: String,
    text: String,
    /// To hold this and no more.
    whole: bool,
    /// May autocomplete.
    completes: bool,
    /// Old content may stay.
    adds: bool,
}

impl Meant {
    /// An empty, hidden or cut-off value tells nothing.
    fn differs(&self, value: &str) -> bool {
        let folded = |t: &str| echo_folded(t).trim().to_lowercase();
        let (shows, old, text) = (folded(value), folded(&self.old), folded(&self.text));
        if shows.chars().all(|c| c == '\u{2022}') || shows.ends_with('\u{2026}') {
            return false;
        }
        if self.whole {
            let as_meant = match number(&text) {
                Some(n) => number(&shows) == Some(n) || is_written_as(&text, &shows),
                None => shows == text,
            };
            return !(as_meant || (self.completes && shows.starts_with(&text)));
        }
        // In a one-line field, old and new text in a row is wrong.
        let beside = !(self.adds || self.role == "AXTextArea" || old.is_empty())
            && (shows == format!("{old}{text}") || shows == format!("{text}{old}"));
        beside || !shows.contains(&text)
    }
}

/// To find a typed field again on a later screen.
#[derive(Debug)]
struct Place {
    role: String,
    /// (title, description)
    name: (String, String),
    frame: Option<Rect>,
}

impl Place {
    fn of(n: &Node) -> Place {
        Place {
            role: n.role.clone(),
            name: (n.title.clone(), n.desc.clone()),
            frame: n.frame,
        }
    }

    /// By place first (some fields are called by what they hold), else by name.
    fn on<'a>(&self, nodes: &'a [Node]) -> Vec<&'a Node> {
        let named = |n: &Node| {
            (&n.title, &n.desc) == (&self.name.0, &self.name.1)
                && !(n.title.is_empty() && n.desc.is_empty())
        };
        let all = || nodes.iter().filter(|n| n.role == self.role);
        let here: Vec<_> = all()
            .filter(|n| self.frame.is_some() && n.frame == self.frame)
            .collect();
        if here.is_empty() {
            all().filter(|n| named(n)).collect()
        } else {
            here
        }
    }

    /// The screen without the field and what lies on it (e.g. its clear button).
    fn beside(&self, nodes: &[Node]) -> Option<Vec<Node>> {
        let field = match self.on(nodes)[..] {
            [field] => field,
            _ => return None,
        };
        let on_it = |n: &Node| {
            n.frame
                .zip(field.frame)
                .is_some_and(|(n, f)| lies_in(&n, &f))
        };
        let outside = |n: &&Node| {
            let up = |n: &&Node| nodes.get(n.parent?.0 as usize);
            let mut chain = std::iter::successors(Some(*n), up).take(nodes.len());
            !on_it(n) && !chain.any(|n| n.id == field.id)
        };
        // The numbers change with what is in the field.
        let looks = |n: &Node| Node {
            id: NodeId(0),
            parent: None,
            children: Vec::new(),
            ..n.clone()
        };
        Some(nodes.iter().filter(outside).map(looks).collect())
    }
}

/// A task done step by step.
#[derive(Debug, Default)]
pub struct Steps {
    /// For the trace, until the port takes it.
    pub(super) offered: RefCell<Option<Offered>>,
    did: Vec<String>,
    /// (role, name) of the controls used.
    used: Vec<(String, String)>,
    /// Text of the last step; `returned`: Return followed it.
    text: Option<String>,
    returned: bool,
    /// `pid` to `before_page`: the screen before the last step.
    pid: i32,
    before: Vec<Node>,
    before_cut: bool,
    before_page: Option<PageState>,
    waits: Option<Wait>,
    address: Option<Address>,
    /// The model is asked with commands and keys.
    keyboard: bool,
    /// Times in a row the last step changed nothing.
    still: usize,
    /// Not yet shown by any screen.
    owed: Vec<Owed>,
    swap: Option<Swap>,
    /// How many of `did` the planner knows of.
    known: usize,
    /// The planner took a step; `theirs`: and had the last word.
    led: bool,
    theirs: bool,
    /// The planner's last turn, until the next screen settles it; `began`: where in `did` it starts.
    batch: Vec<Vec<Told>>,
    began: usize,
    pub(super) pointed: Vec<(usize, AtPoint)>,
    /// The planner's last step was told and seen to work.
    closed: bool,
    /// A step cannot be told, so the model is not asked any more.
    lost: bool,
    /// The model may be asked after such a step, which is a `GAP` in `did`.
    pub(super) gaps: bool,
    /// A `GAP` step not seen to work: nothing after it proves all is done.
    unseen: bool,
    // What the model was trained on.
    pub(super) effects: bool,
    pub(super) menus: bool,
    pub(super) form2: bool,
    pub(super) top: bool,
    own: Option<String>,
    /// Own steps seen to have done something.
    moved: BTreeSet<String>,
    before_focus: Option<NodeId>,
    /// The last of `used` is on a web page.
    on_page: bool,
    meant: Option<Meant>,
    /// The planner's last texts, by their place in `batch`.
    writes: Vec<(usize, String, Option<Place>)>,
    wrote: Vec<String>,
    typed_in: Option<Place>,
    /// The last text changed something beside its field, as with search-as-you-type.
    found_by_typing: bool,
    looking: Option<&'static str>,
    /// One look after each turn that did something.
    may_look: bool,
    /// For the planner, from a turn that was only a look.
    pub(super) notes: Vec<String>,
    /// Not seen to work; `stopped`: did not go out; `partly`: part of its text may have.
    doubt: bool,
    stopped: bool,
    partly: bool,
    /// No step is tried a third time.
    failed: Vec<String>,
    no_menu: bool,
    pub(super) arrived: bool,
}

#[derive(Debug, PartialEq)]
pub enum Next {
    /// The `Cmd` is about `@1`, which for a key is the focused element.
    Do(NodeId, Cmd),
    Done,
    Look(&'static str),
    /// With a code for the log.
    Planner(&'static str),
}

/// For the log: never a name or a word of the user.
pub struct Decision {
    pub pick: String,
    pub p: f64,
    pub next: Next,
    /// How sure it had to be.
    pub sure: f64,
    pub twice: Option<Twice>,
    pub shares: Option<Shares>,
}

/// For the log: only numbers.
pub struct Shares {
    lines: usize,
    later: bool,
    /// Probability of the second best answer and of the planner.
    others: Option<(f64, f64)>,
    /// Summed with the other way to the same thing.
    both: Option<f64>,
}

impl Shares {
    fn of(answer: &Answer, lines: usize, later: bool, both: Option<f64>) -> Shares {
        let best = match answer.pick {
            Pick::Control(i) => i,
            Pick::Done => lines,
            Pick::Planner => lines + 1,
        };
        let rest = answer.all.iter().enumerate().filter(|(i, _)| *i != best);
        let second = rest.map(|(_, p)| *p).reduce(f64::max);
        Shares {
            lines,
            later,
            others: second.zip(answer.all.last().copied()),
            both,
        }
    }
}

impl std::fmt::Display for Shares {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let when = if self.later { "later" } else { "first" };
        write!(f, " lines {} {when}", self.lines)?;
        if let Some((second, zero)) = self.others {
            write!(f, " second {second:.3} zero {zero:.3}")?;
        }
        self.both.map_or(Ok(()), |p| write!(f, " both {p:.3}"))
    }
}

/// The second answer. `None` in it: there was none.
pub struct Twice {
    pub same: Option<bool>,
    pub p: f64,
    pub ms: u128,
}

impl std::fmt::Display for Twice {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let same = match self.same {
            Some(true) => "same",
            Some(false) => "other",
            None => "none",
        };
        write!(f, " twice {same} p2 {:.3} ms2 {}", self.p, self.ms)
    }
}

impl Steps {
    pub fn new(keyboard: bool) -> Steps {
        Steps {
            keyboard,
            ..Steps::default()
        }
    }

    fn most(&self) -> usize {
        if self.keyboard {
            MAX_KEYBOARD_STEPS
        } else {
            MAX_STEPS
        }
    }

    #[cfg(test)]
    pub fn told(&self) -> &[String] {
        &self.did
    }

    pub fn count(&self) -> usize {
        self.did.len()
    }

    /// So the planner neither repeats nor undoes a step.
    pub fn handover(&mut self, req: &PlannerRequest) -> Vec<String> {
        if self.did.len() == self.known {
            return Vec::new();
        }
        let typed = self.did.last().is_some_and(|d| d.starts_with("typed "));
        let unsure = !self.stopped && (self.doubt || self.stuck(&req.snapshot));
        let seen = if self.partly || (typed && unsure) {
            " (the last one may be only partly done: look at the field)"
        } else if unsure {
            " (the last one was not seen to change anything)"
        } else {
            ""
        };
        let new = &self.did[std::mem::replace(&mut self.known, self.did.len())..];
        let mut told = vec![format!(
            "already done for this request: {}{seen}. Go on from there: do not repeat it and do not undo it",
            new.join("; ")
        )];
        if self.lost_by_return(&req.snapshot) {
            // Its own line: a long one is cut off at its end.
            told.push(LOST_SEARCH.to_string());
        }
        told
    }

    /// The model is asked again once the screen changes.
    pub fn yields(&mut self, s: &Snapshot) {
        (self.theirs, self.pid) = (true, s.app.pid);
        (self.may_look, self.began) = (false, self.did.len());
        self.before.clone_from(&s.nodes);
        (self.waits, self.before_page) = (None, s.page);
    }

    pub fn typed(&self) -> &[String] {
        &self.wrote
    }

    pub fn looks(&self) -> bool {
        self.looking.is_some()
    }

    pub fn no_look(&mut self) {
        self.may_look = false;
    }

    /// Words the planner's `cmds` as steps. One without words loses the thread (unless `gaps`): with a step
    /// missing the model was sure of a wrong one in 317 of 1000 questions. Pixels are screen points here.
    pub fn follow(
        &mut self,
        ask: &str,
        s: &Snapshot,
        cmds: &[Cmd],
        at: impl Fn(&Target) -> Option<NodeId>,
        menu: Option<&mut MenuReader>,
    ) {
        if !self.keyboard || self.lost || cmds.is_empty() {
            return;
        }
        let ask = strip_address(ask).trim();
        self.yields(s);
        (self.led, self.may_look, self.text) = (true, true, None);
        self.writes.clear();
        self.batch = self.tell(ask, s, cmds, at, menu);
        if cmds.iter().any(|c| matches!(c, Cmd::OpenUrl(_))) {
            let page = s.page.filter(|_| is_browser(&s.app.bundle_id));
            self.address = Some(Address {
                before: page.map(|p| (s.app.pid, p.id)),
                since: None,
            });
        }
        let known = |t: &Told| match t {
            Told::Step(words) => Some(words.clone()),
            _ => None,
        };
        let steps: Option<Vec<_>> = self.batch.iter().flatten().map(known).collect();
        self.did.extend(steps.unwrap_or_default());
        // The planner knows its own steps, told or not.
        self.known = self.did.len();
    }

    /// Commands that did not go out are no steps; one without words yet is told by what `s` shows.
    pub fn settle(&mut self, t: &TurnInfo, s: &Snapshot) {
        if self.batch.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.batch);
        let sent = if t.halted {
            self.text = None;
            t.sent.clone()
        } else {
            Some(vec![true; batch.len()])
        };
        self.did.truncate(self.began);
        // It still counts as a try (`in_vain`).
        let refused = sent.as_ref().and_then(|sent| batch.get(sent.len()));
        for told in refused.into_iter().flatten() {
            if let Told::Step(words) = told {
                self.failed.push(words.clone());
            }
        }
        let out = |i: usize| sent.as_ref().is_none_or(|sent| i < sent.len());
        let wrote = std::mem::take(&mut self.writes).into_iter();
        for (_, text, place) in wrote.filter(|(i, ..)| out(*i)) {
            self.wrote.push(text);
            self.typed_in = place;
        }
        // A partly sent text cannot be told.
        let steps = match &sent {
            Some(sent) => self.words(&batch, sent, s),
            None => self.gaps.then(|| vec![GAP.to_string()]),
        };
        let gap = steps.iter().flatten().any(|w| w == GAP);
        match steps {
            Some(steps) => self.did.extend(steps),
            None => self.lost = true,
        }
        self.known = self.did.len();
        let seen = !t.halted && !t.unverified;
        self.unseen |= gap && !seen;
        let told = batch.last().is_some_and(|last| !last.is_empty()) && !gap && !self.lost;
        self.closed = told && seen && !self.unseen;
    }

    /// A click or text not seen to work may have gone elsewhere. `None`: the thread is lost.
    fn words(&self, batch: &[Vec<Told>], sent: &[bool], s: &Snapshot) -> Option<Vec<String>> {
        let now = one_search_field(controls(s));
        // Whether something other than this click may have changed `s`.
        let mut left = s.app.pid != self.pid;
        let mut steps: Vec<String> = Vec::new();
        for (i, (told, seen)) in batch.iter().zip(sent).enumerate().rev() {
            left |= told.is_empty();
            for told in told.iter().rev() {
                let known = matches!(told, Told::Step(_));
                let key = |w: &String| w.starts_with("used ") || w.starts_with("pressed ");
                let words = told.words(&now, steps.last());
                let Some(words) = words.filter(|w| (known || !left) && (*seen || key(w))) else {
                    logfile::line(&format!(
                        "[atlas-step] lost at command {} of {}",
                        i + 1,
                        batch.len()
                    ));
                    if !self.gaps {
                        return None;
                    }
                    left = true;
                    steps.push(GAP.to_string());
                    continue;
                };
                left |= !words.starts_with("typed ") && !selects_all(&words);
                steps.push(words);
            }
        }
        steps.reverse();
        Some(steps)
    }

    /// The planner wanted more than what it did.
    pub fn not_over(&mut self) {
        self.closed = false;
    }

    fn tell(
        &mut self,
        ask: &str,
        s: &Snapshot,
        cmds: &[Cmd],
        at: impl Fn(&Target) -> Option<NodeId>,
        mut menu: Option<&mut MenuReader>,
    ) -> Vec<Vec<Told>> {
        let nodes = with_values_on_one_line(&s.nodes);
        let shown = named(controls(s), &nodes);
        let find = |id: NodeId| shown.iter().find(|c| c.control.node.id == id);
        let key = |name: &str| Command {
            menu: String::new(),
            name: name.to_string(),
            shortcut: name.to_lowercase(),
            enabled: true,
            path: Vec::new(),
        };
        let mut cursor = s.focus.map_or(Cursor::Unknown, Cursor::Field);
        let mut commands = |pid| read_menu(menu.as_deref_mut(), pid, false).unwrap_or_default();
        // For `said_key`.
        let mut last: Vec<String> = self.did.last().cloned().into_iter().collect();
        let mut out = Vec::new();
        let pointed = std::mem::take(&mut self.pointed);
        for (i, cmd) in cmds.iter().enumerate() {
            if let Cmd::Set(_, t) | Cmd::Replace(_, t) | Cmd::Type(_, t) = cmd {
                // Clearing a field writes nothing.
                if !t.trim().is_empty() {
                    let field = match (cmd, cursor) {
                        (Cmd::Set(r, _) | Cmd::Replace(r, _) | Cmd::Type(Some(r), _), _) => {
                            at(&Target::Ref(*r))
                        }
                        (_, Cursor::Field(id)) => Some(id),
                        _ => None,
                    };
                    let place = field.and_then(|id| s.nodes.get(id.0 as usize));
                    self.writes
                        .push((out.len(), t.clone(), place.map(Place::of)));
                }
            }
            let left = |button: &MouseButton| *button == MouseButton::Left;
            let in_text = match cursor {
                // In message apps an arrow may recall a sent message.
                Cursor::Field(id) if !is_message_app(&s.app) => {
                    find(id).is_some_and(|c| c.control.role == "AXTextArea")
                }
                _ => false,
            };
            let (target, text, twice) = match cmd {
                Cmd::Click(r) | Cmd::Focus(r) => (Target::Ref(*r), None, false),
                Cmd::DoubleClick(r) => (Target::Ref(*r), None, true),
                Cmd::ClickPx {
                    x,
                    y,
                    button,
                    count: count @ 1..=2,
                } if left(button) => (Target::Px(*x, *y), None, *count == 2),
                Cmd::Set(r, t) | Cmd::Replace(r, t) | Cmd::Type(Some(r), t) => {
                    (Target::Ref(*r), Some(t), false)
                }
                Cmd::Type(None, t) => {
                    let known = match cursor {
                        Cursor::Field(id) => find(id).filter(|c| c.is_field()),
                        _ => None,
                    };
                    let told = match (known, cursor) {
                        (Some(c), _) => Told::Step(said(c, Some(t))),
                        (None, Cursor::Point(x, y)) => Told::At(x, y, Some(t.clone())),
                        (None, _) => Told::Typed(t.clone()),
                    };
                    out.push(vec![told]);
                    self.text = Some(t.clone());
                    last = vec!["typed ".to_string()];
                    continue;
                }
                // The question never shows where in a text the cursor is, and has no letter for such a key.
                Cmd::Key(k) if in_text && moves(k) => {
                    out.push(Vec::new());
                    continue;
                }
                Cmd::KeyTimes(k, n) if in_text && moves(k) => {
                    out.extend((0..*n).map(|_| Vec::new()));
                    continue;
                }
                Cmd::Key(pressed) => {
                    let held = pressed.cmd || pressed.ctrl || pressed.shift || pressed.opt;
                    let known = match (pressed.key.to_lowercase().as_str(), held) {
                        ("return" | "enter", false) => Some(key("Return")),
                        ("escape" | "esc", false) => Some(key("Escape")),
                        _ => commands(s.app.pid)
                            .into_iter()
                            .find(|c| combo(&c.shortcut).as_ref() == Some(pressed)),
                    };
                    let words = known.map(|c| said_key(&c, ask, &last));
                    last = words.iter().cloned().collect();
                    out.push(vec![words.map_or(Told::No, Told::Step)]);
                    // Only cmd+a surely leaves the cursor where it is.
                    if combo("cmd+a").as_ref() != Some(pressed) {
                        cursor = Cursor::Unknown;
                    }
                    continue;
                }
                Cmd::Menu(names) => {
                    let name = names.last().map(|n| clean(n)).unwrap_or_default();
                    let found = commands(s.app.pid)
                        .into_iter()
                        .find(|c| !c.shortcut.is_empty() && plain(&clean(&c.name)) == plain(&name));
                    let words = match found {
                        Some(c) => said_key(&c, ask, &last),
                        None => format!("clicked AXMenuItem \"{}\"", cut(&name, 40)),
                    };
                    last = vec![words.clone()];
                    out.push(vec![Told::Step(words)]);
                    cursor = Cursor::Unknown;
                    continue;
                }
                // Their effect is visible on the screen.
                Cmd::Open(_) | Cmd::Spotlight(_) | Cmd::OpenUrl(_) => {
                    out.push(Vec::new());
                    cursor = Cursor::Unknown;
                    continue;
                }
                Cmd::Scroll { .. } | Cmd::ScrollPx { .. } | Cmd::Hover(_) | Cmd::Screenshot(_) => {
                    out.push(Vec::new());
                    continue;
                }
                // One step, and a place for each press (`TurnInfo::sent`).
                Cmd::KeyTimes(_, n) => {
                    out.push(vec![Told::No]);
                    out.extend((1..*n).map(|_| Vec::new()));
                    cursor = Cursor::Unknown;
                    continue;
                }
                _ => {
                    out.push(vec![Told::No]);
                    // After a gap the next text may go anywhere.
                    cursor = Cursor::Unknown;
                    continue;
                }
            };
            let id = at(&target);
            let beside = id.and_then(|id| beside(id, &shown, s));
            let mut told = Vec::new();
            match (id.and_then(find).or(beside.as_ref()), &target) {
                (Some(c), _) if text.is_none() || c.is_field() => {
                    told.push(Told::Step(said(c, text.map(String::as_str))));
                    // The recordings open a file with a click and this.
                    if twice && s.app.bundle_id == "com.apple.finder" {
                        told.push(Told::Step("used \"Open\" (cmd+o)".to_string()));
                    }
                    cursor = if c.is_field() {
                        Cursor::Field(c.control.node.id)
                    } else {
                        Cursor::Unknown
                    };
                }
                (None, Target::Px(x, y)) if id.is_none() && !twice => {
                    let hit = pointed.iter().find(|(at, _)| *at == i);
                    told.push(match hit.and_then(|(_, p)| said_at(p, *x, *y, &shown, s)) {
                        Some(words) => Told::Step(words),
                        None if unread(s) => Told::At(*x, *y, None),
                        // On a fully read screen nothing is there.
                        None => Told::No,
                    });
                    cursor = Cursor::Point(*x, *y);
                }
                _ => told.push(Told::No),
            }
            out.push(told);
            last.clear();
            if let Some(t) = text {
                self.text = Some(t.clone());
                last.push("typed ".to_string());
            }
        }
        out
    }

    fn stuck(&self, s: &Snapshot) -> bool {
        !self.did.is_empty() && self.before == s.nodes
    }

    /// Also for a cut screen not seen to change: time cuts it off elsewhere each time.
    fn may_be_stuck(&self, s: &Snapshot, unverified: bool) -> bool {
        self.stuck(s) || (s.cut && unverified && !self.did.is_empty())
    }

    /// A look (`looked`) leaves it as it was.
    fn receipt(&mut self, t: &TurnInfo, looked: bool) {
        if looked {
            return;
        }
        (self.doubt, self.stopped, self.partly) = (t.unverified, false, false);
        if !t.halted || self.theirs || self.did.is_empty() {
            return;
        }
        self.stopped = true;
        let typed = self.did.last().is_some_and(|d| d.starts_with("typed "));
        // Part of a text may be in the field.
        if typed && (!self.keyboard || t.sent.as_ref().is_none_or(|sent| !sent.is_empty())) {
            self.partly = true;
            return;
        }
        self.failed.extend(self.did.pop());
        if self.text.take().is_some() {
            self.wrote.pop();
            self.typed_in = None;
        }
    }

    /// Twice.
    fn in_vain(&self, step: Option<&String>) -> bool {
        self.failed.iter().filter(|f| Some(*f) == step).count() > 1
    }

    /// Whether one more look may remove `why` the model would not be asked.
    fn looks_again(&self, why: &str, t: &TurnInfo) -> bool {
        self.may_look
            && match why {
                "halted" if self.theirs => t.sent.is_some(),
                // Nothing went out, for the first time.
                "halted" => {
                    t.sent.as_ref().is_some_and(Vec::is_empty) && !self.in_vain(self.failed.last())
                }
                "unverified" => true,
                "unchanged" => self.theirs && self.still < MAX_STILL,
                _ => false,
            }
    }

    /// More fields show the last text than before.
    fn text_shows(&self, s: &Snapshot) -> bool {
        let text = self.text.as_deref().map(clean).unwrap_or_default();
        let shows = |n: &&Node| {
            let value = n.value.as_deref().map(clean).unwrap_or_default();
            FIELDS.contains(&n.role.as_str()) && value.contains(&text)
        };
        let count = |nodes: &[Node]| nodes.iter().filter(shows).count();
        !text.is_empty() && count(&s.nodes) > count(&self.before)
    }

    /// Why the model is not even asked.
    fn stops(
        &self,
        req: &PlannerRequest,
        muted: Option<&Muted>,
        looked: bool,
    ) -> Option<&'static str> {
        let (t, s) = (&req.turn, &req.snapshot);
        let going = !self.did.is_empty();
        let old = !self.keyboard;
        // Copy, Save and Rotate Right show nothing, so with commands only repeated no-effect steps stop.
        let still = if old { 1 } else { MAX_STILL };
        let nothing_new = !looked || self.did.len() == self.began;
        // See `may_be_stuck`.
        let same = self.before == s.nodes || (s.cut && t.unverified);
        let seen = self.theirs && same && nothing_new;
        let unverified =
            self.doubt && (old || self.text.is_some()) && !(looked && self.text_shows(s));
        [
            ("lost", self.lost),
            ("halted", (going || self.theirs || self.stopped) && t.halted),
            ("unverified", going && unverified),
            ("app", going && !self.theirs && s.app.pid != self.pid),
            ("unchanged", self.still >= still || seen),
            // A Finder click only selects; with commands that is a normal step.
            ("finder", old && s.app.bundle_id == "com.apple.finder"),
            ("own", s.app.pid == std::process::id() as i32),
            // After Return nothing is left to choose. The 30-step model was trained on cut screens.
            (
                "incomplete",
                old && !self.returned
                    && ((!s.complete && s.view_cut)
                        || falls_short(s, strip_address(&req.msg), &[])),
            ),
        ]
        .into_iter()
        .find_map(|(why, is)| is.then_some(why))
        .or_else(|| match muted {
            Some(m) => m.words.is_none().then_some(m.why),
            None if old => unfit(strip_address(&req.msg).trim()),
            None => None,
        })
    }

    /// The model neither watches nor waits, so it gets only the steps before one that does.
    fn own_part<'a>(&self, whole: &'a str) -> &'a str {
        let sum = self.keyboard && muted(whole).is_some_and(|m| m.sum);
        if sum {
            whole
        } else {
            at_once(whole)
        }
    }

    /// Taken only when the model is at least `sure`. A page still loading is looked at again first.
    pub fn next(
        &mut self,
        req: &PlannerRequest,
        hand: &mut FastHand,
        menu: Option<&mut MenuReader>,
        sure: f64,
        cancel: &AtomicBool,
    ) -> Decision {
        let mut d = self.on_screen(req, hand, menu, sure, cancel);
        let whole = strip_address(&req.msg).trim();
        if d.next == Next::Done && self.own_part(whole) != whole {
            d.next = Next::Planner(WAITS);
        }
        if d.next == Next::Planner(OLD_PAGE) && self.waits_for_address(&req.turn, &req.snapshot) {
            self.looking = Some(LOADING);
            d.next = Next::Look(LOADING);
        }
        if d.next == Next::Planner("incomplete") {
            d.next = if self.waits_for_page(&req.turn, &req.snapshot) {
                self.looking = Some(LOADING);
                Next::Look(LOADING)
            } else {
                self.waits = None;
                Next::Planner("incomplete")
            };
        }
        d
    }

    fn may_open_a_page(&self, t: &TurnInfo, s: &Snapshot) -> bool {
        // A planner step may have no words and its turn may have been on another app.
        let typed = self.did.last().map(|d| d.starts_with("typed "));
        let pressed = typed.map_or(self.theirs, |typed| !typed);
        let here = !self.theirs || self.pid == s.app.pid;
        pressed && here && !(self.stopped || t.halted) && is_browser(&s.app.bundle_id)
    }

    fn clicked_link(&self) -> bool {
        let link = |d: &String| d.starts_with("clicked AXLink ");
        self.did.last().is_some_and(link) && (!self.theirs || self.did.len() > self.began)
    }

    fn page_came(&self, s: &Snapshot) -> bool {
        self.other_document(s) || page_came(&self.before, &s.nodes)
    }

    /// Though it may look the same.
    fn other_document(&self, s: &Snapshot) -> bool {
        (self.before_page.zip(s.page)).is_some_and(|(a, b)| a.id != b.id)
    }

    /// ms to wait, if something says the page still loads.
    fn page_loads(&self, s: &Snapshot) -> Option<u64> {
        if no_page_yet(&self.before, s) {
            return Some(LOADING_MS);
        }
        let unloaded = |p: Option<PageState>| p.and_then(|p| p.loaded) == Some(false);
        let came = self.page_came(s);
        // A browser goes on loading things nobody waits for.
        if came && s.page.is_some_and(|p| p.loaded.is_some()) {
            return unloaded(s.page).then_some(LOADING_MS);
        }
        let own = self.did.last().map(|d| d.to_lowercase());
        let turned = turned(&self.before, &s.nodes, &own.unwrap_or_default());
        if came {
            let stands = self.waits.as_ref().is_some_and(|w| w.seen == s.nodes);
            return (turned && !stands).then_some(LOADING_MS);
        }
        // A page that never was loaded is no new page for that.
        let all_along = unloaded(self.before_page) && unloaded(s.page);
        if turned || (unloaded(s.page) && !all_along) {
            return Some(LOADING_MS);
        }
        let as_before = || {
            let pages = page_of(&self.before).zip(page_of(&s.nodes));
            pages.is_some_and(|(a, b)| (a.0, a.1) == (b.0, b.1) && same_things(&a.2, &b.2))
        };
        (self.clicked_link() && as_before()).then_some(LINK_MS)
    }

    fn waits_for_page(&mut self, t: &TurnInfo, s: &Snapshot) -> bool {
        // Looks count against the task's turns.
        if !self.may_open_a_page(t, s) || t.index + LOADING_LOOKS >= MAX_PLANNER_TURNS {
            return false;
        }
        // A long page is always cut off; one read whole before the press is busy only while looks differ.
        let moves = !self.theirs
            && !self.before_cut
            && self.waits.as_ref().is_none_or(|w| w.seen != s.nodes);
        let most = match self.page_loads(s) {
            Some(ms) => ms,
            None if moves => LOADING_MS,
            None => return false,
        };
        self.looks_on(s, s.taken_ms, most)
    }

    /// For an address the planner opened, whatever app was in front.
    fn waits_for_address(&mut self, t: &TurnInfo, s: &Snapshot) -> bool {
        let page = |n: &Node| n.role == "AXWebArea" && !n.children.is_empty();
        let since = self.address.as_ref().and_then(|a| a.since);
        let there = s.nodes.iter().any(page) && t.index + LOADING_LOOKS < MAX_PLANNER_TURNS;
        since.is_some_and(|since| there && self.looks_on(s, since, LINK_MS))
    }

    fn looks_on(&mut self, s: &Snapshot, since: u64, most: u64) -> bool {
        let wait = self.waits.get_or_insert(Wait {
            since,
            looks: 0,
            pause: 0,
            seen: Vec::new(),
        });
        wait.looks += 1;
        wait.seen.clone_from(&s.nodes);
        let left = most.saturating_sub(s.taken_ms.saturating_sub(wait.since));
        let pause = LOADING_PAUSES.get(wait.looks as usize - 1);
        wait.pause = pause.map_or(0, |ms| left.min(*ms));
        wait.pause > 0
    }

    pub fn loading_pause(&self) -> Duration {
        Duration::from_millis(self.waits.as_ref().map_or(0, |w| w.pause))
    }

    /// `next`, from this screen alone.
    fn on_screen(
        &mut self,
        req: &PlannerRequest,
        hand: &mut FastHand,
        menu: Option<&mut MenuReader>,
        sure: f64,
        cancel: &AtomicBool,
    ) -> Decision {
        let decide = |pick: &str, p: f64, next: Next| Decision {
            pick: pick.to_string(),
            p,
            next,
            sure,
            twice: None,
            shares: None,
        };
        let (s, whole) = (&req.snapshot, strip_address(&req.msg).trim());
        let ask = self.own_part(whole);
        let waits = ask.len() < whole.len();
        let begins = self.keyboard && self.did.is_empty();
        if begins {
            self.owed = Owed::of(ask);
            self.swap = self.swap.take().or_else(|| Swap::of(ask));
        }
        if let Some(swap) = self.swap.as_mut().filter(|_| self.wrote.is_empty()) {
            let now = swap.shown(&s.nodes);
            if now.values().any(|(old, _)| *old > 0) {
                swap.was = now;
            }
        }
        // A later step may close what shows it.
        let typed = !self.wrote.is_empty();
        self.swap.take_if(|swap| typed && swap.is_seen(s));
        let again = matches!(self.did.as_slice(), [.., a, b] if a == b);
        let looked = self.looking.take().is_some();
        self.still = match (self.may_be_stuck(s, req.turn.unverified), again) {
            _ if looked => self.still,
            (false, _) => 0,
            (true, false) => 1,
            (true, true) => self.still + 1,
        };
        self.receipt(&req.turn, looked);
        let changed = self.before != s.nodes || self.before_focus != s.focus;
        // Only for an own press that went out is the effect known.
        let told = !(self.theirs || self.stopped || req.turn.halted || s.cut);
        if let Some(own) = self.own.as_ref().filter(|_| told) {
            if changed {
                self.moved.insert(own.clone());
            } else {
                self.moved.remove(own);
            }
        }
        // "click Reply" writes nothing.
        let muted = Some(whole)
            .filter(|_| self.keyboard)
            .and_then(muted)
            .filter(|m| m.why != "knowledge" || !one_click(&req.msg));
        // Once the planner has begun, such a request stays its.
        if ask.is_empty() || (waits && self.theirs) {
            return decide("-", 0.0, Next::Planner(WAITS));
        }
        if let Some(why) = self.stops(req, muted.as_ref(), looked) {
            // A new look would change nothing.
            let always = muted.as_ref().is_some_and(|m| m.words.is_none());
            if !self.keyboard || always || !self.looks_again(why, &req.turn) {
                return decide("-", 0.0, Next::Planner(why));
            }
            (self.looking, self.may_look) = (Some(why), false);
            return decide("-", 0.0, Next::Look(why));
        }
        // An app just brought to front may have nothing to read yet.
        let empty = self.keyboard && self.arrived && s.nodes.is_empty();
        if empty && !looked && req.turn.index + 1 < MAX_PLANNER_TURNS {
            (self.looking, self.may_look) = (Some("empty"), false);
            return decide("-", 0.0, Next::Look("empty"));
        }
        if self.mistyped(s, &req.turn) {
            if self.may_look && !looked {
                (self.looking, self.may_look) = (Some("typed"), false);
                return decide("-", 0.0, Next::Look("typed"));
            }
            (self.meant, self.partly) = (None, true);
            return decide("-", 0.0, Next::Planner("typed otherwise"));
        }
        self.meant = None;
        if self.no_effect(s, &req.turn) {
            if self.may_look && !looked {
                (self.looking, self.may_look) = (Some("unchanged"), false);
                return decide("-", 0.0, Next::Look("unchanged"));
            }
            let second = self.did.iter().rev().nth(1);
            let second = second.is_some_and(|d| d.ends_with(NO_EFFECT));
            if let Some(last) = self.did.last_mut() {
                last.push_str(NO_EFFECT);
            }
            if second {
                return decide("-", 0.0, Next::Planner("unchanged"));
            }
        }
        if !begins {
            self.owed.retain(|o| !o.is_on(s));
        }
        // A fully read screen may still be the old page: nothing is pressed there again.
        let shown = s.nodes.iter().any(|n| n.role == "AXWebArea");
        let browser = is_browser(&s.app.bundle_id);
        self.address.take_if(|a| browser && a.is_there(s));
        let page = self.waits.is_some() || self.clicked_link() || shown;
        if page && self.may_open_a_page(&req.turn, s) && self.page_loads(s).is_some() {
            // Some pages load for 10 s or more: enough of it may be there.
            let unloaded = s.page.and_then(|p| p.loaded) == Some(false);
            let there = unloaded && self.page_came(s) && !no_page_yet(&self.before, s);
            if there && self.waits_for_page(&req.turn, s) {
                self.looking = Some(LOADING);
                return decide("-", 0.0, Next::Look(LOADING));
            }
            if !there {
                return decide("-", 0.0, Next::Planner("incomplete"));
            }
        }
        let says_so = is_loading(s);
        let loads = says_so || (browser && self.address.is_some());
        let not_yet = if loads && !says_so {
            OLD_PAGE
        } else {
            "incomplete"
        };
        if self.returned && loads {
            return decide("-", 0.0, Next::Planner("incomplete"));
        }
        if self.returned {
            // The model never saw such a step.
            let more = goes_on(ask, self.text.as_deref().unwrap_or_default()).then_some("more");
            let why = open(&s.app.name, ask, &self.did).or(more);
            return decide("-", 0.0, why.map_or(Next::Done, Next::Planner));
        }
        let (app, nodes);
        // Menu commands fill the letters left.
        let mut bar = Vec::new();
        let (offer, mut keyboard) = if self.keyboard {
            app = app_name(&s.app);
            nodes = with_values_on_one_line(&s.nodes);
            let (fresh, no_menu) = (self.did.is_empty(), &mut self.no_menu);
            let read = || {
                let mut menu = menu?;
                let mut all = read_menu(Some(&mut menu), s.app.pid, fresh);
                // A just launched app may answer a moment later.
                if all.is_none() && !*no_menu && pause(cancel, THEN_PAUSE) {
                    all = read_menu(Some(&mut menu), s.app.pid, true);
                }
                *no_menu = all.is_none();
                bar = all.clone().unwrap_or_default();
                all
            };
            let Some(offered) = choices(controls(s), &nodes, ask, read) else {
                return decide("-", 0.0, Next::Planner("menu"));
            };
            offered
        } else {
            app = &s.app.name;
            (offered(controls(s)), Vec::new())
        };
        let room = IDS.len() - keyboard.len();
        let offer = chosen_first(offer, room, ask, self.did.last(), s);
        let left = IDS.len().saturating_sub(offer.len() + keyboard.len());
        let mut filled = fill(&mut keyboard, bar.clone(), ask, left);
        if self.menus {
            filled += by_path(&mut keyboard, bar, ask, left - filled);
        }
        let shown = lettered(&offer, &keyboard);
        // Open muted words: only a name with all of them may be next.
        let did: Vec<String> = self.told_steps().flat_map(|d| words(d)).collect();
        let open_words = muted.as_ref().and_then(|m| {
            let mut open = m.words.clone()?;
            open.retain(|w| !all_in(w, &did));
            (!open.is_empty()).then_some((m.why, open))
        });
        let known = [&*did, &words(app)].concat();
        let sum = muted.as_ref().is_some_and(|m| m.sum) && is_calculator(&offer);
        let fits = |name: &str| {
            let open = open_words.as_ref();
            open.is_none_or(|(_, open)| {
                (sum && is_next_key(ask, name, self.told_steps())) || answers_to(name, open, ask)
            })
        };
        let name_of = |i: usize| match i.checked_sub(shown) {
            Some(i) => keyboard[i].name.clone(),
            None => offer[i].name(),
        };
        if let Some((why, _)) = &open_words {
            let mut names = (offer[..shown].iter().filter(|c| !c.is_field()))
                .map(Shown::name)
                .chain(keyboard.iter().map(|c| c.name.clone()));
            let another = |n: &str| answers_another(ask, n, &known) == Some("whose");
            if !names.any(|n| fits(&n) && !another(&n)) {
                return decide("-", 0.0, Next::Planner(why));
            }
        }
        // With a free letter, unread controls would change the question. A full one is taken to be the same for a
        // pick, not for a done: an unread control the request names could get a letter.
        let unfilled = shown + keyboard.len() - filled;
        let full = !self.led && !self.did.is_empty() && unfilled == IDS.len();
        let plain = |c: &Shown| plainly_there(c, ask, &known, did.is_empty(), s);
        let short = falls_short(s, ask, &did);
        if self.keyboard && short && !full && !offer[..shown].iter().any(plain) {
            return decide("-", 0.0, Next::Planner("incomplete"));
        }
        let text = (s.focus.filter(|_| !s.secure_focus))
            .and_then(|id| s.nodes.get(id.0 as usize))
            .filter(|n| FIELDS.contains(&n.role.as_str()) && may_be_told(&offer[..shown]));
        let selection = text.and_then(|n| {
            hand.selected(&Spot {
                pid: s.app.pid,
                role: n.role.clone(),
                frame: n.frame,
            })
        });
        let selected = selection.as_ref().map_or(String::new(), Selection::line);
        let form = Form {
            form2: self.form2,
            top: self.top,
            selected: &selected,
        };
        let asked = question_in(form, app, &offer, &keyboard, ask, &self.did);
        if hand.traced.is_some() {
            let mut offered = Offered::of(s.id, &offer, shown, &keyboard);
            offered.selection = selection;
            self.offered.replace(Some(offered));
        }
        let lines = shown + keyboard.len();
        let Some(answer) = hand.step(&asked, lines, cancel) else {
            return decide("-", 0.0, Next::Planner("no answer"));
        };
        let (pick, p) = (answer.pick, answer.p);
        // Second answer for a pick the request does not name.
        let order = other_order(&offer[..shown], keyboard.len());
        let ask_again = |i: usize, hand: &mut FastHand| {
            if !(ASK_TWICE && self.keyboard) || is_named(ask, &name_of(i)) {
                return None;
            }
            let began = Instant::now();
            let (controls, commands) = order.split_at(shown);
            let turned = controls.iter().map(|&of| &offer[of]);
            let turned: Vec<Shown> = turned.chain(&offer[shown..]).cloned().collect();
            let keys: Vec<Command> = commands
                .iter()
                .map(|of| keyboard[of - shown].clone())
                .collect();
            let second = question_in(form, app, &turned, &keys, ask, &self.did);
            if second == asked {
                return None;
            }
            let answer = hand.step(&second, lines, cancel);
            let place = order.iter().position(|&of| of == i);
            Some(Twice {
                same: answer
                    .as_ref()
                    .map(|a| place.map(Pick::Control) == Some(a.pick) && a.p >= SURE_AGAIN),
                p: answer.map_or(0.0, |a| a.p),
                ms: began.elapsed().as_millis(),
            })
        };
        let mut twice = None;
        let letter = match pick {
            Pick::Control(i) => &IDS[i..=i],
            Pick::Done => "1",
            Pick::Planner => "0",
        };
        // Not over while text may need a Return or something open an answer.
        let ends = self.closed
            && !self.text_waits(s)
            && !s.nodes.iter().any(|n| is_dialog(n) || n.role == "AXMenu");
        // The model splits its certainty between a button and a command of one name.
        let both = match pick {
            Pick::Control(i) if self.keyboard && !s.cut && !s.view_cut => {
                same_thing(s, i, shown, &offer, &keyboard)
                    .filter(|&other| {
                        let (c, k) = (&offer[i.min(other)], &keyboard[i.max(other) - shown]);
                        adds_up(ask, s, c, k)
                    })
                    .and_then(|other| Some(p + answer.all.get(other)?))
            }
            _ => None,
        };
        let shares = Some(Shares::of(&answer, lines, !self.did.is_empty(), both));
        let later = &whole[ask.len()..];
        let next = match pick {
            _ if both.unwrap_or(p) < sure => Next::Planner("unsure"),
            Pick::Planner => Next::Planner("not for me"),
            Pick::Control(i) if waits && says_more(later, ask, &name_of(i)) => Next::Planner(WAITS),
            Pick::Control(i)
                if browser
                    && !(i < shown && in_page(s, offer[i].control.node))
                    && stops_loading(
                        &name_of(i),
                        i.checked_sub(shown).map_or("", |i| &keyboard[i].shortcut),
                    )
                    && !is_about_loading(ask, &name_of(i)) =>
            {
                Next::Planner(not_yet)
            }
            // While a page loads only a named control on it, or what was asked of the browser.
            Pick::Done if loads => Next::Planner(not_yet),
            Pick::Control(i)
                if loads
                    && !(i < shown
                        && in_page(s, offer[i].control.node)
                        && is_said(ask, &name_of(i)))
                    && !(self.did.is_empty() && is_about_loading(ask, &name_of(i))) =>
            {
                Next::Planner(not_yet)
            }
            Pick::Done if open_words.is_some() => {
                Next::Planner(open_words.as_ref().map_or("words", |(why, _)| why))
            }
            Pick::Done
                if self
                    .swap
                    .as_ref()
                    .is_some_and(|w| w.is_open(s, self.told_steps())) =>
            {
                Next::Planner("not replaced")
            }
            Pick::Done if self.stopped => Next::Planner("halted"),
            Pick::Done if self.theirs && self.before == s.nodes => Next::Planner("unchanged"),
            Pick::Done if self.did.is_empty() => Next::Planner("nothing done"),
            // An unread field would stand before the others, but of several things some may be below.
            Pick::Done
                if s.cut
                    && (unread(s)
                        || p < CERTAIN
                        || goes_beyond(ask, &did)
                        || may_want_more(ask, self.told_steps())) =>
            {
                Next::Planner("incomplete")
            }
            // In apps it had not seen, 13 of 231 such answers came too early. And a question may want words.
            Pick::Done if self.led && !(ends && p >= CERTAIN && !ask.contains('?')) => {
                Next::Planner("done")
            }
            // The sum has no result yet.
            Pick::Done if self.keyboard && is_calculator(&offer) && self.in_a_sum(ask) => {
                Next::Planner("no result")
            }
            Pick::Done if self.keyboard && self.lost_by_return(s) => Next::Planner("not shown"),
            // Copy and Save show nothing; a click that did nothing is no step.
            Pick::Done if self.doubt && self.may_be_stuck(s, true) && self.clicked() => {
                Next::Planner("unverified")
            }
            Pick::Done => match &muted {
                Some(m)
                    if open(app, ask, &self.told_steps().cloned().collect::<Vec<_>>())
                        .is_some() =>
                {
                    Next::Planner(m.why)
                }
                _ => self.over(app, ask, &offer, s),
            },
            // The meant control may be unread: only a named one is clicked.
            Pick::Control(i)
                if s.cut
                    && !(i < shown && plain(&offer[i]))
                    && (short || (i < shown && !in_view(s, offer[i].control.node))) =>
            {
                Next::Planner("incomplete")
            }
            Pick::Control(i) if muted.is_some() && i < shown && offer[i].is_field() => {
                Next::Planner(muted.as_ref().map_or("text", |m| m.why))
            }
            Pick::Control(i)
                if self.keyboard
                    && is_unwanted(ask, &name_of(i), i < shown && offer[i].may_be_set()) =>
            {
                Next::Planner("not wanted")
            }
            Pick::Control(i)
                if self.keyboard
                    && !(i < shown && FLIPS.contains(&offer[i].control.role))
                    && does_the_opposite(ask, &name_of(i)) =>
            {
                Next::Planner("opposite")
            }
            Pick::Control(i) if self.keyboard && accepts_what_is_refused(ask, &name_of(i)) => {
                Next::Planner("opposite")
            }
            Pick::Control(i) if !fits(&name_of(i)) => {
                Next::Planner(open_words.as_ref().map_or("words", |(why, _)| why))
            }
            Pick::Control(i) if answers_another(ask, &name_of(i), &known).is_some() => {
                Next::Planner("another")
            }
            Pick::Control(i)
                if self
                    .failed_just_now((i < shown).then(|| offer[i].control.role), &name_of(i)) =>
            {
                Next::Planner("again")
            }
            Pick::Control(i) => {
                twice = ask_again(i, hand);
                let step = if twice.as_ref().is_some_and(|t| t.same != Some(true)) {
                    Err("unsure")
                } else if i >= shown {
                    self.press(ask, &offer, &keyboard[i - shown], s)
                } else {
                    self.step(ask, &offer, &offer[i], s, hand, cancel)
                };
                step.unwrap_or_else(Next::Planner)
            }
        };
        let next = match next {
            // A press receipt may only say it went out, and a change may take a moment.
            Next::Done if self.keyboard && self.shows_nothing(s) => {
                if self.may_look && !looked {
                    (self.looking, self.may_look) = (Some("unchanged"), false);
                    Next::Look("unchanged")
                } else {
                    Next::Planner("unchanged")
                }
            }
            next => next,
        };
        let repeated = matches!(pick, Pick::Control(i) if i < shown && p >= CERTAIN && self.may_repeat(s, &offer, &offer[i]));
        let next = match next {
            Next::Do(..)
                if ((self.led || unread(s)) && self.repeats() && !repeated)
                    || matches!(pick, Pick::Control(i) if i < shown && self.presses_too_often(ask, s, &offer, &offer[i]))
                    || (s.cut && self.clicks_again())
                    || self.in_vain(self.did.last()) =>
            {
                self.did.pop();
                Next::Planner("again")
            }
            next => next,
        };
        if matches!(next, Next::Do(..)) {
            let typed = self.own.as_ref().is_some_and(|o| o.starts_with("typed "));
            self.found_by_typing = typed && !self.theirs && self.changed_beside_field(s);
            (self.pid, self.before) = (s.app.pid, s.nodes.clone());
            (self.before_focus, self.before_cut) = (s.focus, s.cut);
            self.before_page = s.page;
            self.waits = None;
            self.own = self.did.last().cloned();
            (self.theirs, self.closed, self.may_look) = (false, false, true);
            if let (Next::Do(field, _), Some(text)) = (&next, &self.text) {
                self.wrote.push(text.clone());
                self.typed_in = s.nodes.get(field.0 as usize).map(Place::of);
            }
        }
        Decision {
            twice,
            shares,
            ..decide(letter, p, next)
        }
    }

    fn told_steps(&self) -> impl Iterator<Item = &String> {
        self.did.iter().filter(|d| took(d))
    }

    fn mistyped(&self, s: &Snapshot, t: &TurnInfo) -> bool {
        let Some(meant) = &self.meant else {
            return false;
        };
        let typed = self.did.last().is_some_and(|d| d.starts_with("typed "));
        if !typed || self.theirs || self.stopped || t.halted {
            return false;
        }
        let same = |n: &&Node| {
            n.role == meant.role && (&n.title, &n.desc) == (&meant.name.0, &meant.name.1)
        };
        let at = |n: &&Node| meant.frame.is_some() && n.frame == meant.frame && same(n);
        let focused = || {
            let node = s.focus.and_then(|f| s.nodes.get(f.0 as usize));
            node.filter(same)
        };
        let field = s.nodes.iter().find(at).or_else(focused);
        let value = field.and_then(|n| n.value.as_deref());
        value.is_some_and(|v| meant.differs(v))
    }

    /// A harmless press whose work shows at once did nothing.
    fn no_effect(&self, s: &Snapshot, t: &TurnInfo) -> bool {
        let Some(((role, name), last)) = self.used.last().zip(self.did.last()) else {
            return false;
        };
        let click = *last == format!("clicked {role} \"{}\"", cut(name, 40));
        let silent = words(name).iter().any(|w| SILENT.contains(&w.as_str()))
            || name.eq_ignore_ascii_case("get mail");
        // The snapshot has only one window.
        self.effects
            && self.doubt
            && click
            && !(self.theirs || self.partly || self.stopped || t.halted || s.cut)
            && s.complete
            && self.before == s.nodes
            && self.before_focus == s.focus
            // A page may still be loading.
            && role != "AXLink"
            && !self.on_page
            && !silent
            && harmless(name)
    }

    /// The own last step changed nothing although its work shows. Results may predate Return (`found_by_typing`).
    fn shows_nothing(&self, s: &Snapshot) -> bool {
        let Some(last) = self.did.last().filter(|_| !self.theirs) else {
            return false;
        };
        let in_field = s
            .focus
            .and_then(|f| s.nodes.get(f.0 as usize))
            .is_some_and(|n| FIELDS.contains(&n.role.as_str()));
        let cursor = self.before_focus != s.focus && (in_field || !self.clicked());
        // "Save..." asks for something first.
        let asks = last.contains('\u{2026}') || last.contains("...");
        let unseen = last.starts_with("used ")
            && !asks
            && words(last).iter().any(|w| UNSEEN.contains(&w.as_str()));
        let found = last == PRESSED_RETURN && self.found_by_typing;
        // A reloaded page looks the same.
        let again = (self.waits.is_some() && !self.clicked_link()) || self.other_document(s);
        self.before == s.nodes && !(cursor || unseen || found || again)
    }

    fn changed_beside_field(&self, s: &Snapshot) -> bool {
        let beside = |nodes| self.typed_in.as_ref().and_then(|p| p.beside(nodes));
        let screens = beside(&self.before).zip(beside(&s.nodes));
        screens.is_some_and(|(before, now)| before != now)
    }

    /// `role: None` is a command.
    fn failed_just_now(&self, role: Option<&str>, name: &str) -> bool {
        let failed = self.did.last().is_some_and(|d| d.ends_with(NO_EFFECT));
        failed
            && self
                .used
                .last()
                .is_some_and(|(r, n)| role.is_none_or(|role| role == r) && n == name)
    }

    /// Pressing `c` again is allowed where the model's earlier press did something.
    fn may_repeat(&self, s: &Snapshot, offer: &[Shown], c: &Shown) -> bool {
        let Some((last, before)) = self.did.split_last() else {
            return false;
        };
        let button = ["AXButton", "AXIncrementor", "AXLink"].contains(&c.control.role);
        let same = before.iter().filter(|d| *d == last).count();
        !s.cut
            && button
            && made_to_repeat(s, offer, c)
            && harmless(&c.name())
            && same < MAX_SAME
            && self.moved.contains(last)
    }

    /// Every "Add to Cart" is one more, however the screen changes. Rows and menus add nothing, but on a web page
    /// anything may be a button.
    fn presses_too_often(&self, ask: &str, s: &Snapshot, offer: &[Shown], c: &Shown) -> bool {
        let acts = ["AXButton", "AXLink"].contains(&c.control.role) || in_page(s, c.control.node);
        acts && !c.is_field()
            && self.repeats()
            && !made_to_repeat(s, offer, c)
            && !asks_again(ask, &c.name())
    }

    /// Typed by a step without words, maybe out of view by now.
    fn may_be_there(&self, text: &str, s: &Snapshot) -> bool {
        let text = text.to_lowercase();
        let same = |w: &String| {
            let w = w.to_lowercase();
            w.contains(&text) || text.contains(&w)
        };
        self.did.iter().any(|d| d == GAP)
            && (s.cut || self.wrote.iter().any(same) || Owed::Text(text.clone()).is_on(s))
    }

    fn repeats(&self) -> bool {
        matches!(self.did.as_slice(), [before @ .., last] if before.contains(last))
    }

    /// What the first click did may be out of view.
    fn clicks_again(&self) -> bool {
        self.clicked() && matches!(self.did.as_slice(), [.., a, b] if a == b)
    }

    /// Before "Equals" nothing shows the sum, and a key "7" on screen does not show a 7 was pressed.
    fn in_a_sum(&self, ask: &str) -> bool {
        let last = self
            .did
            .last()
            .and_then(|d| d.strip_prefix("clicked AXButton \""));
        let last = last.map(|k| k.trim_end_matches('"').to_lowercase());
        let sign =
            |k: &str| ["add", "plus", "subtract", "minus", "multiply", "divide"].contains(&k);
        let numbers = numbers_of(ask);
        let times = |of: &[String], n: &String| of.iter().filter(|o| *o == n).count();
        let made = pressed(self.told_steps());
        let typed = self.told_steps().filter_map(|d| TYPED.captures(d));
        let all: Vec<String> = typed.flat_map(|c| numbers_of(&c[1])).chain(made).collect();
        let few = |n: &String| times(&all, n) < times(&numbers, n);
        // "1 + =" is 2.
        let signed = |d: &String| d.trim_end_matches('"').to_lowercase().ends_with("\"add");
        let twice = matches!(&numbers[..], [a, b] if a == b && times(&all, a) == 1)
            && self.told_steps().any(signed);
        is_sum(ask)
            && (last.is_some_and(|k| digit(&k).is_some() || sign(&k))
                || (!twice && numbers.iter().any(few)))
    }

    fn clicked(&self) -> bool {
        self.did.last().is_some_and(|d| d.starts_with("clicked "))
    }

    /// A model with commands is believed, except for a number or quoted text never typed, clicked or shown.
    fn undone(
        &self,
        app: &str,
        ask: &str,
        did: &[String],
        offer: &[Shown],
    ) -> Option<&'static str> {
        if !self.keyboard {
            return open(app, ask, did);
        }
        let keys = if is_calculator(offer) {
            pressed(did.iter().filter(|d| took(d)))
        } else {
            Vec::new()
        };
        let missing = |o: &Owed| {
            let told = did.iter().filter(|d| took(d));
            !told.chain(&keys).any(|d| o.is_in(d))
        };
        self.owed.iter().any(missing).then_some("missing")
    }

    /// The last text may still need a Return (search, address, message, file name, cell, one-line field).
    fn text_waits(&self, s: &Snapshot) -> bool {
        let Some(text) = self.wrote.last() else {
            return false;
        };
        let after = self.did.iter().rev();
        let mut after = after.take_while(|d| !d.starts_with("typed ") && *d != GAP);
        let returned = after.any(|d| d == PRESSED_RETURN || d.ends_with(" (return)"));
        // Editors change quotes, spaces and dashes.
        let plain = |s: &str| normalize(s).replace(' ', "");
        let text = plain(text);
        let holds = |n: &&Node| n.value.as_deref().is_some_and(|v| plain(v).contains(&text));
        let is_field = |n: &&Node| FIELDS.contains(&n.role.as_str());
        let own = self.typed_in.as_ref().map(|p| p.on(&s.nodes));
        let own = own.filter(|own| !own.is_empty());
        let own = own.unwrap_or_else(|| s.nodes.iter().filter(is_field).collect());
        let focus = s.focus.and_then(|f| s.nodes.get(f.0 as usize));
        let shown = controls(s);
        let waits = |n: &Node| {
            let field = shown.iter().find(|c| c.control.node.id == n.id);
            let runs = n.subrole.as_deref() == Some("AXSearchField")
                || field.is_some_and(Shown::is_search)
                || holds_an_address(s, n);
            let (area, page) = (n.role == "AXTextArea", in_page(s, n));
            let small = || n.frame.is_none_or(|f| f.h <= MAX_MESSAGE_BOX_H);
            let terminal = || TERMINALS.iter().any(|t| s.app.bundle_id.starts_with(t));
            let left = focus.is_some_and(|f| f.id != n.id);
            let names = s.app.bundle_id == "com.apple.finder" || in_grid(s, n);
            if runs {
                !returned
            } else if is_message_app(&s.app) || is_named_for_messages(n) {
                true
            } else if page {
                false
            } else {
                (area && (small() || terminal()))
                    || (!area && !left)
                    || (names && !(returned && left))
            }
        };
        let mut there = own.into_iter().chain(focus.filter(is_field)).filter(holds);
        there.any(waits)
    }

    /// Return cleared or changed a typed search (Font Book held only U+FFFC). A field that is gone or an address
    /// bar holding a results URL is fine.
    fn lost_by_return(&self, s: &Snapshot) -> bool {
        let sent = matches!(self.did.as_slice(), [.., typed, key]
            if typed.starts_with("typed ") && key == PRESSED_RETURN);
        let Some(text) = self.wrote.last().filter(|_| sent) else {
            return false;
        };
        let text = clean(text).to_lowercase();
        // After planner steps an unreadable value says nothing.
        let shows = |n: &Node| match n.value.as_deref() {
            Some(v) => clean(v).to_lowercase().contains(&text),
            None => self.led,
        };
        let own = self.typed_in.as_ref().map(|p| p.on(&s.nodes));
        let own = own.unwrap_or_default();
        if !own.is_empty() && !own.iter().any(|n| holds_an_address(s, n)) {
            return !own.into_iter().any(shows);
        }
        let mut fields = s.nodes.iter();
        !fields.any(|n| FIELDS.contains(&n.role.as_str()) && shows(n))
    }

    /// A later picking part has a word nothing on screen or done has ("open the tomato one"). Checking every part
    /// would cost a perfect model 9 of its 67 % of whole tasks; the first is mostly open already.
    fn part_open(&self, app: &str, ask: &str, s: &Snapshot) -> bool {
        let typed = stems(&self.wrote.join(" "));
        let about = |part: &str| -> Vec<String> {
            let words = words(part);
            let first = words.iter().find(|w| !POLITE.contains(&w.as_str()));
            if !first.is_some_and(|w| PICKS.contains(&w.as_str())) {
                return Vec::new();
            }
            let has = |w: &str| words.iter().any(|x| x == w);
            let only = has("only") || has("just");
            let told = telling(&words, &[]).into_iter();
            let told = told.filter(|i| !["only", "just"].contains(&words[*i].as_str()));
            let about: Vec<String> = told.flat_map(|i| stems(&words[i])).collect();
            // "show only Preview" filters: once typed, there is nothing else to see.
            let rest: Vec<_> = about.iter().filter(|w| !typed.contains(*w)).collect();
            let was_typed = rest.len() < about.len() && rest.iter().all(|w| everyday(w));
            if first.is_some_and(|w| w == "show") && only && was_typed {
                return Vec::new();
            }
            about
        };
        let mut parts = parts_of(ask, "");
        parts.retain(|p| !words(p).is_empty());
        if parts.len() < 2 {
            return false;
        }
        let parts: Vec<_> = parts.into_iter().skip(1).map(about).collect();
        let mut seen = stems(app);
        for step in self.told_steps() {
            // Typed text is what was asked, not what came of it.
            let typed = step
                .strip_prefix("typed ")
                .and_then(|t| t.rsplit_once(" into "));
            let step = typed.map_or(step.as_str(), |t| t.1);
            seen.extend(stems(&NOT_A_NAME.replace_all(step, " ")));
        }
        let fields = controls(s);
        let search: Vec<NodeId> = (fields.iter().filter(|c| c.is_search()))
            .map(|c| c.control.node.id)
            .collect();
        let mut shows = BTreeSet::new();
        for n in &s.nodes {
            let role = n.role.as_str();
            let value = n.value.as_deref().unwrap_or_default();
            let up = n.parent.and_then(|p| s.nodes.get(p.0 as usize));
            if ["AXWindow", "AXWebArea", "AXHeading"].contains(&role)
                || up.is_some_and(|p| p.role == "AXHeading")
            {
                shows.extend(stems(&format!("{} {} {value}", n.title, n.desc)));
            } else if FIELDS.contains(&role)
                && !search.contains(&n.id)
                && !self.wrote.iter().any(|t| clean(t) == clean(value))
            {
                shows.extend(stems(value));
            }
        }
        // Titles and addresses echo the typed text until a click leads on.
        let mut since = self
            .did
            .iter()
            .rev()
            .take_while(|d| !d.starts_with("typed "));
        if !since.any(|d| took(d) && d.starts_with("clicked ")) {
            shows.retain(|w| !typed.contains(w));
        }
        seen.append(&mut shows);
        let unseen = |p: &Vec<String>| !p.is_empty() && !p.iter().any(|w| seen.contains(w));
        parts.iter().any(unseen)
    }

    /// An icon click only selects, but the request wants it opened, moved or renamed.
    fn only_selected(&self, ask: &str, s: &Snapshot) -> bool {
        let last = self.did.last();
        let icon = |n: &&Node| {
            let name = if clean(&n.title).is_empty() {
                &n.desc
            } else {
                &n.title
            };
            is_icon(s, n)
                && last
                    .is_some_and(|d| *d == format!("clicked AXImage \"{}\"", cut(&clean(name), 40)))
        };
        if !s.nodes.iter().any(|n| icon(&n)) {
            return false;
        }
        let parts = parts_of(ask, "");
        let asked = parts.iter().rev().map(|p| words(p)).find(|w| !w.is_empty());
        let verb = asked.and_then(|w| w.into_iter().find(|w| !POLITE.contains(&w.as_str())));
        !verb.is_some_and(|v| SELECTS.contains(&v.as_str()))
    }

    /// A search typed as the last step is sent with Return first.
    fn over(&mut self, app: &str, ask: &str, offer: &[Shown], s: &Snapshot) -> Next {
        // The planner may have pressed Return already.
        let typed = self.did.last().is_some_and(|d| d.starts_with("typed "));
        let text = self.text.as_deref().filter(|_| typed);
        let Some(why) = unsent(ask, text) else {
            let open = self.undone(app, ask, &self.did, offer);
            let open = open.or_else(|| self.part_open(app, ask, s).then_some("part open"));
            let open = open.or_else(|| self.only_selected(ask, s).then_some("only selected"));
            return open.map_or(Next::Done, Next::Planner);
        };
        let Some(text) = text.filter(|t| wants_return(ask, t)) else {
            return Next::Planner(why);
        };
        if self.keyboard && (is_message_app(&s.app) || hides_a_button(s)) {
            return Next::Planner(why);
        }
        // Return goes to the focused field: it must be that one and hold that text.
        let field = offer.iter().find(|c| {
            let it = (c.control.role.to_string(), c.name());
            c.focused && c.is_search() && self.used.last() == Some(&it) && c.value() == clean(text)
        });
        let mut did = self.did.clone();
        did.push(PRESSED_RETURN.to_string());
        match field {
            Some(c) if did.len() <= self.most() && self.undone(app, ask, &did, offer).is_none() => {
                // A model with commands says itself that it is done.
                (self.did, self.returned) = (did, !self.keyboard);
                self.text.take_if(|_| self.keyboard);
                let key = KeyCombo {
                    key: "return".to_string(),
                    ..KeyCombo::default()
                };
                Next::Do(c.control.node.id, Cmd::Key(key))
            }
            _ => Next::Planner(why),
        }
    }

    /// A shortcut goes to what has the cursor.
    fn press(
        &mut self,
        ask: &str,
        offer: &[Shown],
        c: &Command,
        s: &Snapshot,
    ) -> Result<Next, &'static str> {
        if self.did.len() >= self.most() {
            return Err("too many");
        }
        if let Some(why) = refuses_command(c) {
            return Err(why);
        }
        let at = s.focus.unwrap_or(NodeId(0));
        if c.shortcut.is_empty() {
            self.did.push(said_key(c, ask, &self.did));
            self.text = None;
            return Ok(Next::Do(at, Cmd::Menu(c.path.clone())));
        }
        if c.shortcut == "return" && return_sends(s, s.focus) {
            return Err("sends");
        }
        if c.shortcut == "return" && return_confirms(ask, offer) {
            return Err("deed");
        }
        let key = combo(&c.shortcut).ok_or("key")?;
        // Return or space may press a button that was not read.
        if hides_a_button(s) && ["return", "space"].contains(&key.key.as_str()) {
            return Err("incomplete");
        }
        self.did.push(said_key(c, ask, &self.did));
        self.text = None;
        Ok(Next::Do(at, Cmd::Key(key)))
    }

    fn step(
        &mut self,
        ask: &str,
        offer: &[Shown],
        c: &Shown,
        s: &Snapshot,
        hand: &mut FastHand,
        cancel: &AtomicBool,
    ) -> Result<Next, &'static str> {
        let name = c.name();
        let used = (c.control.role.to_string(), name.clone());
        if self.did.len() >= self.most() {
            return Err("too many");
        }
        // "11" is one key of the calculator twice.
        if !self.keyboard && self.used.contains(&used) {
            return Err("again");
        }
        // Twins cannot be told apart by name; with commands the role does (a cell and its Name Box).
        let twin = |o: &&Shown| {
            cut(&o.name(), SEEN) == cut(&name, SEEN)
                && !(self.keyboard && o.control.role != c.control.role)
        };
        if offer.iter().filter(twin).count() > 1 {
            return Err("twin");
        }
        if self.keyboard && is_calculator(offer) && is_wrong_key(ask, &name, self.told_steps()) {
            return Err("key");
        }
        // The twin may be unread. Clicking into a field is harmless.
        let did = self.told_steps().map(String::as_str);
        let mut known: Vec<String> = did.chain([app_name(&s.app)]).flat_map(words).collect();
        if s.cut && !c.is_field() && tells_apart(ask, &name, &known, false) {
            return Err("incomplete");
        }
        // As in training: a field with content is clicked first, typed into once focused.
        let clicked = self.keyboard && !c.focused && !c.value().is_empty();
        let (cmd, text) = if c.is_field() && !clicked {
            if !self.keyboard && !c.value().is_empty() {
                return Err("filled");
            }
            let text = hand
                .write(&text_question(ask, &self.did, c), cancel)
                .ok_or("no answer")?;
            let text = asked_text(ask, &text)
                .or_else(|| asked_stem(ask, &text, c))
                .ok_or("text")?;
            known.extend(words(&text));
            if s.cut && tells_apart(ask, &name, &known, true) {
                return Err("incomplete");
            }
            // The field may have another name by now.
            let typed = |w: &String| w.trim().to_lowercase() == text.trim().to_lowercase();
            if self.may_be_there(&text, s) || (self.led && self.wrote.iter().any(typed)) {
                return Err("again");
            }
            let node = &s.nodes[c.control.node.id.0 as usize];
            let (role, held) = (c.control.role, node.value.as_deref().unwrap_or_default());
            // The cursor position in multi-line text is unknown.
            let rest = ask.to_lowercase().replace(&text.to_lowercase(), " ");
            if self.keyboard
                && role == "AXTextArea"
                && !held.is_empty()
                && says(&rest, &WHERE_IN_IT)
            {
                return Err("place");
            }
            let grid = in_grid(s, node);
            let address = is_browser(&s.app.bundle_id)
                && !in_page(s, node)
                && c.name().to_lowercase().contains("address");
            let completes = c.is_search() || address;
            let adds = says(ask, &WHERE_IN_IT) || says(ask, &MORE);
            // Only number, search and address content is surely in the way; a Finder field is a file name.
            let one_line = !held.contains('\n') && !text.contains('\n');
            let rename = s.app.bundle_id == "com.apple.finder" && !c.is_search();
            let replaces = self.keyboard
                && role == "AXTextField"
                && !(held.is_empty() || adds || grid || rename)
                && one_line
                && (completes || (number(held).is_some() && number(&text).is_some()));
            let secure = node.subrole.as_deref() == Some("AXSecureTextField");
            self.meant = (self.keyboard && !(grid || secure)).then(|| Meant {
                role: role.to_string(),
                name: (node.title.clone(), node.desc.clone()),
                frame: node.frame,
                old: held.to_string(),
                text: text.clone(),
                whole: role != "AXTextArea" && (held.is_empty() || replaces),
                completes,
                adds,
            });
            let cmd = if replaces {
                Cmd::Replace(Ref(1), text.clone())
            } else {
                Cmd::Type(Some(Ref(1)), text.clone())
            };
            (cmd, Some(text))
        } else if let Some(why) = refusal(ask, &c.control, self.keyboard) {
            return Err(why);
        } else {
            (Cmd::Click(Ref(1)), None)
        };
        self.did.push(said(c, text.as_deref()));
        self.used.push(used);
        self.on_page = in_page(s, c.control.node);
        self.text = text;
        Ok(Next::Do(c.control.node.id, cmd))
    }
}
