//! The listener's events. The listener is part of Atlas: nothing outside this process can speak for the user.

/// A partial counts as stable after this long without change.
pub const PARTIAL_STABLE_MS: u64 = 220;
pub const MAX_TEXT_BYTES: usize = 16 * 1024;
/// Atlas never works on a part of a request.
pub const TOO_LONG: &str =
    "That was too much for me to take in at once. Please say it in two parts.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    Final,
    Cancel,
    Empty,
    Error,
}

/// `session` goes up with every utterance, `seq` with every event of one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpeechEvent {
    SpeechStart {
        session: u64,
        seq: u32,
        ts_ms: u64,
    },
    /// `committed` does not change any more, `tentative` may.
    Partial {
        session: u64,
        seq: u32,
        ts_ms: u64,
        committed: String,
        tentative: String,
    },
    Final {
        session: u64,
        seq: u32,
        ts_ms: u64,
        text: String,
        stop_to_text_ms: Option<u32>,
    },
    End {
        session: u64,
        seq: u32,
        ts_ms: u64,
        reason: EndReason,
    },
    Error {
        session: Option<u64>,
        seq: u32,
        ts_ms: u64,
        code: String,
        message: String,
    },
    /// Only a hint to warm a planner; the `Final` stays the command.
    Speculative {
        session: u64,
        seq: u32,
        ts_ms: u64,
        text: String,
    },
}

impl SpeechEvent {
    pub fn too_long(&self) -> bool {
        let long = |s: &String| s.len() > MAX_TEXT_BYTES;
        match self {
            SpeechEvent::Final { text, .. } | SpeechEvent::Speculative { text, .. } => long(text),
            SpeechEvent::Partial {
                committed,
                tentative,
                ..
            } => long(committed) || long(tentative),
            _ => false,
        }
    }
}
