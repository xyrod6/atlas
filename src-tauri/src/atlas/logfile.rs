//! The persistent log, `<app data>/logs/atlas.log`. Counts, ids, milliseconds and codes only: callers never pass
//! transcript, typed text, labels or screen text. Best effort: a failed write never disturbs the task.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const LOG_FILE: &str = "atlas.log";
/// Only one old file is kept.
const ROTATED_FILE: &str = "atlas.log.1";
pub const LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;

pub struct AtlasLog {
    path: PathBuf,
    rotated: PathBuf,
    max: u64,
    /// Several threads log, and a rotation must not interleave with an append.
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

    /// Writes `<epoch ms> <line>`, line breaks turned into spaces.
    pub fn append(&self, line: &str) {
        let body: String = line
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .collect();
        let _held = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        // Stamped under the gate, so lines are written in the order of the stamps.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let text = format!("{stamp} {body}\n");
        let size = fs::metadata(&self.path).map_or(0, |m| m.len());
        // An empty file is never rotated, so a line longer than the cap is kept whole.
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
    /// Booted before the turn began.
    Spare,
    /// The one that ran the task's previous turn.
    Reused,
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

/// Numbers and ids only.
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

pub fn install(dir: &Path) {
    *slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(AtlasLog::new(dir));
}

pub fn clear() -> std::io::Result<()> {
    match slot().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(log) => log.clear(),
        None => Ok(()),
    }
}

/// Without the panic's text and without the builder's folders.
pub fn panic_line(file: &str, line: u32) -> String {
    let file = Path::new(file).file_name().unwrap_or_default();
    format!("[atlas] panic at {}:{line}", file.to_string_lossy())
}

#[cfg(test)]
thread_local! {
    static SEEN: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub fn seen() -> Vec<String> {
    SEEN.with_borrow_mut(std::mem::take)
}

pub fn line(text: &str) {
    eprintln!("{text}");
    #[cfg(test)]
    let _ = SEEN.try_with(|s| s.borrow_mut().push(text.to_string()));
    if let Some(log) = slot().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        log.append(text);
    }
}
