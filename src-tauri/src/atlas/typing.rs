//! Echo-paced typing plan: short chunks that never split a grapheme, and never into a secure field.

use unicode_segmentation::UnicodeSegmentation;

pub const MAX_CHUNK_CHARS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeTarget {
    pub secure: bool,
    pub has_selection: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypingStep {
    /// Caret to the end of the selection, so typing does not replace it.
    Collapse,
    /// Cmd+A.
    SelectAll,
    /// Key 51.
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

pub fn plan_over(text: &str) -> Vec<TypingStep> {
    let mut steps = vec![TypingStep::DeleteSelection];
    steps.extend(chunks(text).into_iter().map(TypingStep::Chunk));
    steps
}

/// Empty text clears only.
pub fn plan_replace(text: &str) -> Vec<TypingStep> {
    let mut steps = vec![TypingStep::SelectAll];
    steps.extend(plan_over(text));
    steps
}
