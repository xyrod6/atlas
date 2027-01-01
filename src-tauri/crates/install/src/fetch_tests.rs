use std::cell::RefCell;
use std::path::PathBuf;

use proptest::prelude::*;

use super::*;
use crate::test_server::{bytes, sha, Act, Server};

const NAME: &str = "deep/a.bin";

struct Case {
    server: Server,
    body: Vec<u8>,
    _tmp: tempfile::TempDir,
    folder: Folder,
    file: Download,
}

fn case(acts: Vec<Act>) -> Case {
    let (tmp, body) = (tempfile::tempdir().unwrap(), bytes(50_000));
    let server = Server::new(vec![(NAME, body.clone())], acts);
    Case {
        folder: Folder::open(&tmp.path().join("m")).unwrap(),
        file: server.file(NAME, &body),
        _tmp: tmp,
        server,
        body,
    }
}

impl Case {
    fn path(&self) -> PathBuf {
        self.folder.path().join(NAME)
    }

    fn part(&self) -> PathBuf {
        part_of(&self.path())
    }

    fn get(&self) -> Result<(), Stop> {
        let files = std::slice::from_ref(&self.file);
        Fetcher::new(Net::LOCAL)?.all(files, &self.folder, &AtomicBool::new(false), &|_| {})
    }

    fn is_right(&self) -> bool {
        std::fs::read(self.path()).is_ok_and(|b| b == self.body) && !self.part().exists()
    }

    fn is_clean(&self) -> bool {
        !self.path().exists() && !self.part().exists()
    }
}

fn why(r: Result<(), Stop>) -> String {
    match r {
        Err(Stop::Failed(why)) => why,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_file_is_downloaded_and_the_next_time_only_checked() {
    let c = case(vec![]);
    let seen = RefCell::new(Vec::new());
    let fetcher = Fetcher::new(Net::LOCAL).unwrap();
    let files = std::slice::from_ref(&c.file);
    fetcher
        .all(files, &c.folder, &AtomicBool::new(false), &|n| {
            seen.borrow_mut().push(n)
        })
        .unwrap();
    assert!(c.is_right());
    assert!(seen.borrow().is_sorted());
    assert_eq!(seen.borrow().last(), Some(&200_000));
    c.get().unwrap();
    assert_eq!(c.server.count(), 1);
}

#[test]
fn nothing_about_the_user_is_sent() {
    let c = case(vec![]);
    c.get().unwrap();
    let asked = c.server.asked.lock().unwrap()[0].to_lowercase();
    let mut names: Vec<_> = asked
        .lines()
        .skip(1)
        .filter_map(|l| l.split(':').next())
        .collect();
    names.retain(|n| !n.is_empty());
    names.sort_unstable();
    assert_eq!(names, ["accept", "accept-encoding", "host", "user-agent"]);
    assert!(asked.contains("user-agent: atlas\r\n"));
}

#[test]
fn a_cut_connection_goes_on_where_it_stopped() {
    let c = case(vec![Act::Cut(70_000), Act::Cut(30_000)]);
    c.get().unwrap();
    assert!(c.is_right());
    let want = [
        None,
        Some("bytes=70000-".to_string()),
        Some("bytes=100000-".to_string()),
    ];
    assert_eq!(c.server.ranges(), want);
}

#[test]
fn silence_is_a_broken_connection() {
    let c = case(vec![Act::Hang(1000)]);
    c.get().unwrap();
    assert!(c.is_right());
}

#[test]
fn a_server_that_ignores_the_range_sends_it_all_again() {
    let c = case(vec![Act::Cut(70_000), Act::IgnoreRange]);
    c.get().unwrap();
    assert!(c.is_right());
    assert_eq!(c.server.count(), 2);
}

#[test]
fn another_range_than_asked_for_is_not_taken() {
    let c = case(vec![Act::Cut(70_000), Act::OtherRange]);
    c.get().unwrap();
    assert!(c.is_right());
    assert_eq!(c.server.ranges()[2], None, "from the start");
}

#[test]
fn a_refused_range_starts_again() {
    let c = case(vec![Act::Cut(70_000), Act::Status(416)]);
    c.get().unwrap();
    assert!(c.is_right());
}

#[test]
fn a_busy_server_is_asked_again_but_not_for_ever() {
    let c = case(vec![Act::Status(503), Act::Status(429)]);
    c.get().unwrap();
    assert!(c.is_right());
    let c = case(vec![Act::Status(503); 20]);
    assert!(why(c.get()).contains("503"));
    assert_eq!(c.server.count(), TRIES as usize);
}

#[test]
fn a_file_that_is_not_there_is_not_asked_for_again() {
    let c = case(vec![Act::Status(404)]);
    assert!(why(c.get()).contains("404"));
    assert_eq!(c.server.count(), 1);
}

#[test]
fn a_wrong_fingerprint_is_refused_and_leaves_nothing() {
    let mut other = bytes(50_000);
    other[123] ^= 1;
    let c = case(vec![Act::Body(other)]);
    assert_eq!(c.get(), Err(damaged()));
    assert!(c.is_clean());
    assert_eq!(c.server.count(), 1);
}

#[test]
fn a_wrong_size_is_refused_and_leaves_nothing() {
    for n in [49_999, 50_001] {
        let c = case(vec![Act::Body(bytes(n))]);
        assert_eq!(c.get(), Err(damaged()));
        assert!(c.is_clean());
    }
}

#[test]
fn a_server_cannot_send_more_than_the_file() {
    let c = case(vec![Act::Endless]);
    assert_eq!(c.get(), Err(damaged()));
    assert!(c.is_clean());
}

#[test]
fn a_part_that_was_damaged_on_the_disk_is_downloaded_again() {
    let c = case(vec![]);
    c.folder.place(NAME).unwrap();
    std::fs::write(c.part(), vec![9; 1000]).unwrap();
    c.get().unwrap();
    assert!(c.is_right());
    assert_eq!(c.server.ranges(), [Some("bytes=1000-".to_string()), None]);

    // One that is complete, or too long, as well.
    for n in [200_000, 200_001] {
        let c = case(vec![]);
        c.folder.place(NAME).unwrap();
        std::fs::write(c.part(), vec![9; n]).unwrap();
        c.get().unwrap();
        assert!(c.is_right());
        assert_eq!(c.server.ranges(), [None]);
    }
}

#[test]
fn a_file_that_was_changed_is_downloaded_again() {
    let c = case(vec![]);
    c.folder.place(NAME).unwrap();
    std::fs::write(c.path(), vec![9; 200_000]).unwrap();
    c.get().unwrap();
    assert!(c.is_right());
}

#[test]
fn a_redirect_is_followed_only_to_a_known_host() {
    let good = Server::new(vec![(NAME, bytes(50_000))], vec![]);
    let c = case(vec![Act::Redirect(good.url(NAME))]);
    c.get().unwrap();
    assert!(c.is_right());

    let to = format!("http://localhost:{}/{NAME}", good.port);
    let c = case(vec![Act::Redirect(to)]);
    assert!(why(c.get()).contains("does not know"));
    assert!(!c.path().exists());
    assert_eq!(
        (c.server.count(), good.count()),
        (1, 1),
        "the other one was not even asked"
    );
}

#[test]
fn redirects_end() {
    let c = case(vec![]);
    let loops = vec![Act::Redirect(format!("/{NAME}")); 50];
    let server = Server::new(vec![(NAME, vec![])], loops);
    let c = Case {
        file: server.file(NAME, &c.body),
        server,
        ..c
    };
    assert!(why(c.get()).contains("does not know"));
    assert_eq!(c.server.count(), REDIRECTS + 1);
}

#[test]
fn cancel_works_in_the_middle_of_a_file_and_keeps_the_part() {
    let c = case(vec![Act::Hang(70_000)]);
    let cancel = AtomicBool::new(false);
    let files = std::slice::from_ref(&c.file);
    let end = Fetcher::new(Net::LOCAL)
        .unwrap()
        .all(files, &c.folder, &cancel, &|n| {
            if n == 70_000 {
                cancel.store(true, Ordering::SeqCst);
            }
        });
    assert_eq!(end, Err(Stop::Cancelled));
    assert!(!c.path().exists());
    assert_eq!(std::fs::metadata(c.part()).unwrap().len(), 70_000);
    c.get().unwrap();
    assert!(c.is_right());
    assert_eq!(c.server.ranges()[1].as_deref(), Some("bytes=70000-"));
}

#[test]
fn http_is_refused_before_anything_is_asked() {
    let c = case(vec![]);
    let files = std::slice::from_ref(&c.file);
    let real = Fetcher::new(Net::REAL).unwrap();
    let never = AtomicBool::new(false);
    assert!(real.all(files, &c.folder, &never, &|_| {}).is_err());
    // Also by the client itself, below the check of the list.
    let asked = real.rt.block_on(real.client.get(&c.file.url).send());
    assert!(asked.is_err());
    assert_eq!(c.server.count(), 0);
}

#[test]
fn a_link_in_the_folder_is_not_written_through() {
    let c = case(vec![]);
    let other = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(other.path(), c.folder.path().join("deep")).unwrap();
    assert!(why(c.get()).contains("belongs"));
    assert_eq!(std::fs::read_dir(other.path()).unwrap().count(), 0);
    assert_eq!(c.server.count(), 0);
}

fn allowed(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| Net::REAL.allows(&u))
}

#[test]
fn only_known_hosts_over_https() {
    for good in [
        "https://huggingface.co/a",
        "https://us.aws.cdn.hf.co/a?b",
        "https://HuggingFace.co:443/a",
        "https://github.com/a",
        "https://release-assets.githubusercontent.com/a",
    ] {
        assert!(allowed(good), "{good}");
    }
    for bad in [
        "http://huggingface.co/a",
        "ftp://huggingface.co/a",
        "file:///etc/passwd",
        "https://huggingface.co:8443/a",
        "https://user@huggingface.co/a",
        "https://:pass@huggingface.co/a",
        "https://huggingface.co.example.com/a",
        "https://huggingface.co./a",
        "https://evil-huggingface.co/a",
        "https://evilhf.co/a",
        "https://.hf.co/a",
        "https://raw.githubusercontent.com/a",
        "https://example.com/huggingface.co",
        "https://example.com#huggingface.co",
        "https://huggingface.co@example.com/a",
        "https://127.0.0.1/a",
        "https://[::1]/a",
    ] {
        assert!(!allowed(bad), "{bad}");
    }
}

#[test]
fn a_list_with_a_mistake_is_refused() {
    let one = || huggingface("a/b", "0123", [("x.bin", 5, sha(b"hello").as_str())]).remove(0);
    let total = |files: &[Download]| checked_total(files, &Net::REAL);
    assert_eq!(one().url, "https://huggingface.co/a/b/resolve/0123/x.bin");
    assert_eq!(total(&[one()]), Ok(5));
    let bad = |f: fn(&mut Download)| {
        let mut d = one();
        f(&mut d);
        total(&[d])
    };
    assert!(bad(|d| d.target = "../x".into()).is_err());
    assert!(bad(|d| d.target = "/x".into()).is_err());
    assert!(bad(|d| d.sha256.make_ascii_uppercase()).is_err());
    assert!(bad(|d| d.sha256.truncate(40)).is_err());
    assert!(bad(|d| d.url = d.url.replace("https", "http")).is_err());
    assert!(bad(|d| d.url = "https://example.com/x".into()).is_err());
    let capital = Download {
        target: "X.bin".into(),
        ..one()
    };
    assert!(
        total(&[one(), capital]).is_err(),
        "the same file for the file system"
    );
    let huge = Download {
        target: "y".into(),
        size: u64::MAX,
        ..one()
    };
    assert!(total(&[one(), huge]).is_err());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]
    #[test]
    fn however_often_it_breaks_the_file_is_right(cuts in prop::collection::vec(1usize..40_000, 0..5)) {
        let c = case(cuts.into_iter().map(Act::Cut).collect());
        prop_assert_eq!(c.get(), Ok(()));
        prop_assert!(c.is_right());
    }
}
