//! Port of Vencord's MessageLogger plugin (history part).
//!
//! Original: `src/plugins/messageLogger/index.tsx` by Vendicated and contributors
//! (GPL-3.0-or-later).
//!
//! Vencord keeps deleted messages and edit history in the client's message store
//! and renders them inline. Phoenix has no JavaScript to patch, so KindCord
//! cannot change the chat rendering. It keeps the same history on disk instead:
//! every logged edit and deletion is appended as one JSON line to
//! `<data_dir>/plugins/MessageLogger/messages.jsonl`.
//!
//! Settings keep Vencord's names and defaults: `logDeletes`, `logEdits`,
//! `ignoreBots`, `ignoreSelf`, `ignoreUsers`, `ignoreChannels`, `ignoreGuilds`.
//! UI-only settings (`deleteStyle`, `collapseDeleted`, `inlineEdits`, ...) are
//! accepted so an imported Vencord `settings.json` loads cleanly, but they have
//! no effect on the proxy.
//!
//! Real-time marker in the client: when `keepDeletedInClient` is on (default),
//! a deleted message that is tracked in memory is not forwarded as
//! `MESSAGE_DELETE`. The plugin replaces the event with a synthetic
//! `MESSAGE_UPDATE` (same sequence number) built from the cached message, with
//! content prefixed by `[Supprimé] ` and an `edited_timestamp` set to the
//! deletion time. Clients that keep the message in memory update it in place
//! instead of removing it. Bulk deletes (`MESSAGE_DELETE_BULK`) and messages
//! not seen in this session pass through unchanged.

use crate::util::list_setting_contains;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use kindcord_core::{GatewayEvent, Plugin, PluginEnv, PluginMeta, Verdict};

const MAX_TRACKED_MESSAGES: usize = 5000;
const EPHEMERAL_FLAG: u64 = 64;

#[derive(Clone)]
struct TrackedMessage {
    id: String,
    channel_id: String,
    guild_id: Option<String>,
    author_id: String,
    author_name: String,
    author_bot: bool,
    content: String,
    timestamp: Value,
    flags: u64,
    attachments: Vec<Value>,
    deleted: bool,
    edit_history: Vec<EditEntry>,
    /// Full last known message object from MESSAGE_CREATE (updated on edits),
    /// reused to build the synthetic `[Supprimé]` MESSAGE_UPDATE.
    raw: Value,
}

#[derive(Clone)]
struct EditEntry {
    timestamp: Value,
    content: String,
}

impl TrackedMessage {
    fn snapshot(&self) -> Value {
        json!({
            "id": self.id,
            "channel_id": self.channel_id,
            "guild_id": self.guild_id,
            "author_id": self.author_id,
            "author_name": self.author_name,
            "author_bot": self.author_bot,
            "content": self.content,
            "timestamp": self.timestamp,
            "flags": self.flags,
            "attachments": self.attachments,
            "deleted": self.deleted,
            "edit_history": self.edit_history.iter().map(|edit| json!({
                "timestamp": edit.timestamp,
                "content": edit.content
            })).collect::<Vec<_>>()
        })
    }
}

#[derive(Default)]
struct LoggerState {
    current_user: Option<String>,
    messages: HashMap<String, TrackedMessage>,
    order: VecDeque<String>,
    channel_guild: HashMap<String, String>,
    channel_parent: HashMap<String, String>,
}

impl LoggerState {
    fn track(&mut self, message: TrackedMessage) {
        if self
            .messages
            .insert(message.id.clone(), message.clone())
            .is_none()
        {
            self.order.push_back(message.id);
            while self.order.len() > MAX_TRACKED_MESSAGES {
                if let Some(oldest) = self.order.pop_front() {
                    self.messages.remove(&oldest);
                }
            }
        }
    }

    fn learn_channel(&mut self, channel: &Value) {
        let Some(id) = channel.get("id").and_then(Value::as_str) else {
            return;
        };
        if let Some(guild_id) = channel.get("guild_id").and_then(Value::as_str) {
            self.channel_guild.insert(id.to_string(), guild_id.to_string());
        }
        if let Some(parent_id) = channel.get("parent_id").and_then(Value::as_str) {
            self.channel_parent.insert(id.to_string(), parent_id.to_string());
        }
    }
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Current UTC time as an ISO 8601 timestamp (`YYYY-MM-DDTHH:MM:SS.000Z`),
/// as Discord expects in `edited_timestamp`.
fn iso8601_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (hour, minute, second) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.000Z")
}

fn parse_message(data: &Value, state: &LoggerState) -> Option<TrackedMessage> {
    let id = data.get("id")?.as_str()?.to_string();
    let author = data.get("author")?;
    let author_id = author.get("id")?.as_str()?.to_string();
    let channel_id = data
        .get("channel_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let guild_id = data
        .get("guild_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| state.channel_guild.get(&channel_id).cloned());
    let content = data
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let timestamp = data.get("timestamp").cloned().unwrap_or(Value::Null);
    let author_name = author
        .get("global_name")
        .and_then(Value::as_str)
        .or_else(|| author.get("username").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let flags = data.get("flags").and_then(Value::as_u64).unwrap_or(0);
    let attachments = data
        .get("attachments")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Some(TrackedMessage {
        id,
        channel_id,
        guild_id,
        author_id,
        author_name,
        author_bot: author.get("bot").and_then(Value::as_bool).unwrap_or(false),
        content,
        timestamp,
        flags,
        attachments,
        deleted: false,
        edit_history: Vec::new(),
        raw: data.clone(),
    })
}

/// MessageLogger plugin.
pub struct MessageLogger {
    state: Mutex<LoggerState>,
}

impl MessageLogger {
    /// Create the plugin.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(LoggerState::default()),
        }
    }

    /// Vencord's `shouldIgnore` for bots, self, users, channels and guilds.
    fn is_ignored(&self, env: &PluginEnv, state: &LoggerState, message: &TrackedMessage) -> bool {
        let ignore_bots = env.bool("ignoreBots", true);
        let ignore_self = env.bool("ignoreSelf", false);
        let ignore_users = env.string("ignoreUsers", "");
        let ignore_channels = env.string("ignoreChannels", "");
        let ignore_guilds = env.string("ignoreGuilds", "");

        if ignore_bots && message.author_bot {
            return true;
        }
        if ignore_self && state.current_user.as_deref() == Some(message.author_id.as_str()) {
            return true;
        }
        if list_setting_contains(&ignore_users, &message.author_id) {
            return true;
        }
        if list_setting_contains(&ignore_channels, &message.channel_id) {
            return true;
        }
        if let Some(parent_id) = state.channel_parent.get(&message.channel_id) {
            if list_setting_contains(&ignore_channels, parent_id) {
                return true;
            }
        }
        if let Some(guild_id) = &message.guild_id {
            if list_setting_contains(&ignore_guilds, guild_id) {
                return true;
            }
        }
        false
    }

    fn append_log(&self, env: &PluginEnv, entry: &Value) {
        if let Err(err) = std::fs::create_dir_all(&env.data_dir) {
            eprintln!("[kindcord] MessageLogger: cannot create data dir: {err}");
            return;
        }
        let path = env.data_dir.join("messages.jsonl");
        let line = match serde_json::to_string(entry) {
            Ok(line) => line,
            Err(err) => {
                eprintln!("[kindcord] MessageLogger: cannot encode log entry: {err}");
                return;
            }
        };
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(mut file) => {
                if let Err(err) = writeln!(file, "{line}") {
                    eprintln!("[kindcord] MessageLogger: cannot write {}: {err}", path.display());
                }
            }
            Err(err) => eprintln!(
                "[kindcord] MessageLogger: cannot open {}: {err}",
                path.display()
            ),
        }
    }

    #[cfg(test)]
    fn log_path_for_tests(env: &PluginEnv) -> std::path::PathBuf {
        env.data_dir.join("messages.jsonl")
    }

    fn handle_ready(&self, env: &PluginEnv, data: &Value) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let _ = env;
        state.current_user = data
            .get("user")
            .and_then(|user| user.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        for key in ["guilds", "private_channels"] {
            if let Some(channels) = data.get(key).and_then(Value::as_array) {
                for item in channels {
                    if item.get("channels").is_some() {
                        if let Some(guild_id) = item.get("id").and_then(Value::as_str) {
                            if let Some(guild_channels) = item.get("channels").and_then(Value::as_array) {
                                for channel in guild_channels {
                                    if let Some(channel_id) = channel.get("id").and_then(Value::as_str) {
                                        state
                                            .channel_guild
                                            .insert(channel_id.to_string(), guild_id.to_string());
                                    }
                                    state.learn_channel(channel);
                                }
                            }
                        }
                    } else {
                        state.learn_channel(item);
                    }
                }
            }
        }
    }

    fn handle_guild_create(&self, data: &Value) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let Some(guild_id) = data.get("id").and_then(Value::as_str) else {
            return;
        };
        for key in ["channels", "threads"] {
            if let Some(channels) = data.get(key).and_then(Value::as_array) {
                for channel in channels {
                    if let Some(channel_id) = channel.get("id").and_then(Value::as_str) {
                        state
                            .channel_guild
                            .insert(channel_id.to_string(), guild_id.to_string());
                    }
                    state.learn_channel(channel);
                }
            }
        }
    }

    fn handle_channel_update(&self, data: &Value) {
        if let Ok(mut state) = self.state.lock() {
            state.learn_channel(data);
        }
    }

    fn handle_message_create(&self, env: &PluginEnv, data: &Value) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let Some(message) = parse_message(data, &state) else {
            return;
        };
        if self.is_ignored(env, &state, &message) {
            return;
        }
        state.track(message);
    }

    fn handle_message_update(&self, env: &PluginEnv, data: &Value) {
        let id = match data.get("id").and_then(Value::as_str) {
            Some(id) => id.to_string(),
            None => return,
        };
        let Ok(mut state) = self.state.lock() else {
            return;
        };

        let existing = state.messages.get(&id).cloned();
        let Some(mut tracked) = existing else {
            // Unknown message (e.g. from before the proxy started): only track
            // it if the update carries a full message; there is no old content
            // to log as an edit.
            if data.get("content").is_some() && data.get("author").is_some() {
                if let Some(message) = parse_message(data, &state) {
                    if !self.is_ignored(env, &state, &message) {
                        state.track(message);
                    }
                }
            }
            return;
        };

        let Some(new_content) = data.get("content").and_then(Value::as_str) else {
            // Partial update (e.g. embed refresh) without new content.
            return;
        };

        let log_edits = env.bool("logEdits", true);
        let ignored = self.is_ignored(env, &state, &tracked);
        let mut edit_event: Option<Value> = None;
        if new_content != tracked.content {
            if log_edits && !ignored {
                let timestamp = data
                    .get("edited_timestamp")
                    .cloned()
                    .filter(|value| !value.is_null())
                    .unwrap_or_else(|| json!(now_millis()));
                edit_event = Some(json!({
                    "type": "edit",
                    "at": now_millis(),
                    "id": tracked.id,
                    "channel_id": tracked.channel_id,
                    "previous_content": tracked.content,
                    "new_content": new_content,
                    "edited_timestamp": timestamp,
                }));
                tracked.edit_history.push(EditEntry {
                    timestamp: timestamp.clone(),
                    content: tracked.content.clone(),
                });
            }
            tracked.content = new_content.to_string();
        }
        if let Some(attachments) = data.get("attachments").and_then(Value::as_array) {
            tracked.attachments = attachments.clone();
        }
        if let Some(timestamp) = data.get("timestamp").cloned().filter(|value| !value.is_null()) {
            tracked.timestamp = timestamp;
        }
        if let Some(raw) = tracked.raw.as_object_mut() {
            raw.insert("content".to_string(), Value::String(tracked.content.clone()));
            if let Some(edited) = data.get("edited_timestamp") {
                raw.insert("edited_timestamp".to_string(), edited.clone());
            }
            if let Some(flags) = data.get("flags") {
                raw.insert("flags".to_string(), flags.clone());
            }
            if let Some(attachments) = data.get("attachments") {
                raw.insert("attachments".to_string(), attachments.clone());
            }
        }
        state.messages.insert(id, tracked);

        if let Some(entry) = edit_event {
            self.append_log(env, &entry);
        }
    }

    fn handle_message_delete(&self, env: &PluginEnv, event: &mut GatewayEvent, bulk: bool) -> Verdict {
        let data = event.data().clone();
        let channel_id = data
            .get("channel_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let ids: Vec<String> = if bulk {
            data.get("ids")
                .and_then(Value::as_array)
                .map(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        } else {
            data.get("id")
                .and_then(Value::as_str)
                .map(|id| vec![id.to_string()])
                .unwrap_or_default()
        };

        let log_deletes = env.bool("logDeletes", true);
        let keep_in_client = !bulk && env.bool("keepDeletedInClient", true);
        let mut log_entries = Vec::new();
        let mut marked_update: Option<Value> = None;
        if let Ok(mut state) = self.state.lock() {
            for id in ids {
                let Some(mut tracked) = state.messages.get(&id).cloned() else {
                    continue;
                };
                let ephemeral = tracked.flags & EPHEMERAL_FLAG == EPHEMERAL_FLAG;
                let ignored = self.is_ignored(env, &state, &tracked);
                if ephemeral || ignored || !log_deletes {
                    state.messages.remove(&id);
                    continue;
                }
                tracked.deleted = true;
                if channel_id.is_some() {
                    tracked.channel_id = channel_id.clone().unwrap();
                }
                if keep_in_client && marked_update.is_none() {
                    marked_update = Some(build_deleted_update(&tracked));
                }
                state.messages.insert(id.clone(), tracked.clone());
                log_entries.push(json!({
                    "type": "delete",
                    "at": now_millis(),
                    "id": tracked.id,
                    "channel_id": tracked.channel_id,
                    "message": tracked.snapshot(),
                }));
            }
        }
        for entry in log_entries {
            self.append_log(env, &entry);
        }
        if let Some(update) = marked_update {
            if let Some(object) = event.payload.as_object_mut() {
                object.insert("t".to_string(), Value::String("MESSAGE_UPDATE".to_string()));
                object.insert("d".to_string(), update);
            }
            return Verdict::Changed;
        }
        Verdict::Pass
    }
}

/// Build the synthetic `MESSAGE_UPDATE` data for a deleted message. The cached
/// `MESSAGE_CREATE` object is reused so the client has every field it knows,
/// with a `[Supprimé] ` prefix and an `edited_timestamp` set to the deletion
/// time.
fn build_deleted_update(tracked: &TrackedMessage) -> Value {
    let mut message = if tracked.raw.is_object() {
        tracked.raw.clone()
    } else {
        json!({
            "id": tracked.id,
            "channel_id": tracked.channel_id,
            "author": {"id": tracked.author_id},
            "timestamp": tracked.timestamp,
            "attachments": tracked.attachments,
        })
    };
    let content = if tracked.content.is_empty() {
        "[Supprimé]".to_string()
    } else {
        format!("[Supprimé] {}", tracked.content)
    };
    if let Some(object) = message.as_object_mut() {
        object.insert("id".to_string(), Value::String(tracked.id.clone()));
        object.insert(
            "channel_id".to_string(),
            Value::String(tracked.channel_id.clone()),
        );
        object.insert("content".to_string(), Value::String(content));
        object.insert("edited_timestamp".to_string(), Value::String(iso8601_now()));
        if let Some(guild_id) = &tracked.guild_id {
            object
                .entry("guild_id")
                .or_insert_with(|| Value::String(guild_id.clone()));
        }
    }
    message
}

impl Default for MessageLogger {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for MessageLogger {
    fn meta(&self) -> PluginMeta {
        let mut meta = PluginMeta::new(
            "MessageLogger",
            "Logs deleted messages and edit history to a local file",
        );
        meta.authors = &["Vendicated", "Vencord contributors"];
        meta.tags = &["Utility"];
        meta
    }

    fn default_settings(&self) -> Map<String, Value> {
        serde_json::from_value(json!({
            "deleteStyle": "text",
            "logDeletes": true,
            "keepDeletedInClient": true,
            "collapseDeleted": false,
            "logEdits": true,
            "logDeletedAttachments": true,
            "inlineEdits": true,
            "ignoreBots": true,
            "ignoreSelf": false,
            "ignoreUsers": "",
            "ignoreChannels": "",
            "ignoreGuilds": ""
        }))
        .expect("valid default settings")
    }

    fn on_gateway_event(&self, env: &PluginEnv, event: &mut GatewayEvent) -> Verdict {
        match event.name.as_str() {
            "READY" => self.handle_ready(env, event.data()),
            "GUILD_CREATE" => self.handle_guild_create(event.data()),
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => {
                self.handle_channel_update(event.data())
            }
            "MESSAGE_CREATE" => self.handle_message_create(env, event.data()),
            "MESSAGE_UPDATE" => self.handle_message_update(env, event.data()),
            "MESSAGE_DELETE" => return self.handle_message_delete(env, event, false),
            "MESSAGE_DELETE_BULK" => return self.handle_message_delete(env, event, true),
            _ => {}
        }
        Verdict::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_env(settings: Value) -> PluginEnv {
        let dir = std::env::temp_dir().join(format!(
            "kindcord-ml-{}-{}",
            std::process::id(),
            DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut merged = serde_json::from_value::<Map<String, Value>>(
            serde_json::to_value(MessageLogger::new().default_settings()).unwrap(),
        )
        .unwrap();
        if let Some(overrides) = settings.as_object() {
            for (key, value) in overrides {
                merged.insert(key.clone(), value.clone());
            }
        }
        PluginEnv {
            name: "MessageLogger".into(),
            settings: merged,
            data_dir: dir,
        }
    }

    fn dispatch(plugin: &MessageLogger, env: &PluginEnv, name: &str, data: Value) -> (Verdict, Value) {
        let mut event = GatewayEvent {
            name: name.to_string(),
            payload: json!({"op": 0, "t": name, "s": 1, "d": data}),
        };
        let verdict = plugin.on_gateway_event(env, &mut event);
        (verdict, event.payload)
    }

    fn read_log(env: &PluginEnv) -> Vec<Value> {
        std::fs::read_to_string(MessageLogger::log_path_for_tests(env))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn logs_edits_and_deletes() {
        let plugin = MessageLogger::new();
        let env = test_env(json!({}));
        dispatch(&plugin, &env, "READY", json!({"user": {"id": "self"}}));
        dispatch(
            &plugin,
            &env,
            "MESSAGE_CREATE",
            json!({
                "id": "m1", "channel_id": "c1", "guild_id": "g1",
                "author": {"id": "u1"}, "content": "first", "timestamp": "t0",
                "flags": 0, "attachments": []
            }),
        );
        dispatch(
            &plugin,
            &env,
            "MESSAGE_UPDATE",
            json!({"id": "m1", "channel_id": "c1", "content": "second", "edited_timestamp": "t1"}),
        );
        let (verdict, delete_payload) = dispatch(
            &plugin,
            &env,
            "MESSAGE_DELETE",
            json!({"id": "m1", "channel_id": "c1"}),
        );
        // Deleted message kept in the client as a marked MESSAGE_UPDATE.
        assert_eq!(verdict, Verdict::Changed);
        assert_eq!(delete_payload["t"], "MESSAGE_UPDATE");
        assert_eq!(delete_payload["op"], 0);
        assert_eq!(delete_payload["s"], 1);
        assert_eq!(delete_payload["d"]["id"], "m1");
        assert_eq!(delete_payload["d"]["content"], "[Supprimé] second");
        assert_eq!(delete_payload["d"]["author"]["id"], "u1");
        assert!(delete_payload["d"]["edited_timestamp"]
            .as_str()
            .is_some_and(|ts| ts.ends_with('Z') && ts.contains('T')));

        let log = read_log(&env);
        assert_eq!(log.len(), 2);
        assert_eq!(log[0]["type"], "edit");
        assert_eq!(log[0]["previous_content"], "first");
        assert_eq!(log[0]["new_content"], "second");
        assert_eq!(log[1]["type"], "delete");
        assert_eq!(log[1]["message"]["content"], "second");
        assert_eq!(log[1]["message"]["deleted"], true);
        assert_eq!(log[1]["message"]["edit_history"][0]["content"], "first");
        let _ = std::fs::remove_dir_all(&env.data_dir);
    }

    #[test]
    fn ignores_bots_ephemeral_and_configured_channels() {
        let plugin = MessageLogger::new();
        let env = test_env(json!({"ignoreChannels": "c-ignored"}));
        dispatch(&plugin, &env, "READY", json!({"user": {"id": "self"}}));
        // Bot message
        dispatch(
            &plugin,
            &env,
            "MESSAGE_CREATE",
            json!({"id": "b1", "channel_id": "c1", "author": {"id": "u1", "bot": true}, "content": "bot", "flags": 0}),
        );
        dispatch(&plugin, &env, "MESSAGE_DELETE", json!({"id": "b1", "channel_id": "c1"}));
        // Ephemeral message
        dispatch(
            &plugin,
            &env,
            "MESSAGE_CREATE",
            json!({"id": "e1", "channel_id": "c1", "author": {"id": "u2"}, "content": "secret", "flags": 64}),
        );
        dispatch(&plugin, &env, "MESSAGE_DELETE", json!({"id": "e1", "channel_id": "c1"}));
        // Ignored channel
        dispatch(
            &plugin,
            &env,
            "MESSAGE_CREATE",
            json!({"id": "i1", "channel_id": "c-ignored", "author": {"id": "u3"}, "content": "ignored", "flags": 0}),
        );
        dispatch(&plugin, &env, "MESSAGE_DELETE", json!({"id": "i1", "channel_id": "c-ignored"}));
        // Normal message
        dispatch(
            &plugin,
            &env,
            "MESSAGE_CREATE",
            json!({"id": "ok1", "channel_id": "c1", "author": {"id": "u4"}, "content": "kept", "flags": 0}),
        );
        dispatch(&plugin, &env, "MESSAGE_DELETE_BULK", json!({"ids": ["ok1"], "channel_id": "c1"}));

        let log = read_log(&env);
        assert_eq!(log.len(), 1);
        assert_eq!(log[0]["id"], "ok1");
        let _ = std::fs::remove_dir_all(&env.data_dir);
    }

    #[test]
    fn log_edit_and_delete_switches_work() {
        let plugin = MessageLogger::new();
        let env = test_env(json!({"logEdits": false}));
        dispatch(
            &plugin,
            &env,
            "MESSAGE_CREATE",
            json!({"id": "m1", "channel_id": "c1", "author": {"id": "u1"}, "content": "a", "flags": 0}),
        );
        dispatch(&plugin, &env, "MESSAGE_UPDATE", json!({"id": "m1", "content": "b"}));
        assert!(read_log(&env).is_empty());
        dispatch(&plugin, &env, "MESSAGE_DELETE", json!({"id": "m1", "channel_id": "c1"}));
        let log = read_log(&env);
        assert_eq!(log.len(), 1);
        assert_eq!(log[0]["type"], "delete");
        assert_eq!(log[0]["message"]["content"], "b");
        let _ = std::fs::remove_dir_all(&env.data_dir);
    }

    #[test]
    fn delete_passes_through_when_client_marker_is_disabled() {
        let plugin = MessageLogger::new();
        let env = test_env(json!({"keepDeletedInClient": false}));
        dispatch(
            &plugin,
            &env,
            "MESSAGE_CREATE",
            json!({"id": "m1", "channel_id": "c1", "author": {"id": "u1", "username": "alice"}, "content": "hello", "flags": 0}),
        );
        let (verdict, payload) = dispatch(
            &plugin,
            &env,
            "MESSAGE_DELETE",
            json!({"id": "m1", "channel_id": "c1"}),
        );
        assert_eq!(verdict, Verdict::Pass);
        assert_eq!(payload["t"], "MESSAGE_DELETE");
        assert_eq!(payload["d"]["id"], "m1");
        // Logging still happens.
        let log = read_log(&env);
        assert_eq!(log.len(), 1);
        assert_eq!(log[0]["message"]["author_name"], "alice");
        let _ = std::fs::remove_dir_all(&env.data_dir);
    }

    #[test]
    fn bulk_and_untracked_deletes_pass_through() {
        let plugin = MessageLogger::new();
        let env = test_env(json!({}));
        let (verdict, payload) = dispatch(
            &plugin,
            &env,
            "MESSAGE_DELETE",
            json!({"id": "unknown", "channel_id": "c1"}),
        );
        assert_eq!(verdict, Verdict::Pass);
        assert_eq!(payload["t"], "MESSAGE_DELETE");

        dispatch(
            &plugin,
            &env,
            "MESSAGE_CREATE",
            json!({"id": "m1", "channel_id": "c1", "author": {"id": "u1"}, "content": "x", "flags": 0}),
        );
        let (verdict, payload) = dispatch(
            &plugin,
            &env,
            "MESSAGE_DELETE_BULK",
            json!({"ids": ["m1"], "channel_id": "c1"}),
        );
        assert_eq!(verdict, Verdict::Pass);
        assert_eq!(payload["t"], "MESSAGE_DELETE_BULK");
        assert_eq!(read_log(&env).len(), 1);
        let _ = std::fs::remove_dir_all(&env.data_dir);
    }

    #[test]
    fn empty_deleted_message_gets_marker_without_trailing_space() {
        let plugin = MessageLogger::new();
        let env = test_env(json!({}));
        dispatch(
            &plugin,
            &env,
            "MESSAGE_CREATE",
            json!({"id": "m1", "channel_id": "c1", "author": {"id": "u1"}, "content": "", "flags": 0}),
        );
        let (verdict, payload) = dispatch(
            &plugin,
            &env,
            "MESSAGE_DELETE",
            json!({"id": "m1", "channel_id": "c1"}),
        );
        assert_eq!(verdict, Verdict::Changed);
        assert_eq!(payload["d"]["content"], "[Supprimé]");
        let _ = std::fs::remove_dir_all(&env.data_dir);
    }
}
