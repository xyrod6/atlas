//! The forms in which a request sets a switch or a box: "turn on Night Shift", "I want auto scroll switched on". A closed
//! list, and all of the request has to be of it: with one word that is not known ("glorp garden notes", "garden
//! notes sharing") nothing is said here, and the strict rules of `steps` hold. So a new way to refuse something is never
//! taken for a wish. `turns_tests.rs` is the spec.

use std::sync::LazyLock;

use regex::Regex;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

static TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"[\p{L}\p{N}']+|[^\s\p{L}\p{N}']"));
/// What parts a request; "or" does not: it leaves the choice open.
static ENDS: LazyLock<Regex> = LazyLock::new(|| re(r"[.,;!?]|\b(?:and|then|but|while)\b"));

/// `NAME` stands for the control.
fn form(forms: &str) -> Regex {
    const LEAD: &str = "(?:(?:please|also|just|now|first|after that|can you|could you|would you|let's|(?:i want|i need|i would like|i'd like) (?:you )?to) )*";
    const NAME: &str = "(?:(?:the|a|an|my|this|that) )?(?:(?:level|option) )?\u{1}(?: (?:box|checkbox|switch|toggle|option|level|levels|emails|cookies))?";
    const TAIL: &str = "(?: (?:please|now|too|as well|for me|in (?:this|the|my) (?:app|document|text|settings|preferences)))*";
    let forms = forms.replace("NAME", NAME);
    re(&format!("^{LEAD}(?:{forms}){TAIL}$"))
}

static ON: LazyLock<Regex> = LazyLock::new(|| {
    form("(?:turn|switch) on NAME|(?:turn|switch) NAME on|(?:enable|activate) NAME|set NAME to on|make sure (?:that )?NAME (?:is|are) (?:(?:turned|switched) )?on|(?:i|we) (?:want|would like) NAME (?:turned|switched) on|make (?:the|this|my) (?:text|title|line) NAME")
});
static OFF: LazyLock<Regex> = LazyLock::new(|| {
    form("(?:turn|switch) off NAME|(?:turn|switch) NAME off|(?:disable|deactivate) NAME|set NAME to off|make sure (?:that )?NAME (?:is|are) (?:(?:turned|switched) )?off|(?:i|we) (?:want|would like) NAME (?:turned|switched) off")
});
/// Only for a box: "check Wi-Fi" is a look at it. Not "add", "get" or "I want" alone: in a list of things to do the box
/// "Milk" says that it is done.
static TICKED: LazyLock<Regex> = LazyLock::new(|| {
    form("(?:tick|check|include|accept|allow) NAME|filter the (?:list|results) (?:to|by) NAME|(?:i|we) (?:want|would like) NAME ticked")
});
static UNTICKED: LazyLock<Regex> = LazyLock::new(|| form("(?:untick|uncheck) NAME"));
/// The only other parts that a request may have. Any other may be a text, a condition or another place, whatever it begins
/// with: "add a note that says close the windows and turn off the heating".
static CLOSES: LazyLock<Regex> = LazyLock::new(|| {
    re("^(?:please )?save(?: (?:it|this|(?:my|the|that) (?:choices?|settings|changes|preferences)))?(?: afterwards)?$")
});
/// A sign of a text that is quoted or announced, which may say anything.
static OF_A_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"[^\p{L}\p{N}\s.,;!?'\u{2019}@&+/()%_\u{2010}-\u{2014}-]|(?:^|[^\p{L}\p{N}])['\u{2019}]")
});

/// In small letters, with one blank around each word and each sign.
fn spaced(text: &str) -> String {
    let text = text.to_lowercase().replace('\u{2019}', "'");
    let all: Vec<&str> = TOKEN.find_iter(&text).map(|m| m.as_str()).collect();
    format!(" {} ", all.join(" "))
}

/// How the request wants the switch, or the box (`box_`), that is called `name`. None: it does not say so in a form that
/// is known, or not in each part that has the name, or says both; or another part is more than saving it, or a text.
pub(super) fn wanted(ask: &str, name: &str, box_: bool) -> Option<bool> {
    let name = spaced(name);
    if OF_A_TEXT.is_match(ask) || !name.contains(char::is_alphabetic) {
        return None;
    }
    let ask = spaced(ask).replace(&name, " \u{1} ");
    let says = |part: &str| {
        let is = |form: &Regex| form.is_match(part);
        if is(&ON) || (box_ && is(&TICKED)) {
            Some(true)
        } else {
            (is(&OFF) || (box_ && is(&UNTICKED))).then_some(false)
        }
    };
    let parts = ENDS.split(&ask).map(str::trim).filter(|p| !p.is_empty());
    let (named, others): (Vec<_>, Vec<_>) = parts.partition(|p| p.contains('\u{1}'));
    let first = says(named.first()?)?;
    let same = named.iter().all(|part| says(part) == Some(first));
    (same && others.iter().all(|part| CLOSES.is_match(part))).then_some(first)
}
