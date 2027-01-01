//! What Atlas holds down: a key or button that went down comes up again, also when whoever pressed it hangs or is
//! gone. Only what went through `press` is lifted, so a key the person holds is not touched.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::action::RefuseReason;
use super::actuate::{PostErr, SyntheticEvent};

pub const WATCH: Duration = Duration::from_millis(10);
/// For a hold without a time of its own.
pub const LONGEST: Duration = Duration::from_secs(10);
const TRIES: u32 = 100;

pub type Gate = Arc<dyn Fn() -> Result<(), RefuseReason> + Send + Sync>;

pub trait HoldPost: Send {
    fn post(&mut self, pid: i32, ev: &SyntheticEvent) -> Result<(), PostErr>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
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
    failed: u32,
}

struct State {
    /// In the order they went down; lifted in reverse.
    down: Vec<Down>,
    post: Box<dyn HoldPost>,
    next_id: u64,
    watched: bool,
}

impl State {
    /// An up that fails stays in the list for the watcher.
    fn lift(&mut self, which: impl Fn(&Down) -> bool) -> usize {
        let before = self.down.len();
        for mut d in std::mem::take(&mut self.down).into_iter().rev() {
            if which(&d) {
                // Retried at once: what comes next may press the same key again.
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

/// One per desk.
pub struct Holds {
    state: Arc<Mutex<State>>,
    watch: bool,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    // What a panic left behind is still to be lifted.
    state.lock().unwrap_or_else(|e| e.into_inner())
}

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

    /// No watcher: the test calls `look`.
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

    /// `up` is sent at the latest after `most`, or as soon as `gate` refuses. `Err`: nothing went down.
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
