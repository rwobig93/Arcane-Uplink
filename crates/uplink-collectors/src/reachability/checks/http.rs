//! HTTP(S) check executor, behind the `https-checks`
//! feature.
//!
//! Redirects are followed **manually**. `reqwest`'s own redirect policy would
//! resolve and connect to each hop itself, so a 302 pointing at
//! `http://169.254.169.254/` would bypass the egress guard entirely. Here
//! every hop goes through both of the guard's gates again, and the connection
//! is pinned to the exact address the guard approved, which also closes the
//! window between resolving a name and connecting to it (DNS rebinding). Each
//! hop also decides anew whether it goes through the proxy.

use std::time::{Duration, Instant};

use reqwest::header::LOCATION;
use uplink_core::checks::CheckContext;
use uplink_core::net_guard::{NetGuard, ProxyRouter, RouteError, SafeUrl};
use uplink_proto::reachability::HttpMethod;

use crate::reachability::common::ProbeError;

/// Requests a URL and exposes `[STATUS]`, `[RESPONSE_TIME]`, `[BODY]` and
/// `[IP]`, which stays empty behind a proxy: only the proxy knows it.
pub struct HttpCheck<'a> {
    url: &'a SafeUrl,
    method: HttpMethod,
}

impl<'a> HttpCheck<'a> {
    pub fn new(url: &'a SafeUrl, method: HttpMethod) -> Self {
        Self { url, method }
    }

    pub async fn run(
        &self,
        guard: &NetGuard,
        proxy: &ProxyRouter,
    ) -> Result<CheckContext, ProbeError> {
        let policy = *guard.policy();
        let mut current = self.url.clone();
        let started = Instant::now();
        // Networks that leave names to the proxy may let the local lookup run
        // into its limit, which says nothing about the target.
        let mut not_the_target = Duration::ZERO;
        let mut context = CheckContext::new();

        for _ in 0..=policy.max_redirects() {
            // Gate two, immediately before the connection is pinned to the
            // address it just approved.
            let deciding = Instant::now();
            let route = proxy
                .route(guard, &current)
                .await
                .map_err(|err| match err {
                    RouteError::Destination(err) => ProbeError::Resolve(err.to_string()),
                    RouteError::Proxy(err) => ProbeError::Proxy(err.to_string()),
                })?;
            if route.is_proxied() {
                not_the_target += deciding.elapsed();
            }

            let client = route
                .configure(reqwest::Client::builder().timeout(policy.timeout()))
                .map_err(|err| ProbeError::Proxy(err.to_string()))?
                .build()
                .map_err(|_| ProbeError::Io("could not build the HTTP client".into()))?;

            let request = match self.method {
                HttpMethod::Get => client.get(current.as_request_url().clone()),
                HttpMethod::Head => client.head(current.as_request_url().clone()),
            };
            // Never the reqwest error text: it renders the full URL, query
            // string included (security review finding F1).
            let response = request.send().await.map_err(|err| {
                if let Some(failure) = route.proxy_failure(&err) {
                    ProbeError::Proxy(failure.to_string())
                } else if err.is_timeout() {
                    ProbeError::Timeout
                } else {
                    ProbeError::Io(format!("request to {} failed", current.redacted()))
                }
            })?;

            if let Some(refusal) = route.proxy_refusal(&response) {
                return Err(ProbeError::Proxy(refusal.to_string()));
            }

            let status = response.status();
            context.status = Some(status.as_u16());
            context.ip = route.destination_address(&response);
            context.response_time = Some(started.elapsed().saturating_sub(not_the_target));

            if status.is_redirection() {
                let Some(location) = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                else {
                    return Ok(context);
                };
                let next = current
                    .as_request_url()
                    .join(location)
                    .map_err(|_| ProbeError::Io("redirect location is not a valid URL".into()))?;
                current = guard
                    .validate_url(next.as_str())
                    .map_err(|err| ProbeError::Io(format!("refused redirect: {err}")))?;
                continue;
            }

            let body = read_capped(response, policy.max_body_bytes()).await?;
            return Ok(context.with_body(body));
        }
        Err(ProbeError::Io(format!(
            "more than {} redirects",
            policy.max_redirects()
        )))
    }
}

/// Reads at most `cap` bytes, so a hostile endpoint cannot stream an
/// unbounded body into the privileged agent.
async fn read_capped(mut response: reqwest::Response, cap: usize) -> Result<String, ProbeError> {
    let mut body = Vec::new();
    while body.len() < cap {
        let chunk = response
            .chunk()
            .await
            .map_err(|_| ProbeError::Io("reading the response body failed".into()))?;
        let Some(chunk) = chunk else {
            break;
        };
        let remaining = cap - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use uplink_core::net_guard::{
        BypassList, GuardError, GuardPolicy, HostResolver, ProxyServer, ProxySetting,
    };

    use super::*;

    /// Serves one canned response per connection.
    async fn fixture(responses: Vec<String>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.flush().await;
            }
        });
        port
    }

    fn ok_response(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// Loopback plaintext needs both opt-ins.
    fn fixture_guard() -> NetGuard {
        NetGuard::new(
            GuardPolicy::service_check()
                .with_private_networks()
                .with_plaintext_http(),
        )
    }

    fn url(guard: &NetGuard, raw: &str) -> SafeUrl {
        guard.validate_url(raw).expect("fixture URL is allowed")
    }

    #[tokio::test]
    async fn a_successful_request_exposes_status_body_and_timing() {
        let port = fixture(vec![ok_response(r#"{"status":"healthy"}"#)]).await;
        let guard = fixture_guard();
        let target = url(&guard, &format!("http://127.0.0.1:{port}/health"));

        let context = HttpCheck::new(&target, HttpMethod::Get)
            .run(&guard, &ProxyRouter::new(&ProxySetting::Off))
            .await
            .expect("check runs");
        assert_eq!(context.status, Some(200));
        assert!(context.response_time.is_some());
        assert_eq!(context.body.as_deref(), Some(r#"{"status":"healthy"}"#));
        // A JSON body is parsed so `[BODY].status` selectors resolve.
        assert!(context.body_json.is_some());
    }

    #[tokio::test]
    async fn redirects_are_followed_and_re_validated() {
        let guard = fixture_guard();
        let final_port = fixture(vec![ok_response("done")]).await;
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{final_port}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let first_port = fixture(vec![redirect]).await;
        let target = url(&guard, &format!("http://127.0.0.1:{first_port}/start"));

        let context = HttpCheck::new(&target, HttpMethod::Get)
            .run(&guard, &ProxyRouter::new(&ProxySetting::Off))
            .await
            .expect("check runs");
        assert_eq!(context.status, Some(200));
        assert_eq!(context.body.as_deref(), Some("done"));
    }

    /// The SSRF case `reqwest`'s own redirect policy would have followed.
    ///
    /// The fixture itself is on loopback, so the guard must permit private
    /// networks to reach the first hop at all. `240.0.0.1` is reserved and
    /// therefore refused *even under that opt-in*, which is what makes this
    /// prove the redirect hop is re-validated rather than trusted.
    #[tokio::test]
    async fn a_redirect_to_a_blocked_address_is_refused() {
        let guard = fixture_guard();
        let redirect = "HTTP/1.1 302 Found\r\nLocation: http://240.0.0.1/latest/meta-data\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
        let port = fixture(vec![redirect]).await;
        let target = url(&guard, &format!("http://127.0.0.1:{port}/start"));

        let err = HttpCheck::new(&target, HttpMethod::Get)
            .run(&guard, &ProxyRouter::new(&ProxySetting::Off))
            .await
            .expect_err("the redirect target must be refused");
        assert!(
            format!("{err}").contains("refused redirect"),
            "unexpected {err:?}"
        );
    }

    #[tokio::test]
    async fn an_oversized_body_is_truncated_at_the_cap() {
        let port = fixture(vec![ok_response(&"x".repeat(4_096))]).await;
        let guard = NetGuard::new(
            GuardPolicy::service_check()
                .with_private_networks()
                .with_plaintext_http()
                .with_max_body_bytes(128),
        );
        let target = url(&guard, &format!("http://127.0.0.1:{port}/big"));

        let context = HttpCheck::new(&target, HttpMethod::Get)
            .run(&guard, &ProxyRouter::new(&ProxySetting::Off))
            .await
            .expect("check runs");
        assert_eq!(context.body.map(|body| body.len()), Some(128));
    }

    /// Resolves only what it was given.
    struct Names(Vec<(&'static str, &'static str)>);

    #[async_trait]
    impl HostResolver for Names {
        async fn lookup(&self, host: &str, _port: u16) -> Result<Vec<IpAddr>, GuardError> {
            self.0
                .iter()
                .find(|(name, _)| *name == host)
                .map(|(_, address)| vec![address.parse().expect("address")])
                .ok_or(GuardError::ResolutionFailed)
        }
    }

    /// A proxy that records the first line of each request and gives every one
    /// the same answer.
    struct FakeProxy {
        port: u16,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl FakeProxy {
        async fn answering(answer: String) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&requests);
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let mut buf = [0u8; 4096];
                    let read = stream.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..read]).into_owned();
                    let line = head.lines().next().unwrap_or_default().to_string();
                    seen.lock().expect("requests").push(line);
                    let _ = stream.write_all(answer.as_bytes()).await;
                }
            });
            Self { port, requests }
        }

        fn setting(&self, bypass: &[&str]) -> ProxySetting {
            let address = format!("http://127.0.0.1:{}", self.port);
            ProxySetting::Manual {
                server: ProxyServer::parse(&address).expect("proxy"),
                bypass: BypassList::parse(bypass).expect("bypass"),
            }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().expect("requests").clone()
        }
    }

    fn redirect_to(location: &str) -> String {
        format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    async fn check(
        raw: &str,
        policy: GuardPolicy,
        names: &[(&'static str, &'static str)],
        proxy: &ProxyRouter,
    ) -> Result<CheckContext, ProbeError> {
        let guard = NetGuard::new(policy).with_resolver(Arc::new(Names(names.to_vec())));
        HttpCheck::new(&url(&guard, raw), HttpMethod::Get)
            .run(&guard, proxy)
            .await
    }

    fn plaintext() -> GuardPolicy {
        GuardPolicy::service_check().with_plaintext_http()
    }

    #[tokio::test]
    async fn a_check_reaches_the_proxy_without_local_dns() {
        let proxy = FakeProxy::answering(
            "HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        )
        .await;
        let router = ProxyRouter::new(&proxy.setting(&[]));
        for raw in ["https://status.example.com/", "http://status.example.com/"] {
            let err = check(raw, plaintext(), &[], &router)
                .await
                .expect_err("407 is the proxy's answer, not the target's");
            assert!(matches!(err, ProbeError::Proxy(_)), "{raw}: {err:?}");
            assert!(err.to_string().contains("407"), "{err}");
        }
        assert_eq!(
            proxy.requests(),
            [
                "CONNECT status.example.com:443 HTTP/1.1",
                "GET http://status.example.com/ HTTP/1.1"
            ]
        );

        router.set(&ProxySetting::Off);
        let err = check("https://status.example.com/", plaintext(), &[], &router)
            .await
            .expect_err("nothing resolves the name");
        assert!(matches!(err, ProbeError::Resolve(_)), "{err:?}");
        assert_eq!(proxy.requests().len(), 2);
    }

    #[tokio::test]
    async fn the_address_of_the_proxy_is_not_shown_as_the_targets() {
        let proxy = FakeProxy::answering(ok_response("fine")).await;
        let router = ProxyRouter::new(&proxy.setting(&[]));
        let context = check("http://status.example.com/", plaintext(), &[], &router)
            .await
            .expect("answered");
        assert_eq!(context.status, Some(200));
        assert_eq!(context.body.as_deref(), Some("fine"));
        assert_eq!(context.ip, None);
    }

    #[tokio::test]
    async fn a_redirect_from_the_proxy_to_a_refused_address_is_refused() {
        for location in [
            "http://169.254.169.254/latest",
            "http://intranet.example.com/",
            "http://nas.local/",
        ] {
            let proxy = FakeProxy::answering(redirect_to(location)).await;
            let router = ProxyRouter::new(&proxy.setting(&[]));
            let names = [("intranet.example.com", "10.0.0.5")];
            let err = check("http://www.example.com/", plaintext(), &names, &router)
                .await
                .expect_err("refused");
            assert!(!matches!(err, ProbeError::Proxy(_)), "{location}: {err:?}");
            assert_eq!(proxy.requests().len(), 1, "{location}");
        }
    }

    #[tokio::test]
    async fn a_redirect_to_a_bypassed_host_is_followed_directly() {
        let target = fixture(vec![ok_response("direct")]).await;
        let location = format!("http://files.example.net:{target}/");
        let proxy = FakeProxy::answering(redirect_to(&location)).await;
        let router = ProxyRouter::new(&proxy.setting(&["example.net"]));
        let policy = plaintext().with_this_computer();
        let names = [("files.example.net", "127.0.0.1")];
        let context = check("http://www.example.com/", policy, &names, &router)
            .await
            .expect("answered");
        assert_eq!(context.body.as_deref(), Some("direct"));
        assert_eq!(context.ip, Some("127.0.0.1".parse().expect("ip")));
        assert_eq!(proxy.requests(), ["GET http://www.example.com/ HTTP/1.1"]);
    }

    #[tokio::test]
    async fn a_target_that_allows_private_networks_never_reaches_the_proxy() {
        let proxy = FakeProxy::answering(ok_response("proxied")).await;
        let router = ProxyRouter::new(&proxy.setting(&[]));
        let target = fixture(vec![ok_response("direct")]).await;
        let policy = plaintext().with_private_networks();
        let names = [("nas.example.com", "127.0.0.1")];
        let raw = format!("http://nas.example.com:{target}/");
        let context = check(&raw, policy, &names, &router)
            .await
            .expect("answered");
        assert_eq!(context.body.as_deref(), Some("direct"));
        check("http://gone.example.com/", policy, &names, &router)
            .await
            .expect_err("the name does not resolve");
        assert!(proxy.requests().is_empty());
    }
}
