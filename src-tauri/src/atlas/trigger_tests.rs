use proptest::prelude::*;

use super::*;

fn shows(value: &str) -> Seen {
    Seen {
        value: Some(value.to_string()),
        ..Seen::default()
    }
}

#[test]
fn the_one_number_of_a_text_is_found() {
    for (text, n) in [
        ("5", Some(5.0)),
        ("Time left: 5 s", Some(5.0)),
        ("0:05", Some(5.0)),
        ("1:02:03", Some(3723.0)),
        ("1,250", Some(1250.0)),
        ("1,250.5 EUR", Some(1250.5)),
        ("3,5", Some(3.5)),
        ("-4", Some(-4.0)),
        ("\u{2212}4 \u{b0}C", Some(-4.0)),
        ("Room-5", Some(5.0)),
        ("45%.", Some(45.0)),
        ("Round 2: 5", None),
        ("3 of 10", None),
        ("Go!", None),
        ("", None),
    ] {
        assert_eq!(number_in(text), n, "{text:?}");
    }
}

#[test]
fn a_control_is_as_the_test_wants_it() {
    use Compare::*;
    let is = |t: &str| Test::Is(t.to_string());
    let has = |t: &str| Test::Has(t.to_string());
    for (value, test, holds) in [
        ("5", Test::Number(AtMost, 5.0), true),
        ("6", Test::Number(AtMost, 5.0), false),
        ("5", Test::Number(Under, 5.0), false),
        ("5", Test::Number(AtLeast, 5.0), true),
        ("5", Test::Number(Over, 5.0), false),
        ("Go!", Test::Number(AtMost, 5.0), false),
        (" go! ", is("Go!"), true),
        ("Go! Go!", is("Go!"), false),
        ("05", is("5"), true),
        ("15", is("5"), false),
        ("Round 5", is("5"), false),
        ("Upload finished.", has("finished"), true),
        ("Upload", has("finished"), false),
        ("x", Test::Gone, false),
        ("x", Test::Appears, true),
        ("x", Test::Enabled, false),
    ] {
        assert_eq!(shows(value).is(&test), holds, "{value:?} {test:?}");
    }
    let on = |enabled| Seen {
        enabled,
        ..shows("Go")
    };
    assert!(on(Some(true)).is(&Test::Enabled));
    assert!(!on(Some(false)).is(&Test::Enabled));
    // The name counts as well, and an empty value hides no title.
    let named = Seen {
        title: "Ready".to_string(),
        ..shows("")
    };
    assert!(named.is(&is("ready")));
    assert_eq!(named.shows(), "Ready");
}

proptest! {
    #[test]
    fn a_number_is_read_back_whatever_words_are_around_it(
        n in -99_999i32..=99_999,
        before in "[a-z ]{0,8}( |: )",
        after in "( [a-z%]{0,5})?",
    ) {
        prop_assert_eq!(number_in(&format!("{before}{n}{after}")), Some(f64::from(n)));
    }

    #[test]
    fn reading_a_number_never_panics(text in "\\PC{0,24}|[0-9.,:-]{0,24}") {
        let _ = number_in(&text);
        let _ = shows(&text).is(&Test::Is(text.clone()));
    }
}
