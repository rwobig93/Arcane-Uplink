//! Proves the `https-checks` feature actually gates the HTTP and TLS check
//! kinds: release builds are expected to ship with this
//! feature on, so this must fail loudly if the feature is silently dropped
//! from the build that is supposed to carry it, rather than shipping a
//! binary that quietly falls back to "not compiled into this build" for
//! every HTTPS/TLS check a user configures.
//!
//! Both halves use loopback fixtures only - no real network access, so this
//! is safe to run in the feature-off sandboxed test pass `cargo xtask test`
//! also exercises (see CONTRIBUTING.md "Building with/without https-checks").

#[cfg(feature = "https-checks")]
mod with_https_checks {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use uplink_collectors::reachability::checks::CheckPlan;
    use uplink_core::net_guard::{ProxyRouter, ProxySetting};
    use uplink_proto::reachability::{CheckKind, HttpMethod, ServiceCheck, Target};

    /// Serves one canned `200 OK` response, loopback only.
    async fn http_fixture() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                let _ = stream.flush().await;
            }
        });
        port
    }

    #[tokio::test]
    async fn http_check_kind_executes_for_real_when_the_feature_is_on() {
        let port = http_fixture().await;
        let mut check = ServiceCheck::new(
            CheckKind::Http {
                url: format!("http://127.0.0.1:{port}/"),
                method: HttpMethod::Get,
            },
            ["[STATUS] == 200"],
        );
        check.allow_private_networks = true;
        check.allow_plaintext_http = true;
        let target = Target::new("t", "127.0.0.1").with_check(check);

        let plan = CheckPlan::compile(&target)
            .expect("a loopback http check compiles")
            .expect("a plan");
        let run = plan.execute(&ProxyRouter::new(&ProxySetting::Off)).await;
        assert!(
            run.error.is_none(),
            "the https-checks feature is on, so the real HTTP executor must run instead of \
             reporting the feature-off fallback: {:?}",
            run.error
        );
        assert!(
            run.passed(),
            "expected the fixture's 200 response to satisfy [STATUS] == 200: {run:?}"
        );
    }

    #[tokio::test]
    async fn tls_check_kind_attempts_a_real_handshake_when_the_feature_is_on() {
        // No TLS listener is started here: a closed loopback port proves the
        // TLS executor actually *tried* to connect and failed on I/O, rather
        // than short-circuiting with the feature-off sentinel checked below.
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        drop(listener); // now guaranteed closed

        let mut check =
            ServiceCheck::new(CheckKind::Tls { port }, ["[CERTIFICATE_EXPIRATION] > 1h"]);
        check.allow_private_networks = true;
        let target = Target::new("t", "127.0.0.1").with_check(check);

        let plan = CheckPlan::compile(&target)
            .expect("a loopback tls check compiles")
            .expect("a plan");
        let run = plan.execute(&ProxyRouter::new(&ProxySetting::Off)).await;
        let error = run.error.expect("a closed port refuses the connection");
        let message = format!("{error}");
        assert!(
            !message.contains("not compiled into this build"),
            "the https-checks feature is on, so this must be a real connection failure, not \
             the feature-off fallback: {message}"
        );
    }
}

#[cfg(not(feature = "https-checks"))]
mod without_https_checks {
    use uplink_collectors::reachability::checks::CheckPlan;
    use uplink_core::net_guard::{ProxyRouter, ProxySetting};
    use uplink_proto::reachability::{CheckKind, HttpMethod, ServiceCheck, Target};

    #[tokio::test]
    async fn http_and_tls_check_kinds_report_they_are_not_compiled_in() {
        let checks = [
            ServiceCheck::new(
                CheckKind::Http {
                    url: "https://example.com/".into(),
                    method: HttpMethod::Get,
                },
                ["[STATUS] == 200"],
            ),
            ServiceCheck::new(
                CheckKind::Tls { port: 443 },
                ["[CERTIFICATE_EXPIRATION] > 1h"],
            ),
        ];
        for check in checks {
            let target = Target::new("t", "example.com").with_check(check);
            let plan = CheckPlan::compile(&target)
                .expect("a check configuration compiles regardless of the feature")
                .expect("a plan");
            let run = plan.execute(&ProxyRouter::new(&ProxySetting::Off)).await;
            let error = run.error.expect("no HTTP/TLS executor is compiled in");
            assert!(
                format!("{error}").contains("not compiled into this build"),
                "unexpected error without the https-checks feature: {error}"
            );
        }
    }
}
