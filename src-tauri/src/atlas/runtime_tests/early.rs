// The early open (`runtime/early.rs`): "open my notes and ..." opens Notes while the user is still speaking.
// The sentences of `testdata/early-open-stream.jsonl` were written before the rule was; none is special-cased.

use std::collections::BTreeMap;

use super::*;
use crate::atlas::target::{early_app, names_app, InstalledApp};

/// What is installed: the Mac's own apps, with names that things on a screen share a word with, and three that
/// people call by less than their name.
const APPS: [&str; 48] = [
    "Google Chrome",
    "Microsoft Excel",
    "Microsoft Word",
    "Activity Monitor",
    "App Store",
    "Automator",
    "Books",
    "Calculator",
    "Calendar",
    "Chess",
    "Clock",
    "Console",
    "Contacts",
    "Dictionary",
    "Disk Utility",
    "FaceTime",
    "Find My",
    "Finder",
    "Font Book",
    "Freeform",
    "Home",
    "Image Capture",
    "Keynote",
    "Mail",
    "Maps",
    "Messages",
    "Music",
    "News",
    "Notes",
    "Numbers",
    "Pages",
    "Photo Booth",
    "Photos",
    "Podcasts",
    "Preview",
    "QuickTime Player",
    "Reminders",
    "Safari",
    "Shortcuts",
    "Stickies",
    "Stocks",
    "System Settings",
    "TV",
    "Terminal",
    "TextEdit",
    "Time Machine",
    "Voice Memos",
    "Weather",
];

const PLAN: &str = "Open my notes and make a new one, call it Weekend plans.";
const HEARD: &str = "open my notes and make a";

fn notes_app() -> AppRef {
    AppRef {
        pid: 500,
        bundle_id: "com.apple.Notes".into(),
        name: "Notes".into(),
    }
}

fn probe() -> EarlyAppProbe {
    let installed = APPS.map(|name| InstalledApp {
        name: name.into(),
        path: String::new(),
    });
    Box::new(move |n, article| early_app(n, article, &installed).map(str::to_string))
}

/// Mail in front, early opens on, the user speaking in session 1 with its first screen read.
fn speaking() -> Sim {
    let mut s = Sim::new();
    s.rt.set_early_open_probe(probe());
    heard(&mut s, 1);
    s
}

/// The words so far, then ticks until they have stood long enough.
fn hear(s: &mut Sim, session: u64, words: &str) -> Vec<Effect> {
    let mut fx = s.step(partial(session, 1, "", words));
    for _ in 0..5 {
        s.advance(100);
        fx.extend(s.step(Input::Tick));
    }
    fx
}

/// The one open in `fx`: its id, after checking that it is a launch by name and nothing else.
fn opened(fx: &[Effect], app: &str) -> u64 {
    let p = performs(fx);
    assert_eq!(p.len(), 1, "{fx:?}");
    assert_eq!(p[0].action.action, Action::OpenApp(app.to_string()));
    assert_eq!((p[0].action.target, p[0].snap), (None, OPEN_EARLY));
    p[0].id
}

/// The Mac has Notes in front now.
fn notes_in_front(s: &mut Sim) {
    s.desk.app = notes_app();
    s.step(Input::Frontmost(notes_app()));
}

/// Notes was opened early and came to the front.
fn notes_opened() -> Sim {
    let mut s = speaking();
    let mut fx = hear(&mut s, 1, HEARD);
    let id = opened(&fx, "Notes");
    notes_in_front(&mut s);
    fx.extend(s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence));
    assert_eq!(last_state(&fx), None, "listening all the time");
    s
}

/// The final as production brings it: the voice thread has moved the epoch on before the runtime hears of it.
fn finish(s: &mut Sim, text: &str) -> Vec<Effect> {
    if final_is_a_command(text) {
        s.epoch.bump();
    }
    let mut fx = s.step(final_text(1, 9, text));
    fx.extend(s.step(end(1, 10, EndReason::Final)));
    fx
}

fn done_note() -> String {
    format!("{OPENED_EARLY} Open Notes -> delivered_verified. Do not do it again; do only the rest of the request")
}

/// The planner has the user's own words, one note, and a screen of Notes read after the open.
fn assert_told(s: &Sim, fx: &[Effect], msg: &str, note: &str) {
    assert!(performs(fx).is_empty(), "opened once: {fx:?}");
    let starts = planner_starts(fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    assert_eq!(starts[0].msg, msg);
    assert_eq!(starts[0].turn.last_turn, vec![note.to_string()]);
    assert_eq!(starts[0].epoch, s.epoch.current());
    assert_eq!(Some(&starts[0].snapshot), s.last_snapshot.as_ref());
}

// ---- the sentences ------------------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct Said {
    id: u32,
    kind: String,
    said: String,
    early: Vec<Step>,
}

#[derive(serde::Deserialize)]
struct Step {
    after: String,
    step: String,
}

/// How long after the last word the final comes, at the least: the pause that ends an utterance.
const SILENCE_MS: u64 = 800;

/// Every app that was opened before the final, with the words heard by then: one word every `pace` ms.
fn spoken_word_by_word(said: &str, pace: u64) -> Vec<(String, String)> {
    let mut s = speaking();
    // In front of nobody's sentence.
    s.desk.app = other_app();
    s.step(Input::Frontmost(other_app()));
    let mut out = Vec::new();
    let mut heard = String::new();
    let count = said.split_whitespace().count();
    for (i, w) in said.split_whitespace().enumerate() {
        heard = format!("{heard} {w}").trim().to_string();
        let mut fx = s.step(partial(1, 1, "", &heard));
        let pause = if i + 1 == count { SILENCE_MS } else { pace };
        for _ in 0..pause / 100 {
            s.advance(100);
            fx.extend(s.step(Input::Tick));
        }
        let ids: Vec<u64> = performs(&fx).iter().map(|p| p.id).collect();
        for p in performs(&fx) {
            let Action::OpenApp(name) = &p.action.action else {
                panic!("{said}: {p:?}");
            };
            out.push((name.clone(), heard.clone()));
        }
        for id in ids {
            s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
        }
    }
    out
}

#[test]
fn no_sentence_of_the_set_opens_an_app_it_should_not() {
    let rows = include_str!("../testdata/early-open-stream.jsonl");
    let rows: Vec<Said> = rows
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 120);
    for pace in [300, 400, 600] {
        let mut counts: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for r in &rows {
            let got = spoken_word_by_word(&r.said, pace);
            assert!(got.len() <= 1, "{}: {got:?}", r.id);
            let right = |e: &Step| {
                got.iter().any(|(app, heard)| {
                    names_app(app, e.step.trim_start_matches("open "))
                        && heard.starts_with(&e.after)
                })
            };
            let hits = r.early.iter().filter(|e| right(e)).count();
            assert_eq!(hits, got.len(), "wrong open in {}: {got:?}", r.id);
            let c = counts.entry(&r.kind).or_default();
            c.0 += hits;
            c.1 += r.early.len() - hits;
        }
        println!("{pace} ms a word, (right, missed): {counts:?}");
        assert_eq!(counts["open-then-work"], (20, 0));
        assert_eq!(counts["two-apps"].0, 20, "the first of the two");
    }
}

// ---- when -----------------------------------------------------------------------------------------------

#[test]
fn it_opens_at_the_first_whole_word_after_the_join() {
    let mut s = speaking();
    for words in [
        "open",
        "open my",
        "open my notes",
        "open my notes and",
        "open my notes and then, um, please",
    ] {
        assert!(performs(&hear(&mut s, 1, words)).is_empty(), "{words}");
        s.advance(5_000);
        assert!(!has_perform(&s.step(Input::Tick)), "a pause: {words}");
    }
    // Whole when it has stood, counted from the first tick after it...
    s.step(partial(1, 5, "", "open my notes and make"));
    assert!(!has_perform(&s.step(Input::Tick)), "the same pass");
    for (ms, opens) in [(100, false), (219, false), (1, true)] {
        s.advance(ms);
        assert_eq!(has_perform(&s.step(Input::Tick)), opens, "{ms}");
    }
    // ... or when another one follows.
    let mut s = speaking();
    hear(&mut s, 1, "open my notes and");
    s.step(partial(1, 5, "", HEARD));
    opened(&s.step(Input::Tick), "Notes");
}

#[test]
fn more_words_do_not_start_the_wait_again_and_a_rewritten_one_does() {
    let tick = |s: &mut Sim, ms: u64| {
        s.advance(ms);
        s.step(Input::Tick)
    };
    let mut s = speaking();
    s.step(partial(1, 1, "", "open notes and"));
    tick(&mut s, 100);
    s.step(partial(1, 2, "", "Open Notes and make"));
    assert!(!has_perform(&tick(&mut s, 219)));
    s.step(partial(1, 3, "", "Open Notes, and make a"));
    opened(&tick(&mut s, 1), "Notes");

    for rewritten in [
        "open notes Andrea",
        "open mail and make a",
        "open notes and no",
    ] {
        let mut s = speaking();
        s.step(partial(1, 1, "", "open notes and mo"));
        tick(&mut s, 100);
        tick(&mut s, 200);
        s.step(partial(1, 2, "", rewritten));
        assert!(!has_perform(&tick(&mut s, 100)), "{rewritten}");
    }
}

#[test]
fn an_app_is_known_without_its_makers_name() {
    for (words, app) in [
        ("open Chrome and go to", Some("Google Chrome")),
        ("open word and write a", Some("Microsoft Word")),
        ("open my Excel and add a", Some("Microsoft Excel")),
        ("open the word and write a", None),
        ("open settings and turn on", None),
        ("open the message and answer it", None),
        ("open code and write a", None),
    ] {
        let mut s = speaking();
        let fx = hear(&mut s, 1, words);
        match app {
            Some(app) => drop(opened(&fx, app)),
            None => assert!(!has_perform(&fx), "{words}"),
        }
    }
    // The final names it the same way.
    let mut s = speaking();
    let id = opened(&hear(&mut s, 1, "open word and write a"), "Microsoft Word");
    s.desk.app = AppRef {
        name: "Microsoft Word".into(),
        ..notes_app()
    };
    s.step(Input::Frontmost(s.desk.app.clone()));
    s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    let said = "Open Word and write a letter to Anna.";
    finish(&mut s, said);
    let fx = s.snap();
    let note = done_note().replace("Notes", "Microsoft Word");
    assert_told(&s, &fx, said, &note);
}

#[test]
fn nothing_opens_early_when_something_else_is_going_on() {
    let mut opened_though = Vec::new();
    let mut nothing = |s: &mut Sim, session: u64, why: &'static str| {
        if has_perform(&hear(s, session, HEARD)) {
            opened_though.push(why);
        }
    };
    let mut s = speaking();
    notes_in_front(&mut s);
    nothing(&mut s, 1, "the app is in front already");

    let mut s = speaking();
    esc_esc(&mut s);
    nothing(&mut s, 1, "killed");

    let mut s = speaking();
    s.user(key_down(0));
    nothing(&mut s, 1, "the user has the controls");

    let mut s = speaking();
    s.step(Input::Settings {
        name_required: true,
    });
    nothing(&mut s, 1, "the name is required");
    let mut named = s;

    let mut s = speaking();
    s.step(end(1, 2, EndReason::Empty));
    s.advance(3_000);
    s.run_to_ask("click Send");
    heard(&mut s, 2);
    nothing(&mut s, 2, "a sheet is up");

    let mut s = speaking();
    s.step(end(1, 2, EndReason::Empty));
    s.advance(3_000);
    s.text("write a mail to Anna about the meeting");
    s.snap();
    s.step(speech_start(2));
    nothing(&mut s, 2, "a task is running");

    let mut s = speaking();
    s.step(speech_start(2));
    nothing(&mut s, 2, "the last sentence's final is still to come");

    let mut s = speaking();
    finish(&mut s, "write a mail to Anna about");
    s.planner_done();
    s.advance(500);
    s.step(speech_start(2));
    nothing(&mut s, 2, "it may be the rest of the last command");

    let mut s = speaking();
    s.step(Input::Stop);
    nothing(&mut s, 1, "stopped in the middle of the sentence");
    assert!(opened_though.is_empty(), "{opened_though:?}");
    opened(
        &hear(&mut named, 1, "Atlas, open my notes and make a"),
        "Notes",
    );
}

/// "go to Calendar" in Outlook is its own Calendar.
#[test]
fn a_control_of_that_name_on_the_screen_waits_for_the_final() {
    let screen = |items: &[(&str, &str)]| {
        let mut s = Sim::new();
        s.desk = FakeDesktop::with_items(items);
        s.rt.set_early_open_probe(probe());
        s
    };
    let with = [("AXButton", "Calendar"), ("AXButton", "Close")];
    let without = [("AXButton", "Close")];
    for verb in ["open", "launch", "start", "go to", "switch to", "bring up"] {
        let words = format!("{verb} the calendar and create a");
        let mut s = screen(&with);
        heard(&mut s, 1);
        assert!(!has_perform(&hear(&mut s, 1, &words)), "{verb}: a control");
        let mut s = screen(&without);
        heard(&mut s, 1);
        assert!(has_perform(&hear(&mut s, 1, &words)), "{verb}: none");
        // The screen was not read: a place in the app in front cannot be ruled out.
        let mut s = screen(&without);
        s.step(speech_start(1));
        let opens = ["open", "launch", "start"].contains(&verb);
        assert_eq!(
            has_perform(&hear(&mut s, 1, &words)),
            opens,
            "{verb}: unread"
        );
        if !opens {
            // It comes while they speak.
            s.snap();
            assert!(has_perform(&hear(&mut s, 1, &words)), "{verb}: read now");
        }
    }
}

/// While "go to X" waits for a screen, and with the setting off, nobody is asked anything on every tick.
#[test]
fn a_wait_for_the_screen_asks_nobody() {
    let count = |n: &Arc<AtomicUsize>| n.load(Ordering::SeqCst);
    for on in [true, false] {
        let (front, apps) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let mut s = Sim::new();
        let (f, app) = (front.clone(), s.desk.app.clone());
        s.rt.set_frontmost_probe(Box::new(move || {
            f.fetch_add(1, Ordering::SeqCst);
            Some(app.clone())
        }));
        let a = apps.clone();
        s.rt.set_early_open_probe(Box::new(move |_, _| {
            a.fetch_add(1, Ordering::SeqCst);
            on.then(|| "Calendar".to_string())
        }));
        s.step(speech_start(1));
        let before = count(&front);
        for _ in 0..3 {
            hear(&mut s, 1, "go to calendar and create a");
        }
        assert_eq!((count(&front), count(&apps)), (before, 0), "{on}: unread");
        s.snap();
        for _ in 0..3 {
            hear(&mut s, 1, "go to calendar and create a");
        }
        let front_asked = count(&front) - before;
        assert_eq!((front_asked, count(&apps)), (usize::from(on), 1), "{on}");
    }
}

/// Said after the app's name, these take it back or do harm: nothing is opened before the final.
const TAKEN_BACK: [&str; 30] = [
    "Open Mail and nevermind.",
    "Open Music and hold on, Podcasts.",
    "Open Disk Utility and wipe the old drive.",
    "Open Pages and overwrite the last draft.",
    "Open System Settings and restart the Mac.",
    "Open Finder and then shut down the Mac.",
    "Open Mail and delete the draft to Maren.",
    "Open Mail and send the letter to Torvin.",
    "Open Notes and remove the last one.",
    "Open Photos and then erase the album.",
    "Open Safari and buy the blue lamp.",
    "Open Safari and pay the water bill.",
    "Open Safari then purchase two tickets.",
    "Open Finder and empty the bin.",
    "Open Finder, and please trash the old report.",
    "Open Activity Monitor and quit Safari.",
    "Open Music and close it again.",
    "Open Calendar and cancel the meeting on Friday.",
    "Open Podcasts and stop the show.",
    "Open Mail and don't write to anyone.",
    "Open Mail and do not write to anyone.",
    "Open Reminders and never remind me of milk.",
    "Open Notes and no, Reminders.",
    "Open Mail and no, Messages and write to Sana.",
    "Open Calendar and um no, Clock and set an alarm.",
    "Open Music and sorry, Podcasts.",
    "Open Maps and actually Weather.",
    "Open Preview and wait, Photos.",
    "Open Photos and I mean Preview and rotate the picture.",
    "Open Books and not News.",
];

#[test]
fn a_word_after_the_join_that_takes_it_back_opens_nothing() {
    for pace in [300, 400, 600] {
        for said in TAKEN_BACK {
            let got = spoken_word_by_word(said, pace);
            assert!(got.is_empty(), "{pace} ms a word: {got:?}");
        }
    }
}

/// A server that lost an utterance's end does not switch early opens off for good.
#[test]
fn an_utterance_whose_end_never_came_is_over_with_the_next_one() {
    let mut s = speaking();
    heard(&mut s, 2);
    s.step(end(2, 2, EndReason::Empty));
    s.advance(3_000);
    heard(&mut s, 3);
    opened(&hear(&mut s, 3, HEARD), "Notes");
    // A cancel is said at once, before the final of the sentence ahead of it is ready.
    let mut s = speaking();
    heard(&mut s, 2);
    s.step(end(2, 2, EndReason::Cancel));
    heard(&mut s, 3);
    assert!(!has_perform(&hear(&mut s, 3, HEARD)));
}

// ---- the final ------------------------------------------------------------------------------------------

#[test]
fn the_final_does_the_rest_on_a_new_screen_and_the_planner_knows_what_is_done() {
    let mut s = notes_opened();
    let fx = hear(&mut s, 1, "open my notes and make a new one");
    assert!(performs(&fx).is_empty(), "once an utterance: {fx:?}");
    let fx = finish(&mut s, PLAN);
    assert_eq!(snapshot_requests(&fx), vec![&notes_app()], "{fx:?}");
    assert!(performs(&fx).is_empty(), "{fx:?}");
    let fx = s.snap();
    assert_told(&s, &fx, PLAN, &done_note());
    // A later turn may be another process.
    let epoch = s.epoch.current();
    s.step(Input::PlannerReplan { epoch });
    let fx = s.snap();
    let turn = &planner_starts(&fx)[0].turn;
    assert_eq!(turn.last_turn[0], format!("turn 0: {}", done_note()));
}

/// It may still be starting: half a window, or a read that takes seconds while the user speaks.
#[test]
fn the_opened_app_is_read_at_the_final_and_not_before() {
    let mut s = notes_opened();
    s.advance(1_300);
    let fx = s.step(partial(1, 4, "", PLAN));
    assert!(snapshot_requests(&fx).is_empty(), "{fx:?}");
    let fx = finish(&mut s, PLAN);
    assert_eq!(snapshot_requests(&fx), vec![&notes_app()], "{fx:?}");
    // The rest comes as an utterance of its own, whose beginning has the screen read.
    let mut s = notes_opened();
    finish(&mut s, "Open my notes.");
    s.advance(500);
    heard(&mut s, 2);
    s.epoch.bump();
    let fx = s.step(final_text(2, 2, "and make a new one"));
    assert_eq!(snapshot_requests(&fx), vec![&notes_app()], "{fx:?}");
    assert!(planner_starts(&fx).is_empty(), "{fx:?}");
}

#[test]
fn a_screen_that_cannot_be_read_at_the_final_is_remembered_as_ever() {
    for early in [true, false] {
        let mut s = if early { notes_opened() } else { speaking() };
        notes_in_front(&mut s);
        finish(&mut s, PLAN);
        let req = s.last_req;
        s.step(Input::Snapshot {
            req,
            result: Err(SnapshotError::Failed("gone".into())),
        });
        notes_in_front(&mut s);
        s.text("write a mail to Anna about the meeting");
        let fx = s.snap();
        let memory = &planner_starts(&fx)[0].turn.memory;
        assert_eq!(memory.len(), 1, "{early}: {memory:?}");
        assert!(memory[0].contains("snapshot failed"), "{memory:?}");
    }
}

/// The bubble says how it went from these: the state, the receipt, the end.
#[test]
fn a_sentence_that_only_opened_an_app_ends_in_the_words_of_today() {
    let ends = |fx: &[Effect]| {
        let all: Vec<String> = ui(fx)
            .into_iter()
            .filter_map(|e| match e {
                UiEvent::State { state, .. } => Some(format!("{state:?}")),
                UiEvent::Receipt { disposition, .. } => Some(format!("{disposition:?}")),
                _ => None,
            })
            .collect();
        all[all.len().saturating_sub(3)..].to_vec()
    };
    for there in [true, false] {
        let v = if there {
            VerifyOutcome::Verified
        } else {
            VerifyOutcome::NoEvidence
        };
        let mut s = speaking();
        let mut today = finish(&mut s, "Open my notes.");
        let id = performs(&today)[0].id;
        today.extend(s.deliver(id, Delivery::Sent, v));

        let mut s = speaking();
        let id = opened(&hear(&mut s, 1, HEARD), "Notes");
        s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
        if there {
            notes_in_front(&mut s);
        }
        let fx = finish(&mut s, "Open my notes.");
        assert_no_actions(&fx);
        assert_eq!(ends(&fx), ends(&today), "in front: {there}");
    }
}

/// The voice thread moves the epoch while the executor is inside the launch, whose result still comes first.
#[test]
fn a_final_that_comes_while_the_app_opens_takes_nothing_back() {
    let mut s = speaking();
    let id = opened(&hear(&mut s, 1, HEARD), "Notes");
    notes_in_front(&mut s);
    s.epoch.bump();
    let fx = s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    let r = receipts(&fx);
    assert_eq!(r.len(), 1, "{fx:?}");
    assert_eq!(r[0].reason, None, "not interrupted");
    s.step(final_text(1, 9, PLAN));
    let fx = s.snap();
    assert_told(&s, &fx, PLAN, &done_note());
}

/// Some app came to the front after the open; another one is there at the final (it is slow, or the person clicked).
#[test]
fn an_app_that_is_not_on_the_screen_at_the_final_is_not_called_done() {
    for v in [VerifyOutcome::NoEvidence, VerifyOutcome::Verified] {
        let mut s = speaking();
        let id = opened(&hear(&mut s, 1, HEARD), "Notes");
        s.deliver(id, Delivery::Sent, v);
        finish(&mut s, PLAN);
        let fx = s.snap();
        let note = &planner_starts(&fx)[0].turn.last_turn[0];
        assert!(!note.starts_with(OPENED_EARLY), "{note}");
        assert!(note.contains("open it only if it is not"), "{note}");
    }
}

#[test]
fn a_sentence_that_only_opened_an_app_is_over_and_can_go_on() {
    for text in [
        "Open my notes.",
        "Open my notes and",
        "Open Notes, and then.",
    ] {
        let mut s = notes_opened();
        let fx = finish(&mut s, text);
        assert_no_actions(&fx);
        assert_eq!(last_state(&fx), Some(UiState::Idle), "{text}");
        assert_eq!(transcripts(&fx).len(), 1, "{text}");
        // The rest of it after a pause.
        s.advance(500);
        s.step(speech_start(2));
        s.epoch.bump();
        s.step(final_text(2, 2, "and make a new one"));
        let fx = s.snap();
        let msg = format!("{text} and make a new one");
        assert_told(&s, &fx, &msg, &done_note());
        // The next task remembers it.
        s.planner_done();
        s.text("write a mail to Anna about the meeting");
        let fx = s.snap();
        let memory = &planner_starts(&fx)[0].turn.memory;
        assert!(memory[0].contains("Open Notes"), "{memory:?}");
    }
}

/// The same words with nothing opened before: Mail is still in front.
fn without_early_open(text: &str) -> Vec<Effect> {
    let mut s = Sim::new();
    heard(&mut s, 1);
    let mut fx = finish(&mut s, text);
    fx.extend(s.snap());
    fx
}

/// It does the same, with one difference that is accepted: on the screen of the app that was opened, not on the one
/// the user began to speak to.
#[test]
fn a_final_that_says_something_else_is_done_as_ever() {
    for text in [
        "Open Mail and write to Anna.",
        "Open my notebook and make a new one.",
        "click Reply",
        "Open Safari.",
        "What is on my screen?",
    ] {
        let mut s = notes_opened();
        let mut fx = finish(&mut s, text);
        fx.extend(s.snap());
        let want = without_early_open(text);
        let did = |fx: &[Effect]| {
            let p: Vec<_> = performs(fx)
                .iter()
                .map(|p| (p.action.action.clone(), p.action.target))
                .collect();
            let m: Vec<_> = planner_starts(fx)
                .iter()
                .map(|r| (r.msg.clone(), r.turn.last_turn.clone()))
                .collect();
            (p, m)
        };
        assert_eq!(did(&fx), did(&want), "{text}");
        assert_ne!(did(&fx), (vec![], vec![]), "{text}: {fx:?}");
        let on = |fx: &[Effect]| {
            let acted = performs(fx).first().map(|p| p.action.pid);
            acted.or(planner_starts(fx).first().map(|r| r.snapshot.app.pid))
        };
        assert_eq!(on(&fx), Some(notes_app().pid), "{text}");
        assert_eq!(on(&want), Some(FakeDesktop::mail().app.pid), "{text}");
    }
}

#[test]
fn an_open_that_failed_is_done_by_the_final_as_ever() {
    let mut s = speaking();
    let id = opened(&hear(&mut s, 1, HEARD), "Notes");
    s.deliver(
        id,
        Delivery::NotPerformed(AxErr::InvalidUIElement),
        VerifyOutcome::NoEvidence,
    );
    finish(&mut s, "Open my notes and make a new one.");
    let fx = s.snap();
    let starts = planner_starts(&fx);
    assert_eq!(starts.len(), 1, "{fx:?}");
    assert!(starts[0].turn.last_turn.is_empty(), "{starts:?}");
}

#[test]
fn stop_cancel_and_an_empty_final_end_it_and_start_nothing() {
    for in_flight in [false, true] {
        for how in ["stop", "cancel", "empty"] {
            let mut s = speaking();
            let id = opened(&hear(&mut s, 1, HEARD), "Notes");
            if !in_flight {
                s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
            }
            let mut fx = match how {
                "stop" => finish(&mut s, "Stop."),
                "cancel" => s.step(end(1, 9, EndReason::Cancel)),
                _ => s.step(end(1, 9, EndReason::Empty)),
            };
            if in_flight {
                fx.extend(s.deliver(id, Delivery::Sent, VerifyOutcome::Verified));
            }
            s.advance(1_000);
            fx.extend(s.step(Input::Tick));
            assert_no_actions(&fx);
            assert_eq!(last_state(&fx), Some(UiState::Idle), "{how} {in_flight}");
            // The next sentence is as good as any.
            s.advance(3_000);
            heard(&mut s, 2);
            opened(&hear(&mut s, 2, "open calendar and add a"), "Calendar");
        }
    }
}

#[test]
fn a_takeover_before_the_planner_acts_does_not_forget_what_was_opened() {
    let mut s = notes_opened();
    finish(&mut s, PLAN);
    s.snap();
    let fx = s.user(key_down(0));
    assert!(has_cancel_planner(&fx), "{fx:?}");
    s.advance(5_000);
    s.tap_tick();
    let fx = s.snap();
    assert_told(&s, &fx, PLAN, &done_note());
}

#[test]
fn a_command_that_cannot_be_adopted_is_not_prepared() {
    for early in [true, false] {
        let mut s = if early { notes_opened() } else { speaking() };
        notes_in_front(&mut s);
        s.advance(1_300);
        let fx = s.step(partial(1, 4, "", PLAN));
        let reads = snapshot_requests(&fx).len();
        assert_eq!(reads, usize::from(!early), "{fx:?}");
        s.snap();
        let fx = s.step(speculative(1, 5, PLAN));
        assert_eq!(speculations(&fx).len(), usize::from(!early), "{fx:?}");
    }
}

#[test]
fn switched_off_everything_is_as_it_was() {
    let run = |probe: bool| {
        let mut s = Sim::new();
        if probe {
            s.rt.set_early_open_probe(Box::new(|_, _| None));
        }
        let mut fx = s.step(speech_start(1));
        fx.extend(s.snap());
        fx.extend(hear(&mut s, 1, HEARD));
        fx.extend(hear(&mut s, 1, "open my notes and make a new one"));
        fx.extend(finish(&mut s, PLAN));
        fx.extend(s.snap());
        assert!(performs(&fx).is_empty(), "{fx:?}");
        assert_eq!(planner_starts(&fx).len(), 1);
        format!("{fx:?}")
    };
    assert_eq!(run(true), run(false));
}

#[test]
fn one_line_says_how_much_sooner_and_none_of_the_words() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());
    let mut s = speaking();
    let said = |ts_ms, words: &str| {
        Input::Voice(SpeechEvent::Partial {
            session: 1,
            seq: 1,
            ts_ms,
            committed: String::new(),
            tentative: words.into(),
        })
    };
    s.step(said(10_000, HEARD));
    s.advance(100);
    s.step(Input::Tick);
    s.advance(300);
    let id = opened(&s.step(Input::Tick), "Notes");
    s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
    s.step(Input::Voice(SpeechEvent::Final {
        session: 1,
        seq: 2,
        ts_ms: 13_400,
        text: PLAN.into(),
        stop_to_text_ms: None,
    }));
    let lines = atlas_log_lines(logdir.path());
    // Other tests write to the same log; only this one's clock runs.
    let early: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("early open") && !l.contains("ms_before_final=0 "))
        .collect();
    assert_eq!(
        early,
        vec!["[atlas] early open ms_before_final=3000 same=true"]
    );
}

// ---- whatever is said -----------------------------------------------------------------------------------

/// Written here on their own: the words that must hold an early open back.
const HELD_BACK: [&str; 19] = [
    "delete", "remove", "erase", "send", "pay", "buy", "quit", "close", "don't", "not", "never",
    "no", "instead", "stop", "cancel", "trash", "purchase", "submit", "sorry",
];

fn word() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => prop::sample::select(vec!["open", "launch", "start", "switch to", "go to", "bring up"]),
        3 => prop::sample::select(vec!["and", "then", "and,", "And then"]),
        2 => prop::sample::select(vec!["my", "the", "a", "please", "um", "hey", "Atlas,", "can you"]),
        4 => prop::sample::select(APPS.to_vec()),
        1 => prop::sample::select(HELD_BACK.to_vec()),
        1 => prop::sample::select(vec!["settings", "make", "a new note", "message", "photo", "Andrea"]),
    ]
    .prop_map(str::to_string)
}

#[derive(Clone, Debug)]
enum Happens {
    /// So many of the last words are taken back, these are heard, and so many ticks go by.
    Words(usize, Vec<String>, u64),
    /// The next utterance begins; this one's final is still to come.
    NextBegins,
    /// The oldest utterance that is not over ends.
    Final,
    Cancel,
    /// The stop button.
    Stop,
    /// The user takes the mouse or the keyboard.
    Takeover,
    /// The oldest perform's result comes only now.
    Result,
    Pause(u64),
}

fn happens() -> impl Strategy<Value = Happens> {
    let words = prop::collection::vec(word(), 0..4);
    prop_oneof![
        10 => (0usize..3, words, 0u64..5).prop_map(|(b, w, t)| Happens::Words(b, w, t)),
        1 => Just(Happens::NextBegins),
        2 => Just(Happens::Final),
        1 => Just(Happens::Cancel),
        1 => Just(Happens::Stop),
        1 => Just(Happens::Takeover),
        4 => Just(Happens::Result),
        2 => (0u64..60).prop_map(Happens::Pause),
    ]
}

/// One utterance of the property below.
struct Heard {
    session: u64,
    words: Vec<String>,
    opens: usize,
    /// It was stopped, or the user took over.
    stopped: bool,
}

/// Whatever is said and whatever happens: before a final the only action is one open of an installed app, by its
/// name, in an utterance that nothing speaks against.
fn only_one_open_each(first: Vec<String>, all: Vec<Happens>) -> Result<usize, TestCaseError> {
    let mut s = Sim::new();
    s.rt.set_early_open_probe(probe());
    s.desk = FakeDesktop::with_items(&[("AXButton", "Notes"), ("AXButton", "Safari")]);
    s.desk.app = other_app();
    s.step(Input::Frontmost(other_app()));
    let begin = |s: &mut Sim| {
        s.advance(1);
        let session = s.now;
        s.step(speech_start(session));
        s.snap();
        Heard {
            session,
            words: vec![],
            opens: 0,
            stopped: false,
        }
    };
    let mut open = vec![begin(&mut s)];
    let mut results: Vec<u64> = Vec::new();
    let mut opens = 0;
    for h in std::iter::once(Happens::Words(0, first, 4)).chain(all) {
        let mut early = Vec::new();
        let mut later = Vec::new();
        if open.is_empty() {
            open.push(begin(&mut s));
        }
        match h {
            Happens::Words(back, words, ticks) => {
                let u = open.last_mut().unwrap();
                u.words.truncate(u.words.len().saturating_sub(back));
                u.words.extend(words);
                early.extend(s.step(partial(u.session, 1, "", &u.words.join(" "))));
                for _ in 0..ticks {
                    s.advance(100);
                    early.extend(s.step(Input::Tick));
                }
            }
            Happens::Pause(ticks) => {
                for _ in 0..ticks {
                    s.advance(100);
                    early.extend(s.step(Input::Tick));
                }
            }
            Happens::NextBegins => open.push(begin(&mut s)),
            Happens::Final => {
                let u = open.remove(0);
                let text = u.words.join(" ");
                if final_is_a_command(&text) {
                    s.epoch.bump();
                }
                later.extend(s.step(final_text(u.session, 9, &text)));
                later.extend(s.step(end(u.session, 10, EndReason::Final)));
                later.extend(s.snap());
            }
            Happens::Cancel => {
                let u = open.pop().unwrap();
                early.extend(s.step(end(u.session, 10, EndReason::Cancel)));
            }
            Happens::Stop => {
                early.extend(s.step(Input::Stop));
                open.last_mut().unwrap().stopped = true;
            }
            Happens::Takeover => {
                early.extend(s.user(key_down(0)));
                open.last_mut().unwrap().stopped = true;
            }
            Happens::Result if !results.is_empty() => {
                later.extend(s.deliver(
                    results.remove(0),
                    Delivery::Sent,
                    VerifyOutcome::NoEvidence,
                ));
            }
            Happens::Result => {}
        }
        for p in performs(&later) {
            prop_assert_ne!(p.snap, OPEN_EARLY);
            results.push(p.id);
        }
        for p in performs(&early) {
            results.push(p.id);
            // A takeover that is over takes a command up again.
            if p.snap != OPEN_EARLY {
                prop_assert!(
                    open.last().is_none_or(|u| u.opens == 0 || u.stopped),
                    "{:?}",
                    p
                );
                continue;
            }
            prop_assert_eq!(open.len(), 1, "an earlier final is to come");
            let u = &mut open[0];
            u.opens += 1;
            opens += 1;
            let text = u.words.join(" ");
            let Action::OpenApp(name) = &p.action.action else {
                return Err(TestCaseError::fail(format!("{text}: {p:?}")));
            };
            prop_assert!(APPS.contains(&name.as_str()), "{} opened {}", text, name);
            prop_assert_eq!(p.action.target, None);
            prop_assert!(!["Notes", "Safari"].contains(&name.as_str()), "a control");
            prop_assert!(!u.stopped && u.opens == 1, "{}", text);
            let bad = text.split_whitespace().any(|w| HELD_BACK.contains(&w));
            prop_assert!(!bad, "{}", text);
        }
    }
    Ok(opens)
}

#[test]
fn an_early_action_is_one_open_of_an_installed_app() {
    use proptest::test_runner::TestRunner;
    let config = ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    let cases = config.cases as usize;
    // Half of them begin as a command does.
    let open = prop::sample::select(APPS.to_vec()).prop_map(|a| vec![format!("open {a} and make")]);
    let first = prop_oneof![open, prop::collection::vec(word(), 0..4)];
    let opened = std::cell::Cell::new(0);
    TestRunner::new(config)
        .run(
            &(first, prop::collection::vec(happens(), 1..20)),
            |(first, all)| {
                let n = only_one_open_each(first, all)?;
                opened.set(opened.get() + usize::from(n > 0));
                Ok(())
            },
        )
        .unwrap();
    println!("{} of {cases} cases opened an app", opened.get());
    assert!(opened.get() * 4 >= cases, "{} of {cases}", opened.get());
}

/// A big app needs its time to start: it is still the one that this request opened.
#[test]
fn an_app_that_was_opened_early_may_come_long_after_the_task_began() {
    for (wait, own) in [(15_000, true), (90_000, false)] {
        let mut s = speaking();
        let id = opened(&hear(&mut s, 1, HEARD), "Notes");
        s.deliver(id, Delivery::Sent, VerifyOutcome::NoEvidence);
        finish(&mut s, PLAN);
        let fx = s.snap();
        assert_eq!(planner_starts(&fx).len(), 1, "{fx:?}");
        let epoch = s.epoch.current();
        s.advance(wait);
        notes_in_front(&mut s);
        s.step(Input::PlannerReplan { epoch });
        s.snap();
        let last = &s.planner.started.last().unwrap().turn.last_turn;
        let strange = last.iter().any(|l| l.contains("came to the front"));
        assert_eq!(strange, !own, "{wait}: {last:?}");
    }
}
