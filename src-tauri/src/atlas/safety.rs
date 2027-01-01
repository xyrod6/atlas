//! Risk classification by element, key and app alone: what may run, must ask, or never runs.
//! `runtime::gate` adds what needs the window, the text typed before, or the person's words.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::action::{Action, KeyCombo, ResolvedAction};
use super::risky_words::{disguised, find, free_at, mixes_scripts, risky_at, Token};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RiskReason {
    Lexicon(String),
    KeyCombo,
    /// Not produced by `classify`.
    UnknownTarget,
    /// A command for a shell that was not spoken.
    Command,
    /// An address with data in it, to a site that was not named.
    Address,
    /// A program from outside the application folders that was not named.
    OutsideApps,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockReason {
    OwnProcess,
    DeniedApp,
    SecureField,
    /// A path to open that the person did not say.
    Path,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Risk {
    Safe,
    Confirm(RiskReason),
    Block(BlockReason),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeFacts {
    pub role: String,
    pub subrole: Option<String>,
    pub title: String,
    pub desc: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppStatus {
    Allowed,
    Denied,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPolicy {
    #[serde(default)]
    pub allow: BTreeSet<String>,
    #[serde(default)]
    pub deny: BTreeSet<String>,
}

impl AppPolicy {
    /// What cannot be read is an error, never an empty policy: the apps that the user has denied would be allowed.
    pub fn load_from_str(json: &str) -> Result<AppPolicy, String> {
        serde_json::from_str(json).map_err(|e| format!("line {} column {}", e.line(), e.column()))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn status(&self, bundle_id: &str) -> AppStatus {
        // Deny wins, so a hand-edited file listing an app twice stays on the safe side.
        if self.deny.contains(bundle_id) {
            AppStatus::Denied
        } else if self.allow.contains(bundle_id) {
            AppStatus::Allowed
        } else {
            AppStatus::Unknown
        }
    }

    pub fn allow(&mut self, bundle_id: &str) {
        self.deny.remove(bundle_id);
        self.allow.insert(bundle_id.to_string());
    }

    pub fn deny(&mut self, bundle_id: &str) {
        self.allow.remove(bundle_id);
        self.deny.insert(bundle_id.to_string());
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AppPolicyView<'a> {
    pub policy: &'a AppPolicy,
    pub own_pid: i32,
}

const LEMMAS: [&str; 18] = [
    "send",
    "resend",
    "delete",
    "remove",
    "pay",
    "buy",
    "purchase",
    "submit",
    "merge",
    "publish",
    "post",
    "transfer",
    "deploy",
    "erase",
    "subscribe",
    "discard",
    "uninstall",
    "donate",
];

/// Commands of two words that are harmless alone ("Sort order", "Start"), and the words that may stand between them.
const PHRASES: [(&[&str], &[&str], &[&str]); 2] = [
    (
        &["place", "confirm", "complete"],
        &["your", "the", "my", "this"],
        &["order"],
    ),
    (
        &["start"],
        &[
            "your", "the", "my", "a", "free", "day", "days", "week", "month", "year",
        ],
        &["subscription", "trial"],
    ),
];

/// "place order" for tokens that begin with "Place your order".
fn phrase(toks: &[Token]) -> Option<String> {
    let first = toks.first()?.plain.as_str();
    let now = toks.get(1).is_some_and(|n| n.plain == "now");
    if matches!(first, "order" | "book") && now {
        return Some(format!("{first} now"));
    }
    let (_, between, ends) = PHRASES.iter().find(|p| p.0.contains(&first))?;
    let number = |t: &str| t.chars().all(|c| c.is_ascii_digit());
    let mut rest = toks[1..].iter().map(|t| t.plain.as_str());
    let end = rest.find(|t| !between.contains(t) && !number(t))?;
    ends.contains(&end).then(|| format!("{first} {end}"))
}

/// Whole tokens only, never a substring or inflection ("Sendgrid", "Payment" are safe).
fn lexicon_hit(text: &str) -> Option<String> {
    first_hit(text).map(|(_, word)| word)
}

fn first_hit(text: &str) -> Option<(usize, String)> {
    find(text, hit_in)
}

fn hit_in(toks: &[Token]) -> Option<(usize, String)> {
    let is = |at: usize, words: &[&str]| {
        toks.get(at)
            .is_some_and(|t| words.contains(&t.plain.as_str()))
    };
    let mut i = 0;
    while let Some(t) = toks.get(i) {
        let free = free_at(&toks[i..]);
        if free > 0 {
            i += free;
            continue;
        }
        if is(i, &["empty"]) && is(i + 1, &["trash", "bin"]) {
            return Some((i, "empty trash".to_string()));
        }
        if is(i, &["move"]) && is(i + 1, &["to"]) && is(i + 2, &["trash", "bin"]) {
            return Some((i, "move to trash".to_string()));
        }
        if LEMMAS.contains(&t.plain.as_str()) {
            return Some((i, t.plain.clone()));
        }
        if let Some(said) = phrase(&toks[i..]) {
            return Some((i, said));
        }
        if let Some(deed) = risky_at(&toks[i..]) {
            return Some((i, deed.to_string()));
        }
        if let Some(word) = disguised(t).filter(|w| LEMMAS.contains(&w.as_str())) {
            return Some((i, word));
        }
        if mixes_scripts(t) {
            return Some((i, "look-alike letters".to_string()));
        }
        i += 1;
    }
    None
}

/// Most words of a command in a list row that does not begin with its risky word.
const MAX_ROW_COMMAND_WORDS: usize = 4;

/// Would a click on a text that shows `text` have to be confirmed? Not for prose, nor `in_row` (a mail, a
/// message) for a sentence that only mentions a risky word.
pub fn is_risky_text(text: &str, in_row: bool) -> bool {
    let command = |at| at == 0 || text.split_whitespace().count() <= MAX_ROW_COMMAND_WORDS;
    text.chars().count() <= MAX_CONTROL_LABEL
        && first_hit(text).is_some_and(|(at, _)| !in_row || command(at))
}

pub fn is_risky_label(text: &str) -> bool {
    lexicon_hit(text).is_some()
}

/// Is this the name of a trash (not a sentence about one)? A click opens it, so the label is not risky; a
/// drop on it deletes.
pub fn is_trash_label(text: &str) -> bool {
    let trash = |w: &str| w.eq_ignore_ascii_case("trash") || w.eq_ignore_ascii_case("bin");
    let mut words = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty());
    words.clone().next().is_some_and(trash)
        || (text.split_whitespace().count() <= 3 && words.any(trash))
}

pub fn is_risky_key(k: &KeyCombo) -> bool {
    key_risk(k).is_some()
}

fn is_secure(f: &NodeFacts) -> bool {
    f.role == "AXSecureTextField" || f.subrole.as_deref() == Some("AXSecureTextField")
}

/// Text Cocoa would execute instead of insert: control chars (except tab and the line breaks, which
/// are plain Enter) and the function-key range.
fn has_command_char(text: &str) -> bool {
    text.chars().any(|c| {
        (c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
            || ('\u{f700}'..='\u{f8ff}').contains(&c)
    })
}

/// A denylist: send, log out, move to Trash / empty Trash.
fn key_risk(k: &KeyCombo) -> Option<RiskReason> {
    let key = k.key.to_ascii_lowercase();
    let risky = match key.as_str() {
        "enter" | "return" => k.cmd,
        "d" => k.cmd && k.shift && !k.opt && !k.ctrl,
        // Log out (with opt: without asking). Quit does not ask.
        "q" => k.cmd && k.shift && !k.ctrl,
        // Move to Trash; +shift empties it; +opt deletes permanently.
        "delete" | "backspace" => k.cmd && !k.ctrl,
        _ => false,
    };
    risky.then_some(RiskReason::KeyCombo)
}

/// Calculator labels its backspace key "Delete", which would ask "Delete?" on every press.
const KEYPAD_BUNDLES: [&str; 1] = ["com.apple.calculator"];

fn is_keypad_app(bundle_id: &str) -> bool {
    KEYPAD_BUNDLES.contains(&bundle_id)
}

/// Longest text of a control; a longer one is prose.
const MAX_CONTROL_LABEL: usize = 60;

/// A click into a text box only puts the caret there, whatever the box is called ("Post your reply").
fn label_risk(target: Option<&NodeFacts>) -> Option<RiskReason> {
    let f = target?;
    if super::actuate::is_text_role(&f.role) {
        return None;
    }
    let is_prose = |t: &str| f.role == "AXStaticText" && t.chars().count() > MAX_CONTROL_LABEL;
    [&f.title, &f.desc]
        .into_iter()
        .filter(|t| !is_prose(t))
        .find_map(|t| lexicon_hit(t))
        .map(RiskReason::Lexicon)
}

/// Typed text is never scanned for words, but a command char in it acts as a key press.
/// An unknown target is not asked about: only consequential actions are confirmed.
fn risk_of(a: &ResolvedAction, target: Option<&NodeFacts>) -> Option<RiskReason> {
    match &a.action {
        Action::Press if is_keypad_app(&a.bundle_id) => None,
        Action::Press | Action::ShowMenu => label_risk(target),
        Action::TypeText(text)
        | Action::SetValue(text)
        | Action::ReplaceText(text)
        | Action::TypeOver { text, .. } => has_command_char(text).then_some(RiskReason::KeyCombo),
        Action::MenuPath(items) => items
            .iter()
            .find_map(|i| lexicon_hit(i))
            .map(RiskReason::Lexicon),
        Action::Key(k) => key_risk(k),
        Action::ClickAt { .. } if is_keypad_app(&a.bundle_id) => None,
        Action::ClickAt { .. } | Action::DragAt { .. } => label_risk(target),
        // `OpenUrl` is safe because the actuator opens only http(s). A released key was judged
        // when it went down. App names and `spotlight` queries are never labels on screen.
        Action::Hover { .. }
        | Action::Release(_)
        | Action::SelectText(_)
        | Action::Raise
        | Action::Scroll { .. }
        | Action::ScrollBy { .. }
        | Action::OpenApp(_)
        | Action::Spotlight(_)
        | Action::OpenUrl(_)
        | Action::Screenshot { .. } => None,
    }
}

pub fn classify(a: &ResolvedAction, target: Option<&NodeFacts>, app: &AppPolicyView) -> Risk {
    if a.pid == app.own_pid && !matches!(a.action, Action::OpenApp(_)) {
        return Risk::Block(BlockReason::OwnProcess);
    }
    let status = app.policy.status(&a.bundle_id);
    if status == AppStatus::Denied {
        return Risk::Block(BlockReason::DeniedApp);
    }
    let types_text = matches!(
        a.action,
        Action::TypeText(_)
            | Action::SetValue(_)
            | Action::ReplaceText(_)
            | Action::TypeOver { .. }
            | Action::SelectText(_)
    );
    if types_text && target.is_some_and(is_secure) {
        return Risk::Block(BlockReason::SecureField);
    }
    if let Some(reason) = risk_of(a, target) {
        return Risk::Confirm(reason);
    }
    Risk::Safe
}
