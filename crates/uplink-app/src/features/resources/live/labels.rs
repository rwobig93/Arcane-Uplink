//! Display labels for stored series.

use uplink_proto::resources::{ResourceMetric, SeriesKey};

pub fn metric_label(metric: ResourceMetric) -> &'static str {
    match metric {
        ResourceMetric::CpuTotalPct => "CPU total",
        ResourceMetric::CpuCorePct => "CPU core",
        ResourceMetric::CpuFrequencyMhz => "CPU frequency",
        ResourceMetric::MemoryUsedBytes => "Memory used",
        ResourceMetric::SwapUsedBytes => "Swap used",
        ResourceMetric::DiskUsedBytes => "Disk used",
        ResourceMetric::DiskReadBps => "Disk read",
        ResourceMetric::DiskWriteBps => "Disk write",
        ResourceMetric::DiskBusyPct => "Disk activity",
        ResourceMetric::NetRxBps => "Network in",
        ResourceMetric::NetTxBps => "Network out",
        ResourceMetric::NetworkUtilPct => "Network usage (% of link speed)",
        ResourceMetric::GpuUtilPct => "GPU utilization",
        ResourceMetric::GpuMemoryUsedBytes => "GPU memory used",
        ResourceMetric::LoadAverage1m => "System load (1 minute average)",
        ResourceMetric::PressureCpuSomeAvg10 => "CPU waiting (10 s average)",
        ResourceMetric::PressureMemorySomeAvg10 => "Memory waiting (10 s average)",
        ResourceMetric::PressureIoSomeAvg10 => "Disk waiting (10 s average)",
        ResourceMetric::PressureMemoryFullAvg10 => "Memory stalled (10 s average)",
        ResourceMetric::PressureIoFullAvg10 => "Disk stalled (10 s average)",
        ResourceMetric::TemperatureCelsius => "Temperature",
    }
}

/// Label of a metric on an agent whose waiting values are estimates (Windows).
pub fn estimate_metric_label(metric: ResourceMetric) -> Option<&'static str> {
    match metric {
        ResourceMetric::PressureCpuSomeAvg10 => Some("CPU waiting (estimate)"),
        ResourceMetric::PressureMemorySomeAvg10 => Some("Memory waiting (estimate)"),
        ResourceMetric::PressureIoSomeAvg10 => Some("Disk waiting (estimate)"),
        _ => None,
    }
}

/// Human-readable label for a series, e.g. `Disk read (nvme0n1)`.
pub fn series_label(key: &SeriesKey) -> String {
    series_label_for(key, false)
}

/// [`series_label`] that names the waiting series as estimates when `estimate` is set.
pub fn series_label_for(key: &SeriesKey, estimate: bool) -> String {
    let base = estimate
        .then(|| estimate_metric_label(key.metric))
        .flatten()
        .unwrap_or_else(|| metric_label(key.metric));
    match key.instance.as_deref() {
        Some(instance) if !instance.is_empty() => format!("{base} ({instance})"),
        _ => base.to_owned(),
    }
}

/// Stable string id for using a series as a map key.
pub fn series_key_id(key: &SeriesKey) -> String {
    format!("{:?}:{}", key.metric, key.instance.as_deref().unwrap_or(""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_appends_the_instance_when_present() {
        let key = SeriesKey::new(ResourceMetric::DiskReadBps, Some("nvme0n1".into()));
        assert_eq!(series_label(&key), "Disk read (nvme0n1)");
        assert_eq!(
            series_label(&SeriesKey::new(ResourceMetric::CpuTotalPct, None)),
            "CPU total"
        );
        assert_eq!(
            series_label(&SeriesKey::new(
                ResourceMetric::CpuTotalPct,
                Some(String::new())
            )),
            "CPU total"
        );
    }

    #[test]
    fn waiting_series_are_named_estimates_on_windows_only() {
        let key = SeriesKey::new(ResourceMetric::PressureIoSomeAvg10, None);
        assert_eq!(series_label_for(&key, true), "Disk waiting (estimate)");
        assert_eq!(series_label_for(&key, false), "Disk waiting (10 s average)");
        let other = SeriesKey::new(ResourceMetric::CpuTotalPct, None);
        assert_eq!(series_label_for(&other, true), "CPU total");
    }

    #[test]
    fn key_ids_distinguish_instances() {
        let a = SeriesKey::new(ResourceMetric::NetRxBps, Some("eth0".into()));
        let b = SeriesKey::new(ResourceMetric::NetRxBps, None);
        assert_eq!(series_key_id(&a), "NetRxBps:eth0");
        assert_eq!(series_key_id(&b), "NetRxBps:");
    }
}
