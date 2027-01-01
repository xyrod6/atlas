use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::fetch::Net;
use crate::install::tests::{until, wait};
use crate::install::{Installer, State, Status};
use crate::test_server::{bytes, sha, Act, Server};

/// In place of uv. It writes down how it was called, and makes what uv would make. `fail-<command>` and
/// `hang-<command>` beside the folder of the installation make it fail or never end.
const FAKE_UV: &str = r#"#!/bin/sh
echo "uv $*" >> ../calls
/usr/bin/env >> ../env
if [ -e "../fail-$1" ]; then exit 1; fi
if [ -e "../hang-$1" ]; then
  (while :; do echo x >> ../beat; /bin/sleep 0.02; done) &
  wait
fi
case "$1" in
  python) /bin/mkdir -p python/p cache
    printf '#!/bin/sh\necho "python $*" >> ../calls\n/usr/bin/env >> ../env\n[ ! -e ../fail-check ]\n' > python/p/python
    /bin/chmod +x python/p/python ;;
  venv) /bin/rm -rf venv; /bin/mkdir -p venv/bin; /bin/ln -s "$PWD/python/p/python" venv/bin/python ;;
esac
"#;

const ARM: Mac = Mac {
    macos: Some(15),
    apple_silicon: true,
};

struct Case {
    server: Server,
    tmp: tempfile::TempDir,
    archive: Vec<u8>,
    weights: Vec<u8>,
}

fn archive(program: &str) -> Vec<u8> {
    let tmp = tempfile::tempdir().unwrap();
    let uv = tmp.path().join(UV_MEMBER);
    std::fs::create_dir(uv.parent().unwrap()).unwrap();
    std::fs::write(&uv, program).unwrap();
    std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new("/usr/bin/tar")
        .args(["-czf", "-", "-C"])
        .arg(tmp.path())
        .arg(UV_MEMBER)
        .output()
        .unwrap();
    assert!(out.status.success());
    out.stdout
}

fn case(acts: Vec<Act>) -> Case {
    let (archive, weights) = (archive(FAKE_UV), bytes(50_000));
    Case {
        server: Server::new(
            vec![("uv.tar.gz", archive.clone()), ("weights", weights.clone())],
            acts,
        ),
        tmp: tempfile::tempdir().unwrap(),
        archive,
        weights,
    }
}

impl Case {
    fn dir(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap().join("m")
    }

    fn plan(&self) -> SmallModel {
        let on = |name, body: &[u8], target: &str| Download {
            target: target.into(),
            ..self.server.file(name, body)
        };
        SmallModel {
            mac: ARM,
            archive: on("uv.tar.gz", &self.archive, "tools/uv.tar.gz"),
            uv: (FAKE_UV.len() as u64, sha(FAKE_UV.as_bytes())),
            files: vec![on("weights", &self.weights, "model/weights")],
            // The fake Python is a script that writes down how it was called.
            locked_up: |_, exe| Command::new(exe),
        }
    }

    fn installer(&self) -> Installer {
        self.with(self.plan())
    }

    fn with(&self, plan: SmallModel) -> Installer {
        Installer::with(self.dir(), Box::new(plan), Net::LOCAL)
    }

    fn end(&self) -> Status {
        let i = self.installer();
        i.install();
        wait(&i)
    }

    fn calls(&self) -> Vec<String> {
        let all = std::fs::read_to_string(self.tmp.path().join("calls")).unwrap_or_default();
        let first_two = |l: &str| l.split(' ').take(2).collect::<Vec<_>>().join(" ");
        all.lines().map(first_two).collect()
    }

    fn set(&self, name: &str, on: bool) {
        let path = self.tmp.path().join(name);
        if on {
            std::fs::write(path, "").unwrap();
        } else {
            std::fs::remove_file(path).unwrap();
        }
    }
}

const ALL: [&str; 4] = ["uv python", "uv venv", "uv pip", "python -I"];

#[test]
fn it_installs_everything_and_keeps_only_what_is_needed() {
    let c = case(vec![]);
    let end = c.end();
    assert_eq!(
        (end.state, end.version.as_deref()),
        (State::Ready, Some(VERSION))
    );
    assert_eq!(end.total_bytes, c.archive.len() as u64 + 200_000);
    assert_eq!(c.calls(), ALL);
    let mut names: Vec<_> = std::fs::read_dir(c.dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    let want = [
        ".atlas-install",
        "complete",
        "environment",
        "model",
        "python",
        "requirements.lock",
        "venv",
    ];
    assert_eq!(names, want);
    assert_eq!(
        std::fs::read_to_string(c.dir().join("model/atlas.json")).unwrap(),
        SETTINGS
    );
    assert_eq!(c.end().state, State::Ready);
    assert_eq!(c.calls(), ALL, "nothing is done twice");
}

#[test]
fn the_programs_see_only_their_own_folders() {
    std::env::set_var("UV_INDEX_URL", "https://example.com/mine");
    let c = case(vec![]);
    assert_eq!(c.end().state, State::Ready);
    let dir = c.dir().to_str().unwrap().to_string();
    let seen = std::fs::read_to_string(c.tmp.path().join("env")).unwrap();
    assert!(seen.contains(&format!("UV_CACHE_DIR={dir}/cache\n")));
    for l in seen.lines() {
        let (name, value) = l.split_once('=').unwrap();
        let fixed = [
            ("PATH", "/var/empty"),
            ("NO_PROXY", "*"),
            ("UV_NO_CONFIG", "1"),
            ("UV_NO_PROGRESS", "1"),
            ("UV_PYTHON_INSTALL_BIN", "0"),
            ("UV_PYTHON_PREFERENCE", "only-managed"),
            ("HF_HUB_OFFLINE", "1"),
            // Set by the shell of the stand-ins.
            ("SHLVL", value),
            ("_", value),
        ];
        let own = value == dir || value.starts_with(&format!("{dir}/"));
        assert!(own || fixed.contains(&(name, value)), "{l}");
    }
}

#[test]
fn the_packages_are_installed_only_by_their_fingerprints() {
    let c = case(vec![]);
    c.end();
    let calls = std::fs::read_to_string(c.tmp.path().join("calls")).unwrap();
    let pip = calls.lines().find(|l| l.starts_with("uv pip")).unwrap();
    for part in [
        "--require-hashes",
        "--no-deps",
        "--only-binary :all:",
        "--default-index https://pypi.org/simple",
    ] {
        assert!(pip.contains(part), "{pip}");
    }
    assert!(pip.ends_with("requirements.lock"));
}

#[test]
fn whatever_step_fails_it_is_not_ready_and_the_next_time_it_goes_on() {
    for (fail, step_calls) in [
        ("fail-python", 1),
        ("fail-venv", 2),
        ("fail-pip", 3),
        ("fail-check", 4),
    ] {
        let c = case(vec![]);
        c.set(fail, true);
        let end = c.end();
        assert_eq!(end.state, State::Failed, "{fail}");
        assert!(end.error.is_some());
        assert_eq!(c.calls().len(), step_calls, "{fail}");
        assert_eq!(c.installer().status().state, State::Absent, "{fail}");
        c.set(fail, false);
        assert_eq!(c.end().state, State::Ready, "{fail}");
        let uv = if fail == "fail-check" { 3 } else { 2 };
        assert_eq!(
            c.server.count(),
            uv,
            "{fail}: what is downloaded is not downloaded again"
        );
    }
}

#[test]
fn the_packages_run_only_in_the_sandbox() {
    let c = case(vec![]);
    let plan = SmallModel {
        locked_up: SmallModel::new(ARM).locked_up,
        ..c.plan()
    };
    let i = c.with(plan);
    i.install();
    // There the fake Python may neither start a shell nor write down that it ran.
    assert_eq!(wait(&i).state, State::Failed);
    assert_eq!(c.calls(), ALL[..3]);
}

#[test]
fn a_broken_model_download_does_not_repeat_the_steps_before_it() {
    let c = case(vec![Act::Serve, Act::Status(404)]);
    assert_eq!(c.end().state, State::Failed);
    assert_eq!(c.calls(), ALL[..3]);
    assert!(!c.dir().join("model/atlas.json").exists());
    assert_eq!(c.end().state, State::Ready);
    assert_eq!(c.calls(), ALL);
}

#[test]
fn cancel_kills_the_program_and_all_it_started() {
    for hang in ["hang-python", "hang-pip"] {
        let c = case(vec![]);
        c.set(hang, true);
        let i = c.installer();
        i.install();
        let beat = c.tmp.path().join("beat");
        let size = || std::fs::metadata(&beat).map_or(0, |m| m.len());
        until(&i, |_| size() > 4);
        assert_eq!(i.cancel().state, State::Absent);
        let then = size();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(size(), then, "it still runs");
        c.set(hang, false);
        i.install();
        assert_eq!(wait(&i).state, State::Ready);
    }
}

#[test]
fn another_program_in_the_archive_is_never_started() {
    let c = case(vec![]);
    let mut plan = c.plan();
    plan.uv.1 = sha(b"another");
    let i = c.with(plan);
    i.install();
    let end = wait(&i);
    assert_eq!(end.state, State::Failed);
    assert!(end.error.unwrap().contains("unpacked"));
    assert!(c.calls().is_empty());
}

#[test]
fn a_program_that_was_exchanged_on_the_disk_is_not_started() {
    let c = case(vec![]);
    c.set("fail-python", true);
    c.end();
    let uv = c.dir().join("tools/uv");
    let mut other = std::fs::read(&uv).unwrap();
    *other.last_mut().unwrap() = b' ';
    std::fs::write(&uv, other).unwrap();
    c.set("fail-python", false);
    assert_eq!(c.end().state, State::Ready);
    assert_eq!(c.calls().len(), 5);
}

#[test]
fn a_python_outside_the_folder_is_not_used() {
    let program = FAKE_UV.replace("\"$PWD/python/p/python\"", "/usr/bin/true");
    let c = case(vec![]);
    let packed = archive(&program);
    let server = Server::new(vec![("uv.tar.gz", packed.clone())], vec![]);
    let mut plan = c.plan();
    plan.archive = Download {
        target: "tools/uv.tar.gz".into(),
        ..server.file("uv.tar.gz", &packed)
    };
    plan.uv = (program.len() as u64, sha(program.as_bytes()));
    let i = c.with(plan);
    i.install();
    assert_eq!(wait(&i).state, State::Failed);
    assert_eq!(c.calls(), ALL[..2]);
}

#[test]
fn a_missing_piece_is_not_ready() {
    for piece in [
        "model/weights",
        "model/atlas.json",
        "environment",
        "venv/bin/python",
        "python/p/python",
        "complete",
    ] {
        let c = case(vec![]);
        assert_eq!(c.end().state, State::Ready);
        std::fs::remove_file(c.dir().join(piece)).unwrap();
        assert_eq!(c.installer().status().state, State::Absent, "{piece}");
        assert_eq!(c.end().state, State::Ready, "{piece}");
    }
}

#[test]
fn the_real_plan_is_pinned_and_allowed() {
    let plan = SmallModel::new(ARM);
    let all: Vec<_> = plan.files.iter().chain([&plan.archive]).cloned().collect();
    assert_eq!(
        crate::fetch::checked_total(&all, &Net::REAL),
        Ok(plan.total())
    );
    assert!(plan
        .files
        .iter()
        .all(|f| f.url.contains(REVISION) && f.target.starts_with("model/")));
    assert_eq!(plan.total(), 2_220_273_763);
    let v: serde_json::Value = serde_json::from_str(SETTINGS).unwrap();
    let want = serde_json::json!({"sure": 0.95, "steps": 0.95, "commands": true, "gaps": true, "effects": true,
        "form": 2, "top": true});
    assert_eq!(v, want);
}

#[test]
fn every_package_has_one_version_and_fingerprints() {
    for p in [
        "mlx==0.33.0",
        "mlx-lm==0.32.2",
        "transformers==5.27.1",
        "tokenizers==0.23.3",
        "numpy==2.5.5",
    ] {
        assert!(LOCK.lines().any(|l| l == format!("{p} \\")), "{p}");
    }
    let mut lines = LOCK.lines().peekable();
    let mut packages = 0;
    while let Some(l) = lines.next() {
        let (name, version) = l.trim_end_matches(" \\").split_once("==").expect(l);
        assert!(
            !name.contains(' ') && !version.contains([' ', '*', '>', '<']),
            "{l}"
        );
        packages += 1;
        let mut hashes = 0;
        while let Some(h) = lines.next_if(|l| l.starts_with(' ')) {
            let h = h.trim().trim_end_matches(" \\");
            let hex = h.strip_prefix("--hash=sha256:").expect(h);
            assert!(
                hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
                "{h}"
            );
            hashes += 1;
        }
        assert!(hashes > 0, "{l}");
    }
    assert_eq!(packages, 40);
}

#[test]
fn a_mac_that_cannot_run_it_is_told_why() {
    let why = |macos, apple_silicon| {
        SmallModel::new(Mac {
            macos,
            apple_silicon,
        })
        .unsupported()
    };
    assert!(why(Some(14), true).unwrap().contains("macOS 15"));
    assert!(why(Some(26), false).unwrap().contains("Apple silicon"));
    assert_eq!(why(Some(15), true), None);
    assert_eq!(why(None, true), None);
    assert!(Mac::here().macos.unwrap() >= 11);

    let c = case(vec![]);
    let old = Mac {
        macos: Some(13),
        ..ARM
    };
    let i = c.with(SmallModel {
        mac: old,
        ..c.plan()
    });
    assert_eq!(i.install().state, State::Unsupported);
    assert!(i.status().error.is_some());
    assert_eq!(c.server.count(), 0);
}

/// With the real servers: uv, Python, all packages and the small files of the model; not its weights. About 300 MB, into
/// `target/real-run` of this crate, which is deleted at the end.
#[test]
#[ignore = "downloads about 300 MB"]
fn the_environment_installs_for_real() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/real-run");
    let mut plan = SmallModel::new(Mac::here());
    plan.files.retain(|f| f.size < 20_000_000);
    let i = Installer::with(dir.clone(), Box::new(plan), Net::REAL);
    i.remove().unwrap();
    i.on_change(std::sync::Arc::new(|s| println!("{s:?}")));
    let began = std::time::Instant::now();
    i.install();
    let (mut most, mut end) = (0, i.status());
    while end.state == State::Installing {
        most = most.max(crate::folder::size_of(&dir));
        std::thread::sleep(std::time::Duration::from_millis(200));
        end = i.status();
    }
    let log = std::fs::read_to_string(dir.join(LOG)).unwrap_or_default();
    assert_eq!(end.state, State::Ready, "{end:?}\n{log}");
    println!(
        "{:?}, at most {most} bytes, {} in the end",
        began.elapsed(),
        crate::folder::size_of(&dir)
    );
    let out = Command::new(python_path(&dir))
        .args([
            "-I",
            "-c",
            "import mlx.core as m, sys; print(m.__version__, sys.version, sys.prefix)",
        ])
        .env_clear()
        .output()
        .unwrap();
    println!("{}", String::from_utf8_lossy(&out.stdout));
    assert!(out.stdout.starts_with(b"0.33.0 3.12.16"));

    // A part of a file goes on, also with the real servers.
    let whole = dir.join("model/tokenizer.json");
    let part = dir.join("model/tokenizer.json.part");
    std::fs::rename(&whole, &part).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&part)
        .unwrap()
        .set_len(5_000_000)
        .unwrap();
    let plan = SmallModel::new(Mac::here());
    let file = plan
        .files
        .into_iter()
        .filter(|f| f.target.ends_with("tokenizer.json"))
        .collect::<Vec<_>>();
    let folder = crate::folder::Folder::open(&dir).unwrap();
    let least = std::cell::Cell::new(u64::MAX);
    crate::fetch::Fetcher::new(Net::REAL)
        .unwrap()
        .all(
            &file,
            &folder,
            &std::sync::atomic::AtomicBool::new(false),
            &|n| least.set(least.get().min(n)),
        )
        .unwrap();
    assert_eq!(least.get(), 5_000_000);
    assert!(whole.exists());
    drop(folder);
    assert_eq!(i.remove().unwrap().state, State::Absent);
    assert!(!dir.exists());
}
