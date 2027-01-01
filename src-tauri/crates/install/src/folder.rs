//! The one folder that an installation owns, and the rules that keep every write and every deletion inside it.

use std::fs::{DirBuilder, File, OpenOptions, Permissions, TryLockError};
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use crate::Stop;

/// In every folder that this crate made. A folder with something in it but without this file belongs to somebody else:
/// it is neither installed into nor deleted. Whoever works in the folder holds a lock on the file.
const SIGN: &str = ".atlas-install";
/// Written last, with what is installed in it.
pub(crate) const MARKER: &str = "complete";
/// At the end of the name of a file that is not complete or not checked yet.
const PART: &str = ".part";
/// How long to wait for the lock of a folder.
const LOCK_WAIT: Duration = Duration::from_millis(300);

/// Whether `target` is a plain path below a folder: ordinary names with `/` between them. Only ASCII, so that two names
/// that look different are different files, also to the file system.
pub(crate) fn is_proper(target: &str) -> bool {
    let name = |n: &str| {
        !n.is_empty()
            && n.len() <= 128
            && !n.starts_with(['.', '-'])
            && !n.to_ascii_lowercase().ends_with(PART)
            && n.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
    };
    target.len() <= 512
        && target.split('/').all(name)
        && !target
            .split('/')
            .next()
            .is_some_and(|n| n.eq_ignore_ascii_case(MARKER))
}

/// The name of `file` while it is being written.
pub(crate) fn part_of(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(PART);
    PathBuf::from(name)
}

/// A folder that is ours, and locked: as long as this lives, no other Atlas writes into it or deletes it.
#[derive(Debug)]
pub(crate) struct Folder {
    /// Without any link in it.
    dir: PathBuf,
    sign: File,
}

fn not_ours() -> Stop {
    Stop::failed(
        "The folder for it holds something that is not from Atlas, so nothing was changed.",
    )
}

fn misplaced() -> Stop {
    Stop::failed("A file of the installation would not go where it belongs, so Atlas stopped.")
}

/// What is at `path` itself, without following a link.
fn look(path: &Path) -> std::io::Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn make_dir(dir: &Path) -> std::io::Result<()> {
    DirBuilder::new().mode(0o700).create(dir)
}

impl Folder {
    /// Makes `dir`, or takes the one that this crate made before.
    pub(crate) fn open(dir: &Path) -> Result<Folder, Stop> {
        let plain = dir.is_absolute() && !dir.components().any(|c| c == Component::ParentDir);
        let (Some(parent), Some(name), true) = (dir.parent(), dir.file_name(), plain) else {
            return Err(not_ours());
        };
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(Stop::disk)?;
        // The folders above may be links (the user's Library on another disk); the folder itself may not.
        let dir = parent.canonicalize().map_err(Stop::disk)?.join(name);
        match look(&dir).map_err(Stop::disk)? {
            None => make_dir(&dir).map_err(Stop::disk)?,
            Some(m) if m.is_dir() => {}
            Some(_) => return Err(not_ours()),
        }
        let dir = dir.canonicalize().map_err(Stop::disk)?;
        let sign = Folder::signed(&dir)?;
        std::fs::set_permissions(&dir, Permissions::from_mode(0o700)).map_err(Stop::disk)?;
        Ok(Folder { dir, sign })
    }

    /// The sign in `dir`, locked. An empty folder gets one.
    fn signed(dir: &Path) -> Result<File, Stop> {
        let path = dir.join(SIGN);
        let there = look(&path).map_err(Stop::disk)?;
        match there {
            Some(m) if m.is_file() => {}
            Some(_) => return Err(not_ours()),
            None => {
                for entry in std::fs::read_dir(dir).map_err(Stop::disk)? {
                    // Finder leaves this one in every folder it shows.
                    if entry.map_err(Stop::disk)?.file_name() != ".DS_Store" {
                        return Err(not_ours());
                    }
                }
            }
        }
        let sign = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(Stop::disk)?;
        // A program that Atlas is just starting has all its locks until it runs, so one try can fail for nothing.
        let end = Instant::now() + LOCK_WAIT;
        let locked = loop {
            match sign.try_lock() {
                Err(TryLockError::WouldBlock) if Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                done => break done,
            }
        };
        match locked {
            Ok(()) => Ok(sign),
            Err(TryLockError::WouldBlock) => Err(Stop::failed(
                "Another installation is still at work in the same place. Try again in a minute.",
            )),
            Err(TryLockError::Error(e)) => Err(Stop::disk(e)),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.dir
    }

    /// The lock, for a child process: the folder stays locked until the child has ended too, also when Atlas is gone.
    pub(crate) fn lock_for_child(&self) -> std::io::Result<File> {
        self.sign.try_clone()
    }

    /// The folder `name` in here, made if `make` says so; `None` when it is not there. No part of it may be a link.
    fn subfolder(&self, name: &str, make: bool) -> Result<Option<PathBuf>, Stop> {
        if !is_proper(name) {
            return Err(misplaced());
        }
        let mut path = self.dir.clone();
        for folder in name.split('/') {
            path.push(folder);
            match look(&path).map_err(Stop::disk)? {
                None if make => make_dir(&path).map_err(Stop::disk)?,
                None => return Ok(None),
                Some(m) if m.is_dir() => {}
                Some(_) => return Err(misplaced()),
            }
        }
        if path
            .canonicalize()
            .map_err(Stop::disk)?
            .starts_with(&self.dir)
        {
            Ok(Some(path))
        } else {
            Err(misplaced())
        }
    }

    /// Makes the folder `name` in here.
    pub(crate) fn make(&self, name: &str) -> Result<PathBuf, Stop> {
        self.subfolder(name, true)?.ok_or_else(misplaced)
    }

    /// The path of the file `target`, and its folders made. Neither it nor its folders may be a link.
    pub(crate) fn place(&self, target: &str) -> Result<PathBuf, Stop> {
        if !is_proper(target) {
            return Err(misplaced());
        }
        let path = match target.rsplit_once('/') {
            Some((folders, name)) => self.make(folders)?.join(name),
            None => self.dir.join(target),
        };
        for file in [path.clone(), part_of(&path)] {
            if look(&file)
                .map_err(Stop::disk)?
                .is_some_and(|m| !m.is_file())
            {
                return Err(misplaced());
            }
        }
        Ok(path)
    }

    /// Writes `target` whole, or not at all.
    pub(crate) fn write(&self, target: &str, bytes: &[u8]) -> Result<(), Stop> {
        let path = if target == MARKER {
            self.dir.join(MARKER)
        } else {
            self.place(target)?
        };
        let part = part_of(&path);
        delete(&part)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&part)
            .map_err(Stop::disk)?;
        file.write_all(bytes).map_err(Stop::disk)?;
        finish(&file, &part, &path)
    }

    /// Deletes one file or folder in here, if it is there. A link goes, never what it leads to.
    pub(crate) fn delete(&self, name: &str) -> Result<(), Stop> {
        debug_assert!(is_proper(name) || name == MARKER);
        match name.rsplit_once('/') {
            None => delete(&self.dir.join(name)),
            Some((folders, name)) => match self.subfolder(folders, false)? {
                Some(folder) => delete(&folder.join(name)),
                None => Ok(()),
            },
        }
    }

    /// Deletes the folder with everything in it. First the marker, so that half a deletion does not look ready; last the
    /// sign, so that the rest can still be deleted the next time.
    pub(crate) fn remove(self) -> Result<(), Stop> {
        self.delete(MARKER)?;
        for entry in std::fs::read_dir(&self.dir).map_err(Stop::disk)? {
            let entry = entry.map_err(Stop::disk)?;
            if entry.file_name() != SIGN {
                delete(&entry.path())?;
            }
        }
        delete(&self.dir.join(SIGN))?;
        std::fs::remove_dir(&self.dir).map_err(Stop::disk)
    }
}

fn delete(path: &Path) -> Result<(), Stop> {
    let gone = match look(path).map_err(Stop::disk)? {
        None => Ok(()),
        // Does not follow links.
        Some(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Some(_) => std::fs::remove_file(path),
    };
    gone.map_err(|e| Stop::Failed(format!("It could not be deleted: {}.", e.kind())))
}

/// Gives a complete `part` its final name, so that it survives a power cut.
pub(crate) fn finish(file: &File, part: &Path, path: &Path) -> Result<(), Stop> {
    file.sync_all().map_err(Stop::disk)?;
    std::fs::rename(part, path).map_err(Stop::disk)?;
    let dir = path.parent().unwrap_or(Path::new("/"));
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(Stop::disk)
}

/// The bytes of the files in `dir`. Links are not followed.
pub(crate) fn size_of(dir: &Path) -> u64 {
    let Ok(all) = std::fs::read_dir(dir) else {
        return 0;
    };
    all.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => size_of(&e.path()),
            Ok(m) if m.is_file() => m.len(),
            _ => 0,
        })
        .sum()
}

/// Free space for this user on the disk of `dir`, or of its nearest parent that exists.
pub(crate) fn free_bytes(dir: &Path) -> Option<u64> {
    let there = dir.ancestors().find(|d| d.exists())?;
    let name = std::ffi::CString::new(there.as_os_str().as_bytes()).ok()?;
    // SAFETY: `name` is a C string that lives through the call, and `s` is the struct that the call fills.
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::statfs(name.as_ptr(), &mut s) } == 0;
    ok.then(|| s.f_bavail.saturating_mul(u64::from(s.f_bsize)))
}

#[cfg(test)]
#[path = "folder_tests.rs"]
mod tests;
