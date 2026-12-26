//! Windows network collector tests. Runs unelevated.
//!
//! - ETW decoding against synthetic TDH property fixtures (raw payload bytes
//!   laid out as the Kernel-Network / DNS-Client templates define them).
//! - PID reuse via `ProcessKey`, svchost service mapping, degraded snapshot
//!   diffing, source selection and health.
//! - Live: connection tables, service enumeration and an end-to-end
//!   degraded monitor run attributing a real `curl.exe` connection.
//!
//! Privileged ETW tests live in `network_windows_elevated.rs` (`#[ignore]`).
#![allow(clippy::unwrap_used)]
#![cfg(windows)]

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use uplink_collectors::error::{PersistError, SourceError};
use uplink_collectors::network::common::{
    DnsCache, FlowActivity, FlowAggregator, FlowCounters, FlowEvent, FlowKey, FlowPersistence,
    FlowSource,
};
use uplink_collectors::network::windows::attribution::AppAttributor;
use uplink_collectors::network::windows::events::{
    decode_dns, decode_kernel_network, filetime_to_unix_ms, parse_query_results, to_flow_event,
    ConnectionDirections, DecodeError, EventProperties, NetOp,
};
use uplink_collectors::network::windows::hosts::HostResolver;
use uplink_collectors::network::windows::live::{ActivityDetector, LiveViewBuilder};
use uplink_collectors::network::windows::process::{
    format_sid, ProcessInfoProvider, ProcessKeyCache, SystemProcessRule, Win32ProcessInfo,
};
use uplink_collectors::network::windows::select::{SourceKind, SourceSelector};
use uplink_collectors::network::windows::services::{ServiceEntry, ServiceMap};
use uplink_collectors::network::windows::table::{
    ConnectionTracker, Endpoint, TableFlowSource, TableSnapshot, TcpRow, UdpRow,
    MIB_TCP_STATE_ESTAB, MIB_TCP_STATE_LISTEN, MIB_TCP_STATE_TIME_WAIT,
};
use uplink_collectors::network::windows::{
    build, MonitorOptions, WindowsNetworkMonitor, COLLECTOR_NAME,
};
use uplink_collectors::service::{BackendContext, PillarBuildContext, SharedBackend};
use uplink_core::collector::{Collector, CollectorHealth, PrivilegeMode};
use uplink_core::identity::{AppIdentity, ProcessKey};
use uplink_proto::network::{
    ActivityEvent, ActivityPoint, AppRef, BandwidthThreshold, CollectionMode, Command,
    ConfigureCommand, Direction, FlowRollup, HostSource, LiveView, MapActivity, MapActivityQuery,
    MapSnapshot, MapSnapshotQuery, NetworkCapabilities, NetworkSettings, ReadCommand, Response,
    Topic, TrafficHistory, Transport, MAX_LIVE_INTERVAL_MS,
};
use uplink_proto::query::{EventQuery, HistoryQuery, TimeRange};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// Synthetic TDH property payload for one event.
#[derive(Debug, Default, Clone)]
struct Props {
    raw: HashMap<&'static str, Vec<u8>>,
    strings: HashMap<&'static str, String>,
}

impl Props {
    fn raw(mut self, name: &'static str, bytes: impl Into<Vec<u8>>) -> Self {
        self.raw.insert(name, bytes.into());
        self
    }

    fn text(mut self, name: &'static str, value: &str) -> Self {
        self.strings.insert(name, value.to_string());
        self
    }

    fn without(mut self, name: &'static str) -> Self {
        self.raw.remove(name);
        self
    }
}

impl EventProperties for Props {
    fn raw(&self, name: &str) -> Option<Vec<u8>> {
        self.raw.get(name).cloned()
    }

    fn string(&self, name: &str) -> Option<String> {
        self.strings.get(name).cloned()
    }
}

/// Kernel-Network template: PID, size (UInt32 LE), daddr, saddr (raw
/// network-order addresses), dport, sport (`win:Port`, network order),
/// connid, seqnum.
fn net_payload(size: u32, daddr: &[u8], saddr: &[u8], dport: u16, sport: u16) -> Props {
    // No `PID` property: the legacy shape, so decoding falls back to the header.
    Props::default()
        .raw("size", size.to_le_bytes())
        .raw("daddr", daddr.to_vec())
        .raw("saddr", saddr.to_vec())
        .raw("dport", dport.to_be_bytes())
        .raw("sport", sport.to_be_bytes())
        .raw("connid", 0u32.to_le_bytes())
        .raw("seqnum", 0u32.to_le_bytes())
}

fn pkey(pid: u32, start_time_ticks: u64) -> ProcessKey {
    ProcessKey {
        pid,
        start_time_ticks,
    }
}

const REMOTE_V4: [u8; 4] = [93, 184, 216, 34];
const LOCAL_V4: [u8; 4] = [10, 0, 0, 2];

// ---------------------------------------------------------------------------
// ETW Kernel-Network decoding
// ---------------------------------------------------------------------------

#[test]
fn payload_pid_overrides_the_header_pid_for_send_and_recv() {
    for id in [10, 11, 42, 43] {
        let props = net_payload(10, &REMOTE_V4, &LOCAL_V4, 443, 1).raw("PID", 777u32.to_le_bytes());
        let event = decode_kernel_network(id, 0, &props).unwrap().unwrap();
        assert_eq!(event.pid, 777, "event {id}");
    }
}

#[test]
fn events_resolving_to_pid_zero_are_dropped() {
    let props = net_payload(10, &REMOTE_V4, &LOCAL_V4, 443, 1).raw("PID", 0u32.to_le_bytes());
    assert_eq!(decode_kernel_network(11, 0, &props), Ok(None));
    let legacy = net_payload(10, &REMOTE_V4, &LOCAL_V4, 443, 1);
    assert_eq!(decode_kernel_network(11, 0, &legacy), Ok(None));
}

#[test]
fn system_pid_four_is_kept() {
    let props = net_payload(10, &REMOTE_V4, &LOCAL_V4, 443, 1).raw("PID", 4u32.to_le_bytes());
    assert_eq!(
        decode_kernel_network(11, 0, &props).unwrap().unwrap().pid,
        4
    );
    let legacy = net_payload(10, &REMOTE_V4, &LOCAL_V4, 443, 1);
    assert_eq!(
        decode_kernel_network(11, 4, &legacy).unwrap().unwrap().pid,
        4
    );
}

#[test]
fn a_zero_payload_pid_falls_back_to_a_non_zero_header_pid() {
    let props = net_payload(10, &REMOTE_V4, &LOCAL_V4, 443, 1).raw("PID", 0u32.to_le_bytes());
    assert_eq!(
        decode_kernel_network(11, 55, &props).unwrap().unwrap().pid,
        55
    );
}

#[test]
fn tcpv4_send_decodes_remote_endpoint_bytes_and_header_pid() {
    let props = net_payload(1_500, &REMOTE_V4, &LOCAL_V4, 443, 50_000);
    let event = decode_kernel_network(10, 4_242, &props).unwrap().unwrap();
    assert_eq!(event.pid, 4_242, "legacy events use the event header PID");
    assert_eq!(event.transport, Transport::Tcp);
    assert_eq!(event.op, NetOp::Send);
    assert_eq!(event.size, 1_500);
    assert_eq!(event.remote_ip, IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)));
    assert_eq!(event.remote_port, 443, "ports are network byte order");
    assert_eq!(event.local_ip, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)));
    assert_eq!(event.local_port, 50_000);

    let key = pkey(4_242, 77);
    let flow = to_flow_event(&event, key, Direction::Outbound, 1_000).unwrap();
    assert_eq!(
        flow,
        FlowEvent {
            key: FlowKey {
                process: key,
                transport: Transport::Tcp,
                direction: Direction::Outbound,
                remote_ip: event.remote_ip,
                remote_port: 443,
            },
            activity: FlowActivity::Sent { bytes: 1_500 },
            ts_unix_ms: 1_000,
        }
    );
}

#[test]
fn tcpv6_recv_canonicalises_v4_mapped_addresses() {
    let mapped = Ipv4Addr::new(10, 0, 0, 5).to_ipv6_mapped().octets();
    let local = Ipv6Addr::LOCALHOST.octets();
    let props = net_payload(64_000, &mapped, &local, 8_080, 51_000);
    let event = decode_kernel_network(27, 1, &props).unwrap().unwrap();
    assert_eq!(event.op, NetOp::Recv);
    assert_eq!(event.remote_ip, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)));
    assert_eq!(event.local_ip, IpAddr::V6(Ipv6Addr::LOCALHOST));
    let flow = to_flow_event(&event, pkey(1, 1), Direction::Unknown, 0).unwrap();
    assert_eq!(flow.activity, FlowActivity::Received { bytes: 64_000 });
}

#[test]
fn udp_events_cover_v4_and_v6_ids() {
    let v6: Ipv6Addr = "2606:4700::1111".parse().unwrap();
    let local: Ipv6Addr = "fe80::1".parse().unwrap();
    for (id, op) in [(42, NetOp::Send), (43, NetOp::Recv)] {
        let props = net_payload(80, &[1, 1, 1, 1], &LOCAL_V4, 53, 60_000);
        let event = decode_kernel_network(id, 7, &props).unwrap().unwrap();
        assert_eq!((event.transport, event.op), (Transport::Udp, op));
    }
    for (id, op) in [(58, NetOp::Send), (59, NetOp::Recv)] {
        let props = net_payload(80, &v6.octets(), &local.octets(), 53, 60_000);
        let event = decode_kernel_network(id, 7, &props).unwrap().unwrap();
        assert_eq!((event.transport, event.op), (Transport::Udp, op));
        assert_eq!(event.remote_ip, IpAddr::V6(v6));
        assert_eq!(event.remote_port, 53);
    }
}

#[test]
fn four_byte_port_fields_use_the_first_two_network_order_bytes() {
    let props = net_payload(1, &REMOTE_V4, &LOCAL_V4, 0, 0)
        .raw("dport", vec![0x01, 0xBB, 0, 0])
        .raw("sport", vec![0xC3, 0x50, 0, 0]);
    let event = decode_kernel_network(10, 1, &props).unwrap().unwrap();
    assert_eq!((event.remote_port, event.local_port), (443, 50_000));
}

#[test]
fn retransmit_copy_reconnect_and_failure_events_are_ignored() {
    let props = net_payload(1, &REMOTE_V4, &LOCAL_V4, 443, 1);
    for id in [14, 16, 17, 18, 30, 32, 34, 49, 3008, 0] {
        assert_eq!(decode_kernel_network(id, 1, &props), Ok(None), "event {id}");
    }
}

#[test]
fn missing_or_malformed_properties_are_decode_errors() {
    let props = net_payload(1, &REMOTE_V4, &LOCAL_V4, 443, 1);
    assert_eq!(
        decode_kernel_network(10, 1, &props.clone().without("daddr")),
        Err(DecodeError::MissingProperty("daddr"))
    );
    assert_eq!(
        decode_kernel_network(10, 1, &props.clone().raw("saddr", vec![1, 2, 3, 4, 5])),
        Err(DecodeError::BadLength {
            property: "saddr",
            len: 5
        })
    );
    assert_eq!(
        decode_kernel_network(10, 1, &props.clone().raw("size", vec![1, 2])),
        Err(DecodeError::BadLength {
            property: "size",
            len: 2
        })
    );
    // Connect events do not need a size.
    assert!(decode_kernel_network(12, 1, &props.without("size"))
        .unwrap()
        .is_some());
}

#[test]
fn connection_direction_follows_connect_accept_and_disconnect() {
    let mut directions = ConnectionDirections::default();
    let decode = |id: u16, dport: u16| {
        decode_kernel_network(id, 5, &net_payload(10, &REMOTE_V4, &LOCAL_V4, dport, 4_000))
            .unwrap()
            .unwrap()
    };
    assert_eq!(directions.observe(&decode(15, 443)), Direction::Inbound);
    assert_eq!(directions.observe(&decode(10, 443)), Direction::Inbound);
    assert_eq!(directions.observe(&decode(12, 80)), Direction::Outbound);
    assert_eq!(directions.observe(&decode(11, 80)), Direction::Outbound);
    assert_eq!(directions.observe(&decode(10, 22)), Direction::Unknown);

    let disconnect = decode(13, 443);
    assert_eq!(directions.observe(&disconnect), Direction::Inbound);
    assert_eq!(directions.observe(&decode(10, 443)), Direction::Unknown);
    assert!(to_flow_event(&disconnect, pkey(5, 1), Direction::Inbound, 0).is_none());
    assert_eq!(directions.len(), 1);

    let udp = decode_kernel_network(42, 5, &net_payload(1, &REMOTE_V4, &LOCAL_V4, 53, 1))
        .unwrap()
        .unwrap();
    assert_eq!(directions.observe(&udp), Direction::Unknown);
}

#[test]
fn connect_and_accept_count_connections_in_the_aggregator() {
    let key = pkey(5, 1);
    let mut aggregator = FlowAggregator::default();
    for (id, size) in [(12u16, 0u32), (10, 100), (10, 50), (11, 400)] {
        let event =
            decode_kernel_network(id, 5, &net_payload(size, &REMOTE_V4, &LOCAL_V4, 443, 4_000))
                .unwrap()
                .unwrap();
        aggregator.record(to_flow_event(&event, key, Direction::Outbound, 1_000).unwrap());
    }
    let live = aggregator.drain_live();
    assert_eq!(live.len(), 1);
    let counters = live[0].1;
    assert_eq!(
        (
            counters.bytes_sent,
            counters.bytes_recv,
            counters.connections
        ),
        (150, 400, 1)
    );
}

#[test]
fn filetime_timestamps_convert_to_unix_ms() {
    assert_eq!(filetime_to_unix_ms(116_444_736_000_000_000), 0);
    assert_eq!(filetime_to_unix_ms(116_444_736_000_010_000), 1);
    assert_eq!(filetime_to_unix_ms(116_444_736_000_000_000 - 10_000), -1);
}

// ---------------------------------------------------------------------------
// ETW DNS-Client decoding
// ---------------------------------------------------------------------------

fn dns_payload(status: u32, results: &str) -> Props {
    Props::default()
        .text("QueryName", "example.com.")
        .raw("QueryType", 1u32.to_le_bytes())
        .raw("QueryStatus", status.to_le_bytes())
        .text("QueryResults", results)
}

#[test]
fn dns_query_completed_yields_answers_and_client_pid() {
    let props = dns_payload(
        0,
        "type:  5 edge.example.net;::ffff:93.184.216.34;2606:2800:220:1::248;::ffff:93.184.216.34;",
    )
    .raw("ClientPID", 777u32.to_le_bytes());
    let observation = decode_dns(3008, 1_234, 5_000, &props).unwrap();
    assert_eq!(observation.pid, Some(777));
    assert_eq!(observation.query, "example.com");
    assert_eq!(
        observation.answers,
        vec![
            IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
            "2606:2800:220:1::248".parse::<IpAddr>().unwrap(),
        ]
    );
    assert_eq!(observation.ts_unix_ms, 5_000);

    let mut cache = DnsCache::default();
    cache.observe(&observation);
    assert_eq!(
        cache.lookup(&IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 5_001),
        Some("example.com")
    );

    let header_pid = decode_dns(3020, 1_234, 0, &dns_payload(0, "1.2.3.4;")).unwrap();
    assert_eq!(header_pid.pid, Some(1_234));
}

#[test]
fn failed_unrelated_or_cname_only_dns_events_are_ignored() {
    assert!(decode_dns(3008, 1, 0, &dns_payload(9_003, "1.2.3.4;")).is_none());
    assert!(decode_dns(3006, 1, 0, &dns_payload(0, "1.2.3.4;")).is_none());
    assert!(decode_dns(3008, 1, 0, &dns_payload(0, "type:  5 cname.example;")).is_none());
    assert!(decode_dns(3018, 1, 0, &dns_payload(0, "1.2.3.4;")).is_some());
    assert_eq!(
        parse_query_results(" ; garbage;10.1.1.1 "),
        vec![IpAddr::V4(Ipv4Addr::new(10, 1, 1, 1))]
    );
}

// ---------------------------------------------------------------------------
// PID reuse via ProcessKey
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeProcesses {
    starts: Mutex<HashMap<u32, u64>>,
    images: Mutex<HashMap<u32, String>>,
}

impl FakeProcesses {
    fn set(&self, pid: u32, start: u64, image: &str) {
        self.starts.lock().unwrap().insert(pid, start);
        self.images.lock().unwrap().insert(pid, image.to_string());
    }

    fn remove(&self, pid: u32) {
        self.starts.lock().unwrap().remove(&pid);
        self.images.lock().unwrap().remove(&pid);
    }
}

/// Shared handle so tests can mutate the fake after handing it over.
struct SharedFake(Arc<FakeProcesses>);

impl ProcessInfoProvider for SharedFake {
    fn start_time_ticks(&self, pid: u32) -> Option<u64> {
        self.0.starts.lock().unwrap().get(&pid).copied()
    }

    fn image_path(&self, pid: u32) -> Option<String> {
        self.0.images.lock().unwrap().get(&pid).cloned()
    }
}

#[test]
fn process_key_cache_gives_a_reused_pid_a_new_key_after_revalidation() {
    let fake = Arc::new(FakeProcesses::default());
    fake.set(100, 1_111, r"C:\apps\old.exe");
    let mut cache = ProcessKeyCache::new(SharedFake(Arc::clone(&fake)), Duration::from_secs(2));
    let t0 = Instant::now();
    let old = cache.resolve(100, t0);
    assert_eq!(old, pkey(100, 1_111));

    // PID 100 exits and is reused by a new process.
    fake.set(100, 2_222, r"C:\apps\new.exe");
    assert_eq!(cache.resolve(100, t0 + Duration::from_secs(1)), old);
    let new = cache.resolve(100, t0 + Duration::from_secs(3));
    assert_eq!(new, pkey(100, 2_222));
    assert_ne!(old, new);

    // Flows of the two processes never merge.
    let mut aggregator = FlowAggregator::default();
    let remote = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
    for (process, bytes) in [(old, 10), (new, 20)] {
        aggregator.record(FlowEvent {
            key: FlowKey {
                process,
                transport: Transport::Tcp,
                direction: Direction::Outbound,
                remote_ip: remote,
                remote_port: 443,
            },
            activity: FlowActivity::Sent { bytes },
            ts_unix_ms: 0,
        });
    }
    let mut live = aggregator.drain_live();
    live.sort_by_key(|(key, _)| key.process.start_time_ticks);
    assert_eq!(live.len(), 2);
    assert_eq!((live[0].1.bytes_sent, live[1].1.bytes_sent), (10, 20));
}

#[test]
fn exited_process_keeps_its_cached_key_and_unknown_pids_get_zero() {
    let fake = Arc::new(FakeProcesses::default());
    fake.set(200, 5, "a.exe");
    let mut cache = ProcessKeyCache::new(SharedFake(Arc::clone(&fake)), Duration::from_millis(10));
    let t0 = Instant::now();
    assert_eq!(cache.resolve(200, t0), pkey(200, 5));
    fake.remove(200);
    assert_eq!(
        cache.resolve(200, t0 + Duration::from_secs(1)),
        pkey(200, 5)
    );
    assert_eq!(cache.resolve(201, t0), pkey(201, 0));
}

#[test]
fn attributor_treats_a_reused_pid_as_a_different_app_instance() {
    let fake = Arc::new(FakeProcesses::default());
    // 2026-01-01T00:00:00Z as FILETIME ticks.
    let start_ticks: u64 = 116_444_736_000_000_000 + 1_767_225_600 * 10_000_000;
    fake.set(100, start_ticks, r"C:\apps\old.exe");
    let verified = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&verified);
    let mut attributor = AppAttributor::new(
        Box::new(SharedFake(Arc::clone(&fake))),
        Box::new(|| Ok(ServiceMap::default())),
        Some(Box::new(move |path: &str| {
            counter.fetch_add(1, Ordering::SeqCst);
            path.ends_with("old.exe").then(|| "Old Corp".to_string())
        })),
    );
    let now = Instant::now();
    let old_key = pkey(100, start_ticks);
    let created = attributor.resolve_all([old_key, old_key], now);
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].exe_path, r"C:\apps\old.exe");
    assert_eq!(created[0].signer.as_deref(), Some("Old Corp"));
    assert_eq!(created[0].first_seen.unix_timestamp(), 1_767_225_600);

    fake.set(100, start_ticks + 1, r"C:\apps\new.exe");
    assert!(attributor.resolve_all([old_key], now).is_empty(), "cached");
    let new_key = pkey(100, start_ticks + 1);
    let created = attributor.resolve_all([new_key], now);
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].exe_path, r"C:\apps\new.exe");
    assert_eq!(created[0].signer, None);

    let old_app = attributor.get(&old_key).unwrap().app.clone();
    let new_app = attributor.get(&new_key).unwrap().app.clone();
    assert_ne!(old_app.app_identity_id, new_app.app_identity_id);
    assert_eq!((old_app.pid, new_app.pid), (Some(100), Some(100)));
    assert_eq!(
        verified.load(Ordering::SeqCst),
        2,
        "one signer check per path"
    );

    // Same executable relaunched -> same stable app id, new process key.
    fake.set(300, 9, r"C:\APPS\OLD.EXE");
    attributor.resolve_all([pkey(300, 9)], now);
    assert_eq!(
        attributor.get(&pkey(300, 9)).unwrap().app.app_identity_id,
        old_app.app_identity_id
    );
    assert_eq!(
        verified.load(Ordering::SeqCst),
        2,
        "signer cache is case-insensitive"
    );
}

// ---------------------------------------------------------------------------
// System process classification
// ---------------------------------------------------------------------------

#[test]
fn system_sids_are_the_built_in_service_accounts_and_service_sids() {
    for sid in [
        "S-1-5-18",
        "S-1-5-19",
        "S-1-5-20",
        "s-1-5-18",
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
    ] {
        assert!(SystemProcessRule::is_system_sid(sid), "{sid}");
    }
    for sid in [
        "S-1-5-21-1004336348-1177238915-682003330-1001",
        "S-1-5-21-1004336348-1177238915-682003330-500",
        "S-1-5-32-544",
        "S-1-5-180",
        "S-1-5-80",
        "S-1-5-82-1-2-3",
        "",
    ] {
        assert!(!SystemProcessRule::is_system_sid(sid), "{sid}");
    }
}

#[test]
fn the_token_decides_and_the_windows_folder_is_only_the_fallback() {
    let rule = SystemProcessRule::new(Some(r"C:\Windows\"));
    let svchost = Some(r"C:\Windows\System32\svchost.exe");
    let user_app = Some(r"C:\Users\me\AppData\Local\app.exe");
    assert!(rule.classify(4, None, None), "System");
    assert!(rule.classify(0, Some("S-1-5-21-1-2-3-1001"), None), "Idle");
    assert!(rule.classify(900, Some("S-1-5-19"), user_app));
    assert!(!rule.classify(900, Some("S-1-5-21-1-2-3-1001"), svchost));
    assert!(rule.classify(900, None, svchost));
    assert!(!rule.classify(900, None, user_app));
    assert!(!rule.classify(900, None, None));
}

#[test]
fn the_windows_folder_prefix_is_case_insensitive_and_normalised() {
    let rule = SystemProcessRule::new(Some(r"C:\Windows"));
    for image in [
        r"c:\windows\system32\lsass.exe",
        r"\\?\C:\Windows\System32\lsass.exe",
        "C:/Windows/explorer.exe",
    ] {
        assert!(rule.is_under_system_root(image), "{image}");
    }
    for image in [
        r"C:\WindowsApps\app.exe",
        r"C:\Windows",
        r"D:\Windows\System32\x.exe",
        r"\Device\HarddiskVolume3\Windows\System32\x.exe",
    ] {
        assert!(!rule.is_under_system_root(image), "{image}");
    }
    assert!(!SystemProcessRule::new(None).is_under_system_root(r"C:\Windows\x.exe"));
    assert!(!SystemProcessRule::new(Some("  ")).is_under_system_root(r"\x.exe"));
}

#[test]
fn sids_format_like_convert_sid_to_string_sid() {
    assert_eq!(format_sid([0, 0, 0, 0, 0, 5], &[18]), "S-1-5-18");
    assert_eq!(
        format_sid([0, 0, 0, 0, 0, 5], &[21, 1, 2, 4_294_967_295]),
        "S-1-5-21-1-2-4294967295"
    );
    assert_eq!(format_sid([0, 0, 0, 0, 0, 1], &[0]), "S-1-1-0");
    assert_eq!(format_sid([1, 0, 0, 0, 0, 0], &[]), "S-1-0x010000000000");
}

#[test]
fn the_own_token_user_sid_is_read() {
    let pid = std::process::id();
    let sid = Win32ProcessInfo
        .token_user_sid(pkey(pid, 0))
        .expect("own token is readable");
    assert!(sid.starts_with("S-1-5-"), "{sid}");
    let started = Win32ProcessInfo.start_time_ticks(pid).expect("start time");
    assert_eq!(
        Win32ProcessInfo.token_user_sid(pkey(pid, started)),
        Some(sid)
    );
    assert_eq!(
        Win32ProcessInfo.token_user_sid(pkey(pid, started + 1)),
        None,
        "a different start time names another process"
    );
}

// ---------------------------------------------------------------------------
// svchost service mapping
// ---------------------------------------------------------------------------

fn service(name: &str, pid: u32) -> ServiceEntry {
    ServiceEntry {
        name: name.to_string(),
        pid,
    }
}

#[test]
fn service_map_groups_running_services_by_hosting_pid() {
    let map = ServiceMap::from_entries([
        service("RpcSs", 2_128),
        service("RpcEptMapper", 2_128),
        service("vmms", 3_000),
        service("BITS", 0),
        service("Stopped", 0),
    ]);
    assert_eq!(map.len(), 2, "stopped services (pid 0) are ignored");
    assert_eq!(map.services(2_128), ["RpcEptMapper", "RpcSs"]);
    assert_eq!(
        map.identity_service(2_128).as_deref(),
        Some("RpcEptMapper+RpcSs")
    );
    assert_eq!(map.services(3_000), ["vmms"]);
    assert_eq!(map.identity_service(3_000).as_deref(), Some("vmms"));
    assert!(map.services(0).is_empty());
    assert_eq!(map.identity_service(42), None);
}

#[test]
fn svchost_traffic_is_attributed_to_the_hosted_service() {
    const SVCHOST: &str = r"C:\Windows\System32\svchost.exe";
    let fake = Arc::new(FakeProcesses::default());
    fake.set(1_500, 1, SVCHOST);
    fake.set(1_600, 1, SVCHOST);
    fake.starts.lock().unwrap().insert(2_128, 1); // image inaccessible
    let mut attributor = AppAttributor::new(
        Box::new(SharedFake(Arc::clone(&fake))),
        Box::new(|| {
            Ok(ServiceMap::from_entries([
                service("Dnscache", 1_500),
                service("BITS", 1_600),
                service("RpcSs", 2_128),
                service("RpcEptMapper", 2_128),
            ]))
        }),
        None,
    );
    let now = Instant::now();
    attributor.resolve_all([pkey(1_500, 1), pkey(1_600, 1), pkey(2_128, 1)], now);

    let dns = attributor.get(&pkey(1_500, 1)).unwrap();
    assert_eq!(dns.app.display_name, "Dnscache");
    assert_eq!(dns.app.services, ["Dnscache"]);
    assert_eq!(dns.identity.windows_service.as_deref(), Some("Dnscache"));
    assert_eq!(
        dns.identity.id,
        AppIdentity::derive_id(SVCHOST, Some("Dnscache"), None)
    );
    let bits = attributor.get(&pkey(1_600, 1)).unwrap();
    assert_eq!(bits.app.display_name, "BITS");
    assert_ne!(bits.identity.id, dns.identity.id);

    let shared = attributor.get(&pkey(2_128, 1)).unwrap();
    assert_eq!(shared.app.services, ["RpcEptMapper", "RpcSs"]);
    assert_eq!(shared.app.exe_path, None);
    assert_eq!(
        shared.identity.id,
        AppIdentity::derive_id("", Some("RpcEptMapper+RpcSs"), None),
        "inaccessible image: identity from the service group, independent of pid"
    );
}

#[test]
fn live_service_enumeration_names_a_svchost_hosted_service() {
    let map = ServiceMap::load().expect("EnumServicesStatusExW works unelevated");
    let entries =
        uplink_collectors::network::windows::services::enumerate_active_services().unwrap();
    let (name, pid) = ["Dnscache", "RpcSs", "BITS", "EventLog"]
        .iter()
        .find_map(|wanted| {
            entries
                .iter()
                .find(|entry| entry.name.eq_ignore_ascii_case(wanted))
                .map(|entry| (entry.name.clone(), entry.pid))
        })
        .expect("a well-known svchost service is running");
    assert!(pid > 0);
    assert!(map.services(pid).contains(&name));

    let mut attributor = AppAttributor::windows(false);
    attributor.resolve_all([pkey(pid, 0)], Instant::now());
    let attribution = attributor.get(&pkey(pid, 0)).unwrap();
    assert!(
        attribution.app.services.contains(&name),
        "{:?}",
        attribution.app
    );
    assert!(attribution
        .identity
        .windows_service
        .as_deref()
        .is_some_and(|svc| svc.split('+').any(|s| s == name)));
}

// ---------------------------------------------------------------------------
// Degraded snapshot diffing
// ---------------------------------------------------------------------------

fn tcp(pid: u32, local_port: u16, remote: [u8; 4], remote_port: u16, state: u32) -> TcpRow {
    TcpRow {
        local_ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)),
        local_port,
        remote_ip: IpAddr::V4(Ipv4Addr::from(remote)),
        remote_port,
        state,
        pid,
    }
}

fn v4(octets: [u8; 4]) -> IpAddr {
    IpAddr::V4(Ipv4Addr::from(octets))
}

#[test]
fn snapshot_endpoints_infer_direction_and_drop_closed_rows() {
    let snapshot = TableSnapshot {
        tcp: vec![
            tcp(10, 50_000, REMOTE_V4, 443, MIB_TCP_STATE_ESTAB),
            tcp(20, 8_080, [0, 0, 0, 0], 0, MIB_TCP_STATE_LISTEN),
            tcp(20, 8_080, [10, 0, 0, 9], 51_000, MIB_TCP_STATE_ESTAB),
            tcp(30, 50_001, REMOTE_V4, 443, MIB_TCP_STATE_TIME_WAIT),
            tcp(0, 50_002, REMOTE_V4, 443, MIB_TCP_STATE_ESTAB),
        ],
        udp: vec![UdpRow {
            local_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            local_port: 5_353,
            pid: 40,
        }],
    };
    let endpoints = snapshot.endpoints();
    let expected: HashSet<Endpoint> = [
        Endpoint {
            pid: 10,
            transport: Transport::Tcp,
            direction: Direction::Outbound,
            local_port: 50_000,
            remote_ip: v4(REMOTE_V4),
            remote_port: 443,
        },
        Endpoint {
            pid: 20,
            transport: Transport::Tcp,
            direction: Direction::Inbound,
            local_port: 8_080,
            remote_ip: v4([0, 0, 0, 0]),
            remote_port: 8_080,
        },
        Endpoint {
            pid: 20,
            transport: Transport::Tcp,
            direction: Direction::Inbound,
            local_port: 8_080,
            remote_ip: v4([10, 0, 0, 9]),
            remote_port: 51_000,
        },
        Endpoint {
            pid: 40,
            transport: Transport::Udp,
            direction: Direction::Unknown,
            local_port: 5_353,
            remote_ip: v4([0, 0, 0, 0]),
            remote_port: 5_353,
        },
    ]
    .into_iter()
    .collect();
    assert_eq!(endpoints, expected);
}

#[test]
fn snapshot_diffs_become_connection_open_and_close() {
    let first = TableSnapshot {
        tcp: vec![
            tcp(10, 50_000, REMOTE_V4, 443, MIB_TCP_STATE_ESTAB),
            tcp(20, 8_080, [0, 0, 0, 0], 0, MIB_TCP_STATE_LISTEN),
        ],
        udp: vec![],
    };
    let second = TableSnapshot {
        tcp: vec![
            tcp(10, 50_001, [1, 1, 1, 1], 443, MIB_TCP_STATE_ESTAB),
            tcp(20, 8_080, [0, 0, 0, 0], 0, MIB_TCP_STATE_LISTEN),
        ],
        udp: vec![],
    };
    let resolve = |pid: u32| pkey(pid, u64::from(pid) * 10);
    let mut tracker = ConnectionTracker::default();
    let mut aggregator = FlowAggregator::default();

    let diff = tracker.apply(first.endpoints());
    assert_eq!(diff.opened.len(), 2);
    assert!(diff.closed.is_empty() && diff.still_open.is_empty());
    let events = diff.flow_events(resolve, 1_000);
    let activity = |events: &[FlowEvent], pid: u32| {
        events
            .iter()
            .filter(|event| event.key.process.pid == pid)
            .map(|event| event.activity)
            .collect::<Vec<_>>()
    };
    assert_eq!(activity(&events, 10), [FlowActivity::Connected]);
    assert_eq!(
        activity(&events, 20),
        [FlowActivity::Seen],
        "listeners are not connections"
    );
    assert_eq!(
        events[0].key.process.start_time_ticks,
        u64::from(events[0].key.process.pid) * 10
    );
    events
        .into_iter()
        .for_each(|event| aggregator.record(event));

    let diff = tracker.apply(second.endpoints());
    assert_eq!(diff.opened.len(), 1);
    assert_eq!(diff.opened[0].remote_ip, v4([1, 1, 1, 1]));
    assert_eq!(diff.closed.len(), 1);
    assert_eq!(diff.closed[0].remote_ip, v4(REMOTE_V4));
    assert_eq!(diff.still_open.len(), 1);
    assert_eq!(diff.still_open[0].pid, 20);
    let events = diff.flow_events(resolve, 3_000);
    assert_eq!(events.len(), 3);
    let closed: Vec<&FlowEvent> = events
        .iter()
        .filter(|event| event.key.remote_ip == v4(REMOTE_V4))
        .collect();
    assert_eq!(closed.len(), 1, "a closed endpoint only closes its key");
    assert_eq!(closed[0].activity, FlowActivity::Closed);
    assert_eq!(closed[0].key.process, resolve(10));
    events
        .into_iter()
        .for_each(|event| aggregator.record(event));
    assert_eq!(tracker.open_count(), 2);

    let mut flows = aggregator.drain_live();
    flows.sort_by_key(|(key, _)| (key.process.pid, key.remote_ip));
    let summary: Vec<(u32, IpAddr, u64, u64)> = flows
        .iter()
        .map(|(key, c)| (key.process.pid, key.remote_ip, c.connections, c.bytes_sent))
        .collect();
    assert_eq!(
        summary,
        [
            (10, v4([1, 1, 1, 1]), 1, 0),
            (10, v4(REMOTE_V4), 1, 0),
            (20, v4([0, 0, 0, 0]), 0, 0),
        ]
    );
}

/// The flow key has no local port, so one of two parallel connections to
/// the same remote closing must not close the key; the last one does.
#[test]
fn closed_is_emitted_only_when_no_parallel_endpoint_keeps_the_key_open() {
    let both = TableSnapshot {
        tcp: vec![
            tcp(10, 50_000, REMOTE_V4, 443, MIB_TCP_STATE_ESTAB),
            tcp(10, 50_001, REMOTE_V4, 443, MIB_TCP_STATE_ESTAB),
        ],
        udp: vec![],
    };
    let one = TableSnapshot {
        tcp: vec![tcp(10, 50_001, REMOTE_V4, 443, MIB_TCP_STATE_ESTAB)],
        udp: vec![],
    };
    let resolve = |pid: u32| pkey(pid, 1);
    let closed = |events: Vec<FlowEvent>| {
        events
            .into_iter()
            .filter(|event| event.activity == FlowActivity::Closed)
            .count()
    };
    let mut tracker = ConnectionTracker::default();
    tracker.apply(both.endpoints());
    assert_eq!(
        closed(tracker.apply(one.endpoints()).flow_events(resolve, 1)),
        0
    );
    assert_eq!(
        closed(tracker.apply(HashSet::new()).flow_events(resolve, 2)),
        1
    );
}

/// End to end over the degraded path: an open but silent table connection
/// stays in consecutive live views (it is only re-`Seen` every other 1s
/// window), and a closed one leaves the view on the next flush.
#[test]
fn table_connection_stays_listed_while_open_and_leaves_when_closed() {
    let open = TableSnapshot {
        tcp: vec![tcp(10, 50_000, REMOTE_V4, 443, MIB_TCP_STATE_ESTAB)],
        udp: vec![],
    };
    let resolve = |pid: u32| pkey(pid, 1);
    let mut tracker = ConnectionTracker::default();
    let mut aggregator = FlowAggregator::default();
    let prune_ms = NetworkSettings::default().live_idle_prune_ms();
    let mut poll = |snapshot: &TableSnapshot, ts: i64, aggregator: &mut FlowAggregator| {
        for event in tracker.apply(snapshot.endpoints()).flow_events(resolve, ts) {
            aggregator.record(event);
        }
    };
    poll(&open, 0, &mut aggregator);
    for second in 1..=30 {
        let now = second * 1_000;
        if second % 2 == 0 {
            poll(&open, now, &mut aggregator);
        }
        let live = aggregator.live_snapshot(now, prune_ms, |_| false);
        assert_eq!(live.len(), 1, "open connection listed at {now}ms");
        assert_eq!(live[0].idle_ms, None, "no byte counts: idle is unknown");
    }
    poll(&TableSnapshot::default(), 31_000, &mut aggregator);
    assert!(aggregator
        .live_snapshot(31_500, prune_ms, |_| false)
        .is_empty());
}

#[test]
fn degraded_live_view_reports_none_bytes_not_zero() {
    let source = TableFlowSource::new("connections only: test", Duration::from_secs(2));
    let caps = source.capabilities();
    assert_eq!(caps.mode, CollectionMode::ConnectionsOnly);
    assert!(!caps.byte_counts_available);
    assert_eq!(
        caps.degraded_reason.as_deref(),
        Some("connections only: test")
    );

    let key = FlowKey {
        process: pkey(10, 1),
        transport: Transport::Tcp,
        direction: Direction::Outbound,
        remote_ip: v4(REMOTE_V4),
        remote_port: 443,
    };
    let counters = FlowCounters {
        connections: 1,
        first_seen_unix_ms: 1,
        last_seen_unix_ms: 2,
        ..FlowCounters::default()
    };
    let hosts = HostResolver::default();
    let view = LiveViewBuilder.build(&[(key, counters)], app_ref, &hosts, &caps, 1_000, 5);
    let flow = &view.flows[0];
    assert_eq!((flow.bytes_sent, flow.bytes_recv), (None, None));
    assert_eq!((flow.tx_bps, flow.rx_bps), (None, None));
    assert_eq!(flow.connection_count, 1);
    assert_eq!(view.apps[0].bytes_sent, None);
    assert_eq!(view.capabilities, caps);
}

fn app_ref(key: &ProcessKey) -> AppRef {
    AppRef {
        app_identity_id: format!("app-{}", key.pid),
        display_name: format!("proc{}", key.pid),
        exe_path: None,
        pid: Some(key.pid),
        services: Vec::new(),
        systemd_unit: None,
        system_process: false,
    }
}

// ---------------------------------------------------------------------------
// Selection, health, hosts, activity
// ---------------------------------------------------------------------------

fn full_caps(events_lost: u64) -> NetworkCapabilities {
    NetworkCapabilities {
        mode: CollectionMode::Full,
        byte_counts_available: true,
        all_processes_visible: true,
        dns_names_available: true,
        service_attribution_available: true,
        events_lost,
        degraded_reason: None,
        geoip: Default::default(),
    }
}

#[test]
fn selection_never_starts_etw_unprivileged_and_falls_back_with_a_reason() {
    let selector = SourceSelector;
    let degraded = selector.initial(PrivilegeMode::Degraded);
    assert_eq!(degraded.kind, SourceKind::ConnectionTable);
    assert!(degraded
        .degraded_reason
        .unwrap()
        .contains("connections only"));

    let privileged = selector.initial(PrivilegeMode::Privileged);
    assert_eq!(privileged.kind, SourceKind::Etw);
    assert_eq!(privileged.degraded_reason, None);

    let fallback =
        selector.after_etw_failure(&SourceError::PermissionDenied("Access is denied".into()));
    assert_eq!(fallback.kind, SourceKind::ConnectionTable);
    let reason = fallback.degraded_reason.unwrap();
    assert!(reason.contains("ArcaneUplink-Net") && reason.contains("permission denied"));
}

#[test]
fn health_surfaces_events_lost_and_degraded_mode() {
    let selector = SourceSelector;
    assert_eq!(
        selector.health(&full_caps(0), None),
        CollectorHealth::Healthy
    );
    // Lifetime losses are info only; health follows the recent-window note.
    assert_eq!(
        selector.health(&full_caps(3), None),
        CollectorHealth::Healthy
    );
    match selector.health(&full_caps(3), Some("ETW events lost in the last 10 min: 3")) {
        CollectorHealth::Degraded { reason } => {
            assert!(reason.contains("ETW events lost in the last 10 min: 3"))
        }
        other => panic!("{other:?}"),
    }
    let table = TableFlowSource::new("connections only: x", Duration::from_secs(1));
    match selector.health(&table.capabilities(), Some("persistence errors: 1")) {
        CollectorHealth::Degraded { reason } => {
            assert!(reason.contains("connections only") && reason.contains("persistence"))
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        selector.health(&NetworkCapabilities::unavailable("stopped"), None),
        CollectorHealth::Unavailable { .. }
    ));
}

#[test]
fn host_resolver_prefers_observed_dns_over_reverse_dns() {
    let mut hosts = HostResolver::default();
    let ip = v4(REMOTE_V4);
    let other = v4([1, 1, 1, 1]);
    hosts.record_enrichment(
        ip,
        uplink_proto::reachability::HopEnrichment {
            rdns: Some("rdns.example".into()),
            ..Default::default()
        },
    );
    assert_eq!(
        hosts.endpoint(ip, 443, 0).host_source,
        HostSource::ReverseDns
    );
    hosts.observe_dns(&uplink_collectors::network::common::DnsObservation {
        pid: Some(1),
        query: "www.example.com".into(),
        answers: vec![ip],
        ttl_secs: 300,
        ts_unix_ms: 0,
    });
    let endpoint = hosts.endpoint(ip, 443, 1);
    assert_eq!(endpoint.host.as_deref(), Some("www.example.com"));
    assert_eq!(endpoint.host_source, HostSource::DnsObserved);
    let unlabeled = hosts.endpoint(other, 443, 1);
    assert_eq!(
        (unlabeled.host, unlabeled.host_source),
        (None, HostSource::None)
    );
    assert_eq!(
        hosts.needs_enrichment([ip, other, other, v4([0, 0, 0, 0])]),
        vec![other],
        "already-enriched, duplicate and unspecified addresses are skipped"
    );
}

#[test]
fn activity_detector_announces_new_apps_once_and_threshold_transitions() {
    let caps = full_caps(0);
    let hosts = HostResolver::default();
    let key = FlowKey {
        process: pkey(10, 1),
        transport: Transport::Tcp,
        direction: Direction::Outbound,
        remote_ip: v4(REMOTE_V4),
        remote_port: 443,
    };
    let window = |bytes_sent: u64| {
        let counters = FlowCounters {
            bytes_sent,
            ..FlowCounters::default()
        };
        LiveViewBuilder.build(&[(key, counters)], app_ref, &hosts, &caps, 1_000, 7)
    };
    let settings = NetworkSettings {
        bandwidth_thresholds: vec![BandwidthThreshold {
            app_identity_id: None,
            direction: Direction::Outbound,
            bps: 1_000,
            source: Default::default(),
        }],
        ..NetworkSettings::default()
    };
    let mut detector = ActivityDetector::new(["app-99".to_string()]);

    let events = detector.detect(&window(5_000), &settings);
    assert!(
        matches!(events[0], ActivityEvent::NewAppConnection { ref app, .. } if app.pid == Some(10))
    );
    assert!(matches!(
        events[1],
        ActivityEvent::BandwidthThresholdCrossed { above: true, observed_bps, .. } if observed_bps == 5_000.0
    ));
    assert_eq!(events.len(), 2);
    assert!(detector.detect(&window(6_000), &settings).is_empty());
    let events = detector.detect(&window(10), &settings);
    assert!(matches!(
        events[..],
        [ActivityEvent::BandwidthThresholdCrossed { above: false, .. }]
    ));

    // Degraded views (no byte counts) never produce threshold signals.
    let mut degraded_caps = caps.clone();
    degraded_caps.byte_counts_available = false;
    let degraded = LiveViewBuilder.build(
        &[(key, FlowCounters::default())],
        app_ref,
        &hosts,
        &degraded_caps,
        1_000,
        8,
    );
    assert!(detector.detect(&degraded, &settings).is_empty());
}

// ---------------------------------------------------------------------------
// Live (unelevated): connection tables and end-to-end degraded monitor
// ---------------------------------------------------------------------------

#[test]
fn live_signer_lookup_reads_embedded_signatures_only() {
    use uplink_collectors::network::windows::signer::authenticode_signer;

    let own_exe = std::env::current_exe().unwrap();
    assert_eq!(
        authenticode_signer(own_exe.to_str().unwrap()),
        None,
        "unsigned test binary"
    );
    assert_eq!(authenticode_signer(r"C:\does\not\exist.exe"), None);
    let git_bash = r"C:\Program Files\Git\git-bash.exe";
    if std::path::Path::new(git_bash).exists() {
        let signer = authenticode_signer(git_bash);
        assert!(
            signer
                .as_deref()
                .is_some_and(|name| name.contains("Johannes Schindelin")),
            "{signer:?}"
        );
    }
}

#[test]
fn live_tcp_table_reports_this_process_listener_with_correct_port() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let snapshot = TableSnapshot::capture().unwrap();
    let row = snapshot
        .tcp
        .iter()
        .find(|row| row.pid == std::process::id() && row.local_port == port)
        .expect("own listener visible");
    assert_eq!(row.state, MIB_TCP_STATE_LISTEN);
    assert_eq!(row.local_ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert!(!snapshot.udp.is_empty());
}

#[derive(Default)]
struct MemoryStore {
    identities: Mutex<Vec<AppIdentity>>,
    rollups: Mutex<Vec<FlowRollup>>,
}

#[async_trait]
impl FlowPersistence for MemoryStore {
    async fn upsert_identity(&self, identity: AppIdentity) -> Result<(), PersistError> {
        self.identities.lock().unwrap().push(identity);
        Ok(())
    }

    async fn record_rollups(&self, rows: Vec<FlowRollup>) -> Result<(), PersistError> {
        self.rollups.lock().unwrap().extend(rows);
        Ok(())
    }

    async fn query_flows(
        &self,
        _query: EventQuery,
        _app_identity_id: Option<String>,
    ) -> Result<Vec<FlowRollup>, PersistError> {
        Ok(self.rollups.lock().unwrap().clone())
    }

    async fn traffic_history(
        &self,
        app_identity_id: Option<String>,
        _query: HistoryQuery,
    ) -> Result<TrafficHistory, PersistError> {
        Ok(TrafficHistory {
            app_identity_id,
            tx_bps: Vec::new(),
            rx_bps: Vec::new(),
        })
    }

    async fn list_apps(
        &self,
        _query: EventQuery,
    ) -> Result<Vec<uplink_proto::network::AppRef>, PersistError> {
        Ok(Vec::new())
    }

    async fn map_snapshot(&self, query: MapSnapshotQuery) -> Result<MapSnapshot, PersistError> {
        Ok(MapSnapshot {
            at_unix_ms: query.at_unix_ms,
            window_ms: query.window_ms,
            flows: Vec::new(),
            total_endpoints: 42,
            truncated: true,
            oldest_unix_ms: Some(7),
        })
    }

    async fn map_activity(&self, query: MapActivityQuery) -> Result<MapActivity, PersistError> {
        Ok(MapActivity {
            bucket_ms: query.bucket_ms(),
            points: vec![ActivityPoint {
                bucket_start_unix_ms: query.range.start_unix_ms,
                bytes: Some(9),
                entries: 3,
            }],
            oldest_unix_ms: Some(7),
        })
    }

    async fn flow_table(
        &self,
        query: uplink_proto::network::FlowTableQuery,
    ) -> Result<uplink_proto::network::FlowTable, PersistError> {
        Ok(uplink_proto::network::FlowTable {
            range: query.range,
            flows: Vec::new(),
            total_endpoints: 0,
            truncated: false,
            oldest_unix_ms: None,
        })
    }

    async fn known_app_ids(&self) -> Result<Vec<String>, PersistError> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn map_commands_return_the_store_result() {
    let store = Arc::new(MemoryStore::default());
    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
    let parts = build(&ctx, store as Arc<dyn FlowPersistence>).unwrap();
    let bctx = BackendContext::in_process();

    let snapshot = parts
        .backend
        .handle(
            Command::Read(ReadCommand::MapSnapshot {
                query: MapSnapshotQuery::new(600_000, 300_000, 10),
            }),
            &bctx,
        )
        .await
        .unwrap();
    let Response::MapSnapshot(snapshot) = snapshot else {
        panic!("expected a map snapshot, got {snapshot:?}");
    };
    assert_eq!(
        (
            snapshot.at_unix_ms,
            snapshot.total_endpoints,
            snapshot.oldest_unix_ms
        ),
        (600_000, 42, Some(7))
    );

    let query = MapActivityQuery::new(TimeRange::new(0, 3_600_000), 200);
    let activity = parts
        .backend
        .handle(Command::Read(ReadCommand::MapActivity { query }), &bctx)
        .await
        .unwrap();
    let Response::MapActivity(activity) = activity else {
        panic!("expected map activity, got {activity:?}");
    };
    assert_eq!(activity.bucket_ms, 60_000);
    assert_eq!(activity.points[0].entries, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn degraded_monitor_attributes_a_live_curl_connection_end_to_end() {
    // Local server that accepts and never answers, keeping curl's
    // connection established.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let accepted = listener.accept();
        let _ = release_rx.recv_timeout(Duration::from_secs(60));
        drop(accepted);
    });
    let mut curl = std::process::Command::new(r"C:\Windows\System32\curl.exe")
        .args(["-s", "-o", "NUL", "--max-time", "60"])
        .arg(format!("http://127.0.0.1:{port}/"))
        .spawn()
        .expect("in-box curl.exe");
    let curl_pid = curl.id();

    let store = Arc::new(MemoryStore::default());
    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
    let parts = build(&ctx, Arc::clone(&store) as Arc<dyn FlowPersistence>).unwrap();
    let collector = Arc::clone(&parts.collectors[0]);
    assert_eq!(collector.name(), COLLECTOR_NAME);
    collector.start().await.unwrap();

    let bctx = BackendContext::in_process();
    let deadline = Instant::now() + Duration::from_secs(20);
    let view = loop {
        let Response::Live(view) = parts
            .backend
            .handle(Command::Read(ReadCommand::Live), &bctx)
            .await
            .unwrap()
        else {
            panic!("expected live view");
        };
        let has_curl = view.flows.iter().any(|flow| {
            flow.app.pid == Some(curl_pid)
                && flow.remote.ip == IpAddr::V4(Ipv4Addr::LOCALHOST)
                && flow.remote.port == port
        });
        if has_curl || Instant::now() > deadline {
            break view;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };

    let health = collector.health();
    collector.stop().await.unwrap();
    let _ = release_tx.send(());
    let _ = curl.kill();
    let _ = curl.wait();
    let _ = server.join();

    let curl_flow = view
        .flows
        .iter()
        .find(|flow| {
            flow.app.pid == Some(curl_pid)
                && flow.remote.ip == IpAddr::V4(Ipv4Addr::LOCALHOST)
                && flow.remote.port == port
        })
        .unwrap_or_else(|| panic!("curl pid {curl_pid} -> 127.0.0.1:{port} not in {view:#?}"));
    assert_eq!(curl_flow.transport, Transport::Tcp);
    assert_eq!(curl_flow.direction, Direction::Outbound);
    assert_eq!((curl_flow.bytes_sent, curl_flow.bytes_recv), (None, None));
    assert!(curl_flow
        .app
        .exe_path
        .as_deref()
        .is_some_and(|path| path.to_ascii_lowercase().ends_with("curl.exe")));
    assert_eq!(curl_flow.app.display_name.to_ascii_lowercase(), "curl.exe");

    let own_listener = view.flows.iter().find(|flow| {
        flow.app.pid == Some(std::process::id())
            && flow.remote.ip.is_unspecified()
            && flow.remote.port == port
    });
    assert!(
        own_listener.is_some_and(|flow| flow.direction == Direction::Inbound),
        "test listener visible as inbound endpoint"
    );

    assert_eq!(view.capabilities.mode, CollectionMode::ConnectionsOnly);
    assert!(!view.capabilities.byte_counts_available);
    assert!(view.capabilities.degraded_reason.is_some());
    assert!(
        matches!(health, CollectorHealth::Degraded { ref reason } if reason.contains("connections only"))
    );
    assert!(store
        .identities
        .lock()
        .unwrap()
        .iter()
        .any(|identity| identity.id == curl_flow.app.app_identity_id));
    // Shutdown flushes the open rollup bucket with byte counts as None.
    let rollups = store.rollups.lock().unwrap();
    let curl_rollup = rollups
        .iter()
        .find(|row| row.app_identity_id == curl_flow.app.app_identity_id && row.remote.port == port)
        .expect("curl rollup persisted on stop");
    assert_eq!(
        (curl_rollup.bytes_sent, curl_rollup.bytes_recv),
        (None, None)
    );
    assert_eq!(curl_rollup.connection_count, 1);
}

async fn live_view(backend: &SharedBackend<Command, Topic>, bctx: &BackendContext) -> LiveView {
    match backend
        .handle(Command::Read(ReadCommand::Live), bctx)
        .await
        .unwrap()
    {
        Response::Live(view) => view,
        other => panic!("expected live view, got {other:?}"),
    }
}

/// A collector restart must not blank the live view: stopping keeps the
/// last flows (with "unavailable" capabilities) and the restarted collector
/// flushes at once from the carried open set. Also proves the idle prune
/// threshold goes through Configure, clamped to its bounds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn degraded_monitor_restart_keeps_the_live_view_and_takes_the_idle_threshold() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let own = |view: &LiveView| {
        view.flows.iter().any(|flow| {
            flow.app.pid == Some(std::process::id())
                && flow.remote.ip.is_unspecified()
                && flow.remote.port == port
        })
    };

    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
    // Signer lookups make attribution (and so each flush) slow and are not
    // what this test is about.
    let monitor = Arc::new(WindowsNetworkMonitor::new(
        &ctx,
        Arc::new(MemoryStore::default()),
        MonitorOptions {
            resolve_signers: false,
            ..MonitorOptions::default()
        },
    ));
    let collector: Arc<dyn Collector> = monitor.clone();
    let backend: SharedBackend<Command, Topic> = monitor;
    let bctx = BackendContext::in_process();

    let ack = backend
        .handle(
            Command::Configure(ConfigureCommand::SetSettings(NetworkSettings {
                live_idle_prune_secs: 1,
                ..NetworkSettings::default()
            })),
            &bctx,
        )
        .await
        .unwrap();
    assert_eq!(ack, Response::Ack);
    let Response::Settings(saved) = backend
        .handle(Command::Read(ReadCommand::Settings), &bctx)
        .await
        .unwrap()
    else {
        panic!("expected settings");
    };
    assert_eq!(saved.live_idle_prune_secs, 5, "clamped to the minimum");

    collector.start().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut view = live_view(&backend, &bctx).await;
    while !own(&view) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
        view = live_view(&backend, &bctx).await;
    }
    assert!(own(&view), "own listener visible after start");

    // The restarted collector gets the longest live period, so that only the
    // immediate first flush can arrive within the wait below.
    let ack = backend
        .handle(
            Command::Configure(ConfigureCommand::SetSettings(NetworkSettings {
                live_interval_ms: MAX_LIVE_INTERVAL_MS,
                live_idle_prune_secs: 1,
                ..NetworkSettings::default()
            })),
            &bctx,
        )
        .await
        .unwrap();
    assert_eq!(ack, Response::Ack);

    collector.stop().await.unwrap();
    let stopped = live_view(&backend, &bctx).await;
    assert!(own(&stopped), "stop keeps the last flows");
    assert_eq!(stopped.capabilities.mode, CollectionMode::Unavailable);

    collector.start().await.unwrap();
    let restarted = live_view(&backend, &bctx).await;
    assert!(own(&restarted), "restart does not blank the view");
    let started = Instant::now();
    let mut flushed = restarted;
    while flushed.ts_unix_ms == stopped.ts_unix_ms && started.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(10)).await;
        flushed = live_view(&backend, &bctx).await;
    }
    assert!(
        flushed.ts_unix_ms > stopped.ts_unix_ms,
        "first flush after a start is immediate, not one period later"
    );
    assert_eq!(flushed.capabilities.mode, CollectionMode::ConnectionsOnly);
    assert!(own(&flushed), "first flush lists the carried open set");
    collector.stop().await.unwrap();
    drop(listener);
}

/// Enricher whose lookups never finish.
#[derive(Default)]
struct BlockedEnricher {
    calls: AtomicUsize,
}

#[async_trait]
impl uplink_collectors::service::Enricher for BlockedEnricher {
    async fn enrich(&self, _ips: &[IpAddr]) -> Vec<uplink_proto::reachability::HopEnrichment> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::future::pending().await
    }
}

/// Slow reverse DNS must not hold up the pump: the live view keeps getting
/// new timestamps while an enrichment batch never returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocked_enricher_does_not_stop_the_live_view_advancing() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let _client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let enricher = Arc::new(BlockedEnricher::default());
    let mut ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
    ctx.enricher = enricher.clone();
    let monitor = Arc::new(WindowsNetworkMonitor::new(
        &ctx,
        Arc::new(MemoryStore::default()),
        MonitorOptions {
            resolve_signers: false,
            ..MonitorOptions::default()
        },
    ));
    let collector: Arc<dyn Collector> = monitor.clone();
    let backend: SharedBackend<Command, Topic> = monitor;
    let bctx = BackendContext::in_process();
    backend
        .handle(
            Command::Configure(ConfigureCommand::SetSettings(NetworkSettings {
                live_interval_ms: 500,
                ..NetworkSettings::default()
            })),
            &bctx,
        )
        .await
        .unwrap();
    collector.start().await.unwrap();

    let deadline = Instant::now() + Duration::from_secs(20);
    while enricher.calls.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        enricher.calls.load(Ordering::SeqCst) > 0,
        "the loopback connection must reach the enricher"
    );

    let blocked_at = live_view(&backend, &bctx).await.ts_unix_ms;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut later = blocked_at;
    while later < blocked_at + 1_500 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        later = live_view(&backend, &bctx).await.ts_unix_ms;
    }
    assert!(
        later >= blocked_at + 1_500,
        "live view stalled behind enrichment: {blocked_at} -> {later}"
    );
    collector.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_subscriber_gets_no_frame_before_the_first_flush() {
    let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
    let monitor = Arc::new(WindowsNetworkMonitor::new(
        &ctx,
        Arc::new(MemoryStore::default()),
        MonitorOptions {
            resolve_signers: false,
            ..MonitorOptions::default()
        },
    ));
    let collector: Arc<dyn Collector> = monitor.clone();
    let backend: SharedBackend<Command, Topic> = monitor;
    let bctx = BackendContext::in_process();
    let mut live = backend
        .subscribe(Topic::Live { interval_ms: 500 }, &bctx)
        .await
        .unwrap();

    let early = tokio::time::timeout(Duration::from_millis(1_200), live.recv()).await;
    assert!(early.is_err(), "no frame before the first flush: {early:?}");

    collector.start().await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), live.recv())
        .await
        .expect("a frame after the first flush")
        .expect("open stream");
    let uplink_proto::network::Event::Live(view) = first else {
        panic!("expected a live frame");
    };
    assert_eq!(view.capabilities.mode, CollectionMode::ConnectionsOnly);
    collector.stop().await.unwrap();
}
