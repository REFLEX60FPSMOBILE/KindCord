//! Port of Vencord's FakeNitro plugin (outgoing message part).
//!
//! Original: `src/plugins/fakeNitro/index.tsx` by Vendicated and contributors
//! (GPL-3.0-or-later).
//!
//! Vencord makes the emoji and sticker pickers offer Nitro-only items and
//! rewrites the message before sending: emojis and stickers the user cannot
//! use become Discord CDN links, so everyone can see them. KindCord cannot
//! patch the picker (Phoenix has no JavaScript), so it rewrites outgoing
//! message create/edit requests instead:
//!
//! - custom emoji markup (`<:name:id>` / `<a:name:id>`) whose emoji does not
//!   belong to the channel's guild becomes a link to the emoji CDN;
//! - stickers known to belong to another guild are moved from `sticker_ids`
//!   to a link to the sticker CDN in `content`.
//!
//! The plugin learns emojis, stickers and channels from Guild Gateway events
//! (`GUILD_CREATE`, `GUILD_UPDATE`, `GUILD_EMOJIS_UPDATE`,
//! `GUILD_STICKERS_UPDATE`, `CHANNEL_CREATE`, `CHANNEL_UPDATE`). Two limits
//! follow from only seeing the protocol: external emoji permissions are not
//! computed (only the channel's own guild counts as usable), and unknown
//! stickers are left alone so free global sticker packs keep working. In
//! direct messages the guild is unknown, so emojis are rewritten and stickers
//! are left untouched.
//!
//! Setting keys follow Vencord. `enableStreamQualityBypass`,
//! `transformCompoundSentence` and `disableEmbedPermissionCheck` only affect
//! the client UI or incoming rendering, so they are accepted but unused.

use crate::util::edit_message_payload;
use fancy_regex::Regex;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use kindcord_core::{GatewayEvent, Plugin, PluginEnv, PluginMeta, RestRequest, Verdict};

const DEFAULT_EMOJI_SIZE: u64 = 48;
const DEFAULT_STICKER_SIZE: u64 = 160;
const EMOJI_PATTERN: &str = r"(?i)(?<!\\)<a?:([A-Za-z0-9_~]+):(\d+)>";

#[derive(Default)]
struct FakeNitroState {
    /// channel id -> guild id (absent for direct messages).
    channel_guild: HashMap<String, String>,
    /// guild id -> emoji ids.
    guild_emojis: HashMap<String, HashSet<String>>,
    /// guild id -> sticker ids.
    guild_stickers: HashMap<String, HashSet<String>>,
    /// sticker id -> guild id of the guild that owns it.
    sticker_guild: HashMap<String, String>,
    /// sticker id -> sticker name.
    sticker_names: HashMap<String, String>,
    /// sticker id -> sticker format type (1 png, 2 gif, 3 lottie).
    sticker_formats: HashMap<String, u64>,
}

impl FakeNitroState {
    fn learn_guild(&mut self, data: &Value, guild_id: &str) {
        if let Some(channels) = data.get("channels").and_then(Value::as_array) {
            for channel in channels {
                if let Some(id) = channel.get("id").and_then(Value::as_str) {
                    self.channel_guild
                        .insert(id.to_string(), guild_id.to_string());
                }
            }
        }
        if let Some(emojis) = data.get("emojis").and_then(Value::as_array) {
            self.set_guild_emojis(guild_id, emojis);
        }
        if let Some(stickers) = data.get("stickers").and_then(Value::as_array) {
            self.set_guild_stickers(guild_id, stickers);
        }
    }

    fn set_guild_emojis(&mut self, guild_id: &str, emojis: &[Value]) {
        let ids: HashSet<String> = emojis
            .iter()
            .filter_map(|emoji| emoji.get("id").and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        self.guild_emojis.insert(guild_id.to_string(), ids);
    }

    fn set_guild_stickers(&mut self, guild_id: &str, stickers: &[Value]) {
        let mut ids = HashSet::new();
        for sticker in stickers {
            let Some(id) = sticker.get("id").and_then(Value::as_str) else {
                continue;
            };
            ids.insert(id.to_string());
            self.sticker_guild
                .insert(id.to_string(), guild_id.to_string());
            if let Some(name) = sticker.get("name").and_then(Value::as_str) {
                self.sticker_names.insert(id.to_string(), name.to_string());
            }
            if let Some(format) = sticker.get("format_type").and_then(Value::as_u64) {
                self.sticker_formats.insert(id.to_string(), format);
            }
        }
        self.guild_stickers.insert(guild_id.to_string(), ids);
    }

    /// An emoji counts as usable when it belongs to the channel's guild.
    /// Everything else (other guilds, unknown channels, DMs) is treated as
    /// inaccessible, which is right for users without Nitro.
    fn emoji_accessible(&self, guild: Option<&str>, emoji_id: &str) -> bool {
        guild.is_some_and(|guild| {
            self.guild_emojis
                .get(guild)
                .is_some_and(|emojis| emojis.contains(emoji_id))
        })
    }

    /// A sticker is moved to a link only when it is known to belong to another
    /// guild than the channel's guild. Unknown stickers (free global packs)
    /// and direct messages are left alone.
    fn sticker_needs_bypass(&self, guild: Option<&str>, sticker_id: &str) -> bool {
        match (guild, self.sticker_guild.get(sticker_id)) {
            (Some(channel_guild), Some(owner)) => channel_guild != owner,
            _ => false,
        }
    }
}

/// FakeNitro plugin.
pub struct FakeNitro {
    state: Mutex<FakeNitroState>,
    emoji_regex: Regex,
}

impl FakeNitro {
    /// Create the plugin.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(FakeNitroState::default()),
            emoji_regex: Regex::new(EMOJI_PATTERN).expect("valid emoji pattern"),
        }
    }

    fn render_link(use_links: bool, link_text: &str, name: &str, url: &str) -> String {
        if use_links {
            let text = link_text.replace("{{NAME}}", name);
            format!("[{text}]({url})")
        } else {
            url.to_string()
        }
    }

    fn replace_emojis(
        &self,
        content: &str,
        state: &FakeNitroState,
        guild: Option<&str>,
        size: u64,
        use_links: bool,
        link_text: &str,
    ) -> String {
        let mut out = String::with_capacity(content.len());
        let mut last = 0usize;
        for found in self.emoji_regex.find_iter(content) {
            let Ok(matched) = found else {
                continue;
            };
            let whole = matched.as_str();
            let Some(captures) = self.emoji_regex.captures(whole).ok().flatten() else {
                continue;
            };
            let name = captures.get(1).map(|g| g.as_str()).unwrap_or("FakeNitroEmoji");
            let Some(id) = captures.get(2).map(|g| g.as_str()) else {
                continue;
            };
            if state.emoji_accessible(guild, id) {
                continue;
            }
            let animated = whole.len() >= 3 && whole.as_bytes()[1].eq_ignore_ascii_case(&b'a');
            let extension = if animated { "gif" } else { "webp" };
            let url = format!("https://cdn.discordapp.com/emojis/{id}.{extension}?size={size}");
            out.push_str(&content[last..matched.start()]);
            out.push_str(&Self::render_link(use_links, link_text, name, &url));
            last = matched.end();
        }
        if last == 0 {
            return content.to_string();
        }
        out.push_str(&content[last..]);
        out
    }

    /// Move stickers of other guilds from `sticker_ids` to `content`.
    fn rewrite_stickers(
        &self,
        payload: &mut Value,
        state: &FakeNitroState,
        guild: Option<&str>,
        size: u64,
        use_links: bool,
        link_text: &str,
    ) -> bool {
        let Some(object) = payload.as_object_mut() else {
            return false;
        };
        let Some(sticker_ids) = object.get("sticker_ids").and_then(Value::as_array) else {
            return false;
        };
        let mut kept = Vec::new();
        let mut bypassed = Vec::new();
        for sticker in sticker_ids {
            let Some(id) = sticker.as_str() else {
                continue;
            };
            if state.sticker_needs_bypass(guild, id) {
                bypassed.push(id.to_string());
            } else {
                kept.push(Value::String(id.to_string()));
            }
        }
        if bypassed.is_empty() {
            return false;
        }

        let mut links = String::new();
        for id in &bypassed {
            let extension = if state.sticker_formats.get(id) == Some(&2) {
                "gif"
            } else {
                "png"
            };
            let url = format!("https://media.discordapp.net/stickers/{id}.{extension}?size={size}");
            let name = state
                .sticker_names
                .get(id)
                .map(String::as_str)
                .unwrap_or("FakeNitroSticker");
            let rendered = Self::render_link(use_links, link_text, name, &url);
            if !links.is_empty() {
                links.push(' ');
            }
            links.push_str(&rendered);
        }

        let current = object
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut content = current;
        if !content.is_empty() && !content.ends_with(char::is_whitespace) {
            content.push(' ');
        }
        content.push_str(&links);
        object.insert("content".to_string(), Value::String(content));

        if kept.is_empty() {
            object.remove("sticker_ids");
        } else {
            object.insert("sticker_ids".to_string(), Value::Array(kept));
        }
        true
    }
}

impl Default for FakeNitro {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for FakeNitro {
    fn meta(&self) -> PluginMeta {
        let mut meta = PluginMeta::new(
            "FakeNitro",
            "Send Nitro emojis and stickers as CDN links without Nitro",
        );
        meta.authors = &["Vendicated", "Vencord contributors"];
        meta.tags = &["Emotes", "Chat"];
        meta
    }

    fn default_settings(&self) -> Map<String, Value> {
        serde_json::from_value(serde_json::json!({
            "enableEmojiBypass": true,
            "emojiSize": DEFAULT_EMOJI_SIZE,
            "transformEmojis": true,
            "enableStickerBypass": true,
            "stickerSize": DEFAULT_STICKER_SIZE,
            "transformStickers": true,
            "transformCompoundSentence": false,
            "enableStreamQualityBypass": true,
            "useHyperLinks": true,
            "hyperLinkText": "{{NAME}}",
            "disableEmbedPermissionCheck": false
        }))
        .expect("valid default settings")
    }

    fn on_gateway_event(&self, _env: &PluginEnv, event: &mut GatewayEvent) -> Verdict {
        let Ok(mut state) = self.state.lock() else {
            return Verdict::Pass;
        };
        match event.name.as_str() {
            "GUILD_CREATE" | "GUILD_UPDATE" => {
                if let Some(guild_id) = event.data().get("id").and_then(Value::as_str) {
                    let guild_id = guild_id.to_string();
                    let data = event.data().clone();
                    state.learn_guild(&data, &guild_id);
                }
            }
            "GUILD_EMOJIS_UPDATE" => {
                let data = event.data();
                if let (Some(guild_id), Some(emojis)) = (
                    data.get("guild_id").and_then(Value::as_str),
                    data.get("emojis").and_then(Value::as_array),
                ) {
                    state.set_guild_emojis(guild_id, emojis);
                }
            }
            "GUILD_STICKERS_UPDATE" => {
                let data = event.data();
                if let (Some(guild_id), Some(stickers)) = (
                    data.get("guild_id").and_then(Value::as_str),
                    data.get("stickers").and_then(Value::as_array),
                ) {
                    state.set_guild_stickers(guild_id, stickers);
                }
            }
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" => {
                if let Some(guild_id) = event.data().get("guild_id").and_then(Value::as_str) {
                    if let Some(channel_id) = event.data().get("id").and_then(Value::as_str) {
                        state
                            .channel_guild
                            .insert(channel_id.to_string(), guild_id.to_string());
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
        let is_edit = write.message_id.is_some();
        let channel_id = write.channel_id.to_string();
        let enable_emojis = env.bool("enableEmojiBypass", true) && env.bool("transformEmojis", true);
        let enable_stickers = !is_edit
            && env.bool("enableStickerBypass", true)
            && env.bool("transformStickers", true);
        if !enable_emojis && !enable_stickers {
            return Verdict::Pass;
        }
        let emoji_size = env.u64("emojiSize", DEFAULT_EMOJI_SIZE);
        let sticker_size = env.u64("stickerSize", DEFAULT_STICKER_SIZE);
        let use_links = env.bool("useHyperLinks", true);
        let link_text = env.string("hyperLinkText", "{{NAME}}");
        let Ok(state) = self.state.lock() else {
            return Verdict::Pass;
        };
        let guild = state.channel_guild.get(&channel_id).cloned();

        let changed = edit_message_payload(req, |payload| {
            let mut changed = false;
            if enable_emojis {
                if let Some(content) = payload.get("content").and_then(Value::as_str) {
                    let replaced = self.replace_emojis(
                        content,
                        &state,
                        guild.as_deref(),
                        emoji_size,
                        use_links,
                        &link_text,
                    );
                    if replaced != content {
                        payload["content"] = Value::String(replaced);
                        changed = true;
                    }
                }
            }
            if enable_stickers {
                changed |= self.rewrite_stickers(
                    payload,
                    &state,
                    guild.as_deref(),
                    sticker_size,
                    use_links,
                    &link_text,
                );
            }
            changed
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

    fn make_env(settings: Value) -> PluginEnv {
        PluginEnv {
            name: "FakeNitro".into(),
            settings: serde_json::from_value(settings).unwrap(),
            data_dir: Default::default(),
        }
    }

    fn defaults() -> PluginEnv {
        make_env(Value::Object(FakeNitro::new().default_settings()))
    }

    fn dispatch(plugin: &FakeNitro, name: &str, data: Value) {
        let mut event = GatewayEvent {
            name: name.to_string(),
            payload: json!({"op": 0, "t": name, "s": 1, "d": data}),
        };
        let _ = plugin.on_gateway_event(&defaults(), &mut event);
    }

    fn learn_guilds(plugin: &FakeNitro) {
        dispatch(
            plugin,
            "GUILD_CREATE",
            json!({
                "id": "g1",
                "emojis": [{"id": "111", "name": "party"}],
                "stickers": [{"id": "s1", "name": "Wave", "format_type": 1}],
                "channels": [{"id": "c1"}]
            }),
        );
        dispatch(
            plugin,
            "GUILD_CREATE",
            json!({
                "id": "g2",
                "emojis": [{"id": "222", "name": "alchemy"}],
                "stickers": [{"id": "s2", "name": "Dance", "format_type": 2}],
                "channels": [{"id": "c2"}]
            }),
        );
    }

    fn message_request(method: &str, path: &str, body: Value) -> RestRequest {
        RestRequest {
            method: method.into(),
            host: "discord.com".into(),
            path: path.into(),
            query: None,
            content_type: Some("application/json".into()),
            body: Some(serde_json::to_vec(&body).unwrap()),
        }
    }

    #[test]
    fn rewrites_inaccessible_emojis_to_cdn_links() {
        let plugin = FakeNitro::new();
        learn_guilds(&plugin);
        let env = defaults();
        let mut request = message_request(
            "POST",
            "/api/v9/channels/c1/messages",
            json!({"content": "hey <:party:111> <:alchemy:222> <a:dance:333> \\<:alchemy:222>"}),
        );
        assert_eq!(plugin.on_rest_request(&env, &mut request), Verdict::Changed);
        assert_eq!(
            request.json().unwrap()["content"],
            "hey <:party:111> [alchemy](https://cdn.discordapp.com/emojis/222.webp?size=48) [dance](https://cdn.discordapp.com/emojis/333.gif?size=48) \\<:alchemy:222>"
        );

        // Already only usable emojis: untouched.
        let mut ok = message_request(
            "POST",
            "/api/v9/channels/c1/messages",
            json!({"content": "nice <:party:111>"}),
        );
        assert_eq!(plugin.on_rest_request(&env, &mut ok), Verdict::Pass);
    }

    #[test]
    fn settings_control_links_and_size() {
        let plugin = FakeNitro::new();
        learn_guilds(&plugin);
        let env = make_env(json!({
            "enableEmojiBypass": true, "transformEmojis": true,
            "emojiSize": 96, "useHyperLinks": false, "hyperLinkText": "{{NAME}}"
        }));
        let mut request = message_request(
            "PATCH",
            "/api/v9/channels/c1/messages/99",
            json!({"content": "<:alchemy:222>"}),
        );
        assert_eq!(plugin.on_rest_request(&env, &mut request), Verdict::Changed);
        assert_eq!(
            request.json().unwrap()["content"],
            "https://cdn.discordapp.com/emojis/222.webp?size=96"
        );

        let custom_text = make_env(json!({
            "enableEmojiBypass": true, "transformEmojis": true,
            "emojiSize": 48, "useHyperLinks": true, "hyperLinkText": "emoji {{NAME}}"
        }));
        let mut request = message_request(
            "POST",
            "/api/v9/channels/c1/messages",
            json!({"content": "<:alchemy:222>"}),
        );
        assert_eq!(
            plugin.on_rest_request(&custom_text, &mut request),
            Verdict::Changed
        );
        assert_eq!(
            request.json().unwrap()["content"],
            "[emoji alchemy](https://cdn.discordapp.com/emojis/222.webp?size=48)"
        );

        // Emoji bypass disabled: nothing changes.
        let disabled = make_env(json!({"enableEmojiBypass": false}));
        let mut request = message_request(
            "POST",
            "/api/v9/channels/c1/messages",
            json!({"content": "<:alchemy:222>"}),
        );
        assert_eq!(plugin.on_rest_request(&disabled, &mut request), Verdict::Pass);
    }

    #[test]
    fn unknown_guild_and_dm_handling() {
        let plugin = FakeNitro::new();
        learn_guilds(&plugin);
        let env = defaults();
        // Channel unknown (DM): emoji rewritten, stickers untouched.
        let mut dm = message_request(
            "POST",
            "/api/v9/channels/dm1/messages",
            json!({"content": "<:party:111>", "sticker_ids": ["s2"]}),
        );
        assert_eq!(plugin.on_rest_request(&env, &mut dm), Verdict::Changed);
        let body = dm.json().unwrap();
        assert_eq!(
            body["content"],
            "[party](https://cdn.discordapp.com/emojis/111.webp?size=48)"
        );
        assert_eq!(body["sticker_ids"], json!(["s2"]));
    }

    #[test]
    fn moves_foreign_stickers_to_content_links() {
        let plugin = FakeNitro::new();
        learn_guilds(&plugin);
        let env = defaults();
        // s2 belongs to g2 (gif), s1 to g1, "free" is unknown (free pack).
        let mut request = message_request(
            "POST",
            "/api/v9/channels/c1/messages",
            json!({"content": "look", "sticker_ids": ["s1", "s2", "free"]}),
        );
        assert_eq!(plugin.on_rest_request(&env, &mut request), Verdict::Changed);
        let body = request.json().unwrap();
        assert_eq!(
            body["content"],
            "look [Dance](https://media.discordapp.net/stickers/s2.gif?size=160)"
        );
        assert_eq!(body["sticker_ids"], json!(["s1", "free"]));

        // Only foreign stickers: sticker_ids is removed, content is just the link.
        let mut only = message_request(
            "POST",
            "/api/v9/channels/c1/messages",
            json!({"sticker_ids": ["s2"]}),
        );
        assert_eq!(plugin.on_rest_request(&env, &mut only), Verdict::Changed);
        let body = only.json().unwrap();
        assert_eq!(
            body["content"],
            "[Dance](https://media.discordapp.net/stickers/s2.gif?size=160)"
        );
        assert!(body.get("sticker_ids").is_none());

        // Same-guild sticker and edits are untouched.
        let mut same = message_request(
            "POST",
            "/api/v9/channels/c1/messages",
            json!({"sticker_ids": ["s1"]}),
        );
        assert_eq!(plugin.on_rest_request(&env, &mut same), Verdict::Pass);
        let mut edit = message_request(
            "PATCH",
            "/api/v9/channels/c1/messages/9",
            json!({"content": "x", "sticker_ids": ["s2"]}),
        );
        assert_eq!(plugin.on_rest_request(&env, &mut edit), Verdict::Pass);
    }

    #[test]
    fn learns_from_emoji_and_sticker_updates() {
        let plugin = FakeNitro::new();
        learn_guilds(&plugin);
        dispatch(
            &plugin,
            "GUILD_EMOJIS_UPDATE",
            json!({"guild_id": "g1", "emojis": [{"id": "111", "name": "party"}, {"id": "444", "name": "new"}]}),
        );
        dispatch(
            &plugin,
            "CHANNEL_CREATE",
            json!({"id": "c3", "guild_id": "g1"}),
        );
        let env = defaults();
        let mut request = message_request(
            "POST",
            "/api/v9/channels/c3/messages",
            json!({"content": "<:new:444> <:alchemy:222>"}),
        );
        assert_eq!(plugin.on_rest_request(&env, &mut request), Verdict::Changed);
        assert_eq!(
            request.json().unwrap()["content"],
            "<:new:444> [alchemy](https://cdn.discordapp.com/emojis/222.webp?size=48)"
        );
    }
}
