//! Local proxy that runs KindCord plugins for Discord Electron and Discord Phoenix.
//!
//! # How it works
//!
//! Discord Phoenix (Rust/GPUI) has no JavaScript bundle to patch, so Vencord's
//! webpack patches cannot work there. The Rust client does honour
//! `--proxy-server` (and the `https_proxy` environment variable) and reads
//! extra root certificates from `SSL_CERT_FILE`. Discord's Electron client
//! accepts the same proxy switch plus `--ignore-certificate-errors-spki-list`
//! pinned to this proxy's CA.
//!
//! KindCord starts a local HTTPS proxy on `127.0.0.1`. Connections to
//! Discord's own domains (`discord.com`, `discord.gg` and their subdomains) are
//! decrypted with a local, name-constrained CA; every other host is tunnelled
//! byte for byte without decryption. Decrypted REST API requests and Gateway
//! frames are passed to the Rust plugins ([`kindcord_core::Plugin`]) and sent
//! upstream.
//!
//! - Outgoing REST requests can be modified or answered locally
//!   (`SilentTyping` answers `204` to typing requests).
//! - Gateway dispatch events can be modified or dropped (`MessageLogger`,
//!   `iLoveSpam`).
//! - Gateway compression is turned off for the connection (`compress` query
//!   parameter removed) so plugins see plain JSON frames.

pub mod ca;
mod handler;
#[cfg(unix)]
pub mod inject;
pub mod web;

pub use ca::{CaError, CaMaterial, CA_CERT_FILE, CA_COMMON_NAME, CA_KEY_FILE, CONSTRAINED_TO};

use handler::{GatewayHandler, VencordHandler};
use hudsucker::certificate_authority::RcgenAuthority;
use hudsucker::rustls::pki_types::CertificateDer;
use hudsucker::rustls::{ClientConfig, RootCertStore};
use hudsucker::tokio_tungstenite::Connector;
use hudsucker::Proxy;
use std::net::SocketAddr;
use std::sync::Arc;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use kindcord_core::PluginManager;

/// Hosts whose TLS connections are intercepted. Subdomains match too.
pub const DEFAULT_INTERCEPT_HOSTS: &[&str] = &["discord.com", "discord.gg"];

/// Errors returned when starting the proxy.
#[derive(Debug, Error)]
pub enum ProxyError {
    #[error(transparent)]
    Ca(#[from] CaError),
    #[error("could not bind the proxy listener on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("could not build the proxy: {0}")]
    Build(#[from] hudsucker::Error),
    #[error("invalid upstream TLS configuration: {0}")]
    Tls(#[from] hudsucker::rustls::Error),
}

/// Configuration of the local proxy.
pub struct ProxyConfig {
    /// Address to listen on. Use port `0` to pick a free port.
    pub listen: SocketAddr,
    /// Plugin runtime receiving REST requests and Gateway events.
    pub manager: Arc<PluginManager>,
    /// Domain suffixes whose connections are decrypted and passed to plugins.
    pub intercept_hosts: Vec<String>,
    /// Local CA used to sign per-host certificates.
    pub ca: CaMaterial,
    /// Extra trusted root certificates (DER) for TLS connections to upstream
    /// servers, added to the public roots. Empty in normal use; tests use it
    /// for a local fake upstream.
    pub extra_upstream_roots: Vec<Vec<u8>>,
}

impl ProxyConfig {
    /// Configuration with the default Discord hosts (`discord.com`, `discord.gg`).
    pub fn new(manager: Arc<PluginManager>, ca: CaMaterial, listen: SocketAddr) -> Self {
        Self {
            listen,
            manager,
            intercept_hosts: DEFAULT_INTERCEPT_HOSTS
                .iter()
                .map(|host| (*host).to_string())
                .collect(),
            ca,
            extra_upstream_roots: Vec::new(),
        }
    }
}

/// A running proxy. Shut it down with [`RunningProxy::shutdown`], or let it
/// stop when dropped.
pub struct RunningProxy {
    addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl RunningProxy {
    /// Local address the proxy listens on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// URL to pass to `--proxy-server` / `https_proxy`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Stop accepting connections and wait for the proxy task to finish.
    pub async fn shutdown(mut self) {
        if let Some(signal) = self.shutdown.take() {
            let _ = signal.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for RunningProxy {
    fn drop(&mut self) {
        if let Some(signal) = self.shutdown.take() {
            let _ = signal.send(());
        }
    }
}

/// Start the local proxy and return once it is listening.
pub async fn start_proxy(config: ProxyConfig) -> Result<RunningProxy, ProxyError> {
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|source| ProxyError::Bind {
            addr: config.listen,
            source,
        })?;
    let addr = listener.local_addr().map_err(|source| ProxyError::Bind {
        addr: config.listen,
        source,
    })?;

    #[allow(deprecated)]
    let provider = hudsucker::rustls::crypto::ring::default_provider();
    let authority = RcgenAuthority::new(config.ca.issuer()?, 1_024, provider.clone());
    let intercept_hosts = Arc::new(config.intercept_hosts);

    // Upstream TLS: public roots plus any extra roots from the configuration.
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for der in &config.extra_upstream_roots {
        roots.add(CertificateDer::from(der.clone()))?;
    }
    let tls_config = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    // hyper-rustls sets ALPN itself from `enable_http1()`.
    let http_connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(tls_config.clone())
        .https_or_http()
        .enable_http1()
        .build();
    let mut websocket_tls = tls_config;
    websocket_tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    let websocket_connector = Connector::Rustls(Arc::new(websocket_tls));

    let handler = VencordHandler {
        manager: Arc::clone(&config.manager),
        intercept_hosts,
    };
    let websocket_handler = GatewayHandler {
        manager: config.manager,
    };

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let proxy = Proxy::builder()
        .with_listener(listener)
        .with_ca(authority)
        .with_http_connector(http_connector)
        .with_websocket_connector(websocket_connector)
        .with_http_handler(handler)
        .with_websocket_handler(websocket_handler)
        .with_graceful_shutdown(async move {
            let _ = shutdown_rx.await;
        })
        .build()?;

    let task = tokio::spawn(async move {
        if let Err(err) = proxy.start().await {
            eprintln!("[kindcord] proxy stopped with an error: {err}");
        }
    });

    Ok(RunningProxy {
        addr,
        shutdown: Some(shutdown_tx),
        task: Some(task),
    })
}
