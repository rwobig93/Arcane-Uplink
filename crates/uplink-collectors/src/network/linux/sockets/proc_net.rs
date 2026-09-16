//! `/proc/net/{tcp,tcp6,udp,udp6}` parsing: last-resort endpoint listing
//! when netlink `sock_diag` is unavailable. No byte counters.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use uplink_proto::network::Transport;

use super::super::procfs::ProcFs;
use super::{SocketRecord, SocketTable};
use crate::error::SourceError;

/// Parses one `/proc/net/*` table. Columns after the optional `N:` slot
/// prefix: local, remote, state, tx:rx queue, timer, retransmits, uid,
/// timeout, inode.
pub fn parse_proc_net(contents: &str, transport: Transport) -> Vec<SocketRecord> {
    contents
        .lines()
        .filter_map(|line| {
            let mut fields: Vec<&str> = line.split_ascii_whitespace().collect();
            if fields.first().is_some_and(|f| f.ends_with(':')) {
                fields.remove(0);
            }
            if fields.len() < 9 {
                return None;
            }
            Some(SocketRecord {
                transport,
                local: parse_hex_endpoint(fields[0])?,
                remote: parse_hex_endpoint(fields[1])?,
                state: u8::from_str_radix(fields[2], 16).ok()?,
                uid: fields[6].parse().ok()?,
                inode: fields[8].parse().ok()?,
                bytes_acked: None,
                bytes_received: None,
            })
        })
        .collect()
}

/// `0100007F:1451` (IPv4) or 32 hex digits + port (IPv6). Addresses are
/// printed as host-endian 32-bit words, so each word's bytes are reversed
/// on little-endian hosts.
pub fn parse_hex_endpoint(field: &str) -> Option<SocketAddr> {
    let (addr, port) = field.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let ip = match addr.len() {
        8 => IpAddr::V4(Ipv4Addr::from(
            u32::from_str_radix(addr, 16).ok()?.to_ne_bytes(),
        )),
        32 => {
            let mut octets = [0u8; 16];
            for (i, chunk) in octets.chunks_mut(4).enumerate() {
                let word = u32::from_str_radix(addr.get(i * 8..i * 8 + 8)?, 16).ok()?;
                chunk.copy_from_slice(&word.to_ne_bytes());
            }
            IpAddr::V6(Ipv6Addr::from(octets))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

#[derive(Debug)]
pub struct ProcNetTable {
    proc: ProcFs,
}

impl ProcNetTable {
    pub fn new(proc: ProcFs) -> Self {
        Self { proc }
    }
}

impl SocketTable for ProcNetTable {
    fn dump(&mut self) -> Result<Vec<SocketRecord>, SourceError> {
        let tcp = self
            .proc
            .read("net/tcp")
            .ok_or_else(|| SourceError::Unavailable("/proc/net/tcp unreadable".into()))?;
        let mut records = parse_proc_net(&tcp, Transport::Tcp);
        for (file, transport) in [
            ("net/tcp6", Transport::Tcp),
            ("net/udp", Transport::Udp),
            ("net/udp6", Transport::Udp),
        ] {
            if let Some(contents) = self.proc.read(file) {
                records.extend(parse_proc_net(&contents, transport));
            }
        }
        Ok(records)
    }
}
