//! What Atlas hears: the events of the listener, one utterance (`session`) after the other. The listener is a part of
//! Atlas (`crate::voice`); nothing outside this process can speak for the user.

/// A partial counts as stable after this long without change.
pub const PARTIAL_STABLE_MS: u64 = 220;
/// The longest request that is taken, spoken or typed.
pub const MAX_TEXT_BYTES: usize = 16 * 1024;
/// What the person hears about a request that does not fit: Atlas never works on a part of one.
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
    /// The text that the `Final` will probably have, sent just before it. Only a hint to warm a planner; the `Final`
    /// stays the command.
    Speculative {
        session: u64,
        seq: u32,
        ts_ms: u64,
        text: String,
    },
}

impl SpeechEvent {
    /// Longer than anybody speaks.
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
