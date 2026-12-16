//! Integration tests of the local web interface: HTTP page, JSON API,
//! live plugin toggles persisted to settings.json, MessageLogger search.

use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use kindcord_core::{PluginManager, Settings};
use kindcord_plugins::{builtin_plugins, message_log_path};
use kindcord_proxy::web::{start_web_ui, WebUiConfig};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kindcord-web-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn decode_chunked(mut rest: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = find(rest, b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&rest[..pos]);
        let size = usize::from_str_radix(size_line.trim(), 16).unwrap_or(0);
        rest = &rest[pos + 2..];
        if size == 0 || rest.len() < size {
            break;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size..];
        if let Some(stripped) = rest.strip_prefix(b"\r\n") {
            rest = stripped;
        }
    }
    out
}

struct HttpResponse {
    status: u16,
    body: String,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|err| panic!("invalid JSON ({err}): {}", self.body))
    }
}

async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if let Some(body) = body {
        raw.push_str("Content-Type: application/json\r\n");
        raw.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    raw.push_str("\r\n");
    if let Some(body) = body {
        raw.push_str(body);
    }
    stream.write_all(raw.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();

    let head_end = find(&response, b"\r\n\r\n").expect("HTTP response head");
    let head = String::from_utf8_lossy(&response[..head_end]).to_string();
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let body_bytes = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        decode_chunked(&response[head_end + 4..])
    } else {
        response[head_end + 4..].to_vec()
    };
    HttpResponse {
        status,
        body: String::from_utf8_lossy(&body_bytes).to_string(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_ui_lists_toggles_plugins_and_searches_history() {
    let dir = temp_dir("api");
    let settings_path = dir.join("settings.json");
    let log_path = message_log_path(&dir);
    std::fs::create_dir_all(log_path.parent().unwrap()).unwrap();
    let delete_entry = json!({
        "type": "delete", "at": 1700000000000u64, "id": "m1", "channel_id": "c1",
        "message": {
            "id": "m1", "channel_id": "c1", "guild_id": "g1",
            "author_id": "u1", "author_name": "Alice",
            "content": "Bonjour le monde", "attachments": [], "deleted": true, "edit_history": []
        }
    });
    let edit_entry = json!({
        "type": "edit", "at": 1700000001000u64, "id": "m2", "channel_id": "c2",
        "previous_content": "avant", "new_content": "après"
    });
    std::fs::write(
        &log_path,
        format!("{}\n{}\nnot json\n", delete_entry, edit_entry),
    )
    .unwrap();

    let manager = Arc::new(PluginManager::new(
        Settings::default(),
        dir.clone(),
        builtin_plugins(),
    ));
    let ui = start_web_ui(WebUiConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        manager: Arc::clone(&manager),
        settings_path: Some(settings_path.clone()),
        messages_log: log_path.clone(),
    })
    .await
    .unwrap();
    let addr = ui.addr();
    assert!(ui.url().starts_with("http://127.0.0.1:"));

    // HTML page.
    let index = request(addr, "GET", "/", None).await;
    assert_eq!(index.status, 200);
    assert!(index.body.contains("KindCord"));
    assert!(index.body.contains("MessageLogger"));
    assert!(index.body.contains("plugins"));

    // Unknown route gives a JSON 404.
    let missing = request(addr, "GET", "/nope", None).await;
    assert_eq!(missing.status, 404);
    assert!(missing.json()["error"].is_string());

    // Status.
    let status = request(addr, "GET", "/api/status", None).await.json();
    assert_eq!(status["name"], "KindCord");
    assert_eq!(status["activePlugins"], json!([]));
    assert_eq!(status["messageLog"], log_path.display().to_string());

    // Plugin list: every built-in plugin, all disabled at first.
    let plugins = request(addr, "GET", "/api/plugins", None).await.json();
    let list = plugins["plugins"].as_array().unwrap();
    assert_eq!(list.len(), 9);
    let names: Vec<&str> = list.iter().map(|p| p["name"].as_str().unwrap()).collect();
    for expected in [
        "ClearURLs",
        "NoReplyMention",
        "FakeNitro",
        "SilentTyping",
        "AnonymiseFileNames",
        "NoTrack",
        "ShowHiddenChannels",
        "MessageLogger",
        "iLoveSpam",
    ] {
        assert!(names.contains(&expected), "missing {expected}");
    }
    assert!(list.iter().all(|p| p["enabled"] == false && p["active"] == false));

    // Enable SilentTyping live: applied in the manager and saved on disk.
    let toggled = request(
        addr,
        "POST",
        "/api/plugins/SilentTyping",
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(toggled.status, 200);
    let body = toggled.json();
    assert_eq!(body["plugin"]["name"], "SilentTyping");
    assert_eq!(body["plugin"]["enabled"], true);
    assert_eq!(body["plugin"]["active"], true);
    assert!(body["plugin"].get("warning").is_none());
    assert!(manager.is_enabled("SilentTyping"));
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(saved["plugins"]["SilentTyping"]["enabled"], true);

    // Disable live: applied and saved.
    let toggled = request(
        addr,
        "POST",
        "/api/plugins/SilentTyping",
        Some(r#"{"enabled":false}"#),
    )
    .await
    .json();
    assert_eq!(toggled["plugin"]["enabled"], false);
    assert!(!manager.is_enabled("SilentTyping"));
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(saved["plugins"]["SilentTyping"]["enabled"], false);

    // Error cases keep the server healthy.
    let unknown = request(
        addr,
        "POST",
        "/api/plugins/DoesNotExist",
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(unknown.status, 404);
    assert!(unknown.json()["error"].as_str().unwrap().contains("inconnu"));
    let bad_body = request(addr, "POST", "/api/plugins/SilentTyping", Some(r#"{"enabled":"yes"}"#)).await;
    assert_eq!(bad_body.status, 400);

    // Message history: newest first, invalid lines ignored.
    let all = request(addr, "GET", "/api/messages", None).await.json();
    assert_eq!(all["total"], 2);
    assert_eq!(all["entries"].as_array().unwrap().len(), 2);
    assert_eq!(all["entries"][0]["id"], "m2");
    assert_eq!(all["entries"][1]["id"], "m1");
    assert_eq!(all["entries"][1]["message"]["author_name"], "Alice");

    // Search by content (case-insensitive), author, and type filter.
    let search = request(addr, "GET", "/api/messages?q=BONJOUR", None).await.json();
    assert_eq!(search["total"], 1);
    assert_eq!(search["entries"][0]["id"], "m1");
    let search = request(addr, "GET", "/api/messages?q=alice", None).await.json();
    assert_eq!(search["total"], 1);
    let search = request(addr, "GET", "/api/messages?q=zzz", None).await.json();
    assert_eq!(search["total"], 0);
    let deletes = request(addr, "GET", "/api/messages?type=delete", None).await.json();
    assert_eq!(deletes["total"], 1);
    assert_eq!(deletes["entries"][0]["id"], "m1");
    let edits = request(addr, "GET", "/api/messages?type=edit&limit=1", None).await.json();
    assert_eq!(edits["total"], 1);
    assert_eq!(edits["entries"][0]["id"], "m2");

    ui.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_ui_reports_missing_history_file_as_empty() {
    let dir = temp_dir("empty");
    let manager = Arc::new(PluginManager::new(
        Settings::default(),
        dir.clone(),
        kindcord_plugins::builtin_plugins(),
    ));
    let ui = start_web_ui(WebUiConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        manager,
        settings_path: None,
        messages_log: message_log_path(&dir),
    })
    .await
    .unwrap();
    let data = request(ui.addr(), "GET", "/api/messages?q=test", None)
        .await
        .json();
    assert_eq!(data["total"], 0);
    assert_eq!(data["exists"], false);
    assert_eq!(data["entries"], json!([]));
    ui.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
    // Give the server task a moment to release the port before the test ends.
    tokio::time::sleep(Duration::from_millis(10)).await;
}
