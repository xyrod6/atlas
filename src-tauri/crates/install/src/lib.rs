//! Downloads what Atlas needs beside itself, checks it, and installs it into one folder: the small model with a Python
//! of its own (`Installer::small_model`), and any other set of files, such as the speech model (`Installer::files`).
//!
//! What holds for all of it:
//! - Nothing is written outside the folder that the `Installer` was made for, and nothing else is ever deleted.
//! - Every download is pinned: one fixed address, its size and its SHA-256. What differs is thrown away.
//! - https only, and only from the hosts in `fetch::HOSTS`, also after a redirect.
//! - No key, cookie or name is sent. The servers see an internet address and which file is asked for.
//! - `State::Ready` comes from a file that is written last. Whatever was interrupted is not ready, and goes on where it
//!   stopped the next time.
//! - The programs that it runs get none of the permissions of the app (`disclaimed`), and the packages that it
//!   downloads run in a sandbox (`sandboxed`).
//!
//! The crate knows nothing of windows or of the rest of Atlas; whoever uses it gets a `Status` at every change.

mod child;
mod disclaim;
mod fetch;
mod folder;
mod install;
mod sandbox;
mod small_model;

#[cfg(test)]
mod test_server;

pub use disclaim::disclaimed;
pub use fetch::{huggingface, Download};
pub use install::{Installer, State, Status, Step, Tell};
pub use sandbox::sandboxed;
pub use small_model::{model_dir, python_path};

/// Why a download or an installation stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    Cancelled,
    /// One plain sentence for the user.
    Failed(String),
}

impl Stop {
    pub(crate) fn failed(why: impl Into<String>) -> Stop {
        Stop::Failed(why.into())
    }

    /// For a file or folder that cannot be read or written. Without its path, which holds the user's name.
    pub(crate) fn disk(e: std::io::Error) -> Stop {
        Stop::Failed(match e.kind() {
            std::io::ErrorKind::StorageFull => "The disk is full.".into(),
            kind => format!("A file could not be read or written: {kind}."),
        })
    }
}
