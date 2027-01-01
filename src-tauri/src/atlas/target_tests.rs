// The pure parts of "which app does Atlas act on, and which app does 'open X' mean": the window-order
// picker (the frontmost app other than Atlas when Atlas itself is in front) and the fuzzy app-name match.
// Contract: the module doc of `target.rs`.

use std::collections::HashMap;

use crate::atlas::model::AppRef;
use crate::atlas::target::*;

const OWN: i32 = 10;

fn win(pid: i32) -> WindowInfo {
    WindowInfo {
        pid,
        layer: 0,
        width: 800.0,
        height: 600.0,
        alpha: 1.0,
    }
}

fn apps(names: &[&str]) -> Vec<InstalledApp> {
    names
        .iter()
        .map(|n| InstalledApp {
            name: n.to_string(),
            path: format!("/Applications/{n}.app"),
        })
        .collect()
}

fn pick(query: &str, installed: &[InstalledApp]) -> Option<String> {
    match_app(query, installed, &[], &HashMap::new()).map(|a| a.name.clone())
}

// ---------------------------------------------------------------------------
// The window-order picker
// ---------------------------------------------------------------------------

#[test]
fn the_first_window_in_front_to_back_order_names_the_target() {
    assert_eq!(pick_target_pid(&[win(20), win(30)], OWN), Some(20));
}

#[test]
fn atlas_own_windows_are_skipped() {
    assert_eq!(
        pick_target_pid(&[win(OWN), win(OWN), win(30), win(20)], OWN),
        Some(30)
    );
}

#[test]
fn only_atlas_windows_means_no_target() {
    assert_eq!(pick_target_pid(&[win(OWN)], OWN), None);
    assert_eq!(pick_target_pid(&[], OWN), None);
}

// `pick_target_pid_incl_own(windows, own_pid)` is `pick_target_pid` with Atlas's own pid allowed:
// the first ordinary window front to back (layer 0, alpha > 0, both sides >= 40) wins, whoever owns
// it. Atlas's overlay windows (HUD, scene, bubble,
// highlight: they sit on a non-zero layer, are click-through slivers or fully transparent) therefore
// never count, so a Chrome window behind them is still the target when Chrome is in front.

#[test]
fn atlas_main_window_is_a_target_when_it_is_the_first_ordinary_window() {
    assert_eq!(
        pick_target_pid_incl_own(&[win(OWN), win(30), win(20)], OWN),
        Some(OWN)
    );
    assert_eq!(
        pick_target_pid_incl_own(&[win(20), win(OWN)], OWN),
        Some(20)
    );
    assert_eq!(pick_target_pid_incl_own(&[win(OWN)], OWN), Some(OWN));
    assert_eq!(pick_target_pid_incl_own(&[], OWN), None);
}

#[test]
fn atlas_overlay_windows_never_name_it_as_the_target() {
    let mut floating = win(OWN);
    floating.layer = 3; // the HUD / scene / bubble sit above ordinary windows
    let mut status = win(OWN);
    status.layer = 25;
    let mut clear = win(OWN);
    clear.alpha = 0.0; // the highlight, fully transparent
    let mut tiny = win(OWN);
    tiny.width = 12.0; // the mic dot
    tiny.height = 12.0;
    let mut thin = win(OWN);
    thin.height = 39.0;
    assert_eq!(
        pick_target_pid_incl_own(
            &[
                floating.clone(),
                status.clone(),
                clear.clone(),
                tiny.clone(),
                thin.clone(),
                win(20)
            ],
            OWN
        ),
        Some(20),
        "Chrome behind Atlas's overlays is the target"
    );
    assert_eq!(
        pick_target_pid_incl_own(&[floating, status, clear, tiny, thin], OWN),
        None
    );
}

#[test]
fn the_plain_picker_still_skips_atlas() {
    assert_eq!(pick_target_pid(&[win(OWN), win(20)], OWN), Some(20));
}

#[test]
fn menu_bar_dock_and_overlay_layers_are_not_apps_in_front() {
    let mut menubar = win(40);
    menubar.layer = 25;
    let mut dock = win(41);
    dock.layer = -2_147_483_623;
    let mut floating = win(42);
    floating.layer = 3;
    assert_eq!(
        pick_target_pid(&[menubar, dock, floating, win(20)], OWN),
        Some(20)
    );
}

#[test]
fn invisible_and_sliver_windows_do_not_count() {
    let mut clear = win(40);
    clear.alpha = 0.0;
    let mut sliver = win(41);
    sliver.height = 1.0;
    let mut dot = win(42);
    dot.width = 0.0;
    assert_eq!(
        pick_target_pid(&[clear, sliver, dot, win(20)], OWN),
        Some(20)
    );
}

#[test]
fn a_window_without_a_pid_is_ignored() {
    assert_eq!(pick_target_pid(&[win(0), win(-1), win(20)], OWN), Some(20));
}

// ---------------------------------------------------------------------------
// The fuzzy app-name match
// ---------------------------------------------------------------------------

#[test]
fn an_exact_name_matches_in_any_case() {
    let a = apps(&["Safari", "Calculator", "Mail"]);
    assert_eq!(pick("calculator", &a).as_deref(), Some("Calculator"));
    assert_eq!(pick("CALCULATOR", &a).as_deref(), Some("Calculator"));
    assert_eq!(pick("Safari", &a).as_deref(), Some("Safari"));
}

#[test]
fn articles_and_the_word_app_around_the_name_are_ignored() {
    let a = apps(&["Calculator", "Mail"]);
    assert_eq!(pick("the calculator", &a).as_deref(), Some("Calculator"));
    assert_eq!(pick("calculator app", &a).as_deref(), Some("Calculator"));
    assert_eq!(pick("the Mail application", &a).as_deref(), Some("Mail"));
    assert_eq!(pick("Calculator.app", &a).as_deref(), Some("Calculator"));
}

#[test]
fn spacing_and_punctuation_do_not_matter() {
    let a = apps(&["TextEdit", "System Settings"]);
    assert_eq!(pick("text edit", &a).as_deref(), Some("TextEdit"));
    assert_eq!(
        pick("system-settings", &a).as_deref(),
        Some("System Settings")
    );
    assert_eq!(
        pick("Calculator.", &apps(&["Calculator"])).as_deref(),
        Some("Calculator")
    );
}

#[test]
fn an_exact_name_beats_a_longer_one_that_starts_with_it() {
    let a = apps(&["Pages Helper", "Pages", "Pagesmith"]);
    assert_eq!(pick("pages", &a).as_deref(), Some("Pages"));
}

#[test]
fn the_start_of_a_name_is_enough_when_it_is_unique() {
    let a = apps(&["Visual Studio Code", "Safari", "System Settings"]);
    assert_eq!(
        pick("visual studio", &a).as_deref(),
        Some("Visual Studio Code")
    );
    assert_eq!(pick("saf", &a).as_deref(), Some("Safari"));
}

#[test]
fn a_word_of_the_name_is_enough_when_it_is_unique() {
    let a = apps(&["Visual Studio Code", "Safari"]);
    assert_eq!(pick("code", &a).as_deref(), Some("Visual Studio Code"));
}

#[test]
fn an_ambiguous_start_picks_nothing() {
    // The shortest name breaks a tie between names of different length, so this is ambiguous only
    // when nothing (running, recency, length) tells them apart: the two names are equally long.
    let a = apps(&["System Alpha", "System Bravo"]);
    assert_eq!(pick("system", &a), None);
}

#[test]
fn a_one_letter_slip_is_forgiven_for_longer_names() {
    let a = apps(&["Calculator", "Calendar"]);
    assert_eq!(pick("calculater", &a).as_deref(), Some("Calculator"));
    assert_eq!(pick("calender", &a).as_deref(), Some("Calendar"));
}

#[test]
fn short_queries_do_not_fuzzy_match() {
    let a = apps(&["Apple Music", "Tot", "Notes"]);
    assert_eq!(pick("a", &a), None);
    assert_eq!(pick("to", &a), None);
    assert_eq!(pick("tit", &a), None);
}

#[test]
fn nothing_close_picks_nothing() {
    let a = apps(&["Calculator", "Safari", "Mail"]);
    assert_eq!(pick("cold target up", &a), None);
    assert_eq!(pick("xyzzy", &a), None);
    assert_eq!(pick("", &a), None);
    assert_eq!(pick("   ", &a), None);
}

#[test]
fn the_same_name_in_two_folders_picks_the_first_listed() {
    let a = vec![
        InstalledApp {
            name: "Mail".into(),
            path: "/Applications/Mail.app".into(),
        },
        InstalledApp {
            name: "Mail".into(),
            path: "/System/Applications/Mail.app".into(),
        },
    ];
    assert_eq!(
        match_app("mail", &a, &[], &HashMap::new()).map(|x| x.path.as_str()),
        Some("/Applications/Mail.app")
    );
}

#[test]
fn the_launch_argv_uses_the_resolved_path_and_falls_back_to_the_spoken_name() {
    let a = apps(&["Calculator"]);
    assert_eq!(
        open_argv("calculator", &a, &[], &HashMap::new()),
        vec!["-a".to_string(), "/Applications/Calculator.app".to_string()]
    );
    assert_eq!(
        open_argv("Frobnicator", &a, &[], &HashMap::new()),
        vec!["-a".to_string(), "Frobnicator".to_string()]
    );
}

// ---------------------------------------------------------------------------
// Several installed apps may start with the same word ("open the forge application"). A tier that
// finds several different names is decided by (a) a running app among them, else (b) the most
// recently used (last-used time by bundle path), else (c) the single shortest name, else it is
// ambiguous (None).
//
// `running` holds display names (compared ignoring case and punctuation, like the match itself);
// `last_used` is keyed by the app's path, a larger value is more recent.
// ---------------------------------------------------------------------------

const B5: &str = "Forge Pro";
const B5_LONG: &str = "Forge Pro 2.1";
const BD: &str = "Forge Beta";

fn forges() -> Vec<InstalledApp> {
    apps(&[B5, B5_LONG, BD])
}

fn running(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

/// Last-used times by the path `apps()` gives an app of that name.
fn used(times: &[(&str, f64)]) -> HashMap<String, f64> {
    times
        .iter()
        .map(|(n, t)| (format!("/Applications/{n}.app"), *t))
        .collect()
}

fn among(names: &[&str], running_names: &[&str], times: &[(&str, f64)]) -> Option<String> {
    let installed = apps(names);
    let cands: Vec<&InstalledApp> = installed.iter().collect();
    pick_among(&cands, &running(running_names), &used(times)).map(|a| a.name.clone())
}

#[test]
fn a_running_app_beats_recency_and_a_shorter_name() {
    let got = among(
        &[B5, B5_LONG, BD],
        &[B5_LONG],
        &[(B5, 999.0), (BD, 998.0), (B5_LONG, 1.0)],
    );
    assert_eq!(got.as_deref(), Some(B5_LONG));
}

#[test]
fn among_several_running_apps_the_most_recent_wins_then_the_shortest() {
    assert_eq!(
        among(
            &[B5, B5_LONG, BD],
            &[B5, BD],
            &[(BD, 5.0), (B5, 3.0), (B5_LONG, 100.0)]
        )
        .as_deref(),
        Some(BD),
        "B5_LONG is not running, so its recency does not count"
    );
    assert_eq!(
        among(&[B5, B5_LONG, BD], &[B5, BD], &[]).as_deref(),
        Some(B5),
        "no recency: the shorter of the running ones"
    );
}

#[test]
fn with_nothing_running_the_most_recently_used_wins_over_a_shorter_name() {
    let got = among(
        &[B5, B5_LONG, BD],
        &[],
        &[(B5_LONG, 50.0), (BD, 10.0), (B5, 20.0)],
    );
    assert_eq!(got.as_deref(), Some(B5_LONG));
}

#[test]
fn an_app_with_a_last_used_time_beats_apps_with_none() {
    // Spotlight has no last-used date for an app that was never opened.
    let got = among(&[B5, B5_LONG, BD], &[], &[(B5_LONG, 1.0)]);
    assert_eq!(got.as_deref(), Some(B5_LONG));
}

#[test]
fn equal_recency_falls_through_to_the_shortest_name() {
    let got = among(
        &[B5_LONG, B5, BD],
        &[],
        &[(B5_LONG, 5.0), (B5, 5.0), (BD, 1.0)],
    );
    assert_eq!(got.as_deref(), Some(B5));
}

#[test]
fn with_no_signal_the_shortest_name_wins() {
    assert_eq!(among(&[B5_LONG, BD, B5], &[], &[]).as_deref(), Some(B5));
}

#[test]
fn a_tie_on_the_shortest_name_is_still_ambiguous() {
    assert_eq!(among(&["Forge Alpha", "Forge Bravo"], &[], &[]), None);
    // Two equally short names that are both running and equally recent: still no guess.
    assert_eq!(
        among(
            &["Forge Alpha", "Forge Bravo", "Forge Long Name"],
            &["Forge Alpha", "Forge Bravo"],
            &[("Forge Alpha", 4.0), ("Forge Bravo", 4.0)]
        ),
        None
    );
}

#[test]
fn no_candidates_pick_nothing_and_a_single_one_is_taken_as_it_is() {
    assert_eq!(among(&[], &["Safari"], &[]), None);
    assert_eq!(among(&[B5_LONG], &[], &[]).as_deref(), Some(B5_LONG));
}

#[test]
fn running_names_that_are_not_candidates_are_ignored_and_case_is_not_significant() {
    assert_eq!(
        among(&[B5, B5_LONG, BD], &["Safari", "Mail"], &[]).as_deref(),
        Some(B5)
    );
    assert_eq!(
        among(&[B5, B5_LONG, BD], &["FORGE BETA"], &[]).as_deref(),
        Some(BD)
    );
}

#[test]
fn recency_is_keyed_by_path_not_by_name() {
    let installed = forges();
    let cands: Vec<&InstalledApp> = installed.iter().collect();
    let mut by_name = HashMap::new();
    by_name.insert(B5_LONG.to_string(), 99.0);
    // A key that is no candidate's path says nothing: the shortest name decides.
    let got = pick_among(&cands, &[], &by_name).map(|a| a.name.as_str());
    assert_eq!(got, Some(B5));
}

#[test]
fn open_the_forge_application_picks_one_of_three_instead_of_nothing() {
    // "Forge Pro", "Forge Pro 2.1" and "Forge Beta" are all installed.
    let a = forges();
    let none = HashMap::new();
    let pick_with = |q: &str, run: &[&str], t: &[(&str, f64)]| {
        match_app(q, &a, &running(run), &used(t)).map(|x| x.name.clone())
    };
    // The one that is running is the one the user means.
    assert_eq!(pick_with("forge", &[BD], &[]).as_deref(), Some(BD));
    assert_eq!(
        pick_with("the forge application", &[B5_LONG], &[(B5, 9.0)]).as_deref(),
        Some(B5_LONG)
    );
    // None running: the most recently used.
    assert_eq!(
        pick_with("forge", &[], &[(B5_LONG, 7.0), (BD, 3.0)]).as_deref(),
        Some(B5_LONG)
    );
    // Nothing known: the shortest name, and the plain two-argument match agrees.
    assert_eq!(pick_with("forge", &[], &[]).as_deref(), Some(B5));
    assert_eq!(pick("forge", &a).as_deref(), Some(B5));
    assert_eq!(
        match_app("forge", &a, &[], &none).map(|x| x.name.as_str()),
        Some(B5)
    );
}

#[test]
fn a_better_tier_still_decides_before_the_tie_break() {
    // "forge beta" names one app exactly: a running Forge Pro does not take it over.
    let a = forges();
    let got = match_app("forge beta", &a, &running(&[B5]), &HashMap::new());
    assert_eq!(got.map(|x| x.name.as_str()), Some(BD));
}

#[test]
fn the_tie_break_works_in_the_word_tier_too() {
    // "studio" is a whole word of both names (tier 3), neither starts with it.
    let a = apps(&["Android Studio", "Visual Studio Code"]);
    let got = match_app(
        "studio",
        &a,
        &running(&["Visual Studio Code"]),
        &HashMap::new(),
    );
    assert_eq!(got.map(|x| x.name.as_str()), Some("Visual Studio Code"));
}

#[test]
fn a_running_app_that_does_not_fit_the_query_is_never_chosen() {
    let a = forges();
    assert_eq!(
        match_app("xyzzy", &a, &running(&[B5, "Safari"]), &used(&[(B5, 9.0)])),
        None
    );
    // Running Safari is no Forge: the Forge tie-break is by the usual order.
    let mut with_safari = a.clone();
    with_safari.extend(apps(&["Safari"]));
    let got = match_app(
        "forge",
        &with_safari,
        &running(&["Safari"]),
        &HashMap::new(),
    );
    assert_eq!(got.map(|x| x.name.as_str()), Some(B5));
}

// ---------------------------------------------------------------------------
// Apps Spotlight knows (mdfind) join the folder scan, folders first.
//
// API (target.rs):
//   pub fn merge_apps(folders: Vec<InstalledApp>, indexed: Vec<InstalledApp>) -> Vec<InstalledApp>
// Folder entries come first, in their order. Then each Spotlight entry, in its order, unless its
// path is already listed, or it sits inside another .app bundle (helpers, login items, frameworks);
// an app in `<bundle>.app/Contents/Applications/` (Xcode's Instruments) is a real app and stays.
// ---------------------------------------------------------------------------

fn at(path: &str) -> InstalledApp {
    let name = path
        .rsplit('/')
        .next()
        .unwrap()
        .strip_suffix(".app")
        .unwrap()
        .to_string();
    InstalledApp {
        name,
        path: path.to_string(),
    }
}

fn paths(v: &[InstalledApp]) -> Vec<&str> {
    v.iter().map(|a| a.path.as_str()).collect()
}

#[test]
fn folder_apps_come_first_then_the_new_spotlight_apps_in_their_order() {
    let folders = vec![at("/Applications/Mail.app"), at("/Applications/Safari.app")];
    let indexed = vec![
        at("/Users/dev/code/Zed.app"),
        at("/Applications/Safari.app"),
        at("/Volumes/Tools/Arc.app"),
    ];
    let merged = merge_apps(folders, indexed);
    assert_eq!(
        paths(&merged),
        vec![
            "/Applications/Mail.app",
            "/Applications/Safari.app",
            "/Users/dev/code/Zed.app",
            "/Volumes/Tools/Arc.app",
        ]
    );
}

#[test]
fn a_path_listed_twice_is_listed_once() {
    let merged = merge_apps(
        vec![at("/Applications/Mail.app")],
        vec![
            at("/Applications/Mail.app"),
            at("/Users/dev/Zed.app"),
            at("/Users/dev/Zed.app"),
        ],
    );
    assert_eq!(
        paths(&merged),
        vec!["/Applications/Mail.app", "/Users/dev/Zed.app"]
    );
}

#[test]
fn apps_inside_other_bundles_are_skipped_except_contents_applications() {
    let merged = merge_apps(
        vec![],
        vec![
            at("/Applications/Foo.app/Contents/Library/LoginItems/FooHelper.app"),
            at("/Applications/Foo.app/Contents/Frameworks/Bar.framework/Versions/A/Baz.app"),
            at("/Applications/Xcode.app/Contents/Applications/Instruments.app"),
            at("/Applications/Xcode.app/Contents/Applications/Instruments.app/Contents/Helpers/Q.app"),
            at("/System/Library/CoreServices/Finder.app"),
        ],
    );
    assert_eq!(
        paths(&merged),
        vec![
            "/Applications/Xcode.app/Contents/Applications/Instruments.app",
            "/System/Library/CoreServices/Finder.app",
        ]
    );
}

#[test]
fn a_folder_that_merely_has_app_in_its_name_is_not_a_bundle() {
    let merged = merge_apps(vec![], vec![at("/Users/dev/My.app.backups/Tool.app")]);
    assert_eq!(paths(&merged), vec!["/Users/dev/My.app.backups/Tool.app"]);
}

#[test]
fn nothing_from_spotlight_leaves_the_folders_and_nothing_at_all_is_empty() {
    let folders = vec![
        at("/Applications/Mail.app"),
        at("/Applications/Calculator.app"),
    ];
    assert_eq!(merge_apps(folders.clone(), vec![]), folders);
    assert!(merge_apps(vec![], vec![]).is_empty());
}

#[test]
fn the_same_name_from_spotlight_never_outranks_the_folder_one() {
    // A build in a project folder named like the installed app: the folder app keeps the name.
    let merged = merge_apps(
        vec![at("/Applications/Forge Pro.app")],
        vec![at("/Users/dev/code/forge/build/Forge Pro.app")],
    );
    assert_eq!(
        match_app("forge pro", &merged, &[], &HashMap::new()).map(|a| a.path.as_str()),
        Some("/Applications/Forge Pro.app")
    );
}

#[test]
fn an_app_only_spotlight_knows_can_now_be_opened_by_name() {
    let merged = merge_apps(
        vec![at("/Applications/Mail.app")],
        vec![at("/Users/dev/code/Frobnicator.app")],
    );
    assert_eq!(
        open_argv("frobnicator", &merged, &[], &HashMap::new()),
        vec![
            "-a".to_string(),
            "/Users/dev/code/Frobnicator.app".to_string()
        ]
    );
}

// ---------------------------------------------------------------------------
// `parse_mdls_date`.
// `mdls -raw -name kMDItemLastUsedDate` prints "2024-01-31 18:30:12 +0000" (the UTC offset of the date's own zone), or
// "(null)" for an app Spotlight has never seen used. Contract: seconds since the Unix epoch as an `f64`, `None` for
// "(null)" and for anything that is not that shape.
// ---------------------------------------------------------------------------

#[test]
fn an_mdls_date_is_seconds_since_the_epoch() {
    assert_eq!(
        parse_mdls_date("2026-12-16 18:30:12 +0000"),
        Some(1_797_445_812.0)
    );
    assert_eq!(parse_mdls_date("1970-01-01 00:00:00 +0000"), Some(0.0));
    // `mdls -raw` ends its output with a line break (or none), and a stray space must not matter.
    assert_eq!(
        parse_mdls_date("2026-12-16 18:30:12 +0000\n"),
        Some(1_797_445_812.0)
    );
    assert_eq!(
        parse_mdls_date("  2026-12-16 18:30:12 +0000  "),
        Some(1_797_445_812.0)
    );
    // Before the epoch is a negative number, not a failure.
    assert_eq!(parse_mdls_date("1969-12-31 23:59:59 +0000"), Some(-1.0));
}

#[test]
fn an_mdls_null_and_anything_else_that_is_not_a_date_is_none() {
    for s in [
        "(null)",
        "(null)\n",
        "",
        "   ",
        "garbage",
        "2026-12-16",
        "2026-12-16 18:30:12",
        "18:30:12 +0000",
        "2026-12-16 18:30 +0000",
        "2026-13-01 00:00:00 +0000",
        "2026-00-10 00:00:00 +0000",
        "2026-12-00 00:00:00 +0000",
        "2026-12-16 18:30:12 0000",
        "2026-12-16 18:30:12 +00",
        "2026-12-16 18:30:12 *0000",
        "2026-12-xx 18:30:12 +0000",
        "2026/12/16 18:30:12 +0000",
    ] {
        assert_eq!(parse_mdls_date(s), None, "{s:?}");
    }
}

#[test]
fn an_mdls_negative_and_half_hour_offsets_move_the_instant_the_right_way() {
    // 18:30:12 at UTC-5 is 23:30:12 UTC: later than the same wall clock at UTC; at UTC+5:30 it is 13:00:12 UTC: earlier.
    assert_eq!(
        parse_mdls_date("2026-12-16 18:30:12 -0500"),
        Some(1_797_463_812.0)
    );
    assert_eq!(
        parse_mdls_date("2026-12-16 18:30:12 +0530"),
        Some(1_797_426_012.0)
    );
    // A zone that crosses midnight and the new year.
    assert_eq!(
        parse_mdls_date("2027-01-01 00:30:00 +0100"),
        Some(1_798_759_800.0)
    );
    assert_eq!(
        parse_mdls_date("2026-12-31 18:30:00 -0500"),
        Some(1_798_759_800.0)
    );
}

#[test]
fn an_mdls_leap_day_is_a_real_day() {
    // 2024 and 2000 are leap years: Feb 29 exists, and Mar 1 is exactly one day after it.
    assert_eq!(
        parse_mdls_date("2024-02-29 12:00:00 +0000"),
        Some(1_709_208_000.0)
    );
    assert_eq!(
        parse_mdls_date("2024-03-01 12:00:00 +0000"),
        Some(1_709_208_000.0 + 86_400.0)
    );
    assert_eq!(
        parse_mdls_date("2000-02-29 00:00:00 +0000"),
        Some(951_782_400.0)
    );
    assert_eq!(
        parse_mdls_date("2000-03-01 00:00:00 +0000"),
        Some(951_782_400.0 + 86_400.0)
    );
    // Not leap years: Feb 28 to Mar 1 is one day (2023), and the leap year before it had two.
    let d = |s: &str| parse_mdls_date(s).unwrap();
    assert_eq!(
        d("2023-03-01 00:00:00 +0000") - d("2023-02-28 00:00:00 +0000"),
        86_400.0
    );
    assert_eq!(
        d("2024-03-01 00:00:00 +0000") - d("2024-02-28 00:00:00 +0000"),
        2.0 * 86_400.0
    );
    assert_eq!(
        d("1900-03-01 00:00:00 +0000") - d("1900-02-28 00:00:00 +0000"),
        86_400.0
    );
}

#[test]
fn only_the_whole_name_names_an_app() {
    for (said, name) in [
        ("Notes", "Notes"),
        ("the notes app", "Notes"),
        ("text edit,", "TextEdit"),
        ("System Settings", "System Settings"),
    ] {
        assert!(names_app(said, name), "{said} / {name}");
    }
    for (said, name) in [
        ("message", "Messages"),
        ("photo", "Photo Booth"),
        ("chrome", "Google Chrome"),
        ("Notes settings", "Notes"),
        ("note", "Notes"),
        ("", "Notes"),
        ("...", "..."),
    ] {
        assert!(!names_app(said, name), "{said} / {name}");
    }
}

#[test]
fn a_name_without_its_makers_opens_the_one_app_it_can_mean() {
    let apps = |names: &[&str]| -> Vec<InstalledApp> {
        let app = |n: &&str| InstalledApp {
            name: n.to_string(),
            path: format!("/Applications/{n}.app"),
        };
        names.iter().map(app).collect()
    };
    let installed = apps(&[
        "Adobe Acrobat",
        "Adobe Express",
        "Google Chrome",
        "Messages",
        "Microsoft Excel",
        "Microsoft Express",
        "Microsoft Word",
        "Notes",
        "System Settings",
        "Visual Studio Code",
        // The same app in the user's own folder.
        "Google Chrome",
    ]);
    for (said, article, app) in [
        ("Chrome", false, Some("Google Chrome")),
        ("word", false, Some("Microsoft Word")),
        ("excel", false, Some("Microsoft Excel")),
        ("acrobat", false, Some("Adobe Acrobat")),
        ("Microsoft Word", false, Some("Microsoft Word")),
        ("google chrome", true, Some("Google Chrome")),
        ("notes", true, Some("Notes")),
        ("word", true, None),
        ("chrome", true, None),
        // One of two.
        ("express", false, None),
        ("settings", false, None),
        ("code", false, None),
        ("message", false, None),
        ("google", false, None),
        ("words", false, None),
        ("", false, None),
    ] {
        assert_eq!(early_app(said, article, &installed), app, "{said}");
    }
    let both = apps(&["Microsoft Word", "Word"]);
    assert_eq!(early_app("word", false, &both), Some("Word"));
    assert_eq!(early_app("word", true, &both), Some("Word"));
}

mod mdls_roundtrip {
    use super::*;
    use proptest::prelude::*;

    /// The civil time of `epoch + offset` according to the C library, which knows nothing of `parse_mdls_date`.
    fn mdls_text(epoch: i64, offset_min: i64) -> String {
        let local = (epoch + offset_min * 60) as libc::time_t;
        // SAFETY: `gmtime_r` writes only into `tm`, which outlives the call.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        assert!(!unsafe { libc::gmtime_r(&local, &mut tm) }.is_null());
        let sign = if offset_min < 0 { '-' } else { '+' };
        let o = offset_min.abs();
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {sign}{:02}{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
            o / 60,
            o % 60
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..ProptestConfig::default() })]

        /// Any instant from 1970 to 2100, written in any zone of 15-minute steps from UTC-14 to UTC+14 the way
        /// `mdls` writes it, reads back as that instant.
        #[test]
        fn a_formatted_instant_reads_back_to_the_second(
            epoch in 0i64..4_102_444_800,
            quarter_hours in -56i64..=56,
        ) {
            let text = mdls_text(epoch, quarter_hours * 15);
            prop_assert_eq!(parse_mdls_date(&text), Some(epoch as f64), "{}", text);
        }

        /// Whatever the text, it never panics, and a number it gives is a finite one.
        #[test]
        fn any_text_is_none_or_a_finite_number(s in "\\PC{0,40}") {
            if let Some(t) = parse_mdls_date(&s) {
                prop_assert!(t.is_finite());
            }
        }
    }
}

// ---- links

#[test]
fn a_link_opens_in_the_browser_in_front_else_in_the_default_one() {
    let url = "https://example.com/a?b=c";
    for browser in ["com.google.Chrome", "com.apple.Safari"] {
        assert_eq!(link_argv(url, Some(browser)), ["-b", browser, url]);
    }
    for front in [Some("com.apple.TextEdit"), Some(""), None] {
        assert_eq!(link_argv(url, front), [url], "{front:?}");
    }
}

#[test]
fn a_page_installed_as_an_app_is_no_browser_for_a_link() {
    let url = "https://example.com/";
    for app in [
        "com.google.Chrome.app.fmgjjmmmlfnkbppncabfkddbjimcfncm",
        "com.microsoft.edgemac.app.fmgjjmmmlfnkbppncabfkddbjimcfncm",
        "com.apple.Safari.WebApp.0B1C2D3E-0000-0000-0000-000000000000",
    ] {
        assert_eq!(link_argv(url, Some(app)), [url], "{app}");
    }
    let beta = "com.google.Chrome.beta";
    assert_eq!(link_argv(url, Some(beta)), ["-b", beta, url]);
}

#[test]
fn a_link_asked_for_in_atlas_opens_in_the_browser_the_request_aims_at() {
    let app = |pid: i32, bundle: &str| AppRef {
        pid,
        bundle_id: bundle.into(),
        name: String::new(),
    };
    let (own, chrome) = (app(OWN, "io.github.xyrod6.atlas"), "com.google.Chrome");
    let safari = app(20, "com.apple.Safari");
    let url = "https://example.com/";
    let opens = |front: Option<&AppRef>, aimed: &str| link_argv(url, link_app(front, OWN, aimed));
    assert_eq!(opens(Some(&own), chrome), ["-b", chrome, url]);
    // Aimed at an app that is no browser, or (a spoken request) at Atlas itself.
    assert_eq!(opens(Some(&own), "com.apple.TextEdit"), [url]);
    assert_eq!(opens(Some(&own), &own.bundle_id), [url]);
    // Any other app in front decides by itself.
    assert_eq!(
        opens(Some(&safari), chrome),
        ["-b", "com.apple.Safari", url]
    );
    assert_eq!(opens(Some(&app(21, "com.apple.TextEdit")), chrome), [url]);
    assert_eq!(opens(None, chrome), [url]);
}
