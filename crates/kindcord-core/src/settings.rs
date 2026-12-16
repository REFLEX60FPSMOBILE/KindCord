//! Vencord-compatible settings file.
//!
//! The layout is the same as Vencord's `settings.json`:
//!
//! ```json
//! {
//!   "plugins": {
//!     "ClearURLs": { "enabled": true },
//!     "NoReplyMention": { "enabled": true, "userList": "123,456" }
//!   }
//! }
//! ```
//!
//! Unknown top-level keys from a Vencord file are preserved.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("could not read settings file {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("could not write settings file {path}: {source}")]
    Write {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid settings JSON in {path}: {source}")]
    Parse {
        path: String,
        #[source]
        source: serde_json::Error,
    },
}

/// `settings.json`, compatible with Vencord's format.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    /// Plugin name -> settings, including the `enabled` boolean.
    #[serde(default)]
    pub plugins: BTreeMap<String, Map<String, Value>>,
    /// Every other top-level key (Vencord UI settings and unknown keys).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Result of importing a Vencord `settings.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Plugins known to KindCord whose settings were imported.
    pub imported: Vec<String>,
    /// Plugin entries in the Vencord file that no ported plugin uses.
    pub skipped: Vec<String>,
}

impl Settings {
    /// Load settings from disk. A missing file gives default settings.
    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|source| SettingsError::Parse {
                path: path.display().to_string(),
                source,
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(SettingsError::Read {
                path: path.display().to_string(),
                source,
            }),
        }
    }

    /// Save settings as pretty JSON, creating parent directories.
    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| SettingsError::Write {
                path: path.display().to_string(),
                source,
            })?;
        }
        let text = serde_json::to_string_pretty(self).expect("settings always serialize");
        std::fs::write(path, text + "\n").map_err(|source| SettingsError::Write {
            path: path.display().to_string(),
            source,
        })
    }

    /// Raw settings map of one plugin.
    pub fn plugin(&self, name: &str) -> Option<&Map<String, Value>> {
        self.plugins.get(name)
    }

    /// Whether a plugin is enabled. An explicit user value wins over the default.
    pub fn is_enabled(&self, name: &str, default_enabled: bool) -> bool {
        self.plugins
            .get(name)
            .and_then(|entry| entry.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(default_enabled)
    }

    /// Persist an enable/disable choice for a plugin.
    pub fn set_enabled(&mut self, name: &str, enabled: bool) {
        self.plugins
            .entry(name.to_string())
            .or_default()
            .insert("enabled".to_string(), Value::Bool(enabled));
    }

    /// Merge plugin defaults with user values. User values win; `enabled` is
    /// handled separately and is not part of the returned map.
    pub fn effective_plugin_settings(
        &self,
        name: &str,
        defaults: &Map<String, Value>,
    ) -> Map<String, Value> {
        let mut merged = defaults.clone();
        if let Some(user) = self.plugins.get(name) {
            for (key, value) in user {
                if key != "enabled" {
                    merged.insert(key.clone(), value.clone());
                }
            }
        }
        merged
    }

    /// Import plugin settings from a Vencord `settings.json`.
    ///
    /// `known_plugins` lists the plugin names ported to KindCord. For each
    /// one present in `vencord`, its whole entry (enable state and settings,
    /// using the same keys as Vencord) is copied. Entries of plugins that are
    /// not ported are reported in [`ImportReport::skipped`].
    pub fn import_vencord(&mut self, vencord: &Settings, known_plugins: &[&str]) -> ImportReport {
        let mut report = ImportReport::default();
        for (name, plugin_settings) in &vencord.plugins {
            if known_plugins.contains(&name.as_str()) {
                self.plugins.insert(name.clone(), plugin_settings.clone());
                report.imported.push(name.clone());
            } else {
                report.skipped.push(name.clone());
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn load_missing_file_gives_defaults() {
        let dir = std::env::temp_dir().join(format!("kindcord-test-{}", std::process::id()));
        let settings = Settings::load(&dir.join("does-not-exist.json")).unwrap();
        assert!(settings.plugins.is_empty());
    }

    #[test]
    fn roundtrip_preserves_vencord_keys() {
        let dir = std::env::temp_dir().join(format!("kindcord-rt-{}", std::process::id()));
        let path = dir.join("settings.json");
        let original = json!({
            "autoUpdate": false,
            "plugins": {
                "ClearURLs": { "enabled": true },
                "NoReplyMention": { "enabled": true, "userList": "42", "shouldPingListed": false }
            }
        });
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, original.to_string()).unwrap();

        let mut settings = Settings::load(&path).unwrap();
        assert_eq!(settings.extra.get("autoUpdate"), Some(&json!(false)));
        assert!(settings.is_enabled("ClearURLs", false));

        settings.set_enabled("SilentTyping", true);
        settings.save(&path).unwrap();

        let reloaded = Settings::load(&path).unwrap();
        assert_eq!(reloaded.extra.get("autoUpdate"), Some(&json!(false)));
        assert!(reloaded.is_enabled("SilentTyping", false));
        assert_eq!(
            reloaded.plugins["NoReplyMention"].get("userList"),
            Some(&json!("42"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_copies_known_plugins_only() {
        let vencord: Settings = serde_json::from_value(json!({
            "plugins": {
                "ClearURLs": { "enabled": true },
                "FakeNitro": { "enabled": true, "something": 1 }
            }
        }))
        .unwrap();
        let mut ours = Settings::default();
        let report = ours.import_vencord(&vencord, &["ClearURLs"]);
        assert_eq!(report.imported, vec!["ClearURLs".to_string()]);
        assert_eq!(report.skipped, vec!["FakeNitro".to_string()]);
        assert!(ours.is_enabled("ClearURLs", false));
        assert!(ours.plugin("FakeNitro").is_none());
    }

    #[test]
    fn effective_settings_merge_defaults_and_overrides() {
        let mut settings = Settings::default();
        settings.plugins.insert(
            "P".into(),
            serde_json::from_value(json!({ "enabled": true, "a": 2, "enabled2": 9 })).unwrap(),
        );
        let defaults: Map<String, Value> =
            serde_json::from_value(json!({ "a": 1, "b": 3 })).unwrap();
        let effective = settings.effective_plugin_settings("P", &defaults);
        assert_eq!(effective.get("a"), Some(&json!(2)));
        assert_eq!(effective.get("b"), Some(&json!(3)));
        assert!(!effective.contains_key("enabled"));
    }
}
