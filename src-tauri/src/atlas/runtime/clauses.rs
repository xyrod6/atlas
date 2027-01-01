//! Acting while the user speaks: of "show me the Dock settings, then open the calculator" the first part is done while
//! the second one is being said.
//!
//! - Where a sentence is cut, and which clause may run before the rest is known, are fixed rules (`clause.rs`). A clause
//!   that may not run waits for the final, and so does everything after it.
//! - A clause is a request like any other (`Work::Say`), with an epoch of its own. The next one starts when it has ended:
//!   no turn, perform, planner, sheet or badges any more. It starts on a tick, so that every partial that has arrived
//!   was heard.
//! - Within the partials of an utterance only the last word still changes. So a clause may start once a word follows the
//!   verb after it, or that verb has stood for `PARTIAL_STABLE_MS`. The last clause of several starts at
//!   `speculative`, the main model's text after a short pause, when it does not end in the middle of something. A
//!   single request starts at the final, as ever.
//! - What was taken is found again in every later text by its words (`clause::rest`). At the final the rest is done:
//!   clause by clause while they are harmless, and from the first one that is not on as one request, with a note of what
//!   was done. Where the texts do not match, or something went wrong, the planner gets the whole sentence and that note.
//!   A last clause that has done nothing and that the final words differently is forgotten, and done as the final has it.
//! - The final does not void the clause that is running: `EpochCell::claim` tells the voice thread, which would move the
//!   epoch on.
//! - With the setting off, or before a first clause was taken, everything is as without this file. An app that
//!   `early.rs` has opened counts as the first clause, once it is in front.
//! - The conditions are those of the early open. After a stop nothing that was said before it starts any more, at the
//!   final either. A spoken stop with more behind it counts as soon as it has stood, and at the final at the latest;
//!   what is said after it is a request of its own, which begins at the final.

use super::super::clause::{after_a_stop, first, harmless, is_complete, rest, taken_back, Rest};
use super::super::speech::EndReason;
use super::early::Stood;
use super::*;

/// Whether clauses may run before the sentence is over: the setting (see `Runtime::set_clause_probe`).
pub type ClauseProbe = Box<dyn Fn() -> bool + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    Running,
    Done,
    Failed,
    /// Something ended it that was no stop.
    Cut,
}

/// A clause that was started.
#[derive(Clone, Debug)]
struct Taken {
    text: String,
    /// When, by the clock of the voice events.
    ts_ms: u64,
    how: How,
    /// `Runtime::performed` before it.
    performed: u64,
    /// It has done something.
    acted: bool,
}

/// The utterance being heard, or whose clauses are still being done.
#[derive(Debug, Default)]
pub(super) struct Clauses {
    session: Option<u64>,
    /// The newest words, without the spoken address.
    text: String,
    addressed: bool,
    /// When they came, by the runtime's clock and by that of the voice events.
    heard: u64,
    heard_ts: u64,
    /// They are the main model's, after a pause.
    paused: bool,
    /// They are the final.
    is_final: bool,
    /// Nothing more starts before the final.
    held: bool,
    /// The user has stopped it: nothing of the sentence starts any more, at the final either.
    stopped: bool,
    /// They said so themselves, and that has been done.
    said_stop: bool,
    /// What has to stand before anything is done, and for how long it has.
    standing: Option<(String, Stood)>,
    taken: Vec<Taken>,
    /// The first of them is this app, which `early.rs` has opened and which has not been seen in front yet.
    app: Option<OpenedEarly>,
}

impl Clauses {
    fn rest(&self) -> Rest {
        let taken: Vec<&str> = self.taken.iter().map(|t| t.text.as_str()).collect();
        rest(&taken, &self.text)
    }

    pub(super) fn taken_in(&self, session: u64) -> bool {
        self.session == Some(session) && !self.taken.is_empty()
    }

    /// What runs now is a part of a longer sentence.
    pub(super) fn are_begun(&self) -> bool {
        !self.taken.is_empty()
    }

    fn running(&self) -> bool {
        self.taken.last().is_some_and(|t| t.how == How::Running)
    }

    /// The final came and not everything in it is done.
    pub(super) fn unfinished(&self) -> bool {
        self.is_final && !self.taken.is_empty() && (self.running() || self.rest() != Rest::End)
    }

    /// `key` was heard long enough ago.
    fn stood(&mut self, key: String, now: u64) -> bool {
        match &mut self.standing {
            Some((k, stood)) if *k == key => stood.long_enough(now),
            _ => {
                let mut stood = Stood::new(self.heard);
                let long = stood.long_enough(now);
                self.standing = Some((key, stood));
                long
            }
        }
    }

    /// What the planner is told when it gets the whole sentence. `performed`: as of now.
    pub(super) fn note(&self, performed: u64) -> String {
        let all: Vec<String> = self
            .taken
            .iter()
            .map(|t| {
                let how = match t.how {
                    How::Done => "done",
                    How::Running if performed > t.performed => "begun, not finished",
                    How::Failed | How::Cut if t.acted => "begun, not finished",
                    _ => "not done",
                };
                format!("\"{}\" -> {how}", clip(&t.text))
            })
            .collect();
        format!(
            "parts of this request were carried out while the user was still speaking: {}. Look at the screen; never do again what is done, do only what is left",
            all.join("; ")
        )
    }
}

/// The note about the parts of a sentence that are `done`, for the request that is left of it.
pub(super) fn not_again(done: &[String]) -> String {
    let done: Vec<String> = done.iter().map(|t| format!("\"{}\"", clip(t))).collect();
    format!("{OPENED_EARLY} {}. Do not do it again", done.join(", "))
}

impl Runtime {
    /// Let clauses run while the user is still speaking. Asked once an utterance. Unset: they never do.
    pub fn set_clause_probe(&mut self, probe: ClauseProbe) {
        self.clause_probe = Some(probe);
    }

    /// The words of the utterance so far; `paused`: as the main model has them after a pause.
    pub(super) fn hear_clauses(
        &mut self,
        session: u64,
        ts_ms: u64,
        said: &str,
        paused: bool,
        now: u64,
    ) {
        if self.clause_probe.is_none() {
            return;
        }
        if self.clauses.session != Some(session) {
            // The rest of the last command's sentence is that command's business. And what was taken counts until its
            // final has come.
            let c = &self.clauses;
            let to_come = !c.is_final && !c.taken.is_empty();
            if to_come || c.unfinished() || self.may_join_the_last() {
                return;
            }
            self.clauses = Clauses {
                session: Some(session),
                ..Clauses::default()
            };
        }
        let c = &mut self.clauses;
        let text = strip_address(said);
        let count = |t: &str| t.split_whitespace().count();
        // The other model is behind: what it writes now was in the words after the pause.
        let old = c.paused && !paused && count(text) <= count(&c.text);
        if c.is_final || old {
            return;
        }
        c.text = text.to_string();
        c.addressed = is_addressed(said);
        (c.heard, c.heard_ts, c.paused) = (now, ts_ms, paused);
    }

    /// The utterance is over. Without a final its words count for nothing.
    pub(super) fn end_clauses(&mut self, session: u64, reason: EndReason, fx: &mut Vec<Effect>) {
        let c = &self.clauses;
        // Sentences are transcribed one after the other: an earlier one is over too (as in `Early::end`).
        if c.session.is_some_and(|s| s < session) && !c.is_final && reason != EndReason::Cancel {
            self.clauses = Clauses::default();
        }
        if self.clauses.session != Some(session) || self.clauses.is_final {
            return;
        }
        if self.clauses.running() && matches!(reason, EndReason::Cancel | EndReason::Empty) {
            self.stop(fx);
        }
        self.clauses = Clauses::default();
    }

    /// The microphone is opened anew: the final of what was being said never comes. Clauses of an earlier one still run.
    pub(super) fn forget_clauses(&mut self) {
        if !self.clauses.is_final {
            self.clauses = Clauses::default();
        }
        self.epoch.claim(None);
    }

    /// Another command, or a stop (`stopped`; a kill is one too): nothing more of the sentence starts by itself. What was
    /// taken is still known to the final, if that is to come.
    pub(super) fn abandon_clauses(&mut self, stopped: bool) {
        let c = &mut self.clauses;
        if c.is_final {
            *c = Clauses::default();
            return;
        }
        c.held = true;
        c.stopped |= stopped;
        c.said_stop = false;
        let performed = self.performed;
        if let Some(t) = c.taken.last_mut().filter(|t| t.how == How::Running) {
            (t.how, t.acted) = (How::Failed, performed > t.performed);
        }
    }

    /// The final of a sentence with a stop and more behind it: the stop halts what runs, unless it has already, what was
    /// said before it is dropped, and what follows is done like a final of its own. `false`: there is no such stop, or
    /// the sentence was ended otherwise.
    pub(super) fn go_on_after_a_stop(
        &mut self,
        session: u64,
        said: &str,
        now: u64,
        fx: &mut Vec<Effect>,
    ) -> bool {
        let words = strip_address(said);
        let Some(at) = after_a_stop(words) else {
            return false;
        };
        let its = self.clauses.session == Some(session);
        let done = its && self.clauses.said_stop;
        let ended = self.clauses.taken_in(session) && self.clauses.stopped && !done;
        if ended || (self.name_required && !is_addressed(said)) {
            return false;
        }
        if !done {
            self.stop(fx);
        }
        if its {
            self.clauses = Clauses::default();
        }
        self.last_spoken = None;
        let (from, sentence) = (fx.len(), said.trim().to_string());
        // The name was said at the beginning.
        let name_required = std::mem::replace(&mut self.name_required, false);
        self.utterance(&words[at..], Some(session), now, fx);
        self.name_required = name_required;
        // The user sees the whole sentence.
        let shown = fx[from..].iter_mut().find_map(|e| match e {
            Effect::Ui(UiEvent::Transcript { text, .. }) => Some(text),
            _ => None,
        });
        match shown {
            Some(text) => *text = sentence,
            None => fx.push(Effect::Ui(UiEvent::Transcript {
                session: Some(session),
                text: sentence,
                stage: TranscriptStage::Final,
            })),
        }
        true
    }

    /// The final of an utterance of which clauses were taken. `false`: there were none, or nothing that counts, and it
    /// is handled as ever.
    pub(super) fn finish_clauses(
        &mut self,
        session: u64,
        ts_ms: u64,
        said: &str,
        now: u64,
        fx: &mut Vec<Effect>,
    ) -> bool {
        let said = said.trim();
        if !self.clauses.taken_in(session) || self.clauses.is_final {
            return false;
        }
        for (k, t) in self.clauses.taken.iter().enumerate() {
            crate::atlas::logfile::line(&format!(
                "[atlas] clause {} began ms_before_final={}",
                k + 1,
                ts_ms.saturating_sub(t.ts_ms)
            ));
        }
        let control = matches!(parse_utterance(said), Some(Intent::Control(_)));
        if self.clauses.stopped && !control {
            self.clauses = Clauses::default();
            if matches!(self.speech_started, Some((s, _)) if s == session) {
                self.speech_started = None;
            }
            fx.push(Effect::Ui(UiEvent::Transcript {
                session: Some(session),
                text: said.to_string(),
                stage: TranscriptStage::Final,
            }));
            return true;
        }
        // Nothing but the app of `early.rs` was taken: its final is handled there.
        let only_opened = self.clauses.app.is_some() && self.clauses.taken.len() == 1;
        if only_opened || control {
            self.clauses = Clauses::default();
            return false;
        }
        let nobodys = self.name_required && !is_addressed(said);
        if nobodys || is_filler(said) || is_address_only(said) {
            // What was taken is all.
            self.clauses = Clauses::default();
            return true;
        }
        self.settle_clause(fx);
        let c = &mut self.clauses;
        c.text = strip_address(said).to_string();
        (c.is_final, c.paused) = (true, false);
        let back = taken_back(&self.clauses.text);
        if !back && self.forget_what_did_nothing(fx) {
            self.clauses = Clauses::default();
            return false;
        }
        if matches!(self.speech_started, Some((s, _)) if s == session) {
            self.speech_started = None;
        }
        fx.push(Effect::Ui(UiEvent::Transcript {
            session: Some(session),
            text: said.to_string(),
            stage: TranscriptStage::Final,
        }));
        self.last_spoken = Some(Spoken {
            text: said.to_string(),
            done: Vec::new(),
            final_at: now,
            command: self.commands,
            performed: self.clauses.taken[0].performed,
            opened: None,
        });
        match self.clauses.rest() {
            r if back || matches!(r, Rest::Stop { .. }) => {
                self.last_spoken = None;
                self.stop(fx);
            }
            Rest::At(i) if is_affirmation(&self.clauses.text[i..]) => {
                // Said before there was anything to say yes to.
                self.clauses.text.truncate(i);
            }
            Rest::At(_) | Rest::Unclear if self.killed => self.revive(fx),
            _ => {}
        }
        self.act_on_clauses(now, fx);
        true
    }

    /// The last clause has done nothing, and it was cut short or the final has other words for it: the final's are done
    /// instead. `true`: nothing is left that was taken.
    fn forget_what_did_nothing(&mut self, fx: &mut Vec<Effect>) -> bool {
        let unclear = self.clauses.rest() == Rest::Unclear;
        let Some(last) = self.clauses.taken.pop() else {
            return false;
        };
        let nothing = last.how != How::Done && self.performed == last.performed;
        let other = match self.clauses.rest() {
            Rest::At(i) => {
                let words = norm_words(first(&self.clauses.text[i..]).text);
                unclear
                    || (last.how == How::Failed && words != norm_words(&last.text))
                    || (last.how == How::Cut && !self.paused_now())
            }
            _ => false,
        };
        if !nothing || !other {
            self.clauses.taken.push(last);
            return false;
        }
        if self.is_busy() {
            self.bump_and_void(fx);
        }
        self.clauses.taken.is_empty()
    }

    /// Whether the clause that is running has ended, and how.
    fn settle_clause(&mut self, fx: &mut Vec<Effect>) {
        let waits = self.is_busy() || !self.book.is_empty() || self.choosing.is_some();
        if !self.clauses.running() || waits {
            return;
        }
        let how = match self.ended_as {
            Some(TaskOutcome::Done | TaskOutcome::DoneUnverified) => How::Done,
            Some(TaskOutcome::Interrupted) | None => How::Cut,
            Some(_) => How::Failed,
        };
        let performed = self.performed;
        if let Some(t) = self.clauses.taken.last_mut() {
            t.how = how;
            t.acted = performed > t.performed;
        }
        if !self.clauses.is_final && self.ui_state == UiState::Idle {
            // The user is still speaking.
            self.emit_state(fx, UiState::Listening);
        }
    }

    /// Start the next clause, or what is left at the final, once nothing is in the way.
    pub(super) fn act_on_clauses(&mut self, now: u64, fx: &mut Vec<Effect>) {
        let Some(session) = self.clauses.session else {
            return;
        };
        let is_final = self.clauses.is_final;
        if is_final && self.clauses.taken.is_empty() {
            return;
        }
        if !is_final && !self.clauses.held {
            // Also with words behind it: the next one may come before it was looked at.
            let stop = match self.clauses.rest() {
                Rest::Stop { joined } => Some(joined),
                _ => after_a_stop(&self.clauses.text).map(|_| false),
            };
            if let Some(joined) = stop {
                let stands = self.clauses.stood("stop".to_string(), now);
                if !self.clauses.taken.is_empty() && !joined && (stands || self.clauses.paused) {
                    self.stop(fx);
                    self.clauses.said_stop = true;
                }
                return;
            }
        }
        self.settle_clause(fx);
        if is_final && self.goes_with_the_task() {
            self.clauses = Clauses::default();
            return;
        }
        let free = !self.killed
            && !self.paused_now()
            && self.cell.may_act()
            && !self.is_busy()
            && self.book.is_empty()
            && self.choosing.is_none()
            && self.asked.is_none();
        if !free || !(is_final || self.may_act_early(session)) {
            return;
        }
        let failed = self.clauses.taken.iter().any(|t| t.how != How::Done);
        let cut = self.clauses.taken.last().is_some_and(|t| t.how == How::Cut);
        let at = match self.clauses.rest() {
            Rest::End | Rest::Stop { .. } if !(is_final && cut) => {
                if is_final {
                    self.clauses = Clauses::default();
                }
                return;
            }
            Rest::At(i) if !failed => i,
            _ if is_final => {
                let work = Work::Noted {
                    note: self.clauses.note(self.performed),
                    text: self.clauses.text.clone(),
                };
                return self.last_of_the_clauses(work, Vec::new(), now, fx);
            }
            _ => return,
        };
        let left = self.clauses.text[at..].to_string();
        let clause = first(&left);
        let text = clause.text;
        if !harmless(text) {
            if is_final {
                let taken = self.clauses.taken.iter();
                let done: Vec<String> = taken.map(|t| t.text.clone()).collect();
                let note = not_again(&done);
                let work = Work::Noted { text: left, note };
                self.last_of_the_clauses(work, done, now, fx);
            }
            return;
        }
        let paused = self.clauses.paused;
        if paused && taken_back(&self.clauses.text) {
            // The final will say so.
            return;
        }
        let whole = is_final
            || match clause.next {
                // Of a single request a pause does not tell that it is over ("go back" ... "to the first slide").
                None => paused && !self.clauses.taken.is_empty() && is_complete(text),
                Some(_) if paused || !clause.may_grow => true,
                Some(next) => self
                    .clauses
                    .stood(format!("{} {next}", norm_words(text).join(" ")), now),
            };
        if !whole {
            return;
        }
        let work = if is_final {
            Some(Work::Say(text.to_string()))
        } else {
            self.may_begin(session, text)
        };
        if let Some(work) = work {
            self.start_clause(text.to_string(), work, now, fx);
        }
    }

    /// The conditions of `may_open_early` that are not those of every clause.
    fn may_act_early(&self, session: u64) -> bool {
        !self.clauses.held
            && matches!(self.ui_state, UiState::Idle | UiState::Listening)
            && matches!(self.speech_started, Some((s, _)) if s == session)
            && self.early.only_hears(session)
            && (self.clauses.addressed || !self.name_required)
    }

    /// The setting, and the app that `early.rs` has opened: it is the first clause, and the next one waits until it
    /// is in front. Asked when the clause `text` is about to start; `None`: not now.
    fn may_begin(&mut self, session: u64, text: &str) -> Option<Work> {
        let say = Work::Say(text.to_string());
        if self.clauses.taken.is_empty() {
            if !self.clause_probe.as_ref().is_some_and(|p| p()) {
                self.clauses.held = true;
                return None;
            }
            if !self.early.opened_in(session) {
                return Some(say);
            }
            match self.early.opened_by(text) {
                // The next tick looks at the clause after it.
                Some((app, ts_ms)) => {
                    self.clauses.app = Some(app);
                    self.clauses.taken.push(Taken {
                        text: text.to_string(),
                        ts_ms,
                        how: How::Done,
                        performed: self.performed.saturating_sub(1),
                        acted: true,
                    });
                }
                None => self.clauses.held = true,
            }
            return None;
        }
        if let Some(app) = self.clauses.app.take() {
            self.refresh_frontmost();
            if !app.is_called(self.frontmost.as_ref().map_or("", |f| &f.name)) {
                self.clauses.app = Some(app);
                return None;
            }
        }
        Some(say)
    }

    /// A question or a takeover ended the clause: what is left of the sentence belongs to the task that waits for the
    /// answer, or for "continue".
    fn goes_with_the_task(&mut self) -> bool {
        let taken_over =
            self.paused_now() && !self.is_busy() && self.ended_as == Some(TaskOutcome::Interrupted);
        let task = match (&mut self.asked, &mut self.interrupted) {
            (Some(a), _) => &mut a.task,
            (None, Some(t)) if taken_over => &mut t.task,
            _ => return false,
        };
        let text = &self.clauses.text;
        let left = match self.clauses.rest() {
            Rest::At(i) => &text[i..],
            Rest::Unclear => text,
            Rest::End | Rest::Stop { .. } => return true,
        };
        task.request = format!("{}. Then: {left}", task.request);
        true
    }

    /// `text` is a request of its own, before the sentence it is in is over or after.
    fn start_clause(&mut self, text: String, work: Work, now: u64, fx: &mut Vec<Effect>) {
        let c = &mut self.clauses;
        c.standing = None;
        c.taken.push(Taken {
            text,
            ts_ms: c.heard_ts + now.saturating_sub(c.heard),
            how: How::Running,
            performed: self.performed,
            acted: false,
        });
        if !c.is_final {
            self.last_spoken = None;
        }
        self.epoch.claim(c.session);
        self.request_of_the_sentence(work, now, fx);
    }

    /// Everything that is left after `done` goes in one request.
    fn last_of_the_clauses(
        &mut self,
        work: Work,
        done: Vec<String>,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        self.clauses = Clauses::default();
        // What joins it after a pause joins this part.
        if let (Some(s), Work::Noted { text, .. }) = (&mut self.last_spoken, &work) {
            (s.text, s.done, s.performed) = (text.clone(), done, self.performed);
        }
        self.request_of_the_sentence(work, now, fx);
    }

    fn request_of_the_sentence(&mut self, work: Work, now: u64, fx: &mut Vec<Effect>) {
        self.ended_as = None;
        self.final_at_ms = None;
        self.bump_and_void(fx);
        if let Work::Say(text) | Work::Noted { text, .. } = &work {
            self.gate.hear(text, false);
        }
        // The rest of the sentence after a pause still joins it.
        if let Some(s) = &mut self.last_spoken {
            s.command = self.commands;
        }
        self.begin(work, now, fx);
    }
}
