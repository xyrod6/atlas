//! What Atlas hears: the microphone, speech detection and speech to text, all of it on this Mac.
//!
//! The sound is only ever in memory, until its words are known. Neither it nor the words are written to disk, logged or
//! sent anywhere by this crate; the words go to the sink, and what that does with them is its user's business.
//!
//! The microphone is open from `talk_begin` until shortly after `talk_end`, and while listening is on. At no other time.
//!
//! ```no_run
//! use atlas_voice::{Config, Event, Voice};
//!
//! let config = Config { model: "/path/to/the/model".into(), level: None };
//! let voice = Voice::start(config, |event| {
//!     if let Event::Final { text, .. } = event {
//!         println!("{text}");
//!     }
//! })?;
//! voice.talk_begin(); // the key goes down
//! voice.talk_end(); // and up again
//! # Ok::<(), std::io::Error>(())
//! ```

mod detector;
mod event;
mod ffi;
mod microphone;
pub mod model;
mod partial;
mod recognizer;
mod resample;
mod session;
#[cfg(test)]
mod tests;

use std::any::Any;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use event::{EndReason, Event};
pub use microphone::{permission, request_permission, Permission};

use detector::{Detect, Silero};
use microphone::{Microphone, Refusal, Sound, Source};
use recognizer::{Parakeet, Recognize};
use session::{Input, Listener, Look, Order};

pub(crate) const SAMPLE_RATE: usize = 16_000;
/// Samples the speech detection takes at a time (32 ms).
pub(crate) const WINDOW: usize = 512;

/// Gets the loudness of the microphone while it is open, 0 (nothing) to 1, about twenty times a second.
pub type LevelSink = Box<dyn FnMut(f32) + Send>;

pub struct Config {
    /// The folder with the files of `model::FILES`, which are complete and checked.
    pub model: PathBuf,
    pub level: Option<LevelSink>,
}

/// While nothing happens, this often the time is looked at.
const TICK: Duration = Duration::from_millis(30);

enum Message {
    Do(Input),
    /// From the microphone that was opened as the n-th.
    Heard(u64, Sound),
}

/// Loads the speech model; called on the thread that will run it.
type Load = Box<dyn FnOnce() -> Result<Box<dyn Recognize>, String> + Send>;
/// The same for the detector.
type Detector = Box<dyn FnOnce() -> Result<Box<dyn Detect>, String> + Send>;

/// The listener, running. Every call returns at once; what comes of it is told to the sink. Dropping it closes the
/// microphone.
pub struct Voice {
    to: Sender<Message>,
    status: Arc<Status>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Status {
    listening: AtomicBool,
}

impl Voice {
    /// Starts loading the speech model, which stays in memory (about 1.1 GB) until `stop`. What is said before it is
    /// loaded is kept and understood then. `sink` is called on a thread of the listener, one event after the other, and
    /// holds everything up as long as it runs.
    pub fn start(config: Config, sink: impl FnMut(Event) + Send + 'static) -> io::Result<Self> {
        let folder = config.model;
        let load: Load = Box::new(move || Ok(Box::new(Parakeet::load(&folder)?)));
        let detector: Detector = Box::new(|| Ok(Box::new(Silero::load()?)));
        Self::run(
            Box::new(Microphone),
            detector,
            load,
            config.level,
            Box::new(sink),
        )
    }

    fn run(
        source: Box<dyn Source + Send>,
        detector: Detector,
        load: Load,
        level: Option<LevelSink>,
        sink: Box<dyn FnMut(Event) + Send>,
    ) -> io::Result<Self> {
        let (to, from) = mpsc::channel();
        let (ask, asked) = mpsc::channel::<(Look, Vec<f32>)>();
        let answer = to.clone();
        // Not waited for at the end: it may be in the middle of loading or of a look.
        std::thread::Builder::new()
            .name("voice-model".into())
            .spawn(move || {
                let mut model = match load() {
                    Ok(model) => model,
                    Err(why) => {
                        let _ = answer.send(Message::Do(Input::NoModel(why)));
                        return;
                    }
                };
                let _ = answer.send(Message::Do(Input::ModelReady));
                for (look, clip) in asked {
                    let words = model.words(&clip);
                    if answer
                        .send(Message::Do(Input::Looked { look, words }))
                        .is_err()
                    {
                        return;
                    }
                }
            })?;
        let status = Arc::new(Status::default());
        let shell = Shell {
            source,
            open: None,
            opened: 0,
            to: to.clone(),
            ask,
            sink,
            meter: level.map(Meter::new),
            began: Instant::now(),
            status: status.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("voice".into())
            .spawn(move || shell.listen(detector, &from))?;
        Ok(Self {
            to,
            status,
            thread: Some(thread),
        })
    }

    /// The key of hold-to-talk goes down: the microphone opens, and an utterance begins.
    pub fn talk_begin(&self) {
        self.tell(Input::Begin);
    }

    /// The key is let go: the microphone closes after a short tail, and the text comes as soon as it is there.
    pub fn talk_end(&self) {
        self.tell(Input::End);
    }

    /// Listens on its own until switched off, one utterance after the other. What is being said at that moment still
    /// counts.
    pub fn set_listening(&self, on: bool) {
        self.tell(Input::Listen(on));
    }

    /// Throws away what is being said or has no text yet. Listening that is on stays on.
    pub fn cancel(&self) {
        self.tell(Input::Cancel);
    }

    /// Whether it listens on its own. A microphone that fails ends that.
    pub fn listening(&self) -> bool {
        self.status.listening.load(Ordering::Relaxed)
    }

    /// Throws away what is being said and returns when the microphone is closed. The same as dropping it. Not to be
    /// called from the sink.
    pub fn stop(self) {}

    fn tell(&self, input: Input) {
        // It only fails when the thread is gone, and then there is nobody to tell.
        let _ = self.to.send(Message::Do(input));
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.tell(Input::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Does what the `Listener` orders: owns the microphone, the clock and the sink.
struct Shell {
    source: Box<dyn Source + Send>,
    open: Option<Box<dyn Any + Send>>,
    /// How many times it was opened: sound of an earlier opening is not listened to.
    opened: u64,
    to: Sender<Message>,
    ask: Sender<(Look, Vec<f32>)>,
    sink: Box<dyn FnMut(Event) + Send>,
    meter: Option<Meter>,
    began: Instant,
    status: Arc<Status>,
}

impl Shell {
    fn listen(mut self, detector: Detector, from: &mpsc::Receiver<Message>) {
        let (detector, failed) = match detector() {
            Ok(detector) => (detector, None),
            Err(why) => (Box::new(Deaf) as Box<dyn Detect>, Some(why)),
        };
        let mut listener = Listener::new(detector);
        if let Some(why) = failed {
            self.hear(&mut listener, Input::NoModel(why));
        }
        loop {
            let message = match self.open {
                Some(_) => from.recv_timeout(TICK),
                None => from.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            let input = match message {
                Ok(Message::Do(Input::Stop)) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Message::Do(input)) => input,
                Ok(Message::Heard(opened, _)) if opened != self.opened => continue,
                Ok(Message::Heard(_, Sound::Lost)) => Input::DeviceLost,
                Ok(Message::Heard(_, Sound::Samples(samples))) => {
                    if let (Some(meter), Some(_)) = (&mut self.meter, &self.open) {
                        meter.hear(&samples);
                    }
                    Input::Sound(samples)
                }
                Err(RecvTimeoutError::Timeout) => Input::Tick,
            };
            self.hear(&mut listener, input);
        }
        self.hear(&mut listener, Input::Stop);
    }

    fn hear(&mut self, listener: &mut Listener<Box<dyn Detect>>, input: Input) {
        let mut next = Some(input);
        while let Some(input) = next.take() {
            let now = self.began.elapsed().as_millis() as u64;
            let unix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            let orders = listener.hear(input, now, unix);
            // Before the sink hears of it, which may ask.
            self.status
                .listening
                .store(listener.listening(), Ordering::Relaxed);
            for order in orders {
                match order {
                    Order::OpenMicrophone => next = self.open_microphone(),
                    Order::CloseMicrophone => self.open = None,
                    Order::Look(look, clip) => {
                        // It fails only when the model is gone, which was told.
                        let _ = self.ask.send((look, clip));
                    }
                    Order::Tell(event) => (self.sink)(event),
                }
            }
        }
    }

    /// What there is to say when it does not open.
    fn open_microphone(&mut self) -> Option<Input> {
        self.opened += 1;
        let (opened, to) = (self.opened, self.to.clone());
        let hand_over = move |sound| {
            let _ = to.send(Message::Heard(opened, sound));
        };
        match self.source.open(Box::new(hand_over)) {
            Ok(open) => {
                self.open = Some(open);
                None
            }
            Err(Refusal::Permission) => Some(Input::NoMicrophone {
                code: "permission",
                message: "Atlas may not use the microphone. Allow it in System Settings, Privacy & Security.".into(),
            }),
            Err(Refusal::Device(why)) => Some(Input::NoMicrophone {
                code: "microphone",
                message: format!("The microphone does not open: {why}"),
            }),
        }
    }
}

/// Stands in for a detector that did not load; nothing is listened to then.
struct Deaf;

impl Detect for Deaf {
    fn speech(&mut self, _window: &[f32]) -> bool {
        false
    }
    fn reset(&mut self) {}
}

/// How loud it is, every 50 ms.
struct Meter {
    sink: LevelSink,
    squares: f32,
    count: usize,
}

impl Meter {
    const EVERY: usize = SAMPLE_RATE / 20;
    /// Quieter than this is nothing.
    const FLOOR_DB: f32 = -60.0;

    fn new(sink: LevelSink) -> Self {
        Self {
            sink,
            squares: 0.0,
            count: 0,
        }
    }

    fn hear(&mut self, samples: &[f32]) {
        for sample in samples {
            self.squares += sample * sample;
            self.count += 1;
            if self.count == Self::EVERY {
                let loudness = (self.squares / self.count as f32).sqrt();
                let level = 1.0 - 20.0 * loudness.max(1e-9).log10() / Self::FLOOR_DB;
                (self.sink)(level.clamp(0.0, 1.0));
                (self.squares, self.count) = (0.0, 0);
            }
        }
    }
}
