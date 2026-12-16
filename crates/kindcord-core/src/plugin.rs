//! The Rust equivalent of Vencord's `definePlugin`.

use crate::events::{GatewayEvent, RestRequest, Verdict};
use serde_json::{Map, Value};
use std::path::PathBuf;

/// Static metadata of a plugin, matching Vencord's plugin definition fields.
#[derive(Debug, Clone)]
pub struct PluginMeta {
    /// Unique name. Matches the Vencord plugin name so settings import 1:1.
    pub name: &'static str,
    pub description: &'static str,
    pub authors: &'static [&'static str],
    pub tags: &'static [&'static str],
    /// Other plugins that must be enabled when this one is enabled.
    pub dependencies: &'static [&'static str],
    /// Enabled when the user has no explicit setting for it.
    pub enabled_by_default: bool,
    /// Hidden from listings (internal helpers).
    pub hidden: bool,
}

impl PluginMeta {
    /// Create metadata with the given name and description, no authors or tags.
    pub const fn new(name: &'static str, description: &'static str) -> Self {
        Self {
            name,
            description,
            authors: &[],
            tags: &[],
            dependencies: &[],
            enabled_by_default: false,
            hidden: false,
        }
    }
}

/// Per-plugin runtime environment handed to hooks.
#[derive(Debug, Clone)]
pub struct PluginEnv {
    /// Plugin name.
    pub name: String,
    /// Default settings merged with the user's settings from `settings.json`.
    pub settings: Map<String, Value>,
    /// Directory the plugin may use for its own files.
    pub data_dir: PathBuf,
}

impl PluginEnv {
    pub fn value(&self, key: &str) -> Option<&Value> {
        self.settings.get(key)
    }

    pub fn bool(&self, key: &str, default: bool) -> bool {
        self.settings
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }

    pub fn string(&self, key: &str, default: &str) -> String {
        self.settings
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_string()
    }

    pub fn u64(&self, key: &str, default: u64) -> u64 {
        self.settings
            .get(key)
            .and_then(Value::as_u64)
            .unwrap_or(default)
    }
}

/// A Vencord plugin, rewritten in Rust.
///
/// Hooks take `&self`; plugins keep mutable state behind a `Mutex`. That lets
/// the proxy clone handlers freely while all of them share one plugin runtime.
pub trait Plugin: Send + Sync + 'static {
    /// Static plugin metadata.
    fn meta(&self) -> PluginMeta;

    /// Default values of this plugin's settings, using Vencord's setting keys.
    fn default_settings(&self) -> Map<String, Value> {
        Map::new()
    }

    /// Called for every outgoing Discord REST API request.
    fn on_rest_request(&self, _env: &PluginEnv, _req: &mut RestRequest) -> Verdict {
        Verdict::Pass
    }

    /// Called for every Gateway dispatch event (`op: 0`) sent by Discord.
    fn on_gateway_event(&self, _env: &PluginEnv, _event: &mut GatewayEvent) -> Verdict {
        Verdict::Pass
    }

    /// Called for every Gateway payload sent by the client (identify, presence, ...).
    fn on_gateway_send(&self, _env: &PluginEnv, _payload: &mut Value) -> Verdict {
        Verdict::Pass
    }
}
