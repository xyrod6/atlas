use proptest::prelude::*;

use super::{at_once, waits};

#[test]
fn what_is_to_be_done_right_away_ends_before_the_step_that_waits() {
    for (now, later) in [
        (
            "Press Start",
            ". Then press Catch when the counter shows 5 or less",
        ),
        ("press Start", " and press Catch whenever it turns green"),
        (
            "press Start",
            " and then press Catch as soon as it is there",
        ),
        ("press Start", ", then once the bar is full press Catch"),
        ("press Start", ". When the counter shows 5, press Catch"),
        ("press Start", ". After the countdown, press Catch"),
        ("press Start", ", then wait for the light and press Catch"),
        ("press Start", ", wait, press Catch"),
        ("press Start", ", then press Catch 5 seconds later"),
        ("press Start", ", then press Catch at 5:30"),
        ("press Start", ", then press Catch at the same time"),
        (
            "open report.pdf",
            " and press Print if it is ready. Then close it",
        ),
        (
            "click Save, close the window",
            ", and press Catch every two seconds",
        ),
        (
            "type \"call me when you are there\"",
            " and press Send at noon",
        ),
        // The condition is of the step before it.
        ("", "Press Catch, when the counter shows 5"),
        ("", "Press Catch. But only when the counter shows 5."),
        ("", "Press Catch. When the counter shows 5."),
        (
            "",
            "Press Catch. When the counter shows 5 and the light is on.",
        ),
        (
            "press Start",
            " and press Catch, but only if the light is on",
        ),
        // What follows waits with it.
        (
            "",
            "When the light is green press Catch and then press Start",
        ),
        ("", "Until the light is red, press Catch"),
        ("", "Press Catch for three seconds"),
        ("", "Stop the timer at 5"),
        ("", "Press Catch in half a minute"),
        ("", "Press Catch before the time is up"),
        ("", "After that is done press Catch"),
        ("", "Type hello after the field turns green"),
        ("", "Press Catch at once when the light is on"),
    ] {
        assert_eq!(at_once(&format!("{now}{later}")), now, "{later}");
    }
}

#[test]
fn a_plain_request_waits_for_nothing() {
    for text in [
        "press Start",
        "click Save then close the window",
        "click Save, then close the window.",
        "press Start at once",
        "press it once",
        "press Start once, then press Stop",
        "press Start once more",
        "press the button in the toolbar",
        "click the item at the bottom",
        "look at the second page",
        "press Start. After that press Stop",
        "press Start. After that open the log",
        "click one and two",
        "scroll to the end of the page",
        // A name.
        "open After Effects",
        "click Before in the gallery",
        "open the before picture",
        "click \"Notify me when done\"",
        "press \u{201c}If\u{201d} in the list",
        // A place.
        "add a row after the last one",
        "insert a column before C",
        "open the settings for when I am away",
        "show me who came and when",
        "show the mails that are waiting",
        "write hello after the title",
        // A time that is written down.
        "add a meeting on Friday at noon",
        "set an alarm at 7:30",
        "set the alarm, at 7",
        "remind me in two hours to call Emma",
        "start a timer for five minutes",
        "create an event called Lunch at 12",
        "change the time to 5:30",
        "",
    ] {
        assert!(!waits(text), "{text}: {:?}", at_once(text));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// It is the beginning of the request, and no step of it waits by itself.
    #[test]
    fn what_is_done_at_once_is_a_beginning_that_waits_for_nothing(
        words in prop::collection::vec(
            prop::sample::select(vec![
                "press", "Start", "when", "the", "light", "is", "on", "and", "then", ",", ". ",
                "\"", "\u{201c}", "\u{201d}", "after", "once", "in", "5", "seconds", "at", "only",
                "but", "\u{e9}t\u{e9}", "\n", "wait",
            ]),
            0..14,
        ),
    ) {
        let text = words.join(" ");
        let now = at_once(&text);
        prop_assert!(text.starts_with(now));
        prop_assert!(!waits(now));
    }

    #[test]
    fn any_text_is_taken(text in "\\PC{0,60}") {
        prop_assert!(text.starts_with(at_once(&text)));
    }
}
