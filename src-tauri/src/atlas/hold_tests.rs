// What goes down comes up: keys and the mouse button held by commands of the planner, and everything that can come
// between. No event leaves the process here: the events go onto a list (`World::wire`).

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use proptest::prelude::*;

use super::action::*;
use super::actuate::*;
use super::hold::{Gate, Held, HoldPost, Holds, LONGEST, WATCH};
use super::model::{DeskEvent, NodeId, Rect};
use super::walk::ReadErr;

const APP: i32 = 42;
const OTHER_APP: i32 = 43;
const NEVER: u32 = u32::MAX;

/// The Mac as the events reach it, and what goes wrong in it.
struct World {
    wire: Mutex<Vec<(i32, RawEvent, Instant)>>,
    clock: AtomicU64,
    /// The gate refuses from now on.
    stopped: AtomicBool,
    /// The gate refuses from its n-th question or from the n-th event on; the n-th wait panics; the n-th event of a
    /// held thing cannot be sent.
    stop_at_check: u32,
    stop_at_event: u32,
    panic_at_wait: u32,
    lost_event: u32,
    checks: AtomicU32,
    waits: AtomicU32,
    held_events: AtomicU32,
    /// Waits take their time.
    real: bool,
}

impl World {
    fn new() -> World {
        World {
            wire: Mutex::default(),
            clock: AtomicU64::new(1_000),
            stopped: AtomicBool::new(false),
            stop_at_check: NEVER,
            stop_at_event: NEVER,
            panic_at_wait: NEVER,
            lost_event: NEVER,
            checks: AtomicU32::new(0),
            waits: AtomicU32::new(0),
            held_events: AtomicU32::new(0),
            real: false,
        }
    }

    fn send(&self, pid: i32, ev: &SyntheticEvent) {
        assert_eq!(ev.tag, ATLAS_EVENT_TAG);
        let mut wire = self.wire.lock().unwrap();
        wire.push((pid, ev.kind.clone(), Instant::now()));
        if wire.len() as u32 >= self.stop_at_event {
            self.stopped.store(true, SeqCst);
        }
    }

    fn may(&self) -> Result<(), RefuseReason> {
        if self.checks.fetch_add(1, SeqCst) >= self.stop_at_check {
            self.stopped.store(true, SeqCst);
        }
        if self.stopped.load(SeqCst) {
            Err(RefuseReason::UserActive)
        } else {
            Ok(())
        }
    }

    /// What is down after all events so far. An up of something that is not down would be the person's own key.
    fn down(&self) -> Vec<String> {
        let mut down: Vec<String> = Vec::new();
        for (pid, ev, _) in self.wire.lock().unwrap().iter() {
            let (name, goes_down) = match ev {
                RawEvent::Key { code, down, .. } => (format!("key {code} of {pid}"), *down),
                RawEvent::Mouse {
                    kind: kind @ (MouseKind::Down | MouseKind::Up),
                    ..
                } => ("mouse".to_string(), *kind == MouseKind::Down),
                _ => continue,
            };
            match (down.iter().position(|d| *d == name), goes_down) {
                (None, true) => down.push(name),
                (Some(at), false) => {
                    down.remove(at);
                }
                (Some(_), true) => panic!("{name} goes down twice"),
                (None, false) => panic!("{name} comes up and was not down"),
            }
        }
        down
    }

    fn kinds(&self) -> Vec<String> {
        let wire = self.wire.lock().unwrap();
        wire.iter()
            .map(|(_, ev, _)| match ev {
                RawEvent::Key { code, down, .. } => {
                    format!("{code}{}", if *down { "+" } else { "-" })
                }
                RawEvent::Mouse { kind, .. } => format!("{kind:?}"),
                other => format!("{other:?}"),
            })
            .collect()
    }
}

struct Wire(Arc<World>);

impl HoldPost for Wire {
    fn post(&mut self, pid: i32, ev: &SyntheticEvent) -> Result<(), PostErr> {
        if self.0.held_events.fetch_add(1, SeqCst) + 1 == self.0.lost_event {
            return Err(PostErr);
        }
        self.0.send(pid, ev);
        Ok(())
    }
}

/// The handle of one action. Like the real one it lifts on `Drop` a button that it pressed itself.
struct Hand {
    world: Arc<World>,
    holds: Arc<Holds>,
    pid: i32,
    pressed: Mutex<Option<SyntheticEvent>>,
}

impl Drop for Hand {
    fn drop(&mut self) {
        if let Some(up) = self.pressed.lock().unwrap().take() {
            self.world.send(self.pid, &up);
        }
    }
}

impl ActOs for Hand {
    fn own_pid(&self) -> i32 {
        1
    }
    fn bound_pid(&self) -> i32 {
        self.pid
    }
    fn focus_is(&self, _n: NodeId) -> Result<bool, ReadErr> {
        Ok(true)
    }
    fn may_continue(&self) -> Result<(), RefuseReason> {
        self.world.may()
    }
    fn holds(&self) -> Option<(&Holds, Gate)> {
        let world = self.world.clone();
        Some((&self.holds, Arc::new(move || world.may())))
    }
    fn read_target(&self, _n: NodeId) -> Result<LiveTarget, ReadErr> {
        Err(ReadErr::Gone)
    }
    fn secure_focus(&self, _pid: i32) -> bool {
        false
    }
    fn window_frame(&self, _pid: i32) -> Option<Rect> {
        Some(Rect {
            x: 0.0,
            y: 0.0,
            w: 800.0,
            h: 600.0,
        })
    }
    fn element_pid_at(&self, _x: f64, _y: f64) -> Option<i32> {
        Some(self.pid)
    }
    fn frontmost_pid(&self) -> Option<i32> {
        Some(self.pid)
    }
    fn ax_press(&self, _n: NodeId) -> i32 {
        0
    }
    fn ax_show_menu(&self, _n: NodeId) -> i32 {
        0
    }
    fn ax_raise(&self, _pid: i32, _n: Option<NodeId>) -> i32 {
        0
    }
    fn ax_set_value(&self, _n: NodeId, _text: &str) -> i32 {
        0
    }
    fn ax_focus(&self, _n: NodeId) -> i32 {
        0
    }
    fn ax_menu_path(&self, _pid: i32, _items: &[String]) -> i32 {
        0
    }
    fn read_value(&self, _n: NodeId) -> Option<String> {
        None
    }
    fn post(&self, pid: i32, ev: &SyntheticEvent) -> Result<(), PostErr> {
        let mut up = ev.clone();
        if let RawEvent::Mouse { kind, .. } = &mut up.kind {
            match kind {
                MouseKind::Down => {
                    *kind = MouseKind::Up;
                    *self.pressed.lock().unwrap() = Some(up);
                }
                MouseKind::Up => *self.pressed.lock().unwrap() = None,
                _ => {}
            }
        }
        self.world.send(pid, ev);
        Ok(())
    }
    fn post_hid(&self, ev: &SyntheticEvent) -> Result<(), PostErr> {
        self.world.send(0, ev);
        Ok(())
    }
    fn open_app(&self, _argv: &[String]) -> Result<(), i32> {
        Ok(())
    }
    fn drain_events(&self) -> Vec<DeskEvent> {
        Vec::new()
    }
    fn sleep_ms(&self, ms: u64) {
        if self.world.waits.fetch_add(1, SeqCst) + 1 == self.world.panic_at_wait {
            // Without the panic hook: no thousand messages from the property.
            std::panic::resume_unwind(Box::new("a fault in the middle of an act"));
        }
        self.world.clock.fetch_add(ms, SeqCst);
        if self.world.real {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }
    fn now_ms(&self) -> u64 {
        if self.world.real {
            return super::executor::Clock::now_ms(&super::executor::SystemClock);
        }
        self.world.clock.load(SeqCst)
    }
}

struct Desk {
    world: Arc<World>,
    holds: Arc<Holds>,
}

impl Desk {
    fn new(world: World) -> Desk {
        let world = Arc::new(world);
        let holds = Arc::new(Holds::unwatched(Box::new(Wire(world.clone()))));
        Desk { world, holds }
    }

    fn watched(world: World) -> Desk {
        let world = Arc::new(world);
        let holds = Arc::new(Holds::new(Box::new(Wire(world.clone()))));
        Desk { world, holds }
    }

    fn act_in(&self, pid: i32, action: Action) -> Actuation {
        let hand = Hand {
            world: self.world.clone(),
            holds: self.holds.clone(),
            pid,
            pressed: Mutex::default(),
        };
        let a = ResolvedAction {
            action,
            target: None,
            pid,
            bundle_id: "com.example.game".into(),
        };
        actuate(&hand, &a, None)
    }

    fn act(&self, action: Action) -> Actuation {
        self.act_in(APP, action)
    }

    fn down(&self) -> Vec<String> {
        self.world.down()
    }
}

fn key(name: &str, hold: Hold) -> Action {
    let (shift, key) = match name.strip_prefix("shift+") {
        Some(k) => (true, k),
        None => (false, name),
    };
    Action::Key(KeyCombo {
        key: key.into(),
        shift,
        hold,
        ..KeyCombo::default()
    })
}

fn switcher(hold: Hold) -> Action {
    Action::Key(KeyCombo {
        key: "tab".into(),
        cmd: true,
        hold,
        ..KeyCombo::default()
    })
}

fn mouse(hold: Hold) -> Action {
    click(MouseButton::Left, 1, hold)
}

fn click(button: MouseButton, count: u8, hold: Hold) -> Action {
    Action::ClickAt {
        x: 30.0,
        y: 40.0,
        button,
        count,
        mods: Mods {
            hold,
            ..Mods::default()
        },
    }
}

// ---- what holding does

#[test]
fn a_key_is_held_for_its_time_and_only_once_pressed() {
    let d = Desk::new(World::new());
    let began = d.world.clock.load(SeqCst);
    let r = d.act(key("space", Hold::For(800)));
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(d.world.kinds(), ["49+", "49-"], "no repeats");
    assert!(d.world.clock.load(SeqCst) - began >= 800);
}

#[test]
fn a_key_stays_down_across_other_keys_and_is_let_go_by_name() {
    let d = Desk::new(World::new());
    let r = d.act(key("right", Hold::Open));
    assert_eq!(r.delivery, Delivery::Sent);
    d.act(key("space", Hold::Tap));
    d.act(mouse(Hold::Tap));
    d.act(key("up", Hold::Open));
    d.act(Action::Release(Release::Key("right".into())));
    assert_eq!(d.down(), ["key 126 of 42"]);
    let r = d.act(Action::Release(Release::All));
    assert_eq!(
        (r.delivery, r.verify),
        (Delivery::Sent, VerifyOutcome::Verified)
    );
    assert_eq!(
        d.world.kinds(),
        ["124+", "49+", "49-", "Move", "Down", "Up", "Restore", "126+", "124-", "126-"]
    );
}

#[test]
fn the_mouse_button_stays_down_at_its_point_and_the_pointer_goes_back_after_it() {
    for (action, after) in [
        (mouse(Hold::For(600)), None),
        (mouse(Hold::Open), Some(Action::Release(Release::Mouse))),
        // Another use of the mouse begins with the button up.
        (mouse(Hold::Open), Some(Action::Scroll { dy: 1 })),
    ] {
        let d = Desk::new(World::new());
        assert_eq!(d.act(action).delivery, Delivery::Sent);
        if let Some(next) = after {
            assert_eq!(d.down(), ["mouse"]);
            d.act(key("a", Hold::Tap));
            assert_eq!(d.down(), ["mouse"], "a key does not lift the button");
            d.act(next);
        }
        let all = d.world.kinds();
        let is_key = |k: &&String| k.ends_with(['+', '-']);
        let mouse: Vec<&String> = all.iter().filter(|k| !is_key(k)).collect();
        assert_eq!(mouse[..4], ["Move", "Down", "Up", "Restore"]);
        assert!(d.down().is_empty());
    }
}

#[test]
fn what_is_held_is_let_go_before_an_act_it_does_not_belong_to() {
    // The app switcher would see the held key too.
    for next in [
        Action::OpenApp("Notes".into()),
        Action::Raise,
        switcher(Hold::Tap),
    ] {
        let d = Desk::new(World::new());
        d.act(key("right", Hold::Open));
        d.act(next.clone());
        assert!(d.down().is_empty(), "{next:?}");
        assert_eq!(d.world.kinds()[1], "124-", "{next:?}: before it");
    }
    let d = Desk::new(World::new());
    d.act(key("right", Hold::Open));
    d.act_in(OTHER_APP, key("right", Hold::Open));
    assert_eq!(d.down(), ["key 124 of 43"]);
}

#[test]
fn a_system_shortcut_a_right_click_and_a_double_click_cannot_be_held() {
    let d = Desk::new(World::new());
    for a in [
        switcher(Hold::Open),
        click(MouseButton::Right, 1, Hold::For(100)),
        click(MouseButton::Left, 2, Hold::For(100)),
    ] {
        let r = d.act(a.clone());
        assert!(matches!(r.delivery, Delivery::NotPerformed(_)), "{a:?}");
    }
    assert!(d.world.kinds().is_empty());
}

#[test]
fn a_hold_cut_short_says_so() {
    let d = Desk::new(World {
        stop_at_check: 20,
        ..World::new()
    });
    let r = d.act(key("space", Hold::For(5000)));
    assert_eq!(r.delivery, Delivery::SentUncertain);
    assert!(d.down().is_empty());
    assert!(d.world.clock.load(SeqCst) < 2_000);
}

// ---- the watcher, with its real thread

fn until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn the_watcher_lets_go_when_the_gate_refuses_and_nobody_else_does_anything() {
    let d = Desk::watched(World::new());
    d.act(key("right", Hold::Open));
    d.act(mouse(Hold::Open));
    std::thread::sleep(WATCH * 5);
    assert_eq!(d.down().len(), 2, "nothing is wrong yet");
    d.world.stopped.store(true, SeqCst);
    until("the watcher never let go", || d.down().is_empty());
    // And again after it had nothing to do.
    d.world.stopped.store(false, SeqCst);
    d.act(key("left", Hold::Open));
    assert_eq!(d.down(), ["key 123 of 42"]);
    d.world.stopped.store(true, SeqCst);
    until("the watcher did not come back", || d.down().is_empty());
}

#[test]
fn what_hangs_is_let_go_when_its_longest_time_is_over() {
    let world = Arc::new(World::new());
    let holds = Holds::new(Box::new(Wire(world.clone())));
    let event = |down| {
        SyntheticEvent::new(RawEvent::Key {
            code: 49,
            down,
            flags: 0,
        })
    };
    let most = Duration::from_millis(30);
    let events = (event(true), event(false));
    let gate: Gate = Arc::new(|| Ok(()));
    holds.press(Held::Key(49), APP, events, gate, most).unwrap();
    until("it is still down", || world.down().is_empty());
}

/// Prints how exact a hold is with `--nocapture`.
#[test]
fn a_hold_lasts_as_long_as_it_was_asked_to() {
    for ms in [50u16, 120, 300] {
        let d = Desk::watched(World {
            real: true,
            ..World::new()
        });
        d.act(key("space", Hold::For(ms)));
        let wire = d.world.wire.lock().unwrap();
        let lasted = wire[1].2 - wire[0].2;
        println!("hold {ms} ms lasted {lasted:?}");
        // The clock counts whole milliseconds.
        assert!(lasted + Duration::from_millis(2) >= Duration::from_millis(ms.into()));
    }
}

// ---- whatever happens

#[derive(Clone, Copy, Debug)]
enum Ending {
    /// The turn is over: the executor lets go.
    Turn,
    /// Nobody does anything any more: the watcher looks when the longest time is over.
    Hang,
    /// The desk is gone.
    Gone,
}

fn hold() -> impl Strategy<Value = Hold> {
    prop_oneof![
        Just(Hold::Tap),
        (50u16..400).prop_map(Hold::For),
        Just(Hold::Open)
    ]
}

fn command() -> impl Strategy<Value = (i32, Action)> {
    let name = || prop::sample::select(vec!["right", "space", "a", "shift+right"]);
    let bare = |k: &str| k.trim_start_matches("shift+").to_string();
    let act = prop_oneof![
        6 => (name(), hold()).prop_map(|(k, h)| key(k, h)),
        3 => hold().prop_map(mouse),
        2 => name().prop_map(move |k| Action::Release(Release::Key(bare(k)))),
        1 => Just(Action::Release(Release::Mouse)),
        1 => Just(Action::Release(Release::All)),
        1 => Just(Action::Hover { x: 5.0, y: 6.0 }),
        1 => Just(Action::Scroll { dy: 1 }),
        1 => Just(Action::DragAt { from: (1.0, 2.0), to: (300.0, 90.0) }),
        1 => Just(Action::OpenApp("Notes".into())),
        1 => Just(switcher(Hold::Tap)),
    ];
    (prop_oneof![9 => Just(APP), 1 => Just(OTHER_APP)], act)
}

fn at_most(n: u32) -> impl Strategy<Value = u32> {
    prop_oneof![Just(NEVER), 1..n]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2_000, ..ProptestConfig::default() })]

    /// A stop at any question or event, a fault in any wait, an event that cannot be sent, and any end: nothing stays
    /// down, and nothing comes up that Atlas did not press (`World::down`).
    #[test]
    fn nothing_is_ever_left_down(
        commands in prop::collection::vec(command(), 1..10),
        stop_at_check in at_most(60),
        stop_at_event in at_most(30),
        panic_at_wait in at_most(80),
        lost_event in at_most(12),
        ending in prop::sample::select(vec![Ending::Turn, Ending::Hang, Ending::Gone]),
    ) {
        let desk = Desk::new(World {
            stop_at_check,
            stop_at_event,
            panic_at_wait,
            lost_event,
            ..World::new()
        });
        let world = desk.world.clone();
        for (pid, action) in commands {
            let done = catch_unwind(AssertUnwindSafe(|| desk.act_in(pid, action)));
            if done.is_err() || world.stopped.load(SeqCst) {
                break;
            }
        }
        let now = Instant::now();
        if world.stopped.load(SeqCst) {
            desk.holds.look(now);
        }
        match ending {
            _ if world.stopped.load(SeqCst) => {}
            Ending::Turn => desk.holds.release_all(),
            Ending::Hang => desk.holds.look(now + LONGEST + WATCH),
            Ending::Gone => {}
        }
        if matches!(ending, Ending::Gone) {
            drop(desk);
        } else {
            // The watcher's next look: an up that could not be sent goes out now.
            desk.holds.look(now);
        }
        prop_assert_eq!(world.down(), Vec::<String>::new());
    }
}
