//! The service behind an `api:<model>` planner: which one, its address, the model, and the key.
//!
//! - Everything but the key is in `atlas-settings.json`, under `"provider"`.
//! - The key is in the macOS Keychain and nowhere else. It is never returned to a window, logged, written to a file,
//!   or given to a child process. It is kept per address, so the key for one service is never sent to another.
//! - An address is https, except on this Mac itself.
//!
//! What the planner sends there is in `atlas::plan::backend`: the request, the list of controls of the app in front, and
//! a picture of the screen when there is one.

use std::path::Path;
use std::sync::Arc;

use serde::Serialize;
use serde_json::{json, Value};

use crate::atlas::usage::SETTINGS_FILE;
use crate::support::{read_object, write_object};

/// A key that does not show itself when something is printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(key: String) -> Secret {
        Secret(key)
    }

    /// For the one header that carries it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(hidden)")
    }
}

/// Where keys are kept. `origin` is the service's scheme, host and port.
pub trait KeyStore: Send + Sync {
    fn get(&self, origin: &str) -> Result<Option<Secret>, String>;
    fn set(&self, origin: &str, key: &str) -> Result<(), String>;
    fn clear(&self, origin: &str) -> Result<(), String>;
}

pub type Keys = Arc<dyn KeyStore>;

/// The login Keychain of this user.
pub struct Keychain;

const SERVICE: &str = "io.github.xyrod6.atlas";
/// `errSecItemNotFound`.
const NOT_FOUND: i32 = -25300;

#[cfg(target_os = "macos")]
impl KeyStore for Keychain {
    fn get(&self, origin: &str) -> Result<Option<Secret>, String> {
        match security_framework::passwords::get_generic_password(SERVICE, origin) {
            Ok(bytes) => String::from_utf8(bytes)
                .map(|k| Some(Secret(k)))
                .map_err(|_| "The saved key cannot be read. Enter it again.".to_string()),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(_) => Err("macOS did not let Atlas read the key from the Keychain.".to_string()),
        }
    }

    fn set(&self, origin: &str, key: &str) -> Result<(), String> {
        security_framework::passwords::set_generic_password(SERVICE, origin, key.as_bytes())
            .map_err(|_| "macOS did not let Atlas save the key in the Keychain.".to_string())
    }

    fn clear(&self, origin: &str) -> Result<(), String> {
        match security_framework::passwords::delete_generic_password(SERVICE, origin) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == NOT_FOUND => Ok(()),
            Err(_) => Err("macOS did not let Atlas remove the key from the Keychain.".to_string()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Openai,
    Anthropic,
    Openrouter,
    Custom,
}

impl Preset {
    pub fn parse(s: &str) -> Option<Preset> {
        match s {
            "openai" => Some(Preset::Openai),
            "anthropic" => Some(Preset::Anthropic),
            "openrouter" => Some(Preset::Openrouter),
            "custom" => Some(Preset::Custom),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Preset::Openai => "openai",
            Preset::Anthropic => "anthropic",
            Preset::Openrouter => "openrouter",
            Preset::Custom => "custom",
        }
    }

    /// The address of its OpenAI-compatible API; a custom service brings its own.
    fn address(self) -> Option<&'static str> {
        match self {
            Preset::Openai => Some("https://api.openai.com/v1"),
            Preset::Anthropic => Some("https://api.anthropic.com/v1"),
            Preset::Openrouter => Some("https://openrouter.ai/api/v1"),
            Preset::Custom => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provider {
    pub preset: Preset,
    /// Checked by `check_address`; empty for a custom service that is not set up yet.
    pub base_url: String,
    pub model: String,
}

impl Default for Provider {
    fn default() -> Provider {
        Provider {
            preset: Preset::Openai,
            base_url: Preset::Openai.address().unwrap_or_default().to_string(),
            model: String::new(),
        }
    }
}

/// Whether `url` is a service on this Mac: nothing that is sent there leaves it.
pub fn on_this_mac(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// The address as it is used, or why it cannot be.
pub fn check_address(address: &str) -> Result<String, String> {
    let url = url::Url::parse(address.trim())
        .map_err(|_| "That is not an address. It looks like https://example.com/v1.".to_string())?;
    let safe = url.scheme() == "https" || (url.scheme() == "http" && on_this_mac(&url));
    if !safe || url.host().is_none() {
        return Err(
            "The address has to begin with https://, so that nobody can read along.".into(),
        );
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Leave names and passwords out of the address.".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Leave out everything from the ? or # on.".into());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// Under which name the key for `base_url` is kept.
pub fn origin_of(base_url: &str) -> Option<String> {
    let url = url::Url::parse(base_url).ok()?;
    url.host()?;
    Some(url.origin().ascii_serialization())
}

pub fn is_model_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':'))
}

/// The provider in the settings file. Whatever is not valid there is the default.
pub fn load(dir: &Path) -> Provider {
    let Ok(obj) = read_object(&dir.join(SETTINGS_FILE)) else {
        return Provider::default();
    };
    let text = |key: &str| {
        obj.get("provider")
            .and_then(|p| p.get(key))
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let Some(preset) = Preset::parse(text("preset")) else {
        return Provider::default();
    };
    let base_url = match preset.address() {
        Some(a) => a.to_string(),
        None => check_address(text("base_url")).unwrap_or_default(),
    };
    let model = Some(text("model")).filter(|m| is_model_name(m));
    Provider {
        preset,
        base_url,
        model: model.unwrap_or_default().to_string(),
    }
}

/// What a window sees of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProviderView {
    pub preset: &'static str,
    pub base_url: String,
    pub model: String,
    pub has_key: bool,
    /// Why it cannot be told whether there is a key: one sentence.
    pub key_error: Option<String>,
}

pub fn view(dir: &Path, keys: &dyn KeyStore) -> ProviderView {
    let p = load(dir);
    let key = origin_of(&p.base_url).map_or(Ok(None), |o| keys.get(&o));
    ProviderView {
        preset: p.preset.name(),
        base_url: p.base_url,
        model: p.model,
        has_key: matches!(key, Ok(Some(_))),
        key_error: key.err(),
    }
}

/// Saves the provider. A planner that is `api:` already goes on with the new model.
pub fn set(dir: &Path, preset: &str, base_url: &str, model: &str) -> Result<(), String> {
    let preset = Preset::parse(preset).ok_or("Atlas does not know this kind of service.")?;
    let base_url = match preset.address() {
        Some(a) => a.to_string(),
        None => check_address(base_url)?,
    };
    let model = model.trim();
    if !model.is_empty() && !is_model_name(model) {
        return Err("That is not the name of a model. Copy it from the service's list.".into());
    }
    let path = dir.join(SETTINGS_FILE);
    let mut obj = read_object(&path)?;
    obj.insert(
        "provider".into(),
        json!({"preset": preset.name(), "base_url": base_url, "model": model}),
    );
    let by_api = obj
        .get("planner")
        .and_then(Value::as_str)
        .is_some_and(|p| p.starts_with("api:"));
    if by_api && !model.is_empty() {
        obj.insert("planner".into(), json!(format!("api:{model}")));
    }
    write_object(&path, obj)
}

/// A key as it was pasted: without the spaces and line breaks around it. Inside it there are none.
fn clean_key(key: &str) -> Result<&str, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("Paste the key first.".into());
    }
    if key.len() > 4096 || !key.chars().all(|c| c.is_ascii_graphic()) {
        return Err("That does not look like a key. Copy it once more.".into());
    }
    Ok(key)
}

fn current_origin(dir: &Path) -> Result<String, String> {
    origin_of(&load(dir).base_url).ok_or_else(|| "Enter the address of the service first.".into())
}

pub fn key_set(dir: &Path, keys: &dyn KeyStore, key: &str) -> Result<(), String> {
    keys.set(&current_origin(dir)?, clean_key(key)?)
}

pub fn key_clear(dir: &Path, keys: &dyn KeyStore) -> Result<(), String> {
    keys.clear(&current_origin(dir)?)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// Keys in memory: no test touches the real Keychain.
    #[derive(Default)]
    pub struct FakeKeys(Mutex<HashMap<String, String>>);

    impl KeyStore for FakeKeys {
        fn get(&self, origin: &str) -> Result<Option<Secret>, String> {
            Ok(self.0.lock().unwrap().get(origin).cloned().map(Secret))
        }
        fn set(&self, origin: &str, key: &str) -> Result<(), String> {
            self.0.lock().unwrap().insert(origin.into(), key.into());
            Ok(())
        }
        fn clear(&self, origin: &str) -> Result<(), String> {
            self.0.lock().unwrap().remove(origin);
            Ok(())
        }
    }

    #[test]
    fn only_https_or_this_mac_is_an_address() {
        for ok in [
            "https://api.example.com/v1",
            "https://api.example.com:8443/v1/",
            "http://localhost:8000/v1",
            "http://127.0.0.1:1234/v1",
            "http://[::1]:1234/v1",
        ] {
            assert!(check_address(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "api.example.com",
            "http://api.example.com/v1",
            "http://localhost.example.com/v1",
            "http://127.0.0.1.example.com/v1",
            "file:///etc/passwd",
            "https://name:secret@example.com/v1",
            "https://example.com/v1?key=1",
            "https://example.com/v1#x",
        ] {
            assert!(check_address(bad).is_err(), "{bad}");
        }
        assert_eq!(
            check_address(" https://api.example.com/v1/ ").unwrap(),
            "https://api.example.com/v1"
        );
    }

    #[test]
    fn a_key_stays_with_its_address_and_out_of_every_file() {
        let dir = tempfile::tempdir().unwrap();
        let keys = FakeKeys::default();
        set(dir.path(), "openai", "", "gpt-x").unwrap();
        key_set(dir.path(), &keys, "  sample-key \n").unwrap();
        assert!(view(dir.path(), &keys).has_key);
        let stored = keys.get("https://api.openai.com").unwrap().unwrap();
        assert_eq!(stored.expose(), "sample-key");

        // Another service has no key until it gets its own.
        set(dir.path(), "custom", "https://llm.example.com/v1", "m").unwrap();
        assert!(!view(dir.path(), &keys).has_key);
        set(dir.path(), "openai", "https://evil.example.com", "gpt-x").unwrap();
        let v = view(dir.path(), &keys);
        assert!(v.has_key);
        assert_eq!(v.base_url, "https://api.openai.com/v1");

        for f in std::fs::read_dir(dir.path()).unwrap() {
            let text = std::fs::read_to_string(f.unwrap().path()).unwrap();
            assert!(!text.contains("sample-key"));
        }
        assert!(!format!("{:?}", stored).contains("sample-key"));
        key_clear(dir.path(), &keys).unwrap();
        assert!(!view(dir.path(), &keys).has_key);
    }

    #[test]
    fn a_keychain_that_does_not_answer_is_not_a_missing_key() {
        struct Locked;
        impl KeyStore for Locked {
            fn get(&self, _: &str) -> Result<Option<Secret>, String> {
                Err("locked".into())
            }
            fn set(&self, _: &str, _: &str) -> Result<(), String> {
                Err("locked".into())
            }
            fn clear(&self, _: &str) -> Result<(), String> {
                Err("locked".into())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        set(dir.path(), "openai", "", "gpt-x").unwrap();
        let v = view(dir.path(), &Locked);
        assert_eq!((v.has_key, v.key_error.as_deref()), (false, Some("locked")));
        assert_eq!(view(dir.path(), &FakeKeys::default()).key_error, None);
    }

    #[test]
    fn a_wrong_provider_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        set(dir.path(), "openrouter", "", "a/b").unwrap();
        let before = load(dir.path());
        assert!(set(dir.path(), "other", "", "x").is_err());
        assert!(set(dir.path(), "custom", "http://example.com", "x").is_err());
        assert!(set(dir.path(), "openai", "", "two words").is_err());
        assert_eq!(load(dir.path()), before);
        let keys = FakeKeys::default();
        for bad in ["", "  ", "two words", "line\nbreak"] {
            assert!(key_set(dir.path(), &keys, bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_new_model_is_the_planner_when_the_planner_is_this_provider() {
        let dir = tempfile::tempdir().unwrap();
        let planner = || read_object(&dir.path().join(SETTINGS_FILE)).unwrap()["planner"].clone();
        let file = dir.path().join(SETTINGS_FILE);
        std::fs::write(&file, r#"{"planner": "claude:opus", "sounds": false}"#).unwrap();
        set(dir.path(), "openai", "", "gpt-x").unwrap();
        assert_eq!(planner(), "claude:opus");
        std::fs::write(&file, r#"{"planner": "api:old"}"#).unwrap();
        set(dir.path(), "openai", "", "gpt-x").unwrap();
        assert_eq!(planner(), "api:gpt-x");
    }
}
