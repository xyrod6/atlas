//! Atlas: say what you want done on your Mac, and it is done. `atlas` is the engine; the rest is the app around it.

#[cfg(all(feature = "dev-tools", not(debug_assertions)))]
compile_error!("`dev-tools` lets requests be typed. It is for development builds only.");

mod app;
pub mod atlas;
mod beside;
mod ear;
mod programs;
mod provider;
mod shell;
mod shortcut;
mod support;
mod voice;

pub fn run() {
    let app = tauri::Builder::default()
        .plugin(shell::shortcut_plugin())
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            atlas::commands::atlas_status,
            atlas::commands::atlas_set_enabled,
            atlas::commands::atlas_confirm_respond,
            atlas::commands::atlas_stop,
            atlas::commands::atlas_reset,
            atlas::commands::atlas_policy_get,
            atlas::commands::atlas_policy_set,
            atlas::commands::atlas_settings_get,
            atlas::commands::atlas_settings_set,
            atlas::commands::atlas_planner_get,
            atlas::commands::atlas_planner_set,
            atlas::commands::atlas_hud_set_mode,
            atlas::commands::atlas_hud_pill,
            atlas::commands::atlas_hud_drag,
            atlas::commands::atlas_hud_reset,
            atlas::commands::atlas_highlight_hide,
            atlas::commands::atlas_scene_hide,
            atlas::commands::atlas_scene_layout,
            atlas::commands::atlas_permissions,
            atlas::commands::screen_check,
            beside::window_beside_settings,
            atlas::commands::atlas_open_privacy,
            #[cfg(feature = "dev-tools")]
            atlas::commands::atlas_command,
            app::app_info,
            app::app_credits,
            app::licenses_open,
            app::onboarding_set,
            app::claude_probe,
            app::codex_probe,
            app::provider_get,
            app::provider_set,
            app::provider_key_set,
            app::provider_key_clear,
            app::planner_test,
            app::model_status,
            app::model_install,
            app::model_cancel,
            app::model_remove,
            app::voice_status,
            app::voice_install,
            app::voice_cancel,
            app::voice_remove,
            app::voice_set,
            app::voice_mic_request,
            app::voice_test,
            app::logs_open,
            app::model_log_open,
            app::voice_log_open,
            app::apps_list,
            app::data_clear_logs,
        ])
        .setup(|app| {
            #[cfg(feature = "dev-tools")]
            tauri::Manager::add_capability(
                app,
                include_str!("../capabilities/dev/dev-tools.json"),
            )?;
            shell::set_up(app)
        })
        .on_window_event(shell::on_window_event)
        .build(tauri::generate_context!())
        .expect("Atlas could not start");
    app.run(shell::on_run_event);
}

#[cfg(test)]
mod tests {
    /// The commands that this build lets any window call (build.rs); what is not among them is refused.
    fn commands() -> Vec<&'static str> {
        env!("ATLAS_COMMANDS").split(' ').collect()
    }

    fn handler() -> &'static str {
        let source = include_str!("lib.rs");
        let list = source.split("generate_handler![").nth(1).unwrap();
        list.split("])").next().unwrap()
    }

    #[test]
    fn requests_can_be_typed_only_in_a_build_with_dev_tools() {
        assert_eq!(
            commands().contains(&"atlas_command"),
            cfg!(feature = "dev-tools")
        );
        let (before, _) = handler()
            .split_once("atlas::commands::atlas_command")
            .unwrap();
        assert!(before
            .trim_end()
            .ends_with("#[cfg(feature = \"dev-tools\")]"));
        let toml = include_str!("../Cargo.toml");
        assert!(!toml.contains("default = ["), "no feature is on by itself");
        for c in [
            include_str!("../capabilities/main.json"),
            include_str!("../capabilities/atlas-overlay.json"),
            include_str!("../capabilities/atlas-pill.json"),
        ] {
            assert!(!c.contains("allow-atlas-command"));
        }
    }

    #[test]
    fn every_command_is_listed_so_that_no_window_has_more_than_its_capability() {
        let mut listed = commands();
        let mut handled: Vec<&str> = handler()
            .lines()
            .filter_map(|l| l.trim().strip_suffix(',')?.rsplit("::").next())
            .filter(|c| cfg!(feature = "dev-tools") || *c != "atlas_command")
            .collect();
        listed.sort_unstable();
        handled.sort_unstable();
        assert_eq!(listed, handled);
    }

    /// The main window may open the pages of its own list (src/lib/links.ts) in the browser, and nothing else.
    #[test]
    fn only_the_listed_web_pages_can_be_opened() {
        let c: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/main.json")).unwrap();
        let opener: Vec<_> = c["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p.to_string().contains("opener"))
            .collect();
        assert_eq!(opener.len(), 1);
        assert_eq!(opener[0]["identifier"], "opener:allow-open-url");
        let mut allowed: Vec<&str> = opener[0]["allow"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["url"].as_str().unwrap())
            .collect();
        let mut listed: Vec<&str> = include_str!("../../src/lib/links.ts")
            .split('"')
            .filter(|t| t.starts_with("https://"))
            .collect();
        allowed.sort_unstable();
        listed.sort_unstable();
        assert_eq!(allowed, listed);
        assert!(!allowed.iter().any(|u| u.contains(['*', '?', '['])));
    }

    #[test]
    fn overlay_windows_can_ask_for_nothing_answer_nothing_and_change_no_setting() {
        let c: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/atlas-overlay.json")).unwrap();
        for p in c["permissions"].as_array().unwrap() {
            let p = p.as_str().unwrap();
            let fine = p == "core:event:allow-listen"
                || p == "core:event:allow-unlisten"
                || p.starts_with("allow-atlas-hud-")
                || [
                    "allow-atlas-status",
                    "allow-atlas-highlight-hide",
                    "allow-atlas-scene-hide",
                    "allow-atlas-scene-layout",
                ]
                .contains(&p);
            assert!(fine, "{p}");
        }
    }

    #[test]
    fn of_the_windows_over_other_apps_only_the_pill_can_switch_atlas_off_and_on() {
        let c: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/atlas-pill.json")).unwrap();
        assert_eq!(c["windows"], serde_json::json!(["atlas-hud"]));
        assert_eq!(
            c["permissions"],
            serde_json::json!(["allow-atlas-set-enabled"])
        );
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            conf["app"]["security"]["capabilities"],
            serde_json::json!(["main", "atlas-overlay", "atlas-pill"])
        );
    }
}
