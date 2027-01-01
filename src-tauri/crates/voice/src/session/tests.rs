use proptest::prelude::*;

use super::*;

/// Speech is whatever is not silent.
struct Loud;

impl Detect for Loud {
    fn speech(&mut self, window: &[f32]) -> bool {
        window.iter().any(|s| *s != 0.0)
    }
    fn reset(&mut self) {}
}

/// Drives a listener through time, in windows of 32 ms, with a model that takes `look_ms` and "hears" one word for each
/// half second of the clip.
struct Rig {
    listener: Listener<Loud>,
    now: u64,
    look_ms: u64,
    looking: Option<(u64, Look, usize)>,
    /// What the model answers, instead of the words by the length of the clip.
    says: Option<Result<String, String>>,
    looks: usize,
    open: bool,
    openings: usize,
    events: Vec<Event>,
}

const STEP_MS: u64 = 32;

impl Rig {
    fn new() -> Self {
        let mut rig = Self::loading();
        rig.input(Input::ModelReady);
        rig
    }

    fn loading() -> Self {
        Self {
            listener: Listener::new(Loud),
            now: 1_000,
            look_ms: 90,
            looking: None,
            says: None,
            looks: 0,
            open: false,
            openings: 0,
            events: Vec::new(),
        }
    }

    fn saying(text: &str) -> Self {
        let mut rig = Self::new();
        rig.says = Some(Ok(text.into()));
        rig
    }

    fn input(&mut self, input: Input) {
        for order in self
            .listener
            .hear(input, self.now, 1_700_000_000_000 + self.now)
        {
            match order {
                Order::OpenMicrophone => {
                    assert!(!self.open, "opened twice");
                    self.open = true;
                    self.openings += 1;
                }
                Order::CloseMicrophone => {
                    assert!(self.open, "closed twice");
                    self.open = false;
                }
                Order::Look(look, clip) => {
                    assert!(self.looking.is_none(), "two looks at once");
                    assert!(!clip.is_empty(), "a look at nothing");
                    self.looks += 1;
                    self.looking = Some((self.now + self.look_ms, look, clip.len()));
                }
                Order::Tell(event) => self.events.push(event),
            }
        }
        assert_eq!(self.open, self.listener.microphone);
    }

    fn step(&mut self, sample: Option<f32>) {
        self.now += STEP_MS;
        if let Some((_, look, samples)) = self.looking.take_if(|(at, ..)| *at <= self.now) {
            let words = self
                .says
                .clone()
                .unwrap_or_else(|| Ok(vec!["word"; samples.div_ceil(8_000)].join(" ")));
            self.input(Input::Looked { look, words });
        }
        match sample.filter(|_| self.open) {
            Some(sample) => self.input(Input::Sound(vec![sample; WINDOW])),
            None => self.input(Input::Tick),
        }
    }

    fn speak(&mut self, ms: u64) {
        (0..ms / STEP_MS).for_each(|_| self.step(Some(0.5)));
    }

    fn quiet(&mut self, ms: u64) {
        (0..ms / STEP_MS).for_each(|_| self.step(Some(0.0)));
    }

    /// The kinds of the events so far, which are then forgotten; partials are left out.
    fn story(&mut self) -> Vec<String> {
        let events = std::mem::take(&mut self.events);
        events.iter().filter_map(kind).collect()
    }
}

fn kind(event: &Event) -> Option<String> {
    Some(match event {
        Event::SpeechStart { .. } => "start".into(),
        Event::Partial { .. } => return None,
        Event::Speculative { text, .. } => format!("perhaps {text}"),
        Event::Final { text, .. } => format!("final {text}"),
        Event::End { reason, .. } => format!("{reason:?}"),
        Event::Error { session, code, .. } => {
            format!(
                "error {code}{}",
                if session.is_some() { "" } else { " (all)" }
            )
        }
    })
}

fn waited(events: &[Event]) -> u32 {
    events
        .iter()
        .find_map(|e| match e {
            Event::Final {
                stop_to_text_ms, ..
            } => *stop_to_text_ms,
            _ => None,
        })
        .expect("a final")
}

// Hold to talk.

#[test]
fn the_key_opens_the_microphone_before_anything_else() {
    let mut listener = Listener::new(Loud);
    let orders = listener.hear(Input::Begin, 5, 5);
    assert!(matches!(
        orders[..],
        [
            Order::OpenMicrophone,
            Order::Tell(Event::SpeechStart { seq: 0, .. })
        ]
    ));
}

#[test]
fn what_is_said_while_the_key_is_held_becomes_one_text() {
    let mut rig = Rig::saying("Click seven.");
    rig.input(Input::Begin);
    rig.quiet(300);
    rig.speak(700);
    rig.input(Input::End);
    rig.quiet(600);
    assert_eq!(rig.story(), ["start", "final Click seven.", "Final"]);
    assert!(!rig.open);
    assert_eq!(rig.openings, 1);
}

#[test]
fn speech_from_the_very_first_sample_is_in_the_clip() {
    let mut listener = Listener::new(Loud);
    listener.hear(Input::ModelReady, 0, 0);
    listener.hear(Input::Begin, 0, 0);
    let sound: Vec<f32> = (1..=4_800).map(|i| i as f32).collect();
    let orders = listener.hear(Input::Sound(sound.clone()), 300, 0);
    let clip = orders.iter().find_map(|o| match o {
        Order::Look(_, clip) => Some(clip),
        _ => None,
    });
    let whole = sound.len() / WINDOW * WINDOW;
    assert_eq!(clip, Some(&sound[..whole].to_vec()));
}

#[test]
fn the_last_sound_after_the_key_is_let_go_still_counts() {
    let mut rig = Rig::new();
    rig.input(Input::Begin);
    rig.speak(960);
    rig.input(Input::End);
    assert!(rig.open, "it stays open for the tail");
    rig.speak(96);
    rig.quiet(40);
    assert!(rig.open);
    rig.quiet(1_000);
    assert!(!rig.open);
    // 960 ms and 96 ms of speech and some quiet: more than a second. Without the tail it would be two words.
    assert_eq!(rig.story().last().unwrap(), "Final");
    let mut rig = Rig::new();
    rig.input(Input::Begin);
    rig.speak(960);
    rig.input(Input::End);
    rig.speak(160);
    rig.quiet(1_000);
    assert!(rig.story().contains(&"final word word word".to_string()));
}

#[test]
fn the_microphone_closes_soon_even_when_it_gives_nothing_more() {
    let mut rig = Rig::saying("Stop.");
    rig.input(Input::Begin);
    rig.speak(500);
    rig.input(Input::End);
    for _ in 0..TAIL_MS / STEP_MS + 1 {
        rig.step(None);
    }
    assert!(!rig.open);
    rig.quiet(300);
    assert_eq!(rig.story(), ["start", "final Stop.", "Final"]);
}

#[test]
fn a_pause_before_the_key_is_let_go_makes_the_text_immediate() {
    let mut rig = Rig::saying("Click seven.");
    rig.input(Input::Begin);
    rig.speak(700);
    rig.quiet(600);
    let looks = rig.looks;
    rig.input(Input::End);
    assert!(!rig.open, "there is no tail to wait for");
    assert_eq!(rig.looks, looks, "the last look is the text");
    assert_eq!(waited(&rig.events), 0);
    assert_eq!(
        rig.story(),
        [
            "start",
            "perhaps Click seven.",
            "final Click seven.",
            "Final"
        ]
    );
}

#[test]
fn a_held_key_without_speech_says_nothing() {
    // The model would have heard something.
    let mut rig = Rig::saying("Yeah.");
    rig.input(Input::Begin);
    rig.quiet(900);
    rig.speak(64);
    rig.quiet(900);
    rig.input(Input::End);
    rig.quiet(500);
    assert_eq!(rig.story(), ["start", "Empty"]);
    assert_eq!(rig.looks, 0);
}

#[test]
fn speech_without_words_ends_empty() {
    let mut rig = Rig::saying("");
    rig.input(Input::Begin);
    rig.speak(700);
    rig.input(Input::End);
    rig.quiet(500);
    assert_eq!(rig.story(), ["start", "Empty"]);
}

#[test]
fn a_second_press_during_the_tail_begins_a_second_utterance() {
    let mut rig = Rig::saying("Go.");
    rig.input(Input::Begin);
    rig.speak(500);
    rig.input(Input::End);
    rig.step(Some(0.5));
    rig.input(Input::Begin);
    assert_eq!(rig.openings, 1, "the microphone is still open");
    rig.speak(500);
    rig.input(Input::End);
    rig.quiet(1_000);
    // The second began before the first had its text, as the events may overlap.
    let story = rig.story();
    assert_eq!(story.iter().filter(|s| *s == "final Go.").count(), 2);
    assert_eq!(story.iter().filter(|s| *s == "Final").count(), 2);
}

#[test]
fn what_is_said_while_the_model_loads_is_understood_later() {
    let mut rig = Rig::loading();
    rig.says = Some(Ok("Open notes.".into()));
    rig.input(Input::Begin);
    rig.speak(900);
    rig.input(Input::End);
    rig.quiet(2_000);
    assert_eq!(rig.story(), ["start"]);
    rig.input(Input::ModelReady);
    rig.quiet(300);
    assert_eq!(rig.story(), ["final Open notes.", "Final"]);
}

/// The time of the limit by the sound the rig has played since `began`.
fn until_limit(rig: &mut Rig, step: impl Fn(&mut Rig)) -> u64 {
    let began = rig.now;
    while !rig
        .events
        .iter()
        .any(|e| matches!(e, Event::Error { code, .. } if code == "limit"))
    {
        assert!(rig.now - began < 200_000, "there is no limit");
        step(rig);
    }
    rig.now - began
}

#[test]
fn after_three_minutes_a_held_key_ends_by_itself_and_says_so() {
    let mut rig = Rig::saying("one");
    rig.input(Input::Begin);
    let spoken = until_limit(&mut rig, |rig| {
        if rig.now / 64 % 100 < 90 {
            rig.step(Some(0.5));
        } else {
            rig.step(Some(0.0));
        }
    });
    assert!((179_900..=180_100).contains(&spoken), "{spoken}");
    assert!(!rig.open, "a stuck key does not keep it open");
    rig.quiet(1_000);
    let story = rig.story();
    let at = story.iter().position(|s| s == "error limit").unwrap();
    let text = &story[at + 1];
    // Everything that was said counts: a part has ten to sixteen seconds.
    let parts = text.matches("one").count();
    assert!((11..=18).contains(&parts), "{text}");
    assert!(text.starts_with("final one one"));
    assert_eq!(story[at + 2..], ["Final"]);
    // Letting it go at last changes nothing, and the next press is an utterance like any other.
    rig.input(Input::End);
    rig.quiet(300);
    assert!(rig.story().is_empty());
    rig.input(Input::Begin);
    rig.speak(500);
    rig.input(Input::End);
    rig.quiet(600);
    assert_eq!(rig.story(), ["start", "final one", "Final"]);
}

#[test]
fn after_three_minutes_listening_goes_on_with_the_next_utterance() {
    let mut rig = Rig::saying("one");
    rig.input(Input::Listen(true));
    until_limit(&mut rig, |rig| rig.step(Some(0.5)));
    assert!(rig.open);
    rig.speak(1_000);
    rig.quiet(2_000);
    let story = rig.story();
    assert_eq!(story.iter().filter(|s| *s == "start").count(), 2);
    assert_eq!(story.iter().filter(|s| *s == "Final").count(), 2);
}

#[test]
fn a_voice_without_pauses_is_cut_where_it_is_quietest() {
    let mut rig = Rig::saying("and so on.");
    rig.input(Input::Begin);
    rig.speak(14_000);
    // A breath, too short for a pause and still speech for the detector.
    (0..3).for_each(|_| rig.step(Some(0.01)));
    rig.speak(4_000);
    let u = rig.listener.now.as_ref().unwrap();
    let breath = (14_000 / STEP_MS) as usize * WINDOW + 3 * WINDOW / 2;
    assert_eq!(u.earlier, breath);
    // The voice went on, so the full stop is gone.
    assert_eq!(u.parts, ["and so on"]);
}

#[test]
fn a_long_silence_in_between_costs_nothing_and_loses_nothing() {
    for (before, between) in [
        (0, 15_500),
        (0, 40_000),
        (2_000, 15_000),
        (2_000, 40_000),
        (11_000, 40_000),
    ] {
        let mut rig = Rig::saying("one");
        rig.input(Input::Begin);
        let mut longest = 0;
        rig.speak(before);
        for _ in 0..between / STEP_MS {
            rig.step(Some(0.0));
            longest = longest.max(rig.looking.map_or(0, |(_, _, clip)| clip));
        }
        rig.speak(1_500);
        rig.input(Input::End);
        rig.quiet(1_000);
        let mut story = rig.story();
        story.retain(|s| !s.starts_with("perhaps"));
        let text = if before == 0 {
            "final one"
        } else {
            "final one one"
        };
        assert_eq!(story, ["start", text, "Final"], "{before} {between}");
        // Silence is not given to the model, which sometimes hears a word in it.
        assert!(
            longest <= samples(before as usize + 1_000),
            "{before} {between}: {longest}"
        );
    }
}

#[test]
fn a_model_that_is_ready_late_still_hears_what_came_after_a_silence() {
    let mut rig = Rig::loading();
    rig.look_ms = 10;
    rig.input(Input::Begin);
    rig.speak(1_000);
    rig.quiet(25_000);
    // The part before the silence is understood only now, and somebody speaks on at once.
    rig.input(Input::ModelReady);
    rig.step(None);
    rig.speak(20_000);
    rig.input(Input::End);
    rig.quiet(3_000);
    assert_eq!(rig.story().last().unwrap(), "Final");
}

#[test]
fn looks_stay_short_however_long_somebody_speaks() {
    for pause in [0, 96, 400] {
        let mut rig = Rig::new();
        rig.look_ms = 900;
        rig.input(Input::Begin);
        let mut longest = 0;
        for _ in 0..40 {
            for _ in 0..3_000 / STEP_MS {
                rig.step(Some(0.5));
                longest = longest.max(rig.looking.map_or(0, |(_, _, clip)| clip));
            }
            rig.quiet(pause);
        }
        assert!(longest <= CUT + samples(2_500), "{longest} with {pause} ms");
        assert!(longest >= samples(8_000), "{longest} with {pause} ms");
    }
}

#[test]
fn long_speech_is_looked_at_in_parts_and_the_text_is_whole() {
    let mut rig = Rig::new();
    rig.input(Input::Begin);
    rig.says = Some(Ok("one.".into()));
    rig.speak(12_000);
    rig.quiet(480);
    rig.says = Some(Ok("two.".into()));
    rig.speak(1_000);
    while rig.looking.is_none() {
        rig.speak(STEP_MS);
    }
    let (_, _, clip) = rig.looking.unwrap();
    assert!(clip < samples(2_000), "the first part is heard again");
    rig.input(Input::End);
    rig.quiet(500);
    let committed = rig.events.iter().rev().find_map(|e| match e {
        Event::Partial { committed, .. } => Some(committed.clone()),
        _ => None,
    });
    assert_eq!(committed.as_deref(), Some("one."));
    assert!(rig.story().contains(&"final one. two.".to_string()));
}

// Partials.

#[test]
fn partials_follow_the_voice_and_come_before_the_final() {
    let mut rig = Rig::new();
    rig.input(Input::Begin);
    rig.speak(3_000);
    let partials = rig
        .events
        .iter()
        .filter(|e| matches!(e, Event::Partial { .. }))
        .count();
    assert!(partials >= 4, "{partials}");
    assert!((8..=12).contains(&rig.looks), "{} looks in 3 s", rig.looks);
    rig.input(Input::End);
    rig.quiet(500);
    let last = rig.events.len();
    assert!(matches!(rig.events[last - 2], Event::Final { .. }));
}

#[test]
fn a_slow_model_is_given_time_between_two_looks() {
    let mut rig = Rig::new();
    rig.look_ms = 600;
    rig.input(Input::Begin);
    rig.speak(9_000);
    assert!((8..=11).contains(&rig.looks), "{} looks in 9 s", rig.looks);
}

#[test]
fn no_guess_is_made_when_the_sentence_goes_on() {
    let mut rig = Rig::saying("Write a mail to");
    rig.input(Input::Begin);
    rig.speak(900);
    rig.quiet(1_000);
    assert_eq!(rig.story(), ["start"]);
}

// Listening on its own.

#[test]
fn listening_finds_one_utterance_after_the_other() {
    let mut rig = Rig::saying("Click plus.");
    rig.input(Input::Listen(true));
    assert!(rig.open);
    for _ in 0..2 {
        rig.quiet(2_000);
        rig.speak(800);
        rig.quiet(1_500);
        assert_eq!(
            rig.story(),
            ["start", "perhaps Click plus.", "final Click plus.", "Final"]
        );
    }
    rig.input(Input::Listen(false));
    assert!(!rig.open);
    assert_eq!(rig.openings, 1);
}

#[test]
fn a_click_starts_nothing() {
    let mut rig = Rig::new();
    rig.input(Input::Listen(true));
    rig.speak(96);
    rig.quiet(2_000);
    assert_eq!(rig.story(), Vec::<String>::new());
    assert_eq!(rig.looks, 0);
}

#[test]
fn a_thinking_pause_in_an_open_sentence_does_not_end_it() {
    let quiet_until_final = |text: &str| {
        let mut rig = Rig::saying(text);
        rig.input(Input::Listen(true));
        rig.speak(900);
        let since = rig.now;
        while !rig.events.iter().any(|e| matches!(e, Event::Final { .. })) {
            rig.quiet(STEP_MS);
        }
        rig.now - since
    };
    assert!((800..=900).contains(&quiet_until_final("Write a mail.")));
    assert!((1_600..=1_700).contains(&quiet_until_final("Write a mail to")));
}

#[test]
fn switching_off_right_after_speaking_still_gives_the_text() {
    let mut rig = Rig::saying("Click plus.");
    rig.input(Input::Listen(true));
    rig.speak(800);
    rig.input(Input::Listen(false));
    rig.quiet(600);
    assert!(!rig.open);
    assert_eq!(rig.story(), ["start", "final Click plus.", "Final"]);
}

#[test]
fn an_utterance_begins_half_a_second_before_the_first_speech() {
    let mut listener = Listener::new(Loud);
    listener.hear(Input::ModelReady, 0, 0);
    listener.hear(Input::Listen(true), 0, 0);
    listener.hear(Input::Sound(vec![0.0; WINDOW * 100]), 0, 0);
    let orders = listener.hear(Input::Sound(vec![1.0; WINDOW * 10]), 400, 0);
    let clip = orders
        .iter()
        .find_map(|o| match o {
            Order::Look(_, clip) => Some(clip),
            _ => None,
        })
        .expect("a look");
    assert_eq!(clip.iter().filter(|s| **s == 0.0).count(), LEAD);
}

#[test]
fn the_key_takes_over_from_listening_and_gives_back() {
    let mut rig = Rig::saying("Go.");
    rig.input(Input::Listen(true));
    rig.speak(500);
    rig.input(Input::Begin);
    assert_eq!(rig.story(), ["start", "Cancel", "start"]);
    rig.speak(500);
    rig.input(Input::End);
    rig.quiet(600);
    assert_eq!(rig.story(), ["final Go.", "Final"]);
    assert!(rig.open, "it is still listening");
    rig.speak(500);
    rig.quiet(1_500);
    assert_eq!(rig.story().last().unwrap(), "Final");
}

// Cancel, and what goes wrong.

#[test]
fn cancel_throws_away_what_is_said_and_what_waits() {
    let mut rig = Rig::saying("Delete it.");
    rig.look_ms = 2_000;
    rig.input(Input::Begin);
    rig.speak(700);
    rig.input(Input::End);
    rig.step(Some(0.0));
    rig.input(Input::Begin);
    rig.speak(300);
    rig.input(Input::Cancel);
    assert!(!rig.open);
    let story = rig.story();
    assert_eq!(story.iter().filter(|s| *s == "Cancel").count(), 2);
    rig.quiet(1_000);
    // The look that was under way is not told of any more.
    assert!(rig.events.is_empty(), "{:?}", rig.events);
    assert!(!story.iter().any(|s| s.starts_with("final")));
}

#[test]
fn cancel_leaves_listening_on() {
    let mut rig = Rig::saying("Go.");
    rig.input(Input::Listen(true));
    rig.speak(500);
    rig.input(Input::Cancel);
    assert!(rig.open);
    assert_eq!(rig.story(), ["start", "Cancel"]);
}

#[test]
fn without_a_microphone_the_utterance_fails() {
    let mut rig = Rig::new();
    rig.input(Input::Begin);
    rig.open = false;
    rig.input(Input::NoMicrophone {
        code: "permission",
        message: "no".into(),
    });
    assert_eq!(rig.story(), ["start", "error permission", "Error"]);
    rig.input(Input::End);
    rig.input(Input::Listen(true));
    rig.open = false;
    rig.input(Input::NoMicrophone {
        code: "microphone",
        message: "no".into(),
    });
    assert!(!rig.listener.listening());
    assert_eq!(rig.story(), ["error microphone (all)"]);
}

#[test]
fn a_device_that_goes_away_is_opened_once_more() {
    let mut rig = Rig::saying("Go.");
    rig.input(Input::Begin);
    rig.speak(500);
    rig.input(Input::DeviceLost);
    assert!(rig.open);
    assert_eq!(rig.openings, 2);
    rig.speak(200);
    rig.input(Input::DeviceLost);
    assert!(!rig.open);
    rig.quiet(300);
    // What was understood until then counts.
    assert_eq!(
        rig.story(),
        ["start", "error microphone (all)", "final Go.", "Final"]
    );
}

#[test]
fn a_device_that_stays_silent_is_given_up() {
    let mut rig = Rig::new();
    rig.input(Input::Listen(true));
    for _ in 0..7_000 / STEP_MS {
        rig.step(None);
    }
    assert_eq!(rig.openings, 2);
    assert!(!rig.open);
    assert!(!rig.listener.listening());
    assert_eq!(rig.story(), ["error microphone (all)"]);
}

#[test]
fn without_a_model_nothing_is_opened() {
    let mut rig = Rig::loading();
    rig.input(Input::Begin);
    rig.input(Input::NoModel("gone".into()));
    assert!(!rig.open);
    assert_eq!(
        rig.story(),
        ["start", "error model", "Error", "error model (all)"]
    );
    // The other part of the model may have loaded; that does not help.
    rig.input(Input::ModelReady);
    rig.input(Input::Begin);
    rig.input(Input::Listen(true));
    assert!(!rig.open);
    assert_eq!(rig.story(), ["error model (all)", "error model (all)"]);
}

#[test]
fn a_look_that_fails_ends_its_utterance() {
    let mut rig = Rig::new();
    rig.says = Some(Err("broken".into()));
    rig.input(Input::Begin);
    rig.speak(700);
    rig.input(Input::End);
    rig.quiet(500);
    assert_eq!(rig.story(), ["start", "error speech", "Error"]);
    assert!(!rig.open);
}

// Whatever happens.

#[derive(Clone, Debug)]
enum Step {
    Speak(u64),
    Quiet(u64),
    Nothing(u64),
    Begin,
    End,
    Listen(bool),
    Cancel,
    Lost,
    Refused,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        // Long enough to be cut, and now and then for the limit.
        1 => (150_u64..1_200).prop_map(Step::Speak),
        1 => (150_u64..1_200).prop_map(Step::Quiet),
        4 => (1_u64..60).prop_map(Step::Speak),
        4 => (1_u64..60).prop_map(Step::Quiet),
        1 => (1_u64..120).prop_map(Step::Nothing),
        3 => Just(Step::Begin),
        3 => Just(Step::End),
        2 => any::<bool>().prop_map(Step::Listen),
        1 => Just(Step::Cancel),
        1 => Just(Step::Lost),
        1 => Just(Step::Refused),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// Every utterance begins once, ends once, is counted without a gap and says nothing after its end; the microphone
    /// is open only when it is meant to be.
    #[test]
    fn every_story_is_well_formed(
        steps in prop::collection::vec(step(), 1..40),
        look_ms in 10_u64..900,
        ready_after in 0_usize..10,
    ) {
        let mut rig = Rig::loading();
        rig.look_ms = look_ms;
        let (mut held, mut listening) = (false, false);
        for (i, step) in steps.iter().enumerate() {
            if i == ready_after {
                rig.input(Input::ModelReady);
            }
            match step {
                Step::Speak(n) => rig.speak(n * STEP_MS),
                Step::Quiet(n) => rig.quiet(n * STEP_MS),
                Step::Nothing(n) => (0..*n).for_each(|_| rig.step(None)),
                Step::Begin => { rig.input(Input::Begin); held = true; }
                Step::End => { rig.input(Input::End); held = false; }
                Step::Listen(on) => { rig.input(Input::Listen(*on)); listening = *on; }
                Step::Cancel => { rig.input(Input::Cancel); held = false; }
                Step::Lost => rig.input(Input::DeviceLost),
                Step::Refused if rig.open => {
                    rig.open = false;
                    rig.input(Input::NoMicrophone { code: "microphone", message: "no".into() });
                }
                Step::Refused => {}
            }
            if !held && !listening {
                // The tail at most.
                for _ in 0..TAIL_MS / STEP_MS + 1 {
                    rig.step(None);
                }
                prop_assert!(!rig.open, "open after {step:?}");
            }
        }
        rig.input(Input::ModelReady);
        rig.input(Input::End);
        rig.input(Input::Listen(false));
        rig.quiet(40_000);
        prop_assert!(!rig.open);

        let mut stories: std::collections::BTreeMap<u64, (u32, bool)> = Default::default();
        for event in &rig.events {
            let (session, seq) = match event {
                Event::Error { session: None, .. } => continue,
                Event::SpeechStart { session, seq, .. }
                | Event::Partial { session, seq, .. }
                | Event::Speculative { session, seq, .. }
                | Event::Final { session, seq, .. }
                | Event::End { session, seq, .. }
                | Event::Error { session: Some(session), seq, .. } => (*session, *seq),
            };
            let first = matches!(event, Event::SpeechStart { .. });
            if first {
                prop_assert!(stories.keys().all(|s| *s < session), "numbers go up");
            }
            let story = stories.entry(session).or_insert((0, false));
            prop_assert_eq!(first, story.0 == 0, "a start comes first, and once");
            prop_assert_eq!(story.0, seq);
            prop_assert!(!story.1, "nothing comes after the end");
            story.0 += 1;
            story.1 = matches!(event, Event::End { .. });
        }
        prop_assert!(stories.values().all(|(_, ended)| *ended), "every utterance ends");
    }
}
