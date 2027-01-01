// The local resolver. The grammar, matching rules and result mapping are in the contract at the top
// of `resolver.rs`.

use std::time::Instant;

use proptest::prelude::*;

use crate::atlas::action::{Action, KeyCombo, ResolvedAction};
use crate::atlas::model::*;
use crate::atlas::resolver::*;

// --- fixtures --------------------------------------------------------------

#[derive(Clone, Debug)]
struct N {
    role: &'static str,
    title: String,
    actions: Vec<&'static str>,
    x: f64,
    y: f64,
    framed: bool,
}

fn n(role: &'static str, title: &str, actions: &[&'static str], x: f64, y: f64) -> N {
    N {
        role,
        title: title.into(),
        actions: actions.to_vec(),
        x,
        y,
        framed: true,
    }
}
fn btn(title: &str, x: f64, y: f64) -> N {
    n("AXButton", title, &["press"], x, y)
}
fn row(title: &str, y: f64) -> N {
    n("AXRow", title, &["press"], 10.0, y)
}

/// Window root (id 0) and the given nodes as its children with ids 1..=len.
fn snap(nodes: &[N]) -> Snapshot {
    let mut out = vec![Node {
        id: NodeId(0),
        parent: None,
        children: (1..=nodes.len() as u32).map(NodeId).collect(),
        role: "AXWindow".into(),
        subrole: None,
        title: "W".into(),
        desc: String::new(),
        identifier: String::new(),
        value: None,
        actions: vec![],
        selected: false,
        frame: None,
    }];
    for (i, spec) in nodes.iter().enumerate() {
        out.push(Node {
            id: NodeId(i as u32 + 1),
            parent: Some(NodeId(0)),
            children: vec![],
            role: spec.role.into(),
            subrole: None,
            title: spec.title.clone(),
            desc: String::new(),
            identifier: String::new(),
            value: None,
            actions: spec.actions.iter().map(|a| a.to_string()).collect(),
            selected: false,
            frame: spec.framed.then_some(Rect {
                x: spec.x,
                y: spec.y,
                w: 60.0,
                h: 20.0,
            }),
        });
    }
    Snapshot {
        id: SnapshotId(1),
        app: AppRef {
            pid: 321,
            bundle_id: "com.apple.mail".into(),
            name: "Mail".into(),
        },
        taken_ms: 0,
        nodes: out,
        focus: None,
        secure_focus: false,
        default_button: None,
        complete: true,
        cut: false,
        view_cut: false,
        page: None,
    }
}

fn id(i: u32) -> NodeId {
    NodeId(i)
}

/// ids: 1 Get Mail, 2 Reply, 3 Reply All, 4 Send, 5 Send Later, 6 Café, 7 Archive, 8 Search (field),
/// 9 Password (secure), 10 Alice row (y 200), 11 Bob row (y 300), 12 Carol row (y 250),
/// 13 static text "Reply" (not actionable).
fn mail() -> Snapshot {
    snap(&[
        btn("Get Mail", 10.0, 10.0),
        btn("Reply", 100.0, 10.0),
        btn("Reply All", 190.0, 10.0),
        btn("Send", 10.0, 50.0),
        btn("Send Later", 100.0, 50.0),
        btn("Café", 10.0, 90.0),
        btn("Archive", 10.0, 130.0),
        n("AXTextField", "Search", &["confirm"], 300.0, 10.0),
        n("AXSecureTextField", "Password", &["confirm"], 300.0, 50.0),
        row("Alice — Lunch tomorrow?", 200.0),
        row("Bob — Invoice", 300.0),
        row("Carol — Hello", 250.0),
        n("AXStaticText", "Reply", &[], 100.0, 400.0),
    ])
}

fn local(s: &Snapshot, action: Action, target: Option<u32>) -> Resolution {
    Resolution::Local(ResolvedAction {
        action,
        target: target.map(NodeId),
        pid: s.app.pid,
        bundle_id: s.app.bundle_id.clone(),
    })
}

fn say(t: &str, s: &Snapshot) -> Resolution {
    resolve_utterance(t, s)
}

// --- parsing: the utterance table -----------------------------------------

fn tg(label: &str) -> Target {
    Target {
        label: label.into(),
        role: None,
        ordinal: None,
    }
}
fn tgr(label: &str, role: RoleClass) -> Target {
    Target {
        label: label.into(),
        role: Some(role),
        ordinal: None,
    }
}
fn tgo(label: &str, role: Option<RoleClass>, ordinal: Ordinal) -> Target {
    Target {
        label: label.into(),
        role,
        ordinal: Some(ordinal),
    }
}
fn typed(text: &str, into: Option<Target>) -> Intent {
    Intent::Type {
        text: text.into(),
        into,
    }
}
fn scroll(dir: Dir, pages: u8) -> Intent {
    Intent::Scroll { dir, pages }
}
fn menu(path: &[&str]) -> Intent {
    Intent::Menu {
        path: path.iter().map(|s| s.to_string()).collect(),
    }
}
fn open_app(name: &str) -> Intent {
    Intent::OpenApp { name: name.into() }
}
fn ctl(c: Control) -> Intent {
    Intent::Control(c)
}

fn table() -> Vec<(&'static str, Option<Intent>)> {
    use Control::*;
    use Ordinal::*;
    use RoleClass::*;
    vec![
        // click and its synonyms
        ("click send", Some(Intent::Click(tg("send")))),
        ("Click Send.", Some(Intent::Click(tg("send")))),
        ("press reply", Some(Intent::Click(tg("reply")))),
        ("tap reply", Some(Intent::Click(tg("reply")))),
        ("choose reply", Some(Intent::Click(tg("reply")))),
        ("click on send", Some(Intent::Click(tg("send")))),
        ("click reply all", Some(Intent::Click(tg("reply all")))),
        ("click Café", Some(Intent::Click(tg("café")))),
        // fillers and ASR punctuation
        (
            "please click the send button",
            Some(Intent::Click(tgr("send", Button))),
        ),
        ("um, click, uh, reply", Some(Intent::Click(tg("reply")))),
        (
            "could you press the reply button please",
            Some(Intent::Click(tgr("reply", Button))),
        ),
        ("Can you click send?", Some(Intent::Click(tg("send")))),
        ("hey, just click send!", Some(Intent::Click(tg("send")))),
        // role nouns and ordinals
        (
            "click the second reply button",
            Some(Intent::Click(tgo("reply", Some(Button), Nth(2)))),
        ),
        (
            "click the first link",
            Some(Intent::Click(tgo("", Some(Link), Nth(1)))),
        ),
        (
            "click the last result",
            Some(Intent::Click(tgo("", Some(Row), Last))),
        ),
        (
            "open the second email",
            Some(Intent::Click(tgo("", Some(Row), Nth(2)))),
        ),
        (
            "open the 3rd message",
            Some(Intent::Click(tgo("", Some(Row), Nth(3)))),
        ),
        (
            "click the search field",
            Some(Intent::Click(tgr("search", TextInput))),
        ),
        (
            "select the settings tab",
            Some(Intent::Click(tgr("settings", Tab))),
        ),
        ("pick the checkbox", Some(Intent::Click(tgr("", Checkbox)))),
        ("click the button", Some(Intent::Click(tgr("", Button)))),
        // right click
        ("right click reply", Some(Intent::RightClick(tg("reply")))),
        (
            "right-click the second email",
            Some(Intent::RightClick(tgo("", Some(Row), Nth(2)))),
        ),
        // typing
        (
            "type hello in search",
            Some(typed("hello", Some(tg("search")))),
        ),
        ("type hello world", Some(typed("hello world", None))),
        ("Type Hello, world.", Some(typed("Hello, world", None))),
        ("type um hello", Some(typed("um hello", None))),
        ("type please go away", Some(typed("please go away", None))),
        (
            "type hello in the search field",
            Some(typed("hello", Some(tgr("search", TextInput)))),
        ),
        (
            "type meet me in the park",
            Some(typed("meet me", Some(tg("park")))),
        ),
        // scrolling
        ("scroll down", Some(scroll(Dir::Down, 1))),
        ("Scroll Down.", Some(scroll(Dir::Down, 1))),
        ("scroll down a lot", Some(scroll(Dir::Down, 5))),
        ("scroll up a little", Some(scroll(Dir::Up, 1))),
        ("scroll down a bit", Some(scroll(Dir::Down, 1))),
        ("scroll down 3 pages", Some(scroll(Dir::Down, 3))),
        ("scroll down three", Some(scroll(Dir::Down, 3))),
        ("scroll down 50", Some(scroll(Dir::Down, 20))),
        ("scroll left", Some(scroll(Dir::Left, 1))),
        // menus
        (
            "choose New Window from the File menu",
            Some(menu(&["File", "New Window"])),
        ),
        (
            "select save as from the file menu",
            Some(menu(&["file", "save as"])),
        ),
        // apps
        ("open safari", Some(open_app("safari"))),
        ("Open Safari.", Some(open_app("Safari"))),
        (
            "launch Visual Studio Code",
            Some(open_app("Visual Studio Code")),
        ),
        ("switch to Safari", Some(open_app("Safari"))),
        ("Switch to the Calculator.", Some(open_app("Calculator"))),
        // "up" belongs to the verb: "Can you open up Chrome" must not open an app called "up Chrome".
        ("Can you open up Chrome", Some(open_app("Chrome"))),
        ("Can you open up Chrome?", Some(open_app("Chrome"))),
        ("open the Chrome app for me", Some(open_app("Chrome"))),
        (
            "could you launch Safari for me please",
            Some(open_app("Safari")),
        ),
        ("open up the Notes application", Some(open_app("Notes"))),
        // A spoken address is a URL: "Open YouTube dot com" must not open an app called "YouTube dot com".
        (
            "Open YouTube dot com",
            Some(Intent::OpenUrl {
                url: "https://youtube.com".into(),
            }),
        ),
        (
            "open youtube.com",
            Some(Intent::OpenUrl {
                url: "https://youtube.com".into(),
            }),
        ),
        (
            "go to google dot com please",
            Some(Intent::OpenUrl {
                url: "https://google.com".into(),
            }),
        ),
        (
            "can you open up www.apple.com",
            Some(Intent::OpenUrl {
                url: "https://www.apple.com".into(),
            }),
        ),
        (
            "open https://example.com/a?b=1",
            Some(Intent::OpenUrl {
                url: "https://example.com/a?b=1".into(),
            }),
        ),
        (
            "open bbc dot co dot uk",
            Some(Intent::OpenUrl {
                url: "https://bbc.co.uk".into(),
            }),
        ),
        // local control intents
        ("stop", Some(ctl(Stop))),
        ("Stop.", Some(ctl(Stop))),
        ("please stop", Some(ctl(Stop))),
        ("stop it", Some(ctl(Stop))),
        ("cancel", Some(ctl(Stop))),
        ("never mind", Some(ctl(Stop))),
        ("nevermind", Some(ctl(Stop))),
        ("wait", Some(ctl(Wait))),
        ("Wait.", Some(ctl(Wait))),
        ("hold on", Some(ctl(Wait))),
        ("yes", Some(ctl(Yes))),
        ("Yes, please.", Some(ctl(Yes))),
        ("yeah", Some(ctl(Yes))),
        ("go ahead", Some(ctl(Yes))),
        ("do it", Some(ctl(Yes))),
        ("no", Some(ctl(No))),
        ("nope", Some(ctl(No))),
        ("No, thanks.", Some(ctl(No))),
        // the grammar does not cover these: the planner does
        ("", None),
        ("   ", None),
        ("...", None),
        ("click", None),
        ("click the", None),
        ("open", None),
        ("scroll", None),
        ("type", None),
        ("what is the weather like today", None),
        ("double click reply", None),
        ("click send and then click reply", None),
        ("click send AND THEN reply", None),
        (
            "type one two three four five six seven eight nine ten eleven twelve",
            None,
        ),
        (
            "click the reply button in the top left corner of the window now please",
            None,
        ),
    ]
}

#[test]
fn the_utterance_table_parses_as_documented() {
    let rows = table();
    assert!(
        rows.len() >= 40,
        "the plan asks for at least 40 utterances, this has {}",
        rows.len()
    );
    for (utterance, want) in rows {
        assert_eq!(parse_utterance(utterance), want, "{utterance:?}");
    }
}

#[test]
fn twelve_words_still_parse_and_thirteen_go_to_the_planner() {
    let twelve = "type one two three four five six seven eight nine ten eleven";
    assert_eq!(twelve.split(' ').count(), 12);
    assert_eq!(
        parse_utterance(twelve),
        Some(typed(
            "one two three four five six seven eight nine ten eleven",
            None
        ))
    );
    assert_eq!(parse_utterance(&format!("{twelve} twelve")), None);
}

#[test]
fn and_then_always_goes_to_the_planner() {
    for u in [
        "click send and then reply",
        "stop and then wait",
        "Scroll down, and then click reply",
        "yes and then no",
    ] {
        assert_eq!(parse_utterance(u), None, "{u:?}");
    }
}

// --- how people really ask -----------------------------------------------------------------------
// "So could you open terminal?" is a command, not a question for the planner. Spoken lead words
// ("so", "okay", "now", "and", "well", "alright", "ok") and polite lead-ins ("can we", "could we",
// "would you mind", "is it possible to") are padding like "please" and "can you"; a trailing "?" is
// ignored for commands.

#[test]
fn conversational_lead_ins_resolve_like_the_bare_command() {
    for (utterance, want) in [
        ("So could you open terminal?", open_app("terminal")),
        ("okay can we open safari", open_app("safari")),
        ("now open notes", open_app("notes")),
        (
            "Alright, could we launch Calculator?",
            open_app("Calculator"),
        ),
        ("is it possible to open mail?", open_app("mail")),
        (
            "Well, would you mind open Calculator",
            open_app("Calculator"),
        ),
        ("would you mind open calculator?", open_app("calculator")),
        ("ok so can you open the Notes app", open_app("Notes")),
        ("and open Safari", open_app("Safari")),
        ("so, could you click send?", Intent::Click(tg("send"))),
        ("okay now scroll down", scroll(Dir::Down, 1)),
        ("is it possible to scroll down?", scroll(Dir::Down, 1)),
        ("could we stop", ctl(Control::Stop)),
    ] {
        assert_eq!(
            parse_utterance(utterance),
            Some(want),
            "{utterance:?} should be understood locally"
        );
    }
}

#[test]
fn the_spoken_name_and_the_lead_in_combine() {
    for u in [
        "Atlas, so could you open terminal?",
        "hey atlas okay can we open terminal",
        "OK Atlas, is it possible to open terminal?",
    ] {
        assert_eq!(parse_utterance(u), Some(open_app("terminal")), "{u:?}");
    }
}

#[test]
fn a_trailing_question_mark_does_not_change_a_command() {
    for (with, without) in [
        ("could you open Safari?", "could you open Safari"),
        ("can we scroll down?", "can we scroll down"),
        ("so could you click reply?", "so could you click reply"),
    ] {
        assert_eq!(parse_utterance(with), parse_utterance(without), "{with:?}");
        assert!(parse_utterance(with).is_some(), "{with:?}");
    }
}

#[test]
fn lead_words_alone_or_with_no_command_still_go_to_the_planner() {
    for u in [
        "so",
        "okay",
        "ok so",
        "now",
        "and",
        "well alright",
        "so could you",
        "can we",
        "is it possible to",
        "would you mind",
        "is it possible to open",
        "so what is the weather like today",
        "okay what is on my screen",
        "and then open safari",
        "so click send and then click reply",
    ] {
        assert_eq!(parse_utterance(u), None, "{u:?}");
    }
}

#[test]
fn what_joins_a_command_to_the_one_before_it_is_skipped() {
    for (said, plain) in [
        ("then open Calculator", "open Calculator"),
        ("Then, open Calculator.", "open Calculator."),
        ("then I want you to open Calculator", "open Calculator"),
        ("now I want you to click Reply", "click Reply"),
        ("I'd like you to scroll down", "scroll down"),
        ("I would like you to go back", "go back"),
        ("Atlas, then could you click Reply", "click Reply"),
    ] {
        assert!(parse_utterance(plain).is_some(), "{plain}");
        assert_eq!(parse_utterance(said), parse_utterance(plain), "{said}");
    }
    for said in [
        // Nothing is typed, approved or stopped by it.
        "then type hi",
        "I want you to type hi",
        "then yes",
        "then do it",
        "then stop",
        "I want you to stop",
        "then no",
        "then wait",
        "then",
        "I want you to",
        "I want to open Calculator",
        "I want Calculator",
        "then what is on my screen",
    ] {
        assert_eq!(parse_utterance(said), None, "{said}");
    }
    // Words that are to be typed stay as they were said.
    let text = "then I want you to open Calculator";
    assert_eq!(
        parse_utterance(&format!("type {text}")),
        Some(typed(text, None))
    );
}

#[test]
fn lead_words_do_not_eat_words_of_typed_text() {
    // Guard: `type` keeps its text as said, whatever the fillers are.
    assert_eq!(
        parse_utterance("type so and so"),
        Some(typed("so and so", None))
    );
    assert_eq!(
        parse_utterance("so type okay now well"),
        Some(typed("okay now well", None))
    );
}

#[test]
fn typed_text_keeps_its_fillers_and_case() {
    assert_eq!(
        parse_utterance("type Um, Hello THERE!"),
        Some(typed("Um, Hello THERE", None))
    );
}

// --- matching --------------------------------------------------------------

#[test]
fn an_exact_unique_label_wins_over_longer_labels_that_contain_it() {
    let s = mail();
    assert_eq!(
        say("click send", &s),
        local(&s, Action::Press, Some(4)),
        "Send beats Send Later"
    );
    assert_eq!(
        say("click reply", &s),
        local(&s, Action::Press, Some(2)),
        "Reply beats Reply All and a static text"
    );
    assert_eq!(
        say("click reply all", &s),
        local(&s, Action::Press, Some(3))
    );
}

#[test]
fn a_local_result_carries_the_snapshots_process_and_bundle() {
    let s = mail();
    match say("press send", &s) {
        Resolution::Local(ra) => {
            assert_eq!(ra.pid, 321);
            assert_eq!(ra.bundle_id, "com.apple.mail");
            assert_eq!(ra.target, Some(id(4)));
            assert_eq!(ra.action, Action::Press);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn case_and_diacritics_do_not_matter() {
    let s = mail();
    for u in [
        "click cafe",
        "CLICK CAFE",
        "click café",
        "click CAFÉ",
        "click Cafe\u{301}",
    ] {
        assert_eq!(say(u, &s), local(&s, Action::Press, Some(6)), "{u:?}");
    }
    let plain = snap(&[btn("Cafe", 0.0, 0.0)]);
    assert_eq!(
        say("click café", &plain),
        local(&plain, Action::Press, Some(1))
    );
}

#[test]
fn a_one_edit_typo_matches_words_of_five_or_more_chars_only() {
    let s = snap(&[
        btn("Archive", 0.0, 0.0),
        btn("Send", 0.0, 40.0),
        btn("Reply", 0.0, 80.0),
    ]);
    assert_eq!(
        say("click archve", &s),
        local(&s, Action::Press, Some(1)),
        "deletion, 6 chars"
    );
    assert_eq!(
        say("click archivee", &s),
        local(&s, Action::Press, Some(1)),
        "insertion"
    );
    assert_eq!(
        say("click archave", &s),
        local(&s, Action::Press, Some(1)),
        "substitution"
    );
    assert_eq!(
        say("click repla", &s),
        local(&s, Action::Press, Some(3)),
        "exactly 5 chars"
    );
    assert_eq!(say("click arcxxve", &s), Resolution::NoMatch, "two edits");
    assert_eq!(
        say("click sen", &s),
        Resolution::NoMatch,
        "3 chars: no typo tolerance"
    );
    assert_eq!(say("click snd", &s), Resolution::NoMatch);
    assert_eq!(
        say("click rply", &s),
        Resolution::NoMatch,
        "4 chars: no typo tolerance"
    );
}

#[test]
fn a_best_score_under_the_threshold_is_no_match() {
    let s = mail();
    assert_eq!(say("click zebra", &s), Resolution::NoMatch);
    assert_eq!(say("click quantum entanglement", &s), Resolution::NoMatch);
    assert_eq!(say("click send", &snap(&[])), Resolution::NoMatch);
    // "mail" against "Get Mail" is a partial label: whether it matches is not pinned, but it must
    // never pick the unrelated Send button.
    let two = snap(&[btn("Get Mail", 0.0, 0.0), btn("Send", 0.0, 40.0)]);
    assert_ne!(say("click mail", &two), local(&two, Action::Press, Some(2)));
}

#[test]
fn identical_labels_are_ambiguous_and_listed_in_visual_order() {
    // The lower Reply comes first in the node list; visual order is y, then x.
    let s = snap(&[
        btn("Reply", 0.0, 300.0),
        btn("Reply", 0.0, 10.0),
        btn("Send", 0.0, 50.0),
    ]);
    assert_eq!(
        say("click reply", &s),
        Resolution::Ambiguous(vec![id(2), id(1)])
    );
}

#[test]
fn near_equal_scores_are_ambiguous_but_a_clear_winner_is_not() {
    let s = snap(&[
        btn("Archive", 0.0, 0.0),
        btn("Archivo", 0.0, 40.0),
        btn("Send", 0.0, 80.0),
    ]);
    assert_eq!(
        say("click archiva", &s),
        Resolution::Ambiguous(vec![id(1), id(2)]),
        "both are one edit away"
    );
    // Only the candidates within the margin are listed.
    let s = snap(&[
        btn("Archive", 0.0, 0.0),
        btn("Archivo", 0.0, 40.0),
        btn("Archive later today", 0.0, 80.0),
    ]);
    match say("click archiva", &s) {
        Resolution::Ambiguous(ids) => {
            assert!(ids.contains(&id(1)) && ids.contains(&id(2)));
            assert!(
                !ids.contains(&id(3)),
                "a much weaker partial match is not a contender: {ids:?}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn role_nouns_act_as_priors_between_same_label_nodes() {
    let s = snap(&[
        n("AXLink", "Settings", &["press"], 0.0, 100.0),
        btn("Settings", 0.0, 10.0),
    ]);
    assert_eq!(
        say("click settings", &s),
        Resolution::Ambiguous(vec![id(2), id(1)]),
        "no noun: a tie"
    );
    assert_eq!(
        say("click the settings button", &s),
        local(&s, Action::Press, Some(2))
    );
    assert_eq!(
        say("click the settings link", &s),
        local(&s, Action::Press, Some(1))
    );

    let s = snap(&[
        btn("Search", 0.0, 10.0),
        n("AXTextField", "Search", &["confirm"], 100.0, 10.0),
    ]);
    assert_eq!(
        say("click the search field", &s),
        local(&s, Action::Press, Some(2)),
        "clicking a field focuses it"
    );
    assert_eq!(
        say("click the search button", &s),
        local(&s, Action::Press, Some(1))
    );
}

#[test]
fn a_bare_role_noun_picks_a_lone_candidate_and_is_ambiguous_otherwise() {
    let one = snap(&[
        btn("Send", 0.0, 0.0),
        n("AXStaticText", "Hi", &[], 0.0, 40.0),
    ]);
    assert_eq!(
        say("click the button", &one),
        local(&one, Action::Press, Some(1))
    );
    let two = snap(&[btn("Send", 0.0, 50.0), btn("Reply", 0.0, 0.0)]);
    assert_eq!(
        say("click the button", &two),
        Resolution::Ambiguous(vec![id(2), id(1)])
    );
}

#[test]
fn ordinals_follow_visual_order_y_then_x() {
    let s = mail(); // rows: Alice y200 (10), Bob y300 (11), Carol y250 (12)
    assert_eq!(
        say("open the first email", &s),
        local(&s, Action::Press, Some(10))
    );
    assert_eq!(
        say("open the second email", &s),
        local(&s, Action::Press, Some(12))
    );
    assert_eq!(
        say("open the third email", &s),
        local(&s, Action::Press, Some(11))
    );
    assert_eq!(
        say("click the last result", &s),
        local(&s, Action::Press, Some(11))
    );
    assert_eq!(
        say("open the 2nd message", &s),
        local(&s, Action::Press, Some(12))
    );
    assert_eq!(
        say("open the fourth email", &s),
        Resolution::NoMatch,
        "out of range"
    );

    // Same y: x decides. Node 1 is the right-hand one.
    let s = snap(&[
        btn("A", 200.0, 5.0),
        btn("B", 100.0, 5.0),
        btn("C", 300.0, 5.0),
    ]);
    assert_eq!(
        say("click the first button", &s),
        local(&s, Action::Press, Some(2))
    );
    assert_eq!(
        say("click the second button", &s),
        local(&s, Action::Press, Some(1))
    );
    assert_eq!(
        say("click the last button", &s),
        local(&s, Action::Press, Some(3))
    );
}

#[test]
fn nodes_without_a_frame_sort_after_framed_ones() {
    let mut unframed = btn("A", 0.0, 0.0);
    unframed.framed = false;
    let s = snap(&[unframed, btn("B", 500.0, 500.0)]);
    assert_eq!(
        say("click the first button", &s),
        local(&s, Action::Press, Some(2))
    );
    assert_eq!(
        say("click the second button", &s),
        local(&s, Action::Press, Some(1))
    );
}

#[test]
fn an_ordinal_with_a_label_resolves_what_would_be_ambiguous() {
    let s = snap(&[
        btn("Reply", 0.0, 300.0),
        btn("Reply", 0.0, 10.0),
        btn("Send", 0.0, 50.0),
    ]);
    assert_eq!(
        say("click the first reply button", &s),
        local(&s, Action::Press, Some(2))
    );
    assert_eq!(
        say("click the second reply", &s),
        local(&s, Action::Press, Some(1))
    );
    assert_eq!(
        say("click the last reply", &s),
        local(&s, Action::Press, Some(1))
    );
    assert_eq!(say("click the third reply", &s), Resolution::NoMatch);
}

#[test]
fn only_nodes_actionable_for_the_verb_can_match() {
    let static_only = snap(&[n("AXStaticText", "Reply", &[], 0.0, 0.0)]);
    assert_eq!(say("click reply", &static_only), Resolution::NoMatch);
    let confirm_only = snap(&[n("AXButton", "Reply", &["confirm"], 0.0, 0.0)]);
    assert_eq!(
        say("click reply", &confirm_only),
        Resolution::NoMatch,
        "no `press` and not an editor"
    );

    let s = snap(&[
        btn("Reply", 0.0, 0.0),
        n("AXButton", "Inbox", &["press", "menu"], 0.0, 40.0),
    ]);
    assert_eq!(
        say("right click inbox", &s),
        local(&s, Action::ShowMenu, Some(2))
    );
    assert_eq!(
        say("right click reply", &s),
        Resolution::NoMatch,
        "Reply has no `menu` action"
    );
}

#[test]
fn typing_goes_to_an_editor_never_to_a_secure_field() {
    let s = snap(&[
        btn("Search", 0.0, 0.0),
        n("AXTextField", "Search", &["confirm"], 100.0, 0.0),
        n("AXSecureTextField", "Password", &["confirm"], 100.0, 40.0),
    ]);
    assert_eq!(
        say("type hello in search", &s),
        local(&s, Action::TypeText("hello".into()), Some(2)),
        "the field, not the button"
    );
    assert_eq!(
        say("type hello in the search field", &s),
        local(&s, Action::TypeText("hello".into()), Some(2))
    );
    assert_eq!(
        say("type hunter2 in password", &s),
        Resolution::NoMatch,
        "a secure field is never a typing target"
    );
    assert_eq!(
        say("type hello", &s),
        local(&s, Action::TypeText("hello".into()), None),
        "into whatever has the focus"
    );
    assert_eq!(say("type hello in nowhere", &s), Resolution::NoMatch);
}

// --- the other intents -----------------------------------------------------

#[test]
fn scroll_menu_and_open_app_resolve_without_a_target() {
    let s = mail();
    assert_eq!(
        say("scroll down a lot", &s),
        local(&s, Action::Scroll { dy: 5 }, None)
    );
    assert_eq!(
        say("scroll down", &s),
        local(&s, Action::Scroll { dy: 1 }, None)
    );
    assert_eq!(
        say("scroll up 2 pages", &s),
        local(&s, Action::Scroll { dy: -2 }, None)
    );
    assert_eq!(
        say("scroll left", &s),
        Resolution::NeedsPlanner,
        "no horizontal scroll action yet"
    );
    assert_eq!(
        say("choose New Window from the File menu", &s),
        local(
            &s,
            Action::MenuPath(vec!["File".into(), "New Window".into()]),
            None
        )
    );
    match say("Open Safari.", &s) {
        Resolution::Local(ra) => {
            assert_eq!(ra.action, Action::OpenApp("Safari".into()));
            assert_eq!(ra.target, None);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn control_intents_and_unparsed_text_are_routed_not_matched() {
    let s = mail();
    assert_eq!(say("stop", &s), Resolution::Control(Control::Stop));
    assert_eq!(say("yes please", &s), Resolution::Control(Control::Yes));
    assert_eq!(say("go ahead", &s), Resolution::Control(Control::Yes));
    assert_eq!(say("no", &s), Resolution::Control(Control::No));
    assert_eq!(say("wait", &s), Resolution::Control(Control::Wait));
    assert_eq!(
        say("what is the weather like today", &s),
        Resolution::NeedsPlanner
    );
    assert_eq!(
        say("click send and then click reply", &s),
        Resolution::NeedsPlanner
    );
    assert_eq!(say("", &s), Resolution::NeedsPlanner);
    assert_eq!(
        resolve(&Intent::Control(Control::No), &s),
        Resolution::Control(Control::No)
    );
}

// --- property tests --------------------------------------------------------

const ROLES: [&str; 9] = [
    "AXButton",
    "AXLink",
    "AXRow",
    "AXTextField",
    "AXTextArea",
    "AXSecureTextField",
    "AXStaticText",
    "AXGroup",
    "AXCheckBox",
];
const ACTIONS: [&str; 4] = ["press", "menu", "confirm", "increment"];
const POOL: [&str; 8] = [
    "reply",
    "send",
    "archive",
    "search",
    "settings",
    "inbox",
    "compose",
    "reply all",
];

#[derive(Clone, Copy, Debug)]
enum Verb {
    Click,
    RightClick,
    Type,
}

fn is_editor(role: &str) -> bool {
    matches!(
        role,
        "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox" | "AXSecureTextField"
    )
}

/// What a node must be for the verb: the oracle of the "never returns a non-actionable node" property.
fn fits(verb: Verb, node: &Node) -> bool {
    match verb {
        Verb::Click => node.actions.iter().any(|a| a == "press") || is_editor(&node.role),
        Verb::RightClick => node.actions.iter().any(|a| a == "menu"),
        Verb::Type => {
            is_editor(&node.role)
                && node.role != "AXSecureTextField"
                && node.subrole.as_deref() != Some("AXSecureTextField")
        }
    }
}

fn random_nodes() -> impl Strategy<Value = Vec<N>> {
    prop::collection::vec(
        (
            prop::sample::select(ROLES.to_vec()),
            prop::sample::select(POOL.to_vec()),
            prop::collection::vec(prop::sample::select(ACTIONS.to_vec()), 0..3),
            0.0f64..500.0,
            0.0f64..500.0,
            any::<bool>(),
        )
            .prop_map(|(role, title, actions, x, y, framed)| N {
                role,
                title: title.to_string(),
                actions,
                x,
                y,
                framed,
            }),
        0..30,
    )
}

fn utterance() -> impl Strategy<Value = (Verb, String)> {
    (
        0u8..3,
        prop::sample::select(POOL.to_vec()),
        prop::option::of(prop::sample::select(vec![
            "first", "second", "third", "last",
        ])),
        prop::option::of(prop::sample::select(vec![
            "button", "link", "field", "email",
        ])),
    )
        .prop_map(|(v, label, ord, noun)| {
            let mid = [ord, Some(label), noun]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            match v {
                0 => (Verb::Click, format!("click the {mid}")),
                1 => (Verb::RightClick, format!("right click the {mid}")),
                _ => (Verb::Type, format!("type hello in {label}")),
            }
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Whatever the tree and the words, a resolved or ambiguous node is always one the verb can act on.
    #[test]
    fn never_returns_a_node_that_is_non_actionable_for_the_verb(nodes in random_nodes(), (verb, u) in utterance()) {
        let s = snap(&nodes);
        match resolve_utterance(&u, &s) {
            Resolution::Local(ra) => {
                if let Some(t) = ra.target {
                    prop_assert!(fits(verb, &s.nodes[t.0 as usize]), "{u:?} resolved to {:?}", s.nodes[t.0 as usize]);
                    prop_assert!(t.0 >= 1, "the window root is never a target");
                }
            }
            Resolution::Ambiguous(ids) => {
                prop_assert!(ids.len() >= 2);
                for t in ids {
                    prop_assert!(fits(verb, &s.nodes[t.0 as usize]), "{u:?} listed {:?}", s.nodes[t.0 as usize]);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn resolving_is_deterministic(nodes in random_nodes(), (_, u) in utterance()) {
        let s = snap(&nodes);
        prop_assert_eq!(resolve_utterance(&u, &s), resolve_utterance(&u, &s));
    }

    /// Adding a node whose label shares nothing with a unique exact match never changes the result.
    #[test]
    fn an_unrelated_added_node_never_changes_a_unique_exact_match(
        others in prop::collection::vec(
            (prop::sample::select(vec!["gamma", "delta", "kilo", "hotel", "india", "lima", "bravo", "echo", "golf"]), 0.0f64..400.0, 0.0f64..400.0),
            0..12,
        ),
        target_at in 0usize..12,
        extra in (
            prop::sample::select(vec!["november", "oscar", "papa", "quebec", "romeo", "sierra", "tango", "uniform", "victor"]),
            prop::sample::select(ROLES.to_vec()),
            prop::collection::vec(prop::sample::select(ACTIONS.to_vec()), 0..3),
            0.0f64..400.0, 0.0f64..400.0, any::<bool>(),
        ),
    ) {
        let mut nodes: Vec<N> = others.iter().map(|(w, x, y)| btn(w, *x, *y)).collect();
        let at = target_at.min(nodes.len());
        nodes.insert(at, btn("alpha beach", 50.0, 50.0));
        let before = resolve_utterance("click alpha beach", &snap(&nodes));
        let want = Resolution::Local(ResolvedAction {
            action: Action::Press,
            target: Some(NodeId(at as u32 + 1)),
            pid: 321,
            bundle_id: "com.apple.mail".into(),
        });
        prop_assert_eq!(&before, &want);

        let (word, role, actions, x, y, framed) = extra;
        nodes.push(N { role, title: format!("{word} {word}"), actions, x, y, framed });
        prop_assert_eq!(resolve_utterance("click alpha beach", &snap(&nodes)), want);
    }

    /// Fillers around a parsed command do not change its meaning.
    #[test]
    fn fillers_do_not_change_a_command(idx in 0usize..70, lead in prop::sample::select(vec!["please ", "um, ", "hey just ", ""]), trail in prop::sample::select(vec![" please", ".", "!", ""])) {
        let rows: Vec<(&str, Option<Intent>)> = table()
            .into_iter()
            .filter(|(_, i)| matches!(i, Some(Intent::Click(_) | Intent::RightClick(_) | Intent::Scroll { .. } | Intent::Menu { .. } | Intent::Control(_))))
            .collect();
        let (u, want) = &rows[idx % rows.len()];
        let said = format!("{lead}{}{trail}", u.trim_end_matches(['.', '!', '?']));
        prop_assert_eq!(&parse_utterance(&said), want, "{:?}", said);
    }

    #[test]
    fn arbitrary_text_never_panics(t in "\\PC{0,200}") {
        let s = mail();
        let first = parse_utterance(&t);
        prop_assert_eq!(&first, &parse_utterance(&t));
        let _ = resolve_utterance(&t, &s);
    }
}

// --- identifiers are exact ---------------------------------------------------
//
// A one-edit typo is forgiven in a word only when neither word contains a digit: an invoice,
// order or version number that differs by one digit is a different thing, not a speech error.

#[test]
fn a_one_digit_difference_is_never_a_typo() {
    let s = snap(&[btn("Invoice 10028", 0.0, 0.0), btn("Reply", 0.0, 40.0)]);
    assert_eq!(
        say("click invoice 10023", &s),
        Resolution::NoMatch,
        "10023 vs 10028"
    );
    assert_eq!(
        say("click invoice 10028", &s),
        local(&s, Action::Press, Some(1)),
        "the exact number still matches"
    );
    assert_eq!(
        say("click invoice 100288", &s),
        Resolution::NoMatch,
        "an inserted digit"
    );
    assert_eq!(
        say("click invoice 1002", &s),
        Resolution::NoMatch,
        "a dropped digit"
    );
}

#[test]
fn a_digit_on_either_side_switches_typo_tolerance_off_for_that_word() {
    let s = snap(&[btn("ABC12345", 0.0, 0.0)]);
    assert_eq!(
        say("click abc12346", &s),
        Resolution::NoMatch,
        "both words have digits"
    );
    assert_eq!(say("click abc1234", &s), Resolution::NoMatch);
    let s = snap(&[btn("Invoice", 0.0, 0.0)]);
    assert_eq!(
        say("click invoic3", &s),
        Resolution::NoMatch,
        "digit only in the query word"
    );
    let s = snap(&[btn("Invoice1", 0.0, 0.0)]);
    assert_eq!(
        say("click invoice", &s),
        Resolution::NoMatch,
        "digit only in the label word"
    );
}

#[test]
fn a_typo_in_a_word_without_digits_is_still_forgiven_next_to_a_number() {
    let s = snap(&[btn("Invoice 10028", 0.0, 0.0)]);
    assert_eq!(
        say("click invoce 10028", &s),
        local(&s, Action::Press, Some(1))
    );
    assert_eq!(
        say("click invoice 10028", &s),
        local(&s, Action::Press, Some(1))
    );
    let s = snap(&[btn("Archive", 0.0, 0.0)]);
    assert_eq!(
        say("click archve", &s),
        local(&s, Action::Press, Some(1)),
        "letters only: unchanged"
    );
}

#[test]
fn near_identical_numbers_never_become_ambiguous_or_wrong() {
    let s = snap(&[
        btn("Invoice 10028", 0.0, 0.0),
        btn("Invoice 10024", 0.0, 40.0),
    ]);
    assert_eq!(
        say("click invoice 10023", &s),
        Resolution::NoMatch,
        "neither is the one asked for"
    );
    assert_eq!(
        say("click invoice 10024", &s),
        local(&s, Action::Press, Some(2))
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_different_number_never_matches(a in "[0-9]{5}", b in "[0-9]{5}") {
        prop_assume!(a != b);
        let s = snap(&[btn(&format!("Invoice {b}"), 0.0, 0.0)]);
        prop_assert_eq!(say(&format!("click invoice {a}"), &s), Resolution::NoMatch);
        prop_assert_eq!(say(&format!("click invoice {b}"), &s), local(&s, Action::Press, Some(1)));
    }
}

// --- spoken numbers and operators vs. digits and symbols -------------------------------------

/// Calculator as the hardware test saw it (`hw_ax_calculator_labels`): title empty,
/// desc "7" for digits and a word for operators.
fn calculator() -> Snapshot {
    const KEYS: [&str; 20] = [
        "Delete",
        "All Clear",
        "Percent",
        "Divide",
        "7",
        "8",
        "9",
        "Multiply",
        "4",
        "5",
        "6",
        "Subtract",
        "1",
        "2",
        "3",
        "Add",
        "Change Sign",
        "0",
        "Point",
        "Equals",
    ];
    let nodes: Vec<N> = KEYS
        .iter()
        .enumerate()
        .map(|(i, _)| btn("", (i % 4) as f64 * 70.0, (i / 4) as f64 * 40.0))
        .collect();
    let mut s = snap(&nodes);
    for (i, key) in KEYS.iter().enumerate() {
        s.nodes[i + 1].desc = (*key).into();
    }
    s
}

fn calculator_key(s: &Snapshot, desc: &str) -> u32 {
    s.nodes.iter().find(|n| n.desc == desc).unwrap().id.0
}

#[test]
fn digits_and_number_words_press_the_same_calculator_key() {
    let s = calculator();
    let words = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    ];
    for (d, word) in words.iter().enumerate() {
        let want = local(&s, Action::Press, Some(calculator_key(&s, &d.to_string())));
        assert_eq!(say(&format!("Click {d}"), &s), want, "digit {d}");
        assert_eq!(say(&format!("click {word}"), &s), want, "word {word}");
        assert_eq!(
            say(&format!("Press the {}.", word.to_uppercase()), &s),
            want,
            "word {word}, shouted"
        );
    }
}

#[test]
fn a_seven_matches_whether_the_label_is_a_digit_or_a_word_in_title_or_desc() {
    for label in ["7", "seven", "Seven"] {
        let s = snap(&[btn(label, 0.0, 0.0), btn("8", 70.0, 0.0)]);
        for u in ["Click 7", "click seven", "click 7.", "Click Seven!"] {
            assert_eq!(
                say(u, &s),
                local(&s, Action::Press, Some(1)),
                "{u:?} vs title {label:?}"
            );
        }
        let mut d = snap(&[btn("", 0.0, 0.0), btn("8", 70.0, 0.0)]);
        d.nodes[1].desc = label.into();
        for u in ["Click 7", "click seven"] {
            assert_eq!(
                say(u, &d),
                local(&d, Action::Press, Some(1)),
                "{u:?} vs desc {label:?}"
            );
        }
    }
}

#[test]
fn operators_are_matched_by_symbol_or_word_on_either_side() {
    let s = calculator();
    let table: [(&str, &[&str]); 6] = [
        ("Add", &["plus", "add", "+"]),
        ("Subtract", &["minus", "subtract", "-", "\u{2212}"]),
        ("Multiply", &["times", "multiply", "\u{d7}", "*"]),
        ("Divide", &["divide", "divided", "\u{f7}", "/"]),
        ("Equals", &["equals", "equal", "="]),
        ("Point", &["point", "dot"]),
    ];
    for (key, spoken) in table {
        let want = local(&s, Action::Press, Some(calculator_key(&s, key)));
        for w in spoken {
            assert_eq!(say(&format!("click {w}"), &s), want, "{w:?} -> {key}");
        }
    }
    // The label side is spelled both ways too: "+", "−", "×", "÷", "=", ".".
    for (label, spoken) in [
        ("+", "plus"),
        ("+", "add"),
        ("\u{2212}", "minus"),
        ("-", "subtract"),
        ("\u{d7}", "times"),
        ("*", "multiply"),
        ("\u{f7}", "divide"),
        ("/", "divided"),
        ("=", "equals"),
        (".", "point"),
        (".", "dot"),
    ] {
        let t = snap(&[btn(label, 0.0, 0.0), btn("Reply", 70.0, 0.0)]);
        assert_eq!(
            say(&format!("click {spoken}"), &t),
            local(&t, Action::Press, Some(1)),
            "{spoken:?} vs {label:?}"
        );
    }
}

#[test]
fn an_operator_word_is_a_whole_label_not_a_part_of_one() {
    let s = snap(&[
        btn("Add Contact", 0.0, 0.0),
        btn("+", 70.0, 0.0),
        btn("E-mail", 140.0, 0.0),
        btn("Ten Things", 210.0, 0.0),
    ]);
    assert_eq!(
        say("click plus", &s),
        local(&s, Action::Press, Some(2)),
        "Add Contact is not the plus key"
    );
    assert_eq!(
        say("click e mail", &s),
        local(&s, Action::Press, Some(3)),
        "a hyphen inside a word stays a separator"
    );
    assert_eq!(
        say("click minus", &s),
        Resolution::NoMatch,
        "E-mail is not a minus key"
    );
    assert_eq!(
        say("click ten things", &s),
        local(&s, Action::Press, Some(4))
    );
    assert_eq!(
        say("click 10 things", &s),
        local(&s, Action::Press, Some(4))
    );
}

#[test]
fn spoken_numbers_stay_exact_like_every_other_number() {
    let s = snap(&[
        btn("Invoice 10028", 0.0, 0.0),
        btn("Invoice 11", 0.0, 40.0),
        btn("7", 0.0, 80.0),
    ]);
    assert_eq!(
        say("click invoice 10023", &s),
        Resolution::NoMatch,
        "one digit off is another invoice"
    );
    assert_eq!(
        say("click invoice ten", &s),
        Resolution::NoMatch,
        "ten is 10, not 11"
    );
    assert_eq!(
        say("click invoice eleven", &s),
        local(&s, Action::Press, Some(2))
    );
    assert_eq!(
        say("click sevn", &s),
        Resolution::NoMatch,
        "no typo tolerance on number words"
    );
    assert_eq!(say("click sevens", &s), Resolution::NoMatch);
    assert_eq!(say("click eight", &s), Resolution::NoMatch, "8 is not 7");
}

fn normalisation_input() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        Just("zero"),
        Just("seven"),
        Just("Twenty"),
        Just("7"),
        Just("20"),
        Just("plus"),
        Just("ADD"),
        Just("+"),
        Just("-"),
        Just("\u{2212}"),
        Just("\u{d7}"),
        Just("*"),
        Just("\u{f7}"),
        Just("/"),
        Just("="),
        Just("."),
        Just("dot"),
        Just("point"),
        Just("divided"),
        Just("equal"),
        Just("subtract"),
        Just("Caf\u{e9}"),
        Just("e-mail"),
        Just("  "),
        Just(", "),
    ];
    prop_oneof![
        prop::collection::vec(piece, 0..6).prop_map(|v| v.join(" ")),
        "\\PC{0,24}"
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Both sides of a comparison go through `normalize` once; a label that was normalized earlier
    /// (or an utterance that is the canonical spelling) must come out unchanged.
    #[test]
    fn normalisation_is_idempotent(s in normalisation_input()) {
        let once = normalize(&s);
        prop_assert_eq!(normalize(&once), once);
    }

    /// Spoken and written forms of a digit agree.
    #[test]
    fn a_digit_and_its_word_normalise_alike(d in 0usize..=20) {
        const W: [&str; 21] = [
            "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen",
            "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen", "twenty",
        ];
        prop_assert_eq!(normalize(W[d]), normalize(&d.to_string()));
        prop_assert_eq!(normalize(&format!("Item {}", W[d].to_uppercase())), normalize(&format!("item {d}")));
    }
}

// --- "open X" prefers what is on screen; ordinals count exact matches ---------------------

#[test]
fn open_x_clicks_a_unique_exact_on_screen_label_instead_of_launching_an_app() {
    let s = snap(&[btn("Safari", 0.0, 0.0), btn("Reply", 0.0, 40.0)]);
    assert_eq!(say("open safari", &s), local(&s, Action::Press, Some(1)));
    assert_eq!(say("Open Safari.", &s), local(&s, Action::Press, Some(1)));
    assert_eq!(
        say("please open the safari", &s),
        local(&s, Action::Press, Some(1))
    );
    let rows = snap(&[row("Quarterly report", 100.0), btn("Reply", 0.0, 40.0)]);
    assert_eq!(
        say("open quarterly report", &rows),
        local(&rows, Action::Press, Some(1)),
        "any actionable element, not only buttons"
    );
}

#[test]
fn open_x_still_launches_the_app_when_no_single_exact_label_is_on_screen() {
    let open = |s: &Snapshot| match say("Open Safari", s) {
        Resolution::Local(ra) => (ra.action, ra.target),
        other => panic!("{other:?}"),
    };
    let none = snap(&[btn("Reply", 0.0, 0.0)]);
    assert_eq!(
        open(&none),
        (Action::OpenApp("Safari".into()), None),
        "no such label"
    );
    let twice = snap(&[btn("Safari", 0.0, 0.0), btn("Safari", 0.0, 40.0)]);
    assert_eq!(
        open(&twice),
        (Action::OpenApp("Safari".into()), None),
        "two exact labels: not a guess, not Ambiguous"
    );
    let close = snap(&[btn("Safaris", 0.0, 0.0)]);
    assert_eq!(
        open(&close),
        (Action::OpenApp("Safari".into()), None),
        "a near label is not an exact one"
    );
    let longer = snap(&[btn("Safari Settings", 0.0, 0.0)]);
    assert_eq!(
        open(&longer),
        (Action::OpenApp("Safari".into()), None),
        "a label that merely contains the name"
    );
    let text_only = snap(&[n("AXStaticText", "Safari", &[], 0.0, 0.0)]);
    assert_eq!(
        open(&text_only),
        (Action::OpenApp("Safari".into()), None),
        "not actionable"
    );
    let confirm_only = snap(&[n("AXButton", "Safari", &["confirm"], 0.0, 0.0)]);
    assert_eq!(
        open(&confirm_only),
        (Action::OpenApp("Safari".into()), None),
        "no press action"
    );
}

#[test]
fn ordinals_count_only_exact_matches_when_any_exist() {
    // "Replay" is one edit from "Reply": a typo match, scored below the exact ones.
    let s = snap(&[
        btn("Reply", 0.0, 10.0),
        btn("Replay", 0.0, 20.0),
        btn("Reply", 0.0, 30.0),
    ]);
    assert_eq!(
        say("click the first reply", &s),
        local(&s, Action::Press, Some(1))
    );
    assert_eq!(
        say("click the second reply", &s),
        local(&s, Action::Press, Some(3)),
        "Replay is not the second Reply"
    );
    assert_eq!(
        say("click the last reply", &s),
        local(&s, Action::Press, Some(3))
    );
    assert_eq!(
        say("click the third reply", &s),
        Resolution::NoMatch,
        "only two exact matches"
    );

    let s = snap(&[
        btn("Reply", 0.0, 10.0),
        btn("Reply", 0.0, 30.0),
        btn("Replay", 0.0, 40.0),
    ]);
    assert_eq!(
        say("click the last reply", &s),
        local(&s, Action::Press, Some(2)),
        "a trailing typo match is not the last"
    );
}

#[test]
fn ordinals_count_typo_matches_when_there_is_no_exact_one() {
    let s = snap(&[btn("Replay", 0.0, 10.0), btn("Replys", 0.0, 20.0)]);
    assert_eq!(
        say("click the first reply", &s),
        local(&s, Action::Press, Some(1))
    );
    assert_eq!(
        say("click the second reply", &s),
        local(&s, Action::Press, Some(2))
    );
    assert_eq!(
        say("click the last reply", &s),
        local(&s, Action::Press, Some(2))
    );
}

// --- performance -----------------------------------------------------------

#[test]
fn a_1500_node_snapshot_resolves_in_under_20_ms() {
    let words = [
        "alpha", "beach", "cargo", "delta", "forest", "garden", "harbor", "island",
    ];
    let nodes: Vec<N> = (0..1500)
        .map(|i| {
            let title = format!("{} {i:04}", words[i % words.len()]);
            let role = if i % 7 == 0 { "AXRow" } else { "AXButton" };
            n(
                role,
                &title,
                &["press"],
                (i % 30) as f64 * 40.0,
                (i / 30) as f64 * 20.0,
            )
        })
        .collect();
    let s = snap(&nodes);
    assert_eq!(s.nodes.len(), 1501);

    let time = |u: &str| {
        // Best of five: a debug build on a shared machine has noisy outliers.
        let mut best = std::time::Duration::MAX;
        let mut last = None;
        for _ in 0..5 {
            let t0 = Instant::now();
            last = Some(resolve_utterance(u, &s));
            best = best.min(t0.elapsed());
        }
        (best, last.expect("ran at least once"))
    };
    // Node index 1236 is "forest 1236" (1236 % 8 == 4), a button (1236 % 7 != 0).
    let i = 1236usize;
    assert_eq!(words[i % words.len()], "forest");
    let exact = format!("click {} {i:04}", words[i % words.len()]);
    let (t_exact, r_exact) = time(&exact);
    assert_eq!(r_exact, local(&s, Action::Press, Some(i as u32 + 1)));
    assert!(
        t_exact < std::time::Duration::from_millis(20),
        "exact match took {t_exact:?}"
    );

    // A typo forces the fuzzy path over every node.
    let typo = format!("click forst {i:04}");
    let (t_typo, r_typo) = time(&typo);
    assert_eq!(
        r_typo,
        local(&s, Action::Press, Some(i as u32 + 1)),
        "{typo}"
    );
    assert!(
        t_typo < std::time::Duration::from_millis(20),
        "typo match took {t_typo:?}"
    );

    // And a miss, which has to look at everything.
    let (t_miss, r_miss) = time("click zzzzz 9999");
    assert_eq!(r_miss, Resolution::NoMatch);
    assert!(
        t_miss < std::time::Duration::from_millis(20),
        "no match took {t_miss:?}"
    );
}

// --- trivial commands that need no model ----------------------------------------

fn key(k: &str, cmd: bool, shift: bool, ctrl: bool) -> Option<Intent> {
    Some(Intent::Key(KeyCombo {
        key: k.into(),
        cmd,
        shift,
        ctrl,
        ..KeyCombo::default()
    }))
}

fn cmd(k: &str) -> Option<Intent> {
    key(k, true, false, false)
}

#[test]
fn spoken_shortcuts_are_key_combos() {
    let rows: Vec<(&str, Option<Intent>)> = vec![
        ("copy", cmd("c")),
        ("Copy that.", cmd("c")),
        ("paste", cmd("v")),
        ("paste it", cmd("v")),
        ("cut", cmd("x")),
        ("undo", cmd("z")),
        ("undo that", cmd("z")),
        ("redo", key("z", true, true, false)),
        ("select all", cmd("a")),
        ("Select all please", cmd("a")),
        ("save", cmd("s")),
        ("save the file", cmd("s")),
        ("new tab", cmd("t")),
        ("open a new tab", cmd("t")),
        ("Can you open a new tab for me", cmd("t")),
        ("close the tab", cmd("w")),
        ("close this tab", cmd("w")),
        ("close the window", cmd("w")),
        ("reopen the closed tab", key("t", true, true, false)),
        ("next tab", key("tab", false, false, true)),
        ("previous tab", key("tab", false, true, true)),
        ("new window", cmd("n")),
        ("reload", cmd("r")),
        ("refresh the page", cmd("r")),
        ("go back", cmd("[")),
        ("back", cmd("[")),
        ("go forward", cmd("]")),
        ("find", cmd("f")),
        ("find on this page", cmd("f")),
        ("zoom in", cmd("=")),
        ("zoom out", cmd("-")),
        ("reset zoom", cmd("0")),
        ("minimize", cmd("m")),
        ("minimise the window", cmd("m")),
        ("full screen", key("f", true, false, true)),
        ("go full screen", key("f", true, false, true)),
        ("quit", cmd("q")),
        ("quit the app", cmd("q")),
        ("scroll to the top", key("home", false, false, false)),
        ("go to the bottom", key("end", false, false, false)),
        // named keys
        ("press escape", key("escape", false, false, false)),
        ("hit enter", key("enter", false, false, false)),
        ("press the down arrow", key("down", false, false, false)),
        ("press page down", key("pagedown", false, false, false)),
        ("press tab", key("tab", false, false, false)),
        ("press command shift t", key("t", true, true, false)),
        ("press cmd L", cmd("l")),
        ("press control tab", key("tab", false, false, true)),
        ("press F5", key("f5", false, false, false)),
        // not keys: a bare letter or number is a button name, an app after quit is for the planner
        (
            "press seven",
            Some(Intent::Click(Target {
                label: "seven".into(),
                role: None,
                ordinal: None,
            })),
        ),
        ("quit Chrome", None),
    ];
    for (utterance, want) in rows {
        assert_eq!(parse_utterance(utterance), want, "{utterance:?}");
    }
}

#[test]
fn web_searches_open_the_search_page() {
    let g = |q: &str| {
        Some(Intent::OpenUrl {
            url: format!("https://www.google.com/search?q={q}"),
        })
    };
    let yt = |q: &str| {
        Some(Intent::OpenUrl {
            url: format!("https://www.youtube.com/results?search_query={q}"),
        })
    };
    let rows: Vec<(&str, Option<Intent>)> = vec![
        ("google best pizza in Brest", g("best+pizza+in+Brest")),
        ("search google for rust & tauri", g("rust+%26+tauri")),
        ("search the web for C++ lambdas?", g("C%2B%2B+lambdas")),
        ("look up atlas bird on google", g("atlas+bird")),
        ("search for lofi music on YouTube", yt("lofi+music")),
        ("search YouTube for cat videos", yt("cat+videos")),
        // "search for X" alone may mean the app's own search field: the planner decides.
        ("search for invoices", None),
        ("google", None),
    ];
    for (utterance, want) in rows {
        assert_eq!(parse_utterance(utterance), want, "{utterance:?}");
    }
}

#[test]
fn screenshots_of_the_screen_or_the_window_need_no_model() {
    let rows: Vec<(&str, Option<Intent>)> = vec![
        (
            "take a screenshot",
            Some(Intent::Screenshot { window: false }),
        ),
        ("screenshot", Some(Intent::Screenshot { window: false })),
        (
            "take a screenshot of the whole screen",
            Some(Intent::Screenshot { window: false }),
        ),
        (
            "screenshot this window",
            Some(Intent::Screenshot { window: true }),
        ),
        (
            "take a screenshot of the window",
            Some(Intent::Screenshot { window: true }),
        ),
        // Something named on screen has to be found first: the planner.
        ("take a screenshot of the calculator", None),
    ];
    for (utterance, want) in rows {
        assert_eq!(parse_utterance(utterance), want, "{utterance:?}");
    }
    let s = mail();
    assert_eq!(
        say("take a screenshot", &s),
        local(&s, Action::Screenshot { rect: None }, None)
    );
    // No window frame known: the planner finds one.
    assert_eq!(say("screenshot this window", &s), Resolution::NeedsPlanner);
    let mut s = mail();
    let win = Rect {
        x: 40.0,
        y: 60.0,
        w: 800.0,
        h: 600.0,
    };
    s.nodes[0].frame = Some(win);
    assert_eq!(
        say("screenshot this window", &s),
        local(&s, Action::Screenshot { rect: Some(win) }, None)
    );
}

// --- the spoken name: "Atlas, open Calculator" --------------------

#[test]
fn a_leading_spoken_name_is_not_part_of_the_command() {
    for (said, want) in [
        ("Atlas, open Calculator", open_app("Calculator")),
        ("atlas open calculator", open_app("calculator")),
        ("Hey Atlas, open Calculator", open_app("Calculator")),
        ("hey, atlas: open calculator", open_app("calculator")),
        ("OK Atlas open calculator", open_app("calculator")),
        ("Okay, Atlas, open calculator.", open_app("calculator")),
        ("Atlas... open calculator", open_app("calculator")),
        ("Atlas, open calculator", open_app("calculator")),
        ("hey atlas open calculator", open_app("calculator")),
        ("hey atlas click send", Intent::Click(tg("send"))),
        ("Atlas, can you click send?", Intent::Click(tg("send"))),
        ("Atlas stop", ctl(Control::Stop)),
    ] {
        assert_eq!(parse_utterance(said), Some(want), "{said}");
    }
}

#[test]
fn the_name_is_only_stripped_at_the_start() {
    // Mid-sentence it is part of what was said: an app, a map, a word.
    assert_eq!(
        parse_utterance("open atlas maps"),
        Some(open_app("atlas maps"))
    );
    assert_eq!(parse_utterance("open Atlas"), Some(open_app("Atlas")));
    assert_eq!(
        parse_utterance("click atlas"),
        Some(Intent::Click(tg("atlas")))
    );
    // A name that is not the whole first word is not an address.
    assert_ne!(
        parse_utterance("atlases open calculator"),
        Some(open_app("calculator"))
    );
}

#[test]
fn the_name_locally_resolves_like_the_bare_command() {
    let s = mail();
    assert_eq!(say("Atlas, click Send", &s), say("click Send", &s));
    assert_eq!(say("hey atlas click send", &s), say("click send", &s));
    assert_eq!(say("Atlas, open Safari", &s), say("open Safari", &s));
}

#[test]
fn just_the_name_is_no_command() {
    let s = mail();
    for said in [
        "Atlas",
        "Atlas.",
        "atlas,",
        "Hey Atlas!",
        "okay atlas",
        "Atlas",
        "hey atlas.",
    ] {
        // Never a planner turn, never an intent.
        assert_eq!(parse_utterance(said), None, "{said}");
        assert_eq!(say(said, &s), Resolution::NoMatch, "{said}");
    }
}

// ---- one-word follow-ups -----------------------------------------------------------------------
// `parse_follow_up(text) -> Option<FollowUp>` is a pure grammar of its own (it is NOT an `Intent`, so
// `parse_utterance` and `resolve` are unchanged): the whole utterance, after a spoken address, ASR
// punctuation, case and the filler "please", is one of the words below. Anything longer is no
// follow-up ("continue reading the article", "click next", "next page" go to the usual paths).
// `Continue` = continue / carry on / go on / keep going; `Again` = again / repeat / retry / next / undo
// (and "repeat that", "undo that", "try again"): the runtime hands those to the planner with the
// session memory, because only the memory says what "again" means.

#[test]
fn the_continue_words_are_a_follow_up() {
    for said in [
        "continue",
        "Continue.",
        "CONTINUE",
        "carry on",
        "Carry on!",
        "go on",
        "keep going",
        "Keep going.",
        "please continue",
        "continue please",
        "Atlas, continue",
        "hey atlas, keep going.",
    ] {
        assert_eq!(parse_follow_up(said), Some(FollowUp::Continue), "{said:?}");
    }
}

#[test]
fn the_again_words_are_a_follow_up() {
    for said in [
        "again",
        "Again.",
        "repeat",
        "Repeat!",
        "retry",
        "next",
        "Next.",
        "undo",
        "undo that",
        "repeat that",
        "try again",
        "please repeat",
        "Atlas, again",
        "okay Atlas, undo.",
    ] {
        assert_eq!(parse_follow_up(said), Some(FollowUp::Again), "{said:?}");
    }
}

#[test]
fn longer_or_different_sentences_are_no_follow_up() {
    for said in [
        "",
        "   ",
        "Atlas",
        "continue reading the article",
        "click next",
        "next page",
        "go on a diet",
        "keep going down the list and click each one",
        "repeat after me",
        "undo the last paragraph and then retype it",
        "open Safari",
        "again and again and again and again and again and again and again",
        "yes please",
        "yes",
        "no",
        "stop",
        "banana",
    ] {
        assert_eq!(parse_follow_up(said), None, "{said:?}");
    }
}

#[test]
fn a_follow_up_word_is_not_a_grammar_command_so_nothing_else_changed() {
    // The follow-up grammar sits beside `parse_utterance`; it must not make "next" a click, nor change
    // what the local grammar does with them. ("undo" is deliberately left out: it already is the local
    // shortcut cmd+z, pinned above, and stays that way when there is no session memory to undo.)
    for said in ["again", "repeat", "retry", "next", "continue", "carry on"] {
        assert_eq!(parse_utterance(said), None, "{said:?}");
    }
    assert!(
        matches!(parse_utterance("undo"), Some(Intent::Key(_))),
        "undo keeps its local meaning"
    );
}

// ---- numbered badges on an ambiguous target ---------------------------------------------------------
// `parse_choice(text, n) -> Option<usize>`: the user's answer to "Which one? Say the number." for `n`
// badges (1-based). The whole utterance is the answer: after punctuation, case and filler words, a
// number word or digit, an ordinal ("the second", "second one please"), "number 2", or "first" / "last"
// (the last badge). The speech model often hears "two" as "to" or "too", so those count for 2. Anything
// longer or different is no choice (it is a new command), and a number past `n` is none either.
// `action_for_pick(text, snap, pick) -> Option<ResolvedAction>`: what the original command does on the
// node the user picked: Click -> Press, RightClick -> ShowMenu, Type-into -> TypeText; any other intent
// (and a node that is not in the snapshot) is `None`.

#[test]
fn words_and_digits_name_a_badge() {
    let cases: &[(&str, usize, Option<usize>)] = &[
        ("two", 3, Some(2)),
        ("2", 3, Some(2)),
        ("the second", 3, Some(2)),
        ("second one please", 3, Some(2)),
        ("the second one", 3, Some(2)),
        ("number 2", 3, Some(2)),
        ("number two", 3, Some(2)),
        ("Two.", 3, Some(2)),
        ("TWO", 3, Some(2)),
        ("uh, two", 3, Some(2)),
        ("two please", 3, Some(2)),
        ("to", 3, Some(2)),
        ("too", 3, Some(2)),
        ("one", 3, Some(1)),
        ("1", 3, Some(1)),
        ("first", 3, Some(1)),
        ("the first one", 3, Some(1)),
        ("number one", 3, Some(1)),
        ("three", 3, Some(3)),
        ("3", 3, Some(3)),
        ("the third", 3, Some(3)),
        ("third one", 3, Some(3)),
        ("Number 3!", 3, Some(3)),
        ("last", 3, Some(3)),
        ("the last one", 3, Some(3)),
        ("last", 2, Some(2)),
        ("first", 2, Some(1)),
        ("last", 9, Some(9)),
        ("nine", 9, Some(9)),
        ("9", 9, Some(9)),
        ("two", 2, Some(2)),
    ];
    for (said, n, want) in cases {
        assert_eq!(parse_choice(said, *n), *want, "{said:?} of {n}");
    }
}

#[test]
fn a_number_past_the_last_badge_is_no_choice() {
    for (said, n) in [
        ("four", 3),
        ("4", 3),
        ("the fourth", 3),
        ("three", 2),
        ("the third", 2),
        ("ten", 9),
        ("10", 9),
        ("twenty", 3),
        ("zero", 3),
        ("0", 3),
        ("-1", 3),
        ("2.5", 3),
        ("99999999999999999999", 3),
        ("one", 0),
        ("last", 0),
        ("first", 0),
    ] {
        assert_eq!(parse_choice(said, n), None, "{said:?} of {n}");
    }
}

#[test]
fn anything_longer_or_different_is_a_new_command_not_a_choice() {
    for said in [
        "",
        "   ",
        "click the second reply",
        "the second and third",
        "two and three",
        "click send",
        "open Safari",
        "banana",
        "stop",
        "yes",
        "no",
        "again",
        "go to two",
        "two hundred",
        "🙂",
        "deux",
    ] {
        assert_eq!(parse_choice(said, 3), None, "{said:?}");
    }
}

proptest! {
    #[test]
    fn parse_choice_never_panics_and_stays_inside_the_badges(
        s in "\\PC{0,40}",
        n in 0usize..12,
    ) {
        if let Some(k) = parse_choice(&s, n) {
            prop_assert!((1..=n).contains(&k), "{k} of {n}");
        }
    }
}

fn two_menu_buttons() -> Snapshot {
    // Two "Reply" controls that take a press and a menu, one low and one high; ids 1 and 2.
    snap(&[
        n("AXButton", "Reply", &["press", "menu"], 0.0, 300.0),
        n("AXButton", "Reply", &["press", "menu"], 0.0, 10.0),
        btn("Send", 0.0, 50.0),
    ])
}

fn pick_action(a: Action, target: u32, s: &Snapshot) -> ResolvedAction {
    ResolvedAction {
        action: a,
        target: Some(NodeId(target)),
        pid: s.app.pid,
        bundle_id: s.app.bundle_id.clone(),
    }
}

#[test]
fn a_click_becomes_a_press_on_the_picked_node() {
    let s = two_menu_buttons();
    // "click reply" is ambiguous (nothing to press yet); the user then picks the second badge.
    assert!(matches!(
        resolve_utterance("click reply", &s),
        Resolution::Ambiguous(_)
    ));
    for pick in [1, 2] {
        assert_eq!(
            action_for_pick("click reply", &s, NodeId(pick)),
            Some(pick_action(Action::Press, pick, &s)),
            "pick {pick}"
        );
    }
    assert_eq!(
        action_for_pick("Can you click Reply?", &s, NodeId(2)),
        Some(pick_action(Action::Press, 2, &s))
    );
}

#[test]
fn a_right_click_becomes_a_menu_on_the_picked_node() {
    let s = two_menu_buttons();
    assert_eq!(
        action_for_pick("right click reply", &s, NodeId(1)),
        Some(pick_action(Action::ShowMenu, 1, &s))
    );
}

#[test]
fn type_into_becomes_the_text_on_the_picked_field() {
    let s = snap(&[
        n("AXTextField", "Search", &["confirm"], 0.0, 200.0),
        n("AXTextField", "Search", &["confirm"], 0.0, 20.0),
    ]);
    assert!(matches!(
        resolve_utterance("type hello in search", &s),
        Resolution::Ambiguous(_)
    ));
    assert_eq!(
        action_for_pick("type hello in search", &s, NodeId(2)),
        Some(pick_action(Action::TypeText("hello".into()), 2, &s))
    );
}

#[test]
fn every_other_intent_has_nothing_to_pick() {
    let s = two_menu_buttons();
    for said in [
        "scroll down",
        "open Safari",
        "open youtube.com",
        "stop",
        "yes",
        "paste",
        "type hello world",
        "take a screenshot",
        "file menu new",
        "banana",
        "",
        "   ",
    ] {
        assert_eq!(action_for_pick(said, &s, NodeId(1)), None, "{said:?}");
    }
}

#[test]
fn a_node_that_is_not_in_the_snapshot_is_never_picked() {
    let s = two_menu_buttons();
    // The window root (id 0) is never a target, and ids past the tree are not nodes.
    for bad in [NodeId(0), NodeId(4), NodeId(99), NodeId(u32::MAX)] {
        assert_eq!(action_for_pick("click reply", &s, bad), None, "{bad:?}");
    }
}

// --- "open X and <more>" is the planner's ------------------------------------------------------------
// "open textedit and write a haiku about monday mornings" must not be read as "open the app named
// 'textedit and write a haiku about monday mornings'": nothing is found and the user gets an error
// instead of the whole request. An app name that holds the word "and" with more words after it is a compound
// request, like "and then": it goes to the planner. (Apps with "and" in their name are rare; accepted.)

#[test]
fn open_x_and_more_goes_to_the_planner() {
    for u in [
        "open textedit and write a haiku about monday mornings",
        "Open TextEdit AND write a haiku about monday mornings",
        "open textedit, and write a haiku",
        "launch safari and search for cats",
        "switch to mail and click send",
        "open the notes app and type hello",
        "please open up Terminal and run ls",
        "hey atlas open textedit and write hi",
    ] {
        assert_eq!(parse_utterance(u), None, "{u:?}");
        assert_eq!(
            say(u, &mail()),
            Resolution::NeedsPlanner,
            "{u:?} must reach the planner, not fail as an unknown app"
        );
    }
}

#[test]
fn a_plain_open_still_opens_the_app() {
    for (u, want) in [
        ("open textedit", open_app("textedit")),
        ("Open TextEdit.", open_app("TextEdit")),
        ("launch safari", open_app("safari")),
        ("switch to mail", open_app("mail")),
        ("open the Notes app", open_app("Notes")),
        ("open up the Chrome app for me now", open_app("Chrome")),
    ] {
        assert_eq!(parse_utterance(u), Some(want), "{u:?}");
    }
}

#[test]
fn only_the_whole_word_and_makes_it_compound() {
    // "and" inside another word is not the conjunction.
    for (u, name) in [
        ("open Candy Crush", "Candy Crush"),
        ("open Android Studio", "Android Studio"),
        ("launch Sandbox", "Sandbox"),
        ("open Handbrake", "Handbrake"),
    ] {
        assert_eq!(parse_utterance(u), Some(open_app(name)), "{u:?}");
    }
}

#[test]
fn and_in_a_click_target_or_in_typed_text_is_untouched() {
    assert_eq!(
        parse_utterance("click terms and conditions"),
        Some(Intent::Click(tg("terms and conditions")))
    );
    assert_eq!(
        parse_utterance("type bread and butter"),
        Some(typed("bread and butter", None))
    );
}

// The compound rule must hold for a URL too. `parse_url` runs first in the open branch and must not
// glue "youtube.com and play lofi" into the host "youtube.comandplaylofi": the whole request goes to
// the planner instead of opening a nonsense URL.

#[test]
fn open_a_url_and_more_goes_to_the_planner() {
    for u in [
        "open youtube.com and play lofi",
        "go to google.com and search cats",
        "visit example.org and sign up",
        "Open YouTube dot com and play lofi",
        "browse example.org and click login",
        "open https://example.com/a and read it",
    ] {
        assert_eq!(parse_utterance(u), None, "{u:?}");
        assert_eq!(
            say(u, &mail()),
            Resolution::NeedsPlanner,
            "{u:?} must reach the planner, not open a glued URL"
        );
    }
}

#[test]
fn a_plain_url_still_opens_it() {
    for (u, url) in [
        ("open youtube.com", "https://youtube.com"),
        ("go to google.com", "https://google.com"),
        ("visit example.org", "https://example.org"),
        ("open youtube dot com", "https://youtube.com"),
        (
            "open github.com/rust-lang/rust",
            "https://github.com/rust-lang/rust",
        ),
    ] {
        assert_eq!(
            parse_utterance(u),
            Some(Intent::OpenUrl { url: url.into() }),
            "{u:?}"
        );
    }
}

#[test]
fn a_type_command_with_a_field_or_a_key_in_it_is_not_typed_as_a_whole() {
    // The whole sentence must not be taken for the text.
    for said in [
        "type hello world into the search box and press enter",
        "type hello world and press enter",
        "type hello world and then hit return",
        "type hello, then press tab",
        "type hello in the search field and press enter",
    ] {
        assert_eq!(parse_utterance(said), None, "{said}");
    }
    let into = parse_utterance("type hello into the search field");
    assert_eq!(into, parse_utterance("type hello in the search field"));
    assert!(
        matches!(into, Some(Intent::Type { into: Some(_), .. })),
        "{into:?}"
    );
    for (said, text) in [
        ("type bread and butter", "bread and butter"),
        (
            "type I ran into an old friend of mine yesterday",
            "I ran into an old friend of mine yesterday",
        ),
        ("type the press and the public", "the press and the public"),
    ] {
        assert_eq!(parse_utterance(said), Some(typed(text, None)), "{said}");
    }
}

#[test]
fn an_app_named_first_is_opened_early_once_the_name_is_over() {
    for (said, app) in [
        ("open Notes and", "Notes"),
        ("open my notes and", "notes"),
        ("Atlas, open the Notes app, then make", "Notes"),
        (
            "Hey Atlas, um, can you please open up my notes and",
            "notes",
        ),
        ("okay so launch Safari then", "Safari"),
        (
            "could you switch to system settings and turn",
            "system settings",
        ),
        ("go to Mail and", "Mail"),
        ("bring up the calendar and add", "calendar"),
        ("start Music and play", "Music"),
    ] {
        let name = parse_early_open(said).map(|o| o.name);
        assert_eq!(name.as_deref(), Some(app), "{said}");
    }
    // Half of "do not" and "I mean".
    for (said, rest) in [
        ("open Notes and do", 0),
        ("open Notes and I", 0),
        ("open Notes and do the", 1),
        ("open Notes and make", 1),
    ] {
        let open = parse_early_open(said).unwrap();
        assert_eq!(open.rest.len(), rest, "{said}");
    }
    for said in [
        "",
        "and",
        "open",
        "open and",
        "open my and",
        "open notes",
        "open notes settings",
        "open a note and",
        "open an email and",
        "I want you to know that open notes and",
        "make a note and open Mail and",
        "click Notes and",
        "open Mail, no, Messages and",
        "open Mail and then delete",
        "open Mail and send",
        "open Mail and don't",
        "open Mail and do not",
        "don't open Mail and",
        "never open Mail and",
        "open Safari and buy",
        "open Mail instead and",
    ] {
        assert_eq!(parse_early_open(said), None, "{said}");
    }
}

/// The words are read from the source of `parse_control`, so that a new one there is checked here too.
#[test]
fn every_stop_wait_and_no_holds_an_early_open_back() {
    let control = include_str!("resolver.rs")
        .split("fn parse_control(")
        .nth(1)
        .and_then(|s| s.split("match w {").nth(1)?.split("\n}").next())
        .unwrap();
    let arms: Vec<&str> = control.split("=> Control::").collect();
    let mut checked = 0;
    for arm in arms.windows(2).filter(|a| !a[1].starts_with("Yes")) {
        for p in arm[0].split('[').skip(1) {
            let phrase = p.split(']').next().unwrap().replace(['"', ','], "");
            let parsed = parse_utterance(&phrase);
            assert!(matches!(parsed, Some(Intent::Control(_))), "{phrase:?}");
            let said = format!("open Notes and {phrase}");
            assert_eq!(parse_early_open(&said), None, "{said}");
            checked += 1;
        }
    }
    assert!(checked >= 14, "{checked}");
}

#[test]
fn what_a_sentence_that_opens_an_app_first_asks_for_besides() {
    for (said, name, joined, rest) in [
        ("Open my notes.", "notes", false, ""),
        ("Open Notes and", "Notes", true, ""),
        ("Open Notes, and then, um.", "Notes", true, ""),
        ("Open the Notes app and now, please", "Notes", true, ""),
        ("Open Notes and then make one.", "Notes", true, "make one"),
        (
            "Go to Mail and, um, delete the draft and quit.",
            "Mail",
            true,
            "delete the draft and quit",
        ),
    ] {
        let want = OpenFirst {
            name: name.to_string(),
            article: said.contains("the Notes"),
            place: said.starts_with("Go to"),
            joined,
            rest: rest.split_whitespace().map(str::to_string).collect(),
        };
        assert_eq!(parse_open_first(said), Some(want), "{said}");
    }
}

// --- names of places ---------------------------------------------------------

use crate::atlas::capture::Word;

fn frame(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

/// A line of text: its words 7 points a letter and 4 apart; `|` is a gap as between two buttons.
fn line(no: usize, text: &str, mut x: f64, y: f64) -> Vec<Word> {
    let mut out = Vec::new();
    for t in text.split(' ') {
        if t == "|" {
            x += 40.0;
            continue;
        }
        let w = 7.0 * t.chars().count() as f64;
        out.push(Word {
            text: t.into(),
            rect: frame(x, y, w, 12.0),
            line: no,
        });
        x += w + 4.0;
    }
    out
}

/// A window with `role` over (100, 100, 200 x 40) and, inside it, an image without a name.
fn icon_in(role: &'static str, title: &str, actions: &[&'static str]) -> Snapshot {
    let mut s = snap(&[
        n(role, title, actions, 0.0, 0.0),
        n("AXImage", "", &[], 0.0, 0.0),
    ]);
    s.nodes[0].frame = Some(frame(0.0, 0.0, 800.0, 600.0));
    s.nodes[1].frame = Some(frame(100.0, 100.0, 200.0, 40.0));
    s.nodes[2].frame = Some(frame(110.0, 110.0, 20.0, 20.0));
    s.nodes[2].parent = Some(NodeId(1));
    s.nodes[0].children = vec![NodeId(1)];
    s.nodes[1].children = vec![NodeId(2)];
    s
}

fn called(a: Option<AtPoint>) -> Option<(String, String)> {
    a.map(|a| (a.role, a.name))
}

fn pair(role: &str, name: &str) -> Option<(String, String)> {
    Some((role.into(), name.into()))
}

#[test]
fn a_point_is_called_like_the_control_it_is_in() {
    let s = icon_in("AXButton", "Add", &["press"]);
    let on = |x, y| called(name_in_tree(&s, x, y));
    assert_eq!(on(200.0, 120.0), pair("AXButton", "Add"));
    assert_eq!(on(120.0, 120.0), pair("AXButton", "Add"), "on its icon");
    assert_eq!(on(500.0, 500.0), None, "the window is not what was clicked");
    // A bar that holds a control says nothing about the points between them.
    let s = icon_in("AXToolbar", "Main", &[]);
    assert_eq!(called(name_in_tree(&s, 200.0, 120.0)), None);
    assert_eq!(called(name_in_tree(&s, 120.0, 120.0)), None);
}

#[test]
fn a_row_is_called_by_the_text_in_it_and_a_text_by_what_it_shows() {
    let mut s = icon_in("AXRow", "", &[]);
    let mut text = s.nodes[2].clone();
    (text.id, text.role) = (NodeId(3), "AXStaticText".into());
    text.value = Some("Finder".into());
    text.frame = Some(frame(140.0, 110.0, 60.0, 20.0));
    s.nodes[1].children.push(NodeId(3));
    s.nodes.push(text);
    assert_eq!(
        called(name_in_tree(&s, 120.0, 120.0)),
        pair("AXRow", "Finder")
    );
    assert_eq!(
        called(name_in_tree(&s, 150.0, 120.0)),
        pair("AXStaticText", "Finder")
    );
    s.secure_focus = true;
    assert_eq!(
        called(name_in_tree(&s, 150.0, 120.0)),
        None,
        "as hidden as in the tree"
    );
}

#[test]
fn a_row_is_not_called_by_a_control_in_it() {
    let mut s = icon_in("AXRow", "", &[]);
    (s.nodes[2].role, s.nodes[2].title) = ("AXButton".into(), "Delete".into());
    s.nodes[2].actions = vec!["press".into()];
    assert_eq!(called(name_in_tree(&s, 250.0, 120.0)), None);
    assert_eq!(
        called(name_in_tree(&s, 120.0, 120.0)),
        pair("AXButton", "Delete")
    );
}

#[test]
fn a_big_picture_has_its_name_for_all_of_it_not_for_a_point_in_it() {
    let mut s = icon_in("AXImage", "A park with a kite", &["press"]);
    s.nodes[1].children.clear();
    s.nodes.pop();
    s.nodes[1].frame = Some(frame(100.0, 100.0, 640.0, 400.0));
    assert_eq!(called(name_in_tree(&s, 300.0, 300.0)), None);
    s.nodes[1].frame = Some(frame(100.0, 100.0, 24.0, 24.0));
    assert_eq!(
        called(name_in_tree(&s, 110.0, 110.0)),
        pair("AXImage", "A park with a kite")
    );
}

#[test]
fn a_text_box_is_itself_even_without_a_name() {
    // What stands in it is typed text, no name for the click; a password is never read.
    let mut s = icon_in("AXTextField", "", &[]);
    s.nodes.pop();
    s.nodes[1].children.clear();
    assert_eq!(
        called(name_in_tree(&s, 200.0, 120.0)),
        pair("AXTextField", "")
    );
    s.nodes[1].subrole = Some("AXSecureTextField".into());
    s.nodes[1].value = Some("hunter2".into());
    assert_eq!(
        called(name_in_tree(&s, 200.0, 120.0)),
        pair("AXTextField", "")
    );
}

#[test]
fn the_elements_read_at_the_point_are_named_the_same_way() {
    let s = icon_in("AXButton", "Add", &["press"]);
    let up: Vec<Node> = [2, 1, 0].map(|i: usize| s.nodes[i].clone()).to_vec();
    let got = name_in_elements(&up).expect("the button around the icon");
    assert_eq!((got.role.as_str(), got.name.as_str()), ("AXButton", "Add"));
    assert_eq!(got.by, By::Element);
    assert_eq!(name_in_elements(&up[2..]), None);
    assert_eq!(name_in_elements(&[]), None);
}

#[test]
fn the_text_at_a_point_is_the_label_there_not_the_whole_line() {
    let words = line(0, "Cancel | Save draft | Send", 100.0, 200.0);
    let at = |x, y| text_at(&words, x, y).map(|t| t.name);
    assert_eq!(at(110.0, 206.0).as_deref(), Some("Cancel"));
    assert_eq!(at(225.0, 206.0).as_deref(), Some("Save draft"));
    let send = words.last().unwrap().rect;
    let got = text_at(&words, send.x + 5.0, 206.0).unwrap();
    assert_eq!(
        (got.role.as_str(), got.name.as_str()),
        ("AXStaticText", "Send")
    );
    assert_eq!((got.frame, got.by), (Some(send), By::Text));
    // Just beside the letters is still on the label; between two labels is on none.
    assert_eq!(at(send.x - 4.0, 206.0).as_deref(), Some("Send"));
    assert_eq!(at(send.x - 22.0, 206.0), None);
    assert_eq!(at(110.0, 240.0), None);
}

#[test]
fn a_label_that_stands_alone_is_found_and_the_same_word_in_a_sentence_is_not_it() {
    let s = snap(&[btn("Reply", 0.0, 0.0)]);
    let mut words = line(0, "Press Export to save the picture", 100.0, 100.0);
    assert_eq!(label_on_screen(&s, &words, "Export"), None);
    words.extend(line(1, "Cancel | Export…", 100.0, 200.0));
    let got = label_on_screen(&s, &words, "export").expect("the button");
    assert_eq!(got.name, "Export…");
    assert_eq!(got.frame, Some(words.last().unwrap().rect));
}

#[test]
fn two_equal_labels_are_no_answer_and_a_name_the_tree_has_is_not_looked_for() {
    let words = [
        line(0, "Edit", 100.0, 100.0),
        line(1, "Edit", 100.0, 300.0),
        line(2, "Reply", 100.0, 400.0),
        line(3, "Notes", 100.0, 500.0),
    ]
    .concat();
    let mut s = snap(&[btn("Reply", 0.0, 0.0)]);
    assert_eq!(label_on_screen(&s, &words, "Edit"), None);
    assert_eq!(label_on_screen(&s, &words, "Reply"), None);
    assert_eq!(label_on_screen(&s, &words, " "), None);
    assert!(label_on_screen(&s, &words, "Notes").is_some());
    s.nodes[1].title.clear();
    s.nodes[1].value = Some("Notes".into());
    assert_eq!(label_on_screen(&s, &words, "Notes"), None);
    s.secure_focus = true;
    assert_eq!(label_on_screen(&s, &words, "Edit"), None);
}

#[test]
fn a_question_and_the_last_line_of_a_paragraph_are_no_labels() {
    let s = snap(&[]);
    let words = line(0, "Delete?", 100.0, 100.0);
    assert_eq!(label_on_screen(&s, &words, "Delete"), None);
    // Lines of one paragraph are close to each other; buttons and menu rows are not.
    let first = line(0, "Whoever finds this may keep the", 100.0, 100.0);
    let last = |y| [first.clone(), line(1, "picture", 100.0, y)].concat();
    assert_eq!(label_on_screen(&s, &last(116.0), "picture"), None);
    assert!(label_on_screen(&s, &last(130.0), "picture").is_some());
}

proptest! {
    /// Whatever is on the screen: the answer is a label that says exactly the name, and the only one.
    #[test]
    fn a_label_found_is_the_only_one_that_says_the_name(
        labels in proptest::collection::vec("[a-c]{1,2}( [a-c]{1,2}){0,2}", 0..8),
        name in "[a-c]{1,2}",
    ) {
        let words: Vec<Word> = labels
            .iter()
            .enumerate()
            .flat_map(|(i, l)| line(i, l, 100.0, 40.0 * i as f64))
            .collect();
        let same = labels.iter().filter(|l| **l == name).count();
        let got = label_on_screen(&snap(&[]), &words, &name);
        prop_assert_eq!(got.is_some(), same == 1);
        if let Some(g) = got {
            prop_assert_eq!(g.name, name);
        }
    }
}
