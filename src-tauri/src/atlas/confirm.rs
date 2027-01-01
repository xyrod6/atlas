//! Actions parked until a person approves, denies or the time runs out. A timeout counts as a deny.

use serde::Serialize;

use super::model::Rect;

pub const CONFIRM_TTL_MS: u64 = 30_000;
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

/// Same as `BUBBLE_MAX_CHARS` in sceneGeometry.ts.
pub const BUBBLE_CHARS: usize = 140;

/// UI strings in `summary` are untrusted: the sheet renders them as plain text.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ConfirmRequest {
    pub id: String,
    /// E.g. `Press "Send"`.
    pub summary: String,
    pub app: String,
    /// `lexicon`, `key_combo` or `unknown_target`.
    pub reason: String,
    /// The matched lemma for `lexicon`.
    pub detail: Option<String>,
    pub expires_at_ms: u64,
    /// Target frame in global points, where the speech bubble puts the question.
    pub rect: Option<Rect>,
}

impl ConfirmRequest {
    /// Approvable only in the main window: the bubble would cut the text the person decides about.
    pub fn in_window(&self) -> bool {
        self.summary.chars().count() > BUBBLE_CHARS
    }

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
    /// A clock that runs backwards is never an expiry.
    fn live(&self, now_ms: u64) -> bool {
        now_ms < self.expires_at_ms
    }
}

#[derive(Debug)]
pub struct ConfirmBook<T> {
    ttl_ms: u64,
    /// Random per book: the counter restarts with every runtime, so a sheet left from an earlier run would answer
    /// a new runtime's first confirmation.
    prefix: String,
    next_id: u64,
    entries: Vec<Entry<T>>,
}

impl<T> ConfirmBook<T> {
    pub fn new() -> ConfirmBook<T> {
        ConfirmBook::with_ttl(CONFIRM_TTL_MS)
    }

    pub fn with_ttl(ttl_ms: u64) -> ConfirmBook<T> {
        let prefix = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        ConfirmBook {
            ttl_ms,
            prefix,
            next_id: 1,
            entries: Vec::new(),
        }
    }

    pub fn park(&mut self, payload: T, now_ms: u64) -> Result<Parked, BookFull> {
        // Expired but uncollected entries must not block a new ask.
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
