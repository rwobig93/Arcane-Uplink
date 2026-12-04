//! Degraded ("connections only") path: `GetExtendedTcpTable`
//! (`TCP_TABLE_OWNER_PID_ALL`) and `GetExtendedUdpTable`
//! (`UDP_TABLE_OWNER_PID`) snapshots, IPv4 and IPv6, diffed every poll into
//! connection open/close. Needs no elevation; produces no byte counts.
//!
//! Endpoint representation in [`FlowKey`] terms:
//! - established TCP: remote ip/port; `Inbound` when the local port is one
//!   the same PID listens on, else `Outbound`;
//! - TCP listeners and bound UDP sockets (no remote): unspecified remote ip
//!   with `remote_port` set to the *local* port, `Inbound` for TCP listeners
//!   and `Unknown` for UDP.

use std::collections::HashSet;
use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uplink_core::identity::ProcessKey;
use uplink_proto::network::{CollectionMode, Direction, NetworkCapabilities, Transport};
use uplink_proto::query::UnixMs;
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID,
    MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, MIB_UDP6ROW_OWNER_PID, MIB_UDP6TABLE_OWNER_PID,
    MIB_UDPROW_OWNER_PID, MIB_UDPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};

use super::super::common::{FlowActivity, FlowEvent, FlowKey, FlowSource};
use super::events::unix_now_ms;
use super::process::{ProcessKeyCache, Win32ProcessInfo};
use crate::error::SourceError;

pub const MIB_TCP_STATE_CLOSED: u32 = 1;
pub const MIB_TCP_STATE_LISTEN: u32 = 2;
pub const MIB_TCP_STATE_ESTAB: u32 = 5;
pub const MIB_TCP_STATE_TIME_WAIT: u32 = 11;
pub const MIB_TCP_STATE_DELETE_TCB: u32 = 12;

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpRow {
    pub local_ip: IpAddr,
    pub local_port: u16,
    pub remote_ip: IpAddr,
    pub remote_port: u16,
    pub state: u32,
    pub pid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpRow {
    pub local_ip: IpAddr,
    pub local_port: u16,
    pub pid: u32,
}

/// One connection-table endpoint. Keeps the local port so parallel
/// connections to the same remote are tracked separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Endpoint {
    pub pid: u32,
    pub transport: Transport,
    pub direction: Direction,
    pub local_port: u16,
    pub remote_ip: IpAddr,
    pub remote_port: u16,
}

impl Endpoint {
    /// TCP listener or bound UDP socket (no remote peer).
    pub fn is_listener(&self) -> bool {
        self.remote_ip.is_unspecified()
    }

    /// The [`FlowKey`] fields this endpoint maps to, before PID resolution.
    fn key_parts(&self) -> (u32, Transport, Direction, IpAddr, u16) {
        (
            self.pid,
            self.transport,
            self.direction,
            self.remote_ip,
            self.remote_port,
        )
    }

    pub fn flow_key(&self, process: ProcessKey) -> FlowKey {
        FlowKey {
            process,
            transport: self.transport,
            direction: self.direction,
            remote_ip: self.remote_ip,
            remote_port: self.remote_port,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableSnapshot {
    pub tcp: Vec<TcpRow>,
    pub udp: Vec<UdpRow>,
}

impl TableSnapshot {
    /// Reads all four owner-PID tables.
    pub fn capture() -> Result<Self, SourceError> {
        let mut tcp = tcp4_rows()?;
        tcp.extend(tcp6_rows()?);
        let mut udp = udp4_rows()?;
        udp.extend(udp6_rows()?);
        Ok(Self { tcp, udp })
    }

    /// Normalises rows into endpoints (see module docs). PID 0 rows and
    /// closed / TIME_WAIT / DELETE_TCB connections are dropped.
    pub fn endpoints(&self) -> HashSet<Endpoint> {
        let listening: HashSet<(u32, u16)> = self
            .tcp
            .iter()
            .filter(|row| row.state == MIB_TCP_STATE_LISTEN)
            .map(|row| (row.pid, row.local_port))
            .collect();
        let mut out = HashSet::new();
        for row in self.tcp.iter().filter(|row| row.pid != 0) {
            match row.state {
                MIB_TCP_STATE_LISTEN => {
                    out.insert(Endpoint {
                        pid: row.pid,
                        transport: Transport::Tcp,
                        direction: Direction::Inbound,
                        local_port: row.local_port,
                        remote_ip: unspecified_like(row.local_ip),
                        remote_port: row.local_port,
                    });
                }
                MIB_TCP_STATE_CLOSED | MIB_TCP_STATE_TIME_WAIT | MIB_TCP_STATE_DELETE_TCB => {}
                _ if row.remote_ip.is_unspecified() => {}
                _ => {
                    let direction = if listening.contains(&(row.pid, row.local_port)) {
                        Direction::Inbound
                    } else {
                        Direction::Outbound
                    };
                    out.insert(Endpoint {
                        pid: row.pid,
                        transport: Transport::Tcp,
                        direction,
                        local_port: row.local_port,
                        remote_ip: row.remote_ip,
                        remote_port: row.remote_port,
                    });
                }
            }
        }
        for row in self.udp.iter().filter(|row| row.pid != 0) {
            out.insert(Endpoint {
                pid: row.pid,
                transport: Transport::Udp,
                direction: Direction::Unknown,
                local_port: row.local_port,
                remote_ip: unspecified_like(row.local_ip),
                remote_port: row.local_port,
            });
        }
        out
    }
}

fn unspecified_like(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    }
}

/// Result of diffing one snapshot against the previous one (sorted).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotDiff {
    pub opened: Vec<Endpoint>,
    pub closed: Vec<Endpoint>,
    pub still_open: Vec<Endpoint>,
}

impl SnapshotDiff {
    /// Newly opened connections count one connection (`Connected`); endpoints
    /// that stay open and listeners are `Seen` (present, no bytes). A closed
    /// endpoint emits `Closed` only when no remaining endpoint maps to the
    /// same flow key (the key has no local port, so parallel connections to
    /// one remote share it); the live view then drops it at once.
    pub fn flow_events(
        &self,
        mut process_key: impl FnMut(u32) -> ProcessKey,
        ts_unix_ms: UnixMs,
    ) -> Vec<FlowEvent> {
        let still_keyed: HashSet<(u32, Transport, Direction, IpAddr, u16)> = self
            .opened
            .iter()
            .chain(&self.still_open)
            .map(Endpoint::key_parts)
            .collect();
        let mut closed_keys: Vec<(u32, Transport, Direction, IpAddr, u16)> = self
            .closed
            .iter()
            .map(Endpoint::key_parts)
            .filter(|parts| !still_keyed.contains(parts))
            .collect();
        closed_keys.sort_unstable();
        closed_keys.dedup();
        let closed: Vec<FlowEvent> = closed_keys
            .into_iter()
            .map(
                |(pid, transport, direction, remote_ip, remote_port)| FlowEvent {
                    key: FlowKey {
                        process: process_key(pid),
                        transport,
                        direction,
                        remote_ip,
                        remote_port,
                    },
                    activity: FlowActivity::Closed,
                    ts_unix_ms,
                },
            )
            .collect();
        let opened = self.opened.iter().map(|endpoint| {
            let activity = if endpoint.is_listener() {
                FlowActivity::Seen
            } else {
                FlowActivity::Connected
            };
            (endpoint, activity)
        });
        let still_open = self
            .still_open
            .iter()
            .map(|endpoint| (endpoint, FlowActivity::Seen));
        opened
            .chain(still_open)
            .map(|(endpoint, activity)| FlowEvent {
                key: endpoint.flow_key(process_key(endpoint.pid)),
                activity,
                ts_unix_ms,
            })
            .chain(closed)
            .collect()
    }
}

/// Remembers the previous snapshot's endpoints.
#[derive(Debug, Clone, Default)]
pub struct ConnectionTracker {
    open: HashSet<Endpoint>,
}

impl ConnectionTracker {
    pub fn apply(&mut self, current: HashSet<Endpoint>) -> SnapshotDiff {
        let mut opened: Vec<Endpoint> = current.difference(&self.open).copied().collect();
        let mut closed: Vec<Endpoint> = self.open.difference(&current).copied().collect();
        let mut still_open: Vec<Endpoint> = current.intersection(&self.open).copied().collect();
        opened.sort();
        closed.sort();
        still_open.sort();
        self.open = current;
        SnapshotDiff {
            opened,
            closed,
            still_open,
        }
    }

    pub fn open_count(&self) -> usize {
        self.open.len()
    }
}

/// [`FlowSource`] over periodic table snapshots.
pub struct TableFlowSource {
    reason: String,
    poll_interval: Duration,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl TableFlowSource {
    pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);

    pub fn new(reason: impl Into<String>, poll_interval: Duration) -> Self {
        Self {
            reason: reason.into(),
            poll_interval,
            task: Mutex::new(None),
        }
    }
}

#[async_trait]
impl FlowSource for TableFlowSource {
    fn name(&self) -> &str {
        "network.table"
    }

    fn capabilities(&self) -> NetworkCapabilities {
        NetworkCapabilities {
            mode: CollectionMode::ConnectionsOnly,
            byte_counts_available: false,
            all_processes_visible: true,
            dns_names_available: false,
            service_attribution_available: true,
            events_lost: 0,
            degraded_reason: Some(self.reason.clone()),
            geoip: Default::default(),
        }
    }

    async fn start(&self, events: mpsc::Sender<FlowEvent>) -> Result<(), SourceError> {
        let first = tokio::task::spawn_blocking(TableSnapshot::capture)
            .await
            .map_err(|err| SourceError::Io(format!("table snapshot task: {err}")))??;
        let mut task = self.task.lock().unwrap_or_else(PoisonError::into_inner);
        if task.is_none() {
            *task = Some(tokio::spawn(poll_loop(first, self.poll_interval, events)));
        }
        Ok(())
    }

    async fn stop(&self) -> Result<(), SourceError> {
        let task = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            task.abort();
        }
        Ok(())
    }
}

struct PollState {
    tracker: ConnectionTracker,
    processes: ProcessKeyCache<Win32ProcessInfo>,
}

async fn poll_loop(first: TableSnapshot, interval: Duration, events: mpsc::Sender<FlowEvent>) {
    let mut state = PollState {
        tracker: ConnectionTracker::default(),
        processes: ProcessKeyCache::new(Win32ProcessInfo, interval),
    };
    let mut pending = Some(first);
    loop {
        let snapshot = pending.take();
        let joined = tokio::task::spawn_blocking(move || {
            let batch = snapshot
                .map_or_else(TableSnapshot::capture, Ok)
                .map(|snapshot| {
                    let diff = state.tracker.apply(snapshot.endpoints());
                    let now = Instant::now();
                    let processes = &mut state.processes;
                    diff.flow_events(|pid| processes.resolve(pid, now), unix_now_ms())
                });
            (state, batch)
        })
        .await;
        let Ok((returned, batch)) = joined else {
            return;
        };
        state = returned;
        // A failed snapshot is skipped; the next poll retries.
        if let Ok(batch) = batch {
            for event in batch {
                if events.send(event).await.is_err() {
                    return;
                }
            }
        }
        if events.is_closed() {
            return;
        }
        tokio::time::sleep(interval).await;
    }
}

/// Calls a `GetExtended*Table` function until the buffer fits. Storage is
/// `u64` so the returned structs are aligned.
fn fetch_table(
    what: &str,
    mut call: impl FnMut(Option<*mut c_void>, &mut u32) -> u32,
) -> Result<Vec<u64>, SourceError> {
    let mut buf: Vec<u64> = Vec::new();
    for _ in 0..16 {
        let mut size = (buf.len() * 8) as u32;
        let ptr = (!buf.is_empty()).then(|| buf.as_mut_ptr().cast::<c_void>());
        match call(ptr, &mut size) {
            0 => return Ok(buf),
            ERROR_INSUFFICIENT_BUFFER => buf = vec![0; (size as usize).div_ceil(8) + 64],
            code => {
                return Err(SourceError::Io(format!(
                    "{what} failed: Win32 error {code}"
                )))
            }
        }
    }
    Err(SourceError::Io(format!("{what}: table kept growing")))
}

/// Network-order IPv4 stored in a `u32`.
fn v4(raw: u32) -> IpAddr {
    IpAddr::V4(Ipv4Addr::from(raw.to_ne_bytes()))
}

fn v6(raw: [u8; 16]) -> IpAddr {
    IpAddr::V6(Ipv6Addr::from(raw)).to_canonical()
}

/// Network-order port in the low two bytes of a `u32` field.
fn port(raw: u32) -> u16 {
    let bytes = raw.to_ne_bytes();
    u16::from_be_bytes([bytes[0], bytes[1]])
}

/// # Safety
/// `buf` must hold a successful table result whose header is
/// `{ dwNumEntries: u32, table: [Row; N] }` (layout of `Table`).
unsafe fn rows<Table, Row>(buf: &[u64], entries: impl Fn(&Table) -> u32) -> &[Row] {
    if buf.is_empty() {
        return &[];
    }
    unsafe {
        let table = buf.as_ptr().cast::<Table>();
        let count = entries(&*table) as usize;
        // Rows start right after the 4-byte count (row alignment is 4).
        let first = table.cast::<u8>().add(4).cast::<Row>();
        std::slice::from_raw_parts(first, count)
    }
}

fn tcp4_rows() -> Result<Vec<TcpRow>, SourceError> {
    let buf = fetch_table("GetExtendedTcpTable(IPv4)", |ptr, size| unsafe {
        GetExtendedTcpTable(
            ptr,
            size,
            false,
            u32::from(AF_INET.0),
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    })?;
    // SAFETY: successful MIB_TCPTABLE_OWNER_PID result.
    let rows: &[MIB_TCPROW_OWNER_PID] =
        unsafe { rows::<MIB_TCPTABLE_OWNER_PID, _>(&buf, |t| t.dwNumEntries) };
    Ok(rows
        .iter()
        .map(|r| TcpRow {
            local_ip: v4(r.dwLocalAddr),
            local_port: port(r.dwLocalPort),
            remote_ip: v4(r.dwRemoteAddr),
            remote_port: port(r.dwRemotePort),
            state: r.dwState,
            pid: r.dwOwningPid,
        })
        .collect())
}

fn tcp6_rows() -> Result<Vec<TcpRow>, SourceError> {
    let buf = fetch_table("GetExtendedTcpTable(IPv6)", |ptr, size| unsafe {
        GetExtendedTcpTable(
            ptr,
            size,
            false,
            u32::from(AF_INET6.0),
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    })?;
    // SAFETY: successful MIB_TCP6TABLE_OWNER_PID result.
    let rows: &[MIB_TCP6ROW_OWNER_PID] =
        unsafe { rows::<MIB_TCP6TABLE_OWNER_PID, _>(&buf, |t| t.dwNumEntries) };
    Ok(rows
        .iter()
        .map(|r| TcpRow {
            local_ip: v6(r.ucLocalAddr),
            local_port: port(r.dwLocalPort),
            remote_ip: v6(r.ucRemoteAddr),
            remote_port: port(r.dwRemotePort),
            state: r.dwState,
            pid: r.dwOwningPid,
        })
        .collect())
}

fn udp4_rows() -> Result<Vec<UdpRow>, SourceError> {
    let buf = fetch_table("GetExtendedUdpTable(IPv4)", |ptr, size| unsafe {
        GetExtendedUdpTable(
            ptr,
            size,
            false,
            u32::from(AF_INET.0),
            UDP_TABLE_OWNER_PID,
            0,
        )
    })?;
    // SAFETY: successful MIB_UDPTABLE_OWNER_PID result.
    let rows: &[MIB_UDPROW_OWNER_PID] =
        unsafe { rows::<MIB_UDPTABLE_OWNER_PID, _>(&buf, |t| t.dwNumEntries) };
    Ok(rows
        .iter()
        .map(|r| UdpRow {
            local_ip: v4(r.dwLocalAddr),
            local_port: port(r.dwLocalPort),
            pid: r.dwOwningPid,
        })
        .collect())
}

fn udp6_rows() -> Result<Vec<UdpRow>, SourceError> {
    let buf = fetch_table("GetExtendedUdpTable(IPv6)", |ptr, size| unsafe {
        GetExtendedUdpTable(
            ptr,
            size,
            false,
            u32::from(AF_INET6.0),
            UDP_TABLE_OWNER_PID,
            0,
        )
    })?;
    // SAFETY: successful MIB_UDP6TABLE_OWNER_PID result.
    let rows: &[MIB_UDP6ROW_OWNER_PID] =
        unsafe { rows::<MIB_UDP6TABLE_OWNER_PID, _>(&buf, |t| t.dwNumEntries) };
    Ok(rows
        .iter()
        .map(|r| UdpRow {
            local_ip: v6(r.ucLocalAddr),
            local_port: port(r.dwLocalPort),
            pid: r.dwOwningPid,
        })
        .collect())
}
