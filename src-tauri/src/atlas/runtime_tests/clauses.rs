// Acting while the user speaks (`runtime/clauses.rs`). `testdata/spoken-streams.jsonl` is what the voice app's two models
// wrote for 76 spoken sentences, with the times (three voices, and one in noise).

use super::*;
use crate::atlas::clause::harmless;

const DOCK: &str = "Take me to where I can make the Dock smaller";
const PICTURE: &str = "show me where I can change the picture on my desktop";
const THREE: &str = "Take me to where I can make the Dock smaller, then show me where I can change the picture on my desktop, and open the calculator.";
const APPS: [&str; 7] = [
    "Calculator",
    "Notes",
    "Mail",
    "Chrome",
    "Font Book",
    "Chess",
    "Activity Monitor",
];

/// A request that was started: its words, or the app it opens.
#[derive(Clone, Debug, PartialEq)]
struct Began {
    what: String,
    notes: Vec<String>,
    /// Ms after the utterance began.
    at: u64,
    /// It was cut short.
    cut: bool,
}

/// A Mac on which every task takes `task_ms`, and the voice app that hears one utterance after the other.
struct Rig {
    s: Sim,
    task_ms: u64,
    /// The task or the perform that runs, and when it is over.
    runs: Option<(Running, u64)>,
    began: Vec<Began>,
    session: u64,
    from: u64,
    /// The next task ends in a failure.
    fails: bool,
    cancelled: usize,
    /// An app that is opened comes to the front.
    fronts: bool,
}

#[derive(Clone, Copy, Debug)]
enum Running {
    Task(Epoch),
    Perform(u64),
}

impl Rig {
    fn new() -> Rig {
        let mut s = Sim::new();
        s.rt.set_clause_probe(Box::new(|| true));
        let same = |a: &str, b: &str| {
            let plain = |t: &str| t.to_lowercase().replace(' ', "");
            plain(a) == plain(b)
        };
        s.rt.set_app_probe(Box::new(move |n| APPS.iter().any(|a| same(a, n))));
        Rig {
            s,
            task_ms: 1_500,
            runs: None,
            began: vec![],
            session: 0,
            from: 0,
            fails: false,
            cancelled: 0,
            fronts: false,
        }
    }

    /// As in the app: `early.rs` opens an app named first, and an app that was opened is in front.
    fn with_early_opens() -> Rig {
        let mut r = Rig::new();
        let app = |name: &str, _| {
            let plain = |t: &str| t.to_lowercase().replace(' ', "");
            let known = APPS.iter().find(|a| plain(a) == plain(name));
            known.map(|a| a.to_string())
        };
        r.s.rt.set_early_open_probe(Box::new(app));
        r.fronts = true;
        r
    }

    fn speaking() -> Rig {
        let mut r = Rig::new();
        r.begin();
        r
    }

    fn begin(&mut self) {
        self.session += 1;
        self.from = self.s.now;
        self.give(speech_start(self.session));
    }

    /// One input, and everything the Mac answers at once.
    fn give(&mut self, i: Input) -> Vec<Effect> {
        let mut all = self.s.step(i);
        let mut new = all.clone();
        loop {
            self.look_at(&new);
            if snapshot_requests(&new).is_empty() {
                return all;
            }
            new = self.s.snap();
            all.extend(new.clone());
        }
    }

    fn look_at(&mut self, fx: &[Effect]) {
        let at = self.s.now - self.from;
        if has_cancel_planner(fx) {
            self.cancelled += 1;
            if let (Some(_), Some(b)) = (&self.runs, self.began.last_mut()) {
                b.cut = true;
            }
            self.runs = None;
        }
        for p in performs(fx) {
            assert!(self.runs.is_none(), "one after the other: {fx:?}");
            let what = match &p.action.action {
                Action::OpenApp(name) => format!("open {name}"),
                a => format!("{a:?}"),
            };
            self.began.push(Began {
                what,
                notes: vec![],
                at,
                cut: false,
            });
            self.runs = Some((Running::Perform(p.id), self.s.now + 300));
        }
        for r in planner_starts(fx) {
            assert!(self.runs.is_none(), "one after the other: {fx:?}");
            self.began.push(Began {
                what: r.msg.clone(),
                notes: r.turn.last_turn.clone(),
                at,
                cut: false,
            });
            self.runs = Some((Running::Task(r.epoch), self.s.now + self.task_ms));
        }
    }

    fn tick(&mut self) -> Vec<Effect> {
        self.s.advance(100);
        let mut fx = vec![];
        match self.runs {
            Some((Running::Task(epoch), until)) if self.s.now >= until => {
                self.runs = None;
                if std::mem::take(&mut self.fails) {
                    let end = PlannerEnd::Failed("no".into());
                    fx.extend(self.give(Input::PlannerEnded { epoch, end }));
                    fx.extend(self.give(Input::PlannerDone { epoch }));
                } else {
                    let summary = None;
                    fx.extend(self.give(Input::PlannerSaidDone { epoch, summary }));
                }
            }
            Some((Running::Perform(id), until)) if self.s.now >= until => {
                self.runs = None;
                let name = self.began.last().and_then(|b| b.what.strip_prefix("open "));
                if let Some(name) = name.filter(|_| self.fronts) {
                    let app = AppRef {
                        pid: 600 + self.began.len() as i32,
                        bundle_id: format!("test.{name}"),
                        name: name.to_string(),
                    };
                    self.s.desk.app = app.clone();
                    fx.extend(self.give(Input::Frontmost(app)));
                }
                let v = VerifyOutcome::Verified;
                let result = act(Delivery::Sent, v);
                fx.extend(self.give(Input::Delivered {
                    action_id: id,
                    result,
                }));
            }
            _ => {}
        }
        fx.extend(self.give(Input::Tick));
        fx
    }

    fn wait(&mut self, ms: u64) -> Vec<Effect> {
        (0..ms / 100).flat_map(|_| self.tick()).collect()
    }

    fn hear(&mut self, words: &str) -> Vec<Effect> {
        self.give(partial(self.session, 1, "", words))
    }

    /// Word by word, 300 ms each.
    fn say(&mut self, words: &str) {
        let mut heard = String::new();
        for w in words.split_whitespace() {
            heard = format!("{heard} {w}").trim().to_string();
            self.hear(&heard);
            self.wait(300);
        }
    }

    fn pause(&mut self, text: &str) -> Vec<Effect> {
        self.give(speculative(self.session, 2, text))
    }

    /// The final as production brings it: past the voice thread.
    fn finish(&mut self, text: &str) -> Vec<Effect> {
        if final_is_a_command(text) && !self.s.epoch.is_claimed(self.session) {
            self.s.epoch.bump();
        }
        let mut fx = self.give(final_text(self.session, 3, text));
        fx.extend(self.give(end(self.session, 4, EndReason::Final)));
        fx
    }

    fn what(&self) -> Vec<&str> {
        self.began.iter().map(|b| b.what.as_str()).collect()
    }
}

// ---- the sentence of the goal ---------------------------------------------------------------------------

#[test]
fn three_clauses_begin_while_they_are_spoken_one_after_the_other() {
    let mut r = Rig::speaking();
    r.say("Take me to where I can make the Dock smaller then");
    assert_eq!(r.what(), [""; 0], "the next command has not begun");
    r.hear("Take me to where I can make the Dock smaller then show");
    r.wait(200);
    assert_eq!(r.what(), [""; 0], "it may become another word");
    r.wait(200);
    assert_eq!(r.what(), [DOCK]);
    // Partials and the clause after it change nothing while it runs.
    r.hear("Take me to where I can make the Dock smaller then show me where I can change the picture on my desktop and open the");
    r.wait(1_000);
    assert_eq!(r.what(), [DOCK]);
    r.wait(600);
    assert_eq!(r.what(), [DOCK, PICTURE], "when it has ended");
    r.pause(THREE);
    r.wait(1_600);
    let last = "open calculator";
    assert_eq!(r.what(), [DOCK, PICTURE, last], "at the pause");
    r.finish(THREE);
    r.wait(5_000);
    assert_eq!(r.what(), [DOCK, PICTURE, last], "the final adds nothing");
    assert_eq!(r.cancelled, 0);
    assert!(r.began.iter().all(|b| b.notes.is_empty()));
}

#[test]
fn these_begin_while_they_are_spoken() {
    for (said, want) in [
        (
            "Take me to where I can change the size of the Dock, then show me where I can change the picture on my desktop, then open the calculator.",
            vec![
                "Take me to where I can change the size of the Dock",
                PICTURE,
                "open calculator",
            ],
        ),
        (
            "Open Google Chrome, go to Wikipedia and look up hedgehogs.",
            vec!["open Google Chrome", "go to Wikipedia", "look up hedgehogs."],
        ),
    ] {
        for commas in [true, false] {
            let mut r = Rig::speaking();
            let live = said.trim_end_matches('.');
            let live = if commas { live.into() } else { live.replace(',', "") };
            r.say(&live);
            assert!(r.began.len() >= 2, "{commas}: {:?}", r.began);
            r.finish(said);
            r.wait(5_000);
            let same = |a: &str, b: &str| a.trim_end_matches('.').eq_ignore_ascii_case(b.trim_end_matches('.'));
            assert_eq!(r.began.len(), want.len(), "{:?}", r.began);
            assert!(r.what().iter().zip(&want).all(|(a, b)| same(a, b)), "{:?}", r.began);
        }
    }
}

#[test]
fn a_word_after_the_verb_needs_no_wait() {
    let mut r = Rig::speaking();
    r.hear("take me to where I can make the dock smaller then show me");
    r.tick();
    assert_eq!(r.began.len(), 1);
}

#[test]
fn the_final_goes_on_with_what_has_not_begun_and_cuts_nothing_short() {
    let mut r = Rig::speaking();
    r.task_ms = 6_000;
    r.say("Take me to where I can make the Dock smaller then show me");
    r.finish(THREE);
    assert_eq!(r.what(), [DOCK]);
    r.wait(20_000);
    assert_eq!(r.what(), [DOCK, PICTURE, "open calculator"]);
    assert_eq!(r.cancelled, 0);
}

// ---- real speech ------------------------------------------------------------------------------------------

#[derive(Clone, serde::Deserialize)]
struct Stream {
    id: String,
    events: Vec<Heard>,
}

#[derive(Clone, serde::Deserialize)]
struct Heard {
    t: u64,
    #[serde(rename = "type")]
    kind: String,
    text: String,
}

fn streams() -> Vec<Stream> {
    include_str!("../testdata/spoken-streams.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The stream as it came, then time for everything to end. When the final came, and what it said.
fn play(r: &mut Rig, of: &Stream) -> (u64, String) {
    r.begin();
    let mut last = (0, String::new());
    for e in &of.events {
        while r.s.now - r.from + 100 <= e.t {
            r.tick();
        }
        match e.kind.as_str() {
            "partial" => drop(r.hear(&e.text)),
            "speculative" => drop(r.pause(&e.text)),
            _ => {
                drop(r.finish(&e.text));
                last = (e.t, e.text.clone());
            }
        }
    }
    r.wait(20_000);
    last
}

#[test]
fn real_speech_begins_before_the_final_and_does_everything_once() {
    let mut early = 0;
    let both = streams()
        .into_iter()
        .flat_map(|of| [(of.clone(), false), (of, true)]);
    for (of, opens) in both {
        let mut r = if opens {
            Rig::with_early_opens()
        } else {
            Rig::new()
        };
        let (at, said) = play(&mut r, &of);
        let id = &of.id;
        assert_eq!(r.cancelled, 0, "{id}: {:?}", r.began);
        for b in r.began.iter().filter(|b| b.at + 100 < at) {
            assert!(harmless(&b.what), "{id}: {b:?}");
            early += 1;
        }
        match id.split('-').next().unwrap() {
            "A1" => {
                assert_eq!(r.began.len(), 3, "{id}: {:?}", r.began);
                assert!(r.began[0].at + 3_000 < at, "{id}: {:?}", r.began);
                assert!(r.began.iter().all(|b| b.notes.is_empty()), "{id}");
                assert_eq!(r.began[2].what, "open calculator", "{id}");
            }
            // Writing, renaming, moving, making: the whole sentence at the final.
            "B5" | "B6" | "B7" | "B8" | "B12" | "C1" | "C3" => {
                assert_eq!(r.what(), [said.as_str()], "{id}");
                assert!(r.began[0].at + 100 >= at, "{id}: {:?}", r.began);
            }
            _ => assert!(!r.began.is_empty(), "{id}"),
        }
    }
    assert!(early > 40, "{early}");
}

// ---- what waits -------------------------------------------------------------------------------------------

#[test]
fn a_deed_waits_for_the_final_and_so_does_all_after_it() {
    let mut r = Rig::speaking();
    let said =
        "Show me the downloads, then rename the first file to Budget, then open the calculator.";
    r.say(said);
    r.pause(said);
    r.wait(3_000);
    assert_eq!(r.what(), ["Show me the downloads"]);
    r.finish(said);
    r.wait(5_000);
    let rest = "rename the first file to Budget, then open the calculator.";
    assert_eq!(r.what(), ["Show me the downloads", rest]);
    let note = &r.began[1].notes;
    assert_eq!(note.len(), 1);
    assert!(note[0].starts_with(OPENED_EARLY), "{note:?}");
    assert!(note[0].contains("Show me the downloads"), "{note:?}");
}

#[test]
fn a_sentence_that_is_not_cut_goes_as_ever() {
    for said in [
        "buy milk and eggs",
        "show me bread and make-up",
        "write open and close",
        "Right down milk and eggs and open questions",
        "tell Anna to go home and open the window",
        "show me the old report and delete it",
        "rename this file and open the calculator",
    ] {
        let mut r = Rig::speaking();
        r.say(said);
        r.wait(500);
        assert_eq!(r.what(), [""; 0], "{said}");
        r.finish(said);
        r.wait(3_000);
        assert_eq!(r.what(), [said], "{said}");
        assert!(r.began[0].notes.is_empty());
    }
}

#[test]
fn a_pause_in_the_middle_of_something_starts_nothing() {
    let mut r = Rig::speaking();
    for said in [
        "Show me where I can change",
        "Show me where I can change the",
        "Rename this file.",
        "Look up sad instead.",
    ] {
        r.pause(said);
        r.wait(300);
        assert_eq!(r.what(), [""; 0], "{said}");
    }
}

// ---- the last clause ---------------------------------------------------------------------------------------

#[test]
fn the_last_clause_begins_at_the_pause_and_the_same_final_does_nothing_more() {
    let mut r = Rig::speaking();
    let said = "Open Mail and show me the Dock settings.";
    r.hear("open mail and show me the dock");
    r.wait(1_000);
    r.pause(said);
    assert_eq!(r.what(), ["open mail", "show me the Dock settings."]);
    // The other model is still behind.
    r.hear("open mail and show me the dog settings");
    r.wait(500);
    let fx = r.finish(said);
    assert!(transcripts(&fx).contains(&(Some(1), said.into(), TranscriptStage::Final)));
    r.wait(5_000);
    assert_eq!(r.began.len(), 2);
    assert_eq!(r.cancelled, 0);
}

/// "Go back" ... "to the first slide": the pause does not tell that a single request is over.
#[test]
fn a_single_request_begins_at_the_final() {
    let mut r = Rig::speaking();
    r.pause("Go back.");
    r.wait(500);
    assert_eq!(r.what(), [""; 0]);
    r.pause("Go back to the first slide.");
    r.wait(500);
    assert_eq!(r.what(), [""; 0]);
    r.finish("Go back to the first slide.");
    r.wait(3_000);
    assert_eq!(r.what(), ["Go back to the first slide."]);
}

#[test]
fn words_after_the_pause_are_the_next_clause() {
    let mut r = Rig::speaking();
    r.hear("open mail and show me the dock");
    r.wait(1_000);
    r.pause("Open Mail and show me the Dock settings.");
    r.wait(300);
    r.hear("open mail and show me the dock settings and open the calculator");
    let said = "Open Mail and show me the Dock settings and open the calculator.";
    r.pause(said);
    r.finish(said);
    r.wait(5_000);
    let want = ["open mail", "show me the Dock settings.", "open calculator"];
    assert_eq!(r.what(), want);
}

/// It had not done anything: what was meant is done instead.
#[test]
fn a_last_clause_that_was_not_over_is_done_as_the_final_has_it() {
    let mut r = Rig::speaking();
    r.task_ms = 4_000;
    r.hear("open mail and show me the");
    r.wait(1_000);
    r.pause("Open Mail and show me the Spanish.");
    assert_eq!(r.began.len(), 2);
    r.wait(1_000);
    r.finish("Open Mail and show me the Spanish version of this article.");
    r.wait(6_000);
    let last = "show me the Spanish version of this article.";
    assert_eq!(r.what(), ["open mail", "show me the Spanish.", last]);
    assert_eq!(r.cancelled, 1);
    assert!(r.began[2].notes.is_empty());
}

// ---- the final in other words -----------------------------------------------------------------------------

#[test]
fn another_spelling_repeats_nothing() {
    let mut r = Rig::speaking();
    r.say("take me the way I can make the docks smaller then show me where I can change the wall paper and open the");
    r.finish("Take me to where I can make the Dock smaller, then show me where I can change the wallpaper, and open the calculator.");
    r.wait(9_000);
    let want = [
        "take me the way I can make the docks smaller",
        "show me where I can change the wall paper",
        "open calculator",
    ];
    assert_eq!(r.what(), want);
}

#[test]
fn a_final_that_does_not_match_goes_to_the_planner_with_a_note() {
    let mut r = Rig::speaking();
    r.say("open mail and show me the dock");
    r.wait(2_000);
    assert_eq!(r.what(), ["open mail"]);
    let said = "Open Maps and show me Rome.";
    r.finish(said);
    r.wait(3_000);
    assert_eq!(r.what(), ["open mail", said]);
    let note = &r.began[1].notes;
    assert_eq!(note.len(), 1, "{note:?}");
    assert!(note[0].contains("\"open mail\" -> done"), "{note:?}");
    assert!(!note[0].starts_with(OPENED_EARLY), "not for the hand");
}

#[test]
fn a_clause_that_failed_and_did_nothing_runs_again_in_the_words_of_the_final() {
    let mut r = Rig::speaking();
    r.fails = true;
    r.say("show me the docks settings then open");
    r.wait(3_000);
    assert_eq!(r.what(), ["show me the docks settings"]);
    let said = "Show me the Dock settings, then open the calculator.";
    r.finish(said);
    r.wait(5_000);
    // Nothing is left that was done, so it is a sentence like any other.
    assert_eq!(r.what(), ["show me the docks settings", said]);
    // In the same words it would fail again: the planner is told.
    let mut r = Rig::speaking();
    r.fails = true;
    r.say("show me the dock settings then open");
    r.wait(3_000);
    r.finish(said);
    r.wait(5_000);
    assert_eq!(r.what(), ["show me the dock settings", said]);
    assert!(r.began[1].notes[0].contains("-> not done"));
}

// ---- stops ------------------------------------------------------------------------------------------------

#[test]
fn a_stop_in_the_middle_of_the_sentence_ends_what_runs_and_starts_nothing() {
    for (heard, last) in [
        (
            "take me to the dock settings then show me the clock stop",
            "Take me to the Dock settings, then show me the clock. Stop.",
        ),
        (
            "take me to the dock settings. no wait",
            "Take me to the Dock settings, then no, wait.",
        ),
        (
            "take me to the dock settings, cancel",
            "Take me to the Dock settings, cancel.",
        ),
    ] {
        let mut r = Rig::speaking();
        r.task_ms = 60_000;
        r.say("take me to the dock settings then show me");
        assert_eq!(r.began.len(), 1);
        r.hear(heard);
        r.wait(500);
        let mut fx = r.finish(last);
        fx.extend(r.wait(3_000));
        assert_eq!(r.began.len(), 1, "{heard}: {:?}", r.began);
        assert_eq!(r.cancelled, 1, "{heard}");
        assert!(last_state(&fx).is_none_or(|s| s == UiState::Idle));
    }
    // Before the final.
    let mut r = Rig::speaking();
    r.task_ms = 60_000;
    r.hear("take me to the dock settings then show");
    r.wait(400);
    assert_eq!(r.began.len(), 1);
    r.hear("take me to the dock settings no wait stop");
    r.hear("take me to the dock settings stop");
    r.wait(400);
    assert_eq!(r.cancelled, 1);
    r.hear("take me to the dock settings stop then open the calculator now");
    r.wait(1_000);
    assert_eq!(r.began.len(), 1);
}

#[test]
fn the_whole_word_stop_the_button_and_a_kill_stop_it_too() {
    for how in ["final", "button", "kill", "cancel", "empty"] {
        let mut r = Rig::speaking();
        r.task_ms = 60_000;
        r.say("take me to the dock settings then show me the");
        assert_eq!(r.began.len(), 1);
        match how {
            "final" => drop(r.finish("Stop.")),
            "button" => drop(r.give(Input::Stop)),
            "kill" => {
                r.s.cell.publish(true, true, r.s.now);
                r.give(Input::Tick);
            }
            "cancel" => drop(r.give(end(1, 4, EndReason::Cancel))),
            _ => drop(r.give(end(1, 4, EndReason::Empty))),
        }
        assert_eq!(r.cancelled, 1, "{how}");
        r.hear("take me to the dock settings then show me the clock then open the calculator");
        r.wait(3_000);
        assert_eq!(r.began.len(), 1, "{how}: {:?}", r.began);
    }
}

/// What was stopped stays stopped: the final of the same sentence brings nothing back.
#[test]
fn after_a_stop_the_final_of_the_same_sentence_does_nothing() {
    for how in ["button", "esc", "spoken"] {
        let mut r = Rig::speaking();
        r.task_ms = 60_000;
        r.say("take me to the dock settings then show me the");
        assert_eq!(r.began.len(), 1);
        match how {
            "button" => drop(r.give(Input::Stop)),
            "esc" => {
                esc_esc(&mut r.s);
                r.runs = None;
            }
            _ => {
                r.hear("take me to the dock settings stop");
                r.wait(400);
            }
        }
        r.wait(300);
        let mut fx = r.finish("Take me to the Dock settings, then show me the clock.");
        fx.extend(r.wait(5_000));
        assert_eq!(r.began.len(), 1, "{how}: {:?}", r.began);
        let still = last_state(&fx);
        let as_it_was = |s| s == UiState::Idle || (how == "esc" && s == UiState::Paused);
        assert!(still.is_none_or(as_it_was), "{how}: {still:?}");
        // The next sentence counts as ever.
        r.begin();
        r.finish("Open Notes.");
        r.wait(300);
        assert_eq!(r.what()[1..], ["open Notes"], "{how}");
    }
}

/// Without a comma or a full stop before it.
#[test]
fn a_stop_as_the_last_word_of_the_final_stops_everything() {
    for how in ["stop", "stop it", "no stop", "cancel that", "never mind"] {
        for pause in [false, true] {
            let mut r = Rig::speaking();
            r.task_ms = 60_000;
            r.say(
                "take me to the dock settings then open chess and show me the wallpaper settings",
            );
            assert_eq!(r.began.len(), 1);
            let said = format!("Take me to the Dock settings, then open Chess and show me the wallpaper settings {how}.");
            if pause {
                r.pause(&said);
            }
            r.finish(&said);
            r.wait(5_000);
            assert_eq!(
                (r.began.len(), r.cancelled),
                (1, 1),
                "{said}: {:?}",
                r.began
            );
        }
    }
    // The last clause does not begin at the pause either.
    let mut r = Rig::speaking();
    r.hear("open mail and show me the wallpaper settings");
    r.wait(1_000);
    let said = "Open Mail and show me the wallpaper settings stop.";
    r.pause(said);
    r.finish(said);
    r.wait(3_000);
    assert_eq!(r.what(), ["open mail"]);
}

#[test]
fn a_bus_stop_at_the_end_stops_nothing() {
    let mut r = Rig::speaking();
    r.hear("open mail and show me the next");
    r.wait(1_000);
    let said = "Open Mail and show me the next bus stop.";
    r.pause(said);
    r.finish(said);
    r.wait(3_000);
    assert_eq!(r.what(), ["open mail", "show me the next bus stop."]);
}

/// A single request too, with clauses on or off.
#[test]
fn a_single_request_that_ends_in_a_stop_is_not_begun_and_ends_what_runs() {
    for clauses in [true, false] {
        let mut r = Rig::new();
        if !clauses {
            r.s.rt.set_clause_probe(Box::new(|| false));
        }
        r.task_ms = 60_000;
        r.begin();
        r.finish("Tidy up my desk.");
        r.wait(6_000);
        assert_eq!(r.began.len(), 1);
        r.begin();
        r.finish("Show me the wallpaper settings stop.");
        r.wait(2_000);
        assert_eq!((r.began.len(), r.cancelled), (1, 1));
        // The second half of a sentence, after a pause.
        r.begin();
        r.finish("Open the calculator and tidy up");
        r.begin();
        let before = r.began.len();
        r.finish("the desktop never mind");
        r.wait(2_000);
        assert_eq!(r.began.len(), before, "{:?}", r.began);
        for said in ["Show me the next bus stop.", "How do I make it stop?"] {
            // Not the rest of the sentence before it.
            r.wait(6_000);
            r.begin();
            r.finish(said);
            r.wait(300);
            assert_eq!(*r.what().last().unwrap(), said);
        }
    }
}

const HALT: &str = "Show me the Dock settings, then open Chess. Stop. Open the calculator.";

/// A task that takes long runs: the first part of `HALT`.
fn halting() -> Rig {
    let mut r = Rig::speaking();
    r.task_ms = 60_000;
    r.say("show me the dock settings, then open chess.");
    assert_eq!(r.what(), ["show me the dock settings"]);
    r
}

/// "Stop." was the last thing heard for 375 ms, and Atlas was busy for most of that.
#[test]
fn a_stop_with_more_behind_it_stops_what_runs_and_what_follows_goes_on_once() {
    let heard = "show me the dock settings, then open chess. Stop.";
    for (seen, before_the_final) in [(100, true), (375, true), (0, true), (0, false)] {
        let mut r = halting();
        if before_the_final {
            r.hear(heard);
            r.wait(seen);
            for more in ["Open", "Open the", "Open the calculator."] {
                r.hear(&format!("{heard} {more}"));
                r.wait(300);
            }
            assert_eq!(r.cancelled, 1, "{seen}: before the final");
        }
        assert_eq!(r.began.len(), 1, "{seen}: {:?}", r.began);
        r.pause(HALT);
        r.wait(300);
        let mut fx = r.finish(HALT);
        fx.extend(r.wait(3_000));
        assert_eq!(r.what()[1..], ["open calculator"], "{seen}");
        assert_eq!(r.cancelled, 1, "{seen}");
        let said = |e: &&Effect| matches!(e, Effect::Ui(UiEvent::Transcript { stage: TranscriptStage::Final, text, .. }) if text == HALT);
        let finals = |e: &&Effect| {
            matches!(
                e,
                Effect::Ui(UiEvent::Transcript {
                    stage: TranscriptStage::Final,
                    ..
                })
            )
        };
        assert_eq!(fx.iter().filter(said).count(), 1, "{fx:?}");
        assert_eq!(fx.iter().filter(finals).count(), 1, "{fx:?}");
        // What is heard late of the same sentence changes nothing.
        r.hear("show me the dock settings, then open chess. Stop. Open the calculator now");
        r.wait(2_000);
        assert_eq!(r.began.len(), 2);
    }
}

/// Without marks, as the model writes it that writes while the user speaks.
#[test]
fn a_stop_without_marks_and_a_command_behind_it_counts_too() {
    for more in [
        "stop open",
        "stop then open the",
        "no stop open the calculator",
    ] {
        let mut r = halting();
        r.hear(&format!("show me the dock settings then open chess {more}"));
        r.wait(400);
        assert_eq!((r.began.len(), r.cancelled), (1, 1), "{more}");
        r.finish(HALT);
        r.wait(300);
        assert_eq!(r.what()[1..], ["open calculator"], "{more}");
    }
}

/// Nothing of the sentence had begun, with clauses on or off; what runs is of the sentence before.
#[test]
fn a_stop_in_a_sentence_that_was_not_begun_counts_at_its_final() {
    for clauses in [true, false] {
        for (said, next) in [
            (HALT, "open calculator"),
            ("Stop. Open the calculator.", "open calculator"),
            ("Stop, then open the calculator.", "open calculator"),
            (
                "Open Chess. Stop. Open Mail. Stop. Open the calculator.",
                "open calculator",
            ),
            (
                "Open Chess. Never mind. Show me the wallpaper settings.",
                "Show me the wallpaper settings.",
            ),
        ] {
            let mut r = Rig::new();
            if !clauses {
                r.s.rt.set_clause_probe(Box::new(|| false));
            }
            r.task_ms = 60_000;
            r.begin();
            r.finish("Tidy up my desk.");
            r.wait(6_000);
            r.begin();
            r.finish(said);
            r.wait(1_000);
            assert_eq!(r.what()[1..], [next], "{clauses} {said}");
            assert_eq!(r.cancelled, 1, "{clauses} {said}");
        }
    }
}

#[test]
fn a_sentence_that_ends_in_a_second_stop_begins_nothing() {
    let mut r = halting();
    r.finish("Show me the Dock settings. Stop. Open the calculator. Stop.");
    r.wait(3_000);
    assert_eq!((r.began.len(), r.cancelled), (1, 1));
}

/// The button was pressed after or before the word: then nothing more is to happen.
#[test]
fn after_the_button_what_follows_a_spoken_stop_is_not_begun() {
    let mut r = halting();
    r.give(Input::Stop);
    r.finish(HALT);
    r.wait(3_000);
    assert_eq!((r.began.len(), r.cancelled), (1, 1));
    // Also when the word was heard first.
    let mut r = halting();
    r.hear("show me the dock settings, then open chess. Stop. Open");
    r.wait(400);
    r.give(Input::Stop);
    r.finish(HALT);
    r.wait(3_000);
    assert_eq!((r.began.len(), r.cancelled), (1, 1));
}

/// With the name required, a stop and what follows it are said to Atlas like the sentence they are in.
#[test]
fn what_follows_a_stop_needs_no_second_name() {
    let mut r = Rig::new();
    r.s.step(Input::Settings {
        name_required: true,
    });
    r.begin();
    r.finish(&format!("Atlas, {HALT}"));
    r.wait(300);
    assert_eq!(r.what(), ["open calculator"]);
    // And stays required.
    r.begin();
    r.finish("Show me the Dock settings. Stop. Open Mail.");
    r.wait(300);
    assert_eq!(r.began.len(), 1);
}

#[test]
fn a_stop_that_is_part_of_a_request_stops_nothing() {
    for said in [
        "Show me the Dock settings, then stop the timer and open Mail.",
        "Show me the Dock settings, then go to the next stop. Open Mail.",
        "Show me the Dock settings, then press Stop. Open Mail.",
        "Show me the Dock settings, then find the word stop. Open Mail.",
    ] {
        let mut r = Rig::speaking();
        r.task_ms = 60_000;
        r.say(&said.to_lowercase());
        r.finish(said);
        r.wait(500);
        assert_eq!(
            (r.began.len(), r.cancelled),
            (1, 0),
            "{said}: {:?}",
            r.began
        );
        let first = r.what()[0].to_lowercase();
        assert!(first.starts_with("show me the dock settings"), "{first}");
    }
}

/// It may be meant for something that began since.
#[test]
fn after_a_stop_a_final_that_only_says_stop_still_stops() {
    let mut r = Rig::speaking();
    r.task_ms = 60_000;
    r.say("take me to the dock settings then show me the");
    r.give(Input::Stop);
    r.give(Input::Text("tidy up my desk".into()));
    r.wait(300);
    assert_eq!((r.began.len(), r.cancelled), (2, 1));
    r.finish("Stop.");
    assert_eq!(r.cancelled, 2);
}

/// The user speaks on before the final of the sentence before it has come.
#[test]
fn the_words_of_the_next_sentence_do_not_replace_what_was_taken() {
    let mut r = Rig::speaking();
    r.say("open mail and show me the dock settings");
    r.wait(500);
    let first = r.session;
    r.begin();
    r.hear("now something else");
    r.wait(2_000);
    let now = r.session;
    r.session = first;
    r.finish("Open Mail and show me the Dock settings.");
    r.session = now;
    r.wait(4_000);
    assert_eq!(r.what(), ["open mail", "show me the Dock settings."]);
}

/// A final that was heard at the same moment moves the epoch before the clause has claimed it.
#[test]
fn a_clause_that_was_cut_short_without_a_stop_runs_again() {
    let mut r = Rig::speaking();
    r.task_ms = 60_000;
    r.say("take me to the dock settings then show me");
    r.s.epoch.bump();
    r.finish("Take me to the Dock settings.");
    r.wait(3_000);
    let want = [
        "take me to the dock settings",
        "Take me to the Dock settings.",
    ];
    assert_eq!(r.what(), want);
}

// ---- when it may ------------------------------------------------------------------------------------------

#[test]
fn nothing_begins_early_when_something_speaks_against_it() {
    const HEARD: &str = "take me to the dock settings then show me the clock";
    let nothing = |r: &mut Rig, why: &str| {
        r.hear(HEARD);
        r.wait(1_000);
        r.pause(HEARD);
        r.wait(500);
        assert_eq!(r.what(), [""; 0], "{why}");
    };
    let mut r = Rig::speaking();
    r.give(Input::Settings {
        name_required: true,
    });
    nothing(&mut r, "the name is required");
    r.begin();
    r.give(end(1, 4, EndReason::Empty));
    r.hear(&format!("Atlas, {HEARD}"));
    r.wait(300);
    assert_eq!(r.what(), ["take me to the dock settings"]);

    let mut r = Rig::speaking();
    r.s.user(key_down(0));
    nothing(&mut r, "the user has the controls");

    let mut r = Rig::speaking();
    esc_esc(&mut r.s);
    nothing(&mut r, "killed");

    let mut r = Rig::speaking();
    r.begin();
    nothing(&mut r, "an earlier final is to come");

    let mut r = Rig::new();
    r.s.run_to_ask("click Send");
    r.begin();
    nothing(&mut r, "a sheet is up");
}

/// The words are nobody's when the final does not have the name.
#[test]
fn a_final_without_the_name_adds_nothing() {
    let mut r = Rig::speaking();
    r.give(Input::Settings {
        name_required: true,
    });
    r.hear("Atlas, open mail and show me the");
    r.wait(300);
    r.finish("Open Mail and show me the Dock.");
    r.wait(3_000);
    assert_eq!(r.what(), ["open mail"]);
}

#[test]
fn switched_off_everything_is_as_it_was() {
    let run = |probe: bool| {
        let mut r = Rig::new();
        r.s = Sim::new();
        if probe {
            r.s.rt.set_clause_probe(Box::new(|| false));
        }
        r.begin();
        let mut fx = vec![];
        for n in 1..=THREE.split_whitespace().count() {
            let words: Vec<&str> = THREE.split_whitespace().take(n).collect();
            fx.extend(r.hear(&words.join(" ")));
            fx.extend(r.wait(300));
        }
        fx.extend(r.pause(THREE));
        fx.extend(r.wait(300));
        fx.extend(r.finish(THREE));
        fx.extend(r.wait(3_000));
        assert_eq!(r.what(), [THREE]);
        format!("{fx:?}")
    };
    assert_eq!(run(true), run(false));
}

// ---- beside the rest --------------------------------------------------------------------------------------

/// An app that `early.rs` opened is the first clause, and the next one waits for it.
#[test]
fn the_clause_after_an_early_open_waits_for_the_app() {
    let mut r = Rig::new();
    let notes = |name: &str, _| (name.eq_ignore_ascii_case("notes")).then(|| "Notes".to_string());
    r.s.rt.set_early_open_probe(Box::new(notes));
    r.begin();
    r.say("open my notes and show me the oldest one then scroll down");
    r.wait(1_000);
    assert_eq!(r.what(), ["open Notes"]);
    let app = AppRef {
        pid: 500,
        bundle_id: "com.apple.Notes".into(),
        name: "Notes".into(),
    };
    r.s.desk.app = app.clone();
    r.give(Input::Frontmost(app));
    r.wait(300);
    assert_eq!(r.what(), ["open Notes", "show me the oldest one"]);
    r.finish("Open my notes and show me the oldest one, then scroll down.");
    r.wait(3_000);
    assert_eq!(r.began.len(), 3);
    assert!(r.what()[2].contains("Scroll"), "{:?}", r.began);
}

/// The clause asks for more than the app that was opened for it: that may be a deed, so it waits for the final.
#[test]
fn a_clause_that_goes_on_after_an_early_open_waits_for_the_final() {
    let mut r = Rig::with_early_opens();
    r.begin();
    r.say("open the calculator and I need the one that has sine then open font book");
    r.wait(300);
    assert_eq!(r.what(), ["open Calculator"]);
    let said = "Open the calculator and I need the one that has sine, then open Font Book.";
    r.finish(said);
    r.wait(4_000);
    assert_eq!(r.what(), ["open Calculator", said]);
    assert!(r.began[1].notes[0].starts_with(OPENED_EARLY));
}

#[test]
fn a_question_takes_the_rest_along() {
    let mut r = Rig::speaking();
    r.say("take me to the dock settings then open the");
    let Some((Running::Task(epoch), _)) = r.runs.take() else {
        panic!("{:?}", r.began)
    };
    let end = PlannerEnd::Asked("Which one?".into());
    r.give(Input::PlannerEnded { epoch, end });
    r.give(Input::PlannerDone { epoch });
    r.finish("Take me to the Dock settings, then open the calculator.");
    r.wait(2_000);
    assert_eq!(r.began.len(), 1, "it waits for the answer");
    r.begin();
    r.finish("The one on the left side.");
    r.wait(100);
    let msg = r.what()[1].to_string();
    assert!(msg.contains("Then: open the calculator."), "{msg}");
    assert!(msg.contains("The one on the left side"), "{msg}");
}

/// A pause that ends the utterance, and the rest of it: nothing of the first half is lost.
#[test]
fn a_sentence_that_goes_on_after_its_final_is_told_as_a_whole() {
    let mut r = Rig::speaking();
    r.task_ms = 60_000;
    r.say("take me to the dock settings then show me");
    r.finish("Take me to the Dock settings, then show me the clock.");
    r.wait(500);
    r.begin();
    r.finish("with the seconds on it");
    let last = r.began.last().unwrap().clone();
    assert_eq!(
        last.what,
        "Take me to the Dock settings, then show me the clock. with the seconds on it"
    );
    assert!(last.notes[0].contains("-> not done"), "{last:?}");
}

#[test]
fn a_new_command_ends_the_clauses_that_wait() {
    let mut r = Rig::speaking();
    r.task_ms = 5_000;
    r.say("take me to the dock settings then show me");
    r.finish("Take me to the Dock settings, then show me the clock.");
    r.wait(2_000);
    r.begin();
    r.finish("Open Notes.");
    r.wait(9_000);
    assert_eq!(r.what(), ["take me to the dock settings", "open Notes"]);
}

#[test]
fn the_log_says_how_much_sooner_and_none_of_the_words() {
    let _lock = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let logdir = tempfile::tempdir().unwrap();
    crate::atlas::logfile::install(logdir.path());
    let mut r = Rig::speaking();
    r.give(Input::Voice(SpeechEvent::Partial {
        session: 1,
        seq: 1,
        ts_ms: 10_000,
        committed: String::new(),
        tentative: "open mail and show me the".into(),
    }));
    r.wait(200);
    r.give(Input::Voice(SpeechEvent::Final {
        session: 1,
        seq: 2,
        ts_ms: 13_100,
        text: "Open Mail and show me the Dock.".into(),
        stop_to_text_ms: None,
    }));
    let lines = atlas_log_lines(logdir.path());
    let want = "[atlas] clause 1 began ms_before_final=3000";
    assert!(lines.iter().any(|l| l == want), "{lines:?}");
    assert!(!lines.iter().any(|l| l.contains("Dock")), "{lines:?}");
}

// ---- whatever the pieces ----------------------------------------------------------------------------------

const PIECES: [&str; 10] = [
    "open the calculator",
    "show me the wallpaper settings",
    "take me to where I can make the Dock smaller",
    "go to Wikipedia",
    "look up hedgehogs",
    "scroll down",
    "open Font Book",
    "rename the second file",
    "turn on Bluetooth",
    "write down milk",
];

proptest! {
    /// However the text arrives and however long a task takes: every clause is in exactly one request, in order. Only
    /// when one was done before its last words were said the planner gets the whole sentence, and what was done.
    #[test]
    fn no_clause_is_started_twice_and_none_is_lost(
        which in Just((0..PIECES.len()).collect::<Vec<_>>()).prop_shuffle(),
        count in 1usize..5,
        joins in prop::collection::vec(prop::sample::select(vec![", then ", " and then ", ". Then ", ", and then "]), 4),
        cuts in prop::collection::vec((1usize..25, 0u64..12, prop::bool::weighted(0.15)), 1..40),
        task_ms in 100u64..6_000,
        paused in any::<bool>(),
    ) {
        let mut said = String::new();
        let mut parts = Vec::new();
        for (k, w) in which.iter().take(count).enumerate() {
            if k > 0 {
                said.push_str(joins[k - 1]);
            }
            said.push_str(PIECES[*w]);
            parts.push(PIECES[*w]);
        }
        let mut r = Rig::speaking();
        r.task_ms = task_ms;
        let chars: Vec<char> = said.chars().collect();
        let mut to = 0;
        for (more, ticks, quiet) in cuts {
            to = (to + more).min(chars.len());
            let heard: String = chars[..to].iter().collect();
            // The model after a pause writes whole words.
            let whole = to == chars.len() || chars[to] == ' ' || chars[to] == ',' || chars[to] == '.';
            if quiet && whole {
                r.pause(&heard);
            } else {
                r.hear(&heard);
            }
            r.wait(ticks * 100);
        }
        let end = format!("{said}.");
        if paused {
            r.pause(&end);
        }
        r.finish(&end);
        r.wait(60_000);
        prop_assert!(r.runs.is_none());
        // Everything that was not cut short: a clause whose last words were still to come may be begun anew.
        let mut done: Vec<&Began> = r.began.iter().filter(|b| !b.cut).collect();
        let told = |b: &&Began| b.notes.first().is_some_and(|n| n.starts_with("parts of"));
        let whole = done.pop_if(|b| told(b));
        if let Some(b) = whole {
            prop_assert_eq!(&b.what, &end);
            for d in &done {
                prop_assert!(b.notes[0].contains(" -> done"), "{:?}", d);
            }
        }
        prop_assert!(r.cancelled <= 1, "{:?}", r.began);
        let all: String = done
            .iter()
            .map(|b| b.what.to_lowercase().replace("open fontbook", "open font book"))
            .map(|w| if w.contains("scroll {") { "scroll down".to_string() } else { w })
            // Alone it opens at once.
            .map(|w| if w.contains("www.wikipedia.org") { "go to wikipedia".to_string() } else { w })
            .collect::<Vec<_>>()
            .join(" | ");
        let plain = |t: &str| t.to_lowercase().replace("the calculator", "calculator");
        let mut from = 0;
        for p in &parts {
            let p = plain(p);
            let found = plain(&all)[from..].find(&p);
            let times = plain(&all).matches(&p).count();
            prop_assert!(times <= 1, "{} twice in {:?}", p, r.began);
            if whole.is_some() {
                continue;
            }
            prop_assert!(found.is_some(), "{} lost in {:?} of {}", p, r.began, said);
            from += found.unwrap() + p.len();
        }
    }
}

// ---- the look at the end of a clause (`Input::PlannerChecks`) ------------------------------------------------

/// While the user still speaks a clause ends unchecked, and the next one begins. After the final the next one waits
/// until the check is over.
#[test]
fn no_clause_begins_on_the_screen_of_a_check() {
    let mut r = Rig::speaking();
    r.task_ms = 60_000;
    let more = "Take me to where I can make the Dock smaller then show me where I can change";
    r.hear(more);
    r.wait(200);
    let Some((Running::Task(epoch), _)) = r.runs else {
        panic!("{:?}", r.began);
    };
    r.runs = None;
    let fx = r.give(Input::PlannerChecks { epoch });
    assert_eq!(done_takens(&fx), [epoch], "{fx:?}");
    r.finish(&format!("{DOCK}, then {PICTURE}, and open the calculator."));
    assert_eq!(r.what(), [DOCK, PICTURE]);

    let Some((Running::Task(epoch), _)) = r.runs else {
        panic!("{:?}", r.began);
    };
    let fx = r.give(Input::PlannerChecks { epoch });
    assert!(done_takens(&fx).is_empty(), "{fx:?}");
    r.wait(1_000);
    assert_eq!(r.what().len(), 2);
    r.runs = None;
    let summary = None;
    r.give(Input::PlannerSaidDone { epoch, summary });
    r.wait(200);
    assert_eq!(r.what().len(), 3);
}

/// The first task was done when the user moved the mouse, so the rest of the sentence waits for no "continue".
#[test]
fn the_rest_of_a_sentence_follows_a_check_that_the_mouse_ended() {
    let mut r = Rig::speaking();
    r.task_ms = 60_000;
    r.hear(&format!("{DOCK} then show me where I can change"));
    r.wait(200);
    r.finish(&format!("{DOCK}, then {PICTURE}."));
    let Some((Running::Task(epoch), _)) = r.runs else {
        panic!("{:?}", r.began);
    };
    assert_eq!(r.what(), [DOCK]);
    // The task has acted.
    let id = planner_press(&mut r.s, "Reply", epoch);
    r.s.deliver(id, Delivery::Sent, VerifyOutcome::Verified);
    r.give(Input::PlannerChecksNext { epoch });
    let fx = r.s.user(key_down(0));
    r.look_at(&fx);
    assert_eq!(done_takens(&fx), [epoch], "{fx:?}");
    r.s.advance(1_600);
    let fx = r.s.tap_tick();
    r.look_at(&fx);
    r.wait(400);
    assert_eq!(r.what(), [DOCK, &format!("{PICTURE}.")]);
}
