//! Linux link speed and primary interface (item 20-1).
//!
//! Speed: `/sys/class/net/<iface>/speed`, in Mbps; `-1`, `0` or a read error
//! (a down link returns `EINVAL`; virtual interfaces have no file) is
//! unreported. Primary: the lowest-metric default route in `/proc/net/route`,
//! falling back to `/proc/net/ipv6_route`. Kernel interface names are what
//! sysinfo reports, so the two correlate exactly. Read on
//! [`LinkRefresher`](crate::resources::common::LinkRefresher)'s slow cadence,
//! never per tick. Needs no privilege.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::error::SourceError;
use crate::resources::common::{DefaultRoute, LinkTable, LinkTableSource};

/// `RTF_UP`: the route is usable.
const RTF_UP: u32 = 0x0001;
/// `RTF_REJECT`: an unreachable/blackhole route (the kernel's `lo` IPv6
/// default), never a primary.
const RTF_REJECT: u32 = 0x0200;

/// The sysfs/procfs [`LinkTableSource`].
#[derive(Debug, Clone)]
pub struct SysfsLinkSource {
    sys_root: PathBuf,
    proc_root: PathBuf,
}

impl SysfsLinkSource {
    pub fn new(sys_root: PathBuf, proc_root: PathBuf) -> Self {
        Self {
            sys_root,
            proc_root,
        }
    }

    fn read_routes(&self, file: &str, parse: fn(&str) -> Vec<DefaultRoute>) -> Vec<DefaultRoute> {
        match std::fs::read_to_string(self.proc_root.join(file)) {
            Ok(content) => parse(&content),
            Err(err) => {
                tracing::debug!(error = %err, file, "route table unreadable");
                Vec::new()
            }
        }
    }
}

impl LinkTableSource for SysfsLinkSource {
    fn read(&mut self) -> Result<LinkTable, SourceError> {
        let net = self.sys_root.join("class/net");
        let entries = std::fs::read_dir(&net)
            .map_err(|err| SourceError::Io(format!("{}: {err}", net.display())))?;
        let mut speeds = HashMap::new();
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let speed = std::fs::read_to_string(entry.path().join("speed")).ok();
            speeds.insert(name, parse_speed_mbps(speed.as_deref()));
        }
        let ipv4 = self.read_routes("net/route", parse_ipv4_default_routes);
        let ipv6 = self.read_routes("net/ipv6_route", parse_ipv6_default_routes);
        Ok(LinkTable {
            speeds,
            primary: DefaultRoute::primary(&ipv4, &ipv6),
        })
    }
}

/// `/sys/class/net/<iface>/speed` (Mbps) as bits/s. `None` for a missing or
/// unreadable file, `-1` (unknown), `0` or anything unparseable.
pub fn parse_speed_mbps(content: Option<&str>) -> Option<u64> {
    let mbps: i64 = content?.trim().parse().ok()?;
    u64::try_from(mbps)
        .ok()
        .filter(|mbps| *mbps > 0)
        .and_then(|mbps| mbps.checked_mul(1_000_000))
}

/// Default routes from `/proc/net/route`: destination and mask `00000000`,
/// `RTF_UP` set. Metric is decimal. The header and malformed rows are skipped.
pub fn parse_ipv4_default_routes(content: &str) -> Vec<DefaultRoute> {
    content
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (iface, destination, flags, metric, mask) = (
                *fields.first()?,
                *fields.get(1)?,
                *fields.get(3)?,
                *fields.get(6)?,
                *fields.get(7)?,
            );
            let flags = u32::from_str_radix(flags, 16).ok()?;
            let is_default = destination == "00000000" && mask == "00000000";
            (is_default && flags & RTF_UP != 0 && iface != "lo")
                .then(|| Some(DefaultRoute::new(iface, metric.parse().ok()?)))
                .flatten()
        })
        .collect()
}

/// Default routes from `/proc/net/ipv6_route`: all-zero destination with
/// prefix length `00`, `RTF_UP` set and `RTF_REJECT` clear. Columns: dest,
/// dest prefix, src, src prefix, next hop, metric (hex), refcnt, use,
/// flags (hex), iface.
pub fn parse_ipv6_default_routes(content: &str) -> Vec<DefaultRoute> {
    content
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 10 {
                return None;
            }
            let (destination, prefix, metric, flags, iface) =
                (fields[0], fields[1], fields[5], fields[8], fields[9]);
            let flags = u32::from_str_radix(flags, 16).ok()?;
            let is_default = prefix == "00" && destination.bytes().all(|b| b == b'0');
            let usable = flags & RTF_UP != 0 && flags & RTF_REJECT == 0 && iface != "lo";
            (is_default && usable)
                .then(|| {
                    Some(DefaultRoute::new(
                        iface,
                        u64::from_str_radix(metric, 16).ok()?,
                    ))
                })
                .flatten()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTE: &str = include_str!("../../../tests/fixtures/resources/proc_net_route");
    const IPV6_ROUTE: &str = include_str!("../../../tests/fixtures/resources/proc_net_ipv6_route");

    #[test]
    fn ipv4_default_routes_skip_down_routes_and_subnets() {
        let routes = parse_ipv4_default_routes(ROUTE);
        // docker0's default route lacks RTF_UP; the /24 and /16 rows are
        // not defaults.
        assert_eq!(
            routes,
            vec![
                DefaultRoute::new("wlan0", 600),
                DefaultRoute::new("eth0", 100),
            ]
        );
        assert_eq!(DefaultRoute::primary(&routes, &[]).as_deref(), Some("eth0"));
    }

    #[test]
    fn ipv6_default_routes_skip_reject_and_loopback() {
        let routes = parse_ipv6_default_routes(IPV6_ROUTE);
        assert_eq!(
            routes,
            vec![
                DefaultRoute::new("wg0", 0x400),
                DefaultRoute::new("eth0", 0x64),
            ]
        );
        // IPv6 is only the fallback when there is no IPv4 default route.
        assert_eq!(DefaultRoute::primary(&[], &routes).as_deref(), Some("eth0"));
    }

    #[test]
    fn empty_or_header_only_tables_have_no_primary() {
        let header = ROUTE.lines().next().unwrap();
        assert!(parse_ipv4_default_routes(header).is_empty());
        assert!(parse_ipv4_default_routes("").is_empty());
        assert!(parse_ipv6_default_routes("").is_empty());
    }

    #[test]
    fn speed_is_mbps_and_unknown_is_none() {
        assert_eq!(parse_speed_mbps(Some("1000\n")), Some(1_000_000_000));
        assert_eq!(parse_speed_mbps(Some("2500")), Some(2_500_000_000));
        assert_eq!(parse_speed_mbps(Some("-1\n")), None);
        assert_eq!(parse_speed_mbps(Some("0")), None);
        assert_eq!(parse_speed_mbps(Some("")), None);
        // Missing file / EINVAL on a down link.
        assert_eq!(parse_speed_mbps(None), None);
    }

    #[test]
    fn reads_a_sysfs_and_procfs_tree() {
        let root = std::env::temp_dir().join(format!("uplink-net-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sys = root.join("sys");
        let proc = root.join("proc");
        for (iface, speed) in [
            ("eth0", Some("1000\n")),
            ("wlan0", Some("-1\n")),
            ("lo", None),
        ] {
            let dir = sys.join("class/net").join(iface);
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(speed) = speed {
                std::fs::write(dir.join("speed"), speed).unwrap();
            }
        }
        std::fs::create_dir_all(proc.join("net")).unwrap();
        std::fs::write(proc.join("net/route"), ROUTE).unwrap();
        std::fs::write(proc.join("net/ipv6_route"), IPV6_ROUTE).unwrap();

        let table = SysfsLinkSource::new(sys, proc).read().unwrap();
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(table.primary.as_deref(), Some("eth0"));
        assert_eq!(table.speeds.get("eth0"), Some(&Some(1_000_000_000)));
        assert_eq!(table.speeds.get("wlan0"), Some(&None));
        assert_eq!(table.speeds.get("lo"), Some(&None));
    }
}
