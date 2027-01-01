//! The only way to ask Atlas for something: the microphone. It is closed in every mode while the screen is locked.
//! The sound becomes text on this Mac and is then gone: it is never written down and never sent. The log says when and
//! why it opens, closes or stays closed, never what was said.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use atlas_install::{Installer, Status as ModelStatus};
use serde::Serialize;
use serde_json::Value;

use crate::atlas::logfile;
use crate::atlas::runtime::VoiceState;
use crate::atlas::speech::{EndReason, SpeechEvent, TOO_LONG};
use crate::atlas::usage::SETTINGS_FILE;
use crate::shortcut::Shortcut;
use crate::support::{read_object, write_object};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Microphone {
    Granted,
    Denied,
    Undetermined,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Off,
    #[default]
    Hold,
    Toggle,
    Always,
}

/// Why nobody can be talking to Atlas: `always` waits until it is over. One bit each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Away {
    Asleep = 1,
    ScreenOff = 2,
    OtherUser = 4,
    Locked = 8,
    /// The speech model is being deleted.
    NoModel = 16,
    Quitting = 32,
}

impl Away {
    fn word(self) -> &'static str {
        match self {
            Away::Asleep => "asleep",
            Away::ScreenOff => "screen off",
            Away::OtherUser => "other user",
            Away::Locked => "locked",
            Away::NoModel => "no model",
            Away::Quitting => "quitting",
        }
    }
}

impl Mode {
    fn parse(s: &str) -> Option<Mode> {
        Some(match s {
            "off" => Mode::Off,
            "hold" => Mode::Hold,
            "toggle" => Mode::Toggle,
            "always" => Mode::Always,
            _ => return None,
        })
    }

    fn has_key(self) -> bool {
        matches!(self, Mode::Hold | Mode::Toggle)
    }

    pub fn word(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Hold => "hold",
            Mode::Toggle => "toggle",
            Mode::Always => "always",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
    /// How loud it is, 0 to 1.
    Level(f32),
    Event(SpeechEvent),
}

pub type Hear = Box<dyn Fn(Heard) + Send + Sync>;

/// Microphone, and speech to text on this Mac.
pub trait Ear: Send + Sync {
    fn microphone(&self) -> Microphone;
    /// Has macOS ask the user, once; the answer shows in `microphone`.
    fn request_microphone(&self);
    /// Opens the microphone until the returned value is finished or dropped. `hold`: all of it is one request, from now
    /// to `finish`. Otherwise a pause ends a request, and the next words begin another.
    fn open(&self, model: &Path, hold: bool, hear: Hear) -> Result<Box<dyn Open>, String>;
    /// Gets ready ahead of need: the first request should not wait for the model.
    fn warm(&self, _model: &Path) {}
    fn forget(&self) {}
}

pub trait SpeechModel: Send + Sync {
    fn status(&self) -> ModelStatus;
    fn is_ready(&self) -> bool;
    fn dir(&self) -> &Path;
    fn install(&self);
    fn cancel(&self);
    fn remove(&self) -> Result<(), String>;
    fn on_change(&self, tell: atlas_install::Tell);
}

impl SpeechModel for Installer {
    fn status(&self) -> ModelStatus {
        self.status()
    }
    fn is_ready(&self) -> bool {
        self.is_ready()
    }
    fn dir(&self) -> &Path {
        self.dir()
    }
    fn install(&self) {
        self.install();
    }
    fn cancel(&self) {
        self.cancel();
    }
    fn remove(&self) -> Result<(), String> {
        self.remove().map(|_| ())
    }
    fn on_change(&self, tell: atlas_install::Tell) {
        self.on_change(tell);
    }
}

/// An open microphone. Dropping it closes it, and nothing more is heard.
pub trait Open: Send {
    /// Closes the microphone; what was said until now still becomes a `Final`.
    fn finish(self: Box<Self>);
}

#[derive(Clone, Debug)]
pub enum Told {
    Status(Status),
    Level {
        level: f32,
        text: String,
    },
    /// A request could not be taken: one plain sentence.
    Cannot(String),
}

pub type Tell = Arc<dyn Fn(Told) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Status {
    #[serde(flatten)]
    pub model: ModelStatus,
    pub microphone: Microphone,
    pub mode: Mode,
    pub shortcut: String,
    pub listening: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum For {
    Requests,
    Test,
}

/// To the engine, and `None` once that has ended. The ear keeps the way to whoever listened last, and the engine waits
/// for the end of the line, so it is the line itself that is cut, for everybody who has it.
type Line = Arc<Mutex<Option<Sender<SpeechEvent>>>>;

struct Now {
    mode: Mode,
    shortcut: Shortcut,
    open: Option<(For, Box<dyn Open>)>,
    line: Option<Line>,
    /// The bits of `Away`.
    away: u8,
    /// Why it stays closed in `always`, as the log was last told.
    stays_closed: &'static str,
}

/// A sentence for the user, and the word for the log.
type Cannot = (&'static str, String);

fn log_closed(why: &str) {
    logfile::line(&format!("[atlas-voice] microphone closed why={why}"));
}

/// `words`, where they are known: how many.
pub fn log_dropped(why: &str, words: Option<usize>) {
    let words = words.map_or(String::new(), |n| format!(" words={n}"));
    logfile::line(&format!("[atlas-voice] utterance dropped why={why}{words}"));
}

/// In `always` nobody presses a key after the microphone has failed, so it is tried again: after 2 seconds, then 4, up
/// to a minute, until something is heard.
#[derive(Default)]
struct Failures {
    in_a_row: u32,
    last: Option<Instant>,
}

impl Failures {
    fn wait(&self) -> bool {
        let pause = Duration::from_secs((1 << self.in_a_row.min(6)).min(60));
        self.last.is_some_and(|at| at.elapsed() < pause)
    }

    /// Whether it is the first, which the user is told.
    fn one_more(&mut self) -> bool {
        self.in_a_row += 1;
        self.last = Some(Instant::now());
        self.in_a_row == 1
    }
}

/// A test that is forgotten does not leave the microphone open.
const TEST_MOST: Duration = Duration::from_secs(60);
/// How long the answer about the microphone and the model is taken for granted by `state`, which is asked many times a second.
const ASK_AGAIN: Duration = Duration::from_secs(1);

pub struct Voice {
    me: Weak<Voice>,
    dir: PathBuf,
    ear: Arc<dyn Ear>,
    pub model: Box<dyn SpeechModel>,
    now: Mutex<Now>,
    tell: Arc<Mutex<Tell>>,
    /// The next free number of an utterance. Each opening counts from there, so numbers only go up.
    next: Arc<AtomicU64>,
    /// Goes up with each test: an old test's clock does not close a new one.
    tests: AtomicU64,
    /// How often the microphone was opened: trouble with an earlier opening does not close a later one.
    openings: Arc<AtomicU64>,
    ready: Mutex<Option<(Instant, bool)>>,
    failures: Arc<Mutex<Failures>>,
    locked: Mutex<Locked>,
}

/// Whether the screen is locked or nobody is logged in at it, as of now.
pub type Locked = Arc<dyn Fn() -> bool + Send + Sync>;

/// There is no engine that would take a request; whoever shows it knows why (`shell::why_not`).
pub const NOT_RUNNING: &str = "Atlas is not running.";
pub const MODE: &str = "voice_mode";
const SHORTCUT: &str = "voice_shortcut";

fn load(dir: &Path) -> (Mode, Shortcut) {
    let all = read_object(&dir.join(SETTINGS_FILE)).unwrap_or_default();
    let text = |key: &str| all.get(key).and_then(Value::as_str);
    (
        text(MODE).and_then(Mode::parse).unwrap_or_default(),
        text(SHORTCUT)
            .and_then(|s| Shortcut::parse(s).ok())
            .unwrap_or_default(),
    )
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn from(ev: SpeechEvent, base: u64) -> SpeechEvent {
    use SpeechEvent::*;
    let mut ev = ev;
    match &mut ev {
        SpeechStart { session, .. }
        | Partial { session, .. }
        | Final { session, .. }
        | End { session, .. }
        | Speculative { session, .. } => *session += base,
        Error { session, .. } => {
            if let Some(s) = session {
                *s += base;
            }
        }
    }
    ev
}

/// Why the ear listens no more, if `heard` says so. The other errors are about one utterance.
fn trouble(heard: &Heard) -> Option<&str> {
    match heard {
        Heard::Event(SpeechEvent::Error { code, message, .. }) => {
            matches!(code.as_str(), "microphone" | "permission" | "model")
                .then_some(message.as_str())
        }
        _ => None,
    }
}

fn session_of(ev: &SpeechEvent) -> Option<u64> {
    use SpeechEvent::*;
    match ev {
        SpeechStart { session, .. }
        | Partial { session, .. }
        | Final { session, .. }
        | End { session, .. }
        | Speculative { session, .. } => Some(*session),
        Error { session, .. } => *session,
    }
}

impl Voice {
    /// `dir` is the data folder. Nothing is opened or asked yet.
    pub fn new(dir: &Path, ear: Arc<dyn Ear>, model: Box<dyn SpeechModel>) -> Arc<Voice> {
        let (mode, shortcut) = load(dir);
        Arc::new_cyclic(|me| Voice {
            me: me.clone(),
            dir: dir.to_path_buf(),
            ear,
            model,
            now: Mutex::new(Now {
                mode,
                shortcut,
                open: None,
                line: None,
                away: 0,
                stays_closed: "",
            }),
            tell: Arc::new(Mutex::new(Arc::new(|_| {}))),
            next: Arc::new(AtomicU64::new(1)),
            tests: AtomicU64::new(0),
            openings: Arc::default(),
            ready: Mutex::new(None),
            failures: Arc::default(),
            locked: Mutex::new(Arc::new(|| false)),
        })
    }

    /// Who stands before a locked Mac may not tell Atlas anything: no microphone opens while `locked`, in any mode.
    pub fn locked_by(&self, locked: Locked) {
        *lock(&self.locked) = locked;
    }

    fn is_locked(&self) -> bool {
        let locked = lock(&self.locked).clone();
        locked()
    }

    pub fn on_change(&self, tell: Tell) {
        *lock(&self.tell) = tell;
    }

    fn tell(&self, what: Told) {
        let tell = lock(&self.tell).clone();
        tell(what);
    }

    pub fn tell_status(&self) {
        self.tell(Told::Status(self.status()));
    }

    pub fn microphone(&self) -> Microphone {
        self.ear.microphone()
    }

    pub fn request_microphone(&self) {
        self.ear.request_microphone();
    }

    /// Whether it listens only while the shortcut is held: then nobody is heard without the person wanting it.
    /// Only then a spoken yes approves something.
    pub fn listens_only_while_held(&self) -> bool {
        lock(&self.now).mode == Mode::Hold
    }

    pub fn status(&self) -> Status {
        let model = self.model.status();
        let microphone = self.microphone();
        let now = lock(&self.now);
        Status {
            model,
            microphone,
            mode: now.mode,
            shortcut: now.shortcut.to_string(),
            listening: now.open.is_some(),
        }
    }

    pub fn shortcut(&self) -> Option<Shortcut> {
        let now = lock(&self.now);
        now.mode.has_key().then(|| now.shortcut.clone())
    }

    pub fn warm(&self) {
        if self.model.is_ready() && lock(&self.now).mode != Mode::Off {
            self.ear.warm(self.model.dir());
        }
    }

    pub fn remove_model(&self) -> Result<(), String> {
        self.away(Away::NoModel, true);
        self.ear.forget();
        let removed = self.model.remove();
        self.away(Away::NoModel, false);
        removed
    }

    pub fn state(&self) -> VoiceState {
        if lock(&self.now).mode == Mode::Off {
            return VoiceState::Absent;
        }
        let mut ready = lock(&self.ready);
        let granted = match *ready {
            Some((at, granted)) if at.elapsed() < ASK_AGAIN => granted,
            _ => {
                let granted = self.microphone() == Microphone::Granted && self.model.is_ready();
                *ready = Some((Instant::now(), granted));
                granted
            }
        };
        if granted {
            VoiceState::Connected
        } else {
            VoiceState::Absent
        }
    }

    /// `register` gives the shortcut to macOS; when it refuses, all stays as it was.
    pub fn set(
        &self,
        mode: &str,
        shortcut: &str,
        register: impl FnOnce(Option<&Shortcut>) -> Result<(), String>,
    ) -> Result<(), String> {
        let mode = Mode::parse(mode).ok_or("This way of listening is not known.")?;
        let shortcut = Shortcut::parse(shortcut)?;
        let path = self.dir.join(SETTINGS_FILE);
        let mut all = read_object(&path)?;
        register(mode.has_key().then_some(&shortcut))?;
        all.insert(MODE.into(), mode.word().into());
        all.insert(SHORTCUT.into(), shortcut.to_string().into());
        write_object(&path, all)?;
        let was = {
            let mut now = lock(&self.now);
            (now.mode, now.shortcut) = (mode, shortcut);
            now.open.take()
        };
        if was.is_some() {
            log_closed("settings");
        }
        drop(was);
        *lock(&self.failures) = Failures::default();
        if !self.listen() {
            self.tell_status();
        }
        Ok(())
    }

    /// Something began or ended that keeps people from talking to Atlas. When it begins, the microphone closes at once.
    pub fn away(&self, why: Away, on: bool) {
        let was = {
            let mut now = lock(&self.now);
            let before = now.away;
            now.away = if on {
                before | why as u8
            } else {
                before & !(why as u8)
            };
            now.away != before
        };
        if on {
            self.close(why.word());
        } else if was {
            *lock(&self.failures) = Failures::default();
        }
    }

    /// To be called about every second. A microphone that is open closes when the screen gets locked.
    /// Returns whether the screen is locked.
    pub fn keep_listening(&self) -> bool {
        let locked = self.is_locked();
        self.away(Away::Locked, locked);
        if !locked {
            self.listen();
        }
        locked
    }

    fn listen(&self) -> bool {
        let opened = {
            let mut now = lock(&self.now);
            if now.mode != Mode::Always || now.open.is_some() {
                now.stays_closed = "";
                return false;
            }
            let why = if now.away != 0 {
                "nobody is here"
            } else if now.line.is_none() {
                "atlas off"
            } else if lock(&self.failures).wait() {
                "it failed a moment ago"
            } else if self.microphone() != Microphone::Granted {
                "no permission"
            } else if !self.model.is_ready() {
                "no model"
            } else {
                ""
            };
            if !why.is_empty() {
                if why != now.stays_closed {
                    logfile::line(&format!("[atlas-voice] microphone stays closed why={why}"));
                }
                now.stays_closed = why;
                return false;
            }
            self.open(&mut now, For::Requests, false)
        };
        match opened {
            Ok(()) => self.tell_status(),
            Err(why) => {
                if lock(&self.failures).one_more() {
                    self.tell(Told::Cannot(why));
                }
                return false;
            }
        }
        true
    }

    /// The engine listens from now on. A later call replaces the earlier line.
    pub fn connect(&self) -> Receiver<SpeechEvent> {
        let (tx, rx) = channel();
        let line = Arc::new(Mutex::new(Some(tx)));
        if let Some(old) = lock(&self.now).line.replace(line) {
            *lock(&old) = None;
        }
        rx
    }

    pub fn disconnect(&self) {
        if let Some(line) = lock(&self.now).line.take() {
            *lock(&line) = None;
        }
        self.close("atlas off");
    }

    pub fn stop(&self) {
        self.away(Away::Quitting, true);
        self.ear.forget();
    }

    /// The microphone closes at once, and what was being said is thrown away. `why` is for the log.
    pub fn close(&self, why: &str) {
        let was = lock(&self.now).open.take();
        if was.is_some() {
            log_closed(why);
            drop(was);
            self.tell_status();
        }
    }

    pub fn shortcut_pressed(&self, down: bool) {
        let mut now = lock(&self.now);
        let (mode, why) = (now.mode, now.open.as_ref().map(|o| o.0));
        match (mode, down, why) {
            // During a test the microphone belongs to the test.
            (Mode::Off | Mode::Always, ..) | (_, _, Some(For::Test)) => {}
            (Mode::Hold, true, None) | (Mode::Toggle, true, None) => {
                let opened = self.open(&mut now, For::Requests, mode == Mode::Hold);
                drop(now);
                match opened {
                    Ok(()) => self.tell_status(),
                    Err(why) => self.tell(Told::Cannot(why)),
                }
            }
            (Mode::Hold, false, Some(_)) | (Mode::Toggle, true, Some(_)) => {
                let was = now.open.take();
                drop(now);
                log_closed(if down { "pressed again" } else { "released" });
                if let Some((_, open)) = was {
                    open.finish();
                }
                self.tell_status();
            }
            // Held keys repeat; letting go means nothing to a toggle.
            _ => {}
        }
    }

    pub fn test(self: &Arc<Self>, on: bool) -> Result<(), String> {
        let test = self.tests.fetch_add(1, Ordering::SeqCst) + 1;
        let was = {
            let mut now = lock(&self.now);
            let was = now.open.take_if(|(why, _)| on || *why == For::Test);
            if on {
                if was.is_some() {
                    log_closed("test");
                }
                // The one before it closes first.
                drop(was);
                self.open(&mut now, For::Test, false)?;
                None
            } else {
                if was.is_some() {
                    log_closed("test over");
                }
                was
            }
        };
        drop(was);
        self.tell_status();
        if on {
            let me = Arc::downgrade(self);
            std::thread::spawn(move || {
                std::thread::sleep(TEST_MOST);
                if let Some(me) = me.upgrade() {
                    if me.tests.load(Ordering::SeqCst) == test {
                        let _ = me.test(false);
                    }
                }
            });
        }
        Ok(())
    }

    fn open(&self, now: &mut Now, why: For, hold: bool) -> Result<(), String> {
        let word = match why {
            For::Test => "test",
            For::Requests => now.mode.word(),
        };
        match self.try_open(now, why, hold) {
            Ok(()) => {
                logfile::line(&format!("[atlas-voice] microphone open why={word}"));
                Ok(())
            }
            Err((code, sentence)) => {
                logfile::line(&format!(
                    "[atlas-voice] microphone not opened for={word} why={code}"
                ));
                Err(sentence)
            }
        }
    }

    fn try_open(&self, now: &mut Now, why: For, hold: bool) -> Result<(), Cannot> {
        if self.is_locked() {
            let locked = "Atlas does not listen while the screen is locked.";
            return Err(("locked", locked.into()));
        }
        match self.microphone() {
            Microphone::Granted => {}
            Microphone::Undetermined => {
                self.ear.request_microphone();
                return Err((
                    "not asked yet",
                    "Atlas needs the microphone to hear you.".into(),
                ));
            }
            Microphone::Denied => {
                return Err((
                    "no permission",
                    "Atlas may not use the microphone. Allow it in System Settings.".into(),
                ));
            }
        }
        if !self.model.is_ready() {
            return Err(("no model", "The speech model is not installed yet.".into()));
        }
        let opening = self.openings.fetch_add(1, Ordering::SeqCst) + 1;
        let me = self.me.clone();
        let ended = move || {
            if let Some(me) = me.upgrade() {
                if me.openings.load(Ordering::SeqCst) == opening {
                    me.close("it failed");
                }
            }
        };
        let hear: Hear = match why {
            For::Requests => {
                let line = (now.line.clone()).ok_or(("atlas off", NOT_RUNNING.to_string()))?;
                let (base, next) = (self.next.load(Ordering::SeqCst), self.next.clone());
                let failures = (now.mode == Mode::Always).then(|| self.failures.clone());
                let locked = lock(&self.locked).clone();
                Box::new(move |heard| {
                    // While a key is held, letting go of it is the end.
                    let over = !hold && trouble(&heard).is_some();
                    let Heard::Event(ev) = heard else { return };
                    if let Some(failures) = &failures {
                        if over {
                            if !lock(failures).one_more() {
                                return ended();
                            }
                        } else if matches!(ev, SpeechEvent::SpeechStart { .. }) {
                            *lock(failures) = Failures::default();
                        }
                    }
                    match &ev {
                        SpeechEvent::Final { .. } if ev.too_long() => {
                            log_dropped("too long", None);
                        }
                        SpeechEvent::Final { text, .. } if locked() => {
                            log_dropped("locked", Some(text.split_whitespace().count()));
                        }
                        SpeechEvent::End { reason, .. } => match reason {
                            EndReason::Final => {}
                            EndReason::Empty => log_dropped("no words in it", None),
                            EndReason::Cancel => log_dropped("the microphone closed", None),
                            EndReason::Error => log_dropped("not understood", None),
                        },
                        _ => {}
                    }
                    let ev = match ev {
                        // Dropped, but not without a word.
                        SpeechEvent::Final {
                            session,
                            seq,
                            ts_ms,
                            ..
                        } if ev.too_long() => SpeechEvent::Error {
                            session: Some(session),
                            seq,
                            ts_ms,
                            code: "too_long".to_string(),
                            message: TOO_LONG.to_string(),
                        },
                        ev if ev.too_long() => return,
                        ev => ev,
                    };
                    // Said before, understood after.
                    let request = matches!(
                        ev,
                        SpeechEvent::Final { .. } | SpeechEvent::Speculative { .. }
                    );
                    if request && locked() {
                        return;
                    }
                    let ev = from(ev, base);
                    if let Some(s) = session_of(&ev) {
                        next.fetch_max(s + 1, Ordering::SeqCst);
                    }
                    let is_final = matches!(ev, SpeechEvent::Final { .. });
                    let sent = (lock(&line).as_ref()).is_some_and(|line| line.send(ev).is_ok());
                    if is_final && !sent {
                        log_dropped("atlas off", None);
                    }
                    if over {
                        ended();
                    }
                })
            }
            For::Test => {
                let (tell, last) = (self.tell.clone(), Mutex::new((0.0f32, String::new())));
                Box::new(move |heard| {
                    if let Some(why) = trouble(&heard) {
                        let tell = lock(&tell).clone();
                        tell(Told::Cannot(why.to_string()));
                        return ended();
                    }
                    let (level, text) = {
                        let mut last = lock(&last);
                        match heard {
                            Heard::Level(l) => last.0 = l.clamp(0.0, 1.0),
                            Heard::Event(SpeechEvent::Partial {
                                committed,
                                tentative,
                                ..
                            }) => last.1 = format!("{committed}{tentative}"),
                            Heard::Event(SpeechEvent::Final { text, .. }) => last.1 = text,
                            Heard::Event(_) => return,
                        }
                        last.clone()
                    };
                    let tell = lock(&tell).clone();
                    tell(Told::Level { level, text });
                })
            }
        };
        let open = (self.ear.open(self.model.dir(), hold, hear)).map_err(|e| ("the ear", e))?;
        now.open = Some((why, open));
        now.stays_closed = "";
        Ok(())
    }
}

#[cfg(test)]
#[path = "voice_tests.rs"]
pub(crate) mod tests;
