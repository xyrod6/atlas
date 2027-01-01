// The persistent Atlas log and the one-line-per-planner-turn timing line.
//
// API under test (new module `atlas::logfile`):
// - `AtlasLog::new(dir)`, `AtlasLog::with_max_bytes(dir, max)`, `AtlasLog::append(&self, line)`:
//   appends one line to `<dir>/atlas.log`; before a line that would take the file past `max` bytes
//   the file moves to `<dir>/atlas.log.1` (replacing the one already there) and a new file starts.
//   Best effort: it never panics and never blocks the caller on an error. Embedded line breaks become
//   spaces, so one call is one physical line.
// - `AtlasLog` is `Send + Sync`: the planner thread, the runtime thread and the executor all log.
// - `LOG_FILE` = "atlas.log", `LOG_MAX_BYTES` (~5 MB, the default of `new`).
// - `TurnTiming`, `TurnProcess` and `turn_line`: the `[atlas-turn]` line, numbers and ids only.
// - `install(dir)` / `line(text)`: process-wide mirror; `line` prints to stderr as before and appends to
//   the installed log. Tested through the planner port (`port_tests`), not here: it is global state.
//
// Every line in the FILE (not on stderr) starts with the wall-clock epoch in milliseconds
// and one space: `1734355200123 [atlas-turn] task 7 ...`. The stamp is taken when the line is
// appended; the rest of the line is exactly what the caller gave (after the line-break scrub).

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use proptest::prelude::*;

use crate::atlas::logfile::*;

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// `<epoch ms> <line>` of one file line.
fn split_stamp(l: &str) -> (u64, &str) {
    let (stamp, rest) = l
        .split_once(' ')
        .unwrap_or_else(|| panic!("no stamp in {l:?}"));
    assert!(
        !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit()),
        "a file line starts with the epoch ms and a space: {l:?}"
    );
    (stamp.parse().unwrap(), rest)
}

fn unstamp(l: &str) -> &str {
    split_stamp(l).1
}

/// The file's text with every line's stamp removed.
fn unstamped(text: &str) -> String {
    text.lines().map(|l| format!("{}\n", unstamp(l))).collect()
}

fn size(dir: &Path, name: &str) -> u64 {
    std::fs::metadata(dir.join(name)).map_or(0, |m| m.len())
}

/// `[atlas] seq 000007`: 20 bytes plus the newline.
fn seq_line(i: u32) -> String {
    format!("[atlas] seq {i:06}")
}

fn seq_of(line: &str) -> u32 {
    unstamp(line)
        .strip_prefix("[atlas] seq ")
        .unwrap_or_else(|| panic!("not a log line of ours: {line:?}"))
        .parse()
        .unwrap()
}

// ---- the file

#[test]
fn a_line_is_appended_in_order_one_per_call() {
    let dir = tempfile::tempdir().unwrap();
    let log = AtlasLog::new(dir.path());
    log.append("[atlas] first 1");
    log.append("[atlas-turn] second 2");
    assert_eq!(
        unstamped(&read(dir.path(), LOG_FILE)),
        "[atlas] first 1\n[atlas-turn] second 2\n"
    );
    assert_eq!(LOG_FILE, "atlas.log");
}

#[test]
fn every_file_line_starts_with_the_wall_clock_epoch_ms_of_its_append() {
    let dir = tempfile::tempdir().unwrap();
    let log = AtlasLog::new(dir.path());
    let before = wall_ms();
    log.append("[atlas] first");
    std::thread::sleep(std::time::Duration::from_millis(30));
    log.append("[atlas] second");
    let after = wall_ms();
    let text = read(dir.path(), LOG_FILE);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text:?}");
    let (t1, r1) = split_stamp(lines[0]);
    let (t2, r2) = split_stamp(lines[1]);
    assert_eq!((r1, r2), ("[atlas] first", "[atlas] second"));
    assert!(
        t1 >= before && t2 <= after && t1 <= t2,
        "stamps {t1} {t2} must lie in {before}..={after}"
    );
    assert!(
        t2 - t1 >= 25,
        "each line is stamped when it is appended, not once per file: {t1} {t2}"
    );
    assert!(t1 > 1_000_000_000_000, "milliseconds, not seconds: {t1}");
}

#[test]
fn a_rotated_line_is_stamped_too() {
    let dir = tempfile::tempdir().unwrap();
    let log = AtlasLog::with_max_bytes(dir.path(), 60);
    for i in 0..6 {
        log.append(&seq_line(i));
    }
    for name in [LOG_FILE, "atlas.log.1"] {
        let text = read(dir.path(), name);
        assert!(!text.is_empty(), "{name}");
        text.lines().for_each(|l| {
            split_stamp(l);
        });
    }
}

#[test]
fn a_new_log_on_the_same_dir_appends_to_what_an_earlier_run_wrote() {
    let dir = tempfile::tempdir().unwrap();
    AtlasLog::new(dir.path()).append("[atlas] run one");
    AtlasLog::new(dir.path()).append("[atlas] run two");
    assert_eq!(
        unstamped(&read(dir.path(), LOG_FILE)),
        "[atlas] run one\n[atlas] run two\n"
    );
}

#[test]
fn a_line_break_inside_a_line_cannot_forge_a_second_line() {
    let dir = tempfile::tempdir().unwrap();
    let log = AtlasLog::new(dir.path());
    log.append("[atlas] a\n[atlas] forged\r\nmore");
    let text = read(dir.path(), LOG_FILE);
    assert_eq!(text.lines().count(), 1, "{text:?}");
    assert!(text.ends_with('\n'), "{text:?}");
    assert!(text.contains("forged"), "the words are kept: {text:?}");
    split_stamp(text.trim_end());
}

#[test]
fn unicode_is_written_intact() {
    let dir = tempfile::tempdir().unwrap();
    let log = AtlasLog::new(dir.path());
    log.append("[atlas] ünï 日本語 🦅");
    assert_eq!(
        unstamped(&read(dir.path(), LOG_FILE)),
        "[atlas] ünï 日本語 🦅\n"
    );
}

#[test]
fn a_dir_that_cannot_be_written_is_not_an_error_for_the_caller() {
    let dir = tempfile::tempdir().unwrap();
    // A regular file where the directory should be: every open fails.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    let log = AtlasLog::new(&blocker.join("sub"));
    log.append("[atlas] nowhere to go");
    log.append("[atlas] still nowhere");
    // And one that does not exist at all.
    AtlasLog::new(&dir.path().join("missing").join("deeper")).append("[atlas] x");
}

// ---- rotation

#[test]
fn the_file_rotates_to_dot_one_and_both_stay_within_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let log = AtlasLog::with_max_bytes(dir.path(), 400);
    // ~35 bytes a line (a 13-digit stamp, a space, 20 bytes, the newline): eleven fit under 400.
    for i in 0..3 {
        log.append(&seq_line(i));
    }
    assert!(
        !dir.path().join("atlas.log.1").exists(),
        "nothing to rotate yet"
    );
    for i in 3..60 {
        log.append(&seq_line(i));
        assert!(size(dir.path(), "atlas.log") <= 400, "after line {i}");
    }
    assert!(dir.path().join("atlas.log.1").exists());
    assert!(size(dir.path(), "atlas.log.1") <= 400);
    assert!(
        !dir.path().join("atlas.log.2").exists(),
        "one old file is kept, no more"
    );

    // Old then new, the newest line last, nothing doubled and nothing in between lost.
    let old = read(dir.path(), "atlas.log.1");
    let new = read(dir.path(), LOG_FILE);
    let seqs: Vec<u32> = old.lines().chain(new.lines()).map(seq_of).collect();
    assert!(seqs.len() >= 5, "{seqs:?}");
    assert_eq!(*seqs.last().unwrap(), 59, "{seqs:?}");
    assert!(
        seqs.windows(2).all(|w| w[1] == w[0] + 1),
        "a rotation must not drop, repeat or split lines: {seqs:?}"
    );
}

#[test]
fn a_file_that_is_already_over_the_cap_when_the_log_starts_is_rotated_by_the_first_line() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(LOG_FILE), "x".repeat(300) + "\n").unwrap();
    let log = AtlasLog::with_max_bytes(dir.path(), 100);
    log.append(&seq_line(1));
    assert_eq!(unstamped(&read(dir.path(), LOG_FILE)), seq_line(1) + "\n");
    assert_eq!(size(dir.path(), "atlas.log.1"), 301);
}

#[test]
fn a_line_longer_than_the_whole_cap_is_kept_whole() {
    let dir = tempfile::tempdir().unwrap();
    let log = AtlasLog::with_max_bytes(dir.path(), 50);
    let long = format!("[atlas] {}", "y".repeat(200));
    log.append(&long);
    assert_eq!(unstamped(&read(dir.path(), LOG_FILE)), format!("{long}\n"));
    // And the next line is not stuck behind it.
    log.append("[atlas] after");
    assert_eq!(unstamped(&read(dir.path(), LOG_FILE)), "[atlas] after\n");
    assert_eq!(
        unstamped(&read(dir.path(), "atlas.log.1")),
        format!("{long}\n")
    );
}

#[test]
fn the_default_cap_is_about_five_megabytes() {
    // 4 MiB already in the file: the line fits, nothing rotates.
    let dir = tempfile::tempdir().unwrap();
    let f = std::fs::File::create(dir.path().join(LOG_FILE)).unwrap();
    f.set_len(4 * 1024 * 1024).unwrap();
    drop(f);
    AtlasLog::new(dir.path()).append("[atlas] fits");
    assert!(!dir.path().join("atlas.log.1").exists());
    assert!(size(dir.path(), LOG_FILE) > 4 * 1024 * 1024);

    // 6 MiB: past ~5 MB, so the next line starts a new file.
    let dir = tempfile::tempdir().unwrap();
    let f = std::fs::File::create(dir.path().join(LOG_FILE)).unwrap();
    f.set_len(6 * 1024 * 1024).unwrap();
    drop(f);
    AtlasLog::new(dir.path()).append("[atlas] rotates");
    assert_eq!(size(dir.path(), "atlas.log.1"), 6 * 1024 * 1024);
    assert_eq!(unstamped(&read(dir.path(), LOG_FILE)), "[atlas] rotates\n");
}

#[test]
fn many_threads_append_whole_lines_and_lose_none() {
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(AtlasLog::new(dir.path()));
    let handles: Vec<_> = (0..8)
        .map(|t| {
            let log = log.clone();
            std::thread::spawn(move || {
                for i in 0..50 {
                    log.append(&format!("[atlas] t{t} i{i:03} {}", "z".repeat(200)));
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let text = read(dir.path(), LOG_FILE);
    let mut seen: Vec<(u32, u32)> = text
        .lines()
        .map(|l| {
            let l = unstamp(l);
            let rest = l.strip_prefix("[atlas] t").expect(l);
            let (t, rest) = rest.split_once(" i").expect(l);
            let (i, pad) = rest.split_once(' ').expect(l);
            assert_eq!(pad, "z".repeat(200), "a torn line: {l:?}");
            (t.parse().unwrap(), i.parse().unwrap())
        })
        .collect();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 400, "lines lost or doubled");
}

// ---- the turn line

fn timing() -> TurnTiming {
    TurnTiming {
        task: 7,
        turn: 1,
        process: TurnProcess::Reused,
        capture_ms: 12,
        snapshot_ms: 34,
        nodes: 56,
        image_bytes: 7890,
        ttft_ms: Some(111),
        turn_ms: 222,
        lines: 3,
        input_tokens: Some(1500),
        cache_read_tokens: Some(1200),
    }
}

#[test]
fn the_turn_line_has_every_field_in_the_documented_order() {
    assert_eq!(
        turn_line(&timing()),
        "[atlas-turn] task 7 turn 1 process reused capture_ms 12 snapshot_ms 34 nodes 56 \
         image_bytes 7890 ttft_ms 111 turn_ms 222 lines 3 input_tokens 1500 cache_read_tokens 1200"
    );
}

#[test]
fn the_process_is_spare_reused_or_cold() {
    for (p, word) in [
        (TurnProcess::Spare, "spare"),
        (TurnProcess::Reused, "reused"),
        (TurnProcess::Cold, "cold"),
    ] {
        let line = turn_line(&TurnTiming {
            process: p,
            ..timing()
        });
        assert!(
            line.contains(&format!(" process {word} capture_ms ")),
            "{line}"
        );
    }
}

#[test]
fn token_fields_the_result_did_not_carry_are_omitted_not_zero() {
    let none = turn_line(&TurnTiming {
        input_tokens: None,
        cache_read_tokens: None,
        ..timing()
    });
    assert!(!none.contains("input_tokens"), "{none}");
    assert!(!none.contains("cache_read_tokens"), "{none}");
    assert!(none.ends_with("lines 3"), "{none}");

    let one = turn_line(&TurnTiming {
        input_tokens: Some(9),
        cache_read_tokens: None,
        ..timing()
    });
    assert!(one.ends_with("lines 3 input_tokens 9"), "{one}");
}

#[test]
fn a_turn_that_never_saw_text_has_no_time_to_first_token() {
    let line = turn_line(&TurnTiming {
        ttft_ms: None,
        ..timing()
    });
    assert!(!line.contains("ttft_ms"), "{line}");
    assert!(line.contains("turn_ms 222"), "{line}");
}

#[test]
fn the_largest_numbers_do_not_break_the_line() {
    let line = turn_line(&TurnTiming {
        task: u64::MAX,
        turn: u32::MAX,
        capture_ms: u64::MAX,
        snapshot_ms: u64::MAX,
        nodes: usize::MAX,
        image_bytes: usize::MAX,
        ttft_ms: Some(u64::MAX),
        turn_ms: u64::MAX,
        lines: usize::MAX,
        input_tokens: Some(u64::MAX),
        cache_read_tokens: Some(u64::MAX),
        ..timing()
    });
    assert_eq!(line.lines().count(), 1);
    assert!(line.contains(&u64::MAX.to_string()));
}

proptest! {
    /// The line is a fixed prefix, an enum word and `name number` pairs: there is no slot a transcript,
    /// typed text, element label or screen text could get into.
    #[test]
    fn the_turn_line_is_numbers_and_ids_only(
        task in any::<u64>(),
        turn in any::<u32>(),
        process in 0u8..3,
        a in any::<u64>(),
        b in any::<u64>(),
        nodes in any::<u32>(),
        bytes in any::<u32>(),
        ttft in proptest::option::of(any::<u64>()),
        lines in any::<u32>(),
        tin in proptest::option::of(any::<u64>()),
        cache in proptest::option::of(any::<u64>()),
    ) {
        let line = turn_line(&TurnTiming {
            task,
            turn,
            process: [TurnProcess::Spare, TurnProcess::Reused, TurnProcess::Cold][process as usize],
            capture_ms: a,
            snapshot_ms: b,
            nodes: nodes as usize,
            image_bytes: bytes as usize,
            ttft_ms: ttft,
            turn_ms: a,
            lines: lines as usize,
            input_tokens: tin,
            cache_read_tokens: cache,
        });
        let re = regex::Regex::new(
            r"^\[atlas-turn\] task \d+ turn \d+ process (spare|reused|cold)( [a-z_]+ \d+)+$",
        )
        .unwrap();
        prop_assert!(re.is_match(&line), "{}", line);
    }
}

/// The text of a panic may hold what was on the screen, and the path of a library the name of who built this.
#[test]
fn a_panic_is_logged_as_its_place_only() {
    let line = panic_line("/Users/dev/.cargo/registry/src/serde-1.0/src/de.rs", 12);
    assert_eq!(line, "[atlas] panic at de.rs:12");
    assert_eq!(
        panic_line("src/atlas/walk.rs", 7),
        "[atlas] panic at walk.rs:7"
    );
}
