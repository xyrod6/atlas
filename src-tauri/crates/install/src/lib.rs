//! Installs into one folder and never writes or deletes outside it. Every download is pinned (address, size, SHA-256),
//! https only, from `fetch::HOSTS` also after a redirect, with no key, cookie or name. What it runs gets none of the
//! app's permissions, and downloaded packages run in a sandbox.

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
pub use sandbox::{sandboxed, sandboxed_with};
pub use small_model::{has_python, model_dir, python_path};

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
