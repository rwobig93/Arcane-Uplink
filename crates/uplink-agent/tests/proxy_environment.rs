//! Proxy environment variables: `System` reads them, `Off` ignores them.
//!
//! One test in a binary of its own, because it changes the environment of the
//! whole process.

#[allow(dead_code)]
#[path = "../src/test_proxy.rs"]
mod test_proxy;

use std::sync::Arc;

use test_proxy::{Names, RecordingProxy};
use uplink_agent::alerts::notify::sender::HttpSender;
use uplink_agent::http_clients::HttpClients;
use uplink_core::net_guard::{GuardPolicy, NetGuard, ProxyRouter, ProxySetting};
use wiremock::{Mock, MockServer, ResponseTemplate};

const VARIABLES: [&str; 4] = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"];

#[tokio::test]
async fn off_ignores_the_variables_and_system_follows_them() {
    let recorder = RecordingProxy::start(|_| RecordingProxy::response("200 OK", "", b"proxied"));
    for name in VARIABLES {
        std::env::remove_var(name);
        std::env::remove_var(name.to_lowercase());
    }
    std::env::set_var("HTTP_PROXY", recorder.url());
    std::env::set_var("HTTPS_PROXY", recorder.url());

    let target = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_string("direct"))
        .mount(&target)
        .await;
    let on_this_computer = format!("{}/latest.json", target.uri());
    let elsewhere = "http://hooks.example.com/latest.json";

    let proxy = ProxyRouter::new(&ProxySetting::Off);
    let clients = HttpClients::system()
        .with_proxy(proxy.clone())
        .with_resolver(Names::unknown());
    let policy = GuardPolicy::strict().with_plaintext_http();
    let sender = HttpSender::with_guard_and_clients(
        NetGuard::new(policy.with_this_computer())
            .with_resolver(Arc::clone(&Names::unknown()) as Arc<_>),
        clients.clone(),
    )
    .expect("sender");
    let fetcher = clients.redirecting(policy, |builder| builder);

    sender
        .post_json(&on_this_computer, &"{}", &[])
        .await
        .expect("sent directly");
    let body = fetcher.get(&on_this_computer).await.expect("fetched");
    assert_eq!(body.text().await.expect("body"), "direct");
    sender
        .post_json(elsewhere, &"{}", &[])
        .await
        .expect_err("the name does not resolve");
    fetcher
        .get(elsewhere)
        .await
        .expect_err("the name does not resolve");
    #[cfg(feature = "https-checks")]
    http_check::reaches_only_its_target(&proxy, &on_this_computer).await;
    assert_eq!(recorder.requests(), Vec::<String>::new());

    proxy.set(&ProxySetting::System);
    sender
        .post_json(elsewhere, &"{}", &[])
        .await
        .expect("the proxy answers");
    let body = fetcher.get(elsewhere).await.expect("the proxy answers");
    assert_eq!(body.text().await.expect("body"), "proxied");
    assert_eq!(
        recorder.requests(),
        [format!("POST {elsewhere}"), format!("GET {elsewhere}")]
    );

    std::env::set_var("NO_PROXY", "example.com");
    proxy.set(&ProxySetting::System);
    fetcher.get(elsewhere).await.expect_err("bypassed");
    assert_eq!(recorder.requests().len(), 2);
}

#[cfg(feature = "https-checks")]
mod http_check {
    use uplink_collectors::reachability::checks::CheckPlan;
    use uplink_core::net_guard::ProxyRouter;
    use uplink_proto::reachability::{CheckKind, HttpMethod, ServiceCheck, Target};

    pub async fn reaches_only_its_target(proxy: &ProxyRouter, url: &str) {
        let mut check = ServiceCheck::new(
            CheckKind::Http {
                url: url.into(),
                method: HttpMethod::Get,
            },
            ["[STATUS] == 200", "[BODY] == direct"],
        );
        check.allow_private_networks = true;
        check.allow_plaintext_http = true;
        let plan = CheckPlan::compile(&Target::new("t", "127.0.0.1").with_check(check))
            .expect("valid")
            .expect("a plan");
        let run = plan.execute(proxy).await;
        assert!(run.passed(), "{run:?}");
    }
}
