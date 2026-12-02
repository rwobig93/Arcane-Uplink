//! Network throughput display and chart-series scaling.

use super::UNKNOWN;
use crate::config::NetworkRateUnit;

const BITS_PER_BYTE: f64 = 8.0;
const KBPS: f64 = 1_000.0;
const MBPS: f64 = 1_000_000.0;
const GBPS: f64 = 1_000_000_000.0;
const KIB: f64 = 1024.0;
const MIB: f64 = KIB * KIB;
const GIB: f64 = MIB * KIB;

/// Binary (1024-based) B/s, KiB/s, MiB/s, GiB/s.
fn format_bytes_per_sec(bytes_per_sec: f64) -> String {
    let value = bytes_per_sec.max(0.0);
    if value < KIB {
        format!("{value:.0} B/s")
    } else if value < MIB {
        format!("{:.1} KiB/s", value / KIB)
    } else if value < GIB {
        format!("{:.1} MiB/s", value / MIB)
    } else {
        format!("{:.1} GiB/s", value / GIB)
    }
}

/// Decimal (1000-based) bits per second with Mbps as the home unit: a true zero reads
/// "0.0 Mbps", anything below 1 Mbps scales down to Kbps, 1000 Mbps and above to Gbps.
fn format_bits_per_sec(bytes_per_sec: f64) -> String {
    let bits = bytes_per_sec.max(0.0) * BITS_PER_BYTE;
    if bits == 0.0 {
        "0.0 Mbps".into()
    } else if bits >= GBPS {
        format!("{:.1} Gbps", bits / GBPS)
    } else if bits >= MBPS {
        format!("{:.1} Mbps", bits / MBPS)
    } else {
        format!("{:.1} Kbps", bits / KBPS)
    }
}

/// One throughput reading as display text. `None` and non-finite values are unknown, never `0`.
pub fn format_network_rate(bytes_per_sec: Option<f64>, unit: NetworkRateUnit) -> String {
    match bytes_per_sec {
        Some(value) if value.is_finite() => match unit {
            NetworkRateUnit::Bits => format_bits_per_sec(value),
            NetworkRateUnit::Bytes => format_bytes_per_sec(value),
        },
        _ => UNKNOWN.into(),
    }
}

/// Formats several readings against one fixed unit.
#[derive(Debug, Clone, Copy)]
pub struct NetworkRateFormatter {
    unit: NetworkRateUnit,
}

impl NetworkRateFormatter {
    pub fn new(unit: NetworkRateUnit) -> Self {
        Self { unit }
    }

    pub fn format(&self, bytes_per_sec: Option<f64>) -> String {
        format_network_rate(bytes_per_sec, self.unit)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScaledSeries {
    pub values: Vec<f64>,
    pub unit: &'static str,
}

/// Converts a whole chart series to one fixed unit (Mbps or MiB/s); every point on one axis
/// shares the unit, unlike the per-reading auto-scaling of [`format_network_rate`].
pub fn scale_network_rate_series(unit: NetworkRateUnit, values: &[f64]) -> ScaledSeries {
    match unit {
        NetworkRateUnit::Bits => ScaledSeries {
            values: values.iter().map(|v| v * BITS_PER_BYTE / MBPS).collect(),
            unit: "Mbps",
        },
        NetworkRateUnit::Bytes => ScaledSeries {
            values: values.iter().map(|v| v / MIB).collect(),
            unit: "MiB/s",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod bits_mode {
        use super::*;

        fn bits(v: f64) -> String {
            format_network_rate(Some(v), NetworkRateUnit::Bits)
        }

        #[test]
        fn defaults_to_bits() {
            assert_eq!(NetworkRateUnit::default(), NetworkRateUnit::Bits);
        }

        #[test]
        fn reads_a_true_zero_as_the_home_unit_mbps() {
            assert_eq!(bits(0.0), "0.0 Mbps");
        }

        #[test]
        fn scales_below_1_mbps_down_to_kbps() {
            assert_eq!(bits(500.0), "4.0 Kbps");
        }

        #[test]
        fn reads_exactly_1_mbps_as_mbps_not_kbps() {
            assert_eq!(bits(125_000.0), "1.0 Mbps");
        }

        #[test]
        fn stays_in_mbps_below_the_gbps_boundary() {
            assert_eq!(bits(62_500_000.0), "500.0 Mbps");
        }

        #[test]
        fn scales_up_to_gbps_at_exactly_one_billion_bits() {
            assert_eq!(bits(125_000_000.0), "1.0 Gbps");
        }

        #[test]
        fn never_reads_negative_for_a_rate_clamped_at_zero() {
            assert_eq!(bits(-5.0), "0.0 Mbps");
        }
    }

    mod bytes_mode {
        use super::*;

        fn bytes(v: f64) -> String {
            format_network_rate(Some(v), NetworkRateUnit::Bytes)
        }

        #[test]
        fn reads_a_true_zero_in_the_smallest_unit() {
            assert_eq!(bytes(0.0), "0 B/s");
        }

        #[test]
        fn stays_in_b_per_s_below_1024() {
            assert_eq!(bytes(512.0), "512 B/s");
        }

        #[test]
        fn scales_to_kib_per_s_at_exactly_1024() {
            assert_eq!(bytes(1024.0), "1.0 KiB/s");
        }

        #[test]
        fn scales_to_mib_per_s_at_exactly_1024_squared() {
            assert_eq!(bytes(1024.0 * 1024.0), "1.0 MiB/s");
        }

        #[test]
        fn scales_to_gib_per_s_at_exactly_1024_cubed() {
            assert_eq!(bytes(1024.0 * 1024.0 * 1024.0), "1.0 GiB/s");
        }
    }

    mod unknown {
        use super::*;

        #[test]
        fn renders_none_as_unknown_in_both_units() {
            assert_eq!(format_network_rate(None, NetworkRateUnit::Bits), "unknown");
            assert_eq!(format_network_rate(None, NetworkRateUnit::Bytes), "unknown");
        }

        #[test]
        fn renders_a_non_finite_value_as_unknown() {
            assert_eq!(
                format_network_rate(Some(f64::NAN), NetworkRateUnit::Bits),
                "unknown"
            );
            assert_eq!(
                format_network_rate(Some(f64::INFINITY), NetworkRateUnit::Bytes),
                "unknown"
            );
        }
    }

    #[test]
    fn network_rate_formatter_formats_every_call_against_its_unit() {
        let bits = NetworkRateFormatter::new(NetworkRateUnit::Bits);
        let bytes = NetworkRateFormatter::new(NetworkRateUnit::Bytes);
        assert_eq!(bits.format(Some(125_000.0)), "1.0 Mbps");
        assert_eq!(bytes.format(Some(1024.0)), "1.0 KiB/s");
        assert_eq!(bits.format(None), "unknown");
    }

    mod scale_series {
        use super::*;

        #[test]
        fn converts_a_whole_series_to_mbps_in_bits_mode() {
            let result = scale_network_rate_series(NetworkRateUnit::Bits, &[125_000.0, 250_000.0]);
            assert_eq!(result.unit, "Mbps");
            assert_eq!(result.values, vec![1.0, 2.0]);
        }

        #[test]
        fn converts_a_whole_series_to_mib_per_s_in_bytes_mode() {
            let result = scale_network_rate_series(
                NetworkRateUnit::Bytes,
                &[1024.0 * 1024.0, 2.0 * 1024.0 * 1024.0],
            );
            assert_eq!(result.unit, "MiB/s");
            assert_eq!(result.values, vec![1.0, 2.0]);
        }

        #[test]
        fn leaves_an_exact_zero_at_zero_in_both_units() {
            assert_eq!(
                scale_network_rate_series(NetworkRateUnit::Bits, &[0.0]).values,
                vec![0.0]
            );
            assert_eq!(
                scale_network_rate_series(NetworkRateUnit::Bytes, &[0.0]).values,
                vec![0.0]
            );
        }
    }
}
