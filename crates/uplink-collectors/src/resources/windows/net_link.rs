//! Windows link speed and primary interface (item 20-1) via IP Helper.
//!
//! `GetIfTable2` gives every interface's alias - the same string sysinfo uses
//! as the interface name, so the two correlate exactly - its
//! `Transmit/ReceiveLinkSpeed` and its operational status.
//! `GetIpForwardTable2` gives the default routes; each route's effective
//! metric is the route metric plus the interface metric
//! (`GetIpInterfaceEntry`), which is what Windows itself ranks by.
//! Read on [`LinkRefresher`](crate::resources::common::LinkRefresher)'s slow
//! cadence, never per tick. Needs no elevation.

use std::collections::HashMap;

use windows::Win32::Foundation::{NO_ERROR, WIN32_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfTable2, GetIpForwardTable2, GetIpInterfaceEntry, InitializeIpInterfaceEntry,
    MIB_IF_TABLE2, MIB_IPFORWARD_TABLE2, MIB_IPINTERFACE_ROW,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{ADDRESS_FAMILY, AF_INET, AF_INET6};

use crate::error::SourceError;
use crate::resources::common::{DefaultRoute, LinkTable, LinkTableSource};

/// One `MIB_IF_ROW2`, reduced to what the link table needs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InterfaceRow {
    index: u32,
    alias: String,
    speed_bps: Option<u64>,
    up: bool,
}

/// A default route: the interface index it leaves through and its effective
/// metric.
type RouteRow = (u32, u64);

/// Frees an IP Helper table on drop, so an early return cannot leak it.
struct MibTable(*const core::ffi::c_void);

impl Drop for MibTable {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from a successful Get*Table2 call and
            // is freed exactly once, here.
            unsafe { FreeMibTable(self.0) };
        }
    }
}

/// The IP Helper [`LinkTableSource`].
#[derive(Debug, Default)]
pub struct IpHelperLinkSource;

impl IpHelperLinkSource {
    pub fn new() -> Self {
        Self
    }

    fn check(api: &str, status: WIN32_ERROR) -> Result<(), SourceError> {
        if status == NO_ERROR {
            Ok(())
        } else {
            Err(SourceError::Unavailable(format!(
                "{api} failed: {:#x}",
                status.0
            )))
        }
    }

    fn interfaces() -> Result<Vec<InterfaceRow>, SourceError> {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        // SAFETY: `table` is a valid out-pointer; on success it points at a
        // table IP Helper allocated, freed by the guard below.
        Self::check("GetIfTable2", unsafe { GetIfTable2(&mut table) })?;
        let _guard = MibTable(table.cast());
        if table.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: `NumEntries` rows follow the header contiguously
        // (ANYSIZE_ARRAY layout), and the guard keeps them alive until return.
        let rows = unsafe {
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
        };
        Ok(rows
            .iter()
            .filter_map(|row| {
                Some(InterfaceRow {
                    index: row.InterfaceIndex,
                    alias: alias_from_utf16(&row.Alias)?,
                    speed_bps: reported_speed(row.TransmitLinkSpeed, row.ReceiveLinkSpeed),
                    up: row.OperStatus == IfOperStatusUp,
                })
            })
            .collect())
    }

    fn default_routes(family: ADDRESS_FAMILY) -> Result<Vec<RouteRow>, SourceError> {
        let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
        // SAFETY: as in `interfaces`.
        Self::check("GetIpForwardTable2", unsafe {
            GetIpForwardTable2(family, &mut table)
        })?;
        let _guard = MibTable(table.cast());
        if table.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: as in `interfaces`.
        let rows = unsafe {
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
        };
        let mut interface_metrics: HashMap<u32, Option<u32>> = HashMap::new();
        Ok(rows
            .iter()
            .filter(|row| row.DestinationPrefix.PrefixLength == 0 && !row.Loopback)
            .filter_map(|row| {
                let interface_metric = *interface_metrics
                    .entry(row.InterfaceIndex)
                    .or_insert_with(|| Self::interface_metric(family, row.InterfaceIndex));
                // No IP interface entry for this family: the route cannot be
                // used, so it is not a primary candidate.
                let metric = u64::from(row.Metric) + u64::from(interface_metric?);
                Some((row.InterfaceIndex, metric))
            })
            .collect())
    }

    fn interface_metric(family: ADDRESS_FAMILY, index: u32) -> Option<u32> {
        let mut row = MIB_IPINTERFACE_ROW::default();
        // SAFETY: `row` is a valid, owned MIB_IPINTERFACE_ROW; Initialize
        // sets its defaults before the key fields are filled in.
        unsafe { InitializeIpInterfaceEntry(&mut row) };
        row.Family = family;
        row.InterfaceIndex = index;
        // SAFETY: `row` carries the family + index key the API reads.
        let status = unsafe { GetIpInterfaceEntry(&mut row) };
        (status == NO_ERROR && row.Connected).then_some(row.Metric)
    }
}

impl LinkTableSource for IpHelperLinkSource {
    fn read(&mut self) -> Result<LinkTable, SourceError> {
        let interfaces = Self::interfaces()?;
        // A failed route read costs the primary flag, not the speeds.
        let routes = |family| {
            Self::default_routes(family).unwrap_or_else(|err| {
                tracing::debug!(error = %err, "default route read failed");
                Vec::new()
            })
        };
        let primary = primary_interface(&interfaces, &routes(AF_INET), &routes(AF_INET6));
        let mut speeds = HashMap::with_capacity(interfaces.len());
        for row in interfaces {
            // Aliases are unique per interface; keep the first if not.
            speeds.entry(row.alias).or_insert(row.speed_bps);
        }
        Ok(LinkTable { speeds, primary })
    }
}

/// The adapter's link speed in bits/s: the faster of transmit and receive
/// (they differ on Wi-Fi). `0` and `u64::MAX` (NDIS "unknown") are
/// unreported, never a speed.
fn reported_speed(transmit_bps: u64, receive_bps: u64) -> Option<u64> {
    let known = |bps: u64| (bps != 0 && bps != u64::MAX).then_some(bps);
    match (known(transmit_bps), known(receive_bps)) {
        (Some(tx), Some(rx)) => Some(tx.max(rx)),
        (tx, rx) => tx.or(rx),
    }
}

/// `MIB_IF_ROW2::Alias` up to its NUL; `None` if empty or not valid UTF-16.
fn alias_from_utf16(alias: &[u16]) -> Option<String> {
    let len = alias
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(alias.len());
    String::from_utf16(&alias[..len])
        .ok()
        .filter(|alias| !alias.is_empty())
}

/// Maps default routes on operationally-up interfaces to aliases and picks
/// the primary with [`DefaultRoute::primary`] (IPv4 first, lowest metric).
fn primary_interface(
    interfaces: &[InterfaceRow],
    ipv4: &[RouteRow],
    ipv6: &[RouteRow],
) -> Option<String> {
    let up: HashMap<u32, &str> = interfaces
        .iter()
        .filter(|row| row.up)
        .map(|row| (row.index, row.alias.as_str()))
        .collect();
    let named = |routes: &[RouteRow]| -> Vec<DefaultRoute> {
        routes
            .iter()
            .filter_map(|(index, metric)| Some(DefaultRoute::new(*up.get(index)?, *metric)))
            .collect()
    };
    DefaultRoute::primary(&named(ipv4), &named(ipv6))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(index: u32, alias: &str, up: bool) -> InterfaceRow {
        InterfaceRow {
            index,
            alias: alias.into(),
            speed_bps: Some(1_000_000_000),
            up,
        }
    }

    #[test]
    fn reported_speed_ignores_zero_and_ndis_unknown() {
        assert_eq!(reported_speed(0, 0), None);
        assert_eq!(reported_speed(u64::MAX, u64::MAX), None);
        assert_eq!(reported_speed(u64::MAX, 866_000_000), Some(866_000_000));
        assert_eq!(
            reported_speed(1_200_000_000, 866_000_000),
            Some(1_200_000_000)
        );
        assert_eq!(reported_speed(2_500_000_000, 0), Some(2_500_000_000));
    }

    #[test]
    fn alias_stops_at_the_nul_and_rejects_empty() {
        let mut raw = [0u16; 257];
        for (slot, unit) in raw.iter_mut().zip("Ethernet 2".encode_utf16()) {
            *slot = unit;
        }
        assert_eq!(alias_from_utf16(&raw).as_deref(), Some("Ethernet 2"));
        assert_eq!(alias_from_utf16(&[0u16; 4]), None);
    }

    #[test]
    fn primary_is_the_lowest_metric_default_route_on_an_up_interface() {
        let interfaces = [
            row(7, "Ethernet", true),
            row(12, "Wi-Fi", true),
            row(20, "vEthernet (Down)", false),
        ];
        // The down interface has the best metric but cannot be primary.
        let ipv4 = [(12, 55), (7, 25), (20, 1)];
        assert_eq!(
            primary_interface(&interfaces, &ipv4, &[]).as_deref(),
            Some("Ethernet")
        );
        // IPv6-only default route: the fallback.
        assert_eq!(
            primary_interface(&interfaces, &[], &[(12, 10)]).as_deref(),
            Some("Wi-Fi")
        );
        // A route on an interface not in the table names nothing.
        assert_eq!(primary_interface(&interfaces, &[(99, 1)], &[]), None);
    }

    /// The live check this item asks for, on the running machine: the IP
    /// Helper reads succeed and, when the machine has a default route, the
    /// primary interface is one the table knows. `#[ignore]`d because it
    /// depends on the host's network state; run with
    /// `cargo test -p uplink-collectors --lib -- --ignored live_link_table`.
    #[test]
    #[ignore = "reads the host's live interface and route tables"]
    fn live_link_table_names_a_primary_with_a_link_speed() {
        let table = IpHelperLinkSource::new().read().expect("link table");
        let primary = table.primary.clone().expect("a default route");
        let speed = table.speeds.get(&primary).copied().flatten();
        eprintln!("live link table: primary {primary:?} at {speed:?} bits/s");
        assert!(speed.is_some(), "primary {primary:?} reports no speed");
    }
}
