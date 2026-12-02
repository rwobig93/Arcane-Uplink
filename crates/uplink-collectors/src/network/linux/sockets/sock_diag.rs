//! Hand-rolled `NETLINK_SOCK_DIAG` inet dump (`SOCK_DIAG_BY_FAMILY`,
//! `INET_DIAG_INFO`) with pure request builders and response decoders.
//!
//! An early spike saw `bytes_received` stay near zero while `bytes_acked`
//! matched iperf3. Root cause: the spike dumped `AF_INET` only, but
//! `iperf3 -s` listens on a dual-stack `::` socket, so the accepted
//! (receiving) sockets are `AF_INET6` with v4-mapped addresses and never
//! appeared; the IPv4 sockets it did see were the senders, whose
//! `bytes_received` is legitimately tiny. This dump always covers both
//! families (verified by the live degraded test).

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use uplink_proto::network::Transport;

use super::{SocketRecord, SocketTable};
use crate::error::SourceError;

pub const SOCK_DIAG_BY_FAMILY: u16 = 20;
pub const NLMSG_ERROR: u16 = 2;
pub const NLMSG_DONE: u16 = 3;
pub const NLM_F_REQUEST: u16 = 0x1;
pub const NLM_F_DUMP: u16 = 0x300;
pub const INET_DIAG_INFO: u16 = 2;
pub const AF_INET: u8 = 2;
pub const AF_INET6: u8 = 10;
pub const IPPROTO_TCP: u8 = 6;
pub const IPPROTO_UDP: u8 = 17;

const NLMSG_HDR_LEN: usize = 16;
const INET_DIAG_REQ_V2_LEN: usize = 56;
const INET_DIAG_MSG_LEN: usize = 72;
/// `offsetof(struct tcp_info, tcpi_bytes_acked)`.
pub const TCPI_BYTES_ACKED_OFFSET: usize = 120;
/// `offsetof(struct tcp_info, tcpi_bytes_received)`.
pub const TCPI_BYTES_RECEIVED_OFFSET: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DumpItem {
    Socket(SocketRecord),
    Done,
    /// Negative errno from `NLMSG_ERROR`.
    Error(i32),
}

/// `nlmsghdr` + `inet_diag_req_v2` requesting every state with `tcp_info`.
pub fn build_request(family: u8, protocol: u8, seq: u32) -> Vec<u8> {
    let len = NLMSG_HDR_LEN + INET_DIAG_REQ_V2_LEN;
    let mut buf = Vec::with_capacity(len);
    buf.extend_from_slice(&(len as u32).to_ne_bytes());
    buf.extend_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    buf.extend_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    buf.extend_from_slice(&seq.to_ne_bytes());
    buf.extend_from_slice(&0u32.to_ne_bytes());
    buf.push(family);
    buf.push(protocol);
    buf.push(1 << (INET_DIAG_INFO - 1));
    buf.push(0);
    buf.extend_from_slice(&u32::MAX.to_ne_bytes()); // idiag_states: all
    buf.resize(len, 0); // inet_diag_sockid: wildcard
    buf
}

/// Decodes every netlink message in one `recv` buffer.
pub fn parse_messages(buf: &[u8], protocol: u8) -> Result<Vec<DumpItem>, SourceError> {
    let mut items = Vec::new();
    let mut offset = 0;
    while offset + NLMSG_HDR_LEN <= buf.len() {
        let len = u32::from_ne_bytes(slice4(buf, offset)) as usize;
        let kind = u16::from_ne_bytes([buf[offset + 4], buf[offset + 5]]);
        if len < NLMSG_HDR_LEN || offset + len > buf.len() {
            return Err(SourceError::Parse(format!(
                "netlink message length {len} at offset {offset} exceeds buffer {}",
                buf.len()
            )));
        }
        let payload = &buf[offset + NLMSG_HDR_LEN..offset + len];
        match kind {
            NLMSG_DONE => items.push(DumpItem::Done),
            NLMSG_ERROR if payload.len() >= 4 => {
                items.push(DumpItem::Error(i32::from_ne_bytes(slice4(payload, 0))))
            }
            SOCK_DIAG_BY_FAMILY => {
                if let Some(record) = parse_inet_diag_msg(payload, protocol) {
                    items.push(DumpItem::Socket(record));
                }
            }
            _ => {}
        }
        offset += align4(len);
    }
    Ok(items)
}

/// `inet_diag_msg` + rtattrs.
pub fn parse_inet_diag_msg(payload: &[u8], protocol: u8) -> Option<SocketRecord> {
    if payload.len() < INET_DIAG_MSG_LEN {
        return None;
    }
    let family = payload[0];
    let state = payload[1];
    let sport = u16::from_be_bytes([payload[4], payload[5]]);
    let dport = u16::from_be_bytes([payload[6], payload[7]]);
    let src = ip_from(family, &payload[8..24])?;
    let dst = ip_from(family, &payload[24..40])?;
    let uid = u32::from_ne_bytes(slice4(payload, 64));
    let inode = u32::from_ne_bytes(slice4(payload, 68));
    let mut record = SocketRecord {
        transport: if protocol == IPPROTO_UDP {
            Transport::Udp
        } else {
            Transport::Tcp
        },
        state,
        local: SocketAddr::new(src, sport),
        remote: SocketAddr::new(dst, dport),
        uid,
        inode: u64::from(inode),
        bytes_acked: None,
        bytes_received: None,
    };
    let mut offset = INET_DIAG_MSG_LEN;
    while offset + 4 <= payload.len() {
        let len = u16::from_ne_bytes([payload[offset], payload[offset + 1]]) as usize;
        let kind = u16::from_ne_bytes([payload[offset + 2], payload[offset + 3]]);
        if len < 4 || offset + len > payload.len() {
            break;
        }
        if kind == INET_DIAG_INFO && record.transport == Transport::Tcp {
            let (acked, received) = parse_tcp_info_bytes(&payload[offset + 4..offset + len]);
            record.bytes_acked = acked;
            record.bytes_received = received;
        }
        offset += align4(len);
    }
    Some(record)
}

/// `(bytes_acked, bytes_received)`; `None` when the kernel's `tcp_info` is
/// too short to contain the field (pre-4.1/4.2 kernels).
pub fn parse_tcp_info_bytes(info: &[u8]) -> (Option<u64>, Option<u64>) {
    let read = |offset: usize| {
        info.get(offset..offset + 8)
            .map(|b| u64::from_ne_bytes(b.try_into().unwrap_or([0; 8])))
    };
    (
        read(TCPI_BYTES_ACKED_OFFSET),
        read(TCPI_BYTES_RECEIVED_OFFSET),
    )
}

fn ip_from(family: u8, raw: &[u8]) -> Option<IpAddr> {
    match family {
        AF_INET => Some(IpAddr::V4(Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]))),
        AF_INET6 => {
            let octets: [u8; 16] = raw.try_into().ok()?;
            Some(IpAddr::V6(Ipv6Addr::from(octets)))
        }
        _ => None,
    }
}

fn slice4(buf: &[u8], offset: usize) -> [u8; 4] {
    [
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ]
}

fn align4(len: usize) -> usize {
    (len + 3) & !3
}

/// Blocking netlink socket performing full dumps.
#[derive(Debug)]
pub struct SockDiagTable {
    fd: OwnedFd,
    seq: u32,
    udp_supported: bool,
    buf: Vec<u8>,
}

impl SockDiagTable {
    pub fn open() -> Result<Self, SourceError> {
        // SAFETY: plain socket(2) call; the fd is owned immediately.
        let raw = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                libc::NETLINK_SOCK_DIAG,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: `raw` is a freshly created, valid descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let timeout = libc::timeval {
            tv_sec: 2,
            tv_usec: 0,
        };
        // SAFETY: valid fd and correctly sized timeval.
        unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                (&timeout as *const libc::timeval).cast(),
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
        }
        let mut table = Self {
            fd,
            seq: 0,
            udp_supported: true,
            buf: vec![0; 64 * 1024],
        };
        table.dump_one(AF_INET, IPPROTO_TCP)?;
        Ok(table)
    }

    pub fn dump_one(&mut self, family: u8, protocol: u8) -> Result<Vec<SocketRecord>, SourceError> {
        let mut records = Vec::new();
        for buf in self.dump_raw(family, protocol)? {
            for item in parse_messages(&buf, protocol)? {
                match item {
                    DumpItem::Socket(record) => records.push(record),
                    DumpItem::Done => {}
                    DumpItem::Error(code) => {
                        return Err(SourceError::Io(format!(
                            "sock_diag dump failed: {}",
                            io::Error::from_raw_os_error(-code)
                        )))
                    }
                }
            }
        }
        Ok(records)
    }

    /// Raw `recv` buffers of one dump, up to and including `NLMSG_DONE`
    /// (or an `NLMSG_ERROR`). Used for fixture capture.
    pub fn dump_raw(&mut self, family: u8, protocol: u8) -> Result<Vec<Vec<u8>>, SourceError> {
        self.seq = self.seq.wrapping_add(1);
        let request = build_request(family, protocol, self.seq);
        // SAFETY: zeroed sockaddr_nl is valid; nl_pid 0 addresses the kernel.
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        // SAFETY: buffer and address pointers/lengths are valid.
        let sent = unsafe {
            libc::sendto(
                self.fd.as_raw_fd(),
                request.as_ptr().cast(),
                request.len(),
                0,
                (&addr as *const libc::sockaddr_nl).cast(),
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let mut buffers = Vec::new();
        loop {
            // SAFETY: receive into an owned buffer of the given length.
            let n = unsafe {
                libc::recv(
                    self.fd.as_raw_fd(),
                    self.buf.as_mut_ptr().cast(),
                    self.buf.len(),
                    0,
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error().into());
            }
            if n == 0 {
                return Ok(buffers);
            }
            let chunk = self.buf[..n as usize].to_vec();
            let finished = parse_messages(&chunk, protocol)?
                .iter()
                .any(|item| matches!(item, DumpItem::Done | DumpItem::Error(_)));
            buffers.push(chunk);
            if finished {
                return Ok(buffers);
            }
        }
    }
}

impl SocketTable for SockDiagTable {
    fn dump(&mut self) -> Result<Vec<SocketRecord>, SourceError> {
        let mut records = self.dump_one(AF_INET, IPPROTO_TCP)?;
        records.extend(self.dump_one(AF_INET6, IPPROTO_TCP)?);
        if self.udp_supported {
            // udp_diag may be missing (CONFIG_INET_UDP_DIAG): keep TCP only.
            match (
                self.dump_one(AF_INET, IPPROTO_UDP),
                self.dump_one(AF_INET6, IPPROTO_UDP),
            ) {
                (Ok(v4), Ok(v6)) => {
                    records.extend(v4);
                    records.extend(v6);
                }
                _ => self.udp_supported = false,
            }
        }
        Ok(records)
    }
}
