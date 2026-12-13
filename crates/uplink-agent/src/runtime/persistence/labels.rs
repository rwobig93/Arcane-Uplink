//! Store label mapping for proto enums: one [`StoreLabel`] impl per enum, so
//! every adapter writes and parses the same labels.
//!
//! Unknown labels are errors, except [`PackageSourceKind`], whose
//! `Other(label)` is open-ended: a label read back is matched against the
//! built-in sources first, so `Other("dpkg")` is stored as `dpkg` and reads
//! back as `Dpkg` (the same source under its canonical variant).

use uplink_collectors::error::PersistError;
use uplink_proto::installs::{PackageSourceKind, ReliabilityKind};
use uplink_proto::network::{HostSource, Transport};
use uplink_proto::reachability::{
    CauseBasis, ProbeFailureKind, ProbeMode, ProbeProtocol, ReachabilityEventKind,
};
use uplink_proto::resources::ResourceMetric;

pub(crate) trait StoreLabel: Sized + Clone + 'static {
    const KIND: &'static str;
    /// Every variant without a payload.
    const ALL: &'static [Self];

    fn store_label(&self) -> &str;

    fn from_store_label(label: &str) -> Result<Self, PersistError> {
        Self::ALL
            .iter()
            .find(|variant| variant.store_label() == label)
            .cloned()
            .ok_or_else(|| PersistError(format!("unknown {} label '{label}'", Self::KIND)))
    }
}

impl StoreLabel for PackageSourceKind {
    const KIND: &'static str = "package source";
    const ALL: &'static [Self] = &[
        PackageSourceKind::WindowsRegistry,
        PackageSourceKind::Msi,
        PackageSourceKind::Msix,
        PackageSourceKind::Winget,
        PackageSourceKind::Chocolatey,
        PackageSourceKind::Scoop,
        PackageSourceKind::Dpkg,
        PackageSourceKind::Dnf,
        PackageSourceKind::Pacman,
        PackageSourceKind::Zypper,
        PackageSourceKind::Snap,
        PackageSourceKind::Flatpak,
        PackageSourceKind::PackageKit,
        PackageSourceKind::AppImage,
        PackageSourceKind::RpmOstree,
    ];

    fn store_label(&self) -> &str {
        self.label()
    }

    fn from_store_label(label: &str) -> Result<Self, PersistError> {
        Ok(Self::ALL
            .iter()
            .find(|variant| variant.label() == label)
            .cloned()
            .unwrap_or_else(|| PackageSourceKind::Other(label.to_string())))
    }
}

impl StoreLabel for Transport {
    const KIND: &'static str = "transport";
    const ALL: &'static [Self] = &[Transport::Tcp, Transport::Udp];

    fn store_label(&self) -> &str {
        self.label()
    }
}

/// `HostSource::None` is stored as a NULL column (see [`HostSourceColumn`]).
impl StoreLabel for HostSource {
    const KIND: &'static str = "host source";
    const ALL: &'static [Self] = &[
        HostSource::DnsObserved,
        HostSource::ReverseDns,
        HostSource::None,
    ];

    fn store_label(&self) -> &str {
        match self {
            HostSource::DnsObserved => "dns_observed",
            HostSource::ReverseDns => "reverse_dns",
            HostSource::None => "none",
        }
    }
}

pub(crate) struct HostSourceColumn;

impl HostSourceColumn {
    pub(crate) fn write(source: HostSource) -> Option<String> {
        (source != HostSource::None).then(|| source.store_label().to_string())
    }

    pub(crate) fn read(column: Option<&str>) -> Result<HostSource, PersistError> {
        column.map_or(Ok(HostSource::None), HostSource::from_store_label)
    }
}

impl StoreLabel for ProbeMode {
    const KIND: &'static str = "probe mode";
    const ALL: &'static [Self] = &[ProbeMode::Privileged, ProbeMode::Degraded];

    fn store_label(&self) -> &str {
        match self {
            ProbeMode::Privileged => "privileged",
            ProbeMode::Degraded => "degraded",
        }
    }
}

impl StoreLabel for ProbeFailureKind {
    const KIND: &'static str = "probe failure kind";
    const ALL: &'static [Self] = &[
        ProbeFailureKind::ResolveFailed,
        ProbeFailureKind::PermissionDenied,
        ProbeFailureKind::UnsupportedProtocol,
        ProbeFailureKind::Timeout,
        ProbeFailureKind::Io,
    ];

    fn store_label(&self) -> &str {
        match self {
            ProbeFailureKind::ResolveFailed => "resolve_failed",
            ProbeFailureKind::PermissionDenied => "permission_denied",
            ProbeFailureKind::UnsupportedProtocol => "unsupported_protocol",
            ProbeFailureKind::Timeout => "timeout",
            ProbeFailureKind::Io => "io",
        }
    }
}

impl StoreLabel for ReachabilityEventKind {
    const KIND: &'static str = "reachability event kind";
    const ALL: &'static [Self] = &[
        ReachabilityEventKind::EndpointDown,
        ReachabilityEventKind::EndpointRecovered,
        ReachabilityEventKind::HighLatency,
        ReachabilityEventKind::PacketLoss,
        ReachabilityEventKind::PathChanged,
        ReachabilityEventKind::HopFailure,
        ReachabilityEventKind::HopsSilentDestinationReachable,
    ];

    fn store_label(&self) -> &str {
        match self {
            ReachabilityEventKind::EndpointDown => "endpoint_down",
            ReachabilityEventKind::EndpointRecovered => "endpoint_recovered",
            ReachabilityEventKind::HighLatency => "high_latency",
            ReachabilityEventKind::PacketLoss => "packet_loss",
            ReachabilityEventKind::PathChanged => "path_changed",
            ReachabilityEventKind::HopFailure => "hop_failure",
            ReachabilityEventKind::HopsSilentDestinationReachable => {
                "hops_silent_destination_reachable"
            }
        }
    }
}

impl StoreLabel for CauseBasis {
    const KIND: &'static str = "incident cause basis";
    const ALL: &'static [Self] = &[
        CauseBasis::NoHopAnswered,
        CauseBasis::LastAnsweringHop,
        CauseBasis::LossOnset,
        CauseBasis::DestinationOnlyLoss,
    ];

    fn store_label(&self) -> &str {
        match self {
            CauseBasis::NoHopAnswered => "no_hop_answered",
            CauseBasis::LastAnsweringHop => "last_answering_hop",
            CauseBasis::LossOnset => "loss_onset",
            CauseBasis::DestinationOnlyLoss => "destination_only_loss",
        }
    }
}

impl StoreLabel for ReliabilityKind {
    const KIND: &'static str = "reliability kind";
    const ALL: &'static [Self] = &[
        ReliabilityKind::Crash,
        ReliabilityKind::Hang,
        ReliabilityKind::InstallFailure,
        ReliabilityKind::SystemCrash,
        ReliabilityKind::UnexpectedShutdown,
        ReliabilityKind::ServiceFailure,
        ReliabilityKind::UpdateFailure,
        ReliabilityKind::OutOfMemory,
        ReliabilityKind::HardwareError,
        ReliabilityKind::DiskError,
    ];

    fn store_label(&self) -> &str {
        match self {
            ReliabilityKind::Crash => "crash",
            ReliabilityKind::Hang => "hang",
            ReliabilityKind::InstallFailure => "install_failure",
            ReliabilityKind::SystemCrash => "system_crash",
            ReliabilityKind::UnexpectedShutdown => "unexpected_shutdown",
            ReliabilityKind::ServiceFailure => "service_failure",
            ReliabilityKind::UpdateFailure => "update_failure",
            ReliabilityKind::OutOfMemory => "out_of_memory",
            ReliabilityKind::HardwareError => "hardware_error",
            ReliabilityKind::DiskError => "disk_error",
        }
    }
}

impl StoreLabel for ResourceMetric {
    const KIND: &'static str = "resource metric";
    const ALL: &'static [Self] = &[
        ResourceMetric::CpuTotalPct,
        ResourceMetric::CpuCorePct,
        ResourceMetric::CpuFrequencyMhz,
        ResourceMetric::MemoryUsedBytes,
        ResourceMetric::SwapUsedBytes,
        ResourceMetric::DiskUsedBytes,
        ResourceMetric::DiskReadBps,
        ResourceMetric::DiskWriteBps,
        ResourceMetric::NetRxBps,
        ResourceMetric::NetTxBps,
        ResourceMetric::GpuUtilPct,
        ResourceMetric::GpuMemoryUsedBytes,
        ResourceMetric::LoadAverage1m,
        ResourceMetric::PressureCpuSomeAvg10,
        ResourceMetric::PressureMemorySomeAvg10,
        ResourceMetric::PressureIoSomeAvg10,
        ResourceMetric::TemperatureCelsius,
        // Every `ResourceMetric` variant must appear here. The compiler
        // cannot check this array against the enum, and a missing variant is
        // a silent runtime failure: writes still succeed (series rows are
        // created from `metric.name()`), but reading that series back fails
        // with `PersistError("unknown resource metric label '...'")` from
        // `super::metrics::SeriesName::parse` at history-query time.
        ResourceMetric::DiskBusyPct,
        ResourceMetric::NetworkUtilPct,
        ResourceMetric::PressureMemoryFullAvg10,
        ResourceMetric::PressureIoFullAvg10,
    ];

    fn store_label(&self) -> &str {
        self.name()
    }
}

/// [`ProbeProtocol`] as a `(label, port)` column pair.
pub(crate) struct ProtocolColumns;

impl ProtocolColumns {
    pub(crate) fn write(protocol: ProbeProtocol) -> (String, Option<u16>) {
        let (label, port) = match protocol {
            ProbeProtocol::Icmp => ("icmp", None),
            ProbeProtocol::Tcp { port } => ("tcp", Some(port)),
            ProbeProtocol::Udp { port } => ("udp", Some(port)),
        };
        (label.to_string(), port)
    }

    pub(crate) fn read(label: &str, port: Option<u16>) -> Result<ProbeProtocol, PersistError> {
        match (label, port) {
            ("icmp", None) => Ok(ProbeProtocol::Icmp),
            ("tcp", Some(port)) => Ok(ProbeProtocol::Tcp { port }),
            ("udp", Some(port)) => Ok(ProbeProtocol::Udp { port }),
            _ => Err(PersistError(format!(
                "invalid probe protocol '{label}' with port {port:?}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_round_trips<T: StoreLabel + PartialEq + std::fmt::Debug>(variants: &[T]) {
        let mut labels: Vec<_> = variants.iter().map(T::store_label).collect();
        for variant in variants {
            assert_eq!(
                &T::from_store_label(variant.store_label()).unwrap(),
                variant
            );
        }
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(
            labels.len(),
            variants.len(),
            "{} labels are unique",
            T::KIND
        );
    }

    /// Compile-time tripwire for the hand-maintained [`ResourceMetric`]
    /// `ALL` array, which the compiler cannot otherwise check against the
    /// enum. A variant missing from `ALL` is a *silent* runtime failure -
    /// writes succeed (the series row is created from `metric.name()`) while
    /// history reads of that series fail with
    /// `PersistError("unknown resource metric label '...'")` - so this
    /// exhaustive match turns adding a variant into a build failure right
    /// next to the array that must also list it.
    ///
    /// Adding a `ResourceMetric` variant? Add it to `ALL` above and to this
    /// match. Never add a `_ =>` arm here - that defeats the entire guard.
    fn resource_metric_exhaustiveness_guard(metric: ResourceMetric) {
        match metric {
            ResourceMetric::CpuTotalPct
            | ResourceMetric::CpuCorePct
            | ResourceMetric::CpuFrequencyMhz
            | ResourceMetric::MemoryUsedBytes
            | ResourceMetric::SwapUsedBytes
            | ResourceMetric::DiskUsedBytes
            | ResourceMetric::DiskReadBps
            | ResourceMetric::DiskWriteBps
            | ResourceMetric::DiskBusyPct
            | ResourceMetric::NetRxBps
            | ResourceMetric::NetTxBps
            | ResourceMetric::NetworkUtilPct
            | ResourceMetric::GpuUtilPct
            | ResourceMetric::GpuMemoryUsedBytes
            | ResourceMetric::LoadAverage1m
            | ResourceMetric::PressureCpuSomeAvg10
            | ResourceMetric::PressureMemorySomeAvg10
            | ResourceMetric::PressureIoSomeAvg10
            | ResourceMetric::PressureMemoryFullAvg10
            | ResourceMetric::PressureIoFullAvg10
            | ResourceMetric::TemperatureCelsius => {
                assert!(
                    ResourceMetric::ALL.contains(&metric),
                    "{} is missing from ResourceMetric::ALL",
                    metric.name()
                );
            }
        }
    }

    /// The disk busy-percent series is persisted like any other metric, so
    /// its stored label has to parse back into its variant - otherwise
    /// `resources.disk.busy_pct[...]` writes fine and then breaks every
    /// history query and `list_series` call that touches it.
    #[test]
    fn the_disk_busy_percent_label_round_trips_through_the_store() {
        assert_eq!(ResourceMetric::DiskBusyPct.store_label(), "disk.busy_pct");
        assert_eq!(
            ResourceMetric::from_store_label("disk.busy_pct").unwrap(),
            ResourceMetric::DiskBusyPct
        );
        resource_metric_exhaustiveness_guard(ResourceMetric::DiskBusyPct);
    }

    /// Same contract for the overview network-utilisation series.
    #[test]
    fn the_network_utilisation_label_round_trips_through_the_store() {
        assert_eq!(
            ResourceMetric::from_store_label("network.util_pct").unwrap(),
            ResourceMetric::NetworkUtilPct
        );
        resource_metric_exhaustiveness_guard(ResourceMetric::NetworkUtilPct);
    }

    #[test]
    fn every_listed_variant_round_trips_with_a_unique_label() {
        for metric in ResourceMetric::ALL {
            resource_metric_exhaustiveness_guard(*metric);
        }
        assert_round_trips(PackageSourceKind::ALL);
        assert_round_trips(Transport::ALL);
        assert_round_trips(HostSource::ALL);
        assert_round_trips(ProbeMode::ALL);
        assert_round_trips(ProbeFailureKind::ALL);
        assert_round_trips(ResourceMetric::ALL);
        assert_round_trips(ReachabilityEventKind::ALL);
        assert_round_trips(CauseBasis::ALL);
        assert_round_trips(ReliabilityKind::ALL);
    }

    #[test]
    fn other_package_sources_round_trip_unless_they_name_a_built_in() {
        let custom = PackageSourceKind::Other("nix".into());
        assert_eq!(
            PackageSourceKind::from_store_label(custom.store_label()).unwrap(),
            custom
        );
        let shadowed = PackageSourceKind::Other("dpkg".into());
        assert_eq!(
            PackageSourceKind::from_store_label(shadowed.store_label()).unwrap(),
            PackageSourceKind::Dpkg
        );
    }

    #[test]
    fn unknown_labels_are_errors_not_defaults() {
        assert!(Transport::from_store_label("sctp").is_err());
        assert!(ProbeMode::from_store_label("").is_err());
        assert!(ProbeFailureKind::from_store_label("Timeout").is_err());
        assert!(ResourceMetric::from_store_label("cpu.bogus").is_err());
        assert!(HostSourceColumn::read(Some("guessed")).is_err());
    }

    #[test]
    fn host_source_none_is_a_null_column() {
        for source in HostSource::ALL {
            let column = HostSourceColumn::write(*source);
            assert_eq!(column.is_none(), *source == HostSource::None);
            assert_eq!(HostSourceColumn::read(column.as_deref()).unwrap(), *source);
        }
    }

    #[test]
    fn protocols_round_trip_and_reject_mismatched_ports() {
        for protocol in [
            ProbeProtocol::Icmp,
            ProbeProtocol::Tcp { port: 443 },
            ProbeProtocol::Udp { port: 53 },
        ] {
            let (label, port) = ProtocolColumns::write(protocol);
            assert_eq!(ProtocolColumns::read(&label, port).unwrap(), protocol);
        }
        assert!(ProtocolColumns::read("tcp", None).is_err());
        assert!(ProtocolColumns::read("icmp", Some(1)).is_err());
    }
}
