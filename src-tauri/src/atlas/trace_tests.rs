//! Spec of the trace's own part (`trace`): who may write it, and that writing never disturbs.

use serde_json::{json, Value};

use super::trace::Trace;

fn lines(path: &std::path::Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn only_a_development_build_with_a_folder_writes() {
    let dir = tempfile::tempdir().unwrap();
    let folder = || Some(dir.path().join("t").into_os_string());
    for off in [
        Trace::of(false, folder()),
        Trace::of(true, None),
        Trace::of(true, Some("".into())),
        Trace::default(),
    ] {
        assert!(!off.on());
        off.write(7, || panic!("no line is built"));
        off.end(7, "Done", false);
        off.flush();
    }
    assert!(!dir.path().join("t").exists());

    let on = Trace::of(true, folder());
    assert!(on.on());
    on.write(7, || json!({"kind": "ask"}));
    on.said("hand");
    on.end(7, "Done", false);
    on.end(7, "Failed", false);
    on.said("planner");
    on.end(7, "Interrupted", true);
    on.flush();
    let got = lines(&dir.path().join("t/7.jsonl"));
    assert!(
        got.iter().all(|l| l["task"] == 7 && l["at"].is_u64()),
        "{got:?}"
    );
    let ends: Vec<_> = got[1..]
        .iter()
        .map(|l| (l["kind"].clone(), l["outcome"].clone(), l["by"].clone()))
        .collect();
    let end = |outcome: &str, by: &str| (json!("end"), json!(outcome), json!(by));
    let want = [
        end("Done", "hand"),
        // Nobody said so: Atlas' own doing.
        end("Failed", "atlas"),
        end("Interrupted", "user"),
    ];
    assert_eq!(ends, want);
}

#[test]
fn a_folder_that_cannot_be_written_disturbs_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "x").unwrap();
    let on = Trace::of(true, Some(file.clone().into_os_string()));
    on.write(1, || json!({"kind": "ask"}));
    on.write(1, || json!({"kind": "ask"}));
    on.flush();
    assert_eq!(std::fs::read_to_string(file).unwrap(), "x");
}
