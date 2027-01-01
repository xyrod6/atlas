//! Which app Atlas acts on, and which app "open X" means.

use std::collections::{HashMap, HashSet};

use super::model::AppRef;
use super::walk::is_browser;

#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    pub pid: i32,
    pub layer: i32,
    pub width: f64,
    pub height: f64,
    pub alpha: f64,
}

/// Smaller than this (either side) is a helper sliver, not a window anyone works in.
const MIN_SIDE: f64 = 40.0;

fn is_ordinary_window(w: &WindowInfo) -> bool {
    w.pid > 0 && w.layer == 0 && w.alpha > 0.0 && w.width >= MIN_SIDE && w.height >= MIN_SIDE
}

/// `windows` is front to back.
pub fn pick_target_pid(windows: &[WindowInfo], own_pid: i32) -> Option<i32> {
    windows
        .iter()
        .find(|w| w.pid != own_pid && is_ordinary_window(w))
        .map(|w| w.pid)
}

/// Atlas's overlays are never ordinary windows, so they do not name Atlas as the target.
pub fn pick_target_pid_incl_own(windows: &[WindowInfo], _own_pid: i32) -> Option<i32> {
    windows
        .iter()
        .find(|w| is_ordinary_window(w))
        .map(|w| w.pid)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledApp {
    pub name: String,
    pub path: String,
}

type Name = (String, Vec<String>);

const MIN_PARTIAL: usize = 3;

fn words_of(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn query_words(query: &str) -> Vec<String> {
    let mut w = words_of(query);
    if w.last().is_some_and(|l| l == "app" || l == "application") && w.len() > 1 {
        w.pop();
    }
    if w.first().is_some_and(|f| f == "the") && w.len() > 1 {
        w.remove(0);
    }
    w
}

/// The whole name only: "message", "photo" and "book" are things on a screen, "Messages" is an app.
pub fn names_app(query: &str, name: &str) -> bool {
    let q = query_words(query).concat();
    !q.is_empty() && q == words_of(name.trim_end_matches(".app")).concat()
}

/// People leave these out: "Chrome", "Word".
const MAKERS: [&str; 4] = ["Google ", "Microsoft ", "Adobe ", "LibreOffice "];

pub fn names_app_or_short(query: &str, name: &str) -> bool {
    let short = MAKERS.iter().find_map(|m| name.strip_prefix(m));
    names_app(query, name) || short.is_some_and(|s| names_app(query, s))
}

/// For opening before the sentence is over. With an article only a whole name counts: "the word" is not Word.
pub fn early_app<'a>(query: &str, article: bool, apps: &'a [InstalledApp]) -> Option<&'a str> {
    let mut names = apps.iter().map(|a| a.name.as_str());
    if let Some(whole) = names.clone().find(|n| names_app(query, n)) {
        return Some(whole);
    }
    let first = names.find(|n| !article && names_app_or_short(query, n))?;
    names
        .all(|n| n == first || !names_app_or_short(query, n))
        .then_some(first)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// A running app, else the most recently used (`last_used` is keyed by path), else the single shortest name.
pub fn pick_among<'a>(
    cands: &[&'a InstalledApp],
    running: &[String],
    last_used: &HashMap<String, f64>,
) -> Option<&'a InstalledApp> {
    let live: Vec<&'a InstalledApp> = cands
        .iter()
        .copied()
        .filter(|a| running.iter().any(|r| r.eq_ignore_ascii_case(&a.name)))
        .collect();
    let pool = if live.is_empty() {
        cands.to_vec()
    } else {
        live
    };
    let newest = pool
        .iter()
        .filter_map(|a| last_used.get(&a.path))
        .copied()
        .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.max(t))));
    let pool: Vec<&'a InstalledApp> = match newest {
        Some(t) => pool
            .into_iter()
            .filter(|a| last_used.get(&a.path) == Some(&t))
            .collect(),
        None => pool,
    };
    let shortest = pool.iter().map(|a| a.name.chars().count()).min()?;
    let mut shortest = pool
        .into_iter()
        .filter(|a| a.name.chars().count() == shortest);
    let first = shortest.next()?;
    shortest.next().is_none().then_some(first)
}

pub fn match_app<'a>(
    query: &str,
    apps: &'a [InstalledApp],
    running: &[String],
    last_used: &HashMap<String, f64>,
) -> Option<&'a InstalledApp> {
    match tier_candidates(query, apps).as_slice() {
        [] => None,
        [only] => Some(*only),
        many => pick_among(many, running, last_used),
    }
}

/// The apps of the first match tier that finds anything; the first listed wins a name.
pub fn tier_candidates<'a>(query: &str, apps: &'a [InstalledApp]) -> Vec<&'a InstalledApp> {
    let q_words = query_words(query);
    let q = q_words.concat();
    if q.is_empty() {
        return Vec::new();
    }
    let names: Vec<Name> = apps
        .iter()
        .map(|a| {
            let w = words_of(a.name.trim_end_matches(".app"));
            (w.concat(), w)
        })
        .collect();
    let slip = match q.chars().count() {
        0..=4 => 0,
        5..=8 => 1,
        _ => 2,
    };
    let partial = q.chars().count() >= MIN_PARTIAL;
    let tiers: [&dyn Fn(&Name) -> bool; 4] = [
        &|(n, _)| *n == q,
        &|(n, _)| partial && n.starts_with(&q),
        &|(_, w)| {
            partial
                && (w.contains(&q)
                    || w.windows(q_words.len())
                        .any(|run| run == q_words.as_slice()))
        },
        &|(n, _)| slip > 0 && edit_distance(n, &q) <= slip,
    ];
    for fits in tiers {
        let hits: Vec<usize> = (0..apps.len()).filter(|&i| fits(&names[i])).collect();
        if hits.is_empty() {
            continue;
        }
        let mut distinct: Vec<&'a InstalledApp> = Vec::new();
        let mut seen: Vec<&str> = Vec::new();
        for &i in &hits {
            if !seen.contains(&names[i].0.as_str()) {
                seen.push(&names[i].0);
                distinct.push(&apps[i]);
            }
        }
        return distinct;
    }
    Vec::new()
}

/// Unix seconds of an `mdls -raw -name kMDItemLastUsedDate` date ("2000-01-31 18:30:12 +0000").
pub fn parse_mdls_date(s: &str) -> Option<f64> {
    let mut parts = s.split_whitespace();
    let (date, time, zone) = (parts.next()?, parts.next()?, parts.next()?);
    let mut d = date.split('-').map(|n| n.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let mut t = time.split(':').map(|n| n.parse::<i64>());
    let (h, mi, sec) = (t.next()?.ok()?, t.next()?.ok()?, t.next()?.ok()?);
    // The ranges also keep the arithmetic below far from overflow for any text.
    if !(0..=9999).contains(&y)
        || !(1..=12).contains(&m)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&h)
        || !(0..=59).contains(&mi)
        || !(0..=60).contains(&sec)
        || zone.len() != 5
    {
        return None;
    }
    let sign = match zone.as_bytes()[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let offset = sign
        * (zone.get(1..3)?.parse::<i64>().ok()? * 3600 + zone.get(3..5)?.parse::<i64>().ok()? * 60);
    // Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + h * 3600 + mi * 60 + sec - offset) as f64)
}

/// An app inside another `.app` (helpers, login items) is dropped, except in `Contents/Applications`
/// (Xcode's Instruments), which is a real app.
pub fn merge_apps(folders: Vec<InstalledApp>, indexed: Vec<InstalledApp>) -> Vec<InstalledApp> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for app in folders {
        if seen.insert(app.path.clone()) {
            out.push(app);
        }
    }
    for app in indexed {
        if !inside_another_bundle(&app.path) && seen.insert(app.path.clone()) {
            out.push(app);
        }
    }
    out
}

fn inside_another_bundle(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    parts
        .iter()
        .take(parts.len().saturating_sub(1))
        .enumerate()
        .any(|(i, p)| {
            p.ends_with(".app")
                && !(parts.get(i + 1) == Some(&"Contents")
                    && parts.get(i + 2) == Some(&"Applications"))
        })
}

/// An unknown name goes to `open -a` as spoken: it does its own lookup.
pub fn open_argv(
    name: &str,
    apps: &[InstalledApp],
    running: &[String],
    last_used: &HashMap<String, f64>,
) -> Vec<String> {
    let target = match_app(name, apps, running, last_used)
        .map_or_else(|| name.to_string(), |a| a.path.clone());
    vec!["-a".to_string(), target]
}

/// Not a page installed as an app of its own (`.app.`, `.WebApp.`): it shows only its own site.
pub fn takes_links(bundle_id: &str) -> bool {
    is_browser(bundle_id) && !bundle_id.contains(".app.") && !bundle_id.contains(".WebApp.")
}

/// With Atlas itself in front, the app the request aims at.
pub fn link_app<'a>(front: Option<&'a AppRef>, own_pid: i32, aimed: &'a str) -> Option<&'a str> {
    let front = front?;
    Some(if front.pid == own_pid {
        aimed
    } else {
        &front.bundle_id
    })
}

pub fn link_argv(url: &str, front_bundle: Option<&str>) -> Vec<String> {
    match front_bundle.filter(|b| takes_links(b)) {
        Some(b) => vec!["-b".to_string(), b.to_string(), url.to_string()],
        None => vec![url.to_string()],
    }
}
