//! Per-process storage I/O from the kernel taskstats generic-netlink family.
//!
//! `TASKSTATS_CMD_GET` returns `struct taskstats` (`linux/taskstats.h`),
//! whose `read_bytes` / `write_bytes` count bytes the block layer fetched or
//! flushed for the process. The command needs `CAP_NET_ADMIN` and works only
//! from the initial user and PID namespaces, so containers fall back to
//! `/proc/<pid>/io`. Queries use `TASKSTATS_CMD_ATTR_TGID` so the reply sums
//! every thread of the process rather than the leader thread alone.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use crate::error::SourceError;

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 1;
const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;
const TASKSTATS_GENL_NAME: &str = "TASKSTATS";
const TASKSTATS_GENL_VERSION: u8 = 1;
const TASKSTATS_CMD_GET: u8 = 1;
const TASKSTATS_TYPE_STATS: u16 = 3;
const TASKSTATS_TYPE_AGGR_PID: u16 = 4;
const TASKSTATS_TYPE_AGGR_TGID: u16 = 5;
const TASKSTATS_CMD_ATTR_TGID: u16 = 2;

const NLMSG_HDRLEN: usize = 16;
const GENL_HDRLEN: usize = 4;
const NLA_HDRLEN: usize = 4;
/// Mask removing the nested and byte-order flags from an attribute type.
const NLA_TYPE_MASK: u16 = 0x3fff;

/// `struct taskstats` field offsets; I/O accounting exists from version 4.
const STATS_VERSION: usize = 0;
const STATS_READ_BYTES: usize = 248;
const STATS_WRITE_BYTES: usize = 256;
const STATS_MIN_LEN: usize = STATS_WRITE_BYTES + 8;
const STATS_IO_VERSION: u16 = 4;

const RECV_BUFFER: usize = 8192;
const MAX_STALE_REPLIES: usize = 4;

/// Cumulative storage bytes of one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoCounters {
    pub read_bytes: u64,
    pub write_bytes: u64,
}

fn align4(len: usize) -> usize {
    (len + 3) & !3
}

fn malformed(what: &str) -> SourceError {
    SourceError::Parse(format!("taskstats reply: {what}"))
}

/// One generic-netlink message: header, `genlmsghdr` and attributes.
fn message(msg_type: u16, seq: u32, cmd: u8, version: u8, attrs: &[u8]) -> Vec<u8> {
    let len = NLMSG_HDRLEN + GENL_HDRLEN + attrs.len();
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(&(len as u32).to_ne_bytes());
    out.extend_from_slice(&msg_type.to_ne_bytes());
    out.extend_from_slice(&NLM_F_REQUEST.to_ne_bytes());
    out.extend_from_slice(&seq.to_ne_bytes());
    out.extend_from_slice(&0u32.to_ne_bytes());
    out.extend_from_slice(&[cmd, version, 0, 0]);
    out.extend_from_slice(attrs);
    out
}

fn attribute(attr_type: u16, payload: &[u8]) -> Vec<u8> {
    let len = NLA_HDRLEN + payload.len();
    let mut out = Vec::with_capacity(align4(len));
    out.extend_from_slice(&(len as u16).to_ne_bytes());
    out.extend_from_slice(&attr_type.to_ne_bytes());
    out.extend_from_slice(payload);
    out.resize(align4(len), 0);
    out
}

/// Request resolving the dynamic family id of `TASKSTATS`.
pub fn encode_family_request(seq: u32) -> Vec<u8> {
    let mut name = TASKSTATS_GENL_NAME.as_bytes().to_vec();
    name.push(0);
    message(
        GENL_ID_CTRL,
        seq,
        CTRL_CMD_GETFAMILY,
        1,
        &attribute(CTRL_ATTR_FAMILY_NAME, &name),
    )
}

/// Request for the totals of thread group `tgid`.
pub fn encode_stats_request(family: u16, seq: u32, tgid: u32) -> Vec<u8> {
    message(
        family,
        seq,
        TASKSTATS_CMD_GET,
        TASKSTATS_GENL_VERSION,
        &attribute(TASKSTATS_CMD_ATTR_TGID, &tgid.to_ne_bytes()),
    )
}

/// What one netlink datagram answered.
enum Reply<'a> {
    /// `NLMSG_ERROR` carrying a negative errno (0 is an ack).
    Error(i32),
    /// A generic-netlink payload (attributes after the headers).
    Data(&'a [u8]),
}

/// `N` bytes at `at`. Callers check the length first; a short slice reads as zeros.
fn bytes_at<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    bytes
        .get(at..at + N)
        .and_then(|slice| slice.try_into().ok())
        .unwrap_or([0; N])
}

/// The reply to request `seq` inside `datagram`.
fn find_reply(datagram: &[u8], seq: u32) -> Result<Option<Reply<'_>>, SourceError> {
    let mut offset = 0;
    while offset + NLMSG_HDRLEN <= datagram.len() {
        let header = &datagram[offset..offset + NLMSG_HDRLEN];
        let len = u32::from_ne_bytes(bytes_at(header, 0)) as usize;
        let msg_type = u16::from_ne_bytes(bytes_at(header, 4));
        let msg_seq = u32::from_ne_bytes(bytes_at(header, 8));
        if len < NLMSG_HDRLEN || offset + len > datagram.len() {
            return Err(malformed("message length is out of range"));
        }
        let body = &datagram[offset + NLMSG_HDRLEN..offset + len];
        if msg_seq == seq {
            match msg_type {
                NLMSG_ERROR => {
                    let errno = body
                        .get(0..4)
                        .ok_or_else(|| malformed("short error message"))?;
                    return Ok(Some(Reply::Error(i32::from_ne_bytes(bytes_at(errno, 0)))));
                }
                NLMSG_DONE => {}
                _ => {
                    let attrs = body
                        .get(GENL_HDRLEN..)
                        .ok_or_else(|| malformed("short generic-netlink header"))?;
                    return Ok(Some(Reply::Data(attrs)));
                }
            }
        }
        offset += align4(len);
    }
    Ok(None)
}

/// First attribute of `wanted` type in `attrs` (flags masked off).
fn find_attribute(attrs: &[u8], wanted: u16) -> Result<Option<&[u8]>, SourceError> {
    let mut offset = 0;
    while offset + NLA_HDRLEN <= attrs.len() {
        let len = usize::from(u16::from_ne_bytes(bytes_at(attrs, offset)));
        let attr_type = u16::from_ne_bytes(bytes_at(attrs, offset + 2));
        if len < NLA_HDRLEN || offset + len > attrs.len() {
            return Err(malformed("attribute length is out of range"));
        }
        if attr_type & NLA_TYPE_MASK == wanted {
            return Ok(Some(&attrs[offset + NLA_HDRLEN..offset + len]));
        }
        offset += align4(len);
    }
    Ok(None)
}

/// The family id from a `CTRL_CMD_GETFAMILY` reply payload.
pub fn parse_family_id(attrs: &[u8]) -> Result<u16, SourceError> {
    let id = find_attribute(attrs, CTRL_ATTR_FAMILY_ID)?
        .and_then(|payload| payload.get(0..2))
        .ok_or_else(|| malformed("no family id"))?;
    Ok(u16::from_ne_bytes(bytes_at(id, 0)))
}

/// The I/O counters from a `TASKSTATS_CMD_GET` reply payload: the
/// `struct taskstats` nested in the per-process or per-thread-group
/// aggregate attribute.
pub fn parse_stats(attrs: &[u8]) -> Result<IoCounters, SourceError> {
    let aggregate = match find_attribute(attrs, TASKSTATS_TYPE_AGGR_TGID)? {
        Some(nested) => nested,
        None => find_attribute(attrs, TASKSTATS_TYPE_AGGR_PID)?
            .ok_or_else(|| malformed("no aggregate attribute"))?,
    };
    let stats = find_attribute(aggregate, TASKSTATS_TYPE_STATS)?
        .ok_or_else(|| malformed("no stats attribute"))?;
    if stats.len() < STATS_MIN_LEN {
        return Err(malformed("stats structure is too short for I/O counters"));
    }
    let version = u16::from_ne_bytes(bytes_at(stats, STATS_VERSION));
    if version < STATS_IO_VERSION {
        return Err(malformed("stats structure predates I/O accounting"));
    }
    let counter = |at: usize| u64::from_ne_bytes(bytes_at(stats, at));
    Ok(IoCounters {
        read_bytes: counter(STATS_READ_BYTES),
        write_bytes: counter(STATS_WRITE_BYTES),
    })
}

/// Raw `NETLINK_GENERIC` socket speaking to the taskstats family.
pub struct TaskstatsClient {
    socket: OwnedFd,
    family: u16,
    seq: u32,
}

impl TaskstatsClient {
    pub fn open() -> Result<Self, SourceError> {
        // SAFETY: plain socket creation; the descriptor is owned right below.
        let raw = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                libc::NETLINK_GENERIC,
            )
        };
        if raw < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: `raw` is a fresh valid descriptor nobody else owns.
        let socket = unsafe { OwnedFd::from_raw_fd(raw) };

        // SAFETY: an all-zero `sockaddr_nl` is valid; the kernel picks the port.
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        // SAFETY: `addr` outlives the call and the length matches its type.
        let bound = unsafe {
            libc::bind(
                socket.as_raw_fd(),
                std::ptr::from_ref(&addr).cast(),
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if bound < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let timeout = libc::timeval {
            tv_sec: 1,
            tv_usec: 0,
        };
        // SAFETY: `timeout` outlives the call and the length matches its type.
        let set = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                std::ptr::from_ref(&timeout).cast(),
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            )
        };
        if set < 0 {
            return Err(std::io::Error::last_os_error().into());
        }

        let mut client = Self {
            socket,
            family: 0,
            seq: 0,
        };
        let seq = client.next_seq();
        let reply = client.round_trip(&encode_family_request(seq), seq)?;
        client.family = parse_family_id(&reply)?;
        Ok(client)
    }

    fn next_seq(&mut self) -> u32 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    /// Sends `request` and returns the attribute payload of the reply to `seq`.
    fn round_trip(&self, request: &[u8], seq: u32) -> Result<Vec<u8>, SourceError> {
        // SAFETY: `request` is a valid readable buffer of the given length.
        let sent = unsafe {
            libc::send(
                self.socket.as_raw_fd(),
                request.as_ptr().cast(),
                request.len(),
                0,
            )
        };
        if sent < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut buffer = vec![0u8; RECV_BUFFER];
        for _ in 0..MAX_STALE_REPLIES {
            // SAFETY: `buffer` is a valid writable buffer of the given length.
            let received = unsafe {
                libc::recv(
                    self.socket.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    0,
                )
            };
            if received < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            match find_reply(&buffer[..received as usize], seq)? {
                Some(Reply::Data(attrs)) => return Ok(attrs.to_vec()),
                Some(Reply::Error(0)) | None => continue,
                Some(Reply::Error(errno)) if -errno == libc::ESRCH => {
                    return Err(SourceError::Unavailable("process has exited".into()))
                }
                Some(Reply::Error(errno)) => {
                    return Err(std::io::Error::from_raw_os_error(-errno).into())
                }
            }
        }
        Err(malformed("no reply to the request"))
    }

    /// Cumulative I/O of process `pid`; `Ok(None)` when it has exited.
    pub fn io(&mut self, pid: u32) -> Result<Option<IoCounters>, SourceError> {
        let seq = self.next_seq();
        match self.round_trip(&encode_stats_request(self.family, seq, pid), seq) {
            Ok(attrs) => parse_stats(&attrs).map(Some),
            // ESRCH is the only reply that maps to `Unavailable` here.
            Err(SourceError::Unavailable(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply nesting a `struct taskstats` of `len` bytes under `aggregate`.
    fn stats_reply(aggregate: u16, version: u16, len: usize, read: u64, write: u64) -> Vec<u8> {
        let mut stats = vec![0u8; len];
        stats[0..2].copy_from_slice(&version.to_ne_bytes());
        if len >= STATS_MIN_LEN {
            stats[STATS_READ_BYTES..STATS_READ_BYTES + 8].copy_from_slice(&read.to_ne_bytes());
            stats[STATS_WRITE_BYTES..STATS_WRITE_BYTES + 8].copy_from_slice(&write.to_ne_bytes());
        }
        let mut nested = attribute(2, &4242u32.to_ne_bytes());
        nested.extend(attribute(TASKSTATS_TYPE_STATS, &stats));
        attribute(aggregate | 0x8000, &nested)
    }

    fn datagram(msg_type: u16, seq: u32, attrs: &[u8]) -> Vec<u8> {
        let len = NLMSG_HDRLEN + GENL_HDRLEN + attrs.len();
        let mut out = Vec::new();
        out.extend_from_slice(&(len as u32).to_ne_bytes());
        out.extend_from_slice(&msg_type.to_ne_bytes());
        out.extend_from_slice(&0u16.to_ne_bytes());
        out.extend_from_slice(&seq.to_ne_bytes());
        out.extend_from_slice(&0u32.to_ne_bytes());
        out.extend_from_slice(&[TASKSTATS_CMD_GET + 1, 1, 0, 0]);
        out.extend_from_slice(attrs);
        out
    }

    #[test]
    fn family_request_bytes() {
        let mut expected = Vec::new();
        expected.extend_from_slice(&36u32.to_ne_bytes());
        expected.extend_from_slice(&0x10u16.to_ne_bytes());
        expected.extend_from_slice(&1u16.to_ne_bytes());
        expected.extend_from_slice(&7u32.to_ne_bytes());
        expected.extend_from_slice(&0u32.to_ne_bytes());
        expected.extend_from_slice(&[3, 1, 0, 0]);
        expected.extend_from_slice(&14u16.to_ne_bytes());
        expected.extend_from_slice(&2u16.to_ne_bytes());
        expected.extend_from_slice(b"TASKSTATS\0\0\0");
        assert_eq!(encode_family_request(7), expected);
    }

    #[test]
    fn stats_request_bytes() {
        let mut expected = Vec::new();
        expected.extend_from_slice(&28u32.to_ne_bytes());
        expected.extend_from_slice(&0x1au16.to_ne_bytes());
        expected.extend_from_slice(&1u16.to_ne_bytes());
        expected.extend_from_slice(&9u32.to_ne_bytes());
        expected.extend_from_slice(&0u32.to_ne_bytes());
        expected.extend_from_slice(&[1, 1, 0, 0]);
        expected.extend_from_slice(&8u16.to_ne_bytes());
        expected.extend_from_slice(&2u16.to_ne_bytes());
        expected.extend_from_slice(&1234u32.to_ne_bytes());
        assert_eq!(encode_stats_request(0x1a, 9, 1234), expected);
    }

    #[test]
    fn family_reply_yields_the_id() {
        let mut attrs = attribute(CTRL_ATTR_FAMILY_NAME, b"TASKSTATS\0");
        attrs.extend(attribute(CTRL_ATTR_FAMILY_ID, &0x1au16.to_ne_bytes()));
        let reply = datagram(GENL_ID_CTRL, 7, &attrs);
        let Some(Reply::Data(payload)) = find_reply(&reply, 7).unwrap() else {
            panic!("expected data");
        };
        assert_eq!(parse_family_id(payload).unwrap(), 0x1a);
        assert!(find_reply(&reply, 8).unwrap().is_none());
    }

    #[test]
    fn stats_reply_yields_the_io_fields() {
        for aggregate in [TASKSTATS_TYPE_AGGR_TGID, TASKSTATS_TYPE_AGGR_PID] {
            let attrs = stats_reply(aggregate, 17, 328, 4096, 8192);
            assert_eq!(
                parse_stats(&attrs).unwrap(),
                IoCounters {
                    read_bytes: 4096,
                    write_bytes: 8192
                }
            );
        }
    }

    #[test]
    fn short_or_old_replies_are_errors() {
        assert!(parse_stats(&stats_reply(5, 17, 100, 1, 2)).is_err());
        assert!(parse_stats(&stats_reply(5, 3, 328, 1, 2)).is_err());
        assert!(parse_stats(&[]).is_err());
        assert!(parse_stats(&[8, 0, 5]).is_err());
        let truncated = &stats_reply(5, 17, 328, 1, 2)[..60];
        assert!(parse_stats(truncated).is_err());
        assert!(find_reply(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16], 1).is_err());
    }

    #[test]
    fn error_replies_carry_the_errno() {
        let mut body = (-3i32).to_ne_bytes().to_vec();
        body.extend_from_slice(&[0; 16]);
        let mut reply = Vec::new();
        reply.extend_from_slice(&((NLMSG_HDRLEN + body.len()) as u32).to_ne_bytes());
        reply.extend_from_slice(&NLMSG_ERROR.to_ne_bytes());
        reply.extend_from_slice(&0u16.to_ne_bytes());
        reply.extend_from_slice(&5u32.to_ne_bytes());
        reply.extend_from_slice(&0u32.to_ne_bytes());
        reply.extend_from_slice(&body);
        assert!(matches!(
            find_reply(&reply, 5).unwrap(),
            Some(Reply::Error(-3))
        ));
    }

    /// Needs `CAP_NET_ADMIN`, `CONFIG_TASKSTATS` and the initial namespaces;
    /// skipped quietly where the kernel refuses.
    #[test]
    fn live_query_of_this_process_when_permitted() {
        let Ok(mut client) = TaskstatsClient::open() else {
            eprintln!("taskstats unavailable here; skipping");
            return;
        };
        match client.io(std::process::id()) {
            Ok(Some(_)) => {}
            other => eprintln!("taskstats query refused: {other:?}"),
        }
    }
}
