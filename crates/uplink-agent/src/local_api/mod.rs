//! Optional local read-only REST API.
//!
//! Disabled unless explicitly enabled. When enabled it binds `127.0.0.1`
//! only, requires a bearer token on every request, rate-limits, and serves
//! `GET` for Read-tier data alone. The threat model is written up in
//! `docs/security/local-api-threat-model.md`.
//!
//! **This surface is monitoring-only and must stay that way.** It never gains
//! a start/stop/block/kill endpoint: actuation belongs to a future Act-tier
//! IPC surface with its own authorisation, not to a token-authenticated HTTP
//! port. [`LocalApi::route`] refuses every method other
//! than `GET`/`HEAD`, so adding a mutating route would mean deliberately
//! defeating that check and its test.
//!
//! No HTTP framework is used on purpose: this listener lives inside the
//! privileged agent, so a hand-written `GET`-only parser is a far smaller
//! attack surface than a general-purpose server, and it adds no dependency.

pub mod control;
pub mod token;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

use crate::server::AcceptBackoff;

/// Default port. Registered nowhere - it is loopback-only. Shared with the
/// wire type so the agent and the UI cannot disagree about the default.
pub const DEFAULT_PORT: u16 = uplink_proto::agent::DEFAULT_LOCAL_API_PORT;
/// How long accept must wait without failing before the listener counts as
/// recovered; a broken one fails at once.
const ACCEPT_SETTLE: Duration = Duration::from_secs(1);
/// Request bytes accepted before the connection is dropped.
const MAX_REQUEST_BYTES: usize = 8 * 1024;
/// Connections served at once; further peers wait in the accept backlog.
const MAX_CONNECTIONS: usize = 16;
/// How long a peer may stall between reads before the connection is dropped.
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// How long one request may take from the first byte read to the last written,
/// so a peer that trickles its request or never reads the reply gives its
/// place back.
const REQUEST_LIMIT: Duration = Duration::from_secs(10);
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(1);
/// Requests allowed per [`RATE_LIMIT_WINDOW`].
const RATE_LIMIT_BURST: usize = 20;
/// Minimum accepted token length, matching a 256-bit value in hex.
pub const MIN_TOKEN_LEN: usize = 32;

/// Read-tier data the API may serve, keyed by resource name.
///
/// Implemented by the agent over its existing Read-tier pillar queries. The
/// trait is intentionally read-only: there is no method that could mutate
/// anything, so no implementation can expose actuation through this surface.
#[async_trait]
pub trait ReadSource: Send + Sync {
    /// JSON for `resource`, or `None` when there is no such resource.
    async fn get(&self, resource: &str) -> Option<String>;

    /// Resource names this source serves, for the index route.
    fn resources(&self) -> Vec<&'static str>;
}

/// Lets a shared, type-erased source be served directly. Adds no capability:
/// it forwards the same two read-only methods.
#[async_trait]
impl<T: ReadSource + ?Sized> ReadSource for Arc<T> {
    async fn get(&self, resource: &str) -> Option<String> {
        (**self).get(resource).await
    }

    fn resources(&self) -> Vec<&'static str> {
        (**self).resources()
    }
}

/// Source of incoming connections; [`TcpListener`] outside tests.
#[async_trait]
pub trait Acceptor: Send {
    async fn accept(&mut self) -> std::io::Result<(TcpStream, SocketAddr)>;
}

#[async_trait]
impl Acceptor for TcpListener {
    async fn accept(&mut self) -> std::io::Result<(TcpStream, SocketAddr)> {
        TcpListener::accept(self).await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalApiConfig {
    /// Off by default, and must stay off in every packaged default profile.
    pub enabled: bool,
    pub port: u16,
}

impl Default for LocalApiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_PORT,
        }
    }
}

/// The wire type carries exactly the same two knobs - and, like this one, no
/// bind address (threat model T1: the address is hardcoded to `127.0.0.1`).
impl From<uplink_proto::agent::LocalApiConfig> for LocalApiConfig {
    fn from(config: uplink_proto::agent::LocalApiConfig) -> Self {
        Self {
            enabled: config.enabled,
            port: config.port,
        }
    }
}

impl From<LocalApiConfig> for uplink_proto::agent::LocalApiConfig {
    fn from(config: LocalApiConfig) -> Self {
        Self {
            enabled: config.enabled,
            port: config.port,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LocalApiError {
    #[error("the local API is disabled")]
    Disabled,
    #[error("the local API token must be at least {MIN_TOKEN_LEN} characters")]
    WeakToken,
}

/// One parsed request. Only what routing needs is kept.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApiRequest {
    pub method: String,
    pub path: String,
    pub authorization: Option<String>,
    /// Present only when a browser sent the request.
    pub origin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiResponse {
    pub status: u16,
    pub body: String,
}

impl ApiResponse {
    fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
        }
    }

    fn error(status: u16, message: &str) -> Self {
        Self::new(status, format!("{{\"error\":\"{message}\"}}"))
    }

    fn reason(&self) -> &'static str {
        match self.status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            429 => "Too Many Requests",
            _ => "Internal Server Error",
        }
    }

    /// Serialised response. Deliberately emits no `Access-Control-Allow-*`
    /// header, so no browser origin can ever read a reply.
    pub fn to_http(&self) -> String {
        format!(
            "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{}",
            self.status,
            self.reason(),
            self.body.len(),
            self.body
        )
    }
}

/// Fixed-window request limiter.
#[derive(Debug)]
struct Limiter {
    window_started: Instant,
    count: usize,
}

impl Limiter {
    fn new() -> Self {
        Self {
            window_started: Instant::now(),
            count: 0,
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        if now.duration_since(self.window_started) >= RATE_LIMIT_WINDOW {
            self.window_started = now;
            self.count = 0;
        }
        self.count += 1;
        self.count <= RATE_LIMIT_BURST
    }
}

/// The loopback-only, token-authenticated, read-only HTTP surface.
pub struct LocalApi<S: ReadSource> {
    config: LocalApiConfig,
    token: String,
    source: S,
    limiter: Mutex<Limiter>,
    request_limit: Duration,
    /// Why connections are not being accepted right now.
    accept_fault: Mutex<Option<String>>,
}

/// Redacted on purpose: the bearer token must never reach a log or a panic
/// message, mirroring `uplink_proto::alerts::Secret`'s redacted `Debug`.
impl<S: ReadSource> std::fmt::Debug for LocalApi<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalApi")
            .field("config", &self.config)
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl<S: ReadSource> LocalApi<S> {
    /// Refuses a disabled configuration and a token too short to resist
    /// guessing, so a weak deployment cannot start at all.
    pub fn new(
        config: LocalApiConfig,
        token: impl Into<String>,
        source: S,
    ) -> Result<Self, LocalApiError> {
        if !config.enabled {
            return Err(LocalApiError::Disabled);
        }
        let token = token.into();
        if token.len() < MIN_TOKEN_LEN {
            return Err(LocalApiError::WeakToken);
        }
        Ok(Self {
            config,
            token,
            source,
            limiter: Mutex::new(Limiter::new()),
            request_limit: REQUEST_LIMIT,
            accept_fault: Mutex::new(None),
        })
    }

    /// Set while the listener cannot accept connections.
    pub fn accept_fault(&self) -> Option<String> {
        self.accept_fault
            .lock()
            .map(|fault| fault.clone())
            .unwrap_or_default()
    }

    fn set_accept_fault(&self, fault: Option<String>) {
        if let Ok(mut current) = self.accept_fault.lock() {
            *current = fault;
        }
    }

    /// Binds `127.0.0.1` only. The address is hardcoded rather than
    /// configurable: a configurable bind address is how these surfaces end up
    /// on `0.0.0.0`.
    pub async fn bind(&self) -> std::io::Result<TcpListener> {
        let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.config.port);
        TcpListener::bind(address).await
    }

    /// Routes one request. Pure apart from the rate limiter, so every rule
    /// below is testable without a socket.
    pub async fn route(&self, request: &ApiRequest) -> ApiResponse {
        // A browser is never a legitimate client: reject any request that
        // carries an Origin, which also blocks DNS-rebinding attempts that
        // reach the port from a page.
        if request.origin.is_some() {
            return ApiResponse::error(403, "cross-origin requests are not accepted");
        }
        if !matches!(request.method.as_str(), "GET" | "HEAD") {
            return ApiResponse::error(405, "the local API is read-only");
        }
        if !self.token_matches(request.authorization.as_deref()) {
            return ApiResponse::error(401, "a valid bearer token is required");
        }
        if !self
            .limiter
            .lock()
            .map(|mut limiter| limiter.allow(Instant::now()))
            .unwrap_or(false)
        {
            return ApiResponse::error(429, "rate limit exceeded");
        }

        let Some(resource) = request.path.strip_prefix("/v1/") else {
            return ApiResponse::error(404, "unknown path");
        };
        if resource == "health" {
            return ApiResponse::new(200, "{\"status\":\"ok\"}");
        }
        match self.source.get(resource).await {
            Some(json) => ApiResponse::new(200, json),
            None => ApiResponse::error(404, "unknown resource"),
        }
    }

    /// Constant-time comparison, so a caller cannot time-slice the token.
    fn token_matches(&self, authorization: Option<&str>) -> bool {
        let Some(value) = authorization.and_then(|value| value.strip_prefix("Bearer ")) else {
            return false;
        };
        let (expected, provided) = (self.token.as_bytes(), value.trim().as_bytes());
        if expected.len() != provided.len() {
            return false;
        }
        let mut difference = 0u8;
        for (a, b) in expected.iter().zip(provided) {
            difference |= a ^ b;
        }
        difference == 0
    }

    /// Accepts connections until `listener` is dropped. Each connection is served on its
    /// own task so an idle peer cannot block the others; the semaphore bounds the fan-out.
    pub async fn serve<A: Acceptor>(self: Arc<Self>, mut listener: A)
    where
        S: 'static,
    {
        let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let mut backoff = AcceptBackoff::default();
        loop {
            let accepted = if backoff.failures() == 0 {
                listener.accept().await
            } else {
                match tokio::time::timeout(ACCEPT_SETTLE, listener.accept()).await {
                    Ok(accepted) => accepted,
                    Err(_) => {
                        backoff.reset();
                        self.set_accept_fault(None);
                        continue;
                    }
                }
            };
            let (stream, peer) = match accepted {
                Ok(connection) => {
                    backoff.reset();
                    self.set_accept_fault(None);
                    connection
                }
                Err(err) => {
                    let delay = backoff.next_delay();
                    tracing::warn!(%err, consecutive_errors = backoff.failures(), "local api accept failed");
                    self.set_accept_fault(Some(format!("accepting connections failed: {err}")));
                    tokio::time::sleep(delay).await;
                    continue;
                }
            };
            // Defence in depth: the socket is already loopback-bound.
            if !peer.ip().is_loopback() {
                continue;
            }
            let Ok(permit) = Arc::clone(&permits).acquire_owned().await else {
                return;
            };
            let api = Arc::clone(&self);
            tokio::spawn(async move {
                api.serve_within_limit(stream).await;
                drop(permit);
            });
        }
    }

    async fn serve_within_limit(&self, stream: impl AsyncRead + AsyncWrite + Unpin) {
        let served = tokio::time::timeout(self.request_limit, self.serve_one(stream));
        if served.await.is_err() {
            tracing::debug!("local api request dropped at the time limit");
        }
    }

    async fn serve_one(&self, mut stream: impl AsyncRead + AsyncWrite + Unpin) {
        let mut buffer = vec![0u8; MAX_REQUEST_BYTES];
        let mut filled = 0;
        let response = loop {
            let read =
                tokio::time::timeout(REQUEST_READ_TIMEOUT, stream.read(&mut buffer[filled..]));
            match read
                .await
                .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
            {
                Ok(0) => break ApiResponse::error(400, "empty request"),
                Ok(read) => {
                    filled += read;
                    let text = String::from_utf8_lossy(&buffer[..filled]).into_owned();
                    if text.contains("\r\n\r\n") {
                        break match parse_request(&text) {
                            Some(request) => self.route(&request).await,
                            None => ApiResponse::error(400, "malformed request"),
                        };
                    }
                    if filled == buffer.len() {
                        break ApiResponse::error(400, "request too large");
                    }
                }
                Err(_) => return,
            }
        };
        let _ = stream.write_all(response.to_http().as_bytes()).await;
        let _ = stream.shutdown().await;
    }
}

/// Parses the request line and the two headers that matter.
pub fn parse_request(text: &str) -> Option<ApiRequest> {
    let mut lines = text.split("\r\n");
    let mut start = lines.next()?.split_whitespace();
    let method = start.next()?.to_string();
    let path = start.next()?.to_string();
    let mut request = ApiRequest {
        method,
        path,
        ..ApiRequest::default()
    };
    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().to_string();
        match name.trim().to_ascii_lowercase().as_str() {
            "authorization" => request.authorization = Some(value),
            "origin" => request.origin = Some(value),
            _ => {}
        }
    }
    Some(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    struct StubSource;

    #[async_trait]
    impl ReadSource for StubSource {
        async fn get(&self, resource: &str) -> Option<String> {
            (resource == "reachability").then(|| "{\"targets\":[]}".to_string())
        }

        fn resources(&self) -> Vec<&'static str> {
            vec!["reachability"]
        }
    }

    fn api() -> LocalApi<StubSource> {
        LocalApi::new(
            LocalApiConfig {
                enabled: true,
                port: 0,
            },
            TOKEN,
            StubSource,
        )
        .expect("valid configuration")
    }

    fn request(path: &str) -> ApiRequest {
        ApiRequest {
            method: "GET".into(),
            path: path.into(),
            authorization: Some(format!("Bearer {TOKEN}")),
            origin: None,
        }
    }

    #[test]
    fn a_disabled_or_weakly_tokened_api_refuses_to_start() {
        assert_eq!(
            LocalApi::new(LocalApiConfig::default(), TOKEN, StubSource).unwrap_err(),
            LocalApiError::Disabled,
            "the default configuration must be disabled"
        );
        let enabled = LocalApiConfig {
            enabled: true,
            port: 0,
        };
        assert_eq!(
            LocalApi::new(enabled, "short", StubSource).unwrap_err(),
            LocalApiError::WeakToken
        );
    }

    #[tokio::test]
    async fn every_request_needs_a_valid_bearer_token() {
        let api = api();
        assert_eq!(api.route(&request("/v1/health")).await.status, 200);

        for authorization in [
            None,
            Some("".to_string()),
            Some(format!("Bearer {}", "f".repeat(TOKEN.len()))),
            Some(format!("Bearer {TOKEN}x")),
            Some(format!("Basic {TOKEN}")),
            Some(TOKEN.to_string()),
        ] {
            let denied = ApiRequest {
                authorization,
                ..request("/v1/health")
            };
            let response = api.route(&denied).await;
            assert_eq!(response.status, 401, "expected 401 for {denied:?}");
            assert!(!response.body.contains(TOKEN), "the token is never echoed");
        }
    }

    #[tokio::test]
    async fn the_api_is_read_only_and_refuses_every_mutating_method() {
        let api = api();
        for method in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS", "CONNECT"] {
            let response = api
                .route(&ApiRequest {
                    method: method.into(),
                    ..request("/v1/reachability")
                })
                .await;
            assert_eq!(response.status, 405, "{method} must be refused");
        }
        assert_eq!(api.route(&request("/v1/reachability")).await.status, 200);
    }

    #[tokio::test]
    async fn browser_origins_are_rejected_and_no_cors_header_is_ever_sent() {
        let api = api();
        let response = api
            .route(&ApiRequest {
                origin: Some("http://evil.example".into()),
                ..request("/v1/health")
            })
            .await;
        assert_eq!(response.status, 403);
        // Even an authorised, allowed response carries no CORS grant.
        let allowed = api.route(&request("/v1/health")).await.to_http();
        assert!(!allowed
            .to_ascii_lowercase()
            .contains("access-control-allow"));
    }

    #[tokio::test]
    async fn unknown_resources_are_not_found_and_known_ones_return_json() {
        let api = api();
        assert_eq!(
            api.route(&request("/v1/reachability")).await.body,
            "{\"targets\":[]}"
        );
        assert_eq!(api.route(&request("/v1/installs")).await.status, 404);
        assert_eq!(api.route(&request("/metrics")).await.status, 404);
    }

    #[tokio::test]
    async fn requests_beyond_the_burst_are_rate_limited() {
        let api = api();
        for _ in 0..RATE_LIMIT_BURST {
            assert_eq!(api.route(&request("/v1/health")).await.status, 200);
        }
        assert_eq!(api.route(&request("/v1/health")).await.status, 429);
    }

    /// Fails the first accept, then reports each later call.
    struct FailsOnce {
        listener: TcpListener,
        calls: u32,
        retrying: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl Acceptor for FailsOnce {
        async fn accept(&mut self) -> std::io::Result<(TcpStream, SocketAddr)> {
            self.calls += 1;
            if self.calls == 1 {
                return Err(std::io::Error::other("injected"));
            }
            self.retrying.notify_one();
            TcpListener::accept(&self.listener).await
        }
    }

    #[tokio::test]
    async fn accepting_resumes_after_an_error_and_the_fault_is_reported_until_then() {
        let api = Arc::new(api());
        let listener = api.bind().await.expect("binds");
        let address = listener.local_addr().expect("addr");
        let retrying = Arc::new(tokio::sync::Notify::new());
        tokio::spawn(Arc::clone(&api).serve(FailsOnce {
            listener,
            calls: 0,
            retrying: Arc::clone(&retrying),
        }));
        retrying.notified().await;
        assert!(api.accept_fault().is_some_and(|f| f.contains("injected")));

        let mut client = TcpStream::connect(address).await.expect("connect");
        let request = format!("GET /v1/health HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n");
        client.write_all(request.as_bytes()).await.expect("write");
        let mut body = String::new();
        tokio::time::timeout(Duration::from_secs(5), client.read_to_string(&mut body))
            .await
            .expect("answered")
            .expect("read");
        assert!(body.starts_with("HTTP/1.1 200 "), "{body}");
        assert_eq!(api.accept_fault(), None);
    }

    #[tokio::test]
    async fn the_listener_binds_loopback_only() {
        let api = api();
        let listener = api.bind().await.expect("binds");
        let address = listener.local_addr().expect("addr");
        assert!(address.ip().is_loopback(), "bound {address}");
        assert_ne!(
            address.ip(),
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            "must never bind every interface"
        );
    }

    #[tokio::test]
    async fn an_idle_connection_does_not_block_a_second_client() {
        use tokio::io::AsyncReadExt as _;
        let api = Arc::new(api());
        let listener = api.bind().await.expect("binds");
        let address = listener.local_addr().expect("addr");
        tokio::spawn(api.serve(listener));

        let _idle = TcpStream::connect(address).await.expect("idle connect");
        let mut client = TcpStream::connect(address).await.expect("connect");
        let request = format!("GET /v1/health HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n");
        client.write_all(request.as_bytes()).await.expect("write");
        let mut body = String::new();
        let read = tokio::time::timeout(Duration::from_secs(2), client.read_to_string(&mut body));
        read.await
            .expect("answered while another peer idles")
            .expect("read");
        assert!(body.starts_with("HTTP/1.1 200"), "{body}");
    }

    fn impatient_api() -> LocalApi<StubSource> {
        let mut api = api();
        api.request_limit = Duration::from_millis(500);
        api
    }

    #[tokio::test]
    async fn a_request_sent_a_byte_at_a_time_is_dropped_at_the_limit() {
        let (mut client, server) = tokio::io::duplex(1024);
        let trickle = async {
            while client.write_all(b"G").await.is_ok() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let api = impatient_api();
        let both = async { tokio::join!(api.serve_within_limit(server), trickle) };
        tokio::time::timeout(Duration::from_secs(4), both)
            .await
            .expect("the connection was closed");
    }

    /// The stream holds less than the reply, as a full socket buffer does.
    #[tokio::test]
    async fn a_reply_nobody_reads_is_dropped_at_the_limit() {
        let (mut client, server) = tokio::io::duplex(128);
        let api = impatient_api();
        let request =
            format!("GET /v1/reachability HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n");
        client.write_all(request.as_bytes()).await.expect("write");
        tokio::time::timeout(Duration::from_secs(4), api.serve_within_limit(server))
            .await
            .expect("the connection was closed");
        let mut reply = String::new();
        client.read_to_string(&mut reply).await.expect("read");
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert_eq!(reply.len(), 128, "only what fitted was sent");
    }

    #[test]
    fn request_parsing_reads_the_method_path_and_headers() {
        let parsed = parse_request(
            "GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer abc\r\nOrigin: http://x\r\n\r\n",
        )
        .expect("parses");
        assert_eq!(parsed.method, "GET");
        assert_eq!(parsed.path, "/v1/health");
        assert_eq!(parsed.authorization.as_deref(), Some("Bearer abc"));
        assert_eq!(parsed.origin.as_deref(), Some("http://x"));
        assert!(parse_request("").is_none());
    }
}
