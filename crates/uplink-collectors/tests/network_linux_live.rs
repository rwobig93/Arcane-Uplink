//! Live kernel tests for the Linux network collector. No-ops
//! unless `UPLINK_NET_LINUX_LIVE` is set; run via `docker/ebpf-build/run.sh`:
//!
//! - `live-ebpf`: `UPLINK_NET_LINUX_LIVE=ebpf`, privileged container with
//!   host pid/cgroup namespaces and `UPLINK_EBPF_OBJECT` set;
//! - `live-degraded`: `UPLINK_NET_LINUX_LIVE=degraded`, unprivileged
//!   container, test binary run as uid 1000 with no capabilities.
#![allow(clippy::unwrap_used)]
#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_collectors::error::PersistError;
use uplink_collectors::network::common::{
    DnsObserver, FlowActivity, FlowEvent, FlowPersistence, FlowSource,
};
use uplink_collectors::network::linux::dns::capture::RawDnsCapture;
use uplink_collectors::network::linux::dns::resolved::ResolvedMonitorObserver;
use uplink_collectors::network::linux::ebpf::btf::{resolve_offsets, Btf};
use uplink_collectors::network::linux::ebpf::{object, AttachMode, EbpfFlowSource};
use uplink_collectors::network::linux::identity::AppResolver;
use uplink_collectors::network::linux::probe::{EnvProbe, FlowBackend, SourcePlan};
use uplink_collectors::network::linux::procfs::ProcFs;
use uplink_collectors::network::linux::sockets::sock_diag::{SockDiagTable, AF_INET6, IPPROTO_TCP};
use uplink_collectors::network::linux::sockets::SocketTableSource;
use uplink_collectors::network::service;
use uplink_collectors::service::{BackendContext, PillarBuildContext};
use uplink_core::collector::{CollectorHealth, PrivilegeMode};
use uplink_core::identity::AppIdentity;
use uplink_proto::network::{
    CollectionMode, Command as NetCommand, Direction, FlowRollup, ReadCommand, Response,
    TrafficHistory,
};
use uplink_proto::query::{EventQuery, HistoryQuery};

fn live(mode: &str) -> bool {
    let enabled = std::env::var("UPLINK_NET_LINUX_LIVE").is_ok_and(|m| m == mode);
    if !enabled {
        eprintln!("skipped: set UPLINK_NET_LINUX_LIVE={mode}");
    }
    enabled
}

struct Iperf {
    server_pid: u32,
    client_pid: u32,
    sent: u64,
    received: u64,
    gbps: f64,
}

fn spawn(cmd: &str, args: &[&str]) -> Child {
    Command::new(cmd)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("spawning {cmd}: {e}"))
}

/// One iperf3 TCP run over loopback; `extra` e.g. `["-b", "2G"]`.
fn run_iperf(port: u16, secs: u32, extra: &[&str], mid_run: impl FnOnce()) -> Iperf {
    let port_s = port.to_string();
    let mut server = spawn("iperf3", &["-s", "-1", "-p", &port_s]);
    std::thread::sleep(Duration::from_millis(500));
    let secs_s = secs.to_string();
    let mut args = vec!["-c", "127.0.0.1", "-p", &port_s, "-t", &secs_s, "-J"];
    args.extend_from_slice(extra);
    let mut client = spawn("iperf3", &args);
    let client_pid = client.id();
    std::thread::sleep(Duration::from_secs(u64::from(secs) / 2));
    mid_run();
    let mut json = String::new();
    client
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut json)
        .unwrap();
    assert!(
        client.wait().unwrap().success(),
        "iperf3 client failed: {json}"
    );
    let _ = server.wait();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let sent = v["end"]["sum_sent"]["bytes"].as_u64().unwrap();
    let received = v["end"]["sum_received"]["bytes"].as_u64().unwrap();
    Iperf {
        server_pid: server.id(),
        client_pid,
        sent,
        received,
        gbps: v["end"]["sum_sent"]["bits_per_second"].as_f64().unwrap() / 1e9,
    }
}

fn drain(rx: &mut mpsc::Receiver<FlowEvent>) -> Vec<FlowEvent> {
    let mut out = Vec::new();
    while let Ok(event) = rx.try_recv() {
        out.push(event);
    }
    out
}

fn bytes(events: &[FlowEvent], pid: u32, filter: impl Fn(&FlowEvent) -> bool, sent: bool) -> u64 {
    events
        .iter()
        .filter(|e| e.key.process.pid == pid && filter(e))
        .map(|e| match (e.activity, sent) {
            (FlowActivity::Sent { bytes }, true) | (FlowActivity::Received { bytes }, false) => {
                bytes
            }
            _ => 0,
        })
        .sum()
}

fn assert_within(label: &str, observed: u64, expected: u64, pct: f64) {
    let err = (observed as f64 - expected as f64).abs() / expected as f64 * 100.0;
    eprintln!("{label}: observed={observed} expected={expected} error={err:.3}%");
    assert!(err <= pct, "{label} off by {err:.3}% (> {pct}%)");
}

fn self_cpu_secs() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let rest = &stat[stat.rfind(')').unwrap() + 1..];
    let f: Vec<&str> = rest.split_ascii_whitespace().collect();
    (f[11].parse::<f64>().unwrap() + f[12].parse::<f64>().unwrap()) / 100.0
}

async fn start_ebpf() -> (EbpfFlowSource, mpsc::Receiver<FlowEvent>) {
    let obj = object::locate().expect("UPLINK_EBPF_OBJECT must point at the built object");
    let source = EbpfFlowSource::new(obj, AppResolver::default().shared(), ProcFs::default());
    let (tx, rx) = mpsc::channel(1 << 20);
    source.start(tx).await.expect("eBPF source start");
    for report in source.reports() {
        eprintln!("hook {} -> {:?}", report.kernel_fn, report.result);
    }
    (source, rx)
}

// ---- privileged eBPF --------------------------------------------------------

#[test]
fn ebpf_btf_offsets_resolve_on_running_kernel() {
    if !live("ebpf") {
        return;
    }
    let btf = Btf::from_sys_fs().unwrap();
    let offsets = resolve_offsets(&btf).unwrap();
    eprintln!("{} BTF types; offsets {offsets:?}", btf.type_count());
    assert_eq!(offsets.valid, 1);
    assert_eq!(offsets.has_ipv6, 1);
    assert_eq!(
        (offsets.skc_daddr, offsets.skc_rcv_saddr, offsets.skc_family),
        (0, 4, 16)
    );
}

#[test]
fn ebpf_probe_selects_ebpf() {
    if !live("ebpf") {
        return;
    }
    let probe = EnvProbe::gather(&ProcFs::default(), object::locate().is_some());
    let plan = SourcePlan::select(&probe, PrivilegeMode::Privileged);
    eprintln!("{probe:?}\n{plan:?}");
    assert_eq!(plan.flow[0], FlowBackend::Ebpf, "{:?}", plan.ebpf_blockers);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ebpf_attributes_iperf3_within_5pct() {
    if !live("ebpf") {
        return;
    }
    let (source, mut rx) = start_ebpf().await;
    let forced = std::env::var_os("UPLINK_EBPF_FORCE_KPROBE").is_some();
    for report in source
        .reports()
        .iter()
        .filter(|r| r.kernel_fn.starts_with("tcp_"))
    {
        let expected = if forced {
            AttachMode::KProbe
        } else if report.kernel_fn == "tcp_sendmsg" {
            AttachMode::FExit
        } else {
            AttachMode::FEntry
        };
        assert_eq!(report.result, Ok(expected));
    }
    let cpu_before = self_cpu_secs();
    let wall = Instant::now();
    let run = tokio::task::spawn_blocking(|| run_iperf(5299, 10, &[], || {}))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    let cpu_pct = (self_cpu_secs() - cpu_before) / wall.elapsed().as_secs_f64() * 100.0;
    let events = drain(&mut rx);
    source.stop().await.unwrap();

    eprintln!(
        "iperf3 {:.1} Gbit/s; loader process CPU {cpu_pct:.2}% of one core",
        run.gbps
    );
    assert!(run.gbps >= 1.0, "load test must run at >= 1 Gbit/s");
    let to_port = |e: &FlowEvent| e.key.remote_port == 5299;
    assert_within(
        "client tx (fexit tcp_sendmsg)",
        bytes(&events, run.client_pid, to_port, true),
        run.sent,
        5.0,
    );
    assert_within(
        "server rx (tcp_cleanup_rbuf)",
        bytes(&events, run.server_pid, |_| true, false),
        run.received,
        5.0,
    );
    let client_flow = events
        .iter()
        .find(|e| e.key.process.pid == run.client_pid && to_port(e))
        .unwrap();
    assert_eq!(client_flow.key.direction, Direction::Outbound);
    assert!(client_flow.key.process.start_time_ticks > 0);
    let server_flow = events
        .iter()
        .find(|e| e.key.process.pid == run.server_pid)
        .unwrap();
    assert_eq!(
        server_flow.key.direction,
        Direction::Inbound,
        "set by the BTF tracepoint"
    );
    assert_ne!(server_flow.key.remote_port, 0, "ports present");
    assert!(events
        .iter()
        .any(|e| e.key.process.pid == run.client_pid && e.activity == FlowActivity::Connected));
    assert!(cpu_pct < 2.0, "collector CPU {cpu_pct:.2}%");
}

/// Minimal HTTP server returning `size` bytes once.
fn http_once(size: usize) -> (u16, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
            line.clear();
        }
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let chunk = vec![b'x'; 64 * 1024];
        let mut left = size;
        while left > 0 {
            let n = left.min(chunk.len());
            stream.write_all(&chunk[..n]).unwrap();
            left -= n;
        }
    });
    (port, handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ebpf_attributes_curl_and_udp_with_ports() {
    if !live("ebpf") {
        return;
    }
    let (source, mut rx) = start_ebpf().await;
    let (port, server) = http_once(50 * 1024 * 1024);
    let url = format!("http://127.0.0.1:{port}/blob");
    let curl = tokio::task::spawn_blocking(move || {
        let child = Command::new("curl")
            .args([
                "-s",
                "-o",
                "/dev/null",
                "-w",
                "%{size_download} %{size_header}",
                &url,
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let out = child.wait_with_output().unwrap();
        (pid, String::from_utf8(out.stdout).unwrap())
    })
    .await
    .unwrap();
    server.join().unwrap();

    // UDP: unconnected IPv4 sendto (msg_name path), connected IPv6.
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    let rx6 = UdpSocket::bind("[::1]:0").unwrap();
    let tx6 = UdpSocket::bind("[::1]:0").unwrap();
    tx6.connect(rx6.local_addr().unwrap()).unwrap();
    let datagram = [1u8; 1_200];
    let mut buf = [0u8; 2_048];
    for _ in 0..1_000 {
        sender
            .send_to(&datagram, receiver.local_addr().unwrap())
            .unwrap();
        receiver.recv_from(&mut buf).unwrap();
        tx6.send(&datagram).unwrap();
        rx6.recv_from(&mut buf).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    let events = drain(&mut rx);
    source.stop().await.unwrap();

    let (curl_pid, written) = curl;
    let sizes: Vec<u64> = written
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    assert_within(
        "curl rx",
        bytes(&events, curl_pid, |e| e.key.remote_port == port, false),
        sizes[0] + sizes[1],
        5.0,
    );

    let me = std::process::id();
    let recv_port = receiver.local_addr().unwrap().port();
    let send_port = sender.local_addr().unwrap().port();
    assert_within(
        "udp4 sendto tx",
        bytes(&events, me, |e| e.key.remote_port == recv_port, true),
        1_200_000,
        5.0,
    );
    assert_within(
        "udp4 recv rx",
        bytes(&events, me, |e| e.key.remote_port == send_port, false),
        1_200_000,
        5.0,
    );
    let rx6_port = rx6.local_addr().unwrap().port();
    let v6 = |e: &FlowEvent| {
        e.key.remote_port == rx6_port
            && e.key.remote_ip == IpAddr::from(std::net::Ipv6Addr::LOCALHOST)
    };
    assert_within(
        "udp6 connected tx",
        bytes(&events, me, v6, true),
        1_200_000,
        5.0,
    );
}

/// Pins the calling thread to `cpu`; best effort.
fn pin_to_cpu(cpu: usize) {
    // SAFETY: zeroed cpu_set_t is a valid empty set; pid 0 is this thread.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut set);
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
    }
}

/// One UDP flow written from a thread per CPU at once: every CPU updates
/// the same map entry, so the totals only match if the kernel-side adds
/// neither lose nor double-count concurrent updates.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ebpf_counts_concurrent_sends_on_one_flow_exactly() {
    if !live("ebpf") {
        return;
    }
    let (source, mut rx) = start_ebpf().await;
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    let target = receiver.local_addr().unwrap();
    let sender = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    let threads = cpus.clamp(4, 32);
    let start = Arc::new(std::sync::Barrier::new(threads));
    let workers: Vec<_> = (0..threads)
        .map(|i| {
            let (sender, start) = (sender.clone(), start.clone());
            std::thread::spawn(move || {
                pin_to_cpu(i % cpus);
                let datagram = [7u8; 512];
                let (mut bytes, mut calls) = (0u64, 0u64);
                start.wait();
                for _ in 0..20_000 {
                    if let Ok(n) = sender.send_to(&datagram, target) {
                        bytes += n as u64;
                        calls += 1;
                    }
                }
                (bytes, calls)
            })
        })
        .collect();
    let (sent, calls) = workers
        .into_iter()
        .map(|w| w.join().unwrap())
        .fold((0, 0), |(b, c), (wb, wc)| (b + wb, c + wc));
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    let events = drain(&mut rx);
    source.stop().await.unwrap();

    let observed = bytes(
        &events,
        std::process::id(),
        |e| e.key.remote_port == target.port(),
        true,
    );
    eprintln!("{threads} threads on {cpus} CPUs: {calls} sends, sent={sent} observed={observed}");
    assert!(calls > 0, "no datagram was sent");
    assert_eq!(observed, sent, "concurrent per-flow tx bytes");
}

/// Non-blocking sends into a full TCP send buffer fail with `EAGAIN`; only
/// the bytes the kernel accepted may be counted, not the error codes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ebpf_ignores_failed_tcp_sends() {
    if !live("ebpf") {
        return;
    }
    let (source, mut rx) = start_ebpf().await;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    // Accepted but never read, so the client's send buffer fills.
    let (_peer, _) = listener.accept().unwrap();
    client.set_nonblocking(true).unwrap();
    let chunk = vec![0u8; 64 * 1024];
    let (mut accepted, mut refused) = (0u64, 0u32);
    while refused < 200 {
        match client.write(&chunk) {
            Ok(n) => accepted += n as u64,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => refused += 1,
            Err(e) => panic!("send: {e}"),
        }
    }
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    let events = drain(&mut rx);
    source.stop().await.unwrap();

    let observed = bytes(
        &events,
        std::process::id(),
        |e| e.key.remote_port == port,
        true,
    );
    eprintln!("accepted={accepted} refused={refused} observed={observed}");
    assert_eq!(observed, accepted, "EAGAIN returns must not count as bytes");
}

/// Map type, `max_entries` and `memlock` of this process's flow maps
/// (`key_size` 56, `value_size` 40), from `/proc/self/fdinfo`.
fn flow_maps() -> Vec<(u32, u32, u64)> {
    let mut maps = Vec::new();
    for entry in std::fs::read_dir("/proc/self/fdinfo").unwrap().flatten() {
        let Ok(info) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let field = |name: &str| {
            info.lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
                .map(|v| v.trim().to_string())
        };
        if field("key_size").as_deref() != Some("56")
            || field("value_size").as_deref() != Some("40")
        {
            continue;
        }
        let num = |name: &str| field(name).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        maps.push((
            num("map_type") as u32,
            num("max_entries") as u32,
            num("memlock"),
        ));
    }
    maps
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ebpf_flow_map_is_one_shared_lru() {
    if !live("ebpf") {
        return;
    }
    const BPF_MAP_TYPE_LRU_HASH: u32 = 9;
    let (source, _rx) = start_ebpf().await;
    let maps = flow_maps();
    source.stop().await.unwrap();
    for (map_type, max_entries, memlock) in &maps {
        eprintln!(
            "FLOWS map_type={map_type} max_entries={max_entries} memlock={memlock} ({:.1} MiB)",
            *memlock as f64 / (1024.0 * 1024.0)
        );
    }
    assert!(!maps.is_empty(), "no flow map fd found");
    for (map_type, max_entries, memlock) in maps {
        assert_eq!(map_type, BPF_MAP_TYPE_LRU_HASH, "FLOWS must not be per-CPU");
        assert_eq!(max_entries, 65_536);
        // Shared: independent of the CPU count (about 11 MiB on 6.x).
        assert!(memlock < 24 << 20, "FLOWS memlock {memlock}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_dns_capture_observes_port53_response() {
    if !live("ebpf") {
        return;
    }
    let capture = RawDnsCapture::default();
    let (tx, mut rx) = mpsc::channel(16);
    capture
        .start(tx)
        .await
        .expect("AF_PACKET needs CAP_NET_RAW");
    let hex = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/network/linux/dns/www_example_com_cname_a.hex"
    ))
    .unwrap();
    let response: Vec<u8> = hex
        .lines()
        .filter(|l| !l.starts_with('#'))
        .flat_map(|l| {
            l.split_whitespace()
                .map(|b| u8::from_str_radix(b, 16).unwrap())
                .collect::<Vec<_>>()
        })
        .collect();
    let server = UdpSocket::bind("127.0.0.1:53").expect("bind :53 (root)");
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client.send_to(b"query", "127.0.0.1:53").unwrap();
    let mut buf = [0u8; 512];
    let (_, peer) = server.recv_from(&mut buf).unwrap();
    server.send_to(&response, peer).unwrap();
    client.recv_from(&mut buf).unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("no DNS observation")
        .unwrap();
    let mut observations = vec![first];
    while let Ok(Some(more)) = tokio::time::timeout(Duration::from_millis(1_000), rx.recv()).await {
        observations.push(more);
    }
    capture.stop().await.unwrap();
    for o in &observations {
        eprintln!(
            "observed DNS answer: {} -> {:?} ttl={}",
            o.query, o.answers, o.ttl_secs
        );
    }
    // Other resolvers in this netns may legitimately appear; our single
    // response must be reported exactly once (outgoing copy skipped, taps deduped).
    let ours: Vec<_> = observations
        .iter()
        .filter(|o| o.query == "www.example.com")
        .collect();
    assert_eq!(ours.len(), 1, "{observations:?}");
    assert_eq!(ours[0].answers.len(), 2);
    assert_eq!(ours[0].ttl_secs, 60);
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
        _: EventQuery,
        _: Option<String>,
    ) -> Result<Vec<FlowRollup>, PersistError> {
        Ok(self.rollups.lock().unwrap().clone())
    }
    async fn traffic_history(
        &self,
        app: Option<String>,
        _: HistoryQuery,
    ) -> Result<TrafficHistory, PersistError> {
        Ok(TrafficHistory {
            app_identity_id: app,
            tx_bps: vec![],
            rx_bps: vec![],
        })
    }
    async fn list_apps(
        &self,
        _query: EventQuery,
    ) -> Result<Vec<uplink_proto::network::AppRef>, PersistError> {
        Ok(Vec::new())
    }
    async fn map_snapshot(
        &self,
        query: uplink_proto::network::MapSnapshotQuery,
    ) -> Result<uplink_proto::network::MapSnapshot, PersistError> {
        Ok(uplink_proto::network::MapSnapshot {
            at_unix_ms: query.at_unix_ms,
            window_ms: query.window_ms,
            flows: vec![],
            total_endpoints: 0,
            truncated: false,
            oldest_unix_ms: None,
        })
    }
    async fn map_activity(
        &self,
        query: uplink_proto::network::MapActivityQuery,
    ) -> Result<uplink_proto::network::MapActivity, PersistError> {
        Ok(uplink_proto::network::MapActivity {
            bucket_ms: query.bucket_ms(),
            points: vec![],
            oldest_unix_ms: None,
        })
    }
    async fn flow_table(
        &self,
        query: uplink_proto::network::FlowTableQuery,
    ) -> Result<uplink_proto::network::FlowTable, PersistError> {
        Ok(uplink_proto::network::FlowTable {
            range: query.range,
            flows: vec![],
            total_endpoints: 0,
            truncated: false,
            oldest_unix_ms: None,
        })
    }
    async fn known_app_ids(&self) -> Result<Vec<String>, PersistError> {
        Ok(vec![])
    }
}

/// Full pillar via the frozen `network::service::build` dispatch.
async fn collector_round_trip(mode: PrivilegeMode, port: u16, expect: CollectionMode) {
    let store = Arc::new(MemoryStore::default());
    let parts = service::build(&PillarBuildContext::in_memory(mode), store.clone()).unwrap();
    let collector = parts.collectors[0].clone();
    collector.start().await.unwrap();
    eprintln!("health after start: {:?}", collector.health());
    let run = tokio::task::spawn_blocking(move || run_iperf(port, 4, &["-b", "500M"], || {}))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let ctx = BackendContext::in_process();
    let mut seen = HashMap::new();
    for _ in 0..3 {
        if let Ok(Response::Live(view)) = parts
            .backend
            .handle(NetCommand::Read(ReadCommand::Live), &ctx)
            .await
        {
            assert_eq!(view.capabilities.mode, expect, "{:?}", view.capabilities);
            for flow in view.flows {
                seen.insert((flow.app.pid, flow.remote.port), flow);
            }
        }
        tokio::time::sleep(Duration::from_millis(1_000)).await;
    }
    let health = collector.health();
    collector.stop().await.unwrap();
    eprintln!("health: {health:?}");
    match expect {
        CollectionMode::Full => assert_eq!(health, CollectorHealth::Healthy),
        _ => assert!(matches!(health, CollectorHealth::Degraded { .. })),
    }
    let rollups = store.rollups.lock().unwrap().clone();
    let identities = store.identities.lock().unwrap().clone();
    let iperf_ids: Vec<&AppIdentity> = identities
        .iter()
        .filter(|i| i.exe_path.ends_with("iperf3"))
        .collect();
    assert!(
        !iperf_ids.is_empty(),
        "iperf3 identity persisted: {identities:?}"
    );
    let row = rollups
        .iter()
        .find(|r| r.app_identity_id == iperf_ids[0].id && r.remote.port == port);
    eprintln!(
        "rollup rows: {} (client pid {})",
        rollups.len(),
        run.client_pid
    );
    assert!(
        row.is_some_and(|r| r.bytes_sent.is_some()),
        "rollup with bytes for port {port}: {rollups:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ebpf_collector_end_to_end() {
    if !live("ebpf") {
        return;
    }
    collector_round_trip(PrivilegeMode::Privileged, 5298, CollectionMode::Full).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolved_monitor_absent_without_systemd() {
    if std::env::var_os("UPLINK_NET_LINUX_LIVE").is_none() {
        return;
    }
    let (tx, _rx) = mpsc::channel(1);
    let err = ResolvedMonitorObserver::default()
        .start(tx)
        .await
        .unwrap_err();
    eprintln!("resolved monitor (UNVERIFIED on a systemd host): {err}");
}

// ---- unprivileged degraded ----------------------------------------------------

#[test]
fn degraded_probe_reports_reasons() {
    if !live("degraded") {
        return;
    }
    let probe = EnvProbe::gather(&ProcFs::default(), false);
    let plan = SourcePlan::select(&probe, PrivilegeMode::Privileged);
    eprintln!("{probe:?}\n{plan:?}");
    let reasons = plan.ebpf_blockers.join(" | ");
    assert!(
        reasons.contains("missing CAP_BPF/CAP_PERFMON (running inside a container"),
        "{reasons}"
    );
    assert!(reasons.contains("eBPF object not available"), "{reasons}");
    assert_eq!(plan.flow[0], FlowBackend::SockDiag);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn degraded_sock_diag_attributes_own_sockets() {
    if !live("degraded") {
        return;
    }
    let euid = unsafe { libc_geteuid() };
    assert_ne!(euid, 0, "degraded test must run unprivileged");
    let source = SocketTableSource::sock_diag(ProcFs::default(), Some(euid)).unwrap();
    let (tx, mut rx) = mpsc::channel(1 << 16);
    source.start(tx).await.unwrap();

    // Controlled transfer: sockets stay open past the final poll.
    let listener = TcpListener::bind("[::]:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let payload = 64 * 1024 * 1024;
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = vec![0u8; 1 << 16];
        let mut total = 0;
        while total < payload {
            total += s.read(&mut buf).unwrap();
        }
        std::thread::sleep(Duration::from_millis(2_500));
    });
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    client.write_all(&vec![1u8; payload]).unwrap();
    // The accepted socket of a dual-stack listener is AF_INET6 (v4-mapped):
    // the spike's AF_INET-only dump missed it (bytes_received anomaly).
    let v6 = SockDiagTable::open()
        .unwrap()
        .dump_one(AF_INET6, IPPROTO_TCP)
        .unwrap();
    assert!(
        v6.iter()
            .any(|r| r.local.port() == port && r.bytes_received.is_some_and(|b| b > 0)),
        "accepted socket visible via AF_INET6 dump"
    );
    tokio::time::sleep(Duration::from_millis(2_200)).await;
    server.join().unwrap();
    let events = drain(&mut rx);
    let me = std::process::id();
    assert_within(
        "sock_diag bytes_acked",
        bytes(&events, me, |e| e.key.remote_port == port, true),
        payload as u64,
        5.0,
    );
    assert_within(
        "sock_diag bytes_received",
        bytes(
            &events,
            me,
            |e| e.key.direction == Direction::Inbound,
            false,
        ),
        payload as u64,
        5.0,
    );
    drop(client);

    // iperf3: attributed to the right processes; closing sockets lose at
    // most the final poll interval (documented polling limit).
    let run = tokio::task::spawn_blocking(|| run_iperf(5301, 6, &["-b", "800M"], || {}))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let events = drain(&mut rx);
    source.stop().await.unwrap();
    let tx_bytes = bytes(&events, run.client_pid, |e| e.key.remote_port == 5301, true);
    let rx_bytes = bytes(&events, run.server_pid, |_| true, false);
    let per_sec = run.sent / 6;
    eprintln!(
        "iperf3 {:.2} Gbit/s sent={} acked_seen={} received={} rx_seen={}",
        run.gbps, run.sent, tx_bytes, run.received, rx_bytes
    );
    assert!(
        tx_bytes <= run.sent + run.sent / 100
            && run.sent - tx_bytes.min(run.sent) <= per_sec * 12 / 10
    );
    assert!(
        rx_bytes <= run.received + run.received / 100
            && run.received - rx_bytes.min(run.received) <= per_sec * 12 / 10
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn degraded_collector_end_to_end() {
    if !live("degraded") {
        return;
    }
    collector_round_trip(
        PrivilegeMode::Degraded,
        5302,
        CollectionMode::OwnUserSockets,
    )
    .await;
}

extern "C" {
    #[link_name = "geteuid"]
    fn libc_geteuid() -> u32;
}
