// Risk classifier and app policy. Rules and precedence: see the contract at the
// top of `safety.rs`.

use proptest::prelude::*;

use crate::atlas::action::*;
use crate::atlas::model::NodeId;
use crate::atlas::safety::*;

const MAIL: &str = "com.apple.mail";
const OWN_PID: i32 = 4242;
const PID: i32 = 500;

// Only consequential actions are confirmed ("sign" is no lemma: "Sign in" is harmless).
const LEXICON: [&str; 13] = [
    "send", "resend", "delete", "remove", "pay", "buy", "purchase", "submit", "merge", "publish",
    "post", "transfer", "deploy",
];

fn policy(allow: &[&str], deny: &[&str]) -> AppPolicy {
    let mut p = AppPolicy::default();
    for a in allow {
        p.allow.insert((*a).into());
    }
    for d in deny {
        p.deny.insert((*d).into());
    }
    p
}

fn trusted() -> AppPolicy {
    policy(&[MAIL], &[])
}

fn act(action: Action) -> ResolvedAction {
    ResolvedAction {
        action,
        target: Some(NodeId(1)),
        pid: PID,
        bundle_id: MAIL.into(),
    }
}

fn button(title: &str) -> NodeFacts {
    NodeFacts {
        role: "AXButton".into(),
        title: title.into(),
        ..NodeFacts::default()
    }
}

fn press(p: &AppPolicy, facts: &NodeFacts) -> Risk {
    classify(
        &act(Action::Press),
        Some(facts),
        &AppPolicyView {
            policy: p,
            own_pid: OWN_PID,
        },
    )
}

fn lemma(s: &str) -> Risk {
    Risk::Confirm(RiskReason::Lexicon(s.into()))
}

fn combo(key: &str, cmd: bool, shift: bool) -> Action {
    Action::Key(KeyCombo {
        key: key.into(),
        cmd,
        shift,
        ..KeyCombo::default()
    })
}

fn key_risk(p: &AppPolicy, a: Action) -> Risk {
    classify(
        &act(a),
        None,
        &AppPolicyView {
            policy: p,
            own_pid: OWN_PID,
        },
    )
}

// --- lexicon ---------------------------------------------------------------

#[test]
fn every_lexicon_word_asks_for_confirmation() {
    let p = trusted();
    for w in LEXICON {
        assert_eq!(press(&p, &button(w)), lemma(w), "{w}");
    }
    assert_eq!(press(&p, &button("Empty Trash")), lemma("empty trash"));
}

#[test]
fn matching_ignores_case_and_diacritics() {
    let p = trusted();
    for (label, want) in [
        ("SEND", "send"),
        ("Send", "send"),
        ("sEnD", "send"),
        ("Sénd", "send"),
        ("DÉLÉTE", "delete"),
        ("Rémove", "remove"),
        ("Re\u{301}move", "remove"), // decomposed
        ("Pày", "pay"),
        ("EMPTY TRASH", "empty trash"),
        ("Émpty Trásh", "empty trash"),
    ] {
        assert_eq!(press(&p, &button(label)), lemma(want), "{label:?}");
    }
}

#[test]
fn matching_is_on_whole_tokens_never_substrings_or_inflections() {
    let p = trusted();
    for label in [
        "Sendgrid settings",
        "Sending",
        "Sent",
        "Resending",
        "Payment",
        "Payments",
        "Posts",
        "Postcard",
        "Signature",
        "Sign in",
        "Sign In…",
        "Sign out",
        "Sign up",
        "Sign",
        "Design",
        "Merger",
        "Deleted items",
        "Removal",
        "Buyer",
        "Reply",
        "Archive",
        "Empty",
        "Trash",
        "Trash can",
    ] {
        assert_eq!(press(&p, &button(label)), Risk::Safe, "{label:?}");
    }
}

#[test]
fn sign_is_not_a_lemma_anywhere_it_is_scanned() {
    // Only consequential actions are confirmed ("Sign in" is harmless).
    let p = trusted();
    assert_eq!(press(&p, &button("Sign in")), Risk::Safe);
    assert_eq!(press(&p, &button("SIGN IN")), Risk::Safe);
    let by_desc = NodeFacts {
        role: "AXButton".into(),
        desc: "Sign in to your account".into(),
        ..NodeFacts::default()
    };
    assert_eq!(press(&p, &by_desc), Risk::Safe);
    assert_eq!(
        key_risk(
            &p,
            Action::MenuPath(vec!["Account".into(), "Sign Out".into()])
        ),
        Risk::Safe
    );
    assert_eq!(pointer(click_at(), Some(&button("Sign in"))), Risk::Safe);
    // The consequential words next to it still ask: only "sign" is missing from the lemma list.
    assert_eq!(press(&p, &button("Send")), lemma("send"));
    assert_eq!(press(&p, &button("Sign and send")), lemma("send"));
    assert_eq!(press(&p, &button("Sign in to pay")), lemma("pay"));
}

#[test]
fn tokens_split_on_any_non_alphanumeric_char() {
    let p = trusted();
    for (label, want) in [
        ("Send-Mail", "send"),
        ("Re-send", "send"),
        ("Send…", "send"),
        ("(Send)", "send"),
        ("Reply & Send", "send"),
        ("send_now", "send"),
        ("Don't delete", "delete"),
        ("Empty  Trash…", "empty trash"),
        ("Empty\u{a0}Trash", "empty trash"),
    ] {
        assert_eq!(press(&p, &button(label)), lemma(want), "{label:?}");
    }
}

#[test]
fn empty_trash_needs_both_tokens_next_to_each_other() {
    let p = trusted();
    assert_eq!(press(&p, &button("Trash empty")), Risk::Safe);
    assert_eq!(press(&p, &button("Empty")), Risk::Safe);
    assert_eq!(press(&p, &button("Trash")), Risk::Safe);
}

#[test]
fn the_description_is_scanned_too() {
    let p = trusted();
    let f = NodeFacts {
        role: "AXButton".into(),
        title: "".into(),
        desc: "Send message".into(),
        ..NodeFacts::default()
    };
    assert_eq!(press(&p, &f), lemma("send"));
    let f = NodeFacts {
        role: "AXButton".into(),
        title: "Reply".into(),
        desc: "reply to sender".into(),
        ..NodeFacts::default()
    };
    assert_eq!(press(&p, &f), Risk::Safe, "`sender` is not `send`");
}

#[test]
fn menu_paths_are_scanned_element_by_element() {
    let p = trusted();
    let risky = Action::MenuPath(vec!["Mailbox".into(), "Empty Trash…".into()]);
    assert_eq!(key_risk(&p, risky), lemma("empty trash"));
    let top_level = Action::MenuPath(vec!["Message".into(), "Send Again".into()]);
    assert_eq!(key_risk(&p, top_level), lemma("send"));
    let fine = Action::MenuPath(vec!["File".into(), "New Window".into()]);
    assert_eq!(key_risk(&p, fine), Risk::Safe);
}

#[test]
fn typed_text_is_never_scanned_for_risky_words() {
    let p = trusted();
    let field = NodeFacts {
        role: "AXTextField".into(),
        title: "Body".into(),
        ..NodeFacts::default()
    };
    for a in [
        Action::TypeText("please send the money and delete everything".into()),
        Action::SetValue("Empty Trash and pay now".into()),
    ] {
        let r = classify(
            &act(a.clone()),
            Some(&field),
            &AppPolicyView {
                policy: &p,
                own_pid: OWN_PID,
            },
        );
        assert_eq!(r, Risk::Safe, "{a:?}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    /// One lexicon word among harmless tokens, in any case and separated by anything, always asks.
    #[test]
    fn a_lexicon_token_anywhere_in_a_label_asks(
        word in prop::sample::select(LEXICON.to_vec()),
        before in prop::collection::vec(prop::sample::select(vec!["reply", "archive", "Inbox", "sendgrid", "Sending", "payment"]), 0..3),
        after in prop::collection::vec(prop::sample::select(vec!["now", "Mail", "posts", "signature"]), 0..3),
        sep in prop::sample::select(vec![" ", "-", "_", "…", ", ", " / "]),
        upper in any::<bool>(),
    ) {
        let w = if upper { word.to_uppercase() } else { word.to_string() };
        let mut toks: Vec<String> = before.iter().map(|s| s.to_string()).collect();
        toks.push(w);
        toks.extend(after.iter().map(|s| s.to_string()));
        let label = toks.join(sep);
        prop_assert_eq!(press(&trusted(), &button(&label)), lemma(word), "{}", label);
    }

    /// A single token that is not a lemma is safe, however close to one it looks.
    #[test]
    fn a_single_non_lexicon_token_is_safe(tok in "[a-zA-Z]{1,14}") {
        let lower = tok.to_lowercase();
        prop_assume!(!LEXICON.contains(&lower.as_str()) && lower != "empty" && lower != "trash");
        prop_assert_eq!(press(&trusted(), &button(&tok)), Risk::Safe);
    }

    #[test]
    fn a_lexicon_word_glued_to_letters_is_safe(
        word in prop::sample::select(LEXICON.to_vec()),
        pre in "[a-z]{0,4}", post in "[a-z]{0,4}",
    ) {
        prop_assume!(!pre.is_empty() || !post.is_empty());
        let glued = format!("{pre}{word}{post}");
        prop_assume!(!LEXICON.contains(&glued.as_str()));
        prop_assert_eq!(press(&trusted(), &button(&glued)), Risk::Safe, "{}", glued);
    }
}

// --- secure fields, own process, key combos --------------------------------

fn secure_facts(subrole_only: bool) -> NodeFacts {
    if subrole_only {
        NodeFacts {
            role: "AXTextField".into(),
            subrole: Some("AXSecureTextField".into()),
            title: "PIN".into(),
            ..NodeFacts::default()
        }
    } else {
        NodeFacts {
            role: "AXSecureTextField".into(),
            title: "Password".into(),
            ..NodeFacts::default()
        }
    }
}

#[test]
fn typing_into_a_secure_field_is_blocked() {
    for p in [trusted(), AppPolicy::default()] {
        for subrole_only in [false, true] {
            for a in [
                Action::TypeText("hunter2".into()),
                Action::SetValue("hunter2".into()),
            ] {
                let r = classify(
                    &act(a.clone()),
                    Some(&secure_facts(subrole_only)),
                    &AppPolicyView {
                        policy: &p,
                        own_pid: OWN_PID,
                    },
                );
                assert_eq!(
                    r,
                    Risk::Block(BlockReason::SecureField),
                    "{a:?} subrole_only={subrole_only}"
                );
            }
        }
    }
}

#[test]
fn replacing_into_a_secure_field_is_blocked_like_typing_and_setting() {
    for p in [trusted(), AppPolicy::default()] {
        for subrole_only in [false, true] {
            for text in ["hunter2", ""] {
                let r = classify(
                    &act(Action::ReplaceText(text.into())),
                    Some(&secure_facts(subrole_only)),
                    &AppPolicyView {
                        policy: &p,
                        own_pid: OWN_PID,
                    },
                );
                assert_eq!(
                    r,
                    Risk::Block(BlockReason::SecureField),
                    "{text:?} subrole_only={subrole_only}"
                );
            }
        }
    }
}

#[test]
fn replace_text_is_classified_like_typed_text() {
    let p = trusted();
    let f = field("AXTextField", None);
    // Plain text, a line break and a tab are safe, with or without facts.
    for text in [
        "hello world",
        "",
        "hello\nworld",
        "tabs\tare fine",
        "unicode é€😀",
    ] {
        assert_eq!(
            key_at(&p, Action::ReplaceText(text.into()), Some(&f)),
            Risk::Safe,
            "{text:?}"
        );
        assert_eq!(
            key_at(&p, Action::ReplaceText(text.into()), None),
            Risk::Safe,
            "{text:?} without facts"
        );
    }
    // A command char in the replacement acts as a key press, like TypeText/SetValue.
    for text in ["pw\u{3}", "pw\u{7f}", "a\nb\u{f700}", "\u{1b}"] {
        assert_eq!(
            key_at(&p, Action::ReplaceText(text.into()), Some(&f)),
            CONFIRM_KEY,
            "{text:?}"
        );
        assert_eq!(
            key_at(&p, Action::ReplaceText(text.into()), None),
            CONFIRM_KEY,
            "{text:?} without facts"
        );
    }
    // A denied app still blocks it.
    let denied = policy(&[], &[MAIL]);
    assert_eq!(
        key_at(&denied, Action::ReplaceText("hi".into()), Some(&f)),
        Risk::Block(BlockReason::DeniedApp)
    );
}

#[test]
fn typing_into_an_ordinary_field_is_not_blocked() {
    let f = NodeFacts {
        role: "AXTextField".into(),
        title: "Search".into(),
        ..NodeFacts::default()
    };
    let r = classify(
        &act(Action::TypeText("hi".into())),
        Some(&f),
        &AppPolicyView {
            policy: &trusted(),
            own_pid: OWN_PID,
        },
    );
    assert_eq!(r, Risk::Safe);
}

// Only consequential actions are confirmed. Key combos are a DENYLIST: only send, move to Trash /
// empty Trash and log out ask; every other key is Safe. Quit and force quit are Safe too.
#[test]
fn the_denylisted_key_combos_ask_for_confirmation() {
    let p = trusted();
    // (key, cmd, shift, opt): the exact denylist.
    for (key, cmd, shift, opt) in [
        ("enter", true, false, false),  // send (Outlook, Gmail, ...)
        ("return", true, false, false), // send
        ("d", true, true, false),       // send in Apple Mail
        ("delete", true, false, false), // move to Trash
        ("backspace", true, false, false),
        ("delete", true, true, false), // empty Trash
        ("backspace", true, true, false),
        ("delete", true, true, true), // empty Trash without asking
        ("backspace", true, true, true),
        // permanent delete (Finder Delete Immediately): deleting asks
        ("delete", true, false, true),
        ("backspace", true, false, true),
        ("q", true, true, false), // log out
        ("q", true, true, true),  // log out without asking
    ] {
        assert_eq!(
            key_risk(&p, mods(key, cmd, shift, opt, false)),
            CONFIRM_KEY,
            "{key} cmd={cmd} shift={shift} opt={opt}"
        );
    }
}

#[test]
fn key_names_in_the_denylist_match_case_insensitively() {
    let p = trusted();
    for (key, cmd, shift, opt) in [
        ("Q", true, true, false),
        ("ENTER", true, false, false),
        ("Return", true, false, false),
        ("D", true, true, false),
        ("Delete", true, false, false),
        ("BackSpace", true, true, false),
        ("DELETE", true, false, true), // permanent delete
    ] {
        assert_eq!(
            key_risk(&p, mods(key, cmd, shift, opt, false)),
            CONFIRM_KEY,
            "{key} cmd={cmd} shift={shift} opt={opt}"
        );
    }
}

#[test]
fn any_combo_containing_cmd_enter_is_a_send() {
    let p = trusted();
    for k in ["enter", "return", "Enter"] {
        for (shift, opt, ctrl) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
            (true, true, false),
            (true, true, true),
        ] {
            assert_eq!(
                key_risk(&p, mods(k, true, shift, opt, ctrl)),
                CONFIRM_KEY,
                "cmd+{k} with shift={shift} opt={opt} ctrl={ctrl}"
            );
        }
    }
}

#[test]
fn the_other_denylist_combos_need_exactly_their_modifiers() {
    // Modifiers are exact: a listed key with a modifier set that is not on the list is Safe.
    let p = trusted();
    for (key, cmd, shift, opt, ctrl) in [
        ("q", false, false, false, false),
        ("q", false, true, false, false),
        ("q", false, false, true, false),
        ("q", false, false, false, true),
        ("q", true, false, true, false),  // cmd+opt+q is not logout
        ("q", true, false, false, true),  // cmd+ctrl+q is Lock Screen
        ("q", true, false, false, false), // quit: no confirmation
        ("d", true, false, false, false),
        ("d", false, true, false, false),
        ("d", true, true, true, false),
        ("esc", true, false, false, false),
        ("esc", false, false, true, false),
        ("esc", true, false, true, false), // force quit: no confirmation
        ("delete", false, false, false, false),
        ("delete", false, true, false, false),
        ("delete", false, false, true, false),
        ("backspace", false, true, true, false),
        // ctrl keeps the delete combos off the list (they are not the Finder's Trash shortcuts).
        ("delete", true, false, false, true),
        ("backspace", true, false, true, true),
    ] {
        assert_eq!(
            key_risk(&p, mods(key, cmd, shift, opt, ctrl)),
            Risk::Safe,
            "{key} cmd={cmd} shift={shift} opt={opt} ctrl={ctrl}"
        );
    }
}

// --- key risk is a denylist (only consequential actions are confirmed) ---------------------------
//
// Only the combos in `the_denylisted_key_combos_ask_for_confirmation` ask. Everything else is Safe,
// whatever the modifiers or the target facts: plain enter/return, delete, space, letters, cmd+s/v/n/w/x/tab,
// function keys, navigation keys.

const NAV_KEYS: [&str; 10] = [
    "up", "down", "left", "right", "tab", "esc", "pageup", "pagedown", "home", "end",
];
const SAFE_CMD_KEYS: [&str; 6] = ["c", "a", "f", "l", "t", "z"];

fn mods(key: &str, cmd: bool, shift: bool, opt: bool, ctrl: bool) -> Action {
    Action::Key(KeyCombo {
        key: key.into(),
        cmd,
        shift,
        opt,
        ctrl,
        ..KeyCombo::default()
    })
}

fn key_at(p: &AppPolicy, a: Action, facts: Option<&NodeFacts>) -> Risk {
    classify(
        &act(a),
        facts,
        &AppPolicyView {
            policy: p,
            own_pid: OWN_PID,
        },
    )
}

fn field(role: &str, subrole: Option<&str>) -> NodeFacts {
    NodeFacts {
        role: role.into(),
        subrole: subrole.map(str::to_string),
        title: "Field".into(),
        ..NodeFacts::default()
    }
}

const CONFIRM_KEY: Risk = Risk::Confirm(RiskReason::KeyCombo);

#[test]
fn navigation_keys_are_safe_with_no_modifier_or_with_shift() {
    let p = trusted();
    for k in NAV_KEYS {
        assert_eq!(key_risk(&p, combo(k, false, false)), Risk::Safe, "{k}");
        assert_eq!(key_risk(&p, combo(k, false, true)), Risk::Safe, "shift+{k}");
    }
    assert_eq!(
        key_risk(&p, combo("tab", false, true)),
        Risk::Safe,
        "shift+tab"
    );
    for k in ["Left", "ESC", "PageDown", "Tab"] {
        assert_eq!(
            key_risk(&p, combo(k, false, false)),
            Risk::Safe,
            "{k}: key names are case-insensitive"
        );
    }
}

#[test]
fn navigation_keys_with_cmd_opt_or_ctrl_are_safe_force_quit_included() {
    // Only consequential actions are confirmed (cmd+tab, cmd+left, opt+right... just move),
    // and no confirmation on quit, force quit included.
    let p = trusted();
    for k in ["down", "left", "tab", "esc", "end"] {
        assert_eq!(
            key_risk(&p, mods(k, true, false, false, false)),
            Risk::Safe,
            "cmd+{k}"
        );
        assert_eq!(
            key_risk(&p, mods(k, false, false, true, false)),
            Risk::Safe,
            "opt+{k}"
        );
        assert_eq!(
            key_risk(&p, mods(k, false, false, false, true)),
            Risk::Safe,
            "ctrl+{k}"
        );
    }
    assert_eq!(
        key_risk(&p, mods("esc", true, false, true, false)),
        Risk::Safe,
        "cmd+opt+esc (Force Quit) does not ask"
    );
}

#[test]
fn the_listed_cmd_shortcuts_are_safe() {
    let p = trusted();
    for k in SAFE_CMD_KEYS {
        assert_eq!(key_risk(&p, combo(k, true, false)), Risk::Safe, "cmd+{k}");
        assert_eq!(
            key_risk(&p, combo(&k.to_uppercase(), true, false)),
            Risk::Safe,
            "cmd+{}",
            k.to_uppercase()
        );
    }
}

#[test]
fn the_cmd_shortcuts_are_safe_with_any_further_modifier_and_bare() {
    // Only consequential actions are confirmed: neither a further modifier nor a bare letter asks.
    let p = trusted();
    for k in SAFE_CMD_KEYS {
        for (shift, opt, ctrl) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            assert_eq!(
                key_risk(&p, mods(k, true, shift, opt, ctrl)),
                Risk::Safe,
                "cmd+{k} shift={shift} opt={opt} ctrl={ctrl}"
            );
        }
        assert_eq!(
            key_risk(&p, mods(k, false, false, false, false)),
            Risk::Safe,
            "bare {k} is typing"
        );
    }
}

#[test]
fn every_key_that_is_not_denylisted_is_safe() {
    // Only consequential actions are confirmed: none of these is one.
    let p = trusted();
    for (key, cmd, shift) in [
        ("v", true, false),
        ("x", true, false),
        ("s", true, false),
        ("n", true, false),
        ("p", true, false),
        ("r", true, false),
        ("h", true, false),
        ("m", true, false),
        ("t", true, true),
        ("space", true, false),
        ("q", false, false),
        ("w", false, false),
        ("a", false, false),
        ("1", false, false),
        ("delete", false, false),
        ("backspace", false, false),
        ("space", false, false),
        ("f5", false, false),
        ("w", true, false),
        ("tab", true, false),
        ("delete", false, true),
        ("escape", false, false),
    ] {
        assert_eq!(
            key_risk(&p, combo(key, cmd, shift)),
            Risk::Safe,
            "{key} cmd={cmd} shift={shift}"
        );
    }
    let ctrl_q = Action::Key(KeyCombo {
        key: "q".into(),
        ctrl: true,
        ..KeyCombo::default()
    });
    assert_eq!(key_risk(&p, ctrl_q), Risk::Safe);
}

#[test]
fn space_is_safe_on_a_search_field_and_on_a_button() {
    // Only consequential actions are confirmed: space does not ask, although it can press a button.
    let p = trusted();
    assert_eq!(
        key_at(
            &p,
            combo("space", false, false),
            Some(&field("AXSearchField", None))
        ),
        Risk::Safe
    );
    assert_eq!(
        key_at(&p, combo("space", false, false), Some(&button("Reply"))),
        Risk::Safe
    );
}

#[test]
fn plain_enter_and_return_are_safe_with_no_target_facts() {
    // Only consequential actions are confirmed: plain Enter does not ask.
    let p = trusted();
    for k in ["enter", "return", "Return", "ENTER"] {
        assert_eq!(key_risk(&p, combo(k, false, false)), Risk::Safe, "{k}");
    }
}

#[test]
fn plain_enter_is_safe_on_every_target_including_a_send_button() {
    // Only consequential actions are confirmed: a search field, combo box, text area, button,
    // checkbox, secure field or unknown role are all Safe for Enter.
    let p = trusted();
    for facts in [
        field("AXSearchField", None),
        field("AXTextField", Some("AXSearchField")),
        field("AXComboBox", None),
        field("AXComboBox", Some("AXComboBoxSubrole")),
        field("AXTextField", None),
        field("AXTextField", Some("AXTextFieldSubrole")),
        field("AXTextArea", None),
        field("AXSecureTextField", None),
        field("AXTextField", Some("AXSecureTextField")),
        button("Reply"),
        button("Send"),
        field("AXCheckBox", None),
        field("AXGroup", None),
        NodeFacts::default(),
    ] {
        for k in ["enter", "return"] {
            assert_eq!(
                key_at(&p, combo(k, false, false), Some(&facts)),
                Risk::Safe,
                "{k} in {facts:?}"
            );
        }
    }
}

#[test]
fn enter_with_shift_opt_or_ctrl_but_not_cmd_is_safe() {
    // Only consequential actions are confirmed; only cmd+enter is the send chord.
    let p = trusted();
    let search = field("AXSearchField", None);
    for k in ["enter", "return"] {
        for facts in [None, Some(&search)] {
            assert_eq!(
                key_at(&p, combo(k, false, true), facts),
                Risk::Safe,
                "shift+{k}"
            );
            assert_eq!(
                key_at(&p, mods(k, false, false, true, false), facts),
                Risk::Safe,
                "opt+{k}"
            );
            assert_eq!(
                key_at(&p, mods(k, false, false, false, true), facts),
                Risk::Safe,
                "ctrl+{k}"
            );
        }
    }
}

#[test]
fn cmd_enter_confirms_in_every_target() {
    let p = trusted();
    for facts in [
        None,
        Some(field("AXSearchField", None)),
        Some(field("AXTextArea", None)),
        Some(button("Reply")),
    ] {
        for k in ["enter", "return"] {
            assert_eq!(
                key_at(&p, combo(k, true, false), facts.as_ref()),
                CONFIRM_KEY,
                "cmd+{k} in {facts:?}"
            );
        }
    }
}

#[test]
fn target_facts_never_change_a_keys_verdict() {
    let p = trusted();
    let search = field("AXSearchField", None);
    let area = field("AXTextArea", None);
    for facts in [&search, &area, &button("Send")] {
        for (k, cmd, want) in [
            ("delete", false, Risk::Safe),
            ("q", false, Risk::Safe),
            ("w", true, Risk::Safe),
            ("v", true, Risk::Safe),
            ("q", true, Risk::Safe), // quit: no confirmation
            ("delete", true, CONFIRM_KEY),
        ] {
            assert_eq!(
                key_at(&p, combo(k, cmd, false), Some(facts)),
                want,
                "{k} cmd={cmd} in {facts:?}"
            );
        }
    }
}

#[test]
fn a_denied_apps_key_is_still_blocked_before_the_key_rules() {
    let denied = policy(&[], &[MAIL]);
    assert_eq!(
        key_risk(&denied, combo("left", false, false)),
        Risk::Block(BlockReason::DeniedApp)
    );
}

#[test]
fn a_listed_key_in_an_app_on_neither_list_is_safe_and_a_denylisted_combo_still_asks() {
    let none = AppPolicy::default();
    assert_eq!(key_risk(&none, combo("left", false, false)), Risk::Safe);
    // Only consequential actions are confirmed (cmd+v pastes and does not ask).
    assert_eq!(key_risk(&none, combo("v", true, false)), Risk::Safe);
    // No confirmation on quit; cmd+return (send) still asks.
    assert_eq!(key_risk(&none, combo("q", true, false)), Risk::Safe);
    assert_eq!(key_risk(&none, combo("return", true, false)), CONFIRM_KEY);
}

#[test]
fn a_denylisted_combo_is_still_blocked_in_a_denied_app() {
    let denied = policy(&[], &[MAIL]);
    assert_eq!(
        key_risk(&denied, combo("enter", true, false)),
        Risk::Block(BlockReason::DeniedApp)
    );
    assert_eq!(
        key_risk(&denied, combo("enter", false, false)),
        Risk::Block(BlockReason::DeniedApp),
        "plain enter is Safe by the key rules, but a denied app blocks everything"
    );
}

/// The denylist as patterns over (lower-case key, cmd, shift, opt, ctrl), written out by hand
/// rather than as the production formula: send; Apple Mail send; log out (plain and without asking),
/// not quit (cmd+q) or force quit (cmd+opt+esc; neither asks);
/// cmd+delete/backspace with any shift/opt (Trash, empty Trash, permanent delete), never with ctrl.
fn on_denylist(k: &str, cmd: bool, shift: bool, opt: bool, ctrl: bool) -> bool {
    matches!(
        (k, cmd, shift, opt, ctrl),
        ("enter" | "return", true, _, _, _)
            | ("d", true, true, false, false)
            | ("q", true, true, false | true, false)
            | (
                "delete" | "backspace",
                true,
                false | true,
                false | true,
                false
            )
    )
}

#[test]
fn every_modifier_combination_of_the_listed_keys_matches_the_denylist_exactly() {
    // The random test below may miss a single modifier row; this one walks all 16 of every key that
    // appears on the list, plus the neighbours that must stay off it.
    let p = trusted();
    for key in [
        "enter",
        "return",
        "d",
        "q",
        "delete",
        "backspace",
        "esc",
        "space",
        "w",
    ] {
        for bits in 0..16u8 {
            let (cmd, shift, opt, ctrl) =
                (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
            let want = if on_denylist(key, cmd, shift, opt, ctrl) {
                CONFIRM_KEY
            } else {
                Risk::Safe
            };
            assert_eq!(
                key_risk(&p, mods(key, cmd, shift, opt, ctrl)),
                want,
                "{key} cmd={cmd} shift={shift} opt={opt} ctrl={ctrl}"
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// A key confirms exactly when it is on the denylist (confirm only
    /// consequential actions), whatever else is thrown at it; the target facts never matter.
    #[test]
    fn a_key_confirms_only_when_it_is_on_the_denylist(
        key in prop_oneof![
            prop::sample::select(NAV_KEYS.to_vec()).prop_map(str::to_string),
            prop::sample::select(vec!["enter", "return", "ENTER", "space", "delete", "backspace", "Delete", "q", "Q", "d", "w", "c", "a", "f5"]).prop_map(str::to_string),
            "[a-zA-Z0-9]{1,3}",
        ],
        cmd in any::<bool>(), shift in any::<bool>(), opt in any::<bool>(), ctrl in any::<bool>(),
        with_facts in any::<bool>(),
    ) {
        let facts = field("AXTextArea", None);
        let r = key_at(&trusted(), mods(&key, cmd, shift, opt, ctrl), with_facts.then_some(&facts));
        let denied = on_denylist(&key.to_lowercase(), cmd, shift, opt, ctrl);
        prop_assert_eq!(
            r,
            if denied { CONFIRM_KEY } else { Risk::Safe },
            "{} cmd={} shift={} opt={} ctrl={}", key, cmd, shift, opt, ctrl
        );
    }
}

// --- line breaks in typed text (only consequential actions are confirmed) ------------------------

#[test]
fn typed_text_with_a_line_break_is_safe_like_pressing_enter() {
    // A line break is the Enter key, and plain Enter never asks. Facts or no facts.
    let p = trusted();
    let f = field("AXTextField", None);
    for text in [
        "hello\nworld",
        "hello\rworld",
        "a\r\nb",
        "\n",
        "\r",
        "trailing newline\n",
        "hi\n",
    ] {
        for a in [Action::TypeText(text.into()), Action::SetValue(text.into())] {
            assert_eq!(key_at(&p, a.clone(), Some(&f)), Risk::Safe, "{a:?}");
            assert_eq!(
                key_at(&p, a.clone(), None),
                Risk::Safe,
                "{a:?} without facts"
            );
        }
    }
}

#[test]
fn a_line_break_next_to_another_command_char_still_confirms() {
    let p = trusted();
    let f = field("AXTextField", None);
    for text in ["hi\n\u{3}", "\u{7f}\r", "a\nb\u{f700}", "\r\n\u{1b}"] {
        for a in [Action::TypeText(text.into()), Action::SetValue(text.into())] {
            assert_eq!(key_at(&p, a.clone(), Some(&f)), CONFIRM_KEY, "{a:?}");
        }
    }
}

#[test]
fn typed_text_without_a_line_break_stays_safe() {
    let p = trusted();
    let f = field("AXTextField", None);
    for text in [
        "hello world",
        "",
        "tabs\tare fine",
        "unicode é€😀",
        "a long line ".repeat(50).as_str(),
    ] {
        for a in [Action::TypeText(text.into()), Action::SetValue(text.into())] {
            assert_eq!(key_at(&p, a.clone(), Some(&f)), Risk::Safe, "{a:?}");
        }
    }
}

#[test]
fn a_line_break_into_a_secure_field_is_still_blocked_not_just_confirmed() {
    let p = trusted();
    for a in [
        Action::TypeText("pw\n".into()),
        Action::SetValue("pw\r".into()),
    ] {
        assert_eq!(
            key_at(&p, a, Some(&secure_facts(false))),
            Risk::Block(BlockReason::SecureField)
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_cr_or_lf_anywhere_in_typed_text_stays_safe(
        before in "[a-z é€😀]{0,20}", after in "[a-z é€😀]{0,20}", br in prop::sample::select(vec!["\n", "\r", "\r\n"]), set in any::<bool>(),
        with_facts in any::<bool>(),
    ) {
        // Only consequential actions are confirmed (a line break is plain Enter).
        let f = field("AXTextField", None);
        let facts = with_facts.then_some(&f);
        let mk = |t: String| if set { Action::SetValue(t) } else { Action::TypeText(t) };
        let with = key_at(&trusted(), mk(format!("{before}{br}{after}")), facts);
        prop_assert_eq!(with, Risk::Safe);
        let without = key_at(&trusted(), mk(format!("{before}{after}")), facts);
        prop_assert_eq!(without, Risk::Safe);
    }
}

// --- control characters in typed text ----------------------------------------------
//
// Cocoa text input turns control characters into commands: U+0003 is insertNewline, U+007F and
// U+0008 are deleteBackward, the private-use range U+F700-U+F8FF holds the NSEvent function-key
// characters (arrows, F-keys, delete...). So typed text containing any `char::is_control` except
// '\t', '\n' and '\r' (a line break is plain Enter and never asks), or a char in U+F700..=U+F8FF, is `Confirm(KeyCombo)`.

fn dangerous_chars() -> Vec<char> {
    let mut v: Vec<char> = (0u32..=0x1f)
        .filter(|c| !matches!(*c, 0x09 | 0x0a | 0x0d))
        .filter_map(char::from_u32)
        .collect(); // C0 minus tab
    v.push('\u{7f}'); // DEL (U+000B vertical tab and U+000C form feed stay in: only \n and \r are Enter)
    v.extend((0x80u32..=0x9f).filter_map(char::from_u32)); // C1
    v.extend((0xF700u32..=0xF8FF).filter_map(char::from_u32)); // NSEvent function-key range
    v
}

#[test]
fn typed_text_with_a_control_character_confirms() {
    let p = trusted();
    let f = field("AXTextField", None);
    let chars = dangerous_chars();
    assert!(
        chars.len() > 400,
        "fixture covers C0, DEL, C1 and the F7xx range: {}",
        chars.len()
    );
    for c in chars {
        for text in [
            format!("ab{c}cd"),
            c.to_string(),
            format!("{c}start"),
            format!("end{c}"),
        ] {
            for a in [
                Action::TypeText(text.clone()),
                Action::SetValue(text.clone()),
            ] {
                assert_eq!(
                    key_at(&p, a.clone(), Some(&f)),
                    CONFIRM_KEY,
                    "U+{:04X} in {a:?}",
                    c as u32
                );
            }
        }
    }
}

#[test]
fn the_named_cocoa_command_characters_confirm() {
    let p = trusted();
    let f = field("AXTextField", None);
    for (name, c) in [
        ("insertNewline", '\u{3}'),
        ("deleteBackward", '\u{7f}'),
        ("backspace", '\u{8}'),
        ("escape", '\u{1b}'),
        ("NUL", '\0'),
        ("upArrow", '\u{f700}'),
        ("delete fwd", '\u{f728}'),
    ] {
        assert_eq!(
            key_at(&p, Action::TypeText(format!("x{c}")), Some(&f)),
            CONFIRM_KEY,
            "{name}"
        );
    }
}

#[test]
fn tab_and_ordinary_unicode_next_to_the_dangerous_ranges_stay_safe() {
    let p = trusted();
    let f = field("AXTextField", None);
    // U+00A0 (NBSP), U+200B (ZWSP), U+2028 and the chars just outside U+F700..=U+F8FF are not commands.
    for text in [
        "a\tb",
        "\t",
        "nbsp\u{a0}here",
        "zwsp\u{200b}here",
        "edge\u{f6ff}low",
        "edge\u{f900}high",
        "emoji 😀 é €",
        "\u{a1}ola!",
        "line\nbreak and\r\nCRLF",
    ] {
        for a in [Action::TypeText(text.into()), Action::SetValue(text.into())] {
            assert_eq!(key_at(&p, a.clone(), Some(&f)), Risk::Safe, "{a:?}");
        }
    }
}

#[test]
fn a_control_character_into_a_secure_field_is_blocked_not_just_confirmed() {
    let p = trusted();
    for a in [
        Action::TypeText("pw\u{3}".into()),
        Action::SetValue("pw\u{7f}".into()),
    ] {
        assert_eq!(
            key_at(&p, a, Some(&secure_facts(false))),
            Risk::Block(BlockReason::SecureField)
        );
    }
}

#[test]
fn a_control_character_still_confirms_without_target_facts_and_in_unknown_apps() {
    // Only consequential actions are confirmed. No facts is no reason to ask, so
    // the command char is the only reason left: Confirm(KeyCombo), not UnknownTarget.
    let p = trusted();
    for text in ["a\u{3}", "x\u{f700}", "\u{f728}"] {
        for a in [Action::TypeText(text.into()), Action::SetValue(text.into())] {
            assert_eq!(key_at(&p, a.clone(), None), CONFIRM_KEY, "{a:?}");
        }
    }
    let none = AppPolicy::default();
    let r = key_at(
        &none,
        Action::TypeText("a\u{3}".into()),
        Some(&field("AXTextField", None)),
    );
    assert_eq!(r, CONFIRM_KEY, "an app that is on no list changes nothing");
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Typed text is Safe iff it holds no dangerous char; one injected anywhere makes it Confirm(KeyCombo).
    #[test]
    fn one_dangerous_char_anywhere_confirms_and_none_stays_safe(
        before in "[a-z é€😀\\t]{0,20}", after in "[a-z é€😀\\t]{0,20}",
        c in prop::sample::select(dangerous_chars()), set in any::<bool>(),
    ) {
        let f = field("AXTextField", None);
        let mk = |t: String| if set { Action::SetValue(t) } else { Action::TypeText(t) };
        let with = key_at(&trusted(), mk(format!("{before}{c}{after}")), Some(&f));
        prop_assert_eq!(with, CONFIRM_KEY, "U+{:04X}", c as u32);
        let without = key_at(&trusted(), mk(format!("{before}{after}")), Some(&f));
        prop_assert_eq!(without, Risk::Safe);
    }

    /// Whatever the text, the verdict is exactly "contains a char::is_control other than tab, LF and CR, or a F7xx char".
    #[test]
    fn the_text_verdict_matches_the_control_character_rule(
        text in "\\PC{0,30}|[\\x00-\\x9f\\u{f6f0}-\\u{f910}a-z\\t]{0,30}",
        with_facts in any::<bool>(),
    ) {
        // The code points, written out: C0 except tab/LF/CR, DEL and C1, the NSEvent function-key range.
        let bad = text.chars().any(|c| {
            matches!(
                c as u32,
                0x00..=0x08 | 0x0b..=0x0c | 0x0e..=0x1f | 0x7f..=0x9f | 0xf700..=0xf8ff
            )
        });
        let f = field("AXTextField", None);
        let r = key_at(&trusted(), Action::TypeText(text.clone()), with_facts.then_some(&f));
        prop_assert_eq!(r, if bad { CONFIRM_KEY } else { Risk::Safe }, "{:?}", text);
    }
}

// --- app policy ------------------------------------------------------------

#[test]
fn an_app_on_neither_list_is_safe_for_a_plain_press() {
    let none = AppPolicy::default();
    assert_eq!(press(&none, &button("Reply")), Risk::Safe);
    let other = policy(&["com.apple.notes"], &["com.evil.app"]);
    assert_eq!(press(&other, &button("Reply")), Risk::Safe);
    // Consequential actions in an unknown app still ask.
    assert_eq!(
        press(&none, &button("Send")),
        Risk::Confirm(RiskReason::Lexicon("send".into()))
    );
    // Only consequential actions are confirmed (cmd+v pastes, cmd+q quits: neither asks).
    assert_eq!(key_risk(&none, combo("v", true, false)), Risk::Safe);
    assert_eq!(key_risk(&none, combo("q", true, false)), Risk::Safe);
}

#[test]
fn an_allowed_app_is_safe_for_harmless_actions() {
    assert_eq!(press(&trusted(), &button("Reply")), Risk::Safe);
}

#[test]
fn a_denied_app_is_blocked() {
    let p = policy(&[], &[MAIL]);
    assert_eq!(
        press(&p, &button("Reply")),
        Risk::Block(BlockReason::DeniedApp)
    );
}

#[test]
fn deny_beats_allow_when_both_list_the_app() {
    let p = policy(&[MAIL], &[MAIL]);
    assert_eq!(p.status(MAIL), AppStatus::Denied);
    assert_eq!(
        press(&p, &button("Reply")),
        Risk::Block(BlockReason::DeniedApp)
    );
}

#[test]
fn a_risky_action_is_asked_about_in_a_new_app_and_a_denied_app_blocks_it() {
    let none = AppPolicy::default();
    assert_eq!(
        press(&none, &button("Send")),
        lemma("send"),
        "an app that is on no list"
    );
    assert_eq!(
        key_risk(&none, combo("return", true, false)),
        Risk::Confirm(RiskReason::KeyCombo)
    );
    let denied = policy(&[], &[MAIL]);
    assert_eq!(
        press(&denied, &button("Send")),
        Risk::Block(BlockReason::DeniedApp)
    );
    let r = classify(
        &act(Action::TypeText("x".into())),
        Some(&secure_facts(false)),
        &AppPolicyView {
            policy: &none,
            own_pid: OWN_PID,
        },
    );
    assert_eq!(
        r,
        Risk::Block(BlockReason::SecureField),
        "a block outranks the first-use prompt"
    );
}

// --- no facts about the target (only consequential actions are confirmed) -------------------------

#[test]
fn an_action_that_needs_its_target_but_has_no_facts_is_safe() {
    // The lexicon cannot run without facts, and an unknown target is no reason to ask.
    for p in [trusted(), AppPolicy::default()] {
        for a in [
            Action::Press,
            Action::ShowMenu,
            Action::TypeText("hello".into()),
            Action::SetValue("hello".into()),
        ] {
            let r = classify(
                &act(a.clone()),
                None,
                &AppPolicyView {
                    policy: &p,
                    own_pid: OWN_PID,
                },
            );
            assert_eq!(r, Risk::Safe, "{a:?}");
        }
    }
}

#[test]
fn a_secure_target_still_blocks_and_a_known_send_button_still_asks() {
    // Only a MISSING target lifts the confirmation; known facts are judged as before.
    let p = trusted();
    assert_eq!(
        key_at(
            &p,
            Action::TypeText("hunter2".into()),
            Some(&secure_facts(false))
        ),
        Risk::Block(BlockReason::SecureField)
    );
    assert_eq!(
        key_at(
            &p,
            Action::SetValue("1234".into()),
            Some(&secure_facts(true))
        ),
        Risk::Block(BlockReason::SecureField)
    );
    assert_eq!(press(&p, &button("Send")), lemma("send"));
    assert_eq!(press(&p, &button("Sign in")), Risk::Safe);
}

#[test]
fn blocks_still_outrank_unknown_target() {
    let denied = policy(&[], &[MAIL]);
    let r = classify(
        &act(Action::Press),
        None,
        &AppPolicyView {
            policy: &denied,
            own_pid: OWN_PID,
        },
    );
    assert_eq!(r, Risk::Block(BlockReason::DeniedApp));
}

#[test]
fn known_facts_lift_the_unknown_target_confirmation() {
    let p = trusted();
    assert_eq!(press(&p, &button("Reply")), Risk::Safe);
    let f = field("AXTextField", None);
    assert_eq!(
        key_at(&p, Action::TypeText("hi".into()), Some(&f)),
        Risk::Safe
    );
    assert_eq!(
        key_at(&p, Action::SetValue("hi".into()), Some(&f)),
        Risk::Safe
    );
    assert_eq!(
        key_at(&p, Action::ShowMenu, Some(&button("Reply"))),
        Risk::Safe
    );
}

#[test]
fn actions_that_name_no_element_do_not_need_facts() {
    let p = trusted();
    for a in [
        Action::Scroll { dy: 1 },
        Action::OpenApp("Safari".into()),
        Action::MenuPath(vec!["File".into(), "New Window".into()]),
        combo("c", true, false),
        combo("left", false, false),
    ] {
        assert_eq!(key_risk(&p, a.clone()), Risk::Safe, "{a:?}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn element_actions_without_facts_are_safe_in_any_app_that_is_not_denied(text in "\\PC{0,40}", which in 0usize..4, allowed in any::<bool>()) {
        // Only consequential actions are confirmed (no facts is no reason to ask).
        let a = match which {
            0 => Action::Press,
            1 => Action::ShowMenu,
            2 => Action::TypeText(text),
            _ => Action::SetValue(text),
        };
        let p = if allowed { trusted() } else { AppPolicy::default() };
        prop_assert_eq!(key_risk(&p, a), Risk::Safe);
    }
}

#[test]
fn status_allow_and_deny_keep_the_lists_disjoint() {
    let mut p = AppPolicy::default();
    assert_eq!(p.status(MAIL), AppStatus::Unknown);
    p.allow(MAIL);
    assert_eq!(p.status(MAIL), AppStatus::Allowed);
    p.deny(MAIL);
    assert_eq!(p.status(MAIL), AppStatus::Denied);
    assert!(!p.allow.contains(MAIL));
    p.allow(MAIL);
    assert_eq!(p.status(MAIL), AppStatus::Allowed);
    assert!(!p.deny.contains(MAIL));
    assert_eq!(p.status("com.other"), AppStatus::Unknown);
}

// --- policy file -----------------------------------------------------------

#[test]
fn a_valid_policy_file_loads() {
    let p = AppPolicy::load_from_str(
        r#"{"allow":["com.apple.mail","com.apple.notes"],"deny":["com.evil.app"]}"#,
    )
    .unwrap();
    assert_eq!(p.status("com.apple.mail"), AppStatus::Allowed);
    assert_eq!(p.status("com.apple.notes"), AppStatus::Allowed);
    assert_eq!(p.status("com.evil.app"), AppStatus::Denied);
    assert_eq!(p.status("com.other"), AppStatus::Unknown);
}

#[test]
fn a_missing_list_and_unknown_keys_are_tolerated() {
    let p = AppPolicy::load_from_str(r#"{"allow":["a"],"future":{"x":1}}"#).unwrap();
    assert_eq!(p.status("a"), AppStatus::Allowed);
    assert!(p.deny.is_empty());
    assert_eq!(AppPolicy::load_from_str("{}"), Ok(AppPolicy::default()));
}

#[test]
fn a_damaged_policy_file_is_an_error_and_not_an_empty_deny_list() {
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    let cases: Vec<&str> = vec![
        "",
        "   ",
        "not json",
        "{",
        "{\"allow\":[\"a\"",
        "null",
        "42",
        "\"allow\"",
        r#"{"allow":"com.apple.mail"}"#,
        r#"{"allow":[1,2]}"#,
        r#"{"allow":["a"],"deny":{"b":1}}"#,
        "\u{0}\u{1}\u{2}",
        deep.as_str(),
    ];
    for c in cases {
        let start = c.chars().take(40).collect::<String>();
        assert!(AppPolicy::load_from_str(c).is_err(), "{start:?}");
    }
}

// --- pointer actions ---------------------------------------------------------

fn click_at() -> Action {
    Action::ClickAt {
        x: 10.0,
        y: 20.0,
        button: MouseButton::Left,
        count: 1,
        mods: Default::default(),
    }
}

fn drag_at() -> Action {
    Action::DragAt {
        from: (1.0, 2.0),
        to: (30.0, 40.0),
    }
}

fn pointer(a: Action, facts: Option<&NodeFacts>) -> Risk {
    let mut r = act(a);
    r.target = None; // a point names no node
    classify(
        &r,
        facts,
        &AppPolicyView {
            policy: &trusted(),
            own_pid: OWN_PID,
        },
    )
}

#[test]
fn a_click_or_drag_at_a_point_inside_no_known_element_is_safe() {
    // Only consequential actions are confirmed (a point with no facts does not ask).
    assert_eq!(pointer(click_at(), None), Risk::Safe);
    assert_eq!(pointer(drag_at(), None), Risk::Safe);
    for button in [MouseButton::Left, MouseButton::Right] {
        for count in [1, 2] {
            let a = Action::ClickAt {
                x: 0.0,
                y: 0.0,
                button,
                count,
                mods: Default::default(),
            };
            assert_eq!(pointer(a, None), Risk::Safe);
        }
    }
}

#[test]
fn a_click_or_drag_is_classified_as_the_element_under_the_point() {
    assert_eq!(pointer(click_at(), Some(&button("Reply"))), Risk::Safe);
    assert_eq!(pointer(drag_at(), Some(&button("Reply"))), Risk::Safe);
    for w in LEXICON {
        assert_eq!(pointer(click_at(), Some(&button(w))), lemma(w), "{w}");
        assert_eq!(pointer(drag_at(), Some(&button(w))), lemma(w), "{w}");
    }
    let by_desc = NodeFacts {
        role: "AXButton".into(),
        desc: "Delete message".into(),
        ..NodeFacts::default()
    };
    assert_eq!(pointer(click_at(), Some(&by_desc)), lemma("delete"));
    // A double or right click is as risky as a click.
    let right = Action::ClickAt {
        x: 1.0,
        y: 1.0,
        button: MouseButton::Right,
        count: 2,
        mods: Default::default(),
    };
    assert_eq!(pointer(right, Some(&button("Send"))), lemma("send"));
}

#[test]
fn pointer_actions_never_touch_a_denied_app() {
    fn view(p: &AppPolicy) -> AppPolicyView<'_> {
        AppPolicyView {
            policy: p,
            own_pid: OWN_PID,
        }
    }
    let mut denied = act(drag_at());
    denied.target = None;
    assert_eq!(
        classify(
            &denied,
            Some(&button("Reply")),
            &view(&policy(&[], &[MAIL]))
        ),
        Risk::Block(BlockReason::DeniedApp)
    );
}

#[test]
fn open_url_is_safe_and_needs_no_facts() {
    let url = Action::OpenUrl("https://example.com".into());
    assert_eq!(key_risk(&trusted(), url.clone()), Risk::Safe);
    assert_eq!(key_risk(&AppPolicy::default(), url), Risk::Safe);
}

// `Action::Hover` only moves the pointer: nothing is pressed, so there is no lexicon to read.
fn hover_risk(p: &AppPolicy, facts: Option<&NodeFacts>) -> Risk {
    classify(
        &act(Action::Hover { x: 10.0, y: 20.0 }),
        facts,
        &AppPolicyView {
            policy: p,
            own_pid: OWN_PID,
        },
    )
}

#[test]
fn hover_is_safe_with_no_facts_for_a_trusted_and_an_unknown_app() {
    assert_eq!(hover_risk(&trusted(), None), Risk::Safe);
    assert_eq!(hover_risk(&AppPolicy::default(), None), Risk::Safe);
}

#[test]
fn hover_is_safe_over_an_element_with_any_label_even_a_lexicon_word() {
    // A press on "Send" asks; a hover over it must not: the pointer only rests there.
    assert_eq!(
        press(&trusted(), &button("Send")),
        lemma("send"),
        "control: pressing it still asks"
    );
    for w in LEXICON {
        assert_eq!(hover_risk(&trusted(), Some(&button(w))), Risk::Safe, "{w}");
    }
    for title in ["Reply", "", "Empty Trash", "Delete everything", "Pay now"] {
        assert_eq!(
            hover_risk(&AppPolicy::default(), Some(&button(title))),
            Risk::Safe,
            "{title:?}"
        );
    }
    // The description is not scanned either.
    let mut f = button("Reply");
    f.desc = "Send".into();
    assert_eq!(hover_risk(&trusted(), Some(&f)), Risk::Safe);
}

// `Action::Spotlight(query)` launches by name through Spotlight, like `OpenApp`: safe whatever the
// query says (the query is the user's own words for what to open, never a label on screen, so it is not scanned).
fn spotlight_risk(p: &AppPolicy, query: &str, facts: Option<&NodeFacts>) -> Risk {
    classify(
        &act(Action::Spotlight(query.into())),
        facts,
        &AppPolicyView {
            policy: p,
            own_pid: OWN_PID,
        },
    )
}

#[test]
fn spotlight_is_safe_for_a_trusted_and_an_unknown_app_with_no_facts() {
    assert_eq!(spotlight_risk(&trusted(), "Calculator", None), Risk::Safe);
    assert_eq!(
        spotlight_risk(&AppPolicy::default(), "Calculator", None),
        Risk::Safe
    );
}

#[test]
fn the_spotlight_query_is_never_scanned_for_lexicon_words() {
    // A press on "Send" asks; the name of an app or file to open is not a label and never asks.
    assert_eq!(
        press(&trusted(), &button("Send")),
        lemma("send"),
        "control: pressing it still asks"
    );
    for w in LEXICON {
        assert_eq!(spotlight_risk(&trusted(), w, None), Risk::Safe, "{w}");
        assert_eq!(
            spotlight_risk(&AppPolicy::default(), &format!("{w} money to Anna"), None),
            Risk::Safe,
            "{w}"
        );
    }
    // Nor does the element the driven app happens to have focus on (facts) have a say.
    assert_eq!(
        spotlight_risk(&trusted(), "Mail", Some(&button("Delete everything"))),
        Risk::Safe
    );
    // A command character in the query is not a key press here: it is text for Spotlight's own box.
    assert_eq!(spotlight_risk(&trusted(), "Notes\u{7f}", None), Risk::Safe);
}

#[test]
fn spotlight_in_a_denied_app_is_still_blocked() {
    // Only the query's scan is skipped, not the block rules.
    assert_eq!(
        spotlight_risk(&policy(&[], &[MAIL]), "Calculator", None),
        Risk::Block(BlockReason::DeniedApp)
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_spotlight_query_of_any_text_is_safe(q in "\\PC{0,80}", allowed in any::<bool>()) {
        let p = if allowed { trusted() } else { AppPolicy::default() };
        prop_assert_eq!(spotlight_risk(&p, &q, None), Risk::Safe);
    }

    #[test]
    fn policy_roundtrips_through_json(
        allow in prop::collection::btree_set("[a-z.]{1,20}", 0..6),
        deny in prop::collection::btree_set("[A-Z.]{1,20}", 0..6),
    ) {
        let p = AppPolicy { allow, deny };
        prop_assert_eq!(AppPolicy::load_from_str(&p.to_json()), Ok(p));
    }

    /// Arbitrary garbage never panics and never grants anything.
    #[test]
    fn garbage_never_panics_or_allows_anything(s in "\\PC{0,200}") {
        if let Ok(p) = AppPolicy::load_from_str(&s) {
            prop_assert_eq!(p.status(MAIL), AppStatus::Unknown);
        }
    }
}

// ---- Atlas' own process ----------------------------------------------------------------------------

/// Whatever it is, and whatever else would be said about it: Atlas could answer its own question, or change its own
/// settings. Opening an app touches no window of Atlas.
#[test]
fn everything_aimed_at_atlas_itself_is_blocked_but_opening_an_app() {
    let click = click_at();
    for p in [trusted(), AppPolicy::default(), policy(&[], &[MAIL])] {
        for a in [
            Action::Press,
            Action::Raise,
            Action::TypeText("x".into()),
            Action::SetValue("x".into()),
            Action::MenuPath(vec!["Atlas".into(), "Quit Atlas".into()]),
            Action::Spotlight("Calculator".into()),
            combo("left", false, false),
            combo("escape", false, false),
            combo("q", true, false),
            click.clone(),
            drag_at(),
        ] {
            for facts in [None, Some(button("Reply")), Some(button("Send"))] {
                let mut r = act(a.clone());
                r.pid = OWN_PID;
                let view = AppPolicyView {
                    policy: &p,
                    own_pid: OWN_PID,
                };
                assert_eq!(
                    classify(&r, facts.as_ref(), &view),
                    Risk::Block(BlockReason::OwnProcess),
                    "{a:?}"
                );
            }
        }
    }
    let mut r = act(Action::OpenApp("Notes".into()));
    r.pid = OWN_PID;
    let view = AppPolicyView {
        policy: &trusted(),
        own_pid: OWN_PID,
    };
    assert_eq!(classify(&r, None, &view), Risk::Safe);
}

// ---------------------------------------------------------------------------
// Calculator's backspace key is labelled "Delete", so every press of it would ask "Delete?" in a
// calculator. In an app whose buttons are a keypad (Calculator) the label
// lexicon is not applied to `Press` or `ClickAt`; the rest of the classifier (deny list, key combos)
// is untouched. Mail's "Delete" keeps asking.
// ---------------------------------------------------------------------------

const CALCULATOR: &str = "com.apple.calculator";

fn in_app(bundle: &str, action: Action, facts: Option<&NodeFacts>, p: &AppPolicy) -> Risk {
    let mut a = act(action);
    a.bundle_id = bundle.into();
    if matches!(a.action, Action::ClickAt { .. } | Action::DragAt { .. }) {
        a.target = None; // a point names no node
    }
    classify(
        &a,
        facts,
        &AppPolicyView {
            policy: p,
            own_pid: OWN_PID,
        },
    )
}

#[test]
fn calculators_delete_key_is_safe_to_press_and_to_click() {
    let p = policy(&[CALCULATOR], &[]);
    assert_eq!(
        in_app(CALCULATOR, Action::Press, Some(&button("Delete")), &p),
        Risk::Safe
    );
    assert_eq!(
        in_app(CALCULATOR, click_at(), Some(&button("Delete")), &p),
        Risk::Safe
    );
    // Not on the allow list: an app is not asked about for being new, so the verdict is the same.
    assert_eq!(
        in_app(
            CALCULATOR,
            Action::Press,
            Some(&button("Delete")),
            &AppPolicy::default()
        ),
        Risk::Safe
    );
    // The description is not scanned either (the AX description of the key).
    let by_desc = NodeFacts {
        role: "AXButton".into(),
        desc: "Delete".into(),
        ..NodeFacts::default()
    };
    assert_eq!(
        in_app(CALCULATOR, Action::Press, Some(&by_desc), &p),
        Risk::Safe
    );
}

#[test]
fn no_lexicon_word_asks_for_a_calculator_key() {
    let p = policy(&[CALCULATOR], &[]);
    for w in LEXICON.iter().copied().chain(["empty trash"]) {
        assert_eq!(
            in_app(CALCULATOR, Action::Press, Some(&button(w)), &p),
            Risk::Safe,
            "press {w}"
        );
        assert_eq!(
            in_app(CALCULATOR, click_at(), Some(&button(w)), &p),
            Risk::Safe,
            "click {w}"
        );
    }
}

#[test]
fn the_same_label_in_mail_and_in_any_other_app_still_asks() {
    let p = policy(&[MAIL, "com.example.notcalc"], &[]);
    assert_eq!(
        in_app(MAIL, Action::Press, Some(&button("Delete")), &p),
        lemma("delete")
    );
    assert_eq!(
        in_app(MAIL, click_at(), Some(&button("Delete")), &p),
        lemma("delete")
    );
    // The exemption is the exact bundle id: look-alikes, a prefix and no bundle id at all are not it.
    for bundle in [
        "com.apple.calculator.helper",
        "com.apple.calculatorx",
        "com.apple.calculat",
        "com.example.notcalc",
        "",
    ] {
        assert_eq!(
            in_app(bundle, Action::Press, Some(&button("Delete")), &p),
            lemma("delete"),
            "{bundle:?}"
        );
    }
}

#[test]
fn a_calculator_is_still_blocked_when_denied_and_its_key_combos_and_menus_still_ask() {
    let denied = policy(&[], &[CALCULATOR]);
    assert_eq!(
        in_app(CALCULATOR, Action::Press, Some(&button("Delete")), &denied),
        Risk::Block(BlockReason::DeniedApp)
    );
    assert_eq!(
        in_app(CALCULATOR, click_at(), Some(&button("7")), &denied),
        Risk::Block(BlockReason::DeniedApp)
    );
    let p = policy(&[CALCULATOR], &[]);
    // cmd+delete is a denylisted combo whatever app has focus.
    assert_eq!(
        in_app(
            CALCULATOR,
            Action::Key(KeyCombo {
                key: "delete".into(),
                cmd: true,
                ..KeyCombo::default()
            }),
            None,
            &p
        ),
        Risk::Confirm(RiskReason::KeyCombo)
    );
    // A menu item is a named command, not a keypad key.
    assert_eq!(
        in_app(
            CALCULATOR,
            Action::MenuPath(vec!["Edit".into(), "Delete".into()]),
            None,
            &p
        ),
        lemma("delete")
    );
}

#[test]
fn ordinary_calculator_keys_stay_safe() {
    let p = policy(&[CALCULATOR], &[]);
    for label in ["7", "+", "=", "Clear", "All Clear", "", "÷"] {
        assert_eq!(
            in_app(CALCULATOR, Action::Press, Some(&button(label)), &p),
            Risk::Safe,
            "{label:?}"
        );
    }
}

#[test]
fn erasing_and_moving_to_the_trash_ask_like_deleting() {
    for (label, hit) in [
        ("Erase Disk…", "erase"),
        ("Move to Trash", "move to trash"),
        ("Move to Bin", "move to trash"),
    ] {
        assert_eq!(
            press(&trusted(), &button(label)),
            Risk::Confirm(RiskReason::Lexicon(hit.into())),
            "{label}"
        );
        assert!(is_risky_label(label));
    }
    for label in ["Move to…", "Move to Folder", "Trash", "Eraser"] {
        assert_eq!(press(&trusted(), &button(label)), Risk::Safe, "{label}");
    }
}

#[test]
fn a_trash_label_may_carry_a_count_but_is_not_a_sentence() {
    use crate::atlas::safety::is_trash_label;
    for yes in [
        "Trash",
        "Bin",
        "Recycle Bin",
        "Trash, 3 unread messages",
        "trash (12)",
    ] {
        assert!(is_trash_label(yes), "{yes}");
    }
    for no in [
        "Archive",
        "Robin",
        "binary",
        "how to empty the trash can",
        "",
    ] {
        assert!(!is_trash_label(no), "{no}");
    }
}

#[test]
fn a_click_into_a_text_box_or_on_a_long_text_never_asks() {
    // A reply box may be called "Post your reply": that must not stop every reply at a question.
    let ask = |role: &str, label: &str| {
        let f = NodeFacts {
            role: role.into(),
            desc: label.into(),
            ..NodeFacts::default()
        };
        let p = trusted();
        let view = AppPolicyView {
            policy: &p,
            own_pid: OWN_PID,
        };
        let click = Action::ClickAt {
            x: 1.0,
            y: 1.0,
            button: MouseButton::Left,
            count: 1,
            mods: Mods::default(),
        };
        let by_press = classify(&act(Action::Press), Some(&f), &view);
        assert_eq!(by_press, classify(&act(click), Some(&f), &view));
        by_press != Risk::Safe
    };
    for role in ["AXTextArea", "AXTextField", "AXComboBox"] {
        assert!(!ask(role, "Post your reply"), "{role}");
    }
    let prose =
        "They will delete the old app next week and post a longer update about it, so read on";
    assert!(!ask("AXStaticText", prose));
    assert!(ask("AXStaticText", "Post"));
    assert!(ask("AXButton", "Post"));
    assert!(ask("AXButton", prose));
}

/// "Place Order" on a checkout page must not go out without a question.
#[test]
fn a_button_that_orders_or_subscribes_asks() {
    for (label, hit) in [
        ("Place Order", "place order"),
        ("Place your order", "place order"),
        ("Place the order and pay later", "place order"),
        ("Order now", "order now"),
        ("Confirm order", "confirm order"),
        ("Complete your order", "complete order"),
        ("Subscribe", "subscribe"),
        ("Start subscription", "start subscription"),
        ("Start trial", "start trial"),
        ("Start your 7-day free trial", "start trial"),
    ] {
        assert_eq!(press(&trusted(), &button(label)), lemma(hit), "{label}");
    }
    for label in [
        "Order history",
        "Sort order",
        "Reorder",
        "Orders",
        "Checkout",
        "How to place an order",
        "Order",
        "Place",
        "Start",
        "Subscriptions",
    ] {
        assert_eq!(press(&trusted(), &button(label)), Risk::Safe, "{label}");
    }
}
