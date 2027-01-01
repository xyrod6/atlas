//! One installation: what is there, and doing it on a thread of its own.
//!
//! `State::Ready` is never guessed. `folder::MARKER` is deleted before anything changes and written when everything is
//! done and checked; its text names exactly what was installed, so another version does not count either.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::fetch::{checked_total, is_file, Download, Fetcher, Net};
use crate::folder::{free_bytes, size_of, Folder, MARKER};
use crate::small_model::{Mac, SmallModel};
use crate::Stop;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// This Mac cannot run it.
    Unsupported,
    Absent,
    Installing,
    Ready,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Tools,
    Python,
    Packages,
    Model,
    Check,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    pub state: State,
    /// Only while it is installing.
    pub step: Option<Step>,
    pub done_bytes: u64,
    /// The files with a known size. Python and its packages are not counted.
    pub total_bytes: u64,
    /// `None` when the system does not tell.
    pub free_bytes: Option<u64>,
    /// What has to be free to install it now, with what is kept free beyond it; only with `Absent` and `Failed`.
    pub need_bytes: Option<u64>,
    /// One plain sentence; only with `Failed` and `Unsupported`.
    pub error: Option<String>,
    /// Of what is installed; only with `Ready`.
    pub version: Option<String>,
}

/// Hears every change, on the thread that makes it. It may ask for the `status`, but must not call `install`, `cancel` or
/// `remove`: they wait for that thread.
pub type Tell = Arc<dyn Fn(&Status) + Send + Sync>;

/// What is installed, and how.
pub(crate) trait Plan: Send + Sync {
    fn version(&self) -> &str;
    /// Other text for anything that is installed differently.
    fn mark(&self) -> String;
    /// Why this Mac cannot run it.
    fn unsupported(&self) -> Option<String> {
        None
    }
    /// All bytes that are downloaded with progress.
    fn total(&self) -> u64;
    /// What it takes on the disk.
    fn room(&self) -> u64 {
        self.total()
    }
    /// Whether the files are in `dir`, by name and size. Cheap: asked with every status.
    fn is_there(&self, dir: &Path) -> bool;
    fn run(&self, work: &Work) -> Result<(), Stop>;
}

/// What a running `Plan` has at hand.
pub(crate) struct Work<'a> {
    shared: &'a Shared,
    pub(crate) folder: &'a Folder,
    fetcher: &'a Fetcher,
}

impl Work<'_> {
    pub(crate) fn cancel(&self) -> &AtomicBool {
        &self.shared.cancel
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.shared.cancel.load(Ordering::SeqCst)
    }

    /// Ends the installation when the user asked for that.
    pub(crate) fn step(&self, step: Step) -> Result<(), Stop> {
        self.shared.change(true, |s| s.step = Some(step));
        if self.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        Ok(())
    }

    pub(crate) fn progress(&self, done: u64) {
        self.shared.change(false, |s| s.done_bytes = done);
    }

    /// Downloads `files`; `before` bytes of the whole installation were done already.
    pub(crate) fn fetch(&self, files: &[Download], before: u64) -> Result<(), Stop> {
        self.fetcher.all(files, self.folder, self.cancel(), &|n| {
            self.progress(before + n);
        })
    }
}

/// At most four messages a second; a change of state or step is told at once.
const TELL_EVERY: Duration = Duration::from_millis(250);
/// Kept free beyond what is installed.
const SPARE: u64 = 500_000_000;

struct Inner {
    status: Status,
    told: Option<Instant>,
}

struct Shared {
    dir: PathBuf,
    plan: Box<dyn Plan>,
    inner: Mutex<Inner>,
    cancel: AtomicBool,
    tell: Mutex<Option<Tell>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// Changes the status and tells it, unless the last time was just now and it is not worth it (`now`).
    fn change(&self, now: bool, f: impl FnOnce(&mut Status)) {
        let status = {
            let mut i = lock(&self.inner);
            f(&mut i.status);
            if !now && i.told.is_some_and(|t| t.elapsed() < TELL_EVERY) {
                return;
            }
            i.told = Some(Instant::now());
            self.look_at_disk(&mut i.status);
            i.status.clone()
        };
        let tell = lock(&self.tell).clone();
        if let Some(tell) = tell {
            tell(&status);
        }
    }

    fn is_ready(&self) -> bool {
        std::fs::symlink_metadata(&self.dir).is_ok_and(|m| m.is_dir())
            && std::fs::read_to_string(self.dir.join(MARKER)).is_ok_and(|m| m == self.plan.mark())
            && self.plan.is_there(&self.dir)
    }

    /// Sets what is on the disk, when nothing runs.
    fn look(&self, s: &mut Status) {
        (s.state, s.error) = match self.plan.unsupported() {
            Some(why) => (State::Unsupported, Some(why)),
            None if self.is_ready() => (State::Ready, None),
            None => (State::Absent, None),
        };
        s.step = None;
        let ready = s.state == State::Ready;
        s.done_bytes = if ready { s.total_bytes } else { 0 };
        s.version = ready.then(|| self.plan.version().to_string());
    }

    /// What has to be free before it starts.
    fn need(&self) -> u64 {
        let missing = self.plan.room().saturating_sub(size_of(&self.dir));
        missing.saturating_add(SPARE)
    }

    fn look_at_disk(&self, s: &mut Status) {
        s.free_bytes = free_bytes(&self.dir);
        s.need_bytes = matches!(s.state, State::Absent | State::Failed).then(|| self.need());
    }

    fn run(&self, net: Net) -> Result<(), Stop> {
        let folder = Folder::open(&self.dir)?;
        // From here on it is not complete any more, whatever was there.
        folder.delete(MARKER)?;
        let need = self.need();
        if let Some(free) = free_bytes(folder.path()).filter(|free| *free < need) {
            return Err(Stop::Failed(format!(
                "There is not enough free space on the disk: {} MB are needed, {} MB are free.",
                need.div_ceil(1_000_000),
                free / 1_000_000
            )));
        }
        let fetcher = Fetcher::new(net)?;
        let work = Work {
            shared: self,
            folder: &folder,
            fetcher: &fetcher,
        };
        self.plan.run(&work)?;
        if !self.plan.is_there(folder.path()) {
            return Err(Stop::failed("The installation is not complete. Try again."));
        }
        folder.write(MARKER, self.plan.mark().as_bytes())
    }
}

/// Installs one thing into one folder, and removes it.
pub struct Installer {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
    net: Net,
}

impl Installer {
    /// The small model and its Python, in `dir` (absolute), which belongs to this installation alone.
    pub fn small_model(dir: PathBuf) -> Installer {
        Installer::with(dir, Box::new(SmallModel::new(Mac::here())), Net::REAL)
    }

    /// `files` in `dir` (absolute), which belongs to this installation alone. An error, for developers, when the list
    /// holds an address, a fingerprint or a path that is not allowed.
    pub fn files(dir: PathBuf, version: &str, files: Vec<Download>) -> Result<Installer, String> {
        Installer::files_with(dir, version, files, Net::REAL)
    }

    pub(crate) fn files_with(
        dir: PathBuf,
        version: &str,
        files: Vec<Download>,
        net: Net,
    ) -> Result<Installer, String> {
        let plan = Files {
            version: version.to_string(),
            total: checked_total(&files, &net)?,
            files,
        };
        Ok(Installer::with(dir, Box::new(plan), net))
    }

    pub(crate) fn with(dir: PathBuf, plan: Box<dyn Plan>, net: Net) -> Installer {
        let mut status = Status {
            state: State::Absent,
            step: None,
            done_bytes: 0,
            total_bytes: plan.total(),
            free_bytes: None,
            need_bytes: None,
            error: None,
            version: None,
        };
        let shared = Shared {
            dir,
            plan,
            inner: Mutex::new(Inner {
                status: status.clone(),
                told: None,
            }),
            cancel: AtomicBool::new(false),
            tell: Mutex::new(None),
        };
        shared.look(&mut status);
        lock(&shared.inner).status = status;
        Installer {
            shared: Arc::new(shared),
            thread: Mutex::new(None),
            net,
        }
    }

    /// Who hears every change.
    pub fn on_change(&self, tell: Tell) {
        *lock(&self.shared.tell) = Some(tell);
    }

    pub fn dir(&self) -> &Path {
        &self.shared.dir
    }

    pub fn is_ready(&self) -> bool {
        self.now().status.state == State::Ready
    }

    fn now(&self) -> MutexGuard<'_, Inner> {
        let mut i = lock(&self.shared.inner);
        // Files may have been deleted by hand since.
        if matches!(i.status.state, State::Ready | State::Absent) {
            self.shared.look(&mut i.status);
        }
        i
    }

    pub fn status(&self) -> Status {
        let mut i = self.now();
        self.shared.look_at_disk(&mut i.status);
        i.status.clone()
    }

    /// Starts the installation, or goes on with it; nothing when it runs or is done.
    pub fn install(&self) -> Status {
        let mut thread = lock(&self.thread);
        let now = self.status();
        if matches!(
            now.state,
            State::Installing | State::Ready | State::Unsupported
        ) {
            return now;
        }
        if let Some(old) = thread.take() {
            let _ = old.join();
        }
        self.shared.cancel.store(false, Ordering::SeqCst);
        self.shared.change(true, |s| {
            (s.state, s.step, s.error) = (State::Installing, None, None);
        });
        let (shared, net) = (self.shared.clone(), self.net);
        let started = std::thread::Builder::new()
            .name("atlas-install".into())
            .spawn(move || {
                let end = shared.run(net);
                shared.change(true, |s| match end {
                    Ok(()) | Err(Stop::Cancelled) => shared.look(s),
                    Err(Stop::Failed(why)) => {
                        (s.state, s.step, s.error) = (State::Failed, None, Some(why));
                    }
                });
            });
        match started {
            Ok(t) => *thread = Some(t),
            Err(_) => self.shared.change(true, |s| {
                let why = "The installation could not start.".to_string();
                (s.state, s.error) = (State::Failed, Some(why));
            }),
        }
        self.status()
    }

    /// Stops a running installation and waits for its end, a fraction of a second. What is downloaded stays for the
    /// next time. To be called when Atlas quits, too.
    pub fn cancel(&self) -> Status {
        let mut thread = lock(&self.thread);
        self.shared.cancel.store(true, Ordering::SeqCst);
        if let Some(t) = thread.take() {
            let _ = t.join();
        }
        self.status()
    }

    /// Deletes the folder of this installation with everything in it. Whatever uses the files has to be stopped before.
    /// The error is one plain sentence; a folder that this crate did not make is never touched.
    pub fn remove(&self) -> Result<Status, String> {
        let mut thread = lock(&self.thread);
        self.shared.cancel.store(true, Ordering::SeqCst);
        if let Some(t) = thread.take() {
            let _ = t.join();
        }
        let there = std::fs::symlink_metadata(&self.shared.dir).is_ok();
        let removed = if there {
            Folder::open(&self.shared.dir).and_then(Folder::remove)
        } else {
            Ok(())
        };
        self.shared.change(true, |s| self.shared.look(s));
        match removed {
            Ok(()) => Ok(self.status()),
            Err(Stop::Failed(why)) => Err(why),
            Err(Stop::Cancelled) => Err("It was stopped.".into()),
        }
    }
}

impl Drop for Installer {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A plan that is only files.
struct Files {
    version: String,
    files: Vec<Download>,
    total: u64,
}

impl Plan for Files {
    fn version(&self) -> &str {
        &self.version
    }

    fn mark(&self) -> String {
        mark(&self.version, &self.files, "")
    }

    fn total(&self) -> u64 {
        self.total
    }

    fn is_there(&self, dir: &Path) -> bool {
        self.files
            .iter()
            .all(|f| is_file(&dir.join(&f.target), f.size))
    }

    fn run(&self, work: &Work) -> Result<(), Stop> {
        work.step(Step::Model)?;
        work.fetch(&self.files, 0)?;
        // Every file was checked before it got its name.
        work.step(Step::Check)
    }
}

/// The text of the marker: the version, and a fingerprint of everything that makes up the installation.
pub(crate) fn mark(version: &str, files: &[Download], more: &str) -> String {
    let mut hash = Sha256::new();
    for f in files {
        hash.update(format!("{} {} {}\n", f.sha256, f.size, f.target));
    }
    hash.update(more);
    format!("{version} {:x}\n", hash.finalize())
}

#[cfg(test)]
#[path = "install_tests.rs"]
pub(crate) mod tests;
