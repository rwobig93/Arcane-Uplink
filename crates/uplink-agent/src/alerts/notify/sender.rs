//! [`HttpSender`]: the one path every HTTP-flavoured notifier sends through.
//!
//! It owns the [`NetGuard`], so a notifier cannot issue a request that skipped
//! destination validation (review finding F2), and it maps transport failures
//! to a URL-free shape before they can reach `actions_log` or an IPC caller
//! (finding F1).
//!
//! The client is built per send rather than shared, because the connection is
//! pinned to the address the guard just approved, or to the proxy: re-resolving
//! the name inside the client would reopen the DNS-rebinding window the check
//! exists to close.

use std::sync::Arc;

use serde::Serialize;
use uplink_core::net_guard::{NetGuard, Route};

use crate::alerts::notify::NotifierError;
use crate::http_clients::HttpClients;

/// Header name/value pairs applied to an outbound request.
pub type Headers = [(&'static str, String)];

/// Shared and cheap to clone.
#[derive(Clone, Debug)]
pub struct HttpSender {
    guard: Arc<NetGuard>,
    clients: HttpClients,
}

impl HttpSender {
    /// The agent's sender: strict destination policy, no redirects, bounded
    /// connect and total timeouts, over the agent's shared `clients`.
    pub fn production(clients: HttpClients) -> Result<Self, NotifierError> {
        Self::with_guard_and_clients(NetGuard::strict(), clients)
    }

    /// Builds a sender around `guard`, so a test sender differs from the
    /// production one only in which destinations are acceptable - never in
    /// redirect or timeout handling.
    ///
    /// A guard that would follow redirects is refused rather than quietly
    /// ignored: this client cannot re-validate a hop before connecting to it,
    /// so a non-zero cap here would be a silent bypass.
    pub fn with_guard(guard: NetGuard) -> Result<Self, NotifierError> {
        Self::with_guard_and_clients(guard, HttpClients::system())
    }

    /// [`Self::with_guard`] with the HTTPS clients chosen by the caller.
    pub fn with_guard_and_clients(
        guard: NetGuard,
        clients: HttpClients,
    ) -> Result<Self, NotifierError> {
        if guard.policy().max_redirects() != 0 {
            return Err(NotifierError::Config(
                "notifier destinations must be checked with a guard that follows no redirects"
                    .to_string(),
            ));
        }
        Ok(Self {
            guard: Arc::new(guard),
            clients,
        })
    }

    pub fn guard(&self) -> &NetGuard {
        &self.guard
    }

    /// Whether `url` may be sent to now, by the same decision a send makes.
    /// Behind a proxy a name this computer cannot resolve is accepted.
    pub async fn check(&self, url: &str) -> Result<(), NotifierError> {
        self.route(url).await.map(drop)
    }

    async fn route(&self, url: &str) -> Result<Route, NotifierError> {
        let route = self.clients.proxy().route_url(&self.guard, url).await?;
        Ok(route)
    }

    /// POSTs `body` as JSON to `url` after re-validating the destination.
    pub async fn post_json<B: Serialize + ?Sized + Sync>(
        &self,
        url: &str,
        body: &B,
        headers: &Headers,
    ) -> Result<(), NotifierError> {
        self.post(url, headers, |request| request.json(body)).await
    }

    /// POSTs `body` as a plain-text payload (ntfy's publish API).
    pub async fn post_text(
        &self,
        url: &str,
        body: String,
        headers: &Headers,
    ) -> Result<(), NotifierError> {
        self.post(url, headers, |request| request.body(body)).await
    }

    async fn post(
        &self,
        url: &str,
        headers: &Headers,
        apply: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    ) -> Result<(), NotifierError> {
        // Checked here, not just when the channel was saved, so a DNS answer
        // that changed in between is caught (F2, rebinding); the client below
        // then connects to this exact address.
        let route = self.route(url).await?;
        let client = self.client(&route)?;
        let mut request = client.post(route.url().as_request_url().clone());
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let response =
            apply(request)
                .send()
                .await
                .map_err(|err| match route.proxy_failure(&err) {
                    Some(failure) => NotifierError::Proxy(failure),
                    None => NotifierError::http(err),
                })?;
        if let Some(refusal) = route.proxy_refusal(&response) {
            return Err(refusal.into());
        }
        let status = response.status();
        if !status.is_success() {
            // The body is deliberately never read: echoing it back would turn
            // this into an SSRF oracle (F2). The status alone is reported.
            return Err(NotifierError::RemoteRejected {
                status: status.as_u16(),
            });
        }
        Ok(())
    }

    /// A client for `route` alone, with the policy's timeout caps and no
    /// redirects.
    fn client(&self, route: &Route) -> Result<reqwest::Client, NotifierError> {
        let policy = self.guard.policy();
        let mut builder = route.configure(reqwest::Client::builder().timeout(policy.timeout()))?;
        if let Some(connect_timeout) = policy.connect_timeout() {
            builder = builder.connect_timeout(connect_timeout);
        }
        self.clients
            .build(builder)
            .map_err(|_| NotifierError::TlsUnavailable)
    }

    /// Test-only sender: production transport policy (no redirects, same
    /// timeouts) with the LAN and plaintext opt-ins, so notifier tests can
    /// post to an in-process mock server on loopback. Reserved, multicast and
    /// broadcast space stays refused even here.
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        use uplink_core::net_guard::GuardPolicy;

        Self::with_guard(NetGuard::new(
            GuardPolicy::strict()
                .with_plaintext_http()
                .with_private_networks(),
        ))
        .expect("build test sender")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_proxy::{Names, RecordingProxy};
    use uplink_core::net_guard::{
        classify, AddressClass, GuardError, GuardPolicy, ProxyError, ProxyRouter, ProxyServer,
        ProxySetting,
    };
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn the_strict_sender_refuses_a_loopback_destination_before_connecting() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let sender =
            HttpSender::production(HttpClients::system()).expect("build production sender");
        let err = sender
            .post_json(&format!("{}/hook", server.uri()), &"{}", &[])
            .await
            .unwrap_err();

        assert!(matches!(
            err,
            NotifierError::Destination(GuardError::Scheme { .. })
        ));
    }

    #[tokio::test]
    async fn a_rejected_response_reports_the_status_without_the_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("token=abcd1234 leaked"))
            .mount(&server)
            .await;

        let err = HttpSender::for_tests()
            .post_json(&server.uri(), &"{}", &[])
            .await
            .unwrap_err();

        assert!(matches!(err, NotifierError::RemoteRejected { status: 500 }));
        assert!(!err.to_string().contains("abcd1234"), "{err}");
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("Location", "http://169.254.169.254/"),
            )
            .mount(&server)
            .await;

        let err = HttpSender::for_tests()
            .post_json(&server.uri(), &"{}", &[])
            .await
            .unwrap_err();

        assert!(
            matches!(err, NotifierError::RemoteRejected { status: 302 }),
            "a redirect must surface as a non-success status, not be followed: {err}"
        );
        assert_eq!(
            classify("169.254.169.254".parse().unwrap()),
            AddressClass::LinkLocal
        );
    }

    #[tokio::test]
    async fn a_send_without_a_certificate_store_reports_the_fix() {
        let server = MockServer::start().await;
        let sender = HttpSender::with_guard_and_clients(
            NetGuard::new(
                GuardPolicy::strict()
                    .with_plaintext_http()
                    .with_private_networks(),
            ),
            HttpClients::with_builder(|_| Err("no roots".to_string())),
        )
        .expect("build sender");

        let err = sender
            .post_json(&server.uri(), &"{}", &[])
            .await
            .unwrap_err();

        assert!(matches!(err, NotifierError::TlsUnavailable), "{err}");
        assert!(err.to_string().contains("ca-certificates"), "{err}");
    }

    /// The cap is enforced at construction, not ignored at send time.
    #[test]
    fn a_guard_that_would_follow_redirects_cannot_build_a_sender() {
        let err =
            HttpSender::with_guard(NetGuard::new(GuardPolicy::strict().with_max_redirects(3)))
                .expect_err("a redirect-following guard is refused");
        assert!(matches!(err, NotifierError::Config(_)), "{err}");
    }

    fn proxied(proxy: &RecordingProxy, setting: &ProxySetting, policy: GuardPolicy) -> HttpSender {
        assert!(proxy.requests().is_empty());
        HttpSender::with_guard_and_clients(
            NetGuard::new(policy).with_resolver(Names::unknown()),
            HttpClients::system().with_proxy(ProxyRouter::new(setting)),
        )
        .expect("build sender")
    }

    #[tokio::test]
    async fn the_sign_in_goes_to_the_proxy_and_into_no_message() {
        let proxy = RecordingProxy::start(|_| {
            RecordingProxy::response("407 Proxy Authentication Required", "", b"")
        });
        let setting = proxy.setting_with_login("svc-user", "hunter2");
        let sender = proxied(
            &proxy,
            &setting,
            GuardPolicy::strict().with_plaintext_http(),
        );

        for scheme in ["https", "http"] {
            let err = sender
                .post_json(&format!("{scheme}://hooks.example.com/token"), &"{}", &[])
                .await
                .unwrap_err();
            assert!(
                matches!(err, NotifierError::Proxy(ProxyError::SignIn)),
                "{scheme}: {err}"
            );
            for hidden in ["hunter2", "svc-user", "token", "127.0.0.1"] {
                assert!(
                    !format!("{err} {err:?} {sender:?}").contains(hidden),
                    "{err}"
                );
            }
        }
        let heads = proxy.heads();
        assert_eq!(heads.len(), 2);
        for head in &heads {
            // `svc-user:hunter2`
            let expected = "proxy-authorization: basic c3zjlxvzzxi6ahvudgvymg==";
            assert!(head.to_lowercase().contains(expected), "{head}");
        }
        assert!(!heads[0].contains("/token"), "a tunnel hides the path");
    }

    #[tokio::test]
    async fn an_unreachable_proxy_is_not_blamed_on_the_destination() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address").to_string();
        drop(listener);
        let setting = ProxySetting::Manual {
            server: ProxyServer::parse(&address).expect("proxy"),
            bypass: Default::default(),
        };
        let sender = HttpSender::with_guard_and_clients(
            NetGuard::new(GuardPolicy::strict().with_plaintext_http())
                .with_resolver(Names::unknown()),
            HttpClients::system().with_proxy(ProxyRouter::new(&setting)),
        )
        .expect("build sender");
        for scheme in ["https", "http"] {
            let err = sender
                .post_json(&format!("{scheme}://hooks.example.com/"), &"{}", &[])
                .await
                .unwrap_err();
            assert!(
                matches!(err, NotifierError::Proxy(ProxyError::Unreachable)),
                "{scheme}: {err:?}"
            );
        }
    }
}
