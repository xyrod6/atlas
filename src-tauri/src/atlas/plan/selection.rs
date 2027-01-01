//! The selected text, as a line of the small model's question. The training code defines the line.
//! Privacy: the words go to the model on this Mac only, never into log, trace, history or planner prompt.

use std::time::{Duration, Instant};

use super::commands::on_one_line;
use super::steps::{clean, cut, Shown, FIELDS};
use crate::atlas::model::Rect;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    Nothing,
    Blanks,
    Text(String),
    All,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Spot {
    pub pid: i32,
    pub role: String,
    pub frame: Option<Rect>,
}

/// `None`: the cursor moved, or it cannot be read in time.
pub type SelectionReader = Box<dyn FnMut(&Spot) -> Option<Selection> + Send>;

impl Spot {
    /// Another field may have the cursor by now. An unknown place says nothing.
    fn is<E>(&self, f: &Focused<E>) -> bool {
        let near = |a: f64, b: f64| (a - b).abs() <= 1.0;
        let same =
            |a: Rect, b: Rect| near(a.x, b.x) && near(a.y, b.y) && near(a.w, b.w) && near(a.h, b.h);
        self.role == f.role && self.frame.zip(f.frame).is_none_or(|(a, b)| same(a, b))
    }
}

/// Never while a password is typed anywhere, and never from Atlas's own window.
pub fn may_read(pid: i32, own_pid: i32, secure_input: bool) -> bool {
    !secure_input && pid != own_pid
}

/// Places and lengths are in UTF-16 units.
pub struct Focused<E> {
    pub el: E,
    pub role: String,
    pub frame: Option<Rect>,
    pub secure: bool,
    pub at: usize,
    pub len: usize,
    pub total: Option<usize>,
}

/// `None` is a read that failed or was not over at `until`.
pub trait TextSource {
    type El;
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn focused(&self, pid: i32, until: Instant) -> Option<Focused<Self::El>>;
    fn selected(&self, el: &Self::El, until: Instant) -> Option<String>;
    fn part(&self, el: &Self::El, at: usize, len: usize, until: Instant) -> Option<String>;
    /// `None` also when longer than `WHOLE`.
    fn whole(&self, el: &Self::El, until: Instant) -> Option<String>;
}

/// A slower app gets no line.
pub const MOST: Duration = Duration::from_millis(50);

const SEEN: usize = 40;
/// A document may have a million characters.
const PART: usize = 400;
/// Longer whole texts are given up: processing them takes time that no message timeout counts.
pub const WHOLE: usize = 10_000;

fn cleaned(text: &str) -> String {
    clean(&on_one_line(text))
}

pub fn read<S: TextSource>(src: &S, spot: &Spot, until: Instant) -> Option<Selection> {
    let f = src.focused(spot.pid, until)?;
    if f.secure || !spot.is(&f) || !FIELDS.contains(&f.role.as_str()) {
        return None;
    }
    if f.len == 0 {
        return Some(Selection::Nothing);
    }
    let words = words(src, &f, until)?;
    if words.is_empty() {
        return Some(Selection::Blanks);
    }
    match is_all(src, &f, until) {
        Some(true) => Some(Selection::All),
        // Out of time: it may be all the text.
        None if src.now() >= until => None,
        _ => Some(Selection::Text(cut(&words, SEEN))),
    }
}

fn words<S: TextSource>(src: &S, f: &Focused<S::El>, until: Instant) -> Option<String> {
    if f.len > PART {
        let begins = src.part(&f.el, f.at, PART, until).map(|t| cleaned(&t));
        // The last char may be half of a UTF-16 pair.
        if let Some(t) = begins.filter(|t| t.chars().count() > SEEN) {
            return Some(t);
        }
    }
    if f.len > WHOLE {
        return None;
    }
    let there = |t: &String| !t.is_empty();
    let text = (src.selected(&f.el, until).filter(there))
        .or_else(|| src.part(&f.el, f.at, f.len, until).filter(there))
        .or_else(|| Some(split(src, f, until)?[1].clone()))?;
    Some(cleaned(&text))
}

/// Nothing visible beside the selection. `None`: the app does not tell.
fn is_all<S: TextSource>(src: &S, f: &Focused<S::El>, until: Instant) -> Option<bool> {
    let end = f.at.checked_add(f.len)?;
    let blank = |at, len| match len {
        0 => Some(true),
        _ => Some(cleaned(&src.part(&f.el, at, len, until)?).is_empty()),
    };
    // Some apps give a place beyond the length they tell.
    if let Some(after) = f.total.and_then(|t| t.checked_sub(end)) {
        if f.at + after > PART {
            return Some(false);
        }
        let both = blank(0, f.at).and_then(|b| Some(b && blank(end, after)?));
        if both.is_some() {
            return both;
        }
    }
    let [before, _, after] = split(src, f, until)?;
    Some(cleaned(&before).is_empty() && cleaned(&after).is_empty())
}

/// Before, selected, after.
fn split<S: TextSource>(src: &S, f: &Focused<S::El>, until: Instant) -> Option<[String; 3]> {
    if f.total.is_some_and(|t| t > WHOLE) {
        return None;
    }
    let whole = src.whole(&f.el, until)?;
    let units: Vec<u16> = whole.encode_utf16().take(WHOLE + 1).collect();
    if units.len() > WHOLE {
        return None;
    }
    let end = f.at.checked_add(f.len).filter(|&end| end <= units.len())?;
    Some([&units[..f.at], &units[f.at..end], &units[end..]].map(String::from_utf16_lossy))
}

/// A marked row, file or cell is what a command acts on, unless the cursor is in an editor.
pub(super) fn may_be_told(lettered: &[Shown]) -> bool {
    let editor = |c: &Shown| c.focused && c.control.role == "AXTextArea";
    let marked =
        |c: &Shown| c.says_selected() && !["AXTextArea", "AXTab"].contains(&c.control.role);
    lettered.iter().any(editor) || !lettered.iter().any(marked)
}

impl Selection {
    pub fn line(&self) -> String {
        match self {
            Selection::Nothing => "Selected: nothing".to_string(),
            Selection::Blanks => String::new(),
            Selection::Text(words) => format!("Selected: \"{words}\""),
            Selection::All => "Selected: all the text".to_string(),
        }
    }

    /// For everyone but the model.
    pub fn line_without_words(&self) -> String {
        match self {
            Selection::Text(_) => Selection::Text("\u{2026}".to_string()).line(),
            _ => self.line(),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Selection::Nothing => "nothing",
            Selection::Blanks => "blanks",
            Selection::Text(_) => "text",
            Selection::All => "all",
        }
    }
}
