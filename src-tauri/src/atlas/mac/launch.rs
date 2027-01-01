//! macOS side of `atlas::target`: the real window order, the installed apps, the front-app probe
//! and the launch. Needs the real desktop, so the end-to-end run is the test
//! (`hw_tests::hw_open_launches_calculator_by_a_fuzzy_name_and_the_probe_finds_it`); the decisions
//! live in `target.rs` and are unit-tested there. This file only gathers what they weigh: the folder
//! scan joined with Spotlight's app list (`mdfind`, once, in the background), the running apps and the
//! last-used dates (`mdls`, per candidate, cached), each call bounded.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_graphics::{
    kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer, kCGWindowOwnerPID, CGWindowListCopyWindowInfo,
    CGWindowListOption,
};
use objc2_foundation::{NSBundle, NSString, NSURL};

use crate::atlas::mac::{app_ref, front_pid};
use crate::atlas::model::{AppRef, Rect};
use crate::atlas::runtime::FoundApp;
use crate::atlas::target::{
    match_app, merge_apps, open_argv, parse_mdls_date, pick_target_pid, pick_target_pid_incl_own,
    tier_candidates, InstalledApp, WindowInfo,
};

/// Longest `/usr/bin/open` is waited on, and the sleep between two checks.
const OPEN_DEADLINE: Duration = Duration::from_secs(5);
const OPEN_POLL: Duration = Duration::from_millis(20);

fn number(d: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<f64> {
    d.get(key)?.downcast_ref::<CFNumber>()?.as_f64()
}

/// On-screen windows of every app, frontmost first (the window server's own order).
pub fn windows_front_to_back() -> Vec<WindowInfo> {
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(options, 0) else {
        return Vec::new();
    };
    // SAFETY: the window list is documented as an array of window dictionaries keyed by strings.
    let list =
        unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(list) };
    let (width, height) = (CFString::from_str("Width"), CFString::from_str("Height"));
    list.to_vec()
        .iter()
        .filter_map(|w| {
            // SAFETY: reading CoreGraphics string constants.
            let (pid, layer, alpha, bounds) = unsafe {
                (
                    kCGWindowOwnerPID,
                    kCGWindowLayer,
                    kCGWindowAlpha,
                    kCGWindowBounds,
                )
            };
            let bounds = w.get(bounds)?.downcast::<CFDictionary>().ok()?;
            // SAFETY: the bounds of a window are a dictionary of `Width`/`Height`/`X`/`Y` numbers.
            let bounds =
                unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(bounds) };
            Some(WindowInfo {
                pid: number(w, pid)? as i32,
                layer: number(w, layer)? as i32,
                width: number(&bounds, &width)?,
                height: number(&bounds, &height)?,
                // Absent means opaque.
                alpha: number(w, alpha).unwrap_or(1.0),
            })
        })
        .collect()
}

/// The app Atlas should drive right now, read synchronously: whatever is in front when it is not
/// Atlas itself (`own_pid`), else the app of the frontmost ordinary window that is not Atlas's. This is the
/// runtime's probe, asked when no activation has told it an app yet.
pub fn front_app(own_pid: i32) -> Option<AppRef> {
    let pid = match front_pid() {
        Some(p) if p != own_pid => p,
        _ => pick_target_pid(&windows_front_to_back(), own_pid)?,
    };
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid).map(|a| app_ref(&a))
}

/// The app Atlas acts on right now: `front_app`, except that Atlas itself is the answer when its main
/// window is the frontmost ordinary one (its overlays are never ordinary windows). This is the runtime's
/// probe; the seed of the frontmost tracker keeps using `front_app` (the app behind Atlas).
pub fn target_app(own_pid: i32) -> Option<AppRef> {
    let pid = match front_pid() {
        Some(p) if p != own_pid => p,
        _ => pick_target_pid_incl_own(&windows_front_to_back(), own_pid)?,
    };
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid).map(|a| app_ref(&a))
}

/// Folders searched, in priority order: the same app in two of them is the first one.
fn app_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        "/Applications",
        "/System/Applications",
        "/Applications/Utilities",
        "/System/Applications/Utilities",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if let Some(home) = std::env::var_os("HOME") {
        dirs.insert(1, Path::new(&home).join("Applications"));
    }
    dirs
}

/// Longest `mdfind` (every app Spotlight knows) is waited on.
const MDFIND_DEADLINE: Duration = Duration::from_secs(2);
/// Longest one `mdls` (the last-used date of one app) is waited on.
const MDLS_DEADLINE: Duration = Duration::from_secs(1);

/// The apps Spotlight indexes, filled once by a background thread started at the first use of
/// `installed_apps`; empty until it has finished (or when `mdfind` fails or is too slow).
static INDEXED: Mutex<Vec<InstalledApp>> = Mutex::new(Vec::new());
static INDEX_STARTED: Once = Once::new();

/// Last-used time of an app by path (`None`: Spotlight has none) and when it was asked, kept for
/// `LAST_USED_TTL`.
static LAST_USED: Mutex<Option<HashMap<String, LastUsed>>> = Mutex::new(None);
/// When the date of one app was asked, and what Spotlight said.
type LastUsed = (Instant, Option<f64>);
const LAST_USED_TTL: Duration = Duration::from_secs(10 * 60);

/// `prog` through no shell with its stdout captured, killed when it takes longer than `deadline`.
/// `None` when it could not start, failed or timed out (the log says which, by code and by the tool's
/// own name: never what it was asked). A thread drains the pipe, so a big output cannot block the child
/// on a full pipe while it is waited on.
fn run_captured(prog: &str, argv: &[&str], deadline: Duration) -> Option<String> {
    let tool = Path::new(prog)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tool");
    let failed = |why: &str| {
        crate::atlas::logfile::line(&format!("[atlas-launch] {tool} failed: {why}"));
        None
    };
    let Ok(mut child) = Command::new(prog)
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return failed("not_started");
    };
    let Some(mut out) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return failed("no_pipe");
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    match rx.recv_timeout(deadline) {
        Ok(buf) => {
            if child.wait().is_ok_and(|s| s.success()) {
                Some(String::from_utf8_lossy(&buf).into_owned())
            } else {
                failed("exit_status")
            }
        }
        // Too slow: do not leave it running (the drain thread then sees the end of the pipe).
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            failed("timeout")
        }
    }
}

/// Every app bundle Spotlight lists, by display name; empty when `mdfind` does not answer in time.
fn spotlight_apps() -> Vec<InstalledApp> {
    let Some(out) = run_captured(
        "/usr/bin/mdfind",
        &["kMDItemContentType == 'com.apple.application-bundle'"],
        MDFIND_DEADLINE,
    ) else {
        return Vec::new();
    };
    out.lines()
        .filter_map(|path| {
            let name = Path::new(path)
                .file_name()?
                .to_str()?
                .strip_suffix(".app")?
                .to_string();
            Some(InstalledApp {
                name,
                path: path.to_string(),
            })
        })
        .collect()
}

/// When the app at `path` was last used, per Spotlight; cached for `LAST_USED_TTL` (an app used since
/// is more recent than the cache says).
fn last_used_of(path: &str) -> Option<f64> {
    let cached = LAST_USED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(path).copied())
        .filter(|(at, _)| at.elapsed() < LAST_USED_TTL);
    if let Some((_, known)) = cached {
        return known;
    }
    let time = run_captured(
        "/usr/bin/mdls",
        &["-raw", "-name", "kMDItemLastUsedDate", path],
        MDLS_DEADLINE,
    )
    .and_then(|s| parse_mdls_date(&s));
    LAST_USED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(path.to_string(), (Instant::now(), time));
    time
}

/// The display names of the apps running now.
fn running_app_names() -> Vec<String> {
    NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter_map(|a| a.localizedName().map(|n| n.to_string()))
        .collect()
}

/// What a person would use to choose between several apps that fit one name: which are running and,
/// of the candidates that would be compared (the running ones, else all), when each was last used.
fn app_signals(name: &str, apps: &[InstalledApp]) -> (Vec<String>, HashMap<String, f64>) {
    let cands = tier_candidates(name, apps);
    if cands.len() < 2 {
        return (Vec::new(), HashMap::new());
    }
    let running = running_app_names();
    let live: Vec<&InstalledApp> = cands
        .iter()
        .copied()
        .filter(|a| running.iter().any(|r| r.eq_ignore_ascii_case(&a.name)))
        .collect();
    let tied = if live.is_empty() { cands } else { live };
    let last_used = tied
        .iter()
        .filter_map(|a| last_used_of(&a.path).map(|t| (a.path.clone(), t)))
        .collect();
    (running, last_used)
}

/// What decided which app `open` launches, as a code: `exact` (one candidate, named just as spoken), `tier`
/// (one candidate by a looser match), `running` (one running among several), `recent` (the most recently
/// used among them), `shortest` (the single shortest name), `none` (nothing fits, or the tie stays). The
/// order is `target::pick_among`'s. Codes only: no app name goes to the log.
fn pick_signal(
    name: &str,
    apps: &[InstalledApp],
    running: &[String],
    last_used: &HashMap<String, f64>,
) -> (&'static str, usize) {
    let cands = tier_candidates(name, apps);
    let n = cands.len();
    let signal = match cands.as_slice() {
        [] => "none",
        [only] if only.name.eq_ignore_ascii_case(name) => "exact",
        [_] => "tier",
        many => {
            let live: Vec<&InstalledApp> = many
                .iter()
                .copied()
                .filter(|a| running.iter().any(|r| r.eq_ignore_ascii_case(&a.name)))
                .collect();
            let pool = if live.is_empty() { many.to_vec() } else { live };
            let newest = pool
                .iter()
                .filter_map(|a| last_used.get(&a.path))
                .copied()
                .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.max(t))));
            let by_recency = newest
                .map(|t| {
                    pool.iter()
                        .filter(|a| last_used.get(&a.path) == Some(&t))
                        .count()
                })
                .unwrap_or(pool.len());
            if match_app(name, apps, running, last_used).is_none() {
                "none"
            } else if pool.len() == 1 && pool.len() < many.len() {
                "running"
            } else if newest.is_some() && by_recency == 1 {
                "recent"
            } else {
                "shortest"
            }
        }
    };
    (signal, n)
}

/// One log line per `open`: the deciding signal and how many apps were candidates.
fn log_pick(
    name: &str,
    apps: &[InstalledApp],
    running: &[String],
    last_used: &HashMap<String, f64>,
) {
    let (signal, n) = pick_signal(name, apps, running, last_used);
    crate::atlas::logfile::line(&format!("[atlas-launch] open pick {signal} candidates {n}"));
}

/// Whether the spoken `name` is one installed app, by the same choice `open_app` makes.
pub fn knows_app(name: &str) -> bool {
    let apps = installed_apps();
    let (running, last_used) = app_signals(name, &apps);
    match_app(name, &apps, &running, &last_used).is_some()
}

/// The app that `open_app` starts for `name`, a path too: where it is, and which one.
pub fn find_app(name: &str) -> Option<FoundApp> {
    let path = if name.starts_with('/') {
        name.to_string()
    } else {
        let apps = installed_apps();
        let (running, last_used) = app_signals(name, &apps);
        match_app(name, &apps, &running, &last_used)?.path.clone()
    };
    let bundle = NSBundle::bundleWithPath(&NSString::from_str(&path));
    let id = bundle.and_then(|b| b.bundleIdentifier());
    Some(FoundApp {
        path,
        bundle_id: id.map(|id| id.to_string()).unwrap_or_default(),
    })
}

/// The installed app `name` means clearly enough to open it before the sentence is over (`target::early_app`).
pub fn early_app(name: &str, article: bool) -> Option<String> {
    crate::atlas::target::early_app(name, article, &installed_apps()).map(str::to_string)
}

/// Every `*.app` directly inside the application folders, by display name (the bundle's file name),
/// then the apps Spotlight indexes elsewhere (`merge_apps`; the Spotlight list joins once its
/// background lookup has finished).
pub fn installed_apps() -> Vec<InstalledApp> {
    INDEX_STARTED.call_once(|| {
        std::thread::spawn(|| {
            let found = spotlight_apps();
            *INDEXED.lock().unwrap_or_else(|e| e.into_inner()) = found;
        });
    });
    let indexed = INDEXED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    merge_apps(scan_app_folders(), indexed)
}

/// Every `*.app` directly inside the application folders, in the order of `app_dirs`.
fn scan_app_folders() -> Vec<InstalledApp> {
    let mut apps = Vec::new();
    for dir in app_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut found: Vec<InstalledApp> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let path = e.path();
                let name = path
                    .file_name()?
                    .to_str()?
                    .strip_suffix(".app")?
                    .to_string();
                Some(InstalledApp {
                    name,
                    path: path.to_str()?.to_string(),
                })
            })
            .collect();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        apps.extend(found);
    }
    apps
}

/// `/usr/bin/open` through no shell, waited on for `OPEN_DEADLINE` at most, then killed and reaped:
/// `open` can hang on a broken Launch Services state. `-a <name>` is first resolved against the
/// installed apps (fuzzy on the display name, so "calculator" opens Calculator.app); a name that
/// matches nothing is handed to `open -a` as spoken, which does its own lookup.
pub fn open_app(argv: &[String]) -> Result<(), i32> {
    let argv = match argv {
        [flag, name] if flag == "-a" && !name.starts_with('/') => {
            let apps = installed_apps();
            let (running, last_used) = app_signals(name, &apps);
            log_pick(name, &apps, &running, &last_used);
            open_argv(name, &apps, &running, &last_used)
        }
        other => other.to_vec(),
    };
    run_bounded("/usr/bin/open", &argv)
}

/// The app in front now, Atlas itself too.
pub fn app_in_front() -> Option<AppRef> {
    let front = NSRunningApplication::runningApplicationWithProcessIdentifier(front_pid()?)?;
    Some(app_ref(&front))
}

/// The pid of the app in front when it is the one that opens `url`: no activation follows then. Told by the name
/// of the app's bundle, because Safari's has more than one path.
pub fn opener_in_front(url: &str) -> Option<i32> {
    let pid = front_pid()?;
    let front = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?.bundleURL()?;
    let url = NSURL::URLWithString(&NSString::from_str(url))?;
    let opener = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&url)?;
    (front.lastPathComponent()? == opener.lastPathComponent()?).then_some(pid)
}

/// `prog` through no shell, waited on for `OPEN_DEADLINE` at most, then killed and reaped.
fn run_bounded(prog: &str, argv: &[String]) -> Result<(), i32> {
    let mut child = Command::new(prog)
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| -1)?;
    let until = Instant::now() + OPEN_DEADLINE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(status.code().unwrap_or(-1)),
            Ok(None) if Instant::now() < until => std::thread::sleep(OPEN_POLL),
            // Deadline passed or the wait itself failed: do not leave it running.
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(-1);
            }
        }
    }
}

/// A picture of `rect` (global points; `None`: the whole screen) saved on the Desktop under the name
/// macOS gives its own screenshots, and put on the clipboard. `/usr/sbin/screencapture -x` (no
/// sound); its `-R` takes the same global top-left points. Returns the file.
pub fn screenshot(rect: Option<Rect>) -> Result<PathBuf, i32> {
    let home = std::env::var_os("HOME").ok_or(-1)?;
    let path = Path::new(&home)
        .join("Desktop")
        .join(format!("Screenshot {}.png", local_stamp()));
    let mut area = Vec::new();
    if let Some(r) = rect {
        area.push(format!(
            "-R{:.0},{:.0},{:.0},{:.0}",
            r.x,
            r.y,
            r.w.max(1.0),
            r.h.max(1.0)
        ));
    }
    let mut to_file = vec!["-x".to_string()];
    to_file.extend(area.iter().cloned());
    to_file.push(path.to_string_lossy().into_owned());
    run_bounded("/usr/sbin/screencapture", &to_file)?;
    let mut to_clipboard = vec!["-x".to_string(), "-c".to_string()];
    to_clipboard.extend(area);
    // The file is the deliverable; a clipboard that could not be set is not a failure.
    let _ = run_bounded("/usr/sbin/screencapture", &to_clipboard);
    if path.exists() {
        Ok(path)
    } else {
        Err(-1)
    }
}

/// "2000-01-31 at 19.04.31", the local time as macOS names screenshots.
fn local_stamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let t = now as libc::time_t;
    // SAFETY: `localtime_r` writes only into `tm`, which outlives the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return now.to_string();
    }
    format!(
        "{:04}-{:02}-{:02} at {:02}.{:02}.{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}
