// The pure command handlers, the handle (start / shutdown / status), the platform
// seam, the policy store and the voice trust rule. Contracts: `commands.rs`, `mod.rs`,
// `executor.rs`. Tests that run the loop thread wait with a deadline (`RecordingEmitter::wait_*`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;

use super::commands::{self, By};
use super::exec_fakes::*;
use super::executor::*;
use super::fakes::{mail_app, MAIL_BUNDLE, OWN_PID};
use super::logfile;
use super::model::Epoch;
use super::runtime::{Input, UiState, VoiceState};
use super::safety::{AppPolicy, AppStatus};
use super::speech::MAX_TEXT_BYTES;
use super::{
    deny_list, platform_for, AtlasHandle, AtlasStatus, Availability, HandleConfig, StartError,
    UnsupportedPlatform,
};

const CFG: LoopConfig = LoopConfig {
    idle_wait: Duration::from_millis(2),
    tick_every_ms: 100,
};

struct Hand {
    handle: AtlasHandle,
    plat: Arc<FakePlatform>,
    ui: Arc<RecordingEmitter>,
    saved: Arc<Mutex<Vec<AppPolicy>>>,
    env: Env,
}

impl Drop for Hand {
    fn drop(&mut self) {
        // Never start a second panic while a failing test unwinds.
        if !std::thread::panicking() {
            self.handle.shutdown();
        }
    }
}

/// A handle over the fake platform; Mail is announced as the frontmost app by a source.
fn hand(policy: AppPolicy) -> Hand {
    hand_cfg(policy, CFG)
}

fn hand_cfg(policy: AppPolicy, loop_cfg: LoopConfig) -> Hand {
    let env = Env::new();
    let plat = FakePlatform::new(env.clone());
    lock(&plat.extra_sources).push(Box::new(ScriptedSource::new(vec![Input::Frontmost(
        mail_app(),
    )])));
    let ui = RecordingEmitter::new(None);
    let store = RecordingStore::new(policy);
    let saved = store.saved.clone();
    let handle = AtlasHandle::new(HandleConfig {
        platform: Box::new(PlatformRef(plat.clone())),
        store: Box::new(store),
        ui: ui.clone(),
        clock: Arc::new(env.clock.clone()),
        own_pid: OWN_PID,
        loop_cfg,
    });
    Hand {
        handle,
        plat,
        ui,
        saved,
        env,
    }
}

fn running(policy: AppPolicy) -> Hand {
    let h = hand(policy);
    let st = commands::set_enabled(&h.handle, true);
    assert_eq!(st.availability, Availability::Running, "{st:?}");
    h
}

fn status(
    availability: Availability,
    state: UiState,
    voice: VoiceState,
    reason: Option<&str>,
) -> AtlasStatus {
    AtlasStatus {
        availability,
        state,
        voice,
        reason: reason.map(str::to_string),
        target_app: None,
    }
}

// ---------------------------------------------------------------------------
// Flags off: nothing starts
// ---------------------------------------------------------------------------

#[test]
fn a_flag_on_handle_that_was_not_started_is_stopped() {
    let h = hand(allowing_mail());
    assert_eq!(
        commands::status(&h.handle),
        status(
            Availability::Stopped,
            UiState::Idle,
            VoiceState::Absent,
            None
        )
    );
}

// ---------------------------------------------------------------------------
// Start and the platform seam
// ---------------------------------------------------------------------------

#[test]
fn enabling_with_the_flag_on_starts_once_and_reports_running() {
    let h = hand(allowing_mail());
    let st = commands::set_enabled(&h.handle, true);
    assert_eq!(
        st,
        status(
            Availability::Running,
            UiState::Idle,
            VoiceState::Absent,
            None
        )
    );
    assert!(h.handle.is_running());
    assert_eq!(h.plat.start_count(), 1);
    let again = commands::set_enabled(&h.handle, true);
    assert_eq!(again.availability, Availability::Running);
    assert_eq!(h.plat.start_count(), 1, "start is idempotent while running");
}

#[test]
fn the_status_wire_form_is_snake_case_with_a_null_reason() {
    let h = running(allowing_mail());
    let v = serde_json::to_value(commands::status(&h.handle)).unwrap();
    assert_eq!(
        v,
        json!({"availability": "running", "state": "idle", "voice": "absent", "reason": null, "target_app": null})
    );
    let needs = serde_json::to_value(status(
        Availability::NeedsPermission,
        UiState::Idle,
        VoiceState::Absent,
        Some("x"),
    ))
    .unwrap();
    assert_eq!(needs["availability"], "needs_permission");
}

#[test]
fn an_unsupported_platform_reports_unsupported_with_a_reason_and_runs_nothing() {
    // `UnsupportedPlatform` is what every non-macOS build uses; it compiles and runs everywhere.
    let ui = RecordingEmitter::new(None);
    let store = RecordingStore::new(AppPolicy::default());
    let handle = AtlasHandle::new(HandleConfig {
        platform: Box::new(UnsupportedPlatform),
        store: Box::new(store),
        ui: ui.clone(),
        clock: Arc::new(ManualClock::new(1)),
        own_pid: OWN_PID,
        loop_cfg: CFG,
    });
    let st = commands::set_enabled(&handle, true);
    assert_eq!(st.availability, Availability::Unsupported);
    let reason = st.reason.clone().expect("a clear reason");
    assert!(
        reason.contains("macOS"),
        "reason should name the platform requirement: {reason:?}"
    );
    assert!(!handle.is_running());
    assert!(!handle.send(Input::Stop), "nothing to send to");
    assert_eq!(handle.status().availability, Availability::Unsupported);
    assert_eq!(
        commands::command(&handle, "click Reply").map_err(|e| e.contains("not running")),
        Err(true)
    );
    handle.shutdown(); // harmless
}

#[test]
fn unsupported_platform_start_error_is_unsupported() {
    let (tx, _rx) = std::sync::mpsc::channel();
    let env = super::StartEnv {
        own_pid: OWN_PID,
        denied: Arc::new(Default::default),
        epoch: Arc::new(super::epoch::EpochCell::default()),
        kill: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        commands: tx,
        name_required: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let r = super::Platform::start(&UnsupportedPlatform, &env);
    assert!(
        matches!(r, Err(StartError::Unsupported(ref m)) if m.contains("macOS")),
        "{:?}",
        r.err()
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn off_macos_the_default_platform_is_unsupported() {
    let (tx, _rx) = std::sync::mpsc::channel();
    let env = super::StartEnv {
        own_pid: OWN_PID,
        denied: Arc::new(Default::default),
        epoch: Arc::new(super::epoch::EpochCell::default()),
        kill: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        commands: tx,
        name_required: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let r = platform_for(None, None).start(&env);
    assert!(
        matches!(r, Err(StartError::Unsupported(_))),
        "{:?}",
        r.err()
    );
}

#[test]
fn the_default_platform_can_be_built_without_starting_anything() {
    // Building it must have no side effect (no tap, no thread, no prompt): only `start` does.
    let _p = platform_for(None, None);
}

#[test]
fn a_missing_permission_is_a_status_with_the_reason_and_a_later_start_asks_again() {
    let h = hand(allowing_mail());
    *lock(&h.plat.fail) = Some(StartError::NeedsPermission(
        "grant Accessibility to Atlas".into(),
    ));
    let st = commands::set_enabled(&h.handle, true);
    assert_eq!(st.availability, Availability::NeedsPermission);
    assert_eq!(st.reason.as_deref(), Some("grant Accessibility to Atlas"));
    assert!(!h.handle.is_running());
    assert_eq!(
        commands::status(&h.handle).availability,
        Availability::NeedsPermission
    );

    // The user grants it; the next start asks the platform again.
    *lock(&h.plat.fail) = None;
    let st = commands::set_enabled(&h.handle, true);
    assert_eq!(st.availability, Availability::Running, "{st:?}");
    assert_eq!(h.plat.start_count(), 2);
}

#[test]
fn a_platform_failure_is_a_failed_status_with_its_reason() {
    let h = hand(allowing_mail());
    *lock(&h.plat.fail) = Some(StartError::Failed("event tap refused".into()));
    let st = commands::set_enabled(&h.handle, true);
    assert_eq!(
        (st.availability, st.reason.as_deref()),
        (Availability::Failed, Some("event tap refused"))
    );
    assert!(!h.handle.is_running());
}

#[test]
fn the_voice_status_reaches_the_ui_and_the_status() {
    let h = hand(allowing_mail());
    lock(&h.plat.extra_sources).push(Box::new(StatusSource::new(Box::new(|| {
        VoiceState::Connected
    }))));
    commands::set_enabled(&h.handle, true);
    assert!(
        h.ui.wait_for(|e| e
            .iter()
            .any(|(n, v)| n.ends_with("/state") && v["voice"] == "connected")),
        "{:?}",
        h.ui.all()
    );
    assert_eq!(commands::status(&h.handle).voice, VoiceState::Connected);
}

// ---------------------------------------------------------------------------
// Shutdown
// ---------------------------------------------------------------------------

#[test]
fn shutdown_joins_the_thread_releases_everything_and_is_idempotent_within_a_second() {
    // A 30 s idle wait: shutdown must not wait it out.
    let h = hand_cfg(
        allowing_mail(),
        LoopConfig {
            idle_wait: Duration::from_secs(30),
            tick_every_ms: 100,
        },
    );
    commands::set_enabled(&h.handle, true);
    // Taken out of the platform's slot, so only this test and the desk port itself hold it.
    let probe = lock(&h.plat.desk_probe)
        .take()
        .expect("the platform built a desk");
    assert_eq!(
        Arc::strong_count(&probe),
        2,
        "the loop thread owns the desk while running"
    );

    let t0 = Instant::now();
    h.handle.shutdown();
    h.handle.shutdown();
    h.handle.shutdown();
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "shutdown took {:?}",
        t0.elapsed()
    );

    assert_eq!(
        Arc::strong_count(&probe),
        1,
        "the loop thread is gone and dropped the desk port"
    );
    assert!(
        h.plat.guard_dropped.load(Ordering::SeqCst),
        "tap, observer and line to the voice released"
    );
    assert!(!h.handle.is_running());
    assert!(!h.handle.send(Input::Stop));
    assert_eq!(h.handle.status().availability, Availability::Stopped);
    assert_eq!(h.handle.status().state, UiState::Idle);
}

#[test]
fn shutdown_raises_the_kill_flag_so_a_perform_in_flight_stops_and_the_join_is_prompt() {
    // The desk's `perform` blocks (a long typing run) until the run's kill flag is set; only
    // `shutdown` can set it. Without that, the join would wait for the 5 s safety deadline.
    let h = hand(allowing_mail());
    let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (e2, plat) = (entered.clone(), h.plat.clone());
    *lock(&h.plat.desk_tweak) = Some(Box::new(move |d: &mut FakeDeskPort| {
        d.before_perform = Some(Box::new(move |_| {
            e2.store(true, Ordering::SeqCst);
            let end = Instant::now() + DEADLINE;
            while Instant::now() < end {
                if lock(&plat.last_env)
                    .as_ref()
                    .is_some_and(|(_, k)| k.load(Ordering::SeqCst))
                {
                    return;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }));
    }));
    commands::set_enabled(&h.handle, true);
    commands::command(&h.handle, "click Reply").unwrap();
    let end = Instant::now() + DEADLINE;
    while !entered.load(Ordering::SeqCst) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        entered.load(Ordering::SeqCst),
        "the Perform never started: {:?}",
        h.ui.all()
    );

    let t0 = Instant::now();
    h.handle.shutdown();
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "shutdown waited {:?} for a perform that nobody told to stop",
        t0.elapsed()
    );
    assert!(!h.handle.is_running());
    assert!(h.plat.guard_dropped.load(Ordering::SeqCst));
}

#[test]
fn shutdown_of_a_handle_that_never_started_is_a_no_op() {
    let h = hand(allowing_mail());
    h.handle.shutdown();
    assert_eq!(h.plat.start_count(), 0);
    assert_eq!(h.handle.status().availability, Availability::Stopped);
}

#[test]
fn a_stopped_handle_starts_afresh_with_a_new_epoch_and_a_clear_kill_flag() {
    let h = running(allowing_mail());
    let (epoch1, kill1) = lock(&h.plat.last_env).clone().unwrap();
    epoch1.bump();
    kill1.store(true, Ordering::SeqCst);
    h.handle.shutdown();

    let st = commands::set_enabled(&h.handle, true);
    assert_eq!(st.availability, Availability::Running);
    assert_eq!(h.plat.start_count(), 2);
    let (epoch2, kill2) = lock(&h.plat.last_env).clone().unwrap();
    assert_eq!(epoch2.current(), Epoch(0));
    assert!(!kill2.load(Ordering::SeqCst));
}

// ---------------------------------------------------------------------------
// atlas_command: typed text
// ---------------------------------------------------------------------------

#[test]
fn a_command_while_not_running_is_an_error_that_says_so() {
    let h = hand(allowing_mail());
    let e = commands::command(&h.handle, "click Reply").unwrap_err();
    assert!(e.contains("not running"), "{e}");
}

#[test]
fn empty_blank_and_oversized_commands_are_rejected_and_nothing_is_sent() {
    let h = running(allowing_mail());
    assert!(commands::command(&h.handle, "").is_err());
    assert!(commands::command(&h.handle, "   \n\t ").is_err());
    assert!(commands::command(&h.handle, &"a".repeat(MAX_TEXT_BYTES + 1)).is_err());
    // The limit is in bytes: 8193 two-byte chars are 16386 bytes but only 8193 chars.
    assert!(commands::command(&h.handle, &"é".repeat(MAX_TEXT_BYTES / 2 + 1)).is_err());

    // Barrier: a good command goes through, and it is the first and only thing the runtime saw.
    commands::command(&h.handle, "click Reply").expect("accepted");
    assert!(h.ui.wait_receipts(1), "{:?}", h.ui.all());
    assert_eq!(
        h.ui.on("transcript").len(),
        1,
        "the rejected texts never reached the runtime: {:?}",
        h.ui.all()
    );
}

#[test]
fn a_typed_click_is_performed_and_reported_verified_with_the_text_trimmed() {
    let h = running(allowing_mail());
    commands::command(&h.handle, "  click Reply  ").unwrap();
    assert!(h.ui.wait_receipts(1), "{:?}", h.ui.all());
    let r = h.ui.receipts();
    assert_eq!(r[0]["disposition"], "delivered_verified");
    let t = &h.ui.on("transcript")[0];
    assert_eq!(
        (t["text"].as_str(), t["stage"].as_str()),
        (Some("click Reply"), Some("typed"))
    );
    assert_eq!(h.plat.desk_log.perform_count(), 1);
    assert!(h.ui.wait_state("idle"));
    assert_eq!(commands::status(&h.handle).state, UiState::Idle);
}

#[test]
fn unicode_text_is_carried_through_unharmed() {
    let h = running(allowing_mail());
    commands::command(&h.handle, "click Répondre 🙂 日本語").unwrap();
    assert!(
        h.ui.wait_for(|e| e.iter().any(|(n, _)| n.ends_with("/transcript"))),
        "{:?}",
        h.ui.all()
    );
    let t = &h.ui.on("transcript")[0];
    assert_eq!(t["text"], "click Répondre 🙂 日本語");
}

// ---------------------------------------------------------------------------
// atlas_confirm_respond
// ---------------------------------------------------------------------------

fn ask_send(h: &Hand) -> String {
    commands::command(&h.handle, "click Send").unwrap();
    assert!(h.ui.wait_type("confirm"), "{:?}", h.ui.all());
    h.ui.on("confirm")[0]["id"].as_str().unwrap().to_string()
}

#[test]
fn deny_answers_true_sends_nothing_and_a_second_answer_is_false() {
    let h = running(allowing_mail());
    let id = ask_send(&h);
    assert!(commands::confirm_respond(&h.handle, &id, "deny"));
    assert!(h.ui.wait_receipts(1), "{:?}", h.ui.all());
    assert_eq!(h.ui.receipts()[0]["reason"], "denied");
    assert_eq!(h.plat.desk_log.perform_count(), 0, "Deny sends nothing");
    assert!(
        !commands::confirm_respond(&h.handle, &id, "once"),
        "already answered"
    );
    assert_eq!(h.plat.desk_log.perform_count(), 0);
}

#[test]
fn once_performs_after_the_sheet_is_approved() {
    let h = running(allowing_mail());
    let id = ask_send(&h);
    assert!(commands::confirm_respond(&h.handle, &id, "once"));
    assert!(h.ui.wait_receipts(1), "{:?}", h.ui.all());
    assert_eq!(h.plat.desk_log.perform_count(), 1);
    assert_eq!(h.ui.receipts()[0]["disposition"], "delivered_verified");
}

#[test]
fn a_bad_decision_or_an_unknown_id_answers_false_and_leaves_the_sheet_pending() {
    let h = running(allowing_mail());
    let id = ask_send(&h);
    for bad in [
        "yes", "ONCE", "Deny", "", " once", "once ", "allow", "approve",
    ] {
        assert!(
            !commands::confirm_respond(&h.handle, &id, bad),
            "decision {bad:?} must be refused"
        );
    }
    assert!(!commands::confirm_respond(&h.handle, "not-an-id", "once"));
    assert!(!commands::confirm_respond(&h.handle, "", "once"));
    assert_eq!(
        h.handle.pending_confirms(),
        vec![id.clone()],
        "the sheet is still waiting"
    );
    assert_eq!(h.plat.desk_log.perform_count(), 0);
    assert!(
        commands::confirm_respond(&h.handle, &id, "once"),
        "and a valid answer still works"
    );
    assert!(h.ui.wait_receipts(1));
    assert_eq!(h.plat.desk_log.perform_count(), 1);
}

#[test]
fn confirm_respond_with_nothing_running_is_false() {
    let h = hand(allowing_mail());
    assert!(!commands::confirm_respond(&h.handle, "c1", "once"));
}

// ---------------------------------------------------------------------------
// atlas_stop, atlas_reset, the kill switch through the cell
// ---------------------------------------------------------------------------

#[test]
fn stop_cancels_a_pending_sheet_and_the_handle_goes_idle() {
    let h = running(allowing_mail());
    let id = ask_send(&h);
    commands::stop(&h.handle);
    assert!(
        h.ui.wait_for(|e| e
            .iter()
            .any(|(_, v)| v["type"] == "confirm_closed" && v["outcome"] == "cancelled")),
        "{:?}",
        h.ui.all()
    );
    assert!(!commands::confirm_respond(&h.handle, &id, "once"));
    assert_eq!(h.plat.desk_log.perform_count(), 0);
    assert!(h.handle.is_running(), "stop ends the task, not the service");
}

#[test]
fn stop_and_reset_with_nothing_running_do_nothing_and_do_not_panic() {
    let h = hand(allowing_mail());
    commands::stop(&h.handle);
    commands::reset(&h.handle);
    assert_eq!(h.plat.start_count(), 0, "neither starts anything");
}

#[test]
fn a_kill_in_the_takeover_cell_is_reflected_and_reset_re_arms() {
    let h = running(allowing_mail());
    // The input tap thread published Esc-Esc; no signal was delivered. The next tick notices.
    h.env.cell.publish(true, true, h.env.now());
    // The tick timer runs on the injected clock; keep moving it until the loop has ticked (the loop
    // thread may not have finished its first pass yet).
    let end = Instant::now() + DEADLINE;
    while !h.ui.states().iter().any(|s| s == "killed") && Instant::now() < end {
        h.env.clock.advance(150);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(h.ui.wait_state("killed"), "{:?}", h.ui.all());
    assert_eq!(commands::status(&h.handle).state, UiState::Killed);
    let (_, kill) = lock(&h.plat.last_env).clone().unwrap();
    assert!(kill.load(Ordering::SeqCst));

    // A typed command while killed would re-arm by itself; this test pins the reset path.
    commands::reset(&h.handle);
    assert!(
        h.ui.wait_for(|e| e
            .iter()
            .rev()
            .find(|(n, _)| n.ends_with("/state"))
            .is_some_and(|(_, v)| v["state"] == "idle")),
        "{:?}",
        h.ui.all()
    );
    assert!(!kill.load(Ordering::SeqCst));
    assert_eq!(
        h.plat.desk_log.perform_count(),
        0,
        "a reset performs nothing by itself"
    );

    commands::command(&h.handle, "click Reply").unwrap();
    assert!(h.ui.wait_receipts(1), "{:?}", h.ui.all());
    assert_eq!(h.plat.desk_log.perform_count(), 1);
}

// ---------------------------------------------------------------------------
// Policy get / set
// ---------------------------------------------------------------------------

#[test]
fn policy_get_returns_the_stored_book() {
    let h = hand(allowing_mail());
    let p = commands::policy_get(&h.handle).unwrap();
    assert_eq!(p.status(MAIL_BUNDLE), AppStatus::Allowed);
}

#[test]
fn policy_set_allow_deny_ask_updates_the_book_and_persists_it() {
    let h = hand(AppPolicy::default());
    let p = commands::policy_set(&h.handle, "com.example.Notes", "allow").unwrap();
    assert_eq!(p.status("com.example.Notes"), AppStatus::Allowed);
    assert_eq!(
        lock(&h.saved).last().unwrap().status("com.example.Notes"),
        AppStatus::Allowed
    );

    let p = commands::policy_set(&h.handle, "com.example.Notes", "deny").unwrap();
    assert_eq!(p.status("com.example.Notes"), AppStatus::Denied);
    assert!(
        !p.allow.contains("com.example.Notes"),
        "an app is in one list only"
    );

    let p = commands::policy_set(&h.handle, "com.example.Notes", "ask").unwrap();
    assert_eq!(p.status("com.example.Notes"), AppStatus::Unknown);
    assert!(p.allow.is_empty() && p.deny.is_empty());
    assert_eq!(
        commands::policy_get(&h.handle).unwrap(),
        p,
        "get returns what set stored"
    );

    // Other apps are left alone.
    commands::policy_set(&h.handle, "a.one", "allow").unwrap();
    let p = commands::policy_set(&h.handle, "b.two", "deny").unwrap();
    assert_eq!(
        (p.status("a.one"), p.status("b.two")),
        (AppStatus::Allowed, AppStatus::Denied)
    );
}

#[test]
fn policy_set_rejects_a_bad_status_or_bundle_id_and_changes_nothing() {
    let h = hand(allowing_mail());
    let before = lock(&h.saved).len();
    for (bundle, status) in [
        (MAIL_BUNDLE, "ALLOW"),
        (MAIL_BUNDLE, "block"),
        (MAIL_BUNDLE, ""),
        ("", "allow"),
        ("   ", "deny"),
        ("\n", "ask"),
    ] {
        assert!(
            commands::policy_set(&h.handle, bundle, status).is_err(),
            "({bundle:?}, {status:?}) must be refused"
        );
    }
    assert_eq!(lock(&h.saved).len(), before, "nothing was written");
    assert_eq!(
        commands::policy_get(&h.handle).unwrap().status(MAIL_BUNDLE),
        AppStatus::Allowed
    );
}

#[test]
fn a_failing_store_makes_policy_set_an_error() {
    let env = Env::new();
    let plat = FakePlatform::new(env.clone());
    let mut store = RecordingStore::new(AppPolicy::default());
    store.fail = true;
    let handle = AtlasHandle::new(HandleConfig {
        platform: Box::new(PlatformRef(plat)),
        store: Box::new(store),
        ui: RecordingEmitter::new(None),
        clock: Arc::new(env.clock.clone()),
        own_pid: OWN_PID,
        loop_cfg: CFG,
    });
    assert!(commands::policy_set(&handle, MAIL_BUNDLE, "allow").is_err());
}

#[test]
fn a_policy_change_takes_effect_on_the_running_handle() {
    let h = running(allowing_mail());

    commands::policy_set(&h.handle, MAIL_BUNDLE, "deny").unwrap();
    commands::command(&h.handle, "click Reply").unwrap();
    assert!(h.ui.wait_receipts(1), "{:?}", h.ui.all());
    assert_eq!(h.ui.receipts()[0]["reason"], "blocked_denied_app");
    assert_eq!(h.plat.desk_log.perform_count(), 0);

    commands::policy_set(&h.handle, MAIL_BUNDLE, "ask").unwrap();
    commands::command(&h.handle, "click Send").unwrap();
    assert!(
        h.ui.wait_type("confirm"),
        "a consequential action in an app that is neither allowed nor denied asks: {:?}",
        h.ui.all()
    );
    commands::stop(&h.handle);

    commands::policy_set(&h.handle, MAIL_BUNDLE, "allow").unwrap();
    commands::command(&h.handle, "click Get Mail").unwrap();
    // Receipts so far: the denied click, the sheet cancelled by the stop, and now the delivered click.
    // (Waiting for 2 was satisfied by the stop's "cancelled" before the click had been performed.)
    assert!(h.ui.wait_receipts(3), "{:?}", h.ui.all());
    assert_eq!(h.plat.desk_log.perform_count(), 1);
}

// ---------------------------------------------------------------------------
// Persistence: <app data dir>/atlas-apps.json
// ---------------------------------------------------------------------------

#[test]
fn the_policy_file_lives_under_the_app_data_dir() {
    assert_eq!(POLICY_FILE, "atlas-apps.json");
    let dir = tempfile::tempdir().unwrap();
    let s = FilePolicyStore::new(dir.path());
    assert_eq!(s.path(), dir.path().join("atlas-apps.json"));
}

#[test]
fn a_missing_policy_file_loads_as_an_empty_policy() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        FilePolicyStore::new(dir.path()).load().unwrap(),
        AppPolicy::default()
    );
}

/// The list of the apps that Atlas must leave alone is lost: then it acts in no app, and says so.
#[test]
fn with_a_damaged_policy_file_atlas_does_not_start_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let file = FilePolicyStore::new(dir.path()).path();
    for junk in [
        "",
        "not json",
        "{\"deny\": 5}",
        "{\"deny\":[\"com.example.Bank\"",
    ] {
        std::fs::write(&file, junk).unwrap();
        assert!(FilePolicyStore::new(dir.path()).load().is_err(), "{junk:?}");
        let env = Env::new();
        let handle = AtlasHandle::new(HandleConfig {
            platform: Box::new(PlatformRef(FakePlatform::new(env.clone()))),
            store: Box::new(FilePolicyStore::new(dir.path())),
            ui: RecordingEmitter::new(None),
            clock: Arc::new(env.clock.clone()),
            own_pid: OWN_PID,
            loop_cfg: CFG,
        });
        let st = commands::set_enabled(&handle, true);
        assert_eq!(st.availability, Availability::Failed, "{junk:?}");
        assert!(st.reason.unwrap().contains("atlas-apps.json"), "{junk:?}");
        assert!(commands::policy_get(&handle).is_err());
        // Nothing overwrites what may still be read by a person.
        assert!(commands::policy_set(&handle, MAIL_BUNDLE, "deny").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), junk);
    }
}

/// What the pictures of the screen leave out follows the rules at once, and a file that got damaged frees no app.
#[test]
fn the_deny_list_of_the_pictures_is_the_one_in_force() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = FilePolicyStore::new(dir.path());
    let denied = deny_list(Arc::new(Mutex::new(Box::new(FilePolicyStore::new(
        dir.path(),
    )))));
    assert!(denied().is_empty());
    let mut p = AppPolicy::default();
    p.allow("com.example.Mail");
    p.deny("com.example.Bank");
    store.save(&p).unwrap();
    assert_eq!(denied(), ["com.example.Bank".to_string()].into());
    std::fs::write(store.path(), "not json").unwrap();
    assert_eq!(denied(), ["com.example.Bank".to_string()].into());
    store.save(&AppPolicy::default()).unwrap();
    assert!(denied().is_empty());
}

#[test]
fn a_saved_policy_round_trips_and_replaces_the_previous_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = FilePolicyStore::new(dir.path());
    let mut p = AppPolicy::default();
    p.allow("com.example.Mail");
    p.allow("com.example.Café 🙂");
    p.deny("com.example.Bank");
    s.save(&p).expect("save");
    assert_eq!(
        FilePolicyStore::new(dir.path()).load().unwrap(),
        p,
        "a fresh store reads it back"
    );

    let mut q = AppPolicy::default();
    q.deny("com.example.Mail");
    s.save(&q).expect("save again");
    assert_eq!(FilePolicyStore::new(dir.path()).load().unwrap(), q);
}

#[test]
fn saving_leaves_exactly_one_file_behind_and_valid_json() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = FilePolicyStore::new(dir.path());
    let mut p = AppPolicy::default();
    p.allow("a.b");
    s.save(&p).unwrap();
    s.save(&p).unwrap();
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["atlas-apps.json".to_string()],
        "no temp file survives an atomic write"
    );
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(s.path()).unwrap()).unwrap();
    assert_eq!(v["allow"], json!(["a.b"]));
}

#[test]
fn saving_into_a_missing_directory_is_an_error_not_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = FilePolicyStore::new(&dir.path().join("does").join("not").join("exist"));
    assert!(s.save(&AppPolicy::default()).is_err());
}

// ---------------------------------------------------------------------------
// Shutdown never waits for a desk call that does not return
// ---------------------------------------------------------------------------

/// Lets a stuck desk call go when the test ends, passed or failed, so no thread sleeps on.
struct ReleaseOnDrop(Arc<std::sync::atomic::AtomicBool>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Blocks like an app that never answers the Accessibility read or the click: it ignores the kill
/// flag and the epoch and comes back only when `release` is set (or after 10 s).
fn stuck(entered: Arc<std::sync::atomic::AtomicBool>, release: Arc<std::sync::atomic::AtomicBool>) {
    entered.store(true, Ordering::SeqCst);
    let end = Instant::now() + Duration::from_secs(10);
    while !release.load(Ordering::SeqCst) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn shutdown_does_not_wait_for_a_desk_call_that_never_returns_and_a_later_start_works() {
    for in_snapshot in [true, false] {
        let which = if in_snapshot { "snapshot" } else { "perform" };
        let h = hand(allowing_mail());
        let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _free = ReleaseOnDrop(release.clone());
        let (e2, r2) = (entered.clone(), release.clone());
        *lock(&h.plat.desk_tweak) = Some(Box::new(move |d: &mut FakeDeskPort| {
            if in_snapshot {
                d.before_snapshot = Some(Box::new(move || stuck(e2.clone(), r2.clone())));
            } else {
                d.before_perform = Some(Box::new(move |_| stuck(e2.clone(), r2.clone())));
            }
        }));
        commands::set_enabled(&h.handle, true);
        commands::command(&h.handle, "click Reply").unwrap();
        let end = Instant::now() + DEADLINE;
        while !entered.load(Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            entered.load(Ordering::SeqCst),
            "{which}: the desk call never started: {:?}",
            h.ui.all()
        );

        let t0 = Instant::now();
        h.handle.shutdown();
        let took = t0.elapsed();
        assert!(
            took < Duration::from_millis(1_500),
            "{which}: shutdown waited {took:?} for a call that does not return"
        );
        assert!(
            h.plat.guard_dropped.load(Ordering::SeqCst),
            "{which}: the tap, observer and line to the voice are released anyway"
        );
        assert!(!h.handle.is_running(), "{which}");
        assert!(!h.handle.send(Input::Stop), "{which}");
        let st = h.handle.status();
        assert_eq!(
            (st.availability, st.state),
            (Availability::Stopped, UiState::Idle),
            "{which}: {st:?}"
        );

        // The abandoned thread is still stuck; a new start must not care.
        lock(&h.plat.extra_sources).push(Box::new(ScriptedSource::new(vec![Input::Frontmost(
            mail_app(),
        )])));
        let st = commands::set_enabled(&h.handle, true);
        assert_eq!(st.availability, Availability::Running, "{which}: {st:?}");
        assert_eq!(h.plat.start_count(), 2, "{which}");
        commands::command(&h.handle, "click Reply").unwrap();
        assert!(
            h.ui.wait_receipts(1),
            "{which}: the new run never answered: {:?}",
            h.ui.all()
        );
        assert_eq!(
            h.ui.receipts()[0]["disposition"],
            "delivered_verified",
            "{which}"
        );
    }
}

// ---------------------------------------------------------------------------
// Switching Atlas off stops a running service
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Switching Atlas off also hides the overlay windows (HUD pill, outline)
// ---------------------------------------------------------------------------

/// Records activate/deactivate; the rest of the host is not touched by these paths.
#[derive(Default)]
struct HostLog(Mutex<Vec<&'static str>>);

impl HostLog {
    fn calls(&self) -> Vec<&'static str> {
        self.0.lock().unwrap().clone()
    }
}

impl super::overlay::OverlayHost for HostLog {
    fn activate(&self) {
        self.0.lock().unwrap().push("activate");
    }
    fn deactivate(&self) {
        self.0.lock().unwrap().push("deactivate");
    }
    fn hud(&self, _mode: super::overlay::HudMode) {}
    fn highlight(&self, _rect: &super::model::Rect) -> Option<super::model::Rect> {
        None
    }
    fn highlight_hide(&self) {}
}

#[test]
fn set_enabled_syncs_the_windows() {
    let h = hand(allowing_mail());
    let host = HostLog::default();
    let st = commands::set_enabled_synced(&h.handle, &host, true, By::Window);
    assert_eq!(st.availability, Availability::Running);
    assert_eq!(host.calls(), vec!["activate"]);

    commands::set_enabled_synced(&h.handle, &host, false, By::Pill);
    assert_eq!(
        host.calls(),
        vec!["activate", "deactivate"],
        "disabling hides the windows"
    );
}

#[test]
fn the_log_says_who_switched_atlas_and_only_when_that_changed_something() {
    let h = hand(allowing_mail());
    let host = HostLog::default();
    let _ = logfile::seen();
    for (on, by) in [
        (true, By::Launch),
        (true, By::Window),
        (false, By::Pill),
        (false, By::MenuBar),
    ] {
        commands::set_enabled_synced(&h.handle, &host, on, by);
    }
    let said: Vec<String> = (logfile::seen().into_iter())
        .filter(|l| l.contains("switched"))
        .collect();
    assert_eq!(
        said,
        [
            "[atlas] switched on by=Launch now=Running",
            "[atlas] switched off by=Pill now=Stopped"
        ]
    );
}

#[test]
fn switched_off_is_off_also_when_atlas_could_not_start() {
    let h = hand(allowing_mail());
    *lock(&h.plat.fail) = Some(StartError::NeedsPermission("Allow it.".into()));
    let host = HostLog::default();
    let st = commands::set_enabled_synced(&h.handle, &host, true, By::Window);
    assert_eq!(st.availability, Availability::NeedsPermission);
    let st = commands::set_enabled_synced(&h.handle, &host, false, By::Window);
    assert_eq!((st.availability, st.reason), (Availability::Stopped, None));
}

// ---------------------------------------------------------------------------
// The first-run permission card opens the right System Settings pane.
// `privacy_url(pane)` is pure; `open_privacy(pane, open)` hands the URL to `open` (production: the
// `open` program) and, for a pane that is not one of the two below, returns `Err` without calling it.
// ---------------------------------------------------------------------------

#[test]
fn the_two_panes_have_their_system_settings_urls() {
    assert_eq!(
        commands::privacy_url("accessibility"),
        Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
    );
    assert_eq!(
        commands::privacy_url("screen_recording"),
        Some("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
    );
}

#[test]
fn any_other_pane_has_no_url() {
    for bad in [
        "",
        " ",
        "Accessibility",
        "SCREEN_RECORDING",
        "screen-recording",
        "screen recording",
        " accessibility",
        "accessibility ",
        "accessibility\n",
        "Microphone",
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        "https://example.com",
        "accessibility; open /bin/sh",
        "../../etc/passwd",
        "accessibility\0",
        "é",
    ] {
        assert_eq!(commands::privacy_url(bad), None, "{bad:?}");
    }
}

#[test]
fn opening_a_pane_hands_over_its_url_once_and_an_unknown_pane_spawns_nothing() {
    let mut opened: Vec<String> = Vec::new();
    commands::open_privacy("screen_recording", |u| {
        opened.push(u.to_string());
        Ok(())
    })
    .unwrap();
    assert_eq!(
        opened,
        vec!["x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"]
    );

    let mut called = false;
    let err = commands::open_privacy("calendar", |_| {
        called = true;
        Ok(())
    })
    .unwrap_err();
    assert!(!called, "nothing is spawned for an unknown pane");
    assert!(!err.is_empty());

    // A failing opener is an error for the caller, not a panic.
    let err = commands::open_privacy("accessibility", |_| Err("no such program".to_string()))
        .unwrap_err();
    assert!(err.contains("no such program"), "{err}");
}

// ---------------------------------------------------------------------------
// The sound player the platform builds (`Parts::earcon`) is the executor's.
// ---------------------------------------------------------------------------

#[test]
fn the_platforms_sound_player_is_handed_to_the_executor() {
    use super::earcon::Earcon;
    let h = hand(allowing_mail());
    let played: Arc<Mutex<Vec<Earcon>>> = Arc::new(Mutex::new(Vec::new()));
    let p = played.clone();
    *lock(&h.plat.earcon) = Some(Box::new(move |e| p.lock().unwrap().push(e)));
    commands::set_enabled(&h.handle, true);
    commands::command(&h.handle, "click Reply").unwrap();
    let end = Instant::now() + DEADLINE;
    while !played.lock().unwrap().contains(&Earcon::Done) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        played.lock().unwrap().contains(&Earcon::Done),
        "the finished command never played its sound: {:?} {:?}",
        played.lock().unwrap(),
        h.ui.all()
    );
}

// ---------------------------------------------------------------------------
// The Atlas settings commands.
//   `settings_get(dir)`: what `settings::load(dir)` says.
//   `settings_set(h, dir, patch)`: `settings::apply_patch` (JSON object text of the keys to change, see
//   `settings_tests.rs`); an `Err` changes nothing anywhere. Otherwise the file is written, the handle
//   remembers the settings (`AtlasHandle::settings()`, `apply_settings`: used by every later start) and,
//   while a run is up, they are queued to its loop as `Command::Settings`. Not gated by the `atlas`
//   flag: the Settings screen can be used with Atlas off.
// ---------------------------------------------------------------------------

use super::settings::AtlasSettings;

fn voice_final(session: u64, text: &str) -> Input {
    Input::Voice(crate::atlas::speech::SpeechEvent::Final {
        session,
        seq: 1,
        ts_ms: 0,
        text: text.into(),
        stop_to_text_ms: None,
    })
}

#[test]
fn settings_get_is_the_default_without_a_file_and_the_file_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        commands::settings_get(dir.path()),
        AtlasSettings {
            name_required: false,
            sounds: true
        }
    );
    std::fs::write(
        dir.path().join(crate::atlas::usage::SETTINGS_FILE),
        r#"{"name_required":true,"sounds":true,"planner":"claude:haiku"}"#,
    )
    .unwrap();
    assert_eq!(
        commands::settings_get(dir.path()),
        AtlasSettings {
            name_required: true,
            sounds: true
        }
    );
}

#[test]
fn settings_set_writes_the_file_keeps_the_planner_keys_and_answers_with_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(crate::atlas::usage::SETTINGS_FILE);
    std::fs::write(&file, r#"{"planner":"claude:haiku","planner_daily_cap":5}"#).unwrap();
    let h = hand(allowing_mail());
    let got = commands::settings_set(&h.handle, dir.path(), r#"{"name_required":true}"#).unwrap();
    assert_eq!(
        got,
        AtlasSettings {
            name_required: true,
            sounds: true
        }
    );
    assert_eq!(commands::settings_get(dir.path()), got);
    assert_eq!(h.handle.settings(), got, "the handle remembers it");
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        on_disk,
        json!({"planner":"claude:haiku","planner_daily_cap":5,"name_required":true})
    );
}

#[test]
fn a_refused_patch_changes_nothing_not_the_file_not_the_handle_not_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(crate::atlas::usage::SETTINGS_FILE);
    let original = r#"{"sounds": true}"#;
    std::fs::write(&file, original).unwrap();
    let h = running(allowing_mail());
    for bad in ["not json", "[]", r#"{"name_required":"yes"}"#, ""] {
        assert!(
            commands::settings_set(&h.handle, dir.path(), bad).is_err(),
            "{bad:?}"
        );
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    assert_eq!(h.handle.settings(), AtlasSettings::default());
    // The running loop still takes unaddressed voice: all three run.
    use crate::atlas::model::NodeId;
    assert_eq!(
        name_probe(&h, 3),
        vec![Some(NodeId(1)), Some(NodeId(2)), Some(NodeId(1))]
    );
}

#[test]
fn settings_set_reaches_a_running_loop() {
    let dir = tempfile::tempdir().unwrap();
    let h = running(allowing_mail());
    commands::settings_set(&h.handle, dir.path(), r#"{"name_required":true}"#).unwrap();
    assert_eq!(name_probe(&h, 2), name_required_targets());
}

/// What a loop that requires the name performs for `name_probe`: the addressed Reply, then the typed
/// barrier (Get Mail), and not the unaddressed Get Mail before them.
fn name_required_targets() -> Vec<Option<crate::atlas::model::NodeId>> {
    use crate::atlas::model::NodeId;
    vec![Some(NodeId(2)), Some(NodeId(1))]
}

/// Through a running handle: unaddressed voice ("click Get Mail"), addressed voice ("Atlas, click Reply"),
/// then a typed command as a barrier (typed commands never need the name). Everything is handled in that
/// order by the one loop thread, so once the barrier's receipt is in, nothing else is still to come.
/// Waits for `expected` receipts (2 with the name required, 3 without) and returns the targets performed
/// by this probe.
fn name_probe(h: &Hand, expected: usize) -> Vec<Option<crate::atlas::model::NodeId>> {
    let (performed, receipts) = (h.plat.desk_log.perform_count(), h.ui.receipts().len());
    h.handle.send(voice_final(1, "click Get Mail"));
    h.handle.send(voice_final(2, "Atlas, click Reply"));
    commands::command(&h.handle, "click Get Mail").unwrap();
    assert!(h.ui.wait_receipts(receipts + expected), "{:?}", h.ui.all());
    lock(&h.plat.desk_log.performs)
        .iter()
        .skip(performed)
        .map(|p| p.action.target)
        .collect()
}

#[test]
fn settings_made_before_a_start_are_in_force_when_it_starts() {
    let dir = tempfile::tempdir().unwrap();
    let h = hand(allowing_mail());
    commands::settings_set(&h.handle, dir.path(), r#"{"name_required":true}"#).unwrap();
    commands::set_enabled(&h.handle, true);
    assert_eq!(name_probe(&h, 2), name_required_targets());
}

#[test]
fn apply_settings_alone_is_enough_for_the_next_start_and_survives_a_restart() {
    let h = hand(allowing_mail());
    assert_eq!(h.handle.settings(), AtlasSettings::default());
    h.handle.apply_settings(AtlasSettings {
        name_required: true,
        sounds: true,
    });
    for round in 0..2 {
        if round > 0 {
            // The platform hands its sources to one start only; a second run needs its own.
            lock(&h.plat.extra_sources).push(Box::new(ScriptedSource::new(vec![
                Input::Frontmost(mail_app()),
            ])));
        }
        commands::set_enabled(&h.handle, true);
        assert_eq!(name_probe(&h, 2), name_required_targets(), "round {round}");
        commands::set_enabled(&h.handle, false);
    }
}

#[test]
fn the_sounds_setting_reaches_the_executors_player() {
    use super::earcon::Earcon;
    let dir = tempfile::tempdir().unwrap();
    let h = hand(allowing_mail());
    let played: Arc<Mutex<Vec<Earcon>>> = Arc::new(Mutex::new(Vec::new()));
    let p = played.clone();
    *lock(&h.plat.earcon) = Some(Box::new(move |e| p.lock().unwrap().push(e)));
    commands::settings_set(&h.handle, dir.path(), r#"{"sounds":false}"#).unwrap();
    commands::set_enabled(&h.handle, true);
    commands::command(&h.handle, "click Reply").unwrap();
    commands::command(&h.handle, "click Get Mail").unwrap();
    assert!(h.ui.wait_receipts(2), "{:?}", h.ui.all());
    commands::settings_set(&h.handle, dir.path(), r#"{"sounds":true}"#).unwrap();
    commands::command(&h.handle, "click Reply").unwrap();
    let end = Instant::now() + DEADLINE;
    while played.lock().unwrap().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        *played.lock().unwrap(),
        vec![Earcon::Done],
        "silent while off, one Done once on again: {:?}",
        h.ui.all()
    );
}

#[test]
fn settings_commands_work_with_the_flag_off_and_nothing_running() {
    let dir = tempfile::tempdir().unwrap();
    let h = hand(allowing_mail());
    assert!(!h.handle.is_running());
    let got = commands::settings_set(&h.handle, dir.path(), r#"{"sounds":false}"#).unwrap();
    assert!(!got.sounds);
    assert!(!h.handle.is_running(), "setting a setting starts nothing");
    assert_eq!(h.plat.start_count(), 0);
}

// ---- The voice forwarder's flag ----------------------------------------------------------
//
// `StartEnv.name_required: Arc<AtomicBool>` is the flag a platform hands to `forward_voice_with`. It is
// owned by the `AtlasHandle` (one cell for the handle's life, the same one at every start), holds the
// handle's `settings().name_required` at the time of a start, and is written by `apply_settings` /
// `settings_set` ON THE CALLING THREAD, at once: not through the loop's queue (the loop may be inside a
// long perform, and the forwarder reads the flag on the voice thread).

fn env_flag(h: &Hand) -> Arc<std::sync::atomic::AtomicBool> {
    lock(&h.plat.name_required_flag)
        .clone()
        .expect("the platform was started and saw the flag")
}

#[test]
fn a_start_hands_the_platform_the_current_name_required_flag() {
    let h = hand(allowing_mail());
    h.handle.apply_settings(AtlasSettings {
        name_required: true,
        sounds: true,
    });
    commands::set_enabled(&h.handle, true);
    assert!(env_flag(&h).load(Ordering::SeqCst), "set before the start");
    commands::set_enabled(&h.handle, false);

    let h = hand(allowing_mail());
    commands::set_enabled(&h.handle, true);
    assert!(
        !env_flag(&h).load(Ordering::SeqCst),
        "the default: the name is not required"
    );
}

#[test]
fn settings_set_flips_the_flag_at_once_while_running() {
    let dir = tempfile::tempdir().unwrap();
    let h = hand(allowing_mail());
    commands::set_enabled(&h.handle, true);
    let flag = env_flag(&h);
    assert!(!flag.load(Ordering::SeqCst));

    commands::settings_set(&h.handle, dir.path(), r#"{"name_required":true}"#).unwrap();
    assert!(
        flag.load(Ordering::SeqCst),
        "visible to the voice thread the moment the call returns"
    );
    commands::settings_set(&h.handle, dir.path(), r#"{"sounds":false}"#).unwrap();
    assert!(flag.load(Ordering::SeqCst), "another key leaves it alone");
    commands::settings_set(&h.handle, dir.path(), r#"{"name_required":false}"#).unwrap();
    assert!(!flag.load(Ordering::SeqCst));
}

#[test]
fn the_flag_is_not_queued_behind_a_busy_loop() {
    // The loop thread is parked inside a long perform; the flag must still change at once.
    // A source that parks the loop thread in `poll` until released.
    struct Park(Option<std::sync::mpsc::Receiver<()>>);
    impl InputSource for Park {
        fn poll(&mut self) -> Vec<Input> {
            if let Some(rx) = self.0.take() {
                let _ = rx.recv_timeout(DEADLINE);
            }
            Vec::new()
        }
    }
    let (release, parked) = std::sync::mpsc::channel::<()>();
    let h = hand(allowing_mail());
    lock(&h.plat.extra_sources).push(Box::new(Park(Some(parked))));
    commands::set_enabled(&h.handle, true);
    let flag = env_flag(&h);
    // Give the loop thread time to enter the parked poll.
    std::thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    h.handle.apply_settings(AtlasSettings {
        name_required: true,
        sounds: true,
    });
    assert!(
        flag.load(Ordering::SeqCst),
        "set on the calling thread, not by the parked loop"
    );
    assert!(started.elapsed() < DEADLINE / 2, "never waits for the loop");
    let _ = release.send(());
}

#[test]
fn a_refused_patch_leaves_the_flag_alone() {
    let dir = tempfile::tempdir().unwrap();
    let h = hand(allowing_mail());
    commands::set_enabled(&h.handle, true);
    let flag = env_flag(&h);
    commands::settings_set(&h.handle, dir.path(), r#"{"name_required":true}"#).unwrap();
    assert!(commands::settings_set(&h.handle, dir.path(), r#"{"name_required":"yes"}"#).is_err());
    assert!(
        flag.load(Ordering::SeqCst),
        "the refused patch changed nothing"
    );
}

#[test]
fn a_restart_keeps_the_setting_in_the_new_runs_flag() {
    let h = hand(allowing_mail());
    h.handle.apply_settings(AtlasSettings {
        name_required: true,
        sounds: true,
    });
    for round in 0..2 {
        if round > 0 {
            lock(&h.plat.extra_sources).push(Box::new(ScriptedSource::new(vec![
                Input::Frontmost(mail_app()),
            ])));
        }
        commands::set_enabled(&h.handle, true);
        assert!(env_flag(&h).load(Ordering::SeqCst), "round {round}");
        commands::set_enabled(&h.handle, false);
    }
}

// ---------------------------------------------------------------------------
// Atlas selectable planner models: the planner get/set handlers. `atlas_settings_get/set` keep
// owning only `name_required`/`sounds`; the planner has its own pair of commands.
// ---------------------------------------------------------------------------

#[test]
fn planner_get_is_the_default_without_a_file_and_the_file_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(commands::planner_get(dir.path()).planner, "none");
    assert_eq!(commands::planner_get(dir.path()).effort, "low");
    assert_eq!(
        serde_json::to_value(commands::planner_get(dir.path())).unwrap(),
        json!({"planner": "none", "effort": "low", "local_url": null}),
        "what the window gets"
    );
    std::fs::write(
        dir.path().join(crate::atlas::usage::SETTINGS_FILE),
        r#"{"planner":"local:qwen","local_url":"http://127.0.0.1:9000/v1","name_required":true}"#,
    )
    .unwrap();
    let got = commands::planner_get(dir.path());
    assert_eq!(got.planner, "local:qwen");
    assert_eq!(got.local_url.as_deref(), Some("http://127.0.0.1:9000/v1"));
    std::fs::write(
        dir.path().join(crate::atlas::usage::SETTINGS_FILE),
        r#"{"planner":"claude"}"#,
    )
    .unwrap();
    assert_eq!(commands::planner_get(dir.path()).planner, "claude:sonnet");
}

#[test]
fn planner_set_writes_the_file_and_returns_the_planner_now_in_force() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(crate::atlas::usage::SETTINGS_FILE);
    std::fs::write(
        &file,
        r#"{"name_required":true,"sounds":false,"planner":"claude:sonnet","planner_daily_cap":5}"#,
    )
    .unwrap();
    let got = commands::planner_set(dir.path(), "claude:haiku", None, None).unwrap();
    assert_eq!(got.planner, "claude:haiku");
    assert_eq!(got.effort, "low");
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        on_disk,
        json!({
            "name_required": true,
            "sounds": false,
            "planner": "claude:haiku",
            "planner_daily_cap": 5
        })
    );
    assert_eq!(commands::planner_get(dir.path()).planner, "claude:haiku");

    let got = commands::planner_set(
        dir.path(),
        "local:qwen-vl",
        Some("http://127.0.0.1:9000/v1"),
        Some("high"),
    )
    .unwrap();
    assert_eq!(got.planner, "local:qwen-vl");
    assert_eq!(got.effort, "high");
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(on_disk["planner"], "local:qwen-vl");
    assert_eq!(on_disk["local_url"], "http://127.0.0.1:9000/v1");
    assert_eq!(on_disk["name_required"], true);
    assert_eq!(on_disk["sounds"], false);
    assert_eq!(on_disk["planner_daily_cap"], 5);
    assert_eq!(on_disk["planner_effort"], "high");
    assert_eq!(commands::planner_get(dir.path()).effort, "high");
}

#[test]
fn a_refused_planner_set_leaves_the_file_alone() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(crate::atlas::usage::SETTINGS_FILE);
    let original = r#"{"planner":"claude:haiku","sounds":false}"#;
    std::fs::write(&file, original).unwrap();
    for bad in ["gpt:4", "claude:", "", "other", "other:", "other:glm-5.3"] {
        assert!(
            commands::planner_set(dir.path(), bad, None, None).is_err(),
            "{bad:?}"
        );
    }
    assert!(
        commands::planner_set(dir.path(), "local:qwen", Some("file:///etc/passwd"), None).is_err()
    );
    assert!(commands::planner_set(dir.path(), "claude:haiku", None, Some("extreme")).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);

    std::fs::write(&file, "not json").unwrap();
    assert!(commands::planner_set(dir.path(), "claude:opus", None, None).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "not json");
}

// ---------------------------------------------------------------------------
// The windows never wait for the engine
// ---------------------------------------------------------------------------
//
// The commands of the windows, the menu bar and the shortcut run on the main thread. Starting and stopping the engine
// waits for other threads, so nothing that runs on the main thread may wait for a start or a stop.

/// A platform whose start, and whose last part when it goes, take until they are let go.
struct Slow {
    inner: PlatformRef,
    start: Arc<Mutex<()>>,
    end: Arc<Mutex<()>>,
}

struct GoesSlowly(Arc<Mutex<()>>);

impl Drop for GoesSlowly {
    fn drop(&mut self) {
        drop(lock(&self.0));
    }
}

impl super::Platform for Slow {
    fn start(&self, env: &super::StartEnv) -> Result<super::Parts, StartError> {
        drop(lock(&self.start));
        let mut parts = self.inner.start(env)?;
        parts.guards.push(Box::new(GoesSlowly(self.end.clone())));
        Ok(parts)
    }
}

/// What the main thread asks of the engine, on a thread that may be left behind.
fn answers_at_once(h: &Arc<AtlasHandle>, when: &str) -> AtlasStatus {
    let (tx, rx) = channel();
    let h = h.clone();
    std::thread::spawn(move || {
        commands::stop(&h);
        commands::reset(&h);
        let _ = commands::command(&h, "click Reply");
        commands::confirm_respond(&h, "r1", "once");
        h.apply_settings(h.settings());
        h.set_policy(allowing_mail()).unwrap();
        h.is_running();
        let _ = tx.send(commands::status(&h));
    });
    rx.recv_timeout(Duration::from_secs(3))
        .unwrap_or_else(|_| panic!("{when}: the main thread hangs"))
}

#[test]
fn while_the_engine_starts_or_stops_the_main_thread_gets_its_answers() {
    let (start, end) = (Arc::new(Mutex::new(())), Arc::new(Mutex::new(())));
    let env = Env::new();
    let h = Arc::new(AtlasHandle::new(HandleConfig {
        platform: Box::new(Slow {
            inner: PlatformRef(FakePlatform::new(env.clone())),
            start: start.clone(),
            end: end.clone(),
        }),
        store: Box::new(RecordingStore::new(allowing_mail())),
        ui: RecordingEmitter::new(None),
        clock: Arc::new(env.clock.clone()),
        own_pid: OWN_PID,
        loop_cfg: CFG,
    }));
    for (gate, on, after) in [
        (&start, true, Availability::Running),
        (&end, false, Availability::Stopped),
    ] {
        let held = lock(gate);
        let it = h.clone();
        let switching = std::thread::spawn(move || commands::set_enabled(&it, on));
        // Until it waits in the middle of it.
        std::thread::sleep(Duration::from_millis(200));
        let st = answers_at_once(&h, if on { "start" } else { "stop" });
        assert_eq!(st.availability, Availability::Stopped);
        drop(held);
        assert_eq!(switching.join().unwrap().availability, after);
    }
}

/// What the user changes while the engine starts holds for that start too.
#[test]
fn settings_and_apps_that_change_during_a_start_reach_the_new_engine() {
    let start = Arc::new(Mutex::new(()));
    let env = Env::new();
    let inner = FakePlatform::new(env.clone());
    lock(&inner.extra_sources).push(Box::new(ScriptedSource::new(vec![Input::Frontmost(
        mail_app(),
    )])));
    let h = Arc::new(AtlasHandle::new(HandleConfig {
        platform: Box::new(Slow {
            inner: PlatformRef(inner.clone()),
            start: start.clone(),
            end: Arc::default(),
        }),
        store: Box::new(RecordingStore::new(allowing_mail())),
        ui: RecordingEmitter::new(None),
        clock: Arc::new(env.clock.clone()),
        own_pid: OWN_PID,
        loop_cfg: CFG,
    }));
    let held = lock(&start);
    let it = h.clone();
    let switching = std::thread::spawn(move || it.start());
    std::thread::sleep(Duration::from_millis(100));
    commands::policy_set(&h, MAIL_BUNDLE, "deny").unwrap();
    drop(held);
    switching.join().unwrap();
    commands::command(&h, "click Reply").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(inner.desk_log.perform_count(), 0, "the app was denied");
    h.shutdown();
}

/// The Stop button and the menu bar: an action that is under way (a long text being typed) ends at its next gate, which
/// reads the epoch.
#[test]
fn a_stop_ends_the_action_that_is_under_way() {
    let h = hand(allowing_mail());
    let (began_tx, began) = channel();
    let plat = h.plat.clone();
    let went_on = Arc::new(AtomicBool::new(false));
    let w = went_on.clone();
    *lock(&h.plat.desk_tweak) = Some(Box::new(move |desk| {
        desk.before_perform = Some(Box::new(move |_| {
            let epoch = lock(&plat.last_env).as_ref().unwrap().0.clone();
            let at = epoch.current();
            let _ = began_tx.send(());
            let end = Instant::now() + Duration::from_secs(3);
            while epoch.current() == at {
                if Instant::now() > end {
                    w.store(true, Ordering::SeqCst);
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }));
    }));
    commands::set_enabled(&h.handle, true);
    commands::command(&h.handle, "click Reply").unwrap();
    began
        .recv_timeout(Duration::from_secs(5))
        .expect("the click is under way");
    commands::stop(&h.handle);
    let end = Instant::now() + Duration::from_secs(5);
    while commands::status(&h.handle).state != UiState::Idle {
        assert!(Instant::now() < end, "it does not come to rest");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!went_on.load(Ordering::SeqCst), "the action went on");
}

/// A command without `async` runs on the main thread. Those here only take locks that nobody holds while waiting: the
/// line to the engine (`AtlasHandle::live`), the files of the settings. A new one is async, or has a reason.
#[test]
fn only_known_commands_run_on_the_main_thread() {
    const ON_MAIN: [&str; 20] = [
        // They belong to the windows, whose calls must stay in order.
        "atlas_hud_set_mode",
        "atlas_highlight_hide",
        "atlas_scene_hide",
        "atlas_scene_layout",
        "atlas_hud_pill",
        "atlas_hud_drag",
        "atlas_hud_reset",
        // In the order they were given.
        "atlas_status",
        "atlas_command",
        "atlas_confirm_respond",
        "atlas_stop",
        "atlas_reset",
        // One after the other, as they change the same files.
        "atlas_settings_get",
        "atlas_settings_set",
        "atlas_planner_get",
        "atlas_planner_set",
        "atlas_policy_get",
        "atlas_policy_set",
        // Nothing to wait for.
        "app_info",
        "app_credits",
    ];
    let mut found = Vec::new();
    for source in [include_str!("commands.rs"), include_str!("../app.rs")] {
        for part in source.split("\n#[tauri::command").skip(1) {
            if part.starts_with("(async") {
                continue;
            }
            let name = part.split("pub fn ").nth(1).unwrap();
            found.push(name.split('(').next().unwrap());
        }
    }
    found.sort_unstable();
    let mut known = ON_MAIN;
    known.sort_unstable();
    assert_eq!(found, known);
    // And the lock that is held while threads are waited for is taken by the start and the stop alone.
    let handle = include_str!("mod.rs");
    assert_eq!(handle.matches("self.switching()").count(), 2);
}
