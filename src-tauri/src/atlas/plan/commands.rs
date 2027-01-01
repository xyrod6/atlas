//! What a question "with commands" offers: the controls, with some of them named or left out, and at most eight
//! lines for commands of the menu bar and keys. Only a model that was trained on such questions is asked them (its
//! atlas.json says `"commands": true`). It matches, byte for byte, the `choices` function that built the training
//! data: a word changed here means training again. Of a screen with more controls than there are letters for them
//! that no longer holds: training took the first ones, Atlas takes those of the request (`steps::picked`).
//! `commands_tests.rs` is the spec.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use super::menu::Command;
use super::steps::{clean, cut, in_order, one_search_field, re, Shown};
use crate::atlas::model::{AppRef, Node};

/// The most lines for commands and keys.
const MOST: usize = 8;
/// The most further commands where there are letters left (`fill`). On 1319 questions the hand's model answered
/// rightly and surely, these cost 1.2 % of them when listed behind the others, and 2 % among them in menu order.
const EXTRA: usize = 24;
/// Every app has these, by name or by the keys that are theirs everywhere (hide, hide the others, quit, minimize).
const STANDARD: [&str; 3] = ["Enter Full Screen", "Start Dictation", "Emoji & Symbols"];
const STANDARD_KEYS: [&str; 4] = ["cmd+h", "cmd+alt+h", "cmd+q", "cmd+m"];
/// The everyday commands, the most wanted first; "New" stands for every "New …".
const CORE: [&str; 15] = [
    "Save",
    "New",
    "Open",
    "Find",
    "Find and Replace",
    "Get Info",
    "Show Reminder Info",
    "Mark as Completed",
    "Copy",
    "Paste",
    "Paste Item",
    "Move Item Here",
    "Move to Trash",
    "Delete",
    "Enclosing Folder",
];
const NEVER: [&str; 13] = [
    "Close",
    "Close All",
    "Print",
    "Show Spelling and Grammar",
    "Check Document Now",
    "Attach File",
    "Add Link",
    "Insert Divider Line",
    "New Tab",
    "Open in New Tab",
    "New Finder Window",
    "Note List Search",
    "Previous Note",
];
/// Words of a request that no command is offered for.
const FILLER: &str =
    "a an and are as at be by for from go i in into is it make me my of on one or please so that \
    the then this to up with";
/// So many text fields named like a cell make the screen a spreadsheet.
const GRID: usize = 20;

pub(super) static CELL: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Z]{1,2}[0-9]{1,5}\z"));
static LETTERS: LazyLock<Regex> = LazyLock::new(|| re(r"[\p{L}\p{N}--\p{Nd}]{3,}"));
static WORD_SIGN: LazyLock<Regex> = LazyLock::new(|| re(r"[\p{L}\p{N}_]"));
/// What a command is about: `Copy “a.txt”`.
static QUOTED: LazyLock<Regex> = LazyLock::new(|| re(" [\u{201c}\"].*[\u{201d}\"]"));
static LINE_BREAK: LazyLock<Regex> =
    LazyLock::new(|| re(r"[\s\x1c-\x1f]*[\r\n\u{2028}\u{2029}]+[\s\x1c-\x1f]*"));

/// The app as the training named it: all of LibreOffice's screens there were spreadsheets.
pub fn app_name(app: &AppRef) -> &str {
    if app.bundle_id == "org.libreoffice.script" {
        "LibreOffice Calc"
    } else {
        &app.name
    }
}

/// A line break is a space here, where the older questions leave it out.
pub(super) fn on_one_line(s: &str) -> String {
    LINE_BREAK.replace_all(s, " ").into_owned()
}

/// `nodes` with such values, for `choices`.
pub fn with_values_on_one_line(nodes: &[Node]) -> Vec<Node> {
    let mut nodes = nodes.to_vec();
    for v in nodes.iter_mut().filter_map(|n| n.value.as_mut()) {
        *v = on_one_line(v);
    }
    nodes
}

/// The controls and the lines for the keyboard, in the order of the question, the controls also beyond the letters.
/// `nodes`: `with_values_on_one_line` of the screen; `menu` is only asked when no menu is open. `None`: it had no answer.
pub fn choices<'a>(
    all: Vec<Shown<'a>>,
    nodes: &'a [Node],
    ask: &str,
    menu: impl FnOnce() -> Option<Vec<Command>>,
) -> Option<(Vec<Shown<'a>>, Vec<Command>)> {
    let all = cells_first(named(all, nodes), ask);
    let opened = all.iter().any(|c| c.control.role == "AXMenuItem");
    let menu = if opened { Vec::new() } else { menu()? };
    let keyboard = commands(&all, opened, ask, menu);
    Some((in_order(all), keyboard))
}

/// A field without a name is called by what is in it: a file's name in a list. In a spreadsheet the cell of the
/// Name Box has the cursor, even if none says so.
pub(super) fn named<'a>(all: Vec<Shown<'a>>, nodes: &'a [Node]) -> Vec<Shown<'a>> {
    let mut all = one_search_field(all);
    for c in &mut all {
        c.control.node = &nodes[c.control.node.id.0 as usize];
        c.control.name = on_one_line(&c.control.name);
        if c.control.role == "AXTextField" && c.name().is_empty() {
            c.control.name = cut(&c.value(), 80);
        }
    }
    if grid(&all).is_empty() || all.iter().any(|c| c.focused) {
        return all;
    }
    if let Some(at) = name_box(&all).map(|c| c.control.name.clone()) {
        for c in &mut all {
            c.focused = c.control.role == "AXTextField" && c.control.name == at;
        }
    }
    all
}

/// The cells of a spreadsheet's screen; none if it is no such screen.
fn grid<'b, 'a>(all: &'b [Shown<'a>]) -> Vec<&'b Shown<'a>> {
    let cell = |c: &&Shown| c.control.role == "AXTextField" && CELL.is_match(&c.control.name);
    let cells: Vec<_> = all.iter().filter(cell).collect();
    if cells.len() < GRID {
        return Vec::new();
    }
    cells
}

/// The control that holds the address of the cell with the cursor.
fn name_box<'b, 'a>(all: &'b [Shown<'a>]) -> Option<&'b Shown<'a>> {
    all.iter().find(|c| {
        c.control.role == "AXComboBox"
            && CELL.is_match(&c.control.name)
            && c.control.node.value.as_ref() == Some(&c.control.name)
    })
}

/// Of a spreadsheet's cells only those whose address or content stands in the request, and the one with the
/// cursor; then the Name Box, then the other controls.
fn cells_first<'a>(all: Vec<Shown<'a>>, ask: &str) -> Vec<Shown<'a>> {
    let cells = grid(&all);
    if cells.is_empty() {
        return all;
    }
    let every: HashSet<_> = cells.iter().map(|c| c.control.node.id).collect();
    let asked = |c: &&&Shown| {
        let value = c.control.node.value.as_deref().unwrap_or_default();
        c.focused || stands_in(ask, &c.control.name) || stands_in(ask, value)
    };
    let mut out: Vec<Shown> = cells
        .iter()
        .filter(asked)
        .map(|c| Shown::clone(c))
        .collect();
    let at = name_box(&all).cloned();
    out.extend(at.clone());
    out.extend(all.into_iter().filter(|c| {
        let twin = at.as_ref().is_some_and(|b| {
            let area = c.control.role == "AXTextArea" && !c.focused;
            c.control.name == b.control.name && (c.control.node.id == b.control.node.id || area)
        });
        !every.contains(&c.control.node.id) && !twin
    }));
    out
}

/// Whether `text` stands in the request as whole words, the case of its first letter aside.
fn stands_in(ask: &str, text: &str) -> bool {
    let text = text.trim();
    let Some(first) = text.chars().next() else {
        return false;
    };
    let rest = &text[first.len_utf8()..];
    let in_word =
        |c: Option<char>| c.is_some_and(|c| WORD_SIGN.is_match(c.encode_utf8(&mut [0; 4])));
    ask.char_indices().any(|(at, c)| {
        let after = &ask[at + c.len_utf8()..];
        (first.to_lowercase().any(|f| f == c) || first.to_uppercase().any(|f| f == c))
            && after.starts_with(rest)
            && !in_word(ask[..at].chars().next_back())
            && !in_word(after[rest.len()..].chars().next())
    })
}

/// A command's name without the thing it names and the ellipsis.
pub fn plain(name: &str) -> String {
    QUOTED
        .replace_all(name, "")
        .trim_end_matches('\u{2026}')
        .to_string()
}

/// The first letters of the words that say what is wanted.
fn wanted(s: &str) -> HashSet<String> {
    let s = s.to_lowercase();
    LETTERS
        .find_iter(&s)
        .map(|w| w.as_str())
        .filter(|w| !FILLER.split_whitespace().any(|f| f == *w))
        .map(|w| cut(w, 4))
        .collect()
}

/// Return and Escape where they apply, and before them the commands that are enabled: first those that share a word
/// with the request, then the everyday ones, and no others; shown in the order of the menu bar.
fn commands(all: &[Shown], opened: bool, ask: &str, menu: Vec<Command>) -> Vec<Command> {
    let key = |name: &str, shortcut: &str| Command {
        name: name.to_string(),
        shortcut: shortcut.to_string(),
        enabled: true,
        menu: String::new(),
        path: Vec::new(),
    };
    let mut keys = Vec::new();
    if !opened
        && all
            .iter()
            .any(|c| c.control.node.selected || (c.focused && c.is_field()))
    {
        keys.push(key("Return", "return"));
    }
    let cancel = |c: &Shown| c.control.role == "AXButton" && c.name() == "Cancel";
    if opened || all.iter().any(cancel) {
        keys.push(key("Escape", "escape"));
    }
    let mut fit: Vec<_> = ranked(menu, ask)
        .into_iter()
        .filter(|(rank, _)| !rank.0 || rank.1 < CORE.len())
        .collect();
    fit.sort_by_key(|(rank, _)| *rank);
    fit.truncate(MOST - keys.len());
    fit.sort_by_key(|((_, _, i), _)| *i);
    fit.into_iter().map(|(_, c)| c).chain(keys).collect()
}

/// The commands of the menu bar that can be offered at all, each with whether it shares no word with the request,
/// its place in `CORE` and its place in the bar.
fn ranked(menu: Vec<Command>, ask: &str) -> Vec<((bool, usize, usize), Command)> {
    let (mut names, mut shortcuts) = (HashSet::new(), HashSet::new());
    let mut all = Vec::new();
    let asked = wanted(ask);
    for (i, c) in menu.into_iter().enumerate() {
        let c = Command {
            name: clean(&c.name),
            ..c
        };
        if !c.enabled || !can_be_pressed(&c.shortcut) {
            continue;
        }
        if names.contains(&c.name) || shortcuts.contains(&c.shortcut) {
            continue;
        }
        names.insert(c.name.clone());
        shortcuts.insert(c.shortcut.clone());
        let name = plain(&c.name);
        let everyday = if name.starts_with("New ") {
            "New"
        } else {
            &name
        };
        let core = CORE.iter().position(|x| *x == everyday);
        let other = wanted(&name).is_disjoint(&asked);
        if !NEVER.contains(&name.as_str()) {
            all.push(((other, core.unwrap_or(CORE.len()), i), c));
        }
    }
    all
}

/// Adds to `keyboard`, the lines of `choices`, up to `room` more commands of `menu`, behind the others and before
/// Return and Escape; returns how many. First those that did not fit although they share a word with the request or
/// are everyday ones, then those of the app's own menus, then the rest of File and Edit; of those without such a word
/// none that is `never_filled`. No part of the training's `choices`: the training code has to do the same.
pub fn fill(keyboard: &mut Vec<Command>, menu: Vec<Command>, ask: &str, room: usize) -> usize {
    let is_key = |c: &&Command| c.menu.is_empty() && ["return", "escape"].contains(&&*c.shortcut);
    let at = keyboard.len() - keyboard.iter().rev().take_while(is_key).count();
    let have = |c: &Command| {
        let same = |k: &Command| k.name == c.name || k.shortcut == c.shortcut;
        keyboard.iter().any(same)
    };
    let mut more: Vec<_> = ranked(menu, ask)
        .into_iter()
        .filter(|(_, c)| !have(c) && !STANDARD_KEYS.contains(&c.shortcut.as_str()))
        .filter(|((other, ..), c)| !other || !never_filled(&c.shortcut))
        .filter(|(_, c)| !STANDARD.contains(&plain(&c.name).as_str()))
        .collect();
    more.sort_by_key(|((other, core, i), c)| {
        let fits = !other || *core < CORE.len();
        let shared = ["File", "Edit"].contains(&c.menu.as_str());
        (!fits, *other, !fits && shared, *core, *i)
    });
    more.truncate(room.min(EXTRA));
    let added = more.len();
    keyboard.splice(at..at, more.into_iter().map(|(_, c)| c));
    added
}

/// At most so many entries without a shortcut.
const BY_PATH: usize = 4;

/// A menu that hands on or takes away: a title under it says only what, where to or to whom.
const ASTRAY_UNDER: [&str; 12] = [
    "move", "copy", "share", "revert", "clear", "reset", "delete", "remove", "send", "export",
    "archive", "sign out",
];
/// What the runtime's words do not have, so that nothing else would ask about it.
const ASTRAY: [&str; 2] = ["move", "revert"];

/// Whether a title of `path` leads to where something is lost or handed on; the deeds among its words are `press`'s.
fn leads_astray(path: &[String]) -> bool {
    let says = |title: &String, any: &[&str]| {
        let title = title.to_lowercase();
        let all: Vec<&str> = LETTERS.find_iter(&title).map(|w| w.as_str()).collect();
        let all = format!(" {} ", all.join(" "));
        any.iter().any(|w| all.contains(&format!(" {w} ")))
    };
    path.split_last().is_some_and(|(last, above)| {
        says(last, &ASTRAY) || above.iter().any(|t| says(t, &ASTRAY_UNDER))
    })
}

/// Adds to `keyboard`, behind all its lines, up to `room` entries of `menu` that have no shortcut and share a word with
/// the request, those that share the most first chosen; returns how many. For a model that learned them (`menus`).
/// Without a key nothing but its words says what an entry does, and those can only be judged in English.
pub fn by_path(keyboard: &mut Vec<Command>, menu: Vec<Command>, ask: &str, room: usize) -> usize {
    if !menu
        .iter()
        .any(|c| ["File", "Edit"].contains(&c.menu.as_str()))
    {
        return 0;
    }
    let mut asked = wanted(ask);
    // They say what to do, not what with.
    asked.retain(|w| w != "show" && w != "open");
    let named = |c: &Command| plain(&clean(&c.name));
    // Of two of one name nobody can tell which is meant.
    let mut times: HashMap<String, usize> = HashMap::new();
    for c in menu.iter().filter(|c| c.enabled) {
        *times.entry(named(c)).or_default() += 1;
    }
    let mut fit: Vec<_> = menu
        .into_iter()
        .enumerate()
        .filter(|(_, c)| c.enabled && !c.path.is_empty() && !leads_astray(&c.path))
        .filter_map(|(i, c)| {
            let name = named(&c);
            let shared = wanted(&name).intersection(&asked).count();
            let fits = shared > 0
                && times.get(&name) == Some(&1)
                && !NEVER.contains(&name.as_str())
                && !STANDARD.contains(&name.as_str());
            let name = clean(&c.name);
            fits.then_some((shared, i, Command { name, ..c }))
        })
        .collect();
    fit.sort_by_key(|(shared, i, _)| (Reverse(*shared), *i));
    fit.truncate(room.min(BY_PATH));
    fit.sort_by_key(|(_, i, _)| *i);
    let added = fit.len();
    keyboard.extend(fit.into_iter().map(|(_, _, c)| c));
    added
}

/// The keys that close, quit, take back, cut, delete, print and eject: whatever a command of these is called, and in
/// whatever language, it is not filled in for a request that has no word of it. cmd+y looks at a file in Finder and
/// takes back an undo elsewhere.
pub(super) fn never_filled(shortcut: &str) -> bool {
    let (mods, key) = shortcut.rsplit_once('+').unwrap_or(("", shortcut));
    let cmd = mods.split('+').any(|m| m == "cmd");
    cmd && ["w", "q", "delete", "backspace", "forwarddelete"].contains(&key)
        || [
            "delete",
            "forwarddelete",
            "cmd+p",
            "cmd+x",
            "cmd+y",
            "cmd+z",
            "cmd+shift+z",
            "cmd+e",
        ]
        .contains(&shortcut)
}

/// Not plus and minus, nor a letter without cmd, ctrl or alt: that is one with the globe key.
fn can_be_pressed(shortcut: &str) -> bool {
    let (mods, key) = shortcut.rsplit_once('+').unwrap_or(("", shortcut));
    let held = mods.split('+').any(|m| ["cmd", "ctrl", "alt"].contains(&m));
    !["plus", "minus"].contains(&key) && (held || key.chars().count() > 1)
}
