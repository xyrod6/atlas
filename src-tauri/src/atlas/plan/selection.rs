//! What is selected in the text that has the cursor, as a line of its own above the controls of the question. Only a
//! model whose atlas.json says "selection": true was trained on it. The training code of the model defines the
//! line; `selection_tests.rs` holds this to the cases that were written with it.
//! The words go to the model on this Mac and nowhere else: not into the log, the trace, the history or the planner's
//! prompt.

use std::time::{Duration, Instant};

use super::commands::on_one_line;
use super::steps::{clean, cut, Shown, FIELDS};
use crate::atlas::model::Rect;

/// What is selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    Nothing,
    /// Only blanks, which nobody sees.
    Blanks,
    /// The words as the question shows them.
    Text(String),
    All,
}

/// What had the cursor on the screen that the question is about.
#[derive(Clone, Debug, PartialEq)]
pub struct Spot {
    pub pid: i32,
    pub role: String,
    pub frame: Option<Rect>,
}

/// What reads the text with the cursor, where that is still the one of the screen. `None`: it is not, or it cannot be
/// read, or not in time.
pub type SelectionReader = Box<dyn FnMut(&Spot) -> Option<Selection> + Send>;

impl Spot {
    /// Whether what has the cursor now can be the same: another field may have it by now. A place that is not known
    /// says nothing.
    fn is<E>(&self, f: &Focused<E>) -> bool {
        let near = |a: f64, b: f64| (a - b).abs() <= 1.0;
        let same =
            |a: Rect, b: Rect| near(a.x, b.x) && near(a.y, b.y) && near(a.w, b.w) && near(a.h, b.h);
        self.role == f.role && self.frame.zip(f.frame).is_none_or(|(a, b)| same(a, b))
    }
}

/// Whether a text of the app `pid` may be read at all: not while a password is typed, wherever that is, and not of
/// this app's own window, where what is typed to Atlas is nobody's text to work on.
pub fn may_read(pid: i32, own_pid: i32, secure_input: bool) -> bool {
    !secure_input && pid != own_pid
}

/// The element with the cursor. Places and lengths are in UTF-16 units.
pub struct Focused<E> {
    pub el: E,
    pub role: String,
    pub frame: Option<Rect>,
    pub secure: bool,
    pub at: usize,
    pub len: usize,
    /// The length of the whole text, where the app tells it.
    pub total: Option<usize>,
}

/// An app's text; `None` is a read that failed or was not over at `until`.
pub trait TextSource {
    type El;
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn focused(&self, pid: i32, until: Instant) -> Option<Focused<Self::El>>;
    fn selected(&self, el: &Self::El, until: Instant) -> Option<String>;
    fn part(&self, el: &Self::El, at: usize, len: usize, until: Instant) -> Option<String>;
    /// `None` also for one that is longer than `WHOLE`.
    fn whole(&self, el: &Self::El, until: Instant) -> Option<String>;
}

/// An app that needs longer than this has no line: the question can do without.
pub const MOST: Duration = Duration::from_millis(50);

/// The question shows so many characters of the words, as of a field's value.
const SEEN: usize = 40;
/// No longer piece than this is asked for at once: a document may have a million characters.
const PART: usize = 400;
/// Only where an app tells neither lengths nor pieces its whole text is taken, or all that is selected. What is longer
/// than this is given up: to go through it takes time after the app's answer, which no limit of a message counts.
pub const WHOLE: usize = 10_000;

/// Several lines are one, cleaned as a name is.
fn cleaned(text: &str) -> String {
    clean(&on_one_line(text))
}

/// What is selected in the text with the cursor, read until `until`.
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
        // It may be all the text: that was not to be found out in time.
        None if src.now() >= until => None,
        _ => Some(Selection::Text(cut(&words, SEEN))),
    }
}

/// The selected words, cleaned; of many at least as many as the question shows.
fn words<S: TextSource>(src: &S, f: &Focused<S::El>, until: Instant) -> Option<String> {
    if f.len > PART {
        let begins = src.part(&f.el, f.at, PART, until).map(|t| cleaned(&t));
        // The last sign may be half of one.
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

/// Whether nothing can be seen of the text beside what is selected. `None`: the app does not tell.
fn is_all<S: TextSource>(src: &S, f: &Focused<S::El>, until: Instant) -> Option<bool> {
    let end = f.at.checked_add(f.len)?;
    let blank = |at, len| match len {
        0 => Some(true),
        _ => Some(cleaned(&src.part(&f.el, at, len, until)?).is_empty()),
    };
    // Some apps give a place that is not in the length they tell.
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

/// The whole text: what is before the selection, the selection and what is behind it.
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

/// Whether the question of these lettered controls has the line: a row, a file or a cell that is marked is what a
/// command acts on, unless the cursor is in an editor.
pub(super) fn may_be_told(lettered: &[Shown]) -> bool {
    let editor = |c: &Shown| c.focused && c.control.role == "AXTextArea";
    let marked =
        |c: &Shown| c.says_selected() && !["AXTextArea", "AXTab"].contains(&c.control.role);
    lettered.iter().any(editor) || !lettered.iter().any(marked)
}

impl Selection {
    /// The line; "": there is none.
    pub fn line(&self) -> String {
        match self {
            Selection::Nothing => "Selected: nothing".to_string(),
            Selection::Blanks => String::new(),
            Selection::Text(words) => format!("Selected: \"{words}\""),
            Selection::All => "Selected: all the text".to_string(),
        }
    }

    /// The line for everyone but the model.
    pub fn line_without_words(&self) -> String {
        match self {
            Selection::Text(_) => Selection::Text("\u{2026}".to_string()).line(),
            _ => self.line(),
        }
    }

    /// What there is, for the log.
    pub fn kind(&self) -> &'static str {
        match self {
            Selection::Nothing => "nothing",
            Selection::Blanks => "blanks",
            Selection::Text(_) => "text",
            Selection::All => "all",
        }
    }
}
