//! Port of Vencord's ClearURLs plugin.
//!
//! Original: `src/plugins/clearURLs/index.ts` by adryd and thororen (GPL-3.0-or-later).
//! Rules come from the ClearURLs project (https://github.com/ClearURLs/Rules), embedded
//! in `data/clearurls.json`.
//!
//! Vencord cleans URLs in the message editor before sending. KindCord does the
//! same on outgoing message create and edit requests, on both Discord Electron
//! and Discord Phoenix.

use crate::util::edit_message_payload;
use fancy_regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::Value;
use url::Url;
use kindcord_core::{Plugin, PluginEnv, PluginMeta, RestRequest, Verdict};

const RULES_JSON: &str = include_str!("data/clearurls.json");
const URL_PATTERN: &str = r#"(https?:\/\/[^\s<]+[^<.,:;"'>)|\]\s])"#;

#[derive(Deserialize)]
struct ClearUrlsData {
    providers: serde_json::Map<String, Value>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Provider {
    url_pattern: String,
    rules: Vec<String>,
    raw_rules: Vec<String>,
    exceptions: Vec<String>,
}

struct RuleSet {
    url_pattern: Regex,
    rules: Vec<Regex>,
    raw_rules: Vec<Regex>,
    exceptions: Vec<Regex>,
}

/// ClearURLs plugin.
pub struct ClearUrls {
    rules: Vec<RuleSet>,
    url_regex: Regex,
}

fn compile(pattern: &str) -> Option<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .ok()
}

impl ClearUrls {
    /// Build the plugin and compile the embedded ClearURLs rules.
    pub fn new() -> Self {
        let data: ClearUrlsData =
            serde_json::from_str(RULES_JSON).expect("embedded ClearURLs rules are valid JSON");
        let mut rules = Vec::new();
        for (name, raw) in data.providers {
            let Ok(provider) = serde_json::from_value::<Provider>(raw) else {
                continue;
            };
            let Some(url_pattern) = compile(&provider.url_pattern) else {
                continue;
            };
            let compile_all = |patterns: &[String]| -> Vec<Regex> {
                patterns
                    .iter()
                    .filter_map(|pattern| match compile(pattern) {
                        Some(regex) => Some(regex),
                        None => {
                            eprintln!(
                                "[kindcord] ClearURLs: provider {name:?} has an unsupported rule {pattern:?}, skipped"
                            );
                            None
                        }
                    })
                    .collect()
            };
            rules.push(RuleSet {
                url_pattern,
                rules: compile_all(&provider.rules),
                raw_rules: compile_all(&provider.raw_rules),
                exceptions: compile_all(&provider.exceptions),
            });
        }
        Self {
            rules,
            url_regex: compile(URL_PATTERN).expect("URL pattern compiles"),
        }
    }

    /// Remove tracking parameters from one URL, like Vencord's `replacer`.
    pub fn replacer(&self, matched: &str) -> String {
        let Ok(mut url) = Url::parse(matched) else {
            return matched.to_string();
        };
        if url.query_pairs().next().is_none() {
            return matched.to_string();
        }

        let mut touched = false;
        for set in &self.rules {
            let href = url.as_str().to_string();
            if !set.url_pattern.is_match(&href).unwrap_or(false) {
                continue;
            }
            if set
                .exceptions
                .iter()
                .any(|exception| exception.is_match(&href).unwrap_or(false))
            {
                continue;
            }
            touched = true;

            if !set.rules.is_empty() {
                let to_delete: Vec<String> = url
                    .query_pairs()
                    .filter(|(key, _)| {
                        set.rules
                            .iter()
                            .any(|rule| rule.is_match(key).unwrap_or(false))
                    })
                    .map(|(key, _)| key.into_owned())
                    .collect();
                if !to_delete.is_empty() {
                    let kept: Vec<(String, String)> = url
                        .query_pairs()
                        .filter(|(key, _)| !to_delete.iter().any(|deleted| deleted == key.as_ref()))
                        .map(|(key, value)| (key.into_owned(), value.into_owned()))
                        .collect();
                    if kept.is_empty() {
                        url.set_query(None);
                    } else {
                        let query = url::form_urlencoded::Serializer::new(String::new())
                            .extend_pairs(kept)
                            .finish();
                        url.set_query(Some(&query));
                    }
                }
            }

            let mut cleaned = url.to_string();
            for raw_rule in &set.raw_rules {
                cleaned = raw_rule.replace_all(&cleaned, "").into_owned();
            }
            if let Ok(parsed) = Url::parse(&cleaned) {
                url = parsed;
            }
        }

        if touched {
            url.to_string()
        } else {
            matched.to_string()
        }
    }

    /// Clean every URL in a message content.
    pub fn clean_content(&self, content: &str) -> String {
        if !content.contains("http://") && !content.contains("https://") {
            return content.to_string();
        }
        let mut out = String::with_capacity(content.len());
        let mut last = 0;
        for found in self.url_regex.find_iter(content) {
            let Ok(matched) = found else {
                continue;
            };
            out.push_str(&content[last..matched.start()]);
            out.push_str(&self.replacer(matched.as_str()));
            last = matched.end();
        }
        out.push_str(&content[last..]);
        out
    }
}

impl Default for ClearUrls {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for ClearUrls {
    fn meta(&self) -> PluginMeta {
        let mut meta = PluginMeta::new(
            "ClearURLs",
            "Automatically removes tracking elements from URLs you send",
        );
        meta.authors = &["adryd", "thororen"];
        meta.tags = &["Privacy", "Utility"];
        meta
    }

    fn on_rest_request(&self, _env: &PluginEnv, req: &mut RestRequest) -> Verdict {
        let changed = edit_message_payload(req, |payload| {
            let Some(content) = payload.get("content").and_then(Value::as_str) else {
                return false;
            };
            let cleaned = self.clean_content(content);
            if cleaned == content {
                return false;
            }
            payload["content"] = Value::String(cleaned);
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

    fn request(method: &str, path: &str, body: Value) -> RestRequest {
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
    fn strips_tracking_params() {
        let plugin = ClearUrls::new();
        let cleaned = plugin.clean_content("look https://example.com/page?utm_source=x&id=42&utm_medium=y ok");
        assert_eq!(cleaned, "look https://example.com/page?id=42 ok");
    }

    #[test]
    fn keeps_urls_without_tracking_params() {
        let plugin = ClearUrls::new();
        let content = "https://example.com/page?id=42 and https://discord.com/channels/1/2";
        assert_eq!(plugin.clean_content(content), content);
    }

    #[test]
    fn cleans_message_create_and_edit() {
        let plugin = ClearUrls::new();
        let env = PluginEnv {
            name: "ClearURLs".into(),
            settings: Default::default(),
            data_dir: Default::default(),
        };
        let mut create = request(
            "POST",
            "/api/v9/channels/10/messages",
            json!({"content": "https://youtu.be/dQw4w9WgXcQ?si=tracking&t=42"}),
        );
        assert_eq!(plugin.on_rest_request(&env, &mut create), Verdict::Changed);
        assert_eq!(
            create.json().unwrap()["content"],
            "https://youtu.be/dQw4w9WgXcQ?t=42"
        );

        let mut edit = request(
            "PATCH",
            "/api/v9/channels/10/messages/55",
            json!({"content": "https://open.spotify.com/track/abc?si=xyz"}),
        );
        assert_eq!(plugin.on_rest_request(&env, &mut edit), Verdict::Changed);
        assert_eq!(
            edit.json().unwrap()["content"],
            "https://open.spotify.com/track/abc"
        );

        // Other endpoints and non-message payloads are left alone.
        let mut other = request("POST", "/api/v9/channels/10/typing", json!({"content": "https://x.test/?utm_source=a"}));
        assert_eq!(plugin.on_rest_request(&env, &mut other), Verdict::Pass);
    }
}
