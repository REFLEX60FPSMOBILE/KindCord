//! Port of Vencord's ShowHiddenChannels plugin (Gateway payload part).
//!
//! Original: `src/plugins/showHiddenChannels/index.tsx` by BigDuck,
//! AverageReactEnjoyer, D3SOX, Ven, Nuckyz, Nickyux and Rini
//! (GPL-3.0-or-later).
//!
//! Vencord patches the channel list so hidden channels stay visible with a
//! lock icon. KindCord cannot touch the GPUI rendering, so it rewrites the
//! channel metadata sent to the client: for every channel whose
//! `permission_overwrites` deny `VIEW_CHANNEL`, the plugin clears that bit and
//! adds `SEND_MESSAGES` to the same overwrite. The channel becomes visible in
//! the channel tree and stays read-only. When a guild has such a channel, the
//! `@everyone` role also gets `VIEW_CHANNEL` so the cleared deny actually makes
//! the channel visible.
//!
//! Discord still does not send the messages of channels the user cannot read;
//! opening one shows an empty or error view in the client. Only metadata is
//! revealed. Handled events: `GUILD_CREATE`, `CHANNEL_CREATE`, `CHANNEL_UPDATE`.

use serde_json::Value;
use kindcord_core::{GatewayEvent, Plugin, PluginEnv, PluginMeta, Verdict};

/// `VIEW_CHANNEL` permission bit.
const VIEW_CHANNEL: u64 = 1 << 10;
/// `SEND_MESSAGES` permission bit.
const SEND_MESSAGES: u64 = 1 << 11;

fn parse_bits(value: &Value) -> Option<u64> {
    match value {
        Value::String(text) => text.trim().parse().ok(),
        Value::Number(number) => number.as_u64(),
        _ => None,
    }
}

fn bits_value(original: &Value, bits: u64) -> Value {
    if original.is_string() {
        Value::String(bits.to_string())
    } else {
        Value::from(bits)
    }
}

/// Clear `VIEW_CHANNEL` from `deny` and add `SEND_MESSAGES`, keeping the
/// original JSON type (string or number).
fn rewrite_overwrite(overwrite: &mut Value) -> bool {
    let Some(object) = overwrite.as_object_mut() else {
        return false;
    };
    let Some(deny) = object.get("deny") else {
        return false;
    };
    let Some(bits) = parse_bits(deny) else {
        return false;
    };
    if bits & VIEW_CHANNEL == 0 {
        return false;
    }
    let original = deny.clone();
    let new_bits = (bits & !VIEW_CHANNEL) | SEND_MESSAGES;
    object.insert("deny".to_string(), bits_value(&original, new_bits));
    true
}

/// Rewrite the `permission_overwrites` of one channel. Returns whether the
/// channel was hidden by an overwrite and got rewritten.
fn rewrite_channel(channel: &mut Value) -> bool {
    let Some(overwrites) = channel
        .get_mut("permission_overwrites")
        .and_then(Value::as_array_mut)
    else {
        return false;
    };
    let mut changed = false;
    for overwrite in overwrites {
        if rewrite_overwrite(overwrite) {
            changed = true;
        }
    }
    changed
}

/// Give the `@everyone` role `VIEW_CHANNEL` in a GUILD_CREATE payload.
fn ensure_everyone_can_view(data: &mut Value, guild_id: &str) {
    let Some(roles) = data.get_mut("roles").and_then(Value::as_array_mut) else {
        return;
    };
    for role in roles {
        let Some(object) = role.as_object_mut() else {
            continue;
        };
        if object.get("id").and_then(Value::as_str) != Some(guild_id) {
            continue;
        }
        let Some(bits) = object.get("permissions").and_then(parse_bits) else {
            continue;
        };
        if bits & VIEW_CHANNEL != 0 {
            return;
        }
        let as_string = object
            .get("permissions")
            .is_some_and(Value::is_string);
        let new_value = if as_string {
            Value::String((bits | VIEW_CHANNEL).to_string())
        } else {
            Value::from(bits | VIEW_CHANNEL)
        };
        object.insert("permissions".to_string(), new_value);
        return;
    }
}

fn handle_guild_create(data: &mut Value) -> bool {
    let Some(guild_id) = data
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return false;
    };
    let mut changed = false;
    if let Some(channels) = data.get_mut("channels").and_then(Value::as_array_mut) {
        for channel in channels {
            if rewrite_channel(channel) {
                changed = true;
            }
        }
    }
    if changed {
        ensure_everyone_can_view(data, &guild_id);
    }
    changed
}

/// ShowHiddenChannels plugin.
pub struct ShowHiddenChannels;

impl Plugin for ShowHiddenChannels {
    fn meta(&self) -> PluginMeta {
        let mut meta = PluginMeta::new(
            "ShowHiddenChannels",
            "Shows hidden channels in read-only mode by rewriting channel overwrites",
        );
        meta.authors = &[
            "BigDuck",
            "AverageReactEnjoyer",
            "D3SOX",
            "Ven",
            "Nuckyz",
            "Nickyux",
            "Rini",
        ];
        meta.tags = &["Servers", "Utility"];
        meta
    }

    fn on_gateway_event(&self, _env: &PluginEnv, event: &mut GatewayEvent) -> Verdict {
        let changed = match event.name.as_str() {
            "GUILD_CREATE" => handle_guild_create(event.data_mut()),
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" => rewrite_channel(event.data_mut()),
            _ => false,
        };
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

    fn env() -> PluginEnv {
        PluginEnv {
            name: "ShowHiddenChannels".into(),
            settings: Default::default(),
            data_dir: Default::default(),
        }
    }

    fn dispatch(plugin: &ShowHiddenChannels, name: &str, mut data: Value) -> (Verdict, Value) {
        let mut event = GatewayEvent {
            name: name.to_string(),
            payload: json!({"op": 0, "t": name, "s": 1, "d": data}),
        };
        let verdict = plugin.on_gateway_event(&env(), &mut event);
        data = event.data().clone();
        (verdict, data)
    }

    #[test]
    fn reveals_hidden_channels_read_only_in_guild_create() {
        let plugin = ShowHiddenChannels;
        // Guild g1: @everyone has no permissions; c-hidden denies VIEW_CHANNEL
        // (1024) + ADD_REACTIONS (64); c-open denies SEND_MESSAGES only;
        // c-plain has no overwrites.
        let guild = json!({
            "id": "g1",
            "roles": [
                {"id": "g1", "permissions": "64"},
                {"id": "r1", "permissions": "104324673"}
            ],
            "channels": [
                {
                    "id": "c-hidden", "type": 0,
                    "permission_overwrites": [
                        {"id": "g1", "type": 0, "allow": "0", "deny": "1088"},
                        {"id": "r2", "type": 0, "allow": "2048", "deny": "0"}
                    ]
                },
                {
                    "id": "c-open", "type": 0,
                    "permission_overwrites": [
                        {"id": "g1", "type": 0, "allow": "0", "deny": "2048"}
                    ]
                },
                {"id": "c-plain", "type": 0, "permission_overwrites": []}
            ]
        });
        let (verdict, data) = dispatch(&plugin, "GUILD_CREATE", guild);
        assert_eq!(verdict, Verdict::Changed);

        // @everyone role now has VIEW_CHANNEL (1024) + its old 64 = 1088.
        assert_eq!(data["roles"][0]["permissions"], "1088");
        assert_eq!(data["roles"][1]["permissions"], "104324673");

        let hidden = &data["channels"][0]["permission_overwrites"][0];
        // VIEW cleared, SEND_MESSAGES (2048) added, ADD_REACTIONS (64) kept.
        assert_eq!(hidden["deny"], "2112");
        assert_eq!(hidden["allow"], "0");
        // Unrelated overwrite untouched.
        assert_eq!(
            data["channels"][0]["permission_overwrites"][1]["deny"],
            "0"
        );
        assert_eq!(
            data["channels"][0]["permission_overwrites"][1]["allow"],
            "2048"
        );
        // Channels that were not hidden by VIEW_CHANNEL are untouched.
        assert_eq!(
            data["channels"][1]["permission_overwrites"][0]["deny"],
            "2048"
        );
        assert!(data["channels"][2]["permission_overwrites"]
            .as_array()
            .unwrap()
            .is_empty());

        // Running again is a no-op (VIEW_CHANNEL is gone from deny).
        let (verdict, again) = dispatch(&plugin, "GUILD_CREATE", data);
        assert_eq!(verdict, Verdict::Pass);
        assert_eq!(again["roles"][0]["permissions"], "1088");
    }

    #[test]
    fn keeps_string_vs_number_types_and_everyone_with_view() {
        let plugin = ShowHiddenChannels;
        let guild = json!({
            "id": "g1",
            "roles": [{"id": "g1", "permissions": "1024"}],
            "channels": [{
                "id": "c1", "type": 0,
                "permission_overwrites": [
                    {"id": "g1", "type": 0, "allow": 0, "deny": 1024}
                ]
            }]
        });
        let (verdict, data) = dispatch(&plugin, "GUILD_CREATE", guild);
        assert_eq!(verdict, Verdict::Changed);
        // Every overwrite was numeric: result stays numeric.
        assert_eq!(data["channels"][0]["permission_overwrites"][0]["deny"], 2048);
        // @everyone already had VIEW_CHANNEL: untouched.
        assert_eq!(data["roles"][0]["permissions"], "1024");
    }

    #[test]
    fn rewrites_channel_update_and_create_events() {
        let plugin = ShowHiddenChannels;
        let channel = json!({
            "id": "c1", "guild_id": "g1", "type": 0,
            "permission_overwrites": [
                {"id": "r1", "type": 0, "allow": "0", "deny": "1024"}
            ]
        });
        let (verdict, data) = dispatch(&plugin, "CHANNEL_CREATE", channel);
        assert_eq!(verdict, Verdict::Changed);
        assert_eq!(data["permission_overwrites"][0]["deny"], "2048");

        let visible = json!({"id": "c2", "type": 2, "permission_overwrites": []});
        let (verdict, _) = dispatch(&plugin, "CHANNEL_UPDATE", visible);
        assert_eq!(verdict, Verdict::Pass);
    }

    #[test]
    fn ignores_other_events() {
        let plugin = ShowHiddenChannels;
        let (verdict, _) = dispatch(&plugin, "MESSAGE_CREATE", json!({"id": "m1"}));
        assert_eq!(verdict, Verdict::Pass);
    }
}
