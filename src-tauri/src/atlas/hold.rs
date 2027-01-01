//! What Atlas holds down. A key or a mouse button that went down comes up again, whatever happens to the one who
//! pressed it: the thing and the event that lifts it are written down here before it goes down, and it is lifted
//! - when it is released, by name or with all the others (`Holds::release`, `Holds::release_all`);
//! - by the watcher, within `WATCH` of the moment its gate refuses (a stop, the person's hands, secure input, the lock)
//!   or its longest time is over, also while whoever pressed it hangs or is gone;
//! - when the `Holds` are dropped.
//!
//! Only what was pressed through `press` is ever lifted, so a key that the person holds is not touched. What nothing in
//! this process can help against is the process being killed.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::action::RefuseReason;
use super::actuate::{PostErr, SyntheticEvent};

/// How often the watcher looks while something is down.
pub const WATCH: Duration = Duration::from_millis(10);
/// The longest a thing without a time of its own stays down.
pub const LONGEST: Duration = Duration::from_secs(10);
/// An up that could not be sent is tried again so many times.
const TRIES: u32 = 100;

pub type Gate = Arc<dyn Fn() -> Result<(), RefuseReason> + Send + Sync>;

/// Sends the events of what is held, from whichever thread lifts it.
pub trait HoldPost: Send {
    fn post(&mut self, pid: i32, ev: &SyntheticEvent) -> Result<(), PostErr>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    /// By its key code.
    Key(u16),
    Mouse,
}

struct Down {
    id: u64,
    what: Held,
    pid: i32,
    up: SyntheticEvent,
    gate: Gate,
    until: Instant,
    /// How often its up could not be sent.
    failed: u32,
}

struct State {
    /// In the order they went down; they are lifted in the reverse one.
    down: Vec<Down>,
    post: Box<dyn HoldPost>,
    next_id: u64,
    watched: bool,
}

impl State {
    /// Lifts what `which` names. An up that fails stays in the list for the watcher.
    fn lift(&mut self, which: impl Fn(&Down) -> bool) -> usize {
        let before = self.down.len();
        for mut d in std::mem::take(&mut self.down).into_iter().rev() {
            if which(&d) {
                // Twice at once: what comes next may press the same key again.
                if (0..2).any(|_| self.post.post(d.pid, &d.up).is_ok()) {
                    continue;
                }
                d.failed += 1;
                if d.failed >= TRIES {
                    continue;
                }
            }
            self.down.insert(0, d);
        }
        before - self.down.len()
    }
}

/// See the module's documentation. One per desk.
pub struct Holds {
    state: Arc<Mutex<State>>,
    watch: bool,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    // What a panic left behind is still to be lifted.
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// One look of the watcher.
fn look(state: &Mutex<State>, now: Instant) {
    let gates: Vec<(u64, Gate)> = lock(state)
        .down
        .iter()
        .map(|d| (d.id, d.gate.clone()))
        .collect();
    // Asked without the lock: a release must not wait for the answer.
    let refused: Vec<u64> = gates
        .into_iter()
        .filter(|(_, gate)| gate().is_err())
        .map(|(id, _)| id)
        .collect();
    let lifted = lock(state).lift(|d| refused.contains(&d.id) || d.failed > 0 || now >= d.until);
    if lifted > 0 {
        crate::atlas::logfile::line(&format!(
            "[atlas-hold] let go of {lifted}, refused {}",
            refused.len()
        ));
    }
}

impl Holds {
    pub fn new(post: Box<dyn HoldPost>) -> Holds {
        Holds {
            state: Arc::new(Mutex::new(State {
                down: Vec::new(),
                post,
                next_id: 0,
                watched: false,
            })),
            watch: true,
        }
    }

    /// Nobody looks but the test (`look`).
    #[cfg(test)]
    pub fn unwatched(post: Box<dyn HoldPost>) -> Holds {
        let mut holds = Holds::new(post);
        holds.watch = false;
        holds
    }

    #[cfg(test)]
    pub fn look(&self, now: Instant) {
        look(&self.state, now);
    }

    /// Sends `down`, which `up` lifts again: at the latest after `most`, and as soon as `gate` refuses. `Err`: it did
    /// not go down.
    pub fn press(
        &self,
        what: Held,
        pid: i32,
        (down, up): (SyntheticEvent, SyntheticEvent),
        gate: Gate,
        most: Duration,
    ) -> Result<(), PostErr> {
        let mut s = lock(&self.state);
        if self.watch && !s.watched {
            let state = self.state.clone();
            let watcher = move || loop {
                std::thread::sleep(WATCH);
                look(&state, Instant::now());
                let mut s = lock(&state);
                if s.down.is_empty() {
                    s.watched = false;
                    return;
                }
            };
            // Without the watcher nothing goes down.
            std::thread::Builder::new()
                .name("atlas-holds".into())
                .spawn(watcher)
                .map_err(|_| PostErr)?;
            s.watched = true;
        }
        let id = s.next_id;
        s.next_id += 1;
        // Written down first: a panic in `post` may come after the event went out.
        s.down.push(Down {
            id,
            what,
            pid,
            up,
            gate,
            until: Instant::now() + most,
            failed: 0,
        });
        s.post.post(pid, &down).inspect_err(|_| {
            s.down.pop();
        })
    }

    pub fn release(&self, what: Held) {
        lock(&self.state).lift(|d| d.what == what);
    }

    pub fn release_all(&self) {
        lock(&self.state).lift(|_| true);
    }

    /// The apps the held things are aimed at.
    pub fn pids(&self) -> Vec<i32> {
        lock(&self.state).down.iter().map(|d| d.pid).collect()
    }
}

impl Drop for Holds {
    fn drop(&mut self) {
        let mut s = lock(&self.state);
        while !s.down.is_empty() {
            s.lift(|_| true);
        }
    }
}
