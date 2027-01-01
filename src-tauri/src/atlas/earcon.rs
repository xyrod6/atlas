//! Earcons: the short sounds Atlas plays. `earcon_tests.rs` is the spec. Pure state machine:
//! it reads the UI events the executor emits and the ticks, and says which sound to play, if any.
//! When Atlas hears everything that is said in the room (`set_open`), a sentence is not known to be for it: `Heard` then
//! waits until the first thing is done about it, and no thinking sounds before that.
//! The clock is an argument; the player (`afplay` on macOS) lives in `mac/platform.rs`.

use std::path::Path;

use crate::atlas::runtime::{is_addressed, SayKind, TranscriptStage, UiEvent, UiState, NOT_FOR_ME};
use crate::atlas::usage::SETTINGS_FILE;

/// Thinking that lasts this long sounds once.
const THINKING_AFTER_MS: u64 = 2_000;
/// A sound this soon after another is dropped (not queued): two sounds in one breath are noise.
const MIN_GAP_MS: u64 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Earcon {
    Heard,
    Thinking,
    Done,
    Error,
    Confirm,
}

pub struct Earcons {
    enabled: bool,
    /// Thinking or Acting was seen since the last Idle, Paused or Killed.
    active: bool,
    /// When the current stretch of Thinking began; `None` while not thinking or once it sounded.
    thinking_since: Option<u64>,
    /// The task's one Thinking sound has played (or was dropped).
    thinking_sounded: bool,
    /// The task already ended on its own sound (an Error or an Ask), or was none: no Done after it.
    ended: bool,
    /// A confirm sheet is open: if the task goes Idle from here it was refused, not done.
    awaiting_confirm: bool,
    /// `set_open`.
    open: bool,
    /// A sentence was heard that may not be for Atlas.
    undecided: bool,
    last_sound: Option<u64>,
}

impl Default for Earcons {
    fn default() -> Self {
        Self::new()
    }
}

impl Earcons {
    pub fn new() -> Earcons {
        Earcons {
            enabled: true,
            active: false,
            thinking_since: None,
            thinking_sounded: false,
            ended: false,
            awaiting_confirm: false,
            open: false,
            undecided: false,
            last_sound: None,
        }
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
    }

    /// Whether nobody has to hold a key or to say the name (`Runtime::hears_the_room`).
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }

    pub fn on_event(&mut self, ev: &UiEvent, now_ms: u64) -> Option<Earcon> {
        if !self.enabled {
            return None;
        }
        let want = match ev {
            UiEvent::Transcript {
                session: Some(_),
                text,
                stage: TranscriptStage::Final,
            } => {
                // Words that are shown while a task runs were taken for it.
                let meant = !self.open || is_addressed(text) || (self.active && !self.undecided);
                self.undecided = !meant;
                meant.then_some(Earcon::Heard)
            }
            UiEvent::Say {
                kind: SayKind::Error,
                ..
            } => {
                self.ended = true;
                Some(Earcon::Error)
            }
            UiEvent::Say {
                kind: SayKind::Ask, ..
            } => {
                self.ended = true;
                Some(Earcon::Confirm)
            }
            UiEvent::Confirm(_) => {
                self.awaiting_confirm = true;
                Some(Earcon::Confirm)
            }
            UiEvent::Transcript { text, .. } if text == NOT_FOR_ME => {
                self.ended = true;
                None
            }
            UiEvent::State { state, .. } => self.on_state(*state, now_ms),
            _ => None,
        };
        want.and_then(|e| self.gate(e, now_ms))
    }

    pub fn on_tick(&mut self, now_ms: u64) -> Option<Earcon> {
        if !self.enabled {
            return None;
        }
        if self.undecided {
            return None;
        }
        let since = self.thinking_since?;
        // A clock that ran backwards reads as "just started".
        if now_ms.saturating_sub(since) < THINKING_AFTER_MS {
            return None;
        }
        self.thinking_since = None;
        self.thinking_sounded = true;
        self.gate(Earcon::Thinking, now_ms)
    }

    fn on_state(&mut self, state: UiState, now_ms: u64) -> Option<Earcon> {
        match state {
            UiState::Thinking => {
                self.begin_task();
                if !self.thinking_sounded && self.thinking_since.is_none() {
                    self.thinking_since = Some(now_ms);
                }
                None
            }
            UiState::Acting => {
                self.begin_task();
                self.thinking_since = None;
                self.awaiting_confirm = false;
                std::mem::take(&mut self.undecided).then_some(Earcon::Heard)
            }
            UiState::Idle => {
                let done = self.active && !self.ended && !self.awaiting_confirm;
                self.forget_task();
                done.then_some(Earcon::Done)
            }
            UiState::Paused | UiState::Killed => {
                self.forget_task();
                None
            }
            _ => None,
        }
    }

    fn begin_task(&mut self) {
        if !self.active {
            self.active = true;
            self.ended = false;
            self.awaiting_confirm = false;
            self.thinking_sounded = false;
        }
    }

    fn forget_task(&mut self) {
        self.active = false;
        self.thinking_since = None;
        self.thinking_sounded = false;
        self.ended = false;
        self.awaiting_confirm = false;
        self.undecided = false;
    }

    /// The 120 ms rule: a second sound that close to the last is dropped.
    fn gate(&mut self, e: Earcon, now_ms: u64) -> Option<Earcon> {
        if let Some(last) = self.last_sound {
            if now_ms.saturating_sub(last) < MIN_GAP_MS {
                return None;
            }
        }
        self.last_sound = Some(now_ms);
        Some(e)
    }
}

/// The `sounds` setting in `atlas-settings.json`: on unless the file says JSON `false`.
pub fn load_sounds(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(SETTINGS_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("sounds")?.as_bool())
        .unwrap_or(true)
}
