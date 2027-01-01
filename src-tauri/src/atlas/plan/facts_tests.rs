use proptest::prelude::*;

use super::*;
use crate::atlas::serialize::est_tokens;

fn after(said: &[&str]) -> (Facts, Vec<String>) {
    let mut facts = Facts::default();
    let told = said.iter().filter_map(|f| facts.add(f)).collect();
    (facts, told)
}

#[test]
fn a_whole_letter_is_kept_to_the_last_word() {
    let letter = format!(
        "Letter: berth 14; {}mail harbour@example.com",
        "cabin 7, two nights; ".repeat(50)
    );
    let (facts, told) = after(&["Name: Emma", &letter, "Name of the ship: Aurora"]);
    assert_eq!(
        facts.all(),
        ["Name: Emma", &letter, "Name of the ship: Aurora"]
    );
    assert!(told.is_empty(), "{told:?}");
    assert!(section(facts.all()).contains(&letter));
}

#[test]
fn a_fact_that_is_too_long_is_cut_where_it_can_be_seen_and_the_planner_is_told() {
    let (facts, told) = after(&[&"\u{e1}rv\u{ed}z".repeat(500)]);
    let fact = &facts.all()[0];
    assert!(
        fact.ends_with('\u{2026}') && fact.len() <= FACT_BYTES,
        "{fact}"
    );
    assert!(told[0].contains("was cut"), "{told:?}");
}

#[test]
fn a_fact_that_begins_like_an_older_one_takes_its_place() {
    let (facts, told) = after(&["Counter: 29", "Berth: 14", "counter: 5"]);
    assert_eq!(facts.all(), ["Berth: 14", "counter: 5"]);
    assert!(told[0].contains("Counter: 29"), "{told:?}");
    // It says all of the older one and more.
    let (facts, told) = after(&["the code is 77", "the code is 77 for the gate"]);
    assert_eq!(facts.all(), ["the code is 77 for the gate"]);
    assert!(told.is_empty(), "{told:?}");
    for others in [
        ["room 1", "room 12"],
        ["see https://example.com/a", "see https://example.com/b"],
        ["Emma is 7", "Emma is in Brest"],
    ] {
        assert_eq!(after(&others).0.all(), others);
    }
    // Said twice, or nothing at all.
    assert_eq!(after(&["a", "a", "", " "]).0.all(), ["a"]);
}

#[test]
fn where_there_is_no_room_the_oldest_go_and_the_planner_is_told() {
    let many: Vec<String> = (1..=42).map(|i| format!("row {i}: {i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let (facts, told) = after(&many);
    assert_eq!(
        (facts.all().len(), facts.all()[0].as_str()),
        (40, "row 3: 3")
    );
    assert!(told[0].contains("\"row 1: 1\""), "{told:?}");
    let long = |c: &str| c.repeat(1_900);
    let (facts, told) = after(&[&long("a"), &long("b"), &long("c")]);
    assert_eq!(facts.all(), [long("b"), long("c")]);
    assert!(told.len() == 1 && told[0].len() < 320, "{told:?}");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// What is kept is what the planner sees.
    #[test]
    fn every_fact_that_is_kept_is_shown_as_it_is(said in prop::collection::vec("(\\PC|[\n\t\u{1}\u{2028}]){0,900}", 0..50)) {
        let said: Vec<&str> = said.iter().map(String::as_str).collect();
        let (facts, _) = after(&said);
        let shown = section(facts.all());
        prop_assert!(est_tokens(&shown) <= REMEMBERED_TOKENS);
        let lines: Vec<&str> = shown.lines().skip(1).collect();
        prop_assert_eq!(lines, facts.all());
    }
}
