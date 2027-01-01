//! The persistent Atlas log: every `[atlas*]` line that goes to stderr also lands in
//! `<app data>/logs/atlas.log`, so a slow task can be read after the fact without a terminal. Counts,
//! ids, milliseconds and codes only: callers never pass transcript, typed text, labels or screen text.
//! Best effort throughout: a log that cannot be written never disturbs the task. `logfile_tests.rs`
//! is the spec.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const LOG_FILE: &str = "atlas.log";
/// The rotated file: one old file is kept, never a second one.
const ROTATED_FILE: &str = "atlas.log.1";
pub const LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;

pub struct AtlasLog {
    path: PathBuf,
    rotated: PathBuf,
    max: u64,
    /// One writer at a time: the planner thread, the runtime and the executor all log, and a rotation
    /// must not interleave with an append.
    gate: Mutex<()>,
}

impl AtlasLog {
    pub fn new(dir: &Path) -> AtlasLog {
        AtlasLog::with_max_bytes(dir, LOG_MAX_BYTES)
    }

    pub fn with_max_bytes(dir: &Path, max: u64) -> AtlasLog {
        AtlasLog {
            path: dir.join(LOG_FILE),
            rotated: dir.join(ROTATED_FILE),
            max,
            gate: Mutex::new(()),
        }
    }

    /// Add one line, as `<wall-clock epoch ms> <line>`: the stamp is taken at the append, so a line can
    /// be placed in time (stderr keeps the bare text). Embedded line breaks become spaces, so a call is
    /// one physical line.
    pub fn append(&self, line: &str) {
        let body: String = line
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .collect();
        let _held = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        // Under the gate, so lines are written in the order of the stamps. The stamp is the wall clock,
        // not a monotonic one: a clock adjustment can still make it step back.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let text = format!("{stamp} {body}\n");
        let size = fs::metadata(&self.path).map_or(0, |m| m.len());
        // An empty file is never rotated: a line longer than the whole cap is kept whole, and the
        // next line moves it aside.
        if size > 0 && size + text.len() as u64 > self.max {
            let _ = fs::rename(&self.path, &self.rotated);
        }
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            // A link that somebody put there is not written through.
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)
        {
            let _ = f.write_all(text.as_bytes());
        }
    }
}

impl AtlasLog {
    /// Deletes what was logged so far.
    fn clear(&self) -> std::io::Result<()> {
        let _held = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        for file in [&self.path, &self.rotated] {
            match fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

/// Which process ran a planner turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnProcess {
    /// The warm spare, booted before the turn began.
    Spare,
    /// The process that ran the task's previous turn (no spare was alive).
    Reused,
    /// Started for this turn: nothing warm was available.
    Cold,
}

impl TurnProcess {
    fn word(self) -> &'static str {
        match self {
            TurnProcess::Spare => "spare",
            TurnProcess::Reused => "reused",
            TurnProcess::Cold => "cold",
        }
    }
}

/// Where the time of one planner turn went. Numbers and ids only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnTiming {
    pub task: u64,
    pub turn: u32,
    pub process: TurnProcess,
    pub capture_ms: u64,
    pub snapshot_ms: u64,
    pub nodes: usize,
    pub image_bytes: usize,
    pub ttft_ms: Option<u64>,
    pub turn_ms: u64,
    pub lines: usize,
    pub input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
}

/// The `[atlas-turn]` line; a field that is `None` is left out with its key.
pub fn turn_line(t: &TurnTiming) -> String {
    let mut s = format!(
        "[atlas-turn] task {} turn {} process {} capture_ms {} snapshot_ms {} nodes {} image_bytes {}",
        t.task,
        t.turn,
        t.process.word(),
        t.capture_ms,
        t.snapshot_ms,
        t.nodes,
        t.image_bytes
    );
    if let Some(v) = t.ttft_ms {
        s.push_str(&format!(" ttft_ms {v}"));
    }
    s.push_str(&format!(" turn_ms {} lines {}", t.turn_ms, t.lines));
    if let Some(v) = t.input_tokens {
        s.push_str(&format!(" input_tokens {v}"));
    }
    if let Some(v) = t.cache_read_tokens {
        s.push_str(&format!(" cache_read_tokens {v}"));
    }
    s
}

static LOG: OnceLock<Mutex<Option<AtlasLog>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<AtlasLog>> {
    LOG.get_or_init(|| Mutex::new(None))
}

/// Make `dir` the home of the process-wide log (the application's start, where the data dir is known).
/// A later call replaces the earlier one.
pub fn install(dir: &Path) {
    *slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(AtlasLog::new(dir));
}

/// Deletes the log; the next line begins a new one.
pub fn clear() -> std::io::Result<()> {
    match slot().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(log) => log.clear(),
        None => Ok(()),
    }
}

/// A panic in the log: where it was, without its text and without the folders of whoever built this.
pub fn panic_line(file: &str, line: u32) -> String {
    let file = Path::new(file).file_name().unwrap_or_default();
    format!("[atlas] panic at {}:{line}", file.to_string_lossy())
}

#[cfg(test)]
thread_local! {
    static SEEN: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What this thread has logged since the last call, for a test.
#[cfg(test)]
pub fn seen() -> Vec<String> {
    SEEN.with_borrow_mut(std::mem::take)
}

/// A `[atlas*]` line: to stderr as always, and to the installed log when there is one.
pub fn line(text: &str) {
    eprintln!("{text}");
    #[cfg(test)]
    let _ = SEEN.try_with(|s| s.borrow_mut().push(text.to_string()));
    if let Some(log) = slot().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        log.append(text);
    }
}
