//! Link speed and primary interface (item 20-1), the OS-agnostic half.
//!
//! Each OS reads a [`LinkTable`] through a [`LinkTableSource`]
//! (`resources/windows/net_link.rs`: IP Helper; `resources/linux/net_link.rs`:
//! `/sys/class/net` and `/proc/net/*route`). [`LinkRefresher`] re-reads it on
//! a slow cadence - link speed and the default route change rarely, and the
//! OS reads are not free - and [`LinkRefresher::apply`] stamps every tick's
//! [`InterfaceStats`] with the reported speed, the primary flag and the
//! effective speed after [`ResourceSettings::link_speed_overrides`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

use uplink_proto::resources::{EffectiveLinkSpeed, InterfaceStats, ResourceSettings};

use crate::error::SourceError;

/// Reported link speeds plus the primary interface, keyed by interface id
/// ([`InterfaceStats::name`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkTable {
    /// Reported speed in bits/s per interface; `None` when the interface is
    /// known but reports no speed. An interface absent from the map is
    /// equally unknown.
    pub speeds: HashMap<String, Option<u64>>,
    /// The interface carrying the default route, if any.
    pub primary: Option<String>,
}

impl LinkTable {
    fn reported(&self, id: &str) -> Option<u64> {
        self.speeds.get(id).copied().flatten()
    }
}

/// One default route candidate: the interface it leaves through and its
/// effective metric (lower wins).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultRoute {
    pub interface: String,
    pub metric: u64,
}

impl DefaultRoute {
    pub fn new(interface: impl Into<String>, metric: u64) -> Self {
        Self {
            interface: interface.into(),
            metric,
        }
    }

    /// The primary interface: the lowest-metric IPv4 default route, else the
    /// lowest-metric IPv6 one. Ties go to the lexically smallest name, so the
    /// choice is stable between refreshes.
    pub fn primary(ipv4: &[DefaultRoute], ipv6: &[DefaultRoute]) -> Option<String> {
        let best = |routes: &[DefaultRoute]| {
            routes
                .iter()
                .min_by(|a, b| {
                    a.metric
                        .cmp(&b.metric)
                        .then_with(|| a.interface.cmp(&b.interface))
                })
                .map(|route| route.interface.clone())
        };
        best(ipv4).or_else(|| best(ipv6))
    }
}

/// Reads the OS link table. Blocking; called from the sampler thread.
pub trait LinkTableSource: Send {
    fn read(&mut self) -> Result<LinkTable, SourceError>;
}

/// Caches a [`LinkTableSource`] and re-reads it at most once per `period`.
pub struct LinkRefresher {
    source: Box<dyn LinkTableSource>,
    period: Duration,
    table: LinkTable,
    last_read: Option<Instant>,
}

impl LinkRefresher {
    /// Link speed and default route move on the order of minutes (a cable
    /// renegotiating, a VPN connecting); 30 s keeps the ring honest without
    /// walking the interface and route tables every tick.
    pub const DEFAULT_PERIOD: Duration = Duration::from_secs(30);

    pub fn new(source: Box<dyn LinkTableSource>) -> Self {
        Self::with_period(source, Self::DEFAULT_PERIOD)
    }

    pub fn with_period(source: Box<dyn LinkTableSource>, period: Duration) -> Self {
        Self {
            source,
            period,
            table: LinkTable::default(),
            last_read: None,
        }
    }

    /// The current table, re-read first when `period` has elapsed. A failed
    /// read keeps the last good table (and retries next period) rather than
    /// dropping every interface to unknown for a transient error.
    pub fn current(&mut self, now: Instant) -> &LinkTable {
        let due = self
            .last_read
            .is_none_or(|last| now.saturating_duration_since(last) >= self.period);
        if due {
            self.last_read = Some(now);
            match self.source.read() {
                Ok(table) => self.table = table,
                Err(err) => {
                    tracing::debug!(error = %err, "link table read failed; keeping last table")
                }
            }
        }
        &self.table
    }

    /// Stamps `interfaces` with this period's link data and `settings`'
    /// overrides. Overrides are applied every tick (not cached), so a saved
    /// override shows on the next sample.
    pub fn apply(
        &mut self,
        interfaces: &mut [InterfaceStats],
        settings: &ResourceSettings,
        now: Instant,
    ) {
        let table = self.current(now);
        LinkRefresher::stamp(interfaces, table, settings);
    }

    /// The pure half of [`Self::apply`].
    pub fn stamp(
        interfaces: &mut [InterfaceStats],
        table: &LinkTable,
        settings: &ResourceSettings,
    ) {
        for interface in interfaces.iter_mut() {
            let reported = table.reported(&interface.name);
            interface.link_speed_bps = reported;
            interface.is_primary = table.primary.as_deref() == Some(interface.name.as_str());
            interface.effective_link_speed = Some(EffectiveLinkSpeed::resolve(
                settings.link_speed_override(&interface.name),
                reported,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use uplink_proto::resources::{LinkSpeedSource, DEFAULT_LINK_SPEED_BPS};

    use super::*;

    fn iface(name: &str) -> InterfaceStats {
        InterfaceStats {
            name: name.into(),
            rx_bps: None,
            tx_bps: None,
            rx_total_bytes: 0,
            tx_total_bytes: 0,
            link_speed_bps: None,
            is_primary: false,
            effective_link_speed: None,
        }
    }

    #[test]
    fn primary_is_the_lowest_metric_ipv4_default_route_then_ipv6() {
        let v4 = [
            DefaultRoute::new("wlan0", 600),
            DefaultRoute::new("eth0", 100),
        ];
        let v6 = [DefaultRoute::new("wg0", 1)];
        assert_eq!(DefaultRoute::primary(&v4, &v6).as_deref(), Some("eth0"));
        // No IPv4 default route: IPv6 is the fallback.
        assert_eq!(DefaultRoute::primary(&[], &v6).as_deref(), Some("wg0"));
        assert_eq!(DefaultRoute::primary(&[], &[]), None);
        // Equal metric: stable, name-ordered choice.
        let tied = [DefaultRoute::new("eth1", 5), DefaultRoute::new("eth0", 5)];
        assert_eq!(DefaultRoute::primary(&tied, &[]).as_deref(), Some("eth0"));
    }

    #[test]
    fn stamp_marks_the_primary_and_resolves_override_reported_default() {
        let table = LinkTable {
            speeds: HashMap::from([
                ("eth0".to_string(), Some(2_500_000_000)),
                ("wlan0".to_string(), None),
            ]),
            primary: Some("eth0".into()),
        };
        let settings = ResourceSettings {
            link_speed_overrides: BTreeMap::from([
                ("wlan0".to_string(), 300_000_000),
                // An override for an interface that is not present is inert.
                ("absent0".to_string(), 10_000_000_000),
            ]),
            ..ResourceSettings::default()
        };
        let mut interfaces = vec![iface("eth0"), iface("wlan0"), iface("docker0")];

        LinkRefresher::stamp(&mut interfaces, &table, &settings);

        assert!(interfaces[0].is_primary);
        assert_eq!(interfaces[0].link_speed_bps, Some(2_500_000_000));
        assert_eq!(
            interfaces[0].effective_link_speed.unwrap().source,
            LinkSpeedSource::Reported
        );
        assert!(!interfaces[1].is_primary);
        assert_eq!(interfaces[1].link_speed_bps, None);
        assert_eq!(
            interfaces[1].effective_link_speed,
            Some(EffectiveLinkSpeed {
                bps: 300_000_000,
                source: LinkSpeedSource::Override
            })
        );
        assert_eq!(
            interfaces[2].effective_link_speed,
            Some(EffectiveLinkSpeed {
                bps: DEFAULT_LINK_SPEED_BPS,
                source: LinkSpeedSource::Default
            })
        );
        assert_eq!(interfaces.iter().filter(|i| i.is_primary).count(), 1);
    }

    struct CountingSource {
        reads: Arc<AtomicUsize>,
        fail_after: usize,
    }

    impl LinkTableSource for CountingSource {
        fn read(&mut self) -> Result<LinkTable, SourceError> {
            let n = self.reads.fetch_add(1, Ordering::SeqCst);
            if n >= self.fail_after {
                return Err(SourceError::Unavailable("gone".into()));
            }
            Ok(LinkTable {
                speeds: HashMap::from([("eth0".to_string(), Some(1_000_000_000))]),
                primary: Some("eth0".into()),
            })
        }
    }

    #[test]
    fn refresher_reads_once_per_period_and_keeps_the_last_good_table() {
        let reads = Arc::new(AtomicUsize::new(0));
        let mut refresher = LinkRefresher::with_period(
            Box::new(CountingSource {
                reads: reads.clone(),
                fail_after: 1,
            }),
            Duration::from_secs(30),
        );
        let start = Instant::now();

        assert_eq!(refresher.current(start).primary.as_deref(), Some("eth0"));
        refresher.current(start + Duration::from_secs(29));
        assert_eq!(
            reads.load(Ordering::SeqCst),
            1,
            "no re-read inside the period"
        );

        // The second read fails: the previous table stands.
        let table = refresher.current(start + Duration::from_secs(30));
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        assert_eq!(table.primary.as_deref(), Some("eth0"));
    }
}
