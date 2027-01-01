//! Debug trace of the fast hand and the planner: `ATLAS_TRACE=<folder>`, one JSON line per event.
//! The lines hold screen text, so only a development build writes them.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::atlas::logfile;
use crate::support::dev_build;

const VAR: &str = "ATLAS_TRACE";

/// The default goes nowhere.
#[derive(Clone, Default)]
pub struct Trace(Option<Arc<Sink>>);

struct Sink {
    jobs: Sender<Job>,
    /// Who said last that the task is over.
    said: Mutex<&'static str>,
}

enum Job {
    Line(u64, Value),
    Flush(Sender<()>),
}

static APP: OnceLock<Trace> = OnceLock::new();

pub fn install() {
    let _ = APP.set(Trace::of(dev_build(), std::env::var_os(VAR)));
}

pub fn app() -> Trace {
    APP.get().cloned().unwrap_or_default()
}

impl Trace {
    /// Both are needed: a development build (`dev`) and a `folder`.
    pub fn of(dev: bool, folder: Option<OsString>) -> Trace {
        let folder = folder.filter(|f| !f.is_empty() && dev);
        let sink = folder.and_then(|folder| {
            let (jobs, rx) = channel();
            let folder = PathBuf::from(folder);
            let writer = move || {
                let mut failed = false;
                for job in rx {
                    match job {
                        Job::Line(task, line) => {
                            if let Err(e) = append(&folder, task, &line) {
                                if !std::mem::replace(&mut failed, true) {
                                    logfile::line(&format!("[atlas] no trace: {}", e.kind()));
                                }
                            }
                        }
                        Job::Flush(done) => drop(done.send(())),
                    }
                }
            };
            let thread = std::thread::Builder::new().name("atlas-trace".into());
            thread.spawn(writer).ok()?;
            Some(Arc::new(Sink {
                jobs,
                said: Mutex::new(""),
            }))
        });
        Trace(sink)
    }

    pub fn on(&self) -> bool {
        self.0.is_some()
    }

    /// `line` (an object) is built only where there is a trace.
    pub fn write(&self, task: u64, line: impl FnOnce() -> Value) {
        let Some(sink) = &self.0 else {
            return;
        };
        let mut line = line();
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        line["at"] = json!(now.map_or(0, |d| d.as_millis() as u64));
        line["task"] = json!(task);
        let _ = sink.jobs.send(Job::Line(task, line));
    }

    /// `who`: "hand" or "planner".
    pub fn said(&self, who: &'static str) {
        if let Some(sink) = &self.0 {
            *sink.said.lock().unwrap_or_else(|e| e.into_inner()) = who;
        }
    }

    pub fn end(&self, task: u64, outcome: &str, user: bool) {
        let Some(sink) = &self.0 else {
            return;
        };
        let said = std::mem::take(&mut *sink.said.lock().unwrap_or_else(|e| e.into_inner()));
        let by = match said {
            _ if user => "user",
            "" => "atlas",
            said => said,
        };
        self.write(
            task,
            || json!({"kind": "end", "outcome": outcome, "by": by}),
        );
    }

    /// Blocks until all lines so far are written.
    pub fn flush(&self) {
        let (done, wait) = channel();
        if let Some(sink) = &self.0 {
            let _ = sink.jobs.send(Job::Flush(done));
            let _ = wait.recv();
        }
    }
}

fn append(folder: &Path, task: u64, line: &Value) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let path = folder.join(format!("{task}.jsonl"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let mut file = std::io::BufWriter::new(file);
    writeln!(file, "{line}")?;
    file.flush()
}
