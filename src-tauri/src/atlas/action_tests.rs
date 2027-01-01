// Dispositions, receipts and the AX error map. The table and the code map are described at the top
// of `action.rs`.

use proptest::prelude::*;

use crate::atlas::action::*;

const REFUSALS: [RefuseReason; 8] = [
    RefuseReason::StaleRef,
    RefuseReason::StaleEpoch,
    RefuseReason::NotFresh,
    RefuseReason::UserActive,
    RefuseReason::Covered,
    RefuseReason::SecureField,
    RefuseReason::OwnProcess,
    RefuseReason::Blocked,
];

const AX_ERRS: [AxErr; 6] = [
    AxErr::ActionUnsupported,
    AxErr::InvalidUIElement,
    AxErr::IllegalArgument,
    AxErr::AttributeUnsupported,
    AxErr::ApiDisabled,
    AxErr::NotATextBox,
];

fn all_deliveries() -> Vec<Delivery> {
    let mut v: Vec<Delivery> = REFUSALS.iter().map(|r| Delivery::Refused(*r)).collect();
    v.extend(AX_ERRS.iter().map(|e| Delivery::NotPerformed(*e)));
    v.push(Delivery::Sent);
    v.push(Delivery::SentUncertain);
    v
}

#[test]
fn the_full_disposition_table() {
    use Disposition::*;
    use VerifyOutcome::*;
    for v in [Verified, NoEvidence] {
        for r in REFUSALS {
            assert_eq!(
                receipt(Delivery::Refused(r), v),
                (NotDelivered, true),
                "Refused({r:?}) x {v:?}"
            );
        }
        for e in AX_ERRS {
            assert_eq!(
                receipt(Delivery::NotPerformed(e), v),
                (NotDelivered, true),
                "NotPerformed({e:?}) x {v:?}"
            );
        }
    }
    assert_eq!(
        receipt(Delivery::Sent, Verified),
        (DeliveredVerified, false)
    );
    assert_eq!(
        receipt(Delivery::Sent, NoEvidence),
        (DeliveredUnverified, false)
    );
    assert_eq!(
        receipt(Delivery::SentUncertain, Verified),
        (DeliveredVerified, false)
    );
    assert_eq!(
        receipt(Delivery::SentUncertain, NoEvidence),
        (DeliveredUnverified, false)
    );
}

#[test]
fn an_uncertain_delivery_without_evidence_is_unverified_and_not_retry_safe() {
    for d in [Delivery::Sent, Delivery::SentUncertain] {
        assert_eq!(
            receipt(d, VerifyOutcome::NoEvidence),
            (Disposition::DeliveredUnverified, false),
            "{d:?}"
        );
    }
}

#[test]
fn nothing_that_was_sent_is_ever_reported_as_not_delivered() {
    for d in [Delivery::Sent, Delivery::SentUncertain] {
        for v in [VerifyOutcome::Verified, VerifyOutcome::NoEvidence] {
            assert_ne!(receipt(d, v).0, Disposition::NotDelivered, "{d:?} x {v:?}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    /// Whatever the delivery and evidence, a receipt says that it is safe to try again only
    /// when nothing was sent.
    #[test]
    fn receipts_are_safe_to_retry_only_when_nothing_was_sent(
        idx in 0usize..15,
        v in prop::sample::select(vec![VerifyOutcome::Verified, VerifyOutcome::NoEvidence]),
    ) {
        let d = all_deliveries()[idx % all_deliveries().len()];
        let (disposition, retry_safe) = receipt(d, v);
        let nothing_sent = matches!(d, Delivery::Refused(_) | Delivery::NotPerformed(_));
        prop_assert_eq!(retry_safe, nothing_sent);
        prop_assert!(!retry_safe || disposition == Disposition::NotDelivered, "retry_safe only ever goes with NotDelivered");
    }
}

#[test]
fn the_delivery_list_covers_every_variant() {
    assert_eq!(all_deliveries().len(), 16);
}

#[test]
fn ax_error_codes_map_to_deliveries() {
    assert_eq!(delivery_from_ax_error(0), Delivery::Sent);
    assert_eq!(
        delivery_from_ax_error(-25204),
        Delivery::SentUncertain,
        "CannotComplete: it may have landed"
    );
    assert_eq!(
        delivery_from_ax_error(-25206),
        Delivery::NotPerformed(AxErr::ActionUnsupported)
    );
    assert_eq!(
        delivery_from_ax_error(-25202),
        Delivery::NotPerformed(AxErr::InvalidUIElement)
    );
    assert_eq!(
        delivery_from_ax_error(-25201),
        Delivery::NotPerformed(AxErr::IllegalArgument)
    );
    assert_eq!(
        delivery_from_ax_error(-25205),
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert_eq!(
        delivery_from_ax_error(-25211),
        Delivery::NotPerformed(AxErr::ApiDisabled)
    );
}

#[test]
fn unknown_ax_errors_fail_closed_as_uncertain() {
    // kAXErrorFailure, NoValue, NotImplemented, a code from the future, and a positive junk value.
    for code in [-25200, -25212, -25208, -99999, 12345] {
        assert_eq!(
            delivery_from_ax_error(code),
            Delivery::SentUncertain,
            "code {code}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    /// Only the five documented codes may say "not performed"; everything else non-zero stays retry-unsafe.
    #[test]
    fn only_the_documented_codes_are_safe_to_retry(code in any::<i32>()) {
        let d = delivery_from_ax_error(code);
        let documented = [-25206, -25202, -25201, -25205, -25211].contains(&code);
        prop_assert_eq!(matches!(d, Delivery::NotPerformed(_)), documented);
        prop_assert!(!matches!(d, Delivery::Refused(_)), "an AX error is never a refusal");
        let (disp, retry) = receipt(d, VerifyOutcome::NoEvidence);
        prop_assert_eq!(retry, documented);
        if code != 0 && !documented {
            prop_assert_eq!(disp, Disposition::DeliveredUnverified);
        }
    }
}
