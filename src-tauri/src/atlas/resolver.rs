//! Local resolver: short utterances to an action without a model.
//!
//! `parse_utterance` (grammar) then `resolve` (match against the snapshot); `resolve_utterance`
//! does both and sends everything the grammar does not cover to the planner.
//!
//! # Grammar (`parse_utterance`)
//! Words are split on whitespace; ASR punctuation (`. , ! ? ; : " ' ( )` and a hyphen inside
//! "right-click") is ignored. Matching is case-insensitive.
//! - A spoken address at the very start is dropped first: atlas, hey/ok/okay atlas, with ASR
//!   punctuation after it. Just the name is `NoMatch` in `resolve_utterance`.
//! - `None` (-> planner) when: empty; more than 12 words (counted before filler removal); the
//!   words "and then" appear; an `open`/`launch`/`switch to` name holds the word "and" with more
//!   words after it ("open textedit and write a haiku": a compound request); the verb is not in
//!   this list; a verb has no object.
//! - Fillers are dropped everywhere except inside typed text: please, um, uh, uhh, er, hmm, just,
//!   kindly, hey, and the lead-ins "can you", "could you", "would you", "will you". Articles
//!   a/an/the and the particle "on" (after a click verb) are dropped from targets.
//! - Control, whole utterance only (after fillers): stop | stop it | cancel | never mind |
//!   nevermind -> `Stop`; wait | hold on -> `Wait`; yes | yeah | yep | go ahead | do it -> `Yes`;
//!   no | nope | no thanks | don't | do not | don't do it -> `No`.
//! - Click verbs: click, press, tap, select, choose, pick. `right click` / `right-click` ->
//!   `RightClick`. `open` followed by an ordinal or a role noun is a `Click`; `open`/`launch`/
//!   `switch to` followed by anything else is `OpenApp` (name as spoken, original case, trailing
//!   punctuation dropped). `double click`, `focus`, etc. are not local (`None`).
//! - `Target`: `label` = the remaining words lower-cased, single-spaced (may be empty); `role`
//!   from a role noun (removed from the label): button(s) -> Button; link(s) -> Link; tab(s) ->
//!   Tab; checkbox -> Checkbox; field, textbox, input -> TextInput; email(s), message(s),
//!   result(s), row(s), item(s) -> Row. `ordinal`: first..tenth, 1st..10th -> `Nth(n)`, last ->
//!   `Last` (removed from the label). A target with an empty label, no role and no ordinal is
//!   not a target (`None`).
//! - `type <text> [in|into [the] <target>]`: `text` is the verbatim remainder (fillers NOT removed,
//!   inner punctuation kept) with trailing `.`, `!`, `?` removed. The text is split at the LAST
//!   " in " or " into " when 1 to 3 words follow it. `type` alone is `None`, and so is a text that ends in a key
//!   to press ("... and press enter").
//! - `scroll <dir> [amount]`: dir up|down|left|right; amount: none or "a little" or "a bit" -> 1;
//!   "a lot" -> 5; a number or number word (1..20) with an optional "pages"/"page" -> that,
//!   clamped to 20.
//! - `choose|select|pick|click <item> from [the] <menu> menu` -> `Menu{path:[menu, item]}` in
//!   the spoken case (checked before the plain click rule).
//!
//! # Matching (`resolve`)
//! Candidates must be actionable for the verb (and never anything else):
//! - Click: `"press"` in `actions`, or an editor role (clicking a field focuses it);
//! - RightClick: `"menu"` in `actions`;
//! - Type `into`: an editor role (AXTextField, AXTextArea, AXSearchField, AXComboBox) that is
//!   not secure (role or subrole `AXSecureTextField`).
//!
//! Role mapping for `RoleClass`: Button: AXButton, AXPopUpButton, AXMenuButton; Link: AXLink;
//! Row: AXRow, AXCell; Tab: AXTab, AXRadioButton; Checkbox: AXCheckBox; TextInput: AXTextField,
//! AXTextArea, AXSearchField, AXComboBox.
//!
//! Label text of a node = its title, or its desc when the title is empty (the better of the two
//! scores). Both sides are normalized: lower-case, diacritics removed (NFD, marks dropped),
//! non-alphanumerics become spaces, runs of spaces collapse.
//! - An exact normalized match scores 1.0 and when exactly one candidate matches exactly it wins,
//!   whatever else scores (no margin check).
//! - A 1-edit (Levenshtein) typo matches a word of 5 or more chars; shorter words and 2 or more
//!   edits do not match. Words containing a digit (on either side) are exact only: a number one
//!   digit off is another number, not a typo.
//! - Spoken and written numbers and operators compare equal: zero..twenty are digits, and
//!   plus/add/+, minus/subtract/-/−, times/multiply/×/*, divide/divided/÷//, equals/equal/=,
//!   point/dot/. are one token each (a symbol only when it is the whole label). Number words become
//!   digits first, so they get no typo tolerance either.
//! - A role noun in the utterance is a strong prior: with `role` set, nodes of that role class
//!   beat same-label nodes of other classes.
//! - Accept the best candidate only with score >= 0.80; otherwise `NoMatch`. Without an exact
//!   unique match, a second candidate within 0.15 of the best makes the result `Ambiguous`,
//!   listing every candidate within 0.15 of the best (and >= 0.80) in visual order.
//! - Ordinals pick the n-th (or last) of the candidates in visual order: frame y, then x; nodes
//!   without a frame come after those with one, in snapshot order. Candidates within the margin
//!   that matched exactly are the only ones counted when any exist (typo matches count only when
//!   there is no exact one: "the second reply" skips "Replay"). An ordinal bypasses the
//!   ambiguity check; out of range is `NoMatch`. With an empty label the candidates are all
//!   nodes of the role class. With no label and no ordinal, a lone candidate of the role wins,
//!   several are `Ambiguous`.
//!
//! # Results
//! `Local(ResolvedAction{action, target, pid: snapshot.app.pid, bundle_id: snapshot.app.bundle_id})`:
//! Click -> `Press`; RightClick -> `ShowMenu`; Type -> `TypeText(text)` (target `None` when no
//! `into`); Scroll up/down -> `Scroll{dy}` in pages, down positive; Menu -> `MenuPath`;
//! OpenApp -> `OpenApp(name)`, unless exactly one node with a `press` action has a title or
//! description equal to the name (normalized): then it is `Press` on that node ("open Safari"
//! with a Safari button on screen; two such nodes still launch the app). The Menu, Scroll and
//! OpenApp results have `target: None`. Scroll left/right is
//! `NeedsPlanner`. `Control` intents resolve to `Resolution::Control`.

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
    /// A keyboard shortcut or a named key: "paste", "new tab", "go back", "press escape".
    Key(KeyCombo),
    /// "take a screenshot" (`window: false`, the whole screen) or "screenshot this window".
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

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

const MAX_WORDS: usize = 12;
const FILLERS: [&str; 8] = ["please", "um", "uh", "uhh", "er", "hmm", "just", "kindly"];
// `hey` is a filler too; kept apart only to keep the line short.
const FILLERS_MORE: [&str; 1] = ["hey"];
/// Spoken lead words that only start a sentence ("So could you open terminal?"). They are skipped
/// before the verb and nowhere else: inside a command "and" or "now" may belong to a name or a label.
const LEAD_FILLERS: [&str; 7] = ["so", "okay", "ok", "now", "and", "well", "alright"];
/// Polite openings before the verb, longest first.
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
/// What joins a request to the one before it, or says that it is one.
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

/// What the user calls this assistant.
const ADDRESS_NAMES: [&str; 2] = ["atlas", "atlas"];
/// Words that may come right before the name: "hey Atlas", "ok Atlas".
const ADDRESS_LEADS: [&str; 3] = ["hey", "ok", "okay"];

/// The first whitespace-separated token and everything after it.
fn first_token(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    match s.find(char::is_whitespace) {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    }
}

/// A token as the ASR wrote it, without the punctuation around it ("Atlas," -> "atlas").
fn bare(token: &str) -> String {
    token
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// The utterance without a spoken address at its very start: "Atlas, open Calculator", "hey atlas
/// click send", "ok Atlas ...". Only the start counts: "open Atlas Maps" and "the
/// atlas app" keep the word, as it is part of what was asked. The rest is returned as said.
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

/// Only the name was said ("Atlas.", "hey atlas"): the user getting attention, not a command.
pub fn is_address_only(t: &str) -> bool {
    let t = t.trim_start();
    let rest = strip_address(t);
    rest.len() < t.len() && rest.trim_matches(|c: char| !c.is_alphanumeric()).is_empty()
}

/// A one-word follow-up to what Atlas just did. A grammar of its own, beside `Intent`: the
/// words mean nothing without the session memory, so the runtime decides what to do with them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowUp {
    /// Carry on with the task the user interrupted.
    Continue,
    /// Do the last thing again, or undo it: the planner reads the session memory.
    Again,
}

/// The whole utterance, after a spoken address, punctuation, case and "please", is a follow-up word.
/// Anything longer ("click next", "continue reading the article") is no follow-up.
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

/// One whitespace-separated word: as said (`raw`), without ASR punctuation (`orig`, original
/// case) and lower-cased (`lower`).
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

    /// "right-click" is the only hyphenated word the grammar knows: it is two words.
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
    // 1st .. 10th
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

/// A target phrase: articles dropped, the first ordinal and the first role noun lifted out, the
/// rest is the label. A phrase with nothing left is not a target.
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
        // `Word::new` drops apostrophes: "don't" is `dont`.
        ["dont"] | ["do", "not"] | ["dont", "do", "it"] | ["do", "not", "do", "it"] => Control::No,
        _ => return None,
    })
}

/// Does a second command about a key end the words ("... and press enter", "... then hit tab")? The
/// planner tells such a tail from text to type.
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

/// `type <text> [in|into [the] <target>]` over the words after `type`. The text is verbatim.
fn parse_type(after: &[Word]) -> Option<Intent> {
    if has_key_tail(after) {
        return None;
    }
    let mut text_end = after.len();
    let mut into = None;
    // Only the LAST "in" or "into" can split, and only when 1 to 3 words follow it.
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

/// `<item> from [the] <menu> menu` after the verb, in the spoken case: path is `[menu, item]`.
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
                // "open youtube.com and play lofi": a URL with more asked after it. Not a glued URL.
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

/// Shortcuts said by name, as phrases with the articles, "this", "that", "it" and "current" left
/// out: (phrases, key, cmd, shift, ctrl). Standard macOS and browser bindings.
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

/// The words of a short command without the words that only point ("the", "this", "it"), and
/// without a closing "for me" or "now".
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

/// `press|hit [modifiers] <key> [key]`: a named key ("escape", "page down", "the down arrow", "F5"),
/// or a letter or digit only after a modifier ("command shift t"). A bare letter or a number word
/// is a button name ("press seven"), not a key.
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

/// `+` for a space, `%XX` for every byte that is not unreserved: a query string value.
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

/// "google X", "search google|the web for X", "search for X on google|youtube", "look up X on
/// google": the search engine's result page. A bare "search for X" may mean the app's own search
/// field, so it is not one of these.
fn parse_search(rest: &[&Word]) -> Option<Intent> {
    let l: Vec<&str> = rest.iter().map(|w| w.lower.as_str()).collect();
    let engine_of = |w: &[&str]| -> Option<bool> {
        // true: YouTube, false: the web (Google).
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

/// "[take|grab] a screenshot [of [the|this] [whole|entire] screen|window]".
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

/// The words carry a compound request: the whole word "and" with something after it. Run together,
/// "youtube.com and play lofi" would become one glued host, so the planner gets the request instead.
fn has_compound_tail(words: &[&str]) -> bool {
    words
        .iter()
        .position(|w| *w == "and")
        .is_some_and(|i| i + 1 < words.len())
}

/// A web address as spoken or typed: "youtube.com", "YouTube dot com", "bbc dot co dot uk",
/// "www.apple.com", "https://example.com/a". Becomes `https://<host>[path]`, host lower-cased.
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
    // Spoken dots: "youtube dot com" is "youtube.com"; spaces never belong to a host.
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
    // "open textedit and write a haiku": a compound request, the planner's whole (like "and then").
    // Read as one app name it would fail as an unknown app. Apps with "and" in their name are rare.
    if rest.iter().rev().skip(1).any(|w| w.lower == "and") {
        return None;
    }
    // Spoken padding around the name: "open up the Chrome app for me now".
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

/// Where the verb is: after the lead-ins and fillers.
pub(super) fn verb_at(words: &[Word]) -> usize {
    after_leads(words, &LEAD_INS)
}

/// The same, also after what joins it to the request before it.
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
    /// What stands where the app's name does, without "my" or "the". Nobody has looked whether it is an app.
    pub name: String,
    /// "the" stood before it.
    pub article: bool,
    /// "go to", "switch to" or "bring up": it may as well be a place in the app in front.
    pub place: bool,
    /// "and" or "then" came right after it: the name is over.
    pub joined: bool,
    /// What is said after that, from the first word that is no filler and no other "then".
    pub rest: Vec<String>,
}

/// `OpenFirst` of a whole sentence, or of the first words of one. Only for an app opened while the user still
/// speaks (`parse_early_open`) and the final after it: everything else is `parse_utterance`'s.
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
        // "open a mail and ..." is about a new one, not about the app.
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

/// "Open Google Sheets", "go to YouTube": the front page of the app in the browser that `t` asks for, when it asks for
/// nothing else.
pub(super) fn web_app_named(t: &str) -> Option<(&'static str, OpenFirst)> {
    let open = parse_open_first(t).filter(|o| !o.joined)?;
    Some((address_of(&open.name)?, open))
}

/// Words after which nothing is opened before the whole sentence is known: it takes something back, or asks for
/// what cannot be undone (besides the words of `is_risky_label`).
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

/// The app to open while the user is still speaking and `t` is what was heard so far: named right at the start, with
/// an "and" or a "then" after it. Never at the name alone, whose next word may change what is meant ("open Notes
/// settings"). The caller waits for the first word of `rest`, which is often where the user takes it back or asks for
/// harm ("and no, Reminders", "and delete ..."). What comes later in the sentence is out of reach: "open Notes and
/// make a list, no, open Reminders" opens Notes.
pub fn parse_early_open(t: &str) -> Option<OpenFirst> {
    let held = t
        .split_whitespace()
        .any(|w| NOT_YET.contains(&Word::new(w).lower.as_str()));
    if held || is_risky_label(t) {
        return None;
    }
    let mut open = parse_open_first(t).filter(|o| o.joined)?;
    // These say nothing before the next word: "do not", "I mean".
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
            // Where it goes depends on what was said before.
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

// ---------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------

/// Scores are permille: an exact label is 1000, a one-edit typo 900, a node of another role
/// class than the spoken noun loses 200.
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

/// The spelling both sides of a comparison are reduced to for a spoken or written number or
/// calculator operator: the speech model writes digits, people say words, and Calculator labels its keys
/// "7", "Add", "Subtract", "Multiply", "Divide", "Equals", "Point" while
/// other apps use the symbol. Numbers become digits, operators one canonical word.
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

/// A label that is nothing but one operator symbol. Only a whole label counts: a hyphen in
/// "E-mail" or a dot in "Mr. Smith" is a separator, not "minus" or "point".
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

/// Lower-case, diacritics dropped (NFD, marks removed), every non-alphanumeric run is one space,
/// number words are digits and operator words/symbols one canonical word (see `canonical_word`).
/// Idempotent.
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

/// Whether two names are the same words, however they are written. Symbols alone must be the same ones.
pub(crate) fn same_words(a: &str, b: &str) -> bool {
    let words = normalize(a);
    a.trim() == b.trim() || (!words.is_empty() && words == normalize(b))
}

/// Lower-case, diacritics dropped (NFD, marks removed), every non-alphanumeric run is one space.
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

/// `a` and `b` differ by exactly one insertion, deletion or substitution (and both have 5+ chars).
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
    // Identifiers are exact: an invoice, order or version number that is one digit off is another
    // thing, not a speech error.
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

/// 1000 when the normalized label is the query, 900 when it is the query with one typo in one
/// word, else 0. A label that merely contains the query words does not match.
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

/// Visual order: frame y, then x; nodes without a frame last (the sort is stable, so they keep
/// snapshot order).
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

/// Choose among `cands` (node indices that can take the verb) for the spoken target.
fn pick(s: &Snapshot, cands: Vec<usize>, t: &Target) -> Pick {
    let q = normalize(&t.label);
    // (node, score, the label matched without a typo)
    let scored: Vec<(usize, u32, bool)> = if q.is_empty() {
        // Nothing to compare: every node of the spoken role class (or of the verb) is a contender.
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
        // "The second reply" counts replies, not near-misses: typo matches take part in the
        // count only when there is no exact one.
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
    // One exact label beats everything that scored lower, whatever the margin.
    let mut exact = scored.iter().filter(|(_, sc, _)| *sc == EXACT);
    if let (Some((i, _, _)), None) = (exact.next(), exact.next()) {
        return Pick::One(*i);
    }
    match contenders.as_slice() {
        [one] => Pick::One(*one),
        _ => Pick::Many(contenders),
    }
}

/// The pressable nodes whose title or description is exactly `name` (normalized).
fn press_labels<'a>(s: &'a Snapshot, name: &str) -> impl Iterator<Item = usize> + 'a {
    let q = normalize(name);
    (1..s.nodes.len()).filter(move |&k| {
        let n = &s.nodes[k];
        !q.is_empty()
            && has_action(n, "press")
            && (normalize(&n.title) == q || normalize(&n.desc) == q)
    })
}

/// Whether a control on the screen is called `name`.
pub fn has_press_label(s: &Snapshot, name: &str) -> bool {
    press_labels(s, name).next().is_some()
}

/// The one of the `press_labels`, if there is exactly one. Two of them is a guess, so it is none.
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
    // Index 0 is the window root: never a target.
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
            // "Open Safari" with a "Safari" button on screen means that button, not the app.
            Some(k) => local(Action::Press, Some(k)),
            None => local(Action::OpenApp(name.clone()), None),
        },
        Intent::OpenUrl { url } => local(Action::OpenUrl(url.clone()), None),
        Intent::Key(k) => local(Action::Key(k.clone()), None),
        Intent::Screenshot { window: false } => local(Action::Screenshot { rect: None }, None),
        // The window's frame as the tree knows it; none known: the planner finds the window.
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

/// The user's answer to "Which one? Say the number." for `n` numbered badges: the 1-based badge, or
/// `None` when the whole utterance is anything but a choice (then it is a new command). After a spoken
/// address, punctuation, case and filler words, a choice is: a digit or a number word (one..nine); an
/// ordinal ("the second", "second one please"); "number 2"; "first"; "last" (the last badge). The speech
/// model often hears "two" as "to" or "too", so a lone "to" or "too" counts for 2. A number outside
/// `1..=n` is none.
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
        // "the second one": only an ordinal may be followed by "one".
        [w, "one"] if ordinal(w).is_some() => word(w)?,
        _ => return None,
    };
    (1..=n).contains(&k).then_some(k)
}

/// What `text` (the command that was ambiguous) does on the node the user picked: Click -> `Press`,
/// RightClick -> `ShowMenu`, Type into a target -> `TypeText`. Any other intent, and a node that is not
/// in the snapshot (the window root, index 0, is never a target), is `None`.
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

/// `parse_utterance`, then `resolve`; an utterance the grammar does not cover is `NeedsPlanner`.
pub fn resolve_utterance(t: &str, s: &Snapshot) -> Resolution {
    // Just the name: nothing to do, and nothing for the planner to guess at.
    if is_address_only(t) {
        return Resolution::NoMatch;
    }
    match parse_utterance(t) {
        Some(intent) => resolve(&intent, s),
        None => Resolution::NeedsPlanner,
    }
}

// ---------------------------------------------------------------------------------------
// Names of places
// ---------------------------------------------------------------------------------------

/// How the name of a place was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// The tree the planner was shown has it.
    Tree,
    /// Only the accessibility element under the point.
    Element,
    /// Only the text in the picture.
    Text,
}

/// What a click on a bare point hits. An element keeps its role and name as in the snapshot, a text that was read is
/// an `AXStaticText`; a text box may have no name.
#[derive(Clone, Debug, PartialEq)]
pub struct AtPoint {
    pub role: String,
    pub subrole: Option<String>,
    pub name: String,
    pub frame: Option<Rect>,
    pub by: By,
    /// The name is that of a text in it, not its own.
    pub lent: bool,
}

/// `Identity::identifier` of what `AtPoint::anchor` describes: no element of the snapshot.
pub const SEEN: &str = "atlas:seen";

impl AtPoint {
    /// Whether it is a box for text: what stands in it is typed, no name.
    pub fn is_box(&self) -> bool {
        EDITORS.contains(&self.role.as_str())
            || self.role == "AXSecureTextField"
            || self.subrole.as_deref() == Some("AXSecureTextField")
    }

    /// As the anchor of a click that names no element (`Input::Action`). Only that of an element that was read at
    /// the point has no `duplicates` (`is_live`).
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

/// Whether the anchor a click on a point brought along is of the element that was read there right before it.
pub fn is_live(a: &Anchor) -> bool {
    a.duplicates == 0
}

/// An image or a group larger than this on both sides (points) is a view: its name is not that of a point in it.
pub(super) const MAX_ICON: f64 = 64.0;

/// `n` as the name of a point in it; `innermost`: no other element is nearer. `inside` gives a control without a
/// name of its own the name of what it holds.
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
        // What was typed is no name of the box.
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

/// What the tree has at a point.
pub fn name_in_tree(s: &Snapshot, x: f64, y: f64) -> Option<AtPoint> {
    let node = |id: NodeId| s.nodes.get(id.0 as usize);
    let up = std::iter::successors(node_at(s, x, y).and_then(node), |n| n.parent.and_then(node));
    // A parent chain is never longer than the tree, whatever the snapshot says.
    up.take(s.nodes.len())
        .enumerate()
        .find_map(|(i, n)| name_by(n, i == 0, s.secure_focus, || text_in(s, n), By::Tree))
}

const ROWS: [&str; 2] = ["AXRow", "AXCell"];

/// The first text in `n` that is not in a control of its own: "Delete" on a button of a mail is not what the mail
/// is called. An icon in a button is, in a row it is not.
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

/// The same for the elements read at the point (`Capturer::elements_at`).
pub fn name_in_elements(elements: &[Node]) -> Option<AtPoint> {
    let mut up = elements.iter().enumerate();
    up.find_map(|(i, n)| name_by(n, i == 0, false, || None, By::Element))
}

/// Words of one line that belong together, with their place.
struct Piece {
    text: String,
    rect: Rect,
    line: usize,
}

/// Words of a line further apart than their height are separate labels: buttons side by side, columns.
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

/// The smallest rectangle with both in it.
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

/// The text at a point, or at most half its height beside it.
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

/// A line of a paragraph has at least this many words.
const PARAGRAPH_WORDS: usize = 4;
/// Lines of a paragraph are closer than this many times their height; buttons and rows are not.
const PARAGRAPH_GAP: f64 = 0.55;

/// The place of the one label that says `name`, when no element of the tree does. A word in a sentence is no
/// label, and of two equal ones neither is taken.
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

/// Gives the bare point of a click its name in the snapshot the click is judged on, as an element on top of what
/// is there: the rules, the question and the note then know it like any other. `seen` is the anchor the click
/// brought along; what the tree calls the point comes first. A name only ever makes a click more careful: an
/// element that says itself what it is stays, but for a risky word that is shown on it.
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
    // The smallest element at the point is the one that counts.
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
        // Not shown while a password is typed, as a text of the tree is not; the rules see its value (`facts_of`).
        if is_text_role(&node.role) {
            return;
        }
        node.role = "AXStaticText".to_string();
        node.value = Some(std::mem::take(&mut node.title));
    }
    // A mail that only mentions a risky word: the words of a text, a row or a cell are judged like a text there,
    // and so are those that anything but a button only holds.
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

/// Whether the rules already know what `n` is called.
fn names_itself(n: &Node, secure_focus: bool) -> bool {
    name_by(n, true, secure_focus, || None, By::Tree).is_some()
}
