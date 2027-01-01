//! A planner's turn through the `codex` program that the user installed and signed in to with their ChatGPT plan
//! (`chatgpt:<model>`). `codex_tests.rs` is the spec; it runs a stand-in script, never the real one.
//!
//! One process for each turn, `codex exec`. It gives its answer in one piece and takes about half a second to start, so a
//! turn is slower than with `claude`. The mode that would stay warm and stream (`codex app-server`) always loads the
//! user's own configuration, with its MCP servers and hooks, and these have no business in a program that reads the
//! screen.
//!
//! What it may do: answer. Its own tools, plugins, hooks, apps, web search and subagents are switched off, the user's
//! configuration and rules are not loaded, it asks for no approval, and what is left (an editor for files) runs into its
//! read-only sandbox. It works in an empty folder of its own, keeps no session, and is killed with Atlas.
//!
//! The sign-in stays codex's own business: Atlas does not read it, and gives it no key either.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::backend::Planner;
use super::process::{adopt, spawn_watchdog, Killer, RunDir, TurnOutcome, TurnReport, MESSAGE_END};
use super::stream_json::{TurnResult, Usage};
use crate::programs;
use crate::support::write_private_file;

const POLL: Duration = Duration::from_millis(20);
/// The model that codex itself takes.
pub const DEFAULT_MODEL: &str = "default";

/// Everything that can do more than answer. A version of codex that does not know a name refuses to start, so only those
/// it lists are switched off (`known_features`).
const OFF: [&str; 25] = [
    "shell_tool",
    "unified_exec",
    "shell_snapshot",
    "view_image",
    "image_generation",
    "apps",
    "plugins",
    "remote_plugin",
    "hooks",
    "memories",
    "goals",
    "multi_agent",
    "multi_agent_v2",
    "code_mode",
    "code_mode_host",
    "computer_use",
    "browser_use",
    "browser_use_external",
    "in_app_browser",
    "tool_suggest",
    "tool_search",
    "sleep_tool",
    "skill_mcp_dependency_install",
    "workspace_dependencies",
    "statsig_gates",
];
/// Without this name in its list the program is too old, or too new, to be locked up as above.
const NEEDED: &str = "shell_tool";
/// The newest version whose tools are all known to be off or harmless with the arguments below. A newer one may have a
/// new tool that is on by itself, so it is not used until somebody has looked at it.
pub const CHECKED: &str = "0.180.0";
pub const NOT_CHECKED: &str = "codex version not checked";

/// "0.180.0" as numbers. An early version ("0.181.0-alpha.1") counts as the finished one.
fn numbers(version: &str) -> Option<(u32, u32, u32)> {
    let mut parts = version.split(['.', '-']).map(|p| p.parse().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// Whether a codex of this version may be started.
pub fn is_checked(version: &str) -> bool {
    numbers(version).is_some_and(|v| numbers(CHECKED).is_some_and(|newest| v <= newest))
}

/// The arguments after the program. Nothing of the user or the screen is among them: other users of this Mac can see
/// the arguments of a process.
fn argv(
    model: &str,
    effort: &str,
    dir: &Path,
    picture: bool,
    known: &HashSet<String>,
) -> Vec<String> {
    let mut args: Vec<String> = [
        "exec",
        "--json",
        "--color",
        "never",
        "--ephemeral",
        "--ignore-user-config",
        "--ignore-rules",
        "--skip-git-repo-check",
        "--sandbox",
        "read-only",
    ]
    .map(String::from)
    .to_vec();
    for f in OFF.iter().filter(|f| known.contains(**f)) {
        args.extend(["--disable".into(), (*f).to_string()]);
    }
    let effort = if effort == "max" { "xhigh" } else { effort };
    let instructions = dir.join("instructions.md").display().to_string();
    for (key, value) in [
        ("approval_policy", Value::from("never")),
        ("web_search", Value::from("disabled")),
        ("model_reasoning_effort", Value::from(effort)),
        ("model_instructions_file", Value::from(instructions)),
        ("project_doc_max_bytes", Value::from(0)),
        ("skills.include_instructions", Value::from(false)),
        ("include_environment_context", Value::from(false)),
        ("analytics.enabled", Value::from(false)),
        ("check_for_update_on_startup", Value::from(false)),
    ] {
        // JSON strings, numbers and booleans are TOML too.
        args.extend(["-c".into(), format!("{key}={value}")]);
    }
    if model != DEFAULT_MODEL {
        args.extend(["-m".into(), model.to_string()]);
    }
    args.extend(["-C".into(), dir.display().to_string()]);
    if picture {
        args.extend(["-i".into(), dir.join("screen.jpg").display().to_string()]);
    }
    // The message comes on stdin.
    args.push("-".into());
    args
}

/// The features that the program at `exe` has; asked once.
fn known_features(exe: &Path) -> Result<HashSet<String>, String> {
    static ASKED: Mutex<Option<(PathBuf, HashSet<String>)>> = Mutex::new(None);
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((of, known)) = &*asked {
        if of == exe {
            return Ok(known.clone());
        }
    }
    let version = programs::run(exe, &["--version"], true)
        .filter(|(code, _)| *code == 0)
        .and_then(|(_, text)| programs::version_in(&text));
    if !version.is_some_and(|v| is_checked(&v)) {
        return Err(NOT_CHECKED.to_string());
    }
    let known: HashSet<String> = programs::run(exe, &["features", "list"], true)
        .filter(|(code, _)| *code == 0)
        .map(|(_, text)| {
            let names = text.lines().filter_map(|l| l.split_whitespace().next());
            names.map(str::to_string).collect()
        })
        .unwrap_or_default();
    if !known.contains(NEEDED) {
        return Err(NOT_CHECKED.to_string());
    }
    *asked = Some((exe.to_path_buf(), known.clone()));
    Ok(known)
}

/// What one line of `--json` means for the turn.
#[derive(Debug, PartialEq)]
enum Said {
    Text(String),
    Done(Usage),
    Failed(String),
    /// Trouble that it may still get over.
    Trouble(String),
    Nothing,
}

fn said(line: &str) -> Said {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Said::Nothing;
    };
    let text = |at: &str| {
        let t = v.pointer(at).and_then(Value::as_str);
        t.unwrap_or_default().to_string()
    };
    match v.get("type").and_then(Value::as_str) {
        Some("item.completed") if text("/item/type") == "agent_message" => {
            Said::Text(text("/item/text"))
        }
        Some("turn.completed") => {
            let n = |at: &str| v.pointer(at).and_then(Value::as_u64).unwrap_or(0);
            Said::Done(Usage {
                input_tokens: n("/usage/input_tokens"),
                output_tokens: n("/usage/output_tokens"),
                ..Usage::default()
            })
        }
        Some("turn.failed") => Said::Failed(text("/error/message")),
        Some("error") => Said::Trouble(text("/message")),
        _ => Said::Nothing,
    }
}

pub struct Codex {
    /// `None`: the user's own, looked for at every turn.
    pub(super) program: Option<PathBuf>,
    model: String,
    effort: String,
    system: String,
    id: String,
    run_base: PathBuf,
    first_text: Duration,
    whole: Duration,
}

impl Codex {
    pub fn new(model: &str, effort: &str, system: &str, run_base: &Path) -> Codex {
        Codex {
            program: None,
            model: model.to_string(),
            effort: effort.to_string(),
            system: system.to_string(),
            id: format!("chatgpt:{model}"),
            run_base: run_base.to_path_buf(),
            first_text: Duration::from_secs(45),
            whole: Duration::from_secs(90),
        }
    }

    pub fn with_timeouts(mut self, first_text: Duration, whole: Duration) -> Codex {
        (self.first_text, self.whole) = (first_text, whole);
        self
    }

    fn start(&self, msg: &str, jpeg: Option<&[u8]>) -> Result<Turn, String> {
        let exe = self.program.clone().or_else(|| programs::find("codex"));
        let exe = exe.ok_or("codex not found")?;
        let known = known_features(&exe)?;
        let dir = RunDir::create(&self.run_base)?;
        let file = |name: &str, bytes: &[u8]| {
            write_private_file(&dir.path().join(name), bytes)
                .map_err(|e| format!("could not prepare the planner's folder: {}", e.kind()))
        };
        file("instructions.md", self.system.as_bytes())?;
        if let Some(j) = jpeg {
            // codex takes pictures as files only. This one is deleted with the folder, right after the turn.
            file("screen.jpg", j)?;
        }
        let mut cmd = programs::command(&exe);
        cmd.args(argv(
            &self.model,
            &self.effort,
            dir.path(),
            jpeg.is_some(),
            &known,
        ))
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
        let mut child = programs::disclaimed(cmd)
            .and_then(|mut c| c.spawn())
            .map_err(|_| "codex did not start")?;
        let killer = adopt(&child);
        let dog = spawn_watchdog(std::process::id(), child.id() as i32, "1").ok();
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (tx, lines) = channel();
        let turn = Turn {
            child,
            killer,
            dog,
            lines,
            _dir: dir,
        };
        let msg = msg.to_string();
        std::thread::Builder::new()
            .name("atlas-codex-in".into())
            .spawn(move || {
                if let Some(mut w) = stdin {
                    let _ = w.write_all(msg.as_bytes());
                }
            })
            .map_err(|_| "codex did not start")?;
        std::thread::Builder::new()
            .name("atlas-codex-out".into())
            .spawn(move || {
                let Some(out) = stdout else { return };
                for l in BufReader::new(out).lines().map_while(Result::ok) {
                    if tx.send(said(&l)).is_err() {
                        return;
                    }
                }
            })
            .map_err(|_| "codex did not start")?;
        Ok(turn)
    }
}

/// A running turn; dropping it kills the process and deletes its folder.
struct Turn {
    child: Child,
    killer: Killer,
    dog: Option<Child>,
    lines: std::sync::mpsc::Receiver<Said>,
    _dir: RunDir,
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.killer.kill();
        let _ = self.child.wait();
        if let Some(mut d) = self.dog.take() {
            let _ = d.kill();
            let _ = d.wait();
        }
    }
}

fn ended(
    began: Instant,
    first: Option<Duration>,
    text: String,
    usage: Usage,
    error: Option<String>,
) -> TurnOutcome {
    TurnOutcome::Done(TurnReport {
        result: TurnResult {
            ok: error.is_none(),
            text,
            usage,
            error,
            usage_limit: false,
        },
        first_delta: first,
        total: began.elapsed(),
    })
}

impl Planner for Codex {
    fn name(&self) -> &str {
        "codex"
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
        let began = Instant::now();
        let turn = match self.start(msg, jpeg) {
            Ok(t) => t,
            Err(stderr) => return TurnOutcome::Eof { stderr },
        };
        let (mut answer, mut first, mut trouble) = (String::new(), None, String::new());
        loop {
            if cancel.load(Ordering::SeqCst) {
                return TurnOutcome::Cancelled;
            }
            let most = if first.is_some() {
                self.whole
            } else {
                self.first_text
            };
            if began.elapsed() > most {
                return TurnOutcome::TimedOut {
                    first_delta: first.is_some(),
                };
            }
            match turn.lines.recv_timeout(POLL) {
                Ok(Said::Text(t)) => {
                    first.get_or_insert(began.elapsed());
                    if !answer.is_empty() {
                        answer.push('\n');
                        on_text("\n");
                    }
                    answer.push_str(&t);
                    on_text(&t);
                    on_text(MESSAGE_END);
                }
                Ok(Said::Done(usage)) => return ended(began, first, answer, usage, None),
                Ok(Said::Failed(why)) => {
                    return ended(began, first, answer, Usage::default(), Some(why));
                }
                Ok(Said::Trouble(why)) => trouble = why,
                Ok(Said::Nothing) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return TurnOutcome::Eof { stderr: trouble };
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "codex_tests.rs"]
mod tests;
