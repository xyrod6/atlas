//! Programs that the user installed and signed in to themselves: `claude` and `codex`. Atlas runs them as they are. It
//! never offers a login, never reads, keeps or passes on their sign-in, and never learns whose account it is.
//!
//! A program counts only when nobody else could have put or changed it there: the file and its folder belong to the user
//! or to the system, and nobody else may write to them but an administrator of this Mac. It is always started by its full path.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub use atlas_install::disclaimed;
use serde::Serialize;

use crate::atlas::plan::codex;

/// Where installers put them, below the home folder and elsewhere. An app that is started from the Finder has no `PATH`
/// of a terminal, and running the user's shell to ask for it would run everything in its start files.
const HOME_DIRS: [&str; 9] = [
    ".local/bin",
    ".claude/local",
    "bin",
    ".npm-global/bin",
    ".bun/bin",
    ".volta/bin",
    ".asdf/shims",
    ".local/share/mise/shims",
    "Library/pnpm",
];
const DIRS: [&str; 3] = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"];
/// Node versions, each with a `bin` of its own.
const NODE_DIRS: [&str; 2] = [".nvm/versions/node", ".local/share/fnm/node-versions"];

const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

fn folders() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut all: Vec<PathBuf> = Vec::new();
    if let Some(home) = home.filter(|h| h.is_absolute()) {
        all.extend(HOME_DIRS.iter().map(|d| home.join(d)));
        for versions in NODE_DIRS {
            let Ok(there) = std::fs::read_dir(home.join(versions)) else {
                continue;
            };
            let mut there: Vec<PathBuf> = there.flatten().map(|e| e.path()).collect();
            // The newest first, as far as names can tell.
            there.sort();
            for v in there.into_iter().rev() {
                all.push(v.join("bin"));
                all.push(v.join("installation/bin"));
            }
        }
    }
    all.extend(DIRS.iter().map(PathBuf::from));
    all
}

/// Only this user, the system or an administrator could have put it there. Homebrew's folders belong to the group of the
/// administrators; the usual group of a user ("staff") has every other user of this Mac in it, so that one may not write.
pub fn is_ours(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: plain C call without arguments.
    let me = unsafe { libc::getuid() };
    std::fs::metadata(path).is_ok_and(|m| only_ours(me, m.uid(), m.gid(), m.mode()))
}

fn only_ours(me: u32, owner: u32, group: u32, mode: u32) -> bool {
    const WHEEL: u32 = 0;
    const ADMIN: u32 = 80;
    let group_may_write = mode & 0o020 != 0;
    (owner == me || owner == 0)
        && mode & 0o002 == 0
        && (!group_may_write || [WHEEL, ADMIN].contains(&group))
}

fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(real) = path.canonicalize() else {
        return false;
    };
    let runs =
        std::fs::metadata(&real).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    let folders = [path.parent(), real.parent()];
    runs && is_ours(&real) && folders.into_iter().flatten().all(is_ours)
}

fn find_in(name: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    folders.iter().map(|d| d.join(name)).find(|p| is_program(p))
}

/// The full path of `name`, when the user has it.
pub fn find(name: &str) -> Option<PathBuf> {
    find_in(name, &folders())
}

/// The `PATH` for a program at `exe`: its own folder, because some of them are scripts that start a `node` beside them,
/// and the usual ones.
pub fn path_for(exe: &Path) -> std::ffi::OsString {
    let mut all: Vec<PathBuf> = exe.parent().map(Path::to_path_buf).into_iter().collect();
    all.extend(
        [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
        ]
        .map(PathBuf::from)
        .into_iter()
        .filter(|d| is_ours(d)),
    );
    std::env::join_paths(all).unwrap_or_else(|_| "/usr/bin:/bin".into())
}

/// What a program inherits: whose Mac it is, its language, and how it reaches the internet. Nothing else does: another
/// variable may send the requests to another address, bill another account, or hand a program code to load first.
const ENV: [&str; 13] = [
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "HTTPS_PROXY",
    "https_proxy",
    "NO_PROXY",
    "SSL_CERT_FILE",
];

/// A start of the program at `exe`, with a clean environment.
pub fn command(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear().env("PATH", path_for(exe));
    for name in ENV {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(name, v);
        }
    }
    cmd
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Probe {
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    /// `None`: it could not be told.
    pub signed_in: Option<bool>,
    /// Whether Atlas uses this version; `None` while that is not known, and where every version will do.
    pub supported: Option<bool>,
    /// The newest version that Atlas uses, where a newer one is refused.
    pub checked_version: Option<&'static str>,
}

/// Is it there, which version, and is somebody signed in? The last by its exit code alone: what it prints may name the
/// account, so that goes nowhere.
fn probe(exe: Option<PathBuf>, signed_in: &[&str]) -> Probe {
    let Some(exe) = exe else {
        return Probe::default();
    };
    let version = run(&exe, &["--version"], true)
        .filter(|(code, _)| *code == 0)
        .and_then(|(_, text)| version_in(&text));
    Probe {
        installed: true,
        path: Some(exe.to_string_lossy().into_owned()),
        version,
        signed_in: match run(&exe, signed_in, false) {
            Some((0, _)) => Some(true),
            Some((1, _)) => Some(false),
            _ => None,
        },
        ..Probe::default()
    }
}

pub fn claude() -> Probe {
    probe(find("claude"), &["auth", "status"])
}

pub fn codex() -> Probe {
    with_limit(probe(find("codex"), &["login", "status"]))
}

fn with_limit(probe: Probe) -> Probe {
    Probe {
        supported: probe.installed.then(|| {
            let version = probe.version.as_deref();
            version.is_some_and(codex::is_checked)
        }),
        checked_version: Some(codex::CHECKED),
        ..probe
    }
}

/// The first word that looks like a version: "2.1.0 (Claude Code)", "codex-cli 0.180.0".
pub fn version_in(text: &str) -> Option<String> {
    text.split_whitespace()
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.'))
        .filter(|w| w.len() < 40)
        .map(str::to_string)
}

/// Exit code and, when asked for, the beginning of what it printed. `None`: it did not run or did not end in time.
pub fn run(exe: &Path, args: &[&str], read: bool) -> Option<(i32, String)> {
    use std::io::Read;
    let mut cmd = command(exe);
    cmd.args(args);
    let mut child = disclaimed(cmd)
        .ok()?
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(if read { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let out = child.stdout.take().map(|o| {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = o.take(64 * 1024).read_to_end(&mut text);
            String::from_utf8_lossy(&text).into_owned()
        })
    });
    let began = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(end)) => break end.code()?,
            Ok(None) if began.elapsed() < PROBE_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let text = out.and_then(|t| t.join().ok()).unwrap_or_default();
    Some((code, text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn a_program_that_others_could_have_changed_is_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let folders = [dir.path().to_path_buf()];
        assert_eq!(find_in("claude", &folders), None);
        let p = script(dir.path(), "claude", "");
        assert_eq!(find_in("claude", &folders), Some(p.clone()));

        let mode = |path: &Path, m| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(m)).unwrap();
        };
        mode(&p, 0o757);
        assert_eq!(
            find_in("claude", &folders),
            None,
            "everybody may write the file"
        );
        mode(&p, 0o755);
        mode(dir.path(), 0o777);
        assert_eq!(
            find_in("claude", &folders),
            None,
            "everybody may write the folder"
        );
        mode(dir.path(), 0o700);
        mode(&p, 0o644);
        assert_eq!(find_in("claude", &folders), None, "it is no program");
    }

    #[test]
    fn of_the_groups_only_the_administrators_may_write() {
        let (me, staff, admin) = (501, 20, 80);
        for (owner, group, mode, ours) in [
            (me, staff, 0o755, true),
            (0, 0, 0o755, true),
            // As Homebrew makes them.
            (me, admin, 0o775, true),
            (0, 0, 0o775, true),
            (me, staff, 0o775, false),
            (me, 701, 0o775, false),
            (me, admin, 0o777, false),
            (502, admin, 0o755, false),
        ] {
            assert_eq!(
                only_ours(me, owner, group, mode),
                ours,
                "{owner} {group} {mode:o}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let p = script(dir.path(), "claude", "");
        std::os::unix::fs::chown(&p, None, Some(staff)).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(find_in("claude", &[dir.path().to_path_buf()]), None);
    }

    #[test]
    fn a_link_is_judged_by_what_it_leads_to() {
        let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let real = script(there.path(), "real", "");
        std::os::unix::fs::symlink(&real, here.path().join("claude")).unwrap();
        let folders = [here.path().to_path_buf()];
        assert!(find_in("claude", &folders).is_some());
        std::fs::set_permissions(there.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(find_in("claude", &folders), None);
    }

    #[test]
    fn a_probe_tells_the_version_and_the_sign_in_and_no_name() {
        let dir = tempfile::tempdir().unwrap();
        let body = |code: u8| {
            format!(
                r#"if [ "$1" = --version ]; then echo "2.1.7 (Claude Code)"; else echo '{{"email":"someone@example.com"}}'; exit {code}; fi"#
            )
        };
        let of = |code| {
            probe(
                Some(script(dir.path(), "claude", &body(code))),
                &["auth", "status"],
            )
        };
        let p = of(0);
        assert_eq!(
            (p.version.as_deref(), p.signed_in),
            (Some("2.1.7"), Some(true))
        );
        assert!(!format!("{p:?}").contains("example.com"));
        assert_eq!(of(1).signed_in, Some(false));
        assert_eq!(of(64).signed_in, None, "a version without the command");
        assert_eq!(probe(None, &[]), Probe::default());
    }

    #[test]
    fn a_codex_that_is_too_new_is_told_apart_from_one_that_is_missing() {
        let of = |version: Option<&str>| {
            with_limit(Probe {
                installed: true,
                version: version.map(str::to_string),
                ..Probe::default()
            })
        };
        assert_eq!(of(Some("0.180.0")).supported, Some(true));
        assert_eq!(of(Some("0.181.0")).supported, Some(false));
        assert_eq!(
            of(None).supported,
            Some(false),
            "nor is one that does not say"
        );
        let missing = with_limit(Probe::default());
        assert_eq!(missing.supported, None);
        // The hint how to install it names the version.
        assert_eq!(missing.checked_version, Some("0.180.0"));
    }

    #[test]
    fn versions_are_found_in_what_programs_print() {
        assert_eq!(
            version_in("codex-cli 0.180.0\n").as_deref(),
            Some("0.180.0")
        );
        assert_eq!(version_in("no version here"), None);
    }
}
