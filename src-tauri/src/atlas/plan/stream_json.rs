//! Decoder for `claude -p --output-format stream-json`, and the encoder for a turn's input line.

use serde_json::Value;

/// A longer line is dropped.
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
    pub text: String,
    pub usage: Usage,
    pub error: Option<String>,
    pub usage_limit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Init,
    TextDelta(String),
    Assistant(String),
    /// No more text comes, though the `result` event is still to follow.
    MessageEnd,
    /// At work without text yet, e.g. thinking.
    Alive,
    Result(TurnResult),
}

pub fn user_message(text: &str) -> String {
    let mut line =
        serde_json::json!({"type": "user", "message": {"role": "user", "content": text}})
            .to_string();
    line.push('\n');
    line
}

/// The image block goes before the text.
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

/// A plain "rate limit" (429) is not this: it passes in moments.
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
    /// Dropping bytes until the LF.
    overflow: bool,
    malformed: usize,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder::default()
    }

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

    /// Decodes the unterminated last line. Idempotent.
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
