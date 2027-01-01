// The actuator's decision layer, against a fake OS (`ActOs`), a fake typing
// surface (`TypeIo`) and fake clocks. Nothing here touches the real desktop. The contract is the
// module doc at the top of `actuate.rs`; the macOS side is covered by the #[ignore] hardware tests
// in `mac/hw_tests.rs` (`hw_act_*`), which act only on scratch targets they open themselves.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use proptest::prelude::*;
use unicode_segmentation::UnicodeSegmentation;

use crate::atlas::action::*;
use crate::atlas::actuate::*;
use crate::atlas::model::*;
use crate::atlas::typing::{plan, plan_replace, TypeTarget, TypingStep};
use crate::atlas::walk::{AppKind, ReadErr, WalkBudget};

const TARGET_PID: i32 = 100;
const OWN_PID: i32 = 1;
const BUNDLE: &str = "com.apple.TextEdit";

// ---------------------------------------------------------------------------
// Builders
// ---------------------------------------------------------------------------

fn facts(role: &str, actions: &[&str]) -> TargetFacts {
    TargetFacts {
        role: role.into(),
        actions: actions.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

fn text_field() -> TargetFacts {
    // The selection was read (none): an unknown selection refuses typing.
    TargetFacts {
        role: "AXTextField".into(),
        settable: true,
        focused: true,
        has_selection: Some(false),
        ..Default::default()
    }
}

fn frame(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

fn ra(action: Action, target: Option<u32>) -> ResolvedAction {
    ResolvedAction {
        action,
        target: target.map(NodeId),
        pid: TARGET_PID,
        bundle_id: BUNDLE.into(),
    }
}

fn combo(key: &str) -> KeyCombo {
    KeyCombo {
        key: key.into(),
        ..Default::default()
    }
}

fn anchor(role: &str, title: &str, index: u32, dups: u32, f: Option<Rect>) -> Anchor {
    Anchor {
        identity: Identity {
            role: role.into(),
            subrole: None,
            title: title.into(),
            desc: String::new(),
            identifier: String::new(),
            parent_hint: 0,
        },
        frame: f,
        index_in_parent: index,
        duplicates: dups,
        row_text: None,
    }
}

fn live(f: TargetFacts) -> LiveTarget {
    let a = anchor(&f.role, "t", 0, 1, f.frame);
    LiveTarget {
        facts: f,
        anchor: a,
    }
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn e_value(pid: i32, at_ms: u64) -> DeskEvent {
    DeskEvent::Value {
        pid,
        el_hash: 0,
        at_ms,
    }
}
fn e_focus(pid: i32, at_ms: u64) -> DeskEvent {
    DeskEvent::Focus { pid, at_ms }
}
fn e_menu_opened(pid: i32, at_ms: u64) -> DeskEvent {
    DeskEvent::MenuOpened { pid, at_ms }
}
fn e_activated(pid: i32, at_ms: u64) -> DeskEvent {
    DeskEvent::AppActivated { pid, at_ms }
}
fn e_layout(pid: i32, at_ms: u64) -> DeskEvent {
    DeskEvent::Layout { pid, at_ms }
}

// ---------------------------------------------------------------------------
// choose_mechanism
// ---------------------------------------------------------------------------

#[test]
fn press_with_a_press_action_uses_ax_press() {
    let f = facts("AXButton", &["press"]);
    assert_eq!(
        choose_mechanism(&Action::Press, Some(&f)),
        Ok(Mechanism::AxPress)
    );
}

#[test]
fn press_without_a_press_action_is_not_performed_and_has_no_click_fallback() {
    for actions in [
        &[][..],
        &["menu"][..],
        &["confirm"][..],
        &["increment", "decrement"][..],
    ] {
        let f = facts("AXButton", actions);
        assert_eq!(
            choose_mechanism(&Action::Press, Some(&f)),
            Err(Delivery::NotPerformed(AxErr::ActionUnsupported)),
            "actions {actions:?}"
        );
    }
}

#[test]
fn show_menu_needs_the_menu_action() {
    assert_eq!(
        choose_mechanism(&Action::ShowMenu, Some(&facts("AXButton", &["menu"]))),
        Ok(Mechanism::AxShowMenu)
    );
    assert_eq!(
        choose_mechanism(&Action::ShowMenu, Some(&facts("AXButton", &["press"]))),
        Err(Delivery::NotPerformed(AxErr::ActionUnsupported))
    );
}

#[test]
fn actions_that_need_an_element_and_have_no_facts_are_not_performed() {
    for a in [
        Action::Press,
        Action::ShowMenu,
        Action::SetValue("x".into()),
        Action::TypeText("x".into()),
    ] {
        assert_eq!(
            choose_mechanism(&a, None),
            Err(Delivery::NotPerformed(AxErr::InvalidUIElement)),
            "{a:?}"
        );
    }
}

#[test]
fn raise_needs_no_facts() {
    assert_eq!(
        choose_mechanism(&Action::Raise, None),
        Ok(Mechanism::AxRaise)
    );
    assert_eq!(
        choose_mechanism(&Action::Raise, Some(&facts("AXWindow", &[]))),
        Ok(Mechanism::AxRaise)
    );
}

#[test]
fn set_value_on_a_settable_native_text_field_is_ax_set_value() {
    assert_eq!(
        choose_mechanism(&Action::SetValue("héllo 🙂".into()), Some(&text_field())),
        Ok(Mechanism::AxSetValue("héllo 🙂".into()))
    );
    // An empty value clears the field: legal.
    assert_eq!(
        choose_mechanism(&Action::SetValue(String::new()), Some(&text_field())),
        Ok(Mechanism::AxSetValue(String::new()))
    );
}

#[test]
fn set_value_where_the_value_cannot_be_set_is_not_performed_and_does_not_fall_back_to_typing() {
    let mut not_settable = text_field();
    not_settable.settable = false;
    let mut chromium = text_field();
    chromium.in_web_area = true;
    chromium.app_kind = AppKind::Chromium;
    let mut electron = text_field();
    electron.in_web_area = true;
    electron.app_kind = AppKind::Electron;
    let web_area = TargetFacts {
        role: "AXWebArea".into(),
        settable: true,
        ..Default::default()
    };
    for (name, f) in [
        ("not settable", not_settable),
        ("chromium", chromium),
        ("electron", electron),
        ("web area", web_area),
    ] {
        assert_eq!(
            choose_mechanism(&Action::SetValue("x".into()), Some(&f)),
            Err(Delivery::NotPerformed(AxErr::AttributeUnsupported)),
            "{name}"
        );
    }
}

#[test]
fn set_value_in_a_web_area_of_a_native_app_is_allowed() {
    let mut safari = text_field();
    safari.in_web_area = true;
    safari.app_kind = AppKind::Native;
    assert_eq!(
        choose_mechanism(&Action::SetValue("x".into()), Some(&safari)),
        Ok(Mechanism::AxSetValue("x".into()))
    );
}

#[test]
fn typing_or_setting_into_a_secure_target_is_refused_first() {
    let by_role = TargetFacts {
        role: "AXSecureTextField".into(),
        settable: true,
        focused: true,
        ..Default::default()
    };
    let by_subrole = TargetFacts {
        role: "AXTextField".into(),
        subrole: Some("AXSecureTextField".into()),
        settable: true,
        ..Default::default()
    };
    // Even a secure field that is not settable gets the stronger refusal.
    let unsettable = TargetFacts {
        role: "AXSecureTextField".into(),
        settable: false,
        ..Default::default()
    };
    for f in [by_role, by_subrole, unsettable] {
        for a in [
            Action::SetValue("hunter2".into()),
            Action::TypeText("hunter2".into()),
            Action::TypeText(String::new()),
        ] {
            assert_eq!(
                choose_mechanism(&a, Some(&f)),
                Err(Delivery::Refused(RefuseReason::SecureField)),
                "{a:?} on {f:?}"
            );
        }
    }
}

#[test]
fn type_text_plans_echo_typing_and_focuses_only_when_needed() {
    let mut unfocused = text_field();
    unfocused.focused = false;
    let text = "hello world, this is a longer sentence";
    let want_steps = plan(
        text,
        &TypeTarget {
            secure: false,
            has_selection: false,
        },
    )
    .unwrap();
    assert_eq!(
        choose_mechanism(&Action::TypeText(text.into()), Some(&unfocused)),
        Ok(Mechanism::EchoType {
            focus_first: true,
            steps: want_steps.clone()
        })
    );
    assert_eq!(
        choose_mechanism(&Action::TypeText(text.into()), Some(&text_field())),
        Ok(Mechanism::EchoType {
            focus_first: false,
            steps: want_steps
        })
    );
}

#[test]
fn type_text_over_a_selection_collapses_first() {
    let mut f = text_field();
    f.has_selection = Some(true);
    let Ok(Mechanism::EchoType { steps, .. }) =
        choose_mechanism(&Action::TypeText("hi".into()), Some(&f))
    else {
        panic!("expected EchoType");
    };
    assert_eq!(
        steps,
        vec![TypingStep::Collapse, TypingStep::Chunk("hi".into())]
    );
}

#[test]
fn type_text_of_nothing_is_an_illegal_argument() {
    assert_eq!(
        choose_mechanism(&Action::TypeText(String::new()), Some(&text_field())),
        Err(Delivery::NotPerformed(AxErr::IllegalArgument))
    );
}

#[test]
fn replace_text_plans_select_all_delete_then_chunks_and_focuses_only_when_needed() {
    let mut unfocused = text_field();
    unfocused.focused = false;
    let text = "hello world, this is a longer sentence";
    let steps = plan_replace(text);
    assert_eq!(
        choose_mechanism(&Action::ReplaceText(text.into()), Some(&unfocused)),
        Ok(Mechanism::EchoType {
            focus_first: true,
            steps: steps.clone()
        })
    );
    assert_eq!(
        choose_mechanism(&Action::ReplaceText(text.into()), Some(&text_field())),
        Ok(Mechanism::EchoType {
            focus_first: false,
            steps
        })
    );
}

#[test]
fn replace_text_works_where_set_value_is_refused() {
    // The whole point of the verb: web/Chromium fields refuse AXSetValue, but typing works.
    let mut not_settable = text_field();
    not_settable.settable = false;
    let mut chromium = text_field();
    chromium.in_web_area = true;
    chromium.app_kind = AppKind::Chromium;
    let mut electron = text_field();
    electron.in_web_area = true;
    electron.app_kind = AppKind::Electron;
    let web_area = TargetFacts {
        role: "AXWebArea".into(),
        settable: true,
        ..Default::default()
    };
    for (name, f) in [
        ("not settable", not_settable),
        ("chromium", chromium),
        ("electron", electron),
        ("web area", web_area),
    ] {
        assert_eq!(
            choose_mechanism(&Action::SetValue("x".into()), Some(&f)),
            Err(Delivery::NotPerformed(AxErr::AttributeUnsupported)),
            "set is refused: {name}"
        );
        assert_eq!(
            choose_mechanism(&Action::ReplaceText("x".into()), Some(&f)),
            Ok(Mechanism::EchoType {
                focus_first: !f.focused,
                steps: plan_replace("x")
            }),
            "replace is not: {name}"
        );
    }
}

#[test]
fn replace_text_of_nothing_clears_via_select_all_and_delete_only() {
    // Unlike TypeText, an empty replacement is legal: it clears the field.
    assert_eq!(
        choose_mechanism(&Action::ReplaceText(String::new()), Some(&text_field())),
        Ok(Mechanism::EchoType {
            focus_first: false,
            steps: vec![TypingStep::SelectAll, TypingStep::DeleteSelection]
        })
    );
}

#[test]
fn replace_text_into_a_secure_target_is_refused_first() {
    let by_role = TargetFacts {
        role: "AXSecureTextField".into(),
        settable: true,
        focused: true,
        ..Default::default()
    };
    let by_subrole = TargetFacts {
        role: "AXTextField".into(),
        subrole: Some("AXSecureTextField".into()),
        settable: true,
        focused: true,
        ..Default::default()
    };
    for f in [by_role, by_subrole] {
        for text in ["hunter2", ""] {
            assert_eq!(
                choose_mechanism(&Action::ReplaceText(text.into()), Some(&f)),
                Err(Delivery::Refused(RefuseReason::SecureField)),
                "{text:?} on {f:?}"
            );
        }
    }
}

#[test]
fn replace_text_needs_a_target_and_does_not_need_a_known_selection() {
    assert_eq!(
        choose_mechanism(&Action::ReplaceText("x".into()), None),
        Err(Delivery::NotPerformed(AxErr::InvalidUIElement))
    );
    // Typing refuses an unreadable selection; a replace clears the field first, so it does not.
    let mut f = text_field();
    f.has_selection = None;
    assert_eq!(
        choose_mechanism(&Action::ReplaceText("x".into()), Some(&f)),
        Ok(Mechanism::EchoType {
            focus_first: false,
            steps: plan_replace("x")
        })
    );
}

#[test]
fn replace_text_kind_is_its_own_name() {
    assert_eq!(Action::ReplaceText("secret".into()).kind(), "ReplaceText");
}

#[test]
fn key_combos_with_a_known_key_post_and_an_unknown_key_is_an_illegal_argument() {
    let k = KeyCombo {
        key: "L".into(),
        cmd: true,
        ..Default::default()
    };
    assert_eq!(
        choose_mechanism(&Action::Key(k.clone()), None),
        Ok(Mechanism::PostKey(k))
    );
    for bad in ["", "nope", "f99", "cmd", "🙂"] {
        assert_eq!(
            choose_mechanism(&Action::Key(combo(bad)), None),
            Err(Delivery::NotPerformed(AxErr::IllegalArgument)),
            "key {bad:?}"
        );
    }
}

// ---- Mac keys: system-wide shortcuts go through the HID tap (`Mechanism::GlobalKey`)

/// "cmd+shift+tab" as a `KeyCombo`; the last `+`-separated part is the key (no test key is `+` itself).
fn combo_of(spec: &str) -> KeyCombo {
    let mut parts: Vec<&str> = spec.split('+').collect();
    let key = parts.pop().unwrap();
    let mut k = combo(key);
    for m in parts {
        match m {
            "cmd" => k.cmd = true,
            "shift" => k.shift = true,
            "opt" => k.opt = true,
            "ctrl" => k.ctrl = true,
            other => panic!("unknown modifier {other:?} in {spec:?}"),
        }
    }
    k
}

/// Every combo that the system (WindowServer / Dock) handles itself, so a pid-posted event never reaches it.
const SYSTEM_COMBOS: [&str; 33] = [
    "cmd+tab",
    "cmd+shift+tab",
    "cmd+space",
    "ctrl+space",
    "ctrl+opt+space",
    "ctrl+up",
    "ctrl+down",
    "ctrl+left",
    "ctrl+right",
    "ctrl+1",
    "ctrl+2",
    "ctrl+3",
    "ctrl+4",
    "ctrl+5",
    "ctrl+6",
    "ctrl+7",
    "ctrl+8",
    "ctrl+9",
    "cmd+shift+3",
    "cmd+shift+4",
    "cmd+shift+5",
    "cmd+ctrl+shift+3",
    "cmd+ctrl+shift+4",
    "cmd+ctrl+q",
    "cmd+opt+esc",
    "cmd+opt+d",
    "ctrl+f2",
    "ctrl+f3",
    "ctrl+f8",
    "f11",
    // The key names are case-insensitive everywhere (`key_code`): a spelling must not change the route.
    "cmd+Tab",
    "cmd+opt+escape",
    "ctrl+Left",
];

#[test]
fn every_system_wide_shortcut_is_a_system_combo_and_chooses_the_global_key_mechanism() {
    for spec in SYSTEM_COMBOS {
        let k = combo_of(spec);
        assert!(is_system_combo(&k), "{spec}");
        assert_eq!(
            choose_mechanism(&Action::Key(k.clone()), None),
            Ok(Mechanism::GlobalKey(k.clone())),
            "{spec}"
        );
        // With a target element too: the key is aimed at the system, the facts do not change the route.
        let f = facts("AXButton", &["press"]);
        assert_eq!(
            choose_mechanism(&Action::Key(k.clone()), Some(&f)),
            Ok(Mechanism::GlobalKey(k)),
            "{spec} with a target"
        );
    }
}

#[test]
fn app_level_and_near_miss_shortcuts_are_not_system_combos_and_stay_pid_posted() {
    for spec in [
        // plain app shortcuts
        "cmd+t",
        "cmd+w",
        "cmd+q",
        "cmd+l",
        "cmd+h",
        "cmd+m",
        "cmd+,",
        "cmd+`",
        "cmd+[",
        "cmd+shift+g",
        // near misses of the allowlist: the modifiers must match exactly
        "ctrl+shift+up",
        "ctrl+opt+up",
        "cmd+ctrl+up",
        "cmd+opt+tab",
        "cmd+ctrl+tab",
        "ctrl+tab",
        "ctrl+shift+tab",
        "shift+tab",
        "tab",
        "space",
        "opt+space",
        "cmd+shift+space",
        "ctrl+0",
        "ctrl+shift+1",
        "ctrl+cmd+1",
        "cmd+1",
        "cmd+shift+2",
        "cmd+shift+6",
        "cmd+ctrl+shift+5",
        "cmd+shift+q",
        "cmd+ctrl+w",
        "cmd+opt+q",
        "cmd+opt+f",
        "cmd+esc",
        "opt+esc",
        "esc",
        "ctrl+f1",
        "ctrl+f4",
        "ctrl+shift+f2",
        "f5",
        "f10",
        "f12",
        "shift+f11",
        "cmd+f5",
        "up",
        "left",
        "return",
    ] {
        let k = combo_of(spec);
        assert!(!is_system_combo(&k), "{spec}");
        assert_eq!(
            choose_mechanism(&Action::Key(k.clone()), None),
            Ok(Mechanism::PostKey(k)),
            "{spec}"
        );
    }
}

#[test]
fn an_unknown_key_is_never_a_system_combo_and_still_an_illegal_argument_with_modifiers() {
    for spec in [
        "cmd+nope",
        "cmd+f13",
        "ctrl+f99",
        "cmd+🙂",
        "cmd+ctrl+shift+f0",
    ] {
        let k = combo_of(spec);
        assert!(!is_system_combo(&k), "{spec}");
        assert_eq!(
            choose_mechanism(&Action::Key(k), None),
            Err(Delivery::NotPerformed(AxErr::IllegalArgument)),
            "{spec}"
        );
    }
    // A system-looking combo whose key is empty is no shortcut either.
    let k = KeyCombo {
        key: String::new(),
        cmd: true,
        ..Default::default()
    };
    assert!(!is_system_combo(&k));
    assert_eq!(
        choose_mechanism(&Action::Key(k), None),
        Err(Delivery::NotPerformed(AxErr::IllegalArgument))
    );
}

#[test]
fn the_route_is_decided_by_the_combo_alone_global_exactly_when_it_is_a_system_combo() {
    // Exhaustive over all 16 modifier sets and every key the planner can name: no combo is both routes, and
    // a known key never goes unrouted.
    let keys = [
        "a", "d", "q", "t", "1", "3", "4", "5", "9", "0", "tab", "space", "esc", "return", "up",
        "down", "left", "right", "f1", "f2", "f3", "f5", "f8", "f11", "f12", ",", "`",
    ];
    for key in keys {
        for bits in 0..16u8 {
            let k = KeyCombo {
                key: key.into(),
                cmd: bits & 1 != 0,
                shift: bits & 2 != 0,
                opt: bits & 4 != 0,
                ctrl: bits & 8 != 0,
                ..KeyCombo::default()
            };
            let routed = choose_mechanism(&Action::Key(k.clone()), None);
            if is_system_combo(&k) {
                assert_eq!(routed, Ok(Mechanism::GlobalKey(k.clone())), "{k:?}");
            } else {
                assert_eq!(routed, Ok(Mechanism::PostKey(k.clone())), "{k:?}");
            }
        }
    }
}

#[test]
fn scroll_of_zero_is_an_illegal_argument() {
    assert_eq!(
        choose_mechanism(&Action::Scroll { dy: 0 }, None),
        Err(Delivery::NotPerformed(AxErr::IllegalArgument))
    );
    assert_eq!(
        choose_mechanism(&Action::Scroll { dy: -7 }, None),
        Ok(Mechanism::PostScroll { dy: -7 })
    );
    assert_eq!(
        choose_mechanism(&Action::Scroll { dy: i32::MAX }, None),
        Ok(Mechanism::PostScroll { dy: i32::MAX })
    );
}

#[test]
fn menu_paths_need_non_blank_items() {
    let ok = vec!["File".to_string(), "New Window".to_string()];
    assert_eq!(
        choose_mechanism(&Action::MenuPath(ok.clone()), None),
        Ok(Mechanism::MenuPath(ok))
    );
    for bad in [
        vec![],
        vec!["File".to_string(), String::new()],
        vec!["  ".to_string()],
    ] {
        assert_eq!(
            choose_mechanism(&Action::MenuPath(bad.clone()), None),
            Err(Delivery::NotPerformed(AxErr::IllegalArgument)),
            "{bad:?}"
        );
    }
}

#[test]
fn open_app_passes_the_name_as_one_verbatim_argv_element() {
    assert_eq!(
        choose_mechanism(&Action::OpenApp("Safari".into()), None),
        Ok(Mechanism::OpenApp(vec!["-a".into(), "Safari".into()]))
    );
    // Metacharacters are data: argv, never a shell.
    let nasty = "Safari; rm -rf ~ && $(whoami) `id` | \"x\"";
    assert_eq!(
        choose_mechanism(&Action::OpenApp(nasty.into()), None),
        Ok(Mechanism::OpenApp(vec!["-a".into(), nasty.into()]))
    );
    assert_eq!(
        choose_mechanism(&Action::OpenApp("Visual Studio Code".into()), None),
        Ok(Mechanism::OpenApp(vec![
            "-a".into(),
            "Visual Studio Code".into()
        ]))
    );
}

#[test]
fn open_app_rejects_blank_nul_line_breaks_and_option_lookalikes() {
    for bad in [
        "",
        "   ",
        "\t",
        "Safari\0",
        "Sa\nfari",
        "Sa\rfari",
        "-g",
        "--args",
        "-a Safari",
    ] {
        assert_eq!(
            choose_mechanism(&Action::OpenApp(bad.into()), None),
            Err(Delivery::NotPerformed(AxErr::IllegalArgument)),
            "{bad:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// key_code / key_flags
// ---------------------------------------------------------------------------

#[test]
fn key_codes_match_the_carbon_virtual_key_table() {
    let table: [(&str, u16); 22] = [
        ("a", 0),
        ("s", 1),
        ("z", 6),
        ("c", 8),
        ("q", 12),
        ("w", 13),
        ("t", 17),
        ("l", 37),
        ("f", 3),
        ("7", 26),
        ("0", 29),
        ("return", 36),
        ("enter", 36),
        ("tab", 48),
        ("space", 49),
        ("delete", 51),
        ("backspace", 51),
        ("esc", 53),
        ("escape", 53),
        ("left", 123),
        ("up", 126),
        ("pagedown", 121),
    ];
    for (name, code) in table {
        assert_eq!(key_code(name), Some(code), "{name}");
    }
    assert_eq!(key_code("right"), Some(124));
    assert_eq!(key_code("down"), Some(125));
    assert_eq!(key_code("home"), Some(115));
    assert_eq!(key_code("end"), Some(119));
    assert_eq!(key_code("pageup"), Some(116));
    assert_eq!(key_code("forwarddelete"), Some(117));
}

#[test]
fn key_names_are_case_insensitive_and_unknown_names_are_none() {
    assert_eq!(key_code("RETURN"), key_code("return"));
    assert_eq!(key_code("Esc"), Some(53));
    assert_eq!(key_code("Q"), Some(12));
    for bad in ["", " ", "nope", "f99", "cmd", "return ", "🙂", "ab"] {
        assert_eq!(key_code(bad), None, "{bad:?}");
    }
}

#[test]
fn key_flags_are_the_cgeventflags_masks() {
    assert_eq!(key_flags(&combo("a")), 0);
    assert_eq!(
        key_flags(&KeyCombo {
            key: "a".into(),
            shift: true,
            ..Default::default()
        }),
        0x0002_0000
    );
    assert_eq!(
        key_flags(&KeyCombo {
            key: "a".into(),
            ctrl: true,
            ..Default::default()
        }),
        0x0004_0000
    );
    assert_eq!(
        key_flags(&KeyCombo {
            key: "a".into(),
            opt: true,
            ..Default::default()
        }),
        0x0008_0000
    );
    assert_eq!(
        key_flags(&KeyCombo {
            key: "a".into(),
            cmd: true,
            ..Default::default()
        }),
        0x0010_0000
    );
    assert_eq!(
        key_flags(&KeyCombo {
            key: "a".into(),
            cmd: true,
            shift: true,
            opt: true,
            ctrl: true,
            ..KeyCombo::default()
        }),
        0x0002_0000 | 0x0004_0000 | 0x0008_0000 | 0x0010_0000
    );
}

#[test]
fn punctuation_keys_and_their_word_aliases_have_the_ansi_virtual_key_codes() {
    let table: [(&str, u16); 24] = [
        (",", 43),
        (".", 47),
        ("/", 44),
        (";", 41),
        ("'", 39),
        ("\\", 42),
        ("`", 50),
        ("comma", 43),
        ("period", 47),
        ("slash", 44),
        ("semicolon", 41),
        ("quote", 39),
        ("backslash", 42),
        ("grave", 50),
        ("backtick", 50),
        ("minus", 27),
        ("equal", 24),
        ("[", 33),
        ("leftbracket", 33),
        ("]", 30),
        ("rightbracket", 30),
        ("-", 27),
        ("=", 24),
        ("Comma", 43),
    ];
    for (name, code) in table {
        assert_eq!(key_code(name), Some(code), "{name:?}");
    }
}

#[test]
fn function_keys_f1_to_f12_keep_their_codes_and_f13_up_stays_unknown() {
    let f: [(&str, u16); 12] = [
        ("f1", 122),
        ("f2", 120),
        ("f3", 99),
        ("f4", 118),
        ("f5", 96),
        ("f6", 97),
        ("f7", 98),
        ("f8", 100),
        ("f9", 101),
        ("f10", 109),
        ("f11", 103),
        ("f12", 111),
    ];
    for (name, code) in f {
        assert_eq!(key_code(name), Some(code), "{name}");
    }
    for bad in [
        "f0", "f13", "f14", "f20", "f", "f01", "comma ", " ,", ",,", "grav",
    ] {
        // `f` alone is the letter F: the one entry here that is known.
        if bad == "f" {
            assert_eq!(key_code(bad), Some(3));
        } else {
            assert_eq!(key_code(bad), None, "{bad:?}");
        }
    }
}

const FN_KEY: u64 = 0x0080_0000;
const NUMERIC_PAD: u64 = 0x0020_0000;
const CMD: u64 = 0x0010_0000;
const SHIFT: u64 = 0x0002_0000;
const CTRL: u64 = 0x0004_0000;
const OPT: u64 = 0x0008_0000;

#[test]
fn arrow_keys_carry_the_secondary_fn_and_numeric_pad_flags_of_a_real_keyboard() {
    for name in ["left", "right", "down", "up", "Right", "UP"] {
        assert_eq!(
            key_event_flags(&combo(name)),
            FN_KEY | NUMERIC_PAD,
            "{name}"
        );
    }
    assert_eq!(
        key_event_flags(&combo_of("cmd+right")),
        CMD | FN_KEY | NUMERIC_PAD
    );
    assert_eq!(
        key_event_flags(&combo_of("ctrl+left")),
        CTRL | FN_KEY | NUMERIC_PAD
    );
    assert_eq!(
        key_event_flags(&combo_of("cmd+ctrl+shift+opt+down")),
        CMD | CTRL | SHIFT | OPT | FN_KEY | NUMERIC_PAD
    );
}

#[test]
fn navigation_and_function_keys_carry_the_secondary_fn_flag_only() {
    let names = [
        "home",
        "end",
        "pageup",
        "pagedown",
        "forwarddelete",
        "f1",
        "f2",
        "f3",
        "f4",
        "f5",
        "f6",
        "f7",
        "f8",
        "f9",
        "f10",
        "f11",
        "f12",
        "F5",
    ];
    for name in names {
        assert_eq!(key_event_flags(&combo(name)), FN_KEY, "{name}");
        assert_eq!(
            key_event_flags(&combo_of(&format!("ctrl+{name}"))),
            CTRL | FN_KEY,
            "ctrl+{name}"
        );
    }
}

#[test]
fn ordinary_keys_carry_no_intrinsic_flags_so_event_flags_equal_key_flags() {
    let names = [
        "a",
        "z",
        "0",
        "9",
        "tab",
        "space",
        "return",
        "enter",
        "esc",
        "escape",
        "delete",
        "backspace",
        ",",
        ".",
        "/",
        "[",
        "]",
        "`",
        "-",
        "=",
        "comma",
        "grave",
    ];
    for name in names {
        for bits in 0..16u8 {
            let k = KeyCombo {
                key: name.into(),
                cmd: bits & 1 != 0,
                shift: bits & 2 != 0,
                opt: bits & 4 != 0,
                ctrl: bits & 8 != 0,
                ..KeyCombo::default()
            };
            assert_eq!(key_event_flags(&k), key_flags(&k), "{k:?}");
        }
    }
    // An unknown key has no intrinsic bits either and does not panic.
    assert_eq!(key_event_flags(&combo("nope")), 0);
    assert_eq!(key_event_flags(&combo_of("cmd+nope")), CMD);
}

#[test]
fn key_flags_alone_is_unchanged_for_arrows_and_function_keys() {
    // The typing path (caret collapse with Right, Cmd+Down) and its tests rely on the plain masks.
    assert_eq!(key_flags(&combo("right")), 0);
    assert_eq!(key_flags(&combo("f5")), 0);
    assert_eq!(key_flags(&combo_of("cmd+down")), CMD);
}

// ---------------------------------------------------------------------------
// split_utf16
// ---------------------------------------------------------------------------

#[test]
fn split_utf16_keeps_short_text_whole_and_empty_text_empty() {
    assert_eq!(
        split_utf16("hello é", MAX_UNICODE_UNITS),
        vec!["hello é".to_string()]
    );
    assert!(split_utf16("", MAX_UNICODE_UNITS).is_empty());
    assert_eq!(MAX_UNICODE_UNITS, 20);
}

#[test]
fn split_utf16_counts_an_astral_char_as_two_units() {
    // 20 emoji = 40 units: two pieces of 10.
    let text = "🙂".repeat(20);
    let parts = split_utf16(&text, 20);
    assert_eq!(parts.len(), 2, "{parts:?}");
    assert!(parts.iter().all(|p| utf16_len(p) == 20));
    assert_eq!(parts.concat(), text);
}

#[test]
fn split_utf16_does_not_split_a_cluster_that_fits() {
    // 19 ASCII units then a family emoji (11 units): the cluster moves whole to the next piece.
    let family = "👨‍👩‍👧‍👦";
    let text = format!("{}{}", "a".repeat(19), family);
    let parts = split_utf16(&text, 20);
    assert_eq!(parts, vec!["a".repeat(19), family.to_string()]);
}

#[test]
fn split_utf16_splits_an_oversized_cluster_by_char_never_inside_a_surrogate_pair() {
    // One grapheme: base + 30 combining acute accents (31 units).
    let zalgo = format!("e{}", "\u{301}".repeat(30));
    assert_eq!(zalgo.graphemes(true).count(), 1);
    let parts = split_utf16(&zalgo, 20);
    assert!(parts.len() >= 2);
    assert!(parts.iter().all(|p| utf16_len(p) <= 20 && !p.is_empty()));
    assert_eq!(parts.concat(), zalgo);
}

proptest! {
    #[test]
    fn split_utf16_pieces_rebuild_the_text_and_fit(text in "\\PC{0,80}", max in 2usize..40) {
        let parts = split_utf16(&text, max);
        prop_assert_eq!(parts.concat(), text.clone());
        for p in &parts {
            prop_assert!(!p.is_empty());
            prop_assert!(utf16_len(p) <= max, "piece {:?} has {} units > {}", p, utf16_len(p), max);
        }
        let all_fit = text.graphemes(true).all(|g| utf16_len(g) <= max);
        if all_fit {
            // Cuts only at grapheme boundaries, and greedy: the next grapheme would not have fit.
            let mut starts = std::collections::BTreeSet::new();
            for (i, _) in text.grapheme_indices(true) { starts.insert(i); }
            starts.insert(text.len());
            let mut at = 0;
            for (i, p) in parts.iter().enumerate() {
                prop_assert!(starts.contains(&at), "piece starts inside a grapheme at {}", at);
                at += p.len();
                if let Some(next) = parts.get(i + 1) {
                    let g = next.graphemes(true).next().unwrap();
                    prop_assert!(utf16_len(p) + utf16_len(g) > max, "not greedy: {:?} + {:?}", p, g);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SyntheticEvent tag and raw_guard
// ---------------------------------------------------------------------------

#[test]
fn every_synthetic_event_carries_the_non_zero_atlas_tag() {
    assert_ne!(ATLAS_EVENT_TAG, 0);
    for kind in [
        RawEvent::Key {
            code: 8,
            down: true,
            flags: 0x10_0000,
        },
        RawEvent::Unicode {
            text: "é".into(),
            down: false,
        },
        RawEvent::HidScroll {
            x: 1.0,
            y: 2.0,
            dy: -3,
        },
    ] {
        let e = SyntheticEvent::new(kind.clone());
        assert_eq!(e.tag, ATLAS_EVENT_TAG);
        assert_eq!(e.kind, kind);
    }
}

#[test]
fn raw_guard_table() {
    let g = |secure, cover| RawGuard {
        target_pid: TARGET_PID,
        secure_focus: secure,
        cover,
    };
    assert_eq!(raw_guard(&g(false, Cover::NotApplicable)), Ok(()));
    assert_eq!(raw_guard(&g(false, Cover::At(TARGET_PID))), Ok(()));
    assert_eq!(
        raw_guard(&g(false, Cover::At(TARGET_PID + 1))),
        Err(RefuseReason::Covered)
    );
    assert_eq!(
        raw_guard(&g(false, Cover::At(0))),
        Err(RefuseReason::Covered)
    );
    assert_eq!(
        raw_guard(&g(false, Cover::Unknown)),
        Err(RefuseReason::Covered)
    );
    assert_eq!(
        raw_guard(&g(true, Cover::NotApplicable)),
        Err(RefuseReason::SecureField)
    );
    assert_eq!(
        raw_guard(&g(true, Cover::At(TARGET_PID))),
        Err(RefuseReason::SecureField)
    );
    // Secure wins over covered.
    assert_eq!(
        raw_guard(&g(true, Cover::At(TARGET_PID + 1))),
        Err(RefuseReason::SecureField)
    );
    assert_eq!(
        raw_guard(&g(true, Cover::Unknown)),
        Err(RefuseReason::SecureField)
    );
}

#[test]
fn frame_center_is_the_midpoint_and_degenerate_frames_have_none() {
    assert_eq!(
        frame_center(&frame(100.0, 200.0, 400.0, 200.0)),
        Some((300.0, 300.0))
    );
    assert_eq!(
        frame_center(&frame(-50.0, -20.0, 100.0, 40.0)),
        Some((0.0, 0.0))
    );
    for bad in [
        frame(0.0, 0.0, 0.0, 10.0),
        frame(0.0, 0.0, 10.0, 0.0),
        frame(0.0, 0.0, -5.0, 10.0),
        frame(f64::NAN, 0.0, 10.0, 10.0),
        frame(0.0, 0.0, f64::INFINITY, 10.0),
    ] {
        assert_eq!(frame_center(&bad), None, "{bad:?}");
    }
}

// ---------------------------------------------------------------------------
// Identity re-check with frame and row index (recycled rows, duplicate labels)
// ---------------------------------------------------------------------------

fn node(i: u32, parent: Option<u32>, role: &str, title: &str, f: Option<Rect>) -> Node {
    Node {
        id: NodeId(i),
        parent: parent.map(NodeId),
        children: vec![],
        role: role.into(),
        subrole: None,
        title: title.into(),
        desc: String::new(),
        identifier: String::new(),
        value: None,
        actions: vec![],
        selected: false,
        frame: f,
    }
}

fn snapshot(mut nodes: Vec<Node>) -> Snapshot {
    for i in 0..nodes.len() {
        if let Some(p) = nodes[i].parent {
            let id = nodes[i].id;
            nodes[p.0 as usize].children.push(id);
        }
    }
    Snapshot {
        id: SnapshotId(1),
        app: AppRef {
            pid: TARGET_PID,
            bundle_id: BUNDLE.into(),
            name: "TextEdit".into(),
        },
        taken_ms: 0,
        nodes,
        focus: None,
        secure_focus: false,
        default_button: None,
        complete: true,
        cut: false,
        view_cut: false,
        page: None,
    }
}

/// 0 window; 1 table; 2,3 rows "Invoice" (duplicates); 4 row "Receipt"; 5 button "Archive".
fn table_snapshot() -> Snapshot {
    snapshot(vec![
        node(
            0,
            None,
            "AXWindow",
            "Mail",
            Some(frame(0.0, 0.0, 800.0, 600.0)),
        ),
        node(
            1,
            Some(0),
            "AXTable",
            "Inbox",
            Some(frame(0.0, 50.0, 800.0, 500.0)),
        ),
        node(
            2,
            Some(1),
            "AXRow",
            "Invoice",
            Some(frame(0.0, 100.0, 800.0, 30.0)),
        ),
        node(
            3,
            Some(1),
            "AXRow",
            "Invoice",
            Some(frame(0.0, 130.0, 800.0, 30.0)),
        ),
        node(
            4,
            Some(1),
            "AXRow",
            "Receipt",
            Some(frame(0.0, 160.0, 800.0, 30.0)),
        ),
        node(
            5,
            Some(0),
            "AXButton",
            "Archive",
            Some(frame(700.0, 10.0, 60.0, 20.0)),
        ),
    ])
}

#[test]
fn anchor_of_records_identity_frame_index_and_duplicate_count() {
    let s = table_snapshot();
    let a = anchor_of(&s, NodeId(3));
    assert_eq!(a.identity, crate::atlas::refs::identity_of(&s, NodeId(3)));
    assert_eq!(a.frame, Some(frame(0.0, 130.0, 800.0, 30.0)));
    assert_eq!(a.index_in_parent, 1);
    assert_eq!(a.duplicates, 2);
    assert_eq!(anchor_of(&s, NodeId(2)).duplicates, 2);
    assert_eq!(anchor_of(&s, NodeId(2)).index_in_parent, 0);
    assert_eq!(anchor_of(&s, NodeId(4)).duplicates, 1);
    assert_eq!(anchor_of(&s, NodeId(4)).index_in_parent, 2);
    assert_eq!(anchor_of(&s, NodeId(5)).duplicates, 1);
    assert_eq!(anchor_of(&s, NodeId(5)).index_in_parent, 1);
    assert_eq!(
        anchor_of(&s, NodeId(0)).index_in_parent,
        0,
        "the root has index 0"
    );
}

#[test]
fn a_unique_identity_ignores_index_and_frame() {
    let rec = anchor(
        "AXRow",
        "Receipt",
        2,
        1,
        Some(frame(0.0, 160.0, 800.0, 30.0)),
    );
    // Scrolled far away and re-ordered: still the same unique element.
    let moved = anchor(
        "AXRow",
        "Receipt",
        9,
        0,
        Some(frame(0.0, -900.0, 800.0, 30.0)),
    );
    assert!(anchor_matches(&rec, &moved));
}

#[test]
fn a_different_identity_never_matches() {
    let rec = anchor(
        "AXRow",
        "Invoice",
        1,
        2,
        Some(frame(0.0, 130.0, 800.0, 30.0)),
    );
    let other_title = anchor(
        "AXRow",
        "Receipt",
        1,
        1,
        Some(frame(0.0, 130.0, 800.0, 30.0)),
    );
    let other_role = anchor(
        "AXButton",
        "Invoice",
        1,
        1,
        Some(frame(0.0, 130.0, 800.0, 30.0)),
    );
    assert!(!anchor_matches(&rec, &other_title));
    assert!(!anchor_matches(&rec, &other_role));
    let unique = anchor("AXRow", "Receipt", 2, 1, None);
    assert!(!anchor_matches(
        &unique,
        &anchor("AXRow", "Invoice", 2, 1, None)
    ));
}

#[test]
fn duplicate_labels_need_the_same_index_and_place() {
    let rec = anchor(
        "AXRow",
        "Invoice",
        1,
        2,
        Some(frame(0.0, 130.0, 800.0, 30.0)),
    );
    // Same spot: match, also with sub-tolerance jitter.
    assert!(anchor_matches(
        &rec,
        &anchor(
            "AXRow",
            "Invoice",
            1,
            0,
            Some(frame(0.0, 130.0, 800.0, 30.0))
        )
    ));
    assert!(anchor_matches(
        &rec,
        &anchor(
            "AXRow",
            "Invoice",
            1,
            0,
            Some(frame(
                ANCHOR_FRAME_TOLERANCE_PX,
                130.0 - 5.0,
                800.0 + 3.0,
                30.0
            ))
        )
    ));
    // The recycled row: same label, but it is now the other duplicate (index 0).
    assert!(!anchor_matches(
        &rec,
        &anchor(
            "AXRow",
            "Invoice",
            0,
            0,
            Some(frame(0.0, 100.0, 800.0, 30.0))
        )
    ));
    // Same index but the element sits somewhere else (the list scrolled and recycled the row).
    assert!(!anchor_matches(
        &rec,
        &anchor(
            "AXRow",
            "Invoice",
            1,
            0,
            Some(frame(0.0, 300.0, 800.0, 30.0))
        )
    ));
    // Just past the tolerance on each axis and on size.
    let d = ANCHOR_FRAME_TOLERANCE_PX + 1.0;
    assert!(!anchor_matches(
        &rec,
        &anchor("AXRow", "Invoice", 1, 0, Some(frame(d, 130.0, 800.0, 30.0)))
    ));
    assert!(!anchor_matches(
        &rec,
        &anchor(
            "AXRow",
            "Invoice",
            1,
            0,
            Some(frame(0.0, 130.0 + d, 800.0, 30.0))
        )
    ));
    assert!(!anchor_matches(
        &rec,
        &anchor(
            "AXRow",
            "Invoice",
            1,
            0,
            Some(frame(0.0, 130.0, 800.0 + d, 30.0))
        )
    ));
    assert!(!anchor_matches(
        &rec,
        &anchor(
            "AXRow",
            "Invoice",
            1,
            0,
            Some(frame(0.0, 130.0, 800.0, 30.0 + d))
        )
    ));
}

#[test]
fn duplicate_labels_with_an_unknown_frame_fall_back_to_the_index() {
    let rec = anchor(
        "AXRow",
        "Invoice",
        1,
        2,
        Some(frame(0.0, 130.0, 800.0, 30.0)),
    );
    assert!(anchor_matches(
        &rec,
        &anchor("AXRow", "Invoice", 1, 0, None)
    ));
    assert!(!anchor_matches(
        &rec,
        &anchor("AXRow", "Invoice", 0, 0, None)
    ));
    let rec_no_frame = anchor("AXRow", "Invoice", 1, 2, None);
    assert!(anchor_matches(
        &rec_no_frame,
        &anchor("AXRow", "Invoice", 1, 0, Some(frame(5.0, 5.0, 5.0, 5.0)))
    ));
    assert!(!anchor_matches(
        &rec_no_frame,
        &anchor("AXRow", "Invoice", 2, 0, None)
    ));
}

proptest! {
    // An anchor always matches itself, and moving a duplicate's index never matches.
    #[test]
    fn anchors_match_themselves_and_a_changed_index_breaks_duplicates(
        idx in 0u32..50, other in 0u32..50, dups in 1u32..5,
        x in -1000.0f64..1000.0, y in -1000.0f64..1000.0,
    ) {
        let a = anchor("AXRow", "Invoice", idx, dups, Some(frame(x, y, 100.0, 20.0)));
        prop_assert!(anchor_matches(&a, &a));
        let moved = anchor("AXRow", "Invoice", other, 0, Some(frame(x, y, 100.0, 20.0)));
        prop_assert_eq!(anchor_matches(&a, &moved), dups == 1 || other == idx);
    }
}

// ---------------------------------------------------------------------------
// echo_matches
// ---------------------------------------------------------------------------

#[test]
fn echo_matches_an_insertion_at_the_end_the_start_and_the_middle() {
    assert!(echo_matches("", "hello", "hello"));
    assert!(echo_matches("abc", "abchello", "hello"));
    assert!(echo_matches("abc", "helloabc", "hello"));
    assert!(echo_matches("abc", "abhelloc", "hello"));
}

#[test]
fn echo_matches_unicode_and_newlines() {
    assert!(echo_matches("x", "xhello é 🙂", "hello é 🙂"));
    assert!(echo_matches("é🙂", "é\n🙂", "\n"));
    // NFC-insensitive: typed decomposed, stored composed.
    assert!(echo_matches("", "é", "e\u{301}"));
    assert!(echo_matches("", "e\u{301}", "é"));
}

#[test]
fn echo_does_not_match_when_nothing_or_something_else_arrived() {
    assert!(!echo_matches("abc", "abc", "hello"), "nothing arrived");
    assert!(!echo_matches("abc", "abchellp", "hello"), "wrong text");
    assert!(!echo_matches("abc", "abchello!", "hello"), "extra text");
    assert!(
        !echo_matches("abc", "abhello", "hello"),
        "something was deleted"
    );
    assert!(!echo_matches("abc", "abXc", "hello"));
    assert!(
        !echo_matches("abc", "abchellohello", "hello"),
        "typed twice"
    );
    assert!(!echo_matches("abc", "", "hello"));
}

proptest! {
    #[test]
    fn echo_matches_every_insertion_and_nothing_else(
        before in "[a-zé🙂 \\n]{0,30}", typed in "[a-zé🙂 \\n]{1,10}", cut in 0usize..40,
    ) {
        let chars: Vec<char> = before.chars().collect();
        let p = cut.min(chars.len());
        let head: String = chars[..p].iter().collect();
        let tail: String = chars[p..].iter().collect();
        let after = format!("{head}{typed}{tail}");
        prop_assert!(echo_matches(&before, &after, &typed));
        prop_assert!(!echo_matches(&before, &before, &typed), "unchanged value is not an echo");
        prop_assert!(!echo_matches(&before, &format!("{after}!"), &typed), "extra char");
    }
}

#[test]
fn echo_matches_is_not_quadratic_on_a_big_value() {
    let before = "ab".repeat(25_000);
    let mid = 25_000;
    let after = format!("{}hello{}", &before[..mid], &before[mid..]);
    let wrong = format!("{}hellp{}", &before[..mid], &before[mid..]);
    let t = Instant::now();
    assert!(echo_matches(&before, &after, "hello"));
    assert!(!echo_matches(&before, &wrong, "hello"));
    assert!(t.elapsed().as_millis() < 500, "took {:?}", t.elapsed());
}

// ---------------------------------------------------------------------------
// run_typing against a simulated text surface
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Echo {
    /// The text shows up as soon as it is posted.
    Immediate,
    /// The text shows up this many ms (fake clock) after it was posted.
    After(u64),
    Never,
    /// The app mangles what was typed.
    Garbled,
}

#[derive(Clone, Debug, PartialEq)]
enum TEv {
    Check,
    Collapse,
    Post(String),
    Read,
    Sleep(u64),
}

struct TypeSim {
    value: Option<String>,
    echo: Echo,
    pending: Option<(String, u64)>,
    log: Vec<TEv>,
    clock: u64,
    posted: usize,
    reads: usize,
    abort_after_posts: Option<(usize, RefuseReason)>,
    fail_post_at: Option<usize>,
}

impl TypeSim {
    fn new(value: Option<&str>, echo: Echo) -> TypeSim {
        TypeSim {
            value: value.map(str::to_string),
            echo,
            pending: None,
            log: vec![],
            clock: 0,
            posted: 0,
            reads: 0,
            abort_after_posts: None,
            fail_post_at: None,
        }
    }
    fn posts(&self) -> Vec<String> {
        self.log
            .iter()
            .filter_map(|e| {
                if let TEv::Post(s) = e {
                    Some(s.clone())
                } else {
                    None
                }
            })
            .collect()
    }
    fn slept(&self) -> u64 {
        self.log
            .iter()
            .map(|e| if let TEv::Sleep(m) = e { *m } else { 0 })
            .sum()
    }
}

impl TypeIo for TypeSim {
    fn may_continue(&mut self) -> Result<(), RefuseReason> {
        self.log.push(TEv::Check);
        match self.abort_after_posts {
            Some((n, r)) if self.posted >= n => Err(r),
            _ => Ok(()),
        }
    }
    fn post_collapse(&mut self) -> Result<(), PostErr> {
        self.log.push(TEv::Collapse);
        Ok(())
    }
    fn post_text(&mut self, chunk: &str) -> Result<(), PostErr> {
        if self.fail_post_at == Some(self.posted) {
            return Err(PostErr);
        }
        self.log.push(TEv::Post(chunk.to_string()));
        self.posted += 1;
        let shown = match self.echo {
            Echo::Garbled => format!("{chunk}#"),
            _ => chunk.to_string(),
        };
        match self.echo {
            Echo::Immediate | Echo::Garbled => {
                if let Some(v) = &mut self.value {
                    v.push_str(&shown);
                }
            }
            Echo::After(ms) => self.pending = Some((shown, self.clock + ms)),
            Echo::Never => {}
        }
        Ok(())
    }
    fn read_value(&mut self) -> Option<String> {
        self.log.push(TEv::Read);
        self.reads += 1;
        assert!(self.reads < 10_000, "read_value in a loop without sleeping");
        if let Some((text, ready)) = self.pending.clone() {
            if self.clock >= ready {
                if let Some(v) = &mut self.value {
                    v.push_str(&text);
                }
                self.pending = None;
            }
        }
        self.value.clone()
    }
    fn sleep_ms(&mut self, ms: u64) {
        self.log.push(TEv::Sleep(ms));
        self.clock += ms;
    }
}

fn chunk_steps(text: &str) -> Vec<TypingStep> {
    plan(
        text,
        &TypeTarget {
            secure: false,
            has_selection: false,
        },
    )
    .unwrap()
}

const LONG45: &str = "aaaaaaaaaaaaaaaaaaaabbbbbbbbbbbbbbbbbbbbccccc";

#[test]
fn default_pacing_is_400_20_40() {
    assert_eq!(
        Pacing::default(),
        Pacing {
            echo_timeout_ms: 400,
            poll_ms: 20,
            blind_gap_ms: 40
        }
    );
}

#[test]
fn typing_is_paced_on_the_echo_one_chunk_at_a_time() {
    let mut io = TypeSim::new(Some(""), Echo::Immediate);
    let r = run_typing(&chunk_steps(LONG45), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 3,
            outcome: TypingOutcome::Echoed
        }
    );
    assert_eq!(
        io.posts(),
        vec!["a".repeat(20), "b".repeat(20), "ccccc".to_string()]
    );
    assert_eq!(io.value.as_deref(), Some(LONG45));
    // Never two posts in a row: a read-back (the echo) sits between them.
    let post_idx: Vec<usize> = io
        .log
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, TEv::Post(_)))
        .map(|(i, _)| i)
        .collect();
    for w in post_idx.windows(2) {
        assert!(
            io.log[w[0]..w[1]].contains(&TEv::Read),
            "no echo read between posts: {:?}",
            io.log
        );
    }
}

#[test]
fn a_late_echo_within_the_timeout_is_waited_for() {
    let mut io = TypeSim::new(Some("x"), Echo::After(60));
    let r = run_typing(&chunk_steps(LONG45), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 3,
            outcome: TypingOutcome::Echoed
        }
    );
    assert!(io.slept() >= 3 * 60, "waited {} ms", io.slept());
    assert!(
        io.log
            .iter()
            .all(|e| !matches!(e, TEv::Sleep(m) if *m > 20)),
        "sleeps are poll-sized"
    );
}

#[test]
fn an_echo_that_never_comes_stops_after_the_first_chunk() {
    for echo in [Echo::Never, Echo::After(5_000), Echo::Garbled] {
        let mut io = TypeSim::new(Some("abc"), echo);
        let r = run_typing(&chunk_steps(LONG45), &mut io, &Pacing::default());
        assert_eq!(
            r,
            TypingReport {
                sent_chunks: 1,
                outcome: TypingOutcome::EchoMismatch { chunk: 0 }
            },
            "{echo:?}"
        );
        assert_eq!(
            io.posts().len(),
            1,
            "later chunks must not be sent: {echo:?}"
        );
        let p = Pacing::default();
        assert!(
            io.slept() >= p.echo_timeout_ms && io.slept() <= p.echo_timeout_ms + p.poll_ms,
            "slept {} for {echo:?}",
            io.slept()
        );
        assert!(
            io.reads <= (p.echo_timeout_ms / p.poll_ms) as usize + 2,
            "{} reads",
            io.reads
        );
    }
}

#[test]
fn a_mismatch_on_a_later_chunk_reports_which_one() {
    // Echo works until the app starts dropping text after two posts.
    struct DropsLater(TypeSim);
    impl TypeIo for DropsLater {
        fn may_continue(&mut self) -> Result<(), RefuseReason> {
            self.0.may_continue()
        }
        fn post_collapse(&mut self) -> Result<(), PostErr> {
            self.0.post_collapse()
        }
        fn post_text(&mut self, chunk: &str) -> Result<(), PostErr> {
            if self.0.posted >= 2 {
                self.0.echo = Echo::Never;
            }
            self.0.post_text(chunk)
        }
        fn read_value(&mut self) -> Option<String> {
            self.0.read_value()
        }
        fn sleep_ms(&mut self, ms: u64) {
            self.0.sleep_ms(ms)
        }
    }
    let mut io = DropsLater(TypeSim::new(Some(""), Echo::Immediate));
    let text = format!("{}{}{}", "a".repeat(20), "b".repeat(20), "c".repeat(20));
    let r = run_typing(&chunk_steps(&text), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 3,
            outcome: TypingOutcome::EchoMismatch { chunk: 2 }
        }
    );
}

#[test]
fn an_unreadable_value_types_blind_with_a_gap_between_chunks() {
    let mut io = TypeSim::new(None, Echo::Immediate);
    let r = run_typing(&chunk_steps(LONG45), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 3,
            outcome: TypingOutcome::Blind
        }
    );
    assert_eq!(io.posts().len(), 3);
    let gaps = io
        .log
        .iter()
        .filter(|e| matches!(e, TEv::Sleep(40)))
        .count();
    assert!(
        gaps >= 2,
        "need a blind gap between chunks, got {gaps}: {:?}",
        io.log
    );
}

#[test]
fn a_selection_is_collapsed_first_and_the_collapse_is_not_echo_compared() {
    let steps = plan(
        "hi",
        &TypeTarget {
            secure: false,
            has_selection: true,
        },
    )
    .unwrap();
    let mut io = TypeSim::new(Some("selected"), Echo::Immediate);
    let r = run_typing(&steps, &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 1,
            outcome: TypingOutcome::Echoed
        }
    );
    let c = io
        .log
        .iter()
        .position(|e| *e == TEv::Collapse)
        .expect("collapse posted");
    let p = io
        .log
        .iter()
        .position(|e| matches!(e, TEv::Post(_)))
        .unwrap();
    assert!(c < p);
}

// ---- run_typing with SelectAll / DeleteSelection (the `replace` verb) ----
// The fake field holds "old draft" until DeleteSelection clears it, then echoes typed text at
// once. The first chunk's echo can only match against the post-delete value ("fresh" is not an
// insertion into "old draft"), so this fails unless `run_typing` re-reads `prev` after the delete.

#[derive(Clone, Debug, PartialEq)]
enum REv {
    Check,
    SelectAll,
    Delete,
    Post(String),
    Read,
    Sleep(u64),
}

struct ReplaceSim {
    value: Option<String>,
    selected: bool,
    log: Vec<REv>,
    posted: usize,
    fail_select_all: bool,
    fail_delete: bool,
}

impl ReplaceSim {
    fn new(value: &str) -> ReplaceSim {
        ReplaceSim {
            value: Some(value.to_string()),
            selected: false,
            log: vec![],
            posted: 0,
            fail_select_all: false,
            fail_delete: false,
        }
    }
    fn order(&self) -> Vec<&'static str> {
        self.log
            .iter()
            .map(|e| match e {
                REv::SelectAll => "select-all",
                REv::Delete => "delete",
                REv::Post(_) => "post",
                _ => "other",
            })
            .filter(|s| *s != "other")
            .collect()
    }
}

impl TypeIo for ReplaceSim {
    fn may_continue(&mut self) -> Result<(), RefuseReason> {
        self.log.push(REv::Check);
        Ok(())
    }
    fn post_collapse(&mut self) -> Result<(), PostErr> {
        panic!("a replace never collapses")
    }
    fn post_select_all(&mut self) -> Result<(), PostErr> {
        if self.fail_select_all {
            return Err(PostErr);
        }
        self.log.push(REv::SelectAll);
        self.selected = true;
        Ok(())
    }
    fn post_delete_selection(&mut self) -> Result<(), PostErr> {
        if self.fail_delete {
            return Err(PostErr);
        }
        self.log.push(REv::Delete);
        if self.selected {
            if let Some(v) = &mut self.value {
                v.clear();
            }
            self.selected = false;
        }
        Ok(())
    }
    fn post_text(&mut self, chunk: &str) -> Result<(), PostErr> {
        self.log.push(REv::Post(chunk.to_string()));
        self.posted += 1;
        if let Some(v) = &mut self.value {
            v.push_str(chunk);
        }
        Ok(())
    }
    fn read_value(&mut self) -> Option<String> {
        self.log.push(REv::Read);
        self.value.clone()
    }
    fn sleep_ms(&mut self, ms: u64) {
        self.log.push(REv::Sleep(ms));
    }
}

#[test]
fn replace_typing_selects_deletes_then_types_into_the_cleared_field() {
    let mut io = ReplaceSim::new("old draft");
    let r = run_typing(&plan_replace("fresh"), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 1,
            outcome: TypingOutcome::Echoed
        }
    );
    assert_eq!(io.order(), vec!["select-all", "delete", "post"]);
    assert_eq!(io.value.as_deref(), Some("fresh"), "the old text is gone");
}

#[test]
fn replace_typing_of_a_long_text_chunks_after_the_delete() {
    let mut io = ReplaceSim::new("old draft");
    let r = run_typing(&plan_replace(LONG45), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 3,
            outcome: TypingOutcome::Echoed
        }
    );
    assert_eq!(io.value.as_deref(), Some(LONG45));
}

#[test]
fn replace_typing_of_nothing_only_selects_and_deletes() {
    let mut io = ReplaceSim::new("old draft");
    let r = run_typing(&plan_replace(""), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 0,
            outcome: TypingOutcome::Blind
        }
    );
    assert_eq!(io.order(), vec!["select-all", "delete"]);
    assert_eq!(io.value.as_deref(), Some(""), "cleared, nothing typed");
}

#[test]
fn a_failed_select_all_or_delete_stops_replace_typing_before_any_text() {
    let mut io = ReplaceSim::new("old draft");
    io.fail_select_all = true;
    let r = run_typing(&plan_replace("fresh"), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 0,
            outcome: TypingOutcome::PostFailed
        }
    );
    assert!(io.log.iter().all(|e| !matches!(e, REv::Post(_))));
    assert_eq!(io.value.as_deref(), Some("old draft"), "untouched");

    let mut io = ReplaceSim::new("old draft");
    io.fail_delete = true;
    let r = run_typing(&plan_replace("fresh"), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 0,
            outcome: TypingOutcome::PostFailed
        }
    );
    assert_eq!(
        io.order(),
        vec!["select-all"],
        "no delete and no text after a failed delete"
    );
    assert_eq!(io.value.as_deref(), Some("old draft"), "untouched");
}

#[test]
fn the_kill_switch_is_consulted_before_every_post() {
    let mut io = TypeSim::new(Some(""), Echo::Immediate);
    run_typing(&chunk_steps(LONG45), &mut io, &Pacing::default());
    for (i, e) in io.log.iter().enumerate() {
        if matches!(e, TEv::Post(_)) {
            assert_eq!(
                io.log[..i]
                    .iter()
                    .rev()
                    .find(|x| matches!(x, TEv::Check | TEv::Post(_))),
                Some(&TEv::Check),
                "post at {i} without a check right before: {:?}",
                io.log
            );
        }
    }
}

#[test]
fn aborting_before_the_first_chunk_sends_nothing() {
    let mut io = TypeSim::new(Some(""), Echo::Immediate);
    io.abort_after_posts = Some((0, RefuseReason::UserActive));
    let r = run_typing(&chunk_steps(LONG45), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 0,
            outcome: TypingOutcome::Aborted(RefuseReason::UserActive)
        }
    );
    assert!(io.posts().is_empty() && !io.log.contains(&TEv::Collapse));
}

#[test]
fn aborting_mid_text_stops_where_it_is() {
    let mut io = TypeSim::new(Some(""), Echo::Immediate);
    io.abort_after_posts = Some((2, RefuseReason::StaleEpoch));
    let r = run_typing(&chunk_steps(LONG45), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 2,
            outcome: TypingOutcome::Aborted(RefuseReason::StaleEpoch)
        }
    );
    assert_eq!(io.posts().len(), 2);
}

#[test]
fn a_failing_post_stops_typing() {
    let mut io = TypeSim::new(Some(""), Echo::Immediate);
    io.fail_post_at = Some(0);
    assert_eq!(
        run_typing(&chunk_steps(LONG45), &mut io, &Pacing::default()),
        TypingReport {
            sent_chunks: 0,
            outcome: TypingOutcome::PostFailed
        }
    );
    let mut io = TypeSim::new(Some(""), Echo::Immediate);
    io.fail_post_at = Some(1);
    assert_eq!(
        run_typing(&chunk_steps(LONG45), &mut io, &Pacing::default()),
        TypingReport {
            sent_chunks: 1,
            outcome: TypingOutcome::PostFailed
        }
    );
}

#[test]
fn typing_unicode_text_in_one_chunk_echoes() {
    let mut io = TypeSim::new(Some(""), Echo::Immediate);
    let r = run_typing(&chunk_steps("hello é 🙂"), &mut io, &Pacing::default());
    assert_eq!(
        r,
        TypingReport {
            sent_chunks: 1,
            outcome: TypingOutcome::Echoed
        }
    );
    assert_eq!(io.value.as_deref(), Some("hello é 🙂"));
}

proptest! {
    #[test]
    fn immediate_echo_types_exactly_the_chunks_in_order(text in "\\PC{1,100}", base in "[a-z ]{0,20}") {
        let steps = chunk_steps(&text);
        let mut io = TypeSim::new(Some(&base), Echo::Immediate);
        let r = run_typing(&steps, &mut io, &Pacing::default());
        let want: Vec<String> = steps.iter().map(|s| match s { TypingStep::Chunk(c) => c.clone(), TypingStep::Collapse | TypingStep::SelectAll | TypingStep::DeleteSelection => unreachable!() }).collect();
        prop_assert_eq!(r, TypingReport { sent_chunks: want.len(), outcome: TypingOutcome::Echoed });
        prop_assert_eq!(io.posts(), want);
        prop_assert_eq!(io.value.unwrap(), format!("{base}{text}"));
    }
}

#[test]
fn typing_result_table() {
    use VerifyOutcome::*;
    let rep = |sent, outcome| TypingReport {
        sent_chunks: sent,
        outcome,
    };
    assert_eq!(
        typing_result(&rep(3, TypingOutcome::Echoed)),
        (Delivery::Sent, Verified)
    );
    assert_eq!(
        typing_result(&rep(3, TypingOutcome::Blind)),
        (Delivery::Sent, NoEvidence)
    );
    assert_eq!(
        typing_result(&rep(1, TypingOutcome::EchoMismatch { chunk: 0 })),
        (Delivery::SentUncertain, NoEvidence)
    );
    assert_eq!(
        typing_result(&rep(0, TypingOutcome::Aborted(RefuseReason::UserActive))),
        (Delivery::Refused(RefuseReason::UserActive), NoEvidence)
    );
    assert_eq!(
        typing_result(&rep(2, TypingOutcome::Aborted(RefuseReason::UserActive))),
        (Delivery::SentUncertain, NoEvidence)
    );
    assert_eq!(
        typing_result(&rep(0, TypingOutcome::PostFailed)),
        (Delivery::NotPerformed(AxErr::ApiDisabled), NoEvidence)
    );
    assert_eq!(
        typing_result(&rep(2, TypingOutcome::PostFailed)),
        (Delivery::SentUncertain, NoEvidence)
    );
}

// ---------------------------------------------------------------------------
// verify_effect
// ---------------------------------------------------------------------------

fn obs(before: Option<&str>, after: Option<&str>, events: Vec<DeskEvent>) -> Observed {
    Observed {
        value_before: before.map(str::to_string),
        value_after: after.map(str::to_string),
        events,
    }
}

#[test]
fn set_value_is_verified_only_by_an_equal_read_back() {
    let a = Action::SetValue("héllo".into());
    assert_eq!(
        verify_effect(&a, &obs(Some(""), Some("héllo"), vec![]), TARGET_PID),
        VerifyOutcome::Verified
    );
    assert_eq!(
        verify_effect(&a, &obs(Some(""), Some("he\u{301}llo"), vec![]), TARGET_PID),
        VerifyOutcome::Verified,
        "NFC"
    );
    assert_eq!(
        verify_effect(&a, &obs(Some(""), Some("hello"), vec![]), TARGET_PID),
        VerifyOutcome::NoEvidence
    );
    assert_eq!(
        verify_effect(&a, &obs(Some(""), None, vec![]), TARGET_PID),
        VerifyOutcome::NoEvidence
    );
    // A Value event alone is not a read-back.
    assert_eq!(
        verify_effect(
            &a,
            &obs(None, None, vec![e_value(TARGET_PID, 1)]),
            TARGET_PID
        ),
        VerifyOutcome::NoEvidence
    );
    // Clearing a field verifies against an empty read-back.
    assert_eq!(
        verify_effect(
            &Action::SetValue(String::new()),
            &obs(Some("old"), Some(""), vec![]),
            TARGET_PID
        ),
        VerifyOutcome::Verified
    );
}

#[test]
fn type_text_is_verified_by_an_inserted_echo() {
    let a = Action::TypeText("hi".into());
    assert_eq!(
        verify_effect(&a, &obs(Some("ab"), Some("ahib"), vec![]), TARGET_PID),
        VerifyOutcome::Verified
    );
    assert_eq!(
        verify_effect(&a, &obs(Some("ab"), Some("ab"), vec![]), TARGET_PID),
        VerifyOutcome::NoEvidence
    );
    assert_eq!(
        verify_effect(&a, &obs(None, Some("ahib"), vec![]), TARGET_PID),
        VerifyOutcome::NoEvidence
    );
    assert_eq!(
        verify_effect(&a, &obs(Some("ab"), None, vec![]), TARGET_PID),
        VerifyOutcome::NoEvidence
    );
}

#[test]
fn press_is_verified_by_a_desktop_event_on_the_target_pid() {
    let none = obs(None, None, vec![]);
    assert_eq!(
        verify_effect(&Action::Press, &none, TARGET_PID),
        VerifyOutcome::NoEvidence
    );
    for e in [
        e_value(TARGET_PID, 1),
        e_focus(TARGET_PID, 1),
        e_menu_opened(TARGET_PID, 1),
        e_layout(TARGET_PID, 1),
        DeskEvent::WindowCreated {
            pid: TARGET_PID,
            at_ms: 1,
        },
        DeskEvent::WindowClosed {
            pid: TARGET_PID,
            at_ms: 1,
        },
        DeskEvent::MenuClosed {
            pid: TARGET_PID,
            at_ms: 1,
        },
        DeskEvent::SelectedText {
            pid: TARGET_PID,
            at_ms: 1,
        },
    ] {
        assert_eq!(
            verify_effect(
                &Action::Press,
                &obs(None, None, vec![e.clone()]),
                TARGET_PID
            ),
            VerifyOutcome::Verified,
            "{e:?}"
        );
        assert_eq!(
            verify_effect(
                &Action::Press,
                &obs(None, None, vec![ev_other(&e)]),
                TARGET_PID
            ),
            VerifyOutcome::NoEvidence,
            "other pid {e:?}"
        );
    }
    // Activation alone is not evidence that a press did anything.
    assert_eq!(
        verify_effect(
            &Action::Press,
            &obs(None, None, vec![e_activated(TARGET_PID, 1)]),
            TARGET_PID
        ),
        VerifyOutcome::NoEvidence
    );
    for a in [
        Action::Key(combo("tab")),
        Action::Scroll { dy: 3 },
        Action::MenuPath(vec!["File".into()]),
    ] {
        assert_eq!(
            verify_effect(
                &a,
                &obs(None, None, vec![e_layout(TARGET_PID, 1)]),
                TARGET_PID
            ),
            VerifyOutcome::Verified,
            "{a:?}"
        );
        assert_eq!(
            verify_effect(&a, &none, TARGET_PID),
            VerifyOutcome::NoEvidence,
            "{a:?}"
        );
    }
}

/// The same event on another pid.
fn ev_other(e: &DeskEvent) -> DeskEvent {
    let p = TARGET_PID + 1;
    match e {
        DeskEvent::Focus { at_ms, .. } => DeskEvent::Focus {
            pid: p,
            at_ms: *at_ms,
        },
        DeskEvent::Value { el_hash, at_ms, .. } => DeskEvent::Value {
            pid: p,
            el_hash: *el_hash,
            at_ms: *at_ms,
        },
        DeskEvent::WindowCreated { at_ms, .. } => DeskEvent::WindowCreated {
            pid: p,
            at_ms: *at_ms,
        },
        DeskEvent::WindowClosed { at_ms, .. } => DeskEvent::WindowClosed {
            pid: p,
            at_ms: *at_ms,
        },
        DeskEvent::MenuOpened { at_ms, .. } => DeskEvent::MenuOpened {
            pid: p,
            at_ms: *at_ms,
        },
        DeskEvent::MenuClosed { at_ms, .. } => DeskEvent::MenuClosed {
            pid: p,
            at_ms: *at_ms,
        },
        DeskEvent::Layout { at_ms, .. } => DeskEvent::Layout {
            pid: p,
            at_ms: *at_ms,
        },
        DeskEvent::SelectedText { at_ms, .. } => DeskEvent::SelectedText {
            pid: p,
            at_ms: *at_ms,
        },
        DeskEvent::AppActivated { at_ms, .. } => DeskEvent::AppActivated {
            pid: p,
            at_ms: *at_ms,
        },
    }
}

#[test]
fn show_menu_raise_and_open_app_have_their_own_evidence() {
    let opened = obs(None, None, vec![e_menu_opened(TARGET_PID, 1)]);
    assert_eq!(
        verify_effect(&Action::ShowMenu, &opened, TARGET_PID),
        VerifyOutcome::Verified
    );
    assert_eq!(
        verify_effect(
            &Action::ShowMenu,
            &obs(None, None, vec![e_value(TARGET_PID, 1)]),
            TARGET_PID
        ),
        VerifyOutcome::NoEvidence
    );
    assert_eq!(
        verify_effect(
            &Action::ShowMenu,
            &obs(None, None, vec![e_menu_opened(TARGET_PID + 1, 1)]),
            TARGET_PID
        ),
        VerifyOutcome::NoEvidence
    );

    for e in [e_focus(TARGET_PID, 1), e_activated(TARGET_PID, 1)] {
        assert_eq!(
            verify_effect(&Action::Raise, &obs(None, None, vec![e]), TARGET_PID),
            VerifyOutcome::Verified
        );
    }
    assert_eq!(
        verify_effect(
            &Action::Raise,
            &obs(None, None, vec![e_layout(TARGET_PID, 1)]),
            TARGET_PID
        ),
        VerifyOutcome::NoEvidence
    );

    // The launched app is a different process than the one the action was aimed at.
    let open = Action::OpenApp("Safari".into());
    assert_eq!(
        verify_effect(
            &open,
            &obs(None, None, vec![e_activated(777, 1)]),
            TARGET_PID
        ),
        VerifyOutcome::Verified
    );
    assert_eq!(
        verify_effect(&open, &obs(None, None, vec![e_layout(777, 1)]), TARGET_PID),
        VerifyOutcome::NoEvidence
    );
}

// ---------------------------------------------------------------------------
// actuate() against a fake OS
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Call {
    MayContinue,
    ReadTarget(NodeId),
    FocusIs(NodeId),
    SecureFocus(i32),
    WindowFrame(i32),
    ElementAt,
    Press(NodeId),
    ShowMenu(NodeId),
    Raise(i32, Option<NodeId>),
    SetValue(NodeId, String),
    Focus(NodeId),
    MenuPath(i32, Vec<String>),
    ReadValue(NodeId),
    Post(i32),
    OpenApp(Vec<String>),
    Drain,
    Sleep(u64),
    HasSelection(NodeId),
    SelectRange(NodeId, usize, usize),
    /// `ActOs::activate(pid)`.
    Activate(i32),
    /// `ActOs::post_hid(ev)`: a key or text event through the global HID tap, aimed at no pid.
    PostHid,
    /// `ActOs::keep_pointer()`: the pointer the act moved is left where it is.
    KeepPointer,
}

impl Call {
    /// A call that changes something on the desktop.
    fn is_act(&self) -> bool {
        matches!(
            self,
            Call::Press(_)
                | Call::ShowMenu(_)
                | Call::Raise(..)
                | Call::SetValue(..)
                | Call::SelectRange(..)
                | Call::Focus(_)
                | Call::MenuPath(..)
                | Call::Post(_)
                | Call::OpenApp(_)
                | Call::Activate(_)
                | Call::PostHid
        )
    }
}

/// Where the app's keyboard focus is, separately from what the target element reports about itself
/// (`TargetFacts::focused` is the element's own `AXFocused`; the app's `AXFocusedUIElement` is this).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppFocus {
    /// The target element.
    Target,
    /// Some other (ordinary) element.
    Other,
    /// A secure text field.
    Secure,
}

struct FakeOs {
    /// The date field of a page, which then gets the keys and the clicks.
    date: RefCell<Option<date_field::FakeDate>>,
    /// What the actuator said the field shows.
    shown: RefCell<Option<String>>,
    calls: RefCell<Vec<Call>>,
    posts: RefCell<Vec<(i32, SyntheticEvent)>>,
    refuse: Cell<Option<RefuseReason>>,
    /// `may_continue` starts refusing after this many calls.
    kill_after: Cell<Option<u32>>,
    may_calls: Cell<u32>,
    /// `may_continue` starts refusing once this many events were posted (a kill mid-typing that does
    /// not depend on how many checks the actuator makes).
    kill_after_events: Cell<Option<usize>>,
    /// `may_continue` refuses with this reason from the moment `read_target` has been called: the kill
    /// lands between the live read and the act.
    kill_on_read: Cell<Option<RefuseReason>>,
    /// The pid the OS handle was snapshotted for.
    bound_pid: i32,
    app_focus: Cell<AppFocus>,
    /// `ax_focus` returning 0 moves the app focus to the target (false: it "succeeds" and nothing moves).
    ax_focus_moves: bool,
    focus_is_err: Cell<Option<ReadErr>>,
    /// Once this many events were posted the app focus jumps (the user clicked elsewhere, a password
    /// sheet came up).
    focus_jump_after_events: Cell<Option<(usize, AppFocus)>>,
    /// The app focus jumps the first time the target's value is read.
    focus_jump_on_read: Cell<Option<AppFocus>>,
    /// Desktop events the OS delivers from inside an act call (`ax_press`, `post`, ...): they exist
    /// only after the act started, unlike `events`, which were already queued before it.
    act_events: RefCell<Vec<DeskEvent>>,
    target: RefCell<Result<LiveTarget, ReadErr>>,
    secure_focus: bool,
    window: Option<Rect>,
    at_point: Option<i32>,
    system_ui: Option<SystemUi>,
    press: i32,
    show_menu: i32,
    /// The element with an open menu, and whether the menu closes when it is asked to (`AXCancel`).
    menu: Cell<Option<(Option<NodeId>, bool)>>,
    raise: i32,
    set_value: i32,
    focus: i32,
    menu_path: i32,
    value: RefCell<Option<String>>,
    set_value_applies: bool,
    echo: Echo,
    events: RefCell<Vec<DeskEvent>>,
    open: Result<(), i32>,
    post_fails_after: Option<usize>,
    /// What `ax_changed` answers (a fresh walk compared with the bound snapshot).
    changed: Cell<Option<bool>>,
    /// What the tree is from each time of the clock on, compared with the bound snapshot (`None`: the same).
    /// Empty: `changed` answers.
    tree_from: RefCell<Vec<(u64, Option<u64>)>>,
    /// What one look at the tree costs on the clock, what the actuator is told it does (`None`: that), and how
    /// often it was looked at.
    tree_cost_ms: Cell<u64>,
    tree_told_ms: Cell<Option<u64>>,
    /// What `answers` says.
    stuck: Cell<bool>,
    tree_looks: Cell<u32>,
    /// After a successful `ax_focus` the app takes this many `focus_is` calls to report the
    /// focus (Chromium moves focus asynchronously); 0 = immediately.
    focus_lag: Cell<u32>,
    focus_pending: Cell<Option<u32>>,
    /// What `ActOs::has_selection` (the selection read after focusing) answers.
    selection_after_focus: Cell<Option<bool>>,
    /// The pid `ActOs::frontmost_pid` answers (default: the target app is already in front).
    frontmost: Cell<Option<i32>>,
    /// What `ActOs::activate` returns; 0 brings the app to the front at once.
    activate_code: Cell<i32>,
    /// A posted mouse button release moves the app focus here (the click landed in the field,
    /// or on something else), after `click_focus_lag` further `focus_is` calls when the target.
    click_focus: Cell<Option<AppFocus>>,
    click_focus_lag: Cell<u32>,
    /// The OS clock `ActOs::now_ms` answers. `sleep_ms` and `focus_is` advance it (the
    /// fake never sleeps for real), so a wall-clock bound can be told from a sum of sleeps.
    clock_ms: Cell<u64>,
    /// Every `focus_is` call costs this many ms of the clock (a slow AX read).
    focus_is_cost_ms: Cell<u64>,
    focus_is_calls: Cell<u32>,
    /// `may_continue` refuses with this reason from the moment the named OS call ran
    /// (a kill that lands inside that call).
    kill_on_activate: Cell<Option<RefuseReason>>,
    kill_on_element_at: Cell<Option<RefuseReason>>,
    /// ... from the `n`th (1-based) `focus_is` call on.
    kill_on_focus_is_call: Cell<Option<(u32, RefuseReason)>>,
    /// What `ActOs::key_receiver` answers; with `Focused` the typed echo lands in
    /// `focused_value` (the focused editable), not in `value` (the planner's target).
    receiver: Cell<KeyReceiver>,
    focused_value: RefCell<Option<String>>,
    focused_selection: Cell<Option<bool>>,
    /// What `ActOs::hit_within` answers (the topmost element at the click point is the
    /// target or inside it).
    hit_within: Cell<Option<bool>>,
    /// The answers of the next `hit_within` calls, before `hit_within` applies (a late hit test).
    hit_script: RefCell<Vec<Option<bool>>>,
    /// What `in_file_panel` answers.
    file_panel: Cell<bool>,
    /// The user takes over while `in_file_panel` looks.
    kill_on_panel_look: Cell<bool>,
    /// The very first `post` is refused, later ones go through.
    post_fail_first: Cell<bool>,
    /// What `ActOs::focused_takes_text` answers (the app's focused element is a text box).
    /// False, like the trait default: a `Focused` receiver is refused unless a fixture says it is one.
    focused_takes_text: Cell<bool>,
    /// How many times the actuator asked `focused_takes_text`.
    focused_takes_text_asked: Cell<u32>,
    /// Desktop events that only show up in `drain_events` once the fake clock has reached their
    /// time (`sleep_ms` advances it): evidence that arrives a while after the act, like the real
    /// observer's notifications.
    delayed_events: RefCell<Vec<(u64, DeskEvent)>>,
    /// Every event that went through `ActOs::post_hid` (the global HID tap), with whether Spotlight was up
    /// at that moment. `posts` stays the pid-targeted events only, so a Spotlight act leaves it empty.
    hid_posts: RefCell<Vec<(SyntheticEvent, bool)>>,
    /// Spotlight is up this many fake ms after `cmd+space` went through the HID tap; `None`: it never comes up.
    spotlight_delay_ms: Cell<Option<u64>>,
    cmd_space_at: Cell<Option<u64>>,
    /// Spotlight loses the keyboard as soon as text was typed (the user clicked away, another window took it).
    spotlight_lost_after_text: Cell<bool>,
    text_typed: Cell<bool>,
    /// Spotlight already has the keyboard before the act starts (the user opened it).
    spotlight_up_already: Cell<bool>,
    /// Spotlight loses the keyboard once this many unicode chunks went through the HID tap.
    spotlight_lost_after_chunks: Cell<Option<usize>>,
    chunks_typed: Cell<usize>,
    /// Spotlight loses the keyboard inside the named OS call, once the text went in
    /// (the window that takes it away lands in the middle of the actuator's last bookkeeping).
    spotlight_lost_on_drain: Cell<bool>,
    spotlight_lost_on_frontmost: Cell<bool>,
    spotlight_gone: Cell<bool>,
    /// Every `ActOs::spotlight_up` call costs this many ms of the clock (a slow
    /// window-server read); the answer is the state before the cost is paid.
    spotlight_up_cost_ms: Cell<u64>,
    spotlight_up_calls: Cell<u32>,
    /// `may_continue` refuses from the `n`th (1-based) `spotlight_up` call on.
    kill_on_spotlight_up_call: Cell<Option<(u32, RefuseReason)>>,
    /// The whole value is selected (Cmd+A went out, Delete has not): the next Delete clears it.
    select_all: Cell<bool>,
    /// The live selection as `(start, length)` in UTF-16 units, there from `.0` fake ms on. Delete and typed text
    /// act on it, at its place in the value.
    chosen: Cell<Option<(u64, usize, usize)>>,
    /// What `select_range` answers, and whether the app then selects.
    select_code: Cell<i32>,
    select_applies: Cell<bool>,
    /// What the next pointer or key event selects (as `chosen`), and what the field selects and holds once it gets
    /// the focus.
    act_selects: Cell<Option<(u64, usize, usize)>>,
    focus_selects: Cell<Option<(usize, usize)>>,
    focus_shows: RefCell<Option<String>>,
    /// The value turns into this when a range is selected.
    select_shows: RefCell<Option<String>>,
    /// What the actuator remembers between two acts.
    memory: KeyQuiet,
    /// The first `post_hid` is refused (no permission to post).
    hid_fail_first: Cell<bool>,
    /// System keys: the `n`th (0-based) `post_hid` call is refused, the ones before and after go through.
    hid_fail_at: Cell<Option<usize>>,
    hid_attempts: Cell<usize>,
    /// Once `return` went through the HID tap, the frontmost app becomes this pid after `.0` fake ms.
    frontmost_after_return: Cell<Option<(u64, i32)>>,
    return_at: Cell<Option<u64>>,
    /// Events that appear the moment `cmd+space` is posted (Spotlight's own window).
    events_on_cmd_space: RefCell<Vec<DeskEvent>>,
    /// Events that appear `.0` fake ms after `return` was posted (the launched app's window).
    events_after_return: RefCell<Vec<(u64, DeskEvent)>>,
}

impl FakeOs {
    fn new(t: LiveTarget) -> FakeOs {
        // An element that reports itself focused is, by default, the app's focus too.
        let app_focus = if t.facts.focused {
            AppFocus::Target
        } else {
            AppFocus::Other
        };
        FakeOs {
            date: RefCell::new(None),
            shown: RefCell::new(None),
            calls: RefCell::new(vec![]),
            posts: RefCell::new(vec![]),
            refuse: Cell::new(None),
            kill_after: Cell::new(None),
            may_calls: Cell::new(0),
            kill_after_events: Cell::new(None),
            kill_on_read: Cell::new(None),
            bound_pid: TARGET_PID,
            app_focus: Cell::new(app_focus),
            ax_focus_moves: true,
            focus_is_err: Cell::new(None),
            focus_jump_after_events: Cell::new(None),
            focus_jump_on_read: Cell::new(None),
            act_events: RefCell::new(vec![]),
            target: RefCell::new(Ok(t)),
            secure_focus: false,
            window: None,
            at_point: Some(TARGET_PID),
            system_ui: None,
            press: 0,
            show_menu: 0,
            menu: Cell::new(None),
            raise: 0,
            set_value: 0,
            focus: 0,
            menu_path: 0,
            value: RefCell::new(Some(String::new())),
            set_value_applies: true,
            echo: Echo::Immediate,
            events: RefCell::new(vec![]),
            open: Ok(()),
            post_fails_after: None,
            changed: Cell::new(None),
            tree_from: RefCell::new(vec![]),
            tree_cost_ms: Cell::new(0),
            tree_told_ms: Cell::new(None),
            stuck: Cell::new(false),
            tree_looks: Cell::new(0),
            focus_lag: Cell::new(0),
            focus_pending: Cell::new(None),
            selection_after_focus: Cell::new(None),
            frontmost: Cell::new(Some(TARGET_PID)),
            activate_code: Cell::new(0),
            click_focus: Cell::new(None),
            click_focus_lag: Cell::new(0),
            clock_ms: Cell::new(0),
            focus_is_cost_ms: Cell::new(0),
            focus_is_calls: Cell::new(0),
            kill_on_activate: Cell::new(None),
            kill_on_element_at: Cell::new(None),
            kill_on_focus_is_call: Cell::new(None),
            receiver: Cell::new(KeyReceiver::Target),
            focused_value: RefCell::new(None),
            focused_selection: Cell::new(None),
            hit_within: Cell::new(Some(true)),
            hit_script: RefCell::new(vec![]),
            file_panel: Cell::new(false),
            kill_on_panel_look: Cell::new(false),
            post_fail_first: Cell::new(false),
            focused_takes_text: Cell::new(false),
            focused_takes_text_asked: Cell::new(0),
            delayed_events: RefCell::new(vec![]),
            hid_posts: RefCell::new(vec![]),
            spotlight_delay_ms: Cell::new(None),
            cmd_space_at: Cell::new(None),
            spotlight_lost_after_text: Cell::new(false),
            text_typed: Cell::new(false),
            spotlight_up_already: Cell::new(false),
            spotlight_lost_after_chunks: Cell::new(None),
            chunks_typed: Cell::new(0),
            spotlight_lost_on_drain: Cell::new(false),
            spotlight_lost_on_frontmost: Cell::new(false),
            spotlight_gone: Cell::new(false),
            select_all: Cell::new(false),
            chosen: Cell::new(None),
            select_code: Cell::new(0),
            select_applies: Cell::new(true),
            act_selects: Cell::new(None),
            focus_selects: Cell::new(None),
            focus_shows: RefCell::new(None),
            select_shows: RefCell::new(None),
            memory: KeyQuiet::default(),
            spotlight_up_cost_ms: Cell::new(0),
            spotlight_up_calls: Cell::new(0),
            kill_on_spotlight_up_call: Cell::new(None),
            hid_fail_first: Cell::new(false),
            hid_fail_at: Cell::new(None),
            hid_attempts: Cell::new(0),
            frontmost_after_return: Cell::new(None),
            return_at: Cell::new(None),
            events_on_cmd_space: RefCell::new(vec![]),
            events_after_return: RefCell::new(vec![]),
        }
    }
    /// Is Spotlight's search UI the key window right now (the fake's own state, not an `ActOs` call).
    fn spotlight_is_up(&self) -> bool {
        if self.spotlight_gone.get() {
            return false;
        }
        if self
            .spotlight_lost_after_chunks
            .get()
            .is_some_and(|n| self.chunks_typed.get() >= n)
        {
            return false;
        }
        if self.spotlight_lost_after_text.get() && self.text_typed.get() {
            return false;
        }
        if self.spotlight_up_already.get() {
            return true;
        }
        let (Some(delay), Some(at)) = (self.spotlight_delay_ms.get(), self.cmd_space_at.get())
        else {
            return false;
        };
        self.clock_ms.get() >= at + delay
    }
    /// An event the observer reports `at_ms` of fake time after the start of the run.
    fn event_at(&self, at_ms: u64, e: DeskEvent) {
        self.delayed_events.borrow_mut().push((at_ms, e));
    }
    /// Total fake milliseconds the actuator slept.
    fn slept_ms(&self) -> u64 {
        self.calls()
            .iter()
            .map(|c| if let Call::Sleep(ms) = c { *ms } else { 0 })
            .sum()
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.borrow().clone()
    }
    fn act_calls(&self) -> Vec<Call> {
        self.calls().into_iter().filter(Call::is_act).collect()
    }
    fn posted(&self) -> Vec<SyntheticEvent> {
        self.posts.borrow().iter().map(|(_, e)| e.clone()).collect()
    }
    fn typed_downs(&self) -> Vec<String> {
        self.posted()
            .into_iter()
            .filter_map(|e| match e.kind {
                RawEvent::Unicode { text, down: true } => Some(text),
                _ => None,
            })
            .collect()
    }
    /// What an act call makes the desktop emit: the events become visible to `drain_events` only now.
    fn release_act_events(&self) {
        let released = std::mem::take(&mut *self.act_events.borrow_mut());
        self.events.borrow_mut().extend(released);
    }
}

impl ActOs for FakeOs {
    fn own_pid(&self) -> i32 {
        OWN_PID
    }
    fn bound_pid(&self) -> i32 {
        self.bound_pid
    }
    fn focus_is(&self, n: NodeId) -> Result<bool, ReadErr> {
        self.calls.borrow_mut().push(Call::FocusIs(n));
        self.focus_is_calls.set(self.focus_is_calls.get() + 1);
        self.clock_ms
            .set(self.clock_ms.get() + self.focus_is_cost_ms.get());
        if let Some((k, r)) = self.kill_on_focus_is_call.get() {
            if self.focus_is_calls.get() >= k {
                self.refuse.set(Some(r));
            }
        }
        if let Some(e) = self.focus_is_err.get() {
            return Err(e);
        }
        if let Some(left) = self.focus_pending.get() {
            if left == 0 {
                self.focus_pending.set(None);
                self.app_focus.set(AppFocus::Target);
            } else {
                self.focus_pending.set(Some(left - 1));
            }
        }
        Ok(self.app_focus.get() == AppFocus::Target)
    }
    fn may_continue(&self) -> Result<(), RefuseReason> {
        self.calls.borrow_mut().push(Call::MayContinue);
        self.may_calls.set(self.may_calls.get() + 1);
        if let Some(r) = self.refuse.get() {
            return Err(r);
        }
        if self
            .kill_after_events
            .get()
            .is_some_and(|k| self.posts.borrow().len() >= k)
        {
            return Err(RefuseReason::UserActive);
        }
        match self.kill_after.get() {
            Some(n) if self.may_calls.get() > n => Err(RefuseReason::UserActive),
            _ => Ok(()),
        }
    }
    fn read_target(&self, n: NodeId) -> Result<LiveTarget, ReadErr> {
        self.calls.borrow_mut().push(Call::ReadTarget(n));
        let t = self.target.borrow().clone();
        if let Some(r) = self.kill_on_read.get() {
            self.refuse.set(Some(r));
        }
        t
    }
    fn secure_focus(&self, pid: i32) -> bool {
        self.calls.borrow_mut().push(Call::SecureFocus(pid));
        self.secure_focus || self.app_focus.get() == AppFocus::Secure
    }
    fn window_frame(&self, pid: i32) -> Option<Rect> {
        self.calls.borrow_mut().push(Call::WindowFrame(pid));
        self.window
    }
    fn element_pid_at(&self, _x: f64, _y: f64) -> Option<i32> {
        self.calls.borrow_mut().push(Call::ElementAt);
        if let Some(r) = self.kill_on_element_at.get() {
            self.refuse.set(Some(r));
        }
        self.at_point
    }
    fn system_ui_at(&self, _x: f64, _y: f64) -> Option<SystemUi> {
        self.system_ui.clone()
    }
    fn ax_press(&self, n: NodeId) -> i32 {
        self.calls.borrow_mut().push(Call::Press(n));
        self.release_act_events();
        self.press
    }
    fn ax_show_menu(&self, n: NodeId) -> i32 {
        self.calls.borrow_mut().push(Call::ShowMenu(n));
        self.release_act_events();
        self.show_menu
    }
    fn menu_open(&self, n: Option<NodeId>) -> bool {
        self.menu.get().is_some_and(|(m, _)| m == n)
    }
    fn ax_cancel_menu(&self, _n: Option<NodeId>) -> i32 {
        self.menu.set(self.menu.get().filter(|(_, closes)| !closes));
        0
    }
    fn ax_raise(&self, pid: i32, n: Option<NodeId>) -> i32 {
        self.calls.borrow_mut().push(Call::Raise(pid, n));
        self.release_act_events();
        self.raise
    }
    fn ax_set_value(&self, n: NodeId, text: &str) -> i32 {
        self.calls
            .borrow_mut()
            .push(Call::SetValue(n, text.to_string()));
        self.release_act_events();
        if self.set_value == 0 && self.set_value_applies {
            *self.value.borrow_mut() = Some(text.to_string());
        }
        self.set_value
    }
    fn ax_focus(&self, n: NodeId) -> i32 {
        self.calls.borrow_mut().push(Call::Focus(n));
        // A success code does not promise the app moved its focus (`ax_focus_moves`).
        if self.focus == 0 && self.ax_focus_moves {
            if let Some((at, len)) = self.focus_selects.take() {
                self.chosen.set(Some((0, at, len)));
            }
            if let Some(v) = self.focus_shows.take() {
                *self.value.borrow_mut() = Some(v);
            }
            if self.focus_lag.get() == 0 {
                self.app_focus.set(AppFocus::Target);
            } else {
                self.focus_pending.set(Some(self.focus_lag.get()));
            }
        }
        self.focus
    }
    fn ax_menu_path(&self, pid: i32, items: &[String]) -> i32 {
        self.calls
            .borrow_mut()
            .push(Call::MenuPath(pid, items.to_vec()));
        self.release_act_events();
        self.menu_path
    }
    fn field_parts(&self, _n: NodeId) -> Vec<FieldPart> {
        (self.date.borrow().as_ref()).map_or_else(Vec::new, |d| d.fields())
    }
    fn part_focus(&self, part: usize) -> i32 {
        (self.date.borrow_mut().as_mut()).map_or(-25205, |d| d.focus_part(part))
    }
    fn part_focused(&self, part: usize) -> bool {
        (self.date.borrow().as_ref()).is_some_and(|d| d.names_part && d.focus == Some(part))
    }
    fn field_focused(&self) -> bool {
        (self.date.borrow().as_ref()).is_some_and(|d| !d.names_part && d.focus.is_some())
    }
    fn part_set(&self, part: usize, value: &str) -> i32 {
        (self.date.borrow_mut().as_mut()).map_or(-25205, |d| d.set(part, value))
    }
    fn part_reads(&self, part: usize) -> Vec<String> {
        (self.date.borrow().as_ref()).map_or_else(Vec::new, |d| d.reads(part))
    }
    fn field_reads(&self) -> Vec<String> {
        let date = self.date.borrow();
        date.iter().filter_map(|d| d.whole.clone()).collect()
    }
    fn date_order(&self) -> [Unit; 3] {
        let date = self.date.borrow();
        date.as_ref()
            .map_or([Unit::Month, Unit::Day, Unit::Year], |d| d.region)
    }
    fn tell_shown(&self, shows: &str) {
        *self.shown.borrow_mut() = Some(shows.to_string());
    }
    fn read_value(&self, n: NodeId) -> Option<String> {
        self.calls.borrow_mut().push(Call::ReadValue(n));
        if let Some(to) = self.focus_jump_on_read.take() {
            self.app_focus.set(to);
        }
        self.value.borrow().clone()
    }
    fn post(&self, pid: i32, e: &SyntheticEvent) -> Result<(), PostErr> {
        self.calls.borrow_mut().push(Call::Post(pid));
        if self.post_fail_first.take() {
            return Err(PostErr);
        }
        if self
            .post_fails_after
            .is_some_and(|k| self.posts.borrow().len() >= k)
        {
            return Err(PostErr);
        }
        self.posts.borrow_mut().push((pid, e.clone()));
        if let Some(date) = self.date.borrow_mut().as_mut() {
            date.take(&e.kind);
            return Ok(());
        }
        if let Some((late, at, len)) = self.act_selects.take() {
            self.chosen.set(Some((self.clock_ms.get() + late, at, len)));
        }
        if matches!(e.kind, RawEvent::Key { code: 53, .. }) {
            self.menu.set(None);
        }
        self.release_act_events();
        if let (
            RawEvent::Mouse {
                kind: MouseKind::Up,
                ..
            },
            Some(to),
        ) = (&e.kind, self.click_focus.get())
        {
            if to == AppFocus::Target && self.click_focus_lag.get() > 0 {
                self.focus_pending.set(Some(self.click_focus_lag.get()));
            } else {
                self.app_focus.set(to);
            }
        }
        if let Some((k, to)) = self.focus_jump_after_events.get() {
            if self.posts.borrow().len() >= k {
                self.app_focus.set(to);
            }
        }
        // A real field: Cmd+A (key 0 with the cmd flag) selects everything, Delete (key 51) then
        // clears it. Typing after a select-all replaces the selection, so the flag clears too.
        if let RawEvent::Key {
            code,
            down: true,
            flags,
        } = &e.kind
        {
            if *code == 0 && flags & 0x0010_0000 != 0 {
                self.select_all.set(true);
            } else if *code == 51 && self.select_all.get() {
                let sink = if self.receiver.get() == KeyReceiver::Focused {
                    &self.focused_value
                } else {
                    &self.value
                };
                if let Some(v) = sink.borrow_mut().as_mut() {
                    v.clear();
                }
                self.select_all.set(false);
            } else if *code == 124 && flags & SHIFT == 0 && self.act_selects.get().is_none() {
                // Right without shift: the caret goes behind what was selected.
                if let Some((from, at, len)) = self.chosen.get() {
                    self.chosen.set(Some((from, at + len, 0)));
                }
            } else if *code == 51 {
                if let Some((from, at, len)) = self.chosen.get() {
                    splice(&self.value, at, len, "");
                    self.chosen.set(Some((from, at, 0)));
                }
            }
        }
        if let (RawEvent::Unicode { text, down: true }, Some((from, at, len))) =
            (&e.kind, self.chosen.get())
        {
            splice(&self.value, at, len, text);
            let next = at + text.encode_utf16().count();
            self.chosen.set(Some((from, next, 0)));
            return Ok(());
        }
        if let RawEvent::Unicode { text, down: true } = &e.kind {
            self.select_all.set(false);
            let shown = match self.echo {
                Echo::Garbled => format!("{text}#"),
                Echo::Never => String::new(),
                _ => text.clone(),
            };
            let sink = if self.receiver.get() == KeyReceiver::Focused {
                &self.focused_value
            } else {
                &self.value
            };
            if let Some(v) = sink.borrow_mut().as_mut() {
                v.push_str(&shown);
            }
        }
        Ok(())
    }
    fn open_app(&self, argv: &[String]) -> Result<(), i32> {
        self.calls.borrow_mut().push(Call::OpenApp(argv.to_vec()));
        self.release_act_events();
        self.open
    }
    fn drain_events(&self) -> Vec<DeskEvent> {
        self.calls.borrow_mut().push(Call::Drain);
        if self.spotlight_lost_on_drain.get() && self.text_typed.get() {
            self.spotlight_gone.set(true);
        }
        let now = self.clock_ms.get();
        let mut due = vec![];
        self.delayed_events.borrow_mut().retain(|(at, e)| {
            let ready = *at <= now;
            if ready {
                due.push(e.clone());
            }
            !ready
        });
        let mut out = std::mem::take(&mut *self.events.borrow_mut());
        out.extend(due);
        out
    }
    fn sleep_ms(&self, ms: u64) {
        self.calls.borrow_mut().push(Call::Sleep(ms));
        self.clock_ms.set(self.clock_ms.get() + ms);
    }
    fn ax_changed(&self) -> Option<bool> {
        if self.tree_from.borrow().is_empty() {
            return self.changed.get();
        }
        Some(matches!(self.ax_look(u64::MAX), TreeLook::Changed(_)))
    }
    fn ax_look(&self, within_ms: u64) -> TreeLook {
        if self.tree_from.borrow().is_empty() {
            return match self.changed.get() {
                Some(true) => TreeLook::Changed(0),
                Some(false) => TreeLook::Same,
                None => TreeLook::Unknown,
            };
        }
        self.tree_looks.set(self.tree_looks.get() + 1);
        let now = self.clock_ms.get();
        self.clock_ms
            .set(now + self.tree_cost_ms.get().min(within_ms));
        if self.tree_cost_ms.get() > within_ms {
            return TreeLook::Unknown;
        }
        let tree = self.tree_from.borrow();
        let at = tree.iter().rev().find(|(t, _)| *t <= now);
        at.and_then(|(_, d)| *d)
            .map_or(TreeLook::Same, TreeLook::Changed)
    }
    fn answers(&self) -> bool {
        !self.stuck.get()
    }
    fn tree_read_ms(&self) -> u64 {
        self.tree_told_ms.get().unwrap_or(self.tree_cost_ms.get())
    }
    fn has_selection(&self, n: NodeId) -> Option<bool> {
        self.calls.borrow_mut().push(Call::HasSelection(n));
        match self.chosen.get() {
            Some((from, _, len)) => Some(self.clock_ms.get() >= from && len > 0),
            None => self.selection_after_focus.get(),
        }
    }
    fn select_range(&self, n: NodeId, at: usize, len: usize) -> i32 {
        self.calls.borrow_mut().push(Call::SelectRange(n, at, len));
        if self.select_code.get() == 0 && self.select_applies.get() {
            self.chosen.set(Some((0, at, len)));
        }
        if let Some(v) = self.select_shows.take() {
            *self.value.borrow_mut() = Some(v);
        }
        self.select_code.get()
    }
    fn selected_range(&self, _n: NodeId) -> Option<(usize, usize)> {
        self.chosen.get().map(|(_, at, len)| (at, len))
    }
    fn focused_selection(&self) -> Option<TextSelection> {
        let (from, at, len) = self.chosen.get()?;
        if self.app_focus.get() != AppFocus::Target {
            return None;
        }
        let len = if self.clock_ms.get() >= from { len } else { 0 };
        let units: Vec<u16> = self.value.borrow().as_ref()?.encode_utf16().collect();
        let text = String::from_utf16_lossy(units.get(at..at + len)?);
        Some(TextSelection { at, len, text })
    }
    fn frontmost_pid(&self) -> Option<i32> {
        if self.spotlight_lost_on_frontmost.get() && self.text_typed.get() {
            self.spotlight_gone.set(true);
        }
        if let (Some((after, pid)), Some(at)) =
            (self.frontmost_after_return.get(), self.return_at.get())
        {
            if self.clock_ms.get() >= at + after {
                return Some(pid);
            }
        }
        self.frontmost.get()
    }
    fn spotlight_up(&self) -> bool {
        let n = self.spotlight_up_calls.get() + 1;
        self.spotlight_up_calls.set(n);
        let up = self.spotlight_is_up();
        if let Some((k, r)) = self.kill_on_spotlight_up_call.get() {
            if n >= k {
                self.refuse.set(Some(r));
            }
        }
        self.clock_ms
            .set(self.clock_ms.get() + self.spotlight_up_cost_ms.get());
        up
    }
    fn post_hid(&self, e: &SyntheticEvent) -> Result<(), PostErr> {
        self.calls.borrow_mut().push(Call::PostHid);
        if self.hid_fail_first.take() {
            return Err(PostErr);
        }
        let attempt = self.hid_attempts.get();
        self.hid_attempts.set(attempt + 1);
        if self.hid_fail_at.get() == Some(attempt) {
            return Err(PostErr);
        }
        self.hid_posts
            .borrow_mut()
            .push((e.clone(), self.spotlight_is_up()));
        match &e.kind {
            RawEvent::Key {
                code: 49,
                down: true,
                flags,
            } if flags & 0x0010_0000 != 0 => {
                self.cmd_space_at.set(Some(self.clock_ms.get()));
                let own = std::mem::take(&mut *self.events_on_cmd_space.borrow_mut());
                self.events.borrow_mut().extend(own);
            }
            RawEvent::Unicode { down: true, .. } => {
                self.text_typed.set(true);
                self.chunks_typed.set(self.chunks_typed.get() + 1);
            }
            RawEvent::Key {
                code: 36,
                down: true,
                ..
            } => {
                let now = self.clock_ms.get();
                self.return_at.set(Some(now));
                for (after, ev) in std::mem::take(&mut *self.events_after_return.borrow_mut()) {
                    self.delayed_events.borrow_mut().push((now + after, ev));
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn keep_pointer(&self) {
        self.calls.borrow_mut().push(Call::KeepPointer);
    }
    fn activate(&self, pid: i32) -> i32 {
        self.calls.borrow_mut().push(Call::Activate(pid));
        if let Some(r) = self.kill_on_activate.get() {
            self.refuse.set(Some(r));
        }
        if self.activate_code.get() == 0 {
            self.frontmost.set(Some(pid));
        }
        self.activate_code.get()
    }
    fn now_ms(&self) -> u64 {
        self.clock_ms.get()
    }
    fn key_receiver(&self, _n: NodeId) -> KeyReceiver {
        self.receiver.get()
    }
    fn focused_has_selection(&self) -> Option<bool> {
        self.focused_selection.get()
    }
    fn read_focused_value(&self) -> Option<String> {
        if self.receiver.get() == KeyReceiver::Target && self.app_focus.get() == AppFocus::Target {
            return self.value.borrow().clone();
        }
        self.focused_value.borrow().clone()
    }
    fn hit_within(&self, _x: f64, _y: f64, _n: NodeId) -> Option<bool> {
        let mut script = self.hit_script.borrow_mut();
        if script.is_empty() {
            self.hit_within.get()
        } else {
            script.remove(0)
        }
    }
    fn in_file_panel(&self, _pid: i32) -> bool {
        if self.kill_on_panel_look.get() {
            self.refuse.set(Some(RefuseReason::UserActive));
        }
        self.file_panel.get()
    }
    fn focused_takes_text(&self) -> bool {
        self.focused_takes_text_asked
            .set(self.focused_takes_text_asked.get() + 1);
        self.focused_takes_text.get()
    }
}

/// Puts `text` where `len` UTF-16 units from `at` on were.
fn splice(value: &RefCell<Option<String>>, at: usize, len: usize, text: &str) {
    if let Some(v) = value.borrow_mut().as_mut() {
        let mut units: Vec<u16> = v.encode_utf16().collect();
        units.splice(at..at + len, text.encode_utf16());
        *v = String::from_utf16(&units).unwrap();
    }
}

fn button_os() -> FakeOs {
    FakeOs::new(live(facts("AXButton", &["press", "menu"])))
}

fn field_os() -> FakeOs {
    FakeOs::new(live(text_field()))
}

#[test]
fn a_press_without_ax_press_is_not_delivered_and_makes_no_os_act_call() {
    let os = FakeOs::new(live(facts("AXButton", &["menu"])));
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::ActionUnsupported));
    assert_eq!(
        os.act_calls(),
        vec![],
        "no OS act call, in particular no click fallback"
    );
    assert!(os.posted().is_empty());
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::NotDelivered, true)
    );
}

#[test]
fn a_successful_press_is_verified_by_an_event_and_unverified_without_one() {
    // The evidence is released from inside the press; an event queued before the act is no evidence.
    let os = button_os();
    os.act_events.borrow_mut().push(e_layout(TARGET_PID, 5));
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        }
    );
    assert_eq!(os.act_calls(), vec![Call::Press(NodeId(3))]);

    let os = button_os();
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::NoEvidence
        }
    );
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::DeliveredUnverified, false)
    );

    // An event from some other app is not evidence.
    let os = button_os();
    os.act_events.borrow_mut().push(e_layout(TARGET_PID + 5, 5));
    assert_eq!(
        actuate(&os, &ra(Action::Press, Some(3)), None).verify,
        VerifyOutcome::NoEvidence
    );
}

#[test]
fn ax_error_codes_from_the_act_map_through_delivery_from_ax_error() {
    for (code, want) in [
        (-25204, Delivery::SentUncertain),
        (-25206, Delivery::NotPerformed(AxErr::ActionUnsupported)),
        (-25202, Delivery::NotPerformed(AxErr::InvalidUIElement)),
        (-25211, Delivery::NotPerformed(AxErr::ApiDisabled)),
        (-25200, Delivery::SentUncertain),
    ] {
        let mut os = button_os();
        os.press = code;
        assert_eq!(
            actuate(&os, &ra(Action::Press, Some(3)), None).delivery,
            want,
            "code {code}"
        );
        let mut os = button_os();
        os.show_menu = code;
        assert_eq!(
            actuate(&os, &ra(Action::ShowMenu, Some(3)), None).delivery,
            want,
            "show_menu code {code}"
        );
    }
}

#[test]
fn a_failed_act_has_no_evidence_even_if_an_event_slipped_in() {
    let mut os = button_os();
    os.press = -25206;
    os.events.borrow_mut().push(e_layout(TARGET_PID, 1));
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::NotDelivered, true)
    );
}

#[test]
fn the_kill_switch_is_checked_first_and_stops_everything() {
    let os = button_os();
    os.refuse.set(Some(RefuseReason::UserActive));
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert_eq!(os.calls(), vec![Call::MayContinue], "nothing but the check");

    let os = button_os();
    os.refuse.set(Some(RefuseReason::StaleEpoch));
    assert_eq!(
        actuate(&os, &ra(Action::Key(combo("tab")), None), None).delivery,
        Delivery::Refused(RefuseReason::StaleEpoch)
    );
}

#[test]
fn the_check_always_precedes_the_first_act_call() {
    let os = button_os();
    actuate(&os, &ra(Action::Press, Some(3)), None);
    let calls = os.calls();
    let first_act = calls.iter().position(Call::is_act).unwrap();
    assert!(calls[..first_act].contains(&Call::MayContinue));
    assert_eq!(calls[0], Call::MayContinue);
}

#[test]
fn atlas_own_process_is_never_driven() {
    let os = button_os();
    let mut a = ra(Action::Press, Some(3));
    a.pid = OWN_PID;
    let r = actuate(&os, &a, None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::OwnProcess));
    assert!(os.act_calls().is_empty() && !os.calls().contains(&Call::ReadTarget(NodeId(3))));
}

#[test]
fn an_unreadable_target_is_not_performed() {
    for (err, want) in [
        (ReadErr::Gone, AxErr::InvalidUIElement),
        (ReadErr::Denied, AxErr::ApiDisabled),
        (ReadErr::Timeout, AxErr::InvalidUIElement),
        (ReadErr::Unsupported, AxErr::InvalidUIElement),
        (ReadErr::Other(-1), AxErr::InvalidUIElement),
    ] {
        let os = button_os();
        *os.target.borrow_mut() = Err(err);
        let r = actuate(&os, &ra(Action::Press, Some(3)), None);
        assert_eq!(r.delivery, Delivery::NotPerformed(want), "{err:?}");
        assert!(os.act_calls().is_empty(), "{err:?}");
    }
}

#[test]
fn a_recycled_duplicate_row_is_stale_and_nothing_is_acted_on() {
    // Recorded: the second "Invoice" row (index 1, y=130). Live: the element behind the node id is
    // now the first "Invoice" row.
    let rec = anchor(
        "AXRow",
        "Invoice",
        1,
        2,
        Some(frame(0.0, 130.0, 800.0, 30.0)),
    );
    let mut t = live(facts("AXRow", &["press"]));
    t.anchor = anchor(
        "AXRow",
        "Invoice",
        0,
        1,
        Some(frame(0.0, 100.0, 800.0, 30.0)),
    );
    let os = FakeOs::new(t);
    let r = actuate(&os, &ra(Action::Press, Some(3)), Some(&rec));
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::StaleRef));
    assert!(os.act_calls().is_empty());
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::NotDelivered, true)
    );

    // The same row where it was: proceeds.
    let mut t = live(facts("AXRow", &["press"]));
    t.anchor = anchor(
        "AXRow",
        "Invoice",
        1,
        1,
        Some(frame(0.0, 131.0, 800.0, 30.0)),
    );
    let os = FakeOs::new(t);
    assert_eq!(
        actuate(&os, &ra(Action::Press, Some(3)), Some(&rec)).delivery,
        Delivery::Sent
    );
}

#[test]
fn set_value_is_verified_by_reading_it_back() {
    let os = field_os();
    let r = actuate(&os, &ra(Action::SetValue("héllo 🙂".into()), Some(2)), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        }
    );
    assert_eq!(
        os.act_calls(),
        vec![Call::SetValue(NodeId(2), "héllo 🙂".into())]
    );
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::DeliveredVerified, false)
    );
}

#[test]
fn a_set_value_the_app_silently_ignores_is_unverified() {
    let mut os = field_os();
    os.set_value_applies = false;
    let r = actuate(&os, &ra(Action::SetValue("new".into()), Some(2)), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::NoEvidence
        }
    );

    // A value that cannot be read back at all is no evidence either.
    let mut os = field_os();
    os.set_value_applies = false;
    *os.value.borrow_mut() = None;
    assert_eq!(
        actuate(&os, &ra(Action::SetValue("new".into()), Some(2)), None).verify,
        VerifyOutcome::NoEvidence
    );
}

#[test]
fn set_value_on_a_secure_field_is_refused_without_an_act() {
    let os = FakeOs::new(live(TargetFacts {
        role: "AXSecureTextField".into(),
        settable: true,
        ..Default::default()
    }));
    let r = actuate(&os, &ra(Action::SetValue("hunter2".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(os.act_calls().is_empty());
}

#[test]
fn echo_typing_posts_tagged_unicode_events_and_is_verified_by_the_echo() {
    let os = field_os();
    let r = actuate(
        &os,
        &ra(Action::TypeText("hello é 🙂".into()), Some(2)),
        None,
    );
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        }
    );
    assert_eq!(os.typed_downs(), vec!["hello é 🙂".to_string()]);
    let kinds: Vec<RawEvent> = os.posted().into_iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![
            RawEvent::Unicode {
                text: "hello é 🙂".into(),
                down: true
            },
            RawEvent::Unicode {
                text: "hello é 🙂".into(),
                down: false
            },
        ]
    );
    assert!(
        os.posts.borrow().iter().all(|(pid, _)| *pid == TARGET_PID),
        "events go to the target pid only"
    );
    assert_eq!(os.value.borrow().as_deref(), Some("hello é 🙂"));
    assert!(
        !os.calls().iter().any(|c| matches!(c, Call::Focus(_))),
        "already focused: no focus call"
    );
}

#[test]
fn echo_typing_focuses_an_unfocused_field_before_the_first_event() {
    let mut f = text_field();
    f.focused = false;
    let os = FakeOs::new(live(f));
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent);
    let calls = os.calls();
    let focus = calls
        .iter()
        .position(|c| *c == Call::Focus(NodeId(2)))
        .expect("focused");
    let post = calls
        .iter()
        .position(|c| matches!(c, Call::Post(_)))
        .expect("posted");
    assert!(focus < post);
}

#[test]
fn a_failed_focus_means_nothing_was_typed() {
    let mut f = text_field();
    f.focused = false;
    let mut os = FakeOs::new(live(f));
    os.focus = -25205;
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert!(os.posted().is_empty());
    let mut f = text_field();
    f.focused = false;
    let mut os = FakeOs::new(live(f));
    os.focus = -25200; // an unknown code must not be treated as "maybe typed"
    assert_eq!(
        actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None).delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert!(os.posted().is_empty());
}

#[test]
fn long_text_is_typed_in_echo_paced_chunks() {
    let os = field_os();
    let r = actuate(&os, &ra(Action::TypeText(LONG45.into()), Some(2)), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        }
    );
    assert_eq!(
        os.typed_downs(),
        vec!["a".repeat(20), "b".repeat(20), "ccccc".to_string()]
    );
    assert_eq!(os.value.borrow().as_deref(), Some(LONG45));
}

#[test]
fn every_unicode_event_fits_the_cgevent_limit_and_nothing_is_lost() {
    // 20 emoji = one 20-char chunk of 40 UTF-16 units.
    let text = "🙂".repeat(20);
    let os = field_os();
    let r = actuate(&os, &ra(Action::TypeText(text.clone()), Some(2)), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        }
    );
    let downs = os.typed_downs();
    assert!(downs.len() >= 2, "{downs:?}");
    assert!(
        downs.iter().all(|t| utf16_len(t) <= MAX_UNICODE_UNITS),
        "{downs:?}"
    );
    assert_eq!(downs.concat(), text);
    let ups = os
        .posted()
        .into_iter()
        .filter(|e| matches!(e.kind, RawEvent::Unicode { down: false, .. }))
        .count();
    assert_eq!(ups, downs.len(), "every key down has its key up");
}

#[test]
fn typing_stops_when_the_echo_does_not_come() {
    let mut os = field_os();
    os.echo = Echo::Never;
    let r = actuate(&os, &ra(Action::TypeText(LONG45.into()), Some(2)), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::SentUncertain,
            verify: VerifyOutcome::NoEvidence
        }
    );
    assert_eq!(os.typed_downs().len(), 1, "only the first chunk was sent");
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::DeliveredUnverified, false)
    );
}

#[test]
fn typing_into_an_unreadable_field_is_sent_but_unverified() {
    let os = field_os();
    *os.value.borrow_mut() = None;
    let r = actuate(&os, &ra(Action::TypeText(LONG45.into()), Some(2)), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::NoEvidence
        }
    );
    assert_eq!(os.typed_downs().len(), 3);
}

fn key_downs(os: &FakeOs) -> Vec<(u16, u64)> {
    os.posted()
        .into_iter()
        .filter_map(|e| match e.kind {
            RawEvent::Key {
                code,
                down: true,
                flags,
            } => Some((code, flags)),
            _ => None,
        })
        .collect()
}

#[test]
fn replace_text_via_actuate_selects_all_deletes_then_types() {
    let os = field_os();
    *os.value.borrow_mut() = Some("old draft".to_string());
    let r = actuate(&os, &ra(Action::ReplaceText("fresh".into()), Some(2)), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        }
    );
    // Cmd+A (key 0, cmd flag), Delete (key 51, no flags), then the new text.
    assert_eq!(
        key_downs(&os),
        vec![(0, 0x0010_0000), (51, 0)],
        "{:?}",
        os.posted()
    );
    assert_eq!(os.typed_downs(), vec!["fresh".to_string()]);
    assert_eq!(
        *os.value.borrow(),
        Some("fresh".to_string()),
        "the old draft is replaced, not appended to"
    );
}

#[test]
fn replace_text_via_actuate_works_in_a_chromium_web_field_where_set_fails() {
    let mut f = text_field();
    f.in_web_area = true;
    f.app_kind = AppKind::Chromium;
    let os = FakeOs::new(live(f));
    *os.value.borrow_mut() = Some("old draft".to_string());
    let r = actuate(&os, &ra(Action::ReplaceText("fresh".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(os.typed_downs(), vec!["fresh".to_string()]);
    assert_eq!(*os.value.borrow(), Some("fresh".to_string()));
}

#[test]
fn replace_text_of_nothing_via_actuate_clears_the_field_and_types_nothing() {
    let os = field_os();
    *os.value.borrow_mut() = Some("old draft".to_string());
    let r = actuate(&os, &ra(Action::ReplaceText(String::new()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(key_downs(&os), vec![(0, 0x0010_0000), (51, 0)]);
    assert!(os.typed_downs().is_empty(), "no text after a clear");
    assert_eq!(
        *os.value.borrow(),
        Some(String::new()),
        "the field is empty"
    );
}

#[test]
fn replace_text_into_a_secure_target_via_actuate_posts_nothing() {
    let mut f = TargetFacts {
        role: "AXSecureTextField".into(),
        settable: true,
        focused: true,
        has_selection: Some(false),
        ..Default::default()
    };
    f.frame = Some(frame(10.0, 10.0, 100.0, 20.0));
    let os = FakeOs::new(live(f));
    let r = actuate(
        &os,
        &ra(Action::ReplaceText("hunter2".into()), Some(2)),
        None,
    );
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(os.posted().is_empty(), "no select-all, no delete, no text");
}

#[test]
fn a_secure_focus_refuses_typing_into_a_field_that_does_not_look_secure() {
    let mut os = field_os();
    os.secure_focus = true;
    let r = actuate(&os, &ra(Action::TypeText("hunter2".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(os.posted().is_empty());
    assert!(os.act_calls().is_empty(), "not even a focus call");
}

#[test]
fn a_kill_in_the_middle_of_typing_stops_the_remaining_chunks() {
    // The actuator makes extra checks before the act, so a count of `may_continue` calls would not pin
    // the moment. The kill trips once the first chunk's down+up events were posted.
    let os = field_os();
    os.kill_after_events.set(Some(2));
    let r = actuate(&os, &ra(Action::TypeText(LONG45.into()), Some(2)), None);
    assert_eq!(
        r.delivery,
        Delivery::SentUncertain,
        "some text may have landed"
    );
    assert_eq!(os.typed_downs().len(), 1, "only the first chunk was sent");
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
}

#[test]
fn a_kill_before_typing_starts_sends_nothing() {
    let os = field_os();
    os.kill_after.set(Some(0));
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.posted().is_empty());
}

#[test]
fn a_refused_first_post_is_api_disabled_and_a_later_one_is_uncertain() {
    let mut os = field_os();
    os.post_fails_after = Some(0);
    assert_eq!(
        actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None).delivery,
        Delivery::NotPerformed(AxErr::ApiDisabled)
    );
    let mut os = field_os();
    os.post_fails_after = Some(2); // first chunk's down+up go through, the second chunk fails
    assert_eq!(
        actuate(&os, &ra(Action::TypeText(LONG45.into()), Some(2)), None).delivery,
        Delivery::SentUncertain
    );
}

#[test]
fn a_key_combo_posts_a_tagged_down_and_up_with_flags_to_the_target_pid() {
    let os = button_os();
    let k = KeyCombo {
        key: "l".into(),
        cmd: true,
        ..Default::default()
    };
    let r = actuate(&os, &ra(Action::Key(k), None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    let kinds: Vec<RawEvent> = os.posted().into_iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![
            RawEvent::Key {
                code: 37,
                down: true,
                flags: 0x10_0000
            },
            RawEvent::Key {
                code: 37,
                down: false,
                flags: 0x10_0000
            },
        ]
    );
    assert!(os.posts.borrow().iter().all(|(pid, _)| *pid == TARGET_PID));
    assert!(
        !os.calls().contains(&Call::ElementAt),
        "a key has no point to cover-check"
    );
}

#[test]
fn a_key_combo_is_refused_at_a_secure_focus_and_never_for_cover() {
    let mut os = button_os();
    os.secure_focus = true;
    let r = actuate(&os, &ra(Action::Key(combo("tab")), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(os.posted().is_empty());

    // A different app on top does not matter for keyboard events (they go to the pid).
    let mut os = button_os();
    os.at_point = Some(TARGET_PID + 9);
    assert_eq!(
        actuate(&os, &ra(Action::Key(combo("tab")), None), None).delivery,
        Delivery::Sent
    );
}

/// Font Book: the focus is a second "Hide Sidebar" button that the list of its parent's children leaves out
/// (`rec`: as the snapshot has it, at the end), so its live place is always missing.
fn unlisted_focus() -> (FakeOs, Anchor) {
    let at = Some(frame(146.0, 48.0, 36.0, 36.0));
    let rec = anchor("AXButton", "Hide Sidebar", 7, 2, at);
    let mut t = live(facts("AXButton", &["press"]));
    t.anchor = anchor("AXButton", "Hide Sidebar", LIVE_INDEX_MISSING, 1, at);
    let os = FakeOs::new(t);
    os.app_focus.set(AppFocus::Target);
    (os, rec)
}

#[test]
fn a_key_goes_to_a_focus_that_its_parent_does_not_list() {
    let (os, rec) = unlisted_focus();
    let r = actuate(
        &os,
        &ra(Action::Key(combo_of("cmd+2")), Some(3)),
        Some(&rec),
    );
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(key_downs(&os).len(), 1);
}

#[test]
fn a_key_is_still_stale_when_the_unlisted_focus_is_not_the_recorded_one() {
    let key = || ra(Action::Key(combo_of("cmd+2")), Some(3));
    let stale = Delivery::Refused(RefuseReason::StaleRef);
    type Change = fn(&mut FakeOs);
    let cases: [(&str, Change); 7] = [
        ("another name", |os| {
            let t = os.target.get_mut().as_mut().unwrap();
            t.anchor.identity.title = "Delete".into();
        }),
        ("another place on the screen", |os| {
            let t = os.target.get_mut().as_mut().unwrap();
            t.anchor.frame = Some(frame(500.0, 48.0, 36.0, 36.0));
        }),
        ("listed, at another place", |os| {
            os.target.get_mut().as_mut().unwrap().anchor.index_in_parent = 0;
        }),
        ("whether it is listed is not known", |os| {
            let t = os.target.get_mut().as_mut().unwrap();
            t.anchor.index_in_parent = LIVE_INDEX_UNKNOWN;
        }),
        ("where it is on the screen cannot be read", |os| {
            os.target.get_mut().as_mut().unwrap().anchor.frame = None;
        }),
        ("not the focus any more", |os| {
            os.app_focus.set(AppFocus::Other)
        }),
        ("the focus cannot be read", |os| {
            os.focus_is_err.set(Some(ReadErr::Timeout))
        }),
    ];
    for (name, change) in cases {
        let (mut os, rec) = unlisted_focus();
        change(&mut os);
        assert_eq!(actuate(&os, &key(), Some(&rec)).delivery, stale, "{name}");
        assert!(os.posted().is_empty(), "{name}");
    }
    // A password field never gets it, and nothing but a key is let through.
    let (mut os, rec) = unlisted_focus();
    os.secure_focus = true;
    assert_eq!(
        actuate(&os, &key(), Some(&rec)).delivery,
        Delivery::Refused(RefuseReason::SecureField)
    );
    assert!(os.posted().is_empty());
    for action in [
        Action::Press,
        Action::TypeText("hi".into()),
        Action::ReplaceText("hi".into()),
    ] {
        let (os, rec) = unlisted_focus();
        let r = actuate(&os, &ra(action.clone(), Some(3)), Some(&rec));
        assert_eq!(r.delivery, stale, "{action:?}");
        assert!(os.act_calls().is_empty(), "{action:?}");
    }
}

#[test]
fn an_unknown_key_posts_nothing() {
    let os = button_os();
    let r = actuate(&os, &ra(Action::Key(combo("nope")), None), None);
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::IllegalArgument));
    assert!(os.posted().is_empty());
}

// ---- Mac keys: pid-posted keys carry a real keyboard's flags

fn posted_keys(os: &FakeOs) -> Vec<(u16, bool, u64)> {
    os.posted()
        .into_iter()
        .filter_map(|e| match e.kind {
            RawEvent::Key { code, down, flags } => Some((code, down, flags)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_pid_posted_arrow_carries_the_fn_and_numeric_pad_flags_on_the_down_and_the_up() {
    for (spec, code, flags) in [
        ("right", 124u16, FN_KEY | NUMERIC_PAD),
        ("up", 126, FN_KEY | NUMERIC_PAD),
        ("cmd+right", 124, CMD | FN_KEY | NUMERIC_PAD),
        ("shift+left", 123, SHIFT | FN_KEY | NUMERIC_PAD),
        // Not a system combo (modifiers must match exactly): still a pid-posted key.
        ("ctrl+shift+up", 126, CTRL | SHIFT | FN_KEY | NUMERIC_PAD),
        ("home", 115, FN_KEY),
        ("pagedown", 121, FN_KEY),
        ("forwarddelete", 117, FN_KEY),
        ("f5", 96, FN_KEY),
        ("a", 0, 0),
        ("tab", 48, 0),
        ("cmd+t", 17, CMD),
    ] {
        let os = button_os();
        let r = actuate(&os, &ra(Action::Key(combo_of(spec)), None), None);
        assert_eq!(r.delivery, Delivery::Sent, "{spec}");
        assert_eq!(
            posted_keys(&os),
            vec![(code, true, flags), (code, false, flags)],
            "{spec}"
        );
        assert!(os.hid_posts.borrow().is_empty(), "{spec}: not a system key");
        assert!(os.posts.borrow().iter().all(|(pid, _)| *pid == TARGET_PID));
    }
}

// ---- Mac keys: system-wide shortcuts through the HID tap (`Mechanism::GlobalKey`)

const SYS_CMD: u16 = 55;
const SYS_SHIFT: u16 = 56;
const SYS_OPT: u16 = 58;
const SYS_CTRL: u16 = 59;

/// Every key event that went through the HID tap, in order: (code, down, flags).
fn hid_keys(os: &FakeOs) -> Vec<(u16, bool, u64)> {
    os.hid_posts
        .borrow()
        .iter()
        .filter_map(|(e, _)| match &e.kind {
            RawEvent::Key { code, down, flags } => Some((*code, *down, *flags)),
            _ => None,
        })
        .collect()
}

fn mod_count(k: &KeyCombo) -> usize {
    [k.cmd, k.shift, k.opt, k.ctrl]
        .into_iter()
        .filter(|m| *m)
        .count()
}

/// The driven app is behind another one and the element is not its focus: a pid-posted key would activate
/// the app and refuse, a system key must do neither.
fn behind_os() -> FakeOs {
    let os = button_os();
    os.frontmost.set(Some(TARGET_PID + 5));
    os.app_focus.set(AppFocus::Other);
    os
}

#[test]
fn cmd_tab_posts_cmd_down_tab_down_tab_up_cmd_up_through_the_hid_tap_and_nothing_to_a_pid() {
    let os = button_os();
    let r = actuate(&os, &ra(Action::Key(combo_of("cmd+tab")), None), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(
        hid_keys(&os),
        vec![
            (SYS_CMD, true, CMD),
            (48, true, CMD),
            (48, false, CMD),
            // The release of Cmd is what commits the switch: it must be posted, with no flag left.
            (SYS_CMD, false, 0),
        ]
    );
    assert!(os.posted().is_empty(), "pid-posted: {:?}", os.posted());
    assert!(
        os.hid_posts
            .borrow()
            .iter()
            .all(|(e, _)| e.tag == ATLAS_EVENT_TAG),
        "the input tap must ignore them (they are not the user)"
    );
}

/// (code, down, flags) of one posted key event.
type KeyEvent = (u16, bool, u64);

#[test]
fn system_combos_post_modifiers_in_cmd_shift_opt_ctrl_order_then_the_key_then_release_in_reverse() {
    let all = CMD | SHIFT | CTRL;
    let table: Vec<(&str, Vec<KeyEvent>)> = vec![
        (
            "cmd+shift+tab",
            vec![
                (SYS_CMD, true, CMD),
                (SYS_SHIFT, true, CMD | SHIFT),
                (48, true, CMD | SHIFT),
                (48, false, CMD | SHIFT),
                (SYS_SHIFT, false, CMD),
                (SYS_CMD, false, 0),
            ],
        ),
        (
            "ctrl+opt+space",
            vec![
                (SYS_OPT, true, OPT),
                (SYS_CTRL, true, OPT | CTRL),
                (49, true, OPT | CTRL),
                (49, false, OPT | CTRL),
                (SYS_CTRL, false, OPT),
                (SYS_OPT, false, 0),
            ],
        ),
        (
            "cmd+opt+esc",
            vec![
                (SYS_CMD, true, CMD),
                (SYS_OPT, true, CMD | OPT),
                (53, true, CMD | OPT),
                (53, false, CMD | OPT),
                (SYS_OPT, false, CMD),
                (SYS_CMD, false, 0),
            ],
        ),
        (
            // Written in a different order than the posting order: the order is the fixed one.
            "ctrl+shift+cmd+4",
            vec![
                (SYS_CMD, true, CMD),
                (SYS_SHIFT, true, CMD | SHIFT),
                (SYS_CTRL, true, all),
                (21, true, all),
                (21, false, all),
                (SYS_CTRL, false, CMD | SHIFT),
                (SYS_SHIFT, false, CMD),
                (SYS_CMD, false, 0),
            ],
        ),
        (
            "cmd+space",
            vec![
                (SYS_CMD, true, CMD),
                (49, true, CMD),
                (49, false, CMD),
                (SYS_CMD, false, 0),
            ],
        ),
        (
            "ctrl+1",
            vec![
                (SYS_CTRL, true, CTRL),
                (18, true, CTRL),
                (18, false, CTRL),
                (SYS_CTRL, false, 0),
            ],
        ),
        (
            // Arrows keep the fn + numeric-pad flags next to Ctrl: Mission Control / Spaces need them.
            "ctrl+left",
            vec![
                (SYS_CTRL, true, CTRL),
                (123, true, CTRL | FN_KEY | NUMERIC_PAD),
                (123, false, CTRL | FN_KEY | NUMERIC_PAD),
                (SYS_CTRL, false, 0),
            ],
        ),
        (
            "ctrl+up",
            vec![
                (SYS_CTRL, true, CTRL),
                (126, true, CTRL | FN_KEY | NUMERIC_PAD),
                (126, false, CTRL | FN_KEY | NUMERIC_PAD),
                (SYS_CTRL, false, 0),
            ],
        ),
        (
            "ctrl+f2",
            vec![
                (SYS_CTRL, true, CTRL),
                (120, true, CTRL | FN_KEY),
                (120, false, CTRL | FN_KEY),
                (SYS_CTRL, false, 0),
            ],
        ),
        // No modifier: just the key, with its own fn flag.
        ("f11", vec![(103, true, FN_KEY), (103, false, FN_KEY)]),
    ];
    for (spec, want) in table {
        let os = button_os();
        let r = actuate(&os, &ra(Action::Key(combo_of(spec)), None), None);
        assert_eq!(r.delivery, Delivery::Sent, "{spec}: {:?}", os.calls());
        assert_eq!(hid_keys(&os), want, "{spec}");
        assert!(os.posted().is_empty(), "{spec}: nothing goes to a pid");
    }
}

#[test]
fn every_system_combo_leaves_no_modifier_held_and_posts_only_through_the_hid_tap() {
    for spec in SYSTEM_COMBOS {
        let os = button_os();
        let r = actuate(&os, &ra(Action::Key(combo_of(spec)), None), None);
        assert_eq!(r.delivery, Delivery::Sent, "{spec}");
        assert!(os.posted().is_empty(), "{spec}");
        let keys = hid_keys(&os);
        for m in [SYS_CMD, SYS_SHIFT, SYS_OPT, SYS_CTRL] {
            let downs = keys.iter().filter(|k| k.0 == m && k.1).count();
            let ups = keys.iter().filter(|k| k.0 == m && !k.1).count();
            assert_eq!(downs, ups, "{spec}: modifier {m} down/up");
            assert!(downs <= 1, "{spec}: modifier {m} pressed twice");
        }
        let k = combo_of(spec);
        let mods = mod_count(&k);
        assert_eq!(keys.len(), 2 * (mods + 1), "{spec}: {keys:?}");
        if mods > 0 {
            // The last release leaves the flags empty, so the system sees every modifier let go.
            assert_eq!(keys.last().map(|k| k.2), Some(0), "{spec}: {keys:?}");
        }
        // The main key's flags are exactly `key_event_flags`.
        let main = key_code(&k.key).unwrap();
        for (code, _, flags) in keys.iter().filter(|e| e.0 == main) {
            assert_eq!(*flags, key_event_flags(&k), "{spec}: key {code}");
        }
    }
}

/// The app switcher combos: activating the target first would make the switch bounce back to it.
fn is_app_switcher(spec: &str) -> bool {
    matches!(
        spec.to_ascii_lowercase().as_str(),
        "cmd+tab" | "cmd+shift+tab"
    )
}

/// Index of the first `PostHid` call and of the first `Activate` call, if any.
fn first_hid_and_activate(os: &FakeOs) -> (Option<usize>, Option<usize>) {
    let calls = os.calls();
    (
        calls.iter().position(|c| *c == Call::PostHid),
        calls.iter().position(|c| matches!(c, Call::Activate(_))),
    )
}

#[test]
fn the_app_switcher_activates_no_app_and_checks_no_focus_even_with_a_target_element() {
    for spec in ["cmd+tab", "cmd+shift+tab", "cmd+Tab"] {
        let os = behind_os();
        let r = actuate(&os, &ra(Action::Key(combo_of(spec)), Some(3)), None);
        assert_eq!(r.delivery, Delivery::Sent, "{spec}: {:?}", os.calls());
        for c in os.calls() {
            assert!(
                !matches!(c, Call::Activate(_) | Call::FocusIs(_) | Call::Post(_)),
                "{spec}: {c:?} was called: {:?}",
                os.calls()
            );
        }
        assert!(hid_keys(&os).len() >= 4, "{spec}");
    }
}

#[test]
fn every_other_system_key_activates_the_target_before_the_first_hid_event_and_checks_no_focus() {
    for spec in SYSTEM_COMBOS {
        if is_app_switcher(spec) {
            continue;
        }
        let os = behind_os();
        let r = actuate(&os, &ra(Action::Key(combo_of(spec)), Some(3)), None);
        assert_eq!(r.delivery, Delivery::Sent, "{spec}: {:?}", os.calls());
        let (hid, act) = first_hid_and_activate(&os);
        let act = act.unwrap_or_else(|| panic!("{spec}: no activation: {:?}", os.calls()));
        assert!(act < hid.unwrap(), "{spec}: {:?}", os.calls());
        assert!(
            os.calls().contains(&Call::Activate(TARGET_PID)),
            "{spec}: {:?}",
            os.calls()
        );
        // Still no focus check (the key is aimed at the system), no pid-posted event.
        for c in os.calls() {
            assert!(
                !matches!(c, Call::FocusIs(_) | Call::Post(_)),
                "{spec}: {c:?}: {:?}",
                os.calls()
            );
        }
        assert_eq!(hid_keys(&os).len(), 2 * (mod_count(&combo_of(spec)) + 1));
    }
}

#[test]
fn a_system_key_is_not_aimed_at_atlas_when_atlas_is_in_front_the_target_app_comes_first() {
    // Atlas (OWN_PID) is frontmost; the action is for another app. A combo macOS does not claim
    // (ctrl+3 with "Switch to Desktop 3" off) would land in Atlas's own window: the target app is
    // activated before any HID event.
    for spec in ["ctrl+3", "ctrl+up", "f11"] {
        let os = button_os();
        os.frontmost.set(Some(OWN_PID));
        let r = actuate(&os, &ra(Action::Key(combo_of(spec)), None), None);
        assert_eq!(r.delivery, Delivery::Sent, "{spec}: {:?}", os.calls());
        let (hid, act) = first_hid_and_activate(&os);
        assert!(
            act.is_some_and(|a| a < hid.unwrap()),
            "{spec}: Activate must precede the first HID event: {:?}",
            os.calls()
        );
        assert!(os.calls().contains(&Call::Activate(TARGET_PID)), "{spec}");
    }
}

#[test]
fn a_system_key_does_not_activate_an_app_that_is_already_in_front() {
    // Same rule as `PostKey` (`activate unless frontmost == pid`).
    let os = button_os();
    let r = actuate(&os, &ra(Action::Key(combo_of("ctrl+up")), None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert!(
        !os.calls().iter().any(|c| matches!(c, Call::Activate(_))),
        "{:?}",
        os.calls()
    );
}

#[test]
fn a_system_key_refused_while_activating_posts_nothing() {
    // The kill switch lands inside the activation: nothing may go out afterwards.
    let os = behind_os();
    os.kill_on_activate.set(Some(RefuseReason::UserActive));
    let r = actuate(&os, &ra(Action::Key(combo_of("ctrl+up")), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.hid_posts.borrow().is_empty(), "{:?}", os.calls());
    // A kill-switch refusal before the activation stops the key before it too.
    let os = behind_os();
    os.kill_after.set(Some(0));
    let r = actuate(&os, &ra(Action::Key(combo_of("ctrl+up")), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.hid_posts.borrow().is_empty(), "{:?}", os.calls());
    assert!(
        !os.calls().iter().any(|c| matches!(c, Call::Activate(_))),
        "activated after the kill: {:?}",
        os.calls()
    );
}

#[test]
fn a_secure_focus_stops_a_system_key_before_any_activation() {
    let mut os = behind_os();
    os.secure_focus = true;
    let r = actuate(&os, &ra(Action::Key(combo_of("ctrl+left")), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(
        !os.calls().iter().any(|c| matches!(c, Call::Activate(_))),
        "{:?}",
        os.calls()
    );
    assert!(os.hid_posts.borrow().is_empty());
}

#[test]
fn a_pid_posted_key_is_still_the_contrast_for_a_system_key() {
    // The same key, not a system one, does activate and refuses an unfocused target.
    let os = behind_os();
    let r = actuate(&os, &ra(Action::Key(combo_of("cmd+t")), Some(3)), None);
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert!(os.calls().contains(&Call::Activate(TARGET_PID)));
    assert!(os.hid_posts.borrow().is_empty());
}

#[test]
fn a_system_key_is_not_covered_by_another_app_on_top_of_the_target() {
    let mut os = button_os();
    os.at_point = Some(TARGET_PID + 9);
    let r = actuate(&os, &ra(Action::Key(combo_of("ctrl+up")), None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert!(!os.calls().contains(&Call::ElementAt), "a key has no point");
}

#[test]
fn a_system_key_is_refused_at_a_secure_focus_and_posts_nothing() {
    for spec in ["cmd+tab", "ctrl+left", "f11"] {
        let mut os = button_os();
        os.secure_focus = true;
        let r = actuate(&os, &ra(Action::Key(combo_of(spec)), None), None);
        assert_eq!(
            r.delivery,
            Delivery::Refused(RefuseReason::SecureField),
            "{spec}"
        );
        assert!(os.hid_posts.borrow().is_empty(), "{spec}");
        assert!(os.posted().is_empty(), "{spec}");
    }
}

#[test]
fn a_system_key_posts_nothing_when_the_kill_switch_says_stop() {
    let os = button_os();
    os.refuse.set(Some(RefuseReason::UserActive));
    let r = actuate(&os, &ra(Action::Key(combo_of("cmd+tab")), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.hid_posts.borrow().is_empty());
}

#[test]
fn a_system_key_asks_the_kill_switch_once_more_right_before_the_first_event() {
    // A kill that lands between the earlier checks and the first event must stop the key.
    // The number of checks before the first event is whatever the run needs; the kill switch that says
    // stop at the very last of them (the one right before posting) must still stop the key.
    for (spec, make) in [
        ("cmd+tab", button_os as fn() -> FakeOs),
        ("ctrl+up", button_os),
        ("ctrl+up", behind_os),
    ] {
        let clean = make();
        actuate(&clean, &ra(Action::Key(combo_of(spec)), None), None);
        let calls = clean.calls();
        let first_hid = calls.iter().position(|c| *c == Call::PostHid).unwrap();
        let checks = calls[..first_hid]
            .iter()
            .filter(|c| **c == Call::MayContinue)
            .count() as u32;
        let os = make();
        os.kill_after.set(Some(checks - 1));
        let r = actuate(&os, &ra(Action::Key(combo_of(spec)), None), None);
        assert_eq!(
            r.delivery,
            Delivery::Refused(RefuseReason::UserActive),
            "{spec}: {:?}",
            os.calls()
        );
        assert!(os.hid_posts.borrow().is_empty(), "{spec}: {:?}", os.calls());
    }

    // Whatever came before (the activation of the other system keys), the check is the call right before
    // the first event.
    for (spec, os) in [
        ("cmd+tab", button_os()),
        ("ctrl+up", button_os()),
        ("ctrl+up", behind_os()),
    ] {
        actuate(&os, &ra(Action::Key(combo_of(spec)), None), None);
        let calls = os.calls();
        let first_hid = calls.iter().position(|c| *c == Call::PostHid).unwrap();
        assert_eq!(calls[first_hid - 1], Call::MayContinue, "{spec}: {calls:?}");
    }
}

#[test]
fn a_system_key_whose_first_event_is_refused_is_not_performed_and_posts_nothing() {
    for spec in ["cmd+tab", "f11"] {
        let os = button_os();
        os.hid_fail_first.set(true);
        let r = actuate(&os, &ra(Action::Key(combo_of(spec)), None), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::ApiDisabled),
            "{spec}"
        );
        assert!(os.hid_posts.borrow().is_empty(), "{spec}: {:?}", os.calls());
        assert!(os.posted().is_empty(), "{spec}");
    }
}

#[test]
fn a_system_key_with_a_later_event_refused_is_uncertain_and_still_releases_every_modifier() {
    // cmd+tab = 4 events [cmd down][tab down][tab up][cmd up]; refuse each later one in turn.
    for fail_at in 1..4 {
        let os = button_os();
        os.hid_fail_at.set(Some(fail_at));
        let r = actuate(&os, &ra(Action::Key(combo_of("cmd+tab")), None), None);
        assert_eq!(r.delivery, Delivery::SentUncertain, "fail_at {fail_at}");
        if fail_at < 3 {
            // Best effort: the Cmd release still goes out, with no flag left, so Cmd is never held.
            assert_eq!(
                hid_keys(&os).last(),
                Some(&(SYS_CMD, false, 0)),
                "fail_at {fail_at}: {:?}",
                hid_keys(&os)
            );
        }
    }
    // A bare key has no modifier to release; its refused up event is uncertain too.
    let os = button_os();
    os.hid_fail_at.set(Some(1));
    let r = actuate(&os, &ra(Action::Key(combo_of("f11")), None), None);
    assert_eq!(r.delivery, Delivery::SentUncertain);
}

#[test]
fn a_refused_event_in_any_system_combo_never_leaves_a_pressed_modifier_unreleased() {
    for spec in SYSTEM_COMBOS {
        let k = combo_of(spec);
        let mods = mod_count(&k);
        let total = 2 * (mods + 1);
        for fail_at in 1..total {
            let os = button_os();
            os.hid_fail_at.set(Some(fail_at));
            let r = actuate(&os, &ra(Action::Key(k.clone()), None), None);
            assert_eq!(
                r.delivery,
                Delivery::SentUncertain,
                "{spec} fail_at {fail_at}"
            );
            // A refused modifier release cannot be posted by definition; every other pressed one is let go.
            let refused_is_a_modifier_up = fail_at >= mods + 2;
            if refused_is_a_modifier_up {
                continue;
            }
            let keys = hid_keys(&os);
            for m in [SYS_CMD, SYS_SHIFT, SYS_OPT, SYS_CTRL] {
                if keys.iter().any(|e| e.0 == m && e.1) {
                    assert!(
                        keys.iter().any(|e| e.0 == m && !e.1),
                        "{spec} fail_at {fail_at}: modifier {m} left down: {keys:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_system_key_is_verified_by_another_apps_activation_and_unverified_without_evidence() {
    // cmd+tab: another app comes to the front, a while after the keys went out.
    let os = button_os();
    os.event_at(200, e_activated(TARGET_PID + 1, 200));
    let r = actuate(&os, &ra(Action::Key(combo_of("cmd+tab")), None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(r.verify, VerifyOutcome::Verified, "{} ms", os.slept_ms());

    let os = button_os();
    let r = actuate(&os, &ra(Action::Key(combo_of("cmd+tab")), None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);

    // Not-performed or refused keys are never "verified".
    let mut os = button_os();
    os.secure_focus = true;
    let r = actuate(&os, &ra(Action::Key(combo_of("cmd+tab")), None), None);
    assert_ne!(r.verify, VerifyOutcome::Verified);
}

#[test]
fn an_unknown_key_with_system_modifiers_posts_nothing_anywhere() {
    for spec in ["cmd+nope", "ctrl+f13", "cmd+ctrl+shift+f0"] {
        let os = button_os();
        let r = actuate(&os, &ra(Action::Key(combo_of(spec)), None), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::IllegalArgument),
            "{spec}"
        );
        assert!(os.posted().is_empty(), "{spec}");
        assert!(os.hid_posts.borrow().is_empty(), "{spec}");
    }
}

// ---------------------------------------------------------------------------
// Scroll direction and size. `Action::Scroll { dy }` is in PAGES with down positive
// (the resolver and the planner port build it so); the CG wheel delta is in LINES with positive =
// content moves down (the view scrolls UP). So the delta posted is `-dy * LINES_PER_PAGE`, clamped to
// `MAX_WHEEL_LINES` in magnitude, of the `HidScroll`.
// With the sign wrong, "scroll down" on a page at the top does nothing (+1 line is up).
// ---------------------------------------------------------------------------

fn scroll_delta(os: &FakeOs) -> i32 {
    os.posted()
        .into_iter()
        .find_map(|e| match e.kind {
            RawEvent::HidScroll { dy, .. } => Some(dy),
            _ => None,
        })
        .expect("a wheel event was posted")
}

#[test]
#[allow(clippy::assertions_on_constants)] // pins the chosen constants on purpose
fn the_scroll_constants_are_sane() {
    // 10 lines per page (a page is about a screenful, a line about 40 px wheel notch); the cap is
    // several pages so "scroll down 3" is not cut, and finite so a huge dy cannot spin a page forever.
    assert!(
        LINES_PER_PAGE >= 5 && LINES_PER_PAGE <= 30,
        "{LINES_PER_PAGE}"
    );
    assert!(
        MAX_WHEEL_LINES >= 5 * LINES_PER_PAGE && MAX_WHEEL_LINES <= 1000,
        "{MAX_WHEEL_LINES}"
    );
}

#[test]
fn scrolling_down_posts_a_negative_wheel_delta_of_a_page_and_up_a_positive_one() {
    for (dy, want) in [
        (1, -LINES_PER_PAGE),
        (-2, 2 * LINES_PER_PAGE),
        (2, -2 * LINES_PER_PAGE),
        (-1, LINES_PER_PAGE),
    ] {
        let os = scroll_area_os();
        let r = actuate(&os, &ra(Action::Scroll { dy }, Some(4)), None);
        assert_eq!(r.delivery, Delivery::Sent, "dy {dy}");
        assert!(tags(&os).contains(&"hidscroll"), "{:?}", tags(&os));
        assert_eq!(scroll_delta(&os), want, "dy {dy}");
    }
}

#[test]
fn a_huge_scroll_is_clamped_in_both_directions_and_never_overflows() {
    for (dy, want) in [
        (1000, -MAX_WHEEL_LINES),
        (i32::MAX, -MAX_WHEEL_LINES),
        (-1000, MAX_WHEEL_LINES),
        // `-i32::MIN` and `i32::MAX * LINES_PER_PAGE` overflow i32 unless the clamp comes first.
        (i32::MIN, MAX_WHEEL_LINES),
        (i32::MIN + 1, MAX_WHEEL_LINES),
    ] {
        let os = scroll_area_os();
        let r = actuate(&os, &ra(Action::Scroll { dy }, Some(4)), None);
        assert_eq!(r.delivery, Delivery::Sent, "dy {dy}");
        assert_eq!(scroll_delta(&os), want, "dy {dy}");
    }
}

#[test]
fn scroll_is_refused_when_another_app_covers_the_point_or_there_is_no_point() {
    let mut f = facts("AXScrollArea", &[]);
    f.frame = Some(frame(100.0, 200.0, 400.0, 200.0));

    // The element at the point belongs to another process: Covered, nothing posted.
    let mut os = FakeOs::new(live(f.clone()));
    os.at_point = Some(TARGET_PID + 1);
    let r = actuate(&os, &ra(Action::Scroll { dy: -5 }, Some(4)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.posted().is_empty() && os.act_calls().is_empty());
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::NotDelivered, true)
    );

    // Nothing found at the point: fail closed.
    let mut os = FakeOs::new(live(f));
    os.at_point = None;
    assert_eq!(
        actuate(&os, &ra(Action::Scroll { dy: -5 }, Some(4)), None).delivery,
        Delivery::Refused(RefuseReason::Covered)
    );

    // No target frame and no window frame: no point at all.
    let os = button_os();
    let r = actuate(&os, &ra(Action::Scroll { dy: 2 }, None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.posted().is_empty());
}

#[test]
fn scroll_at_a_secure_focus_is_refused() {
    let mut os = button_os();
    os.window = Some(frame(0.0, 0.0, 800.0, 600.0));
    os.secure_focus = true;
    assert_eq!(
        actuate(&os, &ra(Action::Scroll { dy: 2 }, None), None).delivery,
        Delivery::Refused(RefuseReason::SecureField)
    );
    assert!(os.posted().is_empty());
}

#[test]
fn menu_path_raise_and_open_app_reach_their_os_calls() {
    let os = button_os();
    let items: Vec<String> = vec!["File".into(), "New Window".into()];
    let r = actuate(&os, &ra(Action::MenuPath(items.clone()), None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(os.act_calls(), vec![Call::MenuPath(TARGET_PID, items)]);

    let os = button_os();
    assert_eq!(
        actuate(&os, &ra(Action::Raise, Some(0)), None).delivery,
        Delivery::Sent
    );
    assert_eq!(
        os.act_calls(),
        vec![Call::Raise(TARGET_PID, Some(NodeId(0)))]
    );

    let os = button_os();
    assert_eq!(
        actuate(&os, &ra(Action::Raise, None), None).delivery,
        Delivery::Sent
    );
    assert_eq!(os.act_calls(), vec![Call::Raise(TARGET_PID, None)]);

    // The activation arrives while `open` runs, not before.
    let os = button_os();
    os.act_events.borrow_mut().push(e_activated(555, 3));
    let r = actuate(&os, &ra(Action::OpenApp("Safari".into()), None), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        }
    );
    assert_eq!(
        os.act_calls(),
        vec![Call::OpenApp(vec!["-a".into(), "Safari".into()])]
    );
}

#[test]
fn open_app_that_fails_to_launch_is_not_performed_and_a_bad_name_never_spawns() {
    let mut os = button_os();
    os.open = Err(1);
    assert_eq!(
        actuate(&os, &ra(Action::OpenApp("Nope".into()), None), None).delivery,
        Delivery::NotPerformed(AxErr::InvalidUIElement)
    );
    let os = button_os();
    let r = actuate(&os, &ra(Action::OpenApp("-g".into()), None), None);
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::IllegalArgument));
    assert!(os.act_calls().is_empty());
}

#[test]
fn every_event_any_action_posts_carries_the_tag_and_keys_and_text_never_move_the_pointer() {
    let mut all: Vec<SyntheticEvent> = vec![];
    // typing
    let os = field_os();
    actuate(
        &os,
        &ra(Action::TypeText("tag me 🙂".into()), Some(2)),
        None,
    );
    all.extend(os.posted());
    // key
    let os = button_os();
    actuate(
        &os,
        &ra(
            Action::Key(KeyCombo {
                key: "f".into(),
                cmd: true,
                ..Default::default()
            }),
            None,
        ),
        None,
    );
    all.extend(os.posted());
    assert!(all
        .iter()
        .all(|e| matches!(e.kind, RawEvent::Key { .. } | RawEvent::Unicode { .. })));
    // scroll
    let mut os = button_os();
    os.window = Some(frame(0.0, 0.0, 100.0, 100.0));
    actuate(&os, &ra(Action::Scroll { dy: 1 }, None), None);
    all.extend(os.posted());
    assert!(
        all.len() >= 5,
        "scenario matrix produced {} events",
        all.len()
    );
    for e in &all {
        assert_eq!(e.tag, ATLAS_EVENT_TAG, "{e:?}");
        let pressed = matches!(
            e.kind,
            RawEvent::Mouse {
                kind: MouseKind::Down | MouseKind::Up | MouseKind::Drag,
                ..
            }
        );
        assert!(!pressed, "a scroll moves the pointer there and back: {e:?}");
    }
}

#[test]
fn nothing_is_sent_when_the_action_is_not_performable_whatever_the_os_says() {
    // The OS would happily accept everything; the pure layer must still refuse.
    let os = FakeOs::new(live(facts("AXStaticText", &[])));
    for a in [
        Action::Press,
        Action::ShowMenu,
        Action::SetValue("x".into()),
    ] {
        let r = actuate(&os, &ra(a.clone(), Some(1)), None);
        assert!(
            matches!(r.delivery, Delivery::NotPerformed(_)),
            "{a:?} -> {:?}",
            r.delivery
        );
    }
    assert!(os.act_calls().is_empty());
}

// ===========================================================================
// Guards of the macOS layer. The secure role decision, focus from the app, enablement and action
// names are tested in `walk_tests.rs`. The tests below cover the actuator.
// ===========================================================================

fn unfocused_field_os() -> FakeOs {
    let mut f = text_field();
    f.focused = false;
    FakeOs::new(live(f))
}

/// A button that is the app's focus (a Key aimed at it passes the focus requirement).
fn focused_button_os() -> FakeOs {
    let mut f = facts("AXButton", &["press", "menu"]);
    f.focused = true;
    FakeOs::new(live(f))
}

fn scroll_area_os() -> FakeOs {
    let mut f = facts("AXScrollArea", &[]);
    f.frame = Some(frame(100.0, 200.0, 400.0, 200.0));
    FakeOs::new(live(f))
}

fn window_os() -> FakeOs {
    let mut os = button_os();
    os.window = Some(frame(0.0, 0.0, 800.0, 600.0));
    os
}

// ---------------------------------------------------------------------------
// Focus routing. Typed text and keys never go to a focused element that is not the target.
// ---------------------------------------------------------------------------

#[test]
fn typing_into_a_target_that_is_not_the_apps_focus_sends_nothing_even_if_it_calls_itself_focused() {
    // The element says AXFocused = true, but the app's AXFocusedUIElement is another element (or the
    // window): events posted to the pid would land there.
    let mut os = field_os();
    os.app_focus.set(AppFocus::Other);
    os.ax_focus_moves = false; // whatever the actuator tries, the focus does not come
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
    assert!(os.posted().is_empty(), "text went to {:?}", os.posted());
}

#[test]
fn an_ax_focus_that_succeeds_without_moving_the_focus_types_nothing() {
    let mut os = unfocused_field_os();
    os.ax_focus_moves = false;
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert!(
        os.calls().contains(&Call::Focus(NodeId(2))),
        "focusing was attempted"
    );
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert!(os.posted().is_empty());
    assert_eq!(os.app_focus.get(), AppFocus::Other);
}

#[test]
fn a_focus_that_cannot_be_determined_fails_closed() {
    for err in [
        ReadErr::Gone,
        ReadErr::Timeout,
        ReadErr::Unsupported,
        ReadErr::Denied,
        ReadErr::Other(-7),
    ] {
        let os = field_os();
        os.focus_is_err.set(Some(err));
        let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
        assert!(
            matches!(r.delivery, Delivery::NotPerformed(_) | Delivery::Refused(_)),
            "{err:?}: {:?}",
            r.delivery
        );
        assert!(os.posted().is_empty(), "{err:?}");

        let os = focused_button_os();
        os.focus_is_err.set(Some(err));
        let r = actuate(&os, &ra(Action::Key(combo("return")), Some(3)), None);
        assert!(
            matches!(r.delivery, Delivery::NotPerformed(_) | Delivery::Refused(_)),
            "key, {err:?}: {:?}",
            r.delivery
        );
        assert!(os.posted().is_empty(), "key, {err:?}");
    }
}

#[test]
fn the_focus_is_confirmed_after_ax_focus_and_before_the_first_event() {
    let os = unfocused_field_os();
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent);
    let calls = os.calls();
    let focus = calls
        .iter()
        .position(|c| *c == Call::Focus(NodeId(2)))
        .expect("focus attempted");
    let post = calls
        .iter()
        .position(|c| matches!(c, Call::Post(_)))
        .expect("posted");
    // A FocusIs may also come before Focus (to decide whether to focus at
    // all); the confirmation that matters is the last one before the first event.
    let confirm = calls[..post]
        .iter()
        .rposition(|c| *c == Call::FocusIs(NodeId(2)))
        .expect("focus confirmed");
    assert!(focus < confirm && confirm < post, "order: {calls:?}");
}

#[test]
fn focus_and_secure_focus_are_checked_again_before_every_typed_piece() {
    let os = field_os();
    let r = actuate(&os, &ra(Action::TypeText(LONG45.into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(os.typed_downs().len(), 3);
    let posts = os.posted();
    let mut post_no = 0;
    let (mut focus_seen, mut secure_seen) = (false, false);
    for c in os.calls() {
        match c {
            Call::FocusIs(NodeId(2)) => focus_seen = true,
            Call::SecureFocus(_) => secure_seen = true,
            Call::Post(_) => {
                if matches!(posts[post_no].kind, RawEvent::Unicode { down: true, .. }) {
                    assert!(
                        focus_seen,
                        "piece {post_no}: no focus check since the last event"
                    );
                    assert!(
                        secure_seen,
                        "piece {post_no}: no secure-focus check since the last event"
                    );
                }
                post_no += 1;
                (focus_seen, secure_seen) = (false, false);
            }
            _ => {}
        }
    }
    assert_eq!(post_no, posts.len());
}

#[test]
fn text_stops_when_the_focus_moves_to_another_element_between_chunks() {
    let os = field_os();
    // After the first chunk's down+up events the app focus is somewhere else.
    os.focus_jump_after_events.set(Some((2, AppFocus::Other)));
    let r = actuate(&os, &ra(Action::TypeText(LONG45.into()), Some(2)), None);
    assert_eq!(
        os.typed_downs(),
        vec!["a".repeat(20)],
        "the other chunks must not follow the focus"
    );
    assert_eq!(
        r.delivery,
        Delivery::SentUncertain,
        "the first chunk landed"
    );
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
}

#[test]
fn text_stops_when_a_secure_field_takes_the_focus_between_chunks() {
    let os = field_os();
    os.focus_jump_after_events.set(Some((2, AppFocus::Secure)));
    let r = actuate(&os, &ra(Action::TypeText(LONG45.into()), Some(2)), None);
    assert_eq!(os.typed_downs().len(), 1, "no text into the password field");
    assert_eq!(r.delivery, Delivery::SentUncertain);
}

#[test]
fn a_focus_change_before_the_first_chunk_sends_nothing() {
    // The first `read_value` is the typing driver looking at the field; the focus moves right then.
    let os = field_os();
    os.focus_jump_on_read.set(Some(AppFocus::Other));
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert!(
        matches!(r.delivery, Delivery::Refused(_)),
        "{:?}",
        r.delivery
    );
    assert!(os.posted().is_empty());

    let os = field_os();
    os.focus_jump_on_read.set(Some(AppFocus::Secure));
    let r = actuate(&os, &ra(Action::TypeText("hunter2".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(os.posted().is_empty());
}

#[test]
fn a_key_aimed_at_an_element_needs_that_element_to_be_the_apps_focus() {
    // Not the focus: nothing is posted.
    let mut os = focused_button_os();
    os.app_focus.set(AppFocus::Other);
    os.ax_focus_moves = false;
    let r = actuate(&os, &ra(Action::Key(combo("return")), Some(3)), None);
    assert!(
        matches!(r.delivery, Delivery::NotPerformed(_) | Delivery::Refused(_)),
        "{:?}",
        r.delivery
    );
    assert!(os.posted().is_empty(), "Return went to {:?}", os.posted());
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);

    // The focus: the key goes out.
    let os = focused_button_os();
    let r = actuate(&os, &ra(Action::Key(combo("return")), Some(3)), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(os.posted().len(), 2);
    assert!(
        os.calls().contains(&Call::FocusIs(NodeId(3))),
        "the focus was confirmed"
    );

    // A secure focus still wins, as before.
    let os = focused_button_os();
    os.app_focus.set(AppFocus::Secure);
    assert!(matches!(
        actuate(&os, &ra(Action::Key(combo("return")), Some(3)), None).delivery,
        Delivery::Refused(_)
    ));
    assert!(os.posted().is_empty());
}

#[test]
fn a_key_without_a_target_has_no_element_to_check_the_focus_against() {
    let os = button_os(); // the app focus is elsewhere; the key goes to whatever the app focuses
    assert_eq!(os.app_focus.get(), AppFocus::Other);
    let r = actuate(&os, &ra(Action::Key(combo("tab")), None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert!(!os.calls().iter().any(|c| matches!(c, Call::FocusIs(_))));
}

#[test]
fn ax_actions_and_scrolls_do_not_depend_on_where_the_focus_is() {
    // Press / set value act on the element itself; scroll goes to a point.
    let os = button_os();
    assert_eq!(os.app_focus.get(), AppFocus::Other);
    assert_eq!(
        actuate(&os, &ra(Action::Press, Some(3)), None).delivery,
        Delivery::Sent
    );

    let os = field_os();
    os.app_focus.set(AppFocus::Other);
    assert_eq!(
        actuate(&os, &ra(Action::SetValue("x".into()), Some(2)), None).delivery,
        Delivery::Sent
    );

    let os = scroll_area_os();
    assert_eq!(
        actuate(&os, &ra(Action::Scroll { dy: -5 }, Some(4)), None).delivery,
        Delivery::Sent
    );
}

// ---------------------------------------------------------------------------
// The kill switch is consulted again right before the act (and before ax_focus)
// ---------------------------------------------------------------------------

#[test]
fn a_kill_between_the_live_read_and_the_act_stops_every_mechanism() {
    let typed = Action::TypeText("hello".into());
    let cases: Vec<(&str, FakeOs, ResolvedAction)> = vec![
        ("press", button_os(), ra(Action::Press, Some(3))),
        ("show menu", button_os(), ra(Action::ShowMenu, Some(3))),
        (
            "set value",
            field_os(),
            ra(Action::SetValue("x".into()), Some(2)),
        ),
        ("raise a window", button_os(), ra(Action::Raise, Some(0))),
        (
            "type, already focused",
            field_os(),
            ra(typed.clone(), Some(2)),
        ),
        (
            "type, focus first",
            unfocused_field_os(),
            ra(typed, Some(2)),
        ),
        (
            "key at a target",
            focused_button_os(),
            ra(Action::Key(combo("return")), Some(3)),
        ),
        (
            "scroll at a target",
            scroll_area_os(),
            ra(Action::Scroll { dy: -5 }, Some(4)),
        ),
    ];
    for (name, os, a) in cases {
        // The kill lands once `read_target` has run: the start-of-actuate check already passed.
        os.kill_on_read.set(Some(RefuseReason::StaleEpoch));
        let r = actuate(&os, &a, None);
        assert_eq!(
            r.delivery,
            Delivery::Refused(RefuseReason::StaleEpoch),
            "{name}"
        );
        assert_eq!(r.verify, VerifyOutcome::NoEvidence, "{name}");
        assert!(
            os.act_calls().is_empty(),
            "{name}: acted after the kill: {:?}",
            os.act_calls()
        );
        assert!(os.posted().is_empty(), "{name}");
    }
}

#[test]
fn a_kill_after_the_first_check_stops_actions_that_have_no_target_too() {
    let cases: Vec<(&str, FakeOs, ResolvedAction)> = vec![
        (
            "menu path",
            button_os(),
            ra(Action::MenuPath(vec!["File".into(), "New".into()]), None),
        ),
        ("raise the app", button_os(), ra(Action::Raise, None)),
        ("key", button_os(), ra(Action::Key(combo("tab")), None)),
        (
            "scroll the window",
            window_os(),
            ra(Action::Scroll { dy: 2 }, None),
        ),
        (
            "open app",
            button_os(),
            ra(Action::OpenApp("Safari".into()), None),
        ),
    ];
    for (name, os, a) in cases {
        // Call 1 is the check at the start of `actuate`; the next one trips.
        os.kill_after.set(Some(1));
        let r = actuate(&os, &a, None);
        assert_eq!(
            r.delivery,
            Delivery::Refused(RefuseReason::UserActive),
            "{name}"
        );
        assert!(
            os.act_calls().is_empty(),
            "{name}: acted after the kill: {:?}",
            os.act_calls()
        );
        assert!(os.posted().is_empty(), "{name}");
    }
}

// ---------------------------------------------------------------------------
// Events that happened before the act never verify it
// ---------------------------------------------------------------------------

/// Fresh (name, os, action, an event of the kind that verifies it on the target pid).
fn evidence_cases() -> Vec<(&'static str, FakeOs, ResolvedAction, DeskEvent)> {
    vec![
        (
            "press",
            button_os(),
            ra(Action::Press, Some(3)),
            e_layout(TARGET_PID, 5),
        ),
        (
            "show menu",
            button_os(),
            ra(Action::ShowMenu, Some(3)),
            e_menu_opened(TARGET_PID, 5),
        ),
        (
            "raise",
            button_os(),
            ra(Action::Raise, None),
            e_focus(TARGET_PID, 5),
        ),
        (
            "open app",
            button_os(),
            ra(Action::OpenApp("Safari".into()), None),
            e_activated(555, 5),
        ),
        (
            "key",
            button_os(),
            ra(Action::Key(combo("tab")), None),
            e_layout(TARGET_PID, 5),
        ),
        (
            "menu path",
            button_os(),
            ra(
                Action::MenuPath(vec!["File".into(), "New Window".into()]),
                None,
            ),
            e_layout(TARGET_PID, 5),
        ),
        (
            "scroll",
            window_os(),
            ra(Action::Scroll { dy: 3 }, None),
            e_layout(TARGET_PID, 5),
        ),
    ]
}

#[test]
fn an_event_from_before_the_act_never_verifies_it() {
    for (name, os, a, ev) in evidence_cases() {
        // Queued before the actuator did anything: an earlier action's aftermath, not this one's.
        os.events.borrow_mut().push(ev);
        let r = actuate(&os, &a, None);
        assert_eq!(r.delivery, Delivery::Sent, "{name}");
        assert_eq!(
            r.verify,
            VerifyOutcome::NoEvidence,
            "{name}: a stale event was taken as proof"
        );
    }
}

#[test]
fn an_event_released_from_inside_the_act_verifies_it() {
    for (name, os, a, ev) in evidence_cases() {
        os.act_events.borrow_mut().push(ev);
        let r = actuate(&os, &a, None);
        assert_eq!(
            r,
            Actuation {
                delivery: Delivery::Sent,
                verify: VerifyOutcome::Verified
            },
            "{name}"
        );
    }
}

#[test]
fn a_stale_event_does_not_stand_in_for_the_one_the_act_failed_to_produce() {
    for (name, os, a, ev) in evidence_cases() {
        // The right kind of event was already there; the act itself only produced one on another pid.
        os.events.borrow_mut().push(ev.clone());
        os.act_events.borrow_mut().push(ev_other(&ev));
        let r = actuate(&os, &a, None);
        let other_pid_counts = name == "open app"; // any app's activation verifies OpenApp
        let want = if other_pid_counts {
            VerifyOutcome::Verified
        } else {
            VerifyOutcome::NoEvidence
        };
        assert_eq!(r.verify, want, "{name}");
    }
}

#[test]
fn the_pre_act_drain_sits_between_the_target_read_and_the_act_and_evidence_is_drained_after() {
    let os = button_os();
    os.act_events.borrow_mut().push(e_layout(TARGET_PID, 5));
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(r.verify, VerifyOutcome::Verified);
    let calls = os.calls();
    let read = calls
        .iter()
        .position(|c| matches!(c, Call::ReadTarget(_)))
        .unwrap();
    let press = calls
        .iter()
        .position(|c| matches!(c, Call::Press(_)))
        .unwrap();
    let drains: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, c)| **c == Call::Drain)
        .map(|(i, _)| i)
        .collect();
    assert!(
        drains.iter().any(|d| read < *d && *d < press),
        "no drain between the read and the press: {calls:?}"
    );
    assert!(
        drains.iter().any(|d| *d > press),
        "no drain after the press: {calls:?}"
    );
}

// ---------------------------------------------------------------------------
// The OS handle is bound to one pid
// ---------------------------------------------------------------------------

#[test]
fn an_action_for_another_pid_than_the_bound_one_is_stale_and_nothing_happens() {
    let cases: Vec<(&str, ResolvedAction)> = vec![
        ("press", ra(Action::Press, Some(2))),
        ("type", ra(Action::TypeText("hello".into()), Some(2))),
        ("set value", ra(Action::SetValue("x".into()), Some(2))),
        ("key", ra(Action::Key(combo("tab")), None)),
        ("scroll", ra(Action::Scroll { dy: 2 }, None)),
        ("menu path", ra(Action::MenuPath(vec!["File".into()]), None)),
        ("raise", ra(Action::Raise, None)),
    ];
    for (name, mut a) in cases {
        let os = field_os(); // bound to TARGET_PID
        a.pid = TARGET_PID + 1;
        let r = actuate(&os, &a, None);
        assert_eq!(
            r.delivery,
            Delivery::Refused(RefuseReason::StaleRef),
            "{name}"
        );
        assert_eq!(r.verify, VerifyOutcome::NoEvidence, "{name}");
        assert!(os.act_calls().is_empty(), "{name}: {:?}", os.act_calls());
        assert!(os.posted().is_empty(), "{name}");
        assert!(
            !os.calls().iter().any(|c| matches!(c, Call::ReadTarget(_))),
            "{name}: read before refusing"
        );
        assert_eq!(
            receipt(r.delivery, r.verify),
            (Disposition::NotDelivered, true),
            "{name}"
        );
    }
}

#[test]
fn the_bound_pid_is_what_the_os_handle_says_not_a_constant() {
    let mut os = button_os();
    os.bound_pid = 777;
    let r = actuate(&os, &ra(Action::Press, Some(3)), None); // pid TARGET_PID
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::StaleRef));
    assert!(os.act_calls().is_empty());

    let mut os = button_os();
    os.bound_pid = 777;
    let mut a = ra(Action::Press, Some(3));
    a.pid = 777;
    assert_eq!(actuate(&os, &a, None).delivery, Delivery::Sent);
}

// ---------------------------------------------------------------------------
// An unreadable selection refuses typing
// ---------------------------------------------------------------------------

#[test]
fn selection_state_table() {
    assert_eq!(selection_state(RangeRead::Length(0)), Some(false));
    assert_eq!(selection_state(RangeRead::Length(1)), Some(true));
    assert_eq!(selection_state(RangeRead::Length(123_456)), Some(true));
    assert_eq!(selection_state(RangeRead::Length(isize::MAX)), Some(true));
    // Garbage and unreadable are unknown, never "no selection".
    assert_eq!(selection_state(RangeRead::Length(-1)), None);
    assert_eq!(selection_state(RangeRead::Length(isize::MIN)), None);
    assert_eq!(selection_state(RangeRead::Unreadable), None);
}

proptest! {
    #[test]
    fn selection_state_is_some_exactly_for_a_non_negative_length(len in any::<isize>()) {
        let want = (len >= 0).then_some(len > 0);
        prop_assert_eq!(selection_state(RangeRead::Length(len)), want);
    }
}

#[test]
fn typing_with_an_unreadable_selection_is_not_performed() {
    let mut f = text_field();
    f.has_selection = None;
    assert_eq!(
        choose_mechanism(&Action::TypeText("hi".into()), Some(&f)),
        Err(Delivery::NotPerformed(AxErr::AttributeUnsupported))
    );
    // Typing over a known selection or a known empty one is planned as before.
    f.has_selection = Some(false);
    assert!(choose_mechanism(&Action::TypeText("hi".into()), Some(&f)).is_ok());
    f.has_selection = Some(true);
    assert!(choose_mechanism(&Action::TypeText("hi".into()), Some(&f)).is_ok());
    // Setting a value never looks at the selection.
    f.has_selection = None;
    assert_eq!(
        choose_mechanism(&Action::SetValue("x".into()), Some(&f)),
        Ok(Mechanism::AxSetValue("x".into()))
    );
}

#[test]
fn an_unreadable_selection_in_a_field_with_text_posts_nothing() {
    // The field must hold text, or the empty-field rule applies (see
    // `typing_into_an_empty_field_with_an_unreadable_selection_types`). The selection is read
    // after the field was focused, so an unfocused field may be focused before the refusal; the
    // focused one is not touched at all.
    for focused in [true, false] {
        let mut f = text_field();
        f.focused = focused;
        f.has_selection = None;
        let os = FakeOs::new(live(f));
        *os.value.borrow_mut() = Some("draft".into());
        let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::AttributeUnsupported),
            "focused {focused}"
        );
        if focused {
            assert!(os.act_calls().is_empty(), "{:?}", os.act_calls());
        }
        assert!(os.posted().is_empty());
    }
}

// ---------------------------------------------------------------------------
// A live element missing from its parent's children never matches a recorded index
// ---------------------------------------------------------------------------

#[test]
fn live_index_in_parent_table() {
    assert_eq!(live_index_in_parent(false, None), 0, "the root has index 0");
    assert_eq!(
        live_index_in_parent(false, Some(3)),
        0,
        "the root has index 0"
    );
    assert_eq!(live_index_in_parent(true, Some(0)), 0);
    assert_eq!(live_index_in_parent(true, Some(7)), 7);
    assert_eq!(live_index_in_parent(true, None), LIVE_INDEX_MISSING);
    assert_eq!(LIVE_INDEX_MISSING, u32::MAX);
    // A position so large that it would truncate onto the sentinel must still not alias it.
    assert_ne!(
        live_index_in_parent(true, Some(usize::MAX)),
        LIVE_INDEX_MISSING
    );
    assert_ne!(
        live_index_in_parent(true, Some(u32::MAX as usize)),
        LIVE_INDEX_MISSING
    );
}

#[test]
fn a_missing_live_index_matches_no_recorded_duplicate_not_even_index_zero() {
    let missing = live_index_in_parent(true, None);
    for recorded_index in [0u32, 1, 5, 1000] {
        let rec = anchor(
            "AXRow",
            "Invoice",
            recorded_index,
            2,
            Some(frame(0.0, 130.0, 800.0, 30.0)),
        );
        // Same identity and place, but the element was not found among its parent's live children.
        let live = anchor(
            "AXRow",
            "Invoice",
            missing,
            0,
            Some(frame(0.0, 130.0, 800.0, 30.0)),
        );
        assert!(
            !anchor_matches(&rec, &live),
            "recorded index {recorded_index}"
        );
    }
    // A unique identity does not depend on the index at all.
    let unique = anchor("AXRow", "Receipt", 0, 1, None);
    assert!(anchor_matches(
        &unique,
        &anchor("AXRow", "Receipt", missing, 0, None)
    ));
}

// ---------------------------------------------------------------------------
// The menu walk decision
// ---------------------------------------------------------------------------

#[test]
fn menu_step_table() {
    use MenuLookup::*;
    use MenuStep::*;
    let cannot_complete = -25204;
    let table: Vec<(bool, MenuLookup, MenuStep)> = vec![
        // not the last item: it has to open a submenu
        (false, Found { has_submenu: true }, Press { descend: true }),
        (false, Found { has_submenu: false }, Abort(-25201)), // a leaf in the middle: IllegalArgument, press nothing
        (false, Missing, Abort(-25202)),
        (false, ReadFailed(cannot_complete), Abort(cannot_complete)),
        // the last item runs
        (true, Found { has_submenu: false }, Press { descend: false }),
        (true, Missing, Abort(-25202)),
        (true, ReadFailed(cannot_complete), Abort(cannot_complete)),
        // greyed out: a press would do nothing and be told as done
        (true, Disabled, Abort(-25201)),
    ];
    for (is_last, lookup, want) in table {
        assert_eq!(
            menu_step(is_last, &lookup),
            want,
            "last {is_last}, {lookup:?}"
        );
    }
}

#[test]
fn a_menu_read_that_fails_passes_its_code_through_and_is_not_a_missing_item() {
    use MenuLookup::*;
    for code in [-25204, -25211, -25202, -25200, -25208, 7] {
        for is_last in [false, true] {
            assert_eq!(
                menu_step(is_last, &ReadFailed(code)),
                MenuStep::Abort(code),
                "code {code} last {is_last}"
            );
        }
    }
    // The two aborts are distinguishable from a pressed leaf.
    assert_ne!(
        menu_step(false, &Missing),
        menu_step(false, &Found { has_submenu: false })
    );
}

// ===========================================================================
// Whether to `ax_focus` before typing is decided from `os.focus_is` (the app's
// AXFocusedUIElement), not from the element's own `AXFocused` flag (`TargetFacts::focused`), which a
// window or an unrelated element can also report.
// ===========================================================================

#[test]
fn a_target_that_says_it_is_focused_but_is_not_the_apps_focus_gets_focused_before_typing() {
    let os = field_os(); // facts.focused == true
    os.app_focus.set(AppFocus::Other); // ...but the app's focus is elsewhere; ax_focus can move it
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "calls: {:?}", os.calls());
    let calls = os.calls();
    let focus = calls
        .iter()
        .position(|c| *c == Call::Focus(NodeId(2)))
        .expect("the element's own AXFocused flag must not skip the focus call");
    let post = calls
        .iter()
        .position(|c| matches!(c, Call::Post(_)))
        .expect("typed");
    assert!(focus < post, "focus before the first event: {calls:?}");
    assert_eq!(os.typed_downs(), vec!["hello".to_string()]);
}

#[test]
fn a_target_that_is_the_apps_focus_is_not_focused_again_even_if_its_flag_says_unfocused() {
    let os = unfocused_field_os(); // facts.focused == false
    os.app_focus.set(AppFocus::Target); // the app's focus already is this element
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "calls: {:?}", os.calls());
    assert!(
        !os.calls().iter().any(|c| matches!(c, Call::Focus(_))),
        "focus_is says it is focused: no ax_focus call; calls {:?}",
        os.calls()
    );
}

// ===========================================================================
// ClickAt, DragAt, OpenUrl.
// ===========================================================================

fn click(x: f64, y: f64, button: MouseButton, count: u8) -> Action {
    Action::ClickAt {
        x,
        y,
        button,
        count,
        mods: Default::default(),
    }
}

/// The mouse events that were posted, as (kind, button, click_state, point).
fn mouse_events(os: &FakeOs) -> Vec<(MouseKind, MouseButton, i64, (f64, f64))> {
    os.posted()
        .into_iter()
        .filter_map(|e| match e.kind {
            RawEvent::Mouse {
                kind,
                x,
                y,
                button,
                click_state,
                ..
            } => Some((kind, button, click_state, (x, y))),
            _ => None,
        })
        .collect()
}

fn kinds(os: &FakeOs) -> Vec<MouseKind> {
    mouse_events(os).into_iter().map(|e| e.0).collect()
}

#[test]
fn a_click_point_must_be_finite_and_the_count_one_to_three() {
    // Three clicks select a line or paragraph.
    for (x, y, count) in [
        (f64::NAN, 1.0, 1),
        (1.0, f64::INFINITY, 1),
        (1.0, 1.0, 0),
        (1.0, 1.0, 4),
    ] {
        assert_eq!(
            choose_mechanism(&click(x, y, MouseButton::Left, count), None),
            Err(Delivery::NotPerformed(AxErr::IllegalArgument)),
            "({x}, {y}) x{count}"
        );
    }
    assert_eq!(
        choose_mechanism(&click(10.0, 20.0, MouseButton::Right, 2), None),
        Ok(Mechanism::PostClick {
            x: 10.0,
            y: 20.0,
            button: MouseButton::Right,
            count: 2
        })
    );
}

#[test]
fn a_drag_needs_two_finite_distinct_points() {
    let d = |from, to| Action::DragAt { from, to };
    for a in [
        d((1.0, 1.0), (1.0, 1.0)),
        d((f64::NAN, 1.0), (2.0, 2.0)),
        d((1.0, 1.0), (2.0, f64::NAN)),
    ] {
        assert_eq!(
            choose_mechanism(&a, None),
            Err(Delivery::NotPerformed(AxErr::IllegalArgument)),
            "{a:?}"
        );
    }
    assert_eq!(
        choose_mechanism(&d((1.0, 1.0), (5.0, 9.0)), None),
        Ok(Mechanism::PostDrag {
            from: (1.0, 1.0),
            to: (5.0, 9.0)
        })
    );
}

#[test]
fn only_http_and_https_urls_with_a_host_open() {
    for good in [
        "https://example.com",
        "http://example.com/a?b=c#d",
        "HTTPS://Example.com",
        "http://127.0.0.1:8080/",
    ] {
        assert!(is_http_url(good), "{good}");
        assert_eq!(
            choose_mechanism(&Action::OpenUrl(good.into()), None),
            Ok(Mechanism::OpenUrl(vec![good.to_string()])),
            "{good}"
        );
    }
    for bad in [
        "",
        "example.com",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "ftp://example.com",
        "-a Calculator",
        "https://",
        "https:///etc",
        "https://a b",
        "https://a\nb",
        "https://example.com/\u{0}",
        "x https://example.com",
        " https://example.com",
    ] {
        assert!(!is_http_url(bad), "{bad:?}");
        assert_eq!(
            choose_mechanism(&Action::OpenUrl(bad.into()), None),
            Err(Delivery::NotPerformed(AxErr::IllegalArgument)),
            "{bad:?}"
        );
    }
}

#[test]
fn open_url_runs_open_with_the_url_as_the_only_argument_and_is_verified_by_the_browser_coming_forward(
) {
    let os = button_os();
    os.act_events.borrow_mut().push(e_activated(999, 5));
    let r = actuate(
        &os,
        &ra(Action::OpenUrl("https://example.com".into()), None),
        None,
    );
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        }
    );
    assert_eq!(
        os.act_calls(),
        vec![Call::OpenApp(vec!["https://example.com".to_string()])]
    );

    let mut os = button_os();
    os.open = Err(1);
    let r = actuate(
        &os,
        &ra(Action::OpenUrl("https://example.com".into()), None),
        None,
    );
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::InvalidUIElement));

    let os = button_os();
    let r = actuate(
        &os,
        &ra(Action::OpenUrl("file:///etc/passwd".into()), None),
        None,
    );
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::IllegalArgument));
    assert_eq!(
        os.act_calls(),
        vec![],
        "nothing is launched for a refused url"
    );
}

#[test]
fn a_left_click_moves_presses_and_releases_at_the_point_for_the_target_pid() {
    let os = button_os();
    let r = actuate(
        &os,
        &ra(click(40.0, 50.0, MouseButton::Left, 1), None),
        None,
    );
    assert_eq!(r.delivery, Delivery::Sent, "calls: {:?}", os.calls());
    assert_eq!(
        mouse_events(&os),
        vec![
            (MouseKind::Move, MouseButton::Left, 0, (40.0, 50.0)),
            (MouseKind::Down, MouseButton::Left, 1, (40.0, 50.0)),
            (MouseKind::Up, MouseButton::Left, 1, (40.0, 50.0)),
            // Back to where the person left it: the point of this one says nothing.
            (MouseKind::Restore, MouseButton::Left, 0, (0.0, 0.0)),
        ]
    );
    assert!(os
        .posts
        .borrow()
        .iter()
        .all(|(pid, e)| *pid == TARGET_PID && e.tag == ATLAS_EVENT_TAG));
}

#[test]
fn a_double_click_is_two_down_up_pairs_with_click_state_two_on_the_second() {
    let os = button_os();
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 2), None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    let states: Vec<(MouseKind, i64)> = mouse_events(&os).into_iter().map(|e| (e.0, e.2)).collect();
    assert_eq!(
        states,
        vec![
            (MouseKind::Move, 0),
            (MouseKind::Down, 1),
            (MouseKind::Up, 1),
            (MouseKind::Down, 2),
            (MouseKind::Up, 2),
            (MouseKind::Restore, 0),
        ]
    );
}

#[test]
fn a_click_puts_the_real_pointer_back_last() {
    let os = button_os();
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 2), None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(
        kinds(&os),
        vec![
            MouseKind::Move,
            MouseKind::Down,
            MouseKind::Up,
            MouseKind::Down,
            MouseKind::Up,
            MouseKind::Restore
        ]
    );
    // The first settle after the move is 15 ms.
    assert!(os.calls().contains(&Call::Sleep(15)), "{:?}", os.calls());
}

#[test]
fn a_click_restores_the_pointer_even_when_the_press_failed_or_was_killed() {
    let os = button_os();
    os.kill_after_events.set(Some(1)); // the move went out, the kill fell before the press
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 1), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert_eq!(kinds(&os), vec![MouseKind::Move, MouseKind::Restore]);
}

#[test]
fn a_covered_click_moves_nothing_and_restores_nothing() {
    let mut os = button_os();
    os.at_point = Some(777);
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 1), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.posted().is_empty());
}

#[test]
fn a_drag_has_few_steps_over_a_short_way_and_no_more_than_the_most_across_the_display() {
    let steps = |to| drag_path((0.0, 0.0), to).len();
    assert_eq!(steps((3.0, 0.0)), 4);
    assert_eq!(steps((0.0, 500.0)), 10);
    assert_eq!(steps((300.0, -400.1)), 11);
    assert_eq!(steps((5_000.0, 0.0)), 24);
}

proptest! {
    #[test]
    fn a_drag_path_ends_on_the_point_goes_straight_forward_and_is_bounded(
        from in (-6_000.0..6_000.0f64, -6_000.0..6_000.0f64),
        to in (-6_000.0..6_000.0f64, -6_000.0..6_000.0f64),
    ) {
        let way = drag_path(from, to);
        prop_assert_eq!(way.last(), Some(&to), "exactly");
        let apart = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1);
        let whole = apart(from, to);

        let steps = way.len() as u32;
        prop_assert!((DRAG_STEPS_MIN..=DRAG_STEPS_MAX).contains(&steps));
        prop_assert!(u64::from(steps) * DRAG_STEP_MS <= 450, "{steps} steps");
        // No step is longer than the stride, or than its share of a way too long for that.
        let longest = DRAG_STRIDE.max(whole / f64::from(DRAG_STEPS_MAX)) + 1e-6;
        let mut here = from;
        for next in way {
            prop_assert!(apart(here, next) <= longest, "{here:?} to {next:?}");
            prop_assert!(apart(from, next) >= apart(from, here) - 1e-6, "never back");
            prop_assert!(apart(next, to) <= apart(here, to) + 1e-6, "always closer");
            prop_assert!(apart(from, next) + apart(next, to) <= whole + 1e-6, "on the line");
            here = next;
        }
    }
}

#[test]
fn a_right_click_uses_the_right_button() {
    let os = button_os();
    actuate(&os, &ra(click(1.0, 2.0, MouseButton::Right, 1), None), None);
    let events = mouse_events(&os);
    let pressed = events.iter().filter(|e| e.0 != MouseKind::Restore);
    let buttons: Vec<MouseButton> = pressed.map(|e| e.1).collect();
    assert_eq!(buttons, vec![MouseButton::Right; 3]);
}

#[test]
fn a_click_on_a_point_another_app_owns_or_nobody_is_refused_without_sending_anything() {
    let mut os = button_os();
    os.at_point = Some(777);
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 1), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.posted().is_empty());

    let mut os = button_os();
    os.at_point = None;
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 1), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.posted().is_empty());
}

#[test]
fn a_click_is_refused_while_a_secure_field_has_the_focus_and_for_atlas_own_pid() {
    let mut os = button_os();
    os.secure_focus = true;
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 1), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(os.posted().is_empty());

    let os = button_os();
    let mut a = ra(click(1.0, 2.0, MouseButton::Left, 1), None);
    a.pid = OWN_PID;
    assert_eq!(
        actuate(&os, &a, None).delivery,
        Delivery::Refused(RefuseReason::OwnProcess)
    );
    assert!(os.posted().is_empty());
}

#[test]
fn a_kill_between_the_move_and_the_press_sends_no_button_event() {
    let os = button_os();
    os.kill_after_events.set(Some(1)); // the move went out, then the switch fell
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 1), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert_eq!(kinds(&os), vec![MouseKind::Move, MouseKind::Restore]);
}

#[test]
fn a_kill_between_the_two_clicks_of_a_double_click_leaves_no_button_down_and_is_uncertain() {
    let os = button_os();
    os.kill_after_events.set(Some(3)); // move, down, up of the first click
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 2), None), None);
    assert_eq!(r.delivery, Delivery::SentUncertain);
    assert_eq!(
        kinds(&os),
        vec![
            MouseKind::Move,
            MouseKind::Down,
            MouseKind::Up,
            MouseKind::Restore
        ]
    );
}

#[test]
fn a_refused_post_is_not_performed_when_nothing_went_out_and_uncertain_after_a_press() {
    let mut os = button_os();
    os.post_fails_after = Some(0);
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 1), None), None);
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::ApiDisabled));

    let mut os = button_os();
    os.post_fails_after = Some(2); // move and down went out, the up did not
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 1), None), None);
    assert_eq!(r.delivery, Delivery::SentUncertain);
}

#[test]
fn a_drag_presses_at_the_start_travels_in_steps_and_releases_at_the_end() {
    let os = button_os();
    let r = actuate(
        &os,
        &ra(
            Action::DragAt {
                from: (10.0, 10.0),
                to: (90.0, 50.0),
            },
            None,
        ),
        None,
    );
    assert_eq!(r.delivery, Delivery::Sent, "calls: {:?}", os.calls());
    let ev = mouse_events(&os);
    assert_eq!(ev[0].0, MouseKind::Move);
    assert_eq!((ev[1].0, ev[1].3), (MouseKind::Down, (10.0, 10.0)));
    let drags: Vec<_> = ev.iter().filter(|e| e.0 == MouseKind::Drag).collect();
    let way: Vec<_> = drags.iter().map(|e| e.3).collect();
    assert_eq!(way, drag_path((10.0, 10.0), (90.0, 50.0)));
    let [.., up, back] = &ev[..] else {
        panic!("{ev:?}")
    };
    assert_eq!((up.0, up.3), (MouseKind::Up, (90.0, 50.0)));
    assert_eq!(back.0, MouseKind::Restore);
    assert!(ev.iter().all(|e| e.1 == MouseButton::Left));
}

#[test]
fn a_kill_in_the_middle_of_a_drag_still_releases_the_button() {
    let os = button_os();
    os.kill_after_events.set(Some(4)); // move, down, two drags
    let r = actuate(
        &os,
        &ra(
            Action::DragAt {
                from: (10.0, 10.0),
                to: (90.0, 50.0),
            },
            None,
        ),
        None,
    );
    assert_eq!(r.delivery, Delivery::SentUncertain);
    let ev = mouse_events(&os);
    let [.., up, back] = &ev[..] else {
        panic!("{ev:?}")
    };
    assert_eq!((up.0, back.0), (MouseKind::Up, MouseKind::Restore));
    assert_eq!(ev.iter().filter(|e| e.0 == MouseKind::Down).count(), 1);
    // Released where the pointer was, not at the destination.
    assert!(up.3 .0 < 90.0);
}

#[test]
fn a_drag_checks_both_ends_belong_to_the_target() {
    let os = button_os();
    // Both ends are asked about: two element lookups before anything is sent.
    actuate(
        &os,
        &ra(
            Action::DragAt {
                from: (1.0, 1.0),
                to: (9.0, 9.0),
            },
            None,
        ),
        None,
    );
    let calls = os.calls();
    let first_post = calls
        .iter()
        .position(|c| matches!(c, Call::Post(_)))
        .unwrap();
    assert_eq!(
        calls[..first_post]
            .iter()
            .filter(|c| **c == Call::ElementAt)
            .count(),
        2
    );
}

#[test]
fn a_click_is_verified_by_an_event_or_by_a_changed_tree_and_unverified_otherwise() {
    let click = || ra(click(1.0, 2.0, MouseButton::Left, 1), None);

    let os = button_os();
    os.act_events.borrow_mut().push(e_layout(TARGET_PID, 5));
    assert_eq!(actuate(&os, &click(), None).verify, VerifyOutcome::Verified);

    let os = button_os();
    os.changed.set(Some(true));
    assert_eq!(actuate(&os, &click(), None).verify, VerifyOutcome::Verified);

    for answer in [Some(false), None] {
        let os = button_os();
        os.changed.set(answer);
        assert_eq!(
            actuate(&os, &click(), None).verify,
            VerifyOutcome::NoEvidence,
            "{answer:?}"
        );
    }
}

// In an app whose observer did not attach (a terminal, Calculator) no press, key, menu or menu path
// emits an event. Left unverified, a `done` would be refused ("done not taken") and the task would pay
// a ~3.5 s replan, so a changed tree since the snapshot counts, as for a click at a point. A click the
// actuator refused (covered point) sent nothing and stays NoEvidence.
#[test]
fn a_changed_tree_verifies_a_press_and_a_refused_click_stays_unverified() {
    let os = button_os();
    os.changed.set(Some(true));
    assert_eq!(
        actuate(&os, &ra(Action::Press, Some(3)), None),
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        }
    );

    let mut os = button_os();
    os.at_point = Some(777);
    os.changed.set(Some(true));
    let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 1), None), None);
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
}

/// The four actions that the tree can verify, each with an OS that takes it (the event-less default).
fn tree_cases() -> Vec<(&'static str, FakeOs, ResolvedAction)> {
    vec![
        ("press", button_os(), ra(Action::Press, Some(3))),
        ("show menu", button_os(), ra(Action::ShowMenu, Some(3))),
        ("key", button_os(), key_action()),
        ("menu path", button_os(), menu_action()),
    ]
}

#[test]
fn a_changed_tree_verifies_a_press_key_show_menu_and_menu_path_that_emitted_no_event() {
    for (name, os, action) in tree_cases() {
        os.changed.set(Some(true));
        let r = actuate(&os, &action, None);
        assert_eq!(r.delivery, Delivery::Sent, "{name}: {:?}", os.calls());
        assert_eq!(r.verify, VerifyOutcome::Verified, "{name}");
        // A verified delivery is a verified receipt.
        assert_eq!(
            receipt(r.delivery, r.verify),
            (Disposition::DeliveredVerified, false),
            "{name}"
        );
    }
}

#[test]
fn an_unchanged_or_unreadable_tree_stays_unverified() {
    for answer in [Some(false), None] {
        for (name, os, action) in tree_cases() {
            os.changed.set(answer);
            let r = actuate(&os, &action, None);
            assert_eq!(r.delivery, Delivery::Sent, "{name}");
            assert_eq!(r.verify, VerifyOutcome::NoEvidence, "{name} {answer:?}");
        }
    }
}

#[test]
fn an_event_still_verifies_without_asking_the_tree() {
    // The fallback is only for when events gave nothing: with an event the tree is not even compared
    // (`changed` says "no" here, and the answer is still Verified). ShowMenu only accepts its own
    // evidence (a MenuOpened on the pid), so it gets that event; the other actions take a layout change.
    for (name, os, action) in tree_cases() {
        os.changed.set(Some(false));
        let event = if matches!(action.action, Action::ShowMenu) {
            e_menu_opened(TARGET_PID, 1)
        } else {
            e_layout(TARGET_PID, 1)
        };
        os.act_events.borrow_mut().push(event);
        let r = actuate(&os, &action, None);
        assert_eq!(r.verify, VerifyOutcome::Verified, "{name}");
    }
}

#[test]
fn a_changed_tree_also_verifies_a_delivery_that_may_or_may_not_have_landed() {
    // SentUncertain (the app answered "cannot complete" while it acted) takes the same fallback a click does.
    let mut os = button_os();
    os.press = -25204;
    os.changed.set(Some(true));
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(r.delivery, Delivery::SentUncertain);
    assert_eq!(r.verify, VerifyOutcome::Verified);
}

#[test]
fn nothing_sent_means_no_evidence_whatever_the_tree_did() {
    // A press the element does not support, a refused kill switch and a failed AX call sent nothing.
    let os = FakeOs::new(live(facts("AXButton", &["menu"])));
    os.changed.set(Some(true));
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::ActionUnsupported));
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);

    for code in [-25206, -25202, -25211] {
        let mut os = button_os();
        os.press = code;
        os.changed.set(Some(true));
        let r = actuate(&os, &ra(Action::Press, Some(3)), None);
        assert_eq!(r.verify, VerifyOutcome::NoEvidence, "code {code}");
    }

    let os = button_os();
    os.refuse.set(Some(RefuseReason::UserActive));
    os.changed.set(Some(true));
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
}

#[test]
fn a_system_wide_key_is_not_verified_by_the_apps_tree() {
    // ctrl+up (Mission Control) and the like act on the whole system: that the target app's tree
    // changed (or not) says nothing about it.
    for spec in ["ctrl+up", "cmd+tab", "f11"] {
        let os = button_os();
        os.changed.set(Some(true));
        let r = actuate(&os, &ra(Action::Key(combo_of(spec)), None), None);
        assert_eq!(r.delivery, Delivery::Sent, "{spec}: {:?}", os.calls());
        assert_eq!(r.verify, VerifyOutcome::NoEvidence, "{spec}");
    }
}

#[test]
fn typing_keeps_its_own_read_back_and_ignores_the_tree() {
    // A value the app ignored: the read-back says no, and a changed tree does not overrule it.
    let mut os = field_os();
    os.set_value_applies = false;
    os.changed.set(Some(true));
    let r = actuate(&os, &ra(Action::SetValue("new".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
}

#[test]
fn the_tree_digest_follows_labels_values_and_frames_but_not_ids_or_time() {
    let f = Some(frame(0.0, 0.0, 100.0, 50.0));
    let base = snapshot(vec![
        node(0, None, "AXWindow", "w", f),
        node(1, Some(0), "AXButton", "OK", f),
    ]);
    let mut same = base.clone();
    same.id = SnapshotId(99);
    same.taken_ms = 12345;
    same.complete = false;
    assert_eq!(tree_digest(&base), tree_digest(&same));

    let mut titled = base.clone();
    titled.nodes[1].title = "Cancel".into();
    assert_ne!(tree_digest(&base), tree_digest(&titled));

    let mut valued = base.clone();
    valued.nodes[1].value = Some("1".into());
    assert_ne!(tree_digest(&base), tree_digest(&valued));

    let mut moved = base.clone();
    moved.nodes[1].frame = Some(frame(0.0, 10.0, 100.0, 50.0));
    assert_ne!(tree_digest(&base), tree_digest(&moved));

    let mut grown = base.clone();
    grown.nodes.push(node(2, Some(0), "AXStaticText", "x", f));
    assert_ne!(tree_digest(&base), tree_digest(&grown));
}

// ---------------------------------------------------------------------------
// Chromium moves the focus asynchronously, so `ax_focus` is followed by a bounded poll of
// `focus_is` (25 ms steps, 300 ms in all) instead of one immediate check.
// ---------------------------------------------------------------------------

fn sleeps_in(calls: &[Call]) -> Vec<u64> {
    calls
        .iter()
        .filter_map(|c| match c {
            Call::Sleep(ms) => Some(*ms),
            _ => None,
        })
        .collect()
}

/// The sleeps between the `ax_focus` call and the first posted event (or the end of the run).
fn sleeps_after_focus_before_first_post(os: &FakeOs) -> Vec<u64> {
    let calls = os.calls();
    let from = calls
        .iter()
        .position(|c| matches!(c, Call::Focus(_)))
        .expect("ax_focus was called");
    let to = calls
        .iter()
        .position(|c| matches!(c, Call::Post(_)))
        .unwrap_or(calls.len());
    sleeps_in(&calls[from..to.max(from)])
}

#[test]
fn a_focus_that_lands_a_few_polls_late_is_waited_for_and_then_typed_into() {
    // The app reports the focus only on the 4th `focus_is` call after `ax_focus` succeeded.
    let os = unfocused_field_os();
    os.focus_lag.set(3);
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "calls {:?}", os.calls());
    assert_eq!(os.typed_downs(), vec!["hello".to_string()]);
    let waits = sleeps_after_focus_before_first_post(&os);
    assert!(!waits.is_empty(), "it waited for the focus: {waits:?}");
    assert!(
        waits.iter().all(|ms| *ms == 25),
        "25 ms poll steps, got {waits:?}"
    );
    assert!(waits.iter().sum::<u64>() <= 300, "{waits:?}");
}

#[test]
fn a_focus_that_is_there_at_once_costs_no_wait() {
    let os = unfocused_field_os();
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(
        sleeps_after_focus_before_first_post(&os),
        Vec::<u64>::new(),
        "the poll must not sleep before its first look"
    );
}

#[test]
fn a_focus_that_never_comes_gives_up_after_300_ms_in_25_ms_steps() {
    let mut os = unfocused_field_os();
    os.ax_focus_moves = false;
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert!(os.posted().is_empty(), "nothing is typed without the focus");
    let waits = sleeps_in(&os.calls());
    assert!(waits.iter().all(|ms| *ms <= 25), "{waits:?}");
    let total: u64 = waits.iter().sum();
    assert!(
        (250..=300).contains(&total),
        "it polls for about 300 ms, not {total} ms: {waits:?}"
    );
    let looks = os
        .calls()
        .iter()
        .filter(|c| matches!(c, Call::FocusIs(_)))
        .count();
    assert!(looks <= 20, "{looks} focus reads: the poll is bounded");
}

#[test]
fn a_focus_that_lands_after_the_window_is_too_late_and_nothing_is_typed() {
    let os = unfocused_field_os();
    os.focus_lag.set(100); // far beyond 300 ms of 25 ms polls
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert!(os.posted().is_empty(), "{:?}", os.posted());
}

#[test]
fn a_focus_that_cannot_be_read_during_the_poll_still_ends_without_typing_and_bounded() {
    let os = unfocused_field_os();
    os.focus_is_err.set(Some(ReadErr::Timeout));
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert!(
        matches!(r.delivery, Delivery::NotPerformed(_) | Delivery::Refused(_)),
        "{:?}",
        r.delivery
    );
    assert!(os.posted().is_empty());
    assert!(sleeps_in(&os.calls()).iter().sum::<u64>() <= 300);
}

#[test]
fn a_focus_that_lands_on_a_secure_field_while_polling_is_never_typed_into() {
    // The target never gets the focus and a password field does: still nothing is typed.
    let mut os = unfocused_field_os();
    os.ax_focus_moves = false;
    os.app_focus.set(AppFocus::Secure);
    let r = actuate(&os, &ra(Action::TypeText("hunter2".into()), Some(2)), None);
    assert!(
        matches!(r.delivery, Delivery::NotPerformed(_) | Delivery::Refused(_)),
        "{:?}",
        r.delivery
    );
    assert!(os.posted().is_empty());
}

// ---------------------------------------------------------------------------
// The selection is read AFTER the field was focused (a Chromium text box has no
// AXSelectedTextRange before), and an unreadable range on an EMPTY field is "nothing selected".
// ---------------------------------------------------------------------------

fn field_with_unread_selection(focused: bool) -> FakeOs {
    let mut f = text_field();
    f.focused = focused;
    f.has_selection = None;
    FakeOs::new(live(f))
}

#[test]
fn typing_into_an_empty_field_with_an_unreadable_selection_types() {
    for focused in [true, false] {
        let os = field_with_unread_selection(focused);
        *os.value.borrow_mut() = Some(String::new());
        let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
        assert_eq!(r.delivery, Delivery::Sent, "focused {focused}");
        assert_eq!(os.typed_downs(), vec!["hello".to_string()], "{focused}");
        assert!(
            !os.posted()
                .iter()
                .any(|e| matches!(e.kind, RawEvent::Key { .. })),
            "an empty field has nothing to collapse"
        );
    }
}

#[test]
fn an_unreadable_selection_in_a_field_with_text_still_refuses_after_the_focus_read() {
    // Typing over a selection nobody saw would replace the user's text.
    for text in ["draft", " ", "a"] {
        let os = field_with_unread_selection(false);
        *os.value.borrow_mut() = Some(text.to_string());
        os.selection_after_focus.set(None);
        let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::AttributeUnsupported),
            "value {text:?}"
        );
        assert!(os.posted().is_empty(), "value {text:?}");
    }
}

#[test]
fn an_unreadable_selection_and_an_unreadable_value_refuse() {
    // Not knowing whether the field is empty is not knowing whether there is a selection.
    let os = field_with_unread_selection(false);
    *os.value.borrow_mut() = None;
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert!(os.posted().is_empty());
}

#[test]
fn the_selection_is_read_after_the_field_was_focused_and_before_the_first_event() {
    let os = field_with_unread_selection(false);
    *os.value.borrow_mut() = Some("draft".into());
    os.selection_after_focus.set(Some(false));
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "calls {:?}", os.calls());
    let calls = os.calls();
    let focus = calls
        .iter()
        .position(|c| matches!(c, Call::Focus(_)))
        .expect("focused");
    let sel = calls
        .iter()
        .position(|c| matches!(c, Call::HasSelection(NodeId(2))))
        .expect("the selection was read through the OS seam");
    let post = calls
        .iter()
        .position(|c| matches!(c, Call::Post(_)))
        .expect("posted");
    assert!(focus < sel && sel < post, "order: {calls:?}");
    assert_eq!(os.typed_downs(), vec!["hi".to_string()]);
}

#[test]
fn a_selection_found_after_the_focus_is_collapsed_before_typing() {
    let os = field_with_unread_selection(false);
    *os.value.borrow_mut() = Some("draft".into());
    os.selection_after_focus.set(Some(true));
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "calls {:?}", os.calls());
    let kinds: Vec<RawEvent> = os.posted().into_iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds.first(),
        Some(&RawEvent::Key {
            code: 124,
            down: true,
            flags: 0
        }),
        "right arrow first: {kinds:?}"
    );
    assert_eq!(os.typed_downs(), vec!["hi".to_string()]);
}

#[test]
fn a_selection_that_was_read_before_is_not_read_again() {
    for known in [Some(false), Some(true)] {
        let mut f = text_field();
        f.focused = false;
        f.has_selection = known;
        let os = FakeOs::new(live(f));
        let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
        assert_eq!(r.delivery, Delivery::Sent, "{known:?}");
        assert!(
            !os.calls()
                .iter()
                .any(|c| matches!(c, Call::HasSelection(_))),
            "{known:?}: a known selection costs no second read"
        );
    }
}

#[test]
fn a_secure_field_with_an_unreadable_selection_is_still_refused_as_secure() {
    let mut f = text_field();
    f.role = "AXSecureTextField".into();
    f.has_selection = None;
    let os = FakeOs::new(live(f));
    *os.value.borrow_mut() = Some(String::new());
    let r = actuate(&os, &ra(Action::TypeText("pw".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(os.posted().is_empty());
}

// ---------------------------------------------------------------------------
// Click-to-focus fallback. A `type @N` whose focus never lands (Chromium/WebView2 ignore
// AXFocused on a rich-text box) clicks the field's frame centre through the HID tap (the same point
// guard as every click), polls the focus again, re-checks secure, and only then types.
// ---------------------------------------------------------------------------

/// The posted events as one word each, to assert an order.
fn tags(os: &FakeOs) -> Vec<&'static str> {
    os.posted()
        .into_iter()
        .map(|e| match e.kind {
            RawEvent::Mouse { kind, .. } => match kind {
                MouseKind::Move => "move",
                MouseKind::Down => "down",
                MouseKind::Up => "up",
                MouseKind::Drag => "drag",
                MouseKind::Restore => "restore",
            },
            RawEvent::Unicode { .. } => "text",
            RawEvent::Key { .. } => "key",
            RawEvent::HidScroll { .. } => "hidscroll",
            RawEvent::Wheel { .. } => "wheel",
        })
        .collect()
}

/// An unfocused text field (centre 300,220) whose `ax_focus` "succeeds" and moves nothing, as a
/// Chromium rich-text box does. A click on it gives it the focus.
fn stubborn_field_os() -> FakeOs {
    let mut f = text_field();
    f.focused = false;
    f.frame = Some(frame(100.0, 200.0, 400.0, 40.0));
    let mut os = FakeOs::new(live(f));
    os.ax_focus_moves = false;
    os.click_focus.set(Some(AppFocus::Target));
    os
}

fn type_hello() -> ResolvedAction {
    ra(Action::TypeText("hello".into()), Some(2))
}

#[test]
fn a_focus_that_never_lands_is_clicked_at_the_frame_centre_and_then_typed() {
    let os = stubborn_field_os();
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Sent, "calls {:?}", os.calls());
    assert_eq!(os.typed_downs(), vec!["hello".to_string()]);
    assert_eq!(
        tags(&os),
        vec!["move", "down", "up", "restore", "text", "text"],
        "click, put the pointer back, then type"
    );
    let pts: Vec<(f64, f64)> = mouse_events(&os)
        .into_iter()
        .filter(|e| e.0 != MouseKind::Restore)
        .map(|e| e.3)
        .collect();
    assert_eq!(pts, vec![(300.0, 220.0); 3]);
    // The click comes after the whole 300 ms first poll, never instead of it.
    let calls = os.calls();
    let first_post = calls
        .iter()
        .position(|c| matches!(c, Call::Post(_)))
        .expect("posted");
    let waited: u64 = sleeps_in(&calls[..first_post]).iter().sum();
    assert!(
        (250..=300).contains(&waited),
        "waited {waited} ms before the click"
    );
    // The same point guard as a click: the element under the point was looked up before the press.
    let at = calls
        .iter()
        .position(|c| *c == Call::ElementAt)
        .expect("cover check");
    assert!(at < first_post, "{calls:?}");
}

#[test]
fn after_the_click_the_focus_is_polled_again_in_25_ms_steps() {
    let os = stubborn_field_os();
    os.click_focus_lag.set(4);
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Sent, "calls {:?}", os.calls());
    // Posts in order: move, down, up, restore (the 4th), then the text (the 5th).
    let calls = os.calls();
    let post_at = |n: usize| {
        calls
            .iter()
            .enumerate()
            .filter(|(_, c)| matches!(c, Call::Post(_)))
            .nth(n)
            .map(|(i, _)| i)
            .expect("post present")
    };
    let waits = sleeps_in(&calls[post_at(3)..post_at(4)]);
    assert!(
        !waits.is_empty() && waits.iter().all(|ms| *ms == 25),
        "{waits:?}"
    );
    assert!(waits.iter().sum::<u64>() <= 300, "{waits:?}");
}

#[test]
fn a_click_that_does_not_bring_the_focus_ends_uncertain_after_one_click() {
    // A posted click may have landed on something (a button, a link), so the receipt must not read
    // "nothing happened, retry is safe": it is SentUncertain, never retry-safe.
    let os = stubborn_field_os();
    os.click_focus.set(None);
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::SentUncertain);
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::DeliveredUnverified, false)
    );
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
    assert_eq!(
        tags(&os),
        vec!["move", "down", "up", "restore"],
        "one click, never retried"
    );
    assert!(os.typed_downs().is_empty());
    let total: u64 = sleeps_in(&os.calls()).iter().sum();
    assert!(total <= 700, "two bounded polls, not {total} ms");
}

#[test]
fn a_click_that_late_lands_after_the_second_poll_is_too_late() {
    let os = stubborn_field_os();
    os.click_focus_lag.set(100);
    let r = actuate(&os, &type_hello(), None);
    // The click was posted, so the failure is uncertain, not retry-safe.
    assert_eq!(r.delivery, Delivery::SentUncertain);
    assert!(os.typed_downs().is_empty());
}

#[test]
fn a_covered_field_is_never_clicked_and_stays_refused_as_covered() {
    for at in [Some(TARGET_PID + 5), None] {
        let mut os = stubborn_field_os();
        os.at_point = at;
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(
            r.delivery,
            Delivery::Refused(RefuseReason::Covered),
            "{at:?}"
        );
        assert!(os.posted().is_empty(), "{at:?}: {:?}", os.posted());
    }
}

#[test]
fn a_click_that_lands_the_focus_on_a_secure_field_refuses_as_secure_and_types_nothing() {
    for lag in [0, 3] {
        let os = stubborn_field_os();
        os.click_focus.set(Some(AppFocus::Secure));
        os.click_focus_lag.set(lag);
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(
            r.delivery,
            Delivery::Refused(RefuseReason::SecureField),
            "lag {lag}"
        );
        assert!(os.typed_downs().is_empty(), "lag {lag}");
        assert!(
            !tags(&os).contains(&"text"),
            "nothing typed after the click: {:?}",
            tags(&os)
        );
    }
}

#[test]
fn a_secure_field_is_refused_before_any_click() {
    // The field itself is secure: the first look refuses, no click is wasted on it.
    let mut os = stubborn_field_os();
    os.secure_focus = true;
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(os.posted().is_empty());
}

#[test]
fn a_field_with_no_frame_or_a_degenerate_one_is_not_clicked_and_stays_not_performed() {
    for f in [
        None,
        Some(frame(10.0, 10.0, 0.0, 0.0)),
        Some(frame(10.0, 10.0, 0.0, 30.0)),
    ] {
        let mut t = text_field();
        t.focused = false;
        t.frame = f;
        let mut os = FakeOs::new(live(t));
        os.ax_focus_moves = false;
        os.click_focus.set(Some(AppFocus::Target));
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::AttributeUnsupported),
            "{f:?}"
        );
        assert!(os.posted().is_empty(), "{f:?}");
    }
}

#[test]
fn a_focus_that_lands_in_time_is_never_clicked() {
    let mut os = stubborn_field_os();
    os.ax_focus_moves = true;
    os.focus_lag.set(3); // Chromium reports the focus a few polls late
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert!(!tags(&os).contains(&"down"), "{:?}", tags(&os));
}

#[test]
fn the_click_fallback_also_serves_a_field_whose_selection_could_not_be_read() {
    let mut f = text_field();
    f.focused = false;
    f.has_selection = None;
    f.frame = Some(frame(100.0, 200.0, 400.0, 40.0));
    let mut os = FakeOs::new(live(f));
    os.ax_focus_moves = false;
    os.click_focus.set(Some(AppFocus::Target));
    *os.value.borrow_mut() = Some(String::new());
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Sent, "calls {:?}", os.calls());
    assert_eq!(
        tags(&os),
        vec!["move", "down", "up", "restore", "text", "text"]
    );
    assert_eq!(os.typed_downs(), vec!["hello".to_string()]);
}

// ---------------------------------------------------------------------------
// The target app is brought to the front before `type` / `key` when it is not (the HUD, which is
// Atlas's own window, can be the key window). Never Atlas itself, never for a refused act.
// ---------------------------------------------------------------------------

fn first_index(calls: &[Call], f: impl Fn(&Call) -> bool) -> usize {
    calls.iter().position(f).expect("call present")
}

#[test]
fn typing_activates_the_target_app_before_focusing_or_posting_when_another_app_is_in_front() {
    for front in [Some(77), Some(OWN_PID), None] {
        let os = unfocused_field_os();
        os.frontmost.set(front);
        let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
        assert_eq!(r.delivery, Delivery::Sent, "{front:?}: {:?}", os.calls());
        let calls = os.calls();
        assert_eq!(
            calls
                .iter()
                .filter(|c| matches!(c, Call::Activate(_)))
                .count(),
            1,
            "{front:?}"
        );
        let act = first_index(&calls, |c| *c == Call::Activate(TARGET_PID));
        assert!(
            act < first_index(&calls, |c| matches!(c, Call::Focus(_))),
            "{calls:?}"
        );
        assert!(
            act < first_index(&calls, |c| matches!(c, Call::Post(_))),
            "{calls:?}"
        );
    }
}

#[test]
fn typing_into_an_unread_selection_field_activates_too() {
    let os = field_with_unread_selection(false);
    os.frontmost.set(Some(77));
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    let calls = os.calls();
    assert!(
        first_index(&calls, |c| *c == Call::Activate(TARGET_PID))
            < first_index(&calls, |c| matches!(c, Call::Post(_)))
    );
}

#[test]
fn a_key_activates_the_target_app_before_the_first_key_event() {
    // With a target element, and without one.
    let os = focused_button_os();
    os.frontmost.set(Some(77));
    let r = actuate(&os, &ra(Action::Key(combo("return")), Some(3)), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    let calls = os.calls();
    assert!(
        first_index(&calls, |c| *c == Call::Activate(TARGET_PID))
            < first_index(&calls, |c| matches!(c, Call::Post(_))),
        "{calls:?}"
    );

    let os = button_os();
    os.frontmost.set(Some(OWN_PID));
    let r = actuate(&os, &ra(Action::Key(combo("tab")), None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    let calls = os.calls();
    assert!(
        first_index(&calls, |c| *c == Call::Activate(TARGET_PID))
            < first_index(&calls, |c| matches!(c, Call::Post(_))),
        "{calls:?}"
    );
}

#[test]
fn an_app_that_is_already_in_front_is_not_activated() {
    let os = unfocused_field_os();
    actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    let os2 = focused_button_os();
    actuate(&os2, &ra(Action::Key(combo("return")), Some(3)), None);
    let os3 = button_os();
    actuate(&os3, &ra(Action::Key(combo("tab")), None), None);
    for o in [&os, &os2, &os3] {
        assert!(
            !o.calls().iter().any(|c| matches!(c, Call::Activate(_))),
            "{:?}",
            o.calls()
        );
    }
}

#[test]
fn an_activation_that_fails_does_not_stop_the_act() {
    let os = unfocused_field_os();
    os.frontmost.set(Some(77));
    os.activate_code.set(1);
    let r = actuate(&os, &ra(Action::TypeText("hello".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "best effort: {:?}", os.calls());
    assert_eq!(os.typed_downs(), vec!["hello".to_string()]);
}

#[test]
fn a_refused_act_does_not_activate_anything() {
    // secure focus
    let mut os = unfocused_field_os();
    os.frontmost.set(Some(77));
    os.secure_focus = true;
    assert_eq!(
        actuate(&os, &ra(Action::TypeText("pw".into()), Some(2)), None).delivery,
        Delivery::Refused(RefuseReason::SecureField)
    );
    let mut os2 = button_os();
    os2.frontmost.set(Some(77));
    os2.secure_focus = true;
    assert_eq!(
        actuate(&os2, &ra(Action::Key(combo("tab")), None), None).delivery,
        Delivery::Refused(RefuseReason::SecureField)
    );
    // kill switch
    let os3 = unfocused_field_os();
    os3.frontmost.set(Some(77));
    os3.refuse.set(Some(RefuseReason::UserActive));
    actuate(&os3, &ra(Action::TypeText("x".into()), Some(2)), None);
    // a secure target
    let mut f = text_field();
    f.role = "AXSecureTextField".into();
    let os4 = FakeOs::new(live(f));
    os4.frontmost.set(Some(77));
    actuate(&os4, &ra(Action::TypeText("x".into()), Some(2)), None);
    // an unknown key
    let os5 = button_os();
    os5.frontmost.set(Some(77));
    actuate(&os5, &ra(Action::Key(combo("nope")), None), None);
    for o in [&os, &os2, &os3, &os4, &os5] {
        assert!(
            !o.calls().iter().any(|c| matches!(c, Call::Activate(_))),
            "{:?}",
            o.calls()
        );
    }
}

#[test]
fn atlas_itself_is_never_activated() {
    let os = button_os();
    os.frontmost.set(Some(77));
    for action in [Action::TypeText("x".into()), Action::Key(combo("tab"))] {
        let own = ResolvedAction {
            action,
            target: None,
            pid: OWN_PID,
            bundle_id: "io.github.xyrod6.atlas".into(),
        };
        assert_eq!(
            actuate(&os, &own, None).delivery,
            Delivery::Refused(RefuseReason::OwnProcess)
        );
    }
    assert!(!os.calls().iter().any(|c| matches!(c, Call::Activate(_))));
}

#[test]
fn only_type_and_key_activate() {
    // Press / set value / menu acts have their own routes and activate nothing.
    for (action, os) in [
        (Action::Press, button_os()),
        (Action::SetValue("x".into()), field_os()),
        (Action::ShowMenu, button_os()),
    ] {
        os.frontmost.set(Some(77));
        actuate(&os, &ra(action.clone(), Some(2)), None);
        assert!(
            !os.calls().iter().any(|c| matches!(c, Call::Activate(_))),
            "{action:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// `click @N` (`Action::Press`) on a text field / area / combo box with no `press` action
// falls back to a coordinate click at the frame centre, instead of `ActionUnsupported`.
// ---------------------------------------------------------------------------

fn text_with_frame(role: &str, actions: &[&str]) -> TargetFacts {
    let mut f = facts(role, actions);
    f.frame = Some(frame(10.0, 20.0, 200.0, 40.0));
    f
}

#[test]
fn a_press_on_a_text_field_without_a_press_action_clicks_the_frame_centre() {
    for role in ["AXTextField", "AXTextArea", "AXComboBox"] {
        for actions in [&[][..], &["confirm"][..], &["menu"][..]] {
            let f = text_with_frame(role, actions);
            assert_eq!(
                choose_mechanism(&Action::Press, Some(&f)),
                Ok(Mechanism::PostClick {
                    x: 110.0,
                    y: 40.0,
                    button: MouseButton::Left,
                    count: 1
                }),
                "{role} {actions:?}"
            );
        }
    }
}

#[test]
fn a_press_action_is_still_preferred_on_a_text_field() {
    let f = text_with_frame("AXTextField", &["press"]);
    assert_eq!(
        choose_mechanism(&Action::Press, Some(&f)),
        Ok(Mechanism::AxPress)
    );
}

#[test]
fn the_press_click_fallback_is_for_any_framed_element_without_a_press_action() {
    // Chrome / Electron tables are full of framed elements that report no `AXPress` (static text,
    // groups, images): a person clicks them, so `click @N` clicks the frame centre, behind the same
    // guards (point guard, `hit_within`, secure checks) as the text-box fallback.
    for (role, settable) in [
        ("AXButton", false),
        ("AXStaticText", false),
        ("AXGroup", false),
        ("AXGroup", true),
        ("AXImage", false),
        // `AXWebArea` is not in this list: a container is never clicked at its centre (see the tests of that below).
        ("AXSlider", true),
        ("AXLink", false),
    ] {
        let mut f = text_with_frame(role, &[]);
        f.settable = settable;
        assert_eq!(
            choose_mechanism(&Action::Press, Some(&f)),
            Ok(Mechanism::PostClick {
                x: 110.0,
                y: 40.0,
                button: MouseButton::Left,
                count: 1
            }),
            "{role} settable {settable}"
        );
    }
}

#[test]
fn a_press_action_still_wins_over_the_click_fallback_on_any_element() {
    for role in ["AXButton", "AXStaticText", "AXGroup", "AXLink"] {
        let f = text_with_frame(role, &["press"]);
        assert_eq!(
            choose_mechanism(&Action::Press, Some(&f)),
            Ok(Mechanism::AxPress),
            "{role}"
        );
    }
}

#[test]
fn an_element_without_a_usable_frame_has_nothing_to_click() {
    for f in [
        None,
        Some(frame(5.0, 5.0, 0.0, 0.0)),
        Some(frame(5.0, 5.0, 10.0, 0.0)),
        Some(frame(f64::NAN, 5.0, 10.0, 10.0)),
    ] {
        let mut t = text_with_frame("AXStaticText", &[]);
        t.frame = f;
        assert_eq!(
            choose_mechanism(&Action::Press, Some(&t)),
            Err(Delivery::NotPerformed(AxErr::ActionUnsupported)),
            "{f:?}"
        );
    }
}

#[test]
fn a_framed_button_without_press_is_clicked_behind_the_guards_and_a_covered_one_is_refused() {
    // Delivered: one HID click at the centre, no AX press.
    let os = FakeOs::new(live(text_with_frame("AXStaticText", &[])));
    os.act_events.borrow_mut().push(e_layout(TARGET_PID, 1));
    let r = actuate(&os, &ra(Action::Press, Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(r.verify, VerifyOutcome::Verified);
    assert_eq!(tags(&os), vec!["move", "down", "up", "restore"]);
    assert!(!os.calls().iter().any(|c| matches!(c, Call::Press(_))));
    let pts: Vec<(f64, f64)> = mouse_events(&os)
        .into_iter()
        .filter(|e| e.0 != MouseKind::Restore)
        .map(|e| e.3)
        .collect();
    assert_eq!(pts, vec![(110.0, 40.0); 3]);

    // Another element of the app is on top of that point (`hit_within` says no): refused, nothing posted.
    let os = FakeOs::new(live(text_with_frame("AXStaticText", &[])));
    os.hit_within.set(Some(false));
    let r = actuate(&os, &ra(Action::Press, Some(2)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.posted().is_empty(), "{:?}", tags(&os));

    // Another app is on top of it: refused, nothing posted.
    let mut os = FakeOs::new(live(text_with_frame("AXGroup", &[])));
    os.at_point = Some(TARGET_PID + 3);
    let r = actuate(&os, &ra(Action::Press, Some(2)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.posted().is_empty());
}

#[test]
fn nothing_is_posted_for_a_secure_element_or_at_a_secure_focus() {
    // A secure element is never clicked by the fallback (the receipt stays `ActionUnsupported`).
    for (role, sub) in [
        ("AXSecureTextField", None),
        ("AXTextField", Some("AXSecureTextField")),
        ("AXGroup", Some("AXSecureTextField")),
    ] {
        let mut f = text_with_frame(role, &[]);
        f.subrole = sub.map(str::to_string);
        let os = FakeOs::new(live(f));
        let r = actuate(&os, &ra(Action::Press, Some(2)), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::ActionUnsupported),
            "{role} {sub:?}"
        );
        assert!(os.posted().is_empty(), "{role} {sub:?}");
    }
    // A secure field has the focus somewhere in the app: refused, nothing posted.
    let mut os = FakeOs::new(live(text_with_frame("AXStaticText", &[])));
    os.secure_focus = true;
    let r = actuate(&os, &ra(Action::Press, Some(2)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(os.posted().is_empty());
}

#[test]
fn the_press_click_fallback_needs_a_usable_frame_and_skips_secure_fields() {
    for f in [
        None,
        Some(frame(5.0, 5.0, 0.0, 0.0)),
        Some(frame(5.0, 5.0, 10.0, 0.0)),
    ] {
        let mut t = text_with_frame("AXTextField", &[]);
        t.frame = f;
        assert_eq!(
            choose_mechanism(&Action::Press, Some(&t)),
            Err(Delivery::NotPerformed(AxErr::ActionUnsupported)),
            "{f:?}"
        );
    }
    let secure_role = text_with_frame("AXSecureTextField", &[]);
    let mut secure_sub = text_with_frame("AXTextField", &[]);
    secure_sub.subrole = Some("AXSecureTextField".into());
    for f in [secure_role, secure_sub] {
        assert_eq!(
            choose_mechanism(&Action::Press, Some(&f)),
            Err(Delivery::NotPerformed(AxErr::ActionUnsupported)),
            "{f:?}"
        );
    }
}

fn press_os(role: &str) -> FakeOs {
    FakeOs::new(live(text_with_frame(role, &[])))
}

#[test]
fn a_press_on_a_text_area_posts_a_hid_click_at_its_centre_and_never_ax_presses() {
    let os = press_os("AXTextArea"); // pointer-posted mode: the fallback is still HID
    os.act_events.borrow_mut().push(e_focus(TARGET_PID, 1));
    let r = actuate(&os, &ra(Action::Press, Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(
        r.verify,
        VerifyOutcome::Verified,
        "the focus event is the evidence"
    );
    assert_eq!(tags(&os), vec!["move", "down", "up", "restore"]);
    let pts: Vec<(f64, f64)> = mouse_events(&os)
        .into_iter()
        .filter(|e| e.0 != MouseKind::Restore)
        .map(|e| e.3)
        .collect();
    assert_eq!(pts, vec![(110.0, 40.0); 3]);
    assert!(!os.calls().iter().any(|c| matches!(c, Call::Press(_))));
}

#[test]
fn a_press_click_fallback_goes_through_the_point_and_secure_guards() {
    let mut os = press_os("AXTextField");
    os.at_point = Some(TARGET_PID + 3);
    let r = actuate(&os, &ra(Action::Press, Some(2)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.posted().is_empty());

    let mut os = press_os("AXTextField");
    os.secure_focus = true;
    let r = actuate(&os, &ra(Action::Press, Some(2)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::SecureField));
    assert!(os.posted().is_empty());
}

#[test]
fn a_press_on_a_button_without_press_and_without_a_frame_still_posts_nothing() {
    // A FRAMED element without `press` is clicked at its centre (see the tests of the Press fallback); one
    // with no frame has no point to click and stays unsupported, with no OS act call.
    let mut f = text_with_frame("AXButton", &[]);
    f.frame = None;
    let os = FakeOs::new(live(f));
    let r = actuate(&os, &ra(Action::Press, Some(2)), None);
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::ActionUnsupported));
    assert!(os.posted().is_empty() && os.act_calls().is_empty());
}

// ---------------------------------------------------------------------------
// For a fast feel and few false "unverified". The wait for evidence is 150 ms
// (`VERIFY_WAIT_MS`) for a click and returns at the first evidence; a key, a scroll and a menu path
// wait up to 400 ms (their effect shows later: Spotlight opening, a page scrolling, a menu bar item),
// also returning at the first evidence. A `Key` is also verified by the app being activated or a window
// appearing in another process (cmd+space opens Spotlight, cmd+tab switches app). The fake clock
// advances only by `sleep_ms`, so `slept_ms` is the wait the actuator chose.
// ---------------------------------------------------------------------------

fn slept_between(os: &FakeOs, lo: u64, hi: u64) -> bool {
    (lo..=hi).contains(&os.slept_ms())
}

#[test]
fn a_click_waits_150_ms_for_evidence_no_longer() {
    assert_eq!(VERIFY_WAIT_MS, 150, "the wait for a click stays 150 ms");
    // Nothing comes: 150 ms (6 polls of 25), then unverified.
    let os = button_os();
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
    assert!(
        slept_between(&os, 150, 150 + VERIFY_POLL_MS),
        "{} ms",
        os.slept_ms()
    );
    // Evidence at 100 ms: seen, and the wait ends there.
    let os = button_os();
    os.event_at(100, e_layout(TARGET_PID, 100));
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(r.verify, VerifyOutcome::Verified);
    assert!(slept_between(&os, 100, 150), "{} ms", os.slept_ms());
    // Evidence at 300 ms is too late for a click (the 400 ms is for keys, scrolls and menus).
    let os = button_os();
    os.event_at(300, e_layout(TARGET_PID, 300));
    let r = actuate(&os, &ra(Action::Press, Some(3)), None);
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
    assert!(
        slept_between(&os, 150, 150 + VERIFY_POLL_MS),
        "{} ms",
        os.slept_ms()
    );
}

fn key_action() -> ResolvedAction {
    ra(Action::Key(combo("tab")), None)
}

fn scroll_action() -> ResolvedAction {
    ra(Action::Scroll { dy: -5 }, Some(4))
}

fn menu_action() -> ResolvedAction {
    ra(
        Action::MenuPath(vec!["File".into(), "New Window".into()]),
        None,
    )
}

#[test]
fn a_key_a_scroll_and_a_menu_path_wait_up_to_400_ms_and_return_at_the_first_evidence() {
    type Case = (&'static str, fn() -> FakeOs, fn() -> ResolvedAction);
    let cases: [Case; 3] = [
        ("key", button_os, key_action),
        ("scroll", scroll_area_os, scroll_action),
        ("menu", button_os, menu_action),
    ];
    for (name, make, action) in cases {
        // Evidence at 300 ms: seen (a 150 ms wait would call it unverified), and the wait ends there.
        let os = make();
        os.event_at(300, e_layout(TARGET_PID, 300));
        let r = actuate(&os, &action(), None);
        assert_eq!(r.delivery, Delivery::Sent, "{name}: {:?}", os.calls());
        assert_eq!(
            r.verify,
            VerifyOutcome::Verified,
            "{name}: {} ms",
            os.slept_ms()
        );
        assert!(slept_between(&os, 300, 399), "{name}: {} ms", os.slept_ms());

        // Nothing comes: 400 ms, then unverified.
        let os = make();
        let r = actuate(&os, &action(), None);
        assert_eq!(r.verify, VerifyOutcome::NoEvidence, "{name}");
        assert!(
            slept_between(&os, 400, 400 + VERIFY_POLL_MS),
            "{name}: {} ms",
            os.slept_ms()
        );

        // Evidence already there (released by the act itself): no waiting at all.
        let os = make();
        os.act_events.borrow_mut().push(e_layout(TARGET_PID, 1));
        let r = actuate(&os, &action(), None);
        assert_eq!(r.verify, VerifyOutcome::Verified, "{name}");
        // Only the pointer's rest before the wheel turns.
        let rest = if name == "scroll" { 15 } else { 0 };
        assert_eq!(
            os.slept_ms(),
            rest,
            "{name}: returned at the first evidence"
        );
    }
}

#[test]
fn a_key_is_verified_by_an_app_activation_or_a_window_of_another_process() {
    // cmd+space: Spotlight is a window of another process. cmd+tab: another app is activated.
    let spotlight = Action::Key(KeyCombo {
        key: "space".into(),
        cmd: true,
        ..Default::default()
    });
    // `e_activated(TARGET_PID, 1)` is not in this list. The action's own app being activated is what
    // Atlas's own `activate_if_behind` emits, so it proves nothing about the key (see the tests of that below).
    for e in [
        e_activated(TARGET_PID + 1, 1),
        DeskEvent::WindowCreated {
            pid: TARGET_PID + 1,
            at_ms: 1,
        },
    ] {
        assert_eq!(
            verify_effect(&spotlight, &obs(None, None, vec![e.clone()]), TARGET_PID),
            VerifyOutcome::Verified,
            "{e:?}"
        );
    }
    assert_eq!(
        verify_effect(&spotlight, &obs(None, None, vec![]), TARGET_PID),
        VerifyOutcome::NoEvidence
    );
    // Through the actuator, with the evidence arriving late.
    let os = button_os();
    os.event_at(200, e_activated(TARGET_PID + 1, 200));
    let r = actuate(&os, &ra(Action::Key(combo("space")), None), None);
    assert_eq!(r.verify, VerifyOutcome::Verified, "{} ms", os.slept_ms());
}

#[test]
fn an_activation_or_another_process_is_still_no_evidence_for_a_press() {
    // Guard: only a `Key` gets the wider evidence.
    for e in [
        e_activated(TARGET_PID, 1),
        e_activated(TARGET_PID + 1, 1),
        DeskEvent::WindowCreated {
            pid: TARGET_PID + 1,
            at_ms: 1,
        },
    ] {
        assert_eq!(
            verify_effect(
                &Action::Press,
                &obs(None, None, vec![e.clone()]),
                TARGET_PID
            ),
            VerifyOutcome::NoEvidence,
            "{e:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// A scroll works like a click: the real pointer moves onto the point, the wheel event is posted through
// the HID tap (`RawEvent::HidScroll`; Chrome ignores a pid-posted one), and the pointer is put back.
// ---------------------------------------------------------------------------

#[test]
fn a_scroll_moves_the_pointer_posts_a_hid_wheel_event_and_restores_the_pointer() {
    let os = scroll_area_os();
    let r = actuate(&os, &ra(Action::Scroll { dy: -5 }, Some(4)), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(tags(&os), vec!["move", "hidscroll", "restore"]);
    let ev = os.posted();
    // 5 pages up = +5 * LINES_PER_PAGE lines.
    assert_eq!(
        ev[1].kind,
        RawEvent::HidScroll {
            x: 300.0,
            y: 300.0,
            dy: 5 * LINES_PER_PAGE
        }
    );
    assert!(matches!(
        ev[0].kind,
        RawEvent::Mouse { x, y, .. } if (x, y) == (300.0, 300.0)
    ));
    assert!(matches!(ev[2].kind, RawEvent::Mouse { .. }));
    assert!(ev.iter().all(|e| e.tag == ATLAS_EVENT_TAG));
    // The pointer needs a moment on the spot before the wheel turns.
    let calls = os.calls();
    let posts: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, c)| matches!(c, Call::Post(_)))
        .map(|(i, _)| i)
        .collect();
    assert!(
        !sleeps_in(&calls[posts[0]..posts[1]]).is_empty(),
        "{calls:?}"
    );
}

#[test]
fn a_scroll_without_a_target_uses_the_window_centre() {
    let mut os = window_os();
    os.window = Some(frame(0.0, 0.0, 800.0, 600.0));
    let r = actuate(&os, &ra(Action::Scroll { dy: 3 }, None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    // 3 pages down = -3 * LINES_PER_PAGE lines.
    assert_eq!(
        os.posted()[1].kind,
        RawEvent::HidScroll {
            x: 400.0,
            y: 300.0,
            dy: -3 * LINES_PER_PAGE
        }
    );
}

#[test]
fn a_covered_or_secure_scroll_moves_nothing() {
    let mut os = scroll_area_os();
    os.at_point = Some(TARGET_PID + 1);
    assert_eq!(
        actuate(&os, &ra(Action::Scroll { dy: -5 }, Some(4)), None).delivery,
        Delivery::Refused(RefuseReason::Covered)
    );
    assert!(os.posted().is_empty());

    let mut os = scroll_area_os();
    os.secure_focus = true;
    assert_eq!(
        actuate(&os, &ra(Action::Scroll { dy: -5 }, Some(4)), None).delivery,
        Delivery::Refused(RefuseReason::SecureField)
    );
    assert!(os.posted().is_empty());

    // No frame at all: still refused, still nothing posted.
    let os = button_os();
    assert_eq!(
        actuate(&os, &ra(Action::Scroll { dy: 2 }, Some(3)), None).delivery,
        Delivery::Refused(RefuseReason::Covered)
    );
    assert!(os.posted().is_empty());
}

#[test]
fn a_kill_between_the_pointer_move_and_the_wheel_still_restores_the_pointer() {
    let os = scroll_area_os();
    os.kill_after_events.set(Some(1));
    let r = actuate(&os, &ra(Action::Scroll { dy: -5 }, Some(4)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert_eq!(tags(&os), vec!["move", "restore"]);
}

#[test]
fn a_refused_post_of_a_scroll_is_not_performed() {
    for fails_after in [0, 1] {
        let mut os = scroll_area_os();
        os.post_fails_after = Some(fails_after);
        let r = actuate(&os, &ra(Action::Scroll { dy: -5 }, Some(4)), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::ApiDisabled),
            "fails after {fails_after}"
        );
        assert!(!tags(&os).contains(&"hidscroll"), "{:?}", tags(&os));
    }
}

// ---------------------------------------------------------------------------
// The focus match. Chromium reports the focus on an inner element of the text box (or the
// box when the planner named a child), so a plain CFEqual refuses real text boxes. The helper is
// pure over `FocusTree`; the macOS side answers it with AXParent / AXRole / editability.
// ---------------------------------------------------------------------------

/// A tree of elements by index. `new` builds a chain: element `i + 1` is the child of element `i`.
struct WpTree {
    parent: Vec<Option<usize>>,
    role: Vec<&'static str>,
    editable: Vec<bool>,
}

impl WpTree {
    fn chain(nodes: &[(&'static str, bool)]) -> WpTree {
        WpTree {
            parent: (0..nodes.len())
                .map(|i| i.checked_sub(1))
                .collect::<Vec<_>>(),
            role: nodes.iter().map(|n| n.0).collect(),
            editable: nodes.iter().map(|n| n.1).collect(),
        }
    }

    /// A new element under `parent`; returns its index.
    fn add(&mut self, parent: usize, role: &'static str, editable: bool) -> usize {
        self.parent.push(Some(parent));
        self.role.push(role);
        self.editable.push(editable);
        self.parent.len() - 1
    }
}

impl FocusTree for WpTree {
    type El = usize;
    fn same(&self, a: &usize, b: &usize) -> bool {
        a == b
    }
    fn parent(&self, el: &usize) -> Option<usize> {
        self.parent.get(*el).copied().flatten()
    }
    fn role(&self, el: &usize) -> String {
        self.role[*el].to_string()
    }
    fn is_editable(&self, el: &usize) -> bool {
        self.editable[*el]
    }
}

/// window(0) > web area(1) > group(2) > text box(3, editable) > static text(4)
fn teams_like() -> WpTree {
    WpTree::chain(&[
        ("AXWindow", false),
        ("AXWebArea", false),
        ("AXGroup", false),
        ("AXTextArea", true),
        ("AXStaticText", false),
    ])
}

#[test]
fn the_focus_steps_is_25() {
    assert_eq!(FOCUS_PARENT_STEPS, 25);
}

#[test]
fn the_target_itself_is_the_focus() {
    let t = teams_like();
    assert!(focus_matches(&t, &3, &3));
}

#[test]
fn a_focus_inside_the_target_text_box_matches() {
    // The planner names the text box; Chromium focuses the paragraph inside it.
    let t = teams_like();
    assert!(focus_matches(&t, &4, &3));
}

#[test]
fn a_target_inside_the_focused_editable_matches() {
    // The planner names the paragraph; the focus is the editable that holds it.
    let t = teams_like();
    assert!(focus_matches(&t, &3, &4));
}

#[test]
fn a_focused_web_area_window_or_plain_group_never_matches_a_target_inside_it() {
    // Keys sent while the web area / window / a non-editable container has the focus trigger page
    // shortcuts instead of typing.
    let t = teams_like();
    for focused in [0usize, 1, 2] {
        assert!(
            !focus_matches(&t, &focused, &4),
            "focus {focused} ({}) must not accept a target inside it",
            t.role[focused]
        );
    }
    // Still refused when the app calls the web area or window editable.
    let mut t = teams_like();
    t.editable[0] = true;
    t.editable[1] = true;
    for focused in [0usize, 1] {
        assert!(!focus_matches(&t, &focused, &4), "editable {focused}");
    }
}

#[test]
fn a_web_area_or_window_target_never_matches_a_focus_inside_it() {
    // Typing "into the page" while an input somewhere in it has the focus is not typing into the
    // page the planner named.
    let t = teams_like();
    for target in [0usize, 1] {
        assert!(
            !focus_matches(&t, &4, &target),
            "target {target} ({})",
            t.role[target]
        );
        assert!(!focus_matches(&t, &3, &target), "target {target}");
    }
}

#[test]
fn an_unrelated_focus_never_matches() {
    let mut t = teams_like();
    let other = t.add(2, "AXTextArea", true); // a second editable in the same page
    assert!(!focus_matches(&t, &other, &3));
    assert!(!focus_matches(&t, &3, &other));
    let search = t.add(0, "AXTextField", true); // a field outside the web area
    assert!(!focus_matches(&t, &search, &3));
    assert!(!focus_matches(&t, &search, &4));
}

#[test]
fn the_parent_walk_stops_after_25_steps_both_ways() {
    // top (editable text area) with a long chain of groups below it, then a leaf.
    let build = |depth: usize| {
        let mut nodes: Vec<(&'static str, bool)> = vec![("AXTextArea", true)];
        nodes.extend((0..depth).map(|_| ("AXGroup", false)));
        WpTree::chain(&nodes)
    };
    // `k` parent steps between the two elements.
    let t = build(25);
    assert!(
        focus_matches(&t, &25, &0),
        "focus 25 steps below the target"
    );
    assert!(
        focus_matches(&t, &0, &25),
        "target 25 steps below the focus"
    );
    let t = build(26);
    assert!(!focus_matches(&t, &26, &0), "26 steps is one too many");
    assert!(!focus_matches(&t, &0, &26), "26 steps is one too many");
}

#[test]
fn a_broken_or_cyclic_parent_chain_does_not_match_and_terminates() {
    let mut t = teams_like();
    t.parent[3] = None; // the text box lost its parent link mid-chain
    assert!(!focus_matches(&t, &4, &2));

    let mut t = teams_like();
    t.parent[1] = Some(2);
    t.parent[2] = Some(1); // a cycle that never reaches the target
    t.parent[3] = Some(2);
    assert!(!focus_matches(&t, &1, &4));
    assert!(!focus_matches(&t, &4, &1));
}

// ---------------------------------------------------------------------------
// A focus inside the target only stands for it when the
// target is itself an editable; a link or button inside a plain container is not a text box.
// ---------------------------------------------------------------------------

#[test]
fn a_focused_link_inside_a_non_editable_container_target_never_matches() {
    // Keys sent while a link has the focus fire page shortcuts (Enter follows it), so the planner
    // naming the group/row/list that holds the link is not "typing into the focus".
    for container in ["AXGroup", "AXRow", "AXList"] {
        for leaf in ["AXLink", "AXButton", "AXStaticText"] {
            let mut t = WpTree::chain(&[
                ("AXWindow", false),
                ("AXWebArea", false),
                (container, false),
            ]);
            let focused = t.add(2, leaf, false);
            assert!(
                !focus_matches(&t, &focused, &2),
                "{leaf} inside a plain {container} must not match the container target"
            );
        }
    }
}

#[test]
fn a_target_whose_role_cannot_be_read_never_matches_a_focus_inside_it() {
    // An unreadable role reads as "" and an unreadable editability as false: fail closed.
    let mut t = WpTree::chain(&[("AXWindow", false), ("AXWebArea", false), ("", false)]);
    let focused = t.add(2, "AXLink", false);
    assert!(!focus_matches(&t, &focused, &2));
}

// ---------------------------------------------------------------------------
// A kill that lands inside an OS call (activation, a focus read) is honoured before
// the next act: no focus call, no key, no text, no pointer event.
// ---------------------------------------------------------------------------

#[test]
fn a_kill_raised_inside_the_activation_leaves_nothing_posted_or_focused() {
    let kill = || Some(RefuseReason::UserActive);
    // Typing into a field that needs the focus: not even `ax_focus` may run.
    let os = unfocused_field_os();
    os.frontmost.set(Some(77));
    os.kill_on_activate.set(kill());
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.posted().is_empty(), "{:?}", os.posted());
    assert!(
        !os.calls().iter().any(|c| matches!(c, Call::Focus(_))),
        "no ax_focus after the kill: {:?}",
        os.calls()
    );
    // Typing into the field whose selection was not readable (the other typing route).
    let os = field_with_unread_selection(false);
    os.frontmost.set(Some(77));
    os.kill_on_activate.set(kill());
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.posted().is_empty());
    assert!(!os.calls().iter().any(|c| matches!(c, Call::Focus(_))));
    // Typing into a field that already has the focus.
    let os = field_os();
    os.frontmost.set(Some(77));
    os.kill_on_activate.set(kill());
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.posted().is_empty());
}

#[test]
fn a_kill_raised_inside_the_activation_posts_no_key() {
    // A key aimed at the focused element, and a key with no target.
    for (os, target) in [(focused_button_os(), Some(3)), (button_os(), None)] {
        os.frontmost.set(Some(77));
        os.kill_on_activate.set(Some(RefuseReason::UserActive));
        let r = actuate(&os, &ra(Action::Key(combo("return")), target), None);
        assert_eq!(
            r.delivery,
            Delivery::Refused(RefuseReason::UserActive),
            "{target:?}"
        );
        assert!(os.posted().is_empty(), "{target:?}: {:?}", os.posted());
    }
}

#[test]
fn a_kill_raised_while_the_focus_is_read_stops_typing_before_ax_focus() {
    // Typing: the first focus look is what decides whether `ax_focus` is called.
    let os = unfocused_field_os();
    os.kill_on_focus_is_call
        .set(Some((1, RefuseReason::UserActive)));
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.posted().is_empty());
    assert!(
        !os.calls().iter().any(|c| matches!(c, Call::Focus(_))),
        "{:?}",
        os.calls()
    );
}

#[test]
fn a_kill_raised_while_the_focus_is_read_before_a_key_posts_no_key() {
    // The focus check sits right before the key event, after the activation.
    let os = focused_button_os();
    os.kill_on_focus_is_call
        .set(Some((1, RefuseReason::UserActive)));
    let r = actuate(&os, &ra(Action::Key(combo("return")), Some(3)), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.posted().is_empty(), "{:?}", os.posted());
}

// ---------------------------------------------------------------------------
// The focus waits are bounded by the OS clock (a slow AX read costs real time the
// sum of sleeps does not see) and honour the kill switch on every look and before the click.
// ---------------------------------------------------------------------------

#[test]
fn a_slow_focus_read_ends_the_first_poll_within_the_budget() {
    // Each `focus_is` costs 100 ms of the clock. Summing only the sleeps would allow 13 looks = 1.6 s.
    let mut os = unfocused_field_os(); // no frame: no click fallback
    os.ax_focus_moves = false;
    os.focus_is_cost_ms.set(100);
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert!(os.posted().is_empty());
    let spent = os.clock_ms.get();
    assert!(
        spent <= FOCUS_WAIT_MS + 3 * 100,
        "the focus wait took {spent} ms of the clock, budget {FOCUS_WAIT_MS} ms plus a read or two"
    );
}

#[test]
fn slow_focus_reads_bound_both_polls_around_the_click_fallback() {
    let os = stubborn_field_os();
    os.click_focus.set(None); // the click never brings the focus
    os.focus_is_cost_ms.set(100);
    let _ = actuate(&os, &type_hello(), None);
    assert!(os.typed_downs().is_empty());
    let spent = os.clock_ms.get();
    // Two polls, one click (a few tens of ms of gaps), and a read of slack per poll.
    assert!(
        spent <= 2 * FOCUS_WAIT_MS + 7 * 100,
        "both focus waits took {spent} ms of the clock"
    );
}

#[test]
fn a_kill_in_the_middle_of_the_first_focus_poll_refuses_and_never_moves_the_pointer() {
    let os = stubborn_field_os();
    // The 4th focus look is inside the first poll (look 1 decides to call ax_focus).
    os.kill_on_focus_is_call
        .set(Some((4, RefuseReason::UserActive)));
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(
        os.posted().is_empty(),
        "no pointer Move, no key: {:?}",
        tags(&os)
    );
}

#[test]
fn a_kill_raised_between_the_hit_test_and_the_click_posts_no_pointer_move() {
    // The last check before the first pointer event comes after the element lookups of the point
    // guard, which take time.
    let os = stubborn_field_os();
    os.kill_on_element_at.set(Some(RefuseReason::UserActive));
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.posted().is_empty(), "{:?}", tags(&os));
}

#[test]
fn a_kill_during_the_poll_after_the_click_stops_typing_and_reports_the_click_as_uncertain() {
    let os = stubborn_field_os();
    os.click_focus_lag.set(3); // the focus would land a few looks after the click
    os.kill_after_events.set(Some(4)); // refuse once move, down, up, restore are out
    let r = actuate(&os, &type_hello(), None);
    // The click went out, so this is not a clean "nothing happened".
    assert_eq!(r.delivery, Delivery::SentUncertain);
    assert!(os.typed_downs().is_empty());
    assert_eq!(tags(&os), vec!["move", "down", "up", "restore"]);

    // The same kill when the focus landed at once: still a click behind it, still uncertain.
    let os = stubborn_field_os();
    os.kill_after_events.set(Some(4));
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::SentUncertain, "{:?}", os.calls());
    assert!(os.typed_downs().is_empty());
    assert_eq!(tags(&os), vec!["move", "down", "up", "restore"]);
}

// ---------------------------------------------------------------------------
// When the focus stood for the target by containment (the target is a paragraph in
// the focused editable, or the focus sits inside the target), the selection, the emptiness and the
// echo checks read the element that receives the keys, not the planner's target.
// Seam: `ActOs::key_receiver(n)`, `focused_has_selection()`, `read_focused_value()`.
// ---------------------------------------------------------------------------

/// The planner's target is a paragraph (own selection read: `target_sel`, own value: empty) inside the
/// focused editable, which holds `draft` and answers `focused_sel` for its selection.
fn contained_os(target_sel: Option<bool>, draft: &str, focused_sel: Option<bool>) -> FakeOs {
    let mut f = text_field();
    f.has_selection = target_sel;
    let os = FakeOs::new(live(f));
    os.receiver.set(KeyReceiver::Focused);
    // The focused editable these fixtures describe is a text box, so the receiver check passes.
    os.focused_takes_text.set(true);
    *os.value.borrow_mut() = Some(String::new());
    *os.focused_value.borrow_mut() = Some(draft.to_string());
    os.focused_selection.set(focused_sel);
    os
}

fn first_kinds(os: &FakeOs) -> Vec<RawEvent> {
    os.posted().into_iter().map(|e| e.kind).collect()
}

#[test]
fn a_selection_in_the_focused_editable_is_collapsed_even_when_the_target_paragraph_reads_none() {
    let os = contained_os(Some(false), "draft", Some(true));
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    let kinds = first_kinds(&os);
    assert_eq!(
        kinds.first(),
        Some(&RawEvent::Key {
            code: 124,
            down: true,
            flags: 0
        }),
        "the selection of the receiving editable must not be typed over: {kinds:?}"
    );
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(os.typed_downs(), vec!["hi".to_string()]);
}

#[test]
fn no_collapse_when_only_the_target_paragraph_reads_a_selection_and_the_receiver_has_none() {
    let os = contained_os(Some(true), "draft", Some(false));
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    assert!(
        matches!(first_kinds(&os).first(), Some(RawEvent::Unicode { .. })),
        "the target's own range is not what the keys hit: {:?}",
        first_kinds(&os)
    );
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
}

#[test]
fn an_unreadable_selection_in_a_non_empty_receiving_editable_posts_nothing_even_if_the_target_reads_empty(
) {
    // The paragraph reads "" and no selection, the editable behind it holds a draft and cannot say.
    let os = contained_os(None, "draft", None);
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert!(os.posted().is_empty(), "{:?}", first_kinds(&os));
}

#[test]
fn a_receiving_editable_that_reads_no_selection_is_typed_into_even_if_the_target_reads_text() {
    let os = contained_os(None, "draft", Some(false));
    *os.value.borrow_mut() = Some("a paragraph".into()); // the target's own value is not empty
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(os.typed_downs(), vec!["hi".to_string()]);
}

#[test]
fn the_echo_is_read_from_the_receiving_editable_not_the_target() {
    // The target paragraph's value never changes; the echo shows in the editable. Reading the target
    // would see "no echo" after the first chunk and stop a long text halfway.
    let os = contained_os(Some(false), "", Some(false));
    let r = actuate(&os, &ra(Action::TypeText(LONG45.into()), Some(2)), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        },
        "{:?}",
        os.calls()
    );
    assert_eq!(os.typed_downs().len(), 3, "all chunks typed");
    assert_eq!(os.focused_value.borrow().as_deref(), Some(LONG45));
}

// ---------------------------------------------------------------------------
// The click-to-focus fallback is honest, aimed, and does not insert mid-draft.
// Seam: `ActOs::hit_within(x, y, n)`.
// ---------------------------------------------------------------------------

#[test]
fn a_click_into_a_field_whose_centre_is_covered_by_something_else_of_the_same_app_is_refused() {
    // A sticky toolbar or popup of the same process is over the field: the pid-level point guard
    // passes, the element at the point is not the target nor inside it.
    let os = stubborn_field_os();
    os.hit_within.set(Some(false));
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.posted().is_empty(), "{:?}", tags(&os));
    assert!(os.typed_downs().is_empty());
}

#[test]
fn a_hit_on_the_target_or_inside_it_is_clicked() {
    let os = stubborn_field_os();
    os.hit_within.set(Some(true));
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert!(tags(&os).contains(&"down"));
}

fn stubborn_os_with(role: &str, value: Option<&str>) -> FakeOs {
    let mut f = text_field();
    f.role = role.into();
    f.focused = false;
    f.frame = Some(frame(100.0, 200.0, 400.0, 40.0));
    let mut os = FakeOs::new(live(f));
    os.ax_focus_moves = false;
    os.click_focus.set(Some(AppFocus::Target));
    *os.value.borrow_mut() = value.map(str::to_string);
    os
}

/// After a click the caret sits where the click landed. Typing into a field that may hold text has to
/// either put the caret at the end first (Cmd+Down, in a text area and in a field alike) or refuse: it
/// must never insert into the middle of a draft.
fn assert_caret_at_end_or_refused(os: &FakeOs, r: &Actuation, what: &str) {
    const CMD: u64 = 0x10_0000;
    let kinds = first_kinds(os);
    let Some(first_text) = kinds
        .iter()
        .position(|k| matches!(k, RawEvent::Unicode { .. }))
    else {
        assert_ne!(r.delivery, Delivery::Sent, "{what}: nothing typed yet Sent");
        return;
    };
    let moved = kinds[..first_text].iter().any(|k| match k {
        RawEvent::Key {
            code,
            down: true,
            flags,
        } => {
            // Cmd+Down (moveToEndOfDocument:) ends the text in every Cocoa and Chromium box, one
            // line or many. End (119) is scrollToEndOfDocument: on macOS and leaves the caret in
            // place; Cmd+Right only ends the current line.
            *code == 125 && flags & CMD != 0
        }
        _ => false,
    });
    assert!(
        moved,
        "{what}: text typed after a click with no caret-to-end key first: {kinds:?}"
    );
}

#[test]
fn text_typed_after_a_click_into_a_draft_goes_at_the_end_or_is_refused() {
    for role in ["AXTextArea", "AXTextField"] {
        for value in [Some("an unsent draft"), None] {
            let os = stubborn_os_with(role, value);
            let r = actuate(&os, &type_hello(), None);
            assert_caret_at_end_or_refused(&os, &r, &format!("{role} value {value:?}"));
        }
    }
}

#[test]
fn an_ax_focus_that_says_unsupported_or_failed_falls_through_to_the_guarded_click() {
    // WebView2 answers AXFocused with -25205 (AttributeUnsupported) or -25200 (Failure): that is
    // "this box cannot take AXFocused", not "no way to focus it", so the click fallback runs.
    for code in [-25205, -25200] {
        let mut os = stubborn_field_os(); // has a frame; a click gives it the focus
        os.focus = code;
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(r.delivery, Delivery::Sent, "code {code}: {:?}", os.calls());
        assert_eq!(
            tags(&os),
            vec!["move", "down", "up", "restore", "text", "text"],
            "code {code}"
        );
        assert_eq!(os.typed_downs(), vec!["hello".to_string()], "code {code}");
    }
}

/// The click fallback is for text boxes only. A `type` aimed at a button or link
/// (an off-by-one @N) must never click it: `type` is safe-class, so the click would press "Send" or
/// "Delete" with no confirmation.
#[test]
fn a_type_aimed_at_a_button_never_clicks_it() {
    for (role, code, moves) in [
        ("AXButton", 0, false),
        ("AXButton", -25205, false),
        ("AXLink", -25200, false),
        ("AXButton", 0, true),
    ] {
        let mut f = text_field();
        f.role = role.into();
        f.settable = false;
        f.actions = vec!["press".into()];
        f.focused = false;
        f.frame = Some(frame(100.0, 200.0, 400.0, 40.0));
        let mut os = FakeOs::new(live(f));
        os.ax_focus_moves = moves;
        os.focus = code;
        os.click_focus.set(Some(AppFocus::Target));
        let _ = actuate(&os, &type_hello(), None);
        assert!(
            mouse_events(&os).is_empty(),
            "{role} code {code}: a type clicked a non-text element: {:?}",
            os.calls()
        );
        if !moves {
            assert!(
                os.typed_downs().is_empty(),
                "{role} code {code}: typed with the focus elsewhere"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// What counts as "a text box" for the click fallback, the receipt when it is skipped, and the caret
// key in a combo box.
// API: `AxErr::NotATextBox` (wire code `not_performed_not_a_text_box`, see runtime_tests).
// ---------------------------------------------------------------------------

/// An unfocused element of any role whose `ax_focus` moves nothing (a click would give it the focus).
/// It reads back as empty, so a typed text never needs a caret key.
fn unfocused_element_os(
    role: &str,
    actions: &[&str],
    settable: bool,
    has_selection: Option<bool>,
) -> FakeOs {
    let mut f = text_field();
    f.role = role.into();
    f.settable = settable;
    f.actions = actions.iter().map(|s| s.to_string()).collect();
    f.has_selection = has_selection;
    f.focused = false;
    f.frame = Some(frame(100.0, 200.0, 400.0, 40.0));
    let mut os = FakeOs::new(live(f));
    os.ax_focus_moves = false;
    os.click_focus.set(Some(AppFocus::Target));
    *os.value.borrow_mut() = Some(String::new());
    os
}

/// Elements that take no text, as the AX tree reports them: (role, actions, settable, selection).
/// A slider has a settable value and no press action, so "settable and not pressable"
/// is not a text signal; a readable text selection is.
const NON_TEXT_ELEMENTS: [(&str, &[&str], bool, Option<bool>); 8] = [
    ("AXSlider", &["increment", "decrement"], true, None),
    ("AXLevelIndicator", &[], true, None),
    ("AXScrollBar", &[], true, None),
    ("AXValueIndicator", &[], true, None),
    // The range roles are denied by name, whatever the selection read says.
    ("AXSlider", &[], true, Some(false)),
    // "AXSearchField" is a subrole, never a role: a bare element with that role is no text signal.
    ("AXSearchField", &[], false, None),
    ("AXGroup", &[], true, None),
    // A page-level role is never a text box, even when it reports a settable value and a
    // selection (a web page's text selection is not a field).
    ("AXWebArea", &[], true, Some(false)),
];

#[test]
fn a_type_aimed_at_a_value_control_never_clicks_it() {
    // `settable && !pressable` is true for a slider, a stepper, a level indicator and a scroll bar:
    // by that alone a type aimed at one would click its centre with no confirmation.
    for (role, actions, settable, selection) in NON_TEXT_ELEMENTS {
        // The "maybe text" group (settable, unpressable, no selection read) may be a
        // rich-text box and gets the guarded click; its own test is below.
        if !is_definitely_not_text(role, actions, settable) {
            continue;
        }
        for code in [0, -25205, -25200] {
            let mut os = unfocused_element_os(role, actions, settable, selection);
            os.focus = code;
            let r = actuate(&os, &type_hello(), None);
            assert!(
                mouse_events(&os).is_empty(),
                "{role} selection {selection:?} code {code}: a type clicked a value control: {:?}",
                os.calls()
            );
            assert!(
                os.typed_downs().is_empty(),
                "{role} code {code}: typed with the focus elsewhere"
            );
            assert_ne!(r.delivery, Delivery::Sent, "{role} code {code}");
            assert_ne!(r.delivery, Delivery::SentUncertain, "{role} code {code}");
        }
    }
}

#[test]
fn a_type_that_is_not_aimed_at_a_text_box_says_so_and_is_not_the_click_advice() {
    // The planner's legend answers `not_performed_attribute_unsupported` with "click the field's
    // middle": for a button that would press it by pixel. The skipped fallback has its own receipt.
    let mut cases: Vec<(String, FakeOs)> = vec![];
    for (role, code) in [
        ("AXButton", 0),
        ("AXButton", -25205),
        ("AXLink", -25200),
        ("AXCheckBox", 0),
    ] {
        let mut os = unfocused_element_os(role, &["press"], false, None);
        os.focus = code;
        cases.push((format!("{role} code {code}"), os));
    }
    for (role, actions, settable, selection) in NON_TEXT_ELEMENTS {
        // Not the "maybe text" group (it gets the guarded click, tested below).
        if !is_definitely_not_text(role, actions, settable) {
            continue;
        }
        let mut os = unfocused_element_os(role, actions, settable, selection);
        os.focus = -25205;
        cases.push((format!("{role} selection {selection:?}"), os));
    }
    for (what, os) in cases {
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::NotATextBox),
            "{what}: {:?}",
            os.calls()
        );
        assert!(os.posted().is_empty(), "{what}: {:?}", tags(&os));
    }
}

#[test]
fn a_text_box_that_cannot_be_clicked_keeps_the_old_receipt() {
    // Guard: only the "not a text box" skip gets its own code. A text field with no frame to click
    // is still `AttributeUnsupported` (the planner's other way in is its own click X Y).
    let mut f = text_field();
    f.focused = false;
    f.frame = None;
    let mut os = FakeOs::new(live(f));
    os.ax_focus_moves = false;
    os.focus = -25205;
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert!(os.posted().is_empty());
}

#[test]
fn text_boxes_are_still_clicked_into_when_the_focus_never_lands() {
    // Guard: the narrow rule keeps every real text box. A text role is enough whatever the selection
    // read and the settable flag say; a settable element with no press action and a readable selection
    // (a web rich-text box that reports a group role) is a text box by that selection. (A settable
    // `AXWebArea` with a selection is in `NON_TEXT_ELEMENTS`: the page-level role is never a text box.)
    let cases: [(&str, &[&str], bool, Option<bool>); 5] = [
        ("AXTextField", &[], true, Some(false)),
        ("AXTextField", &[], false, None),
        ("AXTextArea", &[], true, None),
        ("AXComboBox", &[], true, Some(false)),
        ("AXGroup", &[], true, Some(false)),
    ];
    for (role, actions, settable, selection) in cases {
        for code in [0, -25205, -25200] {
            let mut os = unfocused_element_os(role, actions, settable, selection);
            os.focus = code;
            let r = actuate(&os, &type_hello(), None);
            assert_eq!(
                r.delivery,
                Delivery::Sent,
                "{role} selection {selection:?} code {code}: {:?}",
                os.calls()
            );
            assert!(
                tags(&os).starts_with(&["move", "down", "up", "restore"]),
                "{role} code {code}: {:?}",
                tags(&os)
            );
            assert_eq!(os.typed_downs(), vec!["hello".to_string()], "{role}");
        }
    }
}

#[test]
fn a_pressable_element_with_a_readable_selection_is_not_clicked() {
    // The selection signal only counts for a settable element with no press action: a settable button
    // is still a button.
    let mut os = unfocused_element_os("AXButton", &["press"], true, Some(false));
    os.focus = -25205;
    let _ = actuate(&os, &type_hello(), None);
    assert!(mouse_events(&os).is_empty(), "{:?}", os.calls());
}

#[test]
fn a_combo_box_gets_no_cmd_down_before_the_text() {
    // Web combo boxes open their list on ArrowDown without looking at the Cmd flag, so the caret-to-end
    // key of the click fallback would open the list instead of moving the caret.
    for (value, code) in [
        (Some("an unsent draft"), 0),
        (Some("an unsent draft"), -25205),
        (None, 0),
    ] {
        let mut os = stubborn_os_with("AXComboBox", value);
        os.focus = code;
        let r = actuate(&os, &type_hello(), None);
        let downs: Vec<_> = first_kinds(&os)
            .into_iter()
            .filter(|k| matches!(k, RawEvent::Key { code: 125, .. }))
            .collect();
        assert!(
            downs.is_empty(),
            "value {value:?}: a Down key reached the combo box: {:?}",
            first_kinds(&os)
        );
        // The field is still clicked into and typed into: only the caret key is skipped.
        assert_eq!(
            r.delivery,
            Delivery::Sent,
            "value {value:?}: {:?}",
            os.calls()
        );
        assert_eq!(os.typed_downs(), vec!["hello".to_string()], "{value:?}");
        assert!(
            tags(&os).starts_with(&["move", "down", "up", "restore"]),
            "value {value:?}: {:?}",
            tags(&os)
        );
    }
}

#[test]
fn the_caret_key_is_still_sent_for_a_text_field_and_a_text_area_after_a_click() {
    // Guard next to the combo box rule: the other text roles keep Cmd+Down.
    for role in ["AXTextArea", "AXTextField"] {
        let os = stubborn_os_with(role, Some("an unsent draft"));
        let _ = actuate(&os, &type_hello(), None);
        assert!(
            first_kinds(&os).iter().any(|k| matches!(
                k,
                RawEvent::Key {
                    code: 125,
                    down: true,
                    ..
                }
            )),
            "{role}: {:?}",
            first_kinds(&os)
        );
    }
}

#[test]
fn the_click_fallback_after_a_failed_ax_focus_keeps_its_guards() {
    // The same fall-through is not a way around the point guard, the hit test or the kill switch.
    let mut os = stubborn_field_os();
    os.focus = -25205;
    os.at_point = Some(TARGET_PID + 5);
    assert_eq!(
        actuate(&os, &type_hello(), None).delivery,
        Delivery::Refused(RefuseReason::Covered)
    );
    assert!(os.posted().is_empty());

    let mut os = stubborn_field_os();
    os.focus = -25200;
    os.hit_within.set(Some(false));
    assert_eq!(
        actuate(&os, &type_hello(), None).delivery,
        Delivery::Refused(RefuseReason::Covered)
    );
    assert!(os.posted().is_empty());

    let mut os = stubborn_field_os();
    os.focus = -25205;
    os.secure_focus = true;
    assert_eq!(
        actuate(&os, &type_hello(), None).delivery,
        Delivery::Refused(RefuseReason::SecureField)
    );
    assert!(os.posted().is_empty());
}

#[test]
fn other_ax_focus_errors_still_end_without_a_click_even_with_a_frame() {
    // -25211 APIDisabled, -25202 InvalidUIElement: the app cannot be driven that way at all. The
    // field has a usable frame, so a refused click here would be a click that should not happen.
    for code in [-25211, -25202] {
        let mut os = stubborn_field_os();
        os.focus = code;
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::AttributeUnsupported),
            "code {code}"
        );
        assert!(os.posted().is_empty(), "code {code}: {:?}", tags(&os));
    }
}

#[test]
fn an_empty_field_after_a_click_needs_no_caret_key() {
    let os = stubborn_os_with("AXTextArea", Some(""));
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(
        tags(&os),
        vec!["move", "down", "up", "restore", "text", "text"]
    );
}

#[test]
fn a_field_focused_by_ax_focus_keeps_its_caret_and_gets_no_end_key() {
    // Guard: the caret move is for the click fallback only; a field the app focused itself keeps
    // the caret where the person left it.
    let os = unfocused_field_os();
    *os.value.borrow_mut() = Some("draft".into());
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(tags(&os), vec!["text", "text"]);
}

// ---------------------------------------------------------------------------
// The real pointer is put back even when the move of a scroll fails.
// ---------------------------------------------------------------------------

#[test]
fn a_scroll_whose_pointer_move_fails_still_asks_for_the_pointer_back() {
    // The move may have taken effect before the OS reported failure.
    let os = scroll_area_os();
    os.post_fail_first.set(true);
    let r = actuate(&os, &ra(Action::Scroll { dy: -5 }, Some(4)), None);
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::ApiDisabled));
    assert_eq!(
        tags(&os),
        vec!["restore"],
        "no wheel event, pointer restored"
    );
}

// ---------------------------------------------------------------------------
// The echo check tolerates what editors rewrite while typing: NBSP for a space, smart quotes
// and dashes for ASCII ones, and zero-width characters. A real change of a letter still fails.
// ---------------------------------------------------------------------------

const ZERO_WIDTH: [char; 5] = ['\u{200B}', '\u{200C}', '\u{200D}', '\u{2060}', '\u{FEFF}'];

#[test]
fn echo_treats_nbsp_and_space_alike() {
    assert!(echo_matches("", "hello\u{a0}world", "hello world"));
    assert!(echo_matches("", "hello world", "hello\u{a0}world"));
    assert!(echo_matches("see", "see\u{a0}you", "\u{a0}you"));
    // An existing NBSP in the value is the same character as a space in the echo.
    assert!(echo_matches("a\u{a0}b", "a b!", "!"));
}

#[test]
fn echo_treats_smart_quotes_and_dashes_like_ascii() {
    assert!(echo_matches("", "don\u{2019}t", "don't"));
    assert!(echo_matches("", "\u{2018}hi\u{2019}", "'hi'"));
    assert!(echo_matches("", "\u{201C}hi\u{201D}", "\"hi\""));
    assert!(echo_matches("", "a\u{2013}b", "a-b"));
    assert!(echo_matches("", "a\u{2014}b", "a-b"));
    // And the other way round: the model typed the smart one, the field shows ASCII.
    assert!(echo_matches("", "don't", "don\u{2019}t"));
    assert!(echo_matches("", "\"hi\"", "\u{201C}hi\u{201D}"));
}

#[test]
fn echo_ignores_zero_width_characters_in_the_echo_and_the_value() {
    for z in ZERO_WIDTH {
        assert!(
            echo_matches("", &format!("hel{z}lo"), "hello"),
            "U+{:04X}",
            z as u32
        );
        assert!(
            echo_matches("", &format!("hello{z}"), "hello"),
            "U+{:04X}",
            z as u32
        );
        assert!(
            echo_matches("", &format!("{z}hello"), "hello"),
            "U+{:04X}",
            z as u32
        );
        // The field already held a zero-width character (an empty Chromium line has one).
        assert!(
            echo_matches(&format!("{z}"), &format!("{z}hello"), "hello"),
            "U+{:04X}",
            z as u32
        );
        // The model typed one: it is not expected to show.
        assert!(
            echo_matches("", "hello", &format!("hel{z}lo")),
            "U+{:04X}",
            z as u32
        );
    }
}

#[test]
fn echo_still_rejects_a_changed_letter_a_missing_char_and_a_real_space_count() {
    assert!(!echo_matches("", "hellp", "hello"));
    assert!(!echo_matches("", "hell", "hello"));
    assert!(!echo_matches("", "helloo", "hello"));
    // One space typed, two in the field.
    assert!(!echo_matches("", "a  b", "a b"));
    // A different quote character is not a different letter, but a letter in a quote's place is.
    assert!(!echo_matches("", "don\u{2019}t", "donxt"));
    // Folding must not turn a mismatching insertion into a match somewhere else.
    assert!(!echo_matches("abc", "abXc\u{a0}", "d"));
    // Typed text that is nothing but zero-width characters shows nothing and proves nothing.
    assert!(!echo_matches("abc", "abc", "\u{200B}"));
}

/// The typed text with some characters swapped for the variants editors produce, chosen by `picks`,
/// and zero-width characters sprinkled in.
fn editor_variant(s: &str, picks: &[u8]) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        let p = picks[i % picks.len()];
        out.push(match (c, p % 3) {
            (' ', 1) => '\u{a0}',
            ('\'', 1) => '\u{2019}',
            ('\'', 2) => '\u{2018}',
            ('"', 1) => '\u{201C}',
            ('"', 2) => '\u{201D}',
            ('-', 1) => '\u{2013}',
            ('-', 2) => '\u{2014}',
            _ => c,
        });
        if p.is_multiple_of(5) {
            out.push(ZERO_WIDTH[(p as usize / 5) % ZERO_WIDTH.len()]);
        }
    }
    out
}

fn split_at_char(s: &str, at: usize) -> (String, String) {
    let n = at.min(s.chars().count());
    (s.chars().take(n).collect(), s.chars().skip(n).collect())
}

proptest! {
    #[test]
    fn echo_of_an_editor_rewritten_variant_matches(
        before in "[a-z ]{0,12}",
        typed in "[a-zA-Z0-9 '\"-]{1,16}",
        at in 0usize..14,
        picks in prop::collection::vec(any::<u8>(), 1..8),
        picks2 in prop::collection::vec(any::<u8>(), 1..8),
    ) {
        // The field shows a rewritten variant of what was typed (and of the text around it).
        let (head, tail) = split_at_char(&before, at);
        let after = format!(
            "{}{}{}",
            editor_variant(&head, &picks2),
            editor_variant(&typed, &picks),
            editor_variant(&tail, &picks2)
        );
        prop_assert!(
            echo_matches(&before, &after, &typed),
            "before {before:?} after {after:?} typed {typed:?}"
        );
    }

    #[test]
    fn a_rewritten_variant_of_the_typed_text_matches_a_plain_echo(
        before in "[a-z ]{0,12}",
        typed in "[a-zA-Z0-9 '\"-]{1,16}",
        at in 0usize..14,
        picks in prop::collection::vec(any::<u8>(), 1..8),
    ) {
        // The other way round: the text handed over is the variant, the field shows plain text.
        let (head, tail) = split_at_char(&before, at);
        let after = format!("{head}{typed}{tail}");
        let said = editor_variant(&typed, &picks);
        prop_assert!(
            echo_matches(&before, &after, &said),
            "before {before:?} after {after:?} typed {said:?}"
        );
    }

    #[test]
    fn a_changed_letter_never_matches_whatever_the_variants(
        before in "[a-z ]{0,12}",
        typed in "[a-z0-9 ]{1,16}",
        at in 0usize..14,
        which in 0usize..16,
        picks in prop::collection::vec(any::<u8>(), 1..8),
    ) {
        let alnum: Vec<usize> = typed
            .chars()
            .enumerate()
            .filter(|(_, c)| c.is_ascii_alphanumeric())
            .map(|(i, _)| i)
            .collect();
        prop_assume!(!alnum.is_empty());
        let idx = alnum[which % alnum.len()];
        let wrong: String = typed
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if i != idx {
                    c
                } else if c == 'z' {
                    'a'
                } else if c == '9' {
                    '0'
                } else {
                    (c as u8 + 1) as char
                }
            })
            .collect();
        let (head, tail) = split_at_char(&before, at);
        let after = format!("{head}{}{tail}", editor_variant(&wrong, &picks));
        prop_assert!(
            !echo_matches(&before, &after, &typed),
            "before {before:?} after {after:?} typed {typed:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// One text-box predicate, and a type never reaches a button.
// API: `pub fn is_text_box(f: &TargetFacts) -> bool` in `actuate.rs`.
// ---------------------------------------------------------------------------

/// Like `unfocused_element_os`, but `ax_focus` really moves the app's focus onto the element (a
/// Chromium button, or a Cocoa one with Full Keyboard Access, takes the focus when asked).
fn focus_taking_element_os(
    role: &str,
    actions: &[&str],
    settable: bool,
    has_selection: Option<bool>,
) -> FakeOs {
    let mut os = unfocused_element_os(role, actions, settable, has_selection);
    os.ax_focus_moves = true;
    os
}

/// Elements that are buttons or links, as the AX tree reports them.
const PRESSABLE_ELEMENTS: [(&str, &[&str], bool, Option<bool>); 4] = [
    ("AXButton", &["press"], false, Some(false)),
    ("AXButton", &["press"], false, None),
    ("AXLink", &["press"], false, None),
    ("AXCheckBox", &["press"], false, Some(false)),
];

/// Nothing at all went out: no key, no text, no click.
fn assert_nothing_posted(os: &FakeOs, what: &str) {
    assert!(os.posted().is_empty(), "{what}: {:?}", tags(os));
}

/// Fields a person types into although they are no text boxes, as a browser and AppKit report them: the parts of a
/// date or a time, a number with arrows, and the whole date.
const TYPED_VALUES: [(&str, &[&str], bool); 5] = [
    ("AXIncrementor", &["increment", "decrement"], true),
    ("AXIncrementor", &["increment", "decrement"], false),
    ("AXDateField", &[], true),
    ("AXTimeField", &["press"], false),
    ("AXDateTimeArea", &[], true),
];

#[test]
fn the_digits_of_a_date_are_typed_one_by_one_once_the_field_has_the_focus() {
    for (role, actions, settable) in TYPED_VALUES {
        for action in [Action::TypeText, Action::ReplaceText] {
            let os = focus_taking_element_os(role, actions, settable, None);
            os.focused_takes_text.set(true);
            let r = actuate(&os, &ra(action("04122027".into()), Some(2)), None);
            assert_eq!(r.delivery, Delivery::Sent, "{role}: {:?}", os.calls());
            let typed = os.typed_downs();
            assert_eq!(typed.len(), 8, "{role}: a part reads one digit per key");
            assert_eq!(typed.concat(), "04122027");
            assert!(mouse_events(&os).is_empty(), "{role}: no click");
        }
    }
}

#[test]
fn a_date_part_passes_the_keyboard_on_to_the_next_and_the_typing_goes_on() {
    let os = focus_taking_element_os("AXIncrementor", &["increment"], true, None);
    os.focused_takes_text.set(true);
    // After the first digit went down and up.
    os.focus_jump_after_events.set(Some((2, AppFocus::Other)));
    let r = actuate(&os, &ra(Action::TypeText("0412".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(os.typed_downs().concat(), "0412");
    // But not into a password field.
    let os = focus_taking_element_os("AXIncrementor", &["increment"], true, None);
    os.focused_takes_text.set(true);
    os.focus_jump_after_events.set(Some((2, AppFocus::Secure)));
    let r = actuate(&os, &ra(Action::TypeText("0412".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::SentUncertain);
    assert_eq!(os.typed_downs(), ["0"]);
}

#[test]
fn nothing_is_typed_into_a_stepper_that_does_not_take_the_keyboard() {
    // The arrows of a native stepper: a click on them would change the value.
    for code in [0, -25205, -25200] {
        let mut os = unfocused_element_os("AXIncrementor", &["increment"], true, None);
        os.focused_takes_text.set(true);
        os.focus = code;
        let r = actuate(&os, &ra(Action::TypeText("12".into()), Some(2)), None);
        assert_nothing_posted(&os, "stepper");
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::AttributeUnsupported),
            "{code}"
        );
    }
    // The keyboard went to something that is no field, or to a password.
    let os = focus_taking_element_os("AXIncrementor", &["increment"], true, None);
    os.focused_takes_text.set(false);
    let r = actuate(&os, &ra(Action::TypeText("12".into()), Some(2)), None);
    assert_nothing_posted(&os, "a button has the keyboard");
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::NotATextBox));
}

#[test]
fn a_number_field_that_reads_a_selection_is_a_text_box() {
    // Chromium reports `<input type=number>` as an incrementor with text in it.
    let os = focus_taking_element_os(
        "AXIncrementor",
        &["increment", "decrement"],
        true,
        Some(false),
    );
    let r = actuate(&os, &ra(Action::TypeText("12".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(os.typed_downs(), ["12"]);
}

#[test]
fn a_type_into_a_button_that_takes_the_focus_posts_nothing_and_says_not_a_text_box() {
    // `focus_matches` accepts focused == target with no editability check, so the focus that
    // lands on a button let the typed space press it with no confirmation. The element that receives
    // the keys must be a text box, else nothing is posted.
    let all = PRESSABLE_ELEMENTS.into_iter().chain(NON_TEXT_ELEMENTS);
    for (role, actions, settable, selection) in all {
        let what = format!("{role} {actions:?} settable {settable} selection {selection:?}");
        let os = focus_taking_element_os(role, actions, settable, selection);
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::NotATextBox),
            "{what}: {:?}",
            os.calls()
        );
        assert_nothing_posted(&os, &what);
        assert!(os.typed_downs().is_empty(), "{what}");
    }
}

#[test]
fn a_type_into_a_button_that_already_has_the_focus_posts_nothing_either() {
    // The same refusal when no `ax_focus` is needed: the app's focus is on the button already.
    for (role, actions, settable, selection) in PRESSABLE_ELEMENTS {
        let what = format!("{role} {actions:?} selection {selection:?}");
        let os = focus_taking_element_os(role, actions, settable, selection);
        os.app_focus.set(AppFocus::Target);
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::NotATextBox),
            "{what}: {:?}",
            os.calls()
        );
        assert_nothing_posted(&os, &what);
    }
}

#[test]
fn a_type_into_a_non_text_target_whose_selection_was_never_read_also_posts_nothing() {
    // `actuate` takes a different road for an unknown selection (type after focusing, read later):
    // the refusal is on that road too. The button here reports no selection and takes the focus.
    let os = focus_taking_element_os("AXButton", &["press"], false, None);
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::NotATextBox));
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
    assert_nothing_posted(&os, "button with no selection read");
}

#[test]
fn a_text_box_that_takes_the_focus_is_still_typed_into() {
    // Guard: the refusal is for non-text receivers only.
    let boxes: [(&str, &[&str], bool, Option<bool>); 5] = [
        ("AXTextField", &[], true, Some(false)),
        ("AXTextField", &[], false, None),
        ("AXTextArea", &[], true, Some(false)),
        ("AXComboBox", &[], true, Some(false)),
        ("AXGroup", &[], true, Some(false)),
    ];
    for (role, actions, settable, selection) in boxes {
        let os = focus_taking_element_os(role, actions, settable, selection);
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(r.delivery, Delivery::Sent, "{role}: {:?}", os.calls());
        assert_eq!(os.typed_downs(), vec!["hello".to_string()], "{role}");
        assert!(mouse_events(&os).is_empty(), "{role}: no click needed");
    }
}

#[test]
fn a_non_text_target_inside_the_focused_editable_is_still_typed_into() {
    // Guard: when the focus stands for the target by containment, the keys go to the app's focused
    // element (an editable, which `focus_matches` already vetted), not to the planner's target. A
    // paragraph of a rich-text box is no text box by its own facts, and must stay typeable.
    let mut f = facts("AXStaticText", &[]);
    f.has_selection = Some(false);
    f.focused = false;
    let os = FakeOs::new(live(f));
    os.receiver.set(KeyReceiver::Focused);
    // The focused editable is a text box (that is why the focus match accepted the paragraph).
    os.focused_takes_text.set(true);
    *os.value.borrow_mut() = Some(String::new());
    *os.focused_value.borrow_mut() = Some(String::new());
    os.focused_selection.set(Some(false));
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(os.focused_value.borrow().as_deref(), Some("hello"));
}

#[test]
fn a_non_text_target_gets_not_a_text_box_for_any_ax_focus_code_not_attribute_unsupported() {
    // A button answering `ax_focus` with a code other than the two "cannot take AXFocused" ones
    // (-25204 cannot-complete, API disabled, invalid element, ...) must not get `AttributeUnsupported`,
    // whose legend says "click the field's middle": the planner would pixel-click the button.
    // A target that is not a text box is `NotATextBox` before the code is looked at.
    let all = PRESSABLE_ELEMENTS.into_iter().chain(NON_TEXT_ELEMENTS);
    for (role, actions, settable, selection) in all {
        for code in [-25204, -25211, -25202, -25201, 1] {
            let what = format!("{role} selection {selection:?} code {code}");
            let mut os = unfocused_element_os(role, actions, settable, selection);
            os.focus = code;
            let r = actuate(&os, &type_hello(), None);
            assert_eq!(
                r.delivery,
                Delivery::NotPerformed(AxErr::NotATextBox),
                "{what}: {:?}",
                os.calls()
            );
            assert_nothing_posted(&os, &what);
        }
    }
}

#[test]
fn a_text_box_keeps_attribute_unsupported_for_those_same_codes() {
    // Guard next to it: only a non-text target changes receipt. A text box that cannot be driven that
    // way is still `AttributeUnsupported` (its recovery is the planner's own click X Y).
    for role in ["AXTextField", "AXTextArea", "AXComboBox"] {
        for code in [-25204, -25211, -25202] {
            let mut os = unfocused_element_os(role, &[], true, Some(false));
            os.focus = code;
            let r = actuate(&os, &type_hello(), None);
            assert_eq!(
                r.delivery,
                Delivery::NotPerformed(AxErr::AttributeUnsupported),
                "{role} code {code}"
            );
            assert_nothing_posted(&os, &format!("{role} code {code}"));
        }
    }
}

/// `is_text_box` input: (role, actions, settable, has_selection).
fn text_facts(
    role: &str,
    actions: &[&str],
    settable: bool,
    has_selection: Option<bool>,
) -> TargetFacts {
    let mut f = facts(role, actions);
    f.settable = settable;
    f.has_selection = has_selection;
    f
}

#[test]
fn the_text_box_predicate_table() {
    // The one predicate behind the Press click fallback, the type click fallback, the
    // refusal and (by role and settable alone) the focus match's editability.
    // (role, actions, settable, has_selection, is a text box)
    type Row = (
        &'static str,
        &'static [&'static str],
        bool,
        Option<bool>,
        bool,
    );
    let table: [Row; 22] = [
        // The three text roles are text boxes whatever else the element says.
        ("AXTextField", &[], false, None, true),
        ("AXTextField", &["confirm"], true, Some(true), true),
        ("AXTextArea", &[], true, None, true),
        ("AXTextArea", &[], false, Some(false), true),
        ("AXComboBox", &[], false, None, true),
        ("AXComboBox", &["press"], true, Some(false), true),
        // Any other role: settable, no press, and a readable text selection.
        ("AXGroup", &[], true, Some(false), true),
        ("AXGroup", &[], true, Some(true), true),
        // ... and none of those three alone is enough.
        ("AXGroup", &[], true, None, false),
        ("AXGroup", &[], false, Some(false), false),
        ("AXGroup", &["press"], true, Some(false), false),
        ("AXButton", &["press"], true, Some(false), false),
        ("AXButton", &["press"], false, None, false),
        ("AXLink", &["press"], false, None, false),
        ("AXCheckBox", &["press"], false, Some(false), false),
        // Value controls are settable and unpressable; the range roles are denied by name.
        ("AXSlider", &["increment", "decrement"], true, None, false),
        ("AXSlider", &[], true, Some(false), false),
        ("AXScrollBar", &[], true, Some(false), false),
        // The page itself is never a text box, nor is a bare search-field "role" (it is a subrole).
        ("AXWebArea", &[], true, Some(false), false),
        ("AXWebArea", &[], true, Some(true), false),
        ("AXSearchField", &[], false, None, false),
        ("", &[], true, Some(false), false),
    ];
    for (role, actions, settable, selection, want) in table {
        assert_eq!(
            is_text_box(&text_facts(role, actions, settable, selection)),
            want,
            "{role:?} {actions:?} settable {settable} selection {selection:?}"
        );
    }
    // A number with arrows is one only with text in it.
    for (selection, want) in [(None, false), (Some(false), true)] {
        let f = text_facts("AXIncrementor", &["increment"], true, selection);
        assert_eq!(is_text_box(&f), want, "{selection:?}");
    }
    for role in ["AXLevelIndicator", "AXValueIndicator"] {
        assert!(
            !is_text_box(&text_facts(role, &[], true, Some(false))),
            "{role}"
        );
    }
}

#[test]
fn every_non_text_element_of_the_fixture_table_fails_the_predicate() {
    // The same table the type tests use: the predicate and the actuation cannot drift apart.
    for (role, actions, settable, selection) in NON_TEXT_ELEMENTS {
        assert!(
            !is_text_box(&text_facts(role, actions, settable, selection)),
            "{role} {actions:?} selection {selection:?}"
        );
    }
}

#[test]
fn a_press_on_a_settable_element_with_a_selection_and_no_press_action_clicks_its_centre() {
    // With the one predicate a web rich-text box that reports a group role (settable, unpressable,
    // readable selection) gets the same click as a field.
    let mut f = text_facts("AXGroup", &[], true, Some(false));
    f.frame = Some(frame(100.0, 200.0, 400.0, 40.0));
    assert_eq!(
        choose_mechanism(&Action::Press, Some(&f)),
        Ok(Mechanism::PostClick {
            x: 300.0,
            y: 220.0,
            button: MouseButton::Left,
            count: 1
        })
    );
}

#[test]
fn a_press_on_a_non_text_element_with_no_press_action_is_clicked_at_its_centre() {
    // The Press click fallback is for any framed element without `press` (a person clicks it), wider
    // than "takes typed text"; its guards are the secure, point and `hit_within` checks. Typing still
    // refuses these elements (`a_type_aimed_at_a_value_control_never_clicks_it`).
    for (role, actions, settable, selection) in NON_TEXT_ELEMENTS {
        // Containers (a whole web page) are never clicked at their centre; other tests pin that.
        if role == "AXWebArea" {
            continue;
        }
        let mut f = text_facts(role, actions, settable, selection);
        f.frame = Some(frame(100.0, 200.0, 400.0, 40.0));
        assert_eq!(
            choose_mechanism(&Action::Press, Some(&f)),
            Ok(Mechanism::PostClick {
                x: 300.0,
                y: 220.0,
                button: MouseButton::Left,
                count: 1
            }),
            "{role} {actions:?} selection {selection:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// The receiver of the keys.
// - With `KeyReceiver::Focused` the element that RECEIVES the keys is the app's focused
//   element, and `focus_matches` only vetted the target. Seam `ActOs::focused_takes_text(&self) ->
//   bool` (default false: fail closed). A `Focused` receiver that does not take text is refused
//   `NotATextBox` with nothing posted. The `Target` receiver never asks it.
// - A settable, unpressable element whose selection reads `None` before the focus (Chromium rich text
//   reporting a group role) is "maybe text": it is focused, and for the `Target` receiver `is_text_box`
//   is re-evaluated with the after-focus `ActOs::has_selection`; refused only when that is still `None`.
// - A target that is DEFINITELY not text (not a text role, and not settable, or pressable, or a
//   range/page role) is refused `NotATextBox` BEFORE `ax_focus`, so the app's focus never moves onto a
//   button that a later `key return` would press.
// - The Press click fallback gets the same `hit_within` check as the type fallback.
// ---------------------------------------------------------------------------

/// "Definitely not text": the element can never take typed text whatever the focus does.
fn is_definitely_not_text(role: &str, actions: &[&str], settable: bool) -> bool {
    !is_text_role(role) && (!settable || actions.contains(&"press") || is_non_text_role(role))
}

#[test]
fn a_focused_receiver_that_is_not_a_text_box_gets_nothing_typed() {
    // The planner's target is an editable (the focus matched by containment), but the element that
    // has the keys is a button inside it whose value reads "": a typed space or newline would press it.
    // Both roads: the target's selection was read at snapshot time, and it was not.
    for target_sel in [Some(false), None] {
        let os = contained_os(target_sel, "", Some(false));
        os.focused_takes_text.set(false);
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::NotATextBox),
            "target selection {target_sel:?}: {:?}",
            os.calls()
        );
        assert_eq!(r.verify, VerifyOutcome::NoEvidence);
        assert_nothing_posted(&os, "focused button");
        assert!(os.typed_downs().is_empty());
        assert!(
            os.focused_takes_text_asked.get() >= 1,
            "the receiver must be checked through ActOs::focused_takes_text"
        );
    }
}

#[test]
fn a_focused_receiver_that_takes_text_is_typed_into() {
    // Guard: the paragraph inside a focused textarea.
    let os = contained_os(Some(false), "", Some(false));
    os.focused_takes_text.set(true);
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(os.focused_value.borrow().as_deref(), Some("hello"));
}

#[test]
fn the_target_receiver_never_asks_whether_the_focused_element_takes_text() {
    // Guard: a text box that has the focus itself is vetted by its own facts; `focused_takes_text` is
    // false here (the trait default) and must not matter.
    let os = field_os();
    assert!(!os.focused_takes_text.get());
    let r = actuate(&os, &ra(Action::TypeText("hi".into()), Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(os.focused_takes_text_asked.get(), 0);
}

#[test]
fn a_group_that_reads_no_selection_before_the_focus_is_typed_into_when_it_reads_one_after() {
    // Chromium rich text reports a settable, unpressable group and no selection until it has the
    // focus. The receiver check must leave it typeable.
    for after in [Some(false), Some(true)] {
        let os = focus_taking_element_os("AXGroup", &[], true, None);
        os.selection_after_focus.set(after);
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(
            r.delivery,
            Delivery::Sent,
            "after-focus selection {after:?}: {:?}",
            os.calls()
        );
        assert!(
            os.calls().contains(&Call::Focus(NodeId(2))),
            "a maybe-text target is focused first: {:?}",
            os.calls()
        );
        assert!(os.calls().contains(&Call::HasSelection(NodeId(2))));
        assert_eq!(os.typed_downs(), vec!["hello".to_string()]);
        assert!(mouse_events(&os).is_empty());
    }
    // The focus already stood on it: no `ax_focus`, the same after-focus read decides.
    let os = unfocused_element_os("AXGroup", &[], true, None);
    os.app_focus.set(AppFocus::Target);
    os.selection_after_focus.set(Some(false));
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert!(!os.calls().iter().any(|c| matches!(c, Call::Focus(_))));
}

#[test]
fn a_group_whose_selection_stays_unreadable_after_the_focus_is_not_a_text_box() {
    // The refusal stays when the after-focus read is still `None` (a plain group, not rich text).
    // The group is focused (it is "maybe text"), then refused; nothing is typed or clicked.
    let os = focus_taking_element_os("AXGroup", &[], true, None);
    os.selection_after_focus.set(None);
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::NotATextBox),
        "{:?}",
        os.calls()
    );
    assert!(
        os.calls().contains(&Call::Focus(NodeId(2))),
        "{:?}",
        os.calls()
    );
    assert!(os.calls().contains(&Call::HasSelection(NodeId(2))));
    assert_nothing_posted(&os, "group with no selection");
}

#[test]
fn a_maybe_text_group_whose_ax_focus_fails_gets_the_guarded_click_and_is_typed_into() {
    // A Chromium/WebView2 rich-text box reports a group role and answers AXFocused with -25205 or
    // -25200. The `NotATextBox` refusal for "not a text box by its facts" must not apply to the
    // "maybe text" group: click it (guarded), then re-check the selection it reads after the click.
    for code in [-25205, -25200] {
        let mut os = unfocused_element_os("AXGroup", &[], true, None);
        os.focus = code;
        os.selection_after_focus.set(Some(false));
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(r.delivery, Delivery::Sent, "code {code}: {:?}", os.calls());
        assert!(
            !mouse_events(&os).is_empty(),
            "code {code}: the click fallback ran: {:?}",
            tags(&os)
        );
        assert_eq!(os.typed_downs(), vec!["hello".to_string()], "code {code}");
    }
}

#[test]
fn a_maybe_text_group_that_still_reads_no_selection_after_the_click_is_not_typed_into() {
    // The refusal stays when the after-click selection read is still `None` (a plain group): the click
    // went out, so nothing may be typed and the receipt is not a plain "sent".
    for code in [-25205, -25200] {
        let mut os = unfocused_element_os("AXGroup", &[], true, None);
        os.focus = code;
        os.selection_after_focus.set(None);
        let r = actuate(&os, &type_hello(), None);
        assert!(
            os.typed_downs().is_empty(),
            "code {code}: typed into a group that is no text box: {:?}",
            os.calls()
        );
        assert_ne!(r.delivery, Delivery::Sent, "code {code}");
        assert!(
            os.calls().contains(&Call::HasSelection(NodeId(2))),
            "code {code}: the selection is re-read after the click: {:?}",
            os.calls()
        );
    }
}

#[test]
fn the_click_fallback_for_a_maybe_text_group_keeps_its_guards() {
    // The same guarded click as for a text box: a point that belongs to something else refuses it.
    let mut os = unfocused_element_os("AXGroup", &[], true, None);
    os.focus = -25205;
    os.selection_after_focus.set(Some(false));
    os.hit_within.set(Some(false));
    let r = actuate(&os, &type_hello(), None);
    assert_ne!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert!(mouse_events(&os).is_empty(), "{:?}", tags(&os));
    assert!(os.typed_downs().is_empty());
}

#[test]
fn a_readable_selection_after_the_focus_never_makes_a_definite_non_text_target_typeable() {
    // Guard: only the "maybe text" group is re-evaluated. A button, a slider or a web area that
    // reads a selection after the focus stays refused.
    let all = PRESSABLE_ELEMENTS.into_iter().chain(NON_TEXT_ELEMENTS);
    for (role, actions, settable, selection) in all {
        if !is_definitely_not_text(role, actions, settable) {
            continue;
        }
        let os = focus_taking_element_os(role, actions, settable, selection);
        os.app_focus.set(AppFocus::Target); // the focus is there already: only the receiver check is left
        os.selection_after_focus.set(Some(false));
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::NotATextBox),
            "{role} {actions:?} settable {settable} selection {selection:?}: {:?}",
            os.calls()
        );
        assert_nothing_posted(&os, role);
    }
}

#[test]
fn the_definitely_not_text_rows_of_the_fixture_tables_are_all_but_the_maybe_text_group() {
    // Pins the "definitely not text" rule against the tables the type tests share: the one row it spares is the settable,
    // unpressable group that reads no selection (`NON_TEXT_ELEMENTS` keeps it: it is refused only
    // because the fixture's after-focus selection stays `None`).
    let spared: Vec<_> = PRESSABLE_ELEMENTS
        .into_iter()
        .chain(NON_TEXT_ELEMENTS)
        .filter(|(role, actions, settable, _)| !is_definitely_not_text(role, actions, *settable))
        .collect();
    assert_eq!(spared, vec![("AXGroup", &[][..], true, None)]);
}

#[test]
fn a_target_that_is_definitely_not_text_is_refused_before_ax_focus_moves_the_apps_focus() {
    // `ax_focus` on a button moves the app's focus onto it, and a later `key return` presses it.
    // Refuse first: no Focus call at all, the focus where the user left it.
    let all = PRESSABLE_ELEMENTS.into_iter().chain(NON_TEXT_ELEMENTS);
    for (role, actions, settable, selection) in all {
        if !is_definitely_not_text(role, actions, settable) {
            continue;
        }
        let what = format!("{role} {actions:?} settable {settable} selection {selection:?}");
        let os = focus_taking_element_os(role, actions, settable, selection);
        os.selection_after_focus.set(Some(false));
        let r = actuate(&os, &type_hello(), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::NotATextBox),
            "{what}: {:?}",
            os.calls()
        );
        assert!(
            !os.calls().iter().any(|c| matches!(c, Call::Focus(_))),
            "{what}: ax_focus moved the app's focus: {:?}",
            os.calls()
        );
        assert_eq!(os.app_focus.get(), AppFocus::Other, "{what}");
        assert_nothing_posted(&os, &what);
    }
    // An AXButton by name, the case that matters most.
    let os = focus_taking_element_os("AXButton", &["press"], false, None);
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::NotATextBox));
    assert!(!os.calls().iter().any(|c| matches!(c, Call::Focus(_))));
}

#[test]
fn a_press_click_fallback_on_a_text_box_covered_by_another_element_is_refused() {
    // The Press fallback asks `hit_within` like the type fallback: with only the pid-level guard, a
    // toolbar of the same app over the field would take the click.
    let mut f = facts("AXTextArea", &[]);
    f.frame = Some(frame(100.0, 200.0, 400.0, 40.0));
    let os = FakeOs::new(live(f));
    os.hit_within.set(Some(false));
    let r = actuate(&os, &ra(Action::Press, Some(2)), None);
    assert_eq!(
        r.delivery,
        Delivery::Refused(RefuseReason::Covered),
        "{:?}",
        os.calls()
    );
    assert!(os.posted().is_empty(), "{:?}", tags(&os));
}

#[test]
fn a_press_click_fallback_whose_hit_is_the_target_or_unknown_is_clicked() {
    // Guard: Some(true) and None (cannot be told: the pid-level guard alone) click.
    for hit in [Some(true), None] {
        let mut f = facts("AXTextArea", &[]);
        f.frame = Some(frame(100.0, 200.0, 400.0, 40.0));
        let os = FakeOs::new(live(f));
        os.hit_within.set(hit);
        let r = actuate(&os, &ra(Action::Press, Some(2)), None);
        assert_eq!(r.delivery, Delivery::Sent, "hit {hit:?}: {:?}", os.calls());
        assert!(tags(&os).contains(&"down"), "hit {hit:?}: {:?}", tags(&os));
    }
}

// ===========================================================================
// `Action::Hover { x, y }` moves the REAL pointer onto a global point (top-left origin) and
// rests there, pressing nothing. Contract:
// - one pointer move, tagged
//   like every synthetic event, aimed at the target pid; NO button event (no `Down`, `Up`, `Drag`) and NO `Restore`:
//   the pointer stays where it was put, or the menu or tooltip it is there to open would close again;
// - it then waits about 300 ms (the hover has to register) before it reports;
// - a point that is not finite is `NotPerformed(IllegalArgument)` and posts nothing; the kill switch is asked first;
// - the delivery is `Sent` and it is verified without any evidence from the app (the receipt is
//   `DeliveredVerified`): nothing was pressed, so there is nothing to wait for or to confirm.
// ===========================================================================

fn hover(x: f64, y: f64) -> Action {
    Action::Hover { x, y }
}

#[test]
fn a_hover_moves_the_real_pointer_and_presses_nothing() {
    let os = button_os();
    let r = actuate(&os, &ra(hover(40.0, 50.0), None), None);
    assert_eq!(r.delivery, Delivery::Sent, "calls: {:?}", os.calls());
    assert_eq!(
        mouse_events(&os),
        vec![(MouseKind::Move, MouseButton::Left, 0, (40.0, 50.0))],
        "one move, no Down / Up / Drag / Restore"
    );
    assert!(os
        .posts
        .borrow()
        .iter()
        .all(|(pid, e)| *pid == TARGET_PID && e.tag == ATLAS_EVENT_TAG));
}

#[test]
fn a_hover_leaves_the_pointer_where_it_put_it() {
    let os = button_os();
    actuate(&os, &ra(hover(1.0, 2.0), None), None);
    assert_eq!(
        kinds(&os).last(),
        Some(&MouseKind::Move),
        "the move is the last thing posted"
    );
    assert!(
        !kinds(&os).contains(&MouseKind::Restore),
        "a restored pointer would close the menu or tooltip the hover is for: {:?}",
        kinds(&os)
    );
}

#[test]
fn a_hover_waits_about_300_ms_for_the_hover_to_register() {
    let os = button_os();
    actuate(&os, &ra(hover(40.0, 50.0), None), None);
    let slept: u64 = sleeps_in(&os.calls()).iter().sum();
    assert!(
        (250..=700).contains(&slept),
        "waited {slept} ms: {:?}",
        os.calls()
    );
}

#[test]
fn a_hover_needs_no_evidence_from_the_app_its_receipt_is_delivered_verified() {
    let os = button_os();
    // No desktop event at all: a click would be "delivered (unverified)" here.
    let r = actuate(&os, &ra(hover(40.0, 50.0), None), None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        },
        "{:?}",
        os.calls()
    );
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::DeliveredVerified, false)
    );
    assert_eq!(
        verify_effect(&hover(1.0, 2.0), &Observed::default(), TARGET_PID),
        VerifyOutcome::Verified
    );
}

#[test]
fn a_hover_point_that_is_not_finite_is_refused_and_posts_nothing() {
    for (x, y) in [
        (f64::NAN, 1.0),
        (1.0, f64::NAN),
        (f64::INFINITY, 1.0),
        (1.0, f64::NEG_INFINITY),
    ] {
        let os = button_os();
        let r = actuate(&os, &ra(hover(x, y), None), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::IllegalArgument),
            "({x}, {y})"
        );
        assert!(os.posted().is_empty(), "({x}, {y})");
    }
}

#[test]
fn a_hover_asks_the_kill_switch_before_it_moves_the_pointer() {
    let os = button_os();
    os.refuse.set(Some(RefuseReason::UserActive));
    let r = actuate(&os, &ra(hover(40.0, 50.0), None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.posted().is_empty(), "{:?}", tags(&os));
}

#[test]
fn a_hover_on_atlas_own_window_is_refused_like_every_action() {
    let os = button_os();
    let mut a = ra(hover(40.0, 50.0), None);
    a.pid = OWN_PID;
    let r = actuate(&os, &a, None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::OwnProcess));
    assert!(os.posted().is_empty());
}

#[test]
fn no_line_of_the_planner_presses_the_switch_on_the_pill_or_in_the_menu_bar() {
    // Both belong to Atlas and lie over the app that is worked in, so a point of that app can be on them.
    let click = |hold| Action::ClickAt {
        x: 40.0,
        y: 50.0,
        button: MouseButton::Left,
        count: 1,
        mods: Mods {
            hold,
            ..Mods::default()
        },
    };
    let (on_it, beside) = ((40.0, 50.0), (400.0, 500.0));
    for action in [
        click(Hold::Tap),
        click(Hold::For(300)),
        click(Hold::Open),
        Action::DragAt {
            from: on_it,
            to: beside,
        },
        Action::ScrollBy {
            at: Some(on_it),
            dx: 0,
            dy: 1,
        },
    ] {
        let mut os = button_os();
        os.at_point = Some(OWN_PID);
        let r = actuate(&os, &ra(action.clone(), None), None);
        assert_eq!(
            r.delivery,
            Delivery::Refused(RefuseReason::Covered),
            "{action:?}"
        );
        assert!(os.posted().is_empty(), "{action:?}: {:?}", tags(&os));
    }
    // To move the pointer over it presses nothing.
    let mut os = button_os();
    os.at_point = Some(OWN_PID);
    actuate(&os, &ra(hover(40.0, 50.0), None), None);
    let moves = |k: &MouseKind| matches!(k, MouseKind::Move | MouseKind::Restore);
    assert!(mouse_events(&os).iter().all(|(k, ..)| moves(k)));
}

// ===========================================================================
// A hover's saved pointer is not restored later. `MacAct` remembers where the real pointer was
// before its first mouse event, and `MacAct`'s `Drop` (and `KEPT_SNAPSHOTS`, the last 8 snapshot handles) puts
// it back, so a hover that rests on a menu or a tooltip would teleport the pointer away whenever its handle is dropped.
// Contract: after the hover's move the actuator calls `ActOs::keep_pointer()` (default: nothing; `MacAct` forgets
// the saved pointer), so nothing is left to restore. Acts that DO restore (click, drag) never call it.
// ===========================================================================

fn keep_pointer_calls(os: &FakeOs) -> usize {
    os.calls()
        .iter()
        .filter(|c| **c == Call::KeepPointer)
        .count()
}

#[test]
fn a_hover_keeps_the_pointer_where_it_put_it_so_nothing_is_left_to_restore() {
    let os = button_os();
    let r = actuate(&os, &ra(hover(40.0, 50.0), None), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(
        keep_pointer_calls(&os),
        1,
        "keep_pointer once: {:?}",
        os.calls()
    );
    assert!(
        !kinds(&os).contains(&MouseKind::Restore),
        "and no Restore either: {:?}",
        kinds(&os)
    );
    // After the move, not before it: the saved pointer only exists once the move was posted.
    let calls = os.calls();
    let moved = calls
        .iter()
        .position(|c| matches!(c, Call::Post(_)))
        .expect("the move was posted");
    let kept = calls
        .iter()
        .position(|c| *c == Call::KeepPointer)
        .expect("kept");
    assert!(moved < kept, "keep_pointer after the move: {calls:?}");
}

#[test]
fn a_hover_that_never_moved_the_pointer_keeps_nothing() {
    // Refused (kill switch, Atlas's own window) or a move the OS rejected: the saved pointer, if any, is the
    // normal restore's business, so `keep_pointer` is not called for it.
    let os = button_os();
    os.refuse.set(Some(RefuseReason::UserActive));
    actuate(&os, &ra(hover(40.0, 50.0), None), None);
    assert_eq!(keep_pointer_calls(&os), 0, "kill switch: {:?}", os.calls());

    let os = button_os();
    let mut a = ra(hover(40.0, 50.0), None);
    a.pid = OWN_PID;
    actuate(&os, &a, None);
    assert_eq!(keep_pointer_calls(&os), 0, "own window: {:?}", os.calls());

    let mut os = button_os();
    os.post_fails_after = Some(0);
    let r = actuate(&os, &ra(hover(40.0, 50.0), None), None);
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::ApiDisabled),
        "{:?}",
        os.calls()
    );
    assert_eq!(keep_pointer_calls(&os), 0, "refused move: {:?}", os.calls());
}

#[test]
fn a_click_and_a_drag_still_restore_the_pointer_and_never_keep_it() {
    // Guard: only the hover keeps the pointer; the acts that press something put it back.
    let os = button_os();
    actuate(
        &os,
        &ra(click(40.0, 50.0, MouseButton::Left, 1), None),
        None,
    );
    assert_eq!(kinds(&os).last(), Some(&MouseKind::Restore), "click");
    assert_eq!(keep_pointer_calls(&os), 0, "click: {:?}", os.calls());

    let os = button_os();
    actuate(
        &os,
        &ra(
            Action::DragAt {
                from: (10.0, 10.0),
                to: (60.0, 60.0),
            },
            None,
        ),
        None,
    );
    assert_eq!(kinds(&os).last(), Some(&MouseKind::Restore), "drag");
    assert_eq!(keep_pointer_calls(&os), 0, "drag: {:?}", os.calls());
}

// ===========================================================================
// `Action::Spotlight(query)`. A key cmd+space, a type and a key return would post keys and text with CGEventPostToPid
// to the DRIVEN app, bind the type to that app's focused element and re-activate that app: the app name would be
// typed into the user's chat or Terminal and a plain return would send it. So Spotlight is a dedicated action:
//   1. cmd+space through the HID tap (global, `ActOs::post_hid`, never `post(pid, ..)`);
//   2. waits up to 1000 ms for Spotlight's search UI to be the key window (`ActOs::spotlight_up`);
//      not up -> `NotPerformed(SpotlightNotOpen)`, NOTHING else typed, esc only if Spotlight is up;
//   3. types the query through the HID tap as unicode events (at most `MAX_UNICODE_UNITS` UTF-16 units each);
//   4. asks `spotlight_up` once more: lost the keyboard -> esc and `NotPerformed(SpotlightLostFocus)`, no return;
//   5. return through the HID tap;
//   6. verified when the frontmost app changes or a window appears within ~1500 ms of the return, else sent with
//      no evidence (`delivered_unverified`).
// The kill switch is asked first. It touches no element of the driven app (no activate, no focus, no read).
// Wire codes (runtime_tests): `spotlight_not_open`, `spotlight_lost_focus`.
// ===========================================================================

const SPOTLIGHT_PID: i32 = 888;
const LAUNCHED_PID: i32 = 777;
const CMD_FLAG: u64 = 0x0010_0000;

fn spotlight(q: &str) -> Action {
    Action::Spotlight(q.into())
}

/// A fake whose Spotlight comes up `delay` ms after cmd+space.
fn spotlight_os(delay: u64) -> FakeOs {
    let os = button_os();
    os.spotlight_delay_ms.set(Some(delay));
    os
}

fn run_spotlight(os: &FakeOs, q: &str) -> Actuation {
    actuate(os, &ra(spotlight(q), None), None)
}

/// What went through the HID tap, one entry per key press (the downs) with typed text joined into one entry.
fn hid_summary(os: &FakeOs) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for (e, _) in os.hid_posts.borrow().iter() {
        match &e.kind {
            RawEvent::Key {
                code,
                down: true,
                flags,
            } => out.push(match (*code, *flags) {
                (49, f) if f == CMD_FLAG => "cmd+space".into(),
                (0, f) if f == CMD_FLAG => "cmd+a".into(),
                (36, 0) => "return".into(),
                (53, 0) => "esc".into(),
                (c, f) => format!("key{c}/{f:#x}"),
            }),
            RawEvent::Unicode { text, down: true } => match out.last_mut() {
                Some(last) if last.starts_with("text:") => last.push_str(text),
                _ => out.push(format!("text:{text}")),
            },
            _ => {}
        }
    }
    out
}

#[test]
fn spotlight_opens_it_types_the_query_and_confirms_all_through_the_hid_tap_in_order() {
    let os = spotlight_os(300);
    os.frontmost_after_return.set(Some((500, LAUNCHED_PID)));
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        },
        "{:?}",
        os.calls()
    );
    assert_eq!(
        hid_summary(&os),
        vec!["cmd+space", "text:Calculator", "return"]
    );
    // None of it went to the driven app: no pid-targeted event, no activation, no focus, no read of its elements.
    assert!(os.posted().is_empty(), "pid-posted: {:?}", os.posted());
    for c in os.calls() {
        assert!(
            !matches!(
                c,
                Call::Post(_)
                    | Call::Activate(_)
                    | Call::Focus(_)
                    | Call::ReadTarget(_)
                    | Call::ReadValue(_)
                    | Call::FocusIs(_)
                    | Call::OpenApp(_)
            ),
            "{c:?} touches the driven app: {:?}",
            os.calls()
        );
    }
}

#[test]
fn spotlight_events_are_tagged_come_in_down_up_pairs_and_the_text_goes_only_once_it_is_up() {
    let os = spotlight_os(300);
    run_spotlight(&os, "Calculator");
    let hid = os.hid_posts.borrow();
    assert!(
        hid.iter().all(|(e, _)| e.tag == ATLAS_EVENT_TAG),
        "the input tap must ignore them (they are not the user)"
    );
    // Down then up, for the key and for the text.
    let shape: Vec<(String, bool)> = hid
        .iter()
        .map(|(e, _)| match &e.kind {
            RawEvent::Key { code, down, .. } => (format!("key{code}"), *down),
            RawEvent::Unicode { down, .. } => ("text".to_string(), *down),
            other => (format!("{other:?}"), true),
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            ("key49".to_string(), true),
            ("key49".to_string(), false),
            ("text".to_string(), true),
            ("text".to_string(), false),
            ("key36".to_string(), true),
            ("key36".to_string(), false),
        ]
    );
    // After cmd+space, every event was posted while Spotlight was up: never typed into a window that is not it.
    assert!(
        hid.iter().skip(2).all(|(_, up)| *up),
        "text or return posted while Spotlight was not up: {:?}",
        hid.iter().map(|(_, u)| *u).collect::<Vec<_>>()
    );
}

#[test]
fn spotlight_asks_the_kill_switch_first_and_posts_nothing_when_it_says_stop() {
    let os = spotlight_os(100);
    os.refuse.set(Some(RefuseReason::UserActive));
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::UserActive));
    assert!(os.hid_posts.borrow().is_empty(), "{:?}", os.calls());
    assert!(os.posted().is_empty());
    assert_eq!(os.calls().first(), Some(&Call::MayContinue), "asked first");
}

#[test]
fn spotlight_that_never_comes_up_types_nothing_and_says_so() {
    let os = FakeOs::new(live(facts("AXButton", &["press"])));
    // `spotlight_delay_ms` None: cmd+space opens nothing (a keyboard shortcut taken over, Spotlight disabled).
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::SpotlightNotOpen),
        "{:?}",
        os.calls()
    );
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
    assert_eq!(
        hid_summary(&os),
        vec!["cmd+space"],
        "nothing typed, no return and no esc (Spotlight was never up to close)"
    );
    let waited = os.slept_ms();
    assert!(
        (900..=1250).contains(&waited),
        "it waits about 1000 ms for Spotlight, waited {waited} ms"
    );
    // Not delivered, and safe to retry: nothing was typed anywhere.
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::NotDelivered, true)
    );
}

#[test]
fn spotlight_that_comes_up_after_the_wait_is_too_late_and_still_nothing_is_typed() {
    let os = spotlight_os(1500);
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::SpotlightNotOpen));
    assert_eq!(hid_summary(&os), vec!["cmd+space"]);
}

#[test]
fn spotlight_that_comes_up_inside_the_wait_is_used() {
    let os = spotlight_os(800);
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(
        hid_summary(&os),
        vec!["cmd+space", "text:Calculator", "return"]
    );
}

#[test]
fn spotlight_that_loses_the_keyboard_before_return_posts_no_esc_and_no_return_and_is_uncertain() {
    // When Spotlight no longer has
    // the keyboard, an esc goes to whatever has it now (a chat, a dialog: it can dismiss or cancel it), and
    // the text was already typed somewhere, so nothing is "not performed": it is `SentUncertain`, not retry-safe.
    let os = spotlight_os(100);
    // The user clicked away or another window took the key right after the text went in.
    os.spotlight_lost_after_text.set(true);
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::SentUncertain,
            verify: VerifyOutcome::NoEvidence
        },
        "{:?}",
        os.calls()
    );
    assert_eq!(
        hid_summary(&os),
        vec!["cmd+space", "text:Calculator"],
        "no esc and never a return into whatever has the keyboard now"
    );
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::DeliveredUnverified, false),
        "part of the text may sit somewhere: never retried blindly"
    );
}

#[test]
fn a_spotlight_query_that_is_blank_or_would_press_return_is_refused_before_anything_is_posted() {
    // A line break typed into Spotlight acts as return (it would launch the top hit), a NUL has no business in a
    // name, and a blank query opens nothing: same rule as an app name for `open`.
    for q in [
        "",
        "   ",
        "\t \t",
        "\n",
        "Calc\nulator",
        "Calc\rulator",
        "Calc\0ulator",
    ] {
        let os = spotlight_os(100);
        let r = run_spotlight(&os, q);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::IllegalArgument),
            "{q:?}"
        );
        assert!(os.hid_posts.borrow().is_empty(), "{q:?}: {:?}", os.calls());
        assert!(os.posted().is_empty(), "{q:?}");
    }
}

#[test]
fn a_long_or_unicode_query_is_typed_whole_in_events_of_at_most_twenty_units() {
    let q = "Visual Studio Code \u{2013} Insiders \u{1F600} \u{dc}n\u{ef}c\u{f6}d\u{e9} \u{65E5}\u{672C}\u{8A9E} Preview Build 2026";
    assert!(
        utf16_len(q) > 2 * MAX_UNICODE_UNITS,
        "setup: it needs chunks"
    );
    let os = spotlight_os(100);
    let r = run_spotlight(&os, q);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(
        hid_summary(&os),
        vec![
            "cmd+space".to_string(),
            format!("text:{q}"),
            "return".to_string()
        ]
    );
    for (e, _) in os.hid_posts.borrow().iter() {
        if let RawEvent::Unicode { text, .. } = &e.kind {
            assert!(
                utf16_len(text) <= MAX_UNICODE_UNITS,
                "{text:?} is {} units",
                utf16_len(text)
            );
        }
    }
}

#[test]
fn a_spotlight_whose_first_key_is_refused_sent_nothing_and_types_nothing() {
    let os = spotlight_os(100);
    os.hid_fail_first.set(true);
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::ApiDisabled),
        "{:?}",
        os.calls()
    );
    assert!(os.hid_posts.borrow().is_empty());
    assert!(os.posted().is_empty());
}

// ---- verification: the frontmost app changes, or a window appears, within ~1500 ms of the return

#[test]
fn spotlight_is_verified_when_the_frontmost_app_changes_after_the_return() {
    let os = spotlight_os(200);
    os.frontmost_after_return.set(Some((700, LAUNCHED_PID)));
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        },
        "{:?}",
        os.calls()
    );
}

#[test]
fn spotlight_is_verified_when_a_window_appears_after_the_return() {
    let os = spotlight_os(200);
    os.events_after_return.borrow_mut().push((
        700,
        DeskEvent::WindowCreated {
            pid: LAUNCHED_PID,
            at_ms: 1,
        },
    ));
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        },
        "{:?}",
        os.calls()
    );
}

#[test]
fn spotlight_with_no_evidence_in_about_1500_ms_is_delivered_unverified() {
    let os = spotlight_os(200);
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::NoEvidence
        },
        "the keys went out and nothing shows it: {:?}",
        os.calls()
    );
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::DeliveredUnverified, false)
    );
    let waited = os.slept_ms();
    assert!(
        (1400..=2600).contains(&waited),
        "waits about 1500 ms for evidence after a 200 ms Spotlight, slept {waited} ms"
    );
}

#[test]
fn spotlight_evidence_that_arrives_after_the_window_does_not_count() {
    let os = spotlight_os(200);
    os.frontmost_after_return.set(Some((1900, LAUNCHED_PID)));
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(r.delivery, Delivery::Sent);
    assert_eq!(r.verify, VerifyOutcome::NoEvidence, "{:?}", os.calls());
}

#[test]
fn spotlights_own_window_and_stale_events_do_not_verify_the_launch() {
    // The search window opening on cmd+space is a window appearing, and an event queued before the act belongs to an
    // earlier act: neither is the launched app. Only what follows the return counts.
    let os = spotlight_os(200);
    os.events.borrow_mut().push(e_activated(LAUNCHED_PID, 1));
    os.events_on_cmd_space
        .borrow_mut()
        .push(DeskEvent::WindowCreated {
            pid: SPOTLIGHT_PID,
            at_ms: 2,
        });
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(
        r.verify,
        VerifyOutcome::NoEvidence,
        "evidence from before the return must not count: {:?}",
        os.calls()
    );
}

// ===========================================================================
// Containers, Spotlight and key evidence.
// - The click fallback (a `click @N` on an element with no `press`) never clicks a CONTAINER at its centre:
//   what is at the centre is some other element, whose label `vet` never saw. `TargetFacts` has
//   `has_pressable_children` (the live read says whether a child of the element has a `press` action).
// - Spotlight is "up" only while it has the KEYBOARD, and that is asked again before every unicode chunk.
// - Spotlight not up after the text went in: no esc (it would hit whatever has the keyboard), `SentUncertain`.
// - The action's own app being activated is no evidence for a key (Atlas's own `activate_if_behind` emits it).
// - One codes-only log line per Spotlight act: `[atlas-act] spotlight opened|already_up|not_open|lost_focus`.
// ===========================================================================

#[test]
fn a_container_is_never_clicked_at_its_centre() {
    for role in [
        "AXWebArea",
        "AXWindow",
        "AXScrollArea",
        "AXSplitGroup",
        "AXList",
        "AXOutline",
        "AXTable",
    ] {
        for settable in [false, true] {
            let mut f = text_with_frame(role, &[]);
            f.settable = settable;
            assert_eq!(
                choose_mechanism(&Action::Press, Some(&f)),
                Err(Delivery::NotPerformed(AxErr::ActionUnsupported)),
                "{role} settable {settable}"
            );
        }
    }
}

#[test]
fn a_group_with_pressable_children_is_not_clicked_but_a_leaf_group_still_is() {
    let mut f = text_with_frame("AXGroup", &[]);
    f.has_pressable_children = true;
    assert_eq!(
        choose_mechanism(&Action::Press, Some(&f)),
        Err(Delivery::NotPerformed(AxErr::ActionUnsupported))
    );
    // Control: the same group with nothing pressable inside is a plain framed element.
    f.has_pressable_children = false;
    assert_eq!(
        choose_mechanism(&Action::Press, Some(&f)),
        Ok(Mechanism::PostClick {
            x: 110.0,
            y: 40.0,
            button: MouseButton::Left,
            count: 1
        })
    );
    // A real `press` action still wins, container or not.
    let mut pressable = text_with_frame("AXGroup", &["press"]);
    pressable.has_pressable_children = true;
    assert_eq!(
        choose_mechanism(&Action::Press, Some(&pressable)),
        Ok(Mechanism::AxPress)
    );
}

#[test]
fn a_press_on_a_container_posts_nothing_through_the_actuator() {
    let mut group = text_with_frame("AXGroup", &[]);
    group.has_pressable_children = true;
    for (name, f) in [
        ("web area", text_with_frame("AXWebArea", &[])),
        ("window", text_with_frame("AXWindow", &[])),
        ("scroll area", text_with_frame("AXScrollArea", &[])),
        ("group with pressable children", group),
    ] {
        let os = FakeOs::new(live(f));
        let r = actuate(&os, &ra(Action::Press, Some(2)), None);
        assert_eq!(
            r.delivery,
            Delivery::NotPerformed(AxErr::ActionUnsupported),
            "{name}: {:?}",
            os.calls()
        );
        assert!(os.posted().is_empty(), "{name}");
        assert!(os.hid_posts.borrow().is_empty(), "{name}");
        assert!(mouse_events(&os).is_empty(), "{name}: nothing was clicked");
        assert!(os.act_calls().is_empty(), "{name}: {:?}", os.calls());
    }
}

#[test]
fn the_actions_own_app_being_activated_is_no_evidence_for_a_key() {
    let key = Action::Key(combo("tab"));
    assert_eq!(
        verify_effect(
            &key,
            &obs(None, None, vec![e_activated(TARGET_PID, 1)]),
            TARGET_PID
        ),
        VerifyOutcome::NoEvidence,
        "own activation alone"
    );
    // Another process: still evidence (cmd+tab, Spotlight).
    for e in [
        e_activated(TARGET_PID + 1, 1),
        DeskEvent::WindowCreated {
            pid: TARGET_PID + 1,
            at_ms: 1,
        },
    ] {
        assert_eq!(
            verify_effect(&key, &obs(None, None, vec![e.clone()]), TARGET_PID),
            VerifyOutcome::Verified,
            "{e:?}"
        );
    }
    // A real event of the own app next to its activation still counts.
    assert_eq!(
        verify_effect(
            &key,
            &obs(
                None,
                None,
                vec![e_activated(TARGET_PID, 1), e_layout(TARGET_PID, 2)]
            ),
            TARGET_PID
        ),
        VerifyOutcome::Verified
    );
}

#[test]
fn through_the_actuator_an_own_activation_alone_leaves_a_key_unverified() {
    let os = button_os();
    os.act_events.borrow_mut().push(e_activated(TARGET_PID, 1));
    let r = actuate(&os, &key_action(), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
}

// ---- Spotlight must have the keyboard, asked before every chunk

/// 50 UTF-16 units: three chunks (20, 20, 10).
const LONG_QUERY: &str = "abcdefghijabcdefghijabcdefghij0123456789ABCDEFGHIJ";

#[test]
fn a_spotlight_that_is_up_already_gets_cmd_a_then_the_text_and_return_and_no_cmd_space() {
    let os = spotlight_os(100);
    os.spotlight_up_already.set(true);
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(
        hid_summary(&os),
        vec!["cmd+a", "text:Calculator", "return"],
        "cmd+space would close it"
    );
    assert!(os.posted().is_empty());
}

#[test]
fn typing_stops_at_once_when_spotlight_goes_down_between_chunks() {
    assert_eq!(utf16_len(LONG_QUERY), 50, "setup: three chunks");
    for n in [1usize, 2, 3] {
        let os = spotlight_os(100);
        os.spotlight_lost_after_chunks.set(Some(n));
        let r = run_spotlight(&os, LONG_QUERY);
        assert_eq!(
            r,
            Actuation {
                delivery: Delivery::SentUncertain,
                verify: VerifyOutcome::NoEvidence
            },
            "lost after {n} chunks: {:?}",
            os.calls()
        );
        assert_eq!(
            os.chunks_typed.get(),
            n,
            "lost after {n} chunks: no further chunk may go out"
        );
        assert_eq!(
            hid_summary(&os),
            vec![
                "cmd+space".to_string(),
                format!("text:{}", &LONG_QUERY[..(20 * n).min(LONG_QUERY.len())])
            ],
            "lost after {n} chunks: no return and no esc"
        );
    }
}

#[test]
fn a_spotlight_that_keeps_the_keyboard_types_every_chunk_and_returns() {
    // Guard: the per-chunk check must not cut a healthy run short.
    let os = spotlight_os(100);
    let r = run_spotlight(&os, LONG_QUERY);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(os.chunks_typed.get(), 3);
    assert_eq!(
        hid_summary(&os),
        vec![
            "cmd+space".to_string(),
            format!("text:{LONG_QUERY}"),
            "return".to_string()
        ]
    );
}

// ---- a codes-only log line per Spotlight act

/// The `[atlas-act] spotlight ...` lines (wall-clock stamp removed) one run leaves in the log.
fn spotlight_log_lines(run: impl FnOnce()) -> Vec<String> {
    let _lock = crate::atlas::fakes::LOG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(dir.path());
    run();
    let log = std::fs::read_to_string(dir.path().join("atlas.log")).unwrap_or_default();
    assert!(!log.contains("SECRETAPP"), "the query leaked: {log}");
    log.lines()
        .map(|l| l.split_once(' ').map_or(l, |(_, rest)| rest).to_string())
        .filter(|l| l.starts_with("[atlas-act] spotlight"))
        .collect()
}

#[test]
fn a_spotlight_act_leaves_one_codes_only_line_naming_the_branch_it_took() {
    let opened = spotlight_log_lines(|| {
        run_spotlight(&spotlight_os(300), "SECRETAPP");
    });
    // Other spotlight tests run in parallel without LOG_LOCK and log into the same installed log, so
    // each run is checked for its own branch line, not for an exact list.
    has_line(&opened, "[atlas-act] spotlight opened");

    let already = spotlight_log_lines(|| {
        let os = spotlight_os(100);
        os.spotlight_up_already.set(true);
        run_spotlight(&os, "SECRETAPP");
    });
    has_line(&already, "[atlas-act] spotlight already_up");

    let not_open = spotlight_log_lines(|| {
        // `spotlight_delay_ms` None: it never comes up.
        run_spotlight(
            &FakeOs::new(live(facts("AXButton", &["press"]))),
            "SECRETAPP",
        );
    });
    has_line(&not_open, "[atlas-act] spotlight not_open");

    let lost = spotlight_log_lines(|| {
        let os = spotlight_os(100);
        os.spotlight_lost_after_text.set(true);
        run_spotlight(&os, "SECRETAPP");
    });
    has_line(&lost, "[atlas-act] spotlight lost_focus");

    // Lost between chunks is the same branch.
    let lost_mid = spotlight_log_lines(|| {
        let os = spotlight_os(100);
        os.spotlight_lost_after_chunks.set(Some(1));
        run_spotlight(&os, LONG_QUERY);
    });
    has_line(&lost_mid, "[atlas-act] spotlight lost_focus");
}

// ===========================================================================
// The last check before the return, and the bound of the wait.
// - The final `spotlight_up` check is the LAST OS call before the return: whatever the bookkeeping between
//     the check and the return (kill switch, log, `drain_events`, `frontmost_pid`) takes, Spotlight is asked
//     right after it, so a window that took the keyboard meanwhile never gets the return.
// - The wait for Spotlight to come up is bounded by the OS clock (`now_ms`), not by the sum of its sleeps
//     (a slow `spotlight_up` costs time the sleeps do not see), and the kill switch is asked inside the wait.
// ===========================================================================

#[test]
fn spotlight_lost_during_drain_events_gets_no_return_and_is_uncertain() {
    let os = spotlight_os(100);
    os.spotlight_lost_on_drain.set(true);
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        hid_summary(&os),
        vec!["cmd+space", "text:Calculator"],
        "Spotlight went down while the queued events were dropped: no return, no esc: {:?}",
        os.calls()
    );
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::SentUncertain,
            verify: VerifyOutcome::NoEvidence
        },
        "{:?}",
        os.calls()
    );
}

#[test]
fn spotlight_lost_during_frontmost_pid_gets_no_return_and_is_uncertain() {
    let os = spotlight_os(100);
    os.spotlight_lost_on_frontmost.set(true);
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        hid_summary(&os),
        vec!["cmd+space", "text:Calculator"],
        "Spotlight went down while the frontmost app was read: no return, no esc: {:?}",
        os.calls()
    );
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::SentUncertain,
            verify: VerifyOutcome::NoEvidence
        },
        "{:?}",
        os.calls()
    );
}

#[test]
fn guard_a_spotlight_that_keeps_the_keyboard_still_returns() {
    // The late check must not cut a healthy run short (the knobs only fire once the text is in).
    let os = spotlight_os(100);
    os.frontmost_after_return.set(Some((300, LAUNCHED_PID)));
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        },
        "{:?}",
        os.calls()
    );
    assert_eq!(
        hid_summary(&os),
        vec!["cmd+space", "text:Calculator", "return"]
    );
}

#[test]
fn the_wait_for_spotlight_is_bounded_by_the_clock_when_each_check_is_slow() {
    // Each `spotlight_up` costs 300 ms of clock. A wait that sums its own 50 ms sleeps sees 50 ms per round
    // and polls 20 times (7 s of clock); the bound is 1000 ms of elapsed time.
    let os = button_os();
    os.spotlight_up_cost_ms.set(300);
    // `spotlight_delay_ms` None: Spotlight never comes up.
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        r.delivery,
        Delivery::NotPerformed(AxErr::SpotlightNotOpen),
        "{:?}",
        os.calls()
    );
    let from = os.cmd_space_at.get().expect("cmd+space went out");
    let waited = os.clock_ms.get() - from;
    assert!(
        (1000..=1400).contains(&waited),
        "the wait gives up after about 1000 ms of clock time, took {waited} ms ({} checks)",
        os.spotlight_up_calls.get()
    );
    assert_eq!(hid_summary(&os), vec!["cmd+space"], "nothing typed");
}

#[test]
fn guard_a_spotlight_that_comes_up_inside_the_clock_bound_is_used_even_with_slow_checks() {
    let os = spotlight_os(500);
    os.spotlight_up_cost_ms.set(300);
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    assert_eq!(
        hid_summary(&os),
        vec!["cmd+space", "text:Calculator", "return"]
    );
}

#[test]
fn a_kill_switch_that_trips_during_the_wait_stops_it_with_nothing_typed() {
    let os = button_os();
    // Spotlight never comes up; the kill lands on the second poll (call 1 is the up-already check).
    os.kill_on_spotlight_up_call
        .set(Some((3, RefuseReason::UserActive)));
    let r = run_spotlight(&os, "Calculator");
    assert_eq!(
        hid_summary(&os),
        vec!["cmd+space"],
        "no text, no return, no esc: {:?}",
        os.calls()
    );
    // The cmd+space went out already: like every later stop, uncertain (it may have toggled Spotlight).
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::SentUncertain,
            verify: VerifyOutcome::NoEvidence
        },
        "{:?}",
        os.calls()
    );
    assert!(
        os.slept_ms() <= 150,
        "the stop is prompt, not after the whole 1000 ms wait: slept {} ms",
        os.slept_ms()
    );
}

fn has_line(lines: &[String], want: &str) {
    assert!(lines.iter().any(|l| l == want), "{want} missing: {lines:?}");
}

// ---------------------------------------------------------------------------
// Keys to an app that never shows evidence (2048 in Chrome: 8 arrow keys took 3.9 s, each waiting the
// full 400 ms for AX evidence the page never emits).
//
// API: `pub const KEY_QUIET_WAIT_MS: u64 = 60`, `pub const KEY_QUIET_WINDOW_MS: u64 = 5_000`,
// `pub struct KeyQuiet` (`Default`, `Send + Sync`, interior mutability: it is shared by `&`; one per
// desk, outliving the per-action OS handles) and
// `pub fn actuate_with(os, a, anchor, quiet: &KeyQuiet) -> Actuation`. `actuate(os, a, anchor)` is
// `actuate_with` over a memory of its own that starts empty (no memory across calls: unchanged).
//
// A `Key` to pid P that ended with no evidence after the wait it was given remembers `os.now_ms()` for
// P. A `Key` to P at most `KEY_QUIET_WINDOW_MS` of `os.now_ms()` after that waits only
// `KEY_QUIET_WAIT_MS` for evidence (the poll step may overshoot it by `VERIFY_POLL_MS`) and still
// returns at the first evidence. The outcome stays `Sent` / `NoEvidence`. A key to P that is verified
// forgets P (the next one waits in full). Other actions and other pids keep their waits; a key that is
// refused (killed, stale epoch, ...) leaves the memory alone and sends nothing.
// ---------------------------------------------------------------------------

/// One key (`Action::Key`) to `pid` on a fresh fake OS whose clock starts at `at`; evidence (a layout
/// event of the pid) arrives at `evidence_at` on that clock. Returns the result and the clock after it.
fn key_with(quiet: &KeyQuiet, at: u64, pid: i32, evidence_at: Option<u64>) -> (Actuation, u64) {
    let mut os = button_os();
    os.bound_pid = pid;
    os.clock_ms.set(at);
    if let Some(t) = evidence_at {
        os.event_at(t, e_layout(pid, t));
    }
    let mut a = key_action();
    a.pid = pid;
    let r = actuate_with(&os, &a, None, quiet);
    (r, at + os.slept_ms())
}

fn waited(from: u64, to: u64) -> u64 {
    to - from
}

#[test]
fn keys_the_constants_are_the_pinned_ones() {
    assert_eq!(KEY_QUIET_WAIT_MS, 60);
    assert_eq!(KEY_QUIET_WINDOW_MS, 5_000);
    assert_eq!(SLOW_VERIFY_WAIT_MS, 400);
}

#[test]
fn keys_eight_arrow_keys_to_a_silent_app_wait_in_full_only_once() {
    let quiet = KeyQuiet::default();
    let mut now = 1_000;
    let mut waits = vec![];
    for i in 0..8 {
        let (r, end) = key_with(&quiet, now, TARGET_PID, None);
        assert_eq!(
            r,
            Actuation {
                delivery: Delivery::Sent,
                verify: VerifyOutcome::NoEvidence
            },
            "key {i}: still unverified, nothing else changes"
        );
        waits.push(waited(now, end));
        now = end;
    }
    assert!(
        (400..400 + VERIFY_POLL_MS).contains(&waits[0]),
        "the first key of a run gets the full wait: {waits:?}"
    );
    for (i, w) in waits.iter().enumerate().skip(1) {
        assert!(
            (KEY_QUIET_WAIT_MS..KEY_QUIET_WAIT_MS + VERIFY_POLL_MS).contains(w),
            "key {i} waited {w} ms: {waits:?}"
        );
    }
    let total: u64 = waits.iter().sum();
    assert!(
        total <= 400 + 7 * (KEY_QUIET_WAIT_MS + VERIFY_POLL_MS),
        "8 keys took {total} ms: {waits:?}"
    );
}

#[test]
fn keys_the_old_entry_point_has_no_memory_across_calls() {
    let mut total = 0;
    for _ in 0..3 {
        let os = button_os();
        let r = actuate(&os, &key_action(), None);
        assert_eq!(r.verify, VerifyOutcome::NoEvidence);
        total += os.slept_ms();
    }
    assert!(total >= 3 * 400, "each call waits in full: {total} ms");
}

#[test]
fn keys_a_quiet_key_still_returns_at_its_first_evidence() {
    let quiet = KeyQuiet::default();
    let (_, end) = key_with(&quiet, 0, TARGET_PID, None);
    // Evidence 30 ms into the second key: seen, and the wait ends there.
    let (r, end2) = key_with(&quiet, end, TARGET_PID, Some(end + 30));
    assert_eq!(r.verify, VerifyOutcome::Verified);
    assert!(
        waited(end, end2) <= 30 + VERIFY_POLL_MS,
        "{}",
        waited(end, end2)
    );
    // Evidence 200 ms in is too late for a quiet key.
    let (_, end) = key_with(&quiet, 0, TARGET_PID + 1, None);
    let (r, end2) = key_with(&quiet, end, TARGET_PID + 1, Some(end + 200));
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
    assert!(waited(end, end2) < 200);
}

#[test]
fn keys_a_verified_key_clears_the_memory() {
    let quiet = KeyQuiet::default();
    let (_, t1) = key_with(&quiet, 0, TARGET_PID, None);
    let (r2, t2) = key_with(&quiet, t1, TARGET_PID, Some(t1 + 10));
    assert_eq!(r2.verify, VerifyOutcome::Verified);
    assert!(waited(t1, t2) < 100);
    // The app answered once: it may again, so the next key waits in full.
    let (r3, t3) = key_with(&quiet, t2, TARGET_PID, None);
    assert_eq!(r3.verify, VerifyOutcome::NoEvidence);
    assert!(waited(t2, t3) >= 400, "{} ms", waited(t2, t3));
    // ... and the one after it is quiet again.
    let (_, t4) = key_with(&quiet, t3, TARGET_PID, None);
    assert!(waited(t3, t4) < 100, "{} ms", waited(t3, t4));
}

#[test]
fn keys_another_pid_keeps_its_full_wait() {
    let quiet = KeyQuiet::default();
    let (_, t1) = key_with(&quiet, 0, TARGET_PID, None);
    let (_, t2) = key_with(&quiet, t1, TARGET_PID, None);
    assert!(waited(t1, t2) < 100);
    let (_, t3) = key_with(&quiet, t2, 200, None);
    assert!(waited(t2, t3) >= 400, "another app: {} ms", waited(t2, t3));
    // The first pid is still quiet.
    let (_, t4) = key_with(&quiet, t3, TARGET_PID, None);
    assert!(waited(t3, t4) < 100, "{} ms", waited(t3, t4));
}

#[test]
fn keys_other_actions_keep_their_waits_after_a_silent_key() {
    let quiet = KeyQuiet::default();
    let (_, t1) = key_with(&quiet, 0, TARGET_PID, None);
    let (_, t2) = key_with(&quiet, t1, TARGET_PID, None);
    assert!(waited(t1, t2) < 100);

    let os = scroll_area_os();
    os.clock_ms.set(t2);
    let r = actuate_with(&os, &scroll_action(), None, &quiet);
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
    assert!(
        os.slept_ms() >= 400,
        "a scroll waits 400: {} ms",
        os.slept_ms()
    );

    let os = button_os();
    os.clock_ms.set(t2);
    let r = actuate_with(&os, &menu_action(), None, &quiet);
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
    assert!(
        os.slept_ms() >= 400,
        "a menu path waits 400: {} ms",
        os.slept_ms()
    );

    let os = button_os();
    os.clock_ms.set(t2);
    let r = actuate_with(&os, &ra(Action::Press, Some(3)), None, &quiet);
    assert_eq!(r.verify, VerifyOutcome::NoEvidence);
    assert!(
        (VERIFY_WAIT_MS..VERIFY_WAIT_MS + VERIFY_POLL_MS).contains(&os.slept_ms()),
        "a press waits 150: {} ms",
        os.slept_ms()
    );
}

#[test]
fn keys_the_memory_lasts_five_seconds_from_the_last_silent_key() {
    let quiet = KeyQuiet::default();
    let (_, t1) = key_with(&quiet, 0, TARGET_PID, None);
    // Exactly at the window's edge: still quiet.
    let (_, t2) = key_with(&quiet, t1 + KEY_QUIET_WINDOW_MS, TARGET_PID, None);
    assert!(waited(t1 + KEY_QUIET_WINDOW_MS, t2) < 100);
    // One ms past it (counted from the last silent key): the full wait again.
    let (_, t3) = key_with(&quiet, t2 + KEY_QUIET_WINDOW_MS + 1, TARGET_PID, None);
    assert!(
        waited(t2 + KEY_QUIET_WINDOW_MS + 1, t3) >= 400,
        "{} ms",
        waited(t2 + KEY_QUIET_WINDOW_MS + 1, t3)
    );
}

#[test]
fn keys_a_refused_key_waits_for_nothing_and_leaves_the_memory_alone() {
    let quiet = KeyQuiet::default();
    // A killed run: nothing is sent, nothing is waited for, nothing is remembered.
    let os = button_os();
    os.refuse.set(Some(RefuseReason::StaleEpoch));
    let r = actuate_with(&os, &key_action(), None, &quiet);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::StaleEpoch));
    assert!(os.posted().is_empty());
    assert_eq!(os.slept_ms(), 0);
    // So the next key, in a new run, is a first key.
    let (_, end) = key_with(&quiet, 0, TARGET_PID, None);
    assert!(end >= 400, "{end} ms");

    // And a refusal in the middle of a quiet run does not erase it.
    let (_, t2) = key_with(&quiet, end, TARGET_PID, None);
    assert!(waited(end, t2) < 100);
    let os = button_os();
    os.refuse.set(Some(RefuseReason::StaleEpoch));
    let _ = actuate_with(&os, &key_action(), None, &quiet);
    let (_, t3) = key_with(&quiet, t2, TARGET_PID, None);
    assert!(waited(t2, t3) < 100, "{} ms", waited(t2, t3));
}

// ---------------------------------------------------------------------------
// Atlas' own windows.
// ---------------------------------------------------------------------------

#[test]
fn nothing_is_done_to_atlas_own_windows() {
    let at = (20.0, 20.0);
    let click = Action::ClickAt {
        x: at.0,
        y: at.1,
        button: MouseButton::Left,
        count: 1,
        mods: Default::default(),
    };
    for (action, target) in [
        (Action::Press, Some(3)),
        (Action::Raise, Some(3)),
        (Action::ShowMenu, Some(3)),
        (Action::SetValue("x".into()), Some(3)),
        (Action::TypeText("x".into()), None),
        (
            Action::MenuPath(vec!["Atlas".into(), "Quit Atlas".into()]),
            None,
        ),
        (Action::Hover { x: at.0, y: at.1 }, None),
        (click, None),
        (key_action().action, None),
    ] {
        let mut os = button_os();
        os.bound_pid = OWN_PID;
        os.at_point = Some(OWN_PID);
        let mut a = ra(action, target);
        a.pid = OWN_PID;
        let r = actuate(&os, &a, None);
        assert_eq!(
            r.delivery,
            Delivery::Refused(RefuseReason::OwnProcess),
            "{a:?}"
        );
        assert!(os.posted().is_empty(), "{a:?}: posted {:?}", os.posted());
        assert!(os.act_calls().is_empty(), "{a:?}: {:?}", os.act_calls());
    }
}

#[test]
fn another_app_is_opened_while_atlas_is_the_target() {
    let mut os = button_os();
    os.bound_pid = OWN_PID;
    let mut a = ra(Action::OpenApp("Google Chrome".into()), None);
    a.pid = OWN_PID;
    actuate(&os, &a, None);
    assert!(
        os.calls().iter().any(|c| matches!(c, Call::OpenApp(_))),
        "{:?}",
        os.calls()
    );
}

// ===========================================================================
// Acting like a person at the Mac: held keys, the menu of an element with no menu action,
// scrolling at a point and sideways, drags that apps notice, the system's own UI.
// ===========================================================================

fn mouse_flags(os: &FakeOs) -> Vec<(MouseKind, u64)> {
    os.posted()
        .into_iter()
        .filter_map(|e| match e.kind {
            RawEvent::Mouse { kind, flags, .. } => Some((kind, flags)),
            _ => None,
        })
        .collect()
}

#[test]
fn held_keys_are_on_the_button_events_and_on_nothing_else() {
    let os = button_os();
    let a = Action::ClickAt {
        x: 1.0,
        y: 2.0,
        button: MouseButton::Left,
        count: 1,
        mods: Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    };
    assert_eq!(actuate(&os, &ra(a, None), None).delivery, Delivery::Sent);
    let held = key_flags(&KeyCombo {
        cmd: true,
        shift: true,
        ..KeyCombo::default()
    });
    assert_ne!(held, 0);
    assert_eq!(
        mouse_flags(&os),
        vec![
            (MouseKind::Move, 0),
            (MouseKind::Down, held),
            (MouseKind::Up, held),
            (MouseKind::Restore, 0),
        ]
    );
    let os = button_os();
    actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 1), None), None);
    assert!(mouse_flags(&os).iter().all(|(_, f)| *f == 0));
}

#[test]
fn a_menu_of_an_element_without_the_action_is_a_right_click_on_its_middle() {
    let os = FakeOs::new(live(text_with_frame("AXRow", &[])));
    let r = actuate(&os, &ra(Action::ShowMenu, Some(2)), None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    let downs: Vec<_> = mouse_events(&os)
        .into_iter()
        .filter(|e| e.0 == MouseKind::Down)
        .collect();
    assert_eq!(
        downs,
        vec![(MouseKind::Down, MouseButton::Right, 1, (110.0, 40.0))]
    );
    assert!(!os.calls().iter().any(|c| matches!(c, Call::ShowMenu(_))));

    let mut secure = text_with_frame("AXTextField", &[]);
    secure.subrole = Some("AXSecureTextField".into());
    let os = FakeOs::new(live(secure));
    let r = actuate(&os, &ra(Action::ShowMenu, Some(2)), None);
    assert_eq!(r.delivery, Delivery::NotPerformed(AxErr::ActionUnsupported));
    assert!(os.posted().is_empty());
}

#[test]
fn a_scroll_by_turns_the_wheel_at_its_point_in_both_directions() {
    for (at, target, want) in [
        (Some((7.0, 8.0)), None, (7.0, 8.0)),
        (None, None, (400.0, 300.0)),
        (None, Some(4), (300.0, 220.0)),
    ] {
        let mut os = scroll_area_os();
        os.window = Some(frame(0.0, 0.0, 800.0, 600.0));
        let want = if target.is_some() {
            let f = os.target.borrow().as_ref().unwrap().facts.frame.unwrap();
            (f.x + f.w / 2.0, f.y + f.h / 2.0)
        } else {
            want
        };
        let a = Action::ScrollBy { at, dx: 2, dy: -1 };
        let r = actuate(&os, &ra(a, target), None);
        assert_eq!(r.delivery, Delivery::Sent);
        assert_eq!(tags(&os), vec!["move", "wheel", "restore"]);
        assert_eq!(
            os.posted()[1].kind,
            RawEvent::Wheel {
                x: want.0,
                y: want.1,
                dx: -2 * LINES_PER_PAGE,
                dy: LINES_PER_PAGE,
            }
        );
    }
    let mut os = scroll_area_os();
    os.at_point = Some(777);
    let a = Action::ScrollBy {
        at: Some((7.0, 8.0)),
        dx: 1,
        dy: 0,
    };
    let r = actuate(&os, &ra(a, None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.posted().is_empty());
}

#[test]
fn twenty_pages_are_twenty_pages() {
    let os = scroll_area_os();
    actuate(&os, &ra(Action::Scroll { dy: 20 }, Some(4)), None);
    assert_eq!(scroll_delta(&os), -20 * LINES_PER_PAGE);
}

#[test]
fn a_drag_holds_before_it_moves_and_rests_before_it_drops() {
    let os = button_os();
    let a = Action::DragAt {
        from: (10.0, 10.0),
        to: (90.0, 50.0),
    };
    actuate(&os, &ra(a, None), None);
    let slept: Vec<u64> = os
        .calls()
        .iter()
        .filter_map(|c| match c {
            Call::Sleep(ms) => Some(*ms),
            _ => None,
        })
        .collect();
    assert!(
        slept.iter().filter(|ms| **ms >= 60).count() >= 2,
        "{slept:?}"
    );
}

#[test]
fn the_systems_own_ui_over_the_app_is_clickable_unless_it_is_secure_or_would_delete() {
    let click_on = |ui: Option<SystemUi>| {
        let mut os = button_os();
        os.at_point = Some(777);
        os.system_ui = ui;
        let r = actuate(&os, &ra(click(1.0, 2.0, MouseButton::Left, 1), None), None);
        (r.delivery, os.posted().len())
    };
    let ui = |labels: &[&str]| SystemUi {
        secure: false,
        labels: labels.iter().map(|l| l.to_string()).collect(),
    };
    assert_eq!(click_on(Some(ui(&["Safari"]))).0, Delivery::Sent);
    for labels in [&["Empty Trash"][..], &["", "Remove from Dock"], &["Delete"]] {
        assert_eq!(
            click_on(Some(ui(labels))),
            (Delivery::Refused(RefuseReason::Blocked), 0),
            "{labels:?}"
        );
    }
    let secure = SystemUi {
        secure: true,
        labels: vec![],
    };
    assert_eq!(
        click_on(Some(secure)),
        (Delivery::Refused(RefuseReason::SecureField), 0)
    );
    // Any other process stays in the way.
    assert_eq!(
        click_on(None),
        (Delivery::Refused(RefuseReason::Covered), 0)
    );
}

#[test]
fn password_and_permission_dialogs_are_not_system_ui_atlas_may_click() {
    for b in [
        "com.apple.SecurityAgent",
        "com.apple.UserNotificationCenter",
        "com.apple.accessibility.universalAccessAuthWarn",
        "com.apple.loginwindow",
        "com.apple.LocalAuthentication.UIAgent",
        "com.apple.systempreferences",
    ] {
        assert!(!SYSTEM_UI_BUNDLES.contains(&b), "{b}");
    }
}

/// On macOS 27.3 with the search panel open: the app with the keyboard and the owner of the panel's window
/// are both `com.apple.campo` (the Siri AI app), the panel on window layer 23; no `com.apple.Spotlight` runs.
#[test]
fn spotlights_panel_is_known_on_macos_27_and_before() {
    const PANEL: KeyboardIn = KeyboardIn {
        search_field: true,
        system_dialog: true,
    };
    let nowhere = KeyboardIn::default();
    assert!(is_spotlight_panel("com.apple.Spotlight", 23, nowhere));
    assert!(is_spotlight_panel("com.apple.campo", 23, PANEL));
    // An ordinary Siri AI window is a chat: the query and return would be sent to it.
    assert!(!is_spotlight_panel("com.apple.campo", 0, PANEL));
    // The panel is still on screen, but the keyboard is in a chat, in the chat list's search, or unreadable.
    for (search_field, system_dialog) in [(false, false), (true, false), (false, true)] {
        let k = KeyboardIn {
            search_field,
            system_dialog,
        };
        assert!(!is_spotlight_panel("com.apple.campo", 23, k), "{k:?}");
    }
    for b in ["com.apple.systempreferences", "com.apple.dock", ""] {
        assert!(!is_spotlight_panel(b, 23, PANEL), "{b}");
    }
}

#[test]
fn nothing_is_dropped_on_the_systems_own_ui() {
    // A drop on the Dock's Trash deletes, and its label is only "Trash": no drop there at all.
    let mut os = button_os();
    os.at_point = Some(777);
    os.system_ui = Some(SystemUi {
        secure: false,
        labels: vec!["Trash".to_string()],
    });
    let a = Action::DragAt {
        from: (1.0, 1.0),
        to: (50.0, 60.0),
    };
    let r = actuate(&os, &ra(a, None), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.posted().is_empty());
}

#[test]
fn a_click_or_drag_that_names_an_element_is_refused_when_another_one_is_on_top() {
    let drag = Action::DragAt {
        from: (1.0, 2.0),
        to: (50.0, 60.0),
    };
    for a in [click(1.0, 2.0, MouseButton::Left, 1), drag] {
        for (target, want) in [
            (Some(3), Delivery::Refused(RefuseReason::Covered)),
            (None, Delivery::Sent),
        ] {
            let os = button_os();
            os.hit_within.set(Some(false));
            let r = actuate(&os, &ra(a.clone(), target), None);
            assert_eq!(r.delivery, want, "{a:?} {target:?}");
        }
    }
}

// ---- panels, menus that just opened, and late echoes

#[test]
fn keys_and_text_for_an_open_or_save_panel_go_through_the_keyboard_not_the_pid() {
    // The panel runs in a process of its own: events posted to the app's pid never reached it.
    let os = field_os();
    os.app_focus.set(AppFocus::Target);
    os.frontmost.set(Some(TARGET_PID));
    os.file_panel.set(true);
    actuate(&os, &type_hello(), None);
    assert!(os.posted().is_empty(), "{:?}", os.posted());
    assert!(!os.hid_posts.borrow().is_empty());

    os.hid_posts.borrow_mut().clear();
    let r = actuate(&os, &ra(Action::Key(combo_of("cmd+shift+g")), None), None);
    assert_eq!(r.delivery, Delivery::Sent);
    assert!(os.posted().is_empty());
    // cmd, shift, g and back, like a real keyboard.
    assert_eq!(os.hid_posts.borrow().len(), 6);
}

#[test]
fn panel_text_is_not_sent_to_the_keyboard_when_another_app_has_it() {
    let os = field_os();
    os.app_focus.set(AppFocus::Target);
    os.frontmost.set(Some(TARGET_PID + 1));
    // The app cannot be brought to the front.
    os.activate_code.set(-25204);
    os.file_panel.set(true);
    for a in [type_hello(), ra(Action::Key(combo_of("return")), None)] {
        let r = actuate(&os, &a, None);
        assert!(!matches!(r.delivery, Delivery::Sent), "{r:?}");
    }
    assert!(os.hid_posts.borrow().is_empty());
}

#[test]
fn a_hit_test_that_lags_behind_the_screen_is_asked_again() {
    // Chromium answers the first look after a change from its last hit: a menu that just opened.
    let os = stubborn_field_os();
    os.hit_within.set(Some(true));
    *os.hit_script.borrow_mut() = vec![Some(false)];
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Sent, "{r:?}");
}

/// A field that shows what was sent to it only after a few looks (keys that travel through the keyboard).
struct LateField {
    shown: String,
    /// What it will show, and after how many looks.
    coming: std::collections::VecDeque<(u32, String)>,
    text: String,
}

impl LateField {
    fn becomes(&mut self, v: &str) {
        self.text = v.to_string();
        self.coming.push_back((3, self.text.clone()));
    }
}

impl TypeIo for LateField {
    fn may_continue(&mut self) -> Result<(), RefuseReason> {
        Ok(())
    }
    fn post_collapse(&mut self) -> Result<(), PostErr> {
        Ok(())
    }
    fn post_select_all(&mut self) -> Result<(), PostErr> {
        Ok(())
    }
    fn post_delete_selection(&mut self) -> Result<(), PostErr> {
        self.becomes("");
        Ok(())
    }
    fn post_text(&mut self, chunk: &str) -> Result<(), PostErr> {
        let v = format!("{}{chunk}", self.text);
        self.becomes(&v);
        Ok(())
    }
    fn read_value(&mut self) -> Option<String> {
        if let Some((left, _)) = self.coming.front_mut() {
            *left -= 1;
            if *left == 0 {
                self.shown = self.coming.pop_front().unwrap().1;
            }
        }
        Some(self.shown.clone())
    }
    fn sleep_ms(&mut self, _ms: u64) {}
}

#[test]
fn a_replaced_field_that_empties_late_still_gets_the_whole_text() {
    // The old value can be read before the deletion lands: no echo would match it, and the typing
    // would stop after the first 20 characters.
    let text = "/private/tmp/atlas-eval-e71BpJ/and/some/more";
    let mut io = LateField {
        shown: "Untitled 2".into(),
        coming: Default::default(),
        text: String::new(),
    };
    let r = run_typing(
        &crate::atlas::typing::plan_replace(text),
        &mut io,
        &Pacing::default(),
    );
    assert_eq!(r.outcome, TypingOutcome::Echoed);
    assert_eq!(io.text, text);
}

#[test]
fn a_covered_point_stays_covered_when_the_next_look_fails() {
    let os = stubborn_field_os();
    os.hit_within.set(None);
    *os.hit_script.borrow_mut() = vec![Some(false)];
    let r = actuate(&os, &type_hello(), None);
    assert_eq!(r.delivery, Delivery::Refused(RefuseReason::Covered));
    assert!(os.typed_downs().is_empty());
}

#[test]
fn nothing_meant_for_a_panel_goes_into_spotlight() {
    // Spotlight has the keyboard without being the app in front.
    let os = field_os();
    os.app_focus.set(AppFocus::Target);
    os.file_panel.set(true);
    os.spotlight_up_already.set(true);
    for a in [type_hello(), ra(Action::Key(combo_of("return")), None)] {
        let r = actuate(&os, &a, None);
        assert!(!matches!(r.delivery, Delivery::Sent), "{r:?}");
    }
    assert!(os.hid_posts.borrow().is_empty());
}

#[test]
fn the_way_to_a_panel_is_known_before_the_last_check_not_after_it() {
    // Finding the panel reads a chain of elements: a stop that comes meanwhile must still count.
    let os = field_os();
    os.app_focus.set(AppFocus::Target);
    os.kill_on_panel_look.set(true);
    for a in [type_hello(), ra(Action::Key(combo_of("return")), None)] {
        os.refuse.set(None);
        let r = actuate(&os, &a, None);
        assert_eq!(
            r.delivery,
            Delivery::Refused(RefuseReason::UserActive),
            "{r:?}"
        );
    }
    assert!(os.posted().is_empty(), "{:?}", os.posted());
}

#[test]
fn a_picked_menu_item_is_given_time_to_take_effect() {
    // A web page's list hands the choice over a moment late: "Norway" and then "Save draft" 120 ms later
    // would save the form without the choice.
    for (role, waits) in [("AXMenuItem", true), ("AXButton", false)] {
        let os = FakeOs::new(live(facts(role, &["press"])));
        os.act_events.borrow_mut().push(e_layout(TARGET_PID, 5));
        let r = actuate(&os, &ra(Action::Press, Some(3)), None);
        assert_eq!(r.delivery, Delivery::Sent);
        assert_eq!(os.slept_ms() >= 300, waits, "{role}: {}", os.slept_ms());
    }
}

// ---------------------------------------------------------------------------
// A click whose app sends no event would use the whole 150 ms before the tree is looked at. The tree is
// looked at while waiting too; the limit and what counts as a change are the same.
// ---------------------------------------------------------------------------

type Tree = [(u64, Option<u64>)];

/// `action` on an app that sends no event and whose tree is `tree`: the outcome and the clock after it.
fn on_tree(
    os: FakeOs,
    action: &ResolvedAction,
    tree: &Tree,
    cost: u64,
) -> (VerifyOutcome, u64, u32) {
    os.tree_from.borrow_mut().extend_from_slice(tree);
    os.tree_cost_ms.set(cost);
    let r = actuate(&os, action, None);
    assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    (r.verify, os.clock_ms.get(), os.tree_looks.get())
}

fn early_cases() -> Vec<(&'static str, ResolvedAction)> {
    let drag = Action::DragAt {
        from: (1.0, 1.0),
        to: (9.0, 9.0),
    };
    vec![
        ("press", ra(Action::Press, Some(3))),
        ("show menu", ra(Action::ShowMenu, Some(3))),
        ("click", ra(click(1.0, 2.0, MouseButton::Left, 1), None)),
        ("drag", ra(drag, None)),
    ]
}

#[test]
fn a_changed_tree_ends_the_wait_of_a_click_a_press_and_a_drag_early() {
    for (name, action) in early_cases() {
        // What the act itself takes, on a tree that never changes: all of the limit is the wait.
        let (v, full, _) = on_tree(button_os(), &action, &[(0, None)], 0);
        assert_eq!(v, VerifyOutcome::NoEvidence, "{name}");
        let acted = full - VERIFY_WAIT_MS;
        let (v, end, _) = on_tree(button_os(), &action, &[(0, None), (acted + 40, Some(7))], 0);
        assert_eq!(v, VerifyOutcome::Verified, "{name}");
        // The pointer went there: what only its visit shows has to be over first.
        let rest = match name {
            "click" | "drag" => POINTER_REST_MS,
            _ => VERIFY_POLL_MS,
        };
        assert!(
            end - acted <= 40 + VERIFY_POLL_MS + rest,
            "{name}: {}",
            end - acted
        );
    }
}

#[test]
fn a_tree_that_changes_back_or_goes_on_changing_is_judged_at_the_limit_as_before() {
    let press = ra(Action::Press, Some(3));
    // A hover effect that goes when the pointer is put back: nothing happened.
    let blink = [(0, None), (20, Some(7)), (45, None)];
    let (v, end, _) = on_tree(button_os(), &press, &blink, 0);
    assert_eq!((v, end), (VerifyOutcome::NoEvidence, VERIFY_WAIT_MS));
    // Something still moves: not a screen to read yet.
    let moving: Vec<_> = (0..40).map(|i| (i * 10, Some(i))).collect();
    let (v, end, _) = on_tree(button_os(), &press, &moving, 0);
    assert_eq!((v, end), (VerifyOutcome::Verified, VERIFY_WAIT_MS));
    // Too late: as before.
    let late = [(0, None), (VERIFY_WAIT_MS + 1, Some(7))];
    let (v, _, _) = on_tree(button_os(), &press, &late, 0);
    assert_eq!(v, VerifyOutcome::NoEvidence);
}

#[test]
fn looking_at_the_tree_early_never_makes_the_wait_longer() {
    let press = ra(Action::Press, Some(3));
    for cost in [0, 10, 17, 40, 60, 124, 125, 126, 138, 400] {
        let (v, end, looks) = on_tree(button_os(), &press, &[(0, None)], cost);
        assert_eq!(v, VerifyOutcome::NoEvidence, "{cost}");
        // The look at the end is the one there always was.
        assert!(
            end <= VERIFY_WAIT_MS + VERIFY_POLL_MS + cost,
            "{cost}: {end}"
        );
        assert!(cost <= 125 || looks == 1, "{cost}: {looks} looks");
    }
}

#[test]
fn a_scroll_ends_when_the_page_has_come_to_rest_and_means_what_it_did() {
    for action in [
        scroll_action(),
        ra(
            Action::ScrollBy {
                at: None,
                dx: 3,
                dy: 0,
            },
            Some(4),
        ),
    ] {
        // It moves for 120 ms, with a pause of 40 in it.
        let moving = [
            (0, None),
            (30, Some(1)),
            (70, Some(2)),
            (110, Some(3)),
            (150, Some(4)),
        ];
        let (v, end, _) = on_tree(scroll_area_os(), &action, &moving, 0);
        assert!((250..=300).contains(&end), "{action:?}: {end}");
        // A changed tree is no evidence for a scroll, early or late.
        assert_eq!(v, VerifyOutcome::NoEvidence, "{action:?}");
        let (v, end, _) = on_tree(scroll_area_os(), &action, &[(0, None)], 0);
        assert!(end >= SLOW_VERIFY_WAIT_MS, "{action:?}: {end}");
        assert_eq!(v, VerifyOutcome::NoEvidence, "{action:?}");
    }
}

#[test]
fn a_key_and_a_menu_path_wait_for_their_event_as_before() {
    for (name, action) in [("key", key_action()), ("menu path", menu_action())] {
        let (v, end, looks) = on_tree(button_os(), &action, &[(0, None), (30, Some(7))], 0);
        assert_eq!(v, VerifyOutcome::Verified, "{name}");
        assert_eq!((end, looks), (SLOW_VERIFY_WAIT_MS, 1), "{name}");
    }
}

// ---------------------------------------------------------------------------
// A link opened with the browser in front gets no activation (the tracker drops the one of an app that is in
// front already): waiting 2 s for one would leave it unverified.
// ---------------------------------------------------------------------------

/// The browser in front (pid 100): its page from each time on (`None`: not readable), and events.
struct Browser {
    clock: Cell<u64>,
    pages: Vec<(u64, Option<(u64, &'static str)>)>,
    /// The address of the page from each time on; empty: this browser tells none.
    addresses: Vec<(u64, Option<&'static str>)>,
    events: RefCell<Vec<(u64, DeskEvent)>>,
    stopped_at: u64,
}

impl LinkIo for Browser {
    fn drain_events(&self) -> Vec<DeskEvent> {
        let now = self.clock.get();
        let (due, later) = self
            .events
            .take()
            .into_iter()
            .partition(|(at, _)| *at <= now);
        self.events.replace(later);
        let due: Vec<(u64, DeskEvent)> = due;
        due.into_iter().map(|(_, e)| e).collect()
    }
    fn front_page(&self) -> Option<FrontPage> {
        let now = self.clock.get();
        let (window, title) = self.pages.iter().rev().find(|(t, _)| *t <= now)?.1?;
        Some(FrontPage {
            window,
            title: title.to_string(),
            address: self
                .addresses
                .iter()
                .rev()
                .find(|(t, _)| *t <= now)
                .and_then(|(_, a)| a.map(str::to_string)),
        })
    }
    fn may_continue(&self) -> bool {
        self.clock.get() < self.stopped_at
    }
    fn sleep_ms(&self, ms: u64) {
        self.clock.set(self.clock.get() + ms);
    }
    fn now_ms(&self) -> u64 {
        self.clock.get()
    }
}

/// A link opened over the page `(1, "Old")`: the outcome and how long it took.
fn link(
    pages: &[(u64, Option<(u64, &'static str)>)],
    events: Vec<(u64, DeskEvent)>,
) -> (VerifyOutcome, u64) {
    link_with(pages, &[], events)
}

const A: Option<&str> = Some("https://a.example/");
const B: Option<&str> = Some("https://b.example/");

/// `link` to `B` in a browser that tells the address of its page.
fn link_with(
    pages: &[(u64, Option<(u64, &'static str)>)],
    addresses: &[(u64, Option<&'static str>)],
    events: Vec<(u64, DeskEvent)>,
) -> (VerifyOutcome, u64) {
    link_to(B.unwrap(), pages, addresses, events)
}

fn link_to(
    url: &str,
    pages: &[(u64, Option<(u64, &'static str)>)],
    addresses: &[(u64, Option<&'static str>)],
    events: Vec<(u64, DeskEvent)>,
) -> (VerifyOutcome, u64) {
    let io = Browser {
        clock: Cell::new(0),
        pages: pages.to_vec(),
        addresses: addresses.to_vec(),
        events: RefCell::new(events),
        stopped_at: u64::MAX,
    };
    let before = io.front_page().unwrap();
    (link_opened(&io, TARGET_PID, url, &before), io.clock.get())
}

const OLD: Option<(u64, &str)> = Some((1, "Old"));

#[test]
fn a_link_in_the_browser_in_front_is_open_when_the_new_page_is_at_rest() {
    for (why, pages, addresses) in [
        (
            "a new tab",
            vec![
                (0, OLD),
                (100, Some((1, "b.example"))),
                (350, Some((1, "Example"))),
            ],
            vec![(0, A), (100, B)],
        ),
        (
            "a new window of the same title",
            vec![(0, OLD), (350, Some((2, "Old")))],
            vec![],
        ),
        (
            "read again later",
            vec![(0, OLD), (100, None), (350, Some((1, "Example")))],
            vec![(0, A), (350, B)],
        ),
    ] {
        let (v, took) = link_with(&pages, &addresses, vec![]);
        assert_eq!(v, VerifyOutcome::Verified, "{why}");
        let rest = 350 + LINK_REST_MS;
        assert!(
            (rest..=rest + 2 * VERIFY_POLL_MS).contains(&took),
            "{why}: {took}"
        );
    }
    // A title that never rests: the page is a new one all the same.
    let ticking: Vec<_> = (0..40)
        .map(|i| {
            (
                i * 100,
                if i == 0 {
                    OLD
                } else {
                    Some((1, ["a", "b"][i as usize % 2]))
                },
            )
        })
        .collect();
    for (addresses, want) in [
        (vec![(0, A), (100, B)], VerifyOutcome::Verified),
        // Without an address it may as well be the old one, which counts something.
        (vec![], VerifyOutcome::NoEvidence),
    ] {
        let (v, took) = link_with(&ticking, &addresses, vec![]);
        assert_eq!(v, want);
        assert!(
            (LINK_OPEN_MS..=LINK_OPEN_MS + VERIFY_POLL_MS).contains(&took),
            "{took}"
        );
    }
}

#[test]
fn a_changed_title_without_an_address_ends_the_wait_and_proves_nothing() {
    let pages = [(0, OLD), (350, Some((1, "Old (3)")))];
    // Known on neither side, only before, only after.
    for addresses in [vec![], vec![(0, A), (350, None)], vec![(0, None), (350, B)]] {
        let (v, took) = link_with(&pages, &addresses, vec![]);
        assert_eq!(v, VerifyOutcome::NoEvidence, "{addresses:?}");
        let rest = 350 + LINK_REST_MS;
        assert!((rest..=rest + 2 * VERIFY_POLL_MS).contains(&took), "{took}");
    }
}

#[test]
fn an_old_page_that_moves_on_within_its_own_site_is_not_the_opened_link() {
    let inbox = Some("https://www.mail.example/inbox");
    let next = Some("https://mail.example/inbox/3");
    let other = "https://b.example/x";
    let pages = [(0, OLD), (100, Some((1, "Mail 3")))];
    let (v, took) = link_to(other, &pages, &[(0, inbox), (100, next)], vec![]);
    assert_eq!(v, VerifyOutcome::NoEvidence);
    assert!(took >= LINK_SEEN_MS, "it went on waiting: {took}");
    for (why, url, addresses) in [
        (
            "then it opened",
            other,
            vec![(0, inbox), (100, next), (500, B)],
        ),
        ("sent elsewhere", other, vec![(0, inbox), (100, A)]),
        (
            "a link in the same site",
            "https://mail.example/inbox/3",
            vec![(0, inbox), (100, next)],
        ),
        (
            "no host to compare",
            "nothing",
            vec![(0, inbox), (100, next)],
        ),
    ] {
        let (v, _) = link_to(url, &pages, &addresses, vec![]);
        assert_eq!(v, VerifyOutcome::Verified, "{why}");
    }
    let window = [(0, OLD), (100, Some((2, "Mail 3")))];
    let (v, _) = link_to(other, &window, &[(0, inbox), (100, next)], vec![]);
    assert_eq!(v, VerifyOutcome::Verified, "another window");
}

#[test]
fn a_busy_old_page_that_keeps_its_title_is_not_the_opened_link() {
    // A page that plays or scrolls sends events of every kind; the late activation of the browser itself too.
    let busy = || {
        let mut events = vec![(30, e_activated(TARGET_PID, 30))];
        for t in (0..3_000).step_by(20) {
            events.push((t, e_layout(TARGET_PID, t)));
            events.push((
                t,
                DeskEvent::Focus {
                    pid: TARGET_PID,
                    at_ms: t,
                },
            ));
        }
        events
    };
    for pages in [vec![(0, OLD)], vec![(0, OLD), (100, None)]] {
        let (v, took) = link(&pages, busy());
        assert_eq!(v, VerifyOutcome::NoEvidence, "{pages:?}");
        assert!(
            (LINK_SEEN_MS..=LINK_SEEN_MS + VERIFY_POLL_MS).contains(&took),
            "{took}"
        );
    }
}

#[test]
fn another_app_that_comes_to_the_front_ends_the_wait_for_a_link_and_proves_nothing() {
    let (v, took) = link(&[(0, OLD)], vec![(200, e_activated(TARGET_PID + 1, 200))]);
    assert_eq!(v, VerifyOutcome::NoEvidence);
    assert!(took <= 200 + VERIFY_POLL_MS, "{took}");
}

#[test]
fn a_stop_ends_the_wait_for_a_link() {
    let io = Browser {
        clock: Cell::new(0),
        pages: vec![(0, OLD)],
        addresses: vec![],
        events: RefCell::new(vec![]),
        stopped_at: 100,
    };
    let before = io.front_page().unwrap();
    assert_eq!(
        link_opened(&io, TARGET_PID, "https://b.example/", &before),
        VerifyOutcome::NoEvidence
    );
    assert!(io.clock.get() <= 100 + VERIFY_POLL_MS);
}

#[test]
fn where_the_browser_tells_the_address_it_decides_whether_the_page_is_another_one() {
    let (a, b) = (A, B);
    // The old page counts its messages in its title, or its address cannot be read for once.
    let counting = [(0, OLD), (100, Some((1, "(1) Old")))];
    for addresses in [vec![(0, a)], vec![(0, a), (100, None)]] {
        let (v, _) = link_with(&counting, &addresses, vec![]);
        assert_eq!(v, VerifyOutcome::NoEvidence, "{addresses:?}");
    }
    // The page counts from its address on, also under the same title; another window counts at once.
    for (pages, addresses, from) in [
        (counting.to_vec(), vec![(0, a), (300, b)], 300),
        (vec![(0, OLD)], vec![(0, a), (300, b)], 300),
        (vec![(0, OLD), (200, Some((2, "Old")))], vec![(0, a)], 200),
    ] {
        let (v, took) = link_with(&pages, &addresses, vec![]);
        assert_eq!(v, VerifyOutcome::Verified, "{pages:?}");
        let rest = from + LINK_REST_MS;
        assert!((rest..=rest + 2 * VERIFY_POLL_MS).contains(&took), "{took}");
    }
}

#[test]
fn what_shows_only_while_the_pointer_is_there_is_no_evidence_of_a_click() {
    let text = || FakeOs::new(live(text_with_frame("AXStaticText", &[])));
    let mut cases: Vec<_> = early_cases()
        .into_iter()
        .filter(|(name, _)| ["click", "drag"].contains(name))
        .collect();
    // Neither has an action of its own there: both end as a click of the real pointer.
    cases.push(("press on a text", ra(Action::Press, Some(3))));
    cases.push(("menu of a text", ra(Action::ShowMenu, Some(3))));
    for (name, action) in cases {
        let (v, full, _) = on_tree(text(), &action, &[(0, None)], 0);
        assert_eq!(v, VerifyOutcome::NoEvidence, "{name}");
        let acted = full - VERIFY_WAIT_MS;
        let visit = [(0, None), (acted + 20, Some(7)), (acted + 90, None)];
        let (v, end, _) = on_tree(text(), &action, &visit, 0);
        assert_eq!((v, end), (VerifyOutcome::NoEvidence, full), "{name}");
        let (v, end, _) = on_tree(text(), &action, &[(0, None), (acted + 20, Some(7))], 0);
        assert_eq!(v, VerifyOutcome::Verified, "{name}");
        assert!(
            end < full,
            "{name}: a real change still ends the wait early"
        );
    }
}

#[test]
fn an_app_that_stopped_answering_costs_one_long_look_not_two() {
    // The snapshot took 10 ms; since then a look runs into its limit.
    let os = button_os();
    os.tree_told_ms.set(Some(10));
    let (v, end, _) = on_tree(os, &ra(Action::Press, Some(3)), &[(0, None)], 2_000);
    assert_eq!(v, VerifyOutcome::NoEvidence);
    assert!(end <= VERIFY_WAIT_MS + VERIFY_POLL_MS + 2_000, "{end}");
}

#[test]
fn after_a_look_that_ran_out_of_time_a_stuck_app_is_not_looked_at_again_and_a_slow_one_is() {
    // The tree reads as changed at the limit either way: from a stuck app because it is cut off.
    for (stuck, want, looks) in [
        (true, VerifyOutcome::NoEvidence, 1),
        (false, VerifyOutcome::Verified, 2),
    ] {
        let os = button_os();
        os.tree_told_ms.set(Some(10));
        os.stuck.set(stuck);
        let press = ra(Action::Press, Some(3));
        let (v, end, looked) = on_tree(os, &press, &[(0, Some(7))], 400);
        assert_eq!((v, looked), (want, looks), "stuck: {stuck}");
        assert!(!stuck || end <= VERIFY_WAIT_MS + VERIFY_POLL_MS, "{end}");
    }
}

#[test]
fn within_the_site_of_the_link_only_the_link_itself_is_the_opened_page() {
    let old = "https://www.shop.example/list";
    let pages = [(0, OLD), (100, Some((1, "Shop")))];
    let opened = |url: &str, now: &'static str| {
        link_to(url, &pages, &[(0, Some(old)), (100, Some(now))], vec![])
    };
    let item = "https://shop.example/item/3";
    for (why, url, now) in [
        ("as it is", item, item),
        ("a slash more", item, "https://shop.example/item/3/"),
        ("a slash less", "https://shop.example/item/3/", item),
        (
            "http to https, with www",
            "http://shop.example/item/3",
            "https://www.shop.example/item/3",
        ),
        (
            "its query",
            "https://shop.example/list?page=2",
            "https://shop.example/list?page=2",
        ),
        ("a place in it", item, "https://shop.example/item/3#top"),
        (
            "its place",
            "https://shop.example/list#new",
            "https://shop.example/list#new",
        ),
    ] {
        assert_eq!(opened(url, now).0, VerifyOutcome::Verified, "{why}");
    }
    for (why, url, now) in [
        (
            "a hash by itself",
            item,
            "https://www.shop.example/list#row-9",
        ),
        (
            "a query by itself",
            item,
            "https://www.shop.example/list?page=2",
        ),
        ("sent to a third path", item, "https://shop.example/login"),
        (
            "another query",
            "https://shop.example/item?id=3",
            "https://shop.example/item?id=4",
        ),
        (
            "no query",
            "https://shop.example/item?id=3",
            "https://shop.example/item",
        ),
        (
            "another place",
            "https://shop.example/list#new",
            "https://www.shop.example/list#old",
        ),
        (
            "another case of the path",
            item,
            "https://shop.example/Item/3",
        ),
    ] {
        let (v, took) = opened(url, now);
        assert_eq!(v, VerifyOutcome::NoEvidence, "{why}");
        let rest = 100 + LINK_REST_MS;
        assert!(
            (rest..=rest + 2 * VERIFY_POLL_MS).contains(&took),
            "{why}: {took}"
        );
    }
    // The old page was the link already, but for its place: it scrolls by itself.
    let (v, _) = opened(
        "https://shop.example/list",
        "https://www.shop.example/list#row-9",
    );
    assert_eq!(v, VerifyOutcome::NoEvidence);
    // The link to the page that is there already: nothing to see, as before.
    let same = [(0, Some(old))];
    let (v, _) = link_to(old, &[(0, OLD)], &same, vec![]);
    assert_eq!(v, VerifyOutcome::NoEvidence);
}

// ---- typing over a selection, and selecting words by the text's own range (a word selected with a double
// click must not be kept, as in "TuesdayFriday")

/// A focused text that holds `value`, with `chosen` (start, length) selected from `from_ms` on.
fn text_with(value: &str, from_ms: u64, chosen: (usize, usize)) -> FakeOs {
    let os = field_os();
    *os.value.borrow_mut() = Some(value.into());
    os.chosen.set(Some((from_ms, chosen.0, chosen.1)));
    os
}

fn value_of(os: &FakeOs) -> String {
    os.value.borrow().clone().unwrap()
}

fn over(os: &FakeOs, text: &str) -> Actuation {
    let a = Action::TypeOver {
        text: text.into(),
        must: true,
    };
    actuate_with(os, &ra(a, Some(3)), None, &os.memory)
}

fn select(os: &FakeOs, words: &str) -> Actuation {
    let a = Action::SelectText(words.into());
    actuate_with(os, &ra(a, Some(3)), None, &os.memory)
}

/// A key or click of Atlas that selects `chosen` in the focused text, `late` ms after it went out.
fn selects_with(os: &FakeOs, a: Action, late: u64, chosen: (usize, usize)) {
    os.act_selects.set(Some((late, chosen.0, chosen.1)));
    let r = actuate_with(os, &ra(a, None), None, &os.memory);
    assert_eq!(r.delivery, Delivery::Sent);
    os.posts.borrow_mut().clear();
}

fn double_click() -> Action {
    click(100.0, 100.0, MouseButton::Left, 2)
}

fn shift_right() -> Action {
    Action::Key(KeyCombo {
        shift: true,
        ..combo("right")
    })
}

const VERIFIED: Actuation = Actuation {
    delivery: Delivery::Sent,
    verify: VerifyOutcome::Verified,
};

#[test]
fn text_typed_over_a_selection_takes_its_place() {
    // Selected at once, and only after a moment: the app tells it late after a double click.
    for from_ms in [0, 120] {
        let os = text_with("cake Wednesday, ok", 0, (0, 0));
        selects_with(&os, double_click(), from_ms, (5, 9));
        assert_eq!(over(&os, "Thursday"), VERIFIED, "{from_ms}");
        assert_eq!(value_of(&os), "cake Thursday, ok", "{from_ms}");
    }
}

#[test]
fn text_is_not_put_beside_words_that_should_have_been_selected() {
    let os = text_with("cake Wednesday", 0, (14, 0));
    assert_eq!(
        over(&os, "Thursday").delivery,
        Delivery::NotPerformed(AxErr::NothingSelected)
    );
    assert_eq!(value_of(&os), "cake Wednesday");
    assert!(os.posted().is_empty());
    // An empty text has nothing to replace.
    let os = text_with("", 0, (0, 0));
    assert_eq!(over(&os, "Thursday"), VERIFIED);
    assert_eq!(value_of(&os), "Thursday");
    // Not readable: as for `type`, nothing is typed over unseen.
    let os = field_os();
    *os.value.borrow_mut() = Some("cake".into());
    assert_eq!(
        over(&os, "x").delivery,
        Delivery::NotPerformed(AxErr::AttributeUnsupported)
    );
    assert!(os.posted().is_empty());
}

#[test]
fn a_field_that_was_only_entered_is_typed_over_when_it_selected_its_text() {
    let a = Action::TypeOver {
        text: "new".into(),
        must: false,
    };
    // Chrome selects the address when its field is entered: the new one must not be put behind it.
    for (selected, len, want) in [(true, 3, "new"), (false, 0, "oldnew")] {
        let mut f = text_field();
        f.has_selection = Some(selected);
        let os = FakeOs::new(live(f));
        *os.value.borrow_mut() = Some("old".into());
        os.chosen.set(Some((0, 3, 0)));
        let enters = click(100.0, 100.0, MouseButton::Left, 1);
        selects_with(&os, enters, 0, (3 - len, len));
        let r = actuate_with(&os, &ra(a.clone(), Some(3)), None, &os.memory);
        assert_eq!(r, VERIFIED);
        assert_eq!(value_of(&os), want);
    }
}

#[test]
fn words_are_selected_by_their_place_in_the_text() {
    // UTF-16 units, as accessibility counts them: the emoji are two each.
    let os = text_with("🎂🎂 cake Wednesday", 0, (0, 0));
    assert_eq!(select(&os, "Wednesday"), VERIFIED);
    assert_eq!(os.selected_range(NodeId(3)), Some((10, 9)));
    assert!(os.posted().is_empty(), "no key and no click");
    assert_eq!(over(&os, "Friday"), VERIFIED);
    assert_eq!(value_of(&os), "🎂🎂 cake Friday");
}

#[test]
fn words_that_are_not_there_or_there_more_than_once_select_nothing() {
    for (value, words, want) in [
        ("a cake", "bread", AxErr::WordsNotThere),
        ("cake and cake", "cake", AxErr::WordsNotUnique),
        ("a cake", "", AxErr::IllegalArgument),
    ] {
        let os = text_with(value, 0, (0, 0));
        assert_eq!(
            select(&os, words).delivery,
            Delivery::NotPerformed(want),
            "{words}"
        );
        assert_eq!(os.selected_range(NodeId(3)), Some((0, 0)), "{words}");
    }
}

#[test]
fn a_selection_the_app_does_not_make_is_not_reported_as_made() {
    let os = text_with("a cake", 0, (0, 0));
    os.select_applies.set(false);
    assert_eq!(
        select(&os, "cake").delivery,
        Delivery::NotPerformed(AxErr::ActionUnsupported)
    );
    let os = text_with("a cake", 0, (0, 0));
    os.select_code.set(-25205);
    assert!(matches!(
        select(&os, "cake").delivery,
        Delivery::NotPerformed(_)
    ));
}

#[test]
fn a_password_field_takes_neither() {
    let mut f = text_field();
    f.subrole = Some("AXSecureTextField".into());
    let over = Action::TypeOver {
        text: "x".into(),
        must: true,
    };
    for a in [over, Action::SelectText("x".into())] {
        let os = FakeOs::new(live(f.clone()));
        assert_eq!(
            actuate(&os, &ra(a, Some(3)), None).delivery,
            Delivery::Refused(RefuseReason::SecureField)
        );
        assert!(os.posted().is_empty());
    }
}

#[test]
fn the_words_as_a_whole_win_over_the_same_letters_inside_another_word() {
    for (value, words, want) in [
        ("a cat in the category", "cat", Ok((2, 3))),
        ("the category", "cat", Ok((4, 3))),
        ("cat, cat", "cat", Err(AxErr::WordsNotUnique)),
        ("aaa", "aa", Err(AxErr::WordsNotUnique)),
        ("open Wednesday.", "Wednesday.", Ok((5, 10))),
        ("", "x", Err(AxErr::WordsNotThere)),
    ] {
        assert_eq!(find_words(value, words), want, "{words} in {value}");
    }
}

proptest! {
    #[test]
    fn found_words_are_the_words(before in "[a-c🎂é ]{0,8}", words in "[a-cé🎂]{1,4}", after in "[a-c🎂é ]{0,8}") {
        let value = format!("{before}{words}{after}");
        match find_words(&value, &words) {
            Ok((at, len)) => {
                let units: Vec<u16> = value.encode_utf16().collect();
                prop_assert_eq!(String::from_utf16(&units[at..at + len]).unwrap(), words);
            }
            Err(e) => prop_assert_eq!(e, AxErr::WordsNotUnique),
        }
    }
}

// ---- a menu Atlas opened is closed when its task is over

#[test]
fn a_menu_left_open_is_closed_and_the_escape_key_is_only_for_one_that_stays() {
    let button = || FakeOs::new(live(TargetFacts::default()));
    // It closes when it is asked to: no key.
    let os = button();
    os.menu.set(Some((Some(NodeId(2)), true)));
    close_menu(&os, Some(NodeId(2)));
    assert!(!os.menu_open(Some(NodeId(2))));
    assert!(os.posts.borrow().is_empty());
    // A web page's list does not listen: the escape key closes it.
    let os = button();
    os.menu.set(Some((Some(NodeId(2)), false)));
    close_menu(&os, Some(NodeId(2)));
    assert!(!os.menu_open(Some(NodeId(2))));
    assert_eq!(os.posts.borrow().len(), 2, "one key, down and up");
    // Nothing is open, or something else is: escape would close a dialog or clear a calculator.
    for menu in [None, Some((Some(NodeId(3)), false))] {
        let os = button();
        os.menu.set(menu);
        close_menu(&os, Some(NodeId(2)));
        assert!(os.posts.borrow().is_empty(), "{menu:?}");
        assert_eq!(os.menu.get(), menu);
    }
    // The person took over, or works in another app: their keyboard is theirs.
    let os = button();
    os.menu.set(Some((Some(NodeId(2)), false)));
    os.refuse.set(Some(RefuseReason::UserActive));
    close_menu(&os, Some(NodeId(2)));
    assert!(os.posts.borrow().is_empty());
}

// ---- in doubt nothing is deleted

/// Nothing was typed, the text is as it was, and the field did not even get the focus.
fn untouched(os: &FakeOs, value: &str, why: &str) {
    assert_eq!(
        over(os, "new").delivery,
        Delivery::NotPerformed(AxErr::NothingSelected),
        "{why}"
    );
    assert_eq!(value_of(os), value, "{why}");
    assert!(os.posted().is_empty(), "{why}");
    let focused = os.calls().iter().any(|c| matches!(c, Call::Focus(_)));
    assert!(!focused, "{why}: focused");
}

#[test]
fn a_field_that_selects_when_it_gets_the_focus_is_not_typed_over() {
    // All of a one-line field, or what the person had selected in a long text.
    for (why, selects) in [("the whole field", (0, 13)), ("the person's words", (5, 3))] {
        let os = text_with("the old words", 0, (0, 0));
        selects_with(&os, double_click(), 0, (4, 3));
        os.app_focus.set(AppFocus::Other);
        os.focus_selects.set(Some(selects));
        untouched(&os, "the old words", why);
    }
}

#[test]
fn a_selection_atlas_did_not_make_is_not_typed_over() {
    let text = "the old words";
    let os = text_with(text, 0, (4, 3));
    untouched(&os, text, "nothing was done before");
    let os = text_with(text, 0, (4, 3));
    selects_with(&os, double_click(), 0, (4, 3));
    untouched(&os, text, "a double click that changed nothing");
    let os = text_with(text, 0, (0, 0));
    selects_with(&os, double_click(), 0, (4, 3));
    os.chosen.set(Some((0, 8, 5)));
    untouched(&os, text, "the person selected something else since");
    let os = text_with(text, 0, (0, 0));
    selects_with(&os, double_click(), 0, (4, 3));
    *os.value.borrow_mut() = Some("one two three".into());
    untouched(&os, "one two three", "other words stand there now");
    let os = text_with(text, 0, (4, 3));
    selects_with(&os, shift_right(), 0, (4, 4));
    untouched(&os, text, "the person's selection made longer");
    let os = text_with(text, 0, (0, 0));
    selects_with(&os, double_click(), 0, (4, 3));
    actuate_with(&os, &ra(Action::Key(combo("f5")), None), None, &os.memory);
    os.posts.borrow_mut().clear();
    untouched(&os, text, "something else was done in between");
    // Dragged from within the person's selection: the words move and stay selected.
    let os = text_with("old old words", 0, (4, 3));
    let drag = Action::DragAt {
        from: (100.0, 100.0),
        to: (150.0, 100.0),
    };
    selects_with(&os, drag, 0, (0, 3));
    untouched(&os, "old old words", "moved words");
}

#[test]
fn a_selection_atlas_made_longer_itself_is_typed_over() {
    let os = text_with("the old words", 0, (4, 0));
    selects_with(&os, shift_right(), 0, (4, 2));
    selects_with(&os, shift_right(), 0, (4, 3));
    assert_eq!(over(&os, "new"), VERIFIED);
    assert_eq!(value_of(&os), "the new words");
}

#[test]
fn a_field_that_was_only_entered_keeps_a_part_the_person_selected() {
    let a = Action::TypeOver {
        text: "new".into(),
        must: false,
    };
    let mut f = text_field();
    f.has_selection = Some(true);
    let os = FakeOs::new(live(f));
    *os.value.borrow_mut() = Some("the old words".into());
    os.chosen.set(Some((0, 4, 3)));
    actuate(&os, &ra(a, Some(3)), None);
    let v = value_of(&os);
    assert!(v.contains("old") && v.contains("words"), "{v}");
    assert!(posted_keys(&os).iter().all(|(code, ..)| *code != 51));
}

#[test]
fn words_are_looked_for_in_the_text_the_field_has_with_the_focus() {
    // An address bar shows more of the address then.
    let os = text_with("shop.example/old", 0, (0, 0));
    os.app_focus.set(AppFocus::Other);
    *os.focus_shows.borrow_mut() = Some("https://shop.example/old".into());
    assert_eq!(select(&os, "old"), VERIFIED);
    assert_eq!(os.selected_range(NodeId(3)), Some((21, 3)));
    assert_eq!(over(&os, "new"), VERIFIED);
    assert_eq!(value_of(&os), "https://shop.example/new");
    // Other characters stand there after all: not selected.
    let os = text_with("shop.example/old", 0, (0, 0));
    *os.select_shows.borrow_mut() = Some("https://shop.example/old".into());
    assert_eq!(
        select(&os, "old").delivery,
        Delivery::NotPerformed(AxErr::ActionUnsupported)
    );
    untouched(
        &os,
        "https://shop.example/old",
        "after a select that failed",
    );
}

#[test]
fn a_selection_of_an_act_that_may_not_have_arrived_is_not_typed_over() {
    let mut os = text_with("the old words", 0, (0, 0));
    os.post_fails_after = Some(2);
    os.act_selects.set(Some((0, 4, 3)));
    let r = actuate_with(&os, &ra(double_click(), None), None, &os.memory);
    assert_eq!(r.delivery, Delivery::SentUncertain);
    os.post_fails_after = None;
    os.posts.borrow_mut().clear();
    untouched(&os, "the old words", "half a double click");
}

/// "new" typed into "old text", with `before` selected when `act` (in the app `bundle`) entered the field and selected
/// `after`, `late` ms later.
fn typed_after_entering(
    bundle: &str,
    before: Option<(usize, usize)>,
    act: Action,
    late: u64,
    after: (usize, usize),
) -> String {
    let mut f = text_field();
    f.has_selection = Some(after.1 > 0);
    let os = FakeOs::new(live(f));
    *os.value.borrow_mut() = Some("old text".into());
    os.chosen.set(before.map(|(at, len)| (0, at, len)));
    os.act_selects.set(Some((late, after.0, after.1)));
    let mut enters = ra(act, None);
    enters.bundle_id = bundle.into();
    actuate_with(&os, &enters, None, &os.memory);
    os.posts.borrow_mut().clear();
    let a = Action::TypeOver {
        text: "new".into(),
        must: false,
    };
    actuate_with(&os, &ra(a, Some(3)), None, &os.memory);
    value_of(&os)
}

fn cmd_l() -> Action {
    Action::Key(KeyCombo {
        cmd: true,
        ..combo("l")
    })
}

const ALL: (usize, usize) = (0, 8);

#[test]
fn a_field_is_typed_over_when_entering_it_selected_all_of_its_text() {
    let one_click = click(100.0, 100.0, MouseButton::Left, 1);
    // Longer than a key itself is waited for.
    let tab = Action::Key(combo("tab"));
    for (act, later) in [(cmd_l(), 600), (tab, 600), (one_click, 250)] {
        // The caret stood in it, a part was selected, or nothing could be read; at once, or later.
        for before in [Some((8, 0)), Some((0, 3)), None] {
            for late in [0, later] {
                let v = typed_after_entering("com.example.app", before, act.clone(), late, ALL);
                assert_eq!(v, "new", "{act:?} {before:?} {late}");
            }
        }
        let v = typed_after_entering("com.example.app", Some((8, 0)), act.clone(), 0, (0, 3));
        assert!(v.contains("old") && v.contains("text"), "a part: {v}");
        let v = typed_after_entering("com.example.app", Some(ALL), act.clone(), 0, ALL);
        assert_eq!(v, "old textnew", "selected before {act:?}");
    }
}

#[test]
fn an_events_title_is_typed_over_when_its_info_opened_with_all_of_it_selected() {
    let info = || {
        Action::Key(KeyCombo {
            cmd: true,
            ..combo("i")
        })
    };
    let calendar = "com.apple.iCal";
    for late in [0, 250] {
        let v = typed_after_entering(calendar, None, info(), late, ALL);
        assert_eq!(v, "new", "{late}");
    }
    let v = typed_after_entering(calendar, None, info(), 0, (0, 3));
    assert!(v.contains("old") && v.contains("text"), "a part: {v}");
    let v = typed_after_entering(calendar, None, info(), 0, (8, 0));
    assert_eq!(v, "old textnew", "nothing is selected");
    let v = typed_after_entering("com.apple.TextEdit", None, info(), 0, ALL);
    assert_eq!(v, "old textnew", "another app");
}

#[test]
fn an_address_that_was_selected_already_is_typed_over_after_cmd_l_in_a_browser() {
    for (bundle, want) in [
        ("com.google.Chrome", "new"),
        ("com.google.Chrome.beta", "new"),
        ("com.apple.Safari", "new"),
        ("org.mozilla.firefox", "new"),
        // It may not know cmd+l: the person selected this.
        ("com.example.app", "old textnew"),
    ] {
        let v = typed_after_entering(bundle, Some(ALL), cmd_l(), 0, ALL);
        assert_eq!(v, want, "{bundle}");
    }
    let tab = Action::Key(combo("tab"));
    let v = typed_after_entering("com.apple.Safari", Some(ALL), tab, 0, ALL);
    assert_eq!(v, "old textnew");
}

#[test]
fn a_double_click_selects_a_word_and_a_triple_click_a_line() {
    let text = "one two\nthree four\n";
    let after = |count, chosen| {
        let os = text_with(text, 0, (0, 0));
        selects_with(
            &os,
            click(100.0, 100.0, MouseButton::Left, count),
            0,
            chosen,
        );
        os
    };
    // More than that is what the person had selected, back with the focus.
    untouched(&after(2, (0, 7)), text, "two words");
    untouched(&after(3, (0, 13)), text, "more than a line");
    for (count, chosen, want) in [
        (2, (4, 3), "one new\nthree four\n"),
        (2, (0, 4), "newtwo\nthree four\n"),
        (3, (8, 11), "one two\nnew"),
    ] {
        let os = after(count, chosen);
        assert_eq!(over(&os, "new"), VERIFIED, "{chosen:?}");
        assert_eq!(value_of(&os), want);
    }
}

#[test]
fn a_field_that_reads_empty_is_typed_into_only_when_nothing_is_selected_there() {
    let os = text_with("", 0, (0, 3));
    let d = over(&os, "new").delivery;
    assert!(matches!(d, Delivery::NotPerformed(_)), "{d:?}");
    assert!(os.posted().is_empty());
}

#[test]
fn a_deletion_that_went_out_is_never_safe_to_try_again() {
    // The person takes over after the delete key, or the first characters cannot be posted.
    for takes_over in [true, false] {
        let mut os = text_with("the old words", 0, (0, 0));
        selects_with(&os, double_click(), 0, (4, 3));
        if takes_over {
            os.kill_after_events.set(Some(2));
        } else {
            os.post_fails_after = Some(2);
        }
        assert_eq!(over(&os, "new").delivery, Delivery::SentUncertain);
        assert_eq!(value_of(&os), "the  words");
    }
}

// ---------------------------------------------------------------------------
// A walk that ran out of time leaves out what it did not get to, which must not read as a change.
// ---------------------------------------------------------------------------

#[test]
fn a_tree_cut_off_by_time_is_no_evidence_of_a_change() {
    let f = Some(frame(0.0, 0.0, 100.0, 50.0));
    let tree = |n: u32, cut: bool| {
        let mut s = snapshot(
            (0..n)
                .map(|i| node(i, (i > 0).then_some(0), "AXButton", "x", f))
                .collect(),
        );
        (s.cut, s.complete) = (cut, !cut);
        s
    };
    let look = |before: &Snapshot, now: Snapshot| tree_look(before, || Some(now));
    assert_eq!(look(&tree(9, false), tree(5, true)), TreeLook::Unknown);
    assert_eq!(look(&tree(5, false), tree(5, false)), TreeLook::Same);
    let whole = |a, b| matches!(look(&a, b), TreeLook::Changed(_));
    assert!(whole(tree(5, false), tree(6, false)));
    // Nothing to compare with: the app is not even read.
    let read = || -> Option<Snapshot> { panic!("read") };
    assert_eq!(tree_look(&tree(5, true), read), TreeLook::Unknown);
    assert_eq!(tree_look(&tree(5, false), || None), TreeLook::Unknown);

    // The limits of nodes and of depth cut every walk at the same place.
    let most = WalkBudget::default().max_nodes as u32;
    let mut other = tree(most, true);
    other.nodes[7].title = "y".to_string();
    assert!(whole(tree(most, true), other));
    let deep = |title: &str| {
        let mut s = tree(WalkBudget::default().max_depth as u32 + 1, true);
        for n in &mut s.nodes[1..] {
            n.parent = Some(NodeId(n.id.0 - 1));
        }
        s.nodes[7].title = title.to_string();
        s
    };
    assert!(whole(deep("x"), deep("y")));
    // An app that has quit has no tree any more.
    assert!(whole(tree(5, false), tree(0, true)));
}

// ---- the log says which evidence an act was held for proven by

/// The `[atlas-act] pid <pid> ... verified by ...` lines of one act on `os`, which gets a pid of its own: other
/// tests write into the installed log at the same time.
fn verified_by(mut os: FakeOs, action: Action, target: Option<u32>) -> Vec<String> {
    (os.bound_pid, os.at_point) = (LOG_PID, Some(LOG_PID));
    os.frontmost.set(Some(LOG_PID));
    let mut a = ra(action, target);
    a.pid = LOG_PID;
    verified_lines(|| {
        let r = actuate(&os, &a, None);
        assert_eq!(r.delivery, Delivery::Sent, "{:?}", os.calls());
    })
}

const LOG_PID: i32 = 4242;

/// The lines of `LOG_PID` that `act` writes.
fn verified_lines(act: impl FnOnce()) -> Vec<String> {
    const PID: i32 = LOG_PID;
    let _lock = crate::atlas::fakes::LOG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(dir.path());
    act();
    let log = std::fs::read_to_string(dir.path().join("atlas.log")).unwrap_or_default();
    log.lines()
        .map(|l| l.split_once(' ').map_or(l, |(_, rest)| rest).to_string())
        .filter(|l| l.starts_with(&format!("[atlas-act] pid {PID} ")) && l.contains("verified"))
        .collect()
}

#[test]
fn the_log_says_which_event_verified_an_act() {
    let with = |events: &[DeskEvent]| {
        let os = button_os();
        os.act_events.borrow_mut().extend(events.iter().cloned());
        os
    };
    let at = || click(1.0, 2.0, MouseButton::Left, 1);
    assert_eq!(
        verified_by(with(&[e_layout(4242, 5)]), at(), None),
        ["[atlas-act] pid 4242 ClickAt verified by Layout"]
    );
    // Every kind that counted once: not another app's, nor the activation of its own.
    let many = [
        e_value(77, 5),
        e_activated(4242, 5),
        e_layout(4242, 5),
        e_focus(4242, 5),
        e_layout(4242, 6),
    ];
    assert_eq!(
        verified_by(with(&many), at(), None),
        ["[atlas-act] pid 4242 ClickAt verified by Layout+Focus"]
    );
    // Nothing proved it: no line.
    assert_eq!(verified_by(with(&[e_value(77, 5)]), at(), None), [""; 0]);
}

#[test]
fn the_log_says_how_a_verified_press_went_and_when_only_the_tree_spoke_for_it() {
    let os = button_os();
    os.act_events.borrow_mut().push(e_value(4242, 5));
    assert_eq!(
        verified_by(os, Action::Press, Some(3)),
        ["[atlas-act] pid 4242 Press by accessibility verified by Value"]
    );
    // A text box without a press action is clicked.
    let os = FakeOs::new(live(text_with_frame("AXTextField", &[])));
    os.act_events.borrow_mut().push(e_focus(4242, 5));
    assert_eq!(
        verified_by(os, Action::Press, Some(3)),
        ["[atlas-act] pid 4242 Press by pointer verified by Focus"]
    );
    let os = button_os();
    os.changed.set(Some(true));
    assert_eq!(
        verified_by(os, Action::Press, Some(3)),
        ["[atlas-act] pid 4242 Press by accessibility verified by tree"]
    );
}

#[test]
fn the_log_says_what_verified_typed_and_selected_text() {
    let line = |what: &str| vec![format!("[atlas-act] pid 4242 {what}")];
    let typed = Action::TypeText("secret".into());
    assert_eq!(
        verified_by(field_os(), typed.clone(), Some(2)),
        line("TypeText verified by echo")
    );
    assert_eq!(
        verified_by(field_os(), Action::ReplaceText("secret".into()), Some(2)),
        line("ReplaceText verified by echo")
    );
    let over = Action::TypeOver {
        text: "secret".into(),
        must: true,
    };
    assert_eq!(
        verified_by(text_with("", 0, (0, 0)), over, Some(3)),
        line("TypeOver verified by echo")
    );
    assert_eq!(
        verified_by(
            text_with("cake Wednesday", 0, (0, 0)),
            Action::SelectText("Wednesday".into()),
            Some(3)
        ),
        line("SelectText verified by selection")
    );
    // A field that cannot be read proves nothing: no line.
    let os = field_os();
    os.value.replace(None);
    assert_eq!(verified_by(os, typed, Some(2)), [""; 0]);
}

#[test]
fn the_log_says_what_verified_a_spotlight_launch() {
    let os = spotlight_os(300);
    os.frontmost_after_return.set(Some((500, LAUNCHED_PID)));
    assert_eq!(
        verified_by(os, spotlight("Secret"), None),
        ["[atlas-act] pid 4242 Spotlight verified by front"]
    );
    let os = spotlight_os(300);
    let launched = [e_layout(LAUNCHED_PID, 5), e_activated(LAUNCHED_PID, 5)];
    let events = launched.map(|e| (300, e));
    os.events_after_return.borrow_mut().extend(events);
    assert_eq!(
        verified_by(os, spotlight("Secret"), None),
        ["[atlas-act] pid 4242 Spotlight verified by AppActivated"]
    );
    assert_eq!(
        verified_by(spotlight_os(300), spotlight("Secret"), None),
        [""; 0]
    );
}

#[test]
fn the_log_says_that_the_page_verified_a_link() {
    let opened = |pages: &[(u64, Option<(u64, &'static str)>)]| {
        let io = Browser {
            clock: Cell::new(0),
            pages: pages.to_vec(),
            addresses: vec![],
            events: RefCell::new(vec![]),
            stopped_at: u64::MAX,
        };
        let before = io.front_page().unwrap();
        verified_lines(|| {
            link_opened(&io, LOG_PID, "https://b.example/secret", &before);
        })
    };
    assert_eq!(
        opened(&[(0, OLD), (100, Some((2, "Secret")))]),
        ["[atlas-act] pid 4242 OpenUrl verified by page"]
    );
    assert_eq!(opened(&[(0, OLD)]), [""; 0]);
}

#[path = "actuate_tests/date_field.rs"]
mod date_field;
