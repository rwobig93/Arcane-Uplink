//! HTTP(S) check executor (item 5-2 step 3), behind the `https-checks`
//! feature.
//!
//! Redirects are followed **manually**. `reqwest`'s own redirect policy would
//! resolve and connect to each hop itself, so a 302 pointing at
//! `http://169.254.169.254/` would bypass the egress guard entirely. Here
//! every hop goes through both of the guard's gates again, and the connection
//! is pinned to the exact address the guard approved, which also closes the
//! window between resolving a name and connecting to it (DNS rebinding).

use std::time::Instant;

use reqwest::header::LOCATION;
use reqwest::redirect::Policy;
use uplink_core::checks::CheckContext;
use uplink_core::net_guard::{NetGuard, SafeUrl};
use uplink_proto::reachability::HttpMethod;

use crate::reachability::common::ProbeError;

/// Requests a URL and exposes `[STATUS]`, `[RESPONSE_TIME]`, `[BODY]` and
/// `[IP]`.
pub struct HttpCheck<'a> {
    url: &'a SafeUrl,
    method: HttpMethod,
}

impl<'a> HttpCheck<'a> {
    pub fn new(url: &'a SafeUrl, method: HttpMethod) -> Self {
        Self { url, method }
    }

    pub async fn run(&self, guard: &NetGuard) -> Result<CheckContext, ProbeError> {
        let policy = *guard.policy();
        let mut current = self.url.clone();
        let started = Instant::now();
        let mut context = CheckContext::new();

        for _ in 0..=policy.max_redirects() {
            // Gate two, immediately before the connection is pinned to the
            // address it just approved.
            let destination = guard
                .check_safe_url(&current)
                .await
                .map_err(|err| ProbeError::Resolve(err.to_string()))?;

            let client = reqwest::Client::builder()
                .timeout(policy.timeout())
                .redirect(Policy::none())
                .resolve(destination.host(), destination.pinned())
                .build()
                .map_err(|_| ProbeError::Io("could not build the HTTP client".into()))?;

            let request = match self.method {
                HttpMethod::Get => client.get(current.as_request_url().clone()),
                HttpMethod::Head => client.head(current.as_request_url().clone()),
            };
            // Never the reqwest error text: it renders the full URL, query
            // string included (security review finding F1).
            let response = request.send().await.map_err(|err| {
                if err.is_timeout() {
                    ProbeError::Timeout
                } else {
                    ProbeError::Io(format!("request to {} failed", current.redacted()))
                }
            })?;

            let status = response.status();
            context.status = Some(status.as_u16());
            context.ip = response.remote_addr().map(|remote| remote.ip());
            context.response_time = Some(started.elapsed());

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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use uplink_core::net_guard::GuardPolicy;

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
            .run(&guard)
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
            .run(&guard)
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
            .run(&guard)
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
            .run(&guard)
            .await
            .expect("check runs");
        assert_eq!(context.body.map(|body| body.len()), Some(128));
    }
}
