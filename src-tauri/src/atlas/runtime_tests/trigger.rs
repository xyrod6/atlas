// `when`: steps that Atlas does by itself at the moment when a control shows what they wait for.

use super::*;
use crate::atlas::actuate::Anchor;
use crate::atlas::trigger::{Compare, On, Seen, Step, Test, Trigger};

const ITEMS: [(&str, &str); 6] = [
    ("AXStaticText", ""),
    ("AXButton", "Catch"),
    ("AXButton", "Reply"),
    ("AXButton", "Send"),
    ("AXButton", "Wait"),
    ("AXTextArea", "Body"),
];
const COUNTER: NodeId = NodeId(1);

struct Page {
    s: Sim,
    pe: Epoch,
    lost: bool,
}

fn page() -> Page {
    let mut s = Sim::new();
    s.desk = FakeDesktop::with_items(&ITEMS);
    place(&mut s);
    let pe = planner_task(&mut s);
    let mut p = Page { s, pe, lost: false };
    p.shows("9");
    p
}

fn place(s: &mut Sim) {
    for (i, n) in s.desk.nodes.iter_mut().enumerate().skip(1) {
        n.frame = Some(Rect {
            x: 10.0,
            y: 40.0 * i as f64,
            w: 100.0,
            h: 30.0,
        });
    }
}

fn at_most(n: f64) -> Test {
    Test::Number(Compare::AtMost, n)
}

impl Page {
    fn shows(&mut self, value: &str) {
        self.s.desk.nodes[COUNTER.0 as usize].value = Some(value.to_string());
    }

    fn anchor(&mut self, id: NodeId) -> Anchor {
        anchor_of(&self.s.desk.snapshot(self.s.now), id)
    }

    fn press(&mut self, title: &str) -> Step {
        let id = self.s.desk.id_of(title);
        Step::Do {
            action: ra(Action::Press, Some(id)),
            anchor: Some(Box::new(self.anchor(id))),
        }
    }

    fn trigger(&mut self, test: Test, steps: Vec<Step>) -> Trigger {
        Trigger {
            what: "when the counter".to_string(),
            each: false,
            on: On::Control(self.anchor(COUNTER)),
            test,
            within_ms: 30_000,
            steps,
            otherwise: vec![],
        }
    }

    fn set(&mut self, trigger: Trigger) -> Vec<Effect> {
        let fx = self.s.step(Input::Trigger {
            epoch: self.pe,
            trigger: Box::new(trigger),
        });
        if snapshot_requests(&fx).is_empty() {
            return fx;
        }
        self.s.snap()
    }

    fn sets(&mut self, test: Test, title: &str) {
        let step = self.press(title);
        let t = self.trigger(test, vec![step]);
        let fx = self.set(t);
        assert!(performs(&fx).is_empty(), "{fx:?}");
        assert!(self.s.rt.looks().is_some(), "it stands");
    }

    fn look(&mut self) -> Vec<Effect> {
        let Some(looks) = self.s.rt.looks() else {
            return vec![];
        };
        let node = |id: NodeId| {
            let n = self.s.desk.nodes.get(id.0 as usize)?;
            Some(Seen {
                title: n.title.clone(),
                desc: n.desc.clone(),
                value: n.value.clone(),
                enabled: Some(n.selected),
            })
        };
        let controls = (looks.controls.iter())
            .map(|c| node((*c)?.1).filter(|_| !self.lost))
            .collect();
        let mut tree = looks
            .tree
            .map(|_| Box::new(self.s.desk.snapshot(self.s.now)));
        if let Some(t) = &mut tree {
            t.view_cut = false;
        }
        self.s.step(Input::Looked { controls, tree })
    }

    fn notes(&mut self) -> Vec<String> {
        let mut fx = self.s.step(Input::PlannerReplan { epoch: self.pe });
        if planner_starts(&fx).is_empty() {
            fx = self.s.snap();
        }
        planner_starts(&fx)[0].turn.last_turn.clone()
    }
}

fn the_press(fx: &[Effect]) -> (u64, NodeId) {
    let p = performs(fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::Press);
    (p[0].id, p[0].action.target.unwrap())
}

#[test]
fn the_step_is_done_at_the_first_look_that_shows_it_without_another_reading() {
    let mut p = page();
    p.sets(at_most(5.0), "Catch");
    for n in ["8", "7", "6"] {
        p.s.advance(1_000);
        p.shows(n);
        assert!(performs(&p.look()).is_empty(), "{n}");
    }
    p.s.advance(1_000);
    p.shows("5");
    let fx = p.look();
    let (id, target) = the_press(&fx);
    assert_eq!(target, p.s.desk.id_of("Catch"));
    assert!(
        snapshot_requests(&fx).is_empty(),
        "no time for that: {fx:?}"
    );
    assert!(p.s.rt.hurries(id), "nor for the glide of the cursor");
    p.s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    p.shows("4");
    assert!(performs(&p.look()).is_empty());
    assert!(!p.s.rt.watches());
    let notes = p.notes();
    assert!(
        notes
            .iter()
            .any(|n| n.contains("that came after 4.0 s, it showed \"5\"")),
        "{notes:?}"
    );
    assert!(notes
        .iter()
        .any(|n| n.contains("Catch") && n.contains("delivered_verified")));
}

#[test]
fn the_next_turn_and_a_done_wait_until_no_trigger_stands() {
    for done in [false, true] {
        let mut p = page();
        p.sets(at_most(5.0), "Catch");
        let fx = p.s.step(if done {
            Input::PlannerSaidDone {
                epoch: p.pe,
                summary: None,
            }
        } else {
            Input::PlannerReplan { epoch: p.pe }
        });
        assert!(planner_starts(&fx).is_empty() && snapshot_requests(&fx).is_empty());
        p.s.advance(3_000);
        p.shows("4");
        let (id, _) = the_press(&p.look());
        let fx = p.s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        assert_eq!(snapshot_requests(&fx).len(), 1, "now the screen is read");
        let fx = p.s.snap();
        assert_eq!(planner_starts(&fx).len(), usize::from(!done), "{fx:?}");
    }
}

#[test]
fn when_the_time_is_over_the_other_steps_are_done_and_the_planner_hears_of_it() {
    for other in [false, true] {
        let mut p = page();
        let step = p.press("Catch");
        let otherwise = p.press("Reply");
        let mut t = p.trigger(at_most(5.0), vec![step]);
        t.otherwise = if other { vec![otherwise] } else { vec![] };
        p.set(t);
        p.s.advance(30_000);
        assert!(performs(&p.look()).is_empty() && p.s.rt.looks().is_some());
        p.s.advance(1);
        // Also when it comes true just then: the time is over.
        p.shows("5");
        let mut fx = p.look();
        if other {
            fx.extend(p.s.snap());
            let (id, target) = the_press(&fx);
            assert_eq!(target, p.s.desk.id_of("Reply"));
            p.s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        }
        assert!(!p.s.rt.watches());
        let notes = p.notes();
        assert!(
            notes
                .iter()
                .any(|n| n.contains("did not come within 30 s, it last showed")),
            "{notes:?}"
        );
    }
}

#[test]
fn whatever_ends_the_task_or_takes_the_controls_away_clears_it() {
    type End = (&'static str, fn(&mut Page));
    let ends: [End; 6] = [
        ("stop", |p| {
            p.s.step(Input::Stop);
        }),
        ("a new request", |p| {
            p.s.text("click Reply");
        }),
        ("the person's hands", |p| {
            p.s.cell.publish(true, false, 1);
            p.s.step(Input::Takeover(Signal::Pause));
        }),
        ("kill", |p| {
            p.s.cell.publish(false, true, 1);
            p.s.step(Input::Takeover(Signal::Kill));
        }),
        ("a locked screen or a password", |p| {
            p.s.cell.set_keyboard_blind(true);
            p.s.step(Input::KeyboardBlind(true));
        }),
        ("the planner's end", |p| {
            p.s.step(Input::PlannerDone { epoch: p.pe });
        }),
    ];
    for (why, end) in ends {
        let mut p = page();
        p.sets(at_most(5.0), "Catch");
        end(&mut p);
        assert!(p.s.rt.looks().is_none() && !p.s.rt.watches(), "{why}");
        p.shows("5");
        let seen = Some(Seen {
            value: Some("5".to_string()),
            ..Seen::default()
        });
        let fx = p.s.step(Input::Looked {
            controls: vec![seen],
            tree: None,
        });
        assert!(performs(&fx).is_empty(), "{why}: {fx:?}");
    }
}

#[test]
fn a_step_that_would_need_a_yes_is_not_set() {
    let mut p = page();
    let (ok, send) = (p.press("Catch"), p.press("Send"));
    for (steps, otherwise) in [
        (vec![send.clone()], vec![]),
        (vec![ok.clone(), send.clone()], vec![]),
        (vec![ok], vec![send]),
    ] {
        let mut p = page();
        let mut t = p.trigger(at_most(5.0), steps);
        t.otherwise = otherwise;
        let fx = p.set(t);
        assert!(p.s.rt.looks().is_none(), "{fx:?}");
        assert!(!fx.iter().any(|e| matches!(e, Effect::AskConfirm(_))));
        assert!(p.notes().iter().any(|n| n.contains("needs the user's yes")));
    }
}

#[test]
fn the_gate_judges_the_step_again_by_what_the_control_is_called_at_that_moment() {
    let mut p = page();
    let wait = p.s.desk.id_of("Wait");
    let named = |t: &str| Test::Is(t.to_string());
    for (name, asks) in [("Go", false), ("Send", true)] {
        let mut p = page();
        let t = Trigger {
            on: On::Control(p.anchor(wait)),
            ..p.trigger(named(name), vec![Step::PressIt])
        };
        p.set(t);
        assert!(performs(&p.look()).is_empty());
        p.s.desk.nodes[wait.0 as usize].title = name.to_string();
        let fx = p.look();
        let asked = fx.iter().any(|e| matches!(e, Effect::AskConfirm(_)));
        assert_eq!(asked, asks, "{name}: {fx:?}");
        if asks {
            assert!(performs(&fx).is_empty());
            assert!(!p.s.rt.watches(), "a question ends the turn");
        } else {
            let anchor = performs(&fx)[0].anchor.clone().unwrap();
            assert_eq!(
                anchor.identity.title, "Go",
                "the live button is compared with this"
            );
        }
    }
    let _ = &mut p;
}

#[test]
fn after_another_window_came_the_step_waits_for_a_new_reading() {
    let mut p = page();
    p.sets(at_most(5.0), "Catch");
    p.s.advance(1_000);
    let (pid, at_ms) = (MAIL_PID, p.s.now);
    p.s.step(Input::Desk(DeskEvent::WindowCreated { pid, at_ms }));
    p.s.advance(10);
    let seen = Seen {
        value: Some("5".to_string()),
        ..Seen::default()
    };
    // It came true before the window could be read again.
    let fx = p.s.step(Input::Looked {
        controls: vec![Some(seen)],
        tree: None,
    });
    assert!(performs(&fx).is_empty(), "{fx:?}");
    assert_eq!(snapshot_requests(&fx).len(), 1);
    the_press(&p.s.snap());
}

#[test]
fn a_window_that_came_earlier_costs_no_time_at_the_moment() {
    let mut p = page();
    p.sets(at_most(5.0), "Catch");
    assert!(
        p.s.rt.looks().unwrap().tree.is_none(),
        "the control is enough"
    );
    p.s.advance(1_000);
    let (pid, at_ms) = (MAIL_PID, p.s.now);
    p.s.step(Input::Desk(DeskEvent::WindowCreated { pid, at_ms }));
    p.s.advance(10);
    p.look();
    assert!(p.s.rt.looks().unwrap().tree.is_none(), "read again once");
    p.shows("5");
    the_press(&p.look());
}

#[test]
fn what_a_step_was_for_went_away_and_the_planner_hears_it_at_the_moment() {
    let mut p = page();
    p.sets(at_most(5.0), "Wait");
    p.s.desk.replace_items(&ITEMS[..4]);
    place(&mut p.s);
    p.shows("5");
    p.lost = true;
    p.look();
    let fx = p.look();
    assert!(
        performs(&fx).is_empty() && snapshot_requests(&fx).len() == 1,
        "{fx:?}"
    );
    assert!(performs(&p.s.snap()).is_empty());
    assert!(!p.s.rt.watches());
    assert!(p.notes().iter().any(|n| n.contains("stale_target")));
}

#[test]
fn something_that_is_to_appear_is_found_and_pressed_and_something_gone_is_told_from_an_app_that_is_late(
) {
    let named = |p: &mut Page, test| Trigger {
        on: On::Named("Continue".to_string()),
        ..p.trigger(test, vec![Step::PressIt])
    };
    let mut p = page();
    let t = named(&mut p, Test::Appears);
    p.set(t);
    assert!(performs(&p.look()).is_empty());
    let more: Vec<_> = ITEMS
        .into_iter()
        .chain([("AXButton", "Continue")])
        .collect();
    p.s.desk.replace_items(&more);
    place(&mut p.s);
    let (_, target) = the_press(&p.look());
    assert_eq!(target, p.s.desk.id_of("Continue"));

    // A control gives no answer, and the window still has it: it goes on with that one.
    let mut p = page();
    let step = p.press("Catch");
    let t = p.trigger(Test::Gone, vec![step]);
    p.set(t);
    p.lost = true;
    assert!(performs(&p.look()).is_empty());
    assert!(performs(&p.look()).is_empty());
    p.s.desk.replace_items(&ITEMS[1..]);
    for (i, n) in p.s.desk.nodes.iter_mut().enumerate().skip(1) {
        n.frame = Some(Rect {
            x: 10.0,
            y: 40.0 * (i + 1) as f64,
            w: 100.0,
            h: 30.0,
        });
    }
    let fx = p.look();
    let (_, target) = the_press(&fx);
    assert_eq!(target, p.s.desk.id_of("Catch"));
}

#[test]
fn a_control_that_still_answers_but_is_not_in_the_window_any_more_is_gone() {
    let mut p = page();
    p.sets(Test::Gone, "Catch");
    p.s.desk.nodes[COUNTER.0 as usize].role = "AXHidden".to_string();
    the_press(&p.look());
}

#[test]
fn a_page_that_builds_its_counter_anew_is_watched_on() {
    let mut p = page();
    p.sets(at_most(5.0), "Catch");
    p.lost = true;
    p.shows("7");
    p.look();
    p.look();
    p.lost = false;
    p.shows("5");
    the_press(&p.look());
}

#[test]
fn the_first_that_comes_ends_the_others_and_the_planner_hears_of_each() {
    let mut p = page();
    p.sets(at_most(5.0), "Catch");
    p.sets(Test::Is("3".to_string()), "Reply");
    p.sets(Test::Is("2".to_string()), "Wait");
    p.shows("4");
    let (id, target) = the_press(&p.look());
    assert_eq!(target, p.s.desk.id_of("Catch"));
    p.s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    p.shows("3");
    assert!(performs(&p.look()).is_empty() && !p.s.rt.watches());
    let notes = p.notes();
    let over = notes.iter().filter(|n| n.contains("not needed any more"));
    assert_eq!(over.count(), 2, "{notes:?}");
}

#[test]
fn one_with_each_stays_and_comes_every_time_it_gets_true_anew() {
    let mut p = page();
    p.sets(at_most(5.0), "Catch");
    let step = p.press("Reply");
    let t = Trigger {
        each: true,
        ..p.trigger(Test::Is("3".to_string()), vec![step])
    };
    p.set(t);
    let mut pressed = vec![];
    for shown in ["4", "3", "3", "2", "3", "9", "3"] {
        p.s.advance(1_000);
        p.shows(shown);
        let fx = p.look();
        if let Some(act) = performs(&fx).first() {
            pressed.push((shown, act.action.target.unwrap()));
            let id = act.id;
            p.s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        }
    }
    let (catch, reply) = (p.s.desk.id_of("Catch"), p.s.desk.id_of("Reply"));
    assert_eq!(
        pressed,
        [("4", catch), ("3", reply), ("3", reply), ("3", reply)]
    );
    p.s.advance(30_000);
    p.look();
    assert!(!p.s.rt.watches());
    let notes = p.notes();
    assert!(
        notes.iter().any(|n| n.contains("that came 3 times")),
        "{notes:?}"
    );
    assert!(
        !notes.iter().any(|n| n.contains("did not come")),
        "{notes:?}"
    );
}

#[test]
fn while_only_triggers_stand_the_hud_says_that_it_waits() {
    for done in [false, true] {
        let mut p = page();
        p.sets(at_most(5.0), "Catch");
        assert!(states(&p.look()).is_empty(), "the planner still writes");
        let fx = p.s.step(if done {
            Input::PlannerSaidDone {
                epoch: p.pe,
                summary: None,
            }
        } else {
            Input::PlannerReplan { epoch: p.pe }
        });
        assert_eq!(states(&fx), [UiState::Waiting]);
        assert!(states(&p.look()).is_empty(), "once");
        p.shows("5");
        let fx = p.look();
        assert_eq!(states(&fx), [UiState::Acting]);
        let (id, _) = the_press(&fx);
        let fx = p.s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
        assert!(!states(&fx).contains(&UiState::Waiting), "{fx:?}");
    }
    let mut p = page();
    p.sets(at_most(5.0), "Catch");
    let step = p.press("Reply");
    let t = Trigger {
        each: true,
        ..p.trigger(Test::Is("3".to_string()), vec![step])
    };
    p.set(t);
    p.s.step(Input::PlannerReplan { epoch: p.pe });
    p.shows("5");
    let (id, _) = the_press(&p.look());
    let fx = p.s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_eq!(states(&fx).last(), Some(&UiState::Waiting), "{fx:?}");
    let fx = p.s.step(Input::Stop);
    assert_eq!(states(&fx).last(), Some(&UiState::Idle));
}

#[test]
fn after_a_step_that_failed_nothing_more_of_it_is_done() {
    let mut p = page();
    let steps = vec![p.press("Catch"), p.press("Reply")];
    let t = p.trigger(at_most(5.0), steps);
    p.set(t);
    p.sets(Test::Is("3".to_string()), "Wait");
    p.shows("5");
    let (id, _) = the_press(&p.look());
    let failed = Delivery::NotPerformed(AxErr::AttributeUnsupported);
    let fx = p.s.deliver(id, failed, VerifyOutcome::NoEvidence);
    assert!(snapshot_requests(&fx).is_empty() && !p.s.rt.watches());

    let mut p = page();
    let steps = vec![p.press("Catch"), p.press("Reply")];
    let t = p.trigger(at_most(5.0), steps);
    p.set(t);
    p.shows("5");
    let (id, _) = the_press(&p.look());
    let fx = p.s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    let (_, target) = the_press(&p.s.snap());
    assert_eq!(target, p.s.desk.id_of("Reply"));
}

#[test]
fn what_shows_two_numbers_or_a_password_is_not_watched() {
    let mut p = page();
    p.shows("Round 2: 9");
    let step = p.press("Catch");
    let t = p.trigger(at_most(5.0), vec![step]);
    p.set(t);
    assert!(p.s.rt.looks().is_none());
    assert!(p.notes().iter().any(|n| n.contains("more than one number")));

    let mut p = page();
    p.s.desk.nodes[COUNTER.0 as usize].subrole = Some("AXSecureTextField".to_string());
    let step = p.press("Catch");
    let t = p.trigger(at_most(5.0), vec![step]);
    p.set(t);
    assert!(p.s.rt.looks().is_none());
}

proptest! {
    #[test]
    fn it_is_done_once_at_the_first_look_that_finds_it_true(
        values in prop::collection::vec((1u64..4_000, 0i32..12), 1..14),
        looks in prop::collection::vec(1u64..900, 1..60),
        than in 0i32..12,
        within in 1_000u64..20_000,
        stop_at in prop::option::of(0u64..20_000),
    ) {
        let mut p = page();
        let step = p.press("Catch");
        let mut t = p.trigger(at_most(f64::from(than)), vec![step]);
        t.within_ms = within;
        p.shows("99");
        p.set(t);
        let start = p.s.now;
        let value_at = |ms: u64| {
            let mut at = 0;
            let mut now = 99;
            for (after, v) in &values {
                at += after;
                if at <= ms {
                    now = *v;
                }
            }
            now
        };
        let (mut done, mut expected, mut stopped) = (vec![], None, false);
        for gap in looks {
            p.s.advance(gap);
            let ms = p.s.now - start;
            if !stopped && stop_at.is_some_and(|s| s <= ms) {
                stopped = true;
                p.s.step(Input::Stop);
            }
            let v = value_at(ms);
            p.shows(&v.to_string());
            if expected.is_none() && !stopped && ms <= within && v <= than {
                expected = Some(ms);
            }
            let fx = p.look();
            if let Some(act) = performs(&fx).first() {
                done.push(ms);
                let id = act.id;
                p.s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
            }
        }
        prop_assert_eq!(done, expected.into_iter().collect::<Vec<_>>());
    }
}
