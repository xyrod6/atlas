// The pure part of the on-screen presence, `overlay.rs`: the step label, the screen
// geometry (AX coordinates are top-left, Cocoa's are bottom-left), the highlight payload the overlay
// window reads and the HUD mode. The native windows are not tested here (they need a display).

use serde_json::json;

use super::action::{Action, KeyCombo};
use super::actuate::{anchor_of, Anchor};
use super::fakes::FakeDesktop;
use super::model::Rect;
use super::overlay::*;

fn r(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

fn anchor_titled(title: &str, desc: &str) -> Anchor {
    let mut desk = FakeDesktop::mail();
    let id = desk.id_of("Reply");
    let mut a = anchor_of(&desk.snapshot(1), id);
    a.identity.title = title.to_string();
    a.identity.desc = desc.to_string();
    a
}

// ---------------------------------------------------------------------------
// step_text: what the pill says while an action runs
// ---------------------------------------------------------------------------

#[test]
fn a_press_names_the_target_by_title_then_description() {
    assert_eq!(
        step_text(&Action::Press, Some(&anchor_titled("Reply", ""))),
        "Pressing Reply"
    );
    assert_eq!(
        step_text(&Action::Press, Some(&anchor_titled("", "Close tab"))),
        "Pressing Close tab"
    );
}

#[test]
fn an_unnamed_or_unknown_target_gets_a_generic_label() {
    assert_eq!(
        step_text(&Action::Press, Some(&anchor_titled("", ""))),
        "Pressing a control"
    );
    assert_eq!(step_text(&Action::Press, None), "Pressing a control");
}

#[test]
fn every_other_action_has_a_short_label_and_never_echoes_typed_text() {
    assert_eq!(
        step_text(&Action::TypeText("hunter2".into()), None),
        "Typing"
    );
    assert_eq!(
        step_text(&Action::SetValue("hunter2".into()), None),
        "Setting a value"
    );
    assert_eq!(step_text(&Action::Raise, None), "Raising the window");
    assert_eq!(step_text(&Action::Scroll { dy: -3 }, None), "Scrolling");
    assert_eq!(
        step_text(&Action::ShowMenu, Some(&anchor_titled("Reply", ""))),
        "Opening the menu of Reply"
    );
    assert_eq!(
        step_text(&Action::OpenApp("TextEdit".into()), None),
        "Opening TextEdit"
    );
    assert_eq!(
        step_text(
            &Action::MenuPath(vec!["File".into(), "New Window".into()]),
            None
        ),
        "Choosing File > New Window"
    );
    let k = step_text(
        &Action::Key(KeyCombo {
            key: "t".into(),
            cmd: true,
            ..Default::default()
        }),
        None,
    );
    assert_eq!(k, "Pressing a key");
}

#[test]
fn step_labels_are_one_clipped_line_without_control_or_bidi_characters() {
    let long = "x".repeat(200);
    let t = step_text(&Action::Press, Some(&anchor_titled(&long, "")));
    assert!(
        t.chars().count() <= "Pressing ".len() + STEP_LABEL_CLIP + 1,
        "{t}"
    );
    assert!(t.ends_with('…'), "{t}");

    let t = step_text(
        &Action::Press,
        Some(&anchor_titled("Re\nply\u{202E}evil\u{0}", "")),
    );
    assert!(!t.chars().any(|c| c.is_control()), "{t:?}");
    assert!(!t.contains('\u{202E}'), "{t:?}");
    assert!(t.starts_with("Pressing Re"), "{t:?}");
}

// ---------------------------------------------------------------------------
// screen_for_rect: which screen holds the target
// ---------------------------------------------------------------------------

#[test]
fn the_screen_is_the_one_with_the_largest_overlap() {
    let screens = [r(0.0, 0.0, 1440.0, 900.0), r(1440.0, 0.0, 1920.0, 1080.0)];
    assert_eq!(
        screen_for_rect(&r(100.0, 100.0, 50.0, 20.0), &screens),
        Some(0)
    );
    assert_eq!(
        screen_for_rect(&r(1500.0, 10.0, 50.0, 20.0), &screens),
        Some(1)
    );
    // Straddling the seam: 30 px on the left screen, 70 px on the right one.
    assert_eq!(
        screen_for_rect(&r(1410.0, 10.0, 100.0, 20.0), &screens),
        Some(1)
    );
}

#[test]
fn a_screen_can_sit_above_or_left_of_the_primary_one() {
    // AX coordinates are signed: a screen to the left or above the primary has negative origin.
    let screens = [
        r(0.0, 0.0, 1440.0, 900.0),
        r(-1920.0, -180.0, 1920.0, 1080.0),
    ];
    assert_eq!(
        screen_for_rect(&r(-500.0, 40.0, 80.0, 24.0), &screens),
        Some(1)
    );
}

#[test]
fn a_rect_on_no_screen_or_with_no_screens_has_no_screen() {
    let screens = [r(0.0, 0.0, 100.0, 100.0)];
    assert_eq!(
        screen_for_rect(&r(500.0, 500.0, 10.0, 10.0), &screens),
        None
    );
    assert_eq!(screen_for_rect(&r(0.0, 0.0, 10.0, 10.0), &[]), None);
}

#[test]
fn a_zero_size_rect_on_a_screen_still_finds_it_and_a_non_finite_one_does_not() {
    let screens = [r(0.0, 0.0, 100.0, 100.0)];
    assert_eq!(
        screen_for_rect(&r(10.0, 10.0, 0.0, 0.0), &screens),
        Some(0),
        "a point is on the screen it is in"
    );
    assert_eq!(
        screen_for_rect(&r(f64::NAN, 10.0, 5.0, 5.0), &screens),
        None
    );
    assert_eq!(
        screen_for_rect(&r(10.0, f64::INFINITY, 5.0, 5.0), &screens),
        None
    );
}

// ---------------------------------------------------------------------------
// flip_y: AX (top-left) <-> Cocoa (bottom-left)
// ---------------------------------------------------------------------------

#[test]
fn flipping_y_measures_from_the_other_edge_of_the_primary_screen() {
    // A 1440x900 primary screen: the AX rect at the very top is at the very top of Cocoa space too.
    assert_eq!(
        flip_y(&r(0.0, 0.0, 1440.0, 900.0), 900.0),
        r(0.0, 0.0, 1440.0, 900.0)
    );
    assert_eq!(
        flip_y(&r(10.0, 20.0, 30.0, 40.0), 900.0),
        r(10.0, 840.0, 30.0, 40.0)
    );
}

#[test]
fn flipping_y_twice_is_the_identity() {
    let a = r(-120.5, 33.25, 77.0, 19.5);
    assert_eq!(flip_y(&flip_y(&a, 1117.0), 1117.0), a);
}

// ---------------------------------------------------------------------------
// hud_frame: bottom centre of the screen the focused app is on
// ---------------------------------------------------------------------------

#[test]
fn the_hud_sits_bottom_centre_above_the_dock_margin() {
    let screen = r(0.0, 0.0, 1440.0, 900.0);
    let f = hud_frame(&screen, (560.0, 220.0));
    assert_eq!((f.w, f.h), (560.0, 220.0));
    assert_eq!(f.x, 440.0, "centred");
    assert_eq!(
        f.y,
        900.0 - 220.0 - HUD_BOTTOM_MARGIN,
        "bottom edge a fixed margin above the screen bottom"
    );
}

#[test]
fn the_hud_follows_a_screen_that_is_not_at_the_origin() {
    let screen = r(1440.0, -100.0, 1920.0, 1080.0);
    let f = hud_frame(&screen, (560.0, 220.0));
    assert_eq!(f.x, 1440.0 + (1920.0 - 560.0) / 2.0);
    assert_eq!(f.y, -100.0 + 1080.0 - 220.0 - HUD_BOTTOM_MARGIN);
}

#[test]
fn the_hud_shrinks_to_a_screen_narrower_than_itself() {
    let f = hud_frame(&r(0.0, 0.0, 300.0, 200.0), (560.0, 220.0));
    assert!(f.w <= 300.0 && f.h <= 200.0, "{f:?}");
    assert!(f.x >= 0.0 && f.y >= 0.0, "{f:?}");
}

// ---------------------------------------------------------------------------
// highlight_payload: the screen origin the overlay window needs
// ---------------------------------------------------------------------------

#[test]
fn the_highlight_payload_gains_the_screen_the_outline_is_drawn_on() {
    let ev = json!({"type": "highlight", "rect": {"x": 1500.0, "y": 80.0, "w": 64.0, "h": 22.0}, "action_id": 4});
    let out = highlight_payload(ev.clone(), &r(1440.0, 0.0, 1920.0, 1080.0));
    assert_eq!(
        out["screen"],
        json!({"x": 1440.0, "y": 0.0, "w": 1920.0, "h": 1080.0})
    );
    assert_eq!(
        out["rect"], ev["rect"],
        "the rect stays in global coordinates"
    );
    assert_eq!(out["action_id"], 4);
    assert_eq!(out["type"], "highlight");
}

#[test]
fn the_highlight_rect_is_read_back_from_the_payload() {
    let ev = json!({"type": "highlight", "rect": {"x": 1.0, "y": 2.0, "w": 3.0, "h": 4.0}, "action_id": 4});
    assert_eq!(highlight_rect(&ev), Some(r(1.0, 2.0, 3.0, 4.0)));
    assert_eq!(
        highlight_rect(&json!({"type": "highlight_clear", "action_id": 4})),
        None
    );
    assert_eq!(
        highlight_rect(&json!({"type": "highlight", "rect": {"x": 1.0}})),
        None
    );
    assert_eq!(
        highlight_rect(&json!({"type": "highlight", "rect": "x"})),
        None
    );
}

// ---------------------------------------------------------------------------
// HudMode
// ---------------------------------------------------------------------------

#[test]
fn the_hud_mode_has_exactly_three_wire_names() {
    assert_eq!(HudMode::parse("hidden"), Some(HudMode::Hidden));
    assert_eq!(HudMode::parse("passive"), Some(HudMode::Passive));
    assert_eq!(HudMode::parse("interactive"), Some(HudMode::Interactive));
    for bad in ["", "Hidden", "interactive ", "key", "show", "1"] {
        assert_eq!(HudMode::parse(bad), None, "{bad:?}");
    }
}

// ---------------------------------------------------------------------------
// The host seam: what the Tauri side does with events and commands
// ---------------------------------------------------------------------------

use std::sync::{Arc, Mutex};

use super::commands;
use super::runtime::{UiState, VoiceState};
use super::{AtlasStatus, Availability};

/// Records every call; `highlight` answers `screen` (None = the rect is on no screen).
struct FakeHost {
    calls: Mutex<Vec<String>>,
    screen: Option<Rect>,
}

impl FakeHost {
    fn on_screen(screen: Rect) -> FakeHost {
        FakeHost {
            calls: Mutex::new(Vec::new()),
            screen: Some(screen),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl OverlayHost for FakeHost {
    fn activate(&self) {
        self.calls.lock().unwrap().push("activate".into());
    }
    fn deactivate(&self) {
        self.calls.lock().unwrap().push("deactivate".into());
    }
    fn hud(&self, mode: HudMode) {
        self.calls.lock().unwrap().push(format!("hud:{mode:?}"));
    }
    fn highlight(&self, rect: &Rect) -> Option<Rect> {
        self.calls.lock().unwrap().push(format!(
            "highlight:{},{},{},{}",
            rect.x, rect.y, rect.w, rect.h
        ));
        self.screen
    }
    fn highlight_hide(&self) {
        self.calls.lock().unwrap().push("highlight_hide".into());
    }
    fn hud_drag(&self) {
        self.calls.lock().unwrap().push("hud_drag".into());
    }
    fn hud_reset(&self) {
        self.calls.lock().unwrap().push("hud_reset".into());
    }
    fn hud_pill(&self, rect: &Rect) {
        self.calls.lock().unwrap().push(format!(
            "hud_pill:{},{},{},{}",
            rect.x, rect.y, rect.w, rect.h
        ));
    }
}

const SCREEN_2: Rect = Rect {
    x: 1440.0,
    y: 0.0,
    w: 1920.0,
    h: 1080.0,
};

fn highlight_ev() -> serde_json::Value {
    json!({"type": "highlight", "rect": {"x": 1500.0, "y": 80.0, "w": 64.0, "h": 22.0}, "action_id": 4})
}

#[test]
fn a_highlight_is_placed_on_its_screen_and_forwarded_with_that_screen() {
    let host = FakeHost::on_screen(SCREEN_2);
    let out = route_ui_event(&host, "atlas://highlight", highlight_ev()).expect("forwarded");
    assert_eq!(host.calls(), vec!["highlight:1500,80,64,22"]);
    assert_eq!(out, highlight_payload(highlight_ev(), &SCREEN_2));
}

#[test]
fn a_highlight_on_no_screen_is_dropped() {
    let host = FakeHost {
        calls: Mutex::new(Vec::new()),
        screen: None,
    };
    assert_eq!(
        route_ui_event(&host, "atlas://highlight", highlight_ev()),
        None
    );
    assert_eq!(host.calls().len(), 1, "the host was asked and said no");
}

#[test]
fn a_malformed_highlight_never_reaches_the_host() {
    let host = FakeHost::on_screen(SCREEN_2);
    let bad = json!({"type": "highlight", "rect": {"x": 1.0}, "action_id": 4});
    assert_eq!(route_ui_event(&host, "atlas://highlight", bad), None);
    assert!(host.calls().is_empty());
}

#[test]
fn every_other_event_passes_through_untouched() {
    let host = FakeHost::on_screen(SCREEN_2);
    for (ev, payload) in [
        (
            "atlas://highlight",
            json!({"type": "highlight_clear", "action_id": 4}),
        ),
        // (`step` is a scene event, drawn by the speech bubble:
        // `a_scene_event_goes_out_with_the_layout_of_the_windows`.)
        (
            "atlas://state",
            json!({"type": "state", "state": "idle", "voice": "absent", "reason": null}),
        ),
        (
            "atlas://receipt",
            json!({"type": "receipt", "action_id": 4}),
        ),
    ] {
        assert_eq!(
            route_ui_event(&host, ev, payload.clone()),
            Some(payload),
            "{ev}"
        );
    }
    assert!(host.calls().is_empty(), "{:?}", host.calls());
}

#[test]
fn the_hud_mode_command_sets_the_mode_it_is_given() {
    let host = FakeHost::on_screen(SCREEN_2);
    for (name, mode) in [
        ("hidden", "Hidden"),
        ("passive", "Passive"),
        ("interactive", "Interactive"),
    ] {
        commands::hud_set_mode(&host, name).unwrap();
        assert_eq!(host.calls().last().unwrap(), &format!("hud:{mode}"));
    }
}

#[test]
fn the_hud_mode_command_refuses_an_unknown_mode_and_changes_nothing() {
    let host = FakeHost::on_screen(SCREEN_2);
    assert!(commands::hud_set_mode(&host, "key").is_err());
    assert!(commands::hud_set_mode(&host, "").is_err());
    assert!(host.calls().is_empty());
}

#[test]
fn hiding_the_outline_is_never_gated() {
    let host = FakeHost::on_screen(SCREEN_2);
    commands::highlight_hide(&host);
    assert_eq!(host.calls(), vec!["highlight_hide"]);
}

fn status(availability: Availability) -> AtlasStatus {
    AtlasStatus {
        availability,
        state: UiState::Idle,
        voice: VoiceState::Absent,
        reason: None,
        target_app: None,
    }
}

#[test]
fn the_windows_exist_exactly_while_atlas_runs() {
    let host = FakeHost::on_screen(SCREEN_2);
    commands::sync_overlay(&host, &status(Availability::Running));
    for a in [
        Availability::Unsupported,
        Availability::NeedsPermission,
        Availability::Stopped,
        Availability::Failed,
    ] {
        commands::sync_overlay(&host, &status(a));
    }
    let calls = host.calls();
    assert_eq!(calls[0], "activate");
    // Running shows the HUD pill passive right away; it stays up until Atlas stops.
    assert_eq!(calls[1], "hud:Passive");
    assert!(calls[2..].iter().all(|c| c == "deactivate"), "{calls:?}");
    assert_eq!(calls.len(), 6);
}

#[test]
fn during_the_setup_or_without_a_permission_no_window_is_there() {
    let host = Arc::new(FakeHost::on_screen(SCREEN_2));
    let may = Arc::new(AtomicBool::new(false));
    let m = may.clone();
    let gate = WhenReady::new(host.clone(), move || m.load(Ordering::SeqCst));
    gate.look();
    assert!(!gate.held_back(), "Atlas does not run");
    // The last page of the setup starts it.
    commands::sync_overlay(&gate, &status(Availability::Running));
    gate.look();
    gate.hud(HudMode::Interactive);
    gate.track("confirm", None);
    assert!(gate.held_back());
    assert!(route_ui_event(&gate, "atlas://highlight", highlight_ev()).is_none());
    assert!(host.calls().is_empty(), "{:?}", host.calls());
    // What they would show is for the main window, as it is.
    for channel in SCENE_CHANNELS {
        let ev = json!({"type": channel, "text": "Done"});
        let out = route_ui_event(&gate, &format!("atlas://{channel}"), ev.clone());
        assert_eq!(out, Some(ev));
    }
    // All is there: by itself, and once.
    may.store(true, Ordering::SeqCst);
    gate.look();
    gate.look();
    assert!(!gate.held_back());
    assert_eq!(host.calls(), ["activate", "hud:Passive"]);
    // A permission is taken away, and Atlas is switched off.
    may.store(false, Ordering::SeqCst);
    gate.look();
    assert!(gate.held_back());
    assert_eq!(host.calls()[2..], ["deactivate"]);
    commands::sync_overlay(&gate, &status(Availability::Stopped));
    gate.look();
    assert!(host.calls()[3..].iter().all(|c| c == "deactivate"));
}

#[test]
fn switched_off_only_the_pill_stays_and_it_can_be_switched_on_there() {
    let host = Arc::new(FakeHost::on_screen(SCREEN_2));
    let may = Arc::new(AtomicBool::new(true));
    let m = may.clone();
    let gate = WhenReady::new(host.clone(), move || m.load(Ordering::SeqCst));
    gate.look();
    assert!(host.calls().is_empty(), "before the first start");
    commands::sync_overlay(&gate, &status(Availability::Running));
    let before = host.calls().len();
    commands::sync_overlay(&gate, &status(Availability::Stopped));
    gate.look();
    // The pages begin anew (`deactivate` tells them), and the pill is there again.
    let calls = host.calls()[before..].to_vec();
    assert_eq!(calls, ["deactivate", "activate", "hud:Passive"]);
    assert!(!gate.held_back());
    gate.hud_drag();
    gate.hud_pill(&r(1.0, 2.0, 30.0, 20.0));
    assert_eq!(
        host.calls()[before + 3..],
        ["hud_drag", "hud_pill:1,2,30,20"]
    );
    // Nothing else is shown over the other apps.
    let n = host.calls().len();
    assert!(route_ui_event(&gate, "atlas://highlight", highlight_ev()).is_none());
    gate.track("confirm", None);
    assert!(gate.scenes().is_none() && gate.scene_layout().is_none());
    assert_eq!(host.calls().len(), n);
    // A permission goes: nor does the pill lie over what macOS asks. And it comes back.
    for (there, want) in [(false, "deactivate"), (true, "hud:Passive")] {
        may.store(there, Ordering::SeqCst);
        gate.look();
        assert_eq!(host.calls().last().unwrap(), want);
    }
    commands::sync_overlay(&gate, &status(Availability::Running));
    assert!(route_ui_event(&gate, "atlas://highlight", highlight_ev()).is_some());
    // Atlas that cannot start has no pill.
    commands::sync_overlay(&gate, &status(Availability::NeedsPermission));
    gate.look();
    assert_eq!(host.calls().last().unwrap(), "deactivate");
}

#[test]
fn no_overlay_does_nothing_and_places_nothing() {
    let host = NoOverlay;
    host.activate();
    host.hud(HudMode::Interactive);
    assert_eq!(host.highlight(&r(0.0, 0.0, 10.0, 10.0)), None);
    host.highlight_hide();
    host.deactivate();
}

// ---------------------------------------------------------------------------
// The scene windows (cursor, answers, point, ink)
// ---------------------------------------------------------------------------

use super::confirm::ConfirmRequest;
use super::runtime::{CursorPhase, Ink, InkColor, InkShape, SayKind, UiEvent};

/// A host with scene windows: answers `layout`, records what it was asked.
struct SceneHost {
    layout: Option<SceneLayout>,
    calls: Mutex<Vec<String>>,
}

impl OverlayHost for SceneHost {
    fn activate(&self) {}
    fn deactivate(&self) {}
    fn hud(&self, _mode: HudMode) {}
    fn highlight(&self, _rect: &Rect) -> Option<Rect> {
        None
    }
    fn highlight_hide(&self) {}
    fn scenes(&self) -> Option<SceneLayout> {
        self.calls.lock().unwrap().push("scenes".into());
        self.layout.clone()
    }
    fn scene_hide(&self, idx: usize) {
        self.calls.lock().unwrap().push(format!("scene_hide:{idx}"));
    }
}

fn two_displays() -> SceneLayout {
    SceneLayout {
        screens: vec![
            r(0.0, 0.0, 1440.0, 900.0),
            r(1440.0, -100.0, 1920.0, 1080.0),
        ],
        areas: vec![
            r(0.0, 38.0, 1440.0, 782.0),
            r(1440.0, -76.0, 1920.0, 1056.0),
        ],
        shown: 5,
        pill: Some((0, r(440.0, 640.0, 560.0, 260.0))),
        pointer: Some((900.0, 500.0)),
    }
}

fn scene_host(layout: Option<SceneLayout>) -> SceneHost {
    SceneHost {
        layout,
        calls: Mutex::new(Vec::new()),
    }
}

fn all_scene_events() -> Vec<UiEvent> {
    vec![
        UiEvent::Cursor {
            x: 10.5,
            y: 20.0,
            action_id: 7,
            label: Some("Reply".into()),
            phase: CursorPhase::Fly,
            ms: None,
        },
        UiEvent::Answer {
            text: "**hi**".into(),
            anchor: None,
        },
        UiEvent::Point {
            x: 1.0,
            y: 2.0,
            label: "Send".into(),
        },
        UiEvent::Ink(Ink {
            id: "k1".into(),
            shape: InkShape::Box,
            x: 1.0,
            y: 2.0,
            w: 3.0,
            h: 4.0,
            x2: None,
            y2: None,
            text: None,
            color: InkColor::Accent,
            size: None,
            points: None,
        }),
        // Cursor-first UI: the speech bubble's three sources go through the scene routing too, so the
        // windows are shown for them and they carry the layout and the pointer.
        UiEvent::Say {
            text: "Opening Calculator".into(),
            kind: SayKind::Say,
        },
        UiEvent::Step {
            action_id: 4,
            text: "Pressing Reply".into(),
        },
        UiEvent::Confirm(ConfirmRequest {
            id: "c1".into(),
            summary: "Press \"Send\"".into(),
            app: "Mail".into(),
            reason: "lexicon".into(),
            detail: Some("send".into()),
            expires_at_ms: 30_000,
            rect: Some(r(600.0, 400.0, 120.0, 40.0)),
        }),
    ]
}

#[test]
fn the_scene_events_have_the_contract_json() {
    assert_eq!(
        UiEvent::Cursor {
            x: 10.5,
            y: 20.0,
            action_id: 7,
            label: Some("Reply".into()),
            phase: CursorPhase::Press,
            ms: None,
        }
        .to_json(),
        json!({"type": "cursor", "x": 10.5, "y": 20.0, "action_id": "7", "label": "Reply", "phase": "press"})
    );
    assert_eq!(
        UiEvent::Cursor {
            x: 0.0,
            y: 0.0,
            action_id: 10,
            label: None,
            phase: CursorPhase::Rest,
            ms: None,
        }
        .to_json(),
        json!({"type": "cursor", "x": 0.0, "y": 0.0, "action_id": "10", "label": null, "phase": "rest"})
    );
    // A fly says how long it takes (the executor waits that long before the click).
    assert_eq!(
        UiEvent::Cursor {
            x: 1.0,
            y: 2.0,
            action_id: 3,
            label: None,
            phase: CursorPhase::Fly,
            ms: Some(380),
        }
        .to_json()["ms"],
        json!(380)
    );
    assert_eq!(
        UiEvent::Answer {
            text: "t".into(),
            anchor: Some(r(1.0, 2.0, 3.0, 4.0))
        }
        .to_json(),
        json!({"type": "answer", "text": "t", "x": 1.0, "y": 2.0, "w": 3.0, "h": 4.0})
    );
    assert_eq!(
        UiEvent::Answer {
            text: "t".into(),
            anchor: None
        }
        .to_json(),
        json!({"type": "answer", "text": "t", "x": null, "y": null, "w": null, "h": null})
    );
    assert_eq!(
        UiEvent::Point {
            x: 5.0,
            y: 6.0,
            label: "L".into()
        }
        .to_json(),
        json!({"type": "point", "x": 5.0, "y": 6.0, "label": "L"})
    );
    assert_eq!(
        UiEvent::Ink(Ink {
            id: "k2".into(),
            shape: InkShape::Arrow,
            x: 1.0,
            y: 2.0,
            w: 0.0,
            h: 0.0,
            x2: Some(9.0),
            y2: Some(8.0),
            text: None,
            color: InkColor::Yellow,
            size: None,
            points: None,
        })
        .to_json(),
        json!({"type": "ink", "id": "k2", "shape": "arrow", "x": 1.0, "y": 2.0, "w": 0.0, "h": 0.0, "x2": 9.0, "y2": 8.0, "text": null, "color": "yellow"})
    );
    assert_eq!(UiEvent::InkClear.to_json(), json!({"type": "ink_clear"}));
    // A note carries its text size, a freehand drawing its points; removing one mark.
    let note = Ink {
        id: "k3".into(),
        shape: InkShape::Note,
        x: 1.0,
        y: 2.0,
        w: 300.0,
        h: 80.0,
        x2: None,
        y2: None,
        text: Some("hi".into()),
        color: InkColor::Accent,
        size: Some(24.0),
        points: None,
    };
    assert_eq!(
        UiEvent::Ink(note.clone()).to_json(),
        json!({"type": "ink", "id": "k3", "shape": "note", "x": 1.0, "y": 2.0, "w": 300.0, "h": 80.0, "x2": null, "y2": null, "text": "hi", "color": "accent", "size": 24.0})
    );
    let path = Ink {
        shape: InkShape::Path,
        text: None,
        size: None,
        points: Some(vec![(1.0, 2.0), (3.0, 4.0)]),
        ..note
    };
    assert_eq!(
        UiEvent::Ink(path).to_json()["points"],
        json!([[1.0, 2.0], [3.0, 4.0]])
    );
    assert_eq!(
        UiEvent::InkRemove { id: "k3".into() }.to_json(),
        json!({"type": "ink_remove", "id": "k3"})
    );
    assert_eq!(
        UiEvent::InkRemove { id: "k3".into() }.channel(),
        "ink-remove"
    );
}

#[test]
fn every_ink_shape_and_colour_serializes_to_its_wire_name() {
    for (shape, name) in [
        (InkShape::Box, "box"),
        (InkShape::Circle, "circle"),
        (InkShape::Arrow, "arrow"),
        (InkShape::Label, "label"),
        (InkShape::Underline, "underline"),
        (InkShape::Note, "note"),
        (InkShape::Path, "path"),
    ] {
        let j = UiEvent::Ink(Ink {
            id: "i".into(),
            shape,
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            x2: None,
            y2: None,
            text: None,
            color: InkColor::Accent,
            size: None,
            points: None,
        })
        .to_json();
        assert_eq!(j["shape"], name);
    }
    for (color, name) in [
        (InkColor::Accent, "accent"),
        (InkColor::Red, "red"),
        (InkColor::Green, "green"),
        (InkColor::Yellow, "yellow"),
    ] {
        let j = UiEvent::Ink(Ink {
            id: "i".into(),
            shape: InkShape::Box,
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            x2: None,
            y2: None,
            text: None,
            color,
            size: None,
            points: None,
        })
        .to_json();
        assert_eq!(j["color"], name);
    }
}

#[test]
fn the_scene_events_use_the_contract_channels() {
    let chans: Vec<&str> = all_scene_events().iter().map(UiEvent::channel).collect();
    assert_eq!(
        chans,
        vec!["cursor", "answer", "point", "ink", "say", "step", "confirm"]
    );
    assert_eq!(UiEvent::InkClear.channel(), "ink-clear");
    for c in SCENE_CHANNELS {
        assert!(chans.contains(&c), "{c}");
    }
    // Cursor-first UI: the speech bubble's sources are drawn by the scene windows, so they are routed to them.
    for c in ["say", "step", "confirm"] {
        assert!(SCENE_CHANNELS.contains(&c), "{c} is a scene channel");
    }
}

#[test]
fn a_scene_event_goes_out_with_the_layout_of_the_windows() {
    let host = scene_host(Some(two_displays()));
    for ev in all_scene_events() {
        let name = format!("atlas://{}", ev.channel());
        let out = route_ui_event(&host, &name, ev.to_json()).expect("forwarded");
        assert_eq!(out["type"], ev.to_json()["type"]);
        assert_eq!(
            out["screens"],
            json!([{"x": 0.0, "y": 0.0, "w": 1440.0, "h": 900.0}, {"x": 1440.0, "y": -100.0, "w": 1920.0, "h": 1080.0}])
        );
        assert_eq!(
            out["pill"],
            json!({"x": 440.0, "y": 640.0, "w": 560.0, "h": 260.0})
        );
        assert_eq!(out["pill_screen"], 0);
        // Cursor-first UI: where the person's real pointer is, for a bubble that has no AI cursor yet.
        assert_eq!(out["pointer"], json!({"x": 900.0, "y": 500.0}), "{name}");
        // The event's own fields are untouched.
        for (k, v) in ev.to_json().as_object().unwrap() {
            assert_eq!(&out[k], v, "{name} {k}");
        }
    }
    assert_eq!(
        host.calls.lock().unwrap().len(),
        7,
        "the windows were shown once per event"
    );
}

#[test]
fn a_scene_event_with_no_pill_says_so() {
    let host = scene_host(Some(SceneLayout {
        screens: vec![r(0.0, 0.0, 800.0, 600.0)],
        areas: vec![r(0.0, 0.0, 800.0, 600.0)],
        shown: 0,
        pill: None,
        pointer: None,
    }));
    let ev = UiEvent::Point {
        x: 1.0,
        y: 1.0,
        label: "x".into(),
    };
    let out = route_ui_event(&host, "atlas://point", ev.to_json()).unwrap();
    assert_eq!(out["pill"], serde_json::Value::Null);
    assert_eq!(out["pill_screen"], serde_json::Value::Null);
    // No pointer known (a host that cannot read it): null, never missing.
    assert!(out.as_object().unwrap().contains_key("pointer"), "{out:?}");
    assert_eq!(out["pointer"], serde_json::Value::Null);
}

// ---- The scene windows for the bubble's "heard" row and its "Thinking…" status ------------------
//
// The scene windows are hidden while idle and shown by `route_ui_event` for a scene event. The bubble also draws what
// Atlas heard (the user's final transcript) and "Thinking…" (state thinking), but those events are not scene events, so
// the windows stayed hidden and nothing showed until a step or a say came. They show the windows too, and still go out
// to everyone else untouched in every field (the HUD listens to the same events). Only the USER's final counts: Atlas's
// own "Atlas: ..." finals carry no session, a typed command is stage typed, and a partial is not shown by the bubble (so
// it would show a window that never becomes busy and is never hidden again).

use super::runtime::TranscriptStage;

fn transcript_ev(session: Option<u64>, stage: TranscriptStage) -> UiEvent {
    UiEvent::Transcript {
        session,
        text: "open calculator".into(),
        stage,
    }
}

fn state_ev(state: UiState) -> UiEvent {
    UiEvent::State {
        state,
        voice: VoiceState::Connected,
        reason: None,
        target_app: None,
    }
}

/// Routes `ev` on its own channel through a scene host; the payload that goes out and what the host was asked.
fn route_scene(ev: &UiEvent) -> (Option<serde_json::Value>, Vec<String>) {
    let host = scene_host(Some(two_displays()));
    let out = route_ui_event(&host, &format!("atlas://{}", ev.channel()), ev.to_json());
    let calls = host.calls.lock().unwrap().clone();
    (out, calls)
}

#[test]
fn the_users_final_transcript_shows_the_scene_windows_and_goes_out_intact() {
    let ev = transcript_ev(Some(3), TranscriptStage::Final);
    let (out, calls) = route_scene(&ev);
    assert_eq!(
        calls,
        vec!["scenes".to_string()],
        "the windows are shown once"
    );
    let out = out.expect("forwarded");
    for (k, v) in ev.to_json().as_object().unwrap() {
        assert_eq!(&out[k], v, "{k} is untouched");
    }
}

#[test]
fn a_thinking_state_shows_the_scene_windows_and_goes_out_intact() {
    let ev = state_ev(UiState::Thinking);
    let (out, calls) = route_scene(&ev);
    assert_eq!(
        calls,
        vec!["scenes".to_string()],
        "the windows are shown once"
    );
    let out = out.expect("forwarded");
    for (k, v) in ev.to_json().as_object().unwrap() {
        assert_eq!(&out[k], v, "{k} is untouched");
    }
}

#[test]
fn a_transcript_with_no_session_does_not_show_the_scene_windows() {
    // Atlas's own final ("Atlas: Done") and a typed command have no session; neither is the user's voice.
    for stage in [TranscriptStage::Final, TranscriptStage::Typed] {
        let ev = transcript_ev(None, stage);
        let (out, calls) = route_scene(&ev);
        assert!(calls.is_empty(), "{stage:?}: {calls:?}");
        assert_eq!(
            out,
            Some(ev.to_json()),
            "{stage:?}: it still goes out, untouched"
        );
    }
}

#[test]
fn a_partial_transcript_does_not_show_the_scene_windows() {
    let ev = transcript_ev(Some(3), TranscriptStage::Partial);
    let (out, calls) = route_scene(&ev);
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(out, Some(ev.to_json()));
}

#[test]
fn the_states_that_draw_nothing_do_not_show_the_scene_windows() {
    for st in [UiState::Idle, UiState::Listening] {
        let ev = state_ev(st);
        let (out, calls) = route_scene(&ev);
        assert!(calls.is_empty(), "{st:?}: {calls:?}");
        assert_eq!(out, Some(ev.to_json()), "{st:?}");
    }
}

#[test]
fn with_no_scene_windows_these_events_still_reach_the_hud_untouched() {
    // A scene event is dropped when there is nothing to draw on; a transcript or a state is not: the HUD hears them.
    let host = scene_host(None);
    for ev in [
        transcript_ev(Some(3), TranscriptStage::Final),
        state_ev(UiState::Thinking),
    ] {
        let name = format!("atlas://{}", ev.channel());
        assert_eq!(
            route_ui_event(&host, &name, ev.to_json()),
            Some(ev.to_json()),
            "{name}"
        );
    }
}

#[test]
fn not_understood_and_other_transcript_channel_events_do_not_show_the_scene_windows() {
    // `not_understood` travels on the transcript channel too, with no `session`: the payload check must not misfire.
    let host = scene_host(Some(two_displays()));
    let p = serde_json::json!({"type": "not_understood", "text": "blah", "ambiguous": false});
    assert_eq!(
        route_ui_event(&host, "atlas://transcript", p.clone()),
        Some(p)
    );
    assert!(host.calls.lock().unwrap().is_empty());
}

// ---- Cursor-first UI: the speech bubble's events ------------------------------------------------------

#[test]
fn the_confirm_event_carries_the_targets_rect_or_null() {
    let mut req = ConfirmRequest {
        id: "c1".into(),
        summary: "Press \"Send\"".into(),
        app: "Mail".into(),
        reason: "lexicon".into(),
        detail: None,
        expires_at_ms: 9,
        rect: Some(r(600.0, 400.0, 120.0, 40.0)),
    };
    let j = UiEvent::Confirm(req.clone()).to_json();
    assert_eq!(
        j["rect"],
        json!({"x": 600.0, "y": 400.0, "w": 120.0, "h": 40.0})
    );
    assert_eq!(
        j["summary"], "Press \"Send\"",
        "the rest of the payload is unchanged"
    );
    req.rect = None;
    assert_eq!(
        UiEvent::Confirm(req).to_json()["rect"],
        serde_json::Value::Null
    );
}

#[test]
fn a_confirm_closed_passes_through_without_touching_the_windows() {
    let host = scene_host(Some(two_displays()));
    let p = UiEvent::ConfirmClosed {
        id: "c1".into(),
        outcome: super::runtime::ConfirmOutcome::Denied,
    }
    .to_json();
    assert_eq!(route_ui_event(&host, "atlas://confirm", p.clone()), Some(p));
    assert!(host.calls.lock().unwrap().is_empty());
}

#[test]
fn the_scene_payload_names_the_pointer_in_global_points() {
    let p = scene_payload(json!({"type": "say"}), &two_displays());
    assert_eq!(p["pointer"], json!({"x": 900.0, "y": 500.0}));
    let none = SceneLayout {
        pointer: None,
        ..two_displays()
    };
    let p = scene_payload(json!({"type": "say"}), &none);
    assert!(p.as_object().unwrap().contains_key("pointer"), "{p:?}");
    assert_eq!(p["pointer"], serde_json::Value::Null);
}

#[test]
fn hovering_is_a_step_the_person_can_read() {
    let t = step_text(&Action::Hover { x: 10.0, y: 20.0 }, None);
    assert!(t.starts_with("Hovering"), "{t}");
    assert!(!t.contains("Clicking") && !t.contains("Pressing"), "{t}");
}

/// The main window shows it too, and is the only place for a question that does not fit the bubble.
#[test]
fn a_question_for_the_window_needs_no_bubble() {
    let p = json!({"type": "confirm", "id": "c1", "in_window": true});
    let host = scene_host(None);
    assert_eq!(route_ui_event(&host, "atlas://confirm", p.clone()), Some(p));
}

#[test]
fn a_scene_event_with_no_windows_is_dropped() {
    let host = scene_host(None);
    for ev in all_scene_events() {
        let name = format!("atlas://{}", ev.channel());
        assert_eq!(route_ui_event(&host, &name, ev.to_json()), None, "{name}");
    }
}

#[test]
fn ink_remove_passes_through_without_touching_the_windows() {
    let host = scene_host(Some(two_displays()));
    let p = UiEvent::InkRemove { id: "k1".into() }.to_json();
    assert_eq!(
        route_ui_event(&host, "atlas://ink-remove", p.clone()),
        Some(p)
    );
    assert!(host.calls.lock().unwrap().is_empty());
}

#[test]
fn ink_clear_passes_through_without_touching_the_windows() {
    let host = scene_host(Some(two_displays()));
    let p = UiEvent::InkClear.to_json();
    assert_eq!(
        route_ui_event(&host, "atlas://ink-clear", p.clone()),
        Some(p)
    );
    assert!(host.calls.lock().unwrap().is_empty());
}

#[test]
fn a_scene_channel_with_a_foreign_payload_is_not_treated_as_a_scene_event() {
    let host = scene_host(Some(two_displays()));
    let p = json!({"type": "step", "action_id": 1, "text": "x"});
    assert_eq!(route_ui_event(&host, "atlas://cursor", p.clone()), Some(p));
    assert!(host.calls.lock().unwrap().is_empty());
}

#[test]
fn the_scene_hide_command_hides_the_window_it_names() {
    let host = scene_host(None);
    commands::scene_hide(&host, 2);
    assert_eq!(*host.calls.lock().unwrap(), vec!["scene_hide:2"]);
}

#[test]
fn a_host_without_scene_windows_has_none() {
    assert_eq!(NoOverlay.scenes(), None);
    NoOverlay.scene_hide(0);
}

// ---------------------------------------------------------------------------
// Movable HUD pill: the pure position model, its file, the IPC validation
// and the host seam. The native drag, hover catch and timers (`mac::overlay`) need a display and are not
// tested here; what keeps them safe (never key, never interactive) is pinned through the pure decisions
// they must use and through the command layer.
// ---------------------------------------------------------------------------

use proptest::prelude::*;

fn close(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

/// The pill inside the HUD box, in box coordinates: the mic dot (28 pt), bottom of the box,
/// centred (like atlas.css). Derived from `HUD_SIZE`, so the pure tests below hold whatever size the box has.
fn pill_in_box() -> Rect {
    r((HUD_SIZE.0 - 28.0) / 2.0, HUD_SIZE.1 - 28.0, 28.0, 28.0)
}

// ---- The box shrinks to fit a dot

#[test]
fn the_hud_box_is_a_small_box_around_the_mic_dot() {
    // It held a 560x260 pill with a transcript and a confirm sheet; now only a 28 pt dot (which grows a little while
    // hearing). A big box would hang off the screen edge for nothing and take the mouse where it covers.
    assert!(HUD_SIZE.0 <= 160.0 && HUD_SIZE.1 <= 160.0, "{HUD_SIZE:?}");
    let p = pill_in_box();
    assert!(p.w <= HUD_SIZE.0 && p.h <= HUD_SIZE.1);
    assert!(
        HUD_SIZE.0 >= 56.0 && HUD_SIZE.1 >= 56.0,
        "room for the dot at its hearing size: {HUD_SIZE:?}"
    );
}

fn on_screen(frame: &Rect, pill: &Rect) -> Rect {
    r(frame.x + pill.x, frame.y + pill.y, pill.w, pill.h)
}

fn inside(outer: &Rect, inner: &Rect) -> bool {
    const EPS: f64 = 1e-6;
    inner.x >= outer.x - EPS
        && inner.y >= outer.y - EPS
        && inner.x + inner.w <= outer.x + outer.w + EPS
        && inner.y + inner.h <= outer.y + outer.h + EPS
}

// ---- Hud_frame_at --------------------------------------------------------

#[test]
fn with_no_saved_spot_the_hud_is_exactly_where_it_always_was() {
    for usable in [
        r(0.0, 0.0, 1440.0, 900.0),
        r(1440.0, -100.0, 1920.0, 1080.0),
        r(0.0, 0.0, 300.0, 200.0), // smaller than the box: still shrinks like hud_frame
    ] {
        assert_eq!(
            hud_frame_at(&usable, HUD_SIZE, &pill_in_box(), None),
            hud_frame(&usable, HUD_SIZE),
            "{usable:?}"
        );
    }
}

#[test]
fn a_spot_puts_the_pills_top_left_at_that_fraction_of_the_usable_area() {
    let usable = r(0.0, 0.0, 1440.0, 900.0);
    let f = hud_frame_at(
        &usable,
        HUD_SIZE,
        &pill_in_box(),
        Some(HudSpot { fx: 0.5, fy: 0.5 }),
    );
    // Pill top-left on screen = (720, 450); the pill sits at `pill_in_box()` inside the box.
    let p = pill_in_box();
    assert_eq!(f, r(720.0 - p.x, 450.0 - p.y, HUD_SIZE.0, HUD_SIZE.1));
    assert_eq!(on_screen(&f, &pill_in_box()).x, 720.0);
    assert_eq!(on_screen(&f, &pill_in_box()).y, 450.0);
}

#[test]
fn a_spot_is_relative_to_the_usable_area_on_a_display_that_is_not_at_the_origin() {
    let usable = r(1440.0, -100.0, 1920.0, 1080.0);
    let f = hud_frame_at(
        &usable,
        HUD_SIZE,
        &pill_in_box(),
        Some(HudSpot { fx: 0.25, fy: 0.75 }),
    );
    // Pill top-left: (1440 + 480, -100 + 810) = (1920, 710).
    let p = pill_in_box();
    assert_eq!(f, r(1920.0 - p.x, 710.0 - p.y, HUD_SIZE.0, HUD_SIZE.1));
}

#[test]
fn the_whole_pill_is_kept_on_screen_but_the_empty_part_of_the_box_may_hang_off() {
    let usable = r(0.0, 0.0, 1440.0, 900.0);
    let pill = pill_in_box();
    // Far bottom-right: the pill ends flush with the usable area (1440 - pill.w, 900 - pill.h).
    let br = hud_frame_at(&usable, HUD_SIZE, &pill, Some(HudSpot { fx: 1.0, fy: 1.0 }));
    assert_eq!(
        br,
        r(
            1440.0 - pill.w - pill.x,
            900.0 - pill.h - pill.y,
            HUD_SIZE.0,
            HUD_SIZE.1
        )
    );
    // Past the area on either side behaves like the edge.
    assert_eq!(
        hud_frame_at(&usable, HUD_SIZE, &pill, Some(HudSpot { fx: 9.0, fy: 9.0 })),
        br
    );
    // Top-left: the pill is flush with the corner and the box hangs off the screen.
    let tl = hud_frame_at(&usable, HUD_SIZE, &pill, Some(HudSpot { fx: 0.0, fy: 0.0 }));
    assert_eq!(tl, r(-pill.x, -pill.y, HUD_SIZE.0, HUD_SIZE.1));
    assert_eq!(
        hud_frame_at(
            &usable,
            HUD_SIZE,
            &pill,
            Some(HudSpot { fx: -4.0, fy: -4.0 })
        ),
        tl
    );
}

#[test]
fn a_moved_box_keeps_its_size_even_on_a_screen_smaller_than_the_box() {
    let usable = r(0.0, 0.0, 300.0, 200.0);
    let pill = r(100.0, 200.0, 100.0, 40.0);
    let f = hud_frame_at(&usable, HUD_SIZE, &pill, Some(HudSpot { fx: 0.5, fy: 0.5 }));
    assert_eq!(
        (f.w, f.h),
        HUD_SIZE,
        "no shrinking: the page lays out for the full box"
    );
    assert!(inside(&usable, &on_screen(&f, &pill)), "{f:?}");
}

#[test]
fn a_spot_that_is_not_a_number_falls_back_to_bottom_centre() {
    let usable = r(0.0, 0.0, 1440.0, 900.0);
    let pill = pill_in_box();
    let default = hud_frame(&usable, HUD_SIZE);
    for (fx, fy) in [
        (f64::NAN, 0.5),
        (0.5, f64::NAN),
        (f64::INFINITY, 0.5),
        (0.5, f64::NEG_INFINITY),
        (f64::NAN, f64::NAN),
    ] {
        assert_eq!(
            hud_frame_at(&usable, HUD_SIZE, &pill, Some(HudSpot { fx, fy })),
            default,
            "({fx}, {fy})"
        );
    }
}

#[test]
fn a_pill_rect_that_is_not_finite_falls_back_to_bottom_centre() {
    let usable = r(0.0, 0.0, 1440.0, 900.0);
    let default = hud_frame(&usable, HUD_SIZE);
    for pill in [
        r(f64::NAN, 200.0, 360.0, 56.0),
        r(100.0, f64::INFINITY, 360.0, 56.0),
        r(100.0, 200.0, f64::NAN, 56.0),
        r(100.0, 200.0, 360.0, f64::NEG_INFINITY),
    ] {
        assert_eq!(
            hud_frame_at(&usable, HUD_SIZE, &pill, Some(HudSpot { fx: 0.5, fy: 0.5 })),
            default,
            "{pill:?}"
        );
    }
}

// ---- Spot_from -----------------------------------------------------------

#[test]
fn the_spot_of_a_pill_is_its_top_left_as_a_fraction_of_the_usable_area() {
    let usable = r(0.0, 0.0, 1440.0, 900.0);
    assert_eq!(
        spot_from(&usable, &r(720.0, 450.0, 360.0, 56.0)),
        Some(HudSpot { fx: 0.5, fy: 0.5 })
    );
    let usable = r(1440.0, -100.0, 1920.0, 1080.0);
    assert_eq!(
        spot_from(&usable, &r(1920.0, 710.0, 360.0, 56.0)),
        Some(HudSpot { fx: 0.25, fy: 0.75 })
    );
}

#[test]
fn a_spot_is_clamped_to_zero_one_when_the_pill_was_dragged_past_the_area() {
    let usable = r(0.0, 0.0, 1440.0, 900.0);
    assert_eq!(
        spot_from(&usable, &r(-500.0, -80.0, 360.0, 56.0)),
        Some(HudSpot { fx: 0.0, fy: 0.0 })
    );
    assert_eq!(
        spot_from(&usable, &r(9000.0, 9000.0, 360.0, 56.0)),
        Some(HudSpot { fx: 1.0, fy: 1.0 })
    );
}

#[test]
fn no_spot_can_be_made_from_garbage_or_an_area_with_no_size() {
    let usable = r(0.0, 0.0, 1440.0, 900.0);
    for pill in [
        r(f64::NAN, 0.0, 10.0, 10.0),
        r(0.0, f64::INFINITY, 10.0, 10.0),
        r(0.0, 0.0, f64::NAN, 10.0),
    ] {
        assert_eq!(spot_from(&usable, &pill), None, "{pill:?}");
    }
    let pill = r(10.0, 10.0, 10.0, 10.0);
    assert_eq!(spot_from(&r(0.0, 0.0, 0.0, 900.0), &pill), None);
    assert_eq!(spot_from(&r(0.0, 0.0, 1440.0, 0.0), &pill), None);
    assert_eq!(spot_from(&r(0.0, 0.0, -5.0, 900.0), &pill), None);
    assert_eq!(spot_from(&r(f64::NAN, 0.0, 1440.0, 900.0), &pill), None);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Wherever the spot points (even far outside 0..1), the whole pill is inside the usable area and the box
    /// keeps its size.
    #[test]
    fn the_pill_is_always_inside_the_usable_area(
        ux in -3000.0f64..3000.0, uy in -2000.0f64..2000.0,
        uw in 400.0f64..3000.0, uh in 300.0f64..2000.0,
        pw in 1.0f64..400.0, ph in 1.0f64..60.0,
        px in 0.0f64..160.0, py in 0.0f64..200.0,
        fx in -3.0f64..4.0, fy in -3.0f64..4.0,
    ) {
        let usable = r(ux, uy, uw, uh);
        let pill = r(px, py, pw, ph);
        let f = hud_frame_at(&usable, HUD_SIZE, &pill, Some(HudSpot { fx, fy }));
        prop_assert_eq!((f.w, f.h), HUD_SIZE);
        prop_assert!(inside(&usable, &on_screen(&f, &pill)), "{:?} {:?}", f, usable);
    }

    /// An unclamped spot survives frame -> pill rect -> spot within half a point.
    #[test]
    fn an_unclamped_spot_round_trips_through_the_frame(
        ux in -3000.0f64..3000.0, uy in -2000.0f64..2000.0,
        uw in 400.0f64..3000.0, uh in 300.0f64..2000.0,
        pw in 1.0f64..400.0, ph in 1.0f64..60.0,
        px in 0.0f64..160.0, py in 0.0f64..200.0,
        tx in 0.0f64..=1.0, ty in 0.0f64..=1.0,
    ) {
        let usable = r(ux, uy, uw, uh);
        let pill = r(px, py, pw, ph);
        // Largest spot that is not clamped: the pill flush with the far edge.
        let spot = HudSpot { fx: tx * (uw - pw) / uw, fy: ty * (uh - ph) / uh };
        let f = hud_frame_at(&usable, HUD_SIZE, &pill, Some(spot));
        let back = spot_from(&usable, &on_screen(&f, &pill)).expect("finite input");
        prop_assert!(close(back.fx * uw, spot.fx * uw, 0.5), "{:?} vs {:?}", back, spot);
        prop_assert!(close(back.fy * uh, spot.fy * uh, 0.5), "{:?} vs {:?}", back, spot);
    }

    /// Saving the spot of the default placement and re-placing from it lands on the same box.
    #[test]
    fn the_default_placement_survives_being_saved_as_a_spot(
        ux in -3000.0f64..3000.0, uy in -2000.0f64..2000.0,
        uw in 700.0f64..3000.0, uh in 400.0f64..2000.0,
    ) {
        let usable = r(ux, uy, uw, uh);
        let pill = pill_in_box();
        let home = hud_frame_at(&usable, HUD_SIZE, &pill, None);
        let spot = spot_from(&usable, &on_screen(&home, &pill)).expect("finite input");
        let again = hud_frame_at(&usable, HUD_SIZE, &pill, Some(spot));
        prop_assert!(close(again.x, home.x, 0.5) && close(again.y, home.y, 0.5), "{:?} vs {:?}", again, home);
    }

    #[test]
    fn a_spot_made_from_any_pill_is_within_zero_one(
        ux in -3000.0f64..3000.0, uy in -2000.0f64..2000.0,
        uw in 1.0f64..3000.0, uh in 1.0f64..2000.0,
        px in -1e6f64..1e6, py in -1e6f64..1e6,
        pw in 0.0f64..500.0, ph in 0.0f64..500.0,
    ) {
        let s = spot_from(&r(ux, uy, uw, uh), &r(px, py, pw, ph)).expect("finite input");
        prop_assert!((0.0..=1.0).contains(&s.fx) && (0.0..=1.0).contains(&s.fy), "{:?}", s);
    }

    /// A spot with a non-finite part never moves the box off its default place.
    #[test]
    fn a_non_finite_spot_is_the_default_placement(
        bad in prop_oneof![Just(f64::NAN), Just(f64::INFINITY), Just(f64::NEG_INFINITY)],
        good in -2.0f64..3.0, first in any::<bool>(),
        ux in -3000.0f64..3000.0, uy in -2000.0f64..2000.0,
        uw in 400.0f64..3000.0, uh in 300.0f64..2000.0,
    ) {
        let usable = r(ux, uy, uw, uh);
        let spot = if first { HudSpot { fx: bad, fy: good } } else { HudSpot { fx: good, fy: bad } };
        prop_assert_eq!(
            hud_frame_at(&usable, HUD_SIZE, &pill_in_box(), Some(spot)),
            hud_frame(&usable, HUD_SIZE)
        );
    }
}

// ---- The file ------------------------------------------------------------

#[test]
fn the_hud_spot_file_is_atlas_hud_json_in_the_app_data_dir() {
    assert_eq!(HUD_SPOT_FILE, "atlas-hud.json");
    let dir = std::path::Path::new("/data/app");
    assert_eq!(hud_spot_path(dir), dir.join("atlas-hud.json"));
}

#[test]
fn a_spot_file_with_both_fractions_is_read() {
    assert_eq!(
        parse_hud_spot(r#"{"fx":0.25,"fy":0.75}"#),
        Some(HudSpot { fx: 0.25, fy: 0.75 })
    );
    // Edges are valid, and whitespace and extra keys (a later version's) are tolerated.
    assert_eq!(
        parse_hud_spot(" {\n \"fy\": 1, \"fx\": 0, \"v\": 2 }\n"),
        Some(HudSpot { fx: 0.0, fy: 1.0 })
    );
}

#[test]
fn a_bad_spot_file_is_no_spot() {
    for text in [
        "",
        "   ",
        "garbage",
        "{",
        "null",
        "[]",
        "[0.5,0.5]",
        "{}",
        r#"{"fx":0.5}"#,
        r#"{"fy":0.5}"#,
        r#"{"fx":"0.5","fy":"0.5"}"#,
        r#"{"fx":null,"fy":0.5}"#,
        r#"{"fx":true,"fy":0.5}"#,
        r#"{"fx":NaN,"fy":0.5}"#,
        r#"{"fx":1e999,"fy":0.5}"#,
        r#"{"fx":-0.01,"fy":0.5}"#,
        r#"{"fx":0.5,"fy":1.01}"#,
        r#"{"fx":5,"fy":-5}"#,
    ] {
        assert_eq!(parse_hud_spot(text), None, "{text:?}");
    }
}

#[test]
fn a_spot_is_written_as_a_json_object_with_exactly_fx_and_fy() {
    let text = serialize_hud_spot(&HudSpot { fx: 0.125, fy: 0.5 });
    let v: serde_json::Value = serde_json::from_str(&text).expect("valid JSON");
    assert_eq!(v, json!({"fx": 0.125, "fy": 0.5}));
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_written_spot_is_read_back(fx in 0.0f64..=1.0, fy in 0.0f64..=1.0) {
        let back = parse_hud_spot(&serialize_hud_spot(&HudSpot { fx, fy })).expect("own output parses");
        prop_assert!(close(back.fx, fx, 1e-9) && close(back.fy, fy, 1e-9), "{:?}", back);
    }

    /// Whatever is in the file, parsing neither panics nor yields a spot outside 0..1.
    #[test]
    fn parsing_any_text_is_safe_and_in_range(text in any::<String>()) {
        if let Some(s) = parse_hud_spot(&text) {
            prop_assert!((0.0..=1.0).contains(&s.fx) && (0.0..=1.0).contains(&s.fy));
        }
    }
}

#[test]
fn the_spot_is_saved_loaded_and_deleted_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_hud_spot(dir.path()), None, "no file yet");

    save_hud_spot(dir.path(), &HudSpot { fx: 0.3, fy: 0.9 }).unwrap();
    assert!(hud_spot_path(dir.path()).is_file());
    let got = load_hud_spot(dir.path()).expect("saved");
    assert!(
        close(got.fx, 0.3, 1e-9) && close(got.fy, 0.9, 1e-9),
        "{got:?}"
    );

    // A later drag overwrites it.
    save_hud_spot(dir.path(), &HudSpot { fx: 0.6, fy: 0.1 }).unwrap();
    let got = load_hud_spot(dir.path()).expect("overwritten");
    assert!(
        close(got.fx, 0.6, 1e-9) && close(got.fy, 0.1, 1e-9),
        "{got:?}"
    );

    // Reset deletes the file; deleting it again (reset with nothing saved) is not an error.
    clear_hud_spot(dir.path()).unwrap();
    assert!(!hud_spot_path(dir.path()).exists());
    assert_eq!(load_hud_spot(dir.path()), None);
    clear_hud_spot(dir.path()).unwrap();
}

#[test]
fn the_spot_is_a_file_for_this_user_only_and_no_link_is_written_through() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let other = dir.path().join("other");
    std::fs::write(&other, "mine").unwrap();
    std::os::unix::fs::symlink(&other, hud_spot_path(dir.path())).unwrap();
    save_hud_spot(dir.path(), &HudSpot { fx: 0.3, fy: 0.9 }).unwrap();
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "mine");
    let file = std::fs::symlink_metadata(hud_spot_path(dir.path())).unwrap();
    assert!(file.is_file());
    assert_eq!(file.permissions().mode() & 0o777, 0o600);
}

#[test]
fn a_corrupt_spot_file_on_disk_is_no_spot_and_does_not_block_a_new_save() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(hud_spot_path(dir.path()), "{not json").unwrap();
    assert_eq!(load_hud_spot(dir.path()), None);
    save_hud_spot(dir.path(), &HudSpot { fx: 0.5, fy: 0.5 }).unwrap();
    assert!(load_hud_spot(dir.path()).is_some());
}

// ---- What the window may do -----------------------------------------

#[test]
fn only_the_interactive_hud_may_become_the_key_window() {
    assert!(!hud_may_become_key(HudMode::Hidden));
    assert!(
        !hud_may_become_key(HudMode::Passive),
        "dragging and the hover catch happen in Passive and must never take the keyboard"
    );
    assert!(hud_may_become_key(HudMode::Interactive));
}

#[test]
fn passive_takes_the_mouse_only_while_it_is_over_the_pill() {
    // The pill's rect on screen, AX coordinates (top-left origin).
    let pill = r(500.0, 800.0, 360.0, 56.0);
    let ignores = |mode, mouse| hud_ignores_mouse(mode, Some(&pill), mouse);

    assert!(!ignores(HudMode::Passive, (600.0, 820.0)), "inside");
    assert!(
        !ignores(HudMode::Passive, (500.0, 800.0)),
        "top-left corner is inside"
    );
    assert!(
        ignores(HudMode::Passive, (860.0, 820.0)),
        "right edge is outside"
    );
    assert!(
        ignores(HudMode::Passive, (600.0, 856.0)),
        "bottom edge is outside"
    );
    assert!(ignores(HudMode::Passive, (499.9, 820.0)));
    assert!(ignores(HudMode::Passive, (600.0, 799.9)));
    assert!(
        ignores(HudMode::Passive, (600.0, 300.0)),
        "the rest of the box stays click-through"
    );
}

#[test]
fn a_hidden_hud_never_takes_the_mouse_and_an_interactive_one_always_does() {
    let pill = r(500.0, 800.0, 360.0, 56.0);
    for mouse in [(600.0, 820.0), (0.0, 0.0)] {
        assert!(
            hud_ignores_mouse(HudMode::Hidden, Some(&pill), mouse),
            "{mouse:?}"
        );
        assert!(
            !hud_ignores_mouse(HudMode::Interactive, Some(&pill), mouse),
            "{mouse:?}"
        );
    }
}

#[test]
fn with_no_known_pill_or_a_garbage_pointer_the_passive_hud_stays_click_through() {
    assert!(hud_ignores_mouse(HudMode::Passive, None, (600.0, 820.0)));
    let pill = r(500.0, 800.0, 360.0, 56.0);
    for mouse in [
        (f64::NAN, 820.0),
        (600.0, f64::INFINITY),
        (f64::NEG_INFINITY, f64::NAN),
    ] {
        assert!(
            hud_ignores_mouse(HudMode::Passive, Some(&pill), mouse),
            "{mouse:?}"
        );
    }
    for bad in [
        r(f64::NAN, 800.0, 360.0, 56.0),
        r(500.0, 800.0, f64::INFINITY, 56.0),
        r(500.0, 800.0, 0.0, 56.0),
        r(500.0, 800.0, 360.0, -1.0),
    ] {
        assert!(
            hud_ignores_mouse(HudMode::Passive, Some(&bad), (600.0, 820.0)),
            "{bad:?}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn the_passive_hover_catch_is_exactly_the_pill_rect(
        px in -3000.0f64..3000.0, py in -2000.0f64..2000.0,
        pw in 1.0f64..600.0, ph in 1.0f64..200.0,
        tx in 0.0f64..1.0, ty in 0.0f64..1.0,
        gap in 0.01f64..500.0,
    ) {
        let pill = r(px, py, pw, ph);
        let inside_pt = (px + tx * pw, py + ty * ph);
        prop_assert!(!hud_ignores_mouse(HudMode::Passive, Some(&pill), inside_pt));
        for outside_pt in [
            (px - gap, inside_pt.1),
            (px + pw + gap, inside_pt.1),
            (inside_pt.0, py - gap),
            (inside_pt.0, py + ph + gap),
        ] {
            prop_assert!(hud_ignores_mouse(HudMode::Passive, Some(&pill), outside_pt), "{:?}", outside_pt);
        }
        // Hidden never takes it, wherever the pointer is.
        prop_assert!(hud_ignores_mouse(HudMode::Hidden, Some(&pill), inside_pt));
    }
}

// ---- The IPC handlers and the host seam ------------------------

#[test]
fn a_valid_pill_rect_reaches_the_host_unchanged() {
    let host = FakeHost::on_screen(SCREEN_2);
    // The pill is a 28 pt dot, so the valid rects are dot-sized.
    commands::hud_pill(&host, 2.0, 3.0, 28.0, 28.0);
    commands::hud_pill(&host, 0.5, 0.25, 12.5, 7.75);
    assert_eq!(
        host.calls(),
        vec!["hud_pill:2,3,28,28", "hud_pill:0.5,0.25,12.5,7.75"]
    );
}

#[test]
fn a_pill_rect_filling_the_whole_box_is_valid() {
    let host = FakeHost::on_screen(SCREEN_2);
    commands::hud_pill(&host, 0.0, 0.0, HUD_SIZE.0, HUD_SIZE.1);
    assert_eq!(
        host.calls(),
        vec![format!("hud_pill:0,0,{},{}", HUD_SIZE.0, HUD_SIZE.1)]
    );
}

#[test]
fn a_pill_rect_a_hair_outside_the_box_is_ignored_whatever_its_size() {
    let host = FakeHost::on_screen(SCREEN_2);
    let (w, h) = HUD_SIZE;
    for (x, y, rw, rh) in [
        (-0.5, 2.0, 28.0, 28.0),
        (2.0, -0.5, 28.0, 28.0),
        (w - 27.0, 2.0, 28.0, 28.0),
        (2.0, h - 27.0, 28.0, 28.0),
        (0.0, 0.0, w + 1.0, h),
        (0.0, 0.0, w, h + 1.0),
    ] {
        commands::hud_pill(&host, x, y, rw, rh);
    }
    assert!(host.calls().is_empty(), "{:?}", host.calls());
}

#[test]
fn a_pill_rect_that_is_not_finite_empty_or_outside_the_box_is_ignored() {
    let host = FakeHost::on_screen(SCREEN_2);
    let nan = f64::NAN;
    let inf = f64::INFINITY;
    for (x, y, w, h) in [
        (nan, 200.0, 360.0, 56.0),
        (100.0, nan, 360.0, 56.0),
        (100.0, 200.0, nan, 56.0),
        (100.0, 200.0, 360.0, nan),
        (inf, 200.0, 360.0, 56.0),
        (100.0, f64::NEG_INFINITY, 360.0, 56.0),
        (100.0, 200.0, inf, 56.0),
        (100.0, 200.0, 360.0, inf),
        // no size
        (100.0, 200.0, 0.0, 56.0),
        (100.0, 200.0, 360.0, 0.0),
        (100.0, 200.0, -360.0, 56.0),
        (100.0, 200.0, 360.0, -56.0),
        // outside the box (it is at most 160 x 160)
        (-1.0, 200.0, 360.0, 56.0),
        (100.0, -1.0, 360.0, 56.0),
        (300.0, 200.0, 361.0, 56.0),
        (100.0, 250.0, 360.0, 11.0),
        (600.0, 10.0, 10.0, 10.0),
        (10.0, 300.0, 10.0, 10.0),
        (0.0, 0.0, 1e9, 1e9),
        (1e300, 1e300, 1e300, 1e300),
    ] {
        commands::hud_pill(&host, x, y, w, h);
    }
    assert!(host.calls().is_empty(), "{:?}", host.calls());
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..ProptestConfig::default() })]

    /// Over every f64 (NaN, infinities, subnormals included): the host hears a rect exactly when it is finite,
    /// has a size and lies inside the box, and then it hears the rect as given.
    #[test]
    fn the_host_only_ever_hears_a_valid_pill_rect(
        x in prop::num::f64::ANY, y in prop::num::f64::ANY,
        w in prop::num::f64::ANY, h in prop::num::f64::ANY,
    ) {
        let host = FakeHost::on_screen(SCREEN_2);
        commands::hud_pill(&host, x, y, w, h);
        let valid = [x, y, w, h].iter().all(|v| v.is_finite())
            && w > 0.0 && h > 0.0
            && x >= 0.0 && y >= 0.0
            && x + w <= HUD_SIZE.0 && y + h <= HUD_SIZE.1;
        if valid {
            prop_assert_eq!(host.calls(), vec![format!("hud_pill:{x},{y},{w},{h}")]);
        } else {
            prop_assert!(host.calls().is_empty(), "{:?}", host.calls());
        }
    }
}

#[test]
fn the_drag_and_reset_commands_reach_the_host_once_each() {
    let host = FakeHost::on_screen(SCREEN_2);
    commands::hud_drag(&host);
    assert_eq!(host.calls(), vec!["hud_drag"]);
    commands::hud_reset(&host);
    assert_eq!(host.calls(), vec!["hud_drag", "hud_reset"]);
}

#[test]
fn drag_reset_and_pill_reports_never_change_the_hud_mode_or_ask_for_the_keyboard() {
    // Moving the pill is a Passive-mode feature. Through the command layer it can never switch the window
    // to Interactive (the only mode that may become key) or to anything else.
    let host = FakeHost::on_screen(SCREEN_2);
    commands::hud_set_mode(&host, "passive").unwrap();
    commands::hud_pill(&host, 2.0, 3.0, 28.0, 28.0);
    commands::hud_drag(&host);
    commands::hud_pill(&host, 1.0, 2.0, 28.0, 28.0);
    commands::hud_reset(&host);
    commands::hud_drag(&host);
    let modes: Vec<_> = host
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("hud:"))
        .collect();
    assert_eq!(modes, vec!["hud:Passive"], "{:?}", host.calls());
    assert_eq!(
        host.calls(),
        vec![
            "hud:Passive",
            "hud_pill:2,3,28,28",
            "hud_drag",
            "hud_pill:1,2,28,28",
            "hud_reset",
            "hud_drag",
        ],
        "each command is exactly one host call, in order"
    );
}

#[test]
fn drag_and_reset_are_not_gated_by_the_flag_so_a_moved_pill_can_always_be_put_back() {
    // The handlers take no flag: with Atlas off the window is hidden and the host ignores them.
    let host = FakeHost::on_screen(SCREEN_2);
    commands::hud_reset(&host);
    assert_eq!(host.calls(), vec!["hud_reset"]);
}

// ---- The hover catch waits for the pointer to rest on the pill -------------

/// Feed `seq` (one entry per timer tick: was the pointer inside the pill) through `hover_dwell`, starting from
/// the state a fresh HUD has (0), and return the catch decision of every tick.
fn dwell_run(seq: &[bool]) -> Vec<bool> {
    let mut ticks = 0u8;
    seq.iter()
        .map(|&inside| {
            let (next, catch) = hover_dwell(ticks, inside);
            ticks = next;
            catch
        })
        .collect()
}

#[test]
fn the_pill_catches_the_mouse_only_on_the_third_consecutive_tick_inside() {
    assert_eq!(
        dwell_run(&[true, true, true, true, true]),
        vec![false, false, true, true, true],
        "a pointer sweeping across the pill (1-2 ticks) must never swallow a click meant for the app beneath"
    );
}

#[test]
fn leaving_the_pill_releases_the_mouse_at_once_and_forgets_the_dwell() {
    assert_eq!(
        dwell_run(&[true, true, true, true, false, false]),
        vec![false, false, true, true, false, false]
    );
    // From any dwell state, a tick outside is "not caught" and starts over from nothing.
    for prev in [0u8, 1, 2, 3, 4, 100, u8::MAX] {
        assert_eq!(hover_dwell(prev, false), (0, false), "prev={prev}");
    }
}

#[test]
fn a_pointer_that_slips_out_and_back_has_to_rest_again() {
    assert_eq!(
        dwell_run(&[true, true, false, true, true, false, true, true, true]),
        vec![false, false, false, false, false, false, false, false, true],
        "two ticks in, one out, two in, one out: never three in a row until the very end"
    );
}

#[test]
fn a_pointer_that_is_never_inside_never_catches() {
    assert_eq!(dwell_run(&[false; 10]), vec![false; 10]);
    assert_eq!(dwell_run(&[]), Vec::<bool>::new());
}

#[test]
fn a_long_rest_neither_overflows_nor_loses_the_catch() {
    // Hours of hovering at 30 ticks a second is far more than a u8 counts: the decision must stay "caught", not
    // wrap around to "not yet" (debug builds panic on overflow, release builds wrap).
    let got = dwell_run(&vec![true; 1000]);
    assert!(!got[0] && !got[1]);
    assert!(got[2..].iter().all(|&c| c), "{got:?}");
    assert!(
        hover_dwell(u8::MAX, true).1,
        "a saturated counter still catches"
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// The whole rule in one line: a tick catches exactly when it and the two ticks before it were inside.
    #[test]
    fn a_tick_catches_exactly_when_the_last_three_ticks_were_all_inside(
        seq in prop::collection::vec(any::<bool>(), 0..200),
    ) {
        let got = dwell_run(&seq);
        for i in 0..seq.len() {
            let want = i >= 2 && seq[i - 2..=i].iter().all(|&b| b);
            prop_assert_eq!(got[i], want, "tick {} of {:?}", i, seq);
        }
    }
}

// ---- The box follows the pill to the screen it is on -----------------------

/// A laptop panel (primary) with a larger display to its right: frames in AX coordinates.
fn two_screens() -> [Rect; 2] {
    [r(0.0, 0.0, 1440.0, 900.0), r(1440.0, -90.0, 1920.0, 1080.0)]
}

#[test]
fn the_hud_box_goes_to_the_screen_the_pill_is_on_now_not_the_main_screen() {
    let screens = two_screens();
    // Parked on the right-hand display, while the main (key window) screen is the laptop panel.
    let pill = r(2000.0, 500.0, 360.0, 56.0);
    assert_eq!(hud_screen(&pill, &screens, 0), 1);
    // And the other way round.
    let pill = r(300.0, 500.0, 360.0, 56.0);
    assert_eq!(hud_screen(&pill, &screens, 1), 0);
    assert_eq!(hud_screen(&pill, &screens, 0), 0);
}

#[test]
fn a_pill_straddling_two_screens_is_on_the_one_that_holds_its_centre() {
    let screens = two_screens();
    // The seam is at x = 1440. 216 of 360 pt are left of it, so the centre (1404) is too.
    let mostly_left = r(1224.0, 500.0, 360.0, 56.0);
    assert_eq!(hud_screen(&mostly_left, &screens, 1), 0);
    // Only 24 pt left of the seam; the centre is at 1596.
    let mostly_right = r(1416.0, 500.0, 360.0, 56.0);
    assert_eq!(hud_screen(&mostly_right, &screens, 0), 1);
}

#[test]
fn a_pill_on_no_screen_or_with_no_screens_falls_back_to_the_main_screen() {
    let screens = two_screens();
    for main in [0usize, 1] {
        assert_eq!(
            hud_screen(&r(9000.0, 9000.0, 360.0, 56.0), &screens, main),
            main,
            "far off every screen"
        );
        assert_eq!(
            hud_screen(&r(f64::NAN, 500.0, 360.0, 56.0), &screens, main),
            main,
            "not a rect"
        );
        assert_eq!(
            hud_screen(&r(500.0, f64::INFINITY, 360.0, 56.0), &screens, main),
            main,
            "not a rect"
        );
    }
    assert_eq!(hud_screen(&r(500.0, 500.0, 360.0, 56.0), &[], 0), 0);
}

#[test]
fn a_screen_stacked_above_the_primary_one_is_found_by_its_negative_coordinates() {
    let screens = [
        r(0.0, 0.0, 1440.0, 900.0),
        r(-200.0, -1080.0, 1920.0, 1080.0),
    ];
    assert_eq!(hud_screen(&r(500.0, -300.0, 360.0, 56.0), &screens, 0), 1);
    assert_eq!(hud_screen(&r(500.0, 300.0, 360.0, 56.0), &screens, 1), 0);
}

#[test]
fn a_pill_dropped_half_off_a_screen_is_pulled_back_on_that_same_screen() {
    // The person let go with the pill hanging off the bottom-right corner of the right-hand display. The box is
    // re-placed on the screen that holds the pill, from the spot saved for THAT screen's usable area.
    let screens = two_screens();
    let usable = [
        r(0.0, 25.0, 1440.0, 800.0),
        r(1440.0, -65.0, 1920.0, 1000.0), // menu bar at the top, Dock at the bottom
    ];
    // The pill is the dot now, so it hangs off with ITS size (it was 360 x 56 at (3120, 900)): centred on the
    // usable area's bottom-right corner, 10 pt inside it: centre (3350, 925), so it hangs off the right (usable ends
    // at x = 3360) and the bottom (usable ends at y = 935), and is still on screen 1.
    let p = pill_in_box();
    let dropped = r(3350.0 - p.w / 2.0, 925.0 - p.h / 2.0, p.w, p.h);
    let idx = hud_screen(&dropped, &screens, 0);
    assert_eq!(idx, 1);
    let spot = spot_from(&usable[idx], &dropped).expect("finite");
    let frame = hud_frame_at(&usable[idx], HUD_SIZE, &pill_in_box(), Some(spot));
    let pill = on_screen(&frame, &pill_in_box());
    assert!(
        inside(&usable[idx], &pill),
        "the whole pill is back on screen: {pill:?} in {:?}",
        usable[idx]
    );
    // It was pulled in, not teleported: flush with the corner it hung off.
    assert!(
        close(pill.x + pill.w, usable[idx].x + usable[idx].w, 1e-6),
        "{pill:?}"
    );
    assert!(
        close(pill.y + pill.h, usable[idx].y + usable[idx].h, 1e-6),
        "{pill:?}"
    );
}

#[test]
fn a_pill_dropped_half_off_the_top_of_a_screen_is_pulled_down_on_that_screen() {
    let screens = two_screens();
    let usable = [
        r(0.0, 25.0, 1440.0, 800.0),
        r(1440.0, -65.0, 1920.0, 1000.0),
    ];
    let dropped = r(600.0, 10.0, 360.0, 56.0); // 15 pt under the menu bar's edge, centre y = 38: screen 0
    let idx = hud_screen(&dropped, &screens, 1);
    assert_eq!(idx, 0);
    let spot = spot_from(&usable[idx], &dropped).expect("finite");
    let frame = hud_frame_at(&usable[idx], HUD_SIZE, &pill_in_box(), Some(spot));
    let pill = on_screen(&frame, &pill_in_box());
    assert!(inside(&usable[idx], &pill), "{pill:?}");
    assert!(close(pill.y, usable[idx].y, 1e-6), "{pill:?}");
}

#[test]
fn a_host_that_does_not_move_pills_ignores_the_calls() {
    let no = NoOverlay;
    no.hud_drag();
    no.hud_reset();
    no.hud_pill(&r(100.0, 200.0, 360.0, 56.0));
    // A host written before the pill could move (it overrides none of them) needs no change.
    let scene = scene_host(None);
    scene.hud_drag();
    scene.hud_reset();
    scene.hud_pill(&r(100.0, 200.0, 360.0, 56.0));
    assert!(scene.calls.lock().unwrap().is_empty());
}

// ---- Overlay round things that were shown in the wrong place, or not at all -------------------------

#[test]
fn a_state_or_transcript_the_bubble_draws_says_where_the_windows_are() {
    // Without the layout the page placed "Thinking…" by its own parked 1 x 1 window, or by where things were before.
    for ev in [
        state_ev(UiState::Thinking),
        transcript_ev(Some(3), TranscriptStage::Final),
    ] {
        let out = route_scene(&ev).0.expect("forwarded");
        assert_eq!(out["screens"].as_array().map(Vec::len), Some(2), "{out}");
        assert_eq!(out["pointer"], json!({"x": 900.0, "y": 500.0}), "{out}");
    }
}

#[test]
fn a_state_in_which_atlas_does_not_work_shows_the_windows_that_say_so() {
    for st in [UiState::Paused, UiState::Killed, UiState::NeedsPermission] {
        let (out, calls) = route_scene(&state_ev(st));
        assert_eq!(calls, vec!["scenes".to_string()], "{st:?}");
        assert!(out.unwrap()["screens"].is_array(), "{st:?}");
    }
    {
        let voice = VoiceState::Absent;
        let ev = UiEvent::State {
            state: UiState::Idle,
            voice,
            reason: None,
            target_app: None,
        };
        assert_eq!(route_scene(&ev).1, vec!["scenes".to_string()], "{voice:?}");
    }
}

#[test]
fn typing_names_the_field_and_never_the_text() {
    let field = anchor_titled("Subject", "");
    for (action, words) in [
        (Action::TypeText("hunter2".into()), "Typing in Subject"),
        (Action::SetValue("hunter2".into()), "Filling in Subject"),
        (
            Action::ReplaceText("hunter2".into()),
            "Replacing the text in Subject",
        ),
    ] {
        assert_eq!(step_text(&action, Some(&field)), words);
    }
}

#[test]
fn a_scene_event_says_which_part_of_a_display_is_usable_and_which_show_it_is() {
    let out = route_scene(&state_ev(UiState::Thinking)).0.unwrap();
    assert_eq!(
        out["areas"][0],
        json!({"x": 0.0, "y": 38.0, "w": 1440.0, "h": 782.0})
    );
    assert_eq!(out["shown"], 5);
    // A layout that shows nothing carries no number a page could hand back.
    let quiet = SceneLayout {
        shown: 0,
        ..two_displays()
    };
    let p = layout_payload(&quiet);
    assert_eq!(p["type"], "layout");
    assert!(p.get("shown").is_none(), "{p}");
}

#[test]
fn the_usable_area_is_off_the_menu_bar_the_dock_and_the_notch() {
    let frame = r(0.0, 0.0, 1512.0, 982.0);
    let visible = r(0.0, 38.0, 1512.0, 864.0);
    assert_eq!(
        usable_area(&frame, &visible, (32.0, 0.0, 0.0, 0.0)),
        visible
    );
    // A full-screen Space: no menu bar, but the camera is still there.
    assert_eq!(
        usable_area(&frame, &frame, (32.0, 0.0, 0.0, 0.0)),
        r(0.0, 32.0, 1512.0, 950.0)
    );
    // Nonsense insets leave the visible frame.
    assert_eq!(
        usable_area(&frame, &visible, (2000.0, 0.0, 0.0, 0.0)),
        visible
    );
}

#[test]
fn what_is_anchored_in_a_window_goes_where_the_window_goes() {
    let (rect, was) = (r(300.0, 300.0, 100.0, 30.0), r(200.0, 200.0, 800.0, 600.0));
    assert_eq!(follow_window(&rect, &was, Some(&was)), None);
    assert_eq!(
        follow_window(&rect, &was, Some(&r(-700.0, 250.0, 800.0, 600.0))),
        Some(Some(r(-600.0, 350.0, 100.0, 30.0)))
    );
    assert_eq!(
        follow_window(&rect, &was, Some(&r(200.0, 200.0, 500.0, 600.0))),
        Some(None),
        "resized"
    );
    assert_eq!(follow_window(&rect, &was, None), Some(None), "closed");
    assert_eq!(
        moved_payload(&rect, None),
        json!({"type": "layout", "moved": {"from": {"x": 300.0, "y": 300.0, "w": 100.0, "h": 30.0}, "to": null}})
    );
}

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Records what it is told to follow and which shows it is asked to hide.
#[derive(Default)]
struct FollowHost {
    tracked: Mutex<Vec<(&'static str, Option<Rect>)>>,
    hidden: Mutex<Vec<String>>,
}

impl OverlayHost for FollowHost {
    fn activate(&self) {}
    fn deactivate(&self) {}
    fn hud(&self, _mode: HudMode) {}
    fn highlight(&self, _rect: &Rect) -> Option<Rect> {
        Some(r(0.0, 0.0, 800.0, 600.0))
    }
    fn highlight_hide(&self) {
        self.hidden.lock().unwrap().push("outline".into());
    }
    fn highlight_shown(&self) -> Option<u64> {
        Some(3)
    }
    fn highlight_hide_shown(&self, shown: u64) {
        self.hidden.lock().unwrap().push(format!("outline:{shown}"));
    }
    fn scenes(&self) -> Option<SceneLayout> {
        Some(two_displays())
    }
    fn scene_hide(&self, idx: usize) {
        self.hidden.lock().unwrap().push(format!("scene:{idx}"));
    }
    fn scene_hide_shown(&self, idx: usize, shown: u64) {
        self.hidden
            .lock()
            .unwrap()
            .push(format!("scene:{idx}:{shown}"));
    }
    fn track(&self, channel: &'static str, rect: Option<Rect>) {
        self.tracked.lock().unwrap().push((channel, rect));
    }
}

#[test]
fn a_question_and_an_answer_are_followed_until_they_are_over() {
    let host = FollowHost::default();
    let rect = json!({"x": 1.0, "y": 2.0, "w": 3.0, "h": 4.0});
    for (channel, p) in [
        (
            "confirm",
            json!({"type": "confirm", "id": "c", "rect": rect}),
        ),
        ("confirm", json!({"type": "confirm_closed", "id": "c"})),
        (
            "answer",
            json!({"type": "answer", "text": "t", "x": 1.0, "y": 2.0, "w": 3.0, "h": 4.0}),
        ),
        (
            "answer",
            json!({"type": "answer", "text": "t", "x": null, "y": null, "w": null, "h": null}),
        ),
        ("say", json!({"type": "say", "text": "t"})),
    ] {
        assert!(route_ui_event(&host, &format!("atlas://{channel}"), p).is_some());
    }
    let at = Some(r(1.0, 2.0, 3.0, 4.0));
    assert_eq!(
        *host.tracked.lock().unwrap(),
        vec![
            ("confirm", at),
            ("confirm", None),
            ("answer", at),
            ("answer", None)
        ]
    );
}

#[test]
fn a_page_hides_the_show_it_is_done_with() {
    let host = FollowHost::default();
    commands::scene_hide_shown(&host, 1, Some(7));
    commands::scene_hide_shown(&host, 1, None);
    commands::highlight_hide_shown(&host, Some(3));
    commands::highlight_hide_shown(&host, None);
    assert_eq!(
        *host.hidden.lock().unwrap(),
        vec!["scene:1:7", "scene:1", "outline:3", "outline"]
    );
    let hl = json!({"type": "highlight", "rect": {"x": 1.0, "y": 1.0, "w": 5.0, "h": 5.0}, "action_id": 1});
    let out = route_ui_event(&host, "atlas://highlight", hl).unwrap();
    assert_eq!(out["shown"], 3);
}

/// Remembers the last State event, as the macOS host does. `up`: its windows are built.
#[derive(Default)]
struct RememberingHost {
    last: LastState,
    up: AtomicBool,
    shows: AtomicU64,
}

impl RememberingHost {
    /// Sends one State event; whether the windows were shown for it.
    fn shows_for(&self, state: UiState, voice: VoiceState, app: &str) -> bool {
        let before = self.shows.load(Ordering::SeqCst);
        let ev = UiEvent::State {
            state,
            voice,
            reason: None,
            target_app: Some(app.into()),
        };
        assert!(
            route_ui_event(self, "atlas://state", ev.to_json()).is_some(),
            "the HUD hears every state"
        );
        self.shows.load(Ordering::SeqCst) > before
    }
}

impl OverlayHost for RememberingHost {
    fn activate(&self) {}
    fn deactivate(&self) {
        self.last.forget();
    }
    fn hud(&self, _mode: HudMode) {}
    fn highlight(&self, _rect: &Rect) -> Option<Rect> {
        None
    }
    fn highlight_hide(&self) {}
    fn scenes(&self) -> Option<SceneLayout> {
        self.shows.fetch_add(1, Ordering::SeqCst);
        self.up.load(Ordering::SeqCst).then(two_displays)
    }
    fn scene_layout(&self) -> Option<SceneLayout> {
        Some(SceneLayout {
            shown: self.shows.load(Ordering::SeqCst),
            ..two_displays()
        })
    }
    fn last_state(&self) -> Option<&LastState> {
        Some(&self.last)
    }
}

#[test]
fn an_app_switch_shows_no_window_and_a_change_of_state_or_voice_does() {
    use UiState::{Idle, Killed, Paused, Thinking};
    use VoiceState::{Absent, Connected};
    let host = RememberingHost::default();
    host.up.store(true, Ordering::SeqCst);
    for (state, voice, app, shown, why) in [
        (Idle, Absent, "Mail", true, "the voice is not there"),
        (Idle, Absent, "Notes", false, "an app switch"),
        (Thinking, Absent, "Notes", true, "a command"),
        (Idle, Absent, "Notes", false, "nothing new to say"),
        (Killed, Absent, "Notes", true, "stopped"),
        (Killed, Absent, "Mail", false, "still stopped"),
        (
            Killed,
            Connected,
            "Mail",
            true,
            "other words: it hears again",
        ),
        (Idle, Connected, "Mail", false, "all is well"),
        (Paused, Connected, "Mail", true, "paused"),
    ] {
        assert_eq!(host.shows_for(state, voice, app), shown, "{why}");
    }
}

#[test]
fn a_state_that_no_window_was_there_for_is_shown_the_next_time() {
    let host = RememberingHost::default();
    host.shows_for(UiState::Paused, VoiceState::Connected, "Mail");
    host.up.store(true, Ordering::SeqCst);
    assert!(host.shows_for(UiState::Paused, VoiceState::Connected, "Mail"));
    assert!(!host.shows_for(UiState::Paused, VoiceState::Connected, "Mail"));
    // Turned off and on again: a new run, whatever the last one said.
    host.deactivate();
    assert!(host.shows_for(UiState::Paused, VoiceState::Connected, "Mail"));
}

#[test]
fn a_page_that_loaded_late_is_told_the_layout_and_the_show_it_missed() {
    let host = RememberingHost::default();
    host.up.store(true, Ordering::SeqCst);
    host.shows_for(UiState::Paused, VoiceState::Connected, "Mail");
    let out = commands::scene_layout(&host).expect("a layout");
    assert_eq!(out["type"], "layout");
    assert_eq!(out["shown"], 1);
    assert_eq!(out["screens"].as_array().unwrap().len(), 2);
    assert_eq!(
        host.shows.load(Ordering::SeqCst),
        1,
        "asking shows no window"
    );
    assert_eq!(commands::scene_layout(&NoOverlay), None);
}

/// `setFloatingPanel(true)` puts a panel's level back to 3, under menus, the
/// Dock and every always-on-top window. A test cannot make a panel (no main thread), so the order of the calls is held.
#[test]
fn a_panels_level_is_set_after_it_is_made_floating() {
    let src = include_str!("mac/overlay.rs");
    let floating = src.find("panel.setFloatingPanel(true)").expect("floating");
    let level = src.find("panel.setLevel(level)").expect("level");
    assert!(level > floating, "the level would be reset to 3");
}
