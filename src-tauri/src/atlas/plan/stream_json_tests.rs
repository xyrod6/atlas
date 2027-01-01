// The decoder for claude's `--output-format stream-json` lines. Contract at the top of `stream_json.rs`.

use proptest::prelude::*;

use crate::atlas::plan::stream_json::*;

fn decode(text: &str) -> Vec<Event> {
    let mut d = Decoder::new();
    let mut out = d.feed(text.as_bytes());
    out.extend(d.finish());
    out
}

const INIT: &str = r#"{"type":"system","subtype":"init","session_id":"abc","model":"claude-haiku-4-5","tools":[]}"#;
const DELTA_A: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"click "}},"session_id":"abc"}"#;
const DELTA_B: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"@3\n"}},"session_id":"abc"}"#;
const THINKING: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}}"#;
const START: &str = r#"{"type":"stream_event","event":{"type":"message_start","message":{"usage":{"input_tokens":3}}}}"#;
const ASSISTANT: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"click @3\n"},{"type":"tool_use","id":"t","name":"x","input":{}},{"type":"text","text":"done"}]}}"#;
const RESULT_OK: &str = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":812,"result":"click @3\ndone","usage":{"input_tokens":2100,"output_tokens":14,"cache_read_input_tokens":1900,"cache_creation_input_tokens":120}}"#;
const RESULT_ERR: &str = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"boom","usage":{"input_tokens":1,"output_tokens":0}}"#;
const RESULT_LIMIT: &str = r#"{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|1765800000"}"#;
const RESULT_LIMIT2: &str = r#"{"type":"result","subtype":"success","is_error":true,"result":"You've hit your limit · resets 7pm"}"#;

#[test]
fn init_is_recognized() {
    assert_eq!(decode(&format!("{INIT}\n")), vec![Event::Init]);
}

#[test]
fn text_deltas_carry_their_text_and_thinking_is_only_a_sign_of_life() {
    // Thinking and the start of a message are signs of life: without them a model that thinks for
    // longer than the first-text timeout looks hung. They carry no text.
    let evs = decode(&format!("{DELTA_A}\n{THINKING}\n{START}\n{DELTA_B}\n"));
    assert_eq!(
        evs,
        vec![
            Event::TextDelta("click ".to_string()),
            Event::Alive,
            Event::Alive,
            Event::TextDelta("@3\n".to_string())
        ]
    );
}

#[test]
fn an_assistant_message_gives_its_text_blocks_only() {
    assert_eq!(
        decode(&format!("{ASSISTANT}\n")),
        vec![Event::Assistant("click @3\ndone".to_string())]
    );
}

#[test]
fn a_successful_result_has_usage() {
    let evs = decode(&format!("{RESULT_OK}\n"));
    assert_eq!(
        evs,
        vec![Event::Result(TurnResult {
            ok: true,
            text: "click @3\ndone".to_string(),
            usage: Usage {
                input_tokens: 2100,
                output_tokens: 14,
                cache_read_tokens: 1900,
                cache_creation_tokens: 120
            },
            error: None,
            usage_limit: false,
        })]
    );
}

#[test]
fn an_error_result_is_not_ok_and_says_why() {
    let Event::Result(r) = decode(&format!("{RESULT_ERR}\n")).remove(0) else {
        panic!()
    };
    assert!(!r.ok);
    assert_eq!(r.error.as_deref(), Some("boom"));
    assert!(!r.usage_limit);
    assert_eq!(r.usage.input_tokens, 1);
}

#[test]
fn usage_limit_text_is_recognized() {
    for line in [RESULT_LIMIT, RESULT_LIMIT2] {
        let Event::Result(r) = decode(&format!("{line}\n")).remove(0) else {
            panic!()
        };
        assert!(!r.ok);
        assert!(r.usage_limit, "{line}");
        assert!(r.error.is_some());
    }
}

#[test]
fn a_result_without_usage_has_zeroes() {
    let Event::Result(r) = decode(
        "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"x\"}\n",
    )
    .remove(0) else {
        panic!()
    };
    assert!(r.ok);
    assert_eq!(r.usage, Usage::default());
}

#[test]
fn unknown_types_and_shapes_are_ignored() {
    let text = "{\"type\":\"rate_limit_event\",\"x\":1}\n{\"type\":\"user\",\"message\":{}}\n[1,2]\n42\n\"s\"\nnull\n{}\n{\"type\":7}\n{\"type\":\"stream_event\"}\n{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\"}}}\n";
    assert!(decode(text).is_empty());
}

#[test]
fn malformed_lines_are_counted_and_skipped() {
    let mut d = Decoder::new();
    let evs = d.feed(format!("not json\n{{\"type\":\n{INIT}\n\u{0}\n").as_bytes());
    assert_eq!(evs, vec![Event::Init]);
    assert_eq!(d.malformed(), 3);
}

#[test]
fn a_partial_line_waits_for_its_lf() {
    let mut d = Decoder::new();
    let whole = format!("{DELTA_A}\n");
    let (a, b) = whole.as_bytes().split_at(40);
    assert!(d.feed(a).is_empty());
    assert_eq!(d.feed(b).len(), 1);
}

#[test]
fn finish_decodes_an_unterminated_last_line() {
    let mut d = Decoder::new();
    assert!(d.feed(RESULT_OK.as_bytes()).is_empty());
    assert_eq!(d.finish().len(), 1);
    assert!(d.finish().is_empty());
}

#[test]
fn an_oversized_line_is_dropped_and_parsing_resyncs() {
    let mut d = Decoder::new();
    let big = format!(
        "{{\"type\":\"assistant\",\"pad\":\"{}\"}}\n",
        "x".repeat(MAX_LINE_BYTES + 10)
    );
    let evs = d.feed(format!("{big}{INIT}\n").as_bytes());
    assert_eq!(evs, vec![Event::Init]);
    assert_eq!(d.malformed(), 1);
}

#[test]
fn crlf_is_fine() {
    assert_eq!(decode(&format!("{INIT}\r\n")), vec![Event::Init]);
}

proptest! {
    #[test]
    fn chunking_never_changes_the_events(cuts in proptest::collection::vec(0usize..2000, 0..10)) {
        let text = format!("{INIT}\n{DELTA_A}\n{THINKING}\ngarbage\n{DELTA_B}\n{ASSISTANT}\n{RESULT_OK}\n");
        let bytes = text.as_bytes();
        let whole = decode(&text);
        let mut at: Vec<usize> = cuts.iter().map(|c| c % (bytes.len() + 1)).collect();
        at.sort_unstable();
        let mut d = Decoder::new();
        let mut got = Vec::new();
        let mut from = 0;
        for cut in at {
            got.extend(d.feed(&bytes[from..cut]));
            from = cut;
        }
        got.extend(d.feed(&bytes[from..]));
        got.extend(d.finish());
        prop_assert_eq!(got, whole);
    }

    #[test]
    fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..3000)) {
        let mut d = Decoder::new();
        let _ = d.feed(&bytes);
        let _ = d.finish();
    }

    // A text delta of any content comes back as it was written.
    #[test]
    fn delta_text_round_trips(s in "\\PC{0,100}") {
        let line = serde_json::json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":s}}});
        let evs = decode(&format!("{line}\n"));
        prop_assert_eq!(evs, vec![Event::TextDelta(s)]);
    }
}

#[test]
fn user_message_is_one_stream_json_line() {
    let line = user_message("click the \"Reply\" button\nnow");
    assert!(line.ends_with('\n'));
    assert_eq!(line.matches('\n').count(), 1, "exactly one line");
    let v: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
    assert_eq!(v["type"], "user");
    assert_eq!(v["message"]["role"], "user");
    assert_eq!(v["message"]["content"], "click the \"Reply\" button\nnow");
}

#[test]
fn a_user_message_with_an_image_is_one_line_of_blocks_image_first() {
    // The shape `claude -p --input-format stream-json` accepts.
    let line = user_message_with_image("what is this", &[0xFF, 0xD8, 0xFF, 0xD9]);
    assert!(line.ends_with('\n') && line.matches('\n').count() == 1);
    let v: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
    assert_eq!(v["type"], "user");
    assert_eq!(v["message"]["role"], "user");
    assert_eq!(
        v["message"]["content"],
        serde_json::json!([
            {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "/9j/2Q=="}},
            {"type": "text", "text": "what is this"},
        ])
    );
}

#[test]
fn a_rate_limit_that_was_reached_is_not_the_plans_usage_limit() {
    // The usage limit stops the planner for half an hour; a 429 passes in moments.
    let limited = |text: &str| {
        let line = serde_json::json!({"type": "result", "subtype": "success", "is_error": true, "result": text});
        match decode(&format!("{line}\n")).into_iter().next() {
            Some(Event::Result(r)) => r.usage_limit,
            other => panic!("{other:?}"),
        }
    };
    assert!(!limited("API Error: Rate limit reached"));
    assert!(!limited("API Error: 429 rate limit exceeded"));
    assert!(limited("Claude AI usage limit reached|1765800000"));
    assert!(limited("You've hit your limit"));
    assert!(limited("5-hour limit reached"));
}
