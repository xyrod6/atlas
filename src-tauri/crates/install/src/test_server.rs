//! A web server on this Mac for the tests, that can also do what a broken or hostile one does.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::fetch::Download;

/// What the server does with one request. After the last one of its list it serves properly.
#[derive(Clone, Debug)]
pub enum Act {
    Serve,
    /// This many bytes, then the connection ends.
    Cut(usize),
    /// This many bytes, then silence.
    Hang(usize),
    /// The whole file, although only a part was asked for.
    IgnoreRange,
    /// An answer to a range that is another range.
    OtherRange,
    Status(u16),
    Redirect(String),
    /// Other bytes, with a right length for them.
    Body(Vec<u8>),
    /// Other bytes without any length.
    Endless,
}

pub struct Server {
    pub port: u16,
    /// Whole requests, as they came.
    pub asked: Arc<Mutex<Vec<String>>>,
}

pub fn sha(body: &[u8]) -> String {
    format!("{:x}", Sha256::digest(body))
}

/// Bytes in which every part is different.
pub fn bytes(n: u32) -> Vec<u8> {
    (0..n).flat_map(|i| i.to_le_bytes()).collect()
}

impl Server {
    pub fn new(files: Vec<(&'static str, Vec<u8>)>, acts: Vec<Act>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (log, files) = (asked.clone(), Arc::new(files));
        std::thread::spawn(move || {
            let mut acts = acts.into_iter();
            for stream in listener.incoming().flatten() {
                let (log, files) = (log.clone(), files.clone());
                let act = acts.next().unwrap_or(Act::Serve);
                std::thread::spawn(move || answer(stream, &files, &act, &log));
            }
        });
        Server { port, asked }
    }

    pub fn url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}", self.port)
    }

    pub fn file(&self, name: &str, body: &[u8]) -> Download {
        Download {
            url: self.url(name),
            size: body.len() as u64,
            sha256: sha(body),
            target: name.to_string(),
        }
    }

    pub fn count(&self) -> usize {
        self.asked.lock().unwrap().len()
    }

    /// The `Range` of every request.
    pub fn ranges(&self) -> Vec<Option<String>> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|r| header(r, "range")).collect()
    }
}

fn header(request: &str, name: &str) -> Option<String> {
    request.lines().find_map(|l| {
        let (n, v) = l.split_once(':')?;
        n.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
    })
}

fn answer(
    mut s: TcpStream,
    files: &[(&'static str, Vec<u8>)],
    act: &Act,
    log: &Mutex<Vec<String>>,
) -> Option<()> {
    let mut request = String::new();
    let mut lines = BufReader::new(s.try_clone().ok()?);
    while !request.ends_with("\r\n\r\n") {
        if lines.read_line(&mut request).ok()? == 0 {
            return None;
        }
    }
    let name = request
        .split(' ')
        .nth(1)?
        .trim_start_matches('/')
        .to_string();
    let range = header(&request, "range");
    log.lock().unwrap().push(request);
    let from: usize = range
        .and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok())
        .unwrap_or(0);
    let Some((_, body)) = files.iter().find(|(n, _)| *n == name) else {
        return write!(
            s,
            "HTTP/1.1 404 x\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        )
        .ok();
    };
    let whole = |body: &[u8]| {
        let mut out = format!(
            "HTTP/1.1 200 x\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    };
    let part = |from: usize, said: usize| {
        let (rest, size) = (&body[from..], body.len());
        let mut out = format!(
            "HTTP/1.1 206 x\r\nConnection: close\r\nContent-Length: {}\r\nContent-Range: bytes {said}-{}/{size}\r\n\r\n",
            rest.len(),
            size - 1
        )
        .into_bytes();
        out.extend_from_slice(rest);
        out
    };
    let proper = if from > 0 {
        part(from, from)
    } else {
        whole(body)
    };
    let head = proper.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    match act {
        Act::Serve => s.write_all(&proper),
        Act::Cut(n) => s.write_all(&proper[..head + n]),
        Act::Hang(n) => {
            s.write_all(&proper[..head + n]).ok()?;
            std::thread::sleep(Duration::from_secs(20));
            Ok(())
        }
        Act::IgnoreRange => s.write_all(&whole(body)),
        Act::OtherRange => s.write_all(&part(from, from + 1)),
        Act::Status(n) => write!(
            s,
            "HTTP/1.1 {n} x\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        ),
        Act::Redirect(to) => write!(
            s,
            "HTTP/1.1 302 x\r\nConnection: close\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n"
        ),
        Act::Body(other) => s.write_all(&whole(other)),
        Act::Endless => {
            s.write_all(b"HTTP/1.1 200 x\r\nConnection: close\r\n\r\n")
                .ok()?;
            while s.write_all(&[7; 65536]).is_ok() {}
            Ok(())
        }
    }
    .ok()
}
