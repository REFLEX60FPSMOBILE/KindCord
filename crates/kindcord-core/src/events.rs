//! Event types passed to plugins.
//!
//! Vencord patches Discord's JavaScript and hooks its functions. KindCord
//! cannot do that on Discord Phoenix (there is no JavaScript), so plugins see
//! the two places where Discord's protocol is plain data instead: outgoing
//! REST requests and Gateway frames.

use serde_json::Value;

/// An outgoing Discord REST request, e.g. `POST /api/v9/channels/123/messages`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestRequest {
    /// HTTP method, uppercase (`GET`, `POST`, `PATCH`, ...).
    pub method: String,
    /// API host, e.g. `discord.com`.
    pub host: String,
    /// Path without the query string, e.g. `/api/v9/channels/123/messages`.
    pub path: String,
    /// Raw query string without the leading `?`, if any.
    pub query: Option<String>,
    /// Value of the `Content-Type` header, if present.
    pub content_type: Option<String>,
    /// Request body bytes, if any.
    pub body: Option<Vec<u8>>,
}

impl RestRequest {
    /// Parse the body as JSON. Returns `None` for multipart or invalid bodies.
    pub fn json(&self) -> Option<Value> {
        let body = self.body.as_deref()?;
        serde_json::from_slice(body).ok()
    }

    /// Replace the body with a JSON value and mark the content type as JSON.
    pub fn set_json(&mut self, value: &Value) {
        self.body = Some(serde_json::to_vec(value).expect("JSON value always serializes"));
        self.content_type = Some("application/json".to_string());
    }

    /// Whether the request body is JSON.
    pub fn is_json(&self) -> bool {
        self.content_type
            .as_deref()
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("json"))
    }

    /// Whether the body is `multipart/form-data`.
    pub fn is_multipart(&self) -> bool {
        self.content_type
            .as_deref()
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("multipart/form-data"))
    }

    /// Path segments, ignoring empty segments.
    pub fn segments(&self) -> Vec<&str> {
        self.path.split('/').filter(|s| !s.is_empty()).collect()
    }

    /// Segments after the `/api/vN/` prefix.
    ///
    /// Returns `None` for anything that is not a versioned Discord API route.
    pub fn api_segments(&self) -> Option<Vec<&str>> {
        let segments = self.segments();
        if segments.len() < 3 || segments[0] != "api" {
            return None;
        }
        let version = segments[1].strip_prefix('v')?;
        if version.is_empty() || !version.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        Some(segments[2..].to_vec())
    }

    /// The channel id for `POST /channels/{id}/typing`.
    pub fn typing_channel_id(&self) -> Option<&str> {
        if self.method != "POST" {
            return None;
        }
        match self.api_segments()?.as_slice() {
            ["channels", channel_id, "typing"] => Some(channel_id),
            _ => None,
        }
    }

    /// The channel id and (for edits) message id of a message create/edit request.
    pub fn message_write(&self) -> Option<MessageWrite<'_>> {
        let segments = self.api_segments()?;
        match (self.method.as_str(), segments.as_slice()) {
            ("POST", ["channels", channel_id, "messages"]) => Some(MessageWrite {
                channel_id,
                message_id: None,
            }),
            ("PATCH", ["channels", channel_id, "messages", message_id]) => Some(MessageWrite {
                channel_id,
                message_id: Some(*message_id),
            }),
            _ => None,
        }
    }

    /// The channel id for a message attachment upload (`POST /channels/{id}/attachments`).
    pub fn attachment_upload_channel_id(&self) -> Option<&str> {
        if self.method != "POST" {
            return None;
        }
        match self.api_segments()?.as_slice() {
            ["channels", channel_id, "attachments"] => Some(channel_id),
            _ => None,
        }
    }
}

/// A message create or edit request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageWrite<'a> {
    pub channel_id: &'a str,
    /// `None` for a create, `Some(message_id)` for an edit.
    pub message_id: Option<&'a str>,
}

/// A Gateway dispatch event (`op: 0`), e.g. `MESSAGE_CREATE`.
#[derive(Debug, Clone)]
pub struct GatewayEvent {
    /// Event name from the Gateway payload's `t` field.
    pub name: String,
    /// The full Gateway payload: `{ "op": 0, "t": "...", "s": N, "d": { ... } }`.
    pub payload: Value,
}

impl GatewayEvent {
    /// The event data (`d`).
    pub fn data(&self) -> &Value {
        &self.payload["d"]
    }

    /// Mutable event data (`d`).
    pub fn data_mut(&mut self) -> &mut Value {
        &mut self.payload["d"]
    }
}

/// What a hook decided to do with an event.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Leave the event unchanged.
    Pass,
    /// The event was modified.
    Changed,
    /// Do not forward the event; answer locally instead (REST requests only).
    Drop { status: u16, body: Option<Value> },
}

impl Verdict {
    /// Whether the verdict reports a modification.
    pub fn changed(&self) -> bool {
        matches!(self, Verdict::Changed)
    }
}

/// A response generated locally instead of forwarding the request upstream.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalResponse {
    pub status: u16,
    pub body: Option<Value>,
}
