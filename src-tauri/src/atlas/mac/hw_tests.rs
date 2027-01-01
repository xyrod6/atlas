// Accessibility hardware tests: need a host whose responsible app has the Accessibility (TCC) grant.
// All are #[ignore]; run with
//   cargo test --lib atlas::mac::hw_tests::hw_ax -- --ignored --test-threads=1 --nocapture
//
// They fail loudly, naming the app that needs the grant, when AXIsProcessTrusted() is false.

use std::process::Command;
use std::time::{Duration, Instant};

use crate::atlas::mac::ax::{snapshot_pid, MacAx};
use crate::atlas::model::{Node, Snapshot};
use crate::atlas::walk::{walk, SystemWalkClock, WalkBudget};
use crate::atlas::walk_tests::check_invariants;

// Public HIServices API, linked from the ApplicationServices framework.
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

/// The app macOS holds responsible for this process: the GUI app (Terminal, iTerm)
/// that launched the shell. Best effort from the environment.
fn responsible_app() -> String {
    for var in ["__CFBundleIdentifier", "TERM_PROGRAM"] {
        if let Ok(v) = std::env::var(var) {
            if !v.is_empty() {
                return format!("{v} (from ${var})");
            }
        }
    }
    "the app that launched cargo (Terminal.app, iTerm, or another terminal)".to_string()
}

fn require_trusted(test: &str) {
    // SAFETY: plain C call without arguments.
    let trusted = unsafe { AXIsProcessTrusted() };
    assert!(
        trusted,
        "{test}: Accessibility is NOT granted to {}. Grant it in System Settings > Privacy & \
         Security > Accessibility, then rerun this test from that app.",
        responsible_app()
    );
}

/// Lowest pid whose executable lives in `<app_name>.app/Contents/MacOS/` (the main process,
/// not a helper under `Contents/Frameworks`).
fn find_pid(app_pattern: &str) -> Option<i32> {
    let pattern = format!("{app_pattern}\\.app/Contents/MacOS/");
    let out = Command::new("pgrep").args(["-f", &pattern]).output().ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse::<i32>().ok())
        .min()
}

fn is_actionable(n: &Node) -> bool {
    !n.actions.is_empty()
}

fn has_label(n: &Node) -> bool {
    !n.title.is_empty() || !n.desc.is_empty()
}

fn p50(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

fn budget() -> WalkBudget {
    WalkBudget::default()
}

/// A Finder window this test opened itself, on a fresh temp directory. Closed (by its id) and the
/// directory removed on drop, even on panic; no other Finder window is touched. Finder is never
/// activated or quit.
struct ScratchFinderWindow {
    dir: std::path::PathBuf,
    id: String,
}

impl ScratchFinderWindow {
    fn open() -> ScratchFinderWindow {
        let dir = std::env::temp_dir().join(format!("atlas-hw-finder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("cannot create the scratch directory");
        let id = osascript(&format!(
            "tell application \"Finder\"\n  set w to make new Finder window to (POSIX file \"{}\" as alias)\n  return id of w\nend tell",
            dir.display()
        ));
        assert!(!id.is_empty(), "Finder returned no window id");
        ScratchFinderWindow { dir, id }
    }
}

impl Drop for ScratchFinderWindow {
    fn drop(&mut self) {
        let _ = Command::new("osascript")
            .arg("-e")
            .arg(format!(
                "tell application \"Finder\" to try\n  close (first Finder window whose id is {})\nend try",
                self.id
            ))
            .output();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for Finder; opens and closes its own Finder window"]
fn hw_ax_snapshot_finder() {
    require_trusted("hw_ax_snapshot_finder");
    let pid = find_pid("Finder").expect("Finder is not running");
    let _window = ScratchFinderWindow::open();

    // The window shows up in the AX tree a moment after the script returns.
    let deadline = Instant::now() + Duration::from_secs(5);
    let first = loop {
        let s = snapshot_pid(pid, &budget());
        if !s.nodes.is_empty() || Instant::now() >= deadline {
            break s;
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    assert!(
        !first.nodes.is_empty(),
        "empty snapshot for Finder even though the test opened a Finder window (is it on another Space?)"
    );
    // One warm-up (first AX contact is slower) is the loop above, then 11 timed runs.
    let mut times = vec![];
    let mut last: Snapshot = first;
    for _ in 0..11 {
        let t = Instant::now();
        last = snapshot_pid(pid, &budget());
        times.push(t.elapsed());
    }
    check_invariants(&last);
    assert!(
        last.complete,
        "Finder snapshot incomplete ({} nodes)",
        last.nodes.len()
    );
    let actionable = last.nodes.iter().filter(|n| is_actionable(n)).count();
    assert!(
        actionable >= 10,
        "only {actionable} actionable nodes in {} nodes",
        last.nodes.len()
    );
    let median = p50(times.clone());
    println!(
        "hw_ax_snapshot_finder: {} nodes, {actionable} actionable, p50 {median:?}, runs {times:?}",
        last.nodes.len()
    );
    assert!(
        median < Duration::from_millis(80),
        "p50 {median:?} is not under 80 ms"
    );
}

/// (label, pgrep pattern for the bundle directory name)
const TARGETS: [(&str, &str); 8] = [
    ("Safari", "Safari"),
    ("Chrome", "Google Chrome"),
    ("Mail", "Mail"),
    ("Slack", "Slack"),
    ("Teams", "(Microsoft Teams[^/]*|MSTeams)"),
    ("Finder", "Finder"),
    ("VS Code", "Visual Studio Code"),
    ("Atlas", "Atlas"),
];

/// Read-only walk of an app this test did not launch: `walk` with the real reader and clock
/// only reads. It never goes through `snapshot_pid`, which performs Chromium/Electron enablement, i.e.
/// writes `AXManualAccessibility` / `AXEnhancedUserInterface` into the user's own Chrome, Slack, Teams
/// or VS Code. Their web content may therefore show up sparse here; that is the honest number for an
/// app nobody switched accessibility on for.
fn read_only_snapshot(pid: i32) -> Snapshot {
    walk(&MacAx::new(), pid, &budget(), &SystemWalkClock)
}

/// Prints an AX coverage table for whichever target apps are running. It asserts only that the
/// reader returns structurally valid snapshots.
/// It only READS: no enablement switch is written into any of the apps.
#[test]
#[ignore = "hardware: needs Accessibility; prints the AX coverage table"]
fn hw_ax_coverage_table() {
    require_trusted("hw_ax_coverage_table");
    println!();
    println!("AX coverage (default WalkBudget; read-only walk, NO Chromium/Electron enablement)");
    println!("| app | pid | ms | nodes | actionable | labelled actionable | roles | complete |");
    println!("|-|-|-|-|-|-|-|-|");
    let mut measured = 0;
    for (label, pattern) in TARGETS {
        let Some(pid) = find_pid(pattern) else {
            println!("| {label} | - | - | - | - | - | - | not running |");
            continue;
        };
        // One warm-up walk (first AX contact is slower), then the measured one; both read-only.
        let _ = read_only_snapshot(pid);
        let t = Instant::now();
        let s = read_only_snapshot(pid);
        let ms = t.elapsed().as_millis();
        if s.nodes.is_empty() {
            println!("| {label} | {pid} | {ms} | 0 | 0 | 0 | 0 | no window (empty snapshot) |");
            continue;
        }
        check_invariants(&s);
        measured += 1;
        let actionable: Vec<&Node> = s.nodes.iter().filter(|n| is_actionable(n)).collect();
        let labelled = actionable.iter().filter(|n| has_label(n)).count();
        let roles: std::collections::BTreeSet<&str> =
            s.nodes.iter().map(|n| n.role.as_str()).collect();
        let pct = if actionable.is_empty() {
            0
        } else {
            labelled * 100 / actionable.len()
        };
        println!(
            "| {label} | {pid} | {ms} | {} | {} | {labelled} ({pct}%) | {} | {} |",
            s.nodes.len(),
            actionable.len(),
            roles.len(),
            s.complete
        );
    }
    println!();
    assert!(
        measured >= 1,
        "no target app with a window produced a snapshot (is Finder showing a window?)"
    );
}

// ---------------------------------------------------------------------------------------
// Actuator hardware tests (hw_act_*).
//
//   cargo test --lib atlas::mac::hw_tests::hw_act -- --ignored --test-threads=1 --nocapture
//
// Safety rules for these tests:
// - They act ONLY on scratch targets they create themselves: a TextEdit document made by the test
//   (closed again at the end, even on panic) and a Calculator the test launched (refused when
//   Calculator was already running). Before acting, the snapshot's window title must be the scratch
//   document's own name; otherwise the test fails without touching anything.
// - They never move the real pointer; `pointer()` is compared before and after.
// - They need Accessibility for the app that launched cargo, and Automation permission for it to
//   drive TextEdit through osascript (the scratch document is created and read back that way).
// ---------------------------------------------------------------------------------------

use std::ffi::c_void;

use crate::atlas::action::{
    receipt, Action, Delivery, Disposition, KeyCombo, ResolvedAction, VerifyOutcome,
};
use crate::atlas::actuate::{actuate, anchor_of, Actuation};
use crate::atlas::mac::act::MacAct;
use crate::atlas::model::NodeId;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pt {
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventCreate(source: *const c_void) -> *mut c_void;
    fn CGEventGetLocation(event: *const c_void) -> Pt;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const c_void);
}

/// The real pointer position (a fresh null event reports the current cursor location).
fn pointer() -> Pt {
    // SAFETY: CGEventCreate(NULL) returns an owned event (or NULL); it is read once and released.
    unsafe {
        let e = CGEventCreate(std::ptr::null());
        assert!(!e.is_null(), "CGEventCreate failed");
        let p = CGEventGetLocation(e);
        CFRelease(e);
        p
    }
}

fn osascript(script: &str) -> String {
    let out = Command::new("osascript")
        .arg("-e")
        .arg(script)
        .output()
        .expect("osascript is missing");
    assert!(
        out.status.success(),
        "osascript failed ({}): {}\nGrant Automation (System Settings > Privacy & Security > Automation) to {}",
        script.lines().next().unwrap_or(""),
        String::from_utf8_lossy(&out.stderr),
        responsible_app()
    );
    String::from_utf8_lossy(&out.stdout)
        .trim_end_matches('\n')
        .to_string()
}

fn app_running(exact_name: &str) -> bool {
    Command::new("pgrep")
        .args(["-x", exact_name])
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false)
}

/// A TextEdit document this test created. Closed (without saving) on drop; TextEdit is quit only if
/// the test launched it.
struct ScratchDoc {
    name: String,
    launched_textedit: bool,
}

impl ScratchDoc {
    fn open() -> ScratchDoc {
        let launched_textedit = !app_running("TextEdit");
        let name = osascript(
            "tell application \"TextEdit\"\n  set d to make new document\n  activate\n  return name of d\nend tell",
        );
        assert!(!name.is_empty(), "TextEdit returned no document name");
        ScratchDoc {
            name,
            launched_textedit,
        }
    }

    fn text(&self) -> String {
        osascript(&format!(
            "tell application \"TextEdit\" to return text of (first document whose name is \"{}\")",
            self.name
        ))
    }

    /// Whether the document holds `want`, ignoring ASCII case: TextEdit's "capitalize automatically"
    /// text service may upper-case a first letter some time after it was typed ("hello" -> "Hello",
    /// "a" -> "A"), depending on the user's settings and timing. Delivery is what is under test.
    fn text_is(&self, want: &str) -> bool {
        self.text().eq_ignore_ascii_case(want)
    }

    /// Snapshot of TextEdit once its front window is this scratch document (never any other window).
    fn snapshot(&self) -> (i32, crate::atlas::model::Snapshot, MacAct) {
        let pid = find_pid("TextEdit").expect("TextEdit is not running");
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let (snap, act) = MacAct::snapshot(pid, &budget());
            let title = snap
                .nodes
                .first()
                .map(|n| n.title.clone())
                .unwrap_or_default();
            if title == self.name {
                return (pid, snap, act);
            }
            assert!(
                Instant::now() < deadline,
                "front TextEdit window is {title:?}, not the scratch document {:?}; refusing to act on a window the test did not create",
                self.name
            );
            std::thread::sleep(Duration::from_millis(150));
        }
    }
}

impl Drop for ScratchDoc {
    fn drop(&mut self) {
        let _ = Command::new("osascript")
            .arg("-e")
            .arg(format!(
                "tell application \"TextEdit\" to close (first document whose name is \"{}\") saving no",
                self.name
            ))
            .output();
        if self.launched_textedit {
            let _ = Command::new("osascript")
                .arg("-e")
                .arg("tell application \"TextEdit\" to quit")
                .output();
        }
    }
}

fn first_with_role(s: &crate::atlas::model::Snapshot, role: &str) -> NodeId {
    s.nodes
        .iter()
        .find(|n| n.role == role)
        .unwrap_or_else(|| {
            panic!(
                "no {role} in the snapshot: {:?}",
                s.nodes.iter().map(|n| n.role.as_str()).collect::<Vec<_>>()
            )
        })
        .id
}

fn resolved(action: Action, pid: i32, bundle: &str, target: Option<NodeId>) -> ResolvedAction {
    ResolvedAction {
        action,
        target,
        pid,
        bundle_id: bundle.to_string(),
    }
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes its own scratch document"]
fn hw_act_textedit_set_value_reads_back_verified() {
    require_trusted("hw_act_textedit_set_value_reads_back_verified");
    let doc = ScratchDoc::open();
    let (pid, snap, act) = doc.snapshot();
    let area = first_with_role(&snap, "AXTextArea");
    let watch = RealInputWatch::start();
    let before = pointer();

    let want = "atlas set value é";
    let a = resolved(
        Action::SetValue(want.into()),
        pid,
        "com.apple.TextEdit",
        Some(area),
    );
    let r = actuate(&act, &a, Some(&anchor_of(&snap, area)));

    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        },
        "{r:?}"
    );
    assert_eq!(
        receipt(r.delivery, r.verify),
        (Disposition::DeliveredVerified, false)
    );
    assert_eq!(doc.text(), want, "TextEdit's own view of the text");
    if watch.real_pointer_input_seen() {
        println!("pointer comparison skipped: the user moved the mouse");
    } else {
        assert_eq!(
            pointer(),
            before,
            "the real pointer moved with no real mouse input seen"
        );
    }
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes its own scratch document"]
fn hw_act_textedit_echo_types_unicode_via_cgevent_post_to_pid() {
    require_trusted("hw_act_textedit_echo_types_unicode_via_cgevent_post_to_pid");
    let doc = ScratchDoc::open();
    let (pid, snap, act) = doc.snapshot();
    let area = first_with_role(&snap, "AXTextArea");
    let watch = RealInputWatch::start();
    let before = pointer();

    let want = "hello é 🙂";
    let a = resolved(
        Action::TypeText(want.into()),
        pid,
        "com.apple.TextEdit",
        Some(area),
    );
    let r = actuate(&act, &a, Some(&anchor_of(&snap, area)));

    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        },
        "{r:?}"
    );
    assert!(
        doc.text_is(want),
        "TextEdit's own view of the text is {:?}",
        doc.text()
    );
    if watch.real_pointer_input_seen() {
        println!("pointer comparison skipped: the user moved the mouse");
    } else {
        assert_eq!(
            pointer(),
            before,
            "the real pointer moved with no real mouse input seen"
        );
    }
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes its own scratch document"]
fn hw_act_textedit_long_text_is_typed_in_paced_chunks() {
    require_trusted("hw_act_textedit_long_text_is_typed_in_paced_chunks");
    let doc = ScratchDoc::open();
    let (pid, snap, act) = doc.snapshot();
    let area = first_with_role(&snap, "AXTextArea");
    let want = "The quick brown fox jumps over the lazy dog, 🙂 déjà vu, and then some more words to cross chunks.";
    let a = resolved(
        Action::TypeText(want.into()),
        pid,
        "com.apple.TextEdit",
        Some(area),
    );
    let r = actuate(&act, &a, None);
    assert_eq!(
        r,
        Actuation {
            delivery: Delivery::Sent,
            verify: VerifyOutcome::Verified
        },
        "{r:?}"
    );
    assert!(
        doc.text_is(want),
        "TextEdit's own view of the text is {:?}",
        doc.text()
    );
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes its own scratch document"]
// A press on a text area with no `press` action clicks its frame centre (a click types nothing).
fn hw_act_press_on_a_text_area_falls_back_to_a_click_and_types_nothing() {
    require_trusted("hw_act_press_on_a_text_area_falls_back_to_a_click_and_types_nothing");
    let doc = ScratchDoc::open();
    let (pid, snap, act) = doc.snapshot();
    let area = first_with_role(&snap, "AXTextArea");
    let a = resolved(Action::Press, pid, "com.apple.TextEdit", Some(area));
    let r = actuate(&act, &a, None);
    assert_eq!(r.delivery, Delivery::Sent, "{r:?}");
    assert_eq!(doc.text(), "", "a click types nothing");
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes its own scratch document"]
fn hw_act_key_and_scroll_events_leave_the_pointer_where_it_was() {
    require_trusted("hw_act_key_and_scroll_events_leave_the_pointer_where_it_was");
    let doc = ScratchDoc::open();
    let (pid, snap, act) = doc.snapshot();
    let area = first_with_role(&snap, "AXTextArea");
    // A person at the machine moves the real pointer too. The tap tells their input apart: the
    // actuator's events are posted with CGEventPostToPid, which the tap cannot see.
    let watch = RealInputWatch::start();
    let before = pointer();

    // Type a line, select all with cmd+a (a key combo with flags), then scroll the text area.
    let typed = actuate(
        &act,
        &resolved(
            Action::TypeText("scratch line".into()),
            pid,
            "com.apple.TextEdit",
            Some(area),
        ),
        None,
    );
    assert_eq!(typed.delivery, Delivery::Sent, "{typed:?}");
    let key = KeyCombo {
        key: "a".into(),
        cmd: true,
        ..Default::default()
    };
    let k = actuate(
        &act,
        &resolved(Action::Key(key), pid, "com.apple.TextEdit", None),
        None,
    );
    assert_eq!(k.delivery, Delivery::Sent, "{k:?}");
    let s = actuate(
        &act,
        &resolved(
            Action::Scroll { dy: -3 },
            pid,
            "com.apple.TextEdit",
            Some(area),
        ),
        None,
    );
    assert_eq!(
        s.delivery,
        Delivery::Sent,
        "{s:?}: the scratch window must be uncovered at its center (the cover guard refuses otherwise)"
    );
    let after = pointer();
    assert!(
        doc.text_is("scratch line"),
        "TextEdit's own view of the text is {:?}",
        doc.text()
    );
    if watch.real_pointer_input_seen() {
        println!(
            "INCONCLUSIVE (environmental): the user moved the mouse during the test ({before:?} -> {after:?}); \
             the pointer comparison is skipped. Rerun without touching the mouse."
        );
        return;
    }
    assert_eq!(
        after, before,
        "the real pointer moved with no real mouse input seen"
    );
}

/// Calculator is only a scratch target when the test launched it: if the user already runs it, the
/// test refuses instead of pressing buttons in their window.
struct ScratchCalculator;

impl ScratchCalculator {
    fn launch() -> ScratchCalculator {
        assert!(
            !app_running("Calculator"),
            "Calculator is already running; quit it first. This test only acts on a Calculator it launched itself."
        );
        let st = Command::new("open")
            .args(["-a", "Calculator"])
            .status()
            .expect("open is missing");
        assert!(st.success(), "could not launch Calculator");
        ScratchCalculator
    }
}

impl Drop for ScratchCalculator {
    fn drop(&mut self) {
        let _ = Command::new("osascript")
            .arg("-e")
            .arg("tell application \"Calculator\" to quit")
            .output();
    }
}

fn digits(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// Read-only: prints what Calculator's actionable nodes call themselves (role, title, desc, id), so
/// the resolver's spoken-number/operator normalisation is written against the real labels.
#[test]
#[ignore = "hardware: needs Accessibility; launches and quits its own Calculator (refuses if one is already running)"]
fn hw_ax_calculator_labels() {
    require_trusted("hw_ax_calculator_labels");
    let _calc = ScratchCalculator::launch();
    let deadline = Instant::now() + Duration::from_secs(8);
    let snap = loop {
        if let Some(pid) = find_pid("Calculator") {
            let s = read_only_snapshot(pid);
            if s.nodes.iter().filter(|n| n.role == "AXButton").count() >= 10 {
                break s;
            }
        }
        assert!(
            Instant::now() < deadline,
            "Calculator never showed its buttons"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    for n in snap.nodes.iter().filter(|n| is_actionable(n)) {
        println!(
            "CALC {} title={:?} desc={:?} id={:?} actions={:?}",
            n.role, n.title, n.desc, n.identifier, n.actions
        );
    }
}

#[test]
#[ignore = "hardware: needs Accessibility; launches and quits its own Calculator (refuses if one is already running)"]
fn hw_act_calculator_press_seven_shows_in_the_display() {
    require_trusted("hw_act_calculator_press_seven_shows_in_the_display");
    let _calc = ScratchCalculator::launch();
    let deadline = Instant::now() + Duration::from_secs(8);
    let (pid, snap, act) = loop {
        if let Some(pid) = find_pid("Calculator") {
            let (snap, act) = MacAct::snapshot(pid, &budget());
            if snap
                .nodes
                .iter()
                .any(|n| n.role == "AXButton" && (n.desc == "7" || n.title == "7"))
            {
                break (pid, snap, act);
            }
        }
        assert!(
            Instant::now() < deadline,
            "Calculator never showed a button labelled 7"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    let seven = snap
        .nodes
        .iter()
        .find(|n| n.role == "AXButton" && (n.desc == "7" || n.title == "7"))
        .map(|n| n.id)
        .unwrap();
    let watch = RealInputWatch::start();
    let before = pointer();

    let a = resolved(Action::Press, pid, "com.apple.calculator", Some(seven));
    let r = actuate(&act, &a, Some(&anchor_of(&snap, seven)));
    assert_eq!(r.delivery, Delivery::Sent, "{r:?}");
    let after = pointer();
    if watch.real_pointer_input_seen() {
        println!("pointer comparison skipped: the user moved the mouse ({before:?} -> {after:?})");
    } else {
        assert_eq!(
            after, before,
            "the real pointer moved with no real mouse input seen"
        );
    }

    // The display shows the 7 (Calculator decorates numbers with direction marks; compare digits).
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let (after, _) = MacAct::snapshot(pid, &budget());
        let shown: Vec<String> = after.nodes.iter().filter_map(|n| n.value.clone()).collect();
        if shown.iter().any(|v| digits(v) == "7") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no display value equal to 7 after pressing it: {shown:?}"
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

// ---------------------------------------------------------------------------------------
// Observer, input tap and frontmost tracking (hw_tap_*, hw_observer_*, hw_frontmost_*).
//
//   cargo test --lib atlas::mac::hw_tests::hw_tap -- --ignored --test-threads=1 --nocapture
//   cargo test --lib atlas::mac::hw_tests::hw_observer -- --ignored --test-threads=1 --nocapture
//   cargo test --lib atlas::mac::hw_tests::hw_frontmost -- --ignored --test-threads=1 --nocapture
//
// Same safety rules as the actuator tests: the only things touched are TextEdit scratch documents
// the test makes itself (the window title is checked before anything is posted) and nothing else the
// user owns. The real pointer is never moved.
//
// A session CGEventTap does NOT see events posted with `CGEventPostToPid` (measured on real
// hardware); it sees only the user's real mouse and keys. So the agent's own events (all
// `PostToPid`) can never reach the tap, and the tag filter is a second line only. To simulate "the
// user" the tap tests post with `CGEventPost(kCGHIDEventTap)` instead, which the tap does see. That
// post goes to whatever app is frontmost, so `post_hid_key` first checks that the front process is
// the scratch TextEdit and posts only letters and Esc, which are harmless in a scratch document.
//
// A person is usually at the machine while these run: tests that depend on a quiet keyboard and
// mouse wait up to ~3 s for quiet and otherwise report SKIPPED (environmental) instead of failing.
//
// The tap is active but pass-through (Accessibility only, no Input Monitoring). The tap
// tests print `CGPreflightListenEventAccess()` so a run on a host WITHOUT Input Monitoring shows
// that the tap works with Accessibility alone.
// ---------------------------------------------------------------------------------------

use std::sync::mpsc::Receiver;

use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventTapLocation};

use crate::atlas::actuate::{ActOs, ATLAS_EVENT_TAG};
use crate::atlas::mac::input_tap::{secure_input_enabled, MacInputTap};
use crate::atlas::mac::observer::MacObserver;
use crate::atlas::mac::MacFrontmost;
use crate::atlas::model::{DeskEvent, UserInput};
use crate::atlas::observe::EventLog;
use crate::atlas::takeover::{Signal, Takeover, ESC_KEYCODE};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    /// Input Monitoring state (macOS 10.15+); informational only.
    fn CGPreflightListenEventAccess() -> bool;
}

fn own_pid() -> i32 {
    std::process::id() as i32
}

/// The `own_pid` the tap tests give the tap. A `CGEventPost` from this process carries this process's
/// pid as its source pid (the tap ignores its own process's events, rule 2 in `tap.rs`), whereas real
/// hardware events have source pid 0. 0 turns the rule off so a HID-level post stands in for the user.
const SIMULATED_USER_PID: i32 = 0;

/// One key event to `pid` only. `tag` None = untagged (what real hardware looks like to the tap).
fn post_key(pid: i32, code: u16, down: bool, tag: Option<i64>) {
    let e =
        CGEvent::new_keyboard_event(None, code, down).expect("CGEventCreateKeyboardEvent failed");
    CGEvent::set_flags(Some(&e), CGEventFlags::empty());
    if let Some(t) = tag {
        CGEvent::set_integer_value_field(Some(&e), CGEventField::EventSourceUserData, t);
    }
    CGEvent::post_to_pid(pid, Some(&e));
}

/// One key event posted at the HID level, like a keyboard would. Unlike `post_to_pid` this goes to
/// the frontmost app, so it refuses (panics before posting) unless that is `pid`, the scratch TextEdit.
fn post_hid_key(pid: i32, code: u16, down: bool) {
    assert_eq!(
        super::front_pid(),
        Some(pid),
        "refusing to post a HID key: the frontmost app is not the scratch TextEdit, so the key would land in the user's app"
    );
    let e =
        CGEvent::new_keyboard_event(None, code, down).expect("CGEventCreateKeyboardEvent failed");
    CGEvent::set_flags(Some(&e), CGEventFlags::empty());
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
}

/// A key press (down then up) at the HID level.
fn hid_press(pid: i32, code: u16) {
    post_hid_key(pid, code, true);
    post_hid_key(pid, code, false);
}

/// Brings the scratch TextEdit to the front and waits until the window server agrees.
fn front_scratch_textedit(pid: i32) {
    osascript("tell application \"TextEdit\" to activate");
    assert!(
        wait_until(Duration::from_secs(3), || super::front_pid() == Some(pid)),
        "TextEdit did not become frontmost"
    );
}

/// Input a person at the machine produces that could move the real pointer: an untagged click, or an
/// untagged move with a nonzero delta (the tap also reports zero-delta moves, which are noise).
fn is_real_pointer_input(i: &UserInput) -> bool {
    match i {
        UserInput::MouseMove { dx, dy, tagged } => !*tagged && (*dx != 0.0 || *dy != 0.0),
        UserInput::Click { tagged } => !*tagged,
        UserInput::Key { .. } => false,
    }
}

#[test]
fn only_untagged_nonzero_motion_and_clicks_count_as_real_pointer_input() {
    assert!(is_real_pointer_input(&UserInput::MouseMove {
        dx: 1.0,
        dy: 0.0,
        tagged: false
    }));
    assert!(is_real_pointer_input(&UserInput::MouseMove {
        dx: 0.0,
        dy: -2.0,
        tagged: false
    }));
    assert!(is_real_pointer_input(&UserInput::Click { tagged: false }));
    assert!(!is_real_pointer_input(&UserInput::MouseMove {
        dx: 0.0,
        dy: 0.0,
        tagged: false
    }));
    assert!(!is_real_pointer_input(&UserInput::MouseMove {
        dx: 5.0,
        dy: 5.0,
        tagged: true
    }));
    assert!(!is_real_pointer_input(&UserInput::Click { tagged: true }));
    assert!(!is_real_pointer_input(&UserInput::Key {
        code: 0,
        down: true,
        tagged: false
    }));
}

/// A raw tap that only records whether a person moved the mouse, for tests that compare the real
/// pointer before and after.
struct RealInputWatch {
    _tap: MacInputTap,
    rx: Receiver<UserInput>,
    seen: std::cell::Cell<bool>,
}

impl RealInputWatch {
    fn start() -> RealInputWatch {
        let (tap, rx) =
            MacInputTap::start(own_pid()).expect("the tap must start with Accessibility alone");
        RealInputWatch {
            _tap: tap,
            rx,
            seen: std::cell::Cell::new(false),
        }
    }

    fn real_pointer_input_seen(&self) -> bool {
        // Give the tap thread a slice to deliver what is still queued.
        std::thread::sleep(Duration::from_millis(100));
        while let Ok(i) = self.rx.try_recv() {
            if is_real_pointer_input(&i) {
                self.seen.set(true);
            }
        }
        self.seen.get()
    }
}

/// Waits up to `total` for `quiet` without any input on a raw tap. False = a person kept using the
/// machine; the caller reports SKIPPED. Everything read meanwhile is discarded.
fn wait_for_quiet_input(rx: &Receiver<UserInput>, quiet: Duration, total: Duration) -> bool {
    let deadline = Instant::now() + total;
    let mut last_input = Instant::now();
    while Instant::now() < deadline {
        if rx.recv_timeout(Duration::from_millis(20)).is_ok() {
            last_input = Instant::now();
        } else if last_input.elapsed() >= quiet {
            return true;
        }
    }
    false
}

fn drain_for(
    rx: &Receiver<UserInput>,
    how_long: Duration,
    until: impl Fn(&[UserInput]) -> bool,
) -> Vec<UserInput> {
    let deadline = Instant::now() + how_long;
    let mut got = Vec::new();
    while Instant::now() < deadline && !until(&got) {
        if let Ok(i) = rx.recv_timeout(Duration::from_millis(20)) {
            got.push(i);
        }
    }
    got
}

fn clock_ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes its own scratch document"]
fn hw_tap_a_post_to_pid_event_is_invisible_to_the_tap_and_still_reaches_the_app() {
    let name = "hw_tap_a_post_to_pid_event_is_invisible_to_the_tap_and_still_reaches_the_app";
    require_trusted(name);
    // SAFETY: plain C call without arguments.
    println!(
        "Input Monitoring (CGPreflightListenEventAccess) = {}",
        unsafe { CGPreflightListenEventAccess() }
    );
    let doc = ScratchDoc::open();
    let (pid, _snap, _act) = doc.snapshot();
    let (tap, rx) = MacInputTap::start(SIMULATED_USER_PID)
        .expect("the tap must start with Accessibility alone");
    assert!(!tap.is_blind(), "a fresh tap is not blind");
    std::thread::sleep(Duration::from_millis(200));

    // A PostToPid key (tagged like the actuator's, and an untagged one) is delivered to
    // TextEdit but never reaches the tap. 'a' = keycode 0, 'b' = keycode 11.
    post_key(pid, 0, true, Some(ATLAS_EVENT_TAG));
    post_key(pid, 0, false, Some(ATLAS_EVENT_TAG));
    let seen_a = drain_for(&rx, Duration::from_secs(1), |_| false);
    assert!(
        seen_a.iter().all(|i| !matches!(i, UserInput::Key { code: 0, .. })),
        "the tap saw an event posted with CGEventPostToPid (got {seen_a:?}): the tap can see these now, \
         so the tag filter is a live defence again; update the docs in tap.rs and input_tap.rs"
    );

    // Pass-through, and the key was delivered: TextEdit typed it although the tap never saw it.
    assert!(
        wait_until(Duration::from_secs(3), || doc.text_is("a")),
        "scratch document holds {:?}, expected \"a\" (the PostToPid key was not delivered)",
        doc.text()
    );

    // Positive control: a HID-level post IS seen, so the silence above is about PostToPid and not a
    // dead tap. The tap passes it through too ("ab").
    front_scratch_textedit(pid);
    hid_press(pid, 11);
    let seen_b = drain_for(&rx, Duration::from_secs(3), |g| {
        g.iter().any(|i| {
            matches!(
                i,
                UserInput::Key {
                    code: 11,
                    down: true,
                    ..
                }
            )
        })
    });
    assert!(
        seen_b.iter().any(|i| matches!(
            i,
            UserInput::Key {
                code: 11,
                down: true,
                tagged: false
            }
        )),
        "control failed: the tap did not see an untagged HID-level key (got {seen_b:?})"
    );
    assert!(
        wait_until(Duration::from_secs(3), || doc.text_is("ab")),
        "scratch document holds {:?}, expected \"ab\" (the tap swallowed the HID key?)",
        doc.text()
    );
    tap.stop();
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes its own scratch document"]
fn hw_tap_an_untagged_key_pauses_and_esc_esc_kills() {
    let name = "hw_tap_an_untagged_key_pauses_and_esc_esc_kills";
    require_trusted(name);
    let doc = ScratchDoc::open();
    let (pid, _snap, _act) = doc.snapshot();
    let (tap, rx) = MacInputTap::start(SIMULATED_USER_PID)
        .expect("the tap must start with Accessibility alone");
    if !wait_for_quiet_input(&rx, Duration::from_millis(700), Duration::from_secs(3)) {
        println!("SKIPPED (environmental): a person kept using the keyboard or mouse for 3 s; rerun hands off");
        return;
    }
    front_scratch_textedit(pid);
    let start = Instant::now();
    let mut t = Takeover::default();
    let mut signals = Vec::new();
    fn pump(
        rx: &Receiver<UserInput>,
        t: &mut Takeover,
        signals: &mut Vec<Signal>,
        start: Instant,
        ms: u64,
    ) {
        for i in drain_for(rx, Duration::from_millis(ms), |_| false) {
            if let Some(s) = t.on_input(i, clock_ms(start)) {
                signals.push(s);
            }
        }
    }

    // A HID-level key with no tag (what a human typing looks like; PostToPid would be invisible to the
    // tap) pauses. A letter is harmless in the scratch document.
    hid_press(pid, 0);
    pump(&rx, &mut t, &mut signals, start, 500);
    assert_eq!(
        signals,
        vec![Signal::Pause],
        "untagged key must pause the agent"
    );
    assert!(!t.may_act());

    // Esc, Esc within 600 ms kills (in a plain TextEdit document Esc only offers and dismisses word completion).
    let esc = ESC_KEYCODE;
    for _ in 0..2 {
        hid_press(pid, esc);
        pump(&rx, &mut t, &mut signals, start, 150);
    }
    assert_eq!(
        signals,
        vec![Signal::Pause, Signal::Kill],
        "Esc-Esc must kill"
    );
    assert!(!t.may_act());
    tap.stop();
}

// The executor's `MacAct` gate reads Secure Event Input live on every check, so the
// function must be callable from outside the tap module. A compile-level check: taking the function
// pointer is enough, nothing is called (the answer depends on what the user has focused).
#[test]
fn secure_input_enabled_is_public_for_the_executors_gate() {
    let live: fn() -> bool = secure_input_enabled;
    let _ = live;
}

fn wait_until(timeout: Duration, cond: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    cond()
}

// The production entry point, `start_takeover`, through a real tap. The other
// hw_tap tests use the raw `start` and run the `Takeover` machine in the test; this one checks what
// the runtime actually reads: the shared cell and the signal channel, timed by the CGEvent
// timestamps. A wrong timestamp unit (mach ticks read as ns, or the other way round) shows up here as
// a pause that never lifts, lifts at once, or a dead Esc pair. The tap logs the TsUnit it chose once
// ("[atlas-tap] ..."): read it in the --nocapture output; it cannot be asserted from here.
#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes its own scratch document"]
fn hw_tap_takeover_publishes_pause_resume_and_kill_to_the_shared_cell() {
    let name = "hw_tap_takeover_publishes_pause_resume_and_kill_to_the_shared_cell";
    require_trusted(name);
    let doc = ScratchDoc::open();
    let (pid, _snap, _act) = doc.snapshot();
    let (tap, cell, rx) = MacInputTap::start_takeover(SIMULATED_USER_PID)
        .expect("the production tap must start with Accessibility alone");
    // A person at the machine pauses a fresh tap too. Wait (up to ~3 s) for the cell to stay unpaused
    // for 1 s, discard any transition the person caused, and otherwise report SKIPPED.
    let quiet_since = Instant::now();
    let quiet = loop {
        if cell.paused() {
            if quiet_since.elapsed() > Duration::from_secs(3) {
                break false;
            }
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        std::thread::sleep(Duration::from_millis(1_000));
        if !cell.paused() {
            break true;
        }
    };
    if !quiet {
        println!("SKIPPED (environmental): a person kept using the keyboard or mouse for 3 s; rerun hands off");
        return;
    }
    assert!(
        !cell.killed(),
        "a fresh tap starts with the agent not killed"
    );
    while rx.try_recv().is_ok() {}
    front_scratch_textedit(pid);
    println!("secure event input at start: {}", secure_input_enabled());

    // 1. An untagged key (what a human typing looks like; HID-level, PostToPid is invisible to the tap)
    //    publishes a pause and sends the transition.
    let t0 = Instant::now();
    hid_press(pid, 0);
    assert!(
        wait_until(Duration::from_secs(2), || cell.paused()),
        "an untagged key must pause the cell"
    );
    assert!(!cell.killed());
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(Signal::Pause));

    // 2. 1.5 s of quiet lifts it, measured on the event clock: not before, and not never.
    let lifted = wait_until(Duration::from_secs(5), || !cell.paused());
    let after = t0.elapsed();
    assert!(
        lifted,
        "the pause never lifted (timestamp unit mismatch between events and tick?) after {after:?}"
    );
    assert!(
        after >= Duration::from_millis(1_400),
        "lifted after only {after:?}: the idle rule is 1500 ms of quiet"
    );
    assert!(
        after <= Duration::from_millis(3_200),
        "lifted after {after:?}: far later than the idle rule plus one slice"
    );
    println!("pause lifted {after:?} after the key (expected ~1.5 to 1.8 s)");
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(Signal::Resume));
    assert!(cell.since_ms() > 0, "the cell dates its transitions");

    // 3. Esc, Esc inside 600 ms kills, and the cell says so.
    front_scratch_textedit(pid);
    for _ in 0..2 {
        hid_press(pid, ESC_KEYCODE);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        wait_until(Duration::from_secs(2), || cell.killed()),
        "Esc, Esc must set killed on the cell"
    );
    assert!(cell.paused() || cell.killed());
    let mut got = Vec::new();
    while let Ok(sig) = rx.recv_timeout(Duration::from_millis(300)) {
        got.push(sig);
    }
    assert_eq!(
        got,
        vec![Signal::Pause, Signal::Kill],
        "the transitions of the Esc pair, in order"
    );
    tap.stop();
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes its own scratch document"]
fn hw_observer_sees_a_value_change_in_the_scratch_document() {
    require_trusted("hw_observer_sees_a_value_change_in_the_scratch_document");
    let doc = ScratchDoc::open();
    let (pid, _snap, _act) = doc.snapshot();
    let log = EventLog::new(512);
    let reader = log.reader();
    let obs = MacObserver::start(own_pid(), log).expect("observer must start");
    obs.set_target(Some(pid));
    std::thread::sleep(Duration::from_millis(400));
    reader.drain();

    osascript(&format!(
        "tell application \"TextEdit\" to set text of (first document whose name is \"{}\") to \"observer value é\"",
        doc.name
    ));

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut seen: Vec<DeskEvent> = Vec::new();
    loop {
        seen.extend(reader.drain());
        if seen
            .iter()
            .any(|e| matches!(e, DeskEvent::Value { pid: p, .. } if *p == pid))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no Value event for TextEdit ({pid}) after changing the text; saw {seen:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        seen.iter()
            .all(|e| !matches!(e, DeskEvent::Value { pid: p, .. } if *p == own_pid())),
        "the observer must never report its own pid"
    );
    obs.stop();
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes two scratch documents"]
fn hw_observer_focus_events_arrive_with_p50_under_50ms() {
    require_trusted("hw_observer_focus_events_arrive_with_p50_under_50ms");
    let doc_a = ScratchDoc::open();
    let (pid, _snap_a, act_a) = doc_a.snapshot();
    let doc_b = ScratchDoc::open();
    let (_pid_b, _snap_b, act_b) = doc_b.snapshot();
    let log = EventLog::new(512);
    let reader = log.reader();
    let obs = MacObserver::start(own_pid(), log).expect("observer must start");
    obs.set_target(Some(pid));
    std::thread::sleep(Duration::from_millis(400));
    reader.drain();

    // Raise the two scratch windows in turn (node 0 of a snapshot is its window). Latency is from
    // just before the raise call until the Focus event is visible to a reader polling every 1 ms.
    let mut lat = Vec::new();
    for i in 0..8 {
        let act = if i % 2 == 0 { &act_a } else { &act_b };
        reader.drain();
        let t0 = Instant::now();
        let code = act.ax_raise(pid, Some(NodeId(0)));
        assert_eq!(code, 0, "AXRaise failed on iteration {i}");
        loop {
            if reader
                .drain()
                .iter()
                .any(|e| matches!(e, DeskEvent::Focus { pid: p, .. } if *p == pid))
            {
                lat.push(t0.elapsed());
                break;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(2),
                "no Focus event within 2 s of raising window {i}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let m = p50(lat.clone());
    println!("focus event latency: p50 = {m:?}, all = {lat:?}");
    assert!(
        m < Duration::from_millis(50),
        "p50 {m:?} is not under 50 ms"
    );
    obs.stop();
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes its own scratch document"]
fn hw_frontmost_follows_the_scratch_textedit_and_reports_app_activated() {
    require_trusted("hw_frontmost_follows_the_scratch_textedit_and_reports_app_activated");
    // The tracker seeds itself silently with whoever is in front when it starts: that is not a change,
    // so no AppActivated follows for it. A previous test (or the user) may have left TextEdit in front,
    // and then activating it again is no transition (this made the first hardware run fail). Put
    // Finder in front first, so TextEdit's activation is a real change.
    let finder = find_pid("Finder").expect("Finder is not running");
    osascript("tell application \"Finder\" to activate");
    assert!(
        wait_until(Duration::from_secs(3), || super::front_pid()
            == Some(finder)),
        "Finder did not become frontmost"
    );
    let log = EventLog::new(128);
    let reader = log.reader();
    // The test process spins no main run loop, so it opts in to the poller; production passes None.
    let front = MacFrontmost::start(own_pid(), log, Some(Duration::from_millis(200)))
        .expect("frontmost tracker must start");
    let doc = ScratchDoc::open(); // activates TextEdit
    let (pid, _snap, _act) = doc.snapshot();

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if front
            .frontmost()
            .is_some_and(|a| a.pid == pid && a.bundle_id == "com.apple.TextEdit")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "frontmost() is {:?}, expected TextEdit ({pid})",
            front.frontmost()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let events = reader.drain();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DeskEvent::AppActivated { pid: p, .. } if *p == pid)),
        "no AppActivated event for TextEdit: {events:?}"
    );
    assert!(
        front.frontmost().is_none_or(|a| a.pid != own_pid()),
        "the frontmost app is never this process"
    );
    front.stop();
}

/// Quits Calculator on drop. The test using it has checked that Calculator was not running before it
/// launched one, so this only ever closes the test's own instance.
struct QuitCalculator;

impl Drop for QuitCalculator {
    fn drop(&mut self) {
        let _ = Command::new("osascript")
            .arg("-e")
            .arg("tell application \"Calculator\" to quit")
            .output();
    }
}

/// The "this app is in front" branch of the probe: pretend whoever is in front now is Atlas. The window
/// server's list must then name another app (needs one other app with a window on screen).
#[test]
#[ignore = "hardware: needs a logged-in desktop with at least two apps that have windows on screen"]
fn hw_window_order_names_an_app_behind_the_one_in_front() {
    use crate::atlas::mac::launch;

    let windows = launch::windows_front_to_back();
    assert!(
        !windows.is_empty(),
        "the window server listed no on-screen windows"
    );
    let front = crate::atlas::mac::front_pid().expect("no front process");
    let behind = launch::front_app(front).expect("no other app has an ordinary window on screen");
    assert_ne!(behind.pid, front);
    assert!(!behind.name.is_empty(), "{behind:?}");
    println!("behind the front app ({front}): {behind:?}");
}

/// On the real desktop: "open the calculator app" (a fuzzy name) launches Calculator through the same
/// `open_app` the actuator and the target-less path use, and the frontmost probe then finds it (this
/// app, or here the test, is never the target).
#[test]
#[ignore = "hardware: launches and quits its own Calculator (refuses if one is already running)"]
fn hw_open_launches_calculator_by_a_fuzzy_name_and_the_probe_finds_it() {
    use crate::atlas::mac::launch;
    use crate::atlas::target::{match_app, open_argv};

    assert!(
        !app_running("Calculator"),
        "Calculator is already running; quit it first. This test only launches and quits its own Calculator."
    );
    let apps = launch::installed_apps();
    let found = match_app("the calculator app", &apps, &[], &Default::default())
        .map(|a| (a.name.clone(), a.path.clone()));
    let (name, path) =
        found.unwrap_or_else(|| panic!("no Calculator among {} installed apps", apps.len()));
    assert_eq!(name, "Calculator", "{path}");

    let _guard = QuitCalculator;
    launch::open_app(&open_argv(
        "the calculator app",
        &apps,
        &[],
        &Default::default(),
    ))
    .expect("open -a <Calculator.app> failed");
    let deadline = Instant::now() + Duration::from_secs(10);
    while find_pid("Calculator").is_none() {
        assert!(Instant::now() < deadline, "Calculator never started");
        std::thread::sleep(Duration::from_millis(100));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let front = launch::front_app(own_pid());
        if front
            .as_ref()
            .is_some_and(|a| a.name == "Calculator" && a.bundle_id == "com.apple.calculator")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the probe never saw Calculator in front, last answer: {front:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `Action::Spotlight` on the real desktop. The act is aimed at Finder's snapshot handle (an app
/// that is always running and takes no text from this test), and must still open Spotlight globally through the HID
/// tap, type the name there and launch Calculator, leaving the driven app alone. Run it with the Mac unlocked and no
/// other app grabbing cmd+space:
///   cargo test --lib atlas::mac::hw_tests::hw_spotlight -- --ignored --test-threads=1 --nocapture
#[test]
#[ignore = "hardware: needs Accessibility; presses cmd+space and launches (then quits) its own Calculator, refuses if one is already running"]
fn hw_spotlight_opens_calculator_by_name_through_the_global_hid_tap() {
    use crate::atlas::mac::launch;

    require_trusted("hw_spotlight_opens_calculator_by_name_through_the_global_hid_tap");
    assert!(
        !app_running("Calculator"),
        "Calculator is already running; quit it first. This test only launches and quits its own Calculator."
    );
    let finder = find_pid("Finder").expect("Finder is not running");
    let (_snap, act) = MacAct::snapshot(finder, &budget());
    let _guard = QuitCalculator;

    let r = actuate(
        &act,
        &resolved(
            Action::Spotlight("Calculator".into()),
            finder,
            "com.apple.finder",
            None,
        ),
        None,
    );
    println!("SPOTLIGHT calculator: {r:?}");
    assert_eq!(r.delivery, Delivery::Sent, "{r:?}");

    let deadline = Instant::now() + Duration::from_secs(10);
    while find_pid("Calculator").is_none() {
        assert!(
            Instant::now() < deadline,
            "Calculator never started: Spotlight did not run the query (result {r:?})"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let front = launch::front_app(own_pid());
        if front
            .as_ref()
            .is_some_and(|a| a.name == "Calculator" && a.bundle_id == "com.apple.calculator")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Calculator never came to the front, last answer: {front:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // The receipt is the contract's own: the frontmost app changed within ~1500 ms, so it is verified.
    println!("SPOTLIGHT receipt: {:?}", receipt(r.delivery, r.verify));
}

// ---------------------------------------------------------------------------------------
// ClickAt / DragAt / OpenUrl on the real desktop.
//
//   cargo test --lib atlas::mac::hw_tests::hw_v2 -- --ignored --test-threads=1 --nocapture
//
// Each test opens and quits what it uses (Calculator, a scratch TextEdit document, a throwaway
// Chrome profile on a file:// fixture). The user's own Chrome is only touched by the OpenUrl test, which
// closes the tab it opened.
// ---------------------------------------------------------------------------------------

use crate::atlas::action::MouseButton;
use crate::atlas::model::Rect;

fn centre_of(r: &Rect) -> (f64, f64) {
    (r.x + r.w / 2.0, r.y + r.h / 2.0)
}

fn click_by_pixel(
    pid: i32,
    bundle: &str,
    x: f64,
    y: f64,
    button: MouseButton,
    count: u8,
) -> ResolvedAction {
    resolved(
        Action::ClickAt {
            x,
            y,
            button,
            count,
            mods: Default::default(),
        },
        pid,
        bundle,
        None,
    )
}

#[test]
#[ignore = "hardware: needs Accessibility; launches and quits its own Calculator (refuses if one is already running)"]
fn hw_click_at_the_centre_of_a_calculator_key_presses_it() {
    require_trusted("hw_click_at_the_centre_of_a_calculator_key_presses_it");
    let _calc = ScratchCalculator::launch();
    let deadline = Instant::now() + Duration::from_secs(8);
    let (pid, snap, act) = loop {
        if let Some(pid) = find_pid("Calculator") {
            let (snap, act) = MacAct::snapshot(pid, &budget());
            if snap.nodes.iter().any(|n| {
                n.role == "AXButton" && (n.desc == "7" || n.title == "7") && n.frame.is_some()
            }) {
                break (pid, snap, act);
            }
        }
        assert!(
            Instant::now() < deadline,
            "Calculator never showed a button labelled 7"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    let seven = snap
        .nodes
        .iter()
        .find(|n| n.role == "AXButton" && (n.desc == "7" || n.title == "7"))
        .unwrap();
    let (x, y) = centre_of(&seven.frame.unwrap());
    let watch = RealInputWatch::start();
    let before = pointer();

    let r = actuate(
        &act,
        &click_by_pixel(pid, "com.apple.calculator", x, y, MouseButton::Left, 1),
        None,
    );
    println!("CLICK_AT calculator 7: {r:?}");
    assert_eq!(r.delivery, Delivery::Sent, "{r:?}");
    let after = pointer();
    if watch.real_pointer_input_seen() {
        println!("pointer comparison skipped: the user moved the mouse ({before:?} -> {after:?})");
    } else {
        assert_eq!(
            after, before,
            "the real pointer moved with no real mouse input seen"
        );
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let (now, _) = MacAct::snapshot(pid, &budget());
        let shown: Vec<String> = now.nodes.iter().filter_map(|n| n.value.clone()).collect();
        if shown.iter().any(|v| digits(v) == "7") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no display value equal to 7 after clicking it: {shown:?}"
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[test]
#[ignore = "hardware: needs Accessibility and Automation for TextEdit; creates and closes its own scratch document"]
fn hw_double_click_at_selects_a_word_in_a_scratch_textedit_document() {
    require_trusted("hw_double_click_at_selects_a_word_in_a_scratch_textedit_document");
    let doc = ScratchDoc::open();
    // One long word: any point over it is inside the word.
    osascript(&format!(
        "tell application \"TextEdit\" to set text of (first document whose name is \"{}\") to \"atlaswordatlasword\"",
        doc.name
    ));
    let (pid, snap, act) = doc.snapshot();
    let area = first_with_role(&snap, "AXTextArea");
    let f = snap.nodes[area.0 as usize]
        .frame
        .expect("the text area has a frame");
    // The first 12 pt Helvetica line sits at about 3..16 pt below the top of the area (a click below
    // the text only puts the caret at the end); 30 pt in and 8 pt down is over its first letters.
    let (x, y) = (f.x + 30.0, f.y + 8.0);

    // Nothing is selected before (a click first would only place the caret).
    let (_, probe) = MacAct::snapshot(pid, &budget());
    let before = probe
        .read_target(area)
        .expect("read the text area")
        .facts
        .has_selection;
    assert_eq!(
        before,
        Some(false),
        "nothing selected before the double click"
    );

    let r = actuate(
        &act,
        &click_by_pixel(pid, "com.apple.TextEdit", x, y, MouseButton::Left, 2),
        None,
    );
    println!("DOUBLE_CLICK_AT textedit: {r:?}");
    assert_eq!(r.delivery, Delivery::Sent, "{r:?}");

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let (_, probe) = MacAct::snapshot(pid, &budget());
        if probe
            .read_target(area)
            .expect("read the text area")
            .facts
            .has_selection
            == Some(true)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the double click selected nothing"
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Expects Chrome as the default browser; the tab this test opened is closed by its URL.
#[test]
#[ignore = "hardware: opens https://example.com in the default browser and closes that tab again"]
fn hw_open_url_opens_the_page_in_the_default_browser() {
    require_trusted("hw_open_url_opens_the_page_in_the_default_browser");
    // Any bound app will do as the actuator's handle; a scratch TextEdit document is the one this suite owns.
    let doc = ScratchDoc::open();
    let (pid, _, act) = doc.snapshot();
    let url = "https://example.com/?atlas-hw";
    let tab_count = || -> i64 {
        osascript(
            "tell application \"Google Chrome\"\n  set n to 0\n  repeat with w in windows\n    repeat with t in tabs of w\n      if URL of t contains \"atlas-hw\" then set n to n + 1\n    end repeat\n  end repeat\n  return n\nend tell",
        )
        .parse()
        .unwrap_or(-1)
    };
    let chrome_was_running = app_running("Google Chrome");
    let r = actuate(
        &act,
        &resolved(Action::OpenUrl(url.into()), pid, "com.apple.TextEdit", None),
        None,
    );
    println!("OPEN_URL: {r:?}");
    let opened = (|| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if app_running("Google Chrome") && tab_count() >= 1 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        false
    })();
    // Close only the tab(s) this test opened, whatever the outcome.
    if app_running("Google Chrome") {
        osascript(
            "tell application \"Google Chrome\"\n  repeat with w in windows\n    repeat with i from (count of tabs of w) to 1 by -1\n      if URL of tab i of w contains \"atlas-hw\" then close tab i of w\n    end repeat\n  end repeat\nend tell",
        );
        if !chrome_was_running {
            osascript("tell application \"Google Chrome\" to quit");
        }
    }
    assert_eq!(r.delivery, Delivery::Sent, "{r:?}");
    assert!(opened, "the URL did not open in Chrome");
}

/// A throwaway Chrome (own profile directory, own process) showing a file:// fixture whose body turns
/// every kind of click into a window title the test reads back through the window's AX title.
struct ScratchChrome {
    child: std::process::Child,
    dir: std::path::PathBuf,
}

impl ScratchChrome {
    fn launch() -> ScratchChrome {
        let dir = std::env::temp_dir().join(format!("atlas-hw-chrome-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let page = dir.join("fixture.html");
        std::fs::write(
            &page,
            "<!doctype html><title>atlas-fixture</title>\
             <body style=\"margin:0;height:100vh;font:48px sans-serif\" \
             onclick=\"window.n=(window.n||0)+1;document.title='clicked '+window.n\" \
             ondblclick=\"document.title='double'\" \
             oncontextmenu=\"document.title='context';return false\">click me</body>",
        )
        .unwrap();
        let child = Command::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
            .arg(format!("--user-data-dir={}", dir.join("profile").display()))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--window-position=120,120",
                "--window-size=900,700",
            ])
            .arg(format!("file://{}", page.display()))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("could not start Chrome");
        ScratchChrome { child, dir }
    }

    fn title(&self) -> String {
        let (s, _) = MacAct::snapshot(self.child.id() as i32, &budget());
        s.nodes.first().map(|n| n.title.clone()).unwrap_or_default()
    }

    fn wait_title(&self, want: &str, secs: u64) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if self.title().contains(want) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    }
}

impl Drop for ScratchChrome {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Its helpers carry the same profile argument.
        let _ = Command::new("pkill")
            .args(["-f", &format!("user-data-dir={}", self.dir.display())])
            .status();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
#[ignore = "hardware: needs Accessibility; launches and kills its own throwaway Chrome profile on a file:// fixture"]
fn hw_click_at_lands_in_chrome_web_content() {
    require_trusted("hw_click_at_lands_in_chrome_web_content");
    let chrome = ScratchChrome::launch();
    assert!(
        chrome.wait_title("atlas-fixture", 20),
        "the fixture never loaded, title {:?}",
        chrome.title()
    );
    let pid = chrome.child.id() as i32;
    let (snap, act) = MacAct::snapshot(pid, &budget());
    let win = snap.nodes[0].frame.expect("the Chrome window has a frame");
    // Well inside the page, below the toolbar.
    let (x, y) = (win.x + win.w / 2.0, win.y + win.h / 2.0 + 60.0);
    let watch = RealInputWatch::start();
    let before = pointer();

    let single = actuate(
        &act,
        &click_by_pixel(pid, "com.google.Chrome", x, y, MouseButton::Left, 1),
        None,
    );
    println!(
        "CHROME single click: {single:?}; title now {:?}",
        chrome.title()
    );
    assert_eq!(single.delivery, Delivery::Sent, "{single:?}");
    assert!(
        chrome.wait_title("clicked 1", 3),
        "the click did not reach the page: title {:?}",
        chrome.title()
    );

    let (_, act) = MacAct::snapshot(pid, &budget());
    let dbl = actuate(
        &act,
        &click_by_pixel(pid, "com.google.Chrome", x, y, MouseButton::Left, 2),
        None,
    );
    println!(
        "CHROME double click: {dbl:?}; title now {:?}",
        chrome.title()
    );
    assert!(
        chrome.wait_title("double", 3),
        "the double click did not reach the page: title {:?}",
        chrome.title()
    );

    let (_, act) = MacAct::snapshot(pid, &budget());
    let right = actuate(
        &act,
        &click_by_pixel(pid, "com.google.Chrome", x, y, MouseButton::Right, 1),
        None,
    );
    println!(
        "CHROME right click: {right:?}; title now {:?}",
        chrome.title()
    );
    assert!(
        chrome.wait_title("context", 3),
        "the right click did not reach the page: title {:?}",
        chrome.title()
    );

    // The foreground path moved the real pointer onto the page and back: it must be where it was, and the
    // tap must have seen those moves as ours (tagged), not as a person taking over.
    let after = pointer();
    let seen = watch.real_pointer_input_seen();
    println!("CHROME pointer before {before:?} after {after:?}; untagged pointer input seen by the tap: {seen}");
    assert_eq!(after, before, "the real pointer was not put back");
    assert!(
        !seen,
        "the tap saw the foreground events as a person's (untagged), or a person moved the mouse"
    );
}
