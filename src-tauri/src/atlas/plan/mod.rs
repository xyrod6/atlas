//! The planner: a warm `claude -p` process, or one of the others in `backend`, that reads the text of the
//! screen and a picture of it and answers in the line grammar. `line` parses the answer as it streams, `stream_json` decodes the process's
//! output, `prompt` builds what it is told.

#[cfg(unix)]
pub mod backend;
#[cfg(unix)]
pub mod codex;
#[cfg(unix)]
pub mod commands;
#[cfg(unix)]
mod deeds;
mod facts;
#[cfg(unix)]
mod forms;
pub mod guards;
#[cfg(unix)]
pub mod hand;
pub mod line;
pub mod menu;
pub mod model_process;
#[cfg(unix)]
pub mod port;
#[cfg(unix)]
pub mod process;
pub mod prompt;
#[cfg(unix)]
pub mod selection;
#[cfg(unix)]
pub mod steps;
pub mod stream_json;
mod traced;
pub mod try_it;

#[cfg(all(test, unix))]
mod backend_tests;
#[cfg(all(test, unix))]
mod check_tests;
#[cfg(all(test, unix))]
mod commands_tests;
#[cfg(all(test, unix))]
mod form2_tests;
#[cfg(all(test, unix))]
mod hand_tests;
#[cfg(test)]
mod line_tests;
#[cfg(all(test, unix))]
mod names_tests;
#[cfg(all(test, unix))]
mod port_tests;
#[cfg(all(test, unix))]
mod process_tests;
#[cfg(test)]
mod prompt_tests;
#[cfg(all(test, unix))]
mod selection_tests;
#[cfg(all(test, unix))]
mod steps_tests;
#[cfg(test)]
mod stream_json_tests;
#[cfg(all(test, unix))]
mod turns_tests;
