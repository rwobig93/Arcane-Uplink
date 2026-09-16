//! Core spike: a private, real-time ferrisetw `UserTrace` session named
//! `ArcaneUplink-Net`, subscribed to `Microsoft-Windows-Kernel-Network`
//! (TcpIp + UdpIp, v4 + v6) and `Microsoft-Windows-DNS-Client`.
//!
//! Event ID reference (confirmed against the Win7 manifest, still current -
//! see results doc "recommended event set"):
//!   TCP v4: 10 send, 11 recv, 12 connect-attempt, 13 disconnect,
//!           14 retransmit, 15 accept, 16 reconnect, 17 connect-failed (v4+v6),
//!           18 protocol-copied-data
//!   TCP v6: 26 send, 27 recv, 28 connect-attempt, 29 disconnect,
//!           30 retransmit, 31 accept, 32 reconnect, 34 protocol-copied-data
//!   UDP v4: 42 send, 43 recv, 49 connect-failed (v4+v6)
//!   UDP v6: 58 send, 59 recv
//!
//! All of the above share one of two templates, both exposing (at least):
//! PID, size, daddr, dport, saddr, sport. Per prior art (krabsetw docs) and
//! this spike's measurement, `saddr:sport` is the *local* endpoint and
//! `daddr:dport` is the *remote* endpoint, for both send and receive events.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferrisetw::parser::Parser;
use ferrisetw::provider::{Provider, TraceFlags};
use ferrisetw::schema_locator::SchemaLocator;
use ferrisetw::trace::{TraceError, UserTrace};
use ferrisetw::EventRecord;
use serde::Serialize;

use crate::netsnapshot;

pub const TRACE_NAME: &str = "ArcaneUplink-Net";
const KERNEL_NETWORK_GUID: u128 = 0x7dd42a49_5329_4832_8dfd_43d979153a88;
const DNS_CLIENT_GUID: u128 = 0x1c95126e_7eea_49a9_a3fe_a378b03ddb4d;

const TCP_SEND_IDS: [u16; 2] = [10, 26];
const TCP_RECV_IDS: [u16; 2] = [11, 27];
const UDP_SEND_IDS: [u16; 2] = [42, 58];
const UDP_RECV_IDS: [u16; 2] = [43, 59];

#[derive(Debug, Clone, Serialize)]
pub struct NetEvent {
    pub event_id: u16,
    pub pid: u32,
    pub proto: &'static str,
    pub direction: &'static str,
    pub local_addr: Option<IpAddr>,
    pub local_port: Option<u16>,
    pub remote_addr: Option<IpAddr>,
    pub remote_port: Option<u16>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DnsEvent {
    pub pid: u32,
    pub query_name: Option<String>,
    pub query_status: Option<u32>,
}

#[derive(Default)]
pub struct Captured {
    pub net_events: Mutex<Vec<NetEvent>>,
    pub dns_events: Mutex<Vec<DnsEvent>>,
    pub schema_errors: AtomicU32,
}

fn direction_of(event_id: u16) -> Option<(&'static str, &'static str)> {
    if TCP_SEND_IDS.contains(&event_id) {
        Some(("tcp", "send"))
    } else if TCP_RECV_IDS.contains(&event_id) {
        Some(("tcp", "recv"))
    } else if UDP_SEND_IDS.contains(&event_id) {
        Some(("udp", "send"))
    } else if UDP_RECV_IDS.contains(&event_id) {
        Some(("udp", "recv"))
    } else {
        None
    }
}

fn net_callback(record: &EventRecord, locator: &SchemaLocator, captured: &Arc<Captured>) {
    let Some((proto, direction)) = direction_of(record.event_id()) else {
        return;
    };
    let pid = record.process_id();

    let (local_addr, local_port, remote_addr, remote_port) = match locator.event_schema(record) {
        Ok(schema) => {
            let parser = Parser::create(record, &schema);
            (
                parser.try_parse::<IpAddr>("saddr").ok(),
                parser.try_parse::<u32>("sport").ok().map(|p| p as u16),
                parser.try_parse::<IpAddr>("daddr").ok(),
                parser.try_parse::<u32>("dport").ok().map(|p| p as u16),
            )
        }
        Err(_) => {
            captured.schema_errors.fetch_add(1, Ordering::Relaxed);
            (None, None, None, None)
        }
    };

    captured.net_events.lock().unwrap().push(NetEvent {
        event_id: record.event_id(),
        pid,
        proto,
        direction,
        local_addr,
        local_port,
        remote_addr,
        remote_port,
    });
}

fn dns_callback(record: &EventRecord, locator: &SchemaLocator, captured: &Arc<Captured>) {
    let pid = record.process_id();
    let (query_name, query_status) = match locator.event_schema(record) {
        Ok(schema) => {
            let parser = Parser::create(record, &schema);
            (
                parser.try_parse::<String>("QueryName").ok(),
                parser
                    .try_parse::<u32>("QueryStatus")
                    .or_else(|_| parser.try_parse::<u32>("Status"))
                    .ok(),
            )
        }
        Err(_) => (None, None),
    };
    captured.dns_events.lock().unwrap().push(DnsEvent {
        pid,
        query_name,
        query_status,
    });
}

/// Starts the `ArcaneUplink-Net` real-time session and runs it for `duration`,
/// returning every captured event. Relies on ferrisetw's default
/// `stop_if_exist(true)` behavior (see `TraceBuilder::start` -> it calls
/// `stop_trace_by_name` before `StartTraceW`) to satisfy the spike's
/// "session already exists" handling requirement - no manual
/// `EnumerateTraceGuids` bookkeeping needed. The exact error ferrisetw would
/// otherwise surface for a genuine collision is `EvntraceNativeError::AlreadyExist`
/// (mapped from `ERROR_ALREADY_EXISTS`), reachable if `stop_if_exist(false)` is used.
pub fn run_session(duration: Duration) -> Result<Arc<Captured>, TraceError> {
    let captured = Arc::new(Captured::default());

    let net_captured = captured.clone();
    let net_provider = Provider::by_guid(KERNEL_NETWORK_GUID)
        .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
            net_callback(record, locator, &net_captured)
        })
        .build();

    let dns_captured = captured.clone();
    let dns_provider = Provider::by_guid(DNS_CLIENT_GUID)
        .add_callback(move |record: &EventRecord, locator: &SchemaLocator| {
            dns_callback(record, locator, &dns_captured)
        })
        .trace_flags(TraceFlags::EVENT_ENABLE_PROPERTY_PROCESS_START_KEY)
        .build();

    let trace = UserTrace::new()
        .named(TRACE_NAME.to_string())
        .enable(net_provider)
        .enable(dns_provider)
        .start_and_process()?;

    std::thread::sleep(duration);
    trace.stop()?;

    Ok(captured)
}

/// PID-mismatch validator (spike step 5): cross-references each captured
/// send/recv event against a `GetExtendedTcpTable`/`GetExtendedUdpTable`
/// snapshot, split by direction.
#[derive(Debug, Default, Serialize)]
pub struct MismatchReport {
    pub tcp_send_total: u32,
    pub tcp_send_mismatch: u32,
    pub tcp_send_unresolved: u32,
    pub tcp_recv_total: u32,
    pub tcp_recv_mismatch: u32,
    pub tcp_recv_unresolved: u32,
    pub udp_send_total: u32,
    pub udp_send_mismatch: u32,
    pub udp_send_unresolved: u32,
    pub udp_recv_total: u32,
    pub udp_recv_mismatch: u32,
    pub udp_recv_unresolved: u32,
}

impl MismatchReport {
    pub fn tcp_send_rate(&self) -> f64 {
        rate(self.tcp_send_mismatch, self.tcp_send_total)
    }
    pub fn tcp_recv_rate(&self) -> f64 {
        rate(self.tcp_recv_mismatch, self.tcp_recv_total)
    }
    pub fn udp_send_rate(&self) -> f64 {
        rate(self.udp_send_mismatch, self.udp_send_total)
    }
    pub fn udp_recv_rate(&self) -> f64 {
        rate(self.udp_recv_mismatch, self.udp_recv_total)
    }
}

fn rate(mismatch: u32, total: u32) -> f64 {
    if total == 0 {
        0.0
    } else {
        mismatch as f64 / total as f64
    }
}

/// Lookup table (local_port -> pid) plus a stricter
/// (local_port, remote_addr, remote_port) -> pid table, built from one or
/// more `GetExtendedTcpTable`/`GetExtendedUdpTable` snapshots.
///
/// [`Self::poll_during`] samples repeatedly for the duration of the ETW
/// session (run concurrently, on its own thread) so that the reconciliation
/// data reflects "roughly the same instant" as the events it's checked
/// against (spike step 5), rather than a single snapshot taken after the
/// fact once short-lived connections may have already closed.
#[derive(Default)]
pub struct SnapshotIndex {
    tcp_strict: HashMap<(u16, IpAddr, u16), u32>,
    tcp_by_port: HashMap<u16, u32>,
    udp_by_port: HashMap<u16, u32>,
}

impl SnapshotIndex {
    fn sample_once(&mut self) {
        for c in netsnapshot::snapshot_tcp() {
            self.tcp_strict
                .insert((c.local_port, c.remote_addr, c.remote_port), c.pid);
            self.tcp_by_port.insert(c.local_port, c.pid);
        }
        for c in netsnapshot::snapshot_udp() {
            self.udp_by_port.insert(c.local_port, c.pid);
        }
    }

    /// Repeatedly snapshots `GetExtendedTcpTable`/`GetExtendedUdpTable` every
    /// `interval` for `total`, merging results (later samples overwrite
    /// earlier ones for the same key, since a live connection's owning PID
    /// does not change mid-connection).
    pub fn poll_during(total: Duration, interval: Duration) -> SnapshotIndex {
        let mut idx = SnapshotIndex::default();
        let deadline = std::time::Instant::now() + total;
        loop {
            idx.sample_once();
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(interval.min(deadline.saturating_duration_since(std::time::Instant::now())));
        }
        idx
    }

    #[allow(dead_code)]
    pub fn one_shot() -> SnapshotIndex {
        let mut idx = SnapshotIndex::default();
        idx.sample_once();
        idx
    }
}

pub fn compute_mismatch(events: &[NetEvent], idx: &SnapshotIndex) -> MismatchReport {
    let mut report = MismatchReport::default();

    for e in events {
        let Some(lport) = e.local_port else { continue };
        let resolved_pid = if e.proto == "tcp" {
            match (e.remote_addr, e.remote_port) {
                (Some(raddr), Some(rport)) => idx
                    .tcp_strict
                    .get(&(lport, raddr, rport))
                    .or_else(|| idx.tcp_by_port.get(&lport))
                    .copied(),
                _ => idx.tcp_by_port.get(&lport).copied(),
            }
        } else {
            idx.udp_by_port.get(&lport).copied()
        };

        match (e.proto, e.direction, resolved_pid) {
            ("tcp", "send", None) => report.tcp_send_unresolved += 1,
            ("tcp", "recv", None) => report.tcp_recv_unresolved += 1,
            ("udp", "send", None) => report.udp_send_unresolved += 1,
            ("udp", "recv", None) => report.udp_recv_unresolved += 1,
            ("tcp", "send", Some(pid)) => {
                report.tcp_send_total += 1;
                if pid != e.pid {
                    report.tcp_send_mismatch += 1;
                }
            }
            ("tcp", "recv", Some(pid)) => {
                report.tcp_recv_total += 1;
                if pid != e.pid {
                    report.tcp_recv_mismatch += 1;
                }
            }
            ("udp", "send", Some(pid)) => {
                report.udp_send_total += 1;
                if pid != e.pid {
                    report.udp_send_mismatch += 1;
                }
            }
            ("udp", "recv", Some(pid)) => {
                report.udp_recv_total += 1;
                if pid != e.pid {
                    report.udp_recv_mismatch += 1;
                }
            }
            _ => {}
        }
    }

    report
}
