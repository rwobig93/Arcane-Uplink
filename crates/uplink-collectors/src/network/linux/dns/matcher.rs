//! Decides which captured port-53 replies to believe: only those answering a
//! query seen leaving this machine for a configured resolver.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use super::wire::{parse_question, DnsPacket, DnsQuestion, DNS_PORT};

/// Files naming the resolvers in use: the applications' view and the
/// upstreams of the local stubs.
const RESOLVER_FILES: [&str; 5] = [
    "/etc/resolv.conf",
    "/run/systemd/resolve/resolv.conf",
    "/run/NetworkManager/resolv.conf",
    "/run/NetworkManager/no-stub-resolv.conf",
    "/run/dnsmasq/resolv.conf",
];

/// The `nameserver` addresses of a `resolv.conf`.
pub fn parse_resolv_conf(contents: &str) -> impl Iterator<Item = IpAddr> + '_ {
    contents.lines().filter_map(|line| {
        let mut words = line.split_ascii_whitespace();
        if words.next()? != "nameserver" {
            return None;
        }
        let address = words.next()?.split('%').next()?;
        address.parse::<IpAddr>().ok().map(|ip| ip.to_canonical())
    })
}

pub fn configured_resolvers() -> HashSet<IpAddr> {
    RESOLVER_FILES
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .flat_map(|contents| parse_resolv_conf(&contents).collect::<Vec<_>>())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Outstanding {
    client: SocketAddr,
    resolver: IpAddr,
    question: DnsQuestion,
}

#[derive(Debug)]
pub struct ReplyMatcher {
    resolvers: HashSet<IpAddr>,
    started: Instant,
    pending: HashMap<Outstanding, Instant>,
    /// Send order of the pending queries, for expiry and the size bound.
    order: VecDeque<(Instant, Outstanding)>,
}

impl ReplyMatcher {
    pub const CAPACITY: usize = 4_096;
    /// Longest a resolver is waited for.
    const TIMEOUT: Duration = Duration::from_secs(30);
    /// Replies to queries sent before the capture started arrive within this.
    pub const STARTUP_GRACE: Duration = Duration::from_secs(5);

    /// Any loopback address counts as configured in addition to `resolvers`.
    pub fn new(resolvers: HashSet<IpAddr>, started: Instant) -> Self {
        Self {
            resolvers,
            started,
            pending: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn set_resolvers(&mut self, resolvers: HashSet<IpAddr>) {
        self.resolvers = resolvers;
    }

    pub fn outstanding(&self) -> usize {
        self.pending.len()
    }

    fn is_resolver(&self, ip: IpAddr) -> bool {
        ip.is_loopback() || self.resolvers.contains(&ip)
    }

    /// Records a query this machine sent.
    pub fn query(&mut self, packet: &DnsPacket<'_>, now: Instant) {
        if packet.destination.port() != DNS_PORT {
            return;
        }
        let Some(question) = parse_question(packet.payload).filter(|q| !q.response) else {
            return;
        };
        while self.order.front().is_some_and(|(at, _)| {
            self.order.len() >= Self::CAPACITY || now.saturating_duration_since(*at) > Self::TIMEOUT
        }) {
            if let Some((at, key)) = self.order.pop_front() {
                // A retry of the same query has a newer entry of its own.
                if self.pending.get(&key) == Some(&at) {
                    self.pending.remove(&key);
                }
            }
        }
        let key = Outstanding {
            client: packet.source,
            resolver: packet.destination.ip(),
            question,
        };
        self.pending.insert(key.clone(), now);
        self.order.push_back((now, key));
    }

    /// Whether `packet` is a reply to believe.
    pub fn accepts(&mut self, packet: &DnsPacket<'_>, now: Instant) -> bool {
        if packet.source.port() != DNS_PORT {
            return false;
        }
        let Some(question) = parse_question(packet.payload).filter(|q| q.response) else {
            return false;
        };
        let key = Outstanding {
            client: packet.destination,
            resolver: packet.source.ip(),
            question: DnsQuestion {
                response: false,
                ..question
            },
        };
        let asked = self
            .pending
            .remove(&key)
            .is_some_and(|at| now.saturating_duration_since(at) <= Self::TIMEOUT);
        self.is_resolver(packet.source.ip())
            && (asked || now.saturating_duration_since(self.started) < Self::STARTUP_GRACE)
    }
}
