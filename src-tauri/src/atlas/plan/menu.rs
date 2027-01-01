//! The commands of an app's menu bar, for the questions of a model that knows them (`commands`).
//! They are read through accessibility, no menu is opened, as the training script read them for the
//! training. `commands_tests.rs` is the spec.
//!
//! A read asks the app once for every menu and every entry (LibreOffice: about 780 times). Within a task the
//! entries are kept: then only the menus' lists and the entries with a shortcut are asked again (about 150), because
//! names ("Copy “a.txt”") and what is enabled change with every step. When a menu has other entries than before,
//! everything is read anew. An entry without a shortcut is kept as it was read then, and is not asked again.

use std::cmp::Reverse;

use crate::atlas::action::KeyCombo;
use crate::atlas::actuate::{key_code, title_matches};

/// An entry of a menu, its shortcut written as the question shows it ("cmd+shift+n").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub name: String,
    pub shortcut: String,
    pub enabled: bool,
    /// The title of the menu of the bar that it is in; "" for a key.
    pub menu: String,
    /// Of an entry without a shortcut, the titles that lead to it, from the bar; else empty.
    pub path: Vec<String>,
}

/// What reads the commands of the app with this pid; `true`: a new task, nothing of an earlier read counts.
/// `None`: the menu bar cannot be read, or not in time.
pub type MenuReader = Box<dyn FnMut(i32, bool) -> Option<Vec<Command>> + Send>;

/// An entry of the menu bar or of a menu.
pub struct Item<E> {
    pub title: String,
    /// The title is empty because it could not be read, not because there is none.
    pub unread: bool,
    pub enabled: bool,
    pub shortcut: String,
    /// The menus it opens.
    pub under: Vec<E>,
}

/// A menu bar; `None` is a read that failed.
pub trait MenuSource {
    type El;
    /// A read of the whole bar begins: its time runs from now.
    fn begin(&self);
    fn bar(&self, pid: i32) -> Option<Vec<Self::El>>;
    fn entries(&self, menu: &Self::El) -> Option<Vec<Self::El>>;
    fn item(&self, entry: &Self::El) -> Option<Item<Self::El>>;
    fn same(&self, a: &Self::El, b: &Self::El) -> bool;
}

/// Submenus further down than this are not looked into.
const DEPTH: usize = 2;

enum Kept<E> {
    Command,
    ByPath(Command),
    Submenus(Vec<Menu<E>>),
}

struct Menu<E> {
    el: E,
    /// The title of the menu of the bar that it is under.
    top: String,
    entries: Vec<E>,
    /// The entries that count, by their place.
    kept: Vec<(usize, Kept<E>)>,
}

/// The menu bar of the app that was read last.
pub struct Menus<S: MenuSource> {
    src: S,
    pid: i32,
    bar: Vec<S::El>,
    menus: Vec<Menu<S::El>>,
}

impl<S: MenuSource> Menus<S> {
    pub fn new(src: S) -> Menus<S> {
        Menus {
            src,
            pid: 0,
            bar: Vec::new(),
            menus: Vec::new(),
        }
    }

    /// The commands in the order of the menu bar, without the menus that are never offered: Apple's and the app's
    /// own (the first two), Window, Help and Services.
    pub fn commands(&mut self, pid: i32, fresh: bool) -> Option<Vec<Command>> {
        self.src.begin();
        let bar = self.src.bar(pid)?;
        let known = !fresh && pid == self.pid && all_same(&self.src, &self.bar, &bar);
        if known {
            let mut out = Vec::new();
            let mut menus = self.menus.iter();
            if menus.all(|m| again(&self.src, m, &mut out).is_some()) {
                return Some(out);
            }
        }
        (self.pid, self.menus) = (0, Vec::new());
        let (mut out, mut menus) = (Vec::new(), Vec::new());
        for top in bar.iter().skip(2) {
            let it = self.src.item(top)?;
            if ["Window", "Help"].contains(&it.title.as_str()) || is_services(&it.title) {
                continue;
            }
            let path = [it.title];
            for m in it.under {
                menus.push(read(&self.src, m, &path, &mut out)?);
            }
        }
        (self.pid, self.bar, self.menus) = (pid, bar, menus);
        Some(out)
    }
}

/// Most entries that are offered for one that is not there.
const CLOSEST: usize = 8;

/// Of a menu path that surely is not in the menu bar, what there is in its place, written as in a `menu` line: the
/// entries of its menu, or the menus, those first that share most words with it. `None`: it is there, or nobody can
/// tell. A menu without entries, or a submenu, may fill in only when it is opened.
pub fn not_in_menu<S: MenuSource>(src: &S, pid: i32, path: &[String]) -> Option<Vec<String>> {
    src.begin();
    let mut level = src.bar(pid)?;
    let mut menu = String::new();
    for wanted in path.iter().take(2) {
        let read = |e| src.item(e).filter(|i| !i.unread);
        let mut items = level.iter().map(read).collect::<Option<Vec<_>>>()?;
        items.retain(|i| !i.title.trim().is_empty());
        items.first()?;
        if let Some(found) = items.iter().find(|i| title_matches(&i.title, wanted)) {
            menu = format!("{:?} > ", found.title);
            level = Vec::new();
            for m in &found.under {
                level.extend(src.entries(m)?);
            }
            continue;
        }
        let wanted = wanted.to_lowercase();
        let asked = |w: &&str| wanted.split_whitespace().any(|a| a == *w);
        let same = |title: &str| {
            let title = title.to_lowercase();
            title.split_whitespace().filter(asked).count()
        };
        items.retain(|i| i.enabled);
        items.sort_by_key(|i| Reverse(same(&i.title)));
        let near = items.iter().take(CLOSEST);
        return Some(near.map(|i| format!("{menu}{:?}", i.title)).collect());
    }
    None
}

fn is_services(title: &str) -> bool {
    title.contains("Services")
}

fn all_same<S: MenuSource>(src: &S, a: &[S::El], b: &[S::El]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| src.same(a, b))
}

fn command<E>(it: Item<E>, top: &str) -> Command {
    Command {
        menu: top.to_string(),
        name: it.title,
        shortcut: it.shortcut,
        enabled: it.enabled,
        path: Vec::new(),
    }
}

fn read<S: MenuSource>(
    src: &S,
    el: S::El,
    path: &[String],
    out: &mut Vec<Command>,
) -> Option<Menu<S::El>> {
    let (top, depth) = (&path[0], path.len() - 1);
    let entries = src.entries(&el)?;
    let mut kept = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let it = src.item(e)?;
        if it.title.is_empty() {
            continue; // a separator
        }
        if !it.under.is_empty() && depth < DEPTH {
            if !is_services(&it.title) {
                let path = [path, &[it.title]].concat();
                let under = it.under.into_iter();
                let menus = under.map(|m| read(src, m, &path, out));
                kept.push((i, Kept::Submenus(menus.collect::<Option<_>>()?)));
            }
        } else if !it.shortcut.is_empty() {
            out.push(command(it, top));
            kept.push((i, Kept::Command));
        } else if it.under.is_empty() {
            let path = [path, std::slice::from_ref(&it.title)].concat();
            let c = Command {
                path,
                ..command(it, top)
            };
            out.push(c.clone());
            kept.push((i, Kept::ByPath(c)));
        }
    }
    Some(Menu {
        el,
        top: top.to_string(),
        entries,
        kept,
    })
}

/// The commands of a menu that was read before.
fn again<S: MenuSource>(src: &S, menu: &Menu<S::El>, out: &mut Vec<Command>) -> Option<()> {
    // Asking for the entries is also what makes the app say anew which of them are enabled.
    let now = src.entries(&menu.el)?;
    if !all_same(src, &menu.entries, &now) {
        return None;
    }
    for (i, kept) in &menu.kept {
        match kept {
            Kept::Command => out.push(command(src.item(&now[*i])?, &menu.top)),
            Kept::ByPath(c) => out.push(c.clone()),
            Kept::Submenus(menus) => {
                for m in menus {
                    again(src, m, out)?;
                }
            }
        }
    }
    Some(())
}

/// The shortcut of an entry as the training wrote it: ("S", 0, None) is "cmd+s". Of `mods` 1 is shift, 2 option,
/// 4 control and 8 "without command".
pub fn shortcut(char: &str, mods: i64, virtual_key: Option<i64>) -> String {
    let named = |c: char| {
        Some(match c {
            '\u{8}' | '\u{232b}' => "delete".to_string(),
            '\u{7f}' | '\u{f728}' => "forwarddelete".to_string(),
            '\r' | '\n' | '\u{3}' => "return".to_string(),
            '\t' => "tab".to_string(),
            '\u{1b}' => "escape".to_string(),
            ' ' => "space".to_string(),
            '\u{f700}' => "up".to_string(),
            '\u{f701}' => "down".to_string(),
            '\u{f702}' => "left".to_string(),
            '\u{f703}' => "right".to_string(),
            '\u{f704}'..='\u{f70f}' => format!("f{}", c as u32 - 0xf703),
            '+' => "plus".to_string(),
            '-' => "minus".to_string(),
            _ => return None,
        })
    };
    let blank = |c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c);
    let first = char.chars().next();
    let by_char = first.filter(|_| char.chars().count() == 1).and_then(named);
    let special = by_char.is_some() || first.is_none_or(|c| c < ' ');
    let key = virtual_key
        .filter(|_| special)
        .and_then(virtual_name)
        .map(str::to_string)
        .or(by_char)
        .unwrap_or_else(|| char.trim_matches(blank).to_lowercase());
    if key.is_empty() {
        return key;
    }
    let mods = [
        ("cmd+", mods & 8 == 0),
        ("shift+", mods & 1 != 0),
        ("alt+", mods & 2 != 0),
        ("ctrl+", mods & 4 != 0),
    ];
    let held: String = mods.iter().filter(|m| m.1).map(|m| m.0).collect();
    held + &key
}

fn virtual_name(code: i64) -> Option<&'static str> {
    Some(match code {
        36 | 76 => "return",
        48 => "tab",
        49 => "space",
        51 => "delete",
        53 => "escape",
        96 => "f5",
        97 => "f6",
        98 => "f7",
        99 => "f3",
        100 => "f8",
        101 => "f9",
        103 => "f11",
        109 => "f10",
        111 => "f12",
        115 => "home",
        116 => "pageup",
        117 => "forwarddelete",
        118 => "f4",
        119 => "end",
        120 => "f2",
        121 => "pagedown",
        122 => "f1",
        123 => "left",
        124 => "right",
        125 => "down",
        126 => "up",
        _ => return None,
    })
}

/// The keys of a shortcut; `None`: one of them has no key that Atlas knows.
pub fn combo(shortcut: &str) -> Option<KeyCombo> {
    let (mods, key) = shortcut.rsplit_once('+').unwrap_or(("", shortcut));
    key_code(key)?;
    let has = |m: &str| mods.split('+').any(|x| x == m);
    Some(KeyCombo {
        key: key.to_string(),
        cmd: has("cmd"),
        shift: has("shift"),
        opt: has("alt"),
        ctrl: has("ctrl"),
        ..KeyCombo::default()
    })
}
