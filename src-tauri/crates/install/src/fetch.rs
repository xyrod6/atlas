//! Downloads a list of files, each with the address of one fixed version, its size and its fingerprint.
//!
//! - A file gets its name only when its size and fingerprint are right. Until then it is called `<name>.part`; a broken
//!   download goes on from there.
//! - At most the pinned number of bytes is taken, so a wrong server cannot fill the disk.
//! - Proxies are not used: neither variables of the environment nor settings of the Mac send the download elsewhere.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::{header, StatusCode};
use sha2::{Digest, Sha256};
use url::Url;

use crate::folder::{finish, is_proper, part_of, Folder};
use crate::Stop;

/// One file to download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    /// Names a fixed version, never a branch that moves.
    pub url: String,
    pub size: u64,
    /// SHA-256 in lower-case hex.
    pub sha256: String,
    /// Where it goes: a plain path (`config.json`, `voices/a.bin`) below the folder of the installation.
    pub target: String,
}

/// Files (name, size, SHA-256) of a Hugging Face repository at `revision`, which is the id of a commit.
pub fn huggingface<'a>(
    repo: &str,
    revision: &str,
    files: impl IntoIterator<Item = (&'a str, u64, &'a str)>,
) -> Vec<Download> {
    files
        .into_iter()
        .map(|(name, size, sha256)| Download {
            url: format!("https://huggingface.co/{repo}/resolve/{revision}/{name}"),
            size,
            sha256: sha256.to_string(),
            target: name.to_string(),
        })
        .collect()
}

/// Where files may come from, directly or after a redirect. A dot at the start stands for everything below that name.
/// Hugging Face sends big files from servers near the user, whose names below hf.co differ.
const HOSTS: &[&str] = &[
    "huggingface.co",
    ".hf.co",
    "github.com",
    "release-assets.githubusercontent.com",
];

/// How the network is used. Only the tests have another one than `REAL`.
#[derive(Clone, Copy)]
pub(crate) struct Net {
    scheme: &'static str,
    hosts: &'static [&'static str],
    any_port: bool,
    /// A connection that says nothing for this long is broken.
    silence: Duration,
    /// The pause before the first new try; it doubles each time.
    pause: Duration,
}

impl Net {
    pub(crate) const REAL: Net = Net {
        scheme: "https",
        hosts: HOSTS,
        any_port: false,
        silence: Duration::from_secs(30),
        pause: Duration::from_secs(1),
    };

    /// For the server of the tests.
    #[cfg(test)]
    pub(crate) const LOCAL: Net = Net {
        scheme: "http",
        hosts: &["127.0.0.1"],
        any_port: true,
        silence: Duration::from_millis(500),
        pause: Duration::from_millis(5),
    };

    fn allows(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let known = self.hosts.iter().any(|h| match h.strip_prefix('.') {
            Some(_) => host.len() > h.len() && host.ends_with(h),
            None => host == *h,
        });
        known
            && url.scheme() == self.scheme
            && url.username().is_empty()
            && url.password().is_none()
            && (self.any_port || url.port().is_none())
    }
}

/// The number of bytes of `files`, when the list is one that may be downloaded.
pub(crate) fn checked_total(files: &[Download], net: &Net) -> Result<u64, String> {
    let mut targets = std::collections::BTreeSet::new();
    let mut total = 0u64;
    for f in files {
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if !is_proper(&f.target) {
            return Err(format!("not a plain path: {:?}", f.target));
        }
        // The file system does not tell capital letters from small ones.
        if !targets.insert(f.target.to_ascii_lowercase()) {
            return Err(format!("twice in the list: {}", f.target));
        }
        if f.sha256.len() != 64 || !f.sha256.bytes().all(hex) {
            return Err(format!("not a fingerprint: {}", f.target));
        }
        if !Url::parse(&f.url).is_ok_and(|u| net.allows(&u)) {
            return Err(format!("not an address that is allowed: {}", f.url));
        }
        total = total.checked_add(f.size).ok_or("too big")?;
    }
    Ok(total)
}

/// How often a broken connection is tried again with no byte gained in between.
const TRIES: u32 = 5;
/// How often in all, for a server that sends a few bytes each time.
const CONNECTIONS: u32 = 300;
const REDIRECTS: usize = 5;
const CANCEL_POLL: Duration = Duration::from_millis(100);

/// What can be tried again, what may be right from the start, and what cannot.
enum Broken {
    Line(String),
    /// The fingerprint is wrong, and a part of the file is from an earlier connection.
    Mixed,
    Stop(Stop),
}

impl From<Stop> for Broken {
    fn from(s: Stop) -> Broken {
        Broken::Stop(s)
    }
}

fn disk(e: std::io::Error) -> Broken {
    Broken::Stop(Stop::disk(e))
}

fn damaged() -> Stop {
    Stop::failed(
        "The download is not the file Atlas expects, so it was thrown away. Try again later.",
    )
}

pub(crate) struct Fetcher {
    client: reqwest::Client,
    rt: tokio::runtime::Runtime,
    net: Net,
}

impl Fetcher {
    pub(crate) fn new(net: Net) -> Result<Fetcher, Stop> {
        let wrong = || Stop::failed("The download could not be prepared.");
        let client = reqwest::Client::builder()
            .https_only(net.scheme == "https")
            .redirect(reqwest::redirect::Policy::custom(move |to| {
                if to.previous().len() > REDIRECTS || !net.allows(to.url()) {
                    to.error("an address that is not allowed")
                } else {
                    to.follow()
                }
            }))
            .no_proxy()
            .referer(false)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(net.silence)
            .user_agent("atlas")
            .build()
            .map_err(|_| wrong())?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| wrong())?;
        Ok(Fetcher { client, rt, net })
    }

    /// Gets every file of `files` into `folder`. `progress` hears how many bytes of all of them are there.
    pub(crate) fn all(
        &self,
        files: &[Download],
        folder: &Folder,
        cancel: &AtomicBool,
        progress: &dyn Fn(u64),
    ) -> Result<(), Stop> {
        checked_total(files, &self.net)
            .map_err(|_| Stop::failed("The list of files to download is not valid."))?;
        let mut before = 0;
        for f in files {
            self.one(f, folder, cancel, &|n| progress(before + n))?;
            before += f.size;
        }
        Ok(())
    }

    fn one(
        &self,
        f: &Download,
        folder: &Folder,
        cancel: &AtomicBool,
        progress: &dyn Fn(u64),
    ) -> Result<(), Stop> {
        let path = folder.place(&f.target)?;
        if is_file(&path, f.size) && fingerprint(&path, cancel)? == f.sha256 {
            progress(f.size);
            return Ok(());
        }
        let part = part_of(&path);
        let (mut tries, mut had, mut mixed) = (0, 0, false);
        for _ in 0..CONNECTIONS {
            match self.rt.block_on(self.connect(f, &part, cancel, progress)) {
                Ok(file) => return finish(&file, &part, &path),
                Err(Broken::Mixed) if !mixed => mixed = true,
                Err(Broken::Mixed) => return Err(damaged()),
                Err(Broken::Stop(s)) => return Err(s),
                Err(Broken::Line(why)) => {
                    let have = std::fs::metadata(&part).map_or(0, |m| m.len());
                    tries = if have > had { 1 } else { tries + 1 };
                    had = have;
                    if tries >= TRIES {
                        return Err(Stop::Failed(why));
                    }
                    self.rest(self.net.pause * 2u32.pow(tries - 1), cancel)?;
                }
            }
        }
        Err(Stop::failed("The connection breaks off again and again."))
    }

    fn rest(&self, pause: Duration, cancel: &AtomicBool) -> Result<(), Stop> {
        let until = Instant::now() + pause;
        while Instant::now() < until {
            if cancel.load(Ordering::SeqCst) {
                return Err(Stop::Cancelled);
            }
            std::thread::sleep(CANCEL_POLL.min(pause));
        }
        Ok(())
    }

    /// One connection: from what `part` has to the end of the file, and the check of the whole.
    async fn connect(
        &self,
        f: &Download,
        part: &Path,
        cancel: &AtomicBool,
        progress: &dyn Fn(u64),
    ) -> Result<File, Broken> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(part)
            .map_err(disk)?;
        let mut have = file.metadata().map_err(disk)?.len();
        if have > f.size {
            file.set_len(0).map_err(disk)?;
            have = 0;
        }
        let mut from_before = have > 0;
        let mut hash = Sha256::new();
        feed(&mut file, &mut hash, cancel)?;
        progress(have);
        if have < f.size {
            let mut ask = self
                .client
                .get(&f.url)
                // The size and the fingerprint are those of the file itself.
                .header(header::ACCEPT_ENCODING, "identity");
            if have > 0 {
                ask = ask.header(header::RANGE, format!("bytes={have}-"));
            }
            let answer = until_cancelled(cancel, ask.send()).await?.map_err(line)?;
            match answer.status() {
                StatusCode::PARTIAL_CONTENT if have > 0 => {
                    if !goes_on(&answer, have, f.size) {
                        let _ = std::fs::remove_file(part);
                        return Err(Broken::Line("The download could not be continued.".into()));
                    }
                }
                // The whole file, also when only the rest was asked for.
                StatusCode::OK => {
                    file.set_len(0).map_err(disk)?;
                    file.seek(SeekFrom::Start(0)).map_err(disk)?;
                    hash = Sha256::new();
                    (have, from_before) = (0, false);
                }
                StatusCode::RANGE_NOT_SATISFIABLE => {
                    let _ = std::fs::remove_file(part);
                    return Err(Broken::Line("The download could not be continued.".into()));
                }
                s if s.is_server_error()
                    || s == StatusCode::TOO_MANY_REQUESTS
                    || s == StatusCode::REQUEST_TIMEOUT =>
                {
                    return Err(Broken::Line(format!(
                        "The server of the download does not work at the moment ({}).",
                        s.as_u16()
                    )));
                }
                s => {
                    return Err(Broken::Stop(Stop::Failed(format!(
                        "The server of the download refused it ({}).",
                        s.as_u16()
                    ))));
                }
            }
            if answer.content_length().is_some_and(|n| n != f.size - have) {
                let _ = std::fs::remove_file(part);
                return Err(Broken::Stop(damaged()));
            }
            let mut body = answer.bytes_stream();
            while let Some(chunk) = until_cancelled(cancel, body.next()).await? {
                let chunk = chunk.map_err(line)?;
                have += chunk.len() as u64;
                if have > f.size {
                    let _ = std::fs::remove_file(part);
                    return Err(Broken::Stop(damaged()));
                }
                file.write_all(&chunk).map_err(disk)?;
                hash.update(&chunk);
                progress(have);
            }
            if have < f.size {
                return Err(Broken::Line("The connection broke off.".into()));
            }
        }
        if format!("{:x}", hash.finalize()) != f.sha256 {
            // Nothing of it is worth keeping.
            let _ = std::fs::remove_file(part);
            return Err(if from_before {
                Broken::Mixed
            } else {
                Broken::Stop(damaged())
            });
        }
        Ok(file)
    }
}

pub(crate) fn is_file(path: &Path, size: u64) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == size)
}

/// SHA-256 of `file`, in lower-case hex.
pub(crate) fn fingerprint(file: &Path, cancel: &AtomicBool) -> Result<String, Stop> {
    let mut hash = Sha256::new();
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(file)
        .map_err(Stop::disk)?;
    feed(&mut f, &mut hash, cancel)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn feed(from: &mut File, hash: &mut Sha256, cancel: &AtomicBool) -> Result<(), Stop> {
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(Stop::Cancelled);
        }
        match from.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => hash.update(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(Stop::disk(e)),
        }
    }
}

/// Without the address in the text: it may hold a signature of the server's.
fn line(e: reqwest::Error) -> Broken {
    if e.is_redirect() {
        return Broken::Stop(Stop::failed(
            "The download was sent on to an address that Atlas does not know, so it was stopped.",
        ));
    }
    Broken::Line(
        if e.is_timeout() {
            "The server of the download does not answer. Check the internet connection and try again."
        } else {
            "The download needs an internet connection."
        }
        .into(),
    )
}

/// Whether the answer is the rest of the file that was asked for: `bytes <at>-<size - 1>/<size>`.
fn goes_on(answer: &reqwest::Response, at: u64, size: u64) -> bool {
    answer
        .headers()
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        == Some(format!("bytes {at}-{}/{size}", size - 1).as_str())
}

async fn until_cancelled<T>(
    cancel: &AtomicBool,
    work: impl std::future::Future<Output = T>,
) -> Result<T, Stop> {
    let mut work = std::pin::pin!(work);
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(Stop::Cancelled);
        }
        if let Ok(done) = tokio::time::timeout(CANCEL_POLL, &mut work).await {
            return Ok(done);
        }
    }
}

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;
