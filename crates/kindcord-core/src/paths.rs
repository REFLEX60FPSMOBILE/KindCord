//! Default config and data directories, per operating system.
//!
//! Also defines the Unix datagram socket path used by the optional native
//! input bridge (`kindcord-inject`).

use std::path::PathBuf;

const APP_DIR: &str = "kindcord";

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn home_dir() -> Option<PathBuf> {
    env_path("HOME").or_else(|| env_path("USERPROFILE"))
}

/// Directory for `settings.json` and the local CA.
///
/// - Linux: `$XDG_CONFIG_HOME/kindcord` or `~/.config/kindcord`
/// - macOS: `~/Library/Application Support/kindcord`
/// - Windows: `%APPDATA%\kindcord`
pub fn config_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        if let Some(appdata) = env_path("APPDATA") {
            return appdata.join(APP_DIR);
        }
    } else if cfg!(target_os = "macos") {
        if let Some(home) = home_dir() {
            return home.join("Library/Application Support").join(APP_DIR);
        }
    }
    if let Some(xdg) = env_path("XDG_CONFIG_HOME") {
        return xdg.join(APP_DIR);
    }
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join(APP_DIR)
}

/// Default settings file path (`<config_dir>/settings.json`).
pub fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

/// Directory for plugin data (message history, caches).
///
/// - Linux: `$XDG_DATA_HOME/kindcord` or `~/.local/share/kindcord`
/// - macOS: `~/Library/Application Support/kindcord/data`
/// - Windows: `%LOCALAPPDATA%\kindcord\data`
pub fn data_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        if let Some(local) = env_path("LOCALAPPDATA") {
            return local.join(APP_DIR).join("data");
        }
    } else if cfg!(target_os = "macos") {
        if let Some(home) = home_dir() {
            return home.join("Library/Application Support").join(APP_DIR).join("data");
        }
    }
    if let Some(xdg) = env_path("XDG_DATA_HOME") {
        return xdg.join(APP_DIR);
    }
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".local/share")
        .join(APP_DIR)
}

/// Directory holding the local CA certificate and private key.
pub fn ca_dir() -> PathBuf {
    config_dir().join("ca")
}

/// Unix datagram socket shared with the optional native input bridge
/// (`kindcord-inject`). `kindcord-inject` has its own copy of this logic so it
/// stays free of dependencies; keep both in sync.
pub fn inject_socket_path() -> PathBuf {
    if let Some(path) = env_path("KINDCORD_INJECT_SOCKET") {
        return path;
    }
    if let Some(runtime) = env_path("XDG_RUNTIME_DIR") {
        return runtime.join("kindcord.sock");
    }
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "user".to_string());
    let user: String = user
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    std::env::temp_dir().join(format!("kindcord-{user}.sock"))
}
