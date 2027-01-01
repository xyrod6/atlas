//! When to listen, where an utterance begins and ends, and what is said about it. No threads, no clock and no devices:
//! `Listener::hear` takes what happened and when, and gives what to do.
//!
//! - Held: an utterance is everything between `Begin` (the key goes down) and `End` (it is let go) and a short tail after
//!   it. Every sample from the moment the microphone opens belongs to it, so no word is lost to a detector that wakes up
//!   late.
//! - Listening: the microphone stays open, and the detector finds the utterances. Each begins half a second before the
//!   first speech and ends with a pause, which is longer when the words so far go on ("write a mail to").
//! - The model hears the growing utterance again and again, one look at a time, which makes the partials. When it has
//!   been quiet since a look, that look is the final text and is not made twice.
//! - Somebody who speaks for long is heard in parts, each looked at by itself, so a look never takes longer than one at
//!   the longest part. After three minutes the utterance ends by itself: an `Error` with the code `limit` says so at once,
//!   and the text of the three minutes comes as ever.
//! - Nothing was said: no text, however long the key was held. The model sometimes hears a "yeah" in noise, and that
//!   must not answer a question of Atlas.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::detector::Detect;
use crate::event::{EndReason, Event};
use crate::partial::{may_end, Partials};
use crate::{SAMPLE_RATE, WINDOW};

const fn samples(ms: usize) -> usize {
    ms * SAMPLE_RATE / 1_000
}

/// How long the microphone stays open after the key was let go, which most people do during the last sound.
const TAIL_MS: u64 = 150;
/// When it has been quiet for this long the tail is not waited for.
const TAIL_QUIET: usize = samples(160);
/// A look begins at most this often, and when a look takes long, only after one and a half times as long.
const LOOK_EVERY_MS: u64 = 250;
/// Before this much speech a look hears half a word.
const FIRST_LOOK: usize = samples(250);
/// A pause this long is worth a look at once: it may be the end.
const PAUSE: usize = samples(300);
/// A look has heard the last word when it goes this far beyond it.
const AFTER_SPEECH: usize = 2 * WINDOW;
/// The quiet that ends an utterance while listening, and the one after words that go on.
const END_QUIET: usize = samples(800);
const END_QUIET_OPEN: usize = samples(1_600);
/// Sound kept from before the first speech: the detector notices a word a little late.
const LEAD: usize = samples(500);
/// Less speech than this is a click or a cough.
const MIN_SPEECH_WINDOWS: usize = 4;
/// While the key is held somebody means to speak, so a short "no" will do.
const MIN_SPEECH_WINDOWS_HELD: usize = 3;
/// After this much sound a pause ends the part: its words stand, and the looks stay short however long somebody speaks.
const PART: usize = samples(10_000);
/// Without a pause the part is cut here, where it was quietest in the last seconds.
const CUT: usize = samples(16_000);
const CUT_WITHIN: usize = samples(4_000);
/// The longest utterance, about 600 words. A key that is stuck must not keep the microphone open.
const LONGEST: usize = samples(180_000);
/// An open microphone that gives nothing for this long is gone.
const SILENT_DEVICE_MS: u64 = 3_000;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// What a look is about: the utterance, and up to where its sound was heard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub utterance: u64,
    pub end: usize,
}

pub enum Input {
    /// Hold to talk: the key goes down, and up again.
    Begin,
    End,
    /// Throw away what is being said.
    Cancel,
    /// Listening on its own, on or off.
    Listen(bool),
    /// The next sound, 16 kHz.
    Sound(Vec<f32>),
    /// The device went away.
    DeviceLost,
    /// The microphone that was asked for does not open.
    NoMicrophone {
        code: &'static str,
        message: String,
    },
    /// The speech model can be asked now, or never.
    ModelReady,
    NoModel(String),
    Looked {
        look: Look,
        words: Result<String, String>,
    },
    /// Time has gone by.
    Tick,
    Stop,
}

pub enum Order {
    OpenMicrophone,
    CloseMicrophone,
    /// Have the model read this; the answer is `Input::Looked`.
    Look(Look, Vec<f32>),
    Tell(Event),
}

enum Model {
    Loading,
    Ready,
    Failed(String),
}

struct Utterance {
    id: u64,
    seq: u32,
    held: bool,
    /// Its `SpeechStart` was sent.
    told: bool,
    /// The sound of the part that is being heard, whole windows only.
    sound: Vec<f32>,
    /// Samples of the parts before it.
    earlier: usize,
    /// Where in `sound` the first speech begins and the last one ends; equal when there is none.
    speech: (usize, usize),
    speech_windows: usize,
    /// Samples since the last speech.
    quiet: usize,
    /// Where `sound` has to be cut, once the words before that are known.
    cut: Option<usize>,
    /// The words of the parts before it.
    parts: Vec<String>,
    partials: Partials,
    last_partial: (String, String),
    /// The newest look at this part: how far it went, and its words.
    heard: Option<(usize, String)>,
    /// `speech.1` of the pause that was dealt with.
    pause_at: Option<usize>,
    ended_ms: Option<u64>,
}

impl Utterance {
    fn new(held: bool, sound: Vec<f32>) -> Self {
        Self {
            id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            seq: 0,
            held,
            told: false,
            sound,
            earlier: 0,
            speech: (0, 0),
            speech_windows: 0,
            quiet: 0,
            cut: None,
            parts: Vec::new(),
            partials: Partials::default(),
            last_partial: Default::default(),
            heard: None,
            pause_at: None,
            ended_ms: None,
        }
    }

    fn hear(&mut self, window: &[f32], speech: bool) {
        if speech {
            if self.speech.1 == 0 {
                self.speech.0 = self.sound.len();
            }
            self.speech.1 = self.sound.len() + window.len();
            self.speech_windows += 1;
            self.quiet = 0;
        } else {
            self.quiet += window.len();
        }
        self.sound.extend_from_slice(window);
        self.skip_silence();
        if self.cut.is_none() && self.sound.len() >= CUT {
            self.cut = Some(if self.quiet >= PAUSE {
                self.speech.1 + PAUSE
            } else {
                self.quietest()
            });
        }
    }

    /// Silence before the first word of a part is never looked at, so a part begins at most `LEAD` before that word.
    fn skip_silence(&mut self) {
        if self.speech.1 == 0 {
            let spare = self.sound.len().saturating_sub(LEAD);
            self.sound.drain(..spare);
            self.earlier += spare;
        }
    }

    /// The middle of the quietest tenth of a second of the last seconds.
    fn quietest(&self) -> usize {
        let from = self.sound.len().saturating_sub(CUT_WITHIN) / WINDOW * WINDOW;
        let loudness: Vec<f32> = self.sound[from..]
            .chunks(WINDOW)
            .map(|w| w.iter().map(|s| s * s).sum())
            .collect();
        let quietest = loudness
            .windows(3)
            .map(|three| three.iter().sum::<f32>())
            .enumerate()
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(0, |(at, _)| at);
        from + quietest * WINDOW + 3 * WINDOW / 2
    }

    fn has_speech(&self) -> bool {
        let least = if self.held {
            MIN_SPEECH_WINDOWS_HELD
        } else {
            MIN_SPEECH_WINDOWS
        };
        self.speech_windows >= least
    }

    /// Whether the newest look heard everything that was said in this part.
    fn is_heard(&self) -> bool {
        self.speech.1 == 0
            || self.heard.as_ref().is_some_and(|(end, _)| {
                *end >= (self.speech.1 + AFTER_SPEECH).min(self.sound.len())
            })
    }

    /// Whether it has been quiet for a while and a look has heard everything before that.
    fn in_pause(&self) -> bool {
        self.quiet >= PAUSE && self.heard.is_some() && self.is_heard()
    }

    /// What a look at it now would be given: the speech with a little quiet around it.
    fn clip(&self) -> (Look, Vec<f32>) {
        let end = self
            .cut
            .unwrap_or((self.speech.1 + PAUSE).min(self.sound.len()));
        let look = Look {
            utterance: self.id,
            end,
        };
        let begin = self.speech.0.saturating_sub(LEAD);
        (look, self.sound[begin..end].to_vec())
    }

    fn text(&self) -> String {
        let now = self.heard.iter().map(|(_, words)| words.as_str());
        let parts = self.parts.iter().map(String::as_str).chain(now);
        parts
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn looked(&mut self, end: usize, words: String) {
        self.heard = Some((end, words));
        if self.cut == Some(end) {
            self.next_part();
        }
    }

    /// The part that was looked at is over; the sound after it begins the next one.
    fn next_part(&mut self) {
        let Some((end, mut words)) = self.heard.take() else {
            return;
        };
        if self.speech.1 > end {
            // The voice went on here, so a full stop is wrong.
            words.truncate(words.trim_end_matches(['.', '!', '?', '…']).len());
        }
        self.partials.next_part(&words);
        self.parts.push(words);
        self.sound.drain(..end);
        self.earlier += end;
        self.speech = (0, self.speech.1.saturating_sub(end));
        self.pause_at = None;
        self.cut = None;
        self.skip_silence();
    }

    fn event(&mut self, make: impl FnOnce(u64, u32) -> Event) -> Order {
        let event = make(self.id, self.seq);
        self.seq += 1;
        Order::Tell(event)
    }
}

pub struct Listener<D> {
    detector: D,
    model: Model,
    /// The key is held.
    talking: bool,
    listening: bool,
    microphone: bool,
    /// Sound that does not fill a window yet.
    rest: Vec<f32>,
    /// The sound before the next utterance, while listening.
    lead: VecDeque<f32>,
    now: Option<Utterance>,
    /// The key was let go (or listening was switched off): until when the tail goes.
    tail_until: Option<u64>,
    /// Utterances that are over and wait for their text, the oldest first.
    over: VecDeque<Utterance>,
    looking: Option<(Look, u64)>,
    next_look_ms: u64,
    last_sound_ms: u64,
    reopened_ms: Option<u64>,
    /// Milliseconds since 1970, for the events.
    unix_ms: u64,
    orders: Vec<Order>,
}

impl<D: Detect> Listener<D> {
    pub fn new(detector: D) -> Self {
        Self {
            detector,
            model: Model::Loading,
            talking: false,
            listening: false,
            microphone: false,
            rest: Vec::new(),
            lead: VecDeque::new(),
            now: None,
            tail_until: None,
            over: VecDeque::new(),
            looking: None,
            next_look_ms: 0,
            last_sound_ms: 0,
            reopened_ms: None,
            unix_ms: 0,
            orders: Vec::new(),
        }
    }

    pub fn listening(&self) -> bool {
        self.listening
    }

    /// `now_ms` only ever goes up; `unix_ms` is the time of day.
    pub fn hear(&mut self, input: Input, now_ms: u64, unix_ms: u64) -> Vec<Order> {
        self.unix_ms = unix_ms;
        match input {
            Input::Begin => self.begin(now_ms),
            Input::End if self.talking => {
                self.talking = false;
                self.release(now_ms);
            }
            Input::End => {}
            Input::Listen(on) => self.listen(on, now_ms),
            Input::Cancel => self.throw_away(),
            Input::Sound(sound) => self.sound(&sound, now_ms),
            Input::DeviceLost => self.lost(now_ms),
            Input::NoMicrophone { code, message } => {
                self.microphone = false;
                self.fail_listening(code, &message, now_ms);
            }
            Input::ModelReady if matches!(self.model, Model::Failed(_)) => {}
            Input::ModelReady => self.model = Model::Ready,
            Input::NoModel(why) => {
                self.talking = false;
                self.listening = false;
                self.tail_until = None;
                self.over.extend(self.now.take());
                for utterance in std::mem::take(&mut self.over) {
                    self.fail(utterance, "model", &why);
                }
                self.tell_error(None, "model", &why);
                self.model = Model::Failed(why);
            }
            Input::Looked { look, words } => self.looked(look, words, now_ms),
            Input::Tick => {}
            Input::Stop => {
                self.listening = false;
                self.throw_away();
            }
        }
        self.go_on(now_ms);
        std::mem::take(&mut self.orders)
    }

    /// What is due by itself: the end of the tail, a device that fell silent, finished texts, the next look.
    fn go_on(&mut self, now_ms: u64) {
        let quiet = self
            .now
            .as_ref()
            .is_some_and(|u| u.ended_ms.is_some() && u.speech_windows > 0 && u.quiet >= TAIL_QUIET);
        if self.tail_until.is_some_and(|t| now_ms >= t || quiet) {
            self.tail_until = None;
            self.finish_now();
        }
        if self.microphone && now_ms.saturating_sub(self.last_sound_ms) >= SILENT_DEVICE_MS {
            self.lost(now_ms);
        }
        self.keep_microphone(now_ms);
        self.pause();
        self.settle(now_ms);
        self.look(now_ms);
    }

    fn keep_microphone(&mut self, now_ms: u64) {
        let wanted = self.talking || self.listening || self.tail_until.is_some();
        if wanted && !self.microphone {
            self.microphone = true;
            self.last_sound_ms = now_ms;
            self.orders.push(Order::OpenMicrophone);
        } else if !wanted && self.microphone {
            self.microphone = false;
            self.orders.push(Order::CloseMicrophone);
        }
        if !self.microphone {
            self.rest.clear();
            self.lead.clear();
        }
    }

    fn model_failed(&mut self) -> bool {
        let Model::Failed(why) = &self.model else {
            return false;
        };
        let why = why.clone();
        self.tell_error(None, "model", &why);
        true
    }

    fn begin(&mut self, now_ms: u64) {
        if self.talking || self.model_failed() {
            return;
        }
        self.talking = true;
        // The tail of the utterance before, or one that was found while listening.
        if self.tail_until.take().is_some() {
            self.finish_now();
        } else if let Some(other) = self.now.take() {
            self.end(other, EndReason::Cancel);
        }
        self.detector.reset();
        self.rest.clear();
        self.lead.clear();
        self.next_look_ms = now_ms;
        // Before anybody is told, who might take a moment.
        self.keep_microphone(now_ms);
        self.now = Some(Utterance::new(true, Vec::new()));
        self.tell_start();
    }

    fn listen(&mut self, on: bool, now_ms: u64) {
        if on == self.listening || (on && self.model_failed()) {
            return;
        }
        self.listening = on;
        if on {
            if !self.talking && self.tail_until.is_none() {
                self.detector.reset();
            }
        } else if !self.talking && self.tail_until.is_none() {
            // Whoever speaks and then switches it off wants to have been heard.
            self.release(now_ms);
        }
    }

    /// Nobody is meant to speak any more; the microphone stays open for the tail.
    fn release(&mut self, now_ms: u64) {
        match &mut self.now {
            Some(u) if u.told => {
                u.ended_ms = Some(now_ms);
                self.tail_until = Some(now_ms + TAIL_MS);
            }
            _ => self.now = None,
        }
    }

    fn sound(&mut self, sound: &[f32], now_ms: u64) {
        if !self.microphone {
            return;
        }
        self.last_sound_ms = now_ms;
        self.rest.extend_from_slice(sound);
        let whole = self.rest.len() / WINDOW * WINDOW;
        let windows: Vec<f32> = self.rest.drain(..whole).collect();
        for window in windows.chunks(WINDOW) {
            self.window(window, now_ms);
        }
    }

    fn window(&mut self, window: &[f32], now_ms: u64) {
        let speech = self.detector.speech(window);
        let Some(utterance) = &mut self.now else {
            if !self.listening {
                return;
            }
            if speech {
                let mut found = Utterance::new(false, self.lead.drain(..).collect());
                found.hear(window, true);
                self.now = Some(found);
            } else {
                self.lead.extend(window);
                let spare = self.lead.len().saturating_sub(LEAD);
                self.lead.drain(..spare);
            }
            return;
        };
        utterance.hear(window, speech);
        if utterance.told && utterance.earlier + utterance.sound.len() >= LONGEST {
            self.limit(now_ms);
            return;
        }
        if utterance.held {
            return;
        }
        if !utterance.told && utterance.has_speech() {
            self.next_look_ms = now_ms;
            self.tell_start();
            return;
        }
        let enough = if may_end(&utterance.text()) {
            END_QUIET
        } else {
            END_QUIET_OPEN
        };
        if self.tail_until.is_none() && utterance.quiet >= enough {
            utterance.ended_ms = Some(now_ms);
            // The next word may begin right here.
            let quiet = utterance.quiet.min(LEAD);
            let from = utterance.sound.len() - quiet;
            self.lead = utterance.sound[from..].iter().copied().collect();
            self.finish_now();
        }
    }

    /// Three minutes are over. What was said until now is understood as ever.
    fn limit(&mut self, now_ms: u64) {
        self.talking = false;
        self.tail_until = None;
        if let Some(mut utterance) = self.now.take() {
            utterance.ended_ms.get_or_insert(now_ms);
            let message = "Atlas listens for three minutes at most. It goes on with what it heard until then.";
            self.tell_error(Some(&mut utterance), "limit", message);
            self.over.push_back(utterance);
        }
    }

    /// The utterance is over: it waits for its text, or is dropped when nobody was told of it.
    fn finish_now(&mut self) {
        if let Some(utterance) = self.now.take().filter(|u| u.told) {
            self.over.push_back(utterance);
        }
    }

    fn throw_away(&mut self) {
        self.talking = false;
        self.tail_until = None;
        self.over.extend(self.now.take());
        for utterance in std::mem::take(&mut self.over) {
            self.end(utterance, EndReason::Cancel);
        }
        self.rest.clear();
        self.lead.clear();
        self.detector.reset();
    }

    /// The device went away, or gives nothing. Another one may be the system's choice by now, so it is opened once more.
    fn lost(&mut self, now_ms: u64) {
        if !self.microphone {
            return;
        }
        self.microphone = false;
        self.orders.push(Order::CloseMicrophone);
        let again = self
            .reopened_ms
            .is_none_or(|t| now_ms.saturating_sub(t) > 2 * SILENT_DEVICE_MS);
        if again {
            self.reopened_ms = Some(now_ms);
        } else {
            self.fail_listening("microphone", "The microphone gives no sound.", now_ms);
        }
    }

    /// It cannot be listened any more. What was understood so far still counts.
    fn fail_listening(&mut self, code: &str, message: &str, now_ms: u64) {
        let was_on = self.talking || self.listening || self.tail_until.is_some();
        self.talking = false;
        self.listening = false;
        self.tail_until = None;
        match self.now.take() {
            Some(mut utterance) if utterance.told && utterance.has_speech() => {
                utterance.ended_ms.get_or_insert(now_ms);
                self.over.push_back(utterance);
                self.tell_error(None, code, message);
            }
            Some(utterance) if utterance.told => self.fail(utterance, code, message),
            _ if was_on => self.tell_error(None, code, message),
            _ => {}
        }
    }

    /// Hands out the texts that are complete, in the order in which they were spoken.
    fn settle(&mut self, now_ms: u64) {
        while let Some(first) = self.over.front() {
            if first.has_speech() && !first.is_heard() {
                return;
            }
            let Some(mut utterance) = self.over.pop_front() else {
                return;
            };
            let text = utterance.text();
            if !utterance.has_speech() || text.is_empty() {
                self.end(utterance, EndReason::Empty);
                continue;
            }
            let ts_ms = self.unix_ms;
            let waited = utterance.ended_ms.map(|t| now_ms.saturating_sub(t) as u32);
            let told = utterance.event(|session, seq| Event::Final {
                session,
                seq,
                ts_ms,
                text,
                stop_to_text_ms: waited,
            });
            self.orders.push(told);
            self.end(utterance, EndReason::Final);
        }
    }

    /// Starts the next look, when one is worth it. What is over goes first.
    fn look(&mut self, now_ms: u64) {
        if self.looking.is_some() || !matches!(self.model, Model::Ready) {
            return;
        }
        let waiting = self.over.front();
        let growing = self.now.as_ref().filter(|u| {
            if u.cut.is_some() {
                return true;
            }
            let due = if u.ended_ms.is_some() {
                // In the tail, a look that will have to be made again only costs time.
                u.quiet >= AFTER_SPEECH
            } else {
                let begun = u.speech.1 - u.speech.0 >= FIRST_LOOK;
                u.quiet >= PAUSE || (begun && now_ms >= self.next_look_ms)
            };
            due && u.told && u.has_speech() && !u.is_heard()
        });
        if let Some(utterance) = waiting.or(growing) {
            let (look, clip) = utterance.clip();
            self.looking = Some((look, now_ms));
            self.orders.push(Order::Look(look, clip));
        }
    }

    fn looked(&mut self, look: Look, words: Result<String, String>, now_ms: u64) {
        let Some((_, began)) = self.looking.take_if(|(asked, _)| *asked == look) else {
            return;
        };
        let took = now_ms.saturating_sub(began);
        self.next_look_ms = began + LOOK_EVERY_MS.max(took + took / 2);
        let over = self.over.iter().position(|u| u.id == look.utterance);
        let words = match (words, over) {
            (Ok(words), None) => words,
            (Ok(words), Some(at)) => {
                self.over[at].looked(look.end, words);
                return;
            }
            (Err(why), over) => {
                let failed = match over {
                    Some(at) => self.over.remove(at),
                    None => self.now.take_if(|u| u.id == look.utterance),
                };
                if let Some(utterance) = failed {
                    self.fail(utterance, "speech", &why);
                }
                return;
            }
        };
        // It may have been thrown away in the meantime.
        let Some(utterance) = self.now.as_mut().filter(|u| u.id == look.utterance) else {
            return;
        };
        utterance.looked(look.end, words);
        if !utterance.in_pause() {
            self.partial(false);
        }
    }

    /// A pause has begun, and a look has heard everything before it: the last word counts, and this may be all.
    fn pause(&mut self) {
        let ts_ms = self.unix_ms;
        let Some(utterance) = self.now.as_mut().filter(|u| u.in_pause()) else {
            return;
        };
        if utterance.pause_at.replace(utterance.speech.1) == Some(utterance.speech.1) {
            return;
        }
        let text = utterance.text();
        self.partial(true);
        let Some(utterance) = &mut self.now else {
            return;
        };
        if !text.is_empty() && may_end(&text) {
            let told = utterance.event(|session, seq| Event::Speculative {
                session,
                seq,
                ts_ms,
                text,
            });
            self.orders.push(told);
        }
        if utterance.sound.len() >= PART {
            utterance.next_part();
        }
    }

    /// Tells what the newest look heard, if that is news.
    fn partial(&mut self, quiet: bool) {
        let ts_ms = self.unix_ms;
        let Some(utterance) = &mut self.now else {
            return;
        };
        let Some((_, words)) = &utterance.heard else {
            return;
        };
        let partial = utterance.partials.hear(words, quiet);
        if partial != utterance.last_partial && partial != Default::default() {
            utterance.last_partial = partial.clone();
            let (committed, tentative) = partial;
            let told = utterance.event(|session, seq| Event::Partial {
                session,
                seq,
                ts_ms,
                committed,
                tentative,
            });
            self.orders.push(told);
        }
    }

    fn tell_start(&mut self) {
        let ts_ms = self.unix_ms;
        if let Some(utterance) = &mut self.now {
            utterance.told = true;
            let told = utterance.event(|session, seq| Event::SpeechStart {
                session,
                seq,
                ts_ms,
            });
            self.orders.push(told);
        }
    }

    /// The last event of an utterance, if anybody was told of its first.
    fn end(&mut self, mut utterance: Utterance, reason: EndReason) {
        let ts_ms = self.unix_ms;
        if utterance.told {
            let told = utterance.event(|session, seq| Event::End {
                session,
                seq,
                ts_ms,
                reason,
            });
            self.orders.push(told);
        }
    }

    fn fail(&mut self, mut utterance: Utterance, code: &str, message: &str) {
        if utterance.told {
            self.tell_error(Some(&mut utterance), code, message);
        }
        self.end(utterance, EndReason::Error);
    }

    fn tell_error(&mut self, utterance: Option<&mut Utterance>, code: &str, message: &str) {
        let (ts_ms, code, message) = (self.unix_ms, code.to_string(), message.to_string());
        let make = |session, seq| Event::Error {
            session,
            seq,
            ts_ms,
            code,
            message,
        };
        self.orders.push(match utterance {
            Some(u) => u.event(|session, seq| make(Some(session), seq)),
            None => Order::Tell(make(None, 0)),
        });
    }
}

#[cfg(test)]
mod tests;
