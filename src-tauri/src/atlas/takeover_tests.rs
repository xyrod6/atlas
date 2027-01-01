// Takeover state machine. API and exact rules: described at the top of `takeover.rs`. The clock is a
// parameter; nothing sleeps.

use proptest::prelude::*;

use crate::atlas::model::UserInput;
use crate::atlas::takeover::*;

const ESC: u16 = ESC_KEYCODE;

fn key(code: u16) -> UserInput {
    UserInput::Key {
        code,
        down: true,
        tagged: false,
    }
}
fn key_up(code: u16) -> UserInput {
    UserInput::Key {
        code,
        down: false,
        tagged: false,
    }
}
fn tagged_key(code: u16) -> UserInput {
    UserInput::Key {
        code,
        down: true,
        tagged: true,
    }
}
fn tagged_key_up(code: u16) -> UserInput {
    UserInput::Key {
        code,
        down: false,
        tagged: true,
    }
}
fn mv(dx: f64, dy: f64) -> UserInput {
    UserInput::MouseMove {
        dx,
        dy,
        tagged: false,
    }
}
fn click() -> UserInput {
    UserInput::Click { tagged: false }
}

#[test]
fn esc_keycode_is_the_mac_virtual_keycode() {
    assert_eq!(ESC_KEYCODE, 53);
}

#[test]
fn a_new_takeover_lets_the_agent_act() {
    let t = Takeover::default();
    assert!(t.may_act());
}

#[test]
fn an_untagged_key_or_click_pauses_once() {
    for first in [key(0), click()] {
        let mut t = Takeover::default();
        assert_eq!(t.on_input(first, 1000), Some(Signal::Pause));
        assert!(!t.may_act());
        assert_eq!(
            t.on_input(key(1), 1100),
            None,
            "already paused: no second Pause"
        );
        assert!(!t.may_act());
    }
}

#[test]
fn tagged_input_changes_nothing() {
    let mut t = Takeover::default();
    let before = t.clone();
    for i in [
        tagged_key(0),
        tagged_key(ESC),
        UserInput::Click { tagged: true },
        UserInput::MouseMove {
            dx: 500.0,
            dy: 500.0,
            tagged: true,
        },
    ] {
        assert_eq!(t.on_input(i, 5000), None);
        assert_eq!(t, before, "{i:?}");
    }
    // Also while paused.
    t.on_input(key(0), 6000);
    let paused = t.clone();
    for i in [
        tagged_key(0),
        tagged_key(ESC),
        UserInput::Click { tagged: true },
        UserInput::MouseMove {
            dx: 500.0,
            dy: 500.0,
            tagged: true,
        },
    ] {
        assert_eq!(t.on_input(i, 6500), None);
        assert_eq!(t, paused, "{i:?}");
    }
}

#[test]
fn a_tick_after_1500_ms_idle_resumes_exactly_once() {
    let mut t = Takeover::default();
    assert_eq!(t.on_input(key(0), 1000), Some(Signal::Pause));
    assert_eq!(t.tick(2499), None);
    assert!(!t.may_act());
    assert_eq!(t.tick(2500), Some(Signal::Resume));
    assert!(t.may_act());
    assert_eq!(t.tick(2501), None);
    assert_eq!(t.tick(9999), None);
}

#[test]
fn ticking_an_active_takeover_does_nothing() {
    let mut t = Takeover::default();
    let before = t.clone();
    assert_eq!(t.tick(1_000_000), None);
    assert_eq!(t, before);
}

#[test]
fn more_input_while_paused_restarts_the_idle_timer() {
    let mut t = Takeover::default();
    t.on_input(key(0), 0);
    assert_eq!(t.on_input(key(1), 1000), None);
    assert_eq!(t.tick(1900), None);
    assert_eq!(
        t.on_input(mv(1.0, 0.0), 2000),
        None,
        "even a tiny move keeps the user in charge"
    );
    assert_eq!(t.tick(3000), None);
    assert!(!t.may_act());
    assert_eq!(t.tick(3500), Some(Signal::Resume));
}

#[test]
fn a_clock_that_runs_backwards_neither_resumes_nor_panics() {
    let mut t = Takeover::default();
    t.on_input(key(0), 10_000);
    assert_eq!(t.tick(5_000), None);
    assert!(!t.may_act());
}

#[test]
fn a_net_pointer_move_over_24_pixels_within_300_ms_pauses_and_24_does_not() {
    let mut t = Takeover::default();
    assert_eq!(
        t.on_input(mv(24.0, 0.0), 0),
        None,
        "exactly 24 px is not a takeover"
    );
    assert!(t.may_act());
    assert_eq!(
        t.on_input(mv(0.0, 0.5), 10),
        Some(Signal::Pause),
        "net 24.005 px"
    );
    assert!(!t.may_act());

    let mut t = Takeover::default();
    assert_eq!(
        t.on_input(mv(25.0, 0.0), 0),
        Some(Signal::Pause),
        "one big move"
    );

    let mut t = Takeover::default();
    assert_eq!(t.on_input(mv(-15.0, 0.0), 0), None);
    assert_eq!(
        t.on_input(mv(-15.0, 20.0), 20),
        Some(Signal::Pause),
        "the deltas add as vectors: (-30, 20)"
    );

    // Seven 1 px trackpad drifts and a 20 px nudge are nothing.
    let mut t = Takeover::default();
    for i in 0..7 {
        assert_eq!(t.on_input(mv(1.0, 0.0), i * 20), None);
    }
    assert_eq!(t.on_input(mv(10.0, 0.0), 150), None, "17 px in total");
    assert!(t.may_act());
}

#[test]
fn jitter_that_comes_back_nets_out_to_nothing() {
    let mut t = Takeover::default();
    for i in 0..50u64 {
        let d = if i % 2 == 0 { 15.0 } else { -15.0 };
        assert_eq!(
            t.on_input(mv(d, 0.0), i * 5),
            None,
            "a back-and-forth shake never travels far"
        );
    }
    assert!(t.may_act());
}

#[test]
fn only_moves_inside_the_last_300_ms_add_up() {
    let mut t = Takeover::default();
    assert_eq!(t.on_input(mv(20.0, 0.0), 0), None);
    assert_eq!(
        t.on_input(mv(20.0, 0.0), 301),
        None,
        "the first one left the window: 20 px"
    );
    assert!(t.may_act());

    let mut t = Takeover::default();
    assert_eq!(t.on_input(mv(20.0, 0.0), 0), None);
    assert_eq!(
        t.on_input(mv(20.0, 0.0), 300),
        Some(Signal::Pause),
        "300 ms is inside the window"
    );

    // A sweep of 10 px every 100 ms is 30 px inside 200 ms: it pauses at the third sample.
    let mut t = Takeover::default();
    assert_eq!(t.on_input(mv(10.0, 0.0), 0), None);
    assert_eq!(t.on_input(mv(10.0, 0.0), 100), None);
    assert_eq!(
        t.on_input(mv(10.0, 0.0), 200),
        Some(Signal::Pause),
        "30 px in 200 ms"
    );

    // Slower than 24 px per 300 ms never pauses, however long it goes on (a 300 ms window holds four
    // samples 100 ms apart).
    let mut t = Takeover::default();
    for i in 0..100u64 {
        assert_eq!(
            t.on_input(mv(5.0, 0.0), i * 100),
            None,
            "5 px per 100 ms = at most 20 px per 300 ms"
        );
    }
    assert!(t.may_act());
}

// A double Esc is ordinary in many terminal programs, so it must not kill Atlas while it is idle (the
// next command would need a re-arm). Esc-Esc is a kill switch for a task in flight; with nothing in
// flight there is nothing to kill and the keys belong to the app in front.
#[test]
fn while_idle_nothing_pauses_and_esc_esc_does_not_kill() {
    let mut t = Takeover::default();
    t.set_idle(true);
    assert_eq!(t.on_input(key(0), 0), None);
    assert_eq!(t.on_input(click(), 10), None);
    assert_eq!(t.on_input(mv(500.0, 500.0), 20), None);
    assert!(
        t.may_act(),
        "nothing was in flight, so nothing was taken over"
    );
    assert_eq!(t.tick(5_000), None);

    assert_eq!(t.on_input(key(ESC), 6_000), None);
    assert_eq!(
        t.on_input(key(ESC), 6_300),
        None,
        "an Esc pair while idle is the app's, not a kill"
    );
    assert!(t.may_act(), "still armed: no re-arm needed");
    // However many follow, close together or not.
    for i in 0..5u64 {
        assert_eq!(t.on_input(key(ESC), 6_400 + i * 50), None);
    }
    assert!(t.may_act());
    assert_eq!(t.tick(60_000), None);
}

#[test]
fn while_busy_esc_esc_still_kills() {
    let mut t = Takeover::default();
    t.set_idle(false);
    assert_eq!(t.on_input(key(ESC), 1_000), Some(Signal::Pause));
    assert_eq!(t.on_input(key(ESC), 1_300), Some(Signal::Kill));
    assert!(!t.may_act());
    // Kill is absorbing.
    assert_eq!(t.on_input(key(ESC), 1_400), None);
    assert_eq!(t.tick(100_000), None);
}

// The first Esc of a pair pauses, and the runtime's pause makes it publish idle (nothing
// in flight any more) before the second Esc lands. The pair is judged by the busyness at its FIRST Esc
// (or now): a task that was running when the user began the pair is the task being killed.
#[test]
fn an_esc_pair_kills_when_the_runtime_was_busy_at_the_first_esc_even_if_the_pause_made_it_idle() {
    let mut t = Takeover::default();
    t.set_idle(false);
    assert_eq!(t.on_input(key(ESC), 100), Some(Signal::Pause));
    // The runtime handled the pause: in flight cleared, idle published.
    t.set_idle(true);
    assert_eq!(
        t.on_input(key(ESC), 300),
        Some(Signal::Kill),
        "busy at the first Esc of the pair: the pair kills"
    );
    assert!(!t.may_act());
}

#[test]
fn an_esc_pair_idle_at_both_escs_does_not_kill() {
    let mut t = Takeover::default();
    t.set_idle(true);
    assert_eq!(t.on_input(key(ESC), 100), None);
    t.set_idle(true);
    assert_eq!(t.on_input(key(ESC), 300), None);
    assert!(t.may_act());
}

#[test]
fn an_esc_pair_idle_at_the_first_esc_but_busy_at_the_second_kills() {
    let mut t = Takeover::default();
    t.set_idle(true);
    assert_eq!(t.on_input(key(ESC), 100), None);
    t.set_idle(false);
    assert_eq!(t.on_input(key(ESC), 300), Some(Signal::Kill), "busy now");
    assert!(!t.may_act());
}

#[test]
fn a_busy_first_esc_does_not_arm_a_kill_for_an_esc_outside_the_pair_window() {
    // Busy at the first Esc, idle after the pause, the second Esc far later: an ordinary Esc, no kill.
    let mut t = Takeover::default();
    t.set_idle(false);
    assert_eq!(t.on_input(key(ESC), 100), Some(Signal::Pause));
    t.set_idle(true);
    assert_ne!(t.on_input(key(ESC), 5_000), Some(Signal::Kill));
}

#[test]
fn a_busy_first_esc_does_not_arm_a_kill_through_an_intervening_key() {
    // Busy Esc, another key, idle, Esc within 600 ms of the first Esc: the other key broke the pair.
    let mut t = Takeover::default();
    t.set_idle(false);
    assert_eq!(t.on_input(key(ESC), 100), Some(Signal::Pause));
    assert_eq!(t.on_input(key(0), 200), None);
    t.set_idle(true);
    assert_ne!(t.on_input(key(ESC), 300), Some(Signal::Kill));
}

#[test]
fn an_idle_esc_pair_does_not_arm_a_kill_after_the_runtime_turns_busy() {
    // The two Escs of a terminal CLI, then Atlas gets a command (busy), then ONE more Esc well after:
    // it is a pause (a user stopping a task), not the second half of a pair from before the task.
    let mut t = Takeover::default();
    t.set_idle(true);
    assert_eq!(t.on_input(key(ESC), 0), None);
    assert_eq!(t.on_input(key(ESC), 200), None);
    t.set_idle(false);
    assert_eq!(t.on_input(key(ESC), 5_000), Some(Signal::Pause));
    assert!(!t.may_act());
    // A real pair while busy kills.
    assert_eq!(t.on_input(key(ESC), 5_300), Some(Signal::Kill));
}

#[test]
fn the_busy_esc_pair_window_is_unchanged_by_the_idle_rule() {
    // 600 ms inclusive, measured between the two Escs, with the machine busy throughout.
    let mut t = Takeover::default();
    assert_eq!(t.on_input(key(ESC), 1_000), Some(Signal::Pause));
    assert_eq!(t.on_input(key(ESC), 1_601), None, "601 ms: not a pair");
    assert_eq!(t.on_input(key(ESC), 2_202), None, "601 ms again");
    assert_eq!(t.on_input(key(ESC), 2_803), None, "and again");
    assert_eq!(t.on_input(key(ESC), 3_402), Some(Signal::Kill), "599 ms");
}

#[test]
fn becoming_busy_makes_the_next_input_count_and_idle_again_does_not_lift_a_pause() {
    let mut t = Takeover::default();
    t.set_idle(true);
    assert_eq!(t.on_input(click(), 0), None);
    t.set_idle(false);
    assert_eq!(t.on_input(click(), 10), Some(Signal::Pause));
    // The pause stays until the user has been quiet; going idle does not end it early, and input
    // keeps restarting the timer.
    t.set_idle(true);
    assert_eq!(t.on_input(click(), 500), None);
    assert!(!t.may_act());
    assert_eq!(
        t.tick(1_999),
        None,
        "1500 ms are counted from the click at 500"
    );
    assert_eq!(t.tick(2_000), Some(Signal::Resume));
}

#[test]
fn esc_esc_within_600_ms_kills() {
    let mut t = Takeover::default();
    assert_eq!(t.on_input(key(ESC), 1000), Some(Signal::Pause));
    assert_eq!(
        t.on_input(key(ESC), 1600),
        Some(Signal::Kill),
        "600 ms is inside the window"
    );
    assert!(!t.may_act());
}

#[test]
fn esc_esc_slower_than_600_ms_only_pauses() {
    let mut t = Takeover::default();
    assert_eq!(t.on_input(key(ESC), 1000), Some(Signal::Pause));
    assert_eq!(t.on_input(key(ESC), 1601), None);
    // The pair is measured against the previous Esc, not the first one.
    assert_eq!(t.on_input(key(ESC), 2100), Some(Signal::Kill));
}

#[test]
fn another_key_between_two_escs_breaks_the_pair() {
    let mut t = Takeover::default();
    t.on_input(key(ESC), 0);
    assert_eq!(t.on_input(key(0), 100), None);
    assert_eq!(t.on_input(key(ESC), 200), None);
    assert_eq!(t.on_input(key(ESC), 300), Some(Signal::Kill));
}

#[test]
fn a_tagged_esc_never_counts_towards_the_pair() {
    let mut t = Takeover::default();
    assert_eq!(t.on_input(tagged_key(ESC), 0), None);
    assert_eq!(
        t.on_input(key(ESC), 100),
        Some(Signal::Pause),
        "first real Esc"
    );
    let mut t = Takeover::default();
    t.on_input(key(ESC), 0);
    assert_eq!(t.on_input(tagged_key(ESC), 100), None);
    assert_eq!(
        t.on_input(key(ESC), 200),
        Some(Signal::Kill),
        "0 -> 200 are the two real Escs"
    );
}

#[test]
fn kill_is_absorbing_until_reset() {
    let mut t = Takeover::default();
    t.on_input(key(ESC), 0);
    assert_eq!(t.on_input(key(ESC), 100), Some(Signal::Kill));
    assert_eq!(t.on_input(key(ESC), 150), None, "Kill is reported once");
    assert_eq!(t.on_input(click(), 200), None);
    assert_eq!(t.tick(1_000_000), None, "idle time does not undo a kill");
    assert!(!t.may_act());

    t.reset();
    assert!(t.may_act());
    assert_eq!(t, Takeover::default());
    assert_eq!(
        t.on_input(key(0), 5000),
        Some(Signal::Pause),
        "usable again after reset"
    );
}

#[test]
fn reset_also_clears_a_plain_pause() {
    let mut t = Takeover::default();
    t.on_input(key(0), 0);
    t.reset();
    assert!(t.may_act());
}

// --- key releases and non-finite mouse deltas --------------------------------
//
// Decisions pinned here: a key RELEASE (`down: false`) of an untagged key changes nothing at all:
// no pause, no idle-timer restart, no effect on the Esc pair. Only key-downs count. A mouse move
// with a NaN or infinite delta (either axis) is dropped whole: no signal, state untouched.

#[test]
fn a_key_release_alone_never_pauses() {
    let mut t = Takeover::default();
    let before = t.clone();
    assert_eq!(t.on_input(key_up(0), 1000), None);
    assert_eq!(t.on_input(key_up(ESC), 1100), None);
    assert!(t.may_act());
    assert_eq!(t, before, "a release leaves the state exactly as it was");
}

#[test]
fn a_key_release_does_not_restart_the_idle_timer_of_a_pause() {
    let mut t = Takeover::default();
    assert_eq!(t.on_input(key(0), 1000), Some(Signal::Pause));
    assert_eq!(t.on_input(key_up(0), 2400), None);
    assert_eq!(
        t.tick(2500),
        Some(Signal::Resume),
        "1500 ms after the key-down, not after the release"
    );
}

#[test]
fn a_tagged_key_release_changes_nothing_either() {
    let mut t = Takeover::default();
    let before = t.clone();
    assert_eq!(t.on_input(tagged_key_up(0), 5000), None);
    assert_eq!(t.on_input(tagged_key_up(ESC), 5100), None);
    assert_eq!(t, before);
}

#[test]
fn esc_down_up_down_up_is_one_kill_pair_not_four_events() {
    let mut t = Takeover::default();
    assert_eq!(t.on_input(key(ESC), 1000), Some(Signal::Pause));
    assert_eq!(t.on_input(key_up(ESC), 1060), None);
    assert_eq!(
        t.on_input(key(ESC), 1300),
        Some(Signal::Kill),
        "the second Esc-down completes the pair"
    );
    assert_eq!(t.on_input(key_up(ESC), 1360), None);
    assert!(!t.may_act());
}

#[test]
fn an_esc_release_does_not_count_as_the_second_esc() {
    let mut t = Takeover::default();
    assert_eq!(t.on_input(key(ESC), 1000), Some(Signal::Pause));
    assert_eq!(
        t.on_input(key_up(ESC), 1050),
        None,
        "down + up of one press is not a pair"
    );
    // The pair is measured from the Esc-down at 1000 (650 ms ago), not from the release.
    assert_eq!(t.on_input(key(ESC), 1650), None);
}

#[test]
fn another_keys_release_between_two_esc_downs_does_not_break_the_pair() {
    let mut t = Takeover::default();
    t.on_input(key(ESC), 0);
    t.on_input(key_up(ESC), 40);
    assert_eq!(
        t.on_input(key_up(7), 100),
        None,
        "the release of a key held from before"
    );
    assert_eq!(t.on_input(key(ESC), 200), Some(Signal::Kill));
}

#[test]
fn another_keys_down_between_two_esc_downs_still_breaks_the_pair_with_releases_around_it() {
    let mut t = Takeover::default();
    t.on_input(key(ESC), 0);
    t.on_input(key_up(ESC), 20);
    t.on_input(key(0), 100);
    t.on_input(key_up(0), 150);
    assert_eq!(t.on_input(key(ESC), 200), None);
    assert_eq!(t.on_input(key(ESC), 300), Some(Signal::Kill));
}

#[test]
fn a_key_release_after_a_resume_does_not_pause_again() {
    let mut t = Takeover::default();
    t.on_input(key(0), 0);
    assert_eq!(t.tick(1500), Some(Signal::Resume));
    assert_eq!(
        t.on_input(key_up(0), 1600),
        None,
        "the user let go of the key that paused us earlier"
    );
    assert!(t.may_act());
}

#[test]
fn non_finite_mouse_deltas_are_ignored_and_do_not_poison_the_sum() {
    let bad = [
        (f64::NAN, 0.0),
        (0.0, f64::NAN),
        (f64::NAN, f64::NAN),
        (f64::INFINITY, 0.0),
        (0.0, f64::NEG_INFINITY),
        (f64::INFINITY, f64::NAN),
        (f64::NEG_INFINITY, 3.0),
    ];
    for (dx, dy) in bad {
        let mut t = Takeover::default();
        let before = t.clone();
        assert_eq!(
            t.on_input(mv(dx, dy), 1000),
            None,
            "({dx}, {dy}) while active"
        );
        assert!(t.may_act());
        assert_eq!(t, before, "({dx}, {dy}) leaves the state untouched");
        // The window is still usable: a real 30 px move pauses.
        assert_eq!(
            t.on_input(mv(30.0, 0.0), 1010),
            Some(Signal::Pause),
            "after ({dx}, {dy})"
        );

        // While paused it must not restart the idle timer either.
        let mut t = Takeover::default();
        t.on_input(key(0), 0);
        let paused = t.clone();
        assert_eq!(t.on_input(mv(dx, dy), 1000), None);
        assert_eq!(t, paused, "({dx}, {dy}) while paused");
        assert_eq!(
            t.tick(1500),
            Some(Signal::Resume),
            "the bad move did not keep the user 'in charge'"
        );
    }
}

// --- property tests --------------------------------------------------------

#[derive(Clone, Debug)]
enum Ev {
    Key(u16),
    TaggedKey(u16),
    Click,
    TaggedClick,
    BigMove(f64, f64),
    SmallMove(f64, f64),
    TaggedMove(f64, f64),
    Tick,
}

fn ev() -> impl Strategy<Value = Ev> {
    prop_oneof![
        3 => prop_oneof![Just(ESC), 0u16..6].prop_map(Ev::Key),
        3 => prop_oneof![Just(ESC), 0u16..6].prop_map(Ev::TaggedKey),
        2 => Just(Ev::Click),
        2 => Just(Ev::TaggedClick),
        // Longer than 55 px: even after up to 24 px of earlier moves in the window cancel part of it,
        // the net displacement is still over 24 px.
        2 => (55.0f64..80.0, -60.0f64..60.0).prop_map(|(a, b)| Ev::BigMove(a, b)),
        3 => (-0.4f64..0.4, -0.4f64..0.4).prop_map(|(a, b)| Ev::SmallMove(a, b)),
        2 => (-500.0f64..500.0, -500.0f64..500.0).prop_map(|(a, b)| Ev::TaggedMove(a, b)),
        4 => Just(Ev::Tick),
    ]
}

fn timeline() -> impl Strategy<Value = Vec<(u64, Ev)>> {
    prop::collection::vec((0u64..3000, ev()), 0..60)
}

fn apply(t: &mut Takeover, e: &Ev, now: u64) -> Option<Signal> {
    match e {
        Ev::Key(c) => t.on_input(key(*c), now),
        Ev::TaggedKey(c) => t.on_input(tagged_key(*c), now),
        Ev::Click => t.on_input(click(), now),
        Ev::TaggedClick => t.on_input(UserInput::Click { tagged: true }, now),
        Ev::BigMove(a, b) | Ev::SmallMove(a, b) => t.on_input(mv(*a, *b), now),
        Ev::TaggedMove(a, b) => t.on_input(
            UserInput::MouseMove {
                dx: *a,
                dy: *b,
                tagged: true,
            },
            now,
        ),
        Ev::Tick => t.tick(now),
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Never may_act within 1500 ms of an untagged key, click or big move; `may_act` always agrees
    /// with the signals reported; Kill appears at most once and nothing follows it.
    #[test]
    fn random_timelines_keep_the_user_in_charge(steps in timeline()) {
        let mut t = Takeover::default();
        let mut now = 10_000u64;
        let mut last_hard: Option<u64> = None;
        let (mut paused, mut killed) = (false, false);
        for (dt, e) in &steps {
            now += dt;
            if matches!(e, Ev::Key(_) | Ev::Click | Ev::BigMove(..)) {
                last_hard = Some(now);
            }
            let was_killed = killed;
            let sig = apply(&mut t, e, now);
            if was_killed {
                prop_assert_eq!(sig, None, "a killed takeover is silent");
            }
            match sig {
                Some(Signal::Pause) => { prop_assert!(!paused && !killed, "Pause while already stopped"); paused = true; }
                Some(Signal::Resume) => { prop_assert!(paused && !killed, "Resume without a pause"); paused = false; }
                Some(Signal::Kill) => { prop_assert!(!killed, "Kill twice"); killed = true; }
                None => {}
            }
            prop_assert_eq!(t.may_act(), !paused && !killed, "may_act disagrees with the signals at {}", now);
            if let Some(h) = last_hard {
                if now - h < 1500 {
                    prop_assert!(!t.may_act(), "acting {} ms after the user's input", now - h);
                }
            }
        }
    }

    /// A key release never changes anything, whatever happened before.
    #[test]
    fn a_key_release_never_changes_state(prefix in timeline(), code in prop_oneof![Just(ESC), 0u16..200], gap in 0u64..5000, tagged in any::<bool>()) {
        let mut t = Takeover::default();
        let mut now = 10_000u64;
        for (dt, e) in &prefix {
            now += dt;
            apply(&mut t, e, now);
        }
        let before = t.clone();
        let up = if tagged { tagged_key_up(code) } else { key_up(code) };
        prop_assert_eq!(t.on_input(up, now + gap), None);
        prop_assert_eq!(&t, &before);
    }

    /// A NaN or infinite delta on either axis is dropped without a trace.
    #[test]
    fn a_non_finite_mouse_delta_never_changes_state(
        prefix in timeline(),
        bad in prop_oneof![Just(f64::NAN), Just(f64::INFINITY), Just(f64::NEG_INFINITY)],
        other in prop_oneof![Just(f64::NAN), Just(0.0), -50.0f64..50.0, Just(f64::INFINITY)],
        bad_first in any::<bool>(),
        gap in 0u64..5000,
    ) {
        let mut t = Takeover::default();
        let mut now = 10_000u64;
        for (dt, e) in &prefix {
            now += dt;
            apply(&mut t, e, now);
        }
        let before = t.clone();
        let (dx, dy) = if bad_first { (bad, other) } else { (other, bad) };
        prop_assert_eq!(t.on_input(mv(dx, dy), now + gap), None);
        prop_assert_eq!(&t, &before);
    }

    #[test]
    fn tagged_inputs_never_change_state(prefix in timeline(), tagged in prop::collection::vec((0u64..3000, prop_oneof![
        prop_oneof![Just(ESC), 0u16..6].prop_map(Ev::TaggedKey),
        Just(Ev::TaggedClick),
        (-500.0f64..500.0, -500.0f64..500.0).prop_map(|(a, b)| Ev::TaggedMove(a, b)),
    ]), 1..10)) {
        let mut t = Takeover::default();
        let mut now = 10_000u64;
        for (dt, e) in &prefix {
            now += dt;
            apply(&mut t, e, now);
        }
        let before = t.clone();
        for (dt, e) in &tagged {
            now += dt;
            prop_assert_eq!(apply(&mut t, e, now), None);
            prop_assert_eq!(&t, &before);
        }
    }

    #[test]
    fn after_a_kill_nothing_resumes_until_reset(gap in 0u64..=600, rest in timeline()) {
        let mut t = Takeover::default();
        let mut now = 10_000u64;
        t.on_input(key(ESC), now);
        now += gap;
        prop_assert_eq!(t.on_input(key(ESC), now), Some(Signal::Kill));
        for (dt, e) in &rest {
            now += dt;
            prop_assert_eq!(apply(&mut t, e, now), None);
            prop_assert!(!t.may_act());
        }
        t.reset();
        prop_assert!(t.may_act());
        prop_assert_eq!(t, Takeover::default());
    }

    #[test]
    fn idle_for_1500_ms_after_the_last_untagged_input_resumes(
        t0 in 0u64..1_000_000,
        gaps in prop::collection::vec(0u64..1500, 0..6),
        extra in 0u64..10_000,
    ) {
        let mut t = Takeover::default();
        let mut last = t0;
        prop_assert_eq!(t.on_input(key(0), last), Some(Signal::Pause));
        for g in gaps {
            // A tick strictly inside the quiet period must not resume.
            prop_assert_eq!(t.tick(last + g), None);
            last += g;
            prop_assert_eq!(t.on_input(key(1), last), None);
        }
        prop_assert_eq!(t.tick(last + 1499), None);
        prop_assert!(!t.may_act());
        prop_assert_eq!(t.tick(last + 1500 + extra), Some(Signal::Resume));
        prop_assert!(t.may_act());
        prop_assert_eq!(t.tick(last + 1501 + extra), None);
    }

    /// A burst of small moves in one direction, all inside 300 ms, pauses exactly when its net
    /// displacement is longer than 24 px.
    #[test]
    fn a_burst_of_moves_pauses_only_past_24_pixels(n in 1usize..25, angle in 0.0f64..std::f64::consts::TAU, over in any::<bool>()) {
        let total = if over { 24.5 } else { 23.5 };
        let len = total / n as f64;
        let (dx, dy) = (len * angle.cos(), len * angle.sin());
        let mut t = Takeover::default();
        let mut paused = false;
        for i in 0..n {
            let sig = t.on_input(mv(dx, dy), (i as u64) * 10);
            if sig == Some(Signal::Pause) { paused = true; }
        }
        prop_assert_eq!(paused, over);
        prop_assert_eq!(t.may_act(), !over);
    }
}

// ---- the confirm keyboard fallback, as it crosses from the tap thread to the runtime ----
// The keyboard answer is tied to WHICH confirmation it was meant for. API on `TakeoverCell` (lock-free
// atomics, like the rest of it):
// - `set_confirm_generation(Option<u64>)` / `confirm_generation() -> Option<u64>`: the runtime publishes
//   the generation of the confirmation that is up (published at the end of every step, like `set_idle`);
//   `None` = nothing is up. Default `None`. (A plain bool could not say which confirmation a key was
//   meant for.) `Some(0)` and `Some(u64::MAX)` are ordinary
//   generations (no sentinel value).
// - `post_confirm_answer(gen: u64, ConfirmAnswer)` / `take_confirm_answer() -> Option<(u64, ConfirmAnswer)>`:
//   the tap's answer and the generation it was given for. One slot. `take` consumes it. Deny wins for the
//   SAME generation: once a `Deny` is posted for `g`, nothing posted for `g` before the next `take` can turn
//   it into an approval (two quick keys must never approve what one of them denied). What happens to a
//   post for a DIFFERENT generation while the slot is full is not pinned (either order is safe: the runtime
//   drops any answer whose generation is not the current one).
// - `set_own_app_frontmost(bool)` / `own_app_frontmost() -> bool`: this app itself is the frontmost app (the
//   user is typing in its own windows); the tap never answers a confirmation then. Default false.
// - `set_pause_from_notice(bool)` / `pause_from_notice() -> bool`: the pause now published was caused
//   by an OS tap-disable notice, not by the user's own input (so it is no "takeover"). Default false.
//   `reset()` clears it.

#[test]
fn a_new_cell_has_no_confirmation_up_and_no_answer() {
    let c = TakeoverCell::default();
    assert_eq!(c.confirm_generation(), None);
    assert_eq!(c.take_confirm_answer(), None);
    assert!(!c.own_app_frontmost());
    assert!(!c.pause_from_notice());
}

#[test]
fn the_confirm_generation_is_set_replaced_and_cleared() {
    let c = TakeoverCell::default();
    c.set_confirm_generation(Some(7));
    assert_eq!(c.confirm_generation(), Some(7));
    c.set_confirm_generation(Some(8));
    assert_eq!(c.confirm_generation(), Some(8));
    c.set_confirm_generation(None);
    assert_eq!(c.confirm_generation(), None);
}

#[test]
fn no_generation_value_is_a_sentinel_for_nothing_pending() {
    let c = TakeoverCell::default();
    for g in [0u64, 1, u64::MAX - 1, u64::MAX] {
        c.set_confirm_generation(Some(g));
        assert_eq!(c.confirm_generation(), Some(g), "{g}");
    }
    use crate::atlas::confirm::ConfirmAnswer;
    for g in [0u64, u64::MAX] {
        c.post_confirm_answer(g, ConfirmAnswer::Once);
        assert_eq!(
            c.take_confirm_answer(),
            Some((g, ConfirmAnswer::Once)),
            "{g}"
        );
        c.post_confirm_answer(g, ConfirmAnswer::Deny);
        assert_eq!(
            c.take_confirm_answer(),
            Some((g, ConfirmAnswer::Deny)),
            "{g}"
        );
    }
}

#[test]
fn a_posted_answer_carries_its_generation_and_is_taken_once() {
    use crate::atlas::confirm::ConfirmAnswer;
    let c = TakeoverCell::default();
    c.post_confirm_answer(3, ConfirmAnswer::Once);
    assert_eq!(c.take_confirm_answer(), Some((3, ConfirmAnswer::Once)));
    assert_eq!(c.take_confirm_answer(), None, "consumed");
    c.post_confirm_answer(9, ConfirmAnswer::Deny);
    assert_eq!(c.take_confirm_answer(), Some((9, ConfirmAnswer::Deny)));
    assert_eq!(c.take_confirm_answer(), None, "consumed");
}

#[test]
fn a_deny_wins_over_an_approval_of_the_same_generation_posted_before_or_after_it() {
    use crate::atlas::confirm::ConfirmAnswer;
    let c = TakeoverCell::default();
    c.post_confirm_answer(5, ConfirmAnswer::Once);
    c.post_confirm_answer(5, ConfirmAnswer::Deny);
    assert_eq!(c.take_confirm_answer(), Some((5, ConfirmAnswer::Deny)));

    c.post_confirm_answer(5, ConfirmAnswer::Deny);
    c.post_confirm_answer(5, ConfirmAnswer::Once);
    assert_eq!(c.take_confirm_answer(), Some((5, ConfirmAnswer::Deny)));
    assert_eq!(c.take_confirm_answer(), None);
}

#[test]
fn a_reset_forgets_a_posted_answer_and_keeps_what_the_runtime_and_the_tap_own() {
    use crate::atlas::confirm::ConfirmAnswer;
    let c = TakeoverCell::default();
    c.set_confirm_generation(Some(2));
    c.set_own_app_frontmost(true);
    c.post_confirm_answer(2, ConfirmAnswer::Once);
    c.reset();
    assert_eq!(
        c.take_confirm_answer(),
        None,
        "a key pressed before a kill must not approve anything after the re-arm"
    );
    assert_eq!(
        c.confirm_generation(),
        Some(2),
        "the generation is the runtime's to publish, like `idle`"
    );
    assert!(
        c.own_app_frontmost(),
        "which app is in front is a fact about the desktop, not about the kill"
    );
}

#[test]
fn own_app_frontmost_is_set_and_cleared() {
    let c = TakeoverCell::default();
    c.set_own_app_frontmost(true);
    assert!(c.own_app_frontmost());
    c.set_own_app_frontmost(false);
    assert!(!c.own_app_frontmost());
}

#[test]
fn the_notice_pause_flag_is_set_cleared_and_dropped_by_a_reset() {
    let c = TakeoverCell::default();
    c.set_pause_from_notice(true);
    assert!(c.pause_from_notice());
    c.set_pause_from_notice(false);
    assert!(!c.pause_from_notice());
    c.set_pause_from_notice(true);
    c.publish(true, false, 10);
    c.reset();
    assert!(
        !c.pause_from_notice(),
        "a re-arm ends the pause, so its cause goes too"
    );
}

// `note_front_app_changed()` (called by the mac layer on an app activation) bumps
// `front_app_epoch() -> u64`. Starts at 0, strictly increases per call, survives `reset()` (a fact about the
// desktop, like `own_app_frontmost`). The tap's use of it is in `tap_tests.rs`.
#[test]
fn the_front_app_epoch_starts_at_zero_and_strictly_increases() {
    let c = TakeoverCell::default();
    assert_eq!(c.front_app_epoch(), 0);
    let mut last = c.front_app_epoch();
    for _ in 0..5 {
        c.note_front_app_changed();
        let now = c.front_app_epoch();
        assert!(now > last, "{last} then {now}");
        last = now;
    }
}

#[test]
fn a_reset_leaves_the_front_app_epoch_alone() {
    let c = TakeoverCell::default();
    c.note_front_app_changed();
    c.note_front_app_changed();
    let before = c.front_app_epoch();
    c.reset();
    assert_eq!(c.front_app_epoch(), before);
}
