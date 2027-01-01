// Apps that are not looked at and not touched: those the user has denied, and Atlas itself.

use super::*;

fn denying(bundle: &str) -> AppPolicy {
    let mut p = AppPolicy::default();
    p.deny(bundle);
    p
}

fn own_app() -> AppRef {
    AppRef {
        pid: OWN_PID,
        bundle_id: "io.github.xyrod6.atlas".into(),
        name: "Atlas".into(),
    }
}

/// Mail was in front, then a window of Atlas came to the front.
fn atlas_over_mail() -> Sim {
    let mut s = Sim::new();
    s.step(Input::Frontmost(own_app()));
    s.step(Input::BehindOwn(mail_app()));
    s
}

/// Nothing of the screen is read, and no planner hears of it.
fn assert_not_looked_at(fx: &[Effect]) {
    let looks = fx.iter().find(|e| {
        matches!(
            e,
            Effect::TakeSnapshot { .. }
                | Effect::ReadPoint { .. }
                | Effect::Speculate(_)
                | Effect::StartPlanner(_)
        )
    });
    assert!(looks.is_none(), "{looks:?}");
    assert!(!has_perform(fx), "{fx:?}");
}

const OWN_WINDOW: &str = "I don't act on my own windows. Click the app you want, then ask again.";

#[test]
fn a_denied_app_is_not_looked_at_whatever_is_said() {
    for words in [
        "click Reply",
        "type hello",
        "what does this mail say",
        "answer this and then delete it",
    ] {
        let mut s = Sim::with_policy(denying(MAIL_BUNDLE));
        let mut fx = s.step(speech_start(1));
        fx.extend(s.step(partial(1, 1, words, " and")));
        s.advance(4_000);
        fx.extend(s.step(partial(1, 2, words, " and then")));
        fx.extend(s.step(Input::Tick));
        assert_not_looked_at(&fx);
        let fx = s.step(final_text(1, 3, words));
        assert_not_looked_at(&fx);
        one_not_delivered(&fx, "blocked_denied_app");
        assert_eq!(says(&fx), error(DENIED_APP), "{words}");
        assert_eq!(last_state(&fx), Some(UiState::Idle), "{words}: {fx:?}");
    }
}

#[test]
fn another_app_can_be_opened_from_a_denied_one() {
    let mut s = Sim::with_policy(denying(MAIL_BUNDLE));
    let fx = s.text("open Notes");
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    let opened = performs(&fx);
    assert_eq!(opened.len(), 1, "{fx:?}");
    assert_eq!(opened[0].action.action, Action::OpenApp("Notes".into()));
}

#[test]
fn a_task_ends_when_a_denied_app_comes_to_the_front() {
    let mut s = Sim::with_policy(denying(&other_app().bundle_id));
    let pe = planner_task(&mut s);
    s.step(Input::Frontmost(other_app()));
    let fx = s.step(Input::PlannerReplan { epoch: pe });
    assert_not_looked_at(&fx);
    assert!(has_cancel_planner(&fx), "{fx:?}");
    one_not_delivered(&fx, "blocked_denied_app");
    assert_eq!(says(&fx), error(DENIED_APP));
    assert_eq!(last_state(&fx), Some(UiState::Idle));
}

#[test]
fn an_app_denied_while_a_task_runs_in_it_is_not_looked_at_again() {
    let mut s = Sim::new();
    let pe = planner_task(&mut s);
    let fx = s.step(Input::PlannerReplan { epoch: pe });
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    s.rt.set_policy(denying(MAIL_BUNDLE));
    // The reading was asked for before, and comes after.
    let fx = s.snap();
    assert_not_looked_at(&fx);
    assert!(has_cancel_planner(&fx), "{fx:?}");
    one_not_delivered(&fx, "blocked_denied_app");
}

#[test]
fn an_approved_action_is_not_done_in_an_app_denied_since() {
    let mut s = Sim::new();
    let req = s.run_to_ask("click Send");
    s.rt.set_policy(denying(MAIL_BUNDLE));
    s.advance(20_000);
    let fx = s.confirm(&req.id, ConfirmAnswer::Once);
    assert_not_looked_at(&fx);
    one_not_delivered(&fx, "blocked_denied_app");
}

#[test]
fn while_atlas_is_in_front_a_command_is_about_the_app_behind_it() {
    let mut s = atlas_over_mail();
    let fx = say(&mut s, 1, "click Reply");
    let pids: Vec<i32> = snapshot_requests(&fx).iter().map(|a| a.pid).collect();
    assert!(
        !pids.is_empty() && pids.iter().all(|p| *p == MAIL_PID),
        "{fx:?}"
    );
    let fx = s.snap();
    assert_eq!(performs(&fx)[0].action.pid, MAIL_PID, "{fx:?}");
}

#[test]
fn atlas_itself_is_never_looked_at_or_acted_on() {
    for words in ["click Allow", "type yes", "press return", "what is here"] {
        let mut s = Sim::new();
        // Nobody knows which app is behind.
        s.step(Input::Frontmost(own_app()));
        let fx = say(&mut s, 1, words);
        assert_not_looked_at(&fx);
        one_not_delivered(&fx, "blocked_own_process");
        assert_eq!(says(&fx), error(OWN_WINDOW), "{words}");
    }
}

/// A planner names an element of Atlas' window (the question that waits for the user, a switch of the settings).
#[test]
fn no_line_of_a_planner_reaches_atlas_itself() {
    for action in [
        Action::Press,
        Action::Key(combo("return", false)),
        Action::TypeText("yes".into()),
    ] {
        let mut s = Sim::new();
        let pe = planner_task(&mut s);
        let mut a = ra(action.clone(), Some(NodeId(1)));
        a.pid = OWN_PID;
        let view = s.desk.snapshot(s.now);
        let mut fx = s.action_in(&view, a, pe);
        if !snapshot_requests(&fx).is_empty() {
            fx.extend(s.snap());
        }
        assert!(!has_perform(&fx), "{action:?}: {fx:?}");
        assert!(asks(&fx).is_empty(), "{action:?}: {fx:?}");
        assert_eq!(receipts(&fx).len(), 1, "{action:?}: {fx:?}");
    }
}

#[test]
fn another_app_can_be_opened_while_atlas_is_in_front() {
    let mut s = Sim::new();
    s.step(Input::Frontmost(own_app()));
    let fx = say(&mut s, 1, "open Notes");
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn the_app_behind_is_forgotten_when_it_quits() {
    let mut s = atlas_over_mail();
    assert!(s.step(Input::BehindOwnGone { pid: 77 }).is_empty());
    assert!(s.step(Input::BehindOwnGone { pid: OWN_PID }).is_empty());
    assert_eq!(snapshot_requests(&s.text("click Reply")).len(), 1);
    assert!(s.step(Input::BehindOwnGone { pid: MAIL_PID }).is_empty());
    one_not_delivered(&s.text("click Reply"), "blocked_own_process");
    s.step(Input::BehindOwn(mail_app()));
    assert_eq!(snapshot_requests(&s.text("click Reply")).len(), 1);
}

#[test]
fn the_app_behind_counts_only_while_atlas_is_in_front_and_is_never_atlas() {
    let mut s = Sim::new();
    s.step(Input::BehindOwn(other_app()));
    assert_eq!(snapshot_requests(&s.text("click Reply")), [&mail_app()]);

    let mut s = Sim::new();
    s.step(Input::Frontmost(own_app()));
    assert!(s.step(Input::BehindOwn(own_app())).is_empty());
    assert!(s.step(Input::BehindOwn(mail_app())).is_empty());
    assert_eq!(snapshot_requests(&s.text("click Reply")), [&mail_app()]);
}

#[test]
fn a_task_keeps_its_app_when_atlas_comes_to_the_front() {
    let mut s = atlas_over_mail();
    let pe = planner_task(&mut s);
    let id = planner_press(&mut s, "Reply", pe);
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let fx = s.step(Input::PlannerReplan { epoch: pe });
    assert_eq!(snapshot_requests(&fx), [&mail_app()]);
}

/// Which apps somebody uses is nobody's business: the log has the process only.
#[test]
fn the_log_names_no_app() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = fresh_log_dir();
    let mut s = Sim::new();
    s.step(Input::Frontmost(other_app()));
    say(&mut s, 1, "click Reply");
    let log = log_lines(dir.path()).join("\n");
    assert!(log.contains("(pid 77)") || log.contains("pid 77"), "{log}");
    for name in [other_app().name, other_app().bundle_id] {
        assert!(!log.contains(&name), "{log}");
    }
}
