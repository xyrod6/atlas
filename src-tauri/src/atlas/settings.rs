//! The Atlas settings the Settings screen edits, kept in `atlas-settings.json` beside the
//! planner's own keys (`planner`, `planner_daily_cap`, `hedge_after_ms`, ...). This module owns only
//! `name_required` and `sounds`; every other key of the file is left exactly as it was, so the screen
//! can never be a way to change the planner.
//!
//! - `load`: each key falls back to its default when the file, the key or the value's type is wrong.
//! - `merge_patch`: pure; `Err` for anything it cannot apply, and then the caller writes nothing.
//! - `apply_patch`: read, merge, write atomically (a sibling temp file renamed over the original).
//! - `load_early_open`: a key of the same file that the screen does not show (like `speculative_start`).

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::usage::SETTINGS_FILE;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtlasSettings {
    /// Voice commands count only when they start with the spoken name. Off until the person switches it on, in every
    /// way of listening.
    pub name_required: bool,
    /// The earcons play.
    pub sounds: bool,
}

impl Default for AtlasSettings {
    fn default() -> Self {
        AtlasSettings {
            name_required: false,
            sounds: true,
        }
    }
}

/// The two keys this module owns.
const KEYS: [&str; 2] = ["name_required", "sounds"];

fn from_object(obj: &Map<String, Value>) -> AtlasSettings {
    let d = AtlasSettings::default();
    AtlasSettings {
        name_required: obj
            .get("name_required")
            .and_then(Value::as_bool)
            .unwrap_or(d.name_required),
        sounds: obj
            .get("sounds")
            .and_then(Value::as_bool)
            .unwrap_or(d.sounds),
    }
}

/// The settings in `<dir>/atlas-settings.json`; a missing or corrupt file is the defaults.
pub fn load(dir: &Path) -> AtlasSettings {
    std::fs::read_to_string(dir.join(SETTINGS_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().map(from_object))
        .unwrap_or_default()
}

/// `early_open`: an app that is named first is opened while the user is still speaking ("open my notes and ...",
/// `runtime/early.rs`). On unless the file says JSON `false`.
pub fn load_early_open(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(SETTINGS_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("early_open")?.as_bool())
        .unwrap_or(true)
}

/// `existing` (the file's text; empty: no file yet) with the Atlas keys of `patch` applied. Keys of the
/// patch that are not Atlas settings are ignored; an Atlas key that is not a JSON bool is an error.
pub fn merge_patch(existing: &str, patch: &str) -> Result<String, String> {
    let mut obj = if existing.trim().is_empty() {
        Map::new()
    } else {
        match serde_json::from_str::<Value>(existing) {
            Ok(Value::Object(o)) => o,
            Ok(_) => return Err("the settings file is not a JSON object".to_string()),
            Err(e) => return Err(format!("the settings file is not valid JSON: {e}")),
        }
    };
    let patch = match serde_json::from_str::<Value>(patch) {
        Ok(Value::Object(o)) => o,
        Ok(_) => return Err("the settings patch must be a JSON object".to_string()),
        Err(e) => return Err(format!("the settings patch is not valid JSON: {e}")),
    };
    for key in KEYS {
        if let Some(v) = patch.get(key) {
            if !v.is_boolean() {
                return Err(format!("{key} must be true or false"));
            }
            obj.insert(key.to_string(), v.clone());
        }
    }
    serde_json::to_string_pretty(&Value::Object(obj)).map_err(|e| e.to_string())
}

/// Apply `patch` to the settings file and return the settings now in force. On `Err` the file is
/// untouched (or still missing).
pub fn apply_patch(dir: &Path, patch: &str) -> Result<AtlasSettings, String> {
    let path = dir.join(SETTINGS_FILE);
    let existing = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("cannot read the settings file: {e}")),
    };
    let merged = merge_patch(&existing, patch)?;
    crate::support::write_private_file(&path, merged.as_bytes())
        .map_err(|e| format!("cannot write the settings file: {e}"))?;
    let obj: Map<String, Value> = serde_json::from_str(&merged).map_err(|e| e.to_string())?;
    Ok(from_object(&obj))
}
