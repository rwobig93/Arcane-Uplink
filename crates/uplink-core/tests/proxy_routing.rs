//! Which requests may be handed to a proxy, and which never are.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use uplink_core::net_guard::{
    AddressClass, BypassList, GuardError, GuardPolicy, HostResolver, NetGuard, ProxyConfigError,
    ProxyError, ProxyLogin, ProxyRouter, ProxyServer, ProxySetting, Route, RouteError, Via,
};

const PUBLIC: &str = "93.184.215.14";
const PROXY: &str = "http://127.0.0.1:3128";

/// Answers from a table; every other name does not resolve.
#[derive(Default)]
struct TableResolver(HashMap<&'static str, Vec<IpAddr>>);

#[async_trait]
impl HostResolver for TableResolver {
    async fn lookup(&self, host: &str, _port: u16) -> Result<Vec<IpAddr>, GuardError> {
        self.0
            .get(host)
            .cloned()
            .ok_or(GuardError::ResolutionFailed)
    }
}

/// Never answers, like a network that drops DNS requests.
struct SilentResolver;

#[async_trait]
impl HostResolver for SilentResolver {
    async fn lookup(&self, _host: &str, _port: u16) -> Result<Vec<IpAddr>, GuardError> {
        std::future::pending().await
    }
}

fn guard(policy: GuardPolicy, names: &[(&'static str, &[&str])]) -> NetGuard {
    let table = names
        .iter()
        .map(|(name, addresses)| {
            let addresses = addresses.iter().map(|ip| ip.parse().expect("ip")).collect();
            (*name, addresses)
        })
        .collect();
    NetGuard::new(policy).with_resolver(Arc::new(TableResolver(table)))
}

fn manual(server: &str, bypass: &[&str]) -> ProxySetting {
    ProxySetting::Manual {
        server: ProxyServer::parse(server).expect("proxy address"),
        bypass: BypassList::parse(bypass).expect("bypass list"),
    }
}

async fn route(setting: ProxySetting, guard: &NetGuard, url: &str) -> Result<Route, RouteError> {
    ProxyRouter::new(&setting).route_url(guard, url).await
}

/// Where a direct route is pinned to; `None` when it goes to the proxy.
fn pinned(route: &Route) -> Option<String> {
    match route.via() {
        Via::Direct(destination) => Some(destination.pinned().to_string()),
        Via::Proxy { .. } => None,
    }
}

fn blocked(class: AddressClass) -> RouteError {
    RouteError::Destination(GuardError::BlockedAddress { class })
}

#[tokio::test]
async fn without_a_proxy_every_request_is_direct_and_pinned() {
    let guard = guard(GuardPolicy::strict(), &[("hooks.example.com", &[PUBLIC])]);
    let found = route(ProxySetting::Off, &guard, "https://hooks.example.com/x")
        .await
        .expect("a route");
    assert_eq!(pinned(&found), Some(format!("{PUBLIC}:443")));

    let err = route(ProxySetting::Off, &guard, "https://unknown.example.com/")
        .await
        .expect_err("nothing else could resolve the name");
    assert_eq!(err, GuardError::ResolutionFailed.into());
}

#[tokio::test]
async fn public_and_unknown_names_go_to_the_proxy() {
    let guard = guard(GuardPolicy::strict(), &[("hooks.example.com", &[PUBLIC])]);
    for url in [
        "https://hooks.example.com/x",
        "https://unknown.example.com/x",
        "https://93.184.215.14/x",
    ] {
        let found = route(manual(PROXY, &[]), &guard, url).await.expect(url);
        let Via::Proxy { server, addresses } = found.via() else {
            panic!("{url} must use the proxy");
        };
        assert_eq!(server.to_string(), PROXY);
        assert_eq!(addresses, &["127.0.0.1:3128".parse().expect("address")]);
    }
}

#[tokio::test]
async fn a_name_with_any_refused_address_is_refused_with_a_proxy_too() {
    let guard = guard(
        GuardPolicy::strict(),
        &[
            ("intranet.example.com", &["10.0.0.5"]),
            ("mixed.example.com", &[PUBLIC, "127.0.0.1"]),
            ("metadata.example.com", &["169.254.169.254"]),
        ],
    );
    for (host, class) in [
        ("intranet.example.com", AddressClass::Private),
        ("mixed.example.com", AddressClass::Loopback),
        ("metadata.example.com", AddressClass::LinkLocal),
        ("192.168.1.1", AddressClass::Private),
    ] {
        // Bypassing the proxy is no way around the guard either.
        for bypass in [&[][..], &["*"][..]] {
            let err = route(manual(PROXY, bypass), &guard, &format!("https://{host}/"))
                .await
                .expect_err(host);
            assert_eq!(err, blocked(class), "{host}");
        }
    }
}

#[tokio::test]
async fn gate_one_applies_before_the_proxy() {
    let guard = guard(GuardPolicy::strict(), &[]);
    let err = route(manual(PROXY, &[]), &guard, "http://hooks.example.com/")
        .await
        .expect_err("plain HTTP stays refused");
    assert!(matches!(
        err,
        RouteError::Destination(GuardError::Scheme { .. })
    ));
}

#[tokio::test]
async fn a_url_accepted_under_a_wider_policy_is_checked_again() {
    let wide = NetGuard::new(GuardPolicy::strict().with_plaintext_http());
    let url = wide.validate_url("http://hooks.example.com/").expect("url");
    let err = ProxyRouter::new(&manual(PROXY, &[]))
        .route(&guard(GuardPolicy::strict(), &[]), &url)
        .await
        .expect_err("the strict guard refuses plain HTTP");
    assert!(matches!(
        err,
        RouteError::Destination(GuardError::Scheme { .. })
    ));
}

#[tokio::test]
async fn unresolved_local_names_never_reach_the_proxy() {
    let guard = guard(GuardPolicy::strict(), &[]);
    for host in [
        "printer",
        "printer.",
        "localhost",
        "nas.local",
        "NAS.Local.",
        "db.internal",
        "app.localhost",
        "nas.home.arpa",
    ] {
        let err = route(manual(PROXY, &[]), &guard, &format!("https://{host}/"))
            .await
            .expect_err(host);
        assert_eq!(err, GuardError::ResolutionFailed.into(), "{host}");
    }
}

#[tokio::test]
async fn targets_that_allow_private_networks_never_use_the_proxy() {
    let guard = guard(
        GuardPolicy::service_check().with_private_networks(),
        &[
            ("nas.example.com", &["192.168.1.9"]),
            ("www.example.com", &[PUBLIC]),
        ],
    );
    for (host, address) in [
        ("nas.example.com", "192.168.1.9:443"),
        ("www.example.com", "93.184.215.14:443"),
    ] {
        let found = route(manual(PROXY, &[]), &guard, &format!("https://{host}/"))
            .await
            .expect(host);
        assert_eq!(pinned(&found).as_deref(), Some(address));
    }
    let err = route(manual(PROXY, &[]), &guard, "https://gone.example.com/")
        .await
        .expect_err("an unknown name is reported, not passed on");
    assert_eq!(err, GuardError::ResolutionFailed.into());
}

#[tokio::test]
async fn an_allowed_address_on_this_computer_is_reached_directly() {
    let guard = guard(
        GuardPolicy::strict().with_this_computer(),
        &[("app.example.com", &["127.0.0.1"])],
    );
    let found = route(manual(PROXY, &[]), &guard, "https://app.example.com/")
        .await
        .expect("a route");
    assert_eq!(pinned(&found).as_deref(), Some("127.0.0.1:443"));
}

#[tokio::test]
async fn a_fixed_host_may_be_local_and_still_uses_the_proxy_when_public() {
    let guard = guard(
        GuardPolicy::strict().with_split_dns(),
        &[
            ("mirror.example.com", &["10.0.0.5"]),
            ("public.example.com", &[PUBLIC]),
            ("metadata.example.com", &["169.254.169.254"]),
        ],
    );
    let setting = || manual(PROXY, &[]);
    let local = route(setting(), &guard, "https://mirror.example.com/").await;
    assert_eq!(
        pinned(&local.expect("local")).as_deref(),
        Some("10.0.0.5:443")
    );
    for host in ["public.example.com", "unknown.example.com"] {
        let found = route(setting(), &guard, &format!("https://{host}/")).await;
        assert!(found.expect(host).is_proxied(), "{host}");
    }
    let err = route(setting(), &guard, "https://metadata.example.com/").await;
    assert_eq!(err.expect_err("refused"), blocked(AddressClass::LinkLocal));
}

#[tokio::test]
async fn bypassed_destinations_are_direct_and_pinned() {
    let guard = guard(
        GuardPolicy::strict(),
        &[
            ("example.com", &[PUBLIC]),
            ("api.example.com", &[PUBLIC]),
            ("notexample.com", &[PUBLIC]),
        ],
    );
    let direct = |bypass: &'static [&'static str], host: &'static str| {
        let guard = &guard;
        async move {
            let url = format!("https://{host}/");
            let found = route(manual(PROXY, bypass), guard, &url).await.expect(host);
            pinned(&found).is_some()
        }
    };
    for entry in [
        &["example.com"][..],
        &[".example.com"],
        &["*.Example.com"],
        &["example.com."],
        &["93.184.0.0/16"],
        &[PUBLIC],
        &["*"],
    ] {
        assert!(direct(entry, "example.com").await, "{entry:?}");
        assert!(direct(entry, "api.example.com").await, "{entry:?}");
    }
    assert!(!direct(&["example.com"], "notexample.com").await);
    assert!(!direct(&["api.example.com"], "example.com").await);
    assert!(!direct(&["93.185.0.0/16"], "example.com").await);
    assert!(direct(&["93.184.0.0/16"], PUBLIC).await);
}

#[tokio::test]
async fn a_bypassed_name_that_does_not_resolve_is_not_passed_on() {
    let guard = guard(GuardPolicy::strict(), &[]);
    let setting = manual(PROXY, &["example.com"]);
    let err = route(setting, &guard, "https://direct.example.com/")
        .await
        .expect_err("bypassed");
    assert_eq!(err, GuardError::ResolutionFailed.into());
}

#[tokio::test]
async fn the_proxy_may_be_local_but_not_link_local_or_unusable_space() {
    let guard = guard(
        GuardPolicy::strict(),
        &[
            ("proxy.lan", &["192.168.1.2", "192.168.1.3"]),
            ("odd.lan", &["192.168.1.2", "169.254.169.254"]),
        ],
    );
    let found = route(
        manual("proxy.lan:8080", &[]),
        &guard,
        "https://www.example.com/",
    )
    .await
    .expect("a proxy on the local network");
    let Via::Proxy { addresses, .. } = found.via() else {
        panic!("must use the proxy");
    };
    let pinned: Vec<String> = addresses.iter().map(ToString::to_string).collect();
    assert_eq!(pinned, ["192.168.1.2:8080", "192.168.1.3:8080"]);

    for (server, expected) in [
        (
            "odd.lan",
            ProxyError::Blocked {
                class: AddressClass::LinkLocal,
            },
        ),
        ("gone.lan", ProxyError::NotFound),
    ] {
        let err = route(manual(server, &[]), &guard, "https://www.example.com/")
            .await
            .expect_err(server);
        assert_eq!(err, RouteError::Proxy(expected));
    }
    for (address, class) in [
        ("169.254.169.254", AddressClass::LinkLocal),
        ("[fe80::1]", AddressClass::LinkLocal),
        ("224.0.0.1", AddressClass::Multicast),
        ("255.255.255.255", AddressClass::Broadcast),
        ("0.0.0.0", AddressClass::Unspecified),
        ("[::]", AddressClass::Unspecified),
    ] {
        assert_eq!(
            ProxyServer::parse(&format!("http://{address}:3128")),
            Err(ProxyConfigError::Blocked { class }),
            "{address}"
        );
    }
    for address in ["10.0.0.2", "127.0.0.1", "[::1]", "[fd12::1]", PUBLIC] {
        ProxyServer::parse(&format!("http://{address}:3128")).expect(address);
    }
}

#[tokio::test(start_paused = true)]
async fn a_lookup_without_an_answer_is_given_up_early() {
    let guard = NetGuard::strict().with_resolver(Arc::new(SilentResolver));
    let started = tokio::time::Instant::now();
    let found = route(manual(PROXY, &[]), &guard, "https://www.example.com/")
        .await
        .expect("left to the proxy");
    assert!(found.is_proxied());
    assert!(started.elapsed().as_secs() <= 3, "{:?}", started.elapsed());

    let err = route(manual(PROXY, &[]), &guard, "https://nas.local/")
        .await
        .expect_err("a local name is reported");
    assert_eq!(err, GuardError::ResolutionFailed.into());
}

#[tokio::test]
async fn a_changed_setting_applies_to_every_holder_at_once() {
    let guard = guard(GuardPolicy::strict(), &[("www.example.com", &[PUBLIC])]);
    let router = ProxyRouter::new(&ProxySetting::Off);
    let held_by_a_client = router.clone();
    let proxied = |router: ProxyRouter| {
        let guard = &guard;
        async move {
            let found = router.route_url(guard, "https://www.example.com/").await;
            found.expect("a route").is_proxied()
        }
    };
    assert!(!proxied(held_by_a_client.clone()).await);
    router.set(&manual(PROXY, &[]));
    assert!(proxied(held_by_a_client.clone()).await);
    router.set(&ProxySetting::Off);
    assert!(!proxied(held_by_a_client).await);
}

#[tokio::test]
async fn an_unreadable_setting_fails_instead_of_connecting_directly() {
    let guard = guard(GuardPolicy::strict(), &[("www.example.com", &[PUBLIC])]);
    let err = route(ProxySetting::Unreadable, &guard, "https://www.example.com/")
        .await
        .expect_err("the setting may name a proxy");
    assert_eq!(err, ProxyError::Unreadable.into());
}

#[test]
fn a_proxy_address_is_checked_when_it_is_entered() {
    for (address, shown) in [
        ("proxy.example.com:3128", "http://proxy.example.com:3128"),
        (" https://Proxy.Example.com ", "https://proxy.example.com"),
        ("http://[::1]:8080/", "http://[::1]:8080"),
    ] {
        let server = ProxyServer::parse(address).expect(address);
        assert_eq!(server.to_string(), shown);
    }
    for (address, expected) in [
        ("socks5://proxy.example.com", ProxyConfigError::Scheme),
        (
            "http://me:pw@proxy.example.com",
            ProxyConfigError::Credentials,
        ),
        ("me@proxy.example.com", ProxyConfigError::Credentials),
        (
            "http://proxy.example.com/path",
            ProxyConfigError::ExtraParts,
        ),
        (
            "http://proxy.example.com/?a=b",
            ProxyConfigError::ExtraParts,
        ),
        ("http://proxy.example.com:0", ProxyConfigError::Malformed),
        ("", ProxyConfigError::Malformed),
        ("two words", ProxyConfigError::Malformed),
    ] {
        assert_eq!(ProxyServer::parse(address), Err(expected), "{address:?}");
    }
}

#[test]
fn an_unreadable_bypass_entry_is_named() {
    for entry in [
        "example.com:443",
        "https://example.com",
        "10.0.0.0/33",
        "10.1",
        "a*b.example.com",
        "two words",
        "",
    ] {
        assert_eq!(
            BypassList::parse(["example.com", entry]),
            Err(ProxyConfigError::Bypass {
                entry: entry.to_string()
            }),
            "{entry:?}"
        );
    }
}

#[test]
fn sign_in_data_is_never_rendered() {
    let login = ProxyLogin::new("svc-user", "hunter2").expect("login");
    assert_eq!(login.basic_header(), "Basic c3ZjLXVzZXI6aHVudGVyMg==");
    let server = ProxyServer::parse(PROXY).expect("proxy").with_login(login);
    let setting = ProxySetting::Manual {
        server: server.clone(),
        bypass: BypassList::default(),
    };
    let router = ProxyRouter::new(&setting);
    let rendered = format!("{server} {server:?} {setting:?} {router:?}");
    for secret in ["svc-user", "hunter2", "c3Zj"] {
        assert!(!rendered.contains(secret), "{rendered}");
    }
    for (username, password) in [("", "pw"), ("a:b", "pw"), ("a\r\n", "pw"), ("a", "p\nw")] {
        assert_eq!(
            ProxyLogin::new(username, password),
            Err(ProxyConfigError::Login)
        );
    }
}
