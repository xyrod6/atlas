//! What a `when` line of the planner waits for: what a control shows, or whether it is there at all.

use super::action::ResolvedAction;
use super::actuate::Anchor;
use super::model::{AppRef, NodeId, SnapshotId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compare {
    Under,
    AtMost,
    AtLeast,
    Over,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Test {
    /// All of its text is this; a number is the same however it is written.
    Is(String),
    Has(String),
    Number(Compare, f64),
    Enabled,
    Appears,
    Gone,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub title: String,
    pub desc: String,
    pub value: Option<String>,
    /// `None`: it does not say.
    pub enabled: Option<bool>,
}

impl Seen {
    fn texts(&self) -> impl Iterator<Item = &str> {
        let all = [self.value.as_deref().unwrap_or(""), &self.title, &self.desc];
        all.into_iter().map(str::trim).filter(|t| !t.is_empty())
    }

    pub fn shows(&self) -> &str {
        self.texts().next().unwrap_or("")
    }

    /// `None`: there is none, or more than one.
    pub fn number(&self) -> Option<f64> {
        self.texts().find_map(number_in)
    }

    /// For what can be told from the control alone.
    pub fn is(&self, test: &Test) -> bool {
        let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
        match test {
            Test::Is(want) => {
                let number = number_alone(want);
                self.texts()
                    .any(|t| same(t, want) || number.is_some() && number_alone(t) == number)
            }
            Test::Has(want) => {
                let want = want.trim().to_lowercase();
                self.texts().any(|t| t.to_lowercase().contains(&want))
            }
            Test::Number(how, than) => self.number().is_some_and(|n| match how {
                Compare::Under => n < *than,
                Compare::AtMost => n <= *than,
                Compare::AtLeast => n >= *than,
                Compare::Over => n > *than,
            }),
            Test::Enabled => self.enabled == Some(true),
            Test::Appears => true,
            Test::Gone => false,
        }
    }
}

fn number_alone(text: &str) -> Option<f64> {
    let text = text.trim();
    let plain = text.starts_with(|c: char| c == '-' || c.is_ascii_digit())
        && text.ends_with(|c: char| c.is_ascii_digit());
    let only = !text.contains(|c: char| c.is_alphabetic() || c.is_whitespace());
    (plain && only).then(|| number_in(text)).flatten()
}

/// A clock ("0:05") counts in seconds. `None` with more than one number: nothing says which is meant.
pub fn number_in(text: &str) -> Option<f64> {
    let chars: Vec<char> = text.chars().collect();
    let digit = |i: usize| chars.get(i).is_some_and(char::is_ascii_digit);
    let mut found = None;
    let mut i = 0;
    while i < chars.len() {
        if !digit(i) {
            i += 1;
            continue;
        }
        if found.is_some() {
            return None;
        }
        let from = i;
        while digit(i) || matches!(chars.get(i), Some('.' | ',' | ':')) && digit(i + 1) {
            i += 1;
        }
        let word: String = chars[from..i].iter().collect();
        // A dash between two words is no minus.
        let minus = from > 0
            && matches!(chars[from - 1], '-' | '\u{2212}')
            && !(from > 1 && chars[from - 2].is_alphanumeric());
        let n = value_of(&word)?;
        found = Some(if minus { -n } else { n });
    }
    found
}

fn value_of(word: &str) -> Option<f64> {
    if word.contains(':') {
        return word.split(':').try_fold(0.0, |sum, part| {
            Some(sum * 60.0 + part.replace(',', ".").parse::<f64>().ok()?)
        });
    }
    // A comma before three digits parts the thousands, any other is a decimal one.
    let groups: Vec<&str> = word.split(',').collect();
    let thousands = groups.len() > 1
        && groups[0].len() <= 3
        && groups[1..]
            .iter()
            .all(|g| g.split('.').next().is_some_and(|g| g.len() == 3));
    let plain = word.replace(',', if thousands { "" } else { "." });
    plain.parse().ok()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Trigger {
    /// The line without its steps, for the receipt.
    pub what: String,
    pub on: On,
    pub test: Test,
    /// Stands until its time is over and fires each time it gets true anew.
    pub each: bool,
    pub within_ms: u64,
    pub steps: Vec<Step>,
    /// Done when the time is over.
    pub otherwise: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum On {
    Control(Anchor),
    Named(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Press the control that the trigger is about.
    PressIt,
    Do {
        action: ResolvedAction,
        anchor: Option<Box<Anchor>>,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Looks {
    /// One for each standing trigger, in their order; `None`: nothing to read for that one.
    pub controls: Vec<Option<(SnapshotId, NodeId)>>,
    /// The whole window is needed: something is to appear, or a control is not where it was.
    pub tree: Option<AppRef>,
}

#[cfg(test)]
#[path = "trigger_tests.rs"]
mod tests;
