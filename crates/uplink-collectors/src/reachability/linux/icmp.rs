//! Degraded Linux prober over unprivileged ICMP datagram ("ping") sockets.
//!
//! - Ping series via surge-ping with a `SOCK_DGRAM` hint.
//! - Trace: one datagram socket per probe with `IP_TTL` /
//!   `IPV6_UNICAST_HOPS` set, and `IP_RECVERR` / `IPV6_RECVERR` enabled -
//!   ping sockets never deliver ICMP time-exceeded through a normal receive,
//!   only on the socket error queue (`MSG_ERRQUEUE`), where the offending
//!   router's address follows the `sock_extended_err`.
//!
//! Requires `net.ipv4.ping_group_range` to include the process group (the
//! systemd default is `0 2147483647`). ICMP only - TCP/UDP need the agent.

use std::io;
use std::mem::{size_of, size_of_val, zeroed};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, RawFd};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use surge_ping::{Client, Config, PingIdentifier, PingSequence, SurgeError, ICMP};
use uplink_proto::reachability::{ProbeMode, ProbeModes, ProbeProtocol};

use crate::reachability::common::scheduler::{EchoOutcome, TtlSweep};
use crate::reachability::common::{
    HopSeries, PingOptions, PingSeries, ProbeError, Prober, ResolvedTarget, TraceOptions,
};

const PAYLOAD: [u8; 32] = [0x55; 32];
const ICMPV4_ECHO_REQUEST: u8 = 8;
const ICMPV4_ECHO_REPLY: u8 = 0;
const ICMPV4_DEST_UNREACHABLE: u8 = 3;
const ICMPV4_TIME_EXCEEDED: u8 = 11;
const ICMPV6_DEST_UNREACHABLE: u8 = 1;
const ICMPV6_TIME_EXCEEDED: u8 = 3;
const ICMPV6_ECHO_REQUEST: u8 = 128;
const ICMPV6_ECHO_REPLY: u8 = 129;

#[derive(Debug, Clone, Copy, Default)]
pub struct DatagramIcmpProber;

impl DatagramIcmpProber {
    pub fn new() -> Self {
        Self
    }
}

fn socket_error(err: io::Error) -> ProbeError {
    if err.kind() == io::ErrorKind::PermissionDenied {
        ProbeError::PermissionDenied(format!(
            "{err} (unprivileged ICMP sockets need net.ipv4.ping_group_range to include this group)"
        ))
    } else {
        ProbeError::Io(err.to_string())
    }
}

fn set_int_option(fd: RawFd, level: libc::c_int, name: libc::c_int) -> Result<(), ProbeError> {
    let value: libc::c_int = 1;
    // SAFETY: `value` outlives the call and the length matches its type.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            level,
            name,
            (&value as *const libc::c_int).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(socket_error(io::Error::last_os_error()))
    }
}

fn echo_request(v4: bool, sequence: u16) -> Vec<u8> {
    let mut packet = vec![0u8; 8 + PAYLOAD.len()];
    packet[0] = if v4 {
        ICMPV4_ECHO_REQUEST
    } else {
        ICMPV6_ECHO_REQUEST
    };
    // Identifier and checksum are filled in by the kernel for ping sockets.
    packet[6..8].copy_from_slice(&sequence.to_be_bytes());
    packet[8..].copy_from_slice(&PAYLOAD);
    packet
}

/// Reads the offender address that follows a `sock_extended_err`.
///
/// # Safety
/// `ptr` must point at a sockaddr inside a received control message.
unsafe fn offender_address(ptr: *const u8) -> Option<IpAddr> {
    let family = ptr.cast::<libc::sa_family_t>().read_unaligned();
    match libc::c_int::from(family) {
        libc::AF_INET => {
            let addr = ptr.cast::<libc::sockaddr_in>().read_unaligned();
            Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                addr.sin_addr.s_addr,
            ))))
        }
        libc::AF_INET6 => {
            let addr = ptr.cast::<libc::sockaddr_in6>().read_unaligned();
            Some(IpAddr::V6(Ipv6Addr::from(addr.sin6_addr.s6_addr)))
        }
        _ => None,
    }
}

/// Drains one ICMP error from the socket error queue.
fn read_error_queue(fd: RawFd, v4: bool, rtt_ms: f64) -> Result<Option<EchoOutcome>, ProbeError> {
    let mut data = [0u8; 1_500];
    let mut control = [0u64; 64];
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // SAFETY: sockaddr_storage and msghdr are plain data; zero is valid.
    let mut name: libc::sockaddr_storage = unsafe { zeroed() };
    // SAFETY: as above.
    let mut message: libc::msghdr = unsafe { zeroed() };
    message.msg_name = (&mut name as *mut libc::sockaddr_storage).cast();
    message.msg_namelen = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(&control) as _;
    // SAFETY: every buffer referenced by `message` is alive and sized as declared.
    let received =
        unsafe { libc::recvmsg(fd, &mut message, libc::MSG_ERRQUEUE | libc::MSG_DONTWAIT) };
    if received < 0 {
        let err = io::Error::last_os_error();
        return match err.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(None),
            _ => Err(socket_error(err)),
        };
    }
    let (level, kind, origin, time_exceeded, unreachable) = if v4 {
        (
            libc::IPPROTO_IP,
            libc::IP_RECVERR,
            libc::SO_EE_ORIGIN_ICMP,
            ICMPV4_TIME_EXCEEDED,
            ICMPV4_DEST_UNREACHABLE,
        )
    } else {
        (
            libc::IPPROTO_IPV6,
            libc::IPV6_RECVERR,
            libc::SO_EE_ORIGIN_ICMP6,
            ICMPV6_TIME_EXCEEDED,
            ICMPV6_DEST_UNREACHABLE,
        )
    };
    // SAFETY: `message` was filled by recvmsg; the CMSG helpers stay within
    // `msg_controllen`.
    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&message) };
    while !cmsg.is_null() {
        // SAFETY: non-null header inside the control buffer.
        let header = unsafe { &*cmsg };
        if header.cmsg_level == level && header.cmsg_type == kind {
            // SAFETY: IP(V6)_RECVERR payload is a sock_extended_err followed
            // by the offender sockaddr.
            let (extended, from) = unsafe {
                let payload = libc::CMSG_DATA(cmsg);
                let extended = payload.cast::<libc::sock_extended_err>().read_unaligned();
                let offender = payload.add(size_of::<libc::sock_extended_err>());
                (extended, offender_address(offender))
            };
            if let (true, Some(from)) = (extended.ee_origin == origin, from) {
                if extended.ee_type == time_exceeded {
                    return Ok(Some(EchoOutcome::TimeExceeded { from, rtt_ms }));
                }
                if extended.ee_type == unreachable {
                    return Ok(Some(EchoOutcome::Unreachable { from, rtt_ms }));
                }
            }
        }
        // SAFETY: as for CMSG_FIRSTHDR.
        cmsg = unsafe { libc::CMSG_NXTHDR(&message, cmsg) };
    }
    Ok(None)
}

/// Sends one TTL-limited echo and waits for a reply or an ICMP error
/// (blocking).
fn probe_once(
    destination: IpAddr,
    ttl: u8,
    sequence: u16,
    timeout: Duration,
) -> Result<EchoOutcome, ProbeError> {
    let v4 = destination.is_ipv4();
    let (domain, protocol) = if v4 {
        (Domain::IPV4, Protocol::ICMPV4)
    } else {
        (Domain::IPV6, Protocol::ICMPV6)
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(protocol)).map_err(socket_error)?;
    let fd = socket.as_raw_fd();
    if v4 {
        socket.set_ttl_v4(u32::from(ttl)).map_err(socket_error)?;
        set_int_option(fd, libc::IPPROTO_IP, libc::IP_RECVERR)?;
    } else {
        socket
            .set_unicast_hops_v6(u32::from(ttl))
            .map_err(socket_error)?;
        set_int_option(fd, libc::IPPROTO_IPV6, libc::IPV6_RECVERR)?;
    }
    let started = Instant::now();
    socket
        .send_to(
            &echo_request(v4, sequence),
            &SockAddr::from(SocketAddr::new(destination, 0)),
        )
        .map_err(socket_error)?;
    let reply_type = if v4 {
        ICMPV4_ECHO_REPLY
    } else {
        ICMPV6_ECHO_REPLY
    };
    loop {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(EchoOutcome::Lost);
        }
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN | libc::POLLERR,
            revents: 0,
        };
        let wait_ms = i32::try_from(remaining.as_millis())
            .unwrap_or(i32::MAX)
            .max(1);
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut pollfd, 1, wait_ms) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(socket_error(err));
        }
        if ready == 0 {
            return Ok(EchoOutcome::Lost);
        }
        let rtt_ms = started.elapsed().as_secs_f64() * 1_000.0;
        if pollfd.revents & libc::POLLERR != 0 {
            if let Some(outcome) = read_error_queue(fd, v4, rtt_ms)? {
                return Ok(outcome);
            }
            // A pending SO_ERROR without a queued ICMP error; clear it so
            // poll does not spin.
            let _ = socket.take_error();
        }
        if pollfd.revents & libc::POLLIN != 0 {
            let mut buffer = [0u8; 1_500];
            // SAFETY: the buffer outlives the call and its length is passed.
            let len = unsafe {
                libc::recv(
                    fd,
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if len >= 8 {
                let data = &buffer[..len as usize];
                if data[0] == reply_type && u16::from_be_bytes([data[6], data[7]]) == sequence {
                    return Ok(EchoOutcome::Reply {
                        from: destination,
                        rtt_ms,
                    });
                }
            }
        }
    }
}

fn probe_ttl(
    destination: IpAddr,
    ttl: u8,
    probes: u32,
    timeout: Duration,
) -> Result<HopSeries, ProbeError> {
    let outcomes = (0..probes)
        .map(|index| {
            let sequence = (u16::from(ttl) << 8) | (index & 0xff) as u16;
            probe_once(destination, ttl, sequence, timeout)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TtlSweep::hop_series(ttl, destination, &outcomes))
}

fn ensure_icmp(target: &ResolvedTarget) -> Result<(), ProbeError> {
    match target.target.protocol {
        ProbeProtocol::Icmp => Ok(()),
        other => Err(ProbeError::Unsupported(other)),
    }
}

async fn blocking<T, F>(work: F) -> Result<T, ProbeError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ProbeError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| ProbeError::Io(err.to_string()))?
}

fn ping_identifier() -> PingIdentifier {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    PingIdentifier((nanos as u16) ^ (std::process::id() as u16))
}

#[async_trait]
impl Prober for DatagramIcmpProber {
    fn mode(&self) -> ProbeMode {
        ProbeMode::Degraded
    }

    fn probe_modes(&self) -> ProbeModes {
        ProbeModes::ICMP_ONLY
    }

    fn degraded_reason(&self) -> Option<String> {
        Some("agent unavailable: unprivileged ICMP datagram sockets are ICMP-only".into())
    }

    async fn ping(
        &self,
        target: &ResolvedTarget,
        options: &PingOptions,
    ) -> Result<PingSeries, ProbeError> {
        ensure_icmp(target)?;
        let kind = if target.address.is_ipv4() {
            ICMP::V4
        } else {
            ICMP::V6
        };
        let config = Config::builder()
            .kind(kind)
            .sock_type_hint(Type::DGRAM)
            .build();
        let client = Client::new(&config).map_err(socket_error)?;
        let mut pinger = client.pinger(target.address, ping_identifier()).await;
        pinger.timeout(options.timeout);
        let count = options.count.max(1);
        let mut rtts_ms = Vec::with_capacity(count as usize);
        for index in 0..count {
            if index > 0 {
                tokio::time::sleep(options.interval).await;
            }
            match pinger
                .ping(PingSequence((index & 0xffff) as u16), &PAYLOAD)
                .await
            {
                Ok((_, rtt)) => rtts_ms.push(Some(rtt.as_secs_f64() * 1_000.0)),
                Err(SurgeError::IOError(err)) => return Err(socket_error(err)),
                Err(_) => rtts_ms.push(None),
            }
        }
        Ok(PingSeries { rtts_ms })
    }

    async fn trace(
        &self,
        target: &ResolvedTarget,
        options: &TraceOptions,
    ) -> Result<Vec<HopSeries>, ProbeError> {
        ensure_icmp(target)?;
        let destination = target.address;
        let probes = options.probes_per_hop.max(1);
        let timeout = options.timeout;
        TtlSweep::new(options.max_hops)
            .run(move |ttl| blocking(move || probe_ttl(destination, ttl, probes, timeout)))
            .await
    }
}
