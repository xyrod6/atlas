use super::*;
use proptest::prelude::*;

/// What is shown for each of `looks` at a voice that goes on.
fn shown(looks: &[&str]) -> Vec<(String, String)> {
    let mut partials = Partials::default();
    looks
        .iter()
        .map(|text| partials.hear(text, false))
        .collect()
}

fn pair(committed: &str, tentative: &str) -> (String, String) {
    (committed.into(), tentative.into())
}

#[test]
fn a_half_heard_word_is_never_shown() {
    // What the model really heard of a growing clip, every 0.2 s.
    let looks = [
        "Oh.",
        "Open the",
        "Open the cap",
        "Open the calcul",
        "Open the calculator",
        "Open the calculator.",
        "Open the calculator and",
        "Open the calculator and click",
        "Open the calculator and click set.",
        "Open the calculator and click 7.",
        "Open the calculator and click 7.",
    ];
    let texts: Vec<String> = shown(&looks).into_iter().map(|(c, t)| c + &t).collect();
    let expected = [
        "",
        "Open",
        "Open the",
        "Open the",
        "Open the",
        "Open the calculator",
        "Open the calculator",
        "Open the calculator and",
        "Open the calculator and click",
        "Open the calculator and click",
        "Open the calculator and click 7",
    ];
    assert_eq!(texts, expected);
}

#[test]
fn a_word_is_committed_when_two_looks_agree_and_another_word_follows() {
    let all = shown(&[
        "Open the",
        "Open the calculator.",
        "Open the calculator, and",
        "Open the calculator, and click",
    ]);
    assert_eq!(
        all,
        [
            pair("", "Open"),
            pair("Open", " the"),
            pair("Open the", " calculator"),
            pair("Open the calculator", ", and"),
        ]
    );
}

#[test]
fn a_pause_shows_the_last_word_and_its_full_stop() {
    let mut partials = Partials::default();
    assert_eq!(
        partials.hear("Click seven.", true),
        pair("", "Click seven.")
    );
    // The voice goes on: the stop was a guess.
    assert_eq!(
        partials.hear("Click seven, then click", false),
        pair("Click", " seven, then")
    );
}

#[test]
fn a_later_look_that_disagrees_takes_nothing_back() {
    let mut partials = Partials::default();
    partials.hear("Click 7 then plus and", false);
    assert_eq!(
        partials.hear("Click 7 then plus and go", false).0,
        "Click 7 then plus"
    );
    // One word otherwise, one more, one less: what follows is found each time.
    for text in [
        "Click seven then plus and go on",
        "Click on 7 then plus and go on",
        "Click then plus and go on",
    ] {
        let (committed, tentative) = partials.hear(text, true);
        assert!(committed.starts_with("Click 7 then plus"), "{committed}");
        assert!(
            format!("{committed}{tentative}").ends_with("plus and go on"),
            "{text}: {committed}|{tentative}"
        );
    }
}

#[test]
fn a_new_part_goes_on_after_the_words_of_the_last_one() {
    let mut partials = Partials::default();
    partials.hear("Add milk to the", false);
    partials.hear("Add milk to the list.", true);
    partials.next_part("Add milk to the list.");
    assert_eq!(partials.hear("", false), pair("Add milk to the list.", ""));
    assert_eq!(
        partials.hear("And then", true),
        pair("Add milk to the list.", " And then")
    );
    assert_eq!(
        partials.hear("And then stop.", true),
        pair("Add milk to the list. And", " then stop.")
    );
}

#[test]
fn a_dash_is_no_word() {
    let mut partials = Partials::default();
    assert_eq!(partials.hear("notes - the", true), pair("", "notes - the"));
    assert_eq!(
        partials.hear("notes - the new ones", true),
        pair("notes", " - the new ones")
    );
}

#[test]
fn a_sentence_does_not_end_on_a_word_that_goes_on() {
    for text in [
        "Write a mail to",
        "open notes and",
        "Well, uh...",
        "milk, bread,",
        "to the.",
    ] {
        assert!(!may_end(text), "{text}");
    }
    for text in ["", "Stop.", "Open the calculator", "Is it open?", "click 7"] {
        assert!(may_end(text), "{text}");
    }
}

fn plain(text: &str) -> Vec<String> {
    words(text).into_iter().map(|w| w.plain).collect()
}

/// Looks at a growing sentence: each one hears a little more, and the last word may be wrong.
fn growing() -> impl Strategy<Value = (Vec<String>, Vec<(usize, String)>)> {
    let sentence = prop::collection::vec("[a-c]{1,2}", 1..12);
    let looks = prop::collection::vec((0_usize..3, "[a-e.]{1,3}"), 1..12);
    (sentence, looks)
}

proptest! {
    /// Whatever the model answers, in whatever script: what is committed stays, and the words are cut nowhere.
    #[test]
    fn committed_only_grows(looks in prop::collection::vec(("([a-c]{1,2}[.,]? ?| - |ő|日本 |…){0,8}", any::<bool>(), any::<bool>()), 1..12)) {
        let mut partials = Partials::default();
        let mut before = String::new();
        for (text, quiet, over) in looks {
            let (committed, tentative) = partials.hear(&text, quiet);
            prop_assert!(committed.starts_with(&before), "{before:?} -> {committed:?}");
            if !committed.is_empty() && !tentative.is_empty() {
                let next = tentative.chars().next().unwrap();
                prop_assert!(!next.is_alphanumeric(), "{committed:?} + {tentative:?}");
            }
            before = committed;
            if over {
                partials.next_part(&text);
            }
        }
    }

    /// As long as only the last word is ever heard wrongly, everything shown is right but the last word, and everything
    /// committed is right.
    #[test]
    fn only_the_last_word_can_be_wrong((sentence, looks) in growing()) {
        let mut partials = Partials::default();
        let mut reached = 0;
        for (more, wrong) in looks {
            reached = (reached + more).min(sentence.len());
            let text = format!("{} {wrong}", sentence[..reached].join(" "));
            let heard = plain(&text);
            let (committed, tentative) = partials.hear(&text, false);
            prop_assert!(sentence.join(" ").starts_with(&committed), "{committed:?}");
            let shown = plain(&format!("{committed}{tentative}"));
            prop_assert!(heard.starts_with(&shown), "{shown:?} of {heard:?}");
            prop_assert!(shown.len() + 1 >= heard.len());
        }
    }
}
