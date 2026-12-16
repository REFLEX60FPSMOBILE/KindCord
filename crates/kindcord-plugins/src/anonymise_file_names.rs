//! Port of Vencord's AnonymiseFileNames plugin.
//!
//! Original: `src/plugins/anonymiseFileNames/index.tsx` by fawn (GPL-3.0-or-later).
//!
//! Vencord renames the upload object in the message editor. KindCord renames
//! the files in the upload requests instead:
//!
//! - `POST /api/vN/channels/{id}/attachments` (multipart): file parts and the
//!   `payload_json` attachments are renamed; the mapping is remembered for the
//!   message that follows.
//! - `POST /api/vN/channels/{id}/messages` with `attachments`: the attachment
//!   filenames are replaced with the anonymous names.
//! - Old style uploads (`POST .../messages` multipart with `files[n]`) are
//!   renamed directly.
//!
//! The client's per-upload toggle does not exist in the proxy; the
//! `anonymiseByDefault` setting decides whether the plugin renames uploads.

use crate::util::edit_message_payload;
use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use kindcord_core::multipart::Multipart;
use kindcord_core::{Plugin, PluginEnv, PluginMeta, RestRequest, Verdict};

const RANDOM_CHARS: &[u8] = b"0123456789bdfhjkmnpqrstvwxz";
const MAX_PENDING: usize = 500;
static SEED_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
struct Pending {
    channel_id: String,
    original: String,
    anonymised: String,
}

/// AnonymiseFileNames plugin.
pub struct AnonymiseFileNames {
    pending: Mutex<VecDeque<Pending>>,
}

/// Build a short random string in the same alphabet as Vencord.
fn random_string(length: usize) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let counter = SEED_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut state = nanos ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (std::process::id() as u64);
    if state == 0 {
        state = 0x2545_F491_4F6C_DD1D;
    }
    let mut out = String::with_capacity(length);
    for _ in 0..length {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push(RANDOM_CHARS[(state % RANDOM_CHARS.len() as u64) as usize] as char);
    }
    out
}

/// Split a filename like Vencord: `.tar.*` archives keep their double extension.
fn split_extension(filename: &str) -> (&str, &str) {
    if let Some(dot) = filename.rfind(".tar.") {
        let suffix = &filename[dot + 5..];
        if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_alphanumeric()) {
            return (&filename[..dot], &filename[dot..]);
        }
    }
    match filename.rfind('.') {
        Some(dot) if dot > 0 => (&filename[..dot], &filename[dot..]),
        _ => (filename, ""),
    }
}

fn method_number(env: &PluginEnv) -> u64 {
    match env.value("method") {
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0) % 3,
        Some(Value::String(text)) => match text.to_ascii_lowercase().as_str() {
            "consistent" => 1,
            "timestamp" => 2,
            _ => 0,
        },
        _ => 0,
    }
}

impl AnonymiseFileNames {
    /// Create the plugin.
    pub fn new() -> Self {
        Self {
            pending: Mutex::new(VecDeque::new()),
        }
    }

    /// Generate the anonymous name for an uploaded file.
    pub fn new_filename(&self, env: &PluginEnv, original: &str) -> String {
        let (_, extension) = split_extension(original);
        match method_number(env) {
            1 => format!("{}{}", env.string("consistent", "image"), extension),
            2 => {
                let millis = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                format!("{millis}{extension}")
            }
            _ => {
                let length = env.u64("randomisedLength", 7).max(1) as usize;
                format!("{}{}", random_string(length), extension)
            }
        }
    }

    fn push_pending(&self, channel_id: &str, original: &str, anonymised: &str) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.push_back(Pending {
                channel_id: channel_id.to_string(),
                original: original.to_string(),
                anonymised: anonymised.to_string(),
            });
            while pending.len() > MAX_PENDING {
                pending.pop_front();
            }
        }
    }

    /// Resolve the anonymous name for an attachment referenced by a message.
    ///
    /// Uses the mapping recorded during upload when available. If the client
    /// already sends the anonymous name, keeps it. Otherwise generates a name.
    fn resolve_attachment_name(&self, env: &PluginEnv, channel_id: &str, name: &str) -> String {
        if let Ok(mut pending) = self.pending.lock() {
            if let Some(pos) = pending
                .iter()
                .rposition(|p| p.channel_id == channel_id && p.original == name)
            {
                if let Some(entry) = pending.remove(pos) {
                    return entry.anonymised;
                }
            }
            if let Some(pos) = pending
                .iter()
                .rposition(|p| p.channel_id == channel_id && p.anonymised == name)
            {
                pending.remove(pos);
                return name.to_string();
            }
        }
        self.new_filename(env, name)
    }

    fn rewrite_json_attachments(
        &self,
        env: &PluginEnv,
        channel_id: &str,
        payload: &mut Value,
    ) -> bool {
        let Some(attachments) = payload.get_mut("attachments").and_then(Value::as_array_mut) else {
            return false;
        };
        let mut changed = false;
        for attachment in attachments {
            let Some(filename) = attachment.get("filename").and_then(Value::as_str) else {
                continue;
            };
            let new_name = self.resolve_attachment_name(env, channel_id, filename);
            if new_name != filename {
                attachment["filename"] = Value::String(new_name);
                changed = true;
            }
        }
        changed
    }

    /// Rename the `files[n]` parts and the `payload_json` attachments of an
    /// upload form. Returns whether anything changed.
    fn anonymise_upload_form(
        &self,
        env: &PluginEnv,
        channel_id: &str,
        form: &mut Multipart,
        record: bool,
    ) -> bool {
        let mut renames: Vec<(usize, String, String)> = Vec::new();
        for (index, part) in form.parts.iter().enumerate() {
            let Some(name) = part.name() else {
                continue;
            };
            if !name.starts_with("files[") {
                continue;
            }
            let Some(original) = part.filename() else {
                continue;
            };
            let anonymised = self.new_filename(env, &original);
            renames.push((index, original, anonymised));
        }
        if renames.is_empty() {
            return false;
        }

        for (index, _, anonymised) in &renames {
            form.parts[*index].set_filename(anonymised);
        }

        if let Some(payload_index) = form
            .parts
            .iter()
            .position(|part| part.name().as_deref() == Some("payload_json"))
        {
            if let Ok(mut payload) =
                serde_json::from_slice::<Value>(&form.parts[payload_index].body)
            {
                let mut changed = false;
                if let Some(attachments) = payload.get_mut("attachments").and_then(Value::as_array_mut)
                {
                    for attachment in attachments {
                        let original = attachment
                            .get("filename")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let id = attachment.get("id").and_then(Value::as_u64);
                        let replacement = renames
                            .iter()
                            .find(|(index, original_name, _)| {
                                id == Some(*index as u64)
                                    || original.as_deref() == Some(original_name.as_str())
                            })
                            .map(|(_, _, anonymised)| anonymised.clone());
                        if let Some(new_name) = replacement {
                            if original.as_deref() != Some(new_name.as_str()) {
                                attachment["filename"] = Value::String(new_name);
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    if let Ok(bytes) = serde_json::to_vec(&payload) {
                        form.parts[payload_index].body = bytes;
                    }
                }
            }
        }

        if record {
            for (_, original, anonymised) in &renames {
                self.push_pending(channel_id, original, anonymised);
            }
        }
        true
    }
}

impl Default for AnonymiseFileNames {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for AnonymiseFileNames {
    fn meta(&self) -> PluginMeta {
        let mut meta = PluginMeta::new("AnonymiseFileNames", "Anonymise uploaded file names");
        meta.authors = &["fawn"];
        meta.tags = &["Privacy", "Utility"];
        meta
    }

    fn default_settings(&self) -> Map<String, Value> {
        serde_json::from_value(serde_json::json!({
            "anonymiseByDefault": true,
            "method": 0,
            "randomisedLength": 7,
            "consistent": "image"
        }))
        .expect("valid default settings")
    }

    fn on_rest_request(&self, env: &PluginEnv, req: &mut RestRequest) -> Verdict {
        if !env.bool("anonymiseByDefault", true) {
            return Verdict::Pass;
        }

        // Plain JSON message create with attachments.
        if let Some(write) = req.message_write() {
            if write.message_id.is_none() && !req.is_multipart() {
                let channel_id = write.channel_id.to_string();
                let changed = edit_message_payload(req, |payload| {
                    self.rewrite_json_attachments(env, &channel_id, payload)
                });
                return if changed { Verdict::Changed } else { Verdict::Pass };
            }
        }

        let channel_id = match (
            req.attachment_upload_channel_id(),
            req.message_write().filter(|write| write.message_id.is_none()),
        ) {
            (Some(channel_id), _) => channel_id.to_string(),
            (None, Some(write)) => write.channel_id.to_string(),
            _ => return Verdict::Pass,
        };
        if !req.is_multipart() {
            return Verdict::Pass;
        }
        let Some(content_type) = req.content_type.clone() else {
            return Verdict::Pass;
        };
        let Some(mut form) = req
            .body
            .as_deref()
            .and_then(|body| Multipart::parse(&content_type, body))
        else {
            return Verdict::Pass;
        };
        let record = req.attachment_upload_channel_id().is_some();
        if self.anonymise_upload_form(env, &channel_id, &mut form, record) {
            req.body = Some(form.to_bytes());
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

    fn env(settings: Value) -> PluginEnv {
        PluginEnv {
            name: "AnonymiseFileNames".into(),
            settings: serde_json::from_value(settings).unwrap(),
            data_dir: Default::default(),
        }
    }

    fn default_env() -> PluginEnv {
        let plugin = AnonymiseFileNames::new();
        env(Value::Object(plugin.default_settings()))
    }

    fn upload_request(boundary: &str, filename: &str) -> RestRequest {
        let body = format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n{{\"attachments\":[{{\"id\":0,\"filename\":\"{f}\"}}]}}\r\n--{b}\r\nContent-Disposition: form-data; name=\"files[0]\"; filename=\"{f}\"\r\nContent-Type: image/png\r\n\r\nDATA\r\n--{b}--\r\n",
            b = boundary,
            f = filename
        );
        RestRequest {
            method: "POST".into(),
            host: "discord.com".into(),
            path: "/api/v9/channels/77/attachments".into(),
            query: None,
            content_type: Some(format!("multipart/form-data; boundary={boundary}")),
            body: Some(body.into_bytes()),
        }
    }

    #[test]
    fn random_names_keep_extension_and_length() {
        let plugin = AnonymiseFileNames::new();
        let env = default_env();
        let name = plugin.new_filename(&env, "holiday photo.PNG");
        assert!(name.ends_with(".PNG"));
        assert_eq!(name.len(), 7 + ".PNG".len());
        assert!(name[..7].bytes().all(|b| RANDOM_CHARS.contains(&b)));

        let archive = plugin.new_filename(&env, "backup.tar.gz");
        assert!(archive.ends_with(".tar.gz"));
        assert_eq!(archive.len(), 7 + ".tar.gz".len());
    }

    #[test]
    fn consistent_and_timestamp_methods() {
        let plugin = AnonymiseFileNames::new();
        let consistent = env(json!({"anonymiseByDefault": true, "method": 1, "consistent": "image"}));
        assert_eq!(plugin.new_filename(&consistent, "cat.jpg"), "image.jpg");
        let named = env(json!({"anonymiseByDefault": true, "method": "consistent", "consistent": "file"}));
        assert_eq!(plugin.new_filename(&named, "cat.jpg"), "file.jpg");
        let timestamp = env(json!({"anonymiseByDefault": true, "method": 2}));
        let name = plugin.new_filename(&timestamp, "cat.jpg");
        assert!(name.ends_with(".jpg"));
        assert!(name.trim_end_matches(".jpg").chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn upload_then_message_uses_same_name() {
        let plugin = AnonymiseFileNames::new();
        let env = env(json!({"anonymiseByDefault": true, "method": 1, "consistent": "image"}));
        let mut upload = upload_request("BOUND", "cat.png");
        assert_eq!(plugin.on_rest_request(&env, &mut upload), Verdict::Changed);
        let ct = upload.content_type.clone().unwrap();
        let form = Multipart::parse(&ct, upload.body.as_deref().unwrap()).unwrap();
        let file = form.part("files[0]").unwrap();
        assert_eq!(file.filename().as_deref(), Some("image.png"));
        let payload: Value = serde_json::from_slice(&form.part("payload_json").unwrap().body).unwrap();
        assert_eq!(payload["attachments"][0]["filename"], "image.png");
        assert_eq!(file.body, b"DATA");

        let mut message = RestRequest {
            method: "POST".into(),
            host: "discord.com".into(),
            path: "/api/v9/channels/77/messages".into(),
            query: None,
            content_type: Some("application/json".into()),
            body: Some(
                serde_json::to_vec(&json!({
                    "content": "",
                    "attachments": [{"id": "999", "filename": "cat.png", "uploaded_filename": "1/cat.png"}]
                }))
                .unwrap(),
            ),
        };
        assert_eq!(plugin.on_rest_request(&env, &mut message), Verdict::Changed);
        assert_eq!(
            message.json().unwrap()["attachments"][0]["filename"],
            "image.png"
        );
    }

    #[test]
    fn message_without_known_upload_is_still_anonymised() {
        let plugin = AnonymiseFileNames::new();
        let env = env(json!({"anonymiseByDefault": true, "method": 1, "consistent": "anon"}));
        let mut message = RestRequest {
            method: "POST".into(),
            host: "discord.com".into(),
            path: "/api/v9/channels/88/messages".into(),
            query: None,
            content_type: Some("application/json".into()),
            body: Some(
                serde_json::to_vec(&json!({"attachments": [{"id": "1", "filename": "notes.txt"}]}))
                    .unwrap(),
            ),
        };
        assert_eq!(plugin.on_rest_request(&env, &mut message), Verdict::Changed);
        assert_eq!(message.json().unwrap()["attachments"][0]["filename"], "anon.txt");
    }

    #[test]
    fn disabled_by_default_setting_does_nothing() {
        let plugin = AnonymiseFileNames::new();
        let env = env(json!({"anonymiseByDefault": false}));
        let mut upload = upload_request("B", "cat.png");
        assert_eq!(plugin.on_rest_request(&env, &mut upload), Verdict::Pass);
    }
}
