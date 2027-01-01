//! Session memory: one line per task of this run, so "again" or "undo that" have something to mean.
//! It holds the user's words: it is never logged.

pub const MEMORY_MAX: usize = 10;
pub const MEMORY_TTL_MS: u64 = 15 * 60 * 1000;
/// In characters.
pub const MEMORY_LINE_MAX: usize = 160;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskOutcome {
    Done,
    /// Everything went out and nothing could be observed.
    DoneUnverified,
    /// The user took over, stopped it, killed it or gave a new command.
    Interrupted,
    Failed,
    /// The planner asked something, or a confirmation ended it.
    Asked,
}

impl TaskOutcome {
    pub fn name(self) -> &'static str {
        match self {
            TaskOutcome::Done => "done",
            TaskOutcome::DoneUnverified => "done-unverified",
            TaskOutcome::Interrupted => "interrupted",
            TaskOutcome::Failed => "failed",
            TaskOutcome::Asked => "asked",
        }
    }
}

fn one_line(s: &str) -> String {
    let spaced: String = s
        .chars()
        .map(|c| {
            if c.is_control()
                || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
            {
                ' '
            } else {
                c
            }
        })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `"{user} → {did; did} ({outcome})"`, cut in the middle when too long, the outcome always kept.
pub fn memory_line(user: &str, did: &[String], outcome: TaskOutcome) -> String {
    let did: Vec<String> = did.iter().map(|d| one_line(d)).collect();
    let did = if did.is_empty() {
        "nothing".to_string()
    } else {
        did.join("; ")
    };
    let body: Vec<char> = format!("{} → {did}", one_line(user)).chars().collect();
    let suffix = format!(" ({})", outcome.name());
    let room = MEMORY_LINE_MAX.saturating_sub(suffix.chars().count());
    if body.len() <= room {
        return format!("{}{suffix}", body.iter().collect::<String>());
    }
    // A follow-up needs the start of the user's words and the last thing done.
    let keep = room.saturating_sub(1);
    let head = keep.div_ceil(2);
    let tail = keep - head;
    let head: String = body[..head].iter().collect();
    let tail: String = body[body.len() - tail..].iter().collect();
    format!("{head}…{tail}{suffix}")
}

/// Oldest first. A line has an id so that "asked to confirm" can later be replaced by how the task ended.
#[derive(Debug, Default)]
pub struct SessionMemory {
    /// (when, id, line)
    entries: Vec<(u64, LineId, String)>,
    next_id: LineId,
}

pub type LineId = u64;

impl SessionMemory {
    pub fn new() -> SessionMemory {
        SessionMemory::default()
    }

    /// `None` when the words are empty once cleaned.
    pub fn record(
        &mut self,
        now_ms: u64,
        user: &str,
        did: &[String],
        outcome: TaskOutcome,
    ) -> Option<LineId> {
        if one_line(user).is_empty() {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.entries
            .push((now_ms, id, memory_line(user, did, outcome)));
        if self.entries.len() > MEMORY_MAX {
            self.entries.remove(0);
        }
        Some(id)
    }

    /// Replaces in place, so the order stays that of the tasks; a forgotten line is recorded anew.
    pub fn replace(
        &mut self,
        id: LineId,
        now_ms: u64,
        user: &str,
        did: &[String],
        outcome: TaskOutcome,
    ) -> Option<LineId> {
        match self.entries.iter_mut().find(|(_, i, _)| *i == id) {
            Some(entry) => {
                *entry = (now_ms, id, memory_line(user, did, outcome));
                Some(id)
            }
            None => self.record(now_ms, user, did, outcome),
        }
    }

    pub fn lines(&mut self, now_ms: u64) -> Vec<String> {
        self.prune(now_ms);
        self.entries.iter().map(|(_, _, l)| l.clone()).collect()
    }

    pub fn is_empty(&mut self, now_ms: u64) -> bool {
        self.prune(now_ms);
        self.entries.is_empty()
    }

    fn prune(&mut self, now_ms: u64) {
        self.entries
            .retain(|(at, _, _)| now_ms.saturating_sub(*at) <= MEMORY_TTL_MS);
    }
}
