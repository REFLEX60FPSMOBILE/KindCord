//! Plugin registry and event dispatcher (the Rust counterpart of Vencord's
//! `PluginManager`).

use crate::events::{GatewayEvent, LocalResponse, RestRequest, Verdict};
use crate::plugin::{Plugin, PluginEnv, PluginMeta};
use crate::settings::Settings;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// Result of dispatching an event through all enabled plugins.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DispatchOutcome {
    /// At least one plugin modified the event.
    pub changed: bool,
    /// A plugin answered locally; the proxy must not forward the request.
    pub local_response: Option<LocalResponse>,
}

struct Entry {
    plugin: Box<dyn Plugin>,
    meta: PluginMeta,
    env: PluginEnv,
    /// Session enable state. Atomic so it can be toggled while the proxy is
    /// running (CLI startup, local web interface).
    enabled: AtomicBool,
}

/// Holds every registered plugin, its merged settings, and its enabled state.
///
/// Hooks run under a panic guard: a plugin that panics is disabled for the
/// rest of the session and the event continues with the next plugin, so a
/// broken plugin never takes the proxy (and the client connection) down.
///
/// Plugins can be enabled or disabled at runtime with [`PluginManager::set_enabled`].
pub struct PluginManager {
    settings: Settings,
    data_dir: PathBuf,
    entries: Vec<Entry>,
    index: HashMap<String, usize>,
    disabled_by_panic: Mutex<HashSet<String>>,
}

impl PluginManager {
    /// Build a manager from settings and a list of plugin instances.
    pub fn new(settings: Settings, data_dir: PathBuf, plugins: Vec<Box<dyn Plugin>>) -> Self {
        let mut entries = Vec::with_capacity(plugins.len());
        let mut index = HashMap::new();
        for plugin in plugins {
            let meta = plugin.meta();
            let defaults = plugin.default_settings();
            let effective = settings.effective_plugin_settings(meta.name, &defaults);
            let enabled = !meta.hidden && settings.is_enabled(meta.name, meta.enabled_by_default);
            let env = PluginEnv {
                name: meta.name.to_string(),
                settings: effective,
                data_dir: data_dir.join("plugins").join(sanitize_dir_name(meta.name)),
            };
            if index.contains_key(meta.name) {
                eprintln!(
                    "[kindcord] duplicate plugin name {:?}, keeping the first one",
                    meta.name
                );
                continue;
            }
            index.insert(meta.name.to_string(), entries.len());
            entries.push(Entry {
                plugin,
                meta,
                env,
                enabled: AtomicBool::new(enabled),
            });
        }

        // Enabling a plugin also enables its dependencies (like Vencord).
        loop {
            let mut changed = false;
            let to_enable: Vec<String> = entries
                .iter()
                .filter(|entry| entry.enabled.load(Ordering::Relaxed))
                .flat_map(|entry| entry.meta.dependencies.iter().map(|dep| dep.to_string()))
                .collect();
            for dep in to_enable {
                match index.get(&dep) {
                    Some(&idx) => {
                        if !entries[idx].enabled.load(Ordering::Relaxed)
                            && !entries[idx].meta.hidden
                        {
                            entries[idx].enabled.store(true, Ordering::Relaxed);
                            changed = true;
                        }
                    }
                    None => eprintln!(
                        "[kindcord] plugin {:?} depends on unknown plugin {:?}",
                        entries
                            .iter()
                            .find(|e| e.meta.dependencies.contains(&dep.as_str()))
                            .map(|e| e.meta.name)
                            .unwrap_or("?"),
                        dep
                    ),
                }
            }
            if !changed {
                break;
            }
        }

        Self {
            settings,
            data_dir,
            entries,
            index,
            disabled_by_panic: Mutex::new(HashSet::new()),
        }
    }

    /// The settings this manager was built with.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The data directory passed to plugins.
    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    /// Registered plugin names in registration order.
    pub fn plugin_names(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.meta.name).collect()
    }

    /// Metadata of a registered plugin.
    pub fn meta(&self, name: &str) -> Option<&PluginMeta> {
        self.index.get(name).map(|&idx| &self.entries[idx].meta)
    }

    /// Effective settings of a plugin (defaults merged with user values).
    pub fn plugin_env(&self, name: &str) -> Option<&PluginEnv> {
        self.index.get(name).map(|&idx| &self.entries[idx].env)
    }

    /// Whether a plugin is enabled in this session (after dependency resolution).
    pub fn is_enabled(&self, name: &str) -> bool {
        self.index
            .get(name)
            .is_some_and(|&idx| self.entries[idx].enabled.load(Ordering::Relaxed))
    }

    /// Enable or disable a plugin while the proxy is running.
    ///
    /// Enabling also enables its dependencies (like at startup) and clears a
    /// previous panic disable so the plugin gets a fresh chance. Disabling a
    /// plugin does not disable the plugins that depend on it. Returns `false`
    /// for unknown or hidden plugins.
    pub fn set_enabled(&self, name: &str, enabled: bool) -> bool {
        let Some(&idx) = self.index.get(name) else {
            return false;
        };
        if self.entries[idx].meta.hidden {
            return false;
        }
        if !enabled {
            self.entries[idx].enabled.store(false, Ordering::SeqCst);
            return true;
        }
        if let Ok(mut set) = self.disabled_by_panic.lock() {
            set.remove(name);
        }
        let mut stack = vec![idx];
        let mut seen = HashSet::new();
        while let Some(current) = stack.pop() {
            if !seen.insert(current) {
                continue;
            }
            let entry = &self.entries[current];
            if entry.meta.hidden {
                continue;
            }
            entry.enabled.store(true, Ordering::SeqCst);
            for dep in entry.meta.dependencies {
                if let Some(&dep_idx) = self.index.get(*dep) {
                    stack.push(dep_idx);
                }
            }
        }
        true
    }

    /// Whether a plugin was disabled after a panic during this session.
    pub fn disabled_by_panic(&self, name: &str) -> bool {
        self.disabled_by_panic
            .lock()
            .map(|set| set.contains(name))
            .unwrap_or(false)
    }

    /// Names of the plugins that are enabled and active right now.
    pub fn active_plugin_names(&self) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.enabled.load(Ordering::Relaxed) && !self.disabled_by_panic(&entry.meta.name)
            })
            .map(|entry| entry.meta.name)
            .collect()
    }

    fn is_session_disabled(&self, name: &str) -> bool {
        self.disabled_by_panic
            .lock()
            .map(|set| set.contains(name))
            .unwrap_or(false)
    }

    fn disable_after_panic(&self, name: &str, hook: &str, payload: Box<dyn std::any::Any + Send>) {
        let message = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".to_string());
        eprintln!("[kindcord] hook {hook}: plugin {name} panic: {message}; plugin disabled for this session");
        if let Ok(mut set) = self.disabled_by_panic.lock() {
            set.insert(name.to_string());
        }
    }

    /// Run `on_rest_request` through every enabled plugin, in order.
    ///
    /// The first `Verdict::Drop` stops the chain and is returned as a local
    /// response.
    pub fn dispatch_rest_request(&self, req: &mut RestRequest) -> DispatchOutcome {
        let mut outcome = DispatchOutcome::default();
        for entry in &self.entries {
            if !entry.enabled.load(Ordering::Relaxed) || self.is_session_disabled(entry.meta.name) {
                continue;
            }
            let result = catch_unwind(AssertUnwindSafe(|| {
                entry.plugin.on_rest_request(&entry.env, req)
            }));
            match result {
                Ok(Verdict::Pass) => {}
                Ok(Verdict::Changed) => outcome.changed = true,
                Ok(Verdict::Drop { status, body }) => {
                    outcome.changed = true;
                    outcome.local_response = Some(LocalResponse { status, body });
                    break;
                }
                Err(payload) => {
                    self.disable_after_panic(entry.meta.name, "on_rest_request", payload)
                }
            }
        }
        outcome
    }

    /// Run `on_gateway_event` through every enabled plugin for a dispatch event.
    ///
    /// Returns whether any plugin reported a modification or a drop. A dropped
    /// event is reported as `GatewayOutcome { changed: true, dropped: true }`.
    pub fn dispatch_gateway_event(&self, name: &str, payload: &mut Value) -> GatewayOutcome {
        let mut outcome = GatewayOutcome::default();
        let mut event = GatewayEvent {
            name: name.to_string(),
            payload: std::mem::take(payload),
        };
        for entry in &self.entries {
            if !entry.enabled.load(Ordering::Relaxed) || self.is_session_disabled(entry.meta.name) {
                continue;
            }
            let result = catch_unwind(AssertUnwindSafe(|| {
                entry.plugin.on_gateway_event(&entry.env, &mut event)
            }));
            match result {
                Ok(Verdict::Pass) => {}
                Ok(Verdict::Changed) => outcome.changed = true,
                Ok(Verdict::Drop { .. }) => {
                    outcome.changed = true;
                    outcome.dropped = true;
                    break;
                }
                Err(payload) => {
                    self.disable_after_panic(entry.meta.name, "on_gateway_event", payload)
                }
            }
        }
        *payload = event.payload;
        outcome
    }

    /// Run `on_gateway_send` through every enabled plugin for a client payload.
    pub fn dispatch_gateway_send(&self, payload: &mut Value) -> GatewayOutcome {
        let mut outcome = GatewayOutcome::default();
        for entry in &self.entries {
            if !entry.enabled.load(Ordering::Relaxed) || self.is_session_disabled(entry.meta.name) {
                continue;
            }
            let result = catch_unwind(AssertUnwindSafe(|| {
                entry.plugin.on_gateway_send(&entry.env, payload)
            }));
            match result {
                Ok(Verdict::Pass) => {}
                Ok(Verdict::Changed) => outcome.changed = true,
                Ok(Verdict::Drop { .. }) => {
                    outcome.changed = true;
                    outcome.dropped = true;
                    break;
                }
                Err(payload) => {
                    self.disable_after_panic(entry.meta.name, "on_gateway_send", payload)
                }
            }
        }
        outcome
    }

    /// Default settings of all registered plugins (used by settings import).
    pub fn default_settings_by_name(&self) -> Map<String, Value> {
        self.entries
            .iter()
            .map(|entry| {
                (
                    entry.meta.name.to_string(),
                    Value::Object(entry.env.settings.clone()),
                )
            })
            .collect()
    }
}

/// Result of dispatching a Gateway payload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GatewayOutcome {
    /// A plugin modified the payload.
    pub changed: bool,
    /// A plugin dropped the payload.
    pub dropped: bool,
}

fn sanitize_dir_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::PluginMeta;
    use serde_json::json;

    struct DropTyping;
    impl Plugin for DropTyping {
        fn meta(&self) -> PluginMeta {
            PluginMeta::new("DropTyping", "test")
        }
        fn on_rest_request(&self, _env: &PluginEnv, req: &mut RestRequest) -> Verdict {
            if req.typing_channel_id().is_some() {
                Verdict::Drop {
                    status: 204,
                    body: None,
                }
            } else {
                Verdict::Pass
            }
        }
    }

    struct DependsOnDrop;
    impl Plugin for DependsOnDrop {
        fn meta(&self) -> PluginMeta {
            let mut meta = PluginMeta::new("DependsOnDrop", "test");
            meta.dependencies = &["DropTyping"];
            meta
        }
    }

    struct Panics {
        calls: std::sync::atomic::AtomicUsize,
    }
    impl Plugin for Panics {
        fn meta(&self) -> PluginMeta {
            PluginMeta::new("Panics", "test")
        }
        fn on_gateway_event(&self, _env: &PluginEnv, _event: &mut GatewayEvent) -> Verdict {
            let n = self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                panic!("boom");
            }
            Verdict::Changed
        }
    }

    fn req(method: &str, path: &str) -> RestRequest {
        RestRequest {
            method: method.into(),
            host: "discord.com".into(),
            path: path.into(),
            query: None,
            content_type: Some("application/json".into()),
            body: Some(b"{}".to_vec()),
        }
    }

    #[test]
    fn drop_stops_chain_with_local_response() {
        let mut settings = Settings::default();
        settings.set_enabled("DropTyping", true);
        let manager = PluginManager::new(settings, PathBuf::from("/tmp/vc-test"), vec![Box::new(DropTyping)]);
        let mut typing = req("POST", "/api/v9/channels/42/typing");
        let outcome = manager.dispatch_rest_request(&mut typing);
        assert_eq!(
            outcome.local_response,
            Some(LocalResponse {
                status: 204,
                body: None
            })
        );
        let mut other = req("POST", "/api/v9/channels/42/messages");
        assert_eq!(manager.dispatch_rest_request(&mut other).local_response, None);
    }

    #[test]
    fn enabling_plugin_enables_dependencies() {
        let mut settings = Settings::default();
        settings.set_enabled("DependsOnDrop", true);
        let manager = PluginManager::new(
            settings,
            PathBuf::from("/tmp/vc-test"),
            vec![Box::new(DropTyping), Box::new(DependsOnDrop)],
        );
        assert!(manager.is_enabled("DependsOnDrop"));
        assert!(manager.is_enabled("DropTyping"));
    }

    #[test]
    fn panicking_plugin_is_disabled_for_session() {
        let mut settings = Settings::default();
        settings.set_enabled("Panics", true);
        let manager = PluginManager::new(
            settings,
            PathBuf::from("/tmp/vc-test"),
            vec![Box::new(Panics {
                calls: std::sync::atomic::AtomicUsize::new(0),
            })],
        );
        let mut payload = json!({"op": 0, "t": "MESSAGE_CREATE", "d": {}});
        let first = manager.dispatch_gateway_event("MESSAGE_CREATE", &mut payload);
        assert!(!first.changed);
        assert!(manager.disabled_by_panic("Panics"));
        let second = manager.dispatch_gateway_event("MESSAGE_CREATE", &mut payload);
        assert!(!second.changed);
        assert!(manager.active_plugin_names().is_empty());
    }

    #[test]
    fn effective_settings_reach_plugin_env() {
        let mut settings = Settings::default();
        settings.set_enabled("Check", true);
        settings
            .plugins
            .get_mut("Check")
            .unwrap()
            .insert("answer".into(), json!(42));
        struct Check;
        impl Plugin for Check {
            fn meta(&self) -> PluginMeta {
                PluginMeta::new("Check", "test")
            }
            fn default_settings(&self) -> Map<String, Value> {
                serde_json::from_value(json!({"answer": 1, "other": true})).unwrap()
            }
            fn on_gateway_event(&self, env: &PluginEnv, _event: &mut GatewayEvent) -> Verdict {
                assert_eq!(env.u64("answer", 0), 42);
                assert!(env.bool("other", false));
                assert_eq!(env.settings.get("enabled"), None);
                Verdict::Changed
            }
        }
        settings.set_enabled("Check", true);
        let manager = PluginManager::new(settings, PathBuf::from("/tmp/vc-test"), vec![Box::new(Check)]);
        let mut payload = json!({"op": 0, "t": "X", "d": {}});
        assert!(manager.dispatch_gateway_event("X", &mut payload).changed);
    }

    #[test]
    fn hot_toggle_enables_dependencies_and_resets_panics() {
        let manager = PluginManager::new(
            Settings::default(),
            PathBuf::from("/tmp/vc-test"),
            vec![
                Box::new(DropTyping),
                Box::new(DependsOnDrop),
                Box::new(Panics {
                    calls: std::sync::atomic::AtomicUsize::new(0),
                }),
            ],
        );
        assert!(!manager.is_enabled("DependsOnDrop"));
        let mut typing = req("POST", "/api/v9/channels/42/typing");
        assert_eq!(manager.dispatch_rest_request(&mut typing).local_response, None);

        // Enabling at runtime enables dependencies too.
        assert!(manager.set_enabled("DependsOnDrop", true));
        assert!(manager.is_enabled("DependsOnDrop"));
        assert!(manager.is_enabled("DropTyping"));
        assert!(manager.dispatch_rest_request(&mut typing).local_response.is_some());

        // Disabling stops the hook immediately; re-enabling restores it.
        assert!(manager.set_enabled("DropTyping", false));
        assert!(!manager.is_enabled("DropTyping"));
        assert_eq!(manager.dispatch_rest_request(&mut typing).local_response, None);
        assert!(manager.set_enabled("DropTyping", true));
        assert!(manager.dispatch_rest_request(&mut typing).local_response.is_some());

        assert!(!manager.set_enabled("Nope", true));

        // A plugin disabled by a panic gets a fresh chance when re-enabled.
        assert!(manager.set_enabled("Panics", true));
        let mut payload = json!({"op": 0, "t": "X", "d": {}});
        let _ = manager.dispatch_gateway_event("X", &mut payload);
        assert!(manager.disabled_by_panic("Panics"));
        assert!(manager.set_enabled("Panics", false));
        assert!(manager.set_enabled("Panics", true));
        assert!(!manager.disabled_by_panic("Panics"));
        assert!(manager.dispatch_gateway_event("X", &mut payload).changed);
    }
}
