//! Which of the words heard so far can be relied on.
//!
//! The model hears the growing utterance again and again, and each time may read its last word otherwise: of
//! "calculator" it first hears "cap", then "calcul". So:
//! - the last word is left out until a second look hears it too, or it is quiet after it;
//! - a word is committed when two looks in a row agree on it and on every word before it, and it is not the last of
//!   either. What is committed is never taken back: when a later look disagrees, its words go on where the committed
//!   ones end, and the final text, which is made of one look at everything, sets it right.
//!
//! Case and punctuation do not count: "seven." becomes "seven, then" as the sentence goes on.

use std::ops::Range;

#[derive(Debug, Default)]
pub struct Partials {
    committed: String,
    /// The committed words of this part, for comparing.
    agreed: Vec<String>,
    /// What the last look heard.
    last: Vec<String>,
}

struct Word {
    /// Without the punctuation after it.
    core: Range<usize>,
    /// With it.
    whole: Range<usize>,
    plain: String,
}

fn words(text: &str) -> Vec<Word> {
    let mut found = Vec::new();
    for word in text.split_whitespace() {
        // `word` is a part of `text`.
        let at = word.as_ptr() as usize - text.as_ptr() as usize;
        let core = word.trim_end_matches(|c: char| c.is_ascii_punctuation() || c == '…');
        let plain: String = word
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        // A dash on its own belongs to the word before it.
        if !plain.is_empty() {
            found.push(Word {
                core: at..at + core.len(),
                whole: at..at + word.len(),
                plain,
            });
        }
    }
    found
}

/// How many of `heard`'s words say what `agreed` says: where the two match best.
fn same_words(agreed: &[String], heard: &[Word]) -> usize {
    // The row of an edit distance: of all of `agreed` against the first `n` words of `heard`.
    let mut row: Vec<usize> = (0..=heard.len()).collect();
    for (i, word) in agreed.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (n, other) in heard.iter().enumerate() {
            let swap = diagonal + usize::from(*word != other.plain);
            diagonal = row[n + 1];
            row[n + 1] = swap.min(diagonal + 1).min(row[n] + 1);
        }
    }
    (0..row.len())
        .min_by_key(|n| (row[*n], n.abs_diff(agreed.len())))
        .unwrap_or(0)
}

impl Partials {
    /// Takes in what a look at the whole part heard; `quiet` when nothing has been said since its last word. Gives
    /// `committed` and `tentative`.
    pub fn hear(&mut self, text: &str, quiet: bool) -> (String, String) {
        let heard = words(text);
        let shown = match heard.last() {
            Some(last) if !quiet && self.last.get(heard.len() - 1) != Some(&last.plain) => {
                heard.len() - 1
            }
            _ => heard.len(),
        };
        let safe = heard.len().min(self.last.len()).saturating_sub(1);
        let stayed = self
            .last
            .iter()
            .zip(&heard)
            .take(safe)
            .take_while(|(before, now)| **before == now.plain)
            .count();
        let mut from = same_words(&self.agreed, &heard);
        if stayed > from {
            self.committed += self.glue(from);
            self.committed += &text[start(&heard, from)..heard[stayed - 1].core.end];
            self.agreed
                .extend(heard[from..stayed].iter().map(|w| w.plain.clone()));
            from = stayed;
        }
        let tentative = if shown > from {
            let last = &heard[shown - 1];
            // A full stop is a guess as long as the voice goes on.
            let end = if quiet { last.whole.end } else { last.core.end };
            format!("{}{}", self.glue(from), &text[start(&heard, from)..end])
        } else {
            String::new()
        };
        self.last = heard.into_iter().map(|w| w.plain).collect();
        (self.committed.clone(), tentative)
    }

    /// The part is over and `text` is what it says: all of it is committed. The next look hears only what follows.
    pub fn next_part(&mut self, text: &str) {
        let heard = words(text);
        let from = same_words(&self.agreed, &heard);
        if let Some(last) = heard.last().filter(|_| heard.len() > from) {
            self.committed += self.glue(from);
            self.committed += &text[start(&heard, from)..last.whole.end];
        }
        self.agreed.clear();
        self.last.clear();
    }

    /// What goes between the committed words and word `from`: what follows a word brings its own blank along.
    fn glue(&self, from: usize) -> &'static str {
        if from == 0 && !self.committed.is_empty() {
            " "
        } else {
            ""
        }
    }
}

/// Where the text from word `from` on begins: right after the word before it.
fn start(heard: &[Word], from: usize) -> usize {
    match from {
        0 => heard.first().map_or(0, |w| w.whole.start),
        n => heard[n - 1].core.end,
    }
}

/// Words that no sentence ends on: after one of them more will come.
const GOES_ON: [&str; 44] = [
    "a", "an", "the", "and", "or", "but", "so", "then", "to", "of", "for", "with", "in", "on",
    "at", "from", "into", "onto", "about", "by", "my", "your", "our", "their", "his", "her", "its",
    "that", "which", "because", "if", "when", "is", "are", "was", "uh", "um", "uhm", "umm", "er",
    "erm", "hmm", "ah", "like",
];

/// Whether a sentence may be over after these words.
pub fn may_end(text: &str) -> bool {
    let text = text.trim_end_matches(|c: char| c.is_whitespace() || ".!?…".contains(c));
    !text.ends_with(',')
        && words(text)
            .last()
            .is_none_or(|w| !GOES_ON.contains(&w.plain.as_str()))
}

#[cfg(test)]
mod tests;
