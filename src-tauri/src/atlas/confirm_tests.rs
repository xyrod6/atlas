// The pending-confirmation book. API and exact rules: contract at the top of `confirm.rs`. The clock
// is a parameter; nothing sleeps.

use std::collections::HashSet;

use proptest::prelude::*;

use crate::atlas::confirm::*;

fn book() -> ConfirmBook<&'static str> {
    ConfirmBook::new()
}

#[test]
fn defaults_are_30_seconds_and_four_pending() {
    assert_eq!(CONFIRM_TTL_MS, 30_000);
    assert_eq!(MAX_PENDING, 4);
}

#[test]
fn park_returns_a_nonempty_id_and_the_deadline() {
    let mut b = book();
    let p = b.park("send", 1_000).unwrap();
    assert!(!p.id.is_empty());
    assert_eq!(p.expires_at_ms, 1_000 + CONFIRM_TTL_MS);
    assert_eq!(b.len(), 1);
    assert!(b.contains(&p.id, 1_000));
}

#[test]
fn park_ids_are_unique() {
    let mut b = book();
    let a = b.park("a", 0).unwrap();
    let c = b.park("b", 0).unwrap();
    assert_ne!(a.id, c.id);
}

#[test]
fn an_answer_returns_the_payload_exactly_once() {
    let mut b = book();
    let p = b.park("payload", 0).unwrap();
    assert_eq!(b.take(&p.id, 10), Some("payload"));
    assert_eq!(
        b.take(&p.id, 11),
        None,
        "a second answer to the same id is late"
    );
    assert!(!b.contains(&p.id, 11));
    assert!(b.is_empty());
}

#[test]
fn an_unknown_id_is_none() {
    let mut b = book();
    b.park("x", 0).unwrap();
    assert_eq!(b.take("nope", 1), None);
    assert_eq!(b.take("", 1), None);
    assert_eq!(b.len(), 1, "a wrong id must not disturb the real entry");
}

// The counter alone restarts at 1 with every runtime, so a sheet left over from an earlier run (or
// another runtime) would answer to a new runtime's first confirmation. Every book (one per runtime
// instance) carries its own random prefix.
#[test]
fn two_books_never_hand_out_the_same_id() {
    let books: Vec<ConfirmBook<&'static str>> = (0..5).map(|_| book()).collect();
    let mut firsts = HashSet::new();
    for mut b in books {
        let p = b.park("x", 0).unwrap();
        assert!(
            firsts.insert(p.id.clone()),
            "id {} was handed out by two books",
            p.id
        );
    }
    // The same holds for the other constructor.
    let (mut a, mut b) = (
        ConfirmBook::<&str>::with_ttl(1_000),
        ConfirmBook::<&str>::with_ttl(1_000),
    );
    assert_ne!(a.park("x", 0).unwrap().id, b.park("x", 0).unwrap().id);
}

#[test]
fn an_id_from_another_book_is_unknown() {
    let (mut a, mut b) = (book(), book());
    let pa = a.park("a", 0).unwrap();
    let pb = b.park("b", 0).unwrap();
    assert_eq!(b.take(&pa.id, 1), None, "b must not honour a's id");
    assert!(!b.contains(&pa.id, 1));
    assert_eq!(b.len(), 1, "and the miss leaves b's own entry alone");
    assert_eq!(b.take(&pb.id, 1), Some("b"));
}

#[test]
fn ids_stay_unique_within_a_book_with_the_prefix() {
    let mut b = book();
    let ids: HashSet<String> = (0..4).map(|i| b.park("x", i).unwrap().id).collect();
    assert_eq!(ids.len(), 4);
    assert!(
        ids.iter()
            .all(|id| !id.is_empty() && !id.contains(char::is_whitespace)),
        "{ids:?}"
    );
}

#[test]
fn ids_are_never_reused_after_an_entry_is_gone() {
    let mut b = book();
    let mut seen = HashSet::new();
    for i in 0..20u64 {
        let p = b.park("x", i).unwrap();
        assert!(
            seen.insert(p.id.clone()),
            "id {} was handed out twice",
            p.id
        );
        assert_eq!(b.take(&p.id, i), Some("x"));
    }
}

#[test]
fn answering_at_the_last_live_millisecond_works_and_at_the_deadline_is_late() {
    let mut b = book();
    let p = b.park("a", 1_000).unwrap();
    let q = b.park("b", 1_000).unwrap();
    assert_eq!(b.take(&p.id, p.expires_at_ms - 1), Some("a"));
    assert_eq!(
        b.take(&q.id, q.expires_at_ms),
        None,
        "now >= expires_at_ms is a timeout"
    );
}

#[test]
fn a_late_answer_does_not_remove_the_entry_expire_still_reports_it() {
    let mut b = book();
    let p = b.park("late", 0).unwrap();
    assert_eq!(b.take(&p.id, CONFIRM_TTL_MS + 5), None);
    let expired = b.expire(CONFIRM_TTL_MS + 5);
    assert_eq!(expired, vec![(p.id, "late")]);
}

#[test]
fn expire_returns_only_overdue_entries_in_park_order_and_removes_them() {
    let mut b = ConfirmBook::with_ttl(100);
    let a = b.park("a", 0).unwrap(); // expires 100
    let c = b.park("c", 50).unwrap(); // expires 150
    let d = b.park("d", 10).unwrap(); // expires 110
    assert!(b.expire(99).is_empty());
    assert_eq!(b.expire(120), vec![(a.id, "a"), (d.id, "d")]);
    assert_eq!(b.len(), 1);
    assert!(b.contains(&c.id, 120));
    assert!(
        b.expire(120).is_empty(),
        "expired entries are reported once"
    );
    assert_eq!(b.expire(150), vec![(c.id, "c")]);
    assert!(b.is_empty());
}

#[test]
fn with_ttl_sets_the_deadline() {
    let mut b = ConfirmBook::with_ttl(250);
    let p = b.park("x", 1_000).unwrap();
    assert_eq!(p.expires_at_ms, 1_250);
}

#[test]
fn a_huge_clock_value_does_not_overflow() {
    let mut b = ConfirmBook::with_ttl(CONFIRM_TTL_MS);
    let p = b.park("x", u64::MAX - 5).unwrap();
    assert_eq!(p.expires_at_ms, u64::MAX, "the deadline saturates");
}

#[test]
fn at_most_four_pending_and_the_fifth_is_refused_without_storing() {
    let mut b = book();
    let ids: Vec<_> = (0..MAX_PENDING)
        .map(|_| b.park("x", 0).unwrap().id)
        .collect();
    assert_eq!(b.park("fifth", 0), Err(BookFull));
    assert_eq!(b.len(), MAX_PENDING);
    // Answering one frees a slot.
    assert_eq!(b.take(&ids[1], 1), Some("x"));
    assert!(b.park("fifth", 1).is_ok());
}

#[test]
fn expired_entries_do_not_block_a_new_ask_even_before_they_are_collected() {
    let mut b = ConfirmBook::with_ttl(100);
    for _ in 0..MAX_PENDING {
        b.park("old", 0).unwrap();
    }
    // Nobody called `expire`; the old four are dead at t=500.
    assert!(b.park("new", 500).is_ok());
}

#[test]
fn drain_removes_everything_in_park_order() {
    let mut b = book();
    let a = b.park("a", 0).unwrap();
    let c = b.park("c", 0).unwrap();
    assert_eq!(b.drain(), vec![(a.id.clone(), "a"), (c.id, "c")]);
    assert!(b.is_empty());
    assert_eq!(b.take(&a.id, 1), None);
    assert!(b.drain().is_empty());
}

#[test]
fn next_deadline_is_the_earliest_stored_expiry() {
    let mut b = ConfirmBook::with_ttl(100);
    assert_eq!(b.next_deadline(), None);
    b.park("a", 50).unwrap(); // 150
    let early = b.park("b", 10).unwrap(); // 110
    b.park("c", 90).unwrap(); // 190
    assert_eq!(b.next_deadline(), Some(110));
    assert_eq!(b.take(&early.id, 20), Some("b"));
    assert_eq!(b.next_deadline(), Some(150));
}

#[test]
fn a_clock_that_runs_backwards_is_not_an_expiry_and_does_not_panic() {
    let mut b = book();
    let p = b.park("x", 10_000).unwrap();
    assert!(b.contains(&p.id, 5));
    assert!(b.expire(5).is_empty());
    assert_eq!(b.take(&p.id, 5), Some("x"));
}

#[test]
fn the_payload_can_be_any_type() {
    let mut b: ConfirmBook<(u32, String)> = ConfirmBook::new();
    let p = b.park((7, "seven".to_string()), 0).unwrap();
    assert_eq!(b.take(&p.id, 1), Some((7, "seven".to_string())));
}

#[test]
fn answer_decisions_parse_exactly() {
    assert_eq!(ConfirmAnswer::parse("once"), Some(ConfirmAnswer::Once));
    assert_eq!(ConfirmAnswer::parse("deny"), Some(ConfirmAnswer::Deny));
}

#[test]
fn unknown_decisions_do_not_parse_and_never_approve() {
    for s in [
        "",
        "yes",
        "ok",
        "approve",
        "Once",
        "ALWAYS",
        "Deny",
        " once",
        "once ",
        "once\n",
        "allow",
        "always",
        "no",
        "\u{0}",
        "o\u{0301}nce",
    ] {
        assert_eq!(ConfirmAnswer::parse(s), None, "{s:?}");
    }
}

#[test]
fn a_confirm_request_serializes_with_the_fields_the_sheet_reads() {
    let r = ConfirmRequest {
        id: "c9".into(),
        summary: "Press \"Send\"".into(),
        app: "Mail".into(),
        reason: "lexicon".into(),
        detail: Some("send".into()),
        expires_at_ms: 31_000,
        rect: None,
    };
    let j = r.to_json();
    assert_eq!(j["id"], "c9");
    assert_eq!(j["summary"], "Press \"Send\"");
    assert_eq!(j["app"], "Mail");
    assert_eq!(j["reason"], "lexicon");
    assert_eq!(j["detail"], "send");
    assert_eq!(j["expires_at_ms"], 31_000);
    let none = ConfirmRequest { detail: None, ..r };
    assert!(none.to_json()["detail"].is_null());
}

// The speech bubble puts the question at the target, so the request carries the target's
// frame (global points, as `{x, y, w, h}`), or null when the element has no known frame.
#[test]
fn a_confirm_request_carries_the_targets_rect_for_the_bubble() {
    use crate::atlas::model::Rect;
    let mut r = ConfirmRequest {
        id: "c9".into(),
        summary: "Press \"Send\"".into(),
        app: "Mail".into(),
        reason: "lexicon".into(),
        detail: None,
        expires_at_ms: 31_000,
        rect: None,
    };
    assert!(r.to_json()["rect"].is_null());
    assert!(r.to_json().as_object().unwrap().contains_key("rect"));
    r.rect = Some(Rect {
        x: 600.0,
        y: 400.0,
        w: 120.0,
        h: 40.0,
    });
    assert_eq!(
        r.to_json()["rect"],
        serde_json::json!({"x": 600.0, "y": 400.0, "w": 120.0, "h": 40.0})
    );
}

#[derive(Clone, Debug)]
enum Op {
    Park(u64),
    Take(usize, u64),
    Expire(u64),
    Drain,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0u64..200_000).prop_map(Op::Park),
        (0usize..8, 0u64..200_000).prop_map(|(i, t)| Op::Take(i, t)),
        (0u64..200_000).prop_map(Op::Expire),
        Just(Op::Drain),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    // Over any interleaving: ids never repeat, at most four entries are live at any clock value, an
    // answer after the deadline is never returned, and every payload comes out at most once.
    #[test]
    fn book_invariants_hold_over_random_interleavings(ops in proptest::collection::vec(op(), 1..60)) {
        let mut b: ConfirmBook<u64> = ConfirmBook::with_ttl(5_000);
        let mut ever = HashSet::new();
        let mut ids: Vec<String> = vec![];
        let mut returned = HashSet::new();
        let mut counter = 0u64;
        for op in ops {
            match op {
                Op::Park(now) => {
                    counter += 1;
                    if let Ok(p) = b.park(counter, now) {
                        prop_assert!(!p.id.is_empty());
                        prop_assert!(ever.insert(p.id.clone()), "id reused");
                        prop_assert_eq!(p.expires_at_ms, now + 5_000);
                        ids.push(p.id);
                        // The cap is about entries live at the moment of the ask.
                        let live = ids.iter().filter(|id| b.contains(id, now)).count();
                        prop_assert!(live <= MAX_PENDING, "{} live at {}", live, now);
                    }
                }
                Op::Take(i, now) => {
                    if let Some(id) = ids.get(i % ids.len().max(1)) {
                        let live = b.contains(id, now);
                        let got = b.take(id, now);
                        prop_assert_eq!(live, got.is_some(), "take must agree with contains");
                        if let Some(v) = got {
                            prop_assert!(returned.insert(v), "payload {} returned twice", v);
                        }
                    }
                }
                Op::Expire(now) => {
                    for (_, v) in b.expire(now) {
                        prop_assert!(returned.insert(v), "payload {} returned twice", v);
                    }
                }
                Op::Drain => {
                    for (_, v) in b.drain() {
                        prop_assert!(returned.insert(v), "payload {} returned twice", v);
                    }
                    prop_assert!(b.is_empty());
                }
            }
        }
    }
}
