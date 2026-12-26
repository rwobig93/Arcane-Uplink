//! DNS wire-format, IP/UDP and base64 parsing plus the classic BPF socket
//! filter used by the raw port-53 capture. All pure and fixture-tested.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

const TYPE_A: u16 = 1;
const TYPE_AAAA: u16 = 28;
const CLASS_IN: u16 = 1;
const MAX_POINTER_JUMPS: usize = 32;
pub const DNS_PORT: u16 = 53;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsAnswers {
    /// First question name (what the application asked for; CNAME targets
    /// are not substituted).
    pub query: String,
    pub answers: Vec<IpAddr>,
    /// Minimum TTL across address answers.
    pub ttl_secs: u32,
}

fn be16(buf: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(buf.get(at..at + 2)?.try_into().ok()?))
}

fn be32(buf: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(buf.get(at..at + 4)?.try_into().ok()?))
}

/// Drops control and text direction characters, so a name cannot disguise
/// itself or break the line it is shown on.
pub fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        })
        .collect()
}

/// What ties a reply to its query.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DnsQuestion {
    pub id: u16,
    pub response: bool,
    /// Lower case: resolvers may randomise the case.
    pub name: String,
    pub qtype: u16,
}

/// Header id and first question of a query or response.
pub fn parse_question(msg: &[u8]) -> Option<DnsQuestion> {
    if be16(msg, 4)? == 0 {
        return None;
    }
    let (name, pos) = read_name(msg, 12)?;
    Some(DnsQuestion {
        id: be16(msg, 0)?,
        response: be16(msg, 2)? & 0x8000 != 0,
        name: name.to_ascii_lowercase(),
        qtype: be16(msg, pos)?,
    })
}

/// Successful responses with at least one A/AAAA answer.
pub fn parse_dns_response(msg: &[u8]) -> Option<DnsAnswers> {
    let flags = be16(msg, 2)?;
    if flags & 0x8000 == 0 || flags & 0x000f != 0 {
        return None;
    }
    let questions = be16(msg, 4)?;
    let answer_count = be16(msg, 6)?;
    if questions == 0 {
        return None;
    }
    let (query, mut pos) = read_name(msg, 12)?;
    pos += 4;
    for _ in 1..questions {
        pos = read_name(msg, pos)?.1 + 4;
    }
    let mut answers = Vec::new();
    let mut ttl = u32::MAX;
    for _ in 0..answer_count {
        pos = read_name(msg, pos)?.1;
        let rtype = be16(msg, pos)?;
        let class = be16(msg, pos + 2)?;
        let rttl = be32(msg, pos + 4)?;
        let rdlen = be16(msg, pos + 8)? as usize;
        let rdata = msg.get(pos + 10..pos + 10 + rdlen)?;
        pos += 10 + rdlen;
        if class != CLASS_IN {
            continue;
        }
        if let Some(ip) = address_rdata(rtype, rdata) {
            answers.push(ip);
            ttl = ttl.min(rttl);
        }
    }
    if answers.is_empty() {
        return None;
    }
    Some(DnsAnswers {
        query,
        answers,
        ttl_secs: ttl,
    })
}

pub fn address_rdata(rtype: u16, rdata: &[u8]) -> Option<IpAddr> {
    match rtype {
        TYPE_A => Some(IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(rdata).ok()?))),
        TYPE_AAAA => Some(IpAddr::V6(Ipv6Addr::from(
            <[u8; 16]>::try_from(rdata).ok()?,
        ))),
        _ => None,
    }
}

/// Reads a (possibly compressed) name; returns it without the trailing dot
/// and the offset just past its in-place encoding.
pub fn read_name(msg: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut pos = start;
    let mut end = None;
    let mut jumps = 0;
    let mut total = 0usize;
    loop {
        let len = *msg.get(pos)? as usize;
        match len & 0xC0 {
            0x00 if len == 0 => {
                end.get_or_insert(pos + 1);
                break;
            }
            0x00 => {
                let label = msg.get(pos + 1..pos + 1 + len)?;
                total += len + 1;
                if total > 255 {
                    return None;
                }
                labels.push(String::from_utf8_lossy(label).into_owned());
                pos += 1 + len;
            }
            0xC0 => {
                let pointer = ((len & 0x3F) << 8) | *msg.get(pos + 1)? as usize;
                end.get_or_insert(pos + 2);
                jumps += 1;
                if jumps > MAX_POINTER_JUMPS || pointer >= msg.len() {
                    return None;
                }
                pos = pointer;
            }
            _ => return None,
        }
    }
    Some((clean_name(&labels.join(".")), end?))
}

/// One uncompressed resource record (systemd-resolved varlink `raw`):
/// `(name, type, ttl, rdata)`.
pub fn parse_resource_record(wire: &[u8]) -> Option<(String, u16, u32, Vec<u8>)> {
    let (name, pos) = read_name(wire, 0)?;
    let rtype = be16(wire, pos)?;
    let ttl = be32(wire, pos + 4)?;
    let rdlen = be16(wire, pos + 8)? as usize;
    let rdata = wire.get(pos + 10..pos + 10 + rdlen)?.to_vec();
    Some((name, rtype, ttl, rdata))
}

/// A UDP datagram to or from port 53.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DnsPacket<'a> {
    pub source: SocketAddr,
    pub destination: SocketAddr,
    pub payload: &'a [u8],
}

/// Reads an IPv4/IPv6 packet carrying UDP with either port 53 (unfragmented,
/// no IPv6 extension headers).
pub fn udp_dns_packet(packet: &[u8]) -> Option<DnsPacket<'_>> {
    let (protocol, l4, source, destination) = match packet.first()? >> 4 {
        4 => {
            let ihl = (packet[0] & 0x0F) as usize * 4;
            let frag = be16(packet, 6)?;
            if ihl < 20 || frag & 0x3FFF != 0 {
                return None;
            }
            let source = <[u8; 4]>::try_from(packet.get(12..16)?).ok()?;
            let destination = <[u8; 4]>::try_from(packet.get(16..20)?).ok()?;
            (
                *packet.get(9)?,
                ihl,
                IpAddr::from(source),
                IpAddr::from(destination),
            )
        }
        6 => {
            let source = <[u8; 16]>::try_from(packet.get(8..24)?).ok()?;
            let destination = <[u8; 16]>::try_from(packet.get(24..40)?).ok()?;
            (
                *packet.get(6)?,
                40,
                IpAddr::from(source),
                IpAddr::from(destination),
            )
        }
        _ => return None,
    };
    let source = SocketAddr::new(source.to_canonical(), be16(packet, l4)?);
    let destination = SocketAddr::new(destination.to_canonical(), be16(packet, l4 + 2)?);
    if protocol != 17 || (source.port() != DNS_PORT && destination.port() != DNS_PORT) {
        return None;
    }
    let udp_len = be16(packet, l4 + 4)? as usize;
    let end = (l4 + udp_len).min(packet.len());
    Some(DnsPacket {
        source,
        destination,
        payload: packet.get(l4 + 8..end)?,
    })
}

/// Standard-alphabet base64 with optional padding.
pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in input.bytes().filter(|c| !c.is_ascii_whitespace()) {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Classic BPF instruction `(code, jt, jf, k)`.
pub type CbpfInsn = (u16, u8, u8, u32);

/// Accepts unfragmented IPv4 or IPv6 (no extension headers) UDP packets to
/// or from port 53 (queries and responses), for `AF_PACKET`/`SOCK_DGRAM`
/// (offset 0 = network header). Keeps full-rate traffic out of userspace.
pub const DNS_FILTER: [CbpfInsn; 21] = [
    (0x30, 0, 0, 0),       // 0  ldb [0]
    (0x54, 0, 0, 0xF0),    // 1  and #0xf0
    (0x15, 0, 9, 0x40),    // 2  jeq #0x40 ? 3 : 12
    (0x30, 0, 0, 9),       // 3  ldb [9]
    (0x15, 0, 15, 17),     // 4  jeq #17 ? 5 : 20
    (0x28, 0, 0, 6),       // 5  ldh [6]
    (0x45, 13, 0, 0x1FFF), // 6  jset #0x1fff ? 20 : 7
    (0xB1, 0, 0, 0),       // 7  ldxb 4*([0]&0xf)
    (0x48, 0, 0, 0),       // 8  ldh [x+0]
    (0x15, 9, 0, 53),      // 9  jeq #53 ? 19 : 10
    (0x48, 0, 0, 2),       // 10 ldh [x+2]
    (0x15, 7, 8, 53),      // 11 jeq #53 ? 19 : 20
    (0x15, 0, 7, 0x60),    // 12 jeq #0x60 ? 13 : 20
    (0x30, 0, 0, 6),       // 13 ldb [6]
    (0x15, 0, 5, 17),      // 14 jeq #17 ? 15 : 20
    (0x28, 0, 0, 40),      // 15 ldh [40]
    (0x15, 2, 0, 53),      // 16 jeq #53 ? 19 : 17
    (0x28, 0, 0, 42),      // 17 ldh [42]
    (0x15, 0, 1, 53),      // 18 jeq #53 ? 19 : 20
    (0x06, 0, 0, 0xFFFF),  // 19 ret #65535
    (0x06, 0, 0, 0),       // 20 ret #0
];

/// Minimal interpreter for the opcodes used in [`DNS_FILTER`];
/// out-of-bounds loads return 0 like the kernel.
pub fn run_cbpf(program: &[CbpfInsn], packet: &[u8]) -> u32 {
    let (mut a, mut x, mut pc) = (0u32, 0u32, 0usize);
    while let Some(&(code, jt, jf, k)) = program.get(pc) {
        pc += 1;
        match code {
            0x30 => match packet.get(k as usize) {
                Some(b) => a = u32::from(*b),
                None => return 0,
            },
            0x28 => match be16(packet, k as usize) {
                Some(v) => a = u32::from(v),
                None => return 0,
            },
            0x48 => match be16(packet, (x + k) as usize) {
                Some(v) => a = u32::from(v),
                None => return 0,
            },
            0xB1 => match packet.get(k as usize) {
                Some(b) => x = u32::from(b & 0x0F) * 4,
                None => return 0,
            },
            0x54 => a &= k,
            0x15 => pc += usize::from(if a == k { jt } else { jf }),
            0x45 => pc += usize::from(if a & k != 0 { jt } else { jf }),
            0x06 => return k,
            _ => return 0,
        }
    }
    0
}
