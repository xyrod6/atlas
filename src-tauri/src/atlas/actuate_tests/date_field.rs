// A date or a time written at once into a field of a page that is made of parts (`actuate/date_field.rs`). The field
// here behaves as a browser's does: each part takes a few digits, and a full one hands the keyboard to the next.

use proptest::prelude::*;

use super::*;
use crate::atlas::actuate::{date_of, order_of};
use Unit::{Day, HalfDay, Hour, Minute, Month, Second, Week, Year};

const MDY: [Unit; 3] = [Month, Day, Year];
const DMY: [Unit; 3] = [Day, Month, Year];
const YMD: [Unit; 3] = [Year, Month, Day];

struct Part {
    unit: Unit,
    shows: Option<u32>,
}

pub(super) struct FakeDate {
    parts: Vec<Part>,
    pub(super) region: [Unit; 3],
    pub(super) focus: Option<usize>,
    typed: String,
    /// What a part says of itself.
    says: Says,
    /// `AXFocused` of a part works; a click on it does.
    focusable: bool,
    clickable: bool,
    /// The app names the part with the keyboard, not only the whole field.
    pub(super) names_part: bool,
    settable: bool,
    /// So many keys are lost.
    loses: usize,
    /// What the number beside an empty part is.
    empty: &'static str,
    /// This part takes no keys at all.
    dead: Option<Unit>,
    /// What the field as a whole says it holds.
    pub(super) whole: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Says {
    Name,
    Range,
    Nothing,
}

impl FakeDate {
    fn new(region: [Unit; 3], units: &[Unit], says: Says) -> FakeDate {
        let part = |unit: &Unit| Part {
            unit: *unit,
            shows: None,
        };
        FakeDate {
            parts: units.iter().map(part).collect(),
            region,
            focus: None,
            typed: String::new(),
            says,
            focusable: true,
            clickable: true,
            names_part: true,
            settable: false,
            loses: 0,
            empty: "0",
            dead: None,
            whole: None,
        }
    }

    fn range(unit: Unit) -> (u32, u32) {
        match unit {
            Year => (1, 275_760),
            Month => (1, 12),
            Day => (1, 31),
            Week => (1, 53),
            Hour => (0, 23),
            Minute | Second => (0, 59),
            HalfDay => (0, 1),
        }
    }

    fn holds(&self, unit: Unit) -> Option<u32> {
        self.parts.iter().find(|p| p.unit == unit)?.shows
    }

    pub(super) fn fields(&self) -> Vec<FieldPart> {
        let field = |(i, p): (usize, &Part)| {
            let (min, max) = Self::range(p.unit);
            let ranged = self.says == Says::Range;
            let name = match p.unit {
                HalfDay => "AM/PM".to_string(),
                u => format!("{u:?}"),
            };
            FieldPart {
                label: if self.says == Says::Name {
                    name
                } else {
                    String::new()
                },
                min: ranged.then_some(f64::from(min)),
                max: ranged.then_some(f64::from(max)),
                frame: Some(frame(100.0 + 30.0 * i as f64, 50.0, 20.0, 20.0)),
            }
        };
        self.parts.iter().enumerate().map(field).collect()
    }

    fn goes_to(&mut self, part: usize) {
        self.focus = Some(part);
        self.typed.clear();
    }

    pub(super) fn focus_part(&mut self, part: usize) -> i32 {
        if self.focusable {
            self.goes_to(part);
            return 0;
        }
        -25205
    }

    pub(super) fn set(&mut self, part: usize, value: &str) -> i32 {
        if !self.settable {
            return -25205;
        }
        self.parts[part].shows = value.parse().ok();
        0
    }

    pub(super) fn reads(&self, part: usize) -> Vec<String> {
        let p = &self.parts[part];
        let Some(n) = p.shows else {
            // As a browser shows it, and the number beside it.
            return vec!["--".into(), self.empty.into()];
        };
        match p.unit {
            HalfDay => vec![["AM", "PM"][n as usize].into(), n.to_string()],
            _ => vec![format!("{n:02}"), n.to_string()],
        }
    }

    pub(super) fn take(&mut self, e: &RawEvent) {
        match e {
            RawEvent::Mouse {
                kind: MouseKind::Down,
                x,
                ..
            } if self.clickable => {
                let part = ((x - 100.0) / 30.0) as usize;
                self.goes_to(part);
            }
            RawEvent::Key {
                code: 51,
                down: true,
                ..
            } => {
                if let Some(i) = self.focus {
                    self.goes_to(i);
                    self.parts[i].shows = None;
                }
            }
            RawEvent::Unicode { text, down: true } => self.key(text),
            _ => {}
        }
    }

    fn key(&mut self, key: &str) {
        let Some(i) = self.focus else { return };
        if self.loses > 0 {
            self.loses -= 1;
            return;
        }
        let unit = self.parts[i].unit;
        if self.dead == Some(unit) {
            return;
        }
        if unit == HalfDay {
            self.parts[i].shows = Some(u32::from(key == "p"));
            return;
        }
        if !key.bytes().all(|b| b.is_ascii_digit()) {
            return;
        }
        let (min, max) = Self::range(unit);
        // In a field with AM and PM the hours go to 12.
        let max = if unit == Hour && self.parts.iter().any(|p| p.unit == HalfDay) {
            12
        } else {
            max
        };
        self.typed.push_str(key);
        let n: u32 = self.typed.parse().unwrap();
        self.parts[i].shows = (n >= min).then_some(n.min(max));
        let full = self.typed.len() >= max.to_string().len() || n * 10 > max;
        if full && i + 1 < self.parts.len() {
            self.goes_to(i + 1);
        }
    }
}

/// A page with that field; the element that is asked for has the role `role`.
fn page(role: &str, date: FakeDate) -> FakeOs {
    let os = FakeOs::new(live(text_facts(role, &[], false, None)));
    os.app_focus.set(AppFocus::Other);
    *os.date.borrow_mut() = Some(date);
    os
}

fn fill(os: &FakeOs, text: &str) -> Actuation {
    actuate(os, &ra(Action::TypeText(text.into()), Some(2)), None)
}

fn holds(os: &FakeOs, units: &[Unit]) -> Vec<Option<u32>> {
    let date = os.date.borrow();
    let date = date.as_ref().unwrap();
    units.iter().map(|u| date.holds(*u)).collect()
}

fn shown(os: &FakeOs) -> String {
    os.shown.borrow().clone().unwrap_or_default()
}

const VERIFIED: (Delivery, VerifyOutcome) = (Delivery::Sent, VerifyOutcome::Verified);

#[test]
fn one_line_fills_a_date_in_every_region_from_the_field_or_any_part_of_it() {
    for region in [MDY, DMY, YMD] {
        for says in [Says::Name, Says::Range, Says::Nothing] {
            for role in ["AXIncrementor", "AXDateTimeArea", "AXDateField", "AXGroup"] {
                for action in [Action::TypeText, Action::ReplaceText, Action::SetValue] {
                    let os = page(role, FakeDate::new(region, &region, says));
                    let r = actuate(&os, &ra(action("2027-03-15".into()), Some(2)), None);
                    let what = format!("{region:?} {says:?} {role}");
                    assert_eq!((r.delivery, r.verify), VERIFIED, "{what}");
                    let now = holds(&os, &YMD);
                    assert_eq!(now, [Some(2027), Some(3), Some(15)], "{what}");
                    assert!(mouse_events(&os).is_empty(), "{what}: no click needed");
                    for part in ["year 2027", "month 3", "day 15"] {
                        assert!(shown(&os).contains(part), "{what}: {}", shown(&os));
                    }
                }
            }
        }
    }
}

#[test]
fn a_month_a_week_a_time_and_a_date_with_a_time_are_filled_too() {
    let all = [Day, Month, Year, Hour, Minute];
    let cases: [(&[Unit], &str, &[u32]); 5] = [
        (&[Month, Year], "2027-03", &[3, 2027]),
        (&[Week, Year], "2027-W09", &[9, 2027]),
        (&[Hour, Minute], "14:05", &[14, 5]),
        (&[Hour, Minute, Second], "07:00:30", &[7, 0, 30]),
        (&all, "2027-03-15T14:30", &[15, 3, 2027, 14, 30]),
    ];
    for (units, text, want) in cases {
        for says in [Says::Name, Says::Range, Says::Nothing] {
            let os = page("AXGroup", FakeDate::new(DMY, units, says));
            let r = fill(&os, text);
            assert_eq!((r.delivery, r.verify), VERIFIED, "{text} {says:?}");
            let want: Vec<_> = want.iter().copied().map(Some).collect();
            assert_eq!(holds(&os, units), want, "{text} {says:?}");
        }
    }
}

#[test]
fn a_clock_of_twelve_hours_gets_its_half_of_the_day() {
    let units = [Hour, Minute, HalfDay];
    for (text, want) in [
        ("00:10", [12, 10, 0]),
        ("09:05", [9, 5, 0]),
        ("12:00", [12, 0, 1]),
        ("14:30", [2, 30, 1]),
    ] {
        let os = page("AXIncrementor", FakeDate::new(MDY, &units, Says::Name));
        let r = fill(&os, text);
        assert_eq!((r.delivery, r.verify), VERIFIED, "{text}");
        assert_eq!(holds(&os, &units), want.map(Some), "{text}");
    }
}

#[test]
fn a_part_that_does_not_take_the_keyboard_by_accessibility_is_clicked() {
    for names_part in [true, false] {
        let mut date = FakeDate::new(DMY, &DMY, Says::Name);
        (date.focusable, date.names_part) = (false, names_part);
        let os = page("AXIncrementor", date);
        let r = fill(&os, "2027-03-15");
        assert_eq!((r.delivery, r.verify), VERIFIED, "{names_part}");
        assert_eq!(holds(&os, &YMD), [Some(2027), Some(3), Some(15)]);
        assert!(!mouse_events(&os).is_empty());
    }
}

#[test]
fn a_digit_that_was_lost_is_typed_again_and_what_waits_from_before_is_cleared() {
    let mut date = FakeDate::new(MDY, &MDY, Says::Range);
    date.loses = 1;
    // The cursor is in the month, where a 1 was typed already.
    date.goes_to(0);
    date.typed = "1".into();
    date.parts[0].shows = Some(1);
    let os = page("AXIncrementor", date);
    let r = fill(&os, "2027-03-15");
    assert_eq!((r.delivery, r.verify), VERIFIED);
    assert_eq!(holds(&os, &MDY), [Some(3), Some(15), Some(2027)]);
}

#[test]
fn a_part_that_takes_no_keys_is_set_by_accessibility() {
    let mut date = FakeDate::new(MDY, &MDY, Says::Range);
    (date.dead, date.settable) = (Some(Day), true);
    let os = page("AXIncrementor", date);
    let r = fill(&os, "2027-03-15");
    assert_eq!((r.delivery, r.verify), VERIFIED);
    assert_eq!(holds(&os, &MDY), [Some(3), Some(15), Some(2027)]);
}

#[test]
fn a_field_that_is_filled_in_part_is_never_called_done_and_says_what_it_shows() {
    let mut date = FakeDate::new(MDY, &MDY, Says::Range);
    date.dead = Some(Day);
    let os = page("AXIncrementor", date);
    let r = fill(&os, "2027-03-15");
    assert_eq!(r.delivery, Delivery::SentUncertain);
    assert_eq!(shown(&os), "month 3, day empty, year 2027");
    // Nothing at all could be done: nothing was sent, and that is what it says.
    let mut date = FakeDate::new(MDY, &MDY, Says::Range);
    (date.focusable, date.clickable) = (false, false);
    let mut os = page("AXIncrementor", date);
    os.at_point = Some(TARGET_PID + 1);
    let r = fill(&os, "2027-03-15");
    let none = Delivery::NotPerformed(AxErr::AttributeUnsupported);
    assert_eq!(r.delivery, none);
    assert_eq!(shown(&os), "month empty, day empty, year empty");
    assert!(os.posted().is_empty());
}

#[test]
fn an_empty_part_is_not_filled_whatever_number_stands_beside_it() {
    let mut date = FakeDate::new(MDY, &MDY, Says::Range);
    (date.dead, date.empty) = (Some(Day), "1");
    let os = page("AXIncrementor", date);
    let r = fill(&os, "2027-01-01");
    assert_eq!(r.delivery, Delivery::SentUncertain);
    assert_eq!(shown(&os), "month 1, day empty, year 2027");
}

#[test]
fn a_day_that_could_be_the_month_is_not_called_sure_when_only_the_region_tells_them_apart() {
    for (text, sure) in [
        ("2027-03-04", false),
        ("2027-04-04", true),
        ("2027-03-15", true),
    ] {
        let os = page("AXGroup", FakeDate::new(DMY, &DMY, Says::Nothing));
        let r = fill(&os, text);
        assert_eq!(r.delivery, Delivery::Sent, "{text}");
        assert_eq!(r.verify == VerifyOutcome::Verified, sure, "{text}");
    }
}

#[test]
fn the_date_that_the_field_says_itself_counts_more_than_its_parts() {
    // Day and month look alike, and nothing says which is which.
    for (whole, right) in [("2027-03-04", true), ("2027-04-03", false)] {
        let mut date = FakeDate::new(DMY, &DMY, Says::Nothing);
        date.whole = Some(whole.into());
        let os = page("AXDateTimeArea", date);
        let r = fill(&os, "2027-03-04");
        assert_eq!(r.verify == VerifyOutcome::Verified, right, "{whole}");
        assert_eq!(r.delivery == Delivery::Sent, right, "{whole}");
    }
}

#[test]
fn a_stop_ends_it_between_two_digits_and_says_how_far_it_came() {
    let os = page("AXIncrementor", FakeDate::new(MDY, &MDY, Says::Range));
    os.kill_after_events.set(Some(4));
    let r = fill(&os, "2027-03-15");
    assert_eq!(r.delivery, Delivery::SentUncertain);
    assert_eq!(os.typed_downs(), ["0", "3"]);
    assert_eq!(shown(&os), "month 3, day empty, year empty");
    let mut os = page("AXIncrementor", FakeDate::new(MDY, &MDY, Says::Range));
    os.secure_focus = true;
    let r = fill(&os, "2027-03-15");
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(os.posted().is_empty());
}

#[test]
fn two_numbers_of_a_form_are_no_date_and_get_nothing() {
    let units = [Minute, Second];
    let os = page("AXIncrementor", FakeDate::new(MDY, &units, Says::Name));
    let r = fill(&os, "2027-03-15");
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::NotATextBox));
    assert!(os.posted().is_empty());
}

#[test]
fn a_field_without_parts_gets_the_digits_in_the_order_of_the_region() {
    for (region, shows, digits) in [
        (MDY, "03/15/2027", "03152027"),
        (DMY, "15/03/2027", "15032027"),
        (YMD, "2027-03-15", "20270315"),
    ] {
        for (shows, right) in [(shows, true), ("03/15/0002", false)] {
            let os = focus_taking_element_os("AXIncrementor", &["increment"], true, None);
            os.focused_takes_text.set(true);
            let mut date = FakeDate::new(region, &[Day], Says::Nothing);
            // Its one part takes what is typed, and the page shows it as a date.
            date.focus = None;
            *os.date.borrow_mut() = Some(date);
            *os.value.borrow_mut() = Some(shows.into());
            let r = fill(&os, "2027-03-15");
            assert_eq!(os.typed_downs().concat(), digits);
            assert_eq!(r.verify == VerifyOutcome::Verified, right, "{shows}");
            assert_eq!(shown(&os), shows);
        }
    }
}

#[test]
fn a_date_in_a_text_box_is_text() {
    let os = focus_taking_element_os("AXTextField", &[], true, Some(false));
    let r = fill(&os, "2027-03-15");
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(os.typed_downs(), ["2027-03-15"]);
}

#[test]
fn a_number_that_is_not_the_typed_one_is_no_evidence() {
    let os = focus_taking_element_os("AXIncrementor", &["increment"], true, None);
    os.focused_takes_text.set(true);
    assert_eq!(fill(&os, "12").verify, VerifyOutcome::Verified);
    let mut os = focus_taking_element_os("AXIncrementor", &["increment"], true, None);
    os.focused_takes_text.set(true);
    *os.value.borrow_mut() = Some("7".into());
    os.echo = Echo::Never;
    assert_eq!(fill(&os, "12").verify, VerifyOutcome::NoEvidence);
    assert_eq!(shown(&os), "7");
}

#[test]
fn the_order_comes_from_the_pattern_of_the_region() {
    for (pattern, order) in [
        ("M/d/y", MDY),
        ("dd/MM/y", DMY),
        ("d. M. y", DMY),
        ("y. MM. dd.", YMD),
        ("y/M/d", YMD),
    ] {
        assert_eq!(order_of(pattern), order, "{pattern}");
    }
}

#[test]
fn only_the_iso_form_is_a_date() {
    for no in [
        "",
        "04122027",
        "2027",
        "15/03/2027",
        "2027-3-15",
        "2027-13-01",
        "2027-00-10",
        "2027-03-32",
        "25:00",
        "12:60",
        "1:30",
        "2027-03T10:00",
        "2027-W54",
        "+027-03-15",
        "2027-03-15 at 5",
        "12:30:00:00",
        "ünf-03-15",
    ] {
        assert_eq!(date_of(no), None, "{no:?}");
    }
    let want = vec![(Year, 2027), (Month, 3), (Day, 15), (Hour, 8), (Minute, 0)];
    assert_eq!(date_of(" 2027-03-15 08:00 "), Some(want));
}

proptest! {
    #[test]
    fn reading_a_date_never_panics(text in "\\PC{0,20}") {
        let _ = date_of(&text);
    }

    /// Whatever the region, what the parts say and which keys are lost: either all of it is there and it says so, or
    /// it does not call it done.
    #[test]
    fn a_date_is_right_or_not_called_done(
        (y, m, d) in (1u32..=9999, 1u32..=12, 1u32..=31),
        region in prop::sample::select(vec![MDY, DMY, YMD]),
        says in prop::sample::select(vec![Says::Name, Says::Range, Says::Nothing]),
        loses in 0usize..12,
        dead in prop::option::of(prop::sample::select(vec![Month, Day, Year])),
        (focusable, settable) in any::<(bool, bool)>(),
    ) {
        let mut date = FakeDate::new(region, &region, says);
        (date.loses, date.dead) = (loses, dead);
        (date.focusable, date.settable) = (focusable, settable);
        let os = page("AXIncrementor", date);
        let r = fill(&os, &format!("{y:04}-{m:02}-{d:02}"));
        let there = holds(&os, &YMD) == [Some(y), Some(m), Some(d)];
        let sure = there && (says != Says::Nothing || d > 12 || d == m);
        prop_assert_eq!(r.verify == VerifyOutcome::Verified, sure);
        prop_assert_eq!(r.delivery == Delivery::Sent, there);
        if loses == 0 && dead.is_none() {
            prop_assert!(there);
        }
    }
}
