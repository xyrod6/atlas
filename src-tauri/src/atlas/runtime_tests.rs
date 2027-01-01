// The runtime core, driven as a pure state machine. Rules and decisions: the
// contract at the top of `runtime.rs`. Nothing here sleeps or starts a thread: the clock is the
// `now` argument of `step`, the desktop is `FakeDesktop` (snapshots), the planner is `FakePlanner`,
// and each `Perform` effect is answered by feeding a `Delivered` input back, like the executor will.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use proptest::prelude::*;

use crate::atlas::action::*;
use crate::atlas::actuate::{anchor_of, Actuation};
use crate::atlas::confirm::*;
use crate::atlas::epoch::EpochCell;
use crate::atlas::fakes::*;
use crate::atlas::model::*;
use crate::atlas::runtime::*;
use crate::atlas::safety::AppPolicy;
use crate::atlas::speech::{EndReason, SpeechEvent};
use crate::atlas::takeover::{Signal, Takeover, TakeoverCell, ESC_KEYCODE};

mod checks;
mod clauses;
mod early;
mod gate;
mod joined;
mod meanwhile;
mod names;
mod off_limits;
mod trigger;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn allowing(bundle: &str) -> AppPolicy {
    let mut p = AppPolicy::default();
    p.allow(bundle);
    p
}

/// What the input tap does for the runtime: the `Takeover` machine runs there,
/// fed raw input; it publishes the shared `TakeoverCell` and sends only the rare `Signal`
/// transitions. The runtime sees nothing of a user input that causes no transition.
struct Sim {
    rt: Runtime,
    epoch: Arc<EpochCell>,
    kill: Arc<AtomicBool>,
    cell: Arc<TakeoverCell>,
    tap: Takeover,
    now: u64,
    desk: FakeDesktop,
    planner: FakePlanner,
    /// The snapshot most recently handed to the runtime.
    last_snapshot: Option<Snapshot>,
    /// The `req` of the newest `TakeSnapshot` the runtime asked for (0 before any): what `snap()`
    /// answers, as the executor echoes it.
    last_req: u64,
}

impl Sim {
    /// Mail is in front and allowed by the policy.
    fn new() -> Sim {
        Sim::with_policy(allowing(MAIL_BUNDLE))
    }

    fn with_policy(policy: AppPolicy) -> Sim {
        let mut s = Sim::bare(policy);
        s.step(Input::Frontmost(mail_app()));
        s
    }

    /// No frontmost app known yet.
    fn bare(policy: AppPolicy) -> Sim {
        let epoch = Arc::new(EpochCell::default());
        let kill = Arc::new(AtomicBool::new(false));
        let cell = Arc::new(TakeoverCell::default());
        let rt = Runtime::new(
            RuntimeConfig {
                own_pid: OWN_PID,
                policy,
            },
            epoch.clone(),
            kill.clone(),
            cell.clone(),
        );
        Sim {
            rt,
            epoch,
            kill,
            cell,
            tap: Takeover::default(),
            now: 1_000,
            desk: FakeDesktop::mail(),
            planner: FakePlanner::default(),
            last_snapshot: None,
            last_req: 0,
        }
    }

    /// Publish what the tap's state machine says and deliver the transition, as the slice loop does.
    fn publish(&mut self, sig: Option<Signal>) -> Vec<Effect> {
        let Some(sig) = sig else { return vec![] };
        let now = self.now;
        match sig {
            Signal::Pause => self.cell.publish(true, false, now),
            Signal::Resume => self.cell.publish(false, false, now),
            Signal::Kill => self.cell.publish(true, true, now),
        }
        self.step(Input::Takeover(sig))
    }

    /// A raw user input reaches the tap. The runtime only hears about a transition.
    fn user(&mut self, i: UserInput) -> Vec<Effect> {
        let sig = self.tap.on_input(i, self.now);
        self.publish(sig)
    }

    /// The slice loop ticks the machine: a resume after 1.5 s of quiet.
    fn tap_tick(&mut self) -> Vec<Effect> {
        let sig = self.tap.tick(self.now);
        self.publish(sig)
    }

    /// Secure Event Input switches on or off.
    fn blind(&mut self, on: bool) -> Vec<Effect> {
        self.cell.set_keyboard_blind(on);
        self.step(Input::KeyboardBlind(on))
    }

    /// Re-arm after a kill: the machine in the tap and the runtime.
    fn reset(&mut self) -> Vec<Effect> {
        self.tap.reset();
        self.step(Input::Reset)
    }

    fn step(&mut self, i: Input) -> Vec<Effect> {
        let fx = self.rt.step(i, self.now);
        for e in &fx {
            match e {
                Effect::StartPlanner(r) => {
                    crate::atlas::runtime::PlannerPort::start(&mut self.planner, r.clone())
                }
                Effect::CancelPlanner => {
                    crate::atlas::runtime::PlannerPort::cancel(&mut self.planner)
                }
                Effect::TakeSnapshot { req, .. } => self.last_req = *req,
                _ => {}
            }
        }
        fx
    }

    /// An already-resolved action as a producer (the planner, a `desk_*` tool) hands it over: the
    /// target node and the anchor come from the producer's own view of the screen (`view`), which may
    /// be older than what the desktop shows now. `epoch` is the epoch the producer works in.
    fn action_in(&mut self, view: &Snapshot, a: ResolvedAction, epoch: Epoch) -> Vec<Effect> {
        self.step(action_input(view, a, epoch))
    }

    /// `action_in` with the producer looking at the desktop right now, in the current epoch.
    fn do_action(&mut self, a: ResolvedAction) -> Vec<Effect> {
        let view = self.desk.snapshot(self.now);
        let epoch = self.epoch.current();
        self.action_in(&view, a, epoch)
    }

    /// The planner of the newest `StartPlanner` reports that it ended.
    fn planner_done(&mut self) -> Vec<Effect> {
        let epoch = self
            .planner
            .started
            .last()
            .expect("no planner was started")
            .epoch;
        self.step(Input::PlannerDone { epoch })
    }

    /// Answer the snapshot request `req` (whichever it is) with the desktop as it is now.
    fn snap_for(&mut self, req: u64) -> Vec<Effect> {
        let s = self.desk.snapshot(self.now);
        self.last_snapshot = Some(s.clone());
        self.step(Input::Snapshot { req, result: Ok(s) })
    }

    fn advance(&mut self, ms: u64) {
        self.now += ms;
    }

    fn text(&mut self, t: &str) -> Vec<Effect> {
        self.step(Input::Text(t.to_string()))
    }

    /// Answer a `TakeSnapshot` with the desktop as it is now.
    fn snap(&mut self) -> Vec<Effect> {
        let at = self.now;
        self.snap_taken_at(at)
    }

    fn snap_taken_at(&mut self, taken_ms: u64) -> Vec<Effect> {
        let s = self.desk.snapshot(taken_ms);
        self.last_snapshot = Some(s.clone());
        let req = self.last_req;
        self.step(Input::Snapshot { req, result: Ok(s) })
    }

    fn deliver(&mut self, id: u64, d: Delivery, v: VerifyOutcome) -> Vec<Effect> {
        self.step(Input::Delivered {
            action_id: id,
            result: Actuation {
                delivery: d,
                verify: v,
            },
        })
    }

    fn confirm(&mut self, id: &str, a: ConfirmAnswer) -> Vec<Effect> {
        self.step(Input::Confirm {
            req: id.to_string(),
            answer: a,
        })
    }

    /// Text -> snapshot -> the single Perform it must produce.
    fn run_to_perform(&mut self, t: &str) -> u64 {
        self.text(t);
        let fx = self.snap();
        let p = performs(&fx);
        assert_eq!(
            p.len(),
            1,
            "expected exactly one Perform for {t:?}, got {fx:?}"
        );
        p[0].id
    }

    /// Text -> snapshot -> the single confirmation it must ask.
    fn run_to_ask(&mut self, t: &str) -> ConfirmRequest {
        self.text(t);
        let fx = self.snap();
        assert!(
            !has_perform(&fx),
            "must not perform before the answer: {fx:?}"
        );
        let a = asks(&fx);
        assert_eq!(a.len(), 1, "expected one AskConfirm for {t:?}, got {fx:?}");
        a[0].clone()
    }
}

/// The `Input::Action` a producer builds from its view of the screen. A target that is not in the
/// view (a bogus node id) has no anchor.
fn action_input(view: &Snapshot, a: ResolvedAction, epoch: Epoch) -> Input {
    let anchor = a
        .target
        .filter(|t| (t.0 as usize) < view.nodes.len())
        .map(|t| anchor_of(view, t));
    Input::Action {
        action: a,
        snap: view.id,
        anchor,
        epoch,
    }
}

#[derive(Debug)]
struct Perf<'a> {
    id: u64,
    action: &'a ResolvedAction,
    anchor: &'a Option<crate::atlas::actuate::Anchor>,
    epoch: Epoch,
    snap: SnapshotId,
}

fn performs(fx: &[Effect]) -> Vec<Perf<'_>> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::Perform {
                action_id,
                action,
                anchor,
                epoch,
                snap,
            } => Some(Perf {
                id: *action_id,
                action,
                anchor,
                epoch: *epoch,
                snap: *snap,
            }),
            _ => None,
        })
        .collect()
}

/// The `req` of the one `TakeSnapshot` in this batch.
fn the_req(fx: &[Effect]) -> u64 {
    let r: Vec<u64> = fx
        .iter()
        .filter_map(|e| {
            if let Effect::TakeSnapshot { req, .. } = e {
                Some(*req)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(r.len(), 1, "expected exactly one TakeSnapshot, got {fx:?}");
    r[0]
}

fn has_perform(fx: &[Effect]) -> bool {
    fx.iter().any(|e| matches!(e, Effect::Perform { .. }))
}

fn asks(fx: &[Effect]) -> Vec<&ConfirmRequest> {
    fx.iter()
        .filter_map(|e| {
            if let Effect::AskConfirm(r) = e {
                Some(r)
            } else {
                None
            }
        })
        .collect()
}

fn snapshot_requests(fx: &[Effect]) -> Vec<&AppRef> {
    fx.iter()
        .filter_map(|e| {
            if let Effect::TakeSnapshot { app, .. } = e {
                Some(app)
            } else {
                None
            }
        })
        .collect()
}

fn planner_starts(fx: &[Effect]) -> Vec<&PlannerRequest> {
    fx.iter()
        .filter_map(|e| {
            if let Effect::StartPlanner(r) = e {
                Some(r)
            } else {
                None
            }
        })
        .collect()
}

fn has_cancel_planner(fx: &[Effect]) -> bool {
    fx.iter().any(|e| matches!(e, Effect::CancelPlanner))
}

fn ui(fx: &[Effect]) -> Vec<&UiEvent> {
    fx.iter()
        .filter_map(|e| if let Effect::Ui(u) = e { Some(u) } else { None })
        .collect()
}

fn states(fx: &[Effect]) -> Vec<UiState> {
    ui(fx)
        .into_iter()
        .filter_map(|u| {
            if let UiEvent::State { state, .. } = u {
                Some(*state)
            } else {
                None
            }
        })
        .collect()
}

fn last_state(fx: &[Effect]) -> Option<UiState> {
    states(fx).last().copied()
}

#[derive(Debug, Clone, PartialEq)]
struct Rcpt {
    action_id: u64,
    epoch: u64,
    disposition: UiDisposition,
    retry_safe: bool,
    reason: Option<String>,
    ms: u32,
}

fn receipts(fx: &[Effect]) -> Vec<Rcpt> {
    ui(fx)
        .into_iter()
        .filter_map(|u| match u {
            UiEvent::Receipt {
                action_id,
                epoch,
                disposition,
                retry_safe,
                reason,
                ms,
            } => Some(Rcpt {
                action_id: *action_id,
                epoch: *epoch,
                disposition: *disposition,
                retry_safe: *retry_safe,
                reason: reason.clone(),
                ms: *ms,
            }),
            _ => None,
        })
        .collect()
}

/// The one receipt of this batch, which must be `NotDelivered` with the given reason.
fn one_not_delivered(fx: &[Effect], reason: &str) {
    let r = receipts(fx);
    assert_eq!(r.len(), 1, "expected one receipt, got {fx:?}");
    assert_eq!(r[0].disposition, UiDisposition::NotDelivered, "{fx:?}");
    assert_eq!(r[0].reason.as_deref(), Some(reason), "{fx:?}");
}

/// The late delivery of a voided Perform: exactly one receipt for `id` with reason
/// "interrupted", and nothing that touches the desktop (never a retry).
fn assert_interrupted(fx: &[Effect], id: u64) -> Rcpt {
    let r = receipts(fx);
    assert_eq!(
        r.len(),
        1,
        "a voided Perform's late delivery must still be reported once: {fx:?}"
    );
    assert_eq!(r[0].action_id, id, "{fx:?}");
    assert_eq!(r[0].reason.as_deref(), Some("interrupted"), "{fx:?}");
    assert_no_actions(fx);
    r[0].clone()
}

fn closed(fx: &[Effect]) -> Vec<(String, ConfirmOutcome)> {
    ui(fx)
        .into_iter()
        .filter_map(|u| {
            if let UiEvent::ConfirmClosed { id, outcome } = u {
                Some((id.clone(), *outcome))
            } else {
                None
            }
        })
        .collect()
}

fn not_understood(fx: &[Effect]) -> Vec<(String, bool)> {
    ui(fx)
        .into_iter()
        .filter_map(|u| {
            if let UiEvent::NotUnderstood { text, ambiguous } = u {
                Some((text.clone(), *ambiguous))
            } else {
                None
            }
        })
        .collect()
}

fn transcripts(fx: &[Effect]) -> Vec<(Option<u64>, String, TranscriptStage)> {
    ui(fx)
        .into_iter()
        .filter_map(|u| match u {
            UiEvent::Transcript {
                session,
                text,
                stage,
            } => Some((*session, text.clone(), *stage)),
            _ => None,
        })
        .collect()
}

/// Nothing that touches the desktop, the planner or the user's attention.
fn assert_no_actions(fx: &[Effect]) {
    for e in fx {
        assert!(
            !matches!(
                e,
                Effect::Perform { .. }
                    | Effect::AskConfirm(_)
                    | Effect::StartPlanner(_)
                    | Effect::TakeSnapshot { .. }
            ),
            "unexpected effect {e:?} in {fx:?}"
        );
    }
}

fn act(d: Delivery, v: VerifyOutcome) -> Actuation {
    Actuation {
        delivery: d,
        verify: v,
    }
}

fn speech_start(session: u64) -> Input {
    Input::Voice(SpeechEvent::SpeechStart {
        session,
        seq: 0,
        ts_ms: 0,
    })
}

fn final_text(session: u64, seq: u32, text: &str) -> Input {
    Input::Voice(SpeechEvent::Final {
        session,
        seq,
        ts_ms: 0,
        text: text.into(),
        stop_to_text_ms: None,
    })
}

fn partial(session: u64, seq: u32, committed: &str, tentative: &str) -> Input {
    Input::Voice(SpeechEvent::Partial {
        session,
        seq,
        ts_ms: 0,
        committed: committed.into(),
        tentative: tentative.into(),
    })
}

fn end(session: u64, seq: u32, reason: EndReason) -> Input {
    Input::Voice(SpeechEvent::End {
        session,
        seq,
        ts_ms: 0,
        reason,
    })
}

fn key_down(code: u16) -> UserInput {
    UserInput::Key {
        code,
        down: true,
        tagged: false,
    }
}

fn ra(action: Action, target: Option<NodeId>) -> ResolvedAction {
    ResolvedAction {
        action,
        target,
        pid: MAIL_PID,
        bundle_id: MAIL_BUNDLE.into(),
    }
}

fn combo(key: &str, cmd: bool) -> KeyCombo {
    KeyCombo {
        key: key.into(),
        cmd,
        ..Default::default()
    }
}

// Aliases only (clippy::type_complexity); no behaviour.
type AskCase<'a> = (&'a str, Box<dyn Fn() -> (Sim, ConfirmRequest)>);
type KeyCase<'a> = (
    Option<&'a str>,
    &'a str,
    bool,
    Option<&'a str>,
    Option<&'a str>,
);

// ---------------------------------------------------------------------------
// 1. The happy path: utterance -> snapshot -> resolve -> classify -> perform -> receipt
// ---------------------------------------------------------------------------

/// The executor performs before it goes on to the next effect, so an `acting` behind the perform would be seen only
/// once the click is over.
#[test]
fn the_ui_is_told_that_atlas_acts_before_the_action_begins() {
    let mut s = Sim::new();
    s.text("click Reply");
    let fx = s.snap();
    let acting = fx.iter().position(|e| {
        matches!(
            e,
            Effect::Ui(UiEvent::State {
                state: UiState::Acting,
                ..
            })
        )
    });
    let perform = fx.iter().position(|e| matches!(e, Effect::Perform { .. }));
    assert!(acting.is_some() && perform.is_some(), "{fx:?}");
    assert!(acting < perform, "{fx:?}");
}

#[test]
fn click_reply_takes_a_snapshot_then_performs_then_reports_verified() {
    let mut s = Sim::new();
    let fx = s.text("click Reply");
    assert_eq!(snapshot_requests(&fx), vec![&mail_app()]);
    assert!(
        !has_perform(&fx),
        "nothing may be performed before a snapshot exists"
    );
    assert_eq!(last_state(&fx), Some(UiState::Thinking));

    let reply = s.desk.id_of("Reply");
    let fx = s.snap();
    let snap = s.last_snapshot.clone().unwrap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::Press);
    assert_eq!(p[0].action.target, Some(reply));
    assert_eq!(p[0].action.pid, MAIL_PID);
    assert_eq!(p[0].action.bundle_id, MAIL_BUNDLE);
    assert_eq!(
        p[0].epoch,
        s.epoch.current(),
        "a Perform carries the epoch current at emission"
    );
    assert_eq!(
        p[0].anchor,
        &Some(anchor_of(&snap, reply)),
        "the executor re-checks the target against this anchor"
    );
    assert!(p[0].id >= 1);
    assert_eq!(last_state(&fx), Some(UiState::Acting));
    assert!(asks(&fx).is_empty());
    let id = p[0].id;

    s.advance(40);
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let r = receipts(&fx);
    assert_eq!(r.len(), 1, "{fx:?}");
    assert_eq!(r[0].action_id, id);
    assert_eq!(r[0].epoch, s.epoch.current().0);
    assert_eq!(r[0].disposition, UiDisposition::DeliveredVerified);
    assert!(!r[0].retry_safe);
    assert_eq!(r[0].reason, None);
    assert_eq!(
        r[0].ms, 40,
        "receipt ms is the time from Perform to Delivered"
    );
    assert_eq!(last_state(&fx), Some(UiState::Idle));
    assert!(!has_perform(&fx));
}

#[test]
fn the_receipt_follows_the_disposition_table() {
    use Delivery::*;
    use VerifyOutcome::*;
    let table = [
        (Sent, Verified, UiDisposition::DeliveredVerified, false),
        (
            SentUncertain,
            Verified,
            UiDisposition::DeliveredVerified,
            false,
        ),
        (Sent, NoEvidence, UiDisposition::DeliveredUnverified, false),
        (
            SentUncertain,
            NoEvidence,
            UiDisposition::DeliveredUnverified,
            false,
        ),
        (
            NotPerformed(AxErr::ActionUnsupported),
            NoEvidence,
            UiDisposition::NotDelivered,
            true,
        ),
        (
            Refused(RefuseReason::StaleRef),
            NoEvidence,
            UiDisposition::NotDelivered,
            true,
        ),
        (
            Refused(RefuseReason::SecureField),
            NoEvidence,
            UiDisposition::NotDelivered,
            true,
        ),
    ];
    for (d, v, want, retry) in table {
        let mut s = Sim::new();
        let id = s.run_to_perform("click Reply");
        let fx = s.deliver(id, d, v);
        let r = receipts(&fx);
        assert_eq!(r.len(), 1, "{d:?}/{v:?}: {fx:?}");
        assert_eq!(r[0].disposition, want, "{d:?}/{v:?}");
        assert_eq!(r[0].retry_safe, retry, "{d:?}/{v:?}");
        if want == UiDisposition::NotDelivered {
            assert!(r[0].reason.is_some(), "a NotDelivered receipt says why");
        }
        assert_eq!(last_state(&fx), Some(UiState::Idle));
    }
}

#[test]
fn a_secure_input_refusal_reads_secure_input_not_user_active() {
    // Secure Event Input is not the user taking over; the receipt (what the person and the
    // planner read) names it, and a real user takeover keeps its own code.
    for (d, want) in [
        (Delivery::Refused(RefuseReason::SecureInput), "secure_input"),
        (
            Delivery::Refused(RefuseReason::UserActive),
            "refused_user_active",
        ),
    ] {
        let mut s = Sim::new();
        let id = s.run_to_perform("click Reply");
        let fx = s.deliver(id, d, VerifyOutcome::NoEvidence);
        let r = receipts(&fx);
        assert_eq!(r.len(), 1, "{d:?}: {fx:?}");
        assert_eq!(r[0].disposition, UiDisposition::NotDelivered, "{d:?}");
        assert_eq!(r[0].reason.as_deref(), Some(want), "{d:?}");
    }
}

#[test]
fn a_delivery_for_an_unknown_id_or_a_second_delivery_emits_nothing() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    assert!(s
        .deliver(id + 1, Delivery::Sent, VerifyOutcome::Verified)
        .is_empty());
    assert!(s
        .deliver(0, Delivery::Sent, VerifyOutcome::Verified)
        .is_empty());
    assert_eq!(
        receipts(&s.deliver(id, Delivery::Sent, VerifyOutcome::Verified)).len(),
        1
    );
    assert!(
        s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence)
            .is_empty(),
        "a delivery is reported once"
    );
}

#[test]
fn a_delivery_with_nothing_in_flight_emits_nothing() {
    let mut s = Sim::new();
    assert!(s
        .deliver(1, Delivery::Sent, VerifyOutcome::Verified)
        .is_empty());
}

#[test]
fn the_next_utterance_takes_a_new_snapshot_even_when_the_old_one_is_young() {
    // Our own click changed the screen: the snapshot it was based on is spent.
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.advance(20);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(20);
    let fx = s.text("click Get Mail");
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    assert!(!has_perform(&fx));
}

#[test]
fn each_command_gets_a_larger_epoch_and_a_new_action_id() {
    let mut s = Sim::new();
    let first = s.run_to_perform("click Reply");
    let e1 = s.epoch.current();
    s.deliver(first, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(100);
    s.text("click Get Mail");
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1);
    assert!(p[0].id > first, "ids are never reused");
    assert!(p[0].epoch > e1, "a new utterance is a new epoch");
    assert_eq!(p[0].epoch, s.epoch.current());
}

// ---------------------------------------------------------------------------
// 2. Voice: prefetch, freshness of the prefetched snapshot
// ---------------------------------------------------------------------------

#[test]
fn speech_start_without_a_known_app_listens_and_prefetches_nothing() {
    let mut s = Sim::bare(allowing(MAIL_BUNDLE));
    let fx = s.step(speech_start(1));
    assert!(snapshot_requests(&fx).is_empty());
    assert_eq!(last_state(&fx), Some(UiState::Listening));
}

#[test]
fn a_final_uses_the_fresh_prefetched_snapshot_without_a_new_one() {
    let mut s = Sim::new();
    s.step(speech_start(1));
    let e_after_start = s.epoch.current();
    let fx = s.snap();
    assert!(!has_perform(&fx), "a prefetch alone does nothing");
    s.advance(600);
    let fx = s.step(final_text(1, 3, "click reply."));
    assert!(
        snapshot_requests(&fx).is_empty(),
        "the prefetched snapshot is fresh: {fx:?}"
    );
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::Press);
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Reply")));
    // The speech start cancels nothing, the final is what bumps (once).
    assert!(p[0].epoch > e_after_start);
    assert_eq!(p[0].epoch, s.epoch.current());
}

#[test]
fn a_prefetched_snapshot_is_usable_up_to_2000_ms_and_stale_after() {
    for (wait, reuse) in [(2_000u64, true), (2_001, false)] {
        let mut s = Sim::new();
        s.step(speech_start(1));
        s.snap(); // taken_ms = 1000
        s.advance(wait);
        let fx = s.step(final_text(1, 2, "click Reply"));
        assert_eq!(has_perform(&fx), reuse, "wait {wait}: {fx:?}");
        assert_eq!(
            snapshot_requests(&fx).len(),
            usize::from(!reuse),
            "wait {wait}: {fx:?}"
        );
    }
}

#[test]
fn an_unexpected_window_after_the_prefetch_forces_a_new_snapshot_before_performing() {
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.snap(); // taken at 1000
    s.advance(100);
    s.step(Input::Desk(DeskEvent::WindowCreated {
        pid: MAIL_PID,
        at_ms: s.now,
    }));
    s.advance(100);
    let fx = s.step(final_text(1, 2, "click Reply"));
    assert!(
        !has_perform(&fx),
        "the screen changed after the snapshot: {fx:?}"
    );
    assert_eq!(snapshot_requests(&fx).len(), 1);
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_change_between_asking_for_the_snapshot_and_getting_it_forces_a_retake() {
    let mut s = Sim::new();
    s.text("click Reply"); // TakeSnapshot at 1000
    s.advance(10);
    s.step(Input::Desk(DeskEvent::WindowCreated {
        pid: MAIL_PID,
        at_ms: 1_010,
    }));
    let fx = s.snap_taken_at(1_005); // the read began before the window appeared
    assert!(!has_perform(&fx), "{fx:?}");
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "a retake, not a perform: {fx:?}"
    );
    s.advance(20);
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn caret_moves_and_other_apps_do_not_make_a_snapshot_stale() {
    for ev in [
        DeskEvent::SelectedText {
            pid: MAIL_PID,
            at_ms: 1_050,
        },
        DeskEvent::WindowCreated {
            pid: 200,
            at_ms: 1_050,
        },
        DeskEvent::Value {
            pid: 200,
            el_hash: 0,
            at_ms: 1_050,
        },
    ] {
        let mut s = Sim::new();
        s.text("click Reply");
        s.step(Input::Desk(ev.clone()));
        s.advance(100);
        let fx = s.snap_taken_at(1_000);
        assert_eq!(performs(&fx).len(), 1, "{ev:?}: {fx:?}");
    }
}

#[test]
fn an_event_older_than_the_snapshot_does_not_make_it_stale() {
    let mut s = Sim::new();
    s.step(Input::Desk(DeskEvent::WindowClosed {
        pid: MAIL_PID,
        at_ms: 900,
    }));
    s.text("click Reply");
    let fx = s.snap(); // taken at 1000, after the event
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_snapshot_that_keeps_going_stale_ends_in_a_not_fresh_receipt_after_a_few_tries() {
    let mut s = Sim::new();
    let mut fx = s.text("click Reply");
    let mut requests = 0;
    while !snapshot_requests(&fx).is_empty() {
        requests += 1;
        assert!(requests <= 3, "at most the first take and two retakes");
        let at = s.now;
        s.step(Input::Desk(DeskEvent::WindowCreated {
            pid: MAIL_PID,
            at_ms: at + 5,
        }));
        fx = s.snap_taken_at(at);
        assert!(!has_perform(&fx), "{fx:?}");
        s.advance(10);
    }
    one_not_delivered(&fx, "not_fresh");
    assert_eq!(last_state(&fx), Some(UiState::Idle));
}

#[test]
fn a_session_joined_mid_way_just_works_without_a_speech_start() {
    let mut s = Sim::new();
    let fx = s.step(final_text(9, 4, "click Reply"));
    assert_eq!(snapshot_requests(&fx).len(), 1);
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1);
}

#[test]
fn a_final_without_a_speech_start_cancels_an_in_flight_turn() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    let e = s.epoch.current();
    s.step(final_text(9, 4, "click Get Mail"));
    assert!(s.epoch.current() > e, "a new utterance is a new epoch");
    // The late delivery is reported as interrupted.
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_interrupted(&fx, id);
}

#[test]
fn trouble_with_the_microphone_is_said_and_changes_nothing() {
    let mut s = Sim::new();
    let fx = s.step(Input::Voice(SpeechEvent::Error {
        session: None,
        seq: 0,
        ts_ms: 0,
        code: "x".into(),
        message: "The microphone is used by another app.".into(),
    }));
    assert_no_actions(&fx);
    assert!(states(&fx).is_empty(), "{fx:?}");
    assert!(
        fx.iter().any(|e| matches!(e, Effect::Ui(UiEvent::Say { text, .. }) if text.contains("used by another"))),
        "{fx:?}"
    );
}

#[test]
fn three_minutes_of_speech_are_no_failure_and_their_words_count() {
    let mut s = Sim::new();
    s.step(speech_start(1));
    let fx = s.step(Input::Voice(SpeechEvent::Error {
        session: Some(1),
        seq: 1,
        ts_ms: 0,
        code: "limit".into(),
        message: "Atlas listens for three minutes at most.".into(),
    }));
    assert!(
        matches!(&fx[..], [Effect::Ui(UiEvent::Say { text, kind: SayKind::Say })] if text.contains("three minutes")),
        "{fx:?}"
    );
    s.step(final_text(1, 2, "click Reply"));
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_session_end_while_listening_goes_back_to_idle() {
    for reason in [EndReason::Cancel, EndReason::Empty, EndReason::Error] {
        let mut s = Sim::new();
        s.step(speech_start(1));
        let fx = s.step(end(1, 1, reason));
        assert_eq!(last_state(&fx), Some(UiState::Idle), "{reason:?}");
        assert_no_actions(&fx);
    }
}

#[test]
fn a_session_end_does_not_disturb_a_turn_in_progress() {
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.snap();
    s.step(final_text(1, 2, "click Reply"));
    let fx = s.step(end(1, 3, EndReason::Final));
    assert!(
        states(&fx).is_empty(),
        "the Perform is in flight, the state stays Acting: {fx:?}"
    );
    assert_no_actions(&fx);
}

#[test]
fn partials_finals_and_typed_text_become_transcript_events() {
    let mut s = Sim::new();
    let fx = s.step(partial(4, 1, "click ", "Rep"));
    assert_eq!(
        transcripts(&fx),
        vec![(Some(4), "click Rep".to_string(), TranscriptStage::Partial)]
    );
    assert_no_actions(&fx);

    let fx = s.step(final_text(4, 2, "  click Reply  "));
    assert!(
        transcripts(&fx).contains(&(Some(4), "click Reply".to_string(), TranscriptStage::Final)),
        "{fx:?}"
    );

    let mut t = Sim::new();
    let fx = t.text("  click Reply ");
    assert!(
        transcripts(&fx).contains(&(None, "click Reply".to_string(), TranscriptStage::Typed)),
        "{fx:?}"
    );
}

#[test]
fn empty_and_blank_utterances_are_ignored_completely() {
    let mut s = Sim::new();
    for t in ["", "   ", "\n\t "] {
        assert!(s.text(t).is_empty(), "{t:?}");
        assert!(s.step(final_text(1, 1, t)).is_empty(), "{t:?}");
    }
}

#[test]
fn the_voice_chip_follows_the_bus_status() {
    let table = [
        (VoiceState::Absent, VoiceState::Absent),
        (VoiceState::Connected, VoiceState::Connected),
    ];
    for (bus, want) in table {
        let mut s = Sim::new();
        let fx = s.step(Input::VoiceStatus(bus));
        let got: Vec<VoiceState> = ui(&fx)
            .into_iter()
            .filter_map(|u| {
                if let UiEvent::State { voice, .. } = u {
                    Some(*voice)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(got.last(), Some(&want), "{bus:?}: {fx:?}");
        assert_no_actions(&fx);
    }
}

#[test]
fn typed_commands_work_while_the_voice_is_absent() {
    let mut s = Sim::new();
    s.step(Input::VoiceStatus(VoiceState::Absent));
    let id = s.run_to_perform("click Reply");
    assert!(id >= 1);
}

// ---------------------------------------------------------------------------
// 3. Resolution outcomes that are not a local action
// ---------------------------------------------------------------------------

#[test]
fn a_click_on_nothing_in_the_element_table_goes_to_the_planner() {
    // "click 3, plus, 4, equals in the calculator" said "Didn't catch that". The
    // table misses web content, icons and canvases, and free speech is not the grammar: the planner
    // has the screenshot and may still find it.
    let mut s = Sim::new();
    s.text("click banana");
    let fx = s.snap();
    assert!(not_understood(&fx).is_empty(), "{fx:?}");
    assert!(!has_perform(&fx));
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    assert_eq!(starts[0].msg, "click banana");
    assert_eq!(last_state(&fx), Some(UiState::Thinking));
}

#[test]
fn unicode_utterances_reach_the_planner_intact() {
    let mut s = Sim::new();
    s.text("click Résumé 🙂 日本語");
    let fx = s.snap();
    assert_eq!(planner_starts(&fx)[0].msg, "click Résumé 🙂 日本語");
}

#[test]
fn two_matching_buttons_are_ambiguous_and_nothing_is_clicked() {
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[
        ("AXButton", "Reply"),
        ("AXButton", "Reply"),
        ("AXButton", "Send"),
    ]);
    s.text("click Reply");
    let fx = s.snap();
    assert_eq!(not_understood(&fx), vec![("click Reply".to_string(), true)]);
    assert_no_actions(&fx);
    assert_eq!(last_state(&fx), Some(UiState::Idle));
}

#[test]
fn a_multi_step_request_is_handed_to_the_planner_with_the_fresh_snapshot() {
    let mut s = Sim::new();
    let said = "open TextEdit, create a new document and then type hello world";
    s.text(said);
    let fx = s.snap();
    let snap = s.last_snapshot.clone().unwrap();
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    assert_eq!(starts[0].msg, said);
    assert_eq!(starts[0].model, PlannerModel::Haiku);
    assert_eq!(starts[0].epoch, s.epoch.current());
    assert_eq!(starts[0].snapshot, snap);
    assert_eq!(s.planner.started.len(), 1, "the port received it");
    assert_eq!(s.planner.started[0].msg, said);
    assert!(!has_perform(&fx));
    assert!(asks(&fx).is_empty());
    assert!(
        not_understood(&fx).is_empty(),
        "a planner hand-off is not a failure"
    );
    assert_eq!(last_state(&fx), Some(UiState::Thinking));
}

#[test]
fn a_very_long_utterance_does_not_panic_and_is_never_performed_locally() {
    let mut s = Sim::new();
    let long = "word ".repeat(6_000);
    s.text(&long);
    let fx = s.snap();
    assert!(!has_perform(&fx));
}

#[test]
fn a_new_utterance_cancels_an_active_planner_turn_once() {
    let mut s = Sim::new();
    s.text("open Notes and then type hi");
    s.snap();
    assert_eq!(s.planner.started.len(), 1);
    let fx = s.text("click Reply");
    assert!(has_cancel_planner(&fx), "{fx:?}");
    assert_eq!(s.planner.cancels, 1);
}

#[test]
fn a_planner_that_finished_is_not_cancelled_again() {
    let mut s = Sim::new();
    s.text("open Notes and then type hi");
    s.snap();
    s.planner_done();
    let fx = s.text("click Reply");
    assert!(!has_cancel_planner(&fx), "{fx:?}");
    assert_eq!(s.planner.cancels, 0);
}

#[test]
fn a_spoken_new_command_cancels_an_active_planner_turn() {
    // Was `speech_start_cancels_...`: the final decides, not the speech start.
    let mut s = Sim::new();
    s.text("open Notes and then type hi");
    s.snap();
    assert!(!has_cancel_planner(&s.step(speech_start(2))));
    let fx = s.step(final_text(2, 1, "click Reply"));
    assert!(has_cancel_planner(&fx), "{fx:?}");
}

#[test]
fn no_frontmost_app_is_a_receipt_not_a_crash() {
    let mut s = Sim::bare(allowing(MAIL_BUNDLE));
    let fx = s.text("click Reply");
    assert_no_actions(&fx);
    one_not_delivered(&fx, "no_target_app");
}

#[test]
fn snapshot_failures_end_the_turn_without_performing() {
    let mut s = Sim::new();
    s.text("click Reply");
    let req = s.last_req;
    let fx = s.step(Input::Snapshot {
        req,
        result: Err(SnapshotError::NoPermission),
    });
    assert_no_actions(&fx);
    one_not_delivered(&fx, "no_permission");
    assert_eq!(last_state(&fx), Some(UiState::NeedsPermission));

    let mut s = Sim::new();
    s.text("click Reply");
    let req = s.last_req;
    let fx = s.step(Input::Snapshot {
        req,
        result: Err(SnapshotError::Failed("app gone".into())),
    });
    assert_no_actions(&fx);
    one_not_delivered(&fx, "snapshot_failed");
}

#[test]
fn a_snapshot_nobody_asked_for_changes_nothing() {
    let mut s = Sim::new();
    let fx = s.snap();
    assert_no_actions(&fx);
    let req = s.last_req;
    let fx = s.step(Input::Snapshot {
        req,
        result: Err(SnapshotError::Failed("x".into())),
    });
    assert_no_actions(&fx);
    assert!(receipts(&fx).is_empty());
}

// ---------------------------------------------------------------------------
// 4. Safety gates before any Perform
// ---------------------------------------------------------------------------

#[test]
fn a_denied_app_is_blocked_without_asking() {
    let mut p = AppPolicy::default();
    p.deny(MAIL_BUNDLE);
    let mut s = Sim::with_policy(p);
    let fx = s.text("click Reply");
    assert_no_actions(&fx);
    one_not_delivered(&fx, "blocked_denied_app");
}

fn other_app() -> AppRef {
    AppRef {
        pid: 77,
        bundle_id: "com.example.Other".into(),
        name: "Other".into(),
    }
}

#[test]
fn an_unknown_app_does_not_ask_for_a_plain_press_but_still_asks_for_a_consequential_one() {
    let mut s = Sim::with_policy(AppPolicy::default());
    s.text("click Reply");
    let fx = s.snap();
    assert!(asks(&fx).is_empty(), "{fx:?}");
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");

    let mut s = Sim::with_policy(AppPolicy::default());
    let req = s.run_to_ask("click Send");
    assert_eq!(req.reason, "lexicon");
    assert_eq!(req.app, "Mail");
    assert!(req.summary.contains("Send"), "{}", req.summary);
}

// ---------------------------------------------------------------------------
// 5. Confirmations
// ---------------------------------------------------------------------------

#[test]
fn click_send_asks_and_does_not_perform() {
    let mut s = Sim::new();
    s.text("click Send");
    let fx = s.snap();
    assert!(!has_perform(&fx), "{fx:?}");
    let a = asks(&fx);
    assert_eq!(a.len(), 1, "{fx:?}");
    let r = a[0];
    assert!(!r.id.is_empty());
    assert_eq!(r.reason, "lexicon");
    assert_eq!(r.detail.as_deref(), Some("send"));
    assert!(
        r.summary.contains("Send"),
        "the sheet names what will be pressed: {}",
        r.summary
    );
    assert_eq!(r.app, "Mail");
    assert_eq!(r.expires_at_ms, s.now + CONFIRM_TTL_MS);
    assert_eq!(last_state(&fx), Some(UiState::Confirming));
    assert!(s.rt.is_pending(&r.id, s.now));
}

#[test]
fn deny_sends_nothing_and_says_why() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let fx = s.confirm(&req.id, ConfirmAnswer::Deny);
    assert!(!has_perform(&fx), "{fx:?}");
    one_not_delivered(&fx, "denied");
    assert_eq!(closed(&fx), vec![(req.id.clone(), ConfirmOutcome::Denied)]);
    assert_eq!(last_state(&fx), Some(UiState::Idle));
    assert!(!s.rt.is_pending(&req.id, s.now));
}

#[test]
fn once_performs_the_approved_click_and_reports_it() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let send = s.desk.id_of("Send");
    s.advance(500);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Approved)]
    );
    assert!(asks(&fx).is_empty(), "an approval is not asked twice");
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::Press);
    assert_eq!(p[0].action.target, Some(send));
    assert_eq!(p[0].epoch, s.epoch.current());
    assert!(p[0].anchor.is_some());
    assert_eq!(last_state(&fx), Some(UiState::Acting));
    let id = p[0].id;
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_eq!(
        receipts(&fx)[0].disposition,
        UiDisposition::DeliveredVerified
    );
}

#[test]
fn an_answer_is_good_once_a_replay_or_unknown_id_emits_nothing() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    assert!(s.confirm("no-such-id", ConfirmAnswer::Once).is_empty());
    assert!(s.confirm("", ConfirmAnswer::Once).is_empty());
    assert!(
        s.rt.is_pending(&req.id, s.now),
        "a wrong id must not disturb the real one"
    );
    assert_eq!(performs(&s.confirm(&req.id, ConfirmAnswer::Once)).len(), 1);
    assert!(
        s.confirm(&req.id, ConfirmAnswer::Once).is_empty(),
        "approved twice must not perform twice"
    );
    assert!(s.confirm(&req.id, ConfirmAnswer::Deny).is_empty());
}

#[test]
fn a_denied_confirmation_cannot_be_approved_afterwards() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.confirm(&req.id, ConfirmAnswer::Deny);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert!(fx.is_empty(), "{fx:?}");
}

#[test]
fn a_confirmation_times_out_as_a_deny() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.advance(CONFIRM_TTL_MS - 1);
    let fx = s.step(Input::Tick);
    assert!(receipts(&fx).is_empty(), "not yet: {fx:?}");
    assert!(s.rt.is_pending(&req.id, s.now));
    s.advance(1);
    let fx = s.step(Input::Tick);
    one_not_delivered(&fx, "confirm_timeout");
    assert_eq!(closed(&fx), vec![(req.id.clone(), ConfirmOutcome::Expired)]);
    assert_eq!(last_state(&fx), Some(UiState::Idle));
    assert_no_actions(&fx);
    assert!(!s.rt.is_pending(&req.id, s.now));
    // The user clicks Approve a moment too late.
    s.advance(5);
    assert!(s.confirm(&req.id, ConfirmAnswer::Once).is_empty());
}

#[test]
fn an_answer_after_the_deadline_is_refused_even_if_no_tick_collected_it_yet() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.advance(CONFIRM_TTL_MS + 1);
    assert!(!s.rt.is_pending(&req.id, s.now));
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert!(!has_perform(&fx), "{fx:?}");
}

/// What a voice or typed answer did: runs the inputs, then, when the runtime wants a fresh look before it acts
/// (the approval is re-bound to a new snapshot), answers it. Returns every effect.
fn say_and_settle(s: &mut Sim, seq: &[Input]) -> Vec<Effect> {
    let mut fx = vec![];
    for i in seq {
        fx.extend(s.step(i.clone()));
    }
    if !has_perform(&fx) && !snapshot_requests(&fx).is_empty() {
        fx.extend(s.snap());
    }
    fx
}

/// The ways of saying yes: typed, and spoken the way the voice events deliver it (speech_start -> final -> end).
fn yes_phrases() -> Vec<(&'static str, bool)> {
    // (phrase, spoken)
    let mut v = vec![];
    for p in [
        "yes",
        "yeah",
        "yep",
        "go ahead",
        "do it",
        "Yes.",
        "Yeah, go ahead.",
        "ok",
        "sure",
        "yes please",
        "send it",
        "Send it.",
    ] {
        v.push((p, false));
        v.push((p, true));
    }
    v
}

fn as_inputs(phrase: &str, spoken: bool, session: u64) -> Vec<Input> {
    if spoken {
        vec![
            speech_start(session),
            final_text(session, 2, phrase),
            end(session, 3, EndReason::Final),
        ]
    } else {
        vec![Input::Text(phrase.into())]
    }
}

#[test]
fn a_spoken_or_typed_yes_approves_the_pending_confirmation_of_every_kind() {
    // (how the confirmation arises)
    let cases: Vec<AskCase> = vec![
        (
            "lexicon",
            Box::new(|| {
                let mut s = Sim::new();
                let r = s.run_to_ask("click Send");
                (s, r)
            }),
        ),
        (
            "lexicon in an app on neither list",
            Box::new(|| {
                let mut s = Sim::with_policy(AppPolicy::default());
                let r = s.run_to_ask("click Send");
                (s, r)
            }),
        ),
        (
            "key combo",
            Box::new(|| {
                let mut s = Sim::new();
                // cmd+return sends.
                s.do_action(ra(Action::Key(combo("return", true)), None));
                let fx = s.snap();
                let r = asks(&fx)[0].clone();
                (s, r)
            }),
        ),
        // cmd+enter is another chord that sends.
        (
            "send chord",
            Box::new(|| {
                let mut s = Sim::new();
                s.do_action(ra(Action::Key(combo("return", true)), None));
                let fx = s.snap();
                let r = asks(&fx)[0].clone();
                (s, r)
            }),
        ),
    ];
    for (name, make) in cases {
        for (n, (phrase, spoken)) in yes_phrases().into_iter().enumerate() {
            let (mut s, req) = make();
            let fx = say_and_settle(&mut s, &as_inputs(phrase, spoken, 20 + n as u64));
            assert_eq!(
                closed(&fx),
                vec![(req.id.clone(), ConfirmOutcome::Approved)],
                "{name}: {phrase:?} spoken={spoken}: {fx:?}"
            );
            assert_eq!(
                performs(&fx).len(),
                1,
                "{name}: {phrase:?} spoken={spoken} must approve exactly once: {fx:?}"
            );
            assert!(!s.rt.is_pending(&req.id, s.now), "{name}: {phrase:?}");
            // Approved once: a second yes (or a late button answer) does nothing more.
            let again = s.step(Input::Text("yes".into()));
            assert!(
                !has_perform(&again) && receipts(&again).is_empty(),
                "{name}: {phrase:?}: {again:?}"
            );
            assert!(
                s.confirm(&req.id, ConfirmAnswer::Once).is_empty(),
                "{name}: an answered ask cannot be answered twice"
            );
        }
    }
}

#[test]
fn a_voice_approval_performs_the_action_that_was_asked_about() {
    let mut s = Sim::new();
    let _req = s.run_to_ask("click Send");
    let fx = say_and_settle(&mut s, &as_inputs("yes", true, 3));
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Send")));
    assert_eq!(p[0].action.action, Action::Press);
    assert_eq!(
        p[0].epoch,
        s.epoch.current(),
        "performed in the epoch that is current after the speech"
    );
}

#[test]
fn send_it_approves_only_while_something_waits() {
    // With a confirmation pending it is a yes.
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let fx = say_and_settle(&mut s, &[Input::Text("send it".into())]);
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Approved)],
        "{fx:?}"
    );
    // With nothing pending it is an ordinary command: it goes to the planner / resolver, not swallowed.
    let mut s = Sim::new();
    let fx = s.step(Input::Text("send it".into()));
    assert!(closed(&fx).is_empty());
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "it began a turn (a snapshot for the planner/resolver): {fx:?}"
    );
}

#[test]
fn a_yes_with_two_confirmations_pending_approves_neither() {
    let mut s = Sim::new();
    let first = s.run_to_ask("click Send");
    // A second ask for the same sheet (as `do_action` from a producer would make): cmd+return sends.
    s.do_action(ra(Action::Key(combo("return", true)), None));
    let fx = s.snap();
    let second = asks(&fx)[0].clone();
    assert_ne!(first.id, second.id);
    let fx = s.step(Input::Text("yes".into()));
    assert!(
        !has_perform(&fx) && closed(&fx).is_empty(),
        "a yes would be a guess: {fx:?}"
    );
    assert!(s.rt.is_pending(&first.id, s.now) && s.rt.is_pending(&second.id, s.now));
    // "no" denies them all.
    let fx = s.step(Input::Text("no".into()));
    assert_eq!(closed(&fx).len(), 2, "{fx:?}");
}

/// Approve a confirmation with `Once`; when the runtime wants a fresh look first, answer it.
fn approve(s: &mut Sim, id: &str) -> Vec<Effect> {
    let fx = s.confirm(id, ConfirmAnswer::Once);
    if has_perform(&fx) {
        return fx;
    }
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "an approval performs at once or re-snapshots first: {fx:?}"
    );
    s.snap()
}

#[test]
fn a_yes_with_nothing_to_confirm_does_nothing() {
    let mut s = Sim::new();
    for i in [Input::Text("yes".into()), final_text(1, 1, "go ahead")] {
        let fx = s.step(i);
        assert_no_actions(&fx);
        assert!(receipts(&fx).is_empty());
    }
}

#[test]
fn a_spoken_no_denies_the_pending_confirmation() {
    // REWRITTEN: the spoken forms go speech_start -> final, and the sheet must still be
    // there when the final arrives; it is denied (reason "denied"), never "cancelled".
    let typed = [
        vec![Input::Text("no".into())],
        vec![Input::Text("nope".into())],
        vec![Input::Text("don't".into())],
        vec![Input::Text("Don't do it.".into())],
        vec![Input::Text("do not".into())],
    ];
    let spoken = [
        vec![speech_start(3), final_text(3, 1, "No thanks.")],
        vec![speech_start(4), final_text(4, 1, "no")],
        vec![speech_start(5), final_text(5, 1, "Don't.")],
        vec![speech_start(6), final_text(6, 1, "don't do it")],
    ];
    for seq in typed.into_iter().chain(spoken) {
        let mut s = Sim::new();
        let req = s.run_to_ask("click Send");
        let mut fx = vec![];
        for i in &seq {
            fx.extend(s.step(i.clone()));
        }
        assert!(!has_perform(&fx), "{seq:?}");
        one_not_delivered(&fx, "denied");
        assert_eq!(
            closed(&fx),
            vec![(req.id.clone(), ConfirmOutcome::Denied)],
            "{seq:?}"
        );
        assert!(!s.rt.is_pending(&req.id, s.now));
        assert!(
            s.confirm(&req.id, ConfirmAnswer::Once).is_empty(),
            "a denied sheet cannot be approved afterwards"
        );
    }
}

#[test]
fn an_unrelated_utterance_denies_the_pending_confirmation_and_runs_as_a_new_command() {
    // The safer of the two readings: the old ask is voided (never approved) and the new words are classified from
    // scratch, so a risky new command asks again.
    for spoken in [false, true] {
        let mut s = Sim::new();
        let req = s.run_to_ask("click Send");
        let fx = say_and_settle(&mut s, &as_inputs("click Get Mail", spoken, 40));
        assert_eq!(
            closed(&fx),
            vec![(req.id.clone(), ConfirmOutcome::Cancelled)],
            "spoken={spoken}: {fx:?}"
        );
        one_not_delivered_in(&fx, "cancelled");
        let p = performs(&fx);
        assert_eq!(p.len(), 1, "the new command runs: {fx:?}");
        assert_eq!(
            p[0].action.target,
            Some(s.desk.id_of("Get Mail")),
            "not the old Send"
        );
        assert!(
            s.confirm(&req.id, ConfirmAnswer::Once).is_empty(),
            "the old ask cannot be approved afterwards"
        );
    }
    // A new risky command asks again instead of inheriting the old approval.
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.step(Input::Text("click Send".into()));
    let fx = s.snap();
    assert!(!has_perform(&fx), "{fx:?}");
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    assert_ne!(asks(&fx)[0].id, req.id);
}

#[test]
fn a_no_with_nothing_pending_does_nothing() {
    let mut s = Sim::new();
    let fx = s.text("no");
    assert_no_actions(&fx);
    assert!(receipts(&fx).is_empty());
}

// `speaking_anything_new_voids_the_pending_confirmation` asserted that a
// bare speech_start cancels the sheet. A speech_start only says that somebody started talking; the
// sheet is voided when the final turns out to be a new command (next two tests).
#[test]
fn speech_start_keeps_the_pending_confirmation_and_it_can_still_be_approved() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let fx = s.step(speech_start(5));
    assert!(
        s.rt.is_pending(&req.id, s.now),
        "the user may be saying yes, no or something else"
    );
    assert!(closed(&fx).is_empty(), "{fx:?}");
    assert!(
        receipts(&fx).is_empty(),
        "nothing is cancelled by a speech_start: {fx:?}"
    );
    assert_eq!(last_state(&fx), Some(UiState::Listening));
    let fx = approve(&mut s, &req.id);
    let p = performs(&fx);
    assert_eq!(
        p.len(),
        1,
        "the approval still works while the user is talking: {fx:?}"
    );
    assert_eq!(
        p[0].epoch,
        s.epoch.current(),
        "performed in the epoch that is current now"
    );
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Send")));
}

#[test]
fn a_speech_that_ends_without_a_final_leaves_the_sheet_alone() {
    for reason in [EndReason::Cancel, EndReason::Empty, EndReason::Error] {
        let mut s = Sim::new();
        let req = s.run_to_ask("click Send");
        s.step(speech_start(5));
        let fx = s.step(end(5, 1, reason));
        assert!(s.rt.is_pending(&req.id, s.now), "{reason:?}");
        assert!(
            closed(&fx).is_empty() && receipts(&fx).is_empty(),
            "{reason:?}: {fx:?}"
        );
        assert_eq!(
            last_state(&fx),
            Some(UiState::Confirming),
            "{reason:?}: the UI goes back to the sheet"
        );
    }
}

#[test]
fn a_final_that_is_a_new_command_voids_the_pending_confirmation() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let fx = s.step(speech_start(5));
    assert!(closed(&fx).is_empty(), "not yet: {fx:?}");
    let fx = s.step(final_text(5, 2, "click Get Mail"));
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Cancelled)],
        "{fx:?}"
    );
    one_not_delivered_in(&fx, "cancelled");
    assert!(!s.rt.is_pending(&req.id, s.now));
    assert!(
        s.confirm(&req.id, ConfirmAnswer::Once).is_empty(),
        "a late approval of a cancelled ask is refused"
    );
}

#[test]
fn a_spoken_stop_voids_the_pending_confirmation() {
    for said in ["stop", "never mind", "cancel", "stop it"] {
        let mut s = Sim::new();
        let req = s.run_to_ask("click Send");
        s.step(speech_start(5));
        let fx = s.step(final_text(5, 2, said));
        assert_eq!(
            closed(&fx),
            vec![(req.id.clone(), ConfirmOutcome::Cancelled)],
            "{said}: {fx:?}"
        );
        assert!(s.confirm(&req.id, ConfirmAnswer::Once).is_empty(), "{said}");
    }
}

#[test]
fn a_second_speech_start_does_not_cancel_the_sheet_either() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    for session in 5..9 {
        s.step(speech_start(session));
        s.step(end(session, 1, EndReason::Cancel));
        assert!(s.rt.is_pending(&req.id, s.now), "session {session}");
    }
    assert_eq!(performs(&approve(&mut s, &req.id)).len(), 1);
}

#[test]
fn the_sheet_still_times_out_while_the_user_is_talking() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.step(speech_start(5));
    s.advance(CONFIRM_TTL_MS);
    let fx = s.step(Input::Tick);
    one_not_delivered(&fx, "confirm_timeout");
    assert_eq!(closed(&fx), vec![(req.id.clone(), ConfirmOutcome::Expired)]);
}

/// The batch holds a receipt with this reason (it may hold others, e.g. the new turn's).
fn one_not_delivered_in(fx: &[Effect], reason: &str) {
    let hits = receipts(fx)
        .into_iter()
        .filter(|r| r.reason.as_deref() == Some(reason))
        .count();
    assert_eq!(hits, 1, "expected one {reason:?} receipt in {fx:?}");
}

#[test]
fn a_new_typed_command_voids_the_pending_confirmation() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let fx = s.text("click Get Mail");
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Cancelled)]
    );
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert!(fx.is_empty(), "{fx:?}");
}

#[test]
fn stop_voids_the_turn_and_the_confirmation_but_is_not_absorbing() {
    for stop in [
        Input::Stop,
        Input::Text("stop".into()),
        Input::Text("never mind".into()),
        Input::Text("cancel".into()),
        Input::Text("hold on".into()),
    ] {
        let mut s = Sim::new();
        let req = s.run_to_ask("click Send");
        let e = s.epoch.current();
        let fx = s.step(stop.clone());
        assert!(s.epoch.current() > e, "{stop:?}");
        assert_eq!(
            closed(&fx),
            vec![(req.id.clone(), ConfirmOutcome::Cancelled)],
            "{stop:?}"
        );
        assert_eq!(last_state(&fx), Some(UiState::Idle), "{stop:?}");
        assert!(
            !s.kill.load(Ordering::SeqCst),
            "{stop:?}: a stop is not a kill"
        );
        assert!(s.confirm(&req.id, ConfirmAnswer::Once).is_empty());
        // Next command works.
        s.advance(10);
        let fx = s.text("click Reply");
        assert_eq!(snapshot_requests(&fx).len(), 1, "{stop:?}");
    }
}

#[test]
fn stop_voids_an_in_flight_perform_and_a_waiting_snapshot_and_the_planner() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.step(Input::Stop);
    // Was `.is_empty()`; the late delivery is reported as interrupted.
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_interrupted(&fx, id);

    let mut s = Sim::new();
    s.text("click Reply");
    s.step(Input::Stop);
    let fx = s.snap();
    assert_no_actions(&fx);

    let mut s = Sim::new();
    s.text("open Notes and then type hi");
    s.snap();
    let fx = s.step(Input::Stop);
    assert!(has_cancel_planner(&fx));
}

#[test]
fn a_yes_is_for_this_time_only_and_the_next_one_asks_again() {
    let mut s = Sim::with_policy(AppPolicy::default());
    let req = s.run_to_ask("click Send");
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_eq!(performs(&fx).len(), 1);
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(100);
    let req2 = s.run_to_ask("click Send");
    assert_eq!(req2.reason, "lexicon");
    assert_ne!(req2.id, req.id);
}

#[test]
fn deny_performs_nothing_and_changes_no_policy() {
    let mut s = Sim::with_policy(AppPolicy::default());
    let req = s.run_to_ask("click Send");
    let fx = s.confirm(&req.id, ConfirmAnswer::Deny);
    assert!(!has_perform(&fx));
    assert_eq!(s.rt.policy(), &AppPolicy::default());
}

#[test]
fn a_yes_never_widens_the_policy() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let before = s.rt.policy().clone();
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_eq!(performs(&fx).len(), 1);
    assert_eq!(s.rt.policy(), &before);
    // And the next Send asks again.
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(100);
    let again = s.run_to_ask("click Send");
    assert_eq!(again.reason, "lexicon");
}

#[test]
fn approval_on_a_snapshot_that_got_old_retakes_and_rebinds_to_the_new_node() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let old = s.desk.id_of("Send");
    // The user thinks about it for 10 s; meanwhile the window was rearranged.
    s.advance(10_000);
    s.desk = FakeDesktop::with_items(&[
        ("AXButton", "Send"),
        ("AXButton", "Reply"),
        ("AXSearchField", "Search"),
    ]);
    let new = s.desk.id_of("Send");
    assert_ne!(old, new);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert!(!has_perform(&fx), "the snapshot is 10 s old: {fx:?}");
    assert_eq!(snapshot_requests(&fx).len(), 1);
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Approved)]
    );
    let fx = s.snap();
    assert!(
        asks(&fx).is_empty(),
        "the approval carries over to the same action: {fx:?}"
    );
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(
        p[0].action.target,
        Some(new),
        "bound to the node as it is now"
    );
    assert_eq!(p[0].action.action, Action::Press);
}

#[test]
fn approval_after_the_target_is_gone_performs_nothing() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.advance(5_000);
    s.desk = FakeDesktop::with_items(&[("AXButton", "Reply")]);
    s.confirm(&req.id, ConfirmAnswer::Once);
    let fx = s.snap();
    assert!(!has_perform(&fx), "{fx:?}");
    one_not_delivered(&fx, "stale_target");
}

#[test]
fn approval_does_not_carry_over_to_a_different_or_ambiguous_target() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.advance(5_000);
    s.desk = FakeDesktop::with_items(&[("AXButton", "Send"), ("AXButton", "Send")]);
    s.confirm(&req.id, ConfirmAnswer::Once);
    let fx = s.snap();
    assert!(!has_perform(&fx), "{fx:?}");
    one_not_delivered(&fx, "stale_target");
}

#[test]
fn an_unexpected_change_while_the_sheet_was_up_forces_a_retake_after_approval() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.advance(300);
    s.step(Input::Desk(DeskEvent::Value {
        pid: MAIL_PID,
        el_hash: 0,
        at_ms: s.now,
    }));
    s.advance(50);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert!(!has_perform(&fx), "{fx:?}");
    assert_eq!(snapshot_requests(&fx).len(), 1);
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_pause_keeps_the_sheet_alive_and_the_approval_waits_for_the_resume() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    // The mouse travels to the Approve button.
    let fx = s.user(UserInput::MouseMove {
        dx: 40.0,
        dy: 40.0,
        tagged: false,
    });
    assert_eq!(last_state(&fx), Some(UiState::Paused));
    assert!(
        s.rt.is_pending(&req.id, s.now),
        "moving the mouse must not cancel the sheet it is heading for"
    );
    s.advance(100);
    let fx = s.user(UserInput::Click { tagged: false });
    assert_no_actions(&fx);
    s.advance(50);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_no_actions(&fx);
    s.advance(1_600);
    let fx = s.tap_tick();
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "resume re-snapshots first: {fx:?}"
    );
    assert!(!has_perform(&fx));
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

// ---------------------------------------------------------------------------
// 6. Turn epoch: a new utterance cancels the old one and the check-to-perform window is closed
// ---------------------------------------------------------------------------

#[test]
fn a_spoken_command_during_an_in_flight_perform_voids_it_and_the_late_delivery_is_reported_as_interrupted(
) {
    // Was `..._emits_nothing` (`fx.is_empty()`). The click may have landed;
    // staying silent would hide it. The spoken command's final voids it, not its start.
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    let e = s.epoch.current();
    s.step(speech_start(7));
    assert_eq!(s.epoch.current(), e, "the speech start alone voids nothing");
    s.step(final_text(7, 1, "click Get Mail"));
    assert!(
        s.epoch.current() > e,
        "the executor's pre-OS-call check now fails"
    );
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let r = assert_interrupted(&fx, id);
    assert_eq!(
        r.disposition,
        UiDisposition::DeliveredVerified,
        "the disposition is what the actuation earned"
    );
}

#[test]
fn a_new_typed_command_cancels_the_in_flight_one() {
    let mut s = Sim::new();
    let first = s.run_to_perform("click Reply");
    let e1 = s.epoch.current();
    s.advance(50);
    let fx = s.text("click Get Mail");
    assert!(s.epoch.current() > e1);
    assert_eq!(snapshot_requests(&fx).len(), 1);
    // Was `.is_empty()`.
    let late = s.deliver(first, Delivery::Sent, VerifyOutcome::Verified);
    assert_interrupted(&late, first);
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Get Mail")));
    assert_eq!(p[0].epoch, s.epoch.current());
}

#[test]
fn a_snapshot_for_a_cancelled_turn_is_not_acted_on() {
    let mut s = Sim::new();
    let first = the_req(&s.text("click Reply"));
    // The user says a new command before the first snapshot arrives (its final
    // cancels the turn; its speech start alone does not).
    say(&mut s, 2, "click Get Mail");
    let fx = s.snap_for(first);
    assert!(!has_perform(&fx), "{fx:?}");
    assert!(asks(&fx).is_empty());
}

#[test]
fn an_epoch_bumped_by_someone_else_before_the_snapshot_arrives_prevents_the_perform() {
    // The voice thread bumps the shared epoch on arrival of a speech_start; the runtime has not
    // seen that event yet. The check-to-perform window is closed because the runtime compares the
    // turn's epoch with the shared cell in the very step that would emit the Perform.
    let mut s = Sim::new();
    s.text("click Reply");
    s.epoch.bump();
    let fx = s.snap();
    assert!(!has_perform(&fx), "{fx:?}");
    assert!(asks(&fx).is_empty());
    assert!(planner_starts(&fx).is_empty());
}

#[test]
fn an_epoch_bumped_by_someone_else_does_not_void_a_pending_confirmation() {
    // Was `..._voids_a_pending_confirmation` (is_pending false, no Perform).
    // The only outside bumper is the voice thread on a speech_start; the sheet outlives it and is voided
    // only by what the final turns out to be.
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.epoch.bump();
    assert!(
        s.rt.is_pending(&req.id, s.now),
        "an outside epoch bump must not cancel the sheet"
    );
    let fx = s.step(Input::Tick);
    assert!(closed(&fx).is_empty() && receipts(&fx).is_empty(), "{fx:?}");
    let fx = approve(&mut s, &req.id);
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(
        p[0].epoch,
        s.epoch.current(),
        "performed in the epoch current now, not the one it was asked in"
    );
}

#[test]
fn an_epoch_bumped_by_someone_else_voids_the_late_delivery_and_a_planner_hand_off() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.epoch.bump();
    // Was `.is_empty()`.
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_interrupted(&fx, id);

    let mut s = Sim::new();
    s.text("open Notes and then type hi");
    s.epoch.bump();
    let fx = s.snap();
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
    assert!(s.planner.started.is_empty());
}

#[test]
fn the_perform_epoch_is_the_shared_epoch_at_emission() {
    let mut s = Sim::new();
    s.epoch.bump();
    s.epoch.bump();
    s.text("click Reply");
    let fx = s.snap();
    assert_eq!(performs(&fx)[0].epoch, s.epoch.current());
    assert_eq!(s.rt.epoch(), s.epoch.current());
}

// ---------------------------------------------------------------------------
// 7. Takeover: pause, resume, kill
// ---------------------------------------------------------------------------

#[test]
fn untagged_input_pauses_and_a_waiting_turn_is_parked_until_the_resume_resnapshots() {
    let mut s = Sim::new();
    s.text("click Reply");
    s.advance(100);
    let e = s.epoch.current();
    let fx = s.user(key_down(0));
    assert_eq!(last_state(&fx), Some(UiState::Paused));
    assert!(
        s.epoch.current() > e,
        "a pause voids whatever is in flight at the executor"
    );
    assert_no_actions(&fx);

    // The snapshot that was already on its way arrives while paused: not acted on.
    s.advance(50);
    let fx = s.snap();
    assert_no_actions(&fx);

    // Quiet for 1.5 s: the tap's machine resumes. The stored snapshot is not reused.
    s.advance(1_600);
    let fx = s.tap_tick();
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "resume re-snapshots first: {fx:?}"
    );
    assert!(!has_perform(&fx));
    assert_eq!(last_state(&fx), Some(UiState::Thinking));
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(
        p.len(),
        1,
        "the parked command still runs, on the fresh snapshot: {fx:?}"
    );
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Reply")));
    assert_eq!(p[0].epoch, s.epoch.current());
}

#[test]
fn nothing_acts_while_paused_and_the_newest_utterance_is_the_one_that_resumes() {
    let mut s = Sim::new();
    s.user(key_down(0));
    s.advance(100);
    let fx = s.text("click Reply");
    assert_no_actions(&fx);
    s.advance(100);
    let fx = s.text("click Get Mail");
    assert_no_actions(&fx);
    s.advance(1_600);
    let fx = s.tap_tick();
    assert_eq!(snapshot_requests(&fx).len(), 1);
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Get Mail")));
}

#[test]
fn a_tick_before_the_quiet_period_does_not_resume() {
    let mut s = Sim::new();
    s.text("click Reply");
    s.user(key_down(0));
    s.advance(1_499);
    let fx = s.tap_tick();
    assert_no_actions(&fx);
    assert!(states(&fx).is_empty(), "{fx:?}");
    let fx = s.step(Input::Tick);
    assert_no_actions(&fx);
    assert!(
        states(&fx).is_empty(),
        "a runtime tick has no idle timer of its own: {fx:?}"
    );
}

#[test]
fn a_pause_voids_an_in_flight_perform_and_a_resume_has_nothing_to_replay() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.advance(30);
    let fx = s.user(UserInput::Click { tagged: false });
    assert_eq!(last_state(&fx), Some(UiState::Paused));
    // Was `.is_empty()`. The user took over mid-click: say what happened.
    let late = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_interrupted(&late, id);
    assert!(
        !states(&late).iter().any(|st| *st != UiState::Paused),
        "a late receipt must not pull the UI out of the pause: {late:?}"
    );
    s.advance(1_600);
    let fx = s.tap_tick();
    assert_no_actions(&fx);
    assert_eq!(last_state(&fx), Some(UiState::Idle));
}

#[test]
fn input_we_posted_ourselves_never_pauses() {
    let mut s = Sim::new();
    s.text("click Reply");
    for i in [
        UserInput::Key {
            code: 0,
            down: true,
            tagged: true,
        },
        UserInput::Click { tagged: true },
        UserInput::MouseMove {
            dx: 500.0,
            dy: 500.0,
            tagged: true,
        },
        UserInput::Key {
            code: ESC_KEYCODE,
            down: true,
            tagged: true,
        },
        UserInput::Key {
            code: ESC_KEYCODE,
            down: true,
            tagged: true,
        },
    ] {
        let fx = s.user(i);
        assert!(
            fx.is_empty(),
            "{i:?}: the tap sends no signal, so the runtime hears nothing: {fx:?}"
        );
        assert!(!s.cell.paused() && !s.cell.killed());
    }
    assert_eq!(performs(&s.snap()).len(), 1);
    assert!(!s.kill.load(Ordering::SeqCst));
}

#[test]
fn esc_esc_kills_everything_and_nothing_more_is_performed() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    let e = s.epoch.current();
    s.advance(100);
    let fx = s.user(key_down(ESC_KEYCODE));
    assert_eq!(
        last_state(&fx),
        Some(UiState::Paused),
        "the first Esc is just a pause"
    );
    assert!(!s.kill.load(Ordering::SeqCst));
    s.advance(200);
    let fx = s.user(key_down(ESC_KEYCODE));
    assert!(has_cancel_planner(&fx), "{fx:?}");
    assert_eq!(s.planner.cancels, 1);
    assert!(
        s.kill.load(Ordering::SeqCst),
        "the executor reads this flag before every OS call"
    );
    assert_eq!(last_state(&fx), Some(UiState::Killed));
    assert!(s.epoch.current() > e);
    assert_no_actions(&fx);

    // Was `.is_empty()`. The click may have landed before the kill.
    let late = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_interrupted(&late, id);
    s.advance(10);
    // A new typed or spoken command re-arms first (see
    // `a_typed_or_spoken_command_after_esc_esc_re_arms_first_and_is_then_handled_normally`). Everything else that is not a new command stays inert while killed.
    assert_no_actions(&s.step(speech_start(3)));
    assert_no_actions(&s.do_action(ra(Action::Press, Some(NodeId(1)))));
    assert_no_actions(&s.snap());
    s.advance(10_000);
    let fx = s.tap_tick();
    assert_no_actions(&fx);
    let fx = s.step(Input::Tick);
    assert_no_actions(&fx);
    assert_ne!(
        last_state(&fx),
        Some(UiState::Idle),
        "a kill does not time out: {fx:?}"
    );
    assert!(s.kill.load(Ordering::SeqCst));
}

#[test]
fn a_kill_cancels_a_pending_confirmation() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.advance(100);
    s.user(key_down(ESC_KEYCODE));
    s.advance(100);
    let fx = s.user(key_down(ESC_KEYCODE));
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Cancelled)]
    );
    one_not_delivered(&fx, "cancelled");
    assert!(s.confirm(&req.id, ConfirmAnswer::Once).is_empty());
    assert!(!s.rt.is_pending(&req.id, s.now));
}

#[test]
fn esc_esc_still_kills_and_a_yes_afterwards_approves_nothing() {
    // Voice confirmation did not touch the kill switch: Esc-Esc voids the pending ask first, and a "yes" said
    // after it (voice or typed) finds nothing to approve and Atlas stays killed.
    for spoken in [false, true] {
        let mut s = Sim::new();
        let req = s.run_to_ask("click Send");
        s.advance(100);
        s.user(key_down(ESC_KEYCODE));
        s.advance(100);
        let fx = s.user(key_down(ESC_KEYCODE));
        assert_eq!(
            closed(&fx),
            vec![(req.id.clone(), ConfirmOutcome::Cancelled)]
        );
        assert!(s.kill.load(Ordering::SeqCst));
        let fx = say_and_settle(&mut s, &as_inputs("yes", spoken, 60));
        assert!(!has_perform(&fx), "spoken={spoken}: {fx:?}");
        assert!(closed(&fx).is_empty(), "spoken={spoken}: {fx:?}");
        assert!(s.kill.load(Ordering::SeqCst));
    }
}

#[test]
fn a_kill_always_cancels_the_planner_even_when_none_is_active() {
    let mut s = Sim::new();
    s.user(key_down(ESC_KEYCODE));
    s.advance(100);
    let fx = s.user(key_down(ESC_KEYCODE));
    assert!(has_cancel_planner(&fx));
}

#[test]
fn an_esc_release_or_a_slow_second_esc_is_not_a_kill() {
    let mut s = Sim::new();
    s.user(key_down(ESC_KEYCODE));
    s.advance(50);
    s.user(UserInput::Key {
        code: ESC_KEYCODE,
        down: false,
        tagged: false,
    });
    assert!(!s.kill.load(Ordering::SeqCst));
    s.advance(700);
    s.user(key_down(ESC_KEYCODE));
    assert!(
        !s.kill.load(Ordering::SeqCst),
        "700 ms apart is two separate Escs"
    );
}

#[test]
fn reset_rearms_after_a_kill_and_clears_the_shared_cell() {
    let mut s = Sim::new();
    s.user(key_down(ESC_KEYCODE));
    s.advance(100);
    s.user(key_down(ESC_KEYCODE));
    assert!(s.kill.load(Ordering::SeqCst));
    assert!(s.cell.killed());
    s.advance(50);
    let fx = s.reset();
    assert!(!s.kill.load(Ordering::SeqCst));
    assert!(!s.cell.killed(), "the runtime clears the cell it reads");
    assert_eq!(last_state(&fx), Some(UiState::Idle));
    let id = s.run_to_perform("click Reply");
    assert!(id >= 1);
}

#[test]
fn reset_when_nothing_was_killed_is_harmless_and_ids_keep_counting() {
    let mut s = Sim::new();
    let first = s.run_to_perform("click Reply");
    s.deliver(first, Delivery::Sent, VerifyOutcome::Verified);
    let fx = s.reset();
    assert_no_actions(&fx);
    assert!(!s.kill.load(Ordering::SeqCst));
    s.advance(10);
    let second = s.run_to_perform("click Get Mail");
    assert!(second > first, "a reset must not reuse action ids");
}

// ---- the shared cell is authoritative; Secure Event Input is a pause with a reason

#[test]
fn a_pause_whose_signal_was_lost_is_still_honoured_from_the_cell() {
    let mut s = Sim::new();
    s.text("click Reply");
    let e = s.epoch.current();
    // The tap published the pause but the signal channel was full.
    s.cell.publish(true, false, s.now);
    let fx = s.snap();
    assert_no_actions(&fx);
    assert!(
        s.epoch.current() > e,
        "the pause is handled like a signalled one"
    );
    assert_eq!(last_state(&fx), Some(UiState::Paused));
    // Same for the resume.
    s.advance(1_600);
    s.cell.publish(false, false, s.now);
    let fx = s.step(Input::Tick);
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "resume re-snapshots first: {fx:?}"
    );
    assert!(!has_perform(&fx));
}

#[test]
fn a_kill_whose_signal_was_lost_is_still_honoured_from_the_cell() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.cell.publish(true, true, s.now);
    let fx = s.step(Input::Tick);
    assert!(
        s.kill.load(Ordering::SeqCst),
        "the executor's kill flag must be set from the cell"
    );
    assert!(has_cancel_planner(&fx), "{fx:?}");
    assert_eq!(last_state(&fx), Some(UiState::Killed));
    // Was `.is_empty()`.
    let late = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_interrupted(&late, id);
    // (A typed command now re-arms; an already-resolved action stays refused while killed.)
    assert_no_actions(&s.do_action(ra(Action::Press, Some(NodeId(1)))));
}

#[test]
fn a_signal_followed_by_the_same_cell_state_is_handled_once() {
    let mut s = Sim::new();
    s.text("click Reply");
    s.user(key_down(0)); // publishes and signals
    let e = s.epoch.current();
    let fx = s.step(Input::Tick); // reads the same cell state again
    assert_eq!(
        s.epoch.current(),
        e,
        "no second pause for one transition: {fx:?}"
    );
    let fx = s.step(Input::Takeover(Signal::Pause));
    assert_eq!(
        s.epoch.current(),
        e,
        "a duplicate signal is a no-op: {fx:?}"
    );
}

#[test]
fn secure_input_is_a_pause_with_a_ui_reason() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    let e = s.epoch.current();
    let fx = s.blind(true);
    assert!(
        s.epoch.current() > e,
        "an in-flight Perform is void: the kill switch cannot work now"
    );
    // Was `.is_empty()`.
    let late = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_interrupted(&late, id);
    let st: Vec<(UiState, Option<String>)> = ui(&fx)
        .into_iter()
        .filter_map(|u| {
            if let UiEvent::State { state, reason, .. } = u {
                Some((*state, reason.clone()))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        st.last(),
        Some(&(UiState::Paused, Some(KEYBOARD_BLIND_REASON.to_string()))),
        "{fx:?}"
    );
    assert_eq!(
        KEYBOARD_BLIND_REASON,
        "kill switch unavailable: secure input active"
    );
    assert_no_actions(&fx);
}

#[test]
fn nothing_acts_during_secure_input_and_a_parked_command_resumes_when_it_ends() {
    let mut s = Sim::new();
    s.blind(true);
    s.advance(100);
    let fx = s.text("click Reply");
    assert_no_actions(&fx);
    s.advance(100);
    assert_no_actions(&s.snap());
    // No idle timer: time passing does not lift it.
    s.advance(60_000);
    let fx = s.step(Input::Tick);
    assert_no_actions(&fx);
    assert_no_actions(&s.tap_tick());
    let fx = s.blind(false);
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "ending secure input resumes at once, re-snapshotting: {fx:?}"
    );
    assert!(!has_perform(&fx));
    let reasons: Vec<Option<String>> = ui(&fx)
        .into_iter()
        .filter_map(|u| {
            if let UiEvent::State { reason, .. } = u {
                Some(reason.clone())
            } else {
                None
            }
        })
        .collect();
    assert!(
        reasons.iter().all(|r| r.is_none()),
        "the reason is gone with the blindness: {fx:?}"
    );
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn what_was_begun_before_the_screen_was_locked_does_not_go_on_after_it() {
    let mut s = Sim::new();
    s.text("click Reply");
    // Locked: no key reaches the tap. The shell ends the task (`Input::Stop`).
    s.blind(true);
    s.step(Input::Stop);
    s.advance(60_000);
    assert_no_actions(&s.tap_tick());
    let fx = s.blind(false);
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    assert_no_actions(&fx);
}

#[test]
fn a_user_resume_during_secure_input_changes_nothing_until_it_ends() {
    let mut s = Sim::new();
    s.text("click Reply");
    s.user(key_down(0));
    s.blind(true);
    s.advance(1_600);
    let fx = s.tap_tick(); // the user's idle resume
    assert_no_actions(&fx);
    assert!(
        states(&fx).iter().all(|st| *st == UiState::Paused),
        "still paused: {fx:?}"
    );
    let fx = s.blind(false);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
}

#[test]
fn secure_input_seen_only_in_the_cell_still_pauses() {
    let mut s = Sim::new();
    s.text("click Reply");
    s.cell.set_keyboard_blind(true); // the signal was lost
    let fx = s.snap();
    assert_no_actions(&fx);
}

#[test]
fn a_kill_during_secure_input_still_kills() {
    let mut s = Sim::new();
    s.blind(true);
    s.cell.publish(true, true, s.now);
    let fx = s.step(Input::Takeover(Signal::Kill));
    assert!(s.kill.load(Ordering::SeqCst), "{fx:?}");
    assert_eq!(last_state(&fx), Some(UiState::Killed));
    assert_ne!(
        last_state(&s.blind(false)),
        Some(UiState::Idle),
        "ending the blindness does not undo a kill"
    );
}

#[test]
fn a_100k_mouse_move_flood_never_reaches_the_runtime_and_esc_esc_still_kills() {
    let mut s = Sim::new();
    let mut heard = 0usize;
    for i in 0..100_000u64 {
        let _ = i;
        // Each tiny move is below the slop; only the machine in the tap sees it.
        if !s
            .user(UserInput::MouseMove {
                dx: 0.0,
                dy: 0.0,
                tagged: false,
            })
            .is_empty()
        {
            heard += 1;
        }
    }
    assert_eq!(heard, 0);
    s.advance(10);
    s.user(key_down(ESC_KEYCODE));
    s.advance(100);
    s.user(key_down(ESC_KEYCODE));
    assert!(s.kill.load(Ordering::SeqCst));
}

// ---------------------------------------------------------------------------
// 8. Typing binds the live focused element; keys are judged by the live focus
// ---------------------------------------------------------------------------

#[test]
fn type_without_a_target_binds_the_live_focused_element() {
    let mut s = Sim::new();
    s.desk.focus_on("Body");
    let body = s.desk.id_of("Body");
    s.text("type hello world");
    let fx = s.snap();
    let snap = s.last_snapshot.clone().unwrap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::TypeText("hello world".into()));
    assert_eq!(
        p[0].action.target,
        Some(body),
        "the executor types into what is focused, by node"
    );
    assert_eq!(p[0].anchor, &Some(anchor_of(&snap, body)));
}

#[test]
fn type_with_an_explicit_target_keeps_it_even_when_something_else_has_focus() {
    let mut s = Sim::new();
    s.desk.focus_on("Body");
    let search = s.desk.id_of("Search");
    s.text("type invoices in search");
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::TypeText("invoices".into()));
    assert_eq!(p[0].action.target, Some(search));
}

#[test]
fn type_with_nothing_focused_is_not_delivered_and_not_asked() {
    let mut s = Sim::new();
    s.text("type hello");
    let fx = s.snap();
    assert_no_actions(&fx);
    one_not_delivered(&fx, "no_focus");
    assert_eq!(last_state(&fx), Some(UiState::Idle));
}

#[test]
fn typing_into_a_secure_focus_is_blocked_however_it_is_reached() {
    let items = [
        ("AXButton", "Reply"),
        ("AXSecureTextField", "Password"),
        ("AXSearchField", "Search"),
    ];
    // focus on the password field
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&items);
    s.desk.focus_on("Password");
    s.desk.secure_focus = true;
    s.text("type hunter2");
    let fx = s.snap();
    assert_no_actions(&fx);
    one_not_delivered(&fx, "blocked_secure_field");

    // the walker saw a secure focus but could not place it in the budgeted tree
    let mut s = Sim::new();
    s.desk.secure_focus = true;
    s.text("type hunter2");
    let fx = s.snap();
    assert_no_actions(&fx);
    one_not_delivered(&fx, "blocked_secure_field");

    // an explicit other target does not make it safe while the secure focus is live
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&items);
    s.desk.focus_on("Password");
    s.desk.secure_focus = true;
    s.text("type hunter2 in search");
    let fx = s.snap();
    assert_no_actions(&fx);
    one_not_delivered(&fx, "blocked_secure_field");
}

#[test]
fn a_keys_verdict_depends_on_the_key_and_the_focused_element_not_on_the_named_one() {
    // only consequential actions are confirmed: plain Enter asks where it presses a control that a click
    // would ask about, whatever target the plan named.
    // (focused title, key, named target, the reason of the confirmation)
    let cases: [KeyCase; 9] = [
        (Some("Search"), "enter", false, None, None),
        (Some("Send"), "enter", false, None, Some("lexicon")),
        (None, "enter", false, None, None),
        (Some("Body"), "enter", false, None, None),
        (None, "down", false, None, None),
        (Some("Send"), "c", true, None, None),
        (Some("Search"), "q", true, None, None), // quit: no confirmation on quit
        (
            Some("Send"),
            "enter",
            false,
            Some("Search"),
            Some("lexicon"),
        ),
        (
            Some("Search"),
            "enter",
            true,
            Some("Send"),
            Some("key_combo"),
        ),
    ];
    for (focus, key, cmd, named, reason) in cases {
        let mut s = Sim::new();
        if let Some(f) = focus {
            s.desk.focus_on(f);
        }
        let target = named.map(|n| s.desk.id_of(n));
        let action = Action::Key(combo(key, cmd));
        s.do_action(ra(action.clone(), target));
        let fx = s.snap();
        let label = format!("focus={focus:?} key={key} cmd={cmd} named={named:?}");
        if let Some(reason) = reason {
            assert!(!has_perform(&fx), "{label}: {fx:?}");
            let a = asks(&fx);
            assert_eq!(a.len(), 1, "{label}: {fx:?}");
            assert_eq!(a[0].reason, reason, "{label}");
        } else {
            assert!(asks(&fx).is_empty(), "{label}: {fx:?}");
            let p = performs(&fx);
            assert_eq!(p.len(), 1, "{label}: {fx:?}");
            assert_eq!(p[0].action.action, action, "{label}");
        }
    }
}

#[test]
fn a_pre_resolved_action_for_another_app_is_refused() {
    let mut s = Sim::new();
    let mut a = ra(Action::Press, Some(s.desk.id_of("Reply")));
    a.pid = 999;
    s.do_action(a);
    let fx = s.snap();
    assert_no_actions(&fx);
    one_not_delivered(&fx, "stale_target");

    let mut s = Sim::new();
    let mut a = ra(Action::Press, Some(s.desk.id_of("Reply")));
    a.bundle_id = "com.example.Other".into();
    s.do_action(a);
    let fx = s.snap();
    assert_no_actions(&fx);
    one_not_delivered(&fx, "stale_target");
}

#[test]
fn a_pre_resolved_action_naming_a_node_that_does_not_exist_is_refused_without_panicking() {
    let mut s = Sim::new();
    s.do_action(ra(Action::Press, Some(NodeId(9_999))));
    let fx = s.snap();
    assert_no_actions(&fx);
    one_not_delivered(&fx, "stale_target");
}

#[test]
fn a_pre_resolved_safe_action_runs_through_the_same_pipeline() {
    let mut s = Sim::new();
    let reply = s.desk.id_of("Reply");
    let fx = s.do_action(ra(Action::Press, Some(reply)));
    assert_eq!(snapshot_requests(&fx).len(), 1);
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, Some(reply));
    assert!(p[0].anchor.is_some());
}

#[test]
fn a_pre_resolved_risky_action_asks_like_a_spoken_one() {
    let mut s = Sim::new();
    let send = s.desk.id_of("Send");
    s.do_action(ra(Action::Press, Some(send)));
    let fx = s.snap();
    let a = asks(&fx);
    assert_eq!(a.len(), 1, "{fx:?}");
    assert_eq!(a[0].reason, "lexicon");
    assert!(!has_perform(&fx));
}

// ---------------------------------------------------------------------------
// 9. The wire form of the UI events (what the windows read)
// ---------------------------------------------------------------------------

#[test]
fn ui_events_have_the_documented_json_shape() {
    let j = UiEvent::State {
        state: UiState::NeedsPermission,
        voice: VoiceState::Absent,
        reason: None,
        target_app: None,
    }
    .to_json();
    assert_eq!(
        j,
        serde_json::json!({"type": "state", "state": "needs_permission", "voice": "absent", "reason": null, "target_app": null})
    );
    let j = UiEvent::State {
        state: UiState::Paused,
        voice: VoiceState::Connected,
        reason: Some(KEYBOARD_BLIND_REASON.into()),
        target_app: None,
    }
    .to_json();
    assert_eq!(
        j,
        serde_json::json!({"type": "state", "state": "paused", "voice": "connected", "reason": "kill switch unavailable: secure input active", "target_app": null})
    );

    let j = UiEvent::Transcript {
        session: Some(7),
        text: "click Reply".into(),
        stage: TranscriptStage::Final,
    }
    .to_json();
    assert_eq!(
        j,
        serde_json::json!({"type": "transcript", "session": 7, "text": "click Reply", "stage": "final"})
    );
    let j = UiEvent::Transcript {
        session: None,
        text: "x".into(),
        stage: TranscriptStage::Typed,
    }
    .to_json();
    assert_eq!(
        j,
        serde_json::json!({"type": "transcript", "session": null, "text": "x", "stage": "typed"})
    );

    let j = UiEvent::NotUnderstood {
        text: "banana".into(),
        ambiguous: true,
    }
    .to_json();
    assert_eq!(
        j,
        serde_json::json!({"type": "not_understood", "text": "banana", "ambiguous": true})
    );

    let j = UiEvent::Receipt {
        action_id: 3,
        epoch: 2,
        disposition: UiDisposition::DeliveredUnverified,
        retry_safe: false,
        reason: None,
        ms: 41,
    }
    .to_json();
    assert_eq!(
        j,
        serde_json::json!({"type": "receipt", "action_id": 3, "epoch": 2, "disposition": "delivered_unverified", "retry_safe": false, "reason": null, "ms": 41})
    );
    let j = UiEvent::Receipt {
        action_id: 4,
        epoch: 2,
        disposition: UiDisposition::NotDelivered,
        retry_safe: true,
        reason: Some("denied".into()),
        ms: 0,
    }
    .to_json();
    assert_eq!(j["disposition"], "not_delivered");
    assert_eq!(j["reason"], "denied");

    let j = UiEvent::ConfirmClosed {
        id: "c1".into(),
        outcome: ConfirmOutcome::Expired,
    }
    .to_json();
    assert_eq!(
        j,
        serde_json::json!({"type": "confirm_closed", "id": "c1", "outcome": "expired"})
    );

    let req = ConfirmRequest {
        id: "c2".into(),
        summary: "Press \"Send\"".into(),
        app: "Mail".into(),
        reason: "lexicon".into(),
        detail: Some("send".into()),
        expires_at_ms: 9,
        rect: None,
    };
    let j = UiEvent::Confirm(req).to_json();
    assert_eq!(j["type"], "confirm");
    assert_eq!(j["id"], "c2");
    assert_eq!(j["detail"], "send");
}

#[test]
fn ui_events_map_to_the_four_tauri_channels() {
    let req = ConfirmRequest {
        id: "c".into(),
        summary: String::new(),
        app: String::new(),
        reason: "lexicon".into(),
        detail: None,
        expires_at_ms: 0,
        rect: None,
    };
    assert_eq!(
        UiEvent::State {
            state: UiState::Idle,
            voice: VoiceState::Absent,
            reason: None,
            target_app: None
        }
        .channel(),
        "state"
    );
    assert_eq!(
        UiEvent::Transcript {
            session: None,
            text: String::new(),
            stage: TranscriptStage::Typed
        }
        .channel(),
        "transcript"
    );
    assert_eq!(
        UiEvent::NotUnderstood {
            text: String::new(),
            ambiguous: false
        }
        .channel(),
        "transcript"
    );
    assert_eq!(
        UiEvent::Receipt {
            action_id: 1,
            epoch: 1,
            disposition: UiDisposition::NotDelivered,
            retry_safe: true,
            reason: None,
            ms: 0
        }
        .channel(),
        "receipt"
    );
    assert_eq!(UiEvent::Confirm(req).channel(), "confirm");
    assert_eq!(
        UiEvent::ConfirmClosed {
            id: "c".into(),
            outcome: ConfirmOutcome::Denied
        }
        .channel(),
        "confirm"
    );
}

#[test]
fn the_on_screen_presence_events_have_the_documented_json_shape() {
    // The HUD pill and the target outline read these. `rect` is the target's frame as the snapshot
    // recorded it (screen points, top-left origin).
    let rect = Rect {
        x: 10.0,
        y: 20.5,
        w: 30.0,
        h: 40.0,
    };
    let j = UiEvent::Highlight { rect, action_id: 7 }.to_json();
    assert_eq!(
        j,
        serde_json::json!({"type": "highlight", "rect": {"x": 10.0, "y": 20.5, "w": 30.0, "h": 40.0}, "action_id": 7})
    );
    let j = UiEvent::HighlightClear { action_id: 7 }.to_json();
    assert_eq!(
        j,
        serde_json::json!({"type": "highlight_clear", "action_id": 7})
    );
    let j = UiEvent::Step {
        action_id: 7,
        text: "Pressing Reply".into(),
    }
    .to_json();
    assert_eq!(
        j,
        serde_json::json!({"type": "step", "action_id": 7, "text": "Pressing Reply"})
    );
}

#[test]
fn the_on_screen_presence_events_use_their_own_channels() {
    let rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };
    assert_eq!(
        UiEvent::Highlight { rect, action_id: 1 }.channel(),
        "highlight"
    );
    assert_eq!(
        UiEvent::HighlightClear { action_id: 1 }.channel(),
        "highlight"
    );
    assert_eq!(
        UiEvent::Step {
            action_id: 1,
            text: String::new()
        }
        .channel(),
        "step"
    );
}

#[test]
fn every_ui_event_a_real_run_produces_serializes_with_a_type_tag() {
    let mut s = Sim::new();
    let mut all = vec![];
    all.extend(s.step(Input::VoiceStatus(VoiceState::Connected)));
    all.extend(s.step(speech_start(1)));
    all.extend(s.snap());
    all.extend(s.step(final_text(1, 2, "click Send")));
    let id = asks(&all)[0].id.clone();
    all.extend(s.confirm(&id, ConfirmAnswer::Once));
    let pid = performs(&all)[0].id;
    all.extend(s.deliver(pid, Delivery::Sent, VerifyOutcome::NoEvidence));
    let events = ui(&all);
    assert!(events.len() >= 5, "{all:?}");
    for u in events {
        let j = u.to_json();
        assert!(j["type"].is_string(), "{u:?}");
        assert!(!u.channel().is_empty());
    }
}

// ---------------------------------------------------------------------------
// 10. Properties
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Late {
    Tick,
    Desk(u8, bool),
    Snap(bool),
    Deliver(u8, bool),
    User(u8),
    Voice(u8),
    Confirm(u8, u8),
    Front,
    Status(u8),
    Wait(u16),
}

fn late() -> impl Strategy<Value = Late> {
    prop_oneof![
        Just(Late::Tick),
        (0u8..9, any::<bool>()).prop_map(|(k, o)| Late::Desk(k, o)),
        any::<bool>().prop_map(Late::Snap),
        (0u8..6, any::<bool>()).prop_map(|(k, p)| Late::Deliver(k, p)),
        (0u8..8).prop_map(Late::User),
        (0u8..5).prop_map(Late::Voice),
        (0u8..3, 0u8..3).prop_map(|(a, b)| Late::Confirm(a, b)),
        Just(Late::Front),
        (0u8..4).prop_map(Late::Status),
        (0u16..5_000).prop_map(Late::Wait),
    ]
}

fn desk_event(kind: u8, other_pid: bool, at_ms: u64) -> DeskEvent {
    let pid = if other_pid { 200 } else { MAIL_PID };
    match kind {
        0 => DeskEvent::Focus { pid, at_ms },
        1 => DeskEvent::Value {
            pid,
            el_hash: 0,
            at_ms,
        },
        2 => DeskEvent::WindowCreated { pid, at_ms },
        3 => DeskEvent::WindowClosed { pid, at_ms },
        4 => DeskEvent::MenuOpened { pid, at_ms },
        5 => DeskEvent::MenuClosed { pid, at_ms },
        6 => DeskEvent::Layout { pid, at_ms },
        7 => DeskEvent::SelectedText { pid, at_ms },
        _ => DeskEvent::AppActivated { pid, at_ms },
    }
}

fn user_input(kind: u8) -> UserInput {
    match kind {
        0 => UserInput::Key {
            code: 0,
            down: true,
            tagged: false,
        },
        1 => UserInput::Key {
            code: 0,
            down: false,
            tagged: false,
        },
        2 => UserInput::Key {
            code: ESC_KEYCODE,
            down: true,
            tagged: false,
        },
        3 => UserInput::Click { tagged: false },
        4 => UserInput::MouseMove {
            dx: 30.0,
            dy: 30.0,
            tagged: false,
        },
        5 => UserInput::MouseMove {
            dx: 1.0,
            dy: 0.0,
            tagged: false,
        },
        6 => UserInput::Key {
            code: 0,
            down: true,
            tagged: true,
        },
        _ => UserInput::MouseMove {
            dx: f64::NAN,
            dy: 0.0,
            tagged: false,
        },
    }
}

fn outcome(k: u8) -> Actuation {
    match k {
        0 => act(Delivery::Sent, VerifyOutcome::Verified),
        1 => act(Delivery::Sent, VerifyOutcome::NoEvidence),
        2 => act(Delivery::SentUncertain, VerifyOutcome::NoEvidence),
        3 => act(
            Delivery::Refused(RefuseReason::StaleRef),
            VerifyOutcome::NoEvidence,
        ),
        4 => act(
            Delivery::NotPerformed(AxErr::ActionUnsupported),
            VerifyOutcome::NoEvidence,
        ),
        _ => act(Delivery::SentUncertain, VerifyOutcome::Verified),
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]

    // After an action was delivered without evidence (or may have landed) nothing the world does
    // later can make the runtime perform again: no retry, no replay on resume, no replay on a
    // repeated or conflicting delivery report.
    #[test]
    fn a_delivered_unverified_action_is_never_performed_again(
        first in 1u8..3,
        ops in proptest::collection::vec(late(), 1..40),
    ) {
        let mut s = Sim::new();
        let id = s.run_to_perform("click Reply");
        s.advance(30);
        let fx = s.deliver(id, outcome(first).delivery, outcome(first).verify);
        prop_assert_eq!(receipts(&fx)[0].disposition, UiDisposition::DeliveredUnverified);
        for op in ops {
            s.advance(7);
            let fx = match op {
                Late::Tick => s.step(Input::Tick),
                Late::Desk(k, o) => { let at = s.now; s.step(Input::Desk(desk_event(k, o, at))) }
                Late::Snap(fresh) => { let at = if fresh { s.now } else { 0 }; s.snap_taken_at(at) }
                Late::Deliver(k, plus_one) => { let i = if plus_one { id + 1 } else { id }; s.step(Input::Delivered { action_id: i, result: outcome(k) }) }
                Late::User(k) => {
                    // The tap's machine hears it; the runtime only hears a transition. Odd kinds
                    // also flip Secure Event Input to widen the mix.
                    let mut fx = s.user(user_input(k));
                    if k % 2 == 1 {
                        fx.extend(s.blind(k % 4 == 1));
                    }
                    fx
                }
                Late::Voice(k) => match k {
                    0 => s.step(speech_start(1)),
                    1 => s.step(partial(1, 1, "click", " Rep")),
                    2 => s.step(end(1, 2, EndReason::Cancel)),
                    _ => s.step(Input::Voice(SpeechEvent::Error { session: Some(1), seq: 3, ts_ms: 0, code: "c".into(), message: "m".into() })),
                },
                Late::Confirm(a, b) => {
                    let req = ["c1", "1", id.to_string().as_str()][a as usize % 3].to_string();
                    let ans = [ConfirmAnswer::Once, ConfirmAnswer::Deny][b as usize % 2];
                    s.confirm(&req, ans)
                }
                Late::Front => s.step(Input::Frontmost(mail_app())),
                Late::Status(k) => s.step(Input::VoiceStatus([VoiceState::Connected, VoiceState::Absent][k as usize % 2])),
                Late::Wait(ms) => { s.advance(u64::from(ms)); let mut fx = s.tap_tick(); fx.extend(s.step(Input::Tick)); fx }
            };
            prop_assert!(!has_perform(&fx), "performed again: {:?}", fx);
        }
    }
}

#[derive(Clone, Debug)]
enum Op {
    Text(u8),
    Final(u8),
    SpeechStart,
    Snap(u8),
    Desk(u8, bool),
    User(u8),
    Blind(bool),
    Tick,
    ConfirmLast(u8),
    DeliverLast(u8),
    ExternalBump,
    Stop,
    Reset,
    Wait(u16),
}

const SAYINGS: [&str; 9] = [
    "click Reply",
    "click Send",
    "type hello",
    "click banana",
    "yes",
    "no",
    "stop",
    "open Notes and then type hi",
    "click Get Mail",
];

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0u8..9).prop_map(Op::Text),
        (0u8..9).prop_map(Op::Final),
        Just(Op::SpeechStart),
        (0u8..3).prop_map(Op::Snap),
        (0u8..9, any::<bool>()).prop_map(|(k, o)| Op::Desk(k, o)),
        (0u8..8).prop_map(Op::User),
        any::<bool>().prop_map(Op::Blind),
        Just(Op::Tick),
        (0u8..3).prop_map(Op::ConfirmLast),
        (0u8..6).prop_map(Op::DeliverLast),
        Just(Op::ExternalBump),
        Just(Op::Stop),
        Just(Op::Reset),
        (0u16..4_000).prop_map(Op::Wait),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]

    // Whatever mix of speech, typing, takeover, observer noise, snapshots and answers arrives:
    // a Perform is only emitted for the current epoch, with the kill flag clear and takeover
    // active, ids only grow, and no second Perform starts while one is in flight in its epoch.
    #[test]
    fn performs_respect_epoch_kill_pause_and_serial_execution(ops in proptest::collection::vec(op(), 1..60)) {
        let mut s = Sim::new();
        let mut last_ask: Option<String> = None;
        let mut last_perform: Option<u64> = None;
        let mut inflight: Option<(u64, Epoch)> = None;
        let mut max_id = 0u64;
        for op in ops {
            s.advance(13);
            let fx = match op {
                Op::Text(i) => s.text(SAYINGS[i as usize % SAYINGS.len()]),
                Op::Final(i) => s.step(final_text(1, 5, SAYINGS[i as usize % SAYINGS.len()])),
                Op::SpeechStart => s.step(speech_start(2)),
                Op::Snap(k) => { let at = if k == 0 { 0 } else { s.now }; s.snap_taken_at(at) }
                Op::Desk(k, o) => { let at = s.now; s.step(Input::Desk(desk_event(k, o, at))) }
                Op::User(k) => s.user(user_input(k)),
                Op::Blind(on) => s.blind(on),
                Op::Tick => { let mut fx = s.tap_tick(); fx.extend(s.step(Input::Tick)); fx }
                Op::ConfirmLast(a) => {
                    let id = last_ask.clone().unwrap_or_else(|| "none".into());
                    s.confirm(&id, [ConfirmAnswer::Once, ConfirmAnswer::Deny][a as usize % 2])
                }
                Op::DeliverLast(k) => {
                    let id = last_perform.unwrap_or(0);
                    s.step(Input::Delivered { action_id: id, result: outcome(k) })
                }
                Op::ExternalBump => { s.epoch.bump(); vec![] }
                Op::Stop => s.step(Input::Stop),
                Op::Reset => s.reset(),
                Op::Wait(ms) => { s.advance(u64::from(ms)); let mut fx = s.tap_tick(); fx.extend(s.step(Input::Tick)); fx }
            };

            for r in receipts(&fx) {
                if inflight.is_some_and(|(id, _)| id == r.action_id) { inflight = None; }
            }
            if inflight.is_some_and(|(_, e)| e != s.epoch.current()) { inflight = None; }
            for a in asks(&fx) { last_ask = Some(a.id.clone()); }
            for p in performs(&fx) {
                prop_assert_eq!(p.epoch, s.epoch.current(), "stale epoch performed");
                prop_assert!(!s.kill.load(Ordering::SeqCst), "performed after a kill");
                prop_assert!(s.cell.may_act(), "performed while the user has the controls or the kill switch is blind");
                prop_assert!(p.id > max_id, "action ids must only grow: {} after {}", p.id, max_id);
                prop_assert!(inflight.is_none(), "a second Perform started while one is in flight");
                max_id = p.id;
                last_perform = Some(p.id);
                inflight = Some((p.id, p.epoch));
            }
        }
    }
}

// ===========================================================================
// 11. Work that was overtaken: older snapshots, other epochs, lost signals.
//     (More of it in `mac/hw_tests.rs`, `confirm_tests.rs` and `tap_tests.rs`.)
// ===========================================================================

/// The Mail items with `first` in front of them: the tree shifted by an insertion.
fn mail_with(first: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
    first
        .iter()
        .copied()
        .chain(MAIL_ITEMS.iter().copied())
        .collect()
}

fn two_deletes() -> Vec<(&'static str, &'static str)> {
    vec![
        ("AXButton", "Delete"),
        ("AXButton", "Delete"),
        ("AXButton", "Reply"),
    ]
}

// ---- An Input::Action is re-located by its anchor in the snapshot the runtime acts on --------

#[test]
fn an_action_follows_its_anchor_when_a_node_was_inserted_before_its_target() {
    let mut s = Sim::new();
    let view = s.desk.snapshot(s.now); // what the planner saw
    let reply_then = s.desk.id_of("Reply");
    let e = s.epoch.current();
    s.desk.replace_items(&mail_with(&[("AXButton", "Archive")]));
    let reply_now = s.desk.id_of("Reply");
    assert_ne!(reply_then, reply_now, "the fixture must shift the tree");
    let fx = s.action_in(&view, ra(Action::Press, Some(reply_then)), e);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    let fx = s.snap();
    let snap = s.last_snapshot.clone().unwrap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(
        p[0].action.target,
        Some(reply_now),
        "the old node id now names {:?}; the click must follow the Reply button",
        snap.nodes[reply_then.0 as usize].title
    );
    assert_eq!(p[0].anchor, &Some(anchor_of(&snap, reply_now)));
    assert_eq!(
        p[0].snap, snap.id,
        "the Perform names the snapshot its node id belongs to"
    );
}

#[test]
fn an_action_whose_target_is_gone_is_refused_as_stale_not_aimed_at_a_neighbour() {
    let mut s = Sim::new();
    let view = s.desk.snapshot(s.now);
    let reply_then = s.desk.id_of("Reply");
    let e = s.epoch.current();
    let without_reply: Vec<_> = [("AXButton", "Archive")]
        .into_iter()
        .chain(MAIL_ITEMS.iter().copied().filter(|(_, t)| *t != "Reply"))
        .collect();
    s.desk.replace_items(&without_reply);
    s.action_in(&view, ra(Action::Press, Some(reply_then)), e);
    let fx = s.snap();
    assert_no_actions(&fx);
    one_not_delivered(&fx, "stale_target");
    assert_eq!(last_state(&fx), Some(UiState::Idle));
}

#[test]
fn an_action_on_a_duplicate_label_is_refused_when_its_place_moved() {
    let mut s = Sim::new();
    s.desk.replace_items(&two_deletes());
    let view = s.desk.snapshot(s.now);
    let second = s.desk.ids_of("Delete")[1];
    let e = s.epoch.current();
    // Two items in front: both Deletes moved, none sits where the recorded one did.
    s.desk.replace_items(&[
        ("AXButton", "Archive"),
        ("AXButton", "Mark Read"),
        ("AXButton", "Delete"),
        ("AXButton", "Delete"),
        ("AXButton", "Reply"),
    ]);
    s.action_in(&view, ra(Action::Press, Some(second)), e);
    let fx = s.snap();
    assert_no_actions(&fx);
    one_not_delivered(&fx, "stale_target");
}

#[test]
fn an_action_on_a_duplicate_label_finds_the_right_one_in_an_unchanged_tree() {
    // Control: nothing moved, so the anchor singles out the SECOND Delete.
    let mut s = Sim::new();
    s.desk.replace_items(&two_deletes());
    let second = s.desk.ids_of("Delete")[1];
    s.do_action(ra(Action::Press, Some(second)));
    let fx = s.snap();
    let a = asks(&fx);
    assert_eq!(a.len(), 1, "delete is a lexicon risk: {fx:?}");
    let fx = approve(&mut s, &a[0].id);
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(
        p[0].action.target,
        Some(second),
        "the second Delete, not the first"
    );
}

#[test]
fn an_approved_action_is_relocated_by_its_anchor_after_the_tree_shifted() {
    let mut s = Sim::new();
    let send_then = s.desk.id_of("Send");
    s.do_action(ra(Action::Press, Some(send_then)));
    let fx = s.snap();
    let req = asks(&fx)[0].clone();
    s.advance(10_000);
    s.desk.replace_items(&mail_with(&[("AXButton", "Archive")]));
    let send_now = s.desk.id_of("Send");
    assert_ne!(send_then, send_now);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "the ask is 10 s old: {fx:?}"
    );
    let fx = s.snap();
    let snap = s.last_snapshot.clone().unwrap();
    let p = performs(&fx);
    assert_eq!(
        p.len(),
        1,
        "the approval carries over to the same button: {fx:?}"
    );
    assert_eq!(
        p[0].action.target,
        Some(send_now),
        "bound to the node as it is now, not the stale id"
    );
    assert_eq!(p[0].snap, snap.id);
}

// ---- A re-bound approval needs the anchor, not just an equal identity ----------------------

#[test]
fn an_approved_duplicate_is_refused_when_the_tree_shifted_before_the_approval() {
    let mut s = Sim::new();
    s.desk.replace_items(&two_deletes());
    let req = s.run_to_ask("click the second delete button");
    assert_eq!(req.reason, "lexicon");
    s.advance(10_000);
    // One item inserted in front: "the second delete" is now a different button than the one asked about.
    s.desk.replace_items(&[
        ("AXButton", "Archive"),
        ("AXButton", "Delete"),
        ("AXButton", "Delete"),
        ("AXButton", "Reply"),
    ]);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert!(!has_perform(&fx), "{fx:?}");
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    let fx = s.snap();
    assert!(
        !has_perform(&fx),
        "identical labels are not the same button: {fx:?}"
    );
    one_not_delivered(&fx, "stale_target");
}

#[test]
fn an_approved_duplicate_still_performs_when_both_kept_their_place() {
    // Control: an item appended AFTER them changes no index among the duplicates.
    let mut s = Sim::new();
    s.desk.replace_items(&two_deletes());
    let second = s.desk.ids_of("Delete")[1];
    let req = s.run_to_ask("click the second delete button");
    s.advance(10_000);
    s.desk.replace_items(&[
        ("AXButton", "Delete"),
        ("AXButton", "Delete"),
        ("AXButton", "Reply"),
        ("AXButton", "Archive"),
    ]);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, Some(second));
}

// ---- A key without a target binds the live focus, like a typed text ------------------

#[test]
fn a_key_without_a_target_is_bound_to_the_live_focused_element() {
    let mut s = Sim::new();
    s.desk.focus_on("Search");
    let search = s.desk.id_of("Search");
    s.do_action(ra(Action::Key(combo("down", false)), None));
    let fx = s.snap();
    let snap = s.last_snapshot.clone().unwrap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::Key(combo("down", false)));
    assert_eq!(
        p[0].action.target,
        Some(search),
        "the act-time focus check needs a target to enforce"
    );
    assert_eq!(p[0].anchor, &Some(anchor_of(&snap, search)));
}

#[test]
fn enter_in_the_search_field_is_safe_and_bound_to_it() {
    let mut s = Sim::new();
    s.desk.focus_on("Search");
    let search = s.desk.id_of("Search");
    s.do_action(ra(Action::Key(combo("enter", false)), None));
    let fx = s.snap();
    assert!(asks(&fx).is_empty(), "{fx:?}");
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, Some(search));
}

#[test]
fn a_key_with_nothing_focused_stays_unbound() {
    let mut s = Sim::new();
    s.do_action(ra(Action::Key(combo("down", false)), None));
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, None, "no focus, nothing to bind");
    assert_eq!(p[0].anchor, &None);
}

#[test]
fn a_risky_key_is_bound_before_it_is_parked_so_the_approval_keeps_the_binding() {
    let mut s = Sim::new();
    s.desk.focus_on("Body");
    let body = s.desk.id_of("Body");
    // cmd+return sends.
    s.do_action(ra(Action::Key(combo("return", true)), None));
    let fx = s.snap();
    let a = asks(&fx);
    assert_eq!(a.len(), 1, "{fx:?}");
    assert_eq!(a[0].reason, "key_combo");
    let fx = approve(&mut s, &a[0].id);
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, Some(body));
    assert!(p[0].anchor.is_some());
}

#[test]
fn a_key_that_names_its_own_target_keeps_it() {
    let mut s = Sim::new();
    s.desk.focus_on("Search");
    let search = s.desk.id_of("Search");
    s.do_action(ra(Action::Key(combo("down", false)), Some(search)));
    let fx = s.snap();
    assert_eq!(performs(&fx)[0].action.target, Some(search));
}

// ---- See the rewritten confirmation tests in section 5; the survival of the sheet across
//      voice epoch bumps is also pinned by `an_epoch_bumped_by_someone_else_does_not_void_...`.

// ---- Epochs on planner lines and planner-done ----------------------------------------------

#[test]
fn a_planner_line_runs_in_the_planners_epoch_and_does_not_cancel_its_own_planner() {
    let mut s = Sim::new();
    s.text("open Notes and then type hi");
    s.snap();
    let pe = s.planner.started[0].epoch;
    assert_eq!(pe, s.epoch.current());
    let view = s.desk.snapshot(s.now);
    let reply = s.desk.id_of("Reply");
    let fx = s.action_in(&view, ra(Action::Press, Some(reply)), pe);
    assert!(
        !has_cancel_planner(&fx),
        "a line of the planner must not cancel the planner: {fx:?}"
    );
    assert_eq!(s.planner.cancels, 0);
    assert_eq!(
        s.epoch.current(),
        pe,
        "a planner line is not a new utterance"
    );
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].epoch, pe);
    let id = p[0].id;
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_eq!(
        receipts(&fx)[0].disposition,
        UiDisposition::DeliveredVerified
    );
    // Once the task has acted the HUD says Acting while the planner works on the rest.
    assert_eq!(
        last_state(&fx),
        Some(UiState::Acting),
        "the planner is still working on the rest"
    );
    let fx = s.planner_done();
    assert_eq!(last_state(&fx), Some(UiState::Idle));
    assert_eq!(
        s.planner.cancels, 0,
        "a planner that finished is never cancelled"
    );
}

#[test]
fn a_planner_line_from_a_stale_epoch_is_dropped_without_a_trace() {
    let mut s = Sim::new();
    s.text("open Notes and then type hi");
    s.snap();
    let pe = s.planner.started[0].epoch;
    let view = s.desk.snapshot(s.now);
    let reply = s.desk.id_of("Reply");
    // The user talks over it with a new command: new epoch, the planner is cancelled (by
    // the command's final, not its speech start).
    say(&mut s, 2, "click Get Mail");
    let fx = s.action_in(&view, ra(Action::Press, Some(reply)), pe);
    assert!(
        fx.is_empty(),
        "a line of a cancelled planner changes nothing: {fx:?}"
    );
    // It does not come back later either: the next snapshot serves the new command only.
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Get Mail")));
}

#[test]
fn a_planner_line_after_a_stop_or_an_external_bump_is_dropped() {
    for how in ["stop", "bump"] {
        let mut s = Sim::new();
        let pe = s.epoch.current();
        let view = s.desk.snapshot(s.now);
        let reply = s.desk.id_of("Reply");
        if how == "stop" {
            s.step(Input::Stop);
        } else {
            s.epoch.bump();
        }
        let fx = s.action_in(&view, ra(Action::Press, Some(reply)), pe);
        assert!(fx.is_empty(), "{how}: {fx:?}");
    }
}

#[test]
fn a_done_from_a_planner_that_was_replaced_does_not_end_the_new_one() {
    let mut s = Sim::new();
    s.text("open Notes and then type hi");
    s.snap();
    let old = s.planner.started[0].epoch;
    s.text("open Mail and then type hello");
    s.snap();
    assert_eq!(s.planner.started.len(), 2);
    let new = s.planner.started[1].epoch;
    assert!(new > old);
    let fx = s.step(Input::PlannerDone { epoch: old });
    assert!(
        states(&fx).is_empty(),
        "the old planner's end says nothing about the new one: {fx:?}"
    );
    // The new planner is still active: a new utterance cancels it.
    let cancels = s.planner.cancels;
    let fx = s.text("click Reply");
    assert!(
        has_cancel_planner(&fx),
        "the newer planner must still be cancellable: {fx:?}"
    );
    assert_eq!(s.planner.cancels, cancels + 1);
}

#[test]
fn the_done_of_the_current_planner_ends_the_turn() {
    let mut s = Sim::new();
    s.text("open Notes and then type hi");
    s.snap();
    let pe = s.planner.started[0].epoch;
    let fx = s.step(Input::PlannerDone { epoch: pe });
    assert_eq!(last_state(&fx), Some(UiState::Idle));
    assert!(
        !has_cancel_planner(&s.text("click Reply")),
        "a finished planner is not cancelled"
    );
}

// ---- Numbered snapshot requests, only the latest answer counts ------------------------------

#[test]
fn every_snapshot_request_has_its_own_larger_number() {
    let mut s = Sim::new();
    let r1 = the_req(&s.text("click Reply"));
    s.step(Input::Stop);
    let r2 = the_req(&s.text("click Reply"));
    // A speech start prefetches only with nothing in progress.
    s.step(Input::Stop);
    let r3 = the_req(&s.step(speech_start(3)));
    assert!(
        r1 < r2 && r2 < r3,
        "requests must be numbered: {r1} {r2} {r3}"
    );
}

#[test]
fn a_retake_is_a_new_request() {
    let mut s = Sim::new();
    let r1 = the_req(&s.text("click Reply"));
    s.advance(10);
    s.step(Input::Desk(DeskEvent::WindowCreated {
        pid: MAIL_PID,
        at_ms: 1_010,
    }));
    let fx = s.snap_taken_at(1_005); // the read began before the window appeared
    let r2 = the_req(&fx);
    assert!(r2 > r1, "{r1} then {r2}");
}

#[test]
fn an_answer_to_a_superseded_request_is_ignored() {
    let mut s = Sim::new();
    let r1 = the_req(&s.text("click Reply"));
    s.advance(10);
    let r2 = the_req(&s.text("click Get Mail")); // a new utterance: a new request
    assert_ne!(r1, r2, "the second turn must ask for its own snapshot");
    let fx = s.snap_for(r1); // the first read was already on its way
    assert_no_actions(&fx);
    let fx = s.snap_for(r2);
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Get Mail")));
}

#[test]
fn an_answer_from_before_a_resume_does_not_serve_the_resumed_turn() {
    let mut s = Sim::new();
    let r1 = the_req(&s.text("click Reply"));
    s.advance(100);
    s.user(key_down(0)); // the user takes over
    s.advance(1_600);
    let fx = s.tap_tick(); // and lets go: the parked turn asks again
    let r2 = the_req(&fx);
    assert!(r2 > r1, "{r1} then {r2}");
    let fx = s.snap_for(r1); // read while the user had the mouse
    assert_no_actions(&fx);
    let fx = s.snap_for(r2);
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_request_that_predates_the_last_perform_cannot_vouch_for_the_screen_afterwards() {
    // The sheet outlives a speech_start, so the prefetch the speech_start asked for is still
    // out when the approved click is performed. Its read began before the click.
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let r_pre = the_req(&s.step(speech_start(5)));
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    let id = p[0].id;
    s.snap_for(r_pre); // arrives after the click was issued
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let fx = s.step(final_text(5, 2, "click Reply"));
    assert!(
        !has_perform(&fx),
        "the stale prefetch must not be used to click: {fx:?}"
    );
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "a fresh look is needed after our own click: {fx:?}"
    );
}

#[test]
fn a_snapshot_with_id_zero_is_refused() {
    let mut s = Sim::new();
    s.text("click Reply");
    let mut snap = s.desk.snapshot(s.now);
    snap.id = SnapshotId(0); // "no snapshot": the Desktop never hands this out
    let req = s.last_req;
    let fx = s.step(Input::Snapshot {
        req,
        result: Ok(snap),
    });
    assert!(!has_perform(&fx), "{fx:?}");
    assert_no_actions(&fx);
}

// ---- Confirm ids are unique across runtime instances ----------------------------------------

#[test]
fn confirm_ids_are_unique_across_runtime_instances() {
    let ids: Vec<String> = (0..5)
        .map(|_| Sim::new().run_to_ask("click Send").id)
        .collect();
    let distinct: std::collections::HashSet<&String> = ids.iter().collect();
    assert_eq!(
        distinct.len(),
        ids.len(),
        "a restarted runtime must not hand out an id a stale sheet may still hold: {ids:?}"
    );
}

#[test]
fn an_answer_with_another_runtimes_id_is_unknown() {
    let mut a = Sim::new();
    let mut b = Sim::new();
    let ra = a.run_to_ask("click Send");
    let rb = b.run_to_ask("click Send");
    assert_ne!(ra.id, rb.id);
    assert!(
        b.confirm(&ra.id, ConfirmAnswer::Once).is_empty(),
        "b must not accept a's sheet answer"
    );
    assert!(!b.rt.is_pending(&ra.id, b.now));
    assert!(b.rt.is_pending(&rb.id, b.now), "b's own sheet is untouched");
}

// ---- Honest receipts for interrupted work ---------------------------------------------------

#[test]
fn a_voided_performs_late_delivery_is_reported_with_the_actuations_disposition() {
    use Delivery::*;
    use VerifyOutcome::*;
    let table = [
        (Sent, Verified, UiDisposition::DeliveredVerified),
        (SentUncertain, Verified, UiDisposition::DeliveredVerified),
        (Sent, NoEvidence, UiDisposition::DeliveredUnverified),
        (
            SentUncertain,
            NoEvidence,
            UiDisposition::DeliveredUnverified,
        ),
        (
            NotPerformed(AxErr::ActionUnsupported),
            NoEvidence,
            UiDisposition::NotDelivered,
        ),
        (
            Refused(RefuseReason::StaleEpoch),
            NoEvidence,
            UiDisposition::NotDelivered,
        ),
        (
            Refused(RefuseReason::UserActive),
            NoEvidence,
            UiDisposition::NotDelivered,
        ),
    ];
    for (d, v, want) in table {
        let mut s = Sim::new();
        let id = s.run_to_perform("click Reply");
        s.advance(40);
        s.text("click Get Mail"); // voids it
        let fx = s.deliver(id, d, v);
        let r = assert_interrupted(&fx, id);
        assert_eq!(r.disposition, want, "{d:?}/{v:?}");
        if want != UiDisposition::NotDelivered {
            assert!(
                !r.retry_safe,
                "{d:?}/{v:?}: the click may have landed, retrying is not safe"
            );
        }
        // Never retried: the only Perform that follows is the new command's.
        let fx = s.snap();
        let p = performs(&fx);
        assert_eq!(p.len(), 1, "{d:?}/{v:?}: {fx:?}");
        assert_eq!(
            p[0].action.target,
            Some(s.desk.id_of("Get Mail")),
            "{d:?}/{v:?}"
        );
    }
}

#[test]
fn the_interrupted_receipt_keeps_the_performs_epoch_and_timing() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply"); // at 1000
    let e_old = s.epoch.current();
    s.advance(40);
    s.text("click Get Mail");
    s.advance(25);
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let r = assert_interrupted(&fx, id);
    assert_eq!(
        r.epoch, e_old.0,
        "the receipt belongs to the epoch the click was performed in"
    );
    assert_eq!(r.ms, 65, "Perform to Delivered, as for any receipt");
}

#[test]
fn a_voided_performs_delivery_is_reported_once() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.step(Input::Stop);
    assert_interrupted(&s.deliver(id, Delivery::Sent, VerifyOutcome::Verified), id);
    assert!(
        s.deliver(id, Delivery::Sent, VerifyOutcome::Verified)
            .is_empty(),
        "a delivery is reported once"
    );
    assert!(
        s.deliver(id + 1, Delivery::Sent, VerifyOutcome::Verified)
            .is_empty(),
        "an id never performed stays silent"
    );
}

#[test]
fn a_late_receipt_does_not_clobber_the_state_of_the_newer_turn() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    let fx = s.text("click Get Mail");
    assert_eq!(last_state(&fx), Some(UiState::Thinking));
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_interrupted(&fx, id);
    assert!(
        !states(&fx).contains(&UiState::Idle),
        "the new command is still being worked on: {fx:?}"
    );
}

#[test]
fn a_perform_dropped_because_another_is_in_flight_says_interrupted_and_settles() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    let e = s.epoch.current();
    let view = s.desk.snapshot(s.now);
    let get_mail = s.desk.id_of("Get Mail");
    // Same epoch: not a new turn, so the first Perform is still the live one.
    let mut fx = s.action_in(&view, ra(Action::Press, Some(get_mail)), e);
    if !snapshot_requests(&fx).is_empty() {
        fx.extend(s.snap());
    }
    assert!(!has_perform(&fx), "one at a time: {fx:?}");
    one_not_delivered(&fx, "interrupted");
    assert!(
        last_state(&fx).is_some_and(|st| st != UiState::Thinking),
        "the UI must not hang in Thinking: {fx:?}"
    );
    // The first one is unaffected.
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let r = receipts(&fx);
    assert_eq!(r.len(), 1, "{fx:?}");
    assert_eq!(
        (r[0].disposition, r[0].reason.as_deref()),
        (UiDisposition::DeliveredVerified, None)
    );
}

// ---- The shared kill flag is read, not only written ----------------------------------------

#[test]
fn the_shared_kill_flag_kills_the_runtime_on_its_next_step() {
    let mut s = Sim::new();
    let e = s.epoch.current();
    s.kill.store(true, Ordering::SeqCst); // the executor's shutdown / an external stop
    let fx = s.step(Input::Tick);
    assert_eq!(last_state(&fx), Some(UiState::Killed), "{fx:?}");
    assert!(has_cancel_planner(&fx), "{fx:?}");
    assert!(s.epoch.current() > e, "everything in flight is void");
    assert!(
        s.kill.load(Ordering::SeqCst),
        "the flag stays set until a Reset"
    );
    // (A typed command now re-arms; an already-resolved action stays refused while killed.)
    assert_no_actions(&s.do_action(ra(Action::Press, Some(NodeId(1)))));
    assert_no_actions(&s.step(speech_start(3)));
    assert_no_actions(&s.snap());
    // Re-armed by a Reset like any kill.
    let fx = s.reset();
    assert_eq!(last_state(&fx), Some(UiState::Idle));
    assert!(!s.kill.load(Ordering::SeqCst));
    s.advance(10);
    assert!(s.run_to_perform("click Reply") >= 1);
}

#[test]
fn an_external_kill_cancels_a_pending_confirmation() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.kill.store(true, Ordering::SeqCst);
    let fx = s.step(Input::Tick);
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Cancelled)],
        "{fx:?}"
    );
    one_not_delivered(&fx, "cancelled");
    assert!(!s.rt.is_pending(&req.id, s.now));
    assert!(s.confirm(&req.id, ConfirmAnswer::Once).is_empty());
}

#[test]
fn an_external_kill_makes_an_in_flight_performs_late_delivery_interrupted() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.kill.store(true, Ordering::SeqCst);
    let fx = s.step(Input::Tick);
    assert_eq!(last_state(&fx), Some(UiState::Killed));
    assert_interrupted(&s.deliver(id, Delivery::Sent, VerifyOutcome::Verified), id);
}

#[test]
fn the_runtimes_own_kill_is_not_handled_twice() {
    let mut s = Sim::new();
    s.user(key_down(ESC_KEYCODE));
    s.advance(100);
    s.user(key_down(ESC_KEYCODE)); // Esc Esc: the runtime sets the flag itself
    let e = s.epoch.current();
    let cancels = s.planner.cancels;
    let fx = s.step(Input::Tick); // and reads it back
    assert!(fx.is_empty(), "the kill it set itself is not news: {fx:?}");
    assert_eq!(s.epoch.current(), e);
    assert_eq!(s.planner.cancels, cancels);
}

// ---- Format characters in the confirm-sheet summary ----------------------------------------

/// The characters that change how text is shown: bidi embeddings and isolates, zero-width and direction marks,
/// the Unicode line and paragraph separators.
fn format_hazards() -> Vec<char> {
    ('\u{202A}'..='\u{202E}')
        .chain('\u{2066}'..='\u{2069}')
        .chain('\u{200B}'..='\u{200F}')
        .chain(['\u{2028}', '\u{2029}'])
        .collect()
}

fn assert_hazard_escaped(summary: &str, c: char, around: &[&str]) {
    assert!(
        !summary.contains(c),
        "U+{:04X} reaches the sheet raw: {summary:?}",
        c as u32
    );
    let esc = format!("\\u{:04x}", c as u32);
    assert!(
        summary.to_lowercase().contains(&esc),
        "U+{:04X} should show as {esc} in the summary: {summary:?}",
        c as u32
    );
    assert!(
        !summary.contains('\n') && !summary.contains('\r'),
        "{summary:?}"
    );
    for part in around {
        assert!(
            summary.contains(part),
            "the visible text {part:?} must survive: {summary:?}"
        );
    }
}

#[test]
fn a_label_with_format_characters_is_escaped_in_the_confirm_summary() {
    for c in format_hazards() {
        let title = format!("Send {c} now");
        let mut s = Sim::new();
        s.desk.replace_items(&[("AXButton", title.as_str())]);
        s.do_action(ra(Action::Press, Some(NodeId(1))));
        let fx = s.snap();
        let a = asks(&fx);
        assert_eq!(a.len(), 1, "U+{:04X}: {fx:?}", c as u32);
        assert_hazard_escaped(&a[0].summary, c, &["Send", "now"]);
    }
}

#[test]
fn typed_text_with_format_characters_is_escaped_in_the_confirm_summary() {
    for c in format_hazards() {
        let mut s = Sim::new();
        s.desk.focus_on("Body");
        let body = s.desk.id_of("Body");
        // Typed text is never scanned for words; a trailing U+0003 (a command char) is what makes the sheet ask.
        s.do_action(ra(
            Action::TypeText(format!("pay {c} bob\u{3}")),
            Some(body),
        ));
        let fx = s.snap();
        let a = asks(&fx);
        assert_eq!(a.len(), 1, "U+{:04X}: {fx:?}", c as u32);
        assert_hazard_escaped(&a[0].summary, c, &["pay", "bob"]);
    }
}

#[test]
fn a_key_name_with_format_characters_is_not_a_denylisted_key_so_no_sheet_shows_it() {
    // Only consequential actions are confirmed. Keys ask only when they are on the
    // denylist, and a name with a format character never matches it, so there is no sheet whose
    // summary could carry the hazard (the typed-text and label cases above still cover the escaping).
    for c in format_hazards() {
        let mut s = Sim::new();
        s.do_action(ra(Action::Key(combo(&format!("a{c}b"), true)), None));
        let fx = s.snap();
        assert!(asks(&fx).is_empty(), "U+{:04X}: {fx:?}", c as u32);
        assert_eq!(performs(&fx).len(), 1, "U+{:04X}: {fx:?}", c as u32);
    }
}

#[test]
fn a_long_run_of_format_characters_does_not_blow_up_the_summary() {
    let title = format!("Send{}", "\u{202E}".repeat(500));
    let mut s = Sim::new();
    s.desk.replace_items(&[("AXButton", title.as_str())]);
    s.do_action(ra(Action::Press, Some(NodeId(1))));
    let fx = s.snap();
    let a = asks(&fx);
    assert_eq!(a.len(), 1, "{fx:?}");
    assert!(!a[0].summary.contains('\u{202E}'), "{:?}", a[0].summary);
    assert!(
        a[0].summary.chars().count() < 600,
        "the sheet line stays short: {} chars",
        a[0].summary.chars().count()
    );
}

// ---- A stale takeover signal is not news ---------------------------------------------------

#[test]
fn a_pause_signal_the_cell_does_not_confirm_is_ignored() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    let e = s.epoch.current();
    let fx = s.step(Input::Takeover(Signal::Pause)); // the cell says nothing is paused
    assert!(fx.is_empty(), "{fx:?}");
    assert_eq!(
        s.epoch.current(),
        e,
        "an unconfirmed pause must not void the click in flight"
    );
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let r = receipts(&fx);
    assert_eq!(r.len(), 1, "{fx:?}");
    assert_eq!(
        (r[0].disposition, r[0].reason.as_deref()),
        (UiDisposition::DeliveredVerified, None)
    );
}

#[test]
fn a_kill_signal_the_cell_does_not_confirm_is_ignored() {
    let mut s = Sim::new();
    let e = s.epoch.current();
    let fx = s.step(Input::Takeover(Signal::Kill));
    assert!(fx.is_empty(), "{fx:?}");
    assert!(
        !s.kill.load(Ordering::SeqCst),
        "a kill the cell never saw must not set the executor's flag"
    );
    assert_eq!(s.epoch.current(), e);
    assert_eq!(s.planner.cancels, 0);
    assert_eq!(
        snapshot_requests(&s.text("click Reply")).len(),
        1,
        "the runtime is alive"
    );
}

#[test]
fn a_pause_the_cell_has_already_resumed_does_not_park_the_turn() {
    let mut s = Sim::new();
    s.text("click Reply");
    let e = s.epoch.current();
    // The user touched the mouse and let go while the Pause signal sat in the channel.
    s.cell.publish(true, false, s.now);
    s.cell.publish(false, false, s.now + 1);
    let fx = s.step(Input::Takeover(Signal::Pause));
    assert!(fx.is_empty(), "{fx:?}");
    assert_eq!(
        s.epoch.current(),
        e,
        "no epoch bump for a pause that is over"
    );
    let fx = s.step(Input::Takeover(Signal::Resume));
    assert!(fx.is_empty(), "{fx:?}");
    // The snapshot the turn was waiting for is still good: no re-snapshot detour.
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

// ---- Runtime::set_policy (the executor's `Command::SetPolicy`) ------------------------------

#[test]
fn set_policy_replaces_the_book_for_the_next_classification() {
    let mut s = Sim::new(); // Mail is allowed
    let mut p = AppPolicy::default();
    p.deny(MAIL_BUNDLE);
    s.rt.set_policy(p.clone());
    assert_eq!(s.rt.policy(), &p);
    let fx = s.text("click Reply");
    assert_no_actions(&fx);
    one_not_delivered(&fx, "blocked_denied_app");
}

#[test]
fn an_app_that_settings_allows_is_acted_in() {
    let mut s = Sim::with_policy(AppPolicy::default());
    s.rt.set_policy(allowing(MAIL_BUNDLE));
    let id = s.run_to_perform("click Reply");
    assert!(id >= 1);
}

#[test]
fn set_policy_leaves_a_pending_confirmation_alone() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.rt.set_policy(AppPolicy::default());
    assert!(s.rt.is_pending(&req.id, s.now));
    assert_eq!(
        performs(&approve(&mut s, &req.id)).len(),
        1,
        "an approval is not classified again"
    );
}

// ---- An approval the human gave is never lost without a word -----------------

/// "click Send" is asked, the mouse travels to the sheet (a pause), the human approves: the approved
/// action is now parked until the resume.
fn parked_approval(s: &mut Sim) -> ConfirmRequest {
    let req = s.run_to_ask("click Send");
    let fx = s.user(UserInput::MouseMove {
        dx: 40.0,
        dy: 40.0,
        tagged: false,
    });
    assert_eq!(last_state(&fx), Some(UiState::Paused));
    s.advance(100);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_no_actions(&fx);
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Approved)],
        "{fx:?}"
    );
    req
}

/// Quiet for the idle period: the tap's machine resumes, the parked approval re-snapshots, and the
/// snapshot is answered.
fn resume_and_snap(s: &mut Sim) -> Vec<Effect> {
    s.advance(1_600);
    let fx = s.tap_tick();
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "the resume re-snapshots first: {fx:?}"
    );
    assert!(!has_perform(&fx), "{fx:?}");
    s.snap()
}

#[test]
fn a_parked_approval_survives_a_speech_start_and_a_spoken_yes_and_performs_once_at_the_resume() {
    for said in ["yes", "yeah, go ahead"] {
        let mut s = Sim::new();
        let _ = parked_approval(&mut s);
        s.advance(50);
        let fx = s.step(speech_start(7));
        assert_no_actions(&fx);
        assert!(
            receipts(&fx).is_empty(),
            "{said}: a speech_start cancels nothing: {fx:?}"
        );
        let fx = s.step(final_text(7, 2, said));
        assert_no_actions(&fx);
        assert!(
            receipts(&fx).is_empty(),
            "{said}: a spoken yes is a no-op: {fx:?}"
        );

        let fx = resume_and_snap(&mut s);
        let p = performs(&fx);
        assert_eq!(p.len(), 1, "{said}: the approved click was lost: {fx:?}");
        assert_eq!(p[0].action.target, Some(s.desk.id_of("Send")), "{said}");
        assert_eq!(p[0].action.action, Action::Press, "{said}");
        assert_eq!(p[0].epoch, s.epoch.current(), "{said}");
        let id = p[0].id;
        let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        let r = receipts(&fx);
        assert_eq!(r.len(), 1, "{said}: {fx:?}");
        assert_eq!(
            (r[0].disposition, r[0].reason.as_deref()),
            (UiDisposition::DeliveredVerified, None),
            "{said}"
        );

        // Exactly once: nothing replays it.
        s.advance(5_000);
        assert_no_actions(&s.step(Input::Tick));
        assert_no_actions(&s.tap_tick());
    }
}

#[test]
fn a_parked_approval_survives_an_epoch_bump_made_by_the_voice_thread() {
    let mut s = Sim::new();
    let _ = parked_approval(&mut s);
    // The forwarder bumps on a speech_start before the event reaches the loop (and a second time for
    // the next utterance): the runtime sees only the epoch move.
    s.epoch.bump();
    s.epoch.bump();
    let fx = s.step(Input::Tick);
    assert_no_actions(&fx);
    assert!(
        receipts(&fx).is_empty(),
        "an epoch bump alone cancels nothing: {fx:?}"
    );

    let fx = resume_and_snap(&mut s);
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Send")));
    assert_eq!(p[0].epoch, s.epoch.current());
}

type Voider = Box<dyn Fn(&mut Sim) -> Vec<Effect>>;

fn void(f: impl Fn(&mut Sim) -> Vec<Effect> + 'static) -> Voider {
    Box::new(f)
}

#[test]
fn a_parked_approval_is_voided_only_by_a_new_command_a_stop_or_a_kill_and_says_cancelled() {
    // (name, what happens, is it a new command that must then run instead of the approval)
    let cases: Vec<(&str, Voider, bool)> = vec![
        ("typed command", void(|s| s.text("click Get Mail")), true),
        (
            "final without a speech_start",
            void(|s| s.step(final_text(7, 2, "click Get Mail"))),
            true,
        ),
        (
            "speech_start then a command final",
            void(|s| {
                let mut fx = s.step(speech_start(7));
                fx.extend(s.step(final_text(7, 2, "click Get Mail")));
                fx
            }),
            true,
        ),
        ("Input::Stop", void(|s| s.step(Input::Stop)), false),
        ("typed stop", void(|s| s.text("stop")), false),
        (
            "speech_start then a spoken stop",
            void(|s| {
                let mut fx = s.step(speech_start(7));
                fx.extend(s.step(final_text(7, 2, "never mind")));
                fx
            }),
            false,
        ),
        (
            "external kill flag",
            void(|s| {
                s.kill.store(true, Ordering::SeqCst);
                s.step(Input::Tick)
            }),
            false,
        ),
        (
            "Esc Esc",
            void(|s| {
                let mut fx = s.user(key_down(ESC_KEYCODE));
                s.advance(100);
                fx.extend(s.user(key_down(ESC_KEYCODE)));
                fx
            }),
            false,
        ),
    ];
    for (name, void, new_command) in cases {
        let mut s = Sim::new();
        let _ = parked_approval(&mut s);
        s.advance(50);
        let fx = void(&mut s);
        let cancelled = receipts(&fx)
            .into_iter()
            .filter(|r| {
                r.disposition == UiDisposition::NotDelivered
                    && r.reason.as_deref() == Some("cancelled")
            })
            .count();
        assert_eq!(
            cancelled, 1,
            "{name}: the approved action was dropped without a receipt: {fx:?}"
        );
        assert!(!has_perform(&fx), "{name}: {fx:?}");

        if new_command {
            // The approval is gone for good: the new command is the one that runs.
            let fx = resume_and_snap(&mut s);
            let p = performs(&fx);
            assert_eq!(p.len(), 1, "{name}: {fx:?}");
            assert_eq!(
                p[0].action.target,
                Some(s.desk.id_of("Get Mail")),
                "{name}: the old approval ran instead"
            );
        } else if !s.kill.load(Ordering::SeqCst) {
            s.advance(1_600);
            let fx = s.tap_tick();
            assert_no_actions(&fx);
        }
    }
}

#[test]
fn an_approval_waiting_for_its_snapshot_is_cancelled_loudly_by_a_new_command_or_a_stop() {
    for (name, cancel) in [
        ("typed command", Input::Text("click Get Mail".into())),
        ("stop", Input::Stop),
    ] {
        let mut s = Sim::new();
        let req = s.run_to_ask("click Send");
        s.advance(10_000); // the snapshot it was asked on is old: the approval takes a new one first
        let fx = s.confirm(&req.id, ConfirmAnswer::Once);
        assert_eq!(snapshot_requests(&fx).len(), 1, "{name}: {fx:?}");
        let fx = s.step(cancel);
        one_not_delivered_in(&fx, "cancelled");
        let fx = s.snap();
        assert!(
            performs(&fx)
                .iter()
                .all(|p| p.action.target != Some(s.desk.id_of("Send"))),
            "{name}: the cancelled approval ran: {fx:?}"
        );
    }
}

#[test]
fn an_approval_whose_snapshot_request_was_superseded_by_a_speech_start_is_not_silently_lost() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.advance(10_000);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    let mut all = Vec::new();
    all.extend(s.step(speech_start(7))); // prefetches a newer snapshot request
    all.extend(s.step(final_text(7, 2, "yes")));
    all.extend(s.snap()); // answers the newest request
    let p = performs(&all).len();
    assert!(p <= 1, "{all:?}");
    assert!(
        p == 1 || !receipts(&all).is_empty(),
        "the approved action neither ran nor was reported: it was lost silently: {all:?}"
    );
    assert_ne!(
        last_state(&all),
        Some(UiState::Thinking),
        "the UI must not hang in Thinking: {all:?}"
    );
}

// ---- The planner loop ---------------------------------------------------------------------
// A planner turn ends without `done` after running some lines: the port asks for a replan
// (`Input::PlannerReplan`), the runtime takes a new snapshot and starts the planner again in the same
// task with what happened to its lines. A failed line stops the rest of the turn; a confirmation ends
// the planner's task.

/// A planner task is running on Mail (text -> snapshot -> StartPlanner); returns its epoch.
fn planner_task(s: &mut Sim) -> Epoch {
    s.text("open Notes and then type hi");
    s.snap();
    assert_eq!(s.planner.started.len(), 1);
    s.planner.started[0].epoch
}

/// One planner line (press `title`) through snapshot and perform; returns the Perform's id.
fn planner_press(s: &mut Sim, title: &str, pe: Epoch) -> u64 {
    let view = s.desk.snapshot(s.now);
    let target = s.desk.id_of(title);
    let fx = s.action_in(&view, ra(Action::Press, Some(target)), pe);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    p[0].id
}

#[test]
fn a_replan_starts_the_planner_again_with_the_new_screen_and_the_receipts() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    assert_eq!(s.planner.started[0].turn, TurnInfo::default());
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);

    let fx = s.step(Input::PlannerReplan { epoch: pe });
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "the screen the press used is spent: {fx:?}"
    );
    assert!(planner_starts(&fx).is_empty(), "not before the snapshot");
    let fx = s.snap();
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    assert_eq!(starts[0].epoch, pe, "same task, same epoch");
    assert_eq!(starts[0].msg, "open Notes and then type hi");
    assert_eq!(starts[0].model, PlannerModel::Haiku);
    assert_eq!(starts[0].snapshot, s.last_snapshot.clone().unwrap());
    assert_eq!(starts[0].turn.index, 1);
    assert!(!starts[0].turn.user_interacted);
    assert_eq!(
        starts[0].turn.last_turn.len(),
        1,
        "{:?}",
        starts[0].turn.last_turn
    );
    let note = &starts[0].turn.last_turn[0];
    assert!(
        note.contains("Reply") && note.contains("delivered_verified"),
        "{note}"
    );
    // A replan of a turn that performed something keeps the HUD on Acting.
    assert_eq!(last_state(&fx), Some(UiState::Acting));
    assert_eq!(s.planner.started.len(), 2);
    assert_eq!(s.planner.cancels, 0, "a replan is not a cancel");

    // The receipts were handed over once; a second replan starts clean.
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    // The compact per-task history of the earlier turns ("turn 0: ...") travels with every
    // later replan; what is gone is the receipt notes themselves.
    assert!(
        planner_starts(&fx)[0]
            .turn
            .last_turn
            .iter()
            .all(|l| l.starts_with("turn ")),
        "{:?}",
        planner_starts(&fx)[0].turn.last_turn
    );
    assert_eq!(planner_starts(&fx)[0].turn.index, 2);
}

#[test]
fn a_replan_the_planner_does_not_own_changes_nothing() {
    // No planner task at all.
    let mut s = Sim::new();
    assert!(s
        .step(Input::PlannerReplan {
            epoch: s.epoch.current()
        })
        .is_empty());
    // A stale epoch.
    let pe = planner_task(&mut s);
    assert!(s
        .step(Input::PlannerReplan {
            epoch: Epoch(pe.0 + 5)
        })
        .is_empty());
    // After the planner finished.
    s.planner_done();
    assert!(s.step(Input::PlannerReplan { epoch: pe }).is_empty());
    assert_eq!(s.planner.started.len(), 1);
}

#[test]
fn a_replan_after_a_pause_or_a_kill_starts_nothing() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    s.blind(true); // the user took over: the planner is cancelled
    assert_eq!(s.planner.cancels, 1);
    assert!(s.step(Input::PlannerReplan { epoch: pe }).is_empty());

    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    s.step(Input::Stop);
    assert!(s.step(Input::PlannerReplan { epoch: pe }).is_empty());
    assert_eq!(s.planner.started.len(), 1);
}

#[test]
fn a_pause_while_the_replan_waits_for_its_snapshot_ends_the_task() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let fx = s.step(Input::PlannerReplan { epoch: pe });
    assert_eq!(snapshot_requests(&fx).len(), 1);
    s.blind(true);
    assert_eq!(s.planner.cancels, 1);
    s.blind(false);
    // The resume must not start a planner that was cancelled.
    let fx = s.snap();
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
    assert_eq!(s.planner.started.len(), 1);
}

#[test]
fn a_failed_line_stops_the_rest_of_the_turn_and_is_reported_to_the_next_one() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    // Line 1 names an element that is not on the screen: refused as stale.
    let fx = s.do_action(ra(Action::Press, Some(NodeId(999))));
    assert_eq!(snapshot_requests(&fx).len(), 1);
    let fx = s.snap();
    one_not_delivered(&fx, "stale_target");
    assert_no_actions(&fx);
    // Line 2 was already on its way: it is dropped, not run on a screen the plan no longer fits.
    let view = s.desk.snapshot(s.now);
    let reply = s.desk.id_of("Reply");
    let fx = s.action_in(&view, ra(Action::Press, Some(reply)), pe);
    assert!(fx.is_empty(), "{fx:?}");

    // The next turn hears about both, and may act again.
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    let notes = planner_starts(&fx)[0].turn.last_turn.clone();
    assert!(
        notes.iter().any(|n| n.contains("stale_target")),
        "{notes:?}"
    );
    assert!(notes.iter().any(|n| n.contains("skipped")), "{notes:?}");
    planner_press(&mut s, "Reply", pe);
}

/// What the steps of the task are told from (`plan::steps`): the commands before the one that failed went out.
#[test]
fn a_turn_that_stopped_says_which_of_its_commands_went_out_and_worked() {
    let sent = |s: &mut Sim, pe: Epoch| {
        s.step(Input::PlannerReplan { epoch: pe });
        let turn = planner_starts(&s.snap())[0].turn.clone();
        assert!(turn.halted);
        turn.sent
    };
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_type(&mut s, "hello", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    s.do_action(ra(Action::Press, Some(NodeId(999))));
    s.snap();
    assert_eq!(sent(&mut s, pe), Some(vec![true, false]));
    // Counted anew in the next turn.
    s.do_action(ra(Action::Press, Some(NodeId(999))));
    s.snap();
    assert_eq!(sent(&mut s, pe), Some(Vec::new()));
    // A part of a text may be in the field.
    let id = planner_type(&mut s, "hello", pe);
    s.deliver(id, Delivery::SentUncertain, VerifyOutcome::NoEvidence);
    assert_eq!(sent(&mut s, pe), None);
}

/// One planner `type` line into the Mail body through snapshot and perform; returns the Perform's id.
fn planner_type(s: &mut Sim, text: &str, pe: Epoch) -> u64 {
    let view = s.desk.snapshot(s.now);
    let body = s.desk.id_of("Body");
    let fx = s.action_in(&view, ra(Action::TypeText(text.into()), Some(body)), pe);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    p[0].id
}

#[test]
fn a_type_line_whose_echo_did_not_match_stops_the_rest_of_the_turn() {
    // `type` reports `SentUncertain` when a chunk was not echoed: part of the text may be in the field.
    // A following `key enter` would send a truncated message, so the turn stops there.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_type(&mut s, "hello there", pe);
    s.deliver(id, Delivery::SentUncertain, VerifyOutcome::NoEvidence);

    // `key enter` was already on its way: dropped, not performed.
    let view = s.desk.snapshot(s.now);
    let fx = s.action_in(&view, ra(Action::Key(combo("enter", false)), None), pe);
    assert!(!has_perform(&fx), "enter must not be performed: {fx:?}");
    assert!(
        fx.is_empty(),
        "dropped without a trace in the effects, like a failed line: {fx:?}"
    );

    // The next turn hears about the type line and about the skipped one.
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    let notes = planner_starts(&fx)[0].turn.last_turn.clone();
    assert!(
        notes
            .iter()
            .any(|n| n.contains("hello there") && n.contains("delivered_unverified")),
        "{notes:?}"
    );
    assert!(notes.iter().any(|n| n.contains("skipped")), "{notes:?}");
    // And the planner may act again on the new turn.
    planner_press(&mut s, "Reply", pe);
}

/// A form of three fields and a button, and a planner's task on it.
fn task_on_a_form() -> (Sim, Epoch) {
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[
        ("AXIncrementor", "month"),
        ("AXTextField", "Name"),
        ("AXTextField", "Town"),
        ("AXButton", "Get Mail"),
    ]);
    let pe = planner_task(&mut s);
    (s, pe)
}

fn types_into(s: &mut Sim, text: &str, field: &str, pe: Epoch) -> Vec<(u64, Option<NodeId>)> {
    let view = s.desk.snapshot(s.now);
    let on = s.desk.id_of(field);
    let mut fx = s.action_in(&view, ra(Action::TypeText(text.into()), Some(on)), pe);
    if !snapshot_requests(&fx).is_empty() {
        fx = s.snap();
    }
    let done = performs(&fx).into_iter();
    done.map(|p| (p.id, p.action.target)).collect()
}

#[test]
fn a_field_that_could_not_be_filled_does_not_keep_the_other_fields_empty() {
    let (mut s, pe) = task_on_a_form();
    let fails = Delivery::NotPerformed(AxErr::NotATextBox);
    let id = types_into(&mut s, "04122027", "month", pe)[0].0;
    s.deliver(id, fails, VerifyOutcome::NoEvidence);
    for (text, field) in [("Kim", "Name"), ("Oslo", "Town")] {
        let p = types_into(&mut s, text, field, pe);
        assert_eq!(p.len(), 1, "{field} does not depend on the month");
        s.deliver(p[0].0, Delivery::Sent, VerifyOutcome::Verified);
    }
    // The button does: it would send the form without its date. And so does all that comes after it.
    let view = s.desk.snapshot(s.now);
    let button = s.desk.id_of("Get Mail");
    let fx = s.action_in(&view, ra(Action::Press, Some(button)), pe);
    assert!(fx.is_empty(), "{fx:?}");
    assert!(types_into(&mut s, "Bergen", "Town", pe).is_empty());
    // And `done` is not taken.
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    let turn = &planner_starts(&fx)[0].turn;
    assert!(turn.halted && turn.unverified);
    assert!(
        turn.last_turn.iter().any(|n| n.contains("skipped")),
        "{:?}",
        turn.last_turn
    );
}

#[test]
fn what_may_depend_on_the_field_that_failed_does_not_run() {
    let fails = Delivery::NotPerformed(AxErr::NotATextBox);
    for (text, field, result) in [
        // The same field, a line break (it may send the form), and a field that holds a part of the text.
        ("05", "month", fails),
        ("Kim\n", "Name", fails),
        ("Kim", "Name", Delivery::SentUncertain),
    ] {
        let (mut s, pe) = task_on_a_form();
        let id = types_into(&mut s, "04122027", "month", pe)[0].0;
        s.deliver(id, result, VerifyOutcome::NoEvidence);
        let p = types_into(&mut s, text, field, pe);
        assert!(p.is_empty(), "{text:?} into {field} after {result:?}");
    }
    // After a click that failed nothing is known about the screen.
    let (mut s, pe) = task_on_a_form();
    let id = planner_press(&mut s, "Get Mail", pe);
    let fails = Delivery::NotPerformed(AxErr::ActionUnsupported);
    s.deliver(id, fails, VerifyOutcome::NoEvidence);
    assert!(types_into(&mut s, "Kim", "Name", pe).is_empty());
}

#[test]
fn a_date_is_not_typed_into_the_text_box_beside_its_field() {
    let (mut s, pe) = task_on_a_form();
    framed_at(&mut s, 1, 10.0, 100.0);
    framed_at(&mut s, 2, 75.0, 100.0);
    let p = types_into(&mut s, "04122027", "month", pe);
    assert_eq!(p[0].1, Some(s.desk.id_of("month")));
}

#[test]
fn a_type_line_with_no_echo_to_read_does_not_stop_the_turn() {
    // Blind typing (the value cannot be read) is `Sent` with no evidence: nothing says it went wrong,
    // so the rest of the turn runs.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_type(&mut s, "hello", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    planner_press(&mut s, "Reply", pe);
}

#[test]
fn a_verified_type_line_does_not_stop_the_turn() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_type(&mut s, "hello", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    planner_press(&mut s, "Reply", pe);
}

#[test]
fn a_confirmation_ends_the_planners_task() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let view = s.desk.snapshot(s.now);
    let send = s.desk.id_of("Send");
    s.action_in(&view, ra(Action::Press, Some(send)), pe);
    let fx = s.snap();
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    assert!(
        has_cancel_planner(&fx),
        "the rest of the plan is not run behind an open question: {fx:?}"
    );
    assert_eq!(s.planner.cancels, 1);
    // The approval still performs the one action; the task does not go on after it.
    let id = asks(&fx)[0].id.clone();
    let fx = approve(&mut s, &id);
    assert_eq!(performs(&fx).len(), 1);
    assert!(s.step(Input::PlannerReplan { epoch: pe }).is_empty());
}

#[test]
fn a_new_task_starts_at_turn_zero_with_no_old_receipts() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.step(Input::PlannerReplan { epoch: pe });
    s.snap();
    assert_eq!(s.planner.started[1].turn.index, 1);
    s.text("open Mail and then type hello");
    s.snap();
    let last = s.planner.started.last().unwrap();
    assert_eq!(last.turn.index, 0);
    assert!(last.turn.last_turn.is_empty(), "{:?}", last.turn);
    assert!(!last.turn.user_interacted);
    // The voided task is remembered as interrupted; nothing else carries over.
    assert_eq!(last.turn.memory.len(), 1, "{:?}", last.turn.memory);
    assert!(
        last.turn.memory[0].ends_with("(interrupted)"),
        "{:?}",
        last.turn.memory
    );
    assert_eq!(last.msg, "open Mail and then type hello");
}

#[test]
fn only_the_newest_sixteen_receipts_are_kept() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    for _ in 0..20 {
        let id = planner_press(&mut s, "Get Mail", pe);
        s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    }
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    assert_eq!(planner_starts(&fx)[0].turn.last_turn.len(), 16);
}

#[test]
fn a_replan_that_cannot_get_a_fresh_screen_ends_the_task() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    s.step(Input::PlannerReplan { epoch: pe });
    // The desktop cannot read the app.
    let req = s.last_req;
    let fx = s.step(Input::Snapshot {
        req,
        result: Err(SnapshotError::Failed("gone".into())),
    });
    assert!(
        has_cancel_planner(&fx),
        "the planner would wait forever otherwise: {fx:?}"
    );
    assert_eq!(last_state(&fx), Some(UiState::Idle));
}

// ---------------------------------------------------------------------------
// Before, every voice command could be refused with `no_target_app`.
// The tracker only reports an app ACTIVATION, so a user who spoke right after
// Atlas started never gave the runtime a target. (1) the runtime re-reads the front app through its probe when
// it has none, (2) "open <app>" needs no target, (3) the user is told where Atlas acts and what it
// says, as dedicated UI events.
// ---------------------------------------------------------------------------

use std::sync::atomic::AtomicUsize;

/// A probe that answers `answer` and counts its calls.
fn probe(answer: Option<AppRef>) -> (Box<dyn FnMut() -> Option<AppRef> + Send>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    (
        Box::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
            answer.clone()
        }),
        calls,
    )
}

fn calc_app() -> AppRef {
    AppRef {
        pid: 300,
        bundle_id: "com.apple.calculator".into(),
        name: "Calculator".into(),
    }
}

fn says(fx: &[Effect]) -> Vec<(String, SayKind)> {
    ui(fx)
        .into_iter()
        .filter_map(|u| {
            if let UiEvent::Say { text, kind } = u {
                Some((text.clone(), *kind))
            } else {
                None
            }
        })
        .collect()
}

fn target_apps(fx: &[Effect]) -> Vec<Option<String>> {
    ui(fx)
        .into_iter()
        .filter_map(|u| {
            if let UiEvent::State { target_app, .. } = u {
                Some(target_app.clone())
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn open_with_a_name_that_is_no_installed_app_goes_to_the_planner() {
    // Free speech after "open" ("open YouTube dot com", "open my last email") was
    // launched as an app name and failed with not_performed_invalid_element.
    let mut s = Sim::new();
    s.rt.set_app_probe(Box::new(|name: &str| {
        name.eq_ignore_ascii_case("Calculator")
    }));
    s.text("open my last email");
    let fx = s.snap();
    assert!(!has_perform(&fx), "{fx:?}");
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::StartPlanner(r) if r.msg == "open my last email")),
        "{fx:?}"
    );

    // An installed app still launches locally, at once.
    let mut s = Sim::new();
    s.rt.set_app_probe(Box::new(|name: &str| {
        name.eq_ignore_ascii_case("Calculator")
    }));
    s.text("open Calculator");
    let fx = s.snap();
    assert!(
        performs(&fx)
            .iter()
            .any(|p| matches!(p.action.action, Action::OpenApp(_))),
        "{fx:?}"
    );
}

#[test]
fn a_conversational_open_of_an_installed_app_launches_it_without_a_planner_turn() {
    // "So could you open terminal?" never acted. It is the grammar's "open", with
    // lead words, so it launches at once like "open Calculator".
    for said in [
        "So could you open Calculator?",
        "okay can we open calculator",
        "is it possible to open Calculator?",
    ] {
        let mut s = Sim::new();
        s.rt.set_app_probe(Box::new(|name: &str| {
            name.eq_ignore_ascii_case("Calculator")
        }));
        s.text(said);
        let fx = s.snap();
        assert!(
            performs(&fx)
                .iter()
                .any(|p| matches!(&p.action.action, Action::OpenApp(n) if n.eq_ignore_ascii_case("calculator"))),
            "{said}: {fx:?}"
        );
        assert!(
            planner_starts(&fx).is_empty(),
            "{said}: no planner turn for a launch: {fx:?}"
        );
    }
}

#[test]
fn an_open_of_a_name_that_is_no_installed_app_tells_the_planner_to_try_spotlight() {
    // "open the forge application" with three Forge apps installed, or any name the folders do not
    // hold: the planner is told so up front and goes straight to Spotlight instead of searching.
    // The note names the `spotlight "<name>"` command, not the cmd+space recipe (those keys
    // went to the driven app and typed the name into the user's chat), and it says "spotlight" in lower case.
    let mut s = Sim::new();
    s.rt.set_app_probe(Box::new(|name: &str| {
        name.eq_ignore_ascii_case("Calculator")
    }));
    s.text("open Frobnicator");
    let fx = s.snap();
    assert!(!has_perform(&fx), "{fx:?}");
    let reqs = planner_starts(&fx);
    assert_eq!(reqs.len(), 1, "{fx:?}");
    assert_eq!(reqs[0].msg, "open Frobnicator");
    let note = reqs[0]
        .turn
        .last_turn
        .iter()
        .find(|l| l.contains("spotlight \""))
        .unwrap_or_else(|| {
            panic!(
                "a last_turn line says use spotlight \"..\": {:?}",
                reqs[0].turn
            )
        });
    assert!(
        note.contains("use spotlight \"Frobnicator\""),
        "the note names the command with what was not found: {note}"
    );
    assert!(
        !note.contains("cmd+space"),
        "no key recipe for the planner to type: {note}"
    );
    assert!(!note.contains('\n'), "one line: {note:?}");
}

#[test]
fn the_spotlight_note_also_comes_with_a_conversational_open() {
    let mut s = Sim::new();
    s.rt.set_app_probe(Box::new(|name: &str| {
        name.eq_ignore_ascii_case("Calculator")
    }));
    s.text("So could you open Frobnicator?");
    let fx = s.snap();
    let reqs = planner_starts(&fx);
    assert_eq!(reqs.len(), 1, "{fx:?}");
    assert!(
        reqs[0]
            .turn
            .last_turn
            .iter()
            .any(|l| l.contains("use spotlight \"Frobnicator\"")),
        "{:?}",
        reqs[0].turn
    );
}

#[test]
fn the_spotlight_line_in_the_note_is_a_line_the_parser_reads_back_for_the_name() {
    // The note is the planner's own example to copy, so the `spotlight "<name>"` in it must be a line the parser
    // accepts and reads back as the same name (the speech resolver drops punctuation such as quotes, backslashes and
    // apostrophes from a name, so only letters in any script and spaces reach the note).
    use crate::atlas::plan::line::{parse_line, Cmd};
    for name in [
        "Frobnicator",
        "Caf\u{e9} \u{dc}n\u{ef} \u{65E5}\u{672C}\u{8A9E}",
    ] {
        let mut s = Sim::new();
        s.rt.set_app_probe(Box::new(|n: &str| n.eq_ignore_ascii_case("Calculator")));
        s.text(&format!("open {name}"));
        let fx = s.snap();
        let reqs = planner_starts(&fx);
        assert_eq!(reqs.len(), 1, "{name}: {fx:?}");
        let note = reqs[0]
            .turn
            .last_turn
            .iter()
            .find(|l| l.contains("spotlight \""))
            .unwrap_or_else(|| panic!("{name}: no spotlight note: {:?}", reqs[0].turn));
        let line = &note[note.find("spotlight \"").unwrap()..];
        assert_eq!(
            parse_line(line),
            Ok(Some(Cmd::Spotlight(name.to_string()))),
            "{name}: {note}"
        );
    }
}

#[test]
fn other_planner_tasks_carry_no_spotlight_note() {
    // Guard: the note is for a failed app lookup only, not for every planner task.
    let mut s = Sim::new();
    s.rt.set_app_probe(Box::new(|name: &str| {
        name.eq_ignore_ascii_case("Calculator")
    }));
    s.text("click the blue thing in the top corner");
    let fx = s.snap();
    let reqs = planner_starts(&fx);
    assert_eq!(reqs.len(), 1, "{fx:?}");
    assert!(
        reqs[0]
            .turn
            .last_turn
            .iter()
            .all(|l| !l.to_lowercase().contains("spotlight")),
        "{:?}",
        reqs[0].turn
    );
}

// The wire codes of the two Spotlight failures, as the planner reads them under "--- last turn".
#[test]
fn the_wire_codes_of_a_spotlight_that_did_not_open_or_lost_the_keyboard() {
    for (err, code) in [
        (AxErr::SpotlightNotOpen, "spotlight_not_open"),
        (AxErr::SpotlightLostFocus, "spotlight_lost_focus"),
    ] {
        let mut s = Sim::new();
        let id = s.run_to_perform("click Reply");
        let fx = s.deliver(id, Delivery::NotPerformed(err), VerifyOutcome::NoEvidence);
        one_not_delivered(&fx, code);
    }
}

#[test]
fn a_typed_command_re_reads_the_front_app_when_none_is_known() {
    let mut s = Sim::bare(allowing(MAIL_BUNDLE));
    let (p, calls) = probe(Some(mail_app()));
    s.rt.set_frontmost_probe(p);
    let fx = s.text("click Reply");
    assert_eq!(snapshot_requests(&fx), vec![&mail_app()], "{fx:?}");
    assert!(
        receipts(&fx).is_empty(),
        "must not refuse with no_target_app: {fx:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // And it goes all the way: the snapshot is answered and the click performed.
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_speech_start_re_reads_the_front_app_and_prefetches_its_snapshot() {
    let mut s = Sim::bare(allowing(MAIL_BUNDLE));
    let (p, _) = probe(Some(mail_app()));
    s.rt.set_frontmost_probe(p);
    let fx = s.step(speech_start(1));
    assert_eq!(snapshot_requests(&fx), vec![&mail_app()], "{fx:?}");
    assert_eq!(last_state(&fx), Some(UiState::Listening));
}

#[test]
fn a_probe_that_finds_no_app_still_ends_in_no_target_app_and_is_asked_again_next_time() {
    let mut s = Sim::bare(allowing(MAIL_BUNDLE));
    let (p, calls) = probe(None);
    s.rt.set_frontmost_probe(p);
    let fx = s.text("click Reply");
    assert_no_actions(&fx);
    one_not_delivered(&fx, "no_target_app");
    s.text("click Reply");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "nothing was learnt, so ask again at the next command"
    );
}

#[test]
fn a_command_parked_while_the_user_had_the_controls_asks_the_probe_when_it_resumes() {
    // Before, nothing had told the runtime which app is in front (it was
    // there before Atlas), the user was touching the mouse, so the command was parked before anything
    // looked for a target, and the resume refused it with no_target_app.
    let mut s = Sim::bare(allowing(MAIL_BUNDLE));
    let (p, calls) = probe(Some(mail_app()));
    s.rt.set_frontmost_probe(p);
    s.user(key_down(0));
    let fx = s.text("click Reply");
    assert!(receipts(&fx).is_empty(), "parked, not refused: {fx:?}");
    s.advance(1_600);
    let fx = s.tap_tick();
    assert_eq!(snapshot_requests(&fx), vec![&mail_app()], "{fx:?}");
    assert!(
        receipts(&fx).is_empty(),
        "must not refuse with no_target_app: {fx:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "the parked command ran: {fx:?}");
}

#[test]
fn a_parked_command_whose_probe_finds_nothing_still_ends_in_no_target_app() {
    let mut s = Sim::bare(allowing(MAIL_BUNDLE));
    let (p, calls) = probe(None);
    s.rt.set_frontmost_probe(p);
    s.user(key_down(0));
    s.text("click Reply");
    s.advance(1_600);
    let fx = s.tap_tick();
    one_not_delivered(&fx, "no_target_app");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_planner_command_parked_while_the_user_had_the_controls_resumes_with_the_probed_app() {
    // "Can you answer the questions": more than one word, so it goes to the planner after the snapshot.
    let mut s = Sim::bare(allowing(MAIL_BUNDLE));
    let (p, _) = probe(Some(mail_app()));
    s.rt.set_frontmost_probe(p);
    s.user(key_down(0));
    s.text("open Notes and then type hi");
    s.advance(1_600);
    let fx = s.tap_tick();
    assert_eq!(snapshot_requests(&fx), vec![&mail_app()], "{fx:?}");
    let fx = s.snap();
    assert_eq!(planner_starts(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_failed_snapshot_forgets_the_target_so_the_next_command_asks_the_probe_again() {
    // The app may have quit; nothing else tells the runtime.
    let mut s = Sim::new();
    let (p, calls) = probe(Some(calc_app()));
    s.rt.set_frontmost_probe(p);
    s.text("click Reply");
    let req = s.last_req;
    let fx = s.step(Input::Snapshot {
        req,
        result: Err(SnapshotError::Failed("app gone".into())),
    });
    one_not_delivered(&fx, "snapshot_failed");
    let before = calls.load(Ordering::SeqCst);
    let fx = s.text("click Reply");
    assert_eq!(snapshot_requests(&fx), vec![&calc_app()], "{fx:?}");
    assert_eq!(calls.load(Ordering::SeqCst), before + 1);
}

#[test]
// Not "never ask again once an app is known": that kept an app as the
// target after the user had left it. Every command asks now (see `refresh_frontmost`).
fn the_probe_is_asked_on_every_command_even_with_an_app_known() {
    let mut s = Sim::bare(allowing(MAIL_BUNDLE));
    let (p, calls) = probe(Some(mail_app()));
    s.rt.set_frontmost_probe(p);
    s.text("click Reply");
    s.snap();
    s.text("click Send");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn open_needs_no_target_app() {
    for said in [
        "open Calculator",
        "Open the Calculator.",
        "launch Calculator",
        "switch to Calculator",
    ] {
        let mut s = Sim::bare(AppPolicy::default());
        let fx = s.text(said);
        assert!(
            snapshot_requests(&fx).is_empty(),
            "{said}: nothing to read, no app to read it from: {fx:?}"
        );
        assert!(
            asks(&fx).is_empty(),
            "{said}: launching is safe-class: {fx:?}"
        );
        assert!(receipts(&fx).is_empty(), "{said}: refused: {fx:?}");
        let p = performs(&fx);
        assert_eq!(p.len(), 1, "{said}: {fx:?}");
        match &p[0].action.action {
            Action::OpenApp(n) => assert_eq!(
                n.to_lowercase().trim_start_matches("the "),
                "calculator",
                "{said}"
            ),
            other => panic!("{said}: {other:?}"),
        }
        assert_eq!(p[0].action.target, None);
        assert_eq!(
            p[0].snap,
            SnapshotId(0),
            "{said}: no snapshot backs this perform"
        );
        assert_eq!(last_state(&fx), Some(UiState::Acting));
    }
}

#[test]
fn an_open_without_a_target_writes_a_receipt() {
    let mut s = Sim::bare(AppPolicy::default());
    let fx = s.text("open Calculator");
    let id = performs(&fx)[0].id;
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let r = receipts(&fx);
    assert_eq!(r.len(), 1, "{fx:?}");
    assert_eq!(
        (r[0].action_id, r[0].disposition),
        (id, UiDisposition::DeliveredVerified)
    );
    assert_eq!(last_state(&fx), Some(UiState::Idle));

    // A launch that failed says so, with the actuation's own reason.
    let fx = s.text("open Frobnicator");
    let id = performs(&fx)[0].id;
    let fx = s.deliver(
        id,
        Delivery::NotPerformed(AxErr::InvalidUIElement),
        VerifyOutcome::NoEvidence,
    );
    one_not_delivered(&fx, "not_performed_invalid_element");
}

#[test]
fn the_launched_app_becomes_the_target() {
    let mut s = Sim::bare(AppPolicy::default());
    let fx = s.text("open Calculator");
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.step(Input::Frontmost(calc_app()));
    let fx = s.text("click Reply");
    assert_eq!(snapshot_requests(&fx), vec![&calc_app()], "{fx:?}");
}

#[test]
fn open_is_safe_class_whatever_app_is_in_front() {
    // Mail is in front and new to the policy: acting in it would ask, launching another app must not.
    let mut s = Sim::with_policy(AppPolicy::default());
    s.text("open Calculator");
    let fx = s.snap();
    assert!(asks(&fx).is_empty(), "{fx:?}");
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");

    // And a denied front app does not stop the user from going somewhere else.
    let mut p = AppPolicy::default();
    p.deny(MAIL_BUNDLE);
    let mut s = Sim::with_policy(p);
    let fx = s.text("open Calculator");
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn open_still_presses_a_button_of_that_name_on_screen() {
    let mut s = Sim::new();
    s.text("open Reply");
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::Press);
}

#[test]
fn only_the_users_words_launch_an_app_without_a_target() {
    // A planner line (it read screen text) with no known target is refused, never launched.
    let mut s = Sim::bare(AppPolicy::default());
    let view = FakeDesktop::mail().snapshot(1_000);
    let epoch = s.epoch.current();
    let a = ResolvedAction {
        action: Action::OpenApp("Calculator".into()),
        target: None,
        pid: MAIL_PID,
        bundle_id: MAIL_BUNDLE.into(),
    };
    let fx = s.action_in(&view, a, epoch);
    assert!(!has_perform(&fx), "{fx:?}");
    one_not_delivered(&fx, "no_target_app");
}

#[test]
fn nothing_is_launched_while_killed() {
    let mut s = Sim::bare(AppPolicy::default());
    s.kill.store(true, Ordering::SeqCst);
    // The user's own typed "open Calculator" would now re-arm and launch it; what must stay
    // refused while killed is an action a producer (the planner, a desk tool) hands over.
    let fx = s.step(Input::Action {
        action: ResolvedAction {
            action: Action::OpenApp("Calculator".into()),
            target: None,
            pid: 0,
            bundle_id: String::new(),
        },
        snap: SnapshotId(0),
        anchor: None,
        epoch: s.epoch.current(),
    });
    assert!(!has_perform(&fx), "{fx:?}");
}

#[test]
fn a_command_that_needs_a_target_still_says_no_target_app_without_one() {
    let mut s = Sim::bare(AppPolicy::default());
    let fx = s.text("click Reply");
    assert_no_actions(&fx);
    one_not_delivered(&fx, "no_target_app");
}

#[test]
fn a_one_word_command_naming_an_on_screen_button_presses_it() {
    // "clear" in Calculator was "Didn't catch that" (the one-word gate ran before
    // trying the word as a button name).
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[("AXButton", "Clear"), ("AXButton", "Reply")]);
    s.text("clear");
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert!(
        matches!(p[0].action.action, Action::Press),
        "{:?}",
        p[0].action
    );
    assert!(says(&fx).is_empty(), "{fx:?}");

    // A one-word mishearing that names nothing on screen is still not sent to the planner.
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[("AXButton", "Clear")]);
    s.text("Clip");
    let fx = s.snap();
    assert!(!has_perform(&fx));
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::StartPlanner(_))),
        "{fx:?}"
    );
    assert_eq!(
        says(&fx),
        vec![(
            "Sorry, I didn't get \"Clip\". Try again, or tell me what to do.".to_string(),
            SayKind::Error
        )]
    );
}

#[test]
fn not_understood_also_says_what_was_heard() {
    // One word that names nothing on screen is a mishearing (see the "Clip" test above).
    let mut s = Sim::new();
    s.text("banana");
    let fx = s.snap();
    assert_eq!(
        not_understood(&fx),
        vec![("banana".to_string(), false)],
        "the old event stays"
    );
    assert_eq!(
        says(&fx),
        vec![(
            "Sorry, I didn't get \"banana\". Try again, or tell me what to do.".to_string(),
            SayKind::Error
        )]
    );

    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[("AXButton", "Reply"), ("AXButton", "Reply")]);
    s.text("click Reply");
    let fx = s.snap();
    assert_eq!(
        says(&fx),
        vec![(
            "Which one? Say it with a number, like \"click the second Reply\".".to_string(),
            SayKind::Error
        )]
    );
}

#[test]
fn a_command_that_is_understood_says_nothing() {
    let mut s = Sim::new();
    s.text("click Reply");
    let fx = s.snap();
    assert!(says(&fx).is_empty(), "{fx:?}");
}

#[test]
fn say_events_have_the_documented_json_shape_and_channel() {
    for (kind, name) in [
        (SayKind::Say, "say"),
        (SayKind::Ask, "ask"),
        (SayKind::Error, "error"),
    ] {
        let ev = UiEvent::Say {
            text: "Opening it".into(),
            kind,
        };
        assert_eq!(
            ev.to_json(),
            serde_json::json!({"type": "say", "text": "Opening it", "kind": name})
        );
        assert_eq!(ev.channel(), "say");
    }
}

#[test]
fn state_events_name_the_target_app_in_json() {
    let j = UiEvent::State {
        state: UiState::Idle,
        voice: VoiceState::Connected,
        reason: None,
        target_app: Some("Mail".into()),
    }
    .to_json();
    assert_eq!(
        j,
        serde_json::json!({"type": "state", "state": "idle", "voice": "connected", "reason": null, "target_app": "Mail"})
    );
}

#[test]
fn a_new_front_app_is_announced_once_in_a_state_event() {
    let mut s = Sim::bare(AppPolicy::default());
    let fx = s.step(Input::Frontmost(mail_app()));
    assert_eq!(target_apps(&fx), vec![Some("Mail".to_string())], "{fx:?}");
    assert_eq!(last_state(&fx), Some(UiState::Idle));
    let fx = s.step(Input::Frontmost(mail_app()));
    assert!(
        target_apps(&fx).is_empty(),
        "the same app again changes nothing: {fx:?}"
    );
    let fx = s.step(Input::Frontmost(calc_app()));
    assert_eq!(target_apps(&fx), vec![Some("Calculator".to_string())]);
}

#[test]
fn every_state_event_carries_the_target_app_or_null() {
    let mut s = Sim::new();
    let fx = s.text("click Reply");
    let t = target_apps(&fx);
    assert!(!t.is_empty());
    assert!(t.iter().all(|a| a.as_deref() == Some("Mail")), "{t:?}");
    let fx = s.step(Input::VoiceStatus(VoiceState::Connected));
    assert_eq!(target_apps(&fx), vec![Some("Mail".to_string())]);

    let mut s = Sim::bare(AppPolicy::default());
    let fx = s.step(speech_start(1));
    assert_eq!(target_apps(&fx), vec![None]);
}

// ---- The runtime tells the input tap when nothing is in flight or queued ------------------------

#[test]
fn the_cell_says_idle_unless_a_turn_a_perform_or_a_planner_task_is_running() {
    let mut s = Sim::new();
    assert!(s.cell.idle(), "a fresh runtime has nothing to take over");

    s.text("click Reply");
    assert!(!s.cell.idle(), "a turn waits for its snapshot");
    let fx = s.snap();
    assert!(!s.cell.idle(), "the perform is at the executor");
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert!(s.cell.idle(), "the receipt ended it");
}

#[test]
fn a_pending_confirmation_alone_is_idle_because_the_mouse_is_on_its_way_to_the_sheet() {
    let mut s = Sim::new();
    s.run_to_ask("click Send");
    assert!(s.cell.idle());
}

#[test]
fn a_planner_task_is_busy_until_it_ends() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    assert!(!s.cell.idle(), "the planner is thinking");
    let _ = pe;
    s.planner_done();
    assert!(s.cell.idle());
}

#[test]
fn a_stop_or_a_kill_makes_it_idle_again() {
    let mut s = Sim::new();
    s.text("click Reply");
    assert!(!s.cell.idle());
    s.step(Input::Stop);
    assert!(s.cell.idle());
}

// ---- Pointer actions are judged by the element under their point -------------------------------

type TitledFrame = (&'static str, (f64, f64, f64, f64));
const POINTER_FRAMES: [TitledFrame; 3] = [
    ("Inbox", (0.0, 0.0, 600.0, 400.0)),
    ("Reply", (10.0, 10.0, 60.0, 20.0)),
    ("Send", (100.0, 10.0, 60.0, 20.0)),
];

/// Mail with frames: the window, Reply at (10..70, 10..30) and Send at (100..160, 10..30).
fn pointer_sim() -> Sim {
    let mut s = Sim::new();
    for (title, (x, y, w, h)) in POINTER_FRAMES {
        let id = s.desk.id_of(title);
        s.desk.nodes[id.0 as usize].frame = Some(Rect { x, y, w, h });
    }
    s
}

fn click_action(x: f64, y: f64) -> ResolvedAction {
    ra(
        Action::ClickAt {
            x,
            y,
            button: MouseButton::Left,
            count: 1,
            mods: Default::default(),
        },
        None,
    )
}

fn drag_action(from: (f64, f64), to: (f64, f64)) -> ResolvedAction {
    ra(Action::DragAt { from, to }, None)
}

/// A pointer action as the planner hands it over, through the snapshot and the vetting.
fn pointer_fx(s: &mut Sim, a: ResolvedAction) -> Vec<Effect> {
    s.do_action(a);
    s.snap()
}

#[test]
fn a_click_inside_a_safe_element_is_performed_with_that_element_as_its_anchor() {
    let mut s = pointer_sim();
    let fx = pointer_fx(&mut s, click_action(20.0, 15.0));
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, None, "a point names no node");
    assert_eq!(
        p[0].anchor.as_ref().map(|a| a.identity.title.as_str()),
        Some("Reply"),
        "{fx:?}"
    );
    assert!(asks(&fx).is_empty());
}

#[test]
fn a_click_on_a_lexicon_element_asks_and_the_sheet_names_it() {
    let mut s = pointer_sim();
    let fx = pointer_fx(&mut s, click_action(110.0, 15.0));
    assert!(!has_perform(&fx), "{fx:?}");
    let a = asks(&fx);
    assert_eq!(a.len(), 1, "{fx:?}");
    assert_eq!(
        (a[0].reason.as_str(), a[0].detail.as_deref()),
        ("lexicon", Some("send"))
    );
    assert!(a[0].summary.contains("Send"), "{}", a[0].summary);
}

#[test]
fn a_click_inside_no_known_element_is_performed_without_asking() {
    // Only consequential actions are confirmed.
    let mut s = pointer_sim();
    let fx = pointer_fx(&mut s, click_action(700.0, 500.0));
    assert!(asks(&fx).is_empty(), "{fx:?}");
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn an_approved_pointer_click_is_performed_once() {
    let mut s = pointer_sim();
    let fx = pointer_fx(&mut s, click_action(110.0, 15.0));
    let id = asks(&fx)[0].id.clone();
    let fx = s.confirm(&id, ConfirmAnswer::Once);
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert!(matches!(p[0].action.action, Action::ClickAt { .. }));
}

#[test]
fn a_drag_is_judged_at_both_ends() {
    // Safe start, lexicon end.
    let mut s = pointer_sim();
    let fx = pointer_fx(&mut s, drag_action((20.0, 15.0), (110.0, 15.0)));
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    assert_eq!(asks(&fx)[0].detail.as_deref(), Some("send"));
    // Lexicon start.
    let mut s = pointer_sim();
    let fx = pointer_fx(&mut s, drag_action((110.0, 15.0), (20.0, 15.0)));
    assert_eq!(asks(&fx)[0].detail.as_deref(), Some("send"));
    // Safe start, end in no known element: only consequential actions are confirmed,
    // and a point with no facts is none.
    let mut s = pointer_sim();
    let fx = pointer_fx(&mut s, drag_action((20.0, 15.0), (700.0, 500.0)));
    assert!(asks(&fx).is_empty(), "{fx:?}");
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
    // Both ends safe.
    let mut s = pointer_sim();
    let fx = pointer_fx(&mut s, drag_action((20.0, 15.0), (300.0, 200.0)));
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn opening_an_https_url_is_safe_class() {
    let mut s = pointer_sim();
    let fx = pointer_fx(
        &mut s,
        ra(Action::OpenUrl("https://example.com".into()), None),
    );
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
    assert!(asks(&fx).is_empty());
}

#[test]
fn a_shortcut_the_user_says_runs_without_asking_unless_it_sends_or_trashes() {
    // "paste", "reload", "go back" are the user's own words; asking "say yes" for them
    // is friction. Only consequential actions are confirmed: only the denylist
    // (safety.rs) asks (send, log out, move to Trash); quit, closing a tab and plain Enter run.
    for said in [
        "paste",
        "reload",
        "go back",
        "new window",
        "redo",
        "next tab",
        "close the tab",
        "press enter",
        "quit", // no confirmation on quit
    ] {
        let mut s = Sim::new();
        s.desk = FakeDesktop::with_items(&[("AXButton", "Reply")]);
        s.text(said);
        let fx = s.snap();
        assert!(asks(&fx).is_empty(), "{said}: {fx:?}");
        let p = performs(&fx);
        assert_eq!(p.len(), 1, "{said}: {fx:?}");
        assert!(
            matches!(p[0].action.action, Action::Key(_)),
            "{said}: {:?}",
            p[0].action
        );
    }
    for said in ["press command delete", "press command return"] {
        let mut s = Sim::new();
        s.desk = FakeDesktop::with_items(&[("AXButton", "Reply")]);
        s.text(said);
        let fx = s.snap();
        assert_eq!(asks(&fx).len(), 1, "{said}: {fx:?}");
        assert!(!has_perform(&fx), "{said}: {fx:?}");
    }
}

// ---------------------------------------------------------------------------
// Voice, the final decides, not the start of speech
// ---------------------------------------------------------------------------
//
// People pause inside a sentence, often for longer than the 800 ms that end an utterance. If a SpeechStart cancelled
// the running task at once, the second half of a sentence would cancel the first, and a cough or an "uhm" (whose final
// is empty) would kill the task with nothing in its place.

/// A spoken command through the bus: speech start, then its final.
fn say(s: &mut Sim, session: u64, text: &str) -> Vec<Effect> {
    let mut fx = s.step(speech_start(session));
    fx.extend(s.step(final_text(session, 1, text)));
    fx
}

#[test]
fn speech_start_listens_and_prefetches_but_cancels_nothing() {
    let mut s = Sim::new();
    let before = s.epoch.current();
    let fx = s.step(speech_start(1));
    assert_eq!(snapshot_requests(&fx), vec![&mail_app()]);
    assert_eq!(s.epoch.current(), before, "no bump: the final decides");
    assert_eq!(last_state(&fx), Some(UiState::Listening));
}

#[test]
fn a_cough_or_a_filler_during_a_planner_task_keeps_the_task() {
    let mut s = Sim::new();
    say(&mut s, 1, "write a mail to Anna about the meeting");
    s.snap();
    assert_eq!(s.planner.started.len(), 1);
    let e = s.epoch.current();
    s.advance(3_000);
    for (session, heard) in [(2, ""), (3, "Uh."), (4, "Hmm"), (5, "um, uh")] {
        let fx = say(&mut s, session, heard);
        assert!(!has_cancel_planner(&fx), "{heard:?}: {fx:?}");
        assert!(planner_starts(&fx).is_empty(), "{heard:?}: {fx:?}");
    }
    assert_eq!(s.epoch.current(), e, "the task's epoch stands");
}

#[test]
fn a_cough_during_a_perform_does_not_void_it() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    say(&mut s, 7, "");
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let r = receipts(&fx);
    assert_eq!(r.len(), 1, "{fx:?}");
    assert_ne!(r[0].reason.as_deref(), Some("interrupted"), "{fx:?}");
}

#[test]
fn the_rest_of_a_sentence_after_a_pause_joins_the_first_half() {
    let mut s = Sim::new();
    say(&mut s, 1, "write a mail to Anna");
    s.snap();
    // A thinking pause of ~1.5 s: the first half's final came ~1 s after the words stopped (the
    // endpoint and the transcription), and the user goes on 0.5 s after that.
    s.advance(500);
    let fx = say(&mut s, 2, "about the meeting tomorrow");
    assert!(
        has_cancel_planner(&fx),
        "the first half's planner goes: {fx:?}"
    );
    s.snap();
    let msgs: Vec<String> = s.planner.started.iter().map(|r| r.msg.clone()).collect();
    assert_eq!(
        msgs,
        vec![
            "write a mail to Anna".to_string(),
            "write a mail to Anna about the meeting tomorrow".to_string()
        ]
    );
}

#[test]
fn the_rest_of_a_sentence_after_a_done_action_goes_to_the_planner_with_the_first_half() {
    // "Open Notes ... and type hi": the first half already ran locally; running it again could
    // repeat it, so the planner gets the new words and is told the first half is done.
    let mut s = Sim::new();
    say(&mut s, 1, "click Reply");
    let fx = s.snap();
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(500);
    say(&mut s, 2, "and then type hi");
    s.snap();
    let msg = &s.planner.started.last().expect("a planner turn").msg;
    // Told only "(said right after "click seven and", which is already done)",
    // the planner pressed 7 again (77 + 3). It now gets the whole sentence, which part is done and
    // must not be repeated, and which part is left.
    assert_eq!(
        msg,
        "The user said: \"click Reply and then type hi\". \"click Reply\" is already done: do not \
         do it again. Do only the rest: \"and then type hi\"."
    );
}

#[test]
fn a_second_command_after_a_real_gap_is_its_own_command() {
    let mut s = Sim::new();
    say(&mut s, 1, "write a mail to Anna");
    s.snap();
    s.advance(4_000);
    let fx = say(&mut s, 2, "click Reply");
    assert!(
        has_cancel_planner(&fx),
        "a new command replaces the task: {fx:?}"
    );
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Reply")));
    assert_eq!(s.planner.started.len(), 1, "not merged into the mail");
}

#[test]
fn a_typed_command_never_joins_an_earlier_utterance() {
    let mut s = Sim::new();
    say(&mut s, 1, "write a mail to Anna");
    s.snap();
    s.advance(500);
    s.text("click Reply");
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn just_the_name_starts_nothing_and_says_nothing() {
    // "Atlas." alone is the user getting attention, not a task: no snapshot, no planner turn, no
    // "Didn't catch that", and it is not a command that would void a running one.
    let mut s = Sim::new();
    for (i, heard) in ["Atlas.", "Hey Atlas,", "okay atlas", "Atlas"]
        .into_iter()
        .enumerate()
    {
        assert!(
            !crate::atlas::runtime::final_is_a_command(heard),
            "{heard:?}"
        );
        let mut fx = say(&mut s, i as u64 + 1, heard);
        fx.extend(s.text(heard));
        fx.extend(s.snap());
        assert!(planner_starts(&fx).is_empty(), "{heard:?}: {fx:?}");
        assert!(not_understood(&fx).is_empty(), "{heard:?}: {fx:?}");
        assert!(says(&fx).is_empty(), "{heard:?}: {fx:?}");
        assert!(!has_perform(&fx), "{heard:?}: {fx:?}");
    }
    assert!(planner_starts(&s.snap()).is_empty());
}

#[test]
fn a_spoken_name_before_a_command_still_runs_it_locally() {
    let mut s = Sim::new();
    assert!(crate::atlas::runtime::final_is_a_command(
        "Atlas, click Reply"
    ));
    let id = s.run_to_perform("Atlas, click Reply");
    assert!(id >= 1);
}

#[test]
fn the_rest_of_a_sentence_joins_even_when_the_voice_thread_bumped_for_its_final() {
    // The real order: the voice thread bumps the epoch on a command final before the loop sees it.
    let mut s = Sim::new();
    say(&mut s, 1, "write a mail to Anna");
    s.snap();
    s.advance(500);
    s.step(speech_start(2));
    assert!(crate::atlas::runtime::final_is_a_command(
        "about the meeting"
    ));
    s.epoch.bump();
    s.step(final_text(2, 1, "about the meeting"));
    s.snap();
    assert_eq!(
        s.planner.started.last().map(|r| r.msg.as_str()),
        Some("write a mail to Anna about the meeting")
    );
}

#[test]
fn after_a_stop_the_next_words_are_a_new_command() {
    let mut s = Sim::new();
    say(&mut s, 1, "write a mail to Anna");
    s.snap();
    s.advance(500);
    say(&mut s, 2, "stop");
    s.advance(500);
    say(&mut s, 3, "click Reply");
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn quick_commands_one_after_another_stay_separate_and_local() {
    // "Click Reply ... click Get Mail" with a short breath between: each is a whole command of its
    // own, so the second is not glued to the first (and does not go to the planner).
    let mut s = Sim::new();
    say(&mut s, 1, "click Reply");
    let fx = s.snap();
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(300);
    say(&mut s, 2, "click Get Mail");
    let fx = s.snap();
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Get Mail")));
    assert!(s.planner.started.is_empty());
}

#[test]
fn words_two_seconds_after_the_first_half_arrived_are_a_new_command() {
    let mut s = Sim::new();
    say(&mut s, 1, "write a mail to Anna");
    s.snap();
    s.advance(CONTINUE_MS + 1);
    say(&mut s, 2, "about the meeting");
    s.snap();
    assert_eq!(
        s.planner.started.last().map(|r| r.msg.as_str()),
        Some("about the meeting")
    );
}

#[test]
fn the_rest_of_a_sentence_joins_when_it_began_before_the_first_half_was_transcribed() {
    // The real order: the speech part announces the second half (speech_start 2) before the first
    // half's final is out; the late final 1 must not use up speech_start 2.
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.advance(1_500);
    s.step(speech_start(2));
    s.advance(200);
    s.step(final_text(1, 1, "write a mail to Anna"));
    s.snap();
    s.advance(1_500);
    s.step(final_text(2, 1, "about the meeting"));
    s.snap();
    assert_eq!(
        s.planner.started.last().map(|r| r.msg.as_str()),
        Some("write a mail to Anna about the meeting")
    );
}

#[test]
fn the_rest_of_a_sentence_still_joins_when_the_user_typed_in_between() {
    // The user typed while speaking; the takeover pause forgot the second half's
    // speech start, so "3" ran alone ("Didn't catch that") instead of "calculate 12 times 3".
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.advance(1_500);
    s.step(speech_start(2));
    s.user(key_down(0));
    s.advance(200);
    s.step(final_text(1, 1, "calculate 12 times"));
    s.advance(1_600);
    s.tap_tick();
    s.snap();
    s.step(final_text(2, 1, "3"));
    s.snap();
    assert_eq!(
        s.planner.started.last().map(|r| r.msg.as_str()),
        Some("calculate 12 times 3")
    );
}

// --- a takeover while the planner thinks -------------------------------------------------------
// The user moved the mouse while "Calculate 12 times 3" was with the planner. The
// pause cancelled the planner and parked nothing, so the resume found no turn and the command was
// gone without a word.

#[test]
fn a_pause_before_the_planner_did_anything_restarts_its_task_at_the_resume() {
    let mut s = Sim::new();
    say(&mut s, 1, "calculate 12 times 3");
    s.snap();
    assert_eq!(s.planner.started.len(), 1);
    s.user(key_down(0));
    assert_eq!(s.planner.cancels, 1);
    let fx = resume_and_snap(&mut s);
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "the task starts again: {fx:?}");
    assert_eq!(starts[0].msg, "calculate 12 times 3");
    assert_eq!(starts[0].epoch, s.epoch.current());
}

#[test]
fn a_pause_after_the_planner_acted_does_not_run_its_task_again() {
    // Running it again could do the done part twice (type a text twice, send a mail twice).
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.user(key_down(0));
    s.advance(1_600);
    let fx = s.tap_tick();
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    assert_eq!(s.planner.started.len(), 1);
}

#[test]
fn the_rest_of_a_sentence_after_a_half_run_on_the_prefetched_screen_is_not_run_again() {
    // "Click 7" ran at once on the screen prefetched at its speech start, inside
    // the same step that remembered how much was done before it; the rest ("plus 3 equals") then
    // joined as if nothing had run, and the planner pressed 7 again (77 + 3).
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.snap();
    let fx = s.step(final_text(1, 1, "click Reply"));
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "ran on the prefetched screen: {fx:?}");
    s.deliver(p[0].id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(500);
    say(&mut s, 2, "and then type hi");
    s.snap();
    let msg = &s.planner.started.last().expect("a planner turn").msg;
    assert!(msg.contains("do not do it again"), "{msg}");
}

// ---------------------------------------------------------------------------
// "what is on my screen" described Microsoft Teams, which was not on the screen at
// all. The target was the last app an activation named, and the probe was asked only while no target
// was known, so a missed activation kept the old app for good. Every command asks now.
// ---------------------------------------------------------------------------

fn both_allowed() -> AppPolicy {
    let mut p = allowing(MAIL_BUNDLE);
    p.allow("com.apple.calculator");
    p
}

#[test]
fn a_speech_start_asks_which_app_is_in_front_now_not_the_last_one_seen() {
    let mut s = Sim::with_policy(both_allowed());
    let (p, calls) = probe(Some(calc_app()));
    s.rt.set_frontmost_probe(p);
    let fx = s.step(speech_start(1));
    assert_eq!(snapshot_requests(&fx), vec![&calc_app()], "{fx:?}");
    assert!(calls.load(Ordering::SeqCst) >= 1);
}

#[test]
fn a_typed_command_asks_which_app_is_in_front_now_not_the_last_one_seen() {
    let mut s = Sim::with_policy(both_allowed());
    let (p, _) = probe(Some(calc_app()));
    s.rt.set_frontmost_probe(p);
    let fx = s.text("click Reply");
    assert_eq!(snapshot_requests(&fx), vec![&calc_app()], "{fx:?}");
}

#[test]
fn a_probe_that_finds_nothing_keeps_the_app_already_known() {
    let mut s = Sim::with_policy(both_allowed());
    let (p, _) = probe(None);
    s.rt.set_frontmost_probe(p);
    let fx = s.step(speech_start(1));
    assert_eq!(snapshot_requests(&fx), vec![&mail_app()], "{fx:?}");
}

// ---------------------------------------------------------------------------
// An approval keeps its app. Before, the front app was asked again
// on every way into a turn, including a speech start while the sheet is up (Confirming is not
// "busy"), the resume of a parked approval and the retake in `advance`. The user's "yes" then
// snapshotted whatever was in front (Calculator), and `rebind` refused the approved Mail action with
// `stale_target`. An approved action is never re-probed: it is snapshotted in the app it was asked in.
// ---------------------------------------------------------------------------

/// "click Send" asked on Mail, then the probe starts answering Calculator (the user looked away or
/// the tracker missed an activation). Five seconds pass, so the approval cannot reuse the old picture.
fn ask_on_mail_while_calculator_is_in_front() -> (Sim, ConfirmRequest) {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let (p, _) = probe(Some(calc_app()));
    s.rt.set_frontmost_probe(p);
    s.advance(5_000);
    (s, req)
}

/// Every snapshot this batch asks for is of Mail, the app the approved action belongs to.
fn assert_only_mail_is_snapshotted(fx: &[Effect], what: &str) {
    for app in snapshot_requests(fx) {
        assert!(
            app.pid == MAIL_PID && app.bundle_id == MAIL_BUNDLE,
            "{what}: the approved action belongs to Mail, but {app:?} was snapshotted: {fx:?}"
        );
    }
}

/// The approved press of "Send" went out on Mail, with no refusal on the way.
fn assert_sent_on_mail(fx: &[Effect], what: &str) {
    let p = performs(fx);
    assert_eq!(p.len(), 1, "{what}: expected the approved perform: {fx:?}");
    assert_eq!(p[0].action.pid, MAIL_PID, "{what}");
    assert_eq!(p[0].action.bundle_id, MAIL_BUNDLE, "{what}");
    assert_eq!(p[0].action.action, Action::Press, "{what}");
    assert_eq!(p[0].action.target, Some(FakeDesktop::mail().id_of("Send")));
    assert!(
        receipts(fx).is_empty(),
        "{what}: no refusal (stale_target): {fx:?}"
    );
}

#[test]
fn a_spoken_yes_snapshots_the_app_the_sheet_was_asked_in_not_the_one_in_front_now() {
    let (mut s, _req) = ask_on_mail_while_calculator_is_in_front();
    // The speech start refreshes the front app (Calculator); what it prefetches is not constrained.
    s.step(speech_start(9));
    let fx = s.step(final_text(9, 2, "yes"));
    assert_only_mail_is_snapshotted(&fx, "the yes");
    let fx = if has_perform(&fx) {
        fx
    } else {
        assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
        // The executor snapshots the app it is asked for: Mail.
        s.snap()
    };
    assert_only_mail_is_snapshotted(&fx, "the answer to the snapshot");
    assert_sent_on_mail(&fx, "voice yes");
}

#[test]
fn a_spoken_yes_works_when_the_speech_start_prefetch_was_of_the_front_app() {
    // The more realistic run: the executor answers the speech-start prefetch with a snapshot of
    // Calculator, so the newest picture is of the wrong app when the yes arrives.
    let (mut s, _req) = ask_on_mail_while_calculator_is_in_front();
    let fx = s.step(speech_start(9));
    if !snapshot_requests(&fx).is_empty() {
        s.desk.app = calc_app();
        s.snap();
        s.desk.app = mail_app();
    }
    let fx = s.step(final_text(9, 2, "yes"));
    assert_only_mail_is_snapshotted(&fx, "the yes");
    let fx = if has_perform(&fx) {
        fx
    } else {
        assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
        s.snap()
    };
    assert_only_mail_is_snapshotted(&fx, "the answer to the snapshot");
    assert_sent_on_mail(&fx, "voice yes after a Calculator prefetch");
}

#[test]
fn a_button_approval_after_a_tracker_activation_keeps_the_app() {
    // The approval by the button with no speech start: the tracker saw Calculator come to the front.
    let (mut s, req) = ask_on_mail_while_calculator_is_in_front();
    s.step(Input::Frontmost(calc_app()));
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_only_mail_is_snapshotted(&fx, "the button");
    let fx = if has_perform(&fx) { fx } else { s.snap() };
    assert_only_mail_is_snapshotted(&fx, "the answer to the snapshot");
    assert_sent_on_mail(&fx, "button after a tracker activation");
}

#[test]
fn a_parked_approval_resumes_in_its_own_app_not_the_one_the_probe_finds() {
    // The mouse travels to the Approve button (pause), the approval waits for the resume, and the
    // resume looks at the app it was about, not at the one in front.
    let (mut s, req) = ask_on_mail_while_calculator_is_in_front();
    s.user(UserInput::MouseMove {
        dx: 40.0,
        dy: 40.0,
        tagged: false,
    });
    s.advance(100);
    s.user(UserInput::Click { tagged: false });
    s.advance(50);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_no_actions(&fx);
    s.advance(1_600);
    let fx = s.tap_tick();
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    assert!(!has_perform(&fx), "{fx:?}");
    assert_only_mail_is_snapshotted(&fx, "the resume");
    let fx = s.snap();
    assert_only_mail_is_snapshotted(&fx, "the answer to the snapshot");
    assert_sent_on_mail(&fx, "approval resumed after a pause");
}

#[test]
fn an_approval_snapshots_the_app_by_the_name_it_was_asked_in_not_by_its_bundle_id() {
    // `approved_app` took the display name from the newest picture or the front app, and
    // fell back to the bundle id when neither was the app (here both are Calculator). The HUD then
    // read "com.apple.mail". The name is kept in the pending confirmation from the moment it is asked.
    let (mut s, req) = ask_on_mail_while_calculator_is_in_front();
    let fx = s.step(speech_start(9));
    assert!(
        !snapshot_requests(&fx).is_empty(),
        "setup: the speech start prefetches the front app: {fx:?}"
    );
    s.desk.app = calc_app();
    s.snap();
    s.desk.app = mail_app();
    s.step(Input::Frontmost(calc_app()));
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_eq!(
        snapshot_requests(&fx),
        vec![&mail_app()],
        "name, bundle id and pid of the app the sheet was asked in: {fx:?}"
    );
}

#[test]
fn an_approved_action_whose_element_is_gone_is_still_refused_as_stale_target() {
    // Guard: keeping the app does not widen the approval. The snapshot is of Mail, but the approved
    // button is gone: `stale_target` and nothing performed.
    let (mut s, req) = ask_on_mail_while_calculator_is_in_front();
    s.desk = FakeDesktop::with_items(&[("AXButton", "Reply")]);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_only_mail_is_snapshotted(&fx, "the approval");
    let fx = s.snap();
    assert!(!has_perform(&fx), "{fx:?}");
    one_not_delivered(&fx, "stale_target");
}

#[test]
fn a_replan_asks_the_probe_so_the_next_turn_sees_the_app_the_task_opened() {
    // Guard (passes today): the planner's next turn is of whatever is in front after its work, e.g.
    // Calculator after "open Calculator".
    let mut s = Sim::with_policy(both_allowed());
    let pe = planner_task(&mut s);
    let (p, calls) = probe(Some(calc_app()));
    s.rt.set_frontmost_probe(p);
    let fx = s.step(Input::PlannerReplan { epoch: pe });
    assert_eq!(calls.load(Ordering::SeqCst), 1, "{fx:?}");
    assert_eq!(snapshot_requests(&fx), vec![&calc_app()], "{fx:?}");
}

#[test]
fn the_wire_code_of_a_type_aimed_at_a_non_text_element_is_not_performed_not_a_text_box() {
    // New `AxErr::NotATextBox`: the receipt the planner reads under "--- last turn". Distinct from
    // `not_performed_attribute_unsupported`, whose legend advice is to click the field's middle.
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    let fx = s.deliver(
        id,
        Delivery::NotPerformed(AxErr::NotATextBox),
        VerifyOutcome::NoEvidence,
    );
    one_not_delivered(&fx, "not_performed_not_a_text_box");
}

// ---- `done` in the turn that does the work ---------------------------------------------
// Today a turn that ran lines is always followed by a replan, so the model needs a whole extra turn
// to write `done`. The planner may now write `done` right after its commands; the port tells the
// runtime with `Input::PlannerSaidDone { epoch }` (only for the `done` command: fail, ask, answer,
// ignore, a cap and a planner error stay `Input::PlannerDone`, which always ends the task).
// The runtime ends the task on `PlannerSaidDone` only when every command of the turn was delivered
// and verified; otherwise it replans exactly as if the turn had ended without `done`. The receipt of
// the last command usually arrives AFTER the done (both travel the same queue, the OS call is slower),
// so each case runs in both orders.

/// The newest planner of the sim says `done` (bare, or with a summary).
fn said_done_with(s: &mut Sim, summary: Option<&str>) -> Vec<Effect> {
    let epoch = s
        .planner
        .started
        .last()
        .expect("no planner was started")
        .epoch;
    s.step(Input::PlannerSaidDone {
        epoch,
        summary: summary.map(str::to_string),
    })
}

fn said_done(s: &mut Sim) -> Vec<Effect> {
    said_done_with(s, None)
}

/// A `done` behind commands that went through is taken after the screen was read, after a press twice: gives it
/// that.
fn read_for_done(s: &mut Sim, all: &mut Vec<Effect>) {
    if snapshot_requests(all).is_empty() {
        return;
    }
    all.extend(s.snap());
    if planner_starts(all).is_empty() && last_state(all) != Some(UiState::Idle) {
        s.advance(100);
        all.extend(s.step(Input::Tick));
        all.extend(s.snap());
    }
}

/// The planner presses Reply and says `done`; the receipt is `d`/`v`, arriving before the done or
/// after it. Returns every effect of the done and the receipt, in the order they happened, and of the
/// reading that a clean one needs.
fn press_done_deliver(
    s: &mut Sim,
    pe: Epoch,
    d: Delivery,
    v: VerifyOutcome,
    done_first: bool,
) -> Vec<Effect> {
    let id = planner_press(s, "Reply", pe);
    let mut all = Vec::new();
    if done_first {
        all.extend(said_done(s));
        all.extend(s.deliver(id, d, v));
    } else {
        all.extend(s.deliver(id, d, v));
        all.extend(said_done(s));
    }
    if d == Delivery::Sent && v == VerifyOutcome::Verified {
        read_for_done(s, &mut all);
    }
    all
}

#[test]
fn a_done_after_clean_verified_deliveries_ends_the_task_without_a_second_turn() {
    for done_first in [true, false] {
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let all = press_done_deliver(
            &mut s,
            pe,
            Delivery::Sent,
            VerifyOutcome::Verified,
            done_first,
        );
        assert_eq!(
            snapshot_requests(&all).len(),
            2,
            "done_first={done_first}: two readings: {all:?}"
        );
        assert!(planner_starts(&all).is_empty(), "{all:?}");
        assert_eq!(last_state(&all), Some(UiState::Idle), "{all:?}");
        assert_eq!(s.planner.started.len(), 1);
        // The task is over: a late replan request is ignored.
        assert!(s.step(Input::PlannerReplan { epoch: pe }).is_empty());
    }
}

#[test]
fn a_done_after_a_delivery_that_was_not_clean_replans_like_a_turn_without_done() {
    let cases = [
        (
            "refused",
            Delivery::Refused(RefuseReason::Covered),
            VerifyOutcome::NoEvidence,
        ),
        (
            "not performed",
            Delivery::NotPerformed(AxErr::ActionUnsupported),
            VerifyOutcome::NoEvidence,
        ),
        (
            "sent uncertain",
            Delivery::SentUncertain,
            VerifyOutcome::NoEvidence,
        ),
        (
            "delivered unverified",
            Delivery::Sent,
            VerifyOutcome::NoEvidence,
        ),
    ];
    for (name, d, v) in cases {
        for done_first in [true, false] {
            let mut s = Sim::new();
            let pe = planner_task(&mut s);
            let all = press_done_deliver(&mut s, pe, d, v, done_first);
            let case = format!("{name}, done_first={done_first}");
            assert_eq!(
                snapshot_requests(&all).len(),
                1,
                "{case}: the screen must be shown again: {all:?}"
            );
            assert!(
                planner_starts(&all).is_empty(),
                "{case}: not before the snapshot"
            );
            let fx = s.snap();
            let starts = planner_starts(&fx);
            assert_eq!(starts.len(), 1, "{case}: {fx:?}");
            assert_eq!(starts[0].epoch, pe, "{case}: same task, same epoch");
            assert_eq!(starts[0].msg, "open Notes and then type hi", "{case}");
            assert_eq!(starts[0].turn.index, 1, "{case}");
            assert!(
                starts[0].turn.last_turn.iter().any(|n| n.contains("Reply")),
                "{case}: the next turn hears what happened to the line: {:?}",
                starts[0].turn.last_turn
            );
            assert_eq!(s.planner.started.len(), 2, "{case}");
            assert_eq!(s.planner.cancels, 0, "{case}: a replan is not a cancel");
        }
    }
}

#[test]
fn a_done_after_a_line_refused_before_it_was_performed_replans() {
    // `Press` of a node that is not on the screen: refused as `stale_target`, no `Delivered` at all.
    for done_first in [true, false] {
        let mut s = Sim::new();
        let _pe = planner_task(&mut s);
        let fx = s.do_action(ra(Action::Press, Some(NodeId(999))));
        assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
        let mut all = Vec::new();
        if done_first {
            all.extend(said_done(&mut s));
            all.extend(s.snap());
        } else {
            all.extend(s.snap());
            all.extend(said_done(&mut s));
        }
        assert_eq!(
            snapshot_requests(&all).len(),
            1,
            "done_first={done_first}: {all:?}"
        );
        let fx = s.snap();
        let starts = planner_starts(&fx);
        assert_eq!(starts.len(), 1, "{fx:?}");
        assert!(
            starts[0]
                .turn
                .last_turn
                .iter()
                .any(|n| n.contains("stale_target")),
            "{:?}",
            starts[0].turn.last_turn
        );
    }
}

#[test]
fn one_unverified_line_among_verified_ones_makes_the_whole_turn_unclean() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let first = planner_press(&mut s, "Reply", pe);
    s.deliver(first, Delivery::Sent, VerifyOutcome::Verified);
    let second = planner_press(&mut s, "Get Mail", pe);
    let mut all = said_done(&mut s);
    all.extend(s.deliver(second, Delivery::Sent, VerifyOutcome::NoEvidence));
    assert_eq!(snapshot_requests(&all).len(), 1, "{all:?}");
    let fx = s.snap();
    let notes = planner_starts(&fx)[0].turn.last_turn.clone();
    assert!(notes.iter().any(|n| n.contains("Reply")), "{notes:?}");
    assert!(notes.iter().any(|n| n.contains("Get Mail")), "{notes:?}");
}

#[test]
fn a_failed_line_that_skipped_the_next_one_makes_the_turn_unclean() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(
        id,
        Delivery::NotPerformed(AxErr::ActionUnsupported),
        VerifyOutcome::NoEvidence,
    );
    // The second line was already on its way: dropped.
    let view = s.desk.snapshot(s.now);
    let get_mail = s.desk.id_of("Get Mail");
    assert!(s
        .action_in(&view, ra(Action::Press, Some(get_mail)), pe)
        .is_empty());
    let all = said_done(&mut s);
    assert_eq!(snapshot_requests(&all).len(), 1, "{all:?}");
    let fx = s.snap();
    let notes = planner_starts(&fx)[0].turn.last_turn.clone();
    assert!(notes.iter().any(|n| n.contains("skipped")), "{notes:?}");
}

#[test]
fn the_cleanliness_of_a_turn_does_not_carry_over_to_the_next_turn() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    // Turn 0: unverified, so the done is not taken.
    let all = press_done_deliver(&mut s, pe, Delivery::Sent, VerifyOutcome::NoEvidence, true);
    assert_eq!(snapshot_requests(&all).len(), 1, "{all:?}");
    let fx = s.snap();
    assert_eq!(planner_starts(&fx)[0].turn.index, 1);
    // Turn 1: clean, and its done ends the task.
    let all = press_done_deliver(&mut s, pe, Delivery::Sent, VerifyOutcome::Verified, true);
    assert_eq!(snapshot_requests(&all).len(), 2, "{all:?}");
    assert!(planner_starts(&all).is_empty(), "{all:?}");
    assert_eq!(last_state(&all), Some(UiState::Idle), "{all:?}");
    assert_eq!(s.planner.started.len(), 2);
}

#[test]
fn a_done_after_a_takeover_starts_nothing() {
    // The user took over while the press was in flight: the planner is cancelled and the late receipt is
    // "interrupted". That is the user's intent moving on, not a turn to repeat.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    let mut all = s.blind(true);
    assert_eq!(s.planner.cancels, 1);
    all.extend(said_done(&mut s));
    all.extend(s.deliver(id, Delivery::Sent, VerifyOutcome::Verified));
    assert!(snapshot_requests(&all).is_empty(), "{all:?}");
    assert!(planner_starts(&all).is_empty(), "{all:?}");
    assert_eq!(s.planner.started.len(), 1);
}

#[test]
fn a_planner_done_that_is_not_the_done_command_always_ends_the_task() {
    // fail, ask, answer, a cap and a planner error arrive as `PlannerDone`: after an unclean line they
    // still end the task (a replan would loop on a cap and talk over an `ask`).
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    let all = s.planner_done();
    assert!(snapshot_requests(&all).is_empty(), "{all:?}");
    assert!(planner_starts(&all).is_empty(), "{all:?}");
    assert_eq!(last_state(&all), Some(UiState::Idle), "{all:?}");
}

#[test]
fn a_done_with_no_lines_ends_the_task() {
    let mut s = Sim::new();
    planner_task(&mut s);
    let all = said_done(&mut s);
    assert!(snapshot_requests(&all).is_empty(), "{all:?}");
    assert_eq!(last_state(&all), Some(UiState::Idle), "{all:?}");
}

#[test]
fn a_done_from_a_planner_that_is_not_the_active_one_changes_nothing() {
    // No planner task at all.
    let mut s = Sim::new();
    assert!(s
        .step(Input::PlannerSaidDone {
            epoch: s.epoch.current(),
            summary: Some("all set".to_string()),
        })
        .is_empty());
    // A stale epoch: says nothing about the current task, which can still replan.
    let pe = planner_task(&mut s);
    let fx = s.step(Input::PlannerSaidDone {
        epoch: Epoch(pe.0 + 5),
        summary: Some("all set".to_string()),
    });
    assert!(says(&fx).is_empty(), "{fx:?}");
    assert!(states(&fx).is_empty(), "{fx:?}");
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    let fx = s.step(Input::PlannerReplan { epoch: pe });
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
}

// ---- The HUD between two turns --------------------------------------------------------
// From the last action of a turn until the next turn's first line the HUD shows Acting: the task is
// going on, and "Thinking" there is the pause the user notices. Before the task has acted at all it
// is still Thinking.

#[test]
fn the_hud_says_thinking_until_the_task_has_acted() {
    let mut s = Sim::new();
    s.text("open Notes and then type hi");
    let fx = s.snap();
    assert_eq!(planner_starts(&fx).len(), 1);
    assert_eq!(last_state(&fx), Some(UiState::Thinking));
    // A replan of a turn that performed nothing (only marks or a say) is still Thinking.
    let pe = s.planner.started[0].epoch;
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    assert_eq!(planner_starts(&fx).len(), 1, "{fx:?}");
    assert_eq!(last_state(&fx), Some(UiState::Thinking), "{fx:?}");
}

#[test]
fn the_hud_stays_acting_from_the_last_action_to_the_next_turns_first_line() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    let mut span = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    span.extend(s.step(Input::PlannerReplan { epoch: pe }));
    span.extend(s.snap());
    assert_eq!(planner_starts(&span).len(), 1, "{span:?}");
    let seen = states(&span);
    assert!(!seen.is_empty(), "{span:?}");
    assert!(
        seen.iter().all(|st| *st == UiState::Acting),
        "the task keeps going: {seen:?}"
    );

    // The next turn's first line: waiting for its snapshot is not "thinking" either.
    let view = s.desk.snapshot(s.now);
    let target = s.desk.id_of("Get Mail");
    let mut line = s.action_in(&view, ra(Action::Press, Some(target)), pe);
    line.extend(s.snap());
    assert_eq!(performs(&line).len(), 1, "{line:?}");
    let seen = states(&line);
    assert!(
        seen.iter().all(|st| *st == UiState::Acting),
        "no Thinking flicker before the next line: {seen:?}"
    );
    assert_eq!(last_state(&line), Some(UiState::Acting));
}

// ---- "Done" is announced by the runtime, and only when it took the done -----
// `Input::PlannerSaidDone { epoch, summary: Option<String> }`. `summary` is the text the
// planner wrote after `done` (`None` for a bare or blank `done`). The port says and
// transcribes nothing for `done`: the runtime emits, on the clean path only,
//   `UiEvent::Transcript { session: None, text: "Atlas: <summary or \"done\">", stage: Final }` and
//   `UiEvent::Say { text: "<summary or \"Done\">", kind: SayKind::Say }`, once each.
// A done that is not taken replans with one extra note in `turn.last_turn`:
//   "done not taken: <command> was not verified; if the screenshot shows the request is complete
//    write done alone, do not repeat it"  (<command> is the command's own note text, e.g. Press "Reply").
// Loop guard, no turn cap: two consecutive turns whose done was not taken and whose commands are the
// same end the task with `Say { "I couldn't do that.", SayKind::Error }` (it was
// "I couldn't confirm it worked", and a second refusal caused only by delivered_unverified receipts is
// accepted as "Done, I think — please check." instead; see the `f8_` tests).

/// `press_done_deliver` for any button, with a summary on the done.
fn press_done_with(
    s: &mut Sim,
    pe: Epoch,
    title: &str,
    d: Delivery,
    v: VerifyOutcome,
    done_first: bool,
    summary: Option<&str>,
) -> Vec<Effect> {
    let id = planner_press(s, title, pe);
    let mut all = Vec::new();
    if done_first {
        all.extend(said_done_with(s, summary));
        all.extend(s.deliver(id, d, v));
    } else {
        all.extend(s.deliver(id, d, v));
        all.extend(said_done_with(s, summary));
    }
    if d == Delivery::Sent && v == VerifyOutcome::Verified {
        read_for_done(s, &mut all);
    }
    all
}

fn final_transcripts(fx: &[Effect]) -> Vec<String> {
    transcripts(fx)
        .into_iter()
        .filter(|(_, _, stage)| *stage == TranscriptStage::Final)
        .map(|(_, text, _)| text)
        .collect()
}

#[test]
fn a_done_that_is_not_taken_announces_nothing_and_tells_the_planner_why() {
    let cases = [
        ("unverified", Delivery::Sent, VerifyOutcome::NoEvidence),
        (
            "refused",
            Delivery::Refused(RefuseReason::Covered),
            VerifyOutcome::NoEvidence,
        ),
    ];
    for (name, d, v) in cases {
        for done_first in [true, false] {
            let case = format!("{name}, done_first={done_first}");
            let mut s = Sim::new();
            let pe = planner_task(&mut s);
            let all = press_done_with(&mut s, pe, "Reply", d, v, done_first, Some("all set"));
            assert!(
                says(&all).is_empty(),
                "{case}: no 'Done' before the runtime has decided: {all:?}"
            );
            assert!(final_transcripts(&all).is_empty(), "{case}: {all:?}");
            let fx = s.snap();
            assert!(says(&fx).is_empty(), "{case}: {fx:?}");
            assert!(final_transcripts(&fx).is_empty(), "{case}: {fx:?}");
            let notes = planner_starts(&fx)[0].turn.last_turn.clone();
            let note = notes
                .iter()
                .find(|n| n.contains("done not taken"))
                .unwrap_or_else(|| panic!("{case}: no 'done not taken' note: {notes:?}"));
            assert!(note.contains("Reply"), "{case}: names the command: {note}");
            assert!(
                note.contains("write done alone") && note.contains("do not repeat it"),
                "{case}: {note}"
            );
            if name == "unverified" {
                assert!(note.contains("was not verified"), "{case}: {note}");
            }
        }
    }
}

#[test]
fn a_clean_done_says_done_once_after_the_runtime_took_it() {
    for summary in [None, Some("all set")] {
        for done_first in [true, false] {
            let case = format!("summary={summary:?}, done_first={done_first}");
            let mut s = Sim::new();
            let pe = planner_task(&mut s);
            let id = planner_press(&mut s, "Reply", pe);
            let mut all = Vec::new();
            if done_first {
                let at_done = said_done_with(&mut s, summary);
                assert!(
                    says(&at_done).is_empty(),
                    "{case}: the receipt is still outstanding: {at_done:?}"
                );
                all.extend(at_done);
                all.extend(s.deliver(id, Delivery::Sent, VerifyOutcome::Verified));
            } else {
                all.extend(s.deliver(id, Delivery::Sent, VerifyOutcome::Verified));
                all.extend(said_done_with(&mut s, summary));
            }
            read_for_done(&mut s, &mut all);
            assert_eq!(
                says(&all),
                vec![(summary.unwrap_or("Done").to_string(), SayKind::Say)],
                "{case}: {all:?}"
            );
            assert_eq!(
                final_transcripts(&all),
                vec![format!("Atlas: {}", summary.unwrap_or("done"))],
                "{case}: {all:?}"
            );
            assert_eq!(last_state(&all), Some(UiState::Idle), "{case}: {all:?}");
            assert_eq!(snapshot_requests(&all).len(), 2, "{case}: {all:?}");
        }
    }
}

#[test]
fn a_done_with_no_lines_says_done_and_a_done_nobody_owns_says_nothing() {
    let mut s = Sim::new();
    planner_task(&mut s);
    let all = said_done_with(&mut s, None);
    assert_eq!(
        says(&all),
        vec![("Done".to_string(), SayKind::Say)],
        "{all:?}"
    );

    // The user took over while the press was in flight: the planner is cancelled; a late done says
    // nothing (the task did not end by itself).
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    let mut all = s.blind(true);
    all.extend(said_done_with(&mut s, Some("all set")));
    all.extend(s.deliver(id, Delivery::Sent, VerifyOutcome::Verified));
    assert!(says(&all).is_empty(), "{all:?}");
    assert!(final_transcripts(&all).is_empty(), "{all:?}");
}

#[test]
fn the_same_commands_twice_with_a_done_that_is_not_taken_end_the_task_as_a_fail() {
    // `Sent`/`NoEvidence` (delivered_unverified) in both turns ends as "Done, I think"; the fail path is for a REAL
    // failure, so the press is refused (not_delivered) both times, and the wording is "I couldn't do that.": "I couldn't
    // confirm it worked" is only true when the work may have been done.
    let refused = Delivery::Refused(RefuseReason::Covered);
    for done_first in [true, false] {
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let all = press_done_with(
            &mut s,
            pe,
            "Reply",
            refused,
            VerifyOutcome::NoEvidence,
            done_first,
            Some("all set"),
        );
        assert_eq!(snapshot_requests(&all).len(), 1, "{all:?}");
        let fx = s.snap();
        assert_eq!(
            planner_starts(&fx).len(),
            1,
            "the first one replans: {fx:?}"
        );

        // Turn 1 repeats the press, and its done is again not taken.
        let all = press_done_with(
            &mut s,
            pe,
            "Reply",
            refused,
            VerifyOutcome::NoEvidence,
            done_first,
            Some("all set"),
        );
        assert_eq!(
            says(&all),
            vec![("I couldn't do that.".to_string(), SayKind::Error)],
            "done_first={done_first}: a fail, not 'Done': {all:?}"
        );
        assert!(
            final_transcripts(&all)
                .iter()
                .all(|t| !t.contains("all set")),
            "{all:?}"
        );
        assert!(snapshot_requests(&all).is_empty(), "{all:?}");
        assert!(planner_starts(&all).is_empty(), "{all:?}");
        assert_eq!(last_state(&all), Some(UiState::Idle), "{all:?}");
        assert_eq!(s.planner.started.len(), 2);
        // The task is over: a late replan request is ignored.
        assert!(s.step(Input::PlannerReplan { epoch: pe }).is_empty());
    }
}

#[test]
fn the_loop_guard_needs_the_same_commands_and_consecutive_refused_dones() {
    // Different commands in the second turn: the planner is trying something else, so it replans.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    press_done_with(
        &mut s,
        pe,
        "Reply",
        Delivery::Sent,
        VerifyOutcome::NoEvidence,
        false,
        None,
    );
    s.snap();
    let all = press_done_with(
        &mut s,
        pe,
        "Get Mail",
        Delivery::Sent,
        VerifyOutcome::NoEvidence,
        false,
        None,
    );
    assert!(says(&all).is_empty(), "{all:?}");
    assert_eq!(snapshot_requests(&all).len(), 1, "{all:?}");
    let fx = s.snap();
    assert_eq!(planner_starts(&fx)[0].turn.index, 2, "{fx:?}");

    // Same commands, but the second turn's done is taken (verified this time): the task is done.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    press_done_with(
        &mut s,
        pe,
        "Reply",
        Delivery::Sent,
        VerifyOutcome::NoEvidence,
        false,
        None,
    );
    s.snap();
    let all = press_done_with(
        &mut s,
        pe,
        "Reply",
        Delivery::Sent,
        VerifyOutcome::Verified,
        false,
        None,
    );
    assert_eq!(
        says(&all),
        vec![("Done".to_string(), SayKind::Say)],
        "{all:?}"
    );

    // A turn without a done in between: the refused dones are not consecutive.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    press_done_with(
        &mut s,
        pe,
        "Reply",
        Delivery::Sent,
        VerifyOutcome::NoEvidence,
        false,
        None,
    );
    s.snap();
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    s.step(Input::PlannerReplan { epoch: pe });
    s.snap();
    let all = press_done_with(
        &mut s,
        pe,
        "Reply",
        Delivery::Sent,
        VerifyOutcome::NoEvidence,
        false,
        None,
    );
    assert!(says(&all).is_empty(), "{all:?}");
    assert_eq!(snapshot_requests(&all).len(), 1, "{all:?}");
}

// ---- The replan keeps a compact history of the task's earlier turns -----------
// With the notes of the last turn only, a planner on its third turn would not know what turns 0 and 1 had done and
// would repeat them. So `turn.last_turn` of turn N starts with one
// line per earlier turn (oldest first, the last turn excluded), `turn <k>: <that turn's commands and
// their dispositions>` with k the 0-based turn index, each at most 160 chars, the newest 10 turns
// kept; the last turn's own receipt notes follow, as before. The history is per task.

/// Press `title`, deliver `d`/`v`, replan; returns the next turn's request.
fn press_and_replan(
    s: &mut Sim,
    title: &str,
    pe: Epoch,
    d: Delivery,
    v: VerifyOutcome,
) -> PlannerRequest {
    let id = planner_press(s, title, pe);
    s.deliver(id, d, v);
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    planner_starts(&fx)
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no next turn: {fx:?}"))
        .clone()
}

fn history_lines(req: &PlannerRequest) -> Vec<&String> {
    req.turn
        .last_turn
        .iter()
        .filter(|l| l.starts_with("turn "))
        .collect()
}

#[test]
fn a_replan_carries_one_line_per_earlier_turn_before_the_last_turns_notes() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let r1 = press_and_replan(
        &mut s,
        "Reply",
        pe,
        Delivery::Sent,
        VerifyOutcome::NoEvidence,
    );
    // Turn 1 follows turn 0 directly: there is no earlier turn than the last one.
    assert_eq!(r1.turn.index, 1);
    assert!(history_lines(&r1).is_empty(), "{:?}", r1.turn.last_turn);
    // Its receipt, and what to do about a press that changed nothing (before: the receipt only).
    assert_eq!(r1.turn.last_turn.len(), 2, "{:?}", r1.turn.last_turn);

    let r2 = press_and_replan(
        &mut s,
        "Get Mail",
        pe,
        Delivery::Sent,
        VerifyOutcome::Verified,
    );
    assert_eq!(r2.turn.index, 2);
    let lt = &r2.turn.last_turn;
    assert!(
        lt[0].starts_with("turn 0:"),
        "history first, oldest first: {lt:?}"
    );
    assert!(
        lt[0].contains("Reply") && lt[0].contains("delivered_unverified"),
        "the line says what turn 0 did and how it ended: {lt:?}"
    );
    assert_eq!(history_lines(&r2).len(), 1, "{lt:?}");
    assert!(
        lt.iter()
            .any(|l| !l.starts_with("turn ") && l.contains("Get Mail")),
        "the last turn's own note stays: {lt:?}"
    );

    let r3 = press_and_replan(&mut s, "Reply", pe, Delivery::Sent, VerifyOutcome::Verified);
    let h: Vec<&str> = history_lines(&r3).iter().map(|l| l.as_str()).collect();
    assert_eq!(h.len(), 2, "{:?}", r3.turn.last_turn);
    assert!(
        h[0].starts_with("turn 0:") && h[0].contains("Reply"),
        "{h:?}"
    );
    assert!(
        h[1].starts_with("turn 1:") && h[1].contains("Get Mail"),
        "{h:?}"
    );
    assert!(
        r3.turn.last_turn[..2]
            .iter()
            .all(|l| l.starts_with("turn ")),
        "history before the notes: {:?}",
        r3.turn.last_turn
    );
}

#[test]
fn a_history_line_is_capped_at_160_characters() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    // Six commands in one turn: their notes alone are over 200 characters.
    for _ in 0..6 {
        let id = planner_press(&mut s, "Get Mail", pe);
        s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    }
    s.step(Input::PlannerReplan { epoch: pe });
    s.snap();
    let r2 = press_and_replan(&mut s, "Reply", pe, Delivery::Sent, VerifyOutcome::Verified);
    let h = history_lines(&r2);
    assert_eq!(h.len(), 1, "{:?}", r2.turn.last_turn);
    assert!(h[0].starts_with("turn 0:"), "{}", h[0]);
    assert!(h[0].contains("Get Mail"), "{}", h[0]);
    assert!(
        h[0].chars().count() <= 160,
        "{} chars: {}",
        h[0].chars().count(),
        h[0]
    );
}

#[test]
fn only_the_newest_thirty_turns_are_kept_in_the_history() {
    // 30 (was 10): a long task that forgets its first turns repeats them.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let mut req = None;
    for _ in 0..34 {
        req = Some(press_and_replan(
            &mut s,
            "Get Mail",
            pe,
            Delivery::Sent,
            VerifyOutcome::Verified,
        ));
    }
    let req = req.unwrap();
    assert_eq!(req.turn.index, 34);
    let h = history_lines(&req);
    assert!(h.len() == 30, "thirty: {:?}", req.turn.last_turn);
    assert!(
        h.last().unwrap().starts_with("turn 32:"),
        "the newest earlier turn is kept, the last turn (33) is in the notes: {h:?}"
    );
    assert!(
        h.iter()
            .all(|l| !l.starts_with("turn 0:") && !l.starts_with("turn 1:")),
        "the oldest are dropped: {h:?}"
    );
    let numbers: Vec<u32> = h
        .iter()
        .map(|l| {
            l["turn ".len()..]
                .split(':')
                .next()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect();
    assert!(
        numbers.windows(2).all(|w| w[0] < w[1]),
        "oldest first: {numbers:?}"
    );
}

#[test]
fn a_new_task_starts_with_no_history() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    for _ in 0..3 {
        press_and_replan(&mut s, "Reply", pe, Delivery::Sent, VerifyOutcome::Verified);
    }
    s.planner_done();
    s.text("open Mail and then type hello");
    s.snap();
    let started = s.planner.started.last().unwrap().clone();
    assert_eq!(started.turn, TurnInfo::default());
    let pe2 = started.epoch;
    let r1 = press_and_replan(
        &mut s,
        "Get Mail",
        pe2,
        Delivery::Sent,
        VerifyOutcome::Verified,
    );
    assert_eq!(r1.turn.index, 1);
    assert!(
        history_lines(&r1).is_empty(),
        "nothing of the old task: {:?}",
        r1.turn.last_turn
    );
    let r2 = press_and_replan(
        &mut s,
        "Get Mail",
        pe2,
        Delivery::Sent,
        VerifyOutcome::Verified,
    );
    let h = history_lines(&r2);
    assert_eq!(h.len(), 1, "{:?}", r2.turn.last_turn);
    assert!(
        h[0].starts_with("turn 0:") && h[0].contains("Get Mail"),
        "{h:?}"
    );
}

// ---------------------------------------------------------------------------
// Loop guard false positive, log lines, the
// port-refused-done guard and the hard turn cap.
// ---------------------------------------------------------------------------

/// The planner (epoch `pe`) presses an element this screen does not have, as seen on an older view
/// of it (`name` is its title there), then writes `done`. The line is refused `stale_target` before
/// it is performed; returns the effects of the done and of the snapshot that refuses the line.
fn stale_press_done(s: &mut Sim, pe: Epoch, name: &str) -> Vec<Effect> {
    let mut older = FakeDesktop::with_items(&[("AXButton", name)]);
    let view = older.snapshot(s.now);
    let target = older.id_of(name);
    let fx = s.action_in(&view, ra(Action::Press, Some(target)), pe);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    let mut all = said_done(s);
    all.extend(s.snap());
    all
}

#[test]
fn two_different_refused_lines_with_a_done_each_are_not_a_loop() {
    // A line refused before its description exists wrote the placeholder "a command -> not_delivered
    // (stale_target)", so two DIFFERENT stale presses looked like "the same commands" and the loop
    // guard ended a task that was only retrying other things.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let all = stale_press_done(&mut s, pe, "Alpha");
    assert_eq!(snapshot_requests(&all).len(), 1, "turn 0 replans: {all:?}");
    let fx = s.snap();
    assert_eq!(planner_starts(&fx).len(), 1, "{fx:?}");

    let all = stale_press_done(&mut s, pe, "Bravo");
    assert!(
        says(&all).is_empty(),
        "no \"I couldn't confirm it worked\" for a different command: {all:?}"
    );
    assert_eq!(
        snapshot_requests(&all).len(),
        1,
        "turn 1 replans (a third turn is requested): {all:?}"
    );
    let fx = s.snap();
    assert_eq!(planner_starts(&fx).len(), 1, "{fx:?}");
    assert_eq!(s.planner.started.len(), 3);
}

#[test]
fn a_done_not_taken_and_the_loop_guard_leave_codes_only_log_lines() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    // Turn 0: the press is refused (an unverified press twice now ends as "Done, I think", so
    // the failing loop guard needs a real failure), so the done is not taken.
    let refused = Delivery::Refused(RefuseReason::Covered);
    press_done_with(
        &mut s,
        pe,
        "Reply",
        refused,
        VerifyOutcome::NoEvidence,
        true,
        Some("SECRETSUMMARY"),
    );
    s.snap();
    // Turn 1: the same press again; its done is refused a second time and the task ends.
    let all = press_done_with(
        &mut s,
        pe,
        "Reply",
        refused,
        VerifyOutcome::NoEvidence,
        true,
        Some("SECRETSUMMARY"),
    );
    assert_eq!(says(&all).len(), 1, "the guard ended the task: {all:?}");

    let log = std::fs::read_to_string(logdir.path().join("atlas.log")).unwrap_or_default();
    let lines: Vec<&str> = log
        .lines()
        .map(|l| l.split_once(' ').map_or(l, |(_, rest)| rest))
        .collect();
    // The first non-verified disposition code, nothing else of the turn (no label, no summary).
    let first = format!(
        "[atlas] task {} turn 0 done not taken (not_delivered/refused_covered)",
        pe.0
    );
    assert!(lines.contains(&first.as_str()), "{first}\nin {log}");
    let second = format!(
        "[atlas] task {} turn 1 done refused twice, task ended",
        pe.0
    );
    assert!(lines.contains(&second.as_str()), "{second}\nin {log}");
}

#[test]
fn the_loop_guard_failure_is_also_a_transcript_line() {
    // Like a port failure, the guard's failure shows in the transcript strip, not only as a Say.
    // Refused (not_delivered) presses, not unverified ones, and the new wording.
    let refused = Delivery::Refused(RefuseReason::Covered);
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    press_done_with(
        &mut s,
        pe,
        "Reply",
        refused,
        VerifyOutcome::NoEvidence,
        true,
        None,
    );
    s.snap();
    let all = press_done_with(
        &mut s,
        pe,
        "Reply",
        refused,
        VerifyOutcome::NoEvidence,
        true,
        None,
    );
    assert_eq!(
        says(&all),
        vec![("I couldn't do that.".to_string(), SayKind::Error)],
        "{all:?}"
    );
    assert!(
        transcripts(&all)
            .iter()
            .any(|(_, text, _)| text.contains("I couldn't do that.")),
        "{all:?}"
    );
}

// The port itself refuses a `done` that followed a line it rejected and asks for a
// replan. That refusal now travels as `Input::PlannerRefusedDone { epoch, lines }` (instead of
// `PlannerReplan`): `lines` are the rejected lines of the turn as the port reported them. The runtime
// replans exactly as for `PlannerReplan`, and a second one in a row with the same `lines` ends the task
// like the loop guard of `resolve_done` ("I couldn't do that." Error, a Transcript line).

fn port_refused_done(s: &mut Sim, pe: Epoch, lines: &[&str]) -> Vec<Effect> {
    s.step(Input::PlannerRefusedDone {
        epoch: pe,
        lines: lines.iter().map(|l| l.to_string()).collect(),
    })
}

#[test]
fn a_port_refused_done_replans_like_a_replan() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let fx = port_refused_done(&mut s, pe, &["click @99"]);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    assert!(says(&fx).is_empty(), "{fx:?}");
    let fx = s.snap();
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    assert_eq!(starts[0].turn.index, 1);
    // A stale epoch changes nothing.
    assert!(s
        .step(Input::PlannerRefusedDone {
            epoch: Epoch(pe.0 + 5),
            lines: vec!["click @99".into()],
        })
        .is_empty());
}

#[test]
fn two_port_refused_dones_with_the_same_rejected_lines_end_the_task() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let fx = port_refused_done(&mut s, pe, &["click @99"]);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    s.snap();
    let fx = port_refused_done(&mut s, pe, &["click @99"]);
    // The loop guard's failure says "I couldn't do that." (it was "I couldn't confirm it worked").
    assert_eq!(
        says(&fx),
        vec![("I couldn't do that.".to_string(), SayKind::Error)],
        "{fx:?}"
    );
    assert!(
        transcripts(&fx)
            .iter()
            .any(|(_, t, _)| t.contains("I couldn't do that.")),
        "{fx:?}"
    );
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
    assert_eq!(last_state(&fx), Some(UiState::Idle), "{fx:?}");
    assert_eq!(s.planner.started.len(), 2);
    // The task is over: a late replan request is ignored.
    assert!(s.step(Input::PlannerReplan { epoch: pe }).is_empty());
}

#[test]
fn port_refused_dones_need_the_same_lines_and_to_be_consecutive() {
    // Different rejected lines: the planner is trying something else.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    port_refused_done(&mut s, pe, &["click @99"]);
    s.snap();
    let fx = port_refused_done(&mut s, pe, &["click @98"]);
    assert!(says(&fx).is_empty(), "{fx:?}");
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");

    // A turn with no refused done in between resets the count.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    port_refused_done(&mut s, pe, &["click @99"]);
    s.snap();
    s.step(Input::PlannerReplan { epoch: pe });
    s.snap();
    let fx = port_refused_done(&mut s, pe, &["click @99"]);
    assert!(says(&fx).is_empty(), "{fx:?}");
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_task_ends_after_25_planner_turns() {
    // Hard cap, whatever the turns did: 25 planner turns run; the replan that would start the 26th
    // ends the task with a Say instead.
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    for turn in 1..25 {
        let fx = s.step(Input::PlannerReplan { epoch: pe });
        assert_eq!(snapshot_requests(&fx).len(), 1, "turn {turn}: {fx:?}");
        let fx = s.snap();
        assert_eq!(planner_starts(&fx).len(), 1, "turn {turn}: {fx:?}");
    }
    assert_eq!(s.planner.started.len(), 25);
    let fx = s.step(Input::PlannerReplan { epoch: pe });
    assert_eq!(
        says(&fx),
        vec![("I stopped after 25 steps".to_string(), SayKind::Error)],
        "{fx:?}"
    );
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
    assert_eq!(last_state(&fx), Some(UiState::Idle), "{fx:?}");
    assert_eq!(s.planner.started.len(), 25, "no 26th turn");

    // A log line names the task and the cap (codes and numbers only).
    let log = std::fs::read_to_string(logdir.path().join("atlas.log")).unwrap_or_default();
    let prefix = format!("[atlas] task {} ", pe.0);
    assert!(
        log.lines()
            .map(|l| l.split_once(' ').map_or(l, |(_, rest)| rest))
            .any(|l| l.starts_with(&prefix) && l.contains("25")),
        "{log}"
    );
}

// ---------------------------------------------------------------------------
// `Effect::PlannerDoneTaken { epoch }`
// ---------------------------------------------------------------------------
// The port holds a `done` as pending session memory and cannot see whether the runtime took it. The
// runtime says so with `Effect::PlannerDoneTaken { epoch }` (the executor forwards it to
// `PlannerPort::done_taken`), emitted on exactly one path: the clean branch of `resolve_done`, the
// one that says "Done" / the summary. Every other end of a task, whatever the planner wrote before it,
// leaves the port without the signal, and the done is no memory.

fn done_takens(fx: &[Effect]) -> Vec<Epoch> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::PlannerDoneTaken { epoch } => Some(*epoch),
            _ => None,
        })
        .collect()
}

#[test]
fn a_done_the_runtime_took_emits_planner_done_taken_once_with_the_tasks_epoch() {
    for summary in [None, Some("all set")] {
        for done_first in [true, false] {
            let case = format!("summary={summary:?}, done_first={done_first}");
            let mut s = Sim::new();
            let pe = planner_task(&mut s);
            let all = press_done_with(
                &mut s,
                pe,
                "Reply",
                Delivery::Sent,
                VerifyOutcome::Verified,
                done_first,
                summary,
            );
            assert_eq!(done_takens(&all), vec![pe], "{case}: {all:?}");
            // It comes with the announcement, not before: both are the clean branch.
            assert_eq!(says(&all).len(), 1, "{case}: {all:?}");
        }
    }
}

#[test]
fn a_done_with_no_lines_also_emits_it() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let all = said_done(&mut s);
    assert_eq!(done_takens(&all), vec![pe], "{all:?}");
}

#[test]
fn the_signal_waits_until_the_turns_receipts_are_in() {
    // Done before the receipt: the runtime has not taken it yet, so there is nothing to tell.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    let at_done = said_done(&mut s);
    assert!(done_takens(&at_done).is_empty(), "{at_done:?}");
    let mut at_receipt = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    read_for_done(&mut s, &mut at_receipt);
    assert_eq!(done_takens(&at_receipt), vec![pe], "{at_receipt:?}");
}

#[test]
fn a_done_that_is_not_taken_emits_nothing_and_the_later_taken_one_emits_once() {
    for done_first in [true, false] {
        let case = format!("done_first={done_first}");
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        // Turn 0: unverified, so the done is refused and the task replans.
        let mut all = press_done_with(
            &mut s,
            pe,
            "Reply",
            Delivery::Sent,
            VerifyOutcome::NoEvidence,
            done_first,
            Some("all set"),
        );
        all.extend(s.snap());
        assert!(done_takens(&all).is_empty(), "{case}: {all:?}");
        // Turn 1: verified this time; its done is taken.
        let second = press_done_with(
            &mut s,
            pe,
            "Reply",
            Delivery::Sent,
            VerifyOutcome::Verified,
            done_first,
            Some("all set"),
        );
        assert_eq!(done_takens(&second), vec![pe], "{case}: {second:?}");
    }
}

#[test]
fn the_loop_guard_ending_the_task_emits_no_signal() {
    for done_first in [true, false] {
        let case = format!("done_first={done_first}");
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let mut all = Vec::new();
        for _ in 0..2 {
            // Refused presses (a real failure); two unverified ones end as "Done, I think".
            all.extend(press_done_with(
                &mut s,
                pe,
                "Reply",
                Delivery::Refused(RefuseReason::Covered),
                VerifyOutcome::NoEvidence,
                done_first,
                Some("all set"),
            ));
            all.extend(s.snap());
        }
        assert_eq!(
            says(&all),
            vec![("I couldn't do that.".to_string(), SayKind::Error)],
            "{case}: the guard ended the task: {all:?}"
        );
        assert!(done_takens(&all).is_empty(), "{case}: {all:?}");
    }
}

#[test]
fn two_port_refused_dones_ending_the_task_emit_no_signal() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let mut all = port_refused_done(&mut s, pe, &["click @99"]);
    all.extend(s.snap());
    all.extend(port_refused_done(&mut s, pe, &["click @99"]));
    assert_eq!(says(&all).len(), 1, "the task ended as a failure: {all:?}");
    assert!(done_takens(&all).is_empty(), "{all:?}");
}

#[test]
fn the_25_turn_cap_after_a_refused_done_emits_no_signal() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    // Turn 0 ends with a done the runtime refuses (unverified): this is the done the port holds.
    let mut all = press_done_with(
        &mut s,
        pe,
        "Reply",
        Delivery::Sent,
        VerifyOutcome::NoEvidence,
        false,
        Some("all set"),
    );
    all.extend(s.snap());
    // Then plain replans until the cap ends the task.
    for _ in 0..40 {
        let fx = s.step(Input::PlannerReplan { epoch: pe });
        let capped = !says(&fx).is_empty();
        all.extend(fx);
        if capped {
            break;
        }
        all.extend(s.snap());
    }
    assert_eq!(
        says(&all),
        vec![("I stopped after 25 steps".to_string(), SayKind::Error)],
        "the cap ended the task: {all:?}"
    );
    assert!(done_takens(&all).is_empty(), "{all:?}");
}

#[test]
fn a_confirmation_asked_in_the_same_turn_as_the_done_emits_no_signal_whatever_the_answer() {
    // `click @Send` + `done "Sent"`: the risky click asks, which ends the planner's task. The late
    // `PlannerSaidDone` is ignored, so the runtime never took a done; the human's answer changes
    // nothing about that.
    for done_before_the_ask in [true, false] {
        for answer in [ConfirmAnswer::Deny, ConfirmAnswer::Once] {
            let case = format!("done_before_the_ask={done_before_the_ask}, answer={answer:?}");
            let mut s = Sim::new();
            let pe = planner_task(&mut s);
            let view = s.desk.snapshot(s.now);
            let send = s.desk.id_of("Send");
            let mut all = s.action_in(&view, ra(Action::Press, Some(send)), pe);
            if done_before_the_ask {
                all.extend(said_done_with(&mut s, Some("Sent")));
            }
            all.extend(s.snap());
            let req = asks(&all)
                .first()
                .map(|r| r.id.clone())
                .unwrap_or_else(|| panic!("{case}: the risky click must ask: {all:?}"));
            if !done_before_the_ask {
                all.extend(said_done_with(&mut s, Some("Sent")));
            }
            all.extend(match answer {
                ConfirmAnswer::Deny => s.confirm(&req, ConfirmAnswer::Deny),
                _ => approve(&mut s, &req),
            });
            all.extend(s.step(Input::PlannerReplan { epoch: pe }));
            assert!(done_takens(&all).is_empty(), "{case}: {all:?}");
            assert!(
                says(&all).iter().all(|(t, _)| t != "Sent"),
                "{case}: the done was never announced: {all:?}"
            );
        }
    }
}

#[test]
fn a_stop_or_a_kill_after_a_refused_done_emits_no_signal() {
    // The user stops (or hits the kill switch) with a refused done on record, with the next turn
    // waiting for its snapshot or after it started; a late done or receipt afterwards is ignored.
    for how in ["stop", "kill"] {
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let mut all = press_done_with(
            &mut s,
            pe,
            "Reply",
            Delivery::Sent,
            VerifyOutcome::NoEvidence,
            false,
            Some("all set"),
        );
        all.extend(s.snap());
        assert_eq!(s.planner.started.len(), 2, "{how}: the task replanned");
        match how {
            "stop" => all.extend(s.step(Input::Stop)),
            // A kill the takeover cell confirms (a bare signal is only a wake-up).
            _ => all.extend(s.publish(Some(Signal::Kill))),
        }
        all.extend(said_done_with(&mut s, Some("all set")));
        assert!(done_takens(&all).is_empty(), "{how}: {all:?}");
    }
}

#[test]
fn a_stop_between_the_done_and_its_receipt_emits_no_signal() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    let mut all = said_done(&mut s);
    all.extend(s.step(Input::Stop));
    all.extend(s.deliver(id, Delivery::Sent, VerifyOutcome::Verified));
    assert!(done_takens(&all).is_empty(), "{all:?}");
    assert!(says(&all).is_empty(), "{all:?}");
}

#[test]
fn a_takeover_between_the_done_and_its_receipt_emits_no_signal() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    let mut all = s.blind(true);
    all.extend(said_done(&mut s));
    all.extend(s.deliver(id, Delivery::Sent, VerifyOutcome::Verified));
    assert!(done_takens(&all).is_empty(), "{all:?}");
}

#[test]
fn a_planner_end_that_is_not_the_done_command_emits_no_signal() {
    // fail, ask, answer, a cap, a planner error: `PlannerDone`, which the port remembers itself.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    let mut all = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    all.extend(s.planner_done());
    assert!(done_takens(&all).is_empty(), "{all:?}");
}

#[test]
fn a_done_from_a_planner_that_is_not_the_active_one_emits_no_signal() {
    // No task at all, then a stale epoch, then the right epoch after the task already ended.
    let mut s = Sim::new();
    let fx = s.step(Input::PlannerSaidDone {
        epoch: s.epoch.current(),
        summary: None,
    });
    assert!(done_takens(&fx).is_empty(), "{fx:?}");
    let pe = planner_task(&mut s);
    let fx = s.step(Input::PlannerSaidDone {
        epoch: Epoch(pe.0 + 5),
        summary: None,
    });
    assert!(done_takens(&fx).is_empty(), "{fx:?}");
    let first = said_done(&mut s);
    assert_eq!(done_takens(&first), vec![pe], "{first:?}");
    // The task is over: a second done for it is ignored, so no second signal.
    let again = said_done(&mut s);
    assert!(done_takens(&again).is_empty(), "{again:?}");
}

// ---------------------------------------------------------------------------
// A fresh snapshot near the end of speech.
// The snapshot prefetched at `SpeechStart` is older than `MAX_SNAPSHOT_AGE_MS` (2000 ms) by the time a
// long sentence ends, so the Final took a new one and waited for it. A `Partial` after the first
// prefetch now re-prefetches (`TakeSnapshot`) when the newest snapshot is older than ~1200 ms, with at
// most one request in flight, so the Final finds one younger than 2000 ms. Nothing changes while a
// task is running, paused or killed, and a `Partial` with no earlier prefetch asks for nothing.
// ---------------------------------------------------------------------------

#[test]
fn a_partial_after_an_old_prefetch_takes_a_fresh_snapshot_so_the_final_can_act_at_once() {
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.snap(); // taken at 1000
    s.advance(1_500);
    let fx = s.step(partial(1, 1, "click ", "Rep"));
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    assert_eq!(
        transcripts(&fx),
        vec![(Some(1), "click Rep".to_string(), TranscriptStage::Partial)],
        "the partial still shows its transcript"
    );
    assert!(!has_perform(&fx), "a prefetch alone does nothing: {fx:?}");
    let fx = s.snap(); // taken at 2500
    assert!(!has_perform(&fx), "{fx:?}");
    // The final comes 1500 ms after that: the first snapshot is 3000 ms old, the second 1500.
    s.advance(1_500);
    let fx = s.step(final_text(1, 3, "click reply."));
    assert!(
        snapshot_requests(&fx).is_empty(),
        "the refreshed snapshot is younger than 2000 ms: {fx:?}"
    );
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_partial_while_the_prefetch_is_young_asks_for_nothing() {
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.snap(); // taken at 1000
    s.advance(1_000);
    let fx = s.step(partial(1, 1, "click ", "Rep"));
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    assert_no_actions(&fx);
}

#[test]
fn only_one_refresh_is_in_flight_and_the_next_one_waits_for_the_snapshot_to_age_again() {
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.snap(); // taken at 1000
    s.advance(1_500);
    let fx = s.step(partial(1, 1, "click ", "Rep"));
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    // Still unanswered: more partials do not pile up requests.
    s.advance(100);
    let fx = s.step(partial(1, 2, "click ", "Reply"));
    assert!(snapshot_requests(&fx).is_empty(), "one in flight: {fx:?}");
    s.advance(100);
    let fx = s.step(partial(1, 3, "click reply", ""));
    assert!(snapshot_requests(&fx).is_empty(), "one in flight: {fx:?}");
    // Answered (taken at 1700): young again, then old again.
    s.snap();
    s.advance(1_000);
    let fx = s.step(partial(1, 4, "click reply", " now"));
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    s.advance(500);
    let fx = s.step(partial(1, 5, "click reply", " now please"));
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "1500 ms old: refreshed again: {fx:?}"
    );
}

#[test]
fn a_partial_with_no_earlier_prefetch_asks_for_nothing() {
    let mut s = Sim::new();
    s.advance(5_000);
    let fx = s.step(partial(4, 1, "click ", "Rep"));
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
}

#[test]
fn a_partial_does_not_disturb_a_running_task_a_pause_or_a_kill() {
    // Running task (Thinking): the speech heard meanwhile may be a new command, but no snapshot of
    // its own is taken for it (the same rule as `SpeechStart`).
    let mut s = Sim::new();
    planner_task(&mut s);
    s.advance(3_000);
    let fx = s.step(partial(1, 1, "stop ", "that"));
    assert!(snapshot_requests(&fx).is_empty(), "task running: {fx:?}");

    // Paused (keyboard blind): nothing is requested.
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.snap();
    s.blind(true);
    s.advance(1_500);
    let fx = s.step(partial(1, 1, "click ", "Rep"));
    assert!(snapshot_requests(&fx).is_empty(), "paused: {fx:?}");

    // Killed: nothing is requested.
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.snap();
    s.kill.store(true, Ordering::SeqCst);
    s.advance(1_500);
    let fx = s.step(partial(1, 1, "click ", "Rep"));
    assert!(snapshot_requests(&fx).is_empty(), "killed: {fx:?}");
}

// ---------------------------------------------------------------------------
// The second refused done is softened when it is only unverified.
// A second consecutive refused `done` with the same commands (the loop guard) is no failure when every
// receipt was delivered_unverified (the click or key went out and nothing could be observed): the user would do by hand
// what was done. So:
// - the cause is only delivered_unverified receipts (of the second turn): the done is ACCEPTED, the
//   user hears `Say { "Done, I think — please check.", SayKind::Say }` (and a Transcript line), the log
//   has `done accepted unverified`, and the task is over. It is NOT cleanly verified, so the runtime
//   does not emit `PlannerDoneTaken`: the port must not remember it as a done task (session memory).
// - any not_delivered receipt among the cause keeps the fail path, now worded "I couldn't do that."
//   (the existing loop-guard tests above were updated to it).
// ---------------------------------------------------------------------------

const DONE_I_THINK: &str = "Done, I think — please check.";

#[test]
fn a_second_refused_done_with_only_unverified_receipts_is_accepted_as_done_i_think() {
    for done_first in [true, false] {
        let case = format!("done_first={done_first}");
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let first = press_done_with(
            &mut s,
            pe,
            "Reply",
            Delivery::Sent,
            VerifyOutcome::NoEvidence,
            done_first,
            Some("all set"),
        );
        assert!(
            says(&first).is_empty(),
            "{case}: the first only replans: {first:?}"
        );
        assert_eq!(snapshot_requests(&first).len(), 1, "{case}: {first:?}");
        s.snap();

        let all = press_done_with(
            &mut s,
            pe,
            "Reply",
            Delivery::Sent,
            VerifyOutcome::NoEvidence,
            done_first,
            Some("all set"),
        );
        assert_eq!(
            says(&all),
            vec![(DONE_I_THINK.to_string(), SayKind::Say)],
            "{case}: accepted, in words that admit it was not verified: {all:?}"
        );
        assert!(
            final_transcripts(&all)
                .iter()
                .any(|t| t.contains(DONE_I_THINK)),
            "{case}: {all:?}"
        );
        assert!(
            done_takens(&all).is_empty(),
            "{case}: not cleanly verified, so no PlannerDoneTaken (memory must not record it): {all:?}"
        );
        assert!(snapshot_requests(&all).is_empty(), "{case}: {all:?}");
        assert!(planner_starts(&all).is_empty(), "{case}: {all:?}");
        assert_eq!(last_state(&all), Some(UiState::Idle), "{case}: {all:?}");
        assert_eq!(s.planner.started.len(), 2, "{case}");
        // The task is over: a late replan request is ignored.
        assert!(s.step(Input::PlannerReplan { epoch: pe }).is_empty());
    }
}

#[test]
fn accepting_an_unverified_done_leaves_a_codes_only_log_line() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    for _ in 0..2 {
        press_done_with(
            &mut s,
            pe,
            "Reply",
            Delivery::Sent,
            VerifyOutcome::NoEvidence,
            true,
            Some("SECRETSUMMARY"),
        );
        s.snap();
    }
    let log = std::fs::read_to_string(logdir.path().join("atlas.log")).unwrap_or_default();
    let prefix = format!("[atlas] task {} turn 1 ", pe.0);
    assert!(
        log.lines()
            .map(|l| l.split_once(' ').map_or(l, |(_, rest)| rest))
            .any(|l| l.starts_with(&prefix) && l.contains("done accepted unverified")),
        "{prefix}... done accepted unverified\nin {log}"
    );
    assert!(!log.contains("SECRETSUMMARY"), "{log}");
}

/// One planner turn with two commands, `Reply` unverified then `Get Mail` refused, and a done.
fn mixed_turn_with_done(s: &mut Sim, pe: Epoch, done_first: bool) -> Vec<Effect> {
    let a = planner_press(s, "Reply", pe);
    let mut all = s.deliver(a, Delivery::Sent, VerifyOutcome::NoEvidence);
    let b = planner_press(s, "Get Mail", pe);
    let refused = Delivery::Refused(RefuseReason::Covered);
    if done_first {
        all.extend(said_done(s));
        all.extend(s.deliver(b, refused, VerifyOutcome::NoEvidence));
    } else {
        all.extend(s.deliver(b, refused, VerifyOutcome::NoEvidence));
        all.extend(said_done(s));
    }
    all
}

#[test]
fn one_real_failure_among_unverified_receipts_keeps_the_fail_path() {
    for done_first in [true, false] {
        let case = format!("done_first={done_first}");
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        mixed_turn_with_done(&mut s, pe, done_first);
        s.snap();
        let all = mixed_turn_with_done(&mut s, pe, done_first);
        assert_eq!(
            says(&all),
            vec![("I couldn't do that.".to_string(), SayKind::Error)],
            "{case}: a not_delivered receipt is a real failure: {all:?}"
        );
        assert!(done_takens(&all).is_empty(), "{case}: {all:?}");
    }
}

#[test]
fn it_is_the_second_turns_receipts_that_decide() {
    // Turn 0 was only unverified; turn 1 repeats the press and it is now refused: a real failure.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    press_done_with(
        &mut s,
        pe,
        "Reply",
        Delivery::Sent,
        VerifyOutcome::NoEvidence,
        false,
        None,
    );
    s.snap();
    let all = press_done_with(
        &mut s,
        pe,
        "Reply",
        Delivery::Refused(RefuseReason::Covered),
        VerifyOutcome::NoEvidence,
        false,
        None,
    );
    assert_eq!(
        says(&all),
        vec![("I couldn't do that.".to_string(), SayKind::Error)],
        "{all:?}"
    );
}

// ---------------------------------------------------------------------------
// Codes-only log lines. Words of the user or the screen never reach them.
// - per perform: `[atlas-act] task <epoch> <action kind> -> <disposition>[ (<reason>)]`; the kind is
//   the name of the `Action` variant (Press, TypeText, Key, ClickAt ...), never its payload; the
//   parenthesized reason is left out when there is none, like the receipt notes.
// - `[atlas] final→planner <N>ms`: from a voice Final to the `StartPlanner` of its task (0 ms on a
//   prefetched snapshot).
// - `[atlas] resolved local|planner|not_understood|ambiguous`: once per utterance that reached a
//   decision, no text.
// ---------------------------------------------------------------------------

/// The lines of `atlas.log` without their wall-clock stamp.
fn log_lines(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("atlas.log"))
        .unwrap_or_default()
        .lines()
        .map(|l| l.split_once(' ').map_or(l, |(_, rest)| rest).to_string())
        .collect()
}

#[test]
fn every_perform_leaves_an_act_line_with_the_action_kind_the_disposition_and_the_reason() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let a = planner_press(&mut s, "Reply", pe);
    s.deliver(a, Delivery::Sent, VerifyOutcome::NoEvidence);
    let b = planner_press(&mut s, "Reply", pe);
    s.deliver(b, Delivery::Sent, VerifyOutcome::Verified);
    let c = planner_type(&mut s, "SECRETTYPED", pe);
    s.deliver(c, Delivery::Sent, VerifyOutcome::Verified);
    let d = planner_press(&mut s, "Get Mail", pe);
    s.deliver(
        d,
        Delivery::Refused(RefuseReason::Covered),
        VerifyOutcome::NoEvidence,
    );

    let lines = log_lines(logdir.path());
    for want in [
        format!("[atlas-act] task {} Press -> delivered_unverified", pe.0),
        format!("[atlas-act] task {} Press -> delivered_verified", pe.0),
        format!("[atlas-act] task {} TypeText -> delivered_verified", pe.0),
        format!(
            "[atlas-act] task {} Press -> not_delivered (refused_covered)",
            pe.0
        ),
    ] {
        assert!(lines.contains(&want), "{want}\nin {lines:#?}");
    }
    let all = lines.join("\n");
    assert!(!all.contains("SECRETTYPED"), "typed text leaked: {all}");
    assert!(!all.contains("Get Mail"), "a label leaked: {all}");
}

#[test]
fn a_command_that_is_not_the_planners_leaves_the_same_line() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    let epoch = s.epoch.current();
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let want = format!("[atlas-act] task {} Press -> delivered_verified", epoch.0);
    let lines = log_lines(logdir.path());
    assert!(lines.contains(&want), "{want}\nin {lines:#?}");
}

#[test]
fn a_late_delivery_of_a_voided_perform_says_interrupted() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    let epoch = s.epoch.current();
    s.step(final_text(9, 4, "click Get Mail"));
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let want = format!(
        "[atlas-act] task {} Press -> delivered_verified (interrupted)",
        epoch.0
    );
    let lines = log_lines(logdir.path());
    assert!(lines.contains(&want), "{want}\nin {lines:#?}");
}

#[test]
fn the_time_from_the_final_to_the_planner_start_is_logged() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    // No usable snapshot when the final comes: it waits for one.
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.advance(300);
    let fx = s.step(final_text(1, 2, "click banana"));
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    s.advance(137);
    let fx = s.snap();
    assert_eq!(planner_starts(&fx).len(), 1, "{fx:?}");
    let lines = log_lines(logdir.path());
    assert!(
        lines.contains(&"[atlas] final→planner 137ms".to_string()),
        "{lines:#?}"
    );

    // A prefetched snapshot: the planner starts within the final's own step.
    let mut s = Sim::new();
    s.step(speech_start(2));
    s.snap();
    s.advance(400);
    let fx = s.step(final_text(2, 2, "click kiwi"));
    assert_eq!(planner_starts(&fx).len(), 1, "{fx:?}");
    let lines = log_lines(logdir.path());
    assert!(
        lines.contains(&"[atlas] final→planner 0ms".to_string()),
        "{lines:#?}"
    );
}

#[test]
fn the_resolver_outcome_of_each_utterance_is_logged_without_its_text() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    // local
    let mut s = Sim::new();
    s.text("click Reply");
    s.snap();
    // planner (the table has no such element: free speech for the planner)
    let mut s = Sim::new();
    s.text("click SECRETBANANA");
    s.snap();
    // ambiguous
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[
        ("AXButton", "Reply"),
        ("AXButton", "Reply"),
        ("AXButton", "Send"),
    ]);
    s.text("click Reply");
    s.snap();
    // not understood (one word that is nothing)
    let mut s = Sim::new();
    s.text("Clip");
    s.snap();

    let lines = log_lines(logdir.path());
    for outcome in ["local", "planner", "ambiguous", "not_understood"] {
        let want = format!("[atlas] resolved {outcome}");
        assert!(lines.contains(&want), "{want}\nin {lines:#?}");
    }
    let all = lines.join("\n");
    assert!(!all.contains("SECRETBANANA"), "the utterance leaked: {all}");
}

// ---------------------------------------------------------------------------
// What a click at a place hits, and keys that go to another app.
// `click @N` on an element with no `press` is clicked at its frame centre, so the thing that
//     gets clicked is whatever is at that point, not the element `vet` classified. `vet` now judges a
//     `Press` that will fall back to a click by BOTH: the target and the element at its centre (the
//     stricter risk decides), as it already does for a drag's two ends.
// A planner `key cmd+space` is never performed (it types into the app in front and the keys that
//     follow go there too): the line fails with a note that says `use spotlight "name"`.
// Nit: the snapshot refresh near the end of speech belongs to THIS utterance's speech start and
//     happens at most 3 times per utterance.
// ---------------------------------------------------------------------------

/// Mail with a framed group "Row" (no `press`, centre at (100, 50)) and a button titled `over` drawn over
/// that centre; `over_frame` is the button's frame. Returns the group's id.
fn group_with_button_over_its_centre(
    over: &str,
    over_frame: (f64, f64, f64, f64),
) -> (Sim, NodeId) {
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[("AXGroup", "Row"), ("AXButton", over)]);
    let row = s.desk.id_of("Row");
    let button = s.desk.id_of(over);
    s.desk.nodes[row.0 as usize].frame = Some(Rect {
        x: 0.0,
        y: 0.0,
        w: 200.0,
        h: 100.0,
    });
    let (x, y, w, h) = over_frame;
    s.desk.nodes[button.0 as usize].frame = Some(Rect { x, y, w, h });
    (s, row)
}

#[test]
fn a_press_on_a_group_whose_centre_holds_a_delete_button_asks_with_the_delete_lexicon() {
    let (mut s, row) = group_with_button_over_its_centre("Delete", (80.0, 40.0, 40.0, 20.0));
    let fx = pointer_fx(&mut s, ra(Action::Press, Some(row)));
    assert!(!has_perform(&fx), "the click would land on Delete: {fx:?}");
    let a = asks(&fx);
    assert_eq!(a.len(), 1, "{fx:?}");
    assert_eq!(
        (a[0].reason.as_str(), a[0].detail.as_deref()),
        ("lexicon", Some("delete"))
    );
}

#[test]
fn the_same_goes_for_send_and_an_approval_performs_the_press_once() {
    let (mut s, row) = group_with_button_over_its_centre("Send", (80.0, 40.0, 40.0, 20.0));
    let fx = pointer_fx(&mut s, ra(Action::Press, Some(row)));
    assert!(!has_perform(&fx), "{fx:?}");
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    assert_eq!(asks(&fx)[0].detail.as_deref(), Some("send"));
    let id = asks(&fx)[0].id.clone();
    let fx = s.confirm(&id, ConfirmAnswer::Once);
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert!(matches!(p[0].action.action, Action::Press));
}

#[test]
fn a_group_with_a_safe_button_at_its_centre_or_a_delete_elsewhere_is_pressed_without_asking() {
    // Control: a safe element at the centre.
    let (mut s, row) = group_with_button_over_its_centre("Reply", (80.0, 40.0, 40.0, 20.0));
    let fx = pointer_fx(&mut s, ra(Action::Press, Some(row)));
    assert!(asks(&fx).is_empty(), "{fx:?}");
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
    // Control: Delete exists but is nowhere near the centre.
    let (mut s, row) = group_with_button_over_its_centre("Delete", (150.0, 70.0, 40.0, 20.0));
    let fx = pointer_fx(&mut s, ra(Action::Press, Some(row)));
    assert!(asks(&fx).is_empty(), "{fx:?}");
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

fn space_with_cmd() -> KeyCombo {
    KeyCombo {
        key: "space".into(),
        cmd: true,
        ..Default::default()
    }
}

/// One planner `key` line through snapshot and vetting: everything the runtime answered.
fn planner_key_fx(s: &mut Sim, k: KeyCombo, pe: Epoch) -> Vec<Effect> {
    let view = s.desk.snapshot(s.now);
    let mut fx = s.action_in(&view, ra(Action::Key(k), None), pe);
    if !snapshot_requests(&fx).is_empty() {
        fx.extend(s.snap());
    }
    fx
}

#[test]
fn a_planner_cmd_space_is_not_performed_and_the_next_turn_is_told_to_use_spotlight() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let fx = planner_key_fx(&mut s, space_with_cmd(), pe);
    assert!(!has_perform(&fx), "cmd+space must not be performed: {fx:?}");
    let r = receipts(&fx);
    assert_eq!(r.len(), 1, "{fx:?}");
    assert_eq!(r[0].disposition, UiDisposition::NotDelivered, "{fx:?}");

    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    let notes = planner_starts(&fx)[0].turn.last_turn.clone();
    assert!(
        notes.iter().any(|n| n.contains("spotlight \"")),
        "the planner must hear `use spotlight \"name\"`: {notes:?}"
    );
}

#[test]
fn the_refusal_halts_the_turn_like_any_failed_line() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    planner_key_fx(&mut s, space_with_cmd(), pe);
    // The line after it was already on its way: dropped.
    let view = s.desk.snapshot(s.now);
    let reply = s.desk.id_of("Reply");
    let fx = s.action_in(&view, ra(Action::Press, Some(reply)), pe);
    assert!(!has_perform(&fx), "{fx:?}");
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    let notes = planner_starts(&fx)[0].turn.last_turn.clone();
    assert!(
        notes.iter().any(|n| n.contains("skipped")),
        "the later line was skipped, and the planner hears it: {notes:?}"
    );
}

#[test]
fn other_planner_keys_are_still_performed() {
    // Guard: only the Spotlight shortcut is refused.
    for k in [
        combo("space", false),
        combo("tab", true),
        combo("return", false),
    ] {
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let fx = planner_key_fx(&mut s, k.clone(), pe);
        assert_eq!(performs(&fx).len(), 1, "{k:?}: {fx:?}");
    }
}

// ---- Nit: the refresh belongs to this utterance and is capped

#[test]
fn a_partial_of_an_utterance_whose_speech_start_was_never_seen_refreshes_nothing() {
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.snap(); // taken at 1000, old by the time session 2 speaks
    s.advance(1_500);
    let fx = s.step(partial(2, 1, "click ", "Rep"));
    assert!(
        snapshot_requests(&fx).is_empty(),
        "no SpeechStart for session 2: {fx:?}"
    );
    // Control: the session that did start still refreshes.
    let fx = s.step(partial(1, 2, "click ", "Rep"));
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_late_partial_after_the_final_of_its_utterance_refreshes_nothing() {
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.snap();
    // One word that is nothing: the final is not understood and the runtime is idle again.
    s.step(final_text(1, 2, "Clip"));
    s.advance(3_000);
    let fx = s.step(partial(1, 3, "click ", "Rep"));
    assert!(
        snapshot_requests(&fx).is_empty(),
        "the utterance is over: {fx:?}"
    );
}

#[test]
fn at_most_three_refreshes_per_utterance_and_a_new_utterance_starts_over() {
    let mut s = Sim::new();
    s.step(speech_start(1));
    s.snap();
    let mut asked = 0;
    for seq in 1..=5 {
        s.advance(1_500);
        let fx = s.step(partial(1, seq, "click ", "Rep"));
        if !snapshot_requests(&fx).is_empty() {
            asked += 1;
            s.snap();
        }
    }
    assert_eq!(asked, 3, "five old-snapshot partials, three refreshes");
    // The next utterance has its own allowance.
    s.step(final_text(1, 9, "Clip"));
    s.step(speech_start(2));
    s.snap();
    s.advance(1_500);
    let fx = s.step(partial(2, 1, "click ", "Rep"));
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
}

// ---- A Spotlight act that lost the keyboard mid-text halts the turn

/// One planner `spotlight "<q>"` line through snapshot and vetting; returns the Perform's id.
fn planner_spotlight(s: &mut Sim, q: &str, pe: Epoch) -> u64 {
    let view = s.desk.snapshot(s.now);
    let mut fx = s.action_in(&view, ra(Action::Spotlight(q.into()), None), pe);
    if !snapshot_requests(&fx).is_empty() {
        fx.extend(s.snap());
    }
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "the spotlight line is performed: {fx:?}");
    p[0].id
}

#[test]
fn a_spotlight_that_lost_the_keyboard_halts_the_rest_of_the_turn() {
    // `SentUncertain` from a Spotlight act: part of the query sits in whatever has the keyboard now. The
    // planner's next lines (`type "ls"`, `key return`) must not land there: the turn stops, like after an
    // uncertain `type`. The receipt alone cannot tell this from a blind `Sent` (both are delivered_unverified
    // and not retry-safe), so the halt rests on the delivery itself.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_spotlight(&mut s, "Terminal", pe);
    let fx = s.deliver(id, Delivery::SentUncertain, VerifyOutcome::NoEvidence);
    let r = receipts(&fx);
    assert_eq!(r.len(), 1, "{fx:?}");
    assert_eq!(
        r[0].disposition,
        UiDisposition::DeliveredUnverified,
        "{fx:?}"
    );

    // `type "ls"` and `key return` were already on their way: dropped, not performed.
    let view = s.desk.snapshot(s.now);
    let body = s.desk.id_of("Body");
    let fx = s.action_in(&view, ra(Action::TypeText("ls".into()), Some(body)), pe);
    assert!(!has_perform(&fx), "`type ls` must not be performed: {fx:?}");
    assert!(fx.is_empty(), "dropped without a trace: {fx:?}");
    let fx = s.action_in(&view, ra(Action::Key(combo("return", false)), None), pe);
    assert!(
        !has_perform(&fx),
        "`key return` must not be performed: {fx:?}"
    );
    assert!(fx.is_empty(), "dropped without a trace: {fx:?}");

    // The next turn hears about the Spotlight line and that the rest was skipped, and may act again.
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    let notes = planner_starts(&fx)[0].turn.last_turn.clone();
    assert!(
        notes
            .iter()
            .any(|n| n.contains("Terminal") && n.contains("delivered_unverified")),
        "{notes:?}"
    );
    assert!(notes.iter().any(|n| n.contains("skipped")), "{notes:?}");
    planner_press(&mut s, "Reply", pe);
}

#[test]
fn a_spotlight_that_went_through_does_not_halt_the_turn() {
    // Guard: only the uncertain delivery halts. A verified launch, and a full delivery with nothing to see
    // (`Sent`, no evidence: Spotlight kept the keyboard to the end), let the planner's next lines run.
    for v in [VerifyOutcome::Verified, VerifyOutcome::NoEvidence] {
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let id = planner_spotlight(&mut s, "Terminal", pe);
        s.deliver(id, Delivery::Sent, v);
        planner_type(&mut s, "ls", pe);
    }
}

// =====================================================================================================
// Memory, follow-ups and answers by keyboard. What the tests rely on (runtime.rs unless noted):
// - `TurnInfo::memory: Vec<String>`: the session memory lines (oldest first), set on EVERY `StartPlanner`
//   (turn 0 and the replans). The runtime owns the memory; the port only renders it.
// - `Input::PlannerEnded { epoch, end: PlannerEnd }`, `PlannerEnd::{Answered(Option<String>), Failed(String),
//   Asked(String), Ignored}`: how a task the planner ended on its own ended (sent by the port right
//   before its `PlannerDone`). Ignored only when `epoch` is the active planner's.
// - `TaskOutcome`, `memory_line`, `SessionMemory`, `MEMORY_MAX`, `MEMORY_TTL_MS`, `MEMORY_LINE_MAX`.
// - `resolver::{FollowUp, parse_follow_up}`; `TakeoverCell::{set_confirm_generation, confirm_generation,
//   post_confirm_answer(gen, answer), take_confirm_answer() -> Option<(gen, answer)>}` (see
//   replaced the bool `confirm_pending` and the generation-less answer; see `takeover_tests.rs`).
// =====================================================================================================

/// A typed command; when the runtime asks for a snapshot first, answer it. Every effect.
fn settle_text(s: &mut Sim, t: &str) -> Vec<Effect> {
    let mut fx = s.text(t);
    if !has_perform(&fx) && !snapshot_requests(&fx).is_empty() {
        fx.extend(s.snap());
    }
    fx
}

/// The same, spoken (speech start, then the final).
fn settle_voice(s: &mut Sim, session: u64, t: &str) -> Vec<Effect> {
    let mut fx = s.step(speech_start(session));
    fx.extend(s.step(final_text(session, 1, t)));
    if !has_perform(&fx) && !snapshot_requests(&fx).is_empty() {
        fx.extend(s.snap());
    }
    fx
}

fn esc_esc(s: &mut Sim) {
    s.user(key_down(ESC_KEYCODE));
    s.advance(100);
    s.user(key_down(ESC_KEYCODE));
    s.advance(10);
}

fn first_idx<F: Fn(&UiState) -> bool>(fx: &[Effect], f: F) -> Option<usize> {
    states(fx).iter().position(f)
}

// ---- Esc-Esc is not a dead end -------------------------------------------------------------

#[test]
fn a_typed_or_spoken_command_after_esc_esc_re_arms_first_and_is_then_handled_normally() {
    for spoken in [false, true] {
        let mut s = Sim::new();
        esc_esc(&mut s);
        assert!(s.kill.load(Ordering::SeqCst) && s.cell.killed());
        let fx = if spoken {
            let mut fx = s.step(speech_start(1));
            fx.extend(s.step(final_text(1, 1, "click Reply")));
            fx
        } else {
            s.text("click Reply")
        };
        assert!(
            !s.kill.load(Ordering::SeqCst) && !s.cell.killed(),
            "spoken={spoken}: Reset was applied: {fx:?}"
        );
        // Idle (the reset) comes before the turn's own Thinking.
        let idle = first_idx(&fx, |u| *u == UiState::Idle);
        let thinking = states(&fx).iter().rposition(|u| *u == UiState::Thinking);
        assert!(
            idle.is_some() && thinking.is_some() && idle < thinking,
            "spoken={spoken}: {:?}",
            states(&fx)
        );
        assert_eq!(snapshot_requests(&fx).len(), 1, "spoken={spoken}: {fx:?}");
        let fx = s.snap();
        assert_eq!(performs(&fx).len(), 1, "spoken={spoken}: {fx:?}");
        assert_eq!(performs(&fx)[0].action.action, Action::Press);
    }
}

#[test]
fn open_notes_after_esc_esc_just_works() {
    let mut s = Sim::bare(AppPolicy::default());
    esc_esc(&mut s);
    let fx = s.text("open Notes");
    assert!(
        performs(&fx)
            .iter()
            .any(|p| matches!(&p.action.action, Action::OpenApp(n) if n == "Notes")),
        "{fx:?}"
    );
}

#[test]
fn a_shared_kill_flag_raised_from_outside_is_re_armed_by_a_command_too() {
    let mut s = Sim::new();
    s.kill.store(true, Ordering::SeqCst);
    s.step(Input::Tick);
    assert!(s.kill.load(Ordering::SeqCst));
    let fx = s.text("click Reply");
    assert!(!s.kill.load(Ordering::SeqCst), "{fx:?}");
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
}

#[test]
fn saying_only_the_name_while_killed_revives_and_says_im_back() {
    for (spoken, name) in [
        (true, "Atlas."),
        (true, "hey Atlas,"),
        (true, "okay atlas"),
        (false, "Atlas"),
    ] {
        let mut s = Sim::new();
        esc_esc(&mut s);
        let fx = if spoken {
            say(&mut s, 1, name)
        } else {
            s.text(name)
        };
        assert_eq!(
            says(&fx),
            vec![("I'm back.".to_string(), SayKind::Say)],
            "{name:?}: {fx:?}"
        );
        assert!(
            !s.kill.load(Ordering::SeqCst) && !s.cell.killed(),
            "{name:?}"
        );
        assert_eq!(last_state(&fx), Some(UiState::Idle), "{name:?}: {fx:?}");
        assert!(snapshot_requests(&fx).is_empty(), "{name:?}: {fx:?}");
        assert!(
            planner_starts(&fx).is_empty() && !has_perform(&fx),
            "{name:?}"
        );
        assert!(not_understood(&fx).is_empty(), "{name:?}: {fx:?}");
        // And it works again.
        s.advance(10);
        assert!(s.run_to_perform("click Reply") >= 1, "{name:?}");
    }
}

#[test]
fn the_name_alone_when_not_killed_still_says_nothing() {
    let mut s = Sim::new();
    for heard in ["Atlas.", "Hey Atlas,"] {
        let fx = say(&mut s, 1, heard);
        assert!(says(&fx).is_empty(), "{heard:?}: {fx:?}");
    }
    assert!(says(&s.text("Atlas")).is_empty());
}

#[test]
fn what_is_no_command_does_not_re_arm() {
    // Noise, a stop, a yes or no: nothing to start, so a killed Atlas stays killed (and silent).
    for (spoken, said) in [
        (true, "uh"),
        (true, "hmm"),
        (true, "stop"),
        (true, "yes"),
        (true, "no"),
        (false, "stop"),
        (false, "yes"),
        (false, "no"),
        (false, "   "),
    ] {
        let mut s = Sim::new();
        esc_esc(&mut s);
        let fx = if spoken {
            say(&mut s, 1, said)
        } else {
            s.text(said)
        };
        assert!(
            s.kill.load(Ordering::SeqCst) && s.cell.killed(),
            "{said:?} spoken={spoken}: {fx:?}"
        );
        assert!(says(&fx).is_empty(), "{said:?}: {fx:?}");
        assert_no_actions(&fx);
        assert!(!states(&fx).contains(&UiState::Idle), "{said:?}: {fx:?}");
    }
    // A speech start alone does not either.
    let mut s = Sim::new();
    esc_esc(&mut s);
    assert_no_actions(&s.step(speech_start(1)));
    assert!(s.kill.load(Ordering::SeqCst));
}

#[test]
fn a_re_arm_does_not_bring_back_what_the_kill_cancelled() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    esc_esc(&mut s);
    let fx = s.text("click Reply");
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::AskConfirm(_))),
        "{fx:?}"
    );
    assert!(!s.rt.is_pending(&req.id, s.now));
    assert!(s.confirm(&req.id, ConfirmAnswer::Once).is_empty());
}

// ---- "I stopped because you took over"; "continue" ------------------------------------------

const TOOK_OVER: &str = "I stopped because you took over. Say \"continue\" to carry on.";
const CONTINUE_NOTE: &str = "the user interrupted this task by using the Mac; look at the screen and continue from where it is";
const PLANNER_MSG: &str = "open Notes and then type hi";

/// A planner task that has already acted (pressed Reply, verified), then the user grabs the mouse.
/// Returns the effects of the takeover and the epoch of the task.
fn acted_then_taken_over(s: &mut Sim) -> (Vec<Effect>, Epoch) {
    let pe = planner_task(s);
    let id = planner_press(s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(50);
    (s.user(key_down(0)), pe)
}

/// The user lets go: the tap resumes after 1.5 s of quiet.
fn user_lets_go(s: &mut Sim) -> Vec<Effect> {
    s.advance(1_600);
    s.tap_tick()
}

#[test]
fn a_takeover_that_ends_a_task_that_already_acted_says_so_and_how_to_go_on() {
    let mut s = Sim::new();
    let (fx, _pe) = acted_then_taken_over(&mut s);
    assert!(has_cancel_planner(&fx), "{fx:?}");
    assert_eq!(
        says(&fx),
        vec![(TOOK_OVER.to_string(), SayKind::Say)],
        "{fx:?}"
    );
    assert_eq!(last_state(&fx), Some(UiState::Paused));
}

#[test]
fn a_takeover_while_the_task_has_not_acted_yet_stays_silent_and_the_task_restarts() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let fx = s.user(key_down(0));
    assert!(
        says(&fx).is_empty(),
        "nothing was done, nothing to continue: {fx:?}"
    );
    let fx = user_lets_go(&mut s);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    let fx = s.snap();
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    assert_eq!(starts[0].msg, PLANNER_MSG);
    let _ = pe;
}

#[test]
fn secure_input_blindness_is_not_the_user_taking_over() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let fx = s.blind(true);
    assert!(says(&fx).iter().all(|(t, _)| t != TOOK_OVER), "{fx:?}");
}

#[test]
fn continue_starts_the_interrupted_request_again_with_a_note() {
    for said in [
        "continue",
        "Continue.",
        "carry on",
        "go on",
        "keep going",
        "Atlas, continue",
    ] {
        let mut s = Sim::new();
        let (_, pe) = acted_then_taken_over(&mut s);
        user_lets_go(&mut s);
        let fx = settle_text(&mut s, said);
        let starts = planner_starts(&fx);
        assert_eq!(starts.len(), 1, "{said:?}: {fx:?}");
        let r = starts[0];
        assert_eq!(r.msg, PLANNER_MSG, "{said:?}");
        assert_eq!(r.turn.index, 0, "{said:?}: a new task, not a replan");
        assert!(
            r.turn.last_turn.iter().any(|l| l == CONTINUE_NOTE),
            "{said:?}: {:?}",
            r.turn.last_turn
        );
        assert_eq!(r.epoch, s.epoch.current(), "{said:?}");
        assert_ne!(r.epoch, pe, "{said:?}: the old epoch is void");
        assert!(
            r.turn
                .memory
                .iter()
                .any(|l| l.contains(PLANNER_MSG) && l.ends_with("(interrupted)")),
            "{said:?}: {:?}",
            r.turn.memory
        );
        assert!(
            says(&fx).iter().all(|(t, _)| !t.contains("Sorry")),
            "{said:?}"
        );
    }
}

#[test]
fn continue_works_spoken_too() {
    let mut s = Sim::new();
    acted_then_taken_over(&mut s);
    user_lets_go(&mut s);
    let fx = settle_voice(&mut s, 5, "keep going");
    assert_eq!(planner_starts(&fx).len(), 1, "{fx:?}");
    assert_eq!(planner_starts(&fx)[0].msg, PLANNER_MSG);
}

#[test]
fn an_interrupted_task_is_remembered_for_ten_minutes() {
    // Alive just inside the TTL ...
    let mut s = Sim::new();
    acted_then_taken_over(&mut s);
    let t0 = s.now;
    s.advance(10 * 60_000 - 5_000);
    s.tap_tick();
    assert!(s.now - t0 < 10 * 60_000);
    let fx = settle_text(&mut s, "continue");
    assert_eq!(
        planner_starts(&fx).first().map(|r| r.msg.as_str()),
        Some(PLANNER_MSG),
        "{fx:?}"
    );

    // ... and gone just after it: "continue" is then an ordinary follow-up word, never the old request.
    let mut s = Sim::new();
    acted_then_taken_over(&mut s);
    let t0 = s.now;
    s.advance(10 * 60_000 + 1_000);
    s.tap_tick();
    assert!(s.now - t0 > 10 * 60_000);
    let fx = settle_text(&mut s, "continue");
    for r in planner_starts(&fx) {
        assert_ne!(r.msg, PLANNER_MSG, "{fx:?}");
        assert!(
            !r.turn.last_turn.iter().any(|l| l == CONTINUE_NOTE),
            "{fx:?}"
        );
    }
}

#[test]
fn a_second_continue_does_not_start_the_old_request_again() {
    let mut s = Sim::new();
    acted_then_taken_over(&mut s);
    user_lets_go(&mut s);
    settle_text(&mut s, "continue");
    s.planner_done();
    s.advance(100);
    let fx = settle_text(&mut s, "continue");
    for r in planner_starts(&fx) {
        assert!(
            !r.turn.last_turn.iter().any(|l| l == CONTINUE_NOTE),
            "{fx:?}"
        );
    }
}

#[test]
fn the_newest_interrupted_task_is_the_one_continued() {
    let mut s = Sim::new();
    acted_then_taken_over(&mut s);
    user_lets_go(&mut s);
    s.advance(100);
    settle_text(&mut s, "write a mail to Anna and then send it");
    let pe2 = s.planner.started.last().unwrap().epoch;
    let id = planner_press(&mut s, "Reply", pe2);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(50);
    s.user(key_down(0));
    user_lets_go(&mut s);
    let fx = settle_text(&mut s, "continue");
    assert_eq!(
        planner_starts(&fx).first().map(|r| r.msg.as_str()),
        Some("write a mail to Anna and then send it"),
        "{fx:?}"
    );
}

// ---- A refusal of a LOCAL action is said in plain words --------------------------------

fn error(text: &str) -> Vec<(String, SayKind)> {
    vec![(text.to_string(), SayKind::Error)]
}

const NO_TARGET: &str = "I'm not sure which app to use. Click the one you want, then ask again.";
const NO_PERMISSION: &str = "I need Accessibility access. Open System Settings to turn it on.";
const STALE: &str = "The screen changed before I could click. Say it again.";
const DENIED_APP: &str = "You've told me not to touch that app.";
const PASSWORD: &str = "That's a password field, so I won't type there.";
const NO_YES: &str = "I didn't hear a yes, so I didn't do it.";
const COVERED: &str = "Something is covering that spot. Bring the app to the front and try again.";

#[test]
fn local_refusals_are_said_in_plain_words_as_errors() {
    // no_target_app
    let mut s = Sim::bare(AppPolicy::default());
    let fx = s.text("click Reply");
    one_not_delivered(&fx, "no_target_app");
    assert_eq!(says(&fx), error(NO_TARGET), "{fx:?}");

    // no_permission
    let mut s = Sim::new();
    let fx = s.text("click Reply");
    let req = the_req(&fx);
    let fx = s.step(Input::Snapshot {
        req,
        result: Err(SnapshotError::NoPermission),
    });
    one_not_delivered(&fx, "no_permission");
    assert_eq!(says(&fx), error(NO_PERMISSION), "{fx:?}");
    assert_eq!(last_state(&fx), Some(UiState::NeedsPermission));

    // stale_target (an already-resolved action of no planner: a desk tool)
    let mut s = Sim::new();
    s.do_action(ra(Action::Press, Some(NodeId(999))));
    let fx = s.snap();
    one_not_delivered(&fx, "stale_target");
    assert_eq!(says(&fx), error(STALE), "{fx:?}");

    // blocked_denied_app
    let mut p = AppPolicy::default();
    p.deny(MAIL_BUNDLE);
    let mut s = Sim::with_policy(p);
    let fx = s.text("click Reply");
    one_not_delivered(&fx, "blocked_denied_app");
    assert_eq!(says(&fx), error(DENIED_APP), "{fx:?}");

    // blocked_secure_field
    let mut s = Sim::new();
    s.desk.secure_focus = true;
    s.text("type hello");
    let fx = s.snap();
    one_not_delivered(&fx, "blocked_secure_field");
    assert_eq!(says(&fx), error(PASSWORD), "{fx:?}");
}

#[test]
fn a_refusal_at_the_executor_is_said_too() {
    for (refusal, copy) in [
        (RefuseReason::SecureField, PASSWORD),
        (RefuseReason::Covered, COVERED),
    ] {
        let mut s = Sim::new();
        let id = s.run_to_perform("click Reply");
        let fx = s.deliver(id, Delivery::Refused(refusal), VerifyOutcome::NoEvidence);
        assert_eq!(receipts(&fx).len(), 1, "{refusal:?}: {fx:?}");
        assert_eq!(says(&fx), error(copy), "{refusal:?}: {fx:?}");
    }
}

#[test]
fn a_confirmation_that_runs_out_says_it_once() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.advance(CONFIRM_TTL_MS + 1);
    let fx = s.step(Input::Tick);
    assert_eq!(closed(&fx), vec![(req.id.clone(), ConfirmOutcome::Expired)]);
    one_not_delivered(&fx, "confirm_timeout");
    assert_eq!(says(&fx), error(NO_YES), "{fx:?}");
}

#[test]
fn what_the_user_did_themselves_is_never_announced_as_an_error() {
    // denied
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let fx = s.confirm(&req.id, ConfirmAnswer::Deny);
    one_not_delivered(&fx, "denied");
    assert!(says(&fx).is_empty(), "{fx:?}");
    // cancelled (a stop with a sheet up)
    let mut s = Sim::new();
    s.run_to_ask("click Send");
    let fx = s.step(Input::Stop);
    one_not_delivered(&fx, "cancelled");
    assert!(says(&fx).is_empty(), "{fx:?}");
    // interrupted (the user grabbed the mouse while it clicked)
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.user(key_down(0));
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_interrupted(&fx, id);
    assert!(says(&fx).is_empty(), "{fx:?}");
}

#[test]
fn a_refusal_of_a_line_the_planner_sent_is_the_planners_to_handle_not_said() {
    // The planner reads the code in its next turn and replans; the user is not told about each.
    let mut s = Sim::new();
    planner_task(&mut s);
    s.do_action(ra(Action::Press, Some(NodeId(999))));
    let fx = s.snap();
    one_not_delivered(&fx, "stale_target");
    assert!(says(&fx).is_empty(), "{fx:?}");

    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    let fx = s.deliver(
        id,
        Delivery::Refused(RefuseReason::Covered),
        VerifyOutcome::NoEvidence,
    );
    assert!(says(&fx).is_empty(), "{fx:?}");
}

#[test]
fn didnt_catch_and_ambiguous_have_their_new_words_for_voice_too() {
    let mut s = Sim::new();
    let fx = settle_voice(&mut s, 1, "banana");
    assert_eq!(
        says(&fx),
        error("Sorry, I didn't get \"banana\". Try again, or tell me what to do.")
    );
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[("AXButton", "Reply"), ("AXButton", "Reply")]);
    let fx = settle_voice(&mut s, 1, "click Reply");
    assert_eq!(
        says(&fx),
        error("Which one? Say it with a number, like \"click the second Reply\".")
    );
}

// ---- One-word follow-ups never hit "Didn't catch that" -------------------------------------

#[test]
fn a_follow_up_with_nothing_in_the_session_says_there_is_nothing_to_repeat() {
    for said in ["again", "Again.", "repeat", "retry", "next"] {
        for spoken in [false, true] {
            let mut s = Sim::new();
            let fx = if spoken {
                settle_voice(&mut s, 1, said)
            } else {
                settle_text(&mut s, said)
            };
            assert_eq!(
                says(&fx),
                vec![("Nothing to repeat yet.".to_string(), SayKind::Say)],
                "{said:?} spoken={spoken}: {fx:?}"
            );
            assert!(
                planner_starts(&fx).is_empty() && !has_perform(&fx),
                "{said:?}"
            );
            assert!(not_understood(&fx).is_empty(), "{said:?}: {fx:?}");
            assert_eq!(last_state(&fx), Some(UiState::Idle), "{said:?}: {fx:?}");
        }
    }
}

#[test]
fn undo_with_nothing_in_the_session_is_still_the_local_shortcut() {
    let mut s = Sim::new();
    let fx = settle_text(&mut s, "undo");
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert!(
        matches!(&p[0].action.action, Action::Key(k) if k.key == "z" && k.cmd && !k.shift),
        "{:?}",
        p[0].action
    );
    assert!(says(&fx).is_empty(), "{fx:?}");
}

#[test]
fn a_misheard_word_is_no_task_so_it_leaves_nothing_to_repeat() {
    let mut s = Sim::new();
    settle_text(&mut s, "banana");
    s.advance(10);
    let fx = settle_text(&mut s, "again");
    assert_eq!(
        says(&fx),
        vec![("Nothing to repeat yet.".to_string(), SayKind::Say)],
        "{fx:?}"
    );
}

#[test]
fn with_something_in_the_session_a_follow_up_goes_to_the_planner_with_the_memory() {
    for said in ["again", "repeat", "retry", "next", "undo", "Again."] {
        for spoken in [false, true] {
            let mut s = Sim::new();
            let id = s.run_to_perform("click Reply");
            s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
            s.advance(10);
            let fx = if spoken {
                settle_voice(&mut s, 1, said)
            } else {
                settle_text(&mut s, said)
            };
            let starts = planner_starts(&fx);
            assert_eq!(starts.len(), 1, "{said:?} spoken={spoken}: {fx:?}");
            assert_eq!(starts[0].msg, said, "the words go verbatim");
            assert_eq!(starts[0].turn.index, 0);
            assert!(
                starts[0]
                    .turn
                    .memory
                    .iter()
                    .any(|l| l.contains("click Reply") && l.contains("Reply")),
                "{said:?}: {:?}",
                starts[0].turn.memory
            );
            assert!(!has_perform(&fx), "{said:?}: {fx:?}");
            assert!(not_understood(&fx).is_empty(), "{said:?}: {fx:?}");
        }
    }
}

#[test]
fn yes_please_with_nothing_to_confirm_is_not_a_misunderstanding() {
    let mut s = Sim::new();
    let fx = settle_text(&mut s, "yes please");
    assert!(says(&fx).is_empty(), "{fx:?}");
    assert!(not_understood(&fx).is_empty(), "{fx:?}");
    assert!(
        planner_starts(&fx).is_empty() && !has_perform(&fx),
        "{fx:?}"
    );
    let fx = settle_voice(&mut s, 2, "yes please");
    assert!(
        says(&fx).is_empty() && not_understood(&fx).is_empty(),
        "{fx:?}"
    );
}

#[test]
fn continue_with_nothing_to_continue_and_no_memory_is_not_a_misunderstanding() {
    let mut s = Sim::new();
    let fx = settle_text(&mut s, "continue");
    assert!(not_understood(&fx).is_empty(), "{fx:?}");
    assert!(
        says(&fx).iter().all(|(t, _)| !t.contains("Sorry")),
        "{fx:?}"
    );
    assert!(
        planner_starts(&fx).is_empty() && !has_perform(&fx),
        "{fx:?}"
    );
}

#[test]
fn a_bare_installed_app_name_opens_the_app_locally() {
    for (said, name) in [
        ("Safari", "Safari"),
        ("Notes.", "Notes"),
        ("safari", "safari"),
    ] {
        let mut s = Sim::new();
        s.rt.set_app_probe(Box::new(|n: &str| {
            n.eq_ignore_ascii_case("Safari") || n.eq_ignore_ascii_case("Notes")
        }));
        let fx = settle_text(&mut s, said);
        let p = performs(&fx);
        assert_eq!(p.len(), 1, "{said:?}: {fx:?}");
        assert_eq!(
            p[0].action.action,
            Action::OpenApp(name.to_string()),
            "{said:?}"
        );
        assert!(planner_starts(&fx).is_empty(), "{said:?}: {fx:?}");
        assert!(says(&fx).is_empty(), "{said:?}: {fx:?}");
    }
}

#[test]
fn a_bare_name_that_is_no_installed_app_is_still_a_mishearing() {
    let mut s = Sim::new();
    s.rt.set_app_probe(Box::new(|n: &str| n.eq_ignore_ascii_case("Safari")));
    let fx = settle_text(&mut s, "Banana");
    assert!(
        !has_perform(&fx) && planner_starts(&fx).is_empty(),
        "{fx:?}"
    );
    assert_eq!(
        says(&fx),
        error("Sorry, I didn't get \"Banana\". Try again, or tell me what to do.")
    );
}

#[test]
fn a_bare_app_name_needs_no_target_app() {
    let mut s = Sim::bare(AppPolicy::default());
    s.rt.set_app_probe(Box::new(|n: &str| n == "Notes"));
    let fx = s.text("Notes");
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::OpenApp("Notes".into()));
    assert_eq!(p[0].snap, SnapshotId(0));
}

#[test]
fn a_word_that_names_an_on_screen_button_is_still_that_button() {
    let mut s = Sim::new();
    s.rt.set_app_probe(Box::new(|n: &str| n.eq_ignore_ascii_case("Reply")));
    let fx = settle_text(&mut s, "Reply");
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::Press, "{fx:?}");
}

// ---- The confirm keyboard fallback, runtime side --------------------------------------------

// `confirm_pending() -> bool` is now `confirm_generation() -> Option<u64>`: Some while a
// confirmation is up, None otherwise, and a NEW (larger) value for every confirmation that becomes the first.
#[test]
fn the_runtime_tells_the_tap_while_a_confirmation_is_up() {
    let mut s = Sim::new();
    assert_eq!(s.cell.confirm_generation(), None);
    let req = s.run_to_ask("click Send");
    assert!(s.cell.confirm_generation().is_some());
    s.confirm(&req.id, ConfirmAnswer::Deny);
    assert_eq!(s.cell.confirm_generation(), None, "answered");

    let mut s = Sim::new();
    s.run_to_ask("click Send");
    s.advance(CONFIRM_TTL_MS + 1);
    s.step(Input::Tick);
    assert_eq!(s.cell.confirm_generation(), None, "expired");

    let mut s = Sim::new();
    s.run_to_ask("click Send");
    s.step(Input::Stop);
    assert_eq!(s.cell.confirm_generation(), None, "stopped");

    let mut s = Sim::new();
    s.run_to_ask("click Send");
    esc_esc(&mut s);
    assert_eq!(s.cell.confirm_generation(), None, "killed");

    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    say_and_settle(
        &mut s,
        &[Input::Confirm {
            req: req.id,
            answer: ConfirmAnswer::Once,
        }],
    );
    assert_eq!(s.cell.confirm_generation(), None, "approved");
}

/// The generation the runtime currently publishes; the test fails when there is none.
fn gen_up(s: &Sim) -> u64 {
    s.cell
        .confirm_generation()
        .expect("a confirmation is up, so a generation is published")
}

#[test]
fn every_new_confirmation_gets_a_new_larger_generation() {
    let mut s = Sim::new();
    let first = s.run_to_ask("click Send");
    let g1 = gen_up(&s);
    s.confirm(&first.id, ConfirmAnswer::Deny);
    s.advance(100);
    s.run_to_ask("click Send");
    let g2 = gen_up(&s);
    assert!(g2 > g1, "monotonic: {g1} then {g2}");
    // Same one asked again after it expired, too.
    s.advance(CONFIRM_TTL_MS + 1);
    s.step(Input::Tick);
    assert_eq!(s.cell.confirm_generation(), None);
    s.run_to_ask("click Send");
    assert!(gen_up(&s) > g2);
}

#[test]
fn the_generation_stays_while_the_same_confirmation_is_up_and_moves_when_another_becomes_first() {
    let mut s = Sim::new();
    s.run_to_ask("click Send");
    let g_a = gen_up(&s);
    s.advance(10);
    s.step(Input::Tick);
    s.step(Input::Frontmost(mail_app()));
    assert_eq!(
        s.cell.confirm_generation(),
        Some(g_a),
        "nothing changed, so the generation did not either"
    );
    // A second confirmation parks behind the first (a producer's action), 10 s later.
    s.advance(10_000);
    s.do_action(ra(Action::Key(combo("return", true)), None));
    let fx = s.snap();
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    // The first runs out while the second is still live: the second is now the first, so the keyboard
    // answer meant for the old one must not fit it.
    s.advance(CONFIRM_TTL_MS - 10_000 + 1);
    let fx = s.step(Input::Tick);
    assert_eq!(closed(&fx).len(), 1, "{fx:?}");
    let g_b = gen_up(&s);
    assert!(g_b > g_a, "{g_a} then {g_b}");
}

#[test]
fn a_key_approval_posted_by_the_tap_approves_the_pending_confirmation() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    // The answer carries the generation the tap read from the cell.
    s.cell.post_confirm_answer(gen_up(&s), ConfirmAnswer::Once);
    let fx = say_and_settle(&mut s, &[Input::Tick]);
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Approved)],
        "{fx:?}"
    );
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
    assert_eq!(s.cell.take_confirm_answer(), None, "consumed");
    assert_eq!(s.cell.confirm_generation(), None);
}

#[test]
fn a_key_denial_denies_it_and_nothing_is_said() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.cell.post_confirm_answer(gen_up(&s), ConfirmAnswer::Deny);
    let fx = s.step(Input::Tick);
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Denied)],
        "{fx:?}"
    );
    one_not_delivered(&fx, "denied");
    assert!(!has_perform(&fx));
    assert!(says(&fx).is_empty(), "{fx:?}");
}

#[test]
fn a_key_answer_for_an_older_confirmation_is_dropped_and_changes_nothing() {
    let mut s = Sim::new();
    let first = s.run_to_ask("click Send");
    let g1 = gen_up(&s);
    s.confirm(&first.id, ConfirmAnswer::Deny);
    s.advance(100);
    let second = s.run_to_ask("click Send");
    assert_ne!(gen_up(&s), g1);
    for answer in [ConfirmAnswer::Once, ConfirmAnswer::Deny] {
        // A key the user pressed for the first confirmation, delivered late.
        s.cell.post_confirm_answer(g1, answer);
        let fx = say_and_settle(&mut s, &[Input::Tick]);
        assert!(!has_perform(&fx), "{answer:?}: {fx:?}");
        assert!(closed(&fx).is_empty(), "{answer:?}: {fx:?}");
        assert!(
            s.rt.is_pending(&second.id, s.now),
            "{answer:?}: the second one is still waiting for a real answer"
        );
        assert_eq!(s.cell.take_confirm_answer(), None, "taken and dropped");
    }
    // The right generation still works.
    s.cell.post_confirm_answer(gen_up(&s), ConfirmAnswer::Once);
    let fx = say_and_settle(&mut s, &[Input::Tick]);
    assert_eq!(
        closed(&fx),
        vec![(second.id.clone(), ConfirmOutcome::Approved)],
        "{fx:?}"
    );
}

#[test]
fn a_key_meant_for_the_confirmation_that_just_ran_out_never_approves_the_next_one() {
    // A is up (generation g_a); B parks behind it; A's time runs out. The user pressed Return for A just
    // before. The runtime must not hand that Return to B, whether the expiry was already collected or is
    // collected in the very step that applies the key.
    for collected_first in [true, false] {
        let mut s = Sim::new();
        s.run_to_ask("click Send");
        let g_a = gen_up(&s);
        s.advance(10_000);
        s.do_action(ra(Action::Key(combo("return", true)), None));
        let fx = s.snap();
        let b = asks(&fx)[0].clone();
        s.advance(CONFIRM_TTL_MS - 10_000 + 1);
        if collected_first {
            s.step(Input::Tick);
        }
        s.cell.post_confirm_answer(g_a, ConfirmAnswer::Once);
        let fx = say_and_settle(&mut s, &[Input::Tick]);
        assert!(
            !has_perform(&fx),
            "collected_first={collected_first}: {fx:?}"
        );
        assert!(
            !closed(&fx)
                .iter()
                .any(|(id, o)| *id == b.id && *o == ConfirmOutcome::Approved),
            "collected_first={collected_first}: {fx:?}"
        );
        assert!(
            s.rt.is_pending(&b.id, s.now),
            "collected_first={collected_first}: B still waits for a real answer"
        );
    }
}

#[test]
fn a_key_answer_with_nothing_pending_is_dropped_and_never_approves_a_later_ask() {
    let mut s = Sim::new();
    s.cell.post_confirm_answer(1, ConfirmAnswer::Once);
    let fx = s.step(Input::Tick);
    assert_no_actions(&fx);
    assert_eq!(s.cell.take_confirm_answer(), None, "taken and dropped");
    s.advance(100);
    let req = s.run_to_ask("click Send");
    let fx = say_and_settle(&mut s, &[Input::Tick]);
    assert!(!has_perform(&fx), "{fx:?}");
    assert!(
        s.rt.is_pending(&req.id, s.now),
        "still waiting for a real answer"
    );
}

#[test]
fn a_key_approval_with_two_confirmations_live_approves_neither_and_a_denial_denies_both() {
    // Like a spoken "yes": with two live it would be a guess.
    let two = |s: &mut Sim| {
        let first = s.run_to_ask("click Send");
        s.do_action(ra(Action::Key(combo("return", true)), None));
        let fx = s.snap();
        let second = asks(&fx)[0].clone();
        (first, second)
    };
    let mut s = Sim::new();
    let (first, second) = two(&mut s);
    s.cell.post_confirm_answer(gen_up(&s), ConfirmAnswer::Once);
    let fx = say_and_settle(&mut s, &[Input::Tick]);
    assert!(!has_perform(&fx) && closed(&fx).is_empty(), "{fx:?}");
    assert!(s.rt.is_pending(&first.id, s.now) && s.rt.is_pending(&second.id, s.now));

    s.cell.post_confirm_answer(gen_up(&s), ConfirmAnswer::Deny);
    let fx = s.step(Input::Tick);
    assert_eq!(closed(&fx).len(), 2, "{fx:?}");
    assert!(closed(&fx)
        .iter()
        .all(|(_, o)| *o == ConfirmOutcome::Denied));
}

#[test]
fn a_killed_runtime_ignores_a_key_answer() {
    let mut s = Sim::new();
    s.run_to_ask("click Send");
    let g = gen_up(&s);
    esc_esc(&mut s);
    s.cell.post_confirm_answer(g, ConfirmAnswer::Once);
    let fx = s.step(Input::Tick);
    assert!(!has_perform(&fx), "{fx:?}");
    assert!(s.kill.load(Ordering::SeqCst));
}

/// The `[atlas]` lines of the log file the runtime wrote (without the time stamp).
fn atlas_log_lines(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("atlas.log"))
        .unwrap_or_default()
        .lines()
        .map(|l| l.split_once(' ').map_or(l, |(_, rest)| rest).to_string())
        .collect()
}

#[test]
fn a_key_answer_is_logged_by_the_runtime_with_codes_only() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    // Approved.
    let mut s = Sim::new();
    s.run_to_ask("click Send");
    s.cell.post_confirm_answer(gen_up(&s), ConfirmAnswer::Once);
    say_and_settle(&mut s, &[Input::Tick]);
    // Denied.
    let mut s = Sim::new();
    s.run_to_ask("click Send");
    s.cell.post_confirm_answer(gen_up(&s), ConfirmAnswer::Deny);
    s.step(Input::Tick);
    // Stale generation.
    let mut s = Sim::new();
    s.run_to_ask("click Send");
    s.cell
        .post_confirm_answer(gen_up(&s) + 100, ConfirmAnswer::Once);
    s.step(Input::Tick);
    // Nothing pending.
    let mut s = Sim::new();
    s.cell.post_confirm_answer(1, ConfirmAnswer::Once);
    s.step(Input::Tick);
    // Killed.
    let mut s = Sim::new();
    s.run_to_ask("click Send");
    let g = gen_up(&s);
    esc_esc(&mut s);
    s.cell.post_confirm_answer(g, ConfirmAnswer::Deny);
    s.step(Input::Tick);
    // Two live: Once is not one.
    let mut s = Sim::new();
    s.run_to_ask("click Send");
    s.do_action(ra(Action::Key(combo("return", true)), None));
    s.snap();
    s.cell.post_confirm_answer(gen_up(&s), ConfirmAnswer::Once);
    s.step(Input::Tick);

    let lines = atlas_log_lines(logdir.path());
    let has = |l: &str| lines.iter().any(|x| x == l);
    assert!(
        has("[atlas] confirm key answer=once live=1 applied"),
        "{lines:?}"
    );
    assert!(
        has("[atlas] confirm key answer=deny live=1 applied"),
        "{lines:?}"
    );
    assert!(
        has("[atlas] confirm key answer=once live=1 dropped reason=stale_gen"),
        "{lines:?}"
    );
    assert!(
        has("[atlas] confirm key answer=once live=0 dropped reason=none_pending"),
        "{lines:?}"
    );
    assert!(
        has("[atlas] confirm key answer=once live=2 dropped reason=not_one"),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("[atlas] confirm key answer=deny live=")
                && l.ends_with(" dropped reason=killed")),
        "{lines:?}"
    );
    // Codes only: no summary, no label of what was asked.
    assert!(
        lines
            .iter()
            .filter(|l| l.starts_with("[atlas] confirm key"))
            .all(|l| !l.contains("Send") && !l.contains("Press")),
        "{lines:?}"
    );
}

#[test]
fn the_expiry_says_it_in_the_same_words_the_countdown_ends_on() {
    let mut s = Sim::new();
    s.run_to_ask("click Send");
    s.advance(CONFIRM_TTL_MS);
    let fx = s.step(Input::Tick);
    assert_eq!(says(&fx), error(NO_YES), "{fx:?}");
}

// ---- Session memory of every task ------------------------------------------------------------

/// What the planner would be told right now: ask "again" and read the memory of the request it starts
/// (an empty list when there is nothing to repeat). Leaves a planner task running.
fn memory_now(s: &mut Sim) -> Vec<String> {
    s.step(Input::Frontmost(mail_app()));
    let before = s.planner.started.len();
    s.advance(10);
    settle_text(s, "again");
    if s.planner.started.len() == before {
        return Vec::new();
    }
    s.planner.started.last().unwrap().turn.memory.clone()
}

#[test]
fn a_local_action_is_remembered_with_its_target_and_outcome() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_eq!(
        memory_now(&mut s),
        vec!["click Reply → Press \"Reply\" (done)".to_string()]
    );

    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    assert_eq!(
        memory_now(&mut s),
        vec!["click Reply → Press \"Reply\" (done-unverified)".to_string()]
    );

    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.deliver(
        id,
        Delivery::Refused(RefuseReason::Covered),
        VerifyOutcome::NoEvidence,
    );
    assert_eq!(
        memory_now(&mut s),
        vec!["click Reply → nothing (failed)".to_string()]
    );
}

#[test]
fn a_local_action_the_user_interrupted_is_remembered_as_interrupted() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.user(key_down(0));
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    user_lets_go(&mut s);
    let m = memory_now(&mut s);
    assert_eq!(m.len(), 1, "{m:?}");
    assert!(
        m[0].starts_with("click Reply → ") && m[0].ends_with(" (interrupted)"),
        "{m:?}"
    );
}

#[test]
fn an_app_opened_without_a_target_is_remembered_too() {
    let mut s = Sim::bare(AppPolicy::default());
    let fx = s.text("open Notes");
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_eq!(
        memory_now(&mut s),
        vec!["open Notes → Open Notes (done)".to_string()]
    );
}

#[test]
fn what_was_no_task_is_not_remembered() {
    let mut s = Sim::new();
    settle_text(&mut s, "banana");
    s.step(Input::Text("Atlas".into()));
    s.step(Input::Text("yes".into()));
    s.step(Input::Text("no".into()));
    s.step(Input::Text("stop".into()));
    say(&mut s, 3, "uh");
    assert!(memory_now(&mut s).is_empty());
}

#[test]
fn the_memory_keeps_the_newest_ten_oldest_first_and_forgets_after_fifteen_minutes() {
    let mut s = Sim::new();
    for i in 0..12 {
        let t = if i % 2 == 0 {
            "click Reply"
        } else {
            "click Get Mail"
        };
        let id = s.run_to_perform(t);
        s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        s.advance(1_000);
    }
    let m = memory_now(&mut s);
    assert_eq!(m.len(), MEMORY_MAX, "{m:?}");
    assert!(
        m[0].starts_with("click Reply"),
        "task 2 is the oldest left: {m:?}"
    );
    assert!(m[MEMORY_MAX - 1].starts_with("click Get Mail"), "{m:?}");

    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(MEMORY_TTL_MS - 5_000);
    assert_eq!(memory_now(&mut s).len(), 1, "still there");

    let mut s = Sim::new();
    let id = s.run_to_perform("click Reply");
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(MEMORY_TTL_MS + 5_000);
    assert!(memory_now(&mut s).is_empty(), "forgotten");
}

/// A planner task (`PLANNER_MSG`) that pressed Reply (verified); returns its epoch.
fn planner_task_that_pressed(s: &mut Sim) -> Epoch {
    let pe = planner_task(s);
    let id = planner_press(s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    pe
}

#[test]
fn a_planner_task_the_runtime_took_the_done_of_is_remembered_as_done() {
    let mut s = Sim::new();
    let pe = planner_task_that_pressed(&mut s);
    let mut fx = s.step(Input::PlannerSaidDone {
        epoch: pe,
        summary: None,
    });
    read_for_done(&mut s, &mut fx);
    assert_eq!(
        memory_now(&mut s),
        vec![format!("{PLANNER_MSG} → Press \"Reply\" (done)")]
    );
}

#[test]
fn a_refused_done_is_no_memory_what_the_task_really_ends_with_is() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    // Not verified: the done is not taken, the task replans.
    let fx = s.step(Input::PlannerSaidDone {
        epoch: pe,
        summary: None,
    });
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    s.snap();
    s.step(Input::PlannerEnded {
        epoch: pe,
        end: PlannerEnd::Failed("gave up".into()),
    });
    s.step(Input::PlannerDone { epoch: pe });
    let m = memory_now(&mut s);
    assert_eq!(m.len(), 1, "{m:?}");
    assert!(m[0].starts_with(PLANNER_MSG), "{m:?}");
    assert!(
        m[0].contains("gave up") && m[0].ends_with(" (failed)"),
        "{m:?}"
    );
    assert!(!m[0].contains("(done"), "{m:?}");
}

#[test]
fn how_the_planner_ended_a_task_on_its_own_is_remembered_once() {
    for (end, needle, outcome) in [
        (
            PlannerEnd::Answered(Some("It is 4".into())),
            Some("It is 4"),
            "(done)",
        ),
        (PlannerEnd::Answered(None), None, "(done)"),
        (
            PlannerEnd::Failed("no such button".into()),
            Some("no such button"),
            "(failed)",
        ),
        (
            PlannerEnd::Asked("which account?".into()),
            Some("which account?"),
            "(asked)",
        ),
    ] {
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        s.step(Input::PlannerEnded {
            epoch: pe,
            end: end.clone(),
        });
        s.step(Input::PlannerDone { epoch: pe });
        let m = memory_now(&mut s);
        assert_eq!(m.len(), 1, "{end:?}: exactly one entry per task: {m:?}");
        assert!(m[0].starts_with(PLANNER_MSG), "{end:?}: {m:?}");
        assert!(m[0].ends_with(&format!(" {outcome}")), "{end:?}: {m:?}");
        if let Some(n) = needle {
            assert!(m[0].contains(n), "{end:?}: {m:?}");
        }
    }
}

#[test]
fn words_not_for_atlas_and_a_report_that_is_not_the_active_planners_are_not_remembered() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    s.step(Input::PlannerEnded {
        epoch: pe,
        end: PlannerEnd::Ignored,
    });
    s.step(Input::PlannerDone { epoch: pe });
    assert!(memory_now(&mut s).is_empty());

    // A stale epoch, and a report with no planner running.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    s.step(Input::PlannerEnded {
        epoch: Epoch(pe.0 + 5),
        end: PlannerEnd::Failed("x".into()),
    });
    s.step(Input::PlannerDone { epoch: pe });
    s.step(Input::PlannerEnded {
        epoch: pe,
        end: PlannerEnd::Failed("late".into()),
    });
    assert!(memory_now(&mut s).is_empty());
}

#[test]
fn a_task_the_loop_guard_ended_is_remembered_as_failed_or_done_unverified() {
    // Two turns of the same unverified press: accepted as "Done, I think".
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    press_done_with(
        &mut s,
        pe,
        "Reply",
        Delivery::Sent,
        VerifyOutcome::NoEvidence,
        true,
        None,
    );
    s.snap();
    press_done_with(
        &mut s,
        pe,
        "Reply",
        Delivery::Sent,
        VerifyOutcome::NoEvidence,
        true,
        None,
    );
    let m = memory_now(&mut s);
    assert_eq!(m.len(), 1, "{m:?}");
    assert!(
        m[0].contains("Press \"Reply\"") && m[0].ends_with(" (done-unverified)"),
        "{m:?}"
    );

    // Two turns of the same refused press: "I couldn't do that."
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let bad = Delivery::NotPerformed(AxErr::ActionUnsupported);
    press_done_with(
        &mut s,
        pe,
        "Reply",
        bad,
        VerifyOutcome::NoEvidence,
        true,
        None,
    );
    s.snap();
    press_done_with(
        &mut s,
        pe,
        "Reply",
        bad,
        VerifyOutcome::NoEvidence,
        true,
        None,
    );
    let m = memory_now(&mut s);
    assert_eq!(m.len(), 1, "{m:?}");
    assert!(m[0].ends_with(" (failed)"), "{m:?}");
}

#[test]
fn a_planner_task_cut_short_is_remembered_as_interrupted_with_what_it_did() {
    for how in ["takeover", "stop", "kill", "new command"] {
        let mut s = Sim::new();
        planner_task_that_pressed(&mut s);
        s.advance(50);
        match how {
            "takeover" => {
                s.user(key_down(0));
                user_lets_go(&mut s);
            }
            "stop" => {
                s.step(Input::Stop);
            }
            "kill" => esc_esc(&mut s),
            _ => {
                s.step(Input::Text("click Get Mail".into()));
                s.snap();
            }
        }
        let m = memory_now(&mut s);
        let mine: Vec<&String> = m.iter().filter(|l| l.starts_with(PLANNER_MSG)).collect();
        assert_eq!(mine.len(), 1, "{how}: {m:?}");
        assert!(
            mine[0].contains("Press \"Reply\"") && mine[0].ends_with(" (interrupted)"),
            "{how}: {m:?}"
        );
    }
}

#[test]
fn every_turn_of_a_planner_task_carries_the_memory() {
    let mut s = Sim::new();
    let id = s.run_to_perform("click Get Mail");
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(10);
    let pe = planner_task(&mut s);
    assert!(
        s.planner.started[0]
            .turn
            .memory
            .iter()
            .any(|l| l.starts_with("click Get Mail")),
        "{:?}",
        s.planner.started[0].turn.memory
    );
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    assert!(
        starts[0]
            .turn
            .memory
            .iter()
            .any(|l| l.starts_with("click Get Mail")),
        "the replan hears it too: {:?}",
        starts[0].turn.memory
    );
}

#[test]
fn an_entry_is_at_most_160_characters_on_one_line_whatever_was_said() {
    let long = format!(
        "open Notes and then\ntype {}\u{202E} é日本語🙂",
        "x".repeat(400)
    );
    let mut s = Sim::new();
    s.text(&long);
    s.snap();
    let pe = s.planner.started.last().unwrap().epoch;
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let mut fx = s.step(Input::PlannerSaidDone {
        epoch: pe,
        summary: None,
    });
    read_for_done(&mut s, &mut fx);
    let m = memory_now(&mut s);
    assert_eq!(m.len(), 1, "{m:?}");
    assert!(
        m[0].chars().count() <= MEMORY_LINE_MAX,
        "{} chars",
        m[0].chars().count()
    );
    assert!(
        m[0].ends_with(" (done)"),
        "the outcome survives the cut: {m:?}"
    );
    assert!(!m[0].chars().any(|c| c.is_control()), "one line: {m:?}");
}

// ---- The pure part: `memory_line` and `SessionMemory` ---------------------------------------------

#[test]
fn outcome_names() {
    assert_eq!(TaskOutcome::Done.name(), "done");
    assert_eq!(TaskOutcome::DoneUnverified.name(), "done-unverified");
    assert_eq!(TaskOutcome::Interrupted.name(), "interrupted");
    assert_eq!(TaskOutcome::Failed.name(), "failed");
    assert_eq!(TaskOutcome::Asked.name(), "asked");
}

#[test]
fn the_line_is_user_words_arrow_what_was_done_and_the_outcome() {
    assert_eq!(
        memory_line(
            "click Reply",
            &["Press \"Reply\"".to_string()],
            TaskOutcome::Done
        ),
        "click Reply → Press \"Reply\" (done)"
    );
    assert_eq!(
        memory_line(
            "reply and send",
            &["Press \"Reply\"".to_string(), "Press \"Send\"".to_string()],
            TaskOutcome::Interrupted
        ),
        "reply and send → Press \"Reply\"; Press \"Send\" (interrupted)"
    );
    assert_eq!(
        memory_line("click Reply", &[], TaskOutcome::Failed),
        "click Reply → nothing (failed)"
    );
    for (o, name) in [
        (TaskOutcome::DoneUnverified, "done-unverified"),
        (TaskOutcome::Asked, "asked"),
    ] {
        assert!(memory_line("x", &[], o).ends_with(&format!(" ({name})")));
    }
}

#[test]
fn a_long_line_is_cut_in_the_middle_and_keeps_its_outcome() {
    let did: Vec<String> = (0..30)
        .map(|i| format!("Press \"Button number {i}\""))
        .collect();
    let l = memory_line(&"word ".repeat(100), &did, TaskOutcome::Failed);
    assert!(
        l.chars().count() <= MEMORY_LINE_MAX,
        "{}",
        l.chars().count()
    );
    assert!(l.ends_with(" (failed)"), "{l}");
    assert!(l.contains('…'), "a cut is visible: {l}");
    assert!(l.starts_with("word word"), "{l}");
    // A line that fits is untouched.
    let short = memory_line("hi", &[], TaskOutcome::Done);
    assert!(!short.contains('…'));
}

#[test]
fn control_characters_and_newlines_become_spaces() {
    let l = memory_line("a\nb\r\tc\u{0}d", &["x\ny".to_string()], TaskOutcome::Done);
    assert!(!l.chars().any(|c| c.is_control()), "{l:?}");
    assert!(l.contains("a b") && l.contains("x y"), "{l:?}");
}

proptest! {
    #[test]
    fn a_memory_line_always_fits_and_ends_with_its_outcome(
        user in "\\PC{0,400}",
        did in proptest::collection::vec("\\PC{0,120}", 0..8),
        which in 0usize..5,
    ) {
        let o = [
            TaskOutcome::Done,
            TaskOutcome::DoneUnverified,
            TaskOutcome::Interrupted,
            TaskOutcome::Failed,
            TaskOutcome::Asked,
        ][which];
        let l = memory_line(&user, &did, o);
        prop_assert!(l.chars().count() <= MEMORY_LINE_MAX);
        let suffix = format!(" ({})", o.name());
        prop_assert!(l.ends_with(&suffix));
        prop_assert!(!l.chars().any(|c| c.is_control()));
    }
}

#[test]
fn session_memory_keeps_ten_oldest_first_and_prunes_by_age() {
    let mut m = SessionMemory::new();
    assert!(m.is_empty(0));
    for i in 0..12u64 {
        m.record(1_000 + i, &format!("task {i}"), &[], TaskOutcome::Done);
    }
    let lines = m.lines(2_000);
    assert_eq!(lines.len(), MEMORY_MAX);
    assert!(lines[0].starts_with("task 2 "), "{lines:?}");
    assert!(lines[MEMORY_MAX - 1].starts_with("task 11 "), "{lines:?}");

    // Kept while now - at <= TTL (as the port's memory was), gone after.
    let mut m = SessionMemory::new();
    m.record(1_000, "old", &[], TaskOutcome::Done);
    m.record(1_000 + MEMORY_TTL_MS, "new", &[], TaskOutcome::Done);
    assert_eq!(m.lines(1_000 + MEMORY_TTL_MS).len(), 2);
    let lines = m.lines(1_001 + MEMORY_TTL_MS);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("new "));
    assert!(!m.is_empty(1_001 + MEMORY_TTL_MS));
    assert!(m.is_empty(2_000 + 2 * MEMORY_TTL_MS));
}

#[test]
fn session_memory_ignores_a_task_with_no_words() {
    let mut m = SessionMemory::new();
    m.record(1, "", &[], TaskOutcome::Done);
    m.record(2, "   \n ", &[], TaskOutcome::Done);
    assert!(m.is_empty(3));
    assert_eq!(MEMORY_MAX, 10);
    assert_eq!(MEMORY_TTL_MS, 15 * 60 * 1000);
    assert_eq!(MEMORY_LINE_MAX, 160);
}

// =====================================================================================================
// Follow-ups vs on-screen buttons, memory of confirmed / refused / expired tasks, and the OS tap-disable
// notice, which is no takeover.
// =====================================================================================================

// ---- An on-screen button named like a follow-up word wins -----------------------------------------

/// A wizard page: Back, the one button under test, Cancel.
fn wizard(title: &str) -> FakeDesktop {
    FakeDesktop::with_items(&[
        ("AXButton", "Back"),
        ("AXButton", title),
        ("AXButton", "Cancel"),
    ])
}

/// Something in the session to repeat: a verified local click.
fn remember_a_click(s: &mut Sim) {
    let id = s.run_to_perform("click Reply");
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.advance(10);
}

#[test]
fn a_follow_up_word_naming_an_on_screen_button_presses_it_memory_or_not() {
    for (said, title) in [
        ("continue", "Continue"),
        ("retry", "Retry"),
        ("again", "Again"),
        ("repeat", "Repeat"),
        ("next", "Next"),
        ("Next", "next"),
    ] {
        for memory in [false, true] {
            for spoken in [false, true] {
                let ctx =
                    format!("{said:?} on a {title:?} button, memory={memory}, spoken={spoken}");
                let mut s = Sim::new();
                if memory {
                    remember_a_click(&mut s);
                }
                s.desk = wizard(title);
                let fx = if spoken {
                    settle_voice(&mut s, 1, said)
                } else {
                    settle_text(&mut s, said)
                };
                let p = performs(&fx);
                assert_eq!(p.len(), 1, "{ctx}: {fx:?}");
                assert_eq!(p[0].action.action, Action::Press, "{ctx}");
                assert_eq!(p[0].action.target, Some(s.desk.id_of(title)), "{ctx}");
                assert!(planner_starts(&fx).is_empty(), "{ctx}: {fx:?}");
                assert!(says(&fx).is_empty(), "{ctx}: {fx:?}");
                assert!(not_understood(&fx).is_empty(), "{ctx}: {fx:?}");
            }
        }
    }
}

#[test]
fn the_button_also_wins_over_an_interrupted_task_to_continue() {
    let mut s = Sim::new();
    acted_then_taken_over(&mut s);
    user_lets_go(&mut s);
    s.desk = wizard("Continue");
    let fx = settle_text(&mut s, "continue");
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::Press);
    assert_eq!(p[0].action.target, Some(s.desk.id_of("Continue")));
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
}

// ---- The spoken address is no part of the button's name ---------------------------

#[test]
fn an_addressed_follow_up_naming_an_on_screen_button_presses_it() {
    for (said, title) in [
        ("Atlas, next", "Next"),
        ("atlas next", "Next"),
        ("Hey Atlas, next", "Next"),
        ("Okay Atlas, retry", "Retry"),
        ("Atlas, again", "Again"),
        ("Atlas, try again", "Try Again"),
    ] {
        for memory in [false, true] {
            for spoken in [false, true] {
                let ctx =
                    format!("{said:?} on a {title:?} button, memory={memory}, spoken={spoken}");
                let mut s = Sim::new();
                if memory {
                    remember_a_click(&mut s);
                }
                s.desk = wizard(title);
                let fx = if spoken {
                    settle_voice(&mut s, 1, said)
                } else {
                    settle_text(&mut s, said)
                };
                let p = performs(&fx);
                assert_eq!(p.len(), 1, "{ctx}: {fx:?}");
                assert_eq!(p[0].action.action, Action::Press, "{ctx}");
                assert_eq!(p[0].action.target, Some(s.desk.id_of(title)), "{ctx}");
                assert!(planner_starts(&fx).is_empty(), "{ctx}: {fx:?}");
                assert!(says(&fx).is_empty(), "{ctx}: {fx:?}");
                assert!(not_understood(&fx).is_empty(), "{ctx}: {fx:?}");
            }
        }
    }
}

#[test]
fn an_addressed_continue_presses_the_button_over_an_interrupted_task() {
    for said in ["Hey Atlas, continue", "Atlas, continue"] {
        for spoken in [false, true] {
            let ctx = format!("{said:?} spoken={spoken}");
            let mut s = Sim::new();
            acted_then_taken_over(&mut s);
            user_lets_go(&mut s);
            s.desk = wizard("Continue");
            let fx = if spoken {
                settle_voice(&mut s, 1, said)
            } else {
                settle_text(&mut s, said)
            };
            let p = performs(&fx);
            assert_eq!(p.len(), 1, "{ctx}: {fx:?}");
            assert_eq!(p[0].action.action, Action::Press, "{ctx}");
            assert_eq!(p[0].action.target, Some(s.desk.id_of("Continue")), "{ctx}");
            assert!(planner_starts(&fx).is_empty(), "{ctx}: no restart: {fx:?}");
        }
    }
}

#[test]
fn an_addressed_follow_up_with_no_matching_button_still_follows_the_rules() {
    let mut s = Sim::new();
    remember_a_click(&mut s);
    s.desk = wizard("Finish");
    let fx = settle_text(&mut s, "Hey Atlas, continue");
    assert_eq!(planner_starts(&fx).len(), 1, "{fx:?}");
    assert!(!has_perform(&fx), "{fx:?}");

    let mut s = Sim::new();
    s.desk = wizard("Finish");
    let fx = settle_text(&mut s, "Atlas, next");
    assert_eq!(
        says(&fx),
        vec![("Nothing to repeat yet.".to_string(), SayKind::Say)],
        "{fx:?}"
    );
}

#[test]
fn a_two_word_follow_up_naming_a_button_presses_it_too() {
    // Error dialogs say "Try Again".
    for memory in [false, true] {
        let mut s = Sim::new();
        if memory {
            remember_a_click(&mut s);
        }
        s.desk = wizard("Try Again");
        let fx = settle_text(&mut s, "try again");
        let p = performs(&fx);
        assert_eq!(p.len(), 1, "memory={memory}: {fx:?}");
        assert_eq!(p[0].action.action, Action::Press, "memory={memory}");
        assert_eq!(
            p[0].action.target,
            Some(s.desk.id_of("Try Again")),
            "memory={memory}"
        );
        assert!(planner_starts(&fx).is_empty(), "memory={memory}: {fx:?}");
    }
}

#[test]
fn with_no_matching_button_the_follow_up_rules_apply_as_before() {
    // Memory: to the planner, words verbatim, memory attached, nothing pressed.
    let mut s = Sim::new();
    remember_a_click(&mut s);
    s.desk = wizard("Finish");
    let fx = settle_text(&mut s, "continue");
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    assert_eq!(starts[0].msg, "continue");
    assert!(
        starts[0]
            .turn
            .memory
            .iter()
            .any(|l| l.starts_with("click Reply")),
        "{:?}",
        starts[0].turn.memory
    );
    assert!(!has_perform(&fx), "{fx:?}");

    // No memory: the plain sentence, no press, no planner.
    let mut s = Sim::new();
    s.desk = wizard("Finish");
    let fx = settle_text(&mut s, "again");
    assert_eq!(
        says(&fx),
        vec![("Nothing to repeat yet.".to_string(), SayKind::Say)],
        "{fx:?}"
    );
    assert!(
        planner_starts(&fx).is_empty() && !has_perform(&fx),
        "{fx:?}"
    );
    let mut s = Sim::new();
    s.desk = wizard("Finish");
    let fx = settle_text(&mut s, "continue");
    assert_eq!(
        says(&fx),
        vec![("Nothing to continue yet.".to_string(), SayKind::Say)],
        "{fx:?}"
    );

    // An interrupted task: continued, not pressed.
    let mut s = Sim::new();
    acted_then_taken_over(&mut s);
    user_lets_go(&mut s);
    s.desk = wizard("Finish");
    let fx = settle_text(&mut s, "continue");
    assert_eq!(
        planner_starts(&fx).first().map(|r| r.msg.as_str()),
        Some(PLANNER_MSG),
        "{fx:?}"
    );
    assert!(!has_perform(&fx), "{fx:?}");
}

#[test]
fn undo_keeps_its_local_shortcut_with_a_wizard_on_screen() {
    // "undo" with nothing in the session is cmd+z; a screen without an Undo button changes nothing.
    let mut s = Sim::new();
    s.desk = wizard("Continue");
    let fx = settle_text(&mut s, "undo");
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert!(
        matches!(&p[0].action.action, Action::Key(k) if k.key == "z" && k.cmd && !k.shift),
        "{:?}",
        p[0].action
    );
}

// ---- An approved (or refused) confirmation of a planner task is remembered, once ------------------

/// A planner task (`PLANNER_MSG`) whose next line presses Send: it ends in a confirmation.
fn planner_asks_to_send(s: &mut Sim) -> ConfirmRequest {
    let pe = planner_task(s);
    let view = s.desk.snapshot(s.now);
    let send = s.desk.id_of("Send");
    s.action_in(&view, ra(Action::Press, Some(send)), pe);
    let fx = s.snap();
    let a = asks(&fx);
    assert_eq!(a.len(), 1, "{fx:?}");
    a[0].clone()
}

#[test]
fn an_approved_confirmation_of_a_planner_task_is_one_line_with_its_outcome() {
    for (late, delivery, verify, outcome) in [
        (0, Delivery::Sent, VerifyOutcome::Verified, " (done)"),
        (
            0,
            Delivery::Sent,
            VerifyOutcome::NoEvidence,
            " (done-unverified)",
        ),
        // Approved after the screen it was asked on went stale: re-bound first, same line.
        (10_000, Delivery::Sent, VerifyOutcome::Verified, " (done)"),
        (
            0,
            Delivery::Refused(RefuseReason::Covered),
            VerifyOutcome::NoEvidence,
            " (failed)",
        ),
    ] {
        let ctx = format!("late={late} {delivery:?} {verify:?}");
        let mut s = Sim::new();
        let req = planner_asks_to_send(&mut s);
        s.advance(late);
        let fx = approve(&mut s, &req.id);
        let p = performs(&fx);
        assert_eq!(p.len(), 1, "{ctx}: {fx:?}");
        s.deliver(p[0].id, delivery, verify);
        let m = memory_now(&mut s);
        assert_eq!(
            m.len(),
            1,
            "{ctx}: one line per task (the \"(asked)\" line is replaced): {m:?}"
        );
        assert!(m[0].starts_with(PLANNER_MSG), "{ctx}: {m:?}");
        assert!(m[0].ends_with(outcome), "{ctx}: {m:?}");
        assert!(!m[0].contains("(asked)"), "{ctx}: {m:?}");
        if outcome != " (failed)" {
            assert!(m[0].contains(&req.summary), "{ctx}: {m:?}");
        }
    }
}

#[test]
fn a_denied_or_expired_confirmation_of_a_planner_task_is_a_failed_line_that_says_so() {
    for how in ["deny", "spoken no", "typed no", "expire"] {
        let mut s = Sim::new();
        let req = planner_asks_to_send(&mut s);
        match how {
            "deny" => {
                s.confirm(&req.id, ConfirmAnswer::Deny);
            }
            "spoken no" => {
                say(&mut s, 3, "no");
            }
            "typed no" => {
                s.step(Input::Text("no".into()));
            }
            _ => {
                s.advance(CONFIRM_TTL_MS + 1);
                s.step(Input::Tick);
            }
        }
        let m = memory_now(&mut s);
        assert_eq!(m.len(), 1, "{how}: {m:?}");
        assert!(m[0].starts_with(PLANNER_MSG), "{how}: {m:?}");
        assert!(
            m[0].contains(&format!("not confirmed: {}", req.summary)),
            "{how}: {m:?}"
        );
        assert!(m[0].ends_with(" (failed)"), "{how}: {m:?}");
        assert!(!m[0].contains("(asked)"), "{how}: {m:?}");
    }
}

#[test]
fn a_confirmation_answered_by_the_keyboard_is_remembered_the_same_way() {
    let mut s = Sim::new();
    let req = planner_asks_to_send(&mut s);
    s.cell.post_confirm_answer(gen_up(&s), ConfirmAnswer::Once);
    let fx = say_and_settle(&mut s, &[Input::Tick]);
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    s.deliver(p[0].id, Delivery::Sent, VerifyOutcome::Verified);
    let m = memory_now(&mut s);
    assert_eq!(m.len(), 1, "{m:?}");
    assert!(
        m[0].contains(&req.summary) && m[0].ends_with(" (done)"),
        "{m:?}"
    );
}

// ---- A local task that ends without a perform is remembered --------------------------------------

/// The one memory line of a failed local task that started with `words`.
fn failed_local_line(m: &[String], words: &str) -> String {
    assert_eq!(m.len(), 1, "{m:?}");
    assert!(m[0].starts_with(&format!("{words} → ")), "{m:?}");
    assert!(m[0].ends_with(" (failed)"), "{m:?}");
    m[0].clone()
}

#[test]
fn a_local_command_refused_before_any_perform_is_remembered_as_failed() {
    // No app to act on.
    let mut s = Sim::bare(AppPolicy::default());
    let fx = s.text("click Reply");
    one_not_delivered(&fx, "no_target_app");
    failed_local_line(&memory_now(&mut s), "click Reply");

    // An app the user told Atlas to leave alone.
    let mut p = AppPolicy::default();
    p.deny(MAIL_BUNDLE);
    let mut s = Sim::with_policy(p);
    let fx = s.text("click Reply");
    one_not_delivered(&fx, "blocked_denied_app");
    s.rt.set_policy(AppPolicy::default());
    failed_local_line(&memory_now(&mut s), "click Reply");

    // The approved action no longer fits the screen it is re-bound to.
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.advance(10_000);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    s.desk = FakeDesktop::with_items(&[("AXButton", "Reply")]);
    let fx = s.snap();
    one_not_delivered(&fx, "stale_target");
    let line = failed_local_line(&memory_now(&mut s), "click Send");
    assert!(line.contains("stale target"), "{line}");
}

#[test]
fn a_local_confirmation_that_was_denied_or_ran_out_is_remembered_as_failed() {
    for how in ["deny", "spoken no", "expire"] {
        let mut s = Sim::new();
        let req = s.run_to_ask("click Send");
        match how {
            "deny" => {
                s.confirm(&req.id, ConfirmAnswer::Deny);
            }
            "spoken no" => {
                say(&mut s, 3, "no");
            }
            _ => {
                s.advance(CONFIRM_TTL_MS + 1);
                s.step(Input::Tick);
            }
        }
        let m = memory_now(&mut s);
        assert_eq!(m.len(), 1, "{how}: {m:?}");
        assert!(m[0].starts_with("click Send → "), "{how}: {m:?}");
        assert!(m[0].ends_with(" (failed)"), "{how}: {m:?}");
    }
}

#[test]
fn retry_after_a_local_refusal_goes_to_the_planner_with_that_memory() {
    for said in ["retry", "try again"] {
        let mut s = Sim::new();
        let req = s.run_to_ask("click Send");
        s.advance(10_000);
        s.confirm(&req.id, ConfirmAnswer::Once);
        s.desk = FakeDesktop::with_items(&[("AXButton", "Reply")]);
        let fx = s.snap();
        one_not_delivered(&fx, "stale_target");
        s.advance(10);
        let fx = settle_text(&mut s, said);
        let starts = planner_starts(&fx);
        assert_eq!(starts.len(), 1, "{said:?}: {fx:?}");
        assert_eq!(starts[0].msg, said, "the words go verbatim");
        let mem = &starts[0].turn.memory;
        assert!(
            mem.iter()
                .any(|l| l.starts_with("click Send → ") && l.ends_with(" (failed)")),
            "{said:?}: {mem:?}"
        );
        assert!(not_understood(&fx).is_empty(), "{said:?}: {fx:?}");
    }
}

// ---- A parked turn must not inherit an earlier approval's words ---------------------

#[test]
fn a_command_parked_while_paused_is_remembered_under_its_own_words_when_the_resume_refuses_it() {
    let mut s = Sim::new();
    // A planner task asks to send; the approval's screen is stale, so it waits for a new snapshot and
    // has set the memory words/slot of the planner task for its receipt.
    let req = planner_asks_to_send(&mut s);
    s.advance(10_000);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    // The user grabs the mouse; then says a new command, which is parked and cancels the approval.
    s.user(key_down(0));
    let fx = s.text("click Get Mail");
    assert!(
        receipts(&fx)
            .iter()
            .any(|r| r.reason.as_deref() == Some("cancelled")),
        "the new command cancels the approval: {fx:?}"
    );
    // The user lets go: the parked command resumes on a snapshot that keeps being stale.
    let mut fx = user_lets_go(&mut s);
    let mut requests = 0;
    while !snapshot_requests(&fx).is_empty() {
        requests += 1;
        assert!(
            requests <= 4,
            "at most the first take and two retakes: {fx:?}"
        );
        let at = s.now;
        s.step(Input::Desk(DeskEvent::WindowCreated {
            pid: MAIL_PID,
            at_ms: at + 5,
        }));
        fx = s.snap_taken_at(at);
        assert!(!has_perform(&fx), "{fx:?}");
        s.advance(10);
    }
    one_not_delivered(&fx, "not_fresh");

    let m = memory_now(&mut s);
    assert!(
        !m.iter()
            .any(|l| l.starts_with(PLANNER_MSG) && l.contains("not fresh")),
        "the older task's line must not be rewritten by someone else's refusal: {m:?}"
    );
    assert_eq!(
        m.iter().filter(|l| l.starts_with(PLANNER_MSG)).count(),
        1,
        "{m:?}"
    );
    let mine: Vec<&String> = m
        .iter()
        .filter(|l| l.starts_with("click Get Mail → "))
        .collect();
    assert_eq!(mine.len(), 1, "the new command's own words: {m:?}");
    assert!(mine[0].ends_with(" (failed)"), "{m:?}");
}

#[test]
fn what_the_planner_or_a_desk_tool_sent_is_not_remembered_as_a_local_refusal() {
    // A planner line that is refused is the planner's to handle: the task ends once, as one line.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    s.do_action(ra(Action::Press, Some(NodeId(999))));
    let fx = s.snap();
    one_not_delivered(&fx, "stale_target");
    s.step(Input::PlannerEnded {
        epoch: pe,
        end: PlannerEnd::Failed("gave up".into()),
    });
    s.step(Input::PlannerDone { epoch: pe });
    let m = memory_now(&mut s);
    assert_eq!(m.len(), 1, "{m:?}");
    assert!(m[0].starts_with(PLANNER_MSG), "{m:?}");

    // A desk tool has no words of the user's: nothing to remember.
    let mut s = Sim::new();
    s.do_action(ra(Action::Press, Some(NodeId(999))));
    let fx = s.snap();
    one_not_delivered(&fx, "stale_target");
    assert!(memory_now(&mut s).is_empty());
}

// ---- The OS disabling the input tap is a pause, not "you took over" -------------------------------

#[test]
fn f5a_a_pause_the_tap_marks_as_its_disable_notice_is_no_takeover() {
    for from_notice in [true, false] {
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let id = planner_press(&mut s, "Reply", pe);
        s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        s.advance(50);
        // The tap publishes the mark before the pause it caused (see `tap_tests.rs`).
        s.cell.set_pause_from_notice(from_notice);
        let fx = s.publish(Some(Signal::Pause));
        assert!(has_cancel_planner(&fx), "from_notice={from_notice}: {fx:?}");
        assert_eq!(
            last_state(&fx),
            Some(UiState::Paused),
            "from_notice={from_notice}: pausing is still right"
        );
        if from_notice {
            assert!(
                says(&fx).is_empty(),
                "the system, not the user, paused: nobody 'took over': {fx:?}"
            );
        } else {
            assert_eq!(
                says(&fx),
                vec![(TOOK_OVER.to_string(), SayKind::Say)],
                "control: a real takeover is still announced"
            );
        }
        // The pause ends.
        s.advance(1_600);
        s.cell.set_pause_from_notice(false);
        s.publish(Some(Signal::Resume));
        let fx = settle_text(&mut s, "continue");
        let continued = planner_starts(&fx)
            .iter()
            .any(|r| r.msg == PLANNER_MSG || r.turn.last_turn.iter().any(|l| l == CONTINUE_NOTE));
        assert_eq!(
            continued, !from_notice,
            "from_notice={from_notice}: 'continue' resumes a real takeover only: {fx:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// An ambiguous target gets numbered badges and the user answers with the number.
//
// With 2..=9 candidates that all have a frame, `Resolution::Ambiguous` does not end in the plain
// "Which one? Say it with a number, ..." sentence. The runtime enters `choosing`:
// - one `Ink { id: "amb<k>", shape: Label, frame of the node, text: "<k>", color: Accent }` per candidate,
//   k from 1, in the resolver's visual order; the `NotUnderstood { ambiguous: true }` event stays;
//   `Say("Which one? Say the number.", Ask)`; state Idle;
// - a voice or typed utterance that `parse_choice` reads as k removes every badge (`InkRemove`) and
//   runs the original command on candidate k like a planner action: relocated on a snapshot taken
//   now, then vetted (a risky pick still asks, a stale one is refused `stale_target`);
// - any other command, a Tick 10 s after the badges went up, Stop, a kill and a pause remove the
//   badges too and end the choosing; speech start, partials and fillers leave it alone;
// - fewer than 2, more than 9, or any candidate without a frame: the plain sentence and no badges.
// - log lines, codes and numbers only: `[atlas-choose] n=<n>`, `picked=<k>`, `expired`.
// ---------------------------------------------------------------------------

fn framed_at(s: &mut Sim, node: usize, x: f64, y: f64) {
    s.desk.nodes[node].frame = Some(Rect {
        x,
        y,
        w: 60.0,
        h: 20.0,
    });
}

/// Mail with three "Reply" buttons (ids 1, 2, 3 at y 300, 100, 200: visual order 2, 3, 1) and an
/// "Archive" button (id 4).
fn replies_sim() -> Sim {
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[
        ("AXButton", "Reply"),
        ("AXButton", "Reply"),
        ("AXButton", "Reply"),
        ("AXButton", "Archive"),
    ]);
    framed_at(&mut s, 1, 10.0, 300.0);
    framed_at(&mut s, 2, 10.0, 100.0);
    framed_at(&mut s, 3, 10.0, 200.0);
    framed_at(&mut s, 4, 200.0, 50.0);
    s
}

/// `count` identical framed "Reply" buttons, each on a line of its own.
fn many_replies_sim(count: usize) -> Sim {
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&vec![("AXButton", "Reply"); count]);
    for k in 1..=count {
        framed_at(&mut s, k, 10.0, 20.0 * k as f64);
    }
    s
}

fn inks(fx: &[Effect]) -> Vec<Ink> {
    ui(fx)
        .into_iter()
        .filter_map(|u| match u {
            UiEvent::Ink(i) => Some(i.clone()),
            _ => None,
        })
        .collect()
}

fn ink_removes(fx: &[Effect]) -> Vec<String> {
    let mut ids: Vec<String> = ui(fx)
        .into_iter()
        .filter_map(|u| match u {
            UiEvent::InkRemove { id } => Some(id.clone()),
            _ => None,
        })
        .collect();
    ids.sort();
    ids
}

fn badge(k: u32, x: f64, y: f64) -> Ink {
    Ink {
        id: format!("amb{k}"),
        shape: InkShape::Label,
        x,
        y,
        w: 60.0,
        h: 20.0,
        x2: None,
        y2: None,
        text: Some(k.to_string()),
        color: InkColor::Accent,
        size: None,
        points: None,
    }
}

fn badge_ids(n: u32) -> Vec<String> {
    (1..=n).map(|k| format!("amb{k}")).collect()
}

const WHICH_ONE: &str = "Which one? Say the number.";

/// "click Reply" on the three replies: the badges are up. Returns the effects of the asking.
fn ask_which(s: &mut Sim) -> Vec<Effect> {
    let fx = settle_text(s, "click Reply");
    assert_eq!(inks(&fx).len(), 3, "the badges are up: {fx:?}");
    fx
}

fn only_perform(fx: &[Effect]) -> (Action, Option<NodeId>) {
    let p = performs(fx);
    assert_eq!(p.len(), 1, "expected one Perform: {fx:?}");
    (p[0].action.action.clone(), p[0].action.target)
}

#[test]
fn candidates_with_frames_get_numbered_badges_in_visual_order() {
    let mut s = replies_sim();
    let fx = settle_text(&mut s, "click Reply");
    assert_eq!(
        inks(&fx),
        vec![
            badge(1, 10.0, 100.0),
            badge(2, 10.0, 200.0),
            badge(3, 10.0, 300.0)
        ],
        "{fx:?}"
    );
    assert_eq!(
        says(&fx),
        vec![(WHICH_ONE.to_string(), SayKind::Ask)],
        "{fx:?}"
    );
    assert_eq!(not_understood(&fx), vec![("click Reply".to_string(), true)]);
    // The snapshot the command itself asked for is expected; nothing else may act.
    assert_no_actions(&without_snapshot_requests(&fx));
    assert_eq!(last_state(&fx), Some(UiState::Idle));
}

fn without_snapshot_requests(fx: &[Effect]) -> Vec<Effect> {
    fx.iter()
        .filter(|e| !matches!(e, Effect::TakeSnapshot { .. }))
        .cloned()
        .collect()
}

#[test]
fn a_spoken_ambiguity_gets_the_badges_too() {
    let mut s = replies_sim();
    let fx = settle_voice(&mut s, 1, "click Reply");
    assert_eq!(inks(&fx).len(), 3, "{fx:?}");
    assert_eq!(says(&fx), vec![(WHICH_ONE.to_string(), SayKind::Ask)]);
}

#[test]
fn two_and_nine_candidates_are_badged_ten_are_not() {
    for count in [2, 9] {
        let mut s = many_replies_sim(count);
        let fx = settle_text(&mut s, "click Reply");
        let texts: Vec<String> = inks(&fx).into_iter().filter_map(|i| i.text).collect();
        let want: Vec<String> = (1..=count).map(|k| k.to_string()).collect();
        assert_eq!(texts, want, "{count} candidates: {fx:?}");
        assert_eq!(says(&fx), vec![(WHICH_ONE.to_string(), SayKind::Ask)]);
    }
    let mut s = many_replies_sim(10);
    let fx = settle_text(&mut s, "click Reply");
    assert!(inks(&fx).is_empty(), "ten are too many to number: {fx:?}");
    assert_eq!(
        says(&fx),
        error("Which one? Say it with a number, like \"click the second Reply\"."),
        "the plain sentence stays"
    );
    assert_eq!(not_understood(&fx), vec![("click Reply".to_string(), true)]);
}

#[test]
fn a_candidate_without_a_frame_means_no_badges_and_the_plain_sentence() {
    let mut s = replies_sim();
    s.desk.nodes[3].frame = None;
    let fx = settle_text(&mut s, "click Reply");
    assert!(inks(&fx).is_empty(), "{fx:?}");
    assert_eq!(
        says(&fx),
        error("Which one? Say it with a number, like \"click the second Reply\".")
    );
    assert_no_actions(&without_snapshot_requests(&fx));
    // And there is nothing to choose from: "two" is an ordinary (unknown) word.
    let fx = settle_text(&mut s, "two");
    assert!(performs(&fx).is_empty(), "{fx:?}");
}

#[test]
fn saying_a_number_presses_that_badge() {
    let mut s = replies_sim();
    ask_which(&mut s);
    let fx = settle_text(&mut s, "two");
    assert_eq!(ink_removes(&fx), badge_ids(3), "every badge goes: {fx:?}");
    // The second badge is the node at y 200, which is id 3.
    assert_eq!(only_perform(&fx), (Action::Press, Some(NodeId(3))));
    assert!(
        says(&fx).iter().all(|(t, _)| t != WHICH_ONE),
        "it does not ask again: {fx:?}"
    );
}

#[test]
fn every_way_of_saying_the_number_works_by_voice_and_by_typing() {
    // (said, the node the badge stands on): badges 1, 2, 3 are the nodes 2, 3, 1.
    let cases: &[(&str, u32)] = &[
        ("one", 2),
        ("1", 2),
        ("first", 2),
        ("two", 3),
        ("2", 3),
        ("the second", 3),
        ("second one please", 3),
        ("number 2", 3),
        ("Two.", 3),
        ("uh, two", 3),
        ("to", 3),
        ("too", 3),
        ("three", 1),
        ("3", 1),
        ("last", 1),
        ("the last one", 1),
    ];
    for (said, node) in cases {
        for spoken in [false, true] {
            let mut s = replies_sim();
            ask_which(&mut s);
            let fx = if spoken {
                settle_voice(&mut s, 7, said)
            } else {
                settle_text(&mut s, said)
            };
            assert_eq!(
                only_perform(&fx),
                (Action::Press, Some(NodeId(*node))),
                "{said:?} spoken={spoken}: {fx:?}"
            );
            assert_eq!(ink_removes(&fx), badge_ids(3), "{said:?}");
        }
    }
}

#[test]
fn the_pick_is_found_again_on_a_screen_read_now() {
    let mut s = replies_sim();
    ask_which(&mut s);
    let asked_on = s.last_snapshot.clone().unwrap().id;
    s.advance(3_000);
    let fx = settle_text(&mut s, "two");
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    let now_snap = s.last_snapshot.clone().unwrap();
    assert_ne!(now_snap.id, asked_on, "a snapshot of its own was taken");
    assert_eq!(p[0].snap, now_snap.id);
    assert_eq!(p[0].action.target, Some(NodeId(3)));
    assert_eq!(
        p[0].anchor,
        &Some(anchor_of(&now_snap, NodeId(3))),
        "the anchor of the element it was found by"
    );
}

#[test]
fn a_pick_that_moved_away_is_refused_as_stale_not_clicked_somewhere_else() {
    let mut s = replies_sim();
    ask_which(&mut s);
    // The picked button (node 3) is no longer where the badge was.
    framed_at(&mut s, 3, 510.0, 200.0);
    let fx = settle_text(&mut s, "two");
    assert!(!has_perform(&fx), "{fx:?}");
    one_not_delivered(&fx, "stale_target");
}

#[test]
fn a_risky_pick_still_asks_and_acts_only_on_the_yes() {
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[
        ("AXButton", "Send"),
        ("AXButton", "Send"),
        ("AXButton", "Send"),
    ]);
    framed_at(&mut s, 1, 10.0, 300.0);
    framed_at(&mut s, 2, 10.0, 100.0);
    framed_at(&mut s, 3, 10.0, 200.0);
    let fx = settle_text(&mut s, "click Send");
    assert_eq!(inks(&fx).len(), 3, "{fx:?}");
    let fx = settle_text(&mut s, "two");
    assert!(!has_perform(&fx), "a pick is no approval: {fx:?}");
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    let fx = settle_text(&mut s, "yes");
    assert_eq!(only_perform(&fx), (Action::Press, Some(NodeId(3))));
}

#[test]
fn the_choosing_is_over_once_a_pick_was_made() {
    let mut s = replies_sim();
    ask_which(&mut s);
    settle_text(&mut s, "two");
    let fx = settle_text(&mut s, "two");
    assert!(
        !has_perform(&fx) && ink_removes(&fx).is_empty(),
        "the second 'two' is no pick: {fx:?}"
    );
}

#[test]
fn a_number_past_the_badges_is_a_new_command_and_clears_them() {
    let mut s = replies_sim();
    ask_which(&mut s);
    let fx = settle_text(&mut s, "four");
    assert_eq!(ink_removes(&fx), badge_ids(3), "{fx:?}");
    assert!(!has_perform(&fx), "{fx:?}");
}

#[test]
fn another_command_clears_the_badges_and_runs() {
    let mut s = replies_sim();
    ask_which(&mut s);
    let fx = settle_text(&mut s, "click Archive");
    assert_eq!(ink_removes(&fx), badge_ids(3), "{fx:?}");
    assert_eq!(only_perform(&fx), (Action::Press, Some(NodeId(4))));
    // ...and "two" afterwards is not a pick.
    let fx = settle_text(&mut s, "two");
    assert!(!has_perform(&fx), "{fx:?}");
}

#[test]
fn asking_again_replaces_the_old_badges() {
    let mut s = replies_sim();
    ask_which(&mut s);
    let fx = settle_text(&mut s, "click Reply");
    assert_eq!(ink_removes(&fx), badge_ids(3), "{fx:?}");
    assert_eq!(inks(&fx).len(), 3, "{fx:?}");
    let first_new = fx
        .iter()
        .position(|e| matches!(e, Effect::Ui(UiEvent::Ink(_))))
        .unwrap();
    let last_removed = fx
        .iter()
        .rposition(|e| matches!(e, Effect::Ui(UiEvent::InkRemove { .. })))
        .unwrap();
    assert!(
        last_removed < first_new,
        "the old ones go before the new ones are drawn: {fx:?}"
    );
}

#[test]
fn stop_clears_the_badges() {
    let mut s = replies_sim();
    ask_which(&mut s);
    let fx = s.step(Input::Stop);
    assert_eq!(ink_removes(&fx), badge_ids(3), "{fx:?}");
    let fx = settle_text(&mut s, "two");
    assert!(!has_perform(&fx), "{fx:?}");
}

#[test]
fn a_spoken_stop_clears_the_badges() {
    let mut s = replies_sim();
    ask_which(&mut s);
    let fx = settle_voice(&mut s, 3, "stop");
    assert_eq!(ink_removes(&fx), badge_ids(3), "{fx:?}");
}

#[test]
fn a_kill_clears_the_badges() {
    let mut s = replies_sim();
    ask_which(&mut s);
    let mut fx = s.user(key_down(ESC_KEYCODE));
    s.advance(100);
    fx.extend(s.user(key_down(ESC_KEYCODE)));
    assert_eq!(last_state(&fx), Some(UiState::Killed), "{fx:?}");
    assert_eq!(ink_removes(&fx), badge_ids(3), "{fx:?}");
}

#[test]
fn a_takeover_pause_clears_the_badges() {
    let mut s = replies_sim();
    ask_which(&mut s);
    let fx = s.user(UserInput::MouseMove {
        dx: 40.0,
        dy: 40.0,
        tagged: false,
    });
    assert_eq!(last_state(&fx), Some(UiState::Paused), "{fx:?}");
    assert_eq!(ink_removes(&fx), badge_ids(3), "{fx:?}");
}

#[test]
fn the_badges_go_after_ten_seconds_on_a_tick_and_not_before() {
    let mut s = replies_sim();
    ask_which(&mut s);
    s.advance(9_000);
    let fx = s.step(Input::Tick);
    assert!(ink_removes(&fx).is_empty(), "{fx:?}");
    s.advance(1_001);
    let fx = s.step(Input::Tick);
    assert_eq!(ink_removes(&fx), badge_ids(3), "{fx:?}");
    // Gone for good: a later tick removes nothing more, and "two" picks nothing.
    s.advance(1_000);
    let fx = s.step(Input::Tick);
    assert!(ink_removes(&fx).is_empty(), "{fx:?}");
    let fx = settle_text(&mut s, "two");
    assert!(!has_perform(&fx), "{fx:?}");
}

#[test]
fn a_pick_just_inside_the_ten_seconds_still_works() {
    let mut s = replies_sim();
    ask_which(&mut s);
    s.advance(9_000);
    s.step(Input::Tick);
    let fx = settle_text(&mut s, "three");
    assert_eq!(only_perform(&fx), (Action::Press, Some(NodeId(1))));
}

#[test]
fn speech_starts_partials_and_fillers_leave_the_choosing_alone() {
    let mut s = replies_sim();
    ask_which(&mut s);
    let fx = s.step(speech_start(4));
    assert!(ink_removes(&fx).is_empty(), "{fx:?}");
    let fx = s.step(partial(4, 1, "tw", "o"));
    assert!(ink_removes(&fx).is_empty(), "{fx:?}");
    let fx = s.step(final_text(4, 2, "uh"));
    assert!(ink_removes(&fx).is_empty(), "a filler is nothing: {fx:?}");
    let fx = s.step(end(4, 3, EndReason::Empty));
    assert!(ink_removes(&fx).is_empty(), "{fx:?}");
    // Still choosing: the number answers it.
    let mut fx = s.step(speech_start(5));
    fx.extend(s.step(final_text(5, 1, "two")));
    if !has_perform(&fx) {
        fx.extend(s.snap());
    }
    assert_eq!(only_perform(&fx), (Action::Press, Some(NodeId(3))));
}

#[test]
fn a_spoken_pick_survives_the_epoch_bump_the_voice_thread_makes_on_every_command_final() {
    let mut s = replies_sim();
    ask_which(&mut s);
    let mut fx = s.step(speech_start(6));
    // `final_is_a_command("two")`: the voice thread bumps before the event reaches the runtime.
    s.epoch.bump();
    fx.extend(s.step(final_text(6, 1, "two")));
    if !has_perform(&fx) {
        fx.extend(s.snap());
    }
    assert_eq!(
        only_perform(&fx),
        (Action::Press, Some(NodeId(3))),
        "the bump must not clear the choosing: {fx:?}"
    );
    assert_eq!(ink_removes(&fx), badge_ids(3), "{fx:?}");
}

#[test]
fn the_choosing_is_logged_with_codes_and_numbers_only() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    let mut s = replies_sim();
    ask_which(&mut s);
    settle_text(&mut s, "two");
    let mut s = replies_sim();
    ask_which(&mut s);
    s.advance(10_001);
    s.step(Input::Tick);

    let lines = log_lines(logdir.path());
    for want in [
        "[atlas-choose] n=3",
        "[atlas-choose] picked=2",
        "[atlas-choose] expired",
    ] {
        assert!(lines.contains(&want.to_string()), "{want}\nin {lines:#?}");
    }
    let all = lines.join("\n");
    assert!(!all.contains("Reply"), "a label leaked: {all}");
}

// ---- Speculative start ---------------------------------------------------------------------
//
// The speech part sends `speculative{session, seq, ts_ms, text}` when it expects the utterance to end as
// said. The runtime answers with at most one `Effect::Speculate(PlannerRequest)` per event, the request
// the planner would get if the final came now with the same words: same snapshot, `turn` index 0 with
// no last-turn lines, the session memory. It touches nothing else: no UI event, no state change, no
// planner start, no snapshot request, and it does not spend the snapshot (`latest_used` stays false,
// so the final that follows finds the very same snapshot and the port can adopt the warm process).
// Gates (all must hold): not killed or paused; state Idle or Listening; no confirmation pending; no
// local turn waiting; no planner task; not choosing; `session` is the utterance being heard
// (`speech_started`); at most 2 per session; at least 2 words; not filler, address only, a control
// word, a follow-up word or an affirmation; the words cannot be the rest of the previous command
// (`last_spoken` joins within `CONTINUE_MS`); the newest snapshot is of the app in front, unspent and
// at most 1200 ms old; and `resolve_utterance` says NeedsPlanner or NoMatch (a local action, an
// ambiguity or a control is handled locally, a planner call would be wasted). After a speculation the
// partial-triggered snapshot refreshes of that utterance stop (the snapshot must stay the same).

const PLAN_TEXT: &str = "open Notes and then type hi";

fn speculative(session: u64, seq: u32, text: &str) -> Input {
    Input::Voice(SpeechEvent::Speculative {
        session,
        seq,
        ts_ms: 0,
        text: text.into(),
    })
}

fn speculations(fx: &[Effect]) -> Vec<&PlannerRequest> {
    fx.iter()
        .filter_map(|e| {
            if let Effect::Speculate(r) = e {
                Some(r)
            } else {
                None
            }
        })
        .collect()
}

/// Speech of `session` has begun and its prefetched snapshot (taken now) is in.
fn heard(s: &mut Sim, session: u64) {
    s.step(speech_start(session));
    s.snap();
}

fn assert_not_speculated(s: &mut Sim, session: u64, seq: u32, text: &str, why: &str) {
    let fx = s.step(speculative(session, seq, text));
    assert!(speculations(&fx).is_empty(), "{why}: {fx:?}");
    assert_no_actions(&fx);
}

#[test]
fn a_speculative_event_asks_for_exactly_the_request_the_final_would_make() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    s.advance(300);
    let fx = s.step(speculative(1, 1, PLAN_TEXT));
    assert_eq!(fx.len(), 1, "one effect and nothing else: {fx:?}");
    let reqs = speculations(&fx);
    assert_eq!(reqs.len(), 1, "{fx:?}");
    let req = reqs[0];
    assert_eq!(req.msg, PLAN_TEXT);
    assert_eq!(req.model, PlannerModel::Haiku);
    assert_eq!(
        req.snapshot.id,
        s.last_snapshot.as_ref().unwrap().id,
        "the prefetched snapshot"
    );
    assert_eq!(req.turn.index, 0);
    assert!(req.turn.last_turn.is_empty(), "{:?}", req.turn);
    assert!(!req.turn.user_interacted);
}

#[test]
fn the_text_is_trimmed_and_unicode_goes_through_verbatim() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    let fx = s.step(speculative(1, 1, "  nyisd meg a leveleket 😀\n"));
    let reqs = speculations(&fx);
    assert_eq!(reqs.len(), 1, "{fx:?}");
    assert_eq!(reqs[0].msg, "nyisd meg a leveleket 😀");
}

#[test]
fn words_that_resolve_to_no_element_are_speculated_too() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    let fx = s.step(speculative(1, 1, "click the flux capacitor"));
    assert_eq!(
        speculations(&fx).len(),
        1,
        "NoMatch goes to the planner: {fx:?}"
    );
}

#[test]
fn the_final_that_follows_starts_the_planner_with_the_same_request_and_the_same_snapshot() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    s.advance(400);
    let spec = s.step(speculative(1, 1, PLAN_TEXT));
    let spec_req = speculations(&spec)[0].clone();
    s.advance(600);
    let fx = s.step(final_text(1, 3, PLAN_TEXT));
    assert!(
        snapshot_requests(&fx).is_empty(),
        "the speculation did not spend the snapshot: {fx:?}"
    );
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    assert_eq!(starts[0].msg, spec_req.msg);
    assert_eq!(starts[0].snapshot, spec_req.snapshot, "same snapshot");
    assert_eq!(starts[0].turn, spec_req.turn, "same turn info");
    assert_eq!(starts[0].model, spec_req.model);
}

#[test]
fn the_speculative_request_carries_the_session_memory_the_final_would() {
    let mut s = Sim::new();
    let pe = planner_task_that_pressed(&mut s);
    let mut fx = s.step(Input::PlannerSaidDone {
        epoch: pe,
        summary: None,
    });
    read_for_done(&mut s, &mut fx);
    s.advance(1_500);
    heard(&mut s, 2);
    let fx = s.step(speculative(2, 1, "open Safari and then type hello"));
    let req = speculations(&fx)[0].clone();
    assert!(
        !req.turn.memory.is_empty(),
        "the finished task is remembered"
    );
    let fx = s.step(final_text(2, 3, "open Safari and then type hello"));
    assert_eq!(planner_starts(&fx)[0].turn, req.turn);
}

#[test]
fn a_speculative_event_is_not_a_command_and_changes_nothing_visible() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    let epoch = s.epoch.current();
    let fx = s.step(speculative(1, 1, PLAN_TEXT));
    assert!(ui(&fx).is_empty(), "no transcript, state or say: {fx:?}");
    assert_eq!(s.epoch.current(), epoch, "no epoch bump");
    assert!(s.planner.started.is_empty());
    // Nothing is running: the next thing the user does is not affected.
    let fx = s.text("click Reply");
    assert_eq!(performs(&settled(&mut s, fx)).len(), 1);
}

/// `fx` plus the snapshot answer when the step asked for one and did not act yet.
fn settled(s: &mut Sim, mut fx: Vec<Effect>) -> Vec<Effect> {
    if !has_perform(&fx) && !snapshot_requests(&fx).is_empty() {
        fx.extend(s.snap());
    }
    fx
}

#[test]
fn no_speculation_without_the_speech_of_that_session() {
    let mut s = Sim::new();
    // Nothing heard at all, and a snapshot that is young.
    s.step(Input::Tick);
    assert_not_speculated(&mut s, 1, 1, PLAN_TEXT, "no speech start");

    let mut s = Sim::new();
    heard(&mut s, 1);
    assert_not_speculated(&mut s, 2, 1, PLAN_TEXT, "another session's speculation");
    // Control: its own session still speculates.
    let fx = s.step(speculative(1, 1, PLAN_TEXT));
    assert_eq!(speculations(&fx).len(), 1, "{fx:?}");
}

#[test]
fn no_speculation_after_the_final_of_its_utterance() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    s.step(final_text(1, 2, "Clip")); // not understood, idle again
    assert_not_speculated(&mut s, 1, 3, PLAN_TEXT, "the utterance is over");
}

#[test]
fn not_while_killed_or_paused() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    esc_esc(&mut s);
    assert_not_speculated(&mut s, 1, 1, PLAN_TEXT, "killed");

    let mut s = Sim::new();
    heard(&mut s, 1);
    s.blind(true);
    assert_not_speculated(&mut s, 1, 1, PLAN_TEXT, "paused");
}

#[test]
fn not_while_a_confirmation_waits_for_its_answer() {
    let mut s = Sim::new();
    let fx = settle_text(&mut s, "click Send");
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    heard(&mut s, 2);
    assert_not_speculated(&mut s, 2, 1, PLAN_TEXT, "a sheet is up");
}

#[test]
fn not_while_a_planner_task_runs() {
    let mut s = Sim::new();
    planner_task(&mut s);
    s.advance(100);
    s.step(speech_start(2));
    s.snap();
    assert_not_speculated(&mut s, 2, 1, PLAN_TEXT, "a task is thinking");
}

#[test]
fn not_while_badges_wait_for_a_number() {
    let mut s = replies_sim();
    ask_which(&mut s);
    heard(&mut s, 2);
    assert_not_speculated(&mut s, 2, 1, PLAN_TEXT, "choosing");
}

#[test]
fn at_least_two_words() {
    for text in ["", "   ", "\n", "open", "Notes", "  hello  ", "😀"] {
        let mut s = Sim::new();
        heard(&mut s, 1);
        assert_not_speculated(&mut s, 1, 1, text, &format!("{text:?}"));
    }
}

#[test]
fn not_for_noise_address_controls_follow_ups_or_affirmations() {
    for text in [
        "uh um",
        "hmm, uhm",
        "hey Atlas",
        "Atlas.",
        "never mind",
        "hold on",
        "no thanks",
        "do it",
        "go ahead",
        "try again",
        "carry on",
        "keep going",
        "yeah go ahead",
        "ok do it please",
        "sure, proceed",
    ] {
        let mut s = Sim::new();
        heard(&mut s, 1);
        assert_not_speculated(&mut s, 1, 1, text, &format!("{text:?}"));
    }
}

#[test]
fn not_for_what_the_grammar_runs_by_itself() {
    // A local action, one that needs a confirmation, opening an app: no planner call is wasted on them.
    for text in ["click Reply", "click send", "open Notes", "scroll down"] {
        let mut s = Sim::new();
        heard(&mut s, 1);
        assert_not_speculated(&mut s, 1, 1, text, &format!("{text:?} is local"));
    }
    // An ambiguity gets its badges, not a planner.
    let mut s = replies_sim();
    heard(&mut s, 1);
    assert_not_speculated(&mut s, 1, 1, "click Reply", "ambiguous");
}

#[test]
fn the_snapshot_must_be_young_unspent_and_of_the_app_in_front() {
    // 1200 ms old is still fine, 1201 is not.
    for (age, want) in [(0, true), (1_200, true), (1_201, false), (5_000, false)] {
        let mut s = Sim::new();
        heard(&mut s, 1); // taken at 1000
        s.advance(age);
        let fx = s.step(speculative(1, 1, PLAN_TEXT));
        assert_eq!(
            speculations(&fx).len(),
            usize::from(want),
            "age {age}: {fx:?}"
        );
    }

    // Spent by a command: the next speech's snapshot has not come yet.
    let mut s = Sim::new();
    let fx = settle_text(&mut s, "click Reply");
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    s.step(speech_start(2)); // asks for a snapshot; not answered
    assert_not_speculated(&mut s, 2, 1, PLAN_TEXT, "the newest snapshot was spent");

    // Another app came to the front since.
    let mut s = Sim::new();
    heard(&mut s, 1);
    s.step(Input::Frontmost(calc_app()));
    assert_not_speculated(
        &mut s,
        1,
        1,
        PLAN_TEXT,
        "snapshot of Mail, Calculator in front",
    );
}

#[test]
fn at_most_two_per_session_and_a_new_session_starts_over() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    let texts = [
        "open Notes and then type hi",
        "open Notes and then type hello",
        "open Notes and then type hey",
    ];
    let counts: Vec<usize> = texts
        .iter()
        .enumerate()
        .map(|(i, t)| speculations(&s.step(speculative(1, i as u32 + 1, t))).len())
        .collect();
    assert_eq!(counts, vec![1, 1, 0], "two, then no more");
    heard(&mut s, 2);
    let fx = s.step(speculative(2, 1, PLAN_TEXT));
    assert_eq!(speculations(&fx).len(), 1, "a new utterance: {fx:?}");
}

#[test]
fn the_rest_of_a_sentence_is_not_speculated_as_a_command_of_its_own() {
    // "click reply" runs; 900 ms later more speech begins: it may be the rest of that sentence (it
    // would be joined to it), so a planner call for it alone is wasted.
    for (gap, want) in [(500, false), (1_000, false), (1_001, true)] {
        let mut s = Sim::new();
        let fx = settle_voice(&mut s, 1, "click reply");
        let id = performs(&fx)[0].id;
        s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        s.advance(gap);
        heard(&mut s, 2);
        let fx = s.step(speculative(2, 1, PLAN_TEXT));
        assert_eq!(
            speculations(&fx).len(),
            usize::from(want),
            "gap {gap}: {fx:?}"
        );
    }
}

#[test]
fn after_a_speculation_the_partials_of_that_utterance_take_no_new_snapshot() {
    // Control: without a speculation an old snapshot is refreshed by a partial.
    let mut s = Sim::new();
    heard(&mut s, 1);
    s.advance(1_500);
    let fx = s.step(partial(1, 1, "open ", "Notes"));
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");

    // With one, the snapshot stays the one the speculation was made on.
    let mut s = Sim::new();
    heard(&mut s, 1);
    s.advance(500);
    assert_eq!(speculations(&s.step(speculative(1, 1, PLAN_TEXT))).len(), 1);
    s.advance(1_000);
    let fx = s.step(partial(1, 2, "open Notes and then type", " hi"));
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    assert_eq!(
        transcripts(&fx),
        vec![(
            Some(1),
            "open Notes and then type hi".to_string(),
            TranscriptStage::Partial
        )],
        "the partial still shows"
    );

    // The next utterance refreshes again.
    s.step(speech_start(2));
    s.snap();
    s.advance(1_500);
    let fx = s.step(partial(2, 1, "open ", "Notes"));
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_final_that_differs_from_the_speculation_still_runs_normally() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    assert_eq!(speculations(&s.step(speculative(1, 1, PLAN_TEXT))).len(), 1);
    let fx = s.step(final_text(1, 3, "click reply"));
    assert_eq!(
        performs(&fx).len(),
        1,
        "the grammar runs it as usual: {fx:?}"
    );
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
}

// ---- "Atlas" required before voice commands ------------------------------------------------
//
// `Input::Settings { name_required }`: changes the setting at once and emits nothing. With it on, a
// voice `Final` that does not start with the spoken name (`strip_address` removes something: "Atlas, ..",
// "hey Atlas ..", "ok atlas ..") is ignored without a trace except one log line
// `[atlas] unaddressed final ignored words=N` (a count, never the words): no transcript, no command,
// no state change, no epoch change. Exceptions: a yes / no (and the other approvals) while a
// confirmation is pending; a number while badges are up (`parse_choice`); typed commands (never voice).
// Partials, speech starts and ends are not affected. The name alone ("Atlas.") still works (it is what
// re-arms a killed Atlas). A speculation is made only for an addressed utterance.

fn name_required(s: &mut Sim, on: bool) {
    let fx = s.step(Input::Settings { name_required: on });
    assert!(fx.is_empty(), "a setting change is silent: {fx:?}");
}

#[test]
fn an_unaddressed_voice_final_is_ignored_without_a_trace() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    s.step(speech_start(1));
    s.snap();
    let epoch = s.epoch.current();
    let fx = s.step(final_text(1, 2, "click Reply"));
    assert!(fx.is_empty(), "nothing at all: {fx:?}");
    assert_eq!(s.epoch.current(), epoch);
    s.advance(100);
    let fx = s.step(Input::Tick);
    assert!(
        !has_perform(&fx) && planner_starts(&fx).is_empty(),
        "{fx:?}"
    );
    assert!(s.planner.started.is_empty());
}

#[test]
fn an_addressed_voice_final_works_as_before() {
    for text in [
        "Atlas, click Reply",
        "atlas click reply",
        "ATLAS: click Reply.",
        "hey Atlas click Reply",
        "ok Atlas, click Reply",
    ] {
        let mut s = Sim::new();
        name_required(&mut s, true);
        let fx = settle_voice(&mut s, 1, text);
        assert_eq!(performs(&fx).len(), 1, "{text:?}: {fx:?}");
        assert_eq!(performs(&fx)[0].action.action, Action::Press, "{text:?}");
    }
}

#[test]
fn a_name_that_is_only_part_of_the_words_does_not_address_atlas() {
    for text in [
        "open Atlas Maps",
        "click Reply Atlas",
        "the atlas app",
        "atlases are big",
    ] {
        let mut s = Sim::new();
        name_required(&mut s, true);
        let fx = settle_voice(&mut s, 1, text);
        assert!(
            !has_perform(&fx) && planner_starts(&fx).is_empty() && transcripts(&fx).is_empty(),
            "{text:?} is not addressed: {fx:?}"
        );
    }
}

#[test]
fn typed_commands_never_need_the_name() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    let fx = settle_text(&mut s, "click Reply");
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn turning_it_off_again_takes_effect_at_once() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    let fx = settle_voice(&mut s, 1, "click Reply");
    assert!(!has_perform(&fx), "{fx:?}");
    name_required(&mut s, false);
    let fx = settle_voice(&mut s, 3, "click Reply");
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn no_answers_a_pending_confirmation_without_the_name() {
    // An unaddressed yes does not approve; a "no" still
    // denies, and a stop still cancels.
    for word in ["no", "No."] {
        let mut s = Sim::new();
        name_required(&mut s, true);
        let fx = settle_text(&mut s, "click Send");
        assert_eq!(asks(&fx).len(), 1, "{word}: {fx:?}");
        let mut fx = say(&mut s, 5, word);
        fx.extend(s.snap());
        assert!(!has_perform(&fx), "{word}: {fx:?}");
        assert_eq!(
            closed(&fx).iter().map(|c| c.1).collect::<Vec<_>>(),
            vec![ConfirmOutcome::Denied],
            "{word}: {fx:?}"
        );
    }
}

#[test]
fn yes_with_nothing_pending_is_ignored_like_any_unaddressed_words() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    s.step(speech_start(1));
    let fx = s.step(final_text(1, 2, "yes"));
    assert!(fx.is_empty(), "{fx:?}");
}

#[test]
fn a_number_picks_a_badge_without_the_name_and_other_words_do_not() {
    let mut s = replies_sim();
    name_required(&mut s, true);
    ask_which(&mut s);
    // Other unaddressed words leave the badges up.
    s.step(speech_start(5));
    let fx = s.step(final_text(5, 2, "click Archive"));
    assert!(fx.is_empty(), "{fx:?}");
    // A number picks (the voice thread bumps the epoch on such a final first).
    let mut fx = s.step(speech_start(6));
    s.epoch.bump();
    fx.extend(s.step(final_text(6, 1, "two")));
    if !has_perform(&fx) {
        fx.extend(s.snap());
    }
    assert_eq!(
        only_perform(&fx),
        (Action::Press, Some(NodeId(3))),
        "{fx:?}"
    );
    assert_eq!(ink_removes(&fx), badge_ids(3), "{fx:?}");
}

#[test]
fn partials_and_speech_starts_are_unaffected() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    let fx = s.step(speech_start(1));
    assert_eq!(last_state(&fx), Some(UiState::Listening), "{fx:?}");
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "the prefetch still happens"
    );
    let fx = s.step(partial(1, 1, "click ", "Rep"));
    assert_eq!(
        transcripts(&fx),
        vec![(Some(1), "click Rep".to_string(), TranscriptStage::Partial)]
    );
}

#[test]
fn saying_only_the_name_still_re_arms_a_killed_atlas_and_other_words_do_not() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    esc_esc(&mut s);
    let fx = say(&mut s, 1, "click Reply");
    assert!(
        fx.iter().all(|e| !matches!(e, Effect::Ui(_))) && s.cell.killed(),
        "unaddressed words do not wake it: {fx:?}"
    );
    let fx = say(&mut s, 2, "Atlas.");
    assert_eq!(
        says(&fx),
        vec![("I'm back.".to_string(), SayKind::Say)],
        "{fx:?}"
    );
    assert!(!s.cell.killed());
}

#[test]
fn an_ignored_final_is_logged_as_a_word_count_only() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());

    let mut s = Sim::new();
    name_required(&mut s, true);
    s.step(speech_start(1));
    s.step(final_text(1, 2, "buy SECRETWORD tickets for friday"));
    let lines = log_lines(logdir.path());
    assert!(
        lines.contains(&"[atlas] unaddressed final ignored words=5".to_string()),
        "{lines:#?}"
    );
    let all = lines.join("\n");
    assert!(
        !all.contains("SECRETWORD") && !all.contains("tickets"),
        "words leaked: {all}"
    );
}

#[test]
fn no_speculation_for_unaddressed_words_and_one_for_addressed_words() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    heard(&mut s, 1);
    assert_not_speculated(&mut s, 1, 1, PLAN_TEXT, "not addressed");
    let addressed = format!("Atlas, {PLAN_TEXT}");
    let fx = s.step(speculative(1, 2, &addressed));
    let reqs = speculations(&fx);
    assert_eq!(reqs.len(), 1, "{fx:?}");
    assert_eq!(
        reqs[0].msg, addressed,
        "the words as the final will carry them"
    );
}

#[test]
fn with_the_setting_off_nothing_about_voice_changes() {
    let mut s = Sim::new();
    let fx = settle_voice(&mut s, 1, "click Reply");
    assert_eq!(
        performs(&fx).len(),
        1,
        "the default: no name needed: {fx:?}"
    );
}

// ---- What an unaddressed final may and may not do to a running task ---------------
//
// With the name required, an unaddressed voice final (a TV, a colleague) must not void a running
// planner task or an in-flight perform: no epoch bump, no cancel, nothing. The voice thread's
// forwarder honours the same rule (see `executor_tests.rs`).
// A spoken stop / cancel (what the runtime classifies as `Control::Stop` or
// `Control::Wait`) is exempt from the name: it always stops, addressed or not.

#[test]
fn an_unaddressed_final_leaves_a_running_planner_task_alone() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    s.text("open Notes and then type hi");
    s.snap();
    let pe = s.planner.started[0].epoch;
    let view = s.desk.snapshot(s.now);
    let reply = s.desk.id_of("Reply");
    let cancels = s.planner.cancels;

    let fx = say(&mut s, 1, "click Get Mail");
    assert!(fx.is_empty(), "nothing at all: {fx:?}");
    assert_eq!(s.planner.cancels, cancels, "the planner is not cancelled");
    assert_eq!(s.epoch.current(), pe, "the epoch is not bumped");

    // Its next line still counts (the planner's start spent the snapshot, so the line asks for a fresh one).
    let first = s.action_in(&view, ra(Action::Press, Some(reply)), pe);
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "the task goes on: {first:?} {fx:?}");
}

#[test]
fn an_addressed_final_still_voids_a_running_planner_task() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    s.text("open Notes and then type hi");
    s.snap();
    let pe = s.planner.started[0].epoch;
    let view = s.desk.snapshot(s.now);
    let reply = s.desk.id_of("Reply");

    let fx = say(&mut s, 1, "Atlas, click Get Mail");
    assert!(has_cancel_planner(&fx), "{fx:?}");
    assert!(s.epoch.current() > pe);
    let fx = s.action_in(&view, ra(Action::Press, Some(reply)), pe);
    assert!(fx.is_empty(), "the old line is dropped: {fx:?}");
}

#[test]
fn an_unaddressed_final_does_not_void_a_perform_in_flight() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    let id = s.run_to_perform("click Reply");
    let fx = say(&mut s, 1, "click Get Mail");
    assert!(fx.is_empty(), "{fx:?}");
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_eq!(
        receipts(&fx)[0].disposition,
        UiDisposition::DeliveredVerified,
        "not interrupted: {fx:?}"
    );
}

#[test]
fn a_spoken_stop_is_exempt_from_the_name_and_stops_a_running_planner_task() {
    for said in [
        "stop",
        "Stop.",
        "cancel",
        "stop it",
        "never mind",
        "wait",
        "hold on",
    ] {
        let mut s = Sim::new();
        name_required(&mut s, true);
        s.text("open Notes and then type hi");
        s.snap();
        let pe = s.planner.started[0].epoch;
        let fx = say(&mut s, 1, said);
        assert!(has_cancel_planner(&fx), "{said:?}: {fx:?}");
        assert!(s.epoch.current() > pe, "{said:?}: the epoch moved on");
    }
}

#[test]
fn a_spoken_stop_without_the_name_voids_a_pending_confirmation() {
    for said in ["stop", "cancel", "never mind"] {
        let mut s = Sim::new();
        name_required(&mut s, true);
        let req = s.run_to_ask("click Send");
        let fx = say(&mut s, 5, said);
        assert_eq!(
            closed(&fx),
            vec![(req.id.clone(), ConfirmOutcome::Cancelled)],
            "{said:?}: {fx:?}"
        );
    }
}

#[test]
fn only_the_stop_words_themselves_are_exempt() {
    for said in [
        "stop the music",
        "cancel my subscription",
        "please stop talking",
    ] {
        let mut s = Sim::new();
        name_required(&mut s, true);
        s.text("open Notes and then type hi");
        s.snap();
        let pe = s.planner.started[0].epoch;
        let fx = say(&mut s, 1, said);
        assert!(fx.is_empty(), "{said:?} is not a stop control: {fx:?}");
        assert_eq!(s.epoch.current(), pe, "{said:?}");
        assert_eq!(s.planner.cancels, 0, "{said:?}");
    }
}

// ---- Approval needs the name, continuations, speculation available --
//
// With the name required, an unaddressed yes / affirmation / "<verb> it" does NOT approve a pending
// confirmation (a TV's "yeah" must not send a mail): it is ignored like any unaddressed words and the
// sheet stays up. Approval needs the name ("Atlas, yes"). An unaddressed "no", and the stop words,
// still deny / cancel; badge numbers stay exempt.
// With the setting off nothing changes.
//
// With the name required an unaddressed final is ignored even when it would join an addressed `last_spoken`:
// no effects, no cancel, no bump, the planner message unchanged. The user says the rest
// again with the name. With the setting off the join is unchanged.
//
// `Input::SpeculationAvailable(bool)` (default: true) tells the runtime whether a speculation can
// happen at all (the setting is on and the planner is `claude`). Silent. With `false` the runtime emits
// no `Effect::Speculate` and the near-speech-end snapshot refresh is NOT suppressed (it exists only to
// keep a speculation's snapshot unchanged). Also with it available: once a partial of the utterance
// differs from the speculated text, the speculation is moot and refreshes resume for that session.

fn pending_sheet(s: &mut Sim) -> ConfirmRequest {
    s.run_to_ask("click Send")
}

#[test]
fn an_unaddressed_yes_does_not_approve_a_pending_confirmation() {
    for word in [
        "yes",
        "Yes.",
        "yeah",
        "yeah go ahead",
        "okay",
        "ok do it please",
        "send it",
        "do it",
    ] {
        let mut s = Sim::new();
        name_required(&mut s, true);
        let req = pending_sheet(&mut s);
        let mut fx = say(&mut s, 5, word);
        fx.extend(s.snap());
        assert!(!has_perform(&fx), "{word:?}: {fx:?}");
        assert!(closed(&fx).is_empty(), "{word:?}: {fx:?}");
        assert!(
            s.rt.is_pending(&req.id, s.now),
            "{word:?}: the sheet is still up"
        );
        assert!(transcripts(&fx).is_empty(), "{word:?}: {fx:?}");
    }
}

#[test]
fn an_addressed_yes_approves() {
    for word in ["Atlas, yes", "hey Atlas, yes", "ok Atlas. Yes!"] {
        let mut s = Sim::new();
        name_required(&mut s, true);
        pending_sheet(&mut s);
        let mut fx = say(&mut s, 5, word);
        fx.extend(s.snap());
        assert_eq!(performs(&fx).len(), 1, "{word:?}: {fx:?}");
    }
}

#[test]
fn the_other_approval_phrases_approve_when_addressed_too() {
    // Today (name off too) "Atlas, yeah go ahead" is read as a new command that cancels the sheet,
    // because the affirmation check sees the name: approval by name must see through it.
    for word in [
        "Atlas, yeah go ahead",
        "Atlas, send it",
        "ok Atlas, okay",
        "hey Atlas, do it please",
    ] {
        let mut s = Sim::new();
        name_required(&mut s, true);
        pending_sheet(&mut s);
        let mut fx = say(&mut s, 5, word);
        fx.extend(s.snap());
        assert_eq!(performs(&fx).len(), 1, "{word:?}: {fx:?}");
    }
}

#[test]
fn a_yes_is_still_ignored_after_an_unaddressed_one_and_then_approved_by_name() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    let req = pending_sheet(&mut s);
    say(&mut s, 5, "yes");
    s.snap();
    assert!(s.rt.is_pending(&req.id, s.now));
    let mut fx = say(&mut s, 6, "Atlas, yes");
    fx.extend(s.snap());
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn with_the_setting_off_an_unaddressed_yes_still_approves() {
    for word in ["yes", "yeah go ahead", "send it"] {
        let mut s = Sim::new();
        pending_sheet(&mut s);
        let mut fx = say(&mut s, 5, word);
        fx.extend(s.snap());
        assert_eq!(performs(&fx).len(), 1, "{word:?}: {fx:?}");
    }
}

#[test]
fn an_unaddressed_no_and_stop_still_deny_and_cancel_the_sheet() {
    for (word, outcome) in [
        ("no", ConfirmOutcome::Denied),
        ("stop", ConfirmOutcome::Cancelled),
        ("cancel", ConfirmOutcome::Cancelled),
    ] {
        let mut s = Sim::new();
        name_required(&mut s, true);
        let req = pending_sheet(&mut s);
        let fx = say(&mut s, 5, word);
        assert_eq!(
            closed(&fx),
            vec![(req.id.clone(), outcome)],
            "{word}: {fx:?}"
        );
    }
}

#[test]
fn the_rest_of_an_addressed_sentence_is_ignored_without_the_name() {
    // With the name required nothing unaddressed is ever joined (the user says the rest
    // again with the name). Within CONTINUE_MS of the final it would have joined.
    for gap in [300, 1_000] {
        let mut s = Sim::new();
        name_required(&mut s, true);
        say(&mut s, 1, "Atlas, write a mail to Anna");
        s.snap();
        let (started, epoch, cancels) = (
            s.planner.started.clone(),
            s.epoch.current(),
            s.planner.cancels,
        );
        s.advance(gap);
        s.step(speech_start(2));
        let fx = s.step(final_text(2, 1, "about the meeting"));
        assert!(fx.is_empty(), "gap {gap}: no effects at all: {fx:?}");
        let fx = s.snap();
        assert!(
            planner_starts(&fx).is_empty() && !has_perform(&fx),
            "gap {gap}: {fx:?}"
        );
        assert_eq!(
            s.planner.started, started,
            "gap {gap}: planner message unchanged"
        );
        assert_eq!(s.planner.cancels, cancels, "gap {gap}: nothing cancelled");
        assert_eq!(s.epoch.current(), epoch, "gap {gap}: no bump");
    }
}

#[test]
fn colleague_speech_after_an_addressed_command_never_restarts_the_planner() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    say(&mut s, 1, "Atlas, write a mail to Anna");
    s.snap();
    let (started, epoch) = (s.planner.started.clone(), s.epoch.current());
    // Several unaddressed finals in a row, each within CONTINUE_MS of the addressed command.
    for session in 2..5u64 {
        s.advance(250);
        s.step(speech_start(session));
        let fx = s.step(final_text(session, 1, "about the meeting"));
        assert!(fx.is_empty(), "session {session}: {fx:?}");
        let fx = s.snap();
        assert!(planner_starts(&fx).is_empty(), "session {session}: {fx:?}");
    }
    assert_eq!(s.planner.started, started);
    assert_eq!(s.planner.cancels, 0);
    assert_eq!(s.epoch.current(), epoch);
}

#[test]
fn the_rest_of_an_already_performed_command_is_ignored_too() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    let fx = settle_voice(&mut s, 1, "Atlas, click Reply");
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let epoch = s.epoch.current();
    s.advance(300);
    s.step(speech_start(2));
    let fx = s.step(final_text(2, 1, "about the meeting"));
    assert!(fx.is_empty(), "{fx:?}");
    let fx = s.snap();
    assert!(
        planner_starts(&fx).is_empty() && !has_perform(&fx),
        "{fx:?}"
    );
    assert!(s.planner.started.is_empty(), "no planner turn for it");
    assert_eq!(s.epoch.current(), epoch);
}

#[test]
fn the_rest_of_a_sentence_leaves_a_pending_confirmation_pending() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    let fx = settle_voice(&mut s, 1, "Atlas, click Send");
    let req = asks(&fx).first().cloned().expect("the sheet is up");
    s.advance(300);
    s.step(speech_start(2));
    let fx = s.step(final_text(2, 1, "about the meeting"));
    assert!(fx.is_empty(), "{fx:?}");
    assert!(closed(&fx).is_empty());
    assert!(s.rt.is_pending(&req.id, s.now), "the sheet is still up");
}

#[test]
fn an_unaddressed_final_that_is_not_a_continuation_is_still_ignored() {
    // Too late.
    let mut s = Sim::new();
    name_required(&mut s, true);
    say(&mut s, 1, "Atlas, write a mail to Anna");
    s.snap();
    let started = s.planner.started.len();
    s.advance(1_001);
    let mut fx = say(&mut s, 2, "about the meeting");
    fx.extend(s.snap());
    assert_eq!(s.planner.started.len(), started, "{fx:?}");
    assert!(transcripts(&fx).is_empty(), "{fx:?}");

    // On time, but a whole command of its own (a TV saying "click Get Mail").
    let mut s = Sim::new();
    name_required(&mut s, true);
    say(&mut s, 1, "Atlas, write a mail to Anna");
    s.snap();
    let started = s.planner.started.len();
    s.advance(300);
    let mut fx = say(&mut s, 2, "click Get Mail");
    fx.extend(s.snap());
    assert_eq!(s.planner.started.len(), started, "{fx:?}");
    assert!(!has_perform(&fx) && !has_cancel_planner(&fx), "{fx:?}");
    assert!(transcripts(&fx).is_empty(), "{fx:?}");

    // On time, but its speech start was never seen.
    let mut s = Sim::new();
    name_required(&mut s, true);
    say(&mut s, 1, "Atlas, write a mail to Anna");
    s.snap();
    let started = s.planner.started.len();
    s.advance(300);
    let fx = s.step(final_text(2, 1, "about the meeting"));
    assert!(fx.is_empty(), "{fx:?}");
    assert_eq!(s.planner.started.len(), started);

    // On time, but something else was commanded in between.
    let mut s = Sim::new();
    name_required(&mut s, true);
    say(&mut s, 1, "Atlas, write a mail to Anna");
    s.snap();
    s.text("click Reply");
    s.snap();
    let started = s.planner.started.len();
    s.advance(300);
    let mut fx = say(&mut s, 2, "about the meeting");
    fx.extend(s.snap());
    assert_eq!(s.planner.started.len(), started, "{fx:?}");
    assert!(transcripts(&fx).is_empty(), "{fx:?}");
}

#[test]
fn without_the_setting_the_rest_of_a_sentence_joins_as_before() {
    let mut s = Sim::new();
    say(&mut s, 1, "write a mail to Anna");
    s.snap();
    s.advance(300);
    say(&mut s, 2, "about the meeting");
    s.snap();
    assert!(s
        .planner
        .started
        .last()
        .is_some_and(|r| r.msg.contains("write a mail to Anna about the meeting")));
}

#[test]
fn with_speculation_unavailable_none_is_made_and_the_snapshot_refresh_is_not_suppressed() {
    let mut s = Sim::new();
    let fx = s.step(Input::SpeculationAvailable(false));
    assert!(fx.is_empty(), "silent: {fx:?}");
    heard(&mut s, 1);
    s.advance(500);
    assert_not_speculated(&mut s, 1, 1, PLAN_TEXT, "speculation is unavailable");
    // The speculative event does not switch the partial refreshes off for the utterance.
    s.advance(1_000);
    let fx = s.step(partial(1, 2, "open Notes and then type", " hi"));
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "the old snapshot is refreshed so the final can act at once: {fx:?}"
    );
}

#[test]
fn speculation_can_be_made_available_again() {
    let mut s = Sim::new();
    s.step(Input::SpeculationAvailable(false));
    s.step(Input::SpeculationAvailable(true));
    heard(&mut s, 1);
    s.advance(500);
    assert_eq!(speculations(&s.step(speculative(1, 1, PLAN_TEXT))).len(), 1);
    s.advance(1_000);
    let fx = s.step(partial(1, 2, "open Notes and then type", " hi"));
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
}

#[test]
fn a_partial_that_differs_from_the_speculated_text_resumes_the_refreshes() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    s.advance(500);
    assert_eq!(speculations(&s.step(speculative(1, 1, PLAN_TEXT))).len(), 1);
    s.advance(1_000);
    // The user kept talking: the speculated words are not what will be said.
    let fx = s.step(partial(1, 2, "open Notes and then type hi and", " save it"));
    assert_eq!(
        snapshot_requests(&fx).len(),
        1,
        "the speculation is moot: refresh for the real final: {fx:?}"
    );
    assert_eq!(
        transcripts(&fx),
        vec![(
            Some(1),
            "open Notes and then type hi and save it".to_string(),
            TranscriptStage::Partial
        )]
    );
}

#[test]
fn a_partial_that_matches_the_speculated_text_keeps_the_snapshot_still() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    s.advance(500);
    assert_eq!(speculations(&s.step(speculative(1, 1, PLAN_TEXT))).len(), 1);
    s.advance(1_000);
    // However the words are split between committed and tentative; surrounding blanks do not count.
    for (c, t) in [
        ("open Notes and then type hi", ""),
        ("open Notes and then ", "type hi"),
        (" open Notes and then type hi ", ""),
    ] {
        let fx = s.step(partial(1, 2, c, t));
        assert!(snapshot_requests(&fx).is_empty(), "{c:?}+{t:?}: {fx:?}");
    }
}

#[test]
fn the_refreshes_of_the_next_utterance_are_independent_of_the_last_speculation() {
    let mut s = Sim::new();
    heard(&mut s, 1);
    s.advance(500);
    s.step(speculative(1, 1, PLAN_TEXT));
    s.step(speech_start(2));
    s.snap();
    s.advance(1_500);
    let fx = s.step(partial(2, 1, "open ", "Notes"));
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
}

// ---- Round K ------------------------------------------------------------------------------------
//
// `approval_verb_matches(text, &ConfirmRequest) -> bool` (runtime.rs, `pub`): whether `text`, said
// while `req` is the pending confirmation, approves it. The spoken address is looked through; "please"
// and "now" do not count. True for the generic phrases (every word an affirmation word, a set that now
// includes "and": "go ahead and do it", "yes do it", "do it", "okay", "confirm") and for "<verb> it"
// with a generic verb ("confirm it", "approve it"), or with a verb that names what the sheet asks: the
// sheet's `summary` words and its `detail` lemma, through these groups: send/resend, post/publish,
// submit, delete/remove/trash/"empty trash", pay/buy/purchase, merge, transfer, deploy. A verb of
// another group ("delete it" over a Send sheet) is no approval: the words are a new command (they
// cancel the sheet). Applies with and without the name required. The runtime uses it
// instead of the any-verb `is_approval_phrase`.

fn sheet(summary: &str, detail: Option<&str>) -> ConfirmRequest {
    ConfirmRequest {
        id: "c1".into(),
        summary: summary.into(),
        app: "Mail".into(),
        reason: if detail.is_some() {
            "lexicon"
        } else {
            "unknown_target"
        }
        .into(),
        detail: detail.map(str::to_string),
        expires_at_ms: 0,
        rect: None,
    }
}

#[test]
fn generic_phrases_approve_any_sheet() {
    for req in [
        sheet(r#"Press "Send""#, Some("send")),
        sheet(r#"Press "Delete""#, Some("delete")),
        sheet("Press cmd+Return", None),
    ] {
        for text in [
            "do it",
            "Do it.",
            "confirm it",
            "approve it",
            "yes",
            "yes do it",
            "yeah go ahead",
            "go ahead",
            "go ahead and do it",
            "Go ahead and do it, please.",
            "okay",
            "Atlas, go ahead and do it",
            "hey Atlas, approve it",
        ] {
            assert!(
                approval_verb_matches(text, &req),
                "{text:?} approves {:?}",
                req.summary
            );
        }
    }
}

#[test]
fn a_verb_that_names_the_pending_action_approves() {
    for (req, said) in [
        (
            sheet(r#"Press "Send""#, Some("send")),
            vec!["send it", "Send it.", "please send it", "Atlas, send it"],
        ),
        (sheet(r#"Press "Send""#, None), vec!["send it"]),
        (
            sheet(r#"Press "Delete""#, Some("delete")),
            vec!["delete it", "remove it"],
        ),
        (
            sheet(r#"Press "Empty Trash""#, Some("empty trash")),
            vec!["delete it", "remove it"],
        ),
        (sheet(r#"Press "Pay now""#, Some("pay")), vec!["pay it"]),
        (sheet(r#"Press "Buy""#, Some("buy")), vec!["buy it"]),
        (
            sheet(r#"Press "Submit""#, Some("submit")),
            vec!["submit it"],
        ),
        (sheet(r#"Press "Post""#, Some("post")), vec!["post it"]),
    ] {
        for text in said {
            assert!(
                approval_verb_matches(text, &req),
                "{text:?} approves {:?}",
                req.summary
            );
        }
    }
}

#[test]
fn a_verb_of_another_action_does_not_approve() {
    for (req, said) in [
        (
            sheet(r#"Press "Send""#, Some("send")),
            vec![
                "delete it",
                "remove it",
                "post it",
                "submit it",
                "pay it",
                "buy it",
                "publish it",
                "Atlas, delete it",
            ],
        ),
        (
            sheet(r#"Press "Delete""#, Some("delete")),
            vec!["send it", "post it", "pay it"],
        ),
        (
            sheet(r#"Press "Empty Trash""#, Some("empty trash")),
            vec!["send it", "pay it"],
        ),
        (
            sheet(r#"Press "Pay now""#, Some("pay")),
            vec!["send it", "delete it", "post it"],
        ),
        (
            sheet(r#"Press "Submit""#, Some("submit")),
            vec!["post it", "delete it", "send it"],
        ),
        (
            sheet(r#"Press "Post""#, Some("post")),
            vec!["submit it", "delete it", "send it"],
        ),
        // A sheet that says nothing about its verb accepts only the generic words.
        (
            sheet("Press cmd+Return", None),
            vec!["send it", "delete it", "pay it"],
        ),
    ] {
        for text in said {
            assert!(
                !approval_verb_matches(text, &req),
                "{text:?} must not approve {:?}",
                req.summary
            );
        }
    }
}

#[test]
fn other_words_are_no_approval() {
    let req = sheet(r#"Press "Send""#, Some("send"));
    for text in [
        "send it to John",
        "click send",
        "send",
        "delete the mail",
        "it",
        "",
        "no",
        "stop",
        "send it again later",
    ] {
        assert!(!approval_verb_matches(text, &req), "{text:?}");
    }
}

#[test]
fn a_mismatched_verb_is_a_new_command_that_cancels_the_sheet() {
    for (text, name_required_on) in [
        ("delete it", false),
        ("Atlas, delete it", false),
        ("Atlas, delete it", true),
    ] {
        let mut s = Sim::new();
        name_required(&mut s, name_required_on);
        let req = s.run_to_ask("click Send");
        let mut fx = say(&mut s, 5, text);
        fx.extend(s.snap());
        assert!(
            !has_perform(&fx),
            "{text:?}: the Send was not approved: {fx:?}"
        );
        assert_eq!(
            closed(&fx),
            vec![(req.id.clone(), ConfirmOutcome::Cancelled)],
            "{text:?} (name required {name_required_on}): {fx:?}"
        );
    }
}

#[test]
fn the_matching_and_generic_phrases_approve_through_the_runtime() {
    for (text, name_required_on) in [
        ("send it", false),
        ("go ahead and do it", false),
        ("yes do it", false),
        ("Atlas, send it", true),
        ("Atlas, go ahead and do it", true),
    ] {
        let mut s = Sim::new();
        name_required(&mut s, name_required_on);
        s.run_to_ask("click Send");
        let mut fx = say(&mut s, 5, text);
        fx.extend(s.snap());
        assert_eq!(performs(&fx).len(), 1, "{text:?}: {fx:?}");
    }
}

#[test]
fn an_unaddressed_mismatched_verb_with_the_name_required_is_just_ignored() {
    let mut s = Sim::new();
    name_required(&mut s, true);
    let req = s.run_to_ask("click Send");
    let mut fx = say(&mut s, 5, "delete it");
    fx.extend(s.snap());
    assert!(closed(&fx).is_empty() && !has_perform(&fx), "{fx:?}");
    assert!(s.rt.is_pending(&req.id, s.now));
}

// After a speculation the hold on partial-triggered snapshot refreshes ends only when a later
// partial has MORE words than the speculated text, or other words in the common prefix. Words are
// lower-cased, stripped of leading and trailing punctuation and split on whitespace, so "Open Notes."
// is the speculated "open Notes" again; a shorter partial (a prefix of it) keeps the hold too.

#[test]
fn case_punctuation_and_spacing_do_not_end_the_hold() {
    for (c, t) in [
        ("Open notes and then type hi.", ""),
        ("OPEN   notes AND then type, hi!", ""),
        ("open Notes and then type", " hi."),
        ("\"open Notes and then type hi\"", ""),
    ] {
        let mut s = Sim::new();
        heard(&mut s, 1);
        s.advance(500);
        assert_eq!(speculations(&s.step(speculative(1, 1, PLAN_TEXT))).len(), 1);
        s.advance(1_000);
        let fx = s.step(partial(1, 2, c, t));
        assert!(snapshot_requests(&fx).is_empty(), "{c:?}+{t:?}: {fx:?}");
    }
}

#[test]
fn a_shorter_partial_that_is_a_prefix_keeps_the_hold() {
    for (c, t) in [
        ("open Notes and", ""),
        ("Open", " notes"),
        ("open Notes and then type", ""),
    ] {
        let mut s = Sim::new();
        heard(&mut s, 1);
        s.advance(500);
        assert_eq!(speculations(&s.step(speculative(1, 1, PLAN_TEXT))).len(), 1);
        s.advance(1_000);
        let fx = s.step(partial(1, 2, c, t));
        assert!(snapshot_requests(&fx).is_empty(), "{c:?}+{t:?}: {fx:?}");
    }
}

#[test]
fn more_words_or_other_words_in_the_common_prefix_end_the_hold() {
    for (c, t) in [
        ("open Notes and then type hi", " there"),
        ("Open Notes and then type hi and save it", ""),
        ("open Mail and then type hi", ""),
        ("open Notes and then write hi", ""),
        // A shorter partial that already differs.
        ("open Mail", ""),
    ] {
        let mut s = Sim::new();
        heard(&mut s, 1);
        s.advance(500);
        assert_eq!(speculations(&s.step(speculative(1, 1, PLAN_TEXT))).len(), 1);
        s.advance(1_000);
        let fx = s.step(partial(1, 2, c, t));
        assert_eq!(snapshot_requests(&fx).len(), 1, "{c:?}+{t:?}: {fx:?}");
    }
}

// `final_is_a_command` looks through the spoken address when it asks for an affirmation, so
// "Atlas, okay" / "Atlas, go ahead" are no new command: the voice thread does not bump the epoch for
// them and the runtime does not speculate on them.

#[test]
fn an_addressed_affirmation_is_no_command() {
    for text in [
        "Atlas, okay",
        "Atlas, go ahead",
        "hey Atlas, yeah go ahead",
        "ok Atlas, do it please",
        "Atlas, yes",
        "Atlas, go ahead and do it",
    ] {
        assert!(!final_is_a_command(text), "{text:?}");
    }
    for text in [
        "Atlas, click Reply",
        "okay click Reply",
        "Atlas, okay thanks a lot",
        "go ahead and open Mail",
    ] {
        assert!(final_is_a_command(text), "{text:?}");
    }
}

#[test]
fn no_speculation_for_an_addressed_affirmation() {
    for on in [false, true] {
        let mut s = Sim::new();
        name_required(&mut s, on);
        heard(&mut s, 1);
        assert_not_speculated(&mut s, 1, 1, "Atlas, go ahead", "an addressed affirmation");
        assert_not_speculated(&mut s, 1, 2, "Atlas, okay", "an addressed affirmation");
    }
}

// ---- Round L ------------------------------------------------------------------------------------
//
// "and" joined the affirmation words (so "go ahead and do it" approves) but it and "it" say nothing
// alone: a final made only of "it" / "and" ("And.", "and it", "it.") approves nothing, with or without
// the name (`is_affirmation` is false when every word is "it" or "and"; it is private, so it is
// pinned through the runtime and `approval_verb_matches`). Whatever such words do instead (a new command
// that cancels the sheet, or being ignored) is not asserted: only that the sheet is not approved.
//
// The verb match ignores a sheet that says the opposite. When a negating word comes BEFORE the
// matching verb in the sheet's `summary` words (don, don't / dont, not, undo, cancel, never, no: "Don't
// Send", "Undo Send", "Cancel Send", "Do not send"), "<verb> it" does not approve it (a mismatch like
// any other: the words are a new command and the sheet is cancelled). The generic phrases ("yes", "do
// it", "go ahead and do it") still approve it: the user confirms what the sheet shows. Words are whole
// tokens ("Send Notes" has no "no").

fn sheet_sim(label: &str, name_required_on: bool) -> (Sim, ConfirmRequest) {
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[("AXButton", label), ("AXButton", "Get Mail")]);
    name_required(&mut s, name_required_on);
    let req = s.run_to_ask(&format!("click {label}"));
    (s, req)
}

fn assert_not_approved(fx: &[Effect], what: &str) {
    assert!(!has_perform(fx), "{what}: {fx:?}");
    assert!(
        closed(fx)
            .iter()
            .all(|(_, outcome)| *outcome != ConfirmOutcome::Approved),
        "{what}: {fx:?}"
    );
}

#[test]
fn it_and_and_alone_approve_no_sheet() {
    for label in ["Send", "Delete"] {
        for (text, on) in [
            ("And.", false),
            ("and", false),
            ("it", false),
            ("and it", false),
            ("it.", false),
            ("And it.", false),
            ("Atlas, and", true),
            ("Atlas, it", true),
            ("hey Atlas, and it", true),
        ] {
            let (mut s, _req) = sheet_sim(label, on);
            let mut fx = say(&mut s, 5, text);
            fx.extend(s.snap());
            assert_not_approved(&fx, &format!("{text:?} over a {label} sheet (name {on})"));
        }
    }
}

#[test]
fn the_phrases_with_and_still_approve() {
    for (text, on) in [
        ("go ahead and do it", false),
        ("yes do it", false),
        ("Atlas, go ahead and do it", true),
    ] {
        let (mut s, _req) = sheet_sim("Send", on);
        let mut fx = say(&mut s, 5, text);
        fx.extend(s.snap());
        assert_eq!(performs(&fx).len(), 1, "{text:?}: {fx:?}");
    }
}

#[test]
fn the_helper_agrees() {
    let req = sheet(r#"Press "Send""#, Some("send"));
    for text in [
        "and",
        "And.",
        "it",
        "it.",
        "and it",
        "Atlas, and",
        "and and",
    ] {
        assert!(!approval_verb_matches(text, &req), "{text:?}");
    }
}

#[test]
fn a_negating_label_is_not_approved_by_its_verb() {
    for summary in [
        r#"Press "Don't Send""#,
        r#"Press "Dont Send""#,
        r#"Press "Undo Send""#,
        r#"Press "Cancel Send""#,
        r#"Press "Do not send""#,
        r#"Press "Never send""#,
        r#"Press "No Send""#,
    ] {
        let req = sheet(summary, Some("send"));
        for text in ["send it", "Send it.", "please send it", "Atlas, send it"] {
            assert!(
                !approval_verb_matches(text, &req),
                "{text:?} over {summary}"
            );
        }
        for text in [
            "yes",
            "do it",
            "go ahead and do it",
            "Atlas, yes",
            "confirm it",
        ] {
            assert!(approval_verb_matches(text, &req), "{text:?} over {summary}");
        }
    }
    // The other groups too.
    let req = sheet(r#"Press "Cancel Delete""#, Some("delete"));
    assert!(!approval_verb_matches("delete it", &req));
    assert!(!approval_verb_matches("remove it", &req));
    assert!(approval_verb_matches("do it", &req));
}

#[test]
fn whole_words_only_and_only_before_the_verb() {
    for summary in [
        r#"Press "Send Notes""#,
        r#"Press "Send Notification""#,
        r#"Press "Send""#,
        r#"Press "Send Cancel Notice""#,
    ] {
        let req = sheet(summary, Some("send"));
        assert!(approval_verb_matches("send it", &req), "{summary}");
    }
}

#[test]
fn a_negating_sheet_through_the_runtime() {
    for (label, on) in [
        ("Undo Send", false),
        ("Cancel Send", false),
        ("Undo Send", true),
    ] {
        // "send it" is a mismatch: the sheet is cancelled, not approved.
        let (mut s, req) = sheet_sim(label, on);
        let text = if on { "Atlas, send it" } else { "send it" };
        let mut fx = say(&mut s, 5, text);
        fx.extend(s.snap());
        assert_not_approved(&fx, &format!("{text:?} over {label}"));
        assert_eq!(
            closed(&fx),
            vec![(req.id.clone(), ConfirmOutcome::Cancelled)],
            "{text:?} over {label}: {fx:?}"
        );
        // A generic yes confirms what the sheet shows.
        let (mut s, _req) = sheet_sim(label, on);
        let text = if on { "Atlas, yes" } else { "yes" };
        let mut fx = say(&mut s, 5, text);
        fx.extend(s.snap());
        assert_eq!(performs(&fx).len(), 1, "{text:?} over {label}: {fx:?}");
    }
}

// ---------------------------------------------------------------------------
// A confirmation or a refusal left no trace in `atlas.log`, so a
// "Delete" press that asked, was denied by the user's own "no", timed out or was refused looked like a
// silent no-op after the fact. Codes only, like the other `[atlas]` lines (no label, no words):
// - `[atlas] confirm asked reason=<code>`: when a sheet is raised (`lexicon`, `key_combo`, ...);
// - `[atlas] confirm approved|denied|expired|voided`: how it ended (answered yes, answered no or said
//   no, ran out of time, cancelled by a new command, a stop or a kill);
// - `[atlas] refused <reason>`: when a command or a planner line ends with a refusal code
//   (`blocked_denied_app`, `stale_target`, `use_spotlight` ...), the receipt's reason, never the hint
//   the planner is told.
// ---------------------------------------------------------------------------

/// A Mail with one button whose label carries a word that must never reach the log.
fn secret_send_sim() -> Sim {
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[("AXButton", "Send SECRETLABEL"), ("AXButton", "Reply")]);
    s
}

/// A fresh log dir for one test body (the caller holds `LOG_LOCK`).
fn fresh_log_dir() -> tempfile::TempDir {
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());
    logdir
}

fn assert_no_label_in(lines: &[String]) {
    let all = lines.join("\n").to_lowercase();
    assert!(!all.contains("secretlabel"), "a label leaked: {all}");
}

fn assert_logged(dir: &std::path::Path, want: &str) {
    let lines = log_lines(dir);
    assert!(lines.contains(&want.to_string()), "{want}\nin {lines:#?}");
    assert_no_label_in(&lines);
}

#[test]
fn a_confirmation_that_is_asked_leaves_a_line_with_the_reason_code_only() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = fresh_log_dir();
    let mut s = secret_send_sim();
    s.run_to_ask("click send secretlabel");
    assert_logged(dir.path(), "[atlas] confirm asked reason=lexicon");
}

#[test]
fn the_key_combo_that_sends_is_asked_about_for_its_own_reason() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = fresh_log_dir();
    let mut s = Sim::new();
    let send_key = KeyCombo {
        key: "return".into(),
        cmd: true,
        ..KeyCombo::default()
    };
    s.do_action(ra(Action::Key(send_key), None));
    let fx = s.snap();
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    assert_logged(dir.path(), "[atlas] confirm asked reason=key_combo");
}

#[test]
fn an_approved_confirmation_is_logged_as_approved() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = fresh_log_dir();
    let mut s = secret_send_sim();
    let req = s.run_to_ask("click send secretlabel");
    let fx = approve(&mut s, &req.id);
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
    assert_logged(dir.path(), "[atlas] confirm approved");
}

#[test]
fn a_denied_confirmation_is_logged_as_denied_whether_the_button_or_the_voice_said_no() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // The sheet's Deny button.
    let dir = fresh_log_dir();
    let mut s = secret_send_sim();
    let req = s.run_to_ask("click send secretlabel");
    let fx = s.confirm(&req.id, ConfirmAnswer::Deny);
    assert_eq!(closed(&fx), vec![(req.id.clone(), ConfirmOutcome::Denied)]);
    assert_logged(dir.path(), "[atlas] confirm denied");

    // The words "no" (typed or spoken).
    let dir = fresh_log_dir();
    let mut s = secret_send_sim();
    let req = s.run_to_ask("click send secretlabel");
    let fx = s.step(Input::Text("no".into()));
    assert_eq!(closed(&fx), vec![(req.id.clone(), ConfirmOutcome::Denied)]);
    assert_logged(dir.path(), "[atlas] confirm denied");
}

#[test]
fn a_confirmation_that_ran_out_of_time_is_logged_as_expired() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = fresh_log_dir();
    let mut s = secret_send_sim();
    let req = s.run_to_ask("click send secretlabel");
    s.advance(CONFIRM_TTL_MS + 1);
    let fx = s.step(Input::Tick);
    assert_eq!(closed(&fx), vec![(req.id.clone(), ConfirmOutcome::Expired)]);
    assert_logged(dir.path(), "[atlas] confirm expired");
}

#[test]
fn a_confirmation_cancelled_by_a_new_command_is_logged_as_voided() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = fresh_log_dir();
    let mut s = secret_send_sim();
    let req = s.run_to_ask("click send secretlabel");
    let fx = s.text("click reply");
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Cancelled)],
        "{fx:?}"
    );
    assert_logged(dir.path(), "[atlas] confirm voided");
}

#[test]
fn a_confirmation_cancelled_by_a_stop_is_logged_as_voided() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = fresh_log_dir();
    let mut s = secret_send_sim();
    let req = s.run_to_ask("click send secretlabel");
    let fx = s.text("stop");
    assert_eq!(
        closed(&fx),
        vec![(req.id.clone(), ConfirmOutcome::Cancelled)],
        "{fx:?}"
    );
    assert_logged(dir.path(), "[atlas] confirm voided");
}

#[test]
fn a_refused_local_command_leaves_a_line_with_the_reason_code() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = fresh_log_dir();
    let mut p = AppPolicy::default();
    p.deny(MAIL_BUNDLE);
    let mut s = Sim::with_policy(p);
    let fx = s.text("click Reply");
    one_not_delivered(&fx, "blocked_denied_app");
    assert_logged(dir.path(), "[atlas] refused blocked_denied_app");
}

#[test]
fn a_refused_planner_line_leaves_a_line_with_the_reason_code() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = fresh_log_dir();
    let mut s = Sim::new();
    planner_task(&mut s);
    // A node that is not on the screen.
    s.do_action(ra(Action::Press, Some(NodeId(9_999))));
    let fx = s.snap();
    one_not_delivered(&fx, "stale_target");
    assert_logged(dir.path(), "[atlas] refused stale_target");
}

#[test]
fn a_refusal_with_a_hint_logs_the_code_not_the_hint() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = fresh_log_dir();
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let fx = planner_key_fx(&mut s, space_with_cmd(), pe);
    assert!(!has_perform(&fx), "{fx:?}");
    assert_logged(dir.path(), "[atlas] refused use_spotlight");
    assert!(
        !log_lines(dir.path())
            .iter()
            .any(|l| l.contains("refused use spotlight")),
        "the planner's hint is not a code"
    );
}

// ---------------------------------------------------------------------------
// A game task was stopped at 25 turns while it was still playing.
// 25 stays the cap of a task that is not progressing; a task may go on up to 80 turns while EACH of its
// last 3 planner turns performed at least one DELIVERED action. The message keeps its shape, with the
// number of turns that ran. (`a_task_ends_after_25_planner_turns` above: turns that
// perform nothing, unchanged.)
// ---------------------------------------------------------------------------

/// The current turn presses Reply and gets the receipt `d`/`v`.
fn turn_press(s: &mut Sim, pe: Epoch, d: Delivery, v: VerifyOutcome) {
    let id = planner_press(s, "Reply", pe);
    s.deliver(id, d, v);
}

/// The current turn ends; returns the effects of the replan and of the screen it asked for.
fn turn_end(s: &mut Sim, pe: Epoch) -> Vec<Effect> {
    let mut fx = s.step(Input::PlannerReplan { epoch: pe });
    if !snapshot_requests(&fx).is_empty() {
        fx.extend(s.snap());
    }
    fx
}

/// Runs turns `from..` while `acts(turn)` says whether that turn performs a delivered press, until the
/// task ends or turn `until` has been started. Returns the last turn started and the effects of the
/// end, if it ended.
fn play(
    s: &mut Sim,
    pe: Epoch,
    until: u32,
    acts: impl Fn(u32) -> bool,
) -> (u32, Option<Vec<Effect>>) {
    let mut turn = s.planner.started.last().unwrap().turn.index;
    while turn < until {
        if acts(turn) {
            // Both delivered dispositions, verified and not.
            let v = if turn.is_multiple_of(2) {
                VerifyOutcome::Verified
            } else {
                VerifyOutcome::NoEvidence
            };
            turn_press(s, pe, Delivery::Sent, v);
        }
        let fx = turn_end(s, pe);
        if planner_starts(&fx).is_empty() {
            return (turn, Some(fx));
        }
        assert!(says(&fx).is_empty(), "turn {turn}: {fx:?}");
        turn = planner_starts(&fx)[0].turn.index;
    }
    (turn, None)
}

fn assert_stopped_after(end: &(u32, Option<Vec<Effect>>), steps: u32) {
    let (last, fx) = end;
    let Some(fx) = fx else {
        panic!("the task did not stop: turn {last} was started");
    };
    assert_eq!(
        says(fx),
        vec![(format!("I stopped after {steps} steps"), SayKind::Error)],
        "stopped after turn {last}: {fx:?}"
    );
    assert_eq!(last + 1, steps, "N is the number of turns that ran");
    assert!(snapshot_requests(fx).is_empty(), "{fx:?}");
    assert_eq!(last_state(fx), Some(UiState::Idle), "{fx:?}");
}

#[test]
fn atlas_turns_a_task_that_acts_every_turn_passes_25_and_stops_at_80() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = fresh_log_dir();
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let end = play(&mut s, pe, 200, |_| true);
    assert_stopped_after(&end, 80);
    assert_eq!(s.planner.started.len(), 80, "no 81st turn");
    assert!(
        s.step(Input::PlannerReplan { epoch: pe }).is_empty(),
        "the task is over"
    );
    let prefix = format!("[atlas] task {} ", pe.0);
    assert!(
        log_lines(dir.path())
            .iter()
            .any(|l| l.starts_with(&prefix) && l.contains("80") && l.contains("cap")),
        "{:?}",
        log_lines(dir.path())
    );
}

#[test]
fn atlas_turns_one_looking_turn_among_the_last_3_does_not_stop_a_working_task() {
    // Any delivered action in the last 3 turns is progress (it had to be all 3): a
    // long task waits for a page or looks again now and then, and stopped at 25 for it.
    for idle in [22, 23, 24] {
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let end = play(&mut s, pe, 200, |t| t != idle);
        assert_stopped_after(&end, 80);
    }
    // Acting for a long time, then three turns that do nothing.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let end = play(&mut s, pe, 200, |t| t < 22);
    assert_stopped_after(&end, 25);
}

#[test]
fn atlas_turns_an_idle_turn_older_than_the_last_3_does_not_cap_the_task() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    // Turn 21 is the newest turn outside the window at the end of turn 24.
    let end = play(&mut s, pe, 25, |t| t != 21 && t > 2);
    assert!(end.1.is_none(), "turns 22-24 all acted: {end:?}");
    assert_eq!(s.planner.started.len(), 26);
}

#[test]
fn atlas_turns_past_25_three_idle_turns_end_the_task_with_the_turns_that_ran() {
    // Three idle turns in a row (was: the first one), see the test above.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let end = play(&mut s, pe, 200, |t| t < 40);
    assert_stopped_after(&end, 43);
}

#[test]
fn atlas_turns_an_action_that_was_not_delivered_is_not_progress() {
    // Every turn performs a press that does not arrive, for changing reasons: the same one over and over ends
    // the task sooner (`the_same_failure_again_and_again_is_pointed_out_and_then_ends_the_task`).
    let refusals = [
        Delivery::Refused(RefuseReason::Covered),
        Delivery::NotPerformed(AxErr::ActionUnsupported),
    ];
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let end = loop {
        let turn = s.planner.started.last().unwrap().turn.index;
        let d = refusals[turn as usize % 2];
        turn_press(&mut s, pe, d, VerifyOutcome::NoEvidence);
        let fx = turn_end(&mut s, pe);
        if planner_starts(&fx).is_empty() || turn >= 30 {
            break (turn, Some(fx));
        }
    };
    assert_stopped_after(&end, 25);
}

#[test]
fn atlas_turns_one_delivered_action_in_a_turn_is_progress_even_if_another_failed() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    for turn in 0..30 {
        turn_press(&mut s, pe, Delivery::Sent, VerifyOutcome::NoEvidence);
        turn_press(
            &mut s,
            pe,
            Delivery::Refused(RefuseReason::Covered),
            VerifyOutcome::NoEvidence,
        );
        let fx = turn_end(&mut s, pe);
        assert!(says(&fx).is_empty(), "turn {turn}: {fx:?}");
        assert_eq!(planner_starts(&fx).len(), 1, "turn {turn}: {fx:?}");
    }
}

#[test]
fn atlas_turns_stop_and_esc_esc_still_end_a_task_that_is_past_25_turns() {
    for how in ["stop", "esc_esc"] {
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let end = play(&mut s, pe, 30, |_| true);
        assert!(end.1.is_none(), "{how}: {end:?}");
        turn_press(&mut s, pe, Delivery::Sent, VerifyOutcome::Verified);
        if how == "stop" {
            let fx = s.step(Input::Stop);
            assert!(has_cancel_planner(&fx), "{how}: {fx:?}");
        } else {
            esc_esc(&mut s);
        }
        let fx = turn_end(&mut s, pe);
        assert!(planner_starts(&fx).is_empty(), "{how}: {fx:?}");
        assert!(snapshot_requests(&fx).is_empty(), "{how}: {fx:?}");
        assert_eq!(s.planner.started.len(), 31, "{how}");
    }
}

#[test]
fn atlas_turns_a_new_task_after_a_long_one_is_capped_at_25_again() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let end = play(&mut s, pe, 30, |_| true);
    assert!(end.1.is_none(), "{end:?}");
    s.step(Input::Stop);
    s.text("open Notes and then type hi");
    s.snap();
    let next = s.planner.started.last().unwrap().clone();
    assert_eq!(next.turn.index, 0, "a new task");
    let end = play(&mut s, next.epoch, 200, |_| false);
    assert_stopped_after(&end, 25);
}

// `rightclick @N` on an element with no menu action right-clicks its middle, so the element
// there is judged too, as for a press.
#[test]
fn a_menu_of_a_group_whose_middle_holds_a_delete_button_asks() {
    let (mut s, row) = group_with_button_over_its_centre("Delete", (80.0, 40.0, 40.0, 20.0));
    s.do_action(ra(Action::ShowMenu, Some(row)));
    let fx = s.snap();
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    assert!(!has_perform(&fx));
}

// ---- A task goes on after an approval or an answer, or "write the mail
// and send it, then archive it" would never archive.

/// A planner task that did `Get Mail`, replanned, and now asks to press Send.
fn task_asking_to_send(s: &mut Sim) -> (Epoch, String) {
    let pe = planner_task(s);
    press_and_replan(s, "Get Mail", pe, Delivery::Sent, VerifyOutcome::Verified);
    let view = s.desk.snapshot(s.now);
    let send = s.desk.id_of("Send");
    let mut fx = s.action_in(&view, ra(Action::Press, Some(send)), pe);
    fx.extend(s.snap());
    let id = asks(&fx).first().expect("send asks").id.clone();
    (pe, id)
}

fn performed_id(fx: &[Effect]) -> Option<u64> {
    fx.iter().find_map(|e| match e {
        Effect::Perform { action_id, .. } => Some(*action_id),
        _ => None,
    })
}

#[test]
fn a_task_goes_on_after_its_approved_action_was_delivered() {
    let mut s = Sim::new();
    let (pe, ask) = task_asking_to_send(&mut s);
    let mut fx = s.confirm(&ask, ConfirmAnswer::Once);
    if performed_id(&fx).is_none() {
        fx.extend(s.snap());
    }
    let id = performed_id(&fx).expect("the approved press");
    assert!(planner_starts(&fx).is_empty(), "not before it is delivered");
    let mut fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    fx.extend(s.snap());
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    let r = &starts[0];
    assert_eq!(r.msg, PLANNER_MSG);
    assert_ne!(r.epoch, pe, "the ended planner's late lines must not count");
    assert!(r.turn.continued && r.turn.index == 0);
    let notes = &r.turn.last_turn;
    assert!(
        notes[0].starts_with("turn 0:") && notes[0].contains("Get Mail"),
        "{notes:?}"
    );
    let last = notes.last().unwrap();
    assert!(
        last.contains("approved") && last.contains("Never do it again"),
        "{last}"
    );
}

#[test]
fn a_task_does_not_go_on_after_a_denial_or_an_approved_action_that_failed() {
    let mut s = Sim::new();
    let (_, ask) = task_asking_to_send(&mut s);
    let mut fx = s.confirm(&ask, ConfirmAnswer::Deny);
    fx.extend(s.snap());
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");

    let mut s = Sim::new();
    let (_, ask) = task_asking_to_send(&mut s);
    let mut fx = s.confirm(&ask, ConfirmAnswer::Once);
    if performed_id(&fx).is_none() {
        fx.extend(s.snap());
    }
    let id = performed_id(&fx).unwrap();
    let mut fx = s.deliver(
        id,
        Delivery::Refused(RefuseReason::Covered),
        VerifyOutcome::NoEvidence,
    );
    fx.extend(s.snap());
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
}

#[test]
fn a_local_command_that_was_approved_starts_no_planner() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let mut fx = s.confirm(&req.id, ConfirmAnswer::Once);
    if performed_id(&fx).is_none() {
        fx.extend(s.snap());
    }
    let id = performed_id(&fx).unwrap();
    let mut fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    fx.extend(s.snap());
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
}

// ---- An approved action that could not be done: "yes" to a menu entry that was not there ended the
// task with "The screen changed".

/// The newest planner wants the entry `title` of the File menu and the user says yes: the id of its `Perform`.
fn approve_menu(s: &mut Sim, title: &str) -> u64 {
    let pe = s.planner.started.last().unwrap().epoch;
    let view = s.desk.snapshot(s.now);
    let entry = Action::MenuPath(vec!["File".into(), title.into()]);
    let mut fx = s.action_in(&view, ra(entry, None), pe);
    fx.extend(s.snap());
    assert!(!has_perform(&fx), "asked first: {fx:?}");
    let ask = asks(&fx).first().expect("a question").id.clone();
    let mut fx = s.confirm(&ask, ConfirmAnswer::Once);
    if performed_id(&fx).is_none() {
        fx.extend(s.snap());
    }
    performed_id(&fx).expect("the approved entry")
}

fn deliver_and_look(s: &mut Sim, id: u64, d: Delivery) -> Vec<Effect> {
    let mut fx = s.deliver(id, d, VerifyOutcome::NoEvidence);
    fx.extend(s.snap());
    fx
}

const NOT_THERE: Delivery = Delivery::NotPerformed(AxErr::InvalidUIElement);

#[test]
fn a_task_goes_on_after_an_approved_action_that_could_not_be_done() {
    for (d, why) in [
        (NOT_THERE, "not there"),
        (Delivery::Refused(RefuseReason::StaleRef), "not there"),
        (Delivery::NotPerformed(AxErr::IllegalArgument), "greyed out"),
        (
            Delivery::NotPerformed(AxErr::ActionUnsupported),
            "cannot be pressed",
        ),
    ] {
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let id = approve_menu(&mut s, "Delete Note");
        let fx = deliver_and_look(&mut s, id, d);
        assert_eq!(receipts(&fx).len(), 1, "{fx:?}");
        assert!(says(&fx).is_empty(), "{fx:?}");
        let starts = planner_starts(&fx);
        assert_eq!(starts.len(), 1, "{d:?}: {fx:?}");
        let r = starts[0];
        assert_eq!(r.msg, PLANNER_MSG);
        assert_ne!(r.epoch, pe);
        assert!(r.turn.continued);
        let note = r.turn.last_turn.last().unwrap();
        for part in ["approved", "Delete Note", "not done", why, "another way"] {
            assert!(note.contains(part), "{part}: {note}");
        }
        // The press itself may have come back with the error.
        assert!(note.contains("first whether it happened"), "{note}");
        assert!(!note.contains("Never do it again"), "{note}");
    }
}

#[test]
fn a_yes_that_led_to_nothing_covers_nothing_else_and_a_second_one_ends_the_task() {
    let mut s = Sim::new();
    planner_task(&mut s);
    let id = approve_menu(&mut s, "Delete Note");
    deliver_and_look(&mut s, id, NOT_THERE);
    // The same entry again is asked about again (`approve_menu` checks that).
    let id = approve_menu(&mut s, "Delete Note");
    let fx = deliver_and_look(&mut s, id, NOT_THERE);
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
    one_not_delivered(&fx, "not_performed_invalid_element");
    assert_eq!(last_state(&fx), Some(UiState::Idle));
}

#[test]
fn an_approved_action_that_was_done_or_a_takeover_does_not_forgive_the_one_that_was_not() {
    for between in ["done", "takeover"] {
        let mut s = Sim::new();
        planner_task(&mut s);
        let id = approve_menu(&mut s, "Delete Note");
        deliver_and_look(&mut s, id, NOT_THERE);
        let fx = if between == "done" {
            let id = approve_menu(&mut s, "Delete");
            deliver_and_look(&mut s, id, Delivery::Sent)
        } else {
            s.advance(50);
            s.user(key_down(0));
            let mut fx = user_lets_go(&mut s);
            fx.extend(s.snap());
            fx
        };
        assert_eq!(planner_starts(&fx).len(), 1, "{between}: {fx:?}");
        let id = approve_menu(&mut s, "Delete Note");
        let fx = deliver_and_look(&mut s, id, NOT_THERE);
        assert!(planner_starts(&fx).is_empty(), "{between}: {fx:?}");
    }
}

#[test]
fn an_approved_action_that_was_stopped_ends_the_task_and_an_uncertain_one_counts_as_done() {
    for d in [
        Delivery::Refused(RefuseReason::SecureInput),
        Delivery::Refused(RefuseReason::UserActive),
        Delivery::Refused(RefuseReason::StaleEpoch),
        Delivery::NotPerformed(AxErr::ApiDisabled),
    ] {
        let mut s = Sim::new();
        planner_task(&mut s);
        let id = approve_menu(&mut s, "Delete Note");
        let fx = deliver_and_look(&mut s, id, d);
        assert!(planner_starts(&fx).is_empty(), "{d:?}: {fx:?}");
    }
    let mut s = Sim::new();
    planner_task(&mut s);
    let id = approve_menu(&mut s, "Delete Note");
    let fx = deliver_and_look(&mut s, id, Delivery::SentUncertain);
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    let note = starts[0].turn.last_turn.last().unwrap();
    assert!(note.contains("Never do it again"), "{note}");
    // The user took over while it was being tried.
    let mut s = Sim::new();
    planner_task(&mut s);
    let id = approve_menu(&mut s, "Delete Note");
    s.advance(50);
    s.user(key_down(0));
    let fx = deliver_and_look(&mut s, id, NOT_THERE);
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
    assert_interrupted(&fx, id);
}

#[test]
fn a_local_command_that_was_approved_and_could_not_be_done_starts_no_planner() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    let mut fx = s.confirm(&req.id, ConfirmAnswer::Once);
    if performed_id(&fx).is_none() {
        fx.extend(s.snap());
    }
    let id = performed_id(&fx).unwrap();
    let fx = deliver_and_look(&mut s, id, NOT_THERE);
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
    // The window says why, from this receipt (`atlasStatus.ts`).
    one_not_delivered(&fx, "not_performed_invalid_element");
    assert_eq!(last_state(&fx), Some(UiState::Idle));
}

#[test]
fn a_task_goes_on_when_the_approved_element_is_gone_before_it_is_pressed() {
    let mut s = Sim::new();
    let (_, ask) = task_asking_to_send(&mut s);
    s.advance(10_000);
    s.confirm(&ask, ConfirmAnswer::Once);
    s.desk = FakeDesktop::with_items(&[("AXButton", "Reply")]);
    let mut fx = s.snap();
    if planner_starts(&fx).is_empty() {
        fx.extend(s.snap());
    }
    assert!(!has_perform(&fx), "{fx:?}");
    one_not_delivered(&fx, "stale_target");
    assert!(says(&fx).is_empty(), "{fx:?}");
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    let note = starts[0].turn.last_turn.last().unwrap();
    for part in ["Send", "not done", "not there"] {
        assert!(note.contains(part), "{part}: {note}");
    }
}

/// A planner task that ended by asking `which account?`.
fn task_that_asked(s: &mut Sim) {
    let pe = planner_task(s);
    s.step(Input::PlannerEnded {
        epoch: pe,
        end: PlannerEnd::Asked("which account?".into()),
    });
    s.step(Input::PlannerDone { epoch: pe });
}

#[test]
fn the_users_next_words_answer_the_planners_question() {
    for answer in ["the work one please", "yes", "no", "work"] {
        let mut s = Sim::new();
        task_that_asked(&mut s);
        let mut fx = s.text(answer);
        fx.extend(s.snap());
        let starts = planner_starts(&fx);
        assert_eq!(starts.len(), 1, "{answer}: {fx:?}");
        let r = &starts[0];
        assert!(r.msg.starts_with(PLANNER_MSG), "{}", r.msg);
        assert!(r.msg.ends_with(answer), "{}", r.msg);
        assert!(r.turn.continued);
        assert!(r.turn.last_turn.last().unwrap().contains("which account?"));
    }
}

#[test]
fn a_command_a_stop_or_a_late_word_is_no_answer() {
    // A command of its own.
    let mut s = Sim::new();
    task_that_asked(&mut s);
    let mut fx = s.text("click Reply");
    fx.extend(s.snap());
    assert!(planner_starts(&fx).is_empty() && has_perform(&fx), "{fx:?}");
    // After a stop, "yes" means nothing again.
    let mut s = Sim::new();
    task_that_asked(&mut s);
    s.text("stop");
    let mut fx = s.text("yes");
    fx.extend(s.snap());
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
    // Two minutes on it is a new conversation.
    let mut s = Sim::new();
    task_that_asked(&mut s);
    s.now += 2 * 60 * 1000 + 1;
    let mut fx = s.text("the work one please");
    fx.extend(s.snap());
    assert!(
        planner_starts(&fx).iter().all(|r| !r.turn.continued),
        "{fx:?}"
    );
}

// ---- More of the above

/// The approved Send of `task_asking_to_send`, up to its `Perform`; returns the action's id.
fn approve_send(s: &mut Sim) -> u64 {
    let (_, ask) = task_asking_to_send(s);
    let mut fx = s.confirm(&ask, ConfirmAnswer::Once);
    if performed_id(&fx).is_none() {
        fx.extend(s.snap());
    }
    performed_id(&fx).expect("the approved press")
}

/// The task that goes on after the approved Send was delivered: its first request.
fn resumed_after_send(s: &mut Sim) -> PlannerRequest {
    let id = approve_send(s);
    let mut fx = s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    fx.extend(s.snap());
    planner_starts(&fx)[0].clone()
}

#[test]
fn a_takeover_while_a_resumed_task_thinks_does_not_start_it_from_scratch() {
    let mut s = Sim::new();
    resumed_after_send(&mut s);
    s.advance(50);
    s.user(key_down(0));
    let mut fx = user_lets_go(&mut s);
    fx.extend(s.snap());
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    let t = &starts[0].turn;
    assert!(t.continued);
    assert!(t.last_turn.iter().any(|l| l.contains("Get Mail")), "{t:?}");
    assert!(
        t.last_turn.iter().any(|l| l.contains("Never do it again")),
        "{t:?}"
    );
}

#[test]
fn a_takeover_during_the_approved_action_leaves_a_task_to_continue() {
    let mut s = Sim::new();
    let id = approve_send(&mut s);
    s.advance(50);
    let fx = s.user(key_down(0));
    assert!(says(&fx).iter().any(|(t, _)| t == TOOK_OVER), "{fx:?}");
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    user_lets_go(&mut s);
    let fx = settle_text(&mut s, "continue");
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    let t = &starts[0].turn;
    assert!(t.continued && starts[0].msg == PLANNER_MSG);
    assert!(
        t.last_turn
            .iter()
            .any(|l| l.contains("Send") && l.contains("may have been done")),
        "{t:?}"
    );
}

#[test]
fn later_turns_of_a_resumed_task_still_know_what_was_approved() {
    let mut s = Sim::new();
    let pe = resumed_after_send(&mut s).epoch;
    for _ in 0..3 {
        let r = press_and_replan(
            &mut s,
            "Get Mail",
            pe,
            Delivery::Sent,
            VerifyOutcome::Verified,
        );
        assert!(
            r.turn
                .last_turn
                .iter()
                .any(|l| l.contains("Send") && l.contains("Never do it again")),
            "{:?}",
            r.turn
        );
    }
}

fn down_key() -> ResolvedAction {
    ra(
        Action::Key(KeyCombo {
            key: "down".into(),
            ..Default::default()
        }),
        None,
    )
}

#[test]
fn twenty_key_presses_do_not_push_out_the_turns_other_notes() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Get Mail", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    for _ in 0..20 {
        let view = s.desk.snapshot(s.now);
        let mut fx = s.action_in(&view, down_key(), pe);
        fx.extend(s.snap());
        let id = performed_id(&fx).expect("a key press");
        s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    }
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    let notes = planner_starts(&fx)[0].turn.last_turn.clone();
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes[0].contains("Get Mail"), "{notes:?}");
    assert!(notes[1].contains("(20 times)"), "{notes:?}");
}

#[test]
fn a_failed_first_key_press_still_says_why() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let view = s.desk.snapshot(s.now);
    let mut fx = s.action_in(&view, down_key(), pe);
    fx.extend(s.snap());
    let id = performed_id(&fx).expect("a key press");
    s.deliver(
        id,
        Delivery::Refused(RefuseReason::Covered),
        VerifyOutcome::NoEvidence,
    );
    for _ in 0..19 {
        s.action_in(&view, down_key(), pe);
    }
    s.step(Input::PlannerReplan { epoch: pe });
    let fx = s.snap();
    let notes = planner_starts(&fx)[0].turn.last_turn.clone();
    assert!(notes[0].contains("not_delivered"), "{notes:?}");
}

#[test]
fn a_command_queued_behind_a_risky_one_does_not_run_behind_the_open_question() {
    let mut s = Sim::new();
    let (pe, _) = task_asking_to_send(&mut s);
    let view = s.desk.snapshot(s.now);
    let target = s.desk.id_of("Get Mail");
    let mut fx = s.action_in(&view, ra(Action::Press, Some(target)), pe);
    fx.extend(s.snap());
    assert!(!has_perform(&fx), "{fx:?}");
}

/// Mail with `title` as a 100 x 40 button at (200, 300) that has an unlabelled image in its middle.
fn button_with_icon(s: &mut Sim, title: &str) -> NodeId {
    let id = s.desk.id_of(title);
    let at = |x: f64, y: f64, w: f64, h: f64| Some(crate::atlas::model::Rect { x, y, w, h });
    s.desk.nodes[id.0 as usize].frame = at(200.0, 300.0, 100.0, 40.0);
    let mut icon = s.desk.nodes[id.0 as usize].clone();
    icon.id = NodeId(s.desk.nodes.len() as u32);
    icon.role = "AXImage".into();
    icon.title = String::new();
    icon.desc = String::new();
    icon.frame = at(240.0, 310.0, 20.0, 20.0);
    s.desk.nodes.push(icon);
    id
}

fn cmd_click(x: f64, y: f64, target: Option<NodeId>) -> ResolvedAction {
    ra(
        Action::ClickAt {
            x,
            y,
            button: crate::atlas::action::MouseButton::Left,
            count: 1,
            mods: crate::atlas::action::Mods {
                cmd: true,
                ..Default::default()
            },
        },
        target,
    )
}

#[test]
fn a_click_with_a_held_key_on_a_risky_element_asks_whatever_lies_at_its_middle() {
    let mut s = Sim::new();
    let id = button_with_icon(&mut s, "Send");
    let pe = planner_task(&mut s);
    let view = s.desk.snapshot(s.now);
    let mut fx = s.action_in(&view, cmd_click(250.0, 320.0, Some(id)), pe);
    fx.extend(s.snap());
    assert!(!has_perform(&fx), "{fx:?}");
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    assert_eq!(asks(&fx)[0].summary, "Cmd+Click \"Send\"");
}

#[test]
fn a_click_with_a_held_key_follows_its_element_when_the_layout_moved() {
    let mut s = Sim::new();
    let id = button_with_icon(&mut s, "Get Mail");
    let pe = planner_task(&mut s);
    let view = s.desk.snapshot(s.now);
    if let Some(f) = s.desk.nodes[id.0 as usize].frame.as_mut() {
        f.y += 200.0;
    }
    let mut fx = s.action_in(&view, cmd_click(250.0, 320.0, Some(id)), pe);
    fx.extend(s.snap());
    let at = fx.iter().find_map(|e| match e {
        Effect::Perform { action, .. } => match action.action {
            Action::ClickAt { x, y, .. } => Some((x, y)),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(at, Some((250.0, 520.0)), "{fx:?}");
}

#[test]
fn a_drag_onto_a_trash_asks() {
    for label in ["Trash", "Bin", "Recycle Bin"] {
        let mut s = Sim::new();
        let id = button_with_icon(&mut s, "Get Mail");
        s.desk.nodes[id.0 as usize].title = label.into();
        s.desk.nodes.pop();
        let pe = planner_task(&mut s);
        let view = s.desk.snapshot(s.now);
        let drag = Action::DragAt {
            from: (5000.0, 5000.0),
            to: (250.0, 320.0),
        };
        let mut fx = s.action_in(&view, ra(drag, None), pe);
        fx.extend(s.snap());
        assert!(!has_perform(&fx), "{label}: {fx:?}");
        assert_eq!(asks(&fx).len(), 1, "{label}: {fx:?}");
    }
}

/// Mail with a sidebar row (an unlabelled row and cell, the word only in the text's value) at (0, 100).
fn sidebar_row(s: &mut Sim, word: &str) {
    let at = |x: f64, y: f64, w: f64, h: f64| Some(crate::atlas::model::Rect { x, y, w, h });
    s.desk.nodes[0].frame = at(0.0, 0.0, 1000.0, 800.0);
    let base = s.desk.nodes.len() as u32;
    let mut parent = 0u32;
    for (i, (role, frame)) in [
        ("AXRow", at(0.0, 100.0, 200.0, 30.0)),
        ("AXCell", at(0.0, 100.0, 200.0, 30.0)),
        ("AXStaticText", at(40.0, 105.0, 60.0, 20.0)),
    ]
    .into_iter()
    .enumerate()
    {
        let id = base + i as u32;
        let mut n = s.desk.nodes[1].clone();
        n.id = NodeId(id);
        n.parent = Some(NodeId(parent));
        n.children = vec![];
        n.role = role.into();
        n.title = String::new();
        n.desc = String::new();
        n.actions = vec![];
        n.value = (role == "AXStaticText").then(|| word.to_string());
        n.frame = frame;
        s.desk.nodes[parent as usize].children.push(NodeId(id));
        s.desk.nodes.push(n);
        parent = id;
    }
}

fn drag(from: (f64, f64), to: (f64, f64)) -> ResolvedAction {
    ra(Action::DragAt { from, to }, None)
}

#[test]
fn a_drop_on_a_row_whose_word_is_only_in_its_text_asks_and_says_what_and_where() {
    // On the word itself, and on the empty end of the row.
    for to in [(60.0, 115.0), (180.0, 115.0)] {
        let mut s = Sim::new();
        let id = button_with_icon(&mut s, "Get Mail");
        s.desk.nodes.pop();
        sidebar_row(&mut s, "Trash");
        let pe = planner_task(&mut s);
        let view = s.desk.snapshot(s.now);
        let mut a = drag((250.0, 320.0), to);
        a.target = Some(id);
        let mut fx = s.action_in(&view, a, pe);
        fx.extend(s.snap());
        assert!(!has_perform(&fx), "{to:?}: {fx:?}");
        assert_eq!(
            asks(&fx)[0].summary,
            "Drag \"Get Mail\" to \"Trash\"",
            "{to:?}"
        );
    }
}

#[test]
fn a_drop_on_an_ordinary_row_does_not_ask() {
    for word in [
        "Archive",
        "Robin",
        "a long text that says to put it in the trash or the bin",
    ] {
        let mut s = Sim::new();
        sidebar_row(&mut s, word);
        let pe = planner_task(&mut s);
        let view = s.desk.snapshot(s.now);
        let mut fx = s.action_in(&view, drag((500.0, 500.0), (60.0, 115.0)), pe);
        fx.extend(s.snap());
        assert!(has_perform(&fx), "{word}: {fx:?}");
    }
}

#[test]
fn a_drop_in_finder_outside_everything_atlas_knows_asks() {
    // Another Finder window, which may show the Trash, is not in the snapshot.
    let mut s = Sim::new();
    s.desk.app.bundle_id = "com.apple.finder".into();
    let finder = s.desk.app.clone();
    s.step(Input::Frontmost(finder));
    sidebar_row(&mut s, "Archive");
    let pe = planner_task(&mut s);
    let view = s.desk.snapshot(s.now);
    let mut a = drag((500.0, 500.0), (1500.0, 300.0));
    a.bundle_id = "com.apple.finder".into();
    let mut fx = s.action_in(&view, a, pe);
    fx.extend(s.snap());
    assert!(!has_perform(&fx), "{fx:?}");
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
}

/// Ask for `a`, let the answer take longer than a snapshot stays good, change the desk with `moved`, say yes.
fn late_yes(s: &mut Sim, a: ResolvedAction, moved: impl Fn(&mut Sim)) -> Vec<Effect> {
    let pe = planner_task(s);
    let view = s.desk.snapshot(s.now);
    let mut fx = s.action_in(&view, a, pe);
    fx.extend(s.snap());
    let ask = asks(&fx).first().expect("asks").id.clone();
    s.advance(5_000);
    moved(s);
    let mut fx = s.confirm(&ask, ConfirmAnswer::Once);
    fx.extend(s.snap());
    fx
}

#[test]
fn a_late_yes_to_a_named_click_follows_the_element() {
    let mut s = Sim::new();
    let id = button_with_icon(&mut s, "Send");
    let fx = late_yes(&mut s, cmd_click(250.0, 320.0, Some(id)), |s| {
        for n in &mut s.desk.nodes {
            if let Some(f) = n.frame.as_mut() {
                f.y += 30.0;
            }
        }
    });
    assert!(has_perform(&fx), "{fx:?}");
}

#[test]
fn a_late_yes_to_a_click_at_a_point_needs_the_same_thing_there() {
    for same in [true, false] {
        let mut s = Sim::new();
        let id = button_with_icon(&mut s, "Send");
        s.desk.nodes.pop();
        let fx = late_yes(&mut s, cmd_click(250.0, 320.0, None), |s| {
            if !same {
                s.desk.nodes[id.0 as usize].title = "Delete all".into();
            }
        });
        assert_eq!(has_perform(&fx), same, "{fx:?}");
    }
}

#[test]
fn the_approval_is_a_line_of_the_history_section() {
    let mut s = Sim::new();
    let pe = resumed_after_send(&mut s).epoch;
    let r = press_and_replan(
        &mut s,
        "Get Mail",
        pe,
        Delivery::Sent,
        VerifyOutcome::Verified,
    );
    let line = r
        .turn
        .last_turn
        .iter()
        .find(|l| l.contains("Never do it again"));
    assert!(
        line.is_some_and(|l| l.starts_with("turn 1: ")),
        "{:?}",
        r.turn
    );
}

/// The question a planner's `a` ends in.
fn question(s: &mut Sim, a: ResolvedAction) -> String {
    let pe = planner_task(s);
    let view = s.desk.snapshot(s.now);
    let mut fx = s.action_in(&view, a, pe);
    fx.extend(s.snap());
    assert!(!has_perform(&fx), "{fx:?}");
    asks(&fx).first().expect("a question").summary.clone()
}

#[test]
fn a_question_names_an_unlabelled_row_by_the_text_in_it() {
    let mut s = Sim::new();
    let row = NodeId(s.desk.nodes.len() as u32);
    sidebar_row(&mut s, "report.txt");
    let button = button_with_icon(&mut s, "Get Mail");
    s.desk.nodes.pop();
    s.desk.nodes[button.0 as usize].title = "Trash".into();
    let mut a = drag((100.0, 115.0), (250.0, 320.0));
    a.target = Some(row);
    assert_eq!(question(&mut s, a), "Drag \"report.txt\" to \"Trash\"");
}

#[test]
fn a_drop_on_blank_space_is_named_by_the_window_not_by_its_content() {
    // A window that shows the Trash: a list with files in it, dropped on beside them.
    let mut s = Sim::new();
    sidebar_row(&mut s, "b.txt");
    s.desk.nodes[0].title = "Trash".into();
    let list = s.desk.nodes.iter().position(|n| n.role == "AXRow").unwrap();
    s.desk.nodes[list].role = "AXList".into();
    s.desk.nodes[list].frame = s.desk.nodes[0].frame;
    assert_eq!(
        question(&mut s, drag((60.0, 115.0), (700.0, 700.0))),
        "Drag \"b.txt\" to \"Trash\""
    );
    // The other way round: a window that merely lists a Trash row does not ask for a drop beside it.
    let mut s = Sim::new();
    sidebar_row(&mut s, "Trash");
    let list = s.desk.nodes.iter().position(|n| n.role == "AXRow").unwrap();
    s.desk.nodes[list].role = "AXOutline".into();
    s.desk.nodes[list].frame = s.desk.nodes[0].frame;
    let pe = planner_task(&mut s);
    let view = s.desk.snapshot(s.now);
    let mut fx = s.action_in(&view, drag((500.0, 500.0), (700.0, 700.0)), pe);
    fx.extend(s.snap());
    assert!(has_perform(&fx), "{fx:?}");
}

#[test]
fn a_question_names_the_risky_element_under_a_named_click() {
    let mut s = Sim::new();
    let id = button_with_icon(&mut s, "Get Mail");
    s.desk.nodes.last_mut().unwrap().title = "Delete".into();
    let q = question(&mut s, cmd_click(250.0, 320.0, Some(id)));
    assert_eq!(q, "Cmd+Click \"Get Mail\" (on \"Delete\")");
}

#[test]
fn field_text_that_the_planner_may_not_see_is_not_in_a_description() {
    let long = "word ".repeat(100);
    for (role, value) in [
        ("AXSecureTextField", "hunter2"),
        ("AXTextArea", long.as_str()),
    ] {
        let mut s = Sim::new();
        sidebar_row(&mut s, value);
        let text = s.desk.nodes.len() - 1;
        s.desk.nodes[text].role = role.into();
        let pe = planner_task(&mut s);
        let view = s.desk.snapshot(s.now);
        let fx = s.action_in(&view, drag((60.0, 115.0), (500.0, 500.0)), pe);
        let fx2 = s.snap();
        for e in [fx, fx2].concat() {
            if let Effect::Perform { action_id, .. } = e {
                s.deliver(action_id, Delivery::Sent, VerifyOutcome::Verified);
            }
        }
        s.step(Input::PlannerReplan { epoch: pe });
        let fx = s.snap();
        let notes = planner_starts(&fx)[0].turn.last_turn.join(" ");
        assert!(notes.contains("Drag"), "{notes}");
        assert!(
            !notes.contains("hunter2") && !notes.contains("word word"),
            "{notes}"
        );
    }
}

#[test]
fn a_late_yes_to_a_drop_needs_the_row_to_have_the_same_name() {
    let mut s = Sim::new();
    sidebar_row(&mut s, "Trash");
    let fx = late_yes(&mut s, drag((500.0, 500.0), (180.0, 115.0)), |s| {
        s.desk.nodes.last_mut().unwrap().value = Some("Archive".into());
    });
    assert!(!has_perform(&fx), "{fx:?}");
}

#[test]
fn text_typed_right_after_the_planner_selected_all_replaces_the_text() {
    // `type` never types over a selection; after its own cmd+a the planner means just that (live eval
    // A rename ended as "draft.txtfinal.txt").
    let cmd_a = || {
        ra(
            Action::Key(KeyCombo {
                key: "a".into(),
                cmd: true,
                ..KeyCombo::default()
            }),
            None,
        )
    };
    let typed = |s: &mut Sim, a: ResolvedAction, pe: Epoch| {
        let view = s.desk.snapshot(s.now);
        let mut fx = s.action_in(&view, a, pe);
        fx.extend(s.snap());
        let (id, kind) = {
            let p = performs(&fx);
            assert_eq!(p.len(), 1, "{fx:?}");
            (p[0].id, p[0].action.action.kind())
        };
        s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        kind
    };
    let text = || ra(Action::TypeText("final.txt".into()), None);
    let mut s = Sim::new();
    s.desk.focus_on("Body");
    let pe = planner_task(&mut s);
    assert_eq!(typed(&mut s, cmd_a(), pe), "Key");
    assert_eq!(typed(&mut s, text(), pe), "ReplaceText");
    assert_eq!(typed(&mut s, text(), pe), "TypeText", "only right after it");
}

fn cmd_a() -> ResolvedAction {
    ra(
        Action::Key(KeyCombo {
            key: "a".into(),
            cmd: true,
            ..KeyCombo::default()
        }),
        None,
    )
}

/// One planner line through snapshot and perform, delivered as `d`: the kind of what was performed.
fn planner_line(s: &mut Sim, a: ResolvedAction, pe: Epoch, d: Delivery) -> &'static str {
    let view = s.desk.snapshot(s.now);
    let mut fx = s.action_in(&view, a, pe);
    fx.extend(s.snap());
    let (id, kind) = {
        let p = performs(&fx);
        assert_eq!(p.len(), 1, "{fx:?}");
        (p[0].id, p[0].action.action.kind())
    };
    s.deliver(id, d, VerifyOutcome::Verified);
    kind
}

fn type_text() -> ResolvedAction {
    ra(Action::TypeText("a closing line".into()), None)
}

#[test]
fn a_selection_made_in_an_earlier_task_is_never_typed_over() {
    let mut s = Sim::new();
    s.desk.focus_on("Body");
    let pe = planner_task(&mut s);
    planner_line(&mut s, cmd_a(), pe, Delivery::Sent);
    s.planner_done();
    s.text("write a closing line and then stop there");
    s.snap();
    let pe = s.planner.started.last().unwrap().epoch;
    assert_eq!(
        planner_line(&mut s, type_text(), pe, Delivery::Sent),
        "TypeText"
    );
}

#[test]
fn a_select_all_that_failed_or_went_to_another_field_does_not_replace_text() {
    let mut s = Sim::new();
    s.desk.focus_on("Body");
    let pe = planner_task(&mut s);
    planner_line(
        &mut s,
        cmd_a(),
        pe,
        Delivery::NotPerformed(crate::atlas::action::AxErr::AttributeUnsupported),
    );
    s.step(Input::PlannerReplan { epoch: pe });
    s.snap();
    assert_eq!(
        planner_line(&mut s, type_text(), pe, Delivery::Sent),
        "TypeText"
    );

    let mut s = Sim::new();
    s.desk.focus_on("Body");
    let pe = planner_task(&mut s);
    planner_line(&mut s, cmd_a(), pe, Delivery::Sent);
    s.desk.focus_on("Search");
    assert_eq!(
        planner_line(&mut s, type_text(), pe, Delivery::Sent),
        "TypeText"
    );
}

#[test]
fn a_key_does_not_follow_a_replacement_that_may_be_cut_short() {
    let mut s = Sim::new();
    s.desk.focus_on("Body");
    let pe = planner_task(&mut s);
    planner_line(&mut s, cmd_a(), pe, Delivery::Sent);
    assert_eq!(
        planner_line(&mut s, type_text(), pe, Delivery::SentUncertain),
        "ReplaceText"
    );
    let view = s.desk.snapshot(s.now);
    let enter = Action::Key(KeyCombo {
        key: "return".into(),
        ..KeyCombo::default()
    });
    let mut fx = s.action_in(&view, ra(enter, None), pe);
    fx.extend(s.snap());
    assert!(!has_perform(&fx), "{fx:?}");
}

#[test]
fn a_press_that_asks_because_of_what_lies_at_its_middle_says_so() {
    let (mut s, row) = group_with_button_over_its_centre("Delete", (80.0, 40.0, 40.0, 20.0));
    let fx = pointer_fx(&mut s, ra(Action::Press, Some(row)));
    let q = &asks(&fx)[0].summary;
    assert!(q.ends_with("(on \"Delete\")"), "{q}");
}

/// What `type new` becomes in `bundle` when a text field holding `old` has the focus. `before` has it when the
/// planner presses return (`None`: no return); `nested`: the field lies in a toolbar, not right under the app.
fn typed_after_return(
    bundle: &str,
    before: Option<&str>,
    nested: bool,
    old: &str,
    new: &str,
) -> Action {
    let mut s = Sim::new();
    s.desk.app.bundle_id = bundle.into();
    let app = s.desk.app.clone();
    s.step(Input::Frontmost(app));
    let id = s.desk.id_of("Body").0 as usize;
    s.desk.nodes[id].role = "AXTextField".into();
    s.desk.nodes[id].value = Some(old.into());
    if nested {
        let bar = s.desk.id_of("Get Mail");
        s.desk.nodes[id].parent = Some(bar);
        s.desk.nodes[bar.0 as usize]
            .children
            .push(NodeId(id as u32));
        s.desk.nodes[0].children.retain(|c| c.0 as usize != id);
    }
    s.desk.focus_on(before.unwrap_or("Body"));
    let pe = planner_task(&mut s);
    if before.is_some() {
        let ret = Action::Key(KeyCombo {
            key: "return".into(),
            ..KeyCombo::default()
        });
        let ret = ra_in(&s.desk.app, ret);
        planner_line(&mut s, ret, pe, Delivery::Sent);
        s.desk.focus_on("Body");
    }
    let view = s.desk.snapshot(s.now);
    let a = ra_in(&s.desk.app, Action::TypeText(new.into()));
    let mut fx = s.action_in(&view, a, pe);
    fx.extend(s.snap());
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    p[0].action.action.clone()
}

#[test]
fn a_name_typed_into_finders_rename_box_replaces_the_whole_name() {
    // Return selects only the stem: typed over nothing, "final.txt" ended as "draftfinal.txt.txt" (seen
    // live). The ending stays when the new name has none; not every dot starts one.
    for (old, new, whole) in [
        ("draft.txt", "final.txt", "final.txt"),
        ("draft.txt", "final", "final.txt"),
        ("draft.txt", "final\n", "final.txt\n"),
        (
            "notes.docx",
            "Meeting 22.12.2026",
            "Meeting 22.12.2026.docx",
        ),
        ("St. Moritz 2025", "Zermatt", "Zermatt"),
        ("2026.12.22", "Photos", "Photos"),
        (
            "Screenshot 2024-01-31 at 11.28.39",
            "login page",
            "login page",
        ),
        (".env", "settings", "settings"),
        ("untitled folder", "Photos", "Photos"),
    ] {
        assert_eq!(
            typed_after_return("com.apple.finder", Some("Reply"), false, old, new),
            Action::ReplaceText(whole.into()),
            "{old} -> {new}"
        );
    }
}

/// What `type Warranties` becomes in the app `bundle` when `act` of the planner put the cursor into a field of
/// `role` that holds `old`.
fn typed_after_act(bundle: &str, role: &str, old: &str, act: Action, on: Option<&str>) -> Action {
    let mut s = Sim::new();
    s.desk.app.bundle_id = bundle.into();
    let app = s.desk.app.clone();
    s.step(Input::Frontmost(app));
    let id = s.desk.id_of("Body").0 as usize;
    s.desk.nodes[id].role = role.into();
    s.desk.nodes[id].value = Some(old.into());
    let item = s.desk.id_of("Reply").0 as usize;
    s.desk.nodes[item].role = "AXMenuItem".into();
    s.desk.focus_on("Reply");
    let pe = planner_task(&mut s);
    let act = ResolvedAction {
        target: on.map(|t| s.desk.id_of(t)),
        ..ra_in(&s.desk.app, act)
    };
    planner_line(&mut s, act, pe, Delivery::Sent);
    s.desk.focus_on("Body");
    let view = s.desk.snapshot(s.now);
    let a = ra_in(&s.desk.app, Action::TypeText("Warranties".into()));
    let mut fx = s.action_in(&view, a, pe);
    fx.extend(s.snap());
    performs(&fx)[0].action.action.clone()
}

fn cmd(key: &str, shift: bool) -> Action {
    Action::Key(KeyCombo {
        key: key.into(),
        cmd: true,
        shift,
        ..KeyCombo::default()
    })
}

/// In the recordings the new name took the place of the one that was there.
#[test]
fn the_name_of_a_new_folder_and_of_an_event_is_typed_over() {
    let finder = "com.apple.finder";
    let field = "AXTextField";
    let whole = Action::ReplaceText("Warranties".into());
    let new = cmd("n", true);
    let folder = |act, on| typed_after_act(finder, field, "untitled folder", act, on);
    assert_eq!(folder(new.clone(), None), whole);
    // The same by the menu.
    assert_eq!(folder(Action::Press, Some("Reply")), whole);
    // Calendar's title is selected when its info opens; the actuator looks whether it is.
    let over = Action::TypeOver {
        text: "Warranties".into(),
        must: false,
    };
    let info = cmd("i", false);
    let event = typed_after_act("com.apple.iCal", field, "Team review", info.clone(), None);
    assert_eq!(event, over);

    let added = Action::TypeText("Warranties".into());
    let area = "AXTextArea";
    for (bundle, role, act) in [
        ("com.apple.Notes", area, cmd("n", false)),
        ("com.apple.Notes", area, new.clone()),
        ("com.apple.Notes", area, info.clone()),
        ("com.apple.TextEdit", area, cmd("n", false)),
        ("com.apple.TextEdit", area, info.clone()),
        ("com.apple.TextEdit", field, new.clone()),
        ("com.apple.iCal", area, info.clone()),
        (finder, field, info),
        (finder, field, cmd("n", false)),
    ] {
        let got = typed_after_act(bundle, role, "old words", act.clone(), None);
        assert_eq!(got, added, "{bundle} {role} {act:?}");
    }
    for bundle in ["com.apple.Notes", "com.apple.TextEdit"] {
        let got = typed_after_act(bundle, area, "old words", Action::Press, Some("Reply"));
        assert_eq!(got, added, "{bundle}");
    }
}

#[test]
fn text_typed_into_any_other_field_after_return_wipes_nothing() {
    let finder = "com.apple.finder";
    for (why, bundle, before, nested) in [
        ("another app", "com.apple.TextEdit", Some("Reply"), false),
        ("no return", finder, None, false),
        ("return in the field itself", finder, Some("Body"), false),
        ("a field in a toolbar", finder, Some("Reply"), true),
    ] {
        assert_eq!(
            typed_after_return(bundle, before, nested, "draft.txt", "final"),
            Action::TypeText("final".into()),
            "{why}"
        );
    }
}

#[test]
fn the_question_names_the_risky_part_of_what_lies_at_the_middle() {
    let (mut s, row) = group_with_button_over_its_centre("Archive", (80.0, 40.0, 40.0, 20.0));
    let b = s.desk.id_of("Archive").0 as usize;
    s.desk.nodes[b].desc = "Delete message".into();
    let fx = pointer_fx(&mut s, ra(Action::Press, Some(row)));
    let q = &asks(&fx)[0].summary;
    assert!(q.ends_with("(on \"Delete message\")"), "{q}");
}

/// An action without a target for `app`.
fn ra_in(app: &crate::atlas::model::AppRef, action: Action) -> ResolvedAction {
    ResolvedAction {
        action,
        target: None,
        pid: app.pid,
        bundle_id: app.bundle_id.clone(),
    }
}

/// A page with X's reply window: a low text box "Post your reply" (y 400 to 420) in a big group, far from "Search".
fn reply_window() -> (Sim, Epoch) {
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&[
        ("AXGroup", "Page"),
        ("AXTextArea", "Post your reply"),
        ("AXTextField", "Search"),
        ("AXButton", "Reply"),
    ]);
    for (title, x, y, w, h) in [
        ("Page", 0.0, 0.0, 1000.0, 800.0),
        ("Post your reply", 100.0, 400.0, 500.0, 20.0),
        ("Search", 700.0, 10.0, 200.0, 20.0),
        ("Reply", 600.0, 500.0, 60.0, 30.0),
    ] {
        let id = s.desk.id_of(title);
        s.desk.nodes[id.0 as usize].frame = Some(Rect { x, y, w, h });
    }
    let pe = planner_task(&mut s);
    (s, pe)
}

/// The planner clicks at a point (the focus then is on `focus`) and types: the title of what is typed into.
fn typed_after_click(x: f64, y: f64, focus: &str) -> String {
    let (mut s, pe) = reply_window();
    planner_line(&mut s, click_action(x, y), pe, Delivery::Sent);
    s.desk.focus_on(focus);
    let view = s.desk.snapshot(s.now);
    let mut fx = s.action_in(&view, type_text(), pe);
    fx.extend(s.snap());
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    s.desk.nodes[p[0].action.target.unwrap().0 as usize]
        .title
        .clone()
}

#[test]
fn text_typed_after_a_click_that_just_missed_a_box_goes_into_that_box() {
    // A click a few points beside X's reply box gave the page the focus, thirteen times in a row.
    assert_eq!(typed_after_click(300.0, 430.0, "Page"), "Post your reply");
    assert_eq!(typed_after_click(300.0, 390.0, "Reply"), "Post your reply");
}

#[test]
fn text_is_not_moved_to_a_box_the_click_was_not_about() {
    assert_eq!(typed_after_click(300.0, 600.0, "Page"), "Page");
    // The click did reach a box: it stays the one typed into.
    assert_eq!(typed_after_click(300.0, 430.0, "Search"), "Search");
}

#[test]
fn a_small_group_that_was_clicked_may_itself_be_the_editor() {
    let (mut s, pe) = reply_window();
    let page = s.desk.id_of("Page");
    s.desk.nodes[page.0 as usize].frame = Some(Rect {
        x: 100.0,
        y: 425.0,
        w: 500.0,
        h: 100.0,
    });
    planner_line(&mut s, click_action(300.0, 435.0), pe, Delivery::Sent);
    s.desk.focus_on("Page");
    let view = s.desk.snapshot(s.now);
    let mut fx = s.action_in(&view, type_text(), pe);
    fx.extend(s.snap());
    assert_eq!(performs(&fx)[0].action.target, Some(page));
}

/// `n` turns that each type into the page and are refused; what the last replan does.
fn refused_types(n: usize) -> Vec<Effect> {
    let (mut s, pe) = reply_window();
    s.desk.focus_on("Page");
    let mut fx = Vec::new();
    for _ in 0..n {
        planner_line(
            &mut s,
            type_text(),
            pe,
            Delivery::NotPerformed(crate::atlas::action::AxErr::NotATextBox),
        );
        fx = s.step(Input::PlannerReplan { epoch: pe });
        fx.extend(s.snap());
    }
    fx
}

#[test]
fn a_refused_type_tells_the_planner_which_boxes_there_are() {
    let notes = planner_starts(&refused_types(1))[0]
        .turn
        .last_turn
        .join("\n");
    assert!(notes.contains("\"Post your reply\", \"Search\""), "{notes}");
    assert!(!notes.contains("failed twice"), "{notes}");
}

#[test]
fn the_same_failure_again_and_again_is_pointed_out_and_then_ends_the_task() {
    let notes = planner_starts(&refused_types(2))[0]
        .turn
        .last_turn
        .join("\n");
    assert!(notes.contains("failed twice"), "{notes}");
    assert_eq!(planner_starts(&refused_types(3)).len(), 1);
    let fx = refused_types(4);
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
    assert!(
        fx.iter().any(
            |e| matches!(e, Effect::Ui(UiEvent::Say { text, .. }) if text.contains("text box"))
        ),
        "{fx:?}"
    );
}

#[test]
fn a_voice_that_goes_away_mid_utterance_ends_the_listening() {
    // The end of that utterance never comes, so the mic said "Hearing you" until the next command.
    let mut s = Sim::new();
    s.step(Input::VoiceStatus(VoiceState::Connected));
    let fx = s.step(speech_start(1));
    assert_eq!(last_state(&fx), Some(UiState::Listening));
    let fx = s.step(Input::VoiceStatus(VoiceState::Absent));
    assert_eq!(last_state(&fx), Some(UiState::Idle), "{fx:?}");
    assert_no_actions(&fx);
}

/// A planner's plain click (`click @N`) on a text that shows `word` as its value only: what comes of it.
fn click_on_a_text_that_says(word: &str) -> Vec<Effect> {
    click_on_a_text(word, |_| ())
}

/// `click_on_a_text_that_says`, on a screen that `change` was done to; the text is its last element.
fn click_on_a_text(word: &str, change: impl Fn(&mut FakeDesktop)) -> Vec<Effect> {
    let mut s = Sim::new();
    sidebar_row(&mut s, word);
    change(&mut s.desk);
    let pe = planner_task(&mut s);
    let view = s.desk.snapshot(s.now);
    let text = view.nodes.last().unwrap().id;
    let mut fx = s.action_in(&view, ra(Action::Press, Some(text)), pe);
    fx.extend(s.snap());
    fx
}

#[test]
fn a_click_on_a_text_whose_risky_word_is_only_in_its_value_asks_first() {
    for word in ["Delete", "Send", "Move to Trash"] {
        let fx = click_on_a_text_that_says(word);
        assert!(!has_perform(&fx), "{word}: {fx:?}");
        let asked = asks(&fx);
        assert_eq!(asked.len(), 1, "{word}: {fx:?}");
        assert_eq!(asked[0].reason, "lexicon", "{word}");
        assert_eq!(asked[0].summary, format!("Press \"{word}\""));
    }
    // A harmless word, and prose that only mentions one, go through.
    for word in [
        "Duplicate",
        "You can send this to a friend later, or delete it when you no longer need it at all.",
    ] {
        let fx = click_on_a_text_that_says(word);
        assert!(asks(&fx).is_empty(), "{word}: {fx:?}");
        assert_eq!(performs(&fx).len(), 1, "{word}: {fx:?}");
    }
}

/// The text is in a plain list of a page, not in a row.
fn no_row(d: &mut FakeDesktop) {
    for n in d.nodes.iter_mut().filter(|n| n.role == "AXRow") {
        n.role = "AXGroup".into();
    }
}

#[test]
fn a_text_that_says_delete_asks_while_a_password_field_has_the_focus_and_its_words_stay_hidden() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());
    let fx = click_on_a_text("Delete zebra-42", |d| {
        no_row(d);
        d.secure_focus = true;
    });
    assert!(!has_perform(&fx), "{fx:?}");
    let asked = asks(&fx);
    assert_eq!(asked.len(), 1, "{fx:?}");
    assert_eq!(asked[0].detail.as_deref(), Some("delete"));
    assert!(!format!("{fx:?}").contains("zebra"), "{fx:?}");
    let log = std::fs::read_to_string(logdir.path().join(crate::atlas::logfile::LOG_FILE)).unwrap();
    assert!(log.contains("confirm asked"), "{log}");
    assert!(!log.contains("zebra"), "{log}");
}

#[test]
fn a_secure_text_never_lends_its_value_to_the_question() {
    let fx = click_on_a_text("Delete zebra-42", |d| {
        d.nodes.last_mut().unwrap().subrole = Some("AXSecureTextField".into());
    });
    assert!(asks(&fx).is_empty(), "{fx:?}");
}

#[test]
fn in_a_list_row_only_a_text_shaped_like_a_command_asks() {
    let row = |d: &mut FakeDesktop| {
        // The row itself is clicked; what lies at its middle is the text.
        let n = d.nodes.len();
        d.nodes[n - 1].frame = d.nodes[n - 3].frame;
    };
    for (word, in_row, elsewhere) in [
        ("Delete", true, true),
        ("Move to Trash", true, true),
        ("Delete all messages in this chat", true, true),
        ("Empty trash now and never ask me again", true, true),
        ("Please send the report by Friday", false, true),
        ("Invoice: please pay by Friday", false, true),
        ("Do not move to trash or delete this", false, true),
    ] {
        let fx = click_on_a_text(word, |_| ());
        assert_eq!(asks(&fx).len(), usize::from(in_row), "{word}: {fx:?}");
        assert_eq!(has_perform(&fx), !in_row, "{word}: {fx:?}");
        let fx = click_on_a_text(word, no_row);
        assert_eq!(asks(&fx).len(), usize::from(elsewhere), "{word}: {fx:?}");

        let mut s = Sim::new();
        sidebar_row(&mut s, word);
        row(&mut s.desk);
        let pe = planner_task(&mut s);
        let view = s.desk.snapshot(s.now);
        let id = view.nodes[view.nodes.len() - 3].id;
        let mut fx = s.action_in(&view, ra(Action::Press, Some(id)), pe);
        fx.extend(s.snap());
        assert_eq!(asks(&fx).len(), usize::from(in_row), "the row of {word}");
    }
}

#[test]
fn a_text_with_a_title_and_a_value_asks_for_either() {
    let prose = "You can send this to a friend later, or delete it when you no longer need it.";
    for (title, value, want) in [
        ("Row 3", "Delete", 1),
        ("Delete", "Row 3", 1),
        ("Delete", prose, 1),
        (prose, "Delete", 1),
        (prose, prose, 0),
        ("Row 3", "Row 3", 0),
    ] {
        let fx = click_on_a_text(value, |d| {
            d.nodes.last_mut().unwrap().title = title.into();
        });
        assert_eq!(asks(&fx).len(), want, "{title} / {value}: {fx:?}");
    }
}

// ---- a `done` in the turn of its commands: taken at once only when they prove themselves (seen live:
// 12 of 25 failures were a "done" nobody had looked at, after clicks by pixel, keys and typed text)

/// Runs `acts` as one planner turn, each delivered and verified, then says `done`: the planner's next turn, if
/// it got one, else `None` (the task is over).
fn done_after(s: &mut Sim, acts: &[ResolvedAction]) -> Option<PlannerRequest> {
    let fx = done_effects(s, acts);
    let starts = planner_starts(&fx);
    if starts.is_empty() {
        assert_eq!(last_state(&fx), Some(UiState::Idle), "{fx:?}");
    }
    starts.first().map(|r| (*r).clone())
}

/// The same, all that came of it.
fn done_effects(s: &mut Sim, acts: &[ResolvedAction]) -> Vec<Effect> {
    let pe = s.planner.started.last().unwrap().epoch;
    for a in acts {
        planner_line(s, a.clone(), pe, Delivery::Sent);
    }
    let mut fx = said_done_with(s, Some("All set"));
    read_for_done(s, &mut fx);
    fx
}

fn click_at(at: (f64, f64), count: u8) -> ResolvedAction {
    ra(
        Action::ClickAt {
            x: at.0,
            y: at.1,
            button: MouseButton::Left,
            count,
            mods: Mods::default(),
        },
        None,
    )
}

/// A planner task with a text that holds `text` in the focus; the middle of that text.
fn in_a_text(text: &str) -> (Sim, (f64, f64)) {
    let mut s = Sim::new();
    s.desk.focus_on("Body");
    let i = s.desk.id_of("Body").0 as usize;
    s.desk.nodes[i].value = Some(text.into());
    s.desk.nodes[i].frame = Some(Rect {
        x: 400.0,
        y: 300.0,
        w: 200.0,
        h: 100.0,
    });
    let reply = s.desk.id_of("Reply").0 as usize;
    s.desk.nodes[reply].frame = Some(Rect {
        x: 10.0,
        y: 10.0,
        w: 60.0,
        h: 20.0,
    });
    planner_task(&mut s);
    (s, (500.0, 350.0))
}

#[test]
fn a_done_after_commands_that_do_not_prove_themselves_is_looked_at_once() {
    let (_, at) = in_a_text("");
    for (why, acts) in [
        ("a click by pixel", vec![click_at(at, 1)]),
        ("a key", vec![cmd_a()]),
        ("text put into other text", vec![type_text()]),
        (
            "a drag",
            vec![ra(
                Action::DragAt {
                    from: at,
                    to: (at.0, at.1 + 9.0),
                },
                None,
            )],
        ),
        (
            "one of two",
            vec![cmd_a(), ra(Action::ReplaceText("x".into()), None)],
        ),
    ] {
        let (mut s, _) = in_a_text("some text");
        let next = done_after(&mut s, &acts).unwrap_or_else(|| panic!("{why}: taken unseen"));
        assert_eq!(next.turn.index, 1, "{why}");
        assert!(!next.turn.unverified, "{why}: nothing went wrong");
        let note = next.turn.last_turn.last().unwrap();
        assert!(note.starts_with("done not taken yet"), "{why}: {note}");
        // It looked, and says so again: that is the end, in its own words.
        assert!(done_after(&mut s, &[]).is_none(), "{why}");
    }
}

/// A turn that is one press on a named control, after which the desktop is `change`d.
fn pressed_and_done(change: Change) -> (bool, u64) {
    let (mut s, _) = in_a_text("some text");
    let press = ra(Action::Press, Some(s.desk.id_of("Reply")));
    end_of(&mut s, &[(press, change)], STILL)
}

#[test]
fn a_done_after_a_click_that_brought_a_dialog_or_a_menu_is_the_planners() {
    let cases: [(&str, Change); 5] = [
        ("a confirm sheet", |d| open_sheet(d, "Delete this?")),
        ("a popover", |d| add(d, "AXPopover", "")),
        ("an alert", |d| {
            add(d, "AXWindow", "");
            d.nodes.last_mut().unwrap().subrole = Some("AXApplicationAlert".into());
        }),
        ("a system dialog", |d| {
            d.nodes[0].subrole = Some("AXSystemDialog".into())
        }),
        ("a menu", |d| add(d, "AXMenu", "")),
    ];
    for (why, change) in cases {
        assert!(pressed_and_done(change).0, "{why}");
    }
    // A menu that was open before and still is.
    let (mut s, _) = in_a_text("some text");
    add(&mut s.desk, "AXMenu", "");
    let epoch = s.planner.started[0].epoch;
    s.step(Input::PlannerReplan { epoch });
    s.snap();
    let press = ra(Action::Press, Some(s.desk.id_of("Reply")));
    assert!(end_of(&mut s, &[(press, |_| ())], STILL).0);
}

/// The receipt of a press may come before its sheet is in the tree: one more reading a moment later.
#[test]
fn a_done_after_a_click_that_brought_no_dialog_takes_two_readings_and_no_turn() {
    let changed: Change = |d| d.nodes[0].title = "Letter".into();
    assert_eq!(pressed_and_done(changed), (false, 100));
    let late: fn(&mut Sim, u64) = |s, at| {
        if at == 100 {
            open_sheet(&mut s.desk, "Delete this?");
        }
    };
    let (mut s, _) = in_a_text("some text");
    let press = ra(Action::Press, Some(s.desk.id_of("Reply")));
    assert_eq!(end_of(&mut s, &[(press, |_| ())], late), (true, 100));
    // A menu item too; what was typed into an empty field has been read back already.
    let (mut s, _) = in_a_text("");
    let save = ra(Action::MenuPath(vec!["File".into(), "Save".into()]), None);
    assert_eq!(end_of(&mut s, &[(save, |_| ())], STILL), (false, 100));
    let (mut s, _) = in_a_text("");
    assert_eq!(end_of(&mut s, &[(type_text(), |_| ())], STILL), (false, 0));
    let (mut s, _) = in_a_text("some text");
    let pe = s.planner.started[0].epoch;
    let press = ra(Action::Press, Some(s.desk.id_of("Reply")));
    planner_line(&mut s, press, pe, Delivery::Sent);
    let fx = said_done(&mut s);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    assert_ne!(last_state(&fx), Some(UiState::Idle), "{fx:?}");
}

/// The reading that was asked for fails; then half a second passes without another one being asked for.
fn a_reading_fails(s: &mut Sim) -> Vec<Effect> {
    let req = s.last_req;
    let mut fx = s.step(Input::Snapshot {
        req,
        result: Err(SnapshotError::Failed("app gone".into())),
    });
    s.advance(400);
    fx.extend(s.step(Input::Tick));
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    s.advance(100);
    fx.extend(s.step(Input::Tick));
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    fx
}

/// An app that is quitting is in front for a moment: its done is read once more, and only then the planner's.
#[test]
fn a_done_whose_reading_fails_twice_is_the_planners() {
    for again in [false, true] {
        let (mut s, _) = in_a_text("some text");
        let pe = s.planner.started[0].epoch;
        let quit = ra(Action::MenuPath(vec!["Mail".into(), "Quit".into()]), None);
        planner_line(&mut s, quit, pe, Delivery::Sent);
        said_done_with(&mut s, Some("All set"));
        let mut fx = a_reading_fails(&mut s);
        assert!(planner_starts(&fx).is_empty(), "{fx:?}");
        if again {
            let req = s.last_req;
            fx.extend(s.step(Input::Snapshot {
                req,
                result: Err(SnapshotError::Failed("app gone".into())),
            }));
            fx.extend(s.snap());
            assert!(!format!("{fx:?}").contains("All set"), "{fx:?}");
            let starts = planner_starts(&fx);
            assert!(
                starts.first().is_some_and(|r| r.turn.asked_if_done),
                "{fx:?}"
            );
        } else {
            read_for_done(&mut s, &mut fx);
            assert!(planner_starts(&fx).is_empty(), "{fx:?}");
            assert!(format!("{fx:?}").contains("All set"), "{fx:?}");
        }
    }
}

/// One alert that stays, or comes back, is not new to the turn, and speaks against the end all the same.
#[test]
fn a_done_after_a_click_in_a_dialog_that_is_still_there_is_the_planners() {
    let alert = |d: &mut FakeDesktop| {
        open_sheet(d, "Couldn't connect");
        add(d, "AXButton", "Retry");
        d.nodes[0].children.pop();
        let retry = d.nodes.len() - 1;
        let sheet = d.nodes[retry - 2].id;
        d.nodes[retry].parent = Some(sheet);
        d.nodes[sheet.0 as usize]
            .children
            .push(NodeId(retry as u32));
    };
    let begun = || {
        let (mut s, _) = in_a_text("some text");
        alert(&mut s.desk);
        let epoch = s.planner.started[0].epoch;
        s.step(Input::PlannerReplan { epoch });
        s.snap();
        s
    };
    let mut s = begun();
    let retry = ra(Action::Press, Some(s.desk.id_of("Retry")));
    assert!(end_of(&mut s, &[(retry, |_| ())], STILL).0, "it stays");
    // It closes, and what is pressed next brings it back: it was not there just before that.
    let mut s = begun();
    let retry = ra(Action::Press, Some(s.desk.id_of("Retry")));
    let reply = ra(Action::Press, Some(s.desk.id_of("Reply")));
    let closes: Change = |d| {
        d.nodes.truncate(d.nodes.len() - 3);
        d.nodes[0].children.pop();
    };
    let back: Change = |d| {
        open_sheet(d, "Couldn't connect");
        add(d, "AXButton", "Retry");
        d.nodes[0].children.pop();
        let retry = d.nodes.len() - 1;
        let sheet = d.nodes[retry - 2].id;
        d.nodes[retry].parent = Some(sheet);
        d.nodes[sheet.0 as usize]
            .children
            .push(NodeId(retry as u32));
    };
    assert!(
        end_of(&mut s, &[(retry, closes), (reply, back)], STILL).0,
        "it comes back"
    );
}

/// The walker's limits and its time can run out on one reading: what was in view and not read is not known.
#[test]
fn a_cut_reading_with_something_in_view_missing_does_not_take_a_done() {
    let cut = |d: &mut Snapshot| {
        let most = crate::atlas::walk::WalkBudget::default().max_nodes;
        while d.nodes.len() < most {
            let mut n = d.nodes[1].clone();
            n.id = NodeId(d.nodes.len() as u32);
            d.nodes[0].children.push(n.id);
            d.nodes.push(n);
        }
        (d.cut, d.view_cut) = (true, true);
    };
    for (began_so, asked) in [(false, true), (true, false)] {
        let (mut s, _) = in_a_text("some text");
        if began_so {
            let epoch = s.planner.started[0].epoch;
            s.step(Input::PlannerReplan { epoch });
            let mut first = s.desk.snapshot(s.now);
            cut(&mut first);
            let req = s.last_req;
            s.step(Input::Snapshot {
                req,
                result: Ok(first),
            });
            assert_eq!(s.planner.started.len(), 2);
        }
        let turns = s.planner.started.len();
        let pe = s.planner.started[0].epoch;
        let press = ra(Action::Press, Some(s.desk.id_of("Reply")));
        planner_line(&mut s, press, pe, Delivery::Sent);
        said_done(&mut s);
        let mut fx = Vec::new();
        for _ in 0..8 {
            let mut now = s.desk.snapshot(s.now);
            cut(&mut now);
            let req = s.last_req;
            fx.extend(s.step(Input::Snapshot {
                req,
                result: Ok(now),
            }));
            s.advance(100);
            fx.extend(s.step(Input::Tick));
            if s.planner.started.len() > turns || last_state(&fx) == Some(UiState::Idle) {
                break;
            }
        }
        assert_eq!(s.planner.started.len() > turns, asked, "{began_so}: {fx:?}");
    }
}

/// Time cuts big screens off; a dialog would be in view.
#[test]
fn a_reading_that_ran_out_of_time_is_enough_only_when_all_in_view_was_read() {
    for (view_cut, taken) in [(false, true), (true, false)] {
        let (mut s, _) = in_a_text("some text");
        let pe = s.planner.started[0].epoch;
        let press = ra(Action::Press, Some(s.desk.id_of("Reply")));
        planner_line(&mut s, press, pe, Delivery::Sent);
        said_done(&mut s);
        let mut cut = s.desk.snapshot(s.now);
        (cut.cut, cut.view_cut) = (true, view_cut);
        let req = s.last_req;
        let mut fx = s.step(Input::Snapshot {
            req,
            result: Ok(cut.clone()),
        });
        if taken {
            s.advance(100);
            fx.extend(s.step(Input::Tick));
            cut.taken_ms = s.now;
            let req = s.last_req;
            fx.extend(s.step(Input::Snapshot {
                req,
                result: Ok(cut),
            }));
        }
        let idle = last_state(&fx) == Some(UiState::Idle);
        assert_eq!(idle, taken, "{view_cut}: {fx:?}");
    }
}

#[test]
fn a_done_after_commands_that_prove_themselves_costs_no_turn() {
    let named = |s: &Sim, a: Action| ra(a, Some(s.desk.id_of("Reply")));
    let (s, at) = in_a_text("");
    let click = click_at(at, 1).action;
    for (why, a) in [
        ("a named control", named(&s, Action::Press)),
        ("a named control with a held key", named(&s, click)),
        (
            "a menu item by name",
            ra(Action::MenuPath(vec!["File".into(), "Save".into()]), None),
        ),
        ("an app", ra(Action::OpenApp("Notes".into()), None)),
        (
            "a whole field, read back",
            ra(Action::ReplaceText("x".into()), None),
        ),
        ("text into an empty field", type_text()),
        (
            "words by their place",
            ra(Action::SelectText("x".into()), None),
        ),
    ] {
        let (mut s, _) = in_a_text("");
        assert!(done_after(&mut s, &[a]).is_none(), "{why}");
    }
}

/// The task is over, in words that ask the user to check.
fn ends_unsure(s: &mut Sim, acts: &[ResolvedAction]) {
    let fx = done_effects(s, acts);
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
    assert_eq!(last_state(&fx), Some(UiState::Idle), "{fx:?}");
    let said: Vec<_> = says(&fx).into_iter().map(|(text, _)| text).collect();
    assert_eq!(said, [DONE_I_THINK], "{fx:?}");
}

#[test]
fn a_done_is_not_questioned_for_ever() {
    // The planner does the very same again after the look: the task ends.
    let (mut s, _) = in_a_text("some text");
    assert!(done_after(&mut s, &[cmd_a()]).is_some());
    ends_unsure(&mut s, &[cmd_a()]);
    // A correction gets its own look, and there are two at the most.
    let (mut s, at) = in_a_text("some text");
    assert!(done_after(&mut s, &[click_at(at, 1)]).is_some());
    assert!(done_after(&mut s, &[cmd_a()]).is_some());
    ends_unsure(&mut s, &[press_key("b", true)]);
}

/// "Save", then the sheet's "Save", noted the same: what that one brought is no "Done".
#[test]
fn a_done_that_brought_a_dialog_after_the_looks_were_used_is_not_done() {
    // The same commands again, and a third dialog of a chain.
    for same in [true, false] {
        let (mut s, _) = in_a_text("some text");
        let press = |s: &Sim, name| ra(Action::Press, Some(s.desk.id_of(name)));
        let last = |s: &Sim| match same {
            true => press(s, "Reply"),
            false => press_key("return", false),
        };
        let before = |s: &Sim, i| press(s, ["Reply", "Body"][i]);
        let sheets: [Change; 3] = [
            |d| open_sheet(d, "Save as?"),
            |d| open_sheet(d, "Replace?"),
            |d| open_sheet(d, "Sure?"),
        ];
        let turns = if same { 1 } else { 2 };
        for (i, sheet) in sheets.iter().copied().take(turns).enumerate() {
            let a = before(&s, i);
            let (asked, _) = end_of(&mut s, &[(a, sheet)], STILL);
            assert!(asked, "{same} {i}");
            s.snap();
        }
        let a = last(&s);
        let pe = s.planner.started.last().unwrap().epoch;
        planner_line(&mut s, a, pe, Delivery::Sent);
        sheets[turns](&mut s.desk);
        let mut fx = said_done_with(&mut s, Some("All set"));
        read_for_done(&mut s, &mut fx);
        assert!(planner_starts(&fx).is_empty(), "{fx:?}");
        assert!(!format!("{fx:?}").contains("All set"), "{fx:?}");
        assert!(format!("{fx:?}").contains(DONE_I_THINK), "{fx:?}");
    }
}

// ---- The screen decides about such a `done` where it can (in none of the 22
// looks seen live did the planner do anything that the result needed)

type Change = fn(&mut FakeDesktop);

/// Runs `acts` as one planner turn, the desktop changing after each, and says `done`; `later` changes it before each
/// further reading, which it is told the time of. Was the planner asked again, and how long did it take?
fn end_of(s: &mut Sim, acts: &[(ResolvedAction, Change)], later: fn(&mut Sim, u64)) -> (bool, u64) {
    let pe = s.planner.started.last().unwrap().epoch;
    for (a, change) in acts {
        planner_line(s, a.clone(), pe, Delivery::Sent);
        change(&mut s.desk);
    }
    let (began, turns) = (s.now, s.planner.started.len());
    let mut fx = said_done_with(s, Some("All set"));
    loop {
        if !snapshot_requests(&fx).is_empty() {
            fx.extend(s.snap());
        }
        let took = s.now - began;
        if s.planner.started.len() > turns {
            assert!(!format!("{fx:?}").contains("All set"), "{fx:?}");
            return (true, took);
        }
        if last_state(&fx) == Some(UiState::Idle) {
            assert!(format!("{fx:?}").contains("All set"), "{fx:?}");
            return (false, took);
        }
        assert!(took < 2_000, "it waits for ever");
        s.advance(100);
        later(s, took + 100);
        fx = s.step(Input::Tick);
    }
}

const STILL: fn(&mut Sim, u64) = |_, _| ();
const NOWHERE: (f64, f64) = (900.0, 900.0);

fn press_key(key: &str, cmd: bool) -> ResolvedAction {
    ra(
        Action::Key(KeyCombo {
            key: key.into(),
            cmd,
            ..KeyCombo::default()
        }),
        None,
    )
}

fn named<'a>(d: &'a mut FakeDesktop, title: &str) -> &'a mut Node {
    let id = d.id_of(title).0 as usize;
    &mut d.nodes[id]
}

/// One more element in the window.
fn add(d: &mut FakeDesktop, role: &str, title: &str) {
    let mut n = d.nodes[1].clone();
    n.id = NodeId(d.nodes.len() as u32);
    (n.role, n.title, n.parent) = (role.into(), title.into(), Some(NodeId(0)));
    d.nodes[0].children.push(n.id);
    d.nodes.push(n);
}

#[test]
fn a_done_is_taken_without_the_planner_when_the_screen_shows_the_effect_and_rests() {
    let drag = Action::DragAt {
        from: (40.0, 20.0),
        to: (340.0, 20.0),
    };
    let cases: Vec<(&str, Vec<(ResolvedAction, Change)>)> = vec![
        (
            "a key that changed something",
            vec![(press_key("b", true), |d| d.nodes[0].title = "Sent".into())],
        ),
        (
            "a drag that moved something",
            vec![(ra(drag, None), |d| {
                named(d, "Reply").frame.as_mut().unwrap().x = 300.0
            })],
        ),
        (
            "text over all of a field, and a return that sent it",
            vec![
                (cmd_a(), |d| named(d, "Body").role = "AXTextField".into()),
                (ra(Action::ReplaceText("new".into()), None), |d| {
                    named(d, "Body").value = Some("new".into())
                }),
                (press_key("return", false), |d| {
                    named(d, "Body").value = Some("".into())
                }),
            ],
        ),
    ];
    for (why, acts) in cases {
        let (mut s, _) = in_a_text("some text");
        assert_eq!(end_of(&mut s, &acts, STILL), (false, 100), "{why}");
    }
}

#[test]
fn a_fact_on_the_screen_against_the_end_still_asks_the_planner() {
    let new: Change = |d| d.nodes[0].title = "Sent".into();
    let cases: Vec<(&str, Vec<(ResolvedAction, Change)>)> = vec![
        (
            "a dialog came up",
            vec![(press_key("s", true), |d| {
                d.nodes[0].title = "Sent".into();
                add(d, "AXSheet", "Save as");
            })],
        ),
        ("nothing changed", vec![(press_key("s", true), |_| ())]),
        (
            "a menu item at the end, such as Save, changed nothing",
            vec![
                (press_key("b", true), new),
                (
                    ra(Action::MenuPath(vec!["File".into(), "Save".into()]), None),
                    |_| (),
                ),
            ],
        ),
        (
            "only the selection changed",
            vec![(press_key("space", false), |d| {
                named(d, "Body").selected = true
            })],
        ),
        (
            "something only came up beside it",
            vec![(press_key("space", false), |d| add(d, "AXButton", "Info"))],
        ),
        (
            "the click only put the cursor in a text",
            vec![(click_at((500.0, 350.0), 1), new)],
        ),
        (
            "an earlier command showed nothing",
            vec![(press_key("s", true), |_| ()), (press_key("b", true), new)],
        ),
        (
            "text before the old one",
            vec![(type_text(), |d| {
                named(d, "Body").value = Some("a closing linesome text".into())
            })],
        ),
        (
            "text in a field of one line that nothing has sent",
            vec![
                (cmd_a(), |d| named(d, "Body").role = "AXTextField".into()),
                (ra(Action::ReplaceText("new".into()), None), |d| {
                    named(d, "Body").value = Some("new".into())
                }),
            ],
        ),
        (
            "a value that still stands in its field after return, applied or not",
            vec![
                (press_key("b", true), |d| {
                    d.nodes[0].title = "Sent".into();
                    named(d, "Body").role = "AXTextField".into();
                }),
                (ra(Action::ReplaceText("18".into()), None), |d| {
                    named(d, "Body").value = Some("18".into())
                }),
                (press_key("return", false), |d| {
                    d.nodes[0].title = "Edited".into();
                    d.focus = None;
                }),
            ],
        ),
        (
            "a message still in its box after return",
            vec![
                (type_text(), |d| {
                    named(d, "Body").value = Some("some texta closing line".into());
                    d.nodes[0].role = "AXWebArea".into();
                }),
                (press_key("return", false), |d| {
                    named(d, "Body").value = Some("some texta closing line\n".into());
                }),
            ],
        ),
    ];
    for (why, acts) in cases {
        let (mut s, _) = in_a_text("some text");
        let (asked, took) = end_of(&mut s, &acts, STILL);
        assert!(asked, "{why}: taken");
        assert!(took <= 100, "{why}: {took} ms");
        let next = s.planner.started.last().unwrap();
        assert!(next.turn.asked_if_done, "{why}");
    }
    // Another app came to the front: what it shows is no effect of the key.
    let (mut s, _) = in_a_text("some text");
    let pe = s.planner.started[0].epoch;
    planner_line(&mut s, press_key("return", false), pe, Delivery::Sent);
    s.desk.app.pid += 1;
    let app = s.desk.app.clone();
    s.step(Input::Frontmost(app));
    assert_eq!(end_of(&mut s, &[], STILL), (true, 100));
}

#[test]
fn a_screen_that_does_not_come_to_rest_asks_after_half_a_second() {
    let (mut s, _) = in_a_text("some text");
    let new: Change = |d| d.nodes[0].title = "Sent".into();
    let moves = |s: &mut Sim, at: u64| named(&mut s.desk, "Send").value = Some(at.to_string());
    let act = [(press_key("b", true), new)];
    assert_eq!(end_of(&mut s, &act, moves), (true, 500));
    // One that comes to rest in time ends the task there.
    let (mut s, _) = in_a_text("some text");
    let moves = |s: &mut Sim, at: u64| {
        named(&mut s.desk, "Send").value = Some(at.min(200).to_string());
    };
    assert_eq!(end_of(&mut s, &act, moves), (false, 300));
    // A question that comes up meanwhile is not missed.
    let (mut s, _) = in_a_text("some text");
    let asks = |s: &mut Sim, _: u64| add(&mut s.desk, "AXSheet", "Replace it?");
    assert_eq!(end_of(&mut s, &act, asks), (true, 100));
}

#[test]
fn a_link_that_was_pressed_gets_a_moment_for_its_page() {
    fn page(d: &mut FakeDesktop, name: &str) {
        let page = d.nodes.iter_mut().find(|n| n.role == "AXWebArea");
        page.unwrap().title = format!("Page {name}");
        let link = d.nodes.iter_mut().find(|n| n.role == "AXLink");
        link.unwrap().title = format!("From {name}");
    }
    let pressed = |later| {
        let mut s = in_a_browser("Next");
        let link = s.desk.focus;
        let acts: [(_, Change); 2] = [
            (press_key("return", false), |d| page(d, "one")),
            (ra(Action::Press, link), |_| ()),
        ];
        end_of(&mut s, &acts, later)
    };
    let comes = |s: &mut Sim, at: u64| {
        if at == 300 {
            page(&mut s.desk, "two");
        }
    };
    assert_eq!(pressed(comes), (false, 400));
    assert_eq!(pressed(STILL), (true, 500));
}

#[test]
fn a_tree_that_time_cut_off_shows_nothing_and_is_read_again() {
    let (mut s, _) = in_a_text("some text");
    let pe = s.planner.started[0].epoch;
    planner_line(&mut s, press_key("b", true), pe, Delivery::Sent);
    said_done(&mut s);
    for _ in 0..5 {
        let mut half = s.desk.snapshot(s.now);
        half.nodes.truncate(3);
        half.cut = true;
        let req = s.last_req;
        s.step(Input::Snapshot {
            req,
            result: Ok(half),
        });
        assert_eq!(
            s.planner.started.len(),
            1,
            "taken for a change or an answer"
        );
        s.advance(100);
        s.step(Input::Tick);
    }
    s.snap();
    assert_eq!(s.planner.started.len(), 2);
}

#[test]
fn a_stop_ends_the_check_of_a_done() {
    let (mut s, _) = in_a_text("some text");
    let pe = s.planner.started[0].epoch;
    planner_line(&mut s, press_key("b", true), pe, Delivery::Sent);
    named(&mut s.desk, "Reply").title = "Undo".into();
    said_done(&mut s);
    s.snap();
    s.step(Input::Stop);
    s.advance(100);
    let fx = s.step(Input::Tick);
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    assert_eq!(s.planner.started.len(), 1);
}

/// A window with a page in it, and a button beside the page that is Stop while it loads.
fn in_a_browser(focus: &str) -> Sim {
    let (mut s, _) = in_a_text("some text");
    let d = &mut s.desk;
    named(d, "Reply").desc = "Reload".into();
    add(d, "AXWebArea", "Old page");
    add(d, "AXLink", "Next");
    d.nodes[0].children.pop();
    let (page, link) = (d.id_of("Old page"), d.id_of("Next"));
    named(d, "Next").parent = Some(page);
    named(d, "Old page").children = vec![link];
    d.focus_on(focus);
    s
}

#[test]
fn only_a_change_where_the_command_was_aimed_is_its_effect() {
    let cases: Vec<(&str, bool, Change)> = vec![
        ("another control", true, |d| {
            named(d, "Reply").title = "Undo".into()
        }),
        ("a call timer in the title", true, |d| {
            d.nodes[0].title = "Inbox (0:13)".into()
        }),
        ("a number in the field itself", true, |d| {
            named(d, "Body").value = Some("some text 2".into())
        }),
        ("the field itself", false, |d| {
            named(d, "Body").value = Some("some".into())
        }),
        ("the window", false, |d| d.nodes[0].title = "Sent".into()),
    ];
    for (why, asked, change) in cases {
        let (mut s, _) = in_a_text("some text");
        let act = [(press_key("delete", false), change)];
        assert_eq!(end_of(&mut s, &act, STILL), (asked, 100), "{why}");
    }
    // Nobody knows what a bare point was aimed at.
    let (mut s, _) = in_a_text("some text");
    let act: (_, Change) = (click_at(NOWHERE, 1), |d| d.nodes[0].title = "Sent".into());
    assert_eq!(end_of(&mut s, &[act], STILL), (true, 0));
}

#[test]
fn a_page_that_still_loads_is_not_the_end() {
    fn button(s: &mut Sim, desc: &str) {
        named(&mut s.desk, "Reply").desc = desc.into();
    }
    fn page_came(s: &mut Sim) {
        let page = s.desk.nodes.iter_mut().find(|n| n.role == "AXWebArea");
        page.unwrap().title = "New page".into();
        let link = s.desk.nodes.iter_mut().find(|n| n.role == "AXLink");
        link.unwrap().title = "Back".into();
    }
    let loads: Change = |d| named(d, "Reply").desc = "Stop".into();
    let act = || [(press_key("return", false), loads)];
    // On a link of the page, and in the address field.
    for focus in ["Next", "Body"] {
        let comes = |s: &mut Sim, at: u64| match at {
            200 => page_came(s),
            300 => button(s, "Reload"),
            _ => (),
        };
        let mut s = in_a_browser(focus);
        assert_eq!(end_of(&mut s, &act(), comes), (false, 400), "{focus}");
        let goes_on = |s: &mut Sim, at: u64| {
            if at == 100 {
                page_came(s);
            }
        };
        let mut s = in_a_browser(focus);
        assert_eq!(end_of(&mut s, &act(), goes_on), (true, 500), "{focus}");
        let only_named = |s: &mut Sim, at: u64| {
            if at == 100 {
                button(s, "Reload");
                let page = s.desk.nodes.iter_mut().find(|n| n.role == "AXWebArea");
                page.unwrap().title = "New page".into();
            }
        };
        let mut s = in_a_browser(focus);
        assert_eq!(end_of(&mut s, &act(), only_named), (true, 500), "{focus}");
    }
}

#[test]
fn something_that_shows_it_is_still_at_work_is_not_the_end() {
    let saving: Change = |d| {
        d.nodes[0].title = "Letter".into();
        named(d, "Reply").value = Some("Saving\u{2026}".into());
    };
    let act = [(press_key("s", true), saving)];
    let (mut s, _) = in_a_text("some text");
    assert_eq!(end_of(&mut s, &act, STILL), (true, 500));
    let ends = |s: &mut Sim, at: u64| {
        if at == 200 {
            named(&mut s.desk, "Reply").value = None;
        }
    };
    let (mut s, _) = in_a_text("some text");
    assert_eq!(end_of(&mut s, &act, ends), (false, 300));
    let bar: Change = |d| {
        d.nodes[0].title = "Letter".into();
        add(d, "AXProgressIndicator", "");
    };
    let (mut s, _) = in_a_text("some text");
    let act = [(press_key("s", true), bar)];
    assert_eq!(end_of(&mut s, &act, STILL), (true, 500));
}

#[test]
fn a_menu_or_a_list_that_a_key_opened_is_not_the_end() {
    fn list(d: &mut FakeDesktop, x: f64) {
        d.nodes[0].title = "Letter".into();
        add(d, "AXList", "Fonts");
        named(d, "Fonts").frame = Some(Rect {
            x,
            y: 0.0,
            w: 100.0,
            h: 100.0,
        });
    }
    let cases: Vec<(&str, (bool, u64), Change)> = vec![
        ("a menu", (true, 0), |d| {
            d.nodes[0].title = "Letter".into();
            add(d, "AXMenu", "");
        }),
        ("a list over a button", (true, 0), |d| list(d, 0.0)),
        ("a list beside it", (false, 100), |d| list(d, 700.0)),
    ];
    for (why, end, change) in cases {
        let (mut s, _) = in_a_text("some text");
        let act = [(press_key("space", false), change)];
        assert_eq!(end_of(&mut s, &act, STILL), end, "{why}");
    }
}

#[test]
fn a_tree_that_the_limits_cut_off_asks_at_once() {
    let most = crate::atlas::walk::WalkBudget::default();
    for (why, count, deep) in [
        ("nodes", most.max_nodes, false),
        ("depth", most.max_depth + 1, true),
    ] {
        let (mut s, _) = in_a_text("some text");
        let pe = s.planner.started[0].epoch;
        planner_line(&mut s, press_key("b", true), pe, Delivery::Sent);
        said_done(&mut s);
        let mut cut = s.desk.snapshot(s.now);
        while cut.nodes.len() < count + 6 * usize::from(deep) {
            let mut n = cut.nodes[1].clone();
            let last = cut.nodes.len() as u32 - 1;
            n.id = NodeId(last + 1);
            n.parent = Some(NodeId(if deep { last } else { 0 }));
            cut.nodes[if deep { last as usize } else { 0 }]
                .children
                .push(n.id);
            cut.nodes.push(n);
        }
        cut.cut = true;
        let req = s.last_req;
        s.step(Input::Snapshot {
            req,
            result: Ok(cut),
        });
        assert_eq!(s.planner.started.len(), 2, "{why}");
    }
}

#[test]
fn text_that_waits_to_be_sent_is_found_however_the_editor_writes_it() {
    let sent: Change = |d| d.nodes[0].title = "Letter".into();
    let line = "it's 5 o'clock - \"now\"";
    let cases: Vec<(&str, ResolvedAction, Change)> = vec![
        (
            "other quotes, spaces and dashes",
            ra(Action::ReplaceText(line.into()), None),
            |d| {
                let v = "it\u{2019}s\u{a0}5 o\u{2019}clock \u{2013} \u{201c}now\u{201d}";
                named(d, "Body").value = Some(v.into());
            },
        ),
        (
            "a message box of several lines, in no page",
            ra(Action::ReplaceText("see you".into()), None),
            |d| {
                named(d, "Body").value = Some("see you".into());
            },
        ),
        (
            "a value that was set",
            ra(Action::SetValue("18".into()), Some(NodeId(5))),
            |d| {
                named(d, "Body").value = Some("18".into());
            },
        ),
    ];
    for (why, act, typed) in cases {
        let (mut s, _) = in_a_text("");
        let body = named(&mut s.desk, "Body");
        if why.contains("several lines") {
            body.desc = "Message".into();
        } else {
            body.role = "AXTextField".into();
        }
        let acts = [(act, typed), (press_key("return", false), sent)];
        assert_eq!(end_of(&mut s, &acts, STILL), (true, 0), "{why}");
    }
}

#[test]
fn text_in_a_document_waits_for_nothing_but_in_a_box_for_messages_it_does() {
    type Place = fn(&mut FakeDesktop);
    let cases: Vec<(&str, bool, Place)> = vec![
        ("a document", false, |_| ()),
        ("a field of one line", true, |d| {
            named(d, "Body").role = "AXTextField".into()
        }),
        ("a page", true, |d| d.nodes[0].role = "AXWebArea".into()),
        ("an app for messages", true, |d| {
            d.app.bundle_id = "com.apple.MobileSMS".into()
        }),
        ("a box that says so", true, |d| {
            named(d, "Body").desc = "Message".into()
        }),
        ("a box of a few lines", true, |d| {
            named(d, "Body").frame.as_mut().unwrap().h = 50.0
        }),
        ("a terminal", true, |d| {
            d.app.bundle_id = "com.googlecode.iterm2".into()
        }),
    ];
    for (why, asked, place) in cases {
        for focus_stays in [true, false] {
            let (mut s, _) = in_a_text("some text");
            place(&mut s.desk);
            let app = s.desk.app.clone();
            s.step(Input::Frontmost(app.clone()));
            let typed: Change = |d| named(d, "Body").value = Some("some texta closing line".into());
            let mut acts = vec![(type_text(), typed)];
            if !focus_stays {
                // Where the cursor went says nothing about the box the text is in.
                acts.push((press_key("tab", false), |d| {
                    d.focus_on("Send");
                    d.nodes[0].title = "Letter".into();
                }));
            }
            for (a, _) in &mut acts {
                a.bundle_id = app.bundle_id.clone();
            }
            let (got, _) = end_of(&mut s, &acts, STILL);
            assert_eq!(got, asked, "{why}, the cursor stays: {focus_stays}");
        }
    }
}

/// "click Anna, type see you, done": each command did what it says, and nothing was sent.
#[test]
fn text_that_waits_is_seen_although_every_command_proves_itself() {
    let typed: Change = |d| named(d, "Body").value = Some("a closing line".into());
    let new = "a closing line";
    let body = Some(NodeId(5));
    for (why, asked, act, place) in [
        (
            "a message",
            true,
            type_text(),
            (|d| named(d, "Body").desc = "Message".into()) as Change,
        ),
        (
            "text over a field of one line",
            true,
            ra(Action::ReplaceText(new.into()), body),
            |d| named(d, "Body").role = "AXTextField".into(),
        ),
        (
            "a value of one",
            true,
            ra(Action::SetValue(new.into()), body),
            |d| named(d, "Body").role = "AXTextField".into(),
        ),
        ("a document", false, type_text(), |_| ()),
        (
            "a field that searches while it is typed into",
            false,
            type_text(),
            |d| named(d, "Body").role = "AXSearchField".into(),
        ),
    ] {
        let (mut s, _) = in_a_text("");
        place(&mut s.desk);
        let acts: [(_, Change); 2] = [(click_at((20.0, 15.0), 1), |_| ()), (act, typed)];
        // Where nothing waits it is taken at the first reading.
        assert_eq!(end_of(&mut s, &acts, STILL), (asked, 0), "{why}");
    }
}

/// What the limits left out was left out when the text was typed; what the time left out may be its field.
#[test]
fn after_proven_text_a_tree_that_was_cut_off_costs_no_look() {
    for by_time in [false, true] {
        let (mut s, _) = in_a_text("");
        let pe = s.planner.started[0].epoch;
        planner_line(&mut s, type_text(), pe, Delivery::Sent);
        said_done(&mut s);
        let mut cut = s.desk.snapshot(s.now);
        let most = crate::atlas::walk::WalkBudget::default().max_nodes;
        while !by_time && cut.nodes.len() < most {
            let mut n = cut.nodes[1].clone();
            n.id = NodeId(cut.nodes.len() as u32);
            cut.nodes[0].children.push(n.id);
            cut.nodes.push(n);
        }
        // A tree the limits cut off, all of it in view read; or the time ran out.
        (cut.cut, cut.view_cut) = (true, by_time);
        let req = s.last_req;
        let mut fx = s.step(Input::Snapshot {
            req,
            result: Ok(cut),
        });
        assert_eq!(last_state(&fx) == Some(UiState::Idle), !by_time, "{fx:?}");
        if by_time {
            s.advance(100);
            fx = s.step(Input::Tick);
            fx.extend(s.snap());
            assert_eq!(last_state(&fx), Some(UiState::Idle), "{fx:?}");
        }
        assert_eq!(s.planner.started.len(), 1);
    }
}

/// Time left something out of view out: that is no reason to look again, unless the field of the text is not there.
#[test]
fn after_proven_text_what_is_missing_out_of_view_costs_no_second_reading() {
    for (view_cut, gone, taken) in [
        (false, false, true),
        (true, false, false),
        (false, true, false),
    ] {
        let (mut s, _) = in_a_text("");
        let pe = s.planner.started[0].epoch;
        planner_line(&mut s, type_text(), pe, Delivery::Sent);
        said_done(&mut s);
        let mut cut = s.desk.snapshot(s.now);
        (cut.cut, cut.view_cut) = (true, view_cut);
        if gone {
            let body = cut.nodes.iter_mut().find(|n| n.title == "Body");
            body.unwrap().title = "Other".into();
        }
        let req = s.last_req;
        let fx = s.step(Input::Snapshot {
            req,
            result: Ok(cut),
        });
        let idle = last_state(&fx) == Some(UiState::Idle);
        assert_eq!(idle, taken, "{view_cut} {gone}: {fx:?}");
    }
}

/// A sheet without a title that says `text`.
fn open_sheet(d: &mut FakeDesktop, text: &str) {
    add(d, "AXSheet", "");
    add(d, "AXStaticText", text);
    d.nodes[0].children.pop();
    let at = d.nodes.len() - 2;
    let id = d.nodes[at].id;
    d.nodes[at + 1].parent = Some(id);
    d.nodes[at].children = vec![d.nodes[at + 1].id];
}

fn close_sheet(d: &mut FakeDesktop) {
    d.nodes.truncate(d.nodes.len() - 2);
    d.nodes[0].children.pop();
    d.nodes[0].title = "Letter".into();
}

/// A planner turn that began with such a sheet open.
fn with_a_sheet(text: &str) -> Sim {
    let (mut s, _) = in_a_text("some text");
    open_sheet(&mut s.desk, text);
    let epoch = s.planner.started[0].epoch;
    s.step(Input::PlannerReplan { epoch });
    s.snap();
    assert_eq!(s.planner.started.len(), 2);
    s
}

#[test]
fn a_sheet_in_the_place_of_another_one_is_a_new_one() {
    let fails: Change = |d| {
        close_sheet(d);
        open_sheet(d, "The disk is full");
    };
    let mut s = with_a_sheet("Save as");
    let act = [(press_key("return", false), fails)];
    assert_eq!(end_of(&mut s, &act, STILL), (true, 0));
    // The same one, which counts something.
    let counts: Change = |d| {
        close_sheet(d);
        open_sheet(d, "2 files left");
    };
    let mut s = with_a_sheet("3 files left");
    let act = [(press_key("return", false), counts)];
    assert_eq!(end_of(&mut s, &act, STILL), (false, 100));
}

#[test]
fn after_a_sheet_has_closed_there_is_time_for_what_comes_of_it() {
    let press = || press_key("return", false);
    let fails = |s: &mut Sim, at: u64| {
        if at == 300 {
            open_sheet(&mut s.desk, "The disk is full");
        }
    };
    for (later, want) in [(STILL, (false, 500)), (fails, (true, 300))] {
        // It was open when the planner looked, or its own command opened it.
        let mut s = with_a_sheet("Save as");
        assert_eq!(end_of(&mut s, &[(press(), close_sheet)], later), want);
        let (mut s, _) = in_a_text("some text");
        let opens: Change = |d| {
            d.nodes[0].title = "Draft".into();
            open_sheet(d, "Save as");
        };
        let acts = [(press_key("s", true), opens), (press(), close_sheet)];
        assert_eq!(end_of(&mut s, &acts, later), want);
        // Also where every command proves itself.
        let mut s = with_a_sheet("Save as");
        named(&mut s.desk, "Body").value = Some("".into());
        let save = ra(Action::Press, Some(s.desk.id_of("Reply")));
        let acts: [(_, Change); 2] = [
            (type_text(), |d| {
                named(d, "Body").value = Some("a closing line".into())
            }),
            (save, close_sheet),
        ];
        assert_eq!(end_of(&mut s, &acts, later), want);
    }
}

#[test]
fn the_log_says_why_a_done_was_taken_without_a_look() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());
    let mut s = Sim::new();
    planner_task(&mut s);
    said_done(&mut s);
    let (mut s, _) = in_a_text("some text");
    assert!(done_after(&mut s, &[cmd_a()]).is_some());
    assert!(done_after(&mut s, &[cmd_a()]).is_none());
    let lines = log_lines(logdir.path());
    for (what, why) in [
        ("done taken unseen", "(no commands)"),
        ("done not asked about again", "(cursor_only)"),
    ] {
        let said = |l: &&String| l.contains(what) && l.ends_with(why);
        // Other tests may write into the same log.
        assert!(lines.iter().any(|l| said(&l)), "{why}: {lines:#?}");
    }
}

#[test]
fn a_new_command_a_pause_or_a_failed_reading_ends_the_check() {
    let checking = || {
        let (mut s, _) = in_a_text("some text");
        let pe = s.planner.started[0].epoch;
        planner_line(&mut s, press_key("b", true), pe, Delivery::Sent);
        s.desk.nodes[0].title = "Letter".into();
        said_done_with(&mut s, Some("All set"));
        s
    };
    let mut s = checking();
    let mut fx = s.text("write another line and then stop there");
    fx.extend(s.snap());
    assert_eq!(s.planner.started.len(), 2);
    let next = &s.planner.started[1];
    assert!(!next.turn.asked_if_done);
    assert_eq!(next.msg, "write another line and then stop there");
    assert!(!format!("{fx:?}").contains("All set"), "{fx:?}");

    // The user took over; at the resume the task is no longer Atlas's to end.
    let mut s = checking();
    let mut fx = s.publish(Some(Signal::Pause));
    fx.extend(s.snap());
    s.advance(100);
    fx.extend(s.step(Input::Tick));
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    fx.extend(s.publish(Some(Signal::Resume)));
    fx.extend(s.snap());
    assert_eq!(last_state(&fx), Some(UiState::Idle));
    assert!(!format!("{fx:?}").contains("All set"), "{fx:?}");
    assert_eq!(s.planner.started.len(), 1);

    // A reading that fails twice says nothing: the planner looks for itself.
    let mut s = checking();
    let mut fx = a_reading_fails(&mut s);
    let req = s.last_req;
    fx.extend(s.step(Input::Snapshot {
        req,
        result: Err(SnapshotError::Failed("app gone".into())),
    }));
    fx.extend(s.snap());
    assert!(!format!("{fx:?}").contains("All set"), "{fx:?}");
    assert!(planner_starts(&fx)[0].turn.asked_if_done, "{fx:?}");
}

// ---- typing over a selection the planner made itself

#[test]
fn text_typed_right_after_the_planner_selected_a_part_goes_over_it() {
    let shift_left = || {
        ra(
            Action::Key(KeyCombo {
                key: "left".into(),
                shift: true,
                ..KeyCombo::default()
            }),
            None,
        )
    };
    let (_, at) = in_a_text("");
    let drag = Action::DragAt {
        from: at,
        to: (at.0 + 5.0, at.1),
    };
    for (why, a) in [
        ("double click", click_at(at, 2)),
        ("triple click", click_at(at, 3)),
        ("drag", ra(drag, None)),
        ("shift and an arrow", shift_left()),
        ("select", ra(Action::SelectText("text".into()), None)),
    ] {
        let (mut s, _) = in_a_text("some text");
        let pe = s.planner.started[0].epoch;
        planner_line(&mut s, a, pe, Delivery::Sent);
        assert_eq!(
            planner_line(&mut s, type_text(), pe, Delivery::Sent),
            "TypeOver",
            "{why}"
        );
        assert_eq!(
            planner_line(&mut s, type_text(), pe, Delivery::Sent),
            "TypeText",
            "{why}: only once"
        );
    }
}

#[test]
fn text_is_typed_over_no_selection_the_planner_did_not_make_there() {
    let (_, at) = in_a_text("");
    let elsewhere = (at.0 + 5000.0, at.1);
    for (why, a, d) in [
        ("one click", click_at(at, 1), Delivery::Sent),
        (
            "a double click elsewhere",
            click_at(elsewhere, 2),
            Delivery::Sent,
        ),
        (
            "a double click that did not go out",
            click_at(at, 2),
            Delivery::Refused(RefuseReason::Covered),
        ),
        (
            "another key",
            ra(
                Action::Key(KeyCombo {
                    key: "left".into(),
                    ..KeyCombo::default()
                }),
                None,
            ),
            Delivery::Sent,
        ),
    ] {
        let (mut s, _) = in_a_text("some text");
        let pe = s.planner.started[0].epoch;
        planner_line(&mut s, a, pe, d);
        if d != Delivery::Sent {
            s.step(Input::PlannerReplan { epoch: pe });
            s.snap();
        }
        assert_eq!(
            planner_line(&mut s, type_text(), pe, Delivery::Sent),
            "TypeText",
            "{why}"
        );
    }
}

#[test]
fn text_goes_over_what_a_one_line_field_selects_when_the_planner_enters_it() {
    // The address went behind the old one, which the browser had selected.
    let key = |key: &str, cmd: bool| {
        ra(
            Action::Key(KeyCombo {
                key: key.into(),
                cmd,
                ..KeyCombo::default()
            }),
            None,
        )
    };
    let typed = |role: &str, from: &str, act: Option<ResolvedAction>| {
        let (mut s, _) = in_a_text("some text");
        let i = s.desk.id_of("Body").0 as usize;
        s.desk.nodes[i].role = role.into();
        let pe = s.planner.started[0].epoch;
        s.desk.focus_on(from);
        let act = act.unwrap_or_else(|| ra(Action::Press, Some(s.desk.id_of("Body"))));
        planner_line(&mut s, act, pe, Delivery::Sent);
        s.desk.focus_on("Body");
        let view = s.desk.snapshot(s.now);
        let mut fx = s.action_in(&view, type_text(), pe);
        fx.extend(s.snap());
        performs(&fx)[0].action.action.clone()
    };
    let over = Action::TypeOver {
        text: "a closing line".into(),
        must: false,
    };
    let field = "AXTextField";
    let at = click_at((500.0, 350.0), 1);
    for act in [
        None,
        Some(at),
        Some(key("l", true)),
        Some(key("tab", false)),
    ] {
        assert_eq!(typed(field, "Reply", act.clone()), over, "{act:?}");
        // Several lines: what is selected there may be the user's.
        let area = typed("AXTextArea", "Reply", act.clone());
        assert_eq!(area.kind(), "TypeText", "{act:?}");
    }
    for (from, act) in [("Body", key("c", true)), ("Reply", key("left", false))] {
        assert_eq!(typed(field, from, Some(act)).kind(), "TypeText");
    }
}

// ---- A control that only opens a menu (109, 118, 137)

/// A planner task in a window whose "Reply" is a control of `role`.
fn with_a_control(role: &str) -> (Sim, ResolvedAction) {
    let mut s = Sim::new();
    let id = s.desk.id_of("Reply");
    s.desk.nodes[id.0 as usize].role = role.into();
    planner_task(&mut s);
    (s, ra(Action::Press, Some(id)))
}

fn closed_menus(fx: &[Effect]) -> Vec<Option<NodeId>> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::CloseMenu { node, .. } => Some(*node),
            _ => None,
        })
        .collect()
}

#[test]
fn a_press_that_only_opens_a_menu_does_not_prove_the_request_done() {
    for role in ["AXPopUpButton", "AXMenuButton"] {
        let (mut s, press) = with_a_control(role);
        let asked = done_after(&mut s, &[press]).expect(role);
        assert!(asked.turn.asked_if_done);
        let question = asked.turn.last_turn.last().unwrap();
        assert!(question.contains("is the result there"), "{question}");
        assert!(done_after(&mut s, &[]).is_none(), "{role}: seen now");
    }
    let (mut s, press) = with_a_control("AXButton");
    assert!(done_after(&mut s, &[press]).is_none());
    let (mut s, press) = with_a_control("AXButton");
    let menu = ra(Action::ShowMenu, press.target);
    assert!(done_after(&mut s, &[menu]).is_some());
}

#[test]
fn a_task_does_not_end_with_the_menu_it_opened_still_open() {
    let (mut s, press) = with_a_control("AXPopUpButton");
    let node = press.target.unwrap();
    let pe = s.planner.started[0].epoch;
    planner_line(&mut s, press.clone(), pe, Delivery::Sent);
    assert!(closed_menus(&said_done_with(&mut s, None)).is_empty());
    s.snap();
    // A command that did not go out leaves the menu as it is.
    planner_line(
        &mut s,
        ra(Action::Press, press.target),
        pe,
        Delivery::Refused(RefuseReason::Covered),
    );
    let fx = s.step(Input::PlannerDone { epoch: pe });
    assert_eq!(closed_menus(&fx), [Some(node)]);
    // Once, and not one of an earlier task.
    s.text("write a closing line and then stop there");
    s.snap();
    let pe = s.planner.started.last().unwrap().epoch;
    let fx = s.step(Input::PlannerDone { epoch: pe });
    assert!(closed_menus(&fx).is_empty());
}

#[test]
fn a_menu_is_left_alone_when_the_person_stopped_the_task_or_nothing_opened_one() {
    let (mut s, press) = with_a_control("AXPopUpButton");
    let pe = s.planner.started[0].epoch;
    planner_line(&mut s, press, pe, Delivery::Sent);
    assert!(closed_menus(&s.step(Input::Stop)).is_empty());
    let (mut s, press) = with_a_control("AXButton");
    let pe = s.planner.started[0].epoch;
    planner_line(&mut s, press, pe, Delivery::Sent);
    let fx = s.step(Input::PlannerDone { epoch: pe });
    assert!(closed_menus(&fx).is_empty());
}

#[test]
fn a_press_that_changed_nothing_sends_the_planner_to_the_menu_bar_at_once() {
    let told = |verify: VerifyOutcome| {
        let (mut s, press) = with_a_control("AXMenuButton");
        let pe = s.planner.started[0].epoch;
        let view = s.desk.snapshot(s.now);
        let mut fx = s.action_in(&view, press, pe);
        fx.extend(s.snap());
        let id = performs(&fx)[0].id;
        s.deliver(id, Delivery::Sent, verify);
        s.step(Input::PlannerReplan { epoch: pe });
        let fx = s.snap();
        let notes = planner_starts(&fx)[0].turn.last_turn.clone();
        notes.iter().any(|n| n.contains("the menu bar"))
    };
    assert!(told(VerifyOutcome::NoEvidence));
    assert!(!told(VerifyOutcome::Verified));
}

#[test]
fn an_entry_of_the_menu_bar_alone_only_opens_its_menu_too() {
    let menu = |path: &[&str]| {
        let path = path.iter().map(|p| p.to_string()).collect();
        ra(Action::MenuPath(path), None)
    };
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    assert!(done_after(&mut s, &[menu(&["View"])]).is_some());
    let fx = s.step(Input::PlannerDone { epoch: pe });
    assert_eq!(closed_menus(&fx), [None]);
    // With the choice in it: made, and nothing is open.
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    planner_line(&mut s, menu(&["View"]), pe, Delivery::Sent);
    planner_line(&mut s, menu(&["View", "Scientific"]), pe, Delivery::Sent);
    assert!(done_after(&mut s, &[]).is_none());
}

#[test]
fn a_done_leaves_the_menu_open_that_was_asked_for_and_closes_one_that_was_only_used() {
    /// The menus closed at the end of a task that did `before`, said done, and did `after` when it was asked.
    fn closed(before: &[&str], after: &[&str]) -> usize {
        let (mut s, press) = with_a_control("AXPopUpButton");
        let act = |what: &&str| match *what {
            "open" => press.clone(),
            "app" => ra(Action::OpenApp("Mail".into()), None),
            _ => ra(Action::MenuPath(vec!["View".into(), "Large".into()]), None),
        };
        let mut next = done_after(&mut s, &before.iter().map(act).collect::<Vec<_>>());
        if !after.is_empty() {
            assert!(next.is_some(), "{before:?}: not asked");
            next = done_after(&mut s, &after.iter().map(act).collect::<Vec<_>>());
        }
        assert!(next.is_some(), "the end must be seen here");
        closed_menus(&said_done_with(&mut s, None)).len()
    }
    // "Open the View menu": all it did, or all it did in an app it opened first.
    assert_eq!(closed(&["open"], &[]), 0);
    assert_eq!(closed(&["app", "open"], &[]), 0);
    // A choice was made in it, and it was opened again (137).
    assert_eq!(closed(&["open", "choose", "open"], &[]), 1);
    // Opened when it was asked whether the result is there.
    assert_eq!(closed(&["open"], &["choose", "open"]), 1);
}

// ---- In doubt nothing is typed over

/// What a `type` into the text "Body" of `role` becomes after `act`, with `focus` focused before it.
fn typed_after(role: &str, focus: Option<&str>, act: ResolvedAction) -> &'static str {
    let (mut s, _) = in_a_text("some text");
    let i = s.desk.id_of("Body").0 as usize;
    s.desk.nodes[i].role = role.into();
    let pe = s.planner.started[0].epoch;
    s.desk.focus = None;
    if let Some(f) = focus {
        s.desk.focus_on(f);
    }
    planner_line(&mut s, act, pe, Delivery::Sent);
    s.desk.focus_on("Body");
    planner_line(&mut s, type_text(), pe, Delivery::Sent)
}

#[test]
fn only_a_key_that_enters_a_field_lets_the_text_in_it_be_typed_over() {
    let key = |spec: &str| {
        let mut parts: Vec<&str> = spec.split('+').collect();
        let k = KeyCombo {
            key: parts.pop().unwrap().into(),
            cmd: parts.contains(&"cmd"),
            shift: parts.contains(&"shift"),
            opt: parts.contains(&"opt"),
            ctrl: parts.contains(&"ctrl"),
            ..KeyCombo::default()
        };
        ra(Action::Key(k), None)
    };
    let field = "AXTextField";
    // Whatever had the focus: the actuator looks whether the key selected all of the text.
    for enters in ["tab", "shift+tab", "cmd+l"] {
        for focus in [Some("Reply"), Some("Body"), None] {
            let typed = |role| typed_after(role, focus, key(enters));
            assert_eq!(typed(field), "TypeOver", "{enters} {focus:?}");
            assert_eq!(typed("AXTextArea"), "TypeText", "{enters} {focus:?}");
        }
    }
    for other in [
        "cmd+`",
        "cmd+1",
        "cmd+c",
        "cmd+tab",
        "ctrl+tab",
        "opt+tab",
        "cmd+shift+l",
    ] {
        for focus in [Some("Reply"), None] {
            assert_eq!(
                typed_after(field, focus, key(other)),
                "TypeText",
                "{other} {focus:?}"
            );
        }
    }
}

#[test]
fn a_field_that_is_pressed_or_clicked_is_entered_whatever_had_the_focus() {
    let press = || {
        let (s, _) = in_a_text("some text");
        ra(Action::Press, Some(s.desk.id_of("Body")))
    };
    let field = "AXTextField";
    for act in [press(), click_at((500.0, 350.0), 1)] {
        for focus in [Some("Reply"), Some("Body"), None] {
            assert_eq!(typed_after(field, focus, act.clone()), "TypeOver");
        }
    }
}

#[test]
fn a_select_that_was_not_seen_to_work_is_forgotten_and_stops_the_turn() {
    for (d, v) in [
        (Delivery::SentUncertain, VerifyOutcome::NoEvidence),
        (Delivery::Sent, VerifyOutcome::NoEvidence),
    ] {
        let (mut s, _) = in_a_text("some text");
        let pe = s.planner.started[0].epoch;
        let view = s.desk.snapshot(s.now);
        let select = ra(Action::SelectText("text".into()), None);
        let mut fx = s.action_in(&view, select, pe);
        fx.extend(s.snap());
        let id = performs(&fx)[0].id;
        s.deliver(id, d, v);
        if d == Delivery::SentUncertain {
            // The rest of the turn does not run.
            let view = s.desk.snapshot(s.now);
            let mut fx = s.action_in(&view, type_text(), pe);
            fx.extend(s.snap());
            assert!(performs(&fx).is_empty(), "{fx:?}");
            s.step(Input::PlannerReplan { epoch: pe });
            s.snap();
        }
        assert_eq!(
            planner_line(&mut s, type_text(), pe, Delivery::Sent),
            "TypeText",
            "{d:?}"
        );
    }
}

/// Read a checkout page's button was pressed for "click Place Order" without a question.
#[test]
fn a_click_that_orders_asks_first_and_one_on_a_list_of_orders_does_not() {
    for (label, asked) in [
        ("Place Order", true),
        ("Subscribe", true),
        ("Order history", false),
        ("Sort order", false),
        ("Reorder", false),
        ("Orders", false),
    ] {
        let mut s = Sim::new();
        s.desk = FakeDesktop::with_items(&[("AXButton", label), ("AXButton", "Close")]);
        s.text(&format!("click {label}"));
        let fx = s.snap();
        assert_eq!(asks(&fx).len(), usize::from(asked), "{label}: {fx:?}");
        assert_eq!(has_perform(&fx), !asked, "{label}: {fx:?}");
    }
}

/// The last line of a task's trace: how it ended, and by whom.
#[test]
fn a_traced_task_ends_with_a_line_that_says_how_and_by_whom() {
    use crate::atlas::trace::Trace;
    type End = fn(&mut Sim, &Trace);
    let cases: [(&str, &str, End); 2] = [
        ("Done", "planner", |s, t| {
            t.said("planner");
            said_done(s);
        }),
        ("Interrupted", "user", |s, _| {
            s.step(Input::Stop);
        }),
    ];
    for (outcome, by, end) in cases {
        let out = tempfile::tempdir().unwrap();
        let folder = out.path().as_os_str().to_owned();
        let trace = Trace::of(true, Some(folder));
        let mut s = Sim::new();
        s.rt.trace_to(trace.clone());
        planner_task(&mut s);
        end(&mut s, &trace);
        trace.flush();
        let files: Vec<_> = std::fs::read_dir(out.path()).unwrap().flatten().collect();
        assert_eq!(files.len(), 1, "{outcome}");
        let text = std::fs::read_to_string(files[0].path()).unwrap();
        let last: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(
            (
                last["kind"].as_str(),
                last["outcome"].as_str(),
                last["by"].as_str()
            ),
            (Some("end"), Some(outcome), Some(by)),
            "{text}"
        );
    }
}

// ---- A done that was not taken, and a planner that then only waits

/// The planner presses Reply, which shows nothing, and says done: it is not taken, and the planner looks again.
fn done_not_taken(s: &mut Sim) -> Epoch {
    let pe = planner_task(s);
    let (sent, unseen) = (Delivery::Sent, VerifyOutcome::NoEvidence);
    press_done_with(s, pe, "Reply", sent, unseen, true, None);
    s.snap();
    assert_eq!(s.planner.started.len(), 2);
    pe
}

/// The planner's turn was only a wait of so many ms.
fn only_waits(s: &mut Sim, pe: Epoch, ms: u64) -> Vec<Effect> {
    let waited = Input::PlannerIdle {
        epoch: pe,
        waited: true,
    };
    assert!(s.step(waited).is_empty());
    looks_again(s, pe, ms)
}

/// The next turn after so many ms, and nothing is said about the one before.
fn looks_again(s: &mut Sim, pe: Epoch, ms: u64) -> Vec<Effect> {
    s.advance(ms);
    let mut fx = s.step(Input::PlannerReplan { epoch: pe });
    fx.extend(s.snap());
    fx
}

const STANDS_STILL: &str = "nothing on the screen has changed";

fn told(s: &Sim) -> bool {
    let turn = &s.planner.started.last().unwrap().turn;
    turn.last_turn.iter().any(|l| l.contains(STANDS_STILL))
}

#[test]
fn a_done_that_was_not_taken_counts_when_the_screen_stands_still() {
    let mut s = Sim::new();
    let pe = done_not_taken(&mut s);
    assert!(!told(&s));
    // The first time the planner hears it, the second time that is the end.
    let fx = only_waits(&mut s, pe, 3_000);
    assert!(says(&fx).is_empty() && s.planner.started.len() == 3);
    assert!(told(&s));
    let fx = only_waits(&mut s, pe, 3_000);
    assert_eq!(says(&fx), [(DONE_I_THINK.to_string(), SayKind::Say)]);
    assert!(planner_starts(&fx).is_empty() && done_takens(&fx).is_empty());
    assert_eq!(last_state(&fx), Some(UiState::Idle));
    assert!(s.step(Input::PlannerReplan { epoch: pe }).is_empty());
}

#[test]
fn a_screen_that_changes_or_a_new_command_begins_the_count_again() {
    let mut s = Sim::new();
    let pe = done_not_taken(&mut s);
    only_waits(&mut s, pe, 3_000);
    // Something came: the planner looks at that first.
    s.desk
        .replace_items(&[("AXButton", "Reply"), ("AXButton", "Sent")]);
    only_waits(&mut s, pe, 3_000);
    assert!(!told(&s));
    only_waits(&mut s, pe, 3_000);
    assert!(told(&s));
    // It does something else: what it said before no longer counts.
    let id = planner_press(&mut s, "Sent", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    for _ in 0..4 {
        let fx = only_waits(&mut s, pe, 3_000);
        assert!(says(&fx).is_empty() && !told(&s), "{fx:?}");
    }
}

/// Without a done nobody has said that the work is finished, and one behind a command that did not go out was wrong.
#[test]
fn a_planner_that_waits_without_having_said_done_is_not_ended() {
    let mut s = Sim::new();
    let pe = planner_task_that_pressed(&mut s);
    let mut failed = Sim::new();
    let fe = planner_task(&mut failed);
    let covered = Delivery::Refused(RefuseReason::Covered);
    let unseen = VerifyOutcome::NoEvidence;
    press_done_with(&mut failed, fe, "Reply", covered, unseen, true, None);
    failed.snap();
    for (s, pe) in [(&mut s, pe), (&mut failed, fe)] {
        for _ in 0..5 {
            let fx = only_waits(s, pe, 3_000);
            assert!(says(&fx).is_empty() && !told(s), "{fx:?}");
        }
    }
}

/// The small model looks at a page that loads again and again: no wait of the planner, however long it takes.
#[test]
fn a_second_look_does_not_count_as_a_wait() {
    let mut s = Sim::new();
    let pe = done_not_taken(&mut s);
    for ms in [200, 700, 700, 2_000, 5_000] {
        let fx = looks_again(&mut s, pe, ms);
        assert!(says(&fx).is_empty() && !told(&s), "{fx:?}");
    }
    // It takes nothing back either.
    only_waits(&mut s, pe, 3_000);
    assert!(told(&s));
}

/// Lines that the port refuses never reach the runtime: the planner was still trying.
#[test]
fn a_planner_whose_lines_were_refused_has_not_waited() {
    let tried = |epoch| Input::PlannerIdle {
        epoch,
        waited: false,
    };
    let refused_done = |epoch| Input::PlannerRefusedDone {
        epoch,
        lines: vec!["no such entry".into()],
    };
    for turn in [&tried as &dyn Fn(Epoch) -> Input, &refused_done] {
        // Before the planner has heard that the screen stands still, and after it.
        for waits in [0, 1] {
            let mut s = Sim::new();
            let pe = done_not_taken(&mut s);
            for _ in 0..waits {
                only_waits(&mut s, pe, 3_000);
            }
            let name = format!("{:?} {waits}", turn(pe));
            s.advance(3_000);
            let asked = s.step(turn(pe));
            if !snapshot_requests(&asked).is_empty() {
                s.snap();
            }
            for _ in 0..4 {
                let fx = looks_again(&mut s, pe, 3_000);
                assert!(says(&fx).is_empty() && !told(&s), "{name} {fx:?}");
                let fx = only_waits(&mut s, pe, 3_000);
                assert!(says(&fx).is_empty() && !told(&s), "{name} {fx:?}");
            }
        }
    }
}

/// What a walk had no time for, or left out in view, may have changed.
#[test]
fn a_screen_that_was_not_read_whole_is_not_known_to_stand_still() {
    let mut s = Sim::new();
    let pe = done_not_taken(&mut s);
    for _ in 0..4 {
        s.advance(3_000);
        s.step(Input::PlannerIdle {
            epoch: pe,
            waited: true,
        });
        s.step(Input::PlannerReplan { epoch: pe });
        let mut snap = s.desk.snapshot(s.now);
        (snap.cut, snap.complete) = (true, false);
        let req = s.last_req;
        let fx = s.step(Input::Snapshot {
            req,
            result: Ok(snap),
        });
        assert!(says(&fx).is_empty() && !told(&s), "{fx:?}");
    }
}

// ---- Another app comes to the front under a running task

/// Another app is in front, with a Reply button of its own, without Atlas having done anything for it.
fn comes_to_the_front(s: &mut Sim, app: AppRef) {
    s.desk.app = app.clone();
    s.step(Input::Frontmost(app));
}

/// One planner line through its snapshot.
fn line_of_task(s: &mut Sim, action: Action, title: Option<&str>, pe: Epoch) -> Vec<Effect> {
    let view = s.desk.snapshot(s.now);
    line_on(s, &view, action, title, pe)
}

/// The same, written for the screen `view`.
fn line_on(
    s: &mut Sim,
    view: &Snapshot,
    action: Action,
    title: Option<&str>,
    pe: Epoch,
) -> Vec<Effect> {
    let line = ResolvedAction {
        action,
        target: title.map(|t| s.desk.id_of(t)),
        pid: view.app.pid,
        bundle_id: view.app.bundle_id.clone(),
    };
    let mut fx = s.action_in(view, line, pe);
    if !snapshot_requests(&fx).is_empty() {
        fx.extend(s.snap());
    }
    fx
}

fn hears_of(s: &Sim, app: &str) -> bool {
    let turn = &s.planner.started.last().unwrap().turn;
    (turn.last_turn.iter()).any(|l| l.contains("came to the front") && l.contains(app))
}

/// A task in Mail that pressed something a while ago.
fn task_in_mail(s: &mut Sim) -> Epoch {
    let pe = planner_task_that_pressed(s);
    s.step(Input::PlannerReplan { epoch: pe });
    s.snap();
    s.advance(20_000);
    pe
}

#[test]
fn a_task_does_not_follow_into_an_app_that_came_to_the_front_by_itself() {
    let mut s = Sim::new();
    let pe = task_in_mail(&mut s);
    let mail = s.desk.snapshot(s.now);
    comes_to_the_front(&mut s, calc_app());
    // The rest of the turn that was written for Mail.
    let fx = line_on(&mut s, &mail, Action::Press, Some("Reply"), pe);
    assert!(!has_perform(&fx), "{fx:?}");
    one_not_delivered(&fx, "other_app");
    for _ in 0..2 {
        s.step(Input::PlannerReplan { epoch: pe });
        s.snap();
        assert!(hears_of(&s, "Calculator"));
        // It may not press there although it sees that screen.
        let fx = line_of_task(&mut s, Action::Press, Some("Reply"), pe);
        assert!(!has_perform(&fx), "{fx:?}");
        one_not_delivered(&fx, "other_app");
    }
    // It names the app: then it may.
    s.step(Input::PlannerReplan { epoch: pe });
    s.snap();
    let fx = line_of_task(&mut s, Action::OpenApp("Calculator".into()), None, pe);
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let fx = line_of_task(&mut s, Action::Press, Some("Reply"), pe);
    assert!(has_perform(&fx), "{fx:?}");
}

#[test]
fn a_task_goes_on_when_its_own_app_is_in_front_again() {
    let mut s = Sim::new();
    let pe = task_in_mail(&mut s);
    comes_to_the_front(&mut s, calc_app());
    s.step(Input::PlannerReplan { epoch: pe });
    s.snap();
    assert!(hears_of(&s, "Calculator"));
    comes_to_the_front(&mut s, mail_app());
    s.step(Input::PlannerReplan { epoch: pe });
    s.snap();
    assert!(!hears_of(&s, "Calculator"));
    let fx = line_of_task(&mut s, Action::Press, Some("Reply"), pe);
    assert!(has_perform(&fx), "{fx:?}");
}

/// What a command of its own brings (a link that opens the browser, a file its app) needs no name.
#[test]
fn a_task_follows_into_the_app_that_its_own_command_brought() {
    for wait in [0, 5_000] {
        let mut s = Sim::new();
        let pe = task_in_mail(&mut s);
        let id = performs(&line_of_task(&mut s, Action::Press, Some("Reply"), pe))[0].id;
        s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        s.advance(wait);
        comes_to_the_front(&mut s, calc_app());
        s.step(Input::PlannerReplan { epoch: pe });
        s.snap();
        assert!(!hears_of(&s, "Calculator"));
        // From then on it works there, however long that takes.
        s.advance(60_000);
        let fx = line_of_task(&mut s, Action::Press, Some("Reply"), pe);
        assert!(has_perform(&fx), "{fx:?}");
    }
}

/// A big app needs its time to start; a command that did not go out brings nothing.
#[test]
fn an_app_that_a_task_opened_may_come_late_and_one_that_it_could_not_open_is_not_its_own() {
    let failed = Delivery::Refused(RefuseReason::Covered);
    for (sent, wait, own) in [
        (Delivery::Sent, 40_000, true),
        (Delivery::Sent, 90_000, false),
        (failed, 5_000, false),
    ] {
        let mut s = Sim::new();
        let pe = task_in_mail(&mut s);
        let open = Action::OpenApp("Numbers".into());
        let id = performs(&line_of_task(&mut s, open, None, pe))[0].id;
        s.deliver(id, sent, VerifyOutcome::NoEvidence);
        s.advance(wait);
        comes_to_the_front(&mut s, calc_app());
        s.step(Input::PlannerReplan { epoch: pe });
        s.snap();
        assert_eq!(hears_of(&s, "Calculator"), !own, "{sent:?} {wait}");
    }
}

/// The planner does what it was told, and the app that it opens is not in front yet: the other one was there before, if
/// only by a moment (the loop handles what has gathered with one time).
#[test]
fn opening_its_own_app_does_not_make_the_one_in_front_the_tasks() {
    for before in [0, 1_000] {
        let mut s = Sim::new();
        let pe = task_in_mail(&mut s);
        comes_to_the_front(&mut s, calc_app());
        s.advance(before);
        let open = Action::OpenApp("Mail".into());
        let id = performs(&line_of_task(&mut s, open, None, pe))[0].id;
        s.advance(100);
        s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
        looks_again(&mut s, pe, 500);
        assert!(hears_of(&s, "Calculator"), "{before}");
        let fx = line_of_task(&mut s, Action::Press, Some("Reply"), pe);
        one_not_delivered(&fx, "other_app");
        // It comes after all, and the other one comes over it much later.
        comes_to_the_front(&mut s, mail_app());
        looks_again(&mut s, pe, 500);
        assert!(!hears_of(&s, "Calculator"));
        s.advance(20_000);
        comes_to_the_front(&mut s, calc_app());
        looks_again(&mut s, pe, 500);
        assert!(hears_of(&s, "Calculator"), "{before}");
    }
}

/// When it came is what counts, not when the planner looks: its turn and a wait may take longer than that.
#[test]
fn an_app_that_a_click_brought_is_the_tasks_however_late_the_next_look_is() {
    let mut s = Sim::new();
    let pe = task_in_mail(&mut s);
    let press = |s: &mut Sim| {
        let id = performs(&line_of_task(s, Action::Press, Some("Reply"), pe))[0].id;
        s.advance(100);
        s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    };
    press(&mut s);
    s.advance(3_000);
    comes_to_the_front(&mut s, calc_app());
    looks_again(&mut s, pe, 14_000);
    assert!(!hears_of(&s, "Calculator"));
    press(&mut s);
    // With the next command an open: what came before it is the task's too.
    s.advance(3_000);
    comes_to_the_front(&mut s, mail_app());
    s.advance(14_000);
    let open = Action::OpenApp("Numbers".into());
    let id = performs(&line_of_task(&mut s, open, None, pe))[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    looks_again(&mut s, pe, 500);
    assert!(!hears_of(&s, "Mail"));
}

/// Two apps in one request: the first is there at once, the second needs its time, also with a click in between.
#[test]
fn an_app_that_came_does_not_end_the_time_of_the_one_opened_after_it() {
    let mut s = Sim::new();
    let pe = task_in_mail(&mut s);
    let act = |s: &mut Sim, action: Action, title: Option<&str>| {
        let id = performs(&line_of_task(s, action, title, pe))[0].id;
        s.advance(100);
        s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    };
    act(&mut s, Action::OpenApp("Calculator".into()), None);
    comes_to_the_front(&mut s, calc_app());
    looks_again(&mut s, pe, 2_000);
    act(&mut s, Action::OpenApp("Numbers".into()), None);
    looks_again(&mut s, pe, 1_000);
    act(&mut s, Action::Press, Some("Reply"));
    looks_again(&mut s, pe, 20_000);
    comes_to_the_front(&mut s, other_app());
    looks_again(&mut s, pe, 500);
    assert!(!hears_of(&s, &other_app().name));
}

// ---- What a menu held that did not have the name (Font Book)

fn menu_held(s: &mut Sim, epoch: Epoch, what: &str, holds: &str) {
    let (what, holds) = (what.to_string(), holds.to_string());
    let fx = s.step(Input::PlannerMenu { epoch, what, holds });
    assert!(fx.is_empty(), "{fx:?}");
}

#[test]
fn what_a_menu_holds_stays_in_the_history_of_the_task() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let turn = |s: &mut Sim| {
        let (sent, seen) = (Delivery::Sent, VerifyOutcome::Verified);
        let req = press_and_replan(s, "Reply", pe, sent, seen);
        (history_lines(&req).into_iter())
            .filter(|l| l.contains("menu"))
            .cloned()
            .collect::<Vec<_>>()
    };
    turn(&mut s);
    menu_held(&mut s, pe, "\"Rename\"", "\"New\", \"Delete\"");
    let first =
        "turn 1: then click \"Rename\" did not run: the menu that opened holds \"New\", \"Delete\"";
    for _ in 0..3 {
        assert_eq!(turn(&mut s), [first]);
    }
    // The same menu again is one line; another is one of its own.
    menu_held(&mut s, pe, "\"Edit Name\"", "\"New\", \"Delete\"");
    menu_held(&mut s, pe, "\"Rename\"", "\"Delete\"");
    let lines = turn(&mut s);
    assert!(lines.len() == 2 && lines[0].contains("Edit Name") && lines[1].contains("Rename"));
    // Another task has never seen them.
    menu_held(&mut s, Epoch(pe.0 + 7), "\"Rename\"", "\"Paste\"");
    s.step(Input::Stop);
    s.text("open Notes and then type ho");
    s.snap();
    let last = &s.planner.started.last().unwrap().turn.last_turn;
    assert!(
        !format!("{last:?}").contains("menu that opened"),
        "{last:?}"
    );
}

/// "Open Excel and Calculator": the second is there first, and the task works in it until the first has started.
#[test]
fn an_app_that_was_opened_first_may_come_after_the_one_opened_second() {
    let mut s = Sim::new();
    let pe = task_in_mail(&mut s);
    let act = |s: &mut Sim, action: Action, title: Option<&str>| {
        let id = performs(&line_of_task(s, action, title, pe))[0].id;
        s.advance(100);
        s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    };
    act(&mut s, Action::OpenApp("Numbers".into()), None);
    act(&mut s, Action::OpenApp("Calculator".into()), None);
    comes_to_the_front(&mut s, calc_app());
    for _ in 0..3 {
        looks_again(&mut s, pe, 500);
    }
    act(&mut s, Action::Press, Some("Reply"));
    looks_again(&mut s, pe, 20_000);
    comes_to_the_front(&mut s, other_app());
    looks_again(&mut s, pe, 500);
    assert!(!hears_of(&s, &other_app().name));
    // Both are there: a third one came by itself.
    s.advance(15_000);
    comes_to_the_front(&mut s, mail_app());
    looks_again(&mut s, pe, 500);
    assert!(hears_of(&s, "Mail"));
}

/// Once all that a task opened is there, a third app came by itself: whether there was a look between them or not, and
/// however often the same one was opened.
#[test]
fn no_app_is_waited_for_that_is_there_already() {
    let app = |name: &str| Action::OpenApp(name.into());
    let url = || Action::OpenUrl("https://example.com".into());
    let calc = || vec![calc_app()];
    let both = || vec![calc_app(), other_app()];
    for (what, opens, come) in [
        ("two", vec![app("Calculator"), app("Numbers")], both()),
        (
            "one twice",
            vec![app("Calculator"), app("calculator")],
            calc(),
        ),
        ("a page in it", vec![app("Calculator"), url()], calc()),
        ("its own", vec![app("Mail")], vec![]),
    ] {
        // The apps come while the last command still runs, or after it.
        for early in [false, true] {
            let mut s = Sim::new();
            let pe = task_in_mail(&mut s);
            let last = opens.len() - 1;
            for (i, open) in opens.iter().enumerate() {
                let id = performs(&line_of_task(&mut s, open.clone(), None, pe))[0].id;
                s.advance(100);
                if early && i == last {
                    come.iter()
                        .for_each(|a| comes_to_the_front(&mut s, a.clone()));
                }
                s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
            }
            if !early {
                come.iter()
                    .for_each(|a| comes_to_the_front(&mut s, a.clone()));
            }
            looks_again(&mut s, pe, 500);
            s.advance(15_000);
            let third = AppRef {
                pid: 901,
                bundle_id: "test.updater".into(),
                name: "Updater".into(),
            };
            comes_to_the_front(&mut s, third);
            looks_again(&mut s, pe, 500);
            assert!(hears_of(&s, "Updater"), "{what}, early: {early}");
        }
    }
}

/// Atlas does `action`, which takes 100 ms; `come` come to the front in that time.
fn does(s: &mut Sim, pe: Epoch, action: Action, come: &[AppRef], sent: Delivery) {
    let title = (action == Action::Press).then_some("Reply");
    let id = performs(&line_of_task(s, action, title, pe))[0].id;
    s.advance(100);
    come.iter().for_each(|a| comes_to_the_front(s, a.clone()));
    s.deliver(id, sent, VerifyOutcome::NoEvidence);
}

/// Whether an app that nobody knows, in front after so many ms, counts as one that came by itself.
fn strange_after(s: &mut Sim, pe: Epoch, ms: u64) -> bool {
    looks_again(s, pe, 500);
    s.advance(ms - 500);
    let updater = AppRef {
        pid: 901,
        bundle_id: "test.updater".into(),
        name: "Updater".into(),
    };
    comes_to_the_front(s, updater);
    looks_again(s, pe, 500);
    hears_of(s, "Updater")
}

/// Spotlight may show a pane of the app in front: nothing comes, and what the task does next keeps nothing open.
#[test]
fn a_name_that_never_comes_is_waited_for_no_longer_than_its_own_time() {
    for (acts, late) in [(12, 11_000), (6, 35_000)] {
        let mut s = Sim::new();
        let pe = task_in_mail(&mut s);
        does(
            &mut s,
            pe,
            Action::Spotlight("Displays".into()),
            &[],
            Delivery::Sent,
        );
        for _ in 0..acts {
            s.advance(5_000);
            does(&mut s, pe, Action::Press, &[], Delivery::Sent);
        }
        let open = Action::OpenApp("Calculator".into());
        does(&mut s, pe, open, &[], Delivery::Sent);
        comes_to_the_front(&mut s, calc_app());
        assert!(strange_after(&mut s, pe, late), "{acts}");
    }
    // Within that time it may still come, and what it brings with it comes soon after.
    let mut s = Sim::new();
    let pe = task_in_mail(&mut s);
    does(
        &mut s,
        pe,
        Action::Spotlight("Displays".into()),
        &[],
        Delivery::Sent,
    );
    s.advance(40_000);
    comes_to_the_front(&mut s, calc_app());
    assert!(!strange_after(&mut s, pe, 9_000));
}

/// An open that did not go out is not waited for, whatever came while it was tried; the one before it still is.
#[test]
fn an_open_that_failed_is_taken_back_and_no_other() {
    let failed = Delivery::Refused(RefuseReason::Covered);
    let open = |name: &str| Action::OpenApp(name.into());
    let mut s = Sim::new();
    let pe = task_in_mail(&mut s);
    does(&mut s, pe, open("Calculator"), &[], Delivery::Sent);
    does(&mut s, pe, open("Numbers"), &[calc_app()], failed);
    assert!(strange_after(&mut s, pe, 15_000));

    let mut s = Sim::new();
    let pe = task_in_mail(&mut s);
    does(&mut s, pe, open("Calculator"), &[], Delivery::Sent);
    does(&mut s, pe, open("Numbers"), &[], failed);
    looks_again(&mut s, pe, 20_000);
    comes_to_the_front(&mut s, calc_app());
    looks_again(&mut s, pe, 500);
    assert!(!hears_of(&s, "Calculator"));

    // An app that comes while a command fails was not brought by it.
    let mut s = Sim::new();
    let pe = task_in_mail(&mut s);
    does(&mut s, pe, open("Numbers"), &[calc_app()], failed);
    looks_again(&mut s, pe, 500);
    assert!(hears_of(&s, "Calculator"));
}

#[test]
fn the_planner_hears_what_a_field_shows_after_it_was_filled() {
    for (verify, shows) in [
        (VerifyOutcome::Verified, "month 3, day 15, year 2027"),
        (VerifyOutcome::NoEvidence, "month 3, day empty, year 2027"),
    ] {
        let (mut s, pe) = task_on_a_form();
        let id = types_into(&mut s, "2027-03-15", "month", pe)[0].0;
        s.step(Input::FieldShows {
            action_id: id,
            shows: shows.to_string(),
        });
        let delivery = match verify {
            VerifyOutcome::Verified => Delivery::Sent,
            VerifyOutcome::NoEvidence => Delivery::SentUncertain,
        };
        s.deliver(id, delivery, verify);
        s.step(Input::PlannerReplan { epoch: pe });
        let fx = s.snap();
        let notes = &planner_starts(&fx)[0].turn.last_turn;
        assert!(notes.iter().any(|n| n.contains(shows)), "{notes:?}");
    }
}
