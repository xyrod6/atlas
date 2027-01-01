//! `voice::Ear` with the real microphone and the real speech model (the crate `atlas-voice`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use atlas_voice as heard;

use crate::atlas::speech::{EndReason, SpeechEvent};
use crate::voice::{Ear, Hear, Heard, Microphone, Open};

/// Who hears what. An utterance stays with whoever listened when it began: words of a test that come late never end up
/// as a request.
#[derive(Default)]
struct Listeners {
    now: Option<Arc<Hear>>,
    of: HashMap<u64, Arc<Hear>>,
}

impl Listeners {
    /// The listener for `event`.
    fn take(&mut self, event: &SpeechEvent) -> Option<Arc<Hear>> {
        match event {
            SpeechEvent::SpeechStart { session, .. } => {
                let now = self.now.clone()?;
                self.of.insert(*session, now.clone());
                Some(now)
            }
            SpeechEvent::End { session, .. } => self.of.remove(session),
            SpeechEvent::Partial { session, .. }
            | SpeechEvent::Final { session, .. }
            | SpeechEvent::Speculative { session, .. } => self.of.get(session).cloned(),
            SpeechEvent::Error { session, .. } => match session {
                Some(s) => self.of.get(s).cloned(),
                None => self.now.clone(),
            },
        }
    }
}

type Shared<T> = Arc<Mutex<T>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub struct MacEar {
    /// Runs from the first need on, with the model in memory.
    engine: Shared<Option<heard::Voice>>,
    listeners: Shared<Listeners>,
    /// The listener could not load the model, and never will.
    broken: Arc<AtomicBool>,
}

impl MacEar {
    fn start(&self, model: &Path) -> Result<(), String> {
        let mut engine = lock(&self.engine);
        if self.broken.swap(false, Ordering::SeqCst) {
            if let Some(old) = engine.take() {
                // It waits for its thread, which may be waiting for whoever called this.
                std::thread::spawn(move || drop(old));
            }
        }
        if engine.is_some() {
            return Ok(());
        }
        let (words, loud) = (self.listeners.clone(), self.listeners.clone());
        let config = heard::Config {
            model: model.to_path_buf(),
            level: Some(Box::new(move |l| {
                let to = lock(&loud).now.clone();
                if let Some(hear) = to {
                    hear(Heard::Level(l));
                }
            })),
        };
        let broken = self.broken.clone();
        let started = heard::Voice::start(config, move |event| {
            if matches!(&event, heard::Event::Error { code, .. } if code == "model") {
                broken.store(true, Ordering::SeqCst);
            }
            let event = translated(event);
            let to = lock(&words).take(&event);
            if let Some(hear) = to {
                hear(Heard::Event(event));
            }
        });
        *engine = Some(started.map_err(|_| "The speech model could not be started.")?);
        Ok(())
    }
}

impl Ear for MacEar {
    fn microphone(&self) -> Microphone {
        match heard::permission() {
            heard::Permission::Granted => Microphone::Granted,
            heard::Permission::Denied => Microphone::Denied,
            heard::Permission::Undetermined => Microphone::Undetermined,
        }
    }

    fn request_microphone(&self) {
        // The windows ask `microphone` again by themselves.
        heard::request_permission(|_| {});
    }

    fn open(&self, model: &Path, hold: bool, hear: Hear) -> Result<Box<dyn Open>, String> {
        self.start(model)?;
        lock(&self.listeners).now = Some(Arc::new(hear));
        if let Some(engine) = lock(&self.engine).as_ref() {
            if hold {
                engine.talk_begin();
            } else {
                engine.set_listening(true);
            }
        }
        Ok(Box::new(Opened {
            engine: self.engine.clone(),
            hold,
            finished: false,
        }))
    }

    fn warm(&self, model: &Path) {
        let _ = self.start(model);
    }

    fn forget(&self) {
        let was = lock(&self.engine).take();
        drop(was);
        *lock(&self.listeners) = Listeners::default();
    }
}

struct Opened {
    engine: Shared<Option<heard::Voice>>,
    hold: bool,
    finished: bool,
}

impl Open for Opened {
    fn finish(mut self: Box<Self>) {
        self.finished = true;
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        let engine = lock(&self.engine);
        let Some(engine) = engine.as_ref() else {
            return;
        };
        if self.hold {
            if self.finished {
                engine.talk_end();
            }
        } else {
            engine.set_listening(false);
        }
        if !self.finished {
            engine.cancel();
        }
    }
}

fn translated(event: heard::Event) -> SpeechEvent {
    match event {
        heard::Event::SpeechStart {
            session,
            seq,
            ts_ms,
        } => SpeechEvent::SpeechStart {
            session,
            seq,
            ts_ms,
        },
        heard::Event::Partial {
            session,
            seq,
            ts_ms,
            committed,
            tentative,
        } => SpeechEvent::Partial {
            session,
            seq,
            ts_ms,
            committed,
            tentative,
        },
        heard::Event::Speculative {
            session,
            seq,
            ts_ms,
            text,
        } => SpeechEvent::Speculative {
            session,
            seq,
            ts_ms,
            text,
        },
        heard::Event::Final {
            session,
            seq,
            ts_ms,
            text,
            stop_to_text_ms,
        } => SpeechEvent::Final {
            session,
            seq,
            ts_ms,
            text,
            stop_to_text_ms,
        },
        heard::Event::End {
            session,
            seq,
            ts_ms,
            reason,
        } => SpeechEvent::End {
            session,
            seq,
            ts_ms,
            reason: match reason {
                heard::EndReason::Final => EndReason::Final,
                heard::EndReason::Cancel => EndReason::Cancel,
                heard::EndReason::Empty => EndReason::Empty,
                heard::EndReason::Error => EndReason::Error,
            },
        },
        heard::Event::Error {
            session,
            seq,
            ts_ms,
            code,
            message,
        } => SpeechEvent::Error {
            session,
            seq,
            ts_ms,
            code,
            message,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    /// A folder without the model: nothing is loaded, and no microphone is opened here.
    #[test]
    fn a_listener_whose_model_did_not_load_is_replaced_by_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let ear = MacEar::default();
        for n in 0..2 {
            ear.warm(dir.path());
            let end = Instant::now() + Duration::from_secs(20);
            while !ear.broken.load(Ordering::SeqCst) {
                assert!(Instant::now() < end, "{n}: it does not say so");
                std::thread::sleep(Duration::from_millis(5));
            }
            // Only a new listener says it once more.
            assert!(lock(&ear.engine).is_some());
        }
        ear.forget();
    }

    #[test]
    fn late_words_stay_with_whoever_listened_when_they_began() {
        let counter = || {
            let n = Arc::new(AtomicUsize::new(0));
            let m = n.clone();
            let hear: Hear = Box::new(move |_| {
                m.fetch_add(1, Ordering::SeqCst);
            });
            (n, Arc::new(hear))
        };
        let start = |session| SpeechEvent::SpeechStart {
            session,
            seq: 0,
            ts_ms: 0,
        };
        let text = |session| SpeechEvent::Final {
            session,
            seq: 1,
            ts_ms: 0,
            text: "delete it".into(),
            stop_to_text_ms: None,
        };
        let ((test, test_hears), (request, request_hears)) = (counter(), counter());
        let mut all = Listeners::default();
        let tell = |all: &mut Listeners, e: SpeechEvent| {
            if let Some(h) = all.take(&e) {
                h(Heard::Event(e));
            }
        };
        all.now = Some(test_hears);
        tell(&mut all, start(1));
        all.now = Some(request_hears);
        tell(&mut all, start(2));
        tell(&mut all, text(1));
        tell(&mut all, text(2));
        tell(&mut all, text(3));
        assert_eq!(test.load(Ordering::SeqCst), 2);
        assert_eq!(
            request.load(Ordering::SeqCst),
            2,
            "nobody hears what never began"
        );
    }
}
