//! Port of Vencord's iLoveSpam plugin.
//!
//! Original: `src/plugins/iLoveSpam/index.ts` by botato and Nyako
//! (GPL-3.0-or-later).
//!
//! The client hides messages that carry the "likely spammer" message flag
//! (`1 << 20`, the value Vencord special-cases in `hasFlag`). KindCord
//! removes that flag from incoming Gateway messages so the client displays
//! them normally.

use serde_json::Value;
use kindcord_core::{GatewayEvent, Plugin, PluginEnv, PluginMeta, Verdict};

const LIKELY_SPAM_FLAG: u64 = 1 << 20;

/// iLoveSpam plugin.
pub struct ILoveSpam;

impl Plugin for ILoveSpam {
    fn meta(&self) -> PluginMeta {
        let mut meta = PluginMeta::new("iLoveSpam", "Do not hide messages from 'likely spammers'");
        meta.authors = &["botato", "Nyako"];
        meta.tags = &["Utility", "Chat"];
        meta
    }

    fn on_gateway_event(&self, _env: &PluginEnv, event: &mut GatewayEvent) -> Verdict {
        match event.name.as_str() {
            "MESSAGE_CREATE" | "MESSAGE_UPDATE" => {
                let Some(flags) = event.data_mut().get_mut("flags") else {
                    return Verdict::Pass;
                };
                let Some(value) = flags.as_u64() else {
                    return Verdict::Pass;
                };
                if value & LIKELY_SPAM_FLAG == 0 {
                    return Verdict::Pass;
                }
                *flags = Value::from(value & !LIKELY_SPAM_FLAG);
                Verdict::Changed
            }
            _ => Verdict::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env() -> PluginEnv {
        PluginEnv {
            name: "iLoveSpam".into(),
            settings: Default::default(),
            data_dir: Default::default(),
        }
    }

    #[test]
    fn clears_spam_flag_only() {
        let mut payload = json!({
            "op": 0, "t": "MESSAGE_CREATE", "s": 1,
            "d": {"id": "1", "flags": (1 << 20) | 64, "content": "hi"}
        });
        let mut event = GatewayEvent {
            name: "MESSAGE_CREATE".into(),
            payload: std::mem::take(&mut payload),
        };
        assert_eq!(ILoveSpam.on_gateway_event(&env(), &mut event), Verdict::Changed);
        assert_eq!(event.data()["flags"], 64);
        // Second run does nothing.
        assert_eq!(ILoveSpam.on_gateway_event(&env(), &mut event), Verdict::Pass);
    }

    #[test]
    fn ignores_other_events() {
        let mut event = GatewayEvent {
            name: "TYPING_START".into(),
            payload: json!({"op": 0, "t": "TYPING_START", "d": {"flags": 1 << 20}}),
        };
        assert_eq!(ILoveSpam.on_gateway_event(&env(), &mut event), Verdict::Pass);
    }
}
