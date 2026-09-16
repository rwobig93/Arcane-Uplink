//! Degraded Windows prober over the ICMP helper API (`iphlpapi.dll`), which
//! works without elevation. Each echo sets `IP_OPTION_INFORMATION.Ttl`; a
//! transit hop answers with `IP_TTL_EXPIRED_TRANSIT` and its address, the
//! destination with `IP_SUCCESS`. ICMP only - TCP/UDP need the agent.
//!
//! Windows Firewall drops inbound ICMP time-exceeded by default, which shows
//! up as every hop silent while the destination answers; the analyzer labels
//! that pattern instead of reporting an outage.

use std::io;
use std::mem::zeroed;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::ptr;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use uplink_proto::reachability::{ProbeMode, ProbeModes, ProbeProtocol};
use windows_sys::Win32::Foundation::{GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    Icmp6CreateFile, Icmp6SendEcho2, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho2,
    ICMPV6_ECHO_REPLY_LH, ICMP_ECHO_REPLY, IP_DEST_HOST_UNREACHABLE, IP_DEST_NET_UNREACHABLE,
    IP_DEST_PORT_UNREACHABLE, IP_DEST_PROHIBITED, IP_DEST_UNREACHABLE, IP_OPTION_INFORMATION,
    IP_SUCCESS, IP_TIME_EXCEEDED, IP_TTL_EXPIRED_REASSEM, IP_TTL_EXPIRED_TRANSIT,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET6, SOCKADDR_IN6};

use crate::reachability::common::scheduler::{EchoOutcome, TtlSweep};
use crate::reachability::common::{
    HopSeries, PingOptions, PingSeries, ProbeError, Prober, ResolvedTarget, TraceOptions,
};

const PING_TTL: u8 = 128;
const PAYLOAD: [u8; 32] = [0x55; 32];
/// Reply buffer in 8-byte words (alignment for the reply structs).
const REPLY_WORDS: usize = 256;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

#[derive(Debug, Clone, Copy, Default)]
pub struct IcmpEchoProber;

impl IcmpEchoProber {
    pub fn new() -> Self {
        Self
    }
}

struct IcmpHandle(HANDLE);

impl IcmpHandle {
    fn open(v6: bool) -> Result<Self, ProbeError> {
        // SAFETY: plain constructors without arguments.
        let handle = unsafe {
            if v6 {
                Icmp6CreateFile()
            } else {
                IcmpCreateFile()
            }
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(ProbeError::Io(io::Error::last_os_error().to_string()));
        }
        Ok(Self(handle))
    }
}

impl Drop for IcmpHandle {
    fn drop(&mut self) {
        // SAFETY: the handle came from Icmp(6)CreateFile and is closed once.
        unsafe {
            IcmpCloseHandle(self.0);
        }
    }
}

/// Sends one echo with `ttl` and waits up to `timeout` (blocking).
fn send_echo(destination: IpAddr, ttl: u8, timeout: Duration) -> Result<EchoOutcome, ProbeError> {
    let timeout_ms = u32::try_from(timeout.as_millis())
        .unwrap_or(u32::MAX)
        .max(1);
    let options = IP_OPTION_INFORMATION {
        Ttl: ttl,
        Tos: 0,
        Flags: 0,
        OptionsSize: 0,
        OptionsData: ptr::null_mut(),
    };
    let mut buffer = vec![0u64; REPLY_WORDS];
    let buffer_len = (REPLY_WORDS * 8) as u32;
    let started = Instant::now();
    match destination {
        IpAddr::V4(v4) => {
            let handle = IcmpHandle::open(false)?;
            // SAFETY: all pointers reference live locals sized as declared;
            // no event/APC, so the call is synchronous.
            let count = unsafe {
                IcmpSendEcho2(
                    handle.0,
                    ptr::null_mut(),
                    None,
                    ptr::null(),
                    u32::from_ne_bytes(v4.octets()),
                    PAYLOAD.as_ptr().cast(),
                    PAYLOAD.len() as u16,
                    &options,
                    buffer.as_mut_ptr().cast(),
                    buffer_len,
                    timeout_ms,
                )
            };
            let elapsed = started.elapsed();
            // SAFETY: trivially safe FFI call.
            let error = if count == 0 {
                unsafe { GetLastError() }
            } else {
                0
            };
            // SAFETY: the buffer is larger than the reply struct and 8-byte aligned.
            let reply = unsafe { ptr::read_unaligned(buffer.as_ptr().cast::<ICMP_ECHO_REPLY>()) };
            let from = IpAddr::V4(Ipv4Addr::from(reply.Address.to_ne_bytes()));
            classify(count, error, reply.Status, from, destination, elapsed)
        }
        IpAddr::V6(v6) => {
            let handle = IcmpHandle::open(true)?;
            // SAFETY: SOCKADDR_IN6 is plain data; all-zero is the unspecified address.
            let mut source: SOCKADDR_IN6 = unsafe { zeroed() };
            source.sin6_family = AF_INET6;
            // SAFETY: as above.
            let mut target: SOCKADDR_IN6 = unsafe { zeroed() };
            target.sin6_family = AF_INET6;
            target.sin6_addr.u.Byte = v6.octets();
            // SAFETY: as for IcmpSendEcho2.
            let count = unsafe {
                Icmp6SendEcho2(
                    handle.0,
                    ptr::null_mut(),
                    None,
                    ptr::null(),
                    &source,
                    &target,
                    PAYLOAD.as_ptr().cast(),
                    PAYLOAD.len() as u16,
                    &options,
                    buffer.as_mut_ptr().cast(),
                    buffer_len,
                    timeout_ms,
                )
            };
            let elapsed = started.elapsed();
            // SAFETY: trivially safe FFI call.
            let error = if count == 0 {
                unsafe { GetLastError() }
            } else {
                0
            };
            // SAFETY: the buffer is larger than the reply struct and 8-byte aligned.
            let reply =
                unsafe { ptr::read_unaligned(buffer.as_ptr().cast::<ICMPV6_ECHO_REPLY_LH>()) };
            // Copy out of the packed struct before iterating.
            let words = reply.Address.sin6_addr;
            let mut octets = [0u8; 16];
            for (index, word) in words.iter().enumerate() {
                octets[index * 2..index * 2 + 2].copy_from_slice(&word.to_ne_bytes());
            }
            let from = IpAddr::V6(Ipv6Addr::from(octets));
            classify(count, error, reply.Status, from, destination, elapsed)
        }
    }
}

/// `IcmpSendEcho2` reports non-success either as a reply carrying a status
/// or as a zero count with the status as the last error.
fn classify(
    count: u32,
    error: u32,
    status: u32,
    from: IpAddr,
    destination: IpAddr,
    elapsed: Duration,
) -> Result<EchoOutcome, ProbeError> {
    let rtt_ms = elapsed.as_secs_f64() * 1_000.0;
    let status = if count > 0 { status } else { error };
    match status {
        ERROR_ACCESS_DENIED => Err(ProbeError::PermissionDenied(
            io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32).to_string(),
        )),
        ERROR_INVALID_PARAMETER | ERROR_INSUFFICIENT_BUFFER => Err(ProbeError::Io(
            io::Error::from_raw_os_error(status as i32).to_string(),
        )),
        _ if from.is_unspecified() => Ok(EchoOutcome::Lost),
        IP_SUCCESS if count > 0 => Ok(EchoOutcome::Reply { from, rtt_ms }),
        IP_TTL_EXPIRED_TRANSIT | IP_TTL_EXPIRED_REASSEM | IP_TIME_EXCEEDED => {
            Ok(EchoOutcome::TimeExceeded { from, rtt_ms })
        }
        IP_DEST_NET_UNREACHABLE
        | IP_DEST_HOST_UNREACHABLE
        | IP_DEST_PROHIBITED
        | IP_DEST_PORT_UNREACHABLE
        | IP_DEST_UNREACHABLE => Ok(if from == destination {
            EchoOutcome::Reply { from, rtt_ms }
        } else {
            EchoOutcome::Unreachable { from, rtt_ms }
        }),
        _ => Ok(EchoOutcome::Lost),
    }
}

fn probe_ttl(
    destination: IpAddr,
    ttl: u8,
    probes: u32,
    timeout: Duration,
) -> Result<HopSeries, ProbeError> {
    let outcomes = (0..probes)
        .map(|_| send_echo(destination, ttl, timeout))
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

#[async_trait]
impl Prober for IcmpEchoProber {
    fn mode(&self) -> ProbeMode {
        ProbeMode::Degraded
    }

    fn probe_modes(&self) -> ProbeModes {
        ProbeModes::ICMP_ONLY
    }

    fn degraded_reason(&self) -> Option<String> {
        Some("agent unavailable: unelevated IcmpSendEcho2 probing is ICMP-only".into())
    }

    async fn ping(
        &self,
        target: &ResolvedTarget,
        options: &PingOptions,
    ) -> Result<PingSeries, ProbeError> {
        ensure_icmp(target)?;
        let mut rtts_ms = Vec::with_capacity(options.count.max(1) as usize);
        for index in 0..options.count.max(1) {
            if index > 0 {
                tokio::time::sleep(options.interval).await;
            }
            let (destination, timeout) = (target.address, options.timeout);
            let outcome = blocking(move || send_echo(destination, PING_TTL, timeout)).await?;
            rtts_ms.push(match outcome {
                EchoOutcome::Reply { rtt_ms, .. } => Some(rtt_ms),
                _ => None,
            });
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
