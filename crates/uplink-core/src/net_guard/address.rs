//! Address classification: the one place that decides what an IP address
//! *is*, for both alert-channel destinations and service-check destinations.
//!
//! Classification is pure and synchronous so every range is table-testable,
//! and it is deliberately exhaustive: an address that matches no
//! special-purpose range is [`AddressClass::Global`], and only `Global` is
//! reachable without an explicit opt-in.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Where an address sits in the IPv4/IPv6 special-purpose registries.
///
/// One variant per refused range, so a test can assert the exact reason a
/// destination was refused rather than just "something said no".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressClass {
    /// `0.0.0.0/8`, `::`
    Unspecified,
    /// `127.0.0.0/8`, `::1`
    Loopback,
    /// `10/8`, `172.16/12`, `192.168/16`
    Private,
    /// `169.254/16`, `fe80::/10` - includes the cloud metadata address.
    LinkLocal,
    /// `100.64/10` carrier-grade NAT.
    Cgnat,
    /// `fc00::/7` IPv6 unique local, and its deprecated predecessor
    /// `fec0::/10` (site-local).
    UniqueLocal,
    /// `198.18/15` benchmarking.
    Benchmarking,
    /// `192.0.2/24`, `198.51.100/24`, `203.0.113/24`, `2001:db8::/32`
    Documentation,
    /// `224/4`, `ff00::/8`
    Multicast,
    /// `255.255.255.255`
    Broadcast,
    /// `192.0.0/24`, `240/4`, IPv6 outside `2000::/3` that has no class of its
    /// own, and the NAT64, 6to4 and Teredo wrappers.
    Reserved,
    /// Ordinary routable internet address.
    Global,
}

impl AddressClass {
    pub fn is_global(self) -> bool {
        matches!(self, Self::Global)
    }

    /// Ranges a LAN opt-in may unlock: the ones a user could plausibly mean
    /// to monitor on their own network.
    pub fn is_private_network(self) -> bool {
        matches!(
            self,
            Self::Loopback | Self::Private | Self::LinkLocal | Self::Cgnat | Self::UniqueLocal
        )
    }

    /// Never a legitimate destination, even under the LAN opt-in: nothing
    /// listens on these, so a request aimed at one is either a mistake or an
    /// attempt to reach something the guard cannot reason about.
    pub fn is_never_allowed(self) -> bool {
        !self.is_global() && !self.is_private_network()
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Unspecified => "unspecified",
            Self::Loopback => "loopback",
            Self::Private => "private",
            Self::LinkLocal => "link-local",
            Self::Cgnat => "carrier-grade NAT",
            Self::UniqueLocal => "unique-local",
            Self::Benchmarking => "benchmarking",
            Self::Documentation => "documentation",
            Self::Multicast => "multicast",
            Self::Broadcast => "broadcast",
            Self::Reserved => "reserved",
            Self::Global => "global",
        }
    }
}

impl fmt::Display for AddressClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// The range `address` belongs to.
pub fn classify(address: IpAddr) -> AddressClass {
    match address {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

/// Whether `address` is this computer itself. Stricter than
/// [`AddressClass::Loopback`], which also covers a loopback address inside a
/// NAT64 or IPv4-compatible wrapper: those packets leave for a gateway.
pub fn is_this_computer(address: IpAddr) -> bool {
    address.to_canonical().is_loopback()
}

fn classify_v4(address: Ipv4Addr) -> AddressClass {
    let [a, b, c, _] = address.octets();
    if a == 0 {
        AddressClass::Unspecified
    } else if address.is_loopback() {
        AddressClass::Loopback
    } else if address.is_private() {
        AddressClass::Private
    } else if address.is_link_local() {
        AddressClass::LinkLocal
    } else if a == 100 && (b & 0xc0) == 64 {
        AddressClass::Cgnat
    } else if a == 198 && (b & 0xfe) == 18 {
        AddressClass::Benchmarking
    } else if address.is_documentation() {
        AddressClass::Documentation
    } else if address.is_broadcast() {
        // Before multicast: the broadcast address is also inside `240/4`.
        AddressClass::Broadcast
    } else if address.is_multicast() {
        AddressClass::Multicast
    } else if (a == 192 && b == 0 && c == 0) || a >= 240 {
        AddressClass::Reserved
    } else {
        AddressClass::Global
    }
}

fn classify_v6(address: Ipv6Addr) -> AddressClass {
    // `::1` and `::` first: the IPv4-compatible unwrapping below would
    // otherwise read them as `0.0.0.1` and `0.0.0.0`.
    if address.is_loopback() {
        return AddressClass::Loopback;
    }
    if address.is_unspecified() {
        return AddressClass::Unspecified;
    }
    // `::ffff:127.0.0.1` (IPv4-mapped), `64:ff9b::7f00:1` (NAT64) and the
    // deprecated `::127.0.0.1` (IPv4-compatible) all carry an embedded IPv4
    // destination. Classify what the packet will actually reach, never the
    // wrapper.
    if let Some(v4) = address.to_ipv4_mapped() {
        return classify_v4(v4);
    }
    let segments = address.segments();
    if segments[0] == 0x0064 && segments[1] == 0xff9b {
        let [.., a, b, c, d] = address.octets();
        let embedded = classify_v4(Ipv4Addr::new(a, b, c, d));
        // A NAT64 wrapper around a routable address is still infrastructure
        // the guard cannot reason about, so it is refused as reserved.
        return if embedded.is_global() {
            AddressClass::Reserved
        } else {
            embedded
        };
    }
    if let Some(v4) = address.to_ipv4() {
        return classify_v4(v4);
    }
    if address.is_multicast() {
        AddressClass::Multicast
    } else if (segments[0] & 0xfe00) == 0xfc00 || (segments[0] & 0xffc0) == 0xfec0 {
        AddressClass::UniqueLocal
    } else if (segments[0] & 0xffc0) == 0xfe80 {
        AddressClass::LinkLocal
    } else if segments[0] == 0x2001 && segments[1] == 0x0db8 {
        AddressClass::Documentation
    } else if segments[0] == 0x2002
        || (segments[0] == 0x2001 && segments[1] == 0)
        || (segments[0] & 0xe000) != 0x2000
    {
        // 6to4 and Teredo tunnel to an embedded IPv4 address, which can be
        // this network's own public one, so not even a routable one is
        // public. Global unicast is `2000::/3` only.
        AddressClass::Reserved
    } else {
        AddressClass::Global
    }
}
