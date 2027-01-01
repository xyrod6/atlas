// The planner line grammar. The contract is documented at the top of `line.rs`.

use proptest::prelude::*;

use crate::atlas::action::KeyCombo;
use crate::atlas::actuate::key_code;
use crate::atlas::plan::line::*;

fn one(line: &str) -> Cmd {
    let mut p = LineParser::new();
    let mut out = p.feed(format!("{line}\n").as_bytes());
    out.extend(p.finish());
    assert_eq!(
        out.len(),
        1,
        "expected exactly one result for {line:?}, got {out:?}"
    );
    match out.remove(0) {
        Parsed::Cmd { cmd, .. } => cmd,
        Parsed::Invalid { error, .. } => panic!("{line:?} should parse, got {error:?}"),
    }
}

fn bad(line: &str) -> LineError {
    let mut p = LineParser::new();
    let mut out = p.feed(format!("{line}\n").as_bytes());
    out.extend(p.finish());
    assert_eq!(
        out.len(),
        1,
        "expected exactly one result for {line:?}, got {out:?}"
    );
    match out.remove(0) {
        Parsed::Invalid { error, .. } => error,
        Parsed::Cmd { cmd, .. } => panic!("{line:?} should be invalid, got {cmd:?}"),
    }
}

fn nothing(line: &str) {
    let mut p = LineParser::new();
    let mut out = p.feed(format!("{line}\n").as_bytes());
    out.extend(p.finish());
    assert!(out.is_empty(), "{line:?} should be skipped, got {out:?}");
}

fn combo(key: &str, cmd: bool, shift: bool, opt: bool, ctrl: bool) -> KeyCombo {
    KeyCombo {
        key: key.to_string(),
        cmd,
        shift,
        opt,
        ctrl,
        ..KeyCombo::default()
    }
}

fn parse_all(text: &[u8]) -> Vec<Parsed> {
    let mut p = LineParser::new();
    let mut out = p.feed(text);
    out.extend(p.finish());
    out
}

// ---- verbs

#[test]
fn click_family_takes_a_ref_in_either_form() {
    assert_eq!(one("click @3"), Cmd::Click(Ref(3)));
    assert_eq!(one("click [12]"), Cmd::Click(Ref(12)));
    assert_eq!(one("rightclick @9999"), Cmd::RightClick(Ref(9999)));
    assert_eq!(one("focus [1]"), Cmd::Focus(Ref(1)));
}

#[test]
fn bad_refs_are_rejected() {
    for l in [
        "click",
        "click @",
        "click @x",
        "click @12345",
        "click [3",
        "click 3",
        "click @3 @4",
        "click @-1",
        "click @３",
    ] {
        assert!(
            matches!(
                bad(l),
                LineError::BadRef | LineError::Missing | LineError::Trailing
            ),
            "{l}: {:?}",
            bad(l)
        );
    }
    assert_eq!(bad("click @12345"), LineError::BadRef);
    assert_eq!(bad("click"), LineError::Missing);
}

#[test]
fn set_and_type_take_json_strings() {
    assert_eq!(
        one(r#"set @2 "hello world""#),
        Cmd::Set(Ref(2), "hello world".to_string())
    );
    assert_eq!(
        one(r#"type @2 "abc""#),
        Cmd::Type(Some(Ref(2)), "abc".to_string())
    );
    assert_eq!(one(r#"type "abc""#), Cmd::Type(None, "abc".to_string()));
    assert_eq!(
        one(r#"type [7] "x""#),
        Cmd::Type(Some(Ref(7)), "x".to_string())
    );
}

// ---- `replace @N "text"`: clear the field and type new text (works where `set` is refused) ----

#[test]
fn replace_takes_a_ref_and_a_json_string() {
    assert_eq!(
        one(r#"replace @2 "hello world""#),
        Cmd::Replace(Ref(2), "hello world".to_string())
    );
    assert_eq!(
        one(r#"replace [7] "x""#),
        Cmd::Replace(Ref(7), "x".to_string())
    );
    // An empty string clears the field.
    assert_eq!(one(r#"replace @3 """#), Cmd::Replace(Ref(3), String::new()));
    assert_eq!(
        one(r#"replace @1 "a\nb\t\"q\" \u00e9""#),
        Cmd::Replace(Ref(1), "a\nb\t\"q\" é".to_string())
    );
    assert_eq!(
        one(r#"replace @1 "x" # the notes app"#),
        Cmd::Replace(Ref(1), "x".to_string()),
        "a trailing comment is fine, like on every other verb"
    );
}

#[test]
fn replace_rejects_missing_or_malformed_arguments() {
    for l in [
        "replace",
        "replace @1",
        r#"replace "x""#,
        r#"replace @x "y""#,
        r#"replace @12345 "y""#,
        "replace @1 bare",
        r#"replace @1 "x" "y""#,
        r#"replace @1 "unclosed"#,
    ] {
        let e = bad(l);
        assert!(
            matches!(
                e,
                LineError::BadRef | LineError::Missing | LineError::BadString | LineError::Trailing
            ),
            "{l}: {e:?}"
        );
    }
    assert_eq!(bad("replace"), LineError::Missing);
    assert_eq!(bad(r#"replace @1 "x" junk"#), LineError::Trailing);
}

#[test]
fn a_planner_cannot_leave_something_to_watch_the_screen() {
    let watch = bad(r#"watch window 60 "a" "b""#);
    assert_eq!(watch, LineError::UnknownVerb("watch".into()));
    // `when` is about a control, not about what a picture shows.
    assert_eq!(bad(r#"when "a" key a"#), LineError::BadWhen);
}

#[test]
fn replace_is_a_verb_right_after_set_and_acts_on_the_desktop() {
    assert_eq!(VERBS.len(), 44);
    let (set_at, replace_at) = (
        VERBS
            .iter()
            .position(|v| *v == "set")
            .expect("set is a verb"),
        VERBS
            .iter()
            .position(|v| *v == "replace")
            .expect("replace is a verb"),
    );
    assert_eq!(replace_at, set_at + 1, "replace is listed right after set");
    let c = one(r#"Replace @1 "new""#);
    assert_eq!(
        c,
        Cmd::Replace(Ref(1), "new".to_string()),
        "verbs are case-insensitive"
    );
    assert!(c.is_action(), "it posts keys: it counts toward the batch");
    assert!(!c.is_overlay(), "it acts on an app, not on the overlay");
    assert!(!c.ends_turn());
}

#[test]
fn replace_lines_count_toward_the_twelve_actions_of_a_turn() {
    let text: String = (1..=13).map(|i| format!("replace @{i} \"x\"\n")).collect();
    let out = parse_all(text.as_bytes());
    assert_eq!(out.len(), 13);
    for p in &out[..12] {
        assert!(matches!(p, Parsed::Cmd { .. }), "{p:?}");
    }
    assert!(
        matches!(
            &out[12],
            Parsed::Invalid {
                error: LineError::BatchCap,
                ..
            }
        ),
        "{:?}",
        out[12]
    );
}

#[test]
fn json_escapes_are_decoded() {
    assert_eq!(
        one(r#"type "a\nb\t\"q\" \u00e9 \ud83d\ude00""#),
        Cmd::Type(None, "a\nb\t\"q\" é 😀".to_string())
    );
    assert_eq!(
        one(r#"say "back\\slash""#),
        Cmd::Say("back\\slash".to_string())
    );
}

#[test]
fn bad_strings_are_rejected() {
    for l in [
        r#"type "abc"#,
        "type abc",
        r#"type "a" "b""#,
        r#"type "\ud800""#,
        r#"set @1"#,
        r#"type @1"#,
        r#"say "x" junk"#,
    ] {
        let e = bad(l);
        assert!(
            matches!(
                e,
                LineError::BadString | LineError::Missing | LineError::Trailing
            ),
            "{l}: {e:?}"
        );
    }
    // A raw control character is not valid inside a JSON string.
    assert_eq!(bad("type \"a\tb\""), LineError::BadString);
}

#[test]
fn a_string_over_2000_bytes_is_rejected() {
    let ok = "a".repeat(2000);
    assert_eq!(one(&format!("say \"{ok}\"")), Cmd::Say(ok));
    let long = "a".repeat(2001);
    assert_eq!(bad(&format!("say \"{long}\"")), LineError::BadString);
}

#[test]
fn key_combos_are_normalized() {
    assert_eq!(
        one("key cmd+shift+t"),
        Cmd::Key(combo("t", true, true, false, false))
    );
    assert_eq!(
        one("key Cmd+Shift+T"),
        Cmd::Key(combo("t", true, true, false, false))
    );
    assert_eq!(
        one("key alt+ctrl+left"),
        Cmd::Key(combo("left", false, false, true, true))
    );
    assert_eq!(
        one("key enter"),
        Cmd::Key(combo("enter", false, false, false, false))
    );
    assert_eq!(
        one("key esc"),
        Cmd::Key(combo("esc", false, false, false, false))
    );
}

#[test]
fn bad_combos_are_rejected() {
    for l in [
        "key",
        "key cmd+",
        "key cmd+cmd+t",
        "key super+t",
        "key cmd+shift",
        "key cmd+f13",
        "key t+cmd",
        "key ++",
        "key cmd+tt",
    ] {
        let e = bad(l);
        assert!(
            matches!(e, LineError::BadCombo | LineError::Missing),
            "{l}: {e:?}"
        );
    }
}

// ---- Mac keys: the combo vocabulary the planner may write

#[test]
fn punctuation_keys_parse_in_a_combo() {
    for (word, key, cmd, shift) in [
        ("cmd+,", ",", true, false),
        ("cmd+.", ".", true, false),
        ("cmd+/", "/", true, false),
        ("cmd+shift+/", "/", true, true),
        ("cmd+;", ";", true, false),
        ("cmd+'", "'", true, false),
        ("cmd+\\", "\\", true, false),
        ("cmd+`", "`", true, false),
        ("cmd+[", "[", true, false),
        ("cmd+]", "]", true, false),
        ("cmd+-", "-", true, false),
        ("cmd+=", "=", true, false),
        ("Cmd+,", ",", true, false),
    ] {
        assert_eq!(
            one(&format!("key {word}")),
            Cmd::Key(combo(key, cmd, shift, false, false)),
            "{word}"
        );
    }
    // A bare punctuation key too.
    assert_eq!(
        one("key ,"),
        Cmd::Key(combo(",", false, false, false, false))
    );
}

#[test]
fn punctuation_combos_in_a_batch_each_make_one_command() {
    let out = parse_all(b"key cmd+,\nkey cmd+[\nkey cmd+]\nkey cmd+`\nkey cmd+.\n");
    let keys: Vec<String> = out
        .into_iter()
        .map(|p| match p {
            Parsed::Cmd {
                cmd: Cmd::Key(k), ..
            } => k.key,
            other => panic!("not a key command: {other:?}"),
        })
        .collect();
    assert_eq!(keys, vec![",", "[", "]", "`", "."]);
}

#[test]
fn word_aliases_of_the_punctuation_keys_parse() {
    for word in [
        "comma",
        "period",
        "slash",
        "semicolon",
        "quote",
        "backslash",
        "grave",
        "backtick",
        "minus",
        "equal",
        "leftbracket",
        "rightbracket",
        "escape",
    ] {
        assert_eq!(
            one(&format!("key cmd+{word}")),
            Cmd::Key(combo(word, true, false, false, false)),
            "{word}"
        );
    }
    assert_eq!(
        one("key CMD+COMMA"),
        Cmd::Key(combo("comma", true, false, false, false))
    );
}

#[test]
fn function_keys_f1_to_f12_parse_alone_and_with_modifiers() {
    for n in 1..=12 {
        let k = format!("f{n}");
        assert_eq!(
            one(&format!("key {k}")),
            Cmd::Key(combo(&k, false, false, false, false))
        );
        assert_eq!(
            one(&format!("key ctrl+{k}")),
            Cmd::Key(combo(&k, false, false, false, true))
        );
    }
    assert_eq!(
        one("key ctrl+f2"),
        Cmd::Key(combo("f2", false, false, false, true))
    );
}

#[test]
fn function_keys_beyond_f12_stay_rejected() {
    for l in [
        "key f13",
        "key cmd+f13",
        "key ctrl+f20",
        "key f0",
        "key f99",
    ] {
        assert_eq!(bad(l), LineError::BadCombo, "{l}");
    }
}

#[test]
fn forwarddelete_and_the_other_navigation_keys_parse() {
    for k in ["forwarddelete", "home", "end", "pageup", "pagedown"] {
        assert_eq!(
            one(&format!("key {k}")),
            Cmd::Key(combo(k, false, false, false, false))
        );
    }
    assert_eq!(
        one("key cmd+forwarddelete"),
        Cmd::Key(combo("forwarddelete", true, false, false, false))
    );
}

#[test]
fn long_modifier_names_are_aliases_of_cmd_ctrl_and_alt() {
    assert_eq!(
        one("key command+option+escape"),
        // The modifiers are normalized; the key keeps the name it was written with (`escape` and `esc`
        // are two entries with one key code).
        Cmd::Key(combo("escape", true, false, true, false))
    );
    assert_eq!(
        one("key command+t"),
        Cmd::Key(combo("t", true, false, false, false))
    );
    assert_eq!(
        one("key control+t"),
        Cmd::Key(combo("t", false, false, false, true))
    );
    assert_eq!(
        one("key opt+left"),
        Cmd::Key(combo("left", false, false, true, false))
    );
    assert_eq!(
        one("key option+left"),
        Cmd::Key(combo("left", false, false, true, false))
    );
    assert_eq!(
        one("key Control+Option+Command+Shift+t"),
        Cmd::Key(combo("t", true, true, true, true))
    );
    assert_eq!(
        one("key ctrl+opt+space"),
        Cmd::Key(combo("space", false, false, true, true))
    );
    // The short names are unchanged.
    assert_eq!(
        one("key alt+t"),
        Cmd::Key(combo("t", false, false, true, false))
    );
}

#[test]
fn a_modifier_given_twice_under_any_spelling_is_a_bad_combo() {
    for l in [
        "key cmd+command+t",
        "key command+cmd+t",
        "key command+command+t",
        "key ctrl+control+t",
        "key alt+option+t",
        "key opt+option+t",
        "key alt+opt+t",
        "key shift+shift+t",
        "key option+alt+opt+t",
    ] {
        assert_eq!(bad(l), LineError::BadCombo, "{l}");
    }
}

#[test]
fn unknown_modifier_words_and_malformed_punctuation_combos_stay_rejected() {
    for l in [
        "key super+t",
        "key win+t",
        "key meta+t",
        "key hyper+t",
        "key fn+t",
        "key cmmand+t",
        "key cmd++",
        "key cmd+,,",
        "key cmd+,+",
        "key cmd+comma+period",
        "key cmd+shift+",
        "key ,+cmd",
        "key cmd+tab+",
        "key cmd+ctrl",
        "key cmd+commandd",
    ] {
        let e = bad(l);
        assert!(
            matches!(e, LineError::BadCombo | LineError::Missing),
            "{l}: {e:?}"
        );
    }
}

#[test]
fn the_combo_key_list_holds_the_whole_mac_vocabulary_and_no_name_twice() {
    let punctuation = [",", ".", "/", ";", "'", "\\", "`", "[", "]", "-", "="];
    let words = [
        "comma",
        "period",
        "slash",
        "semicolon",
        "quote",
        "backslash",
        "grave",
        "backtick",
        "minus",
        "equal",
        "leftbracket",
        "rightbracket",
        "escape",
        "esc",
        "forwarddelete",
    ];
    let fkeys: Vec<String> = (1..=12).map(|n| format!("f{n}")).collect();
    let all = punctuation
        .iter()
        .chain(words.iter())
        .copied()
        .chain(fkeys.iter().map(String::as_str));
    for k in all {
        assert!(COMBO_KEYS.contains(&k), "{k} is missing from COMBO_KEYS");
        assert!(key_code(k).is_some(), "{k} has no key code");
    }
    let mut seen = std::collections::HashSet::new();
    for k in COMBO_KEYS {
        assert!(seen.insert(k), "{k} is listed twice");
    }
}

#[test]
fn every_combo_key_has_a_key_code() {
    for k in COMBO_KEYS {
        assert!(key_code(k).is_some(), "{k} has no key code");
        assert_eq!(
            one(&format!("key {k}")),
            Cmd::Key(combo(k, false, false, false, false))
        );
    }
}

#[test]
fn scroll_has_optional_ref_and_amount() {
    assert_eq!(
        one("scroll down"),
        Cmd::Scroll {
            target: None,
            dir: Dir::Down,
            pages: 1
        }
    );
    assert_eq!(
        one("scroll @5 up 3"),
        Cmd::Scroll {
            target: Some(Ref(5)),
            dir: Dir::Up,
            pages: 3
        }
    );
    assert_eq!(
        one("scroll [5] down 20"),
        Cmd::Scroll {
            target: Some(Ref(5)),
            dir: Dir::Down,
            pages: 20
        }
    );
    // Either order, and the sideways directions parse (the port reports them as unsupported).
    assert_eq!(
        one("scroll left"),
        Cmd::Scroll {
            target: None,
            dir: Dir::Left,
            pages: 1
        }
    );
    assert_eq!(
        one("scroll @1 right 2"),
        Cmd::Scroll {
            target: Some(Ref(1)),
            dir: Dir::Right,
            pages: 2
        }
    );
    assert_eq!(
        one("scroll down 3 @7"),
        Cmd::Scroll {
            target: Some(Ref(7)),
            dir: Dir::Down,
            pages: 3
        }
    );
    assert_eq!(
        one("scroll up @7"),
        Cmd::Scroll {
            target: Some(Ref(7)),
            dir: Dir::Up,
            pages: 1
        }
    );
    assert_eq!(bad("scroll @1 down @2"), LineError::Trailing);
    assert_eq!(bad("scroll down 2 3"), LineError::BadAmount);
    assert_eq!(bad("scroll down 0"), LineError::BadAmount);
    assert_eq!(bad("scroll down 21"), LineError::BadAmount);
    assert_eq!(bad("scroll down 123"), LineError::BadAmount);
    assert_eq!(bad("scroll sideways"), LineError::BadDirection);
    assert_eq!(bad("scroll"), LineError::Missing);
}

#[test]
fn menu_is_a_path_of_strings() {
    assert_eq!(one(r#"menu "File""#), Cmd::Menu(vec!["File".to_string()]));
    assert_eq!(
        one(r#"menu "File" > "New Window""#),
        Cmd::Menu(vec!["File".to_string(), "New Window".to_string()])
    );
    assert_eq!(
        one(r#"menu "A">"B" > "C""#),
        Cmd::Menu(vec!["A".into(), "B".into(), "C".into()])
    );
    assert_eq!(bad(r#"menu "File" >"#), LineError::Missing);
    assert_eq!(bad(r#"menu "File" "Edit""#), LineError::Trailing);
    assert_eq!(bad("menu"), LineError::Missing);
}

#[test]
fn a_key_or_the_mouse_button_is_held_for_a_time_or_until_it_is_released() {
    use crate::atlas::action::{Hold, Mods, MouseButton, Release};
    let held = |k: KeyCombo, hold| Cmd::Key(KeyCombo { hold, ..k });
    let space = || combo("space", false, false, false, false);
    for (line, hold) in [
        ("hold space 800", Hold::For(800)),
        ("Hold space 800ms # jump", Hold::For(800)),
        ("hold space 50", Hold::For(50)),
        ("hold space 5000", Hold::For(5000)),
        ("hold space", Hold::Open),
    ] {
        assert_eq!(one(line), held(space(), hold), "{line}");
    }
    let shift_right = combo("right", false, true, false, false);
    assert_eq!(
        one("hold shift+right 300"),
        held(shift_right, Hold::For(300))
    );
    let five = combo("5", false, false, false, false);
    assert_eq!(one("hold 5 800"), held(five, Hold::For(800)));
    let bracket = combo("[", false, false, false, false);
    assert_eq!(one("hold ["), held(bracket, Hold::Open));

    let mouse = |target, hold| Cmd::ClickWith {
        target,
        button: MouseButton::Left,
        count: 1,
        mods: Mods {
            hold,
            ..Mods::default()
        },
    };
    let at = Target::Px(412.0, 300.0);
    assert_eq!(one("hold 412 300 900"), mouse(at, Hold::For(900)));
    assert_eq!(one("hold 412 300"), mouse(at, Hold::Open));
    let four = Target::Ref(Ref(4));
    assert_eq!(one("hold @4 900"), mouse(four, Hold::For(900)));
    assert_eq!(one("hold [4]"), mouse(four, Hold::Open));

    for (line, what) in [
        ("release", Release::All),
        ("release mouse", Release::Mouse),
        ("release right", Release::Key("right".into())),
        ("release shift+right", Release::Key("right".into())),
    ] {
        let cmd = one(line);
        assert_eq!(cmd, Cmd::Release(what), "{line}");
        assert!(cmd.is_action() && !cmd.ends_turn(), "{line}");
    }
    for line in [
        "hold space 49",
        "hold space 5001",
        "hold space 99999",
        "hold space long",
    ] {
        assert_eq!(bad(line), LineError::HoldLength, "{line}");
    }
    assert_eq!(bad("hold"), LineError::Missing);
    assert_eq!(bad("hold shift 800"), LineError::BadCombo);
    assert_eq!(bad("hold space 800 now"), LineError::Trailing);
    assert_eq!(bad("release the key"), LineError::BadCombo);
    for line in ["Hold on, it loads.", "Release notes are open."] {
        assert_eq!(bad(line), LineError::Prose, "{line}");
    }
}

#[test]
fn open_and_wait() {
    assert_eq!(one(r#"open "TextEdit""#), Cmd::Open("TextEdit".to_string()));
    assert_eq!(one("wait 500ms"), Cmd::Wait(500));
    assert_eq!(one("wait 5000ms"), Cmd::Wait(5000));
    assert_eq!(bad("wait 5001ms"), LineError::WaitTooLong);
    assert_eq!(bad("wait 9999ms"), LineError::WaitTooLong);
    assert_eq!(one("wait 500"), Cmd::Wait(500));
    assert_eq!(bad("wait"), LineError::Missing);
    assert_eq!(bad("wait fast"), LineError::BadAmount);
    assert_eq!(bad("wait 12345ms"), LineError::BadAmount);
    assert_eq!(bad("wait 5ms now"), LineError::Trailing);
}

#[test]
fn ask_say_done_fail() {
    assert_eq!(
        one(r#"ask "Which one?""#),
        Cmd::Ask("Which one?".to_string())
    );
    assert_eq!(one(r#"say "hi""#), Cmd::Say("hi".to_string()));
    assert_eq!(one("done"), Cmd::Done(None));
    assert_eq!(
        one(r#"done "all set""#),
        Cmd::Done(Some("all set".to_string()))
    );
    assert_eq!(
        one(r#"fail "no such button""#),
        Cmd::Fail("no such button".to_string())
    );
    assert_eq!(bad("fail"), LineError::Missing);
}

// ---- pixels, overlay verbs

#[test]
fn click_family_takes_screenshot_pixels() {
    use crate::atlas::action::MouseButton;
    let px = |x: f64, y: f64, button, count| Cmd::ClickPx {
        x,
        y,
        button,
        count,
    };
    assert_eq!(one("click 412 288"), px(412.0, 288.0, MouseButton::Left, 1));
    assert_eq!(
        one("doubleclick 10 20.5"),
        px(10.0, 20.5, MouseButton::Left, 2)
    );
    assert_eq!(one("rightclick 0 0"), px(0.0, 0.0, MouseButton::Right, 1));
    assert_eq!(one("doubleclick @4"), Cmd::DoubleClick(Ref(4)));
    assert_eq!(
        one("drag 1 2 300 400"),
        Cmd::Drag {
            x1: 1.0,
            y1: 2.0,
            x2: 300.0,
            y2: 400.0
        }
    );
}

#[test]
fn bad_numbers_are_rejected() {
    for l in [
        "click 1",
        "click 1 -2",
        "click 1 x",
        "click 1e3 5",
        "click 1.2345 5",
        "click 123456 5",
        "click ١ 2",
        "drag 1 2 3",
    ] {
        assert!(
            matches!(bad(l), LineError::BadNumber | LineError::Missing),
            "{l}: {:?}",
            bad(l)
        );
    }
    assert_eq!(bad("click 1 2 3"), LineError::Trailing);
    assert_eq!(bad("click 1 -2"), LineError::BadNumber);
}

#[test]
fn press_is_key_and_open_takes_a_bare_name() {
    assert_eq!(one("press cmd+shift+t"), one("key cmd+shift+t"));
    assert_eq!(
        one("open Google Chrome"),
        Cmd::Open("Google Chrome".to_string())
    );
    assert_eq!(one(r#"open "TextEdit""#), Cmd::Open("TextEdit".to_string()));
    assert_eq!(bad("open"), LineError::Missing);
    assert_eq!(
        bad(&format!("open {}", "a".repeat(201))),
        LineError::BadString
    );
}

#[test]
fn open_url_is_http_or_https_only() {
    assert_eq!(
        one("open_url https://example.com/a?b=1"),
        Cmd::OpenUrl("https://example.com/a?b=1".to_string())
    );
    assert_eq!(
        one(r#"open_url "HTTP://example.com""#),
        Cmd::OpenUrl("HTTP://example.com".to_string())
    );
    for l in [
        "open_url",
        "open_url javascript:alert(1)",
        "open_url file:///etc/passwd",
        "open_url ftp://x",
        r#"open_url "https://a b""#,
    ] {
        assert!(
            matches!(bad(l), LineError::BadUrl | LineError::Missing),
            "{l}: {:?}",
            bad(l)
        );
    }
    assert_eq!(bad("open_url https://a.b extra"), LineError::Trailing);
}

#[test]
fn point_answer_and_the_ink_verbs() {
    assert_eq!(
        one("point @3"),
        Cmd::Point {
            target: Target::Ref(Ref(3)),
            label: None
        }
    );
    assert_eq!(
        one(r#"point 100 200 "Reply""#),
        Cmd::Point {
            target: Target::Px(100.0, 200.0),
            label: Some("Reply".into())
        }
    );
    assert_eq!(
        one(r#"answer "943""#),
        Cmd::Answer {
            text: "943".into(),
            at: None
        }
    );
    assert_eq!(
        one(r#"answer "943" @5"#),
        Cmd::Answer {
            text: "943".into(),
            at: Some(Target::Ref(Ref(5)))
        }
    );
    assert_eq!(
        one(r#"answer "943" 10 20"#),
        Cmd::Answer {
            text: "943".into(),
            at: Some(Target::Px(10.0, 20.0))
        }
    );
    assert_eq!(one("circle @2"), Cmd::Circle(Region::Ref(Ref(2))));
    assert_eq!(
        one("box 1 2 30 40"),
        Cmd::Box(Region::Px {
            x: 1.0,
            y: 2.0,
            w: 30.0,
            h: 40.0
        })
    );
    assert_eq!(
        one("arrow 1 2 3 4"),
        Cmd::Arrow {
            x1: 1.0,
            y1: 2.0,
            x2: 3.0,
            y2: 4.0
        }
    );
    assert_eq!(
        one(r#"label 5 6 "here""#),
        Cmd::Label {
            x: 5.0,
            y: 6.0,
            text: "here".into()
        }
    );
    assert_eq!(one("clear"), Cmd::Clear);
    assert_eq!(bad("clear now"), LineError::Trailing);
    assert_eq!(bad("circle 1 2 3"), LineError::Missing);
    assert_eq!(bad("label 1 2"), LineError::Missing);
    assert_eq!(bad("answer"), LineError::Missing);
}

// ---- `hover @N` and `hover X Y` move the real pointer, nothing is clicked

#[test]
fn hover_takes_a_ref_in_either_form_or_two_screenshot_pixels() {
    assert_eq!(one("hover @3"), Cmd::Hover(Target::Ref(Ref(3))));
    assert_eq!(one("hover [12]"), Cmd::Hover(Target::Ref(Ref(12))));
    assert_eq!(one("hover @9999"), Cmd::Hover(Target::Ref(Ref(9999))));
    assert_eq!(one("hover 100 200"), Cmd::Hover(Target::Px(100.0, 200.0)));
    assert_eq!(one("hover 10.5 20.25"), Cmd::Hover(Target::Px(10.5, 20.25)));
    // Surrounding space and a trailing comment are fine, like for every verb.
    assert_eq!(
        one("  hover   @4   # the menu"),
        Cmd::Hover(Target::Ref(Ref(4)))
    );
}

#[test]
fn hover_with_the_wrong_number_of_arguments_is_rejected() {
    assert_eq!(bad("hover"), LineError::Missing);
    assert_eq!(bad("hover 100"), LineError::Missing);
    assert_eq!(bad("hover @1 @2"), LineError::Trailing);
    assert_eq!(bad("hover @1 5"), LineError::Trailing);
    assert_eq!(bad("hover 1 2 3"), LineError::Trailing);
    assert_eq!(bad(r#"hover @1 "label""#), LineError::Trailing);
    assert_eq!(bad(r#"hover 1 2 "label""#), LineError::Trailing);
}

#[test]
fn hover_rejects_bad_refs_and_bad_numbers() {
    assert_eq!(bad("hover @"), LineError::BadRef);
    assert_eq!(bad("hover @x"), LineError::BadRef);
    assert_eq!(bad("hover @12345"), LineError::BadRef);
    assert_eq!(bad("hover [3"), LineError::BadRef);
    assert_eq!(bad("hover -5 10"), LineError::BadNumber);
    assert_eq!(bad("hover 1e3 2"), LineError::BadNumber);
    assert_eq!(bad("hover a b"), LineError::BadNumber);
    assert_eq!(bad("hover 100000 5"), LineError::BadNumber);
}

#[test]
fn hover_is_a_lowercase_verb() {
    // Verbs are case-insensitive ("Hover @3" is a hover, not an unknown verb); a two-word line whose
    // first word is no verb in any case is still an unknown verb.
    assert_eq!(one("Hover @3"), Cmd::Hover(Target::Ref(Ref(3))));
    assert_eq!(
        bad("hovers @3"),
        LineError::UnknownVerb("hovers".to_string())
    );
    assert!(VERBS.contains(&"hover"));
}

#[test]
fn hover_acts_on_the_desktop_but_is_not_an_overlay_verb_and_ends_nothing() {
    let c = one("hover @1");
    assert!(c.is_action(), "it moves the real pointer");
    assert!(!c.is_overlay(), "unlike point, it is not just a drawing");
    assert!(!c.ends_turn());
    assert!(one("hover 5 6").is_action());
}

// ---- `spotlight "query"` opens anything by name through Spotlight. The query is one JSON string
// (it is typed into Spotlight, so it is never read as a bare word or a target); the line acts on the desktop.

#[test]
fn spotlight_takes_one_json_string() {
    assert_eq!(
        one("spotlight \"Calculator\""),
        Cmd::Spotlight("Calculator".to_string())
    );
    assert_eq!(
        one("  spotlight   \"System Settings\"  "),
        Cmd::Spotlight("System Settings".to_string())
    );
    assert_eq!(
        one(r#"spotlight "Caf\u00e9 ☕ \"quoted\" \\ done""#),
        Cmd::Spotlight("Café ☕ \"quoted\" \\ done".to_string())
    );
    assert_eq!(
        one("spotlight \"Notes\" # the notes app"),
        Cmd::Spotlight("Notes".to_string()),
        "a trailing comment is fine, like on every other verb"
    );
}

#[test]
fn spotlight_rejects_a_missing_or_malformed_query() {
    assert_eq!(bad("spotlight"), LineError::Missing);
    assert_eq!(bad("spotlight \"never closed"), LineError::BadString);
    assert_eq!(bad("spotlight \"A\" \"B\""), LineError::Trailing);
    assert_eq!(bad("spotlight \"A\" and more"), LineError::Trailing);
    let long = "x".repeat(MAX_STRING + 1);
    assert_eq!(
        bad(&format!("spotlight \"{long}\"")),
        LineError::BadString,
        "a jstr is at most {MAX_STRING} bytes"
    );
    let ok = "x".repeat(MAX_STRING);
    assert_eq!(
        one(&format!("spotlight \"{ok}\"")),
        Cmd::Spotlight(ok),
        "the limit itself is fine"
    );
}

#[test]
fn spotlight_is_a_verb_that_acts_on_the_desktop_and_ends_nothing() {
    assert!(VERBS.contains(&"spotlight"));
    let c = one("spotlight \"Calculator\"");
    assert!(c.is_action(), "it posts keys: it counts toward the batch");
    assert!(!c.is_overlay(), "unlike point, it is not just a drawing");
    assert!(!c.ends_turn());
}

#[test]
fn spotlight_lines_count_toward_the_twelve_actions_of_a_turn() {
    let text: String = (1..=13)
        .map(|i| format!("spotlight \"App {i}\"\n"))
        .collect();
    let out = parse_all(text.as_bytes());
    assert_eq!(out.len(), 13);
    for p in &out[..12] {
        assert!(matches!(p, Parsed::Cmd { .. }), "{p:?}");
    }
    assert!(
        matches!(
            &out[12],
            Parsed::Invalid {
                error: LineError::BatchCap,
                ..
            }
        ),
        "{:?}",
        out[12]
    );
}

#[test]
fn hover_lines_count_toward_the_twelve_actions_of_a_turn() {
    let text: String = (1..=13).map(|i| format!("hover @{i}\n")).collect();
    let out = parse_all(text.as_bytes());
    assert_eq!(out.len(), 13);
    for p in &out[..12] {
        assert!(matches!(p, Parsed::Cmd { .. }), "{p:?}");
    }
    assert!(
        matches!(
            &out[12],
            Parsed::Invalid {
                error: LineError::BatchCap,
                ..
            }
        ),
        "{:?}",
        out[12]
    );
}

#[test]
fn a_hover_between_other_commands_keeps_the_order() {
    let out = parse_all(b"hover @2\nclick @3\nhover 10 20\n");
    let cmds: Vec<Cmd> = out
        .into_iter()
        .map(|p| match p {
            Parsed::Cmd { cmd, .. } => cmd,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        cmds,
        vec![
            Cmd::Hover(Target::Ref(Ref(2))),
            Cmd::Click(Ref(3)),
            Cmd::Hover(Target::Px(10.0, 20.0)),
        ]
    );
}

#[test]
fn overlay_verbs_are_not_actions_and_answer_ends_the_turn() {
    for l in [
        "point @1",
        "circle @1",
        "box 1 2 3 4",
        "arrow 1 2 3 4",
        "label 1 2 \"x\"",
        "clear",
        "answer \"x\"",
    ] {
        // The split between overlay and action commands.
        let c = one(l);
        assert!(c.is_overlay() && !c.is_action(), "{l}");
    }
    assert!(one("answer \"x\"").ends_turn());
    assert!(!one("circle @1").ends_turn());
    assert!(one("scroll down").is_action());
    assert!(
        one("click @1").is_action()
            && one("type \"a\"").is_action()
            && one("open_url https://a.b").is_action()
    );
    let out = parse_all(b"answer \"a\"\nclick @1\n");
    assert_eq!(out.len(), 1, "nothing after answer is read");
}

// ---- rejected input

#[test]
fn unknown_verbs_are_rejected() {
    // Verbs the build cannot carry out are unknown: drill-down and vision are not implemented.
    assert_eq!(bad("look @3"), LineError::UnknownVerb("look".to_string()));
    assert_eq!(bad("tap @3"), LineError::UnknownVerb("tap".to_string()));
    // "Click @3" is a click (verbs are case-insensitive), and a sentence is prose (see the prose tests
    // below), not an unknown verb; only a short line whose first word is no verb in any case is an
    // unknown verb.
    assert_eq!(one("Click @3"), Cmd::Click(Ref(3)));
    assert_eq!(
        bad("clicks @3"),
        LineError::UnknownVerb("clicks".to_string())
    );
}

#[test]
fn an_echoed_unknown_verb_is_clipped_and_escaped() {
    let long = "x".repeat(500);
    match bad(&long) {
        LineError::UnknownVerb(v) => assert!(v.chars().count() <= 40, "{}", v.len()),
        e => panic!("{e:?}"),
    }
    match bad("a\u{202e}b @1") {
        LineError::UnknownVerb(v) => assert!(!v.contains('\u{202e}'), "{v:?}"),
        e => panic!("{e:?}"),
    }
}

// ---- prose is ignored, not rejected; verbs are case-insensitive.
// 22% of planner turns open with a sentence ("The ..."), which must not count as an unknown verb and
// block a `done`. A line whose first word is no command verb in ANY case and that has at least 3
// words, or ends with . ! ? :, is prose. It is no `UnknownVerb`, and its error says "prose ignored".

fn assert_prose(line: &str) {
    let e = bad(line);
    assert!(
        !matches!(e, LineError::UnknownVerb(_)),
        "{line:?} is prose, not an unknown verb: {e:?}"
    );
    assert!(
        e.describe().contains("prose ignored"),
        "{line:?}: {}",
        e.describe()
    );
}

#[test]
fn verbs_are_case_insensitive() {
    assert_eq!(one("Click @3"), Cmd::Click(Ref(3)));
    assert_eq!(one("CLICK @3"), Cmd::Click(Ref(3)));
    assert_eq!(one("cLiCk [4]"), Cmd::Click(Ref(4)));
    assert_eq!(one("Type \"hi\""), Cmd::Type(None, "hi".to_string()));
    assert_eq!(one("Done"), Cmd::Done(None));
    assert_eq!(one("Done \"all set\""), Cmd::Done(Some("all set".into())));
    assert_eq!(
        one("Key Return"),
        Cmd::Key(combo("return", false, false, false, false))
    );
    assert_eq!(
        one("Open_URL https://a.b"),
        Cmd::OpenUrl("https://a.b".into())
    );
    assert_eq!(one("Say \"hi\""), Cmd::Say("hi".into()));
    // Leading blanks as before.
    assert_eq!(one("   Click   @3  "), Cmd::Click(Ref(3)));
}

#[test]
fn a_sentence_is_prose_not_an_unknown_verb() {
    for l in [
        "The window is open.",
        "Sure, I will click Reply.",
        "I'll open the app now",
        "Now I will click the reply button",
        // A lowercase, unpunctuated command-shaped line ("tap the button") is a mistyped command, not a
        // sentence, so it is a real rejection that refuses a `done` (see the list item tests below).
        // Sentences start with a capital or end with . ! ? :
        "Okay!",
        "Understood:",
        "Is it open?",
        // Not ASCII-only, nothing to do with English.
        "Voilà, c'est ouvert.",
    ] {
        assert_prose(l);
    }
}

#[test]
fn a_short_line_without_a_verb_is_still_an_unknown_verb_and_a_real_rejection() {
    // Two words and no closing punctuation: a mistyped command (`tap @1`), not a sentence.
    assert_eq!(bad("tap @1"), LineError::UnknownVerb("tap".to_string()));
    assert_eq!(bad("look @3"), LineError::UnknownVerb("look".to_string()));
    assert_eq!(bad("Tap @1"), LineError::UnknownVerb("Tap".to_string()));
    assert_eq!(bad("foo"), LineError::UnknownVerb("foo".to_string()));
}

#[test]
fn a_line_that_starts_with_a_verb_is_never_prose_whatever_follows() {
    // `Click on the reply button please.` starts with a verb in another case: a click with a bad
    // target, a real rejection that must still block a `done`.
    for l in [
        "Click on the reply button please.",
        "click the reply button",
    ] {
        let e = bad(l);
        assert!(
            !e.describe().contains("prose ignored"),
            "{l:?} starts with a verb: {e:?}"
        );
    }
}

#[test]
fn prose_between_commands_does_not_disturb_them() {
    let out = parse_all(b"The window is open.\nclick @1\nNow I will type.\ntype \"a\"\ndone\n");
    assert_eq!(out.len(), 5, "{out:?}");
    assert!(
        matches!(out[0], Parsed::Invalid { line: 1, .. }),
        "{:?}",
        out[0]
    );
    assert!(matches!(
        &out[1],
        Parsed::Cmd {
            line: 2,
            cmd: Cmd::Click(Ref(1))
        }
    ));
    assert!(
        matches!(out[2], Parsed::Invalid { line: 3, .. }),
        "{:?}",
        out[2]
    );
    assert!(matches!(
        &out[3],
        Parsed::Cmd {
            line: 4,
            cmd: Cmd::Type(..)
        }
    ));
    assert!(matches!(
        &out[4],
        Parsed::Cmd {
            line: 5,
            cmd: Cmd::Done(None)
        }
    ));
    for i in [0, 2] {
        match &out[i] {
            Parsed::Invalid { error, .. } => assert!(error.describe().contains("prose ignored")),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn prose_is_judged_when_its_line_ends_like_any_other_line() {
    // Chunking never changes the verdict, prose included; `finish` judges an unterminated last line.
    let mut p = LineParser::new();
    let mut out = p.feed(b"The win");
    assert!(out.is_empty());
    out.extend(p.feed(b"dow is open.\ncli"));
    assert_eq!(out.len(), 1, "{out:?}");
    out.extend(p.feed(b"ck @2"));
    out.extend(p.finish());
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(matches!(
        &out[1],
        Parsed::Cmd {
            cmd: Cmd::Click(Ref(2)),
            ..
        }
    ));
}

// ---- list items and other prose false positives. A model sometimes writes a command as a list item
// ("- click @4", "1. click @4"): the marker is stripped, the command acts. A line that carries a ref or a
// JSON string is a command gone wrong, never prose: prose is ignored, so it would let a `done` through
// over a command that never ran.

#[test]
fn a_list_marker_in_front_of_a_command_is_ignored() {
    for marker in ["- ", "* ", "1. ", "1) ", "  - ", "\t* "] {
        assert_eq!(
            one(&format!("{marker}click @4")),
            Cmd::Click(Ref(4)),
            "{marker:?}"
        );
    }
    assert_eq!(one("- Click @4"), Cmd::Click(Ref(4)));
    assert_eq!(one("1. type \"hi\""), Cmd::Type(None, "hi".to_string()));
    assert_eq!(
        one("- key return"),
        Cmd::Key(combo("return", false, false, false, false))
    );
    assert_eq!(one("* done"), Cmd::Done(None));
    assert_eq!(
        one("1) done \"all set\""),
        Cmd::Done(Some("all set".into()))
    );
}

#[test]
fn a_list_marker_does_not_turn_a_sentence_into_a_command_or_a_rejection() {
    for l in [
        "- The page shows a form.",
        "* Sure, I will click Reply.",
        "1. Now I will click the reply button",
    ] {
        assert_prose(l);
    }
}

#[test]
fn a_line_with_a_ref_or_a_json_string_is_a_real_rejection_never_prose() {
    for l in [
        "Then click @4",
        "Now I will use @3 for that.",
        "Okay, I picked [3] now.",
        "Sure, I will type \"hello\" now.",
        "I would say \"done\".",
        "- Then click @4",
    ] {
        let e = bad(l);
        assert!(
            matches!(e, LineError::UnknownVerb(_)),
            "{l:?} carries a ref or a string: a real rejection, got {e:?}"
        );
        assert!(!e.describe().contains("prose ignored"), "{l:?}: {e:?}");
    }
}

#[test]
fn a_lowercase_unpunctuated_command_shape_is_a_real_rejection() {
    assert_eq!(
        bad("tap the button"),
        LineError::UnknownVerb("tap".to_string())
    );
}

#[test]
fn a_plain_sentence_is_still_prose() {
    assert_prose("The page shows a form.");
}

// 60% of the rejected planner lines were tool-call markup the model wrote as text
// (`<invoke name="bash">`, `<parameter ...>`, `</invoke>`, `</br>`). A rejection blocks a `done` and is
// fed back as an error; bare tags carry no command, so they are ignored like prose. Tags wrapped around
// a command (`<parameter ...>key right</parameter>`, `<x>type "hi"</x>`) or naming an element
// (`<click @3>`) hide a meant action that never ran: those stay real rejections, so a `done` after them
// is refused.
#[test]
fn bare_markup_lines_are_ignored_like_prose() {
    for l in [
        r#"<invoke name="bash">"#,
        "</invoke>",
        r#"<parameter name="command">"#,
        "</parameter>",
        "</br>",
        "<br>",
        "</summary>",
        "  <invoke>",
        "<br> <br/>",
    ] {
        assert_prose(l);
    }
}

#[test]
fn markup_around_a_command_is_a_real_rejection() {
    for l in [
        r#"<parameter name="command">key right</parameter>"#,
        r#"<x>type "hi"</x>"#,
        "<cmd>Click @3</cmd>",
        "<click @3>",
        r#"<invoke name="x">done</invoke>"#,
        "<p>something [4]</p>",
    ] {
        assert!(
            matches!(bad(l), LineError::UnknownVerb(_)),
            "{l}: {:?}",
            bad(l)
        );
    }
}

#[test]
fn blank_lines_comments_and_fences_are_skipped() {
    for l in [
        "",
        "   ",
        "\t",
        "# a comment",
        "   # indented",
        "```",
        "```text",
        "```plaintext",
        "  ```  ",
    ] {
        nothing(l);
    }
}

#[test]
fn trailing_comments_are_ignored() {
    assert_eq!(one("click @3 # the reply button"), Cmd::Click(Ref(3)));
    assert_eq!(
        one(r#"type "a # b" # real comment"#),
        Cmd::Type(None, "a # b".to_string())
    );
    assert_eq!(one("done # bye"), Cmd::Done(None));
    assert_eq!(one("  click   @3   "), Cmd::Click(Ref(3)));
}

#[test]
fn crlf_is_a_line_end() {
    let out = parse_all(b"click @1\r\nclick @2\r\n");
    assert_eq!(out.len(), 2);
}

#[test]
fn a_line_that_is_not_utf8_is_invalid() {
    let out = parse_all(b"click @1\n\xff\xfe\nclick @2\n");
    assert_eq!(out.len(), 3);
    assert!(matches!(
        out[1],
        Parsed::Invalid {
            error: LineError::NotUtf8,
            ..
        }
    ));
    assert!(matches!(out[2], Parsed::Cmd { .. }));
}

// ---- stream behavior

#[test]
fn lines_report_their_number() {
    let out = parse_all(b"click @1\n\ntap @2\nclick @3\n");
    let lines: Vec<usize> = out
        .iter()
        .map(|p| match p {
            Parsed::Cmd { line, .. } | Parsed::Invalid { line, .. } => *line,
        })
        .collect();
    assert_eq!(lines, vec![1, 3, 4]);
}

#[test]
fn a_line_is_dispatched_when_its_lf_arrives() {
    let mut p = LineParser::new();
    assert!(p.feed(b"click ").is_empty());
    assert!(p.feed(b"@3").is_empty());
    let out = p.feed(b"\n");
    assert_eq!(out.len(), 1);
    assert!(p.finish().is_empty());
}

#[test]
fn finish_emits_the_last_unterminated_line() {
    let mut p = LineParser::new();
    assert_eq!(p.feed(b"click @1\nclick @2").len(), 1);
    let out = p.finish();
    assert_eq!(out.len(), 1);
    assert!(matches!(
        out[0],
        Parsed::Cmd {
            cmd: Cmd::Click(Ref(2)),
            line: 2
        }
    ));
    assert!(p.finish().is_empty(), "finish is idempotent");
}

#[test]
fn too_long_lines_resync_at_the_next_lf() {
    let mut text = String::from("click @1\n");
    text.push_str(&"x".repeat(MAX_LINE + 1));
    text.push_str("\nclick @2\n");
    let out = parse_all(text.as_bytes());
    assert_eq!(out.len(), 3);
    assert!(matches!(
        out[1],
        Parsed::Invalid {
            error: LineError::TooLong,
            line: 2
        }
    ));
    assert!(matches!(
        out[2],
        Parsed::Cmd {
            cmd: Cmd::Click(Ref(2)),
            line: 3
        }
    ));
}

#[test]
fn a_line_of_exactly_the_limit_is_fine() {
    let pad = "x".repeat(MAX_LINE - "say \"\"".len());
    let text = format!("say \"{pad}\"\n");
    assert_eq!(text.len() - 1, MAX_LINE);
    // 4096 bytes of line, but the string is over 2000 bytes: BadString, not TooLong.
    let out = parse_all(text.as_bytes());
    assert!(
        matches!(
            out[0],
            Parsed::Invalid {
                error: LineError::BadString,
                ..
            }
        ),
        "{out:?}"
    );
    let comment = format!("done #{}\n", "x".repeat(MAX_LINE - "done #".len()));
    assert_eq!(comment.len() - 1, MAX_LINE);
    assert!(matches!(
        parse_all(comment.as_bytes())[0],
        Parsed::Cmd {
            cmd: Cmd::Done(None),
            ..
        }
    ));
}

#[test]
fn an_unterminated_too_long_tail_is_reported_by_finish() {
    let mut p = LineParser::new();
    assert!(p.feed("x".repeat(MAX_LINE * 3).as_bytes()).is_empty());
    let out = p.finish();
    assert_eq!(out.len(), 1);
    assert!(matches!(
        out[0],
        Parsed::Invalid {
            error: LineError::TooLong,
            ..
        }
    ));
}

#[test]
fn ignore_takes_nothing_ends_the_turn_and_is_no_action() {
    assert_eq!(one("ignore"), Cmd::Ignore);
    assert_eq!(one("ignore # talking to Anna"), Cmd::Ignore);
    assert_eq!(bad(r#"ignore "x""#), LineError::Trailing);
    assert!(Cmd::Ignore.ends_turn());
    assert!(!Cmd::Ignore.is_action() && !Cmd::Ignore.is_overlay());
    let out = parse_all(
        b"ignore
click @2
",
    );
    assert_eq!(out.len(), 1, "{out:?}");
}

#[test]
fn nothing_after_done_fail_or_ask() {
    for end in ["done", r#"fail "no""#, r#"ask "which?""#] {
        let out = parse_all(format!("click @1\n{end}\nclick @2\ntap @3\ndone\n").as_bytes());
        assert_eq!(out.len(), 2, "{end}: {out:?}");
        assert!(matches!(
            out[0],
            Parsed::Cmd {
                cmd: Cmd::Click(Ref(1)),
                ..
            }
        ));
    }
}

#[test]
fn done_ends_the_turn_for_later_feeds_too() {
    let mut p = LineParser::new();
    assert_eq!(p.feed(b"done\n").len(), 1);
    assert!(p.feed(b"click @1\n").is_empty());
    assert!(p.finish().is_empty());
}

#[test]
fn say_and_wait_do_not_end_the_turn() {
    let out = parse_all(b"say \"a\"\nwait 10ms\nsay \"b\"\nclick @1\n");
    assert_eq!(out.len(), 4);
}

#[test]
fn the_thirteenth_action_line_hits_the_batch_cap() {
    let mut text = String::new();
    for i in 1..=14 {
        text.push_str(&format!("click @{i}\n"));
    }
    text.push_str("done\n");
    let out = parse_all(text.as_bytes());
    assert_eq!(out.len(), 15);
    for p in &out[..12] {
        assert!(matches!(
            p,
            Parsed::Cmd {
                cmd: Cmd::Click(_),
                ..
            }
        ));
    }
    assert!(matches!(
        out[12],
        Parsed::Invalid {
            error: LineError::BatchCap,
            ..
        }
    ));
    assert!(matches!(
        out[13],
        Parsed::Invalid {
            error: LineError::BatchCap,
            ..
        }
    ));
    assert!(
        matches!(
            out[14],
            Parsed::Cmd {
                cmd: Cmd::Done(None),
                ..
            }
        ),
        "done still ends the turn"
    );
}

#[test]
fn only_actions_count_for_the_batch_cap_and_invalid_lines_do_not() {
    let mut text = String::new();
    for i in 1..=12 {
        text.push_str(&format!("tap @{i}\nsay \"s\"\nwait 1ms\nclick @{i}\n"));
    }
    let out = parse_all(text.as_bytes());
    let clicks = out
        .iter()
        .filter(|p| {
            matches!(
                p,
                Parsed::Cmd {
                    cmd: Cmd::Click(_),
                    ..
                }
            )
        })
        .count();
    assert_eq!(clicks, 12);
    assert!(!out.iter().any(|p| matches!(
        p,
        Parsed::Invalid {
            error: LineError::BatchCap,
            ..
        }
    )));
}

#[test]
fn is_action_covers_exactly_the_os_verbs() {
    assert!(Cmd::Click(Ref(1)).is_action());
    assert!(Cmd::Key(combo("a", false, false, false, false)).is_action());
    assert!(Cmd::Open("x".into()).is_action());
    assert!(!Cmd::Wait(1).is_action());
    assert!(!Cmd::Done(None).is_action());
    assert!(!Cmd::Say("x".into()).is_action());
}

#[test]
fn screenshot_takes_the_screen_the_window_an_element_or_a_pixel_box() {
    use crate::atlas::plan::line::{Region, ShotArea};
    assert_eq!(one("screenshot"), Cmd::Screenshot(ShotArea::Screen));
    assert_eq!(one("screenshot screen"), Cmd::Screenshot(ShotArea::Screen));
    assert_eq!(one("screenshot window"), Cmd::Screenshot(ShotArea::Window));
    assert_eq!(
        one("screenshot @7"),
        Cmd::Screenshot(ShotArea::Region(Region::Ref(Ref(7))))
    );
    assert_eq!(
        one("screenshot 10 20 300 200"),
        Cmd::Screenshot(ShotArea::Region(Region::Px {
            x: 10.0,
            y: 20.0,
            w: 300.0,
            h: 200.0
        }))
    );
    assert!(Cmd::Screenshot(ShotArea::Screen).is_action());
}

#[test]
fn the_verb_table_lists_every_verb_the_parser_accepts() {
    let samples = [
        "click @1",
        "doubleclick @1",
        "rightclick @1",
        "drag 1 2 3 4",
        "focus @1",
        "set @1 \"a\"",
        "type \"a\"",
        "key a",
        "press a",
        "scroll down",
        "menu \"A\"",
        "open \"A\"",
        "open_url https://a.b",
        "wait 1ms",
        "point @1",
        "answer \"a\"",
        "circle @1",
        "box @1",
        "arrow 1 2 3 4",
        "label 1 2 \"a\"",
        "clear",
        "screenshot",
        "ask \"a\"",
        "say \"a\"",
        "done",
        "fail \"a\"",
        "note 1 2 3 4 \"a\"",
        "draw 1 2 3 4",
        "move k1 1 2",
        "resize k1 3 4",
        "edit k1 \"a\"",
        "delete k1",
        "ignore",
        // Move the pointer onto an element.
        "hover @1",
        // Open by name through Spotlight.
        "spotlight \"A\"",
        // Select all, delete, type.
        "replace @1 \"a\"",
        // A fact kept over the turns, and selecting a line.
        "remember \"a\"",
        "tripleclick @1",
        // A click on the next screen.
        "then click \"A\"",
        // Words of a text, selected by their place in it.
        "select @1 \"a\"",
        // The color and alignment of a mark.
        "style k1 red",
        // A key or a mouse button down for a time, and up again.
        "hold a",
        "release",
        // Steps for the moment when a control shows something.
        "when @1 gone: click @2",
    ];
    assert_eq!(samples.len(), VERBS.len());
    for s in samples {
        let verb = s.split(' ').next().unwrap();
        assert!(VERBS.contains(&verb), "{verb}");
        one(s);
    }
}

// ---- properties

fn fragment() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("click @3\n".to_string()),
        Just("type \"héllo wörld 😀\"\n".to_string()),
        Just("key cmd+shift+t\n".to_string()),
        Just("menu \"File\" > \"New Window\"\n".to_string()),
        Just("scroll @2 down 4\n".to_string()),
        Just("wait 100ms\n".to_string()),
        Just("click 12 34\n".to_string()),
        Just("drag 1 2 3 4\n".to_string()),
        Just("drag @1 300 4\n".to_string()),
        Just("click @3 cmd+shift\n".to_string()),
        Just("key down x5\n".to_string()),
        Just("scroll right 2 300 400\n".to_string()),
        Just("point 5 6 \"x\"\n".to_string()),
        Just("box @2\n".to_string()),
        Just("open_url https://a.b\n".to_string()),
        Just("```text\n".to_string()),
        Just("# note\n".to_string()),
        Just("tap @1\n".to_string()),
        Just("\r\n".to_string()),
        Just("\n".to_string()),
        Just("done\n".to_string()),
        Just("say \"é\"".to_string()),
        "\\PC{0,30}\n",
        "\\PC{0,12}",
        proptest::collection::vec(any::<u8>(), 0..20)
            .prop_map(|b| String::from_utf8_lossy(&b).into_owned()),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // Any chunking, including splits inside a multibyte character, gives what the whole text gives.
    #[test]
    fn chunking_never_changes_the_result(parts in proptest::collection::vec(fragment(), 0..24), cuts in proptest::collection::vec(0usize..200, 0..12)) {
        let text: String = parts.concat();
        let bytes = text.as_bytes();
        let whole = parse_all(bytes);
        let mut at: Vec<usize> = cuts.iter().map(|c| c % (bytes.len() + 1)).collect();
        at.sort_unstable();
        let mut p = LineParser::new();
        let mut got = Vec::new();
        let mut from = 0;
        for cut in at {
            got.extend(p.feed(&bytes[from..cut]));
            from = cut;
        }
        got.extend(p.feed(&bytes[from..]));
        got.extend(p.finish());
        prop_assert_eq!(got, whole);
    }

    #[test]
    fn byte_at_a_time_matches_the_whole(parts in proptest::collection::vec(fragment(), 0..12)) {
        let text: String = parts.concat();
        let whole = parse_all(text.as_bytes());
        let mut p = LineParser::new();
        let mut got = Vec::new();
        for b in text.as_bytes() {
            got.extend(p.feed(std::slice::from_ref(b)));
        }
        got.extend(p.finish());
        prop_assert_eq!(got, whole);
    }

    // Arbitrary bytes never panic, and what comes out respects the limits.
    #[test]
    fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..6000)) {
        let out = parse_all(&bytes);
        let mut actions = 0;
        for p in &out {
            if let Parsed::Cmd { cmd, .. } = p {
                if cmd.is_action() {
                    actions += 1;
                }
                match cmd {
                    Cmd::Set(_, s) | Cmd::Type(_, s) | Cmd::Open(s) | Cmd::OpenUrl(s) | Cmd::Ask(s) | Cmd::Say(s) | Cmd::Fail(s) => prop_assert!(s.len() <= 2000),
                    Cmd::ClickPx { x, y, .. } => prop_assert!(*x >= 0.0 && *y >= 0.0 && *x <= 99999.0 && *y <= 99999.0),
                    Cmd::Wait(ms) => prop_assert!(*ms <= 5000),
                    Cmd::Scroll { pages, .. } | Cmd::ScrollPx { pages, .. } => prop_assert!((1..=20).contains(pages)),
                    Cmd::KeyTimes(_, n) => prop_assert!((2..=20).contains(n)),
                    Cmd::Key(k) => prop_assert!(COMBO_KEYS.contains(&k.key.as_str())),
                    _ => {}
                }
            }
        }
        prop_assert!(actions <= MAX_ACTIONS);
    }

    #[test]
    fn arbitrary_text_lines_never_panic(line in "\\PC{0,300}") {
        let _ = parse_all(format!("{line}\n").as_bytes());
    }

    // Whatever is typed is what the planner wrote: every JSON string survives the round trip.
    #[test]
    fn json_strings_round_trip(s in "\\PC{0,200}") {
        let quoted = serde_json::to_string(&s).unwrap();
        prop_assume!(s.len() <= 2000);
        let out = parse_all(format!("type {quoted}\n").as_bytes());
        prop_assert_eq!(out.len(), 1);
        match &out[0] {
            Parsed::Cmd { cmd: Cmd::Type(None, got), .. } => prop_assert_eq!(got, &s),
            other => prop_assert!(false, "{other:?}"),
        }
    }
}

// ---- notes, freehand drawing and editing a mark --------------------------------------

#[test]
fn notes_drawings_and_mark_edits_parse() {
    assert_eq!(
        one(r#"note 10 20 300 80 "Buy milk""#),
        Cmd::Note {
            x: 10.0,
            y: 20.0,
            w: 300.0,
            h: 80.0,
            text: "Buy milk".into(),
            size: None
        }
    );
    assert_eq!(
        one(r#"note 10 20 300 80 "Big" size 40"#),
        Cmd::Note {
            x: 10.0,
            y: 20.0,
            w: 300.0,
            h: 80.0,
            text: "Big".into(),
            size: Some(40)
        }
    );
    assert_eq!(
        one("draw 1 2 3 4 5 6"),
        Cmd::Draw(vec![(1.0, 2.0), (3.0, 4.0), (5.0, 6.0)])
    );
    assert_eq!(
        one("move k3 40 50"),
        Cmd::Move {
            id: 3,
            x: 40.0,
            y: 50.0
        }
    );
    assert_eq!(
        one("resize k3 400 120"),
        Cmd::Resize {
            id: 3,
            w: 400.0,
            h: 120.0,
            size: None
        }
    );
    assert_eq!(
        one("resize k3 400 120 size 32"),
        Cmd::Resize {
            id: 3,
            w: 400.0,
            h: 120.0,
            size: Some(32)
        }
    );
    assert_eq!(
        one(r#"edit k3 "Buy oat milk""#),
        Cmd::Edit {
            id: 3,
            text: "Buy oat milk".into()
        }
    );
    assert_eq!(one("delete k3"), Cmd::Delete(3));
    assert_eq!(
        bad("draw 1 2"),
        LineError::Missing,
        "a line needs two points"
    );
    assert_eq!(bad("draw 1 2 3"), LineError::Missing, "x without y");
    assert_eq!(bad("move 3 40 50"), LineError::BadRef, "a mark is k<N>");
    assert_eq!(
        bad("note 1 2 3 4 \"a\" size 300"),
        LineError::BadAmount,
        "text size 8 to 120"
    );
    let many: String = (0..33).map(|i| format!(" {i} {i}")).collect();
    assert_eq!(
        bad(&format!("draw{many}")),
        LineError::TooMany,
        "at most 32 points"
    );
    for l in [
        "note 1 2 3 4 \"a\"",
        "draw 1 2 3 4",
        "move k1 1 2",
        "resize k1 3 4",
        "edit k1 \"a\"",
        "delete k1",
    ] {
        let c = one(l);
        assert!(c.is_overlay() && !c.is_action() && !c.ends_turn(), "{l}");
    }
}

// ---- acting like a person at the Mac: held keys, triple click, drags by element, key runs,
// scrolling at a point

#[test]
fn a_click_takes_held_keys_after_its_target() {
    use crate::atlas::action::{Mods, MouseButton};
    let with = |target, button, count, mods| Cmd::ClickWith {
        target,
        button,
        count,
        mods,
    };
    let cmd = Mods {
        cmd: true,
        ..Mods::default()
    };
    let (left, right) = (MouseButton::Left, MouseButton::Right);
    assert_eq!(one("click @3 cmd"), with(Target::Ref(Ref(3)), left, 1, cmd));
    assert_eq!(
        one("click 10 20 Shift+Command # extend"),
        with(Target::Px(10.0, 20.0), left, 1, Mods { shift: true, ..cmd })
    );
    assert_eq!(
        one("doubleclick @3 option"),
        with(
            Target::Ref(Ref(3)),
            left,
            2,
            Mods {
                opt: true,
                ..Mods::default()
            }
        )
    );
    assert_eq!(
        one("rightclick @3 cmd"),
        with(Target::Ref(Ref(3)), right, 1, cmd)
    );
    assert_eq!(
        one("tripleclick 5 6"),
        with(Target::Px(5.0, 6.0), left, 3, Mods::default())
    );
    for l in [
        "click @3 now",
        "click @3 cmd+cmd",
        "click @3 cmd shift",
        "click @3 +",
    ] {
        assert_eq!(bad(l), LineError::Trailing, "{l}");
    }
    assert!(one("tripleclick @1").is_action());
}

#[test]
fn a_drag_end_may_be_an_element() {
    assert_eq!(
        one("drag @1 @2"),
        Cmd::DragTo {
            from: Target::Ref(Ref(1)),
            to: Target::Ref(Ref(2))
        }
    );
    assert_eq!(
        one("drag @1 30 40"),
        Cmd::DragTo {
            from: Target::Ref(Ref(1)),
            to: Target::Px(30.0, 40.0)
        }
    );
    assert_eq!(bad("drag @1"), LineError::Missing);
    assert!(one("drag @1 @2").is_action());
}

#[test]
fn a_key_may_be_pressed_several_times() {
    let down = combo("down", false, false, false, false);
    assert_eq!(one("key down x8"), Cmd::KeyTimes(down.clone(), 8));
    assert_eq!(one("press down X20"), Cmd::KeyTimes(down.clone(), 20));
    assert_eq!(one("key down x1"), Cmd::Key(down));
    for l in ["key down x0", "key down x21", "key down x", "key down x999"] {
        assert_eq!(bad(l), LineError::BadAmount, "{l}");
    }
    assert_eq!(bad("key down 8"), LineError::Trailing);
}

#[test]
fn a_scroll_may_name_the_point_it_scrolls() {
    let px = |x, y, dir, pages| Cmd::ScrollPx { x, y, dir, pages };
    assert_eq!(one("scroll right 300 400"), px(300.0, 400.0, Dir::Right, 1));
    assert_eq!(one("scroll down 3 300 400"), px(300.0, 400.0, Dir::Down, 3));
    assert_eq!(one("scroll down 3 5 6"), px(5.0, 6.0, Dir::Down, 3));
    for l in [
        "scroll down 5 6",
        "scroll down @1 300 400",
        "scroll down 21 300 400",
        "scroll down 1 2 3 4",
        "scroll down 2.5",
    ] {
        assert_eq!(bad(l), LineError::BadAmount, "{l}");
    }
}

#[test]
fn an_answers_point_may_be_in_brackets_as_the_command_list_shows_it() {
    // Seen from a real planner: `answer "..." [333 43]`, copied from "[@N | X Y]".
    for (l, at) in [
        ("[333 43]", Target::Px(333.0, 43.0)),
        ("[ 333, 43 ]", Target::Px(333.0, 43.0)),
        ("[@7]", Target::Ref(Ref(7))),
        ("[7]", Target::Ref(Ref(7))),
    ] {
        let text = "x".to_string();
        assert_eq!(
            one(&format!("answer \"x\" {l}")),
            Cmd::Answer { text, at: Some(at) },
            "{l}"
        );
    }
    for l in ["[333 43", "[333 43 5]", "[]", "[x y]", "[@7 @8]"] {
        bad(&format!("answer \"x\" {l}"));
    }
}

#[test]
fn a_complete_command_that_only_speaks_or_draws_may_have_harmless_text_behind_it() {
    // A local planner adds words behind a command; that must not lose the line.
    let done = || Cmd::Done(Some("Saved".into()));
    for tail in [
        ".",
        " .",
        "\"",
        "```",
        " // that was all",
        " (nothing left)",
    ] {
        assert_eq!(one(&format!("done \"Saved\"{tail}")), done(), "{tail}");
    }
    for l in ["done.", "done```", "done // all set", "done (all set)"] {
        assert_eq!(one(l), Cmd::Done(None), "{l}");
    }
    let text = || "x".to_string();
    assert_eq!(one("say \"x\"."), Cmd::Say(text()));
    assert_eq!(
        one("answer \"x\"."),
        Cmd::Answer {
            text: text(),
            at: None
        }
    );
    assert_eq!(one("open \"x\"```"), Cmd::Open(text()));
    // Copied from the command list, as in `answer "text" [@N | X Y]`.
    for l in [
        "note 1 2 3 4 \"x\" [size 40]",
        "note 1 2 3 4 \"x\" size 40 .",
        "note 1 2 3 4 \"x\" size 40 (big)",
    ] {
        let size = Some(40);
        assert!(
            matches!(one(l), Cmd::Note { size: s, .. } if s == size),
            "{l}"
        );
    }
}

#[test]
fn text_behind_a_command_that_acts_or_that_may_mean_something_is_still_refused() {
    for l in [
        "click @3 .",
        "click @3 (the button)",
        "type \"x\".",
        "type \"x\" (then return)",
        "set @1 \"x\"```",
        "key return .",
        "menu \"File\" > \"Print\" (only page 2)",
        "delete k1 .",
        "then click \"Send\".",
        "done \"Saved\" and closed it",
        "done \"Saved\" click @4",
        "say \"the \"key\" is here\"",
        "note 1 2 3 4 \"x\" [size]",
        "note 1 2 3 4 \"x\" [40]",
    ] {
        bad(l);
    }
}

#[test]
fn a_refused_line_is_kept_for_the_planner_and_its_shape_for_the_log() {
    let mut p = LineParser::new();
    p.feed(b"done\x20\"ok\" bye\nclick @2\n");
    assert_eq!(p.refused(1), Some("done \"ok\" bye"));
    assert_eq!(p.refused(2), None);
    let long = format!("say \"x\" {}", "é".repeat(300));
    p.feed(format!("{long}\n").as_bytes());
    assert_eq!(p.refused(3).unwrap().chars().count(), 200);

    assert_eq!(
        shape("note 120 80 400 60 \"The key is \\\"here\\\"\" [size 24] Anna's"),
        "note 000 00 000 00 \"…\" [size 00] …'…"
    );
    assert_eq!(shape("type PIN 1234 \"open"), "type … 0000 \"…");
}

#[test]
fn select_names_words_of_a_text() {
    assert_eq!(
        one("select @4 \"old words\""),
        Cmd::Select(Some(Ref(4)), "old words".into())
    );
    assert_eq!(one("select \"a\""), Cmd::Select(None, "a".into()));
    assert!(one("select \"a\"").is_action());
    for l in [
        "select",
        "select @4",
        "select @4 \"\"",
        "select old words",
        "select @4 \"a\" \"b\"",
    ] {
        bad(l);
    }
}

#[test]
fn the_size_of_a_note_may_be_a_bare_number() {
    // A note must not be refused over its last number.
    assert!(matches!(
        one("note 10 20 300 80 \"x\" 24"),
        Cmd::Note { size: Some(24), .. }
    ));
    for l in [
        "note 1 2 3 4 \"x\" 4",
        "note 1 2 3 4 \"x\" 24 24",
        "note 1 2 3 4 \"x\" big",
        "resize k1 30 40 50",
    ] {
        bad(l);
    }
}

#[test]
fn a_sentence_that_begins_with_done_is_prose() {
    // Taken for a command gone wrong, it would refuse the real `done` after it.
    for l in [
        "Done. The word is bold now.",
        "Done! Now I click Save:",
        "done. the word is bold now.",
        "**Done.** The word is bold now.",
    ] {
        assert_eq!(parse_line(l), Err(LineError::Prose), "{l}");
    }
    for l in ["Done.", "done!", "Done", "done. # all set"] {
        assert_eq!(one(l), Cmd::Done(None), "{l}");
    }
    assert_eq!(one("Done. \"Saved\""), Cmd::Done(Some("Saved".into())));
    // A command inside it still is one that never ran.
    assert!(matches!(
        parse_line("Done. Now I click @3."),
        Err(LineError::UnknownVerb(_))
    ));
}

// ---- color and alignment ---------------------------------------------------------------

fn style_of(words: &str) -> Style {
    match one(&format!("style k1 {words}")) {
        Cmd::Style { id: 1, style } => style,
        other => panic!("{words}: {other:?}"),
    }
}

#[test]
fn style_words_say_color_and_alignment_in_any_order() {
    use crate::atlas::runtime::{InkAlign, InkColor, InkValign};
    let all = Style {
        color: Some(InkColor::Red),
        align: Some(InkAlign::Center),
        valign: Some(InkValign::Middle),
    };
    for l in [
        "red center middle",
        "middle red center",
        "Center Middle RED",
        "[red center middle]",
        "red center middle.",
    ] {
        assert_eq!(style_of(l), all, "{l}");
    }
    for (word, color) in INK_COLORS {
        let want = Style {
            color: Some(color),
            ..Style::default()
        };
        assert_eq!(style_of(word), want, "{word}");
    }
    let c = one("style k1 right bottom");
    assert!(c.is_overlay() && !c.is_action() && !c.ends_turn());
}

#[test]
fn every_drawing_command_takes_style_words_behind_its_arguments() {
    for (plain, words) in [
        ("note 10 20 300 80 \"Hi\" size 40", "red center middle"),
        ("note 10 20 300 80 \"Hi\"", "bottom"),
        ("note 10 20 300 80 \"in red center\"", "blue"),
        ("draw 1 2 3 4 5 6", "yellow"),
        ("circle @3", "green"),
        ("circle 1 2 3 4", "orange"),
        ("box @3", "pink"),
        ("box 1 2 3 4", "purple"),
        ("arrow 1 2 3 4", "white"),
        ("label 1 2 \"red\"", "red"),
    ] {
        let styled = one(&format!("{plain} {words}"));
        assert_eq!(
            styled,
            Cmd::Styled(Box::new(one(plain)), style_of(words)),
            "{plain}"
        );
        assert!(styled.is_overlay() && !styled.is_action(), "{plain}");
    }
    // The size of a note may stand among them, and in the brackets of the command list.
    for l in [
        "note 1 2 3 4 \"x\" red size 40 center",
        "note 1 2 3 4 \"x\" 40 center red",
        "note 1 2 3 4 \"x\" [size 40] [red center]",
        "note 1 2 3 4 \"x\" [size 40 red center]",
    ] {
        let plain = one("note 1 2 3 4 \"x\" size 40");
        let want = Cmd::Styled(Box::new(plain), style_of("red center"));
        assert_eq!(one(l), want, "{l}");
    }
    // Words in the text are the text's.
    assert!(matches!(one("note 1 2 3 4 \"red\""), Cmd::Note { .. }));
    // As many points as a line takes, and a color.
    let many: String = (0..MAX_DRAW_POINTS).map(|i| format!(" {i} {i}")).collect();
    assert!(matches!(one(&format!("draw{many} red")), Cmd::Styled(..)));
}

#[test]
fn an_unknown_or_repeated_style_word_is_refused_and_prose_stays_prose() {
    for l in [
        "note 1 2 3 4 \"x\" reddish",
        "note 1 2 3 4 \"x\" red shiny",
        "note 1 2 3 4 \"x\" size 40 red size 30",
        "draw 1 2 3 4 shiny",
        "box @3 red blue",
        "box 1 2 3 4 size 40",
        "arrow 1 2 3 4 center left",
        "label 1 2 \"x\" []",
        "style k1 shiny",
        "style k1 red \"x\"",
        "move k1 1 2 red",
        "click @3 red",
    ] {
        assert_eq!(bad(l), LineError::Trailing, "{l}");
    }
    assert_eq!(bad("draw 1 2 3 red"), LineError::BadNumber);
    assert_eq!(bad("style k1"), LineError::Missing);
    assert_eq!(bad("style 1 red"), LineError::BadRef);
    assert_eq!(bad("style @3 red"), LineError::BadRef);
    assert_eq!(bad("Style is what the note needs."), LineError::Prose);
    // As before the style words.
    assert_eq!(bad("Box is red."), LineError::BadNumber);
}
