//! Helpers shared by the ported plugins.

use serde_json::Value;
use kindcord_core::multipart::Multipart;
use kindcord_core::RestRequest;

/// Edit the JSON message payload of a message create/edit request, whether it
/// is a plain JSON body or the `payload_json` part of a multipart upload.
///
/// `f` returns `true` when it changed something. Returns whether the request
/// body was modified.
pub(crate) fn edit_message_payload(
    req: &mut RestRequest,
    f: impl FnOnce(&mut Value) -> bool,
) -> bool {
    if req.message_write().is_none() {
        return false;
    }

    if req.is_json() {
        let Some(mut value) = req.json() else {
            return false;
        };
        if f(&mut value) {
            req.set_json(&value);
            true
        } else {
            false
        }
    } else if req.is_multipart() {
        let Some(content_type) = req.content_type.clone() else {
            return false;
        };
        let Some(mut form) = req
            .body
            .as_deref()
            .and_then(|body| Multipart::parse(&content_type, body))
        else {
            return false;
        };
        let Some(index) = form
            .parts
            .iter()
            .position(|part| part.name().as_deref() == Some("payload_json"))
        else {
            return false;
        };
        let Ok(mut value) = serde_json::from_slice::<Value>(&form.parts[index].body) else {
            return false;
        };
        if !f(&mut value) {
            return false;
        }
        let Ok(bytes) = serde_json::to_vec(&value) else {
            return false;
        };
        form.parts[index].body = bytes;
        req.body = Some(form.to_bytes());
        true
    } else {
        false
    }
}

/// Parse a Vencord list setting (comma or whitespace separated IDs).
pub(crate) fn list_setting(value: &str) -> Vec<&str> {
    value
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect()
}

/// Whether a Vencord list setting (comma or whitespace separated IDs) contains `needle`.
pub(crate) fn list_setting_contains(value: &str, needle: &str) -> bool {
    !needle.is_empty() && list_setting(value).contains(&needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_setting_handles_commas_and_spaces() {
        assert_eq!(list_setting("1, 2  3\n4"), vec!["1", "2", "3", "4"]);
        assert!(list_setting_contains("123, 456", "456"));
        assert!(!list_setting_contains("123, 456", "45"));
        assert!(!list_setting_contains("", ""));
    }
}
