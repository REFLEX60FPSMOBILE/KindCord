//! Port of Vencord's SilentTyping plugin.
//!
//! Original: `src/plugins/silentTyping/index.tsx` by Ven, Rini and ImBanana
//! (GPL-3.0-or-later).
//!
//! Vencord replaces the client's `startTyping` function. KindCord cannot
//! reach that function in Phoenix, but the typing indicator is sent as
//! `POST /api/vN/channels/{id}/typing`. Dropping that request hides typing from
//! other users in both clients. The proxy answers `204 No Content`, the same
//! response Discord sends.

use crate::util::list_setting_contains;
use kindcord_core::{Plugin, PluginEnv, PluginMeta, RestRequest, Verdict};

/// SilentTyping plugin.
pub struct SilentTyping;

impl Plugin for SilentTyping {
    fn meta(&self) -> PluginMeta {
        let mut meta = PluginMeta::new("SilentTyping", "Hide that you are typing");
        meta.authors = &["Ven", "Rini", "ImBanana"];
        meta.tags = &["Chat", "Privacy"];
        meta
    }

    fn default_settings(&self) -> serde_json::Map<String, serde_json::Value> {
        serde_json::from_value(serde_json::json!({
            "showIcon": false,
            "contextMenu": true,
            "isEnabled": true,
            "showTypingIn": ""
        }))
        .expect("valid default settings")
    }

    fn on_rest_request(&self, env: &PluginEnv, req: &mut RestRequest) -> Verdict {
        let Some(channel_id) = req.typing_channel_id() else {
            return Verdict::Pass;
        };
        if !env.bool("isEnabled", true) {
            return Verdict::Pass;
        }
        if list_setting_contains(&env.string("showTypingIn", ""), channel_id) {
            return Verdict::Pass;
        }
        Verdict::Drop {
            status: 204,
            body: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typing_request(channel_id: &str) -> RestRequest {
        RestRequest {
            method: "POST".into(),
            host: "discord.com".into(),
            path: format!("/api/v9/channels/{channel_id}/typing"),
            query: None,
            content_type: None,
            body: None,
        }
    }

    fn env(settings: serde_json::Value) -> PluginEnv {
        PluginEnv {
            name: "SilentTyping".into(),
            settings: serde_json::from_value(settings).unwrap(),
            data_dir: Default::default(),
        }
    }

    #[test]
    fn drops_typing_request_by_default() {
        let env = env(serde_json::json!({"isEnabled": true, "showTypingIn": ""}));
        let mut req = typing_request("123");
        assert_eq!(
            SilentTyping.on_rest_request(&env, &mut req),
            Verdict::Drop {
                status: 204,
                body: None
            }
        );
    }

    #[test]
    fn respects_toggle_and_allowed_channels() {
        let disabled = env(serde_json::json!({"isEnabled": false}));
        let mut req = typing_request("123");
        assert_eq!(SilentTyping.on_rest_request(&disabled, &mut req), Verdict::Pass);

        let allowed = env(serde_json::json!({"isEnabled": true, "showTypingIn": "123, 456"}));
        let mut req = typing_request("456");
        assert_eq!(SilentTyping.on_rest_request(&allowed, &mut req), Verdict::Pass);
        let mut other = typing_request("789");
        assert!(matches!(
            SilentTyping.on_rest_request(&allowed, &mut other),
            Verdict::Drop { status: 204, .. }
        ));
    }

    #[test]
    fn ignores_other_requests() {
        let env = env(serde_json::json!({"isEnabled": true}));
        let mut req = typing_request("123");
        req.method = "GET".into();
        assert_eq!(SilentTyping.on_rest_request(&env, &mut req), Verdict::Pass);
        let mut req = typing_request("123");
        req.path = "/api/v9/channels/123/messages".into();
        assert_eq!(SilentTyping.on_rest_request(&env, &mut req), Verdict::Pass);
    }
}
