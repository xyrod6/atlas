//! Spec of the question in form 2 (`steps::question_as`), which only a model gets that was trained on it: it says what
//! is selected and how many controls got no letter. `golden` writes the same cases for the script that wrote the training questions, which
//! has to write the same texts: `FORM2_GOLDEN=<file> cargo test form2_tests`. And of form 3, for which a model asks
//! with "top": the request and what was done stand above the list too.

use serde_json::{json, Value};

use super::commands::{app_name, choices, with_values_on_one_line};
use super::commands_tests::{asked, at, command, play, screen, DONE, READY};
use super::menu::Command;
use super::steps::{chosen_first, controls, in_selected_row, lettered, question_as, IDS};
use super::steps_tests::{picks, writes};
use super::turns_tests::both_are_scripted;
use crate::atlas::fakes::FakeDesktop;
use crate::atlas::model::{Node, NodeId, Rect, Snapshot};

const FORM2: &str = r#"{"ready": true, "steps": 0.95, "commands": true, "form": 2}"#;

/// What it is in (0: the window, n: the n-th item), role, name, value ("": none) and marks (s: selected, f: focused).
type Item = (u32, &'static str, String, &'static str, &'static str);

fn item(up: u32, role: &'static str, name: &str, value: &'static str, marks: &'static str) -> Item {
    (up, role, name.to_string(), value, marks)
}

struct Case {
    name: &'static str,
    app: &'static str,
    ask: &'static str,
    did: Vec<&'static str>,
    items: Vec<Item>,
    menu: Vec<Command>,
    /// The lines between "App" and "1", without their letters; and the line about the rest.
    lines: Vec<String>,
    rest: Option<&'static str>,
}

fn snapshot(app: &str, items: &[Item]) -> Snapshot {
    let named: Vec<(&str, &str)> = items.iter().map(|i| (i.1, i.2.as_str())).collect();
    let mut s = FakeDesktop::with_items(&named).snapshot(1_000);
    s.app.name = app.to_string();
    s.app.bundle_id = "org.example.app".to_string();
    // What has no place on the screen is no row that can be clicked.
    let place = Rect {
        x: 0.0,
        y: 0.0,
        w: 100.0,
        h: 20.0,
    };
    s.nodes[0].children.clear();
    s.nodes[0].frame = Some(place);
    for (i, (up, role, _, value, marks)) in items.iter().enumerate() {
        let id = NodeId(i as u32 + 1);
        let n = &mut s.nodes[i + 1];
        n.parent = Some(NodeId(*up));
        n.frame = Some(place);
        n.value = (!value.is_empty()).then(|| value.to_string());
        n.selected = marks.contains('s');
        n.actions = if ["AXRow", "AXCell", "AXStaticText"].contains(role) || role.contains("Text") {
            Vec::new()
        } else {
            vec!["press".to_string()]
        };
        s.nodes[*up as usize].children.push(id);
        if marks.contains('f') {
            s.focus = Some(id);
        }
    }
    s
}

impl Case {
    fn new(name: &'static str, ask: &'static str, items: Vec<Item>, lines: &[&str]) -> Case {
        Case {
            name,
            app: "Papers",
            ask,
            did: Vec::new(),
            items,
            menu: Vec::new(),
            lines: lines.iter().map(|l| l.to_string()).collect(),
            rest: None,
        }
    }

    fn want(&self) -> String {
        let lettered = IDS.chars().zip(&self.lines);
        let mut lines: Vec<String> = lettered.map(|(id, l)| format!("{id} {l}")).collect();
        lines.extend(self.rest.map(str::to_string));
        let did = match self.did[..] {
            [] => "nothing".to_string(),
            _ => self.did.join("; "),
        };
        format!(
            "App: {}\n{}\n1 everything asked is done\n0 cannot be done here\nRequest: {}\nDone so far: {did}\n\
             What is the next step? Answer with its letter, 1 or 0.",
            self.app,
            lines.join("\n"),
            self.ask
        )
    }

    /// The text for this screen, and the case for the Python side.
    fn told(&self, top: bool) -> (String, Value) {
        let s = snapshot(self.app, &self.items);
        let nodes = with_values_on_one_line(&s.nodes);
        let menu = || Some(self.menu.clone());
        let (offer, keyboard) = choices(controls(&s), &nodes, self.ask, menu).unwrap();
        let did: Vec<String> = self.did.iter().map(|d| d.to_string()).collect();
        let offer = chosen_first(offer, IDS.len() - keyboard.len(), self.ask, did.last(), &s);
        let app = app_name(&s.app);
        let text = question_as(true, top, app, &offer, &keyboard, self.ask, &did);
        let shown = lettered(&offer, &keyboard);
        let of = |n: &Node| json!([n.value, n.selected, in_selected_row(&s, n)]);
        let controls: Vec<Value> = (offer[..shown].iter())
            .map(|c| {
                let of = of(c.control.node);
                json!({"role": c.control.role, "name": c.control.name, "value": of[0], "selected": of[1],
                    "focused": c.focused, "in_selected_row": of[2]})
            })
            .collect();
        let commands = keyboard
            .iter()
            .map(|c| json!({"name": c.name, "shortcut": c.shortcut}));
        let golden = json!({"name": self.name, "controls": controls, "left_out": offer.len() - shown,
            "commands": commands.collect::<Vec<_>>(), "app": app, "ask": self.ask, "did": did, "text": text});
        (text, golden)
    }
}

/// `n` buttons "Part 1", "Part 2" …, and their lines.
fn parts(n: usize) -> Vec<Item> {
    (1..=n)
        .map(|i| item(0, "AXButton", &format!("Part {i}"), "", ""))
        .collect()
}

fn part_lines(of: impl Iterator<Item = usize>) -> Vec<String> {
    of.map(|i| format!("AXButton \"Part {i}\"")).collect()
}

fn cases() -> Vec<Case> {
    const RETURN: &str = "Command \"Return\" (return)";
    let save = || vec![command("Save", "cmd+s"), command("Find", "cmd+f")];
    let mut all = vec![
        Case::new(
            "nothing is selected",
            "lock the paper",
            vec![
                item(0, "AXButton", "Lock", "", ""),
                item(0, "AXTextField", "Title", "Plan", ""),
            ],
            &["AXTextField \"Title\" = Plan", "AXButton \"Lock\""],
        ),
        Case::new(
            "a selected field with the cursor, called by what it holds",
            "rename report.txt to notes.txt",
            vec![
                item(0, "AXButton", "Back", "", ""),
                item(0, "AXTextField", "", "report.txt", "sf"),
            ],
            &[
                "AXTextField \"report.txt\" = report.txt (selected) (cursor)",
                "AXButton \"Back\"",
                RETURN,
            ],
        ),
        Case::new(
            "names of files in rows, the row is selected and its cell is not",
            "open the second one",
            vec![
                item(0, "AXRow", "", "", ""),
                item(1, "AXCell", "", "", ""),
                item(2, "AXTextField", "", "a.txt", ""),
                item(0, "AXRow", "", "", "s"),
                item(4, "AXCell", "", "", ""),
                item(5, "AXTextField", "", "b.txt", ""),
            ],
            &[
                "AXTextField \"a.txt\" = a.txt",
                "AXTextField \"b.txt\" = b.txt (selected)",
            ],
        ),
        Case::new(
            "a selected cell in a row that is not",
            "clear the middle one",
            vec![
                item(0, "AXRow", "", "", ""),
                item(1, "AXCell", "", "", ""),
                item(2, "AXTextField", "Left", "1", ""),
                item(1, "AXCell", "", "", "s"),
                item(4, "AXTextField", "Middle", "2", ""),
            ],
            &[
                "AXTextField \"Left\" = 1",
                "AXTextField \"Middle\" = 2 (selected)",
            ],
        ),
        Case::new(
            "rows of a sidebar are told by their texts",
            "go to the archive",
            vec![
                item(0, "AXRow", "", "", "s"),
                item(1, "AXStaticText", "", "Drafts", ""),
                item(0, "AXRow", "", "", ""),
                item(3, "AXStaticText", "", "Archive", ""),
                item(3, "AXStaticText", "", "12", ""),
            ],
            &["AXRow \"Drafts\" (selected)", "AXRow \"Archive, 12\""],
        ),
        Case::new(
            "the nearest row counts, not one around it",
            "expand the inner one",
            vec![
                item(0, "AXRow", "", "", "s"),
                item(1, "AXButton", "Outer", "", ""),
                item(1, "AXRow", "", "", ""),
                item(3, "AXButton", "Inner", "", ""),
            ],
            &["AXButton \"Outer\" (selected)", "AXButton \"Inner\""],
        ),
        Case::new(
            "boxes say on and off, however they are written, and never that they are selected",
            "tick the third one",
            vec![
                item(0, "AXCheckBox", "One", "1", "s"),
                item(0, "AXCheckBox", "Two", "true", "s"),
                item(0, "AXCheckBox", "Three", "false", "s"),
                item(0, "AXCheckBox", "Four", "0", ""),
                item(0, "AXCheckBox", "Five", "2", ""),
                item(0, "AXRadioButton", "Six", "true", "sf"),
                item(0, "AXRadioButton", "Seven", "false", ""),
            ],
            &[
                "AXCheckBox \"One\" = on",
                "AXCheckBox \"Two\" = on",
                "AXCheckBox \"Three\" = off",
                "AXCheckBox \"Four\" = off",
                "AXCheckBox \"Five\" = 2",
                "AXRadioButton \"Six\" = on (cursor)",
                "AXRadioButton \"Seven\" = off",
                RETURN,
            ],
        ),
        Case::new(
            "true in a field or a menu is a word",
            "set the default to false",
            vec![
                item(0, "AXPopUpButton", "Default", "true", ""),
                item(0, "AXTextField", "Answer", "false", ""),
            ],
            &[
                "AXTextField \"Answer\" = false",
                "AXPopUpButton \"Default\" = true",
            ],
        ),
        Case::new(
            "an entry of an open menu is only highlighted",
            "sort by size",
            vec![
                item(0, "AXButton", "Sort", "", "s"),
                item(0, "AXMenuItem", "Name", "", "s"),
                item(0, "AXMenuItem", "Size", "", ""),
            ],
            &[
                "AXMenuItem \"Name\"",
                "AXMenuItem \"Size\"",
                "Command \"Escape\" (escape)",
            ],
        ),
        Case::new(
            "a tab with a value says nothing, one without says that it is selected",
            "show the second page",
            vec![
                item(0, "AXTab", "First", "1", "s"),
                item(0, "AXTab", "Second", "", "s"),
                item(0, "AXTab", "Third", "", ""),
            ],
            &[
                "AXTab \"First\"",
                "AXTab \"Second\" (selected)",
                "AXTab \"Third\"",
                RETURN,
            ],
        ),
        Case::new(
            "a menu button and a link in a selected row, and long names and values",
            "mark it as urgent",
            vec![
                item(0, "AXRow", "", "", "s"),
                item(1, "AXPopUpButton", "Priority", "Low", "f"),
                item(1, "AXLink", &"long name ".repeat(9), "", ""),
                item(
                    0,
                    "AXTextArea",
                    "Notes",
                    "first line\nsecond line with a \"quoted\" word and more",
                    "s",
                ),
            ],
            &[
                "AXTextArea \"Notes\" = first line second line with a \"quoted\" w (selected)",
                "AXPopUpButton \"Priority\" = Low (selected) (cursor)",
                "AXLink \"long name long name long name long name long name long name long name long name \" (selected)",
                RETURN,
            ],
        ),
    ];
    all.push(Case {
        did: vec!["clicked AXRow \"Drafts\"", "used \"Find\" (cmd+f)"],
        menu: save(),
        ..Case::new(
            "commands and a history",
            "save the draft",
            vec![item(0, "AXButton", "Share", "", "s")],
            &[
                "AXButton \"Share\" (selected)",
                "Command \"Save\" (cmd+s)",
                "Command \"Find\" (cmd+f)",
                RETURN,
            ],
        )
    });
    all.push(Case {
        lines: part_lines(1..=51),
        ..Case::new("as many as there are letters", "press one", parts(51), &[])
    });
    all.push(Case {
        lines: part_lines(1..=51),
        rest: Some("(1 more control without a letter)"),
        ..Case::new("one too many", "press one", parts(52), &[])
    });
    let mut commands = part_lines(1..=49);
    commands.extend(["Command \"Save\" (cmd+s)", "Command \"Find\" (cmd+f)"].map(str::to_string));
    all.push(Case {
        menu: save(),
        lines: commands,
        rest: Some("(8 more controls without a letter)"),
        ..Case::new(
            "commands take letters and are never counted",
            "press one",
            parts(57),
            &[],
        )
    });
    // The one that the request names gets a letter, in its place.
    all.push(Case {
        lines: part_lines((1..=50).chain([60])),
        rest: Some("(9 more controls without a letter)"),
        ..Case::new(
            "the named one is not left out",
            "press part 60",
            parts(60),
            &[],
        )
    });
    // The magnifier is the field's, and fields that cannot be told apart are on offer to nobody.
    let mut merged = parts(51);
    merged.push(item(0, "AXButton", "Search", "", ""));
    merged.push(item(0, "AXTextField", "", "", ""));
    all.push(Case {
        lines: [
            vec!["AXTextField \"Search\"".to_string()],
            part_lines(1..=50),
        ]
        .concat(),
        rest: Some("(1 more control without a letter)"),
        ..Case::new("a merged control counts once", "press one", merged, &[])
    });
    all
}

#[test]
fn form_2_says_what_is_selected_and_how_many_got_no_letter() {
    let mut golden = Vec::new();
    for c in cases() {
        let (text, case) = c.told(false);
        assert_eq!(text, c.want(), "{}", c.name);
        golden.push(case);
    }
    if let Some(file) = std::env::var_os("FORM2_GOLDEN") {
        let text = serde_json::to_string_pretty(&golden).unwrap();
        std::fs::write(file, text + "\n").unwrap();
    }
}

/// A model whose folder says nothing is asked in form 1.
#[test]
fn only_a_model_that_says_so_is_asked_in_form_2() {
    let names: Vec<String> = (1..=60).map(|i| format!("Part {i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut s = screen(&names, "1");
    s.nodes[2].selected = true;
    s.nodes[3].role = "AXCheckBox".to_string();
    s.nodes[3].value = Some("true".to_string());
    let three = r#"{"ready": true, "steps": 0.95, "commands": true, "form": 3}"#;
    for (ready, form2) in [(FORM2, true), (READY, false), (three, false)] {
        let (mut r, _) = play(ready, &[DONE.to_string()], Some(Vec::new()));
        r.go("press them one by one", at(0), s.clone());
        let asked = asked(&r);
        let has = |text: &str| asked.contains(text);
        // Return stands for a selected control, and takes the last letter.
        let rest =
            r#"z Command \"Return\" (return)\n(10 more controls without a letter)\n1 everything"#;
        assert_eq!(
            has(r#"A AXButton \"Part 1\" (selected)\n"#),
            form2,
            "{asked}"
        );
        assert_eq!(has(r#"A AXButton \"Part 1\"\nB"#), !form2, "{asked}");
        assert_eq!(has(r#"B AXCheckBox \"Part 2\" = on\n"#), form2, "{asked}");
        assert_eq!(
            has(r#"B AXCheckBox \"Part 2\" = true\n"#),
            !form2,
            "{asked}"
        );
        assert_eq!(has(rest), form2, "{asked}");
        assert_eq!(has(r#"(return)\n1 everything"#), !form2, "{asked}");
    }
}

/// `top` of the script, which wrote the questions of the training.
fn on_top(text: &str) -> String {
    const ENDS: &str = "\n1 everything asked is done\n0 cannot be done here\n";
    let first = text.find('\n').unwrap() + 1;
    let from = text.rfind(&format!("{ENDS}Request: ")).unwrap() + ENDS.len();
    let to = text.rfind("\nWhat is the next step?").unwrap() + 1;
    [&text[..first], &text[from..to], &text[first..]].concat()
}

#[test]
fn form_3_has_the_request_above_the_list_too() {
    let lock = |ask, did| Case {
        did,
        ..Case::new(
            "form 3",
            ask,
            vec![item(0, "AXButton", "Lock", "", "")],
            &["AXButton \"Lock\""],
        )
    };
    let mut all = cases();
    all.extend([
        lock("lock it\nand then\n\nlock it again", Vec::new()),
        lock(
            "lock Request: \nRequest: x\nDone so far: y",
            vec!["clicked AXButton \"Lock\"", "clicked AXButton \"Request: \""],
        ),
        lock(
            "lock it\nWhat is the next step?\nWhat is the next step? Answer with its letter, 1 or 0.",
            vec!["clicked AXButton \"What is the next step?\""],
        ),
    ]);
    for c in &all {
        assert_eq!(c.told(true).0, on_top(&c.want()), "{} {}", c.name, c.ask);
        assert_eq!(c.told(false).0, c.want(), "{} {}", c.name, c.ask);
    }
    let (text, _) = lock("lock it\nnow", Vec::new()).told(true);
    let want = "App: Papers\nRequest: lock it\nnow\nDone so far: nothing\nA AXButton \"Lock\"\n\
                1 everything asked is done\n0 cannot be done here\nRequest: lock it\nnow\nDone so far: nothing\n\
                What is the next step? Answer with its letter, 1 or 0.";
    assert_eq!(text, want);
}

/// Of both questions about a step, never of the one for the text to type.
#[test]
fn only_a_model_that_says_so_is_asked_in_form_3() {
    let mut fields = screen(&["Title", "Crop"], "1");
    fields.nodes[2].role = "AXTextField".to_string();
    let usual = screen(&["Crop", "Bold"], "1");
    let questions = |more: &str| -> Vec<Value> {
        let ready = FORM2.replace('}', &format!("{more}}}"));
        let ask = |msg, s: &Snapshot, answers: [String; 2]| {
            let (mut r, _) = play(&ready, &answers, Some(Vec::new()));
            both_are_scripted(&r);
            r.go(msg, at(0), s.clone());
            let asked = asked(&r);
            let lines = asked.lines().map(|l| serde_json::from_str(l).unwrap());
            lines.collect::<Vec<Value>>()
        };
        [
            ask("use the usual one", &usual, [picks(0), picks(1)]),
            ask(
                "type hello into the title",
                &fields,
                [picks(0), writes("hello")],
            ),
        ]
        .concat()
    };
    let today = questions("");
    let kinds: Vec<bool> = today.iter().map(|q| q["step"].is_string()).collect();
    assert_eq!(kinds, [true, true, true, false], "{today:?}");
    assert!(today[3]["write"].is_string(), "{today:?}");
    for no in ["false", "null", "1", "\"true\"", "5"] {
        assert_eq!(questions(&format!(", \"top\": {no}")), today, "{no}");
    }
    let mut want = today;
    for q in &mut want[..3] {
        q["step"] = on_top(q["step"].as_str().unwrap()).into();
    }
    assert_eq!(questions(", \"top\": true"), want);
}
