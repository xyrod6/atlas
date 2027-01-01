//! Session memory: one line per task of this run, so "again", "undo that", "the other one" and
//! "do the same for the next" have something to mean. The runtime owns it (it is the one that knows how a
//! task ended, the planner's or the local grammar's) and hands it to every planner turn in
//! `TurnInfo::memory`. The line is `<user words> → <what was done> (<outcome>)`, at most
//! `MEMORY_LINE_MAX` characters, one line. It holds the user's words: it is never logged.

/// Most tasks kept; the oldest is forgotten first.
pub const MEMORY_MAX: usize = 10;
/// A task is forgotten this long after it ended (ms).
pub const MEMORY_TTL_MS: u64 = 15 * 60 * 1000;
/// Longest line, in characters.
pub const MEMORY_LINE_MAX: usize = 160;

/// How a task ended, as the planner reads it in the memory line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskOutcome {
    Done,
    /// Everything went out and nothing could be observed.
    DoneUnverified,
    /// Cut short: the user took over, stopped it, killed it or gave a new command.
    Interrupted,
    Failed,
    /// The planner asked the user something (or a confirmation ended it).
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

/// One line for a person or a model: control and line-breaking characters become spaces, runs of
/// whitespace one space, the ends are trimmed.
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

/// `"{user} → {did; did} ({outcome})"`, or `"{user} → nothing ({outcome})"` when nothing was done. Cut in
/// the middle (a visible `…`) when longer than `MEMORY_LINE_MAX`, the outcome always kept.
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
    // The words the user said at the start and the last thing done at the end are what a follow-up needs.
    let keep = room.saturating_sub(1);
    let head = keep.div_ceil(2);
    let tail = keep - head;
    let head: String = body[..head].iter().collect();
    let tail: String = body[body.len() - tail..].iter().collect();
    format!("{head}…{tail}{suffix}")
}

/// The tasks of this run, oldest first. Each line has an id (`LineId`) so a task that was remembered
/// as asked ("asked to confirm ...") can have that one line replaced by how it ended.
#[derive(Debug, Default)]
pub struct SessionMemory {
    /// (when, id, line)
    entries: Vec<(u64, LineId, String)>,
    next_id: LineId,
}

/// Names one line of the memory for `SessionMemory::replace`.
pub type LineId = u64;

impl SessionMemory {
    pub fn new() -> SessionMemory {
        SessionMemory::default()
    }

    /// A task that ended at `now_ms`. Words that are empty once cleaned are no task (`None`).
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

    /// The line `id` is replaced by how the task ended (kept where it was, so the order stays that of
    /// the tasks); a line already forgotten (too old, or pushed out) leaves the task recorded anew.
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

    /// What is still remembered at `now_ms` (kept while `now - at <= MEMORY_TTL_MS`), oldest first.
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
