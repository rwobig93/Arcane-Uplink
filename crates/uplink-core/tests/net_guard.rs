//! Merged egress-guard suite (security review finding F2).
//!
//! These cases are the union of the two validators this module replaced - the
//! agent's notifier `url_guard` and the collectors' service-check
//! `checks::guard` - so dropping either side's protection fails a test here.

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use uplink_core::net_guard::{
    classify, validate_condition_count, validate_interval_secs, validate_timeout_ms, AddressClass,
    GuardError, GuardPolicy, HostResolver, NetGuard, SchemeAllowList, MAX_BODY_BYTES,
    MAX_CHECK_REDIRECTS, MAX_CONDITIONS, MAX_INTERVAL_SECS, MAX_TIMEOUT_MS, MIN_INTERVAL_SECS,
};

fn ip(text: &str) -> IpAddr {
    text.parse().expect("test address parses")
}

/// One row per refused range, merged from both original suites.
const BLOCKED: &[(&str, AddressClass)] = &[
    ("0.0.0.0", AddressClass::Unspecified),
    ("0.1.2.3", AddressClass::Unspecified),
    ("127.0.0.1", AddressClass::Loopback),
    ("127.255.255.254", AddressClass::Loopback),
    ("10.0.0.1", AddressClass::Private),
    ("10.0.0.5", AddressClass::Private),
    ("172.16.0.1", AddressClass::Private),
    ("172.16.3.4", AddressClass::Private),
    ("172.31.255.255", AddressClass::Private),
    ("192.168.1.1", AddressClass::Private),
    ("169.254.169.254", AddressClass::LinkLocal),
    ("100.64.0.1", AddressClass::Cgnat),
    ("100.127.255.254", AddressClass::Cgnat),
    ("100.127.255.255", AddressClass::Cgnat),
    ("198.18.0.1", AddressClass::Benchmarking),
    ("198.19.255.255", AddressClass::Benchmarking),
    ("192.0.2.1", AddressClass::Documentation),
    ("198.51.100.1", AddressClass::Documentation),
    ("203.0.113.1", AddressClass::Documentation),
    ("255.255.255.255", AddressClass::Broadcast),
    ("224.0.0.1", AddressClass::Multicast),
    ("192.0.0.1", AddressClass::Reserved),
    ("240.0.0.1", AddressClass::Reserved),
    ("::", AddressClass::Unspecified),
    ("::1", AddressClass::Loopback),
    ("fc00::1", AddressClass::UniqueLocal),
    ("fd12::1", AddressClass::UniqueLocal),
    ("fd12:3456::1", AddressClass::UniqueLocal),
    ("fe80::1", AddressClass::LinkLocal),
    ("ff02::1", AddressClass::Multicast),
    ("2001:db8::1", AddressClass::Documentation),
    ("fec0::1", AddressClass::UniqueLocal),
    ("feff::1", AddressClass::UniqueLocal),
    // 6to4 around a loopback, a private and a routable address.
    ("2002:7f00:1::1", AddressClass::Reserved),
    ("2002:c0a8:101::1", AddressClass::Reserved),
    ("2002:808:808::1", AddressClass::Reserved),
    // Teredo.
    (
        "2001:0:4136:e378:8000:63bf:3fff:fdd2",
        AddressClass::Reserved,
    ),
    // IPv4-translated, and unicast space nobody has been given.
    ("::ffff:0:7f00:1", AddressClass::Reserved),
    ("4000::1", AddressClass::Reserved),
];

const ROUTABLE: &[&str] = &[
    "1.1.1.1",
    "8.8.8.8",
    "93.184.216.34",
    "172.32.0.1",
    "100.63.255.255",
    "100.128.0.1",
    "2606:4700:4700::1111",
    // Next to the Teredo prefix.
    "2001:4860:4860::8888",
];

/// Hands out a scripted answer per lookup, so resolution can change between
/// two calls without a network.
struct ScriptedResolver {
    answers: Mutex<VecDeque<Vec<IpAddr>>>,
}

impl ScriptedResolver {
    fn new(answers: impl IntoIterator<Item = Vec<IpAddr>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into_iter().collect()),
        })
    }
}

#[async_trait]
impl HostResolver for ScriptedResolver {
    async fn lookup(&self, _host: &str, _port: u16) -> Result<Vec<IpAddr>, GuardError> {
        Ok(self
            .answers
            .lock()
            .expect("resolver lock")
            .pop_front()
            .unwrap_or_default())
    }
}

struct FailingResolver;

#[async_trait]
impl HostResolver for FailingResolver {
    async fn lookup(&self, _host: &str, _port: u16) -> Result<Vec<IpAddr>, GuardError> {
        Err(GuardError::ResolutionFailed)
    }
}

fn guard_resolving(answers: impl IntoIterator<Item = Vec<IpAddr>>) -> NetGuard {
    NetGuard::strict().with_resolver(ScriptedResolver::new(answers))
}

#[test]
fn every_special_purpose_range_is_classified_and_refused_by_default() {
    let guard = NetGuard::strict();
    for (address, expected) in BLOCKED {
        let address = ip(address);
        assert_eq!(
            classify(address),
            *expected,
            "{address} must be classified as {expected}"
        );
        assert_eq!(
            guard.validate_address(address),
            Err(GuardError::BlockedAddress { class: *expected }),
            "{address} must be refused"
        );
    }
    for address in ROUTABLE {
        let address = ip(address);
        assert_eq!(classify(address), AddressClass::Global, "{address}");
        assert_eq!(guard.validate_address(address), Ok(()));
    }
}

#[test]
fn ipv4_mapped_nat64_and_compatible_forms_cannot_smuggle_a_blocked_address() {
    let cases: &[(&str, AddressClass)] = &[
        // IPv4-mapped.
        ("::ffff:127.0.0.1", AddressClass::Loopback),
        ("::ffff:169.254.169.254", AddressClass::LinkLocal),
        ("::ffff:10.0.0.1", AddressClass::Private),
        // NAT64: the embedded destination decides, and a NAT64 wrapper around
        // a routable address is refused as reserved infrastructure.
        ("64:ff9b::7f00:1", AddressClass::Loopback),
        ("64:ff9b::a9fe:a9fe", AddressClass::LinkLocal),
        ("64:ff9b::101:101", AddressClass::Reserved),
        // Deprecated IPv4-compatible form.
        ("::127.0.0.1", AddressClass::Loopback),
    ];
    let guard = NetGuard::strict();
    for (address, expected) in cases {
        assert_eq!(classify(ip(address)), *expected, "{address}");
        assert!(guard.validate_address(ip(address)).is_err(), "{address}");
    }
}

#[test]
fn the_lan_opt_in_allows_private_ranges_but_never_reserved_space() {
    let guard = NetGuard::new(GuardPolicy::strict().with_private_networks());
    for address in [
        "127.0.0.1",
        "10.0.0.5",
        "192.168.1.1",
        "172.16.3.4",
        "169.254.169.254",
        "100.64.0.1",
        "fe80::1",
        "fc00::1",
        "::1",
    ] {
        assert!(
            guard.validate_address(ip(address)).is_ok(),
            "the LAN opt-in must reach {address}"
        );
    }
    // Refused even under the opt-in.
    for (address, class) in [
        ("0.0.0.0", AddressClass::Unspecified),
        ("224.0.0.1", AddressClass::Multicast),
        ("255.255.255.255", AddressClass::Broadcast),
        ("240.0.0.1", AddressClass::Reserved),
        ("192.0.0.1", AddressClass::Reserved),
        ("192.0.2.1", AddressClass::Documentation),
        ("198.18.0.1", AddressClass::Benchmarking),
        ("2001:db8::1", AddressClass::Documentation),
        ("ff02::1", AddressClass::Multicast),
    ] {
        assert_eq!(
            guard.validate_address(ip(address)),
            Err(GuardError::BlockedAddress { class }),
            "{address} must be refused even with the LAN opt-in"
        );
    }
}

#[tokio::test]
async fn the_scheme_allow_list_is_https_only_by_default() {
    let guard = NetGuard::strict();
    for raw in [
        "http://example.com/hook",
        "file:///etc/shadow",
        "gopher://example.com",
        "ftp://example.com",
    ] {
        assert!(
            matches!(guard.validate_url(raw), Err(GuardError::Scheme { .. })),
            "{raw} must be refused by the scheme allow-list"
        );
    }
    assert!(guard.validate_url("https://example.com/hook").is_ok());
    assert_eq!(guard.validate_url("not a url"), Err(GuardError::Malformed));

    // Plaintext is a named opt-in, never the default.
    let opted_in = NetGuard::new(GuardPolicy::strict().with_plaintext_http());
    assert!(opted_in.validate_url("http://example.com").is_ok());
    assert!(matches!(
        opted_in.validate_url("ftp://example.com"),
        Err(GuardError::Scheme { .. })
    ));
    assert!(SchemeAllowList::default().allows("https"));
    assert!(!SchemeAllowList::default().allows("http"));
}

#[tokio::test]
async fn ip_literal_urls_are_classified_at_the_first_gate() {
    let guard = NetGuard::strict();
    for (raw, class) in [
        ("https://127.0.0.1/hook", AddressClass::Loopback),
        ("https://[::1]:8443/hook", AddressClass::Loopback),
        (
            "https://169.254.169.254/latest/meta-data",
            AddressClass::LinkLocal,
        ),
        ("https://10.0.0.1/", AddressClass::Private),
        ("https://[::ffff:127.0.0.1]/", AddressClass::Loopback),
    ] {
        assert_eq!(
            guard.validate_url(raw).map(|_| ()),
            Err(GuardError::BlockedAddress { class }),
            "{raw}"
        );
    }
}

#[test]
fn credentials_embedded_in_a_url_are_refused() {
    assert_eq!(
        NetGuard::strict().validate_url("https://user:pw@example.com"),
        Err(GuardError::Credentials)
    );
}

#[test]
fn safe_url_never_renders_userinfo_or_the_query_string() {
    let guard = NetGuard::new(GuardPolicy::strict().with_plaintext_http());
    let url = guard
        .validate_url("http://example.com:8080/health?token=hunter2&x=1")
        .expect("valid");
    assert_eq!(url.redacted(), "http://example.com:8080/health");
    assert!(!url.to_string().contains("hunter2"));
    assert!(!format!("{url:?}").contains("hunter2"));
    // The caller still gets the full URL to actually request.
    assert!(url.as_request_url().as_str().contains("token=hunter2"));
    assert_eq!(url.host(), "example.com");
    assert_eq!(url.port(), Some(8080));
    assert_eq!(url.scheme(), "http");
}

#[tokio::test]
async fn dns_answers_are_re_validated_after_resolution() {
    // A hostname passes gate one precisely because it is not yet an address;
    // gate two is what refuses it.
    let guard = guard_resolving([vec![ip("93.184.216.34"), ip("127.0.0.1")]]);
    assert!(guard.validate_host("internal.example.com").is_ok());
    assert_eq!(
        guard.check_url("https://internal.example.com/hook").await,
        Err(GuardError::BlockedAddress {
            class: AddressClass::Loopback
        }),
        "one blocked answer must refuse the whole destination"
    );
}

#[tokio::test]
async fn a_rebinding_answer_between_check_and_send_is_refused() {
    // First answer is routable (the save-time check), second is loopback (the
    // pre-send re-check). Validating only on save would send to loopback.
    let guard = guard_resolving([vec![ip("93.184.216.34")], vec![ip("127.0.0.1")]]);
    let saved = guard
        .check_url("https://rebind.example.com/hook")
        .await
        .expect("the first answer is routable");
    assert_eq!(
        saved.pinned(),
        SocketAddr::new(ip("93.184.216.34"), 443),
        "the connection is pinned to the address that was checked"
    );
    assert_eq!(saved.addresses(), [ip("93.184.216.34")]);

    assert_eq!(
        guard.check_url("https://rebind.example.com/hook").await,
        Err(GuardError::BlockedAddress {
            class: AddressClass::Loopback
        }),
        "the pre-send check must catch a rebound answer"
    );
}

#[tokio::test]
async fn a_redirect_hop_is_re_validated_and_re_pinned() {
    let guard = NetGuard::new(GuardPolicy::service_check().with_private_networks())
        .with_resolver(ScriptedResolver::new([vec![ip("192.168.1.10")]]));
    // The first hop is reachable under the LAN opt-in.
    let first = guard
        .validate_url("https://intranet.example.com/start")
        .expect("gate one");
    let checked = guard.check_safe_url(&first).await.expect("gate two");
    assert_eq!(checked.pinned(), SocketAddr::new(ip("192.168.1.10"), 443));
    assert_eq!(
        checked.url().map(|url| url.redacted()).as_deref(),
        Some("https://intranet.example.com/start")
    );

    // A redirect pointing into reserved space is refused at gate one, even
    // though this guard has the LAN opt-in.
    assert_eq!(
        guard
            .validate_url("https://240.0.0.1/latest/meta-data")
            .map(|_| ()),
        Err(GuardError::BlockedAddress {
            class: AddressClass::Reserved
        })
    );
}

#[tokio::test]
async fn a_bare_host_destination_is_validated_like_a_url() {
    // SMTP channels have no URL: host and port go through the same gates.
    let guard = NetGuard::strict();
    assert_eq!(
        guard.check_host("127.0.0.1", 587).await.map(|_| ()),
        Err(GuardError::BlockedAddress {
            class: AddressClass::Loopback
        })
    );
    assert_eq!(
        guard.check_host("", 587).await.map(|_| ()),
        Err(GuardError::MissingHost)
    );
    assert_eq!(
        guard_resolving([vec![ip("10.0.0.25")]])
            .check_host("mail.internal", 25)
            .await
            .map(|_| ()),
        Err(GuardError::BlockedAddress {
            class: AddressClass::Private
        }),
        "an SMTP host that resolves inward is refused after resolution"
    );

    let checked = guard_resolving([vec![ip("93.184.216.34")]])
        .check_host("mail.example.com", 587)
        .await
        .expect("a routable mail host is accepted");
    assert_eq!(checked.host(), "mail.example.com");
    assert_eq!(checked.port(), 587);
    assert_eq!(checked.pinned(), SocketAddr::new(ip("93.184.216.34"), 587));
}

#[tokio::test]
async fn an_unresolvable_host_fails_closed() {
    assert_eq!(
        guard_resolving([vec![]])
            .check_url("https://nowhere.example.com")
            .await,
        Err(GuardError::Unresolvable)
    );
    assert_eq!(
        NetGuard::strict()
            .with_resolver(Arc::new(FailingResolver))
            .check_url("https://nowhere.example.com")
            .await,
        Err(GuardError::ResolutionFailed)
    );
}

#[tokio::test]
async fn rejection_messages_never_echo_the_destination() {
    // For a webhook channel the URL is the secret, and these strings reach
    // `actions_log` and Read-tier callers (finding F1).
    let guard = NetGuard::strict();
    let rendered = guard
        .check_url("https://127.0.0.1/services/T000/B000/XXXXSECRETXXXX")
        .await
        .unwrap_err()
        .to_string();
    assert!(!rendered.contains("XXXXSECRETXXXX"), "{rendered}");
    assert!(!rendered.contains("127.0.0.1"), "{rendered}");

    let resolved = guard_resolving([vec![ip("10.1.2.3")]])
        .check_url("https://intranet.example.com/hook?token=hunter2")
        .await
        .unwrap_err()
        .to_string();
    assert!(!resolved.contains("hunter2"), "{resolved}");
    assert!(!resolved.contains("10.1.2.3"), "{resolved}");
    assert!(!resolved.contains("intranet.example.com"), "{resolved}");
}

#[test]
fn each_caller_policy_keeps_its_own_redirect_cap_and_timeouts() {
    // Alert channels: no redirect may be followed, because the notifier
    // client cannot re-validate a hop.
    let alerts = GuardPolicy::strict();
    assert_eq!(alerts.max_redirects(), 0);
    assert_eq!(alerts.timeout(), Duration::from_secs(15));
    assert_eq!(alerts.connect_timeout(), Some(Duration::from_secs(5)));
    assert_eq!(alerts.schemes(), SchemeAllowList::HttpsOnly);
    assert!(!alerts.allows_private_networks());
    assert_eq!(
        GuardPolicy::default(),
        alerts,
        "the default is the strict one"
    );

    // Service checks: bounded redirects, each one re-validated by the
    // executor, and the target's own validated timeout.
    let checks = GuardPolicy::service_check();
    assert_eq!(checks.max_redirects(), MAX_CHECK_REDIRECTS);
    assert_eq!(checks.max_body_bytes(), MAX_BODY_BYTES);
    assert_eq!(checks.schemes(), SchemeAllowList::HttpsOnly);
    assert!(!checks.allows_private_networks());
    assert_eq!(
        checks.with_timeout_ms(2_000).expect("in range").timeout(),
        Duration::from_secs(2)
    );
    assert!(checks.with_timeout_ms(0).is_err());
}

#[test]
fn volume_bounds_are_refused_rather_than_silently_clamped() {
    assert!(validate_interval_secs(60).is_ok());
    assert!(validate_interval_secs(MIN_INTERVAL_SECS).is_ok());
    for value in [0, 1, MIN_INTERVAL_SECS - 1, MAX_INTERVAL_SECS + 1, u32::MAX] {
        assert!(matches!(
            validate_interval_secs(value),
            Err(GuardError::OutOfRange {
                field: "interval_secs",
                ..
            })
        ));
    }
    assert!(validate_timeout_ms(1_000).is_ok());
    for value in [0, 99, MAX_TIMEOUT_MS + 1, u32::MAX] {
        assert!(validate_timeout_ms(value).is_err());
    }
    assert!(validate_condition_count(1).is_ok());
    assert!(validate_condition_count(MAX_CONDITIONS).is_ok());
    assert!(validate_condition_count(0).is_err());
    assert!(validate_condition_count(MAX_CONDITIONS + 1).is_err());
}

#[tokio::test]
async fn the_system_resolver_refuses_a_name_that_resolves_into_a_blocked_range() {
    // `localhost` is the one name guaranteed to resolve into a blocked range
    // on every platform, so it stands in for a rebinding answer against the
    // real resolver.
    let guard = NetGuard::strict();
    assert_eq!(
        guard.check_url("https://localhost/hook").await,
        Err(GuardError::BlockedAddress {
            class: AddressClass::Loopback
        })
    );
    assert_eq!(
        guard.check_host("localhost", 587).await.map(|_| ()),
        Err(GuardError::BlockedAddress {
            class: AddressClass::Loopback
        })
    );
}

/// The loopback opt-in goes by where the packet ends up, not by the class: a
/// wrapped loopback address leaves for a gateway.
#[test]
fn the_this_computer_opt_in_allows_loopback_and_nothing_else() {
    let guard = NetGuard::new(GuardPolicy::strict().with_this_computer());
    for address in ["127.0.0.1", "127.8.9.10", "::1", "::ffff:127.0.0.1"] {
        assert!(guard.validate_address(ip(address)).is_ok(), "{address}");
    }
    for (address, class) in BLOCKED {
        if *class != AddressClass::Loopback {
            assert!(guard.validate_address(ip(address)).is_err(), "{address}");
        }
    }
    for address in ["64:ff9b::7f00:1", "64:ff9b:1::7f00:1", "::127.0.0.1"] {
        assert!(guard.validate_address(ip(address)).is_err(), "{address}");
    }
}

#[tokio::test]
async fn a_checked_destination_tells_this_computer_from_the_rest() {
    let policy = GuardPolicy::strict().with_private_networks();
    for (answer, this_computer, public) in [
        (vec!["127.0.0.1", "::1"], true, false),
        (vec!["127.0.0.1", "192.168.1.9"], false, false),
        (vec!["1.1.1.1", "192.168.1.9"], false, false),
        (vec!["1.1.1.1", "2606:4700:4700::1111"], false, true),
    ] {
        let answer: Vec<IpAddr> = answer.into_iter().map(ip).collect();
        let checked = guard_resolving([answer.clone()])
            .with_policy(policy)
            .check_host("mail.example.com", 25)
            .await
            .expect("allowed");
        assert_eq!(checked.is_this_computer(), this_computer, "{answer:?}");
        assert_eq!(checked.is_public(), public, "{answer:?}");
        assert_eq!(checked.socket_addresses().len(), answer.len());
    }
}
