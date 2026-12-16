//! End-to-end tests: a local fake Discord (HTTPS REST + WebSocket Gateway)
//! behind the KindCord proxy, with a real TLS client trusting the local CA.
//!
//! They cover the full path: CONNECT interception, per-host certificate
//! generation, REST request rewriting and local answers, Gateway frame
//! rewriting, and plugins running inside the proxy.

use base64::Engine as _;
use hudsucker::rcgen::{CertificateParams, Issuer, KeyPair};
use hudsucker::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use hudsucker::rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use kindcord_core::{PluginManager, Settings};
use kindcord_plugins::{ClearUrls, ILoveSpam, MessageLogger, SilentTyping};
use kindcord_proxy::{start_proxy, CaMaterial, ProxyConfig};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_data_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kindcord-e2e-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn provider() -> hudsucker::rustls::crypto::CryptoProvider {
    #[allow(deprecated)]
    hudsucker::rustls::crypto::ring::default_provider()
}

fn make_leaf(ca: &CaMaterial) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
    let key = KeyPair::generate().unwrap();
    let params = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    let issuer: Issuer<'static, KeyPair> = ca.issuer().unwrap();
    let cert = params.signed_by(&key, &issuer).unwrap();
    let der = cert.der().clone();
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    (der, key_der)
}

fn ca_der(ca: &CaMaterial) -> Vec<u8> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(ca.cert_pem.as_bytes()).unwrap();
    pem.contents
}

fn server_config(cert: CertificateDer<'static>, key: PrivateKeyDer<'static>) -> Arc<ServerConfig> {
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

fn client_config(ca: &CaMaterial) -> Arc<ClientConfig> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(ca.cert_pem.as_bytes()).unwrap();
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(pem.contents.clone()))
        .unwrap();
    let mut config = ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn fill_at_least<S: AsyncRead + Unpin>(
    stream: &mut S,
    buf: &mut Vec<u8>,
    needed: usize,
) -> std::io::Result<bool> {
    while buf.len() < needed {
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(false);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(true)
}

/// Read one HTTP/1.1 request (headers + `Content-Length` body).
async fn read_request<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> std::io::Result<Option<RecordedRequest>> {
    let mut buf = Vec::new();
    let head_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos;
        }
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            headers.push((key.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let content_length: usize = headers
        .iter()
        .find(|(key, _)| key == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    buf.drain(..head_end + 4);
    if !fill_at_least(stream, &mut buf, content_length).await? {
        return Ok(None);
    }
    let body = buf[..content_length].to_vec();
    Ok(Some(RecordedRequest {
        method,
        target,
        headers,
        body,
    }))
}

async fn read_response<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> std::io::Result<(u16, Vec<(String, String)>, Vec<u8>)> {
    let mut buf = Vec::new();
    let head_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos;
        }
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "no response head",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let mut headers = Vec::new();
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            headers.push((key.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let content_length: usize = headers
        .iter()
        .find(|(key, _)| key == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    buf.drain(..head_end + 4);
    if !fill_at_least(stream, &mut buf, content_length).await? && buf.len() < content_length {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "truncated body",
        ));
    }
    Ok((status, headers, buf[..content_length.min(buf.len())].to_vec()))
}

/// Fake HTTPS REST upstream. Records every request and answers `{"ok":true}`.
async fn spawn_rest_upstream(
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
) -> (SocketAddr, Arc<Mutex<Vec<RecordedRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = TlsAcceptor::from(server_config(cert, key));
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_task = Arc::clone(&recorded);
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            let recorded = Arc::clone(&recorded_task);
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                if let Ok(Some(request)) = read_request(&mut tls).await {
                    recorded.lock().unwrap().push(request);
                    let body = "{\"ok\":true}";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = tls.write_all(response.as_bytes()).await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });
    (addr, recorded)
}

async fn write_ws_text<S: AsyncWriteExt + Unpin>(stream: &mut S, text: &str) {
    let payload = text.as_bytes();
    let mut frame = vec![0x81u8]; // FIN + text
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    stream.write_all(&frame).await.unwrap();
}

/// Fake WSS Gateway upstream: completes the WebSocket handshake, records the
/// upgrade request, then sends the given text frames.
async fn spawn_ws_upstream(
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    frames: Vec<String>,
) -> (SocketAddr, Arc<Mutex<Vec<RecordedRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = TlsAcceptor::from(server_config(cert, key));
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_task = Arc::clone(&recorded);
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            let recorded = Arc::clone(&recorded_task);
            let frames = frames.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let Ok(Some(request)) = read_request(&mut tls).await else {
                    return;
                };
                let Some(ws_key) = request.header("sec-websocket-key").map(str::to_string) else {
                    return;
                };
                recorded.lock().unwrap().push(request);
                let mut hasher = Sha1::new();
                hasher.update(ws_key.as_bytes());
                hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
                let accept = base64::engine::general_purpose::STANDARD
                    .encode(hasher.finalize());
                let response = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                );
                if tls.write_all(response.as_bytes()).await.is_err() {
                    return;
                }
                for frame in &frames {
                    write_ws_text(&mut tls, frame).await;
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                // Keep the socket open until the peer closes.
                let mut scratch = [0u8; 512];
                let _ = tokio::time::timeout(Duration::from_secs(3), async {
                    loop {
                        match tls.read(&mut scratch).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                })
                .await;
            });
        }
    });
    (addr, recorded)
}

/// Open a CONNECT tunnel through the proxy and run TLS with the local CA.
async fn proxy_tunnel(
    proxy: SocketAddr,
    host: &str,
    port: u16,
    client_tls: Arc<ClientConfig>,
) -> tokio_rustls::client::TlsStream<TcpStream> {
    let mut tcp = TcpStream::connect(proxy).await.unwrap();
    let connect = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n");
    tcp.write_all(connect.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let head_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos;
        }
        let mut chunk = [0u8; 1024];
        let n = tcp.read(&mut chunk).await.unwrap();
        assert!(n > 0, "proxy closed the CONNECT tunnel");
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    assert!(
        head.starts_with("HTTP/1.1 200"),
        "CONNECT rejected: {head}"
    );
    assert_eq!(buf.len(), head_end + 4, "unexpected extra bytes after CONNECT response");
    let connector = TlsConnector::from(client_tls);
    connector
        .connect(ServerName::try_from(host.to_string()).unwrap(), tcp)
        .await
        .unwrap()
}

async fn send_via_proxy(
    proxy: SocketAddr,
    port: u16,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: &[u8],
    client_tls: &Arc<ClientConfig>,
) -> (u16, Vec<u8>) {
    let mut tls = proxy_tunnel(proxy, "localhost", port, Arc::clone(client_tls)).await;
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n");
    if let Some(content_type) = content_type {
        request.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    if !body.is_empty() || method == "POST" || method == "PATCH" {
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    tls.write_all(request.as_bytes()).await.unwrap();
    tls.write_all(body).await.unwrap();
    let (status, _headers, response_body) = read_response(&mut tls).await.unwrap();
    (status, response_body)
}

async fn proxy_with(ca: &CaMaterial, manager: Arc<PluginManager>) -> kindcord_proxy::RunningProxy {
    let mut config = ProxyConfig::new(manager, ca.clone(), "127.0.0.1:0".parse().unwrap());
    config.intercept_hosts = vec!["localhost".to_string()];
    // Trust the test CA for the fake upstream (the proxy's public roots do not
    // include it).
    config.extra_upstream_roots = vec![ca_der(ca)];
    start_proxy(config).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rest_requests_are_rewritten_and_dropped() {
    let ca = CaMaterial::generate(false).unwrap();
    let (cert, key) = make_leaf(&ca);
    let (upstream_addr, recorded) = spawn_rest_upstream(cert, key).await;
    let upstream_port = upstream_addr.port();
    let client_tls = client_config(&ca);

    let mut settings = Settings::default();
    settings.set_enabled("ClearURLs", true);
    settings.set_enabled("SilentTyping", true);
    let manager = Arc::new(PluginManager::new(
        settings,
        temp_data_dir("rest"),
        vec![Box::new(ClearUrls::new()), Box::new(SilentTyping)],
    ));
    let proxy = proxy_with(&ca, manager).await;

    // 1. Typing request is answered locally with 204 and never reaches upstream.
    let (status, body) = send_via_proxy(
        proxy.addr(),
        upstream_port,
        "POST",
        "/api/v9/channels/42/typing",
        None,
        b"",
        &client_tls,
    )
    .await;
    assert_eq!(status, 204);
    assert!(body.is_empty());
    assert!(
        recorded.lock().unwrap().is_empty(),
        "the typing request must not be forwarded upstream"
    );

    // 2. Message create: ClearURLs strips the tracking parameter, Content-Length
    // is updated.
    let original =
        r#"{"content":"look https://example.com/page?utm_source=newsletter&id=42 please"}"#;
    let (status, _) = send_via_proxy(
        proxy.addr(),
        upstream_port,
        "POST",
        "/api/v9/channels/42/messages",
        Some("application/json"),
        original.as_bytes(),
        &client_tls,
    )
    .await;
    assert_eq!(status, 200);
    {
        let requests = recorded.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let sent = &requests[0];
        assert_eq!(sent.method, "POST");
        assert_eq!(sent.target, "/api/v9/channels/42/messages");
        let json: Value = serde_json::from_slice(&sent.body).unwrap();
        assert_eq!(
            json["content"],
            "look https://example.com/page?id=42 please"
        );
        assert_eq!(
            sent.header("content-length"),
            Some(sent.body.len().to_string().as_str())
        );
    }

    // 3. Unrelated API request passes through untouched.
    let (status, body) = send_via_proxy(
        proxy.addr(),
        upstream_port,
        "GET",
        "/api/v9/gateway",
        None,
        b"",
        &client_tls,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, b"{\"ok\":true}");
    {
        let requests = recorded.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].method, "GET");
        assert_eq!(requests[1].target, "/api/v9/gateway");
    }

    proxy.shutdown().await;
}

async fn fill<S: AsyncRead + Unpin>(stream: &mut S, pending: &mut Vec<u8>, needed: usize) -> bool {
    while pending.len() < needed {
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return false,
            Ok(n) => pending.extend_from_slice(&chunk[..n]),
        }
    }
    true
}

/// Read one WebSocket frame from server to client (unmasked), returning text
/// or binary payloads and skipping control frames.
async fn read_ws_frame<S: AsyncRead + Unpin>(
    stream: &mut S,
    pending: &mut Vec<u8>,
) -> Option<Vec<u8>> {
    loop {
        if !fill(stream, pending, 2).await {
            return None;
        }
        let opcode = pending[0] & 0x0f;
        let masked = pending[1] & 0x80 != 0;
        let len7 = pending[1] & 0x7f;
        let len_extra = match len7 {
            126 => 2,
            127 => 8,
            _ => 0,
        };
        let header_len = 2 + len_extra + if masked { 4 } else { 0 };
        if !fill(stream, pending, header_len).await {
            return None;
        }
        let payload_len = match len7 {
            126 => u16::from_be_bytes([pending[2], pending[3]]) as usize,
            127 => u64::from_be_bytes(pending[2..10].try_into().unwrap()) as usize,
            n => n as usize,
        };
        let total = header_len + payload_len;
        if !fill(stream, pending, total).await {
            return None;
        }
        let payload = pending[header_len..total].to_vec();
        pending.drain(..total);
        match opcode {
            0x1 | 0x2 => return Some(payload),
            0x8 => return None,
            // Ping, pong and continuation frames are not expected here.
            _ => continue,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_frames_are_rewritten_and_logged() {
    let ca = CaMaterial::generate(false).unwrap();
    let (cert, key) = make_leaf(&ca);
    let frames = vec![
        r#"{"op":10,"d":{"heartbeat_interval":41250}}"#.to_string(),
        r#"{"op":0,"t":"MESSAGE_CREATE","s":1,"d":{"id":"m1","channel_id":"42","guild_id":"g1","author":{"id":"u1"},"content":"hello","flags":1048576,"timestamp":"2026-01-01T00:00:00Z","attachments":[]}}"#.to_string(),
        r#"{"op":0,"t":"MESSAGE_DELETE","s":2,"d":{"id":"m1","channel_id":"42"}}"#.to_string(),
    ];
    let (upstream_addr, recorded) = spawn_ws_upstream(cert, key, frames).await;
    let upstream_port = upstream_addr.port();
    let client_tls = client_config(&ca);

    let data_dir = temp_data_dir("gateway");
    let mut settings = Settings::default();
    settings.set_enabled("iLoveSpam", true);
    settings.set_enabled("MessageLogger", true);
    let manager = Arc::new(PluginManager::new(
        settings,
        data_dir.clone(),
        vec![Box::new(ILoveSpam), Box::new(MessageLogger::new())],
    ));
    let proxy = proxy_with(&ca, manager).await;

    // Client asks for a zstd-compressed gateway stream.
    let mut tls = proxy_tunnel(proxy.addr(), "localhost", upstream_port, Arc::clone(&client_tls)).await;
    let request = format!(
        "GET /gateway?v=10&encoding=json&compress=zstd-stream HTTP/1.1\r\nHost: localhost:{upstream_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    tls.write_all(request.as_bytes()).await.unwrap();

    let mut pending = Vec::new();
    // Read the 101 response head.
    let head_end = loop {
        if let Some(pos) = find_subslice(&pending, b"\r\n\r\n") {
            break pos;
        }
        let mut chunk = [0u8; 4096];
        let n = tls.read(&mut chunk).await.unwrap();
        assert!(n > 0, "connection closed before WebSocket handshake");
        pending.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&pending[..head_end]).to_string();
    assert!(
        head.starts_with("HTTP/1.1 101"),
        "WebSocket upgrade failed: {head}"
    );
    pending.drain(..head_end + 4);

    let mut messages = Vec::new();
    while messages.len() < 3 {
        let payload = tokio::time::timeout(Duration::from_secs(5), read_ws_frame(&mut tls, &mut pending))
            .await
            .expect("timed out waiting for a gateway frame")
            .expect("gateway closed before all frames arrived");
        messages.push(String::from_utf8(payload).unwrap());
    }

    // Control payload passes through untouched.
    let hello: Value = serde_json::from_str(&messages[0]).unwrap();
    assert_eq!(hello["op"], 10);
    // Dispatch event: iLoveSpam removed the likely-spammer flag (1 << 20).
    let create: Value = serde_json::from_str(&messages[1]).unwrap();
    assert_eq!(create["t"], "MESSAGE_CREATE");
    assert_eq!(create["d"]["flags"], 0);
    assert_eq!(create["d"]["content"], "hello");
    // Delete event is replaced by a marked MESSAGE_UPDATE keeping the message
    // in the client (MessageLogger's keepDeletedInClient, on by default).
    let marked: Value = serde_json::from_str(&messages[2]).unwrap();
    assert_eq!(marked["t"], "MESSAGE_UPDATE");
    assert_eq!(marked["s"], 2);
    assert_eq!(marked["d"]["id"], "m1");
    assert_eq!(marked["d"]["content"], "[Supprimé] hello");
    assert_eq!(marked["d"]["author"]["id"], "u1");
    assert!(marked["d"]["edited_timestamp"]
        .as_str()
        .is_some_and(|ts| ts.ends_with('Z')));

    // Upstream saw the Gateway URL without `compress`.
    {
        let requests = recorded.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].target, "/gateway?v=10&encoding=json");
    }

    // MessageLogger recorded the deleted message (after iLoveSpam's rewrite).
    let log_path = data_dir.join("plugins/MessageLogger/messages.jsonl");
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 1, "log was: {log}");
    let entry: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(entry["type"], "delete");
    assert_eq!(entry["id"], "m1");
    assert_eq!(entry["message"]["content"], "hello");
    assert_eq!(entry["message"]["flags"], 0);

    drop(tls);
    proxy.shutdown().await;
    let _ = std::fs::remove_dir_all(&data_dir);
}

/// Optional live check against Discord's real API using the production
/// configuration (name-constrained CA, public roots, default intercept hosts).
/// Run with: cargo test -p kindcord-proxy --test e2e -- --ignored
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires internet access to discord.com"]
async fn real_discord_api_through_constrained_ca() {
    let ca = CaMaterial::generate(true).unwrap();
    let settings = Settings::default();
    let manager = Arc::new(PluginManager::new(
        settings,
        temp_data_dir("real"),
        vec![Box::new(ClearUrls::new())],
    ));
    let proxy = start_proxy(ProxyConfig::new(manager, ca.clone(), "127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let client_tls = client_config(&ca);

    let mut tls = proxy_tunnel(proxy.addr(), "discord.com", 443, client_tls).await;
    let request = "GET /api/v9/gateway HTTP/1.1\r\nHost: discord.com\r\nConnection: close\r\n\r\n";
    tls.write_all(request.as_bytes()).await.unwrap();

    let mut raw = Vec::new();
    tls.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, body) = text.split_once("\r\n\r\n").expect("valid HTTP response");
    assert!(head.starts_with("HTTP/1.1 200"), "response head: {head}");
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        // Decode a single-chunk response.
        let size_line = body.split("\r\n").next().unwrap_or("0");
        let size = usize::from_str_radix(size_line.trim(), 16).unwrap_or(0);
        let rest = body.split_once("\r\n").map(|(_, rest)| rest).unwrap_or("");
        rest[..size.min(rest.len())].to_string()
    } else {
        body.to_string()
    };
    let json: Value = serde_json::from_str(&body).unwrap_or_else(|err| panic!("bad body: {err}: {body}"));
    let url = json["url"].as_str().expect("gateway url in response");
    assert!(
        url.starts_with("wss://gateway.discord.gg"),
        "unexpected gateway url: {url}"
    );

    drop(tls);
    proxy.shutdown().await;
}
