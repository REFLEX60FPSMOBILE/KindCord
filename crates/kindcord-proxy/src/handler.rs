//! hudsucker handlers that connect Discord traffic to KindCord plugins.

use hudsucker::hyper::header::{CONTENT_LENGTH, CONTENT_TYPE, TRANSFER_ENCODING, UPGRADE};
use hudsucker::hyper::{Method, Request, Response, StatusCode, Uri};
use hudsucker::tokio_tungstenite::tungstenite::Message;
use hudsucker::{
    Body, HttpContext, HttpHandler, RequestOrResponse, WebSocketContext, WebSocketHandler,
};
use http_body_util::BodyExt;
use serde_json::Value;
use std::sync::Arc;
use kindcord_core::{PluginManager, RestRequest};

/// Shared HTTP handler: REST requests pass through the plugin chain, Gateway
/// upgrade requests are rewritten to use uncompressed JSON frames.
#[derive(Clone)]
pub struct VencordHandler {
    pub manager: Arc<PluginManager>,
    pub intercept_hosts: Arc<Vec<String>>,
}

/// Shared WebSocket handler: Gateway payloads pass through the plugin chain.
#[derive(Clone)]
pub struct GatewayHandler {
    pub manager: Arc<PluginManager>,
}

/// Whether `host` equals one of the intercepted domains or is a subdomain of one.
pub(crate) fn host_matches(host: &str, suffixes: &[String]) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    suffixes.iter().any(|suffix| {
        let suffix = suffix.trim_start_matches('.').to_ascii_lowercase();
        host == suffix || host.ends_with(&format!(".{suffix}"))
    })
}

/// Remove one query parameter from a URI, keeping the rest untouched.
pub(crate) fn strip_query_param(uri: &Uri, key: &str) -> Option<Uri> {
    let query = uri.query()?;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty() && pair.split('=').next() != Some(key))
        .collect();
    if kept.len() == query.split('&').filter(|p| !p.is_empty()).count() {
        return None;
    }
    let path_and_query = if kept.is_empty() {
        uri.path().to_string()
    } else {
        format!("{}?{}", uri.path(), kept.join("&"))
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(path_and_query.parse().ok()?);
    Uri::from_parts(parts).ok()
}

fn is_websocket_upgrade(req: &Request<Body>) -> bool {
    req.method() == Method::GET
        && req
            .headers()
            .get(UPGRADE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
}

fn error_response(status: StatusCode, message: &str) -> RequestOrResponse {
    let body = serde_json::json!({ "error": message }).to_string();
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("valid error response")
        .into()
}

impl HttpHandler for VencordHandler {
    async fn handle_request(&mut self, _ctx: &HttpContext, req: Request<Body>) -> RequestOrResponse {
        // CONNECT is handled by hudsucker after `should_intercept_connect`.
        if req.method() == Method::CONNECT {
            return req.into();
        }

        let host = req
            .uri()
            .host()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !host_matches(&host, &self.intercept_hosts) {
            return req.into();
        }

        // Discord Gateway: the client asks for a compressed stream
        // (`compress=zstd-stream` or `zlib-stream`). Without the parameter the
        // Gateway sends plain JSON text frames, which plugins can read and edit.
        if is_websocket_upgrade(&req) {
            if let Some(uri) = strip_query_param(req.uri(), "compress") {
                let (mut parts, body) = req.into_parts();
                parts.uri = uri;
                return Request::from_parts(parts, body).into();
            }
            return req.into();
        }

        // Plugins only see Discord REST API requests.
        let path = req.uri().path().to_string();
        if !path.starts_with("/api/") {
            return req.into();
        }
        let query = req.uri().query().map(str::to_string);
        let content_type = req
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);

        let (parts, body) = req.into_parts();
        let collected = match body.collect().await {
            Ok(collected) => collected.to_bytes(),
            Err(err) => {
                eprintln!(
                    "[kindcord] could not read {} {} body: {err}",
                    parts.method, parts.uri
                );
                return error_response(StatusCode::BAD_REQUEST, "could not read request body");
            }
        };

        let mut rest = RestRequest {
            method: parts.method.as_str().to_string(),
            host,
            path,
            query,
            content_type,
            body: if collected.is_empty() {
                None
            } else {
                Some(collected.to_vec())
            },
        };

        let outcome = self.manager.dispatch_rest_request(&mut rest);

        if let Some(local) = outcome.local_response {
            let status = StatusCode::from_u16(local.status).unwrap_or(StatusCode::OK);
            let mut builder = Response::builder().status(status);
            let body = match local.body {
                Some(value) => {
                    builder = builder.header(CONTENT_TYPE, "application/json");
                    serde_json::to_vec(&value).unwrap_or_default()
                }
                None => Vec::new(),
            };
            let response = builder.body(Body::from(body)).expect("valid local response");
            return RequestOrResponse::Response(response);
        }

        let mut request = Request::from_parts(parts, Body::from(collected));
        if outcome.changed {
            let new_body = rest.body.unwrap_or_default();
            let headers = request.headers_mut();
            if let Some(content_type) = rest.content_type {
                if let Ok(value) = content_type.parse() {
                    headers.insert(CONTENT_TYPE, value);
                }
            }
            if let Ok(value) = new_body.len().to_string().parse() {
                headers.insert(CONTENT_LENGTH, value);
            }
            headers.remove(TRANSFER_ENCODING);
            *request.body_mut() = Body::from(new_body);
        }
        request.into()
    }

    async fn should_intercept_connect(&mut self, _ctx: &HttpContext, req: &Request<Body>) -> bool {
        let host = req
            .uri()
            .authority()
            .map(|authority| authority.host().to_ascii_lowercase())
            .unwrap_or_default();
        host_matches(&host, &self.intercept_hosts)
    }
}

impl WebSocketHandler for GatewayHandler {
    async fn handle_message(&mut self, ctx: &WebSocketContext, message: Message) -> Option<Message> {
        let from_server = matches!(ctx, WebSocketContext::ServerToClient { .. });

        let (text, binary) = match &message {
            Message::Text(text) => (text.as_str().to_string(), false),
            Message::Binary(bytes) => (std::str::from_utf8(bytes).ok()?.to_string(), true),
            // Ping, pong and close frames pass through.
            _ => return Some(message),
        };

        let Ok(mut payload) = serde_json::from_str::<Value>(&text) else {
            return Some(message);
        };
        if !payload.is_object() {
            return Some(message);
        }

        let outcome = if from_server {
            // Only dispatch events (`op: 0`) reach plugins; hello, heartbeat
            // ack and other control payloads pass through untouched.
            if payload.get("op").and_then(Value::as_u64) != Some(0) {
                return Some(message);
            }
            let name = payload.get("t").and_then(Value::as_str)?.to_string();
            self.manager.dispatch_gateway_event(&name, &mut payload)
        } else {
            if payload.get("op").is_none() {
                return Some(message);
            }
            self.manager.dispatch_gateway_send(&mut payload)
        };

        if outcome.dropped {
            return None;
        }
        if !outcome.changed {
            return Some(message);
        }
        let text = serde_json::to_string(&payload).ok()?;
        Some(if binary {
            Message::binary(text.into_bytes())
        } else {
            Message::text(text)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_matching_accepts_domains_and_subdomains() {
        let hosts = vec!["discord.com".to_string(), "discord.gg".to_string()];
        assert!(host_matches("discord.com", &hosts));
        assert!(host_matches("gateway.discord.gg", &hosts));
        assert!(host_matches("GATEWAY.DISCORD.GG", &hosts));
        assert!(!host_matches("discord.com.evil.example", &hosts));
        assert!(!host_matches("notdiscord.com", &hosts));
        assert!(!host_matches("cdn.discordapp.com", &hosts));
        assert!(!host_matches("", &hosts));
    }

    #[test]
    fn strips_only_the_requested_query_parameter() {
        let uri: Uri = "wss://gateway.discord.gg/?v=10&encoding=json&compress=zstd-stream"
            .parse()
            .unwrap();
        let stripped = strip_query_param(&uri, "compress").unwrap();
        assert_eq!(stripped.to_string(), "wss://gateway.discord.gg/?v=10&encoding=json");

        let only: Uri = "wss://gateway.discord.gg/gateway?compress=zlib-stream".parse().unwrap();
        assert_eq!(
            strip_query_param(&only, "compress").unwrap().to_string(),
            "wss://gateway.discord.gg/gateway"
        );

        let untouched: Uri = "wss://gateway.discord.gg/?v=10&encoding=json".parse().unwrap();
        assert!(strip_query_param(&untouched, "compress").is_none());
    }
}
