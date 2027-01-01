//! Local resolver: short utterances to an action without a model. Whatever the grammar does not cover
//! goes to the planner.

use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

use super::action::{Action, KeyCombo, ResolvedAction};
use super::actuate::{in_row, is_text_role, Anchor};
use super::capture::Word as ReadWord;
use super::model::{Identity, Node, NodeId, Rect, Snapshot};
use super::runtime::{facts_of, names_of, node_at, CONTAINER_ROLES};
use super::safety::{is_risky_label, is_risky_text};
use super::web_apps::address_of;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Stop,
    Wait,
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ordinal {
    Nth(u32),
    Last,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleClass {
    Button,
    Link,
    Row,
    Tab,
    Checkbox,
    TextInput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    pub label: String,
    pub role: Option<RoleClass>,
    pub ordinal: Option<Ordinal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    Control(Control),
    Click(Target),
    RightClick(Target),
    Type {
        text: String,
        into: Option<Target>,
    },
    Scroll {
        dir: Dir,
        pages: u8,
    },
    Menu {
        path: Vec<String>,
    },
    OpenApp {
        name: String,
    },
    OpenUrl {
        url: String,
    },
    Key(KeyCombo),
    /// `window: false` is the whole screen.
    Screenshot {
        window: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Resolution {
    Control(Control),
    Local(ResolvedAction),
    Ambiguous(Vec<NodeId>),
    NoMatch,
    NeedsPlanner,
}

const MAX_WORDS: usize = 12;
const FILLERS: [&str; 8] = ["please", "um", "uh", "uhh", "er", "hmm", "just", "kindly"];
const FILLERS_MORE: [&str; 1] = ["hey"];
/// Skipped before the verb only: inside a command "and" or "now" may belong to a name or a label.
const LEAD_FILLERS: [&str; 7] = ["so", "okay", "ok", "now", "and", "well", "alright"];
/// Longest first.
const LEAD_INS: [&[&str]; 8] = [
    &["would", "you", "mind"],
    &["is", "it", "possible", "to"],
    &["can", "you"],
    &["could", "you"],
    &["would", "you"],
    &["will", "you"],
    &["can", "we"],
    &["could", "we"],
];
const JOINS: [&[&str]; 4] = [
    &["then"],
    &["i", "want", "you", "to"],
    &["id", "like", "you", "to"],
    &["i", "would", "like", "you", "to"],
];
const ARTICLES: [&str; 3] = ["a", "an", "the"];
const CLICK_VERBS: [&str; 6] = ["click", "press", "tap", "select", "choose", "pick"];
const MENU_VERBS: [&str; 4] = ["click", "select", "choose", "pick"];

fn is_filler(w: &str) -> bool {
    w.is_empty() || FILLERS.contains(&w) || FILLERS_MORE.contains(&w)
}

const ADDRESS_NAMES: [&str; 2] = ["atlas", "atlas"];
/// May come right before the name.
const ADDRESS_LEADS: [&str; 3] = ["hey", "ok", "okay"];

fn first_token(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    match s.find(char::is_whitespace) {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    }
}

/// Without ASR punctuation, lower-cased.
fn bare(token: &str) -> String {
    token
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// Drops a spoken address at the very start only: "open Atlas Maps" keeps the word.
pub fn strip_address(t: &str) -> &str {
    let (a, after) = first_token(t);
    let a = bare(a);
    if ADDRESS_NAMES.contains(&a.as_str()) {
        return after.trim_start();
    }
    if ADDRESS_LEADS.contains(&a.as_str()) {
        let (b, after_b) = first_token(after);
        if ADDRESS_NAMES.contains(&bare(b).as_str()) {
            return after_b.trim_start();
        }
    }
    t.trim_start()
}

/// Only the name was said: not a command.
pub fn is_address_only(t: &str) -> bool {
    let t = t.trim_start();
    let rest = strip_address(t);
    rest.len() < t.len() && rest.trim_matches(|c: char| !c.is_alphanumeric()).is_empty()
}

/// Not part of `Intent`: these words mean nothing without the session memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowUp {
    /// Carry on with the interrupted task.
    Continue,
    /// The planner reads the session memory.
    Again,
}

/// Only the whole utterance counts.
pub fn parse_follow_up(text: &str) -> Option<FollowUp> {
    let words: Vec<String> = strip_address(text)
        .split_whitespace()
        .map(bare)
        .filter(|w| !w.is_empty() && w != "please")
        .collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["continue"] | ["carry", "on"] | ["go", "on"] | ["keep", "going"] => {
            Some(FollowUp::Continue)
        }
        ["again"]
        | ["repeat"]
        | ["repeat", "that"]
        | ["retry"]
        | ["try", "again"]
        | ["next"]
        | ["undo"]
        | ["undo", "that"] => Some(FollowUp::Again),
        _ => None,
    }
}

/// `raw` as said, `orig` without ASR punctuation, `lower` also lower-cased.
pub(super) struct Word {
    pub(super) raw: String,
    orig: String,
    pub(super) lower: String,
}

impl Word {
    pub(super) fn new(raw: &str) -> Word {
        let orig: String = raw
            .chars()
            .filter(|c| !".,!?;:\"'()“”‘’…".contains(*c))
            .collect();
        let lower = orig.to_lowercase();
        Word {
            raw: raw.to_string(),
            orig,
            lower,
        }
    }

    /// "right-click" is two words.
    fn split(raw: &str) -> Vec<Word> {
        let w = Word::new(raw);
        if w.lower == "right-click" {
            vec![Word::new("right"), Word::new("click")]
        } else {
            vec![w]
        }
    }
}

fn ordinal(w: &str) -> Option<Ordinal> {
    const NAMES: [&str; 10] = [
        "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
        "tenth",
    ];
    if w == "last" {
        return Some(Ordinal::Last);
    }
    if let Some(i) = NAMES.iter().position(|n| *n == w) {
        return Some(Ordinal::Nth(i as u32 + 1));
    }
    let digits = w
        .strip_suffix("st")
        .or_else(|| w.strip_suffix("nd"))
        .or_else(|| w.strip_suffix("rd"))
        .or_else(|| w.strip_suffix("th"))?;
    match digits.parse::<u32>() {
        Ok(n @ 1..=10) if digits.len() <= 2 => Some(Ordinal::Nth(n)),
        _ => None,
    }
}

fn role_noun(w: &str) -> Option<RoleClass> {
    Some(match w {
        "button" | "buttons" => RoleClass::Button,
        "link" | "links" => RoleClass::Link,
        "tab" | "tabs" => RoleClass::Tab,
        "checkbox" => RoleClass::Checkbox,
        "field" | "textbox" | "input" => RoleClass::TextInput,
        "email" | "emails" | "message" | "messages" | "result" | "results" | "row" | "rows"
        | "item" | "items" => RoleClass::Row,
        _ => return None,
    })
}

/// The first ordinal and role noun are lifted out; the rest is the label.
fn parse_target(words: &[&str]) -> Option<Target> {
    let mut label: Vec<&str> = Vec::new();
    let (mut role, mut ord) = (None, None);
    for w in words.iter().filter(|w| !ARTICLES.contains(*w)) {
        if ord.is_none() {
            if let Some(o) = ordinal(w) {
                ord = Some(o);
                continue;
            }
        }
        if role.is_none() {
            if let Some(r) = role_noun(w) {
                role = Some(r);
                continue;
            }
        }
        label.push(w);
    }
    if label.is_empty() && role.is_none() && ord.is_none() {
        return None;
    }
    Some(Target {
        label: label.join(" "),
        role,
        ordinal: ord,
    })
}

fn number(w: &str) -> Option<u32> {
    const NAMES: [&str; 20] = [
        "one",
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
    ];
    NAMES
        .iter()
        .position(|n| *n == w)
        .map(|i| i as u32 + 1)
        .or_else(|| w.parse().ok())
}

fn parse_scroll(rest: &[&str]) -> Option<Intent> {
    let dir = match *rest.first()? {
        "up" => Dir::Up,
        "down" => Dir::Down,
        "left" => Dir::Left,
        "right" => Dir::Right,
        _ => return None,
    };
    let pages = match &rest[1..] {
        [] | ["a", "little" | "bit"] => 1,
        ["a", "lot"] => 5,
        [n] | [n, "page" | "pages"] => number(n)?.clamp(1, 20),
        _ => return None,
    };
    Some(Intent::Scroll {
        dir,
        pages: pages as u8,
    })
}

fn parse_control(w: &[&str]) -> Option<Control> {
    Some(match w {
        ["stop"] | ["stop", "it"] | ["cancel"] | ["never", "mind"] | ["nevermind"] => Control::Stop,
        ["wait"] | ["hold", "on"] => Control::Wait,
        ["yes"] | ["yeah"] | ["yep"] | ["go", "ahead"] | ["do", "it"] => Control::Yes,
        ["no"] | ["nope"] | ["no", "thanks"] => Control::No,
        // Apostrophes are already dropped.
        ["dont"] | ["do", "not"] | ["dont", "do", "it"] | ["do", "not", "do", "it"] => Control::No,
        _ => return None,
    })
}

/// "... and press enter": the planner tells such a tail from text to type.
fn has_key_tail(words: &[Word]) -> bool {
    const KEYS: [&str; 7] = ["enter", "return", "tab", "escape", "esc", "space", "delete"];
    words.windows(2).enumerate().any(|(i, w)| {
        i + 3 + usize::from(words.get(i + 2).is_some_and(|w| w.lower == "the")) == words.len()
            && matches!(w[0].lower.as_str(), "and" | "then")
            && matches!(w[1].lower.as_str(), "press" | "hit" | "push" | "tap")
            && words
                .last()
                .is_some_and(|k| KEYS.contains(&k.lower.as_str()))
    })
}

/// The text is verbatim.
fn parse_type(after: &[Word]) -> Option<Intent> {
    if has_key_tail(after) {
        return None;
    }
    let mut text_end = after.len();
    let mut into = None;
    if let Some(j) = after
        .iter()
        .rposition(|w| matches!(w.lower.as_str(), "in" | "into"))
        .filter(|j| *j >= 1)
    {
        let tail: Vec<&str> = after[j + 1..].iter().map(|w| w.lower.as_str()).collect();
        if (1..=3).contains(&tail.len()) {
            if let Some(t) = parse_target(&tail) {
                text_end = j;
                into = Some(t);
            }
        }
    }
    let text = after[..text_end]
        .iter()
        .map(|w| w.raw.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let text = text.trim_end_matches(['.', '!', '?']).trim().to_string();
    (!text.is_empty()).then_some(Intent::Type { text, into })
}

/// Path is `[menu, item]`.
fn parse_menu(rest: &[&Word]) -> Option<Intent> {
    let from = rest.iter().position(|w| w.lower == "from")?;
    if rest.last()?.lower != "menu" || from + 1 >= rest.len() {
        return None;
    }
    let item: Vec<&str> = rest[..from].iter().map(|w| w.orig.as_str()).collect();
    let mut menu: Vec<&Word> = rest[from + 1..rest.len() - 1].to_vec();
    if menu.first().is_some_and(|w| w.lower == "the") {
        menu.remove(0);
    }
    if item.is_empty() || menu.is_empty() {
        return None;
    }
    let menu: Vec<&str> = menu.iter().map(|w| w.orig.as_str()).collect();
    Some(Intent::Menu {
        path: vec![menu.join(" "), item.join(" ")],
    })
}

fn parse_command(rest: &[&Word]) -> Option<Intent> {
    let lowers: Vec<&str> = rest.iter().map(|w| w.lower.as_str()).collect();
    if let Some(c) = parse_control(&lowers) {
        return Some(Intent::Control(c));
    }
    if let Some(i) = parse_shortcut(&lowers)
        .or_else(|| parse_key(&lowers))
        .or_else(|| parse_search(rest))
        .or_else(|| parse_screenshot(&lowers))
    {
        return Some(i);
    }
    let verb = *lowers.first()?;
    let args = &lowers[1..];
    match verb {
        "scroll" => parse_scroll(args),
        "right" if args.first() == Some(&"click") => {
            parse_target(&args[1..]).map(Intent::RightClick)
        }
        v if CLICK_VERBS.contains(&v) => {
            if MENU_VERBS.contains(&v) {
                if let Some(menu) = parse_menu(&rest[1..]) {
                    return Some(menu);
                }
            }
            let args = args.strip_prefix(&["on"]).unwrap_or(args);
            parse_target(args).map(Intent::Click)
        }
        "open" => {
            let first = args.iter().find(|w| !ARTICLES.contains(*w))?;
            if ordinal(first).is_some() || role_noun(first).is_some() {
                return parse_target(args).map(Intent::Click);
            }
            if has_compound_tail(args) {
                // A URL with more asked after it.
                return parse_app(&rest[1..]);
            }
            parse_url(&rest[1..]).or_else(|| parse_app(&rest[1..]))
        }
        "go" if args.first() == Some(&"to") => {
            if has_compound_tail(args) {
                return None;
            }
            parse_url(&rest[2..])
        }
        "visit" | "browse" => {
            if has_compound_tail(args) {
                return None;
            }
            parse_url(&rest[1..])
        }
        "launch" => parse_app(&rest[1..]),
        "switch" if args.first() == Some(&"to") => parse_app(&rest[2..]),
        _ => None,
    }
}

/// (phrases without pointing words, key, cmd, shift, ctrl)
const SHORTCUTS: &[(&[&str], &str, bool, bool, bool)] = &[
    (&["copy"], "c", true, false, false),
    (&["paste"], "v", true, false, false),
    (&["cut"], "x", true, false, false),
    (&["undo"], "z", true, false, false),
    (&["redo"], "z", true, true, false),
    (&["select all"], "a", true, false, false),
    (
        &["save", "save file", "save document"],
        "s",
        true,
        false,
        false,
    ),
    (&["new tab", "open new tab"], "t", true, false, false),
    (&["close tab", "close window"], "w", true, false, false),
    (
        &[
            "reopen tab",
            "reopen closed tab",
            "reopen last tab",
            "reopen last closed tab",
        ],
        "t",
        true,
        true,
        false,
    ),
    (&["next tab"], "tab", false, false, true),
    (&["previous tab"], "tab", false, true, true),
    (&["new window", "open new window"], "n", true, false, false),
    (
        &["reload", "refresh", "reload page", "refresh page"],
        "r",
        true,
        false,
        false,
    ),
    (&["back", "go back"], "[", true, false, false),
    (&["forward", "go forward"], "]", true, false, false),
    (&["find", "find on page"], "f", true, false, false),
    (&["zoom in"], "=", true, false, false),
    (&["zoom out"], "-", true, false, false),
    (&["reset zoom", "actual size"], "0", true, false, false),
    (
        &["minimize", "minimise", "minimize window", "minimise window"],
        "m",
        true,
        false,
        false,
    ),
    (
        &[
            "full screen",
            "fullscreen",
            "go full screen",
            "enter full screen",
            "exit full screen",
            "toggle full screen",
        ],
        "f",
        true,
        false,
        true,
    ),
    (&["quit", "quit app"], "q", true, false, false),
    (&["scroll to top", "go to top"], "home", false, false, false),
    (
        &["scroll to bottom", "go to bottom"],
        "end",
        false,
        false,
        false,
    ),
];

/// Drops words that only point, and a closing "for me" or "now".
fn core_words<'a>(lowers: &[&'a str]) -> Vec<&'a str> {
    let mut w: Vec<&str> = lowers
        .iter()
        .copied()
        .filter(|w| !ARTICLES.contains(w) && !["this", "that", "it", "current"].contains(w))
        .collect();
    loop {
        let n = w.len();
        if n >= 2 && w[n - 2] == "for" && w[n - 1] == "me" {
            w.truncate(n - 2);
        } else if n >= 2 && w[n - 1] == "now" {
            w.truncate(n - 1);
        } else {
            return w;
        }
    }
}

fn combo(key: &str, cmd: bool, shift: bool, ctrl: bool) -> KeyCombo {
    KeyCombo {
        key: key.to_string(),
        cmd,
        shift,
        ctrl,
        ..KeyCombo::default()
    }
}

fn parse_shortcut(lowers: &[&str]) -> Option<Intent> {
    let said = core_words(lowers).join(" ");
    SHORTCUTS
        .iter()
        .find(|(phrases, ..)| phrases.contains(&said.as_str()))
        .map(|(_, key, cmd, shift, ctrl)| Intent::Key(combo(key, *cmd, *shift, *ctrl)))
}

/// A letter or digit counts only after a modifier: "press seven" is a button name.
fn parse_key(lowers: &[&str]) -> Option<Intent> {
    let (verb, rest) = lowers.split_first()?;
    if !["press", "hit"].contains(verb) {
        return None;
    }
    let mut w: Vec<&str> = rest
        .iter()
        .copied()
        .filter(|w| !ARTICLES.contains(w))
        .collect();
    if w.last() == Some(&"key") {
        w.pop();
    }
    let mut k = KeyCombo::default();
    let mut i = 0;
    while let Some(m) = w.get(i) {
        match *m {
            "command" | "cmd" => k.cmd = true,
            "shift" => k.shift = true,
            "control" | "ctrl" => k.ctrl = true,
            "option" | "opt" | "alt" => k.opt = true,
            _ => break,
        }
        i += 1;
    }
    let modified = k.cmd || k.ctrl || k.opt || k.shift;
    let name: Vec<&str> = w[i..].iter().copied().filter(|w| *w != "arrow").collect();
    let key = match name.as_slice() {
        ["escape" | "esc"] => "escape".to_string(),
        ["enter"] => "enter".to_string(),
        ["return"] => "return".to_string(),
        ["tab"] => "tab".to_string(),
        ["space" | "spacebar"] | ["space", "bar"] => "space".to_string(),
        ["delete"] => "delete".to_string(),
        ["backspace"] => "backspace".to_string(),
        [d @ ("up" | "down" | "left" | "right" | "home" | "end")] => d.to_string(),
        ["page", d @ ("up" | "down")] => format!("page{d}"),
        [f] if f.len() <= 3
            && f.starts_with('f')
            && f[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) =>
        {
            f.to_string()
        }
        [c] if modified
            && c.chars().count() == 1
            && c.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            c.to_string()
        }
        _ => return None,
    };
    k.key = key;
    Some(Intent::Key(k))
}

fn query_encode(q: &str) -> String {
    let mut out = String::new();
    for b in q.bytes() {
        match b {
            b' ' => out.push('+'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A bare "search for X" may mean the app's own search field, so an engine has to be named.
fn parse_search(rest: &[&Word]) -> Option<Intent> {
    let l: Vec<&str> = rest.iter().map(|w| w.lower.as_str()).collect();
    let engine_of = |w: &[&str]| -> Option<bool> {
        // true: YouTube.
        match w
            .iter()
            .copied()
            .filter(|w| !ARTICLES.contains(w))
            .collect::<Vec<_>>()
            .as_slice()
        {
            ["google" | "web" | "internet"] => Some(false),
            ["youtube"] => Some(true),
            _ => None,
        }
    };
    let (youtube, from, to) = match l.as_slice() {
        ["google", _, ..] => (false, 1, l.len()),
        ["search", ..] if l.iter().position(|w| *w == "for").is_some_and(|f| f > 1) => {
            let f = l.iter().position(|w| *w == "for")?;
            (engine_of(&l[1..f])?, f + 1, l.len())
        }
        ["search", "for", ..] | ["look", "up", ..] => {
            let on = l.iter().rposition(|w| *w == "on").filter(|&j| j > 2)?;
            (engine_of(&l[on + 1..])?, 2, on)
        }
        _ => return None,
    };
    let query = rest[from..to]
        .iter()
        .map(|w| w.orig.as_str())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if query.is_empty() {
        return None;
    }
    let url = if youtube {
        format!(
            "https://www.youtube.com/results?search_query={}",
            query_encode(&query)
        )
    } else {
        format!("https://www.google.com/search?q={}", query_encode(&query))
    };
    Some(Intent::OpenUrl { url })
}

fn parse_screenshot(lowers: &[&str]) -> Option<Intent> {
    let mut w: Vec<&str> = lowers
        .iter()
        .copied()
        .filter(|w| !ARTICLES.contains(w))
        .collect();
    if w.first()
        .is_some_and(|v| ["take", "grab", "make"].contains(v))
    {
        w.remove(0);
    }
    let rest = match w.as_slice() {
        ["screenshot", rest @ ..] | ["screen", "shot", rest @ ..] => rest,
        _ => return None,
    };
    let rest = rest.strip_prefix(&["of"]).unwrap_or(rest);
    let rest: Vec<&str> = rest
        .iter()
        .copied()
        .filter(|w| !["this", "whole", "entire", "full"].contains(w))
        .collect();
    match rest.as_slice() {
        [] | ["screen"] => Some(Intent::Screenshot { window: false }),
        ["window"] => Some(Intent::Screenshot { window: true }),
        _ => None,
    }
}

/// Run together, "youtube.com and play lofi" would become one glued host.
fn has_compound_tail(words: &[&str]) -> bool {
    words
        .iter()
        .position(|w| *w == "and")
        .is_some_and(|i| i + 1 < words.len())
}

/// Typed or spoken ("youtube dot com").
fn parse_url(rest: &[&Word]) -> Option<Intent> {
    let mut rest = rest;
    if rest
        .first()
        .is_some_and(|w| w.lower == "up" || ARTICLES.contains(&w.lower.as_str()))
    {
        rest = &rest[1..];
    }
    let n = rest.len();
    if n >= 2 && rest[n - 2].lower == "for" && rest[n - 1].lower == "me" {
        rest = &rest[..n - 2];
    }
    let raw: Vec<&str> = rest
        .iter()
        .map(|w| w.raw.trim_end_matches(['.', ',', '!', '?']))
        .collect();
    if let [one] = raw.as_slice() {
        let l = one.to_lowercase();
        if (l.starts_with("https://") || l.starts_with("http://")) && one.len() > 8 {
            return Some(Intent::OpenUrl {
                url: one.to_string(),
            });
        }
    }
    let joined = raw
        .iter()
        .map(|w| {
            if w.eq_ignore_ascii_case("dot") {
                "."
            } else {
                w
            }
        })
        .collect::<String>();
    let (host, path) = match joined.find('/') {
        Some(i) => (joined[..i].to_lowercase(), &joined[i..]),
        None => (joined.to_lowercase(), ""),
    };
    let labels: Vec<&str> = host.split('.').collect();
    let tld = labels.last()?;
    let ok = labels.len() >= 2
        && labels
            .iter()
            .all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && (2..=24).contains(&tld.len())
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && !path.chars().any(char::is_whitespace);
    ok.then(|| Intent::OpenUrl {
        url: format!("https://{host}{path}"),
    })
}

fn parse_app(rest: &[&Word]) -> Option<Intent> {
    // A compound request is the planner's; apps with "and" in their name are rare.
    if rest.iter().rev().skip(1).any(|w| w.lower == "and") {
        return None;
    }
    // "open up the Chrome app for me now"
    let mut rest = rest;
    if rest.first().is_some_and(|w| w.lower == "up") {
        rest = &rest[1..];
    }
    if rest
        .first()
        .is_some_and(|w| ARTICLES.contains(&w.lower.as_str()))
    {
        rest = &rest[1..];
    }
    loop {
        let n = rest.len();
        if n >= 2 && rest[n - 2].lower == "for" && rest[n - 1].lower == "me" {
            rest = &rest[..n - 2];
        } else if n >= 2 && ["now", "app", "application"].contains(&rest[n - 1].lower.as_str()) {
            rest = &rest[..n - 1];
        } else {
            break;
        }
    }
    let name = rest
        .iter()
        .map(|w| w.orig.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    (!name.is_empty()).then_some(Intent::OpenApp { name })
}

pub(super) fn verb_at(words: &[Word]) -> usize {
    after_leads(words, &LEAD_INS)
}

/// Also skips what joins it to the request before.
pub(super) fn joined_verb_at(words: &[Word]) -> usize {
    after_leads(words, &[&LEAD_INS[..], &JOINS].concat())
}

fn after_leads(words: &[Word], leads: &[&[&str]]) -> usize {
    let mut start = 0;
    while let Some(w) = words.get(start) {
        if is_filler(&w.lower) || LEAD_FILLERS.contains(&w.lower.as_str()) {
            start += 1;
        } else if let Some(phrase) = leads.iter().find(|p| {
            words
                .get(start..start + p.len())
                .is_some_and(|ws| ws.iter().zip(p.iter()).all(|(w, l)| w.lower == *l))
        }) {
            start += phrase.len();
        } else {
            break;
        }
    }
    start
}

/// A sentence that begins with an app to open: "open my notes and make a new one".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenFirst {
    /// Not checked to be an app.
    pub name: String,
    pub article: bool,
    /// "go to", "switch to" or "bring up": it may be a place in the app in front.
    pub place: bool,
    /// "and" or "then" came right after it: the name is over.
    pub joined: bool,
    pub rest: Vec<String>,
}

/// Only for an app opened while the user still speaks and the final after it.
pub fn parse_open_first(t: &str) -> Option<OpenFirst> {
    let words: Vec<Word> = strip_address(t).split_whitespace().map(Word::new).collect();
    let said: Vec<&Word> = words[verb_at(&words)..]
        .iter()
        .filter(|w| !is_filler(&w.lower))
        .collect();
    let lowers: Vec<&str> = said.iter().map(|w| w.lower.as_str()).collect();
    let (mut from, place) = match lowers.as_slice() {
        ["open" | "launch" | "start", "up", ..] => (2, false),
        ["open" | "launch" | "start", ..] => (1, false),
        ["switch" | "go", "to", ..] | ["bring", "up", ..] => (2, true),
        _ => return None,
    };
    let joins = |w: &&str| ["and", "then"].contains(w);
    let end = lowers[from..]
        .iter()
        .position(joins)
        .map_or(said.len(), |i| from + i);
    match lowers.get(from) {
        // "open a mail" is about a new one, not the app.
        Some(&"a" | &"an") => return None,
        Some(&"my") => from += 1,
        _ => {}
    }
    let Some(Intent::OpenApp { name }) = parse_app(&said[from..end]) else {
        return None;
    };
    let rest = lowers[end..]
        .iter()
        .skip_while(|w| joins(w) || LEAD_FILLERS.contains(w));
    Some(OpenFirst {
        name,
        article: lowers.get(from) == Some(&"the"),
        place,
        joined: end < said.len(),
        rest: rest.map(|w| w.to_string()).collect(),
    })
}

/// Only when `t` asks for the web app and nothing else.
pub(super) fn web_app_named(t: &str) -> Option<(&'static str, OpenFirst)> {
    let open = parse_open_first(t).filter(|o| !o.joined)?;
    Some((address_of(&open.name)?, open))
}

/// Takes something back or cannot be undone: nothing is opened before the whole sentence is known.
pub(super) const NOT_YET: [&str; 40] = [
    "dont",
    "not",
    "never",
    "nevermind",
    "hold",
    "no",
    "nope",
    "none",
    "without",
    "instead",
    "rather",
    "except",
    "unless",
    "until",
    "cannot",
    "cant",
    "wont",
    "shouldnt",
    "sorry",
    "actually",
    "mean",
    "wait",
    "stop",
    "cancel",
    "forget",
    "undo",
    "quit",
    "close",
    "kill",
    "empty",
    "trash",
    "clear",
    "discard",
    "reset",
    "order",
    "uninstall",
    "wipe",
    "overwrite",
    "shut",
    "restart",
];

/// Never at the name alone, as the next word may change the meaning. The caller waits for the first word of
/// `rest`, often where the user takes it back; anything later is out of reach.
pub fn parse_early_open(t: &str) -> Option<OpenFirst> {
    let held = t
        .split_whitespace()
        .any(|w| NOT_YET.contains(&Word::new(w).lower.as_str()));
    if held || is_risky_label(t) {
        return None;
    }
    let mut open = parse_open_first(t).filter(|o| o.joined)?;
    // "do not", "I mean": unclear before the next word.
    if matches!(open.rest.first().map(String::as_str), Some("do" | "i")) {
        open.rest.remove(0);
    }
    Some(open)
}

pub fn parse_utterance(t: &str) -> Option<Intent> {
    let t = strip_address(t);
    if t.split_whitespace().count() > MAX_WORDS {
        return None;
    }
    let words: Vec<Word> = t.split_whitespace().flat_map(Word::split).collect();
    if words
        .windows(2)
        .any(|w| w[0].lower == "and" && w[1].lower == "then")
    {
        return None;
    }
    let start = joined_verb_at(&words);
    let joined = start > verb_at(&words);
    let first = words.get(start)?;
    if first.lower == "type" {
        if joined {
            // Depends on what was said before.
            return None;
        }
        return parse_type(&words[start + 1..]);
    }
    let rest: Vec<&Word> = words[start..]
        .iter()
        .filter(|w| !is_filler(&w.lower))
        .collect();
    // "then do it" answers nothing and "then stop" ends nothing.
    parse_command(&rest).filter(|i| !(joined && matches!(i, Intent::Control(_))))
}

/// Scores are permille.
const EXACT: u32 = 1000;
const TYPO: u32 = 900;
const ROLE_PENALTY: u32 = 200;
const ACCEPT: u32 = 800;
const MARGIN: u32 = 150;

const EDITORS: [&str; 4] = ["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"];

fn is_editor(n: &Node) -> bool {
    EDITORS.contains(&n.role.as_str()) || n.role == "AXSecureTextField"
}

fn is_secure(n: &Node) -> bool {
    n.role == "AXSecureTextField" || n.subrole.as_deref() == Some("AXSecureTextField")
}

fn has_action(n: &Node, a: &str) -> bool {
    n.actions.iter().any(|x| x == a)
}

fn class_of(role: &str) -> Option<RoleClass> {
    Some(match role {
        "AXButton" | "AXPopUpButton" | "AXMenuButton" => RoleClass::Button,
        "AXLink" => RoleClass::Link,
        "AXRow" | "AXCell" => RoleClass::Row,
        "AXTab" | "AXRadioButton" => RoleClass::Tab,
        "AXCheckBox" => RoleClass::Checkbox,
        r if EDITORS.contains(&r) => RoleClass::TextInput,
        _ => return None,
    })
}

/// The speech model writes digits, people say words, Calculator labels keys "Add" and others use symbols.
fn canonical_word(w: &str) -> Option<&'static str> {
    const NUMBERS: [&str; 21] = [
        "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16",
        "17", "18", "19", "20",
    ];
    const NUMBER_WORDS: [&str; 21] = [
        "zero",
        "one",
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
    ];
    if let Some(i) = NUMBER_WORDS.iter().position(|n| *n == w) {
        return Some(NUMBERS[i]);
    }
    Some(match w {
        "add" => "plus",
        "subtract" => "minus",
        "multiply" => "times",
        "divided" => "divide",
        "equal" => "equals",
        "dot" => "point",
        _ => return None,
    })
}

/// Whole label only: the hyphen in "E-mail" is not "minus".
fn operator_symbol(s: &str) -> Option<&'static str> {
    Some(match s.trim() {
        "+" => "plus",
        "-" | "\u{2212}" | "\u{2013}" | "\u{2014}" => "minus",
        "\u{d7}" | "*" => "times",
        "\u{f7}" | "/" => "divide",
        "=" => "equals",
        "." => "point",
        _ => return None,
    })
}

/// `fold` plus canonical numbers and operators. Idempotent.
pub(crate) fn normalize(s: &str) -> String {
    if let Some(op) = operator_symbol(s) {
        return op.into();
    }
    fold(s)
        .split(' ')
        .map(|w| canonical_word(w).unwrap_or(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Symbols alone must be the same ones.
pub(crate) fn same_words(a: &str, b: &str) -> bool {
    let words = normalize(a);
    a.trim() == b.trim() || (!words.is_empty() && words == normalize(b))
}

fn fold(s: &str) -> String {
    fn collapse(chars: impl Iterator<Item = char>, cap: usize) -> String {
        let mut out = String::with_capacity(cap);
        let mut gap = false;
        for c in chars {
            if c.is_alphanumeric() {
                if gap && !out.is_empty() {
                    out.push(' ');
                }
                gap = false;
                out.push(c);
            } else {
                gap = true;
            }
        }
        out
    }
    if s.is_ascii() {
        collapse(s.chars().map(|c| c.to_ascii_lowercase()), s.len())
    } else {
        collapse(
            s.to_lowercase().nfd().filter(|c| !is_combining_mark(*c)),
            s.len(),
        )
    }
}

/// Exactly one edit, and both have 5+ chars.
fn one_edit<T: PartialEq>(a: &[T], b: &[T]) -> bool {
    if a.len().min(b.len()) < 5 || a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let skip = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Equal => a[skip + 1..] == b[skip + 1..],
        std::cmp::Ordering::Less => a[skip..] == b[skip + 1..],
        std::cmp::Ordering::Greater => a[skip + 1..] == b[skip..],
    }
}

fn near(a: &str, b: &str) -> bool {
    // A number one digit off is another thing, not a speech error.
    if a.chars().chain(b.chars()).any(char::is_numeric) {
        return false;
    }
    if a.is_ascii() && b.is_ascii() {
        one_edit(a.as_bytes(), b.as_bytes())
    } else {
        one_edit(
            &a.chars().collect::<Vec<_>>(),
            &b.chars().collect::<Vec<_>>(),
        )
    }
}

/// A label that merely contains the query words does not match.
fn label_score(label: &str, query: &[&str]) -> u32 {
    let label = normalize(label);
    if label.is_empty() {
        return 0;
    }
    let mut words = label.split(' ');
    let mut typos = 0;
    for q in query {
        match words.next() {
            Some(w) if w == *q => {}
            Some(w) if typos == 0 && near(q, w) => typos = 1,
            _ => return 0,
        }
    }
    match (words.next(), typos) {
        (Some(_), _) => 0,
        (None, 0) => EXACT,
        (None, _) => TYPO,
    }
}

/// Nodes without a frame go last, in snapshot order.
fn visual_cmp(s: &Snapshot, a: usize, b: usize) -> std::cmp::Ordering {
    let key = |i: usize| s.nodes[i].frame.map(|f| (f.y, f.x));
    match (key(a), key(b)) {
        (Some((ay, ax)), Some((by, bx))) => ay.total_cmp(&by).then(ax.total_cmp(&bx)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

enum Pick {
    One(usize),
    Many(Vec<usize>),
    None,
}

fn pick(s: &Snapshot, cands: Vec<usize>, t: &Target) -> Pick {
    let q = normalize(&t.label);
    // (node, score, matched without a typo)
    let scored: Vec<(usize, u32, bool)> = if q.is_empty() {
        cands
            .into_iter()
            .filter(|&i| {
                t.role
                    .is_none_or(|rc| class_of(&s.nodes[i].role) == Some(rc))
            })
            .map(|i| (i, EXACT, true))
            .collect()
    } else {
        let words: Vec<&str> = q.split(' ').collect();
        cands
            .into_iter()
            .filter_map(|i| {
                let n = &s.nodes[i];
                let mut score = label_score(&n.title, &words);
                if !n.desc.is_empty() {
                    score = score.max(label_score(&n.desc, &words));
                }
                if score == 0 {
                    return None;
                }
                let exact = score == EXACT;
                if t.role.is_some_and(|rc| class_of(&n.role) != Some(rc)) {
                    score -= ROLE_PENALTY;
                }
                (score >= ACCEPT).then_some((i, score, exact))
            })
            .collect()
    };
    let Some(best) = scored.iter().map(|(_, sc, _)| *sc).max() else {
        return Pick::None;
    };
    let near_best: Vec<&(usize, u32, bool)> = scored
        .iter()
        .filter(|(_, sc, _)| *sc + MARGIN >= best)
        .collect();
    let mut contenders: Vec<usize> = near_best.iter().map(|(i, _, _)| *i).collect();
    contenders.sort_by(|a, b| visual_cmp(s, *a, *b));
    if let Some(o) = t.ordinal {
        // "The second reply" counts replies, not near-misses like "Replay".
        if near_best.iter().any(|(_, _, exact)| *exact) {
            let exact: Vec<usize> = near_best
                .iter()
                .filter(|(_, _, e)| *e)
                .map(|(i, _, _)| *i)
                .collect();
            contenders.retain(|i| exact.contains(i));
        }
        let at = match o {
            Ordinal::Nth(n) => (n as usize).checked_sub(1),
            Ordinal::Last => contenders.len().checked_sub(1),
        };
        return match at.and_then(|k| contenders.get(k)) {
            Some(i) => Pick::One(*i),
            None => Pick::None,
        };
    }
    // A unique exact label wins, whatever the margin.
    let mut exact = scored.iter().filter(|(_, sc, _)| *sc == EXACT);
    if let (Some((i, _, _)), None) = (exact.next(), exact.next()) {
        return Pick::One(*i);
    }
    match contenders.as_slice() {
        [one] => Pick::One(*one),
        _ => Pick::Many(contenders),
    }
}

fn press_labels<'a>(s: &'a Snapshot, name: &str) -> impl Iterator<Item = usize> + 'a {
    let q = normalize(name);
    (1..s.nodes.len()).filter(move |&k| {
        let n = &s.nodes[k];
        !q.is_empty()
            && has_action(n, "press")
            && (normalize(&n.title) == q || normalize(&n.desc) == q)
    })
}

pub fn has_press_label(s: &Snapshot, name: &str) -> bool {
    press_labels(s, name).next().is_some()
}

/// Two of one name would be a guess, so that is `None`.
fn unique_press_label(s: &Snapshot, name: &str) -> Option<usize> {
    let mut hits = press_labels(s, name);
    match (hits.next(), hits.next()) {
        (Some(k), None) => Some(k),
        _ => None,
    }
}

pub fn resolve(i: &Intent, s: &Snapshot) -> Resolution {
    let local = |action: Action, target: Option<usize>| {
        Resolution::Local(ResolvedAction {
            action,
            target: target.map(|t| NodeId(t as u32)),
            pid: s.app.pid,
            bundle_id: s.app.bundle_id.clone(),
        })
    };
    // Index 0 is the window root.
    let cands = |fits: &dyn Fn(&Node) -> bool| -> Vec<usize> {
        (1..s.nodes.len()).filter(|&k| fits(&s.nodes[k])).collect()
    };
    let by_target = |cands: Vec<usize>, t: &Target, action: Action| match pick(s, cands, t) {
        Pick::One(k) => local(action, Some(k)),
        Pick::Many(ks) => Resolution::Ambiguous(ks.into_iter().map(|k| NodeId(k as u32)).collect()),
        Pick::None => Resolution::NoMatch,
    };
    match i {
        Intent::Control(c) => Resolution::Control(*c),
        Intent::Click(t) => by_target(
            cands(&|n| has_action(n, "press") || is_editor(n)),
            t,
            Action::Press,
        ),
        Intent::RightClick(t) => by_target(cands(&|n| has_action(n, "menu")), t, Action::ShowMenu),
        Intent::Type { text, into: None } => local(Action::TypeText(text.clone()), None),
        Intent::Type {
            text,
            into: Some(t),
        } => by_target(
            cands(&|n| EDITORS.contains(&n.role.as_str()) && !is_secure(n)),
            t,
            Action::TypeText(text.clone()),
        ),
        Intent::Scroll {
            dir: Dir::Up,
            pages,
        } => local(
            Action::Scroll {
                dy: -i32::from(*pages),
            },
            None,
        ),
        Intent::Scroll {
            dir: Dir::Down,
            pages,
        } => local(
            Action::Scroll {
                dy: i32::from(*pages),
            },
            None,
        ),
        Intent::Scroll { .. } => Resolution::NeedsPlanner,
        Intent::Menu { path } => local(Action::MenuPath(path.clone()), None),
        Intent::OpenApp { name } => match unique_press_label(s, name) {
            // "Open Safari" with a "Safari" button on screen means the button.
            Some(k) => local(Action::Press, Some(k)),
            None => local(Action::OpenApp(name.clone()), None),
        },
        Intent::OpenUrl { url } => local(Action::OpenUrl(url.clone()), None),
        Intent::Key(k) => local(Action::Key(k.clone()), None),
        Intent::Screenshot { window: false } => local(Action::Screenshot { rect: None }, None),
        // Without a known frame the planner finds the window.
        Intent::Screenshot { window: true } => match s
            .nodes
            .iter()
            .find(|n| n.role == "AXWindow")
            .and_then(|n| n.frame)
        {
            Some(rect) => local(Action::Screenshot { rect: Some(rect) }, None),
            None => Resolution::NeedsPlanner,
        },
    }
}

/// The 1-based answer to "Which one?"; `None` means a new command. The speech model often hears "two" as
/// "to" or "too", so a lone one counts as 2.
pub fn parse_choice(text: &str, n: usize) -> Option<usize> {
    const NAMES: [&str; 9] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    ];
    let words: Vec<String> = strip_address(text)
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| ".,!?;:\"'()“”‘’…".contains(c))
                .to_lowercase()
        })
        .filter(|w| !is_filler(w) && w != "the" && w != "number")
        .collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let word = |w: &str| -> Option<usize> {
        if !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit()) {
            return w.parse().ok();
        }
        if let Some(i) = NAMES.iter().position(|name| *name == w) {
            return Some(i + 1);
        }
        match w {
            "to" | "too" => Some(2),
            _ => match ordinal(w)? {
                Ordinal::Nth(k) => Some(k as usize),
                Ordinal::Last => Some(n),
            },
        }
    };
    let k = match words.as_slice() {
        [w] => word(w)?,
        // Only an ordinal may be followed by "one".
        [w, "one"] if ordinal(w).is_some() => word(w)?,
        _ => return None,
    };
    (1..=n).contains(&k).then_some(k)
}

/// What the ambiguous command `text` does on the picked node.
pub fn action_for_pick(text: &str, s: &Snapshot, pick: NodeId) -> Option<ResolvedAction> {
    let at = pick.0 as usize;
    if at == 0 || at >= s.nodes.len() {
        return None;
    }
    let action = match parse_utterance(text)? {
        Intent::Click(_) => Action::Press,
        Intent::RightClick(_) => Action::ShowMenu,
        Intent::Type {
            text,
            into: Some(_),
        } => Action::TypeText(text),
        _ => return None,
    };
    Some(ResolvedAction {
        action,
        target: Some(pick),
        pid: s.app.pid,
        bundle_id: s.app.bundle_id.clone(),
    })
}

pub fn resolve_utterance(t: &str, s: &Snapshot) -> Resolution {
    // Nothing for the planner to guess at.
    if is_address_only(t) {
        return Resolution::NoMatch;
    }
    match parse_utterance(t) {
        Some(intent) => resolve(&intent, s),
        None => Resolution::NeedsPlanner,
    }
}

/// How the name of a place was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Tree,
    /// The accessibility element under the point.
    Element,
    /// The text in the picture.
    Text,
}

/// What a click on a bare point hits; a text box may have no name.
#[derive(Clone, Debug, PartialEq)]
pub struct AtPoint {
    pub role: String,
    pub subrole: Option<String>,
    pub name: String,
    pub frame: Option<Rect>,
    pub by: By,
    /// The name is that of a text in it.
    pub lent: bool,
}

/// Identifier of an anchor that is no element of the snapshot.
pub const SEEN: &str = "atlas:seen";

impl AtPoint {
    /// What stands in a text box is typed text, no name.
    pub fn is_box(&self) -> bool {
        EDITORS.contains(&self.role.as_str())
            || self.role == "AXSecureTextField"
            || self.subrole.as_deref() == Some("AXSecureTextField")
    }

    /// Only that of an element read at the point has no `duplicates` (`is_live`).
    pub fn anchor(&self) -> Anchor {
        Anchor {
            identity: Identity {
                role: self.role.clone(),
                subrole: self.subrole.clone(),
                title: self.name.clone(),
                desc: String::new(),
                identifier: SEEN.to_string(),
                parent_hint: 0,
            },
            frame: self.frame,
            index_in_parent: 0,
            duplicates: u32::from(self.by != By::Element),
            row_text: None,
        }
    }
}

/// Read at the point right before the click.
pub fn is_live(a: &Anchor) -> bool {
    a.duplicates == 0
}

/// In points. A larger image or group is a view, whose name is not that of a point in it.
pub(super) const MAX_ICON: f64 = 64.0;

/// `inside` lends a nameless control the name of what it holds.
fn name_by(
    n: &Node,
    innermost: bool,
    secure_focus: bool,
    inside: impl FnOnce() -> Option<String>,
    by: By,
) -> Option<AtPoint> {
    let at = |name: String| AtPoint {
        role: n.role.clone(),
        subrole: n.subrole.clone(),
        name,
        frame: n.frame,
        by,
        lent: false,
    };
    let own = || names_of(n, secure_focus).next().map(str::to_string);
    if is_editor(n) || is_secure(n) {
        // Typed text is no name of the box.
        let label = [&n.title, &n.desc].into_iter().find(|t| !t.is_empty());
        return Some(at(label.cloned().unwrap_or_default()));
    }
    let big = n.frame.is_some_and(|f| f.w > MAX_ICON && f.h > MAX_ICON);
    if CONTAINER_ROLES.contains(&n.role.as_str())
        || (big && matches!(n.role.as_str(), "AXGroup" | "AXImage"))
    {
        return None;
    }
    if has_action(n, "press") || n.role == "AXLink" || ROWS.contains(&n.role.as_str()) {
        let lent = || {
            inside().map(|t| AtPoint {
                lent: true,
                ..at(t)
            })
        };
        return own().map(at).or_else(lent);
    }
    let alone = innermost && (n.role == "AXStaticText" || n.children.is_empty());
    own().filter(|_| alone).map(at)
}

pub fn name_in_tree(s: &Snapshot, x: f64, y: f64) -> Option<AtPoint> {
    let node = |id: NodeId| s.nodes.get(id.0 as usize);
    let up = std::iter::successors(node_at(s, x, y).and_then(node), |n| n.parent.and_then(node));
    // Bounded, whatever the snapshot says.
    up.take(s.nodes.len())
        .enumerate()
        .find_map(|(i, n)| name_by(n, i == 0, s.secure_focus, || text_in(s, n), By::Tree))
}

const ROWS: [&str; 2] = ["AXRow", "AXCell"];

/// Skips texts of nested controls: "Delete" on a button of a mail is not what the mail is called.
fn text_in(s: &Snapshot, n: &Node) -> Option<String> {
    let row = ROWS.contains(&n.role.as_str());
    let mut todo = std::collections::VecDeque::from(n.children.clone());
    for _ in 0..40 {
        let c = s.nodes.get(todo.pop_front()?.0 as usize)?;
        let role = c.role.as_str();
        if role == "AXStaticText" || (role == "AXImage" && !row) {
            if let Some(name) = names_of(c, s.secure_focus).next() {
                return Some(name.to_string());
            }
        }
        let control = has_action(c, "press") && !ROWS.contains(&role);
        if !(control || is_editor(c) || CONTAINER_ROLES.contains(&role)) {
            todo.extend(&c.children);
        }
    }
    None
}

pub fn name_in_elements(elements: &[Node]) -> Option<AtPoint> {
    let mut up = elements.iter().enumerate();
    up.find_map(|(i, n)| name_by(n, i == 0, false, || None, By::Element))
}

struct Piece {
    text: String,
    rect: Rect,
    line: usize,
}

/// Words further apart than their height are separate labels.
fn pieces(words: &[ReadWord]) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    for w in words {
        match out.last_mut() {
            Some(p)
                if p.line == w.line
                    && (w.rect.x - p.rect.x - p.rect.w).abs() <= p.rect.h.max(w.rect.h) =>
            {
                p.text.push(' ');
                p.text.push_str(&w.text);
                p.rect = around(&p.rect, &w.rect);
            }
            _ => out.push(Piece {
                text: w.text.clone(),
                rect: w.rect,
                line: w.line,
            }),
        }
    }
    out
}

fn around(a: &Rect, b: &Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect {
        x,
        y,
        w: (a.x + a.w).max(b.x + b.w) - x,
        h: (a.y + a.h).max(b.y + b.h) - y,
    }
}

fn text_here(p: Piece) -> AtPoint {
    AtPoint {
        role: "AXStaticText".to_string(),
        subrole: None,
        name: p.text,
        frame: Some(p.rect),
        by: By::Text,
        lent: false,
    }
}

/// Allows half a text height beside it.
pub fn text_at(words: &[ReadWord], x: f64, y: f64) -> Option<AtPoint> {
    let away = |r: &Rect| {
        let dx = (r.x - x).max(x - r.x - r.w).max(0.0);
        let dy = (r.y - y).max(y - r.y - r.h).max(0.0);
        dx.max(dy)
    };
    pieces(words)
        .into_iter()
        .filter(|p| away(&p.rect) <= p.rect.h / 2.0)
        .min_by(|a, b| away(&a.rect).total_cmp(&away(&b.rect)))
        .map(text_here)
}

const PARAGRAPH_WORDS: usize = 4;
/// Times the line height; buttons and rows are further apart.
const PARAGRAPH_GAP: f64 = 0.55;

/// A word in a sentence is no label, and of two equal ones neither is taken.
pub fn label_on_screen(s: &Snapshot, words: &[ReadWord], name: &str) -> Option<AtPoint> {
    let asked = normalize(name);
    let says = |t: &str| normalize(t) == asked;
    let in_tree = |n: &Node| names_of(n, false).any(says);
    if asked.is_empty() || s.secure_focus || s.nodes.iter().any(in_tree) {
        return None;
    }
    let all = pieces(words);
    // "Delete?" is the question, not the button.
    let sentence = |t: &str| {
        let end = |t: &str| t.trim().chars().last().filter(|c| ".?!".contains(*c));
        end(t).is_some() && end(t) != end(name) && !t.trim().ends_with("..")
    };
    let goes_on = |p: &Piece| {
        all.iter().any(|o| {
            let gap = p.rect.y - (o.rect.y + o.rect.h);
            o.line != p.line
                && o.text.split_whitespace().count() >= PARAGRAPH_WORDS
                && (o.rect.x - p.rect.x).abs() < p.rect.h
                && (-p.rect.h / 2.0..p.rect.h * PARAGRAPH_GAP).contains(&gap)
        })
    };
    let hits: Vec<bool> = all
        .iter()
        .map(|p| says(&p.text) && !sentence(&p.text) && !goes_on(p))
        .collect();
    if hits.iter().filter(|h| **h).count() != 1 {
        return None;
    }
    let mut hit = all.into_iter().zip(hits).filter(|(_, h)| *h);
    hit.next().map(|(p, _)| text_here(p))
}

/// Adds the point's name to the snapshot so the rules judge it like any element. A name only ever makes a
/// click more careful.
pub(super) fn add_name(s: &mut Snapshot, a: &ResolvedAction, seen: Option<&Anchor>) {
    let (Action::ClickAt { x, y, .. }, None) = (&a.action, a.target) else {
        return;
    };
    let (x, y) = (*x, *y);
    let under = node_at(s, x, y).and_then(|id| s.nodes.get(id.0 as usize));
    let risky = seen.is_some_and(|a| is_risky_label(&a.identity.title));
    let tree = name_in_tree(s, x, y).filter(|t| !risky || is_risky_label(&t.name));
    let named = match (&tree, seen) {
        (Some(_), _) if under.is_some_and(|n| names_itself(n, s.secure_focus)) => return,
        (Some(t), _) => {
            let mut of_tree = t.anchor();
            of_tree.identity.identifier.clear();
            of_tree
        }
        (None, Some(a)) => a.clone(),
        (None, None) => return,
    };
    let point = Rect {
        x: x - 0.5,
        y: y - 0.5,
        w: 1.0,
        h: 1.0,
    };
    let place = named.frame.map_or(point, |f| around(&f, &point));
    let frame = under
        .and_then(|n| n.frame)
        .filter(|f| f.w * f.h <= place.w * place.h)
        .unwrap_or(place);
    let mut node = Node {
        id: NodeId(s.nodes.len() as u32),
        parent: under.map(|n| n.id),
        children: Vec::new(),
        role: named.identity.role,
        subrole: under
            .and_then(|n| n.subrole.clone())
            .or(named.identity.subrole),
        title: named.identity.title,
        desc: String::new(),
        identifier: named.identity.identifier,
        value: None,
        actions: Vec::new(),
        selected: false,
        frame: Some(frame),
    };
    if s.secure_focus && node.identifier == SEEN {
        // Text is not shown while a password is typed; the rules see its value.
        if is_text_role(&node.role) {
            return;
        }
        node.role = "AXStaticText".to_string();
        node.value = Some(std::mem::take(&mut node.title));
    }
    // A mail that only mentions a risky word must not count as a risky button.
    let button = matches!(class_of(&node.role), Some(RoleClass::Button));
    let holds = ROWS.contains(&node.role.as_str()) || (!button && tree.is_some_and(|t| t.lent));
    if (holds || node.role == "AXStaticText")
        && is_risky_label(&node.title)
        && !is_risky_text(&node.title, holds || in_row(s, &node))
    {
        node.value = Some(std::mem::take(&mut node.title));
    }
    let asks = |s: &Snapshot, id| {
        facts_of(s, id).is_some_and(|f| {
            !is_text_role(&f.role) && (is_risky_label(&f.title) || is_risky_label(&f.desc))
        })
    };
    let before = asks(s, node.parent);
    let id = node.id;
    s.nodes.push(node);
    if before && !asks(s, Some(id)) {
        s.nodes.pop();
    }
}

fn names_itself(n: &Node, secure_focus: bool) -> bool {
    name_by(n, true, secure_focus, || None, By::Tree).is_some()
}
