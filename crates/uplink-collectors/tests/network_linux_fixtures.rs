//! Kernel-independent tests for the Linux network collector:
//! cgroup/unit parsing, /proc parsing, /proc/net and sock_diag decoding,
//! DNS/varlink parsing, BTF offsets, source selection, poll diffing and the
//! attribution engine. Fixtures: `tests/fixtures/network/linux/`.
//!
//! `capture_live_fixtures` (ignored) regenerates the captured /proc/net and
//! sock_diag fixtures on a live kernel (`docker/ebpf-build/run.sh capture-fixtures`).
#![allow(clippy::unwrap_used)]
#![cfg(target_os = "linux")]

use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use uplink_collectors::network::common::{DnsObservation, FlowActivity, FlowEvent, FlowKey};
use uplink_collectors::network::linux::backend::health_from;
use uplink_collectors::network::linux::cgroup::{
    identity_unit, looks_containerized, unit_from_path, CgroupInfo, CgroupResolver,
};
use uplink_collectors::network::linux::dns::resolved::{parse_monitor_message, MonitorMessage};
use uplink_collectors::network::linux::dns::wire::{
    base64_decode, parse_dns_response, read_name, run_cbpf, udp_dns_packet, DNS_FILTER,
};
use uplink_collectors::network::linux::ebpf::btf::{resolve_offsets, Btf};
use uplink_collectors::network::linux::ebpf::maps::{
    infer_direction, parse_port_range, FlowTable, RawFlowKey, RawFlowValue, AF_INET, AF_INET6,
    DIR_INBOUND, DIR_UNKNOWN, IPPROTO_TCP, IPPROTO_UDP,
};
use uplink_collectors::network::linux::ebpf::{attach_summary, AttachMode, HookReport};
use uplink_collectors::network::linux::engine::{LiveClock, NetworkEngine};
use uplink_collectors::network::linux::identity::{build_app, ResolvedApp};
use uplink_collectors::network::linux::probe::{
    detect_container, DnsBackend, EnvProbe, FlowBackend, KernelVersion, Lockdown, SourcePlan,
};
use uplink_collectors::network::linux::procfs::{
    parse_cap_eff, parse_cgroup_v2_path, parse_effective_uid, parse_socket_link,
    parse_stat_start_time,
};
use uplink_collectors::network::linux::sockets::proc_net::{parse_hex_endpoint, parse_proc_net};
use uplink_collectors::network::linux::sockets::sock_diag::{
    build_request, parse_messages, parse_tcp_info_bytes, DumpItem, IPPROTO_TCP as DIAG_TCP,
};
use uplink_collectors::network::linux::sockets::{SocketRecord, SocketTracker, TCP_LISTEN};
use uplink_core::collector::{CollectorHealth, PrivilegeMode};
use uplink_core::identity::{AppIdentity, ProcessKey};
use uplink_proto::network::{
    ActivityEvent, BandwidthThreshold, CollectionMode, Direction, HostSource, NetworkCapabilities,
    NetworkSettings, ThresholdSource, Transport,
};

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/network/linux")
        .join(rel)
}

fn fixture(rel: &str) -> String {
    fs::read_to_string(fixture_path(rel)).unwrap_or_else(|e| panic!("fixture {rel}: {e}"))
}

fn hex_fixture(rel: &str) -> Vec<u8> {
    fixture(rel)
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .flat_map(|l| {
            l.split_ascii_whitespace()
                .map(|b| u8::from_str_radix(b, 16).unwrap())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn none_if_dash(s: &str) -> Option<String> {
    (s != "-").then(|| s.to_string())
}

// ---- cgroup / identity ------------------------------------------------------

#[test]
fn cgroup_paths_map_to_units_and_identity_units() {
    for line in fixture("cgroup/units.txt")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
    {
        let cols: Vec<&str> = line.split('|').collect();
        assert_eq!(cols.len(), 4, "bad fixture line {line}");
        let unit = unit_from_path(cols[0]);
        assert_eq!(unit, none_if_dash(cols[1]), "unit for {}", cols[0]);
        assert_eq!(
            looks_containerized(cols[0]),
            cols[2] == "true",
            "containerized for {}",
            cols[0]
        );
        assert_eq!(
            unit.as_deref().and_then(identity_unit),
            none_if_dash(cols[3]),
            "identity unit for {}",
            cols[0]
        );
        let info = CgroupInfo::from_path(cols[0]);
        assert_eq!(info.unit, unit);
    }
}

#[test]
fn proc_pid_cgroup_uses_unified_line() {
    let path = parse_cgroup_v2_path(&fixture("cgroup/proc_pid_cgroup_hybrid.txt")).unwrap();
    assert_eq!(
        path,
        "/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-firefox-4242.scope"
    );
    assert_eq!(parse_cgroup_v2_path("12:pids:/foo\n"), None);
}

#[test]
fn cgroup_id_resolves_by_directory_inode() {
    let root = std::env::temp_dir().join(format!("uplink-net-linux-cgroup-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let rel = "user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-firefox-4242.scope";
    fs::create_dir_all(root.join(rel)).unwrap();
    fs::create_dir_all(root.join("system.slice/nginx.service")).unwrap();
    let id = fs::metadata(root.join(rel)).unwrap().ino();

    let mut resolver = CgroupResolver::new(&root);
    assert_eq!(
        resolver.resolve(id).as_deref(),
        Some(format!("/{rel}").as_str())
    );
    assert_eq!(resolver.resolve(u64::MAX), None);
    let root_id = fs::metadata(&root).unwrap().ino();
    assert_eq!(resolver.resolve(root_id).as_deref(), Some("/"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn identity_uses_normalized_unit_for_stable_id() {
    let now = uplink_core::time::now();
    let path =
        "/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-firefox-4242.scope";
    let a = build_app(
        4242,
        Some("/usr/lib/firefox/firefox".into()),
        Some("firefox".into()),
        Some(1000),
        Some(CgroupInfo::from_path(path)),
        now,
    );
    let b = build_app(
        5151,
        Some("/usr/lib/firefox/firefox".into()),
        None,
        Some(1000),
        Some(CgroupInfo::from_path(&path.replace("4242", "5151"))),
        now,
    );
    assert_eq!(
        a.identity.id, b.identity.id,
        "per-launch scope suffix must not change the id"
    );
    assert_eq!(
        a.identity.id,
        AppIdentity::derive_id(
            "/usr/lib/firefox/firefox",
            None,
            Some("app-gnome-firefox.scope")
        )
    );
    assert_eq!(
        a.identity.systemd_unit.as_deref(),
        Some("app-gnome-firefox-4242.scope")
    );
    assert_eq!(a.identity.cgroup_path.as_deref(), Some(path));
    assert_eq!(a.app.display_name, "firefox");
    assert_eq!(a.app.pid, Some(4242));

    let exited = build_app(77, None, None, None, None, now);
    assert_eq!(exited.identity.exe_path, "unknown");
    assert_eq!(exited.app.exe_path, None);
}

// ---- procfs -----------------------------------------------------------------

#[test]
fn proc_stat_and_status_fixtures() {
    assert_eq!(
        parse_stat_start_time(&fixture("proc/stat_hostile_comm.txt")),
        Some(1_234_567)
    );
    let agent = fixture("proc/status_agent.txt");
    assert_eq!(parse_cap_eff(&agent), Some(0x0000_00c0_0000_3000));
    assert_eq!(parse_effective_uid(&agent), Some(998));
    let unprivileged = fixture("proc/status_unprivileged.txt");
    assert_eq!(parse_cap_eff(&unprivileged), Some(0));
    assert_eq!(parse_effective_uid(&unprivileged), Some(1000));
    assert_eq!(parse_socket_link("socket:[4026532]"), Some(4_026_532));
    assert_eq!(parse_socket_link("anon_inode:[eventfd]"), None);
    assert_eq!(parse_port_range("32768\t60999\n"), Some((32_768, 60_999)));
}

// ---- probe / source selection -----------------------------------------------

fn capable_probe() -> EnvProbe {
    EnvProbe {
        kernel_release: "6.6.87.2-microsoft-standard-WSL2".into(),
        btf_present: true,
        lockdown: Lockdown::None,
        effective_caps: parse_cap_eff(&fixture("proc/status_agent.txt")).unwrap(),
        euid: 998,
        in_container: false,
        ebpf_object_available: true,
        resolved_monitor_socket: false,
    }
}

fn blockers(probe: &EnvProbe) -> String {
    SourcePlan::select(probe, PrivilegeMode::Privileged)
        .ebpf_blockers
        .join(" | ")
}

#[test]
fn source_selection_prefers_ebpf_when_capable() {
    let plan = SourcePlan::select(&capable_probe(), PrivilegeMode::Privileged);
    assert_eq!(
        plan.flow,
        vec![
            FlowBackend::Ebpf,
            FlowBackend::SockDiag,
            FlowBackend::ProcNet
        ]
    );
    assert!(plan.ebpf_blockers.is_empty());
    assert!(plan.warnings.is_empty());
    assert_eq!(plan.dns, vec![DnsBackend::RawCapture]);
}

#[test]
fn source_selection_reports_each_unavailability_reason() {
    let old = EnvProbe {
        kernel_release: "5.4.0-150-generic".into(),
        ..capable_probe()
    };
    assert!(
        blockers(&old).contains("kernel 5.4.0 is below the 5.8.0 minimum"),
        "{}",
        blockers(&old)
    );

    let untested = EnvProbe {
        kernel_release: "5.10.0-28-amd64".into(),
        ..capable_probe()
    };
    let plan = SourcePlan::select(&untested, PrivilegeMode::Privileged);
    assert_eq!(plan.flow[0], FlowBackend::Ebpf);
    assert!(plan.warnings[0].contains("below 5.15.0"));

    let no_btf = EnvProbe {
        btf_present: false,
        ..capable_probe()
    };
    assert!(blockers(&no_btf).contains("no kernel BTF at /sys/kernel/btf/vmlinux"));

    let locked = EnvProbe {
        lockdown: Lockdown::Confidentiality,
        ..capable_probe()
    };
    assert!(blockers(&locked).contains("lockdown=confidentiality"));
    let integrity = EnvProbe {
        lockdown: Lockdown::Integrity,
        ..capable_probe()
    };
    assert!(blockers(&integrity).is_empty());

    let container = EnvProbe {
        effective_caps: 0,
        in_container: true,
        ..capable_probe()
    };
    let reason = blockers(&container);
    assert!(
        reason.contains("missing CAP_BPF/CAP_PERFMON (running inside a container"),
        "{reason}"
    );
    let plan = SourcePlan::select(&container, PrivilegeMode::Privileged);
    assert_eq!(plan.flow, vec![FlowBackend::SockDiag, FlowBackend::ProcNet]);
    assert!(plan.dns.is_empty());

    let sys_admin_only = EnvProbe {
        effective_caps: 1 << 21,
        ..capable_probe()
    };
    assert!(blockers(&sys_admin_only).is_empty());

    let no_object = EnvProbe {
        ebpf_object_available: false,
        ..capable_probe()
    };
    assert!(blockers(&no_object).contains("eBPF object not available"));

    let garbage = EnvProbe {
        kernel_release: "".into(),
        ..capable_probe()
    };
    assert!(blockers(&garbage).contains("unrecognised kernel release"));

    let degraded = SourcePlan::select(
        &EnvProbe {
            resolved_monitor_socket: true,
            ..capable_probe()
        },
        PrivilegeMode::Degraded,
    );
    assert_eq!(
        degraded.flow,
        vec![FlowBackend::SockDiag, FlowBackend::ProcNet]
    );
    assert_eq!(
        degraded.ebpf_blockers,
        vec!["running unprivileged (agent not connected)".to_string()]
    );
    assert_eq!(
        degraded.dns,
        vec![DnsBackend::ResolvedMonitor, DnsBackend::RawCapture]
    );
}

#[test]
fn probe_parsers() {
    assert_eq!(
        KernelVersion::parse("6.6.87.2-microsoft-standard-WSL2"),
        Some(KernelVersion::new(6, 6, 87))
    );
    assert_eq!(
        KernelVersion::parse("5.15.0-91-generic"),
        Some(KernelVersion::new(5, 15, 0))
    );
    assert_eq!(
        KernelVersion::parse("6.12"),
        Some(KernelVersion::new(6, 12, 0))
    );
    assert_eq!(KernelVersion::parse("rolling"), None);
    assert_eq!(
        Lockdown::parse("[none] integrity confidentiality\n"),
        Lockdown::None
    );
    assert_eq!(
        Lockdown::parse("none integrity [confidentiality]"),
        Lockdown::Confidentiality
    );
    assert_eq!(Lockdown::parse(""), Lockdown::Unknown);
    assert!(detect_container(
        false,
        false,
        "0::/system.slice/docker-abc.scope"
    ));
    assert!(detect_container(true, false, "0::/"));
    assert!(!detect_container(false, false, "0::/init.scope"));
}

#[test]
fn health_follows_capabilities() {
    assert!(
        matches!(health_from(&NetworkCapabilities::unavailable("no BTF"), false), CollectorHealth::Unavailable { reason } if reason == "no BTF")
    );
    let full = NetworkCapabilities {
        mode: CollectionMode::Full,
        byte_counts_available: true,
        all_processes_visible: true,
        dns_names_available: true,
        service_attribution_available: true,
        events_lost: 0,
        degraded_reason: None,
        geoip: Default::default(),
    };
    assert_eq!(health_from(&full, false), CollectorHealth::Healthy);
    let missing_hook = NetworkCapabilities {
        degraded_reason: Some("skb_consume_udp not attached (ENOENT)".into()),
        ..full.clone()
    };
    assert_eq!(
        health_from(&missing_hook, false),
        CollectorHealth::unsupported("skb_consume_udp not attached (ENOENT)")
    );
    let own = NetworkCapabilities {
        mode: CollectionMode::OwnUserSockets,
        degraded_reason: None,
        ..full
    };
    assert!(matches!(
        health_from(&own, false),
        CollectorHealth::Unsupported { .. }
    ));
    assert!(matches!(
        health_from(&own, true),
        CollectorHealth::Degraded { .. }
    ));

    let reports = vec![
        HookReport {
            kernel_fn: "tcp_sendmsg",
            result: Ok(AttachMode::FExit),
        },
        HookReport {
            kernel_fn: "udp_sendmsg",
            result: Ok(AttachMode::KProbe),
        },
        HookReport {
            kernel_fn: "skb_consume_udp",
            result: Err("ENOENT".into()),
        },
    ];
    assert_eq!(
        attach_summary(&reports).unwrap(),
        "skb_consume_udp not attached (ENOENT)"
    );
    assert_eq!(
        attach_summary(&reports[..2]),
        None,
        "a kprobe fallback is a working mode"
    );
}

// ---- /proc/net and sock_diag --------------------------------------------------

#[test]
fn proc_net_hex_endpoints() {
    assert_eq!(
        parse_hex_endpoint("0100007F:1451"),
        Some("127.0.0.1:5201".parse().unwrap())
    );
    assert_eq!(
        parse_hex_endpoint("00000000000000000000000001000000:0035"),
        Some("[::1]:53".parse().unwrap())
    );
    assert_eq!(
        parse_hex_endpoint("0000000000000000FFFF00000100007F:1451"),
        Some("[::ffff:127.0.0.1]:5201".parse().unwrap())
    );
    assert_eq!(parse_hex_endpoint("zz:1"), None);
}

/// `listener_port client_port payload_bytes` written by the capture.
fn captured_expectations() -> (u16, u16, u64) {
    let text = fixture("captured/expected.txt");
    let v: Vec<u64> = text
        .split_ascii_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    (v[0] as u16, v[1] as u16, v[2])
}

#[test]
fn proc_net_captured_tables_decode() {
    let (listener, client, _) = captured_expectations();
    // IPv4 client socket lives in /proc/net/tcp (extra trailing columns ignored).
    let tcp = parse_proc_net(&fixture("captured/proc_net_tcp.txt"), Transport::Tcp);
    let conn = tcp
        .iter()
        .find(|r| r.local.port() == client)
        .expect("client socket");
    assert_eq!(
        conn.remote,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), listener)
    );
    assert!(conn.is_flow() && conn.inode > 0 && conn.bytes_acked.is_none());
    // The dual-stack listener and its accepted (v4-mapped) peer live in tcp6.
    let tcp6 = parse_proc_net(&fixture("captured/proc_net_tcp6.txt"), Transport::Tcp);
    assert!(
        tcp6.iter()
            .any(|r| r.local.port() == listener && r.state == TCP_LISTEN),
        "{tcp6:?}"
    );
    assert!(tcp6
        .iter()
        .any(|r| r.local.ip() == IpAddr::V6(Ipv6Addr::LOCALHOST) && r.state == TCP_LISTEN));
    let accepted = tcp6
        .iter()
        .find(|r| r.local.port() == listener && r.remote.port() == client)
        .expect("accepted socket");
    assert_eq!(
        accepted.remote.ip(),
        IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped())
    );
    let udp = parse_proc_net(&fixture("captured/proc_net_udp.txt"), Transport::Udp);
    assert!(udp.iter().any(|r| r.remote.port() == 53_535), "{udp:?}");
}

#[test]
fn sock_diag_captured_dumps_decode() {
    let (listener, client, payload) = captured_expectations();
    let mut records = Vec::new();
    let mut done = false;
    for file in ["captured/sock_diag_tcp4.bin", "captured/sock_diag_tcp6.bin"] {
        let bytes = fs::read(fixture_path(file)).unwrap();
        for item in parse_messages(&bytes, DIAG_TCP).unwrap() {
            match item {
                DumpItem::Socket(r) => records.push(r),
                DumpItem::Done => done = true,
                DumpItem::Error(code) => panic!("error {code}"),
            }
        }
    }
    assert!(done);
    // Kernel tcpi_bytes_acked / tcpi_bytes_received include the SYN's
    // sequence number (+1) on top of the payload.
    let sender = records
        .iter()
        .find(|r| r.local.port() == client)
        .expect("client socket");
    assert!(
        matches!(sender.bytes_acked, Some(b) if b == payload || b == payload + 1),
        "{sender:?}"
    );
    let receiver = records
        .iter()
        .find(|r| r.local.port() == listener && r.remote.port() == client)
        .expect("accepted socket");
    assert!(
        matches!(receiver.bytes_received, Some(b) if b == payload || b == payload + 1),
        "{receiver:?}"
    );
    assert!(
        matches!(receiver.local.ip(), IpAddr::V6(_)),
        "accepted socket reported by the AF_INET6 dump"
    );
    assert!(records
        .iter()
        .any(|r| r.local.port() == listener && r.state == TCP_LISTEN));
    // The v6 dual-stack listener's accepted peer shows up only in the AF_INET6 dump.
    assert!(records
        .iter()
        .any(|r| r.local.ip().is_loopback() && matches!(r.local.ip(), IpAddr::V6(_))));
}

#[test]
fn sock_diag_request_and_short_tcp_info() {
    let req = build_request(10, 6, 7);
    assert_eq!(req.len(), 72);
    assert_eq!(u32::from_ne_bytes(req[0..4].try_into().unwrap()), 72);
    assert_eq!(u16::from_ne_bytes(req[4..6].try_into().unwrap()), 20);
    assert_eq!(u16::from_ne_bytes(req[6..8].try_into().unwrap()), 0x301);
    assert_eq!(&req[16..20], &[10, 6, 2, 0]);
    assert_eq!(parse_tcp_info_bytes(&[0u8; 104]), (None, None));
    let mut info = vec![0u8; 232];
    info[120..128].copy_from_slice(&11u64.to_ne_bytes());
    info[128..136].copy_from_slice(&22u64.to_ne_bytes());
    assert_eq!(parse_tcp_info_bytes(&info), (Some(11), Some(22)));
    assert!(parse_messages(&[0xFF; 20], 6).is_err());
}

// ---- DNS --------------------------------------------------------------------

#[test]
fn dns_responses_decode() {
    let a = parse_dns_response(&hex_fixture("dns/www_example_com_cname_a.hex")).unwrap();
    assert_eq!(a.query, "www.example.com");
    assert_eq!(
        a.answers,
        vec![
            IpAddr::from([93, 184, 215, 14]),
            IpAddr::from([96, 7, 128, 198])
        ]
    );
    assert_eq!(a.ttl_secs, 60);
    let aaaa = parse_dns_response(&hex_fixture("dns/ipv6_example_aaaa.hex")).unwrap();
    assert_eq!(aaaa.query, "ipv6.example");
    assert_eq!(aaaa.answers, vec!["2001:db8::1".parse::<IpAddr>().unwrap()]);
    assert_eq!(aaaa.ttl_secs, 120);

    let mut query = hex_fixture("dns/www_example_com_cname_a.hex");
    query[2] &= 0x7F; // clear QR: a query, not a response
    assert_eq!(parse_dns_response(&query), None);
    let full = hex_fixture("dns/www_example_com_cname_a.hex");
    assert_eq!(parse_dns_response(&full[..full.len() - 3]), None);
    // Self-referencing compression pointer must terminate.
    let looped = [
        0u8, 0, 0x81, 0x80, 0, 1, 0, 0, 0, 0, 0, 0, 0xC0, 12, 0, 1, 0, 1,
    ];
    assert_eq!(read_name(&looped, 12), None);
}

fn ipv4_udp(src_port: u16, dst_port: u16, payload: &[u8], frag: u16, proto: u8) -> Vec<u8> {
    let total = 20 + 8 + payload.len();
    let mut p = vec![
        0x45,
        0,
        (total >> 8) as u8,
        total as u8,
        0,
        0,
        (frag >> 8) as u8,
        frag as u8,
        64,
        proto,
        0,
        0,
        127,
        0,
        0,
        11,
        127,
        0,
        0,
        1,
    ];
    p.extend_from_slice(&src_port.to_be_bytes());
    p.extend_from_slice(&dst_port.to_be_bytes());
    p.extend_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
    p.extend_from_slice(&[0, 0]);
    p.extend_from_slice(payload);
    p
}

fn ipv6_udp(src_port: u16, payload: &[u8]) -> Vec<u8> {
    let len = (8 + payload.len()) as u16;
    let mut p = vec![0x60, 0, 0, 0];
    p.extend_from_slice(&len.to_be_bytes());
    p.extend_from_slice(&[17, 64]);
    p.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
    p.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
    p.extend_from_slice(&src_port.to_be_bytes());
    p.extend_from_slice(&40000u16.to_be_bytes());
    p.extend_from_slice(&len.to_be_bytes());
    p.extend_from_slice(&[0, 0]);
    p.extend_from_slice(payload);
    p
}

#[test]
fn raw_capture_filter_and_payload_extraction() {
    let dns = hex_fixture("dns/www_example_com_cname_a.hex");
    let v4 = ipv4_udp(53, 40000, &dns, 0x4000, 17); // DF set, not a fragment
    assert_eq!(run_cbpf(&DNS_FILTER, &v4), 0xFFFF);
    assert_eq!(udp_dns_packet(&v4).unwrap().payload, dns.as_slice());
    let v6 = ipv6_udp(53, &dns);
    assert_eq!(run_cbpf(&DNS_FILTER, &v6), 0xFFFF);
    assert_eq!(
        parse_dns_response(udp_dns_packet(&v6).unwrap().payload)
            .unwrap()
            .query,
        "www.example.com"
    );

    let outgoing_query = ipv4_udp(40000, 53, &dns, 0, 17);
    assert_eq!(run_cbpf(&DNS_FILTER, &outgoing_query), 0xFFFF);
    assert_eq!(
        udp_dns_packet(&outgoing_query).unwrap().destination.port(),
        53
    );
    let other_port = ipv4_udp(40000, 5353, &dns, 0, 17);
    assert_eq!(run_cbpf(&DNS_FILTER, &other_port), 0);
    assert_eq!(udp_dns_packet(&other_port), None);
    let tcp = ipv4_udp(53, 40000, &dns, 0, 6);
    assert_eq!(run_cbpf(&DNS_FILTER, &tcp), 0);
    let fragment = ipv4_udp(53, 40000, &dns, 0x0010, 17);
    assert_eq!(run_cbpf(&DNS_FILTER, &fragment), 0);
    assert_eq!(run_cbpf(&DNS_FILTER, &[0x45]), 0);
}

#[test]
fn raw_capture_dedupes_repeat_sightings() {
    use std::time::{Duration, Instant};
    use uplink_collectors::network::linux::dns::capture::ResponseDeduper;
    let dns = hex_fixture("dns/www_example_com_cname_a.hex");
    let mut dedupe = ResponseDeduper::default();
    let t0 = Instant::now();
    assert!(!dedupe.is_duplicate(&dns, t0));
    assert!(
        dedupe.is_duplicate(&dns, t0 + Duration::from_millis(1)),
        "second tap copy"
    );
    assert!(!dedupe.is_duplicate(&hex_fixture("dns/ipv6_example_aaaa.hex"), t0));
    assert!(
        !dedupe.is_duplicate(&dns, t0 + Duration::from_secs(3)),
        "later genuine repeat"
    );
}

#[test]
fn resolved_monitor_stream_decodes() {
    let messages: Vec<MonitorMessage> = fixture("resolved/monitor_stream.jsonl")
        .lines()
        .map(|line| parse_monitor_message(line, 1_000))
        .collect();
    assert_eq!(messages[0], MonitorMessage::Ready);
    assert_eq!(
        messages[1],
        MonitorMessage::Observation(DnsObservation {
            pid: None,
            query: "example.com".into(),
            answers: vec![IpAddr::from([93, 184, 215, 14])],
            ttl_secs: 300,
            ts_unix_ms: 1_000,
        })
    );
    assert_eq!(messages[2], MonitorMessage::Ignored);
    match &messages[3] {
        MonitorMessage::Observation(o) => {
            assert_eq!(o.answers, vec!["2001:db8::1".parse::<IpAddr>().unwrap()]);
            assert_eq!(o.ttl_secs, 120);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        messages[4],
        MonitorMessage::Error("io.systemd.System".into())
    );
    assert!(matches!(
        parse_monitor_message("{not json", 0),
        MonitorMessage::Error(_)
    ));
    assert_eq!(base64_decode("aGVsbG8="), Some(b"hello".to_vec()));
    assert_eq!(base64_decode("a$"), None);
}

/// An IPv4 DNS datagram between `client` (port 40000) and `resolver`.
fn dns_datagram(client: [u8; 4], resolver: [u8; 4], msg: &[u8], reply: bool) -> Vec<u8> {
    let (src_port, dst_port, src, dst) = if reply {
        (53, 40000, resolver, client)
    } else {
        (40000, 53, client, resolver)
    };
    let mut packet = ipv4_udp(src_port, dst_port, msg, 0, 17);
    packet[12..16].copy_from_slice(&src);
    packet[16..20].copy_from_slice(&dst);
    packet
}

#[test]
fn unsolicited_dns_replies_are_ignored() {
    use std::time::{Duration, Instant};
    use uplink_collectors::network::linux::dns::matcher::{parse_resolv_conf, ReplyMatcher};

    let resolvers = parse_resolv_conf(
        "# comment\nsearch lan\nnameserver 192.0.2.53\nnameserver ::ffff:192.0.2.54\nnameserver fe80::1%eth0\n",
    )
    .collect::<std::collections::HashSet<_>>();
    assert!(resolvers.contains(&IpAddr::from([192, 0, 2, 54])));
    assert!(resolvers.contains(&"fe80::1".parse().unwrap()));

    let answer = hex_fixture("dns/www_example_com_cname_a.hex");
    let mut question = answer.clone();
    question[2] &= 0x7F;
    // Randomised case in the query still matches.
    question[13] = question[13].to_ascii_uppercase();
    let (host, resolver) = ([192, 0, 2, 10], [192, 0, 2, 53]);
    let stranger = [203, 0, 113, 9];
    let reply = dns_datagram(host, resolver, &answer, true);
    let reply = udp_dns_packet(&reply).unwrap();
    let query = dns_datagram(host, resolver, &question, false);
    let query = udp_dns_packet(&query).unwrap();

    let started = Instant::now();
    let later = started + ReplyMatcher::STARTUP_GRACE;
    let mut matcher = ReplyMatcher::new(resolvers, started);
    assert!(!matcher.accepts(&reply, later), "nothing was asked");

    matcher.query(&query, later);
    let mut other_id = answer.clone();
    other_id[1] ^= 1;
    let other_id = dns_datagram(host, resolver, &other_id, true);
    assert!(!matcher.accepts(&udp_dns_packet(&other_id).unwrap(), later));
    assert!(matcher.accepts(&reply, later));
    assert!(!matcher.accepts(&reply, later), "one reply per query");

    // Asked, but not of a configured resolver.
    let to_stranger = dns_datagram(host, stranger, &question, false);
    matcher.query(&udp_dns_packet(&to_stranger).unwrap(), later);
    let from_stranger = dns_datagram(host, stranger, &answer, true);
    assert!(!matcher.accepts(&udp_dns_packet(&from_stranger).unwrap(), later));

    // A local stub needs no configuration.
    let stub = [127, 0, 0, 53];
    let to_stub = dns_datagram([127, 0, 0, 1], stub, &question, false);
    matcher.query(&udp_dns_packet(&to_stub).unwrap(), later);
    let from_stub = dns_datagram([127, 0, 0, 1], stub, &answer, true);
    assert!(matcher.accepts(&udp_dns_packet(&from_stub).unwrap(), later));

    matcher.query(&query, later);
    assert!(!matcher.accepts(&reply, later + Duration::from_secs(31)));

    // Queries sent before the capture started are answered early on.
    let mut fresh = ReplyMatcher::new([IpAddr::from(resolver)].into(), started);
    assert!(fresh.accepts(&reply, started + Duration::from_secs(1)));

    for id in 0..u16::try_from(ReplyMatcher::CAPACITY + 10).unwrap() {
        let mut question = question.clone();
        question[..2].copy_from_slice(&id.to_be_bytes());
        let query = dns_datagram(host, resolver, &question, false);
        matcher.query(&udp_dns_packet(&query).unwrap(), later);
    }
    assert!(matcher.outstanding() <= ReplyMatcher::CAPACITY);
}

#[test]
fn dns_names_lose_control_and_direction_characters() {
    let mut msg = vec![0, 1, 0x81, 0x80, 0, 1, 0, 0, 0, 0, 0, 0];
    let label = "a\u{202e}b\n\u{7}c".as_bytes();
    msg.push(u8::try_from(label.len()).unwrap());
    msg.extend_from_slice(label);
    msg.extend_from_slice(&[0, 0, 1, 0, 1]);
    assert_eq!(read_name(&msg, 12).unwrap().0, "abc");
}

// ---- BTF --------------------------------------------------------------------

struct BtfBuilder {
    types: Vec<u8>,
    strings: Vec<u8>,
}

impl BtfBuilder {
    fn new() -> Self {
        Self {
            types: Vec::new(),
            strings: vec![0],
        }
    }
    fn s(&mut self, s: &str) -> u32 {
        if s.is_empty() {
            return 0;
        }
        let off = self.strings.len() as u32;
        self.strings.extend_from_slice(s.as_bytes());
        self.strings.push(0);
        off
    }
    fn u32(&mut self, v: u32) {
        self.types.extend_from_slice(&v.to_le_bytes());
    }
    fn ty(&mut self, name: &str, kind: u32, vlen: u32, kind_flag: bool, size_or_type: u32) {
        let name = self.s(name);
        self.u32(name);
        self.u32((u32::from(kind_flag) << 31) | (kind << 24) | vlen);
        self.u32(size_or_type);
    }
    fn member(&mut self, name: &str, type_id: u32, offset: u32) {
        let name = self.s(name);
        self.u32(name);
        self.u32(type_id);
        self.u32(offset);
    }
    fn finish(self) -> Vec<u8> {
        let mut out = vec![0x9F, 0xEB, 1, 0];
        for v in [
            24u32,
            0,
            self.types.len() as u32,
            self.types.len() as u32,
            self.strings.len() as u32,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.types);
        out.extend_from_slice(&self.strings);
        out
    }
}

#[test]
fn btf_member_offsets_descend_anonymous_members() {
    let mut b = BtfBuilder::new();
    b.ty("u32", 1, 0, false, 4); // 1 INT
    b.u32(32);
    b.ty("", 4, 2, false, 8); // 2 anon struct { daddr; rcv_saddr }
    b.member("skc_daddr", 1, 0);
    b.member("skc_rcv_saddr", 1, 32);
    b.ty("anon_t", 8, 0, false, 2); // 3 typedef -> 2
    b.ty("", 5, 2, false, 8); // 4 anon union
    b.member("skc_addrpair", 1, 0);
    b.member("", 3, 0);
    b.ty("", 4, 2, false, 4); // 5 anon struct { dport; num }
    b.member("skc_dport", 1, 0);
    b.member("skc_num", 1, 16);
    b.ty("sock_common", 7, 0, false, 0); // 6 FWD (ignored)
    b.ty("sock_common", 4, 5, true, 136); // 7 bitfield-encoded struct
    b.member("", 4, 0);
    b.member("", 5, 96);
    b.member("skc_family", 1, 128);
    b.member("skc_reuse", 1, (4 << 24) | 148);
    b.member("skc_v6_daddr", 1, 448);
    b.ty("msghdr", 4, 0, false, 0); // 8 empty declaration
    b.ty("f", 13, 2, false, 0); // 9 FUNC_PROTO with params (skipped correctly)
    b.u32(0);
    b.u32(1);
    b.u32(0);
    b.u32(1);

    let btf = Btf::parse(b.finish()).unwrap();
    assert_eq!(btf.type_count(), 9);
    assert_eq!(btf.member_offset("sock_common", "skc_daddr"), Some(0));
    assert_eq!(btf.member_offset("sock_common", "skc_rcv_saddr"), Some(4));
    assert_eq!(btf.member_offset("sock_common", "skc_dport"), Some(12));
    assert_eq!(btf.member_offset("sock_common", "skc_num"), Some(14));
    assert_eq!(btf.member_offset("sock_common", "skc_family"), Some(16));
    assert_eq!(btf.member_offset("sock_common", "skc_v6_daddr"), Some(56));
    assert_eq!(
        btf.member_offset("sock_common", "skc_reuse"),
        None,
        "misaligned bitfield"
    );
    assert_eq!(btf.member_offset("sock_common", "missing"), None);
    let err = resolve_offsets(&btf).unwrap_err();
    assert!(err.contains("msghdr.msg_name"), "{err}");
    assert!(Btf::parse(vec![0; 30]).is_err());
}

// ---- eBPF poll diffing ------------------------------------------------------

fn raw_key(tgid: u32, proto: u8, direction: u8, local_port: u16, remote_port: u16) -> RawFlowKey {
    let mut remote_addr = [0u8; 16];
    remote_addr[..4].copy_from_slice(&[10, 0, 0, 5]);
    RawFlowKey {
        tgid,
        proto,
        family: AF_INET,
        direction,
        ns_local: 1,
        cgroup_id: 42,
        local_addr: [0; 16],
        remote_addr,
        local_port,
        remote_port,
        _pad1: [0; 4],
    }
}

fn value(tx: u64, rx: u64, connects: u64) -> RawFlowValue {
    RawFlowValue {
        tx_bytes: tx,
        rx_bytes: rx,
        tx_calls: 1,
        rx_calls: 1,
        connects,
    }
}

#[test]
fn flow_table_diffs_evicts_and_idles() {
    let k1 = raw_key(100, IPPROTO_TCP, DIR_UNKNOWN, 40000, 443);
    let k2 = raw_key(200, IPPROTO_UDP, DIR_UNKNOWN, 40001, 53);
    let mut table = FlowTable::default();
    let first = table.diff(vec![(k1, value(1_000, 50, 1)), (k2, value(10, 0, 0))], 3);
    assert_eq!(first.deltas.len(), 2);
    let second = table.diff(vec![(k1, value(1_500, 50, 1)), (k2, value(10, 0, 0))], 3);
    assert_eq!(second.deltas.len(), 1);
    assert_eq!(
        (
            second.deltas[0].tx_bytes,
            second.deltas[0].rx_bytes,
            second.deltas[0].connects
        ),
        (500, 0, 0)
    );
    // k2 idle for 2 polls; third idle poll removes it.
    table.diff(vec![(k1, value(1_500, 50, 1)), (k2, value(10, 0, 0))], 3);
    let idle = table.diff(vec![(k1, value(1_600, 50, 1)), (k2, value(10, 0, 0))], 3);
    assert_eq!(idle.remove, vec![k2]);
    // k1 vanished without removal: LRU eviction counted; k2 gone as removed.
    table.diff(vec![], 3);
    assert_eq!(table.evicted, 1);
    // Re-created key with smaller counters counts from zero.
    let again = table.diff(vec![(k1, value(7, 0, 0))], 3);
    assert_eq!(again.deltas[0].tx_bytes, 7);
}

#[test]
fn flow_delta_events_carry_ports_and_direction() {
    let process = ProcessKey {
        pid: 100,
        start_time_ticks: 9,
    };
    let mut table = FlowTable::default();
    let inbound = raw_key(100, IPPROTO_TCP, DIR_INBOUND, 5201, 45000);
    let unknown = raw_key(100, IPPROTO_TCP, DIR_UNKNOWN, 45001, 443);
    let poll = table.diff(
        vec![(inbound, value(0, 900, 1)), (unknown, value(300, 0, 0))],
        30,
    );
    let mut events: Vec<FlowEvent> = poll
        .deltas
        .iter()
        .flat_map(|d| d.to_events(process, (32_768, 60_999), 5))
        .collect();
    events.sort_by_key(|e| e.key.remote_port);
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].key.remote_port, 443);
    assert_eq!(
        events[0].key.direction,
        Direction::Outbound,
        "ephemeral-port heuristic"
    );
    assert_eq!(events[0].activity, FlowActivity::Sent { bytes: 300 });
    assert_eq!(events[1].key.direction, Direction::Inbound);
    assert_eq!(events[1].activity, FlowActivity::Connected);
    assert_eq!(events[2].activity, FlowActivity::Received { bytes: 900 });
    assert_eq!(events[2].key.remote_ip, IpAddr::from([10, 0, 0, 5]));

    let mut mapped = raw_key(1, IPPROTO_UDP, DIR_UNKNOWN, 1, 2);
    mapped.family = AF_INET6;
    mapped.remote_addr = Ipv4Addr::new(127, 0, 0, 1).to_ipv6_mapped().octets();
    assert_eq!(mapped.remote_ip(), Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert_eq!(
        infer_direction(5201, 50000, (32_768, 60_999)),
        Direction::Inbound
    );
    assert_eq!(
        infer_direction(5201, 443, (32_768, 60_999)),
        Direction::Unknown
    );
}

// ---- degraded socket tracking -----------------------------------------------

fn record(
    transport: Transport,
    state: u8,
    local: &str,
    remote: &str,
    inode: u64,
    acked: Option<u64>,
    received: Option<u64>,
) -> SocketRecord {
    SocketRecord {
        transport,
        state,
        local: local.parse().unwrap(),
        remote: remote.parse().unwrap(),
        uid: 1000,
        inode,
        bytes_acked: acked,
        bytes_received: received,
    }
}

#[test]
fn socket_tracker_baselines_then_diffs() {
    let owner = |inode: u64| {
        (inode != 99).then_some(ProcessKey {
            pid: inode as u32,
            start_time_ticks: 1,
        })
    };
    let listener = record(
        Transport::Tcp,
        TCP_LISTEN,
        "[::]:5201",
        "[::]:0",
        1,
        None,
        None,
    );
    let existing = record(
        Transport::Tcp,
        1,
        "10.0.0.2:40000",
        "93.184.215.14:443",
        2,
        Some(5_000),
        Some(9_000),
    );
    let mut tracker = SocketTracker::default();
    let first = tracker.update(&[listener.clone(), existing.clone()], owner, 1);
    assert_eq!(first.len(), 1);
    assert_eq!(
        first[0].activity,
        FlowActivity::Seen,
        "pre-existing sockets are baselined"
    );

    let grown = SocketRecord {
        bytes_acked: Some(5_600),
        bytes_received: Some(9_000),
        ..existing
    };
    let accepted = record(
        Transport::Tcp,
        1,
        "[::ffff:127.0.0.1]:5201",
        "[::ffff:127.0.0.1]:50000",
        3,
        Some(10),
        Some(4_000),
    );
    let unowned = record(
        Transport::Tcp,
        1,
        "10.0.0.2:40001",
        "1.1.1.1:443",
        99,
        Some(1),
        Some(1),
    );
    let udp = record(
        Transport::Udp,
        1,
        "10.0.0.2:40002",
        "1.1.1.1:53",
        4,
        None,
        None,
    );
    let events = tracker.update(&[listener, grown, accepted, unowned, udp], owner, 2);
    let find = |pid: u32| {
        events
            .iter()
            .filter(move |e| e.key.process.pid == pid)
            .map(|e| e.activity)
            .collect::<Vec<_>>()
    };
    assert_eq!(find(2), vec![FlowActivity::Sent { bytes: 600 }]);
    assert_eq!(
        find(3),
        vec![
            FlowActivity::Connected,
            FlowActivity::Sent { bytes: 10 },
            FlowActivity::Received { bytes: 4_000 }
        ]
    );
    let inbound = events.iter().find(|e| e.key.process.pid == 3).unwrap();
    assert_eq!(inbound.key.direction, Direction::Inbound);
    assert_eq!(inbound.key.remote_ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_eq!(find(99), vec![]);
    assert_eq!(find(4), vec![FlowActivity::Seen]);

    // Every socket gone: each flow key closes once (the unowned one never
    // had a key).
    let gone = tracker.update(&[], owner, 3);
    let mut closed: Vec<u32> = gone
        .iter()
        .inspect(|e| assert_eq!(e.activity, FlowActivity::Closed))
        .map(|e| e.key.process.pid)
        .collect();
    closed.sort_unstable();
    assert_eq!(closed, vec![2, 3, 4]);
}

/// The flow key has no local port: one of two parallel sockets to the same
/// remote closing must not close the key; the last one does.
#[test]
fn socket_tracker_closes_a_key_only_when_its_last_socket_goes() {
    let owner = |_inode: u64| {
        Some(ProcessKey {
            pid: 7,
            start_time_ticks: 1,
        })
    };
    let socket = |local: &str, inode: u64| {
        record(
            Transport::Tcp,
            1,
            local,
            "93.184.215.14:443",
            inode,
            Some(1),
            Some(1),
        )
    };
    let (a, b) = (socket("10.0.0.2:40000", 1), socket("10.0.0.2:40001", 2));
    let mut tracker = SocketTracker::default();
    tracker.update(&[a.clone(), b.clone()], owner, 1);
    let closed = |events: Vec<FlowEvent>| {
        events
            .iter()
            .filter(|e| e.activity == FlowActivity::Closed)
            .count()
    };
    assert_eq!(closed(tracker.update(&[b], owner, 2)), 0);
    assert_eq!(closed(tracker.update(&[], owner, 3)), 1);
}

// ---- engine -------------------------------------------------------------------

fn caps(mode: CollectionMode, bytes: bool) -> NetworkCapabilities {
    NetworkCapabilities {
        mode,
        byte_counts_available: bytes,
        all_processes_visible: mode == CollectionMode::Full,
        dns_names_available: true,
        service_attribution_available: true,
        events_lost: 0,
        degraded_reason: None,
        geoip: Default::default(),
    }
}

fn app(pid: u32, exe: &str) -> ResolvedApp {
    build_app(
        pid,
        Some(exe.into()),
        None,
        Some(0),
        Some(CgroupInfo::from_path("/system.slice/demo.service")),
        uplink_core::time::now(),
    )
}

fn flow_event(
    pid: u32,
    transport: Transport,
    port: u16,
    activity: FlowActivity,
    ts: i64,
) -> FlowEvent {
    FlowEvent {
        key: FlowKey {
            process: ProcessKey {
                pid,
                start_time_ticks: 1,
            },
            transport,
            direction: Direction::Outbound,
            remote_ip: IpAddr::from([93, 184, 215, 14]),
            remote_port: port,
        },
        activity,
        ts_unix_ms: ts,
    }
}

#[test]
fn engine_live_view_rollups_and_activity() {
    let settings = NetworkSettings {
        bandwidth_thresholds: vec![BandwidthThreshold {
            app_identity_id: None,
            direction: Direction::Outbound,
            bps: 1_000,
            source: Default::default(),
        }],
        ..NetworkSettings::default()
    };
    let curl = app(10, "/usr/bin/curl");
    let known = app(30, "/usr/bin/known");
    let mut engine = NetworkEngine::new(
        settings,
        [known.identity.id.clone()],
        caps(CollectionMode::Full, true),
    );
    engine.record_dns(&DnsObservation {
        pid: None,
        query: "example.com.".into(),
        answers: vec![IpAddr::from([93, 184, 215, 14])],
        ttl_secs: 300,
        ts_unix_ms: 0,
    });

    let first = engine.record_flow(
        flow_event(10, Transport::Tcp, 443, FlowActivity::Connected, 60_000),
        &curl,
    );
    match first {
        Some(ActivityEvent::NewAppConnection { remote, .. }) => {
            assert_eq!(remote.host.as_deref(), Some("example.com"));
            assert_eq!(remote.host_source, HostSource::DnsObserved);
            assert_eq!(remote.port, 443);
        }
        other => panic!("{other:?}"),
    }
    assert!(engine
        .record_flow(
            flow_event(
                10,
                Transport::Tcp,
                443,
                FlowActivity::Sent { bytes: 5_000 },
                60_100
            ),
            &curl
        )
        .is_none());
    // Second process of the same app merges into the same rollup row.
    let curl2 = app(11, "/usr/bin/curl");
    assert!(engine
        .record_flow(
            flow_event(
                11,
                Transport::Tcp,
                443,
                FlowActivity::Received { bytes: 700 },
                60_200
            ),
            &curl2
        )
        .is_none());
    assert!(
        engine
            .record_flow(
                flow_event(
                    30,
                    Transport::Udp,
                    53,
                    FlowActivity::Sent { bytes: 80 },
                    60_300
                ),
                &known
            )
            .is_none(),
        "preloaded app not re-announced"
    );

    let tick = engine.tick_live(61_000, 1_000);
    assert_eq!(tick.view.flows.len(), 3);
    let curl_app = tick
        .view
        .apps
        .iter()
        .find(|a| a.app.app_identity_id == curl.identity.id)
        .unwrap();
    assert_eq!(
        (
            curl_app.bytes_sent,
            curl_app.bytes_recv,
            curl_app.active_flows
        ),
        (Some(5_000), Some(700), 2)
    );
    assert_eq!(curl_app.tx_bps, Some(5_000.0));
    assert!(
        matches!(tick.activities.as_slice(), [ActivityEvent::BandwidthThresholdCrossed { above: true, observed_bps, .. }] if *observed_bps == 5_000.0)
    );
    // A DNS name says nothing about geolocation/ASN: the named remote is
    // still queued for enrichment (see `NetworkEngine::tick_live`).
    assert_eq!(
        tick.enrich,
        vec![IpAddr::from([93, 184, 215, 14])],
        "named endpoints still need enrichment for geolocation/ASN"
    );
    // Quiet window: crossing back below.
    let quiet = engine.tick_live(62_000, 1_000);
    assert!(matches!(
        quiet.activities.as_slice(),
        [ActivityEvent::BandwidthThresholdCrossed { above: false, .. }]
    ));

    assert!(engine.drain_rollups(119_999, false).is_empty());
    let rows = engine.drain_rollups(120_000, false);
    let curl_row = rows
        .iter()
        .find(|r| r.app_identity_id == curl.identity.id)
        .unwrap();
    assert_eq!(
        (
            curl_row.bytes_sent,
            curl_row.bytes_recv,
            curl_row.connection_count
        ),
        (Some(5_000), Some(700), 1)
    );
    let ids = engine.take_identities(uplink_core::time::now());
    assert_eq!(ids.len(), 2);
    assert!(engine.take_identities(uplink_core::time::now()).is_empty());
}

/// A 500 ms live interval with sources that deliver once a second.
#[test]
fn a_fast_live_interval_gives_a_steady_rate_and_a_resume_no_spike() {
    use std::time::{Duration, Instant};
    let curl = app(10, "/usr/bin/curl");
    let mut engine = NetworkEngine::new(
        NetworkSettings::default(),
        [],
        caps(CollectionMode::Full, true),
    );
    let start = Instant::now();
    let mut clock = LiveClock::new(start);
    assert_eq!(LiveClock::period(500), Duration::from_secs(1));
    assert_eq!(LiveClock::period(2_000), Duration::from_secs(2));
    let mut tick = |at_ms: u64, bytes: u64| {
        engine.record_flow(
            flow_event(
                10,
                Transport::Tcp,
                443,
                FlowActivity::Sent { bytes },
                i64::try_from(at_ms).unwrap(),
            ),
            &curl,
        );
        let window = clock.close(start + Duration::from_millis(at_ms));
        let view = engine.tick_live(i64::try_from(at_ms).unwrap(), window).view;
        view.apps[0].tx_bps.unwrap()
    };
    assert_eq!(tick(1_000, 1_000), 1_000.0);
    // A timer firing early must not inflate the rate.
    assert_eq!(tick(1_998, 1_000), 1_000.0);
    assert_eq!(tick(2_998, 1_000), 1_000.0);
    // The loop was held up for ten seconds and took all of it at once.
    assert_eq!(tick(12_998, 10_000), 1_000.0);
}

#[test]
fn engine_reports_none_not_zero_without_byte_counts() {
    let a = app(10, "/usr/bin/ssh");
    let mut conns = NetworkEngine::new(
        NetworkSettings::default(),
        [],
        caps(CollectionMode::ConnectionsOnly, false),
    );
    conns.record_flow(
        flow_event(10, Transport::Tcp, 22, FlowActivity::Seen, 1),
        &a,
    );
    let view = conns.tick_live(2, 1_000).view;
    assert_eq!(
        (view.flows[0].bytes_sent, view.flows[0].tx_bps),
        (None, None)
    );
    assert_eq!(view.flows[0].idle_secs, None, "idle unknown without bytes");
    assert_eq!(view.apps[0].bytes_recv, None);
    assert_eq!(view.flows[0].remote.host_source, HostSource::None);
    assert_eq!(conns.drain_rollups(0, true)[0].bytes_sent, None);

    let mut own = NetworkEngine::new(
        NetworkSettings::default(),
        [],
        caps(CollectionMode::OwnUserSockets, true),
    );
    own.record_flow(
        flow_event(10, Transport::Udp, 53, FlowActivity::Seen, 1),
        &a,
    );
    own.record_flow(
        flow_event(10, Transport::Tcp, 22, FlowActivity::Sent { bytes: 3 }, 1),
        &a,
    );
    let tick = own.tick_live(2, 1_000);
    let udp = tick
        .view
        .flows
        .iter()
        .find(|f| f.transport == Transport::Udp)
        .unwrap();
    let tcp = tick
        .view
        .flows
        .iter()
        .find(|f| f.transport == Transport::Tcp)
        .unwrap();
    assert_eq!((udp.bytes_sent, tcp.bytes_sent), (None, Some(3)));
    assert_eq!(tick.enrich, vec![IpAddr::from([93, 184, 215, 14])]);
    own.apply_enrichment(
        &tick.enrich,
        vec![uplink_proto::reachability::HopEnrichment {
            rdns: Some("edge.example".into()),
            ..Default::default()
        }],
    );
    let remote = own.remote(IpAddr::from([93, 184, 215, 14]), 22, 3);
    assert_eq!(
        (remote.host.as_deref(), remote.host_source),
        (Some("edge.example"), HostSource::ReverseDns)
    );
}

// ---- live capture (regenerates captured fixtures) ---------------------------

#[test]
#[ignore = "run on a live kernel: docker/ebpf-build/run.sh capture-fixtures"]
fn capture_live_fixtures() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream, UdpSocket};
    use uplink_collectors::network::linux::sockets::sock_diag::{
        SockDiagTable, AF_INET as DIAG_AF_INET, AF_INET6 as DIAG_AF_INET6,
    };

    let dir = fixture_path("captured");
    fs::create_dir_all(&dir).unwrap();
    // Dual-stack listener (like iperf3 -s), IPv4 client.
    let listener = TcpListener::bind("[::]:0").unwrap();
    let listener_port = listener.local_addr().unwrap().port();
    let loopback6 = TcpListener::bind("[::1]:0").unwrap();
    let mut client = TcpStream::connect(("127.0.0.1", listener_port)).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    let payload = vec![7u8; 100_000];
    client.write_all(&payload).unwrap();
    let mut buf = vec![0u8; payload.len()];
    server.read_exact(&mut buf).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.connect("127.0.0.1:53535").unwrap();

    for name in ["tcp", "tcp6", "udp"] {
        fs::copy(
            format!("/proc/net/{name}"),
            dir.join(format!("proc_net_{name}.txt")),
        )
        .unwrap();
    }
    let mut table = SockDiagTable::open().unwrap();
    for (family, file) in [
        (DIAG_AF_INET, "sock_diag_tcp4.bin"),
        (DIAG_AF_INET6, "sock_diag_tcp6.bin"),
    ] {
        let raw: Vec<u8> = table.dump_raw(family, DIAG_TCP).unwrap().concat();
        fs::write(dir.join(file), raw).unwrap();
    }
    let client_port = client.local_addr().unwrap().port();
    fs::write(
        dir.join("expected.txt"),
        format!("{listener_port} {client_port} {}\n", payload.len()),
    )
    .unwrap();
    drop((loopback6, udp));
}

/// Linux applies the same live rule as Windows: an open idle flow stays
/// listed with its idle time, is pruned past the configured threshold, and
/// a threshold change takes effect on the next tick.
#[test]
fn engine_keeps_idle_flows_and_prunes_them_past_the_threshold() {
    let a = app(10, "/usr/bin/ssh");
    let mut engine = NetworkEngine::new(
        NetworkSettings::default(),
        [],
        caps(CollectionMode::Full, true),
    );
    engine.record_flow(
        flow_event(
            10,
            Transport::Tcp,
            22,
            FlowActivity::Sent { bytes: 3 },
            1_000,
        ),
        &a,
    );
    assert_eq!(engine.tick_live(2_000, 1_000).view.flows[0].idle_secs, None);
    for (now, idle) in [(3_000, 2), (8_000, 7), (16_000, 15)] {
        let view = engine.tick_live(now, 1_000).view;
        assert_eq!(view.flows.len(), 1, "idle flow listed at {now}");
        assert_eq!(view.flows[0].idle_secs, Some(idle));
        assert_eq!(view.flows[0].tx_bps, Some(0.0));
    }
    assert!(engine.tick_live(16_001, 1_000).view.flows.is_empty());

    engine.record_flow(
        flow_event(
            10,
            Transport::Tcp,
            22,
            FlowActivity::Sent { bytes: 3 },
            20_000,
        ),
        &a,
    );
    assert_eq!(engine.tick_live(24_000, 1_000).view.flows.len(), 1);
    // `live_idle_prune_secs` is clamped to `MIN_LIVE_IDLE_PRUNE_SECS` (5); use
    // that floor rather than an unclamped value below it.
    engine.set_settings(NetworkSettings {
        live_idle_prune_secs: 5,
        ..NetworkSettings::default()
    });
    assert_eq!(
        engine.tick_live(24_000, 1_000).view.flows.len(),
        1,
        "still within the new (lower) threshold"
    );
    assert!(
        engine.tick_live(26_000, 1_000).view.flows.is_empty(),
        "a lower threshold prunes once idle time exceeds it"
    );
}

fn watch_threshold(bps: u64) -> BandwidthThreshold {
    BandwidthThreshold {
        app_identity_id: None,
        direction: Direction::Unknown,
        bps,
        source: ThresholdSource::EventWatch,
    }
}

/// `(above, source)` of every crossing in a window where `app` moved
/// `bytes` (or nothing when `None`), ending at `ts`.
fn watch_window(
    engine: &mut NetworkEngine,
    app: &ResolvedApp,
    bytes: Option<u64>,
    ts: i64,
) -> Vec<(bool, ThresholdSource)> {
    if let Some(bytes) = bytes {
        engine.record_flow(
            flow_event(
                10,
                Transport::Tcp,
                443,
                FlowActivity::Sent { bytes },
                ts - 500,
            ),
            app,
        );
    }
    engine
        .tick_live(ts, 1_000)
        .activities
        .into_iter()
        .filter_map(|event| match event {
            ActivityEvent::BandwidthThresholdCrossed { above, source, .. } => Some((above, source)),
            _ => None,
        })
        .collect()
}

#[test]
fn watch_threshold_holds_until_ninety_percent_and_rearms() {
    let curl = app(10, "/usr/bin/curl");
    let mut engine = NetworkEngine::new(
        NetworkSettings::default(),
        [curl.identity.id.clone()],
        caps(CollectionMode::Full, true),
    );
    engine.set_watch_threshold(Some(watch_threshold(1_000)));
    let up = vec![(true, ThresholdSource::EventWatch)];
    let down = vec![(false, ThresholdSource::EventWatch)];

    assert_eq!(watch_window(&mut engine, &curl, Some(1_500), 1_000), up);
    assert!(watch_window(&mut engine, &curl, Some(1_500), 2_000).is_empty());
    assert!(watch_window(&mut engine, &curl, Some(950), 3_000).is_empty());
    assert!(watch_window(&mut engine, &curl, Some(900), 4_000).is_empty());
    assert_eq!(watch_window(&mut engine, &curl, Some(800), 5_000), down);
    assert!(watch_window(&mut engine, &curl, Some(950), 6_000).is_empty());
    assert_eq!(watch_window(&mut engine, &curl, Some(1_500), 7_000), up);
}

#[test]
fn watch_threshold_rearms_when_the_app_goes_quiet_and_resets_on_change() {
    let curl = app(10, "/usr/bin/curl");
    let mut engine = NetworkEngine::new(
        NetworkSettings::default(),
        [curl.identity.id.clone()],
        caps(CollectionMode::Full, true),
    );
    engine.set_watch_threshold(Some(watch_threshold(1_000)));
    assert_eq!(
        watch_window(&mut engine, &curl, Some(1_500), 1_000).len(),
        1
    );
    assert_eq!(
        watch_window(&mut engine, &curl, None, 2_000),
        vec![(false, ThresholdSource::EventWatch)]
    );
    assert_eq!(
        watch_window(&mut engine, &curl, Some(1_500), 3_000).len(),
        1
    );

    engine.set_watch_threshold(Some(watch_threshold(1_200)));
    assert_eq!(
        watch_window(&mut engine, &curl, Some(1_500), 4_000).len(),
        1
    );

    engine.set_watch_threshold(None);
    assert!(watch_window(&mut engine, &curl, Some(1_500), 5_000).is_empty());
    assert!(watch_window(&mut engine, &curl, None, 6_000).is_empty());
}

#[test]
fn rule_thresholds_ignore_hysteresis_alongside_the_watch() {
    let curl = app(10, "/usr/bin/curl");
    let mut engine = NetworkEngine::new(
        NetworkSettings {
            bandwidth_thresholds: vec![BandwidthThreshold {
                app_identity_id: None,
                direction: Direction::Unknown,
                bps: 1_000,
                source: ThresholdSource::Rule,
            }],
            ..NetworkSettings::default()
        },
        [curl.identity.id.clone()],
        caps(CollectionMode::Full, true),
    );
    engine.set_watch_threshold(Some(watch_threshold(1_000)));
    assert_eq!(
        watch_window(&mut engine, &curl, Some(1_500), 1_000).len(),
        2
    );
    assert_eq!(
        watch_window(&mut engine, &curl, Some(950), 2_000),
        vec![(false, ThresholdSource::Rule)]
    );
}
