//! Built-in local web interface: plugin toggles and MessageLogger history.
//!
//! Serves one self-contained HTML page and a small JSON API on 127.0.0.1 (a
//! random port by default). There are no external assets and no
//! authentication: keep the listen address on localhost.
//!
//! API:
//! - `GET  /api/status` — version, active plugins, paths;
//! - `GET  /api/plugins` — plugin metadata and state;
//! - `POST /api/plugins/{name}` with `{"enabled": bool}` — toggle a plugin
//!   live and persist it in `settings.json`;
//! - `GET  /api/messages?q=&type=&limit=` — MessageLogger entries, newest first.

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use kindcord_core::{PluginManager, Settings};

const INDEX_HTML: &str = include_str!("web/index.html");
const DEFAULT_MESSAGE_LIMIT: usize = 100;
const MAX_MESSAGE_LIMIT: usize = 500;

/// Errors returned when starting the web interface.
#[derive(Debug, Error)]
pub enum WebUiError {
    #[error("could not bind the web interface on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
}

/// Configuration of the local web interface.
pub struct WebUiConfig {
    /// Address to listen on. Use port `0` to pick a free port.
    pub listen: SocketAddr,
    /// Plugin runtime whose plugins can be toggled live.
    pub manager: Arc<PluginManager>,
    /// `settings.json` file updated when a plugin is toggled. `None` keeps
    /// changes for the current session only.
    pub settings_path: Option<PathBuf>,
    /// MessageLogger history file (`messages.jsonl`).
    pub messages_log: PathBuf,
}

/// A running web interface. Shut it down with [`RunningWebUi::shutdown`], or
/// let it stop when dropped.
pub struct RunningWebUi {
    addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl RunningWebUi {
    /// Local address the interface listens on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// URL to open in a browser.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Stop the server and wait for it to finish.
    pub async fn shutdown(mut self) {
        if let Some(signal) = self.shutdown.take() {
            let _ = signal.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for RunningWebUi {
    fn drop(&mut self) {
        if let Some(signal) = self.shutdown.take() {
            let _ = signal.send(());
        }
    }
}

#[derive(Clone)]
struct AppState {
    manager: Arc<PluginManager>,
    settings_path: Option<PathBuf>,
    messages_log: PathBuf,
    settings_lock: Arc<Mutex<()>>,
}

/// Start the local web interface and return once it is listening.
pub async fn start_web_ui(config: WebUiConfig) -> Result<RunningWebUi, WebUiError> {
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|source| WebUiError::Bind {
            addr: config.listen,
            source,
        })?;
    let addr = listener.local_addr().map_err(|source| WebUiError::Bind {
        addr: config.listen,
        source,
    })?;

    let state = AppState {
        manager: config.manager,
        settings_path: config.settings_path,
        messages_log: config.messages_log,
        settings_lock: Arc::new(Mutex::new(())),
    };
    let app = Router::new()
        .route("/", get(index))
        .route("/api/status", get(status))
        .route("/api/plugins", get(list_plugins))
        .route("/api/plugins/{name}", post(set_plugin))
        .route("/api/messages", get(list_messages))
        .fallback(not_found)
        .with_state(state);

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let result = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await;
        if let Err(err) = result {
            eprintln!("[kindcord] web interface stopped with an error: {err}");
        }
    });

    Ok(RunningWebUi {
        addr,
        shutdown: Some(shutdown_tx),
        task: Some(task),
    })
}

async fn index() -> impl IntoResponse {
    Html(INDEX_HTML)
}

async fn not_found() -> Response {
    error_response(StatusCode::NOT_FOUND, "route inconnue")
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn plugin_json(manager: &PluginManager, name: &str) -> Option<Value> {
    let meta = manager.meta(name)?;
    let enabled = manager.is_enabled(name);
    let disabled_by_panic = manager.disabled_by_panic(name);
    Some(json!({
        "name": meta.name,
        "description": meta.description,
        "authors": meta.authors,
        "tags": meta.tags,
        "enabled": enabled,
        "disabledByPanic": disabled_by_panic,
        "active": enabled && !disabled_by_panic,
    }))
}

async fn status(State(state): State<AppState>) -> Json<Value> {
    Json(json!({
        "name": "KindCord",
        "version": env!("CARGO_PKG_VERSION"),
        "activePlugins": state.manager.active_plugin_names(),
        "settingsPath": state.settings_path.as_ref().map(|path| path.display().to_string()),
        "messageLog": state.messages_log.display().to_string(),
    }))
}

async fn list_plugins(State(state): State<AppState>) -> Json<Value> {
    let plugins: Vec<Value> = state
        .manager
        .plugin_names()
        .iter()
        .filter_map(|name| plugin_json(&state.manager, name))
        .collect();
    Json(json!({ "plugins": plugins }))
}

async fn set_plugin(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    Json(body): Json<Value>,
) -> Response {
    let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
        return error_response(StatusCode::BAD_REQUEST, "champ 'enabled' booléen attendu");
    };
    if state.manager.meta(&name).is_none() {
        return error_response(StatusCode::NOT_FOUND, format!("plugin inconnu : {name}"));
    }
    if !state.manager.set_enabled(&name, enabled) {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!("impossible de modifier {name}"),
        );
    }

    // Persist the choice. Loading the file again keeps settings changed by
    // hand or by the CLI while the proxy is running.
    let mut warning: Option<String> = None;
    if let Some(path) = &state.settings_path {
        let _guard = state
            .settings_lock
            .lock()
            .unwrap_or_else(|inner| inner.into_inner());
        let saved: Result<(), String> = (|| {
            let mut settings = Settings::load(path).map_err(|err| err.to_string())?;
            settings.set_enabled(&name, enabled);
            settings.save(path).map_err(|err| err.to_string())
        })();
        if let Err(err) = saved {
            warning = Some(format!(
                "modifié pour cette session, mais settings.json non enregistré : {err}"
            ));
        }
    }

    let mut plugin = plugin_json(&state.manager, &name).unwrap_or(Value::Null);
    if let Some(warning) = warning {
        plugin["warning"] = Value::String(warning);
    }
    Json(json!({ "ok": true, "plugin": plugin })).into_response()
}

#[derive(Debug, Default, Deserialize)]
struct MessagesQuery {
    q: Option<String>,
    limit: Option<usize>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

fn entry_matches(entry: &Value, needle: &str) -> bool {
    let message = &entry["message"];
    [
        &message["content"],
        &message["author_name"],
        &message["author_id"],
        &message["channel_id"],
        &message["guild_id"],
        &entry["id"],
        &entry["channel_id"],
        &entry["previous_content"],
        &entry["new_content"],
    ]
    .iter()
    .filter_map(|value| value.as_str())
    .any(|text| text.to_lowercase().contains(needle))
}

async fn list_messages(
    State(state): State<AppState>,
    Query(query): Query<MessagesQuery>,
) -> Json<Value> {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_MESSAGE_LIMIT)
        .clamp(1, MAX_MESSAGE_LIMIT);
    let needle = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_lowercase);
    let kind = query
        .kind
        .as_deref()
        .filter(|kind| *kind == "edit" || *kind == "delete");

    let exists = state.messages_log.is_file();
    let text = std::fs::read_to_string(&state.messages_log).unwrap_or_default();
    let mut entries: Vec<Value> = Vec::new();
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !entry.is_object() {
            continue;
        }
        if let Some(kind) = kind {
            if entry.get("type").and_then(Value::as_str) != Some(kind) {
                continue;
            }
        }
        if let Some(needle) = &needle {
            if !entry_matches(&entry, needle) {
                continue;
            }
        }
        entries.push(entry);
    }
    let total = entries.len();
    entries.reverse();
    entries.truncate(limit);

    Json(json!({
        "entries": entries,
        "total": total,
        "returned": entries.len(),
        "limit": limit,
        "logPath": state.messages_log.display().to_string(),
        "exists": exists,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_content_author_and_ids() {
        let delete = json!({
            "type": "delete", "id": "m1", "channel_id": "c1", "at": 1,
            "message": {
                "id": "m1", "channel_id": "c1", "guild_id": "g1",
                "author_id": "u1", "author_name": "Alice", "content": "Bonjour le Monde"
            }
        });
        assert!(entry_matches(&delete, "bonjour"));
        assert!(entry_matches(&delete, "alice"));
        assert!(entry_matches(&delete, "u1"));
        assert!(entry_matches(&delete, "g1"));
        assert!(!entry_matches(&delete, "absent"));

        let edit = json!({
            "type": "edit", "id": "m2", "channel_id": "c2", "at": 2,
            "previous_content": "avant", "new_content": "après"
        });
        assert!(entry_matches(&edit, "avant"));
        assert!(entry_matches(&edit, "après"));
        assert!(!entry_matches(&edit, "bonjour"));
    }
}
