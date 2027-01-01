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
use std::ops::Range;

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
    /// Little-endian `u16`; `None` when absent or not exactly 2 bytes.
    fn u16(&self, name: &str) -> Option<u16> {
        Some(u16::from_le_bytes(
            self.raw(name)?.as_slice().try_into().ok()?,
        ))
    }
    /// Little-endian `u32`; `None` when absent or not exactly 4 bytes.
    fn u32(&self, name: &str) -> Option<u32> {
        Some(u32::from_le_bytes(
            self.raw(name)?.as_slice().try_into().ok()?,
        ))
    }
    /// Little-endian `u64`; `None` when absent or not exactly 8 bytes.
    fn u64(&self, name: &str) -> Option<u64> {
        Some(u64::from_le_bytes(
            self.raw(name)?.as_slice().try_into().ok()?,
        ))
    }
    /// Network-order IPv4 (4 bytes) or IPv6 (16 bytes) address, not
    /// canonicalised; `None` when absent or of another length.
    fn ip_addr(&self, name: &str) -> Option<IpAddr> {
        ip_from_bytes(&self.raw(name)?)
    }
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

/// Byte ranges of the fields read from a version 0 Kernel-Network payload.
/// Payloads are packed, and `sport` is the last of the six.
#[derive(Debug, PartialEq, Eq)]
pub struct PayloadLayout {
    pub pid: Range<usize>,
    pub size: Range<usize>,
    pub daddr: Range<usize>,
    pub saddr: Range<usize>,
    pub dport: Range<usize>,
    pub sport: Range<usize>,
}

const IPV4: PayloadLayout = PayloadLayout {
    pid: 0..4,
    size: 4..8,
    daddr: 8..12,
    saddr: 12..16,
    dport: 16..18,
    sport: 18..20,
};

const IPV6: PayloadLayout = PayloadLayout {
    pid: 0..4,
    size: 4..8,
    daddr: 8..24,
    saddr: 24..40,
    dport: 40..42,
    sport: 42..44,
};

/// Kernel-Network event ids the collector keeps, with their transport,
/// operation and version 0 payload layout (registered manifest of Windows
/// build 26300). Ids not listed are ignored on purpose: 14/30 retransmit (not
/// application bytes), 16/32 reconnect, 17/49 failures, 18/34 protocol copy
/// (would double count received bytes). The same table feeds the provider's
/// event-id filter, so the session never delivers an id [`classify`] drops.
pub(super) static KERNEL_NETWORK_EVENTS: [(u16, Transport, NetOp, PayloadLayout); 14] = [
    (10, Transport::Tcp, NetOp::Send, IPV4),
    (26, Transport::Tcp, NetOp::Send, IPV6),
    (11, Transport::Tcp, NetOp::Recv, IPV4),
    (27, Transport::Tcp, NetOp::Recv, IPV6),
    (12, Transport::Tcp, NetOp::Connect, IPV4),
    (28, Transport::Tcp, NetOp::Connect, IPV6),
    (13, Transport::Tcp, NetOp::Disconnect, IPV4),
    (29, Transport::Tcp, NetOp::Disconnect, IPV6),
    (15, Transport::Tcp, NetOp::Accept, IPV4),
    (31, Transport::Tcp, NetOp::Accept, IPV6),
    (42, Transport::Udp, NetOp::Send, IPV4),
    (58, Transport::Udp, NetOp::Send, IPV6),
    (43, Transport::Udp, NetOp::Recv, IPV4),
    (59, Transport::Udp, NetOp::Recv, IPV6),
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
        .map(|(_, transport, op, _)| (*transport, *op))
}

/// Position of an event id in [`KERNEL_NETWORK_EVENTS`].
pub(super) fn kernel_network_slot(event_id: u16) -> Option<usize> {
    KERNEL_NETWORK_EVENTS
        .iter()
        .position(|(id, ..)| *id == event_id)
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
    let pid = uint(props, "PID")
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0)
        .unwrap_or(header_pid);
    if pid == 0 {
        return Ok(None);
    }
    let size = match op {
        NetOp::Send | NetOp::Recv => decode_size(props)?,
        _ => uint(props, "size").unwrap_or(0),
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

/// A payload the fixed offsets do not describe: another event version, or too
/// short to hold every field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotFixedLayout;

/// [`decode_kernel_network`] from fixed offsets instead of TDH properties. For
/// a payload in the layout of [`KERNEL_NETWORK_EVENTS`] the result is the same.
pub fn decode_kernel_network_fixed(
    event_id: u16,
    version: u8,
    header_pid: u32,
    payload: &[u8],
) -> Result<Option<KernelNetEvent>, NotFixedLayout> {
    let Some(slot) = kernel_network_slot(event_id) else {
        return Ok(None);
    };
    if version != 0 {
        return Err(NotFixedLayout);
    }
    let (_, transport, op, layout) = &KERNEL_NETWORK_EVENTS[slot];
    // All fields are read before the PID is judged, so a short payload is
    // never mistaken for an ignored event.
    let payload_pid = u32::from_le_bytes(field(payload, &layout.pid)?);
    let size = u32::from_le_bytes(field(payload, &layout.size)?);
    let remote_ip = address_field(payload, &layout.daddr)?;
    let local_ip = address_field(payload, &layout.saddr)?;
    let remote_port = u16::from_be_bytes(field(payload, &layout.dport)?);
    let local_port = u16::from_be_bytes(field(payload, &layout.sport)?);

    let pid = match payload_pid {
        0 => header_pid,
        pid => pid,
    };
    if pid == 0 {
        return Ok(None);
    }
    Ok(Some(KernelNetEvent {
        pid,
        transport: *transport,
        op: *op,
        size: u64::from(size),
        local_ip,
        local_port,
        remote_ip,
        remote_port,
    }))
}

fn field<const N: usize>(payload: &[u8], at: &Range<usize>) -> Result<[u8; N], NotFixedLayout> {
    payload
        .get(at.clone())
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(NotFixedLayout)
}

fn address_field(payload: &[u8], at: &Range<usize>) -> Result<IpAddr, NotFixedLayout> {
    payload
        .get(at.clone())
        .and_then(ip_from_bytes)
        .map(|ip| ip.to_canonical())
        .ok_or(NotFixedLayout)
}

/// A 4 or 8 byte unsigned property, read without copying the payload.
fn uint(props: &impl EventProperties, name: &str) -> Option<u64> {
    props.u32(name).map(u64::from).or_else(|| props.u64(name))
}

/// Re-reads a property the typed accessors rejected so the error names the
/// missing property or the offending length.
#[cold]
fn length_error(props: &impl EventProperties, name: &'static str) -> DecodeError {
    match props.raw(name) {
        Some(raw) => DecodeError::BadLength {
            property: name,
            len: raw.len(),
        },
        None => DecodeError::MissingProperty(name),
    }
}

fn decode_size(props: &impl EventProperties) -> Result<u64, DecodeError> {
    uint(props, "size").ok_or_else(|| length_error(props, "size"))
}

pub(super) fn ip_from_bytes(bytes: &[u8]) -> Option<IpAddr> {
    match *bytes {
        [a, b, c, d] => Some(IpAddr::V4(Ipv4Addr::new(a, b, c, d))),
        _ => <[u8; 16]>::try_from(bytes)
            .ok()
            .map(|bytes| IpAddr::V6(Ipv6Addr::from(bytes))),
    }
}

/// IPv4 (4 bytes) or IPv6 (16 bytes), network order; v4-mapped IPv6 is
/// canonicalised to IPv4 so both paths produce the same key.
fn decode_addr(props: &impl EventProperties, name: &'static str) -> Result<IpAddr, DecodeError> {
    props
        .ip_addr(name)
        .map(|ip| ip.to_canonical())
        .ok_or_else(|| length_error(props, name))
}

/// `win:Port` is a network-order u16. A 4-byte variant carries the same
/// network-order port in its first two bytes (same layout as the
/// `MIB_*ROW_OWNER_PID` port fields).
fn decode_port(props: &impl EventProperties, name: &'static str) -> Result<u16, DecodeError> {
    if let Some(port) = props.u16(name) {
        return Ok(u16::from_be_bytes(port.to_le_bytes()));
    }
    props
        .u32(name)
        .map(|value| {
            let [hi, lo, ..] = value.to_le_bytes();
            u16::from_be_bytes([hi, lo])
        })
        .ok_or_else(|| length_error(props, name))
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
    let status = uint(props, "QueryStatus").or_else(|| uint(props, "Status"));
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
    let pid = uint(props, "ClientPID")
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
    props.u32(name).ok_or_else(|| length_error(props, name))
}

fn decode_filetime(props: &impl EventProperties, name: &'static str) -> Result<u64, DecodeError> {
    props.u64(name).ok_or_else(|| length_error(props, name))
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

    impl Props {
        fn bytes(mut self, name: &'static str, value: &[u8]) -> Self {
            self.raw.insert(name, value.to_vec());
            self
        }
    }

    fn tcp_send(size: &[u8], port: &[u8]) -> Props {
        Props::default()
            .u32("PID", 900)
            .bytes("size", size)
            .bytes("saddr", &[10, 0, 0, 5])
            .bytes("sport", port)
            .bytes(
                "daddr",
                &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 93, 184, 216, 34],
            )
            .bytes("dport", &[0x01, 0xbb])
    }

    #[test]
    fn typed_accessors_default_to_exact_length_little_endian_reads() {
        let props = Props::default()
            .bytes("a", &[0x34, 0x12])
            .bytes("b", &[1, 0, 0, 0])
            .bytes("c", &[2, 0, 0, 0, 0, 0, 0, 0])
            .bytes("v6", &[0; 16]);
        assert_eq!(EventProperties::u16(&props, "a"), Some(0x1234));
        assert_eq!(EventProperties::u32(&props, "b"), Some(1));
        assert_eq!(EventProperties::u64(&props, "c"), Some(2));
        assert_eq!(EventProperties::u16(&props, "b"), None);
        assert_eq!(EventProperties::u32(&props, "a"), None);
        assert_eq!(EventProperties::u64(&props, "b"), None);
        assert_eq!(EventProperties::u32(&props, "missing"), None);
        assert_eq!(
            EventProperties::ip_addr(&props, "b"),
            Some(IpAddr::V4(Ipv4Addr::new(1, 0, 0, 0)))
        );
        assert_eq!(
            EventProperties::ip_addr(&props, "v6"),
            Some(IpAddr::V6(Ipv6Addr::UNSPECIFIED))
        );
        assert_eq!(EventProperties::ip_addr(&props, "a"), None);
    }

    #[test]
    fn a_kernel_network_send_decodes_through_typed_reads() {
        let event = decode_kernel_network(10, 4, &tcp_send(&[0x10, 0x27, 0, 0], &[0x1f, 0x90]))
            .unwrap()
            .unwrap();
        assert_eq!(event.pid, 900);
        assert_eq!(event.size, 10_000);
        assert_eq!(event.local_ip, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)));
        assert_eq!(event.local_port, 8080);
        assert_eq!(event.remote_ip, IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)));
        assert_eq!(event.remote_port, 443);
        let wide =
            decode_kernel_network(10, 4, &tcp_send(&[1, 0, 0, 0, 1, 0, 0, 0], &[0x1f, 0x90]))
                .unwrap()
                .unwrap();
        assert_eq!(wide.size, (1 << 32) + 1);
        let four_byte_port =
            decode_kernel_network(10, 4, &tcp_send(&[1, 0, 0, 0], &[0x1f, 0x90, 0, 0]))
                .unwrap()
                .unwrap();
        assert_eq!(four_byte_port.local_port, 8080);
    }

    #[test]
    fn malformed_kernel_network_events_keep_their_error_shape() {
        assert_eq!(
            decode_kernel_network(10, 4, &tcp_send(&[1, 2, 3], &[0x1f, 0x90])),
            Err(DecodeError::BadLength {
                property: "size",
                len: 3
            })
        );
        assert_eq!(
            decode_kernel_network(10, 4, &tcp_send(&[1, 0, 0, 0], &[1])),
            Err(DecodeError::BadLength {
                property: "sport",
                len: 1
            })
        );
        let no_addr = Props::default().u32("PID", 1).u32("size", 1);
        assert_eq!(
            decode_kernel_network(10, 4, &no_addr),
            Err(DecodeError::MissingProperty("saddr"))
        );
    }

    const IPV4_IDS: [u16; 7] = [10, 11, 12, 13, 15, 42, 43];
    const IPV6_IDS: [u16; 7] = [26, 27, 28, 29, 31, 58, 59];

    /// Every byte differs, so a wrong offset or byte order changes a field.
    fn distinct_payload() -> Vec<u8> {
        (1..=60).collect()
    }

    #[test]
    fn fixed_offsets_decode_every_kept_ipv4_event() {
        for id in IPV4_IDS {
            let (transport, op) = classify(id).unwrap();
            let expected = KernelNetEvent {
                pid: 0x0403_0201,
                transport,
                op,
                size: 0x0807_0605,
                remote_ip: IpAddr::from([9, 10, 11, 12]),
                local_ip: IpAddr::from([13, 14, 15, 16]),
                remote_port: 0x1112,
                local_port: 0x1314,
            };
            let payload = distinct_payload();
            for payload in [&payload[..], &payload[..20]] {
                let decoded = decode_kernel_network_fixed(id, 0, 4, payload);
                assert_eq!(decoded, Ok(Some(expected)), "id {id}");
            }
        }
    }

    #[test]
    fn fixed_offsets_decode_every_kept_ipv6_event() {
        for id in IPV6_IDS {
            let (transport, op) = classify(id).unwrap();
            let expected = KernelNetEvent {
                pid: 0x0403_0201,
                transport,
                op,
                size: 0x0807_0605,
                remote_ip: IpAddr::from(std::array::from_fn::<u8, 16, _>(|i| 9 + i as u8)),
                local_ip: IpAddr::from(std::array::from_fn::<u8, 16, _>(|i| 25 + i as u8)),
                remote_port: 0x292a,
                local_port: 0x2b2c,
            };
            let payload = distinct_payload();
            for payload in [&payload[..], &payload[..44]] {
                let decoded = decode_kernel_network_fixed(id, 0, 4, payload);
                assert_eq!(decoded, Ok(Some(expected)), "id {id}");
            }
        }
    }

    #[test]
    fn short_payloads_and_other_versions_are_not_decoded_from_offsets() {
        let zeros = [0; 60];
        for (ids, needed) in [(IPV4_IDS, 20), (IPV6_IDS, 44)] {
            for id in ids {
                for len in 0..needed {
                    for payload in [&distinct_payload()[..len], &zeros[..len]] {
                        let decoded = decode_kernel_network_fixed(id, 0, 4, payload);
                        assert_eq!(decoded, Err(NotFixedLayout), "id {id} length {len}");
                    }
                }
                let decoded = decode_kernel_network_fixed(id, 1, 4, &distinct_payload());
                assert_eq!(decoded, Err(NotFixedLayout), "id {id}");
            }
        }
        assert_eq!(decode_kernel_network_fixed(14, 0, 4, &zeros), Ok(None));
    }

    #[test]
    fn fixed_offsets_fall_back_to_the_header_pid() {
        for id in IPV4_IDS.into_iter().chain(IPV6_IDS) {
            let mut payload = distinct_payload();
            payload[..4].fill(0);
            let decoded = decode_kernel_network_fixed(id, 0, 77, &payload).unwrap();
            assert_eq!(decoded.unwrap().pid, 77);
            assert_eq!(decode_kernel_network_fixed(id, 0, 0, &payload), Ok(None));
        }
    }

    #[test]
    fn fixed_offsets_turn_v4_mapped_addresses_into_ipv4() {
        let mut payload = distinct_payload();
        payload[8..24].copy_from_slice(&Ipv4Addr::new(93, 184, 216, 34).to_ipv6_mapped().octets());
        payload[24..40].copy_from_slice(&Ipv4Addr::new(10, 0, 0, 5).to_ipv6_mapped().octets());
        let event = decode_kernel_network_fixed(26, 0, 4, &payload)
            .unwrap()
            .unwrap();
        assert_eq!(event.remote_ip, IpAddr::from([93, 184, 216, 34]));
        assert_eq!(event.local_ip, IpAddr::from([10, 0, 0, 5]));
    }

    /// Fails the test if a decode reaches for `raw`.
    struct TypedOnly(Props);

    impl EventProperties for TypedOnly {
        fn raw(&self, name: &str) -> Option<Vec<u8>> {
            panic!("raw read of '{name}' on the typed path");
        }

        fn u16(&self, name: &str) -> Option<u16> {
            EventProperties::u16(&self.0, name)
        }

        fn u32(&self, name: &str) -> Option<u32> {
            EventProperties::u32(&self.0, name)
        }

        fn u64(&self, name: &str) -> Option<u64> {
            EventProperties::u64(&self.0, name)
        }

        fn ip_addr(&self, name: &str) -> Option<IpAddr> {
            EventProperties::ip_addr(&self.0, name)
        }

        fn string(&self, name: &str) -> Option<String> {
            EventProperties::string(&self.0, name)
        }
    }

    #[test]
    fn successful_decodes_never_read_raw_property_bytes() {
        let net = TypedOnly(tcp_send(&[8, 0, 0, 0], &[0x1f, 0x90]));
        assert!(decode_kernel_network(10, 4, &net).unwrap().is_some());
        let process = TypedOnly(start_v3());
        assert!(decode_kernel_process(PROCESS_START_EVENT_ID, &process)
            .unwrap()
            .is_some());
    }
}
