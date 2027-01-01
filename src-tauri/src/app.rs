//! The app's own commands: setup, planner, downloads, voice and logs. The engine's (`atlas_*`) are in `atlas/commands.rs`.
//! An error is one plain sentence, because the windows show it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use atlas_install::{self as install, Installer};
use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use crate::atlas::commands::Overlays;
use crate::atlas::plan::model_process;
use crate::atlas::plan::try_it::{self, Tried};
use crate::atlas::usage::SETTINGS_FILE;
use crate::atlas::{commands, logfile, AtlasHandle};
use crate::programs::{self, Probe};
use crate::provider::{self, Keys, ProviderView};
use crate::support::{read_object, write_object};
use crate::voice::{self, Voice};

/// Where Atlas keeps everything it keeps.
pub struct DataDir(pub PathBuf);

pub struct FastModelInstaller(pub Installer);

pub fn logs_dir(data: &Path) -> PathBuf {
    data.join("logs")
}

// ---------------------------------------------------------------------------------------
// This Mac, and whether the setup is done
// ---------------------------------------------------------------------------------------

const ONBOARDING: &str = "onboarding_done";

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AppInfo {
    version: String,
    data_dir: String,
    macos: String,
    apple_silicon: bool,
    memory_gb: u64,
    onboarding_done: bool,
}

fn sysctl(name: &std::ffi::CStr, buf: &mut [u8]) -> Option<usize> {
    let mut len = buf.len();
    // SAFETY: `name` is a C string, `buf` has room for `len` bytes, and the call writes at most that many.
    let code = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (code == 0).then_some(len)
}

/// "15.2"; empty when it cannot be told.
pub fn macos_version() -> String {
    let mut buf = [0u8; 32];
    let n = sysctl(c"kern.osproductversion", &mut buf).unwrap_or(0);
    let text = String::from_utf8_lossy(&buf[..n]);
    text.trim_end_matches('\0').to_string()
}

pub fn apple_silicon() -> bool {
    let mut buf = [0u8; 4];
    sysctl(c"hw.optional.arm64", &mut buf) == Some(4) && i32::from_ne_bytes(buf) == 1
}

fn memory_gb() -> u64 {
    let mut buf = [0u8; 8];
    match sysctl(c"hw.memsize", &mut buf) {
        Some(8) => u64::from_ne_bytes(buf) >> 30,
        _ => 0,
    }
}

pub fn onboarding_done(dir: &Path) -> bool {
    let all = read_object(&dir.join(SETTINGS_FILE)).unwrap_or_default();
    all.get(ONBOARDING) == Some(&true.into())
}

fn set_onboarding(dir: &Path, done: bool) -> Result<(), String> {
    let path = dir.join(SETTINGS_FILE);
    let mut all = read_object(&path)?;
    all.insert(ONBOARDING.into(), done.into());
    write_object(&path, all)
}

fn info(dir: &Path) -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        data_dir: dir.display().to_string(),
        macos: macos_version(),
        apple_silicon: apple_silicon(),
        memory_gb: memory_gb(),
        onboarding_done: onboarding_done(dir),
    }
}

#[tauri::command]
pub fn app_info(dir: State<'_, DataDir>) -> AppInfo {
    info(&dir.0)
}

/// The work of others that is in Atlas or that it downloads, for the About page.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Credit {
    name: &'static str,
    license: &'static str,
    /// What the license wants said.
    text: &'static str,
}

#[tauri::command]
pub fn app_credits() -> Vec<Credit> {
    let fast = Credit {
        name: "Sleight-2B",
        license: "Apache-2.0",
        text: "The fast model is Sleight-2B, fine-tuned from Qwen3.5-2B by the Qwen team, which is licensed under \
               Apache-2.0 too.",
    };
    let speech = atlas_voice::model::CREDITS.iter().map(|c| Credit {
        name: c.name,
        license: c.licence,
        text: c.text,
    });
    speech.chain([fast]).collect()
}

/// The file that scripts/licenses.sh writes: every package in the app, with the text of its license.
const LICENSES: &str = "THIRD-PARTY-LICENSES.txt";

/// Opens it in the program that the person reads text files with.
#[tauri::command(async)]
pub fn licenses_open(app: AppHandle) -> Result<(), String> {
    let file = app.path().resource_dir().map(|d| d.join(LICENSES));
    let file = file.ok().filter(|f| f.is_file());
    let file = file.ok_or("The list of licenses is missing in this copy of Atlas.")?;
    in_finder(&[file.as_os_str()])
}

/// Done: Atlas starts to work now, and with every start of the app from then on.
#[tauri::command(async)]
pub fn onboarding_set(
    dir: State<'_, DataDir>,
    h: State<'_, AtlasHandle>,
    overlays: State<'_, Overlays>,
    voice: State<'_, Arc<Voice>>,
    done: bool,
) -> Result<AppInfo, String> {
    set_onboarding(&dir.0, done)?;
    if done {
        commands::set_enabled_synced(&h, &*overlays.0, true);
        voice.warm();
    }
    Ok(info(&dir.0))
}

// ---------------------------------------------------------------------------------------
// The planner
// ---------------------------------------------------------------------------------------

#[tauri::command(async)]
pub fn claude_probe() -> Probe {
    programs::claude()
}

#[tauri::command(async)]
pub fn codex_probe() -> Probe {
    programs::codex()
}

#[tauri::command(async)]
pub fn provider_get(dir: State<'_, DataDir>, keys: State<'_, Keys>) -> ProviderView {
    provider::view(&dir.0, &**keys)
}

#[tauri::command(async, rename_all = "snake_case")]
pub fn provider_set(
    dir: State<'_, DataDir>,
    keys: State<'_, Keys>,
    preset: String,
    base_url: String,
    model: String,
) -> Result<ProviderView, String> {
    provider::set(&dir.0, &preset, &base_url, &model)?;
    Ok(provider::view(&dir.0, &**keys))
}

#[tauri::command(async)]
pub fn provider_key_set(
    dir: State<'_, DataDir>,
    keys: State<'_, Keys>,
    key: String,
) -> Result<ProviderView, String> {
    provider::key_set(&dir.0, &**keys, &key)?;
    Ok(provider::view(&dir.0, &**keys))
}

#[tauri::command(async)]
pub fn provider_key_clear(
    dir: State<'_, DataDir>,
    keys: State<'_, Keys>,
) -> Result<ProviderView, String> {
    provider::key_clear(&dir.0, &**keys)?;
    Ok(provider::view(&dir.0, &**keys))
}

/// One tiny turn with a blank picture, so that a planner that cannot work shows it now and not in the middle of a task.
#[tauri::command(async)]
pub fn planner_test(dir: State<'_, DataDir>, keys: State<'_, Keys>) -> Tried {
    try_it::planner(&dir.0, &keys)
}

// ---------------------------------------------------------------------------------------
// The fast model
// ---------------------------------------------------------------------------------------

#[tauri::command(async)]
pub fn model_status(model: State<'_, FastModelInstaller>) -> install::Status {
    model.0.status()
}

#[tauri::command(async)]
pub fn model_install(model: State<'_, FastModelInstaller>) -> install::Status {
    model.0.install()
}

#[tauri::command(async)]
pub fn model_cancel(model: State<'_, FastModelInstaller>) -> install::Status {
    model.0.cancel()
}

#[tauri::command(async)]
pub fn model_remove(model: State<'_, FastModelInstaller>) -> Result<install::Status, String> {
    model_process::stop_all();
    model.0.remove()
}

// ---------------------------------------------------------------------------------------
// The voice
// ---------------------------------------------------------------------------------------

#[tauri::command(async)]
pub fn voice_status(voice: State<'_, Arc<Voice>>) -> voice::Status {
    voice.status()
}

#[tauri::command(async)]
pub fn voice_install(voice: State<'_, Arc<Voice>>) -> voice::Status {
    voice.model.install();
    voice.status()
}

#[tauri::command(async)]
pub fn voice_cancel(voice: State<'_, Arc<Voice>>) -> voice::Status {
    voice.model.cancel();
    voice.status()
}

#[tauri::command(async)]
pub fn voice_remove(voice: State<'_, Arc<Voice>>) -> Result<voice::Status, String> {
    voice.remove_model()?;
    Ok(voice.status())
}

#[tauri::command(async)]
pub fn voice_set(
    app: AppHandle,
    voice: State<'_, Arc<Voice>>,
    mode: String,
    shortcut: String,
) -> Result<voice::Status, String> {
    let before = voice.shortcut();
    voice.set(&mode, &shortcut, |new| {
        crate::shell::register(&app, before.as_ref(), new)
    })?;
    voice.warm();
    Ok(voice.status())
}

#[tauri::command(async)]
pub fn voice_mic_request(voice: State<'_, Arc<Voice>>) -> voice::Status {
    voice.request_microphone();
    voice.status()
}

#[tauri::command(async)]
pub fn voice_test(voice: State<'_, Arc<Voice>>, on: bool) -> Result<(), String> {
    voice.test(on)
}

// ---------------------------------------------------------------------------------------
// Logs
// ---------------------------------------------------------------------------------------

/// Shows `args` of `open` in the Finder.
fn in_finder(args: &[&std::ffi::OsStr]) -> Result<(), String> {
    std::process::Command::new("/usr/bin/open")
        .args(args)
        .status()
        .ok()
        .filter(std::process::ExitStatus::success)
        .map(|_| ())
        .ok_or_else(|| "The folder could not be opened.".to_string())
}

#[tauri::command(async)]
pub fn logs_open(dir: State<'_, DataDir>) -> Result<(), String> {
    in_finder(&[logs_dir(&dir.0).as_os_str()])
}

/// Shows what a failed installation into `folder` wrote down, if it did.
fn show_install_log(folder: &Path) -> Result<(), String> {
    let log = folder.join("install.log");
    if !log.exists() {
        return Ok(());
    }
    in_finder(&["-R".as_ref(), log.as_os_str()])
}

#[tauri::command(async)]
pub fn model_log_open(model: State<'_, FastModelInstaller>) -> Result<(), String> {
    show_install_log(model.0.dir())
}

#[tauri::command(async)]
pub fn voice_log_open(voice: State<'_, Arc<Voice>>) -> Result<(), String> {
    show_install_log(voice.model.dir())
}

// ---------------------------------------------------------------------------------------
// The apps on this Mac
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct InstalledApp {
    name: String,
    bundle_id: String,
}

/// For the rules about apps. Names and bundle ids only; the list stays in the window.
#[tauri::command(async)]
pub fn apps_list() -> Vec<InstalledApp> {
    let mut folders: Vec<PathBuf> = [
        "/Applications",
        "/Applications/Utilities",
        "/System/Applications",
        "/System/Applications/Utilities",
        // Safari.
        "/System/Cryptexes/App/System/Applications",
    ]
    .map(PathBuf::from)
    .to_vec();
    if let Some(home) = std::env::var_os("HOME") {
        folders.push(Path::new(&home).join("Applications"));
    }
    let mut all = apps_in(&folders);
    all.extend(app_at(Path::new("/System/Library/CoreServices/Finder.app")));
    all.sort_by_key(|a| a.name.to_lowercase());
    all.dedup_by(|a, b| a.bundle_id == b.bundle_id);
    all
}

fn apps_in(folders: &[PathBuf]) -> Vec<InstalledApp> {
    let entries = folders.iter().filter_map(|f| std::fs::read_dir(f).ok());
    entries
        .flat_map(|all| all.flatten())
        .filter_map(|e| app_at(&e.path()))
        .collect()
}

fn app_at(path: &Path) -> Option<InstalledApp> {
    if path.extension()? != "app" {
        return None;
    }
    let bundle_id = objc2::rc::autoreleasepool(|_| {
        let path = objc2_foundation::NSString::from_str(path.to_str()?);
        let bundle = objc2_foundation::NSBundle::bundleWithPath(&path)?;
        Some(bundle.bundleIdentifier()?.to_string())
    })?;
    (bundle_id != OWN_BUNDLE_ID).then(|| InstalledApp {
        name: path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
        bundle_id,
    })
}

/// A rule for Atlas itself would mean nothing: it never acts on itself.
const OWN_BUNDLE_ID: &str = "io.github.xyrod6.atlas";

#[tauri::command(async)]
pub fn data_clear_logs(dir: State<'_, DataDir>) -> Result<(), String> {
    clear_logs(&dir.0).map_err(|_| "The logs could not be deleted.".to_string())
}

fn clear_logs(dir: &Path) -> std::io::Result<()> {
    logfile::clear()?;
    match std::fs::remove_file(logs_dir(dir).join("hand.log")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Starts the engine when the setup is done. Without the Accessibility permission it only says so (`atlas_status`).
pub fn start_if_set_up(app: &AppHandle) {
    let app = app.clone();
    // Off the main thread: the start waits for threads that may need it.
    std::thread::spawn(move || {
        if !onboarding_done(&app.state::<DataDir>().0) {
            return;
        }
        let (h, overlays) = (app.state::<AtlasHandle>(), app.state::<Overlays>());
        commands::set_enabled_synced(&h, &*overlays.0, true);
        app.state::<Arc<Voice>>().warm();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setup_is_done_once_it_is_said_and_nothing_else_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!onboarding_done(dir.path()));
        let file = dir.path().join(SETTINGS_FILE);
        std::fs::write(&file, r#"{"planner":"none"}"#).unwrap();
        set_onboarding(dir.path(), true).unwrap();
        assert!(onboarding_done(dir.path()));
        assert!(std::fs::read_to_string(&file).unwrap().contains("planner"));
        set_onboarding(dir.path(), false).unwrap();
        assert!(!onboarding_done(dir.path()));
        std::fs::write(&file, "broken").unwrap();
        assert!(set_onboarding(dir.path(), true).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "broken");
    }

    #[test]
    fn all_logs_are_deleted_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let logs = logs_dir(dir.path());
        std::fs::create_dir(&logs).unwrap();
        for name in ["hand.log", "notes.txt"] {
            std::fs::write(logs.join(name), "x").unwrap();
        }
        clear_logs(dir.path()).unwrap();
        assert!(!logs.join("hand.log").exists());
        assert!(logs.join("notes.txt").exists());
        clear_logs(dir.path()).unwrap();
    }

    #[test]
    fn apps_are_listed_by_name_and_id_and_atlas_is_not() {
        let dir = tempfile::tempdir().unwrap();
        for (name, id) in [
            ("Notes.app", Some("com.example.notes")),
            ("Atlas.app", Some(OWN_BUNDLE_ID)),
            ("Broken.app", None),
            ("Text", Some("com.example.text")),
        ] {
            let inside = dir.path().join(name).join("Contents");
            std::fs::create_dir_all(&inside).unwrap();
            if let Some(id) = id {
                let plist = format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>{id}</string></dict></plist>"#
                );
                std::fs::write(inside.join("Info.plist"), plist).unwrap();
            }
        }
        let want = InstalledApp {
            name: "Notes".into(),
            bundle_id: "com.example.notes".into(),
        };
        assert_eq!(apps_in(&[dir.path().into(), "/not/there".into()]), [want]);
        let conf = include_str!("../tauri.conf.json");
        assert!(conf.contains(&format!("\"{OWN_BUNDLE_ID}\"")));
    }

    #[test]
    fn everyone_whose_work_is_in_atlas_is_credited() {
        let all = serde_json::to_value(app_credits()).unwrap();
        let all = all.as_array().unwrap();
        for (name, license, says) in [
            ("Parakeet TDT 0.6B v3", "CC BY 4.0", "by NVIDIA"),
            ("Sleight-2B", "Apache-2.0", "fine-tuned from Qwen3.5-2B"),
        ] {
            let c = all.iter().find(|c| c["name"] == name).expect(name);
            assert_eq!(c["license"], license);
            assert!(c["text"].as_str().unwrap().contains(says), "{c}");
        }
        assert_eq!(all.len(), atlas_voice::model::CREDITS.len() + 1);
    }

    #[test]
    fn the_app_carries_the_licenses_of_what_is_in_it() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            conf["bundle"]["resources"][format!("../{LICENSES}")],
            LICENSES
        );
        let all = include_str!("../../THIRD-PARTY-LICENSES.txt");
        for name in [
            "tauri ",
            "sherpa-onnx ",
            "OpenFst ",
            "ONNX Runtime ",
            "react ",
        ] {
            assert!(all.contains(&format!("\n  {name}")), "{name}");
        }
    }

    #[test]
    fn this_mac_is_described() {
        let i = info(Path::new("/x"));
        assert!(i.macos.contains('.'), "{i:?}");
        assert!(i.memory_gb >= 4, "{i:?}");
        let v = serde_json::to_value(i).unwrap();
        for key in [
            "version",
            "data_dir",
            "macos",
            "apple_silicon",
            "memory_gb",
            "onboarding_done",
        ] {
            assert!(!v[key].is_null(), "{key}");
        }
    }
}
