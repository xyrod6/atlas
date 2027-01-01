//! The words of a turn's outcome: receipt-note parsing, refusal codes and their plain lines for the user,
//! and the history lines the replan carries. Codes only reach the log; no spoken or screen text does.

use super::*;

/// What the user reads when a refusal or a receipt reason code ends something THEY asked for.
/// `None`: nothing is said (the user did it themselves, or there is nothing they can do about it).
/// Config and file names never appear here: they go to the log.
pub(super) fn plain_refusal(code: &str) -> Option<&'static str> {
    Some(match code {
        "no_target_app" => "I'm not sure which app to use. Click the one you want, then ask again.",
        "no_permission" => "I need Accessibility access. Open System Settings to turn it on.",
        "stale_target" => "The screen changed before I could click. Say it again.",
        "blocked_own_process" | "refused_own_process" => {
            "I don't act on my own windows. Click the app you want, then ask again."
        }
        "blocked_denied_app" => "You've told me not to touch that app.",
        "blocked_secure_field" | "refused_secure_field" => {
            "That's a password field, so I won't type there."
        }
        "blocked_macos_question" => {
            "macOS is asking about a permission or a password. Only you can answer that."
        }
        "confirm_timeout" => "I didn't hear a yes, so I didn't do it.",
        "no_focus" | "not_performed_not_a_text_box" => {
            "There's no text box to type in. Click one, then say it again."
        }
        "refused_covered" => {
            "Something is covering that spot. Bring the app to the front and try again."
        }
        _ => return None,
    })
}

pub(super) fn block_code(r: BlockReason) -> &'static str {
    match r {
        BlockReason::OwnProcess => "blocked_own_process",
        BlockReason::DeniedApp => "blocked_denied_app",
        BlockReason::SecureField => "blocked_secure_field",
        BlockReason::Path => "blocked_path",
    }
}

/// Why a delivery that sent nothing was refused, for the receipt.
pub(super) fn delivery_reason(d: Delivery) -> String {
    use super::super::action::{AxErr, RefuseReason};
    match d {
        Delivery::Refused(r) => match r {
            RefuseReason::StaleRef => "refused_stale_ref",
            RefuseReason::StaleEpoch => "refused_stale_epoch",
            RefuseReason::NotFresh => "refused_not_fresh",
            RefuseReason::UserActive => "refused_user_active",
            RefuseReason::SecureInput => "secure_input",
            RefuseReason::Covered => "refused_covered",
            RefuseReason::SecureField => "refused_secure_field",
            RefuseReason::OwnProcess => "refused_own_process",
            RefuseReason::Blocked => "refused_blocked",
        },
        Delivery::NotPerformed(e) => match e {
            AxErr::ActionUnsupported => "not_performed_action_unsupported",
            AxErr::InvalidUIElement => "not_performed_invalid_element",
            AxErr::IllegalArgument => "not_performed_illegal_argument",
            AxErr::AttributeUnsupported => "not_performed_attribute_unsupported",
            AxErr::ApiDisabled => "not_performed_api_disabled",
            AxErr::NotATextBox => "not_performed_not_a_text_box",
            AxErr::SpotlightNotOpen => "spotlight_not_open",
            AxErr::SpotlightLostFocus => "spotlight_lost_focus",
            AxErr::NothingSelected => "nothing_selected",
            AxErr::WordsNotThere => "words_not_there",
            AxErr::WordsNotUnique => "words_not_unique",
        },
        Delivery::Sent | Delivery::SentUncertain => "not_delivered",
    }
    .to_string()
}

/// What `refuse` writes as the command of a line refused before it was described.
pub(super) const UNDESCRIBED_COMMAND: &str = "a command";

/// The command of each receipt note (`<what> -> <disposition>`): the text before the last arrow. Notes
/// without an arrow (a skipped command, a refused done) name no command, and neither does the
/// placeholder of an undescribed one (two different commands must never look alike).
pub(super) fn commands_of(notes: &[String]) -> Vec<String> {
    notes
        .iter()
        .filter_map(|n| n.rsplit_once(" -> ").map(|(what, _)| what))
        .filter(|what| *what != UNDESCRIBED_COMMAND)
        .map(str::to_string)
        .collect()
}

/// How the grammar resolved an utterance, once each: `local`, `planner`, `not_understood` or `ambiguous`.
/// No text: the words of the user never reach the log.
pub(super) fn log_resolved(outcome: &str) {
    crate::atlas::logfile::line(&format!("[atlas] resolved {outcome}"));
}

/// What the user hears when the loop guard accepts a done that no receipt verified.
pub(super) const DONE_UNVERIFIED: &str = "Done, I think — please check.";

/// Whether the commands of the turn failed only by being unverified: at least one receipt, every one of
/// them `delivered_verified` or `delivered_unverified`, and no note of another kind (a skipped command,
/// a refusal). A single `not_delivered` is a real failure.
pub(super) fn only_unverified(notes: &[String]) -> bool {
    let mut any = false;
    for n in notes {
        let Some((_, how)) = n.rsplit_once(" -> ") else {
            return false;
        };
        if how.starts_with(UiDisposition::DeliveredUnverified.name()) {
            any = true;
        } else if !how.starts_with(UiDisposition::DeliveredVerified.name()) {
            return false;
        }
    }
    any
}

/// The disposition code of the first command whose receipt was not `delivered_verified`
/// (`not_delivered/<reason>` for a refusal); `no_receipt` when no note says. Codes only, for the log.
pub(super) fn first_unverified_code(notes: &[String]) -> String {
    notes
        .iter()
        .find_map(|n| {
            let (_, how) = n.rsplit_once(" -> ")?;
            if how.starts_with(UiDisposition::DeliveredVerified.name()) {
                None
            } else if how.starts_with(UiDisposition::NotDelivered.name()) {
                Some(format!(
                    "{}/{}",
                    UiDisposition::NotDelivered.name(),
                    reason_of(how)
                ))
            } else {
                Some(how.split(' ').next().unwrap_or(how).to_string())
            }
        })
        .unwrap_or_else(|| "no_receipt".to_string())
}

/// Longest list of commands in `look_again_note`, in characters.
const DID_MAX: usize = 200;

/// The question after a `done` right behind commands that went out but do not prove what they did.
pub(super) fn look_again_note(notes: &[String]) -> String {
    let did: String = commands_of(notes)
        .join("; ")
        .chars()
        .take(DID_MAX)
        .collect();
    format!(
        "done not taken yet: all of this went out, so repeat none of it: {did}. Look at the new screenshot and answer one question, is the result there? yes: write done alone; no: do only what is missing"
    )
}

/// What the planner is told after a press that changed nothing.
pub(super) const DEAD_PRESS: &str = "that press went out and nothing changed on the screen: the control does not work for you, do not press it again. If the request is complete write done; else do it another way, first of all the menu bar (menu \"A\" > \"B\")";

/// What the planner is told when it only waited after such a `done`. While a page loads, the picture may still be that of
/// the page before (Safari).
pub(super) const STANDS_STILL: &str = "you waited and nothing on the screen has changed, so waiting longer will not help. While a page loads the screenshot may be older than the element list: go by the list. If the request is complete write done alone; else do what is missing";

/// What the planner is told while an app that it did not bring is in front. `own` is the one the task works in.
pub(super) fn other_app_note(front: &str, own: &str) -> String {
    let (front, own) = (clip(front), clip(own));
    format!("{front} came to the front by itself, you were working in {own}. Nothing is pressed or typed in {front} until you write open \"{front}\", only if the request is about it. Else write open \"{own}\" to go on; if the request is complete write done alone")
}

/// The note for a `done` that was not taken: the first command whose receipt was not
/// `delivered_verified`, and why that is not enough. The wording asks the planner to look at the
/// screenshot and, if the request is complete, write `done` alone; repeating the command would loop.
pub(super) fn done_not_taken_note(notes: &[String]) -> String {
    let unverified = notes.iter().find_map(|n| {
        let (what, how) = n.rsplit_once(" -> ")?;
        (!how.starts_with(UiDisposition::DeliveredVerified.name())).then_some((what, how))
    });
    let (what, why) = match unverified {
        Some((what, how)) if how.starts_with(UiDisposition::NotDelivered.name()) => (
            what.to_string(),
            format!("was not delivered ({})", reason_of(how)),
        ),
        Some((what, _)) => (what.to_string(), "was not verified".to_string()),
        None => ("a command of this turn".to_string(), "failed".to_string()),
    };
    format!(
        "done not taken: {what} {why}; if the screenshot shows the request is complete write done alone, do not repeat it"
    )
}

/// The reason in a `not_delivered (<reason>)` disposition; empty when there is none.
fn reason_of(how: &str) -> &str {
    how.split_once('(')
        .and_then(|(_, r)| r.strip_suffix(')'))
        .unwrap_or("no reason given")
}

/// The longest history line (characters), and how many earlier turns the replan keeps.
const HISTORY_LINE_MAX: usize = 160;
pub(super) const MAX_HISTORY: usize = 30;

/// The note of a line that did not run because one before it failed.
pub(super) const SKIPPED: &str = "a later command was skipped because an earlier one failed";

/// The notes as the planner reads them, runs of `SKIPPED` as one line too: a run of equal key presses (`key down x8`) is one line, so it does
/// not push the others out of the section.
pub(super) fn collapse(notes: &[String]) -> Vec<String> {
    notes
        .chunk_by(|a, b| a == b && (a.starts_with("Press the key ") || a == SKIPPED))
        .map(|run| match run.len() {
            1 => run[0].clone(),
            n => format!("{} ({n} times)", run[0]),
        })
        .collect()
}

/// `turn k: <the turn's commands and how they ended>`, at most `HISTORY_LINE_MAX` characters. Commands
/// as the planner wrote them already travel to the planner; no screen text is in a note.
pub(super) fn history_line(turn: u32, notes: &[String]) -> String {
    let body = if notes.is_empty() {
        "no commands".to_string()
    } else {
        collapse(notes).join("; ")
    };
    let line = format!("turn {turn}: {body}");
    if line.chars().count() <= HISTORY_LINE_MAX {
        line
    } else {
        let head: String = line.chars().take(HISTORY_LINE_MAX - 1).collect();
        format!("{head}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_key_presses_in_a_row_are_one_line_for_the_planner() {
        let (a, k) = ("Press \"Reply\" -> x", "Press the key down -> x");
        let notes = [a, a, k, k, k, a].map(str::to_string);
        assert_eq!(
            collapse(&notes),
            [a, a, &format!("{k} (3 times)"), a].map(str::to_string)
        );
        assert!(collapse(&[]).is_empty());
    }
}
