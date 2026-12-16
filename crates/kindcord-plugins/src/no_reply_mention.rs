//! Port of Vencord's NoReplyMention plugin.
//!
//! Original: `src/plugins/noReplyMention/index.tsx` by DustyAngel47, rae, pylix
//! and outfoxxed (GPL-3.0-or-later).
//!
//! Vencord computes `shouldMention` in the message editor. KindCord decides
//! from the outgoing reply request instead: it adds `allowed_mentions.replied_user`
//! to message create requests that reference another message.
//!
//! Vencord's `shouldMention` depends on whether Shift is held while clicking
//! reply. The proxy cannot see the keyboard by itself. The optional native
//! bridge (`kindcord-inject`, Linux/X11) reports Shift over a Unix socket and
//! the proxy stores it in [`kindcord_core::input`]. Without the bridge, Shift
//! counts as released and the plugin applies Vencord's normal-reply decision.
//! `inverseShiftReply` is honoured whenever a Shift state is reported.
//! To know the author and roles of the replied-to message, the plugin indexes
//! messages from Gateway events of the current session.

use crate::util::{edit_message_payload, list_setting, list_setting_contains};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use kindcord_core::{GatewayEvent, Plugin, PluginEnv, PluginMeta, RestRequest, Verdict};

const MAX_INDEXED_MESSAGES: usize = 5000;

#[derive(Default)]
struct ReplyIndex {
    messages: HashMap<String, IndexedMessage>,
    order: VecDeque<String>,
    member_roles: HashMap<(String, String), Vec<String>>,
    channel_guild: HashMap<String, String>,
}

#[derive(Clone)]
struct IndexedMessage {
    author_id: String,
    channel_id: String,
    guild_id: Option<String>,
}

/// NoReplyMention plugin.
pub struct NoReplyMention {
    index: Mutex<ReplyIndex>,
}

impl ReplyIndex {
    fn insert_message(&mut self, message: &Value) {
        let Some(id) = message.get("id").and_then(Value::as_str) else {
            return;
        };
        let Some(author_id) = message
            .get("author")
            .and_then(|author| author.get("id"))
            .and_then(Value::as_str)
        else {
            return;
        };
        let channel_id = message
            .get("channel_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let guild_id = message
            .get("guild_id")
            .and_then(Value::as_str)
            .map(str::to_string);

        if let Some(guild) = &guild_id {
            if !channel_id.is_empty() {
                self.channel_guild.insert(channel_id.clone(), guild.clone());
            }
            let roles: Vec<String> = message
                .get("member")
                .and_then(|member| member.get("roles"))
                .and_then(Value::as_array)
                .map(|roles| {
                    roles
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if !roles.is_empty() {
                self.member_roles
                    .insert((guild.clone(), author_id.to_string()), roles);
            }
        }

        if self
            .messages
            .insert(
                id.to_string(),
                IndexedMessage {
                    author_id: author_id.to_string(),
                    channel_id,
                    guild_id,
                },
            )
            .is_none()
        {
            self.order.push_back(id.to_string());
            while self.order.len() > MAX_INDEXED_MESSAGES {
                if let Some(oldest) = self.order.pop_front() {
                    self.messages.remove(&oldest);
                }
            }
        }
    }

    fn is_listed(&self, env: &PluginEnv, referenced: &IndexedMessage, channel_id: &str) -> bool {
        if list_setting_contains(&env.string("userList", ""), &referenced.author_id) {
            return true;
        }
        let guild = referenced
            .guild_id
            .clone()
            .or_else(|| self.channel_guild.get(channel_id).cloned())
            .or_else(|| self.channel_guild.get(&referenced.channel_id).cloned());
        let Some(guild) = guild else {
            return false;
        };
        let role_list = env.string("roleList", "");
        let roles = list_setting(&role_list);
        if roles.is_empty() {
            return false;
        }
        self.member_roles
            .get(&(guild, referenced.author_id.clone()))
            .is_some_and(|member_roles| {
                member_roles
                    .iter()
                    .any(|role| roles.contains(&role.as_str()))
            })
    }
}

impl NoReplyMention {
    /// Create the plugin.
    pub fn new() -> Self {
        Self {
            index: Mutex::new(ReplyIndex::default()),
        }
    }

    /// Decide whether a reply should ping its author, following Vencord's
    /// `shouldMention(message, isHoldingShift)`.
    fn should_mention(&self, env: &PluginEnv, message_reference: &Value, channel_id: &str) -> bool {
        let Some(referenced_id) = message_reference.get("message_id").and_then(Value::as_str) else {
            return true;
        };
        let should_ping_listed = env.bool("shouldPingListed", true);
        let Ok(index) = self.index.lock() else {
            return !should_ping_listed;
        };
        let listed = index
            .messages
            .get(referenced_id)
            .is_some_and(|referenced| index.is_listed(env, referenced, channel_id));
        let is_exempt = if should_ping_listed { listed } else { !listed };
        let is_holding_shift = kindcord_core::input::shift_held();
        if env.bool("inverseShiftReply", false) {
            is_holding_shift != is_exempt
        } else {
            !is_holding_shift && is_exempt
        }
    }
}

impl Default for NoReplyMention {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for NoReplyMention {
    fn meta(&self) -> PluginMeta {
        let mut meta = PluginMeta::new("NoReplyMention", "Disables reply pings by default");
        meta.authors = &["DustyAngel47", "rae", "pylix", "outfoxxed"];
        meta.tags = &["Chat", "Notifications"];
        meta
    }

    fn default_settings(&self) -> serde_json::Map<String, Value> {
        serde_json::from_value(serde_json::json!({
            "userList": "1234567890123445,1234567890123445",
            "roleList": "1234567890123445,1234567890123445",
            "shouldPingListed": true,
            "inverseShiftReply": false
        }))
        .expect("valid default settings")
    }

    fn on_gateway_event(&self, _env: &PluginEnv, event: &mut GatewayEvent) -> Verdict {
        match event.name.as_str() {
            "MESSAGE_CREATE" | "MESSAGE_UPDATE" => {
                if let Ok(mut index) = self.index.lock() {
                    index.insert_message(event.data());
                }
            }
            "READY" => {
                // READY carries the user's guilds with their channels.
                if let Ok(mut index) = self.index.lock() {
                    if let Some(guilds) = event.data().get("guilds").and_then(Value::as_array) {
                        for guild in guilds {
                            let Some(guild_id) = guild.get("id").and_then(Value::as_str) else {
                                continue;
                            };
                            if let Some(channels) = guild.get("channels").and_then(Value::as_array) {
                                for channel in channels {
                                    if let Some(channel_id) = channel.get("id").and_then(Value::as_str) {
                                        index
                                            .channel_guild
                                            .insert(channel_id.to_string(), guild_id.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        Verdict::Pass
    }

    fn on_rest_request(&self, env: &PluginEnv, req: &mut RestRequest) -> Verdict {
        let Some(write) = req.message_write() else {
            return Verdict::Pass;
        };
        if write.message_id.is_some() {
            // Edits keep the mentions decided when the message was sent.
            return Verdict::Pass;
        }
        let channel_id = write.channel_id.to_string();
        let changed = edit_message_payload(req, |payload| {
            let Some(reference) = payload.get("message_reference") else {
                return false;
            };
            // Only replies ping; forwards (type 1) and crossposts have no replied user.
            if let Some(kind) = reference.get("type").and_then(Value::as_u64) {
                if kind != 0 {
                    return false;
                }
            }
            if reference.get("message_id").and_then(Value::as_str).is_none() {
                return false;
            }
            let should_ping = self.should_mention(env, reference, &channel_id);
            let allowed = payload
                .as_object_mut()
                .expect("message payload is an object")
                .entry("allowed_mentions")
                .or_insert_with(|| serde_json::json!({}));
            let Some(allowed) = allowed.as_object_mut() else {
                return false;
            };
            if allowed.get("replied_user").and_then(Value::as_bool) == Some(should_ping) {
                return false;
            }
            allowed.insert("replied_user".to_string(), Value::Bool(should_ping));
            true
        });
        if changed {
            Verdict::Changed
        } else {
            Verdict::Pass
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Mutex, MutexGuard};

    /// Serialises tests that read or write the process-wide Shift state.
    static SHIFT_LOCK: Mutex<()> = Mutex::new(());

    fn shift_guard() -> MutexGuard<'static, ()> {
        let guard = SHIFT_LOCK.lock().unwrap_or_else(|inner| inner.into_inner());
        kindcord_core::input::clear_shift();
        guard
    }

    fn make_env(settings: Value) -> PluginEnv {
        PluginEnv {
            name: "NoReplyMention".into(),
            settings: serde_json::from_value(settings).unwrap(),
            data_dir: Default::default(),
        }
    }

    fn defaults() -> PluginEnv {
        let plugin = NoReplyMention::new();
        make_env(Value::Object(plugin.default_settings()))
    }

    fn reply_request(referenced_id: &str) -> RestRequest {
        RestRequest {
            method: "POST".into(),
            host: "discord.com".into(),
            path: "/api/v9/channels/200/messages".into(),
            query: None,
            content_type: Some("application/json".into()),
            body: Some(
                serde_json::to_vec(&json!({
                    "content": "hello",
                    "message_reference": {"channel_id": "200", "message_id": referenced_id, "type": 0}
                }))
                .unwrap(),
            ),
        }
    }

    fn index_message(plugin: &NoReplyMention, id: &str, author_id: &str, guild: &str, roles: &[&str]) {
        let mut payload = json!({
            "op": 0, "t": "MESSAGE_CREATE", "s": 1,
            "d": {
                "id": id, "channel_id": "200", "guild_id": guild,
                "author": {"id": author_id},
                "member": {"roles": roles},
                "content": "original"
            }
        });
        plugin.dispatch_for_test("MESSAGE_CREATE", &mut payload);
    }

    impl NoReplyMention {
        fn dispatch_for_test(&self, name: &str, payload: &mut Value) {
            let mut event = GatewayEvent {
                name: name.to_string(),
                payload: std::mem::take(payload),
            };
            let _ = self.on_gateway_event(&defaults(), &mut event);
            *payload = event.payload;
        }
    }

    #[test]
    fn disables_reply_pings_by_default() {
        let _guard = shift_guard();
        let plugin = NoReplyMention::new();
        let env = defaults();
        index_message(&plugin, "m1", "111", "g1", &["r1"]);
        let mut req = reply_request("m1");
        assert_eq!(plugin.on_rest_request(&env, &mut req), Verdict::Changed);
        let body = req.json().unwrap();
        assert_eq!(body["allowed_mentions"]["replied_user"], false);
        assert_eq!(body["content"], "hello");
    }

    #[test]
    fn listed_users_can_be_pinged() {
        let _guard = shift_guard();
        let plugin = NoReplyMention::new();
        let mut settings = serde_json::to_value(plugin.default_settings()).unwrap();
        settings["userList"] = json!("111, 222");
        let env = make_env(settings);
        index_message(&plugin, "m1", "111", "g1", &["r1"]);
        let mut req = reply_request("m1");
        assert_eq!(plugin.on_rest_request(&env, &mut req), Verdict::Changed);
        assert_eq!(req.json().unwrap()["allowed_mentions"]["replied_user"], true);

        // An unlisted user is not pinged when only listed users should ping.
        index_message(&plugin, "m2", "333", "g1", &["r1"]);
        let mut req = reply_request("m2");
        assert_eq!(plugin.on_rest_request(&env, &mut req), Verdict::Changed);
        assert_eq!(req.json().unwrap()["allowed_mentions"]["replied_user"], false);
    }

    #[test]
    fn listed_roles_and_inverted_behaviour_work() {
        let _guard = shift_guard();
        let plugin = NoReplyMention::new();
        let mut settings = serde_json::to_value(plugin.default_settings()).unwrap();
        settings["roleList"] = json!("r9");
        let env = make_env(settings.clone());
        index_message(&plugin, "m1", "111", "g1", &["r1", "r9"]);
        let mut req = reply_request("m1");
        assert_eq!(plugin.on_rest_request(&env, &mut req), Verdict::Changed);
        assert_eq!(req.json().unwrap()["allowed_mentions"]["replied_user"], true);

        // shouldPingListed = false: only ping users that are NOT listed.
        settings["shouldPingListed"] = json!(false);
        let env = make_env(settings);
        let mut req = reply_request("m1");
        assert_eq!(plugin.on_rest_request(&env, &mut req), Verdict::Changed);
        assert_eq!(req.json().unwrap()["allowed_mentions"]["replied_user"], false);
        // Unknown / unindexed target counts as unlisted, so it is pinged.
        let mut req = reply_request("unknown");
        assert_eq!(plugin.on_rest_request(&env, &mut req), Verdict::Changed);
        assert_eq!(req.json().unwrap()["allowed_mentions"]["replied_user"], true);
    }

    #[test]
    fn keeps_existing_allowed_mentions_fields() {
        let _guard = shift_guard();
        let plugin = NoReplyMention::new();
        let env = defaults();
        // Unknown target + default settings -> should not ping, keeps other fields.
        let mut req = reply_request("unknown");
        let mut body = req.json().unwrap();
        body["allowed_mentions"] = json!({"parse": ["roles"], "replied_user": true});
        req.set_json(&body);
        assert_eq!(plugin.on_rest_request(&env, &mut req), Verdict::Changed);
        let body = req.json().unwrap();
        assert_eq!(body["allowed_mentions"]["parse"], json!(["roles"]));
        assert_eq!(body["allowed_mentions"]["replied_user"], false);
        // Already correct: nothing to do.
        assert_eq!(plugin.on_rest_request(&env, &mut req), Verdict::Pass);
    }

    #[test]
    fn ignores_plain_messages_and_edits() {
        let _guard = shift_guard();
        let plugin = NoReplyMention::new();
        let env = defaults();
        let mut plain = RestRequest {
            method: "POST".into(),
            host: "discord.com".into(),
            path: "/api/v9/channels/200/messages".into(),
            query: None,
            content_type: Some("application/json".into()),
            body: Some(br#"{"content":"hi"}"#.to_vec()),
        };
        assert_eq!(plugin.on_rest_request(&env, &mut plain), Verdict::Pass);

        let mut edit = reply_request("m1");
        edit.method = "PATCH".into();
        edit.path = "/api/v9/channels/200/messages/999".into();
        assert_eq!(plugin.on_rest_request(&env, &mut edit), Verdict::Pass);
    }

    #[test]
    fn shift_and_inverse_shift_change_mention_behaviour() {
        let _guard = shift_guard();
        let plugin = NoReplyMention::new();
        // User 111 is listed; user 333 is not.
        let mut settings = serde_json::to_value(plugin.default_settings()).unwrap();
        settings["userList"] = json!("111");
        let env = make_env(settings);
        index_message(&plugin, "m1", "111", "g1", &["r1"]);
        index_message(&plugin, "m2", "333", "g1", &["r1"]);

        // Listed user, normal reply: ping. Shift held: no ping.
        let mut req = reply_request("m1");
        assert_eq!(plugin.on_rest_request(&env, &mut req), Verdict::Changed);
        assert_eq!(req.json().unwrap()["allowed_mentions"]["replied_user"], true);
        kindcord_core::input::set_shift_held(true);
        let mut req = reply_request("m1");
        assert_eq!(plugin.on_rest_request(&env, &mut req), Verdict::Changed);
        assert_eq!(req.json().unwrap()["allowed_mentions"]["replied_user"], false);
        // Unlisted user is still never pinged without inverseShiftReply.
        let mut req = reply_request("m2");
        assert_eq!(plugin.on_rest_request(&env, &mut req), Verdict::Changed);
        assert_eq!(req.json().unwrap()["allowed_mentions"]["replied_user"], false);

        // inverseShiftReply: Shift+reply pings the unlisted user; a normal
        // reply does not.
        let mut inverse_settings = serde_json::to_value(plugin.default_settings()).unwrap();
        inverse_settings["userList"] = json!("111");
        inverse_settings["inverseShiftReply"] = json!(true);
        let inverse_env = make_env(inverse_settings);
        let mut req = reply_request("m2");
        assert_eq!(
            plugin.on_rest_request(&inverse_env, &mut req),
            Verdict::Changed
        );
        assert_eq!(req.json().unwrap()["allowed_mentions"]["replied_user"], true);
        kindcord_core::input::set_shift_held(false);
        let mut req = reply_request("m2");
        assert_eq!(
            plugin.on_rest_request(&inverse_env, &mut req),
            Verdict::Changed
        );
        assert_eq!(req.json().unwrap()["allowed_mentions"]["replied_user"], false);
        kindcord_core::input::clear_shift();
    }
}
