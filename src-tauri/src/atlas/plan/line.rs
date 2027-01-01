//! The planner's line grammar: one command per line, parsed incrementally as
//! the model's text streams in. Pure: no I/O, no clock. `line_tests.rs` is the spec.
//!
//! ```text
//! line    = [WS] command [WS ["#" *ANY]] LF        blank lines, `# ...` lines and ``` fences are skipped
//!           (a command that only speaks, draws or opens may have a period, a quote, a fence, `// ...` or
//!           `(...)` behind it; see `Cursor::finished`)
//! command = ("click" | "doubleclick" | "tripleclick" | "rightclick") target [mods] | "focus" ref
//!         | "drag" target target | "hover" target | "set" ref jstr | "replace" ref jstr | "type" [ref] jstr | ("key"|"press") combo ["x" 1*2DIGIT]
//!         | "hold" (combo | target) [1*4DIGIT ["ms"]] | "release" [combo | "mouse"]
//!         | "scroll" [ref] dir [amount] [ref | num num] | "menu" jstr *(">" jstr) | "open" name | "spotlight" jstr
//!         | "open_url" url
//!         | "wait" 1*4DIGIT ["ms"] | "remember" jstr
//!         | "point" target [jstr] | "answer" jstr [target] | "circle" region | "box" region
//!         | "arrow" num num num num | "label" num num jstr | "clear"
//!         | "note" num num num num jstr ["size" num] | "draw" 2*(num num)
//!         | "move" mark num num | "resize" mark num num ["size" num] | "edit" mark jstr | "delete" mark
//!         | "style" mark 1*style      (circle, box, arrow, label, note and draw may end in *style too, any order)
//!         | "screenshot" ["screen" | "window" | region]   (saved to the Desktop and the clipboard)
//!         | "when" cond ["within" seconds] ":" steps ["else" ":" steps]   (`plan/line/when.rs`)
//!         | "then" "click" jstr       (for the next screen, with every line after it)
//!         | "ask" jstr | "say" jstr | "done" [jstr] | "fail" jstr
//! target  = ref / num num            (a numbered element, or SCREENSHOT PIXELS)
//! region  = ref / num num num num    (x y w h in screenshot pixels)
//! ref     = "@" 1*4DIGIT / "[" 1*4DIGIT "]"
//! num     = 1*5DIGIT ["." 1*3DIGIT]
//! mark    = "k" 1*6DIGIT
//! style   = a word of `INK_COLORS`, `INK_ALIGNS` or `INK_VALIGNS`, one of each at most
//! dir     = up|down|left|right       amount = 1..=20 pages; a point without an amount needs a number over 20
//! mods    = mod *("+" mod)       held during the click
//! name    = jstr / the rest of the line      url = jstr / one word, http or https only
//!           (`hold` without a time: until `release`; `hold 5` is the key, `hold 50 60` a point)
//! combo   = *(mod "+") key        mod = cmd|ctrl|alt|shift (also command, control, opt, option), key from `COMBO_KEYS`
//! jstr    = a JSON string, at most 2000 bytes decoded
//! ```
//!
//! The planner sees a screenshot, so the grammar has pixel targets, `point`/`answer`
//! and the ink verbs (`circle`, `box`, `arrow`, `label`, `clear`). Those seven never touch the OS
//! (`Cmd::is_overlay`): they draw. `answer` ends the turn like `done`.
//!
//! How lines that are not plain commands are handled:
//! - Verbs are case-insensitive (`Click @3` clicks). A line whose first word is no verb in any case is
//!   prose (`LineError::Prose`: ignored, never blocks a `done`) when it ends in `. ! ? :` or has 3+ words
//!   and starts with a capital, and carries no `@N` / `[N]` ref and no JSON string; else an `UnknownVerb`.
//!   A line starting with `<` is markup: bare tags are prose too, but tags around a command word, a ref or
//!   a string (outside the tags), or a ref inside a tag, are an `UnknownVerb` (a meant action never ran).
//!   A leading list marker (`- `, `* `, `1. `, `1) `) is dropped before the line is parsed. The prompt and the parser list the same verbs (`VERBS`, pinned by a test).
//! - A line is judged when its LF arrives, never earlier, so the result does not depend on how the
//!   bytes were chunked (including a chunk boundary inside a multibyte character). `finish` judges
//!   the unterminated tail.
//! - A line over `MAX_LINE` bytes (CR before the LF not counted) is `TooLong`; its bytes are dropped
//!   and parsing resumes at the next LF. A line that is not UTF-8 is `NotUtf8`.
//! - `done`, `fail`, `ask`, `answer` and `ignore` (but see `LineParser::going_on`) end the turn: nothing after them is parsed, now or in later `feed`s.
//! - At most `MAX_ACTIONS` action lines (`Cmd::is_action`) per turn; every further one is `BatchCap`.
//!   Invalid lines do not count. `wait`, `say` and the overlay verbs are not actions.
//! - A parsed ref only says the planner wrote `@N`; whether `N` exists in the snapshot is the
//!   caller's business. Pixel numbers are not converted here: the port maps them with the `Shot`.
//! - The verb echoed in `UnknownVerb` is cut at 40 characters and has control and bidi characters
//!   written as `\uXXXX`: it goes back to the model as feedback and must not add a line.

use serde_json::de::Deserializer;

mod when;
pub use when::{Do, When, Who};

use crate::atlas::action::{Hold, KeyCombo, Mods, MouseButton, Release};
use crate::atlas::runtime::{InkAlign, InkColor, InkValign};

/// A line longer than this many bytes is `TooLong`.
pub const MAX_LINE: usize = 4096;
/// Action lines per turn.
pub const MAX_ACTIONS: usize = 12;
/// A decoded `jstr` is at most this many bytes.
pub const MAX_STRING: usize = 2000;
/// The longest `wait`.
pub const MAX_WAIT_MS: u16 = 5000;
/// The shortest and longest `hold` with a time. A program that looks at the keys once per picture (every 17 ms at 60 Hz,
/// every 33 ms at 30) can miss a shorter one.
pub const MIN_HOLD_MS: u16 = 50;
pub const MAX_HOLD_MS: u16 = 5000;
/// The most pages of a `scroll`, and presses of a `key combo xN`.
pub const MAX_PAGES: u8 = 20;
pub const MAX_KEY_TIMES: u8 = 20;
/// Longest `menu` path.
const MAX_MENU_DEPTH: usize = 8;
/// Longest unknown verb echoed back.
const VERB_ECHO: usize = 40;
/// How much of a refused line is kept (`LineParser::refused`), in characters.
const REFUSED_CLIP: usize = 200;
/// Longest app name or URL.
const MAX_NAME: usize = 200;
/// Pixel coordinates are at most this (a screenshot is never larger than 1456 px).
const MAX_COORD: f64 = 99_999.0;

/// Every verb of the grammar, in the order the prompt lists them.
pub const VERBS: [&str; 44] = [
    "click",
    "doubleclick",
    "tripleclick",
    "rightclick",
    "drag",
    "hover",
    "focus",
    "set",
    "replace",
    "type",
    "select",
    "key",
    "press",
    "hold",
    "release",
    "scroll",
    "menu",
    "open",
    "open_url",
    "spotlight",
    "wait",
    "remember",
    "point",
    "answer",
    "circle",
    "box",
    "arrow",
    "label",
    "clear",
    "screenshot",
    "ask",
    "say",
    "done",
    "fail",
    "note",
    "draw",
    "move",
    "resize",
    "edit",
    "style",
    "delete",
    "ignore",
    "then",
    "when",
];

/// Points of one `draw` line, and the text size of a note (points).
pub const MAX_DRAW_POINTS: usize = 32;
pub const NOTE_SIZE: std::ops::RangeInclusive<u8> = 8..=120;

/// The style words. A color that was not named is the accent; the first of the other lists is the default.
pub const INK_COLORS: [(&str, InkColor); 8] = [
    ("blue", InkColor::Blue),
    ("red", InkColor::Red),
    ("green", InkColor::Green),
    ("yellow", InkColor::Yellow),
    ("orange", InkColor::Orange),
    ("pink", InkColor::Pink),
    ("purple", InkColor::Purple),
    ("white", InkColor::White),
];
pub const INK_ALIGNS: [(&str, InkAlign); 3] = [
    ("left", InkAlign::Left),
    ("center", InkAlign::Center),
    ("right", InkAlign::Right),
];
pub const INK_VALIGNS: [(&str, InkValign); 3] = [
    ("top", InkValign::Top),
    ("middle", InkValign::Middle),
    ("bottom", InkValign::Bottom),
];

/// What the style words of a line say; `None`: not named.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub color: Option<InkColor>,
    /// Where the text of a note is in its box.
    pub align: Option<InkAlign>,
    pub valign: Option<InkValign>,
}

impl Style {
    /// Takes one word in. `false`: no style word, or its kind was named before.
    fn add(&mut self, word: &str) -> bool {
        fn named<T: Copy>(list: &[(&str, T)], word: &str) -> Option<T> {
            let hit = list.iter().find(|(w, _)| w.eq_ignore_ascii_case(word));
            hit.map(|(_, v)| *v)
        }
        if let Some(c) = named(&INK_COLORS, word) {
            self.color.replace(c).is_none()
        } else if let Some(a) = named(&INK_ALIGNS, word) {
            self.align.replace(a).is_none()
        } else if let Some(v) = named(&INK_VALIGNS, word) {
            self.valign.replace(v).is_none()
        } else {
            false
        }
    }

    /// Whether it says where a text is in its box, which only a note has.
    pub fn aligns(&self) -> bool {
        self.align.is_some() || self.valign.is_some()
    }

    /// `self` with what `new` names changed; a default place is `None` again.
    pub fn changed_by(self, new: Style) -> Style {
        Style {
            color: new.color.or(self.color),
            align: new.align.or(self.align).filter(|a| *a != INK_ALIGNS[0].1),
            valign: new
                .valign
                .or(self.valign)
                .filter(|v| *v != INK_VALIGNS[0].1),
        }
    }

    /// Its words, as a line may have them.
    pub fn words(&self) -> Vec<&'static str> {
        fn word<T: PartialEq>(list: &[(&'static str, T)], v: Option<T>) -> Option<&'static str> {
            let v = v?;
            list.iter().find(|(_, x)| *x == v).map(|(w, _)| *w)
        }
        [
            word(&INK_COLORS, self.color),
            word(&INK_ALIGNS, self.align),
            word(&INK_VALIGNS, self.valign),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

/// Key names a combo may end in; each has a `actuate::key_code`.
pub const COMBO_KEYS: [&str; 88] = [
    "a",
    "b",
    "c",
    "d",
    "e",
    "f",
    "g",
    "h",
    "i",
    "j",
    "k",
    "l",
    "m",
    "n",
    "o",
    "p",
    "q",
    "r",
    "s",
    "t",
    "u",
    "v",
    "w",
    "x",
    "y",
    "z",
    "0",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
    "enter",
    "tab",
    "esc",
    "space",
    "backspace",
    "delete",
    "up",
    "down",
    "left",
    "right",
    "home",
    "end",
    "pageup",
    "pagedown",
    "return",
    "forwarddelete",
    "escape",
    "f1",
    "f2",
    "f3",
    "f4",
    "f5",
    "f6",
    "f7",
    "f8",
    "f9",
    "f10",
    "f11",
    "f12",
    ",",
    ".",
    "/",
    ";",
    "'",
    "\\",
    "`",
    "[",
    "]",
    "-",
    "=",
    "comma",
    "period",
    "slash",
    "semicolon",
    "quote",
    "backslash",
    "grave",
    "backtick",
    "minus",
    "equal",
    "leftbracket",
    "rightbracket",
];

/// `@N` or `[N]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ref(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

/// Where a `point` or `answer` goes: a numbered element, or a pixel of the screenshot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Ref(Ref),
    Px(f64, f64),
}

/// What a `screenshot` takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShotArea {
    /// The whole display the target app is on (`screenshot`, `screenshot screen`).
    Screen,
    /// The window being driven, alone (`screenshot window`): not the whole display the planner's picture
    /// shows.
    Window,
    Region(Region),
}

/// What a `circle` or `box` goes around: a numbered element, or a pixel rectangle `x y w h`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Region {
    Ref(Ref),
    Px { x: f64, y: f64, w: f64, h: f64 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    Click(Ref),
    RightClick(Ref),
    DoubleClick(Ref),
    Focus(Ref),
    /// `click X Y`, `doubleclick X Y`, `rightclick X Y`: screenshot pixels.
    ClickPx {
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
    },
    /// A click with modifiers held, every triple click, and `hold @N [ms]`, `hold X Y [ms]`.
    ClickWith {
        target: Target,
        button: MouseButton,
        count: u8,
        mods: Mods,
    },
    Drag {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    /// `drag` with a numbered element at one end or both.
    DragTo {
        from: Target,
        to: Target,
    },
    /// `hover @N`, `hover X Y`: the real pointer rests on the element or pixel, nothing is clicked.
    Hover(Target),
    Set(Ref, String),
    /// `replace @N "text"`: clear the field and type new text (works where `set` is refused).
    Replace(Ref, String),
    Type(Option<Ref>, String),
    /// `select [@N] "words"`: these words of a text, by their place in it; a `type` after it goes over them.
    Select(Option<Ref>, String),
    /// `key combo`, and `hold combo [ms]`.
    Key(KeyCombo),
    /// `key combo xN`: the same key N times (2 to `MAX_KEY_TIMES`).
    KeyTimes(KeyCombo, u8),
    Release(Release),
    Scroll {
        target: Option<Ref>,
        dir: Dir,
        pages: u8,
    },
    /// `scroll dir [pages] X Y`: what is under that pixel (a list beside the page, a sideways gallery).
    ScrollPx {
        x: f64,
        y: f64,
        dir: Dir,
        pages: u8,
    },
    Menu(Vec<String>),
    Open(String),
    /// `spotlight "query"`: open anything by name through Spotlight (global keys, not aimed at an app).
    Spotlight(String),
    OpenUrl(String),
    Wait(u16),
    /// `remember "fact"`: shown in every later turn of the task (a value read on a screen left behind).
    Remember(String),
    /// Overlay only: the cursor goes there, nothing is clicked.
    Point {
        target: Target,
        label: Option<String>,
    },
    /// Overlay only: the answer written on screen near the target; ends the turn.
    Answer {
        text: String,
        at: Option<Target>,
    },
    Circle(Region),
    Box(Region),
    Arrow {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    Label {
        x: f64,
        y: f64,
        text: String,
    },
    Clear,
    /// `note X Y W H "text" [size N]`: a text box that stays on screen until cleared or deleted.
    Note {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        text: String,
        size: Option<u8>,
    },
    /// `draw X1 Y1 X2 Y2 ...`: a freehand line through 2 to `MAX_DRAW_POINTS` points; stays like a note.
    Draw(Vec<(f64, f64)>),
    /// `move kN X Y`, `resize kN W H [size N]`, `edit kN "text"`, `delete kN`: change one mark already drawn.
    Move {
        id: u32,
        x: f64,
        y: f64,
    },
    Resize {
        id: u32,
        w: f64,
        h: f64,
        size: Option<u8>,
    },
    Edit {
        id: u32,
        text: String,
    },
    Delete(u32),
    /// `style kN WORDS`: new color or alignment of a mark already drawn; what is not named stays.
    Style {
        id: u32,
        style: Style,
    },
    /// A drawing command (`circle`, `box`, `arrow`, `label`, `note`, `draw`) with style words behind it.
    Styled(Box<Cmd>, Style),
    /// Saves a picture of the screen, the window or a region to the Desktop and the clipboard.
    Screenshot(ShotArea),
    Ask(String),
    Say(String),
    Done(Option<String>),
    Fail(String),
    /// `then click "name"`: on the screen the commands before it lead to, click the control of that name.
    /// It and the lines after it wait for that screen (`TurnCtx::queued`).
    Then(String),
    /// Steps for the moment when a control shows something.
    When(Box<When>),
    /// The words were not meant for Atlas (said to someone else): end quietly, do nothing.
    Ignore,
}

impl Cmd {
    /// A line that acts on the desktop; the ones that count for `MAX_ACTIONS`.
    pub fn is_action(&self) -> bool {
        matches!(
            self,
            Cmd::Click(_)
                | Cmd::RightClick(_)
                | Cmd::DoubleClick(_)
                | Cmd::Focus(_)
                | Cmd::ClickPx { .. }
                | Cmd::ClickWith { .. }
                | Cmd::Drag { .. }
                | Cmd::DragTo { .. }
                | Cmd::Hover(_)
                | Cmd::Set(..)
                | Cmd::Replace(..)
                | Cmd::Type(..)
                | Cmd::Select(..)
                | Cmd::Key(_)
                | Cmd::KeyTimes(..)
                | Cmd::Release(_)
                | Cmd::Scroll { .. }
                | Cmd::ScrollPx { .. }
                | Cmd::Menu(_)
                | Cmd::Open(_)
                | Cmd::Spotlight(_)
                | Cmd::OpenUrl(_)
                | Cmd::Screenshot(_)
                | Cmd::Then(_)
                | Cmd::When(_)
        )
    }

    /// True for a line that can be written for a screen nobody has seen yet: it names no numbered element
    /// and no pixel of the present one.
    pub fn fits_any_screen(&self) -> bool {
        matches!(
            self,
            Cmd::Then(_)
                | Cmd::Type(None, _)
                | Cmd::Select(None, _)
                | Cmd::Key(_)
                | Cmd::KeyTimes(..)
                | Cmd::Release(_)
                | Cmd::Scroll { target: None, .. }
                | Cmd::Menu(_)
                | Cmd::Open(_)
                | Cmd::Spotlight(_)
                | Cmd::OpenUrl(_)
                | Cmd::Wait(_)
                | Cmd::Say(_)
                | Cmd::Done(_)
        )
    }

    /// Draws on the overlay and nothing else: no OS effect on any app.
    pub fn is_overlay(&self) -> bool {
        matches!(
            self,
            Cmd::Point { .. }
                | Cmd::Answer { .. }
                | Cmd::Circle(_)
                | Cmd::Box(_)
                | Cmd::Arrow { .. }
                | Cmd::Label { .. }
                | Cmd::Clear
                | Cmd::Note { .. }
                | Cmd::Draw(_)
                | Cmd::Move { .. }
                | Cmd::Resize { .. }
                | Cmd::Edit { .. }
                | Cmd::Delete(_)
                | Cmd::Style { .. }
                | Cmd::Styled(..)
        )
    }

    /// `done`, `fail`, `ask` and `answer` end the turn.
    pub fn ends_turn(&self) -> bool {
        matches!(
            self,
            Cmd::Done(_) | Cmd::Fail(_) | Cmd::Ask(_) | Cmd::Answer { .. } | Cmd::Ignore
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineError {
    TooLong,
    NotUtf8,
    UnknownVerb(String),
    BadRef,
    BadString,
    BadCombo,
    BadDirection,
    BadAmount,
    /// A coordinate that is not a plain non-negative number.
    BadNumber,
    /// Not an http or https URL.
    BadUrl,
    WaitTooLong,
    HoldLength,
    BadWhen,
    /// An argument the verb needs is not there.
    Missing,
    /// Something follows a complete command.
    Trailing,
    BatchCap,
    /// More points than one `draw` line takes.
    TooMany,
    /// A sentence the model wrote instead of a command (first word is no verb in any case). Ignored: the
    /// next turn hears about it, but it does not stop a `done`.
    Prose,
}

impl LineError {
    /// One line for the planner's next turn ("line 3 invalid: ...").
    pub fn describe(&self) -> String {
        match self {
            LineError::TooLong => format!("line over {MAX_LINE} bytes"),
            LineError::NotUtf8 => "not valid UTF-8".to_string(),
            LineError::UnknownVerb(v) => format!("unknown verb \"{v}\""),
            LineError::BadRef => "bad ref (write @N or [N] with N from the tree)".to_string(),
            LineError::BadString => {
                format!("bad string (a JSON string of at most {MAX_STRING} bytes)")
            }
            LineError::BadCombo => "bad key combo (like cmd+shift+t)".to_string(),
            LineError::BadDirection => "bad direction (up, down, left or right)".to_string(),
            LineError::BadNumber => "bad number (screenshot pixels, like 412 or 412.5)".to_string(),
            LineError::BadUrl => "bad url (http or https only)".to_string(),
            LineError::BadAmount => "bad amount".to_string(),
            LineError::WaitTooLong => format!("wait is at most {MAX_WAIT_MS}ms"),
            LineError::HoldLength => format!("a hold is {MIN_HOLD_MS} to {MAX_HOLD_MS}ms"),
            LineError::BadWhen => {
                "bad when (like: when @7 <= 5 within 60: click @9; key return else: key esc)"
                    .to_string()
            }
            LineError::Missing => "an argument is missing".to_string(),
            LineError::Trailing => "unexpected text after the command".to_string(),
            LineError::BatchCap => format!("more than {MAX_ACTIONS} actions in one turn"),
            LineError::TooMany => format!("at most {MAX_DRAW_POINTS} points in one draw line"),
            LineError::Prose => "prose ignored: write commands only".to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Parsed {
    Cmd { line: usize, cmd: Cmd },
    Invalid { line: usize, error: LineError },
}

// ---------------------------------------------------------------------------------------
// One line
// ---------------------------------------------------------------------------------------

fn echo(verb: &str) -> String {
    let mut out = String::new();
    for c in verb.chars().take(VERB_ECHO) {
        let hazard = c.is_control()
            || matches!(c, '\u{85}' | '\u{2028}' | '\u{2029}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
        if hazard {
            out.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// The unparsed rest of a line.
struct Cursor<'a>(&'a str);

impl<'a> Cursor<'a> {
    fn skip_ws(&mut self) {
        self.0 = self.0.trim_start();
    }

    /// Nothing left, or only a `# comment`.
    fn at_end(&mut self) -> bool {
        self.skip_ws();
        self.0.is_empty() || self.0.starts_with('#')
    }

    /// `at_end`, or what is left means nothing: closing punctuation, a stray quote or code fence, a `//`
    /// comment or a remark in brackets. Only for a command that needs no guess and does no harm.
    fn finished(&mut self) -> bool {
        self.at_end() || {
            let rest = self.0.trim_end();
            rest.chars().all(|c| ".,;!\"'`".contains(c))
                || rest.starts_with("//")
                || (rest.starts_with('(') && rest.ends_with(')'))
        }
    }

    fn end(&mut self) -> Result<(), LineError> {
        if self.at_end() {
            Ok(())
        } else {
            Err(LineError::Trailing)
        }
    }

    /// The next whitespace-delimited word.
    fn word(&mut self) -> Option<&'a str> {
        self.skip_ws();
        if self.0.is_empty() {
            return None;
        }
        let end = self.0.find(char::is_whitespace).unwrap_or(self.0.len());
        let (w, rest) = self.0.split_at(end);
        self.0 = rest;
        Some(w)
    }

    fn starts_ref(&mut self) -> bool {
        self.skip_ws();
        self.0.starts_with('@') || self.0.starts_with('[')
    }

    /// `kN`: a mark drawn earlier, as the "--- on screen" list names it.
    fn mark(&mut self) -> Result<u32, LineError> {
        let w = self.word().ok_or(LineError::Missing)?;
        let digits = w.strip_prefix('k').ok_or(LineError::BadRef)?;
        if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(LineError::BadRef);
        }
        digits.parse().map_err(|_| LineError::BadRef)
    }

    /// An optional trailing `size N` (text size in points), also in the brackets of the command list's `[size N]`.
    fn text_size(&mut self) -> Result<Option<u8>, LineError> {
        if self.finished() {
            return Ok(None);
        }
        let rest = self.0.trim();
        if let Some(inner) = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            self.0 = inner;
        }
        if self.word() != Some("size") {
            return Err(LineError::Trailing);
        }
        self.points().map(Some)
    }

    /// The number after `size`.
    fn points(&mut self) -> Result<u8, LineError> {
        let n = self.number()?;
        if n.fract() != 0.0
            || !(f64::from(*NOTE_SIZE.start())..=f64::from(*NOTE_SIZE.end())).contains(&n)
        {
            return Err(LineError::BadAmount);
        }
        Ok(n as u8)
    }

    /// The style words up to the end of the line, any order, also in brackets; for a note (`size` given) its
    /// `size N` may be among them.
    fn styles(&mut self, mut size: Option<&mut Option<u8>>) -> Result<Style, LineError> {
        let mut style = Style::default();
        while !self.finished() {
            let mut words = Cursor(self.0);
            let mut after = None;
            if let Some((inner, rest)) = self.0.strip_prefix('[').and_then(|r| r.split_once(']')) {
                (words, after) = (Cursor(inner), Some(rest));
            }
            loop {
                words.skip_ws();
                let all = words.0;
                let end = all
                    .find(|c: char| !c.is_ascii_alphabetic())
                    .unwrap_or(all.len());
                let word = &all[..end];
                words.0 = &all[end..];
                match size.as_deref_mut() {
                    Some(size) if word == "size" && size.is_none() => {
                        *size = Some(words.points()?);
                    }
                    _ if style.add(word) => {}
                    _ => return Err(LineError::Trailing),
                }
                if after.is_none() || words.at_end() {
                    break;
                }
            }
            self.0 = after.unwrap_or(words.0);
        }
        Ok(style)
    }

    fn reference(&mut self) -> Result<Ref, LineError> {
        let w = self.word().ok_or(LineError::Missing)?;
        let digits = if let Some(d) = w.strip_prefix('@') {
            d
        } else if let Some(d) = w.strip_prefix('[').and_then(|d| d.strip_suffix(']')) {
            d
        } else {
            return Err(LineError::BadRef);
        };
        if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(LineError::BadRef);
        }
        digits.parse().map(Ref).map_err(|_| LineError::BadRef)
    }

    /// A screenshot-pixel number: digits with an optional short fraction.
    fn number(&mut self) -> Result<f64, LineError> {
        let w = self.word().ok_or(LineError::Missing)?;
        let (int, frac) = w.split_once('.').map_or((w, None), |(i, f)| (i, Some(f)));
        let digits = |d: &str, max: usize| {
            !d.is_empty() && d.len() <= max && d.bytes().all(|b| b.is_ascii_digit())
        };
        if !digits(int, 5) || frac.is_some_and(|f| !digits(f, 3)) {
            return Err(LineError::BadNumber);
        }
        w.parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n <= MAX_COORD)
            .ok_or(LineError::BadNumber)
    }

    /// A ref, or two numbers.
    fn target(&mut self) -> Result<Target, LineError> {
        if self.starts_ref() {
            return Ok(Target::Ref(self.reference()?));
        }
        Ok(Target::Px(self.number()?, self.number()?))
    }

    /// A target, also in the brackets of the command list's `[@N | X Y]`: the planner copies them at times.
    fn answer_at(&mut self) -> Result<Target, LineError> {
        let rest = self.0.trim();
        let Some(inner) = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']')) else {
            return self.target();
        };
        let words: Vec<&str> = inner
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|w| !w.is_empty())
            .collect();
        let at = match words[..] {
            [r] if r.starts_with('@') => Target::Ref(Cursor(r).reference()?),
            [x, y] => Target::Px(Cursor(x).number()?, Cursor(y).number()?),
            _ => return self.target(),
        };
        self.0 = "";
        Ok(at)
    }

    /// A ref, or four numbers `x y w h`.
    fn region(&mut self) -> Result<Region, LineError> {
        if self.starts_ref() {
            return Ok(Region::Ref(self.reference()?));
        }
        Ok(Region::Px {
            x: self.number()?,
            y: self.number()?,
            w: self.number()?,
            h: self.number()?,
        })
    }

    /// What follows the thing to hold: nothing (until `release`), or how many milliseconds.
    fn hold(&mut self) -> Result<Hold, LineError> {
        if self.at_end() {
            return Ok(Hold::Open);
        }
        let w = self.word().unwrap_or("");
        let digits = w.strip_suffix("ms").unwrap_or(w);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(LineError::HoldLength);
        }
        let ms = digits.parse().map_err(|_| LineError::HoldLength)?;
        if !(MIN_HOLD_MS..=MAX_HOLD_MS).contains(&ms) {
            return Err(LineError::HoldLength);
        }
        Ok(Hold::For(ms))
    }

    /// A JSON string, or the rest of the line as it is (an app name may be written bare).
    fn name(&mut self) -> Result<String, LineError> {
        self.skip_ws();
        if self.0.is_empty() || self.0.starts_with('#') {
            return Err(LineError::Missing);
        }
        if self.0.starts_with('"') {
            return self.string();
        }
        let name = self.0.trim().to_string();
        self.0 = "";
        if name.chars().count() > MAX_NAME {
            return Err(LineError::BadString);
        }
        Ok(name)
    }

    /// A JSON string, or one bare word.
    fn url(&mut self) -> Result<String, LineError> {
        self.skip_ws();
        let u = if self.0.starts_with('"') {
            self.string()?
        } else {
            self.word().ok_or(LineError::Missing)?.to_string()
        };
        let lower = u.to_ascii_lowercase();
        let ok = (lower.starts_with("http://") || lower.starts_with("https://"))
            && u.len() <= MAX_STRING
            && !u.chars().any(|c| c.is_control() || c.is_whitespace());
        if ok {
            Ok(u)
        } else {
            Err(LineError::BadUrl)
        }
    }

    fn string(&mut self) -> Result<String, LineError> {
        self.skip_ws();
        if self.0.is_empty() {
            return Err(LineError::Missing);
        }
        if !self.0.starts_with('"') {
            return Err(LineError::BadString);
        }
        let mut stream = Deserializer::from_str(self.0).into_iter::<String>();
        let value = match stream.next() {
            Some(Ok(s)) => s,
            _ => return Err(LineError::BadString),
        };
        if value.len() > MAX_STRING {
            return Err(LineError::BadString);
        }
        self.0 = &self.0[stream.byte_offset()..];
        Ok(value)
    }
}

fn combo(word: &str) -> Result<KeyCombo, LineError> {
    let lower = word.to_ascii_lowercase();
    let mut parts: Vec<&str> = lower.split('+').collect();
    let key = parts.pop().unwrap_or("");
    if !COMBO_KEYS.contains(&key) {
        return Err(LineError::BadCombo);
    }
    let mut k = KeyCombo {
        key: key.to_string(),
        ..KeyCombo::default()
    };
    let m = mods(&parts).ok_or(LineError::BadCombo)?;
    (k.cmd, k.shift, k.opt, k.ctrl) = (m.cmd, m.shift, m.opt, m.ctrl);
    Ok(k)
}

/// Modifier names, each at most once.
fn mods(parts: &[&str]) -> Option<Mods> {
    let mut mods = Mods::default();
    for m in parts {
        let flag = match *m {
            "cmd" | "command" => &mut mods.cmd,
            "ctrl" | "control" => &mut mods.ctrl,
            "alt" | "opt" | "option" => &mut mods.opt,
            "shift" => &mut mods.shift,
            _ => return None,
        };
        if *flag {
            return None;
        }
        *flag = true;
    }
    Some(mods)
}

/// A line whose first word is no verb in any case. It is prose (ignored) only when it carries no `@N` /
/// `[N]` ref and no JSON string (those are a command gone wrong, and ignoring it would let a `done`
/// through over a command that never ran) and it reads like a sentence: it ends in `. ! ? :`, or has 3+
/// words and starts with a capital. Anything else is a mistyped command (`tap @1`, `tap the button`),
/// a real rejection.
fn unknown_verb_or_prose(line: &str, first: &str) -> LineError {
    // Tool-call markup the model wrote as text: bare tags (`<invoke name="bash">`, `</invoke>`, `</br>`)
    // carry no command and are ignored like prose. Tags around a command (`<p>key right</p>`,
    // `<x>type "hi"</x>`) or naming an element (`<click @3>`) hide a meant action that never ran: a real
    // rejection, so a `done` after it is refused. Attribute quotes inside a tag are no JSON string.
    if line.trim_start().starts_with('<') {
        let (outside, inside) = split_tags(line);
        let meant = outside
            .split_whitespace()
            .next()
            .is_some_and(|w| VERBS.contains(&w.to_ascii_lowercase().as_str()))
            || has_ref_or_string(&outside)
            || has_ref_or_string(&inside.replace('"', ""));
        return if meant {
            LineError::UnknownVerb(echo(first))
        } else {
            LineError::Prose
        };
    }
    let sentence = line.ends_with(['.', '!', '?', ':'])
        || (line.split_whitespace().count() >= 3 && line.starts_with(char::is_uppercase));
    if sentence && !has_ref_or_string(line) {
        LineError::Prose
    } else {
        LineError::UnknownVerb(echo(first))
    }
}

/// The text of `line` outside its `<...>` tags, and the text inside them. An unclosed `<` runs to the end.
fn split_tags(line: &str) -> (String, String) {
    let (mut outside, mut inside) = (String::new(), String::new());
    let mut in_tag = false;
    for c in line.chars() {
        match c {
            '<' if !in_tag => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                outside.push(' ');
            }
            _ if in_tag => inside.push(c),
            _ => outside.push(c),
        }
    }
    (outside, inside)
}

/// Does the line hold an `@N` or `[N]` ref or a JSON string?
fn has_ref_or_string(line: &str) -> bool {
    if line.contains('"') {
        return true;
    }
    let b = line.as_bytes();
    (0..b.len()).any(|i| match b[i] {
        b'@' => b.get(i + 1).is_some_and(u8::is_ascii_digit),
        b'[' => {
            let digits = b[i + 1..].iter().take_while(|d| d.is_ascii_digit()).count();
            digits > 0 && b.get(i + 1 + digits) == Some(&b']')
        }
        _ => false,
    })
}

/// `line` without a leading list marker: `- `, `* `, `1. ` or `1) ` (the caller trimmed it).
fn strip_list_marker(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
        return rest.trim_start();
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=3).contains(&digits) {
        if let Some(rest) = line[digits..]
            .strip_prefix(". ")
            .or_else(|| line[digits..].strip_prefix(") "))
        {
            return rest.trim_start();
        }
    }
    line
}

/// A line as text. `Ok(None)`: blank, a comment or a fence.
pub fn parse_line(line: &str) -> Result<Option<Cmd>, LineError> {
    // A model sometimes writes a command as a list item (`- click @4`, `1. click @4`): the marker is dropped.
    let line = strip_list_marker(line.trim());
    let mut c = Cursor(line);
    if c.0.is_empty() || c.0.starts_with('#') {
        return Ok(None);
    }
    if let Some(info) = c.0.strip_prefix("```") {
        if info.chars().all(|ch| ch.is_ascii_alphanumeric()) {
            return Ok(None);
        }
    }
    let written = c.word().ok_or(LineError::Missing)?;
    // Verbs are case-insensitive: a model that capitalises the first word of a line still means the command.
    let lower = written.to_ascii_lowercase();
    // `done.` is the command; "Done. The word is bold now." is a sentence about it.
    let is_done =
        lower.trim_end_matches(['.', '!', '`']) == "done" && (c.finished() || c.0.starts_with('"'));
    let verb = if is_done { "done" } else { &lower };
    // "Style is everything.", "Hold on, it loads." and "Release notes are open." are prose.
    let prose = |e| match unknown_verb_or_prose(line, written) {
        LineError::Prose => LineError::Prose,
        _ => e,
    };
    // The style words behind a drawing command.
    let mut style = Style::default();
    let mut cmd = match verb {
        "click" | "doubleclick" | "tripleclick" | "rightclick" => {
            let (button, count) = match verb {
                "click" => (MouseButton::Left, 1),
                "doubleclick" => (MouseButton::Left, 2),
                "tripleclick" => (MouseButton::Left, 3),
                _ => (MouseButton::Right, 1),
            };
            let target = c.target()?;
            let held = if c.at_end() {
                Mods::default()
            } else {
                let w = c.word().unwrap_or("").to_ascii_lowercase();
                mods(&w.split('+').collect::<Vec<_>>()).ok_or(LineError::Trailing)?
            };
            match target {
                _ if held != Mods::default() || count == 3 => Cmd::ClickWith {
                    target,
                    button,
                    count,
                    mods: held,
                },
                Target::Px(x, y) => Cmd::ClickPx {
                    x,
                    y,
                    button,
                    count,
                },
                Target::Ref(r) => match verb {
                    "click" => Cmd::Click(r),
                    "doubleclick" => Cmd::DoubleClick(r),
                    _ => Cmd::RightClick(r),
                },
            }
        }
        "drag" => match (c.target()?, c.target()?) {
            (Target::Px(x1, y1), Target::Px(x2, y2)) => Cmd::Drag { x1, y1, x2, y2 },
            (from, to) => Cmd::DragTo { from, to },
        },
        "focus" => Cmd::Focus(c.reference()?),
        "set" => {
            let r = c.reference()?;
            Cmd::Set(r, c.string()?)
        }
        "replace" => {
            let r = c.reference()?;
            Cmd::Replace(r, c.string()?)
        }
        "type" => {
            let r = if c.starts_ref() {
                Some(c.reference()?)
            } else {
                None
            };
            Cmd::Type(r, c.string()?)
        }
        "select" => {
            let r = if c.starts_ref() {
                Some(c.reference()?)
            } else {
                None
            };
            let words = c.string()?;
            if words.is_empty() {
                return Err(LineError::Missing);
            }
            Cmd::Select(r, words)
        }
        "key" | "press" => {
            let k = combo(c.word().ok_or(LineError::Missing)?)?;
            if c.at_end() {
                Cmd::Key(k)
            } else {
                let w = c.word().unwrap_or("");
                let n = w.strip_prefix(['x', 'X']).ok_or(LineError::Trailing)?;
                match n.parse::<u8>() {
                    Ok(1) => Cmd::Key(k),
                    Ok(n) if (2..=MAX_KEY_TIMES).contains(&n) => Cmd::KeyTimes(k, n),
                    _ => return Err(LineError::BadAmount),
                }
            }
        }
        "hold" => {
            c.skip_ws();
            // A single digit is its key (as a pixel it would be the very edge of the screen), and so is a bracket.
            let at_a_place = matches!(
                c.0.as_bytes(),
                [b'@', ..] | [b'[' | b'0'..=b'9', b'0'..=b'9', ..]
            );
            if at_a_place {
                let target = c.target()?;
                let mods = Mods {
                    hold: c.hold()?,
                    ..Mods::default()
                };
                Cmd::ClickWith {
                    target,
                    button: MouseButton::Left,
                    count: 1,
                    mods,
                }
            } else {
                let k = combo(c.word().ok_or(LineError::Missing)?).map_err(prose)?;
                Cmd::Key(KeyCombo {
                    hold: c.hold()?,
                    ..k
                })
            }
        }
        "release" => Cmd::Release(if c.at_end() {
            Release::All
        } else {
            let w = c.word().unwrap_or("");
            if w.eq_ignore_ascii_case("mouse") {
                Release::Mouse
            } else {
                Release::Key(combo(w).map_err(prose)?.key)
            }
        }),
        "scroll" => {
            // `scroll [@N] dir [pages]`, `scroll dir [pages] [@N]` and `scroll dir [pages] X Y`.
            let mut target = if c.starts_ref() {
                Some(c.reference()?)
            } else {
                None
            };
            let dir = match c.word().ok_or(LineError::Missing)? {
                "up" => Dir::Up,
                "down" => Dir::Down,
                "left" => Dir::Left,
                "right" => Dir::Right,
                _ => return Err(LineError::BadDirection),
            };
            let mut numbers: Vec<f64> = Vec::new();
            while !c.at_end() {
                if c.starts_ref() {
                    if target.is_some() {
                        return Err(LineError::Trailing);
                    }
                    target = Some(c.reference()?);
                    continue;
                }
                numbers.push(c.number().map_err(|_| LineError::BadAmount)?);
            }
            let max = f64::from(MAX_PAGES);
            let pages = |n: f64| {
                if n.fract() == 0.0 && (1.0..=max).contains(&n) {
                    Ok(n as u8)
                } else {
                    Err(LineError::BadAmount)
                }
            };
            match (target, numbers.as_slice()) {
                (_, []) => Cmd::Scroll {
                    target,
                    dir,
                    pages: 1,
                },
                (_, [n]) => Cmd::Scroll {
                    target,
                    dir,
                    pages: pages(*n)?,
                },
                // Two small numbers are more likely two amounts than a pixel in the very corner.
                (None, [x, y]) if *x > max || *y > max => Cmd::ScrollPx {
                    x: *x,
                    y: *y,
                    dir,
                    pages: 1,
                },
                (None, [n, x, y]) => Cmd::ScrollPx {
                    x: *x,
                    y: *y,
                    dir,
                    pages: pages(*n)?,
                },
                _ => return Err(LineError::BadAmount),
            }
        }
        "menu" => {
            let mut path = vec![c.string()?];
            loop {
                c.skip_ws();
                if !c.0.starts_with('>') {
                    break;
                }
                c.0 = &c.0[1..];
                path.push(c.string()?);
                if path.len() > MAX_MENU_DEPTH {
                    return Err(LineError::BadString);
                }
            }
            Cmd::Menu(path)
        }
        "open" => Cmd::Open(c.name()?),
        "spotlight" => Cmd::Spotlight(c.string()?),
        "open_url" => Cmd::OpenUrl(c.url()?),
        "wait" => {
            let w = c.word().ok_or(LineError::Missing)?;
            let digits = w.strip_suffix("ms").unwrap_or(w);
            if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(LineError::BadAmount);
            }
            let ms: u16 = digits.parse().map_err(|_| LineError::BadAmount)?;
            if ms > MAX_WAIT_MS {
                return Err(LineError::WaitTooLong);
            }
            Cmd::Wait(ms)
        }
        "remember" => Cmd::Remember(c.string()?),
        "hover" => Cmd::Hover(c.target()?),
        "point" => {
            let target = c.target()?;
            let label = if c.at_end() { None } else { Some(c.string()?) };
            Cmd::Point { target, label }
        }
        "answer" => {
            let text = c.string()?;
            let at = if c.finished() {
                None
            } else {
                Some(c.answer_at()?)
            };
            Cmd::Answer { text, at }
        }
        "circle" => Cmd::Circle(c.region()?),
        "box" => Cmd::Box(c.region()?),
        "arrow" => Cmd::Arrow {
            x1: c.number()?,
            y1: c.number()?,
            x2: c.number()?,
            y2: c.number()?,
        },
        "label" => {
            let (x, y) = (c.number()?, c.number()?);
            Cmd::Label {
                x,
                y,
                text: c.string()?,
            }
        }
        "clear" => Cmd::Clear,
        "note" => {
            let (x, y, w, h) = (c.number()?, c.number()?, c.number()?, c.number()?);
            let text = c.string()?;
            // The bare number is clear too: nothing else can follow a note's text.
            let mut size = None;
            let mut bare = Cursor(c.0);
            if let Some(Ok(n)) = bare.word().map(str::parse::<u8>) {
                if NOTE_SIZE.contains(&n) {
                    (c.0, size) = (bare.0, Some(n));
                }
            }
            style = c.styles(Some(&mut size))?;
            Cmd::Note {
                x,
                y,
                w,
                h,
                text,
                size,
            }
        }
        "draw" => {
            let mut points = Vec::new();
            while !c.at_end() {
                // A word behind a whole line is about its style.
                let word =
                    c.0.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '[');
                if word && points.len() >= 2 {
                    break;
                }
                if points.len() == MAX_DRAW_POINTS {
                    return Err(LineError::TooMany);
                }
                let x = c.number()?;
                points.push((x, c.number()?));
            }
            if points.len() < 2 {
                return Err(LineError::Missing);
            }
            Cmd::Draw(points)
        }
        "move" => Cmd::Move {
            id: c.mark()?,
            x: c.number()?,
            y: c.number()?,
        },
        "resize" => {
            let id = c.mark()?;
            let (w, h) = (c.number()?, c.number()?);
            Cmd::Resize {
                id,
                w,
                h,
                size: c.text_size()?,
            }
        }
        "edit" => Cmd::Edit {
            id: c.mark()?,
            text: c.string()?,
        },
        "style" => {
            let id = c.mark().map_err(prose)?;
            let style = c.styles(None)?;
            if style == Style::default() {
                return Err(LineError::Missing);
            }
            Cmd::Style { id, style }
        }
        "delete" => Cmd::Delete(c.mark()?),
        "screenshot" => {
            if c.at_end() {
                Cmd::Screenshot(ShotArea::Screen)
            } else if c.starts_ref() || c.0.trim_start().starts_with(|ch: char| ch.is_ascii_digit())
            {
                Cmd::Screenshot(ShotArea::Region(c.region()?))
            } else {
                match c.word() {
                    Some("screen") => Cmd::Screenshot(ShotArea::Screen),
                    Some("window") => Cmd::Screenshot(ShotArea::Window),
                    Some(w) => return Err(LineError::UnknownVerb(echo(w))),
                    None => return Err(LineError::Missing),
                }
            }
        }
        "ask" => Cmd::Ask(c.string()?),
        "say" => Cmd::Say(c.string()?),
        "done" => Cmd::Done(if c.finished() {
            None
        } else {
            Some(c.string()?)
        }),
        "fail" => Cmd::Fail(c.string()?),
        "ignore" => Cmd::Ignore,
        // "When the page is there, I click it." is prose.
        "when" => Cmd::When(Box::new(when::parse(&mut c).map_err(prose)?)),
        // Only `then click "name"` is this command: "Then I click it." is prose and "then click @4" a mistake,
        // as for any other word.
        "then" => {
            if c.word().map(str::to_ascii_lowercase).as_deref() != Some("click") {
                return Err(unknown_verb_or_prose(line, written));
            }
            c.skip_ws();
            if !c.0.starts_with('"') {
                return Err(unknown_verb_or_prose(line, written));
            }
            let what = c.string()?;
            if what.trim().is_empty() {
                return Err(LineError::Missing);
            }
            if what.chars().count() > MAX_NAME {
                return Err(LineError::BadString);
            }
            Cmd::Then(what)
        }
        _ => return Err(unknown_verb_or_prose(line, written)),
    };
    if matches!(
        cmd,
        Cmd::Circle(_) | Cmd::Box(_) | Cmd::Arrow { .. } | Cmd::Label { .. } | Cmd::Draw(_)
    ) {
        style = c.styles(None)?;
    }
    if style != Style::default() {
        cmd = Cmd::Styled(Box::new(cmd), style);
    }
    // Never for a command that clicks, types, presses, sends or deletes: there the rest may change what was meant.
    let forgiving = matches!(cmd, Cmd::Open(_) | Cmd::Spotlight(_))
        || !(cmd.is_action() || matches!(cmd, Cmd::Delete(_)));
    if !(forgiving && c.finished()) {
        c.end()?;
    }
    Ok(Some(cmd))
}

// ---------------------------------------------------------------------------------------
// The stream
// ---------------------------------------------------------------------------------------

/// A refused line for the log, which gets none of the user's words: what stands in quotes and every word
/// that is not the grammar's own is `…`, every digit `0`.
pub fn shape(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let len = if c == '"' {
            let mut escaped = false;
            let end = rest[1..].find(|c| {
                let closes = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                closes
            });
            out.push_str(if end.is_some() { "\"…\"" } else { "\"…" });
            end.map_or(rest.len(), |at| at + 2)
        } else if word(c) {
            let end = rest.find(|c| !word(c)).unwrap_or(rest.len());
            let w = &rest[..end];
            if w.bytes().all(|b| b.is_ascii_digit()) {
                out.push_str(&"0".repeat(end));
            } else if VERBS.contains(&w) || w == "size" || Style::default().add(w) {
                out.push_str(w);
            } else {
                out.push('…');
            }
            end
        } else {
            out.push(if c.is_ascii() { c } else { '…' });
            c.len_utf8()
        };
        rest = &rest[len..];
    }
    out
}

/// Incremental parser for one planner turn. Use a new one per turn.
#[derive(Debug, Default)]
pub struct LineParser {
    /// The current line, kept only up to `MAX_LINE + 1` bytes: enough to tell "too long" apart.
    buf: Vec<u8>,
    /// Bytes of the current line seen so far (CR included).
    len: usize,
    line_no: usize,
    actions: usize,
    ended: bool,
    /// `going_on`.
    goes_on: bool,
    /// The lines `parse_line` refused: their number and text.
    refused: Vec<(usize, String)>,
}

impl LineParser {
    pub fn new() -> LineParser {
        LineParser::default()
    }

    /// For a turn that was told words said meanwhile: `ignore` is about those, and the lines after it about the task.
    pub fn going_on() -> LineParser {
        LineParser {
            goes_on: true,
            ..LineParser::default()
        }
    }

    /// The text of line `line` when `parse_line` refused it, cut to `REFUSED_CLIP` characters.
    pub fn refused(&self, line: usize) -> Option<&str> {
        let kept = self.refused.iter().find(|(n, _)| *n == line);
        kept.map(|(_, text)| text.as_str())
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Parsed> {
        let mut out = Vec::new();
        for &b in bytes {
            if self.ended {
                break;
            }
            if b == b'\n' {
                self.line_no += 1;
                self.judge(&mut out);
            } else {
                self.len += 1;
                if self.buf.len() <= MAX_LINE {
                    self.buf.push(b);
                }
            }
        }
        out
    }

    /// The text is over: judge the unterminated last line. Idempotent.
    pub fn finish(&mut self) -> Vec<Parsed> {
        let mut out = Vec::new();
        if !self.ended && self.len > 0 {
            self.line_no += 1;
            self.judge(&mut out);
        }
        out
    }

    fn judge(&mut self, out: &mut Vec<Parsed>) {
        let line = self.line_no;
        let mut len = self.len;
        let mut bytes = std::mem::take(&mut self.buf);
        self.len = 0;
        // `bytes` is the whole line unless it was cut at MAX_LINE + 1 (then it is too long anyway), so
        // a CR before the LF is only looked for in a line that was kept whole.
        if len == bytes.len() && bytes.last() == Some(&b'\r') {
            bytes.pop();
            len -= 1;
        }
        if len > MAX_LINE {
            out.push(Parsed::Invalid {
                line,
                error: LineError::TooLong,
            });
            return;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            out.push(Parsed::Invalid {
                line,
                error: LineError::NotUtf8,
            });
            return;
        };
        match parse_line(text) {
            Ok(None) => {}
            Err(error) => {
                let text = text.trim().chars().take(REFUSED_CLIP).collect();
                self.refused.push((line, text));
                out.push(Parsed::Invalid { line, error });
            }
            Ok(Some(cmd)) => {
                if cmd.is_action() {
                    if self.actions >= MAX_ACTIONS {
                        out.push(Parsed::Invalid {
                            line,
                            error: LineError::BatchCap,
                        });
                        return;
                    }
                    self.actions += 1;
                }
                if cmd.ends_turn() && !(self.goes_on && cmd == Cmd::Ignore) {
                    self.ended = true;
                }
                out.push(Parsed::Cmd { line, cmd });
            }
        }
    }
}
