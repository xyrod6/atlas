//! The early open: an app named first in a sentence is opened while the user is still speaking.
//! It is always `Action::OpenApp` with no snapshot behind it, so no button can be pressed.

use super::super::resolver::{has_press_label, parse_early_open, parse_open_first, OpenFirst};
use super::super::speech::{EndReason, PARTIAL_STABLE_MS};
use super::super::target::{names_app, names_app_or_short};
use super::*;

/// How long something has been heard unchanged. The wait counts from the first tick after the words came:
/// a partial may have waited behind a screen read.
#[derive(Clone, Copy, Debug)]
pub(super) struct Stood {
    heard: u64,
    since: Option<u64>,
}

impl Stood {
    pub(super) fn new(heard: u64) -> Stood {
        Stood { heard, since: None }
    }

    /// Asked on every tick.
    pub(super) fn long_enough(&mut self, now: u64) -> bool {
        if self.since.is_none() && now > self.heard {
            self.since = Some(now);
        }
        self.since
            .is_some_and(|s| now.saturating_sub(s) >= PARTIAL_STABLE_MS)
    }
}

#[derive(Clone, Debug)]
struct Wish {
    session: u64,
    said: OpenFirst,
    addressed: bool,
    app: Stood,
    /// The first word after the "and": a half-heard one needs time to be finished ("do" was "don't").
    word: Stood,
    /// By the runtime's clock; `heard_ts` by that of the voice events.
    heard: u64,
    heard_ts: u64,
}

#[derive(Clone, Debug)]
pub(super) struct OpenedEarly {
    name: String,
    failed: bool,
}

impl OpenedEarly {
    /// Whether the sentence asks for more than this app. `None`: it does not begin with opening it, or it failed.
    pub(super) fn more_in(&self, text: &str) -> Option<bool> {
        parse_open_first(text)
            .filter(|o| !self.failed && names_app_or_short(&o.name, &self.name))
            .map(|o| !o.rest.is_empty())
    }

    pub(super) fn what(&self) -> String {
        format!("Open {}", clip(&self.name))
    }

    pub(super) fn is_called(&self, front: &str) -> bool {
        names_app(&self.name, front)
    }

    pub(super) fn note(&self, front: &str) -> String {
        let what = self.what();
        if self.is_called(front) {
            format!("{OPENED_EARLY} {what} -> delivered_verified. Do not do it again; do only the rest of the request")
        } else {
            format!("{what} was sent while the user was still speaking, but the app was not seen in front: look whether it is, open it only if it is not, then do the rest of the request")
        }
    }
}

#[derive(Clone, Debug)]
struct Opening {
    session: u64,
    id: u64,
    /// By the clock of the voice events.
    ts_ms: u64,
    app: OpenedEarly,
}

#[derive(Debug, Default)]
pub(super) struct Early {
    /// With an earlier one still open, its final would find another app in front than the one it was said to.
    speaking: Vec<u64>,
    /// This utterance has had its one early open, or may not have one.
    tried: bool,
    wish: Option<Wish>,
    opened: Option<Opening>,
}

impl Early {
    pub(super) fn begin(&mut self, session: u64) {
        self.speaking.push(session);
        self.tried = false;
        self.wish = None;
    }

    /// Sentences are transcribed in order, so those before this one are over too. A cancel does not wait for
    /// its turn and says nothing about them.
    pub(super) fn end(&mut self, session: u64, reason: EndReason) {
        self.speaking
            .retain(|s| *s != session && (*s > session || reason == EndReason::Cancel));
    }

    pub(super) fn forget(&mut self) {
        self.tried = true;
        self.wish = None;
        self.opened = None;
    }

    pub(super) fn opened_in(&self, session: u64) -> bool {
        self.opened.as_ref().is_some_and(|o| o.session == session)
    }

    pub(super) fn opened_by(&self, text: &str) -> Option<(OpenedEarly, u64)> {
        let o = self.opened.as_ref()?;
        (o.app.more_in(text) == Some(false)).then(|| (o.app.clone(), o.ts_ms))
    }

    /// Someone is speaking, or a final is still to come.
    pub(super) fn hears(&self) -> bool {
        !self.speaking.is_empty()
    }

    pub(super) fn only_hears(&self, session: u64) -> bool {
        self.speaking == [session]
    }

    pub(super) fn take_for(&mut self, session: Option<u64>) -> Option<OpenedEarly> {
        self.opened
            .take_if(|o| Some(o.session) == session)
            .map(|o| o.app)
    }

    /// `false`: the perform `id` was not the early open.
    pub(super) fn ended(&mut self, id: u64, disposition: Disposition) -> bool {
        match &mut self.opened {
            Some(o) if o.id == id => {
                o.app.failed = disposition == Disposition::NotDelivered;
                true
            }
            _ => false,
        }
    }

    pub(super) fn hear(&mut self, session: u64, ts_ms: u64, said: &str, now: u64) {
        if self.tried {
            return;
        }
        let before = self.wish.take().filter(|w| w.session == session);
        self.wish = parse_early_open(said).map(|open| {
            let before = before.filter(|w| names_app(&open.name, &w.said.name));
            let same_word = |w: &Wish| w.said.rest.first() == open.rest.first();
            Wish {
                session,
                addressed: is_addressed(said),
                app: before.as_ref().map_or(Stood::new(now), |w| w.app),
                word: before.filter(same_word).map_or(Stood::new(now), |w| w.word),
                said: open,
                heard: now,
                heard_ts: ts_ms,
            }
        });
    }

    fn ready(&mut self, now: u64) -> Option<Wish> {
        let w = self.wish.as_mut()?;
        let (app, word) = (w.app.long_enough(now), w.word.long_enough(now));
        let word = match w.said.rest.len() {
            0 => false,
            1 => word,
            _ => true,
        };
        (app && word).then(|| w.clone())
    }

    /// Privacy: no words are logged.
    pub(super) fn log(&self, session: u64, final_ts_ms: u64, text: &str) {
        let Some(o) = self.opened.as_ref().filter(|o| o.session == session) else {
            return;
        };
        crate::atlas::logfile::line(&format!(
            "[atlas] early open ms_before_final={} same={}",
            final_ts_ms.saturating_sub(o.ts_ms),
            o.app.more_in(text).is_some()
        ));
    }
}

impl Runtime {
    /// Only a tick calls this: by then every partial that has arrived was heard.
    pub(super) fn open_early(&mut self, now: u64, fx: &mut Vec<Effect>) {
        let Some(w) = self.early.ready(now) else {
            return;
        };
        // "go to Calendar" may mean a place in the app in front: only a fresh read of its whole screen can tell.
        let unread =
            |rt: &Runtime| w.said.place && !rt.usable_snapshot(now).is_some_and(|s| s.complete);
        if !self.may_open_early(&w) || unread(self) {
            return;
        }
        // From here on it is decided once: the probes cost too much for every tick.
        self.early.wish = None;
        self.early.tried = true;
        let app = self.early_probe.as_ref();
        let Some(app) = app.and_then(|p| p(&w.said.name, w.said.article)) else {
            return;
        };
        self.refresh_frontmost();
        // A denied app: the final says so.
        if unread(self) || self.opens_denied_app(&app) {
            return;
        }
        if let Some(front) = &self.frontmost {
            let screen = self.latest.as_ref().filter(|s| s.app.pid == front.pid);
            if names_app(&app, &front.name)
                || screen.is_some_and(|s| has_press_label(s, &w.said.name))
            {
                return;
            }
        }
        // The final writes the memory line, with the whole sentence.
        (self.local_user, self.local_slot, self.local_carry) = (None, None, None);
        self.open_without_target(app.clone(), OPEN_EARLY, self.known_epoch, now, fx);
        self.early.opened = self.inflight.map(|f| Opening {
            session: w.session,
            id: f.id,
            ts_ms: w.heard_ts + now.saturating_sub(w.heard),
            app: OpenedEarly {
                name: app,
                failed: false,
            },
        });
    }

    fn may_open_early(&self, w: &Wish) -> bool {
        !self.killed
            && !self.paused_now()
            && self.cell.may_act()
            && matches!(self.ui_state, UiState::Idle | UiState::Listening)
            && self.book.is_empty()
            && self.choosing.is_none()
            && self.asked.is_none()
            && !self.is_busy()
            && matches!(self.speech_started, Some((s, _)) if s == w.session)
            && self.early.only_hears(w.session)
            && (w.addressed || !self.name_required)
            && !self.may_join_the_last()
    }
}
