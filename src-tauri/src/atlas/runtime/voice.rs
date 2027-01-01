//! The runtime's inputs from outside the task: voice-bus events (speech start, partials, the speculative
//! guess, the final), the voice connection's status, and desk events for snapshot freshness.

use super::*;

impl Runtime {
    pub(super) fn on_voice(&mut self, ev: SpeechEvent, now: u64, fx: &mut Vec<Effect>) {
        match ev {
            SpeechEvent::SpeechStart { session, .. } => {
                self.early.begin(session);
                if self.killed {
                    return;
                }
                // Nothing is cancelled here: the final decides (a cough has an empty final, and the
                // rest of a sentence joins its first half). A task that is only looked at once more is over.
                self.drop_check(fx);
                self.speech_started = Some((session, now));
                self.speech_refreshes = 0;
                self.speculated = 0;
                self.speculated_text = None;
                // A sheet waits for this very speech ("yes"), so it listens; a running task is not
                // disturbed (no state change, no snapshot request of its own).
                let busy = matches!(self.ui_state, UiState::Thinking | UiState::Acting);
                if self.paused_now() || busy {
                    return;
                }
                self.refresh_frontmost();
                self.emit_state(fx, UiState::Listening);
                if let Some(app) = self.frontmost.clone() {
                    self.request_snapshot(app, fx);
                }
            }
            // Nobody is shown what may be said to somebody else, and nothing is begun on it.
            SpeechEvent::Partial { .. } | SpeechEvent::Speculative { .. }
                if self.task_goes_on() => {}
            SpeechEvent::Partial {
                session,
                committed,
                tentative,
                ts_ms,
                ..
            } => {
                let said = format!("{committed}{tentative}");
                // The user kept talking past the speculated words (more words, or other words in the
                // common prefix): that speculation will not be adopted, so the snapshot may be refreshed
                // again for the real final. Case, punctuation, spacing and a shorter prefix change nothing.
                if matches!(self.speech_started, Some((ss, _)) if ss == session) {
                    let heard = norm_words(&said);
                    if self
                        .speculated_text
                        .as_deref()
                        .is_some_and(|t| heard.len() > t.len() || heard[..] != t[..heard.len()])
                    {
                        self.speculated_text = None;
                    }
                }
                self.early.hear(session, ts_ms, &said, now);
                self.hear_clauses(session, ts_ms, &said, false, now);
                fx.push(Effect::Ui(UiEvent::Transcript {
                    session: Some(session),
                    text: said,
                    stage: TranscriptStage::Partial,
                }));
                self.refresh_snapshot_near_speech_end(session, now, fx);
            }
            SpeechEvent::Speculative {
                session,
                text,
                ts_ms,
                ..
            } => {
                self.hear_clauses(session, ts_ms, &text, true, now);
                self.act_on_clauses(now, fx);
                self.on_speculative(session, &text, now, fx)
            }
            SpeechEvent::Final {
                session,
                text,
                ts_ms,
                ..
            } => {
                self.early.log(session, ts_ms, &text);
                if !self.go_on_after_a_stop(session, &text, now, fx)
                    && !self.finish_clauses(session, ts_ms, &text, now, fx)
                {
                    self.utterance(&text, Some(session), now, fx)
                }
            }
            SpeechEvent::End {
                session, reason, ..
            } => {
                self.early.end(session, reason);
                self.end_clauses(session, reason, fx);
                if self.ui_state == UiState::Listening {
                    self.settle(fx);
                }
            }
            // No microphone, or words that could not be understood: its text is for the user. With "limit" nothing
            // went wrong: the longest request is over, and its words follow.
            SpeechEvent::Error { code, message, .. } => fx.push(Effect::Ui(UiEvent::Say {
                text: message,
                kind: if code == "limit" {
                    SayKind::Say
                } else {
                    SayKind::Error
                },
            })),
        }
    }

    /// The speech part expects the utterance to end as `text`. If the final that follows would
    /// start a planner task on this very screen, say so (`Effect::Speculate`) so the port can warm a
    /// process now. Touches nothing else: no UI event, no epoch, no snapshot, and the snapshot is not
    /// spent, so the final finds the same one. The gates keep every case a speculation could not be
    /// adopted in (or would be wasted in) from making one.
    fn on_speculative(&mut self, session: u64, text: &str, now: u64, fx: &mut Vec<Effect>) {
        let text = text.trim();
        let idle = matches!(self.ui_state, UiState::Idle | UiState::Listening);
        let heard = matches!(self.speech_started, Some((ss, _)) if ss == session);
        if self.killed
            || self.paused_now()
            || !idle
            || !self.book.is_empty()
            || self.turn.is_some()
            || self.planner_active
            || self.choosing.is_some()
            || !heard
            || !self.speculation_available
            // The final will carry a note that no speculation has.
            || self.early.opened_in(session)
            // Or it is done already, or in part.
            || self.clauses.taken_in(session)
            || self.speculated >= MAX_SPECULATIONS
            || text.split_whitespace().count() < 2
            || !final_is_a_command(text)
            || parse_follow_up(text).is_some()
            || (self.name_required && !is_addressed(text))
        {
            return;
        }
        // The rest of the previous command's sentence joins it (see `utterance`): the final will not
        // carry these words alone.
        if self.may_join_the_last() {
            return;
        }
        let Some(snap) = self.usable_snapshot(now) else {
            return;
        };
        if now.saturating_sub(snap.taken_ms) > REFRESH_SNAPSHOT_MS {
            return;
        }
        if !matches!(
            resolve_utterance(text, &snap),
            Resolution::NeedsPlanner | Resolution::NoMatch
        ) {
            return;
        }
        self.speculated += 1;
        self.speculated_text = Some(norm_words(text));
        let memory = self.memory.lines(now);
        fx.push(Effect::Speculate(PlannerRequest {
            msg: text.to_string(),
            model: PlannerModel::Haiku,
            epoch: self.known_epoch,
            snapshot: snap,
            turn: TurnInfo {
                memory,
                ..TurnInfo::default()
            },
        }));
    }

    /// The utterance being heard began so soon after the last command that it may be the rest of its sentence.
    pub(super) fn may_join_the_last(&self) -> bool {
        matches!((&self.last_spoken, self.speech_started), (Some(prev), Some((_, at)))
            if prev.command == self.commands && at.saturating_sub(prev.final_at) <= CONTINUE_MS)
    }

    /// A long sentence outlives the snapshot taken at its `SpeechStart`: by the final it is older than
    /// `Freshness`' limit, and the final waits for a new one. A partial after the first prefetch asks for
    /// a fresh one once the newest is `REFRESH_SNAPSHOT_MS` old. Same rules as `SpeechStart`'s own
    /// prefetch: not while a task runs, not paused or killed, nothing already asked for, and only
    /// after an earlier prefetch (`latest`) and with an app to read. Only for a partial of the utterance
    /// whose `SpeechStart` is the live one (a late partial after its final refreshes nothing), and at most
    /// `MAX_SPEECH_REFRESHES` times per utterance.
    fn refresh_snapshot_near_speech_end(&mut self, session: u64, now: u64, fx: &mut Vec<Effect>) {
        if !matches!(self.speech_started, Some((ss, _)) if ss == session)
            || self.speech_refreshes >= MAX_SPEECH_REFRESHES
            // It is still starting: the final reads it.
            || self.early.opened_in(session)
            // A speculation was made on the newest snapshot: a newer one would make it unadoptable.
            || self.speculated_text.is_some()
        {
            return;
        }
        let busy = matches!(self.ui_state, UiState::Thinking | UiState::Acting);
        let old = self
            .latest
            .as_ref()
            .is_some_and(|s| now.saturating_sub(s.taken_ms) > REFRESH_SNAPSHOT_MS);
        if self.killed || self.paused_now() || busy || self.want_req.is_some() || !old {
            return;
        }
        if let Some(app) = self.frontmost.clone() {
            self.speech_refreshes += 1;
            self.request_snapshot(app, fx);
        }
    }

    pub(super) fn on_voice_status(&mut self, status: VoiceState, fx: &mut Vec<Effect>) {
        self.voice = status;
        if self.voice != VoiceState::Connected {
            self.early = Early::default();
            self.forget_clauses();
        }
        // The voice went away in the middle of an utterance: its end never comes, so nobody is being heard.
        if self.voice != VoiceState::Connected && self.ui_state == UiState::Listening {
            self.speech_started = None;
            self.settle(fx);
            return;
        }
        fx.push(Effect::Ui(UiEvent::State {
            state: self.ui_state,
            voice: self.voice,
            reason: self.reason(),
            target_app: self.target_app(),
        }));
    }

    pub(super) fn on_desk(&mut self, ev: &DeskEvent) {
        let target = self
            .latest
            .as_ref()
            .map(|s| s.app.pid)
            .or_else(|| self.frontmost.as_ref().map(|a| a.pid));
        if let Some(target_pid) = target {
            self.freshness.on_event(
                ev,
                Attribution {
                    target_pid,
                    last_self_action_ms: self.last_self_action_ms,
                },
            );
        }
    }
}
