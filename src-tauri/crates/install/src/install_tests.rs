use super::*;
use crate::test_server::{bytes, Act, Server};

struct Case {
    server: Server,
    tmp: tempfile::TempDir,
    files: Vec<Download>,
}

fn case(acts: Vec<Act>) -> Case {
    let (one, two) = (bytes(50_000), bytes(20_000));
    let server = Server::new(
        vec![("one.bin", one.clone()), ("deep/two.bin", two.clone())],
        acts,
    );
    Case {
        files: vec![
            server.file("one.bin", &one),
            server.file("deep/two.bin", &two),
        ],
        server,
        tmp: tempfile::tempdir().unwrap(),
    }
}

impl Case {
    fn dir(&self) -> PathBuf {
        self.tmp.path().join("m")
    }

    fn installer(&self) -> Installer {
        self.version("1")
    }

    fn version(&self, v: &str) -> Installer {
        Installer::files_with(self.dir(), v, self.files.clone(), Net::LOCAL).unwrap()
    }
}

pub(crate) fn wait(i: &Installer) -> Status {
    until(i, |s| s.state != State::Installing)
}

pub(crate) fn until(i: &Installer, good: impl Fn(&Status) -> bool) -> Status {
    for _ in 0..4000 {
        let s = i.status();
        if good(&s) {
            return s;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("it does not come: {:?}", i.status());
}

#[test]
fn it_installs_and_tells_every_change() {
    let c = case(vec![]);
    let i = c.installer();
    let told = Arc::new(Mutex::new(Vec::new()));
    let t = told.clone();
    i.on_change(Arc::new(move |s| t.lock().unwrap().push(s.clone())));
    let before = i.status();
    assert_eq!((before.state, before.version), (State::Absent, None));
    assert_eq!((before.done_bytes, before.total_bytes), (0, 280_000));
    assert!(before.free_bytes.unwrap() > 0);
    i.install();
    let end = wait(&i);
    assert_eq!((end.state, end.step), (State::Ready, None));
    assert_eq!(
        (end.done_bytes, end.version.as_deref()),
        (280_000, Some("1"))
    );
    i.cancel();
    let told = told.lock().unwrap();
    assert_eq!(told.first().unwrap().state, State::Installing);
    assert_eq!(
        *told.last().unwrap(),
        Status {
            free_bytes: told.last().unwrap().free_bytes,
            ..end
        }
    );
    let steps: Vec<_> = told.iter().filter_map(|s| s.step).collect();
    assert!(steps.contains(&Step::Model) && steps.last() == Some(&Step::Check));

    assert!(c.installer().is_ready(), "in the next run of Atlas too");
    assert_eq!(c.installer().install().state, State::Ready);
    assert_eq!(c.server.count(), 2);
}

#[test]
fn the_status_says_how_much_has_to_be_free() {
    let c = case(vec![]);
    let i = c.installer();
    assert_eq!(i.status().need_bytes, Some(280_000 + SPARE));
    // What an earlier run has left there is not needed again.
    std::fs::create_dir(i.dir()).unwrap();
    std::fs::write(i.dir().join("part"), vec![0; 80_000]).unwrap();
    assert_eq!(i.status().need_bytes, Some(200_000 + SPARE));
    std::fs::remove_dir_all(i.dir()).unwrap();
    i.install();
    assert_eq!(wait(&i).need_bytes, None);
}

#[test]
fn the_status_has_the_names_that_the_windows_know() {
    let s = Status {
        state: State::Installing,
        step: Some(Step::Packages),
        done_bytes: 1,
        total_bytes: 2,
        free_bytes: Some(3),
        need_bytes: Some(4),
        error: None,
        version: None,
    };
    assert_eq!(
        serde_json::to_value(s).unwrap(),
        serde_json::json!({"state": "installing", "step": "packages", "done_bytes": 1, "total_bytes": 2,
            "free_bytes": 3, "need_bytes": 4, "error": null, "version": null})
    );
}

#[test]
fn progress_is_told_at_most_four_times_a_second() {
    let c = case(vec![]);
    let i = c.installer();
    let told = Arc::new(Mutex::new(0));
    let t = told.clone();
    i.on_change(Arc::new(move |_| *t.lock().unwrap() += 1));
    for n in 0..1000 {
        i.shared.change(false, |s| s.done_bytes = n);
    }
    assert!(*told.lock().unwrap() <= 2);
    assert_eq!(lock(&i.shared.inner).status.done_bytes, 999);
}

#[test]
fn half_an_installation_is_never_ready() {
    let c = case(vec![Act::Serve, Act::Status(404)]);
    let i = c.installer();
    i.install();
    let end = wait(&i);
    assert_eq!(end.state, State::Failed);
    assert!(end.error.unwrap().contains("404"));
    assert!(c.dir().join("one.bin").exists());
    assert_eq!(c.installer().status().state, State::Absent);
    // The second try has only the rest to do.
    i.install();
    assert_eq!(wait(&i).state, State::Ready);
    assert_eq!(c.server.count(), 3);
}

#[test]
fn only_the_marker_makes_it_complete() {
    let c = case(vec![]);
    let i = c.installer();
    i.install();
    assert_eq!(wait(&i).state, State::Ready);
    let marker = c.dir().join(MARKER);
    let text = std::fs::read_to_string(&marker).unwrap();

    std::fs::remove_file(&marker).unwrap();
    assert_eq!(i.status().state, State::Absent);
    std::fs::write(&marker, "1").unwrap();
    assert_eq!(i.status().state, State::Absent);
    std::fs::write(&marker, &text).unwrap();
    assert!(i.is_ready());

    std::fs::remove_file(c.dir().join("one.bin")).unwrap();
    assert_eq!(i.status().state, State::Absent, "a file is missing");
    i.install();
    assert_eq!(wait(&i).state, State::Ready);
    assert_eq!(c.server.count(), 3, "only the missing file");
}

#[test]
fn another_version_or_another_file_does_not_count() {
    let mut c = case(vec![]);
    let i = c.installer();
    i.install();
    wait(&i);
    assert_eq!(c.version("2").status().state, State::Absent);
    c.files[1].sha256 = "0".repeat(64);
    assert_eq!(c.installer().status().state, State::Absent);
}

#[test]
fn cancel_ends_it_and_the_next_time_it_goes_on() {
    let c = case(vec![Act::Hang(70_000)]);
    let i = c.installer();
    i.install();
    assert_eq!(i.install().state, State::Installing, "only one runs");
    until(&i, |s| s.done_bytes == 70_000);
    let end = i.cancel();
    assert_eq!(
        (end.state, end.step, end.error),
        (State::Absent, None, None)
    );
    i.install();
    assert_eq!(wait(&i).state, State::Ready);
    assert_eq!(c.server.ranges()[1].as_deref(), Some("bytes=70000-"));
    assert_eq!(i.cancel().state, State::Ready, "nothing to cancel");
}

#[test]
fn without_space_nothing_is_asked_for() {
    let mut c = case(vec![]);
    c.files[0].size = 1 << 60;
    let i = c.installer();
    i.install();
    let end = wait(&i);
    assert_eq!(end.state, State::Failed);
    assert!(end.error.unwrap().contains("not enough free space"));
    assert_eq!(c.server.count(), 0);
}

#[test]
fn a_list_that_leads_out_of_the_folder_makes_no_installer() {
    let mut c = case(vec![]);
    c.files[0].target = "../one.bin".into();
    assert!(Installer::files_with(c.dir(), "1", c.files.clone(), Net::LOCAL).is_err());
    assert!(
        Installer::files(c.dir(), "1", vec![c.files[1].clone()]).is_err(),
        "http"
    );
}

#[test]
fn remove_deletes_it_all_and_it_can_be_installed_again() {
    let c = case(vec![]);
    let i = c.installer();
    assert_eq!(
        i.remove().unwrap().state,
        State::Absent,
        "nothing there is fine"
    );
    i.install();
    wait(&i);
    let end = i.remove().unwrap();
    assert_eq!((end.state, end.done_bytes), (State::Absent, 0));
    assert!(!c.dir().exists() && c.tmp.path().exists());
    i.install();
    assert_eq!(wait(&i).state, State::Ready);
}

#[test]
fn remove_works_during_an_installation() {
    let c = case(vec![Act::Hang(10)]);
    let i = c.installer();
    i.install();
    until(&i, |s| s.done_bytes == 10);
    assert_eq!(i.remove().unwrap().state, State::Absent);
    assert!(!c.dir().exists());
}

#[test]
fn a_folder_of_somebody_else_is_left_alone() {
    let c = case(vec![]);
    std::fs::create_dir(c.dir()).unwrap();
    std::fs::write(c.dir().join("letter.txt"), "x").unwrap();
    let i = c.installer();
    assert!(i.remove().unwrap_err().contains("not from Atlas"));
    i.install();
    assert_eq!(wait(&i).state, State::Failed);
    assert_eq!(std::fs::read_dir(c.dir()).unwrap().count(), 1);

    // A link to the folder of a real installation: neither ready, nor installed into, nor deleted.
    let c = case(vec![]);
    let i = c.installer();
    i.install();
    wait(&i);
    let link = c.tmp.path().join("link");
    std::os::unix::fs::symlink(c.dir(), &link).unwrap();
    let j = Installer::files_with(link, "1", c.files.clone(), Net::LOCAL).unwrap();
    assert_eq!(j.status().state, State::Absent);
    assert!(j.remove().is_err());
    assert!(i.is_ready());
}

#[test]
fn two_atlases_do_not_install_at_the_same_time() {
    // The first one is at work for longer than the second waits for it.
    let c = case(vec![Act::Hang(10); 5]);
    let (i, j) = (c.installer(), c.installer());
    i.install();
    until(&i, |s| s.done_bytes == 10);
    j.install();
    let end = wait(&j);
    assert_eq!(end.state, State::Failed);
    assert!(end.error.unwrap().contains("still at work"));
    assert!(j.remove().is_err());
    assert_eq!(i.status().state, State::Installing);
}
