//! A date or a time written at once ("2027-03-15", "14:30") into a field that is made of parts: a browser shows
//! `<input type="date">` as a small number field each for the month, the day and the year, in the order of the
//! person's region. Each part gets the keyboard by itself, is typed like a person would and is read back, so the order
//! only matters where a part says nothing about itself. At the end the whole field is read again, and what it shows is
//! told (`ActOs::tell_shown`): a field that is not filled as asked is never passed over in silence.

use super::type_field::{type_by_key, typed, KEY_GAP_MS};
use super::*;

/// What a part of a date holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Year,
    Month,
    Day,
    Week,
    Hour,
    Minute,
    Second,
    /// 0: before noon, 1: after it.
    HalfDay,
}

use Unit::{Day, HalfDay, Hour, Minute, Month, Second, Week, Year};

impl Unit {
    fn word(self) -> &'static str {
        match self {
            Year => "year",
            Month => "month",
            Day => "day",
            Week => "week",
            Hour => "hour",
            Minute => "minute",
            Second => "second",
            HalfDay => "am/pm",
        }
    }

    fn typed(self, value: u32) -> String {
        match self {
            Year => format!("{value:04}"),
            HalfDay => if value == 0 { "a" } else { "p" }.to_string(),
            _ => format!("{value:02}"),
        }
    }
}

/// One part of a field, as `ActOs::field_parts` read it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FieldPart {
    /// Its title and description.
    pub label: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub frame: Option<Rect>,
}

/// How long a part may take to show what was typed into it.
const SHOWS_WITHIN_MS: u64 = 300;
const BACKSPACE: u16 = 51;

/// A date, a month, a week, a time, or a date with a time, in the one form that means the same everywhere (ISO 8601).
/// Biggest unit first. `None`: it is something else.
pub fn date_of(text: &str) -> Option<Vec<(Unit, u32)>> {
    let text = text.trim();
    let (date, time) = match text.split_once(['T', ' ']) {
        Some((d, t)) => (Some(d), Some(t)),
        None if text.contains(':') => (None, Some(text)),
        None => (Some(text), None),
    };
    let number = |s: &str, len: usize, from: u32, to: u32| {
        let plain = s.len() == len && s.bytes().all(|b| b.is_ascii_digit());
        plain
            .then(|| s.parse().ok())?
            .filter(|n| (from..=to).contains(n))
    };
    let mut units = Vec::new();
    if let Some(date) = date {
        let parts: Vec<&str> = date.split('-').collect();
        units.push((Year, number(parts[0], 4, 1, 9999)?));
        match parts[1..] {
            [week] if time.is_none() && week.starts_with('W') => {
                units.push((Week, number(&week[1..], 2, 1, 53)?));
            }
            [month] if time.is_none() => units.push((Month, number(month, 2, 1, 12)?)),
            [month, day] => {
                units.push((Month, number(month, 2, 1, 12)?));
                units.push((Day, number(day, 2, 1, 31)?));
            }
            _ => return None,
        }
    }
    if let Some(time) = time {
        let parts: Vec<&str> = time.split(':').collect();
        let (hour, minute, second) = match parts[..] {
            [h, m] => (h, m, None),
            [h, m, s] => (h, m, Some(s)),
            _ => return None,
        };
        units.push((Hour, number(hour, 2, 0, 23)?));
        units.push((Minute, number(minute, 2, 0, 59)?));
        if let Some(s) = second {
            units.push((Second, number(s, 2, 0, 59)?));
        }
    }
    Some(units)
}

/// The order of day, month and year in a date pattern of Unicode ("M/d/y", "y. MM. dd.").
pub fn order_of(pattern: &str) -> [Unit; 3] {
    let at = |c: &[char]| pattern.find(c).unwrap_or(usize::MAX);
    let mut order = [
        (at(&['M', 'L']), Month),
        (at(&['d']), Day),
        (at(&['y', 'u']), Year),
    ];
    // Stable: what is not in the pattern stays in its place at the end.
    order.sort_by_key(|(at, _)| *at);
    order.map(|(_, unit)| unit)
}

/// Every unit in the order of the region. A week comes with its year as the month does.
fn all_in_order(date: [Unit; 3]) -> impl Iterator<Item = Unit> {
    let month = date.into_iter().flat_map(|u| match u {
        Month => vec![Month, Week],
        u => vec![u],
    });
    month.chain([Hour, Minute, Second])
}

/// The unit that the name of a part says, if it says just one.
fn by_name(part: &FieldPart) -> Option<Unit> {
    let label = part.label.to_lowercase();
    let mut units: Vec<Unit> = label
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|word| {
            Some(match word {
                "year" | "years" => Year,
                "month" | "months" => Month,
                "day" | "days" => Day,
                "week" | "weeks" => Week,
                "hour" | "hours" => Hour,
                "minute" | "minutes" => Minute,
                "second" | "seconds" => Second,
                "am" | "pm" | "ampm" => HalfDay,
                _ => return None,
            })
        })
        .collect();
    units.dedup();
    match units[..] {
        [one] => Some(one),
        _ => None,
    }
}

/// The unit that the numbers a part takes say. Two kinds of number look the same: of those the one that is `missing`.
fn by_range(part: &FieldPart, missing: impl Fn(Unit) -> bool) -> Option<Unit> {
    let first = |units: [Unit; 2]| units.into_iter().find(|u| missing(*u));
    let from = part.min.unwrap_or(0.0);
    match part.max? {
        m if m >= 1000.0 => Some(Year),
        m if (28.0..=31.0).contains(&m) => Some(Day),
        m if (52.0..=53.0).contains(&m) => Some(Week),
        59.0 => first([Minute, Second]),
        12.0 if from == 1.0 => first([Month, Hour]),
        11.0 | 12.0 | 23.0 | 24.0 => Some(Hour),
        1.0 => Some(HalfDay),
        _ => None,
    }
}

/// Which part holds what. By their names, then by the numbers they take; those that say nothing are taken in the order
/// of the region, and only when they are as many as what is still missing. With it: only the region tells the day from
/// the month. `None`: this is not the field for it.
fn assign(
    parts: &[FieldPart],
    wanted: &[(Unit, u32)],
    order: [Unit; 3],
) -> Option<(Vec<Option<Unit>>, bool)> {
    let mut known: Vec<Option<Unit>> = parts.iter().map(by_name).collect();
    for i in 0..parts.len() {
        if known[i].is_none() {
            known[i] = by_range(&parts[i], |u| !known.contains(&Some(u)));
        }
    }
    let twice = |u: &Option<Unit>| u.is_some() && known.iter().filter(|k| *k == u).count() > 1;
    if known.iter().any(twice) {
        known.fill(None);
    }
    let missing: Vec<Unit> = all_in_order(order)
        .filter(|u| wanted.iter().any(|(w, _)| w == u) && !known.contains(&Some(*u)))
        .collect();
    let silent: Vec<usize> = (0..known.len()).filter(|i| known[*i].is_none()).collect();
    let guessed = [Day, Month].iter().all(|u| missing.contains(u));
    if !missing.is_empty() {
        if missing.len() != silent.len() {
            return None;
        }
        for (i, unit) in silent.into_iter().zip(missing) {
            known[i] = Some(unit);
        }
    }
    Some((known, guessed))
}

/// The number that `text` shows, if it shows one.
fn number_in(text: &str) -> Option<u32> {
    let text = text.trim();
    if let Ok(n) = text.parse::<f64>() {
        return (n >= 0.0 && n.fract() == 0.0).then_some(n as u32);
    }
    match numbers_in(text)[..] {
        [one] => Some(one),
        _ => None,
    }
}

fn numbers_in(text: &str) -> Vec<u32> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse().ok())
        .collect()
}

/// A part that is to be filled.
struct Fill {
    part: usize,
    unit: Unit,
    value: u32,
}

impl Fill {
    /// It shows a placeholder ("dd", "--", "blank"). A month can be a name, and the halves of a day are words.
    fn is_empty(&self, reads: &[String]) -> bool {
        reads.iter().any(|r| {
            let r = r.trim();
            let digits = r.contains(|c: char| c.is_ascii_digit());
            let one_sign = r.chars().all(|c| r.starts_with(c));
            !digits && (one_sign || !matches!(self.unit, Month | HalfDay))
        })
    }

    fn is_right(&self, os: &dyn ActOs) -> bool {
        let reads = os.part_reads(self.part);
        if self.is_empty(&reads) {
            return false;
        }
        reads.iter().any(|r| match self.unit {
            HalfDay => {
                let half = r.trim().to_lowercase();
                half == ["am", "pm"][self.value as usize] || number_in(r) == Some(self.value)
            }
            _ => number_in(r) == Some(self.value),
        })
    }

    /// For the planner: what it shows. An empty part can also read as nothing or as 0.
    fn shows(&self, os: &dyn ActOs) -> String {
        let reads = os.part_reads(self.part);
        let now = match self.unit {
            _ if self.is_empty(&reads) => "empty".to_string(),
            _ if self.is_right(os) && self.unit != HalfDay => self.value.to_string(),
            HalfDay => reads.first().cloned().unwrap_or_default(),
            _ => reads
                .iter()
                .filter_map(|r| number_in(r))
                .find(|n| *n > 0)
                .map_or_else(|| "empty".to_string(), |n| n.to_string()),
        };
        format!("{} {now}", self.unit.word())
    }
}

/// The field that is being filled.
struct Field<'a> {
    os: &'a dyn ActOs,
    pid: i32,
    panel: bool,
    parts: Vec<FieldPart>,
    /// Something was typed or clicked.
    touched: bool,
}

impl Field<'_> {
    fn wait(&self, within: u64, done: impl Fn() -> bool) -> bool {
        let mut waited = 0;
        loop {
            if done() {
                return true;
            }
            if waited >= within {
                return false;
            }
            self.os.sleep_ms(FOCUS_POLL_MS);
            waited += FOCUS_POLL_MS;
        }
    }

    fn may_go_on(&self) -> Result<(), Delivery> {
        if self.os.secure_focus(self.pid) {
            return Err(Delivery::Refused(RefuseReason::SecureField));
        }
        self.os.may_continue().map_err(Delivery::Refused)
    }

    /// The part `i` has the keyboard: by accessibility, else by a click on its middle, which for a part of a date
    /// only puts the cursor there.
    fn take_keyboard(&mut self, i: usize) -> Result<bool, Delivery> {
        let os = self.os;
        if os.part_focused(i) {
            return Ok(true);
        }
        self.may_go_on()?;
        if os.part_focus(i) == 0 && self.wait(FOCUS_WAIT_MS, || os.part_focused(i)) {
            return Ok(true);
        }
        let Some(at) = self.parts[i].frame.as_ref().and_then(frame_center) else {
            return Ok(false);
        };
        if point_guard(os, self.pid, at).is_err() {
            return Ok(false);
        }
        os.may_continue().map_err(Delivery::Refused)?;
        let ptr = Ptr {
            os,
            pid: self.pid,
            flags: 0,
        };
        self.touched = true;
        let clicked = click_events(&ptr, at, MouseButton::Left, 1);
        ptr.restore();
        // A browser may name only the whole field as what has the keyboard.
        let there = || os.part_focused(i) || os.field_focused();
        Ok(clicked == Delivery::Sent && self.wait(FOCUS_WAIT_MS, there))
    }

    fn post(&mut self, kind: RawEvent) -> Result<(), Delivery> {
        let ev = SyntheticEvent::new(kind);
        post_typed(self.os, self.pid, self.panel, &ev)
            .map_err(|PostErr| not_performed(AxErr::ApiDisabled))?;
        self.touched = true;
        Ok(())
    }

    fn type_into(&mut self, i: usize, text: &str, clear: bool) -> Result<(), Delivery> {
        if clear {
            self.may_go_on()?;
            for down in [true, false] {
                let (code, flags) = (BACKSPACE, 0);
                self.post(RawEvent::Key { code, down, flags })?;
            }
            self.os.sleep_ms(KEY_GAP_MS);
        }
        for key in text.chars() {
            self.may_go_on()?;
            // A part that is full hands the keyboard on: the rest would go into the next one.
            if !(self.os.part_focused(i) || self.os.field_focused()) {
                return Ok(());
            }
            for down in [true, false] {
                let text = key.to_string();
                self.post(RawEvent::Unicode { text, down })?;
            }
            self.os.sleep_ms(KEY_GAP_MS);
        }
        Ok(())
    }

    fn fill(&mut self, f: &Fill) -> Result<bool, Delivery> {
        let os = self.os;
        let text = f.unit.typed(f.value);
        for again in [false, true] {
            // The digits of an earlier try may still wait in it for more.
            let clear = again || !self.touched && os.part_focused(f.part);
            if !self.take_keyboard(f.part)? {
                break;
            }
            self.type_into(f.part, &text, clear)?;
            if self.wait(SHOWS_WITHIN_MS, || f.is_right(os)) {
                return Ok(true);
            }
        }
        self.may_go_on()?;
        let set = os.part_set(f.part, &f.value.to_string()) == 0;
        self.touched |= set;
        Ok(set && self.wait(SHOWS_WITHIN_MS, || f.is_right(os)))
    }
}

/// Fills the field that the target is, or is a part of, with `wanted`. `None`: the target is no such field, and nothing
/// was done.
pub(super) fn fill_date(
    os: &dyn ActOs,
    a: &ResolvedAction,
    facts: &TargetFacts,
    wanted: &[(Unit, u32)],
) -> Option<Actuation> {
    let node = a.target?;
    let parts = os.field_parts(node);
    if parts.len() < 2 {
        return is_typed_value(&facts.role).then(|| fill_single(os, a, facts, wanted));
    }
    let order = os.date_order();
    let assigned = assign(&parts, wanted, order);
    crate::atlas::logfile::line(&format!(
        "[atlas-act] pid {} date field parts={} region={order:?} ranges={:?} units={assigned:?}",
        a.pid,
        parts.len(),
        parts.iter().map(|p| (p.min, p.max)).collect::<Vec<_>>(),
    ));
    let Some((units, guessed)) = assigned else {
        let not_it = || unsent(not_performed(AxErr::NotATextBox));
        return is_typed_value(&facts.role).then(not_it);
    };
    // The same number in both, or one that no month has, would show a mix-up.
    let of = |unit| wanted.iter().find(|(u, _)| *u == unit).map(|(_, v)| *v);
    let unsure = guessed && of(Day) != of(Month) && of(Day) <= Some(12);
    Some(fill_parts(os, a, parts, &units, wanted, unsure))
}

fn fill_parts(
    os: &dyn ActOs,
    a: &ResolvedAction,
    parts: Vec<FieldPart>,
    units: &[Option<Unit>],
    wanted: &[(Unit, u32)],
    unsure: bool,
) -> Actuation {
    let value_of = |unit| wanted.iter().find(|(u, _)| *u == unit).map(|(_, v)| *v);
    let hour_part = units.iter().position(|u| *u == Some(Hour));
    let halves = units.contains(&Some(HalfDay));
    let counts_to_12 = halves || hour_part.is_some_and(|i| parts[i].max == Some(12.0));
    let fills: Vec<Fill> = (units.iter().enumerate())
        .filter_map(|(part, unit)| {
            let unit = (*unit)?;
            let value = match unit {
                HalfDay => value_of(Hour)? / 12,
                Hour if counts_to_12 => (value_of(Hour)? + 11) % 12 + 1,
                _ => value_of(unit)?,
            };
            Some(Fill { part, unit, value })
        })
        .collect();
    if let Err(r) = (os.may_continue())
        .and_then(|()| guard(os, a.pid, Cover::NotApplicable))
        .and_then(|()| activate_if_behind(os, a.pid))
    {
        return unsent(Delivery::Refused(r));
    }
    let mut field = Field {
        os,
        pid: a.pid,
        panel: os.in_file_panel(a.pid),
        parts,
        touched: false,
    };
    let mut stopped = None;
    for f in &fills {
        // One that does not take its number does not keep the others from theirs.
        if let Err(d) = field.fill(f) {
            stopped = Some(d);
            break;
        }
    }
    let whole_is = || {
        let now = os.field_reads().iter().find_map(|r| date_of(r))?;
        Some(wanted.iter().all(|w| now.contains(w)))
    };
    let right = || match whole_is() {
        // It says its date itself: that counts, whichever part is which.
        Some(right) => right,
        None => fills.iter().all(|f| f.is_right(os)),
    };
    let right = stopped.is_none() && field.wait(SHOWS_WITHIN_MS, right);
    let shows: Vec<String> = fills.iter().map(|f| f.shows(os)).collect();
    os.tell_shown(&shows.join(", "));
    crate::atlas::logfile::line(&format!(
        "[atlas-act] pid {} date field right={right} parts_right={}/{} whole={:?}",
        a.pid,
        fills.iter().filter(|f| f.is_right(os)).count(),
        fills.len(),
        whole_is(),
    ));
    match stopped {
        _ if right && unsure && whole_is().is_none() => {
            typed(a, Delivery::Sent, VerifyOutcome::NoEvidence)
        }
        _ if right => typed(a, Delivery::Sent, VerifyOutcome::Verified),
        Some(d) if !field.touched => unsent(d),
        None if !field.touched => unsent(not_performed(AxErr::AttributeUnsupported)),
        _ => unsent(Delivery::SentUncertain),
    }
}

/// A field that shows no parts: the digits go into it one after the other, in the order of the region.
fn fill_single(
    os: &dyn ActOs,
    a: &ResolvedAction,
    facts: &TargetFacts,
    wanted: &[(Unit, u32)],
) -> Actuation {
    let in_order: Vec<(Unit, u32)> = all_in_order(os.date_order())
        .filter_map(|u| wanted.iter().copied().find(|(w, _)| *w == u))
        .collect();
    let ctx = TypeCtx::of(facts);
    let Some(node) = a.target else {
        return unsent(not_performed(AxErr::InvalidUIElement));
    };
    for (i, (unit, value)) in in_order.iter().enumerate() {
        let text = unit.typed(*value);
        let r = type_by_key(os, a, &ctx, &text);
        if r.delivery != Delivery::Sent {
            return if i == 0 {
                r
            } else {
                unsent(Delivery::SentUncertain)
            };
        }
        // A year could go on after four digits, so it does not hand the keyboard on by itself.
        if *unit == Year && i + 1 < in_order.len() {
            let right = KeyCombo {
                key: "right".to_string(),
                ..KeyCombo::default()
            };
            let sent = os.may_continue().is_ok()
                && post_key(os, a.pid, os.in_file_panel(a.pid), &right) == Delivery::Sent;
            if !sent {
                return unsent(Delivery::SentUncertain);
            }
        }
    }
    let typed_numbers: Vec<u32> = in_order.iter().map(|(_, v)| *v).collect();
    let is_it = |now: &str| match date_of(now) {
        Some(date) => wanted.iter().all(|w| date.contains(w)),
        None => numbers_in(now) == typed_numbers,
    };
    let mut waited = 0;
    loop {
        let now = os.read_value(node).unwrap_or_default();
        if is_it(&now) {
            os.tell_shown(&now);
            return typed(a, Delivery::Sent, VerifyOutcome::Verified);
        }
        if waited >= SHOWS_WITHIN_MS {
            let shows = if now.is_empty() {
                "nothing that can be read"
            } else {
                &now
            };
            os.tell_shown(shows);
            return unsent(Delivery::SentUncertain);
        }
        os.sleep_ms(FOCUS_POLL_MS);
        waited += FOCUS_POLL_MS;
    }
}
