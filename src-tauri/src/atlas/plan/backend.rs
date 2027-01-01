//! What answers a planner's turn. One trait, several ways. `backend_tests.rs` is the spec.
//!
//! - `claude:<model>` (default `claude:sonnet`, default effort low): the `claude` program that the user installed and
//!   signed in to, as a warm process (`process.rs`); the picture of the screen is an image content block.
//! - `api:<model>` and `local:<model>`: a chat endpoint that speaks the OpenAI format, streaming, the picture an
//!   `image_url` data URI. Stateless: every turn sends the system prompt and one user message (the message is a full
//!   render, so no history is needed and only the newest picture is ever sent). `api:` is the service of
//!   `crate::provider` with the user's key; `local:` is a server on this Mac.
//! - `chatgpt:<model>`: the `codex` program that the user installed and signed in to (`codex.rs`), one process a turn.
//! - `none`: nobody. Only the small model works then (`hand`).
//!
//! What goes there: the request, the controls of the app in front with their values, a picture of the screen when
//! there is one, and what was done so far. Nothing else of Atlas sends anything.
//!
//! Selected by `<data_dir>/atlas-settings.json`: `{"planner": "claude:sonnet" | "chatgpt:<model>" | "api:<model>" |
//! "local:<model>" | "none", "local_url": "http://localhost:port/v1", "planner_effort": "low" | "medium" | "high" | "xhigh" | "max"}`.
//! Read when a task starts. Anything that does not parse is ignored and the default stays.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::process::{Killer, PlannerProcess, TurnOutcome, TurnReport};
use super::stream_json::{TurnResult, Usage};
use crate::atlas::logfile;
use crate::atlas::usage::SETTINGS_FILE;
use crate::provider::{self, is_model_name, Secret};
use crate::support::{dev_build, read_object, write_object};

pub const DEFAULT_CLAUDE_MODEL: &str = "sonnet";
pub const DEFAULT_PLANNER_EFFORT: &str = "low";
/// The effort levels the Claude CLI accepts, least first.
pub const PLANNER_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

pub fn is_planner_effort(s: &str) -> bool {
    PLANNER_EFFORTS.contains(&s)
}
/// After this many tokens a local turn stops thinking and answers. Without it one turn in thirteen thought until
/// its length was used up and wrote no command; nine turns in ten need fewer.
const LOCAL_THINKING_TOKENS: u32 = 600;
/// Longest local turn, thinking included: a plan is a handful of short lines.
const LOCAL_MAX_TOKENS: u32 = LOCAL_THINKING_TOKENS + 700;
/// `1` puts everything the local planner says into the log, the thinking too. Only in a
/// development build (`shows_raw`): it holds the user's words and what is on the screen.
const RAW_ENV: &str = "ATLAS_RAW";
/// How often a running local turn looks at the cancel flag.
const POLL: Duration = Duration::from_millis(20);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PlannerChoice {
    Claude {
        model: String,
    },
    /// Through the user's own `codex`.
    Chatgpt {
        model: String,
    },
    /// The service of `provider::load`; `base_url` is empty where none is set up.
    Api {
        model: String,
        base_url: String,
    },
    Local {
        model: String,
        base_url: String,
    },
    /// No planner: only the small model works. Also when the setting is lost or damaged: whoever gets to see the screen
    /// is somebody the user chose.
    #[default]
    None,
}

/// What a planner effort needs at least: the time to its first text, and to its whole answer. `None` at
/// `low`, where the models answer at once; above it they think first, and that silence is work, not a
/// hang.
pub fn thinking_timeouts(effort: &str) -> Option<(Duration, Duration)> {
    let (first, whole) = match effort {
        "medium" => (20, 90),
        "high" => (40, 120),
        "xhigh" | "max" => (90, 180),
        _ => return None,
    };
    Some((Duration::from_secs(first), Duration::from_secs(whole)))
}

/// The address of a planner on this Mac; `None` for anything that is not one. What is on the screen goes there, so
/// "local" is taken at its word: another computer is a service like any other (`api:`).
fn local_address(url: Option<&str>) -> Option<String> {
    let checked = provider::check_address(url?).ok()?;
    let parsed = url::Url::parse(&checked).ok()?;
    provider::on_this_mac(&parsed).then_some(checked)
}

impl PlannerChoice {
    #[cfg(test)]
    pub fn sonnet() -> PlannerChoice {
        PlannerChoice::Claude {
            model: DEFAULT_CLAUDE_MODEL.to_string(),
        }
    }

    /// `claude`, `chatgpt`, `local`, each also with `:<model>`, `api:<model>` or `none`; `None` for anything else.
    /// The address of an `api:` planner is the provider's (`load_choice`).
    pub fn parse(spec: &str, local_url: Option<&str>) -> Option<PlannerChoice> {
        let spec = spec.trim();
        let (kind, model) = spec
            .split_once(':')
            .map_or((spec, None), |(k, m)| (k, Some(m)));
        match (kind, model) {
            ("claude", None) => Some(PlannerChoice::Claude {
                model: DEFAULT_CLAUDE_MODEL.to_string(),
            }),
            ("claude", Some(m)) if is_model_name(m) => Some(PlannerChoice::Claude {
                model: m.to_string(),
            }),
            ("chatgpt", m) => {
                let model = m.unwrap_or(super::codex::DEFAULT_MODEL);
                is_model_name(model).then(|| PlannerChoice::Chatgpt {
                    model: model.to_string(),
                })
            }
            ("local", m) => {
                // No usual address is tried: any other program may be the one that answers there.
                let base_url = local_address(local_url)?;
                let model = m.unwrap_or("local");
                is_model_name(model).then(|| PlannerChoice::Local {
                    model: model.to_string(),
                    base_url,
                })
            }
            ("api", Some(m)) if is_model_name(m) => Some(PlannerChoice::Api {
                model: m.to_string(),
                base_url: String::new(),
            }),
            ("none", None) => Some(PlannerChoice::None),
            _ => None,
        }
    }

    /// Stable name, e.g. to tell whether a warm spare still matches the setting.
    pub fn id(&self) -> String {
        match self {
            PlannerChoice::Claude { model } => format!("claude:{model}"),
            PlannerChoice::Chatgpt { model } => format!("chatgpt:{model}"),
            PlannerChoice::Local { model, .. } => format!("local:{model}"),
            PlannerChoice::Api { model, .. } => format!("api:{model}"),
            PlannerChoice::None => "none".to_string(),
        }
    }
}

/// The planner the settings file asks for; `None` when the file or the key is missing or invalid.
pub fn chosen(dir: &Path) -> Option<PlannerChoice> {
    let text = std::fs::read_to_string(dir.join(SETTINGS_FILE)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let local_url = v.get("local_url").and_then(Value::as_str);
    let mut choice = PlannerChoice::parse(v.get("planner")?.as_str()?, local_url)?;
    if let PlannerChoice::Api { base_url, .. } = &mut choice {
        *base_url = provider::load(dir).base_url;
    }
    Some(choice)
}

pub fn load_choice(dir: &Path) -> PlannerChoice {
    chosen(dir).unwrap_or_default()
}

/// How long the primary planner may stay silent before a second warm one is asked the same thing.
/// `hedge_after_ms` of the settings file: an integer 0..=60000 is used (0 turns the hedge off);
/// a missing file or key or anything else is `DEFAULT_HEDGE_MS`.
pub fn load_hedge_after(dir: &Path) -> Duration {
    let ms = std::fs::read_to_string(dir.join(SETTINGS_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("hedge_after_ms")?.as_u64())
        .filter(|ms| *ms <= MAX_HEDGE_MS)
        .unwrap_or(DEFAULT_HEDGE_MS);
    Duration::from_millis(ms)
}

/// Whether a warm planner process is started on the text that the request will probably have.
/// `speculative_start` of the settings file: on unless it is JSON `false`.
pub fn load_speculative_start(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(SETTINGS_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("speculative_start")?.as_bool())
        .unwrap_or(true)
}

/// The planner setting for Settings > Atlas, canonicalized; the default when missing or invalid.
pub fn load_planner_setting(dir: &Path) -> String {
    load_choice(dir).id()
}

/// `local_url` of the settings file, when it is an address on this Mac.
pub fn load_local_url(dir: &Path) -> Option<String> {
    let all = read_object(&dir.join(SETTINGS_FILE)).ok()?;
    local_address(all.get("local_url").and_then(Value::as_str))
}

/// The planner effort for Settings > Atlas (`planner_effort` of the settings file); the default when
/// the file or the key is missing or invalid.
pub fn load_planner_effort(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(SETTINGS_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| {
            v.get("planner_effort")
                .and_then(Value::as_str)
                .map(str::trim)
                .map(str::to_string)
        })
        .filter(|e| is_planner_effort(e))
        .unwrap_or_else(|| DEFAULT_PLANNER_EFFORT.to_string())
}

/// Set the `planner` key (and `local_url` for a local choice, `planner_effort` when `effort` is
/// given) in `<dir>/atlas-settings.json`, preserving every other key. A refusal writes nothing.
pub fn set_planner_setting(
    dir: &Path,
    planner: &str,
    local_url: Option<&str>,
    effort: Option<&str>,
) -> Result<String, String> {
    let planner = planner.trim();
    let url = local_url.map(str::trim);
    if url.is_some() && local_address(url).is_none() {
        return Err(
            "The address of a local model has to be on this Mac, like http://localhost:1234/v1."
                .to_string(),
        );
    }
    let effort = effort.map(str::trim);
    if let Some(e) = effort {
        if !is_planner_effort(e) {
            return Err(format!(
                "unknown planner effort {e:?} (expected low, medium, high, xhigh or max)"
            ));
        }
    }
    if url.is_none() && planner.starts_with("local") {
        return Err("Enter the address of your model's server first.".to_string());
    }
    let choice =
        PlannerChoice::parse(planner, url).ok_or_else(|| format!("unknown planner {planner:?}"))?;
    if matches!(choice, PlannerChoice::Api { .. }) && provider::load(dir).base_url.is_empty() {
        return Err("Enter the address of the service first.".to_string());
    }
    let path = dir.join(SETTINGS_FILE);
    let mut obj = read_object(&path)?;
    let resolved = choice.id();
    obj.insert("planner".to_string(), Value::String(resolved.clone()));
    if let PlannerChoice::Local { base_url, .. } = &choice {
        obj.insert("local_url".to_string(), Value::String(base_url.clone()));
    }
    if let Some(e) = effort {
        obj.insert("planner_effort".to_string(), Value::String(e.to_string()));
    }
    write_object(&path, obj)?;
    Ok(resolved)
}

/// Above a healthy turn's first line (1.5-2.5 s with thinking off), so the hedge only catches a stuck
/// primary. At 2200 it fired on nearly every turn, doubling API calls and spending the warm spare.
pub const DEFAULT_HEDGE_MS: u64 = 4500;
const MAX_HEDGE_MS: u64 = 60_000;

/// What the port needs of a planner process, whichever backend it is.
pub trait Planner: Send {
    /// The `claude` process behind this backend, for the hedge; `None` for a backend without one.
    fn process_mut(&mut self) -> Option<&mut PlannerProcess> {
        None
    }
    /// The `claude` process itself, consumed (the hedge hands a spare to `read_turn_hedged`).
    fn into_process(self: Box<Self>) -> Option<PlannerProcess> {
        None
    }
    /// Names the planner in error texts ("claude exited").
    fn name(&self) -> &str;
    /// `PlannerChoice::id` of what this is.
    fn id(&self) -> &str;
    /// Kills it from any thread; `None` when there is no process (a cancel flag is enough).
    fn killer(&self) -> Option<Killer>;
    fn kill(&mut self);
    fn is_alive(&mut self) -> bool;
    fn init_after(&self) -> Option<Duration>;
    /// When the last turn's message went out, where the backend knows (the base of its own
    /// first-token time); `None` otherwise.
    fn wrote_at(&self) -> Option<Instant> {
        None
    }
    fn stderr_tail(&self) -> String;
    /// One turn: `msg` plus the screenshot (when there is one), the answer's text to `on_text`.
    fn run_turn(
        &mut self,
        msg: &str,
        jpeg: Option<&[u8]>,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> TurnOutcome;
}

/// The `claude` process with the model it was started with.
pub struct ClaudeBackend {
    pub process: PlannerProcess,
    id: String,
}

impl ClaudeBackend {
    /// `id` is the `PlannerChoice::id` of what this process answers, so warm spares and the task process are matched by the setting.
    pub fn new(process: PlannerProcess, id: &str) -> ClaudeBackend {
        ClaudeBackend {
            process,
            id: id.to_string(),
        }
    }
}

impl Planner for ClaudeBackend {
    fn process_mut(&mut self) -> Option<&mut PlannerProcess> {
        Some(&mut self.process)
    }
    fn into_process(self: Box<Self>) -> Option<PlannerProcess> {
        Some(self.process)
    }
    fn name(&self) -> &str {
        "claude"
    }
    fn id(&self) -> &str {
        &self.id
    }
    fn killer(&self) -> Option<Killer> {
        Some(self.process.killer())
    }
    fn kill(&mut self) {
        self.process.kill();
    }
    fn is_alive(&mut self) -> bool {
        self.process.is_alive()
    }
    fn init_after(&self) -> Option<Duration> {
        self.process.init_after()
    }
    fn wrote_at(&self) -> Option<Instant> {
        self.process.wrote_at()
    }
    fn stderr_tail(&self) -> String {
        self.process.stderr_tail()
    }
    fn run_turn(
        &mut self,
        msg: &str,
        jpeg: Option<&[u8]>,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> TurnOutcome {
        match jpeg {
            Some(j) => self.process.run_turn_image(msg, j, cancel, on_text),
            None => self.process.run_turn(msg, cancel, on_text),
        }
    }
}

// ---------------------------------------------------------------------------------------
// The chat endpoint: a service with a key, or a server on this Mac
// ---------------------------------------------------------------------------------------

/// The request body of a local turn.
pub fn request_body(
    model: &str,
    effort: &str,
    system: &str,
    msg: &str,
    jpeg: Option<&[u8]>,
) -> Value {
    use base64::Engine;
    let user = match jpeg {
        Some(j) => {
            let uri = format!(
                "data:image/jpeg;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(j)
            );
            json!([
                {"type": "image_url", "image_url": {"url": uri}},
                {"type": "text", "text": msg},
            ])
        }
        None => json!(msg),
    };
    json!({
        "model": model,
        "stream": true,
        "temperature": 0,
        "max_tokens": LOCAL_MAX_TOKENS,
        "thinking_token_budget": LOCAL_THINKING_TOKENS,
        "reasoning_effort": effort,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
    })
}

/// Longest answer of a service, thinking included, by effort. The answer itself is a handful of short lines.
fn api_max_tokens(effort: &str) -> u32 {
    match effort {
        "low" => 4_000,
        "medium" => 8_000,
        _ => 16_000,
    }
}

/// The request body of a turn at a service, without the fields in `refused`. Services differ in what they know: one
/// answers 400 to a field that another needs, so what was refused once is left out from then on (`refused_field`).
pub fn api_body(
    model: &str,
    effort: &str,
    system: &str,
    msg: &str,
    jpeg: Option<&[u8]>,
    refused: &HashSet<String>,
) -> Value {
    let mut body = request_body(model, effort, system, msg, jpeg);
    if let Some(o) = body.as_object_mut() {
        // For small local models only.
        for field in ["temperature", "thinking_token_budget", "max_tokens"] {
            o.remove(field);
        }
        // Above "high" the names differ from service to service.
        if matches!(effort, "xhigh" | "max") {
            o.insert("reasoning_effort".into(), json!("high"));
        }
        // The newer name; the older one where that is refused.
        let limit = ["max_completion_tokens", "max_tokens"]
            .into_iter()
            .find(|f| !refused.contains(*f));
        if let Some(f) = limit {
            o.insert(f.into(), json!(api_max_tokens(effort)));
        }
        if refused.contains("reasoning_effort") {
            o.remove("reasoning_effort");
        }
    }
    body
}

/// Which field of ours a 400 complains about.
fn refused_field(error: &str) -> Option<&'static str> {
    ["max_completion_tokens", "max_tokens", "reasoning_effort"]
        .into_iter()
        .find(|f| error.contains(f))
}

/// What services refused so far: `<url> <model> <field>`.
static REFUSED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn refused_by(at: &str) -> HashSet<String> {
    let all = REFUSED.lock().unwrap_or_else(PoisonError::into_inner);
    let fields = all.iter().flatten().filter_map(|r| r.strip_prefix(at));
    fields.map(|f| f.trim().to_string()).collect()
}

fn is_refused(at: &str, field: &str) -> bool {
    let mut all = REFUSED.lock().unwrap_or_else(PoisonError::into_inner);
    all.get_or_insert_default().insert(format!("{at} {field}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sse {
    /// A text delta of the answer.
    Text(String),
    /// The service gave up in the middle: what it said.
    Error(String),
    Done,
    /// Anything else (comments, keep-alives, role-only chunks, reasoning deltas).
    Skip,
}

/// One line of the event stream.
pub fn parse_sse_line(line: &str) -> Sse {
    let Some(data) = line.trim_end_matches('\r').strip_prefix("data:") else {
        return Sse::Skip;
    };
    let data = data.trim();
    if data == "[DONE]" {
        return Sse::Done;
    }
    let Ok(v) = serde_json::from_str::<Value>(data) else {
        return Sse::Skip;
    };
    if v.get("error").is_some_and(|e| !e.is_null()) {
        return Sse::Error(failure_code(0, data));
    }
    match v
        .pointer("/choices/0/delta/content")
        .and_then(Value::as_str)
    {
        Some(t) if !t.is_empty() => Sse::Text(t.to_string()),
        _ => Sse::Skip,
    }
}

/// Why a service refused, short enough for the log: the status and the error's own code. Never its message: that may
/// quote the request, and so the screen.
fn failure_code(status: u16, body: &str) -> String {
    let v = serde_json::from_str::<Value>(body).unwrap_or_default();
    let code = ["/error/code", "/error/type"]
        .into_iter()
        .filter_map(|at| v.pointer(at))
        .find_map(|c| match c {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .filter(|c| {
            c.len() <= 60
                && c.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        });
    format!("{status} {}", code.unwrap_or_default())
        .trim_end()
        .to_string()
}

/// What went wrong, as a code for the log. The text itself (an error message, what a program wrote to stderr) may quote
/// the request or name an account, so it is not written down; a development build shows it in the terminal.
pub fn failure_class(text: &str) -> &'static str {
    if dev_build() && !text.is_empty() {
        eprintln!("[atlas-planner] {text}");
    }
    let t = text.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
    let classes: [(&[&str], &str); 10] = [
        (&["thinking.type"], "thinking_refused"),
        (
            &["401", "403", "log in", "login", "sign in", "authenticat"],
            "not_signed_in",
        ),
        (
            &["insufficient_quota", "402", "billing", "credit"],
            "no_credit",
        ),
        (&["version not checked"], "unfit_version"),
        (
            &["429", "rate limit", "rate_limit", "usage limit"],
            "rate_limit",
        ),
        (&["overloaded", "529", "503"], "overloaded"),
        (&["404", "not_found", "not found"], "not_found"),
        (&["400", "invalid_request"], "bad_request"),
        (&["500", "502", "504"], "server_error"),
        (
            &["cannot reach", "connect", "network", "dns", "stream broke"],
            "no_connection",
        ),
    ];
    match classes.iter().find(|(words, _)| has(words)) {
        Some((_, class)) => class,
        None if t.trim().is_empty() => "silent",
        None => "other",
    }
}

/// What the user can do about a `failure_code`, when it is something that trying again does not help with.
pub fn say_failure(code: &str) -> Option<&'static str> {
    let has = |words: &[&str]| words.iter().any(|w| code.contains(w));
    if has(&["insufficient_quota", "billing"]) || code.starts_with("402") {
        return Some("The service says that your credit is used up.");
    }
    if has(&["version not checked"]) {
        return Some("Atlas does not use this version of Codex: it has not been checked yet. Choose another planner in the settings.");
    }
    match code.split(' ').next().unwrap_or_default() {
        "401" | "403" => Some("The service did not accept the API key. Check it in the settings."),
        "404" => {
            Some("The service does not know this model or address. Check both in the settings.")
        }
        "413" => Some("This was too much for the model to read at once."),
        "429" => Some("The service says it was asked too often. Wait a moment and try again."),
        "300" | "301" | "302" | "303" | "307" | "308" => Some(
            "The address points somewhere else. Enter the service's own address in the settings.",
        ),
        "400" | "415" | "422" => Some(
            "The model did not accept the request. It has to understand pictures; try another one.",
        ),
        _ => None,
    }
}

/// What a local turn says besides its answer: the thinking and why it ended.
#[derive(Debug, Default)]
pub(super) struct Raw {
    pub(super) thinking: String,
    pub(super) finish: String,
}

impl Raw {
    pub(super) fn line(&mut self, line: &str) {
        let data = line.trim().strip_prefix("data:").unwrap_or_default();
        let Ok(v) = serde_json::from_str::<Value>(data.trim()) else {
            return;
        };
        let text = |at: &str| v.pointer(at).and_then(Value::as_str);
        let thought = text("/choices/0/delta/reasoning_content");
        if let Some(t) = thought.or_else(|| text("/choices/0/delta/reasoning")) {
            self.thinking.push_str(t);
        }
        if let Some(f) = text("/choices/0/finish_reason") {
            self.finish = f.to_string();
        }
    }
}

/// Whether the raw answers go to the log: only in a development build, and only with `RAW_ENV`.
pub(super) fn shows_raw(dev_build: bool, env: Option<&str>) -> bool {
    dev_build && env == Some("1")
}

/// The most of an error's body that is read, and the longest line and answer that are taken.
const MAX_ERROR_BODY: usize = 64 * 1024;
const MAX_ANSWER: usize = 1024 * 1024;

/// Whom a `Chat` talks to.
enum With {
    /// A server on this Mac.
    Local,
    /// A service, with the user's key for it when there is one.
    Service(Option<Secret>),
}

pub struct Chat {
    url: String,
    model: String,
    effort: String,
    system: String,
    id: String,
    with: With,
    rt: tokio::runtime::Runtime,
    client: reqwest::Client,
    first_delta_timeout: Duration,
    turn_timeout: Duration,
}

impl Chat {
    /// The server on this Mac. It is talked to directly: a proxy would take the screen elsewhere.
    pub fn local(model: &str, base_url: &str, system: &str) -> Result<Chat, String> {
        let client = reqwest::Client::builder().no_proxy();
        Chat::new(
            format!("local:{model}"),
            model,
            base_url,
            system,
            With::Local,
            client,
        )
    }

    /// The service at `base_url` (`provider::check_address`), with the user's key for it.
    pub fn api(
        model: &str,
        base_url: &str,
        system: &str,
        key: Option<Secret>,
    ) -> Result<Chat, String> {
        let base_url = provider::check_address(base_url)?;
        let client = reqwest::Client::builder();
        let id = format!("api:{model}");
        Chat::new(id, model, &base_url, system, With::Service(key), client)
    }

    fn new(
        id: String,
        model: &str,
        base_url: &str,
        system: &str,
        with: With,
        client: reqwest::ClientBuilder,
    ) -> Result<Chat, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("could not start the planner client: {e}"))?;
        let client = client
            // Neither the key nor the screen follows anybody to another address.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(match with {
                With::Local => 3,
                With::Service(_) => 10,
            }))
            .build()
            .map_err(|e| format!("could not start the planner client: {e}"))?;
        Ok(Chat {
            url: format!("{}/chat/completions", base_url.trim_end_matches('/')),
            model: model.to_string(),
            effort: DEFAULT_PLANNER_EFFORT.to_string(),
            system: system.to_string(),
            id,
            with,
            rt,
            client,
            first_delta_timeout: Duration::from_secs(30),
            turn_timeout: Duration::from_secs(90),
        })
    }

    pub fn with_timeouts(mut self, first_delta: Duration, turn: Duration) -> Chat {
        self.first_delta_timeout = first_delta;
        self.turn_timeout = turn;
        self
    }

    pub fn with_effort(mut self, effort: &str) -> Chat {
        self.effort = effort.to_string();
        self
    }

    fn body(&self, msg: &str, jpeg: Option<&[u8]>) -> String {
        let body = match &self.with {
            With::Local => request_body(&self.model, &self.effort, &self.system, msg, jpeg),
            With::Service(_) => api_body(
                &self.model,
                &self.effort,
                &self.system,
                msg,
                jpeg,
                &refused_by(&self.at()),
            ),
        };
        body.to_string()
    }

    fn at(&self) -> String {
        format!("{} {}", self.url, self.model)
    }

    fn post(&self, body: String) -> reqwest::RequestBuilder {
        let request = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .body(body);
        match &self.with {
            // `bearer_auth` marks the header as sensitive: it is left out of anything printed.
            With::Service(Some(key)) => request.bearer_auth(key.expose()),
            _ => request,
        }
    }

    fn failed(text: String, began: Instant, error: String) -> TurnOutcome {
        TurnOutcome::Done(TurnReport {
            result: TurnResult {
                ok: false,
                text,
                usage: Usage::default(),
                error: Some(error),
                usage_limit: false,
            },
            first_delta: None,
            total: began.elapsed(),
        })
    }

    /// The service's answer as it begins, or how the turn ended without one.
    async fn ask(
        &self,
        msg: &str,
        jpeg: Option<&[u8]>,
        cancel: &AtomicBool,
        began: Instant,
    ) -> Result<reqwest::Response, TurnOutcome> {
        // One more than there are fields to leave out.
        for _ in 0..4 {
            let mut send = Box::pin(self.post(self.body(msg, jpeg)).send());
            let resp = loop {
                // Polled in short slices so a cancel never waits for a slow server.
                if cancel.load(Ordering::SeqCst) {
                    return Err(TurnOutcome::Cancelled);
                }
                if began.elapsed() > self.first_delta_timeout {
                    return Err(TurnOutcome::TimedOut { first_delta: false });
                }
                if let Ok(r) = tokio::time::timeout(POLL, &mut send).await {
                    break r;
                }
            };
            let resp = resp.map_err(|e| TurnOutcome::Eof {
                // Without the address: a log is no place for it.
                stderr: format!("cannot reach the planner: {}", e.without_url()),
            })?;
            let status = resp.status();
            if status.is_success() {
                return Ok(resp);
            }
            let text = error_body(resp, cancel, began + self.first_delta_timeout).await;
            let field = (status.as_u16() == 400 && matches!(self.with, With::Service(_)))
                .then(|| refused_field(&text))
                .flatten();
            if field.is_some_and(|f| is_refused(&self.at(), f)) {
                continue;
            }
            let code = failure_code(status.as_u16(), &text);
            return Err(Chat::failed(String::new(), began, code));
        }
        Err(Chat::failed(String::new(), began, "400".to_string()))
    }
}

/// The beginning of an error's body, as far as it came by `end`.
async fn error_body(mut resp: reqwest::Response, cancel: &AtomicBool, end: Instant) -> String {
    let mut text: Vec<u8> = Vec::new();
    while text.len() < MAX_ERROR_BODY && !cancel.load(Ordering::SeqCst) && Instant::now() < end {
        match tokio::time::timeout(Duration::from_secs(2), resp.chunk()).await {
            Ok(Ok(Some(c))) => text.extend_from_slice(&c),
            _ => break,
        }
    }
    String::from_utf8_lossy(&text).into_owned()
}

impl Planner for Chat {
    fn name(&self) -> &str {
        match self.with {
            With::Local => "the local planner",
            With::Service(_) => "the planner's service",
        }
    }
    fn id(&self) -> &str {
        &self.id
    }
    fn killer(&self) -> Option<Killer> {
        None
    }
    fn kill(&mut self) {}
    fn is_alive(&mut self) -> bool {
        true
    }
    fn init_after(&self) -> Option<Duration> {
        None
    }
    fn stderr_tail(&self) -> String {
        String::new()
    }

    fn run_turn(
        &mut self,
        msg: &str,
        jpeg: Option<&[u8]>,
        cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> TurnOutcome {
        use futures_util::StreamExt;

        let began = Instant::now();
        let chat = &*self;
        let (first_timeout, turn_timeout) = (self.first_delta_timeout, self.turn_timeout);
        self.rt.block_on(async move {
            let resp = match chat.ask(msg, jpeg, cancel, began).await {
                Ok(r) => r,
                Err(outcome) => return outcome,
            };
            let mut stream = resp.bytes_stream();
            let mut pending: Vec<u8> = Vec::new();
            let mut answer = String::new();
            let mut raw = Raw::default();
            let mut first_delta: Option<Duration> = None;
            let mut done = false;
            while !done {
                if cancel.load(Ordering::SeqCst) {
                    return TurnOutcome::Cancelled;
                }
                let elapsed = began.elapsed();
                if first_delta.is_none() && elapsed > first_timeout {
                    return TurnOutcome::TimedOut { first_delta: false };
                }
                if elapsed > turn_timeout {
                    return TurnOutcome::TimedOut {
                        first_delta: first_delta.is_some(),
                    };
                }
                let chunk = match tokio::time::timeout(POLL, stream.next()).await {
                    Err(_) => continue,
                    Ok(None) => break,
                    Ok(Some(Ok(c))) => c,
                    Ok(Some(Err(e))) => {
                        return TurnOutcome::Eof {
                            stderr: format!("the stream broke: {}", e.without_url()),
                        }
                    }
                };
                pending.extend_from_slice(&chunk);
                if pending.len() > MAX_ANSWER || answer.len() > MAX_ANSWER {
                    return Chat::failed(answer, began, "the answer has no end".to_string());
                }
                while let Some(nl) = pending.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = pending.drain(..=nl).collect();
                    let line = String::from_utf8_lossy(&line);
                    raw.line(&line);
                    match parse_sse_line(&line) {
                        Sse::Text(t) => {
                            first_delta.get_or_insert(began.elapsed());
                            answer.push_str(&t);
                            on_text(&t);
                        }
                        Sse::Error(code) => return Chat::failed(answer, began, code),
                        Sse::Done => {
                            done = true;
                            break;
                        }
                        Sse::Skip => {}
                    }
                }
            }
            if raw.finish == "length" {
                logfile::line(&format!(
                    "[atlas-planner] the answer was cut off at its length, empty={}",
                    answer.trim().is_empty()
                ));
            }
            if shows_raw(dev_build(), std::env::var(RAW_ENV).ok().as_deref()) {
                logfile::line(&format!("[atlas-raw] {raw:?} answer: {answer:?}"));
            }
            TurnOutcome::Done(TurnReport {
                result: TurnResult {
                    ok: true,
                    text: answer,
                    usage: Usage::default(),
                    error: None,
                    usage_limit: false,
                },
                first_delta,
                total: began.elapsed(),
            })
        })
    }
}
