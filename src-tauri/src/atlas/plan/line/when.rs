//! `when`: steps that wait for a moment.
//!
//! ```text
//! when  = "when" cond ["within" 1*3DIGIT ["s"]] ":" steps ["else" ":" steps]
//! cond  = ref ("is" | "has") (jstr / number) | ref ("<" | "<=" | ">" | ">=") number | ref "enabled"
//!       | (ref | jstr) ("appears" | "gone")
//! steps = step *(";" step)       1 to 4; `click it` or an action line of this grammar that is none of
//!                                then, screenshot and when
//! ```
//! A `;` parts steps only before a grammar word, never inside a string: `key cmd+;` is a key.

use super::{parse_line, Cmd, Cursor, LineError, Ref, VERBS};
use crate::atlas::trigger::{Compare, Test};

pub const MAX_STEPS: usize = 4;
/// Seconds; also the default.
pub const MAX_WITHIN: u16 = 300;
pub const DEFAULT_WITHIN: u16 = 30;

#[derive(Clone, Debug, PartialEq)]
pub enum Who {
    At(Ref),
    Named(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    /// The control the condition is about.
    It,
    Cmd(Cmd),
}

#[derive(Clone, Debug, PartialEq)]
pub struct When {
    /// Every time, until the time is over; the others end with the first that comes.
    pub each: bool,
    pub who: Who,
    pub test: Test,
    pub within_s: u16,
    pub steps: Vec<Do>,
    pub otherwise: Vec<Do>,
}

/// Looks outside of strings only.
fn find(line: &str, is: impl Fn(&str, usize) -> bool) -> Option<usize> {
    let (mut quoted, mut escaped) = (false, false);
    line.char_indices().find_map(|(i, c)| {
        if quoted {
            quoted = c != '"' || escaped;
            escaped = c == '\\' && !escaped;
            return None;
        }
        quoted = c == '"';
        (!quoted && is(line, i)).then_some(i)
    })
}

fn first_word(s: &str) -> String {
    let s = s.trim_start();
    let end = s.find(|c: char| !(c.is_alphanumeric() || c == '_'));
    s[..end.unwrap_or(s.len())].to_ascii_lowercase()
}

fn steps(text: &str) -> Result<Vec<Do>, LineError> {
    let ends = |s: &str, i: usize| {
        s[i..].starts_with(';')
            && {
                let next = first_word(&s[i + 1..]);
                VERBS.contains(&next.as_str()) || s[i + 1..].trim().is_empty()
            }
            && !s[..i].ends_with('+')
    };
    let mut steps = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let at = find(rest, ends).unwrap_or(rest.len());
        let words: Vec<&str> = rest[..at].split_whitespace().collect();
        steps.push(if matches!(words[..], [c, it] if c.eq_ignore_ascii_case("click") && it.eq_ignore_ascii_case("it")) {
            Do::It
        } else {
            match parse_line(&rest[..at])? {
                Some(cmd)
                    if cmd.is_action()
                        && !matches!(cmd, Cmd::Then(_) | Cmd::Screenshot(_) | Cmd::When(_)) =>
                {
                    Do::Cmd(cmd)
                }
                _ => return Err(LineError::BadWhen),
            }
        });
        rest = rest.get(at + 1..).unwrap_or("").trim_start();
    }
    if steps.is_empty() || steps.len() > MAX_STEPS {
        return Err(LineError::BadWhen);
    }
    Ok(steps)
}

fn number(word: &str) -> Result<f64, LineError> {
    let digits = word.strip_prefix('-').unwrap_or(word);
    let plain = !digits.is_empty()
        && digits.len() <= 12
        && digits.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    (plain.then(|| word.parse().ok()).flatten()).ok_or(LineError::BadWhen)
}

fn test(c: &mut Cursor) -> Result<Test, LineError> {
    c.skip_ws();
    for (sign, how) in [
        ("<=", Compare::AtMost),
        (">=", Compare::AtLeast),
        ("<", Compare::Under),
        (">", Compare::Over),
    ] {
        if let Some(rest) = c.0.strip_prefix(sign) {
            c.0 = rest;
            let n = number(c.word().ok_or(LineError::BadWhen)?)?;
            return Ok(Test::Number(how, n));
        }
    }
    let word = c.word().ok_or(LineError::BadWhen)?.to_ascii_lowercase();
    match word.as_str() {
        "is" | "has" | "contains" | "=" | "==" => {
            c.skip_ws();
            let text = if c.0.starts_with('"') {
                c.string()?
            } else {
                // Also what one would say instead of `gone` and `enabled`.
                match c.word().ok_or(LineError::BadWhen)? {
                    w if w.eq_ignore_ascii_case("enabled") => return Ok(Test::Enabled),
                    w if w.eq_ignore_ascii_case("gone") => return Ok(Test::Gone),
                    w => number(w).map(|_| w.to_string())?,
                }
            };
            if text.trim().is_empty() {
                return Err(LineError::BadWhen);
            }
            Ok(if matches!(word.as_str(), "has" | "contains") {
                Test::Has(text)
            } else {
                Test::Is(text)
            })
        }
        "enabled" => Ok(Test::Enabled),
        "appears" => Ok(Test::Appears),
        "gone" | "disappears" => Ok(Test::Gone),
        _ => Err(LineError::BadWhen),
    }
}

pub(super) fn parse(c: &mut Cursor) -> Result<When, LineError> {
    let colon = find(c.0, |s, i| s[i..].starts_with(':')).ok_or(LineError::BadWhen)?;
    let (head, body) = (&c.0[..colon], &c.0[colon + 1..]);
    c.0 = "";
    let mut h = Cursor(head);
    h.skip_ws();
    let each = first_word(h.0) == "each";
    if each {
        let _ = h.word();
    }
    let who = if h.starts_ref() {
        Who::At(h.reference()?)
    } else {
        h.skip_ws();
        if !h.0.starts_with('"') {
            return Err(LineError::BadWhen);
        }
        Who::Named(h.string()?)
    };
    let test = test(&mut h)?;
    if let Who::Named(name) = &who {
        let there = matches!(test, Test::Appears | Test::Gone);
        if !there || name.trim().is_empty() || name.chars().count() > super::MAX_NAME {
            return Err(LineError::BadWhen);
        }
    }
    let within_s = match h.word() {
        None => DEFAULT_WITHIN,
        Some(w) if w.eq_ignore_ascii_case("within") => {
            let w = h.word().ok_or(LineError::BadWhen)?;
            let digits = w.strip_suffix('s').unwrap_or(w);
            let n: u16 = digits.parse().map_err(|_| LineError::BadWhen)?;
            if !(1..=MAX_WITHIN).contains(&n) || !h.at_end() && first_word(h.0) != "s" {
                return Err(LineError::BadWhen);
            }
            n
        }
        Some(_) => return Err(LineError::BadWhen),
    };
    let apart = |s: &str, i: usize| {
        let before = s[..i].chars().next_back();
        before.is_none_or(|c| c.is_whitespace() || c == ';')
            && s[i..]
                .get(..5)
                .is_some_and(|w| w.eq_ignore_ascii_case("else:"))
    };
    let (then, otherwise) = match find(body, apart) {
        Some(at) => (&body[..at], steps(&body[at + 5..])?),
        None => (body, Vec::new()),
    };
    Ok(When {
        each,
        who,
        test,
        within_s,
        steps: steps(then)?,
        otherwise,
    })
}

#[cfg(test)]
#[path = "when_tests.rs"]
mod tests;
