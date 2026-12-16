//! Vencord plugins rewritten in Rust for KindCord.
//!
//! Every plugin is a port of the Vencord plugin of the same name
//! (https://github.com/Vendicated/Vencord, GPL-3.0-or-later). Plugin names and
//! setting keys match Vencord so `settings.json` files import one to one.
//! `NoTrack` is the one exception: it has no Vencord equivalent and blocks
//! Discord telemetry at the proxy.
//!
//! Vencord plugins work by patching Discord's JavaScript, which Discord Phoenix
//! does not have. Ported plugins act on Discord's protocol instead, through
//! [`kindcord_core::Plugin`] hooks: outgoing REST requests and Gateway events.

mod anonymise_file_names;
mod clear_urls;
mod fake_nitro;
mod i_love_spam;
mod message_logger;
mod no_reply_mention;
mod no_track;
mod show_hidden_channels;
mod silent_typing;
mod util;

pub use anonymise_file_names::AnonymiseFileNames;
pub use clear_urls::ClearUrls;
pub use fake_nitro::FakeNitro;
pub use i_love_spam::ILoveSpam;
pub use message_logger::MessageLogger;
pub use no_reply_mention::NoReplyMention;
pub use no_track::NoTrack;
pub use show_hidden_channels::ShowHiddenChannels;
pub use silent_typing::SilentTyping;

use std::path::{Path, PathBuf};
use kindcord_core::Plugin;

/// All built-in plugins, in hook order.
pub fn builtin_plugins() -> Vec<Box<dyn Plugin>> {
    vec![
        Box::new(ClearUrls::new()),
        Box::new(NoReplyMention::new()),
        Box::new(FakeNitro::new()),
        Box::new(SilentTyping),
        Box::new(AnonymiseFileNames::new()),
        Box::new(NoTrack),
        Box::new(ShowHiddenChannels),
        Box::new(MessageLogger::new()),
        Box::new(ILoveSpam),
    ]
}

/// Names of all built-in plugins, in registration order.
pub fn builtin_plugin_names() -> Vec<&'static str> {
    vec![
        "ClearURLs",
        "NoReplyMention",
        "FakeNitro",
        "SilentTyping",
        "AnonymiseFileNames",
        "NoTrack",
        "ShowHiddenChannels",
        "MessageLogger",
        "iLoveSpam",
    ]
}

/// Location of the MessageLogger history file for a KindCord data directory.
/// Shared by the plugin, the local web interface and the CLI.
pub fn message_log_path(data_dir: &Path) -> PathBuf {
    data_dir
        .join("plugins")
        .join("MessageLogger")
        .join("messages.jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_names_match_meta() {
        let from_meta: Vec<&str> = builtin_plugins()
            .iter()
            .map(|plugin| plugin.meta().name)
            .collect();
        assert_eq!(from_meta, builtin_plugin_names());
    }

    #[test]
    fn log_path_matches_plugin_data_dir_layout() {
        let path = message_log_path(Path::new("/data"));
        assert_eq!(path, PathBuf::from("/data/plugins/MessageLogger/messages.jsonl"));
    }
}
