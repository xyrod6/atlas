use std::os::unix::fs::symlink;

use proptest::prelude::*;

use super::*;

fn temp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn only_plain_paths_are_proper() {
    for good in [
        "a",
        "a.bin",
        "voices/a.bin",
        "a/b/c-1_2+x.txt",
        "a/complete",
    ] {
        assert!(is_proper(good), "{good}");
    }
    for bad in [
        "",
        "/",
        "/etc/passwd",
        "..",
        "../a",
        "a/../b",
        "a/..",
        "./a",
        "a/./b",
        "a//b",
        "a/",
        "~/a",
        "-rf",
        "a/-C",
        ".hidden",
        "a\\b",
        "a\0b",
        "a\nb",
        "a b",
        "ä",
        "a:b",
        "x.part",
        "x.PART/y",
        "complete",
        "Complete",
        "complete/x",
        ".atlas-install",
    ] {
        assert!(!is_proper(bad), "{bad:?}");
    }
    assert!(!is_proper(&"a".repeat(129)));
    assert!(!is_proper(&["a"; 300].join("/")));
}

/// Paths made of the pieces that lead somewhere else.
fn nasty() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        Just("..".to_string()),
        Just(".".to_string()),
        Just(String::new()),
        Just("~".to_string()),
        Just("link".to_string()),
        Just("a\0b".to_string()),
        Just("%2e%2e".to_string()),
        Just("..\\..".to_string()),
        "[a-zA-Z0-9._+-]{1,12}",
        any::<String>(),
    ];
    prop::collection::vec(piece, 1..6).prop_map(|p| p.join("/"))
}

proptest! {
    #[test]
    fn a_proper_path_stays_below_its_folder(target in nasty()) {
        let root = Path::new("/r/m");
        if is_proper(&target) {
            let path = root.join(&target);
            prop_assert!(path.starts_with(root) && path != root);
            prop_assert!(path.components().skip(1).all(|c| matches!(c, Component::Normal(_))));
            prop_assert_eq!(path.components().count(), 3 + target.split('/').count());
        } else {
            let plain = target.split('/').all(|n| {
                n.len() < 128 && n.bytes().all(|b| b.is_ascii_alphanumeric()) && !n.is_empty()
            });
            prop_assert!(!plain || target.len() > 512 || target.to_ascii_lowercase().starts_with(MARKER), "{target:?}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    #[test]
    fn nothing_is_made_outside_whatever_the_path(target in nasty()) {
        let tmp = temp();
        let other = tmp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let f = Folder::open(&tmp.path().join("m")).unwrap();
        symlink(&other, f.path().join("link")).unwrap();
        if let Ok(path) = f.place(&target) {
            prop_assert!(path.parent().unwrap().canonicalize().unwrap().starts_with(f.path()));
            std::fs::write(&path, "x").unwrap();
        }
        let _ = f.write(&target, b"x");
        prop_assert_eq!(std::fs::read_dir(&other).unwrap().count(), 0);
        prop_assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 2);
    }
}

#[test]
fn a_link_in_the_folder_is_never_followed() {
    let tmp = temp();
    let other = tmp.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("keep"), "x").unwrap();
    let f = Folder::open(&tmp.path().join("m")).unwrap();
    symlink(&other, f.path().join("dir")).unwrap();
    symlink(other.join("keep"), f.path().join("file")).unwrap();
    symlink(other.join("keep"), f.path().join("next.part")).unwrap();
    assert!(f.place("dir/new").is_err());
    assert!(f.place("file").is_err());
    assert!(f.place("next").is_err());
    assert!(f.make("dir").is_err());
    assert!(f.write("file", b"y").is_err());
    assert!(f.delete("dir/keep").is_err());
    f.delete("file").unwrap();
    f.delete("dir").unwrap();
    assert_eq!(std::fs::read_to_string(other.join("keep")).unwrap(), "x");
    f.delete("not/there").unwrap();
}

#[test]
fn a_file_is_written_whole_and_only_for_this_user() {
    let tmp = temp();
    let f = Folder::open(&tmp.path().join("a/b/m")).unwrap();
    f.write("deep/x.json", b"1").unwrap();
    f.write("deep/x.json", b"2").unwrap();
    let path = f.path().join("deep/x.json");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "2");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(f.path()).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(size_of(f.path()), 1);
}

#[test]
fn somebody_elses_folder_is_neither_used_nor_deleted() {
    let tmp = temp();
    let dir = tmp.path().join("photos");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("a.jpg"), "x").unwrap();
    assert_eq!(Folder::open(&dir).unwrap_err(), not_ours());
    assert!(dir.join("a.jpg").exists() && !dir.join(SIGN).exists());

    symlink(&dir, tmp.path().join("link")).unwrap();
    assert_eq!(
        Folder::open(&tmp.path().join("link")).unwrap_err(),
        not_ours()
    );

    // A sign that is itself a link does not count.
    symlink(tmp.path().join("nowhere"), dir.join(SIGN)).unwrap();
    assert_eq!(Folder::open(&dir).unwrap_err(), not_ours());

    std::fs::write(tmp.path().join("file"), "x").unwrap();
    for bad in [
        tmp.path().join("file"),
        tmp.path().join("m/../photos"),
        "m".into(),
        "/".into(),
        "".into(),
    ] {
        assert_eq!(Folder::open(&bad).unwrap_err(), not_ours(), "{bad:?}");
    }
}

#[test]
fn an_empty_folder_may_be_used() {
    let tmp = temp();
    std::fs::write(tmp.path().join(".DS_Store"), "x").unwrap();
    assert!(Folder::open(tmp.path()).is_ok());
}

/// Whatever program Atlas starts, it holds every lock of Atlas for the moment until it runs.
#[test]
fn a_lock_that_is_held_for_a_moment_is_waited_for() {
    let tmp = temp();
    let dir = tmp.path().join("m");
    let first = Folder::open(&dir).unwrap();
    let copy = first.lock_for_child().unwrap();
    drop(first);
    let held = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(copy);
    });
    assert!(Folder::open(&dir).is_ok());
    held.join().unwrap();
}

#[test]
fn only_one_at_a_time_works_in_a_folder() {
    let tmp = temp();
    let dir = tmp.path().join("m");
    let first = Folder::open(&dir).unwrap();
    assert!(Folder::open(&dir).is_err());
    let child = first.lock_for_child().unwrap();
    drop(first);
    assert!(Folder::open(&dir).is_err(), "the child is still at work");
    drop(child);
    assert!(Folder::open(&dir).is_ok());
}

#[test]
fn remove_deletes_the_folder_and_nothing_a_link_leads_to() {
    let tmp = temp();
    let other = tmp.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("keep"), "x").unwrap();
    let f = Folder::open(&tmp.path().join("m")).unwrap();
    f.write("deep/x", b"1").unwrap();
    symlink(&other, f.path().join("link")).unwrap();
    symlink(&other, f.path().join("deep/link")).unwrap();
    let dir = f.path().to_owned();
    f.remove().unwrap();
    assert!(!dir.exists());
    assert!(other.join("keep").exists());
}

#[test]
fn the_free_space_is_told_for_a_folder_that_is_not_there_yet() {
    let tmp = temp();
    assert!(free_bytes(&tmp.path().join("not/yet")).unwrap() > 0);
}
