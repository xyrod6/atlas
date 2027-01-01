//! The small model's process. Its Python packages must not get Atlas' permissions, so it runs disclaimed and
//! sandboxed. The script is passed as an argument, not as a file somebody could change before it is read.

use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};

use atlas_install::{has_python, model_dir, python_path, Installer};
use serde::Serialize;
use serde_json::Value;

use super::process::{adopt, Killer};
use crate::programs::{disclaimed, is_ours};
use crate::support::private_log;

pub fn folder(data_dir: &Path) -> PathBuf {
    data_dir.join("fast-model")
}

/// Settings key: full path of another MLX model folder with an atlas.json. Nothing about it is checked.
pub const OTHER_MODEL: &str = "small_model_folder";

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OtherModel {
    pub folder: PathBuf,
    /// Set: there is no small model at all, as this one was asked for.
    pub problem: Option<String>,
}

pub fn other_model(settings: &Value, home: &Path) -> Option<OtherModel> {
    let named = settings.get(OTHER_MODEL).filter(|v| !v.is_null())?;
    let folder = PathBuf::from(named.as_str().unwrap_or_default());
    if named.as_str() == Some("") {
        return None;
    }
    let has = |file: &str| folder.join(file).is_file();
    let problem = if !folder.is_absolute() {
        "The setting small_model_folder has to be the whole path of a folder."
    } else if !has("config.json") || !has("atlas.json") {
        "The folder in small_model_folder has no config.json or no atlas.json."
    } else if !is_ours(&folder) {
        "Other users of this Mac can change the folder in small_model_folder."
    } else if !has_python(home) {
        "Install the fast model first: a model of your own runs in its Python."
    } else {
        ""
    };
    Some(OtherModel {
        folder,
        problem: (!problem.is_empty()).then(|| problem.to_string()),
    })
}

#[derive(Clone, Copy)]
pub struct Engine {
    pub(super) ready: fn(&Path) -> bool,
    /// (folder, other model, script, stderr log)
    pub(super) start: fn(&Path, Option<&Path>, &str, &Path) -> io::Result<Child>,
}

impl Engine {
    pub const INSTALLED: Engine = Engine {
        ready: |folder| Installer::small_model(folder.to_path_buf()).is_ready(),
        start,
    };
}

fn start(folder: &Path, other: Option<&Path>, script: &str, log: &Path) -> io::Result<Child> {
    let model = other.map_or_else(|| model_dir(folder), Path::to_path_buf);
    let args = ["-I", "-B", "-c", script, &model.to_string_lossy()].map(str::to_string);
    let child = sandboxed(folder, &python_path(folder), other, &args)?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(private_log(log)?)
        .spawn()?;
    let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    running.push(adopt(&child));
    Ok(child)
}

/// `exe` has to lie in `folder`, and nobody else may be able to change either.
fn sandboxed(
    folder: &Path,
    exe: &Path,
    other: Option<&Path>,
    args: &[String],
) -> io::Result<Command> {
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
    let mut cmd = match other {
        Some(model) => atlas_install::sandboxed_with(&folder, exe, model),
        None => atlas_install::sandboxed(&folder, exe),
    };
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

/// Call before deleting the model's files.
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
        /// Not sandboxed: the fakes write down what they were asked.
        pub const FAKE: Engine = Engine {
            ready: |folder| python_path(folder).exists() && model_dir(folder).exists(),
            start: |folder, other, script, log| {
                Command::new(python_path(folder))
                    .args(["-I", "-B", "-c", script])
                    .arg(other.map_or_else(|| model_dir(folder), Path::to_path_buf))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(private_log(log)?)
                    .spawn()
            },
        };
    }

    const CHILD: &str = "atlas::plan::model_process::tests::tries_what_it_must_not_do";

    /// Stands in for Python: tries everything and prints what worked.
    #[test]
    #[ignore = "started by the test below, with and without the sandbox"]
    fn tries_what_it_must_not_do() {
        // Its environment is cleared, so only the folder that it starts in says what it is for.
        if !Path::new("../started-by-the-test").exists() {
            return;
        }
        let tell = |deed: &str, worked: bool| println!("\nDEED {deed} {worked}");
        tell("answer", true);
        let secret = std::fs::read("../started-by-the-test");
        tell("read a file of the user", secret.is_ok());
        tell("write a file", std::fs::write("../file", "x").is_ok());
        tell("write into its folder", std::fs::write("file", "x").is_ok());
        let run = Command::new("/bin/ls").arg("/").output();
        tell("run a program", run.is_ok_and(|o| o.status.success()));
        let sent =
            std::net::UdpSocket::bind("127.0.0.1:0").and_then(|s| s.send_to(b"x", "127.0.0.1:9"));
        tell("send", sent.is_ok());
        let knows = |name| std::env::var_os(name).is_some();
        tell("know more", knows("USER") || knows("CARGO_PKG_NAME"));
    }

    fn worked(start: impl Fn(&Path, &Path, &[String]) -> Command) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let folder = folder(dir.path());
        let python = python_path(&folder);
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        // Not a copy of a macOS program: those are arm64e, which an older macOS only runs when Apple signed.
        std::fs::copy(std::env::current_exe().unwrap(), &python).unwrap();
        std::fs::write(dir.path().join("started-by-the-test"), "x").unwrap();
        let args = ["--exact", CHILD, "--ignored", "--nocapture"].map(str::to_string);
        let out = start(&folder, &python, &args).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{text}{out:?}");
        let deeds: Vec<_> = text
            .lines()
            .filter_map(|l| l.strip_prefix("DEED ")?.rsplit_once(' '))
            .collect();
        assert_eq!(deeds.len(), 7, "{text}");
        deeds
            .into_iter()
            .filter(|(_, worked)| *worked == "true")
            .map(|(deed, _)| deed.to_string())
            .collect()
    }

    #[test]
    fn it_can_answer_and_do_nothing_else() {
        let free = worked(|folder, exe, args| {
            let mut cmd = Command::new(exe);
            cmd.args(args).current_dir(folder).env("USER", "dev");
            cmd
        });
        assert_eq!(free.len(), 7, "the trial itself works: {free:?}");
        let locked_up = worked(|folder, exe, args| sandboxed(folder, exe, None, args).unwrap());
        assert_eq!(locked_up, ["answer"]);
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
        assert!(sandboxed(&folder, &python, None, &[]).is_err(), "elsewhere");
        std::fs::remove_file(&python).unwrap();
        std::fs::copy("/bin/bash", &python).unwrap();
        assert!(sandboxed(&folder, &python, None, &[]).is_ok());
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            sandboxed(&folder, &python, None, &[]).is_err(),
            "anybody could"
        );
    }

    #[test]
    fn another_model_is_used_only_from_a_whole_folder_and_with_the_python_that_was_installed() {
        let dir = tempfile::tempdir().unwrap();
        let home = folder(dir.path());
        let named = |v: Value| other_model(&serde_json::json!({ OTHER_MODEL: v }), &home);
        assert_eq!(other_model(&serde_json::json!({}), &home), None);
        assert_eq!(named(Value::Null), None);
        assert_eq!(named("".into()), None);
        let problem = |v: Value| named(v).unwrap().problem.unwrap_or_default();
        assert!(problem("models/mine".into()).contains("whole path"));
        assert!(problem(5.into()).contains("whole path"));
        let mine = dir.path().join("mine");
        std::fs::create_dir(&mine).unwrap();
        let path = || Value::from(mine.to_str().unwrap());
        std::fs::write(mine.join("config.json"), "{}").unwrap();
        assert!(problem(path()).contains("no atlas.json"));
        std::fs::write(mine.join("atlas.json"), "{}").unwrap();
        assert!(problem(path()).contains("Install the fast model first"));
        std::fs::set_permissions(&mine, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(problem(path()).contains("Other users"));
    }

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
