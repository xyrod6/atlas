//! Atlas's fast hand: a small local model that finds the element to click. It only proposes: the click is
//! vetted, confirmed when risky and verified like a planner's.

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use atlas_install::model_dir;
use serde_json::{json, Value};

use crate::atlas::action::Action;
use crate::atlas::actuate::{choose_mechanism, Mechanism, TargetFacts};
use crate::atlas::condition::waits;
use crate::atlas::logfile;
use crate::atlas::model::{Node, NodeId, Rect, Snapshot};
use crate::atlas::plan::model_process::{folder, other_model, Engine, OtherModel};
use crate::atlas::plan::selection::{Selection, SelectionReader, Spot};
use crate::atlas::plan::steps::{clean, cut};
use crate::atlas::resolver::strip_address;
use crate::atlas::usage::SETTINGS_FILE;

const SCRIPT: &str = include_str!("hand.py");
/// A slower answer is no gain over the planner, whose first line takes 0.9 to 2.3 s.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(900);
const STEP_TIMEOUT: Duration = Duration::from_millis(1200);
/// Wait after a child died.
const RESPAWN_AFTER: Duration = Duration::from_secs(60);
/// Used when the model's answer names no limit (`sure`).
pub(super) const SURE: f64 = 0.995;
const TOP: usize = 5;
/// Then the child is killed.
const HUNG: Duration = Duration::from_secs(5);
/// More may not be read within the timeout.
const MAX_REQUEST_ELEMENTS: usize = 110;
const MAX_STEP_ELEMENTS: usize = 150;
const LOADING: Duration = Duration::from_secs(120);
const MAX_WORDS: usize = 8;

pub(super) const POLITE: [&str; 5] = ["please", "can", "could", "you", "just"];
/// Verbs whose request is over after the click. Not "enable" or "mute": a press on a switch that is on
/// already turns it off, and only the planner sees which it is.
pub(super) const CLICK_VERBS: [&str; 15] = [
    "click", "press", "tap", "hit", "push", "select", "choose", "pick", "open", "show", "go",
    "close", "toggle", "refresh", "skip",
];
/// Those fulfilled by selecting a list row.
pub(super) const ROW_VERBS: [&str; 11] = [
    "click", "press", "tap", "hit", "push", "select", "choose", "pick", "open", "show", "go",
];
/// More than one click, or needs what was said before.
pub(super) const NOT_ONE_CLICK: [&str; 34] = [
    "and",
    "then",
    "after",
    "before",
    "until",
    "all",
    "every",
    "each",
    "both",
    "if",
    "unless",
    "except",
    "it",
    "that",
    "them",
    "those",
    "these",
    "again",
    "same",
    "other",
    "another",
    "previous",
    "how",
    "why",
    "what",
    "which",
    "who",
    "where",
    "when",
    "me",
    "times",
    "twice",
    "everything",
    "without",
];

pub(super) fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// The flag: written with a capital, but not because a sentence begins.
pub(super) fn words_and_names(text: &str) -> Vec<(String, bool)> {
    let (mut all, mut word, mut begins) = (Vec::new(), String::new(), true);
    for c in text.chars().chain([' ']) {
        if c.is_alphanumeric() || c == '\'' {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            let mut letters = word.chars();
            let capital = letters.next().is_some_and(char::is_uppercase)
                && letters.next().is_some_and(char::is_lowercase);
            all.push((word.to_lowercase(), capital && !begins));
            (word, begins) = (String::new(), false);
        }
        begins |= ".!?\n".contains(c);
    }
    all
}

/// End like a superlative but are none.
const NOT_THE_MOST: [&str; 17] = [
    "guest", "request", "interest", "forest", "harvest", "suggest", "contest", "protest", "quest",
    "chest", "crest", "arrest", "invest", "digest", "honest", "modest", "midwest",
];

/// Small letters only: "Brest" is a name.
pub(super) fn superlatives(text: &str) -> Vec<String> {
    let most = |w: &str| w.len() > 4 && w.ends_with("est") && !NOT_THE_MOST.contains(&w);
    let all = words_and_names(text).into_iter();
    all.filter(|(w, name)| !name && most(w))
        .map(|(w, _)| w)
        .collect()
}

/// What a list of names cannot show: the planner has the picture.
pub(super) const NEEDS_EYES: [&str; 23] = [
    "left", "right", "top", "bottom", "middle", "corner", "above", "below", "under", "beside",
    "near", "big", "small", "red", "green", "blue", "yellow", "orange", "black", "white", "gray",
    "grey", "last",
];

pub fn one_click(request: &str) -> bool {
    // A comma or a second sentence joins two requests ("open Drafts, New Message").
    let text = strip_address(request).trim().trim_end_matches(['.', '!']);
    if text.contains([',', ';', '?', '"', '\n']) || text.contains(". ") {
        return false;
    }
    let all = words(text);
    let w: Vec<&str> = all
        .iter()
        .map(String::as_str)
        .skip_while(|w| POLITE.contains(w))
        .collect();
    (2..=MAX_WORDS).contains(&w.len())
        && CLICK_VERBS.contains(&w[0])
        // "show me": the one "me" that adds nothing.
        && superlatives(text).is_empty()
        && !waits(text)
        && !w.iter().enumerate().any(|(i, x)| {
            (NOT_ONE_CLICK.contains(x) && !(i == 1 && *x == "me"))
                || NEEDS_EYES.contains(x)
        })
}

pub fn selects(request: &str) -> bool {
    words(strip_address(request))
        .iter()
        .find(|w| !POLITE.contains(&w.as_str()))
        .is_some_and(|w| ROW_VERBS.contains(&w.as_str()))
}

/// A press only opens a list of choices.
const CHOICE_LISTS: [&str; 4] = [
    "AXPopUpButton",
    "AXMenuButton",
    "AXMenuBarItem",
    "AXComboBox",
];

/// Ask for a part of what a control leads to or more than one press, as a number does.
const NARROWS: [&str; 15] = [
    "from", "with", "about", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    "ten", "few", "couple", "several",
];

/// Names of buttons that only open choices and have no ellipsis.
const OPENS: [&str; 7] = [
    "choose", "select", "pick", "browse", "add", "upload", "attach",
];

/// A request to choose is not over when the list is open.
fn only_opens_choices(request: &str, c: &Control) -> bool {
    chooses(&asked_words(Ask::Request, request)) && CHOICE_LISTS.contains(&c.role)
}

fn chooses(asked: &[String]) -> bool {
    asked
        .first()
        .is_some_and(|v| ["choose", "select", "pick"].contains(&v.as_str()))
}

/// (start of the name, something else was asked for before it). Then the name only says where it is.
fn name_in(asked: &[String], named: &[String]) -> Option<(usize, bool)> {
    let at = asked.iter().position(|w| named.contains(w))?;
    let mut before = asked[..at].iter().skip(1);
    Some((at, before.any(|w| !FILLER.contains(&w.as_str()))))
}

/// For Atlas's own model, which also picks by a part of the request. Measured on 5,600 right picks: 1.6%
/// lose their "done" by this; 14% would if every word had to be in the name.
fn is_only_a_start(request: &str, c: &Control) -> bool {
    let asked = asked_words(Ask::Request, request);
    let named = words(&c.name);
    let before = name_in(&asked, &named).is_some_and(|(_, before)| before);
    let narrowed = (request.contains('>') && !c.name.contains('>'))
        || asked.iter().any(|w| {
            let number = w.chars().all(|c| c.is_ascii_digit());
            (number || NARROWS.contains(&w.as_str())) && !named.contains(w)
        });
    let label = c.name.trim_end();
    let opens = label.ends_with('\u{2026}')
        || label.ends_with("...")
        || named.first().is_some_and(|w| OPENS.contains(&w.as_str()));
    // "choose page setup" is the item "Page Setup…" itself.
    let itself = named.iter().all(|w| asked.iter().skip(1).any(|a| a == w));
    only_opens_choices(request, c)
        || (chooses(&asked) && opens && !itself)
        || (before && CHOICE_LISTS.contains(&c.role))
        || ((before || narrowed) && names_less(Ask::Request, request, &c.name))
}

/// Words that name no control.
pub(super) const FILLER: [&str; 51] = [
    "the",
    "a",
    "an",
    "this",
    "my",
    "to",
    "in",
    "on",
    "of",
    "for",
    "at",
    "into",
    "me",
    "please",
    "can",
    "could",
    "you",
    "just",
    "now",
    "up",
    "button",
    "link",
    "tab",
    "menu",
    "field",
    "box",
    "icon",
    "item",
    "row",
    "folder",
    "list",
    "page",
    "window",
    "screen",
    "panel",
    "sidebar",
    "section",
    "option",
    "control",
    "message",
    "email",
    "mail",
    "file",
    "app",
    "view",
    "dialog",
    "one",
    "settings",
    "setting",
    "preferences",
    "pane",
];

/// A request's words start at its verb.
fn asked_words(ask: Ask, what: &str) -> Vec<String> {
    match ask {
        Ask::Request => words(strip_address(what))
            .into_iter()
            .skip_while(|w| POLITE.contains(&w.as_str()))
            .collect(),
        Ask::Step => words(what),
    }
}

/// Ask for the press itself, not for a place.
pub(super) const PRESS_VERBS: [&str; 6] = ["click", "press", "tap", "hit", "push", "toggle"];
/// A press changes the setting.
pub(super) const FLIPS: [&str; 3] = ["AXCheckBox", "AXSwitch", "AXToggle"];
const SETTINGS: [&str; 3] = ["settings", "setting", "preferences"];
/// Say a place is meant: "the print settings" is not Print.
pub(super) const PLACES: [&str; 17] = [
    "settings",
    "setting",
    "preferences",
    "pane",
    "folder",
    "list",
    "page",
    "window",
    "section",
    "app",
    "mail",
    "email",
    "message",
    "file",
    "view",
    "screen",
    "panel",
];

/// Buttons that "go to", "open" or "show" may press. "go to the archive" is not Archive, which moves the
/// selected mail, and the model is certain (1.0) of it.
const LEADS_SOMEWHERE: [&str; 24] = [
    "back", "forward", "home", "next", "previous", "search", "find", "today", "day", "week",
    "month", "year", "new", "tab", "window", "message", "note", "sidebar", "menu", "info",
    "details", "history", "more", "show",
];

/// The press would do something where `request` only asks to get somewhere.
fn acts_instead(request: &str, c: &Control) -> bool {
    let asked = asked_words(Ask::Request, request);
    let Some((verb, rest)) = asked.split_first() else {
        return true;
    };
    if c.role == "AXRow" {
        return false;
    }
    let mut named = words(&c.name);
    named.retain(|w| !["the", "a", "button"].contains(&w.as_str()));
    // "open the settings" is not Open; "refresh the page" is Refresh.
    let only_verb = verb != "refresh" && !named.iter().any(|w| rest.contains(w));
    let within = named.iter().all(|w| asked.contains(w));
    let place = verb != "refresh"
        && rest
            .iter()
            .any(|w| PLACES.contains(&w.as_str()) && !named.contains(w));
    if within && place && c.role == "AXButton" {
        return true;
    }
    // "close Chrome" is not the menu Chrome. The model takes Skip for "skip the song".
    if verb == "skip" || (verb == "close" && !named.contains(verb)) {
        return true;
    }
    let leads = named.contains(verb) || named.iter().all(|w| LEADS_SOMEWHERE.contains(&w.as_str()));
    // Whatever its name: "the spam" is not Junk.
    let does = c.role == "AXButton" && verb != "refresh" && !leads;
    !PRESS_VERBS.contains(&verb.as_str())
        && (FLIPS.contains(&c.role) || does || (within && only_verb))
}

/// A button acts at once; a link or tab of the name only leads there. Not Share or Print: those ask first.
pub(super) const DEEDS: [&str; 17] = [
    "archive",
    "junk",
    "spam",
    "trash",
    "bin",
    "post",
    "order",
    "call",
    "download",
    "like",
    "follow",
    "subscribe",
    "bookmark",
    "repost",
    "clear",
    "reset",
    "record",
];

/// Never the name of a place.
pub(super) const ONLY_DEEDS: [&str; 16] = [
    "unsubscribe",
    "send",
    "submit",
    "delete",
    "remove",
    "erase",
    "buy",
    "pay",
    "purchase",
    "publish",
    "block",
    "dial",
    "sign out",
    "log out",
    "signout",
    "logout",
];

pub(super) fn has_deed(name: &[String], deeds: &[&str]) -> bool {
    let name = format!(" {} ", name.join(" "));
    deeds.iter().any(|d| name.contains(&format!(" {d} ")))
}

/// As in "the deleted mails" or "my downloads".
pub(super) fn of_a_deed(w: &str) -> bool {
    ["sent", "paid", "bought", "subscription", "subscriptions"].contains(&w)
        || DEEDS.iter().chain(&ONLY_DEEDS).any(|d| {
            w.strip_prefix(d.trim_end_matches('e')).is_some_and(|end| {
                ["", "e", "s", "es", "ed", "ers", "ings", "ment", "ments"].contains(&end)
            })
        })
}

/// `acts_instead` for Atlas's own model, which still takes the button Archive for "go to the archive"
/// (0.99). Returns the rule that refuses `c`, for the log.
pub(super) fn does_a_deed(request: &str, c: &Control) -> Option<&'static str> {
    let asked = asked_words(Ask::Request, request);
    let named = words(&c.name);
    let verb = asked.first()?.as_str();
    let has = |of: &[&str]| {
        asked
            .iter()
            .any(|w| of.contains(&w.as_str()) && !named.contains(w))
    };
    // "in a new tab": a press would open it in this one.
    let elsewhere = asked
        .windows(2)
        .any(|w| w[0] == "in" && ["a", "an", "new"].contains(&w[1].as_str()))
        && has(&["tab", "window"]);

    // "click" asks for the press, unless a place of that name is meant ("the archive folder").
    let at = name_in(&asked, &named);
    let end = at.and_then(|(at, _)| {
        let on = |w: &String| ["in", "on", "at", "from"].contains(&w.as_str());
        Some(at + 1 + asked[at + 1..].iter().position(on)?)
    });
    let place = !PRESS_VERBS.contains(&verb)
        || at.is_some_and(|(_, before)| before)
        || asked[..end.unwrap_or(asked.len())].iter().any(|w| {
            (PLACES.contains(&w.as_str()) || w == "tab" || w == "mailbox") && !named.contains(w)
        });

    let flips = FLIPS.contains(&c.role);
    let button = ["AXButton", "AXMenuItem"].contains(&c.role);
    let again = named.iter().any(|w| ["again", "now"].contains(&w.as_str()));
    let deed = has_deed(&named, &ONLY_DEEDS) || ((button || again) && has_deed(&named, &DEEDS));
    // Also across languages: "the deleted mails" is not "Löschen".
    let known = named.iter().any(|w| of_a_deed(w))
        || (!named.is_empty() && named.iter().all(|w| asked.contains(w)));
    let unknown = button && !known && asked.iter().any(|w| of_a_deed(w));

    let closes = verb == "close" && !named.iter().any(|w| w == "close");
    [
        ("verb", verb == "skip" || closes),
        ("new-tab", elsewhere),
        ("switch", place && flips && verb != "toggle"),
        ("deed", place && deed && !flips && c.role != "AXRow"),
        ("label", place && unknown),
    ]
    .into_iter()
    .find_map(|(rule, refuses)| refuses.then_some(rule))
}

/// "Reply" for "Reply All". The model is as sure of such a pick as of a right one (0.9999), so the words
/// decide.
pub fn names_less(ask: Ask, what: &str, name: &str) -> bool {
    let (asked, named) = (asked_words(ask, what), words(name));
    let spare = |i: usize, w: &str| match ask {
        Ask::Request => FILLER.contains(&w) || (i == 0 && CLICK_VERBS.contains(&w)),
        Ask::Step => w == "the" || (w == "button" && i + 1 == asked.len()),
    };
    !named.is_empty()
        && named.iter().all(|w| asked.contains(w))
        && asked
            .iter()
            .enumerate()
            .any(|(i, w)| !named.contains(w) && !spare(i, w))
}

/// "Reply All" for "Reply". It may be right, but the model is certain (1.0) of wrong ones too.
pub fn names_more(ask: Ask, what: &str, name: &str) -> bool {
    let (asked, named) = (asked_words(ask, what), words(name));
    let verb = |i: usize, w: &str| ask == Ask::Request && i == 0 && CLICK_VERBS.contains(&w);
    let filler = |w: &str| ask == Ask::Request && FILLER.contains(&w);
    // "go to settings": the word is all that was asked for.
    let bare = asked
        .iter()
        .enumerate()
        .all(|(i, w)| verb(i, w) || filler(w));
    let shared = asked.iter().enumerate().any(|(i, w)| {
        !verb(i, w) && (!filler(w) || (bare && SETTINGS.contains(&w.as_str()))) && named.contains(w)
    });
    shared
        && named.iter().any(|w| {
            let spare: &[&str] = match ask {
                Ask::Request => &["the", "a", "button", "folder", "tab"],
                Ask::Step => &["the", "button"],
            };
            !asked.contains(w) && !spare.contains(&w.as_str())
        })
}

fn label(n: &Node) -> &str {
    let t = n.title.trim();
    if t.is_empty() {
        n.desc.trim()
    } else {
        t
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Control<'a> {
    pub node: &'a Node,
    pub role: &'a str,
    pub name: String,
}

const MAX_ROW_NAME: usize = 120;

/// Must match `rows` in hand.py.
fn as_seen(name: &str) -> String {
    let one_line: Vec<&str> = name.split_whitespace().collect();
    one_line.join(" ").chars().take(60).collect()
}

/// Also takes list and sidebar rows: they have no name and no `press`, and a click on their text selects
/// them. In System Settings of macOS 27 a row holds only a button, which is the row.
pub fn candidates(s: &Snapshot) -> Vec<Control<'_>> {
    let filled: HashSet<NodeId> = s
        .nodes
        .iter()
        .filter_map(|n| lone_button_row(s, n).map(|r| r.id))
        .collect();
    s.nodes
        .iter()
        .filter_map(|n| {
            let name = label(n);
            if n.actions.iter().any(|a| a == "press") && !name.is_empty() {
                return Some(Control {
                    node: n,
                    role: lone_button_row(s, n).map_or(&n.role, |r| &r.role),
                    name: name.to_string(),
                });
            }
            if n.role != "AXRow" || !name.is_empty() || filled.contains(&n.id) {
                return None;
            }
            let texts = row_texts(s, n);
            let node = *texts.iter().find(|t| in_view(s, t))?;
            let name: Vec<&str> = texts.iter().map(|t| text(t)).collect();
            Some(Control {
                node,
                role: &n.role,
                name: name.join(", ").chars().take(MAX_ROW_NAME).collect(),
            })
        })
        .collect()
}

/// System Settings only: in another app a button alone in its row may be Export.
fn lone_button_row<'a>(s: &'a Snapshot, n: &Node) -> Option<&'a Node> {
    let presses = |n: &Node| n.actions.iter().any(|a| a == "press");
    let settings = s.app.bundle_id == "com.apple.systempreferences";
    if !settings || n.role != "AXButton" || !presses(n) || label(n).is_empty() {
        return None;
    }
    let at = |id: NodeId| s.nodes.get(id.0 as usize);
    let mut row = at(n.parent?)?;
    while row.role != "AXRow" {
        row = at(row.parent?)?;
    }
    let mut open: Vec<NodeId> = row.children.clone();
    while let Some(c) = open.pop().and_then(at) {
        if c.id == n.id {
            continue;
        }
        if presses(c) || (c.role == "AXStaticText" && !text(c).is_empty()) {
            return None;
        }
        open.extend(&c.children);
    }
    Some(row)
}

fn text(n: &Node) -> &str {
    match n.value.as_deref().map(str::trim) {
        Some(v) if !v.is_empty() => v,
        _ => label(n),
    }
}

/// Without the texts of a nested row.
fn row_texts<'a>(s: &'a Snapshot, row: &'a Node) -> Vec<&'a Node> {
    let mut out = Vec::new();
    let mut open: Vec<NodeId> = row.children.iter().rev().copied().collect();
    while let Some(n) = open.pop().and_then(|id| s.nodes.get(id.0 as usize)) {
        if n.role == "AXRow" {
            continue;
        }
        if n.role == "AXStaticText" && !text(n).is_empty() {
            out.push(n);
        }
        open.extend(n.children.iter().rev());
    }
    out
}

/// A click on a row scrolled out of its list would hit something else.
pub(super) fn in_view(s: &Snapshot, n: &Node) -> bool {
    let Some(f) = n.frame.filter(|f| f.w > 0.0 && f.h > 0.0) else {
        return false;
    };
    let (x, y) = (f.x + f.w / 2.0, f.y + f.h / 2.0);
    let mut up = n.parent;
    while let Some(a) = up.and_then(|id| s.nodes.get(id.0 as usize)) {
        if a.frame.is_some_and(|f| {
            f.w > 0.0
                && f.h > 0.0
                && !((f.x..=f.x + f.w).contains(&x) && (f.y..=f.y + f.h).contains(&y))
        }) {
            return false;
        }
        up = a.parent;
    }
    true
}

fn plain(name: &str) -> String {
    name.trim()
        .trim_end_matches(['.', '\u{2026}'])
        .trim_end()
        .to_lowercase()
}

/// Done between the screen a `then` line was written on and the one it is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Since {
    #[default]
    Other,
    /// Only scrolls: what they bring into view is in the tree of both screens.
    Scroll,
    /// A hover or a right click came last: web pages open menus of plain texts.
    Reveal,
}

impl Since {
    /// `first`: nothing was done before `verb`.
    pub fn and(self, verb: &str, first: bool) -> Since {
        match verb {
            "hover" | "rightclick" => Since::Reveal,
            "scroll" if first || self == Since::Scroll => Since::Scroll,
            _ => Since::Other,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Seen {
    pid: i32,
    controls: HashSet<(String, String)>,
    /// In view, or place unknown.
    in_sight: HashSet<(String, String)>,
    /// Every name and text on it, whatever it is of.
    names: HashSet<String>,
    /// `Snapshot::cut`: there may have been more.
    cut: bool,
    since: Since,
    /// Something done since may have scrolled it, whatever else was done as well.
    scrolled: bool,
    /// The menus that were open on it: where, and the names in them.
    menus: Vec<(Option<Rect>, Vec<String>)>,
    /// The screen that the planner wrote the lines on, where it is not this one: what was not there is new to it.
    written: Option<Box<Seen>>,
    /// The screen was looked at before since the last click: what that opens would be there by now.
    looked: bool,
}

impl Seen {
    pub fn of(s: &Snapshot) -> Seen {
        let all = candidates(s);
        let placed = |n: &Node| n.frame.is_some_and(|f| f.w > 0.0 && f.h > 0.0);
        let maybe_seen = |c: &&Control| !placed(c.node) || in_view(s, c.node);
        Seen {
            pid: s.app.pid,
            controls: all.iter().map(Seen::key).collect(),
            in_sight: all.iter().filter(maybe_seen).map(Seen::key).collect(),
            names: s.nodes.iter().map(|n| plain(shown(n))).collect(),
            cut: s.cut,
            since: Since::Other,
            scrolled: false,
            menus: open_menus(s).map(|m| told_by(s, m)).collect(),
            written: None,
            looked: false,
        }
    }

    /// What was clicked counts as old on `s` and on the screen the lines were written on.
    pub fn then(self, s: &Snapshot, clicked: Option<NodeId>, since: Since, scrolled: bool) -> Seen {
        let mut first = match self.written {
            Some(first) => *first,
            None => self,
        };
        let all = candidates(s);
        let hit = all.iter().filter(|c| Some(c.node.id) == clicked);
        first.controls.extend(hit.map(Seen::key));
        first.scrolled |= scrolled;
        Seen {
            written: Some(Box::new(first)),
            ..Seen::of(s).since(since).scrolled(scrolled)
        }
    }

    pub fn look_again(&mut self) {
        self.looked = true;
    }

    /// The last click was not seen to work.
    pub fn may_be_the_same(&mut self) {
        self.written = None;
    }

    /// The name is meant in it; the window behind may have the same (9 of 17 right-click misses came from that).
    fn opened_menu<'a>(&self, s: &'a Snapshot) -> Option<&'a Node> {
        if self.cut || self.pid != s.app.pid || open_menus(s).count() <= self.menus.len() {
            return None;
        }
        // An old menu may have moved or changed items.
        let is_new = |n: &&Node| {
            let (frame, names) = told_by(s, n);
            let same = |old: &(Option<Rect>, Vec<String>)| old.0 == frame || old.1 == names;
            !self.menus.iter().any(same)
        };
        let mut new = open_menus(s).filter(is_new);
        let menu = new.next().filter(|_| new.next().is_none())?;
        let out_of_one = !self.menus.is_empty() && menus_above(s, menu).next().is_some();
        (self.since == Since::Reveal || out_of_one).then_some(menu)
    }

    /// A filled menu: a name it does not have will not come.
    pub fn menu_is_there(&self, s: &Snapshot) -> bool {
        let menu = self.opened_menu(s).filter(|_| !s.cut);
        menu.is_some_and(|m| s.nodes.iter().any(|n| is_in_menu(s, n, m)))
    }

    /// For the task's history.
    pub fn menu_holds(&self, s: &Snapshot) -> Option<String> {
        const NAMES: usize = 12;
        const NAME: usize = 24;
        const ALL: usize = 220;
        let menu = self.opened_menu(s).filter(|_| !s.cut && !s.secure_focus)?;
        let mut names: Vec<String> = Vec::new();
        for n in s.nodes.iter().filter(|n| is_in_menu(s, n, menu)) {
            let whole = clean(shown(n));
            let mut name = cut(&whole, NAME);
            if name.len() < whole.len() {
                name.push('\u{2026}');
            }
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        let (mut told, mut room) = (Vec::new(), ALL);
        for name in names.iter().take(NAMES) {
            let name = serde_json::to_string(name).ok()?;
            let Some(left) = room.checked_sub(name.chars().count() + 2) else {
                break;
            };
            room = left;
            told.push(name);
        }
        let more = match names.len() - told.len() {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        (!told.is_empty()).then(|| told.join(", ") + &more)
    }

    /// In a menu that has just opened all is new.
    fn scope<'a>(&'a self, s: &'a Snapshot) -> Scope<'a> {
        let (menu, mut all) = (self.opened_menu(s), candidates(s));
        if let Some(menu) = menu {
            all.retain(|c| is_in_menu(s, c.node, menu));
        }
        let fresh = || Seen {
            pid: s.app.pid,
            since: Since::Reveal,
            ..Seen::default()
        };
        Scope {
            menu,
            all,
            before: menu.map_or(Cow::Borrowed(self), |_| Cow::Owned(fresh())),
        }
    }

    pub fn since(self, since: Since) -> Seen {
        let scrolls = since == Since::Scroll;
        Seen { since, ..self }.scrolled(scrolls)
    }

    pub fn scrolled(self, scrolled: bool) -> Seen {
        Seen {
            scrolled: self.scrolled || scrolled,
            ..self
        }
    }

    fn key(c: &Control) -> (String, String) {
        (c.role.to_string(), plain(&c.name))
    }

    /// A scroll changes what is missing from a cut tree.
    pub fn unsure(&self, s: &Snapshot) -> bool {
        let written = self.written.as_ref();
        self.pid == s.app.pid
            && self.cut
            && self.scrolled
            && written.is_none_or(|first| first.unsure(s))
    }

    /// One the planner did not see counts only once looked: the last click may open a dialog with the same name.
    fn has(&self, s: &Snapshot, c: &Control) -> bool {
        let mine = self.pid == s.app.pid
            && (self.cut && self.scrolled || self.controls.contains(&Seen::key(c)));
        mine && (self.written.as_ref()).is_none_or(|first| !self.looked || first.has(s, c))
    }

    fn scrolled_to(&self, s: &Snapshot, c: &Control) -> bool {
        self.since == Since::Scroll && !self.in_sight.contains(&Seen::key(c)) && in_view(s, c.node)
    }
}

struct Scope<'a> {
    menu: Option<&'a Node>,
    all: Vec<Control<'a>>,
    before: Cow<'a, Seen>,
}

/// Nearest first.
fn menus_above<'a>(s: &'a Snapshot, n: &'a Node) -> impl Iterator<Item = &'a Node> {
    let up = |n: &&'a Node| s.nodes.get(n.parent?.0 as usize);
    // Bounded, whatever the snapshot says.
    std::iter::successors(Some(n), up)
        .take(s.nodes.len())
        .skip(1)
        .filter(|n| n.role == "AXMenu")
}

/// Some apps keep closed menus in the tree, without a size.
fn open_menus(s: &Snapshot) -> impl Iterator<Item = &Node> {
    let sized = |n: &&Node| n.frame.is_some_and(|f| f.w > 0.0 && f.h > 0.0);
    s.nodes.iter().filter(|n| n.role == "AXMenu").filter(sized)
}

/// Identifies a menu on the next screen.
fn told_by(s: &Snapshot, menu: &Node) -> (Option<Rect>, Vec<String>) {
    let inside = s.nodes.iter().filter(|n| is_in_menu(s, n, menu));
    let names = inside.map(|n| plain(shown(n)));
    (menu.frame, names.filter(|n| !n.is_empty()).collect())
}

/// Not in a submenu of it.
fn is_in_menu(s: &Snapshot, n: &Node, menu: &Node) -> bool {
    menus_above(s, n).next().is_some_and(|m| m.id == menu.id)
}

/// Literal on purpose: "Last" is a button here, not the last element.
fn by_label<'a, 'b>(all: &'b [Control<'a>], what: &str) -> Option<&'b Control<'a>> {
    let mut hits = all.iter().filter(|c| plain(&c.name) == plain(what));
    match (hits.next(), hits.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

fn shown(n: &Node) -> &str {
    if n.role == "AXStaticText" {
        text(n)
    } else {
        label(n)
    }
}

/// For an `n` without `press`: the planner's click would land on its middle.
fn takes_a_click(s: &Snapshot, n: &Node) -> bool {
    let presses = |c: &NodeId| {
        let c = s.nodes.get(c.0 as usize);
        c.is_some_and(|c| c.actions.iter().any(|a| a == "press"))
    };
    let facts = TargetFacts {
        role: n.role.clone(),
        subrole: n.subrole.clone(),
        actions: n.actions.clone(),
        frame: n.frame,
        has_pressable_children: n.children.iter().any(presses),
        ..TargetFacts::default()
    };
    let how = choose_mechanism(&Action::Press, Some(&facts));
    matches!(how, Ok(Mechanism::PostClick { .. })) && in_view(s, n)
}

/// A native help tag has its own role, a web page's `role="tooltip"` a subrole.
fn in_tooltip(s: &Snapshot, n: &Node) -> bool {
    let up = |n: &Node| s.nodes.get(n.parent?.0 as usize);
    std::iter::successors(Some(n), |n| up(n))
        .any(|n| n.role == "AXHelpTag" || n.subrole.as_deref() == Some("AXUserInterfaceTooltip"))
}

/// By name alone; the error is for the log. The scroll and hover cases need both screens whole: a cut tree
/// does not tell what else has the name.
fn by_what_was_done(s: &Snapshot, what: &str, scope: &Scope) -> Result<NodeId, &'static str> {
    let Scope { menu, all, before } = scope;
    let name = plain(what);
    if name.is_empty() {
        return Err("absent");
    }
    let whole = |id| {
        if s.cut || before.cut {
            Err("cut")
        } else {
            Ok(id)
        }
    };
    let mut controls = all.iter().filter(|c| plain(&c.name) == name);
    match (controls.next(), controls.next()) {
        (Some(_), Some(_)) => return Err("several"),
        (Some(c), None) if !before.has(s, c) => return Ok(c.node.id),
        (Some(c), None) if before.scrolled_to(s, c) => return whole(c.node.id),
        (Some(_), None) if before.unsure(s) => return Err("cut"),
        (Some(_), None) => return Err("old"),
        (None, _) => {}
    }
    let here = |n: &&Node| menu.is_none_or(|m| is_in_menu(s, n, m));
    let mut others = (s.nodes.iter().filter(here)).filter(|n| plain(shown(n)) == name);
    match (others.next(), others.next()) {
        (None, _) => Err("absent"),
        (Some(_), Some(_)) => Err("several"),
        (Some(_), None) if before.pid == s.app.pid && before.names.contains(&name) => Err("old"),
        (Some(n), None) if before.since == Since::Reveal && in_tooltip(s, n) => Err("tooltip"),
        (Some(n), None) if before.since == Since::Reveal && takes_a_click(s, n) => whole(n.id),
        (Some(_), None) => Err("no press"),
    }
}

/// For the log: never a name or text.
pub fn why_missed(s: &Snapshot, what: &str, before: &Seen) -> String {
    let scope = before.scope(s);
    let why = by_what_was_done(s, what, &scope).err();
    let inside = |n: &Node| scope.menu.is_some_and(|m| is_in_menu(s, n, m));
    let name = plain(what);
    let named = (s.nodes.iter()).filter(|n| !name.is_empty() && plain(shown(n)) == name);
    let roles: Vec<String> = named
        .map(|n| format!("{}{}", n.role, if inside(n) { "*" } else { "" }))
        .collect();
    format!(
        "[atlas-hand] then missed reason={} after={:?} elements={} nodes={} menu={} same={} roles={}",
        why.unwrap_or("unsure").replace(' ', "_"),
        before.since,
        candidates(s).len(),
        s.nodes.len(),
        scope.menu.map_or(0, |_| scope.all.len()),
        roles.len(),
        roles[..roles.len().min(6)].join(",")
    )
}

const AD: [&str; 5] = ["ad", "ads", "advert", "advertisement", "commercial"];

fn skips_ad(verb: &str, rest: &[String], c: &Control) -> bool {
    let is_ad = |w: &String| AD.contains(&w.as_str());
    let named = words(&c.name);
    verb == "skip"
        && c.role == "AXButton"
        && rest.iter().any(is_ad)
        && rest
            .iter()
            .all(|w| is_ad(w) || ["the", "this"].contains(&w.as_str()))
        && named
            .split_first()
            .is_some_and(|(first, more)| first == "skip" && more.iter().all(is_ad))
}

/// Needs no model. Anything but a row must be asked for by "press" and its exact name.
fn by_request<'a, 'b>(all: &'b [Control<'a>], what: &str) -> Option<&'b Control<'a>> {
    let asked = asked_words(Ask::Request, what);
    let (verb, rest) = asked.split_first()?;
    let mut hits = all.iter().filter(|c| {
        if skips_ad(verb, rest, c) {
            return true;
        }
        let named = words(&c.name);
        if c.role != "AXRow" {
            let spare = |w: &String| ["the", "a", "button"].contains(&w.as_str());
            return PRESS_VERBS.contains(&verb.as_str())
                && !named.is_empty()
                && named.iter().all(|w| rest.contains(w))
                && rest.iter().all(|w| named.contains(w) || spare(w));
        }
        named.iter().all(|w| rest.contains(w))
            && named.iter().any(|w| !FILLER.contains(&w.as_str()))
            && !names_less(Ask::Request, what, &c.name)
            && selects(what)
    });
    match (hits.next(), hits.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Request,
    /// The planner's name for a control on a screen it had not seen.
    Step,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// Index in the question.
    Control(usize),
    Done,
    Planner,
}

#[derive(Clone, Debug)]
pub struct Answer {
    pub pick: Pick,
    pub p: f64,
    /// Of every line, then of `Done` and `Planner`; may be empty.
    pub all: Vec<f64>,
}

struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    since: Instant,
    ready: bool,
    /// Least probability for a step; without it the model is not asked for steps.
    steps: Option<f64>,
    // What the model was trained on:
    commands: bool,
    gaps: bool,
    effects: bool,
    menus: bool,
    form2: bool,
    top: bool,
    selection: bool,
    /// Its "done" needs no look of the planner's.
    ends: bool,
    /// Never two unanswered: a child that stopped reading would fill the pipe, and a write into a full pipe
    /// cannot be cancelled.
    owes: Option<(u64, Instant)>,
}

/// Never below 0.95. `None`: the model does not know steps.
fn steps_limit(says: &Value) -> Option<f64> {
    const LEAST: f64 = 0.95;
    let measured = says.get("steps")?.as_f64();
    let fits = measured.filter(|p| (LEAST..=0.999).contains(p));
    Some(fits.unwrap_or(LEAST))
}

impl Running {
    fn came_up(&mut self) -> bool {
        if !self.ready {
            if let Some(l) = self.lines.try_iter().find(|l| l.contains("\"ready\"")) {
                self.ready = true;
                let says = serde_json::from_str::<Value>(&l).unwrap_or_default();
                self.steps = steps_limit(&says);
                self.commands = says.get("commands") == Some(&Value::Bool(true));
                self.gaps = says.get("gaps") == Some(&Value::Bool(true));
                self.effects = says.get("effects") == Some(&Value::Bool(true));
                self.menus = says.get("menus") == Some(&Value::Bool(true));
                self.form2 = says.get("form").and_then(Value::as_u64) == Some(2);
                self.top = says.get("top") == Some(&Value::Bool(true));
                self.selection = says.get("selection") == Some(&Value::Bool(true));
                self.ends = says.get("ends") == Some(&Value::Bool(true));
            }
        }
        self.ready
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A missing file is empty settings; `None`: it cannot be understood.
fn read_settings(file: &Path) -> Option<Value> {
    match std::fs::read_to_string(file) {
        Ok(s) => serde_json::from_str(&s).ok().filter(Value::is_object),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Some(Value::Object(Default::default()))
        }
        Err(_) => None,
    }
}

/// What is not understood may be a mistyped "no", and is not taken for a yes.
fn no_steps(settings: Option<&Value>) -> Option<&'static str> {
    let Some(settings) = settings else {
        return Some("the settings file cannot be read");
    };
    match settings.get("fast_steps") {
        None | Some(Value::Null | Value::Bool(true)) => None,
        Some(Value::Bool(false)) => Some("fast_steps is false in the settings"),
        Some(_) => Some("fast_steps in the settings is neither true nor false"),
    }
}

pub struct FastHand {
    data_dir: Option<PathBuf>,
    engine: Engine,
    on: bool,
    no_steps: Option<&'static str>,
    other: Option<OtherModel>,
    said_steps: String,
    run: Option<Running>,
    died: Option<Instant>,
    next_id: u64,
    /// Set where there is a trace: questions and answers until the port takes them.
    pub(super) traced: Option<Vec<(Value, Value)>>,
    pub(super) selection: Option<SelectionReader>,
}

impl FastHand {
    pub fn new(data_dir: Option<&Path>, engine: Engine) -> FastHand {
        FastHand {
            data_dir: data_dir.map(Path::to_path_buf),
            engine,
            on: false,
            no_steps: None,
            other: None,
            said_steps: String::new(),
            run: None,
            died: None,
            next_id: 0,
            traced: None,
            selection: None,
        }
    }

    /// The child loads for a few seconds, so call this ahead of need.
    pub fn refresh(&mut self) {
        let Some(data_dir) = self.data_dir.clone() else {
            return;
        };
        let home = folder(&data_dir);
        let settings = read_settings(&data_dir.join(SETTINGS_FILE));
        self.no_steps = no_steps(settings.as_ref());
        let settings = settings.unwrap_or_default();
        let off = settings.get("fast_hand") == Some(&Value::Bool(false));
        let other = other_model(&settings, &home);
        if other != self.other {
            logfile::line(match &other {
                None => "[atlas-hand] the installed model again",
                Some(o) if o.problem.is_some() => {
                    "[atlas-hand] WARNING small_model_folder cannot be used: no small model"
                }
                Some(_) => {
                    "[atlas-hand] WARNING small_model_folder: this is not the checked model, its folder is used as it is"
                }
            });
            self.other = other;
            (self.run, self.died) = (None, None);
        }
        if let Some(r) = self.run.as_mut() {
            match r.child.try_wait() {
                Ok(None) if r.came_up() || r.since.elapsed() < LOADING => {}
                // An idle child exits with success: no respawn delay.
                Ok(Some(st)) if st.success() => self.run = None,
                _ => {
                    let started = r.came_up();
                    self.lost(if started { "exited" } else { "did not start" });
                }
            }
        }
        self.on = !off
            && match &self.other {
                Some(other) => other.problem.is_none(),
                None => (self.engine.ready)(&home),
            };
        if !self.on {
            self.run = None;
            return;
        }
        let resting = self.died.is_some_and(|t| t.elapsed() < RESPAWN_AFTER);
        if self.run.is_none() && !resting {
            let other = self.other.as_ref().map(|o| o.folder.as_path());
            match spawn(&self.engine, &data_dir, other) {
                Ok(r) => self.run = Some(r),
                Err(e) => {
                    logfile::line(&format!("[atlas-hand] cannot start: {}", e.kind()));
                    self.died = Some(Instant::now());
                }
            }
        }
        self.say_steps(&home);
    }

    fn say_steps(&mut self, home: &Path) {
        let Some(run) = &self.run else {
            return;
        };
        // What `Hand` in hand.py will say when ready.
        let model = (self.other.as_ref()).map_or_else(|| model_dir(home), |o| o.folder.clone());
        let sure = std::fs::read_to_string(model.join("atlas.json"))
            .ok()
            .and_then(|s| steps_limit(&serde_json::from_str(&s).ok()?));
        let steps = match (sure, self.no_steps) {
            (None, _) => "off why=the model does not know them".to_string(),
            (_, Some(why)) => format!("off why={why}"),
            (Some(sure), None) => format!("on sure={sure:.3}"),
        };
        let line = format!("[atlas-hand] pid={} steps={steps}", run.child.id());
        if line != self.said_steps {
            logfile::line(&line);
            self.said_steps = line;
        }
    }

    fn lost(&mut self, why: &str) {
        logfile::line(&format!("[atlas-hand] stopped reason={why}"));
        self.run = None;
        self.died = Some(Instant::now());
    }

    pub fn is_on(&self) -> bool {
        self.on
    }

    #[cfg(test)]
    pub fn pid(&self) -> Option<u32> {
        self.run.as_ref().map(|r| r.child.id())
    }

    pub fn steps_sure(&mut self) -> Option<f64> {
        if !self.on || self.no_steps.is_some() {
            return None;
        }
        let run = self.run.as_mut()?;
        run.came_up();
        run.steps
    }

    pub fn knows_commands(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.commands)
    }

    pub fn knows_gaps(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.gaps)
    }

    pub fn knows_effects(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.effects)
    }

    pub fn knows_menus(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.menus)
    }

    pub fn knows_form2(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.form2)
    }

    pub fn knows_top(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.top)
    }

    pub fn ends_tasks(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.ends)
    }

    pub fn selected(&mut self, spot: &Spot) -> Option<Selection> {
        self.run.as_ref().filter(|r| r.selection)?;
        let began = Instant::now();
        let read = self.selection.as_mut()?(spot);
        logfile::line(&format!(
            "[atlas-selection] ms {} read {}",
            began.elapsed().as_millis(),
            read.as_ref().map_or("none", Selection::kind)
        ));
        read
    }

    pub fn step(&mut self, question: &str, n: usize, cancel: &AtomicBool) -> Option<Answer> {
        let v = self.exchange(json!({"step": question, "n": n}), REQUEST_TIMEOUT, cancel)?;
        let pick = match v.get("pick") {
            Some(Value::String(s)) if s == "done" => Pick::Done,
            Some(Value::Number(i)) => i
                .as_u64()
                .map(|i| i as usize)
                .filter(|i| *i < n)
                .map_or(Pick::Planner, Pick::Control),
            _ => Pick::Planner,
        };
        let all = v.get("all").and_then(Value::as_array);
        let all: Vec<f64> =
            all.map_or(Vec::new(), |a| a.iter().filter_map(Value::as_f64).collect());
        Some(Answer {
            pick,
            p: v.get("p").and_then(Value::as_f64).unwrap_or(0.0),
            all: if all.len() == n + 2 { all } else { Vec::new() },
        })
    }

    pub fn write(&mut self, question: &str, cancel: &AtomicBool) -> Option<String> {
        let v = self.exchange(json!({"write": question}), REQUEST_TIMEOUT, cancel)?;
        Some(v.get("text")?.as_str()?.to_string())
    }

    /// Returns the element and whether its click is only the first step. Never one of `before`: a dialog's
    /// Export is not the Export that opens it. `None`: the planner looks.
    pub fn find(
        &mut self,
        s: &Snapshot,
        what: &str,
        ask: Ask,
        before: &Seen,
        cancel: &AtomicBool,
    ) -> Option<(NodeId, bool)> {
        let scope = match ask {
            Ask::Step => before.scope(s),
            Ask::Request => Scope {
                menu: None,
                all: candidates(s),
                before: Cow::Borrowed(before),
            },
        };
        let (all, before) = (&scope.all, &*scope.before);
        if self.on && ask == Ask::Step && before.since != Since::Other {
            if let Ok(id) = by_what_was_done(s, what, &scope) {
                logfile::line(&format!(
                    "[atlas-hand] ask={ask:?} by=name after={:?} elements={} taken=1",
                    before.since,
                    all.len()
                ));
                return Some((id, false));
            }
        }
        if !self.on || all.iter().all(|n| before.has(s, n)) {
            return None;
        }
        let named = match ask {
            Ask::Step => by_label(all, what),
            Ask::Request if waits(what) => None,
            Ask::Request => by_request(all, what),
        };
        if let Some(c) = named {
            let old = before.has(s, c);
            logfile::line(&format!(
                "[atlas-hand] ask={ask:?} by=name elements={} taken={}",
                all.len(),
                u8::from(!old)
            ));
            let start = ask == Ask::Request && only_opens_choices(what, c);
            return (!old).then_some((c.node.id, start));
        }
        // The model would press at once.
        if waits(what) {
            return None;
        }
        let most = match ask {
            Ask::Request => MAX_REQUEST_ELEMENTS,
            Ask::Step => MAX_STEP_ELEMENTS,
        };
        if all.len() > most {
            return None;
        }
        let began = Instant::now();
        let v = self.ask(s, what, ask, all, cancel)?;
        let p = v.get("p").and_then(Value::as_f64).unwrap_or(0.0);
        let sure = v.get("sure").and_then(Value::as_f64).unwrap_or(SURE);
        let hit = v
            .get("pick")
            .and_then(Value::as_u64)
            .and_then(|i| all.get(i as usize));
        // Two controls of one name as the model sees it: the list cannot tell which is meant.
        let twin = hit.is_some_and(|h| {
            let name = as_seen(&h.name);
            all.iter().filter(|c| as_seen(&c.name) == name).count() > 1
        });
        // Only Atlas's own model brings a limit.
        let own = ask == Ask::Request && v.get("sure").is_some();
        let less = !own
            && hit
                .is_some_and(|h| names_less(ask, what, &h.name) || names_more(ask, what, &h.name));
        let old = hit.is_some_and(|h| before.has(s, h));
        let other = hit.filter(|_| ask == Ask::Request).and_then(|h| {
            if h.role == "AXRow" && !selects(what) {
                Some("row")
            } else if own {
                does_a_deed(what, h)
            } else {
                acts_instead(what, h).then_some("acts")
            }
        });
        let taken = hit.is_some() && p >= sure && !twin && !less && !old && other.is_none();
        let start = hit.is_some_and(|h| {
            let half = if own {
                is_only_a_start
            } else {
                only_opens_choices
            };
            ask == Ask::Request && half(what, h)
        });
        logfile::line(&format!(
            "[atlas-hand] ask={ask:?} elements={} ms={} p={p:.3} sure={sure:.3} twin={} less={} old={} other={} taken={}",
            all.len(),
            began.elapsed().as_millis(),
            u8::from(twin),
            u8::from(less),
            u8::from(old),
            other.unwrap_or("0"),
            u8::from(taken),
        ));
        hit.filter(|_| taken).map(|c| (c.node.id, start))
    }

    fn ask(
        &mut self,
        s: &Snapshot,
        what: &str,
        ask: Ask,
        all: &[Control],
        cancel: &AtomicBool,
    ) -> Option<Value> {
        let els: Vec<[&str; 2]> = all.iter().map(|c| [c.role, c.name.as_str()]).collect();
        let task = match ask {
            Ask::Request => strip_address(what),
            Ask::Step => what,
        };
        let line = json!({"app": s.app.name, "task": task, "els": els});
        let most = match ask {
            Ask::Request => REQUEST_TIMEOUT,
            Ask::Step => STEP_TIMEOUT,
        };
        self.exchange(line, most, cancel)
    }

    fn exchange(&mut self, mut line: Value, most: Duration, cancel: &AtomicBool) -> Option<Value> {
        if self.traced.is_none() {
            return self.round_trip(line, most, cancel);
        }
        if line.get("write").is_none() {
            line["top"] = json!(TOP);
        }
        let answer = self.round_trip(line.clone(), most, cancel);
        if let Some(traced) = &mut self.traced {
            traced.push((line, answer.clone().unwrap_or_default()));
        }
        answer
    }

    fn round_trip(
        &mut self,
        mut line: Value,
        most: Duration,
        cancel: &AtomicBool,
    ) -> Option<Value> {
        let run = self.run.as_mut()?;
        if !run.came_up() {
            // Still loading.
            return None;
        }
        if let Some((old, since)) = run.owes {
            while let Ok(l) = run.lines.try_recv() {
                if answers(&l, old).is_some() {
                    run.owes = None;
                }
            }
            if run.owes.is_some() {
                if since.elapsed() > HUNG {
                    self.lost("hung");
                }
                return None;
            }
        }
        self.next_id += 1;
        let id = self.next_id;
        line["id"] = json!(id);
        let sent = run
            .stdin
            .as_mut()
            .is_some_and(|w| writeln!(w, "{line}").and_then(|()| w.flush()).is_ok());
        if !sent {
            self.lost("write");
            return None;
        }
        run.owes = Some((id, Instant::now()));
        let end = Instant::now() + most;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return None;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                logfile::line("[atlas-hand] no answer in time");
                return None;
            }
            match run.lines.recv_timeout(left.min(Duration::from_millis(20))) {
                Ok(l) => {
                    if let Some(v) = answers(&l, id) {
                        run.owes = None;
                        return Some(v);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.lost("died");
                    return None;
                }
            }
        }
    }
}

fn answers(line: &str, id: u64) -> Option<Value> {
    serde_json::from_str::<Value>(line)
        .ok()
        .filter(|v| v.get("id").and_then(Value::as_u64) == Some(id))
}

fn spawn(engine: &Engine, data_dir: &Path, other: Option<&Path>) -> std::io::Result<Running> {
    let log = data_dir.join("logs/hand.log");
    let mut child = (engine.start)(&folder(data_dir), other, SCRIPT, &log)?;
    let stdin = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("no stdout"))?;
    let (tx, lines) = channel();
    std::thread::Builder::new()
        .name("atlas-fast-model".into())
        .spawn(move || {
            for l in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(l).is_err() {
                    break;
                }
            }
        })?;
    logfile::line(&format!("[atlas-hand] started pid={}", child.id()));
    Ok(Running {
        child,
        stdin,
        lines,
        since: Instant::now(),
        ready: false,
        steps: None,
        commands: false,
        gaps: false,
        effects: false,
        menus: false,
        form2: false,
        top: false,
        selection: false,
        ends: false,
        owes: None,
    })
}
