use super::*;
use std::os::unix::fs::PermissionsExt;

/// A stand-in for codex that writes down what it was given and then runs `turn`.
fn codex(dir: &Path, turn: &str) -> Codex {
    let exe = dir.join("codex");
    let body = format!(
        r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'codex-cli 0.180.0'; exit 0; fi
if [ "$1" = features ]; then printf 'shell_tool  stable  true\nhooks  stable  true\n'; exit 0; fi
printf '%s\n' "$@" > "{d}/args"
cat > "{d}/stdin"
env > "{d}/env"
pwd > "{d}/cwd"
cat instructions.md > "{d}/instructions"
[ -f screen.jpg ] && cat screen.jpg > "{d}/picture"
{turn}
"#,
        d = dir.display()
    );
    std::fs::write(&exe, body).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut c = Codex::new("gpt-5.5", "low", "You plan.", &dir.join("runs"));
    c.program = Some(exe);
    c
}

const ANSWER: &str = r#"printf '%s\n' '{"type":"thread.started","thread_id":"1"}'
printf '%s\n' '{"type":"item.completed","item":{"id":"0","type":"reasoning","text":"hm"}}'
printf '%s\n' '{"type":"item.completed","item":{"id":"1","type":"agent_message","text":"click \"OK\"\ndone"}}'
printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":7,"output_tokens":3}}'"#;

fn turn(c: &mut Codex, jpeg: Option<&[u8]>) -> (TurnOutcome, Vec<String>) {
    let mut heard = Vec::new();
    let out = c.run_turn(
        "Request: open help",
        jpeg,
        &AtomicBool::new(false),
        &mut |t| {
            heard.push(t.to_string());
        },
    );
    (out, heard)
}

#[test]
fn an_answer_is_handed_on_and_the_folder_is_gone_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = codex(dir.path(), ANSWER);
    let (out, heard) = turn(&mut c, Some(b"jpeg bytes"));
    let TurnOutcome::Done(r) = out else {
        panic!("{out:?}")
    };
    assert!(r.result.ok);
    assert_eq!(r.result.text, "click \"OK\"\ndone");
    assert_eq!(r.result.usage.input_tokens, 7);
    assert_eq!(heard, ["click \"OK\"\ndone", MESSAGE_END]);
    let read = |n: &str| std::fs::read_to_string(dir.path().join(n)).unwrap();
    assert_eq!(read("stdin"), "Request: open help");
    assert_eq!(read("instructions"), "You plan.");
    assert_eq!(read("picture"), "jpeg bytes");
    assert_eq!(
        std::fs::read_dir(dir.path().join("runs")).unwrap().count(),
        0
    );
}

#[test]
fn it_is_locked_down_and_the_request_is_not_among_the_arguments() {
    let dir = tempfile::tempdir().unwrap();
    turn(&mut codex(dir.path(), ANSWER), None);
    let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
    let args: Vec<&str> = args.lines().collect();
    for a in [
        "--ephemeral",
        "--ignore-user-config",
        "--ignore-rules",
        "read-only",
        "approval_policy=\"never\"",
        "web_search=\"disabled\"",
        "project_doc_max_bytes=0",
        "gpt-5.5",
    ] {
        assert!(args.contains(&a), "{a} is missing in {args:?}");
    }
    let off: Vec<&&str> = args
        .windows(2)
        .filter(|w| w[0] == "--disable")
        .map(|w| &w[1])
        .collect();
    assert_eq!(off, [&"shell_tool", &"hooks"], "those this version knows");
    assert!(!args
        .iter()
        .any(|a| a.contains("open help") || a.contains("You plan")));
    let env = std::fs::read_to_string(dir.path().join("env")).unwrap();
    assert!(
        !env.contains("CARGO"),
        "it inherits what it needs, not all: {env}"
    );
}

#[test]
fn a_version_that_cannot_be_locked_down_is_not_used() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = codex(dir.path(), ANSWER);
    let exe = dir.path().join("old");
    std::fs::write(&exe, "#!/bin/sh\n[ \"$1\" = --version ] && echo 0.9.0 && exit 0\n[ \"$1\" = features ] && exit 2\necho ran > ran\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    c.program = Some(exe);
    assert!(matches!(turn(&mut c, None).0, TurnOutcome::Eof { stderr } if stderr == NOT_CHECKED));
    assert!(!dir.path().join("args").exists());
}

#[test]
fn a_version_that_nobody_has_checked_yet_is_not_used() {
    for (version, used) in [
        ("0.180.0", true),
        ("0.144.2", true),
        ("0.180.1", false),
        ("0.181.0-alpha.1", false),
        ("1.0.0", false),
        ("unknown", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut c = codex(dir.path(), ANSWER);
        let exe = c.program.clone().unwrap();
        let body = std::fs::read_to_string(&exe).unwrap();
        std::fs::write(&exe, body.replace("codex-cli 0.180.0", version)).unwrap();
        let (out, _) = turn(&mut c, None);
        assert_eq!(
            matches!(out, TurnOutcome::Done(_)),
            used,
            "{version}: {out:?}"
        );
        assert_eq!(dir.path().join("args").exists(), used, "{version}");
    }
}

#[test]
fn a_failed_turn_a_silent_end_and_a_stuck_one_are_told_apart() {
    let dir = tempfile::tempdir().unwrap();
    let failed = r#"printf '%s\n' '{"type":"turn.failed","error":{"message":"429 usage limit"}}'"#;
    let (out, _) = turn(&mut codex(dir.path(), failed), None);
    assert!(
        matches!(&out, TurnOutcome::Done(r) if !r.result.ok && r.result.error.as_deref() == Some("429 usage limit")),
        "{out:?}"
    );
    let end = r#"printf '%s\n' '{"type":"error","message":"not logged in"}'; exit 1"#;
    let (out, _) = turn(&mut codex(dir.path(), end), None);
    assert!(
        matches!(&out, TurnOutcome::Eof { stderr } if stderr == "not logged in"),
        "{out:?}"
    );
    let ms = Duration::from_millis;
    let mut c = codex(dir.path(), "sleep 30").with_timeouts(ms(1500), ms(1500));
    let (out, _) = turn(&mut c, None);
    assert_eq!(out, TurnOutcome::TimedOut { first_delta: false });
}

#[test]
fn a_cancelled_turn_kills_the_program() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = codex(
        dir.path(),
        &format!("echo $$ > {}/pid; sleep 30", dir.path().display()),
    );
    let cancel = AtomicBool::new(false);
    let pid = dir.path().join("pid");
    std::thread::scope(|s| {
        s.spawn(|| {
            for _ in 0..500 {
                if std::fs::read_to_string(&pid).is_ok_and(|p| p.ends_with('\n')) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, Ordering::SeqCst);
        });
        assert_eq!(
            c.run_turn("x", None, &cancel, &mut |_| {}),
            TurnOutcome::Cancelled
        );
    });
    let pid: i32 = std::fs::read_to_string(pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal 0 only asks whether the process is there.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "it still runs");
}
