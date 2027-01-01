//! Does the chosen planner work? One tiny turn, asked for by the user in the settings (`planner_test`).

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde::Serialize;

use super::backend::{
    failure_class, load_choice, load_planner_effort, say_failure, Chat, ClaudeBackend, Planner,
    PlannerChoice,
};
use super::codex::Codex;
use super::process::{PlannerProcess, ProcessConfig, TurnOutcome};
use crate::provider::{origin_of, Keys};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Tried {
    pub ok: bool,
    pub ms: Option<u64>,
    /// One plain sentence.
    pub error: Option<String>,
}

const SYSTEM: &str = "You are being tested. Answer with the word ok and nothing else.";
const MOST: Duration = Duration::from_secs(60);

pub fn planner(dir: &Path, keys: &Keys) -> Tried {
    let choice = load_choice(dir);
    let effort = load_planner_effort(dir);
    match make(&choice, &effort, keys) {
        Ok(p) => turn(&choice, p),
        Err(why) => Tried {
            ok: false,
            ms: None,
            error: Some(why),
        },
    }
}

fn make(choice: &PlannerChoice, effort: &str, keys: &Keys) -> Result<Box<dyn Planner>, String> {
    let mut cfg = ProcessConfig::new(SYSTEM.to_string());
    (cfg.first_delta_timeout, cfg.turn_timeout) = (MOST, MOST);
    Ok(match choice {
        PlannerChoice::Claude { model } => {
            (cfg.model, cfg.effort) = (model.clone(), effort.to_string());
            let p = PlannerProcess::spawn(&cfg).map_err(|e| explain(choice, &e))?;
            Box::new(ClaudeBackend::new(p, &choice.id()))
        }
        PlannerChoice::Chatgpt { model } => {
            Box::new(Codex::new(model, effort, SYSTEM, &cfg.run_base).with_timeouts(MOST, MOST))
        }
        PlannerChoice::Api { model, base_url } => {
            let origin = origin_of(base_url).ok_or("Enter the address of the service first.")?;
            let key = keys.get(&origin)?;
            let chat = Chat::api(model, base_url, SYSTEM, key)?;
            Box::new(chat.with_timeouts(MOST, MOST).with_effort(effort))
        }
        PlannerChoice::Local { model, base_url } => {
            let chat = Chat::local(model, base_url, SYSTEM)?;
            Box::new(chat.with_timeouts(MOST, MOST).with_effort(effort))
        }
        PlannerChoice::None => return Err("No planner is chosen.".to_string()),
    })
}

/// A planner has to read pictures, so it gets one: 16 by 16 points of white.
fn blank() -> Option<Vec<u8>> {
    let mut jpeg = Vec::new();
    let white = [255u8; 16 * 16 * 3];
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode(&white, 16, 16, image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(jpeg)
}

fn turn(choice: &PlannerChoice, mut planner: Box<dyn Planner>) -> Tried {
    let began = Instant::now();
    let cancel = AtomicBool::new(false);
    let out = planner.run_turn("Answer now.", blank().as_deref(), &cancel, &mut |_| {});
    planner.kill();
    let ms = began.elapsed().as_millis() as u64;
    let error = match out {
        TurnOutcome::Done(r) if r.result.ok && !r.result.text.trim().is_empty() => None,
        TurnOutcome::Done(r) => Some(explain(choice, &r.result.error.unwrap_or_default())),
        TurnOutcome::Eof { stderr } => Some(explain(choice, &stderr)),
        TurnOutcome::TimedOut { .. } => Some("The planner did not answer within a minute.".into()),
        TurnOutcome::Cancelled | TurnOutcome::WriteFailed => Some(explain(choice, "")),
    };
    Tried {
        ok: error.is_none(),
        ms: Some(ms),
        error,
    }
}

/// What the user can do about it. The planner's own words are not shown: they may be anything.
fn explain(choice: &PlannerChoice, error: &str) -> String {
    let class = failure_class(error);
    let program = match choice {
        PlannerChoice::Claude { .. } => "Claude Code",
        PlannerChoice::Chatgpt { .. } => "Codex",
        _ => {
            return match say_failure(error) {
                Some(s) => s.to_string(),
                None if class == "no_connection"
                    && matches!(choice, PlannerChoice::Local { .. }) =>
                {
                    "No model answers at this address. Is its server running?".into()
                }
                None if class == "no_connection" => "The service cannot be reached.".into(),
                None => "The planner gave no usable answer.".into(),
            }
        }
    };
    match class {
        "not_found" if error.ends_with("not found") => {
            format!("{program} is not installed on this Mac.")
        }
        "not_signed_in" => {
            format!("{program} is not signed in. Sign in with it in Terminal first.")
        }
        "rate_limit" | "no_credit" => "The limit of your plan is reached for now.".into(),
        "unfit_version" => {
            format!("Atlas does not use this version of {program}: it has not been checked yet.")
        }
        "no_connection" => "There is no connection to the planner.".into(),
        "overloaded" | "server_error" => "The planner is overloaded. Try again in a moment.".into(),
        _ => format!("{program} gave no usable answer."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::tests::FakeKeys;
    use std::sync::Arc;

    #[test]
    fn without_a_planner_it_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let keys: Keys = Arc::new(FakeKeys::default());
        let t = planner(dir.path(), &keys);
        assert!(
            !t.ok && t.error.as_deref() == Some("No planner is chosen."),
            "{t:?}"
        );
    }

    #[test]
    fn a_planner_that_is_not_there_is_named_and_never_quoted() {
        let claude = PlannerChoice::parse("claude", None).unwrap();
        let codex = PlannerChoice::parse("chatgpt:gpt-5.5", None).unwrap();
        assert!(explain(&claude, "claude not found").contains("not installed"));
        assert!(explain(&codex, "401 someone@example.com must log in").contains("not signed in"));
        assert!(!explain(&codex, "someone@example.com wrote nonsense").contains("example"));
    }

    #[test]
    fn a_local_server_that_is_not_running_is_told() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(crate::atlas::usage::SETTINGS_FILE),
            r#"{"planner":"local:m","local_url":"http://127.0.0.1:9/v1"}"#,
        )
        .unwrap();
        let t = planner(dir.path(), &(Arc::new(FakeKeys::default()) as Keys));
        assert!(t.error.unwrap().contains("server running"));
    }

    #[test]
    fn the_picture_is_one() {
        assert!(blank().unwrap().starts_with(&[0xFF, 0xD8]));
    }
}
