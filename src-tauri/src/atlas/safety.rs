//! Risk classification: what may run, what must ask, what never runs.
//!
//! Contract (only consequential actions are confirmed). This is what an action is judged by alone: its element, its
//! key, its app. `runtime::gate` adds what needs the window, the text typed before, or the person's words (a return
//! that presses a control or sends, commands, addresses, programs). `classify` checks in this order, first hit
//! wins:
//! 1. `a.pid == view.own_pid` -> `Block(OwnProcess)`, but for `OpenApp`, which touches no window of Atlas.
//! 2. app denied by the policy -> `Block(DeniedApp)` (deny beats allow when both list it).
//! 3. `TypeText`, `SetValue` or `ReplaceText` into a secure target (role or subrole `AXSecureTextField`)
//!    -> `Block(SecureField)`.
//! 4. Risky action -> `Confirm(Lexicon(lemma))` or `Confirm(KeyCombo)`:
//!    - Lexicon: the target's title and desc (for `Press`, `ShowMenu`, and for a `ClickAt` or
//!      `DragAt` the element under the point) or any element of a `MenuPath` is read letter by letter in its
//!      plain form (NFKC, without hidden characters), lower-cased, with accents dropped for the English words,
//!      and split into tokens at every non-alphanumeric char (including NBSP, `_`,
//!      `-`). A hit is a token EQUAL to a lemma (never a substring or inflection: "Sendgrid",
//!      "Sending", "Payment", "Signature" are safe). Lemmas: send, resend, delete, remove, pay,
//!      buy, purchase, submit, merge, publish, post, transfer, deploy, erase, subscribe, discard, uninstall,
//!      donate, and the phrases "empty trash" and "move to trash" (also "bin", adjacent tokens), "order / book now",
//!      "place / confirm / complete (your) order" and "start (your free) subscription / trial". ("sign" is not a
//!      lemma: "Sign in" is harmless.) The words of 17 other languages are in `risky_words.rs`; a word that mixes
//!      the letters of two scripts is a hit too. The reason carries the matching lemma, for another language "send",
//!      "delete" or "pay". Text being typed (`TypeText`, `SetValue`) is never scanned for lemmas. A drag is classified at both ends and the stricter risk wins (`runtime::vet`).
//!      Exception: in a keypad app (`KEYPAD_BUNDLES`, exactly
//!      `com.apple.calculator`, whose backspace key is labelled "Delete") the lexicon is not applied to
//!      `Press` or `ClickAt`; menu paths, key combos and the deny list are judged as everywhere.
//!    - Key combos are a DENYLIST, key names case-insensitive, modifiers exact; only these are
//!      `Confirm(KeyCombo)`: cmd+enter/return (send), and any combo that holds cmd with
//!      enter/return, however many other modifiers ride along; cmd+shift+d (send in Apple Mail);
//!      cmd+shift+q, cmd+opt+shift+q (log out); every combo that holds cmd and delete/backspace
//!      without ctrl: cmd+delete (move to Trash), cmd+shift+delete (empty Trash), cmd+opt+delete
//!      (Delete Immediately, permanent), cmd+opt+shift+delete (empty Trash without asking), and
//!      the same with backspace. Every other key is `Safe`:
//!      plain enter/return (on any target), delete, space, letters, cmd+q (quit), cmd+opt+esc
//!      (Force Quit; quitting does not ask), cmd+s/v/n/w/x/tab, function keys.
//!      Target facts never change a key's verdict here (`runtime::gate` looks at what it presses).
//!    - `OpenUrl` is safe here (the actuator only opens http/https).
//!    - Typed text (`TypeText`, `SetValue`, `ReplaceText`): `\n` and `\r` are plain Enter and `Safe`. Any other
//!      char that Cocoa text input turns into a command is `Confirm(KeyCombo)`:
//!      any `char::is_control` except `'\t'`, `'\n'`, `'\r'` (so U+0003 insertNewline, U+007F and
//!      U+0008 deleteBackward, U+001B, C1), or a char in the NSEvent function-key range
//!      U+F700..=U+F8FF (arrows, F-keys, forward delete). This holds with or without facts.
//!    - No facts is `Safe`: `Press`, `ShowMenu`, `TypeText`, `SetValue` with no `NodeFacts` and a
//!      `ClickAt`/`DragAt` whose point lies in no known element cannot be judged by the lexicon, and
//!      a question for each of them would only be in the way (a secure target, when known, still
//!      blocks first). `Raise`, `Scroll`, `OpenApp`, `MenuPath` and keys name no element and need no facts.
//! 5. Otherwise `Safe`. An app on neither list is not asked about merely for being new; only a
//!    consequential action (rules 3-4) confirms. (`UnknownTarget` is no longer
//!    produced by `classify`.)
//!
//! `AppPolicy` is the in-memory allow/deny book. `load_from_str` treats anything that is not
//! `{"allow":[..strings..],"deny":[..strings..]}` (either key may be missing) as an error.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::action::{Action, KeyCombo, ResolvedAction};
use super::risky_words::{disguised, find, free_at, mixes_scripts, risky_at, Token};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RiskReason {
    Lexicon(String),
    KeyCombo,
    /// Not produced by `classify` (an action with no target facts is `Safe`); kept because the
    /// runtime's confirmation code mapping still names it.
    UnknownTarget,
    /// A command for a shell that was not spoken. This and the next two are found by `runtime::gate`, which knows
    /// the person's words.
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
    /// A path to open that the person did not say (`runtime::gate`).
    Path,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Risk {
    Safe,
    Confirm(RiskReason),
    Block(BlockReason),
}

/// Facts about the target element the classifier needs.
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

    /// Allow the app and drop it from the deny list.
    pub fn allow(&mut self, bundle_id: &str) {
        self.deny.remove(bundle_id);
        self.allow.insert(bundle_id.to_string());
    }

    /// Deny the app and drop it from the allow list.
    pub fn deny(&mut self, bundle_id: &str) {
        self.allow.remove(bundle_id);
        self.deny.insert(bundle_id.to_string());
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AppPolicyView<'a> {
    pub policy: &'a AppPolicy,
    /// Atlas's own process (see rule 1 in the module doc).
    pub own_pid: i32,
}

/// The English words; those of the other languages are in `risky_words.rs`.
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

/// The first lexicon lemma among the label's whole tokens ("empty trash" is two adjacent tokens).
fn lexicon_hit(text: &str) -> Option<String> {
    first_hit(text).map(|(_, word)| word)
}

/// `lexicon_hit` with the place of its first token.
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
        // Finder's own word for deleting a file ("Move to Trash", "Move to Bin").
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

/// Would a press on something so labelled have to be confirmed?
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
    // "Trash, 3 unread messages": the name comes first.
    words.clone().next().is_some_and(trash)
        || (text.split_whitespace().count() <= 3 && words.any(trash))
}

/// Would this key have to be confirmed?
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

/// A key combo is risky only if it is on the denylist (only consequential actions are
/// confirmed): send, log out, move to Trash / empty Trash. Modifiers are matched
/// exactly, except that any combo holding cmd with enter/return counts as a send.
fn key_risk(k: &KeyCombo) -> Option<RiskReason> {
    let key = k.key.to_ascii_lowercase();
    let risky = match key.as_str() {
        "enter" | "return" => k.cmd,
        "d" => k.cmd && k.shift && !k.opt && !k.ctrl,
        // cmd+shift+q (log out) and cmd+opt+shift+q (log out without asking). Quit (cmd+q) and Force
        // Quit (cmd+opt+esc) do not ask.
        "q" => k.cmd && k.shift && !k.ctrl,
        // Every cmd+delete combo: move to Trash, +shift empty Trash, +opt Delete Immediately
        // (permanent), +opt+shift empty Trash without asking. Deleting asks.
        "delete" | "backspace" => k.cmd && !k.ctrl,
        _ => false,
    };
    risky.then_some(RiskReason::KeyCombo)
}

/// Apps whose buttons are a keypad, not commands on user data: Calculator labels its backspace key
/// "Delete", which would ask "Delete?" on every press. Exact bundle id only.
const KEYPAD_BUNDLES: [&str; 1] = ["com.apple.calculator"];

fn is_keypad_app(bundle_id: &str) -> bool {
    KEYPAD_BUNDLES.contains(&bundle_id)
}

/// Longest text of a control; a longer one is prose.
const MAX_CONTROL_LABEL: usize = 60;

/// The lexicon over an element's title and desc; no facts means nothing to scan, so no risk.
///
/// A click into a text box only puts the caret there, whatever the box is called ("Post your reply"), and a
/// long text on a page is something to read, not a control.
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

/// Risky by what the action is about. Typed text is never scanned for words, but a command char in
/// it (delete, function key; not a line break) acts as a key press. An action whose target is
/// unknown is not asked about (only consequential actions are confirmed).
fn risk_of(a: &ResolvedAction, target: Option<&NodeFacts>) -> Option<RiskReason> {
    match &a.action {
        Action::Press if is_keypad_app(&a.bundle_id) => None,
        Action::Press | Action::ShowMenu => label_risk(target),
        Action::TypeText(text)
        | Action::SetValue(text)
        | Action::ReplaceText(text)
        | Action::TypeOver { text, .. } => {
            has_command_char(text).then_some(RiskReason::KeyCombo)
        }
        Action::MenuPath(items) => items
            .iter()
            .find_map(|i| lexicon_hit(i))
            .map(RiskReason::Lexicon),
        Action::Key(k) => key_risk(k),
        // A click or drag lands on whatever is at the point: the facts are those of the element the
        // point lies in (the caller looks it up); a point inside no known element has none.
        Action::ClickAt { .. } if is_keypad_app(&a.bundle_id) => None,
        Action::ClickAt { .. } | Action::DragAt { .. } => label_risk(target),
        // Only http(s) opens (the actuator refuses the rest), and the user's browser is the effect.
        // A screenshot only reads the screen and writes a new file on the Desktop. A hover presses
        // nothing: the pointer only rests on the element, whatever its label says. Selecting changes no text.
        // Letting go of a key that was judged when it went down does nothing new.
        Action::Hover { .. }
        | Action::Release(_)
        | Action::SelectText(_)
        | Action::Raise
        | Action::Scroll { .. }
        | Action::ScrollBy { .. }
        // The query of a `spotlight` is the user's own words for what to open, never a label on screen:
        // like `OpenApp`'s name it is not scanned.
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
    // No confirmation just because the app is new to Atlas: only a
    // consequential action (lexicon, denylisted key combo, command char) asks. The deny list still blocks.
    Risk::Safe
}
