//! Small helpers that more than one part needs.

use std::io::Write;
use std::path::Path;

/// A build from source for developers (`scripts/dev.sh`). Only there do the `ATLAS_*` variables for finding faults
/// count: in an installed Atlas no variable of the environment changes what it does or writes down.
pub fn dev_build() -> bool {
    cfg!(debug_assertions)
}

/// Replaces `path` with a file that only this user can read. It is written beside it first and then renamed, so a
/// crash never leaves half a file, and a reader sees the old or the new one.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("path has no file name"))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let tmp = path.with_file_name(tmp_name);
    let result = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// An empty file at `path` for what a child process writes to its stderr. Only this user can read it, and a link that
/// somebody put there is not followed.
pub fn private_log(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        private_dir(dir)?;
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Creates `dir` (and missing parents) and lets only this user into it, also when it was there already.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// The JSON object in `path`: empty when there is no file, an error when it cannot be read as one.
pub fn read_object(path: &Path) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    use serde_json::Value;
    let text = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("The settings could not be read: {e}")),
    };
    if text.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(o)) => Ok(o),
        _ => {
            Err("The settings file is damaged. Move atlas-settings.json away and try again.".into())
        }
    }
}

/// Writes `obj` as `path`.
pub fn write_object(
    path: &Path,
    obj: serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    let text =
        serde_json::to_string_pretty(&serde_json::Value::Object(obj)).map_err(|e| e.to_string())?;
    write_private_file(path, text.as_bytes())
        .map_err(|e| format!("The settings could not be saved: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_private_file_replaces_one_that_others_can_read() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private_file(&path, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_childs_log_is_private_and_never_written_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let (other, path) = (tmp.path().join("other"), tmp.path().join("logs/hand.log"));
        std::fs::write(&other, "mine").unwrap();
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        private_log(&path).unwrap().write_all(b"x").unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "mine");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x");
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn a_private_dir_is_closed_to_others_also_when_it_was_open() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
    }

    #[test]
    fn a_damaged_settings_file_is_an_error_and_a_missing_one_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s.json");
        assert!(read_object(&path).unwrap().is_empty());
        std::fs::write(&path, "[1]").unwrap();
        assert!(read_object(&path).is_err());
    }
}
