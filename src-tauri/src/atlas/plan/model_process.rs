//! The process of the small model: `hand.py` in the Python that `atlas-install` put into `folder`.
//!
//! Atlas may press keys and look at the screen; the forty packages behind this process must not, and need nothing else
//! either. So it runs without Atlas' permissions (`programs::disclaimed`), and in a sandbox (`atlas_install::sandboxed`):
//! no internet, none of the user's files, no writing to the disk, no other programs. It gets questions on its stdin and
//! answers on its stdout, and that is all.
//! The script is handed over as an argument and not as a file that somebody could change before it is read.

use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};

use atlas_install::{model_dir, python_path, Installer};

use super::process::{adopt, Killer};
use crate::programs::{disclaimed, is_ours};
use crate::support::private_log;

/// What belongs to the small model, and nothing else. The installer fills it; the only place that names it is here.
pub fn folder(data_dir: &Path) -> PathBuf {
    data_dir.join("fast-model")
}

/// How the process is started. A test has a fake Python, which is a shell script.
#[derive(Clone, Copy)]
pub struct Engine {
    /// Whether everything is in `folder`.
    pub(super) ready: fn(&Path) -> bool,
    /// `script` on the model in `folder`; what it writes to stderr goes to the file `log`.
    pub(super) start: fn(&Path, &str, &Path) -> io::Result<Child>,
}

impl Engine {
    pub const INSTALLED: Engine = Engine {
        ready: |folder| Installer::small_model(folder.to_path_buf()).is_ready(),
        start,
    };
}

fn start(folder: &Path, script: &str, log: &Path) -> io::Result<Child> {
    let model = model_dir(folder);
    let args = ["-I", "-B", "-c", script, &model.to_string_lossy()].map(str::to_string);
    let child = sandboxed(folder, &python_path(folder), &args)?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(private_log(log)?)
        .spawn()?;
    let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    running.push(adopt(&child));
    Ok(child)
}

/// `exe` with `args`, locked up. It has to lie in `folder`, and nobody else may be able to change either.
fn sandboxed(folder: &Path, exe: &Path, args: &[String]) -> io::Result<Command> {
    let (folder, real) = (folder.canonicalize()?, exe.canonicalize()?);
    let on_the_way = |p: &Path| {
        p.ancestors()
            .take_while(|d| d.starts_with(&folder))
            .all(is_ours)
    };
    let called = exe.parent().map(Path::canonicalize).transpose()?;
    let fine = real.starts_with(&folder)
        && on_the_way(&real)
        && called.is_some_and(|d| d.starts_with(&folder) && on_the_way(&d));
    if !fine {
        return Err(io::Error::other(
            "the small model's Python is not as it was installed",
        ));
    }
    let mut cmd = atlas_install::sandboxed(&folder, exe);
    cmd.args(args)
        .env_clear()
        .env("PATH", "/var/empty")
        .env("HOME", &folder)
        .env("HF_HUB_OFFLINE", "1")
        .current_dir(&folder)
        .process_group(0);
    disclaimed(cmd)
}

static RUNNING: Mutex<Vec<Killer>> = Mutex::new(Vec::new());

/// Ends every process of the small model, before its files are deleted.
pub fn stop_all() {
    let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    for p in running.drain(..) {
        p.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    impl Engine {
        /// Ready when the files are there; not locked up, because the fakes write down what they were asked.
        pub const FAKE: Engine = Engine {
            ready: |folder| python_path(folder).exists() && model_dir(folder).exists(),
            start: |folder, script, log| {
                Command::new(python_path(folder))
                    .args(["-I", "-B", "-c", script])
                    .arg(model_dir(folder))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(private_log(log)?)
                    .spawn()
            },
        };
    }

    /// A model folder with a shell in the place of Python.
    fn with_a_shell() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let folder = folder(dir.path());
        std::fs::create_dir_all(folder.join("venv/bin")).unwrap();
        let python = python_path(&folder);
        std::fs::write(&python, std::fs::read("/bin/bash").unwrap()).unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        // macOS runs a copy of its own programs only when it is signed anew. The signing talks to services of
        // macOS and may fail on a very busy Mac, so it gets more than one try.
        let mut said = String::new();
        for wait in [0, 1, 3] {
            std::thread::sleep(std::time::Duration::from_secs(wait));
            let signed = Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-"])
                .arg(&python)
                .output()
                .unwrap();
            if signed.status.success() {
                return dir;
            }
            said = String::from_utf8_lossy(&signed.stderr).into_owned();
        }
        panic!("the shell could not be signed: {said}");
    }

    /// What `script` prints there.
    fn locked_up(dir: &Path, script: &str) -> String {
        let folder = folder(dir);
        let script = script.replace("DIR", &dir.display().to_string());
        let out = sandboxed(&folder, &python_path(&folder), &["-c".to_string(), script])
            .unwrap()
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn it_can_answer_and_do_nothing_else() {
        let dir = with_a_shell();
        let locked_up = |script: &str| locked_up(dir.path(), script);
        assert_eq!(locked_up("echo answer"), "answer\n");
        std::fs::write(dir.path().join("secret"), "x\n").unwrap();
        for deed in [
            "read x < DIR/secret",
            "echo x > DIR/file",
            "echo x > DIR/fast-model/file",
            "/bin/ls /",
            "echo x > /dev/udp/127.0.0.1/9",
        ] {
            let script = format!("( {deed} ) 2>/dev/null || echo no");
            assert_eq!(locked_up(&script), "no\n", "{deed}");
        }
        // It knows neither who the user is nor what else is set.
        assert_eq!(locked_up("echo \"$USER$CARGO_PKG_NAME\""), "\n");
    }

    #[test]
    fn a_python_from_elsewhere_or_that_others_can_change_is_not_started() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let folder = folder(dir.path());
        let bin = folder.join("venv/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let python = python_path(&folder);
        symlink("/bin/bash", &python).unwrap();
        assert!(sandboxed(&folder, &python, &[]).is_err(), "elsewhere");
        std::fs::remove_file(&python).unwrap();
        std::fs::copy("/bin/bash", &python).unwrap();
        assert!(sandboxed(&folder, &python, &[]).is_ok());
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(sandboxed(&folder, &python, &[]).is_err(), "anybody could");
    }

    /// Python and a model that are there but that the installer did not finish are not started.
    #[test]
    fn only_a_finished_installation_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        let folder = folder(dir.path());
        std::fs::create_dir_all(folder.join("venv/bin")).unwrap();
        std::fs::create_dir_all(model_dir(&folder)).unwrap();
        std::fs::write(python_path(&folder), "").unwrap();
        std::fs::write(model_dir(&folder).join("atlas.json"), "{}").unwrap();
        assert!((Engine::FAKE.ready)(&folder));
        assert!(!(Engine::INSTALLED.ready)(&folder));
    }
}
