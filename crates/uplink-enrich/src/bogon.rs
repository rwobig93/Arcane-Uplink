//! Pure, no-lookup classification of "bogon" and other non-publicly-routable
//! addresses (private/RFC 1918, CGNAT/RFC 6598, link-local, loopback,
//! documentation ranges, multicast, etc).
//!
//! [`classify`] must be called - and its result checked with
//! [`AddressClass::is_publicly_routable`] - before any GeoIP or rDNS lookup
//! is attempted, both to avoid wasted lookups against addresses that can
//! never resolve to useful data and to avoid leaking internal/private IPs to
//! an external rDNS resolver (see `EnrichmentService::enrich_many`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Classification of an [`IpAddr`] into a reserved/special-use range, or
/// [`AddressClass::Public`] if none apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AddressClass {
    /// Not reserved by any range this module knows about; eligible for
    /// GeoIP/ASN/rDNS lookups.
    Public,
    /// `0.0.0.0`/`::` - "this host on this network".
    Unspecified,
    /// `127.0.0.0/8`, `::1`.
    Loopback,
    /// RFC 1918 (`10/8`, `172.16/12`, `192.168/16`) or the IPv6 unique local
    /// range (`fc00::/7`, RFC 4193).
    Private,
    /// RFC 6598 shared/carrier-grade NAT range (`100.64.0.0/10`).
    CarrierGradeNat,
    /// RFC 3927 IPv4 link-local (`169.254.0.0/16`) or RFC 4291 IPv6
    /// link-local (`fe80::/10`).
    LinkLocal,
    /// Multicast (`224.0.0.0/4` IPv4, `ff00::/8` IPv6).
    Multicast,
    /// RFC 5737 IPv4 documentation ranges or the RFC 3849 IPv6 documentation
    /// range (`2001:db8::/32`).
    Documentation,
    /// RFC 2544 benchmarking range (`198.18.0.0/15`).
    Benchmarking,
    /// Any other IANA-reserved range not covered above (e.g. `0.0.0.0/8`
    /// "this network", `240.0.0.0/4` "reserved for future use").
    Reserved,
}

impl AddressClass {
    /// Whether this class is eligible for GeoIP/ASN/rDNS lookups. Only
    /// [`AddressClass::Public`] is.
    pub fn is_publicly_routable(self) -> bool {
        matches!(self, AddressClass::Public)
    }
}

/// Classifies `ip` without performing any network or filesystem I/O.
pub fn classify(ip: IpAddr) -> AddressClass {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

fn classify_v4(ip: Ipv4Addr) -> AddressClass {
    let o = ip.octets();

    if ip.is_unspecified() {
        return AddressClass::Unspecified;
    }
    if o[0] == 127 {
        return AddressClass::Loopback;
    }
    // RFC 1918: 10/8, 172.16/12, 192.168/16.
    if o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168) {
        return AddressClass::Private;
    }
    // RFC 6598: 100.64.0.0/10 (100.64.0.0 - 100.127.255.255).
    if o[0] == 100 && (64..=127).contains(&o[1]) {
        return AddressClass::CarrierGradeNat;
    }
    // RFC 3927: 169.254.0.0/16.
    if o[0] == 169 && o[1] == 254 {
        return AddressClass::LinkLocal;
    }
    // RFC 5737 documentation ranges: 192.0.2/24, 198.51.100/24, 203.0.113/24.
    if (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
    {
        return AddressClass::Documentation;
    }
    // RFC 2544: 198.18.0.0/15 (198.18.0.0 - 198.19.255.255).
    if o[0] == 198 && (18..=19).contains(&o[1]) {
        return AddressClass::Benchmarking;
    }
    if ip.is_multicast() {
        return AddressClass::Multicast;
    }
    // 0.0.0.0/8 "this network" (excluding 0.0.0.0 itself, handled above) and
    // 240.0.0.0/4 "reserved for future use" (including the broadcast
    // address 255.255.255.255).
    if o[0] == 0 || o[0] >= 240 {
        return AddressClass::Reserved;
    }
    AddressClass::Public
}

fn classify_v6(ip: Ipv6Addr) -> AddressClass {
    // IPv4-mapped (::ffff:0:0/96) and IPv4-compatible (::a.b.c.d) addresses
    // are classified by their embedded IPv4 address.
    if let Some(v4) = ip.to_ipv4_mapped() {
        return classify_v4(v4);
    }

    if ip.is_unspecified() {
        return AddressClass::Unspecified;
    }
    if ip.is_loopback() {
        return AddressClass::Loopback;
    }
    let seg = ip.segments();
    // fc00::/7 unique local (RFC 4193).
    if (seg[0] & 0xfe00) == 0xfc00 {
        return AddressClass::Private;
    }
    // fe80::/10 link-local (RFC 4291).
    if (seg[0] & 0xffc0) == 0xfe80 {
        return AddressClass::LinkLocal;
    }
    // 2001:db8::/32 documentation (RFC 3849).
    if seg[0] == 0x2001 && seg[1] == 0x0db8 {
        return AddressClass::Documentation;
    }
    if ip.is_multicast() {
        return AddressClass::Multicast;
    }
    AddressClass::Public
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_ipv4_unspecified() {
        assert_eq!(
            classify("0.0.0.0".parse().unwrap()),
            AddressClass::Unspecified
        );
    }

    #[test]
    fn classifies_ipv4_loopback() {
        assert_eq!(
            classify("127.0.0.1".parse().unwrap()),
            AddressClass::Loopback
        );
    }

    #[test]
    fn classifies_ipv4_rfc1918_private_ranges() {
        for ip in ["10.1.2.3", "172.16.0.1", "172.31.255.254", "192.168.1.1"] {
            assert_eq!(classify(ip.parse().unwrap()), AddressClass::Private, "{ip}");
        }
        // Adjacent-but-not-private addresses must not be misclassified.
        assert_eq!(
            classify("172.15.255.255".parse().unwrap()),
            AddressClass::Public
        );
        assert_eq!(
            classify("172.32.0.0".parse().unwrap()),
            AddressClass::Public
        );
    }

    #[test]
    fn classifies_ipv4_cgnat() {
        for ip in ["100.64.0.1", "100.100.0.1", "100.127.255.254"] {
            assert_eq!(
                classify(ip.parse().unwrap()),
                AddressClass::CarrierGradeNat,
                "{ip}"
            );
        }
        assert_eq!(
            classify("100.63.255.255".parse().unwrap()),
            AddressClass::Public
        );
        assert_eq!(
            classify("100.128.0.0".parse().unwrap()),
            AddressClass::Public
        );
    }

    #[test]
    fn classifies_ipv4_link_local() {
        assert_eq!(
            classify("169.254.1.1".parse().unwrap()),
            AddressClass::LinkLocal
        );
    }

    #[test]
    fn classifies_ipv4_documentation_ranges() {
        for ip in ["192.0.2.5", "198.51.100.5", "203.0.113.5"] {
            assert_eq!(
                classify(ip.parse().unwrap()),
                AddressClass::Documentation,
                "{ip}"
            );
        }
    }

    #[test]
    fn classifies_ipv4_benchmarking_range() {
        assert_eq!(
            classify("198.18.0.1".parse().unwrap()),
            AddressClass::Benchmarking
        );
        assert_eq!(
            classify("198.19.255.254".parse().unwrap()),
            AddressClass::Benchmarking
        );
    }

    #[test]
    fn classifies_ipv4_multicast_and_reserved() {
        assert_eq!(
            classify("224.0.0.1".parse().unwrap()),
            AddressClass::Multicast
        );
        assert_eq!(
            classify("240.0.0.1".parse().unwrap()),
            AddressClass::Reserved
        );
        assert_eq!(
            classify("255.255.255.255".parse().unwrap()),
            AddressClass::Reserved
        );
    }

    #[test]
    fn classifies_ipv6_loopback_and_unspecified() {
        assert_eq!(classify("::1".parse().unwrap()), AddressClass::Loopback);
        assert_eq!(classify("::".parse().unwrap()), AddressClass::Unspecified);
    }

    #[test]
    fn classifies_ipv6_unique_local_and_link_local() {
        assert_eq!(classify("fc00::1".parse().unwrap()), AddressClass::Private);
        assert_eq!(
            classify("fd12:3456::1".parse().unwrap()),
            AddressClass::Private
        );
        assert_eq!(
            classify("fe80::1".parse().unwrap()),
            AddressClass::LinkLocal
        );
    }

    #[test]
    fn classifies_ipv6_documentation_and_multicast() {
        assert_eq!(
            classify("2001:db8::1".parse().unwrap()),
            AddressClass::Documentation
        );
        assert_eq!(
            classify("ff02::1".parse().unwrap()),
            AddressClass::Multicast
        );
    }

    #[test]
    fn classifies_ipv4_mapped_ipv6_by_embedded_address() {
        assert_eq!(
            classify("::ffff:10.0.0.1".parse().unwrap()),
            AddressClass::Private
        );
    }

    #[test]
    fn public_addresses_are_lookupable() {
        for ip in ["8.8.8.8", "1.1.1.1", "93.184.216.34"] {
            let class = classify(ip.parse().unwrap());
            assert_eq!(class, AddressClass::Public, "{ip}");
            assert!(class.is_publicly_routable());
        }
        let v6 = classify("2606:4700:4700::1111".parse().unwrap());
        assert_eq!(v6, AddressClass::Public);
        assert!(v6.is_publicly_routable());
    }

    #[test]
    fn non_public_classes_are_not_lookupable() {
        assert!(!AddressClass::Private.is_publicly_routable());
        assert!(!AddressClass::Loopback.is_publicly_routable());
        assert!(!AddressClass::CarrierGradeNat.is_publicly_routable());
        assert!(!AddressClass::LinkLocal.is_publicly_routable());
    }
}
