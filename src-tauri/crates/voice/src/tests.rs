//! The whole listener with a made-up microphone, and the real models on speech that the
//! voices of macOS speak into a file when the test runs (`say`). Nothing here opens a microphone or makes a sound.
//! Where a voice is missing, what needs it is skipped and says so.

use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::Receiver;
use std::sync::{LazyLock, Mutex};

use super::*;

/// 10 ms, as a device hands it over.
const PIECE: usize = SAMPLE_RATE / 100;

pub fn model_dir() -> PathBuf {
    std::env::var_os("ATLAS_SPEECH_MODEL")
        .expect("ATLAS_SPEECH_MODEL has to name the folder of the speech model")
        .into()
}

/// The voices of this Mac, one in each line, its name first.
static VOICES: LazyLock<String> = LazyLock::new(|| {
    let listed = Command::new("/usr/bin/say").args(["-v", "?"]).output();
    listed.map_or(String::new(), |l| {
        String::from_utf8_lossy(&l.stdout).into_owned()
    })
});

/// `text`, spoken by `voice` into a file that is gone afterwards. `None` where that voice is missing.
fn say(voice: &str, text: &str) -> Option<Vec<f32>> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // Asked for a voice it does not have, `say` takes another one and reports success.
    let name = format!("{voice} ");
    if !VOICES.lines().any(|line| line.starts_with(&name)) {
        // Not `eprintln`, which nobody sees when a test passes.
        let _ = writeln!(
            std::io::stderr(),
            "SKIPPED: the macOS voice {voice} is missing, so {text:.40?} is not tested"
        );
        return None;
    }
    let file = std::env::temp_dir().join(format!(
        "atlas-voice-{}-{}.wav",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let done = Command::new("/usr/bin/say")
        .args(["-v", voice])
        .args(["--file-format=WAVE", "--data-format=LEI16@16000", "-o"])
        .arg(&file)
        .arg(text)
        .status()
        .unwrap();
    let bytes = std::fs::read(&file);
    let _ = std::fs::remove_file(&file);
    assert!(done.success(), "say failed");
    Some(samples_of(&bytes.unwrap()))
}

fn samples_of(bytes: &[u8]) -> Vec<f32> {
    // 16-bit samples in the chunk called "data".
    let mut at = 12;
    loop {
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        if &bytes[at..at + 4] == b"data" {
            return bytes[at + 8..][..size]
                .chunks_exact(2)
                .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0)
                .collect();
        }
        at += 8 + size;
    }
}

/// The first `count` samples of `sound`, which begins with the `at`-th of everything, and silence after its end, with the
/// hiss that every real microphone has: in perfect silence the model mishears short words that it knows with it.
fn in_a_room(sound: &[f32], at: usize, count: usize) -> Vec<f32> {
    let spoken = sound.iter().copied().chain(std::iter::repeat(0.0));
    let hiss = (at as u32..).map(|n| n.wrapping_mul(2_654_435_761).rotate_left(13) ^ n);
    let hiss = hiss.map(|n| (n.wrapping_mul(1_664_525) >> 16) as f32 / 32_768.0 - 1.0);
    let both = spoken.zip(hiss).map(|(s, h)| s + 0.0005 * h);
    both.take(count).collect()
}

/// Plays `sound` once, at the pace of a real device, and then silence for as long as it is open.
struct MadeUp {
    sound: Vec<f32>,
    opened: Sender<Instant>,
    closed: Sender<Instant>,
}

struct Playing {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    closed: Sender<Instant>,
}

impl Source for MadeUp {
    fn open(
        &mut self,
        hand_over: Box<dyn Fn(Sound) + Send + Sync>,
    ) -> Result<Box<dyn Any + Send>, Refusal> {
        let began = Instant::now();
        self.opened.send(began).unwrap();
        let sound = std::mem::take(&mut self.sound);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            for n in 0_usize.. {
                // A piece is there when its last sample has been spoken.
                let due = Duration::from_millis(10 * (n as u64 + 1));
                std::thread::sleep(due.saturating_sub(began.elapsed()));
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                let spoken = sound.get(n * PIECE..).unwrap_or_default();
                let piece = in_a_room(spoken, n * PIECE, PIECE);
                hand_over(Sound::Samples(piece));
            }
        });
        Ok(Box::new(Playing {
            stop,
            thread: Some(thread),
            closed: self.closed.clone(),
        }))
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.thread.take().unwrap().join();
        let _ = self.closed.send(Instant::now());
    }
}

struct Loud;

impl Detect for Loud {
    fn speech(&mut self, window: &[f32]) -> bool {
        window.iter().any(|s| s.abs() > 0.01)
    }
    fn reset(&mut self) {}
}

struct Says(&'static str);

impl Recognize for Says {
    fn words(&mut self, _clip: &[f32]) -> Result<String, String> {
        Ok(self.0.into())
    }
}

struct Run {
    voice: Voice,
    events: Receiver<(Instant, Event)>,
    opened: Receiver<Instant>,
    closed: Receiver<Instant>,
}

fn run(sound: Vec<f32>, detector: Detector, load: Load, level: Option<LevelSink>) -> Run {
    let (opened_tx, opened) = mpsc::channel();
    let (closed_tx, closed) = mpsc::channel();
    let (events_tx, events) = mpsc::channel();
    let source = MadeUp {
        sound,
        opened: opened_tx,
        closed: closed_tx,
    };
    let sink = Box::new(move |event| {
        let _ = events_tx.send((Instant::now(), event));
    });
    let voice = Voice::run(Box::new(source), detector, load, level, sink).unwrap();
    Run {
        voice,
        events,
        opened,
        closed,
    }
}

fn pretend(sound: Vec<f32>, level: Option<LevelSink>) -> Run {
    run(
        sound,
        Box::new(|| Ok(Box::new(Loud))),
        Box::new(|| Ok(Box::new(Says("Click seven.")))),
        level,
    )
}

const LONG_ENOUGH: Duration = Duration::from_secs(20);

/// The events up to the next end of an utterance.
fn utterance(run: &Run) -> Vec<(Instant, Event)> {
    let mut all = Vec::new();
    loop {
        let event = run.events.recv_timeout(LONG_ENOUGH).expect("an end");
        let over = matches!(event.1, Event::End { .. });
        all.push(event);
        if over {
            return all;
        }
    }
}

fn final_text(events: &[(Instant, Event)]) -> Option<&str> {
    events.iter().find_map(|(_, e)| match e {
        Event::Final { text, .. } => Some(text.as_str()),
        _ => None,
    })
}

#[test]
fn from_the_key_to_the_text() {
    let levels = Arc::new(Mutex::new(Vec::new()));
    let heard = levels.clone();
    let level: LevelSink = Box::new(move |l| heard.lock().unwrap().push(l));
    let run = pretend(vec![0.1; SAMPLE_RATE / 2], Some(level));
    assert!(run.opened.try_recv().is_err(), "open before the key");
    run.voice.talk_begin();
    run.opened.recv_timeout(LONG_ENOUGH).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert!(run.closed.try_recv().is_err(), "closed under the key");
    run.voice.talk_end();
    let events = utterance(&run);
    assert_eq!(final_text(&events), Some("Click seven."));
    run.closed.recv_timeout(LONG_ENOUGH).unwrap();
    assert!(run.opened.try_recv().is_err(), "opened again");
    // 0.1 is 20 dB below full.
    let levels = levels.lock().unwrap();
    assert!(levels.len() >= 5);
    assert!((levels[1] - 0.667).abs() < 0.01, "{levels:?}");
}

#[test]
fn stop_closes_the_microphone_before_it_returns() {
    let run = pretend(vec![0.1; SAMPLE_RATE], None);
    run.voice.set_listening(true);
    run.opened.recv_timeout(LONG_ENOUGH).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(run.voice.listening());
    run.voice.stop();
    assert!(run.closed.try_recv().is_ok());
    let all: Vec<Event> = run.events.try_iter().map(|(_, e)| e).collect();
    let cancelled = Event::End {
        session: 0,
        seq: 0,
        ts_ms: 0,
        reason: EndReason::Cancel,
    };
    let last = all.last().expect("an utterance had begun");
    assert!(
        matches!(
            (last, &cancelled),
            (Event::End { reason: a, .. }, Event::End { reason: b, .. }) if a == b
        ),
        "{last:?}"
    );
}

#[test]
fn a_model_that_does_not_load_is_told() {
    let run = run(
        Vec::new(),
        Box::new(|| Ok(Box::new(Loud))),
        Box::new(|| Err("decoder.int8.onnx is missing or not complete".into())),
        None,
    );
    let (_, event) = run.events.recv_timeout(LONG_ENOUGH).unwrap();
    assert!(matches!(&event, Event::Error { session: None, code, .. } if code == "model"));
}

#[test]
fn an_incomplete_model_is_refused_before_the_library_sees_it() {
    let empty = std::env::temp_dir().join(format!("atlas-voice-test-{}", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::write(empty.join("encoder.int8.onnx"), b"half").unwrap();
    let why = Parakeet::load(&empty).err();
    std::fs::remove_dir_all(&empty).unwrap();
    assert_eq!(
        why.as_deref(),
        Some("encoder.int8.onnx is missing or not complete")
    );
}

/// Where the speech is in `sound`, window by window.
fn speech(detector: &mut Silero, sound: &[f32]) -> Vec<bool> {
    sound
        .chunks_exact(WINDOW)
        .map(|w| detector.speech(w))
        .collect()
}

#[test]
fn the_detector_finds_speech() {
    let (Some(two_words), Some(one_word)) = (
        say("Samantha", "open calculator"),
        say(STOP.voice, STOP.spoken),
    ) else {
        return;
    };
    let mut detector = Silero::load().unwrap();
    let mut sound = vec![0.0; SAMPLE_RATE];
    sound.extend(two_words);
    sound.extend(vec![0.0; SAMPLE_RATE]);
    let found = speech(&mut detector, &sound);
    let loud: Vec<bool> = sound
        .chunks_exact(WINDOW)
        .map(|w| w.iter().any(|s| s.abs() > 0.02))
        .collect();
    let ends = |of: &[bool]| {
        let first = of.iter().position(|s| *s).expect("something");
        (first, of.iter().rposition(|s| *s).unwrap())
    };
    let ((first, last), (from, to)) = (ends(&found), ends(&loud));
    // A word is noticed a little late, which the half second before an utterance makes up for.
    assert!(
        (from..from + 15).contains(&first),
        "{first}, loud from {from}"
    );
    assert!((to - 4..to + 8).contains(&last), "{last}, loud to {to}");

    // A word that begins with the first sample is noticed just as well.
    detector.reset();
    let count = speech(&mut detector, &one_word)
        .iter()
        .filter(|s| **s)
        .count();
    assert!(count >= 10, "{count} windows of speech in half a second");
}

#[test]
fn the_detector_hears_no_speech_in_a_hiss() {
    let mut detector = Silero::load().unwrap();
    // As loud as soft speech.
    let mut random = 1_u32;
    let hiss: Vec<f32> = (0..2 * SAMPLE_RATE)
        .map(|_| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (random >> 16) as f32 / 65_536.0 * 0.04 - 0.02
        })
        .collect();
    assert!(!speech(&mut detector, &hiss).contains(&true));
}

struct Request {
    voice: &'static str,
    spoken: &'static str,
    words: &'static str,
}

const fn request(voice: &'static str, spoken: &'static str, words: &'static str) -> Request {
    Request {
        voice,
        spoken,
        words,
    }
}

/// Only requests that the model knows for sure; `short_requests_lose_nothing_on_the_way` has the hard ones.
const CLICK_SEVEN: Request = request("Samantha", "click seven", "click seven");
const STOP: Request = request("Samantha", "stop", "stop");
const WITH_PAUSE: Request = request(
    "Samantha",
    "Write a mail to [[slnc 900]] Anna that the meeting is at three.",
    "write a mail to anna that the meeting is at three",
);
const LONG_REQUEST: Request = request(
    "Daniel",
    "Open my notes and make a new note with the title shopping list, then add milk, bread and a dozen eggs to it, and \
     after that show me the calendar for next week.",
    "open my notes and make a new note with the title shopping list then add milk bread and a dozen eggs to it and \
     after that show me the calendar for next week",
);
const REQUESTS: [Request; 8] = [
    STOP,
    CLICK_SEVEN,
    request("Samantha", "click equals", "click equals"),
    request("Samantha", "open calculator", "open calculator"),
    request("Samantha", "write a mail to", "write a mail to"),
    request(
        "Samantha",
        "Open the calculator and click seven, then click plus.",
        "open the calculator and click seven then click plus",
    ),
    WITH_PAUSE,
    LONG_REQUEST,
];

/// Lower case, without punctuation, figures as words.
fn plain(text: &str) -> String {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| match w {
            "3" => "three",
            "7" => "seven",
            w => w,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn real(sound: Vec<f32>) -> Run {
    let run = run(
        sound,
        Box::new(|| Ok(Box::new(Silero::load()?))),
        Box::new(|| Ok(Box::new(Parakeet::load(&model_dir())?))),
        None,
    );
    // Loading takes about a second; the sound only begins when the microphone opens.
    std::thread::sleep(Duration::from_secs(3));
    run
}

fn ms(from: Instant, to: Instant) -> i64 {
    match to.checked_duration_since(from) {
        Some(after) => after.as_millis() as i64,
        None => -(from.duration_since(to).as_millis() as i64),
    }
}

/// Holds the key while each request is spoken and lets it go at its end, at the pace of a real voice, and prints how long
/// everything took.
#[test]
#[ignore = "needs the speech model: ATLAS_SPEECH_MODEL names its folder"]
fn held_requests_are_understood() {
    println!(
        "request, its seconds | key to open | key to first partial | partials | key up to text (ms)"
    );
    for Request {
        voice,
        spoken,
        words,
    } in REQUESTS
    {
        let Some(sound) = say(voice, spoken) else {
            continue;
        };
        let seconds = sound.len() as f32 / SAMPLE_RATE as f32;
        let run = real(sound);
        let down = Instant::now();
        run.voice.talk_begin();
        let opened = run.opened.recv_timeout(LONG_ENOUGH).unwrap();
        std::thread::sleep(Duration::from_secs_f32(seconds));
        let up = Instant::now();
        run.voice.talk_end();
        let events = utterance(&run);
        let partials: Vec<_> = events
            .iter()
            .filter_map(|(at, e)| match e {
                Event::Partial {
                    committed,
                    tentative,
                    ..
                } => Some((*at, committed.as_str(), tentative.as_str())),
                _ => None,
            })
            .collect();
        for (at, committed, tentative) in &partials {
            println!("    {:5} {committed}|{tentative}", ms(opened, *at));
        }
        let text = final_text(&events).unwrap_or_default();
        let at = events[events.len() - 1].0;
        println!(
            "{spoken:.20} {seconds:.1} | {} | {:?} | {} | {} | {text}",
            ms(down, opened),
            partials.first().map(|p| ms(down, p.0)),
            partials.len(),
            ms(up, at),
        );
        assert_eq!(plain(text), words);
        // Whatever was committed stands in the text.
        if let Some((_, committed, _)) = partials.last() {
            assert!(words.starts_with(&plain(committed)), "{committed}");
        }
    }
}

/// Listens on its own to three requests with quiet between them, one of which holds a pause of nearly a second.
#[test]
#[ignore = "needs the speech model: ATLAS_SPEECH_MODEL names its folder"]
fn listening_understands_one_request_after_the_other() {
    let requests = [CLICK_SEVEN, WITH_PAUSE, STOP];
    let mut sound = vec![0.0; SAMPLE_RATE];
    for r in &requests {
        let Some(said) = say(r.voice, r.spoken) else {
            return;
        };
        sound.extend(said);
        sound.extend(vec![0.0; 2 * SAMPLE_RATE]);
    }
    let run = real(sound);
    run.voice.set_listening(true);
    for r in &requests {
        let events = utterance(&run);
        assert_eq!(plain(final_text(&events).unwrap_or_default()), r.words);
        for (_, event) in &events {
            if let Event::Final {
                text,
                stop_to_text_ms,
                ..
            } = event
            {
                println!("{text} {stop_to_text_ms:?} ms after the pause was long enough");
            }
        }
    }
}

/// How long one look takes, by the length of the clip.
#[test]
#[ignore = "needs the speech model: ATLAS_SPEECH_MODEL names its folder"]
fn how_long_a_look_takes() {
    let Some(speech) = say(LONG_REQUEST.voice, LONG_REQUEST.spoken) else {
        return;
    };
    let began = Instant::now();
    let mut model = Parakeet::load(&model_dir()).unwrap();
    println!("loaded in {:?}", began.elapsed());
    let long: Vec<f32> = speech.into_iter().cycle().take(180 * SAMPLE_RATE).collect();
    for seconds in [0.5, 1.0, 2.0, 3.0, 5.0, 8.0, 12.0, 16.0, 30.0, 90.0, 180.0] {
        let sound = &long[..(seconds * SAMPLE_RATE as f32) as usize];
        // The long ones show why an utterance is heard in parts.
        let times = if seconds > 20.0 { 1 } else { 7 };
        let mut took: Vec<u128> = (0..times)
            .map(|_| {
                let began = Instant::now();
                model.words(sound).unwrap();
                began.elapsed().as_millis()
            })
            .collect();
        took.sort_unstable();
        println!(
            "{seconds:4} s: {} ms (slowest {})",
            took[times / 2],
            took[times - 1]
        );
    }
}

/// Words of `right` that are missing, too many or others in `heard`.
fn mistakes(right: &str, heard: &str) -> usize {
    let heard: Vec<&str> = heard.split(' ').collect();
    let mut row: Vec<usize> = (0..=heard.len()).collect();
    for (i, word) in right.split(' ').enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (n, other) in heard.iter().enumerate() {
            let swap = diagonal + usize::from(word != *other);
            diagonal = row[n + 1];
            row[n + 1] = swap.min(diagonal + 1).min(row[n] + 1);
        }
    }
    row[heard.len()]
}

const LONG: &str = "Open my notes and make a new page for the trip. Write that the train leaves on Friday morning, and that we \
    need two seats near the window. Then look for a small hotel close to the river, not too far from the station. Put the \
    three best ones in a list with the price for one night. After that, open the calendar and move the dinner on Saturday \
    to Sunday evening. Tell my brother in a short message that we will be late, and ask whether he can bring the old \
    camera. Go back to the page and add what we have to pack: warm socks, a raincoat, the blue bag, two books and \
    something to eat on the way. ";

/// `sound` while the key is held, which is let go at its end: what is told, and each look (when, samples, milliseconds).
/// Time goes as fast as the model allows; the clock counts the sound and, for each look, what it really took.
fn held_through(model: &mut Parakeet, sound: &[f32]) -> (Vec<Event>, Vec<(u64, usize, u64)>) {
    let mut listener = Listener::new(Silero::load().unwrap());
    let mut looks: Vec<(u64, usize, u64)> = Vec::new();
    let mut answer: Option<(u64, Look, String)> = None;
    let mut now = 0;
    let mut orders = listener.hear(Input::ModelReady, now, 0);
    orders.extend(listener.hear(Input::Begin, now, 0));
    let mut events = Vec::new();
    let mut released = None;
    for n in 0.. {
        for order in orders.drain(..) {
            match order {
                Order::Look(look, clip) => {
                    let began = Instant::now();
                    let words = model.words(&clip).unwrap();
                    let took = began.elapsed().as_millis() as u64;
                    looks.push((now, clip.len(), took));
                    answer = Some((now + took, look, words));
                }
                Order::Tell(event) => events.push(event),
                _ => {}
            }
        }
        if matches!(events.last(), Some(Event::End { .. })) {
            break;
        }
        now = 32 * (n as u64 + 1);
        if let Some((_, look, words)) = answer.take_if(|(at, ..)| *at <= now) {
            orders.extend(listener.hear(
                Input::Looked {
                    look,
                    words: Ok(words),
                },
                now,
                0,
            ));
        }
        let spoken = sound.get(n * WINDOW..).unwrap_or_default();
        if spoken.is_empty() && released.is_none() {
            released = Some(now);
            orders.extend(listener.hear(Input::End, now, 0));
        }
        let window = in_a_room(spoken, n * WINDOW, WINDOW);
        orders.extend(listener.hear(Input::Sound(window), now, 0));
    }
    (events, looks)
}

fn final_of(events: &[Event]) -> Option<(&str, Option<u32>)> {
    events.iter().find_map(|e| match e {
        Event::Final {
            text,
            stop_to_text_ms,
            ..
        } => Some((text.as_str(), *stop_to_text_ms)),
        _ => None,
    })
}

/// Somebody who speaks for three minutes, with pauses and without any: what every look costs, and whether the words are
/// right.
#[test]
#[ignore = "needs the speech model: ATLAS_SPEECH_MODEL names its folder"]
fn three_minutes_stay_cheap_and_right() {
    let mut model = Parakeet::load(&model_dir()).unwrap();
    for (kind, text) in [
        ("with pauses", LONG.repeat(6)),
        ("without", LONG.repeat(6).replace(['.', ',', ':'], "")),
    ] {
        let Some(sound) = say("Samantha", &text) else {
            return;
        };
        println!("{kind}: {} s of speech", sound.len() / SAMPLE_RATE);

        let (events, looks) = held_through(&mut model, &sound);
        for (from, to) in [(0, 30), (30, 90), (90, 180)] {
            let here: Vec<_> = looks
                .iter()
                .filter(|(at, ..)| (from * 1_000..to * 1_000).contains(at))
                .collect();
            let total: u64 = here.iter().map(|l| l.2).sum();
            println!(
                "  {from:3} to {to:3} s: {} looks, {} ms each, slowest {} ms, longest clip {:.1} s, model busy {} %",
                here.len(),
                total / here.len().max(1) as u64,
                here.iter().map(|l| l.2).max().unwrap_or(0),
                here.iter().map(|l| l.1).max().unwrap_or(0) as f32 / SAMPLE_RATE as f32,
                total / (to - from) / 10,
            );
        }
        let limit = events
            .iter()
            .any(|e| matches!(e, Event::Error { code, .. } if code == "limit"));
        let (heard, waited) = final_of(&events).expect("a final");
        let heard = plain(heard);
        // What was said after the limit is not expected.
        let count = heard.split(' ').count();
        let right: Vec<String> = plain(&text).split(' ').map(String::from).collect();
        let right = right[..count.min(right.len())].join(" ");
        let wrong = mistakes(&right, &heard);
        println!("  limit reached: {limit}; final {waited:?} ms after the end; {wrong} of {count} words wrong");
        assert!(wrong * 10 < count, "{heard}");
    }
}

/// Of a few words the model mishears some, whatever is done with the sound. Hearing them piece by piece while the key is
/// held must not add to that: the same words have to come out as from the whole recording at once.
#[test]
#[ignore = "needs the speech model: ATLAS_SPEECH_MODEL names its folder"]
fn short_requests_lose_nothing_on_the_way() {
    const SHORT: [&str; 15] = [
        "stop",
        "yes",
        "no",
        "click seven",
        "click three",
        "click plus",
        "open notes",
        "scroll down",
        "undo that",
        "send it",
        "close the window",
        "open the calculator",
        "new tab",
        "search for shoes",
        "play some music",
    ];
    let mut model = Parakeet::load(&model_dir()).unwrap();
    let (mut at_once, mut held, mut all) = (0, 0, 0);
    for voice in [
        "Samantha", "Daniel", "Karen", "Moira", "Fred", "Rishi", "Tessa",
    ] {
        for request in SHORT {
            let Some(said) = say(voice, request) else {
                continue;
            };
            let loud = |s: &f32| s.abs() > 0.01;
            let (from, to) = (said.iter().position(loud), said.iter().rposition(loud));
            // The key goes down a quarter of a second before the first word and up with the end of the last.
            let mut sound = vec![0.0; SAMPLE_RATE / 4];
            sound.extend(&said[from.unwrap()..to.unwrap()]);
            let whole = in_a_room(&sound, 0, sound.len() + SAMPLE_RATE * 150 / 1_000);
            let whole = plain(&model.words(&whole).unwrap());
            let (events, _) = held_through(&mut model, &sound);
            let text = final_of(&events).map_or(String::new(), |(text, _)| plain(text));
            all += 1;
            at_once += usize::from(whole != request);
            held += usize::from(text != request);
            if text != whole {
                println!("{voice}, {request}: {text} while held, {whole} at once");
            }
        }
    }
    println!("{all} requests: {held} misheard while held, {at_once} at once");
    // With every voice there are 105, and the three leave room for chance.
    assert!(held <= at_once + 3);
}
