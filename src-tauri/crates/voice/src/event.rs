#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    Final,
    Cancel,
    Empty,
    /// It could not be understood; an `Error` was sent.
    Error,
}

/// A later `session` has a higher number; `seq` counts its events from 0 without a gap, from `SpeechStart` to exactly
/// one `End`. A new one may begin before the `Final` of the one before it has come. `ts_ms` is the time since 1970.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    SpeechStart {
        session: u64,
        seq: u32,
        ts_ms: u64,
    },
    /// The words so far are `committed` and `tentative` in one string, with nothing between them. `committed` only ever
    /// grows, `tentative` may still change.
    Partial {
        session: u64,
        seq: u32,
        ts_ms: u64,
        committed: String,
        tentative: String,
    },
    /// After a short pause: what the `Final` will say if nothing more comes. Only a hint.
    Speculative {
        session: u64,
        seq: u32,
        ts_ms: u64,
        text: String,
    },
    Final {
        session: u64,
        seq: u32,
        ts_ms: u64,
        text: String,
        /// From the end of the utterance (the key was let go, or it was quiet for long enough) to this text.
        stop_to_text_ms: Option<u32>,
    },
    End {
        session: u64,
        seq: u32,
        ts_ms: u64,
        reason: EndReason,
    },
    /// `message` is for the person, `code` is `microphone`, `permission`, `model` or `speech`. Without a session it is
    /// about the listening as a whole. With the code `limit` nothing is lost: the utterance was as long as it may be and
    /// has ended by itself, and its `Final` follows.
    Error {
        session: Option<u64>,
        seq: u32,
        ts_ms: u64,
        code: String,
        message: String,
    },
}
