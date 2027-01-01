// The pure input-tap layer. API and exact rules: contract at the top of `tap.rs`.
// Event-type numbers below are the literal CGEventType values from CGEventTypes.h on purpose: a
// wrong constant in production must not be mirrored here.

use proptest::prelude::*;

use crate::atlas::actuate::ATLAS_EVENT_TAG;
use crate::atlas::model::UserInput;
use crate::atlas::takeover::{Signal, Takeover, ESC_KEYCODE};
use crate::atlas::tap::*;

const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const MOUSE_MOVED: u32 = 5;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const FLAGS_CHANGED: u32 = 12;
const SCROLL: u32 = 22;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const OTHER_DRAGGED: u32 = 27;
const DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

const OWN: i32 = 4242;

fn core() -> TapCore {
    TapCore::new(OWN)
}

fn key_ev(kind: u32, code: i64) -> RawTapEvent {
    RawTapEvent {
        keycode: code,
        ..RawTapEvent::new(kind)
    }
}

fn tagged(mut e: RawTapEvent) -> RawTapEvent {
    e.user_data = ATLAS_EVENT_TAG;
    e
}

fn from_pid(mut e: RawTapEvent, pid: i64) -> RawTapEvent {
    e.source_pid = pid;
    e
}

fn mouse_ev(kind: u32, dx: f64, dy: f64) -> RawTapEvent {
    RawTapEvent {
        dx,
        dy,
        ..RawTapEvent::new(kind)
    }
}

#[test]
fn tap_mode_is_active_pass_through_not_listen_only() {
    // A listen-only keyboard tap needs Input Monitoring TCC, which Atlas does not have.
    assert_eq!(TAP_MODE, TapMode::ActivePassThrough);
}

#[test]
fn the_verdict_is_pass_through_for_every_kind_of_answer() {
    let answers = [
        TapAction::Ignore,
        TapAction::Reenable,
        TapAction::Forward(UserInput::Key {
            code: 53,
            down: true,
            tagged: false,
        }),
        TapAction::Forward(UserInput::Key {
            code: 0,
            down: false,
            tagged: true,
        }),
        TapAction::Forward(UserInput::Click { tagged: false }),
        TapAction::Forward(UserInput::MouseMove {
            dx: 1.0,
            dy: -1.0,
            tagged: false,
        }),
    ];
    for a in answers {
        assert_eq!(verdict(&a), Verdict::PassThrough, "{a:?}");
    }
}

#[test]
fn the_decision_for_a_real_event_never_asks_to_swallow_it() {
    let mut c = core();
    for kind in [
        KEY_DOWN,
        KEY_UP,
        LEFT_DOWN,
        MOUSE_MOVED,
        SCROLL,
        DISABLED_BY_TIMEOUT,
        9999,
    ] {
        let a = c.handle(&key_ev(kind, 53));
        assert_eq!(verdict(&a), Verdict::PassThrough, "kind {kind}: {a:?}");
    }
}

// ---- keys --------------------------------------------------------------------------------

#[test]
fn an_untagged_key_down_forwards_key_down() {
    assert_eq!(
        core().handle(&key_ev(KEY_DOWN, 36)),
        TapAction::Forward(UserInput::Key {
            code: 36,
            down: true,
            tagged: false
        })
    );
}

#[test]
fn an_untagged_key_up_forwards_key_up() {
    assert_eq!(
        core().handle(&key_ev(KEY_UP, 36)),
        TapAction::Forward(UserInput::Key {
            code: 36,
            down: false,
            tagged: false
        })
    );
}

#[test]
fn the_atlas_tag_in_the_user_data_marks_a_key_tagged_down_and_up() {
    assert_eq!(
        core().handle(&tagged(key_ev(KEY_DOWN, 8))),
        TapAction::Forward(UserInput::Key {
            code: 8,
            down: true,
            tagged: true
        })
    );
    assert_eq!(
        core().handle(&tagged(key_ev(KEY_UP, 8))),
        TapAction::Forward(UserInput::Key {
            code: 8,
            down: false,
            tagged: true
        })
    );
}

#[test]
fn the_tag_value_is_the_one_the_actuator_stamps_on_its_events() {
    // Literal on purpose: the actuator and the tap must agree on this exact number.
    let mut e = key_ev(KEY_DOWN, 1);
    e.user_data = 0x004B_4553_5452_454C;
    assert!(matches!(
        core().handle(&e),
        TapAction::Forward(UserInput::Key { tagged: true, .. })
    ));
}

#[test]
fn other_user_data_is_not_our_tag() {
    for ud in [
        0,
        1,
        -1,
        ATLAS_EVENT_TAG + 1,
        ATLAS_EVENT_TAG - 1,
        ATLAS_EVENT_TAG ^ 1,
        ATLAS_EVENT_TAG << 1,
        i64::MAX,
        i64::MIN,
    ] {
        let mut e = key_ev(KEY_DOWN, 1);
        e.user_data = ud;
        assert_eq!(
            core().handle(&e),
            TapAction::Forward(UserInput::Key {
                code: 1,
                down: true,
                tagged: false
            }),
            "user_data {ud:#x}"
        );
    }
}

#[test]
fn keycodes_at_the_u16_bounds_are_forwarded() {
    for code in [0i64, 1, 53, 126, 65535] {
        assert_eq!(
            core().handle(&key_ev(KEY_DOWN, code)),
            TapAction::Forward(UserInput::Key {
                code: code as u16,
                down: true,
                tagged: false
            }),
            "{code}"
        );
    }
}

#[test]
fn a_keycode_outside_u16_is_ignored_not_truncated() {
    for code in [-1i64, 65536, 65536 + 53, i64::MAX, i64::MIN] {
        assert_eq!(
            core().handle(&key_ev(KEY_DOWN, code)),
            TapAction::Ignore,
            "{code}"
        );
        assert_eq!(
            core().handle(&key_ev(KEY_UP, code)),
            TapAction::Ignore,
            "{code}"
        );
    }
}

#[test]
fn an_autorepeat_esc_key_down_is_ignored() {
    let mut e = key_ev(KEY_DOWN, ESC_KEYCODE as i64);
    e.autorepeat = true;
    assert_eq!(core().handle(&e), TapAction::Ignore);
}

#[test]
fn an_autorepeat_of_another_key_still_counts_as_a_key_down() {
    let mut e = key_ev(KEY_DOWN, 0);
    e.autorepeat = true;
    assert_eq!(
        core().handle(&e),
        TapAction::Forward(UserInput::Key {
            code: 0,
            down: true,
            tagged: false
        })
    );
}

#[test]
fn a_flags_changed_event_is_ignored() {
    // Pressing a bare modifier is not a takeover; the real key that follows is.
    assert_eq!(core().handle(&key_ev(FLAGS_CHANGED, 56)), TapAction::Ignore);
}

// ---- mouse -------------------------------------------------------------------------------

#[test]
fn mouse_moves_and_every_drag_kind_forward_the_delta() {
    for kind in [MOUSE_MOVED, LEFT_DRAGGED, RIGHT_DRAGGED, OTHER_DRAGGED] {
        assert_eq!(
            core().handle(&mouse_ev(kind, 3.0, -4.5)),
            TapAction::Forward(UserInput::MouseMove {
                dx: 3.0,
                dy: -4.5,
                tagged: false
            }),
            "kind {kind}"
        );
    }
}

#[test]
fn a_tagged_mouse_move_is_tagged() {
    assert_eq!(
        core().handle(&tagged(mouse_ev(MOUSE_MOVED, 1.0, 1.0))),
        TapAction::Forward(UserInput::MouseMove {
            dx: 1.0,
            dy: 1.0,
            tagged: true
        })
    );
}

#[test]
fn a_zero_delta_move_is_still_forwarded_untouched() {
    assert_eq!(
        core().handle(&mouse_ev(MOUSE_MOVED, 0.0, 0.0)),
        TapAction::Forward(UserInput::MouseMove {
            dx: 0.0,
            dy: 0.0,
            tagged: false
        })
    );
}

#[test]
fn button_downs_forward_a_click_and_ups_are_ignored() {
    for kind in [LEFT_DOWN, RIGHT_DOWN, OTHER_DOWN] {
        assert_eq!(
            core().handle(&RawTapEvent::new(kind)),
            TapAction::Forward(UserInput::Click { tagged: false }),
            "{kind}"
        );
        assert_eq!(
            core().handle(&tagged(RawTapEvent::new(kind))),
            TapAction::Forward(UserInput::Click { tagged: true }),
            "{kind}"
        );
    }
    for kind in [LEFT_UP, RIGHT_UP, OTHER_UP] {
        assert_eq!(
            core().handle(&RawTapEvent::new(kind)),
            TapAction::Ignore,
            "{kind}"
        );
    }
}

#[test]
fn scroll_and_unknown_kinds_are_ignored() {
    // 0 null, 8/9 unused, 13..=21 system/app-defined, 23/24 tablet, 28+ unknown.
    // SCROLL (22) is not in this list: the scroll wheel is user input, see the tests for it further
    // down in this file.
    for kind in [
        0,
        8,
        9,
        13,
        14,
        15,
        16,
        17,
        20,
        21,
        23,
        24,
        28,
        29,
        1000,
        0x8000_0000,
        0xFFFF_FFFD,
    ] {
        assert_eq!(
            core().handle(&key_ev(kind, 53)),
            TapAction::Ignore,
            "kind {kind:#x}"
        );
    }
}

// ---- pid filter --------------------------------------------------------------------------

#[test]
fn events_from_atlas_own_pid_are_ignored_tagged_or_not() {
    for base in [
        key_ev(KEY_DOWN, 36),
        key_ev(KEY_UP, 36),
        RawTapEvent::new(LEFT_DOWN),
        mouse_ev(MOUSE_MOVED, 50.0, 50.0),
        key_ev(KEY_DOWN, ESC_KEYCODE as i64),
    ] {
        let own = from_pid(base, OWN as i64);
        assert_eq!(core().handle(&own), TapAction::Ignore, "{own:?}");
        assert_eq!(
            core().handle(&tagged(own)),
            TapAction::Ignore,
            "{own:?} tagged"
        );
    }
}

#[test]
fn hardware_events_with_source_pid_zero_are_not_filtered_as_atlas() {
    assert!(matches!(
        core().handle(&key_ev(KEY_DOWN, 36)),
        TapAction::Forward(_)
    ));
}

#[test]
fn another_process_posting_untagged_is_the_user_as_far_as_we_can_tell() {
    assert_eq!(
        core().handle(&from_pid(key_ev(KEY_DOWN, 36), 777)),
        TapAction::Forward(UserInput::Key {
            code: 36,
            down: true,
            tagged: false
        })
    );
}

#[test]
fn a_pid_that_only_matches_in_the_low_32_bits_is_not_atlas() {
    // source pid is a 64-bit field; 2^32 + OWN is not OWN.
    let e = from_pid(key_ev(KEY_DOWN, 36), (1i64 << 32) + OWN as i64);
    assert!(matches!(core().handle(&e), TapAction::Forward(_)));
}

#[test]
fn a_disable_is_answered_whatever_pid_the_os_stamped_on_it() {
    // A disable has to be answered even if the OS stamped some pid on it.
    let e = from_pid(RawTapEvent::new(DISABLED_BY_TIMEOUT), OWN as i64);
    assert_eq!(core().handle(&e), TapAction::Reenable);
}

// ---- disable and re-enable ---------------------------------------------------------------

#[test]
fn a_timeout_disable_asks_for_a_re_enable() {
    assert_eq!(
        core().handle(&RawTapEvent::new(DISABLED_BY_TIMEOUT)),
        TapAction::Reenable
    );
}

#[test]
fn a_user_input_disable_asks_for_a_re_enable() {
    assert_eq!(
        core().handle(&RawTapEvent::new(DISABLED_BY_USER_INPUT)),
        TapAction::Reenable
    );
}

#[test]
fn a_new_core_is_not_blind() {
    assert!(!core().is_blind());
}

#[test]
fn the_tap_is_blind_from_the_disable_until_the_re_enable_is_confirmed() {
    for kind in [DISABLED_BY_TIMEOUT, DISABLED_BY_USER_INPUT] {
        let mut c = core();
        assert_eq!(c.handle(&RawTapEvent::new(kind)), TapAction::Reenable);
        assert!(c.is_blind(), "blind after {kind:#x}");
        c.reenabled();
        assert!(!c.is_blind(), "sighted after reenabled()");
    }
}

#[test]
fn reenabled_without_a_prior_disable_is_harmless() {
    let mut c = core();
    c.reenabled();
    assert!(!c.is_blind());
}

#[test]
fn a_failed_re_enable_leaves_the_tap_blind_across_later_events() {
    let mut c = core();
    c.handle(&RawTapEvent::new(DISABLED_BY_TIMEOUT));
    // reenabled() is never called (CGEventTapEnable failed): other events must not clear it.
    c.handle(&key_ev(KEY_DOWN, 36));
    c.handle(&mouse_ev(MOUSE_MOVED, 1.0, 1.0));
    assert!(c.is_blind());
}

#[test]
fn a_second_disable_while_blind_asks_again_and_never_gives_up() {
    let mut c = core();
    for i in 0..50 {
        let kind = if i % 2 == 0 {
            DISABLED_BY_TIMEOUT
        } else {
            DISABLED_BY_USER_INPUT
        };
        assert_eq!(
            c.handle(&RawTapEvent::new(kind)),
            TapAction::Reenable,
            "disable #{i}"
        );
        assert!(c.is_blind());
    }
    c.reenabled();
    assert!(!c.is_blind());
}

#[test]
fn translation_keeps_working_after_a_disable_and_re_enable() {
    let mut c = core();
    c.handle(&RawTapEvent::new(DISABLED_BY_USER_INPUT));
    c.reenabled();
    assert_eq!(
        c.handle(&key_ev(KEY_DOWN, 36)),
        TapAction::Forward(UserInput::Key {
            code: 36,
            down: true,
            tagged: false
        })
    );
}

// ---- composed with the takeover state machine -------------------------------------------

fn feed(c: &mut TapCore, t: &mut Takeover, ev: RawTapEvent, now: u64) -> Option<Signal> {
    match c.handle(&ev) {
        TapAction::Forward(i) => t.on_input(i, now),
        _ => None,
    }
}

#[test]
fn a_tagged_key_leaves_the_agent_acting_and_an_untagged_key_pauses_it() {
    let mut c = core();
    let mut t = Takeover::default();
    assert_eq!(feed(&mut c, &mut t, tagged(key_ev(KEY_DOWN, 0)), 100), None);
    assert_eq!(feed(&mut c, &mut t, tagged(key_ev(KEY_UP, 0)), 110), None);
    assert!(t.may_act());
    assert_eq!(
        feed(&mut c, &mut t, key_ev(KEY_DOWN, 0), 200),
        Some(Signal::Pause)
    );
    assert!(!t.may_act());
}

#[test]
fn two_presses_of_esc_with_their_releases_kill() {
    let mut c = core();
    let mut t = Takeover::default();
    let esc = ESC_KEYCODE as i64;
    assert_eq!(
        feed(&mut c, &mut t, key_ev(KEY_DOWN, esc), 100),
        Some(Signal::Pause)
    );
    assert_eq!(feed(&mut c, &mut t, key_ev(KEY_UP, esc), 140), None);
    assert_eq!(
        feed(&mut c, &mut t, key_ev(KEY_DOWN, esc), 300),
        Some(Signal::Kill)
    );
    assert_eq!(feed(&mut c, &mut t, key_ev(KEY_UP, esc), 340), None);
    assert!(!t.may_act());
}

#[test]
fn a_single_esc_press_down_and_up_does_not_kill() {
    let mut c = core();
    let mut t = Takeover::default();
    let esc = ESC_KEYCODE as i64;
    feed(&mut c, &mut t, key_ev(KEY_DOWN, esc), 100);
    let up = feed(&mut c, &mut t, key_ev(KEY_UP, esc), 150);
    assert_eq!(up, None);
    assert_ne!(
        t.on_input(
            UserInput::Key {
                code: 1,
                down: true,
                tagged: false
            },
            200
        ),
        Some(Signal::Kill)
    );
}

#[test]
fn holding_esc_with_autorepeat_does_not_kill() {
    let mut c = core();
    let mut t = Takeover::default();
    let esc = ESC_KEYCODE as i64;
    assert_eq!(
        feed(&mut c, &mut t, key_ev(KEY_DOWN, esc), 100),
        Some(Signal::Pause)
    );
    for i in 1..=10u64 {
        let mut rep = key_ev(KEY_DOWN, esc);
        rep.autorepeat = true;
        assert_eq!(feed(&mut c, &mut t, rep, 100 + i * 30), None, "repeat {i}");
    }
    assert!(!t.may_act(), "still paused, not resumed or killed");
    // A real second press right after is the Esc pair.
    assert_eq!(feed(&mut c, &mut t, key_ev(KEY_UP, esc), 450), None);
    assert_eq!(
        feed(&mut c, &mut t, key_ev(KEY_DOWN, esc), 500),
        Some(Signal::Kill)
    );
}

#[test]
fn our_own_tagged_typing_never_pauses_even_with_moves_and_clicks_around_it() {
    let mut c = core();
    let mut t = Takeover::default();
    for i in 0..20u64 {
        assert_eq!(
            feed(&mut c, &mut t, tagged(key_ev(KEY_DOWN, 0)), i * 10),
            None
        );
        assert_eq!(
            feed(&mut c, &mut t, tagged(key_ev(KEY_UP, 0)), i * 10 + 5),
            None
        );
    }
    // Atlas's own process (e.g. its UI) moving things is not the user either.
    assert_eq!(
        feed(
            &mut c,
            &mut t,
            from_pid(mouse_ev(MOUSE_MOVED, 100.0, 100.0), OWN as i64),
            300
        ),
        None
    );
    assert_eq!(
        feed(
            &mut c,
            &mut t,
            from_pid(RawTapEvent::new(LEFT_DOWN), OWN as i64),
            310
        ),
        None
    );
    assert!(t.may_act());
}

#[test]
fn a_real_mouse_move_past_the_slop_pauses_through_the_tap() {
    let mut c = core();
    let mut t = Takeover::default();
    assert_eq!(
        feed(&mut c, &mut t, mouse_ev(MOUSE_MOVED, 9.0, 0.0), 0),
        None
    );
    assert_eq!(
        feed(&mut c, &mut t, mouse_ev(MOUSE_MOVED, 15.0, 20.0), 10),
        Some(Signal::Pause),
        "net (24, 20)"
    );
}

#[test]
fn small_pointer_jitter_through_the_tap_pauses_nothing() {
    let mut c = core();
    let mut t = Takeover::default();
    for i in 0..30u64 {
        assert_eq!(
            feed(&mut c, &mut t, mouse_ev(MOUSE_MOVED, 1.0, 0.0), i * 100),
            None
        );
    }
    assert!(t.may_act());
}

// ---- properties --------------------------------------------------------------------------

fn any_event() -> impl Strategy<Value = RawTapEvent> {
    (
        prop_oneof![
            Just(LEFT_DOWN),
            Just(LEFT_UP),
            Just(MOUSE_MOVED),
            Just(KEY_DOWN),
            Just(KEY_UP),
            Just(FLAGS_CHANGED),
            Just(SCROLL),
            Just(DISABLED_BY_TIMEOUT),
            Just(DISABLED_BY_USER_INPUT),
            any::<u32>(),
        ],
        any::<i64>(),
        any::<bool>(),
        prop_oneof![Just(0i64), Just(ATLAS_EVENT_TAG), any::<i64>()],
        prop_oneof![Just(0i64), Just(OWN as i64), 1i64..100_000],
        -1000.0f64..1000.0,
        -1000.0f64..1000.0,
    )
        .prop_map(
            |(kind, keycode, autorepeat, user_data, source_pid, dx, dy)| RawTapEvent {
                kind,
                keycode,
                autorepeat,
                user_data,
                source_pid,
                dx,
                dy,
            },
        )
}

// ===========================================================================================
// TapBrain, the blind state, drop counters and log lines, and the scroll wheel. Contract: the
// module doc in `tap.rs`.
// ===========================================================================================

use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::Duration;

use crate::atlas::runtime::KEYBOARD_BLIND_REASON;
use crate::atlas::takeover::TakeoverCell;

fn brain_with(
    cap: usize,
) -> (
    TapBrain,
    Arc<TakeoverCell>,
    Receiver<Signal>,
    SyncSender<Signal>,
) {
    let cell = Arc::new(TakeoverCell::default());
    let (tx, rx) = sync_channel(cap);
    (TapBrain::new(OWN, cell.clone(), tx.clone()), cell, rx, tx)
}

fn esc_down() -> RawTapEvent {
    key_ev(KEY_DOWN, ESC_KEYCODE as i64)
}

fn letter_down() -> RawTapEvent {
    key_ev(KEY_DOWN, 0)
}

fn drain(rx: &Receiver<Signal>) -> Vec<Signal> {
    rx.try_iter().collect()
}

#[test]
fn while_the_runtime_says_idle_the_users_input_pauses_nothing_and_busy_makes_it_count_again() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    cell.set_idle(true);
    b.on_event(&letter_down(), 100);
    b.on_event(&RawTapEvent::new(LEFT_DOWN), 110);
    b.on_event(&mouse_ev(MOUSE_MOVED, 200.0, 0.0), 120);
    b.on_event(&RawTapEvent::new(SCROLL), 130);
    assert!(cell.may_act() && !cell.paused(), "nothing was in flight");
    assert!(drain(&rx).is_empty());

    cell.set_idle(false);
    b.on_event(&letter_down(), 1_000);
    assert!(cell.paused());
    assert_eq!(drain(&rx), vec![Signal::Pause]);
}

// With nothing in flight Esc-Esc is the app's (a terminal CLI uses a double Esc, which must not kill an
// idle Atlas); it kills only while the runtime is busy. The same rule as `takeover_tests.rs`, through the tap's brain.
#[test]
fn esc_esc_does_not_kill_while_the_runtime_says_idle_and_kills_once_it_is_busy() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    cell.set_idle(true);
    b.on_event(&esc_down(), 100);
    b.on_event(&esc_down(), 300);
    assert!(!cell.killed());
    assert!(cell.may_act(), "still armed: no re-arm needed");
    assert!(drain(&rx).is_empty());

    cell.set_idle(false);
    b.on_event(&esc_down(), 5_000);
    b.on_event(&esc_down(), 5_200);
    assert!(cell.killed());
    assert_eq!(drain(&rx), vec![Signal::Pause, Signal::Kill]);
}

// The runtime's pause publishes idle between the two Escs; the pair still kills.
#[test]
fn esc_esc_kills_when_busy_at_the_first_esc_even_if_the_pause_published_idle_before_the_second() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    cell.set_idle(false);
    b.on_event(&esc_down(), 100);
    assert!(cell.paused());
    // The runtime handled the pause: nothing in flight any more.
    cell.set_idle(true);
    b.on_event(&esc_down(), 300);
    assert!(cell.killed(), "busy at the first Esc of the pair");
    assert!(!cell.may_act());
    assert_eq!(drain(&rx), vec![Signal::Pause, Signal::Kill]);
}

// ---- the takeover decision is made inside the callback, off the lossy queue --------------

#[test]
fn esc_esc_survives_a_100k_mouse_move_flood_with_the_signal_channel_full() {
    let (mut b, cell, rx, tx) = brain_with(1);
    tx.try_send(Signal::Resume)
        .expect("pre-fill the one slot: the consumer is stalled");
    for i in 0..100_000u64 {
        assert_eq!(
            b.on_event(&mouse_ev(MOUSE_MOVED, 2.0, 0.0), i),
            Verdict::PassThrough
        );
    }
    assert!(cell.paused(), "the flood paused the agent");
    assert_eq!(b.on_event(&esc_down(), 100_010), Verdict::PassThrough);
    assert_eq!(b.on_event(&esc_down(), 100_300), Verdict::PassThrough);
    assert!(
        cell.killed(),
        "the kill lives in the cell even though no signal fit in the channel"
    );
    assert!(!cell.may_act());
    assert_eq!(
        drain(&rx),
        vec![Signal::Resume],
        "only the pre-filled item is in the channel"
    );
    assert_eq!(
        b.signals_dropped(),
        2,
        "the Pause and the Kill could not be queued"
    );
}

#[test]
fn a_stalled_consumer_never_blocks_the_callback_and_the_kill_still_lands() {
    let (mut b, cell, _rx, tx) = brain_with(1);
    let _keep_open = tx; // the receiver is alive but never read
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // 1000 pause/resume cycles: 2000 transitions into a channel that holds one.
        for i in 0..1000u64 {
            let base = i * 3_000;
            b.on_event(&letter_down(), base);
            b.tick(base + 1_500);
        }
        b.on_event(&esc_down(), 3_000_000);
        b.on_event(&esc_down(), 3_000_300);
        let _ = done_tx.send((cell.killed(), b.signals_dropped()));
    });
    match done_rx.recv_timeout(Duration::from_secs(20)) {
        Ok((killed, dropped)) => {
            assert!(killed, "Esc-Esc must kill with a stalled consumer");
            assert_eq!(dropped, 2_001, "2002 transitions, 1 fit");
        }
        Err(RecvTimeoutError::Timeout) => panic!("the callback blocked on a full signal channel"),
        Err(RecvTimeoutError::Disconnected) => panic!("the worker panicked before finishing"),
    }
}

#[test]
fn a_move_flood_sends_the_one_pause_transition_not_one_signal_per_event() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    for i in 0..100_000u64 {
        b.on_event(&mouse_ev(MOUSE_MOVED, 2.0, 1.0), i);
    }
    assert_eq!(drain(&rx), vec![Signal::Pause]);
    assert_eq!(b.signals_dropped(), 0);
    assert!(cell.paused() && !cell.killed());
}

#[test]
fn each_transition_is_published_once_in_order() {
    let (mut b, cell, rx, _tx) = brain_with(16);
    b.on_event(&letter_down(), 10);
    assert!(cell.paused());
    assert_eq!(cell.since_ms(), 10);
    b.on_event(&letter_down(), 110);
    b.tick(1_609);
    assert!(cell.paused(), "1 ms short of the idle resume");
    b.tick(1_610);
    assert!(!cell.paused());
    assert_eq!(
        cell.since_ms(),
        1_610,
        "since_ms is when the state last changed"
    );
    b.on_event(&esc_down(), 2_000);
    b.on_event(&esc_down(), 2_300);
    assert!(cell.killed());
    assert_eq!(cell.since_ms(), 2_300);
    b.on_event(&letter_down(), 2_400);
    b.tick(99_999);
    assert_eq!(
        drain(&rx),
        vec![Signal::Pause, Signal::Resume, Signal::Pause, Signal::Kill]
    );
    assert!(
        cell.killed() && !cell.may_act(),
        "kill is absorbing: no resume, no new signals"
    );
}

#[test]
fn the_esc_pair_is_timed_by_event_timestamps_not_by_when_the_callback_ran() {
    // Both events are fed back to back; only their own timestamps are 600 ms apart.
    let (mut b, cell, _rx, _tx) = brain_with(8);
    b.on_event(&esc_down(), 10_000);
    b.on_event(&esc_down(), 10_600);
    assert!(cell.killed(), "600 ms apart (inclusive) is a pair");

    let (mut b, cell, _rx, _tx) = brain_with(8);
    b.on_event(&esc_down(), 10_000);
    b.on_event(&esc_down(), 10_601);
    assert!(!cell.killed(), "601 ms apart is not");

    // The same pair delivered 5 seconds late by a slow consumer still has its own 300 ms spacing:
    // the brain has no clock of its own to be late with.
    let (mut b, cell, _rx, _tx) = brain_with(8);
    std::thread::sleep(Duration::from_millis(1));
    b.on_event(&esc_down(), 1_000);
    b.on_event(&esc_down(), 1_300);
    assert!(cell.killed());
}

#[test]
fn the_idle_resume_is_timed_by_event_time_and_restarted_by_later_user_input() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    b.on_event(&letter_down(), 5_000);
    assert!(cell.paused());
    assert_eq!(cell.since_ms(), 5_000);
    // A big move while paused restarts the idle timer at its own timestamp.
    b.on_event(&mouse_ev(MOUSE_MOVED, 30.0, 0.0), 6_000);
    b.tick(7_499);
    assert!(cell.paused(), "1499 ms after the last input");
    b.tick(7_500);
    assert!(!cell.paused());
    assert_eq!(drain(&rx), vec![Signal::Pause, Signal::Resume]);
}

#[test]
fn tagged_and_own_process_events_leave_the_cell_and_the_channel_untouched() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    for (ev, ts) in [
        (tagged(key_ev(KEY_DOWN, 8)), 10),
        (tagged(key_ev(KEY_UP, 8)), 20),
        (tagged(RawTapEvent::new(LEFT_DOWN)), 30),
        (tagged(mouse_ev(MOUSE_MOVED, 90.0, 90.0)), 40),
        (from_pid(mouse_ev(MOUSE_MOVED, 90.0, 90.0), OWN as i64), 50),
        (from_pid(esc_down(), OWN as i64), 60),
        (from_pid(esc_down(), OWN as i64), 70),
    ] {
        assert_eq!(b.on_event(&ev, ts), Verdict::PassThrough);
    }
    assert!(cell.may_act() && !cell.paused() && !cell.killed());
    assert_eq!(cell.since_ms(), 0);
    assert!(drain(&rx).is_empty());
}

#[test]
fn a_user_pause_then_a_runtime_reset_of_the_cell_re_arms_the_brain_without_a_stale_resume() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    b.on_event(&letter_down(), 1_000);
    assert!(cell.paused());
    cell.reset(); // the runtime on Input::Reset
    b.tick(5_000);
    assert!(!cell.paused());
    b.on_event(&letter_down(), 5_100);
    assert!(cell.paused(), "the next user input pauses again");
    assert_eq!(
        drain(&rx),
        vec![Signal::Pause, Signal::Pause],
        "no Resume for a pause the runtime already cleared"
    );
}

#[test]
fn a_runtime_reset_of_the_cell_clears_a_kill_in_the_brain_too() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    b.on_event(&esc_down(), 1_000);
    b.on_event(&esc_down(), 1_200);
    assert!(cell.killed());
    cell.reset();
    assert!(cell.may_act());
    b.on_event(&letter_down(), 9_000);
    assert!(
        cell.paused() && !cell.killed(),
        "a killed Takeover must not stay absorbing after the reset"
    );
    // And Esc-Esc can kill again.
    b.on_event(&esc_down(), 20_000);
    b.on_event(&esc_down(), 20_300);
    assert!(cell.killed());
    assert_eq!(
        drain(&rx),
        vec![Signal::Pause, Signal::Kill, Signal::Pause, Signal::Kill]
    );
}

#[test]
fn the_brain_passes_every_kind_through_including_the_disable_notices() {
    let (mut b, _cell, _rx, _tx) = brain_with(64);
    for (i, kind) in [
        KEY_DOWN,
        KEY_UP,
        LEFT_DOWN,
        LEFT_UP,
        MOUSE_MOVED,
        SCROLL,
        FLAGS_CHANGED,
        9999,
        DISABLED_BY_TIMEOUT,
        DISABLED_BY_USER_INPUT,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            b.on_event(&key_ev(kind, 53), i as u64 * 1_000),
            Verdict::PassThrough,
            "kind {kind:#x}"
        );
    }
}

#[test]
fn a_disable_notice_makes_the_brain_blind_until_reenabled_and_pauses_the_cell() {
    // The notice counts as a pause (below), so the cell is touched; `keyboard_blind` is the slice loop's
    // business, not the callback's.
    let (mut b, cell, rx, _tx) = brain_with(8);
    assert!(!b.is_blind());
    b.on_event(&RawTapEvent::new(DISABLED_BY_TIMEOUT), 10);
    assert!(b.is_blind());
    assert!(
        !cell.keyboard_blind(),
        "keyboard_blind is published by the slice loop, not by the callback"
    );
    assert!(
        cell.paused(),
        "input may have been lost while the tap was off"
    );
    assert_eq!(drain(&rx), vec![Signal::Pause]);
    b.reenabled();
    assert!(!b.is_blind());
}

// ---- an OS tap-disable notice counts as a pause -----------------------------------------------
// Events were lost between the disable and the re-enable, so a re-enable that succeeds must not
// restore trust at once: the user may have been typing or reaching for Esc in that gap.

#[test]
fn a_disable_notice_counts_as_a_pause_even_when_the_re_enable_succeeds() {
    for kind in [DISABLED_BY_TIMEOUT, DISABLED_BY_USER_INPUT] {
        let (mut b, cell, rx, _tx) = brain_with(8);
        assert_eq!(
            b.on_event(&RawTapEvent::new(kind), 1_000),
            Verdict::PassThrough
        );
        assert!(cell.paused(), "{kind:#x}");
        assert!(!cell.killed());
        assert!(!cell.may_act());
        assert_eq!(cell.since_ms(), 1_000, "the pause dates from the notice");
        assert_eq!(drain(&rx), vec![Signal::Pause], "{kind:#x}");
        b.reenabled();
        assert!(!b.is_blind());
        assert!(
            cell.paused(),
            "a successful re-enable does not undo the pause"
        );
        // The usual idle rule lifts it, counted from the notice.
        b.tick(1_000 + 1_499);
        assert!(cell.paused() && drain(&rx).is_empty());
        b.tick(1_000 + 1_500);
        assert!(!cell.paused(), "{kind:#x}");
        assert_eq!(drain(&rx), vec![Signal::Resume]);
    }
}

#[test]
fn a_second_notice_restarts_the_idle_timer_without_a_second_pause() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    b.on_event(&RawTapEvent::new(DISABLED_BY_TIMEOUT), 1_000);
    b.on_event(&RawTapEvent::new(DISABLED_BY_USER_INPUT), 2_000);
    assert_eq!(
        drain(&rx),
        vec![Signal::Pause],
        "one transition, one signal"
    );
    b.tick(2_000 + 1_499);
    assert!(cell.paused(), "the idle time runs from the LAST notice");
    b.tick(2_000 + 1_500);
    assert!(!cell.paused());
    assert_eq!(drain(&rx), vec![Signal::Resume]);
}

#[test]
fn a_notice_after_a_kill_leaves_the_kill_alone() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    b.on_event(&esc_down(), 100);
    b.on_event(&esc_down(), 200);
    assert!(cell.killed());
    b.on_event(&RawTapEvent::new(DISABLED_BY_TIMEOUT), 300);
    b.reenabled();
    b.tick(10_000);
    assert!(
        cell.killed(),
        "a kill stays absorbing until the runtime resets it"
    );
    assert_eq!(
        drain(&rx),
        vec![Signal::Pause, Signal::Kill],
        "no further transitions"
    );
}

#[test]
fn a_notice_with_a_full_channel_still_pauses_the_cell() {
    let (mut b, cell, rx, tx) = brain_with(1);
    tx.try_send(Signal::Resume).unwrap(); // the consumer is behind: the channel is full
    b.on_event(&RawTapEvent::new(DISABLED_BY_TIMEOUT), 5);
    assert!(cell.paused(), "the cell is authoritative");
    assert_eq!(b.signals_dropped(), 1);
    assert_eq!(drain(&rx), vec![Signal::Resume]);
}

#[test]
fn events_after_a_notice_keep_working() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    b.on_event(&RawTapEvent::new(DISABLED_BY_TIMEOUT), 100);
    b.reenabled();
    // Esc, Esc right after the re-enable still kills (the pause is not a blindfold).
    b.on_event(&esc_down(), 200);
    b.on_event(&esc_down(), 300);
    assert!(cell.killed());
    assert_eq!(drain(&rx), vec![Signal::Pause, Signal::Kill]);
}

#[test]
fn a_closed_signal_channel_does_not_panic_and_the_cell_is_still_updated() {
    let (mut b, cell, rx, tx) = brain_with(8);
    drop(rx);
    drop(tx);
    b.on_event(&letter_down(), 1);
    b.on_event(&esc_down(), 2);
    b.on_event(&esc_down(), 3);
    assert!(cell.killed());
    assert_eq!(
        b.signals_dropped(),
        2,
        "Pause and Kill could not be delivered"
    );
}

#[derive(Clone, Debug)]
enum Op {
    Ev(RawTapEvent, u64),
    Tick(u64),
}

fn brain_event() -> impl Strategy<Value = RawTapEvent> {
    (
        prop_oneof![
            Just(KEY_DOWN),
            Just(KEY_DOWN),
            Just(KEY_UP),
            Just(MOUSE_MOVED),
            Just(LEFT_DOWN),
            Just(SCROLL),
            Just(FLAGS_CHANGED),
            Just(DISABLED_BY_TIMEOUT),
        ],
        prop_oneof![
            Just(ESC_KEYCODE as i64),
            Just(ESC_KEYCODE as i64),
            Just(0i64),
            Just(36i64)
        ],
        any::<bool>(),
        prop_oneof![Just(0i64), Just(0i64), Just(ATLAS_EVENT_TAG)],
        prop_oneof![Just(0i64), Just(0i64), Just(OWN as i64)],
        -20.0f64..20.0,
        -20.0f64..20.0,
    )
        .prop_map(
            |(kind, keycode, autorepeat, user_data, source_pid, dx, dy)| RawTapEvent {
                kind,
                keycode,
                autorepeat,
                user_data,
                source_pid,
                dx,
                dy,
            },
        )
}

fn any_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (brain_event(), 0u64..800).prop_map(|(e, g)| Op::Ev(e, g)),
        1 => (0u64..2_000).prop_map(Op::Tick),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// The brain is exactly `TapCore` -> `Takeover` with the event timestamps as the clock, plus the
    /// publication: same signals in the same order, same paused/killed state after every step.
    #[test]
    fn the_brain_equals_tap_core_then_takeover_on_event_time(ops in proptest::collection::vec(any_op(), 0..80)) {
        let (mut b, cell, rx, _tx) = brain_with(256);
        let (mut c, mut t) = (core(), Takeover::default());
        let mut now = 0u64;
        for op in ops {
            let expected = match op {
                Op::Ev(e, gap) => {
                    now += gap;
                    prop_assert_eq!(b.on_event(&e, now), Verdict::PassThrough);
                    if is_disable_notice(e.kind) {
                        // `feed` answers `Reenable` and no input here, but a disable notice counts
                        // as user input that may have been lost: a pause, with the idle timer
                        // restarted, exactly what an untagged click does to the machine.
                        c.handle(&e);
                        t.on_input(UserInput::Click { tagged: false }, now)
                    } else {
                        feed(&mut c, &mut t, e, now)
                    }
                }
                Op::Tick(gap) => {
                    now += gap;
                    b.tick(now);
                    t.tick(now)
                }
            };
            prop_assert_eq!(drain(&rx), expected.into_iter().collect::<Vec<_>>());
            prop_assert_eq!(!cell.paused() && !cell.killed(), t.may_act());
        }
        prop_assert_eq!(b.signals_dropped(), 0);
    }
}

// ---- the blind keyboard ------------------------------------------------------------------

#[test]
fn blind_state_combines_the_two_reasons() {
    assert_eq!(blind_state(false, false), BlindState::Sighted);
    assert_eq!(blind_state(true, false), BlindState::TapDisabled);
    assert_eq!(blind_state(false, true), BlindState::SecureInput);
    assert_eq!(blind_state(true, true), BlindState::Both);
}

#[test]
fn every_blind_state_but_sighted_makes_the_keyboard_blind() {
    assert!(!BlindState::Sighted.keyboard_blind());
    for s in [
        BlindState::TapDisabled,
        BlindState::SecureInput,
        BlindState::Both,
    ] {
        assert!(s.keyboard_blind(), "{s:?}");
    }
}

#[test]
fn the_secure_input_reason_is_the_runtimes_ui_text_exactly() {
    assert_eq!(
        BlindState::SecureInput.reason(),
        Some(KEYBOARD_BLIND_REASON)
    );
    // Literal on purpose: this is what the windows show the user.
    assert_eq!(
        BlindState::SecureInput.reason(),
        Some("kill switch unavailable: secure input active")
    );
}

#[test]
fn the_other_blind_states_have_their_own_non_empty_reasons() {
    assert_eq!(BlindState::Sighted.reason(), None);
    let disabled = BlindState::TapDisabled
        .reason()
        .expect("a disabled tap is explained");
    assert!(!disabled.is_empty());
    assert_ne!(Some(disabled), BlindState::SecureInput.reason());
    let both = BlindState::Both.reason().expect("both is explained");
    assert!(
        both.contains("secure input"),
        "the actionable one wins: {both}"
    );
}

#[test]
fn publish_blind_sets_and_clears_the_cell_flag_and_returns_the_state() {
    let cell = TakeoverCell::default();
    assert_eq!(publish_blind(&cell, false, true), BlindState::SecureInput);
    assert!(cell.keyboard_blind());
    assert!(!cell.may_act(), "blind is a pause for every purpose");
    assert_eq!(publish_blind(&cell, true, false), BlindState::TapDisabled);
    assert!(cell.keyboard_blind(), "a disabled tap is blind too");
    assert_eq!(publish_blind(&cell, false, false), BlindState::Sighted);
    assert!(!cell.keyboard_blind());
    assert!(cell.may_act());
}

#[test]
fn publish_blind_never_touches_pause_kill_or_since() {
    let cell = TakeoverCell::default();
    cell.publish(true, true, 77);
    publish_blind(&cell, false, true);
    publish_blind(&cell, false, false);
    assert!(cell.paused() && cell.killed());
    assert_eq!(cell.since_ms(), 77);
}

// ---- drop counters and [atlas-tap] log lines -------------------------------------------

#[test]
fn signals_dropped_counts_exactly_the_failed_sends() {
    let (mut b, _cell, rx, _tx) = brain_with(1);
    assert_eq!(b.signals_dropped(), 0);
    b.on_event(&letter_down(), 0); // Pause fits
    assert_eq!(b.signals_dropped(), 0);
    b.tick(1_500); // Resume does not
    assert_eq!(b.signals_dropped(), 1);
    assert_eq!(drain(&rx), vec![Signal::Pause]);
    b.on_event(&letter_down(), 2_000); // fits again after the drain
    assert_eq!(b.signals_dropped(), 1);
    b.on_event(&letter_down(), 2_100); // not a transition: nothing to send, nothing dropped
    assert_eq!(b.signals_dropped(), 1);
}

fn status(dropped: u64, blind: BlindState) -> TapStatus {
    TapStatus {
        signals_dropped: dropped,
        blind,
    }
}

#[test]
fn the_log_prefix_is_the_convention() {
    assert_eq!(LOG_PREFIX, "[atlas-tap]");
}

#[test]
fn an_unchanged_status_logs_nothing() {
    let mut l = TapLogger::new();
    assert!(l.poll(status(0, BlindState::Sighted)).is_empty());
    assert!(l.poll(status(0, BlindState::Sighted)).is_empty());
    assert!(l.poll(status(5, BlindState::SecureInput)).len() == 2);
    assert!(
        l.poll(status(5, BlindState::SecureInput)).is_empty(),
        "same again: silence"
    );
}

#[test]
fn a_rise_of_the_drop_counter_logs_one_line_with_the_new_drops() {
    let mut l = TapLogger::new();
    let lines = l.poll(status(37, BlindState::Sighted));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with(LOG_PREFIX), "{}", lines[0]);
    assert!(lines[0].contains("37"), "{}", lines[0]);
    assert!(lines[0].contains("dropped"), "{}", lines[0]);
    // Only the delta is news the second time.
    let lines = l.poll(status(40, BlindState::Sighted));
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].contains('3') && !lines[0].contains("37"),
        "{}",
        lines[0]
    );
}

#[test]
fn blind_transitions_log_one_line_each_way() {
    let mut l = TapLogger::new();
    let enter = l.poll(status(0, BlindState::SecureInput));
    assert_eq!(enter.len(), 1, "{enter:?}");
    assert!(enter[0].starts_with(LOG_PREFIX));
    assert!(enter[0].contains(KEYBOARD_BLIND_REASON), "{}", enter[0]);

    let disabled = l.poll(status(0, BlindState::TapDisabled));
    assert_eq!(disabled.len(), 1);
    assert!(
        disabled[0].contains(BlindState::TapDisabled.reason().unwrap()),
        "{}",
        disabled[0]
    );

    let leave = l.poll(status(0, BlindState::Sighted));
    assert_eq!(leave.len(), 1);
    assert!(leave[0].starts_with(LOG_PREFIX));
    assert!(leave[0].contains("sighted"), "{}", leave[0]);
}

#[test]
fn drops_and_a_blind_change_in_one_poll_are_two_lines_drops_first() {
    let mut l = TapLogger::new();
    let lines = l.poll(status(9, BlindState::SecureInput));
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines.iter().all(|s| s.starts_with(LOG_PREFIX)));
    assert!(
        lines[0].contains("dropped") && lines[0].contains('9'),
        "{}",
        lines[0]
    );
    assert!(lines[1].contains(KEYBOARD_BLIND_REASON), "{}", lines[1]);
}

// ---- the scroll wheel is user input ------------------------------------------------------

#[test]
fn an_untagged_scroll_wheel_event_is_forwarded() {
    assert!(matches!(
        core().handle(&RawTapEvent::new(SCROLL)),
        TapAction::Forward(_)
    ));
}

#[test]
fn a_tagged_scroll_is_never_forwarded_as_the_users() {
    match core().handle(&tagged(RawTapEvent::new(SCROLL))) {
        TapAction::Ignore => {}
        TapAction::Forward(UserInput::Click { tagged: true })
        | TapAction::Forward(UserInput::Key { tagged: true, .. })
        | TapAction::Forward(UserInput::MouseMove { tagged: true, .. }) => {}
        other => panic!("a tagged scroll must not look like the user: {other:?}"),
    }
}

#[test]
fn a_scroll_from_atlas_own_pid_is_ignored_tagged_or_not() {
    let own = from_pid(RawTapEvent::new(SCROLL), OWN as i64);
    assert_eq!(core().handle(&own), TapAction::Ignore);
    assert_eq!(core().handle(&tagged(own)), TapAction::Ignore);
}

#[test]
fn the_event_mask_asks_the_os_for_scroll_wheel_events() {
    assert_ne!(
        TAP_EVENT_MASK & (1 << SCROLL),
        0,
        "bit 22 (ScrollWheel) is missing"
    );
}

#[test]
fn every_kind_the_core_can_forward_is_in_the_event_mask() {
    // A kind handled but never delivered is a silent hole (how scroll was missed).
    for kind in 0..=40u32 {
        if matches!(core().handle(&key_ev(kind, 36)), TapAction::Forward(_)) {
            assert_ne!(
                TAP_EVENT_MASK & (1u64 << kind),
                0,
                "kind {kind} is forwarded but not in TAP_EVENT_MASK"
            );
        }
    }
}

#[test]
fn an_untagged_scroll_pauses_through_the_brain_and_a_tagged_one_does_not() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    b.on_event(&tagged(RawTapEvent::new(SCROLL)), 100);
    b.on_event(&tagged(RawTapEvent::new(SCROLL)), 110);
    assert!(
        cell.may_act() && drain(&rx).is_empty(),
        "the actuator's own scroll is not the user"
    );
    assert_eq!(
        b.on_event(&RawTapEvent::new(SCROLL), 500),
        Verdict::PassThrough
    );
    assert!(cell.paused());
    assert_eq!(cell.since_ms(), 500);
    assert_eq!(drain(&rx), vec![Signal::Pause]);
}

#[test]
fn a_scroll_while_paused_restarts_the_idle_timer() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    b.on_event(&letter_down(), 1_000);
    b.on_event(&RawTapEvent::new(SCROLL), 2_000);
    b.tick(3_499);
    assert!(cell.paused(), "1499 ms after the scroll");
    b.tick(3_500);
    assert!(!cell.paused());
    assert_eq!(drain(&rx), vec![Signal::Pause, Signal::Resume]);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn handle_never_panics_never_swallows_and_tags_exactly_on_the_tag(ev in any_event()) {
        let mut c = core();
        let a = c.handle(&ev);
        prop_assert_eq!(verdict(&a), Verdict::PassThrough);
        let disabled = ev.kind == DISABLED_BY_TIMEOUT || ev.kind == DISABLED_BY_USER_INPUT;
        if disabled {
            prop_assert_eq!(a, TapAction::Reenable);
        } else if ev.source_pid == OWN as i64 {
            prop_assert_eq!(a, TapAction::Ignore);
        }
        match a {
            TapAction::Forward(UserInput::Key { tagged: t, .. })
            | TapAction::Forward(UserInput::Click { tagged: t })
            | TapAction::Forward(UserInput::MouseMove { tagged: t, .. }) => {
                prop_assert_eq!(t, ev.user_data == ATLAS_EVENT_TAG);
            }
            TapAction::Reenable => prop_assert!(disabled),
            TapAction::Ignore => {}
        }
        if let TapAction::Forward(UserInput::Key { code, .. }) = a {
            prop_assert_eq!(i64::from(code), ev.keycode);
        }
    }
}

// ---- the confirm keyboard fallback ------------------------------------------------------------------
// Typing must never answer a confirmation by accident: letters are no answers, and a Return typed after
// other keys, or in another app, must not approve a Send.
//
// The contract. While the runtime publishes a confirm generation
// (`TakeoverCell::confirm_generation() == Some(g)`):
// - Only a plain Return (keycode 36, keypad Enter 76) approves (`Once`) and a plain Esc (53) denies. `y` and
//   `n` are NO answers (they are ordinary typing). `confirm_key_answer(code, ch, flags)` keeps its
//   signature; `ch` is ignored.
// - The tap answers only with the FIRST user key-down it sees after generation `g` appeared. Any other user
//   key-down (untagged, not Atlas's own pid) while `g` is up, whatever the key, and an answer key with a
//   modifier, marks `g` "typed over": no key answers `g` any more, and Return / Esc then pass through
//   untouched. Key-ups, the mouse and the scroll wheel do not mark it. Our own events (tagged, own pid) are
//   not "the user" and mark nothing. A key typed BEFORE `g` appeared does not count.
// - A new generation starts afresh (not typed over, nothing answered).
// - Autorepeat key-downs never answer.
// - While `TakeoverCell::own_app_frontmost()` (Atlas is the app in front), no key answers.
// - The answer is posted as `post_confirm_answer(g, answer)` and the key is swallowed (`Verdict::Swallow`).
//   Only a key that answered is swallowed, plus its autorepeats and its key-up. The swallowed keys are a
//   small SET: if a second answer key arrives while the first is still held (after a new generation
//   appeared), the first one's key-up is swallowed too.
// - The takeover machine is fed exactly as before (so the Esc-Esc kill still works with a confirmation up,
//   whoever is frontmost).
//
// API in tap.rs that the tests below rely on (unchanged unless said): `confirm_key_answer(code: u16, ch:
// Option<char>, flags: u64) -> Option<ConfirmAnswer>`: Any of Shift 0x20000, Control 0x40000, Option 0x80000,
// Command 0x100000, Fn 0x800000 in `flags` means "not a plain key": `None`; caps lock 0x10000, the numeric pad
// bit and the device-dependent low bits are ignored. The values below are the literal CGEventFlags on
// purpose. `KeyDetails { flags, ch }` (Default) and `TapBrain::on_key_event(ev, details, ts_ms) -> Verdict`;
// `on_event(ev, ts)` is `on_key_event(ev, KeyDetails::default(), ts)`.

const SHIFT: u64 = 0x2_0000;
const CONTROL: u64 = 0x4_0000;
const OPTION: u64 = 0x8_0000;
const COMMAND: u64 = 0x10_0000;
const FN: u64 = 0x80_0000;
const CAPS: u64 = 0x1_0000;
const RETURN: u16 = 36;
const KEYPAD_ENTER: u16 = 76;

use crate::atlas::confirm::ConfirmAnswer;

// y and n are no answers.
#[test]
fn return_and_keypad_enter_approve_and_esc_denies() {
    assert_eq!(
        confirm_key_answer(RETURN, None, 0),
        Some(ConfirmAnswer::Once)
    );
    assert_eq!(
        confirm_key_answer(RETURN, Some('\r'), 0),
        Some(ConfirmAnswer::Once)
    );
    assert_eq!(
        confirm_key_answer(KEYPAD_ENTER, None, 0),
        Some(ConfirmAnswer::Once)
    );
    assert_eq!(
        confirm_key_answer(ESC_KEYCODE, None, 0),
        Some(ConfirmAnswer::Deny)
    );
}

// The character decides nothing: y and n are never an answer, by keycode or by character.
#[test]
fn y_and_n_are_never_an_answer_by_character_or_by_keycode() {
    for (code, ch) in [
        (16, Some('y')),
        (6, Some('y')),
        (16, Some('Y')),
        (45, Some('n')),
        (45, Some('N')),
        (16, None),
        (45, None),
        (16, Some('z')),
    ] {
        for flags in [0, CAPS] {
            assert_eq!(
                confirm_key_answer(code, ch, flags),
                None,
                "{code} {ch:?} {flags:#x}"
            );
        }
    }
    // Device-dependent low bits and the numeric-pad bit are not modifiers.
    assert_eq!(
        confirm_key_answer(RETURN, None, 0x21 | 0x20_0000),
        Some(ConfirmAnswer::Once)
    );
    assert_eq!(
        confirm_key_answer(RETURN, None, CAPS),
        Some(ConfirmAnswer::Once)
    );
}

#[test]
fn any_modifier_makes_it_not_an_answer() {
    for (name, flag) in [
        ("shift", SHIFT),
        ("control", CONTROL),
        ("option", OPTION),
        ("command", COMMAND),
        ("fn", FN),
    ] {
        for (code, ch) in [
            (RETURN, None),
            (KEYPAD_ENTER, None),
            (ESC_KEYCODE, None),
            (16, Some('y')),
            (45, Some('n')),
        ] {
            assert_eq!(
                confirm_key_answer(code, ch, flag),
                None,
                "{name} + key {code} {ch:?}"
            );
        }
    }
    // Several at once.
    assert_eq!(confirm_key_answer(RETURN, None, COMMAND | SHIFT), None);
}

#[test]
fn every_other_key_is_no_answer() {
    for (code, ch) in [
        (49, Some(' ')),
        (48, Some('\t')),
        (7, Some('x')),
        (18, Some('1')),
        (51, None),
        (123, None),
        (0, Some('a')),
        (16, Some('é')),
        (45, Some('m')),
        (0, None),
        (u16::MAX, None),
    ] {
        assert_eq!(confirm_key_answer(code, ch, 0), None, "{code} {ch:?}");
    }
}

/// A brain whose runtime has published confirm generation 1.
fn pending_brain() -> (
    TapBrain,
    Arc<TakeoverCell>,
    Receiver<Signal>,
    SyncSender<Signal>,
) {
    let (b, cell, rx, tx) = brain_with(8);
    cell.set_confirm_generation(Some(1));
    (b, cell, rx, tx)
}

fn details(ch: char) -> KeyDetails {
    KeyDetails {
        flags: 0,
        ch: Some(ch),
    }
}

#[test]
fn with_a_confirmation_up_return_is_swallowed_and_posts_an_approval() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    let v = b.on_key_event(
        &key_ev(KEY_DOWN, RETURN as i64),
        KeyDetails::default(),
        1_000,
    );
    assert_eq!(v, Verdict::Swallow);
    // The answer carries the generation the runtime published.
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
}

#[test]
fn keypad_enter_approves_and_esc_denies_as_the_first_key() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    assert_eq!(
        b.on_key_event(
            &key_ev(KEY_DOWN, KEYPAD_ENTER as i64),
            KeyDetails::default(),
            1_000
        ),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));

    let (mut b, cell, _rx, _tx) = pending_brain();
    assert_eq!(
        b.on_key_event(&esc_down(), KeyDetails::default(), 3_000),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Deny)));
}

// y and n are typing: they pass through and answer nothing, even as the very first key.
#[test]
fn y_and_n_as_the_first_key_pass_through_and_answer_nothing() {
    for (code, ch) in [(16, 'y'), (45, 'n'), (6, 'Y'), (45, 'N')] {
        let (mut b, cell, _rx, _tx) = pending_brain();
        assert_eq!(
            b.on_key_event(&key_ev(KEY_DOWN, code), details(ch), 1_000),
            Verdict::PassThrough,
            "{ch}"
        );
        assert_eq!(
            b.on_key_event(&key_ev(KEY_UP, code), details(ch), 1_050),
            Verdict::PassThrough,
            "{ch}"
        );
        assert_eq!(cell.take_confirm_answer(), None, "{ch}");
    }
}

#[test]
fn on_event_without_details_is_the_same_as_default_details() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
}

#[test]
fn yes_then_return_typed_into_another_app_answers_nothing_and_swallows_nothing() {
    // "yes" + Enter typed into some app while a confirmation is up: the y is no answer, and the Return
    // comes after other keys, so it is no answer either. (In a text field the same: the y must not
    // approve and leave "es" behind.)
    let (mut b, cell, _rx, _tx) = pending_brain();
    let mut t = 1_000;
    for (code, ch) in [(16i64, 'y'), (14, 'e'), (1, 's')] {
        assert_eq!(
            b.on_key_event(&key_ev(KEY_DOWN, code), details(ch), t),
            Verdict::PassThrough,
            "{ch}"
        );
        assert_eq!(
            b.on_key_event(&key_ev(KEY_UP, code), details(ch), t + 30),
            Verdict::PassThrough,
            "{ch}"
        );
        t += 100;
    }
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), t),
        Verdict::PassThrough
    );
    assert_eq!(
        b.on_event(&key_ev(KEY_UP, RETURN as i64), t + 30),
        Verdict::PassThrough
    );
    assert_eq!(cell.take_confirm_answer(), None);
}

#[test]
fn open_notes_typed_while_a_confirmation_is_up_is_not_a_denial() {
    // The n of "open" and of "Notes" deny nothing, and none of the keys is swallowed.
    let (mut b, cell, _rx, _tx) = pending_brain();
    let mut t = 1_000;
    for (code, ch) in [
        (31i64, 'o'),
        (35, 'p'),
        (14, 'e'),
        (45, 'n'),
        (49, ' '),
        (45, 'N'),
        (31, 'o'),
    ] {
        assert_eq!(
            b.on_key_event(&key_ev(KEY_DOWN, code), details(ch), t),
            Verdict::PassThrough,
            "{ch}"
        );
        b.on_key_event(&key_ev(KEY_UP, code), details(ch), t + 30);
        t += 100;
    }
    assert_eq!(cell.take_confirm_answer(), None);
}

#[test]
fn return_after_any_other_key_passes_through_and_answers_nothing() {
    for (name, code, flags) in [
        ("a letter", 0i64, 0u64),
        ("space", 49, 0),
        ("backspace", 51, 0),
        ("an arrow", 123, 0),
        ("a modified Return", RETURN as i64, COMMAND),
        ("a modified letter", 8, COMMAND),
    ] {
        let (mut b, cell, _rx, _tx) = pending_brain();
        let d = KeyDetails { flags, ch: None };
        b.on_key_event(&key_ev(KEY_DOWN, code), d, 1_000);
        b.on_key_event(&key_ev(KEY_UP, code), d, 1_050);
        assert_eq!(
            b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 2_000),
            Verdict::PassThrough,
            "{name}"
        );
        b.on_event(&key_ev(KEY_UP, RETURN as i64), 2_050);
        assert_eq!(
            b.on_event(&esc_down(), 3_000),
            Verdict::PassThrough,
            "{name}: Esc is typed over too"
        );
        assert_eq!(cell.take_confirm_answer(), None, "{name}");
    }
}

#[test]
fn after_one_answer_no_later_key_answers_the_same_generation() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::Swallow
    );
    assert_eq!(
        b.on_event(&key_ev(KEY_UP, RETURN as i64), 1_050),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
    // The runtime has not moved on yet (generation 1 still published): a second Return is an ordinary key.
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 2_000),
        Verdict::PassThrough
    );
    assert_eq!(
        b.on_event(&key_ev(KEY_UP, RETURN as i64), 2_050),
        Verdict::PassThrough
    );
    assert_eq!(cell.take_confirm_answer(), None, "no second answer");
}

#[test]
fn keys_typed_before_the_confirmation_appeared_do_not_count() {
    let (mut b, cell, _rx, _tx) = brain_with(8);
    b.on_key_event(&key_ev(KEY_DOWN, 0), details('a'), 500);
    b.on_key_event(&key_ev(KEY_UP, 0), details('a'), 530);
    b.on_key_event(&key_ev(KEY_DOWN, 49), details(' '), 700);
    b.on_key_event(&key_ev(KEY_UP, 49), details(' '), 730);
    cell.set_confirm_generation(Some(1));
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::Swallow,
        "the first key AFTER the confirmation appeared answers"
    );
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
}

#[test]
fn a_new_generation_starts_afresh() {
    // Answered once, then the runtime shows the next confirmation: its first key answers it.
    let (mut b, cell, _rx, _tx) = pending_brain();
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::Swallow
    );
    b.on_event(&key_ev(KEY_UP, RETURN as i64), 1_050);
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
    cell.set_confirm_generation(Some(2));
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 2_000),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((2, ConfirmAnswer::Once)));
    b.on_event(&key_ev(KEY_UP, RETURN as i64), 2_050);

    // Typed over generation 1, then generation 2 appears: the tap is not still "typed over".
    let (mut b, cell, _rx, _tx) = pending_brain();
    b.on_key_event(&key_ev(KEY_DOWN, 0), details('a'), 1_000);
    b.on_key_event(&key_ev(KEY_UP, 0), details('a'), 1_030);
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_500),
        Verdict::PassThrough
    );
    b.on_event(&key_ev(KEY_UP, RETURN as i64), 1_530);
    cell.set_confirm_generation(Some(2));
    assert_eq!(
        b.on_event(&esc_down(), 2_000),
        Verdict::Swallow,
        "a key meant for generation 2"
    );
    assert_eq!(cell.take_confirm_answer(), Some((2, ConfirmAnswer::Deny)));
}

#[test]
fn an_autorepeat_never_answers() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    let repeat = RawTapEvent {
        autorepeat: true,
        ..key_ev(KEY_DOWN, RETURN as i64)
    };
    // A Return held down since before the confirmation appeared: its repeats are the app's.
    assert_eq!(b.on_event(&repeat, 1_000), Verdict::PassThrough);
    assert_eq!(b.on_event(&repeat, 1_030), Verdict::PassThrough);
    assert_eq!(cell.take_confirm_answer(), None);
}

#[test]
fn while_atlas_is_the_frontmost_app_no_key_answers() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    cell.set_own_app_frontmost(true);
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::PassThrough
    );
    b.on_event(&key_ev(KEY_UP, RETURN as i64), 1_050);
    assert_eq!(
        b.on_event(&esc_down(), 2_000),
        Verdict::PassThrough,
        "Esc too: the user is typing in Atlas's own window"
    );
    assert_eq!(cell.take_confirm_answer(), None);
    // ... and a fresh generation seen while Atlas is in front is not answered either.
    cell.set_confirm_generation(Some(2));
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 3_000),
        Verdict::PassThrough
    );
    assert_eq!(cell.take_confirm_answer(), None);
}

#[test]
fn esc_esc_still_kills_while_atlas_is_frontmost() {
    let (mut b, cell, rx, _tx) = pending_brain();
    cell.set_own_app_frontmost(true);
    b.on_event(&esc_down(), 1_000);
    b.on_event(&key_ev(KEY_UP, ESC_KEYCODE as i64), 1_050);
    b.on_event(&esc_down(), 1_300);
    assert!(cell.killed());
    assert!(drain(&rx).contains(&Signal::Kill));
    assert_eq!(cell.take_confirm_answer(), None);
}

#[test]
fn a_second_answer_key_while_the_first_is_still_held_leaves_both_releases_swallowed() {
    // Return answers generation 1 and is still held; generation 2 appears; Esc is its first key.
    let (mut b, cell, _rx, _tx) = pending_brain();
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
    cell.set_confirm_generation(Some(2));
    assert_eq!(b.on_event(&esc_down(), 1_200), Verdict::Swallow);
    assert_eq!(cell.take_confirm_answer(), Some((2, ConfirmAnswer::Deny)));
    // Neither release reaches the app, in either order.
    assert_eq!(
        b.on_event(&key_ev(KEY_UP, RETURN as i64), 1_300),
        Verdict::Swallow,
        "the first key's release is not forgotten"
    );
    assert_eq!(
        b.on_event(&key_ev(KEY_UP, ESC_KEYCODE as i64), 1_350),
        Verdict::Swallow
    );
    // Both are released now: the keys are the app's again.
    cell.set_confirm_generation(None);
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 3_000),
        Verdict::PassThrough
    );
    assert_eq!(
        b.on_event(&key_ev(KEY_UP, RETURN as i64), 3_050),
        Verdict::PassThrough
    );
}

#[test]
fn with_no_confirmation_up_every_key_passes_and_posts_nothing() {
    let (mut b, cell, _rx, _tx) = brain_with(8);
    assert_eq!(cell.confirm_generation(), None);
    let mut t = 1_000;
    for (code, ch) in [(RETURN as i64, None), (16, Some('y')), (45, Some('n'))] {
        let d = KeyDetails { flags: 0, ch };
        assert_eq!(
            b.on_key_event(&key_ev(KEY_DOWN, code), d, t),
            Verdict::PassThrough
        );
        b.on_key_event(&key_ev(KEY_UP, code), d, t + 30);
        t += 1_000;
    }
    assert_eq!(
        b.on_key_event(&esc_down(), KeyDetails::default(), t),
        Verdict::PassThrough
    );
    assert_eq!(cell.take_confirm_answer(), None);
}

#[test]
fn a_modified_key_passes_even_with_a_confirmation_up() {
    for flag in [SHIFT, CONTROL, OPTION, COMMAND, FN] {
        let (mut b, cell, _rx, _tx) = pending_brain();
        let d = KeyDetails {
            flags: flag,
            ch: Some('y'),
        };
        assert_eq!(
            b.on_key_event(&key_ev(KEY_DOWN, RETURN as i64), d, 1_000),
            Verdict::PassThrough,
            "flags {flag:#x}"
        );
        assert_eq!(
            b.on_key_event(&key_ev(KEY_DOWN, 16), d, 2_000),
            Verdict::PassThrough
        );
        assert_eq!(cell.take_confirm_answer(), None, "flags {flag:#x}");
        // A modified Return is a key the user typed, so a plain Return after it no longer answers.
        assert_eq!(
            b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 3_000),
            Verdict::PassThrough,
            "flags {flag:#x}: typed over"
        );
        assert_eq!(cell.take_confirm_answer(), None, "flags {flag:#x}");
    }
}

#[test]
fn other_keys_and_the_mouse_pass_with_a_confirmation_up() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    assert_eq!(
        b.on_key_event(&key_ev(KEY_DOWN, 49), details(' '), 1_000),
        Verdict::PassThrough
    );
    assert_eq!(
        b.on_key_event(&key_ev(KEY_DOWN, 7), details('x'), 1_100),
        Verdict::PassThrough
    );
    assert_eq!(
        b.on_event(&RawTapEvent::new(LEFT_DOWN), 1_200),
        Verdict::PassThrough
    );
    assert_eq!(
        b.on_event(&mouse_ev(MOUSE_MOVED, 80.0, 0.0), 1_300),
        Verdict::PassThrough
    );
    assert_eq!(
        b.on_event(&RawTapEvent::new(SCROLL), 1_400),
        Verdict::PassThrough
    );
    assert_eq!(cell.take_confirm_answer(), None);
}

#[test]
fn our_own_events_are_never_an_answer() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    // Tagged (the actuator's own) and from Atlas's own pid: both are "not the user".
    assert_eq!(
        b.on_key_event(
            &tagged(key_ev(KEY_DOWN, RETURN as i64)),
            KeyDetails::default(),
            1_000
        ),
        Verdict::PassThrough
    );
    assert_eq!(
        b.on_key_event(
            &from_pid(key_ev(KEY_DOWN, RETURN as i64), OWN as i64),
            KeyDetails::default(),
            2_000
        ),
        Verdict::PassThrough
    );
    assert_eq!(cell.take_confirm_answer(), None);
    // Our own events are not the user typing, so they do not type the confirmation over: the user's
    // own first key afterwards still answers.
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 3_000),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
}

#[test]
fn the_key_up_and_the_autorepeat_of_a_swallowed_key_are_swallowed_too() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::Swallow
    );
    // The runtime has taken the answer and the confirmation is gone before the key is released.
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
    cell.set_confirm_generation(None);
    let repeat = RawTapEvent {
        autorepeat: true,
        ..key_ev(KEY_DOWN, RETURN as i64)
    };
    assert_eq!(b.on_event(&repeat, 1_500), Verdict::Swallow);
    assert_eq!(b.on_event(&repeat, 1_530), Verdict::Swallow);
    assert_eq!(
        cell.take_confirm_answer(),
        None,
        "with the confirmation gone a repeat answers nothing"
    );
    assert_eq!(
        b.on_event(&key_ev(KEY_UP, RETURN as i64), 1_600),
        Verdict::Swallow
    );
    // Released: the next Return is an ordinary key again.
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 3_000),
        Verdict::PassThrough
    );
    assert_eq!(
        b.on_event(&key_ev(KEY_UP, RETURN as i64), 3_050),
        Verdict::PassThrough
    );
}

#[test]
fn the_key_up_of_a_key_that_was_not_swallowed_passes() {
    let (mut b, _cell, _rx, _tx) = pending_brain();
    assert_eq!(
        b.on_key_event(&key_ev(KEY_DOWN, 7), details('x'), 1_000),
        Verdict::PassThrough
    );
    assert_eq!(
        b.on_key_event(&key_ev(KEY_UP, 7), details('x'), 1_050),
        Verdict::PassThrough
    );
    // Return was pressed BEFORE the confirmation came up: its release is the app's.
    let (mut b, cell, _rx, _tx) = brain_with(8);
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::PassThrough
    );
    cell.set_confirm_generation(Some(1));
    assert_eq!(
        b.on_event(&key_ev(KEY_UP, RETURN as i64), 1_050),
        Verdict::PassThrough
    );
    assert_eq!(cell.take_confirm_answer(), None, "a release is no answer");
}

#[test]
fn esc_esc_still_kills_with_a_confirmation_up() {
    let (mut b, cell, rx, _tx) = pending_brain();
    assert_eq!(
        b.on_event(&esc_down(), 1_000),
        Verdict::Swallow,
        "the first Esc answers no"
    );
    b.on_event(&key_ev(KEY_UP, ESC_KEYCODE as i64), 1_050);
    // The second Esc is a later key of the same generation, so it is not an answer and not
    // swallowed; the takeover machine still sees it and kills.
    assert_eq!(b.on_event(&esc_down(), 1_300), Verdict::PassThrough);
    assert!(
        cell.killed(),
        "the second Esc within 600 ms is the kill switch"
    );
    assert!(drain(&rx).contains(&Signal::Kill));
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Deny)));
}

// ---- an OS tap-disable notice is a pause, not a user's takeover -------------------------------------------
// The notice is fed to the takeover machine as an untagged click, so it pauses. The runtime must be able
// to tell that pause from the user's own hands (it says "I stopped because you took over" for those), so the
// brain publishes `cell.set_pause_from_notice(true)` BEFORE it publishes the pause the notice caused, and
// `false` as soon as a real user input counts, and whenever the pause ends.

#[test]
fn a_disable_notice_pauses_and_marks_the_pause_as_the_systems_not_the_users() {
    for kind in [DISABLED_BY_TIMEOUT, DISABLED_BY_USER_INPUT] {
        let (mut b, cell, rx, _tx) = brain_with(8);
        b.on_event(&RawTapEvent::new(kind), 1_000);
        assert!(cell.paused(), "{kind:#x}: still a pause");
        assert!(cell.pause_from_notice(), "{kind:#x}");
        assert_eq!(drain(&rx), vec![Signal::Pause], "{kind:#x}");
    }
}

#[test]
fn a_real_user_input_makes_the_pause_the_users() {
    // The user acts first; the notice after it does not turn their pause into the system's.
    let (mut b, cell, _rx, _tx) = brain_with(8);
    b.on_event(&letter_down(), 1_000);
    assert!(cell.paused() && !cell.pause_from_notice());
    b.on_event(&RawTapEvent::new(DISABLED_BY_TIMEOUT), 1_100);
    assert!(cell.paused());
    assert!(!cell.pause_from_notice(), "it was already the user's pause");

    // The notice first; the user's key after it takes the pause over.
    let (mut b, cell, _rx, _tx) = brain_with(8);
    b.on_event(&RawTapEvent::new(DISABLED_BY_TIMEOUT), 1_000);
    assert!(cell.pause_from_notice());
    b.on_event(&letter_down(), 1_100);
    assert!(cell.paused());
    assert!(!cell.pause_from_notice(), "the user's hands count now");
}

#[test]
fn the_notice_mark_does_not_outlive_the_pause() {
    let (mut b, cell, rx, _tx) = brain_with(8);
    b.on_event(&RawTapEvent::new(DISABLED_BY_TIMEOUT), 1_000);
    assert!(cell.pause_from_notice());
    b.tick(1_000 + 1_600);
    assert!(!cell.paused());
    assert_eq!(drain(&rx), vec![Signal::Pause, Signal::Resume]);
    assert!(!cell.pause_from_notice(), "the pause is over");
    // A later pause by the user is the user's.
    b.on_event(&letter_down(), 10_000);
    assert!(cell.paused() && !cell.pause_from_notice());
}

// ---- a mouse click types the confirmation over ---------------------------------------------------------
// "Click into Terminal, press Return" must never approve: an untagged, non-own-pid mouse-DOWN (left, right
// or other button) while a generation is pending marks that generation typed-over, exactly like a non-answer
// key-down. Mouse-ups, mouse moves, drags and the scroll wheel do NOT mark it. The tap may not have seen the
// generation yet when the click arrives (it only looks at the cell on events), so the click must count for
// the generation that is published at that moment.

#[test]
fn a_mouse_down_types_the_confirmation_over() {
    for (name, kind) in [
        ("left", LEFT_DOWN),
        ("right", RIGHT_DOWN),
        ("other", OTHER_DOWN),
    ] {
        let (mut b, cell, _rx, _tx) = pending_brain();
        assert_eq!(
            b.on_event(&RawTapEvent::new(kind), 1_000),
            Verdict::PassThrough,
            "{name}: the click itself is the app's"
        );
        assert_eq!(
            b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 2_000),
            Verdict::PassThrough,
            "{name}: Return after a click answers nothing"
        );
        b.on_event(&key_ev(KEY_UP, RETURN as i64), 2_050);
        assert_eq!(
            b.on_event(&esc_down(), 3_000),
            Verdict::PassThrough,
            "{name}: nor does Esc"
        );
        assert_eq!(cell.take_confirm_answer(), None, "{name}");
    }
}

#[test]
fn a_click_counts_even_when_the_tap_saw_the_generation_before_it() {
    // A benign event (the wheel) lets the tap see generation 1 first; the click comes after.
    let (mut b, cell, _rx, _tx) = pending_brain();
    b.on_event(&RawTapEvent::new(SCROLL), 500);
    b.on_event(&RawTapEvent::new(LEFT_DOWN), 1_000);
    b.on_event(&RawTapEvent::new(LEFT_UP), 1_050);
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 2_000),
        Verdict::PassThrough
    );
    assert_eq!(cell.take_confirm_answer(), None);
}

#[test]
fn scroll_mouse_move_and_releases_do_not_type_the_confirmation_over() {
    for (name, ev) in [
        ("scroll", RawTapEvent::new(SCROLL)),
        ("mouse move", mouse_ev(MOUSE_MOVED, 1.0, 0.0)),
        ("left up", RawTapEvent::new(LEFT_UP)),
        ("right up", RawTapEvent::new(RIGHT_UP)),
        ("other up", RawTapEvent::new(OTHER_UP)),
    ] {
        let (mut b, cell, _rx, _tx) = pending_brain();
        assert_eq!(b.on_event(&ev, 1_000), Verdict::PassThrough, "{name}");
        assert_eq!(
            b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 2_000),
            Verdict::Swallow,
            "{name}: still the first key after the confirmation"
        );
        assert_eq!(
            cell.take_confirm_answer(),
            Some((1, ConfirmAnswer::Once)),
            "{name}"
        );
    }
}

#[test]
fn our_own_clicks_are_not_the_user_and_mark_nothing() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    b.on_event(&tagged(RawTapEvent::new(LEFT_DOWN)), 1_000);
    b.on_event(&from_pid(RawTapEvent::new(LEFT_DOWN), OWN as i64), 1_100);
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 2_000),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
}

#[test]
fn a_click_before_the_confirmation_appeared_does_not_count_and_a_new_generation_starts_afresh() {
    let (mut b, cell, _rx, _tx) = brain_with(8);
    b.on_event(&RawTapEvent::new(LEFT_DOWN), 500);
    b.on_event(&RawTapEvent::new(LEFT_UP), 550);
    cell.set_confirm_generation(Some(1));
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
    b.on_event(&key_ev(KEY_UP, RETURN as i64), 1_050);

    // Typed over by a click, then the next confirmation appears: its first key answers.
    let (mut b, cell, _rx, _tx) = pending_brain();
    b.on_event(&RawTapEvent::new(LEFT_DOWN), 1_000);
    cell.set_confirm_generation(Some(2));
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 2_000),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((2, ConfirmAnswer::Once)));
}

// ---- the frontmost app changing types the confirmation over ---------------------------------------------
// The mac layer calls `TakeoverCell::note_front_app_changed()` from its NSWorkspace activation
// notifications; that bumps `front_app_epoch()` (starts at 0, strictly increases with every call, is a fact
// about the desktop so `reset()` leaves it alone). The cell remembers the `front_app_epoch()` at the moment a
// confirm generation is published (`set_confirm_generation` with a value different from the one already
// published; publishing the SAME value again, as the runtime does at the end of every step, keeps the
// baseline). The tap treats a generation as typed-over as soon as `front_app_epoch()` differs from that
// baseline ("a different app is in front than when the confirmation appeared"), whether or not it had
// looked at the cell in between.

#[test]
fn a_change_of_the_frontmost_app_after_the_confirmation_appeared_types_it_over() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    cell.note_front_app_changed();
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::PassThrough,
        "the user switched apps: this Return is for another app"
    );
    b.on_event(&key_ev(KEY_UP, RETURN as i64), 1_050);
    assert_eq!(b.on_event(&esc_down(), 2_000), Verdict::PassThrough);
    assert_eq!(cell.take_confirm_answer(), None);
}

#[test]
fn it_counts_whether_or_not_the_tap_had_looked_at_the_generation_before() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    b.on_event(&RawTapEvent::new(SCROLL), 500); // the tap sees generation 1
    cell.note_front_app_changed();
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::PassThrough
    );
    assert_eq!(cell.take_confirm_answer(), None);
}

#[test]
fn the_runtime_republishing_the_same_generation_does_not_forgive_the_change() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    cell.note_front_app_changed();
    // The runtime publishes its generation at the end of every step.
    cell.set_confirm_generation(Some(1));
    cell.set_confirm_generation(Some(1));
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::PassThrough
    );
    assert_eq!(cell.take_confirm_answer(), None);
}

#[test]
fn a_change_before_the_confirmation_appeared_does_not_count() {
    let (mut b, cell, _rx, _tx) = brain_with(8);
    cell.note_front_app_changed();
    cell.note_front_app_changed();
    cell.set_confirm_generation(Some(1));
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
}

#[test]
fn a_new_generation_after_a_change_starts_afresh() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    cell.note_front_app_changed();
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::PassThrough
    );
    b.on_event(&key_ev(KEY_UP, RETURN as i64), 1_050);
    // The runtime cleared the confirmation and a new one appears (the same number is never reused, but
    // clearing in between is what the runtime does).
    cell.set_confirm_generation(None);
    cell.set_confirm_generation(Some(2));
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 2_000),
        Verdict::Swallow
    );
    assert_eq!(cell.take_confirm_answer(), Some((2, ConfirmAnswer::Once)));
}

#[test]
fn a_change_while_the_tap_holds_an_answered_key_does_not_unswallow_its_release() {
    let (mut b, cell, _rx, _tx) = pending_brain();
    assert_eq!(
        b.on_event(&key_ev(KEY_DOWN, RETURN as i64), 1_000),
        Verdict::Swallow
    );
    cell.note_front_app_changed();
    assert_eq!(
        b.on_event(&key_ev(KEY_UP, RETURN as i64), 1_100),
        Verdict::Swallow,
        "the app must not see half a keystroke"
    );
    assert_eq!(cell.take_confirm_answer(), Some((1, ConfirmAnswer::Once)));
}

#[test]
fn the_default_verdict_for_everything_else_is_unchanged() {
    // Without a confirmation up, `verdict` and the brain never swallow; a held Return with the
    // flag never set stays the app's.
    let (mut b, _cell, _rx, _tx) = brain_with(8);
    for kind in [KEY_DOWN, KEY_UP, LEFT_DOWN, MOUSE_MOVED, SCROLL] {
        assert_eq!(
            b.on_event(&key_ev(kind, RETURN as i64), 1_000),
            Verdict::PassThrough,
            "{kind}"
        );
    }
}
