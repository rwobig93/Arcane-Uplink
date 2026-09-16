//! Userspace mirrors of the `uplink-ebpf` map layouts and the pure poll
//! diffing that turns cumulative per-CPU counters into [`FlowEvent`]s.
//!
//! Layouts are duplicated (not shared through a crate) because
//! `uplink-ebpf` is a nightly, `bpfel-unknown-none`, dual-licensed crate
//! outside the workspace; the size asserts below catch drift at compile
//! time and the live test catches field-order drift.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use uplink_core::identity::ProcessKey;
use uplink_proto::network::{Direction, Transport};
use uplink_proto::query::UnixMs;

use crate::network::common::{FlowActivity, FlowEvent, FlowKey};
use crate::network::linux::sockets::{canonical_ip, counter_delta};

pub const DIR_UNKNOWN: u8 = 0;
pub const DIR_OUTBOUND: u8 = 1;
pub const DIR_INBOUND: u8 = 2;
pub const AF_INET: u8 = 2;
pub const AF_INET6: u8 = 10;
pub const IPPROTO_TCP: u8 = 6;
pub const IPPROTO_UDP: u8 = 17;
pub const STAT_FLOW_UPDATE_FAILED: u32 = 0;
pub const STAT_READ_FAILED: u32 = 1;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RawFlowKey {
    pub tgid: u32,
    pub proto: u8,
    pub family: u8,
    pub direction: u8,
    /// 1 when `tgid` is relative to the loader's pid namespace.
    pub ns_local: u8,
    pub cgroup_id: u64,
    pub local_addr: [u8; 16],
    pub remote_addr: [u8; 16],
    pub local_port: u16,
    pub remote_port: u16,
    pub _pad1: [u8; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RawFlowValue {
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub tx_calls: u64,
    pub rx_calls: u64,
    pub connects: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Offsets {
    pub valid: u32,
    pub has_ipv6: u32,
    pub skc_daddr: u32,
    pub skc_rcv_saddr: u32,
    pub skc_dport: u32,
    pub skc_num: u32,
    pub skc_family: u32,
    pub skc_v6_daddr: u32,
    pub skc_v6_rcv_saddr: u32,
    pub msghdr_msg_name: u32,
    pub skb_head: u32,
    pub skb_network_header: u32,
    pub skb_transport_header: u32,
}

/// `PIDNS` global: `stat("/proc/self/ns/pid")` device and inode.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PidNs {
    pub dev: u64,
    pub ino: u64,
}

/// `PROC_PID_INIT_INO`: inode of the initial pid namespace.
pub const INIT_PID_NS_INO: u64 = 0xEFFF_FFFC;

const _: () = assert!(std::mem::size_of::<RawFlowKey>() == 56);
const _: () = assert!(std::mem::size_of::<RawFlowValue>() == 40);
const _: () = assert!(std::mem::size_of::<Offsets>() == 52);
const _: () = assert!(std::mem::size_of::<PidNs>() == 16);

// SAFETY: repr(C) of u64 fields.
unsafe impl aya::Pod for PidNs {}

// SAFETY: repr(C), fixed-size integer/array fields with explicit padding.
unsafe impl aya::Pod for RawFlowKey {}
// SAFETY: repr(C) of u64 fields.
unsafe impl aya::Pod for RawFlowValue {}
// SAFETY: repr(C) of u32 fields.
unsafe impl aya::Pod for Offsets {}

impl RawFlowKey {
    pub fn transport(&self) -> Option<Transport> {
        match self.proto {
            IPPROTO_TCP => Some(Transport::Tcp),
            IPPROTO_UDP => Some(Transport::Udp),
            _ => None,
        }
    }

    fn ip(&self, raw: &[u8; 16]) -> Option<IpAddr> {
        match self.family {
            AF_INET => Some(IpAddr::V4(Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]))),
            AF_INET6 => Some(canonical_ip(IpAddr::V6(Ipv6Addr::from(*raw)))),
            _ => None,
        }
    }

    pub fn remote_ip(&self) -> Option<IpAddr> {
        self.ip(&self.remote_addr)
    }

    pub fn local_ip(&self) -> Option<IpAddr> {
        self.ip(&self.local_addr)
    }

    /// Kernel-observed direction, else the ephemeral-port heuristic.
    pub fn direction(&self, ephemeral: (u16, u16)) -> Direction {
        match self.direction {
            DIR_OUTBOUND => Direction::Outbound,
            DIR_INBOUND => Direction::Inbound,
            _ => infer_direction(self.local_port, self.remote_port, ephemeral),
        }
    }
}

impl RawFlowValue {
    pub fn sum<'a>(values: impl IntoIterator<Item = &'a RawFlowValue>) -> Self {
        values.into_iter().fold(Self::default(), |acc, v| Self {
            tx_bytes: acc.tx_bytes.wrapping_add(v.tx_bytes),
            rx_bytes: acc.rx_bytes.wrapping_add(v.rx_bytes),
            tx_calls: acc.tx_calls.wrapping_add(v.tx_calls),
            rx_calls: acc.rx_calls.wrapping_add(v.rx_calls),
            connects: acc.connects.wrapping_add(v.connects),
        })
    }
}

/// Local port in the ephemeral range and remote not -> we connected out;
/// the reverse -> a peer connected in.
pub fn infer_direction(local_port: u16, remote_port: u16, (lo, hi): (u16, u16)) -> Direction {
    let ephemeral = |p: u16| p >= lo && p <= hi;
    match (ephemeral(local_port), ephemeral(remote_port)) {
        (true, false) => Direction::Outbound,
        (false, true) => Direction::Inbound,
        _ => Direction::Unknown,
    }
}

/// `/proc/sys/net/ipv4/ip_local_port_range` (`32768\t60999`).
pub fn parse_port_range(contents: &str) -> Option<(u16, u16)> {
    let mut parts = contents.split_ascii_whitespace().map(str::parse::<u16>);
    Some((parts.next()?.ok()?, parts.next()?.ok()?))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowDelta {
    pub key: RawFlowKey,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub connects: u64,
}

impl FlowDelta {
    /// `process` is the resolved `(tgid, starttime)`.
    pub fn to_events(
        &self,
        process: ProcessKey,
        ephemeral: (u16, u16),
        ts_unix_ms: UnixMs,
    ) -> Vec<FlowEvent> {
        let (Some(transport), Some(remote_ip)) = (self.key.transport(), self.key.remote_ip())
        else {
            return Vec::new();
        };
        let key = FlowKey {
            process,
            transport,
            direction: self.key.direction(ephemeral),
            remote_ip,
            remote_port: self.key.remote_port,
        };
        let mut activities = Vec::new();
        for _ in 0..self.connects.min(1_024) {
            activities.push(FlowActivity::Connected);
        }
        if self.tx_bytes > 0 {
            activities.push(FlowActivity::Sent {
                bytes: self.tx_bytes,
            });
        }
        if self.rx_bytes > 0 {
            activities.push(FlowActivity::Received {
                bytes: self.rx_bytes,
            });
        }
        activities
            .into_iter()
            .map(|activity| FlowEvent {
                key,
                activity,
                ts_unix_ms,
            })
            .collect()
    }
}

/// Previous cumulative values per key.
#[derive(Debug, Default)]
pub struct FlowTable {
    previous: HashMap<RawFlowKey, (RawFlowValue, u32)>,
    /// Keys that vanished without us removing them (LRU eviction); the
    /// bytes since their last poll are lost.
    pub evicted: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PollResult {
    pub deltas: Vec<FlowDelta>,
    /// Idle keys to delete from the kernel map.
    pub remove: Vec<RawFlowKey>,
}

impl FlowTable {
    /// Keys unchanged for `idle_polls` consecutive polls are removed.
    pub fn diff(
        &mut self,
        current: Vec<(RawFlowKey, RawFlowValue)>,
        idle_polls: u32,
    ) -> PollResult {
        let mut result = PollResult::default();
        let mut next = HashMap::with_capacity(current.len());
        for (key, value) in current {
            let (prev, idle) = self
                .previous
                .remove(&key)
                .unwrap_or((RawFlowValue::default(), 0));
            let delta = FlowDelta {
                key,
                tx_bytes: counter_delta(value.tx_bytes, prev.tx_bytes),
                rx_bytes: counter_delta(value.rx_bytes, prev.rx_bytes),
                connects: counter_delta(value.connects, prev.connects),
            };
            let changed = delta.tx_bytes > 0 || delta.rx_bytes > 0 || delta.connects > 0;
            let idle = if changed { 0 } else { idle + 1 };
            if changed {
                result.deltas.push(delta);
            }
            if idle >= idle_polls {
                result.remove.push(key);
            } else {
                next.insert(key, (value, idle));
            }
        }
        self.evicted += self.previous.len() as u64;
        self.previous = next;
        result
    }
}
