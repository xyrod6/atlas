//! Decoder for `claude -p --output-format stream-json --include-partial-messages`, and the
//! encoder for the one input line a turn needs. Pure. `stream_json_tests.rs` is the spec.
//!
//! One JSON object per line. What the planner cares about:
//! - `{"type":"system","subtype":"init",..}` -> `Event::Init`;
//! - `{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta",
//!   "text":..}}}` -> `Event::TextDelta` (thinking deltas and every other stream event are ignored);
//! - `{"type":"assistant","message":{"content":[{"type":"text","text":..},..]}}` -> `Event::Assistant`
//!   with the text blocks concatenated (the fallback when no partial messages were streamed);
//! - `message_start`, `content_block_start` and deltas that are not text (thinking) -> `Event::Alive`;
//! - `content_block_stop`, `message_delta` and `message_stop` stream events -> `Event::MessageEnd`;
//! - `{"type":"result",..}` -> `Event::Result` with `ok` (`!is_error`), the final text, `usage` and, for
//!   a failed turn, `error` (the result text, or the subtype) and `usage_limit` (the text says the
//!   plan's usage limit was hit).
//!
//! Anything else (an unknown `type`, JSON that is not an object, a known type missing its fields) is
//! ignored without a trace. A line that is not JSON at all, or longer than `MAX_LINE_BYTES`, is
//! dropped and counted (`malformed`). A line is decoded when its LF arrives, so chunking (also inside
//! a multibyte character) never changes the events; `finish` decodes the unterminated tail.

use serde_json::Value;

/// A line longer than this is dropped; the planner's output lines are far shorter.
pub const MAX_LINE_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnResult {
    pub ok: bool,
    /// The final answer text (empty when there is none).
    pub text: String,
    pub usage: Usage,
    /// Why a failed turn failed; `None` when `ok`.
    pub error: Option<String>,
    /// The failure is the subscription's usage limit.
    pub usage_limit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Init,
    TextDelta(String),
    Assistant(String),
    /// The model's message is complete (`content_block_stop`, `message_delta` or `message_stop`): no more
    /// text comes, though the `result` event is still to follow.
    MessageEnd,
    /// The model is at work without text yet: its message started, or it is thinking.
    Alive,
    Result(TurnResult),
}

/// The one stdin line that starts a turn: a stream-json user message.
pub fn user_message(text: &str) -> String {
    let mut line =
        serde_json::json!({"type": "user", "message": {"role": "user", "content": text}})
            .to_string();
    line.push('\n');
    line
}

/// `user_message` with a screenshot: the content is a list of blocks, the image first (base64 JPEG, the
/// shape `claude -p --input-format stream-json` accepts), then the text.
pub fn user_message_with_image(text: &str, jpeg: &[u8]) -> String {
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
    let content = serde_json::json!([
        {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": data}},
        {"type": "text", "text": text},
    ]);
    let mut line =
        serde_json::json!({"type": "user", "message": {"role": "user", "content": content}})
            .to_string();
    line.push('\n');
    line
}

fn u64_at(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// The plan's usage window is used up. A plain "rate limit" (429) is not that: it passes in moments.
fn is_usage_limit(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("usage limit")
        || t.contains("hit your limit")
        || (t.contains("limit reached") && !t.contains("rate limit"))
}

fn decode_value(v: &Value) -> Option<Event> {
    match v.get("type")?.as_str()? {
        "system" => (v.get("subtype")?.as_str()? == "init").then_some(Event::Init),
        "stream_event" => {
            let ev = v.get("event")?;
            let kind = ev.get("type")?.as_str()?;
            if matches!(
                kind,
                "content_block_stop" | "message_delta" | "message_stop"
            ) {
                return Some(Event::MessageEnd);
            }
            if matches!(kind, "message_start" | "content_block_start") {
                return Some(Event::Alive);
            }
            if kind != "content_block_delta" {
                return None;
            }
            let delta = ev.get("delta")?;
            if delta.get("type")?.as_str()? != "text_delta" {
                return Some(Event::Alive);
            }
            Some(Event::TextDelta(delta.get("text")?.as_str()?.to_string()))
        }
        "assistant" => {
            let blocks = v.get("message")?.get("content")?.as_array()?;
            let text: String = blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect();
            Some(Event::Assistant(text))
        }
        "result" => {
            let ok = v.get("is_error").and_then(Value::as_bool) == Some(false)
                || (v.get("is_error").is_none()
                    && v.get("subtype").and_then(Value::as_str) == Some("success"));
            let text = v
                .get("result")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let usage = v.get("usage").map_or_else(Usage::default, |u| Usage {
                input_tokens: u64_at(u, "input_tokens"),
                output_tokens: u64_at(u, "output_tokens"),
                cache_read_tokens: u64_at(u, "cache_read_input_tokens"),
                cache_creation_tokens: u64_at(u, "cache_creation_input_tokens"),
            });
            let error = (!ok).then(|| {
                if text.is_empty() {
                    v.get("subtype")
                        .and_then(Value::as_str)
                        .unwrap_or("error")
                        .to_string()
                } else {
                    text.clone()
                }
            });
            let usage_limit = error.as_deref().is_some_and(is_usage_limit);
            Some(Event::Result(TurnResult {
                ok,
                text,
                usage,
                error,
                usage_limit,
            }))
        }
        _ => None,
    }
}

#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
    /// The current line is over the limit: its bytes are dropped until the LF.
    overflow: bool,
    malformed: usize,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder::default()
    }

    /// Lines dropped because they were not JSON or were too long.
    pub fn malformed(&self) -> usize {
        self.malformed
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut out = Vec::new();
        for &b in bytes {
            if b == b'\n' {
                self.line(&mut out);
            } else if !self.overflow {
                if self.buf.len() >= MAX_LINE_BYTES {
                    self.overflow = true;
                    self.buf.clear();
                } else {
                    self.buf.push(b);
                }
            }
        }
        out
    }

    /// The stream is over: decode the unterminated last line. Idempotent.
    pub fn finish(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        if !self.buf.is_empty() || self.overflow {
            self.line(&mut out);
        }
        out
    }

    fn line(&mut self, out: &mut Vec<Event>) {
        let overflow = std::mem::take(&mut self.overflow);
        let mut bytes = std::mem::take(&mut self.buf);
        if overflow {
            self.malformed += 1;
            return;
        }
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(v) => out.extend(decode_value(&v)),
            Err(_) => self.malformed += 1,
        }
    }
}
