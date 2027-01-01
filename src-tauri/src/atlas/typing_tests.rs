// Typing plan. Rules: described at the top of `typing.rs`.

use std::collections::BTreeSet;

use proptest::prelude::*;
use unicode_segmentation::UnicodeSegmentation;

use crate::atlas::typing::*;

const PLAIN: TypeTarget = TypeTarget {
    secure: false,
    has_selection: false,
};

fn grapheme_starts(text: &str) -> BTreeSet<usize> {
    text.grapheme_indices(true)
        .map(|(i, _)| i)
        .chain([text.len()])
        .collect()
}

/// Every chunk boundary is a grapheme boundary, the chunks rebuild the text, and the size rule holds.
fn check_chunks(text: &str, chunks: &[String]) {
    assert_eq!(
        chunks.concat(),
        text,
        "chunks must rebuild the text exactly"
    );
    let starts = grapheme_starts(text);
    let mut at = 0;
    for c in chunks {
        assert!(!c.is_empty(), "empty chunk");
        assert!(
            starts.contains(&at),
            "chunk starts inside a grapheme at byte {at}: {chunks:?}"
        );
        let n = c.chars().count();
        assert!(
            n <= MAX_CHUNK_CHARS || c.graphemes(true).count() == 1,
            "chunk of {n} chars that is more than one grapheme: {c:?}"
        );
        at += c.len();
    }
    assert!(starts.contains(&at));
}

#[test]
fn the_chunk_limit_is_20() {
    assert_eq!(MAX_CHUNK_CHARS, 20);
}

#[test]
fn empty_text_has_no_chunks() {
    assert!(chunks("").is_empty());
}

#[test]
fn short_text_is_one_chunk_and_long_text_is_cut_at_20() {
    assert_eq!(chunks("hello"), vec!["hello"]);
    assert_eq!(chunks(&"a".repeat(20)), vec!["a".repeat(20)]);
    assert_eq!(chunks(&"a".repeat(21)).len(), 2);
    let long = "0123456789".repeat(10);
    let cs = chunks(&long);
    check_chunks(&long, &cs);
    assert_eq!(cs.len(), 5, "100 ascii chars fit exactly five full chunks");
}

#[test]
fn clusters_are_never_split_at_the_boundary() {
    // 19 plain chars then "e" + combining acute (2 chars, 1 grapheme): must move whole to the next chunk.
    let text = format!("{}e\u{301}x", "a".repeat(19));
    let cs = chunks(&text);
    check_chunks(&text, &cs);
    assert!(cs.iter().any(|c| c.contains("e\u{301}")), "{cs:?}");

    // ZWJ family emoji (7 scalars), flags (2 regional indicators), CRLF (one grapheme).
    for g in [
        "👨\u{200d}👩\u{200d}👧\u{200d}👦",
        "🇭🇺",
        "\r\n",
        "각",
        "🏳️\u{200d}🌈",
    ] {
        for pad in 0..25 {
            let text = format!("{}{g}{}", "a".repeat(pad), "b".repeat(3));
            check_chunks(&text, &chunks(&text));
        }
    }
}

#[test]
fn one_giant_grapheme_is_its_own_chunk() {
    let zalgo = format!("a{}", "\u{301}".repeat(40)); // 41 chars, still one grapheme
    let text = format!("xy{zalgo}z");
    let cs = chunks(&text);
    check_chunks(&text, &cs);
    assert!(cs.contains(&zalgo), "{cs:?}");
}

fn piece() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => "[a-zA-Z0-9 ,.]{1,5}",
        2 => Just("é".to_string()),
        2 => Just("e\u{301}".to_string()),
        2 => Just("👨\u{200d}👩\u{200d}👧\u{200d}👦".to_string()),
        1 => Just("🇭🇺".to_string()),
        1 => Just("\r\n".to_string()),
        1 => Just("\n".to_string()),
        1 => Just("각".to_string()),
        1 => Just("\u{1100}\u{1161}\u{11a8}".to_string()),
        1 => (0usize..40).prop_map(|n| format!("a{}", "\u{300}".repeat(n))),
        2 => "\\PC{0,6}",
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn chunks_are_at_most_20_chars_and_never_split_a_grapheme(pieces in prop::collection::vec(piece(), 0..40)) {
        let text = pieces.concat();
        check_chunks(&text, &chunks(&text));
    }

    #[test]
    fn plan_chunks_rebuild_the_text(pieces in prop::collection::vec(piece(), 0..30), selection in any::<bool>()) {
        let text = pieces.concat();
        let steps = plan(&text, &TypeTarget { secure: false, has_selection: selection }).unwrap();
        let typed: Vec<String> = steps
            .iter()
            .filter_map(|s| if let TypingStep::Chunk(c) = s { Some(c.clone()) } else { None })
            .collect();
        check_chunks(&text, &typed);
        let collapses = steps.iter().filter(|s| **s == TypingStep::Collapse).count();
        prop_assert_eq!(collapses, usize::from(selection && !text.is_empty()));
    }
}

#[test]
fn a_selection_is_collapsed_before_anything_is_typed() {
    let steps = plan(
        "hello world",
        &TypeTarget {
            secure: false,
            has_selection: true,
        },
    )
    .unwrap();
    assert_eq!(
        steps,
        vec![
            TypingStep::Collapse,
            TypingStep::Chunk("hello world".into())
        ]
    );

    let long = "x".repeat(45);
    let steps = plan(
        &long,
        &TypeTarget {
            secure: false,
            has_selection: true,
        },
    )
    .unwrap();
    assert_eq!(steps[0], TypingStep::Collapse);
    assert!(steps[1..].iter().all(|s| matches!(s, TypingStep::Chunk(_))));
    assert_eq!(steps.len(), 1 + 3);
}

#[test]
fn no_selection_means_no_collapse_step() {
    let steps = plan("hi", &PLAIN).unwrap();
    assert_eq!(steps, vec![TypingStep::Chunk("hi".into())]);
}

#[test]
fn empty_text_plans_nothing_even_with_a_selection() {
    assert_eq!(plan("", &PLAIN), Ok(vec![]));
    assert_eq!(
        plan(
            "",
            &TypeTarget {
                secure: false,
                has_selection: true
            }
        ),
        Ok(vec![])
    );
}

// ---- plan_replace: select-all + delete, then type (the `replace` verb) ----
// Unlike `plan`, a replace never collapses: it clears the whole field first, so the echo of the
// first chunk must be checked against the post-delete value, not the original one.

#[test]
fn replace_plans_select_all_delete_then_the_chunks() {
    assert_eq!(
        plan_replace("hello world"),
        vec![
            TypingStep::SelectAll,
            TypingStep::DeleteSelection,
            TypingStep::Chunk("hello world".into())
        ]
    );
}

#[test]
fn replace_of_empty_text_only_selects_and_deletes() {
    // `replace @N ""` clears the field: no chunk, but the select-all and delete must still run.
    assert_eq!(
        plan_replace(""),
        vec![TypingStep::SelectAll, TypingStep::DeleteSelection]
    );
}

#[test]
fn replace_never_collapses_and_chunks_like_plan_after_the_delete() {
    let long = "x".repeat(45);
    let steps = plan_replace(&long);
    assert_eq!(
        steps[..2],
        [TypingStep::SelectAll, TypingStep::DeleteSelection]
    );
    assert!(
        steps[2..].iter().all(|s| matches!(s, TypingStep::Chunk(_))),
        "{steps:?}"
    );
    assert_eq!(steps.len(), 2 + 3, "45 chars are three chunks");
    assert!(
        !steps.contains(&TypingStep::Collapse),
        "a replace clears first; it never collapses a selection"
    );
}

#[test]
fn replace_keeps_grapheme_boundaries_in_its_chunks() {
    // 19 plain chars then "e" + combining acute (2 chars, 1 grapheme): the cluster moves whole.
    let text = format!("{}e\u{301}x", "a".repeat(19));
    let steps = plan_replace(&text);
    let typed: Vec<String> = steps
        .iter()
        .filter_map(|s| {
            if let TypingStep::Chunk(c) = s {
                Some(c.clone())
            } else {
                None
            }
        })
        .collect();
    check_chunks(&text, &typed);
    assert!(typed.iter().any(|c| c.contains("e\u{301}")), "{typed:?}");
    assert_eq!(steps[0], TypingStep::SelectAll);
    assert_eq!(steps[1], TypingStep::DeleteSelection);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn replace_chunks_rebuild_the_text_after_select_all_and_delete(pieces in prop::collection::vec(piece(), 0..30)) {
        let text = pieces.concat();
        let steps = plan_replace(&text);
        prop_assert_eq!(steps.len(), 2 + chunks(&text).len());
        prop_assert_eq!(&steps[..2], &[TypingStep::SelectAll, TypingStep::DeleteSelection]);
        prop_assert!(!steps.contains(&TypingStep::Collapse));
        let typed: Vec<String> = steps
            .iter()
            .filter_map(|s| if let TypingStep::Chunk(c) = s { Some(c.clone()) } else { None })
            .collect();
        check_chunks(&text, &typed);
    }
}

#[test]
fn a_secure_target_blocks_typing_whatever_the_text() {
    let big = "p".repeat(500);
    for text in ["", "hunter2", "é\u{301}", big.as_str()] {
        for has_selection in [false, true] {
            assert_eq!(
                plan(
                    text,
                    &TypeTarget {
                        secure: true,
                        has_selection
                    }
                ),
                Err(TypingBlocked::SecureTarget),
                "{text:?}"
            );
        }
    }
}
