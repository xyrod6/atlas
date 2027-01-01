// The Atlas settings of `atlas-settings.json` (`settings.rs`).
//
// Contract under test:
// - `AtlasSettings { name_required: bool, sounds: bool }`, `Default` = `{ false, true }`; wire form
//   `{"name_required":..,"sounds":..}`.
// - `load(dir)`: reads `<dir>/atlas-settings.json`; a missing or corrupt file, a missing key or a value
//   that is not a JSON bool is the default for that key (same rule as `earcon::load_sounds`).
// - `merge_patch(existing, patch) -> Result<String, String>`: both are JSON text (`existing` may be
//   empty: no file yet). The patch is an object whose `name_required` / `sounds` (bools only) replace
//   those keys of `existing`; every other key of the patch is ignored (the settings screen must not be a
//   way to change `planner`), every other key of `existing` is kept as it was (`planner`,
//   `planner_daily_cap`, `hedge_after_ms`, keys of a later version). Any invalid input is `Err` and
//   nothing is written by the caller.
// - `apply_patch(dir, patch) -> Result<AtlasSettings, String>`: reads the file, `merge_patch`es, writes
//   it back atomically (no stray temp file) and returns the settings now in force. On `Err` the file is
//   byte-for-byte as it was (or still missing).

use proptest::prelude::*;
use serde_json::{json, Value};

use crate::atlas::settings::*;
use crate::atlas::usage::SETTINGS_FILE;

fn parse(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|e| panic!("not JSON ({e}): {s}"))
}

fn merged(existing: &str, patch: &str) -> Value {
    parse(&merge_patch(existing, patch).unwrap_or_else(|e| panic!("merge failed: {e}")))
}

#[test]
fn the_defaults_are_name_not_required_and_sounds_on() {
    assert_eq!(
        AtlasSettings::default(),
        AtlasSettings {
            name_required: false,
            sounds: true
        }
    );
}

#[test]
fn the_wire_form_is_the_two_bools_by_name() {
    let v = serde_json::to_value(AtlasSettings {
        name_required: true,
        sounds: false,
    })
    .unwrap();
    assert_eq!(v, json!({"name_required": true, "sounds": false}));
}

// ---- load ------------------------------------------------------------------------------------------

fn dir_with(file: Option<&str>) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    if let Some(text) = file {
        std::fs::write(d.path().join(SETTINGS_FILE), text).unwrap();
    }
    d
}

#[test]
fn load_reads_each_key_and_defaults_the_rest() {
    let cases: [(Option<&str>, AtlasSettings); 8] = [
        (None, AtlasSettings::default()),
        (Some(""), AtlasSettings::default()),
        (Some("not json {"), AtlasSettings::default()),
        (Some("[1,2]"), AtlasSettings::default()),
        (Some("{}"), AtlasSettings::default()),
        (
            Some(r#"{"name_required":true}"#),
            AtlasSettings {
                name_required: true,
                sounds: true,
            },
        ),
        (
            Some(r#"{"sounds":false,"planner":"claude:haiku"}"#),
            AtlasSettings {
                name_required: false,
                sounds: false,
            },
        ),
        (
            Some(r#"{"name_required":true,"sounds":false}"#),
            AtlasSettings {
                name_required: true,
                sounds: false,
            },
        ),
    ];
    for (file, want) in cases {
        let d = dir_with(file);
        assert_eq!(load(d.path()), want, "{file:?}");
    }
}

#[test]
fn load_ignores_a_value_that_is_not_a_json_bool() {
    for bad in [
        r#"{"name_required":"true","sounds":"false"}"#,
        r#"{"name_required":1,"sounds":0}"#,
        r#"{"name_required":null,"sounds":null}"#,
        r#"{"name_required":[true],"sounds":{"on":false}}"#,
    ] {
        let d = dir_with(Some(bad));
        assert_eq!(load(d.path()), AtlasSettings::default(), "{bad}");
    }
}

// ---- merge_patch -----------------------------------------------------------------------------------

#[test]
fn a_patch_over_no_file_makes_an_object_with_just_the_patched_keys() {
    assert_eq!(
        merged("", r#"{"name_required":true}"#),
        json!({"name_required": true})
    );
    assert_eq!(
        merged("", r#"{"name_required":false,"sounds":false}"#),
        json!({"name_required": false, "sounds": false})
    );
}

#[test]
fn the_planner_the_cap_and_keys_of_a_later_version_survive_a_patch() {
    let existing = r#"{
        "planner": "claude:haiku",
        "planner_daily_cap": 5,
        "hedge_after_ms": 800,
        "local_url": "http://127.0.0.1:8000/v1",
        "sounds": true,
        "from_the_future": {"a": [1, null, "é😀"], "b": 2.5}
    }"#;
    let out = merged(existing, r#"{"name_required":true,"sounds":false}"#);
    let mut want = parse(existing);
    want["name_required"] = json!(true);
    want["sounds"] = json!(false);
    assert_eq!(out, want);
}

#[test]
fn a_patch_replaces_only_the_keys_it_names() {
    let existing = r#"{"name_required":true,"sounds":false,"planner":"claude:sonnet"}"#;
    assert_eq!(
        merged(existing, r#"{"sounds":true}"#),
        json!({"name_required": true, "sounds": true, "planner": "claude:sonnet"})
    );
    assert_eq!(
        merged(existing, "{}"),
        parse(existing),
        "an empty patch changes nothing"
    );
}

#[test]
fn a_key_that_is_not_an_atlas_setting_is_ignored_in_the_patch() {
    let existing = r#"{"planner":"claude:haiku","planner_daily_cap":5}"#;
    let out = merged(
        existing,
        r#"{"planner":"local:evil","planner_daily_cap":99999,"hedge_after_ms":1,"new_key":1,"sounds":false}"#,
    );
    assert_eq!(
        out,
        json!({"planner":"claude:haiku","planner_daily_cap":5,"sounds":false}),
        "only the two Atlas keys come through"
    );
}

#[test]
fn an_invalid_patch_is_an_error() {
    for bad in [
        "",
        "not json",
        "{",
        "[]",
        "[true]",
        "true",
        "null",
        "\"sounds\"",
        "5",
        r#"{"sounds":"false"}"#,
        r#"{"sounds":0}"#,
        r#"{"sounds":null}"#,
        r#"{"name_required":[true]}"#,
        r#"{"name_required":true,"sounds":"no"}"#,
    ] {
        let r = merge_patch(r#"{"planner":"claude:haiku"}"#, bad);
        assert!(r.is_err(), "patch {bad:?} gave {r:?}");
        assert!(!r.unwrap_err().is_empty(), "{bad:?}: the error says why");
    }
}

#[test]
fn an_existing_file_that_is_not_a_json_object_is_an_error_not_overwritten_knowledge() {
    for bad in ["{not json", "[1]", "null", "5", "\"x\"", "{\"a\":"] {
        let r = merge_patch(bad, r#"{"sounds":false}"#);
        assert!(
            r.is_err(),
            "existing {bad:?} must not be silently replaced: {r:?}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    /// Whatever else the file holds survives any run of patches, and `load` reads what the last
    /// patches said.
    #[test]
    fn other_keys_survive_and_the_last_write_wins(
        extras in prop::collection::btree_map("[a-z_]{1,12}", prop_oneof![
            any::<i32>().prop_map(|n| json!(n)),
            "\\PC{0,12}".prop_map(|s| json!(s)),
            any::<bool>().prop_map(|b| json!(b)),
        ], 0..6),
        patches in prop::collection::vec((prop::option::of(any::<bool>()), prop::option::of(any::<bool>())), 0..8),
    ) {
        let mut extras = extras;
        extras.remove("name_required");
        extras.remove("sounds");
        let mut text = serde_json::to_string(&extras).unwrap();
        let (mut name, mut sounds) = (false, true);
        for (n, s) in patches {
            let mut p = serde_json::Map::new();
            if let Some(n) = n { p.insert("name_required".into(), json!(n)); name = n; }
            if let Some(s) = s { p.insert("sounds".into(), json!(s)); sounds = s; }
            text = merge_patch(&text, &Value::Object(p).to_string()).unwrap();
        }
        let out = parse(&text);
        for (k, v) in &extras {
            prop_assert_eq!(out.get(k), Some(v), "key {} was lost", k);
        }
        let d = dir_with(Some(&text));
        prop_assert_eq!(load(d.path()), AtlasSettings { name_required: name, sounds });
    }
}

// ---- apply_patch (the file) ------------------------------------------------------------------------

fn file_text(d: &tempfile::TempDir) -> Option<String> {
    std::fs::read_to_string(d.path().join(SETTINGS_FILE)).ok()
}

#[test]
fn apply_patch_creates_the_file_and_returns_the_settings_in_force() {
    let d = dir_with(None);
    let got = apply_patch(d.path(), r#"{"name_required":true}"#).unwrap();
    assert_eq!(
        got,
        AtlasSettings {
            name_required: true,
            sounds: true
        }
    );
    assert_eq!(load(d.path()), got);
    assert_eq!(
        parse(&file_text(&d).unwrap()),
        json!({"name_required": true})
    );
}

#[test]
fn apply_patch_keeps_the_planner_settings_in_the_file() {
    let d = dir_with(Some(r#"{"planner":"claude:haiku","planner_daily_cap":5}"#));
    apply_patch(d.path(), r#"{"sounds":false}"#).unwrap();
    assert_eq!(
        parse(&file_text(&d).unwrap()),
        json!({"planner":"claude:haiku","planner_daily_cap":5,"sounds":false})
    );
    // The planner side reads its own keys from the same file and still finds them.
    assert_eq!(
        crate::atlas::plan::backend::load_choice(d.path()).id(),
        "claude:haiku"
    );
}

#[test]
fn apply_patch_leaves_no_temp_file_behind() {
    let d = dir_with(Some(r#"{"planner":"claude:haiku"}"#));
    apply_patch(d.path(), r#"{"sounds":false}"#).unwrap();
    apply_patch(d.path(), r#"{"name_required":true}"#).unwrap();
    let names: Vec<String> = std::fs::read_dir(d.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec![SETTINGS_FILE.to_string()], "{names:?}");
}

#[test]
fn an_invalid_patch_leaves_the_file_untouched() {
    let original = r#"{"planner":"claude:haiku",  "sounds": true}"#;
    let d = dir_with(Some(original));
    assert!(apply_patch(d.path(), "not json").is_err());
    assert!(apply_patch(d.path(), r#"{"sounds":"off"}"#).is_err());
    assert_eq!(
        file_text(&d).as_deref(),
        Some(original),
        "byte for byte, whitespace included"
    );

    let d = dir_with(None);
    assert!(apply_patch(d.path(), "[]").is_err());
    assert_eq!(file_text(&d), None, "no file is made by a refused patch");
}

#[test]
fn a_corrupt_existing_file_is_refused_and_kept() {
    let original = "{this was hand-edited and is broken";
    let d = dir_with(Some(original));
    assert!(apply_patch(d.path(), r#"{"sounds":false}"#).is_err());
    assert_eq!(file_text(&d).as_deref(), Some(original));
}

#[test]
fn an_app_opens_early_unless_the_file_says_false() {
    for (text, on) in [
        (None, true),
        (Some(r#"{"sounds": false}"#), true),
        (Some(r#"{"early_open": true}"#), true),
        (Some(r#"{"early_open": "false"}"#), true),
        (Some("{broken"), true),
        (Some(r#"{"early_open": false}"#), false),
    ] {
        assert_eq!(load_early_open(dir_with(text).path()), on, "{text:?}");
    }
    // The screen's settings leave it alone.
    let d = dir_with(Some(r#"{"early_open": false}"#));
    apply_patch(d.path(), r#"{"sounds":false}"#).unwrap();
    assert!(!load_early_open(d.path()));
}

/// Listening all the time changes nothing about it: the name is needed only when the person switched that on.
#[test]
fn the_name_is_needed_only_when_the_person_has_said_so_in_every_way_of_listening() {
    for (file, name) in [
        (r#"{"voice_mode":"always"}"#, false),
        (r#"{"voice_mode":"toggle"}"#, false),
        (r#"{"voice_mode":"hold"}"#, false),
        (r#"{"voice_mode":"always","name_required":true}"#, true),
        (r#"{"voice_mode":"hold","name_required":true}"#, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("atlas-settings.json"), file).unwrap();
        assert_eq!(load(dir.path()).name_required, name, "{file}");
        // Another setting decides nothing about it, and the user's own word does.
        let sounds = apply_patch(dir.path(), r#"{"sounds":false}"#).unwrap();
        assert_eq!(sounds.name_required, name, "{file}");
        let off = apply_patch(dir.path(), r#"{"name_required":false}"#).unwrap();
        assert!(!off.name_required && !load(dir.path()).name_required);
    }
}
