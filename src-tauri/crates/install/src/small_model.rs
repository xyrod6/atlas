//! The small model that does the single steps, and the Python it runs in. All of it is in one folder:
//!
//! ```text
//! tools/uv      gets Python and the packages; one fixed release. Deleted when it is done
//! python/       Python; uv checks it against the fingerprint that is built into that release of uv
//! venv/         the packages of assets/requirements.lock, each checked against its fingerprints
//! environment   says that these three are complete, so that they are not done again
//! model/        the model, one fixed revision; its settings, atlas.json, come last
//! ```
//!
//! No Python, package or setting of the user's is used or changed. Where the downloads come from: github.com (uv),
//! releases.astral.sh (Python), pypi.org and files.pythonhosted.org (packages), huggingface.co (the model).

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::child::{prepared, program, run, HOME, LOG};
use crate::fetch::{fingerprint, huggingface, is_file, Download};
use crate::install::{mark, Plan, Step, Work};
use crate::sandbox::sandboxed_first;
use crate::Stop;

const VERSION: &str = "0.3";
const REPO: &str = "xyrod6/Sleight-2B-MLX";
const REVISION: &str = "f8865e6edbf251e253afa277d5f02ece257e9ab7";

/// The small files first, so that a mistake shows before the long wait.
const FILES: [(&str, u64, &str); 10] = [
    (
        "chat_template.jinja",
        7_755,
        "273d8e0e683b885071fb17e08d71e5f2a5ddfb5309756181681de4f5a1822d80",
    ),
    (
        "config.json",
        3_138,
        "2923bb6b80695fd59686d026f2efd42f2a886718895e0949f4dd6ee3eae70102",
    ),
    (
        "hand.json",
        85,
        "5a4f1b4c8e5e133343bd33692bfc9771d6c4adf5092027e10dec515b5b0435a3",
    ),
    (
        "model.safetensors.index.json",
        96_587,
        "e94f7640527665f92a05f35bc114061bcac38e3f95797b0d7cef1e53484b546e",
    ),
    (
        "preprocessor_config.json",
        390,
        "27225450ac9c6529872ee1924fcb0962ff5634834f817040f444118116f4e516",
    ),
    (
        "processor_config.json",
        1_020,
        "8d4f650974e77ce0993ec7eae7eaf79e628374ac750326760117a745ed811fe3",
    ),
    (
        "tokenizer_config.json",
        1_506,
        "44d30b6b485384681a21b3de5073e58439aab66cb650f30f2d3d1073da429af0",
    ),
    (
        "video_preprocessor_config.json",
        385,
        "7768af27c1fafa9cc9011c1dc20067e03f8915e03b63504550e11d5066986d13",
    ),
    (
        "tokenizer.json",
        12_809_321,
        "64267fb0ff932779d9d86768096cdddd05c24e31c23efc5b5a6feb2bd21e04e4",
    ),
    (
        "model-00001-of-00001.safetensors",
        2_192_592_128,
        "b625b13bd976e4e495f0bea4f122522ea2ba0882310d291a6e64218c55968a0f",
    ),
];

/// What the model was trained to understand, and how sure it has to be to act without the planner.
const SETTINGS: &str = r#"{"sure": 0.95, "steps": 0.95, "commands": true, "gaps": true, "effects": true, "form": 2, "top": true}"#;
const SETTINGS_FILE: &str = "model/atlas.json";

const UV_URL: &str =
    "https://github.com/astral-sh/uv/releases/download/0.14.0/uv-aarch64-apple-darwin.tar.gz";
const UV_ARCHIVE: (u64, &str) = (
    14_761_448,
    "9f29a3f22aff771cb5695eb5e3f77e359177e6d09ea0278b0aa3928ec6b63fb1",
);
/// The one file of the archive that is used, and its own fingerprint.
const UV_MEMBER: &str = "uv-aarch64-apple-darwin/uv";
const UV_PROGRAM: (u64, &str) = (
    28_655_088,
    "3442c0f9e86bdf9bbbe8f8d4cabf52162716644c322886ef75235bc216882f6a",
);

/// The newest 3.12 that this release of uv knows.
const PYTHON: &str = "cpython-3.12.16-macos-aarch64-none";
const LOCK: &str = include_str!("../assets/requirements.lock");
const INDEX: &str = "https://pypi.org/simple";

/// Python and the packages, unpacked. While they are installed they take up to 1.4 GB with their downloads, which are
/// deleted before the model needs its room.
const ENVIRONMENT_ROOM: u64 = 600_000_000;
/// mlx has no package for an older one.
const LEAST_MACOS: u32 = 15;

const ENVIRONMENT: &str = "environment";

/// The Python of the small model, when it is installed in `dir`.
pub fn python_path(dir: &Path) -> PathBuf {
    dir.join("venv/bin/python")
}

/// The files of the small model, when it is installed in `dir`.
pub fn model_dir(dir: &Path) -> PathBuf {
    dir.join("model")
}

/// What decides whether a Mac can run the model.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Mac {
    /// The major version; `None` when the system does not tell.
    pub(crate) macos: Option<u32>,
    pub(crate) apple_silicon: bool,
}

impl Mac {
    pub(crate) fn here() -> Mac {
        Mac {
            macos: sysctl(c"kern.osproductversion")
                .and_then(|v| String::from_utf8(v).ok()?.split('.').next()?.parse().ok()),
            // Right also in a program that is translated from Intel code.
            apple_silicon: sysctl(c"hw.optional.arm64").is_some_and(|v| v.first() == Some(&1)),
        }
    }
}

fn sysctl(name: &std::ffi::CStr) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 64];
    let mut len = buf.len();
    // SAFETY: `name` is a C string, `buf` has room for `len` bytes, and nothing is set.
    let ok = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } == 0;
    buf.truncate(len);
    ok.then_some(buf)
}

pub(crate) struct SmallModel {
    pub(crate) mac: Mac,
    pub(crate) archive: Download,
    /// Size and fingerprint of the program in the archive.
    pub(crate) uv: (u64, String),
    /// With targets below `model/`.
    pub(crate) files: Vec<Download>,
    /// How its Python is started for the check: `sandboxed_first`.
    locked_up: fn(&Path, &Path) -> Command,
}

impl SmallModel {
    pub(crate) fn new(mac: Mac) -> SmallModel {
        let mut files = huggingface(REPO, REVISION, FILES);
        for f in &mut files {
            f.target.insert_str(0, "model/");
        }
        SmallModel {
            mac,
            archive: Download {
                url: UV_URL.into(),
                size: UV_ARCHIVE.0,
                sha256: UV_ARCHIVE.1.into(),
                target: "tools/uv.tar.gz".into(),
            },
            uv: (UV_PROGRAM.0, UV_PROGRAM.1.into()),
            files,
            locked_up: sandboxed_first,
        }
    }

    /// Changes with anything in the environment that would be installed differently.
    fn environment_mark(&self) -> String {
        let archive = std::slice::from_ref(&self.archive);
        mark("environment", archive, &format!("{PYTHON}\n{LOCK}"))
    }

    fn has_environment(&self, dir: &Path) -> bool {
        python_path(dir).is_file()
            && std::fs::read_to_string(dir.join(ENVIRONMENT))
                .is_ok_and(|m| m == self.environment_mark())
    }

    /// Python with all packages, without the model.
    fn environment(&self, work: &Work) -> Result<(), Stop> {
        let dir = work.folder.path();
        work.folder.delete(ENVIRONMENT)?;
        let uv = self.uv(work)?;
        let uv = |args: &[&str]| {
            let mut c = program(&uv, work);
            c.args(args);
            c
        };

        work.step(Step::Python)?;
        let again = "Check the internet connection and try again.";
        run(
            uv(&["python", "install", "--no-bin", PYTHON]),
            work,
            &format!("Python could not be downloaded. {again}"),
        )?;
        let mut venv = uv(&["venv", "--clear", "--no-project", "--no-python-downloads"]);
        venv.args(["--python", PYTHON]).arg(dir.join("venv"));
        run(venv, work, "Python could not be set up.")?;
        let python = python_path(dir);
        // Never the Python of somebody else.
        if !python.canonicalize().is_ok_and(|p| p.starts_with(dir)) {
            return Err(Stop::failed("Python could not be set up."));
        }

        work.step(Step::Packages)?;
        work.folder.write("requirements.lock", LOCK.as_bytes())?;
        // Only ready-made packages: nothing that is downloaded is run to build one.
        let mut packages = uv(&["pip", "install", "--require-hashes", "--no-deps"]);
        packages
            .args(["--only-binary", ":all:", "--default-index", INDEX])
            .arg("--python")
            .arg(&python)
            .arg("--requirements")
            .arg(dir.join("requirements.lock"));
        run(
            packages,
            work,
            &format!("The Python packages could not be downloaded. {again}"),
        )?;
        work.folder
            .write(ENVIRONMENT, self.environment_mark().as_bytes())?;
        work.folder.delete("cache")?;
        work.folder.delete("tools")
    }

    /// The path of uv, downloaded, unpacked and checked.
    fn uv(&self, work: &Work) -> Result<PathBuf, Stop> {
        work.step(Step::Tools)?;
        let uv = work.folder.place("tools/uv")?;
        let (size, sha256) = &self.uv;
        if is_file(&uv, *size) && fingerprint(&uv, work.cancel())? == *sha256 {
            return Ok(uv);
        }
        work.fetch(std::slice::from_ref(&self.archive), 0)?;
        // One named file of an archive that was just checked, into a folder that is new.
        work.folder.delete("tools/new")?;
        let new = work.folder.make("tools/new")?;
        let mut tar = program(Path::new("/usr/bin/tar"), work);
        tar.arg("-xzf")
            .arg(work.folder.place(&self.archive.target)?)
            .arg("-C")
            .arg(&new)
            .arg(UV_MEMBER);
        let why = "The download could not be unpacked.";
        run(tar, work, why)?;
        let unpacked = new.join(UV_MEMBER);
        if !is_file(&unpacked, *size) || fingerprint(&unpacked, work.cancel())? != *sha256 {
            return Err(Stop::failed(why));
        }
        std::fs::rename(&unpacked, &uv).map_err(Stop::disk)?;
        Ok(uv)
    }

    /// Whether the packages load on this Mac. The model is not loaded.
    fn check(&self, work: &Work) -> Result<(), Stop> {
        let dir = work.folder.path();
        let mut c = prepared((self.locked_up)(dir, &python_path(dir)), work);
        c.args(CHECK);
        let end = run(
            c,
            work,
            "The fast model does not start on this Mac. Try to install it again.",
        );
        if let Err(Stop::Failed(_)) = end {
            // Then the next time Python and the packages are made anew.
            work.folder.delete(ENVIRONMENT)?;
        }
        end
    }
}

/// `-I`: neither variables nor packages of the user's.
const CHECK: [&str; 3] = [
    "-I",
    "-c",
    "import mlx.core, mlx_lm, numpy, tokenizers, transformers",
];

impl Plan for SmallModel {
    fn version(&self) -> &str {
        VERSION
    }

    fn mark(&self) -> String {
        let more = format!("{}{SETTINGS}", self.environment_mark());
        mark(VERSION, &self.files, &more)
    }

    fn unsupported(&self) -> Option<String> {
        if !self.mac.apple_silicon {
            return Some("The fast model needs a Mac with Apple silicon.".into());
        }
        let old = self.mac.macos.is_some_and(|m| m < LEAST_MACOS);
        old.then(|| format!("The fast model needs macOS {LEAST_MACOS} or later."))
    }

    fn total(&self) -> u64 {
        self.archive.size + self.files.iter().map(|f| f.size).sum::<u64>()
    }

    fn room(&self) -> u64 {
        self.total() + ENVIRONMENT_ROOM
    }

    fn is_there(&self, dir: &Path) -> bool {
        self.has_environment(dir)
            && self
                .files
                .iter()
                .all(|f| is_file(&dir.join(&f.target), f.size))
            && std::fs::read_to_string(dir.join(SETTINGS_FILE)).is_ok_and(|s| s == SETTINGS)
    }

    fn run(&self, work: &Work) -> Result<(), Stop> {
        work.folder.delete(SETTINGS_FILE)?;
        // What a run that was broken off left behind.
        work.folder.delete(LOG)?;
        work.folder.delete(HOME)?;
        work.folder.make(HOME)?;
        if !self.has_environment(work.folder.path()) {
            self.environment(work)?;
        }
        work.step(Step::Model)?;
        work.fetch(&self.files, self.archive.size)?;
        work.step(Step::Check)?;
        self.check(work)?;
        work.folder.delete(HOME)?;
        work.folder.delete(LOG)?;
        work.folder.write(SETTINGS_FILE, SETTINGS.as_bytes())
    }
}

#[cfg(test)]
#[path = "small_model_tests.rs"]
mod tests;
