// The executor, its input sources and the loop. Rules: the contract at the top of
// `executor.rs`. Almost everything runs synchronously (`Rig`, `EventLoop::iterate` with an injected
// clock). The few tests that start the loop thread wait with a deadline and never sleep blindly.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::action::RefuseReason;
use super::action::{Action, Hold, KeyCombo, ResolvedAction};
use super::actuate::anchor_of;
use super::confirm::{ConfirmAnswer, ConfirmRequest};
use super::exec_fakes::*;
use super::executor::*;
use super::fakes::{mail_app, FakeDesktop, MAIL_BUNDLE, MAIL_PID, OWN_PID};
use super::model::{AppRef, DeskEvent, Epoch, NodeId, Rect, SnapshotId};
use super::observe::EventLog;
use super::runtime::{
    Effect, Input, PlannerModel, PlannerRequest, Runtime, RuntimeConfig, TranscriptStage,
    UiDisposition, UiEvent, UiState, VoiceState, OPEN_EARLY,
};
use super::safety::AppPolicy;
use super::speech::{EndReason, SpeechEvent};
use super::takeover::Signal;

fn press(target: u32) -> ResolvedAction {
    ResolvedAction {
        action: Action::Press,
        target: Some(NodeId(target)),
        pid: MAIL_PID,
        bundle_id: MAIL_BUNDLE.into(),
    }
}

/// "Reply" is node 2 of the fake Mail window.
fn perform_fx(id: u64, epoch: Epoch) -> Effect {
    Effect::Perform {
        action_id: id,
        action: press(2),
        anchor: None,
        epoch,
        snap: SnapshotId(1),
    }
}

fn confirm_request() -> ConfirmRequest {
    ConfirmRequest {
        id: "c1".into(),
        summary: "Press \"Send\"".into(),
        app: "Mail".into(),
        reason: "lexicon".into(),
        detail: Some("send".into()),
        expires_at_ms: 40_000,
        rect: None,
    }
}

fn planner_request() -> PlannerRequest {
    PlannerRequest {
        msg: "open a new document".into(),
        model: PlannerModel::Haiku,
        epoch: Epoch(0),
        snapshot: FakeDesktop::mail().snapshot(1),
        turn: Default::default(),
    }
}

// ---------------------------------------------------------------------------
// Effects are carried out through the seams, in order
// ---------------------------------------------------------------------------

/// A rig whose picture of the screen waits as `waits` says, look after look.
fn with_a_picture_that_waits(waits: &[Option<bool>]) -> Rig {
    let env = Env::new();
    let desk = FakeDeskPort::new(&env.clock);
    let planner = SharedPlanner::new();
    let picture = planner.picture.clone();
    let rig = Rig::with(env, desk, planner, allowing_mail()).with_mail_in_front();
    picture.lock().unwrap().extend(waits);
    rig
}

#[test]
fn while_macos_asks_about_the_picture_nothing_is_read_or_done_and_the_task_goes_on_after_it() {
    let (waits, asks) = (Some(false), Some(true));
    let mut rig = with_a_picture_that_waits(&[waits, asks, asks, None]);
    rig.text("click Reply");
    assert_eq!(
        rig.trace_of(&["picture", "emit:say", "snapshot", "perform"]),
        vec![
            "picture",
            "emit:say",
            "picture",
            &format!("snapshot:{MAIL_PID}"),
            "perform:1",
        ]
    );
    assert!(rig.ui.all().iter().any(|(_, v)| v["text"] == MACOS_ASKS));
}

#[test]
fn a_picture_that_comes_by_itself_is_waited_for_without_a_word() {
    let mut rig = with_a_picture_that_waits(&[Some(false), Some(false), None]);
    rig.text("click Reply");
    let seen = rig.trace_of(&["picture", "emit:say", "perform"]);
    assert_eq!(seen, vec!["picture", "perform:1"]);
}

#[test]
fn a_kill_ends_the_wait_for_the_answer() {
    let mut rig = with_a_picture_that_waits(&[Some(true); 100]);
    let kill = rig.env.kill.clone();
    let hand = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        kill.store(true, Ordering::SeqCst);
    });
    rig.text("click Reply");
    hand.join().unwrap();
    assert!(rig.trace_of(&["snapshot", "perform"]).is_empty());
}

#[test]
fn a_question_that_comes_after_the_screen_was_read_holds_the_planner_and_the_same_request_goes_on()
{
    let asks = Some(true);
    let mut rig = with_a_picture_that_waits(&[None, asks, asks, None]);
    rig.text("please tidy up this message a little");
    assert_eq!(
        rig.trace_of(&["picture", "emit:say", "planner.start"]),
        vec!["picture", "emit:say", "picture", "planner.start"],
        "the picture that shows the question is taken again"
    );
    let started = lock(&rig.planner_started);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].msg, "please tidy up this message a little");
}

#[test]
fn a_question_that_comes_before_an_action_holds_the_action() {
    let asks = Some(true);
    let mut rig = with_a_picture_that_waits(&[None, asks, asks, None]);
    rig.text("click Reply");
    assert_eq!(
        rig.trace_of(&["snapshot", "emit:say", "perform"]),
        vec![&*format!("snapshot:{MAIL_PID}"), "emit:say", "perform:1"]
    );
}

#[test]
fn nothing_is_guessed_ahead_while_macos_asks() {
    let mut rig = with_a_picture_that_waits(&[Some(true)]);
    let now = rig.env.now();
    rig.exec
        .run_effects(vec![Effect::Speculate(planner_request())], now);
    assert!(rig.trace_of(&["planner"]).is_empty());
}

#[test]
fn the_hands_that_answer_macos_take_nothing_over() {
    let mut rig = with_a_picture_that_waits(&[None]);
    let picture = rig.picture.clone();
    lock(&picture).extend([Some(true); 200]);
    let cell = rig.env.cell.clone();
    let hand = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let idle = cell.idle();
        lock(&picture).clear();
        idle
    });
    rig.text("please tidy up this message a little");
    assert!(hand.join().unwrap(), "a click on Allow would be a takeover");
    assert!(!rig.env.cell.idle(), "the planner is at work again");
}

#[test]
fn a_question_that_nobody_answers_ends_the_task() {
    for request in ["click Reply", "please tidy up this message a little"] {
        for first in [None, Some(true)] {
            let mut rig = with_a_picture_that_waits(&[first]);
            lock(&rig.picture).extend([Some(true); 1000]);
            rig.exec.set_answer_within(Duration::from_millis(250));
            rig.text(request);
            assert!(
                rig.trace_of(&["perform", "planner.start"]).is_empty(),
                "{request}: {:?}",
                rig.trace()
            );
            let said = rig.ui.all();
            assert!(said.iter().any(|(_, v)| v["text"] == MACOS_STILL_ASKS));
            assert_eq!(rig.exec.board().state(), UiState::Idle, "{request}");
            assert!(rig.env.cell.idle());
        }
    }
}

#[test]
fn a_typed_click_runs_transcript_snapshot_perform_receipt_in_that_order() {
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    rig.text("click Reply");

    assert_eq!(
        rig.trace_of(&["emit:transcript", "snapshot", "perform", "emit:receipt"]),
        vec![
            "emit:transcript",
            "snapshot:100",
            "perform:1",
            "emit:receipt"
        ]
    );
    assert_eq!(rig.desk.perform_count(), 1);
    let rec = lock(&rig.desk.performs)[0].clone();
    assert_eq!(rec.action.action, Action::Press);
    assert_eq!(rec.action.pid, MAIL_PID);
    assert_eq!(
        rec.epoch,
        rig.env.epoch.current(),
        "Perform carries the epoch that is current"
    );
    assert_eq!(
        rec.snap,
        SnapshotId(1),
        "the desk is told which snapshot the action was resolved on"
    );

    let receipts = rig.ui.receipts();
    assert_eq!(receipts.len(), 1, "{:?}", rig.ui.all());
    assert_eq!(receipts[0]["type"], "receipt");
    assert_eq!(receipts[0]["action_id"], 1);
    assert_eq!(receipts[0]["disposition"], "delivered_verified");
}

#[test]
fn each_action_is_performed_through_the_snapshot_it_was_resolved_on() {
    // Two turns, two snapshots: the second Perform must name the second snapshot (the desk acts
    // through that snapshot's element table; the first one's table is stale by then).
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    rig.text("click Reply");
    rig.text("click Get Mail");
    let snaps: Vec<SnapshotId> = lock(&rig.desk.performs).iter().map(|p| p.snap).collect();
    assert_eq!(snaps, vec![SnapshotId(1), SnapshotId(2)]);
    let r = rig.ui.receipts();
    assert_eq!(r.len(), 2, "{:?}", rig.ui.all());
    assert!(
        r.iter().all(|x| x["disposition"] == "delivered_verified"),
        "{r:?}"
    );
}

#[test]
fn a_hand_crafted_perform_passes_its_snapshot_id_through_unchanged() {
    // Production: an evicted or unknown element table is the desk's `Refused(StaleRef)`.
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let e = rig.env.epoch.current();
    let now = rig.env.now();
    rig.exec.run_effects(
        vec![Effect::Perform {
            action_id: 1,
            action: press(2),
            anchor: None,
            epoch: e,
            snap: SnapshotId(99),
        }],
        now,
    );
    assert_eq!(
        lock(&rig.desk.performs)[0].snap,
        SnapshotId(99),
        "the executor passes `snap` through unchanged"
    );
}

// ---------------------------------------------------------------------------
// SnapshotTable: the per-snapshot element tables of a desk
// ---------------------------------------------------------------------------

#[test]
fn the_snapshot_table_finds_what_was_inserted_and_nothing_else() {
    let mut t: SnapshotTable<&str> = SnapshotTable::new(4);
    assert!(t.is_empty());
    t.insert(SnapshotId(1), "one");
    t.insert(SnapshotId(2), "two");
    assert_eq!(
        (
            t.get(SnapshotId(1)),
            t.get(SnapshotId(2)),
            t.get(SnapshotId(3))
        ),
        (Some(&"one"), Some(&"two"), None)
    );
    assert_eq!(t.len(), 2);
}

#[test]
fn the_snapshot_table_evicts_the_oldest_insertion_beyond_its_capacity() {
    let mut t: SnapshotTable<u32> = SnapshotTable::new(3);
    for i in 1..=5u32 {
        t.insert(SnapshotId(i), i);
    }
    assert_eq!(t.len(), 3);
    assert_eq!(
        (t.get(SnapshotId(1)), t.get(SnapshotId(2))),
        (None, None),
        "evicted"
    );
    assert_eq!(
        (
            t.get(SnapshotId(3)),
            t.get(SnapshotId(4)),
            t.get(SnapshotId(5))
        ),
        (Some(&3), Some(&4), Some(&5))
    );
}

#[test]
fn reinserting_an_id_replaces_it_and_makes_it_the_newest() {
    let mut t: SnapshotTable<&str> = SnapshotTable::new(2);
    t.insert(SnapshotId(1), "a");
    t.insert(SnapshotId(2), "b");
    t.insert(SnapshotId(1), "a2"); // 1 is now newer than 2
    t.insert(SnapshotId(3), "c"); // evicts 2, the oldest insertion
    assert_eq!(t.len(), 2);
    assert_eq!(
        (
            t.get(SnapshotId(1)),
            t.get(SnapshotId(2)),
            t.get(SnapshotId(3))
        ),
        (Some(&"a2"), None, Some(&"c"))
    );
}

#[test]
fn snapshot_id_zero_is_never_stored_and_zero_capacity_means_one() {
    let mut t: SnapshotTable<u8> = SnapshotTable::new(0);
    t.insert(SnapshotId(0), 9);
    assert!(t.is_empty());
    assert_eq!(t.get(SnapshotId(0)), None);
    t.insert(SnapshotId(1), 1);
    t.insert(SnapshotId(2), 2);
    assert_eq!(
        (t.len(), t.get(SnapshotId(1)), t.get(SnapshotId(2))),
        (1, None, Some(&2))
    );
    t.clear();
    assert!(t.is_empty());
    assert_eq!(t.get(SnapshotId(2)), None);
}

// ---------------------------------------------------------------------------
// act_gate: what the MacAct gate closure decides
// ---------------------------------------------------------------------------

struct GateEnv {
    epoch: super::epoch::EpochCell,
    kill: std::sync::atomic::AtomicBool,
    cell: super::takeover::TakeoverCell,
}

fn gate_env() -> GateEnv {
    GateEnv {
        epoch: super::epoch::EpochCell::default(),
        kill: std::sync::atomic::AtomicBool::new(false),
        cell: super::takeover::TakeoverCell::default(),
    }
}

fn gate(g: &GateEnv, expected: Epoch, secure: bool) -> Result<(), RefuseReason> {
    act_gate(&g.epoch, expected, &g.kill, &g.cell, secure)
}

#[test]
fn the_gate_is_open_when_nothing_is_wrong() {
    let g = gate_env();
    assert_eq!(gate(&g, g.epoch.current(), false), Ok(()));
}

#[test]
fn the_gate_refuses_a_moved_epoch_as_stale() {
    let g = gate_env();
    let old = g.epoch.current();
    g.epoch.bump();
    assert_eq!(gate(&g, old, false), Err(RefuseReason::StaleEpoch));
}

#[test]
fn the_gate_refuses_while_the_user_has_taken_over_or_the_keyboard_is_blind() {
    let g = gate_env();
    let e = g.epoch.current();
    g.cell.publish(true, false, 1);
    assert_eq!(gate(&g, e, false), Err(RefuseReason::UserActive), "paused");
    g.cell.publish(false, true, 1);
    assert_eq!(
        gate(&g, e, false),
        Err(RefuseReason::UserActive),
        "killed in the cell"
    );
    g.cell.reset();
    g.cell.set_keyboard_blind(true);
    assert_eq!(
        gate(&g, e, false),
        Err(RefuseReason::UserActive),
        "keyboard blind"
    );
    g.cell.set_keyboard_blind(false);
    assert_eq!(gate(&g, e, false), Ok(()));
}

#[test]
fn the_gate_reads_secure_event_input_live_and_refuses_while_it_is_on() {
    let g = gate_env();
    let e = g.epoch.current();
    // Was `UserActive`; Secure Event Input is not the user taking over, so it has
    // its own reason (the planner and the receipt say what is really in the way).
    assert_eq!(
        gate(&g, e, true),
        Err(RefuseReason::SecureInput),
        "Esc-Esc cannot be seen: nothing may act"
    );
    assert_eq!(gate(&g, e, false), Ok(()), "and it is not remembered");
}

#[test]
fn secure_input_wins_over_the_cell_going_blind_because_of_it() {
    // The tap publishes keyboard-blind into the cell for the same reason the live reading is on: the
    // reason must still be the secure input.
    let g = gate_env();
    let e = g.epoch.current();
    g.cell.set_keyboard_blind(true);
    assert_eq!(gate(&g, e, true), Err(RefuseReason::SecureInput));
    // A blind cell with no live secure input (the tap was disabled) stays a UserActive refusal.
    assert_eq!(gate(&g, e, false), Err(RefuseReason::UserActive));
}

#[test]
fn secure_input_never_hides_a_kill_a_takeover_or_a_moved_epoch() {
    let g = gate_env();
    let old = g.epoch.current();
    g.cell.publish(true, false, 1);
    assert_eq!(gate(&g, old, true), Err(RefuseReason::UserActive), "paused");
    g.cell.publish(false, true, 1);
    assert_eq!(
        gate(&g, old, true),
        Err(RefuseReason::UserActive),
        "killed in the cell"
    );
    g.cell.reset();
    g.epoch.bump();
    assert_eq!(gate(&g, old, true), Err(RefuseReason::StaleEpoch));
    g.kill.store(true, Ordering::SeqCst);
    assert_eq!(
        gate(&g, old, true),
        Err(RefuseReason::UserActive),
        "kill flag first"
    );
}

#[test]
fn the_gate_refuses_the_kill_flag_and_it_wins_over_a_moved_epoch() {
    let g = gate_env();
    let old = g.epoch.current();
    g.kill.store(true, Ordering::SeqCst);
    assert_eq!(gate(&g, old, false), Err(RefuseReason::UserActive));
    g.epoch.bump();
    assert_eq!(
        gate(&g, old, false),
        Err(RefuseReason::UserActive),
        "kill first, then epoch"
    );
}

#[test]
fn effects_returned_by_a_step_are_carried_out_in_list_order() {
    let mut rig = Rig::new(allowing_mail());
    let fx = vec![
        Effect::Ui(UiEvent::Transcript {
            session: None,
            text: "hi".into(),
            stage: TranscriptStage::Typed,
        }),
        Effect::CancelPlanner,
        Effect::AskConfirm(confirm_request()),
        Effect::Ui(UiEvent::State {
            state: UiState::Confirming,
            voice: VoiceState::Absent,
            reason: None,
            target_app: None,
        }),
        Effect::Ui(UiEvent::NotUnderstood {
            text: "x".into(),
            ambiguous: false,
        }),
    ];
    let now = rig.env.now();
    rig.exec.run_effects(fx, now);
    assert_eq!(
        rig.trace(),
        vec![
            "emit:transcript",
            "planner.cancel",
            "emit:confirm",
            "emit:state",
            "emit:transcript"
        ]
    );
}

#[test]
fn start_planner_is_handed_to_the_planner_port_unchanged() {
    let mut rig = Rig::new(allowing_mail());
    let req = planner_request();
    let now = rig.env.now();
    rig.exec
        .run_effects(vec![Effect::StartPlanner(req.clone())], now);
    assert_eq!(*lock(&rig.planner_started), vec![req]);
}

// ---------------------------------------------------------------------------
// The emitter gets the right channel names and payloads
// ---------------------------------------------------------------------------

#[test]
fn every_ui_event_goes_to_its_atlas_channel_with_its_wire_json() {
    let mut rig = Rig::new(allowing_mail());
    let req = confirm_request();
    let events = [
        UiEvent::State {
            state: UiState::Idle,
            voice: VoiceState::Connected,
            reason: None,
            target_app: None,
        },
        UiEvent::Transcript {
            session: Some(3),
            text: "hello".into(),
            stage: TranscriptStage::Final,
        },
        UiEvent::NotUnderstood {
            text: "blah".into(),
            ambiguous: true,
        },
        UiEvent::Receipt {
            action_id: 7,
            epoch: 2,
            disposition: UiDisposition::NotDelivered,
            retry_safe: true,
            reason: Some("denied".into()),
            ms: 12,
        },
        UiEvent::Confirm(req.clone()),
        UiEvent::ConfirmClosed {
            id: "c1".into(),
            outcome: super::runtime::ConfirmOutcome::Expired,
        },
    ];
    let expected_names = [
        "atlas://state",
        "atlas://transcript",
        "atlas://transcript",
        "atlas://receipt",
        "atlas://confirm",
        "atlas://confirm",
    ];
    let mut fx: Vec<Effect> = events.iter().cloned().map(Effect::Ui).collect();
    // The runtime's `AskConfirm` is not a `Ui` effect: the executor forwards it as `UiEvent::Confirm`.
    fx.push(Effect::AskConfirm(req.clone()));
    let now = rig.env.now();
    rig.exec.run_effects(fx, now);

    let got = rig.ui.all();
    assert_eq!(got.len(), 7, "{got:?}");
    for (i, ev) in events.iter().enumerate() {
        assert_eq!(got[i].0, expected_names[i], "channel of event {i}");
        assert_eq!(got[i].1, ev.to_json(), "payload of event {i}");
    }
    assert_eq!(got[6].0, "atlas://confirm");
    assert_eq!(got[6].1, UiEvent::Confirm(req).to_json());
    assert_eq!(got[6].1["type"], "confirm");
}

// ---------------------------------------------------------------------------
// Confirmations through the executor (the runtime decides, the executor shows and answers)
// ---------------------------------------------------------------------------

/// Ask for "click Send" and return the id of the confirmation on the confirm channel.
fn ask_send(rig: &mut Rig) -> String {
    rig.text("click Send");
    let sheets: Vec<_> = rig.ui.on("confirm");
    assert_eq!(sheets.len(), 1, "one sheet expected: {:?}", rig.ui.all());
    assert_eq!(sheets[0]["type"], "confirm");
    assert!(
        sheets[0]["summary"].as_str().unwrap_or("").contains("Send"),
        "{:?}",
        sheets[0]
    );
    sheets[0]["id"].as_str().expect("confirm id").to_string()
}

#[test]
fn click_send_shows_the_sheet_and_performs_nothing_until_answered() {
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let id = ask_send(&mut rig);
    assert!(!id.is_empty());
    assert_eq!(rig.desk.perform_count(), 0);
    assert!(rig.ui.receipts().is_empty());
}

#[test]
fn deny_sends_nothing_and_reports_denied_on_both_channels() {
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let id = ask_send(&mut rig);
    rig.send(Input::Confirm {
        req: id.clone(),
        answer: ConfirmAnswer::Deny,
    });

    assert_eq!(
        rig.desk.perform_count(),
        0,
        "a denied action must never reach the desktop"
    );
    let r = rig.ui.receipts();
    assert_eq!(r.len(), 1, "{:?}", rig.ui.all());
    assert_eq!(r[0]["disposition"], "not_delivered");
    assert_eq!(r[0]["reason"], "denied");
    assert_eq!(
        rig.ui.types_on("confirm"),
        vec!["confirm", "confirm_closed"]
    );
    assert_eq!(rig.ui.on("confirm")[1]["outcome"], "denied");
}

#[test]
fn once_performs_the_approved_action() {
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let id = ask_send(&mut rig);
    rig.send(Input::Confirm {
        req: id,
        answer: ConfirmAnswer::Once,
    });
    assert_eq!(rig.desk.perform_count(), 1);
    assert_eq!(rig.ui.on("confirm")[1]["outcome"], "approved");
    assert_eq!(rig.ui.receipts()[0]["disposition"], "delivered_verified");
}

#[test]
fn an_approved_click_on_a_read_name_is_done_when_the_point_still_says_it() {
    let label = super::resolver::AtPoint {
        role: "AXStaticText".into(),
        subrole: None,
        name: "Send".into(),
        frame: None,
        by: super::resolver::By::Text,
        lent: false,
    };
    for (now, done) in [(Some("Send"), 1), (Some("Delete"), 0), (None, 0)] {
        let env = Env::new();
        let desk = FakeDeskPort::new(&env.clock);
        let mut planner = SharedPlanner::new();
        planner.at_point = now;
        let mut rig = Rig::with(env, desk, planner, allowing_mail()).with_mail_in_front();
        let epoch = rig.env.epoch.current();
        rig.send(Input::Action {
            action: ResolvedAction {
                action: Action::ClickAt {
                    x: 3_000.0,
                    y: 3_000.0,
                    button: super::action::MouseButton::Left,
                    count: 1,
                    mods: Default::default(),
                },
                target: None,
                ..press(0)
            },
            snap: SnapshotId(0),
            anchor: Some(label.anchor()),
            epoch,
        });
        let id = rig.ui.on("confirm")[0]["id"].as_str().unwrap().to_string();
        rig.send(Input::Confirm {
            req: id,
            answer: ConfirmAnswer::Once,
        });
        assert_eq!(rig.desk.perform_count(), done, "{now:?}");
    }
}

#[test]
fn an_unknown_confirmation_id_changes_nothing() {
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let _ = ask_send(&mut rig);
    rig.send(Input::Confirm {
        req: "no-such-id".into(),
        answer: ConfirmAnswer::Once,
    });
    assert_eq!(rig.desk.perform_count(), 0);
    assert!(rig.ui.receipts().is_empty());
}

// ---------------------------------------------------------------------------
// Gates: epoch and kill flag are re-read right before the OS call
// ---------------------------------------------------------------------------

#[test]
fn a_perform_with_the_current_epoch_reaches_the_desktop_exactly_once() {
    let mut rig = Rig::new(allowing_mail());
    let e = rig.env.epoch.current();
    let now = rig.env.now();
    rig.exec.run_effects(vec![perform_fx(1, e)], now);
    assert_eq!(rig.desk.perform_count(), 1);
}

#[test]
fn a_perform_for_a_stale_epoch_is_skipped() {
    let mut rig = Rig::new(allowing_mail());
    let stale = rig.env.epoch.current();
    rig.env.epoch.bump();
    let now = rig.env.now();
    rig.exec.run_effects(vec![perform_fx(1, stale)], now);
    assert_eq!(rig.desk.perform_count(), 0);
    assert!(
        rig.ui.receipts().is_empty(),
        "a void perform reports nothing"
    );
}

#[test]
fn an_epoch_bump_between_two_effects_of_one_batch_skips_the_perform() {
    // The voice thread bumps while the executor is still emitting the UI events before the Perform.
    let mut rig = Rig::new(allowing_mail());
    let epoch = rig.env.epoch.clone();
    rig.ui.set_hook(move |name, _| {
        if name.ends_with("/state") {
            epoch.bump();
        }
    });
    let e = rig.env.epoch.current();
    let now = rig.env.now();
    rig.exec.run_effects(
        vec![
            Effect::Ui(UiEvent::State {
                state: UiState::Acting,
                voice: VoiceState::Absent,
                reason: None,
                target_app: None,
            }),
            perform_fx(1, e),
        ],
        now,
    );
    assert_eq!(
        rig.desk.perform_count(),
        0,
        "the epoch moved after the runtime decided, before the OS call"
    );
}

#[test]
fn with_the_kill_flag_set_queued_performs_and_snapshots_are_dropped() {
    let mut rig = Rig::new(allowing_mail());
    let e = rig.env.epoch.current();
    rig.env.kill.store(true, Ordering::SeqCst);
    let now = rig.env.now();
    rig.exec.run_effects(
        vec![
            perform_fx(1, e),
            Effect::TakeSnapshot {
                app: mail_app(),
                req: 5,
            },
            perform_fx(2, e),
        ],
        now,
    );
    assert_eq!(rig.desk.perform_count(), 0);
    assert_eq!(rig.desk.snapshot_count(), 0);
}

#[test]
fn performs_of_one_batch_run_in_order_and_never_overlap() {
    let mut rig = Rig::new(allowing_mail());
    let e = rig.env.epoch.current();
    let now = rig.env.now();
    rig.exec.run_effects(
        vec![perform_fx(1, e), perform_fx(2, e), perform_fx(3, e)],
        now,
    );
    let ids: Vec<u64> = lock(&rig.desk.performs).iter().map(|p| p.id).collect();
    assert_eq!(ids, vec![1, 2, 3]);
    assert_eq!(
        rig.desk.max_active.load(Ordering::SeqCst),
        1,
        "one desktop call at a time"
    );
}

#[test]
fn a_kill_raised_during_the_first_perform_drops_the_queued_second() {
    let env = Env::new();
    let mut desk = FakeDeskPort::new(&env.clock);
    let kill = env.kill.clone();
    desk.know(SnapshotId(1));
    desk.before_perform = Some(Box::new(move |id| {
        if id == 1 {
            kill.store(true, Ordering::SeqCst);
        }
    }));
    let mut rig = Rig::with(env, desk, SharedPlanner::new(), allowing_mail());
    let e = rig.env.epoch.current();
    let now = rig.env.now();
    rig.exec
        .run_effects(vec![perform_fx(1, e), perform_fx(2, e)], now);
    let ids: Vec<u64> = lock(&rig.desk.performs).iter().map(|p| p.id).collect();
    assert_eq!(
        ids,
        vec![1],
        "the kill flag is read again before the second Perform"
    );
}

// ---------------------------------------------------------------------------
// The on-screen presence (step label and target outline) around a Perform
// ---------------------------------------------------------------------------

const REPLY_FRAME: Rect = Rect {
    x: 120.0,
    y: 80.0,
    w: 64.0,
    h: 22.0,
};

/// A Perform on the fake Mail "Reply" button whose recorded anchor carries `frame`.
fn framed_perform(id: u64, epoch: Epoch, frame: Option<Rect>) -> Effect {
    let mut desk = FakeDesktop::mail();
    let reply = desk.id_of("Reply");
    let mut anchor = anchor_of(&desk.snapshot(1), reply);
    anchor.frame = frame;
    Effect::Perform {
        action_id: id,
        action: press(2),
        anchor: Some(anchor),
        epoch,
        snap: SnapshotId(1),
    }
}

#[test]
fn a_perform_with_a_target_frame_emits_step_then_highlight_before_the_os_call_and_clears_after_it()
{
    let mut rig = Rig::new(allowing_mail());
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    rig.exec
        .run_effects(vec![framed_perform(4, e, Some(REPLY_FRAME))], now);
    // (A hand-crafted Perform has no in-flight turn in the runtime, so no receipt follows; the typed-click
    // test below pins the receipt's place.)
    assert_eq!(
        rig.trace_of(&["emit:step", "emit:highlight", "perform"]),
        vec!["emit:step", "emit:highlight", "perform:4", "emit:highlight"],
        "{:?}",
        rig.trace()
    );
    let hl = rig.ui.on("highlight");
    assert_eq!(
        hl[0],
        serde_json::json!({"type": "highlight", "rect": {"x": 120.0, "y": 80.0, "w": 64.0, "h": 22.0}, "action_id": 4})
    );
    assert_eq!(
        hl[1],
        serde_json::json!({"type": "highlight_clear", "action_id": 4})
    );
    assert_eq!(
        rig.ui.on("step"),
        vec![serde_json::json!({"type": "step", "action_id": 4, "text": "Pressing Reply"})]
    );
}

#[test]
fn a_perform_without_a_target_frame_has_a_step_but_no_outline() {
    let mut rig = Rig::new(allowing_mail());
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    rig.exec
        .run_effects(vec![framed_perform(1, e, None), perform_fx(2, e)], now);
    assert_eq!(
        rig.ui.on("highlight"),
        Vec::<serde_json::Value>::new(),
        "nothing to draw around"
    );
    assert_eq!(
        rig.ui.on("step").len(),
        2,
        "every performed action announces its step"
    );
    assert_eq!(rig.desk.perform_count(), 2);
}

// ---- The AI cursor around a pointer action

#[test]
fn a_press_flies_the_cursor_to_the_center_presses_and_rests_around_the_os_call() {
    let mut rig = Rig::new(allowing_mail());
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    rig.exec
        .run_effects(vec![framed_perform(4, e, Some(REPLY_FRAME))], now);
    assert_eq!(
        rig.trace_of(&["emit:cursor", "perform"]),
        vec!["emit:cursor", "emit:cursor", "perform:4", "emit:cursor"],
        "{:?}",
        rig.trace()
    );
    let c = rig.ui.on("cursor");
    let at = |phase: &str| serde_json::json!({"type": "cursor", "x": 152.0, "y": 91.0, "action_id": "4", "label": "Reply", "phase": phase});
    // The fly says how long the flight takes (its first appearance: FIRST_GLIDE_MS).
    let mut fly = at("fly");
    fly["ms"] = serde_json::json!(FIRST_GLIDE_MS);
    assert_eq!(c, vec![fly, at("press"), at("rest")]);
}

#[test]
fn a_coordinate_click_and_a_drag_move_the_cursor_to_their_points() {
    use crate::atlas::action::{Action, MouseButton, ResolvedAction};
    let mut rig = Rig::new(allowing_mail());
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    let act = |action| ResolvedAction {
        action,
        target: None,
        pid: crate::atlas::fakes::MAIL_PID,
        bundle_id: crate::atlas::fakes::MAIL_BUNDLE.into(),
    };
    let fx = |id, action| Effect::Perform {
        action_id: id,
        action: act(action),
        anchor: None,
        epoch: e,
        snap: SnapshotId(1),
    };
    rig.exec.run_effects(
        vec![
            fx(
                1,
                Action::ClickAt {
                    x: 300.0,
                    y: 350.0,
                    button: MouseButton::Left,
                    count: 1,
                    mods: Default::default(),
                },
            ),
            fx(
                2,
                Action::DragAt {
                    from: (10.0, 20.0),
                    to: (30.0, 40.0),
                },
            ),
        ],
        now,
    );
    let c = rig.ui.on("cursor");
    let xy = |v: &serde_json::Value| {
        (
            v["x"].as_f64().unwrap(),
            v["y"].as_f64().unwrap(),
            v["phase"].as_str().unwrap().to_string(),
        )
    };
    let got: Vec<_> = c.iter().map(xy).collect();
    assert_eq!(
        got,
        vec![
            (300.0, 350.0, "fly".to_string()),
            (300.0, 350.0, "press".to_string()),
            (300.0, 350.0, "rest".to_string()),
            (10.0, 20.0, "fly".to_string()),
            (10.0, 20.0, "press".to_string()),
            (30.0, 40.0, "rest".to_string()),
        ]
    );
    assert!(c[0]["label"].is_null());
}

// Cursor-first UI: a hover flies the AI cursor to its point and lets it rest there. It presses nothing, so there
// is no `press` phase (no ripple), and the step line says what is going on.
#[test]
fn a_hover_flies_the_cursor_to_its_point_and_rests_without_a_press() {
    use crate::atlas::action::{Action, ResolvedAction};
    let mut rig = Rig::new(allowing_mail());
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    rig.exec.run_effects(
        vec![Effect::Perform {
            action_id: 5,
            action: ResolvedAction {
                action: Action::Hover { x: 300.0, y: 350.0 },
                target: None,
                pid: crate::atlas::fakes::MAIL_PID,
                bundle_id: crate::atlas::fakes::MAIL_BUNDLE.into(),
            },
            anchor: None,
            epoch: e,
            snap: SnapshotId(1),
        }],
        now,
    );
    let c = rig.ui.on("cursor");
    let got: Vec<(f64, f64, String)> = c
        .iter()
        .map(|v| {
            (
                v["x"].as_f64().unwrap(),
                v["y"].as_f64().unwrap(),
                v["phase"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (300.0, 350.0, "fly".to_string()),
            (300.0, 350.0, "rest".to_string())
        ],
        "{:?}",
        rig.ui.all()
    );
    assert!(
        c[0]["ms"].as_u64().is_some(),
        "the fly says how long it takes"
    );
    let steps = rig.ui.on("step");
    assert_eq!(steps.len(), 1, "{:?}", rig.ui.all());
    assert!(
        steps[0]["text"].as_str().unwrap().starts_with("Hovering"),
        "{:?}",
        steps[0]
    );
    assert_eq!(rig.desk.perform_count(), 1);
}

const SEND_FRAME: Rect = Rect {
    x: 600.0,
    y: 400.0,
    w: 120.0,
    h: 40.0,
};

// Cursor-first UI: the question goes where the target is, so the confirm carries the target's frame.
#[test]
fn a_confirm_for_a_framed_target_carries_its_frame_and_an_unframed_one_carries_null() {
    let env = Env::new();
    let mut desk = FakeDeskPort::new(&env.clock);
    for n in desk.desk.nodes.iter_mut().filter(|n| n.title == "Send") {
        n.frame = Some(SEND_FRAME);
    }
    let mut rig = Rig::with(env, desk, SharedPlanner::new(), allowing_mail()).with_mail_in_front();
    ask_send(&mut rig);
    let sheet = rig.ui.on("confirm")[0].clone();
    assert_eq!(
        sheet["rect"],
        serde_json::json!({"x": 600.0, "y": 400.0, "w": 120.0, "h": 40.0}),
        "{sheet:?}"
    );

    let mut bare = Rig::new(allowing_mail()).with_mail_in_front();
    ask_send(&mut bare);
    let sheet = bare.ui.on("confirm")[0].clone();
    assert!(
        sheet.as_object().unwrap().contains_key("rect"),
        "the key is always there: {sheet:?}"
    );
    assert!(sheet["rect"].is_null(), "{sheet:?}");
}

#[test]
fn an_action_with_no_pointer_moves_no_cursor_and_a_skipped_one_neither() {
    let mut rig = Rig::new(allowing_mail());
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    rig.exec.run_effects(vec![perform_fx(1, e)], now);
    rig.env.epoch.bump();
    rig.exec
        .run_effects(vec![framed_perform(2, e, Some(REPLY_FRAME))], now);
    assert!(rig.ui.on("cursor").is_empty(), "{:?}", rig.ui.all());
}

#[test]
fn a_skipped_perform_shows_neither_a_step_nor_an_outline() {
    let mut rig = Rig::new(allowing_mail());
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    rig.env.epoch.bump();
    rig.exec
        .run_effects(vec![framed_perform(1, e, Some(REPLY_FRAME))], now);
    rig.env.kill.store(true, Ordering::SeqCst);
    let e2 = rig.env.epoch.current();
    rig.exec
        .run_effects(vec![framed_perform(2, e2, Some(REPLY_FRAME))], now);
    assert_eq!(rig.desk.perform_count(), 0);
    assert!(rig.ui.on("highlight").is_empty(), "{:?}", rig.ui.all());
    assert!(rig.ui.on("step").is_empty(), "{:?}", rig.ui.all());
}

#[test]
fn a_panicking_perform_still_clears_its_outline() {
    let env = Env::new();
    let mut desk = FakeDeskPort::new(&env.clock);
    desk.know(SnapshotId(1));
    desk.before_perform = Some(Box::new(|_| panic!("fake perform panic")));
    let mut rig = Rig::with(env, desk, SharedPlanner::new(), allowing_mail());
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    rig.exec
        .run_effects(vec![framed_perform(3, e, Some(REPLY_FRAME))], now);
    assert_eq!(
        rig.ui.types_on("highlight"),
        vec!["highlight", "highlight_clear"],
        "{:?}",
        rig.ui.all()
    );
}

#[test]
fn a_real_typed_click_on_a_framed_target_outlines_it_then_clears_before_the_receipt() {
    // End to end through the runtime: a snapshot whose "Reply" button has a frame.
    let env = Env::new();
    let mut desk = FakeDeskPort::new(&env.clock);
    for n in desk.desk.nodes.iter_mut().filter(|n| n.title == "Reply") {
        n.frame = Some(REPLY_FRAME);
    }
    let mut rig = Rig::with(env, desk, SharedPlanner::new(), allowing_mail()).with_mail_in_front();
    rig.text("click Reply");
    assert_eq!(
        rig.trace_of(&[
            "snapshot",
            "emit:step",
            "emit:highlight",
            "perform",
            "emit:receipt"
        ]),
        vec![
            "snapshot:100",
            "emit:step",
            "emit:highlight",
            "perform:1",
            "emit:highlight",
            "emit:receipt"
        ],
        "{:?}",
        rig.trace()
    );
    assert_eq!(rig.ui.on("highlight")[0]["rect"]["w"], 64.0);
}

// ---------------------------------------------------------------------------
// Kill and takeover during an in-flight Perform are reflected
// ---------------------------------------------------------------------------

#[test]
fn a_kill_during_an_in_flight_perform_is_reflected_voids_the_late_delivery_and_is_absorbing_until_reset(
) {
    let env = Env::new();
    let mut desk = FakeDeskPort::new(&env.clock);
    // The input tap thread sees Esc, Esc while the executor is inside the OS call.
    let (cell, clock) = (env.cell.clone(), env.clock.clone());
    desk.before_perform = Some(Box::new(move |_| cell.publish(true, true, clock.now_ms())));
    let mut rig = Rig::with(env, desk, SharedPlanner::new(), allowing_mail()).with_mail_in_front();

    rig.text("click Reply");
    assert_eq!(rig.desk.perform_count(), 1);
    assert_eq!(
        rig.ui.states().last().map(String::as_str),
        Some("killed"),
        "{:?}",
        rig.ui.all()
    );
    // The late delivery of a killed turn: one honest receipt
    // with reason "interrupted". Never a normal verified receipt for a turn the user killed.
    let late = rig.ui.receipts();
    assert!(late.len() <= 1, "{late:?}");
    assert!(
        late.iter().all(|r| r["reason"] == "interrupted"),
        "{late:?}"
    );
    assert!(
        rig.env.kill.load(Ordering::SeqCst),
        "the kill flag the actuator reads is set"
    );
    assert!(
        rig.planner_cancels.load(Ordering::SeqCst) >= 1,
        "a kill always cancels the planner"
    );

    // A new command after the kill re-arms first and is then handled normally.
    let perfs = rig.desk.perform_count();
    // (This rig's fake raises Esc-Esc again inside every perform, so the flag is set again after.)
    rig.text("click Get Mail");
    assert_eq!(rig.desk.perform_count(), perfs + 1);
    let perfs = rig.desk.perform_count();

    // Reset re-arms too.
    rig.send(Input::Reset);
    assert_eq!(rig.ui.states().last().map(String::as_str), Some("idle"));
    assert!(!rig.env.kill.load(Ordering::SeqCst));
    rig.text("click Get Mail");
    assert_eq!(rig.desk.perform_count(), perfs + 1);
}

#[test]
fn a_new_utterance_while_the_app_is_being_read_voids_the_turn() {
    let env = Env::new();
    let mut desk = FakeDeskPort::new(&env.clock);
    let epoch = env.epoch.clone();
    desk.before_snapshot = Some(Box::new(move || {
        epoch.bump();
    }));
    let mut rig = Rig::with(env, desk, SharedPlanner::new(), allowing_mail()).with_mail_in_front();
    rig.text("click Reply");
    assert_eq!(rig.desk.perform_count(), 0);
    assert!(rig.ui.receipts().is_empty(), "{:?}", rig.ui.all());
}

// ---------------------------------------------------------------------------
// A panic in one effect does not kill the loop
// ---------------------------------------------------------------------------

#[test]
fn a_panicking_perform_is_survived_and_reported_as_delivered_unverified() {
    let env = Env::new();
    let mut desk = FakeDeskPort::new(&env.clock);
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    desk.before_perform = Some(Box::new(move |_| {
        if c.fetch_add(1, Ordering::SeqCst) == 0 {
            panic!("fake perform panic");
        }
    }));
    let mut rig = Rig::with(env, desk, SharedPlanner::new(), allowing_mail()).with_mail_in_front();

    rig.text("click Reply"); // must not unwind out of `handle`
    assert_eq!(rig.exec.panics(), 1);
    let r = rig.ui.receipts();
    assert_eq!(r.len(), 1, "{:?}", rig.ui.all());
    // The action may have landed: terminal, never retried.
    assert_eq!(r[0]["disposition"], "delivered_unverified");
    assert_eq!(r[0]["retry_safe"], false);

    rig.text("click Get Mail"); // the shell is still alive
    assert_eq!(rig.desk.perform_count(), 2);
    assert_eq!(rig.ui.receipts()[1]["disposition"], "delivered_verified");
}

#[test]
fn a_panicking_snapshot_is_survived_and_reported_as_a_failed_snapshot() {
    let env = Env::new();
    let mut desk = FakeDeskPort::new(&env.clock);
    desk.snapshot_panics = true;
    let mut rig = Rig::with(env, desk, SharedPlanner::new(), allowing_mail()).with_mail_in_front();
    rig.text("click Reply");
    assert_eq!(rig.exec.panics(), 1);
    assert_eq!(rig.desk.perform_count(), 0);
    let r = rig.ui.receipts();
    assert_eq!(r.len(), 1, "{:?}", rig.ui.all());
    assert_eq!(r[0]["disposition"], "not_delivered");
    assert_eq!(r[0]["reason"], "snapshot_failed");
}

#[test]
fn a_panicking_emitter_does_not_stop_the_rest_of_the_batch() {
    let mut rig = Rig::new(allowing_mail());
    let first = Arc::new(AtomicUsize::new(0));
    rig.ui.set_hook(move |_, _| {
        if first.fetch_add(1, Ordering::SeqCst) == 0 {
            panic!("fake emitter panic");
        }
    });
    let now = rig.env.now();
    rig.exec.run_effects(
        vec![
            Effect::Ui(UiEvent::NotUnderstood {
                text: "x".into(),
                ambiguous: false,
            }),
            Effect::CancelPlanner,
        ],
        now,
    );
    assert_eq!(rig.exec.panics(), 1);
    assert_eq!(rig.planner_cancels.load(Ordering::SeqCst), 1);
}

#[test]
fn a_panicking_planner_start_is_survived() {
    let env = Env::new();
    let desk = FakeDeskPort::new(&env.clock);
    let mut planner = SharedPlanner::new();
    planner.panic_on_start = true;
    let mut rig = Rig::with(env, desk, planner, allowing_mail());
    let now = rig.env.now();
    rig.exec.run_effects(
        vec![
            Effect::StartPlanner(planner_request()),
            Effect::CancelPlanner,
        ],
        now,
    );
    assert_eq!(rig.exec.panics(), 1);
    assert_eq!(rig.planner_cancels.load(Ordering::SeqCst), 1);
}

// ---------------------------------------------------------------------------
// `Effect::PlannerDoneTaken { epoch }` reaches the planner port
// ---------------------------------------------------------------------------
// The runtime emits it when it took the planner's `done`; the executor hands the epoch to
// `PlannerPort::done_taken(epoch)`, which is how the port learns that the done really ended the task
// (session memory depends on it).

#[test]
fn planner_done_taken_is_forwarded_to_the_planner_port_with_its_epoch() {
    let mut rig = Rig::new(allowing_mail());
    let now = rig.env.now();
    rig.exec.run_effects(
        vec![
            Effect::PlannerDoneTaken { epoch: Epoch(5) },
            Effect::PlannerDoneTaken { epoch: Epoch(6) },
        ],
        now,
    );
    assert_eq!(*lock(&rig.planner_done_taken), vec![Epoch(5), Epoch(6)]);
    assert_eq!(rig.exec.panics(), 0);
    // Nothing else of the planner is touched by it.
    assert!(lock(&rig.planner_started).is_empty());
    assert_eq!(rig.planner_cancels.load(Ordering::SeqCst), 0);
}

#[test]
fn a_panicking_done_taken_is_survived_like_any_planner_call() {
    let env = Env::new();
    let desk = FakeDeskPort::new(&env.clock);
    let mut planner = SharedPlanner::new();
    planner.panic_on_done_taken = true;
    let mut rig = Rig::with(env, desk, planner, allowing_mail());
    let now = rig.env.now();
    rig.exec.run_effects(
        vec![
            Effect::PlannerDoneTaken { epoch: Epoch(5) },
            Effect::CancelPlanner,
        ],
        now,
    );
    assert_eq!(rig.exec.panics(), 1);
    assert_eq!(
        rig.planner_cancels.load(Ordering::SeqCst),
        1,
        "the effect after the panic still ran"
    );
}

#[test]
fn a_clean_done_through_the_whole_executor_tells_the_port_and_a_plain_planner_end_does_not() {
    // The runtime's own emission end to end: the done is taken, the port hears the task's epoch.
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    rig.text("open Notes and then type hi");
    let epoch = lock(&rig.planner_started)
        .last()
        .expect("the planner task started")
        .epoch;
    assert!(
        lock(&rig.planner_done_taken).is_empty(),
        "not before the done"
    );
    rig.send(Input::PlannerSaidDone {
        epoch,
        summary: Some("typed it".into()),
    });
    assert_eq!(*lock(&rig.planner_done_taken), vec![epoch]);

    // Any other end of a task (fail, ask, answer, a planner error) is `PlannerDone`: no signal.
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    rig.text("open Notes and then type hi");
    let epoch = lock(&rig.planner_started)
        .last()
        .expect("the planner task started")
        .epoch;
    rig.send(Input::PlannerDone { epoch });
    assert!(lock(&rig.planner_done_taken).is_empty());
}

// ---------------------------------------------------------------------------
// StatusBoard
// ---------------------------------------------------------------------------

#[test]
fn a_fresh_board_is_idle_absent_and_empty() {
    let b = StatusBoard::default();
    assert_eq!(b.state(), UiState::Idle);
    assert_eq!(b.voice(), VoiceState::Absent);
    assert_eq!(b.reason(), None);
    assert!(b.pending().is_empty());
    assert!(!b.is_pending("c1"));
}

#[test]
fn the_board_remembers_the_target_app_the_last_state_event_named() {
    let b = StatusBoard::default();
    assert_eq!(b.target_app(), None);
    b.observe(&UiEvent::State {
        state: UiState::Idle,
        voice: VoiceState::Absent,
        reason: None,
        target_app: Some("Mail".into()),
    });
    assert_eq!(b.target_app(), Some("Mail".to_string()));
    b.observe(&UiEvent::State {
        state: UiState::Idle,
        voice: VoiceState::Absent,
        reason: None,
        target_app: None,
    });
    assert_eq!(b.target_app(), None, "a later state replaces the target");
}

#[test]
fn the_board_follows_state_events_and_the_pending_list() {
    let b = StatusBoard::default();
    b.observe(&UiEvent::State {
        state: UiState::Paused,
        voice: VoiceState::Connected,
        reason: Some("why".into()),
        target_app: None,
    });
    assert_eq!(
        (b.state(), b.voice(), b.reason()),
        (
            UiState::Paused,
            VoiceState::Connected,
            Some("why".to_string())
        )
    );
    b.observe(&UiEvent::State {
        state: UiState::Idle,
        voice: VoiceState::Connected,
        reason: None,
        target_app: None,
    });
    assert_eq!(b.reason(), None, "a later state replaces the reason");

    let mut r1 = confirm_request();
    r1.id = "a".into();
    let mut r2 = confirm_request();
    r2.id = "b".into();
    b.observe(&UiEvent::Confirm(r1));
    b.observe(&UiEvent::Confirm(r2));
    assert_eq!(b.pending(), vec!["a", "b"]);
    assert!(b.is_pending("a") && b.is_pending("b") && !b.is_pending("c"));
    b.observe(&UiEvent::ConfirmClosed {
        id: "a".into(),
        outcome: super::runtime::ConfirmOutcome::Denied,
    });
    assert_eq!(b.pending(), vec!["b"]);
    // Closing an id that is not pending, and unrelated events, change nothing.
    b.observe(&UiEvent::ConfirmClosed {
        id: "zzz".into(),
        outcome: super::runtime::ConfirmOutcome::Denied,
    });
    b.observe(&UiEvent::Transcript {
        session: None,
        text: "t".into(),
        stage: TranscriptStage::Typed,
    });
    assert_eq!(b.pending(), vec!["b"]);
    assert_eq!(b.state(), UiState::Idle);
}

#[test]
fn the_executors_board_shows_the_pending_sheet_until_it_is_answered() {
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let board = rig.exec.board();
    let id = ask_send(&mut rig);
    assert_eq!(board.pending(), vec![id.clone()]);
    assert_eq!(board.state(), UiState::Confirming);
    rig.send(Input::Confirm {
        req: id,
        answer: ConfirmAnswer::Deny,
    });
    assert!(board.pending().is_empty());
    assert_eq!(board.state(), UiState::Idle);
}

// ---------------------------------------------------------------------------
// Input sources
// ---------------------------------------------------------------------------

#[test]
fn the_status_source_reports_voice_status_changes_only() {
    let status = Arc::new(Mutex::new(VoiceState::Absent));
    let s2 = status.clone();
    let mut src = StatusSource::new(Box::new(move || *lock(&s2)));
    assert!(src.poll().is_empty(), "the assumed first status is Absent");
    *lock(&status) = VoiceState::Connected;
    assert_eq!(src.poll(), vec![Input::VoiceStatus(VoiceState::Connected)]);
    assert!(src.poll().is_empty(), "no repeat");
    *lock(&status) = VoiceState::Absent;
    assert_eq!(
        src.poll(),
        vec![Input::VoiceStatus(VoiceState::Absent)],
        "a drop after a connection is a change"
    );
}

#[test]
fn the_status_source_reports_a_first_poll_that_already_differs() {
    let mut src = StatusSource::new(Box::new(|| VoiceState::Connected));
    assert_eq!(src.poll(), vec![Input::VoiceStatus(VoiceState::Connected)]);
}

#[test]
fn the_signal_source_forwards_takeover_signals_in_order_and_survives_a_closed_channel() {
    let (tx, rx) = channel();
    let mut src = SignalSource::new(rx);
    assert!(src.poll().is_empty());
    tx.send(Signal::Pause).unwrap();
    tx.send(Signal::Resume).unwrap();
    tx.send(Signal::Kill).unwrap();
    assert_eq!(
        src.poll(),
        vec![
            Input::Takeover(Signal::Pause),
            Input::Takeover(Signal::Resume),
            Input::Takeover(Signal::Kill)
        ]
    );
    assert!(src.poll().is_empty());
    drop(tx);
    assert!(
        src.poll().is_empty(),
        "a dropped tap thread is not an error"
    );
}

#[test]
fn the_observer_source_forwards_logged_events_in_order_and_only_those_after_it_was_made() {
    let log = EventLog::new(64);
    log.push(DeskEvent::Focus { pid: 1, at_ms: 1 }); // before the reader exists
    let mut src = ObserverSource::new(log.reader());
    assert!(src.poll().is_empty());
    log.push(DeskEvent::Layout { pid: 100, at_ms: 5 });
    log.push(DeskEvent::WindowCreated { pid: 100, at_ms: 6 });
    assert_eq!(
        src.poll(),
        vec![
            Input::Desk(DeskEvent::Layout { pid: 100, at_ms: 5 }),
            Input::Desk(DeskEvent::WindowCreated { pid: 100, at_ms: 6 }),
        ]
    );
    assert!(src.poll().is_empty(), "each event once");
}

#[test]
fn the_frontmost_source_reports_the_first_app_and_each_change_not_repeats_or_none() {
    let cur: Arc<Mutex<Option<AppRef>>> = Arc::new(Mutex::new(None));
    let c2 = cur.clone();
    let mut src = FrontmostSource::new(Box::new(move || lock(&c2).clone()));
    assert!(src.poll().is_empty(), "no app known yet");
    let notes = AppRef {
        pid: 200,
        bundle_id: "com.example.Notes".into(),
        name: "Notes".into(),
    };

    *lock(&cur) = Some(mail_app());
    assert_eq!(src.poll(), vec![Input::Frontmost(mail_app())]);
    assert!(src.poll().is_empty());
    *lock(&cur) = None; // the tracker lost its app: nothing to announce, the runtime keeps the last one
    assert!(src.poll().is_empty());
    *lock(&cur) = Some(mail_app());
    assert!(
        src.poll().is_empty(),
        "back to the same app after a None is not a change"
    );
    *lock(&cur) = Some(notes.clone());
    assert_eq!(src.poll(), vec![Input::Frontmost(notes)]);
    *lock(&cur) = Some(mail_app());
    assert_eq!(src.poll(), vec![Input::Frontmost(mail_app())]);
}

#[test]
fn the_behind_own_source_reports_the_app_each_change_and_when_it_is_gone() {
    // When the tracker loses the app behind Atlas (it quit), the source says so once, by pid,
    // so the runtime stops aiming at a dead app. (`FrontmostSource` keeps its old "None forgets nothing".)
    let cur: Arc<Mutex<Option<AppRef>>> = Arc::new(Mutex::new(None));
    let c2 = cur.clone();
    let mut src = BehindOwnSource::new(Box::new(move || lock(&c2).clone()));
    assert!(src.poll().is_empty(), "nothing known, nothing gone");
    let notes = AppRef {
        pid: 200,
        bundle_id: "com.example.Notes".into(),
        name: "Notes".into(),
    };

    *lock(&cur) = Some(mail_app());
    assert_eq!(src.poll(), vec![Input::BehindOwn(mail_app())]);
    assert!(src.poll().is_empty(), "no repeat");
    *lock(&cur) = None;
    assert_eq!(src.poll(), vec![Input::BehindOwnGone { pid: MAIL_PID }]);
    assert!(src.poll().is_empty(), "gone is said once");
    *lock(&cur) = Some(mail_app());
    assert_eq!(
        src.poll(),
        vec![Input::BehindOwn(mail_app())],
        "the same app coming back after it was gone is a change"
    );
    *lock(&cur) = Some(notes.clone());
    assert_eq!(src.poll(), vec![Input::BehindOwn(notes)]);
    *lock(&cur) = None;
    assert_eq!(src.poll(), vec![Input::BehindOwnGone { pid: 200 }]);
}

// ---------------------------------------------------------------------------
// The voice forwarder: the epoch is bumped before the loop can see the speech_start
// ---------------------------------------------------------------------------

fn speech_start(session: u64) -> SpeechEvent {
    SpeechEvent::SpeechStart {
        session,
        seq: 0,
        ts_ms: 0,
    }
}

fn wait_finished(h: &std::thread::JoinHandle<()>, within: Duration) -> bool {
    let end = Instant::now() + within;
    while Instant::now() < end {
        if h.is_finished() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    h.is_finished()
}

#[test]
fn the_voice_forwarder_keeps_order_and_bumps_the_epoch_before_each_command_final_arrives() {
    // The final decides: a cough or the rest of a sentence must not stop the running task.
    let (bus_tx, bus_rx) = channel::<SpeechEvent>();
    let (cmd_tx, cmd_rx) = channel::<Command>();
    let epoch = Arc::new(super::epoch::EpochCell::default());
    let h = forward_voice(bus_rx, epoch.clone(), cmd_tx).expect("spawn");

    let mut sent = Vec::new();
    for s in 1..=200u64 {
        for ev in [
            speech_start(s),
            SpeechEvent::Partial {
                session: s,
                seq: 1,
                ts_ms: 0,
                committed: "a".into(),
                tentative: "b".into(),
            },
            SpeechEvent::Final {
                session: s,
                seq: 2,
                ts_ms: 0,
                text: "click Reply".into(),
                stop_to_text_ms: None,
            },
            SpeechEvent::End {
                session: s,
                seq: 3,
                ts_ms: 0,
                reason: EndReason::Final,
            },
        ] {
            sent.push(ev.clone());
            bus_tx.send(ev).unwrap();
        }
    }
    let mut seen_finals = 0u64;
    for want in &sent {
        let got = cmd_rx.recv_timeout(DEADLINE).expect("a forwarded event");
        assert_eq!(
            got,
            Command::Input(Input::Voice(want.clone())),
            "order and content are kept"
        );
        if matches!(want, SpeechEvent::Final { .. }) {
            seen_finals += 1;
            assert!(
                epoch.current().0 >= seen_finals,
                "final #{seen_finals} reached the loop before the epoch was bumped (epoch {:?})",
                epoch.current()
            );
        }
    }
    assert_eq!(
        epoch.current(),
        Epoch(200),
        "one bump per command final and none for any other event"
    );
    drop(bus_tx);
    assert!(
        wait_finished(&h, DEADLINE),
        "the forwarder ends when the voice is gone"
    );
    h.join().unwrap();
}

#[test]
fn the_voice_forwarder_does_not_bump_for_an_error() {
    let (bus_tx, bus_rx) = channel::<SpeechEvent>();
    let (cmd_tx, cmd_rx) = channel::<Command>();
    let epoch = Arc::new(super::epoch::EpochCell::default());
    let h = forward_voice(bus_rx, epoch.clone(), cmd_tx).expect("spawn");
    bus_tx
        .send(SpeechEvent::Error {
            session: None,
            seq: 1,
            ts_ms: 0,
            code: "x".into(),
            message: "y".into(),
        })
        .unwrap();
    cmd_rx.recv_timeout(DEADLINE).expect("forwarded");
    assert_eq!(epoch.current(), Epoch(0));
    drop(bus_tx);
    assert!(wait_finished(&h, DEADLINE));
    h.join().unwrap();
}

#[test]
fn the_voice_forwarder_does_not_bump_for_a_cough_a_filler_or_a_yes_no() {
    let (bus_tx, bus_rx) = channel::<SpeechEvent>();
    let (cmd_tx, cmd_rx) = channel::<Command>();
    let epoch = Arc::new(super::epoch::EpochCell::default());
    let h = forward_voice(bus_rx, epoch.clone(), cmd_tx).expect("spawn");
    let heard = ["", "  ", "Uh.", "hmm", "um, uh", "yes", "no", "yeah"];
    for (i, text) in heard.iter().enumerate() {
        bus_tx.send(speech_start(i as u64)).unwrap();
        bus_tx
            .send(SpeechEvent::Final {
                session: i as u64,
                seq: 1,
                ts_ms: 0,
                text: (*text).into(),
                stop_to_text_ms: None,
            })
            .unwrap();
    }
    for _ in 0..heard.len() * 2 {
        cmd_rx.recv_timeout(DEADLINE).expect("forwarded");
    }
    assert_eq!(epoch.current(), Epoch(0));
    drop(bus_tx);
    assert!(wait_finished(&h, DEADLINE));
    h.join().unwrap();
}

// ---- The forwarder and the "name required" setting ------------------------------------
//
// `forward_voice_with(rx, epoch, tx, name_required)`, the last a shared flag
// (`Arc<AtomicBool>`, owned by the `AtlasHandle`, set by `apply_settings`, read at every final, never
// captured at spawn). With it set, a final that is not addressed (`strip_address` removes nothing) does
// NOT bump the epoch (a TV must not void a running task); everything is still forwarded in order (the
// runtime drops the unaddressed final itself). A spoken stop / cancel is exempt from the name:
// it always bumps, so that an action under way ends at once.

/// The forwarder while the name is not needed.
fn forward_voice(
    rx: Receiver<SpeechEvent>,
    epoch: Arc<super::epoch::EpochCell>,
    tx: Sender<Command>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    forward_voice_with(rx, epoch, tx, Arc::default())
}

fn final_of(session: u64, text: &str) -> SpeechEvent {
    SpeechEvent::Final {
        session,
        seq: 1,
        ts_ms: 0,
        text: text.into(),
        stop_to_text_ms: None,
    }
}

/// Feeds `texts` as finals through a forwarder with the given flag; returns the epoch after every
/// final had reached the loop.
fn forwarded_epoch(flag: &Arc<std::sync::atomic::AtomicBool>, texts: &[&str]) -> Epoch {
    let (bus_tx, bus_rx) = channel::<SpeechEvent>();
    let (cmd_tx, cmd_rx) = channel::<Command>();
    let epoch = Arc::new(super::epoch::EpochCell::default());
    let h = forward_voice_with(bus_rx, epoch.clone(), cmd_tx, flag.clone()).expect("spawn");
    let sent: Vec<SpeechEvent> = texts
        .iter()
        .enumerate()
        .map(|(i, t)| final_of(i as u64 + 1, t))
        .collect();
    for ev in &sent {
        bus_tx.send(ev.clone()).unwrap();
    }
    for want in &sent {
        let got = cmd_rx
            .recv_timeout(DEADLINE)
            .expect("every final is forwarded");
        assert_eq!(
            got,
            Command::Input(Input::Voice(want.clone())),
            "order and content are kept"
        );
    }
    let now = epoch.current();
    drop(bus_tx);
    assert!(wait_finished(&h, DEADLINE));
    h.join().unwrap();
    now
}

/// The runtime says that a task goes on whatever is said in the room (`EpochCell::goes_on`).
#[test]
fn what_is_said_in_the_room_does_not_cut_a_task_that_goes_on() {
    for (words, bumps) in [
        ("I told my brother about the atlas on the shelf", false),
        ("and also close it", false),
        ("stop", true),
        ("Atlas, click Reply", true),
    ] {
        let (bus_tx, bus_rx) = channel::<SpeechEvent>();
        let (cmd_tx, cmd_rx) = channel::<Command>();
        let epoch = Arc::new(super::epoch::EpochCell::default());
        epoch.set_goes_on(true);
        let h = forward_voice(bus_rx, epoch.clone(), cmd_tx).expect("spawn");
        bus_tx.send(final_of(1, words)).unwrap();
        cmd_rx.recv_timeout(DEADLINE).expect("forwarded");
        assert_eq!(epoch.current() > Epoch(0), bumps, "{words}");
        drop(bus_tx);
        assert!(wait_finished(&h, DEADLINE));
        h.join().unwrap();
    }
}

fn flag(on: bool) -> Arc<std::sync::atomic::AtomicBool> {
    Arc::new(std::sync::atomic::AtomicBool::new(on))
}

#[test]
fn an_unaddressed_command_final_does_not_bump_the_epoch_when_the_name_is_required() {
    let e = forwarded_epoch(
        &flag(true),
        &[
            "click Reply",
            "  open Mail and then type hi  ",
            "write a mail to Anna about the meeting",
            "open Atlas Maps",
            "the atlas app",
            "click Reply Atlas",
        ],
    );
    assert_eq!(e, Epoch(0), "a TV does not void the running task");
}

#[test]
fn an_addressed_command_final_still_bumps_the_epoch() {
    let e = forwarded_epoch(
        &flag(true),
        &[
            "Atlas, click Reply",
            "hey Atlas, open Mail",
            "ok atlas write a mail to Anna",
            "ATLAS: click Reply.",
        ],
    );
    assert_eq!(e, Epoch(4), "one bump per addressed command");
}

#[test]
fn without_the_setting_every_command_final_bumps_as_before() {
    let e = forwarded_epoch(
        &flag(false),
        &["click Reply", "Atlas, click Reply", "open Mail"],
    );
    assert_eq!(e, Epoch(3));
}

/// The first clauses of its sentence are being done already (`runtime/clauses.rs`).
#[test]
fn the_final_of_a_claimed_utterance_does_not_bump() {
    let (bus_tx, bus_rx) = channel::<SpeechEvent>();
    let (cmd_tx, cmd_rx) = channel::<Command>();
    let epoch = Arc::new(super::epoch::EpochCell::default());
    let h = forward_voice(bus_rx, epoch.clone(), cmd_tx).expect("spawn");
    let after = |session: u64| {
        bus_tx.send(final_of(session, "open Mail")).unwrap();
        cmd_rx.recv_timeout(DEADLINE).expect("forwarded");
        epoch.current()
    };
    assert_eq!(after(0), Epoch(1), "none is claimed at first");
    epoch.claim(Some(3));
    assert_eq!(after(3), Epoch(1));
    assert_eq!(after(4), Epoch(2), "another one is a new command");
    epoch.claim(None);
    assert_eq!(after(3), Epoch(3));
    drop(bus_tx);
    assert!(wait_finished(&h, DEADLINE));
    h.join().unwrap();
}

#[test]
fn the_forwarder_reads_the_flag_at_every_final() {
    use std::sync::atomic::Ordering::SeqCst;
    let on = flag(false);
    let (bus_tx, bus_rx) = channel::<SpeechEvent>();
    let (cmd_tx, cmd_rx) = channel::<Command>();
    let epoch = Arc::new(super::epoch::EpochCell::default());
    let h = forward_voice_with(bus_rx, epoch.clone(), cmd_tx, on.clone()).expect("spawn");

    let step = |text: &str, session: u64| {
        bus_tx.send(final_of(session, text)).unwrap();
        cmd_rx.recv_timeout(DEADLINE).expect("forwarded");
        epoch.current()
    };
    assert_eq!(step("click Reply", 1), Epoch(1), "off: bumps");
    on.store(true, SeqCst);
    assert_eq!(
        step("click Reply", 2),
        Epoch(1),
        "on: an unaddressed final does not"
    );
    assert_eq!(
        step("Atlas, click Reply", 3),
        Epoch(2),
        "on: an addressed one does"
    );
    on.store(false, SeqCst);
    assert_eq!(step("click Reply", 4), Epoch(3), "off again: bumps");
    drop(bus_tx);
    assert!(wait_finished(&h, DEADLINE));
    h.join().unwrap();
}

#[test]
fn a_spoken_stop_ends_the_action_under_way_whether_or_not_the_name_is_required() {
    let stops = ["stop", "Stop.", "stop it", "Atlas, stop", "wait", "hold on"];
    for required in [false, true] {
        for stop in stops {
            let e = forwarded_epoch(&flag(required), &[stop]);
            assert_eq!(e, Epoch(1), "{stop}, required={required}");
        }
        let e = forwarded_epoch(&flag(required), &["yes", "no"]);
        assert_eq!(e, Epoch(0), "required={required}");
    }
}

#[test]
fn other_voice_events_are_untouched_by_the_flag() {
    let (bus_tx, bus_rx) = channel::<SpeechEvent>();
    let (cmd_tx, cmd_rx) = channel::<Command>();
    let epoch = Arc::new(super::epoch::EpochCell::default());
    let h = forward_voice_with(bus_rx, epoch.clone(), cmd_tx, flag(true)).expect("spawn");
    let evs = [
        speech_start(1),
        SpeechEvent::Partial {
            session: 1,
            seq: 1,
            ts_ms: 0,
            committed: "click".into(),
            tentative: "Reply".into(),
        },
        SpeechEvent::Speculative {
            session: 1,
            seq: 2,
            ts_ms: 0,
            text: "click Reply".into(),
        },
        SpeechEvent::End {
            session: 1,
            seq: 3,
            ts_ms: 0,
            reason: EndReason::Final,
        },
    ];
    for ev in &evs {
        bus_tx.send(ev.clone()).unwrap();
    }
    for ev in &evs {
        assert_eq!(
            cmd_rx.recv_timeout(DEADLINE).expect("forwarded"),
            Command::Input(Input::Voice(ev.clone()))
        );
    }
    assert_eq!(epoch.current(), Epoch(0));
    drop(bus_tx);
    assert!(wait_finished(&h, DEADLINE));
    h.join().unwrap();
}

#[test]
fn the_voice_forwarder_ends_when_the_loop_is_gone() {
    let (bus_tx, bus_rx) = channel::<SpeechEvent>();
    let (cmd_tx, cmd_rx) = channel::<Command>();
    let epoch = Arc::new(super::epoch::EpochCell::default());
    let h = forward_voice(bus_rx, epoch, cmd_tx).expect("spawn");
    drop(cmd_rx);
    let _ = bus_tx.send(speech_start(1));
    assert!(
        wait_finished(&h, DEADLINE),
        "a send into a dead loop ends the thread instead of spinning"
    );
    h.join().unwrap();
}

// ---------------------------------------------------------------------------
// The loop, one pass at a time
// ---------------------------------------------------------------------------

struct LoopRig {
    el: EventLoop,
    tx: Sender<Command>,
    ui: Arc<RecordingEmitter>,
    desk: Arc<DeskLog>,
    env: Env,
}

const CFG: LoopConfig = LoopConfig {
    idle_wait: Duration::from_millis(2),
    tick_every_ms: 100,
};

fn loop_rig(policy: AppPolicy, sources: Vec<Box<dyn InputSource>>, cfg: LoopConfig) -> LoopRig {
    let rig = Rig::new(policy);
    let Rig {
        exec,
        env,
        desk,
        ui,
        ..
    } = rig;
    let (tx, rx) = channel();
    LoopRig {
        el: EventLoop::new(exec, sources, rx, cfg),
        tx,
        ui,
        desk,
        env,
    }
}

fn frontmost_source() -> Box<dyn InputSource> {
    Box::new(ScriptedSource::new(vec![Input::Frontmost(mail_app())]))
}

#[test]
fn a_pass_polls_the_sources_before_it_drains_the_commands() {
    let mut l = loop_rig(allowing_mail(), vec![frontmost_source()], CFG);
    l.tx.send(Command::Input(Input::Text("click Reply".into())))
        .unwrap();
    assert_eq!(l.el.iterate(l.env.now()), Flow::Continue);
    assert_eq!(
        l.desk.perform_count(),
        1,
        "Mail was announced by the source first; {:?}",
        l.ui.all()
    );
}

#[test]
fn sources_are_polled_in_the_order_given() {
    // Text first, frontmost second: the runtime does not know the app when the text arrives.
    let text = ScriptedSource::new(vec![Input::Text("click Reply".into())]);
    let front = ScriptedSource::new(vec![Input::Frontmost(mail_app())]);
    let mut l = loop_rig(allowing_mail(), vec![Box::new(text), Box::new(front)], CFG);
    l.el.iterate(l.env.now());
    assert_eq!(l.desk.perform_count(), 0);
    let r = l.ui.receipts();
    assert_eq!(r.len(), 1, "{:?}", l.ui.all());
    assert_eq!(r[0]["reason"], "no_target_app");
}

#[test]
fn commands_are_handled_first_in_first_out() {
    let mut l = loop_rig(allowing_mail(), vec![frontmost_source()], CFG);
    l.tx.send(Command::Input(Input::Text("click Reply".into())))
        .unwrap();
    l.tx.send(Command::Input(Input::Text("click Get Mail".into())))
        .unwrap();
    l.el.iterate(l.env.now());
    let ids: Vec<u64> = lock(&l.desk.performs).iter().map(|p| p.id).collect();
    assert_eq!(ids.len(), 2, "{:?}", l.ui.all());
    assert!(matches!(
        lock(&l.desk.performs)[0].action.action,
        Action::Press
    ));
    // The second turn starts after the first one's receipt: two receipts, in order.
    let r = l.ui.receipts();
    assert_eq!(
        (r[0]["action_id"].as_u64(), r[1]["action_id"].as_u64()),
        (Some(1), Some(2))
    );
}

#[test]
fn shutdown_ends_the_pass_commands_before_it_ran_commands_after_it_did_not() {
    let mut l = loop_rig(allowing_mail(), vec![frontmost_source()], CFG);
    l.tx.send(Command::Input(Input::Text("click Reply".into())))
        .unwrap();
    l.tx.send(Command::Shutdown).unwrap();
    l.tx.send(Command::Input(Input::Text("click Get Mail".into())))
        .unwrap();
    assert_eq!(l.el.iterate(l.env.now()), Flow::Stopped);
    assert_eq!(
        l.desk.perform_count(),
        1,
        "only the command queued before Shutdown ran"
    );
}

#[test]
fn a_pass_with_every_command_sender_gone_and_nothing_queued_stops() {
    let mut l = loop_rig(allowing_mail(), vec![], CFG);
    drop(l.tx);
    assert_eq!(l.el.iterate(l.env.now()), Flow::Stopped);
}

#[test]
fn a_pass_with_nothing_to_do_continues() {
    let mut l = loop_rig(allowing_mail(), vec![], CFG);
    assert_eq!(l.el.iterate(l.env.now()), Flow::Continue);
    assert_eq!(l.el.iterate(l.env.now() + 1), Flow::Continue);
    assert!(l.ui.all().is_empty(), "idle passes emit nothing");
}

#[test]
fn the_tick_timer_expires_a_confirmation_even_when_nothing_else_happens() {
    let mut l = loop_rig(allowing_mail(), vec![frontmost_source()], CFG);
    let t0 = l.env.now();
    l.tx.send(Command::Input(Input::Text("click Send".into())))
        .unwrap();
    l.el.iterate(t0);
    assert_eq!(l.ui.types_on("confirm"), vec!["confirm"]);

    l.el.iterate(t0 + 29_000);
    assert_eq!(l.ui.types_on("confirm"), vec!["confirm"], "not yet");
    l.el.iterate(t0 + 30_000);
    let r = l.ui.receipts();
    assert_eq!(r.len(), 1, "{:?}", l.ui.all());
    assert_eq!(r[0]["disposition"], "not_delivered");
    assert_eq!(r[0]["reason"], "confirm_timeout");
    assert_eq!(l.ui.on("confirm")[1]["outcome"], "expired");
    assert_eq!(l.desk.perform_count(), 0, "a timeout is a deny");
}

#[test]
fn a_policy_command_replaces_the_runtimes_book() {
    let mut l = loop_rig(allowing_mail(), vec![frontmost_source()], CFG);
    let mut deny = AppPolicy::default();
    deny.deny(MAIL_BUNDLE);
    l.tx.send(Command::SetPolicy(deny)).unwrap();
    l.tx.send(Command::Input(Input::Text("click Reply".into())))
        .unwrap();
    l.el.iterate(l.env.now());
    assert_eq!(l.desk.perform_count(), 0);
    let r = l.ui.receipts();
    assert_eq!(r.len(), 1, "{:?}", l.ui.all());
    assert_eq!(r[0]["reason"], "blocked_denied_app");
}

#[test]
fn a_takeover_signal_source_pauses_the_runtime_through_the_loop() {
    let (sig_tx, sig_rx) = channel();
    let mut l = loop_rig(
        allowing_mail(),
        vec![frontmost_source(), Box::new(SignalSource::new(sig_rx))],
        CFG,
    );
    l.env.cell.publish(true, false, l.env.now()); // the tap publishes the cell, then sends the signal
    sig_tx.send(Signal::Pause).unwrap();
    l.el.iterate(l.env.now());
    assert_eq!(
        l.ui.states().last().map(String::as_str),
        Some("paused"),
        "{:?}",
        l.ui.all()
    );
}

#[test]
fn a_kill_published_only_in_the_cell_is_noticed_on_the_next_pass() {
    // A lost `Signal` must not leave Atlas running: the cell is authoritative and every pass ticks.
    let mut l = loop_rig(allowing_mail(), vec![frontmost_source()], CFG);
    let t0 = l.env.now();
    l.el.iterate(t0);
    l.env.cell.publish(true, true, t0);
    l.el.iterate(t0 + 100);
    assert_eq!(
        l.ui.states().last().map(String::as_str),
        Some("killed"),
        "{:?}",
        l.ui.all()
    );
    assert!(l.env.kill.load(Ordering::SeqCst));
}

// ---------------------------------------------------------------------------
// The loop on a thread (deadlines everywhere)
// ---------------------------------------------------------------------------

#[test]
fn the_loop_thread_polls_sources_by_itself_and_stops_on_shutdown() {
    let script = ScriptedSource::new(vec![Input::Frontmost(mail_app())]);
    let LoopRig {
        el,
        tx,
        ui,
        desk,
        env,
    } = loop_rig(allowing_mail(), vec![Box::new(script.clone())], CFG);
    let h = el.spawn(Arc::new(env.clock.clone())).expect("spawn");

    script.push(Input::Text("click Reply".into()));
    assert!(
        ui.wait_receipts(1),
        "a source-fed command was handled with no command sent: {:?}",
        ui.all()
    );
    assert_eq!(desk.perform_count(), 1);

    tx.send(Command::Shutdown).unwrap();
    assert!(wait_finished(&h, DEADLINE), "the thread ends on Shutdown");
    h.join().unwrap();
}

#[test]
fn shutdown_does_not_wait_out_a_long_idle_wait() {
    let cfg = LoopConfig {
        idle_wait: Duration::from_secs(30),
        tick_every_ms: 100,
    };
    let l = loop_rig(allowing_mail(), vec![], cfg);
    let tx = l.tx.clone();
    let h = l.el.spawn(Arc::new(l.env.clock.clone())).expect("spawn");
    tx.send(Command::Shutdown).unwrap();
    assert!(
        wait_finished(&h, Duration::from_secs(1)),
        "a command wakes the loop at once"
    );
    h.join().unwrap();
}

#[test]
fn the_loop_thread_ends_when_every_command_sender_is_dropped() {
    let cfg = LoopConfig {
        idle_wait: Duration::from_secs(30),
        tick_every_ms: 100,
    };
    let l = loop_rig(allowing_mail(), vec![], cfg);
    let h = l.el.spawn(Arc::new(l.env.clock.clone())).expect("spawn");
    drop(l.tx);
    assert!(wait_finished(&h, Duration::from_secs(1)));
    h.join().unwrap();
}

#[test]
fn the_loop_thread_is_named_and_releases_what_it_owned() {
    let env = Env::new();
    let desk = FakeDeskPort::new(&env.clock);
    let probe = desk.probe();
    let rig = Rig::with(env, desk, SharedPlanner::new(), allowing_mail());
    let Rig { exec, env, .. } = rig;
    let (tx, rx) = channel();
    let el = EventLoop::new(exec, vec![], rx, CFG);
    let h = el.spawn(Arc::new(env.clock.clone())).expect("spawn");
    assert_eq!(h.thread().name(), Some("atlas-executor"));
    assert!(
        Arc::strong_count(&probe) >= 2,
        "the thread owns the desk port while it runs"
    );
    tx.send(Command::Shutdown).unwrap();
    h.join().unwrap();
    assert_eq!(Arc::strong_count(&probe), 1, "no thread left that holds it");
}

// ---- The AI cursor is used like a hand --------------------------------------
//
// User: "I liked the cursor but not the usage of it". The fly and the press went out in the same
// instant and the click followed at once, so the press cue snapped the cursor onto its target: the
// flight was never seen. Now the executor waits for the flight (the glide) before it presses.

fn recording_glide(rig: &mut Rig) -> Arc<Mutex<Vec<u64>>> {
    let slept = Arc::new(Mutex::new(Vec::new()));
    let (s, trace) = (slept.clone(), rig.trace.clone());
    rig.exec.set_glide(Box::new(move |d: Duration| {
        s.lock().unwrap().push(d.as_millis() as u64);
        trace.lock().unwrap().push("glide".into());
    }));
    slept
}

fn click_at(id: u64, e: Epoch, x: f64, y: f64) -> Effect {
    use crate::atlas::action::MouseButton;
    Effect::Perform {
        action_id: id,
        action: ResolvedAction {
            action: Action::ClickAt {
                x,
                y,
                button: MouseButton::Left,
                count: 1,
                mods: Default::default(),
            },
            target: None,
            pid: MAIL_PID,
            bundle_id: MAIL_BUNDLE.into(),
        },
        anchor: None,
        epoch: e,
        snap: SnapshotId(1),
    }
}

#[test]
fn the_click_waits_for_the_cursor_to_arrive() {
    let mut rig = Rig::new(allowing_mail());
    let slept = recording_glide(&mut rig);
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    rig.exec
        .run_effects(vec![framed_perform(4, e, Some(REPLY_FRAME))], now);
    let order: Vec<String> = rig
        .trace()
        .into_iter()
        .filter(|l| l == "glide" || l.starts_with("emit:cursor") || l.starts_with("perform"))
        .collect();
    assert_eq!(
        order.first().map(String::as_str),
        Some("emit:cursor"),
        "{order:?}"
    );
    let first_perform = order.iter().position(|l| l.starts_with("perform")).unwrap();
    let last_glide = order.iter().rposition(|l| l == "glide").expect("it waited");
    assert!(
        last_glide < first_perform,
        "the flight ends before the click: {order:?}"
    );
    let total: u64 = slept.lock().unwrap().iter().sum();
    assert!(
        (FIRST_GLIDE_MS - 20..=FIRST_GLIDE_MS).contains(&total),
        "{total} ms"
    );
}

#[test]
fn the_glide_takes_longer_for_a_longer_way_within_its_bounds() {
    let mut rig = Rig::new(allowing_mail());
    let slept = recording_glide(&mut rig);
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    // 0 then 900 points to the right, then 10 points back.
    rig.exec.run_effects(
        vec![
            click_at(1, e, 100.0, 100.0),
            click_at(2, e, 1000.0, 100.0),
            click_at(3, e, 990.0, 100.0),
        ],
        now,
    );
    let flies: Vec<u64> = rig
        .ui
        .on("cursor")
        .iter()
        .filter(|c| c["phase"] == "fly")
        .map(|c| c["ms"].as_u64().unwrap())
        .collect();
    assert_eq!(flies, vec![FIRST_GLIDE_MS, GLIDE_MAX_MS, GLIDE_MIN_MS]);
    let total: u64 = slept.lock().unwrap().iter().sum();
    let want = FIRST_GLIDE_MS + GLIDE_MAX_MS + GLIDE_MIN_MS;
    assert!(total <= want && total + 60 >= want, "{total} of {want} ms");
    assert_eq!(
        // 4.0 points a millisecond, was 2.4 (250 ms here).
        glide_ms(Some((0.0, 0.0)), (600.0, 0.0)),
        150,
        "4.0 points a millisecond"
    );
    assert_eq!(
        glide_ms(None, (540.0, 0.0)),
        FIRST_GLIDE_MS,
        "from nowhere: the pill"
    );
}

#[test]
fn the_cursor_flies_faster_than_it_used_to() {
    // "user wants a faster cursor". First flight 160 ms (was 380), floor 60 ms (was 140),
    // ceiling 200 ms (was 360), 4.0 points a millisecond (was 2.4). The numbers are pinned here once;
    // the other glide tests use the constants.
    // The first flight (the cursor comes out of the pill) is 100 ms, was 160: it
    // adds to every task's first action, and the only flight the person has not already seen coming.
    assert_eq!(FIRST_GLIDE_MS, 100);
    assert_eq!(GLIDE_MIN_MS, 60);
    assert_eq!(GLIDE_MAX_MS, 200);
    let from = Some((0.0, 0.0));
    // Between the bounds the time is distance / 4.0.
    assert_eq!(glide_ms(from, (400.0, 0.0)), 100);
    assert_eq!(glide_ms(from, (600.0, 0.0)), 150);
    assert_eq!(glide_ms(from, (240.0, 0.0)), 60);
    // Diagonals use the straight-line distance (3-4-5: 500 points is 125 ms).
    assert_eq!(glide_ms(from, (300.0, 400.0)), 125);
    // Clamped: a hop of a key to its neighbour sits at the floor, a screen crossing at the ceiling.
    assert_eq!(glide_ms(from, (10.0, 0.0)), GLIDE_MIN_MS);
    assert_eq!(glide_ms(from, (0.0, 0.0)), GLIDE_MIN_MS);
    assert_eq!(glide_ms(from, (3000.0, 0.0)), GLIDE_MAX_MS);
    assert_eq!(glide_ms(from, (-3000.0, -3000.0)), GLIDE_MAX_MS);
    // From nowhere (the pill) the first flight, whatever the distance.
    assert_eq!(glide_ms(None, (5.0, 5.0)), FIRST_GLIDE_MS);
    assert_eq!(glide_ms(None, (5000.0, 5000.0)), FIRST_GLIDE_MS);
}

#[test]
fn a_kill_during_the_flight_cancels_the_click() {
    let mut rig = Rig::new(allowing_mail());
    let kill = rig.env.kill.clone();
    rig.exec
        .set_glide(Box::new(move |_| kill.store(true, Ordering::SeqCst)));
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    rig.exec
        .run_effects(vec![framed_perform(4, e, Some(REPLY_FRAME))], now);
    assert_eq!(
        rig.desk.perform_count(),
        0,
        "Esc-Esc mid-flight: nothing is clicked"
    );
    let hl = rig.ui.on("highlight");
    assert_eq!(
        hl.last().map(|h| h["type"].clone()),
        Some(serde_json::json!("highlight_clear")),
        "{hl:?}"
    );
}

#[test]
fn typing_into_a_field_flies_the_cursor_there_and_says_so() {
    let mut rig = Rig::new(allowing_mail());
    let slept = recording_glide(&mut rig);
    let (e, now) = (rig.env.epoch.current(), rig.env.now());
    let Effect::Perform {
        action_id,
        mut action,
        anchor,
        epoch,
        snap,
    } = framed_perform(5, e, Some(REPLY_FRAME))
    else {
        unreachable!()
    };
    action.action = Action::TypeText("hello".into());
    rig.exec.run_effects(
        vec![Effect::Perform {
            action_id,
            action,
            anchor,
            epoch,
            snap,
        }],
        now,
    );
    let c = rig.ui.on("cursor");
    let phases: Vec<&str> = c.iter().map(|v| v["phase"].as_str().unwrap()).collect();
    assert_eq!(
        phases,
        vec!["fly", "rest"],
        "no click ripple for typing: {c:?}"
    );
    // Into the field, a little in from its left edge, at its middle.
    assert_eq!(
        (c[0]["x"].as_f64().unwrap(), c[0]["y"].as_f64().unwrap()),
        (120.0 + 16.0, 91.0)
    );
    assert_eq!(c[0]["label"], "Typing…");
    assert!(
        !slept.lock().unwrap().is_empty(),
        "the typing waits for the cursor too"
    );
}

// ---- Earcons are played from here ------------------------------------------------------
//
// The executor feeds every UI event it emits, and every `Input::Tick`, to the `Earcons` state machine
// (`earcon.rs`, tested on its own) and hands what it answers to the player it was given
// (`Executor::set_earcon`, a `Box<dyn FnMut(Earcon) + Send>`; production: `afplay`). No player: no sound.
// A player that panics is survived like any other seam.

fn recording_player(rig: &mut Rig) -> Arc<Mutex<Vec<super::earcon::Earcon>>> {
    let played = Arc::new(Mutex::new(Vec::new()));
    let p = played.clone();
    rig.exec
        .set_earcon(Box::new(move |e| p.lock().unwrap().push(e)));
    played
}

#[test]
fn a_typed_command_that_works_plays_done() {
    use super::earcon::Earcon;
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let played = recording_player(&mut rig);
    rig.text("click Reply");
    assert_eq!(rig.ui.receipts().len(), 1, "{:?}", rig.ui.all());
    assert_eq!(*played.lock().unwrap(), vec![Earcon::Done]);
}

#[test]
fn a_voice_final_plays_heard_first() {
    use super::earcon::Earcon;
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let played = recording_player(&mut rig);
    rig.send(Input::Voice(SpeechEvent::Final {
        session: 1,
        seq: 1,
        ts_ms: 0,
        text: "click Reply".into(),
        stop_to_text_ms: None,
    }));
    assert_eq!(played.lock().unwrap().first(), Some(&Earcon::Heard));
    // Later, a typed command: only its own Done.
    rig.env.clock.advance(2_000);
    played.lock().unwrap().clear();
    rig.text("click Get Mail");
    assert_eq!(*played.lock().unwrap(), vec![Earcon::Done]);
}

#[test]
fn a_slow_task_plays_thinking_on_the_tick_after_two_seconds_once() {
    use super::earcon::Earcon;
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let played = recording_player(&mut rig);
    rig.text("open TextEdit, create a new document and then type hello world");
    assert_eq!(rig.planner_started.lock().unwrap().len(), 1);
    assert!(played.lock().unwrap().is_empty(), "nothing yet");
    let t0 = rig.env.now();
    rig.exec.handle(Input::Tick, t0 + 1_000);
    rig.exec.handle(Input::Tick, t0 + 1_999);
    assert!(played.lock().unwrap().is_empty(), "{:?}", played.lock());
    rig.exec.handle(Input::Tick, t0 + 2_000);
    assert_eq!(*played.lock().unwrap(), vec![Earcon::Thinking]);
    rig.exec.handle(Input::Tick, t0 + 4_000);
    rig.exec.handle(Input::Tick, t0 + 30_000);
    assert_eq!(*played.lock().unwrap(), vec![Earcon::Thinking], "once");
}

#[test]
fn not_understood_plays_one_error_not_two() {
    use super::earcon::Earcon;
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let played = recording_player(&mut rig);
    rig.text("Clip");
    assert_eq!(*played.lock().unwrap(), vec![Earcon::Error]);
}

#[test]
fn a_confirmation_plays_confirm() {
    use super::earcon::Earcon;
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let played = recording_player(&mut rig);
    rig.text("click Send");
    assert_eq!(rig.desk.perform_count(), 0, "asked, not done");
    assert_eq!(*played.lock().unwrap(), vec![Earcon::Confirm]);
}

#[test]
fn without_a_player_nothing_changes_and_a_panicking_player_is_survived() {
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    rig.text("click Reply");
    assert_eq!(rig.ui.receipts().len(), 1, "no player: the command works");

    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    rig.exec
        .set_earcon(Box::new(|_| panic!("the sound player broke")));
    rig.text("click Reply");
    assert_eq!(
        rig.ui.receipts().len(),
        1,
        "the receipt still goes out: {:?}",
        rig.ui.all()
    );
    assert!(rig.exec.panics() >= 1);
}

// ---- `Effect::Speculate` reaches the planner port ---------------------------------------------
//
// `Effect::Speculate(req)` -> `PlannerPort::speculate(req)` (default: nothing), under `catch` like the
// other planner calls. It emits no UI event and takes no snapshot or action by itself.

#[test]
fn a_speculate_effect_is_handed_to_the_planner_and_does_nothing_else() {
    let mut rig = Rig::new(allowing_mail());
    let now = rig.env.now();
    let req = planner_request();
    rig.exec
        .run_effects(vec![Effect::Speculate(req.clone())], now);
    assert_eq!(*lock(&rig.planner_speculated), vec![req]);
    assert!(
        lock(&rig.planner_started).is_empty(),
        "speculating is not starting"
    );
    assert_eq!(rig.planner_cancels.load(Ordering::SeqCst), 0);
    assert!(rig.ui.all().is_empty(), "{:?}", rig.ui.all());
    assert_eq!(rig.desk.perform_count(), 0);
    assert_eq!(rig.desk.snapshot_count(), 0);
}

#[test]
fn a_panicking_speculate_is_survived() {
    let env = Env::new();
    let desk = FakeDeskPort::new(&env.clock);
    let mut planner = SharedPlanner::new();
    planner.panic_on_speculate = true;
    let mut rig = Rig::with(env, desk, planner, allowing_mail());
    let now = rig.env.now();
    rig.exec.run_effects(
        vec![
            Effect::Speculate(planner_request()),
            Effect::StartPlanner(planner_request()),
        ],
        now,
    );
    assert_eq!(rig.exec.panics(), 1);
    assert_eq!(
        lock(&rig.planner_started).len(),
        1,
        "the next effect still runs"
    );
}

#[test]
fn a_speculative_bus_event_then_its_final_reach_the_planner_in_that_order() {
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let text = "open a new document and then type hello";
    rig.send(Input::Voice(SpeechEvent::SpeechStart {
        session: 4,
        seq: 0,
        ts_ms: 0,
    }));
    assert_eq!(rig.desk.snapshot_count(), 1, "the prefetch");
    rig.send(Input::Voice(SpeechEvent::Speculative {
        session: 4,
        seq: 1,
        ts_ms: 0,
        text: text.into(),
    }));
    let spec = lock(&rig.planner_speculated).clone();
    assert_eq!(spec.len(), 1, "{:?}", rig.trace());
    assert_eq!(spec[0].msg, text);
    assert!(lock(&rig.planner_started).is_empty(), "no task yet");
    rig.send(Input::Voice(SpeechEvent::Final {
        session: 4,
        seq: 2,
        ts_ms: 0,
        text: text.into(),
        stop_to_text_ms: None,
    }));
    let started = lock(&rig.planner_started).clone();
    assert_eq!(started.len(), 1, "{:?}", rig.trace());
    assert_eq!(started[0].snapshot.id, spec[0].snapshot.id, "same screen");
    assert_eq!(started[0].turn, spec[0].turn);
    assert_eq!(
        rig.desk.snapshot_count(),
        1,
        "the final took no new snapshot"
    );
    assert_eq!(
        rig.trace_of(&["planner."]),
        vec!["planner.speculate", "planner.start"]
    );
}

// ---- `Command::Settings` -----------------------------------------------------------------------
//
// `Command::Settings(AtlasSettings)` (queued by `atlas_settings_set` and when a run starts): the loop
// turns the earcons on or off (`sounds`) and tells the runtime (`Input::Settings{name_required}`).

#[test]
fn a_settings_command_makes_the_runtime_require_the_name() {
    use super::settings::AtlasSettings;
    let mut l = loop_rig(allowing_mail(), vec![frontmost_source()], CFG);
    l.tx.send(Command::Settings(AtlasSettings {
        name_required: true,
        sounds: true,
    }))
    .unwrap();
    let voice = |session: u64, text: &str| {
        Command::Input(Input::Voice(SpeechEvent::Final {
            session,
            seq: 1,
            ts_ms: 0,
            text: text.into(),
            stop_to_text_ms: None,
        }))
    };
    l.tx.send(voice(1, "click Reply")).unwrap();
    l.el.iterate(l.env.now());
    assert_eq!(l.desk.perform_count(), 0, "unaddressed: ignored");
    assert!(
        l.ui.on("transcript").is_empty(),
        "and not even shown: {:?}",
        l.ui.all()
    );
    l.tx.send(voice(2, "Atlas, click Reply")).unwrap();
    l.el.iterate(l.env.now());
    assert_eq!(l.desk.perform_count(), 1, "{:?}", l.ui.all());

    // A typed command never needs the name, and turning the setting off restores voice.
    l.tx.send(Command::Input(Input::Text("click Get Mail".into())))
        .unwrap();
    l.el.iterate(l.env.now());
    assert_eq!(l.desk.perform_count(), 2);
    l.tx.send(Command::Settings(AtlasSettings::default()))
        .unwrap();
    l.tx.send(voice(3, "click Reply")).unwrap();
    l.el.iterate(l.env.now());
    assert_eq!(l.desk.perform_count(), 3, "name no longer required");
}

#[test]
fn a_settings_command_turns_the_earcons_off_and_on() {
    use super::earcon::Earcon;
    use super::settings::AtlasSettings;
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let played = recording_player(&mut rig);
    let Rig { exec, env, ui, .. } = rig;
    let (tx, rx) = channel();
    let mut el = EventLoop::new(exec, vec![], rx, CFG);

    tx.send(Command::Settings(AtlasSettings {
        name_required: false,
        sounds: false,
    }))
    .unwrap();
    tx.send(Command::Input(Input::Text("click Reply".into())))
        .unwrap();
    el.iterate(env.now());
    assert_eq!(ui.receipts().len(), 1, "{:?}", ui.all());
    assert!(
        played.lock().unwrap().is_empty(),
        "sounds off: {:?}",
        played.lock().unwrap()
    );

    env.clock.advance(1_000);
    tx.send(Command::Settings(AtlasSettings::default()))
        .unwrap();
    tx.send(Command::Input(Input::Text("click Get Mail".into())))
        .unwrap();
    el.iterate(env.now());
    assert_eq!(ui.receipts().len(), 2, "{:?}", ui.all());
    assert_eq!(
        *played.lock().unwrap(),
        vec![Earcon::Done],
        "sounds on again"
    );
}

#[test]
fn turning_sounds_off_mid_task_silences_the_thinking_sound_too() {
    use super::settings::AtlasSettings;
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    let played = recording_player(&mut rig);
    rig.text("open TextEdit, create a new document and then type hello world");
    assert_eq!(rig.planner_started.lock().unwrap().len(), 1);
    let Rig { exec, env, .. } = rig;
    let (tx, rx) = channel();
    let mut el = EventLoop::new(exec, vec![], rx, CFG);
    tx.send(Command::Settings(AtlasSettings {
        name_required: false,
        sounds: false,
    }))
    .unwrap();
    el.iterate(env.now());
    el.iterate(env.now() + 5_000);
    el.iterate(env.now() + 10_000);
    assert!(
        played.lock().unwrap().is_empty(),
        "{:?}",
        played.lock().unwrap()
    );
}

#[test]
fn a_stop_does_not_wait_behind_the_planners_queued_commands() {
    // `key down x20` is twenty commands in the queue; the user's stop comes after them.
    let stops = [
        Input::Tick,
        Input::Stop,
        Input::Text("stop".into()),
        Input::Voice(SpeechEvent::Final {
            session: 1,
            seq: 1,
            ts_ms: 0,
            text: "Stop.".into(),
            stop_to_text_ms: None,
        }),
    ];
    for stop in stops {
        let what = format!("{stop:?}");
        let mut l = loop_rig(allowing_mail(), vec![frontmost_source()], CFG);
        l.el.iterate(l.env.now());
        for _ in 0..20 {
            l.tx.send(Command::Input(Input::Action {
                action: ResolvedAction {
                    action: Action::Key(crate::atlas::action::KeyCombo {
                        key: "down".into(),
                        ..Default::default()
                    }),
                    target: None,
                    ..press(0)
                },
                snap: crate::atlas::model::SnapshotId(0),
                anchor: None,
                epoch: Epoch(0),
            }))
            .unwrap();
        }
        l.tx.send(Command::Input(stop)).unwrap();
        l.el.iterate(l.env.now());
        // The control: without a stop all of them run.
        let want = if what == "Tick" { 20 } else { 0 };
        assert_eq!(l.desk.perform_count(), want, "{what}: {:?}", l.ui.all());
    }
}

#[test]
fn a_key_left_down_comes_up_when_the_turn_ends_and_when_anything_ends_the_task() {
    let arrow = |epoch, hold| Input::Action {
        action: ResolvedAction {
            action: Action::Key(KeyCombo {
                key: "right".into(),
                hold,
                ..Default::default()
            }),
            target: None,
            ..press(0)
        },
        snap: SnapshotId(0),
        anchor: None,
        epoch,
    };
    let down = || {
        let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
        rig.text("have a look at what is new here");
        let epoch = lock(&rig.planner_started).last().unwrap().epoch;
        rig.send(arrow(epoch, Hold::Open));
        assert!(rig.desk.held.load(Ordering::SeqCst), "{:?}", rig.ui.all());
        // It stays down across the next command and the ticks.
        rig.send(arrow(epoch, Hold::Tap));
        rig.send(Input::Tick);
        assert_eq!(rig.desk.perform_count(), 2);
        assert!(rig.desk.held.load(Ordering::SeqCst));
        (rig, epoch)
    };
    type End = fn(&Rig, Epoch) -> Input;
    let ends: [(&str, End); 7] = [
        ("replan", |_, epoch| Input::PlannerReplan { epoch }),
        ("done", |_, epoch| Input::PlannerDone { epoch }),
        ("stop", |_, _| Input::Stop),
        ("kill", |rig, _| {
            rig.env.cell.publish(false, true, 1);
            Input::Takeover(Signal::Kill)
        }),
        ("the person's hands", |rig, _| {
            rig.env.cell.publish(true, false, 1);
            Input::Takeover(Signal::Pause)
        }),
        ("a password field", |rig, _| {
            rig.env.cell.set_keyboard_blind(true);
            Input::KeyboardBlind(true)
        }),
        ("a new request", |_, _| Input::Text("click Reply".into())),
    ];
    for (what, end) in ends {
        let (mut rig, epoch) = down();
        let end = end(&rig, epoch);
        rig.send(end);
        assert!(!rig.desk.held.load(Ordering::SeqCst), "{what}");
    }
    // A later line that is refused.
    let (mut rig, epoch) = down();
    rig.send(Input::Action {
        action: press(9_999),
        snap: SnapshotId(1),
        anchor: None,
        epoch,
    });
    assert!(!rig.desk.held.load(Ordering::SeqCst), "a refusal");
}

fn when_reply_is(rig: &mut Rig, words: &str, epoch: Epoch) -> Input {
    use crate::atlas::trigger::{On, Step, Test, Trigger};
    let snap = lock(&rig.planner_started).last().unwrap().snapshot.clone();
    let reply = snap.nodes.iter().find(|n| n.title == "Reply").unwrap().id;
    Input::Trigger {
        epoch,
        trigger: Box::new(Trigger {
            what: "when Reply".to_string(),
            on: On::Control(crate::atlas::actuate::anchor_of(&snap, reply)),
            test: Test::Is(words.to_string()),
            within_ms: 10_000,
            steps: vec![Step::PressIt],
            otherwise: vec![],
        }),
    }
}

#[test]
fn a_trigger_is_looked_at_in_every_pass_and_acts_in_the_pass_that_finds_it_true() {
    let env = Env::new();
    let mut desk = FakeDeskPort::new(&env.clock);
    let mut looks = 0;
    desk.before_look = Some(Box::new(move |d| {
        looks += 1;
        if looks == 3 {
            let id = d.id_of("Reply");
            d.nodes[id.0 as usize].title = "Go".to_string();
        }
    }));
    let mut rig = Rig::with(env, desk, SharedPlanner::new(), allowing_mail()).with_mail_in_front();
    rig.text("have a look at what is new here");
    let epoch = lock(&rig.planner_started).last().unwrap().epoch;
    let set = when_reply_is(&mut rig, "Go", epoch);
    rig.send(set);
    rig.send(Input::PlannerReplan { epoch });
    let readings = rig.desk.snapshot_count();
    for pass in 1..=3 {
        assert_eq!(rig.desk.perform_count(), 0, "{pass}");
        let now = rig.env.now();
        rig.exec.watch(now);
    }
    assert_eq!(rig.desk.perform_count(), 1, "{:?}", rig.ui.all());
    // The window is read again only for the next turn, which begins now.
    assert_eq!(rig.desk.snapshot_count(), readings + 1);
    assert_eq!(lock(&rig.planner_started).len(), 2);
    let now = rig.env.now();
    rig.exec.watch(now);
    assert_eq!(rig.desk.perform_count(), 1);
}

#[test]
fn a_key_stays_down_while_a_trigger_stands() {
    let mut rig = Rig::new(allowing_mail()).with_mail_in_front();
    rig.text("have a look at what is new here");
    let epoch = lock(&rig.planner_started).last().unwrap().epoch;
    rig.send(Input::Action {
        action: ResolvedAction {
            action: Action::Key(KeyCombo {
                key: "right".into(),
                hold: Hold::Open,
                ..Default::default()
            }),
            target: None,
            ..press(0)
        },
        snap: SnapshotId(0),
        anchor: None,
        epoch,
    });
    let set = when_reply_is(&mut rig, "Go", epoch);
    rig.send(set);
    rig.send(Input::PlannerReplan { epoch });
    assert!(rig.desk.held.load(Ordering::SeqCst));
    rig.env.clock.advance(10_001);
    let now = rig.env.now();
    rig.exec.watch(now);
    assert!(!rig.desk.held.load(Ordering::SeqCst), "the turn is over");
}

#[test]
fn a_menu_is_closed_through_its_snapshot_unless_the_task_is_stopped() {
    let close = |epoch| Effect::CloseMenu {
        snap: SnapshotId(1),
        node: Some(NodeId(2)),
        epoch,
    };
    let mut rig = Rig::new(allowing_mail());
    let e = rig.env.epoch.current();
    let now = rig.env.now();
    rig.exec.run_effects(vec![close(e)], now);
    let want = vec![(SnapshotId(1), Some(NodeId(2)), e)];
    assert_eq!(*lock(&rig.desk.closed_menus), want);
    rig.exec.run_effects(vec![close(Epoch(e.0 + 1))], now);
    rig.env.kill.store(true, Ordering::SeqCst);
    rig.exec.run_effects(vec![close(e)], now);
    assert_eq!(*lock(&rig.desk.closed_menus), want, "a stopped task");
}

// ---- the early open (`runtime/early.rs`) through the executor and the loop ----------------------------

/// Mail in front; Notes may be opened early when `on`.
struct EarlyRig {
    exec: Executor,
    env: Env,
    desk: Arc<DeskLog>,
    started: Arc<Mutex<Vec<PlannerRequest>>>,
    played: Arc<Mutex<Vec<super::earcon::Earcon>>>,
}

fn early_rig(on: bool, tweak: impl FnOnce(&Env, &mut FakeDeskPort)) -> EarlyRig {
    let env = Env::new();
    let mut rt = Runtime::new(
        RuntimeConfig {
            own_pid: OWN_PID,
            policy: allowing_mail(),
        },
        env.epoch.clone(),
        env.kill.clone(),
        env.cell.clone(),
    );
    if on {
        rt.set_early_open_probe(Box::new(|name, _| {
            (name == "notes").then(|| "Notes".into())
        }));
    }
    let mut desk = FakeDeskPort::new(&env.clock);
    // An app is opened by name, with no snapshot behind it.
    desk.know(OPEN_EARLY);
    tweak(&env, &mut desk);
    let (log, planner) = (desk.log.clone(), SharedPlanner::new());
    let started = planner.started.clone();
    let ports = Ports {
        desk: Box::new(desk),
        planner: Box::new(planner),
        ui: RecordingEmitter::new(None),
    };
    let mut exec = Executor::new(rt, ports, env.epoch.clone(), env.kill.clone());
    let played = Arc::new(Mutex::new(Vec::new()));
    let p = played.clone();
    exec.set_earcon(Box::new(move |e| lock(&p).push(e)));
    exec.handle(Input::Frontmost(mail_app()), env.now());
    EarlyRig {
        exec,
        env,
        desk: log,
        started,
        played,
    }
}

fn heard_so_far(words: &str) -> Input {
    Input::Voice(SpeechEvent::Partial {
        session: 1,
        seq: 1,
        ts_ms: 0,
        committed: String::new(),
        tentative: words.into(),
    })
}

fn last_words(text: &str) -> Input {
    Input::Voice(SpeechEvent::Final {
        session: 1,
        seq: 2,
        ts_ms: 0,
        text: text.into(),
        stop_to_text_ms: None,
    })
}

fn speech_end(reason: EndReason) -> Input {
    Input::Voice(SpeechEvent::End {
        session: 1,
        seq: 3,
        ts_ms: 0,
        reason,
    })
}

impl EarlyRig {
    fn send(&mut self, i: Input) {
        let now = self.env.now();
        self.exec.handle(i, now);
    }

    /// "open my notes and make a", long enough ago to be acted on.
    fn say_open_notes(&mut self) {
        self.send(Input::Voice(speech_start(1)));
        self.send(heard_so_far("open my notes and make a"));
        for _ in 0..6 {
            self.env.clock.advance(100);
            self.send(Input::Tick);
        }
    }
}

#[test]
fn a_final_that_moves_the_epoch_while_an_app_is_opened_early_does_not_open_it_again() {
    // The voice thread, on the final, while the executor is inside the launch.
    let mut r = early_rig(true, |env, desk| {
        let epoch = env.epoch.clone();
        desk.before_perform = Some(Box::new(move |_| {
            epoch.bump();
        }));
    });
    r.say_open_notes();
    assert_eq!(r.desk.perform_count(), 1);
    let said = "open my notes and make a new one";
    r.send(last_words(said));
    assert_eq!(r.desk.perform_count(), 1);
    let started = lock(&r.started);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].msg, said);
    let note = &started[0].turn.last_turn[0];
    assert!(note.contains("while the user was still speaking"), "{note}");
}

/// A pass hands every command the time it began at, and a screen read in the middle of it takes a while.
#[test]
fn words_that_waited_behind_a_screen_read_have_not_stood_that_long() {
    let r = early_rig(true, |env, desk| {
        let clock = env.clock.clone();
        desk.before_snapshot = Some(Box::new(move || clock.advance(500)));
    });
    let (tx, rx) = channel();
    let mut el = EventLoop::new(r.exec, vec![], rx, CFG);
    el.iterate(r.env.now());
    r.env.clock.advance(100);
    for i in [
        Input::Voice(speech_start(1)),
        heard_so_far("open my notes and make a"),
    ] {
        tx.send(Command::Input(i)).unwrap();
    }
    el.iterate(r.env.now());
    let heard_at = r.env.now();
    while r.desk.perform_count() == 0 && r.env.now() < heard_at + 2_000 {
        r.env.clock.advance(10);
        el.iterate(r.env.now());
    }
    let stood = r.env.now() - heard_at;
    assert!((220..=420).contains(&stood), "opened after {stood} ms");
}

#[test]
fn an_early_open_that_nothing_comes_of_sounds_like_one_that_never_was() {
    for how in ["stop", "cancel", "empty", "only opened"] {
        let sounds = |on: bool| {
            let mut r = early_rig(on, |_, _| {});
            r.say_open_notes();
            assert_eq!(r.desk.perform_count(), usize::from(on));
            r.env.clock.advance(1_000);
            match how {
                "stop" => {
                    r.send(last_words("Stop."));
                    r.send(speech_end(EndReason::Final));
                }
                "cancel" => r.send(speech_end(EndReason::Cancel)),
                "only opened" => {
                    r.send(last_words("Open my notes."));
                    r.send(speech_end(EndReason::Final));
                }
                _ => r.send(speech_end(EndReason::Empty)),
            }
            for _ in 0..30 {
                r.env.clock.advance(100);
                r.send(Input::Tick);
            }
            let played = lock(&r.played).clone();
            played
        };
        assert_eq!(sounds(true), sounds(false), "{how}");
    }
}
