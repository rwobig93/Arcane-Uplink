//! Raw port-53 capture: `AF_PACKET`/`SOCK_DGRAM` socket with a
//! classic BPF filter (needs `CAP_NET_RAW`). Fallback when the resolved
//! monitor is absent. Queries are read too, so that only replies to them are
//! believed. Blind to DNS over TCP, DoT and DoH.

use std::collections::hash_map::DefaultHasher;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::mpsc;

use super::matcher::{configured_resolvers, ReplyMatcher};
use super::wire::{parse_dns_response, udp_dns_packet, DNS_FILTER};
use crate::error::SourceError;
use crate::network::common::{DnsObservation, DnsObserver};
use crate::network::linux::FailureStreak;

/// How often the configured resolvers are re-read.
const RESOLVER_REFRESH: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct RawDnsCapture {
    stop: Mutex<Option<Arc<AtomicBool>>>,
}

/// Drops repeat sightings of the same response: loopback, veth + bridge
/// and bonded paths deliver one datagram to several taps.
#[derive(Debug, Default)]
pub struct ResponseDeduper {
    recent: VecDeque<(u64, Instant)>,
}

impl ResponseDeduper {
    const WINDOW: Duration = Duration::from_secs(2);
    const CAPACITY: usize = 256;

    pub fn is_duplicate(&mut self, payload: &[u8], now: Instant) -> bool {
        while self
            .recent
            .front()
            .is_some_and(|(_, at)| now.duration_since(*at) > Self::WINDOW)
        {
            self.recent.pop_front();
        }
        let mut hasher = DefaultHasher::new();
        payload.hash(&mut hasher);
        let digest = hasher.finish();
        if self.recent.iter().any(|(d, _)| *d == digest) {
            return true;
        }
        if self.recent.len() >= Self::CAPACITY {
            self.recent.pop_front();
        }
        self.recent.push_back((digest, now));
        false
    }
}

fn open_socket() -> Result<OwnedFd, SourceError> {
    // SAFETY: plain socket(2); ownership taken immediately.
    let raw = unsafe {
        libc::socket(
            libc::AF_PACKET,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            i32::from((libc::ETH_P_ALL as u16).to_be()),
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: `raw` is a valid new descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut filter: Vec<libc::sock_filter> = DNS_FILTER
        .iter()
        .map(|&(code, jt, jf, k)| libc::sock_filter { code, jt, jf, k })
        .collect();
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    let timeout = libc::timeval {
        tv_sec: 0,
        tv_usec: 500_000,
    };
    // SAFETY: valid fd; option values are correctly sized and outlive the calls.
    unsafe {
        if libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_ATTACH_FILTER,
            (&program as *const libc::sock_fprog).cast(),
            std::mem::size_of::<libc::sock_fprog>() as libc::socklen_t,
        ) != 0
        {
            return Err(io::Error::last_os_error().into());
        }
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&timeout as *const libc::timeval).cast(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
    Ok(fd)
}

#[async_trait]
impl DnsObserver for RawDnsCapture {
    fn name(&self) -> &str {
        "network.dns.raw_capture"
    }

    async fn start(&self, observations: mpsc::Sender<DnsObservation>) -> Result<(), SourceError> {
        let fd = open_socket()?;
        let stop = Arc::new(AtomicBool::new(false));
        if let Ok(mut slot) = self.stop.lock() {
            *slot = Some(stop.clone());
        }
        std::thread::Builder::new()
            .name("network.dns.raw_capture".into())
            .spawn(move || {
                let mut buf = vec![0u8; 65_536];
                let mut dedupe = ResponseDeduper::default();
                let mut read_at = Instant::now();
                let mut matcher = ReplyMatcher::new(configured_resolvers(), read_at);
                let mut failures = FailureStreak::default();
                while !stop.load(Ordering::Relaxed) {
                    // SAFETY: zeroed sockaddr_ll is valid for recvfrom output.
                    let mut addr: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
                    let mut addr_len = std::mem::size_of::<libc::sockaddr_ll>() as libc::socklen_t;
                    // SAFETY: buffer/address pointers and lengths are valid.
                    let n = unsafe {
                        libc::recvfrom(
                            fd.as_raw_fd(),
                            buf.as_mut_ptr().cast(),
                            buf.len(),
                            0,
                            (&mut addr as *mut libc::sockaddr_ll).cast(),
                            &mut addr_len,
                        )
                    };
                    if n < 0 {
                        let error = io::Error::last_os_error();
                        match error.kind() {
                            io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted => continue,
                            // Returning drops `observations`, which tells the
                            // collector that this source stopped.
                            _ => {
                                if failures.fail() {
                                    tracing::warn!(%error, "DNS capture stopped");
                                    return;
                                }
                                std::thread::sleep(Duration::from_millis(100));
                                continue;
                            }
                        }
                    }
                    failures.clear();
                    let Some(packet) = udp_dns_packet(&buf[..n as usize]) else {
                        continue;
                    };
                    let now = Instant::now();
                    if now.duration_since(read_at) >= RESOLVER_REFRESH {
                        read_at = now;
                        matcher.set_resolvers(configured_resolvers());
                    }
                    // Loopback delivers an outgoing and an incoming copy, so
                    // queries are taken from the first and replies from the
                    // second.
                    if addr.sll_pkttype == libc::PACKET_OUTGOING {
                        matcher.query(&packet, now);
                        continue;
                    }
                    if !matcher.accepts(&packet, now) || dedupe.is_duplicate(packet.payload, now) {
                        continue;
                    }
                    let Some(answers) = parse_dns_response(packet.payload) else {
                        continue;
                    };
                    let observation = DnsObservation {
                        pid: None,
                        query: answers.query,
                        answers: answers.answers,
                        ttl_secs: answers.ttl_secs,
                        ts_unix_ms: super::super::now_unix_ms(),
                    };
                    if observations.blocking_send(observation).is_err() {
                        return;
                    }
                }
            })
            .map_err(SourceError::from)?;
        Ok(())
    }

    async fn stop(&self) -> Result<(), SourceError> {
        if let Some(stop) = self.stop.lock().ok().and_then(|mut s| s.take()) {
            stop.store(true, Ordering::Relaxed);
        }
        Ok(())
    }
}
