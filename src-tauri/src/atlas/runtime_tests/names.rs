// A click on a bare point that got a name (`resolver::AtPoint`): what the rules, the question and the note see.

use super::*;
use crate::atlas::actuate::Anchor;
use crate::atlas::resolver::{AtPoint, By};

fn seen(role: &str, name: &str) -> Anchor {
    AtPoint {
        role: role.into(),
        subrole: None,
        name: name.into(),
        frame: Some(Rect {
            x: 690.0,
            y: 494.0,
            w: 30.0,
            h: 12.0,
        }),
        by: By::Text,
        lent: false,
    }
    .anchor()
}

/// The same, by the element that was read at the point.
fn live(role: &str, name: &str) -> Option<Anchor> {
    brought(role, name, By::Element)
}

fn brought(role: &str, name: &str, by: By) -> Option<Anchor> {
    let at = AtPoint {
        role: role.into(),
        subrole: None,
        name: name.into(),
        frame: None,
        by,
        lent: false,
    };
    Some(at.anchor())
}

fn text(name: &str) -> Option<Anchor> {
    Some(seen("AXStaticText", name))
}

/// Mail in a window that is larger than what its tree knows.
fn canvas() -> Sim {
    let mut s = pointer_sim();
    let id = s.desk.id_of("Inbox");
    s.desk.nodes[id.0 as usize].frame = Some(Rect {
        x: 0.0,
        y: 0.0,
        w: 900.0,
        h: 700.0,
    });
    s
}

/// A click at (x, y) that brings `anchor` along, through the snapshot and the vetting.
fn click(s: &mut Sim, (x, y): (f64, f64), anchor: Option<Anchor>) -> Vec<Effect> {
    let view = s.desk.snapshot(s.now);
    s.step(Input::Action {
        action: click_action(x, y),
        snap: view.id,
        anchor,
        epoch: s.epoch.current(),
    });
    s.snap()
}

#[test]
fn a_click_on_a_read_send_asks_like_the_button_and_names_it() {
    let mut s = canvas();
    let fx = click(&mut s, (700.0, 500.0), text("Send"));
    assert!(!has_perform(&fx), "{fx:?}");
    assert_eq!(asks(&fx)[0].summary, "Click \"Send\"");
    assert_eq!(asks(&fx)[0].detail.as_deref(), Some("send"));
    for name in ["Delete", "Buy now", "Pay"] {
        let mut s = canvas();
        let fx = click(&mut s, (700.0, 500.0), text(name));
        assert_eq!(asks(&fx).len(), 1, "{name}");
    }
}

#[test]
fn a_harmless_name_is_performed_with_role_and_name_in_the_record() {
    let mut s = canvas();
    let fx = click(&mut s, (700.0, 500.0), text("Archive"));
    let p = performs(&fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.target, None);
    let id = &p[0].anchor.as_ref().expect("an anchor").identity;
    assert_eq!(
        (id.role.as_str(), id.title.as_str()),
        ("AXStaticText", "Archive")
    );
}

#[test]
fn the_planner_reads_the_name_in_the_note_of_its_click() {
    let mut s = canvas();
    let pe = planner_task(&mut s);
    let view = s.desk.snapshot(s.now);
    s.step(Input::Action {
        action: click_action(700.0, 500.0),
        snap: view.id,
        anchor: text("Archive"),
        epoch: pe,
    });
    let fx = s.snap();
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    let mut fx = s.step(Input::PlannerReplan { epoch: pe });
    fx.extend(s.snap());
    let notes = &planner_starts(&fx)[0].turn.last_turn;
    assert!(
        notes
            .iter()
            .any(|n| n == "Click \"Archive\" -> delivered_verified"),
        "{notes:?}"
    );
    // The name is no element: no later question can offer it.
    let next = &planner_starts(&fx)[0].snapshot;
    assert!(!next.nodes.iter().any(|n| n.title == "Archive"));
}

#[test]
fn a_name_never_makes_a_click_less_careful() {
    // The tree knows a Send button there by now: a harmless name read before changes nothing.
    let mut s = canvas();
    let fx = click(&mut s, (110.0, 15.0), text("Archive"));
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    assert!(asks(&fx)[0].summary.contains("Send"));
    // The label Send on a button that the tree calls something else.
    let mut s = canvas();
    let fx = click(&mut s, (20.0, 15.0), text("Send"));
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_risky_group_asks_whatever_is_read_in_it() {
    let mut s = canvas();
    let id = s.desk.id_of("Inbox");
    let root = s.desk.nodes[id.0 as usize].frame;
    let mut group = s.desk.nodes[id.0 as usize].clone();
    (group.id, group.role) = (NodeId(s.desk.nodes.len() as u32), "AXGroup".into());
    (group.title, group.parent) = ("Delete account".into(), Some(id));
    group.children.clear();
    group.frame = root.map(|f| Rect {
        x: 600.0,
        y: 400.0,
        w: 200.0,
        ..f
    });
    s.desk.nodes.push(group);
    let fx = click(&mut s, (700.0, 500.0), text("Archive"));
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
}

#[test]
fn a_row_that_only_mentions_a_risky_word_does_not_ask() {
    let mut s = canvas();
    let id = s.desk.id_of("Reply");
    let n = &mut s.desk.nodes[id.0 as usize];
    (n.role, n.title, n.actions) = ("AXRow".into(), String::new(), vec![]);
    let fx = click(&mut s, (20.0, 15.0), text("Could you send me the file"));
    assert!(asks(&fx).is_empty(), "{fx:?}");
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn an_icon_in_a_risky_button_is_that_button() {
    let mut s = Sim::new();
    button_with_icon(&mut s, "Send");
    let i = s.desk.nodes.len() - 1;
    s.desk.nodes[i].parent = Some(s.desk.id_of("Send"));
    s.desk.nodes[i].actions.clear();
    let fx = click(&mut s, (250.0, 320.0), None);
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    assert_eq!(asks(&fx)[0].summary, "Click \"Send\"");
}

/// Asks about a read Send at (700, 500), approves it `after` ms later and answers the new look at the point with
/// `there`; `change` is what happened to the tree meanwhile.
fn approved(after: u64, there: bool, change: impl FnOnce(&mut Sim)) -> Vec<Effect> {
    approved_in(canvas(), after, there, change)
}

fn approved_in(mut s: Sim, after: u64, there: bool, change: impl FnOnce(&mut Sim)) -> Vec<Effect> {
    let fx = click(&mut s, (700.0, 500.0), text("Send"));
    let id = asks(&fx)[0].id.clone();
    s.advance(after);
    change(&mut s);
    let mut fx = s.confirm(&id, ConfirmAnswer::Once);
    assert!(!has_perform(&fx), "not before the point was read: {fx:?}");
    // In the order the executor answers them.
    let read = fx
        .iter()
        .position(|e| matches!(e, Effect::ReadPoint { .. }));
    let snap = fx
        .iter()
        .position(|e| matches!(e, Effect::TakeSnapshot { .. }));
    assert!(read.is_some() && read < snap, "{fx:?}");
    let Effect::ReadPoint {
        x, y, req, name, ..
    } = &fx[read.unwrap()]
    else {
        unreachable!()
    };
    assert_eq!((*x, *y, name.as_str()), (700.0, 500.0, "Send"));
    let req = *req;
    fx.extend(s.step(Input::PointRead { req, there }));
    fx.extend(s.snap());
    fx
}

#[test]
fn an_approved_click_on_a_read_name_reads_the_point_again() {
    // Later, and also at once: a canvas tells nobody that it scrolled.
    for after in [5_000, 10] {
        let same = approved(after, true, |_| ());
        assert_eq!(performs(&same).len(), 1, "{same:?}");
        let fx = approved(after, false, |_| ());
        assert!(!has_perform(&fx), "{fx:?}");
    }
}

#[test]
fn a_label_on_a_button_that_the_tree_calls_otherwise_can_be_approved() {
    let mut s = canvas();
    let id = s.desk.id_of("Reply");
    let n = &mut s.desk.nodes[id.0 as usize];
    n.title = "Next step".into();
    n.frame = Some(Rect {
        x: 660.0,
        y: 480.0,
        w: 90.0,
        h: 40.0,
    });
    let fx = approved_in(s, 5_000, true, |_| ());
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn while_a_password_field_is_in_use_the_words_asked_about_are_the_ones_looked_for() {
    let mut s = canvas();
    s.desk.secure_focus = true;
    let fx = approved_in(s, 5_000, true, |_| ());
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn the_text_in_a_control_that_is_no_button_may_mention_a_risky_word() {
    let sentence = "Please send the report by Friday";
    for (role, words, want) in [
        ("AXGroup", sentence, 0),
        ("AXLink", sentence, 0),
        ("AXGroup", "Delete", 1),
        ("AXButton", sentence, 1),
    ] {
        let mut s = Sim::new();
        sidebar_row(&mut s, words);
        let n = s.desk.nodes.len();
        s.desk.nodes[n - 3].role = role.into();
        s.desk.nodes[n - 3].actions = vec!["press".into()];
        s.desk.nodes[n - 2].role = "AXGroup".into();
        // Beside the text, where the control has only its text for a name.
        let fx = click(&mut s, (180.0, 115.0), None);
        assert_eq!(asks(&fx).len(), want, "{role} {words}: {fx:?}");
    }
}

#[test]
fn what_the_read_name_is_in_must_still_be_there_too() {
    let gone = approved(5_000, true, |s| {
        let id = s.desk.id_of("Inbox");
        s.desk.nodes[id.0 as usize].title = "Another mail".into();
    });
    assert!(performs(&gone).is_empty(), "{gone:?}");
}

#[test]
fn an_answer_to_an_older_question_is_not_taken() {
    let mut s = canvas();
    let fx = click(&mut s, (700.0, 500.0), text("Send"));
    let id = asks(&fx)[0].id.clone();
    s.advance(5_000);
    s.confirm(&id, ConfirmAnswer::Once);
    s.step(Input::PointRead {
        req: s.last_req - 1,
        there: true,
    });
    let fx = s.snap();
    assert!(!has_perform(&fx), "{fx:?}");
}

#[test]
fn an_approval_of_what_the_tree_names_reads_nothing_again() {
    let mut s = canvas();
    let fx = click(&mut s, (110.0, 15.0), None);
    let id = asks(&fx)[0].id.clone();
    s.advance(5_000);
    let mut fx = s.confirm(&id, ConfirmAnswer::Once);
    assert!(!fx.iter().any(|e| matches!(e, Effect::ReadPoint { .. })));
    fx.extend(s.snap());
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
}

#[test]
fn beside_the_text_of_a_row_the_rule_is_that_of_the_text() {
    // The same sentences as `in_a_list_row_only_a_text_shaped_like_a_command_asks`.
    for (words, want) in [
        ("Delete", 1),
        ("Delete all messages in this chat", 1),
        ("Please send the report by Friday", 0),
        ("Invoice: please pay by Friday", 0),
        ("Do not move to trash or delete this", 0),
    ] {
        let mut s = Sim::new();
        sidebar_row(&mut s, words);
        // On the text, and on the empty end of the row; also when the row is only read at the point.
        for at in [(60.0, 115.0), (180.0, 115.0)] {
            for seen in [
                None,
                Some(seen("AXRow", words)),
                Some(seen("AXCell", words)),
            ] {
                let fx = click(&mut s, at, seen);
                assert_eq!(asks(&fx).len(), want, "{words} at {at:?}: {fx:?}");
                assert_eq!(has_perform(&fx), want == 0, "{words} at {at:?}: {fx:?}");
                s = Sim::new();
                sidebar_row(&mut s, words);
            }
        }
    }
}

#[test]
fn while_a_password_field_is_in_use_a_read_name_asks_but_is_not_shown() {
    let shown = |name: &str| {
        let mut s = canvas();
        let pe = planner_task(&mut s);
        s.desk.secure_focus = true;
        let view = s.desk.snapshot(s.now);
        s.step(Input::Action {
            action: click_action(700.0, 500.0),
            snap: view.id,
            anchor: Some(seen("AXButton", name)),
            epoch: pe,
        });
        let fx = s.snap();
        (
            asks(&fx).len(),
            format!("{:?} {:?}", asks(&fx), performs(&fx)),
        )
    };
    let (asked, all) = shown("My PIN 4711");
    assert_eq!(asked, 0);
    assert!(!all.contains("4711"), "{all}");
    let (asked, all) = shown("Send 4711");
    assert_eq!(asked, 1);
    assert!(!all.contains("4711"), "{all}");
}

// ---- a point with a name proves its click like a control (`vet::proves_itself`)

/// The planner makes `act` on `s`, bringing `anchor` along, and says done: whether the readings take that, as they
/// do where the click proves itself.
fn taken(mut s: Sim, act: ResolvedAction, anchor: Option<Anchor>) -> bool {
    let pe = planner_task(&mut s);
    named_line(&mut s, act, anchor, pe);
    takes_done(&mut s)
}

fn takes_done(s: &mut Sim) -> bool {
    let mut fx = said_done(s);
    assert_eq!(snapshot_requests(&fx).len(), 1, "{fx:?}");
    read_for_done(s, &mut fx);
    last_state(&fx) == Some(UiState::Idle)
}

fn named_line(s: &mut Sim, action: ResolvedAction, anchor: Option<Anchor>, epoch: Epoch) {
    let snap = s.desk.snapshot(s.now).id;
    s.step(Input::Action {
        action,
        snap,
        anchor,
        epoch,
    });
    let fx = s.snap();
    assert_eq!(performs(&fx).len(), 1, "{fx:?}");
    let id = performs(&fx)[0].id;
    s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
}

fn right_click(x: f64, y: f64) -> ResolvedAction {
    let mut a = click_action(x, y);
    if let Action::ClickAt { button, .. } = &mut a.action {
        *button = MouseButton::Right;
    }
    a
}

#[test]
fn a_click_on_a_point_whose_element_was_read_proves_itself_but_not_one_on_a_read_text() {
    let at = (700.0, 500.0);
    let one = || click_at(at, 1);
    for (why, act, anchor, want) in [
        ("a button", one(), live("AXButton", "Grid"), true),
        ("an entry", one(), live("AXMenuItem", "Grid"), true),
        (
            "a text of the app",
            one(),
            live("AXStaticText", "Grid"),
            true,
        ),
        // It was there when the planner looked, and the tree of now does not know it.
        (
            "a button of an older tree",
            one(),
            brought("AXButton", "Grid", By::Tree),
            false,
        ),
        (
            "a button by the picture",
            one(),
            brought("AXButton", "Grid", By::Text),
            false,
        ),
        ("text in the picture", one(), text("Grid"), false),
        ("nothing", one(), None, false),
        // It is not known what came of these.
        (
            "a double click",
            click_at(at, 2),
            live("AXButton", "Grid"),
            false,
        ),
        (
            "a right click",
            right_click(at.0, at.1),
            live("AXButton", "Grid"),
            false,
        ),
        (
            "a click with ctrl, which is one",
            ctrl_click(at, None),
            live("AXButton", "Grid"),
            false,
        ),
        ("a box", one(), live("AXSearchField", "Filter"), false),
        (
            "a menu to choose from",
            one(),
            live("AXPopUpButton", "Sort"),
            false,
        ),
        ("the menu bar", one(), live("AXMenuBarItem", "View"), false),
    ] {
        assert_eq!(taken(canvas(), act, anchor), want, "{why}");
    }
}

#[test]
fn a_click_on_a_point_that_the_tree_names_proves_itself() {
    let on_reply = (20.0, 15.0);
    let as_a = |role: &str| {
        let mut s = canvas();
        named(&mut s.desk, "Reply").role = role.into();
        s
    };
    assert!(taken(canvas(), click_at(on_reply, 1), None));
    assert!(taken(as_a("AXStaticText"), click_at(on_reply, 1), None));
    assert!(!taken(canvas(), click_at(on_reply, 2), None));
    assert!(!taken(as_a("AXPopUpButton"), click_at(on_reply, 1), None));
    assert!(!taken(as_a("AXTextField"), click_at(on_reply, 1), None));
    // On a row the text in it is its name, as for a click that names the row.
    let mut s = Sim::new();
    sidebar_row(&mut s, "Fitness");
    assert!(taken(s, click_at((180.0, 115.0), 1), None));
    // The window alone is no name.
    assert!(!taken(canvas(), click_at((700.0, 500.0), 1), None));
    // What the planner saw there is there, or something else is.
    for (name, want) in [("Reply", true), ("Export", false)] {
        let saw = brought("AXButton", name, By::Tree);
        assert_eq!(taken(canvas(), click_at(on_reply, 1), saw), want, "{name}");
    }
    let mut s = canvas();
    let pe = planner_task(&mut s);
    let reply = Some(s.desk.id_of("Reply"));
    planner_line(&mut s, ctrl_click(on_reply, reply), pe, Delivery::Sent);
    assert!(!takes_done(&mut s));
}

fn ctrl_click(at: (f64, f64), target: Option<NodeId>) -> ResolvedAction {
    let mut a = click_at(at, 1);
    if let Action::ClickAt { mods, .. } = &mut a.action {
        mods.ctrl = true;
    }
    a.target = target;
    a
}

/// Beside Save is Cancel, and either closes the dialog.
#[test]
fn a_click_on_a_point_in_a_dialog_never_proves_itself() {
    let frame = |x, y, w, h| Some(Rect { x, y, w, h });
    for (role, subrole) in [
        ("AXSheet", None),
        ("AXPopover", None),
        ("AXGroup", Some("AXApplicationDialog")),
    ] {
        for (name, anchor) in [("Cancel", None), ("", live("AXButton", "Cancel"))] {
            let mut s = canvas();
            let d = &mut s.desk;
            add(d, role, "");
            let sheet = d.nodes.len() - 1;
            d.nodes[sheet].subrole = subrole.map(str::to_string);
            d.nodes[sheet].frame = frame(600.0, 400.0, 200.0, 200.0);
            add(d, "AXButton", name);
            d.nodes[0].children.pop();
            let button = d.nodes.last_mut().unwrap();
            button.frame = frame(680.0, 490.0, 40.0, 20.0);
            button.parent = Some(NodeId(sheet as u32));
            let id = button.id;
            d.nodes[sheet].children = vec![id];
            let click = click_at((700.0, 500.0), 1);
            assert!(!taken(s, click, anchor), "{role} {name:?}");
        }
    }
}

#[test]
fn a_risky_name_asks_first_also_where_it_proves_the_click() {
    let mut s = canvas();
    let pe = planner_task(&mut s);
    let snap = s.desk.snapshot(s.now).id;
    s.step(Input::Action {
        action: click_action(700.0, 500.0),
        snap,
        anchor: Some(seen("AXButton", "Send")),
        epoch: pe,
    });
    let fx = s.snap();
    assert_eq!(asks(&fx).len(), 1, "{fx:?}");
    assert!(!has_perform(&fx), "{fx:?}");
}

/// After a key that proves nothing the screen decides, and a named click at the end is judged by what is around it.
#[test]
fn a_named_click_at_the_end_is_judged_by_what_it_changed() {
    let after = |at: (f64, f64), anchor: Option<Anchor>, change: Change| {
        let (mut s, _) = in_a_text("some text");
        s.desk.nodes[0].frame = Some(Rect {
            x: 0.0,
            y: 0.0,
            w: 900.0,
            h: 600.0,
        });
        let pe = s.planner.started[0].epoch;
        planner_line(&mut s, press_key("b", true), pe, Delivery::Sent);
        s.desk.nodes[0].title = "Letter".into();
        named_line(&mut s, click_at(at, 1), anchor, pe);
        change(&mut s.desk);
        end_of(&mut s, &[], STILL).0
    };
    let grid = || live("AXButton", "Grid");
    let (reply, bare, outside) = ((20.0, 15.0), (700.0, 500.0), (700.0, 650.0));
    let undo: Change = |d| named(d, "Reply").title = "Undo".into();
    let window: Change = |d| d.nodes[0].title = "Sent".into();
    let nothing: Change = |_| ();
    for (why, asked, at, anchor, change) in [
        ("the button changed", false, reply, None, undo),
        ("the button did nothing", true, reply, None, nothing),
        ("the window changed", false, bare, grid(), window),
        // The element that was read is in no tree: that it is not there now is no effect.
        ("nothing changed", true, bare, grid(), nothing),
        (
            "nothing in the tree is there",
            true,
            outside,
            grid(),
            nothing,
        ),
        ("a text in the picture", true, bare, text("Grid"), window),
        ("nobody knows what", true, bare, None, window),
    ] {
        assert_eq!(after(at, anchor, change), asked, "{why}");
    }
}
