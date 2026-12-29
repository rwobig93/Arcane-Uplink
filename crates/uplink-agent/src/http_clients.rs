//! [`HttpClients`]: builds every outbound HTTPS client on first use.
//!
//! `reqwest`'s rustls backend reads the operating system's certificate store
//! while a client is built, and fails when there is none (minimal Linux
//! images without `ca-certificates`). Building at startup would make that
//! fatal for the whole agent, so nothing TLS-related is built until a feature
//! needs it: the updater and the HTTP alert channels then report the problem
//! while every other pillar keeps running.
//!
//! It also holds the agent's [`ProxyRouter`]. A client serves one request: it
//! is configured for the route decided for that request, so a changed proxy
//! setting applies to the next one.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use reqwest::header::LOCATION;
use reqwest::{Response, StatusCode, Url};
use tokio::io::AsyncWriteExt;
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::net_guard::{
    GuardError, GuardPolicy, HostResolver, NetGuard, ProxyError, ProxyRouter, RouteError, SafeUrl,
    SystemResolver,
};

/// The agent has no usable system certificate store, so no HTTPS client can
/// be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the system certificate store is unavailable")]
pub struct TlsUnavailable;

/// What the user is told to do about [`TlsUnavailable`].
pub const TLS_FIX: &str = "Install the ca-certificates package and restart the service.";

type BuildFn = dyn Fn(reqwest::ClientBuilder) -> Result<reqwest::Client, String> + Send + Sync;

/// Shared and cheap to clone.
#[derive(Clone)]
pub struct HttpClients {
    inner: Arc<Inner>,
    proxy: ProxyRouter,
    resolver: Arc<dyn HostResolver>,
}

struct Inner {
    build: Box<BuildFn>,
    /// The last build failure, `None` after a success. Doubles as the
    /// "already logged" marker so a failing feature logs once, not per use.
    failure: Mutex<Option<String>>,
    /// A client could be built before, so the certificate store is there.
    proven: AtomicBool,
}

impl HttpClients {
    /// Builds clients with the platform's certificate store.
    pub fn system() -> Self {
        Self::with_builder(|builder| builder.build().map_err(|err| err.to_string()))
    }

    /// Builds clients through `build`; tests inject a failing one.
    pub fn with_builder(
        build: impl Fn(reqwest::ClientBuilder) -> Result<reqwest::Client, String>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                build: Box::new(build),
                failure: Mutex::new(None),
                proven: AtomicBool::new(false),
            }),
            proxy: ProxyRouter::default(),
            resolver: Arc::new(SystemResolver),
        }
    }

    /// Shares `proxy` instead of a setting of its own.
    pub fn with_proxy(mut self, proxy: ProxyRouter) -> Self {
        self.proxy = proxy;
        self
    }

    /// Swaps the resolver of [`Self::redirecting`] clients; tests use it to
    /// stay off the network.
    pub fn with_resolver(mut self, resolver: Arc<dyn HostResolver>) -> Self {
        self.resolver = resolver;
        self
    }

    pub fn proxy(&self) -> &ProxyRouter {
        &self.proxy
    }

    /// Builds one client from `builder`. A failure is logged the first time
    /// it happens (and again only after a later success).
    pub fn build(
        &self,
        builder: reqwest::ClientBuilder,
    ) -> Result<reqwest::Client, TlsUnavailable> {
        match (self.inner.build)(builder) {
            Ok(client) => {
                *self.inner.failure.lock() = None;
                self.inner.proven.store(true, Ordering::Relaxed);
                Ok(client)
            }
            Err(reason) => {
                let mut failure = self.inner.failure.lock();
                if failure.is_none() {
                    tracing::warn!(
                        %reason,
                        "no HTTPS client could be built; update checks are unavailable"
                    );
                }
                *failure = Some(reason);
                Err(TlsUnavailable)
            }
        }
    }

    /// Fails while no client can be built, before anything is looked up.
    fn require_certificates(&self) -> Result<(), TlsUnavailable> {
        if self.inner.proven.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.build(reqwest::Client::builder().no_proxy()).map(drop)
    }

    /// GETs from a host fixed at build time, following up to
    /// `policy.max_redirects()` redirects. `configure` applies to every hop.
    pub fn redirecting(
        &self,
        policy: GuardPolicy,
        configure: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder + Send + Sync + 'static,
    ) -> RedirectingClient {
        let guard = NetGuard::new(policy).with_resolver(Arc::clone(&self.resolver));
        RedirectingClient {
            clients: self.clone(),
            fixed_host: guard.clone().with_policy(policy.with_split_dns()),
            guard,
            configure: Box::new(configure),
            total: None,
        }
    }

    /// Why the last build failed, if it did.
    pub fn failure(&self) -> Option<String> {
        self.inner.failure.lock().clone()
    }

    /// Health for the agent `Status` collector list.
    pub fn health_collector(&self, privilege_mode: PrivilegeMode) -> Arc<dyn Collector> {
        Arc::new(HttpHealth {
            clients: self.clone(),
            privilege_mode,
        })
    }
}

impl Default for HttpClients {
    fn default() -> Self {
        Self::system()
    }
}

impl std::fmt::Debug for HttpClients {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpClients")
            .field("failure", &self.failure())
            .finish()
    }
}

/// Why a [`RedirectingClient`] got no answer. No message carries the URL.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error(transparent)]
    Tls(#[from] TlsUnavailable),
    #[error(transparent)]
    Destination(#[from] GuardError),
    #[error(transparent)]
    Proxy(#[from] ProxyError),
    #[error("more than {0} redirects")]
    TooManyRedirects(u8),
    #[error("timed out")]
    TimedOut,
    #[error("{0}")]
    Transport(reqwest::Error),
}

impl From<RouteError> for FetchError {
    fn from(err: RouteError) -> Self {
        match err {
            RouteError::Destination(err) => Self::Destination(err),
            RouteError::Proxy(err) => Self::Proxy(err),
        }
    }
}

impl From<reqwest::Error> for FetchError {
    fn from(err: reqwest::Error) -> Self {
        Self::Transport(err.without_url())
    }
}

/// Follows redirects itself, because every hop needs its own address check and
/// proxy decision. The first host is one the agent was built with and may be
/// served from the local network; a host only a redirect names must be public.
pub struct RedirectingClient {
    clients: HttpClients,
    guard: NetGuard,
    fixed_host: NetGuard,
    configure: Box<dyn Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder + Send + Sync>,
    total: Option<Duration>,
}

impl RedirectingClient {
    /// Limits the time all hops and the last body take together. Name lookups
    /// have a limit of their own.
    pub fn with_total_timeout(mut self, total: Duration) -> Self {
        self.total = Some(total);
        self
    }

    /// Whether [`Self::get`] would send its first request through a proxy.
    pub async fn uses_proxy(&self, url: &str) -> Result<bool, FetchError> {
        let deciding = self.clients.proxy.route_url(&self.fixed_host, url);
        Ok(deciding.await?.is_proxied())
    }

    /// The first response that is not a redirect, whatever its status.
    pub async fn get(&self, url: &str) -> Result<Response, FetchError> {
        self.clients.require_certificates()?;
        let first = self.fixed_host.validate_url(url)?;
        let fixed = first.host().to_string();
        let mut current = first;
        let mut spent = Duration::ZERO;
        let hops = self.guard.policy().max_redirects();
        for _ in 0..=hops {
            let guard = match current.host() == fixed {
                true => &self.fixed_host,
                false => &self.guard,
            };
            let deciding = self.clients.proxy.route(guard, &current);
            let route = tokio::time::timeout(guard.policy().timeout(), deciding)
                .await
                .map_err(|_| GuardError::ResolutionFailed)??;
            let mut builder = route.configure((self.configure)(reqwest::Client::builder()))?;
            if let Some(total) = self.total {
                let left = total.checked_sub(spent).ok_or(FetchError::TimedOut)?;
                builder = builder.timeout(left);
            }
            let client = self.clients.build(builder)?;
            let started = Instant::now();
            let response = client
                .get(current.as_request_url().clone())
                .send()
                .await
                .map_err(|err| match route.proxy_failure(&err) {
                    Some(failure) => FetchError::Proxy(failure),
                    None => err.into(),
                })?;
            spent += started.elapsed();
            if let Some(refusal) = route.proxy_refusal(&response) {
                return Err(refusal.into());
            }
            match Self::redirect(&current, &response)? {
                None => return Ok(response),
                Some(next) => current = self.fixed_or_public(&fixed, &next)?,
            }
        }
        Err(FetchError::TooManyRedirects(hops))
    }

    fn fixed_or_public(&self, fixed: &str, next: &Url) -> Result<SafeUrl, GuardError> {
        let url = self.fixed_host.validate_url(next.as_str())?;
        match url.host() == fixed {
            true => Ok(url),
            false => self.guard.validate_url(next.as_str()),
        }
    }

    /// Where `response` points, if it is a redirect.
    fn redirect(current: &SafeUrl, response: &Response) -> Result<Option<Url>, FetchError> {
        let redirects = matches!(
            response.status(),
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        );
        let location = response
            .headers()
            .get(LOCATION)
            .filter(|_| redirects)
            .and_then(|value| value.to_str().ok());
        location
            .map(|location| current.as_request_url().join(location))
            .transpose()
            .map_err(|_| GuardError::Malformed.into())
    }
}

/// Why a response body could not be saved.
#[derive(Debug)]
pub enum SaveError {
    Transport(reqwest::Error),
    /// The body is larger than the caller allows.
    TooLarge,
    Io(std::io::Error),
}

/// Streams the body of `response` into a new file at `path`, stopping once
/// more than `max_bytes` arrive. The caller removes the file on failure.
pub async fn save_body(
    mut response: Response,
    path: &Path,
    max_bytes: u64,
) -> Result<(), SaveError> {
    if response.content_length().is_some_and(|len| len > max_bytes) {
        return Err(SaveError::TooLarge);
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await
        .map_err(SaveError::Io)?;
    let mut written: u64 = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| SaveError::Transport(err.without_url()))?
    {
        written += chunk.len() as u64;
        if written > max_bytes {
            return Err(SaveError::TooLarge);
        }
        file.write_all(&chunk).await.map_err(SaveError::Io)?;
    }
    file.flush().await.map_err(SaveError::Io)?;
    file.sync_all().await.map_err(SaveError::Io)
}

/// Reports HTTPS as unsupported while no client can be built. The only
/// thing that stops a build is a missing system certificate store, a
/// property of the host rather than a fault, and the fix stays in the reason.
struct HttpHealth {
    clients: HttpClients,
    privilege_mode: PrivilegeMode,
}

#[async_trait]
impl Collector for HttpHealth {
    fn name(&self) -> &str {
        "updates.https"
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        self.privilege_mode
    }

    async fn start(&self) -> Result<(), CollectorError> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        match self.clients.failure() {
            None => CollectorHealth::Healthy,
            Some(_) => CollectorHealth::unsupported(format!(
                "Update checks need the system certificate store. {TLS_FIX}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_proxy::{Names, RecordingProxy};
    use uplink_core::net_guard::{AddressClass, ProxySetting};
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn failing() -> HttpClients {
        HttpClients::with_builder(|_| Err("no CA certificates".to_string()))
    }

    #[tokio::test]
    async fn a_failed_build_reports_tls_unavailable_and_unsupported_health() {
        let clients = failing();
        let health = clients.health_collector(PrivilegeMode::Degraded);
        assert_eq!(health.health(), CollectorHealth::Healthy);

        let fetcher = clients.redirecting(GuardPolicy::strict(), |builder| builder);
        for _ in 0..2 {
            let err = fetcher.get("https://example.com/").await.unwrap_err();
            assert!(matches!(err, FetchError::Tls(TlsUnavailable)), "{err}");
        }

        let CollectorHealth::Unsupported { reason } = health.health() else {
            panic!("expected unsupported");
        };
        assert!(reason.contains("ca-certificates"), "{reason}");
    }

    const START: &str = "http://releases.example.com/latest.json";

    fn fetcher(
        setting: &ProxySetting,
        names: Arc<Names>,
        policy: GuardPolicy,
    ) -> (ProxyRouter, RedirectingClient) {
        let proxy = ProxyRouter::new(setting);
        let client = HttpClients::system()
            .with_proxy(proxy.clone())
            .with_resolver(names)
            .redirecting(policy.with_max_redirects(5), |builder| builder);
        (proxy, client)
    }

    fn plaintext() -> GuardPolicy {
        GuardPolicy::strict().with_plaintext_http()
    }

    /// A proxy that answers every request with a redirect to `location`.
    fn redirecting_to(location: &str) -> RecordingProxy {
        let header = format!("Location: {location}\r\n");
        RecordingProxy::start(move |_| RecordingProxy::response("302 Found", &header, b""))
    }

    #[tokio::test]
    async fn a_redirect_to_a_refused_address_is_not_followed() {
        let names = [("intranet.example.com", "10.0.0.5")];
        for (location, class) in [
            ("http://169.254.169.254/latest", AddressClass::LinkLocal),
            ("http://127.0.0.1/admin", AddressClass::Loopback),
            ("http://intranet.example.com/", AddressClass::Private),
        ] {
            let proxy = redirecting_to(location);
            let (_, client) = fetcher(&proxy.setting(&[]), Names::known(&names), plaintext());
            let err = client.get(START).await.unwrap_err();
            assert!(
                matches!(&err, FetchError::Destination(GuardError::BlockedAddress { class: found }) if *found == class),
                "{location}: {err}"
            );
            assert_eq!(proxy.requests(), [format!("GET {START}")]);
        }
    }

    #[tokio::test]
    async fn a_direct_redirect_to_a_refused_address_is_not_followed() {
        let server = MockServer::start().await;
        let elsewhere = MockServer::start().await;
        // The same computer under another name than the first host.
        let location = elsewhere.uri().replace("127.0.0.1", "127.0.0.2");
        Mock::given(any())
            .respond_with(ResponseTemplate::new(302).insert_header("Location", location))
            .mount(&server)
            .await;
        let (_, client) = fetcher(&ProxySetting::Off, Names::unknown(), plaintext());
        let err = client.get(&server.uri()).await.unwrap_err();
        assert!(matches!(err, FetchError::Destination(_)), "{err}");
    }

    #[tokio::test]
    async fn a_redirect_to_a_bypassed_host_leaves_the_proxy() {
        let direct = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_string("direct"))
            .mount(&direct)
            .await;
        let port = direct.address().port();
        let proxy = redirecting_to(&format!("http://files.example.net:{port}/latest.json"));
        let names = Names::known(&[("files.example.net", "127.0.0.1")]);
        let policy = plaintext().with_this_computer();
        let (_, client) = fetcher(&proxy.setting(&["example.net"]), names, policy);
        let response = client.get(START).await.unwrap();
        assert_eq!(response.text().await.unwrap(), "direct");
        assert_eq!(proxy.requests(), [format!("GET {START}")]);

        // Without an address the bypass still keeps the name from the proxy.
        let proxy = redirecting_to("http://files.example.net/latest.json");
        let setting = proxy.setting(&["example.net"]);
        let (_, client) = fetcher(&setting, Names::unknown(), plaintext());
        let err = client.get(START).await.unwrap_err();
        let unresolved = FetchError::Destination(GuardError::ResolutionFailed);
        assert_eq!(err.to_string(), unresolved.to_string());
        assert_eq!(proxy.requests(), [format!("GET {START}")]);
    }

    #[tokio::test]
    async fn a_redirect_from_https_to_plain_http_is_refused() {
        let server = MockServer::start().await;
        let (_, client) = fetcher(&ProxySetting::Off, Names::unknown(), GuardPolicy::strict());
        let err = client.get(&server.uri()).await.unwrap_err();
        assert!(matches!(err, FetchError::Destination(_)), "{err}");
    }

    #[tokio::test]
    async fn an_endless_redirect_ends() {
        let proxy = redirecting_to(START);
        let (_, client) = fetcher(&proxy.setting(&[]), Names::unknown(), plaintext());
        let err = client.get(START).await.unwrap_err();
        assert!(matches!(err, FetchError::TooManyRedirects(5)), "{err}");
        assert_eq!(proxy.requests().len(), 6);
    }

    #[tokio::test]
    async fn a_changed_setting_applies_to_an_existing_client() {
        let first = RecordingProxy::start(|_| RecordingProxy::response("200 OK", "", b"1"));
        let second = RecordingProxy::start(|_| RecordingProxy::response("200 OK", "", b"2"));
        let (setting, client) = fetcher(&first.setting(&[]), Names::unknown(), plaintext());
        assert_eq!(client.get(START).await.unwrap().text().await.unwrap(), "1");
        setting.set(&second.setting(&[]));
        assert_eq!(client.get(START).await.unwrap().text().await.unwrap(), "2");
        setting.set(&ProxySetting::Off);
        client.get(START).await.unwrap_err();
        assert_eq!((first.requests().len(), second.requests().len()), (1, 1));
    }
}
