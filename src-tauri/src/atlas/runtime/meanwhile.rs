//! What the open microphone hears while a planner task runs: it may be words to somebody else.
//! The planner decides whether they were for Atlas; until then they cancel nothing and show nothing.

use super::*;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Aside {
    text: String,
    session: u64,
    at_ms: u64,
}

/// Words the planner never saw are run on their own after the task, if no older than this.
const TTL_MS: u64 = 10_000;
pub const MEANWHILE_MARK: &str = "\n(while you worked) ";

const CORRECTS: [&[&str]; 9] = [
    &["no"],
    &["not"],
    &["nope"],
    &["actually"],
    &["instead"],
    &["rather"],
    &["i", "mean"],
    &["i", "meant"],
    &["the", "other"],
];

fn corrects(text: &str) -> bool {
    let words: Vec<String> = text
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
        .take(2)
        .map(str::to_lowercase)
        .collect();
    CORRECTS.iter().any(|c| {
        words.len() >= c.len() && words.iter().zip(c.iter()).all(|(word, want)| word == want)
    })
}

/// A stop, and words with the name, do what they always do.
pub fn is_aside(text: &str) -> bool {
    !is_addressed(text) && !says_stop(text) && !super::super::clause::taken_back(text)
}

impl Runtime {
    /// Atlas listens without a key held and without the name: what it hears may be meant for somebody else.
    pub fn hears_the_room(&self) -> bool {
        !self.name_required && !self.spoken_yes_counts()
    }

    pub(super) fn task_goes_on(&self) -> bool {
        self.planner_active && !self.killed && !self.paused_now() && self.hears_the_room()
    }

    /// `joins`: the words are the rest of the sentence that the task is from.
    pub(super) fn say_aside(
        &mut self,
        text: &str,
        session: u64,
        joins: bool,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        if is_affirmation(text) {
            return;
        }
        let now_or_never = joins || corrects(text);
        crate::atlas::logfile::line(&format!(
            "[atlas] heard while task {} runs, words={} at_once={now_or_never}",
            self.planner_epoch.0,
            text.split_whitespace().count()
        ));
        let aside = Aside {
            text: text.to_string(),
            session,
            at_ms: now,
        };
        if !now_or_never {
            return self.asides.push(aside);
        }
        let mut asides = std::mem::take(&mut self.asides);
        asides.append(&mut self.asides_shown);
        asides.push(aside);
        let task = self.carry();
        self.bump_and_void(fx);
        self.asides = asides;
        let note = "the user said something while you worked".to_string();
        self.begin(Work::Resume(Box::new(Resumed { task, note })), now, fx);
    }

    /// Includes those a turn before did not decide on.
    pub(super) fn asides_for_the_turn(&mut self) -> Vec<String> {
        let new = std::mem::take(&mut self.asides);
        self.asides_shown.extend(new);
        self.asides_shown.iter().map(|a| a.text.clone()).collect()
    }

    pub(super) fn on_planner_heard(&mut self, for_atlas: bool, fx: &mut Vec<Effect>) {
        let shown = std::mem::take(&mut self.asides_shown);
        crate::atlas::logfile::line(&format!(
            "[atlas] task {} what was heard is for it: {for_atlas}",
            self.planner_epoch.0
        ));
        if !for_atlas {
            return;
        }
        for a in shown {
            self.gate.hear(&a.text, true);
            let added = format!("{MEANWHILE_MARK}{}", a.text);
            self.planner_msg.push_str(&added);
            if let Some(task) = &mut self.task_user {
                task.push_str(&added);
            }
            fx.push(Effect::Ui(UiEvent::Transcript {
                session: Some(a.session),
                text: a.text,
                stage: TranscriptStage::Final,
            }));
        }
    }

    /// Never after a question: the words were said before it and cannot answer it.
    pub(super) fn run_asides(&mut self, now: u64, fx: &mut Vec<Effect>) {
        let waits = self.planner_active || self.is_busy() || self.paused_now();
        if waits || (self.asides.is_empty() && self.asides_shown.is_empty()) {
            return;
        }
        self.asides_shown.clear();
        let mut asides = std::mem::take(&mut self.asides);
        asides.retain(|a| now.saturating_sub(a.at_ms) <= TTL_MS);
        let asks = self.killed || self.asked.is_some() || !self.book.is_empty();
        let Some(last) = asides.last().filter(|_| !asks) else {
            return;
        };
        let session = last.session;
        let words: Vec<&str> = asides.iter().map(|a| a.text.as_str()).collect();
        self.utterance(&words.join(". "), Some(session), now, fx);
    }
}
