//! What the planner asked to `remember`. What does not fit is never left out in silence: the planner would read it
//! again, or take a part for all of it.

use crate::atlas::serialize::{fit_lines, raw_line};

/// In `est_tokens`.
pub const REMEMBERED_TOKENS: usize = 1200;
const MAX_FACTS: usize = 40;
const FACT_BYTES: usize = 2000;
const TOLD: usize = 80;

/// Oldest first.
#[derive(Clone, Debug, Default)]
pub struct Facts(Vec<String>);

pub fn section(facts: &[String]) -> String {
    fit_lines("--- remembered", facts, REMEMBERED_TOKENS, FACT_BYTES)
}

/// "Counter: 5" is about "Counter".
fn label(fact: &str) -> Option<String> {
    let (label, _) = fact.split_once(": ")?;
    Some(label.trim().to_lowercase())
}

fn goes_on(new: &str, old: &str) -> bool {
    let more = new.strip_prefix(old);
    more.is_some_and(|more| !more.starts_with(char::is_alphanumeric))
}

fn cut(fact: &str, bytes: usize) -> String {
    if fact.len() <= bytes {
        return fact.to_string();
    }
    let room = bytes - "\u{2026}".len();
    let end = (0..=room).rev().find(|&i| fact.is_char_boundary(i));
    format!("{}\u{2026}", &fact[..end.unwrap_or(0)])
}

impl Facts {
    pub fn all(&self) -> &[String] {
        &self.0
    }

    /// Returns what the planner is told when something was lost.
    pub fn add(&mut self, fact: &str) -> Option<String> {
        let whole = raw_line(fact.trim(), usize::MAX);
        let fact = cut(&whole, FACT_BYTES);
        if fact.is_empty() || self.0.contains(&fact) {
            return None;
        }
        self.0.retain(|old| !goes_on(&fact, old));
        let about = label(&fact);
        let same = (self.0.iter()).position(|old| about.is_some() && label(old) == about);
        let replaced = same.map(|i| self.0.remove(i));
        self.0.push(fact);

        let all = self.0.len();
        let mut from = all.saturating_sub(MAX_FACTS);
        while section(&self.0[from..]).lines().count() <= all - from {
            from += 1;
        }
        let gone: Vec<String> = self.0.drain(..from).collect();

        let quoted = |old: &String| format!("\"{}\"", cut(old, TOLD));
        if whole.len() > FACT_BYTES {
            Some("remember: the fact was too long and was cut at its end; write what is missing there as another fact".to_string())
        } else if let Some(old) = gone.first() {
            let more = if gone.len() > 1 {
                " and more of the oldest"
            } else {
                ""
            };
            Some(format!(
                "remember: there was no room for all facts, left out: {}{more}",
                quoted(old)
            ))
        } else {
            replaced.map(|old| {
                format!(
                    "remember: {} was replaced by the new fact that begins alike",
                    quoted(&old)
                )
            })
        }
    }
}

#[cfg(test)]
#[path = "facts_tests.rs"]
mod tests;
