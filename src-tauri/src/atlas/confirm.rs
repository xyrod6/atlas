//! Pending-confirmation book: actions parked until a human approves, denies or the time runs
//! out. Pure: the clock is a parameter (`now_ms`), nothing sleeps, no threads. A timeout counts as a
//! deny, and a late or unknown answer is reported as such.
//!
//! Contract (the tests in `confirm_tests.rs` are the spec):
//! - `park(payload, now)` stores the payload under a fresh id and returns `Parked { id, expires_at_ms }`
//!   with `expires_at_ms = now + ttl` (saturating). The default ttl is `CONFIRM_TTL_MS`. Ids are
//!   non-empty, unique over the life of the book (never reused, not even after the entry is gone) and
//!   across books: every book (one per runtime instance) carries its own random prefix, so an id
//!   from another book is unknown to this one. An id is `<12 hex>-c<counter>`.
//! - At most `MAX_PENDING` entries are live. An entry is live while `now < expires_at_ms`. `park` with
//!   `MAX_PENDING` live entries is `Err(BookFull)` and stores nothing; entries that already expired
//!   (but were not yet collected by `expire`) do not count, so a stale book never blocks a new ask.
//! - `take(id, now)` removes and returns the payload when the entry is live. Unknown id, an id taken
//!   before, or `now >= expires_at_ms` (a late answer) is `None`; a late take leaves the expired
//!   entry for `expire` to report. A clock that runs backwards (`now` before the parked time) never
//!   counts as expiry and never panics.
//! - `contains(id, now)`: the entry exists and is live.
//! - `expire(now)` removes every entry with `now >= expires_at_ms` and returns them `(id, payload)`
//!   in park order. A timeout is a deny: the caller turns each into a denied receipt.
//! - `drain()` removes everything (a kill, a stop, a new utterance), in park order.
//! - `live_ids(now)` lists the ids of the live entries in park order (the runtime's spoken "yes" needs the one pending).
//! - `len()` counts stored entries (live or expired-but-uncollected). `next_deadline()` is the
//!   smallest `expires_at_ms` among stored entries.
//!
//! `ConfirmAnswer::parse` is the wire decoding of `atlas_confirm_respond`'s `decision` string:
//! exactly `once` or `deny` (lower case); anything else is `None`.

use serde::Serialize;

use super::model::Rect;

/// How long a parked confirmation waits for an answer before it is denied.
pub const CONFIRM_TTL_MS: u64 = 30_000;
/// Most confirmations that may wait at the same time.
pub const MAX_PENDING: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmAnswer {
    Once,
    Deny,
}

impl ConfirmAnswer {
    pub fn parse(s: &str) -> Option<ConfirmAnswer> {
        match s {
            "once" => Some(ConfirmAnswer::Once),
            "deny" => Some(ConfirmAnswer::Deny),
            _ => None,
        }
    }
}

/// The most characters that the speech bubble shows of a question (`BUBBLE_MAX_CHARS` in sceneGeometry.ts).
pub const BUBBLE_CHARS: usize = 140;

/// What the confirm sheet shows. Everything in it is text for a person: UI strings in
/// `summary` are untrusted and the sheet renders them as plain text.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ConfirmRequest {
    pub id: String,
    /// One line naming what will happen, containing the target's visible label, e.g. `Press "Send"`.
    pub summary: String,
    /// Display name of the app the action is aimed at.
    pub app: String,
    /// Machine code of the risk: `lexicon`, `key_combo` or `unknown_target`.
    pub reason: String,
    /// The matched lemma for `lexicon` (`send`, `empty trash`, ...), else `None`.
    pub detail: Option<String>,
    pub expires_at_ms: u64,
    /// The target's frame (global points), where the speech bubble puts the question; `None` when unknown.
    pub rect: Option<Rect>,
}

impl ConfirmRequest {
    /// Whether it can be approved only in the main window, which shows the whole text: the bubble would cut the
    /// message, the command, the address or the program that the person decides about.
    pub fn in_window(&self) -> bool {
        self.summary.chars().count() > BUBBLE_CHARS
    }

    /// The JSON the frontend receives (field names as above, and `in_window`).
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "summary": self.summary,
            "app": self.app,
            "reason": self.reason,
            "detail": self.detail,
            "in_window": self.in_window(),
            "expires_at_ms": self.expires_at_ms,
            "rect": self.rect.map(|r| serde_json::json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h})),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parked {
    pub id: String,
    pub expires_at_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BookFull;

#[derive(Debug)]
struct Entry<T> {
    id: String,
    expires_at_ms: u64,
    payload: T,
}

impl<T> Entry<T> {
    /// A clock that runs backwards (`now` before the parked time) is never an expiry.
    fn live(&self, now_ms: u64) -> bool {
        now_ms < self.expires_at_ms
    }
}

#[derive(Debug)]
pub struct ConfirmBook<T> {
    ttl_ms: u64,
    /// Random per-book prefix: the counter alone restarts at 1 with every runtime, so a sheet
    /// left over from an earlier run would answer to a new runtime's first confirmation.
    prefix: String,
    /// Counter behind the ids; only ever grows, so an id is never handed out twice.
    next_id: u64,
    /// In park order.
    entries: Vec<Entry<T>>,
}

impl<T> ConfirmBook<T> {
    pub fn new() -> ConfirmBook<T> {
        ConfirmBook::with_ttl(CONFIRM_TTL_MS)
    }

    pub fn with_ttl(ttl_ms: u64) -> ConfirmBook<T> {
        // 12 hex chars of a v4 UUID (48 random bits; the OS random source behind `uuid`).
        let prefix = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        ConfirmBook {
            ttl_ms,
            prefix,
            next_id: 1,
            entries: Vec::new(),
        }
    }

    pub fn park(&mut self, payload: T, now_ms: u64) -> Result<Parked, BookFull> {
        // Entries past their deadline are not collected yet but must not block a new ask.
        if self.entries.iter().filter(|e| e.live(now_ms)).count() >= MAX_PENDING {
            return Err(BookFull);
        }
        let id = format!("{}-c{}", self.prefix, self.next_id);
        self.next_id += 1;
        let expires_at_ms = now_ms.saturating_add(self.ttl_ms);
        self.entries.push(Entry {
            id: id.clone(),
            expires_at_ms,
            payload,
        });
        Ok(Parked { id, expires_at_ms })
    }

    pub fn take(&mut self, id: &str, now_ms: u64) -> Option<T> {
        let i = self.entries.iter().position(|e| e.id == id)?;
        // A late answer leaves the entry for `expire` to report as a timeout.
        if !self.entries[i].live(now_ms) {
            return None;
        }
        Some(self.entries.remove(i).payload)
    }

    /// The payload of the live entry `id`, left in the book.
    pub fn peek(&self, id: &str, now_ms: u64) -> Option<&T> {
        self.entries
            .iter()
            .find(|e| e.id == id && e.live(now_ms))
            .map(|e| &e.payload)
    }

    pub fn contains(&self, id: &str, now_ms: u64) -> bool {
        self.entries.iter().any(|e| e.id == id && e.live(now_ms))
    }

    pub fn expire(&mut self, now_ms: u64) -> Vec<(String, T)> {
        let (dead, alive): (Vec<_>, Vec<_>) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition(|e| !e.live(now_ms));
        self.entries = alive;
        dead.into_iter().map(|e| (e.id, e.payload)).collect()
    }

    pub fn drain(&mut self) -> Vec<(String, T)> {
        std::mem::take(&mut self.entries)
            .into_iter()
            .map(|e| (e.id, e.payload))
            .collect()
    }

    /// Ids of the entries that are live at `now_ms`, in park order.
    pub fn live_ids(&self, now_ms: u64) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| e.live(now_ms))
            .map(|e| e.id.clone())
            .collect()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn next_deadline(&self) -> Option<u64> {
        self.entries.iter().map(|e| e.expires_at_ms).min()
    }
}

impl<T> Default for ConfirmBook<T> {
    fn default() -> Self {
        ConfirmBook::new()
    }
}
