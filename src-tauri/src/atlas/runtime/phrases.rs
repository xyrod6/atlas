//! Spoken-phrase matching for the runtime: what counts as an affirmation, whether an utterance is addressed
//! to Atlas, and whether a phrase approves the pending confirmation. Pure text functions, no runtime state.

use super::super::confirm::ConfirmRequest;
use super::super::resolver::strip_address;

/// Lower-cased words of `text`, each stripped of the punctuation around it; empty ones are dropped.
pub(super) fn norm_words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Verbs that mean the same action when said to a confirmation ("delete it" approves an "Empty Trash"
/// sheet, "send it" does not).
const VERB_GROUPS: [&[&str]; 10] = [
    &["send", "resend"],
    &["post", "publish"],
    &["submit"],
    &["delete", "remove", "trash"],
    &["pay", "buy", "purchase"],
    &["merge"],
    &["transfer"],
    &["deploy"],
    &["run"],
    &["open"],
];

/// Whether `text`, said while `req` is the pending confirmation, approves it: a generic phrase ("yes do
/// it", "go ahead and do it", "confirm it"), or "<verb> it" with a verb that names what the sheet asks
/// (its summary's words or its detail lemma, through `VERB_GROUPS`; "run it" and "open it" only for a question
/// about that, as these words stand on many buttons). The spoken address is looked
/// through; "please" and "now" do not count. Any other verb ("delete it" over a Send sheet) is no
/// approval: the words are a new command.
pub fn approval_verb_matches(text: &str, req: &ConfirmRequest) -> bool {
    let words: Vec<String> = norm_words(strip_address(text))
        .into_iter()
        .filter(|w| w != "please" && w != "now")
        .collect();
    if let [verb, it] = words.as_slice() {
        if it == "it" {
            if matches!(verb.as_str(), "approve" | "confirm") {
                return true;
            }
            let about = match verb.as_str() {
                "run" => req.reason == "command",
                "open" => matches!(req.reason.as_str(), "address" | "outside_apps"),
                _ => true,
            };
            let mut groups = VERB_GROUPS.iter().filter(|_| about);
            if let Some(group) = groups.find(|g| g.contains(&verb.as_str())) {
                let on_sheet: Vec<String> =
                    [req.summary.as_str(), req.detail.as_deref().unwrap_or("")]
                        .iter()
                        .flat_map(|s| s.split(|c: char| !c.is_alphanumeric()))
                        .filter(|w| !w.is_empty())
                        .map(str::to_lowercase)
                        .collect();
                // A sheet that says the opposite ("Don't Send", "Undo Send") is not approved by its
                // verb: a negating word before the verb in the summary. Whole words only.
                let summary: Vec<String> = req
                    .summary
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                    .map(str::to_lowercase)
                    .collect();
                if let Some(at) = summary.iter().position(|w| group.contains(&w.as_str())) {
                    const NEGATING: [&str; 7] =
                        ["don", "dont", "not", "undo", "cancel", "never", "no"];
                    if summary[..at].iter().any(|w| NEGATING.contains(&w.as_str())) {
                        return false;
                    }
                }
                // The send chord (cmd+return / cmd+enter) is a send though no word on its sheet says so.
                let send_chord = group.contains(&"send")
                    && req.reason == "key_combo"
                    && on_sheet.iter().any(|w| w == "return" || w == "enter");
                return send_chord || on_sheet.iter().any(|w| group.contains(&w.as_str()));
            }
        }
    }
    is_affirmation(&words.join(" "))
}

/// The utterance starts with the spoken name ("Atlas, ...", "hey Atlas ..."): said to Atlas.
pub fn is_addressed(text: &str) -> bool {
    strip_address(text).len() < text.trim_start().len()
}

/// An utterance made only of affirmation words ("yeah, go ahead", "ok do it please").
pub(super) fn is_affirmation(text: &str) -> bool {
    const WORDS: [&str; 15] = [
        "yes", "yeah", "yep", "yup", "sure", "ok", "okay", "go", "ahead", "do", "it", "please",
        "proceed", "confirm", "and",
    ];
    let words = norm_words(strip_address(text));
    // "it" and "and" only join the other affirmation words: alone they say nothing.
    words.iter().any(|w| w != "it" && w != "and")
        && words.iter().all(|w| WORDS.contains(&w.as_str()))
}
