// Earcons, the short sounds Atlas plays. `earcon.rs` is a pure state machine (`Earcons`): it
// reads the UI events the executor emits and the ticks, and says which sound to play, if any. The clock
// is an argument. The macOS player (`afplay`) is not tested here; the executor tests pin how the
// machine is wired.
//
// Rules:
// - a voice final (a `Transcript` with a session, stage `Final`) -> Heard; a typed or partial transcript,
//   and a final with no session (the planner's own "Atlas: ..." lines), nothing;
// - Thinking held 2000 ms -> Thinking, once per task;
// - `Say` kind Error -> Error; `NotUnderstood` alone -> nothing (the `Say` that follows it speaks);
// - a `Confirm` event, or `Say` kind Ask -> Confirm;
// - Idle reached from Thinking or Acting, with no Error or Ask since the command -> Done, unless the words were not
//   for Atlas;
// - Paused or Killed -> nothing, and the task is forgotten;
// - never two sounds within 120 ms (the second is dropped, not queued);
// - disabled -> nothing at all.

use crate::atlas::confirm::ConfirmRequest;
use crate::atlas::earcon::*;
use crate::atlas::runtime::{
    ConfirmOutcome, SayKind, TranscriptStage, UiEvent, UiState, VoiceState, NOT_FOR_ME,
};

fn state(s: UiState) -> UiEvent {
    UiEvent::State {
        state: s,
        voice: VoiceState::Connected,
        reason: None,
        target_app: None,
    }
}

fn say(kind: SayKind) -> UiEvent {
    UiEvent::Say {
        text: "SECRETWORDS".to_string(),
        kind,
    }
}

fn transcript(session: Option<u64>, stage: TranscriptStage) -> UiEvent {
    UiEvent::Transcript {
        session,
        text: "click reply".to_string(),
        stage,
    }
}

fn voice_final() -> UiEvent {
    transcript(Some(3), TranscriptStage::Final)
}

fn confirm() -> UiEvent {
    UiEvent::Confirm(ConfirmRequest {
        id: "c1".into(),
        summary: "Press \"Send\"".into(),
        app: "Mail".into(),
        reason: "lexicon".into(),
        detail: Some("send".into()),
        expires_at_ms: 40_000,
        rect: None,
    })
}

fn not_understood() -> UiEvent {
    UiEvent::NotUnderstood {
        text: "banana".into(),
        ambiguous: false,
    }
}

// ---- the plain rules

#[test]
fn a_new_machine_is_enabled_and_says_nothing_to_begin_with() {
    let mut e = Earcons::new();
    assert_eq!(e.on_tick(0), None);
    assert_eq!(e.on_tick(1_000_000), None);
    assert_eq!(e.on_event(&state(UiState::Idle), 0), None);
    // Enabled by default: the `sounds` setting is on until the user turns it off.
    assert_eq!(e.on_event(&voice_final(), 10), Some(Earcon::Heard));
}

#[test]
fn a_voice_final_is_heard_and_nothing_else_is() {
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&voice_final(), 1_000), Some(Earcon::Heard));
    // Typed, partial, and a final that carries no session (the planner's "Atlas: ..." line) are not
    // the user's voice.
    let mut e = Earcons::new();
    for (i, t) in [
        transcript(None, TranscriptStage::Typed),
        transcript(Some(3), TranscriptStage::Typed),
        transcript(Some(3), TranscriptStage::Partial),
        transcript(None, TranscriptStage::Partial),
        transcript(None, TranscriptStage::Final),
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(e.on_event(t, 10_000 * (i as u64 + 1)), None, "{t:?}");
    }
}

#[test]
fn a_spoken_unicode_final_is_heard_too() {
    let mut e = Earcons::new();
    let ev = UiEvent::Transcript {
        session: Some(1),
        text: "öffne Kalender 🙂 日本語".to_string(),
        stage: TranscriptStage::Final,
    };
    assert_eq!(e.on_event(&ev, 5), Some(Earcon::Heard));
}

#[test]
fn an_error_say_is_an_error_and_a_plain_say_is_silent() {
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&say(SayKind::Say), 1_000), None);
    assert_eq!(e.on_event(&say(SayKind::Error), 2_000), Some(Earcon::Error));
}

#[test]
fn not_understood_alone_is_silent_and_the_error_say_after_it_sounds_once() {
    // The runtime emits `NotUnderstood`, then `Say{Error}`: one sound for the pair, not two.
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&not_understood(), 1_000), None);
    assert_eq!(e.on_event(&say(SayKind::Error), 1_000), Some(Earcon::Error));
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&not_understood(), 1_000), None);
    assert_eq!(e.on_tick(5_000), None);
}

#[test]
fn a_confirm_and_an_ask_both_sound_as_confirm() {
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&confirm(), 1_000), Some(Earcon::Confirm));
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&say(SayKind::Ask), 1_000), Some(Earcon::Confirm));
}

#[test]
fn events_that_carry_no_sound_say_nothing() {
    let mut e = Earcons::new();
    let quiet = [
        UiEvent::ConfirmClosed {
            id: "c1".into(),
            outcome: ConfirmOutcome::Approved,
        },
        UiEvent::HighlightClear { action_id: 1 },
        UiEvent::InkClear,
        UiEvent::InkRemove { id: "a".into() },
        UiEvent::Step {
            action_id: 1,
            text: "Pressing Reply".into(),
        },
        state(UiState::Listening),
        state(UiState::Confirming),
        state(UiState::NeedsPermission),
    ];
    for (i, ev) in quiet.iter().enumerate() {
        assert_eq!(e.on_event(ev, 10_000 * (i as u64 + 1)), None, "{ev:?}");
    }
}

// ---- thinking

#[test]
fn thinking_held_two_seconds_sounds_once_per_task() {
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&state(UiState::Thinking), 10_000), None);
    assert_eq!(e.on_tick(10_500), None);
    assert_eq!(e.on_tick(11_999), None, "not yet 2000 ms");
    assert_eq!(e.on_tick(12_000), Some(Earcon::Thinking));
    assert_eq!(e.on_tick(12_500), None, "once");
    assert_eq!(e.on_tick(60_000), None, "still once, however long it takes");
}

#[test]
fn a_thinking_state_that_is_emitted_again_does_not_restart_the_clock() {
    // The runtime emits Thinking more than once in a task (planner start, replans).
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&state(UiState::Thinking), 10_000), None);
    assert_eq!(e.on_event(&state(UiState::Thinking), 11_500), None);
    assert_eq!(e.on_tick(12_000), Some(Earcon::Thinking));
}

#[test]
fn thinking_that_ends_before_two_seconds_never_sounds() {
    let mut e = Earcons::new();
    e.on_event(&state(UiState::Thinking), 10_000);
    e.on_event(&state(UiState::Acting), 11_000);
    assert_eq!(e.on_tick(13_000), None, "acting is not thinking");
    let mut e = Earcons::new();
    e.on_event(&state(UiState::Thinking), 10_000);
    e.on_event(&state(UiState::Idle), 11_000);
    assert_eq!(e.on_tick(13_000), None);
}

#[test]
fn thinking_comes_back_in_a_task_without_a_second_sound() {
    // Thinking, a replan's Acting, Thinking again: the user already heard the one for this task.
    let mut e = Earcons::new();
    e.on_event(&state(UiState::Thinking), 10_000);
    assert_eq!(e.on_tick(12_000), Some(Earcon::Thinking));
    e.on_event(&state(UiState::Acting), 13_000);
    e.on_event(&state(UiState::Thinking), 14_000);
    assert_eq!(e.on_tick(20_000), None);
}

#[test]
fn a_new_task_gets_its_own_thinking_sound() {
    let mut e = Earcons::new();
    e.on_event(&state(UiState::Thinking), 10_000);
    assert_eq!(e.on_tick(12_000), Some(Earcon::Thinking));
    e.on_event(&state(UiState::Idle), 15_000);
    e.on_event(&state(UiState::Thinking), 30_000);
    assert_eq!(e.on_tick(31_999), None);
    assert_eq!(e.on_tick(32_000), Some(Earcon::Thinking));
}

#[test]
fn a_tick_with_no_task_or_a_clock_that_goes_back_says_nothing_and_does_not_panic() {
    let mut e = Earcons::new();
    assert_eq!(e.on_tick(5_000), None);
    e.on_event(&state(UiState::Thinking), 5_000);
    assert_eq!(e.on_tick(0), None, "time ran backwards");
    assert_eq!(e.on_tick(u64::MAX), Some(Earcon::Thinking));
}

// ---- done

#[test]
fn idle_after_thinking_or_acting_is_done() {
    for path in [
        vec![UiState::Thinking],
        vec![UiState::Acting],
        vec![UiState::Thinking, UiState::Acting],
    ] {
        let mut e = Earcons::new();
        let mut t = 10_000;
        for s in &path {
            e.on_event(&state(*s), t);
            t += 300;
        }
        assert_eq!(
            e.on_event(&state(UiState::Idle), t),
            Some(Earcon::Done),
            "{path:?}"
        );
    }
}

#[test]
fn idle_that_follows_nothing_is_silent() {
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&state(UiState::Idle), 1_000), None);
    assert_eq!(e.on_event(&state(UiState::Listening), 2_000), None);
    assert_eq!(
        e.on_event(&state(UiState::Idle), 3_000),
        None,
        "listening and nothing more is not a task"
    );
    assert_eq!(e.on_event(&state(UiState::Idle), 4_000), None);
}

#[test]
fn done_sounds_once_not_on_every_idle() {
    let mut e = Earcons::new();
    e.on_event(&state(UiState::Thinking), 10_000);
    assert_eq!(
        e.on_event(&state(UiState::Idle), 11_000),
        Some(Earcon::Done)
    );
    assert_eq!(e.on_event(&state(UiState::Idle), 12_000), None);
}

#[test]
fn a_plain_say_does_not_stop_the_done_sound() {
    let mut e = Earcons::new();
    e.on_event(&state(UiState::Thinking), 10_000);
    assert_eq!(e.on_event(&say(SayKind::Say), 10_500), None);
    assert_eq!(
        e.on_event(&state(UiState::Idle), 11_000),
        Some(Earcon::Done)
    );
}

#[test]
fn an_error_replaces_the_done_sound() {
    let mut e = Earcons::new();
    e.on_event(&state(UiState::Thinking), 10_000);
    assert_eq!(
        e.on_event(&say(SayKind::Error), 11_000),
        Some(Earcon::Error)
    );
    assert_eq!(
        e.on_event(&state(UiState::Idle), 12_000),
        None,
        "the task already ended on its own sound"
    );
}

#[test]
fn words_that_were_not_for_atlas_end_without_a_sound() {
    let mut e = Earcons::new();
    e.on_event(&state(UiState::Thinking), 1_000);
    let quiet = UiEvent::Transcript {
        session: None,
        text: NOT_FOR_ME.to_string(),
        stage: TranscriptStage::Final,
    };
    assert_eq!(e.on_event(&quiet, 1_500), None);
    assert_eq!(e.on_event(&state(UiState::Idle), 2_000), None);
    // The next task is one again.
    e.on_event(&state(UiState::Thinking), 3_000);
    assert_eq!(e.on_event(&state(UiState::Idle), 4_000), Some(Earcon::Done));
}

#[test]
fn in_an_open_room_a_sentence_sounds_only_once_something_is_done_about_it() {
    let quiet = UiEvent::Transcript {
        session: None,
        text: NOT_FOR_ME.to_string(),
        stage: TranscriptStage::Final,
    };
    let mut e = Earcons::new();
    e.set_open(true);
    // Said to somebody else: nothing, however long the planner thinks about it.
    assert_eq!(e.on_event(&voice_final(), 1_000), None);
    assert_eq!(e.on_event(&state(UiState::Thinking), 1_010), None);
    assert_eq!(e.on_tick(4_000), None);
    assert_eq!(e.on_event(&quiet, 4_500), None);
    assert_eq!(e.on_event(&state(UiState::Idle), 4_600), None);
    // A request: at its first action, and once.
    assert_eq!(e.on_event(&voice_final(), 10_000), None);
    assert_eq!(e.on_event(&state(UiState::Thinking), 10_010), None);
    let acting = state(UiState::Acting);
    assert_eq!(e.on_event(&acting, 11_000), Some(Earcon::Heard));
    assert_eq!(e.on_event(&acting, 12_000), None);
    // Words that were taken for the task that runs.
    assert_eq!(e.on_event(&voice_final(), 13_000), Some(Earcon::Heard));
    let idle = state(UiState::Idle);
    assert_eq!(e.on_event(&idle, 14_000), Some(Earcon::Done));
    // With the name there is no doubt.
    let named = UiEvent::Transcript {
        session: Some(4),
        text: "Atlas, open Notes".into(),
        stage: TranscriptStage::Final,
    };
    assert_eq!(e.on_event(&named, 20_000), Some(Earcon::Heard));
}

#[test]
fn an_ask_replaces_the_done_sound() {
    let mut e = Earcons::new();
    e.on_event(&state(UiState::Thinking), 10_000);
    assert_eq!(
        e.on_event(&say(SayKind::Ask), 11_000),
        Some(Earcon::Confirm)
    );
    assert_eq!(e.on_event(&state(UiState::Idle), 12_000), None);
}

#[test]
fn the_next_task_after_an_error_is_done_again() {
    let mut e = Earcons::new();
    e.on_event(&state(UiState::Thinking), 10_000);
    e.on_event(&say(SayKind::Error), 11_000);
    e.on_event(&state(UiState::Idle), 11_000);
    e.on_event(&voice_final(), 20_000);
    e.on_event(&state(UiState::Thinking), 20_300);
    assert_eq!(
        e.on_event(&state(UiState::Idle), 21_000),
        Some(Earcon::Done)
    );
}

// ---- pause, kill

#[test]
fn paused_and_killed_say_nothing_and_forget_the_task() {
    for stop in [UiState::Paused, UiState::Killed] {
        let mut e = Earcons::new();
        e.on_event(&state(UiState::Thinking), 10_000);
        assert_eq!(e.on_event(&state(stop), 10_500), None, "{stop:?}");
        assert_eq!(
            e.on_tick(13_000),
            None,
            "{stop:?}: a task that was cut short does not announce its thinking"
        );
        assert_eq!(
            e.on_event(&state(UiState::Idle), 14_000),
            None,
            "{stop:?}: nor its end"
        );
    }
}

#[test]
fn a_task_that_starts_after_a_pause_is_a_new_task() {
    let mut e = Earcons::new();
    e.on_event(&state(UiState::Thinking), 10_000);
    e.on_event(&state(UiState::Paused), 10_500);
    e.on_event(&state(UiState::Thinking), 20_000);
    assert_eq!(e.on_tick(22_000), Some(Earcon::Thinking));
    assert_eq!(
        e.on_event(&state(UiState::Idle), 23_000),
        Some(Earcon::Done)
    );
}

// ---- the 120 ms rule

#[test]
fn two_sounds_never_come_within_120_ms() {
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&confirm(), 1_000), Some(Earcon::Confirm));
    assert_eq!(
        e.on_event(&say(SayKind::Ask), 1_050),
        None,
        "the planner's ask right after the sheet is the same moment"
    );
    assert_eq!(
        e.on_event(&say(SayKind::Ask), 1_300),
        Some(Earcon::Confirm),
        "300 ms later it may sound"
    );
}

#[test]
fn a_dropped_sound_is_not_queued() {
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&voice_final(), 1_000), Some(Earcon::Heard));
    e.on_event(&state(UiState::Thinking), 1_010);
    // A local command: done 60 ms after it was heard. The Done is dropped...
    assert_eq!(e.on_event(&state(UiState::Idle), 1_060), None);
    // ...and does not turn up later.
    assert_eq!(e.on_tick(1_200), None);
    assert_eq!(e.on_tick(5_000), None);
}

#[test]
fn an_error_right_after_a_heard_final_is_dropped_but_the_next_one_sounds() {
    let mut e = Earcons::new();
    assert_eq!(e.on_event(&voice_final(), 1_000), Some(Earcon::Heard));
    assert_eq!(e.on_event(&say(SayKind::Error), 1_100), None);
    assert_eq!(e.on_event(&say(SayKind::Error), 1_600), Some(Earcon::Error));
}

// ---- a whole command

#[test]
fn a_spoken_command_that_takes_a_while_sounds_heard_thinking_done() {
    let mut e = Earcons::new();
    let mut heard = Vec::new();
    let mut play = |x: Option<Earcon>| heard.extend(x);
    play(e.on_event(&voice_final(), 1_000));
    play(e.on_event(&state(UiState::Thinking), 1_010));
    play(e.on_tick(2_000));
    play(e.on_tick(3_010));
    play(e.on_tick(4_000));
    play(e.on_event(&state(UiState::Acting), 4_500));
    play(e.on_event(&say(SayKind::Say), 5_000));
    play(e.on_event(&state(UiState::Idle), 5_200));
    assert_eq!(heard, vec![Earcon::Heard, Earcon::Thinking, Earcon::Done]);
}

#[test]
fn a_typed_command_that_works_is_just_done() {
    let mut e = Earcons::new();
    assert_eq!(
        e.on_event(&transcript(None, TranscriptStage::Typed), 1_000),
        None
    );
    e.on_event(&state(UiState::Thinking), 1_000);
    e.on_event(&state(UiState::Acting), 1_200);
    assert_eq!(e.on_event(&state(UiState::Idle), 1_800), Some(Earcon::Done));
}

// ---- the setting

#[test]
fn disabled_says_nothing_for_events_and_ticks() {
    let mut e = Earcons::new();
    e.set_enabled(false);
    assert_eq!(e.on_event(&voice_final(), 1_000), None);
    assert_eq!(e.on_event(&state(UiState::Thinking), 2_000), None);
    assert_eq!(e.on_tick(5_000), None);
    assert_eq!(e.on_event(&say(SayKind::Error), 6_000), None);
    assert_eq!(e.on_event(&confirm(), 7_000), None);
    assert_eq!(e.on_event(&state(UiState::Idle), 8_000), None);
}

#[test]
fn turning_the_sounds_back_on_makes_the_next_event_sound() {
    let mut e = Earcons::new();
    e.set_enabled(false);
    assert_eq!(e.on_event(&voice_final(), 1_000), None);
    e.set_enabled(true);
    assert_eq!(e.on_event(&say(SayKind::Error), 5_000), Some(Earcon::Error));
}

#[test]
fn the_sounds_setting_is_on_unless_the_file_says_false() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(crate::atlas::usage::SETTINGS_FILE);
    assert!(load_sounds(dir.path()), "no file: on");
    for (body, want) in [
        (r#"{"sounds": false}"#, false),
        (r#"{"sounds": true}"#, true),
        (r#"{"sounds": false, "planner_daily_cap": 5}"#, false),
        (r#"{}"#, true),
        (r#"{"sounds": "no"}"#, true),
        (r#"{"sounds": 0}"#, true),
        (r#"{"sounds": null}"#, true),
        ("not json", true),
        ("", true),
        ("[]", true),
    ] {
        std::fs::write(&file, body).unwrap();
        assert_eq!(load_sounds(dir.path()), want, "{body:?}");
    }
}
