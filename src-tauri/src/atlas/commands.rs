//! What the windows may ask of the engine, as plain functions over `AtlasHandle` with thin `#[tauri::command]`
//! wrappers at the end. `capabilities/` decides which window may call which command.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tauri::{Emitter, Manager, State};

use super::confirm::ConfirmAnswer;
use super::executor::UiEmitter;
use super::model::Rect;
use super::overlay::{is_scene, layout_payload, route_ui_event, HudMode, OverlayHost, HUD_SIZE};
use super::plan::backend::{
    load_local_url, load_planner_effort, load_planner_setting, set_planner_setting,
};
use super::runtime::Input;
use super::safety::AppPolicy;
use super::settings::{self, AtlasSettings};
use super::speech::MAX_TEXT_BYTES;
use super::{AtlasHandle, AtlasStatus, Availability};
use crate::voice::{Microphone, Voice};

pub fn status(h: &AtlasHandle) -> AtlasStatus {
    h.status()
}

pub fn set_enabled(h: &AtlasHandle, on: bool) -> AtlasStatus {
    if on {
        h.start();
    } else {
        h.shutdown();
    }
    h.status()
}

pub fn command(h: &AtlasHandle, text: &str) -> Result<(), String> {
    if !h.is_running() {
        return Err("Atlas is not running".to_string());
    }
    let text = text.trim();
    if text.is_empty() {
        return Err("empty command".to_string());
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(format!("command is longer than {MAX_TEXT_BYTES} bytes"));
    }
    if h.send(Input::Text(text.to_string())) {
        Ok(())
    } else {
        // Shut down between the check and the send.
        Err("Atlas is not running".to_string())
    }
}

pub fn confirm_respond(h: &AtlasHandle, req_id: &str, decision: &str) -> bool {
    let Some(answer) = ConfirmAnswer::parse(decision) else {
        return false;
    };
    if !h.pending_confirms().iter().any(|id| id == req_id) {
        return false;
    }
    h.send(Input::Confirm {
        req: req_id.to_string(),
        answer,
    })
}

pub fn stop(h: &AtlasHandle) {
    h.stop();
}

pub fn reset(h: &AtlasHandle) {
    h.send(Input::Reset);
}

pub fn policy_get(h: &AtlasHandle) -> Result<AppPolicy, String> {
    h.policy()
}

pub fn policy_set(h: &AtlasHandle, bundle_id: &str, status: &str) -> Result<AppPolicy, String> {
    let bundle_id = bundle_id.trim();
    if bundle_id.is_empty() {
        return Err("empty bundle id".to_string());
    }
    let mut policy = h.policy()?;
    match status {
        "allow" => policy.allow(bundle_id),
        "deny" => policy.deny(bundle_id),
        "ask" => {
            policy.allow.remove(bundle_id);
            policy.deny.remove(bundle_id);
        }
        other => {
            return Err(format!(
                "unknown status {other:?} (expected allow, deny or ask)"
            ))
        }
    }
    h.set_policy(policy.clone())?;
    Ok(policy)
}

pub fn settings_get(dir: &Path) -> AtlasSettings {
    settings::load(dir)
}

/// `patch` is a JSON object of the keys to change. An `Err` changes nothing; works with Atlas off.
pub fn settings_set(h: &AtlasHandle, dir: &Path, patch: &str) -> Result<AtlasSettings, String> {
    let applied = settings::apply_patch(dir, patch)?;
    h.apply_settings(applied);
    Ok(applied)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PlannerSetting {
    pub planner: String,
    pub effort: String,
    /// The last chosen local model address, also while another planner is in force.
    pub local_url: Option<String>,
}

pub fn planner_get(dir: &Path) -> PlannerSetting {
    PlannerSetting {
        planner: load_planner_setting(dir),
        effort: load_planner_effort(dir),
        local_url: load_local_url(dir),
    }
}

/// A refusal changes nothing.
pub fn planner_set(
    dir: &Path,
    planner: &str,
    local_url: Option<&str>,
    effort: Option<&str>,
) -> Result<PlannerSetting, String> {
    set_planner_setting(dir, planner, local_url, effort)?;
    Ok(planner_get(dir))
}

pub fn hud_set_mode(host: &dyn OverlayHost, mode: &str) -> Result<(), String> {
    let mode = HudMode::parse(mode).ok_or_else(|| {
        format!("unknown HUD mode {mode:?} (expected hidden, passive or interactive)")
    })?;
    host.hud(mode);
    Ok(())
}

pub fn highlight_hide(host: &dyn OverlayHost) {
    host.highlight_hide();
}

/// A newer outline than `shown` stays.
pub fn highlight_hide_shown(host: &dyn OverlayHost, shown: Option<u64>) {
    match shown {
        Some(n) => host.highlight_hide_shown(n),
        None => highlight_hide(host),
    }
}

pub fn scene_hide(host: &dyn OverlayHost, idx: usize) {
    host.scene_hide(idx);
}

/// Windows shown again since `shown` stay.
pub fn scene_hide_shown(host: &dyn OverlayHost, idx: usize, shown: Option<u64>) {
    match shown {
        Some(n) => host.scene_hide_shown(idx, n),
        None => scene_hide(host, idx),
    }
}

/// Carries `shown`, so a page that just began to listen can hide a window put up for an event it missed.
pub fn scene_layout(host: &dyn OverlayHost) -> Option<serde_json::Value> {
    host.scene_layout().map(|l| layout_payload(&l))
}

/// Only a finite, non-empty rect inside the HUD box reaches the host.
pub fn hud_pill(host: &dyn OverlayHost, x: f64, y: f64, w: f64, h: f64) {
    let valid = [x, y, w, h].iter().all(|v| v.is_finite())
        && w > 0.0
        && h > 0.0
        && x >= 0.0
        && y >= 0.0
        && x + w <= HUD_SIZE.0
        && y + h <= HUD_SIZE.1;
    // One log line per run of rejected reports: the page re-reports on every resize.
    static LAST_ACCEPTED: AtomicBool = AtomicBool::new(true);
    if valid {
        LAST_ACCEPTED.store(true, Ordering::Relaxed);
        host.hud_pill(&Rect { x, y, w, h });
    } else if LAST_ACCEPTED.swap(false, Ordering::Relaxed) {
        super::logfile::line("[atlas-overlay] hud pill rect rejected");
    }
}

pub fn hud_drag(host: &dyn OverlayHost) {
    host.hud_drag();
}

/// Puts the pill back at the bottom centre, also with Atlas off.
pub fn hud_reset(host: &dyn OverlayHost) {
    host.hud_reset();
}

/// `Stopped` leaves the pill so Atlas can be switched on there. Running sets the pill passive here: `activate`
/// alone leaves a re-activated window at alpha 0, and the page does not ask again.
pub fn sync_overlay(host: &dyn OverlayHost, status: &AtlasStatus) {
    match status.availability {
        Availability::Running => {
            host.activate();
            host.hud(HudMode::Passive);
        }
        Availability::Stopped => host.switched_off(),
        _ => host.deactivate(),
    }
}

/// For the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// Home or the settings.
    Window,
    Pill,
    MenuBar,
    /// The app started, and the setup was done before.
    Launch,
    Setup,
}

pub fn set_enabled_synced(
    h: &AtlasHandle,
    host: &dyn OverlayHost,
    on: bool,
    by: By,
) -> AtlasStatus {
    // Window, pill and menu bar can race: the windows must not end up showing the other state.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _held = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let was = h.status().availability;
    let st = set_enabled(h, on);
    if st.availability != was {
        super::logfile::line(&format!(
            "[atlas] switched {} by={by:?} now={:?}",
            if on { "on" } else { "off" },
            st.availability
        ));
    }
    sync_overlay(host, &st);
    st
}

pub struct Overlays(pub Arc<dyn OverlayHost>);

pub struct TauriEmitter {
    app: tauri::AppHandle,
    host: Arc<dyn OverlayHost>,
}

impl TauriEmitter {
    pub fn new(app: tauri::AppHandle, host: Arc<dyn OverlayHost>) -> TauriEmitter {
        TauriEmitter { app, host }
    }
}

impl UiEmitter for TauriEmitter {
    fn emit(&self, event: &str, payload: serde_json::Value) {
        let Some(payload) = route_ui_event(&*self.host, event, payload) else {
            return;
        };
        // A question that the bubble cannot show, or not whole, is read and approved in the main window.
        let alone = self.host.held_back() && is_scene(event);
        let in_window = payload["in_window"] == true || (alone && payload["type"] == "confirm");
        let sent = if alone {
            // The held-back windows' pages would draw it when they come up.
            self.app.emit_to(crate::shell::MAIN, event, payload)
        } else {
            self.app.emit(event, payload)
        };
        if let Err(e) = sent {
            crate::atlas::logfile::line(&format!("[atlas] emit {event} failed: {e}"));
        }
        if in_window {
            let app = self.app.clone();
            let _ = (self.app).run_on_main_thread(move || crate::shell::show_main(&app));
        }
    }
}

#[tauri::command]
pub fn atlas_status(h: State<'_, AtlasHandle>) -> AtlasStatus {
    status(&h)
}

// `async` keeps the command off the main thread: a shutdown joins the executor for up to a second.
#[tauri::command(async)]
pub fn atlas_set_enabled(window: tauri::WebviewWindow, on: bool) -> AtlasStatus {
    let by = match window.label() {
        crate::shell::MAIN => By::Window,
        _ => By::Pill,
    };
    crate::shell::switch(window.app_handle(), on, by)
}

#[tauri::command]
pub fn atlas_hud_set_mode(overlays: State<'_, Overlays>, mode: String) -> Result<(), String> {
    hud_set_mode(&*overlays.0, &mode)
}

#[tauri::command]
pub fn atlas_highlight_hide(overlays: State<'_, Overlays>, shown: Option<u64>) {
    highlight_hide_shown(&*overlays.0, shown);
}

#[tauri::command]
pub fn atlas_scene_hide(overlays: State<'_, Overlays>, idx: usize, shown: Option<u64>) {
    scene_hide_shown(&*overlays.0, idx, shown);
}

#[tauri::command]
pub fn atlas_scene_layout(overlays: State<'_, Overlays>) -> Option<serde_json::Value> {
    scene_layout(&*overlays.0)
}

#[tauri::command]
pub fn atlas_hud_pill(overlays: State<'_, Overlays>, x: f64, y: f64, w: f64, h: f64) {
    hud_pill(&*overlays.0, x, y, w, h);
}

#[tauri::command]
pub fn atlas_hud_drag(overlays: State<'_, Overlays>) {
    hud_drag(&*overlays.0);
}

#[tauri::command]
pub fn atlas_hud_reset(overlays: State<'_, Overlays>) {
    hud_reset(&*overlays.0);
}

/// For tests by hand: in a normal build the voice is the only way to ask.
#[cfg(feature = "dev-tools")]
#[tauri::command]
pub fn atlas_command(h: State<'_, AtlasHandle>, text: String) -> Result<(), String> {
    command(&h, &text)
}

#[tauri::command]
pub fn atlas_confirm_respond(h: State<'_, AtlasHandle>, req_id: String, decision: String) -> bool {
    confirm_respond(&h, &req_id, &decision)
}

#[tauri::command]
pub fn atlas_stop(h: State<'_, AtlasHandle>) {
    stop(&h);
}

#[tauri::command]
pub fn atlas_reset(h: State<'_, AtlasHandle>) {
    reset(&h);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Permissions {
    pub accessibility: bool,
    pub screen_recording: bool,
    pub microphone: bool,
}

pub fn privacy_url(pane: &str) -> Option<&'static str> {
    match pane {
        "accessibility" => {
            Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        }
        "screen_recording" => {
            Some("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
        }
        "microphone" => {
            Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone")
        }
        _ => None,
    }
}

pub fn open_privacy(
    pane: &str,
    open: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    let url = privacy_url(pane).ok_or_else(|| "unknown privacy pane".to_string())?;
    open(url)
}

#[tauri::command(async)]
pub fn atlas_permissions(voice: State<'_, std::sync::Arc<Voice>>) -> Permissions {
    Permissions {
        accessibility: super::mac::platform::trusted(),
        screen_recording: super::mac::capture::has_permission(),
        microphone: voice.microphone() == Microphone::Granted,
    }
}

/// For the setup: macOS asks the person about the first screen picture, so wait up to two minutes.
#[tauri::command(async)]
pub fn screen_check() -> super::mac::capture::ScreenCheck {
    super::mac::capture::check()
}

#[tauri::command(async)]
pub fn atlas_open_privacy(pane: String) -> Result<(), String> {
    open_privacy(&pane, |url| {
        std::process::Command::new("/usr/bin/open")
            .arg(url)
            .spawn()
            .map(|mut child| {
                // Reaped off-thread so no zombie is left.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            })
            .map_err(|e| format!("cannot open System Settings: {e}"))
    })
}

fn data_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map_err(|e| format!("cannot find the app data folder: {e}"))
}

#[tauri::command]
pub fn atlas_settings_get(app: tauri::AppHandle) -> Result<AtlasSettings, String> {
    Ok(settings_get(&data_dir(&app)?))
}

#[tauri::command]
pub fn atlas_settings_set(
    app: tauri::AppHandle,
    h: State<'_, AtlasHandle>,
    patch: serde_json::Value,
) -> Result<AtlasSettings, String> {
    settings_set(&h, &data_dir(&app)?, &patch.to_string())
}

#[tauri::command]
pub fn atlas_planner_get(app: tauri::AppHandle) -> Result<PlannerSetting, String> {
    Ok(planner_get(&data_dir(&app)?))
}

#[tauri::command]
pub fn atlas_planner_set(
    app: tauri::AppHandle,
    planner: String,
    local_url: Option<String>,
    effort: Option<String>,
) -> Result<PlannerSetting, String> {
    planner_set(
        &data_dir(&app)?,
        &planner,
        local_url.as_deref(),
        effort.as_deref(),
    )
}

#[tauri::command]
pub fn atlas_policy_get(h: State<'_, AtlasHandle>) -> Result<AppPolicy, String> {
    policy_get(&h)
}

#[tauri::command]
pub fn atlas_policy_set(
    h: State<'_, AtlasHandle>,
    bundle_id: String,
    status: String,
) -> Result<AppPolicy, String> {
    policy_set(&h, &bundle_id, &status)
}
