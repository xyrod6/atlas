//! Stops a screenshot nobody asked for, and the same command again and again on an unchanged screen.

use crate::atlas::actuate::{anchor_matches, anchor_of};
use crate::atlas::capture::Shot;
use crate::atlas::model::{Node, NodeId, Rect, Snapshot};
use crate::atlas::refs::identity_of;
use crate::atlas::resolver::parse_follow_up;

use super::line::Cmd;

/// Matched anywhere in a word, so endings and languages without spaces work.
const SHOT_NAMES: [&str; 27] = [
    "screenshot",
    "screen shot",
    "screengrab",
    "screen grab",
    "screencap",
    "screen capture",
    "bildschirmfoto",
    "képernyőkép",
    "képernyőfotó",
    "kepernyokep",
    "capture décran",
    "capture decran",
    "captura de pantalla",
    "captura de tela",
    "captura de ecrã",
    "schermata",
    "schermafbeelding",
    "skärmbild",
    "skærmbillede",
    "skjermbilde",
    "zrzut ekranu",
    "snímek obrazovky",
    "скриншот",
    "снимок экрана",
    "スクリーンショット",
    "截图",
    "截圖",
];
const CAPTURE: [&str; 2] = ["captur", "cattur"];
const PICTURE: [&str; 11] = [
    "picture", "photo", "image", "snapshot", "shot", "foto", "bild", "kép", "képet", "imagen",
    "imagem",
];
const OF: [&str; 10] = [
    "of", "vom", "von", "des", "de", "del", "della", "da", "a", "az",
];
/// Word beginnings.
const SCREEN: [&str; 14] = [
    "screen",
    "window",
    "display",
    "desktop",
    "bildschirm",
    "fenster",
    "képernyő",
    "ablak",
    "écran",
    "lécran",
    "fenêtre",
    "pantalla",
    "schermo",
    "tela",
];
/// Says no to one, or is about an existing one.
const NO: [&str; 14] = [
    "not", "dont", "no", "never", "stop", "without", "kein", "keine", "keinen", "nicht", "ne",
    "nem", "pas", "sans",
];
const ABOUT: [&str; 12] = [
    "open", "delete", "remove", "trash", "rename", "move", "find", "close", "in", "from", "öffne",
    "lösche",
];
const BETWEEN: [&str; 14] = [
    "the", "a", "an", "my", "this", "that", "these", "those", "all", "last", "latest", "old",
    "das", "die",
];
const PLACE: [&str; 3] = ["folder", "folders", "files"];
/// Mark a short request that goes on from the one before.
const MORE: [&str; 10] = [
    "again", "same", "another", "more", "other", "too", "also", "nochmal", "auch", "megint",
];
/// A longer request stands on its own.
const MORE_WORDS: usize = 8;

/// In doubt no: a file nobody wanted is worse than a planner that is told why it got none.
pub fn wants_screenshot(msg: &str, memory: &[String]) -> bool {
    // What follows the arrow is what Atlas did.
    let user = |line: &String| line.split(" → ").next().unwrap_or(line).to_string();
    for said in std::iter::once(msg.to_string()).chain(memory.iter().rev().map(user)) {
        if clauses(&said).iter().any(|c| asks(c)) {
            return true;
        }
        if !goes_on(&said) {
            return false;
        }
    }
    false
}

fn goes_on(said: &str) -> bool {
    let clauses = clauses(said);
    let words: Vec<&str> = clauses.iter().flat_map(|c| c.split(' ')).collect();
    parse_follow_up(said).is_some()
        || (words.len() <= MORE_WORDS && words.iter().any(|w| MORE.contains(w)))
}

fn clauses(text: &str) -> Vec<String> {
    let plain = text.to_lowercase().replace(['\'', '’'], "");
    plain
        .split([',', '.', '!', '?', ';', ':', '\n'])
        .map(|c| {
            let words = c.split(|c: char| !c.is_alphanumeric());
            words
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn asks(clause: &str) -> bool {
    let named = SHOT_NAMES
        .iter()
        .flat_map(|name| clause.match_indices(name))
        .any(|(at, _)| {
            let after = clause[at..].split(' ').skip(1);
            let mut after = after.skip_while(|w| ["shot", "shots", "grab"].contains(w));
            made(&clause[..at]) && !after.next().is_some_and(|w| PLACE.contains(&w))
        });
    let words: Vec<&str> = clause.split(' ').collect();
    let screen = |from: usize| {
        let mut near = words.iter().skip(from).take(4);
        near.any(|w| SCREEN.iter().any(|s| w.starts_with(s)))
    };
    named
        || words.iter().enumerate().any(|(i, w)| {
            let verb = CAPTURE.iter().any(|c| w.starts_with(c)) && screen(i + 1);
            let of = words.get(i + 1).is_some_and(|w| OF.contains(w));
            let noun = PICTURE.contains(w) && of && screen(i + 2);
            (verb || noun) && made(&words[..i].join(" "))
        })
}

/// No "not" close by, and no "open the".
fn made(before: &str) -> bool {
    let mut back = before.split(' ').filter(|w| !w.is_empty()).rev();
    !back.clone().take(4).any(|w| NO.contains(&w))
        && !back
            .find(|w| !BETWEEN.contains(w))
            .is_some_and(|w| ABOUT.contains(&w))
}

/// The planner is told one round earlier; the same holds for `MAX_STILL_ROUNDS`.
pub const MAX_SAME_ROUNDS: u32 = 4;
/// Turns in a row, with any commands, that left the same picture.
pub const MAX_STILL_ROUNDS: u32 = 6;
/// ms; after such a wait an unchanged picture says nothing.
pub const LONG_WAIT_MS: u32 = 1_000;
/// Files differing by more than this, and by more than a tenth, are not alike without a look.
const FAR_BYTES: usize = 4096;
/// A blinking caret.
const CARET_PX: usize = 40;
/// Above JPEG noise.
const COLOUR_STEP: u8 = 40;

#[derive(Debug)]
pub struct Screen {
    snap: Snapshot,
    shot: Option<Shot>,
}

impl Screen {
    pub fn of(s: &Snapshot, shot: Option<&Shot>) -> Screen {
        Screen {
            snap: s.clone(),
            shot: shot.cloned(),
        }
    }

    /// The picture counts too: a game shows its moves only there.
    fn same(&self, other: &Screen) -> bool {
        self.snap.app.pid == other.snap.app.pid
            && self.snap.nodes == other.snap.nodes
            && match (&self.shot, &other.shot) {
                (Some(a), Some(b)) => same_picture(a, b),
                (a, b) => a.is_none() && b.is_none(),
            }
    }

    /// Of the elements on `now` that cannot be told from `id`, none may be as it was.
    fn set_anew(&self, id: NodeId, now: &Screen) -> bool {
        let state = |n: &Node| (n.value.clone(), n.selected);
        let was = state(&self.snap.nodes[id.0 as usize]);
        let anchor = anchor_of(&self.snap, id);
        let mut there = now
            .snap
            .nodes
            .iter()
            .filter(|n| {
                identity_of(&now.snap, n.id) == anchor.identity
                    && anchor_matches(&anchor, &anchor_of(&now.snap, n.id))
            })
            .peekable();
        there.peek().is_some() && there.all(|n| state(n) != was)
    }
}

fn far_apart(a: &Shot, b: &Shot) -> bool {
    let (a, b) = (a.to_compare().len(), b.to_compare().len());
    a.abs_diff(b) > FAR_BYTES.max(a / 10)
}

/// Only the app's window counts, not a clock or another app around it.
fn same_picture(a: &Shot, b: &Shot) -> bool {
    a.window == b.window && alike_in(a, b, a.window.unwrap_or(a.bounds()))
}

/// `area` in global points; what Atlas itself shows there does not count.
fn alike_in(a: &Shot, b: &Shot, area: Rect) -> bool {
    if a.bounds() != b.bounds() {
        return false;
    }
    if a.to_compare() == b.to_compare() {
        return true;
    }
    let read = |s: &Shot| image::load_from_memory(s.to_compare()).map(|i| i.to_rgb8());
    let (Ok(x), Ok(y)) = (read(a), read(b)) else {
        return false;
    };
    let (x0, y0) = a.to_pixel(area.x, area.y);
    let (x1, y1) = a.to_pixel(area.x + area.w, area.y + area.h);
    let inside = |px: u32, py: u32| {
        let (px, py) = (f64::from(px), f64::from(py));
        px >= x0 && px < x1 && py >= y0 && py < y1
    };
    let differ = x
        .enumerate_pixels()
        .zip(y.pixels())
        .filter(|((px, py, p), q)| {
            inside(*px, *py)
                && p.0
                    .iter()
                    .zip(q.0)
                    .any(|(m, n)| m.abs_diff(n) > COLOUR_STEP)
        });
    x.dimensions() == y.dimensions() && differ.take(CARET_PX + 1).count() <= CARET_PX
}

/// Refused commands are counted by the runtime, not here.
#[derive(Debug, Default)]
pub struct Rounds {
    /// Commands, aimed elements, screen, waited.
    last: Option<(Vec<Cmd>, Vec<NodeId>, Screen, bool)>,
    idle: Vec<(Vec<Cmd>, Screen, u32)>,
    /// The idle count for the turn before this one.
    pub times: u32,
    /// Turns in a row that left the picture of `began`. Elements do not count (titles and values change by
    /// themselves), except a new state of one aimed at, which may be scrolled out of view.
    pub still: u32,
    began: Option<Shot>,
}

impl Rounds {
    /// `waited`: it also waited for `LONG_WAIT_MS`.
    pub fn wrote(&mut self, cmds: Vec<Cmd>, aimed: Vec<NodeId>, screen: Screen, waited: bool) {
        if cmds.is_empty() || waited {
            (self.still, self.began) = (0, None);
        }
        self.last = (!cmds.is_empty()).then_some((cmds, aimed, screen, waited));
    }

    fn count_still(&mut self, aimed: &[NodeId], before: &Screen, now: &Screen) {
        let began = self.began.take().or_else(|| before.shot.clone());
        let stays = match (&began, &now.shot) {
            (Some(a), Some(b)) => !b.cropped && !far_apart(a, b) && alike_in(a, b, a.bounds()),
            _ => false,
        } && !aimed.iter().any(|id| before.set_anew(*id, now));
        if stays {
            (self.still, self.began) = (self.still + 1, began);
        } else {
            self.still = 0;
        }
    }

    /// A turn that is asked again looks twice: the second time counts nothing and tells the same.
    pub fn look(&mut self, now: Screen) -> Option<String> {
        let last = self.last.take();
        if let Some((_, aimed, before, false)) = &last {
            self.count_still(aimed, before, &now);
        }
        if let Some((cmds, _, before, _)) = last {
            self.times = 0;
            if before.same(&now) {
                let known = self
                    .idle
                    .iter_mut()
                    .find(|(c, s, _)| *c == cmds && s.same(&now));
                match known {
                    Some((_, _, n)) => {
                        *n += 1;
                        self.times = *n;
                    }
                    None => {
                        self.idle.push((cmds, now, 1));
                        self.times = 1;
                    }
                }
            }
        }
        let what = if self.times + 1 >= MAX_SAME_ROUNDS {
            format!(
                "you wrote the same {} times and the screen did not change: do not write it again",
                self.times
            )
        } else if self.still + 1 >= MAX_STILL_ROUNDS {
            format!(
                "your last {} turns did not change the picture: do not go on like this",
                self.still
            )
        } else {
            return None;
        };
        Some(format!(
            "{what}. If the request is complete write done; else do it another way, or fail \"reason\""
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Atlas's cursor and cards move by themselves.
    #[test]
    fn what_atlas_draws_itself_does_not_make_two_pictures_differ() {
        let picture = |at: usize| {
            let mut px = vec![255u8; 200 * 100 * 4];
            for y in 20..60 {
                px[(y * 200 + at) * 4..(y * 200 + at + 40) * 4].fill(0);
            }
            crate::atlas::capture::encode_bgra(&px, 200, 100, 800, 200, 100).unwrap()
        };
        let shot = |cursor: usize, app: usize| {
            let area = Rect {
                x: 0.0,
                y: 0.0,
                w: 200.0,
                h: 100.0,
            };
            Shot {
                jpeg: picture(cursor),
                bare: Some(picture(app)),
                px_w: 200,
                px_h: 100,
                scale: 1.0,
                ..Shot::without_picture(&area)
            }
        };
        let began = shot(10, 100);
        assert!(alike_in(&began, &shot(60, 100), began.bounds()));
        assert!(!alike_in(&began, &shot(10, 120), began.bounds()));
        let mut plain = shot(100, 100);
        plain.bare = None;
        assert!(alike_in(&began, &plain, began.bounds()));
        let mut large = shot(10, 100);
        large.jpeg.extend(vec![0; FAR_BYTES * 2]);
        assert!(!far_apart(&began, &large));
    }

    fn wants(msg: &str) -> bool {
        wants_screenshot(msg, &[])
    }

    #[test]
    fn a_request_for_a_picture_of_the_screen_is_known_in_other_languages_too() {
        for msg in [
            "take a screenshot of this window",
            "Screenshot",
            "screenshot the chess board, please",
            "screenshot Settings",
            "open Safari and take a screen-shot",
            "send me a screenshot of the error",
            "Capture the screen",
            "capture this window",
            "take a picture of the screen",
            "a photo of my whole screen, please",
            "don't click anything, take a screenshot",
            "Mach ein Bildschirmfoto",
            "mach ein Foto vom Bildschirm",
            "Készíts egy képernyőképet az ablakról",
            "képernyőkép",
            "kepernyokep",
            "fais une capture d’écran",
            "haz una captura de pantalla",
            "スクリーンショットを撮って",
            "截图",
        ] {
            assert!(wants(msg), "{msg}");
        }
    }

    #[test]
    fn a_request_that_only_mentions_one_or_none_is_not() {
        for msg in [
            "show me the list of moves in this game",
            "write down milk, eggs and a loaf of bread",
            "open the picture in a new window",
            "add a photo of the cake to the note",
            "do not take a screenshot",
            "stop taking screenshots",
            "Mach kein Bildschirmfoto",
            "open the last screenshot",
            "delete all screenshots",
            "what does it say in the screenshot",
            "open my screenshots folder",
            "",
        ] {
            assert!(!wants(msg), "{msg}");
        }
    }

    #[test]
    fn a_follow_up_goes_by_the_request_before_it() {
        let shot = "take a screenshot → Take a screenshot of the screen (done)".to_string();
        let note = "write milk → Type \"milk\" (done)".to_string();
        for msg in [
            "again",
            "one more, of the other window",
            "the same for Safari",
        ] {
            assert!(wants_screenshot(msg, std::slice::from_ref(&shot)), "{msg}");
            assert!(!wants_screenshot(msg, &[]), "{msg}");
            assert!(
                !wants_screenshot(msg, &[shot.clone(), note.clone()]),
                "{msg}"
            );
        }
        let more = "again → Take a screenshot of the screen (done)".to_string();
        assert!(wants_screenshot("again", &[shot.clone(), more]));
        assert!(!wants_screenshot("move the pawn to e4", &[shot]));
        let unasked = "open Chess → Take a screenshot of the screen (done)".to_string();
        assert!(!wants_screenshot("again", &[unasked]));
    }
}
