//! Profiles and settings on disk; session tokens in the OS credential store.
//!
//!   <config dir>/config.json  { version, current, settings, profiles: { <name>: Profile } }
//!
//! Config dir: $POCKETFUL_CONFIG_DIR, else %APPDATA%\pocketful (Windows), ~/Library/Application Support/pocketful
//! (macOS), $XDG_CONFIG_HOME/pocketful or ~/.config/pocketful (Linux).
//!
//! Tokens: Windows Credential Manager / macOS Keychain (service "pocketful-cli", account = profile name). When the
//! store is unavailable (Linux, headless) or refuses the value, the token goes into config.json, which is written
//! atomically with mode 0600. Passwords, OTPs and MPINs are never stored anywhere.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const DEFAULT_API_BASE: &str = "https://web.pocketful.in/api/space/";
pub const DEFAULT_FEED_HOST: &str = "trade.pocketful.in";
pub const DEFAULT_QR_URL: &str = "wss://wss.pocketful.in/api/qr-util-service/qrlogin/v1/connect";
const KEYRING_SERVICE: &str = "pocketful-cli";

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Stable uuid sent as P-DeviceId.
    #[serde(default)]
    pub device_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logged_in_at: Option<String>,
    /// "keyring" when the token is in the OS store; absent when logged out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_store: Option<String>,
    /// Token kept in this file (only when the OS store is unavailable).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The server rejected the token; cleared by the next login.
    #[serde(default, skip_serializing_if = "is_false")]
    pub expired: bool,
    /// Blocks every write for this profile.
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only: bool,
    /// The token came from a QR sign-in that the server only accepts without P-DeviceId (like the web app).
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_device_id: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feed_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qr_url: Option<String>,
    /// Ask again on a TTY (even with --yes) when an order is worth more than this many rupees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm_above: Option<f64>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    pub version: u32,
    pub current: String,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

impl Default for Config {
    fn default() -> Self {
        Config { version: 1, current: "default".into(), settings: Settings::default(), profiles: BTreeMap::new() }
    }
}

pub fn config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("POCKETFUL_CONFIG_DIR") {
        return PathBuf::from(d);
    }
    #[cfg(windows)]
    if let Some(a) = std::env::var_os("APPDATA") {
        return PathBuf::from(a).join("pocketful");
    }
    #[cfg(target_os = "macos")]
    if let Some(h) = std::env::var_os("HOME") {
        return PathBuf::from(h).join("Library/Application Support/pocketful");
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(x).join("pocketful");
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default();
    PathBuf::from(home).join(".config").join("pocketful")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

pub fn valid_profile_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

impl Config {
    pub fn load() -> Result<Config> {
        let p = config_path();
        match std::fs::read_to_string(&p) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| Error::other("ConfigError", format!("Cannot read {}: {e}", p.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(Error::other("ConfigError", format!("Cannot read {}: {e}", p.display()))),
        }
    }

    /// Atomic write (temp file + rename), 0600 on Unix, directory 0700.
    pub fn save(&self) -> Result<()> {
        let dir = config_dir();
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let path = config_path();
        let tmp = dir.join(format!("config.json.{}.tmp", std::process::id()));
        let body = serde_json::to_string_pretty(self)? + "\n";
        {
            #[cfg(unix)]
            let mut f = {
                use std::os::unix::fs::OpenOptionsExt;
                std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?
            };
            #[cfg(not(unix))]
            let mut f = std::fs::File::create(&tmp)?;
            std::io::Write::write_all(&mut f, body.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// The profile for `name`, created in memory (with a fresh device id) when missing.
    pub fn profile_mut(&mut self, name: &str) -> &mut Profile {
        let p = self.profiles.entry(name.to_string()).or_default();
        if p.device_id.is_empty() {
            p.device_id = crate::util::uuid_v4();
        }
        p
    }
}

/* ---------------------------------------------------------------- token storage */

/// Read the profile's token from wherever it lives.
pub fn read_token(profile_name: &str, p: &Profile) -> Option<String> {
    if let Some(t) = &p.token {
        return Some(t.clone());
    }
    if p.token_store.as_deref() == Some("keyring") {
        return keyring_get(profile_name);
    }
    None
}

/// Store a token: OS store first, the config file as a fallback. Returns where it went.
pub fn write_token(profile_name: &str, p: &mut Profile, token: &str) -> &'static str {
    if !no_keyring() && keyring_set(profile_name, token) {
        p.token_store = Some("keyring".into());
        p.token = None;
        "OS credential store"
    } else {
        p.token_store = None;
        p.token = Some(token.to_string());
        "config file (mode 0600)"
    }
}

pub fn clear_token(profile_name: &str, p: &mut Profile) {
    if p.token_store.as_deref() == Some("keyring") {
        keyring_delete(profile_name);
    }
    p.token_store = None;
    p.token = None;
}

#[cfg(any(windows, target_os = "macos"))]
fn keyring_get(user: &str) -> Option<String> {
    keyring::Entry::new(KEYRING_SERVICE, user).ok()?.get_password().ok()
}
#[cfg(any(windows, target_os = "macos"))]
fn keyring_set(user: &str, token: &str) -> bool {
    let Ok(e) = keyring::Entry::new(KEYRING_SERVICE, user) else { return false };
    e.set_password(token).is_ok() && e.get_password().ok().as_deref() == Some(token)
}
#[cfg(any(windows, target_os = "macos"))]
fn keyring_delete(user: &str) {
    if let Ok(e) = keyring::Entry::new(KEYRING_SERVICE, user) {
        let _ = e.delete_credential();
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn keyring_get(_user: &str) -> Option<String> {
    let _ = KEYRING_SERVICE;
    None
}
#[cfg(not(any(windows, target_os = "macos")))]
fn keyring_set(_user: &str, _token: &str) -> bool {
    false
}
#[cfg(not(any(windows, target_os = "macos")))]
fn keyring_delete(_user: &str) {}

/// POCKETFUL_NO_KEYRING=1 (any value except empty, 0 or false) keeps the token out of the OS keyring.
pub fn no_keyring() -> bool {
    std::env::var("POCKETFUL_NO_KEYRING").map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "" | "0" | "false" | "no")).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_names() {
        assert!(valid_profile_name("default"));
        assert!(valid_profile_name("wife.main-2"));
        assert!(!valid_profile_name("../etc"));
        assert!(!valid_profile_name(""));
    }

    #[test]
    fn config_roundtrip_keeps_unknown_defaults() {
        let mut c = Config::default();
        c.profile_mut("x").client_id = Some("AB1".into());
        let text = serde_json::to_string(&c).unwrap();
        let back: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(back.profiles["x"].client_id.as_deref(), Some("AB1"));
        assert_eq!(back.profiles["x"].device_id.len(), 36);
        assert!(!text.contains("expired"));
    }
}
