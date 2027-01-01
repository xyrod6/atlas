//! Whether a request says when a step is to be done: "press Catch when the counter shows 5", "after the download",
//! "in ten seconds". Fixed rules over the words, no model.
//!
//! The small model finds controls. It neither watches nor waits, and presses what such a step names at once. So
//! everything that leads to it asks here first: a request of one click (`hand::one_click`), the search for a control
//! (`FastHand::find`) and the steps of a task (`Steps`), which are its own only as far as `at_once` goes. A clause that
//! is acted on while the user still speaks (`clause::harmless`) asks too.
//!
//! In doubt a step waits: the planner does it then, only later than it could have been done.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern")
}

/// Where a step may end and the next one begin. A point inside of a number or a file's name is none.
static ENDS: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)[,.;:!?\u{2026}]+(?:\s+|$)|\n|\b(?:and|then|but)\b"));
/// Words in quotes are a name or a text.
static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    re(r#""[^"]*"|\u{201c}[^\u{201d}]*\u{201d}|\u{201e}[^\u{201c}\u{201d}]*[\u{201c}\u{201d}]"#)
});

/// What makes a step wait for something.
static WHEN: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)\b(?:when(?:ever)?|until|till|unless|if|while|whilst|otherwise|wait",
        r"|as (?:soon|long) as|(?:the|that|this) (?:very )?(?:moment|instant)|by the time|in case|provided",
        r"|(?:every|each|next|first) time",
        r"|(?:at|on) the (?:count|sound|beep|signal)|at that (?:time|point)|at (?:the|that) (?:right |same |exact |very )?(?:moment|instant)|at the (?:right|same|exact|very) (?:time|second))\b",
    ))
});
/// "once it is there". Not how often ("press it once", "once more") and not "at once".
static ONCE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bonce (\w+)"));
const ONLY_ONCE: [&str; 13] = [
    "again", "more", "only", "in", "on", "to", "at", "from", "with", "for", "per", "or", "now",
];
/// "after the download", "before you close it".
static AROUND: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(?:after|before) (\w+)(?: (\w+))?"));
/// "after that is done"; "after that" alone is only "then".
const IS_OVER: [&str; 6] = ["is", "was", "has", "happens", "happened", "finishes"];
/// For these, "after" and "before" are a place: "add a row after the last one".
static PLACES: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(?:add|insert|put|append|place|type|write|paste|move|drag|drop)\b")
});
/// But not with one of these, which say that something happens, or how long it takes.
static HAPPENS: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)\b(?:is|are|was|were|has|have|turns?|shows?|appears?|disappears?|opens?|closes?|loads?|finish(?:es|ed)?",
        r"|comes?|goes|happens?|gets?|starts?|stops?|ends?|says|reads|reach(?:es|ed)?|changes?|rings?|you|it|that",
        r"|seconds?|minutes?|hours?)\b",
    ))
});

const NUMBER: &str = concat!(
    r"(?:\d+(?:[.,:]\d+)?|an?|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|fifteen|twenty",
    r"|thirty|forty|fifty|sixty|ninety|half|few|couple|several|other|of|more|another)",
);
const UNIT: &str =
    r"(?:ms|(?:milli)?seconds?|secs?|minutes?|mins?|hours?|hrs?|moments?|ticks?|beats?)";
/// "in ten seconds", "two minutes later", "every second".
static IN_A_WHILE: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"(?i)\b(?:in (?:about |exactly |around )?(?:{NUMBER}[ -])+{UNIT}|(?:{NUMBER} )+{UNIT} (?:later|from now|long)|(?:every|each) (?:{NUMBER} )*{UNIT})\b"
    ))
});
/// "at 5", "at noon", "for three seconds".
static AT_A_TIME: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"(?i)\b(?:at (?:about |exactly |around |precisely )?(?:\d|(?:zero|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|twenty|thirty|forty|fifty|sixty|noon|midnight|half past|quarter (?:past|to))\b)|for (?:about |exactly )?(?:{NUMBER} )+{UNIT}\b)"
    ))
});
/// A time that belongs to one of these is what is written down, not when to do it: "add a meeting at noon".
static KEEPS_A_TIME: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:remind|reminder|schedule|reschedule|alarm|timer|countdown|event|meeting|appointment|call|calendar|booking)s?\b",
    )
});
/// So is one that these write or set.
static SETS: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:add|create|make|set|change|put|insert|write|type|enter|fill|rename|name|search|look|find)\b",
    )
});
/// What is done at one moment, whatever else is spoken of: "stop the timer at 5".
static AT_ONE_MOMENT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^\W*(?:(?:please|just|now|can|could|you) )*(?:click|press|tap|hit|push|toggle|stop|pause|hold|catch)\b",
    )
});

/// A clause that only says when the step before it is to be done.
static ONLY_WHEN: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(?:\W|\b(?:only|just|exactly|right|even|or|so|but|precisely)\b)*$"));
/// What a step begins with, as far as it matters here: a condition with none of them after it is one of the step before.
static STEP: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)\b(?:click|press|tap|hit|push|select|choose|pick|open|show|go|close|toggle|refresh|skip|type|write|enter",
        r"|add|put|insert|set|turn|play|pause|stop|start|save|scroll|find|search|drag|move|catch)\b",
    ))
});

/// After these no step is meant: "the before picture", "the settings for when I am away", "sort them by when they came".
const OF_A_THING: [&str; 11] = [
    "the", "a", "an", "my", "about", "of", "by", "for", "from", "to", "than",
];

/// What belongs to a thing, or is written as a name: with a capital, and nothing begins there.
fn is_a_name(clause: &str, at: usize) -> bool {
    let before = &clause[..at];
    let begins = !before.contains(char::is_alphanumeric);
    let last = before.split_whitespace().last().unwrap_or_default();
    let noun = OF_A_THING.contains(&last.to_lowercase().as_str());
    noun || (!begins && clause[at..].starts_with(char::is_uppercase))
}

/// Where `clause`, a step of `request`, begins to say when it is to be done.
fn condition(clause: &str, request: &str) -> Option<usize> {
    let first = |all: &Regex| {
        let mut all = all.find_iter(clause).map(|m| m.start());
        all.find(|at| !is_a_name(clause, *at))
    };
    // "who came and when" has no condition.
    let when = || first(&WHEN).filter(|at| !clause[*at..].trim().eq_ignore_ascii_case("when"));
    let once = || {
        let mut all = ONCE.captures_iter(clause);
        let is = all.find(|c| {
            let at = c.get(0).map_or(0, |m| m.start());
            !ONLY_ONCE.contains(&c[1].to_lowercase().as_str())
                && !clause[..at].trim_end().to_lowercase().ends_with(" at")
                && !is_a_name(clause, at)
        })?;
        is.get(0).map(|m| m.start())
    };
    let around = || {
        let mut all = AROUND.captures_iter(clause);
        all.find_map(|c| {
            let at = c.get(0)?.start();
            let happens = |of: &str| HAPPENS.is_match(of);
            let then = ["that", "this"].contains(&c[1].to_lowercase().as_str())
                && !c.get(2).is_some_and(|m| IS_OVER.contains(&m.as_str()));
            let place = PLACES.is_match(&clause[..at]) && !happens(&clause[at..]);
            (!then && !place && !is_a_name(clause, at)).then_some(at)
        })
    };
    let moment = AT_ONE_MOMENT.is_match(clause);
    let noted = !moment && KEEPS_A_TIME.is_match(request);
    let soon = || first(&IN_A_WHILE).filter(|_| !noted);
    let timed = || first(&AT_A_TIME).filter(|_| !noted && (moment || !SETS.is_match(clause)));
    [when(), once(), around(), soon(), timed()]
        .into_iter()
        .flatten()
        .min()
}

/// The steps that `request` begins with and that are to be done right away: all of it, or what stands before the first
/// step that waits for something. What comes after that one waits with it.
pub fn at_once(request: &str) -> &str {
    let quoted: Vec<Range<usize>> = QUOTED.find_iter(request).map(|m| m.range()).collect();
    let in_quotes = |at: usize| quoted.iter().any(|q| q.contains(&at));
    // The same length, so that a place in it is one in the request.
    let bare: String = request
        .char_indices()
        .map(|(at, c)| match in_quotes(at) {
            true => "_".repeat(c.len_utf8()),
            false => c.to_string(),
        })
        .collect();

    let mut from = 0;
    // The clauses with words, each with what stands before it.
    let mut clauses: Vec<(Range<usize>, &str)> = Vec::new();
    let mut joint = 0;
    let ends = ENDS.find_iter(&bare).map(|m| m.range());
    for end in ends.chain(std::iter::once(bare.len()..bare.len())) {
        if bare[from..end.start].contains(char::is_alphanumeric)
            || bare[from..end.start].contains('_')
        {
            clauses.push((from..end.start, &bare[joint..from]));
            joint = end.start;
        }
        from = end.end;
    }
    for (i, (range, joint)) in clauses.iter().enumerate() {
        let clause = &bare[range.clone()];
        let Some(at) = condition(clause, &bare) else {
            continue;
        };
        // "Press Catch, but only when ..." says it of the step before.
        let waiting = clause[at..].to_lowercase().starts_with("wait");
        let begins = !waiting && ONLY_WHEN.is_match(&clause[..at]);
        let only = clause[..at].to_lowercase().contains("only");
        let joint = joint.trim().to_lowercase();
        let of_the_last = i > 0
            && begins
            && (only
                || joint == ","
                || joint.ends_with("but")
                || !STEP.is_match(&bare[range.start..]));
        // What the last step that is done at once ends with.
        let last = if of_the_last {
            i.checked_sub(2)
        } else {
            i.checked_sub(1)
        };
        return last.map_or("", |last| request[..clauses[last].0.end].trim_end());
    }
    request
}

/// Whether anything of `request` is to be done only when something else has happened, or at some time.
pub fn waits(request: &str) -> bool {
    at_once(request).len() < request.len()
}

#[cfg(test)]
#[path = "condition_tests.rs"]
mod tests;
