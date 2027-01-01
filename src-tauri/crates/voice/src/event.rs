//! What the crate tells its user.

/// Why an utterance ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// Its `Final` was sent.
    Final,
    /// It was thrown away.
    Cancel,
    /// Nothing was said.
    Empty,
    /// It could not be understood; an `Error` was sent.
    Error,
}

/// One utterance is a `session`: its events carry the same number, a later utterance a higher one, also after Atlas'
/// listening was switched off and on. `seq` counts the events of a session from 0, without a gap. Every session begins
/// with `SpeechStart` and ends with exactly one `End`, and nothing of it comes after that. `ts_ms` is the time since
/// 1970.
///
/// A new utterance may begin before the `Final` of the one before it has come.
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
