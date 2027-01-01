//! The app around the engine: the window, the menu bar icon, the shortcut, and what goes on between them.

use std::path::Path;
use std::sync::{Arc, Mutex};

use atlas_install::{huggingface, Installer};
use tauri::image::Image;
use tauri::menu::{MenuBuilder, MenuItem, MenuItemBuilder};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{ActivationPolicy, AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

use crate::app;
use crate::atlas::commands::{self, By, Overlays, TauriEmitter};
use crate::atlas::executor::{FilePolicyStore, LoopConfig, SystemClock, UiEmitter};
use crate::atlas::mac::platform::trusted;
use crate::atlas::mac::session::nobody_is_here;
use crate::atlas::overlay::{OverlayHost, WhenReady};
use crate::atlas::plan::{model_process, process};
use crate::atlas::runtime::{SayKind, UiEvent};
use crate::atlas::{default_overlay, default_platform_in, tap, trace};
use crate::atlas::{logfile, settings, AtlasHandle, AtlasStatus, Availability, HandleConfig};
use crate::ear::MacEar;
use crate::provider::{Keychain, Keys};
use crate::shortcut::Shortcut;
use crate::support::private_dir;
use crate::voice::{self, Away, Microphone, Told, Voice};

pub const MAIN: &str = "main";
const SPEECH_FOLDER: &str = "speech-model";

/// Shows the window with the setup, home and settings. While it is there Atlas has an icon in the Dock.
pub fn show_main(app: &AppHandle) {
    let _ = app.set_activation_policy(ActivationPolicy::Regular);
    let window = match app.get_webview_window(MAIN) {
        Some(w) => w,
        None => {
            let built = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App("index.html".into()))
                .title("Atlas")
                .inner_size(980.0, 700.0)
                .min_inner_size(760.0, 560.0)
                // No page but Atlas' own, whatever a link says.
                .on_navigation(is_own_page)
                .build();
            match built {
                Ok(w) => w,
                Err(e) => {
                    logfile::line(&format!("[atlas] the window could not be made: {e}"));
                    return;
                }
            }
        }
    };
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
}

fn is_own_page(url: &tauri::Url) -> bool {
    let dev = crate::support::dev_build() && url.host_str() == Some("localhost");
    url.scheme() == "tauri" || dev
}

/// The window is closed: it is only hidden, and Atlas goes on in the menu bar.
fn hide_main(window: &tauri::Window) {
    let _ = window.hide();
    let app = window.app_handle();
    crate::beside::put_back(app);
    let _ = app.set_activation_policy(ActivationPolicy::Accessory);
    // A test needs somebody who looks at it.
    let _ = app.state::<Arc<Voice>>().test(false);
}

/// The entry of the menu bar that switches Atlas off and on, and the icon that shows which it is.
struct MenuBar {
    icon: TrayIcon,
    switch: MenuItem<tauri::Wry>,
    /// What both show now. The entry does what it says, whatever happened meanwhile.
    on: Mutex<bool>,
}

const ICON: Image<'static> = tauri::include_image!("icons/menu-bar.png");

/// What the menu bar says while Atlas is on, or off: the entry and the tooltip.
fn menu_words(on: bool) -> (&'static str, &'static str) {
    if on {
        ("Turn Atlas off", "Atlas")
    } else {
        ("Turn Atlas on", "Atlas is off")
    }
}

/// The icon while Atlas is off: faint, and struck through.
fn icon_off(on: &Image) -> Image<'static> {
    let (w, h) = (on.width() as i32, on.height() as i32);
    let mut pixels = on.rgba().to_vec();
    for (i, pixel) in pixels.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i as i32 % w, i as i32 / w);
        // How far from the line between the lower left and the upper right corner, in pixels across.
        let off = (x * h + y * w - w * h).abs() / h;
        pixel[3] = match off {
            0..=2 => 255,
            // So that the line stands out from what it crosses.
            3..=5 => 0,
            _ => pixel[3] / 5 * 2,
        };
    }
    Image::new_owned(pixels, on.width(), on.height())
}

impl MenuBar {
    /// Only on the main thread.
    fn show(&self, on: bool) {
        let mut shown = self.on.lock().unwrap_or_else(|e| e.into_inner());
        if *shown == on {
            return;
        }
        *shown = on;
        let (entry, tip) = menu_words(on);
        let icon = if on { ICON } else { icon_off(&ICON) };
        let _ = self.switch.set_text(entry);
        let _ = self.icon.set_icon_templated(Some(icon));
        let _ = self.icon.set_tooltip(Some(tip));
    }
}

/// The menu bar follows whether Atlas runs, whoever switched it and however it ended.
fn menu_follows(app: &AppHandle) {
    let to = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(menu) = to.try_state::<MenuBar>() {
            menu.show(to.state::<AtlasHandle>().is_running());
        }
    });
}

/// Switches Atlas on or off, for whoever asks. Not on the main thread: it waits for others that may need it. What
/// keeps Atlas from starting is for its window to say.
pub fn switch(app: &AppHandle, on: bool, by: By) -> AtlasStatus {
    let (handle, overlays) = (app.state::<AtlasHandle>(), app.state::<Overlays>());
    let status = commands::set_enabled_synced(&handle, &*overlays.0, on, by);
    menu_follows(app);
    let asked_elsewhere = matches!(by, By::Pill | By::MenuBar);
    if on && asked_elsewhere && status.availability != Availability::Running {
        let to = app.clone();
        let _ = app.run_on_main_thread(move || show_main(&to));
    }
    status
}

/// The entry of the menu bar was chosen.
fn switch_from_the_menu(app: &AppHandle) {
    let on = !*(app.state::<MenuBar>().on.lock()).unwrap_or_else(|e| e.into_inner());
    if on && !app::onboarding_done(&app.state::<app::DataDir>().0) {
        // The last page of the setup does it.
        return show_main(app);
    }
    let app = app.clone();
    std::thread::spawn(move || switch(&app, on, By::MenuBar));
}

fn menu_bar(app: &AppHandle) -> tauri::Result<()> {
    let item = |id: &str, text: &str| MenuItemBuilder::with_id(id, text).build(app);
    // Nothing runs yet.
    let (entry, tip) = menu_words(false);
    let switch = item("switch", entry)?;
    let menu = MenuBuilder::new(app)
        .item(&item("open", "Open Atlas")?)
        .item(&item("stop", "Stop")?)
        .item(&switch)
        .separator()
        .item(&item("quit", "Quit Atlas")?)
        .build()?;
    let icon = TrayIconBuilder::with_id("atlas")
        .icon_templated(icon_off(&ICON))
        .tooltip(tip)
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "stop" => commands::stop(&app.state::<AtlasHandle>()),
            "switch" => switch_from_the_menu(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    app.manage(MenuBar {
        icon,
        switch,
        on: Mutex::new(false),
    });
    Ok(())
}

/// Gives `new` to macOS in the place of `old`. When `new` is refused, `old` stays.
pub fn register(
    app: &AppHandle,
    old: Option<&Shortcut>,
    new: Option<&Shortcut>,
) -> Result<(), String> {
    let keys = app.global_shortcut();
    if let Some(new) = new.filter(|n| !keys.is_registered(n.to_string().as_str())) {
        keys.register(new.to_string().as_str())
            .map_err(|_| "Another app already uses this shortcut. Choose a different one.")?;
    }
    if let Some(old) = old.filter(|o| Some(*o) != new) {
        let _ = keys.unregister(old.to_string().as_str());
    }
    tap::set_ask_key(new);
    Ok(())
}

/// What the voice has to say goes to the windows.
fn tell_windows(app: &AppHandle, emitter: &TauriEmitter, overlay: &WhenReady, told: Told) {
    match told {
        Told::Status(s) => {
            let _ = app.emit("atlas://voice-model", s);
        }
        Told::Level { level, text } => {
            let level = serde_json::json!({"level": level, "text": text});
            let _ = app.emit_to(MAIN, "atlas://voice-level", level);
        }
        Told::Cannot(text) => {
            if app.state::<AtlasHandle>().is_running() && !overlay.held_back() {
                let say = UiEvent::Say {
                    text,
                    kind: SayKind::Error,
                };
                emitter.emit("atlas://say", say.to_json());
            } else {
                // The window is the only one that can show it.
                let set_up = app::onboarding_done(&app.state::<app::DataDir>().0);
                let say = UiEvent::Say {
                    text: why_not(text, set_up, &app.state::<AtlasHandle>().status()),
                    kind: SayKind::Error,
                };
                let app = app.clone();
                let _ = app.clone().run_on_main_thread(move || {
                    show_main(&app);
                    let _ = app.emit_to(MAIN, "atlas://say", say.to_json());
                });
            }
        }
    }
}

/// Why nobody takes a request while the engine does not run. `said` is the voice's own reason.
fn why_not(said: String, set_up: bool, status: &AtlasStatus) -> String {
    if said != voice::NOT_RUNNING {
        return said;
    }
    match (&status.reason, status.availability) {
        _ if !set_up => "Atlas starts when the setup is done.".into(),
        (Some(why), Availability::Failed) => {
            format!("Atlas could not start: {}.", why.trim_end_matches('.'))
        }
        (Some(why), _) => why.clone(),
        (None, Availability::Stopped) => {
            "Atlas is switched off. Turn it on in the menu bar or in its window.".into()
        }
        (None, _) => said,
    }
}

/// The speech model of `atlas-voice`, by its fingerprints.
fn speech_model(dir: &Path) -> Result<Installer, String> {
    use atlas_voice::model::{FILES, REPO, REVISION};
    let files = FILES.iter().map(|f| (f.name, f.size, f.sha256));
    let files = huggingface(REPO, REVISION, files);
    Installer::files(dir.join(SPEECH_FOLDER), REVISION, files)
}

pub fn set_up(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let app = app.handle().clone();
    let dir = app.path().app_data_dir()?;
    private_dir(&dir)?;
    private_dir(&app::logs_dir(&dir))?;
    logfile::install(&app::logs_dir(&dir));
    let told = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(at) = info.location() {
            logfile::line(&logfile::panic_line(at.file(), at.line()));
        }
        if crate::support::dev_build() {
            told(info);
        }
    }));
    trace::install();
    // A crash may have left a picture of the screen in one of these.
    process::sweep(&process::default_run_base());

    let voice = Voice::new(
        &dir,
        Arc::new(MacEar::default()),
        Box::new(speech_model(&dir)?),
    );
    let overlay = {
        let (dir, voice) = (dir.clone(), Arc::downgrade(&voice));
        Arc::new(WhenReady::new(default_overlay(app.clone()), move || {
            app::onboarding_done(&dir)
                && trusted()
                && voice
                    .upgrade()
                    .is_some_and(|v| v.microphone() == Microphone::Granted)
        }))
    };
    let (to, emitter) = (app.clone(), TauriEmitter::new(app.clone(), overlay.clone()));
    let shown = overlay.clone();
    voice.on_change(Arc::new(move |told| {
        tell_windows(&to, &emitter, &shown, told)
    }));
    let v = Arc::downgrade(&voice);
    voice.model.on_change(Arc::new(move |_| {
        if let Some(v) = v.upgrade() {
            v.tell_status();
        }
    }));

    let fast = Installer::small_model(model_process::folder(&dir));
    let to = app.clone();
    fast.on_change(Arc::new(move |s| {
        let _ = to.emit("atlas://model", s);
    }));

    let handle = AtlasHandle::new(HandleConfig {
        platform: default_platform_in(dir.clone(), voice.clone()),
        store: Box::new(FilePolicyStore::new(&dir)),
        ui: Arc::new(TauriEmitter::new(app.clone(), overlay.clone())),
        clock: Arc::new(SystemClock),
        own_pid: std::process::id() as i32,
        loop_cfg: LoopConfig {
            idle_wait: std::time::Duration::from_millis(10),
            tick_every_ms: 100,
        },
    })
    .acting_while_spoken_to(dir.clone());
    handle.apply_settings(settings::load(&dir));

    let shortcut = voice.shortcut();
    app.manage(app::DataDir(dir));
    app.manage(app::FastModelInstaller(fast));
    app.manage::<Keys>(Arc::new(Keychain));
    app.manage(Overlays(overlay.clone()));
    close_when_the_mac_sleeps(&voice);
    keep_listening(&app, &voice, overlay)?;
    app.manage(voice);
    app.manage(handle);

    if let Err(why) = register(&app, None, shortcut.as_ref()) {
        logfile::line(&format!("[atlas] {why}"));
    }
    menu_bar(&app)?;
    show_main(&app);
    app::start_if_set_up(&app);
    Ok(())
}

/// The plugin that hears the shortcut, also while another app is in front.
pub fn shortcut_plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri_plugin_global_shortcut::Builder::new()
        .with_handler(|app, _, event| {
            let voice = app.state::<Arc<Voice>>().inner().clone();
            voice.shortcut_pressed(event.state() == ShortcutState::Pressed);
        })
        .build()
}

pub fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        if window.label() == MAIN {
            api.prevent_close();
            hide_main(window);
        }
    }
}

/// Nobody talks to a Mac that sleeps, whose screen is off, or that another user has taken over.
fn close_when_the_mac_sleeps(voice: &Arc<Voice>) {
    use objc2_app_kit::{
        NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidSleepNotification,
        NSWorkspaceScreensDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification,
        NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillSleepNotification,
    };
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: reading AppKit string constants. Each block holds only a `Weak<Voice>`, which is Send + Sync, and the
    // center keeps its own copy of it. None is ever taken back: they are for as long as the app runs.
    unsafe {
        for (name, why, on) in [
            (NSWorkspaceWillSleepNotification, Away::Asleep, true),
            (NSWorkspaceDidWakeNotification, Away::Asleep, false),
            (
                NSWorkspaceScreensDidSleepNotification,
                Away::ScreenOff,
                true,
            ),
            (
                NSWorkspaceScreensDidWakeNotification,
                Away::ScreenOff,
                false,
            ),
            (
                NSWorkspaceSessionDidResignActiveNotification,
                Away::OtherUser,
                true,
            ),
            (
                NSWorkspaceSessionDidBecomeActiveNotification,
                Away::OtherUser,
                false,
            ),
        ] {
            let voice = Arc::downgrade(voice);
            let told = block2::RcBlock::new(move |_| {
                if let Some(voice) = voice.upgrade() {
                    voice.away(why, on);
                }
            });
            center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &told);
        }
    }
}

/// Looks every second whether the microphone should be open by itself (`Voice::keep_listening`), and ends what Atlas is
/// doing when the screen gets locked: it must not go on after the next person has unlocked it. Also whether the windows
/// over the other apps may be there (`WhenReady`).
fn keep_listening(
    app: &AppHandle,
    voice: &Arc<Voice>,
    overlay: Arc<WhenReady>,
) -> std::io::Result<()> {
    voice.locked_by(Arc::new(nobody_is_here));
    let (app, voice) = (app.clone(), Arc::downgrade(voice));
    std::thread::Builder::new()
        .name("atlas-listen".into())
        .spawn(move || {
            let (mut was, mut ran) = (false, false);
            while let Some(voice) = voice.upgrade() {
                let locked = voice.keep_listening();
                drop(voice);
                overlay.look();
                let runs = app
                    .try_state::<AtlasHandle>()
                    .is_some_and(|h| h.is_running());
                if runs != ran {
                    ran = runs;
                    menu_follows(&app);
                }
                if locked && !was {
                    if let Some(atlas) = app.try_state::<AtlasHandle>() {
                        atlas.stop();
                    }
                }
                was = locked;
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        })
        .map(|_| ())
}

/// Everything ends with the app: the microphone first, then the engine and the programs it started.
fn shut_down(app: &AppHandle) {
    let voice = app.state::<Arc<Voice>>();
    voice.stop();
    let atlas = app.state::<AtlasHandle>();
    if atlas.is_running() {
        logfile::line("[atlas] switched off by=Quit");
    }
    atlas.shutdown();
    process::kill_all();
    voice.model.cancel();
    app.state::<app::FastModelInstaller>().0.cancel();
}

pub fn on_run_event(app: &AppHandle, event: tauri::RunEvent) {
    match event {
        // Opened again while it runs.
        tauri::RunEvent::Reopen { .. } => show_main(app),
        tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit => shut_down(app),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atlas::runtime::{UiState, VoiceState};

    #[test]
    fn the_menu_bar_shows_that_atlas_is_off() {
        assert_eq!(menu_words(true).0, "Turn Atlas off");
        assert_eq!(menu_words(false), ("Turn Atlas on", "Atlas is off"));
        let off = icon_off(&ICON);
        assert_eq!((off.width(), off.height()), (ICON.width(), ICON.height()));
        let seen = |i: &Image| {
            i.rgba()
                .chunks_exact(4)
                .map(|p| u32::from(p[3]))
                .sum::<u32>()
        };
        assert!(seen(&off) > 0);
        let strong = |i: &Image| i.rgba().chunks_exact(4).filter(|p| p[3] > 200).count();
        // Of the shape nothing is strong any more, only the line is, and it goes from corner to corner.
        let side = ICON.width() as usize;
        assert!(strong(&off) >= side && strong(&off) < side * 6);
        let corner = |x: usize, y: usize| off.rgba()[(y * side + x) * 4 + 3];
        assert_eq!([corner(side - 1, 1), corner(1, side - 1)], [255, 255]);
        assert_eq!(corner(0, 0), 0);
    }

    #[test]
    fn a_request_that_nobody_takes_is_answered_with_the_reason() {
        let status = |availability, reason: Option<&str>| AtlasStatus {
            availability,
            state: UiState::Idle,
            voice: VoiceState::Absent,
            reason: reason.map(str::to_string),
            target_app: None,
        };
        let of = |set_up, status| why_not(voice::NOT_RUNNING.into(), set_up, &status);
        let off = || status(Availability::Stopped, None);
        assert_eq!(of(false, off()), "Atlas starts when the setup is done.");
        assert!(of(true, off()).contains("switched off"));
        let needs = status(Availability::NeedsPermission, Some("Allow it."));
        assert_eq!(of(true, needs), "Allow it.");
        let failed = status(Availability::Failed, Some("no keys"));
        assert_eq!(of(true, failed), "Atlas could not start: no keys.");
        // What the voice itself is missing comes first.
        let microphone = "Atlas needs the microphone to hear you.";
        assert_eq!(why_not(microphone.into(), false, &off()), microphone);
    }
}
