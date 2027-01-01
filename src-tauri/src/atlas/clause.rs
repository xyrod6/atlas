//! The clauses of a spoken sentence: "show me the Dock settings, then open the calculator" is two requests. Fixed
//! rules over the words, no model; `runtime/clauses.rs` acts on them while the user is still speaking.
//!
//! - `first`: a clause ends where a joiner ("and", "then", "after that") or a comma or full stop is followed by a word
//!   that begins a command (`BEGINS`). Never in quotes, nor after a verb of writing or saying (`says_words`), nor after a
//!   word that nothing ends with ("open and close"). A plain "and" or comma does not end what is searched for, nor a
//!   "where I can ..." when a deed follows, which may belong to it ("where I can make it smaller and move it").
//! - `harmless`: it begins like a request to open, go to, show, look up or scroll (`leads`), no word of it takes
//!   something back, sets, writes or does anything else, and nothing is joined to it ("and ...", ", ...", "to ..."):
//!   whatever that is, it may be a deed. In doubt it is not harmless.
//! - `rest`: what a later text of the same sentence says after the clauses that were taken from an earlier one. Another
//!   model may have written it, so only the words that say something have to match, and not to the letter (`alike`).

use super::condition::waits;
use super::resolver::{
    joined_verb_at, parse_utterance, strip_address, verb_at, Control, Intent, Word, NOT_YET,
};
use super::safety::is_risky_label;

/// Words a command begins with. Not the ones that are as often names of things ("book", "like", "order"), nor those
/// that cannot be undone: a sentence with "and delete it" stays whole and waits.
const BEGINS: [&str; 74] = [
    "open",
    "launch",
    "start",
    "switch",
    "go",
    "take",
    "bring",
    "get",
    "show",
    "look",
    "find",
    "search",
    "google",
    "scroll",
    "zoom",
    "visit",
    "browse",
    "navigate",
    "jump",
    "let",
    "play",
    "pause",
    "write",
    "type",
    "say",
    "tell",
    "ask",
    "note",
    "draft",
    "compose",
    "dictate",
    "reply",
    "answer",
    "read",
    "make",
    "create",
    "add",
    "put",
    "insert",
    "set",
    "turn",
    "enable",
    "disable",
    "move",
    "drag",
    "change",
    "rename",
    "replace",
    "edit",
    "copy",
    "paste",
    "save",
    "circle",
    "mark",
    "highlight",
    "underline",
    "draw",
    "point",
    "click",
    "press",
    "tap",
    "select",
    "choose",
    "pick",
    "close",
    "hide",
    "minimize",
    "resize",
    "sort",
    "check",
    "count",
    "explain",
    "describe",
    "summarize",
];

/// Said right after the name of an app these begin the next command also without a joiner: the model that writes while
/// the user speaks leaves out most commas ("Open Chrome go to Wikipedia").
const GLUED: [[&str; 2]; 6] = [
    ["go", "to"],
    ["show", "me"],
    ["take", "me"],
    ["look", "up"],
    ["look", "for"],
    ["search", "for"],
];

/// What follows is somebody's words, wherever they stand.
const WRITES: [&str; 11] = [
    "write", "type", "dictate", "compose", "draft", "say", "says", "saying", "called", "named",
    "titled",
];
/// The same at the beginning of a clause; elsewhere they are things ("show me my mail").
const TELLS: [&str; 8] = [
    "note", "tell", "mail", "email", "message", "text", "ask", "reply",
];
/// What the model hears for "write" while the user speaks ("Right down milk and eggs"), where a clause may begin.
const HEARD_FOR_WRITE: [&str; 3] = ["right", "ride", "rot"];

/// Words that say nothing about what is asked for, and that two models hear differently.
const SMALL: [&str; 56] = [
    "a", "an", "the", "my", "your", "our", "this", "that", "these", "those", "it", "i", "we",
    "you", "me", "us", "to", "of", "in", "on", "at", "for", "from", "with", "by", "into", "is",
    "are", "be", "can", "could", "would", "will", "please", "um", "uh", "uhh", "er", "hmm", "just",
    "kindly", "hey", "now", "so", "okay", "ok", "well", "alright", "and", "then", "after", "also",
    "where", "way", "mind", "possible",
];

/// No request ends with one of these: the user is not done.
const GOES_ON: [&str; 45] = [
    "a", "an", "the", "my", "your", "our", "of", "in", "on", "at", "for", "from", "with", "by",
    "into", "to", "is", "are", "be", "can", "could", "would", "will", "i", "we", "you", "and",
    "then", "or", "but", "so", "because", "if", "when", "where", "which", "what", "how", "who",
    "whose", "than", "as", "about", "like", "please",
];

/// Besides `NOT_YET` and the risky words: conditions, and what would be done or set.
const WAITS: [&str; 51] = [
    "if",
    "when",
    "before",
    "after",
    "but",
    "then",
    "or",
    "block",
    "dial",
    "unsubscribe",
    "logout",
    "signout",
    "mode",
    "theme",
    "language",
    "account",
    "record",
    "recording",
    "download",
    "install",
    "update",
    "upload",
    "share",
    "print",
    "eject",
    "format",
    "sleep",
    "lock",
    "mute",
    "unmute",
    "tell",
    "say",
    "call",
    "archive",
    "accept",
    "decline",
    "approve",
    "reject",
    "confirm",
    "join",
    "leave",
    "invite",
    "subscribe",
    "login",
    "logoff",
    "signin",
    "signup",
    "so",
    "while",
    "until",
    "unless",
];

/// What stands between the verb of a request to go somewhere and its "to".
const ON_THE_WAY: [&str; 15] = [
    "me", "us", "back", "forward", "over", "up", "down", "there", "home", "all", "the", "way",
    "left", "right", "straight",
];

/// Days and months: one is never another one misheard.
const DATES: [&str; 19] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

const NUMBERS: [&str; 30] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
    "twenty",
    "thirty",
    "forty",
    "fifty",
    "sixty",
    "seventy",
    "eighty",
    "ninety",
    "hundred",
    "thousand",
];

/// The clause that `text` begins with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clause<'a> {
    /// Without the joiner before or after it.
    pub text: &'a str,
    /// The word that begins the next one; `None`: it goes to the end of the text.
    pub next: Option<&'a str>,
    /// That word is the last one heard, so it may still grow ("show" to "shower").
    pub may_grow: bool,
}

/// What is said after the clauses that were taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rest {
    /// Nothing more.
    End,
    /// "stop", "wait", "no". `joined`: after an "and" or a "then", so more words may give it another meaning.
    Stop { joined: bool },
    /// More to do, from this byte of the text on.
    At(usize),
    /// The words do not say where the taken ones end.
    Unclear,
}

/// The words of a text and where they are in it.
struct Words<'a> {
    text: &'a str,
    at: Vec<usize>,
    w: Vec<Word>,
}

impl<'a> Words<'a> {
    fn of(text: &'a str) -> Words<'a> {
        let base = text.as_ptr() as usize;
        let raw: Vec<&str> = text.split_whitespace().collect();
        Words {
            text,
            at: raw.iter().map(|r| r.as_ptr() as usize - base).collect(),
            w: raw.iter().map(|r| Word::new(r)).collect(),
        }
    }

    fn low(&self, i: usize) -> &str {
        self.w.get(i).map_or("", |w| w.lower.as_str())
    }

    fn is(&self, i: usize, of: &[&str]) -> bool {
        of.contains(&self.low(i))
    }

    fn slice(&self, from: usize, to: usize) -> &'a str {
        if from >= to {
            return "";
        }
        &self.text[self.at[from]..self.at[to - 1] + self.w[to - 1].raw.len()]
    }

    /// The word ends with a comma, or (`stop`) with the end of a sentence.
    fn ends(&self, i: usize, stop: bool) -> bool {
        let marks: &[char] = if stop { &['.', '!', '?', ';'] } else { &[','] };
        let raw = self.w[i].raw.trim_end_matches(['"', '”', '\'', ')']);
        raw.ends_with(marks)
    }

    /// After the fillers and polite openings from `i` on.
    fn verb(&self, i: usize) -> usize {
        let i = i.min(self.w.len());
        i + verb_at(&self.w[i..])
    }

    /// Something ended before the word `i`.
    fn after_a_joint(&self, i: usize) -> bool {
        self.is(i - 1, &["and", "then"]) || self.ends(i - 1, true) || self.ends(i - 1, false)
    }
}

/// A clause from the word `from` on, before `to`, holds words that are to be written, said or named, or an open quote.
fn says_words(w: &Words, from: usize, to: usize) -> bool {
    let quotes = |c: char| matches!(c, '"' | '“' | '”');
    let marks: usize = (from..to).map(|i| w.w[i].raw.matches(quotes).count()).sum();
    // "the type", "my draft" are things.
    let thing = |i: usize| i > from && w.is(i - 1, &["a", "an", "the", "my", "your", "this"]);
    marks % 2 == 1
        || w.is(from, &TELLS)
        || (from..to).any(|i| {
            (w.is(i, &WRITES) && !thing(i))
                || (w.is(i, &HEARD_FOR_WRITE) && (i == from || w.after_a_joint(i)))
        })
}

/// A request to get somewhere or to see something begins at `i`.
fn leads(w: &Words, i: usize) -> bool {
    let next = |of: &[&str]| w.is(i + 1, of);
    match w.low(i) {
        "open" | "launch" | "show" | "find" | "search" | "google" | "scroll" | "zoom" | "visit"
        | "browse" | "navigate" => true,
        "go" => next(&[
            "to", "back", "forward", "into", "home", "up", "down", "over",
        ]),
        "bring" if next(&["up"]) => true,
        // Not "take me off the list", "get me out of this meeting".
        "take" | "get" | "bring" => {
            let there = w.is(i + 2, &["to", "back", "there"]);
            next(&["me", "us"]) && (there || (w.low(i + 2) == "the" && w.low(i + 3) == "way"))
        }
        "look" => next(&["up", "for", "at", "in", "into", "inside"]),
        "switch" | "jump" => next(&["to"]),
        "let" => next(&["me", "us"]) && w.is(i + 2, &["see"]),
        _ => false,
    }
}

/// A request can end before `to`: it has said what it is about.
fn is_whole(w: &Words, from: usize, to: usize) -> bool {
    let Some(last) = to.checked_sub(1).filter(|l| *l > from) else {
        return false;
    };
    if w.is(last, &BEGINS) {
        return false;
    }
    if w.is(from, &["scroll", "zoom", "go"]) {
        return !w.is(last, &["to", "into", "the", "a", "and", "my"]);
    }
    let pointed = ["it", "this", "that", "these", "those", "them"];
    let empty = ["up", "at", "inside", "see", "down"];
    !w.is(last, &GOES_ON)
        && (from + 1..to).any(|i| w.is(i, &pointed) || !(w.is(i, &SMALL) || w.is(i, &empty)))
}

/// The next clause when the one from `from` on ends before the word `i`: where it begins, after its joiner.
fn begins_at(w: &Words, from: usize, i: usize) -> Option<usize> {
    let (stop, comma) = (w.ends(i - 1, true), w.ends(i - 1, false));
    let (mut j, mut and, mut then) = (i, false, false);
    loop {
        match w.low(j) {
            "and" => and = true,
            "then" => then = true,
            "after" if w.low(j + 1) == "that" => {
                then = true;
                j += 1;
            }
            "also" if and || then || stop || comma => {}
            _ => break,
        }
        j += 1;
    }
    let app = w.is(from, &["open", "launch"]) || (w.low(from) == "switch" && i > from + 2);
    let glued = app
        && GLUED
            .iter()
            .any(|g| w.low(i) == g[0] && w.low(i + 1) == g[1]);
    if !(and || then || stop || comma || glued) || !is_whole(w, from, i) {
        return None;
    }
    let next = w.verb(j);
    if !w.is(next, &BEGINS) {
        return None;
    }
    if then || stop {
        return Some(next);
    }
    let query = w.is(from, &["search", "google", "find"])
        || (w.low(from) == "look" && w.is(from + 1, &["up", "for"]));
    let within = (from..i).any(|k| w.is(k, &["where", "how", "which", "what", "who", "way"]));
    let may = match (query, within) {
        (true, _) => comma && leads(w, next),
        (_, true) => leads(w, next),
        _ => true,
    };
    may.then_some(next)
}

/// Every clause: its first word after the fillers, and the word after its last.
fn clauses(w: &Words) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut from = w.verb(0);
    let mut i = from + 1;
    while i < w.w.len() && !says_words(w, from, i) {
        match begins_at(w, from, i) {
            Some(next) => {
                out.push((from, i));
                from = next;
                i = next + 1;
            }
            None => i += 1,
        }
    }
    if from < w.w.len() {
        out.push((from, w.w.len()));
    }
    out
}

/// The first clause of `text`, which has no spoken address.
pub fn first(text: &str) -> Clause<'_> {
    let w = Words::of(text);
    let all = clauses(&w);
    let to = all.first().map_or(w.w.len(), |c| c.1);
    let next = all.get(1).map(|c| c.0);
    Clause {
        text: w.slice(0, to).trim_end_matches([',', ';']),
        next: next.map(|at| w.slice(at, at + 1)),
        may_grow: next.is_some_and(|at| at + 1 == w.w.len()),
    }
}

/// Whether a clause may be all that is said: it does not end in the middle of something.
pub fn is_complete(clause: &str) -> bool {
    let w = Words::of(clause);
    is_whole(&w, w.verb(0), w.w.len())
}

/// Whether a clause only opens, finds or shows something, or goes somewhere.
pub fn harmless(clause: &str) -> bool {
    let w = Words::of(clause);
    let (from, n) = (w.verb(0), w.w.len());
    let has = |of: &[&str]| (from..n).any(|i| w.is(i, of));
    if !leads(&w, from)
        || !is_whole(&w, from, n)
        || says_words(&w, from, n)
        || has(&NOT_YET)
        || has(&WAITS)
        || waits(clause)
        || is_risky_label(clause)
    {
        return false;
    }
    let sets = match w.low(from) {
        // "open a new document" makes one.
        "open" | "launch" => has(&["new"]) || w.is(from + 1, &["a", "an", "another"]),
        "switch" => has(&[
            "on", "off", "dark", "light", "keyboard", "input", "network", "user",
        ]),
        _ => false,
    };
    // A second action. After an "and" or a comma any word may be one ("and email Anna"), and so may what follows a "to"
    // that is not the lead's own ("go to Settings to ..."). In "where I can ..." a verb says what is looked for.
    let asked = (from..n)
        .find(|&i| w.is(i, &["where", "how", "way", "which"]))
        .unwrap_or(n);
    let way = (from + 1..n)
        .find(|&i| !w.is(i, &ON_THE_WAY))
        .filter(|&i| w.low(i) == "to");
    let more = (from + 1..n).any(|i| {
        let article = w.is(i - 1, &["a", "an", "the", "my", "your", "this"]);
        let verb = i > from + 1 && w.is(i, &BEGINS) && !article && !leads(&w, i);
        w.after_a_joint(i) || (i < asked && (verb || (w.low(i) == "to" && Some(i) != way)))
    });
    !sets && !more && !(from..n).any(|i| signs(&w, i))
}

fn edits(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let changed = diagonal + usize::from(x != *y);
            diagonal = row[j + 1];
            row[j + 1] = changed.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row[b.len()]
}

/// How a number that is said in `words` is written: "twenty twenty seven" is 2027, "two thousand twenty seven" too.
fn written(words: &str) -> [String; 2] {
    let (mut row, mut whole, mut part) = (Vec::<usize>::new(), 0, 0);
    for word in words.split(' ') {
        let at = NUMBERS.iter().position(|n| *n == word).unwrap_or(0);
        let n = match at {
            0..=20 => at,
            28 => 100,
            29 => 1_000,
            tens => (tens - 18) * 10,
        };
        match n {
            100 => part = part.max(1) * 100,
            1_000 => (whole, part) = (whole + part.max(1) * 1_000, 0),
            _ => part += n,
        }
        match row.last_mut() {
            Some(last) if (1..10).contains(&n) && *last >= 20 && *last % 10 == 0 => *last += n,
            _ => row.push(n),
        }
    }
    let row = row.iter().map(usize::to_string).collect();
    [row, (whole + part).to_string()]
}

/// A word that says something.
#[derive(Clone, Debug)]
struct Told {
    word: String,
    /// It is written like a name, within a clause.
    name: bool,
    /// The place after it.
    end: usize,
}

/// Two spellings of one spoken word: an ending more ("docks", "Dock"), or another letter in a long one. A number may
/// be written in words. `loosely`: half of the letters may be others ("sign", "sine"). What stands for another day,
/// name or number is another word, however alike.
fn alike(x: &Told, y: &Told, loosely: bool) -> bool {
    let (a, b) = (x.word.as_str(), y.word.as_str());
    if a == b {
        return true;
    }
    let digits = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_ascii_digit());
    let spoken = |w: &str| w.split(' ').all(|n| NUMBERS.contains(&n));
    if spoken(a) || spoken(b) || a.chars().chain(b.chars()).any(char::is_numeric) {
        return (digits(a) && spoken(b) && written(b).contains(&a.to_string()))
            || (digits(b) && spoken(a) && written(a).contains(&b.to_string()));
    }
    if DATES.contains(&a) || DATES.contains(&b) {
        return false;
    }
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    let ending = long.strip_prefix(short);
    if short.len() > 2 && ending.is_some_and(|e| ["s", "es", "d", "ed", "ing"].contains(&e)) {
        return true;
    }
    let (few, many) = (short.chars().count(), long.chars().count());
    if x.name || y.name || few < 4 || a.chars().next() != b.chars().next() {
        return false;
    }
    let off = edits(a, b);
    (off == 1 && few >= 5) || (loosely && off <= many / 2)
}

/// The words that say something; spoken numbers in a row are one word.
fn telling(w: &Words) -> Vec<Told> {
    let mut out: Vec<Told> = Vec::new();
    for i in 0..w.w.len() {
        let word = w.low(i);
        if word.is_empty() || w.is(i, &SMALL) {
            continue;
        }
        let number = |s: &str| s.split(' ').all(|n| NUMBERS.contains(&n));
        match out.last_mut() {
            Some(last) if last.end == i && number(&last.word) && number(word) => {
                last.word = format!("{} {word}", last.word);
                last.end = i + 1;
            }
            _ => out.push(Told {
                word: word.to_string(),
                name: i > 0 && !w.ends(i - 1, true) && w.w[i].raw.starts_with(char::is_uppercase),
                end: i + 1,
            }),
        }
    }
    out
}

/// The word of `w` after the last one that the taken clauses account for.
fn after_taken(taken: &[&str], w: &Words) -> Option<usize> {
    let heard = telling(w);
    let mut j = 0;
    for clause in taken {
        let told = telling(&Words::of(clause));
        // Of enough words one may have been heard as another that sounds like it.
        let mut spare = told.len() / 4;
        let mut i = 0;
        while i < told.len() {
            let (said, now) = (&told[i], heard.get(j)?);
            // One word may be written as two: "wall paper".
            let split = heard
                .get(j + 1)
                .is_some_and(|n| format!("{}{}", now.word, n.word) == said.word);
            let merged = told
                .get(i + 1)
                .is_some_and(|n| format!("{}{}", said.word, n.word) == now.word);
            if !alike(said, now, false) {
                if merged {
                    i += 1;
                } else if split {
                    j += 1;
                } else if spare > 0 && alike(said, now, true) {
                    spare -= 1;
                } else {
                    return None;
                }
            }
            (i, j) = (i + 1, j + 1);
        }
    }
    Some(j.checked_sub(1).map_or(0, |last| heard[last].end))
}

fn is_stop(text: &str, no: bool) -> bool {
    match parse_utterance(text) {
        Some(Intent::Control(Control::Stop | Control::Wait)) => true,
        Some(Intent::Control(Control::No)) => no,
        _ => false,
    }
}

/// What `text` says after the clauses `taken`; none of them has a spoken address.
pub fn rest(taken: &[&str], text: &str) -> Rest {
    let w = Words::of(text);
    let n = w.w.len();
    // "..., stop." ends everything, whatever came before it.
    let last = (1..n)
        .rev()
        .find(|&i| w.ends(i - 1, true) || w.ends(i - 1, false));
    if last.is_some_and(|i| !w.is(i, &["and", "then"]) && is_stop(w.slice(i, n), false)) {
        return Rest::Stop { joined: false };
    }
    let Some(after) = after_taken(taken, &w) else {
        return Rest::Unclear;
    };
    if after < n && is_stop(w.slice(after, n), true) {
        let joined = w.is(after, &["and", "then"]);
        return Rest::Stop { joined };
    }
    let small = |to: usize| (after..to).all(|i| w.low(i).is_empty() || w.is(i, &SMALL));
    match clauses(&w).iter().find(|c| c.0 >= after) {
        // Nothing that says anything was between the two.
        Some(&(at, _)) if small(at) => Rest::At(w.at[at]),
        None if small(n) => Rest::End,
        _ => Rest::Unclear,
    }
}

/// The request in `text` when it says by itself what to do, without what joins it to the one before it: "make it pink"
/// of "and then make it pink". Not "the blue one", "add 3" or what is to be written: those need the words before them.
pub fn request_by_itself(text: &str) -> Option<&str> {
    let w = Words::of(strip_address(text));
    let (from, n) = (joined_verb_at(&w.w), w.w.len());
    let number = |i: usize| w.is(i, &NUMBERS) || w.low(i).starts_with(|c: char| c.is_ascii_digit());
    let whole = from + 1 < n && w.is(from, &BEGINS) && !number(from + 1);
    (whole && !says_words(&w, from, from + 1)).then(|| w.slice(from, n))
}

/// Whether the text goes on after the sentence before it: "then ...", "and ...".
pub fn goes_on(text: &str) -> bool {
    Words::of(strip_address(text)).is(0, &["and", "then"])
}

/// Besides `DEEDS`: what gives something up, starts something that cannot be stopped or answers for the user, and to go
/// into or out of an account in one word.
const GIVES_UP: [&str; 26] = [
    "discard",
    "uninstall",
    "wipe",
    "update",
    "upgrade",
    "restart",
    "restore",
    "revert",
    "checkout",
    "reserve",
    "donate",
    "approve",
    "reject",
    "decline",
    "leave",
    "disconnect",
    "deactivate",
    "format",
    "eject",
    "forget",
    "login",
    "logoff",
    "logout",
    "signin",
    "signout",
    "signup",
];

/// Whether the request, or what is called `text`, does something that cannot be taken back, or goes into or out of an
/// account.
pub fn is_a_deed(text: &str) -> bool {
    let w = Words::of(text);
    let two = |i: usize| {
        let (first, second) = (w.low(i), w.low(i + 1));
        signs(&w, i) || [("shut", "down"), ("check", "out")].contains(&(first, second))
    };
    is_risky_label(text) || (0..w.w.len()).any(|i| w.is(i, &DEEDS) || w.is(i, &GIVES_UP) || two(i))
}

/// "sign in", "log out".
fn signs(w: &Words, i: usize) -> bool {
    w.is(i, &["sign", "log"]) && w.is(i + 1, &["in", "out", "off", "on", "up", "into"])
}

/// Requests that begin with these are no clause to cut at, but can be taken back.
const DEEDS: [&str; 20] = [
    "delete", "remove", "send", "buy", "order", "pay", "book", "quit", "empty", "erase", "archive",
    "install", "download", "upload", "submit", "post", "share", "print", "call", "tidy",
];

/// A "stop" after one of these is a thing ("bus stop", "the next stop") or part of what is said ("do not stop").
const FINISHED_BY_STOP: [&str; 60] = [
    "word",
    "button",
    "sign",
    "bus",
    "truck",
    "tram",
    "train",
    "metro",
    "tube",
    "subway",
    "railway",
    "coach",
    "taxi",
    "ferry",
    "shuttle",
    "transit",
    "pit",
    "rest",
    "tour",
    "food",
    "coffee",
    "lunch",
    "toilet",
    "tab",
    "door",
    "full",
    "hard",
    "dead",
    "emergency",
    "kill",
    "non",
    "f",
    "next",
    "last",
    "first",
    "second",
    "third",
    "final",
    "previous",
    "nearest",
    "closest",
    "one",
    "each",
    "every",
    "no",
    "short",
    "they",
    "he",
    "she",
    "not",
    "dont",
    "never",
    "cant",
    "wont",
    "should",
    "must",
    "might",
    "does",
    "did",
    "do",
];

/// Where the words at the end begin that take back what was said before them; `true`: they are a "never mind".
fn stop_at_the_end(w: &Words) -> Option<(usize, bool)> {
    let n = w.w.len();
    let two = |of: &[&str]| n > 1 && w.is(n - 1, of);
    let (mut at, mind) = if two(&["mind"]) && w.is(n - 2, &["never"]) {
        (n - 2, true)
    } else if two(&["it", "that"]) && w.is(n - 2, &["stop", "cancel"]) {
        (n - 2, false)
    } else if n > 0 && w.is(n - 1, &["stop", "cancel", "nevermind"]) {
        (n - 1, w.low(n - 1) == "nevermind")
    } else {
        return None;
    };
    while at > 0 && w.is(at - 1, &["no", "wait", "please", "stop", "oh", "actually"]) {
        at -= 1;
    }
    Some((at, mind))
}

/// Whether the last words of a whole sentence take it back: "open the calculator stop". After a comma or a full stop
/// they do, but for words that are to be written. Without one only if the clause before them is a request by itself
/// and "stop" does not finish what it says ("show me the next bus stop", "how do I make it stop").
pub fn taken_back(text: &str) -> bool {
    let w = Words::of(text);
    let n = w.w.len();
    let mark = (1..n)
        .rev()
        .find(|&i| w.ends(i - 1, true) || w.ends(i - 1, false));
    let marked = mark.filter(|&i| !w.is(i, &["and", "then"]) && is_stop(w.slice(i, n), false));
    let Some((at, mind)) = marked.map(|i| (i, false)).or_else(|| stop_at_the_end(&w)) else {
        return false;
    };
    if at == 0 || w.is(at - 1, &["and", "then"]) {
        return false;
    }
    let before = Words::of(w.slice(0, at));
    let Some(&(from, to)) = clauses(&before).last() else {
        return false;
    };
    if says_words(&before, from, to) {
        return false;
    }
    if marked.is_some() || w.ends(at - 1, true) || w.ends(at - 1, false) {
        return true;
    }
    let query = w.is(from, &["search", "google", "find", "play"])
        || (w.low(from) == "look" && w.is(from + 1, &["up", "for"]));
    // "make it stop", "let the music stop".
    let causes = (from..to).any(|i| {
        let what = match to - i {
            2 => w.is(i + 1, &["it", "this", "that", "them", "these", "those"]),
            3 => w.is(i + 1, &["the", "my", "this", "that"]),
            _ => false,
        };
        what && w.is(i, &["make", "makes", "let", "have", "help", "get"])
    });
    (w.is(from, &BEGINS) || w.is(from, &DEEDS))
        && is_whole(&before, from, to)
        && !w.is(at - 1, &FINISHED_BY_STOP)
        // The model writes a name like one.
        && !w.w[at].raw.starts_with(char::is_uppercase)
        && !causes
        && !(query && mind)
}

/// Where what is said after the last stop within `text` begins: "open the calculator" of "..., then open Chess. Stop. Open
/// the calculator." The stop is a sentence of its own, or a plain "stop" or "never mind" that a comma sets apart, or
/// that `taken_back` knows without one, right before the next command. What may be a step of the request, or about a
/// thing in it, is none: "press start, stop", "show me the timer, stop it, then ...", "wait", "when it rings, stop".
pub fn after_a_stop(text: &str) -> Option<usize> {
    let w = Words::of(text);
    (1..w.w.len())
        .rev()
        .find(|&next| ends_a_stop(&w, next))
        .map(|next| match w.verb(joints(&w, next)) {
            // Only fillers and joiners are left out, and not the last word.
            to if to < w.w.len() => w.at[to],
            _ => w.at[next],
        })
}

/// After the "and", "then" and "also" from `i` on.
fn joints(w: &Words, i: usize) -> usize {
    (i..w.w.len())
        .find(|&i| !w.is(i, &["and", "then", "also"]))
        .unwrap_or(i)
}

/// Whether a stop of its own ends before the word `next`.
fn ends_a_stop(w: &Words, next: usize) -> bool {
    let said = w.slice(0, next);
    let Some((at, _)) = stop_at_the_end(&Words::of(said)) else {
        return false;
    };
    let sentence = w.ends(next - 1, true) && (at == 0 || w.ends(at - 1, true));
    // "stop" and "never mind" say it for certain; "stop it" and "cancel" may be about something in the request.
    let plain = w.is(next - 1, &["stop", "mind", "nevermind"]);
    let apart = w.ends(next - 1, true) || w.ends(next - 1, false);
    let command = w.verb(joints(w, next));
    let command = w.is(command, &BEGINS) || w.is(command, &DEEDS);
    if !sentence && !(plain && command && (apart || w.low(next) != "and")) {
        return false;
    }
    if at == 0 {
        return true;
    }
    let before = Words::of(w.slice(0, at));
    let step = clauses(&before).last().is_some_and(|&(from, to)| {
        let pressed = before.is(from, &["press", "click", "tap", "select", "choose", "pick"]);
        let when = ["if", "when", "until", "unless", "while", "before", "once"];
        pressed || (from..to).any(|i| before.is(i, &when))
    });
    (sentence || !step) && taken_back(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All clauses of a text, one after the other, as the runtime takes them.
    fn cut(text: &str) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        while let Rest::At(i) = rest(&out, text) {
            let c = first(&text[i..]);
            out.push(c.text);
            if c.next.is_none() {
                break;
            }
        }
        out
    }

    #[test]
    fn a_sentence_is_cut_where_the_next_command_begins() {
        for (text, want) in [
            (
                "Take me to where I can make the Dock smaller, then show me where I can change the picture on my desktop, and open the calculator.",
                vec![
                    "Take me to where I can make the Dock smaller",
                    "show me where I can change the picture on my desktop",
                    "open the calculator.",
                ],
            ),
            // As the model writes it while the user speaks: no commas.
            (
                "Open Chrome go to Wikipedia and look up hedgehogs.  Then show me the Spanish version of this article",
                vec![
                    "Open Chrome",
                    "go to Wikipedia",
                    "look up hedgehogs.",
                    "show me the Spanish version of this article",
                ],
            ),
            (
                "Open the calculator.  I need the one that has sine and cosine.  Then open font book and show me only the fonts where every letter is equally wide",
                vec![
                    "Open the calculator.  I need the one that has sine and cosine.",
                    "open font book",
                    "show me only the fonts where every letter is equally wide",
                ],
            ),
            (
                "open mail and after that, um, please scroll down",
                vec!["open mail", "scroll down"],
            ),
            (
                "show me the downloads, and also rename the first file",
                vec!["show me the downloads", "rename the first file"],
            ),
        ] {
            assert_eq!(cut(text), want, "{text}");
        }
    }

    #[test]
    fn these_are_one_clause() {
        for text in [
            "buy milk and eggs",
            "show me bread and make-up",
            "Search for salt and pepper.",
            "search for bread and open a bakery",
            "Write down milk and eggs and open questions.",
            "Right down milk and eggs and open question",
            "Ride follow me and open the door",
            "write open and close",
            "Rename this file to open and close.",
            "show me the note called play and open the door",
            "tell Anna to go home and open the window",
            "find \"stop and go, then open\"",
            "take me to where I can make the Dock smaller and move it to the left",
            "open and",
            "open notes and Andrea",
            "show me the old report and delete it",
        ] {
            let c = first(text);
            assert_eq!((c.text, c.next), (text, None), "{text}");
        }
    }

    #[test]
    fn a_word_that_may_grow_is_told_apart() {
        let c = first("open mail and show");
        assert_eq!((c.next, c.may_grow), (Some("show"), true));
        let c = first("open mail and show me");
        assert_eq!((c.next, c.may_grow), (Some("show"), false));
    }

    #[test]
    fn only_what_opens_shows_or_goes_somewhere_is_harmless() {
        for text in [
            "Take me to where I can make the Dock smaller",
            "take me the way I can make the dock smaller",
            "show me where I can change the picture on my desktop",
            "open the calculator.",
            "Take me to where I can change the size of the Dock",
            "take me back to the list",
            "take me there",
            "show me how to get to the settings",
            "take me to Google Maps",
            "go to Wikipedia",
            "look up hedgehogs",
            "show me only the fonts where every letter is equally wide",
            "show me which apps use the most battery",
            "scroll down",
            "scroll right",
            "go back",
            "switch to the second tab",
            "could you please show me my downloads",
            "let me see the calendar",
            "search for salt",
        ] {
            assert!(harmless(text), "{text}");
        }
        for text in [
            "rename the first file",
            "make it pink",
            "circle the face",
            "move the pawn",
            "turn on Bluetooth",
            "play the first song",
            "take a screenshot",
            "start the timer",
            "open a new document",
            "open the draft and send it",
            "open Mail. Don't answer anyone",
            "open the trash and empty it",
            "show me the budget and embolden the title",
            "show me the hedgehog and ride so cute next to it",
            "show me the dock and make it smaller",
            "take me to where I can make it smaller and move it",
            "switch to dark mode",
            "go to Settings to sign out",
            "show me where I can log in",
            "switch to the other account",
            "show me how to write a mail",
            "show me the bin if it is full",
            "open Mail as soon as the download is done",
            "scroll down in ten seconds",
            "go back at noon",
            "look up sad instead",
            "open notes, no, reminders",
            // What comes after it may be a deed, whatever the word.
            "Open the budget and email Anna",
            "Open Contacts and call Peter",
            "open Contacts call Peter",
            "Go to Settings to turn off Bluetooth",
            "Go to GitHub and login",
            "Open Mail and archive everything",
            "Open the invitation and accept",
            "Open the list and quickly sort it",
            "Open the calculator.  I need the one that has sine and cosine.",
            "search for salt and call Peter",
            "Take me off the mailing list",
            "Get me out of this meeting",
            "go to the login page",
            "open Mail so you can answer Anna",
            "show me",
            "open the",
            "I need the calculator",
            "",
        ] {
            assert!(!harmless(text), "{text}");
        }
    }

    #[test]
    fn a_clause_that_goes_on_is_not_complete() {
        for text in [
            "open the calculator",
            "scroll up",
            "show it",
            "go home",
            "zoom in",
        ] {
            assert!(is_complete(text), "{text}");
        }
        for text in [
            "show me where I can change",
            "take me to",
            "look up",
            "go to",
            "show me the picture on my",
            "open",
            "open and",
        ] {
            assert!(!is_complete(text), "{text}");
        }
    }

    #[test]
    fn a_request_by_itself_is_told_from_a_fragment() {
        for (text, want) in [
            ("then make it pink", "make it pink"),
            ("And then, um, open Chess.", "open Chess."),
            ("I want you to show me the dock", "show me the dock"),
            ("Atlas, circle the face", "circle the face"),
        ] {
            assert_eq!(request_by_itself(text), Some(want), "{text}");
        }
        for text in [
            "the blue one",
            "plus 3",
            "add 3",
            "point five",
            "then type hi",
            "and write down milk",
            "tell Anna",
            "with a frame",
            "then open",
            "and",
            "",
        ] {
            assert_eq!(request_by_itself(text), None, "{text}");
        }
    }

    #[test]
    fn a_stop_at_the_end_takes_the_sentence_back() {
        for text in [
            "take me to the dock settings, then open chess and show me the wallpaper settings stop",
            "Take me to where I can make the Dock smaller, then open Chess stop.",
            "open chess stop",
            "show me the wallpaper settings no stop",
            "show me the wallpaper settings stop it",
            "open the calculator cancel that",
            "open the calculator never mind",
            "open the calculator please stop",
            "delete the second file stop",
            "scroll down stop",
            "make it pink stop",
            "Open Mail. Stop.",
            "show me the next one, wait, stop",
            "show me the next bus stop. Stop.",
        ] {
            assert!(taken_back(text), "{text}");
        }
        for text in [
            "show me the next bus stop",
            "Show me the next bus stop.",
            "open the page about the truck stop",
            "open mail and show me the next stop",
            "Open Truck Stop.",
            "write down milk and eggs stop",
            "Write: I will be late. Stop.",
            "tell Anna to stop",
            "text Anna that we have to stop",
            "press stop",
            "click cancel",
            "click on cancel",
            "press the stop",
            "how do I make it stop",
            "show me how I make it stop",
            "make the music stop",
            "let it stop",
            "show me why they stop",
            "search for never mind",
            "search for Nirvana never mind",
            "play never mind",
            "look up how to stop",
            "open the page called do not stop",
            "open mail and stop",
            "do not stop",
            "stop",
            "stop the music",
            "",
        ] {
            assert!(!taken_back(text), "{text}");
        }
    }

    #[test]
    fn what_follows_a_stop_of_its_own_is_found() {
        for (text, want) in [
            (
                "Show me the Dock settings, then open Chess. Stop. Open the calculator.",
                "Open the calculator.",
            ),
            (
                "show me the dock settings then open chess stop open",
                "open",
            ),
            (
                "show me the dock settings stop then open the calculator",
                "open the calculator",
            ),
            ("Open Chess, no, stop, open Mail.", "open Mail."),
            (
                "Open Chess, wait, stop, and then show me the clock",
                "show me the clock",
            ),
            ("Open Chess. Stop it. Open Mail.", "Open Mail."),
            ("Open Chess. Cancel. Open Mail.", "Open Mail."),
            ("open chess never mind open mail", "open mail"),
            ("Open Chess. Stop. The other one.", "The other one."),
            (
                "Open Chess. Stop. I want you to open Mail.",
                "I want you to open Mail.",
            ),
            ("Stop. Open Mail.", "Open Mail."),
            ("stop then open mail", "open mail"),
            (
                "Open Chess. Stop. Open Mail. Stop. Open Notes.",
                "Open Notes.",
            ),
            ("Show me the next bus stop. Stop. Open Mail.", "Open Mail."),
        ] {
            assert_eq!(after_a_stop(text).map(|i| &text[i..]), Some(want), "{text}");
        }
        for text in [
            "Open Chess. Stop.",
            "stop",
            "stop the timer",
            "Open Chess, stop the timer and open Mail.",
            "Stop the timer. Open Mail.",
            "Stop playing. Open Mail.",
            "go to the next stop then open mail",
            "Show me the next bus stop. Open Mail.",
            "Press Stop. Open Mail.",
            "press stop, then open mail",
            "Click on stop, open Mail.",
            "Click the button Stop. Open Mail.",
            "click the stop button. Open Mail.",
            "Find the word stop. Open Mail.",
            "find the word stop then open mail",
            "press start, stop, then open mail",
            "press start, stop and reset",
            "Show me the timer, stop it, then open Mail.",
            "open the dialog, cancel, then open mail",
            "Open the page, wait, then click Next.",
            "Open the page. Wait. Click Next.",
            "start the timer and when it rings, stop, then open mail",
            "make the music stop. Open Mail.",
            "How do I make it stop? Open Mail.",
            "do not stop. Open Mail.",
            "open mail and stop, then open chess",
            "Write: I will be late. Stop. Call me.",
            "write down milk, stop, open questions",
            "tell Anna to stop. Open Mail.",
            "Play Don't Stop. Open Mail.",
            "Find \"go. Stop. Open\" in the text",
            "",
        ] {
            assert_eq!(after_a_stop(text).map(|i| &text[i..]), None, "{text}");
        }
    }

    /// A word taken for another one would drop what the final asks for.
    #[test]
    fn another_day_place_name_or_number_is_not_the_same() {
        for (taken, now) in [
            ("Tuesday", "Thursday"),
            ("tuesday", "Thursday"),
            ("June", "July"),
            ("Austria", "Australia"),
            ("Iran", "Iraq"),
            ("Marta", "Maria"),
            ("marta", "Maria"),
            ("house", "mouse"),
            ("twenty twenty six", "2027"),
            ("twelve", "13"),
        ] {
            for of in [
                "show me ",
                "show me the hotels and flights near the harbour of ",
            ] {
                let (taken, now) = (format!("{of}{taken}"), format!("{of}{now}."));
                assert_eq!(rest(&[&taken], &now), Rest::Unclear, "{taken} | {now}");
            }
        }
        for (taken, now) in [
            ("docks", "Dock"),
            ("the hedgehog", "the hedgehogs"),
            ("the calender", "the calendar"),
            ("nineteen ninety nine", "1999"),
            ("two thousand twenty seven", "2027"),
            ("tab twelve", "tab 12"),
        ] {
            let (taken, now) = (format!("show me {taken}"), format!("Show me {now}."));
            assert_eq!(rest(&[&taken], &now), Rest::End, "{taken} | {now}");
        }
    }

    #[test]
    fn the_rest_is_found_in_other_words_for_the_same_thing() {
        let taken = "take me the way I can make the docks smaller";
        let text =
            "Take me to where I can make the Dock smaller, then show me the wall paper settings.";
        let at = text.find("show").unwrap();
        assert_eq!(rest(&[taken], text), Rest::At(at));
        let both = [taken, "show me the wallpaper settings"];
        assert_eq!(rest(&both, text), Rest::End);
        assert_eq!(rest(&[], text), Rest::At(0));
        for (taken, text, want) in [
            ("open the dock", "Open the Dock. And then", Rest::End),
            (
                "open the calculator I need the one that has sign and cosine",
                "Open the calculator, I need the one that has sine and cosine.",
                Rest::End,
            ),
            (
                "open the budget of twenty twenty seven",
                "Open the budget of 2027.",
                Rest::End,
            ),
            (
                "open fontbook",
                "Open Font Book, and scroll down",
                Rest::At(20),
            ),
            ("open mail", "Open Maps and show me Rome.", Rest::Unclear),
            (
                "show me the dock",
                "Show me the Dock settings.",
                Rest::Unclear,
            ),
            ("open the calculator", "Open the", Rest::Unclear),
            (
                "show me tab 12",
                "Show me tab 13, then open Mail",
                Rest::Unclear,
            ),
            (
                "show me the dock",
                "show me the dock stop",
                Rest::Stop { joined: false },
            ),
            (
                "show me the dock",
                "show me the dock and stop",
                Rest::Stop { joined: true },
            ),
            (
                "open mail",
                "Open Mail, then show me the Dock, no, stop.",
                Rest::Stop { joined: false },
            ),
            ("open mail", "open mail and stop the music", Rest::Unclear),
        ] {
            assert_eq!(rest(&[taken], text), want, "{taken} | {text}");
        }
    }
}
