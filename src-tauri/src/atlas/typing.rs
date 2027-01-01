//! Echo-paced typing plan: short chunks that never split a grapheme, a collapse step first
//! when text is selected, and never into a secure field.
//!
//! Contract:
//! - `chunks(text)`: concatenating the chunks gives `text` exactly; no chunk is empty; every
//!   chunk boundary is a grapheme-cluster boundary; each chunk has at most `MAX_CHUNK_CHARS`
//!   chars, except a single grapheme cluster longer than that, which is its own chunk.
//!   `chunks("")` is empty. Chunks are filled greedily (each is as long as those rules allow),
//!   so 100 single-scalar chars make exactly 5 chunks.
//! - `plan(text, target)`: `Err(SecureTarget)` when `target.secure` (whatever the text); empty
//!   text gives `Ok(vec![])` (nothing to type, nothing to collapse); otherwise `Collapse` first
//!   when `target.has_selection` (typing would replace the selection), then one `Chunk` per
//!   element of `chunks(text)`.
//! - `plan_over(text)`: `DeleteSelection`, then one `Chunk` per element of `chunks(text)`: the text takes the
//!   place of what is selected, and the chunks echo against the value without it.
//! - `plan_replace(text)`: `SelectAll`, then `DeleteSelection`, then one `Chunk` per element of
//!   `chunks(text)`; empty text gives just the first two (clearing the field). Never `Collapse`:
//!   the field is cleared first, so the chunks echo against the post-delete value.

use unicode_segmentation::UnicodeSegmentation;

pub const MAX_CHUNK_CHARS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeTarget {
    pub secure: bool,
    pub has_selection: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypingStep {
    /// Collapse the selection (caret to its end) before typing.
    Collapse,
    /// Select the whole field (Cmd+A), before a replace.
    SelectAll,
    /// Delete the selection (key 51), clearing the field before a replace.
    DeleteSelection,
    Chunk(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypingBlocked {
    SecureTarget,
}

pub fn chunks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_chars = 0;
    for g in text.graphemes(true) {
        let n = g.chars().count();
        if cur_chars + n > MAX_CHUNK_CHARS && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
            cur_chars = 0;
        }
        cur.push_str(g);
        cur_chars += n;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn plan(text: &str, target: &TypeTarget) -> Result<Vec<TypingStep>, TypingBlocked> {
    if target.secure {
        return Err(TypingBlocked::SecureTarget);
    }
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let mut steps = Vec::new();
    if target.has_selection {
        steps.push(TypingStep::Collapse);
    }
    steps.extend(chunks(text).into_iter().map(TypingStep::Chunk));
    Ok(steps)
}

/// The plan for text that goes over the selection there is.
pub fn plan_over(text: &str) -> Vec<TypingStep> {
    let mut steps = vec![TypingStep::DeleteSelection];
    steps.extend(chunks(text).into_iter().map(TypingStep::Chunk));
    steps
}

/// The `replace` plan: select all, delete, then type. Empty text clears only.
pub fn plan_replace(text: &str) -> Vec<TypingStep> {
    let mut steps = vec![TypingStep::SelectAll];
    steps.extend(plan_over(text));
    steps
}
