//! Atlas's fast hand: Atlas' own small model on this Mac, trained on macOS element lists. It names the
//! element to click in tens of milliseconds, where a planner turn takes seconds. The planner still thinks; the
//! hand only finds. `hand_tests.rs` is the spec.
//!
//! - It is used for two things: a request that is one plain click (`one_click`), which then needs no
//!   planner at all, and a `then click "..."` line, which the planner wrote for a screen it had not seen.
//! - It only ever proposes an element. The click itself goes the way of every planner line: vetted,
//!   confirmed when risky, verified afterwards. When it is unsure (`Ask`), the planner takes the turn.
//! - It runs as a child process (`hand.py`, started by `model_process.rs`). Not installed, or `"fast_hand": false` in the
//!   settings file: there is no hand, and the planner looks for everything itself.
//! - A model that knows whole tasks does those too (`steps`), unless the settings file says `"fast_steps": false`
//!   or cannot be understood.
//! - The child ends when its stdin closes, so it cannot outlive Atlas, and after half an hour idle.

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
use crate::atlas::plan::model_process::{folder, Engine};
use crate::atlas::plan::selection::{Selection, SelectionReader, Spot};
use crate::atlas::plan::steps::{clean, cut};
use crate::atlas::resolver::strip_address;
use crate::atlas::usage::SETTINGS_FILE;

const SCRIPT: &str = include_str!("hand.py");
/// A slower answer is no gain over the planner, whose first line takes 0.9 to 2.3 s.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(900);
const STEP_TIMEOUT: Duration = Duration::from_millis(1200);
/// After a child that died: how long until the next one is tried.
const RESPAWN_AFTER: Duration = Duration::from_secs(60);
/// The least probability a pick must have when the model names no limit of its own (`sure` in its answer).
pub(super) const SURE: f64 = 0.995;
const TOP: usize = 5;
/// A child that owes an answer for this long is stuck and is killed.
const HUNG: Duration = Duration::from_secs(5);
/// More elements than this may not be read within the timeout.
const MAX_REQUEST_ELEMENTS: usize = 110;
const MAX_STEP_ELEMENTS: usize = 150;
/// A child that loads for longer than this never will be ready.
const LOADING: Duration = Duration::from_secs(120);
/// The longest request that can be one click.
const MAX_WORDS: usize = 8;

pub(super) const POLITE: [&str; 5] = ["please", "can", "could", "you", "just"];
/// Verbs whose request is over once the right control was clicked. "answer this email" is not one: the
/// click on Reply is only its beginning.
/// Nor are "enable", "mute" or "play": a press on a switch that is on already turns it off, and only the planner
/// sees which it is.
pub(super) const CLICK_VERBS: [&str; 15] = [
    "click", "press", "tap", "hit", "push", "select", "choose", "pick", "open", "show", "go",
    "close", "toggle", "refresh", "skip",
];
/// Of those, the ones that a click on a list row fulfils: it selects the row.
pub(super) const ROW_VERBS: [&str; 11] = [
    "click", "press", "tap", "hit", "push", "select", "choose", "pick", "open", "show", "go",
];
/// Words that make a request more than one click, or one that needs what was said before.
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

/// The `words` of `text`, each with whether it is written as a name: with a capital, but not because a sentence begins.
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

/// Words that end like "cheapest" and are none.
const NOT_THE_MOST: [&str; 17] = [
    "guest", "request", "interest", "forest", "harvest", "suggest", "contest", "protest", "quest",
    "chest", "crest", "arrest", "invest", "digest", "honest", "modest", "midwest",
];

/// "the cheapest", "the latest", in small letters; "Brest" is a name.
pub(super) fn superlatives(text: &str) -> Vec<String> {
    let most = |w: &str| w.len() > 4 && w.ends_with("est") && !NOT_THE_MOST.contains(&w);
    let all = words_and_names(text).into_iter();
    all.filter(|(w, name)| !name && most(w))
        .map(|(w, _)| w)
        .collect()
}

/// Words for what the list of names cannot show (colour, place, comparison): the planner has the picture.
pub(super) const NEEDS_EYES: [&str; 23] = [
    "left", "right", "top", "bottom", "middle", "corner", "above", "below", "under", "beside",
    "near", "big", "small", "red", "green", "blue", "yellow", "orange", "black", "white", "gray",
    "grey", "last",
];

/// Whether the user's words ask for one click and nothing more, and for it right away.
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
        // "show me the sent mails": the one "me" that adds nothing.
        && superlatives(text).is_empty()
        && !waits(text)
        && !w.iter().enumerate().any(|(i, x)| {
            (NOT_ONE_CLICK.contains(x) && !(i == 1 && *x == "me"))
                || NEEDS_EYES.contains(x)
        })
}

/// Whether selecting a list row is all that `request` asks for.
pub fn selects(request: &str) -> bool {
    words(strip_address(request))
        .iter()
        .find(|w| !POLITE.contains(&w.as_str()))
        .is_some_and(|w| ROW_VERBS.contains(&w.as_str()))
}

/// Controls whose press only opens a list of choices.
const CHOICE_LISTS: [&str; 4] = [
    "AXPopUpButton",
    "AXMenuButton",
    "AXMenuBarItem",
    "AXComboBox",
];

/// Words that ask for a part of what a control leads to, or for more than one press of it: "the drafts from
/// Anna", "go back two pages". So does a number.
const NARROWS: [&str; 15] = [
    "from", "with", "about", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    "ten", "few", "couple", "several",
];

/// How a button is called that only opens what to choose from, when it has no ellipsis.
const OPENS: [&str; 7] = [
    "choose", "select", "pick", "browse", "add", "upload", "attach",
];

/// Whether `request` is a choice and `c` a list to choose from: "choose Weekly in the repeat list" is not over
/// when the list is open.
fn only_opens_choices(request: &str, c: &Control) -> bool {
    chooses(&asked_words(Ask::Request, request)) && CHOICE_LISTS.contains(&c.role)
}

fn chooses(asked: &[String]) -> bool {
    asked
        .first()
        .is_some_and(|v| ["choose", "select", "pick"].contains(&v.as_str()))
}

/// Where the name begins in what was asked, and whether something else stands before it. That was asked for
/// then, and the name only says where it is: "click Weekly in the repeat list".
fn name_in(asked: &[String], named: &[String]) -> Option<(usize, bool)> {
    let at = asked.iter().position(|w| named.contains(w))?;
    let mut before = asked[..at].iter().skip(1);
    Some((at, before.any(|w| !FILLER.contains(&w.as_str()))))
}

/// `only_opens_choices` for Atlas's own model, which also picks a control that is named by a part of the
/// request. Its click is only the first step when:
/// - Something else was asked for before the name (`name_in`). What follows the name is what it is or is for
///   ("the Comedy genre", "click Filter to narrow the cards"), unless it narrows (`NARROWS`, "File > Export").
/// - Something is to be chosen, and the control only opens what to choose from.
///
/// A name that shares no word with the request ("the overview of my investments" is Portfolio) says nothing
/// about this, so there the click is all. Of 5,600 right one-click picks, 1.6% lose their "done" by this, and
/// 14% would if every word had to be in the name.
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
    // "choose page setup" is the menu item "Page Setup…" itself.
    let itself = named.iter().all(|w| asked.iter().skip(1).any(|a| a == w));
    only_opens_choices(request, c)
        || (chooses(&asked) && opens && !itself)
        || (before && CHOICE_LISTS.contains(&c.role))
        || ((before || narrowed) && names_less(Ask::Request, request, &c.name))
}

/// Words that name no control: a request may have them beyond the control's own name.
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

/// The words of what is asked, a request's from its verb on ("Atlas, please open" is "open").
fn asked_words(ask: Ask, what: &str) -> Vec<String> {
    match ask {
        Ask::Request => words(strip_address(what))
            .into_iter()
            .skip_while(|w| POLITE.contains(&w.as_str()))
            .collect(),
        Ask::Step => words(what),
    }
}

/// Verbs that ask for the press itself; "go to", "open" and "show" ask for a place.
pub(super) const PRESS_VERBS: [&str; 6] = ["click", "press", "tap", "hit", "push", "toggle"];
/// A press on one of these changes what it is set to.
pub(super) const FLIPS: [&str; 3] = ["AXCheckBox", "AXSwitch", "AXToggle"];
const SETTINGS: [&str; 3] = ["settings", "setting", "preferences"];
/// Words that say a place is meant, not the button of that name: "the print settings" is not Print.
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

/// What a button may be called that "go to", "open" or "show" can press. "go to the archive" is not Archive:
/// that puts the selected mail there, and the model is certain (1.0) of it.
const LEADS_SOMEWHERE: [&str; 24] = [
    "back", "forward", "home", "next", "previous", "search", "find", "today", "day", "week",
    "month", "year", "new", "tab", "window", "message", "note", "sidebar", "menu", "info",
    "details", "history", "more", "show",
];

/// Whether a press on `c` would do something where `request` only asks to get somewhere. A list row is
/// selected at most, so it never does.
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
    // "open the settings" is not the button Open; "refresh the page" is Refresh.
    let only_verb = verb != "refresh" && !named.iter().any(|w| rest.contains(w));
    let within = named.iter().all(|w| asked.contains(w));
    let place = verb != "refresh"
        && rest
            .iter()
            .any(|w| PLACES.contains(&w.as_str()) && !named.contains(w));
    if within && place && c.role == "AXButton" {
        return true;
    }
    // "close Chrome" is not the menu named Chrome: only what says that it closes does. "skip" is all in
    // `skips_ad`: the model takes Skip for "skip the song".
    if verb == "skip" || (verb == "close" && !named.contains(verb)) {
        return true;
    }
    let leads = named.contains(verb) || named.iter().all(|w| LEADS_SOMEWHERE.contains(&w.as_str()));
    // Whatever its name: "the spam" is not the button Junk.
    let does = c.role == "AXButton" && verb != "refresh" && !leads;
    !PRESS_VERBS.contains(&verb.as_str())
        && (FLIPS.contains(&c.role) || does || (within && only_verb))
}

/// What a button does to something at once when it is pressed; a link or a tab of that name leads there. Not
/// Share or Print: those ask first.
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

/// Those that are never the name of a place, whatever the control is.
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

/// Whether `name` (its words) has one of `deeds`.
pub(super) fn has_deed(name: &[String], deeds: &[&str]) -> bool {
    let name = format!(" {} ", name.join(" "));
    deeds.iter().any(|d| name.contains(&format!(" {d} ")))
}

/// Whether `w` is about a deed, as in "the deleted mails" or "my downloads".
pub(super) fn of_a_deed(w: &str) -> bool {
    ["sent", "paid", "bought", "subscription", "subscriptions"].contains(&w)
        || DEEDS.iter().chain(&ONLY_DEEDS).any(|d| {
            w.strip_prefix(d.trim_end_matches('e')).is_some_and(|end| {
                ["", "e", "s", "es", "ed", "ers", "ings", "ment", "ments"].contains(&end)
            })
        })
}

/// `acts_instead` for Atlas's own model, which was trained on this difference and seldom needs the words to
/// decide: "go to the archive" is still the button Archive to it (0.99), and "show bluetooth" the switch. The answer is the rule that refuses `c`, for the log.
pub(super) fn does_a_deed(request: &str, c: &Control) -> Option<&'static str> {
    let asked = asked_words(Ask::Request, request);
    let named = words(&c.name);
    let verb = asked.first()?.as_str();
    let has = |of: &[&str]| {
        asked
            .iter()
            .any(|w| of.contains(&w.as_str()) && !named.contains(w))
    };
    // "in a new tab": a press opens it in this one.
    let elsewhere = asked
        .windows(2)
        .any(|w| w[0] == "in" && ["a", "an", "new"].contains(&w[1].as_str()))
        && has(&["tab", "window"]);

    // "click" asks for the press itself, unless the name only says where or a place of that name is meant ("the
    // archive folder"). In "click Download on this page" the place is where the control is.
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
    // The request says what the place is about, also when the label is in another language: "the deleted mails"
    // is not "Löschen". It is the place when it is about that too ("Recently Deleted"), or all in the request.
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

/// Whether `name` is only a part of what was asked for: "Reply" for "Reply All", "Save" for "Save As". The
/// model is as sure of such a pick as of a right one (0.9999), so the words decide. The planner writes a
/// control's own name, so there "New Folder" is not "New"; a person says "the drafts folder" for Drafts.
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

/// Whether `name` has the word that was asked for and more: "Slack: 3 new messages" for "open Slack", "Reply
/// All" for "Reply". It may be right ("Invoice #2211" for "the invoice"), but the model is certain (1.0) of
/// the wrong ones too, so the planner looks.
pub fn names_more(ask: Ask, what: &str, name: &str) -> bool {
    let (asked, named) = (asked_words(ask, what), words(name));
    let verb = |i: usize, w: &str| ask == Ask::Request && i == 0 && CLICK_VERBS.contains(&w);
    let filler = |w: &str| ask == Ask::Request && FILLER.contains(&w);
    // "go to settings": the word is all there is, so it is what was asked for.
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

/// One thing the hand may choose: the element to press, what it is and its name.
#[derive(Clone, Debug, PartialEq)]
pub struct Control<'a> {
    pub node: &'a Node,
    pub role: &'a str,
    pub name: String,
}

/// A row's text beyond this says nothing more about which row it is.
const MAX_ROW_NAME: usize = 120;

/// A name as the model sees it (`rows` in hand.py).
fn as_seen(name: &str) -> String {
    let one_line: Vec<&str> = name.split_whitespace().collect();
    one_line.join(" ").chars().take(60).collect()
}

/// What the hand may choose from: named elements that take a press, and the rows of lists and sidebars.
/// Such a row (System Settings, Mail) has no name and no `press`: the words are in the texts inside, and a
/// click on the text is what selects it, as when the planner names that text. In System Settings of macOS 27
/// the row holds only a button: that button is the row.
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

/// The System Settings row that the button `n` stands for: the row has no text and nothing to press beside it.
/// Only there: in the list of another app a button alone in its row may be Export.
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

/// The texts of a row, in order, without those of a row inside it.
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

/// Whether the middle of `n` lies inside everything it is in: a row scrolled out of its list does not, and
/// a click there would hit something else.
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

/// A control's name as compared: case and the ellipsis of a menu item do not matter.
fn plain(name: &str) -> String {
    name.trim()
        .trim_end_matches(['.', '\u{2026}'])
        .trim_end()
        .to_lowercase()
}

/// What was done between the screen a `then` line was written on and the one it is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Since {
    #[default]
    Other,
    /// Only scrolls: a control that they brought into view is in the tree of both screens.
    Scroll,
    /// A hover or a right click came last: web pages open menus of plain texts.
    Reveal,
}

impl Since {
    /// With the command `verb` (`port::verb_of`) done as well; `first`: nothing was before it.
    pub fn and(self, verb: &str, first: bool) -> Since {
        match verb {
            "hover" | "rightclick" => Since::Reveal,
            "scroll" if first || self == Since::Scroll => Since::Scroll,
            _ => Since::Other,
        }
    }
}

/// The controls a screen shows, for `FastHand::find` to know one that was there before.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pid: i32,
    controls: HashSet<(String, String)>,
    /// Those of them that were in view, or whose place is not known.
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

    /// For the lines after a `then` line that clicked `clicked` on `s`: compared with `s` and with the screen that the
    /// lines were written on. What was clicked is an old one on both.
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

    /// The name was not found: from the next look on.
    pub fn look_again(&mut self) {
        self.looked = true;
    }

    /// The last click was not seen to work: the screen may still be the one that it was made on.
    pub fn may_be_the_same(&mut self) {
        self.written = None;
    }

    /// The one menu that opened since: after a hover or a right click, or out of an open one. What the name means is in
    /// it: the window behind it may have the same (9 of 17 misses after a right click came from that).
    fn opened_menu<'a>(&self, s: &'a Snapshot) -> Option<&'a Node> {
        if self.cut || self.pid != s.app.pid || open_menus(s).count() <= self.menus.len() {
            return None;
        }
        // An old one may have moved, or have other items by now.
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

    /// Whether such a menu is there with what is in it: a name that it does not have will not come.
    pub fn menu_is_there(&self, s: &Snapshot) -> bool {
        let menu = self.opened_menu(s).filter(|_| !s.cut);
        menu.is_some_and(|m| s.nodes.iter().any(|n| is_in_menu(s, n, m)))
    }

    /// The names in such a menu, for the task's history: the first ones, each cut, and how many more there are.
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

    /// What the name may mean on `s`, and what that is compared with: in a menu that has just opened all is new.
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

    /// Whether anything on `s` may have been on the old screen: a scroll changes what is missing on one that was cut.
    pub fn unsure(&self, s: &Snapshot) -> bool {
        let written = self.written.as_ref();
        self.pid == s.app.pid
            && self.cut
            && self.scrolled
            && written.is_none_or(|first| first.unsure(s))
    }

    /// Whether the old screen had `c`, or may have, and the planner saw it. One that it did not see is the one it meant
    /// only when nothing else came for a while: the last click may open a dialog with the same name in it.
    fn has(&self, s: &Snapshot, c: &Control) -> bool {
        let mine = self.pid == s.app.pid
            && (self.cut && self.scrolled || self.controls.contains(&Seen::key(c)));
        mine && (self.written.as_ref()).is_none_or(|first| !self.looked || first.has(s, c))
    }

    /// Whether `c`, which this screen has too, came into view only after it, by scrolling.
    fn scrolled_to(&self, s: &Snapshot, c: &Control) -> bool {
        self.since == Since::Scroll && !self.in_sight.contains(&Seen::key(c)) && in_view(s, c.node)
    }
}

/// Where a name is looked for (`Seen::scope`).
struct Scope<'a> {
    menu: Option<&'a Node>,
    all: Vec<Control<'a>>,
    before: Cow<'a, Seen>,
}

/// The menus that `n` is in, the nearest one first.
fn menus_above<'a>(s: &'a Snapshot, n: &'a Node) -> impl Iterator<Item = &'a Node> {
    let up = |n: &&'a Node| s.nodes.get(n.parent?.0 as usize);
    // A parent chain is never longer than the tree, whatever the snapshot says.
    std::iter::successors(Some(n), up)
        .take(s.nodes.len())
        .skip(1)
        .filter(|n| n.role == "AXMenu")
}

/// A menu that is closed is in the tree of some apps too, without a size.
fn open_menus(s: &Snapshot) -> impl Iterator<Item = &Node> {
    let sized = |n: &&Node| n.frame.is_some_and(|f| f.w > 0.0 && f.h > 0.0);
    s.nodes.iter().filter(|n| n.role == "AXMenu").filter(sized)
}

/// What an open menu is known by on the next screen: its place, and the names of what is in it.
fn told_by(s: &Snapshot, menu: &Node) -> (Option<Rect>, Vec<String>) {
    let inside = s.nodes.iter().filter(|n| is_in_menu(s, n, menu));
    let names = inside.map(|n| plain(shown(n)));
    (menu.frame, names.filter(|n| !n.is_empty()).collect())
}

/// In `menu` itself, and not in a further one that it holds.
fn is_in_menu(s: &Snapshot, n: &Node, menu: &Node) -> bool {
    menus_above(s, n).next().is_some_and(|m| m.id == menu.id)
}

/// The one element whose whole name is what the planner wrote: needs no model. Literal on purpose, no
/// grammar and no typos: "Last" is a button here, not the last element.
fn by_label<'a, 'b>(all: &'b [Control<'a>], what: &str) -> Option<&'b Control<'a>> {
    let mut hits = all.iter().filter(|c| plain(&c.name) == plain(what));
    match (hits.next(), hits.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

/// What `n` is called on the screen: a text by its words, anything else by its label.
fn shown(n: &Node) -> &str {
    if n.role == "AXStaticText" {
        text(n)
    } else {
        label(n)
    }
}

/// Whether the planner's own click on `n`, which has no `press`, would be a click on its middle.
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

/// Whether `n` is or lies in a tooltip: what a hover shows, but nothing to click. The walk keeps the roles as the
/// app gives them: a native help tag has its own, a web page's `role="tooltip"` a subrole.
fn in_tooltip(s: &Snapshot, n: &Node) -> bool {
    let up = |n: &Node| s.nodes.get(n.parent?.0 as usize);
    std::iter::successors(Some(n), |n| up(n))
        .any(|n| n.role == "AXHelpTag" || n.subrole.as_deref() == Some("AXUserInterfaceTooltip"))
}

/// The element for `then click "what"` by its name alone, or why there is none (for the log): the one new
/// control of that name; after scrolls also an old one that they brought into view; after a hover or a right
/// click also the one element without `press` that carries the name, when nothing on the old screen did and it is
/// no tooltip. The last two need both screens whole: a tree that was cut off does not tell what else has the name.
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

/// Why the control of a `then` line was not taken, for the log: no name, no text. `menu`: how much is in the menu that
/// opened; `same`: how many elements have the name, and what they are, with a star in that menu.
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

/// The words of an advert, in "skip the ad" and in what the button is called (YouTube: "Skip", "Skip Ad").
const AD: [&str; 5] = ["ad", "ads", "advert", "advertisement", "commercial"];

/// Whether `c` is the button that "skip the ad" asks for.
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

/// The one control that the user's words name in full, "go to bluetooth" for the row Bluetooth: needs no
/// model either. Anything but a row must be asked for by "press" and its exact name.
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

/// What is asked of the hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// The user's own words.
    Request,
    /// The planner's name for a control on a screen it had not seen.
    Step,
}

/// What the model says the next step of a task is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// The control with this index in the question.
    Control(usize),
    /// Everything asked is done.
    Done,
    Planner,
}

/// The model's answer to the question for a step.
#[derive(Clone, Debug)]
pub struct Answer {
    pub pick: Pick,
    /// How likely that is.
    pub p: f64,
    /// The same of every line of the question, then of `Done` and of `Planner`; empty when that is not known.
    pub all: Vec<f64>,
}

struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    since: Instant,
    ready: bool,
    /// The least probability for a step of a whole task (`steps`); a model without one is not asked for steps.
    steps: Option<f64>,
    /// It was trained on questions with commands of the menu bar and keys (`commands`).
    commands: bool,
    /// It was also trained on histories with a step that is not known (`steps::GAP`).
    gaps: bool,
    /// And on histories that say when a step did nothing.
    effects: bool,
    /// And on questions with menu entries that have no shortcut.
    menus: bool,
    /// Its questions were in form 2 (`steps::question_as`); a model that does not say so is asked in form 1.
    form2: bool,
    /// They had the request above the list too.
    top: bool,
    /// They said what is selected (`selection`).
    selection: bool,
    /// When it says that a task is over, that needs no look of the planner's.
    ends: bool,
    /// The question it has not answered yet. Never two: a child that stopped reading would fill the pipe,
    /// and a write into a full pipe cannot be cancelled.
    owes: Option<(u64, Instant)>,
}

/// The least probability for a step in `says`, an atlas.json or the ready line: what was measured for this model, or 0.95
/// where that is less or cannot be meant. `None`: it does not know steps.
fn steps_limit(says: &Value) -> Option<f64> {
    const LEAST: f64 = 0.95;
    let measured = says.get("steps")?.as_f64();
    let fits = measured.filter(|p| (LEAST..=0.999).contains(p));
    Some(fits.unwrap_or(LEAST))
}

impl Running {
    /// Whether it has said that it is ready; until then it says nothing else.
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

/// The settings file at `file`, with nothing in it where there is none; `None`: it is no such file.
fn read_settings(file: &Path) -> Option<Value> {
    match std::fs::read_to_string(file) {
        Ok(s) => serde_json::from_str(&s).ok().filter(Value::is_object),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Some(Value::Object(Default::default()))
        }
        Err(_) => None,
    }
}

/// Why `settings` leave whole tasks to the planner. What is not understood may be a mistyped "no", and is not taken for
/// a yes.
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
    /// Why the settings file leaves whole tasks to the planner (`no_steps`). Without it they are done by a model that
    /// says it can (`Running::steps`).
    no_steps: Option<&'static str>,
    /// What the log was last told about that (`say_steps`).
    said_steps: String,
    run: Option<Running>,
    died: Option<Instant>,
    next_id: u64,
    /// Where there is a trace: each question and its answer (null: none came), until the port takes them. The
    /// hand is then asked for its `TOP` most likely answers too.
    pub(super) traced: Option<Vec<(Value, Value)>>,
    /// Reads what is selected, for a model whose questions say that.
    pub(super) selection: Option<SelectionReader>,
}

impl FastHand {
    pub fn new(data_dir: Option<&Path>, engine: Engine) -> FastHand {
        FastHand {
            data_dir: data_dir.map(Path::to_path_buf),
            engine,
            on: false,
            no_steps: None,
            said_steps: String::new(),
            run: None,
            died: None,
            next_id: 0,
            traced: None,
            selection: None,
        }
    }

    /// Read the setting and have the child up when it is wanted (it loads for a few seconds, so this is
    /// called ahead of need).
    pub fn refresh(&mut self) {
        let Some(data_dir) = self.data_dir.clone() else {
            return;
        };
        let home = folder(&data_dir);
        let settings = read_settings(&data_dir.join(SETTINGS_FILE));
        self.no_steps = no_steps(settings.as_ref());
        let off = settings.unwrap_or_default().get("fast_hand") == Some(&Value::Bool(false));
        if let Some(r) = self.run.as_mut() {
            match r.child.try_wait() {
                Ok(None) if r.came_up() || r.since.elapsed() < LOADING => {}
                // An idle child ends by itself with success: the next one may start at once.
                Ok(Some(st)) if st.success() => self.run = None,
                _ => {
                    let started = r.came_up();
                    self.lost(if started { "exited" } else { "did not start" });
                }
            }
        }
        self.on = !off && (self.engine.ready)(&home);
        if !self.on {
            self.run = None;
            return;
        }
        let resting = self.died.is_some_and(|t| t.elapsed() < RESPAWN_AFTER);
        if self.run.is_none() && !resting {
            match spawn(&self.engine, &data_dir) {
                Ok(r) => self.run = Some(r),
                Err(e) => {
                    logfile::line(&format!("[atlas-hand] cannot start: {}", e.kind()));
                    self.died = Some(Instant::now());
                }
            }
        }
        self.say_steps(&home);
    }

    /// One line in the log for each child, and when the setting changes: whether whole tasks are done, and why not.
    fn say_steps(&mut self, home: &Path) {
        let Some(run) = &self.run else {
            return;
        };
        // What the child will say when it is ready (`Hand` in hand.py).
        let sure = std::fs::read_to_string(model_dir(home).join("atlas.json"))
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

    /// Whether there is a hand at all: installed, and not switched off.
    pub fn is_on(&self) -> bool {
        self.on
    }

    #[cfg(test)]
    pub fn pid(&self) -> Option<u32> {
        self.run.as_ref().map(|r| r.child.id())
    }

    /// The least probability for a step of a whole task; `None`: there is no model for that, or it is off.
    pub fn steps_sure(&mut self) -> Option<f64> {
        if !self.on || self.no_steps.is_some() {
            return None;
        }
        let run = self.run.as_mut()?;
        run.came_up();
        run.steps
    }

    /// Whether the model is asked with commands of the menu bar and keys (`steps::question_with`).
    pub fn knows_commands(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.commands)
    }

    /// Whether the model may be asked after a step that cannot be told (`steps::GAP`).
    pub fn knows_gaps(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.gaps)
    }

    /// Whether the model is told when a step did nothing.
    pub fn knows_effects(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.effects)
    }

    /// Whether the model is offered menu entries that have no shortcut.
    pub fn knows_menus(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.menus)
    }

    /// Whether the model is asked in form 2 (`steps::question_as`).
    pub fn knows_form2(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.form2)
    }

    /// Whether the model's questions have the request above the list too (`steps::question_as`).
    pub fn knows_top(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.top)
    }

    /// Whether a task may end on the model's word alone.
    pub fn ends_tasks(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.ends)
    }

    /// What is selected in the text at `spot`, read now; only for a model whose questions say that.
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

    /// The answer to `steps::question`, which offers `n` controls.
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

    /// The answer to `steps::text_question`.
    pub fn write(&mut self, question: &str, cancel: &AtomicBool) -> Option<String> {
        let v = self.exchange(json!({"write": question}), REQUEST_TIMEOUT, cancel)?;
        Some(v.get("text")?.as_str()?.to_string())
    }

    /// The element for `what`, or `None` when the planner should look for itself. Never one of `before`,
    /// the screen a `then` line was written on: a dialog's Export is not the Export that opens it (but see
    /// `by_what_was_done`).
    /// With it, whether its click is only the first step of the request.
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
        // The model presses at once what it finds ("Catch when the counter shows 5").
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
        // Two controls of one name, as far as the model sees it: which one is meant is not in the list.
        let twin = hit.is_some_and(|h| {
            let name = as_seen(&h.name);
            all.iter().filter(|c| as_seen(&c.name) == name).count() > 1
        });
        // Only Atlas's own model brings a limit. The planner's steps are names, so there the words decide for all.
        let own = ask == Ask::Request && v.get("sure").is_some();
        let less = !own
            && hit
                .is_some_and(|h| names_less(ask, what, &h.name) || names_more(ask, what, &h.name));
        let old = hit.is_some_and(|h| before.has(s, h));
        // The rule that says it is another thing than what was asked for.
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

    /// Ask the child `line` and wait for its answer, at most `most`.
    fn round_trip(
        &mut self,
        mut line: Value,
        most: Duration,
        cancel: &AtomicBool,
    ) -> Option<Value> {
        let run = self.run.as_mut()?;
        if !run.came_up() {
            // Still loading: the planner takes this one.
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

/// The answer to question `id`, when `line` is that.
fn answers(line: &str, id: u64) -> Option<Value> {
    serde_json::from_str::<Value>(line)
        .ok()
        .filter(|v| v.get("id").and_then(Value::as_u64) == Some(id))
}

fn spawn(engine: &Engine, data_dir: &Path) -> std::io::Result<Running> {
    let log = data_dir.join("logs/hand.log");
    let mut child = (engine.start)(&folder(data_dir), SCRIPT, &log)?;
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
