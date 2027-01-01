// Planner backends (`backend.rs`): the choice from the settings, the local request shape, the
// event stream, and a whole local turn against a throwaway HTTP server.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use proptest::prelude::*;

use crate::atlas::plan::backend::*;
use crate::atlas::plan::process::TurnOutcome;
use crate::atlas::usage::SETTINGS_FILE;

// ---- the choice

#[test]
fn specs_parse_into_choices() {
    let local = |m: &str, u: &str| PlannerChoice::Local {
        model: m.into(),
        base_url: u.into(),
    };
    assert_eq!(
        PlannerChoice::parse("claude:haiku", None),
        Some(PlannerChoice::Claude {
            model: "haiku".into()
        })
    );
    assert_eq!(
        PlannerChoice::parse("claude:sonnet", None),
        Some(PlannerChoice::sonnet())
    );
    assert_eq!(
        PlannerChoice::parse("claude", None),
        Some(PlannerChoice::sonnet())
    );
    assert_eq!(
        PlannerChoice::parse("local:qwen", Some("http://127.0.0.1:9000/v1")),
        Some(local("qwen", "http://127.0.0.1:9000/v1"))
    );
    for other in ["file:///etc/passwd", "http://192.0.2.2:9000/v1", ""] {
        assert_eq!(
            PlannerChoice::parse("local:q", Some(other)),
            None,
            "{other}"
        );
    }
    for bad in [
        "",
        "gpt:4",
        "claude:",
        "claude:a b",
        "claude:$(x)",
        "local:a;b",
        "LOCAL:x",
    ] {
        assert_eq!(PlannerChoice::parse(bad, None), None, "{bad}");
    }
}

#[test]
fn the_settings_file_selects() {
    let dir = tempfile::tempdir().unwrap();
    let write = |s: &str| std::fs::write(dir.path().join(SETTINGS_FILE), s).unwrap();
    write(r#"{"planner":"claude:haiku","planner_daily_cap":5}"#);
    assert_eq!(load_choice(dir.path()).id(), "claude:haiku");
    write(r#"{"planner":"local:m","local_url":"http://127.0.0.1:1234/v1"}"#);
    assert_eq!(
        load_choice(dir.path()),
        PlannerChoice::Local {
            model: "m".into(),
            base_url: "http://127.0.0.1:1234/v1".into()
        }
    );
}

proptest! {
    #[test]
    fn parse_never_panics(s in "\\PC{0,60}", u in proptest::option::of("\\PC{0,40}")) {
        let _ = PlannerChoice::parse(&s, u.as_deref());
    }
}

// ---- the hedge setting and the process seam -------------------------------------------------------------
// `load_hedge_after(dir) -> Duration`: `hedge_after_ms` of the settings file. Missing file or key, or a
// value that is not an integer within 0..=60000, is the default 4500 ms; 0 is "off" and is returned as
// zero. Read when a task starts, like the planner choice.
// The default is 4500 ms: at 2200 ms it fired on nearly every turn (the median first text was
// 1.6-2.5 s), which doubles the API calls and spends the warm spare. With thinking off a healthy turn
// answers well inside 4.5 s, so the hedge catches stuck primaries only.

#[test]
fn the_hedge_is_four_and_a_half_seconds_unless_the_settings_say_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_hedge_after(dir.path()), Duration::from_millis(4500));
    let write = |s: &str| std::fs::write(dir.path().join(SETTINGS_FILE), s).unwrap();
    for (body, want) in [
        (r#"{"hedge_after_ms": 1500}"#, 1500),
        (r#"{"hedge_after_ms": 0}"#, 0),
        (r#"{"hedge_after_ms": 1}"#, 1),
        (r#"{"hedge_after_ms": 60000}"#, 60_000),
        (
            r#"{"planner":"claude:haiku","hedge_after_ms": 800,"planner_daily_cap": 5}"#,
            800,
        ),
        (r#"{}"#, 4500),
    ] {
        write(body);
        assert_eq!(
            load_hedge_after(dir.path()),
            Duration::from_millis(want),
            "{body}"
        );
    }
}

#[test]
fn a_hedge_setting_that_makes_no_sense_is_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let write = |s: &str| std::fs::write(dir.path().join(SETTINGS_FILE), s).unwrap();
    for junk in [
        r#"{"hedge_after_ms": 60001}"#,
        r#"{"hedge_after_ms": -1}"#,
        r#"{"hedge_after_ms": 1.5}"#,
        r#"{"hedge_after_ms": 2e3}"#,
        r#"{"hedge_after_ms": "1500"}"#,
        r#"{"hedge_after_ms": null}"#,
        r#"{"hedge_after_ms": true}"#,
        r#"{"hedge_after_ms": [1500]}"#,
        r#"{"hedge_after_ms": 99999999999999999999}"#,
        "not json",
        "",
        "[]",
        "7",
    ] {
        write(junk);
        assert_eq!(
            load_hedge_after(dir.path()),
            Duration::from_millis(4500),
            "{junk}"
        );
    }
}

#[test]
fn a_missing_directory_is_the_default_hedge() {
    assert_eq!(
        load_hedge_after(std::path::Path::new("/nonexistent-atlas-dir/x")),
        Duration::from_millis(4500)
    );
}

#[test]
fn only_the_claude_backend_has_a_process_to_hedge_with() {
    // `process_mut` is how the port reaches the `PlannerProcess` behind a `Planner`; a backend with no
    // process (the local chat) answers `None`, so it is never hedged.
    let mut local = Chat::local("m", "http://127.0.0.1:1/v1", "SYSTEM").unwrap();
    assert!(Planner::process_mut(&mut local).is_none());
}

// ---- the request

#[test]
fn the_local_request_carries_the_image_as_a_data_uri() {
    let body = request_body(
        "qwen-vl",
        "high",
        "SYS",
        "the message",
        Some(&[0xFF, 0xD8, 0xFF, 0xD9]),
    );
    assert_eq!(body["model"], "qwen-vl");
    assert_eq!(body["stream"], true);
    assert_eq!(body["reasoning_effort"], "high");
    assert_eq!(
        body["messages"][0],
        serde_json::json!({"role": "system", "content": "SYS"})
    );
    let user = &body["messages"][1];
    assert_eq!(user["role"], "user");
    assert_eq!(user["content"][0]["type"], "image_url");
    assert_eq!(
        user["content"][0]["image_url"]["url"],
        "data:image/jpeg;base64,/9j/2Q=="
    );
    assert_eq!(
        user["content"][1],
        serde_json::json!({"type": "text", "text": "the message"})
    );
}

#[test]
fn without_a_screenshot_the_user_content_is_plain_text() {
    let body = request_body("m", "low", "SYS", "hi", None);
    assert_eq!(body["messages"][1]["content"], "hi");
    assert_eq!(body["reasoning_effort"], "low");
}

#[test]
fn local_chat_sends_the_configured_effort() {
    let (url, server) = serve_once("200 OK", sse(&["x"]));
    let mut chat = Chat::local("qwen", &url, "SYS")
        .unwrap()
        .with_effort("xhigh");
    let out = chat.run_turn("hi", None, &AtomicBool::new(false), &mut |_| {});
    assert!(matches!(out, TurnOutcome::Done(_)));
    let sent = server.join().unwrap();
    assert!(sent.contains("\"reasoning_effort\":\"xhigh\""), "{sent}");
}

// ---- the event stream

#[test]
fn sse_lines_decode_text_and_the_end() {
    let chunk = |t: &str| {
        format!(
            "data: {}",
            serde_json::json!({"choices": [{"delta": {"content": t}}]})
        )
    };
    assert_eq!(
        parse_sse_line(&chunk("click @2\n")),
        Sse::Text("click @2\n".into())
    );
    assert_eq!(
        parse_sse_line(&format!("{}\r", chunk("x"))),
        Sse::Text("x".into())
    );
    assert_eq!(parse_sse_line("data: [DONE]"), Sse::Done);
    assert_eq!(parse_sse_line("data:[DONE]"), Sse::Done);
    for skip in [
        "",
        ": keep-alive",
        "event: ping",
        "data: not json",
        r#"data: {"choices":[{"delta":{"role":"assistant"}}]}"#,
        r#"data: {"choices":[{"delta":{"content":""}}]}"#,
        r#"data: {"choices":[{"delta":{"reasoning_content":"thinking"}}]}"#,
        r#"data: {"choices":[]}"#,
    ] {
        assert_eq!(parse_sse_line(skip), Sse::Skip, "{skip:?}");
    }
}

proptest! {
    #[test]
    fn sse_parsing_never_panics(l in "\\PC{0,200}") {
        let _ = parse_sse_line(&l);
    }
}

// ---- a whole local turn

/// Serves one request: reads it, answers with `status` and `body`, returns what it was sent.
fn serve_once(status: &str, body: String) -> (String, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let status = status.to_string();
    let h = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        // Headers, then as many body bytes as Content-Length says.
        loop {
            let n = s.read(&mut buf).unwrap_or(0);
            got.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&got).to_string();
            if let Some(i) = text.find("\r\n\r\n") {
                let len = text[..i]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if got.len() >= i + 4 + len {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        let head = format!(
            "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n"
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body.as_bytes()).unwrap();
        String::from_utf8_lossy(&got).to_string()
    });
    (url, h)
}

fn sse(parts: &[&str]) -> String {
    let mut out = String::new();
    for p in parts {
        out.push_str(&format!(
            "data: {}\n\n",
            serde_json::json!({"choices": [{"delta": {"content": p}}]})
        ));
    }
    out.push_str("data: [DONE]\n\n");
    out
}

#[test]
fn a_local_turn_streams_the_text_and_sends_the_image() {
    let (url, server) = serve_once("200 OK", sse(&["click ", "@2\n", "done\n"]));
    let mut chat = Chat::local("qwen-vl", &url, "SYSTEM").unwrap();
    let mut seen = Vec::new();
    let out = chat.run_turn(
        "the message",
        Some(&[0xFF, 0xD8, 0xFF, 0xD9]),
        &AtomicBool::new(false),
        &mut |t| seen.push(t.to_string()),
    );
    let TurnOutcome::Done(report) = out else {
        panic!("{out:?}")
    };
    assert!(report.result.ok);
    assert_eq!(report.result.text, "click @2\ndone\n");
    assert_eq!(
        seen,
        ["click ", "@2\n", "done\n"],
        "text arrives as it streams"
    );
    assert!(report.first_delta.is_some());
    let sent = server.join().unwrap();
    assert!(sent.starts_with("POST /v1/chat/completions"), "{sent}");
    assert!(sent.contains("data:image/jpeg;base64,/9j/2Q=="), "{sent}");
    assert!(
        sent.contains("\"stream\":true") && sent.contains("SYSTEM"),
        "{sent}"
    );
}

#[test]
fn a_server_error_is_a_failed_turn_with_its_status() {
    let (url, server) = serve_once("500 Internal Server Error", "model exploded".to_string());
    let mut chat = Chat::local("m", &url, "S").unwrap();
    let out = chat.run_turn("x", None, &AtomicBool::new(false), &mut |_| {});
    let TurnOutcome::Done(report) = out else {
        panic!("{out:?}")
    };
    assert!(!report.result.ok);
    let why = report.result.error.unwrap();
    assert_eq!(why, "500", "what the server wrote may quote the request");
    server.join().unwrap();
}

// ---- the speculative start setting -----------------------------------------------------------------------
// `load_speculative_start(dir) -> bool`: `speculative_start` of the settings file. On unless the file says
// JSON `false` (a missing file or key, or any value that is not a bool, is on).

#[test]
fn speculative_start_is_on_unless_the_settings_say_false() {
    let dir = tempfile::tempdir().unwrap();
    assert!(load_speculative_start(dir.path()), "no file");
    let write = |s: &str| std::fs::write(dir.path().join(SETTINGS_FILE), s).unwrap();
    for (body, want) in [
        (r#"{"speculative_start": false}"#, false),
        (r#"{"speculative_start": true}"#, true),
        (r#"{}"#, true),
        (
            r#"{"planner":"claude:haiku","speculative_start":false,"planner_daily_cap":5}"#,
            false,
        ),
        (r#"{"speculative_start":"false"}"#, true),
        (r#"{"speculative_start":0}"#, true),
        (r#"{"speculative_start":null}"#, true),
        (r#"{"speculative_start":[false]}"#, true),
        ("not json", true),
        ("", true),
        ("[]", true),
    ] {
        write(body);
        assert_eq!(load_speculative_start(dir.path()), want, "{body}");
    }
}

#[test]
fn nothing_listening_is_a_readable_eof() {
    // A port that was just closed.
    let url = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}/v1", l.local_addr().unwrap())
    };
    let mut chat = Chat::local("m", &url, "S").unwrap();
    let out = chat.run_turn("x", None, &AtomicBool::new(false), &mut |_| {});
    let TurnOutcome::Eof { stderr } = out else {
        panic!("{out:?}")
    };
    assert!(stderr.contains("cannot reach"), "{stderr}");
    assert_eq!(chat.name(), "the local planner");
}

#[test]
fn a_cancelled_local_turn_returns_cancelled() {
    let (url, _server) = serve_once("200 OK", sse(&["x"]));
    let mut chat = Chat::local("m", &url, "S").unwrap();
    let out = chat.run_turn("x", None, &AtomicBool::new(true), &mut |_| {});
    assert_eq!(out, TurnOutcome::Cancelled);
}

// ---- selectable planner models and the planner setting ---------------------------------------------------
// The planner get/set pair reads and writes the `planner` / `local_url` keys while preserving every other key of the
// settings file.

#[test]
fn a_lost_or_damaged_setting_is_no_planner_and_never_somebody_elses_computer() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_choice(dir.path()), PlannerChoice::None, "no file");
    let write = |s: &str| std::fs::write(dir.path().join(SETTINGS_FILE), s).unwrap();
    for junk in [
        "not json",
        "",
        "[]",
        "7",
        "{}",
        r#"{"planner":7}"#,
        r#"{"planner":"nope"}"#,
        r#"{"planner":"claude:"}"#,
        r#"{"planner":"api"}"#,
        r#"{"planner":"local:qwen"}"#,
        r#"{"planner":"local:qwen","local_url":"http://192.0.2.2:9000/v1"}"#,
    ] {
        write(junk);
        assert_eq!(load_choice(dir.path()), PlannerChoice::None, "{junk}");
        assert_eq!(load_planner_setting(dir.path()), "none", "{junk}");
    }
}

#[test]
fn a_model_on_this_mac_needs_its_address_said() {
    assert_eq!(PlannerChoice::parse("local:qwen", None), None);
    let dir = tempfile::tempdir().unwrap();
    assert!(set_planner_setting(dir.path(), "local:qwen", None, None).is_err());
    assert!(!dir.path().join(SETTINGS_FILE).exists());
}

#[test]
fn the_planner_setting_is_read_in_its_plain_form() {
    let dir = tempfile::tempdir().unwrap();
    let write = |s: &str| std::fs::write(dir.path().join(SETTINGS_FILE), s).unwrap();
    for (body, want) in [
        (r#"{"planner":"claude:haiku"}"#, "claude:haiku"),
        (r#"{"planner":"claude"}"#, "claude:sonnet"),
        (r#"{"planner":" claude:opus "}"#, "claude:opus"),
        (r#"{"planner":"chatgpt"}"#, "chatgpt:default"),
        (r#"{"planner":"api:gpt-5.5"}"#, "api:gpt-5.5"),
        (r#"{"planner":"none"}"#, "none"),
        (
            r#"{"planner":"local:qwen","local_url":"http://127.0.0.1:9000/v1"}"#,
            "local:qwen",
        ),
        (
            r#"{"planner":"local","local_url":"http://localhost:9000/v1"}"#,
            "local:local",
        ),
    ] {
        write(body);
        assert_eq!(load_planner_setting(dir.path()), want, "{body}");
    }
}

#[test]
fn planner_effort_defaults_and_reads_only_valid_values() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_planner_effort(dir.path()), DEFAULT_PLANNER_EFFORT);
    assert_eq!(load_planner_effort(dir.path()), "low");
    let write = |s: &str| std::fs::write(dir.path().join(SETTINGS_FILE), s).unwrap();
    for (body, want) in [
        (r#"{"planner_effort":"low"}"#, "low"),
        (r#"{"planner_effort":"medium"}"#, "medium"),
        (r#"{"planner_effort":" high "}"#, "high"),
        (r#"{"planner_effort":"xhigh"}"#, "xhigh"),
        (r#"{"planner_effort":"max"}"#, "max"),
    ] {
        write(body);
        assert_eq!(load_planner_effort(dir.path()), want, "{body}");
    }
    for junk in [
        "not json",
        "[]",
        "{}",
        r#"{"planner_effort":7}"#,
        r#"{"planner_effort":""}"#,
        r#"{"planner_effort":"HIGH"}"#,
        r#"{"planner_effort":"extreme"}"#,
    ] {
        write(junk);
        assert_eq!(
            load_planner_effort(dir.path()),
            DEFAULT_PLANNER_EFFORT,
            "{junk}"
        );
    }
}

#[test]
fn setting_the_planner_effort_preserves_other_keys_and_refuses_invalid_values() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(SETTINGS_FILE);
    std::fs::write(&file, r#"{"planner":"claude:sonnet","sounds":false}"#).unwrap();
    assert_eq!(
        set_planner_setting(dir.path(), "claude:sonnet", None, Some(" xhigh ")).unwrap(),
        "claude:sonnet"
    );
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(on_disk["planner_effort"], "xhigh");
    assert_eq!(on_disk["sounds"], false);
    assert_eq!(load_planner_effort(dir.path()), "xhigh");

    // A model change without effort keeps the stored effort.
    set_planner_setting(dir.path(), "claude:haiku", None, None).unwrap();
    assert_eq!(load_planner_effort(dir.path()), "xhigh");

    let before = std::fs::read_to_string(&file).unwrap();
    for bad in ["", "fastest", "HIGH", "none"] {
        assert!(
            set_planner_setting(dir.path(), "claude:haiku", None, Some(bad)).is_err(),
            "{bad:?}"
        );
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
}

#[test]
fn setting_the_planner_preserves_the_other_settings_keys() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(SETTINGS_FILE);
    let original = serde_json::json!({
        "name_required": true,
        "sounds": false,
        "planner": "claude:sonnet",
        "planner_daily_cap": 5,
        "hedge_after_ms": 800,
        "speculative_start": false,
        "unknown_key": {"nested": [1, 2, 3]}
    });
    std::fs::write(&file, serde_json::to_string(&original).unwrap()).unwrap();
    assert_eq!(
        set_planner_setting(dir.path(), "claude:haiku", None, None).unwrap(),
        "claude:haiku"
    );
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let mut want = original;
    want["planner"] = serde_json::json!("claude:haiku");
    assert_eq!(on_disk, want);
    assert_eq!(load_planner_setting(dir.path()), "claude:haiku");

    assert_eq!(
        set_planner_setting(dir.path(), "  claude:opus  ", None, None).unwrap(),
        "claude:opus"
    );
    assert_eq!(load_planner_setting(dir.path()), "claude:opus");

    // A missing file is created; an empty file counts as no file.
    let fresh = tempfile::tempdir().unwrap();
    assert_eq!(
        set_planner_setting(fresh.path(), "claude:haiku", None, None).unwrap(),
        "claude:haiku"
    );
    let fresh_file = fresh.path().join(SETTINGS_FILE);
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fresh_file).unwrap()).unwrap();
    assert_eq!(on_disk["planner"], "claude:haiku");
    std::fs::write(&fresh_file, "").unwrap();
    assert_eq!(
        set_planner_setting(fresh.path(), "claude:opus", None, None).unwrap(),
        "claude:opus"
    );
}

#[test]
fn setting_a_local_planner_persists_its_url() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(SETTINGS_FILE);
    std::fs::write(&file, r#"{"sounds":false,"planner":"claude:sonnet"}"#).unwrap();
    assert_eq!(
        set_planner_setting(
            dir.path(),
            "local:qwen-vl",
            Some("http://127.0.0.1:9000/v1"),
            None
        )
        .unwrap(),
        "local:qwen-vl"
    );
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(on_disk["planner"], "local:qwen-vl");
    assert_eq!(on_disk["local_url"], "http://127.0.0.1:9000/v1");
    assert_eq!(on_disk["sounds"], false);
    assert_eq!(load_planner_setting(dir.path()), "local:qwen-vl");
}

#[test]
fn setting_the_planner_rejects_invalid_specs_and_urls_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(SETTINGS_FILE);
    let original = r#"{"planner":"claude:sonnet","sounds":false}"#;
    std::fs::write(&file, original).unwrap();
    for bad in [
        "",
        "   ",
        "gpt:4",
        "claude:",
        "claude:a b",
        "local:a;b",
        "api",
        "other:glm-5.3",
        "LOCAL:x",
    ] {
        assert!(
            set_planner_setting(dir.path(), bad, None, None).is_err(),
            "{bad:?}"
        );
    }
    for bad_url in [
        "file:///etc/passwd",
        "not a url",
        "ftp://127.0.0.1/v1",
        "http://192.0.2.2:9000/v1",
    ] {
        assert!(
            set_planner_setting(dir.path(), "local:qwen", Some(bad_url), None).is_err(),
            "{bad_url}"
        );
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    let missing = tempfile::tempdir().unwrap();
    assert!(set_planner_setting(missing.path(), "gpt:4", None, None).is_err());
    assert!(!missing.path().join(SETTINGS_FILE).exists());
}

#[test]
fn setting_the_planner_refuses_a_corrupt_settings_file_without_overwriting() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(SETTINGS_FILE);
    for junk in ["not json", "[]", "7", "null", r#""planner""#] {
        std::fs::write(&file, junk).unwrap();
        assert!(
            set_planner_setting(dir.path(), "claude:haiku", None, None).is_err(),
            "{junk}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), junk, "{junk}");
    }
}

// ---- a turn that is all thinking

#[test]
fn a_local_turn_leaves_room_for_the_answer_after_the_thinking() {
    let body = request_body("m", "low", "SYS", "hi", None);
    let thinking = body["thinking_token_budget"].as_u64().expect("a budget");
    let all = body["max_tokens"].as_u64().unwrap();
    assert!(all >= thinking + 500, "{thinking} of {all}");
}

#[test]
fn the_raw_answer_is_shown_only_in_the_dev_build_and_when_it_is_asked_for() {
    assert!(shows_raw(true, Some("1")));
    for (dev, env) in [
        (false, Some("1")),
        (true, None),
        (true, Some("")),
        (true, Some("0")),
        (true, Some("true")),
    ] {
        assert!(!shows_raw(dev, env), "{dev} {env:?}");
    }
}

#[test]
fn the_raw_answer_has_the_thinking_and_how_it_ended() {
    let mut raw = Raw::default();
    for line in [
        r#"data: {"choices":[{"delta":{"reasoning_content":"Let me "}}]}"#,
        r#"data: {"choices":[{"delta":{"reasoning":"think"}}]}"#,
        r#"data: {"choices":[{"delta":{"content":"click @2"}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"length"}]}"#,
        "data: [DONE]",
        ": keep-alive",
    ] {
        raw.line(line);
    }
    assert_eq!(raw.thinking, "Let me think");
    assert_eq!(raw.finish, "length");
}
