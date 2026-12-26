//! Degraded socket-table flow sources: `NETLINK_SOCK_DIAG` (`tcp_info`
//! acked/received bytes) and `/proc/net` (endpoints only), both mapped to
//! owning processes by scanning `/proc/<pid>/fd` (own processes only when
//! unprivileged).
//!
//! Limits (by design of polling): bytes of sockets that close between two
//! polls since the previous poll are missed; connections shorter than one
//! poll interval may be missed entirely; UDP has no byte counters here.

pub mod proc_net;
pub mod sock_diag;

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_core::identity::ProcessKey;
use uplink_proto::network::{CollectionMode, Direction, NetworkCapabilities, Transport};
use uplink_proto::query::UnixMs;

use super::procfs::ProcFs;
use super::{FailureStreak, SOURCE_POLL};
use crate::error::SourceError;
use crate::network::common::{FlowActivity, FlowEvent, FlowKey, FlowSource};

pub const TCP_ESTABLISHED: u8 = 1;
pub const TCP_LISTEN: u8 = 10;

/// One socket from a table dump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketRecord {
    pub transport: Transport,
    /// Kernel `sk_state` (`TCP_ESTABLISHED` = 1 ... `TCP_LISTEN` = 10).
    pub state: u8,
    pub local: SocketAddr,
    pub remote: SocketAddr,
    pub uid: u32,
    pub inode: u64,
    /// `tcp_info.tcpi_bytes_acked` (sent and acknowledged by the peer).
    pub bytes_acked: Option<u64>,
    /// `tcp_info.tcpi_bytes_received`.
    pub bytes_received: Option<u64>,
}

impl SocketRecord {
    /// A connected endpoint worth attributing (not a listener/unbound).
    pub fn is_flow(&self) -> bool {
        !(self.transport == Transport::Tcp && self.state == TCP_LISTEN)
            && self.remote.port() != 0
            && !self.remote.ip().is_unspecified()
    }
}

/// A socket table backend.
pub trait SocketTable: Send {
    fn dump(&mut self) -> Result<Vec<SocketRecord>, SourceError>;
}

/// Diffs successive dumps into [`FlowEvent`]s (pure; fixture-tested).
#[derive(Debug, Default)]
pub struct SocketTracker {
    primed: bool,
    /// Per socket: last acked/received counters and the flow key it maps to.
    known: HashMap<(Transport, u64), (u64, u64, FlowKey)>,
}

impl SocketTracker {
    /// Sockets already open at the first update are baselined (their
    /// history predates the collector); later new sockets count from zero.
    /// A socket that disappears emits `Closed` for its flow key once no
    /// other present socket maps to that key.
    pub fn update(
        &mut self,
        records: &[SocketRecord],
        owner: impl Fn(u64) -> Option<ProcessKey>,
        ts_unix_ms: UnixMs,
    ) -> Vec<FlowEvent> {
        let listening: HashSet<u16> = records
            .iter()
            .filter(|r| r.transport == Transport::Tcp && r.state == TCP_LISTEN)
            .map(|r| r.local.port())
            .collect();
        let mut present = HashSet::new();
        let mut present_keys = HashSet::new();
        let mut events = Vec::new();
        for record in records.iter().filter(|r| r.is_flow()) {
            let Some(process) = owner(record.inode) else {
                continue;
            };
            let id = (record.transport, record.inode);
            present.insert(id);
            let direction = match record.transport {
                Transport::Tcp if listening.contains(&record.local.port()) => Direction::Inbound,
                Transport::Tcp => Direction::Outbound,
                Transport::Udp => Direction::Unknown,
            };
            let key = FlowKey {
                process,
                transport: record.transport,
                direction,
                remote_ip: canonical_ip(record.remote.ip()),
                remote_port: record.remote.port(),
            };
            present_keys.insert(key);
            let acked = record.bytes_acked.unwrap_or(0);
            let received = record.bytes_received.unwrap_or(0);
            let mut activities = Vec::new();
            match self
                .known
                .insert(id, (acked, received, key))
                .map(|(acked, received, _)| (acked, received))
            {
                None if self.primed => {
                    if record.transport == Transport::Tcp {
                        activities.push(FlowActivity::Connected);
                    }
                    push_bytes(&mut activities, acked, received);
                }
                None => {}
                Some((prev_acked, prev_received)) => push_bytes(
                    &mut activities,
                    counter_delta(acked, prev_acked),
                    counter_delta(received, prev_received),
                ),
            }
            if activities.is_empty() {
                activities.push(FlowActivity::Seen);
            }
            events.extend(activities.into_iter().map(|activity| FlowEvent {
                key,
                activity,
                ts_unix_ms,
            }));
        }
        let mut closed: Vec<FlowKey> = Vec::new();
        self.known.retain(|id, (_, _, key)| {
            let keep = present.contains(id);
            if !keep && !present_keys.contains(key) && !closed.contains(key) {
                closed.push(*key);
            }
            keep
        });
        events.extend(closed.into_iter().map(|key| FlowEvent {
            key,
            activity: FlowActivity::Closed,
            ts_unix_ms,
        }));
        self.primed = true;
        events
    }
}

fn push_bytes(activities: &mut Vec<FlowActivity>, sent: u64, received: u64) {
    if sent > 0 {
        activities.push(FlowActivity::Sent { bytes: sent });
    }
    if received > 0 {
        activities.push(FlowActivity::Received { bytes: received });
    }
}

/// Monotonic counter delta; a smaller value means the socket was replaced.
pub fn counter_delta(current: u64, previous: u64) -> u64 {
    current.checked_sub(previous).unwrap_or(current)
}

/// IPv4-mapped IPv6 (`::ffff:a.b.c.d`) -> IPv4.
pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    }
}

/// Socket inode -> owning process, from `/proc/<pid>/fd`.
#[derive(Debug)]
pub struct InodeOwners {
    proc: ProcFs,
    uid_filter: Option<u32>,
    owners: HashMap<u64, ProcessKey>,
    unmapped: HashSet<u64>,
}

impl InodeOwners {
    pub fn new(proc: ProcFs, uid_filter: Option<u32>) -> Self {
        Self {
            proc,
            uid_filter,
            owners: HashMap::new(),
            unmapped: HashSet::new(),
        }
    }

    pub fn get(&self, inode: u64) -> Option<ProcessKey> {
        self.owners.get(&inode).copied()
    }

    /// Rescans `/proc` only when an inode appears that was neither mapped
    /// nor already known to be unmappable.
    pub fn ensure(&mut self, inodes: impl IntoIterator<Item = u64>) {
        let wanted: HashSet<u64> = inodes.into_iter().collect();
        let needs_scan = wanted
            .iter()
            .any(|i| !self.owners.contains_key(i) && !self.unmapped.contains(i));
        if needs_scan {
            self.rescan();
        }
        self.unmapped = wanted
            .into_iter()
            .filter(|i| !self.owners.contains_key(i))
            .collect();
    }

    fn rescan(&mut self) {
        self.owners.clear();
        for pid in self.proc.pids() {
            if let Some(uid) = self.uid_filter {
                if self.proc.owner_uid(pid) != Some(uid) {
                    continue;
                }
            }
            let inodes = self.proc.socket_inodes(pid);
            if inodes.is_empty() {
                continue;
            }
            let Some(key) = self.proc.process_key(pid) else {
                continue;
            };
            for inode in inodes {
                self.owners.entry(inode).or_insert(key);
            }
        }
    }
}

/// [`FlowSource`] polling a [`SocketTable`] on a dedicated thread.
pub struct SocketTableSource {
    name: &'static str,
    mode: CollectionMode,
    byte_counts: bool,
    uid_filter: Option<u32>,
    interval: Duration,
    proc: ProcFs,
    table: Mutex<Option<Box<dyn SocketTable>>>,
    stop: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl SocketTableSource {
    pub const SOCK_DIAG_NAME: &'static str = "network.sock_diag";
    pub const PROC_NET_NAME: &'static str = "network.proc_net";

    /// `uid_filter`: `Some(euid)` restricts to the caller's own sockets.
    pub fn sock_diag(proc: ProcFs, uid_filter: Option<u32>) -> Result<Self, SourceError> {
        let table = sock_diag::SockDiagTable::open()?;
        Ok(Self::new(
            Self::SOCK_DIAG_NAME,
            CollectionMode::OwnUserSockets,
            true,
            proc,
            uid_filter,
            Box::new(table),
        ))
    }

    pub fn proc_net(proc: ProcFs, uid_filter: Option<u32>) -> Result<Self, SourceError> {
        let mut table = proc_net::ProcNetTable::new(proc.clone());
        table.dump()?;
        Ok(Self::new(
            Self::PROC_NET_NAME,
            CollectionMode::ConnectionsOnly,
            false,
            proc,
            uid_filter,
            Box::new(table),
        ))
    }

    fn new(
        name: &'static str,
        mode: CollectionMode,
        byte_counts: bool,
        proc: ProcFs,
        uid_filter: Option<u32>,
        table: Box<dyn SocketTable>,
    ) -> Self {
        Self {
            name,
            mode,
            byte_counts,
            uid_filter,
            interval: SOURCE_POLL,
            proc,
            table: Mutex::new(Some(table)),
            stop: Mutex::new(None),
        }
    }
}

#[async_trait]
impl FlowSource for SocketTableSource {
    fn name(&self) -> &str {
        self.name
    }

    fn capabilities(&self) -> NetworkCapabilities {
        NetworkCapabilities {
            mode: self.mode,
            byte_counts_available: self.byte_counts,
            all_processes_visible: self.uid_filter.is_none(),
            dns_names_available: false,
            service_attribution_available: true,
            events_lost: 0,
            degraded_reason: None,
            geoip: Default::default(),
        }
    }

    async fn start(&self, events: mpsc::Sender<FlowEvent>) -> Result<(), SourceError> {
        let mut table = self
            .table
            .lock()
            .map_err(|_| SourceError::Io("socket table lock poisoned".into()))?
            .take()
            .ok_or_else(|| SourceError::Unavailable("source already started".into()))?;
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        *self
            .stop
            .lock()
            .map_err(|_| SourceError::Io("stop lock poisoned".into()))? = Some(stop_tx);
        let mut owners = InodeOwners::new(self.proc.clone(), self.uid_filter);
        let uid_filter = self.uid_filter;
        let interval = self.interval;
        std::thread::Builder::new()
            .name(self.name.to_string())
            .spawn(move || {
                let mut tracker = SocketTracker::default();
                let mut failures = FailureStreak::default();
                loop {
                    match table.dump() {
                        Ok(records) => {
                            failures.clear();
                            let records: Vec<SocketRecord> = records
                                .into_iter()
                                .filter(|r| uid_filter.is_none_or(|uid| r.uid == uid))
                                .collect();
                            owners.ensure(records.iter().filter(|r| r.is_flow()).map(|r| r.inode));
                            let now = super::now_unix_ms();
                            for event in tracker.update(&records, |inode| owners.get(inode), now) {
                                if events.blocking_send(event).is_err() {
                                    return;
                                }
                            }
                        }
                        // Returning drops `events`, which tells the collector
                        // that this source stopped.
                        Err(error) => {
                            if failures.fail() {
                                tracing::warn!(%error, "socket table source stopped");
                                return;
                            }
                        }
                    }
                    match stop_rx.recv_timeout(interval) {
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        _ => return,
                    }
                }
            })
            .map_err(SourceError::from)?;
        Ok(())
    }

    async fn stop(&self) -> Result<(), SourceError> {
        if let Ok(mut stop) = self.stop.lock() {
            stop.take();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BrokenTable;

    impl SocketTable for BrokenTable {
        fn dump(&mut self) -> Result<Vec<SocketRecord>, SourceError> {
            Err(SourceError::Io("netlink refused".into()))
        }
    }

    #[tokio::test]
    async fn repeated_dump_errors_close_the_event_channel() {
        let mut source = SocketTableSource::new(
            SocketTableSource::SOCK_DIAG_NAME,
            CollectionMode::OwnUserSockets,
            true,
            ProcFs::default(),
            None,
            Box::new(BrokenTable),
        );
        source.interval = Duration::from_millis(1);
        let (tx, mut rx) = mpsc::channel(1);
        source.start(tx).await.unwrap();
        let closed = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
        assert_eq!(closed, Ok(None));
    }
}
