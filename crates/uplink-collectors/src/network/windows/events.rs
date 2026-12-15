//! ETW event decoding for `Microsoft-Windows-Kernel-Network` and
//! `Microsoft-Windows-DNS-Client`, independent of ferrisetw so it can be
//! tested against synthetic TDH property fixtures.
//!
//! Kernel-Network templates (manifest message order): `%1 PID, %2 size,
//! %3 daddr, %4 saddr, %5 dport, %6 sport`. `saddr:sport` is
//! the local endpoint and `daddr:dport` the remote endpoint for both send and
//! receive (UNVERIFIED until an elevated run). Addresses are raw 4/16 byte
//! network-order buffers; ports are `win:Port` (network byte order).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use uplink_core::identity::ProcessKey;
use uplink_proto::network::{Direction, Transport};
use uplink_proto::query::UnixMs;

use super::super::common::{DnsObservation, FlowActivity, FlowEvent, FlowKey};

pub const KERNEL_NETWORK_PROVIDER: u128 = 0x7dd42a49_5329_4832_8dfd_43d979153a88;
pub const DNS_CLIENT_PROVIDER: u128 = 0x1c95126e_7eea_49a9_a3fe_a378b03ddb4d;
/// `Microsoft-Windows-Kernel-Process`.
pub const KERNEL_PROCESS_PROVIDER: u128 = 0x22fb2cd6_0e7b_422b_a0c7_2fad1fd0e716;
/// `WINEVENT_KEYWORD_PROCESS`: process start/stop only (no thread or image
/// load events).
pub const KERNEL_PROCESS_KEYWORD: u64 = 0x10;
/// Kernel-Process `ProcessStart`.
pub const PROCESS_START_EVENT_ID: u16 = 1;
/// Kernel-Process `ProcessStop`.
pub const PROCESS_STOP_EVENT_ID: u16 = 2;

/// DNS-Client: query completed (3008), cache lookup result (3018), wire
/// query response (3020). All carry `QueryName` and `QueryResults`.
pub const DNS_RESULT_EVENT_IDS: [u16; 3] = [3008, 3018, 3020];

/// 100ns ticks between 1601-01-01 and 1970-01-01.
const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

/// Converts an ETW header / `FILETIME` timestamp to Unix milliseconds.
pub fn filetime_to_unix_ms(filetime: i64) -> UnixMs {
    (filetime - FILETIME_UNIX_EPOCH).div_euclid(10_000)
}

/// Current wall-clock time in Unix milliseconds.
pub fn unix_now_ms() -> UnixMs {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Raw TDH property access for one event. Implemented over ferrisetw's
/// parser at runtime and over fixture maps in tests.
pub trait EventProperties {
    /// Raw property bytes as laid out in the event payload.
    fn raw(&self, name: &str) -> Option<Vec<u8>>;
    /// Decoded string property (UTF-16/ANSI).
    fn string(&self, name: &str) -> Option<String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NetOp {
    Send,
    Recv,
    Connect,
    Accept,
    Disconnect,
}

/// Kernel-Network event ids the collector keeps, with their transport and
/// operation. Ids not listed are ignored on purpose: 14/30 retransmit (not
/// application bytes), 16/32 reconnect, 17/49 failures, 18/34 protocol copy
/// (would double count received bytes). The same table feeds the provider's
/// event-id filter, so the session never delivers an id [`classify`] drops.
const KERNEL_NETWORK_EVENTS: [(u16, Transport, NetOp); 14] = [
    (10, Transport::Tcp, NetOp::Send),
    (26, Transport::Tcp, NetOp::Send),
    (11, Transport::Tcp, NetOp::Recv),
    (27, Transport::Tcp, NetOp::Recv),
    (12, Transport::Tcp, NetOp::Connect),
    (28, Transport::Tcp, NetOp::Connect),
    (13, Transport::Tcp, NetOp::Disconnect),
    (29, Transport::Tcp, NetOp::Disconnect),
    (15, Transport::Tcp, NetOp::Accept),
    (31, Transport::Tcp, NetOp::Accept),
    (42, Transport::Udp, NetOp::Send),
    (58, Transport::Udp, NetOp::Send),
    (43, Transport::Udp, NetOp::Recv),
    (59, Transport::Udp, NetOp::Recv),
];

/// Event ids for the Kernel-Network provider's event-id filter.
pub fn kernel_network_event_ids() -> Vec<u16> {
    KERNEL_NETWORK_EVENTS.iter().map(|(id, ..)| *id).collect()
}

/// Maps a Kernel-Network event id to its transport and operation; `None` for
/// ids outside [`KERNEL_NETWORK_EVENTS`].
pub fn classify(event_id: u16) -> Option<(Transport, NetOp)> {
    KERNEL_NETWORK_EVENTS
        .iter()
        .find(|(id, ..)| *id == event_id)
        .map(|(_, transport, op)| (*transport, *op))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    MissingProperty(&'static str),
    BadLength { property: &'static str, len: usize },
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::MissingProperty(name) => write!(f, "missing property '{name}'"),
            DecodeError::BadLength { property, len } => {
                write!(f, "property '{property}' has unexpected length {len}")
            }
        }
    }
}

/// One decoded Kernel-Network event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelNetEvent {
    /// Payload `PID` when present and non-zero, else the event header PID.
    pub pid: u32,
    pub transport: Transport,
    pub op: NetOp,
    pub size: u64,
    pub local_ip: IpAddr,
    pub local_port: u16,
    pub remote_ip: IpAddr,
    pub remote_port: u16,
}

/// Decodes a Kernel-Network event. `Ok(None)` for ignored event ids and for
/// events that resolve to PID 0.
pub fn decode_kernel_network(
    event_id: u16,
    header_pid: u32,
    props: &impl EventProperties,
) -> Result<Option<KernelNetEvent>, DecodeError> {
    let Some((transport, op)) = classify(event_id) else {
        return Ok(None);
    };
    // Network events can be logged in DPC/interrupt context, where the header
    // PID is whichever process was interrupted (often 0, the idle process).
    // The payload `PID` names the owner; legacy templates without it fall
    // back to the header.
    let pid = props
        .raw("PID")
        .and_then(|raw| size_from_bytes(&raw))
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0)
        .unwrap_or(header_pid);
    if pid == 0 {
        return Ok(None);
    }
    let size = match op {
        NetOp::Send | NetOp::Recv => decode_size(props)?,
        _ => props
            .raw("size")
            .and_then(|raw| size_from_bytes(&raw))
            .unwrap_or(0),
    };
    Ok(Some(KernelNetEvent {
        pid,
        transport,
        op,
        size,
        local_ip: decode_addr(props, "saddr")?,
        local_port: decode_port(props, "sport")?,
        remote_ip: decode_addr(props, "daddr")?,
        remote_port: decode_port(props, "dport")?,
    }))
}

fn required(props: &impl EventProperties, name: &'static str) -> Result<Vec<u8>, DecodeError> {
    props.raw(name).ok_or(DecodeError::MissingProperty(name))
}

fn size_from_bytes(raw: &[u8]) -> Option<u64> {
    match raw.len() {
        4 => Some(u64::from(u32::from_le_bytes(raw.try_into().ok()?))),
        8 => Some(u64::from_le_bytes(raw.try_into().ok()?)),
        _ => None,
    }
}

fn decode_size(props: &impl EventProperties) -> Result<u64, DecodeError> {
    let raw = required(props, "size")?;
    size_from_bytes(&raw).ok_or(DecodeError::BadLength {
        property: "size",
        len: raw.len(),
    })
}

/// IPv4 (4 bytes) or IPv6 (16 bytes), network order; v4-mapped IPv6 is
/// canonicalised to IPv4 so both paths produce the same key.
fn decode_addr(props: &impl EventProperties, name: &'static str) -> Result<IpAddr, DecodeError> {
    let raw = required(props, name)?;
    let ip = match raw.as_slice() {
        &[a, b, c, d] => IpAddr::V4(Ipv4Addr::new(a, b, c, d)),
        bytes => match <[u8; 16]>::try_from(bytes) {
            Ok(bytes) => IpAddr::V6(Ipv6Addr::from(bytes)),
            Err(_) => {
                return Err(DecodeError::BadLength {
                    property: name,
                    len: bytes.len(),
                })
            }
        },
    };
    Ok(ip.to_canonical())
}

/// `win:Port` is a network-order u16. A 4-byte variant carries the same
/// network-order port in its first two bytes (same layout as the
/// `MIB_*ROW_OWNER_PID` port fields).
fn decode_port(props: &impl EventProperties, name: &'static str) -> Result<u16, DecodeError> {
    let raw = required(props, name)?;
    match raw.len() {
        2 | 4 => Ok(u16::from_be_bytes([raw[0], raw[1]])),
        len => Err(DecodeError::BadLength {
            property: name,
            len,
        }),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ConnTuple {
    pid: u32,
    local_port: u16,
    remote_ip: IpAddr,
    remote_port: u16,
}

/// Remembers which side opened each TCP connection (connect = outbound,
/// accept = inbound) so later send/receive events carry the connection's
/// direction. Bounded: cleared when `capacity` is reached.
#[derive(Debug)]
pub struct ConnectionDirections {
    map: HashMap<ConnTuple, Direction>,
    capacity: usize,
}

impl Default for ConnectionDirections {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CAPACITY)
    }
}

impl ConnectionDirections {
    pub const DEFAULT_CAPACITY: usize = 65_536;

    pub fn new(capacity: usize) -> Self {
        Self {
            map: HashMap::new(),
            capacity: capacity.max(1),
        }
    }

    /// Direction of the connection `event` belongs to, updating state.
    pub fn observe(&mut self, event: &KernelNetEvent) -> Direction {
        if event.transport == Transport::Udp {
            return Direction::Unknown;
        }
        let tuple = ConnTuple {
            pid: event.pid,
            local_port: event.local_port,
            remote_ip: event.remote_ip,
            remote_port: event.remote_port,
        };
        match event.op {
            NetOp::Connect | NetOp::Accept => {
                let direction = if event.op == NetOp::Connect {
                    Direction::Outbound
                } else {
                    Direction::Inbound
                };
                if self.map.len() >= self.capacity && !self.map.contains_key(&tuple) {
                    self.map.clear();
                }
                self.map.insert(tuple, direction);
                direction
            }
            NetOp::Disconnect => self.map.remove(&tuple).unwrap_or(Direction::Unknown),
            NetOp::Send | NetOp::Recv => {
                self.map.get(&tuple).copied().unwrap_or(Direction::Unknown)
            }
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Turns a decoded event into a [`FlowEvent`]. Disconnects produce none.
pub fn to_flow_event(
    event: &KernelNetEvent,
    process: ProcessKey,
    direction: Direction,
    ts_unix_ms: UnixMs,
) -> Option<FlowEvent> {
    let activity = match event.op {
        NetOp::Send => FlowActivity::Sent { bytes: event.size },
        NetOp::Recv => FlowActivity::Received { bytes: event.size },
        NetOp::Connect | NetOp::Accept => FlowActivity::Connected,
        NetOp::Disconnect => return None,
    };
    Some(FlowEvent {
        key: FlowKey {
            process,
            transport: event.transport,
            direction,
            remote_ip: event.remote_ip,
            remote_port: event.remote_port,
        },
        activity,
        ts_unix_ms,
    })
}

/// Decodes a DNS-Client result event. `None` for other ids, failed queries
/// or answers without addresses. The event carries no TTL, so `ttl_secs` is
/// 0 and `DnsCache` clamps it to its minimum.
pub fn decode_dns(
    event_id: u16,
    header_pid: u32,
    ts_unix_ms: UnixMs,
    props: &impl EventProperties,
) -> Option<DnsObservation> {
    if !DNS_RESULT_EVENT_IDS.contains(&event_id) {
        return None;
    }
    let status = props
        .raw("QueryStatus")
        .or_else(|| props.raw("Status"))
        .and_then(|raw| size_from_bytes(&raw));
    if status.is_some_and(|status| status != 0) {
        return None;
    }
    let query = props.string("QueryName")?;
    let query = query.trim().trim_end_matches('.');
    if query.is_empty() {
        return None;
    }
    let answers = parse_query_results(&props.string("QueryResults")?);
    if answers.is_empty() {
        return None;
    }
    // Newer event versions name the real client in `ClientPID`; the header
    // PID can be the DNS cache service.
    let pid = props
        .raw("ClientPID")
        .and_then(|raw| size_from_bytes(&raw))
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0)
        .unwrap_or(header_pid);
    Some(DnsObservation {
        pid: Some(pid),
        query: query.to_string(),
        answers,
        ttl_secs: 0,
        ts_unix_ms,
    })
}

/// One decoded Kernel-Process start or stop event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessLifecycleEvent {
    Start {
        key: ProcessKey,
        parent_pid: u32,
        /// NT device path, e.g. `\Device\HarddiskVolume3\Windows\notepad.exe`.
        image_name: String,
    },
    Stop {
        key: ProcessKey,
    },
}

/// Decodes a Kernel-Process event. `Ok(None)` for other ids. The process is
/// named by the `ProcessID` property, not the header (a start event is
/// logged by the parent). Every template version (start v0-v4, stop v0-v2)
/// carries `ProcessID` and `CreateTime` (`win:FILETIME`); starts also carry
/// `ParentProcessID` and `ImageName` (`win:UnicodeString`).
pub fn decode_kernel_process(
    event_id: u16,
    props: &impl EventProperties,
) -> Result<Option<ProcessLifecycleEvent>, DecodeError> {
    if event_id != PROCESS_START_EVENT_ID && event_id != PROCESS_STOP_EVENT_ID {
        return Ok(None);
    }
    let key = ProcessKey {
        pid: decode_u32(props, "ProcessID")?,
        start_time_ticks: decode_filetime(props, "CreateTime")?,
    };
    if event_id == PROCESS_STOP_EVENT_ID {
        return Ok(Some(ProcessLifecycleEvent::Stop { key }));
    }
    let image_name = props
        .string("ImageName")
        .ok_or(DecodeError::MissingProperty("ImageName"))?;
    let image_name = image_name.trim_end_matches('\0').trim().to_string();
    if image_name.is_empty() {
        return Ok(None);
    }
    Ok(Some(ProcessLifecycleEvent::Start {
        key,
        parent_pid: decode_u32(props, "ParentProcessID")?,
        image_name,
    }))
}

fn decode_u32(props: &impl EventProperties, name: &'static str) -> Result<u32, DecodeError> {
    let raw = required(props, name)?;
    let bytes: [u8; 4] = raw
        .as_slice()
        .try_into()
        .map_err(|_| DecodeError::BadLength {
            property: name,
            len: raw.len(),
        })?;
    Ok(u32::from_le_bytes(bytes))
}

fn decode_filetime(props: &impl EventProperties, name: &'static str) -> Result<u64, DecodeError> {
    let raw = required(props, name)?;
    let bytes: [u8; 8] = raw
        .as_slice()
        .try_into()
        .map_err(|_| DecodeError::BadLength {
            property: name,
            len: raw.len(),
        })?;
    Ok(u64::from_le_bytes(bytes))
}

/// Parses DNS-Client `QueryResults`, e.g.
/// `"type:  5 edge.example.net;::ffff:93.184.216.34;2606:2800::1;"`.
/// CNAME (`type: N name`) entries are skipped; v4-mapped addresses become
/// IPv4.
pub fn parse_query_results(results: &str) -> Vec<IpAddr> {
    let mut answers = Vec::new();
    for token in results.split(';').map(str::trim) {
        if token.is_empty() || token.starts_with("type:") {
            continue;
        }
        if let Ok(ip) = token.parse::<IpAddr>() {
            let ip = ip.to_canonical();
            if !answers.contains(&ip) {
                answers.push(ip);
            }
        }
    }
    answers
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// Property bytes as TDH lays them out in the payload.
    #[derive(Default)]
    struct Props {
        raw: HashMap<&'static str, Vec<u8>>,
        strings: HashMap<&'static str, String>,
    }

    impl Props {
        fn u32(mut self, name: &'static str, value: u32) -> Self {
            self.raw.insert(name, value.to_le_bytes().to_vec());
            self
        }

        fn u64(mut self, name: &'static str, value: u64) -> Self {
            self.raw.insert(name, value.to_le_bytes().to_vec());
            self
        }

        fn string(mut self, name: &'static str, value: &str) -> Self {
            self.strings.insert(name, value.to_string());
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

    const CREATE: u64 = 134_090_000_000_000_000;
    const GIT: &str = r"\Device\HarddiskVolume3\Program Files\Git\mingw64\bin\git.exe";

    /// `ProcessStart` v3 as logged on Windows 11 (fields not read omitted).
    fn start_v3() -> Props {
        Props::default()
            .u32("ProcessID", 4_812)
            .u64("ProcessSequenceNumber", 9_001)
            .u64("CreateTime", CREATE)
            .u32("ParentProcessID", 7_300)
            .u64("ParentProcessSequenceNumber", 8_000)
            .u32("SessionID", 1)
            .string("ImageName", GIT)
    }

    #[test]
    fn the_filter_ids_are_exactly_the_ids_classify_keeps() {
        let mut filter = kernel_network_event_ids();
        filter.sort_unstable();
        let kept: Vec<u16> = (0..=u16::MAX)
            .filter(|id| classify(*id).is_some())
            .collect();
        assert_eq!(filter, kept);
        for ignored in [14, 16, 17, 18, 30, 32, 33, 34, 49] {
            assert!(!filter.contains(&ignored));
        }
    }

    #[test]
    fn a_process_start_decodes_pid_create_time_parent_and_image() {
        let event = decode_kernel_process(PROCESS_START_EVENT_ID, &start_v3()).unwrap();
        assert_eq!(
            event,
            Some(ProcessLifecycleEvent::Start {
                key: ProcessKey {
                    pid: 4_812,
                    start_time_ticks: CREATE,
                },
                parent_pid: 7_300,
                image_name: GIT.to_string(),
            })
        );
    }

    #[test]
    fn a_process_stop_decodes_its_key() {
        let props = Props::default()
            .u32("ProcessID", 4_812)
            .u64("CreateTime", CREATE)
            .u64("ExitTime", CREATE + 5_000_000)
            .u32("ExitCode", 0)
            .string("ImageName", "git.exe");
        assert_eq!(
            decode_kernel_process(PROCESS_STOP_EVENT_ID, &props).unwrap(),
            Some(ProcessLifecycleEvent::Stop {
                key: ProcessKey {
                    pid: 4_812,
                    start_time_ticks: CREATE,
                },
            })
        );
    }

    #[test]
    fn other_kernel_process_events_are_ignored() {
        // 3/4 thread start/stop, 5 image load.
        for id in [3, 4, 5, 15] {
            assert_eq!(decode_kernel_process(id, &start_v3()), Ok(None));
        }
    }

    #[test]
    fn malformed_process_events_are_decode_errors() {
        let missing = Props::default().u64("CreateTime", CREATE);
        assert_eq!(
            decode_kernel_process(PROCESS_START_EVENT_ID, &missing),
            Err(DecodeError::MissingProperty("ProcessID"))
        );
        let short = start_v3().u32("CreateTime", 1);
        assert_eq!(
            decode_kernel_process(PROCESS_STOP_EVENT_ID, &short),
            Err(DecodeError::BadLength {
                property: "CreateTime",
                len: 4,
            })
        );
        let unnamed = start_v3().string("ImageName", "");
        assert_eq!(
            decode_kernel_process(PROCESS_START_EVENT_ID, &unnamed),
            Ok(None)
        );
    }
}
