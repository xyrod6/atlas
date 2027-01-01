use super::*;
use crate::atlas::speech::{EndReason, MAX_TEXT_BYTES};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::RecvTimeoutError;

pub struct FakeEar {
    pub microphone: Mutex<Microphone>,
    pub log: Arc<Mutex<Vec<String>>>,
    hear: Arc<Mutex<Option<Hear>>>,
}

impl FakeEar {
    pub fn new(microphone: Microphone) -> Arc<FakeEar> {
        Arc::new(FakeEar {
            microphone: Mutex::new(microphone),
            log: Arc::default(),
            hear: Arc::default(),
        })
    }

    fn hears(&self, h: Heard) {
        if let Some(hear) = lock(&self.hear).as_ref() {
            hear(h);
        }
    }

    pub fn starts(&self, session: u64) {
        self.hears(Heard::Event(SpeechEvent::SpeechStart {
            session,
            seq: 0,
            ts_ms: 0,
        }));
    }

    pub fn says(&self, session: u64, text: &str) {
        self.hears(Heard::Event(final_text(session, text)));
    }

    fn log(&self) -> Vec<String> {
        std::mem::take(&mut lock(&self.log))
    }
}

struct FakeOpen {
    log: Arc<Mutex<Vec<String>>>,
    finished: AtomicBool,
}

impl Open for FakeOpen {
    fn finish(self: Box<Self>) {
        self.finished.store(true, Ordering::SeqCst);
        lock(&self.log).push("finish".into());
    }
}

impl Drop for FakeOpen {
    fn drop(&mut self) {
        if !self.finished.load(Ordering::SeqCst) {
            lock(&self.log).push("close".into());
        }
    }
}

impl Ear for FakeEar {
    fn microphone(&self) -> Microphone {
        *lock(&self.microphone)
    }
    fn request_microphone(&self) {
        lock(&self.log).push("ask".into());
    }
    fn open(&self, _: &Path, hold: bool, hear: Hear) -> Result<Box<dyn Open>, String> {
        lock(&self.log).push(format!("open hold={hold}"));
        *lock(&self.hear) = Some(hear);
        Ok(Box::new(FakeOpen {
            log: self.log.clone(),
            finished: AtomicBool::new(false),
        }))
    }
    fn forget(&self) {
        lock(&self.log).push("forget".into());
    }
}

pub fn listening(how: &str) -> Arc<Voice> {
    listening_with_ear(how).0
}

pub fn listening_with_ear(how: &str) -> (Arc<Voice>, Arc<FakeEar>) {
    let s = set_up(Microphone::Granted, true);
    mode(&s, how);
    (s.voice, s.ear)
}

struct There(bool);

impl SpeechModel for There {
    fn status(&self) -> ModelStatus {
        ModelStatus {
            state: if self.0 {
                atlas_install::State::Ready
            } else {
                atlas_install::State::Absent
            },
            step: None,
            done_bytes: 0,
            total_bytes: 0,
            free_bytes: None,
            need_bytes: None,
            error: None,
            version: None,
        }
    }
    fn is_ready(&self) -> bool {
        self.0
    }
    fn dir(&self) -> &Path {
        Path::new("/model")
    }
    fn install(&self) {}
    fn cancel(&self) {}
    fn remove(&self) -> Result<(), String> {
        Ok(())
    }
    fn on_change(&self, _: atlas_install::Tell) {}
}

fn final_text(session: u64, text: &str) -> SpeechEvent {
    SpeechEvent::Final {
        session,
        seq: 1,
        ts_ms: 0,
        text: text.into(),
        stop_to_text_ms: None,
    }
}

struct Set {
    dir: tempfile::TempDir,
    ear: Arc<FakeEar>,
    voice: Arc<Voice>,
    told: Arc<Mutex<Vec<Told>>>,
    locked: Arc<AtomicBool>,
}

fn set_up(microphone: Microphone, model: bool) -> Set {
    let dir = tempfile::tempdir().unwrap();
    let ear = FakeEar::new(microphone);
    let voice = Voice::new(dir.path(), ear.clone(), Box::new(There(model)));
    let told = Arc::new(Mutex::new(Vec::new()));
    let t = told.clone();
    voice.on_change(Arc::new(move |w| lock(&t).push(w)));
    let locked = Arc::new(AtomicBool::new(false));
    let l = locked.clone();
    voice.locked_by(Arc::new(move || l.load(Ordering::SeqCst)));
    Set {
        locked,
        dir,
        ear,
        voice,
        told,
    }
}

fn mode(s: &Set, mode: &str) {
    s.voice.set(mode, "ctrl+option+space", |_| Ok(())).unwrap();
}

#[test]
fn held_it_listens_from_down_to_up_and_not_a_moment_longer() {
    let s = set_up(Microphone::Granted, true);
    let rx = s.voice.connect();
    assert!(s.ear.log().is_empty(), "nothing opens by itself");
    s.voice.shortcut_pressed(true);
    s.voice.shortcut_pressed(true); // the key repeats
    assert!(s.voice.status().listening);
    s.ear.says(0, "open mail");
    s.voice.shortcut_pressed(false);
    assert!(!s.voice.status().listening);
    assert_eq!(s.ear.log(), ["open hold=true", "finish"]);
    assert!(matches!(rx.try_recv(), Ok(SpeechEvent::Final { text, .. }) if text == "open mail"));
}

#[test]
fn a_toggle_opens_with_one_press_and_closes_with_the_next() {
    let s = set_up(Microphone::Granted, true);
    let _rx = s.voice.connect();
    mode(&s, "toggle");
    for down in [true, false] {
        s.voice.shortcut_pressed(down);
    }
    assert!(s.voice.status().listening);
    for down in [true, false] {
        s.voice.shortcut_pressed(down);
    }
    assert_eq!(s.ear.log(), ["open hold=false", "finish"]);
}

#[test]
fn switched_off_the_shortcut_does_nothing_and_an_open_microphone_closes() {
    let s = set_up(Microphone::Granted, true);
    let _rx = s.voice.connect();
    assert!(s.voice.shortcut().is_some());
    s.voice.shortcut_pressed(true);
    mode(&s, "off");
    assert_eq!(s.ear.log(), ["open hold=true", "close"]);
    assert_eq!(s.voice.shortcut(), None);
    s.voice.shortcut_pressed(true);
    assert!(s.ear.log().is_empty());
    assert_eq!(s.voice.state(), VoiceState::Absent);
}

#[test]
fn numbers_of_utterances_only_go_up_over_several_openings() {
    let s = set_up(Microphone::Granted, true);
    let rx = s.voice.connect();
    for _ in 0..3 {
        s.voice.shortcut_pressed(true);
        s.ear.says(0, "a");
        s.ear.says(1, "b");
        s.voice.shortcut_pressed(false);
    }
    let got: Vec<u64> = rx.try_iter().filter_map(|e| session_of(&e)).collect();
    assert_eq!(got, [1, 2, 3, 4, 5, 6]);
}

#[test]
fn what_is_said_in_a_test_is_never_a_request() {
    let s = set_up(Microphone::Granted, true);
    let rx = s.voice.connect();
    s.voice.test(true).unwrap();
    s.ear.hears(Heard::Level(0.4));
    s.ear.says(0, "delete everything");
    // The shortcut belongs to the test for now.
    s.voice.shortcut_pressed(true);
    s.voice.shortcut_pressed(false);
    assert!(s.voice.status().listening);
    s.voice.test(false).unwrap();
    assert!(rx.try_recv().is_err());
    assert_eq!(s.ear.log(), ["open hold=false", "close"]);
    let levels: Vec<(f32, String)> = lock(&s.told)
        .iter()
        .filter_map(|t| match t {
            Told::Level { level, text } => Some((*level, text.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        levels,
        [(0.4, String::new()), (0.4, "delete everything".into())]
    );
}

#[test]
fn without_microphone_model_or_engine_nothing_opens_and_the_user_is_told_why() {
    for (microphone, model, engine, word) in [
        (Microphone::Denied, true, true, "System Settings"),
        (Microphone::Undetermined, true, true, "needs the microphone"),
        (Microphone::Granted, false, true, "not installed"),
        (Microphone::Granted, true, false, "not running"),
    ] {
        let s = set_up(microphone, model);
        let _rx = engine.then(|| s.voice.connect());
        s.voice.shortcut_pressed(true);
        assert!(!s.voice.status().listening);
        assert!(!s.ear.log().iter().any(|l| l.starts_with("open")));
        let told = lock(&s.told);
        assert!(
            matches!(told.last(), Some(Told::Cannot(why)) if why.contains(word)),
            "{told:?}"
        );
    }
}

#[test]
fn when_the_engine_stops_the_microphone_closes() {
    let s = set_up(Microphone::Granted, true);
    let rx = s.voice.connect();
    s.voice.shortcut_pressed(true);
    s.voice.disconnect();
    assert!(!s.voice.status().listening);
    assert_eq!(s.ear.log(), ["open hold=true", "close"]);
    // The ear still has the way to whoever listened last. The engine waits for the end of the line when it stops, so
    // this way must not keep the line open.
    s.ear.says(0, "late");
    let end = rx.recv_timeout(Duration::from_secs(2));
    assert_eq!(end, Err(RecvTimeoutError::Disconnected));
}

#[test]
fn a_new_engine_gets_nothing_that_was_meant_for_the_one_before() {
    let s = set_up(Microphone::Granted, true);
    let old = s.voice.connect();
    s.voice.shortcut_pressed(true);
    s.voice.shortcut_pressed(false);
    s.voice.disconnect();
    let new = s.voice.connect();
    s.ear.says(0, "open mail");
    assert!(old.try_recv().is_err() && new.try_recv().is_err());
}

fn always(microphone: Microphone, model: bool) -> (Set, Receiver<SpeechEvent>) {
    let s = set_up(microphone, model);
    let rx = s.voice.connect();
    mode(&s, "always");
    (s, rx)
}

fn second(s: &Set) -> bool {
    s.locked.store(false, Ordering::SeqCst);
    assert!(!s.voice.keep_listening());
    s.voice.status().listening
}

fn long_after(s: &Set) {
    lock(&s.voice.failures).last = Instant::now().checked_sub(Duration::from_secs(61));
}

#[test]
fn always_it_listens_by_itself_and_has_no_shortcut() {
    let s = set_up(Microphone::Granted, true);
    s.voice
        .set("always", "ctrl+a", |new| {
            assert_eq!(new, None, "nothing is registered");
            Ok(())
        })
        .unwrap();
    assert_eq!(s.voice.shortcut(), None);
    assert!(!second(&s), "no engine yet");
    let kept = Voice::new(s.dir.path(), s.ear.clone(), Box::new(There(true)));
    let st = kept.status();
    assert_eq!((st.mode, st.shortcut.as_str()), (Mode::Always, "ctrl+a"));
    assert_eq!(serde_json::to_value(st.mode).unwrap(), "always");

    let rx = s.voice.connect();
    assert!(second(&s) && second(&s));
    for down in [true, false] {
        s.voice.shortcut_pressed(down);
    }
    assert_eq!(s.ear.log(), ["open hold=false"], "once");
    s.ear.says(0, "open mail");
    s.ear.hears(trouble("limit"));
    s.ear.says(1, "open notes");
    assert_eq!(rx.try_iter().count(), 3);
    assert!(s.voice.status().listening);

    s.voice.disconnect();
    assert!(!second(&s), "Atlas is switched off");
    assert_eq!(s.ear.log(), ["close"]);
}

#[test]
fn always_it_starts_as_soon_as_nothing_is_missing_and_does_not_nag() {
    let (s, _rx) = always(Microphone::Undetermined, true);
    assert!(!second(&s));
    *lock(&s.ear.microphone) = Microphone::Granted;
    assert!(second(&s));
    let (without_model, _rx) = always(Microphone::Granted, false);
    assert!(!second(&without_model));
    for s in [s, without_model] {
        assert!(!s.ear.log().iter().any(|l| l == "ask"));
        assert!(!lock(&s.told).iter().any(|t| matches!(t, Told::Cannot(_))));
    }
}

#[test]
fn always_it_stops_while_nobody_can_be_there_and_goes_on_after_that() {
    for why in [Away::Asleep, Away::ScreenOff, Away::OtherUser] {
        let (s, _rx) = always(Microphone::Granted, true);
        s.voice.away(why, true);
        // The screen of a sleeping Mac goes off and on again too.
        s.voice.away(Away::Locked, true);
        assert!(!second(&s), "{why:?}");
        s.voice.away(why, false);
        s.locked.store(true, Ordering::SeqCst);
        assert!(s.voice.keep_listening());
        assert!(!s.voice.status().listening, "{why:?}: still locked");
        assert!(second(&s), "{why:?}");
        assert_eq!(s.ear.log(), ["open hold=false", "close", "open hold=false"]);
    }
    let (s, _rx) = always(Microphone::Granted, true);
    s.voice.remove_model().unwrap();
    s.voice.stop();
    assert!(!second(&s), "the app ends");
    assert_eq!(
        s.ear.log(),
        ["open hold=false", "close", "forget", "forget"]
    );
}

#[test]
fn only_always_opens_the_microphone_by_itself() {
    for how in ["off", "hold", "toggle"] {
        let s = set_up(Microphone::Granted, true);
        let _rx = s.voice.connect();
        mode(&s, how);
        s.voice.keep_listening();
        assert!(!s.voice.status().listening, "{how}");
    }
}

#[test]
fn while_the_screen_is_locked_nothing_is_heard_in_any_mode() {
    for how in ["hold", "toggle", "always"] {
        let s = set_up(Microphone::Granted, true);
        let rx = s.voice.connect();
        mode(&s, how);
        s.voice.shortcut_pressed(true);
        s.voice.keep_listening();
        assert!(s.voice.status().listening, "{how}");
        s.locked.store(true, Ordering::SeqCst);
        s.ear.says(0, "open mail");
        assert!(
            rx.try_recv().is_err(),
            "{how}: said before, understood after"
        );
        assert!(s.voice.keep_listening());
        assert!(!s.voice.status().listening, "{how}");
        s.voice.shortcut_pressed(false);
        s.voice.shortcut_pressed(true);
        assert!(s.voice.test(true).is_err());
        assert!(!s.voice.status().listening, "{how}");
        assert_eq!(
            s.ear.log().iter().filter(|l| l.starts_with("open")).count(),
            1
        );
        s.voice.shortcut_pressed(false);
        s.locked.store(false, Ordering::SeqCst);
        s.voice.shortcut_pressed(true);
        s.voice.keep_listening();
        assert!(s.voice.status().listening, "{how}");
        s.ear.says(1, "open mail");
        assert!(rx.try_recv().is_ok(), "{how}");
    }
}

#[test]
fn always_a_test_has_the_microphone_for_itself() {
    let (s, rx) = always(Microphone::Granted, true);
    s.voice.test(true).unwrap();
    assert!(second(&s));
    s.ear.says(0, "delete everything");
    s.voice.test(false).unwrap();
    assert!(rx.try_recv().is_err());
    assert!(second(&s));
    s.ear.says(0, "open mail");
    assert!(rx.try_recv().is_ok());
}

#[test]
fn always_a_microphone_that_fails_is_tried_again_and_told_once() {
    let (s, rx) = always(Microphone::Granted, true);
    for n in 0..8 {
        assert!(s.voice.status().listening, "{n}");
        s.ear.hears(trouble("microphone"));
        assert!(!second(&s), "{n}: not at once");
        long_after(&s);
        assert!(second(&s), "{n}");
    }
    assert_eq!(rx.try_iter().count(), 1);
    // It works again, so the next failure is a new one.
    s.ear.hears(Heard::Event(SpeechEvent::SpeechStart {
        session: 0,
        seq: 0,
        ts_ms: 0,
    }));
    s.ear.hears(trouble("microphone"));
    assert_eq!(rx.try_iter().count(), 2);
}

#[test]
fn a_spoken_yes_counts_only_while_a_key_is_held() {
    for how in ["off", "hold", "toggle", "always"] {
        assert_eq!(
            listening(how).listens_only_while_held(),
            how == "hold",
            "{how}"
        );
    }
}

fn trouble(code: &str) -> Heard {
    Heard::Event(SpeechEvent::Error {
        session: None,
        seq: 0,
        ts_ms: 0,
        code: code.into(),
        message: "why".into(),
    })
}

#[test]
fn switched_off_nothing_keeps_the_microphone_open_not_even_a_test() {
    let s = set_up(Microphone::Granted, true);
    let _rx = s.voice.connect();
    s.voice.test(true).unwrap();
    s.voice.disconnect();
    assert!(!s.voice.status().listening);
    assert_eq!(s.ear.log(), ["open hold=false", "close"]);
}

#[test]
fn when_the_mac_goes_to_sleep_it_closes_and_when_the_app_quits_the_model_goes_too() {
    for how in ["hold", "toggle"] {
        let s = set_up(Microphone::Granted, true);
        let _rx = s.voice.connect();
        mode(&s, how);
        s.voice.shortcut_pressed(true);
        s.voice.close("asleep");
        assert!(!s.voice.status().listening);
        // The key that was held comes up after the sleep.
        s.voice.shortcut_pressed(false);
        let opened = format!("open hold={}", how == "hold");
        assert_eq!(s.ear.log(), [opened.as_str(), "close"]);
        s.voice.shortcut_pressed(true);
        s.voice.stop();
        assert_eq!(s.ear.log(), [opened.as_str(), "close", "forget"]);
    }
}

#[test]
fn a_microphone_that_fails_ends_the_listening_and_the_next_press_opens_it_again() {
    for code in ["microphone", "permission", "model"] {
        let s = set_up(Microphone::Granted, true);
        let rx = s.voice.connect();
        mode(&s, "toggle");
        s.voice.shortcut_pressed(true);
        s.ear.hears(trouble(code));
        assert!(!s.voice.status().listening, "{code}");
        assert!(matches!(rx.try_recv(), Ok(SpeechEvent::Error { .. })));
        s.voice.shortcut_pressed(true);
        assert!(s.voice.status().listening, "{code}");
        s.voice.test(true).unwrap();
        s.ear.hears(trouble(code));
        assert!(!s.voice.status().listening, "{code}");
        let told = lock(&s.told);
        assert!(
            told.iter()
                .any(|t| matches!(t, Told::Cannot(why) if why == "why")),
            "{code}"
        );
    }
}

#[test]
fn after_three_minutes_or_a_word_not_understood_it_goes_on_listening() {
    for code in ["limit", "speech"] {
        let s = set_up(Microphone::Granted, true);
        let rx = s.voice.connect();
        mode(&s, "toggle");
        s.voice.shortcut_pressed(true);
        s.ear.hears(trouble(code));
        s.ear.says(0, "open the calculator");
        assert!(s.voice.status().listening, "{code}");
        assert!(matches!(rx.try_recv(), Ok(SpeechEvent::Error { .. })));
        assert!(matches!(rx.try_recv(), Ok(SpeechEvent::Final { .. })));
    }
}

#[test]
fn settings_are_kept_and_a_refused_shortcut_changes_nothing() {
    let s = set_up(Microphone::Granted, true);
    std::fs::write(s.dir.path().join(SETTINGS_FILE), r#"{"planner":"none"}"#).unwrap();
    s.voice.set("toggle", "cmd+shift+k", |_| Ok(())).unwrap();
    let kept = std::fs::read_to_string(s.dir.path().join(SETTINGS_FILE)).unwrap();
    assert!(
        kept.contains("\"planner\"") && kept.contains("shift+cmd+k"),
        "{kept}"
    );
    assert_eq!(load(s.dir.path()).0, Mode::Toggle);

    let taken = |_: Option<&Shortcut>| Err("Another app uses it.".to_string());
    assert!(s.voice.set("hold", "ctrl+a", taken).is_err());
    assert!(s.voice.set("hold", "a", |_| panic!("registered")).is_err());
    assert!(s
        .voice
        .set("sometimes", "ctrl+a", |_| panic!("registered"))
        .is_err());
    let st = s.voice.status();
    assert_eq!(
        (st.mode, st.shortcut.as_str()),
        (Mode::Toggle, "shift+cmd+k")
    );
}

#[test]
fn the_engine_sees_a_voice_only_when_the_user_can_be_heard() {
    assert_eq!(
        set_up(Microphone::Granted, true).voice.state(),
        VoiceState::Connected
    );
    assert_eq!(
        set_up(Microphone::Denied, true).voice.state(),
        VoiceState::Absent
    );
    assert_eq!(
        set_up(Microphone::Granted, false).voice.state(),
        VoiceState::Absent
    );
}

#[test]
fn a_far_too_long_text_is_dropped_and_atlas_says_so() {
    let s = set_up(Microphone::Granted, true);
    let rx = s.voice.connect();
    s.voice.shortcut_pressed(true);
    s.ear.says(0, &"a".repeat(MAX_TEXT_BYTES + 1));
    s.ear.hears(Heard::Event(SpeechEvent::End {
        session: 0,
        seq: 2,
        ts_ms: 0,
        reason: EndReason::Error,
    }));
    let said = rx.try_recv();
    assert!(matches!(&said, Ok(SpeechEvent::Error { message, .. }) if message == TOO_LONG));
    assert!(matches!(rx.try_recv(), Ok(SpeechEvent::End { .. })));
}

#[test]
fn the_status_is_what_the_windows_expect() {
    let v = serde_json::to_value(set_up(Microphone::Undetermined, true).voice.status()).unwrap();
    for (key, want) in [
        ("state", "ready"),
        ("microphone", "undetermined"),
        ("mode", "hold"),
        ("shortcut", "ctrl+option+space"),
    ] {
        assert_eq!(v[key], want, "{v}");
    }
    assert_eq!(v["listening"], false);
    assert!(v["total_bytes"].is_u64());
}

fn logged() -> Vec<String> {
    (logfile::seen().iter())
        .filter_map(|l| Some(l.strip_prefix("[atlas-voice] ")?.to_string()))
        .collect()
}

#[test]
fn the_log_says_when_and_why_the_microphone_opens_and_closes() {
    let s = set_up(Microphone::Granted, true);
    s.voice.shortcut_pressed(true);
    assert_eq!(logged(), ["microphone not opened for=hold why=atlas off"]);
    let _rx = s.voice.connect();
    s.voice.shortcut_pressed(true);
    s.voice.shortcut_pressed(false);
    mode(&s, "toggle");
    s.voice.shortcut_pressed(true);
    s.voice.shortcut_pressed(false);
    s.voice.shortcut_pressed(true);
    s.voice.test(true).unwrap();
    s.voice.away(Away::Asleep, true);
    s.voice.away(Away::Asleep, false);
    assert_eq!(
        logged(),
        [
            "microphone open why=hold",
            "microphone closed why=released",
            "microphone open why=toggle",
            "microphone closed why=pressed again",
            "microphone open why=test",
            "microphone closed why=asleep",
        ]
    );
}

#[test]
fn in_always_the_log_says_once_why_it_stays_closed() {
    let s = set_up(Microphone::Granted, true);
    mode(&s, "always");
    for _ in 0..3 {
        s.voice.keep_listening();
    }
    let _rx = s.voice.connect();
    *lock(&s.ear.microphone) = Microphone::Denied;
    for _ in 0..3 {
        s.voice.keep_listening();
    }
    *lock(&s.ear.microphone) = Microphone::Granted;
    for _ in 0..3 {
        s.voice.keep_listening();
    }
    s.voice.disconnect();
    s.voice.keep_listening();
    assert_eq!(
        logged(),
        [
            "microphone stays closed why=atlas off",
            "microphone stays closed why=no permission",
            "microphone open why=always",
            "microphone closed why=atlas off",
            "microphone stays closed why=atlas off",
        ]
    );
}

#[test]
fn the_log_says_why_something_said_is_no_request_and_never_what_it_was() {
    let s = set_up(Microphone::Granted, true);
    let locked = Arc::new(AtomicBool::new(false));
    let now = locked.clone();
    s.voice
        .locked_by(Arc::new(move || now.load(Ordering::SeqCst)));
    let _rx = s.voice.connect();
    s.voice.shortcut_pressed(true);
    logged();
    s.ear.says(1, "open my secrets");
    assert!(logged().is_empty(), "it was taken");
    s.ear.says(2, &"word ".repeat(20_000));
    locked.store(true, Ordering::SeqCst);
    s.ear.says(3, "open my secrets");
    locked.store(false, Ordering::SeqCst);
    for (n, reason) in [EndReason::Final, EndReason::Empty, EndReason::Cancel]
        .into_iter()
        .enumerate()
    {
        s.ear.hears(Heard::Event(SpeechEvent::End {
            session: 4 + n as u64,
            seq: 0,
            ts_ms: 0,
            reason,
        }));
    }
    s.voice.disconnect();
    s.ear.says(9, "open my secrets");
    assert_eq!(
        logged(),
        [
            "utterance dropped why=too long",
            "utterance dropped why=locked words=3",
            "utterance dropped why=no words in it",
            "utterance dropped why=the microphone closed",
            "microphone closed why=atlas off",
            "utterance dropped why=atlas off",
        ]
    );
}
