//! Runs the programs of an installation: always by their full path, with a fixed list of arguments, without a shell.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::disclaim::disclaimed;
use crate::folder::Folder;
use crate::install::Work;
use crate::Stop;

/// What the programs report, for somebody who looks for a fault. It is deleted when the installation is complete.
pub(crate) const LOG: &str = "install.log";
/// The home folder that the programs get.
pub(crate) const HOME: &str = "home";
/// After this long a program is stuck. Long enough for the packages on a slow connection.
const MOST: Duration = Duration::from_secs(60 * 60);

/// `exe`, prepared (`prepared`).
pub(crate) fn program(exe: &Path, work: &Work) -> Command {
    prepared(Command::new(exe), work)
}

/// `c` with an environment of its own, in which every folder it may write into lies in the folder of the
/// installation. No variable of the user's (an index, a proxy, a token) reaches it.
pub(crate) fn prepared(mut c: Command, work: &Work) -> Command {
    let dir = work.folder.path();
    let home = dir.join(HOME);
    c.env_clear()
        // An empty folder of the system. On a Mac without developer tools, some programs in /usr/bin only ask the user
        // to install them; uv looks for one of those and does without it when it is not found.
        .env("PATH", "/var/empty")
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .env("NO_PROXY", "*")
        .env("UV_NO_CONFIG", "1")
        .env("UV_NO_PROGRESS", "1")
        .env("UV_CACHE_DIR", dir.join("cache"))
        .env("UV_PYTHON_INSTALL_DIR", dir.join("python"))
        .env("UV_PYTHON_INSTALL_BIN", "0")
        .env("UV_PYTHON_PREFERENCE", "only-managed")
        .env("UV_PYTHON_CACHE_DIR", dir.join("cache/python"))
        .env("UV_TOOL_DIR", home.join("tools"))
        .env("UV_TOOL_BIN_DIR", home.join("bin"))
        .env("UV_CREDENTIALS_DIR", home.join("credentials"))
        .env("HF_HUB_OFFLINE", "1")
        .current_dir(dir);
    c
}

/// Starts `c` in a group of its own, without the permissions of Atlas. What it reports goes to the log in `folder`.
fn start(c: Command, folder: &Folder, why: &str) -> Result<Child, Stop> {
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(folder.path().join(LOG))
        .map_err(Stop::disk)?;
    let lock = folder.lock_for_child().map_err(Stop::disk)?;
    disclaimed(c)
        .and_then(|mut c| {
            c.stdin(Stdio::from(lock))
                .stdout(Stdio::null())
                .stderr(Stdio::from(log))
                .process_group(0)
                .spawn()
        })
        .map_err(|_| Stop::failed(why))
}

/// Runs `c` to its end; `Failed(why)` when it does not succeed. It is killed, with all it started, when the user cancels.
pub(crate) fn run(c: Command, work: &Work, why: &str) -> Result<(), Stop> {
    let failed = || Stop::failed(why);
    let mut child = start(c, work.folder, why)?;
    let began = Instant::now();
    loop {
        let end = child.try_wait().map_err(Stop::disk)?;
        if let Some(end) = end {
            return if end.success() { Ok(()) } else { Err(failed()) };
        }
        let cancelled = work.is_cancelled();
        if cancelled || began.elapsed() > MOST {
            // SAFETY: a plain system call. The child was not waited for yet, so its id, which is also the id of its
            // group, cannot belong to another process.
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            let _ = child.wait();
            return Err(if cancelled { Stop::Cancelled } else { failed() });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disclaim::tests::answers_for_itself;

    #[test]
    fn the_programs_of_an_installation_do_not_get_the_permissions_of_atlas() {
        let dir = tempfile::tempdir().unwrap();
        let folder = Folder::open(&dir.path().canonicalize().unwrap().join("model")).unwrap();
        let mut sleep = Command::new("/bin/sleep");
        sleep.env_clear().arg("20");
        let mut child = start(sleep, &folder, "no").unwrap();
        let own = answers_for_itself(&child);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(own);
    }
}
